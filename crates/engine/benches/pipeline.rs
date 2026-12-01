//! 引擎端到端基准（阶段 0 填充）。
//!
//! 计划分组：
//! - `det`：单张图片检测耗时（按输入尺寸分档：小截图 400×200 / 中 1280×720 / 大 1920×1080 / 4K）
//! - `rec`：识别 N 行文本耗时（batch=1 与批处理对比）
//! - `pipeline`：检测 → 分类 → 识别 → 排版 整体耗时
//!
//! 注意：criterion 测的是耗时，内存占用需要由 `featherocr-bench` 单独测量。

use criterion::{criterion_group, criterion_main, Criterion};

fn placeholder(c: &mut Criterion) {
    c.bench_function("placeholder", |b| b.iter(|| 0));
}

criterion_group!(benches, placeholder);
criterion_main!(benches);
