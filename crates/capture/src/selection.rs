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
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateDCW, CreatePen, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, EndPaint, GetDIBits, GetStockObject, HBITMAP, HBRUSH, HDC, HGDIOBJ, HPEN,
    InvalidateRect, NULL_BRUSH, PAINTSTRUCT, PATCOPY, PatBlt, Rectangle, SRCAND, SRCCOPY,
    ScreenToClient, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_ESCAPE, VK_LBUTTON, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos,
    IDC_CROSS, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassExW,
    SW_SHOW, SetCursor, SetForegroundWindow, ShowWindow, TranslateMessage, UnregisterClassW,
    WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_QUIT, WM_RBUTTONDOWN, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::{CaptureOptions, Frame, monitor::virtual_desktop_rect};

const MIN_SELECT: i32 = 4;

struct Overlay {
    hwnd: HWND,
    /// 冻结画面所在的内存 DC（同时被 WM_PAINT 和取图使用；冻结位图选入其中）。
    mem_dc: HDC,
    /// 预合成的压暗整屏（冻结画面 × 深灰遮罩，初始化时一次性生成；每帧只作打底）。
    dim_dc: HDC,
    /// 全帧合成缓冲（双缓冲防闪）：每帧先在缓冲里画完，再一次上屏。
    buf_dc: HDC,
    /// 窗口客户区宽高 = 虚拟桌面宽高（物理像素）。
    width: i32,
    height: i32,
    start: Option<(i32, i32)>,
    current: (i32, i32),
    done: bool,
    cancelled: bool,
    /// 缓存的边框画笔（选区期间复用，不再每帧创建/销毁）。
    pen: HPEN,
    /// 缓存的四角手柄画刷。
    handle_brush: HBRUSH,
    /// 空画刷（系统库存对象，无需释放）。
    null_brush: HGDIOBJ,
    /// 上一帧实际绘制的选区（归一化客户区矩形），用来计算脏矩形。
    last_rect: Option<Rc>,
}

