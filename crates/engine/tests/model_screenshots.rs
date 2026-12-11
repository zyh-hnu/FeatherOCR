//! 真实截图数据集测试：`test-data/screenshots/*.png` + 同名 `.txt`（人工标注）。
//!
//! 需要真实模型与 onnxruntime.dll，标记为 `#[ignore]`，与合成夹具同一套触发方式：
//! `powershell -File tools/test.ps1`（模型测试一并跑）。
//! 目录不存在或没有已标注图片时整测跳过——CI 上因此恒绿，本地有数据集即生效。
//!
//! 标注格式（与合成夹具一致，见 docs/testing.md）：
//! - 每行一个视觉文本行，按阅读顺序（多栏先左栏后右栏）；
//! - 首行可写 `# cer_max=0.30` 放宽该图的阈值（默认 0.20，困难样本按需放宽）；
//! - 未标注（无 .txt）的图片不参与评测，仅由 `featherocr-bench --images` 计耗时。
//!
//! 判定：识别行数与标注一致时逐行 CER；行数不一致时整文 CER（换行计入编辑距离）。
//! 噪声敏感：行数不一致本身说明检测/排版行为变化，通常就值得看一眼。

use std::path::{Path, PathBuf};

use featherocr_engine::{
    Engine, EngineConfig, ModelFiles, Provider, RecognizeOptions, ctc::edit_distance,
    imgproc::RgbImage,
};

/// 默认单图 CER 阈值（真实截图含小字/特殊字体/图标混排，比合成夹具放宽）。
const DEFAULT_MAX_CER: f64 = 0.20;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").canonicalize().expect("仓库根目录")
}

fn load_rgb(path: &Path) -> RgbImage {
    let img = image::open(path).expect("打开截图").to_rgb8();
    RgbImage { width: img.width(), height: img.height(), data: img.into_raw() }
}

/// 与 model_fixtures.rs 相同的空白折叠：模型把多个空格合并为一个不算错误。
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

/// 解析标注文件：首行 `# cer_max=<数值>` 覆盖阈值；其余非空、非 `#` 行是标准答案。
/// 没有同名 .txt 时返回 `None`（该图未标注，不参与评测）。
fn parse_gt(png: &Path) -> Option<(Vec<String>, f64)> {
    let text = std::fs::read_to_string(png.with_extension("txt")).ok()?;
    let mut max_cer = DEFAULT_MAX_CER;
    let mut lines = Vec::new();
    for line in text.lines() {
        let t = line.trim_end_matches('\r').trim();
        if t.is_empty() {
            continue;
        }
        if let Some(v) = t.strip_prefix("# cer_max=") {
            if let Ok(v) = v.trim().parse::<f64>() {
                max_cer = v;
            }
            continue;
        }
        if t.starts_with('#') {
            continue;
        }
        lines.push(t.to_owned());
    }
    Some((lines, max_cer))
}

/// 行数一致时逐行 CER；行数不一致时按空白归一化后的整文 CER——测**文本保真度**，
/// 不惩罚检测/排版把一行拆成多行（拆行本身由测试日志的行数记录）。
/// 图标误检、截断、漏识别等真实错误仍如实计入。
fn cer(gt: &[String], hyp: &[String]) -> f64 {
    if gt.len() == hyp.len() {
        let (mut dist, mut total) = (0usize, 0usize);
        for (g, h) in gt.iter().zip(hyp) {
            dist += edit_distance(g, h);
            total += g.chars().count();
        }
        // 与整文口径一致封顶 1.0：否则行数恰好相等但顺序不同的图会算出 >1 的 CER
        if total == 0 { 0.0 } else { (dist as f64 / total as f64).min(1.0) }
    } else {
        featherocr_engine::ctc::char_error_rate(
            &normalize(&gt.join("\n")),
            &normalize(&hyp.join("\n")),
        )
        .min(1.0)
    }
}

fn engine() -> Engine {
    let root = repo_root();
    let mut cfg = EngineConfig::new(root.join("models/pp-ocrv5-mobile"));
    cfg.models = ModelFiles::ppocrv5_mobile();
    cfg.ort_dll = Some(root.join("vendor/onnxruntime/cpu/onnxruntime.dll"));
    cfg.provider = Provider::Cpu;
    Engine::new(cfg)
}

#[test]
#[ignore = "需要真实模型与 onnxruntime.dll"]
fn model_real_screenshots() {
    let dir = repo_root().join("test-data").join("screenshots");
    if !dir.is_dir() {
        eprintln!("跳过：{} 不存在（真实截图数据集未收集，见 docs/testing.md）", dir.display());
        return;
    }
    let mut cases: Vec<(PathBuf, Vec<String>, f64)> = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("读取数据集目录").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase)
            != Some("png".into())
        {
            continue;
        }
        if let Some((gt, max_cer)) = parse_gt(&path) {
            // 空白图/无字图没有标准答案行，没有评测意义
            if gt.is_empty() {
                continue;
            }
            cases.push((path, gt.into_iter().map(|g| normalize(&g)).collect(), max_cer));
        }
    }
    if cases.is_empty() {
        eprintln!("跳过：{} 无已标注（.txt）的截图", dir.display());
        return;
    }
    eprintln!("真实截图数据集：{} 张已标注", cases.len());
    let mut engine = engine();
    let mut failures: Vec<String> = Vec::new();
    let mut worst = 0.0f64;
    for (png, gt, max_cer) in &cases {
        let img = load_rgb(png);
        let res = engine.recognize_rgb(&img, &RecognizeOptions::default()).expect("识别应成功");
        let hyp: Vec<String> = res.text.lines().map(normalize).collect();
        let value = cer(gt, &hyp);
        eprintln!(
            "  {} CER {value:.4}（阈值 {max_cer}，{} 行 GT / {} 行识别）",
            png.file_name().unwrap().to_string_lossy(),
            gt.len(),
            hyp.len()
        );
        if value > *max_cer {
            failures.push(format!(
                "{} CER {value:.4} 超过阈值 {max_cer}\n  GT:  {gt:?}\n  识别: {hyp:?}",
                png.display()
            ));
        }
        worst = worst.max(value);
    }
    if failures.is_empty() {
        eprintln!("真实截图全部通过：{} 张，最差 CER {worst:.4}", cases.len());
    } else {
        for f in &failures {
            eprintln!("未达标：\n{f}");
        }
        panic!("{} 张真实截图未达标（共 {} 张）", failures.len(), cases.len());
    }
}
