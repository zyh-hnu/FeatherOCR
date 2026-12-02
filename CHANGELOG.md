# 更新日志

格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [Unreleased]

### Added
- 引擎：阅读顺序移植 Umi-OCR GapTree 间隙树算法——双栏/多栏排版先读左栏再读右栏（`twocol_16` 夹具 CER 0.000）
- 引擎：中西文边界空格后处理 `post::insert_cjk_ascii_spaces`，默认开启（夹具平均 CER 0.066→0.050，ADR 0009）
- 测试夹具新增 3 张：ClearType 渲染 UI 文本、ClearType 12px 小字、双栏排版；模型测试扩至 10 个全部通过
- app：设置界面（托盘菜单"设置…"或窗口"设置"标签页：快捷键 / 自动复制 / 推理设备 / 空闲卸载 / 空格后处理 / 显示耗时，改动即存）
- app：模型 / onnxruntime.dll 缺失时结果页给出可操作指引（下载模型、放置 dll 的具体路径）
- 工具：`tools/measure-startup.ps1` 外部计时冷启动（进程创建 → 托盘就绪，5 次统计）
- 工具：`tools/package.ps1` 打包发行版（exe + dll + 模型 → 28 MB zip，解压即用，含解压验证）
- 支持发行包布局：onnxruntime.dll 与 exe 同目录时自动发现

### Fixed
- 选区覆盖层资源安全：GDI 句柄与窗口改 RAII 守卫统一释放——修复 `?` 错误路径会**把全屏置顶窗口留在屏幕上**（屏幕卡死观感）并泄漏约 66 MB GDI 的问题；`CreateCompatibleDC` 失败时位图句柄也正确释放
- 识别失败提示不再残留：通过快捷键重新截图会清除上一轮的 ⚠ 错误指引框
- 快捷键全部候选被占用时不再谎报："就绪"提示与托盘提示如实改为托盘菜单触发
- 选区线程启动失败时复位状态（此前 `selecting` 永久卡死、无法再截图）
- 基准注释纠正：识别宽度默认 640（ADR 0007），而非 1920

### Changed
- 冷启动口径修正：以外部计时为准（中位 644 ms），内部自报（178 ms）不含进程创建 / 加载器 / GL 上下文
- 常驻内存口径修正：GUI 全进程实测（空闲 75 / 识别后 191 / 卸载后 117 MB 工作集），此前文档的 11.6–140 MB 为无 GUI 的 bench 进程数字；200 MB 目标在 GUI 模式下贴近边界，优化方向见 benchmark.md
- 新增调试自检：`FEATHEROCR_BENCH_ONCE=1` 启动后自动抓屏识别并打印 GUI 进程三阶段内存

## [Unreleased]（阶段 2）

### Added
- 阶段 2 原生界面 MVP：托盘常驻、全局快捷键、单实例、全屏选区覆盖层（混合 DPI / 多显示器 / 放大镜）、后台识别、可选中复制的结果弹窗、中文字体、空闲自动卸载模型、配置持久化
- `--bench` 基准模式：冷启动到托盘就绪、常驻内存、截图到出字耗时，数据见 [docs/benchmark.md](docs/benchmark.md)
- `featherocr-capture --example select`：手动验证选区覆盖层

### Changed
- 默认全局快捷键改为 `Ctrl+Shift+F9`；被占用时自动回退 `Ctrl+Alt+F9` / `F9`
- 全局快捷键改在独立线程注册并跑消息循环，避免 `WM_HOTKEY` 投递不到
