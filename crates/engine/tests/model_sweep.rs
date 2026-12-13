//! 参数扫描实验（手动运行，不进门禁）：
//! `cargo test -p featherocr-engine --release --test model_sweep -- --ignored --nocapture`
//!
//! 在 test-data/screenshots 的已标注图片上对比多组检测/过滤参数，输出：
//! - CER：与 model_screenshots 同口径（行数一致逐行，否则整文）；
//! - F1：字符多重集的精确率/召回率调和平均，不受行序与拆行影响，
//!   用来区分「漏读」（召回低）与「噪声多读」（精确率低）。
//!
//! core = 阈值 < 1.0 的判定图；all = 全部已标注图。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use featherocr_engine::{
    Engine, EngineConfig, ModelFiles, Provider, RecognizeOptions, ctc::edit_distance,
    det::SideLimit, imgproc::RgbImage,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").canonicalize().expect("仓库根目录")
}

fn load_rgb(path: &Path) -> RgbImage {
    let img = image::open(path).expect("打开截图").to_rgb8();
    RgbImage { width: img.width(), height: img.height(), data: img.into_raw() }
}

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

fn parse_gt(png: &Path) -> Option<(Vec<String>, f64)> {
    let text = std::fs::read_to_string(png.with_extension("txt")).ok()?;
    let mut max_cer = 0.20;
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
        lines.push(normalize(t));
    }
    Some((lines, max_cer))
}

fn cer(gt: &[String], hyp: &[String]) -> f64 {
    if gt.len() == hyp.len() {
        let (mut dist, mut total) = (0usize, 0usize);
        for (g, h) in gt.iter().zip(hyp) {
            dist += edit_distance(g, h);
            total += g.chars().count();
        }
        if total == 0 { 0.0 } else { (dist as f64 / total as f64).min(1.0) }
    } else {
        featherocr_engine::ctc::char_error_rate(
            &normalize(&gt.join("\n")),
            &normalize(&hyp.join("\n")),
        )
        .min(1.0)
    }
}

fn bag(lines: &[String]) -> HashMap<char, usize> {
    let mut m = HashMap::new();
    for l in lines {
        for c in l.chars().filter(|c| !c.is_whitespace()) {
            *m.entry(c).or_insert(0) += 1;
        }
    }
    m
}

/// 返回 (precision, recall, f1)。
fn bag_f1(gt: &[String], hyp: &[String]) -> (f64, f64, f64) {
    let (g, h) = (bag(gt), bag(hyp));
    let gt_total: usize = g.values().sum();
    let hyp_total: usize = h.values().sum();
    let overlap: usize = g.iter().map(|(c, n)| (*n).min(h.get(c).copied().unwrap_or(0))).sum();
    let p = if hyp_total == 0 { 1.0 } else { overlap as f64 / hyp_total as f64 };
    let r = if gt_total == 0 { 1.0 } else { overlap as f64 / gt_total as f64 };
    let f1 = if p + r == 0.0 { 0.0 } else { 2.0 * p * r / (p + r) };
    (p, r, f1)
}

fn engine() -> Engine {
    let root = repo_root();
    // SWEEP_MODELSET=v4 切换到 PP-OCRv4 mobile 做对照
    let v4 = std::env::var("SWEEP_MODELSET").as_deref() == Ok("v4");
    let mut cfg = EngineConfig::new(root.join(if v4 {
        "models/pp-ocrv4-mobile"
    } else {
        "models/pp-ocrv5-mobile"
    }));
    cfg.models = if v4 { ModelFiles::ppocrv4_mobile() } else { ModelFiles::ppocrv5_mobile() };
    cfg.ort_dll = Some(root.join("vendor/onnxruntime/cpu/onnxruntime.dll"));
    cfg.provider = Provider::Cpu;
    Engine::new(cfg)
}

