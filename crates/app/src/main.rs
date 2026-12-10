//! FeatherOCR 桌面程序：托盘优先的低内存架构。
//!
//! 两阶段生命周期：
//! 1. **托盘阶段**（常驻）：主线程跑轻量 Win32 消息泵（[tray_loop]）服务托盘与菜单，
//!    不创建任何 GUI 资源（无 eframe、无窗口、无 GL 上下文、无字体）——常驻内存
//!    贴近裸引擎基线。
//! 2. **GUI 阶段**（按需）：识别完成或打开设置时才 `eframe::run_native`，结果窗口
//!    展示；用户关窗后 eframe 整体销毁（GL 上下文、驱动映射、字体映射随窗口释放），
//!    回到托盘阶段。winit 在 Windows 上允许再次创建事件循环，因此可反复进出。
//!
//! 所有共享状态在 [state::Controller]；OCR 全程在后台线程，与 GUI 生命周期解耦。

#![deny(unsafe_code)]
// release 构建走 Windows 子系统：双击/开机自启不弹 cmd 窗口（命令行模式见 console.rs）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod clipboard_watch;
mod config;
mod console;
mod fonts;
mod hotkey;
mod logging;
mod single_instance;
mod state;
mod telemetry;
mod toast;
mod tray_loop;
mod update;
mod worker;

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use eframe::egui;
use state::{Controller, Shared, UpdateState, View};
use tray_icon::TrayIcon;
use tray_loop::TrayOutcome;
use worker::Trigger;

use crate::config::Config;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn main() {
    let _ = *START;
    // 命令行模式需要往终端输出；GUI/托盘模式不碰控制台
    if std::env::args().any(|a| matches!(a.as_str(), "--ocr" | "--silent" | "--bench")) {
        console::attach_parent();
    }
    let code = match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("FeatherOCR 启动失败：{err:#}");
            1
        }
    };
    std::process::exit(code);
}

/// 命令行参数。`--silent` 单独使用时等价于 `--ocr --silent`
/// （静默模式必须有一次截图取字才有意义）。
fn parse_cli() -> (bool, bool) {
    let args: Vec<String> = std::env::args().collect();
    let silent = args.iter().any(|a| a == "--silent");
    let ocr = silent || args.iter().any(|a| a == "--ocr");
    (ocr, silent)
}

fn run() -> Result<i32> {
    // 先初始化日志（失败静默降级），保证后续任何分支都有日志可用。
    logging::init();
    featherocr_capture::ensure_dpi_aware().context("设置 DPI 感知失败")?;

    if std::env::args().any(|arg| arg == "--bench") {
        bench()?;
        return Ok(0);
    }

    let (ocr, silent) = parse_cli();
    // 静默 CLI 是短命进程：不占用单实例（无托盘/快捷键冲突，可与常驻实例并存）。
    // 守卫必须活到 run() 结束（之前写在 if 块里，块一结束互斥体就被释放，双开检测等于没开）。
    let instance = if silent {
        None
    } else {
        match single_instance::acquire()? {
            Some(guard) => Some(guard),
            None => {
                // 已有实例：通知它弹出窗口后静默退出；通知失败（旧版本实例）才弹提示框
                if !single_instance::notify_existing() {
                    show_already_running();
                }
                return Ok(0);
            }
        }
    };
    let mut config = Config::load().unwrap_or_else(|err| {
        tracing::warn!("读取配置失败，使用默认值：{err}");
        Config::default()
    });
    // 模型/DLL 路径缓存：首次启动或缓存失效时解析一次并写盘，
    // 避免每次启动向上扫多级目录。
    if crate::worker::resolve_paths(&mut config)
        && let Err(err) = config.save()
    {
        tracing::warn!("保存路径缓存失败：{err}");
    }
    let ctrl: Shared = Arc::new(Controller::new(config, silent, app_icon())?);
    // 再次启动时唤醒本实例：弹出窗口（GUI 已开则置前）
    if let Some(guard) = &instance {
        let c = ctrl.clone();
        single_instance::spawn_wake_listener(guard, move || {
            c.request_window();
            tray_loop::wake();
        });
    }
    if !silent {
        // 开机自启指向的 exe 变了（程序被移动）时自动改写；调试构建不改，免得污染已安装的路径
        if !cfg!(debug_assertions) {
            autostart::refresh();
        }
        clipboard_watch::sync(&ctrl);
    }
    // 启动时后台检查更新（仅在配置了更新源且开启自动检查时）。
    // 注意：先读配置并释放锁再触发——check_update 内部会再次读配置，持锁调用会死锁。
    let should_check = {
        let cfg = ctrl.config.lock().unwrap();
        cfg.auto_check_update && !cfg.update_url.trim().is_empty()
    };
    if should_check {
        ctrl.check_update();
    }
    // 托盘句柄槽位：TrayIcon 含 Rc（非 Send/Sync），不能放进 Controller 或 GUI App；
    // 由托盘阶段持有，Controller 通过 tray_request 标记请求重建。
    let tray_slot: Mutex<Option<TrayIcon>> = Mutex::new(None);
    // 托盘（含「最近截图」子菜单）。静默 CLI 不需要托盘（也不弹窗）。
    if !silent {
        ctrl.build_tray(&tray_slot)?;
    }
    let startup_ms = START.elapsed().as_secs_f32() * 1000.0;
    tracing::info!("FeatherOCR 托盘就绪：{startup_ms:.1} ms");
    // 使用埋点：启动事件（版本、托盘就绪耗时、实际注册的快捷键、提供者）
    {
        let (usage_log, provider) = {
            let cfg = ctrl.config.lock().unwrap();
            (cfg.usage_log, cfg.provider.clone())
        };
        if usage_log {
            telemetry::log(&serde_json::json!({
                "v": 1,
                "ts": telemetry::utc_iso_now(),
                "ms": telemetry::epoch_ms(),
                "kind": "start",
                "version": featherocr_engine::VERSION,
                "tray_ready_ms": (startup_ms * 10.0).round() / 10.0,
                "hotkey": ctrl.hotkey_text.lock().unwrap().clone(),
                "provider": provider,
            }));
        }
    }

    // 命令行 --ocr：启动即发起一次选区（等同按快捷键；静默模式识别后复制并退出）。
    // 静默 CLI 始终用交互式选区覆盖层，杜绝第三方程序静默抓屏。
    if ocr {
        ctrl.start_selection(Trigger::Cli);
    }

    // 调试：FEATHEROCR_SHOW_ON_START=1 启动即弹窗（正常启动隐藏在托盘）
    // 首次使用（未完成引导）直接弹出引导页，而不是静默蹲在托盘；之后正常驻留托盘。
    let mut show_now = std::env::var_os("FEATHEROCR_SHOW_ON_START").is_some()
        || (!silent && !ocr && !ctrl.config.lock().unwrap().onboarded);
    if silent {
        show_now = false;
    }
    let bench_once = std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some();
    let mut bench_sessions = 0;
    loop {
        if !show_now {
            match tray_loop::run(&ctrl, &tray_slot) {
                TrayOutcome::Quit => break,
                TrayOutcome::ShowWindow => {}
            }
        }
        show_now = false;
        run_gui_session(&ctrl)?;
        // 窗口已关：修剪工作集，让 GL/驱动映射的页立刻归还系统
        trim_working_set();
        // GUI 阶段销毁后的常驻内存（验证 GL/驱动映射已归还）
        if bench_once {
            let (ws, pv) = memory_pair();
            eprintln!("FEATHEROCR_BENCH gui_closed_ws_mb={ws:.1} gui_closed_private_mb={pv:.1}");
            // 二次生命周期验证：关窗后再触发一次识别——winit/eframe 应能再次
            // 创建事件循环弹窗（托盘优先架构的核心假设）
            bench_sessions += 1;
            if bench_sessions == 1 {
                ctrl.bench_grab(Duration::from_millis(500));
            }
        }
        if ctrl.take_quit() {
            break;
        }
    }
    // 静默 CLI：退出码由 Controller 记录（0 成功 / 1 错误 / 2 取消选区）
    if silent {
        return Ok(ctrl.exit_code());
    }
    Ok(0)
}

