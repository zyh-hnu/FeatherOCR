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
use std::ffi::c_void;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{
    COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_FAILED, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACKNESS, BeginPaint, BitBlt, CAPTUREBLT,
    CreateCompatibleBitmap, CreateCompatibleDC, CreateDCW, CreatePen, CreateSolidBrush,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, GetDIBits, GetStockObject, HBITMAP, HBRUSH,
    HDC, HGDIOBJ, HPEN, InvalidateRect, NULL_BRUSH, PAINTSTRUCT, PATCOPY, PatBlt, Rectangle,
    SRCAND, SRCCOPY, ScreenToClient, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_ESCAPE, VK_LBUTTON, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, IDC_CROSS, LoadCursorW, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostQuitMessage, QS_ALLINPUT,
    RegisterClassExW, SW_SHOW, SetCursor, SetForegroundWindow, ShowWindow, TranslateMessage,
    UnregisterClassW, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::{
    CaptureOptions, Frame,
    monitor::{list_monitors, virtual_desktop_rect},
};

const MIN_SELECT: i32 = 4;
/// 脏矩形最大合成条带高度：即使全屏拖选，合成缓冲也封顶在 `width × 512`（4K 下 ≤ 7.5 MB），
/// 常规选区（高度 ≤ 512）一次合成完毕，无条带开销；未开始框选时不分配缓冲。
const MAX_BAND_H: i32 = 512;
/// 选区循环处于拖拽态时 `GetAsyncKeyState` 兜底轮询周期（ms）。
const DRAG_POLL_MS: u32 = 8;
/// 选区失去前台焦点（如启动抢焦点失败或 Alt+Tab 切走）时的兜底轮询周期（ms）：刚失焦时最密。
const UNFOCUSED_POLL_MS: u32 = 30;
/// 失焦超过 [`UNFOCUSED_MID_AFTER`] 后的轮询周期（ms）。
const UNFOCUSED_MID_POLL_MS: u32 = 100;
/// 失焦超过 [`UNFOCUSED_IDLE_AFTER`] 后的轮询周期（ms）：用户多半已离开，只做低频兜底。
const UNFOCUSED_IDLE_POLL_MS: u32 = 250;
const UNFOCUSED_MID_AFTER: Duration = Duration::from_secs(2);
const UNFOCUSED_IDLE_AFTER: Duration = Duration::from_secs(10);
/// 持续失焦（且没在拖拽）超过该时长就自动取消选区，避免热键后切走/挂机让覆盖层与冻结位图一直占着。
const UNFOCUSED_CANCEL_AFTER: Duration = Duration::from_secs(60);

/// 单个显示器的冻结表面句柄（非拥有：实际资源由 `SelectionGuard` 持有并释放）。
#[derive(Clone, Copy)]
struct MonitorHandle {
    /// 覆盖层客户区坐标（相对于虚拟桌面左上角 `(vx, vy)`）的显示器矩形。
    rect: Rc,
    mem_dc: HDC,
    dim_dc: HDC,
}

/// 脏矩形按需合成缓冲：仅在有选区绘制时懒创建，按 `aligned_buf_size` 对齐扩容并跨帧复用。
struct PaintBuffer {
    dc: HDC,
    bmp: Option<HBITMAP>,
    old: Option<HGDIOBJ>,
    w: i32,
    h: i32,
}

impl PaintBuffer {
    fn new(ref_dc: HDC) -> Option<Self> {
        // SAFETY: ref_dc 是当前有效的窗口 DC；创建后的内存 DC 由本结构 Drop 释放。
        let dc = unsafe { CreateCompatibleDC(Some(ref_dc)) };
        (!dc.is_invalid()).then_some(Self { dc, bmp: None, old: None, w: 0, h: 0 })
    }

    /// 确保合成缓冲至少能容纳 `need_w × need_h`；不足时按 64px 对齐扩容（封顶 `max_w × max_h`）。
    fn ensure(&mut self, ref_dc: HDC, need_w: i32, need_h: i32, max_w: i32, max_h: i32) -> bool {
        if self.bmp.is_some() && self.w >= need_w && self.h >= need_h {
            return true;
        }
        let (target_w, target_h) = aligned_buf_size(need_w, need_h, self.w, self.h, max_w, max_h);
        // SAFETY: ref_dc 为窗口 DC（非刚新建的 1bpp 内存 DC），生成的位图与屏幕色深一致。
        let bmp = unsafe { CreateCompatibleBitmap(ref_dc, target_w, target_h) };
        if bmp.is_invalid() {
            return false;
        }
        // SAFETY: self.dc 有效；首次选入时记录默认 1x1 位图，后续替换后立即删除旧位图。
        unsafe {
            let prev = SelectObject(self.dc, bmp.into());
            if self.old.is_none() {
                self.old = Some(prev);
            }
            if let Some(old_bmp) = self.bmp.replace(bmp) {
                let _ = DeleteObject(old_bmp.into());
            }
        }
        self.w = target_w;
        self.h = target_h;
        true
    }
}

impl Drop for PaintBuffer {
    fn drop(&mut self) {
        // SAFETY: 仅释放本结构创建的 GDI 对象；遵循先恢复 DC 原位图再删除的 GDI 规则。
        unsafe {
            if let Some(old) = self.old.take() {
                let _ = SelectObject(self.dc, old);
            }
            if let Some(bmp) = self.bmp.take() {
                let _ = DeleteObject(bmp.into());
            }
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

struct Overlay {
    hwnd: HWND,
    /// 各显示器的冻结/压暗表面（单屏 1 个；多屏各自按真实分辨率分配，跳过外接空白死区）。
    surfaces: Vec<MonitorHandle>,
    /// 单个表面是否完整覆盖整个覆盖层客户区（真则无需预先填黑死区）。
    covers_full: bool,
    /// 按需脏矩形双缓冲（未开始框选时不创建，确认/取消即释放）。
    paint_buf: Option<PaintBuffer>,
    /// 窗口客户区宽高 = 虚拟桌面宽高（物理像素）。
    width: i32,
    height: i32,
    start: Option<(i32, i32)>,
    current: (i32, i32),
    /// 物理鼠标左键拖拽进行中（区别于调试钩子的静态选区，也用于捕获 WM_LBUTTONUP 丢失）。
    dragging_mouse: bool,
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

/// 自动复位的唤醒事件：用于跨线程调试钩子立即唤醒处于 `MsgWaitForMultipleObjectsEx` 阻塞中的选区循环。
/// 句柄随进程存活、永不关闭（0 = 创建失败）。
static WAKE_EVENT: OnceLock<usize> = OnceLock::new();

fn wake_event() -> Option<HANDLE> {
    let raw = *WAKE_EVENT.get_or_init(|| {
        // SAFETY: 匿名自动复位事件，参数合法；句柄随进程存活且永不关闭。
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map(|h| h.0 as usize)
            .unwrap_or(0)
    });
    (raw != 0).then_some(HANDLE(raw as *mut c_void))
}

fn wake() {
    if let Some(handle) = wake_event() {
        // SAFETY: handle 为 wake_event 创建的进程级有效事件句柄，SetEvent 线程安全。
        let _ = unsafe { SetEvent(handle) };
    }
}

/// 调试用：预置一个选区矩形（客户区坐标），下一轮消息循环生效并重绘。
/// 供 `cargo run -p featherocr-capture --example select -- --demo` 可视化验证。
pub fn debug_set_selection(rect: (i32, i32, i32, i32)) {
    *PENDING_SELECTION.lock().unwrap_or_else(|e| e.into_inner()) = Some(rect);
    wake();
}

/// 调试用：把当前选区标记为确认（等效于用户松开鼠标），capture_selection 随即返回。
pub fn debug_confirm() {
    PENDING_CONFIRM.store(true, std::sync::atomic::Ordering::SeqCst);
    wake();
}

/// 选区循环的等待策略。
///
/// - 空闲且持有前台焦点时无限期阻塞（0 Hz 唤醒）；
/// - 拖拽中或失去前台焦点时才限时唤醒并做 `GetAsyncKeyState` 兜底，防止远程桌面/焦点被抢/丢失 `WM_LBUTTONUP` 时卡死；
/// - 失焦轮询随失焦时长逐级退避（30 → 100 → 250 ms），持续失焦超过 60 s 自动取消选区。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WaitPolicy {
    poll_keys: bool,
    timeout_ms: Option<u32>,
}

/// `unfocused_for`：已连续失焦（且未拖拽）的时长；`None` 表示持有焦点或正在拖拽。
fn wait_policy(dragging: bool, unfocused_for: Option<Duration>) -> WaitPolicy {
    if dragging {
        return WaitPolicy { poll_keys: true, timeout_ms: Some(DRAG_POLL_MS) };
    }
    match unfocused_for {
        Some(d) => WaitPolicy { poll_keys: true, timeout_ms: Some(unfocused_poll_ms(d)) },
        None => WaitPolicy { poll_keys: false, timeout_ms: None },
    }
}

/// 失焦轮询周期：刚失焦时密（用户可能马上切回），越久越疏。
fn unfocused_poll_ms(unfocused_for: Duration) -> u32 {
    if unfocused_for < UNFOCUSED_MID_AFTER {
        UNFOCUSED_POLL_MS
    } else if unfocused_for < UNFOCUSED_IDLE_AFTER {
        UNFOCUSED_MID_POLL_MS
    } else {
        UNFOCUSED_IDLE_POLL_MS
    }
}

/// 更新「连续失焦起点」并返回已失焦时长。`active`（持有焦点或正在拖拽）时清零返回 `None`。
fn track_unfocused(since: &mut Option<Instant>, active: bool, now: Instant) -> Option<Duration> {
    if active {
        *since = None;
        return None;
    }
    let start = *since.get_or_insert(now);
    Some(now.saturating_duration_since(start))
}

/// 持续失焦是否已久到应自动取消选区。
fn should_cancel_unfocused(unfocused_for: Option<Duration>) -> bool {
    unfocused_for.is_some_and(|d| d >= UNFOCUSED_CANCEL_AFTER)
}

fn wait_for_input(timeout_ms: Option<u32>) {
    let event = wake_event();
    let handles = event.map(|h| [h]);
    let mut wait_ms = timeout_ms.unwrap_or(u32::MAX);
    if event.is_none() && wait_ms == u32::MAX {
        wait_ms = UNFOCUSED_POLL_MS;
    }
    // SAFETY: handles 指向的匿名事件句柄有效且永不关闭；MWMO_INPUTAVAILABLE 保证队列中已存在的
    // 输入或 WM_PAINT 消息会立刻返回，不会因先 PeekMessageW 后 Wait 丢失唤醒。
    let ret = unsafe {
        MsgWaitForMultipleObjectsEx(
            handles.as_ref().map(|h| h.as_slice()),
            wait_ms,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        )
    };
    if ret == WAIT_FAILED {
        thread::sleep(Duration::from_millis(u64::from(DRAG_POLL_MS)));
    }
}

/// 计算 64px 对齐的脏矩形合成缓冲尺寸（单调不缩、封顶 `max_w × max_h`）。
fn aligned_buf_size(
    need_w: i32,
    need_h: i32,
    cur_w: i32,
    cur_h: i32,
    max_w: i32,
    max_h: i32,
) -> (i32, i32) {
    let w = (need_w.saturating_add(63) & !63).max(cur_w).min(max_w).max(1);
    let h = (need_h.saturating_add(63) & !63).max(cur_h).min(max_h).max(1);
    (w, h)
}

/// 把显示器虚拟桌面矩形转换并裁剪到覆盖层客户区坐标；结果为空时退回整块覆盖层。
fn monitor_client_rects(monitors: &[Rc], vx: i32, vy: i32, width: i32, height: i32) -> Vec<Rc> {
    let desktop = (0, 0, width, height);
    let rects: Vec<Rc> = monitors
        .iter()
        .filter_map(|&(l, t, r, b)| intersect_rect((l - vx, t - vy, r - vx, b - vy), desktop))
        .collect();
    if rects.is_empty() { vec![desktop] } else { rects }
}

fn covers_full_desktop(rects: &[Rc], width: i32, height: i32) -> bool {
    rects.len() == 1 && rects[0] == (0, 0, width, height)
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

/// 按需创建或扩展脏矩形双缓冲，失败时返回 `None`（调用方降级直绘压暗底图，不阻断 `EndPaint`）。
///
/// SAFETY: 调用方必须保证 `ref_dc` 为有效的窗口 DC（或已选入彩色位图的内存 DC）。
unsafe fn ensure_paint_buf(state: &mut Overlay, ref_dc: HDC, pw: i32, ph: i32) -> Option<HDC> {
    let buf = state.paint_buf.get_or_insert_with(|| PaintBuffer {
        dc: HDC::default(),
        bmp: None,
        old: None,
        w: 0,
        h: 0,
    });
    if buf.dc.is_invalid() {
        let Some(created) = PaintBuffer::new(ref_dc) else {
            state.paint_buf = None;
            return None;
        };
        *buf = created;
    }
    let need_h = ph.min(MAX_BAND_H);
    let max_h = state.height.min(MAX_BAND_H);
    if !buf.ensure(ref_dc, pw, need_h, state.width, max_h) {
        return None;
    }
    Some(buf.dc)
}

/// 无选区时直接把各显示器压暗底图复制上屏（单次 BitBlt，不分配任何中间合成缓冲）。
///
/// SAFETY: 调用方已进入 `BeginPaint` 且保证 `hdc` 与 `state.surfaces` 中的 `dim_dc` 均有效。
unsafe fn paint_dim_direct(state: &Overlay, hdc: HDC, paint: Rc) {
    let (px, py, pr, pb) = paint;
    // SAFETY: 调用方已进入 BeginPaint 且保证 surfaces 中的 dim_dc 均有效。
    unsafe {
        if !state.covers_full {
            let _ = PatBlt(hdc, px, py, pr - px, pb - py, BLACKNESS);
        }
        for s in &state.surfaces {
            if let Some((il, it, ir, ib)) = intersect_rect(s.rect, paint) {
                let _ = BitBlt(
                    hdc,
                    il,
                    it,
                    ir - il,
                    ib - it,
                    Some(s.dim_dc),
                    il - s.rect.0,
                    it - s.rect.1,
                    SRCCOPY,
                );
            }
        }
    }
}

/// 有选区时在按需条带缓冲内合成「压暗底图 → 选区亮图 → 边框与手柄」，再一次 BitBlt 上屏。
///
/// SAFETY: 调用方已进入 `BeginPaint` 且保证 `hdc` 与 `state.surfaces` 中的 `mem_dc`/`dim_dc` 均有效。
unsafe fn paint_with_selection(state: &mut Overlay, hdc: HDC, paint: Rc, start: (i32, i32)) {
    let (px, py, pr, pb) = paint;
    let pw = pr - px;
    let ph = pb - py;
    // SAFETY: hdc 为 BeginPaint 返回的有效窗口 DC；surfaces 中的 dim_dc/mem_dc 有效。
    let Some(b) = (unsafe { ensure_paint_buf(state, hdc, pw, ph) }) else {
        unsafe { paint_dim_direct(state, hdc, paint) };
        return;
    };
    let (l, t, r, bt) = normalized(start, state.current);
    let sw = (r - l).max(1);
    let sh = (bt - t).max(1);

    // SAFETY: b 对应的位图尺寸至少为 pw × ph.min(MAX_BAND_H)，每次条带绘制严格落在该范围内。
    unsafe {
        let mut by0 = py;
        while by0 < pb {
            let by1 = (by0 + MAX_BAND_H).min(pb);
            let bh = by1 - by0;
            let band = (px, by0, pr, by1);

            if !state.covers_full {
                let _ = PatBlt(b, 0, 0, pw, bh, BLACKNESS);
            }
            // 1) 预合成压暗底图
            for s in &state.surfaces {
                if let Some((il, it, ir, ib)) = intersect_rect(s.rect, band) {
                    let _ = BitBlt(
                        b,
                        il - px,
                        it - by0,
                        ir - il,
                        ib - it,
                        Some(s.dim_dc),
                        il - s.rect.0,
                        it - s.rect.1,
                        SRCCOPY,
                    );
                }
            }
            // 2) 选区内复原为原始亮度（选区内亮、选区外暗的关键）
            if let Some(sel_band) = intersect_rect((l, t, l + sw, t + sh), band) {
                for s in &state.surfaces {
                    if let Some((il, it, ir, ib)) = intersect_rect(s.rect, sel_band) {
                        let _ = BitBlt(
                            b,
                            il - px,
                            it - by0,
                            ir - il,
                            ib - it,
                            Some(s.mem_dc),
                            il - s.rect.0,
                            it - s.rect.1,
                            SRCCOPY,
                        );
                    }
                }
            }
            // 3) 边框：**空画刷**（GDI Rectangle 会用当前画刷填充矩形内部，
            //    默认白刷子会把选区内容整个涂掉）+ 2px 羽毛蓝边框。
            let old_brush = SelectObject(b, state.null_brush);
            let old_pen = SelectObject(b, state.pen.into());
            let _ = Rectangle(b, l - px, t - by0, r - px, bt - by0);
            // 4) 四角手柄：与边框同色的小方块；选区太小时不画，避免糊成一团
            //    （手柄只画在条带合成缓冲上，不进识别用的冻结位图）。
            if sw >= 24 && sh >= 24 {
                let prev_brush = SelectObject(b, state.handle_brush.into());
                const H: i32 = HANDLE_HALF;
                for (cx, cy) in [(l, t), (r, t), (l, bt), (r, bt)] {
                    let _ = Rectangle(b, cx - px - H, cy - by0 - H, cx - px + H, cy - by0 + H);
                }
                SelectObject(b, prev_brush);
            }
            SelectObject(b, old_pen);
            SelectObject(b, old_brush);

            // 5) 当前条带上屏
            let _ = BitBlt(hdc, px, by0, pw, bh, Some(b), 0, 0, SRCCOPY);
            by0 = by1;
        }
    }
}

/// 合成脏矩形并上屏。无选区时直接上屏压暗底图；有选区时按需条带双缓冲合成，屏幕上永远看不到中间态。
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
            let rc = ps.rcPaint;
            // 只重绘脏矩形（与客户区求交），其余区域保持上一帧内容。
            if let Some(paint) = intersect_rect(
                (rc.left, rc.top, rc.right, rc.bottom),
                (0, 0, state.width, state.height),
            ) {
                if let Some(start) = state.start {
                    paint_with_selection(state, hdc, paint, start);
                } else {
                    paint_dim_direct(state, hdc, paint);
                }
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
                    state.dragging_mouse = true;
                    // SAFETY: hwnd 是本窗口过程收到的有效窗口句柄，且在窗口所属线程的消息回调内调用。
                    unsafe { SetCapture(hwnd) };
                }
            });
            invalidate();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            // 未按下左键（或仅展示静态演示选区）时不重绘；物理拖拽中才更新角点并失效脏矩形。
            let dragging = OVERLAY.with(|cell| {
                cell.borrow_mut().as_mut().is_some_and(|state| {
                    let p = cursor(hwnd);
                    if state.dragging_mouse {
                        state.current = p;
                        true
                    } else {
                        if state.start.is_none() {
                            state.current = p;
                        }
                        false
                    }
                })
            });
            if dragging {
                invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            OVERLAY.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.dragging_mouse = false;
                    if let Some(start) = state.start {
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

/// 从各显示器冻结位图里取出选区像素，返回 BGRA8 帧。rect 为覆盖层客户区坐标（与冻结表面 1:1）。
fn crop_frozen(
    surfaces: &[MonitorHandle],
    covers_full: bool,
    rect: (i32, i32, i32, i32),
) -> Result<Frame> {
    let (l, t, r, b) = rect;
    let width = (r - l).max(1);
    let height = (b - t).max(1);
    let ref_dc = surfaces.first().map(|s| s.mem_dc).context("没有可用的显示器表面")?;

    // 把选区从冻结位图 BitBlt 到一块"选区大小"的小位图，再 GetDIBits 只读这块小图
    // ——与 grab_region 完全相同的、被其单元测试反复验证的用法（StartScan=0、整幅
    // 行数、负高度 top-down）。此前"整幅冻结画面读回内存再裁剪"的做法要为几百像素
    // 的小选区分配并扫描整块屏幕（4K 约 33 MB）；现在分配与读取都只剩选区本身。
    // 仍不可用 GetDIBits 的 StartScan 直接从冻结位图中间行读：该参数对 top-down DIB
    // 的行序语义与预期不符，会读到错误位置的行（表现为"选区内容识别不出来"）。
    // SAFETY: 本函数创建的 DC/位图在所有路径（含出错）上都先恢复原位图再删除；
    // surfaces 中的 mem_dc 由调用方保证在裁剪期间存活。
    unsafe {
        let sel_dc = CreateCompatibleDC(Some(ref_dc));
        let sel_bmp = CreateCompatibleBitmap(ref_dc, width, height);
        if sel_dc.is_invalid() || sel_bmp.is_invalid() {
            let _ = DeleteObject(sel_bmp.into());
            let _ = DeleteDC(sel_dc);
            bail!("创建选区位图失败");
        }
        let old = SelectObject(sel_dc, sel_bmp.into());
        if !covers_full {
            let _ = PatBlt(sel_dc, 0, 0, width, height, BLACKNESS);
        }
        let mut blt_ok = true;
        for s in surfaces {
            if let Some((il, it, ir, ib)) = intersect_rect(rect, s.rect)
                && BitBlt(
                    sel_dc,
                    il - l,
                    it - t,
                    ir - il,
                    ib - it,
                    Some(s.mem_dc),
                    il - s.rect.0,
                    it - s.rect.1,
                    SRCCOPY,
                )
                .is_err()
            {
                blt_ok = false;
                break;
            }
        }

        let result: Result<Frame> = if !blt_ok {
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
    let raw_monitors: Vec<Rc> =
        list_monitors().map(|v| v.into_iter().map(|m| m.rect).collect()).unwrap_or_default();
    let client_rects = monitor_client_rects(&raw_monitors, vx, vy, width, height);
    let covers_full = covers_full_desktop(&client_rects, width, height);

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

            // CAPTUREBLT：连分层窗口（悬浮 UI / 下拉菜单）一起截入；
            // 代价是可能拍到光标、个别驱动会闪，故默认不加。
            let rop = if opts.layered { SRCCOPY | CAPTUREBLT } else { SRCCOPY };
            for rect in client_rects {
                let surface = MonitorSurface::create(screen_dc, vx, vy, rect, rop)?;
                res.surfaces.push(surface);
            }
            let handles: Vec<MonitorHandle> =
                res.surfaces.iter().map(MonitorSurface::handle).collect();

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
                    surfaces: handles,
                    covers_full,
                    paint_buf: None,
                    width,
                    height,
                    start: None,
                    current: (0, 0),
                    dragging_mouse: false,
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
            // 连续失焦的起点（持有焦点或拖拽中为 None）
            let mut unfocused_since: Option<Instant> = None;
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

                // 仅在失去前台焦点或拖拽中用 GetAsyncKeyState 兜底（远程桌面/焦点被抢/丢失松手消息）；
                // 正常持有焦点且未拖拽时跳过轮询，由 MsgWaitForMultipleObjectsEx 无限期休眠。
                let focused = GetForegroundWindow() == hwnd;
                let dragging =
                    OVERLAY.with(|cell| cell.borrow().as_ref().is_some_and(|s| s.dragging_mouse));
                let unfocused_for =
                    track_unfocused(&mut unfocused_since, focused || dragging, Instant::now());
                if wait_policy(dragging, unfocused_for).poll_keys {
                    let esc = (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0;
                    let enter = (GetAsyncKeyState(VK_RETURN.0 as i32) as u16 & 0x8000) != 0;
                    let lbutton = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
                    let mut need_invalidate = false;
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
                                state.dragging_mouse = true;
                                SetCapture(state.hwnd);
                                need_invalidate = true;
                            } else if lbutton && state.dragging_mouse {
                                let p = cursor(state.hwnd);
                                if p != state.current {
                                    state.current = p;
                                    need_invalidate = true;
                                }
                            }
                            if !lbutton && (prev_lbutton || state.dragging_mouse) {
                                state.dragging_mouse = false;
                                if let Some(start) = state.start {
                                    state.current = cursor(state.hwnd);
                                    ReleaseCapture().ok();
                                    let (l, t, r, b) = normalized(start, state.current);
                                    if r - l >= MIN_SELECT && b - t >= MIN_SELECT {
                                        state.done = true;
                                    } else {
                                        state.start = None;
                                    }
                                    need_invalidate = true;
                                }
                            }
                        }
                    });
                    if need_invalidate {
                        invalidate();
                    }
                    prev_esc = esc;
                    prev_enter = enter;
                    prev_lbutton = lbutton;
                } else {
                    prev_esc = false;
                    prev_enter = false;
                    prev_lbutton = false;
                }

                // 调试钩子：预置选区（examples/select --demo 可视化验证渲染）
                if let Some((l, t, r, b)) =
                    PENDING_SELECTION.lock().unwrap_or_else(|e| e.into_inner()).take()
                {
                    OVERLAY.with(|cell| {
                        if let Some(state) = cell.borrow_mut().as_mut() {
                            state.start = Some((l, t));
                            state.current = (r, b);
                            state.dragging_mouse = false;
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

                let (done, cancelled, dragging_now) = OVERLAY.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .map(|s| (s.done, s.cancelled, s.dragging_mouse))
                        .unwrap_or((false, false, false))
                });
                if done || cancelled {
                    break;
                }
                let focused_now = GetForegroundWindow() == hwnd;
                let unfocused_for = track_unfocused(
                    &mut unfocused_since,
                    focused_now || dragging_now,
                    Instant::now(),
                );
                if should_cancel_unfocused(unfocused_for) {
                    // 长时间失焦（切走/挂机）：当作取消。done 仍为 false，下方收尾按取消处理。
                    OVERLAY.with(|cell| {
                        if let Some(state) = cell.borrow_mut().as_mut() {
                            state.cancelled = true;
                        }
                    });
                    break;
                }
                wait_for_input(wait_policy(dragging_now, unfocused_for).timeout_ms);
            }

            let result = OVERLAY.with(|cell| {
                let mut state = cell.borrow_mut().take()?;
                // 合成缓冲只在绘制阶段使用，确认/取消后立刻释放。
                state.paint_buf.take();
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
            });

            // 确认/取消的第一时间就撤下覆盖窗口、释放仅绘制用的资源
            // （压暗表面与画笔等，4K 下约 33 MB）：用户的屏幕立刻恢复真实桌面，
            // 不必盯着冻结画面等裁剪完成；裁剪期间进程只多持有一份冻结位图。
            res.close_window();
            res.release_paint();

            let frame = match result {
                Some((state, rect)) => {
                    let frame = crop_frozen(&state.surfaces, state.covers_full, rect)?;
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

/// 单个显示器的冻结表面及其压暗副本。RAII：任何中间失败或 Drop 均按 GDI 规则逆序释放。
#[derive(Default)]
struct MonitorSurface {
    rect: Rc,
    mem_dc: Option<HDC>,
    old_frozen: Option<HGDIOBJ>,
    frozen: Option<HBITMAP>,
    dim_dc: Option<HDC>,
    old_dim: Option<HGDIOBJ>,
    dim_bmp: Option<HBITMAP>,
}

impl MonitorSurface {
    /// 抓取单个显示器 `rect`（客户区坐标）并生成对应尺寸的压暗位图。
    ///
    /// SAFETY: 调用方必须保证 `screen_dc` 为有效的屏幕 DC，且坐标处于虚拟桌面范围内。
    unsafe fn create(
        screen_dc: HDC,
        vx: i32,
        vy: i32,
        rect: Rc,
        rop: windows::Win32::Graphics::Gdi::ROP_CODE,
    ) -> Result<Self> {
        let mw = (rect.2 - rect.0).max(1);
        let mh = (rect.3 - rect.1).max(1);
        let mut s = Self { rect, ..Default::default() };
        // SAFETY: 本函数内创建的 DC/位图全部先记入 `s`，出错或 Drop 时统一恢复并释放。
        unsafe {
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            let frozen = CreateCompatibleBitmap(screen_dc, mw, mh);
            if mem_dc.is_invalid() || frozen.is_invalid() {
                let _ = DeleteObject(frozen.into());
                let _ = DeleteDC(mem_dc);
                bail!("创建冻结画面失败");
            }
            s.mem_dc = Some(mem_dc);
            s.frozen = Some(frozen);
            s.old_frozen = Some(SelectObject(mem_dc, frozen.into()));
            if BitBlt(mem_dc, 0, 0, mw, mh, Some(screen_dc), vx + rect.0, vy + rect.1, rop).is_err()
            {
                bail!("冻结屏幕失败");
            }

            let dim_dc = CreateCompatibleDC(Some(screen_dc));
            let dim_bmp = CreateCompatibleBitmap(screen_dc, mw, mh);
            if dim_dc.is_invalid() || dim_bmp.is_invalid() {
                let _ = DeleteObject(dim_bmp.into());
                let _ = DeleteDC(dim_dc);
                bail!("创建遮罩位图失败");
            }
            s.dim_dc = Some(dim_dc);
            s.dim_bmp = Some(dim_bmp);
            s.old_dim = Some(SelectObject(dim_dc, dim_bmp.into()));
            if BitBlt(dim_dc, 0, 0, mw, mh, Some(mem_dc), 0, 0, SRCCOPY).is_err() {
                bail!("预合成压暗画面失败");
            }
            dim_in_place(dim_dc, screen_dc, mw, mh)?;
        }
        Ok(s)
    }

    fn handle(&self) -> MonitorHandle {
        MonitorHandle {
            rect: self.rect,
            mem_dc: self.mem_dc.expect("frozen mem_dc 应已初始化"),
            dim_dc: self.dim_dc.expect("dim_dc 应已初始化"),
        }
    }

    fn release_dim(&mut self) {
        // SAFETY: 仅释放本结构创建的句柄；先恢复 DC 原位图再删除对象（GDI 规则）。
        unsafe {
            if let Some(dc) = self.dim_dc.take() {
                if let Some(old) = self.old_dim.take() {
                    let _ = SelectObject(dc, old);
                }
                let _ = DeleteDC(dc);
            }
            if let Some(b) = self.dim_bmp.take() {
                let _ = DeleteObject(b.into());
            }
        }
    }

    fn release_frozen(&mut self) {
        // SAFETY: 仅释放本结构创建的句柄；先恢复 DC 原位图再删除对象（GDI 规则）。
        unsafe {
            if let Some(dc) = self.mem_dc.take() {
                if let Some(old) = self.old_frozen.take() {
                    let _ = SelectObject(dc, old);
                }
                let _ = DeleteDC(dc);
            }
            if let Some(b) = self.frozen.take() {
                let _ = DeleteObject(b.into());
            }
        }
    }
}

impl Drop for MonitorSurface {
    fn drop(&mut self) {
        self.release_dim();
        self.release_frozen();
    }
}

/// 选区期间持有的 Win32 资源。RAII：Drop 时逆序释放，任何退出路径（含 panic）都不泄漏。
#[derive(Default)]
struct SelectionGuard {
    screen_dc: Option<HDC>,
    surfaces: Vec<MonitorSurface>,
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

    /// 释放仅绘制用的资源（压暗位图、画笔、画刷）。
    /// 覆盖窗口撤下后不再需要；裁剪只依赖冻结位图。
    fn release_paint(&mut self) {
        // SAFETY: 仅释放本守卫创建的句柄。
        unsafe {
            if let Some(p) = self.pen.take() {
                let _ = DeleteObject(p.into());
            }
            if let Some(hb) = self.handle_brush.take() {
                let _ = DeleteObject(hb.into());
            }
        }
        for s in &mut self.surfaces {
            s.release_dim();
        }
    }

    /// 释放冻结位图、其内存 DC 与屏幕 DC（4K 下约 33 MB）。
    /// 只能在 [`crop_frozen`] 完成之后调用——裁剪要从冻结位图取像素。
    fn release_frozen(&mut self) {
        self.surfaces.clear();
        // SAFETY: 仅释放本守卫创建的屏幕 DC。
        unsafe {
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

    #[test]
    fn wait_policy_blocks_when_idle_and_focused() {
        assert_eq!(
            wait_policy(false, None),
            WaitPolicy { poll_keys: false, timeout_ms: None },
            "空闲且持有焦点时应无限阻塞、不轮询按键"
        );
        assert_eq!(
            wait_policy(true, None),
            WaitPolicy { poll_keys: true, timeout_ms: Some(DRAG_POLL_MS) },
            "拖拽中需高频兜底"
        );
        assert_eq!(
            wait_policy(false, Some(Duration::ZERO)),
            WaitPolicy { poll_keys: true, timeout_ms: Some(UNFOCUSED_POLL_MS) },
            "刚失去焦点时保留按键兜底"
        );
        assert_eq!(
            wait_policy(true, Some(Duration::from_secs(30))),
            WaitPolicy { poll_keys: true, timeout_ms: Some(DRAG_POLL_MS) },
            "拖拽且失焦优先按拖拽粒度兜底"
        );
    }

    #[test]
    fn unfocused_poll_backs_off_with_time() {
        assert_eq!(unfocused_poll_ms(Duration::ZERO), UNFOCUSED_POLL_MS);
        assert_eq!(unfocused_poll_ms(Duration::from_millis(1999)), UNFOCUSED_POLL_MS);
        assert_eq!(unfocused_poll_ms(Duration::from_secs(2)), UNFOCUSED_MID_POLL_MS);
        assert_eq!(unfocused_poll_ms(Duration::from_millis(9999)), UNFOCUSED_MID_POLL_MS);
        assert_eq!(unfocused_poll_ms(Duration::from_secs(10)), UNFOCUSED_IDLE_POLL_MS);
        assert_eq!(unfocused_poll_ms(Duration::from_secs(3600)), UNFOCUSED_IDLE_POLL_MS);
    }

    #[test]
    fn track_unfocused_counts_and_resets() {
        let t0 = Instant::now();
        let mut since = None;
        assert_eq!(track_unfocused(&mut since, true, t0), None, "持有焦点不计时");
        assert_eq!(
            track_unfocused(&mut since, false, t0),
            Some(Duration::ZERO),
            "首次失焦从 0 起算"
        );
        let later = t0 + Duration::from_secs(5);
        assert_eq!(track_unfocused(&mut since, false, later), Some(Duration::from_secs(5)));
        assert_eq!(track_unfocused(&mut since, true, later), None, "切回焦点或开始拖拽应清零");
        assert_eq!(
            track_unfocused(&mut since, false, later),
            Some(Duration::ZERO),
            "再次失焦重新计时"
        );
    }

    #[test]
    fn long_unfocus_cancels_selection() {
        assert!(!should_cancel_unfocused(None));
        assert!(!should_cancel_unfocused(Some(Duration::from_secs(59))));
        assert!(should_cancel_unfocused(Some(UNFOCUSED_CANCEL_AFTER)));
        assert!(should_cancel_unfocused(Some(Duration::from_secs(3600))));
    }

    #[test]
    fn aligned_buf_size_rounds_up_and_is_monotonic() {
        assert_eq!(aligned_buf_size(1, 1, 0, 0, 1920, 512), (64, 64));
        assert_eq!(aligned_buf_size(64, 64, 0, 0, 1920, 512), (64, 64));
        assert_eq!(aligned_buf_size(65, 130, 64, 64, 1920, 512), (128, 192));
        // 缩小请求不缩容，避免抖动重分配
        assert_eq!(aligned_buf_size(80, 90, 256, 320, 1920, 512), (256, 320));
        // 超过屏幕/条带上限时封顶
        assert_eq!(aligned_buf_size(1910, 500, 0, 0, 1920, 512), (1920, 512));
        assert_eq!(aligned_buf_size(1930, 600, 0, 0, 1920, 512), (1920, 512));
    }

    #[test]
    fn monitor_client_rects_handles_negative_origin_and_fallback() {
        // 负坐标副屏 + 不同高度主屏：转换为覆盖层客户区坐标，不覆盖死区
        let mons = [(-1920, 0, 0, 1080), (0, -360, 2560, 1080)];
        let rects = monitor_client_rects(&mons, -1920, -360, 4480, 1440);
        assert_eq!(rects, vec![(0, 360, 1920, 1440), (1920, 0, 4480, 1440)]);
        assert!(!covers_full_desktop(&rects, 4480, 1440));

        // 单屏应完整覆盖，跳过填黑
        let single = monitor_client_rects(&[(0, 0, 1920, 1080)], 0, 0, 1920, 1080);
        assert_eq!(single, vec![(0, 0, 1920, 1080)]);
        assert!(covers_full_desktop(&single, 1920, 1080));

        // 空/异常显示器列表回退整块桌面
        assert_eq!(monitor_client_rects(&[], 0, 0, 800, 600), vec![(0, 0, 800, 600)]);
    }
}
