//! 共享控制器：托盘阶段（无 GUI）与 GUI 阶段共用的状态与事件处理。
//!
//! 低内存架构的关键：所有状态（配置、结果、状态文本、工作线程句柄）都活在这里，
//! eframe 的 App 每个窗口会话重建一次、只做展示——窗口关闭后 eframe 与 GL 上下文
//! 整体销毁，常驻内存回到托盘基线。

use crate::lock_ext::LockExt;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use eframe::egui;

use arboard::Clipboard;
use featherocr_capture::Frame;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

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

/// 「最近截图」条目：托盘子菜单展示，单击重新复制。
#[derive(Clone)]
pub struct RecentItem {
    pub seq: u64,
    pub text: String,
    pub w: u32,
    pub h: u32,
}

/// 「最近截图」子菜单条数上限。
pub const RECENT_MAX: usize = 8;
/// 静默复制判定：选区面积阈值（物理像素）。
const SMALL_AREA_PX: u64 = 200_000;
/// 静默复制判定：文字量阈值（字符数）。
const SMALL_CHARS: usize = 40;
/// 托盘气泡提示时长。
const FLASH_DURATION: Duration = Duration::from_millis(4000);

pub struct Controller {
    pub config: Mutex<Config>,
    pub hotkey_text: Mutex<Option<String>>,
    pub status: Mutex<String>,
    /// 可编辑的识别结果文本（结果框直接改写）。
    pub result: Mutex<String>,
    pub timing_text: Mutex<String>,
    /// 最近一次识别的「按原行」文本（每个视觉行一个 \n）。
    result_lines: Mutex<String>,
    /// 最近一次识别的「合并段落」文本（软换行已接成一行；只重跑排版，不重跑模型）。
    result_merged: Mutex<String>,
    /// 结果框当前是否显示合并段落版本（同时决定后续识别的自动复制 / 显示内容）。
    merged_view: AtomicBool,
    /// 模型 / dll 缺失等可操作错误的处理指引。
    pub error_hint: Mutex<Option<String>>,
    pub view: Mutex<View>,

    /// 命令行静默模式（--ocr --silent）：识别后不弹窗、复制后退出进程。
    pub silent: bool,

