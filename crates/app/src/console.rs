//! release 构建使用 Windows 子系统（双击 exe / 开机自启不再带出 cmd 窗口）。
//!
//! 命令行用法（--ocr / --silent / --bench）仍需要往终端输出：这里附着到父进程的控制台，
//! 并在标准句柄为空时把它们接到 `CONOUT$`。从资源管理器或开机自启启动时没有父控制台，
//! 附着失败即静默跳过，不会出现任何窗口。

#![allow(unsafe_code)]

use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    SetStdHandle,
};
use windows::core::w;

/// 附着到父进程控制台（若有），让 stdout/stderr 在终端里可见。
pub fn attach_parent() {
    // SAFETY: 只调用控制台/句柄 API；CreateFileW 得到的句柄交给进程标准句柄持有，
    // 随进程退出释放；任何一步失败都直接跳过，不影响程序运行。
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        for id in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let missing = GetStdHandle(id).map_or(true, |h| h.is_invalid());
            if !missing {
                continue; // 已被重定向（管道/文件），保持原样
            }
            if let Ok(h) = CreateFileW(
                w!("CONOUT$"),
                GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) {
                let _ = SetStdHandle(id, h);
            }
        }
    }
}
