//! 显示器枚举：虚拟桌面坐标、DPI 缩放比、主副屏标记。
//!
//! 本模块是 capture crate 中少数允许 `unsafe` 的模块之一（见 lib.rs 顶部说明）。

#![allow(unsafe_code)]

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::BOOL;

/// 单个显示器的信息，坐标为虚拟桌面物理像素坐标系。
#[derive(Debug, Clone, Copy)]
pub struct MonitorInfo {
    /// 虚拟桌面坐标系下的显示器矩形（物理像素）：(left, top, right, bottom)。
    pub rect: (i32, i32, i32, i32),
    /// 是否为主显示器。
    pub is_primary: bool,
    /// DPI（96 = 100% 缩放）。
    pub dpi: u32,
}

/// 声明进程为 per-monitor-v2 DPI aware。必须在创建任何窗口 / 枚举显示器前，
/// 在进程启动早期调用一次，否则 Win32 坐标 API 可能返回按系统缩放比缩放后的
/// 逻辑坐标而非物理像素坐标，导致多显示器截图错位。
pub fn ensure_dpi_aware() -> anyhow::Result<()> {
    // SAFETY: 不接受调用方提供的指针，仅设置进程级标志；按 Win32 文档要求
    // 应在创建首个窗口前调用一次，此处作为 app 启动流程的第一步调用。
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            .map_err(|e| anyhow::anyhow!("SetProcessDpiAwarenessContext 失败: {e:?}"))
    }
}

/// 枚举所有显示器。
pub fn list_monitors() -> anyhow::Result<Vec<MonitorInfo>> {
    let mut result: Vec<MonitorInfo> = Vec::new();

    unsafe extern "system" fn callback(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        // SAFETY: lparam 携带的 Vec 指针来自本函数下方 EnumDisplayMonitors 调用，
        // 在枚举完成前该 Vec 一直存活于调用栈上。
        let monitors = unsafe { &mut *(lparam.0 as *mut Vec<MonitorInfo>) };
        let mut info =
            MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: hmonitor 由系统枚举传入且有效；info.cbSize 已正确设置。
        let ok = unsafe { GetMonitorInfoW(hmonitor, &mut info) };
        if ok.as_bool() {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            // SAFETY: hmonitor 有效；dpi_x/dpi_y 为本函数内的局部可写变量。
            let _ =
                unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
            monitors.push(MonitorInfo {
                rect: (
                    info.rcMonitor.left,
                    info.rcMonitor.top,
                    info.rcMonitor.right,
                    info.rcMonitor.bottom,
                ),
                is_primary: (info.dwFlags & MONITORINFOF_PRIMARY) != 0,
                dpi: dpi_x,
            });
        }
        BOOL(1)
    }

    let ptr: *mut Vec<MonitorInfo> = &mut result;
    // SAFETY: callback 签名符合 MONITORENUMPROC 要求；ptr 指向的 Vec 在
    // EnumDisplayMonitors 同步返回前一直存活（未跨线程、未提前释放）。
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(callback), LPARAM(ptr as isize));
    }

    if result.is_empty() {
        anyhow::bail!("EnumDisplayMonitors 未返回任何显示器");
    }
    Ok(result)
}

/// 虚拟桌面整体矩形（跨所有显示器，副屏可能为负坐标）：(left, top, right, bottom)。
pub fn virtual_desktop_rect() -> (i32, i32, i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    // SAFETY: GetSystemMetrics 对任意合法 index 常量调用都是安全的只读查询。
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    (x, y, x + w, y + h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "需要真实桌面会话（显示器枚举）"]
    fn list_monitors_returns_at_least_one() {
        let monitors = list_monitors().expect("enum monitors");
        assert!(!monitors.is_empty(), "应至少检测到一个显示器");
        for m in &monitors {
            assert!(m.rect.2 > m.rect.0, "显示器宽度应为正");
            assert!(m.rect.3 > m.rect.1, "显示器高度应为正");
            assert!(m.dpi > 0, "DPI 应为正");
        }
    }

    #[test]
    #[ignore = "需要真实桌面会话（显示器枚举）"]
    fn exactly_one_primary_monitor() {
        let monitors = list_monitors().expect("enum monitors");
        let primaries = monitors.iter().filter(|m| m.is_primary).count();
        assert_eq!(primaries, 1, "应恰好有一个主显示器");
    }

    #[test]
    #[ignore = "需要真实桌面会话（虚拟桌面尺寸）"]
    fn virtual_desktop_rect_is_nonempty() {
        let (l, t, r, b) = virtual_desktop_rect();
        assert!(r > l, "虚拟桌面宽度应为正");
        assert!(b > t, "虚拟桌面高度应为正");
    }
}
