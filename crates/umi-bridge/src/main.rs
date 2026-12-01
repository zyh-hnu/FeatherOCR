//! Umi-OCR 插件桥接（阶段 1 实现）。
//!
//! 作用：让 Rust 引擎可以先替换掉现有的 `PaddleOCR-json.exe`，直接在 Umi-OCR 界面里使用，
//! 在重写界面之前就能验证新模型的准确率和速度。
//!
//! 协议：Umi-OCR 的 `PPOCR_umi.py` 以子进程方式启动本程序，通过 stdin/stdout 交换 JSON：
//! - 请求：`{"image_dict": {"image_base64": "<base64 PNG/JPG>", "limit_side_len": 736, ...}}`
//! - 响应：`{"code": 101, "elapsed": 0, "img_path": "", "img": "", "pr": [...]}`
//! 完整字段以 Umi-OCR_plugins 仓库中 `PPOCR_umi.py` 为准，实现前需逐项核对。
//!
//! 注：此路径仍需 PNG 编码 + base64，仅作过渡；阶段 2 的原生程序走进程内零拷贝。

#![forbid(unsafe_code)]

fn main() {
    // TODO(阶段 1): 逐行读 stdin → 解析 → 解码图片 → 调用 featherocr-engine → 写 stdout
    eprintln!("FeatherOCR umi-bridge: 尚未实现，见 docs/roadmap.md");
}
