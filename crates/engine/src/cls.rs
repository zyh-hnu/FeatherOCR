//! 文本行方向分类（0° / 180°），对应 PP-OCR 的文本行方向分类模型。
//!
//! 截图里的文字基本都是正的，默认关闭；开启后每行多一次很小的推理。

use anyhow::Result;
use ort::{session::Session, value::TensorRef};

use crate::geom::RotatedRect;
use crate::imgproc::{self, AxisScratch, RgbImage};

/// 分类输入高度（PP-LCNet_x0_25_textline_ori 模型要求 80×160；
/// 真实截图 143 行 × 正/反两个方向实测：等比补零 / 直接拉伸 / ImageNet 归一化三种预处理均 100% 判对）。
pub const CLS_HEIGHT: u32 = 80;
/// 分类输入宽度（固定）。
pub const CLS_WIDTH: u32 = 160;

/// 文本行方向分类器。
pub struct Classifier {
    session: Session,
    /// 缩放后的单个文本行（复用）。
    item: RgbImage,
    /// 单遍重采样的行 / 列坐标表（复用）。
    axes: AxisScratch,
    /// 批输入张量缓冲（复用，不再每批分配）。
    input: Vec<f32>,
}

impl std::fmt::Debug for Classifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Classifier").finish_non_exhaustive()
    }
}

/// 分类时文本行的缩放宽度。
pub fn cls_target_width(width: u32, height: u32) -> u32 {
    let h = height.max(1) as f32;
    ((width.max(1) as f32 / h) * CLS_HEIGHT as f32).ceil().clamp(1.0, CLS_WIDTH as f32) as u32
}

/// 把一张（已缩放到高 48 的）图转成单样本 CHW 张量：归一化 (v/255 - 0.5)/0.5，水平居中补零到 192。
pub fn cls_input(item: &RgbImage) -> Vec<f32> {
    let mut out = vec![0f32; (CLS_WIDTH * CLS_HEIGHT) as usize * 3];
    cls_input_into(item, &mut out);
    out
}

/// 同 [`cls_input`]，写入调用方提供的切片（长度须为 `3×CLS_WIDTH×CLS_HEIGHT` 且已清零——补零列靠它）。
pub fn cls_input_into(item: &RgbImage, out: &mut [f32]) {
    assert_eq!(item.height, CLS_HEIGHT, "分类输入高度必须为 {CLS_HEIGHT}");
    let tw = item.width.min(CLS_WIDTH) as usize;
    let x0 = (CLS_WIDTH as usize - tw) / 2;
    let plane = (CLS_WIDTH * CLS_HEIGHT) as usize;
    assert_eq!(out.len(), plane * 3, "分类输入缓冲长度必须为 3×{CLS_WIDTH}×{CLS_HEIGHT}");
    let norm = |v: u8| (v as f32 / 255.0 - 0.5) / 0.5;
    for y in 0..item.height as usize {
        for x in 0..tw {
            let i = (y * item.width as usize + x) * 3;
            let o = y * CLS_WIDTH as usize + x0 + x;
            out[o] = norm(item.data[i]);
            out[plane + o] = norm(item.data[i + 1]);
            out[2 * plane + o] = norm(item.data[i + 2]);
        }
    }
}

impl Classifier {
    pub fn new(session: Session) -> Self {
        Self {
            session,
            item: RgbImage { width: 0, height: 0, data: Vec::new() },
            axes: AxisScratch::default(),
            input: Vec::new(),
        }
    }

    /// 对原图中的每个文本框判断是否需要旋转 180°。
    pub fn needs_flip(
        &mut self,
        image: &RgbImage,
        rects: &[RotatedRect],
        batch_rows: usize,
    ) -> Result<Vec<bool>> {
        anyhow::ensure!(rects.is_empty() || !image.is_empty(), "分类输入图像为空");
        let mut flips = Vec::with_capacity(rects.len());
        // 按 `batch_rows` 分批：张量缓冲复用，峰值内存只与批大小有关，与框数无关。
        for chunk in rects.chunks(batch_rows.max(1)) {
            self.flip_batch(image, chunk, &mut flips)?;
        }
        Ok(flips)
    }

