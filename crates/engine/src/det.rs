//! 文本检测：DBNet 模型的预处理、推理与后处理。
//!
//! 后处理与 PaddleOCR `DBPostProcess` 对齐：阈值化 → 连通域 → 最小外接矩形 → 框内平均置信度过滤
//! → 按 `面积 × unclip_ratio / 周长` 外扩 → 映射回原图坐标。

use std::time::Instant;

use anyhow::Result;
use ort::{session::Session, value::TensorRef};

use crate::ccl::{CclScratch, Components};
use crate::geom::{self, Point, RotatedRect};
use crate::imgproc::{self, RgbImage};

/// DBNet 输入归一化均值（RGB）。
pub const DET_MEAN: [f32; 3] = [0.4811465, 0.4580263, 0.4076161];
/// DBNet 输入归一化标准差（RGB）。
pub const DET_STD: [f32; 3] = [0.2686265, 0.2613026, 0.2757771];

/// 检测输入尺寸限制。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideLimit {
    /// 长边不超过 n 像素（大图缩小，换速度）。
    Max(u32),
    /// 短边不小于 n 像素（小图放大，保准确率）。
    Min(u32),
}

/// 检测参数，默认值取自 PP-OCRv5 mobile 的常用配置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetParams {
    /// 输入尺寸限制。
    pub limit: SideLimit,
    /// 像素二值化阈值。
    pub thresh: f32,
    /// 文本框平均置信度阈值。
    pub box_thresh: f32,
    /// 框外扩比例。
    pub unclip_ratio: f32,
    /// 最多保留的文本框数量。
    pub max_candidates: usize,
    /// 文本框最短边小于该值（检测图坐标）则丢弃。
    pub min_size: f32,
    /// 过滤后（原图坐标）矩形面积小于该值（平方像素）则丢弃。
    /// 用于剔除极小噪点（探针实测：真文本最小面积约 190，噪声低至 75）。
    pub min_area: f32,
}

impl Default for DetParams {
    fn default() -> Self {
        Self {
            limit: SideLimit::Max(1024),
            thresh: 0.3,
            box_thresh: 0.5,
            // 真实截图扫描（2026-12-13，21 张，tests/model_sweep.rs）：1.5→1.2 使 CER_core
            // 0.1264→0.1100、F1_core 0.9614→0.9699；1.15–1.2 为平台区，1.25 起退化。
            unclip_ratio: 1.2,
            max_candidates: 300,
            min_size: 3.0,
            min_area: 150.0,
        }
    }
}

/// 检测出的一个文本框（原图坐标）及其置信度。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetBox {
    pub rect: RotatedRect,
    pub score: f32,
}

/// 检测各阶段耗时（毫秒）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DetTiming {
    pub preprocess_ms: f32,
    pub infer_ms: f32,
    pub postprocess_ms: f32,
}

/// 文本检测器。
pub struct Detector {
    session: Session,
    /// 跨调用复用的后处理缓冲（引擎单线程串行访问，无并发问题）。
    scratch: DetScratch,
    /// 推理输入张量的复用缓冲（`TensorRef` 借用它，不再每次分配 3×W×H 的 f32）。
    input: Vec<f32>,
}

/// DBNet 后处理热路径缓冲：容量按历史最大值增长，避免每次识别反复 malloc。
#[derive(Debug, Default)]
pub struct DetScratch {
    /// 二值化 mask（复用）。
    mask: Vec<u8>,
    /// 连通域标记的工作内存（整图大小的 labels 等）。
    ccl: CclScratch,
    /// 连通域结果（CSR 缓冲复用）。
    comps: Components,
    /// 当前连通域参与求凸包的点。
    pts: Vec<Point>,
    /// 求凸包时排序用的临时缓冲。
    hull_tmp: Vec<Point>,
    /// 凸包结果。
    hull: Vec<Point>,
}

impl std::fmt::Debug for Detector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Detector").finish_non_exhaustive()
    }
}

