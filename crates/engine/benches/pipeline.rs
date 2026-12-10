//! 引擎基准（criterion）。
//!
//! 分组：
//! - `preprocess/bgra_to_rgb_1080p`：1080p BGRA 屏幕帧转 RGB（纯 CPU，不需要模型，随处可跑）；
//! - `pipeline/recognize_rgb/<夹具>`：检测 → 识别 → 排版整体耗时，用合成夹具
//!   （crates/engine/tests/fixtures）。需要 `models/` 与 `vendor/onnxruntime/cpu/`，缺失则跳过。
//!
//! 运行：`cargo bench -p featherocr-engine`（先关掉其他占 CPU 的程序）。
//!
//! 注意：criterion 测的是耗时，内存占用需要由 `featherocr-bench` 单独测量。

use std::hint::black_box;
use std::path::{Path, PathBuf};

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use featherocr_engine::{
    Engine, EngineConfig, ModelFiles, Provider, RecognizeOptions,
    imgproc::{self, RgbImage},
};

/// 覆盖：单行大字 / 中英混排 / 双栏 / 小字 / 深色底 / 空白。
const FIXTURES: &[&str] =
    &["zh_single_28", "mixed_lines_16", "twocol_16", "small_12", "dark_bg_15", "blank"];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").canonicalize().expect("仓库根目录")
}

fn load_rgb(path: &Path) -> RgbImage {
    let img = image::open(path).expect("打开夹具图片").to_rgb8();
    RgbImage { width: img.width(), height: img.height(), data: img.into_raw() }
}

/// 构造并预加载 CPU 引擎；模型或 dll 缺失时返回 None（对应基准跳过）。
fn load_engine(root: &Path) -> Option<Engine> {
    let dll = root.join("vendor/onnxruntime/cpu/onnxruntime.dll");
    if !dll.is_file() {
        eprintln!("跳过 pipeline 基准：缺少 {}", dll.display());
        return None;
    }
    let mut cfg = EngineConfig::new(root.join("models/pp-ocrv5-mobile"));
    cfg.models = ModelFiles::ppocrv5_mobile();
    cfg.ort_dll = Some(dll);
    cfg.provider = Provider::Cpu;
    let mut engine = Engine::new(cfg);
    match engine.load(false) {
        Ok(()) => Some(engine),
        Err(err) => {
            eprintln!("跳过 pipeline 基准：加载模型失败：{err:#}");
            None
        }
    }
}

fn bench_preprocess(c: &mut Criterion) {
    let (w, h) = (1920u32, 1080u32);
    let stride = w * 4;
    let bgra: Vec<u8> = (0..(stride * h) as usize).map(|i| (i % 251) as u8).collect();
    let mut out = RgbImage { width: 0, height: 0, data: Vec::new() };
    let mut group = c.benchmark_group("preprocess");
    group.throughput(Throughput::Elements(u64::from(w) * u64::from(h)));
    group.bench_function("bgra_to_rgb_1080p", |b| {
        b.iter(|| imgproc::bgra_to_rgb_into(w, h, stride, black_box(&bgra), &mut out));
    });
    group.finish();
}

fn bench_pipeline(c: &mut Criterion) {
    let root = repo_root();
    let Some(mut engine) = load_engine(&root) else { return };
    let opts = RecognizeOptions::default();
    let mut group = c.benchmark_group("pipeline");
    group.sample_size(20);
    for name in FIXTURES {
        let path = root.join("crates/engine/tests/fixtures").join(format!("{name}.png"));
        if !path.is_file() {
            eprintln!("跳过夹具 {name}：文件不存在");
            continue;
        }
        let img = load_rgb(&path);
        group.throughput(Throughput::Elements(u64::from(img.width) * u64::from(img.height)));
        group.bench_with_input(BenchmarkId::new("recognize_rgb", name), &img, |b, img| {
            b.iter(|| engine.recognize_rgb(black_box(img), &opts).expect("识别应成功"));
        });
    }
    group.finish();
}

criterion_group!(benches, bench_preprocess, bench_pipeline);
criterion_main!(benches);
