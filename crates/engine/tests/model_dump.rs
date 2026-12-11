//! 诊断工具（手动运行，不进门禁）：逐框打印识别结果，用于分析噪声框特征。
//! `$env:DUMP_ONLY='1920x1080'; cargo test -p featherocr-engine --release --test model_dump -- --ignored --nocapture`
//! 默认关闭所有噪声过滤，输出每个框的 置信度 / 宽 / 高 / 面积 / 文本，便于设计过滤规则。

use std::path::{Path, PathBuf};

use featherocr_engine::{
    Engine, EngineConfig, ModelFiles, Provider, RecognizeOptions, imgproc::RgbImage,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").canonicalize().expect("仓库根目录")
}

#[test]
#[ignore = "手动诊断：需要真实模型与 onnxruntime.dll"]
fn dump() {
    let only = std::env::var("DUMP_ONLY").unwrap_or_else(|_| "1920x1080".into());
    let root = repo_root();
    let mut cfg = EngineConfig::new(root.join("models/pp-ocrv5-mobile"));
    cfg.models = ModelFiles::ppocrv5_mobile();
    cfg.ort_dll = Some(root.join("vendor/onnxruntime/cpu/onnxruntime.dll"));
    cfg.provider = Provider::Cpu;
    let mut engine = Engine::new(cfg);
    let det =
        featherocr_engine::DetParams { min_area: 0.0, ..featherocr_engine::DetParams::default() };
    let opts = RecognizeOptions {
        det,
        single_char_min_conf: 0.0,
        multi_char_min_conf: 0.0,
        icon_min_conf: 0.0,
        ..RecognizeOptions::default()
    };

    let dir = root.join("test-data").join("screenshots");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("读取数据集目录")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
        .filter(|p| p.file_name().unwrap().to_string_lossy().contains(only.as_str()))
        .collect();
    paths.sort();
    for p in paths {
        let img = image::open(&p).expect("打开截图").to_rgb8();
        let img = RgbImage { width: img.width(), height: img.height(), data: img.into_raw() };
        let res = engine.recognize_rgb(&img, &opts).expect("识别应成功");
        eprintln!(
            "=== {} ({}x{})，{} 框",
            p.file_name().unwrap().to_string_lossy(),
            img.width,
            img.height,
            res.boxes.len()
        );
        for b in &res.boxes {
            let w =
                ((b.quad[1].x - b.quad[0].x).powi(2) + (b.quad[1].y - b.quad[0].y).powi(2)).sqrt();
            let h =
                ((b.quad[3].x - b.quad[0].x).powi(2) + (b.quad[3].y - b.quad[0].y).powi(2)).sqrt();
            let t: String = b.text.chars().take(40).collect();
            eprintln!(
                "  conf {:.2}  {:>4.0}x{:<4.0} area {:>6.0}  chars {:>2}  {t}",
                b.confidence,
                w,
                h,
                w * h,
                b.text.chars().count()
            );
        }
    }
}