fn configs() -> Vec<(String, RecognizeOptions)> {
    let base = RecognizeOptions::default();
    let mut v: Vec<(String, RecognizeOptions)> = vec![("baseline".into(), base)];
    let mut add = |name: &str, f: &dyn Fn(&mut RecognizeOptions)| {
        let mut o = base;
        f(&mut o);
        v.push((name.into(), o));
    };
    add("thresh=0.2", &|o| o.det.thresh = 0.2);
    add("thresh=0.25", &|o| o.det.thresh = 0.25);
    add("thresh=0.4", &|o| o.det.thresh = 0.4);
    add("box_thresh=0.4", &|o| o.det.box_thresh = 0.4);
    add("box_thresh=0.6", &|o| o.det.box_thresh = 0.6);
    add("box_thresh=0.7", &|o| o.det.box_thresh = 0.7);
    add("unclip=1.3", &|o| o.det.unclip_ratio = 1.3);
    add("unclip=1.8", &|o| o.det.unclip_ratio = 1.8);
    add("unclip=2.2", &|o| o.det.unclip_ratio = 2.2);
    add("limit=768", &|o| o.det.limit = SideLimit::Max(768));
    add("limit=1280", &|o| o.det.limit = SideLimit::Max(1280));
    add("limit=1600", &|o| o.det.limit = SideLimit::Max(1600));
    add("limit=min48", &|o| o.det.limit = SideLimit::Min(48));
    add("min_area=80", &|o| o.det.min_area = 80.0);
    add("min_area=300", &|o| o.det.min_area = 300.0);
    add("rec_w480", &|o| o.rec.max_width = 480);
    add("rec_w960", &|o| o.rec.max_width = 960);
    add("rec_w1280", &|o| o.rec.max_width = 1280);
    add("rec_w1920", &|o| o.rec.max_width = 1920);
    add("rec_bucket32", &|o| o.rec.width_bucket = 32);
    add("rec_bucket128", &|o| o.rec.width_bucket = 128);
    add("rec_w1280_unclip1.8", &|o| {
        o.rec.max_width = 1280;
        o.det.unclip_ratio = 1.8;
    });
    add("multi_conf=0.30", &|o| o.multi_char_min_conf = 0.30);
    add("multi_conf=0.70", &|o| o.multi_char_min_conf = 0.70);
    add("single_conf=0.90", &|o| o.single_char_min_conf = 0.90);
    add("icon_off", &|o| o.icon_min_conf = 0.0);
    add("use_cls", &|o| o.use_cls = true);
    for aspect in [1.3_f32, 1.6, 2.2] {
        for conf in [0.90_f32, 0.95, 0.98] {
            add(&format!("icon_a{aspect}_c{conf}"), &|o| {
                o.icon_max_aspect = aspect;
                o.icon_min_conf = conf;
            });
        }
    }
    add("no_filters", &|o| {
        o.single_char_min_conf = 0.0;
        o.multi_char_min_conf = 0.0;
        o.det.min_area = 0.0;
    });
    // 组合网格：检测阈值 × 外扩比例（单项扫描中两者各自有收益）
    for t in [0.2_f32, 0.25, 0.3] {
        for u in [1.1_f32, 1.2, 1.3, 1.4] {
            add(&format!("combo_t{t}_u{u}"), &|o| {
                o.det.thresh = t;
                o.det.unclip_ratio = u;
            });
        }
    }
    // 在 t0.25/u1.3 上叠加其余有收益的单项
    add("combo_t25u13_multi70", &|o| {
        o.det.thresh = 0.25;
        o.det.unclip_ratio = 1.3;
        o.multi_char_min_conf = 0.70;
    });
    add("combo_t25u13_bkt128", &|o| {
        o.det.thresh = 0.25;
        o.det.unclip_ratio = 1.3;
        o.rec.width_bucket = 128;
    });
    add("combo_t25u13_icon98", &|o| {
        o.det.thresh = 0.25;
        o.det.unclip_ratio = 1.3;
        o.icon_min_conf = 0.98;
    });
    add("combo_t25u13_multi70_bkt128", &|o| {
        o.det.thresh = 0.25;
        o.det.unclip_ratio = 1.3;
        o.multi_char_min_conf = 0.70;
        o.rec.width_bucket = 128;
    });
    // 邻域验证：unclip 1.2 附近 × multi_conf 0.6/0.7/0.8（thresh 保持 0.3）
    for u in [1.15_f32, 1.2, 1.25] {
        for m in [0.6_f32, 0.7, 0.8] {
            add(&format!("nb_u{u}_m{m}"), &|o| {
                o.det.unclip_ratio = u;
                o.multi_char_min_conf = m;
            });
        }
    }
    add("nb_u1.2_m0.7_t0.25", &|o| {
        o.det.thresh = 0.25;
        o.det.unclip_ratio = 1.2;
        o.multi_char_min_conf = 0.7;
    });
    add("combo_t25u13_all", &|o| {
        o.det.thresh = 0.25;
        o.det.unclip_ratio = 1.3;
        o.multi_char_min_conf = 0.70;
        o.rec.width_bucket = 128;
        o.icon_min_conf = 0.98;
    });
    v
}

