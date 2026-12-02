//! FeatherOCR 桌面程序。
//!
//! 托盘常驻 + 全局快捷键 → 全屏选区 → 后台识别 → 可选中复制的结果弹窗。
//! 模型按需加载、空闲自动卸载；界面默认隐藏，不占用任务栏。

#![deny(unsafe_code)]

mod config;
mod hotkey;
mod single_instance;
mod worker;

use std::sync::LazyLock;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use arboard::Clipboard;
use config::Config;
use eframe::egui;
use featherocr_capture::Frame;
use featherocr_engine::{OcrResult, RecognizeOptions};
use tray_icon::TrayIcon;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use worker::{WorkItem, WorkerEvent};

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
static MENU_CAPTURE: LazyLock<MenuId> = LazyLock::new(|| MenuId::from("capture"));
static MENU_SETTINGS: LazyLock<MenuId> = LazyLock::new(|| MenuId::from("settings"));
static MENU_QUIT: LazyLock<MenuId> = LazyLock::new(|| MenuId::from("quit"));

fn main() {
    let _ = *START;
    if let Err(err) = run() {
        eprintln!("FeatherOCR 启动失败：{err:#}");
    }
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // 微软雅黑（TTC 的 face 0）；找不到时用黑体 TTF。
    let candidates = [r"C:\Windows\Fonts\msyh.ttc", r"C:\Windows\Fonts\simhei.ttf"];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "featherocr-cjk".into(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                if let Some(list) = fonts.families.get_mut(&family) {
                    list.insert(0, "featherocr-cjk".into());
                }
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
}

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
    let capture = MenuItem::with_id(MENU_CAPTURE.clone(), "截图", true, None);
    let settings = MenuItem::with_id(MENU_SETTINGS.clone(), "设置…", true, None);
    let quit = MenuItem::with_id(MENU_QUIT.clone(), "退出", true, None);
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

enum Event {
    Hotkey,
    Selection { frame: Option<Frame>, error: Option<String>, capture_ms: f32 },
    Recognized { result: anyhow::Result<OcrResult>, end_to_end_ms: f32 },
    Unloaded,
}

enum View {
    Result,
    Settings,
}

struct App {
    config: Config,
    _tray: TrayIcon,
    _instance: single_instance::Guard,
    tx_work: Sender<WorkItem>,
    tx_event: Sender<Event>,
    rx: Receiver<Event>,
    status: String,
    result: String,
    timing_text: String,
    /// 模型 / dll 缺失等可操作错误的处理指引（显示在结果页顶部）。
    error_hint: Option<String>,
    view: View,
    selecting: bool,
    hotkey_at: Option<Instant>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> anyhow::Result<Self> {
        let config = Config::load().unwrap_or_else(|err| {
            eprintln!("读取配置失败，使用默认值：{err}");
            Config::default()
        });

        install_fonts(&cc.egui_ctx);
        let tray = tray_icon()?;

        let (tx_event, rx) = std::sync::mpsc::channel();
        let (tx_worker, rx_worker) = std::sync::mpsc::channel();
        let tx_work = worker::spawn(&config, tx_worker)?;

        // 快捷键在独立线程注册并跑消息循环（Windows 的 WM_HOTKEY 只投递给注册线程）。
        let (tx_hotkey, rx_hotkey) = std::sync::mpsc::channel();
        let registered = hotkey::spawn(&config.hotkey, cc.egui_ctx.clone(), tx_hotkey)?;
        {
            let forward = tx_event.clone();
            let ctx = cc.egui_ctx.clone();
            std::thread::Builder::new().name("featherocr-hotkey-forward".into()).spawn(
                move || {
                    while rx_hotkey.recv().is_ok() {
                        let _ = forward.send(Event::Hotkey);
                        ctx.request_repaint();
                    }
                },
            )?;
        }

        {
            let forward = tx_event.clone();
            let ctx = cc.egui_ctx.clone();
            std::thread::Builder::new().name("featherocr-events".into()).spawn(move || {
                while let Ok(event) = rx_worker.recv() {
                    let event = match event {
                        WorkerEvent::Recognized { result, end_to_end_ms } => {
                            Event::Recognized { result, end_to_end_ms }
                        }
                        WorkerEvent::Unloaded => Event::Unloaded,
                    };
                    let _ = forward.send(event);
                    ctx.request_repaint();
                }
            })?;
        }

        // 托盘菜单/点击在 eframe 隐藏时通过轮询处理（logic 仍会Tick）。
        let startup_ms = START.elapsed().as_secs_f32() * 1000.0;
        eprintln!("FeatherOCR 托盘就绪：{startup_ms:.1} ms");
        // 注册失败（候选快捷键均被占用）时如实提示，不显示不存在的快捷键
        let status = match &registered {
            Some(text) => format!("就绪 · 按 {text} 截图"),
            None => "就绪 · 快捷键注册失败（候选均被占用），请用托盘菜单截图".into(),
        };
        let tooltip = registered
            .as_deref()
            .map(|t| format!("FeatherOCR · {t} 截图"))
            .unwrap_or_else(|| "FeatherOCR · 托盘菜单截图".into());
        // 托盘提示显示实际生效的快捷键（可能与配置不同：被占用时回退）
        let _ = tray.set_tooltip(Some(tooltip));

        // 调试自检（tools/measure-*.ps1 与文档实测用）：FEATHEROCR_BENCH_ONCE=1 时，
        // 启动 0.5 s 后自动抓屏识别一次，打印 GUI 进程空闲/加载后的真实内存并退出。
        if std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some() {
            let (ws, pv) = memory_pair();
            eprintln!("FEATHEROCR_BENCH gui_idle_ws_mb={ws:.1} gui_idle_private_mb={pv:.1}");
            let tx_work = tx_work.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                match featherocr_capture::grab_region((0, 0, 760, 220)) {
                    Ok(frame) => {
                        let _ = tx_work.send(WorkItem { frame, hotkey_at: Instant::now() });
                    }
                    Err(err) => {
                        eprintln!("FEATHEROCR_BENCH grab 失败：{err}");
                        std::process::exit(2);
                    }
                }
            });
        }

        Ok(Self {
            config,
            _tray: tray,
            _instance: single_instance::acquire().context("FeatherOCR 已在运行")?,
            tx_work,
            tx_event,
            rx,
            status,
            result: String::new(),
            timing_text: String::new(),
            error_hint: None,
            view: View::Result,
            selecting: false,
            hotkey_at: None,
        })
    }

    fn start_selection(&mut self, ctx: &egui::Context) {
        if self.selecting {
            return;
        }
        self.selecting = true;
        self.hotkey_at = Some(Instant::now());
        self.error_hint = None; // 新一轮截图清除上一轮的错误提示
        eprintln!("开始选区");
        self.status = "选区中：拖拽选择，ESC 取消".into();
        let tx = self.tx_event.clone();
        let ctx = ctx.clone();
        let spawned =
            std::thread::Builder::new().name("featherocr-selection".into()).spawn(move || {
                let t0 = Instant::now();
                let (frame, error) = match featherocr_capture::capture_selection() {
                    Ok(Some(frame)) => (Some(frame), None),
                    Ok(None) => (None, None),
                    Err(err) => (None, Some(err.to_string())),
                };
                let capture_ms = t0.elapsed().as_secs_f32() * 1000.0;
                let _ = tx.send(Event::Selection { frame, error, capture_ms });
                ctx.request_repaint();
            });
        if let Err(err) = spawned {
            // 复位状态，否则 selecting 卡死、之后永远无法再截图
            self.selecting = false;
            self.status = format!("启动选区失败：{err}");
        }
    }

    fn handle(&mut self, event: Event, ctx: &egui::Context) {
        match event {
            Event::Hotkey => self.start_selection(ctx),
            Event::Selection { frame, error, capture_ms } => {
                eprintln!("选区结束：{capture_ms:.0} ms，frame={}", frame.is_some());
                self.selecting = false;
                match frame {
                    Some(frame) => {
                        self.status = "识别中…".into();
                        self.timing_text = format!("选区 {capture_ms:.0} ms");
                        let at = self.hotkey_at.take().unwrap_or_else(Instant::now);
                        let _ = self.tx_work.send(WorkItem { frame, hotkey_at: at });
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    }
                    None => {
                        self.status = error
                            .map(|e| format!("截图失败：{e}"))
                            .unwrap_or_else(|| "已取消".into());
                    }
                }
            }
            Event::Recognized { result, end_to_end_ms } => {
                eprintln!("识别结束：{end_to_end_ms:.0} ms，ok={}", result.is_ok());
                if std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some() {
                    let (ws, pv) = memory_pair();
                    eprintln!(
                        "FEATHEROCR_BENCH gui_loaded_ws_mb={ws:.1} gui_loaded_private_mb={pv:.1}"
                    );
                }
                self.status = "识别完成".into();
                match result {
                    Ok(result) => {
                        let timing = result.timing;
                        self.timing_text = format!(
                            "截图→出字 {end_to_end_ms:.0} ms（加载 {:.0} · 检测 {:.0} · 识别 {:.0}）",
                            timing.load_ms, timing.det_ms, timing.rec_ms
                        );
                        let text = result.text.clone();
                        if self.config.auto_copy && !text.trim().is_empty() {
                            match Clipboard::new().and_then(|mut c| c.set_text(text.clone())) {
                                Ok(()) => self.status = "识别完成，已复制".into(),
                                Err(err) => self.status = format!("识别完成，复制失败：{err}"),
                            }
                        }
                        self.result = text;
                    }
                    Err(err) => {
                        self.status = format!("识别失败：{err}");
                        self.result.clear();
                        self.error_hint = error_hint(&err);
                    }
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.request_repaint();
            }
            Event::Unloaded => {
                if std::env::var_os("FEATHEROCR_BENCH_ONCE").is_some() {
                    let (ws, pv) = memory_pair();
                    eprintln!(
                        "FEATHEROCR_BENCH gui_unloaded_ws_mb={ws:.1} gui_unloaded_private_mb={pv:.1}"
                    );
                    let _ = self.config.save();
                    std::process::exit(0);
                }
                self.status = "已卸载模型（空闲）".into();
            }
        }
    }

    fn copy(&mut self) {
        if self.result.is_empty() {
            return;
        }
        match Clipboard::new().and_then(|mut c| c.set_text(self.result.clone())) {
            Ok(()) => self.status = "已复制".into(),
            Err(err) => self.status = format!("复制失败：{err}"),
        }
    }

    fn save_config(&mut self) {
        if let Err(err) = self.config.save() {
            self.status = format!("保存配置失败：{err}");
        }
    }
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

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.rx.try_recv() {
            self.handle(event, ctx);
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == *MENU_CAPTURE {
                self.start_selection(ctx);
            } else if event.id == *MENU_SETTINGS {
                self.view = View::Settings;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            } else if event.id == *MENU_QUIT {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv()
            && matches!(event, tray_icon::TrayIconEvent::DoubleClick { .. })
        {
            self.start_selection(ctx);
        }
        // 隐藏时保持低频 Tick，以便托盘菜单事件能被处理。
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if ui.ctx().input(|i| i.viewport().close_requested()) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("FeatherOCR");
                let result_selected = matches!(self.view, View::Result);
                if ui.selectable_label(result_selected, "识别结果").clicked() {
                    self.view = View::Result;
                }
                if ui.selectable_label(!result_selected, "设置").clicked() {
                    self.view = View::Settings;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("✕ 隐藏").clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }
                });
            });
            ui.separator();
            ui.label(&self.status);
            ui.separator();
            match self.view {
                View::Result => self.ui_result(ui),
                View::Settings => self.ui_settings(ui),
            }
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.config.save();
    }
}