/// 计算检测输入尺寸（32 的倍数）。
pub fn det_input_size(width: u32, height: u32, limit: SideLimit) -> (u32, u32) {
    let (w, h) = (width as f32, height as f32);
    let ratio = match limit {
        SideLimit::Max(n) if w.max(h) > n as f32 => n as f32 / w.max(h),
        SideLimit::Min(n) if w.min(h) < n as f32 => n as f32 / w.min(h),
        _ => 1.0,
    };
    let round32 = |v: f32| ((v * ratio / 32.0).round().max(1.0) as u32) * 32;
    (round32(w), round32(h))
}

impl Detector {
    pub fn new(session: Session) -> Self {
        Self { session, scratch: DetScratch::default(), input: Vec::new() }
    }

    /// 对一张 RGB 图做文本检测。
    pub fn run(
        &mut self,
        image: &RgbImage,
        params: &DetParams,
    ) -> Result<(Vec<DetBox>, DetTiming)> {
        anyhow::ensure!(!image.is_empty(), "检测输入图像为空");
        let (rw, rh) = det_input_size(image.width, image.height, params.limit);
        let t0 = Instant::now();
        let resized = imgproc::resize_bilinear(image, rw, rh);
        self.run_scaled(&resized, image.width, image.height, params, Some(t0))
    }

    /// 检测输入已就绪（`det_image` 尺寸即 det 输入尺寸）时直接推理。
    ///
    /// `src_width/src_height` 为原图尺寸（用于把检测框坐标映射回原图）；
    /// `t_pre` 提供时计为预处理开始时刻（外部已含缩放耗时）。
    pub fn run_scaled(
        &mut self,
        det_image: &RgbImage,
        src_width: u32,
        src_height: u32,
        params: &DetParams,
        t_pre: Option<Instant>,
    ) -> Result<(Vec<DetBox>, DetTiming)> {
        let t0 = t_pre.unwrap_or_else(Instant::now);
        let (rw, rh) = (det_image.width, det_image.height);
        imgproc::to_chw_normalized_into(det_image, 1.0 / 255.0, DET_MEAN, DET_STD, &mut self.input);
        let input = TensorRef::from_array_view((
            [1usize, 3, rh as usize, rw as usize],
            self.input.as_slice(),
        ))?;
        let t1 = Instant::now();

        let outputs = self.session.run(ort::inputs![input])?;
        let (shape, probs) = outputs[0].try_extract_tensor::<f32>()?;
        anyhow::ensure!(
            probs.len() == rh as usize * rw as usize,
            "检测输出元素数 {} 与输入 {rw}x{rh} 不符，输出形状 {shape:?}",
            probs.len()
        );
        let t2 = Instant::now();

        let boxes = decode_db(
            probs,
            rw as usize,
            rh as usize,
            src_width as f32 / rw as f32,
            src_height as f32 / rh as f32,
            params,
            &mut self.scratch,
        );
        let t3 = Instant::now();

        Ok((
            boxes,
            DetTiming {
                preprocess_ms: ms(t0, t1),
                infer_ms: ms(t1, t2),
                postprocess_ms: ms(t2, t3),
            },
        ))
    }
}

pub(crate) fn ms(a: Instant, b: Instant) -> f32 {
    (b - a).as_secs_f32() * 1000.0
}

/// 矩形内像素的平均概率（像素中心落在矩形内才算）。
fn mean_prob_in_rect(probs: &[f32], w: usize, h: usize, rect: RotatedRect) -> f32 {
    let (mut x0, mut y0) = (f32::MAX, f32::MAX);
    let (mut x1, mut y1) = (f32::MIN, f32::MIN);
    for c in geom::rect_corners(rect) {
        x0 = x0.min(c.x);
        y0 = y0.min(c.y);
        x1 = x1.max(c.x);
        y1 = y1.max(c.y);
    }
    let (xa, ya) = ((x0.floor().max(0.0) as usize).min(w), (y0.floor().max(0.0) as usize).min(h));
    let (xb, yb) = ((x1.ceil().max(0.0) as usize).min(w), (y1.ceil().max(0.0) as usize).min(h));
    // cos/sin 只依赖矩形，提到像素循环之外
    let (rc, rs) = (rect.angle.cos(), rect.angle.sin());
    let (mut sum, mut n) = (0.0f32, 0usize);
    for y in ya..yb {
        for x in xa..xb {
            let c = Point::new(x as f32 + 0.5, y as f32 + 0.5);
            if geom::rect_contains_cs(rect, rc, rs, c) {
                sum += probs[y * w + x];
                n += 1;
            }
        }
    }
    if n == 0 { 0.0 } else { sum / n as f32 }
}

