//! FeatherOCR 引擎核心。
//!
//! 职责边界：
//! - 只接收内存中的图像像素（不做屏幕捕获、不读文件、不碰界面）
//! - 只输出结构化的文本块列表（不写剪贴板、不出弹窗）
//!
//! 对外入口是 [`Engine`]：先 [`Engine::new`]（不加载模型，瞬间返回），再在需要时
//! [`Engine::recognize_rgb`] / [`Engine::recognize_bgra`]（首次调用自动加载模型），
//! 空闲时 [`Engine::unload`] 释放内存。

#![deny(unsafe_code)]

pub mod ccl;
pub mod cls;
pub mod ctc;
pub mod det;
pub mod geom;
pub mod imgproc;
pub mod layout;
pub mod post;
pub mod rec;
pub mod session;

use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;

use crate::imgproc::RgbImage;

pub use det::DetParams;
pub use rec::RecOptions;
pub use session::{OptLevel, Provider, Runtime, SessionTuning};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 识别出的一个文本块（原图坐标）。
#[derive(Debug, Clone, PartialEq)]
pub struct TextBox {
    /// 四个角：水平文本时依次为 左上、右上、右下、左下。
    pub quad: [geom::Point; 4],
    pub text: String,
    pub confidence: f32,
}

/// 各阶段耗时（毫秒）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Timing {
    /// 是否在本次调用中加载了模型（此时 total 包含加载时间）。
    pub loaded_models: bool,
    pub load_ms: f32,
    pub det_ms: f32,
    pub cls_ms: f32,
    pub rec_ms: f32,
    /// 识别中的预处理（裁剪、缩放）耗时。
    pub rec_pre_ms: f32,
    /// 识别中的推理与解码耗时。
    pub rec_infer_ms: f32,
    pub post_ms: f32,
    pub total_ms: f32,
}

/// 一次识别的完整结果。
#[derive(Debug, Clone, PartialEq)]
pub struct OcrResult {
    /// 按阅读顺序排列。
    pub boxes: Vec<TextBox>,
    /// 所有文本按行拼接（每块一行）。
    pub text: String,
    pub timing: Timing,
}

/// 识别选项。
///
/// `insert_cjk_spaces` 默认开启：模型常丢中西文边界的空格，实测开启后
/// 夹具集平均 CER 从 0.066 降到 0.050（见 docs/decisions/0009）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecognizeOptions {
    pub det: DetParams,
    /// 是否启用文本行 180° 方向分类。
    pub use_cls: bool,
    pub rec: RecOptions,
    /// 是否在中西文边界补空格（见 `post` 模块）。
    pub insert_cjk_spaces: bool,
    /// 单字符识别结果的最低置信度：解码为单个字符且置信度低于该值时丢弃
    /// （图标噪声常被识别为单个低置信度字符；探针实测真单字符置信度 ≥ 0.95，见 docs/benchmark.md 弱点 1）。
    /// 0.0 = 不过滤。
    pub single_char_min_conf: f32,
    /// 多字符识别结果的最低置信度：低于该值的多字符框丢弃（图标+文本粘连或
    /// 噪声合并框常表现为多字符低置信度，如任务栏 "+小 eG" ≈0.42；数据集中
    /// 无真实多字符文本置信度低于 0.50）。
    /// 0.0 = 不过滤。
    pub multi_char_min_conf: f32,
    /// 图标样噪声过滤（≤2 字符、近似方形的框）：长宽比小于该值且置信度低于
    /// `icon_min_conf` 时丢弃。整屏图诊断：`← → 回 跆 可山 ④☆` 等图标被识别成
    /// 中等置信度的短文本。`icon_min_conf = 0.0` 关闭。
    pub icon_max_aspect: f32,
    pub icon_min_conf: f32,
}

impl Default for RecognizeOptions {
    fn default() -> Self {
        Self {
            det: DetParams::default(),
            use_cls: false,
            rec: RecOptions::default(),
            insert_cjk_spaces: true,
            single_char_min_conf: 0.80,
            // 真实截图扫描（2026-12-13）：0.50→0.70 配合 unclip 1.2，0.6–0.7 为平台区；
            // 0.8 在 unclip 1.25 下失稳，取 0.70 留余量。
            multi_char_min_conf: 0.70,
            // 真实截图扫描（2026-12-11）：2.2/0.95 使 CER_core 0.1337→0.1249、F1_core 0.9581→0.9608
            icon_max_aspect: 2.2,
            icon_min_conf: 0.95,
        }
    }
}

/// 模型文件名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFiles {
    pub det: String,
    pub rec: String,
    pub dict: String,
    /// 方向分类模型；为 `None` 时不加载，`use_cls` 也不生效。
    pub cls: Option<String>,
}