impl App {
    fn ui_result(&mut self, ui: &mut egui::Ui) {
        if let Some(hint) = &self.error_hint {
            egui::Frame::group(ui.style())
                .fill(egui::Color32::from_rgb(60, 30, 20))
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(200, 90, 40)))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(egui::RichText::new("⚠ 无法识别").strong());
                    ui.label(egui::RichText::new(hint.clone()).color(egui::Color32::LIGHT_YELLOW));
                });
            ui.separator();
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            let mut text = self.result.clone();
            ui.add(
                egui::TextEdit::multiline(&mut text)
                    .desired_rows(12)
                    .desired_width(f32::INFINITY)
                    .hint_text("识别结果会显示在这里，可选中复制"),
            );
            self.result = text;
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("复制全部").clicked() {
                self.copy();
            }
            if ui.button("重新截图").clicked() {
                self.error_hint = None;
                self.view = View::Result;
                self.start_selection(ui.ctx());
            }
        });
        if self.config.show_timing {
            ui.label(&self.timing_text);
        } else {
            ui.label(egui::RichText::new(&self.timing_text).weak().small());
        }
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;

            // ---- 快捷键 ----
            ui.label(egui::RichText::new("全局快捷键").strong());
            let mut hotkey = self.config.hotkey.clone();
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut hotkey).desired_width(160.0));
                if ui.button("恢复默认").clicked() {
                    hotkey = Config::default().hotkey;
                }
            });
            if hotkey != self.config.hotkey {
                self.config.hotkey = hotkey;
                self.save_config();
                self.status = "快捷键已保存，重启应用后生效".into();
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
            let mut auto_copy = self.config.auto_copy;
            if ui.checkbox(&mut auto_copy, "识别完成后自动复制到剪贴板").changed() {
                self.config.auto_copy = auto_copy;
                self.save_config();
                self.status = "已保存".into();
            }

            let mut show_timing = self.config.show_timing;
            if ui.checkbox(&mut show_timing, "结果页显示各阶段耗时").changed() {
                self.config.show_timing = show_timing;
                self.save_config();
                self.status = "已保存".into();
            }

            let mut cjk = self.config.insert_cjk_spaces;
            if ui.checkbox(&mut cjk, "中西文边界补空格（推荐）").changed() {
                self.config.insert_cjk_spaces = cjk;
                self.save_config();
                self.status = "已保存，重启应用后生效".into();
            }

            ui.separator();

            // ---- 推理设备 ----
            ui.label(egui::RichText::new("推理设备").strong());
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.config.provider, "cpu".into(), "CPU（默认）");
                ui.selectable_value(
                    &mut self.config.provider,
                    "directml".into(),
                    "DirectML（高速）",
                );
            });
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
            let mut idle = self.config.idle_unload_secs as f32;
            if ui.add(egui::Slider::new(&mut idle, 0.0..=600.0).integer()).changed() {
                self.config.idle_unload_secs = idle as u64;
                self.save_config();
                self.status = "已保存，重启应用后生效".into();
            }
            ui.label(
                egui::RichText::new("卸载后常驻内存约 39 MB；再次识别会多花约 0.4 s 重载模型。")
                    .weak()
                    .small(),
            );
        });
    }
}

