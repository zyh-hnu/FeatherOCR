//! FeatherOCR 桌面程序入口（阶段 2 实现）。
//!
//! 预定流程：
//! 全局快捷键 → 全屏选区覆盖层 → 捕获选中区域 → 引擎识别 → 结果弹窗 → 复制到剪贴板
//!
//! 注意：egui 默认字体不含中文，启动时必须加载 CJK 字体（系统 `C:\Windows\Fonts\msyh.ttc`
//! 或随包附带的 assets/fonts/*.ttf），否则界面显示为方块。

#![forbid(unsafe_code)]

fn main() {
    // TODO(阶段 2): 初始化 tracing → 加载字体 → 注册快捷键 → 启动托盘常驻
    eprintln!("FeatherOCR {}: 桌面程序尚未实现，见 docs/roadmap.md", featherocr_engine::VERSION);
}
