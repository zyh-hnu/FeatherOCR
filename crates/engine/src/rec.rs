//! 文本识别：把检测到的文本行裁剪出来送入识别模型并解码。
//!
//! 与 PaddleOCR 对齐：裁剪 → 等比缩放到高 48 → 宽度按 64 向上取整分桶 → 同桶内组批推理 → CTC 解码。

use std::time::Instant;

use anyhow::Result;
use ort::{session::Session, value::TensorRef};

use crate::ctc::Decoder;
use crate::det::ms;
use crate::geom::RotatedRect;
use crate::imgproc::{self, RgbImage};

/// 识别输入高度（PP-OCRv5 mobile）。
pub const REC_HEIGHT: u32 = 48;

/// 识别参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecOptions {
    /// 单批识别张量的**行数硬上限**（兜底；实际切批由 `pixel_budget` 主导）。
    pub batch_size: usize,
    /// 宽度分桶粒度（像素）。同一桶内的行可组批，桶越大浪费的补零越多。
    pub width_bucket: u32,
    /// 单行最大输入宽度。
    pub max_width: u32,
    /// 单批识别张量的像素预算（总 `N×W×48`）。累计达到预算即切批，
    /// 避免极端大图（大量宽行）把峰值内存一次顶上去；默认约 3 MB f32 张量。
    pub pixel_budget: usize,
}

impl Default for RecOptions {
    fn default() -> Self {
        // 实测（docs/benchmark.md）：上限 320 会把长句压扁，CER 0.41；640 与 480 准确率相近且比 1920 快得多
        // 真实截图扫描（2026-12-11，21 张，tests/model_sweep.rs）：640 会压扁长行，
        // 1280 使 F1_core 0.933→0.958、CER_core 0.177→0.134；1920 仅再好 0.002，不取。
        // 内存：批大小由 pixel_budget 限制。真实截图扫描（2026-12-13，21 张）：
        // 预算 250000→61440 使识别峰值私有提交 492→292 MB、工作集 366→257 MB，CER 与耗时不变；
        // 再降到 30000 无进一步收益。61440 = 一行最大宽度（1280×48），每批至少容纳一整行。
        Self { batch_size: 8, width_bucket: 64, max_width: 1280, pixel_budget: 61_440 }
    }
}

/// 识别各阶段耗时（毫秒）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RecTiming {
    pub preprocess_ms: f32,
    /// 含推理与解码。
    pub infer_ms: f32,
}

/// 一行识别结果。
#[derive(Debug, Clone, PartialEq)]
pub struct RecLine {
    pub text: String,
    pub confidence: f32,
}

/// 识别一行所需的输入宽度（缩放后、分桶前）。
pub fn rec_target_width(width: u32, height: u32, max_width: u32) -> u32 {
    let h = height.max(1) as f32;
    ((width.max(1) as f32 / h) * REC_HEIGHT as f32).ceil().clamp(1.0, max_width as f32) as u32
}

/// 把宽度向上取整到桶粒度。
pub fn bucket_width(width: u32, bucket: u32) -> u32 {
    let bucket = bucket.max(1);
    width.max(bucket).div_ceil(bucket) * bucket
}

/// 按像素预算切批（同一宽度桶内）：返回若干连续子批。
/// 预算优先，`max_rows` 仅作行数兜底；每行像素数为 `plane`。
fn batch_split(idxs: &[usize], plane: usize, budget: usize, max_rows: usize) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::with_capacity(max_rows);
    let mut pixels = 0usize;
    for &i in idxs {
        if !cur.is_empty() && (pixels + plane > budget || cur.len() >= max_rows) {
            out.push(std::mem::take(&mut cur));
            pixels = 0;
        }
        cur.push(i);
        pixels += plane;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 文本识别器。
pub struct Recognizer {
    session: Session,
    decoder: Decoder,
    /// 跨调用复用的中间缓冲（引擎单线程串行访问，无并发问题）。
    scratch: RecScratch,
}

/// 识别流水线热路径缓冲：容量按历史最大值增长，避免每次识别反复 malloc。
struct RecScratch {
    /// 单遍重采样的行 / 列坐标表（复用）。
    axes: imgproc::AxisScratch,
    /// 缩放后的文本行（容量随调用增长后保持）。
    resized: Vec<RgbImage>,
    /// 批输入张量的复用缓冲（`TensorRef` 借用它，不再每批分配）。
    input: Vec<f32>,
}

impl std::fmt::Debug for Recognizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recognizer")
            .field("classes", &self.decoder.class_count())
            .finish_non_exhaustive()
    }
}