impl ModelFiles {
    /// PP-OCRv5 mobile 中文模型（由 `tools/fetch-models.ps1` 下载）。
    pub fn ppocrv5_mobile() -> Self {
        Self {
            det: "ch_PP-OCRv5_det_mobile.onnx".into(),
            rec: "ch_PP-OCRv5_rec_mobile.onnx".into(),
            dict: "ppocrv5_dict.txt".into(),
            cls: Some("ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx".into()),
        }
    }

    /// PP-OCRv4 mobile 中文模型（对比用）。
    pub fn ppocrv4_mobile() -> Self {
        Self {
            det: "ch_PP-OCRv4_det_mobile.onnx".into(),
            rec: "ch_PP-OCRv4_rec_mobile.onnx".into(),
            dict: "ppocr_keys_v1.txt".into(),
            cls: None,
        }
    }
}

/// 引擎配置。
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// 模型所在目录。
    pub models_dir: PathBuf,
    pub models: ModelFiles,
    /// `onnxruntime.dll` 路径；`None` 表示由 `ORT_DYLIB_PATH` 或系统搜索路径决定。
    pub ort_dll: Option<PathBuf>,
    pub provider: Provider,
    pub tuning: SessionTuning,
}

impl EngineConfig {
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        Self {
            models_dir: models_dir.into(),
            models: ModelFiles::ppocrv5_mobile(),
            ort_dll: None,
            provider: Provider::Cpu,
            tuning: SessionTuning::default(),
        }
    }

    pub fn model_path(&self, name: &str) -> PathBuf {
        self.models_dir.join(name)
    }
}

struct Loaded {
    det: det::Detector,
    rec: rec::Recognizer,
    cls: Option<cls::Classifier>,
}

/// 跨调用复用的整图缓冲（由调用方持有：app 的 worker 线程长期保存一个，
/// 每次识别传入；引擎单线程串行访问，无并发问题）。
#[derive(Debug)]
pub struct Scratch {
    /// 完整 RGB 图（识别用）。
    pub rgb: RgbImage,
    /// 检测输入图（已按 det 输入尺寸缩小）。
    pub det_rgb: RgbImage,
}

impl Default for Scratch {
    fn default() -> Self {
        Self {
            rgb: RgbImage { width: 0, height: 0, data: Vec::new() },
            det_rgb: RgbImage { width: 0, height: 0, data: Vec::new() },
        }
    }
}

/// OCR 引擎。模型按需加载、可随时卸载。
pub struct Engine {
    config: EngineConfig,
    /// 进程内常驻的 ORT 环境（首次加载模型时创建，之后不再释放）。
    runtime: Option<Runtime>,
    loaded: Option<Loaded>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("loaded", &self.is_loaded())
            .field("config", &self.config)
            .finish()
    }
}

impl Engine {
    /// 创建引擎，不加载任何模型。
    pub fn new(config: EngineConfig) -> Self {
        Self { config, runtime: None, loaded: None }
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded.is_some()
    }

    /// 加载模型（已加载时不做任何事）。
    ///
    /// `use_cls`：false 时不加载/不创建方向分类会话（截图文字基本为正，默认关闭，
    /// 见 docs/decisions/0006）；省一次模型加载与内存。若已加载且后续第一次需要 cls，
    /// 则补建 cls 会话。
    pub fn load(&mut self, use_cls: bool) -> Result<()> {
        if let Some(loaded) = self.loaded.as_mut() {
            if use_cls
                && loaded.cls.is_none()
                && let (Some(name), Some(runtime)) =
                    (&self.config.models.cls, self.runtime.as_ref())
            {
                loaded.cls =
                    Some(cls::Classifier::new(runtime.load_model(&self.config.model_path(name))?));
            }
            return Ok(());
        }
        let cfg = &self.config;
        // 先检查文件，再初始化运行时：模型缺失时给出明确错误，且不触碰 ONNX Runtime
        let mut required = vec![&cfg.models.det, &cfg.models.rec, &cfg.models.dict];
        if use_cls {
            required.extend(cfg.models.cls.iter());
        }
        for name in &required {
            let path = cfg.model_path(name);
            anyhow::ensure!(path.is_file(), "模型文件不存在：{}", path.display());
        }
        let runtime = match self.runtime.take() {
            Some(r) => r,
            None => Runtime::init(cfg.provider, cfg.ort_dll.as_deref(), cfg.tuning)?,
        };
        let det = det::Detector::new(runtime.load_model(&cfg.model_path(&cfg.models.det))?);
        let rec = rec::Recognizer::new(
            runtime.load_model(&cfg.model_path(&cfg.models.rec))?,
            ctc::Decoder::from_dict_text(
                &std::fs::read_to_string(cfg.model_path(&cfg.models.dict))
                    .map_err(|e| anyhow::anyhow!("读取字典失败：{e}"))?,
                true,
            ),
        );
        let cls = if use_cls {
            match &cfg.models.cls {
                Some(name) => {
                    Some(cls::Classifier::new(runtime.load_model(&cfg.model_path(name))?))
                }
                None => None,
            }
        } else {
            None
        };
        // ORT 环境进程内只能创建一次，必须常驻；它本身几乎不占内存
        self.runtime = Some(runtime);
        self.loaded = Some(Loaded { det, rec, cls });
        Ok(())
    }

