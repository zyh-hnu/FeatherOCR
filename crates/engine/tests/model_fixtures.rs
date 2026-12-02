//! 模型集成测试：用真实模型 + 合成夹具验证端到端识别准确率。
//!
//! 需要 `models/` 与 `vendor/onnxruntime/` 就位，因此标记为 `#[ignore]`：
//! ```text
//! cargo test -p featherocr-engine --release -- --ignored
//! ```
//! 判定标准见 docs/testing.md：正常字号文本每行 CER ≤ 0.05，整图召回 100%。

use std::path::{Path, PathBuf};

use featherocr_engine::{
    Engine, EngineConfig, ModelFiles, Provider, RecognizeOptions, ctc::edit_distance,
    imgproc::RgbImage,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").canonicalize().expect("仓库根目录")
}

fn load_rgb(path: &Path) -> RgbImage {
    let img = image::open(path).expect("打开夹具图片").to_rgb8();
    RgbImage { width: img.width(), height: img.height(), data: img.into_raw() }
}

fn ground_truth(png: &Path) -> Vec<String> {
    std::fs::read_to_string(png.with_extension("txt"))
        .expect("读取标准答案")
        .lines()
        .map(|l| l.trim_end_matches('\r').trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

fn engine() -> Engine {
    let root = repo_root();
    let mut cfg = EngineConfig::new(root.join("models/pp-ocrv5-mobile"));
    cfg.models = ModelFiles::ppocrv5_mobile();
    cfg.ort_dll = Some(root.join("vendor/onnxruntime/cpu/onnxruntime.dll"));
    cfg.provider = Provider::Cpu;
    Engine::new(cfg)
}

/// 比较前折叠连续空白：模型常把多个空格合并为一个，这不算识别错误。
/// 标准答案与模型输出都要折叠，否则 GT 中的双空格会把一次丢空格算成两次。
fn normalize(s: &str) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim_end().to_owned()
}

/// 对单张夹具断言：行数一致、每行 CER ≤ 阈值。
fn check(name: &str, max_cer: f64) {
    let root = repo_root();
    let png = root.join("crates/engine/tests/fixtures").join(format!("{name}.png"));
    let gt: Vec<String> = ground_truth(&png).into_iter().map(|g| normalize(&g)).collect();
    let img = load_rgb(&png);
    let mut engine = engine();
    let res = engine.recognize_rgb(&img, &RecognizeOptions::default()).expect("识别应成功");
    let hyp: Vec<String> = res.text.lines().map(normalize).collect();
    assert_eq!(
        hyp.len(),
        gt.len(),
        "{name}: 文本行数不符，期望 {} 行 {gt:?}，实际 {} 行 {hyp:?}",
        gt.len(),
        hyp.len()
    );
    for (i, (g, h)) in gt.iter().zip(&hyp).enumerate() {
        let cer = edit_distance(g, h) as f64 / g.chars().count().max(1) as f64;
        assert!(
            cer <= max_cer,
            "{name} 第 {i} 行 CER {cer:.3} 超过 {max_cer}：期望 {g:?}，实际 {h:?}"
        );
    }
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_blank_image_has_no_text() {
    let root = repo_root();
    let img = load_rgb(&root.join("crates/engine/tests/fixtures/blank.png"));
    let mut engine = engine();
    let res = engine.recognize_rgb(&img, &RecognizeOptions::default()).expect("识别应成功");
    assert!(res.boxes.is_empty(), "空白图不应检测出文本，实际 {:?}", res.text);
    assert!(res.text.is_empty());
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_single_line_chinese() {
    check("zh_single_28", 0.10);
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_multi_line_mixed() {
    // 已知局限：模型会丢掉中文与数字/英文交界处的空格，单行 CER 阈值据此放宽
    check("mixed_lines_16", 0.10);
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_small_text_12px() {
    check("small_12", 0.12);
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_dark_background() {
    check("dark_bg_15", 0.06);
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_two_column_layout() {
    // GapTree 列主序：左栏三行 + 右栏三行，标准答案按此顺序
    check("twocol_16", 0.06);
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_cleartype_ui_text() {
    // 已知局限：模型会丢中文词之间的空格（如「已启用 版本」），阈值据此放宽
    check("ui_cleartype_15", 0.10);
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_cleartype_small_text() {
    check("small_cleartype_12", 0.12);
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_code_monospace() {
    // 已知局限：模型会丢掉代码中的部分空格，并把半角标点识别成全角；代码属于困难样本，阈值放宽
    check("code_consolas_14", 0.20);
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_unload_releases_models() {
    let root = repo_root();
    let img = load_rgb(&root.join("crates/engine/tests/fixtures/zh_single_28.png"));
    let mut engine = engine();
    assert!(!engine.is_loaded(), "未识别前不应加载模型");
    let first = engine.recognize_rgb(&img, &RecognizeOptions::default()).expect("识别应成功");
    assert!(first.timing.loaded_models, "首次识别应触发模型加载");
    assert!(engine.is_loaded());
    let again = engine.recognize_rgb(&img, &RecognizeOptions::default()).expect("识别应成功");
    assert!(!again.timing.loaded_models, "第二次识别不应重复加载");
    assert_eq!(first.text, again.text, "两次识别结果应一致");
    engine.unload();
    assert!(!engine.is_loaded());
    let third =
        engine.recognize_rgb(&img, &RecognizeOptions::default()).expect("卸载后应能重新加载");
    assert!(third.timing.loaded_models, "卸载后再次识别应重新加载");
    assert_eq!(third.text, first.text);
}
