# 环境搭建

> 开发完成后的清理见 [uninstall.md](uninstall.md)。

> 机器现状（2026-12-01 复检）：Windows，i7-9750H，GTX 1650 4GB（驱动 512.72），8GB 内存。
> **已有**：Git 2.53、WebView2、VS Build Tools 2022（MSVC 14.44.35207 + Windows SDK 10.0.26100.0）、模型（已下载校验）、**Rust 工具链 1.100.1 全套（rustc / cargo / rustfmt / clippy 均已装好）**、cargo 镜像（D:\cargo\config.toml 已配 rsproxy sparse）、**ONNX Runtime 两套 dll（CPU + DirectML，均已就位）**。
> **待补**：git 用户名/邮箱。其余已全部配好（Cargo 路径统一到 D 盘、rustup 镜像环境变量已补）。
> C 盘剩 19.5GB，D 盘剩 66.1GB。Rust 装到 D 盘，VS 已装在 C 盘（详见第 2 节）。
>
> **👉 接下来做：见文末「[第 7 节 接下来要干什么](#7-接下来要干什么)」**（按顺序列了剩余步骤）。

## 0. 国内快速下载方案（总览）

所有国外源都换国内镜像，一份清单搞定：

| 下载内容 | 默认源（慢） | 国内替代 | 位置 |
|---|---|---|---|
| rustup 工具链 / rustc | `static.rust-lang.org` | `https://rsproxy.cn` + `https://rsproxy.cn/rustup` | 第 1 节 |
| Cargo 依赖 crate | `crates.io` | `sparse+https://rsproxy.cn/index/` | 第 1.3 节 |
| ONNX Runtime dll | `github.com/.../releases`（实测 404） | NuGet 包（CPU 1.32.0 / DirectML 1.24.4）或 SourceForge 镜像 | 第 3 节 |
| DirectML.dll | 不在 DirectML 主包内 | NuGet 依赖包 `Microsoft.AI.DirectML 1.15.4` 的 `bin\x64-win\` | 第 3 节 |
| PP-OCR 模型 | — | ModelScope RapidAI（已下载） | 第 4 节 |

一键写入镜像配置（管理员 PowerShell，装 Rust 前执行一次）：

```powershell
[Environment]::SetEnvironmentVariable('RUSTUP_HOME', 'D:\rustup', 'User')
[Environment]::SetEnvironmentVariable('CARGO_HOME',  'D:\cargo',  'User')
[Environment]::SetEnvironmentVariable('RUSTUP_DIST_SERVER', 'https://rsproxy.cn', 'User')
[Environment]::SetEnvironmentVariable('RUSTUP_UPDATE_ROOT',  'https://rsproxy.cn/rustup', 'User')
$env:RUSTUP_HOME='D:\rustup'; $env:CARGO_HOME='D:\cargo'
$env:RUSTUP_DIST_SERVER='https://rsproxy.cn'; $env:RUSTUP_UPDATE_ROOT='https://rsproxy.cn/rustup'
New-Item -ItemType Directory -Force 'D:\cargo' | Out-Null
@'
[source.crates-io]
replace-with = 'rsproxy-sparse'
[source.rsproxy-sparse]
registry = "sparse+https://rsproxy.cn/index/"
[net]
git-fetch-with-cli = true
'@ | Set-Content -Encoding UTF8 'D:\cargo\config.toml'
```

## 1. Rust 工具链（✅ 全套已装好）

2026-12-01 实际安装结果（走 rsproxy 镜像，约 106MB，很快）：

```
rustc      1.100.1 (20ddd0171 2026-11-25)   ✅
cargo      1.100.1 (3acc79c0c 2026-11-05)   ✅
rustfmt    1.11.0-stable (20ddd01716 2026-11-25)  ✅
clippy     0.1.100 (20ddd01716 2026-11-25)         ✅
rustup     1.29.3                                  ✅
工具链位置：D:\rustup\toolchains\stable-x86_64-pc-windows-msvc
默认工具链：stable-x86_64-pc-windows-msvc（active, default）
已装组件：cargo / clippy / rust-std / rustc / rustfmt
```

`--profile minimal` 起初只包含 rustc/cargo/std，rustfmt/clippy 已通过 `rustup component add rustfmt clippy` 补装完成（项目 `rust-toolchain.toml` 也声明了这两个组件，CI 要用）。

安装时末尾曾出现 `error: rustup is not installed at 'D:\cargo'` —— 起因是 `CARGO_HOME` 指向 `D:\cargo`，但 rustup 代理当时在 `C:\Users\24730\.cargo\bin`。**工具链本身装好了**，这个报错只是提示"rustup 在 D:\cargo 下找不到自己的代理"，不影响编译。该问题已在第 7 节第 3 步彻底解决（代理已统一到 `D:\cargo\bin`、PATH 已更新，报错消失）。

### 1.1 为什么慢

`rustup-init.exe` 和它要下载的 rustc/cargo 默认都从 `static.rust-lang.org`（国外）拉取，国内经常几十 KB/s 甚至断线。**不用换安装器，只要设两个环境变量把下载源指向国内镜像即可。**

| 镜像 | RUSTUP_DIST_SERVER | RUSTUP_UPDATE_ROOT |
|---|---|---|
| RsProxy（推荐） | `https://rsproxy.cn` | `https://rsproxy.cn/rustup` |
| 清华 TUNA | `https://mirrors.tuna.tsinghua.edu.cn/rustup` | `https://mirrors.tuna.tsinghua.edu.cn/rustup/rustup` |

> 本机实测（2026-12-01）：两个镜像的 `channel-rust-stable.toml` 和 `rustc-1.100.1-x86_64-pc-windows-msvc.tar.xz`（74.2MB）都返回 200，可正常下载；官方 `static.rust-lang.org` 慢得多。

### 1.2 装到 D 盘（推荐做法）

已完成（2026-12-01）。`RUSTUP_HOME=D:\rustup`、`CARGO_HOME=D:\cargo` 已设为 User 级环境变量，工具链装在 `D:\rustup\toolchains\stable-x86_64-pc-windows-msvc`，`C:\Users\24730\.rustup` 那份不完整的残留已清理。下面是当时实际用的安装命令（留作换机/重装参考）：

```powershell
# 管理员 PowerShell；镜像只对本终端生效，先设再装
$env:RUSTUP_DIST_SERVER = 'https://rsproxy.cn'
$env:RUSTUP_UPDATE_ROOT = 'https://rsproxy.cn/rustup'

# 清掉 C 盘那份不完整的安装（确认路径无误后再执行）
Remove-Item -Recurse -Force 'C:\Users\24730\.rustup' -ErrorAction SilentlyContinue

# 从镜像装工具链到 D:\rustup（minimal 只下 rustc/cargo/std，约 150MB）
rustup toolchain install stable --profile minimal
rustup default stable
rustc --version

# 补装 CI 需要的组件（本次已执行）
rustup component add rustfmt clippy
```

如果不想删 C 盘那份，也可以先 `Copy-Item` 到 D:\rustup 再装，rustup 会检测缺失组件并只补下 rustc。

### 1.3 让 cargo 依赖也走镜像（必做，否则编译仍慢）

已完成（2026-12-01）：`D:\cargo\config.toml` 已存在，内容如下（第一次 `cargo build` 拉约 300 个 crate 会走这个镜像）。这里记录标准配置，换机/重装时照抄即可：

```toml
[source.crates-io]
replace-with = 'rsproxy-sparse'

[source.rsproxy-sparse]
registry = "sparse+https://rsproxy.cn/index/"

[net]
git-fetch-with-cli = true
```

### 1.4 可选：跳过 Visual Studio 的 20GB 安装

Rust 默认用 MSVC 链接器，要装 VS Build Tools（See 第 2 节）。如果 C 盘空间紧张，可以改用 GNU 工具链，**完全不需要 VS**：

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu --profile minimal
rustup default stable-x86_64-pc-windows-gnu
```

代价：部分 Windows 专用 crate 在 GNU 下的兼容性略差；本项目的 `ort`（动态加载 dll）、`egui`、`arboard` 均可正常工作。若后续编译报错，再切回 MSVC 即可。

项目已通过 `rust-toolchain.toml` 固定 stable 渠道，会自动带 rustfmt、clippy。但注意该文件默认指向 `stable`（MSVC 宿主）；若用 GNU 方案，需要把它改成 `stable-x86_64-pc-windows-gnu`，否则 rustup 会又去下载 MSVC 版。

## 2. MSVC 编译工具（✅ 已装好，无需操作）

2026-12-01 复检结果：

| 检查项 | 实际值 | 状态 |
|---|---|---|
| 安装位置 | `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools` | ✅ |
| MSVC 工具集 | `VC\Tools\MSVC\14.44.35207`（含 `bin\Hostx64\x64\link.exe`、`cl.exe`） | ✅ |
| Windows SDK | `10.0.26100.0`（`C:\Program Files (x86)\Windows Kits\10\Lib`） | ✅ |
| vswhere 注册 | `vswhere -all -products *` 返回空 `[]` | ⚠️ 未注册，但文件齐全 |
| `D:\BuildTools` | 只有 cache/Common 等空壳（约 0.01GB） | ⚠️ 残留，可删 |

说明：
- **vswhere 查不到不影响编译**。本机 VS 安装未写入 vswhere 的注册表项，但 MSVC 工具链和 SDK 文件都在，`cargo build` 会正常工作。`tools/check-env.ps1` 已增加"直接查文件"的兜底检测。
- 你原本想装到 `D:\BuildTools`，但实际装到了 C 盘默认路径；`D:\BuildTools` 只是安装器缓存残留（0.01GB），确认无用后可删除。
- C 盘现有 19.5GB 空闲，够用；**不要再重装 VS**。

如果以后 MSVC 检测失败需要重装，下载页与要点留存如下：

| 项 | 链接 |
|---|---|
| VS Build Tools 下载页 | https://visualstudio.microsoft.com/downloads/ （找 "Build Tools for Visual Studio"） |
| 直接下载引导程序 | https://aka.ms/vs/17/release/vs_BuildTools.exe |

要点：勾选 **"使用 C++ 的桌面开发"**（带 MSVC v143 + Windows SDK）；可选组件（CMake、ATL 等）不勾以省空间。

## 3. ONNX Runtime（推理库，必放）

Rust 的 `ort` 库本身不带二进制，需要手动准备 `onnxruntime.dll`。两套都要：

| 版本 | 用途 | NuGet 包（推荐，最稳定） | 替代下载 |
|---|---|---|---|
| DirectML 版 | 走 GTX 1650 显卡 | [Microsoft.ML.OnnxRuntime.DirectML](https://www.nuget.org/packages/Microsoft.ML.OnnxRuntime.DirectML)（最新 1.24.4） | 同上页 Download package |
| CPU 版 | 纯 CPU 跑，兼容性兜底 | [Microsoft.ML.OnnxRuntime](https://www.nuget.org/packages/Microsoft.ML.OnnxRuntime)（最新 1.32.0） | SourceForge 镜像：[v1.32.0](https://sourceforge.net/projects/onnx-runtime.mirror/files/v1.32.0/)（找 `onnxruntime-win-x64-1.32.0.zip`） |

> 为什么不用 GitHub Releases：`github.com/microsoft/onnxruntime/releases` 页面本身是公开的，但从脚本/命令行直接下载其资产（`releases/download/...`）经常返回 404 或连接中断（本机实测），而且 URL 里的版本号必须与发布完全一致，很容易写错。NuGet 的 dll 与 GitHub 发行包里的**完全同源**，且下载稳定，推荐走 NuGet。

### 取法（两套通用，以 CPU 版为例）

1. 打开 NuGet 页面 → 点右侧 **Download package**，下载 `microsoft.ml.onnxruntime.1.32.0.nupkg`（DirectML 版为 `microsoft.ml.onnxruntime.directml.1.24.4.nupkg`）。
2. 它本质是 zip：把扩展名改成 `.zip` 后解压（或用 `Expand-Archive`）。
3. 进入 `runtimes/win-x64/native/`，取出 **`onnxruntime.dll`**。

> ⚠️ **DirectML.dll 不在 DirectML 主包里**（2026-12-01 实测）：`microsoft.ml.onnxruntime.directml.1.24.4.nupkg` 解压后 `runtimes/win-x64/native/` 只有 `onnxruntime.dll`、`onnxruntime.lib`、`onnxruntime_providers_shared.dll` 三个文件。DirectML.dll 是它的**依赖包** [Microsoft.AI.DirectML 1.15.4](https://www.nuget.org/packages/Microsoft.AI.DirectML/1.15.4)，需要单独下载该包，取 `bin\x64-win\DirectML.dll`（约 17.7MB）。
>
> 另外 `C:\Windows\System32\directml.dll`（约 9.8MB）是系统自带版，版本未必与 ORT 1.24.4 匹配，**不要直接拿它顶替**。

放置位置（已加入 .gitignore，不会误提交）：

```
vendor/onnxruntime/
  README.md
  cpu/
    onnxruntime.dll                  19.65 MB  (CPU 1.32.0)
    onnxruntime_providers_shared.dll             EP 共享库，随主 dll 一起带
  directml/
    onnxruntime.dll                  16.53 MB  (DirectML 1.24.4)
    DirectML.dll                     17.67 MB  (来自 Microsoft.AI.DirectML 1.15.4)
    onnxruntime_providers_shared.dll             EP 共享库，随主 dll 一起带
```

版本差异说明：CPU 包追到 1.32.0，DirectML 包停在 1.24.4——两套 dll 版本可以不同，它们各自独立工作，不冲突。

**✅ 已就位（2026-12-01）**：上面 5 个文件均已下载、校验 SHA256 并放入对应目录。下载时产生的 3 个 `.zip` 压缩包和 3 个解压临时目录（约 1.04 GB）已清理，`vendor/onnxruntime/` 现在只剩运行必需的 dll 和 README。目录细节见 [vendor/onnxruntime/README.md](../vendor/onnxruntime/README.md)。


## 4. 模型（PP-OCRv5 mobile，必下）

模型来源是 RapidOCR 在魔搭（ModelScope）上托管的 ONNX 转换版，国内直连快。**直接运行脚本即可，无需手动下载：**

```powershell
powershell -File tools/fetch-models.ps1
```

脚本会下载下面这些文件到 `models/` 目录并校验已知的 SHA256：

| 文件 | 大小 | 链接 |
|---|---|---|
| PP-OCRv5 检测 mobile | ~4.8MB | https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/det/ch_PP-OCRv5_det_mobile.onnx |
| PP-OCRv5 识别 mobile | ~16.6MB | https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/rec/ch_PP-OCRv5_rec_mobile.onnx |
| PP-OCRv5 方向分类 mobile | <1MB | https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/cls/ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx |
| PP-OCRv5 字典（18383 字） | 37KB | https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/dict/ppocrv5_dict.txt |
| PP-OCRv4 检测 mobile（对比用） | — | https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv4/det/ch_PP-OCRv4_det_mobile.onnx |
| PP-OCRv4 识别 mobile（对比用） | — | https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv4/rec/ch_PP-OCRv4_rec_mobile.onnx |
| PP-OCRv4 字典（对比用） | 13KB | https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/ppocr_keys_v1.txt |

字典文件在 GitHub，如果连不上，可在 PaddleOCR 仓库页面手动下载：https://github.com/PaddlePaddle/PaddleOCR/tree/main/ppocr/utils/dict

## 5. 检查环境

全部装完后运行：

```powershell
powershell -File tools/check-env.ps1
```

它会逐项检查 Rust、MSVC、ONNX Runtime、模型是否就位，并列出缺失项。

## 6. 第一次构建

```powershell
cd D:\Project2026\Umi-OCR\FeatherOCR
cargo build --workspace        # 首次会下载并编译所有依赖，耐心等几分钟
cargo test --workspace
```

## 7. 接下来要干什么

按状态：第 1、2 步已完成 ✅，剩 2 步做完就能进第一次构建（且这 2 步都是可选项，不做也能编译）。

### 第 1 步：补装 rustfmt / clippy —— ✅ 已完成（2026-12-01）

```
rustup component add rustfmt clippy
rustfmt 1.11.0-stable (20ddd01716 2026-11-25)  ✅
clippy  0.1.100 (20ddd01716 2026-11-25)         ✅
```

### 第 2 步：补 DirectML.dll —— ✅ 已完成（2026-12-01）

CPU 版和 DirectML 版共 5 个 dll 已全部就位（`vendor\onnxruntime\cpu\` 和 `vendor\onnxruntime\directml\`），DirectML.dll 来自 `Microsoft.AI.DirectML 1.15.4` 包的 `bin\x64-win\DirectML.dll`（17.67MB）。下载残留的 zip 和解压目录已清理。取法留作换机/重装参考：

1. 打开 https://www.nuget.org/packages/Microsoft.AI.DirectML/1.15.4 → Download package，下载约 190MB 的 `.nupkg`。
2. 改后缀为 `.zip` 解压，取 `bin\x64-win\DirectML.dll`（约 17.7MB）。
3. 复制到 `D:\Project2026\Umi-OCR\FeatherOCR\vendor\onnxruntime\directml\DirectML.dll`。
4. 解压出的临时文件用完删掉即可。

> 不要把 `C:\Windows\System32\directml.dll`（9.8MB）拿来顶替，版本和 ORT 1.24.4 不匹配。

### 第 3 步：整理 Cargo 路径 + 补 rustup 镜像环境变量 —— ✅ 已完成（2026-12-01）

两点都已配好并验证：

1. **rustup 镜像环境变量**（User 级）已补上，将来 `rustup update` 走 rsproxy：

```
RUSTUP_DIST_SERVER  = https://rsproxy.cn
RUSTUP_UPDATE_ROOT  = https://rsproxy.cn/rustup
```

2. **Cargo 路径已统一到 D 盘**：14 个 rustup 代理已从 `C:\Users\24730\.cargo\bin` 复制到 `D:\cargo\bin`，User PATH 第 1 项也从 `C:\Users\24730\.cargo\bin` 换成了 `D:\cargo\bin`。`C:\Users\24730\.cargo\bin` 原件保留作回退（要省 C 盘可自行删除，PATH 已不再指向它）。安装时那句 `error: rustup is not installed at 'D:\cargo'` 随之消失。

**验证结果**（模拟新开终端，命令全部解析到 `D:\cargo\bin`）：

```
cargo        -> D:\cargo\bin\cargo.exe       1.100.1  ✅
rustc        -> D:\cargo\bin\rustc.exe       1.100.1  ✅
rustfmt      -> D:\cargo\bin\rustfmt.exe     1.11.0   ✅
cargo-clippy -> D:\cargo\bin\cargo-clippy.exe 0.1.100 ✅
rustup toolchain list -> stable-x86_64-pc-windows-msvc (active, default)  ✅
rustup which cargo    -> D:\rustup\toolchains\...\bin\cargo.exe  ✅
```

> 换机/重装时的操作清单（本机已做完，留作参考）：
>
> ```powershell
> [Environment]::SetEnvironmentVariable('RUSTUP_DIST_SERVER', 'https://rsproxy.cn', 'User')
> [Environment]::SetEnvironmentVariable('RUSTUP_UPDATE_ROOT',  'https://rsproxy.cn/rustup', 'User')
> New-Item -ItemType Directory -Force 'D:\cargo\bin' | Out-Null
> Copy-Item 'C:\Users\24730\.cargo\bin\*' 'D:\cargo\bin\' -Force
> # PATH：把 C:\Users\24730\.cargo\bin 换成 D:\cargo\bin
> # 重开终端后验证：Get-Command cargo -> D:\cargo\bin\cargo.exe
> ```

### 第 4 步：配置 git 身份（首次提交前）

```powershell
git config --global user.name "你的名字"
git config --global user.email "你的邮箱"
```

### 完成后验收

```powershell
powershell -File tools/check-env.ps1    # 期望：0 项缺失，exit 0
cd D:\Project2026\Umi-OCR\FeatherOCR
cargo build --workspace                  # 首次拉依赖 + 编译
cargo test --workspace
```

## 附：Git 身份

本机还没有配置 Git 的用户名和邮箱，首次提交前需要设置：

```powershell
git config --global user.name "你的名字"
git config --global user.email "你的邮箱"
```

## 附：可选工具

| 工具 | 用途 | 安装 |
|---|---|---|
| VS Code + rust-analyzer | 编码 | https://code.visualstudio.com/ ，扩展市场搜 rust-analyzer |
| cargo-deny | 依赖许可证检查 | `cargo install cargo-deny` |
| cargo-bloat | 分析二进制体积 | `cargo install cargo-bloat` |
