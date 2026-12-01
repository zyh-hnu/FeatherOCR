//! 屏幕捕获。
//!
//! 模块规划（阶段 2 实现）：
//! - `monitor`：枚举显示器（虚拟桌面坐标、缩放比、主副屏）
//! - `grab`：抓取整屏或指定区域，输出 `Frame { width, height, stride, bgra: Vec<u8> }`
//! - `overlay`：全屏选区覆盖窗口的坐标换算（物理像素 ↔ 逻辑像素）
//!
//! 设计约束：
//! - 捕获结果直接以像素缓冲交给 `featherocr-engine`，不经过 PNG 编码
//! - 必须正确处理混合 DPI（不同显示器不同缩放比）和负坐标副屏
//!
//! 注意：Win32 调用需要 `unsafe`，本 crate 用 `deny` 而非 `forbid`；
//! 所有 unsafe 代码集中在 `grab` / `overlay` 模块内并用 SAFETY 注释说明。

#![deny(unsafe_code)]

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder() {}
}
