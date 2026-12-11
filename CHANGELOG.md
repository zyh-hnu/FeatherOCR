# 更新日志

格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [Unreleased]

### Added
- 阶段 2 原生界面 MVP：托盘常驻、全局快捷键、单实例、全屏选区覆盖层（混合 DPI / 多显示器 / 放大镜）、后台识别、可选中复制的结果弹窗、中文字体、空闲自动卸载模型、配置持久化
- 引擎：阅读顺序移植 Umi-OCR GapTree 间隙树算法——双栏/多栏排版先读左栏再读右栏（`twocol_16` 夹具 CER 0.000）
- 引擎：中西文边界空格后处理 `post::insert_cjk_ascii_spaces`，默认开启（夹具平均 CER 0.066→0.050，ADR 0009）
- 测试夹具新增 3 张：ClearType 渲染 UI 文本、ClearType 12px 小字、双栏排版；模型测试扩至 10 个全部通过
- app：设置界面（托盘菜单"设置…"或窗口"设置"标签页：快捷键 / 自动复制 / 推理设备 / 空闲卸载 / 空格后处理 / 显示耗时，改动即存）
- app：模型 / onnxruntime.dll 缺失时结果页给出可操作指引（下载模型、放置 dll 的具体路径）
- 工具：`tools/measure-startup.ps1` 外部计时冷启动；`tools/package.ps1` 打包发行版（28 MB zip，解压即用，含解压验证）
- 支持发行包布局：onnxruntime.dll 与 exe 同目录时自动发现
- **托盘优先架构（ADR 0010）**：常驻阶段不建 eframe/GL 窗口（主线程轻量 Win32 消息泵），识别完成才弹结果窗、关窗即销毁——空闲常驻 75→**11 MB** 工作集 / 46→**2 MB** 私有，识别峰值 191→118 MB，冷启动外部中位 644→389 ms（内部 178→**18 ms**）
- 中文字体改只读内存映射（`memmap2`）：GUI 会话私有 −20 MB，随窗口销毁解除映射
- 关窗后 `EmptyWorkingSet` 修剪工作集，GL/驱动映射页立刻归还
- `FEATHEROCR_BENCH_ONCE` 五阶段内存画像（空闲→加载→弹窗→关窗→卸载）+ 二次生命周期回归（winit 二次创建事件循环已实测验证）
- 选区可视化验证钩子：`example select --demo`（预置选区看渲染）、`--demo-confirm`（自动确认并把裁剪结果存 PNG，端到端验证裁剪像素→OCR→剪贴板）
- **代码质量门禁机制**（调研 tokio / rustls / rust-analyzer / ripgrep 等项目 CI 后落地，见 [docs/quality.md](docs/quality.md)）：`tools/quality.ps1` 一键本地门禁；CI 拆分为并行 job（fmt / clippy / test / docs / build / msrv / unsafe / deny / typos / machete，`ci-ok` 收口）；[deny.toml](deny.toml) 依赖漏洞·许可证·版本·来源四合一检查 + 每日定时审计（audit.yml）；unsafe 白名单强制（`tools/check-unsafe.ps1`，engine 保持零 unsafe）；可选 pre-push 钩子（`tools/install-hooks.ps1`）
- **真实截图数据集闭环**（`test-data/screenshots/`，不入库）：`tools/collect-screenshots.ps1` 批量抓屏 + OCR 草稿；`snap` 示例（`crates/capture/examples/snap.rs`）单区抓取；`model_real_screenshots` 测试动态评测已标注图片（无数据集自动跳过）；首批 13 张（10 张标注，DSH 客户端真实界面），阈值=观察基线+余量，困难样本记录不判定
- **真实使用埋点**：识别完成/启动追加 JSONL 到 `%APPDATA%\FeatherOCR\usage.jsonl`（只记指标不记内容：耗时/尺寸/行数/触发来源/分阶段耗时/错误摘要；32 MB 自动轮转；设置页可关）；`tools/usage-report.ps1` 聚合分析（p50/p95、分阶段、面积分桶、冷识别率、取消率、失败 Top）
- MSRV 修正：`rust-version` 1.92 → **1.95**（声明 1.92 与事实不符——egui 0.37 系 epaint_default_fonts 要求 rustc ≥1.95，被新增的 msrv 检查当场抓出；`cargo +1.95.0 check --workspace --locked` 实测通过）
- **日志系统**：`tracing` + `tracing-subscriber` 全局接入（engine 的 tracing 输出统一落盘）；`%APPDATA%\FeatherOCR\logs\featherocr.log` 按大小轮转（8 MB × 保留 5 个，含单测验证）；panic hook 写日志；`RUST_LOG` 控制级别；屏蔽 ORT 图优化 INFO 噪音（保留 dll 版本兼容性等关键信息）；替代散落的 `eprintln!`
- **版本更新机制**：更新源协议（`latest.json`：version/notes/zip/sha256）支持 HTTP(S) 与本地路径/UNC；检查→下载→SHA256 校验→ZIP 解压暂存→`apply-update.bat` 自动替换并重启（等旧进程退出、强杀兜底）；设置页「软件更新」卡片（当前版本/检查/下载更新/更新源配置/启动自动检查）；安全设计——只触碰程序目录、不读配置与日志、校验失败拒绝安装、网络失败静默降级

