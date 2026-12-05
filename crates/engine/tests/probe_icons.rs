//! 临时探针：打印真实截图的逐框数据（文本/置信度/几何），用于定图标过滤阈值。用完即删。
use std::path::{Path, PathBuf};

use featherocr_engine::{
    Engine, EngineConfig, ModelFiles, Provider, RecognizeOptions, det::DetParams, det::SideLimit,
    det::det_input_size, imgproc::RgbImage,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").canonicalize().expect("repo root")
}

fn load_rgb(path: &std::path::Path) -> RgbImage {
    let img = image::open(path).expect("open").to_rgb8();
    RgbImage { width: img.width(), height: img.height(), data: img.into_raw() }
}

#[test]
#[ignore = "临时探针，用完删除"]
fn probe_icon_boxes() {
    let root = repo_root();
    let mut cfg = EngineConfig::new(root.join("models/pp-ocrv5-mobile"));
    cfg.models = ModelFiles::ppocrv5_mobile();
    cfg.ort_dll = Some(root.join("vendor/onnxruntime/cpu/onnxruntime.dll"));
    cfg.provider = Provider::Cpu;
    let mut engine = Engine::new(cfg);
    let dir = root.join("test-data").join("screenshots");
    let mut names: Vec<String> = Vec::new();
    for e in std::fs::read_dir(&dir).expect("read dir").flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) == Some("png") {
            names.push(p.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    names.sort();
    let mut out = String::new();
    for name in &names {
        let path = dir.join(name);
        let img = load_rgb(&path);
        if name.contains("1600x650") || name.contains("920x160") || name.contains("1920x45") {
            let res = engine.recognize_rgb(&img, &RecognizeOptions::default()).expect("recognize");
            eprintln!("== {name} reading order ==");
            for (i, b) in res.boxes.iter().enumerate() {
                let xs = [b.quad[0].x, b.quad[1].x, b.quad[2].x, b.quad[3].x];
                let ys = [b.quad[0].y, b.quad[1].y, b.quad[2].y, b.quad[3].y];
                let x0 = xs.iter().cloned().fold(f32::INFINITY, f32::min);
                let x1 = xs.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                let y0 = ys.iter().cloned().fold(f32::INFINITY, f32::min);
                let y1 = ys.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                eprintln!(
                    "  [{i}] x[{x0:.1},{x1:.1}] y[{y0:.1},{y1:.1}] conf={:.2} {:?}",
                    b.confidence, b.text
                );
            }
            continue;
        }
        let (rw, rh) = det_input_size(img.width, img.height, DetParams::default().limit);
        let sx = rw as f32 / img.width as f32;
        let sy = rh as f32 / img.height as f32;
        let res = engine.recognize_rgb(&img, &RecognizeOptions::default()).expect("recognize");
        out.push_str(&format!(
            "== {} {}x{} det {}x{} scale {:.3}/{:.3} boxes {}\n",
            name,
            img.width,
            img.height,
            rw,
            rh,
            sx,
            sy,
            res.boxes.len()
        ));
        let mut rows: Vec<(f32, String)> = Vec::new();
        for b in &res.boxes {
            let xs = [b.quad[0].x, b.quad[1].x, b.quad[2].x, b.quad[3].x];
            let ys = [b.quad[0].y, b.quad[1].y, b.quad[2].y, b.quad[3].y];
            let w = xs.iter().cloned().fold(f32::NEG_INFINITY, f32::max)
                - xs.iter().cloned().fold(f32::INFINITY, f32::min);
            let h = ys.iter().cloned().fold(f32::NEG_INFINITY, f32::max)
                - ys.iter().cloned().fold(f32::INFINITY, f32::min);
            let area = w * h;
            let area_det = area * sx * sy;
            let aspect = w.max(h) / w.min(h).max(0.001);
            let nch = b.text.chars().count();
            rows.push((
                area_det,
                format!(
                    "  conf={:.2} {:>6.1}x{:>5.1} area={:>7.0} area_det={:>6.1} aspect={:.2} chars={} {:?}\n",
                    b.confidence, w, h, area, area_det, aspect, nch, b.text
                ),
            ));
        }
        rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, line) in rows {
            out.push_str(&line);
        }
    }
    std::fs::write(root.join("probe_icons.txt"), &out).expect("write probe output");
    eprintln!("probe done: {} images, output in probe_icons.txt", names.len());
}
