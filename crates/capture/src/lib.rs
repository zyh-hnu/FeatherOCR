//! 屏幕捕获。
//!
//! - `monitor`：枚举显示器（虚拟桌面坐标、DPI 缩放比、主副屏），以及进程级
//!   DPI-awareness 声明（[`ensure_dpi_aware`]）。
//! - `grab`：抓取整屏或指定区域，输出 [`Frame`]（BGRA8 像素缓冲）。
//!
//! 设计约束：
//! - 捕获结果直接以像素缓冲交给 `featherocr-engine`，不经过 PNG 编码。
//! - 必须正确处理混合 DPI（不同显示器不同缩放比）和负坐标副屏。
//! - 调用方（`app` crate）需在进程启动早期、创建任何窗口前调用一次
//!   [`ensure_dpi_aware`]，否则 Win32 坐标 API 可能返回按系统缩放比缩放后的
//!   逻辑坐标而非物理像素坐标，导致截图区域与用户实际选区错位。
//!
//! 后续（选区覆盖层坐标换算）将在 `app` crate 中实现，而非本 crate —— 覆盖层
//! 窗口本身属于界面范畴，这里只负责“给定矩形 → 像素缓冲”这一纯捕获职责。
//!
//! 注意：Win32 调用需要 `unsafe`，本 crate 用 `deny` 而非 `forbid`；
//! 所有 unsafe 代码集中在 `grab` / `monitor` 模块内并用 SAFETY 注释说明。

#![deny(unsafe_code)]

mod grab;
mod monitor;
mod selection;
mod wake;

/// 区域捕获选项。默认值即"最保守捕获"（等价于以往行为）：
/// OCR 等对"拍到什么"敏感的场景直接用 `CaptureOptions::default()`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureOptions {
    /// BitBlt 附加 `CAPTUREBLT`：把分层窗口（悬浮 UI、下拉菜单、部分输入法候选框）
    /// 一起截入。代价：可能把鼠标光标拍进图里（覆盖文字行、干扰 OCR）、
    /// 个别驱动下截屏会闪。默认关闭，确需抓悬浮窗时再开。
    pub layered: bool,
}

pub use grab::{Frame, grab_region, grab_region_with, grab_virtual_desktop};
pub use monitor::{MonitorInfo, ensure_dpi_aware, list_monitors, virtual_desktop_rect};
pub use selection::{
    capture_selection, capture_selection_with, debug_confirm, debug_set_selection,
};
pub use wake::WakeEvent;

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder() {}
}
