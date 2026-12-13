//! 基准测试命令行：用真实模型跑一组图片，输出识别结果、各阶段耗时、字符错误率与进程内存。
//!
//! 用法示例（在仓库根目录）：
//! ```text
//! cargo run -p featherocr-bench --release -- --provider cpu
//! cargo run -p featherocr-bench --release -- --provider dml --dll vendor/onnxruntime/directml/onnxruntime.dll
//! cargo run -p featherocr-bench --release -- --images test-data/screenshots --repeat 10 --save-boxes bench-results/boxes
//! ```
//! 相对路径一律相对于仓库根目录解析。结果记录到 docs/benchmark.md。

#![deny(unsafe_code)]

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use featherocr_engine::{
    DetParams, Engine, EngineConfig, ModelFiles, OptLevel, Provider, RecOptions, RecognizeOptions,
    SessionTuning, ctc::char_error_rate, ctc::edit_distance, det::SideLimit, imgproc::RgbImage,
};
use serde::Serialize;

#[derive(Clone, Copy, ValueEnum)]
enum ProviderArg {
    Cpu,
    Dml,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModelSetArg {
    V5,
    V4,
}

#[derive(Clone, Copy, ValueEnum)]
enum OptArg {
    Disable,
    Basic,
    Extended,
    All,
}

#[derive(Parser)]
#[command(about = "FeatherOCR 基准测试：识别耗时、准确率与内存")]
struct Args {
    /// 图片文件或目录
    #[arg(long, default_value = "crates/engine/tests/fixtures")]
    images: PathBuf,
    /// 模型目录
    #[arg(long, default_value = "models/pp-ocrv5-mobile")]
    models: PathBuf,
    /// 模型套件（决定文件名）
    #[arg(long, default_value = "v5")]
    model_set: ModelSetArg,
    /// onnxruntime.dll 路径
    #[arg(long, default_value = "vendor/onnxruntime/cpu/onnxruntime.dll")]
    dll: PathBuf,
    /// 推理设备
    #[arg(long, default_value = "cpu")]
    provider: ProviderArg,
    /// 算子内并行线程数，默认由 ORT 决定
    #[arg(long)]
    threads: Option<usize>,
    /// 检测输入长边上限
    #[arg(long, default_value_t = 1024)]
    limit: u32,
    /// 预热后重复识别次数（取中位数）
    #[arg(long, default_value_t = 5)]
    repeat: usize,
    /// 启用文本行方向分类
    #[arg(long)]
    cls: bool,
    /// 单字符框置信度过滤阈值（0 = 关闭；默认 0.80，用于过滤图标误检）
    #[arg(long, default_value_t = 0.80)]
    single_char_min_conf: f32,
    /// 多字符框置信度过滤阈值（0 = 关闭；默认 0.70，与引擎默认一致，用于过滤噪声合并框）
    #[arg(long, default_value_t = 0.70)]
    multi_char_min_conf: f32,
    /// 关闭中西文边界补空格（默认开启，用于对比）
    #[arg(long)]
    no_cjk_spaces: bool,
    /// 识别单行最大输入宽度（引擎默认 1280，见 docs/benchmark.md；docs/decisions/0007 为早期 640 的历史决策）
    #[arg(long)]
    rec_max_width: Option<u32>,
    /// 识别批大小（默认 8）
    #[arg(long)]
    rec_batch: Option<usize>,
    /// 识别单批像素预算（N×W×48，默认 61440，与引擎默认一致；越小峰值内存越低）
    #[arg(long)]
    rec_pixel_budget: Option<usize>,
    /// 文本框外扩比例（与引擎默认一致）
    #[arg(long, default_value_t = 1.2)]
    unclip: f32,
    /// 图优化级别，默认 Extended
    #[arg(long)]
    opt: Option<OptArg>,
    /// 开启内存模式
    #[arg(long)]
    mem_pattern: bool,
    /// 关闭环境分配器（改用会话内存池）
    #[arg(long)]
    no_env_alloc: bool,
    /// 把画了识别框的图片保存到该目录
    #[arg(long)]
    save_boxes: Option<PathBuf>,
    /// 把结果写成 JSON
    #[arg(long)]
    json: Option<PathBuf>,
}

#[derive(Serialize)]
struct ImageReport {
    name: String,
    width: u32,
    height: u32,
    boxes: usize,
    first_ms: f32,
    median_ms: f32,
    min_ms: f32,
    det_ms: f32,
    cls_ms: f32,
    rec_ms: f32,
    rec_infer_ms: f32,
    cer: Option<f64>,
    lines_gt: usize,
    lines_ok: Option<usize>,
    text: String,
}

#[derive(Serialize)]
struct Report {
    provider: String,
    dll: String,
    models: String,
    threads: Option<usize>,
    limit: u32,
    repeat: usize,
    unclip: f32,
    mem_pattern: bool,
    env_allocators: bool,
    load_ms: f32,
    mem_baseline_mb: f64,
    mem_after_load_mb: f64,
    mem_peak_mb: f64,
    private_after_load_mb: f64,
    private_baseline_mb: f64,
    private_peak_mb: f64,
    images: Vec<ImageReport>,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("无法定位仓库根目录")
}

fn resolve(p: &Path) -> PathBuf {
    if p.is_absolute() { p.to_path_buf() } else { repo_root().join(p) }
}

fn collect_images(p: &Path) -> Result<Vec<PathBuf>> {
    if p.is_file() {
        return Ok(vec![p.to_path_buf()]);
    }
    anyhow::ensure!(p.is_dir(), "图片路径不存在：{}", p.display());
    let mut files: Vec<PathBuf> = std::fs::read_dir(p)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|f| {
            matches!(
                f.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
                Some("png" | "jpg" | "jpeg" | "bmp")
            )
        })
        .collect();
    files.sort();
    anyhow::ensure!(!files.is_empty(), "目录中没有图片：{}", p.display());
    Ok(files)
}

