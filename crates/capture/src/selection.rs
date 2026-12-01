//! 全屏选区覆盖层。
//!
//! 流程：先把虚拟桌面冻结到一张离屏位图 → 创建一个覆盖整个虚拟桌面的置顶
//! Win32 窗口 → 在窗口上绘制冻结画面 + 遮罩 + 选区框 → 用户拖拽/ESC/Enter →
//! 从冻结位图直接取出选区像素（不经过 PNG 编码，也不会拍到覆盖层自己）。
//!
//! 坐标统一使用**物理像素**的虚拟桌面坐标系；进程必须已经调用
//! [`crate::ensure_dpi_aware`]，这样 Win32 的坐标 API 才不会返回逻辑坐标。

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateDCW, CreatePen, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, EndPaint, GetDIBits, GetStockObject, HBITMAP, HBRUSH, HDC, InvalidateRect,
    PAINTSTRUCT, PATCOPY, PatBlt, Rectangle, SRCAND, SRCCOPY, ScreenToClient, SelectObject,
    SetBkMode, SetStretchBltMode, SetTextColor, StretchBlt, TRANSPARENT, TextOutW, WHITE_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_ESCAPE, VK_LBUTTON, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, MSG,
    PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassExW, SW_SHOW, SetForegroundWindow,
    ShowWindow, TranslateMessage, UnregisterClassW, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::{Frame, monitor::virtual_desktop_rect};

const MIN_SELECT: i32 = 4;

struct Overlay {
    hwnd: HWND,
    /// 冻结画面所在的内存 DC（同时被 WM_PAINT 和取图使用）。
    mem_dc: HDC,
    frozen: HBITMAP,
    dim_dc: HDC,
    /// 窗口客户区宽高 = 虚拟桌面宽高（物理像素）。
    width: i32,
    height: i32,
    /// 虚拟桌面原点（物理像素，副屏可能为负）。
    origin: (i32, i32),
    start: Option<(i32, i32)>,
    current: (i32, i32),
    done: bool,
    cancelled: bool,
}

thread_local! {
    static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

fn cursor(hwnd: HWND) -> (i32, i32) {
    let mut pt = POINT::default();
    // SAFETY: 只读查询鼠标位置；hwnd 是本模块创建的窗口。
    unsafe {
        if GetCursorPos(&mut pt).is_ok() {
            let _ = ScreenToClient(hwnd, &mut pt);
        }
    }
    (pt.x, pt.y)
}

fn normalized(start: (i32, i32), current: (i32, i32)) -> (i32, i32, i32, i32) {
    (start.0.min(current.0), start.1.min(current.1), start.0.max(current.0), start.1.max(current.1))
}

fn invalidate() {
    OVERLAY.with(|cell| {
        if let Some(state) = cell.borrow().as_ref() {
            // SAFETY: hwnd 有效，此调用只标记重绘区域。
            unsafe {
                let _ = InvalidateRect(Some(state.hwnd), None, false);
            }
        }
    });
}

fn paint() {
    OVERLAY.with(|cell| {
        let mut binding = cell.borrow_mut();
        let Some(state) = binding.as_mut() else { return };
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: ps 在本函数栈上，hwnd 有效；BeginPaint/EndPaint 成对调用。
        let hdc = unsafe { BeginPaint(state.hwnd, &mut ps) };
        if hdc.is_invalid() {
            return;
        }

        unsafe {
            // 1) 冻结画面（不透明）：窗口客户区与虚拟桌面 1:1 对应。
            let _ = BitBlt(hdc, 0, 0, state.width, state.height, Some(state.mem_dc), 0, 0, SRCCOPY);

            // 2) 选区外压暗：预生成的整屏深灰位图，用 SRCAND 把通道压到 ~38%。
            let _ = BitBlt(hdc, 0, 0, state.width, state.height, Some(state.dim_dc), 0, 0, SRCAND);

            if let Some(start) = state.start {
                let (l, t, r, b) = normalized(start, state.current);
                let w = (r - l).max(1);
                let h = (b - t).max(1);
                // 3) 把选区内的原始画面贴回来（恢复亮度）。
                let _ = BitBlt(hdc, l, t, w, h, Some(state.mem_dc), l, t, SRCCOPY);

                // 4) 白色细边框 + 尺寸标签。
                let pen =
                    CreatePen(windows::Win32::Graphics::Gdi::PS_SOLID, 1, COLORREF(0x00FF_FFFF));
                let old_pen = SelectObject(hdc, pen.into());
                let _ = Rectangle(hdc, l, t, r, b);
                SelectObject(hdc, old_pen);
                let _ = DeleteObject(pen.into());

                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0x00FF_FFFF));
                let label = format!("{} × {}", w, h);
                let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = TextOutW(hdc, l + 4, t + 4, &wide);
            }

            // 5) 光标附近 8× 放大镜（16×16 物理像素 → 128×128）。
            let (cx, cy) = state.current;
            let half = 8;
            let sx = (cx - half).clamp(0, (state.width - 16).max(0));
            let sy = (cy - half).clamp(0, (state.height - 16).max(0));
            let zoom = 128;
            let dx = (cx + 20).clamp(0, (state.width - zoom).max(0));
            let dy = (cy + 20).clamp(0, (state.height - zoom).max(0));
            let _ = SetStretchBltMode(hdc, windows::Win32::Graphics::Gdi::COLORONCOLOR);
            let _ =
                StretchBlt(hdc, dx, dy, zoom, zoom, Some(state.mem_dc), sx, sy, 16, 16, SRCCOPY);
            let pen = CreatePen(windows::Win32::Graphics::Gdi::PS_SOLID, 2, COLORREF(0x00FF_FFFF));
            let old_pen = SelectObject(hdc, pen.into());
            let _ = Rectangle(hdc, dx, dy, dx + zoom, dy + zoom);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(pen.into());

            let _ = EndPaint(state.hwnd, &ps);
        }
    });
}