/// GUI 阶段：创建 eframe 窗口，展示结果/设置；用户关窗后返回（eframe 整体销毁）。
fn run_gui_session(ctrl: &Shared) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FeatherOCR")
            .with_inner_size([640.0, 560.0])
            .with_resizable(true)
            .with_active(true)
            .with_icon(app_icon()),
        ..Default::default()
    };
    let ctrl = ctrl.clone();
    eframe::run_native(
        "FeatherOCR",
        options,
        Box::new(move |cc| {
            fonts::install(&cc.egui_ctx);
            let theme = ctrl.config.lock().unwrap().theme.clone();
            apply_visuals(&cc.egui_ctx, &theme);
            // 调试自检：窗口打开 1.5 s 后自动关闭（配合 FEATHEROCR_BENCH_ONCE）
            let auto_close_at = std::env::var_os("FEATHEROCR_BENCH_ONCE")
                .is_some()
                .then(|| Instant::now() + Duration::from_millis(1500));
            Ok(Box::new(FeatherApp {
                ctrl,
                auto_close_at,
                onboard_step: 0,
                hotkey_dirty: false,
                update_url_dirty: false,
                autostart: autostart::is_enabled(),
            }) as Box<dyn eframe::App>)
        }),
    )
    .map_err(|err| anyhow::anyhow!("界面运行失败：{err}"))
}

/// 结果窗口（每个 GUI 会话重建；状态都在 Controller 里）。
struct FeatherApp {
    ctrl: Shared,
    auto_close_at: Option<Instant>,
    /// 引导当前步骤（0..3）。
    onboard_step: usize,
    /// 快捷键输入框内容已变、尚未落盘（失焦/回车时再写盘）。
    hotkey_dirty: bool,
    /// 更新源输入框内容已变、尚未落盘（停止编辑后再写盘）。
    update_url_dirty: bool,
    /// 开机自启当前状态（会话开始时读注册表，切换时同步）。
    autostart: bool,
}

