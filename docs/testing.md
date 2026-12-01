# 测试规范

> 一句话：**纯算法必须有单元测试，模型相关测试必须能一键跑，提交前三道门必须全绿。**
> 不追求覆盖率数字，追求"改坏了能立刻被发现"。

## 1. 测试分层

| 层 | 位置 | 依赖 | 运行 | 测什么 |
|---|---|---|---|---|
| 单元测试 | 各模块内 `#[cfg(test)] mod tests` | 无。不读文件、不联网、不加载模型 | `cargo test --workspace` | 纯算法：几何、图像处理、解码、排序…… |
| 集成测试 | `crates/*/tests/*.rs` | 可读 `tests/fixtures/` 下的夹具 | 同上 | 模块协作：如 det 后处理 + rec 预处理串起来 |
| 模型测试 | `crates/engine/tests/model_*.rs` | `models/` 下的真实模型 + `onnxruntime.dll` | `#[ignore]` 标记；本地 `powershell -File tools/test.ps1` | 端到端识别准确率：对已知文字的图片必须识别正确 |
| 基准 | `crates/engine/benches/`（criterion）+ `crates/bench` | 同上 | `cargo bench` / `featherocr-bench` | 耗时、内存；结论记入 [benchmark.md](benchmark.md) |
| 手工验收 | [roadmap.md](roadmap.md) 的验收标准 | 真机 | 人工 | 界面、快捷键、托盘、多显示器 |

CI（`.github/workflows/ci.yml`）只跑前三类里的**非 ignore** 部分，因为 CI 机器没有模型和显卡。

## 2. 单元测试怎么写

1. **每个公开函数至少 4 类用例**：正常值、边界值（0 / 1 个元素 / 空输入）、退化输入（NaN 坐标、全零图、宽度为 0）、随机对照。
2. **随机对照**：用自写的 LCG 生成确定性随机数（不要引入 `rand`），固定种子；被测函数与一个"朴素但显然正确"的参考实现对比。例如：最小外接矩形 vs 暴力枚举角度；连通域 vs 朴素 BFS。
3. **浮点比较用误差**：`assert!((a - b).abs() < 1e-4, "…")`，不要 `assert_eq!`。
4. **测试名用英文 snake_case**：`<被测函数>_<场景>`，如 `min_area_rect_axis_aligned_square`。断言失败信息用中文，说清楚期望和实际。
5. **测试互相独立**：不共享可变状态，不依赖执行顺序，不依赖机器上的字体、时区、语言设置。
6. **性能相关的单元测试加 `#[ignore]`** 并在名字里带 `_perf`，避免 debug 构建下拖慢 `cargo test`。
7. unsafe 代码所在的模块必须有测试覆盖其所有公开入口（项目里只有 `capture` 会用到 unsafe）。

## 3. 模型测试（准确率）怎么写

- 夹具图片由 `tools/gen-fixtures.ps1` 用系统字体渲染生成，**提交入库**（都是合成文字，无隐私），放在 `crates/engine/tests/fixtures/`。
- 每张夹具配一个同名 `.txt` 标准文本（每行一个文本行）。
- 真实截图放在 `test-data/screenshots/`（**不入库**），可选参与，格式同上。
- 通过标准：
  - 合成图（正常字号 ≥ 14px、对比度正常）：每个文本行字符错误率 CER ≤ 0.05，文本行召回 ≥ 95%。
  - 困难样本（小字、低对比度）只记录不判定，用于观察模型差异。
- 字符错误率 `CER = 编辑距离 / 标准文本长度`，实现放在 `featherocr_engine::text`，单元测试覆盖。

## 4. 性能基准怎么记

- 任何标注"性能优化"的改动，必须在 [benchmark.md](benchmark.md) 留下前后数据，否则不合并。
- 端到端数据用 `featherocr-bench` 产出（含内存），微观数据用 criterion。
- 基准只比较**同一台机器、同一组图片、同一电源模式**下的结果；换机器要重跑基线。

## 5. 提交前三道门

```powershell
cargo fmt --all                      # 格式
cargo clippy --workspace --all-targets -- -D warnings   # 静态检查，警告即错误
cargo test --workspace               # 单元 + 集成（不含 ignore）
# 本机有模型时再跑：
powershell -File tools/test.ps1      # 上面三样 + 模型测试（--ignored）
```

三道门任何一道红，不许提交。CI 会再跑一遍，防止本地漏掉。

## 6. 什么可以不写自动化测试

- 纯界面绘制（颜色、布局）——手工验收清单。
- Win32 屏幕捕获的结果正确性——只能真机看；但坐标换算、矩形裁剪等可纯化的逻辑要拆出来单测。
- 第三方库本身的行为（ONNX Runtime、egui）。