/// SAFETY: 只处理本模块创建的窗口消息；状态存在线程局部，消息循环与窗口过程在同一线程。
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            OVERLAY.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    let p = cursor(hwnd);
                    state.start = Some(p);
                    state.current = p;
                    unsafe { SetCapture(hwnd) };
                }
            });
            invalidate();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            OVERLAY.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.current = cursor(hwnd);
                }
            });
            invalidate();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            OVERLAY.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut()
                    && let Some(start) = state.start
                {
                    state.current = cursor(hwnd);
                    unsafe { ReleaseCapture().ok() };
                    let (l, t, r, b) = normalized(start, state.current);
                    if r - l >= MIN_SELECT && b - t >= MIN_SELECT {
                        state.done = true;
                    } else {
                        // 误点（拖拽距离太小）就重新开始，不直接退出。
                        state.start = None;
                    }
                }
            });
            invalidate();
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            OVERLAY.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.cancelled = true;
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let key = wparam.0 as u32;
            OVERLAY.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    if key == VK_ESCAPE.0 as u32 {
                        state.cancelled = true;
                    } else if key == VK_RETURN.0 as u32
                        && let Some(start) = state.start
                    {
                        let (l, t, r, b) = normalized(start, state.current);
                        if r - l >= MIN_SELECT && b - t >= MIN_SELECT {
                            state.done = true;
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// 从冻结位图里取出选区像素，返回 BGRA8 帧。rect 为相对虚拟桌面原点的客户区坐标。
fn crop_frozen(state: &Overlay, rect: (i32, i32, i32, i32)) -> Result<Frame> {
    let (l, t, r, b) = rect;
    let width = (r - l).max(1);
    let height = (b - t).max(1);
    let full_stride = state.width as usize * 4;

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: state.width,
            // 负高度：要求 GDI 按从上到下的行顺序输出。
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut full = vec![0u8; full_stride * height as usize];
    // SAFETY: full 容量足够；bitmap/mem_dc 在调用期间一直有效。
    let lines = unsafe {
        GetDIBits(
            state.mem_dc,
            state.frozen,
            t as u32,
            height as u32,
            Some(full.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        bail!("从冻结画面读取选区像素失败");
    }

    let stride = width as usize * 4;
    let mut bgra = vec![0u8; stride * height as usize];
    for row in 0..height as usize {
        let src = row * full_stride + l as usize * 4;
        bgra[row * stride..(row + 1) * stride].copy_from_slice(&full[src..src + stride]);
    }
    let _ = state.origin; // 选区坐标本身就是客户区坐标，无需再加原点。
    Ok(Frame { width: width as u32, height: height as u32, stride: stride as u32, bgra })
}

/// 弹出全屏选区，返回选中的帧；用户取消时返回 `Ok(None)`。
///
/// 必须在调用 [`crate::ensure_dpi_aware`] 之后、且从非 UI 线程调用（内部有消息循环）。
pub fn capture_selection() -> Result<Option<Frame>> {
    let (vx, vy, vr, vb) = virtual_desktop_rect();
    let width = vr - vx;
    let height = vb - vy;
    if width <= 0 || height <= 0 {
        bail!("虚拟桌面尺寸无效");
    }

    // SAFETY: 所有 GDI 句柄在返回前释放；DC/位图仅本线程使用。
    let result: Result<Option<Frame>> = unsafe {
        let screen_dc = CreateDCW(w!("DISPLAY"), None, None, None);
        if screen_dc.is_invalid() {
            bail!("CreateDCW(DISPLAY) 失败");
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let frozen = CreateCompatibleBitmap(screen_dc, width, height);
        if mem_dc.is_invalid() || frozen.is_invalid() {
            let _ = DeleteDC(mem_dc);
            let _ = DeleteDC(screen_dc);
            bail!("创建冻结画面失败");
        }
        let old = SelectObject(mem_dc, frozen.into());
        if !BitBlt(mem_dc, 0, 0, width, height, Some(screen_dc), vx, vy, SRCCOPY).is_ok() {
            let _ = SelectObject(mem_dc, old);
            let _ = DeleteObject(frozen.into());
            let _ = DeleteDC(mem_dc);
            let _ = DeleteDC(screen_dc);
            bail!("冻结屏幕失败");
        }

        // 整屏深灰位图，用于 SRCAND 压暗选区外区域（避免 StretchBlt 缩放模式影响）。
        let dim_bitmap = CreateCompatibleBitmap(screen_dc, width, height);
        let dim_dc = CreateCompatibleDC(Some(screen_dc));
        if dim_bitmap.is_invalid() || dim_dc.is_invalid() {
            let _ = SelectObject(mem_dc, old);
            let _ = DeleteObject(frozen.into());
            let _ = DeleteDC(mem_dc);
            let _ = DeleteDC(screen_dc);
            bail!("创建遮罩位图失败");
        }
        let old_dim = SelectObject(dim_dc, dim_bitmap.into());
        let gray = CreateSolidBrush(COLORREF(0x00606060));
        let old_brush = SelectObject(dim_dc, gray.into());
        let _ = PatBlt(dim_dc, 0, 0, width, height, PATCOPY);
        SelectObject(dim_dc, old_brush);
        let _ = DeleteObject(gray.into());

        let class_name = w!("FeatherOCR.SelectionOverlay");
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
            lpszClassName: class_name,
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            let _ = SelectObject(dim_dc, old_dim);
            let _ = DeleteObject(dim_bitmap.into());
            let _ = DeleteDC(dim_dc);
            let _ = SelectObject(mem_dc, old);
            let _ = DeleteObject(frozen.into());
            let _ = DeleteDC(mem_dc);
            let _ = DeleteDC(screen_dc);
            bail!("RegisterClassExW 失败");
        }

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            w!("FeatherOCR 选区"),
            WS_POPUP,
            vx,
            vy,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        OVERLAY.with(|cell| {
            *cell.borrow_mut() = Some(Overlay {
                hwnd,
                mem_dc,
                frozen,
                dim_dc,
                width,
                height,
                origin: (vx, vy),
                start: None,
                current: (0, 0),
                done: false,
                cancelled: false,
            });
        });

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        // 立刻捕获鼠标，这样拖拽到窗口外仍能收到消息。
        SetCapture(hwnd);
        let p = cursor(hwnd);
        OVERLAY.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                state.current = p;
            }
        });
        let _ = InvalidateRect(Some(hwnd), None, false);

        let mut msg = MSG::default();
        let mut prev_esc = false;
        let mut prev_enter = false;
        let mut prev_lbutton = false;
        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // 用 GetAsyncKeyState 兜底：即使窗口没能抢到焦点、或按键消息被
            // 系统过滤（远程桌面 / 注入输入），ESC / Enter / 鼠标拖拽依然生效。
            let esc = (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0;
            let enter = (GetAsyncKeyState(VK_RETURN.0 as i32) as u16 & 0x8000) != 0;
            let lbutton = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
            OVERLAY.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    if esc && !prev_esc {
                        state.cancelled = true;
                    }
                    if enter
                        && !prev_enter
                        && let Some(start) = state.start
                    {
                        let (l, t, r, b) = normalized(start, state.current);
                        if r - l >= MIN_SELECT && b - t >= MIN_SELECT {
                            state.done = true;
                        }
                    }
                    if lbutton && !prev_lbutton && state.start.is_none() {
                        let p = cursor(state.hwnd);
                        state.start = Some(p);
                        state.current = p;
                        SetCapture(state.hwnd);
                    }
                    if !lbutton
                        && prev_lbutton
                        && let Some(start) = state.start
                    {
                        state.current = cursor(state.hwnd);
                        ReleaseCapture().ok();
                        let (l, t, r, b) = normalized(start, state.current);
                        if r - l >= MIN_SELECT && b - t >= MIN_SELECT {
                            state.done = true;
                        } else {
                            state.start = None;
                        }
                    }
                }
            });
            prev_esc = esc;
            prev_enter = enter;
            prev_lbutton = lbutton;

            let (done, cancelled) = OVERLAY.with(|cell| {
                cell.borrow().as_ref().map(|s| (s.done, s.cancelled)).unwrap_or((false, false))
            });
            if done || cancelled {
                break;
            }
            thread::sleep(Duration::from_millis(8));
        }

        let result = OVERLAY.with(|cell| {
            let state = cell.borrow_mut().take();
            state.and_then(|state| {
                if state.cancelled || !state.done {
                    None
                } else {
                    let rect = normalized(state.start.unwrap_or((0, 0)), state.current);
                    Some((state, rect))
                }
            })
        });

        let frame = match result {
            Some((state, rect)) => Some(crop_frozen(&state, rect)?),
            None => None,
        };

        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
        let _ = UnregisterClassW(class_name, Some(instance.into()));
        let _ = SelectObject(dim_dc, old_dim);
        let _ = DeleteObject(dim_bitmap.into());
        let _ = DeleteDC(dim_dc);
        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(frozen.into());
        let _ = DeleteDC(mem_dc);
        let _ = DeleteDC(screen_dc);

        Ok(frame)
    };
    result.context("全屏选区失败")
}
