# 架构

## 一句话

`capture` 把屏幕像素抓进内存 → `engine` 识别成文本块 → `app` 展示并复制。图片不落地、不编码；识别引擎默认运行在按需启停的子进程里（同一个 exe 以 `--engine-worker` 启动，见 `crates/app/src/engine_proc.rs`），截图像素以原始 BGRA 帧经本机管道一次性传入，空闲退出即整体归还内存。

## 模块与依赖方向

```
┌─────────────────────────── crates/app (可执行程序) ───────────────────────────┐
│  快捷键  →  选区覆盖层  →  流程编排  →  结果弹窗  →  剪贴板                      │
│  托盘常驻 · 单实例 · 配置持久化 · 中文字体加载                                   │
└──────────────┬──────────────────────────────┬───────────────────────────────┘
               │ Frame { w, h, stride, bgra }  │ Vec<TextBlock>
┌──────────────▼──────────────┐   ┌────────────▼──────────────────────────────┐
│ crates/capture              │   │ crates/engine                              │
│ 多显示器 · DPI · 区域捕获     │   │ 预处理 → 检测 → 方向分类 → 识别 → 排版后处理  │
│ (Win32 / windows 库)        │   │ (ONNX Runtime / ort 库, CPU 或 DirectML)   │
└─────────────────────────────┘   └────────────────────────────────────────────┘

旁路：
  crates/bench         依赖 engine，命令行跑基准，不进发布包
```

依赖只能向下，不能反向：`engine` 不知道界面的存在，`capture` 不知道 OCR 的存在。

## 核心数据结构（规划，阶段 1/2 落实）

```rust
// capture 产出
pub struct Frame { pub width: u32, pub height: u32, pub stride: u32, pub bgra: Vec<u8> }

// engine 产出
pub struct TextBlock { pub quad: [Point; 4], pub text: String, pub confidence: f32 }
pub struct OcrResult { pub blocks: Vec<TextBlock>, pub text: String, pub elapsed_ms: f32 }
```

## 设计约束

1. **图片不编码**：像素缓冲直达引擎（默认经本机管道把原始 BGRA 帧交给引擎子进程，回退时在进程内直传），禁止出现 PNG/JPG 编码、base64、临时文件。
2. **内存有上限**：模型空闲一段时间后卸载；限制 ORT 线程数（默认不超过物理核心数）；大屏截图分块处理时复用缓冲区。
3. **界面不卡**：捕获在捕获线程、推理在工作线程、界面只做绘制；任何耗时操作不得在主线程同步等待。
4. **unsafe 集中且受白名单管控**：四个 crate 根都 `#![deny(unsafe_code)]`；确实要碰
   Win32 的模块用 `#![allow(unsafe_code)]` 显式豁免，每个 unsafe 块带 SAFETY 注释。
   豁免清单是 [tools/check-unsafe.ps1](../tools/check-unsafe.ps1) 里的白名单（capture 的
   grab/monitor/selection、app 的托盘/单实例/快捷键/字体等、bench 的内存计数），
   新增 unsafe 文件必须改白名单，本地与 CI 都强制检查。详见 [quality.md](quality.md)。
5. **中文可用**：egui 默认字体无 CJK，弹窗时必须加载中文字体（只读 mmap，随窗口销毁解除），否则全是方块。
6. **托盘优先（ADR 0010）**：常驻阶段不建 eframe/GL 窗口——主线程轻量 Win32 消息泵
   服务托盘；结果窗口按需创建、关窗即销毁 eframe，常驻内存回到基线。

## app 的两阶段生命周期（ADR 0010）

```
main
 ├─ 托盘阶段（常驻）：tray_loop 消息泵 ── 服务托盘/菜单 + 排空事件 channel
 │    └─ 触发：快捷键/托盘菜单 → 选区线程（capture）→ OCR 工作线程（worker）
 └─ GUI 阶段（按需）：eframe::run_native ── 结果/设置窗口
      └─ 用户关窗 → eframe 销毁（GL/字体映射释放）→ EmptyWorkingSet → 回托盘阶段
共享状态全部在 state::Controller（config/result/status/通道），eframe App 每会话重建。
```

## 关键外部依赖

| 依赖 | 版本 | 用途 | 备注 |
|---|---|---|---|
| ort | 2.0.0-rc.15 | ONNX Runtime 绑定 | 用 `load-dynamic` 运行时加载 dll，避免编译期依赖二进制；仍是候选版，API 可能变 |
| eframe / egui | 0.37 | 界面 | 托盘优先：仅结果窗口使用（ADR 0010） |
| memmap2 | 0.9 | 中文字体只读映射 | 文件页随窗口销毁释放 |
| windows | 0.62 | Win32 API | 屏幕捕获、DPI、多显示器、托盘消息泵 |
| global-hotkey | 0.10 | 全局快捷键 | 独立线程注册并跑消息循环（WM_HOTKEY 只投递给注册线程） |
| tray-icon | 0.27 | 系统托盘 | 隐藏窗口须由本线程泵消息（tray_loop） |
| arboard | 3.7 | 剪贴板 | |

版本统一在根 `Cargo.toml` 的 `[workspace.dependencies]` 管理。

## 关键决定（已落实）

- 执行提供者：默认 CPU，DirectML 作为可选"高速模式"（ADR 0006）
- 结果弹窗支持整段选中复制；逐块点击复制留待阶段 3
- 识别引擎运行在子进程（同一 exe 以 `--engine-worker` 启动，stdin/stdout 二进制帧协议），空闲 15 秒后整个子进程退出以归还 ORT 惰性保留的内存；按下快捷键时并行预热；子进程起不来时回退进程内引擎（环境变量 `FEATHEROCR_ENGINE_INPROC=1` 可强制）；快捷键默认 `Ctrl+Alt+S`，占用时回退 `Ctrl+Alt+F9` / `F9`

## 选区覆盖层坐标系

`capture::capture_selection()` 先把虚拟桌面冻结到离屏位图（GDI `BitBlt`），再创建覆盖整个虚拟桌面的置顶 Win32 窗口，最后从冻结位图直接取选区像素。进程启动时调用 `ensure_dpi_aware()`（per-monitor-v2），所有坐标均为**物理像素**；副屏负坐标由 `virtual_desktop_rect()` 处理，因此混合 DPI 下选区不会错位，且不会拍到覆盖层自身。鼠标/ESC/Enter 除窗口消息外还用 `GetAsyncKeyState` 兜底。
