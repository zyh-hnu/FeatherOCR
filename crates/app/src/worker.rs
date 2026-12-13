//! OCR 工作线程：识别全部在后台执行，界面线程只收结果。
//! 同时负责模型空闲卸载和引擎配置（模型目录 / dll 路径）。

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use featherocr_capture::Frame;
use featherocr_engine::{
    Engine, EngineConfig, ModelFiles, OcrResult, Provider, RecognizeOptions, Scratch,
};

use crate::config::Config;
use crate::engine_proc::Remote;

/// 界面线程 → 工作线程。
pub struct WorkItem {
    pub frame: Frame,
    /// 用户按下快捷键的时刻，用于统计"截图到出字"端到端耗时。
    pub hotkey_at: Instant,
    /// 提交给识别线程的时刻（用户松手 / 图像送达之后），用于统计「松手→出字」的真实等待。
    pub submit_at: Instant,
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
    /// 松手等待：提交识别 → 出字（毫秒），不含用户拖选区的时间。
    pub infer_wait_ms: f32,
    /// 本次识别之前按键触发了预热时，预热被处理 → 识别被取走的间隔（毫秒）；`None` = 没有预热在前。
    pub prewarm_lead_ms: Option<f32>,
}

/// 工作线程 → 界面线程。
pub enum WorkerEvent {
    Recognized {
        result: anyhow::Result<OcrResult>,
        /// 从按下快捷键到识别完成的毫秒数（含用户拖选区与挂机时间，不代表程序响应速度；
        /// 用户实际等待见 `meta.infer_wait_ms`）。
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

pub fn spawn(config: &Config, warmup: bool, tx: Sender<WorkerEvent>) -> anyhow::Result<WorkTx> {
    let engine_config = build_config(config)?;
    let idle = config.idle_unload_secs;
    let insert_cjk_spaces = config.insert_cjk_spaces;
    let (task_tx, task_rx) = std::sync::mpsc::channel::<WorkMsg>();

    std::thread::Builder::new()
        .name("featherocr-engine".into())
        .spawn(move || run(engine_config, idle, insert_cjk_spaces, warmup, task_rx, tx))?;
    Ok(WorkTx(task_tx))
}

/// 界面线程 → 工作线程的消息。
pub enum WorkMsg {
    /// 识别一帧。
    Item(WorkItem),
    /// 预热：让引擎子进程提前启动并加载模型（用户按下快捷键、还在拖选区时发出，
    /// 把模型加载时间藏在交互里）。
    Prewarm,
}

/// 工作线程的发送端（可克隆）。
#[derive(Clone)]
pub struct WorkTx(Sender<WorkMsg>);

impl WorkTx {
    pub fn send(&self, item: WorkItem) -> Result<(), std::sync::mpsc::SendError<WorkMsg>> {
        self.0.send(WorkMsg::Item(item))
    }

    /// 通知工作线程提前准备引擎（失败无影响：识别时会再按需启动）。
    pub fn prewarm(&self) {
        let _ = self.0.send(WorkMsg::Prewarm);
    }
}

/// 识别后端：默认把引擎放进子进程（空闲退出即归还全部内存，见 `engine_proc`）；
/// 子进程起不来、或设置了 `FEATHEROCR_ENGINE_INPROC` 时回退为进程内引擎。
struct Backend {
    cfg: EngineConfig,
    child: Option<Remote>,
    local: Option<Engine>,
    use_local: bool,
    /// 进程内模式的整图缓冲（子进程模式下缓冲在子进程里）。
    scratch: Scratch,
}

impl Backend {
    fn new(cfg: EngineConfig) -> Self {
        let use_local = std::env::var_os("FEATHEROCR_ENGINE_INPROC").is_some();
        Self { cfg, child: None, local: None, use_local, scratch: Scratch::default() }
    }

    /// 引擎当前是否占用内存（子进程在运行 / 进程内模型已加载）。
    fn is_loaded(&self) -> bool {
        if self.use_local {
            self.local.as_ref().is_some_and(Engine::is_loaded)
        } else {
            self.child.is_some()
        }
    }

    /// 保证子进程在运行。`Some(true)` = 刚新建；`Some(false)` = 已有；
    /// `None` = 子进程不可用（已切到进程内模式）。
    fn ensure_child(&mut self) -> Option<bool> {
        if self.use_local {
            return None;
        }
        if self.child.is_some() {
            return Some(false);
        }
        match Remote::spawn(&self.cfg) {
            Ok(r) => {
                self.child = Some(r);
                Some(true)
            }
            Err(e) => {
                tracing::warn!("启动识别子进程失败，改在本进程内识别：{e}");
                self.use_local = true;
                None
            }
        }
    }

    /// 提前准备引擎（不等待完成）。
    fn prewarm(&mut self) {
        match self.ensure_child() {
            Some(true) => {
                if let Some(c) = self.child.as_mut()
                    && c.prewarm().is_err()
                {
                    self.child = None;
                }
            }
            Some(false) => {}
            None => {
                let eng = self.local.get_or_insert_with(|| Engine::new(self.cfg.clone()));
                if let Err(e) = eng.load(false) {
                    tracing::warn!("预加载模型失败：{e}");
                }
            }
        }
    }

    /// 启动预热：加载后立即退出/卸载。让 ORT dll 与模型页落进系统文件缓存，
    /// 首次真实截图的重载成本从约 370 ms 降到约 100 ms。
    fn warmup(&mut self) {
        match self.ensure_child() {
            Some(_) => {
                if let Some(c) = self.child.as_mut() {
                    let _ = c.prewarm().and_then(|()| c.sync());
                }
                self.child = None;
                tracing::debug!("预热完成（子进程已退出），模型页留在文件缓存");
            }
            None => {
                let eng = self.local.get_or_insert_with(|| Engine::new(self.cfg.clone()));
                match eng.load(false) {
                    Ok(()) => {
                        eng.unload();
                        tracing::debug!("预热完成（已卸载），模型页留在文件缓存");
                    }
                    Err(e) => tracing::warn!("预热失败（首次识别时再加载）：{e}"),
                }
            }
        }
    }

    fn recognize(&mut self, frame: &Frame, insert_cjk_spaces: bool) -> anyhow::Result<OcrResult> {
        // 通信失败（子进程崩溃）时重启一次再试
        for _ in 0..2 {
            if self.ensure_child().is_none() {
                break;
            }
            let Some(c) = self.child.as_mut() else {
                break;
            };
            match c.recognize(frame, insert_cjk_spaces) {
                Ok(r) => return r.map_err(|m| anyhow::anyhow!(m)),
                Err(e) => {
                    tracing::warn!("识别子进程通信失败，重启后重试：{e}");
                    self.child = None;
                }
            }
        }
        if !self.use_local {
            anyhow::bail!("识别子进程异常退出");
        }
        let opts = RecognizeOptions { insert_cjk_spaces, ..RecognizeOptions::default() };
        let eng = self.local.get_or_insert_with(|| Engine::new(self.cfg.clone()));
        eng.recognize_bgra_with(
            frame.width,
            frame.height,
            frame.stride,
            &frame.bgra,
            &opts,
            &mut self.scratch,
        )
    }

    /// 释放引擎：子进程退出（内存整体归还）/ 进程内卸载模型。
    fn unload(&mut self) {
        self.child = None;
        if let Some(e) = self.local.as_mut() {
            e.unload();
        }
    }
}

fn run(
    engine_config: EngineConfig,
    idle_secs: u64,
    insert_cjk_spaces: bool,
    warmup: bool,
    rx: Receiver<WorkMsg>,
    tx: Sender<WorkerEvent>,
) {
    let mut backend = Backend::new(engine_config);
    if warmup {
        backend.warmup();
        crate::tray_loop::request_trim();
    }
    let mut last_work: Option<Instant> = None;
    // 最近一次预热请求被处理的时刻（埋点用：判断识别前是否有预热、领先多久）
    let mut prewarmed_at: Option<Instant> = None;
    loop {
        // 仅在「引擎已占用内存且有最近工作」时才需要定时器（等空闲退出）；
        // 其余情况（未加载 / 不卸载 / 刚卸载）直接阻塞接收，线程零唤醒。
        let idle_wait = if idle_secs > 0 && backend.is_loaded() {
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
            Ok(WorkMsg::Prewarm) => {
                prewarmed_at = Some(Instant::now());
                backend.prewarm();
                last_work = Some(Instant::now());
            }
            Ok(WorkMsg::Item(item)) => {
                let picked_up = Instant::now();
                last_work = Some(picked_up);
                // 预热属于本次识别的条件：预热在按键之后被处理（剪贴板等不经按键的识别，
                // hotkey_at 晚于预热，不算）。取走后清空，避免被后续无关识别误认。
                let prewarm_lead_ms = prewarmed_at
                    .take()
                    .filter(|p| item.hotkey_at <= *p)
                    .map(|p| picked_up.saturating_duration_since(p).as_secs_f32() * 1000.0);
                let result = backend.recognize(&item.frame, insert_cjk_spaces);
                let done_at = Instant::now();
                // 松手等待 = 提交识别 → 出字，不含用户拖选区的时间。
                let infer_wait_ms =
                    done_at.saturating_duration_since(item.submit_at).as_secs_f32() * 1000.0;
                let meta = RecognizedMeta {
                    w: item.frame.width,
                    h: item.frame.height,
                    capture_ms: item.capture_ms,
                    trigger: item.trigger,
                    infer_wait_ms,
                    prewarm_lead_ms,
                };
                // 按键起算（含拖选区与挂机），仅供参考，不代表程序响应速度。
                let end_to_end_ms = item.hotkey_at.elapsed().as_secs_f32() * 1000.0;
                if tx.send(WorkerEvent::Recognized { result, end_to_end_ms, meta }).is_err() {
                    break;
                }
                crate::tray_loop::wake();
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if idle_secs > 0
                    && backend.is_loaded()
                    && last_work.is_some_and(|t| t.elapsed() >= Duration::from_secs(idle_secs))
                {
                    backend.unload();
                    let _ = tx.send(WorkerEvent::Unloaded);
                    // 退出后修剪工作集（内部会唤醒消息泵处理 Unloaded 事件）
                    crate::tray_loop::request_trim();
                    last_work = None;
                    prewarmed_at = None;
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