fn run() -> Result<()> {
    featherocr_capture::ensure_dpi_aware().context("设置 DPI 感知失败")?;

    if std::env::args().any(|arg| arg == "--bench") {
        return bench();
    }

    let config = Config::load().unwrap_or_default();
    // 调试：设置 FEATHEROCR_SHOW_ON_START=1 启动即显示主窗口（正常启动隐藏到托盘）
    let show_on_start = std::env::var_os("FEATHEROCR_SHOW_ON_START").is_some();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FeatherOCR")
            .with_visible(show_on_start)
            .with_inner_size([560.0, 460.0])
            .with_resizable(true)
            .with_always_on_top(),
        ..Default::default()
    };
    let _ = config;

    eframe::run_native(
        "FeatherOCR",
        options,
        Box::new(|cc| {
            App::new(cc)
                .map(|app| Box::new(app) as Box<dyn eframe::App>)
                .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { err.into() })
        }),
    )
    .map_err(|err| anyhow::anyhow!("界面运行失败：{err}"))
}

/// `--bench`：实测冷启动到托盘就绪、常驻内存、截图到出字，输出 JSON。
fn bench() -> Result<()> {
    let config = Config::load().unwrap_or_default();
    let t0 = Instant::now();
    // 与真实启动一致：先加载中文字体，再创建托盘。
    install_fonts(&egui::Context::default());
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
            &RecognizeOptions::default(),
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
