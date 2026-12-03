# 开发进度

> 每次开工前先看这里。状态：⬜ 未开始 · 🔧 进行中 · ✅ 完成 · ⏸ 暂缓

## 当前阶段：阶段 2 完成 + 精度/易用性完善 ✅（待人工桌面验收拖拽交互；阶段 3 按反馈排优先级）

## 阶段总览

| 阶段 | 内容 | 状态 | 验收标准 |
|---|---|---|---|
| 0 | 安装工具链；基准测试：CPU vs DirectML、v5 vs v4 | ✅ | [benchmark.md](benchmark.md) 有数据和结论 |
| 1 | Rust 引擎内核（检测 / 分类 / 识别 / 排版），带模型测试 | ✅ | 83 单元测试 + 7 模型测试通过 |
| 2 | 原生界面 MVP：托盘 + 快捷键 → 选区 → 识别 → 弹窗 → 复制 | ✅ | 托盘优先架构（ADR 0010）：空闲常驻 **11 MB**，冷启动 **389 ms**，全部验收数据见 [benchmark.md](benchmark.md) |
| 3 | 补齐：批量、PDF、HTTP 接口、二维码、多语言、设置 | ⏸ | 按 MVP 使用后的反馈再定优先级 |

## 阶段 0 任务清单

- [x] 安装 Rust 工具链（1.100.1 全套）+ VS Build Tools（MSVC 14.44.35207）
- [x] 运行 `tools/check-env.ps1`，除 git 身份外全部通过（git 身份属开源发布准备，非编译必需）
- [x] 放置 ONNX Runtime dll（CPU 1.32.0 + DirectML 1.24.4 + DirectML.dll 1.15.4），安装垃圾已清理
- [x] 下载模型：PP-OCRv5 mobile det/rec/cls + 字典，PP-OCRv4 mobile det/rec + 字典（`tools/fetch-models.ps1`，SHA256 已校验）
- [x] 合成夹具图片（`tools/gen-fixtures.ps1`，10 张带标准答案，入库：7 基础 + 2 ClearType + 1 双栏）
- [ ] 收集真实截图到 `test-data/screenshots/`（至少 30 张，覆盖小区域 / 整屏 / 高分屏）—— 等 app 能用后补
- [x] 实现 `featherocr-bench`（耗时 / 内存 / CER / 画框）
- [x] 跑基准，结论写入 [benchmark.md](benchmark.md)
- [x] 根据数据决定：GPU 不作默认（ADR 0006）；默认模型 v5；识别宽度上限 640（ADR 0007）

## 阶段 1 任务清单（引擎）

- [x] 计算几何：凸包、最小外接旋转矩形（`geom.rs`）
- [x] 连通域标记（`ccl.rs`）
- [x] 图像操作：缩放、旋转裁剪、归一化（`imgproc.rs`）
- [x] CTC 解码、字典、字符错误率（`ctc.rs`）
- [x] ONNX Runtime 会话管理（`session.rs`，显式 dll 路径，进程内单环境）
- [x] 检测 DBNet 前后处理（`det.rs`）
- [x] 识别：裁剪 → 分桶组批 → 解码（`rec.rs`）
- [x] 方向分类（`cls.rs`，默认关闭）
- [x] 阅读顺序（`layout.rs`，简化版按行分组）
- [x] 流水线与按需加载 / 卸载（`lib.rs`）
- [x] 模型集成测试（`tests/model_fixtures.rs`）+ 一键测试脚本（`tools/test.ps1`）
- [x] 移植 Umi-OCR 的 GapTree 排版算法（多栏阅读顺序，2026-12-02 完成；`twocol_16` 双栏夹具 CER 0.000）
- [x] 中西文边界空格后处理（`post.rs`，默认开启，平均 CER 0.066→0.050，见 ADR 0009）
- [x] 更真实的渲染夹具：ClearType 渲染 2 张 + 双栏排版 1 张（`tools/gen-fixtures.ps1`），模型测试扩至 10 个

## 阶段 2 任务清单（界面 MVP）

