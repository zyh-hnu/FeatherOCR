//! 单次重采样裁剪（`crop_rotated_resized_into`）与小图留白（`pad_border`）的行为测试。

use std::f32::consts::FRAC_PI_2;

use featherocr_engine::geom::{Point, RotatedRect};
use featherocr_engine::imgproc::{self, AxisScratch, RgbImage};

fn gradient(w: u32, h: u32) -> RgbImage {
    let mut data = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            data.extend_from_slice(&[
                (x * 7 % 256) as u8,
                (y * 11 % 256) as u8,
                ((x * 3 + y * 5) % 256) as u8,
            ]);
        }
    }
    RgbImage { width: w, height: h, data }
}

fn rect(cx: f32, cy: f32, w: f32, h: f32, angle: f32) -> RotatedRect {
    RotatedRect { center: Point::new(cx, cy), width: w, height: h, angle }
}

fn empty() -> RgbImage {
    RgbImage { width: 0, height: 0, data: Vec::new() }
}

/// 输出尺寸等于框尺寸时（缩放比 1），单遍采样必须与旧的「裁剪 [+ 旋转 180°]」逐字节一致，
/// 覆盖水平快路径（0）与一般旋转路径。
#[test]
fn same_size_matches_crop_then_rotate() {
    let src = gradient(64, 48);
    let mut axes = AxisScratch::default();
    for angle in [0.0f32, 0.3, -0.7, FRAC_PI_2] {
        let r = rect(30.0, 24.0, 17.0, 9.0, angle);
        for flip in [false, true] {
            let mut want = imgproc::crop_rotated(&src, r, 17, 9);
            if flip {
                imgproc::rotate180_in_place(&mut want);
            }
            let mut got = empty();
            imgproc::crop_rotated_resized_into(&src, r, 17, 9, flip, &mut got, &mut axes);
            assert_eq!(got, want, "angle {angle} flip {flip}");
        }
    }
}

#[test]
fn partially_outside_matches_and_fully_outside_is_black() {
    let src = gradient(32, 32);
    let mut axes = AxisScratch::default();
    // 一半在源图外：与旧路径一致（越界为黑）
    let r = rect(2.0, 16.0, 12.0, 8.0, 0.0);
    let want = imgproc::crop_rotated(&src, r, 12, 8);
    let mut got = empty();
    imgproc::crop_rotated_resized_into(&src, r, 12, 8, false, &mut got, &mut axes);
    assert_eq!(got, want);
    // 完全在源图外：全黑
    let far = rect(500.0, 500.0, 10.0, 10.0, 0.0);
    imgproc::crop_rotated_resized_into(&src, far, 20, 48, false, &mut got, &mut axes);
    assert_eq!((got.width, got.height), (20, 48));
    assert!(got.data.iter().all(|&v| v == 0));
}

#[test]
fn resample_to_target_size_keeps_flat_colors() {
    let src = RgbImage::new(100, 40, [10, 120, 250]);
    let mut got = empty();
    let mut axes = AxisScratch::default();
    imgproc::crop_rotated_resized_into(
        &src,
        rect(50.0, 20.0, 60.0, 14.0, 0.0),
        205,
        48,
        false,
        &mut got,
        &mut axes,
    );
    assert_eq!((got.width, got.height), (205, 48));
    assert!(got.data.chunks(3).all(|p| p == [10, 120, 250]), "纯色区域重采样后仍为纯色");
}

#[test]
fn pad_border_uses_border_median_and_offsets() {
    let mut img = RgbImage::new(10, 6, [200, 210, 220]);
    // 中心一个黑点：不应影响留白色
    let c = (3 * 10 + 5) * 3;
    img.data[c..c + 3].copy_from_slice(&[0, 0, 0]);
    let p = imgproc::pad_border(&img, 4);
    assert_eq!((p.width, p.height), (18, 14));
    assert_eq!(&p.data[0..3], &[200, 210, 220], "留白取边缘中位色");
    let o = ((4 + 3) * 18 + 4 + 5) * 3;
    assert_eq!(&p.data[o..o + 3], &[0, 0, 0], "原图内容整体偏移 (pad, pad)");
    assert_eq!(imgproc::pad_border(&img, 0), img, "pad = 0 原样返回");
    assert!(imgproc::pad_border(&empty(), 8).is_empty(), "空图不 panic");
}
