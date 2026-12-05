//! OCR 工作线程：识别全部在后台执行，界面线程只收结果。
//! 同时负责模型空闲卸载和引擎配置（模型目录 / dll 路径）。

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use featherocr_capture::Frame;
use featherocr_engine::{Engine, EngineConfig, ModelFiles, OcrResult, Provider, RecognizeOptions};

use crate::config::Config;

/// 界面线程 → 工作线程。
pub struct WorkItem {
    pub frame: Frame,
    /// 用户按下快捷键的时刻，用于统计"截图到出字"端到端耗时。
    pub hotkey_at: Instant,
    /// 选区覆盖层耗时（拖拽交互 + 抓屏），来自 SelectionDone。
    pub capture_ms: f32,
    /// 本次识别的触发来源（使用埋点用）。
    pub trigger: Trigger,
}

/// 触发来源（使用埋点用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Hotkey,
    TrayMenu,
    TrayDoubleClick,
    /// 首次使用引导中的「现在截图试试」。
    Onboarding,
    /// 结果窗口的"重新截图"按钮。
    ResultWindow,
    /// 调试自检（FEATHEROCR_BENCH_ONCE 的自动抓屏）。
    Bench,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hotkey => "hotkey",
            Self::TrayMenu => "tray_menu",
            Self::TrayDoubleClick => "tray_double",
            Self::Onboarding => "onboarding",
            Self::ResultWindow => "result_window",
            Self::Bench => "bench",
        }
    }
}

/// 一次识别的元数据（埋点/耗时统计用）。
#[derive(Debug, Clone, Copy)]
pub struct RecognizedMeta {
    /// 截图区域宽高（物理像素）。
    pub w: u32,
    pub h: u32,
    /// 选区覆盖层耗时。
    pub capture_ms: f32,
    pub trigger: Trigger,
}

/// 工作线程 → 界面线程。
pub enum WorkerEvent {
    Recognized {
        result: anyhow::Result<OcrResult>,
        /// 从按下快捷键到识别完成的毫秒数。
        end_to_end_ms: f32,
        meta: RecognizedMeta,
    },
    Unloaded,
}

/// 在工作目录及其祖先、可执行文件目录及其祖先里查找 `models/pp-ocrv5-mobile`。
fn find_dir(leaf: &str) -> Option<PathBuf> {
    let mut bases = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        bases.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        bases.extend(exe.ancestors().take(5).map(|p| p.to_path_buf()));
    }
    for base in bases {
        for ancestor in base.ancestors().take(6) {
            let candidate = ancestor.join(leaf);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

fn build_config(config: &Config) -> anyhow::Result<EngineConfig> {
    let models_dir = find_dir("models/pp-ocrv5-mobile").ok_or_else(|| {
        anyhow::anyhow!("找不到 models/pp-ocrv5-mobile，请先运行 tools/fetch-models.ps1")
    })?;
    let provider = match config.provider.as_str() {
        "directml" | "dml" | "gpu" => Provider::DirectMl,
        _ => Provider::Cpu,
    };
    let dll_dir = if provider == Provider::DirectMl {
        "vendor/onnxruntime/directml"
    } else {
        "vendor/onnxruntime/cpu"
    };
    // 开发布局：vendor/onnxruntime/{cpu,directml}/onnxruntime.dll；
    // 发行包布局：dll 与 exe 同目录（tools/package.ps1 产出的 zip 即此布局）。
    let ort_dll = find_dir(dll_dir).map(|dir| dir.join("onnxruntime.dll"));
    let ort_dll = match ort_dll {
        Some(p) => Some(p),
        None => std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("onnxruntime.dll")))
            .filter(|p| p.is_file()),
    };

    let mut engine = EngineConfig::new(models_dir);
    engine.models = ModelFiles::ppocrv5_mobile();
    engine.provider = provider;
    engine.ort_dll = ort_dll;
    Ok(engine)
}

/// 启动工作线程，返回发送识别任务的通道。
pub fn spawn(config: &Config, tx: Sender<WorkerEvent>) -> anyhow::Result<Sender<WorkItem>> {
    let engine_config = build_config(config)?;
    let idle = config.idle_unload_secs;
    let insert_cjk_spaces = config.insert_cjk_spaces;
    let (task_tx, task_rx): (Sender<WorkItem>, Receiver<WorkItem>) = std::sync::mpsc::channel();

    std::thread::Builder::new()
        .name("featherocr-engine".into())
        .spawn(move || run(engine_config, idle, insert_cjk_spaces, task_rx, tx))?;
    Ok(task_tx)
}

fn run(
    engine_config: EngineConfig,
    idle_secs: u64,
    insert_cjk_spaces: bool,
    rx: Receiver<WorkItem>,
    tx: Sender<WorkerEvent>,
) {
    let mut engine = Engine::new(engine_config);
    let mut last_work: Option<Instant> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(item) => {
                last_work = Some(Instant::now());
                let meta = RecognizedMeta {
                    w: item.frame.width,
                    h: item.frame.height,
                    capture_ms: item.capture_ms,
                    trigger: item.trigger,
                };
                let opts = RecognizeOptions { insert_cjk_spaces, ..RecognizeOptions::default() };
                let result = engine.recognize_bgra(
                    item.frame.width,
                    item.frame.height,
                    item.frame.stride,
                    &item.frame.bgra,
                    &opts,
                );
                let end_to_end_ms = item.hotkey_at.elapsed().as_secs_f32() * 1000.0;
                if tx.send(WorkerEvent::Recognized { result, end_to_end_ms, meta }).is_err() {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if idle_secs > 0
                    && engine.is_loaded()
                    && last_work.is_some_and(|t| t.elapsed() >= Duration::from_secs(idle_secs))
                {
                    engine.unload();
                    let _ = tx.send(WorkerEvent::Unloaded);
                    last_work = None;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// 基准模式用：在当前进程内直接构造引擎（不启动线程）。
pub fn engine_for_bench(config: &Config) -> anyhow::Result<Engine> {
    Ok(Engine::new(build_config(config)?))
}