impl FeatherApp {
    fn ui_result(&self, ui: &mut egui::Ui) {
        // ---- 错误指引（模型/dll 缺失等）：暗红卡片 ----
        if let Some(hint) = self.ctrl.error_hint.lock().unwrap().clone() {
            egui::Frame::group(ui.style())
                .fill(themed(
                    ui,
                    egui::Color32::from_rgb(253, 239, 237),
                    egui::Color32::from_rgb(58, 34, 33),
                ))
                .stroke(egui::Stroke::new(
                    1.0,
                    themed(
                        ui,
                        egui::Color32::from_rgb(236, 174, 166),
                        egui::Color32::from_rgb(120, 60, 56),
                    ),
                ))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(egui::RichText::new("⚠ 无法识别").font(bold(14.0)).color(themed(
                        ui,
                        egui::Color32::from_rgb(196, 56, 44),
                        egui::Color32::from_rgb(255, 128, 116),
                    )));
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(&hint).size(13.0).color(themed(
                        ui,
                        egui::Color32::from_rgb(128, 60, 54),
                        egui::Color32::from_rgb(232, 176, 168),
                    )));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("打开日志目录").clicked() {
                            let dir = crate::logging::log_dir().unwrap_or_else(|_| {
                                std::path::PathBuf::from(
                                    std::env::var("APPDATA").unwrap_or_default(),
                                )
                            });
                            let _ = std::process::Command::new("explorer").arg(dir).spawn();
                        }
                        if ui.button("复制错误信息").clicked()
                            && let Ok(mut cb) = arboard::Clipboard::new()
                        {
                            let _ = cb.set_text(hint.clone());
                        }
                    });
                });
            ui.add_space(10.0);
        }
        // ---- 识别结果：深底编辑框（extreme_bg 底色、10px 圆角、14/12 内边距；15px 正文）----
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let mut text = self.ctrl.result.lock().unwrap().clone();
            egui::Frame::default()
                .fill(ui.style().visuals.extreme_bg_color)
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut text)
                            .desired_rows(14)
                            .desired_width(f32::INFINITY)
                            .font(egui::FontId::new(15.0, egui::FontFamily::Proportional))
                            .hint_text("识别结果会显示在这里，可选中复制"),
                    );
                });
            *self.ctrl.result.lock().unwrap() = text;
        });
        ui.add_space(10.0);
        // ---- 操作条：主按钮（强调色）+ 次按钮 + 耗时 ----
        ui.horizontal(|ui| {
            let capture = egui::Button::new(
                egui::RichText::new("重新截图").font(bold(15.0)).color(egui::Color32::WHITE),
            )
            .fill(ACCENT)
            .corner_radius(egui::CornerRadius::same(8));
            if ui.add(capture).clicked() {
                *self.ctrl.view.lock().unwrap() = View::Result;
                self.ctrl.start_selection(worker::Trigger::ResultWindow);
            }
            if ui.add(egui::Button::new("复制全部")).clicked() {
                let text = self.ctrl.result.lock().unwrap().clone();
                if !text.is_empty() {
                    match arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
                        Ok(()) => *self.ctrl.status.lock().unwrap() = "已复制".into(),
                        Err(err) => *self.ctrl.status.lock().unwrap() = format!("复制失败：{err}"),
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let timing = self.ctrl.timing_text.lock().unwrap().clone();
                if self.ctrl.config.lock().unwrap().show_timing {
                    ui.label(&timing);
                } else {
                    ui.label(egui::RichText::new(&timing).weak().small());
                }
                let chars = self.ctrl.result.lock().unwrap().chars().count();
                ui.label(egui::RichText::new(format!("{chars} 字")).weak().small());
            });
        });
    }

    /// 首次使用引导：三步（欢迎 → 快捷键 → 试截图）。完成后持久化并进入结果页。
    fn ui_onboarding(&mut self, ui: &mut egui::Ui) {
        let hotkey = self.ctrl.hotkey_text.lock().unwrap().clone();
        let step = self.onboard_step;

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin::same(28)))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("FeatherOCR").font(bold(30.0)));
                    ui.label(egui::RichText::new("截图取字 · 框选即复制").weak().size(15.0));
                    ui.add_space(24.0);
                    // 步骤点
                    ui.horizontal(|ui| {
                        for i in 0..3 {
                            let on = i == step;
                            let dot = egui::RichText::new("●")
                                .size(12.0)
                                .color(if on {
                                    egui::Color32::from_rgb(84, 160, 255)
                                } else {
                                    egui::Color32::from_rgb(90, 95, 105)
                                });
                            ui.label(dot);
                            if i < 2 {
                                ui.add_space(10.0);
                            }
                        }
                    });
                    ui.add_space(20.0);
                });

                let card = egui::Frame::group(ui.style())
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(18));
                card.show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    match step {
                        0 => {
                            ui.label(egui::RichText::new("欢迎使用").font(bold(17.0)));
                            ui.add_space(8.0);
                            ui.label(
                                "FeatherOCR 是一款轻量截图取字工具：框选屏幕上任意的文字区域，\
                                 自动识别并把文字复制到剪贴板。整个过程本地完成，不联网。",
                            );
                            ui.add_space(8.0);
                            ui.label("下一步：确认你的快捷键。");
                        }
                        1 => {
                            ui.label(egui::RichText::new("快捷键").font(bold(17.0)));
                            ui.add_space(8.0);
                            match &hotkey {
                                Some(k) => {
                                    ui.label(format!("实际生效的快捷键：{k}"));
                                    ui.add_space(6.0);
                                    ui.label("被占用时程序会自动回退到 Ctrl+Alt+F9 / F9。也可以在设置页修改。");
                                }
                                None => {
                                    ui.label("没有可用的全局快捷键（候选均被占用）。");
                                    ui.add_space(6.0);
                                    ui.label("请用托盘菜单或双击托盘图标触发截图；稍后可在设置页自行配置。");
                                }
                            }
                        }
                        _ => {
                            ui.label(egui::RichText::new("试试看").font(bold(17.0)));
                            ui.add_space(8.0);
                            ui.label("按快捷键（或托盘菜单/双击托盘图标）框选一段文字，识别结果会自动复制。");
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                if ui.button("现在截图试试").clicked() {
                                    self.ctrl.start_selection(Trigger::Onboarding);
                                }
                                ui.label(egui::RichText::new("识别结果会显示在下个页面。").weak().small());
                            });
                        }
                    }
                });

                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    if step > 0 && ui.button("上一步").clicked() {
                        self.onboard_step -= 1;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if step < 2 {
                            if ui.add(
                                egui::Button::new(
                                    egui::RichText::new("下一步")
                                        .font(bold(14.0))
                                        .color(egui::Color32::WHITE),
                                )
                                .fill(ACCENT),
                            )
                            .clicked()
                            {
                                self.onboard_step += 1;
                            }
                        } else if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("完成")
                                        .font(bold(14.0))
                                        .color(egui::Color32::WHITE),
                                )
                                .fill(ACCENT),
                            )
                            .clicked()
                        {
                            self.ctrl.finish_onboarding();
                        }
                    });
                });
            });
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 12.0;

            let mut cfg = self.ctrl.config.lock().unwrap();
            let mut changed = false;
            // 卡片外观统一：faint 底、10px 圆角、16px 内边距、内部 10px 行距
            let card = |ui: &mut egui::Ui| {
                ui.set_min_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 10.0;
            };

            // ---- 全局快捷键 ----
            let mut hotkey = cfg.hotkey.clone();
            // 快捷键只在输入框失焦/回车或点「恢复默认」时落盘，不再每敲一个字符写一次磁盘。
            let mut hotkey_commit = false;
            egui::Frame::group(ui.style())
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    card(ui);
                    ui.label(egui::RichText::new("全局快捷键").font(bold(14.0)));
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(egui::TextEdit::singleline(&mut hotkey).desired_width(200.0))
                            .lost_focus()
                        {
                            hotkey_commit = true;
                        }
                        if ui.button("恢复默认").clicked() {
                            hotkey = Config::default().hotkey;
                            hotkey_commit = true;
                        }
                    });
                    ui.label(
                        egui::RichText::new(
                            "格式如 Ctrl+Alt+A；被占用时依次回退 Ctrl+Alt+F9 / F9。重启后生效。",
                        )
                        .weak()
                        .small(),
                    );
                });
            if hotkey != cfg.hotkey {
                // 内存里的值实时跟随输入（否则输入框每帧会被还原），落盘等到提交时。
                cfg.hotkey = hotkey;
                self.hotkey_dirty = true;
            }
            if hotkey_commit && self.hotkey_dirty {
                self.hotkey_dirty = false;
                changed = true;
            }

            // ---- 行为 ----
            egui::Frame::group(ui.style())
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    card(ui);
                    ui.label(egui::RichText::new("行为").font(bold(14.0)));
                    ui.add_space(2.0);
                    let mut auto_copy = cfg.auto_copy;
                    if ui.checkbox(&mut auto_copy, "识别完成后自动复制到剪贴板").changed() {
                        cfg.auto_copy = auto_copy;
                        changed = true;
                    }
                    let mut silent_small = cfg.silent_small;
                    if ui.checkbox(&mut silent_small, "小选区静默复制（不弹窗，托盘提示）").changed() {
                        cfg.silent_small = silent_small;
                        changed = true;
                    }
                    let mut warmup = cfg.warmup;
                    if ui.checkbox(&mut warmup, "启动时后台预热模型（首次截图更快）").changed() {
                        cfg.warmup = warmup;
                        changed = true;
                    }
                    ui.label(
                        egui::RichText::new(
                            "选区很小（≤20 万像素）或文字很少（≤40 字）时直接复制并给托盘提示，\
                             不打断操作；大选区仍弹结果窗。需开启自动复制。立即生效。",
                        )
                        .weak()
                        .small(),
                    );
                    let mut show_timing = cfg.show_timing;
                    if ui.checkbox(&mut show_timing, "结果页显示各阶段耗时").changed() {
                        cfg.show_timing = show_timing;
                        changed = true;
                    }
                    let mut cjk = cfg.insert_cjk_spaces;
                    if ui.checkbox(&mut cjk, "中西文边界补空格（推荐）").changed() {
                        cfg.insert_cjk_spaces = cjk;
                        changed = true;
                    }
                    let mut layered = cfg.capture_layered;
                    if ui.checkbox(&mut layered, "截取分层窗口（悬浮 UI / 下拉菜单）").changed() {
                        cfg.capture_layered = layered;
                        changed = true;
                    }
                    let mut usage_log = cfg.usage_log;
                    if ui.checkbox(&mut usage_log, "本地使用统计（用于性能优化）").changed() {
                        cfg.usage_log = usage_log;
                        changed = true;
                    }
                    ui.label(
                        egui::RichText::new(
                            "默认关闭：开启后截图会连悬浮窗一起截入，但可能把鼠标光标拍进图里干扰识别，\
                             个别显卡驱动下截屏会闪。立即生效。",
                        )
                        .weak()
                        .small(),
                    );
                    ui.label(
                        egui::RichText::new(
                            "只记录耗时、截图尺寸、文本长度等指标，不记录识别内容，\
                             写入 %APPDATA%\\FeatherOCR\\usage.jsonl（超 32 MB 自动轮转）。\
                             分析：powershell -File tools/usage-report.ps1",
                        )
                        .weak()
                        .small(),
                    );
                });

            // ---- 外观与系统 ----
            let mut clip_changed = false;
            let mut autostart_toggle: Option<bool> = None;
            egui::Frame::group(ui.style())
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    card(ui);
                    ui.label(egui::RichText::new("外观与系统").font(bold(14.0)));
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.label("主题");
                        let mut theme_changed = false;
                        for (value, label) in
                            [("auto", "跟随系统"), ("light", "浅色"), ("dark", "深色")]
                        {
                            theme_changed |= ui
                                .selectable_value(&mut cfg.theme, value.to_string(), label)
                                .changed();
                        }
                        if theme_changed {
                            ui.ctx().set_theme(theme_pref(&cfg.theme));
                            changed = true;
                        }
                    });
                    let mut autostart = self.autostart;
                    if ui.checkbox(&mut autostart, "开机自启动（登录后常驻托盘）").changed() {
                        autostart_toggle = Some(autostart);
                    }
                    let mut clip = cfg.clipboard_ocr;
                    if ui.checkbox(&mut clip, "自动识别剪贴板里的图片").changed() {
                        cfg.clipboard_ocr = clip;
                        clip_changed = true;
                        changed = true;
                    }
                    ui.label(
                        egui::RichText::new(
                            "开机自启写入当前用户的启动项（不需要管理员权限），可随时在这里或任务管理器关闭。\
                             剪贴板识别：别处「复制图片」后自动出字，约每 0.8 秒检查一次剪贴板变化，\
                             默认关闭；立即生效。",
                        )
                        .weak()
                        .small(),
                    );
                });

            // ---- 推理设备 ----
            let prev_provider = cfg.provider.clone();
            egui::Frame::group(ui.style())
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    card(ui);
                    ui.label(egui::RichText::new("推理设备").font(bold(14.0)));
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut cfg.provider, "cpu".into(), "CPU（默认）");
                        ui.selectable_value(&mut cfg.provider, "directml".into(), "DirectML（高速）");
                    });
                    ui.label(
                        egui::RichText::new(
                            "DirectML 需要额外放置 dll，内存约 2–4 倍，见 docs/benchmark.md。重启后生效。",
                        )
                        .weak()
                        .small(),
                    );
                });
            if cfg.provider != prev_provider {
                changed = true;
            }

            // ---- 空闲卸载 ----
            egui::Frame::group(ui.style())
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    card(ui);
                    ui.label(egui::RichText::new("空闲卸载模型").font(bold(14.0)));
                    ui.add_space(2.0);
                    let mut idle = cfg.idle_unload_secs as f32;
                    if ui.add(egui::Slider::new(&mut idle, 0.0..=600.0).integer().text("秒")).changed()
                    {
                        cfg.idle_unload_secs = idle as u64;
                        changed = true;
                    }
                    ui.label(
                        egui::RichText::new(
                            "卸载后常驻内存回落；再次识别会多花约 0.4 s 重载模型。0 = 从不卸载。",
                        )
                        .weak()
                        .small(),
                    );
                });

            drop(cfg);
            if changed {
                if let Err(err) = self.ctrl.save_config() {
                    *self.ctrl.status.lock().unwrap() = format!("保存配置失败：{err}");
                } else {
                    *self.ctrl.status.lock().unwrap() =
                        "已保存（快捷键/设备/空格后处理/空闲卸载 重启生效）".into();
                }
            }

            if clip_changed {
                clipboard_watch::sync(&self.ctrl);
            }
            if let Some(on) = autostart_toggle {
                match autostart::set_enabled(on) {
                    Ok(()) => self.autostart = on,
                    Err(err) => {
                        *self.ctrl.status.lock().unwrap() = format!("设置开机自启失败：{err:#}");
                    }
                }
            }

            // ---- 软件更新 ----
            // 注意：不在此处持有 config 锁——检查/应用更新内部会再读配置（避免死锁）。
            let (mut update_url, mut auto_check) = {
                let cfg = self.ctrl.config.lock().unwrap();
                (cfg.update_url.clone(), cfg.auto_check_update)
            };
            let update_state = self.ctrl.update_state();
            egui::Frame::group(ui.style())
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    card(ui);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("软件更新").font(bold(14.0)));
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let busy = matches!(
                                    update_state,
                                    UpdateState::Checking | UpdateState::Downloading
                                );
                                let can_check = !busy && !update_url.trim().is_empty();
                                if ui.add_enabled(can_check, egui::Button::new("检查更新")).clicked()
                                {
                                    self.ctrl.check_update();
                                }
                            },
                        );
                    });
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.label("当前版本");
                        ui.label(
                            egui::RichText::new(format!("v{}", featherocr_engine::VERSION))
                                .strong(),
                        );
                    });
                    ui.add_space(4.0);
                    match &update_state {
                        UpdateState::Idle => {
                            ui.label(
                                egui::RichText::new("配置更新源后手动检查，或开启启动时自动检查。")
                                    .weak()
                                    .small(),
                            );
                        }
                        UpdateState::Checking => {
                            ui.label("正在检查更新…");
                        }
                        UpdateState::UpToDate => {
                            ui.label("已是最新版本。");
                        }
                        UpdateState::Available(info) => {
                            ui.label(
                                egui::RichText::new(format!("发现新版本 v{}", info.version))
                                    .strong()
                                    .color(egui::Color32::from_rgb(46, 160, 67)),
                            );
                            if !info.notes.trim().is_empty() {
                                ui.label(egui::RichText::new(&info.notes).weak().small());
                            }
                            ui.add_space(4.0);
                            if ui.button("下载并更新（将自动重启）").clicked() {
                                self.ctrl.apply_update();
                            }
                        }
                        UpdateState::Downloading => {
                            ui.label("正在下载并校验更新包…");
                        }
                        UpdateState::ReadyToRestart { version } => {
                            ui.label(format!("更新 v{version} 已就绪，正在重启应用…"));
                        }
                        UpdateState::Error(e) => {
                            ui.label(
                                egui::RichText::new(format!("更新失败：{e}"))
                                    .color(egui::Color32::from_rgb(214, 69, 58)),
                            );
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("更新源（HTTP(S) 或本地路径）");
                        ui.add(
                            egui::TextEdit::singleline(&mut update_url)
                                .desired_width(320.0)
                                .hint_text("例如 http://内网服务器/featherocr 或 D:\\updates\\featherocr"),
                        );
                    });
                    ui.checkbox(&mut auto_check, "启动时自动检查更新").on_hover_text(
                        "仅当更新源已填写时生效；检查失败会静默记录到日志，不打扰使用。",
                    );
                });
            {
                let mut cfg = self.ctrl.config.lock().unwrap();
                // 更新源输入框：内存实时跟随，停止编辑（失焦/回车）后才落盘一次；
                // 复选框变化立即落盘。注意这里已持有 config 锁，必须用 cfg.save()，
                // 不能再调 save_config()（会对同一把 std Mutex 二次加锁而死锁）。
                let auto_changed = auto_check != cfg.auto_check_update;
                if update_url != cfg.update_url {
                    cfg.update_url = update_url;
                    self.update_url_dirty = true;
                }
                cfg.auto_check_update = auto_check;
                let editing = ui.ctx().egui_wants_keyboard_input();
                if auto_changed || (self.update_url_dirty && !editing) {
                    self.update_url_dirty = false;
                    let _ = cfg.save();
                }
            }
        });
    }
}

