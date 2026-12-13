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
mod engine_proc;
mod fonts;
mod frame_stats;
mod hotkey;
mod lock_ext;
mod logging;
mod single_instance;
mod state;
mod telemetry;
#[cfg(test)]
mod test_util;
mod toast;
mod tray_loop;
mod ui;
mod update;
mod wheel;
mod worker;

use crate::lock_ext::LockExt;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use eframe::egui;
use state::{Controller, Shared};
use tray_icon::TrayIcon;
use tray_loop::TrayOutcome;
use worker::Trigger;

use crate::config::Config;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn main() {
    // 引擎子进程模式：必须最先分流，不碰日志 / DPI / 单实例 / 配置（见 engine_proc）。
    {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == engine_proc::FLAG) {
            std::process::exit(engine_proc::serve(&args));
        }
    }
    LazyLock::force(&START);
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
        let cfg = ctrl.config.lock_or_recover();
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
            let cfg = ctrl.config.lock_or_recover();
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
                "hotkey": ctrl.hotkey_text.lock_or_recover().clone(),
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
        || (!silent && !ocr && !ctrl.config.lock_or_recover().onboarded);
    if silent {
        show_now = false;
    }
    // 调试：FEATHEROCR_SHOW_ON_START=settings 启动直接打开设置页（滚动/帧耗时实测用）
    if std::env::var("FEATHEROCR_SHOW_ON_START").as_deref() == Ok("settings") {
        *ctrl.view.lock_or_recover() = state::View::Settings;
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
        if let Err(err) = run_gui_session(&ctrl) {
            // 命令行静默模式没有托盘可退，照旧把错误返回给调用方；
            // 常驻模式（release 为 windows 子系统，没有控制台）下不能无声退出整个托盘应用：
            // 记日志 + 弹原生错误框，然后回到托盘继续运行。
            if silent {
                return Err(err);
            }
            tracing::error!("界面启动失败：{err:#}");
            show_error_box(&format!(
                "无法打开 FeatherOCR 窗口：\n{err:#}\n\n程序仍在托盘运行，快捷键截图不受影响。\n\
                 请检查显卡驱动是否支持 OpenGL（远程桌面 / 虚拟机环境常见）。"
            ));
        }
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
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FeatherOCR")
            .with_inner_size([660.0, 600.0])
            .with_min_inner_size([500.0, 440.0])
            .with_resizable(true)
            .with_active(true)
            .with_icon(ctrl.icon_data()),
        ..Default::default()
    };
    // 调试：FEATHEROCR_NO_VSYNC=1 关闭垂直同步（区分真实绘制开销与驱动等待 vsync 的空转）
    if std::env::var_os("FEATHEROCR_NO_VSYNC").is_some() {
        options.glow_options.vsync = false;
    }
    let ctrl = ctrl.clone();
    let result = eframe::run_native(
        "FeatherOCR",
        options,
        Box::new(move |cc| {
            fonts::install(&cc.egui_ctx);
            // 登记 egui 上下文：后台线程 wake() 时主动请求重绘，窗口静置不再定时轮询
            tray_loop::set_gui_context(Some(cc.egui_ctx.clone()));
            let theme = ctrl.config.lock_or_recover().theme.clone();
            ui::apply_visuals(&cc.egui_ctx, &theme);
            // 调试自检：窗口打开 1.5 s 后自动关闭（配合 FEATHEROCR_BENCH_ONCE）
            let auto_close_at = std::env::var_os("FEATHEROCR_BENCH_ONCE")
                .is_some()
                .then(|| Instant::now() + Duration::from_millis(1500));
            Ok(Box::new(ui::FeatherApp::new(ctrl, auto_close_at)) as Box<dyn eframe::App>)
        }),
    );
    tray_loop::set_gui_context(None);
    result.map_err(|err| anyhow::anyhow!("界面运行失败：{err}"))
}