thread_local! {
    static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

/// 调试用：预置选区（**进程级**，跨线程可见；仅供 examples/select.rs 验证渲染与裁剪。
/// 此前用 thread_local 时辅助线程设置的值在选区线程不可见，钩子实际从未生效）。
static PENDING_SELECTION: std::sync::Mutex<Option<(i32, i32, i32, i32)>> =
    std::sync::Mutex::new(None);
/// 调试用：自动确认当前选区（进程级，跨线程可见）。
static PENDING_CONFIRM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 调试用：预置一个选区矩形（客户区坐标），下一轮消息循环生效并重绘。
/// 供 `cargo run -p featherocr-capture --example select -- --demo` 可视化验证。
pub fn debug_set_selection(rect: (i32, i32, i32, i32)) {
    *PENDING_SELECTION.lock().unwrap_or_else(|e| e.into_inner()) = Some(rect);
}

/// 调试用：把当前选区标记为确认（等效于用户松开鼠标），capture_selection 随即返回。
pub fn debug_confirm() {
    PENDING_CONFIRM.store(true, std::sync::atomic::Ordering::SeqCst);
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

/// 四角手柄半边长（手柄为 8×8）。
const HANDLE_HALF: i32 = 4;
/// 边框画笔宽度。
const PEN_WIDTH: i32 = 2;
/// 脏矩形外扩余量：手柄半边长 + 画笔宽度 + 2px 抗锯齿/取整余量，由常量推导，
/// 改手柄或画笔尺寸时自动跟随，避免拖拽留下残影。
const DIRTY_MARGIN: i32 = HANDLE_HALF + PEN_WIDTH + 2;
const _: () = assert!(DIRTY_MARGIN > HANDLE_HALF + PEN_WIDTH / 2);

/// 归一化矩形 `(left, top, right, bottom)`。
type Rc = (i32, i32, i32, i32);

fn union_rect(a: Rc, b: Rc) -> Rc {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

/// 脏矩形 = 上一帧选区 ∪ 当前选区，外扩 `margin`；两者都没有时无需重绘。
fn dirty_rect(last: Option<Rc>, now: Option<Rc>, margin: i32) -> Option<Rc> {
    let u = match (last, now) {
        (Some(a), Some(b)) => union_rect(a, b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => return None,
    };
    Some((u.0 - margin, u.1 - margin, u.2 + margin, u.3 + margin))
}

/// 两矩形的交集；不相交（或为空）返回 `None`。
fn intersect_rect(a: Rc, b: Rc) -> Option<Rc> {
    let r = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
    (r.2 > r.0 && r.3 > r.1).then_some(r)
}

/// 把已选入位图的 `dc` 整体压暗：与深灰遮罩做 SRCAND（通道压到约 38%）。
/// 遮罩只用一条 `width × 64` 的窄带位图分段 AND，不再额外分配一整屏位图。
fn dim_in_place(dc: HDC, ref_dc: HDC, width: i32, height: i32) -> Result<()> {
    const BAND: i32 = 64;
    // SAFETY: 遮罩 DC/位图都在本函数内创建并释放（先恢复原位图再删除）。
    unsafe {
        let band_h = BAND.min(height).max(1);
        let mask_dc = CreateCompatibleDC(Some(ref_dc));
        let mask = CreateCompatibleBitmap(ref_dc, width, band_h);
        if mask_dc.is_invalid() || mask.is_invalid() {
            let _ = DeleteObject(mask.into());
            let _ = DeleteDC(mask_dc);
            bail!("创建遮罩位图失败");
        }
        let old_mask = SelectObject(mask_dc, mask.into());
        let gray = CreateSolidBrush(COLORREF(0x00606060));
        let old_brush = SelectObject(mask_dc, gray.into());
        let _ = PatBlt(mask_dc, 0, 0, width, band_h, PATCOPY);
        SelectObject(mask_dc, old_brush);
        let _ = DeleteObject(gray.into());
        let mut ok = true;
        let mut y = 0;
        while y < height {
            let h = band_h.min(height - y);
            if BitBlt(dc, 0, y, width, h, Some(mask_dc), 0, 0, SRCAND).is_err() {
                ok = false;
                break;
            }
            y += h;
        }
        SelectObject(mask_dc, old_mask);
        let _ = DeleteObject(mask.into());
        let _ = DeleteDC(mask_dc);
        if !ok {
            bail!("压暗整屏失败");
        }
    }
    Ok(())
}

/// 标记需要重绘的区域：只失效「上一帧选区 ∪ 当前选区」（外扩边框/手柄余量）。
/// 尚无选区时（鼠标仅移动）不失效，不触发任何重绘。
fn invalidate() {
    OVERLAY.with(|cell| {
        if let Some(state) = cell.borrow().as_ref() {
            let now = state.start.map(|s| normalized(s, state.current));
            let Some((l, t, r, b)) = dirty_rect(state.last_rect, now, DIRTY_MARGIN) else {
                return;
            };
            let rc = RECT { left: l, top: t, right: r, bottom: b };
            // SAFETY: hwnd 有效，rc 在栈上；此调用只标记重绘区域。
            unsafe {
                let _ = InvalidateRect(Some(state.hwnd), Some(&rc), false);
            }
        }
    });
}

/// 合成脏矩形并上屏。**双缓冲**：脏区先在 `buf_dc` 里画完（压暗底图→选区复原
/// →边框），再一次 BitBlt 到窗口——屏幕上永远看不到中间态，不闪。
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
            let b = state.buf_dc;
            let rc = ps.rcPaint;
            // 只重绘脏矩形（与客户区求交），其余区域保持上一帧内容。
            if let Some(paint) = intersect_rect(
                (rc.left, rc.top, rc.right, rc.bottom),
                (0, 0, state.width, state.height),
            ) {
                let (px, py, pr, pb) = paint;
                // 1) 预合成的压暗整屏打底（一次 BitBlt，替代原来的整屏冻结 + 整屏 SRCAND）。
                let _ = BitBlt(b, px, py, pr - px, pb - py, Some(state.dim_dc), px, py, SRCCOPY);

                if let Some(start) = state.start {
                    let (l, t, r, bt) = normalized(start, state.current);
                    let sw = (r - l).max(1);
                    let sh = (bt - t).max(1);
                    // 2) 选区内复原为原始亮度（选区内亮、选区外暗的关键），
                    //    只复制与脏矩形相交的部分。
                    if let Some((il, it, ir, ib)) = intersect_rect((l, t, l + sw, t + sh), paint) {
                        let _ = BitBlt(
                            b,
                            il,
                            it,
                            ir - il,
                            ib - it,
                            Some(state.mem_dc),
                            il,
                            it,
                            SRCCOPY,
                        );
                    }

                    // 3) 边框：**空画刷**（GDI Rectangle 会用当前画刷填充矩形内部，
                    //    默认白刷子会把选区内容整个涂掉）+ 2px 羽毛蓝边框（与应用强调色
                    //    rgb(84,160,255) 一致，COLORREF 按 BGR 排布）。画笔/画刷是缓存的，
                    //    每帧只做 SelectObject，不再创建销毁。
                    let old_brush = SelectObject(b, state.null_brush);
                    let old_pen = SelectObject(b, state.pen.into());
                    let _ = Rectangle(b, l, t, r, bt);
                    // 4) 四角手柄：与边框同色的小方块；选区太小时不画，避免糊成一团
                    //    （手柄只画在 buf_dc 上，不进识别用的冻结位图）。
                    if sw >= 24 && sh >= 24 {
                        let prev_brush = SelectObject(b, state.handle_brush.into());
                        const H: i32 = HANDLE_HALF;
                        for (cx, cy) in [(l, t), (r, t), (l, bt), (r, bt)] {
                            let _ = Rectangle(b, cx - H, cy - H, cx + H, cy + H);
                        }
                        SelectObject(b, prev_brush);
                    }
                    SelectObject(b, old_pen);
                    SelectObject(b, old_brush);
                }

                // 5) 只把脏矩形上屏。
                let _ = BitBlt(hdc, px, py, pr - px, pb - py, Some(b), px, py, SRCCOPY);
            }
            state.last_rect = state.start.map(|s| normalized(s, state.current));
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
        // 不擦背景：整帧由 paint() 全量覆盖，擦一次白底就闪一次白
        WM_ERASEBKGND => LRESULT(1),
        WM_LBUTTONDOWN => {
            OVERLAY.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    let p = cursor(hwnd);
                    state.start = Some(p);
                    state.current = p;
                    // SAFETY: hwnd 是本窗口过程收到的有效窗口句柄，且在窗口所属线程的消息回调内调用。
                    unsafe { SetCapture(hwnd) };
                }
            });
            invalidate();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            // 未按下左键（尚无选区）时只记录位置、不重绘；拖拽中才失效脏矩形。
            let dragging = OVERLAY.with(|cell| {
                cell.borrow_mut().as_mut().is_some_and(|state| {
                    state.current = cursor(hwnd);
                    state.start.is_some()
                })
            });
            if dragging {
                invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            OVERLAY.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut()
                    && let Some(start) = state.start
                {
                    state.current = cursor(hwnd);
                    // SAFETY: 在窗口所属线程的消息回调内释放本线程的鼠标捕获；无捕获时调用也无副作用。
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
            // SAFETY: WM_DESTROY 在窗口所属线程的消息循环内处理，向本线程消息队列投递退出消息。
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: 参数原样来自系统回调（hwnd/msg/wparam/lparam），转交默认窗口过程处理。
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// 从冻结位图里取出选区像素，返回 BGRA8 帧。rect 为覆盖层客户区坐标（与冻结位图 1:1）。
fn crop_frozen(state: &Overlay, rect: (i32, i32, i32, i32)) -> Result<Frame> {
    let (l, t, r, b) = rect;
    let width = (r - l).max(1);
    let height = (b - t).max(1);

    // 把选区从冻结位图 BitBlt 到一块"选区大小"的小位图，再 GetDIBits 只读这块小图
    // ——与 grab_region 完全相同的、被其单元测试反复验证的用法（StartScan=0、整幅
    // 行数、负高度 top-down）。此前"整幅冻结画面读回内存再裁剪"的做法要为几百像素
    // 的小选区分配并扫描整块屏幕（4K 约 33 MB）；现在分配与读取都只剩选区本身。
    // 仍不可用 GetDIBits 的 StartScan 直接从冻结位图中间行读：该参数对 top-down DIB
    // 的行序语义与预期不符，会读到错误位置的行（表现为"选区内容识别不出来"）。
    // SAFETY: 本函数创建的 DC/位图在所有路径（含出错）上都先恢复原位图再删除；
    // mem_dc/frozen 由调用方保证在裁剪期间存活。
    unsafe {
        let sel_dc = CreateCompatibleDC(Some(state.mem_dc));
        let sel_bmp = CreateCompatibleBitmap(state.mem_dc, width, height);
        if sel_dc.is_invalid() || sel_bmp.is_invalid() {
            let _ = DeleteObject(sel_bmp.into());
            let _ = DeleteDC(sel_dc);
            bail!("创建选区位图失败");
        }
        let old = SelectObject(sel_dc, sel_bmp.into());
        let blt_result = BitBlt(sel_dc, 0, 0, width, height, Some(state.mem_dc), l, t, SRCCOPY);

        let result: Result<Frame> = if blt_result.is_err() {
            Err(anyhow::anyhow!("复制选区像素失败"))
        } else {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    // 负高度：要求 GDI 按从上到下的行顺序输出（避免上下翻转）。
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let stride = (width * 4) as usize;
            let mut bgra = vec![0u8; stride * height as usize];
            let lines = GetDIBits(
                sel_dc,
                sel_bmp,
                0,
                height as u32,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if lines == 0 {
                Err(anyhow::anyhow!("读取选区像素失败"))
            } else {
                Ok(Frame {
                    width: width as u32,
                    height: height as u32,
                    stride: stride as u32,
                    bgra,
                })
            }
        };

        SelectObject(sel_dc, old);
        let _ = DeleteObject(sel_bmp.into());
        let _ = DeleteDC(sel_dc);
        result.context("选区裁剪失败")
    }
}

/// 弹出全屏选区，返回选中的帧；用户取消时返回 `Ok(None)`。
///
/// 默认捕获选项（不截分层窗口）。必须在调用 [`crate::ensure_dpi_aware`] 之后、
/// 且从非 UI 线程调用（内部有消息循环）。
pub fn capture_selection() -> Result<Option<Frame>> {
    capture_selection_with(&CaptureOptions::default())
}

/// 弹出全屏选区，捕获行为见 [`crate::CaptureOptions`]。
///
/// 必须在调用 [`crate::ensure_dpi_aware`] 之后、且从非 UI 线程调用（内部有消息循环）。
pub fn capture_selection_with(opts: &CaptureOptions) -> Result<Option<Frame>> {
    let (vx, vy, vr, vb) = virtual_desktop_rect();
    let width = vr - vx;
    let height = vb - vy;
    if width <= 0 || height <= 0 {
        bail!("虚拟桌面尺寸无效");
    }

    // 资源安全：句柄创建后全部记入 `res`（RAII 守卫），错误路径（含 panic）
    // 由 Drop 统一逆序释放——窗口不会被留在屏幕上，GDI 对象（4K 屏下约 66 MB）不会泄漏。
    let mut res = SelectionGuard::default();

    let frame = (|| -> Result<Option<Frame>> {
        // SAFETY: 窗口与消息循环仅本线程使用；句柄只记入 `res`，由其 Drop 统一释放。
        unsafe {
            let screen_dc = CreateDCW(w!("DISPLAY"), None, None, None);
            if screen_dc.is_invalid() {
                bail!("CreateDCW(DISPLAY) 失败");
            }
            res.screen_dc = Some(screen_dc);

            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            let frozen = CreateCompatibleBitmap(screen_dc, width, height);
            if mem_dc.is_invalid() || frozen.is_invalid() {
                bail!("创建冻结画面失败");
            }
            res.mem_dc = Some(mem_dc);
            res.frozen = Some(frozen);
            let old = SelectObject(mem_dc, frozen.into());
            res.old = Some(old);
            // CAPTUREBLT：连分层窗口（悬浮 UI / 下拉菜单）一起截入；
            // 代价是可能拍到光标、个别驱动会闪，故默认不加。
            let rop = if opts.layered { SRCCOPY | CAPTUREBLT } else { SRCCOPY };
            if BitBlt(mem_dc, 0, 0, width, height, Some(screen_dc), vx, vy, rop).is_err() {
                bail!("冻结屏幕失败");
            }

            // 整屏压暗位图：初始化时一次性预合成（冻结画面 × 深灰遮罩），每帧只取底。
            let dim_bitmap = CreateCompatibleBitmap(screen_dc, width, height);
            let dim_dc = CreateCompatibleDC(Some(screen_dc));
            if dim_bitmap.is_invalid() || dim_dc.is_invalid() {
                bail!("创建遮罩位图失败");
            }
            res.dim_bitmap = Some(dim_bitmap);
            res.dim_dc = Some(dim_dc);
            let old_dim = SelectObject(dim_dc, dim_bitmap.into());
            res.old_dim = Some(old_dim);
            if BitBlt(dim_dc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY).is_err() {
                bail!("预合成压暗画面失败");
            }
            dim_in_place(dim_dc, screen_dc, width, height)?;

            // 全帧合成缓冲（双缓冲防闪）：整帧在内存里画完再一次上屏。
            let buf = CreateCompatibleBitmap(screen_dc, width, height);
            let buf_dc = CreateCompatibleDC(Some(screen_dc));
            if buf.is_invalid() || buf_dc.is_invalid() {
                bail!("创建合成缓冲失败");
            }
            res.buf = Some(buf);
            res.buf_dc = Some(buf_dc);
            let old_buf = SelectObject(buf_dc, buf.into());
            res.old_buf = Some(old_buf);

            // 边框画笔 / 手柄画刷只创建一次，整个选区期间复用（原先每帧创建销毁）。
            let pen = CreatePen(
                windows::Win32::Graphics::Gdi::PS_SOLID,
                PEN_WIDTH,
                COLORREF(0x00FF_A054),
            );
            let handle_brush = CreateSolidBrush(COLORREF(0x00FF_A054));
            if pen.is_invalid() || handle_brush.is_invalid() {
                let _ = DeleteObject(pen.into());
                let _ = DeleteObject(handle_brush.into());
                bail!("创建画笔/画刷失败");
            }
            res.pen = Some(pen);
            res.handle_brush = Some(handle_brush);

            let class_name = w!("FeatherOCR.SelectionOverlay");
            let instance = GetModuleHandleW(None).unwrap_or_default();
            // 窗口类光标设为十字，两个原因：
            // ① 全局热键唤起覆盖层时，系统会短暂显示"忙"（沙漏）光标；类光标
            //    若为 NULL（默认），鼠标移动到覆盖层上也不会被替换，沙漏会一直
            //    糊在原地，挡住用户想框选的内容——尤其影响从角落开始的精确框选；
            // ② 十字的热点在图形中心，比箭头更贴合像素级框选（Snipaste 同款）。
            let cross = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: cross,
                // 背景刷必须为空：整帧由 paint() 覆盖，类背景擦一次就白闪一次
                hbrBackground: HBRUSH(GetStockObject(NULL_BRUSH).0),
                lpszClassName: class_name,
                ..Default::default()
            };
            let atom = RegisterClassExW(&wc);
            if atom == 0 {
                bail!("RegisterClassExW 失败");
            }
            res.class = Some(instance.into());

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
            res.hwnd = Some(hwnd);

            OVERLAY.with(|cell| {
                *cell.borrow_mut() = Some(Overlay {
                    hwnd,
                    mem_dc,
                    dim_dc,
                    buf_dc,
                    width,
                    height,
                    start: None,
                    current: (0, 0),
                    done: false,
                    cancelled: false,
                    pen,
                    handle_brush,
                    null_brush: GetStockObject(NULL_BRUSH),
                    last_rect: None,
                });
            });

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            // 类光标要等鼠标移动、WM_SETCURSOR 触发后才生效；这里立刻 SetCursor
            // 一次，把热键唤起瞬间的沙漏换掉——鼠标停在原地也能开始精确框选。
            if !cross.is_invalid() {
                let _ = SetCursor(Some(cross));
            }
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
                // WM_QUIT 要退出外层循环（只 break 内层 while 会让外层空转）。
                let mut quit_seen = false;
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        quit_seen = true;
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if quit_seen {
                    break;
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

                // 调试钩子：预置选区（examples/select --demo 可视化验证渲染）
                if let Some((l, t, r, b)) =
                    PENDING_SELECTION.lock().unwrap_or_else(|e| e.into_inner()).take()
                {
                    OVERLAY.with(|cell| {
                        if let Some(state) = cell.borrow_mut().as_mut() {
                            state.start = Some((l, t));
                            state.current = (r, b);
                        }
                    });
                    invalidate();
                }
                // 调试钩子：自动确认当前选区（等效用户松开鼠标）
                if PENDING_CONFIRM.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    OVERLAY.with(|cell| {
                        if let Some(state) = cell.borrow_mut().as_mut()
                            && state.start.is_some()
                        {
                            state.done = true;
                        }
                    });
                }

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
                        // 拖到屏幕外时 current 可能越出客户区：裁回 [0,width]×[0,height]，
                        // 裁完为空则视为取消，避免 BitBlt 读到黑边或失败。
                        let (l, t, r, b) = normalized(state.start.unwrap_or((0, 0)), state.current);
                        let rect = (
                            l.clamp(0, state.width),
                            t.clamp(0, state.height),
                            r.clamp(0, state.width),
                            b.clamp(0, state.height),
                        );
                        if rect.2 - rect.0 < 1 || rect.3 - rect.1 < 1 {
                            None
                        } else {
                            Some((state, rect))
                        }
                    }
                })
            });

            // 确认/取消的第一时间就撤下覆盖窗口、释放仅绘制用的整屏资源
            // （遮罩 + 合成缓冲，4K 下约 66 MB）：用户的屏幕立刻恢复真实桌面，
            // 不必盯着冻结画面等裁剪完成；裁剪期间进程只多持有一份冻结位图。
            res.close_window();
            res.release_paint();

            let frame = match result {
                Some((state, rect)) => {
                    let frame = crop_frozen(&state, rect)?;
                    // 裁剪完成：立即释放冻结位图（4K 下约 33 MB）。
                    // 到 OCR 运行时，选区期间的所有整屏资源都已归还，
                    // 进程里只剩选区小图——内存峰值只出现在选区进行中。
                    res.release_frozen();
                    Some(frame)
                }
                None => None,
            };

            Ok(frame)
        }
    })()
    .context("全屏选区失败")?;
    Ok(frame)
}

