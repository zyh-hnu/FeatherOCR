//! 单实例保护 + 唤醒已有实例。
//!
//! - 命名互斥体保证只有一个常驻实例，进程退出自动释放；
//! - 命名事件用于「再次启动 → 唤醒已有实例」：已有实例的后台线程阻塞在
//!   `WaitForSingleObject(INFINITE)` 上（零唤醒），第二个进程置位事件后即退出。

#![allow(unsafe_code)]

use std::ffi::c_void;

use anyhow::Result;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, ReleaseMutex, SetEvent,
    WaitForSingleObject,
};
use windows::core::HSTRING;

const MUTEX_NAME: &str = r"Local\FeatherOCR_SingleInstance";
const WAKE_NAME: &str = r"Local\FeatherOCR_Wake";

pub struct Guard {
    mutex: HANDLE,
    /// 唤醒事件（创建失败时为 None：只是少了「唤醒已有实例」，不影响单实例）。
    wake: Option<HANDLE>,
}

/// 抢占单实例。`Ok(None)` 表示已有实例在运行。
pub fn acquire() -> Result<Option<Guard>> {
    acquire_named(MUTEX_NAME, WAKE_NAME)
}

/// 通知已有实例弹出窗口。返回 false 表示没找到唤醒事件（例如旧版本实例）。
pub fn notify_existing() -> bool {
    notify_named(WAKE_NAME)
}

fn acquire_named(mutex_name: &str, wake_name: &str) -> Result<Option<Guard>> {
    // SAFETY: 只创建命名互斥体与事件；句柄由 Guard 持有，在 Drop 中关闭。
    unsafe {
        let mutex = CreateMutexW(None, true, &HSTRING::from(mutex_name))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(mutex);
            return Ok(None);
        }
        let wake = CreateEventW(None, false, false, &HSTRING::from(wake_name)).ok();
        Ok(Some(Guard { mutex, wake }))
    }
}

fn notify_named(wake_name: &str) -> bool {
    // SAFETY: 打开已存在的命名事件并置位，用完立即关闭句柄。
    unsafe {
        match OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(wake_name)) {
            Ok(handle) => {
                let ok = SetEvent(handle).is_ok();
                let _ = CloseHandle(handle);
                ok
            }
            Err(_) => false,
        }
    }
}

/// 启动唤醒监听线程：每次有新进程置位事件就调用 `on_wake`。
/// 线程阻塞等待内核事件，空闲时零唤醒；Guard 释放（句柄关闭）后等待失败，线程自行退出。
pub fn spawn_wake_listener(guard: &Guard, on_wake: impl Fn() + Send + 'static) {
    let Some(handle) = guard.wake else { return };
    // HANDLE 含裸指针、不是 Send，按整数传进线程。
    let raw = handle.0 as usize;
    let _ = std::thread::Builder::new().name("featherocr-wake".into()).spawn(move || {
        let handle = HANDLE(raw as *mut c_void);
        loop {
            // SAFETY: handle 是 Guard 持有的有效事件句柄；若已被关闭，
            // 等待会返回失败（非 WAIT_OBJECT_0），随即退出循环。
            let result = unsafe { WaitForSingleObject(handle, INFINITE) };
            if result != WAIT_OBJECT_0 {
                break;
            }
            on_wake();
        }
    });
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: 句柄由本模块创建且只在此处关闭一次。
        unsafe {
            let _ = ReleaseMutex(self.mutex);
            let _ = CloseHandle(self.mutex);
            if let Some(wake) = self.wake {
                let _ = CloseHandle(wake);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn second_instance_is_rejected_and_wakes_first() {
        // 名字带 pid，避免与本机正在运行的真实实例冲突
        let pid = std::process::id();
        let mutex = format!(r"Local\FeatherOCR_Test_M_{pid}");
        let wake = format!(r"Local\FeatherOCR_Test_E_{pid}");
        let first = acquire_named(&mutex, &wake).unwrap().expect("第一个实例应抢到");
        assert!(acquire_named(&mutex, &wake).unwrap().is_none(), "第二个应被拒绝");

        let (tx, rx) = mpsc::channel();
        spawn_wake_listener(&first, move || {
            let _ = tx.send(());
        });
        assert!(notify_named(&wake));
        rx.recv_timeout(Duration::from_secs(3)).expect("监听线程应被唤醒");
    }

    #[test]
    fn notify_without_instance_fails() {
        let pid = std::process::id();
        assert!(!notify_named(&format!(r"Local\FeatherOCR_Test_Missing_{pid}")));
    }
}