/// 错误提示：弹原生消息框（release 构建没有控制台，否则用户只会看到窗口打不开）。
#[cfg(windows)]
#[allow(unsafe_code)]
fn show_error_box(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::{HSTRING, w};
    let text = HSTRING::from(text);
    // SAFETY: 文本是本函数持有的 HSTRING（以 NUL 结尾，调用期间有效），标题为静态字符串，标准 Win32 用法。
    unsafe {
        let _ = MessageBoxW(None, &text, w!("FeatherOCR"), MB_OK | MB_ICONERROR);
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

/// 程序图标：256×256 RGBA，程序化绘制，主题 = "截图取字"：
/// 蓝紫渐变圆角方块 + 白色羽毛（带羽枝与羽轴）+ 四个框选角标。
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
    // 圆角方块 SDF：中心 128，半边 120，圆角 58
    let (cx, cy, hw, hh, r) = (128.0_f32, 128.0_f32, 120.0_f32, 120.0_f32, 58.0_f32);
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
    // 左上亮青蓝 → 右下深靛蓝的对角渐变，顶部叠一层很淡的高光
    let t = ((px + py) / 512.0).clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| a + (b - a) * t;
    let gloss = (1.0 - py / 110.0).max(0.0) * 14.0;
    let ch = |a: f32, b: f32, g: f32| (lerp(a, b) + g).clamp(0.0, 255.0) as u8;
    (ch(84.0, 62.0, gloss), ch(190.0, 78.0, gloss), ch(255.0, 238.0, gloss * 0.5), 255)
}

/// 白色图形：一片带羽枝与羽轴的羽毛（右上尖、左下羽根）+ 四个框选角标（取景框）。
fn icon_glyph(px: f32, py: f32) -> bool {
    let bracket = |mirror_x: bool, mirror_y: bool| -> bool {
        let x = if mirror_x { 255.0 - px } else { px };
        let y = if mirror_y { 255.0 - py } else { py };
        let (o, arm, t) = (46.0_f32, 36.0_f32, 11.0_f32);
        ((o..=o + arm).contains(&x) && (o..=o + t).contains(&y))
            || ((o..=o + t).contains(&x) && (o..=o + arm).contains(&y))
    };
    if bracket(false, false) || bracket(true, false) || bracket(false, true) || bracket(true, true)
    {
        return true;
    }
    // 羽毛坐标系：u 沿右上方向（羽尖为正），v 垂直于它
    let k = std::f32::consts::FRAC_1_SQRT_2;
    let (dx, dy) = (px - 128.0, py - 128.0);
    let u = (dx - dy) * k;
    let v = (dx + dy) * k;
    // 羽根（延伸出羽片的细杆）
    if (-96.0..=-60.0).contains(&u) && v.abs() <= 3.2 {
        return true;
    }
    let s = (u - 6.0) / 78.0;
    if s.abs() >= 1.0 {
        return false;
    }
    // 羽片：椭圆轮廓 + 轻微弯曲
    let vb = v - 7.0 * (1.0 - s * s);
    let w = 36.0 * (1.0 - s * s).sqrt();
    if vb.abs() > w {
        return false;
    }
    // 羽轴（中脉）镂空
    if vb.abs() < 2.6 && (-62.0..=72.0).contains(&u) {
        return false;
    }
    // 羽枝缝隙：斜向羽尖的细缝
    let barb = (u - vb.abs()).rem_euclid(17.0) < 2.4 && vb.abs() > 4.0 && s.abs() < 0.86;
    !barb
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

#[cfg(test)]
mod icon_preview {
    /// 手动预览：`cargo test -p featherocr-app dump_icon -- --ignored`，
    /// 写出 target/icon_preview.rgba（256×256 RGBA 原始像素）。
    #[test]
    #[ignore]
    fn dump_icon() {
        let data = super::app_icon();
        std::fs::write("../../target/icon_preview.rgba", &data.rgba).unwrap();
    }
}