/// 选区期间持有的 Win32 资源。RAII：Drop 时逆序释放，任何退出路径（含 panic）都不泄漏。
#[derive(Default)]
struct SelectionGuard {
    screen_dc: Option<HDC>,
    mem_dc: Option<HDC>,
    /// mem_dc 的原位图（GDI 不允许删除仍被选入 DC 的对象，须先恢复）。
    old: Option<HGDIOBJ>,
    frozen: Option<HBITMAP>,
    dim_dc: Option<HDC>,
    old_dim: Option<HGDIOBJ>,
    dim_bitmap: Option<HBITMAP>,
    buf_dc: Option<HDC>,
    old_buf: Option<HGDIOBJ>,
    buf: Option<HBITMAP>,
    /// 缓存的边框画笔 / 手柄画刷（随绘制资源一并释放）。
    pen: Option<HPEN>,
    handle_brush: Option<HBRUSH>,
    hwnd: Option<HWND>,
    /// 已成功注册的窗口类对应的模块实例（注销类时必须传入同一实例）。
    class: Option<HINSTANCE>,
}

impl SelectionGuard {
    /// 立即销毁覆盖窗口并注销窗口类：确认/取消瞬间先让用户屏幕恢复，
    /// 之后的裁剪不再挡屏（否则用户要盯着冻结画面等裁剪完成）。
    fn close_window(&mut self) {
        // SAFETY: 仅销毁本守卫创建的句柄；未创建（已取走）时是空操作。
        unsafe {
            if let Some(hwnd) = self.hwnd.take() {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            }
            if let Some(inst) = self.class.take() {
                let _ = UnregisterClassW(w!("FeatherOCR.SelectionOverlay"), Some(inst));
            }
        }
    }

