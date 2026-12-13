# FeatherOCR

> 轻量、快速、低内存的截图取字工具（Windows，Rust + egui + ONNX Runtime）。

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![CI](https://github.com/zyh-hnu/FeatherOCR/actions/workflows/ci.yml/badge.svg)](https://github.com/zyh-hnu/FeatherOCR/actions/workflows/ci.yml)

从 [Umi-OCR](https://github.com/hiroi-sora/Umi-OCR) 二次开发而来：保留"截图 → 识别 → 复制"的核心体验，
用 Rust 重写宿主程序，并把引擎升级到 PP-OCRv5（ONNX Runtime）。

## 目标

| 目标 | 说明 |
|---|---|
| 启动快 | 托盘就绪外部实测中位 ~51 ms（内部约 30 ms，2026-12-13 新口径：读日志判定），不依赖 Python / Qt 运行时 |
| 内存低 | **托盘常驻主进程私有约 2.7 MB**：识别引擎放在子进程，空闲 15 秒后整个子进程退出，内存整体归还系统（识别时子进程私有峰值约 118 MB）；按下快捷键即并行预热子进程 |
| 识别准 | PP-OCRv5 mobile 检测 + 识别模型，10 张夹具模型测试全过 |
| 速度快 | 截图像素不编码、不落盘（无 PNG / base64）；识别引擎在子进程里，只经本机管道传一次原始 BGRA 帧 |
| 不打断 | 小选区（≤20 万像素或 ≤40 字）识别后静默复制 + 托盘提示，大选区才弹窗 |
| 首次截图快 | 托盘就绪后后台预热模型（加载即卸载），首次截图重载成本约 370→100 ms |

## 状态

**阶段 2 完成 + 精度/易用性/内存优化 + 命令行静默 / 自适应展示 / 托盘最近截图（截图取字全流程可用，托盘优先低内存架构）** — 见 [开发进度](docs/progress.md)。

运行（开发者）：

```powershell
cargo run --release -p featherocr-app
```

托盘常驻后按 `Ctrl+Alt+S`（设置页或 `%APPDATA%\FeatherOCR\config.json` 可改）框选文字，识别结果自动复制到剪贴板并弹窗显示，可选中/重新截图。托盘菜单提供截图/设置/最近截图/退出；设置页可调快捷键、自动复制、小选区静默复制、推理设备、空闲卸载秒数、中西文空格后处理。

### 命令行（脚本 / 自动化）

```powershell
# 启动即框选一次并识别（等同按快捷键，结果弹窗）
featherocr-app.exe --ocr

# 静默：框选 → 识别 → 复制到剪贴板 → 退出（无弹窗，适合脚本）
featherocr-app.exe --ocr --silent
```

静默模式退出码：`0` 识别成功并已复制；`1` 出错（模型缺失 / 复制失败等）；`2` 用户取消了选区。
静默模式**始终使用交互式选区覆盖层**（必须人工框选），杜绝任何程序静默抓屏；它不占用单实例锁，可与常驻实例并存。
`--silent` 单独使用等价于 `--ocr --silent`。

打包发行（解压即用，约 28 MB，含模型）：

```powershell
powershell -File tools/package.ps1   # 产出 dist/FeatherOCR-<版本>-win64.zip 并解压验证
```

识别质量：10 张夹具（含 ClearType 渲染与双栏排版）模型测试全部通过，双栏按 GapTree 列主序阅读，中西文边界空格自动补齐——数据见 [基准测试](docs/benchmark.md)。

MVP 范围：**只做截图取字**（全局快捷键 → 选区 → 识别 → 弹窗 → 复制）。批量、PDF、HTTP 接口不在 MVP 内。

> ⚠️ 鼠标拖拽 / ESC 交互请在真实桌面确认（自动化环境无法注入按键消息；覆盖层与主界面渲染均已截图验证）。

## 快速开始（开发者）

环境要求：Windows x64、Rust stable（MSVC）、VS Build Tools（C++ 桌面开发）。

```powershell
# 1. 配置国内镜像（可选但推荐），详见 docs/dev-setup.md
# 2. 下载模型（PP-OCRv5/v4 mobile，含 SHA256 校验）
powershell -File tools/fetch-models.ps1

# 3. 放置 ONNX Runtime dll 到 vendor/onnxruntime/{cpu,directml}/，详见 docs/dev-setup.md 第 3 节

# 4. 检查环境
powershell -File tools/check-env.ps1

# 5. 构建与测试
cargo build --workspace
cargo test --workspace

# 6. 一键质量门（格式/clippy/测试/文档/unsafe 约束/依赖审计）
powershell -File tools/quality.ps1
```

镜像、工具链下载链接、常见坑都在 [环境搭建](docs/dev-setup.md)。

## 仓库结构

```
FeatherOCR/
├── crates/
│   ├── engine/       OCR 核心：模型加载、预处理、检测/分类/识别、排版后处理
│   ├── capture/      屏幕捕获：多显示器、DPI、区域裁剪
│   ├── app/          桌面程序：egui 界面、全局快捷键、托盘、流程编排
│   └── bench/        基准测试命令行（阶段 0 使用，长期保留做回归）
├── docs/             架构、路线图、进度、基准、环境搭建、决策记录、调研
├── models/           模型权重（不入库，脚本下载）
├── vendor/           onnxruntime.dll / DirectML.dll（不入库，手动放置）
├── test-data/        真实测试图片（不入库，可能含隐私）
├── tools/            环境检查、模型下载、打包、质量门禁等脚本
└── .github/          CI：10 项质量检查 + 每日依赖审计
```

## 文档

- [环境搭建（工具链下载链接）](docs/dev-setup.md) · [卸载指南](docs/uninstall.md)
- [开发进度](docs/progress.md) · [路线图](docs/roadmap.md) · [架构](docs/architecture.md)
- [代码质量监控](docs/quality.md) · [基准测试](docs/benchmark.md) · [决策记录](docs/decisions/) · [调研笔记](docs/research/)

## 技术栈与致谢

- [Umi-OCR](https://github.com/hiroi-sora/Umi-OCR)（MIT）— 本项目的前身，排版后处理逻辑参考了它的 `tbpu` 模块
- [PaddleOCR / PP-OCRv5](https://github.com/PaddlePaddle/PaddleOCR)（Apache-2.0）— 检测与识别模型
- [ONNX Runtime](https://github.com/microsoft/onnxruntime)（MIT）— 推理引擎
- [egui / eframe](https://github.com/emilk/egui)（MIT/Apache-2.0）— 界面
- [ort](https://github.com/pykeio/ort)（MIT）— Rust 版 ONNX Runtime 绑定

## 许可证

[MIT](LICENSE) © FeatherOCR contributors

依赖的模型与二进制有各自许可证，随发行包分发时请遵守其版权声明（见 LICENSE 末尾说明）。
