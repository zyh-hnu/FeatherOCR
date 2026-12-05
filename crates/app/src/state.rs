//! 共享控制器：托盘阶段（无 GUI）与 GUI 阶段共用的状态与事件处理。
//!
//! 低内存架构的关键：所有状态（配置、结果、状态文本、工作线程句柄）都活在这里，
//! eframe 的 App 每个窗口会话重建一次、只做展示——窗口关闭后 eframe 与 GL 上下文
//! 整体销毁，常驻内存回到托盘基线。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arboard::Clipboard;
use featherocr_capture::Frame;
use tray_icon::menu::MenuEvent;

use crate::config::Config;
use crate::telemetry;
use crate::update::{self, CheckOutcome, LatestInfo};
use crate::worker::{Trigger, WorkItem, WorkerEvent};

/// 识别结果的展示视图。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// 首次使用引导（三步）。
    Onboarding,
    Result,
    Settings,
}

/// 更新流程状态（设置页展示用）。
#[derive(Debug, Clone, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    /// 当前已是最新版本。
    UpToDate,
    Available(LatestInfo),
    Downloading,
    /// 下载/校验/暂存完成，等待重启应用。
    ReadyToRestart {
        version: String,
    },
    Error(String),
}

/// 选区线程完成后的报告（成功则带选区帧，取消/失败则 error/None）。
pub struct SelectionDone {
    pub frame: Option<Frame>,
    pub error: Option<String>,
    pub capture_ms: f32,
    pub trigger: Trigger,
}

/// 托盘菜单项 ID（MenuEvent 用字符串比对）。
pub const MENU_CAPTURE: &str = "capture";
pub const MENU_SETTINGS: &str = "settings";
pub const MENU_QUIT: &str = "quit";

pub struct Controller {
    pub config: Mutex<Config>,
    pub hotkey_text: Mutex<Option<String>>,
    pub status: Mutex<String>,
    /// 可编辑的识别结果文本（结果框直接改写）。
    pub result: Mutex<String>,
    pub timing_text: Mutex<String>,
    /// 模型 / dll 缺失等可操作错误的处理指引。
    pub error_hint: Mutex<Option<String>>,
    pub view: Mutex<View>,

    selecting: AtomicBool,
    hotkey_at: Mutex<Option<Instant>>,
    quit: AtomicBool,
    window_request: AtomicBool,
    tx_work: Sender<WorkItem>,
    tx_ctrl: Sender<SelectionDone>,
    rx_ctrl: Mutex<Receiver<SelectionDone>>,
    rx_hotkey: Mutex<Receiver<()>>,
    rx_work: Mutex<Receiver<WorkerEvent>>,
    /// 更新流程状态。
    update_state: Mutex<UpdateState>,
    /// 检查/应用更新进行中（防重入）。
    update_busy: AtomicBool,
}

