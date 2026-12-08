# 路线图

## 阶段 0：工具链与基准测试

目标：在写业务代码前，用数据回答两个路线问题。

1. DirectML（GTX 1650）在小截图场景是否明显快于 CPU？
2. PP-OCRv5 mobile 相对 v4、相对旧引擎 PaddleOCR-json，速度与准确率各是多少？

验收标准：
- [ ] `tools/check-env.ps1` 全部通过，`cargo build --workspace` 成功
- [ ] `featherocr-bench` 能跑完 `test-data/screenshots/` 并输出耗时、内存
- [ ] [benchmark.md](benchmark.md) 填完，并写明结论
- [ ] 据此在 [decisions/](decisions/) 记录：执行提供者策略、默认模型

## 阶段 1：Rust 引擎内核 + Umi-OCR 插件桥接

目标：新引擎先能在现有 Umi-OCR 界面里使用，低成本验证准确率和速度。

工作项：
- [ ] `featherocr-engine`：会话管理、预处理、检测、方向分类、识别、后处理
- [ ] 排版后处理：移植 Umi-OCR `py_src/ocr/tbpu`（按阅读顺序排序、段落合并）
- [ ] `featherocr-umi-bridge`：实现 PaddleOCR-json 管道协议
- [ ] 空闲卸载模型、限制线程数（内存控制）

验收标准：
- [ ] 在 Umi-OCR 界面里通过桥接完成识别，结果与界面展示正常
- [ ] 中文、英文、中英混排截图识别准确率不低于旧引擎
- [ ] 引擎进程常驻内存明显低于 PaddleOCR-json（具体数值待阶段 0 测出基线后定）

## 阶段 2：原生界面 MVP（截图取字）

工作项：
- [x] `featherocr-capture`：多显示器枚举、DPI 感知、区域捕获
- [x] 全屏选区覆盖层：拖拽选区、放大镜、ESC 取消、Enter 确认
- [x] 全局快捷键注册、系统托盘常驻、单实例
- [x] 结果弹窗：文本展示、一键复制、重新截图
- [x] 中文界面（加载 CJK 字体）
- [x] 配置持久化（快捷键、模型、是否复制后自动关闭）

验收标准：
- [x] 冷启动到托盘就绪的耗时、常驻内存、截图到出字的耗时均记录到 [benchmark.md](benchmark.md)
- [x] 混合 DPI 多显示器下选区位置准确（按物理像素坐标计算）

## 阶段 3：补齐功能（暂缓，按 MVP 使用反馈排优先级）

候选：批量图片识别 · PDF 识别 · HTTP 接口 / 命令行 · 二维码 · 多语言模型切换 · 自动更新

（设置界面已在阶段 2 完善时提前做掉：托盘菜单"设置…"或窗口"设置"标签页，见 [progress.md](progress.md)。）

**已提前落地（2026-12-07）：** 命令行 `--ocr / --ocr --silent`（脚本/自动化静默取字，退出码 0/1/2）· 小选区静默复制（自适应展示）· 托盘「最近截图」子菜单（单击重新复制）。