impl eframe::App for FeatherApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.ctrl.drain_hotkey();
        self.ctrl.drain_worker();
        self.ctrl.drain_ctrl();
        self.ctrl.poll_menus();
        // 窗口已打开时收到弹窗请求（识别完成 / 再次启动程序唤醒）：还原并置前，
        // 同时清掉请求（避免关窗后立刻又弹）
        if self.ctrl.take_window_request() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        // GUI 阶段托盘菜单点"退出"：随窗口一起结束
        if self.ctrl.take_quit() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if let Some(at) = self.auto_close_at
            && Instant::now() >= at
        {
            self.auto_close_at = None;
            eprintln!("FEATHEROCR_BENCH 自动关闭结果窗口");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // 窗口失焦时也能及时响应托盘菜单/快捷键
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // 整体内边距 16px：内容不贴边，留白充足
        let panel = egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin::same(16));
        egui::CentralPanel::default().frame(panel).show(ui, |ui| {
            // ---- 标题行：应用名 + 版本 | 收起 ----
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("FeatherOCR").font(bold(21.0)));
                ui.label(
                    egui::RichText::new(format!("v{}", featherocr_engine::VERSION)).weak().small(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("✕ 隐藏到托盘").clicked() {
                        // 关闭窗口 = 结束 GUI 会话；GL/字体随 eframe 销毁，回到低内存托盘阶段
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
            ui.add_space(12.0);
            // ---- 分段页签 | 状态胶囊 ----
            ui.horizontal(|ui| {
                egui::Frame::default()
                    .fill(ui.style().visuals.faint_bg_color)
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(3, 3))
                    .show(ui, |ui| {
                        let view = *self.ctrl.view.lock().unwrap();
                        if tab(ui, "识别结果", view == View::Result) {
                            *self.ctrl.view.lock().unwrap() = View::Result;
                        }
                        if tab(ui, "设置", view == View::Settings) {
                            *self.ctrl.view.lock().unwrap() = View::Settings;
                        }
                    });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let status = self.ctrl.status.lock().unwrap().clone();
                    egui::Frame::default()
                        .fill(ui.style().visuals.faint_bg_color)
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("●").size(9.0).color(status_color(&status)),
                                );
                                ui.label(egui::RichText::new(&status).weak().size(12.5));
                            });
                        });
                });
            });
            ui.add_space(12.0);
            let view = *self.ctrl.view.lock().unwrap();
            match view {
                View::Onboarding => self.ui_onboarding(ui),
                View::Result => self.ui_result(ui),
                View::Settings => self.ui_settings(ui),
            }
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.ctrl.save_config();
    }
}