/// 把连通域像素（升序线性下标）中每一行最左、最右的像素中心压入 `out`。
///
/// 凸包的顶点只可能是各行的端点（行内中间的点必在同一行两端点的连线上），
/// 所以只用这些点求凸包结果与用全部像素完全相同，但参与排序的点数从“面积”降到“约 2×行数”。
fn push_row_extremes(indices: &[u32], w: usize, out: &mut Vec<Point>) {
    let w = w.max(1);
    let pt = |idx: usize| Point::new((idx % w) as f32 + 0.5, (idx / w) as f32 + 0.5);
    let mut i = 0;
    while i < indices.len() {
        let first = indices[i] as usize;
        let row = first / w;
        let mut j = i;
        while j + 1 < indices.len() && indices[j + 1] as usize / w == row {
            j += 1;
        }
        out.push(pt(first));
        let last = indices[j] as usize;
        if last != first {
            out.push(pt(last));
        }
        i = j + 1;
    }
}

/// DBNet 后处理。`probs` 为 `[h][w]` 行优先概率图；`(sx, sy)` 为检测图 → 原图的缩放系数。
/// `s` 为调用方提供的复用缓冲（mask、连通域、凸包等临时内存都在其中，稳态下不再分配）。
pub fn decode_db(
    probs: &[f32],
    w: usize,
    h: usize,
    sx: f32,
    sy: f32,
    p: &DetParams,
    s: &mut DetScratch,
) -> Vec<DetBox> {
    let DetScratch { mask, ccl, comps, pts, hull_tmp, hull } = s;
    mask.clear();
    mask.resize(w * h, 0u8);
    for (m, &v) in mask.iter_mut().zip(probs) {
        *m = u8::from(v > p.thresh);
    }
    comps.label_into(ccl, mask.as_slice(), w, h, 1, p.max_candidates);
    let mut out = Vec::new();
    for i in 0..comps.len() {
        pts.clear();
        push_row_extremes(comps.indices(i), w, pts);
        geom::convex_hull_into(pts, hull_tmp, hull);
        let Some(rect) = geom::min_area_rect(hull) else {
            continue;
        };
        if rect.width.min(rect.height) < p.min_size {
            continue;
        }
        let score = mean_prob_in_rect(probs, w, h, rect);
        if score < p.box_thresh {
            continue;
        }
        let perimeter = geom::polygon_perimeter(hull);
        let dist = if perimeter > 0.0 { comps.area(i) * p.unclip_ratio / perimeter } else { 0.0 };
        let expanded = RotatedRect {
            width: rect.width + 2.0 * dist,
            height: rect.height + 2.0 * dist,
            ..rect
        };
        // 非等比缩放下旋转矩形会变形：先变换四个角点，再重新求最小外接矩形
        let corners = geom::rect_corners(expanded).map(|c| Point::new(c.x * sx, c.y * sy));
        geom::convex_hull_into(&corners, hull_tmp, hull);
        let Some(rect_orig) = geom::min_area_rect(hull) else {
            continue;
        };
        if rect_orig.width * rect_orig.height < p.min_area {
            continue;
        }
        out.push(DetBox { rect: rect_orig, score });
    }
    out.sort_by(|a, b| {
        a.rect
            .center
            .y
            .total_cmp(&b.rect.center.y)
            .then(a.rect.center.x.total_cmp(&b.rect.center.x))
    });
    out.truncate(p.max_candidates);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_at(cx: f32, cy: f32, w: f32, h: f32) -> RotatedRect {
        RotatedRect { center: Point::new(cx, cy), width: w, height: h, angle: 0.0 }
    }

    /// 测试便捷包装：自动提供复用 mask 缓冲。
    fn db(probs: &[f32], w: usize, h: usize, sx: f32, sy: f32, p: &DetParams) -> Vec<DetBox> {
        decode_db(probs, w, h, sx, sy, p, &mut DetScratch::default())
    }

    #[test]
    fn det_input_size_limits() {
        assert_eq!(det_input_size(1920, 1080, SideLimit::Max(1024)), (1024, 576), "长边缩到 1024");
        assert_eq!(det_input_size(100, 50, SideLimit::Max(1024)), (96, 64), "小图取整到 32 的倍数");
        assert_eq!(det_input_size(100, 50, SideLimit::Min(64)), (128, 64), "短边放大到 64");
        assert_eq!(det_input_size(1, 1, SideLimit::Max(1024)), (32, 32), "至少 32");
        assert_eq!(det_input_size(640, 640, SideLimit::Max(640)), (640, 640));
    }

    #[test]
    fn mean_prob_in_rect_counts_centers_only() {
        // 4x4 概率图，全 1；矩形覆盖中间 2x2 像素（中心 1.5,2.5）
        let probs = vec![1.0f32; 16];
        assert!((mean_prob_in_rect(&probs, 4, 4, rect_at(2.0, 2.0, 2.0, 2.0)) - 1.0).abs() < 1e-6);
        let mut probs = vec![0.0f32; 16];
        probs[5] = 1.0; // 像素 (1,1)
        assert!(
            (mean_prob_in_rect(&probs, 4, 4, rect_at(1.5, 1.5, 1.0, 1.0)) - 1.0).abs() < 1e-6,
            "只统计矩形内的像素"
        );
        assert_eq!(
            mean_prob_in_rect(&probs, 4, 4, rect_at(1.0, 1.0, 0.5, 0.5)),
            0.0,
            "没有像素中心落入时为 0"
        );
        assert!(
            (mean_prob_in_rect(&probs, 4, 4, rect_at(-5.0, -5.0, 2.0, 2.0))).abs() < 1e-6,
            "矩形在图外应为 0"
        );
    }

    #[test]
    fn decode_db_finds_single_blob_and_expands() {
        let (w, h) = (64usize, 32usize);
        let mut probs = vec![0.0f32; w * h];
        for y in 12..20 {
            for x in 8..40 {
                probs[y * w + x] = 0.9;
            }
        }
        let p = DetParams::default();
        let boxes = db(&probs, w, h, 1.0, 1.0, &p);
        assert_eq!(boxes.len(), 1, "应恰好检测出一个文本框");
        let r = boxes[0].rect;
        assert!(
            (r.center.x - 24.0).abs() < 0.5 && (r.center.y - 16.0).abs() < 0.5,
            "中心应在 (24,16)，实际 {:?}",
            r.center
        );
        assert!(r.width > 32.0 && r.height > 8.0, "外扩后应大于原始块 32x8，实际 {r:?}");
        assert!((boxes[0].score - 0.9).abs() < 1e-5, "置信度应为块内平均值");
    }

    #[test]
    fn decode_db_filters_by_thresh_and_score() {
        let (w, h) = (64usize, 32usize);
        let mut probs = vec![0.0f32; w * h];
        for y in 8..16 {
            for x in 4..30 {
                probs[y * w + x] = 0.35; // 过二值化阈值，但低于 box_thresh
            }
            for x in 40..60 {
                probs[y * w + x] = 0.2; // 低于二值化阈值
            }
        }
        let p = DetParams::default();
        assert!(db(&probs, w, h, 1.0, 1.0, &p).is_empty(), "低置信度块应被过滤");
        let p2 = DetParams { box_thresh: 0.3, ..p };
        let boxes = db(&probs, w, h, 1.0, 1.0, &p2);
        assert_eq!(boxes.len(), 1, "放宽阈值后应保留一个");
    }

    #[test]
    fn decode_db_scales_to_original_and_orders() {
        let (w, h) = (64usize, 32usize);
        let mut probs = vec![0.0f32; w * h];
        for y in 4..10 {
            for x in 40..60 {
                probs[y * w + x] = 0.9;
            }
        }
        for y in 20..26 {
            for x in 4..24 {
                probs[y * w + x] = 0.9;
            }
        }
        let p = DetParams::default();
        let boxes = db(&probs, w, h, 2.0, 4.0, &p);
        assert_eq!(boxes.len(), 2);
        assert!(boxes[0].rect.center.x > boxes[1].rect.center.x, "应按 y 再按 x 排序：上面的框先");
        let b = boxes[1].rect;
        assert!(
            (b.center.x - 28.0).abs() < 2.0 && (b.center.y - 92.0).abs() < 2.0,
            "坐标应按 (sx, sy) 放大，实际 {:?}",
            b.center
        );
        assert!(b.width > 38.0 && b.height > 20.0, "尺寸应随缩放放大，实际 {b:?}");
    }

    #[test]
    fn decode_db_empty_and_max_candidates() {
        let p = DetParams::default();
        assert!(db(&vec![0.0f32; 1024], 32, 32, 1.0, 1.0, &p).is_empty());
        assert!(db(&[], 0, 0, 1.0, 1.0, &p).is_empty(), "空图不 panic");
        let (w, h) = (64usize, 32usize);
        let mut probs = vec![0.0f32; w * h];
        for y in 8..16 {
            for x in 4..28 {
                probs[y * w + x] = 0.9;
            }
        }
        let p1 = DetParams { max_candidates: 1, ..p };
        assert_eq!(db(&probs, w, h, 1.0, 1.0, &p1).len(), 1);
        let p0 = DetParams { max_candidates: 0, ..p };
        assert!(db(&probs, w, h, 1.0, 1.0, &p0).is_empty(), "max_candidates=0 应无结果");
    }

    #[test]
    fn row_extreme_hull_matches_full_hull() {
        let (w, h) = (40usize, 30usize);
        let mut seed = 7u64;
        let mut rnd = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };
        for _ in 0..20 {
            let mask: Vec<u8> = (0..w * h).map(|_| u8::from(rnd() % 100 < 55)).collect();
            let comps = Components::label(&mask, w, h, 1, usize::MAX);
            for i in 0..comps.len() {
                let full: Vec<Point> =
                    comps.points(i, w).into_iter().map(|(x, y)| Point::new(x, y)).collect();
                let mut ext = Vec::new();
                push_row_extremes(comps.indices(i), w, &mut ext);
                assert_eq!(geom::convex_hull(&ext), geom::convex_hull(&full), "连通域 {i}");
            }
        }
    }

    #[test]
    fn decode_db_scratch_reuse_matches_fresh() {
        let p = DetParams::default();
        let blob = |w: usize, h: usize, x0: usize, x1: usize, y0: usize, y1: usize| {
            let mut probs = vec![0.0f32; w * h];
            for y in y0..y1 {
                for x in x0..x1 {
                    probs[y * w + x] = 0.9;
                }
            }
            probs
        };
        let imgs = [
            (128usize, 64usize, blob(128, 64, 8, 100, 10, 30)),
            (64, 32, blob(64, 32, 8, 40, 12, 20)),
            (96, 48, blob(96, 48, 4, 60, 4, 14)),
            (128, 64, blob(128, 64, 8, 100, 10, 30)),
        ];
        let mut shared = DetScratch::default();
        for (w, h, probs) in &imgs {
            let a = decode_db(probs, *w, *h, 1.5, 2.0, &p, &mut shared);
            let b = decode_db(probs, *w, *h, 1.5, 2.0, &p, &mut DetScratch::default());
            assert_eq!(a, b, "复用缓冲不应改变结果 {w}x{h}");
            assert!(!a.is_empty());
        }
    }

    #[test]
    fn mean_prob_in_rect_rotated_matches_reference() {
        let (w, h) = (48usize, 48usize);
        let probs: Vec<f32> = (0..w * h).map(|i| (i % 7) as f32 / 7.0).collect();
        let r =
            RotatedRect { center: Point::new(24.0, 22.0), width: 30.0, height: 9.0, angle: 0.4 };
        let (mut sum, mut n) = (0.0f32, 0usize);
        for y in 0..h {
            for x in 0..w {
                if geom::rect_contains(r, Point::new(x as f32 + 0.5, y as f32 + 0.5)) {
                    sum += probs[y * w + x];
                    n += 1;
                }
            }
        }
        assert!(n > 0);
        assert_eq!(mean_prob_in_rect(&probs, w, h, r), sum / n as f32);
    }

    #[test]
    fn mean_prob_in_rect_handles_empty_image() {
        assert_eq!(mean_prob_in_rect(&[], 0, 0, rect_at(0.0, 0.0, 1.0, 1.0)), 0.0);
    }
}
