//! 识别进度浮标：选区结束后在鼠标旁显示「识别中…」，识别完成后改成结果并自动消失。
//!
//! 低内存设计：
//! - 纯 GDI 小窗口（不用 egui / GL），按需创建，到时间即销毁，空闲时不占任何资源；
//! - 窗口在专用短命线程里创建并跑自己的消息循环，不依赖托盘线程或 GUI 阶段；
//! - 不抢焦点（WS_EX_NOACTIVATE）、鼠标穿透（WS_EX_TRANSPARENT）、半透明、圆角。

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::Mutex;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::SetWindowRgn;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateRoundRectRgn,
    CreateSolidBrush, DEFAULT_CHARSET, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, GetMonitorInfoW, HFONT,
    InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, HWND_TOPMOST, KillTimer, LWA_ALPHA, MSG, PostMessageW, PostQuitMessage,
    RegisterClassExW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetLayeredWindowAttributes, SetTimer,
    SetWindowPos, ShowWindow, TranslateMessage, UnregisterClassW, WM_APP, WM_DESTROY,
    WM_ERASEBKGND, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

/// 通知浮标线程：文字/时长已更新。
const WM_UPDATE: u32 = WM_APP + 1;
const TIMER_ID: usize = 1;

struct Inner {
    /// 浮标窗口句柄（0 = 当前没有窗口）。
    hwnd: isize,
    text: String,
    ttl_ms: u32,
    /// 浮标线程是否在运行（含启动与收尾阶段）。
    running: bool,
    /// 线程收尾时又来了新请求：需要再开一轮。
    pending: bool,
}

static STATE: Mutex<Inner> =
    Mutex::new(Inner { hwnd: 0, text: String::new(), ttl_ms: 0, running: false, pending: false });

thread_local! {
    /// 本线程窗口用的字体（HFONT 的指针值）。
    static FONT: Cell<isize> = const { Cell::new(0) };
    /// 浮标左上角位置（首次显示时按鼠标位置确定，更新文字时保持不动）。
    static POS: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    /// 本浮标所在显示器的有效 DPI（0 = 尚未确定，退回系统 DPI）。创建窗口前按鼠标位置确定。
    static DPI: Cell<u32> = const { Cell::new(0) };
}

fn lock() -> std::sync::MutexGuard<'static, Inner> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 显示（或更新）浮标文字，`ttl_ms` 毫秒后自动消失。可从任意线程调用，不阻塞。
pub fn show(text: &str, ttl_ms: u32) {
    let mut s = lock();
    s.text = text.to_string();
    s.ttl_ms = ttl_ms;
    if s.hwnd != 0 {
        // SAFETY: 向浮标线程的窗口投递自定义消息；窗口若已销毁，投递失败可忽略。
        unsafe {
            let _ =
                PostMessageW(Some(HWND(s.hwnd as *mut c_void)), WM_UPDATE, WPARAM(0), LPARAM(0));
        }
        return;
    }
    if s.running {
        s.pending = true;
        return;
    }
    s.running = true;
    drop(s);
    let spawned = std::thread::Builder::new()
        .name("featherocr-toast".into())
        .stack_size(256 * 1024)
        .spawn(thread_main);
    if spawned.is_err() {
        lock().running = false;
    }
}

fn thread_main() {
    loop {
        run_once();
        let mut s = lock();
        if s.pending {
            s.pending = false;
            continue;
        }
        s.running = false;
        break;
    }
}

/// Win32 调用结果的统一判定。失败时留一条 warn 日志——原先是 `let _ =` 静默丢弃，
/// GDI 对象删除失败（泄漏）、定时器没设上都不会留下任何痕迹。
trait Win32Outcome {
    fn failure(&self) -> Option<String>;
}
impl Win32Outcome for windows::core::BOOL {
    fn failure(&self) -> Option<String> {
        (!self.as_bool()).then(|| "返回 FALSE".to_string())
    }
}
impl<T> Win32Outcome for windows::core::Result<T> {
    fn failure(&self) -> Option<String> {
        self.as_ref().err().map(|e| e.to_string())
    }
}
impl Win32Outcome for usize {
    fn failure(&self) -> Option<String> {
        (*self == 0).then(|| "返回 0".to_string())
    }
}

fn check(what: &str, outcome: impl Win32Outcome) {
    if let Some(why) = outcome.failure() {
        tracing::warn!("toast：{what} 失败（{why}）");
    }
}

/// 鼠标所在显示器的有效 DPI；查询失败时退回系统 DPI。
fn dpi_at_cursor() -> u32 {
    // SAFETY: 只读查询；输出参数指向本栈变量，显示器句柄由系统按坐标返回（NEAREST 不会为空）。
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (0u32, 0u32);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
            dx
        } else {
            GetDpiForSystem()
        }
    }
}