/// 双开提示：弹原生消息框（避免用户以为程序没反应）。
#[cfg(windows)]
#[allow(unsafe_code)]
fn show_already_running() {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
    use windows::core::w;
    // SAFETY: 静态字符串消息框，标准 Win32 用法。
    unsafe {
        let _ = MessageBoxW(
            None,
            w!("FeatherOCR 已在运行。"),
            w!("FeatherOCR"),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

/// 强调色（羽毛蓝）：主按钮、选中页签、链接与文本选区。
const ACCENT: egui::Color32 = egui::Color32::from_rgb(84, 160, 255);

/// 粗体字族（微软雅黑 TTC face 1，见 fonts::install）。
///
/// `RichText::strong()` 只加深颜色、不换字重——常规面下标题和正文一样粗，层级全靠
/// 字号撑。标题/主按钮用这个才真粗；同一文件映射，物理页共享，不涨内存、不拖启动。
fn bold(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name("featherocr-cjk-bold".into()))
}

/// 配置里的主题名 → egui 主题偏好（未知值按「跟随系统」）。
fn theme_pref(name: &str) -> egui::ThemePreference {
    match name {
        "light" => egui::ThemePreference::Light,
        "dark" => egui::ThemePreference::Dark,
        _ => egui::ThemePreference::System,
    }
}

/// 按当前是否深色主题在两种颜色里选一个（硬编码语义色用）。
fn themed(ui: &egui::Ui, light: egui::Color32, dark: egui::Color32) -> egui::Color32 {
    if ui.visuals().dark_mode { dark } else { light }
}

/// 主题微调：浅色（白底、浅灰层级）与深色两套都在这里设好，再按配置选择生效的一套。
fn apply_visuals(ctx: &egui::Context, theme: &str) {
    let mut v = egui::Visuals::light();
    // 面板 / 分组 / 输入框三层底色，层次分明（极浅 → 浅 → 白）
    v.panel_fill = egui::Color32::from_rgb(244, 246, 248);
    v.faint_bg_color = egui::Color32::from_rgb(235, 238, 242);
    v.extreme_bg_color = egui::Color32::from_rgb(255, 255, 255);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = egui::Color32::from_rgba_premultiplied(84, 160, 255, 70);
    // 分组边框：细而低调
    v.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(214, 218, 224));
    // 次按钮/输入框的常态描边：静止时也有清晰边界
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(200, 205, 212));
    // 统一圆角（8px：与主按钮/页签一致）
    let round = egui::CornerRadius::same(8);
    v.widgets.noninteractive.corner_radius = round;
    v.widgets.inactive.corner_radius = round;
    v.widgets.hovered.corner_radius = round;
    v.widgets.active.corner_radius = round;
    v.widgets.open.corner_radius = round;
    v.window_corner_radius = egui::CornerRadius::same(12);
    v.menu_corner_radius = egui::CornerRadius::same(10);
    // 按钮底色（常态→悬停→按下）与文字对比
    v.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(255, 255, 255);
    v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(229, 238, 250);
    v.widgets.active.weak_bg_fill = egui::Color32::from_rgb(214, 228, 246);
    v.widgets.inactive.fg_stroke.color = egui::Color32::from_rgb(38, 42, 48);
    v.widgets.hovered.fg_stroke.color = egui::Color32::from_rgb(16, 20, 26);
    v.widgets.active.fg_stroke.color = egui::Color32::from_rgb(10, 14, 20);
    v.widgets.noninteractive.fg_stroke.color = egui::Color32::from_rgb(88, 94, 104);
    ctx.set_visuals_of(egui::Theme::Light, v);
    ctx.set_visuals_of(egui::Theme::Dark, dark_visuals());
    ctx.set_theme(theme_pref(theme));
    // 间距与控件尺寸（0.37 起样式按主题作用域，两套主题都要设）
    for t in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.style_mut_of(t, |s| {
            s.spacing.item_spacing = egui::vec2(10.0, 10.0);
            s.spacing.button_padding = egui::vec2(14.0, 7.0);
            s.spacing.interact_size = egui::vec2(8.0, 28.0);
        });
    }
}