    /// 一个批次：直接从原图单遍采样出高 80 的文本行（不再先生成整套全分辨率裁剪图），
    /// 组成张量推理，结果追加到 `out`。
    fn flip_batch(
        &mut self,
        image: &RgbImage,
        rects: &[RotatedRect],
        out: &mut Vec<bool>,
    ) -> Result<()> {
        if rects.is_empty() {
            return Ok(());
        }
        let n = rects.len();
        let plane = (CLS_WIDTH * CLS_HEIGHT) as usize;
        let data = &mut self.input;
        // 补零列必须为 0：clear + resize 把复用缓冲整体重置
        data.clear();
        data.resize(plane * 3 * n, 0.0);
        for (k, rect) in rects.iter().enumerate() {
            let (w, h) = (
                rect.width.ceil().clamp(1.0, 8192.0) as u32,
                rect.height.ceil().clamp(1.0, 8192.0) as u32,
            );
            let tw = cls_target_width(w, h);
            imgproc::crop_rotated_resized_into(
                image,
                *rect,
                tw,
                CLS_HEIGHT,
                false,
                &mut self.item,
                &mut self.axes,
            );
            cls_input_into(&self.item, &mut data[k * plane * 3..(k + 1) * plane * 3]);
        }
        let input = TensorRef::from_array_view((
            [n, 3, CLS_HEIGHT as usize, CLS_WIDTH as usize],
            self.input.as_slice(),
        ))?;
        let outputs = self.session.run(ort::inputs![input])?;
        let (shape, probs) = outputs[0].try_extract_tensor::<f32>()?;
        anyhow::ensure!(
            probs.len() == n * 2,
            "分类输出应为 [{n},2]，实际形状 {shape:?}（{} 个元素）",
            probs.len()
        );
        out.extend((0..n).map(|k| probs[k * 2 + 1] > probs[k * 2]));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cls_target_width_limits() {
        assert_eq!(cls_target_width(96, CLS_HEIGHT), 96);
        assert_eq!(cls_target_width(1000, CLS_HEIGHT), CLS_WIDTH, "超过上限截断");
        assert_eq!(cls_target_width(1, CLS_HEIGHT), 1);
        assert_eq!(cls_target_width(0, 0), CLS_HEIGHT, "退化输入按 1:1");
    }

    #[test]
    fn cls_input_centers_and_normalizes() {
        // 宽 2 的图，白色 → 1.0；应放在 CLS_WIDTH 列中间（(W-2)/2 起的两列），其余为 0
        let img = RgbImage::new(2, CLS_HEIGHT, [255, 255, 255]);
        let out = cls_input(&img);
        let plane = (CLS_WIDTH * CLS_HEIGHT) as usize;
        assert_eq!(out.len(), plane * 3);
        let x0 = (CLS_WIDTH as usize - 2) / 2;
        let row0 = &out[..CLS_WIDTH as usize];
        assert!(
            (row0[x0] - 1.0).abs() < 1e-6 && (row0[x0 + 1] - 1.0).abs() < 1e-6,
            "白色应归一化为 1 并居中放置"
        );
        assert!(
            row0[..x0].iter().all(|&v| v == 0.0) && row0[x0 + 2..].iter().all(|&v| v == 0.0),
            "两侧补零"
        );
        assert!((out[plane + x0] - 1.0).abs() < 1e-6, "G 平面同样处理");
        let black = RgbImage::new(CLS_WIDTH, CLS_HEIGHT, [0, 0, 0]);
        assert!(
            cls_input(&black)[..plane / 2].iter().all(|&v| v == -1.0),
            "黑色归一化为 -1，满宽不补零"
        );
    }

    #[test]
    #[should_panic(expected = "高度")]
    fn cls_input_wrong_height_panics() {
        cls_input(&RgbImage::new(2, CLS_HEIGHT / 2, [0, 0, 0]));
    }

    #[test]
    fn cls_input_uses_left_columns_when_wider_than_192() {
        let img = RgbImage::new(200, CLS_HEIGHT, [255, 0, 0]);
        let out = cls_input(&img);
        assert!(out[..CLS_WIDTH as usize].iter().all(|&v| v == 1.0), "只取前 CLS_WIDTH 列");
    }
}
