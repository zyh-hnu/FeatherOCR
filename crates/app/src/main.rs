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
    let quit = MenuItem::with_id(MENU_QUIT.clone(), "退出", true, None);
    menu.append(&capture).context("创建托盘菜单失败")?;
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
        let hotkey_text = hotkey::spawn(&config.hotkey, cc.egui_ctx.clone(), tx_hotkey)?;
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
        let status = format!("就绪 · 按 {} 截图", hotkey_text);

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
        eprintln!("开始选区");
        self.status = "选区中：拖拽选择，ESC 取消".into();
        let tx = self.tx_event.clone();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("featherocr-selection".into())
            .spawn(move || {
                let t0 = Instant::now();
                let (frame, error) = match featherocr_capture::capture_selection() {
                    Ok(Some(frame)) => (Some(frame), None),
                    Ok(None) => (None, None),
                    Err(err) => (None, Some(err.to_string())),
                };
                let capture_ms = t0.elapsed().as_secs_f32() * 1000.0;
                let _ = tx.send(Event::Selection { frame, error, capture_ms });
                ctx.request_repaint();
            })
            .ok();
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
                    }
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.request_repaint();
            }
            Event::Unloaded => {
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
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.rx.try_recv() {
            self.handle(event, ctx);
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == *MENU_CAPTURE {
                self.start_selection(ctx);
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
                ui.label(&self.status);
            });
            ui.separator();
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
                if ui.button("复制").clicked() {
                    self.copy();
                }
                if ui.button("重新截图").clicked() {
                    self.start_selection(ui.ctx());
                }
                if ui.button("关闭").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
            });
            if self.config.show_timing {
                ui.label(&self.timing_text);
            } else {
                ui.label(egui::RichText::new(&self.timing_text).weak().small());
            }
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.config.save();
    }
}

fn run() -> Result<()> {
    featherocr_capture::ensure_dpi_aware().context("设置 DPI 感知失败")?;

    if std::env::args().any(|arg| arg == "--bench") {
        return bench();
    }

    let config = Config::load().unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FeatherOCR")
            .with_visible(false)
            .with_inner_size([560.0, 420.0])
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
    if ok { counters.WorkingSetSize as f32 / 1024.0 / 1024.0 } else { 0.0 }
}

#[cfg(not(windows))]
fn memory_mb() -> f32 {
    0.0
}