fn load_rgb(path: &Path) -> Result<RgbImage> {
    let img = image::ImageReader::open(path)
        .with_context(|| format!("打开图片失败：{}", path.display()))?
        .decode()
        .with_context(|| format!("解码图片失败：{}", path.display()))?
        .to_rgb8();
    Ok(RgbImage { width: img.width(), height: img.height(), data: img.into_raw() })
}

fn ground_truth(png: &Path) -> Option<Vec<String>> {
    let txt = png.with_extension("txt");
    let text = std::fs::read_to_string(txt).ok()?;
    // 与 model_screenshots.rs 的 parse_gt 一致：跳过 `#` 注释行（含 `# cer_max=`）。
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.trim_end_matches(['\r']).trim().to_owned())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    Some(lines)
}

/// 与标准答案比较：按行数一致时逐行配对，否则用整体文本的字符错误率。
fn compare(gt: &[String], text: &str) -> (Option<f64>, Option<usize>) {
    if gt.is_empty() {
        return (None, None);
    }
    let hyp: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if hyp.len() == gt.len() {
        let (mut dist, mut total, mut ok) = (0usize, 0usize, 0usize);
        for (g, h) in gt.iter().zip(&hyp) {
            let d = edit_distance(g, h);
            dist += d;
            total += g.chars().count();
            if d * 20 <= g.chars().count() {
                ok += 1; // CER ≤ 0.05
            }
        }
        let cer = if total == 0 { 0.0 } else { dist as f64 / total as f64 };
        return (Some(cer), Some(ok));
    }
    let joined_gt = gt.join("\n");
    let joined_hyp = hyp.join("\n");
    // 行数不一致时用整体文本 CER，上限钳到 1.0（与 model_screenshots.rs 一致）；
    // 不能用 .max(1.0)，否则字全认对、只是拆行不同也会被强制记成 ≥ 1.0。
    let cer = char_error_rate(&joined_gt, &joined_hyp).min(1.0);
    (Some(cer), Some(0))
}

fn median(v: &[f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    if s.len() % 2 == 1 { s[s.len() / 2] } else { (s[s.len() / 2 - 1] + s[s.len() / 2]) / 2.0 }
}

fn save_boxes(img: &RgbImage, result: &featherocr_engine::OcrResult, path: &Path) -> Result<()> {
    let mut out = img.clone();
    for (i, b) in result.boxes.iter().enumerate() {
        for k in 0..4 {
            let (a, c) = (b.quad[k], b.quad[(k + 1) % 4]);
            draw_line(
                &mut out,
                a.x,
                a.y,
                c.x,
                c.y,
                if i % 2 == 0 { [220, 30, 30] } else { [30, 90, 220] },
            );
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let out_path = path.with_file_name(format!(
        "boxes_{}.png",
        path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    ));
    let encoded = image::RgbImage::from_raw(out.width, out.height, out.data.clone())
        .ok_or_else(|| anyhow::anyhow!("内部图像转换失败"))?;
    encoded.save(&out_path).with_context(|| format!("保存失败：{}", out_path.display()))?;
    Ok(())
}

fn draw_line(img: &mut RgbImage, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3]) {
    let steps = ((x1 - x0).abs().max((y1 - y0).abs()).ceil() as usize).max(1);
    for s in 0..=steps {
        let t = s as f32 / steps as f32;
        let (x, y) = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                let (px, py) = (x as i32 + dx, y as i32 + dy);
                if px >= 0 && py >= 0 && (px as u32) < img.width && (py as u32) < img.height {
                    let i = ((py as u32 * img.width + px as u32) * 3) as usize;
                    img.data[i..i + 3].copy_from_slice(&color);
                }
            }
        }
    }
}

