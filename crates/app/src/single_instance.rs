//! 单实例保护：Win32 命名互斥体，进程退出自动释放。

#![allow(unsafe_code)]

use anyhow::Result;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex};
use windows::core::w;

pub struct Guard {
    handle: HANDLE,
}

pub fn acquire() -> Result<Guard> {
    // SAFETY: 只创建一个命名互斥体；句柄在 Guard 的 Drop 中关闭。
    unsafe {
        let handle = CreateMutexW(None, true, w!("Local\\FeatherOCR_SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = ReleaseMutex(handle);
            let _ = CloseHandle(handle);
            anyhow::bail!("已在运行");
        }
        Ok(Guard { handle })
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: handle 由本模块创建且只在此处关闭一次。
        unsafe {
            let _ = ReleaseMutex(self.handle);
            let _ = CloseHandle(self.handle);
        }
    }
}