- [x] `capture`：Win32 屏幕捕获（多显示器、DPI、区域裁剪，BGRA 缓冲）+ 全屏选区覆盖层
- [x] 托盘常驻 + 全局快捷键 + 单实例（默认 `Ctrl+Alt+S`，占用时自动回退 `Ctrl+Alt+F9` / `F9`）
- [x] 全屏选区覆盖层（冻结画面压暗，拖拽选区，ESC 取消，Enter/松开确认，混合 DPI 物理像素）
- [x] 识别在工作线程执行，界面不卡；结果弹窗（可选中复制的文本 + 一键复制 + 重新截图 + 关闭）
- [x] 中文界面字体（加载系统微软雅黑 TTC，缺失时回退黑体）
- [x] 模型按需加载 + 空闲自动卸载（默认 60 s，设置页可调）
- [x] 配置持久化（快捷键、是否自动复制、DirectML 开关、空闲秒数、空格后处理、是否显示耗时）
- [x] 实测：冷启动到托盘就绪耗时（外部中位 **389 ms** / 内部 **18 ms**）、常驻内存（**11 MB 工作集 / 2 MB 私有**）、截图到出字耗时，记入 [benchmark.md](benchmark.md)
- [x] **托盘优先架构**（ADR 0010）：常驻不建 GL 窗口，关窗即销毁；空闲 75→11 MB，识别峰值 191→118 MB；二次弹窗已验证
- [x] **中文字体内存映射**：msyh.ttc 只读 mmap，GUI 私有 −20 MB
- [x] 设置界面（托盘菜单"设置…"或主窗口"设置"标签页；改动即存，快捷键/设备/空格后处理重启生效）
- [x] 模型 / dll 缺失时结果页给出可操作指引（运行 fetch-models.ps1 / 放置 dll 的具体路径）
- [x] 打包脚本 `tools/package.ps1`：exe + dll + 模型 → 28 MB zip，解压即用；含解压后 `--bench` 端到端验证
- [ ] 人工在真实桌面确认鼠标拖拽 / ESC 交互（自动化环境无法注入按键消息；覆盖层显示已用截图验证）

## 已做的决定

| 日期 | 决定 | 原因 |
|---|---|---|
| 2026-11-30 | 用 Rust 重写宿主程序 | 内存、启动、打包、可维护性全面优于 Python + PySide2；推理性能与 C++ 持平且更安全 |
| 2026-11-30 | 引擎换成 ONNX Runtime + PP-OCRv5 mobile | 准确率提升靠模型；ORT 体积小、可走 CPU 或 DirectML |
| 2026-11-30 | 界面用 egui（纯 Rust） | 内存最低；放弃 Tauri（多约 100MB webview 进程）。2026-12-01 复评 GPUI 后维持：Windows 透明窗口 bug 未修、API 周变、渠道混乱 |
| 2026-11-30 | MVP 只做"截图取字" | 先把最高频链路做到极致，其余功能暂缓 |
| 2026-11-30 | 先做基准测试再写业务代码 | GPU 在小截图场景是否划算尚未可知，用数据决定路线 |
| 2026-12-01 | 默认 CPU 推理，DirectML 可选 | 见 ADR 0006：GPU 只在多行小字快 2 倍，内存 2–4 倍、加载 5 倍、卸载后残留 150MB |
| 2026-12-01 | 识别宽度上限 640 | 见 ADR 0007：320 压扁长句（CER 0.41），1920 更慢更差 |
| 2026-12-01 | 移除 umi-bridge，直接做原生 MVP | 不再经过 Umi 界面过渡 |
| 2026-12-02 | 默认开启中西文空格后处理；阅读顺序移植 GapTree | 见 ADR 0009：平均 CER 0.066→0.050；双栏夹具 CER 0.000 |
| 2026-12-02 | 启动以外部计时为准（644 ms 中位） | 内部自报 178 ms 不含进程创建/加载器/GL 上下文，此前口径偏乐观 |
| 2026-12-02 | 托盘优先架构：常驻不建 GL 窗口；字体只读 mmap | 见 ADR 0010：空闲 75→11 MB 工作集，冷启动 644→389 ms |
| 2026-12-02 | 建立质量门禁：quality.ps1 一键门禁 + CI 并行 job + cargo-deny + unsafe 白名单 | 调研 tokio/rustls/rust-analyzer 等项目 CI 后落地，见 [quality.md](quality.md) |
| 2026-12-03 | 真实截图数据集闭环 + 本地使用埋点（usage.jsonl） | 真实数据与真实耗时是后续优化的依据；首批基线与发现见 [benchmark.md](benchmark.md) |

## 待定事项

- ~~项目许可证（MIT / Apache-2.0）~~ → ✅ 已定 MIT（2026-12-01），见 [LICENSE](../LICENSE)；PP-OCR 模型为 Apache-2.0，随发行包分发时需保留其版权声明
- git 身份为占位值（`zyh-hnu` / `zyh-hnu@users.noreply.github.com`），开源正式发布前请改成你的真实邮箱
- 默认识别语言范围（中英 / 是否含日文、繁体）
- GitHub 分支保护：把 CI 的 `ci-ok` 设为 required status check（仓库 Settings → Branches）
- 界面是否需要主题 / 深色模式
- 真实截图数据集：✅ 闭环工具链就位（采集/草稿/标注/评测/门禁，见 testing.md §3.1），首批 13 张（10 张标注）入库 test-data/screenshots；⬜ 继续积累到 30 张并覆盖高分屏（多显示器缩放比不同的机器）
- 与旧引擎 PaddleOCR-json 同图对比：旧引擎需 Python + paddlepaddle 环境重，暂缓
- ~~托盘模式不建 egui 窗口~~ → ✅ 已完成（2026-12-02，ADR 0010）：托盘优先架构落地，空闲 75→11 MB、冷启动 644→389 ms
