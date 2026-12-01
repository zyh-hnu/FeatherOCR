# 卸载指南

> 对象：FeatherOCR 开发环境（Rust 工具链、MSVC 编译工具、ONNX Runtime、模型）。
> 提醒：以下操作**全部不可恢复**，请确认开发已结束、代码已提交（建议已推到 GitHub）再执行。

## 0. 卸载前先做的事

1. 提交并推送代码：
   ```powershell
   cd D:\Project2026\Umi-OCR\FeatherOCR
   git add -A; git commit -m "项目完成"; git push
   ```
2. 如需保留基准数据：把 `bench-results/`（若存在）和 [docs/benchmark.md](../docs/benchmark.md) 拷贝到别处。
3. 以下步骤**从大到小**卸载，顺序不要反。

---

## 1. Visual Studio（MSVC 编译工具）

上次安装方式不同，走对应路径：

### 情况 A：装了 VS Build Tools（本机实际装在这里）
本机 2026-12-01 复检：主程序在 `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools`（MSVC 14.44.35207 + SDK 10.0.26100.0），`D:\BuildTools` 只有约 0.01GB 的安装器缓存残留。

1. `设置 → 应用 → 已安装的应用`，找到 **Visual Studio Build Tools 2022** → 卸载（或在其上方点"卸载"）。
2. 卸载后确认 `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools` 已删除；`D:\BuildTools` 的缓存残留也可手动删除。

### 情况 B：装了 Visual Studio Community（快速安装选 1 时用的那个）
1. 同样在"已安装的应用"里卸载 **Visual Studio Community 2022**（约 20GB，卸载较久）。
2. 卸载完打开 `C:\Program Files (x86)\Microsoft Visual Studio\Installer` 里的 `setup.exe`，在 **修改 → 卸载** 页把残留的共享组件清掉（可选）。

### 验证
```powershell
& "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath
# 无输出 = 已卸干净
# 本机 vswhere 可能本来就是空的（未注册），再直查文件确认：
Test-Path 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC'
# 返回 False 才是真的卸干净
```

---

## 2. Rust 工具链（rustup + cargo + rustc）

```powershell
rustup self uninstall
```

- 这条命令会删除全部工具链、rustup 本体，并移除其对 PATH 的修改（`C:\Users\<你的用户名>\.cargo\bin`）。
- 如果提示找不到 `rustup`（PATH 已失效），直接手动删两个目录：
  ```powershell
  Remove-Item -Recurse -Force "$env:USERPROFILE\.rustup"
  Remove-Item -Recurse -Force "$env:USERPROFILE\.cargo"
  ```

### 清理环境变量
1. 如果当初按文档设置了 `RUSTUP_HOME` / `CARGO_HOME`（装到 D:\rustup、D:\cargo 那种情况）：
   `设置 → 系统 → 关于 → 高级系统设置 → 环境变量`，在"用户变量"中**删除这两个变量**，并删除对应的 D:\rustup、D:\cargo 目录。
2. 如果设置了 `ORT_DYLIB_PATH`（一般在代码里配，不设环境变量），同样在这里删掉。
3. 检查用户 Path 变量里是否残留 `...\.cargo\bin`，有则删除。

### 验证
```powershell
rustc --version   # 应提示不是内部命令（或 Command not found）
Test-Path "$env:USERPROFILE\.rustup"   # False
```

---

## 3. 模型与 ONNX Runtime（项目内文件）

这两个都在项目目录里，删项目时一并没了；想先单独删也行：

```powershell
Remove-Item -Recurse -Force "D:\Project2026\Umi-OCR\FeatherOCR\models"
Remove-Item -Recurse -Force "D:\Project2026\Umi-OCR\FeatherOCR\vendor\onnxruntime"
```

---

## 4. FeatherOCR 项目本身（可选）

```powershell
Remove-Item -Recurse -Force "D:\Project2026\Umi-OCR\FeatherOCR"
```

> 注意：这只删 FeatherOCR。上游 Umi-OCR 克隆（`D:\Project2026\Umi-OCR` 的其他内容）不受影响；如果连它也要删（`Remove-Item -Recurse -Force D:\Project2026\Umi-OCR`），请确认不再需要。

---

## 5. 验收清单

| 检查项 | 命令 | 期望 |
|---|---|---|
| Rust | `rustc --version` | 命令不存在 |
| MSVC | `Test-Path 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC'` | False（vswhere 本机不可靠，以直查文件为准） |
| RUSTUP_HOME / CARGO_HOME | `$env:RUSTUP_HOME` | 空 |
| C 盘空间 | `Get-PSDrive C` | 归还约 2-3GB（Rust）+ 20GB（VS Community，若装了） |

## 附：如果只是"换个电脑"，不完全卸载

直接把 `D:\rustup`、`D:\cargo`（本机 RUSTUP_HOME / CARGO_HOME 的实际位置）和 `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools`（若保留 MSVC）拷贝到新机器，重设环境变量即可复用，不必重装（不保证兼容，仅供参考）。