/// 深色主题：与浅色同一套层级（面板 → 分组 → 输入框由浅到深）、圆角与强调色。
fn dark_visuals() -> egui::Visuals {
    let rgb = egui::Color32::from_rgb;
    let mut v = egui::Visuals::dark();
    v.panel_fill = rgb(24, 26, 30);
    v.faint_bg_color = rgb(34, 37, 43);
    v.extreme_bg_color = rgb(16, 18, 21);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(84, 160, 255, 90);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, rgb(52, 57, 66));
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, rgb(66, 72, 82));
    let round = egui::CornerRadius::same(8);
    v.widgets.noninteractive.corner_radius = round;
    v.widgets.inactive.corner_radius = round;
    v.widgets.hovered.corner_radius = round;
    v.widgets.active.corner_radius = round;
    v.widgets.open.corner_radius = round;
    v.window_corner_radius = egui::CornerRadius::same(12);
    v.menu_corner_radius = egui::CornerRadius::same(10);
    v.widgets.inactive.weak_bg_fill = rgb(40, 44, 51);
    v.widgets.hovered.weak_bg_fill = rgb(52, 64, 84);
    v.widgets.active.weak_bg_fill = rgb(46, 60, 86);
    v.widgets.inactive.fg_stroke.color = rgb(214, 218, 224);
    v.widgets.hovered.fg_stroke.color = rgb(240, 243, 247);
    v.widgets.active.fg_stroke.color = rgb(255, 255, 255);
    v.widgets.noninteractive.fg_stroke.color = rgb(160, 166, 176);
    v
}

