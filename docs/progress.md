# 开发进度

> 每次开工前先看这里。状态：⬜ 未开始 · 🔧 进行中 · ✅ 完成 · ⏸ 暂缓

## 当前阶段：阶段 0 — 工具链与基准测试 🔧（环境已就绪，基准未跑）

## 阶段总览

| 阶段 | 内容 | 状态 | 验收标准 |
|---|---|---|---|
| 0 | 安装工具链；基准测试：旧引擎 vs ORT CPU vs ORT DirectML | 🔧 | [roadmap.md](roadmap.md) 阶段 0 |
| 1 | Rust 引擎内核 + Umi-OCR 插件桥接，可在 Umi 界面里用 | ⬜ | 在 Umi-OCR 界面里识别成功，速度/内存数据达标 |
| 2 | 原生界面 MVP：快捷键 → 选区 → 识别 → 弹窗 → 复制 | ⬜ | 截图到出字全流程可用 |
| 3 | 补齐：批量、PDF、HTTP 接口、二维码、多语言、设置 | ⏸ | 按 MVP 使用后的反馈再定优先级 |

## 阶段 0 任务清单

- [x] 安装 Rust 工具链（1.100.1 全套）+ VS Build Tools（MSVC 14.44.35207）
- [x] 运行 `tools/check-env.ps1`，除 git 身份外全部通过（git 身份属开源发布准备，非编译必需）
- [x] 放置 ONNX Runtime dll（CPU 1.32.0 + DirectML 1.24.4 + DirectML.dll 1.15.4），安装垃圾已清理
- [x] 下载模型：PP-OCRv5 mobile det/rec/cls + 字典，PP-OCRv4 mobile det/rec + 字典（`tools/fetch-models.ps1`，SHA256 已校验）
- [ ] 收集测试图片到 `test-data/screenshots/`（至少 30 张真实截图，覆盖小区域 / 整屏 / 高分屏）
- [ ] 实现 `featherocr-bench`
- [ ] 跑基准，结论写入 [benchmark.md](benchmark.md)
- [ ] 根据数据决定：是否保留 GPU 路线；默认模型选 v5 还是 v4

## 已做的决定

| 日期 | 决定 | 原因 |
|---|---|---|
| 2026-11-30 | 用 Rust 重写宿主程序 | 内存、启动、打包、可维护性全面优于 Python + PySide2；推理性能与 C++ 持平且更安全 |
| 2026-11-30 | 引擎换成 ONNX Runtime + PP-OCRv5 mobile | 准确率提升靠模型；ORT 体积小、可走 CPU 或 DirectML |
| 2026-11-30 | 界面用 egui（纯 Rust） | 内存最低；放弃 Tauri（多约 100MB webview 进程） |
| 2026-11-30 | MVP 只做"截图取字" | 先把最高频链路做到极致，其余功能暂缓 |
| 2026-11-30 | 先做基准测试再写业务代码 | GPU 在小截图场景是否划算尚未可知，用数据决定路线 |

## 待定事项

- ~~项目许可证（MIT / Apache-2.0）~~ → ✅ 已定 MIT（2026-12-01），见 [LICENSE](../LICENSE)；PP-OCR 模型为 Apache-2.0，随发行包分发时需保留其版权声明
- git 身份为占位值（`zyh-hnu` / `zyh-hnu@users.noreply.github.com`），开源正式发布前请改成你的真实邮箱
- 默认识别语言范围（中英 / 是否含日文、繁体）
- 界面是否需要主题 / 深色模式