    /// 卸载模型，释放模型占用的内存。引擎可再次使用（下次识别时重新加载）。
    /// ORT 环境与 dll 保留在进程内。
    pub fn unload(&mut self) {
        self.loaded = None;
    }

    /// 识别 Windows 屏幕捕获格式的 BGRA 图像。
    ///
    /// 检测输入直接从 BGRA 缓冲双线性缩小（省一次全图 RGB 中间分配与一遍整图遍历）；
    /// 识别（内容）路径仍使用完整 RGB 图以获得最佳小字精度。
    /// 等价于 `recognize_bgra_with(..., &mut Scratch::default())`（每次新建缓冲）。
    pub fn recognize_bgra(
        &mut self,
        width: u32,
        height: u32,
        stride: u32,
        bgra: &[u8],
        opts: &RecognizeOptions,
    ) -> Result<OcrResult> {
        let mut scratch = Scratch::default();
        self.recognize_bgra_with(width, height, stride, bgra, opts, &mut scratch)
    }

    /// 同 [`Self::recognize_bgra`]，但复用调用方持有的 `scratch` 缓冲
    /// （容量按历史最大值增长，避免每次识别反复 malloc 整图 RGB / 检测图）。
    pub fn recognize_bgra_with(
        &mut self,
        width: u32,
        height: u32,
        stride: u32,
        bgra: &[u8],
        opts: &RecognizeOptions,
        scratch: &mut Scratch,
    ) -> Result<OcrResult> {
        imgproc::bgra_to_rgb_into(width, height, stride, bgra, &mut scratch.rgb);
        let (rw, rh) = det::det_input_size(width, height, opts.det.limit);
        imgproc::bgra_to_rgb_downscaled_into(
            width,
            height,
            stride,
            bgra,
            rw,
            rh,
            &mut scratch.det_rgb,
        );
        self.recognize_inner(&scratch.rgb, Some(&scratch.det_rgb), width, height, opts)
    }

    /// 识别一张 RGB 图像。首次调用会加载模型。
    pub fn recognize_rgb(
        &mut self,
        image: &imgproc::RgbImage,
        opts: &RecognizeOptions,
    ) -> Result<OcrResult> {
        self.recognize_inner(image, None, 0, 0, opts)
    }

