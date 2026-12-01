//! FeatherOCR 引擎核心。
//!
//! 职责边界：
//! - 只接收内存中的图像像素（不做屏幕捕获、不读文件、不碰界面）
//! - 只输出结构化的文本块列表（不写剪贴板、不出弹窗）
//!
//! 模块规划（阶段 1 实现）：
//! - `session`：ONNX Runtime 会话管理（CPU / DirectML 选择、线程数、空闲卸载）
//! - `preprocess`：检测/识别输入的缩放、归一化、张量构造
//! - `det` / `cls` / `rec`：检测、文本行方向分类、识别三个阶段
//! - `postprocess`：框过滤、去重、置信度阈值
//! - `layout`：排版还原，移植自 Umi-OCR 的 `py_src/ocr/tbpu`（按阅读顺序合并、段落）

#![forbid(unsafe_code)]

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    #[test]
    fn workspace_links() {
        assert!(!super::VERSION.is_empty());
    }
}