impl Controller {
    /// 创建控制器：启动 OCR 工作线程、全局快捷键线程；不创建任何 GUI 资源。
    pub fn new(config: Config) -> anyhow::Result<Self> {
        // OCR 工作线程（识别全部在后台执行）
        let (tx_worker_ev, rx_work) = std::sync::mpsc::channel::<WorkerEvent>();
        let tx_work = crate::worker::spawn(&config, tx_worker_ev)?;

        // 全局快捷键线程（WM_HOTKEY 只投递给注册线程，见 hotkey.rs）
        let (tx_hotkey, rx_hotkey) = std::sync::mpsc::channel::<()>();
        let hotkey_text = crate::hotkey::spawn(&config.hotkey, tx_hotkey)?;

        let (tx_ctrl, rx_ctrl) = std::sync::mpsc::channel::<SelectionDone>();
        let initial_view = if config.onboarded { View::Result } else { View::Onboarding };
        let registered = hotkey_text.clone();
        let status = match &registered {
            Some(text) => format!("就绪 · 按 {text} 截图"),
            None => "就绪 · 快捷键注册失败（候选均被占用），请用托盘菜单截图".into(),
        };

        let ctrl = Self {
            hotkey_text: Mutex::new(registered),
            status: Mutex::new(status),
            config: Mutex::new(config),
            result: Mutex::new(String::new()),
            timing_text: Mutex::new(String::new()),
            error_hint: Mutex::new(None),
            view: Mutex::new(initial_view),
            selecting: AtomicBool::new(false),
            hotkey_at: Mutex::new(None),
            quit: AtomicBool::new(false),
            window_request: AtomicBool::new(false),
            tx_work,
            tx_ctrl,
            rx_ctrl: Mutex::new(rx_ctrl),
            rx_hotkey: Mutex::new(rx_hotkey),
            rx_work: Mutex::new(rx_work),
            update_state: Mutex::new(UpdateState::Idle),
            update_busy: AtomicBool::new(false),
        };

        // 调试自检（文档实测用）：启动 0.5 s 后自动抓屏识别一次；
        // 识别结果触发弹窗、自动关闭后等空闲卸载，三阶段内存见 stderr。
        if std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some() {
            let (ws, pv) = crate::memory_pair();
            eprintln!("FEATHEROCR_BENCH gui_idle_ws_mb={ws:.1} gui_idle_private_mb={pv:.1}");
            ctrl.bench_grab(Duration::from_millis(500));
        }
        Ok(ctrl)
    }