    /// 释放仅绘制用的整屏资源（遮罩 + 合成缓冲，4K 下约 66 MB）。
    /// 覆盖窗口撤下后不再需要；裁剪只依赖冻结位图。
    fn release_paint(&mut self) {
        // SAFETY: 仅释放本守卫创建的句柄；先恢复 DC 的原位图再删除对象（GDI 规则）。
        unsafe {
            if let Some(p) = self.pen.take() {
                let _ = DeleteObject(p.into());
            }
            if let Some(hb) = self.handle_brush.take() {
                let _ = DeleteObject(hb.into());
            }
            if let Some(dc) = self.buf_dc.take() {
                if let Some(old) = self.old_buf.take() {
                    let _ = SelectObject(dc, old);
                }
                let _ = DeleteDC(dc);
            }
            if let Some(b) = self.buf.take() {
                let _ = DeleteObject(b.into());
            }
            if let Some(dc) = self.dim_dc.take() {
                if let Some(old) = self.old_dim.take() {
                    let _ = SelectObject(dc, old);
                }
                let _ = DeleteDC(dc);
            }
            if let Some(b) = self.dim_bitmap.take() {
                let _ = DeleteObject(b.into());
            }
        }
    }

    /// 释放冻结位图、其内存 DC 与屏幕 DC（4K 下约 33 MB）。
    /// 只能在 [`crop_frozen`] 完成之后调用——裁剪要从冻结位图取像素。
    fn release_frozen(&mut self) {
        // SAFETY: 仅释放本守卫创建的句柄；先恢复 DC 的原位图再删除对象（GDI 规则）。
        unsafe {
            if let Some(dc) = self.mem_dc.take() {
                if let Some(old) = self.old.take() {
                    let _ = SelectObject(dc, old);
                }
                let _ = DeleteDC(dc);
            }
            if let Some(b) = self.frozen.take() {
                let _ = DeleteObject(b.into());
            }
            if let Some(dc) = self.screen_dc.take() {
                let _ = DeleteDC(dc);
            }
        }
    }
}