    selecting: AtomicBool,
    hotkey_at: Mutex<Option<Instant>>,
    /// 最近一次成功写盘的配置 JSON：内容没变就不重复写 config.json（关窗等处会反复调用保存）。
    saved_json: Mutex<String>,
    quit: AtomicBool,
    window_request: AtomicBool,
    /// 命令行静默模式的进程退出码（0 成功 / 1 错误 / 2 取消选区）。
    exit_code: AtomicI32,
    /// 托盘需要重建（「最近截图」子菜单变化时置位；托盘句柄在 Controller 外部，
    /// 由 main 持有——TrayIcon 含 Rc，不能跨线程）。
    tray_request: AtomicBool,
    /// 托盘图标程序化绘制数据（重建托盘时复用）。
    icon_data: egui::IconData,
    /// 最近 N 次成功识别（托盘子菜单展示，单击重新复制）。
    recent: Mutex<VecDeque<RecentItem>>,
    recent_seq: AtomicU64,
    /// 托盘气泡提示（静默复制 / 最近截图点击的反馈），带过期时间；由 refresh_tooltip 应用。
    flash_tooltip: Mutex<Option<(String, Instant)>>,
    /// 托盘当前实际生效的 tooltip 文本（缓存，用于去重：文本没变就不再调
    /// Shell_NotifyIconW；重建托盘时重置为新托盘的基础 tooltip）。
    applied_tooltip: Mutex<Option<String>>,
    tx_work: crate::worker::WorkTx,
    /// 全局快捷键线程的控制柄（改快捷键时热重新注册；静默模式 / 初始化失败为 None）。
    hotkey_ctl: Option<crate::hotkey::HotkeyHandle>,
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
    /// 创建控制器：启动 OCR 工作线程、全局快捷键线程（静默模式跳过快捷键）；
    /// 不创建任何 GUI 资源。`silent` 为命令行静默模式（--ocr --silent，
    /// 识别后复制并直接退出，不弹窗口）。
    pub fn new(config: Config, silent: bool, icon_data: egui::IconData) -> anyhow::Result<Self> {
        // OCR 工作线程（识别全部在后台执行）。
        // 预热：常驻/非静默模式默认开启（配置可关），静默 CLI 是短命进程不预热。
        let warmup = config.warmup && !silent;
        let (tx_worker_ev, rx_work) = std::sync::mpsc::channel::<WorkerEvent>();
        let tx_work = crate::worker::spawn(&config, warmup, tx_worker_ev)?;

        // 全局快捷键线程（WM_HOTKEY 只投递给注册线程，见 hotkey.rs）。
        // 静默 CLI 是短命进程，无需注册快捷键，也避免与常驻实例冲突。
        let (tx_hotkey, rx_hotkey) = std::sync::mpsc::channel::<()>();
        let (hotkey_text, hotkey_ctl) =
            if silent { (None, None) } else { crate::hotkey::spawn(&config.hotkey, tx_hotkey)? };

        let (tx_ctrl, rx_ctrl) = std::sync::mpsc::channel::<SelectionDone>();
        let initial_view = if silent || config.onboarded { View::Result } else { View::Onboarding };
        let registered = hotkey_text.clone();
        let status = if silent {
            "就绪 · 命令行静默模式".into()
        } else {
            match &registered {
                Some(text) => format!("就绪 · 按 {} 截图", crate::hotkey::pretty(text)),
                None => "就绪 · 快捷键注册失败（候选均被占用），请用托盘菜单截图".into(),
            }
        };

        let ctrl = Self {
            hotkey_text: Mutex::new(registered),
            status: Mutex::new(status),
            config: Mutex::new(config),
            result: Mutex::new(String::new()),
            timing_text: Mutex::new(String::new()),
            result_lines: Mutex::new(String::new()),
            result_merged: Mutex::new(String::new()),
            merged_view: AtomicBool::new(false),
            error_hint: Mutex::new(None),
            view: Mutex::new(initial_view),
            silent,
            selecting: AtomicBool::new(false),
            hotkey_at: Mutex::new(None),
            saved_json: Mutex::new(String::new()),
            quit: AtomicBool::new(false),
            window_request: AtomicBool::new(false),
            exit_code: AtomicI32::new(0),
            tray_request: AtomicBool::new(false),
            icon_data,
            recent: Mutex::new(VecDeque::new()),
            recent_seq: AtomicU64::new(0),
            flash_tooltip: Mutex::new(None),
            applied_tooltip: Mutex::new(None),
            tx_work,
            hotkey_ctl,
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

    /// 结果框当前是否为「合并段落」视图。
    pub fn merged_view(&self) -> bool {
        self.merged_view.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 切换「按原行 / 合并段落」：直接用缓存的两份排版文本替换结果框内容（无需重跑模型）。
    /// 注意会覆盖用户对结果框的手动编辑。
    pub fn set_merged_view(&self, merged: bool) {
        self.merged_view.store(merged, std::sync::atomic::Ordering::Relaxed);
        let text = if merged {
            self.result_merged.lock_or_recover().clone()
        } else {
            self.result_lines.lock_or_recover().clone()
        };
        *self.result.lock_or_recover() = text;
    }

    /// 把一帧现成的图像（如剪贴板图片）直接送去识别，不经过选区。
    pub fn submit_frame(&self, frame: Frame, trigger: Trigger) {
        *self.error_hint.lock_or_recover() = None;
        *self.status.lock_or_recover() = "识别中…".into();
        self.show_toast("识别中…", 30_000);
        let now = Instant::now();
        let item = WorkItem { frame, hotkey_at: now, submit_at: now, capture_ms: 0.0, trigger };
        if self.tx_work.send(item).is_err() {
            *self.status.lock_or_recover() = "识别线程已退出".into();
            self.request_window();
        }
        crate::tray_loop::wake();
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
                        submit_at: Instant::now(),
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
        *self.hotkey_at.lock_or_recover() = Some(Instant::now());
        *self.error_hint.lock_or_recover() = None; // 新一轮截图清除上一轮的错误提示
        *self.status.lock_or_recover() = "选区中：拖拽选择，ESC 取消".into();
        tracing::debug!("开始选区");
        // 用户拖选区的这段时间里，引擎子进程并行启动并加载模型：
        // 把约 370 ms 的加载藏进交互里，空闲退出再激进也不拖慢出字。
        self.tx_work.prewarm();
        let layered = self.config.lock_or_recover().capture_layered;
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
                crate::tray_loop::wake();
            });
        if let Err(err) = spawned {
            // 复位状态，否则 selecting 卡死、之后永远无法再截图
            self.selecting.store(false, Ordering::SeqCst);
            *self.status.lock_or_recover() = format!("启动选区失败：{err}");
            if self.silent {
                eprintln!("FeatherOCR：启动选区失败：{err}");
                self.set_exit_code(1);
                self.set_quit();
            }
        }
    }

    /// 处理选区完成报告（托盘阶段由消息泵调，GUI 阶段由 logic 调）。
    pub fn handle_selection(&self, done: SelectionDone) {
        let SelectionDone { frame, error, capture_ms, trigger } = done;
        tracing::debug!("选区结束：{capture_ms:.0} ms，frame={}", frame.is_some());
        self.selecting.store(false, Ordering::SeqCst);
        match frame {
            Some(frame) => {
                *self.status.lock_or_recover() = "识别中…".into();
                self.show_toast("识别中…", 30_000);
                *self.timing_text.lock_or_recover() = format!("选区 {capture_ms:.0} ms");
                let at = self.hotkey_at.lock_or_recover().take().unwrap_or_else(Instant::now);
                if self
                    .tx_work
                    .send(WorkItem {
                        frame,
                        hotkey_at: at,
                        submit_at: Instant::now(),
                        capture_ms,
                        trigger,
                    })
                    .is_err()
                {
                    *self.status.lock_or_recover() = "识别线程已退出".into();
                    // 不会再有 worker 事件：静默 CLI 直接失败退出，其余情况弹窗展示状态
                    if self.silent {
                        eprintln!("FeatherOCR：识别线程已退出");
                        self.set_exit_code(1);
                        self.set_quit();
                    } else {
                        self.request_window();
                    }
                    return;
                }
                // 静默场景（--silent，或开启「小选区静默复制」且自动复制开启）不能在此弹窗：
                // 是否静默取决于识别结果的字数，由 handle_worker 在判定 silence == false 后再弹窗。
                let defer_window = self.silent || {
                    let cfg = self.config.lock_or_recover();
                    cfg.silent_small && cfg.auto_copy
                };
                if !defer_window {
                    self.request_window();
                }
            }
            None => {
                // 静默 CLI：用户取消选区 = 退出（退出码 2），不弹窗
                if self.silent {
                    eprintln!("FeatherOCR：已取消选区");
                    self.set_exit_code(2);
                    self.set_quit();
                }
                // 取消（无错误）也记一条：取消率/交互成本是真实使用数据的一部分
                if error.is_none() && self.config.lock_or_recover().usage_log {
                    telemetry::log(&serde_json::json!({
                        "v": 1,
                        "ts": telemetry::utc_iso_now(),
                        "ms": telemetry::epoch_ms(),
                        "kind": "selection_cancel",
                        "trigger": trigger.as_str(),
                        "capture_ms": (capture_ms * 10.0).round() / 10.0,
                    }));
                }
                *self.status.lock_or_recover() =
                    error.map(|e| format!("截图失败：{e}")).unwrap_or_else(|| "已取消".into());
            }
        }
    }

    /// 识别结果要弹窗展示时：若窗口当前停在设置页，切到结果页，否则弹出后用户看到的仍是设置。
    fn show_result_view(&self) {
        let mut view = self.view.lock_or_recover();
        if matches!(*view, View::Settings) {
            *view = View::Result;
        }
    }

    /// 处理 OCR 工作线程事件。
    pub fn handle_worker(&self, event: WorkerEvent) {
        match event {
            WorkerEvent::Recognized { result, end_to_end_ms, meta } => {
                tracing::info!(
                    "识别结束：松手→出字 {:.0} ms（按键起 {end_to_end_ms:.0} ms），预热领先 {:?} ms，ok={}",
                    meta.infer_wait_ms,
                    meta.prewarm_lead_ms.map(|v| v.round()),
                    result.is_ok()
                );
                // 引导期间（含首启先按快捷键截图）一旦有识别结果，视为已完成引导并切到结果页，
                // 否则弹出的仍是引导页，用户看不到识别结果。
                if matches!(*self.view.lock_or_recover(), View::Onboarding) {
                    self.finish_onboarding();
                }
                if std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some() {
                    let (ws, pv) = crate::memory_pair();
                    eprintln!(
                        "FEATHEROCR_BENCH gui_loaded_ws_mb={ws:.1} gui_loaded_private_mb={pv:.1}"
                    );
                }
                let (usage_log, provider, cjk_spaces) = {
                    let cfg = self.config.lock_or_recover();
                    (cfg.usage_log, cfg.provider.clone(), cfg.insert_cjk_spaces)
                };
                let tele = match result {
                    Ok(result) => {
                        let timing = result.timing;
                        *self.timing_text.lock_or_recover() = format!(
                            "松手→出字 {:.0} ms（加载 {:.0} · 检测 {:.0} · 识别 {:.0}）",
                            meta.infer_wait_ms, timing.load_ms, timing.det_ms, timing.rec_ms
                        );
                        let lines = result.text.lines().filter(|l| !l.trim().is_empty()).count();
                        let boxes = result.boxes.len();
                        // 同一份识别结果缓存两种排版：按原行 / 合并段落，结果窗口可一键切换。
                        let merged = result.text_merged(cjk_spaces);
                        let text_lines = result.text;
                        *self.result_lines.lock_or_recover() = text_lines.clone();
                        *self.result_merged.lock_or_recover() = merged.clone();
                        let text = if self.merged_view() { merged } else { text_lines };
                        let chars = text.chars().count();
                        // 静默展示判定：
                        // - 命令行静默（--silent）：总静默，且强制复制；
                        // - 小选区静默（自适应展示）：仅当开启且自动复制开启、且选区小/文字少。
                        let small = is_small(meta.w, meta.h, chars);
                        let (auto_copy, silent_small, clipboard_auto_copy) = {
                            let cfg = self.config.lock_or_recover();
                            (cfg.auto_copy, cfg.silent_small, cfg.clipboard_auto_copy)
                        };
                        // 剪贴板触发的识别不覆写剪贴板：用户刚复制的很可能是要发给别人的图片，
                        // 结果在窗口里手动复制；同时不走静默分支（否则既不复制又不弹窗，结果就丢了）。
                        let from_clipboard = matches!(meta.trigger, Trigger::Clipboard);
                        // 剪贴板触发时需用户在设置里明确开启「识别后写回剪贴板」才复制
                        let copy_allowed = auto_copy && (!from_clipboard || clipboard_auto_copy);
                        let do_copy = self.silent || copy_allowed;
                        let mut copied = false;
                        let silence = self.silent || (silent_small && copy_allowed && small);
                        let display = if silence { "silent" } else { "window" };
                        let trimmed = text.trim();
                        if do_copy && !trimmed.is_empty() {
                            let copy_status =
                                match Clipboard::new().and_then(|mut c| c.set_text(text.clone())) {
                                    Ok(()) => {
                                        copied = true;
                                        if self.silent {
                                            format!("已复制 {chars} 字")
                                        } else {
                                            "识别完成，已复制".into()
                                        }
                                    }
                                    Err(err) => {
                                        tracing::warn!("复制失败：{err}");
                                        if self.silent {
                                            self.set_exit_code(1);
                                            format!("复制失败：{err}")
                                        } else {
                                            "识别完成，复制失败（见日志）".into()
                                        }
                                    }
                                };
                            *self.status.lock_or_recover() = copy_status;
                        } else {
                            *self.status.lock_or_recover() = if trimmed.is_empty() {
                                "未识别到文字".into()
                            } else {
                                "识别完成".into()
                            };
                        }
                        // 完成提示：浮标由「识别中…」改成结果，约 1.8 秒后自动消失
                        if !matches!(meta.trigger, Trigger::Bench) {
                            let toast_msg = if trimmed.is_empty() {
                                "未识别到文字".to_string()
                            } else if copied {
                                format!("✓ 已复制 {chars} 字")
                            } else if do_copy {
                                "识别完成，复制失败".to_string()
                            } else {
                                "✓ 识别完成".to_string()
                            };
                            self.show_toast(&toast_msg, 1800);
                        }
                        *self.result.lock_or_recover() = text.clone();
                        *self.error_hint.lock_or_recover() = None;
                        // 最近截图：供托盘子菜单回看/重新复制
                        if !trimmed.is_empty() {
                            self.push_recent(text.clone(), meta.w, meta.h);
                        }
                        if silence {
                            if trimmed.is_empty() {
                                self.flash("未识别到文字");
                            } else {
                                self.flash(&format!("✓ 已复制 {chars} 字"));
                            }
                            if self.silent {
                                self.set_quit();
                            }
                        } else {
                            self.show_result_view();
                            self.request_window();
                        }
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
                            "infer_wait_ms": r1(meta.infer_wait_ms),
                            "prewarm_hit": meta.prewarm_lead_ms.is_some(),
                            "prewarm_lead_ms": meta.prewarm_lead_ms.map(r1),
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
                            "display": display,
                        })
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        *self.status.lock_or_recover() = format!("识别失败：{err}");
                        self.show_toast("识别失败", 2500);
                        self.result.lock_or_recover().clear();
                        self.result_lines.lock_or_recover().clear();
                        self.result_merged.lock_or_recover().clear();
                        *self.error_hint.lock_or_recover() = crate::error_hint(&err);
                        if self.silent {
                            eprintln!("FeatherOCR：识别失败：{msg}");
                            self.set_exit_code(1);
                            self.set_quit();
                        } else {
                            self.show_result_view();
                            self.request_window();
                        }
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
                            "infer_wait_ms": r1(meta.infer_wait_ms),
                            "prewarm_hit": meta.prewarm_lead_ms.is_some(),
                            "prewarm_lead_ms": meta.prewarm_lead_ms.map(r1),
                            "ok": false,
                            "error": msg.lines().next().unwrap_or("")
                                .chars().take(200).collect::<String>(),
                            "provider": provider,
                            "cjk_spaces": cjk_spaces,
                            "display": "window",
                        })
                    }
                };
                if usage_log {
                    telemetry::log(&tele);
                }
            }
            WorkerEvent::Unloaded => {
                if std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some() {
                    let (ws, pv) = crate::memory_pair();
                    eprintln!(
                        "FEATHEROCR_BENCH gui_unloaded_ws_mb={ws:.1} gui_unloaded_private_mb={pv:.1}"
                    );
                    self.save_config_or_warn();
                    std::process::exit(0);
                }
                *self.status.lock_or_recover() = "已卸载模型（空闲）".into();
            }
        }
    }

    // ---------- 事件排空（两个阶段共用） ----------

    pub fn drain_hotkey(&self) {
        let rx = self.rx_hotkey.lock_or_recover();
        while rx.try_recv().is_ok() {
            self.on_hotkey();
        }
    }

    pub fn drain_ctrl(&self) {
        let rx = self.rx_ctrl.lock_or_recover();
        while let Ok(event) = rx.try_recv() {
            self.handle_selection(event);
        }
    }

    pub fn drain_worker(&self) {
        let rx = self.rx_work.lock_or_recover();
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
                    *self.view.lock_or_recover() = View::Settings;
                    self.request_window();
                }
                MENU_QUIT => self.set_quit(),
                // 最近截图条目：单击重新复制到剪贴板
                id if id.starts_with("recent-") => {
                    let text = id
                        .strip_prefix("recent-")
                        .and_then(|s| s.parse::<u64>().ok())
                        .and_then(|seq| {
                            self.recent
                                .lock_or_recover()
                                .iter()
                                .find(|r| r.seq == seq)
                                .map(|r| r.text.clone())
                        });
                    if let Some(text) = text {
                        match Clipboard::new().and_then(|mut c| c.set_text(text)) {
                            Ok(()) => self.flash("✓ 已复制"),
                            Err(err) => {
                                tracing::warn!("复制失败：{err}");
                                self.flash("复制失败");
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        // 必须排空：托盘还会产生 Enter/Move/Leave 等事件，消息泵不再 10ms 轮询后，
        // 一轮只取一条会让排在后面的 DoubleClick 卡在 channel 里直到下次唤醒。
        while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
            if matches!(event, tray_icon::TrayIconEvent::DoubleClick { .. }) {
                self.start_selection(Trigger::TrayDoubleClick);
            }
        }
    }

    // ---------- 窗口与退出信号 ----------

    /// 托盘图标像素数据（GUI 窗口复用，避免重复采样计算）。
    pub fn icon_data(&self) -> egui::IconData {
        self.icon_data.clone()
    }

    pub fn request_window(&self) {
        self.window_request.store(true, Ordering::SeqCst);
    }

    pub fn take_window_request(&self) -> bool {
        self.window_request.swap(false, Ordering::SeqCst)
    }

    pub fn take_tray_request(&self) -> bool {
        self.tray_request.swap(false, Ordering::SeqCst)
    }

    pub fn set_quit(&self) {
        self.quit.store(true, Ordering::SeqCst);
    }

    pub fn take_quit(&self) -> bool {
        self.quit.swap(false, Ordering::SeqCst)
    }

    /// 只查看退出标志、不清除。GUI 阶段用它来关窗，把标志留给 `main` 循环的 `take_quit`，
    /// 否则窗口关闭后程序会退回托盘而不是退出。
    pub fn quit_requested(&self) -> bool {
        self.quit.load(Ordering::SeqCst)
    }

    // ---------- 命令行静默模式 ----------

    pub fn set_exit_code(&self, code: i32) {
        self.exit_code.store(code, Ordering::SeqCst);
    }

    pub fn exit_code(&self) -> i32 {
        self.exit_code.load(Ordering::SeqCst)
    }

    // ---------- 托盘（最近截图 / 气泡提示） ----------

    /// 基础 tooltip：实际生效的快捷键。
    pub fn base_tooltip(&self) -> String {
        self.hotkey_text
            .lock_or_recover()
            .clone()
            .map(|t| format!("FeatherOCR · {} 截图", crate::hotkey::pretty(&t)))
            .unwrap_or_else(|| "FeatherOCR · 托盘菜单截图".into())
    }

    /// （重建）创建托盘图标与菜单，替换旧托盘。最近截图子菜单含当前条目。
    /// `tray` 为托盘句柄槽位（由 main 持有；TrayIcon 含 Rc，不能放进 Controller）。
    pub fn build_tray(&self, tray: &Mutex<Option<TrayIcon>>) -> anyhow::Result<()> {
        // 托盘已存在：只原地替换菜单，不销毁重建图标——重建会让 Windows 11 托盘图标
        // 短暂消失、溢出区位置被重置。
        if let Some(existing) = tray.lock_or_recover().as_ref() {
            existing.set_menu(Some(Box::new(self.build_menu()?)));
            return Ok(());
        }
        let data = self.icon_data.clone();
        let icon =
            Icon::from_rgba(data.rgba, data.width, data.height).context("创建托盘图标失败")?;
        let menu = self.build_menu()?;
        let base_tip = self.base_tooltip();
        let new_tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_tooltip(base_tip.clone())
            .build()
            .context("创建系统托盘失败")?;
        *tray.lock_or_recover() = Some(new_tray);
        // 新托盘带的是基础 tooltip；缓存同步，下一轮 refresh_tooltip 才能正确判断是否需要更新
        *self.applied_tooltip.lock_or_recover() = Some(base_tip);
        Ok(())
    }

    fn build_menu(&self) -> anyhow::Result<Menu> {
        let menu = Menu::new();
        let capture = MenuItem::with_id(MenuId::from(MENU_CAPTURE), "截图", true, None);
        let settings = MenuItem::with_id(MenuId::from(MENU_SETTINGS), "设置…", true, None);
        let quit = MenuItem::with_id(MenuId::from(MENU_QUIT), "退出", true, None);
        menu.append(&capture).context("创建托盘菜单失败")?;
        menu.append(&settings).context("创建托盘菜单失败")?;

        // 最近截图子菜单
        let recent = self.recent.lock_or_recover();
        let sub = Submenu::new("最近截图", true);
        if recent.is_empty() {
            let empty =
                MenuItem::with_id(MenuId::from("recent-empty"), "（暂无截图）", false, None);
            sub.append(&empty).context("创建托盘菜单失败")?;
        } else {
            for item in recent.iter() {
                let mut preview: String = item.text.chars().take(16).collect();
                if item.text.chars().count() > 16 {
                    preview.push('…');
                }
                let label = format!("{preview}（{}×{}）", item.w, item.h);
                let mi = MenuItem::with_id(
                    MenuId::from(format!("recent-{}", item.seq)),
                    label,
                    true,
                    None,
                );
                sub.append(&mi).context("创建托盘菜单失败")?;
            }
        }
        menu.append(&sub).context("创建托盘菜单失败")?;
        menu.append(&quit).context("创建托盘菜单失败")?;
        Ok(menu)
    }

    /// 记录最近截图（同一文本视为同一次，仅刷新排序；保留 RECENT_MAX 条）。
    /// 托盘「最近截图」子菜单变化时置 `tray_request`，由消息泵重建托盘。
    pub fn push_recent(&self, text: String, w: u32, h: u32) {
        let mut text = text;
        if text.chars().count() > 2000 {
            text = text.chars().take(2000).collect();
        }
        let seq = self.recent_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let mut recent = self.recent.lock_or_recover();
        if let Some(front) = recent.front_mut()
            && front.text == text
        {
            front.seq = seq;
            self.tray_request.store(true, Ordering::SeqCst);
            return;
        }
        recent.push_front(RecentItem { seq, text, w, h });
        while recent.len() > RECENT_MAX {
            recent.pop_back();
        }
        self.tray_request.store(true, Ordering::SeqCst);
    }

    /// 托盘气泡提示：记录待显示内容，由 refresh_tooltip 在下一轮消息泵应用。
    pub fn flash(&self, msg: &str) {
        *self.flash_tooltip.lock_or_recover() =
            Some((msg.to_string(), Instant::now() + FLASH_DURATION));
    }

    /// 鼠标旁的识别进度浮标（命令行静默模式不显示）。
    fn show_toast(&self, msg: &str, ttl_ms: u32) {
        if !self.silent {
            crate::toast::show(msg, ttl_ms);
        }
    }

    /// 应用/恢复 tooltip（消息泵每轮调用）：有未过期的气泡 → 应用；
    /// 否则恢复基础 tooltip。
    pub fn refresh_tooltip(&self, tray: &Mutex<Option<TrayIcon>>) {
        let tip = {
            let mut flash = self.flash_tooltip.lock_or_recover();
            if let Some((msg, until)) = flash.as_ref() {
                if Instant::now() < *until {
                    Some(msg.clone())
                } else {
                    *flash = None;
                    None
                }
            } else {
                None
            }
        };
        let tip = tip.unwrap_or_else(|| self.base_tooltip());
        // 去重：文本与托盘当前生效的一致就不动，避免无谓的 Shell_NotifyIconW(NIM_MODIFY)
        let mut applied = self.applied_tooltip.lock_or_recover();
        if applied.as_deref() == Some(tip.as_str()) {
            return;
        }
        if let Some(t) = tray.lock_or_recover().as_ref()
            && t.set_tooltip(Some(tip.as_str())).is_ok()
        {
            *applied = Some(tip);
        }
    }

    /// 消息泵下次必须醒来的最长等待：有未过期的气泡提示时返回剩余时间
    /// （到点要恢复基础 tooltip），否则 `None`（可无限期休眠）。
    pub fn tooltip_timeout(&self) -> Option<Duration> {
        let flash = self.flash_tooltip.lock_or_recover();
        flash.as_ref().map(|(_, until)| until.saturating_duration_since(Instant::now()))
    }

    /// 把最新的识别设置（空闲退出秒数、中西文补空格、推理设备）推给工作线程，立即生效。
    pub fn apply_worker_settings(&self) {
        let cfg = self.config.lock_or_recover();
        self.tx_work.reconfigure(&cfg);
    }

    /// 让全局快捷键热生效：在快捷键线程里注销旧键、注册新键。
    /// 新键被占用 / 无效时保留旧键并在状态栏提示；成功后重建托盘以刷新提示里的快捷键文本。
    pub fn apply_hotkey(&self, text: &str) {
        if self.silent {
            return;
        }
        let Some(ctl) = self.hotkey_ctl.as_ref() else {
            *self.status.lock_or_recover() = "快捷键线程不可用，请用托盘菜单截图".into();
            return;
        };
        match ctl.rebind(text) {
            Some(active) => {
                let shown = crate::hotkey::pretty(&active);
                *self.hotkey_text.lock_or_recover() = Some(active);
                *self.status.lock_or_recover() = format!("已保存 · 快捷键 {shown} 已生效");
                self.tray_request.store(true, Ordering::SeqCst);
            }
            None => {
                let wanted = crate::hotkey::pretty(text);
                let current = self.hotkey_text.lock_or_recover().clone();
                *self.status.lock_or_recover() = match current {
                    Some(t) => format!(
                        "快捷键 {wanted} 无法注册（被占用或无效），仍使用 {}",
                        crate::hotkey::pretty(&t)
                    ),
                    None => format!("快捷键 {wanted} 无法注册（被占用或无效），请换一个"),
                };
            }
        }
    }

    // ---------- 配置 ----------

    /// 保存配置；与上次成功写盘的内容完全一致时跳过（不重复写 config.json）。
    pub fn save_config(&self) -> anyhow::Result<()> {
        let cfg = self.config.lock_or_recover();
        let json = serde_json::to_string(&*cfg)?;
        let mut last = self.saved_json.lock_or_recover();
        if *last == json {
            return Ok(());
        }
        cfg.save()?;
        *last = json;
        Ok(())
    }

    /// 保存配置，失败只记 warn 日志（界面事件、退出路径等无法向用户上报的场合用）。
    pub fn save_config_or_warn(&self) {
        if let Err(e) = self.save_config() {
            tracing::warn!("保存配置失败：{e:#}");
        }
    }

    /// 完成首次引导：标记已引导、持久化并跳到结果页。
    pub fn finish_onboarding(&self) {
        {
            let mut cfg = self.config.lock_or_recover();
            cfg.onboarded = true;
            if let Err(e) = cfg.save() {
                tracing::warn!("保存引导状态失败：{e:#}");
            }
        }
        *self.view.lock_or_recover() = View::Result;
    }

    // ---------- 版本更新 ----------

    /// 在命名后台线程里跑更新任务；线程创建失败时复位忙标志并把错误展示给用户
    /// （与选区线程一致，不用会 panic 的 `thread::spawn`）。
    fn spawn_update_task(
        self: &Arc<Self>,
        name: &str,
        task: impl FnOnce(Arc<Self>) + Send + 'static,
    ) {
        let this = self.clone();
        if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(move || task(this)) {
            tracing::warn!("启动后台线程 {name} 失败：{e}");
            *self.update_state.lock_or_recover() =
                UpdateState::Error(format!("启动后台线程失败：{e}"));
            self.update_busy.store(false, Ordering::SeqCst);
        }
    }

    /// 读取更新源；空则置 Error 并返回 None。
    fn update_base(&self) -> Option<String> {
        let base = self.config.lock_or_recover().update_url.trim().to_owned();
        if base.is_empty() {
            *self.update_state.lock_or_recover() =
                UpdateState::Error("未配置更新源（设置页填写）".into());
            return None;
        }
        Some(base)
    }

    /// 当前更新状态（供设置页展示）。
    pub fn update_state(&self) -> UpdateState {
        self.update_state.lock_or_recover().clone()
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
        *self.update_state.lock_or_recover() = UpdateState::Checking;
        self.spawn_update_task("featherocr-update-check", move |this| {
            match update::check_latest(&base) {
                CheckOutcome::Available(info) => {
                    tracing::info!("发现新版本 v{}", info.version);
                    *this.update_state.lock_or_recover() = UpdateState::Available(info);
                }
                CheckOutcome::UpToDate => {
                    *this.update_state.lock_or_recover() = UpdateState::UpToDate;
                }
                CheckOutcome::Error(e) => {
                    tracing::warn!("检查更新失败：{e}");
                    *this.update_state.lock_or_recover() = UpdateState::Error(e);
                }
            }
            this.update_busy.store(false, Ordering::SeqCst);
            // 状态已变：唤醒 GUI 重绘（窗口静置时不再定时轮询）
            crate::tray_loop::wake();
        });
    }

    /// 下载并应用已发现的更新：校验 → 暂存 → 生成替换脚本 → 重启本程序。
    pub fn apply_update(self: &Arc<Self>) {
        if self.update_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let info = match &*self.update_state.lock_or_recover() {
            UpdateState::Available(info) => info.clone(),
            _ => {
                self.update_busy.store(false, Ordering::SeqCst);
                return;
            }
        };
        *self.update_state.lock_or_recover() = UpdateState::Downloading;
        self.spawn_update_task("featherocr-update-apply", move |this| {
            let res = (|| -> anyhow::Result<()> {
                let base = this.config.lock_or_recover().update_url.trim().to_owned();
                let exe = std::env::current_exe()?;
                let exe_dir =
                    exe.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
                let exe_name = exe
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "featherocr-app.exe".into());
                // 先确认能写安装目录再下载：没权限时 xcopy 会静默失败并拉起旧版，用户毫无提示。
                update::ensure_dir_writable(&exe_dir)?;
                // 流式下载到磁盘并边写边校验，整包不进内存；中间 zip 由 fetch_and_stage 清理
                let root = update::update_root()?;
                let stage = update::fetch_and_stage(&base, &info, &root)?;
                // 覆盖前：确认 stage 里有目标 exe，并备份将被覆盖的旧文件（bat 失败时据此还原）
                update::prepare_rollback(&stage, &exe_dir, &exe_name, &root)?;
                update::write_apply_bat(&root, &exe_dir, &exe_name, std::process::id())?;
                Ok(())
            })();
            match res {
                Ok(()) => {
                    *this.update_state.lock_or_recover() =
                        UpdateState::ReadyToRestart { version: info.version.clone() };
                    crate::tray_loop::wake();
                    // 触发替换脚本并退出当前进程：脚本按本进程 PID 轮询等待退出，
                    // 超时才强杀，再覆盖并重启。脚本没能启动时不退出，把错误展示给用户。
                    match update::update_root().map(|r| r.join("apply-update.bat")) {
                        Ok(bat) if bat.is_file() => match update::launch_apply_bat(&bat) {
                            // 走正常退出流程（托盘图标移除、日志/配置 flush、Drop 回收子进程），
                            // 不用 process::exit。脚本按 PID 轮询等待本进程退出，不需要先 sleep。
                            Ok(()) => this.set_quit(),
                            Err(e) => {
                                tracing::warn!("启动更新脚本失败：{e:#}");
                                *this.update_state.lock_or_recover() =
                                    UpdateState::Error(format!("启动更新脚本失败：{e:#}"));
                            }
                        },
                        _ => {
                            *this.update_state.lock_or_recover() =
                                UpdateState::Error("无法定位更新脚本".into());
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("应用更新失败：{e:#}");
                    *this.update_state.lock_or_recover() = UpdateState::Error(format!("{e:#}"));
                }
            }
            this.update_busy.store(false, Ordering::SeqCst);
            crate::tray_loop::wake();
        });
    }
}

/// 保留 1 位小数（埋点里的毫秒数字段）。
fn r1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

/// 静默复制判定：选区面积小（≤ SMALL_AREA_PX 物理像素）或文字少（≤ SMALL_CHARS 字）。
fn is_small(w: u32, h: u32, chars: usize) -> bool {
    (w as u64 * h as u64) <= SMALL_AREA_PX || chars <= SMALL_CHARS
}

/// Arc 便捷别名（App 与消息泵共享同一控制器）。
pub type Shared = Arc<Controller>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_area_is_silent() {
        // 约 550×360：小于 20 万像素 → 静默
        assert!(is_small(550, 360, 100));
        // 整屏：不静默
        assert!(!is_small(1920, 1080, 500));
        // 大字少：文字量阈值兜底
        assert!(is_small(1200, 800, 10));
        // 又大字又多：弹窗
        assert!(!is_small(1600, 900, 300));
    }

    #[test]
    fn small_threshold_boundary() {
        // 恰好等于阈值 → 静默
        assert!(is_small(500, 400, 80));
        // 超阈值且文字多 → 弹窗
        assert!(!is_small(501, 401, 80));
    }
}