    /// 调试自检：延迟后自动抓一块屏并送识别（结果会触发弹窗流程）。
    pub fn bench_grab(&self, delay: Duration) {
        let tx_work = self.tx_work.clone();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let t0 = Instant::now();
            match featherocr_capture::grab_region((0, 0, 760, 220)) {
                Ok(frame) => {
                    let capture_ms = t0.elapsed().as_secs_f32() * 1000.0;
                    let _ = tx_work.send(WorkItem {
                        frame,
                        hotkey_at: Instant::now(),
                        capture_ms,
                        trigger: Trigger::Bench,
                    });
                }
                Err(err) => {
                    eprintln!("FEATHEROCR_BENCH grab 失败：{err}");
                    std::process::exit(2);
                }
            }
        });
    }

    // ---------- 事件入口 ----------

    pub fn on_hotkey(&self) {
        self.start_selection(Trigger::Hotkey);
    }

    /// 托盘菜单 / 托盘双击 / 快捷键：发起全屏选区（独立线程，带重入保护）。
    pub fn start_selection(&self, trigger: Trigger) {
        if self.selecting.swap(true, Ordering::SeqCst) {
            return;
        }
        *self.hotkey_at.lock().unwrap() = Some(Instant::now());
        *self.error_hint.lock().unwrap() = None; // 新一轮截图清除上一轮的错误提示
        *self.status.lock().unwrap() = "选区中：拖拽选择，ESC 取消".into();
        tracing::debug!("开始选区");
        let layered = self.config.lock().unwrap().capture_layered;
        let tx = self.tx_ctrl.clone();
        let spawned =
            std::thread::Builder::new().name("featherocr-selection".into()).spawn(move || {
                let t0 = Instant::now();
                let opts = featherocr_capture::CaptureOptions { layered };
                let (frame, error) = match featherocr_capture::capture_selection_with(&opts) {
                    Ok(Some(frame)) => (Some(frame), None),
                    Ok(None) => (None, None),
                    Err(err) => (None, Some(err.to_string())),
                };
                let capture_ms = t0.elapsed().as_secs_f32() * 1000.0;
                let _ = tx.send(SelectionDone { frame, error, capture_ms, trigger });
            });
        if let Err(err) = spawned {
            // 复位状态，否则 selecting 卡死、之后永远无法再截图
            self.selecting.store(false, Ordering::SeqCst);
            *self.status.lock().unwrap() = format!("启动选区失败：{err}");
        }
    }

    /// 处理选区完成报告（托盘阶段由消息泵调，GUI 阶段由 logic 调）。
    pub fn handle_selection(&self, done: SelectionDone) {
        let SelectionDone { frame, error, capture_ms, trigger } = done;
        tracing::debug!("选区结束：{capture_ms:.0} ms，frame={}", frame.is_some());
        self.selecting.store(false, Ordering::SeqCst);
        match frame {
            Some(frame) => {
                *self.status.lock().unwrap() = "识别中…".into();
                *self.timing_text.lock().unwrap() = format!("选区 {capture_ms:.0} ms");
                let at = self.hotkey_at.lock().unwrap().take().unwrap_or_else(Instant::now);
                if self
                    .tx_work
                    .send(WorkItem { frame, hotkey_at: at, capture_ms, trigger })
                    .is_err()
                {
                    *self.status.lock().unwrap() = "识别线程已退出".into();
                }
                self.request_window();
            }
            None => {
                // 取消（无错误）也记一条：取消率/交互成本是真实使用数据的一部分
                if error.is_none() && self.config.lock().unwrap().usage_log {
                    telemetry::log(&serde_json::json!({
                        "v": 1,
                        "ts": telemetry::utc_iso_now(),
                        "ms": telemetry::epoch_ms(),
                        "kind": "selection_cancel",
                        "trigger": trigger.as_str(),
                        "capture_ms": (capture_ms * 10.0).round() / 10.0,
                    }));
                }
                *self.status.lock().unwrap() =
                    error.map(|e| format!("截图失败：{e}")).unwrap_or_else(|| "已取消".into());
            }
        }
    }

    /// 处理 OCR 工作线程事件。
    pub fn handle_worker(&self, event: WorkerEvent) {
        match event {
            WorkerEvent::Recognized { result, end_to_end_ms, meta } => {
                tracing::info!("识别结束：{end_to_end_ms:.0} ms，ok={}", result.is_ok());
                if std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some() {
                    let (ws, pv) = crate::memory_pair();
                    eprintln!(
                        "FEATHEROCR_BENCH gui_loaded_ws_mb={ws:.1} gui_loaded_private_mb={pv:.1}"
                    );
                }
                let (usage_log, provider, cjk_spaces) = {
                    let cfg = self.config.lock().unwrap();
                    (cfg.usage_log, cfg.provider.clone(), cfg.insert_cjk_spaces)
                };
                let tele = match result {
                    Ok(result) => {
                        let timing = result.timing;
                        *self.timing_text.lock().unwrap() = format!(
                            "截图→出字 {end_to_end_ms:.0} ms（加载 {:.0} · 检测 {:.0} · 识别 {:.0}）",
                            timing.load_ms, timing.det_ms, timing.rec_ms
                        );
                        let chars = result.text.chars().count();
                        let lines = result.text.lines().filter(|l| !l.trim().is_empty()).count();
                        let boxes = result.boxes.len();
                        let text = result.text;
                        let auto_copy = self.config.lock().unwrap().auto_copy;
                        if auto_copy && !text.trim().is_empty() {
                            let copy_status =
                                match Clipboard::new().and_then(|mut c| c.set_text(text.clone())) {
                                    Ok(()) => "识别完成，已复制",
                                    Err(err) => {
                                        tracing::warn!("复制失败：{err}");
                                        "识别完成，复制失败（见日志）"
                                    }
                                };
                            *self.status.lock().unwrap() = copy_status.into();
                        } else {
                            *self.status.lock().unwrap() = "识别完成".into();
                        }
                        *self.result.lock().unwrap() = text;
                        *self.error_hint.lock().unwrap() = None;
                        serde_json::json!({
                            "v": 1,
                            "ts": telemetry::utc_iso_now(),
                            "ms": telemetry::epoch_ms(),
                            "kind": "recognize",
                            "trigger": meta.trigger.as_str(),
                            "w": meta.w,
                            "h": meta.h,
                            "capture_ms": r1(meta.capture_ms),
                            "e2e_ms": r1(end_to_end_ms),
                            "ok": true,
                            "chars": chars,
                            "lines": lines,
                            "boxes": boxes,
                            "loaded": timing.loaded_models,
                            "load_ms": r1(timing.load_ms),
                            "det_ms": r1(timing.det_ms),
                            "cls_ms": r1(timing.cls_ms),
                            "rec_ms": r1(timing.rec_ms),
                            "rec_pre_ms": r1(timing.rec_pre_ms),
                            "rec_infer_ms": r1(timing.rec_infer_ms),
                            "post_ms": r1(timing.post_ms),
                            "total_ms": r1(timing.total_ms),
                            "provider": provider,
                            "cjk_spaces": cjk_spaces,
                        })
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        *self.status.lock().unwrap() = format!("识别失败：{err}");
                        self.result.lock().unwrap().clear();
                        *self.error_hint.lock().unwrap() = crate::error_hint(&err);
                        serde_json::json!({
                            "v": 1,
                            "ts": telemetry::utc_iso_now(),
                            "ms": telemetry::epoch_ms(),
                            "kind": "recognize",
                            "trigger": meta.trigger.as_str(),
                            "w": meta.w,
                            "h": meta.h,
                            "capture_ms": r1(meta.capture_ms),
                            "e2e_ms": r1(end_to_end_ms),
                            "ok": false,
                            "error": msg.lines().next().unwrap_or("")
                                .chars().take(200).collect::<String>(),
                            "provider": provider,
                            "cjk_spaces": cjk_spaces,
                        })
                    }
                };
                if usage_log {
                    telemetry::log(&tele);
                }
                self.request_window();
            }
            WorkerEvent::Unloaded => {
                if std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some() {
                    let (ws, pv) = crate::memory_pair();
                    eprintln!(
                        "FEATHEROCR_BENCH gui_unloaded_ws_mb={ws:.1} gui_unloaded_private_mb={pv:.1}"
                    );
                    let _ = self.save_config();
                    std::process::exit(0);
                }
                *self.status.lock().unwrap() = "已卸载模型（空闲）".into();
            }
        }
    }

    // ---------- 事件排空（两个阶段共用） ----------

    pub fn drain_hotkey(&self) {
        let rx = self.rx_hotkey.lock().unwrap();
        while rx.try_recv().is_ok() {
            self.on_hotkey();
        }
    }

    pub fn drain_ctrl(&self) {
        let rx = self.rx_ctrl.lock().unwrap();
        while let Ok(event) = rx.try_recv() {
            self.handle_selection(event);
        }
    }

    pub fn drain_worker(&self) {
        let rx = self.rx_work.lock().unwrap();
        while let Ok(event) = rx.try_recv() {
            self.handle_worker(event);
        }
    }

    /// 托盘菜单与托盘双击事件（需要所在线程泵消息后 channel 才有事件）。
    pub fn poll_menus(&self) {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            match event.id.0.as_str() {
                MENU_CAPTURE => self.start_selection(Trigger::TrayMenu),
                MENU_SETTINGS => {
                    *self.view.lock().unwrap() = View::Settings;
                    self.request_window();
                }
                MENU_QUIT => self.set_quit(),
                _ => {}
            }
        }
        if let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv()
            && matches!(event, tray_icon::TrayIconEvent::DoubleClick { .. })
        {
            self.start_selection(Trigger::TrayDoubleClick);
        }
    }

    // ---------- 窗口与退出信号 ----------

    pub fn request_window(&self) {
        self.window_request.store(true, Ordering::SeqCst);
    }

    pub fn take_window_request(&self) -> bool {
        self.window_request.swap(false, Ordering::SeqCst)
    }

    pub fn set_quit(&self) {
        self.quit.store(true, Ordering::SeqCst);
    }

    pub fn take_quit(&self) -> bool {
        self.quit.swap(false, Ordering::SeqCst)
    }

    // ---------- 配置 ----------

    pub fn save_config(&self) -> anyhow::Result<()> {
        self.config.lock().unwrap().save()
    }

    /// 完成首次引导：标记已引导、持久化并跳到结果页。
    pub fn finish_onboarding(&self) {
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.onboarded = true;
            let _ = cfg.save();
        }
        *self.view.lock().unwrap() = View::Result;
    }

    // ---------- 版本更新 ----------

    /// 读取更新源；空则置 Error 并返回 None。
    fn update_base(&self) -> Option<String> {
        let base = self.config.lock().unwrap().update_url.trim().to_owned();
        if base.is_empty() {
            *self.update_state.lock().unwrap() =
                UpdateState::Error("未配置更新源（设置页填写）".into());
            return None;
        }
        Some(base)
    }

    /// 当前更新状态（供设置页展示）。
    pub fn update_state(&self) -> UpdateState {
        self.update_state.lock().unwrap().clone()
    }

    /// 后台检查更新（防重入）。结果写入 `update_state`。
    pub fn check_update(self: &Arc<Self>) {
        if self.update_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(base) = self.update_base() else {
            self.update_busy.store(false, Ordering::SeqCst);
            return;
        };
        *self.update_state.lock().unwrap() = UpdateState::Checking;
        let this = self.clone();
        std::thread::spawn(move || {
            match update::check_latest(&base) {
                CheckOutcome::Available(info) => {
                    tracing::info!("发现新版本 v{}", info.version);
                    *this.update_state.lock().unwrap() = UpdateState::Available(info);
                }
                CheckOutcome::UpToDate => {
                    *this.update_state.lock().unwrap() = UpdateState::UpToDate;
                }
                CheckOutcome::Error(e) => {
                    tracing::warn!("检查更新失败：{e}");
                    *this.update_state.lock().unwrap() = UpdateState::Error(e);
                }
            }
            this.update_busy.store(false, Ordering::SeqCst);
        });
    }

    /// 下载并应用已发现的更新：校验 → 暂存 → 生成替换脚本 → 重启本程序。
    pub fn apply_update(self: &Arc<Self>) {
        if self.update_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let info = match &*self.update_state.lock().unwrap() {
            UpdateState::Available(info) => info.clone(),
            _ => {
                self.update_busy.store(false, Ordering::SeqCst);
                return;
            }
        };
        *self.update_state.lock().unwrap() = UpdateState::Downloading;
        let this = self.clone();
        std::thread::spawn(move || {
            let res = (|| -> anyhow::Result<()> {
                let base = this.config.lock().unwrap().update_url.trim().to_owned();
                let data = update::download_zip(&base, &info)?;
                let root = update::update_root()?;
                update::unzip_to_stage(&data, &root)?;
                let exe_dir = std::env::current_exe()?
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| PathBuf::from("."));
                update::write_apply_bat(&root, &exe_dir)?;
                Ok(())
            })();
            match res {
                Ok(()) => {
                    *this.update_state.lock().unwrap() =
                        UpdateState::ReadyToRestart { version: info.version.clone() };
                    // 触发替换脚本并退出当前进程（脚本等待 2s 后强制结束再覆盖重启）。
                    if let Ok(root) = update::update_root() {
                        let bat = root.join("apply-update.bat");
                        if bat.is_file() {
                            let _ = std::process::Command::new("cmd")
                                .args(["/c", "start", "", "/b", bat.to_str().unwrap_or_default()])
                                .spawn();
                            std::thread::sleep(Duration::from_millis(300));
                            std::process::exit(0);
                        }
                    }
                    *this.update_state.lock().unwrap() =
                        UpdateState::Error("无法定位更新脚本".into());
                }
                Err(e) => {
                    tracing::warn!("应用更新失败：{e:#}");
                    *this.update_state.lock().unwrap() = UpdateState::Error(format!("{e:#}"));
                }
            }
            this.update_busy.store(false, Ordering::SeqCst);
        });
    }
}

/// 保留 1 位小数（埋点里的毫秒数字段）。
fn r1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

/// Arc 便捷别名（App 与消息泵共享同一控制器）。
pub type Shared = Arc<Controller>;