### Changed
- **图标噪声过滤**：新增 `icon_max_aspect=2.2` / `icon_min_conf=0.95`——≤2 字符、近似方形且置信度低于 0.95 的框视为图标误识别并丢弃（整屏图诊断：`← → 回 跆 可山 ④☆ 19` 等）。真实截图 CER_core 0.1337→0.1249、F1_core 0.9581→0.9608，输出噪声框 272→248，召回率不变。评测口径修正：逐行 CER 也封顶 1.0，与整文口径一致（行数相等但顺序不同的图曾算出 >1）
- 新增诊断工具 `crates/engine/tests/model_dump.rs`（手动运行，逐框打印置信度/尺寸/文本）
- **识别精度**：识别输入宽度上限 `rec.max_width` 640→1280。长行不再被横向压扁，真实截图（21 张）F1_core 0.933→0.958、CER_core 0.177→0.134（1600×650 聊天记录 0.487→0.110）；加载后内存不变（139 vs 140 MB，批大小由像素预算限制）。两张短图略有回退（820×400 0.116→0.163、1600×120 0.029→0.086）
- 新增参数扫描实验 `crates/engine/tests/model_sweep.rs`（手动运行，不进门禁；输出 CER 与字符 F1，`SWEEP_ONLY` / `SWEEP_MODELSET=v4` / `SWEEP_DETAIL` 环境变量控制）
- 应用图标重绘：蓝到靛蓝对角渐变圆角底 + 白色羽毛（羽枝与羽轴）+ 四角取景框角标，仍为程序化绘制，窗口与托盘共用，不增加资源与内存
- `tools/package.ps1`：清理发行目录前自动结束从该目录启动的实例，避免托盘常驻进程占用 exe 导致「拒绝访问」

