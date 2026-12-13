//! 托盘阶段的消息泵：不创建任何 GUI（无 eframe、无 GL），常驻内存贴近裸引擎基线。
//!
//! tray-icon 与 muda 在构建线程（主线程）创建了隐藏窗口，托盘图标和菜单要工作，
//! 必须有人泵消息——这里就是那个泵。消息泵是**事件驱动**的：空闲时阻塞在
//! `MsgWaitForMultipleObjectsEx` 上，零唤醒；只被两类来源唤醒：
//! 1. Win32 消息（托盘 / 菜单交互）；
//! 2. 后台线程（快捷键 / 选区 / OCR 工作线程）往 channel 发完事件后调用 [`wake`]。
//!
//! 唯一的定时唤醒是托盘气泡提示的过期恢复（见 `Controller::tooltip_timeout`）。
//! 需要弹结果窗口或退出时返回，由 main 切换阶段。

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use tray_icon::TrayIcon;
use windows::Win32::Foundation::{HANDLE, WAIT_FAILED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, QS_ALLINPUT, TranslateMessage,
};
use windows::core::PCWSTR;

use crate::state::Shared;

/// 消息泵退出原因。
pub enum TrayOutcome {
    /// 需要 GUI（识别完成 / 打开设置）。
    ShowWindow,
    /// 托盘菜单"退出"。
    Quit,
}

/// 没有唤醒事件（创建失败，极少见）时的兜底轮询间隔。
const FALLBACK_POLL_MS: u32 = 10;

/// 自动复位的唤醒事件，句柄值存为 usize 以便放进 static（0 = 创建失败）。
/// 句柄随进程存活、永不关闭。
static WAKE_EVENT: OnceLock<usize> = OnceLock::new();

fn wake_event() -> Option<HANDLE> {
    let raw = *WAKE_EVENT.get_or_init(|| {
        // SAFETY: 参数均合法——无安全属性、自动复位、初始无信号、匿名事件；
        // 返回的句柄只在本模块使用，进程生命周期内不关闭。
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map(|h| h.0 as usize)
            .unwrap_or(0)
    });
    (raw != 0).then_some(HANDLE(raw as *mut c_void))
}

/// 唤醒托盘消息泵：后台线程往 channel 发完事件后调用。
/// 事件是自动复位的：消息泵不在等待时置位，下一次等待会立即返回，不会丢唤醒。
/// GUI 阶段同时通知已登记的 egui 窗口重绘（见 [`set_gui_context`]），界面不必再定时轮询。
pub fn wake() {
    if let Some(handle) = wake_event() {
        // SAFETY: handle 是 wake_event 创建且永不关闭的有效事件句柄；
        // SetEvent 可从任意线程调用。
        let _ = unsafe { SetEvent(handle) };
    }
    if let Some(ctx) = GUI_CTX.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        // egui::Context 可跨线程调用 request_repaint：窗口静置时 UI 线程在事件循环里休眠，
        // 这里把它唤醒去排空 channel（快捷键 / 选区 / 识别结果 / 更新状态）。
        ctx.request_repaint();
    }
}

/// GUI 阶段登记的 egui 上下文：`wake()` 据此主动请求重绘。
static GUI_CTX: Mutex<Option<egui::Context>> = Mutex::new(None);

/// 登记（`Some`）或注销（`None`）GUI 窗口的 egui 上下文。窗口创建时登记，销毁后必须注销。
pub fn set_gui_context(ctx: Option<egui::Context>) {
    *GUI_CTX.lock().unwrap_or_else(|e| e.into_inner()) = ctx;
}

/// 待处理的工作集修剪请求（预热卸载 / 空闲卸载后置位，托盘阶段空闲时执行）。
static TRIM_REQUEST: AtomicBool = AtomicBool::new(false);

/// 请求在托盘阶段进入等待前修剪工作集，并唤醒消息泵。
/// 模型加载→卸载后，ORT/模型触碰过的页仍计入工作集（实测预热后托盘常驻
/// 38 MB 工作集 / 16.5 MB 私有工作集，外部修剪后 0.1 MB）。只在托盘阶段执行，
/// GUI 阶段置位的请求留到回托盘时处理，避免窗口打开时引发缺页卡顿。
pub fn request_trim() {
    TRIM_REQUEST.store(true, Ordering::Release);
    wake();
}

/// 阻塞等待工作：唤醒事件置位、Win32 消息到达或超时（`None` = 无限等待）。
fn wait_for_work(timeout: Option<Duration>) {
    let event = wake_event();
    let handles = event.map(|h| [h]);
    let mut timeout_ms = match timeout {
        // +1 向上取整，避免提前醒来后空转一轮
        Some(d) => u32::try_from(d.as_millis().saturating_add(1)).unwrap_or(u32::MAX - 1),
        None => u32::MAX, // INFINITE
    };
    if event.is_none() {
        timeout_ms = timeout_ms.min(FALLBACK_POLL_MS);
    }
    // SAFETY: handles 指向的事件句柄有效（见 wake_event）；MWMO_INPUTAVAILABLE
    // 保证等待前已在队列里的消息也会立即返回，不会因先 Peek 后 Wait 丢唤醒。
    let result = unsafe {
        MsgWaitForMultipleObjectsEx(
            handles.as_ref().map(|h| h.as_slice()),
            timeout_ms,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        )
    };
    if result == WAIT_FAILED {
        // 防御：等待本身失败时退回短睡眠，避免忙转
        thread::sleep(Duration::from_millis(u64::from(FALLBACK_POLL_MS)));
    }
}

/// 泵消息直到需要弹窗或退出。每轮：泵 Win32 消息 → 排空各事件 channel → 阻塞等待。
pub fn run(ctrl: &Shared, tray: &Mutex<Option<TrayIcon>>) -> TrayOutcome {
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg 在本函数栈上；PeekMessage/Translate/Dispatch 是标准消息泵用法，
        // 托盘与菜单窗口均为本线程创建（tray-icon / muda 要求）。
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        ctrl.drain_hotkey();
        ctrl.drain_worker();
        ctrl.drain_ctrl();
        ctrl.poll_menus();
        if ctrl.take_tray_request()
            && let Err(err) = ctrl.build_tray(tray)
        {
            tracing::warn!("重建托盘失败：{err}");
        }
        ctrl.refresh_tooltip(tray);
        if ctrl.take_quit() {
            return TrayOutcome::Quit;
        }
        if ctrl.take_window_request() {
            return TrayOutcome::ShowWindow;
        }
        if TRIM_REQUEST.swap(false, Ordering::AcqRel) {
            crate::trim_working_set();
        }
        wait_for_work(ctrl.tooltip_timeout());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn wake_requests_repaint_of_registered_gui_context() {
        let ctx = egui::Context::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        ctx.set_request_repaint_callback(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
        });
        set_gui_context(Some(ctx));
        wake();
        set_gui_context(None);
        assert!(calls.load(Ordering::SeqCst) >= 1, "wake 应触发已登记窗口的重绘请求");
        let before = calls.load(Ordering::SeqCst);
        wake();
        assert_eq!(calls.load(Ordering::SeqCst), before, "注销后不应再请求重绘");
    }
}
