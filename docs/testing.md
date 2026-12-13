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
7. unsafe 代码所在的模块必须有测试覆盖其所有公开入口，且只能出现在
   [tools/check-unsafe.ps1](../tools/check-unsafe.ps1) 的白名单里（capture 的屏幕捕获、
   app 的托盘/单实例/快捷键/字体、bench 的内存计数——具体见 [quality.md](quality.md)）。

## 3. 模型测试（准确率）怎么写

- 夹具图片由 `tools/gen-fixtures.ps1` 用系统字体渲染生成，**提交入库**（都是合成文字，无隐私），放在 `crates/engine/tests/fixtures/`。
- 每张夹具配一个同名 `.txt` 标准文本（每行一个文本行）。
- 真实截图放在 `test-data/screenshots/`（**不入库**），可选参与，格式同上。
- 通过标准：
  - 合成图（正常字号 ≥ 14px、对比度正常）：每个文本行字符错误率 CER ≤ 0.05，文本行召回 ≥ 95%。
  - 困难样本（小字、低对比度）只记录不判定，用于观察模型差异。
- 字符错误率 `CER = 编辑距离 / 标准文本长度`，实现放在 `featherocr_engine::text`，单元测试覆盖。

### 3.1 真实截图数据集（`test-data/screenshots/`，不入库）

真实屏幕内容是识别质量的第一手证据；合成夹具过了不代表真实 UI 过得了。
闭环工具链（全部已就位）：

```powershell
# 1. 采集：抓屏存 PNG + 生成 OCR 草稿（.draft.txt）
powershell -File tools/collect-screenshots.ps1 -Presets          # 预设矩形
powershell -File tools/collect-screenshots.ps1 -Rects "0,100,600,200;100,500,900,300"

# 2. 标注：打开目录对照截图，把 <name>.draft.txt 校对改对、改名为 <name>.txt
#    （未标注的图不参与 CER 评测，只由 bench 计耗时）

# 3. 评测（本地；无数据集时自动跳过，CI 恒绿）
powershell -File tools/test.ps1                                   # 含 model_real_screenshots 测试
target\release\featherocr-bench.exe --images test-data\screenshots --repeat 3
```

标注格式（`crates/engine/tests/model_screenshots.rs` 顶部注释同）：

- 每行一个视觉文本行，按阅读顺序（多栏先左栏后右栏）；
- 首行可写 `# cer_max=<数值>` 设该图阈值：**默认 0.20 = 观察基线 + 余量**，
  基线见各图注释（真实 UI 含图标混排，比合成夹具宽）；`1.0` = 只记录不判定
  （已知引擎弱点样本，如图标误检），弱点修复后应转回正常阈值；
- 判定：行数一致逐行 CER；行数不一致按空白归一化整文 CER（测文本保真度，
  不惩罚拆行——拆行由测试日志的行数记录）。

**2026-12-03 首批基线（13 张，10 张已标注）与真实场景发现**（引擎优化输入，
详见 benchmark.md）：
1. 图标密集区图标被误检为文字（任务栏 13 个噪声框：Q/o/C/5/😄 等）——det 后处理
   可加最小面积/长宽比过滤，预期收益最大；
2. 粗体+行内代码段落的整行丢失（聊天区 grab_region 那两行）；
3. 紧凑多行区阅读顺序异常（状态行先于其上方的模型选择行，哨兵样本 920x160）；
4. 小字号时间戳丢失/数字丢失（39→9、10:01→T0:01）；短按钮文字误读（更多→咕酸）；
5. 干净单行文本依然接近满分（0.057）——核心能力未被上述问题掩盖。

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
一条命令跑三道门 + 模型测试 + 文档 + cargo-deny：`powershell -File tools/quality.ps1`（见 [quality.md](quality.md)）。

## 6. 真实使用埋点（usage.jsonl）

真实使用的耗时分布是性能优化的依据（用户实际用起来的样子 ≠ 基准环境的理想值）。

- **写入**：识别完成时追加一条 JSONL 事件到 `%APPDATA%\FeatherOCR\usage.jsonl`
  （超 32 MB 自动轮转）。启动也记一条（版本、托盘就绪耗时、快捷键）。
- **只记指标不记内容**：耗时、截图尺寸、文本长度/行数/框数、触发来源、各阶段
  耗时（加载/det/rec/后处理）、错误摘要。识别出的文本与屏幕像素一概不落盘。
- **开关**：设置页"本地使用统计"，默认开启（`config.usage_log`）。
- **耗时口径**：
  - `e2e_ms`：按下快捷键 → 出字，**含用户拖选区与挂机时间**，只作参考，不代表程序响应速度。
  - `capture_ms`：选区交互 + 抓屏（人的操作时间）。
  - `infer_wait_ms`：松手提交识别 → 出字，**用户实际等待的时间**（新埋点才有；旧埋点用 `e2e_ms - capture_ms` 估算）。
  - `prewarm_hit`：本次识别之前，按键触发的预热已被识别线程处理（只表示发出过预热，不保证加载已完成；是否仍冷启动看 `loaded`）。
  - `prewarm_lead_ms`：预热被处理 → 识别被取走的间隔；应不短于模型加载耗时（约 370 ms），否则加载没能完全藏进拖选里。
- **分析**：`powershell -File tools/usage-report.ps1`（`-Days 14` 限时间窗；`-MaxInteractSec` 设定挂机阈值，默认 600 s；`-IncludeBench` 纳入 bench 自检）——
  输出松手→出字 p50/p95、分阶段耗时、预热效果、按面积分桶、冷识别率（空闲卸载是否太勤的依据）、
  取消率、失败原因 Top、启动耗时分布。bench 自检与挂机选区默认不计入耗时统计。
- 字段定义见 `crates/app/src/telemetry.rs` 与 `tools/usage-report.ps1`。

## 7. 什么可以不写自动化测试

- 纯界面绘制（颜色、布局）——手工验收清单。
- Win32 屏幕捕获的结果正确性——只能真机看；但坐标换算、矩形裁剪等可纯化的逻辑要拆出来单测。
- 第三方库本身的行为（ONNX Runtime、egui）。
