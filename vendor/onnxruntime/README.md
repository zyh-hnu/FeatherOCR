# ONNX Runtime 二进制目录

`onnxruntime.dll` 不入库（见根 `.gitignore`），手动放置。来源与取法见 [docs/dev-setup.md 第 3 节](../../docs/dev-setup.md)。

## 当前内容（✅ 2026-12-01 已就位）

```
vendor/onnxruntime/
  README.md
  cpu/
    onnxruntime.dll                  19.65 MB   CPU 版（NuGet Microsoft.ML.OnnxRuntime 1.32.0）
    onnxruntime_providers_shared.dll             EP 共享库，随主 dll 一起带
  directml/
    onnxruntime.dll                  16.53 MB   DirectML 版（NuGet Microsoft.ML.OnnxRuntime.DirectML 1.24.4）
    DirectML.dll                     17.67 MB   来自 NuGet Microsoft.AI.DirectML 1.15.4 的 bin\x64-win\
    onnxruntime_providers_shared.dll             EP 共享库，随主 dll 一起带
```

- 两套 dll 版本不同但各自独立工作，不冲突：CPU 版走纯 CPU 兜底，DirectML 版走 GTX 1650。
- `DirectML.dll` 不在 DirectML 主包里，需单独下 `Microsoft.AI.DirectML` 依赖包；不要把 `C:\Windows\System32\directml.dll`（9.8MB）拿来顶替。
- 下载时产生的 `.zip` 和解压临时目录已清理，本目录只留运行必需文件。

## 运行时加载

程序通过 `ort` 库的 `load-dynamic` 在运行时加载，路径由 `ORT_DYLIB_PATH` 环境变量或程序内配置指定。

- 走 CPU：指向 `cpu\onnxruntime.dll`
- 走 DirectML：指向 `directml\onnxruntime.dll`（同目录需能找到 `DirectML.dll`）
