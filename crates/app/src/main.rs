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

mod config;
mod fonts;
mod hotkey;
mod single_instance;
mod state;
mod tray_loop;
mod worker;

use std::sync::Arc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use eframe::egui;
use state::{Controller, MENU_CAPTURE, MENU_QUIT, MENU_SETTINGS, Shared, View};
use tray_icon::TrayIcon;
use tray_icon::menu::{Menu, MenuId, MenuItem};
use tray_loop::TrayOutcome;

use crate::config::Config;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn main() {
    let _ = *START;
    if let Err(err) = run() {
        eprintln!("FeatherOCR 启动失败：{err:#}");
    }
}

fn run() -> Result<()> {
    featherocr_capture::ensure_dpi_aware().context("设置 DPI 感知失败")?;

    if std::env::args().any(|arg| arg == "--bench") {
        return bench();
    }

    let config = Config::load().unwrap_or_else(|err| {
        eprintln!("读取配置失败，使用默认值：{err}");
        Config::default()
    });
    let _instance = single_instance::acquire().context("FeatherOCR 已在运行")?;
    let ctrl: Shared = Arc::new(Controller::new(config)?);
    let _tray = tray_icon()?;
    // 托盘提示显示实际生效的快捷键（可能与配置不同：被占用时回退）
    {
        let tooltip = ctrl
            .hotkey_text
            .lock()
            .unwrap()
            .clone()
            .map(|t| format!("FeatherOCR · {t} 截图"))
            .unwrap_or_else(|| "FeatherOCR · 托盘菜单截图".into());
        let _ = _tray.set_tooltip(Some(tooltip));
    }
    let startup_ms = START.elapsed().as_secs_f32() * 1000.0;
    eprintln!("FeatherOCR 托盘就绪：{startup_ms:.1} ms");

    // 调试：FEATHEROCR_SHOW_ON_START=1 启动即弹窗（正常启动隐藏在托盘）
    let mut show_now = std::env::var_os("FEATHEROCR_SHOW_ON_START").is_some();
    let bench_once = std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some();
    let mut bench_sessions = 0;
    loop {
        if !show_now {
            match tray_loop::run(&ctrl) {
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
    Ok(())
}

/// GUI 阶段：创建 eframe 窗口，展示结果/设置；用户关窗后返回（eframe 整体销毁）。
fn run_gui_session(ctrl: &Shared) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FeatherOCR")
            .with_inner_size([560.0, 460.0])
            .with_resizable(true)
            .with_active(true),
        ..Default::default()
    };
    let ctrl = ctrl.clone();
    eframe::run_native(
        "FeatherOCR",
        options,
        Box::new(move |cc| {
            fonts::install(&cc.egui_ctx);
            // 调试自检：窗口打开 1.5 s 后自动关闭（配合 FEATHEROCR_BENCH_ONCE）
            let auto_close_at = std::env::var_os("FEATHEROCR_BENCH_ONCE")
                .is_some()
                .then(|| Instant::now() + Duration::from_millis(1500));
            Ok(Box::new(FeatherApp { ctrl, auto_close_at }) as Box<dyn eframe::App>)
        }),
    )
    .map_err(|err| anyhow::anyhow!("界面运行失败：{err}"))
}

/// 结果窗口（每个 GUI 会话重建；状态都在 Controller 里）。
struct FeatherApp {
    ctrl: Shared,
    auto_close_at: Option<Instant>,
}

impl FeatherApp {
    fn ui_result(&self, ui: &mut egui::Ui) {
        if let Some(hint) = self.ctrl.error_hint.lock().unwrap().clone() {
            egui::Frame::group(ui.style())
                .fill(egui::Color32::from_rgb(60, 30, 20))
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(200, 90, 40)))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(egui::RichText::new("⚠ 无法识别").strong());
                    ui.label(egui::RichText::new(hint).color(egui::Color32::LIGHT_YELLOW));
                });
            ui.separator();
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            let mut text = self.ctrl.result.lock().unwrap().clone();
            ui.add(
                egui::TextEdit::multiline(&mut text)
                    .desired_rows(12)
                    .desired_width(f32::INFINITY)
                    .hint_text("识别结果会显示在这里，可选中复制"),
            );
            *self.ctrl.result.lock().unwrap() = text;
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("复制全部").clicked() {
                let text = self.ctrl.result.lock().unwrap().clone();
                if !text.is_empty() {
                    match arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
                        Ok(()) => *self.ctrl.status.lock().unwrap() = "已复制".into(),
                        Err(err) => *self.ctrl.status.lock().unwrap() = format!("复制失败：{err}"),
                    }
                }
            }
            if ui.button("重新截图").clicked() {
                *self.ctrl.view.lock().unwrap() = View::Result;
                self.ctrl.start_selection();
            }
        });
        let timing = self.ctrl.timing_text.lock().unwrap().clone();
        if self.ctrl.config.lock().unwrap().show_timing {
            ui.label(&timing);
        } else {
            ui.label(egui::RichText::new(&timing).weak().small());
        }
    }

    fn ui_settings(&self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;

            let mut cfg = self.ctrl.config.lock().unwrap();
            let mut changed = false;

            // ---- 快捷键 ----
            ui.label(egui::RichText::new("全局快捷键").strong());
            let mut hotkey = cfg.hotkey.clone();
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut hotkey).desired_width(160.0));
                if ui.button("恢复默认").clicked() {
                    hotkey = Config::default().hotkey;
                }
            });
            if hotkey != cfg.hotkey {
                cfg.hotkey = hotkey;
                changed = true;
            }
            ui.label(
                egui::RichText::new(
                    "格式如 Ctrl+Alt+A；被占用时依次回退 Ctrl+Alt+F9 / F9。重启后生效。",
                )
                .weak()
                .small(),
            );

            ui.separator();

            // ---- 行为开关 ----
            let mut auto_copy = cfg.auto_copy;
            if ui.checkbox(&mut auto_copy, "识别完成后自动复制到剪贴板").changed() {
                cfg.auto_copy = auto_copy;
                changed = true;
            }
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

            ui.separator();

            // ---- 推理设备 ----
            ui.label(egui::RichText::new("推理设备").strong());
            let prev_provider = cfg.provider.clone();
            ui.horizontal(|ui| {
                ui.selectable_value(&mut cfg.provider, "cpu".into(), "CPU（默认）");
                ui.selectable_value(&mut cfg.provider, "directml".into(), "DirectML（高速）");
            });
            if cfg.provider != prev_provider {
                changed = true;
            }
            ui.label(
                egui::RichText::new(
                    "DirectML 需要额外放置 dll，内存约 2–4 倍，见 docs/benchmark.md。重启后生效。",
                )
                .weak()
                .small(),
            );

            ui.separator();

            // ---- 空闲卸载 ----
            ui.label(egui::RichText::new("空闲卸载模型（秒，0 = 从不）").strong());
            let mut idle = cfg.idle_unload_secs as f32;
            if ui.add(egui::Slider::new(&mut idle, 0.0..=600.0).integer()).changed() {
                cfg.idle_unload_secs = idle as u64;
                changed = true;
            }
            ui.label(
                egui::RichText::new("卸载后常驻内存回落；再次识别会多花约 0.4 s 重载模型。")
                    .weak()
                    .small(),
            );
            drop(cfg);
            if changed {
                if let Err(err) = self.ctrl.save_config() {
                    *self.ctrl.status.lock().unwrap() = format!("保存配置失败：{err}");
                } else {
                    *self.ctrl.status.lock().unwrap() =
                        "已保存（快捷键/设备/空格后处理重启生效）".into();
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
        // 窗口已打开：清除陈旧的弹窗请求（避免关窗后立刻又弹）
        let _ = self.ctrl.take_window_request();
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
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("FeatherOCR");
                let view = *self.ctrl.view.lock().unwrap();
                if ui.selectable_label(view == View::Result, "识别结果").clicked() {
                    *self.ctrl.view.lock().unwrap() = View::Result;
                }
                if ui.selectable_label(view == View::Settings, "设置").clicked() {
                    *self.ctrl.view.lock().unwrap() = View::Settings;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("✕ 隐藏到托盘").clicked() {
                        // 关闭窗口 = 结束 GUI 会话；GL/字体随 eframe 销毁，回到低内存托盘阶段
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
            ui.separator();
            let status = self.ctrl.status.lock().unwrap().clone();
            ui.label(&status);
            ui.separator();
            let view = *self.ctrl.view.lock().unwrap();
            match view {
                View::Result => self.ui_result(ui),
                View::Settings => self.ui_settings(ui),
            }
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.ctrl.save_config();
    }
}

/// 生成托盘图标与菜单（截图 / 设置… / 退出）。
fn tray_icon() -> Result<TrayIcon> {
    // 32×32 深蓝圆角方块 + 白色描边，不依赖外部图标文件。
    let mut rgba = vec![0u8; 32 * 32 * 4];
    for y in 0..32usize {
        for x in 0..32usize {
            let edge = x == 0 || y == 0 || x == 31 || y == 31;
            let corner =
                (x < 4 && y < 4) || (x > 27 && y < 4) || (x < 4 && y > 27) || (x > 27 && y > 27);
            let p = (y * 32 + x) * 4;
            let c = if edge {
                [255, 255, 255, 255]
            } else if corner {
                [0, 0, 0, 0]
            } else {
                [30, 110, 200, 255]
            };
            rgba[p..p + 4].copy_from_slice(&c);
        }
    }
    let icon = tray_icon::Icon::from_rgba(rgba, 32, 32).context("创建托盘图标失败")?;

    let menu = Menu::new();
    let capture = MenuItem::with_id(MenuId::from(MENU_CAPTURE), "截图", true, None);
    let settings = MenuItem::with_id(MenuId::from(MENU_SETTINGS), "设置…", true, None);
    let quit = MenuItem::with_id(MenuId::from(MENU_QUIT), "退出", true, None);
    menu.append(&capture).context("创建托盘菜单失败")?;
    menu.append(&settings).context("创建托盘菜单失败")?;
    menu.append(&quit).context("创建托盘菜单失败")?;

    tray_icon::TrayIconBuilder::new()
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .with_tooltip("FeatherOCR · 截图取字")
        .build()
        .context("创建系统托盘失败")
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
    // 与真实启动一致：托盘创建（此时无 eframe/GL/字体）
    let _tray = tray_icon()?;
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
