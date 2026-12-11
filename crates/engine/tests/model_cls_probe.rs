//! 方向分类探针（手动运行，不进门禁）：
//! `cargo test -p featherocr-engine --release --test model_cls_probe -- --ignored --nocapture`
//!
//! 方向分类模型输入为 80×160（高×宽）。比较三种预处理在真实截图文本行上的准确率：
//! 每行送「正向」与「旋转 180°」两张图，期望分别判为类 0 与类 1。
//! A = 等比缩放到高 80、居中补零、(v/255-0.5)/0.5；
//! B = 直接拉伸到 160×80、(v/255-0.5)/0.5；
//! C = 直接拉伸到 160×80、ImageNet 均值方差。

use std::path::{Path, PathBuf};

use featherocr_engine::{
    DetParams, Provider, RecOptions, Runtime, SessionTuning,
    ctc::Decoder,
    det::Detector,
    imgproc::{self, RgbImage},
    rec::Recognizer,
};
use ort::value::Tensor;

const H: usize = 80;
const W: usize = 160;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").canonicalize().expect("仓库根目录")
}

fn rotate180(img: &RgbImage) -> RgbImage {
    let n = (img.width * img.height) as usize;
    let mut data = vec![0u8; n * 3];
    for i in 0..n {
        let j = n - 1 - i;
        data[j * 3..j * 3 + 3].copy_from_slice(&img.data[i * 3..i * 3 + 3]);
    }
    RgbImage { width: img.width, height: img.height, data }
}

/// 返回 CHW f32 张量数据。
fn prep(img: &RgbImage, variant: char) -> Vec<f32> {
    let plane = H * W;
    let mut out = vec![0f32; plane * 3];
    let (mean, std) = match variant {
        'C' => ([0.485f32, 0.456, 0.406], [0.229f32, 0.224, 0.225]),
        _ => ([0.5; 3], [0.5; 3]),
    };
    let (resized, x0) = if variant == 'A' {
        let tw = ((img.width.max(1) as f32 / img.height.max(1) as f32) * H as f32)
            .ceil()
            .clamp(1.0, W as f32) as u32;
        (imgproc::resize_bilinear(img, tw, H as u32), (W - tw as usize) / 2)
    } else {
        (imgproc::resize_bilinear(img, W as u32, H as u32), 0)
    };
    for y in 0..H {
        for x in 0..resized.width as usize {
            let i = (y * resized.width as usize + x) * 3;
            for c in 0..3 {
                out[c * plane + y * W + x0 + x] =
                    (resized.data[i + c] as f32 / 255.0 - mean[c]) / std[c];
            }
        }
    }
    out
}

#[test]
#[ignore = "手动实验：需要真实模型与 onnxruntime.dll"]
fn probe() {
    let root = repo_root();
    let models = root.join("models/pp-ocrv5-mobile");
    let runtime = Runtime::init(
        Provider::Cpu,
        Some(&root.join("vendor/onnxruntime/cpu/onnxruntime.dll")),
        SessionTuning::default(),
    )
    .expect("初始化 ORT");
    let mut det = Detector::new(
        runtime.load_model(&models.join("ch_PP-OCRv5_det_mobile.onnx")).expect("det"),
    );
    let dict = std::fs::read_to_string(models.join("ppocrv5_dict.txt")).expect("dict");
    let mut rec = Recognizer::new(
        runtime.load_model(&models.join("ch_PP-OCRv5_rec_mobile.onnx")).expect("rec"),
        Decoder::from_dict_text(&dict, true),
    );
    let mut cls = runtime
        .load_model(&models.join("ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx"))
        .expect("cls");

    let dir = root.join("test-data").join("screenshots");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("读取数据集目录")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
        .collect();
    paths.sort();

    // 收集真实文本行裁剪：识别置信度 >= 0.95、>= 4 字符、宽高比 >= 3
    let mut crops: Vec<RgbImage> = Vec::new();
    for p in &paths {
        let img = image::open(p).expect("打开截图").to_rgb8();
        let img = RgbImage { width: img.width(), height: img.height(), data: img.into_raw() };
        let (dets, _) = det.run(&img, &DetParams::default()).expect("det");
        let rects: Vec<_> = dets.iter().map(|d| d.rect).collect();
        let (lines, _) = rec.recognize(&img, &rects, &[], &RecOptions::default()).expect("rec");
        for (r, l) in rects.iter().zip(&lines) {
            let (w, h) = (r.width.ceil().max(1.0) as u32, r.height.ceil().max(1.0) as u32);
            if l.confidence >= 0.95 && l.text.chars().count() >= 4 && w >= 3 * h {
                crops.push(imgproc::crop_rotated(&img, *r, w, h));
            }
        }
    }
    eprintln!("文本行样本：{} 条（每条正向 + 旋转180°各一次）", crops.len());
    assert!(!crops.is_empty());

    for variant in ['A', 'B', 'C'] {
        let (mut up_ok, mut rot_ok) = (0usize, 0usize);
        for crop in &crops {
            for (rotated, counter) in [(false, &mut up_ok), (true, &mut rot_ok)] {
                let src = if rotated { rotate180(crop) } else { crop.clone() };
                let data = prep(&src, variant);
                let input = Tensor::from_array(([1usize, 3, H, W], data.into_boxed_slice()))
                    .expect("tensor");
                let outputs = cls.run(ort::inputs![input]).expect("cls run");
                let (_, probs) = outputs[0].try_extract_tensor::<f32>().expect("extract");
                let flip = probs[1] > probs[0];
                if flip == rotated {
                    *counter += 1;
                }
            }
        }
        let n = crops.len() as f64;
        eprintln!(
            "变体 {variant}: 正向判对 {:.1}%  旋转判对 {:.1}%",
            up_ok as f64 / n * 100.0,
            rot_ok as f64 / n * 100.0
        );
    }
}