### Fixed
- **托盘常驻内存偏高**（用户反馈 11.9 MB）：启动预热（加载→卸载模型）后 ORT/模型触碰过的页一直留在工作集，托盘阶段从不修剪——实测预热后常驻 38 MB 工作集 / 16.5 MB 私有工作集。现在预热卸载、空闲卸载后由托盘消息泵在空闲时调用 `EmptyWorkingSet`（`tray_loop::request_trim`，GUI 阶段的请求延后到回托盘再执行，避免开窗时缺页卡顿）：托盘常驻 **0.1 MB 工作集 / 0.1 MB 私有工作集**，关窗回托盘 0.6 / 0.2 MB（私有提交约 20 MB 不变，为 ORT 运行时惰性保留）
- **界面滚轮滚动发黏、不跟手**（用户反馈）：实测帧率稳定（144 Hz、帧间隔 ≤9 ms、`App::ui` 每帧仅 0.3 ms，关 vsync 每帧总耗时约 1 ms），问题在 egui 对 Windows 行式滚轮的默认处理（每格 40 pt、0.1 s 指数平滑）。新增 `wheel.rs` 在 `raw_input_hook` 接管：每格 60 pt、约 100 ms 走完 90%（高刷屏上是连续缓动而不是一步跳），平滑尾巴结束即停止重绘；Ctrl+滚轮缩放与触控板像素事件保持 egui 原样
- 调试开关：`FEATHEROCR_FRAME_STATS=1` 每秒记录帧耗时（总 CPU / `App::ui` / 最大帧间隔）到日志；`FEATHEROCR_SHOW_ON_START=settings` 启动直接打开设置页；`FEATHEROCR_NO_VSYNC=1` 关闭垂直同步（区分真实绘制开销与驱动等待 vsync）
- **选区内容识别不出来**（用户实测反馈）：`crop_frozen` 用 `GetDIBits` 的 `StartScan` 从中间行读选区——该参数对 top-down DIB 的行序语义与预期不符，读到错误位置的行（识别"成功"但内容为空，剪贴板因空文本不复制）。改为整幅读取 + 内存裁剪（与 grab_region 相同的已验证用法）；`--demo-confirm` 实测：真实裁剪 → OCR 出精确文本 → 剪贴板内容一致
- **选区覆盖层闪烁与选区被涂白**（用户实测反馈）：窗口类背景白刷子每帧白底擦除（改 `NULL_BRUSH` + `WM_ERASEBKGND` 返回 1）；窗口 DC 分步直绘中间态可见（改全帧内存合成双缓冲）；GDI `Rectangle()` 用当前画刷填充矩形内部把选区内容涂白（画边框前选 `NULL_BRUSH`）；边框 1px 白笔改 2px 青色
- 移除选区左上角的"宽×高"像素尺寸标签（用户反馈不需要）
- 调试钩子跨线程失效：预置选区/自动确认从 thread_local 改进程级静态（此前辅助线程设置的值选区线程不可见）
- 选区覆盖层资源安全：GDI 句柄与窗口改 RAII 守卫统一释放——修复 `?` 错误路径会把全屏置顶窗口留在屏幕上并泄漏约 66 MB GDI 的问题
- 识别失败提示不再残留：重新截图会清除上一轮的 ⚠ 错误指引框
- 快捷键全部候选被占用时如实提示（不显示不存在的快捷键）；选区线程启动失败复位状态
- 基准注释纠正：识别宽度默认 640（ADR 0007），而非 1920

### Changed
- 默认全局快捷键：`Ctrl+Alt+A` → **`Ctrl+Alt+S`**（占用时回退 `Ctrl+Alt+F9` / `F9`）
- 冷启动口径修正：以外部计时为准（中位 644 ms），内部自报（178 ms）不含进程创建 / 加载器 / GL 上下文；托盘优先架构后分别为 389 / 18 ms
- 常驻内存口径修正：GUI 全进程实测为准（空闲 11 / 识别后 118 / 卸载后 11 MB 工作集），此前文档的 11.6–140 MB 混用了无 GUI 的 bench 进程数字

### Removed
- 清理死依赖（cargo-machete 检出）：app 的 `thiserror` / `tracing`、bench 的 `tracing`、workspace 声明的 `thiserror`（代码从未引用）

## 阶段 1（引擎内核）

- `featherocr-engine`：检测 / 方向分类 / 识别 / 排版 / 会话管理，83 单元测试 + 模型测试；`featherocr-bench` 基准命令行

## 阶段 0（工具链与基准）

- Cargo workspace 骨架、docs、CI、模型下载与环境检查脚本；基准结论见 [docs/benchmark.md](docs/benchmark.md)