/// 分段页签里的一枚胶囊：选中的用强调色填充，未选中的透明融入容器。
fn tab(ui: &mut egui::Ui, text: &str, active: bool) -> bool {
    let inactive =
        themed(ui, egui::Color32::from_rgb(84, 90, 100), egui::Color32::from_rgb(170, 176, 186));
    let color = if active { egui::Color32::WHITE } else { inactive };
    let mut text = egui::RichText::new(text).color(color).size(13.5);
    if active {
        text = text.font(bold(13.5));
    }
    let button = egui::Button::new(text)
        .min_size(egui::vec2(0.0, 28.0))
        .corner_radius(egui::CornerRadius::same(8));
    let button = if active { button.fill(ACCENT) } else { button };
    ui.add(button).clicked()
}

/// 状态圆点颜色：红=出错，黄=进行中，绿=完成/就绪，灰=其他（浅底加深保证可见）。
fn status_color(status: &str) -> egui::Color32 {
    if status.contains("失败") || status.contains("错误") {
        egui::Color32::from_rgb(214, 69, 58)
    } else if status.contains("选区中") || status.contains("识别中") {
        egui::Color32::from_rgb(218, 140, 30)
    } else if status.contains("完成") || status.contains("就绪") || status.contains("已复制")
    {
        egui::Color32::from_rgb(46, 160, 67)
    } else {
        egui::Color32::from_rgb(120, 126, 136)
    }
}

/// 程序图标：256×256 RGBA，程序化绘制，主题 = "截图取字"：
/// 羽毛蓝渐变圆角方块 + 白色框选角标 + 三条"识别文本"行。
/// 4× 超采样（1024×1024 上累加预乘色后平均）——边缘平滑无锯齿，
/// 半透明边缘按预乘平均，浅色任务栏上不会出现暗色光晕。
fn app_icon() -> egui::IconData {
    const SIZE: u32 = 256;
    const SS: u32 = 4;
    let mut out = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for oy in 0..SIZE {
        for ox in 0..SIZE {
            let (mut pr, mut pg, mut pb, mut pa) = (0u32, 0u32, 0u32, 0u32);
            for dy in 0..SS {
                for dx in 0..SS {
                    let x = (ox * SS + dx) as f32 + 0.5;
                    let y = (oy * SS + dy) as f32 + 0.5;
                    let (r, g, b, a) = icon_sample(x, y);
                    pr += r as u32 * a as u32;
                    pg += g as u32 * a as u32;
                    pb += b as u32 * a as u32;
                    pa += a as u32;
                }
            }
            match (
                pr.checked_div(pa),
                pg.checked_div(pa),
                pb.checked_div(pa),
                pa.checked_div(SS * SS),
            ) {
                (Some(r), Some(g), Some(b), Some(a)) => {
                    out.extend_from_slice(&[r as u8, g as u8, b as u8, a as u8])
                }
                _ => out.extend_from_slice(&[0, 0, 0, 0]),
            }
        }
    }
    egui::IconData { rgba: out, width: SIZE, height: SIZE }
}

