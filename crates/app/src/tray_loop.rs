//! 托盘阶段的消息泵：不创建任何 GUI（无 eframe、无 GL），常驻内存贴近裸引擎基线。
//!
//! tray-icon 与 muda 在构建线程（主线程）创建了隐藏窗口，托盘图标和菜单要工作，
//! 必须有人泵消息——这里就是那个泵。事件通过 channel 排空，10ms 轮询；
//! 需要弹结果窗口或退出时返回，由 main 切换阶段。

#![allow(unsafe_code)]

use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use tray_icon::TrayIcon;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use crate::state::Shared;

/// 消息泵退出原因。
pub enum TrayOutcome {
    /// 需要 GUI（识别完成 / 打开设置）。
    ShowWindow,
    /// 托盘菜单"退出"。
    Quit,
}

/// 泵消息直到需要弹窗或退出。每轮：泵 Win32 消息 → 排空各事件 channel。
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
        thread::sleep(Duration::from_millis(10));
    }
}
