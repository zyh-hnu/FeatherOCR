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
    /// 命令行唤起（--ocr / --ocr --silent）。
    Cli,
    /// 剪贴板里出现新图片（设置里开启「自动识别剪贴板图片」）。
    Clipboard,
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
            Self::Cli => "cli",
            Self::Clipboard => "clipboard",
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
pub(crate) fn find_dir(leaf: &str) -> Option<PathBuf> {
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

/// 解析并缓存模型 / DLL 绝对路径（首次启动或缓存失效时）。
/// 返回是否有变化——调用方据此决定是否写盘。
pub(crate) fn resolve_paths(cfg: &mut Config) -> bool {
    let mut changed = false;
    let models_valid = cfg.models_dir.as_ref().is_some_and(|p| PathBuf::from(p).is_dir());
    if !models_valid && let Some(p) = find_dir("models/pp-ocrv5-mobile") {
        cfg.models_dir = Some(p.to_string_lossy().into_owned());
        changed = true;
    }
    for (leaf, slot) in [
        ("vendor/onnxruntime/cpu", &mut cfg.ort_dll_cpu),
        ("vendor/onnxruntime/directml", &mut cfg.ort_dll_dml),
    ] {
        let valid = slot.as_ref().is_some_and(|p| PathBuf::from(p).is_file());
        if !valid && let Some(dir) = find_dir(leaf) {
            let p = dir.join("onnxruntime.dll");
            if p.is_file() {
                *slot = Some(p.to_string_lossy().into_owned());
                changed = true;
            }
        }
    }
    changed
}

fn build_config(config: &Config) -> anyhow::Result<EngineConfig> {
    // 缓存优先，失效则回退到目录扫描（首次启动会先跑 resolve_paths 写入缓存）。
    let models_dir = config
        .models_dir
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(|| find_dir("models/pp-ocrv5-mobile"))
        .ok_or_else(|| {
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
    let cached_dll = if provider == Provider::DirectMl {
        config.ort_dll_dml.as_ref()
    } else {
        config.ort_dll_cpu.as_ref()
    };
    // 开发布局：vendor/onnxruntime/{cpu,directml}/onnxruntime.dll；
    // 发行包布局：dll 与 exe 同目录（tools/package.ps1 产出的 zip 即此布局）。
    let ort_dll = cached_dll
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| find_dir(dll_dir).map(|dir| dir.join("onnxruntime.dll")))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join("onnxruntime.dll")))
                .filter(|p| p.is_file())
        });

    let mut engine = EngineConfig::new(models_dir);
    engine.models = ModelFiles::ppocrv5_mobile();
    engine.provider = provider;
    engine.ort_dll = ort_dll;
    Ok(engine)
}

/// 启动工作线程，返回发送识别任务的通道。
/// `warmup`：启动时后台预热模型（加载后立即卸载，模型页留在系统文件缓存，
/// 首次真实截图的重载成本从约 370 ms 降到约 100 ms）。
pub fn spawn(
    config: &Config,
    warmup: bool,
    tx: Sender<WorkerEvent>,
) -> anyhow::Result<Sender<WorkItem>> {
    let engine_config = build_config(config)?;
    let idle = config.idle_unload_secs;
    let insert_cjk_spaces = config.insert_cjk_spaces;
    let (task_tx, task_rx): (Sender<WorkItem>, Receiver<WorkItem>) = std::sync::mpsc::channel();

    std::thread::Builder::new()
        .name("featherocr-engine".into())
        .spawn(move || run(engine_config, idle, insert_cjk_spaces, warmup, task_rx, tx))?;
    Ok(task_tx)
}

fn run(
    engine_config: EngineConfig,
    idle_secs: u64,
    insert_cjk_spaces: bool,
    warmup: bool,
    rx: Receiver<WorkItem>,
    tx: Sender<WorkerEvent>,
) {
    let mut engine = Engine::new(engine_config);
    if warmup {
        // 预热：加载后立即卸载。这一过程让 ORT 运行时、dll 与模型页
        // 全部落进系统文件缓存；物理内存立即回落（unload），但首次真实
        // 截图的模型重载会显著变快。
        match engine.load(false) {
            Ok(()) => {
                engine.unload();
                tracing::debug!("预热完成（已卸载），模型页留在文件缓存");
                // 预热触碰过的页不会自动离开工作集：请求托盘阶段修剪
                crate::tray_loop::request_trim();
            }
            Err(e) => tracing::warn!("预热失败（首次识别时再加载）：{e}"),
        }
    }
    // 跨识别复用的整图缓冲（容量按历史最大值增长，减少峰值期反复 malloc）。
    let mut scratch = featherocr_engine::Scratch::default();
    let mut last_work: Option<Instant> = None;
    loop {
        // 仅在「模型已加载且有最近工作」时才需要定时器（等空闲卸载）；
        // 其余情况（未加载 / 不卸载 / 刚卸载）直接阻塞接收，线程零唤醒。
        let idle_wait = if idle_secs > 0 && engine.is_loaded() {
            last_work.map(|t| {
                (t + Duration::from_secs(idle_secs)).saturating_duration_since(Instant::now())
            })
        } else {
            None
        };
        let received = match idle_wait {
            Some(wait) => rx.recv_timeout(wait),
            None => rx.recv().map_err(|_| std::sync::mpsc::RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(item) => {
                last_work = Some(Instant::now());
                let meta = RecognizedMeta {
                    w: item.frame.width,
                    h: item.frame.height,
                    capture_ms: item.capture_ms,
                    trigger: item.trigger,
                };
                let opts = RecognizeOptions { insert_cjk_spaces, ..RecognizeOptions::default() };
                let result = engine.recognize_bgra_with(
                    item.frame.width,
                    item.frame.height,
                    item.frame.stride,
                    &item.frame.bgra,
                    &opts,
                    &mut scratch,
                );
                let end_to_end_ms = item.hotkey_at.elapsed().as_secs_f32() * 1000.0;
                if tx.send(WorkerEvent::Recognized { result, end_to_end_ms, meta }).is_err() {
                    break;
                }
                crate::tray_loop::wake();
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if idle_secs > 0
                    && engine.is_loaded()
                    && last_work.is_some_and(|t| t.elapsed() >= Duration::from_secs(idle_secs))
                {
                    engine.unload();
                    let _ = tx.send(WorkerEvent::Unloaded);
                    // 卸载后修剪工作集（内部会唤醒消息泵处理 Unloaded 事件）
                    crate::tray_loop::request_trim();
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