#[test]
#[ignore = "手动实验：需要真实模型与 onnxruntime.dll"]
fn sweep() {
    let dir = repo_root().join("test-data").join("screenshots");
    let mut cases: Vec<(String, RgbImage, Vec<String>, f64)> = Vec::new();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("读取数据集目录")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
        .collect();
    paths.sort();
    for p in paths {
        if let Some((gt, max_cer)) = parse_gt(&p)
            && !gt.is_empty()
        {
            let name = p.file_stem().unwrap().to_string_lossy().replace("shot_", "");
            cases.push((name, load_rgb(&p), gt, max_cer));
        }
    }
    eprintln!("数据集：{} 张（core = 阈值<1.0 的图）", cases.len());

    let filter = std::env::var("SWEEP_ONLY").ok();
    let mut engine = engine();
    let detail = std::env::var_os("SWEEP_DETAIL").is_some();
    eprintln!(
        "{:<18} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>8} {:>6}",
        "config", "CER_all", "CER_core", "F1_all", "F1_core", "P_core", "R_core", "ms", "lines"
    );
    for (name, opts) in configs() {
        if let Some(f) = &filter
            && !name.contains(f.as_str())
        {
            continue;
        }
        let t0 = Instant::now();
        let (mut cer_all, mut cer_core, mut f1_all, mut f1_core) = (0.0, 0.0, 0.0, 0.0);
        let (mut p_core, mut r_core) = (0.0, 0.0);
        let (mut n_all, mut n_core, mut lines_total) = (0usize, 0usize, 0usize);
        for (img_name, img, gt, max_cer) in &cases {
            let res = engine.recognize_rgb(img, &opts).expect("识别应成功");
            let hyp: Vec<String> = res.text.lines().map(normalize).collect();
            let c = cer(gt, &hyp);
            let (p, r, f1) = bag_f1(gt, &hyp);
            if detail {
                eprintln!(
                    "    [{name}] {img_name:<24} CER {c:.3} P {p:.3} R {r:.3} 行 {}/{}",
                    gt.len(),
                    hyp.len()
                );
            }
            lines_total += hyp.len();
            n_all += 1;
            cer_all += c;
            f1_all += f1;
            if *max_cer < 1.0 {
                n_core += 1;
                cer_core += c;
                f1_core += f1;
                p_core += p;
                r_core += r;
            }
        }
        let (na, nc) = (n_all as f64, n_core.max(1) as f64);
        eprintln!(
            "{:<18} {:>8.4} {:>8.4} {:>7.4} {:>7.4} {:>7.4} {:>7.4} {:>8.0} {:>6}",
            name,
            cer_all / na,
            cer_core / nc,
            f1_all / na,
            f1_core / nc,
            p_core / nc,
            r_core / nc,
            t0.elapsed().as_secs_f64() * 1000.0,
            lines_total
        );
    }
}
