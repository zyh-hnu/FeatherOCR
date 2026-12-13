//! 自动复位的唤醒事件：让后台线程立即唤醒阻塞在 `MsgWaitForMultipleObjectsEx` 上的消息循环。
//!
//! 选区覆盖层（`selection`）与托盘消息泵（app 的 `tray_loop`）原先各自实现了一套
//! `CreateEventW` / `SetEvent`，这里收敛为一个小类型，Win32 事件相关的 unsafe 只在此一处。

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::core::PCWSTR;

/// 惰性创建的匿名自动复位事件。可放进 `static`。
///
/// 事件置位后，下一次等待立即返回并自动复位，因此「先置位、后等待」不会丢唤醒。
/// 句柄值存为 `usize`（`HANDLE` 含裸指针、不是 `Sync`），随进程存活、永不关闭。
pub struct WakeEvent(OnceLock<usize>);

impl WakeEvent {
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }

    /// 事件句柄（首次调用时创建）；创建失败返回 `None`，调用方应退回兜底轮询。
    pub fn handle(&self) -> Option<HANDLE> {
        let raw = *self.0.get_or_init(|| {
            // SAFETY: 参数均合法——无安全属性、自动复位、初始无信号、匿名事件；
            // 句柄随进程存活且永不关闭。
            unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
                .map(|h| h.0 as usize)
                .unwrap_or(0)
        });
        (raw != 0).then_some(HANDLE(raw as *mut c_void))
    }

    /// 置位事件（可从任意线程调用）。返回是否成功；无事件或失败返回 `false`。
    pub fn set(&self) -> bool {
        let Some(handle) = self.handle() else { return false };
        // SAFETY: handle 是 `handle()` 创建且永不关闭的有效事件句柄，SetEvent 线程安全。
        unsafe { SetEvent(handle) }.is_ok()
    }
}

impl Default for WakeEvent {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::WaitForSingleObject;

    #[test]
    fn set_signals_once_then_auto_resets() {
        let ev = WakeEvent::new();
        let h = ev.handle().expect("创建事件");
        // SAFETY: h 是刚创建的有效事件句柄；超时 0 = 只查询状态。
        assert_ne!(unsafe { WaitForSingleObject(h, 0) }, WAIT_OBJECT_0, "初始应无信号");
        assert!(ev.set());
        assert_eq!(unsafe { WaitForSingleObject(h, 0) }, WAIT_OBJECT_0, "置位后应有信号");
        assert_ne!(unsafe { WaitForSingleObject(h, 0) }, WAIT_OBJECT_0, "自动复位后应无信号");
    }
}