#[cfg(windows)]
mod mem {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;

    #[allow(unsafe_code)]
    pub fn snapshot() -> (f64, f64, f64, f64) {
        // (工作集 MB, 峰值工作集 MB, 私有提交 MB, 峰值私有提交 MB)
        let mut c = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        // SAFETY: 传入有效的当前进程伪句柄和足够大的结构体。
        unsafe {
            let _ = GetProcessMemoryInfo(HANDLE(GetCurrentProcess().0), &mut c, c.cb);
        }
        let mb = |v: usize| v as f64 / 1048576.0;
        (
            mb(c.WorkingSetSize),
            mb(c.PeakWorkingSetSize),
            mb(c.PagefileUsage),
            mb(c.PeakPagefileUsage),
        )
    }
}

#[cfg(not(windows))]
mod mem {
    pub fn snapshot() -> (f64, f64, f64, f64) {
        (0.0, 0.0, 0.0, 0.0)
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    let provider = match args.provider {
        ProviderArg::Cpu => Provider::Cpu,
        ProviderArg::Dml => Provider::DirectMl,
    };
    let models = match args.model_set {
        ModelSetArg::V5 => ModelFiles::ppocrv5_mobile(),
        ModelSetArg::V4 => ModelFiles::ppocrv4_mobile(),
    };
    let opt_level = match args.opt {
        None => OptLevel::Extended,
        Some(OptArg::Disable) => OptLevel::Disable,
        Some(OptArg::Basic) => OptLevel::Basic,
        Some(OptArg::Extended) => OptLevel::Extended,
        Some(OptArg::All) => OptLevel::All,
    };
    let dll = resolve(&args.dll);
    let models_dir = resolve(&args.models);
    anyhow::ensure!(dll.is_file(), "找不到 onnxruntime.dll：{}", dll.display());

    let images = collect_images(&resolve(&args.images))?;
    let opts = RecognizeOptions {
        det: DetParams {
            limit: SideLimit::Max(args.limit),
            unclip_ratio: args.unclip,
            ..DetParams::default()
        },
        use_cls: args.cls,
        insert_cjk_spaces: !args.no_cjk_spaces,
        single_char_min_conf: args.single_char_min_conf,
        multi_char_min_conf: args.multi_char_min_conf,
        rec: RecOptions {
            max_width: args.rec_max_width.unwrap_or(RecOptions::default().max_width),
            batch_size: args.rec_batch.unwrap_or(RecOptions::default().batch_size),
            pixel_budget: args.rec_pixel_budget.unwrap_or(RecOptions::default().pixel_budget),
            ..RecOptions::default()
        },
        ..RecognizeOptions::default()
    };
    let cfg = EngineConfig {
        models_dir: models_dir.clone(),
        models,
        ort_dll: Some(dll.clone()),
        provider,
        tuning: SessionTuning {
            intra_threads: args.threads.unwrap_or(0),
            memory_pattern: args.mem_pattern,
            env_allocators: !args.no_env_alloc,
            opt_level,
        },
    };

    let (ws0, _, pv0, _) = mem::snapshot();
    let mut engine = Engine::new(cfg);
    let mut reports: Vec<ImageReport> = Vec::new();
    let mut load_ms = 0.0f32;
    let (mut ws_load, mut pv_load) = (0.0f64, 0.0f64);
    let mut failed = 0usize;

    println!(
        "{:<22} {:>9} {:>4} {:>7} {:>7} {:>6} {:>6} {:>7} {:>6}  识别结果",
        "图片", "尺寸", "框", "首次ms", "中位ms", "最小", "det", "rec推理", "CER"
    );
    for path in &images {
        let img = match load_rgb(path) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("跳过 {}: {e}", path.display());
                failed += 1;
                continue;
            }
        };
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let gt = ground_truth(path);
        let first = match engine.recognize_rgb(&img, &opts) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("识别失败 {}: {e}", path.display());
                failed += 1;
                continue;
            }
        };
        if first.timing.loaded_models {
            load_ms = first.timing.load_ms;
            let (ws, _, pv, _) = mem::snapshot();
            ws_load = ws;
            pv_load = pv;
        }
        let mut runs = Vec::with_capacity(args.repeat);
        let mut last = first.clone();
        for _ in 0..args.repeat {
            last = engine.recognize_rgb(&img, &opts)?;
            runs.push(last.timing.total_ms);
        }
        if let Some(dir) = &args.save_boxes {
            save_boxes(&img, &last, &dir.join(&name))?;
        }
        let (cer, lines_ok) = match &gt {
            Some(g) => compare(g, &last.text),
            None => (None, None),
        };
        let preview: String = last.text.lines().next().unwrap_or("").chars().take(18).collect();
        println!(
            "{:<22} {:>4}x{:<4} {:>4} {:>7.1} {:>7.1} {:>6.1} {:>6.1} {:>7.1} {:>6}  {}",
            name,
            img.width,
            img.height,
            last.boxes.len(),
            first.timing.total_ms,
            median(&runs),
            runs.iter().cloned().fold(f32::MAX, f32::min),
            last.timing.det_ms,
            last.timing.rec_infer_ms,
            cer.map(|c| format!("{:.3}", c)).unwrap_or_else(|| "-".into()),
            preview
        );
        for line in last.text.lines() {
            println!("      │ {line}");
        }
        reports.push(ImageReport {
            name,
            width: img.width,
            height: img.height,
            boxes: last.boxes.len(),
            first_ms: first.timing.total_ms,
            median_ms: median(&runs),
            min_ms: runs.iter().cloned().fold(f32::MAX, f32::min),
            det_ms: last.timing.det_ms,
            cls_ms: last.timing.cls_ms,
            rec_ms: last.timing.rec_ms,
            rec_infer_ms: last.timing.rec_infer_ms,
            cer,
            lines_gt: gt.as_ref().map(Vec::len).unwrap_or(0),
            lines_ok,
            text: last.text.clone(),
        });
    }

    let (ws_peak, _, _, pv_peak) = mem::snapshot();
    engine.unload();
    let (ws_unload, _, pv_unload, _) = mem::snapshot();

    println!();
    println!("模型加载: {load_ms:.1} ms   （{provider:?}, {}）", dll.display());
    println!(
        "内存(MB)  工作集: 基准 {ws0:.0} | 加载后 {ws_load:.0} | 峰值 {ws_peak:.0} | 卸载后 {ws_unload:.0}"
    );
    println!(
        "          私有提交: 基准 {pv0:.0} | 加载后 {pv_load:.0} | 峰值 {pv_peak:.0} | 卸载后 {pv_unload:.0}"
    );
    let cers: Vec<f64> = reports.iter().filter_map(|r| r.cer).collect();
    if !cers.is_empty() {
        let mean = cers.iter().sum::<f64>() / cers.len() as f64;
        let (ok, total_lines) = reports
            .iter()
            .filter_map(|r| r.lines_ok.map(|o| (o, r.lines_gt)))
            .fold((0usize, 0usize), |(a, b), (o, t)| (a + o, b + t));
        println!(
            "平均 CER: {mean:.4}（{} 张）；逐行达标(CER≤0.05) {ok}/{total_lines} 行",
            cers.len()
        );
    }
    if failed > 0 {
        println!("失败 {failed} 张");
    }

    if let Some(json) = &args.json {
        let report = Report {
            provider: format!("{provider:?}"),
            dll: dll.display().to_string(),
            models: models_dir.display().to_string(),
            threads: args.threads,
            limit: args.limit,
            repeat: args.repeat,
            unclip: args.unclip,
            mem_pattern: args.mem_pattern,
            env_allocators: !args.no_env_alloc,
            load_ms,
            mem_baseline_mb: ws0,
            mem_after_load_mb: ws_load,
            mem_peak_mb: ws_peak,
            private_after_load_mb: pv_load,
            private_baseline_mb: pv0,
            private_peak_mb: pv_peak,
            images: reports,
        };
        if let Some(dir) = json.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(json, serde_json::to_string_pretty(&report)?)?;
        println!("结果已写入 {}", json.display());
    }
    if failed > 0 {
        bail!("有 {failed} 张图片处理失败");
    }
    Ok(())
}
