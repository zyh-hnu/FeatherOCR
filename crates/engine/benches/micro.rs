//! 微基准（criterion）：检测后处理 `decode_db` 与旋转裁剪 `crop_rotated_into`。
//!
//! 与 `pipeline` 基准不同，这里不需要模型和 onnxruntime.dll，用合成数据，随处可跑，
//! 用来单独观察这两个热点的耗时变化（优化前后对比）。
//!
//! 运行：`cargo bench -p featherocr-engine --bench micro`

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use featherocr_engine::det::{DetParams, DetScratch, decode_db};
use featherocr_engine::geom::{Point, RotatedRect};
use featherocr_engine::imgproc::{self, RgbImage};

/// 合成概率图：`rows` 行文本条（每条高 `bar_h`、宽约 `w` 的 3/4），条间留空。
fn prob_map(w: usize, h: usize, rows: usize, bar_h: usize) -> Vec<f32> {
    let mut probs = vec![0.02f32; w * h];
    let pitch = (h / rows.max(1)).max(bar_h + 2);
    for r in 0..rows {
        let y0 = r * pitch + 2;
        if y0 + bar_h > h {
            break;
        }
        for y in y0..y0 + bar_h {
            for x in (w / 8)..(w * 7 / 8) {
                probs[y * w + x] = 0.9;
            }
        }
    }
    probs
}

fn bench_decode_db(c: &mut Criterion) {
    let params = DetParams::default();
    let mut group = c.benchmark_group("decode_db");
    // (宽, 高, 文本行数, 行高)：小选区 / 常规窗口 / 整屏满页
    for &(w, h, rows, bar_h) in
        &[(320usize, 96usize, 2usize, 14usize), (640, 384, 12, 14), (1024, 576, 30, 12)]
    {
        let probs = prob_map(w, h, rows, bar_h);
        let name = format!("{w}x{h}_{rows}rows");
        group.throughput(Throughput::Elements((w * h) as u64));
        group.bench_with_input(BenchmarkId::new("reused_scratch", &name), &probs, |b, probs| {
            let mut scratch = DetScratch::default();
            b.iter(|| decode_db(black_box(probs), w, h, 1.0, 1.0, &params, &mut scratch));
        });
        group.bench_with_input(BenchmarkId::new("fresh_scratch", &name), &probs, |b, probs| {
            b.iter(|| {
                decode_db(black_box(probs), w, h, 1.0, 1.0, &params, &mut DetScratch::default())
            });
        });
    }
    group.finish();
}

fn gradient(w: u32, h: u32) -> RgbImage {
    let mut data = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            data.extend_from_slice(&[
                (x * 7 % 256) as u8,
                (y * 11 % 256) as u8,
                ((x + y) % 256) as u8,
            ]);
        }
    }
    RgbImage { width: w, height: h, data }
}

fn bench_crop_rotated(c: &mut Criterion) {
    let src = gradient(1920, 1080);
    let mut group = c.benchmark_group("crop_rotated");
    // (宽, 高, 角度弧度, 输出宽)：水平行 / 轻微倾斜 / 长行压缩到 1280
    for &(rw, rh, angle, out_w) in
        &[(600.0f32, 40.0f32, 0.0f32, 600u32), (600.0, 40.0, 0.05, 600), (1800.0, 40.0, 0.02, 1280)]
    {
        let rect = RotatedRect { center: Point::new(960.0, 540.0), width: rw, height: rh, angle };
        let name = format!("{rw}x{rh}_a{angle}_out{out_w}");
        group.throughput(Throughput::Elements(u64::from(out_w) * 48));
        group.bench_with_input(BenchmarkId::new("into_reused", &name), &rect, |b, rect| {
            let mut out = RgbImage { width: 0, height: 0, data: Vec::new() };
            b.iter(|| imgproc::crop_rotated_into(black_box(&src), *rect, out_w, 48, &mut out));
        });
        group.bench_with_input(BenchmarkId::new("alloc_each", &name), &rect, |b, rect| {
            b.iter(|| imgproc::crop_rotated(black_box(&src), *rect, out_w, 48));
        });
    }
    group.finish();
}

criterion_group!(benches, bench_decode_db, bench_crop_rotated);
criterion_main!(benches);
