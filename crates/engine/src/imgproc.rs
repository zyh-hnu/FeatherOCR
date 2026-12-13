//! 手写的小型图像操作（OCR 流水线热路径，刻意不依赖 OpenCV / image crate）。
//!
//! 图像格式：8 位 RGB，逐像素打包，行优先，无行填充。像素 (x, y) 的中心在 (x + 0.5, y + 0.5)。
//! 坐标系为图像坐标：x 向右，y 向下。

use crate::geom::RotatedRect;

/// RGB8 打包图像。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbImage {
    /// 用单一颜色创建图像。
    pub fn new(width: u32, height: u32, rgb: [u8; 3]) -> Self {
        Self {
            width,
            height,
            data: rgb.iter().copied().cycle().take(width as usize * height as usize * 3).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// 单遍重采样的一维采样表项：源图中相邻两个采样位置与插值权重。
/// `i0 == u32::MAX` 表示落在源图外（输出黑色，与 `sample_bilinear` 的边界语义一致）。
#[derive(Clone, Copy, Debug)]
struct Tap {
    i0: u32,
    i1: u32,
    f: f32,
}

const TAP_OUTSIDE: Tap = Tap { i0: u32::MAX, i1: 0, f: 0.0 };

/// 源图坐标 `pos`（像素中心在 +0.5 处）→ 一维采样表项。`len` 必须 ≥ 1。
fn tap(pos: f32, len: usize) -> Tap {
    let p = pos - 0.5;
    if p.is_nan() || p < -1e-4 || p > len as f32 - 1.0 + 1e-4 {
        return TAP_OUTSIDE;
    }
    let i0 = (p.max(0.0) as usize).min(len - 1);
    let i1 = (i0 + 1).min(len - 1);
    Tap { i0: i0 as u32, i1: i1 as u32, f: (p - i0 as f32).clamp(0.0, 1.0) }
}

/// [`crop_rotated_resized_into`] 的复用缓冲（水平直切快路径的行 / 列采样表，容量只增不减）。
#[derive(Debug, Default)]
pub struct AxisScratch {
    xs: Vec<Tap>,
    ys: Vec<Tap>,
}

/// 单次重采样裁剪：把 `rect` 区域直接采样成 `out_width × out_height`，可选同时旋转 180°。
///
/// 等价于 `crop_rotated` → `rotate180` → `resize_bilinear` 三步合一，但整条链路只做**一次**
/// 双线性插值（屏幕小字不再被连续两次插值抹糊），也省掉中间裁剪缓冲与一次全框遍历。
/// 输出像素 (u, v) 对应矩形局部坐标 `((u+0.5) - W/2) * (rect.width / W)`、
/// `((v+0.5) - H/2) * (rect.height / H)`；落在源图外为黑色。任何矩形都不会 panic。
///
/// `rect` 近似水平（角度 ≈ 0，桌面文本绝大多数如此）时走快路径：行 / 列的源坐标与权重
/// 各只算一次，内层循环没有三角函数与逐像素边界判断，也没有每次调用的 Vec 分配。
pub fn crop_rotated_resized_into(
    src: &RgbImage,
    rect: RotatedRect,
    out_width: u32,
    out_height: u32,
    flip180: bool,
    out: &mut RgbImage,
    axes: &mut AxisScratch,
) {
    assert!(out_width >= 1 && out_height >= 1, "输出尺寸必须 ≥ 1");
    let (ow, oh) = (out_width as usize, out_height as usize);
    out.width = out_width;
    out.height = out_height;
    out.data.clear();
    out.data.resize(ow * oh * 3, 0u8);
    if src.is_empty()
        || !rect.center.x.is_finite()
        || !rect.center.y.is_finite()
        || !rect.angle.is_finite()
    {
        return;
    }
    let (sx, sy) = (rect.width / ow as f32, rect.height / oh as f32);
    // 旋转 180° 等价于输出下标整体取反。
    let local_x = |u: usize| {
        let u = if flip180 { ow - 1 - u } else { u };
        (u as f32 + 0.5 - ow as f32 / 2.0) * sx
    };
    let local_y = |v: usize| {
        let v = if flip180 { oh - 1 - v } else { v };
        (v as f32 + 0.5 - oh as f32 / 2.0) * sy
    };
    let (c, s) = (rect.angle.cos(), rect.angle.sin());

    if c > 0.0 && s.abs() * rect.width.max(rect.height) < 0.05 {
        // 水平直切：整个框内的倾斜累计误差 < 0.05 px，忽略旋转。
        let (sw, sh) = (src.width as usize, src.height as usize);
        axes.xs.clear();
        axes.xs.extend((0..ow).map(|u| tap(rect.center.x + local_x(u) * c, sw)));
        axes.ys.clear();
        axes.ys.extend((0..oh).map(|v| tap(rect.center.y + local_y(v) * c, sh)));
        for (v, ty) in axes.ys.iter().enumerate() {
            if ty.i0 == u32::MAX {
                continue; // 整行在源图外：保持黑色
            }
            let (ra, rb) = (ty.i0 as usize * sw * 3, ty.i1 as usize * sw * 3);
            let row = &mut out.data[v * ow * 3..(v + 1) * ow * 3];
            for (u, tx) in axes.xs.iter().enumerate() {
                if tx.i0 == u32::MAX {
                    continue;
                }
                let (ca, cb) = (tx.i0 as usize * 3, tx.i1 as usize * 3);
                for ch in 0..3 {
                    let top = src.data[ra + ca + ch] as f32 * (1.0 - tx.f)
                        + src.data[ra + cb + ch] as f32 * tx.f;
                    let bot = src.data[rb + ca + ch] as f32 * (1.0 - tx.f)
                        + src.data[rb + cb + ch] as f32 * tx.f;
                    row[u * 3 + ch] =
                        (top * (1.0 - ty.f) + bot * ty.f + 0.5).clamp(0.0, 255.0) as u8;
                }
            }
        }
    } else {
        let mut px = [0u8; 3];
        for v in 0..oh {
            let ly = local_y(v);
            for u in 0..ow {
                let lx = local_x(u);
                let x = rect.center.x + lx * c - ly * s;
                let y = rect.center.y + lx * s + ly * c;
                sample_bilinear(src, x, y, &mut px);
                let o = (v * ow + u) * 3;
                out.data[o..o + 3].copy_from_slice(&px);
            }
        }
    }
}

/// 四周各扩 `pad` 像素（原图放在 `(pad, pad)`），返回新图。
///
/// 留白色取原图最外圈像素的逐通道**中位数**：对浅色 / 深色背景都接近背景色，
/// 不会像复制边缘像素那样把贴边笔画拉成横 / 竖条纹而被检测器当成文本。
pub fn pad_border(src: &RgbImage, pad: u32) -> RgbImage {
    if src.is_empty() || pad == 0 {
        return src.clone();
    }
    let (sw, sh, p) = (src.width as usize, src.height as usize, pad as usize);
    let fill = border_median(src);
    let (dw, dh) = (sw + 2 * p, sh + 2 * p);
    let mut data: Vec<u8> = fill.iter().copied().cycle().take(dw * dh * 3).collect();
    for y in 0..sh {
        let d = ((y + p) * dw + p) * 3;
        data[d..d + sw * 3].copy_from_slice(&src.data[y * sw * 3..(y + 1) * sw * 3]);
    }
    RgbImage { width: dw as u32, height: dh as u32, data }
}

/// 最外一圈像素的逐通道中位数。`src` 必须非空。
fn border_median(src: &RgbImage) -> [u8; 3] {
    let (w, h) = (src.width as usize, src.height as usize);
    let mut ring: [Vec<u8>; 3] = Default::default();
    let mut push = |x: usize, y: usize| {
        let i = (y * w + x) * 3;
        for (c, r) in ring.iter_mut().enumerate() {
            r.push(src.data[i + c]);
        }
    };
    for x in 0..w {
        push(x, 0);
        if h > 1 {
            push(x, h - 1);
        }
    }
    for y in 1..h.saturating_sub(1) {
        push(0, y);
        if w > 1 {
            push(w - 1, y);
        }
    }
    let mut out = [0u8; 3];
    for (o, r) in out.iter_mut().zip(ring.iter_mut()) {
        let mid = r.len() / 2;
        *o = *r.select_nth_unstable(mid).1;
    }
    out
}

fn sample_bilinear(src: &RgbImage, x: f32, y: f32, out: &mut [u8; 3]) {
    let (sw, sh) = (src.width as usize, src.height as usize);
    let (px, py) = (x - 0.5, y - 0.5);
    if px < -1e-4 || py < -1e-4 || px > sw as f32 - 1.0 + 1e-4 || py > sh as f32 - 1.0 + 1e-4 {
        out.fill(0);
        return;
    }
    let x0 = (px.max(0.0) as usize).min(sw - 1);
    let y0 = (py.max(0.0) as usize).min(sh - 1);
    let x1 = (x0 + 1).min(sw - 1);
    let y1 = (y0 + 1).min(sh - 1);
    let fx = (px - x0 as f32).clamp(0.0, 1.0);
    let fy = (py - y0 as f32).clamp(0.0, 1.0);
    for (c, o) in out.iter_mut().enumerate() {
        let i00 = (y0 * sw + x0) * 3 + c;
        let i10 = (y0 * sw + x1) * 3 + c;
        let i01 = (y1 * sw + x0) * 3 + c;
        let i11 = (y1 * sw + x1) * 3 + c;
        let top = src.data[i00] as f32 * (1.0 - fx) + src.data[i10] as f32 * fx;
        let bot = src.data[i01] as f32 * (1.0 - fx) + src.data[i11] as f32 * fx;
        *o = (top * (1.0 - fy) + bot * fy + 0.5).clamp(0.0, 255.0) as u8;
    }
}

/// 把 Windows 屏幕捕获得到的 BGRA（32 位）缓冲转为 RGB。`stride` 为每行字节数（可大于 width*4）。
pub fn bgra_to_rgb(width: u32, height: u32, stride: u32, bgra: &[u8]) -> RgbImage {
    let mut out = RgbImage { width: 0, height: 0, data: Vec::new() };
    bgra_to_rgb_into(width, height, stride, bgra, &mut out);
    out
}

/// 同 [`bgra_to_rgb`]，但写入调用方提供的缓冲（容量不足时扩容，之后跨调用复用）。
pub fn bgra_to_rgb_into(width: u32, height: u32, stride: u32, bgra: &[u8], out: &mut RgbImage) {
    assert!(stride >= width * 4, "stride {stride} 必须 ≥ width*4 = {}", width * 4);
    let w = width as usize;
    let h = height as usize;
    let need = if h > 0 { (h - 1) * stride as usize + w * 4 } else { 0 };
    assert!(bgra.len() >= need, "bgra 长度 {} 不足，至少需要 {need}", bgra.len());
    out.width = width;
    out.height = height;
    out.data.clear();
    out.data.resize(w * h * 3, 0u8);
    for y in 0..h {
        let row = y * stride as usize;
        let dst = y * w * 3;
        for x in 0..w {
            let s = row + x * 4;
            out.data[dst + x * 3] = bgra[s + 2];
            out.data[dst + x * 3 + 1] = bgra[s + 1];
            out.data[dst + x * 3 + 2] = bgra[s];
        }
    }
}

/// 从 BGRA 缓冲**直接双线性缩小并转 RGB**（单遍，不先分配全图 RGB）。
///
/// 供 `recognize_bgra` 的检测输入使用：省去「整图 RGB → 双线性缩小」的
/// 一次全图中间分配与一遍整图遍历。输出为 `dst_width × dst_height` 的 RGB。
/// 采样与 [`resize_bilinear`] 一致（半像素中心，边缘复制）。
pub fn bgra_to_rgb_downscaled(
    width: u32,
    height: u32,
    stride: u32,
    bgra: &[u8],
    dst_width: u32,
    dst_height: u32,
) -> RgbImage {
    let mut out = RgbImage { width: 0, height: 0, data: Vec::new() };
    bgra_to_rgb_downscaled_into(width, height, stride, bgra, dst_width, dst_height, &mut out);
    out
}

/// 同 [`bgra_to_rgb_downscaled`]，但写入调用方提供的缓冲（容量不足时扩容，之后跨调用复用）。
pub fn bgra_to_rgb_downscaled_into(
    width: u32,
    height: u32,
    stride: u32,
    bgra: &[u8],
    dst_width: u32,
    dst_height: u32,
    out: &mut RgbImage,
) {
    assert!(stride >= width * 4, "stride {stride} 必须 ≥ width*4 = {}", width * 4);
    let (sw, sh) = (width as usize, height as usize);
    let (dw, dh) = (dst_width as usize, dst_height as usize);
    assert!(dw >= 1 && dh >= 1, "目标尺寸必须 ≥ 1，实际 {dst_width}x{dst_height}");
    let need = if sh > 0 { (sh - 1) * stride as usize + sw * 4 } else { 0 };
    assert!(bgra.len() >= need, "bgra 长度 {} 不足，至少需要 {need}", bgra.len());
    out.width = dst_width;
    out.height = dst_height;
    out.data.clear();
    out.data.resize(dw * dh * 3, 0u8);

    let axis = |d: usize, s: usize, dst_len: usize| -> (usize, usize, f32) {
        let sc = (d as f32 + 0.5) * s as f32 / dst_len as f32 - 0.5;
        if sc <= 0.0 {
            return (0, 1.min(s - 1), 0.0);
        }
        let i0 = (sc as usize).min(s - 1);
        let fx = (sc - i0 as f32).clamp(0.0, 1.0);
        (i0, (i0 + 1).min(s - 1), fx)
    };
    let xs: Vec<(usize, usize, f32)> = (0..dw).map(|d| axis(d, sw, dw)).collect();
    let ys: Vec<(usize, usize, f32)> = (0..dh).map(|d| axis(d, sh, dh)).collect();
    let stride = stride as usize;

    for (dy, &(y0, y1, fy)) in ys.iter().enumerate() {
        let (ra, rb) = (y0 * stride, y1 * stride);
        for (dx, &(x0, x1, fx)) in xs.iter().enumerate() {
            let (ca, cb) = (x0 * 4, x1 * 4);
            let o = (dy * dw + dx) * 3;
            // 通道映射：输出 RGB 的 R/G/B ← 源 BGRA 的索引 2/1/0。
            for (c, src_c) in [2usize, 1, 0].into_iter().enumerate() {
                let top =
                    bgra[ra + ca + src_c] as f32 * (1.0 - fx) + bgra[ra + cb + src_c] as f32 * fx;
                let bot =
                    bgra[rb + ca + src_c] as f32 * (1.0 - fx) + bgra[rb + cb + src_c] as f32 * fx;
                out.data[o + c] = (top * (1.0 - fy) + bot * fy + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// 双线性缩放，等价于 OpenCV `INTER_LINEAR`（半像素中心，边缘复制）。
///
/// 注意：缩小超过 2 倍时仍是普通双线性（有轻微走样），对本项目可接受；如需更高质量可换成面积滤波。
/// 空输入返回空图像；目标尺寸必须 ≥ 1。
pub fn resize_bilinear(src: &RgbImage, dst_width: u32, dst_height: u32) -> RgbImage {
    let mut out = RgbImage { width: 0, height: 0, data: Vec::new() };
    resize_bilinear_into(src, dst_width, dst_height, &mut out);
    out
}

/// 同 [`resize_bilinear`]，但写入调用方提供的缓冲（容量不足时扩容，之后跨调用复用）。
pub fn resize_bilinear_into(src: &RgbImage, dst_width: u32, dst_height: u32, out: &mut RgbImage) {
    assert!(dst_width >= 1 && dst_height >= 1, "目标尺寸必须 ≥ 1，实际 {dst_width}x{dst_height}");
    let (sw, sh) = (src.width as usize, src.height as usize);
    if sw == 0 || sh == 0 {
        out.width = 0;
        out.height = 0;
        out.data.clear();
        return;
    }
    let (dw, dh) = (dst_width as usize, dst_height as usize);
    out.width = dst_width;
    out.height = dst_height;
    out.data.clear();
    out.data.resize(dw * dh * 3, 0u8);

    let axis = |d: usize, s: usize, dst_len: usize| -> (usize, usize, f32) {
        let sc = (d as f32 + 0.5) * s as f32 / dst_len as f32 - 0.5;
        if sc <= 0.0 {
            return (0, 1.min(s - 1), 0.0);
        }
        let i0 = (sc as usize).min(s - 1);
        let fx = (sc - i0 as f32).clamp(0.0, 1.0);
        (i0, (i0 + 1).min(s - 1), fx)
    };
    let xs: Vec<(usize, usize, f32)> = (0..dw).map(|d| axis(d, sw, dw)).collect();
    let ys: Vec<(usize, usize, f32)> = (0..dh).map(|d| axis(d, sh, dh)).collect();

    for (dy, &(y0, y1, fy)) in ys.iter().enumerate() {
        let (ra, rb) = (y0 * sw * 3, y1 * sw * 3);
        for (dx, &(x0, x1, fx)) in xs.iter().enumerate() {
            let (ca, cb) = (x0 * 3, x1 * 3);
            let o = (dy * dw + dx) * 3;
            for c in 0..3 {
                let top =
                    src.data[ra + ca + c] as f32 * (1.0 - fx) + src.data[ra + cb + c] as f32 * fx;
                let bot =
                    src.data[rb + ca + c] as f32 * (1.0 - fx) + src.data[rb + cb + c] as f32 * fx;
                out.data[o + c] = (top * (1.0 - fy) + bot * fy + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// 把 `rect` 区域的像素重采样到 `out_width × out_height`。
///
/// 输出像素 (u, v) 对应局部坐标 `((u+0.5) - W/2) * (rect.width / W)`、`((v+0.5) - H/2) * (rect.height / H)`，
/// 经旋转变换到源图后双线性采样；落在源图外的地方为黑色。任何矩形都不会 panic。
pub fn crop_rotated(
    src: &RgbImage,
    rect: RotatedRect,
    out_width: u32,
    out_height: u32,
) -> RgbImage {
    let mut out = RgbImage { width: 0, height: 0, data: Vec::new() };
    crop_rotated_into(src, rect, out_width, out_height, &mut out);
    out
}

/// 同 [`crop_rotated`]，但写入调用方提供的缓冲（容量不足时扩容，之后跨调用复用）。
pub fn crop_rotated_into(
    src: &RgbImage,
    rect: RotatedRect,
    out_width: u32,
    out_height: u32,
    out: &mut RgbImage,
) {
    assert!(out_width >= 1 && out_height >= 1, "输出尺寸必须 ≥ 1");
    let (ow, oh) = (out_width as usize, out_height as usize);
    out.width = out_width;
    out.height = out_height;
    out.data.clear();
    out.data.resize(ow * oh * 3, 0u8);
    if src.is_empty()
        || !rect.center.x.is_finite()
        || !rect.center.y.is_finite()
        || !rect.angle.is_finite()
    {
        return;
    }
    let (c, s) = (rect.angle.cos(), rect.angle.sin());
    let (sx, sy) = (rect.width / ow as f32, rect.height / oh as f32);
    let mut px = [0u8; 3];
    for v in 0..oh {
        let ly = (v as f32 + 0.5 - oh as f32 / 2.0) * sy;
        for u in 0..ow {
            let lx = (u as f32 + 0.5 - ow as f32 / 2.0) * sx;
            let x = rect.center.x + lx * c - ly * s;
            let y = rect.center.y + lx * s + ly * c;
            sample_bilinear(src, x, y, &mut px);
            let o = (v * ow + u) * 3;
            out.data[o..o + 3].copy_from_slice(&px);
        }
    }
}

/// 旋转 180°（上下 + 左右翻转）。
pub fn rotate180(src: &RgbImage) -> RgbImage {
    let mut out = src.clone();
    rotate180_in_place(&mut out);
    out
}

/// 原地旋转 180°：紧致 RGB 行优先布局整体字节反转后，再把每个像素的 R/B 换回，零额外分配。
pub fn rotate180_in_place(img: &mut RgbImage) {
    // 整段字节反转会把每个像素的 [R,G,B] 变成 [B,G,R]，所以反转后要把每个像素的 R/B 换回来。
    img.data.reverse();
    for i in (0..img.data.len() / 3 * 3).step_by(3) {
        img.data.swap(i, i + 2);
    }
}

#[inline]
fn normalize(v: u8, scale: f32, mean: f32, std: f32) -> f32 {
    ((v as f32 * scale) - mean) / std
}

/// 转为平面 CHW 的 f32 张量：`out[c][y][x] = ((v * scale) - mean[c]) / std[c]`。长度 `3*W*H`。
pub fn to_chw_normalized(src: &RgbImage, scale: f32, mean: [f32; 3], std: [f32; 3]) -> Vec<f32> {
    let mut out = Vec::new();
    to_chw_normalized_into(src, scale, mean, std, &mut out);
    out
}

/// 同 [`to_chw_normalized`]，但写入调用方提供的缓冲（容量不足时扩容，之后跨调用复用）。
pub fn to_chw_normalized_into(
    src: &RgbImage,
    scale: f32,
    mean: [f32; 3],
    std: [f32; 3],
    out: &mut Vec<f32>,
) {
    let (w, h) = (src.width as usize, src.height as usize);
    let plane = w * h;
    out.clear();
    out.resize(plane * 3, 0.0);
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 3;
            let o = y * w + x;
            out[o] = normalize(src.data[i], scale, mean[0], std[0]);
            out[plane + o] = normalize(src.data[i + 1], scale, mean[1], std[1]);
            out[plane * 2 + o] = normalize(src.data[i + 2], scale, mean[2], std[2]);
        }
    }
}

/// 同 [`to_chw_normalized`]，但每行宽度扩展到 `out_width`（≥ 源宽度），多出的列为 0.0
/// （与 PaddleOCR 一致：先归一化再补零）。高度不变。
pub fn to_chw_padded(
    src: &RgbImage,
    out_width: u32,
    scale: f32,
    mean: [f32; 3],
    std: [f32; 3],
) -> Vec<f32> {
    let len = (out_width as usize) * (src.height as usize) * 3;
    let mut out = vec![0f32; len];
    to_chw_padded_into_slice(src, out_width, scale, mean, std, &mut out);
    out
}

/// 同 [`to_chw_padded`]，但写入调用方提供的切片（长度必须 ≥ `out_width*H*3`，
/// 组批时直接写入批张量对应区域，省掉每行临时 Vec）。
pub fn to_chw_padded_into_slice(
    src: &RgbImage,
    out_width: u32,
    scale: f32,
    mean: [f32; 3],
    std: [f32; 3],
    out: &mut [f32],
) {
    assert!(out_width >= src.width, "out_width {out_width} 必须 ≥ 源宽度 {}", src.width);
    let (h, w) = (src.height as usize, src.width as usize);
    let ow = out_width as usize;
    assert!(out.len() >= ow * h * 3, "out 长度 {} 不足，至少需要 {}", out.len(), ow * h * 3);
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 3;
            let o = y * ow + x;
            out[o] = normalize(src.data[i], scale, mean[0], std[0]);
            out[ow * h + o] = normalize(src.data[i + 1], scale, mean[1], std[1]);
            out[2 * ow * h + o] = normalize(src.data[i + 2], scale, mean[2], std[2]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Point;
    use std::f32::consts::FRAC_PI_2;

    fn px(x: u32, y: u32, img: &RgbImage) -> [u8; 3] {
        let i = ((y * img.width + x) * 3) as usize;
        [img.data[i], img.data[i + 1], img.data[i + 2]]
    }

    /// 灰度图：像素 (x, y) 的值为 `f(x, y)`。
    fn gray(w: u32, h: u32, mut f: impl FnMut(u32, u32) -> u8) -> RgbImage {
        let mut img = RgbImage::new(w, h, [0, 0, 0]);
        for y in 0..h {
            for x in 0..w {
                let v = f(x, y);
                let i = ((y * w + x) * 3) as usize;
                img.data[i..i + 3].fill(v);
            }
        }
        img
    }

    fn rect(center: (f32, f32), width: f32, height: f32, angle: f32) -> RotatedRect {
        RotatedRect { center: Point::new(center.0, center.1), width, height, angle }
    }

    #[test]
    fn bgra_to_rgb_channel_order_and_stride() {
        let bgra = [1, 2, 3, 255, 9, 9, 9, 9, 4, 5, 6, 255, 9, 9, 9, 9]; // 2 行，stride 8
        let img = bgra_to_rgb(1, 2, 8, &bgra);
        assert_eq!(px(0, 0, &img), [3, 2, 1], "BGRA 应转为 RGB");
        assert_eq!(px(0, 1, &img), [6, 5, 4]);
    }

    #[test]
    fn bgra_to_rgb_empty_and_invalid() {
        assert!(bgra_to_rgb(0, 3, 0, &[]).is_empty());
        assert!(bgra_to_rgb(3, 0, 12, &[]).is_empty());
        let one = [1, 2, 3, 255];
        assert_eq!(bgra_to_rgb(1, 1, 4, &one).data, vec![3, 2, 1]);
    }

    #[test]
    #[should_panic(expected = "stride")]
    fn bgra_to_rgb_bad_stride_panics() {
        bgra_to_rgb(2, 1, 4, &[0; 8]);
    }

    #[test]
    #[should_panic(expected = "不足")]
    fn bgra_to_rgb_short_buffer_panics() {
        bgra_to_rgb(2, 2, 8, &[0; 12]);
    }

    #[test]
    fn bgra_to_rgb_downscaled_matches_two_step() {
        // 融合函数应与「先 bgra_to_rgb 再 resize_bilinear」逐字节一致
        let (w, h, stride) = (37u32, 23u32, 37 * 4 + 8); // 带行填充
        let mut bgra = Vec::with_capacity((stride * h) as usize);
        for y in 0..h {
            for x in 0..stride {
                let v = ((y * 17 + x * 29) % 256) as u8;
                bgra.push(v);
            }
        }
        let rgb = bgra_to_rgb(w, h, stride, &bgra);
        for (dw, dh) in [(32u32, 16u32), (16, 32), (37, 23), (64, 40)] {
            let fused = bgra_to_rgb_downscaled(w, h, stride, &bgra, dw, dh);
            let two_step = resize_bilinear(&rgb, dw, dh);
            assert_eq!(fused, two_step, "缩小到 {dw}x{dh} 应等价");
        }
    }

    #[test]
    fn resize_identity_returns_same_bytes() {
        let img = gray(7, 5, |x, y| (x * 13 + y * 29) as u8);
        assert_eq!(resize_bilinear(&img, 7, 5), img, "同尺寸缩放应原样返回");
    }

    #[test]
    fn resize_upscale_2x2_to_4x4_hand_computed() {
        // 左上 0，右上 64，左下 128，右下 192；sx: -0.25→0, 0.25, 0.75, 1.25→(x0=1,fx=0.25)
        let img = gray(2, 2, |x, y| (x * 64 + y * 128) as u8);
        let out = resize_bilinear(&img, 4, 4);
        let expect = [0, 16, 48, 64, 32, 48, 80, 96, 96, 112, 144, 160, 128, 144, 176, 192];
        let got: Vec<u8> = (0..16).map(|i| px(i % 4, i / 4, &out)[0]).collect();
        assert_eq!(got, expect, "2x2 → 4x4 手算值不符");
    }

    #[test]
    fn resize_downscale_4x4_to_2x2_is_block_average() {
        let img = gray(4, 4, |x, y| (x * 10 + y * 40) as u8);
        let out = resize_bilinear(&img, 2, 2);
        assert_eq!(px(0, 0, &out)[0], 25, "左上块 (0+10+40+50)/4");
        assert_eq!(px(1, 0, &out)[0], 45);
        assert_eq!(px(0, 1, &out)[0], 105, "左下块 (80+90+120+130)/4");
        assert_eq!(px(1, 1, &out)[0], 125, "右下块 (100+110+140+150)/4");
    }

    #[test]
    fn resize_small_inputs() {
        let one = gray(1, 1, |_, _| 77);
        let out = resize_bilinear(&one, 3, 3);
        assert_eq!(out.data, vec![77; 27], "单像素放大应全为该像素");
        assert!(resize_bilinear(&one, 1, 1).data == one.data);
        assert!(
            resize_bilinear(&RgbImage { width: 0, height: 0, data: vec![] }, 3, 3).is_empty(),
            "空输入返回空"
        );
        let row = gray(4, 1, |x, _| (x * 50) as u8);
        assert_eq!(px(0, 0, &resize_bilinear(&row, 4, 1))[0], 0);
    }

    #[test]
    #[should_panic(expected = "目标尺寸")]
    fn resize_zero_dimension_panics() {
        resize_bilinear(&gray(2, 2, |_, _| 0), 0, 2);
    }

    #[test]
    fn resize_random_identity() {
        let mut s = 7u64;
        let mut rnd = move || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
            (s >> 33) as u8
        };
        for _ in 0..10 {
            let img = gray(13, 9, |_, _| rnd());
            assert_eq!(resize_bilinear(&img, 13, 9), img);
        }
    }

    #[test]
    fn crop_rotated_axis_aligned_extracts_exact_pixels() {
        let img = gray(20, 15, |x, y| (x * 7 + y * 11) as u8);
        for (x0, y0, w, h) in [(3u32, 2u32, 5u32, 4u32), (0, 0, 20, 15), (11, 7, 9, 8)] {
            let r = rect(
                (x0 as f32 + w as f32 / 2.0, y0 as f32 + h as f32 / 2.0),
                w as f32,
                h as f32,
                0.0,
            );
            let out = crop_rotated(&img, r, w, h);
            for y in 0..h {
                for x in 0..w {
                    assert_eq!(
                        px(x, y, &out),
                        px(x0 + x, y0 + y, &img),
                        "区域 ({x0},{y0},{w},{h}) 内像素 ({x},{y}) 不符"
                    );
                }
            }
        }
    }

    #[test]
    fn crop_rotated_90_degrees_maps_pixels() {
        // 3x3 图，值 = x + 10y。矩形：中心 (1.5, 1.5)，宽 3 沿 +y 轴（angle = 90°），高 2 沿 -x 轴。
        // 输出 (u, v)：lx = u + 0.5 - 1.5 = u - 1，ly = v + 0.5 - 1 = v - 0.5
        //   世界 = (cx - ly, cy + lx) = (2 - v, u + 0.5) → 源像素 (x, y) = (2 - v, u)
        let img = gray(3, 3, |x, y| (x + 10 * y) as u8);
        let out = crop_rotated(&img, rect((1.5, 1.5), 3.0, 2.0, FRAC_PI_2), 3, 2);
        for u in 0..3 {
            for v in 0..2 {
                assert_eq!(px(u, v, &out)[0], (2 - v + 10 * u) as u8, "输出 ({u},{v})");
            }
        }
    }

    #[test]
    fn crop_rotated_out_of_bounds_is_black() {
        let img = gray(4, 4, |_, _| 200);
        let out = crop_rotated(&img, rect((100.0, 100.0), 3.0, 3.0, 0.0), 3, 3);
        assert_eq!(out.data, vec![0; 27], "完全在源图外应为黑");
        let out = crop_rotated(&img, rect((0.0, 2.0), 4.0, 2.0, 0.0), 4, 2);
        assert_eq!(px(3, 1, &out)[0], 200, "部分在外：内部像素应正确");
        assert_eq!(px(0, 1, &out)[0], 0, "部分在外：外部像素应为黑");
        assert_eq!(
            crop_rotated(&img, rect((f32::NAN, 0.0), 2.0, 2.0, 0.0), 2, 2).data,
            vec![0; 12],
            "NaN 中心应为黑"
        );
    }

    #[test]
    #[should_panic(expected = "输出尺寸")]
    fn crop_rotated_zero_size_panics() {
        crop_rotated(&gray(2, 2, |_, _| 0), rect((1.0, 1.0), 2.0, 2.0, 0.0), 0, 1);
    }

    #[test]
    fn rotate180_cases() {
        let img = gray(2, 3, |x, y| (x + 2 * y + 1) as u8);
        let out = rotate180(&img);
        assert_eq!(px(0, 0, &out)[0], 6, "2x3 旋转 180°：左上 ← 原右下");
        assert_eq!(px(1, 2, &out)[0], 1);
        assert_eq!(rotate180(&out), img, "旋转两次还原");
        assert_eq!(rotate180(&gray(1, 1, |_, _| 9)).data, vec![9; 3]);
    }

    #[test]
    fn rotate180_keeps_channel_order() {
        // 彩色像素（R、G、B 互不相同）：旋转 180° 后像素顺序反转，但每个像素内部的通道顺序不变。
        let img =
            RgbImage { width: 2, height: 2, data: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12] };
        let out = rotate180(&img);
        assert_eq!(out.data, vec![10, 11, 12, 7, 8, 9, 4, 5, 6, 1, 2, 3]);
        assert_eq!(rotate180(&out), img, "旋转两次还原");
        let mut one = RgbImage { width: 1, height: 1, data: vec![10, 20, 30] };
        rotate180_in_place(&mut one);
        assert_eq!(one.data, vec![10, 20, 30], "单像素不变");
    }

    #[test]
    fn to_chw_normalized_layout_and_values() {
        let img = RgbImage { width: 2, height: 1, data: vec![0, 51, 255, 255, 0, 102] };
        let out = to_chw_normalized(&img, 1.0 / 255.0, [0.5; 3], [0.5; 3]);
        let f = |v: u8| ((v as f32 / 255.0) - 0.5) / 0.5;
        let expect = [f(0), f(255), f(51), f(0), f(255), f(102)];
        for (a, b) in out.iter().zip(expect) {
            assert!((a - b).abs() < 1e-5, "期望 {b}，实际 {a}");
        }
    }

    #[test]
    fn to_chw_padded_padding_is_zero() {
        let img = RgbImage {
            width: 2,
            height: 2,
            data: vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120],
        };
        let full = to_chw_padded(&img, 4, 1.0 / 255.0, [0.5; 3], [0.5; 3]);
        assert_eq!(full.len(), 2 * 4 * 3, "长度应为 3 * H * out_width");
        let plain = to_chw_normalized(&img, 1.0 / 255.0, [0.5; 3], [0.5; 3]);
        for plane in 0..3 {
            for y in 0..2 {
                for x in 0..2 {
                    assert!(
                        (full[plane * 8 + y * 4 + x] - plain[plane * 4 + y * 2 + x]).abs() < 1e-6
                    );
                }
                assert_eq!(full[plane * 8 + y * 4 + 2], 0.0, "补零列应为 0");
                assert_eq!(full[plane * 8 + y * 4 + 3], 0.0);
            }
        }
        assert_eq!(
            to_chw_padded(&img, 2, 1.0 / 255.0, [0.5; 3], [0.5; 3]),
            plain,
            "不补零时应与 normalized 相同"
        );
    }

    #[test]
    #[should_panic(expected = "必须 ≥ 源宽度")]
    fn to_chw_padded_too_narrow_panics() {
        to_chw_padded(&gray(3, 1, |_, _| 0), 2, 1.0, [0.0; 3], [1.0; 3]);
    }

    #[test]
    #[ignore = "性能测试，仅在 release 下手动运行"]
    fn imgproc_perf_full_hd() {
        let img = gray(1920, 1080, |x, y| (x * 7 + y * 3) as u8);
        let t = std::time::Instant::now();
        let small = resize_bilinear(&img, 1280, 720);
        let t_resize = t.elapsed();
        let bgra: Vec<u8> = (0..1920 * 1080 * 4).map(|i| (i % 251) as u8).collect();
        let t = std::time::Instant::now();
        let rgb = bgra_to_rgb(1920, 1080, 1920 * 4, &bgra);
        let t_bgra = t.elapsed();
        eprintln!("resize 1080p→720p: {t_resize:?}, bgra_to_rgb 1080p: {t_bgra:?}");
        assert!(!small.data.is_empty() && !rgb.data.is_empty());
    }
}
