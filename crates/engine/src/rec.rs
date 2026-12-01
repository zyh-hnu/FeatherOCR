//! 文本识别：把检测到的文本行裁剪出来送入识别模型并解码。
//!
//! 与 PaddleOCR 对齐：裁剪 → 等比缩放到高 48 → 宽度按 64 向上取整分桶 → 同桶内组批推理 → CTC 解码。

use std::time::Instant;

use anyhow::Result;
use ort::{session::Session, value::Tensor};

use crate::ctc::Decoder;
use crate::det::ms;
use crate::geom::RotatedRect;
use crate::imgproc::{self, RgbImage};

/// 识别输入高度（PP-OCRv5 mobile）。
pub const REC_HEIGHT: u32 = 48;

/// 识别参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecOptions {
    /// 单次推理最多包含的文本行数。
    pub batch_size: usize,
    /// 宽度分桶粒度（像素）。同一桶内的行可组批，桶越大浪费的补零越多。
    pub width_bucket: u32,
    /// 单行最大输入宽度。
    pub max_width: u32,
}

impl Default for RecOptions {
    fn default() -> Self {
        // 实测（docs/benchmark.md）：上限 320 会把长句压扁，CER 0.41；640 与 480 准确率相近且比 1920 快得多
        Self { batch_size: 8, width_bucket: 64, max_width: 640 }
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

/// 文本识别器。
pub struct Recognizer {
    session: Session,
    decoder: Decoder,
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
        Self { session, decoder }
    }

    pub fn class_count(&self) -> usize {
        self.decoder.class_count()
    }

    /// 识别 `image` 中由 `rects` 指定的文本行。`flip[i]` 为 true 表示该行需先旋转 180°。
    /// 返回与 `rects` 顺序一致的结果，以及总耗时（毫秒，含预处理与后处理）。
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

        // 1. 裁剪 + 缩放，按宽度分桶
        let mut buckets: Vec<(u32, Vec<usize>)> = Vec::new(); // (桶宽, 行下标)
        let mut resized: Vec<RgbImage> = Vec::with_capacity(rects.len());
        for (i, rect) in rects.iter().enumerate() {
            let w = rect.width.ceil().clamp(1.0, 8192.0) as u32;
            let h = rect.height.ceil().clamp(1.0, 8192.0) as u32;
            let mut crop = imgproc::crop_rotated(image, *rect, w, h);
            if flip.get(i).copied().unwrap_or(false) {
                crop = imgproc::rotate180(&crop);
            }
            let tw = rec_target_width(w, h, opts.max_width);
            resized.push(imgproc::resize_bilinear(&crop, tw, REC_HEIGHT));
            let bw = bucket_width(tw, opts.width_bucket);
            match buckets.iter_mut().find(|(w, _)| *w == bw) {
                Some((_, v)) => v.push(i),
                None => buckets.push((bw, vec![i])),
            }
        }
        let classes = self.decoder.class_count();
        let t_pre = Instant::now();
        let mut infer_ms = 0.0f32;

        for (bw, idxs) in &buckets {
            for chunk in idxs.chunks(opts.batch_size.max(1)) {
                let n = chunk.len();
                let plane = (bw * REC_HEIGHT) as usize;
                let mut data = vec![0f32; plane * 3 * n];
                for (k, &i) in chunk.iter().enumerate() {
                    let item =
                        imgproc::to_chw_padded(&resized[i], *bw, 1.0 / 255.0, [0.5; 3], [0.5; 3]);
                    data[k * plane * 3..(k + 1) * plane * 3].copy_from_slice(&item);
                }
                let input = Tensor::from_array((
                    [n, 3, REC_HEIGHT as usize, *bw as usize],
                    data.into_boxed_slice(),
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
                    let (text, confidence) = self.decoder.decode(row, timesteps, classes);
                    results[i] = Some(RecLine { text, confidence });
                }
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
}