    /// 识别核心；`det_pre` 提供时检测跳过内部缩放（尺寸已由调用方生成）。
    fn recognize_inner(
        &mut self,
        image: &imgproc::RgbImage,
        det_pre: Option<&imgproc::RgbImage>,
        src_width: u32,
        src_height: u32,
        opts: &RecognizeOptions,
    ) -> Result<OcrResult> {
        let t0 = Instant::now();
        let loaded_models = self.loaded.is_none();
        self.load(opts.use_cls)?;
        let t1 = Instant::now();
        let Some(l) = self.loaded.as_mut() else {
            anyhow::bail!("模型加载后仍不可用");
        };

        let (dets, det_t) = match det_pre {
            Some(det_img) => l.det.run_scaled(det_img, src_width, src_height, &opts.det, None)?,
            None => l.det.run(image, &opts.det)?,
        };
        let rects: Vec<geom::RotatedRect> = dets.iter().map(|d| d.rect).collect();

        let t2 = Instant::now();
        let mut flip = vec![false; rects.len()];
        if opts.use_cls
            && let Some(cls) = l.cls.as_mut()
        {
            let crops: Vec<_> = rects
                .iter()
                .map(|r| {
                    imgproc::crop_rotated(
                        image,
                        *r,
                        r.width.ceil().clamp(1.0, 8192.0) as u32,
                        r.height.ceil().clamp(1.0, 8192.0) as u32,
                    )
                })
                .collect();
            flip = cls.needs_flip(&crops)?;
        }
        let t3 = Instant::now();

        let (lines, rec_t) = l.rec.recognize(image, &rects, &flip, &opts.rec)?;
        let t4 = Instant::now();

        let order = layout::reading_order(&rects);
        let mut boxes: Vec<TextBox> = Vec::with_capacity(order.len());
        let mut text_out = String::new();
        let mut out_n = 0usize;
        // 上一个保留的框：与当前框视觉上同一行时拼成一行，而不是分行。
        let mut prev_rect: Option<geom::RotatedRect> = None;
        for &i in &order {
            let line = &lines[i];
            // 噪声框过滤（探针实测，见 docs/benchmark.md 弱点 1）：
            // - 识别为空文本的框（图标/纯噪点）直接丢弃；
            // - 单字符且置信度 < single_char_min_conf 判为图标误检（真单字符数字徽标置信度 ≥ 0.96）。
            if line.text.is_empty() {
                continue;
            }
            // 单字符低的置信度：图标噪声（真单字符徽标置信度 ≥ 0.96）。
            if opts.single_char_min_conf > 0.0
                && line.text.chars().count() == 1
                && line.confidence < opts.single_char_min_conf
            {
                continue;
            }
            // 多字符低置信度：图标+文本粘连或噪声合并框（数据集中真实多字符文本 ≥ 0.50）。
            if opts.multi_char_min_conf > 0.0
                && line.text.chars().count() > 1
                && line.confidence < opts.multi_char_min_conf
            {
                continue;
            }
            // 图标样短文本：≤2 字符 + 近似方形 + 置信度不够高
            if opts.icon_min_conf > 0.0 && line.text.chars().count() <= 2 {
                let (rw, rh) = (rects[i].width, rects[i].height);
                let aspect = rw.max(rh) / rw.min(rh).max(1.0);
                if aspect < opts.icon_max_aspect && line.confidence < opts.icon_min_conf {
                    continue;
                }
            }
            let line_text = if opts.insert_cjk_spaces {
                post::insert_cjk_ascii_spaces(&line.text)
            } else {
                line.text.clone()
            };
            boxes.push(TextBox {
                quad: geom::rect_corners(rects[i]),
                text: line_text.clone(),
                confidence: line.confidence,
            });
            if out_n > 0 {
                match prev_rect {
                    Some(pr) if layout::same_line(pr, rects[i]) => {
                        let sep = post::line_joiner(&text_out, &line_text, opts.insert_cjk_spaces);
                        text_out.push_str(sep);
                    }
                    _ => text_out.push('\n'),
                }
            }
            text_out.push_str(&line_text);
            out_n += 1;
            prev_rect = Some(rects[i]);
        }
        let t5 = Instant::now();
        let ms = det::ms;
        Ok(OcrResult {
            boxes,
            text: text_out,
            timing: Timing {
                loaded_models,
                load_ms: ms(t0, t1),
                det_ms: det_t.preprocess_ms + det_t.infer_ms + det_t.postprocess_ms,
                cls_ms: ms(t2, t3),
                rec_ms: ms(t3, t4),
                rec_pre_ms: rec_t.preprocess_ms,
                rec_infer_ms: rec_t.infer_ms,
                post_ms: ms(t4, t5),
                total_ms: ms(t0, t5),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn engine_new_does_not_load() {
        let mut e = Engine::new(EngineConfig::new("."));
        assert!(!e.is_loaded(), "new 不应加载模型");
        e.unload();
        assert!(!e.is_loaded(), "未加载时 unload 是安全的空操作");
    }

    #[test]
    fn load_fails_clearly_without_models() {
        let mut e = Engine::new(EngineConfig::new("D:/__no_such_dir__"));
        let err = e.load(false).expect_err("模型不存在时加载应失败");
        assert!(
            err.to_string().contains("onnxruntime") || err.to_string().contains("模型"),
            "错误信息应说明原因：{err}"
        );
        assert!(!e.is_loaded());
    }

    #[test]
    fn model_files_defaults() {
        let m = ModelFiles::ppocrv5_mobile();
        assert!(m.cls.is_some());
        let cfg = EngineConfig::new("models/pp-ocrv5-mobile");
        assert_eq!(
            cfg.model_path(&m.det),
            Path::new("models/pp-ocrv5-mobile").join("ch_PP-OCRv5_det_mobile.onnx")
        );
        assert_eq!(cfg.provider, Provider::Cpu, "默认 CPU");
    }

    #[test]
    fn recognize_empty_image_errors() {
        let mut e = Engine::new(EngineConfig::new("D:/__no_such_dir__"));
        let img = imgproc::RgbImage { width: 0, height: 0, data: vec![] };
        assert!(
            e.recognize_rgb(&img, &RecognizeOptions::default()).is_err(),
            "模型缺失或空图都应报错而非 panic"
        );
    }
}