impl Recognizer {
    pub fn new(session: Session, decoder: Decoder) -> Self {
        Self {
            session,
            decoder,
            scratch: RecScratch {
                axes: imgproc::AxisScratch::default(),
                resized: Vec::new(),
                input: Vec::new(),
            },
        }
    }

    pub fn class_count(&self) -> usize {
        self.decoder.class_count()
    }

    /// 识别 `image` 中由 `rects` 指定的文本行。`flip[i]` 为 true 表示该行需先旋转 180°。
    /// 返回与 `rects` 顺序一致的结果，以及总耗时（毫秒，含预处理与后处理）。
    ///
    /// 内存策略：
    /// - 裁剪/缩放缓冲跨调用复用（`RecScratch` 容量按历史最大值增长）；
    /// - 组批按「像素预算」切（`RecOptions::pixel_budget`），`batch_size` 仅作行数硬上限，
    ///   避免极端大图把峰值内存一次顶上去。
    pub fn recognize(
        &mut self,
        image: &RgbImage,
        rects: &[RotatedRect],
        flip: &[bool],
        opts: &RecOptions,
    ) -> Result<(Vec<RecLine>, RecTiming)> {
        let t0 = Instant::now();
        anyhow::ensure!(
            flip.is_empty() || flip.len() == rects.len(),
            "flip 数量与文本框数量不一致"
        );
        let mut results: Vec<Option<RecLine>> = vec![None; rects.len()];
        if rects.is_empty() {
            return Ok((Vec::new(), RecTiming::default()));
        }
        anyhow::ensure!(!image.is_empty(), "识别输入图像为空");

        // 1. 裁剪 + 缩放，按宽度分桶（复用 scratch 缓冲，避免逐行 malloc）
        let mut buckets: Vec<(u32, Vec<usize>)> = Vec::new(); // (桶宽, 行下标)
        // 只在行数不足时扩充，保留已有元素的 data 容量；crop_rotated_resized_into 会完整覆盖目标缓冲，无需清空。
        if self.scratch.resized.len() < rects.len() {
            self.scratch.resized.resize_with(rects.len(), || RgbImage {
                width: 0,
                height: 0,
                data: Vec::new(),
            });
        }
        for (i, rect) in rects.iter().enumerate() {
            let w = rect.width.ceil().clamp(1.0, 8192.0) as u32;
            let h = rect.height.ceil().clamp(1.0, 8192.0) as u32;
            let tw = rec_target_width(w, h, opts.max_width);
            // 旋转 + 180° 翻转 + 缩放到高 48 合并为一次双线性采样：
            // 小字不再被连续两次插值抹糊，水平框走直切快路径，也不再需要中间裁剪缓冲。
            imgproc::crop_rotated_resized_into(
                image,
                *rect,
                tw,
                REC_HEIGHT,
                flip.get(i).copied().unwrap_or(false),
                &mut self.scratch.resized[i],
                &mut self.scratch.axes,
            );
            let bw = bucket_width(tw, opts.width_bucket);
            match buckets.iter_mut().find(|(w, _)| *w == bw) {
                Some((_, v)) => v.push(i),
                None => buckets.push((bw, vec![i])),
            }
        }
        let classes = self.decoder.class_count();
        let t_pre = Instant::now();
        let mut infer_ms = 0.0f32;
        let budget = opts.pixel_budget.max(1);

        // 2. 组批推理：按像素预算切批。
        let mut run_chunk = |chunk: &[usize], bw: u32| -> Result<()> {
            let n = chunk.len();
            let plane = (bw * REC_HEIGHT) as usize;
            // 补零列必须为 0：clear + resize 会把复用缓冲整体重置为 0
            let data = &mut self.scratch.input;
            data.clear();
            data.resize(plane * 3 * n, 0.0);
            for (k, &i) in chunk.iter().enumerate() {
                let s = k * plane * 3;
                imgproc::to_chw_padded_into_slice(
                    &self.scratch.resized[i],
                    bw,
                    1.0 / 255.0,
                    [0.5; 3],
                    [0.5; 3],
                    &mut data[s..s + plane * 3],
                );
            }
            let input = TensorRef::from_array_view((
                [n, 3, REC_HEIGHT as usize, bw as usize],
                data.as_slice(),
            ))?;
            let t_call = Instant::now();
            let outputs = self.session.run(ort::inputs![input])?;
            infer_ms += ms(t_call, Instant::now());
            let (shape, probs) = outputs[0].try_extract_tensor::<f32>()?;
            anyhow::ensure!(
                probs.len() % (n * classes) == 0,
                "识别输出元素数 {} 不是 n×T×C 的整数倍，形状 {shape:?}",
                probs.len()
            );
            let timesteps = probs.len() / (n * classes);
            for (k, &i) in chunk.iter().enumerate() {
                let row = &probs[k * timesteps * classes..(k + 1) * timesteps * classes];
                let (text, confidence) = self.decoder.try_decode(row, timesteps, classes)?;
                results[i] = Some(RecLine { text, confidence });
            }
            Ok(())
        };

        for (bw, idxs) in &buckets {
            let plane = (*bw * REC_HEIGHT) as usize;
            for chunk in batch_split(idxs, plane, budget, opts.batch_size.max(1)) {
                run_chunk(&chunk, *bw)?;
            }
        }

        let results = results
            .into_iter()
            .map(|r| r.unwrap_or(RecLine { text: String::new(), confidence: 0.0 }))
            .collect();
        Ok((results, RecTiming { preprocess_ms: ms(t0, t_pre), infer_ms }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rec_target_width_scales_to_height_48() {
        assert_eq!(rec_target_width(200, 50, 1920), 192, "宽高比 4 → 192");
        assert_eq!(rec_target_width(48, 48, 1920), 48);
        assert_eq!(rec_target_width(1, 100, 1920), 1, "极窄的行至少 1");
        assert_eq!(rec_target_width(100, 1, 1920), 1920, "超过上限时截断");
        assert_eq!(rec_target_width(0, 0, 1920), 48, "退化输入按 1:1 处理");
    }

    #[test]
    fn bucket_width_rounds_up() {
        assert_eq!(bucket_width(1, 64), 64);
        assert_eq!(bucket_width(64, 64), 64);
        assert_eq!(bucket_width(65, 64), 128);
        assert_eq!(bucket_width(193, 64), 256);
        assert_eq!(bucket_width(10, 1), 10, "桶宽 1 等于不分桶");
        assert_eq!(bucket_width(10, 0), 10, "桶宽 0 视为 1");
    }

    #[test]
    fn batch_split_respects_pixel_budget() {
        // 每行 64×48=3072 像素；预算 9000 → 每批最多 2 行
        let idxs: Vec<usize> = (0..7).collect();
        let batches = batch_split(&idxs, 64 * 48, 9_000, 8);
        assert_eq!(
            batches.iter().map(|b| b.len()).collect::<Vec<_>>(),
            vec![2, 2, 2, 1],
            "按像素预算切批：2+2+2+1"
        );
        // 预算足够大时全部并一批
        let one = batch_split(&idxs, 64 * 48, 1_000_000, 8);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0], idxs);
    }

    #[test]
    fn batch_split_row_cap_is_fallback() {
        // 预算很大但行数兜底 = 3 → 每批最多 3 行
        let idxs: Vec<usize> = (0..8).collect();
        let batches = batch_split(&idxs, 1, 1_000_000, 3);
        assert_eq!(batches.iter().map(|b| b.len()).collect::<Vec<_>>(), vec![3, 3, 2]);
        // 空输入不给任何批
        assert!(batch_split(&[], 1, 100, 8).is_empty());
    }
}