/// 按本浮标所在显示器的 DPI 缩放（混合 DPI 下副屏的字号、边距随之变化）。
fn scale(v: i32) -> i32 {
    let mut dpi = DPI.with(Cell::get);
    if dpi == 0 {
        // SAFETY: 无参数的只读查询。
        dpi = unsafe { GetDpiForSystem() };
    }
    v * (dpi as i32).max(96) / 96
}

/// 创建窗口、跑消息循环直到销毁。
fn run_once() {
    // SAFETY: 窗口、字体、窗口类都在本函数（本线程）内创建并在末尾释放；
    // 窗口过程只访问本线程的 thread_local 与带锁的 STATE。
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("FeatherOCR.Toast");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return;
        }
        let created = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
            class_name,
            w!("FeatherOCR"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(instance.into()),
            None,
        );
        let Ok(hwnd) = created else {
            let _ = UnregisterClassW(class_name, Some(instance.into()));
            return;
        };
        let (text, ttl) = {
            let mut s = lock();
            s.hwnd = hwnd.0 as isize;
            s.pending = false;
            (s.text.clone(), s.ttl_ms)
        };
        // 字体与尺寸都依赖 DPI：必须在创建字体、计算窗口大小之前按鼠标所在显示器确定
        DPI.with(|d| d.set(dpi_at_cursor()));
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA);
        let font = CreateFontW(
            -scale(15),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        );
        FONT.with(|f| f.set(font.0 as isize));
        apply(hwnd, &text, ttl, true);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }

        FONT.with(|f| f.set(0));
        check("DeleteObject(字体)", DeleteObject(font.into()));
        let _ = UnregisterClassW(class_name, Some(instance.into()));
    }
}

/// 按文字量调整窗口尺寸/位置并重置消失计时。`first` 为真时按鼠标位置定位。
unsafe fn apply(hwnd: HWND, text: &str, ttl_ms: u32, first: bool) {
    // SAFETY: 调用方保证 hwnd 为本线程的有效窗口；DC 与字体选入后立即恢复并释放。
    unsafe {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT::default();
        let hdc = GetDC(Some(hwnd));
        let old = SelectObject(hdc, HFONT(FONT.with(Cell::get) as *mut c_void).into());
        DrawTextW(hdc, &mut wide, &mut rc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(hdc, old);
        ReleaseDC(Some(hwnd), hdc);
        let w = rc.right - rc.left + 2 * scale(18);
        let h = rc.bottom - rc.top + 2 * scale(10);

        if first {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (mut x, mut y) = (pt.x + scale(16), pt.y + scale(20));
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                let a = mi.rcWork;
                x = x.min(a.right - w).max(a.left);
                y = y.min(a.bottom - h).max(a.top);
            }
            POS.with(|p| p.set((x, y)));
        }
        let (x, y) = POS.with(Cell::get);
        check("SetWindowPos", SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE));
        let r = scale(10) * 2;
        // 区域归系统所有，SetWindowRgn 之后不需要也不能再释放
        let _ = SetWindowRgn(hwnd, Some(CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r)), true);
        let _ = InvalidateRect(Some(hwnd), None, true);
        check("SetTimer", SetTimer(Some(hwnd), TIMER_ID, ttl_ms.max(200), None));
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: 由系统在本线程的消息循环里调用；所有句柄均为本线程创建。
    unsafe {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let bg = CreateSolidBrush(COLORREF(0x002A_241F)); // rgb(31,36,42)，BGR 排布
                FillRect(hdc, &rc, bg);
                check("DeleteObject(画刷)", DeleteObject(bg.into()));
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0x00FF_FFFF));
                let old = SelectObject(hdc, HFONT(FONT.with(Cell::get) as *mut c_void).into());
                let mut wide: Vec<u16> = lock().text.encode_utf16().collect();
                DrawTextW(
                    hdc,
                    &mut wide,
                    &mut rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                SelectObject(hdc, old);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_UPDATE => {
                let (text, ttl) = {
                    let s = lock();
                    (s.text.clone(), s.ttl_ms)
                };
                apply(hwnd, &text, ttl, false);
                LRESULT(0)
            }
            WM_TIMER => {
                // 先清掉句柄再销毁：此后的 show() 会走「线程收尾 → 再开一轮」分支
                lock().hwnd = 0;
                check("KillTimer", KillTimer(Some(hwnd), TIMER_ID));
                check("DestroyWindow", DestroyWindow(hwnd));
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn toast_creates_window_updates_and_exits() {
        show("test", 400);
        let mut created = false;
        for _ in 0..40 {
            if lock().hwnd != 0 {
                created = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(created, "浮标窗口应被创建");
        show("updated", 400);
        let mut finished = false;
        for _ in 0..80 {
            std::thread::sleep(Duration::from_millis(50));
            let s = lock();
            if !s.running && s.hwnd == 0 {
                finished = true;
                break;
            }
        }
        assert!(finished, "超时后窗口应销毁、线程应退出");
    }
}