/// 图标单采样（超采样坐标 0..1024），返回**非预乘** RGBA。
fn icon_sample(x: f32, y: f32) -> (u8, u8, u8, u8) {
    // 换算到输出像素坐标（0..256，步进 0.25）
    let (px, py) = (x / 4.0, y / 4.0);
    // 圆角方块 SDF：中心 128，半边 120，圆角 56
    let (cx, cy, hw, hh, r) = (128.0, 128.0, 120.0, 120.0, 56.0);
    let qx = (px - cx).abs() - hw + r;
    let qy = (py - cy).abs() - hh + r;
    let dist =
        (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt() + qx.max(qy).min(0.0) - r;
    if dist > 0.0 {
        return (0, 0, 0, 0);
    }
    if icon_glyph(px, py) {
        return (255, 255, 255, 255);
    }
    // 顶部亮（近天蓝）→ 底部沉（深羽毛蓝）的垂直渐变
    let t = (py / 256.0).clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| a + (b - a) * t;
    (lerp(98.0, 24.0) as u8, lerp(180.0, 104.0) as u8, lerp(255.0, 226.0) as u8, 255)
}

/// 白色图形：四个框选角标（模拟截图选框）+ 三条递减的"文本行"。
fn icon_glyph(px: f32, py: f32) -> bool {
    let bracket = |px: f32, py: f32, mirror_x: bool, mirror_y: bool| -> bool {
        // 镜像到对应角，再在"左上角"局部坐标系里画 ⌐ 形
        let x = if mirror_x { 255.0 - px } else { px };
        let y = if mirror_y { 255.0 - py } else { py };
        let (o, arm, t) = (64.0, 44.0, 13.0);
        (x >= o && x <= o + arm && y >= o && y <= o + t)
            || (x >= o && x <= o + t && y >= o && y <= o + arm)
    };
    if bracket(px, py, false, false)
        || bracket(px, py, true, false)
        || bracket(px, py, false, true)
        || bracket(px, py, true, true)
    {
        return true;
    }
    let rows = [(106.0, 100.0), (130.0, 88.0), (154.0, 62.0)];
    rows.iter().any(|&(ry, rw)| py >= ry && py <= ry + 12.0 && px >= 86.0 && px <= 86.0 + rw)
}

/// 识别失败时给出可操作的处理指引；无法归类时返回 `None`。
fn error_hint(err: &anyhow::Error) -> Option<String> {
    let msg = format!("{err:#}");
    if msg.contains("模型文件不存在") {
        Some(
            "模型文件缺失。请在仓库根目录运行：\n\
             powershell -File tools/fetch-models.ps1\n\
             下载 PP-OCRv5 mobile 模型（约 22 MB，含 SHA256 校验）后重试。"
                .into(),
        )
    } else if msg.contains("找不到 models/pp-ocrv5-mobile") {
        Some(
            "找不到模型目录。请确认程序从仓库根目录启动，或参考 docs/dev-setup.md \
             运行 tools/fetch-models.ps1 下载模型。"
                .into(),
        )
    } else if msg.contains("onnxruntime") {
        Some(
            "ONNX Runtime 加载失败。请把对应版本的 onnxruntime.dll 放到：\n\
             vendor/onnxruntime/cpu/      （CPU 模式）\n\
             vendor/onnxruntime/directml/ （DirectML 模式，还需 DirectML.dll）\n\
             详见 docs/dev-setup.md 第 3 节。"
                .into(),
        )
    } else {
        None
    }
}

/// `--bench`：轻量基准（不创建 GUI），输出冷启动到托盘、识别耗时与内存的 JSON。
fn bench() -> Result<()> {
    let config = Config::load().unwrap_or_default();
    let t0 = Instant::now();
    // 与真实启动一致：托盘创建（此时无 eframe/GL/字体）。
    // 仅测量开销，不需要菜单项。
    let data = app_icon();
    let icon = tray_icon::Icon::from_rgba(data.rgba, data.width, data.height)
        .context("创建托盘图标失败")?;
    let _tray = tray_icon::TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip("FeatherOCR · 截图取字")
        .build()
        .context("创建系统托盘失败")?;
    let tray_ready_ms = t0.elapsed().as_secs_f32() * 1000.0;

    let mut engine = worker::engine_for_bench(&config)?;
    let idle_mem = memory_mb();

    // 真实抓一屏区域（不落盘）并识别：模拟"截图 → 出字"。
    // 第一遍含模型加载，第二遍为模型已常驻的稳态。
    let mut runs = Vec::new();
    for _ in 0..2 {
        let t1 = Instant::now();
        let frame = featherocr_capture::grab_region((0, 0, 760, 220))?;
        let capture_ms = t1.elapsed().as_secs_f32() * 1000.0;
        let t2 = Instant::now();
        let result = engine.recognize_bgra(
            frame.width,
            frame.height,
            frame.stride,
            &frame.bgra,
            &featherocr_engine::RecognizeOptions::default(),
        );
        let recognize_ms = t2.elapsed().as_secs_f32() * 1000.0;
        runs.push((
            capture_ms,
            recognize_ms,
            t1.elapsed().as_secs_f32() * 1000.0,
            result.map(|r| r.text.len()).unwrap_or(0),
        ));
    }
    let loaded_mem = memory_mb();
    engine.unload();
    let unloaded_mem = memory_mb();

    println!(
        "{{\"tray_ready_ms\":{tray_ready_ms:.1},\"idle_mem_mb\":{idle_mem:.1},\"loaded_mem_mb\":{loaded_mem:.1},\"unloaded_mem_mb\":{unloaded_mem:.1},\"cold_capture_ms\":{:.1},\"cold_recognize_ms\":{:.1},\"cold_end_to_end_ms\":{:.1},\"warm_capture_ms\":{:.1},\"warm_recognize_ms\":{:.1},\"warm_end_to_end_ms\":{:.1},\"cold_text_len\":{},\"warm_text_len\":{}}}",
        runs[0].0, runs[0].1, runs[0].2, runs[1].0, runs[1].1, runs[1].2, runs[0].3, runs[1].3
    );
    Ok(())
}

/// GUI 会话结束（窗口已关、eframe 已销毁）后修剪工作集：
/// 系统默认不会立刻回收 GL/驱动映射的页，托盘工具通行做法是显式 trim，
/// 让常驻工作集立刻回落（下次开窗有少量缺页代价，毫秒级）。
#[cfg(windows)]
#[allow(unsafe_code)]
fn trim_working_set() {
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: 对当前进程伪句柄调用只读清理函数，无句柄泄漏。
    let _ = unsafe { EmptyWorkingSet(GetCurrentProcess()) };
}

#[cfg(not(windows))]
fn trim_working_set() {}

#[cfg(windows)]
#[allow(unsafe_code)]
fn memory_mb() -> f32 {
    memory_pair().0
}

/// (工作集 MB, 私有提交 MB)：GUI 常驻内存按任务管理器口径实测用。
#[cfg(windows)]
#[allow(unsafe_code)]
fn memory_pair() -> (f32, f32) {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    // SAFETY: GetCurrentProcess 返回伪句柄，不需要关闭；counters 是本函数内的可写变量。
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
        .is_ok()
    };
    if ok {
        (
            counters.WorkingSetSize as f32 / 1024.0 / 1024.0,
            counters.PrivateUsage as f32 / 1024.0 / 1024.0,
        )
    } else {
        (0.0, 0.0)
    }
}

#[cfg(not(windows))]
fn memory_mb() -> f32 {
    0.0
}

#[cfg(not(windows))]
fn memory_pair() -> (f32, f32) {
    (0.0, 0.0)
}
