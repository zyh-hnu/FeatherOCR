//! 基准测试命令行（阶段 0 实现）。
//!
//! 目的：在写任何业务代码之前，用真实图片回答两个问题：
//! 1. 在本机（i7-9750H + GTX 1650）上，DirectML 是否真的比 CPU 快？小截图场景是否也成立？
//! 2. PP-OCRv5 mobile 相对 v4 / 旧引擎 PaddleOCR-json，速度和准确率各差多少？
//!
//! 输出格式与记录表见 docs/benchmark.md。

#![forbid(unsafe_code)]

fn main() {
    // TODO(阶段 0): 参数解析 → 遍历测试图片 → 逐 (模型, 执行提供者) 跑 N 轮 → 输出 p50/p95/内存
    eprintln!("FeatherOCR bench: 尚未实现，见 docs/benchmark.md");
}