impl Drop for SelectionGuard {
    fn drop(&mut self) {
        // 防御：正常路径状态已在闭包内取走；这里确保线程局部槽位一定清空，
        // 避免残留状态引用即将销毁的窗口。
        OVERLAY.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
        // 复用三个 release 方法（均幂等：句柄已取走则是空操作），释放逻辑只此一份。
        self.close_window();
        self.release_paint();
        self.release_frozen();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_rect_none_when_no_selection() {
        assert_eq!(dirty_rect(None, None, 8), None);
    }

    #[test]
    fn dirty_rect_expands_single_rect_by_margin() {
        let r = (10, 20, 30, 40);
        assert_eq!(dirty_rect(None, Some(r), 8), Some((2, 12, 38, 48)));
        assert_eq!(dirty_rect(Some(r), None, 8), Some((2, 12, 38, 48)));
    }

    #[test]
    fn dirty_rect_unions_last_and_now() {
        let last = (10, 10, 50, 50);
        let now = (20, 5, 80, 40);
        assert_eq!(dirty_rect(Some(last), Some(now), 0), Some((10, 5, 80, 50)));
        assert_eq!(dirty_rect(Some(last), Some(now), 8), Some((2, -3, 88, 58)));
    }

    #[test]
    fn union_rect_is_commutative() {
        let a = (0, 0, 10, 10);
        let b = (5, 5, 20, 15);
        assert_eq!(union_rect(a, b), union_rect(b, a));
        assert_eq!(union_rect(a, b), (0, 0, 20, 15));
    }

    #[test]
    fn intersect_rect_overlap_clips_to_common_area() {
        assert_eq!(intersect_rect((0, 0, 100, 100), (50, 60, 150, 200)), Some((50, 60, 100, 100)));
    }

    #[test]
    fn intersect_rect_disjoint_or_touching_is_none() {
        assert_eq!(intersect_rect((0, 0, 10, 10), (20, 20, 30, 30)), None);
        assert_eq!(intersect_rect((0, 0, 10, 10), (10, 0, 20, 10)), None);
    }

    #[test]
    fn dirty_margin_covers_handle_and_pen() {
        // 手柄从角点外扩 HANDLE_HALF，边框画笔向外再占 PEN_WIDTH/2。
        const { assert!(DIRTY_MARGIN >= HANDLE_HALF + PEN_WIDTH / 2) };
    }

    #[test]
    fn intersect_rect_clips_dirty_rect_to_client_area() {
        // 脏矩形外扩后可能越出客户区，需裁回 (0,0,w,h)。
        let dirty = dirty_rect(Some((0, 0, 10, 10)), None, 8).unwrap();
        assert_eq!(intersect_rect(dirty, (0, 0, 1920, 1080)), Some((0, 0, 18, 18)));
    }
}
