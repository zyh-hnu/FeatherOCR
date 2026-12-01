# Umi-OCR 源码分析笔记

> 来源：https://github.com/hiroi-sora/Umi-OCR （main，83173ef，2025-11-20），本地克隆在 `D:\Project2026\Umi-OCR`。
> 用途：移植排版后处理、实现插件桥接、避免重蹈的坑。行号对应上述提交。

## 架构

- 仓库里**没有 OCR 引擎**。`UmiOCR-data/py_src/ocr/` 只有 `tbpu`（排版后处理）、`output`（输出格式）、`api`（插件接口）。
- 引擎是插件：`UmiOCR-data/plugins/<name>/__init__.py` 导出 `PluginInfo = {"group","global_options","local_options","api_class"}`；
  由 `py_src/plugins_controller/plugins_controller.py` 加载，`py_src/ocr/api/__init__.py` 的 `initOcrPlugins` / `getApiOcr(apiKey, argd)` 取用。
- 官方引擎插件 `win_linux_PaddleOCR-json`（源码在 https://github.com/hiroi-sora/Umi-OCR_plugins ）：
  `PPOCR_umi.py` 的 `Api` 类启动 C++ 子进程 `PaddleOCR-json.exe`，stdin/stdout 传 JSON，图片为 base64 PNG。
- `PaddleOCR-json`：PaddleOCR 2.6/2.8 cpp_infer，PP-OCRv3/v4，MKLDNN，纯 CPU，建议内存 2000MB，模型加载约 0.6s。

## 值得移植的部分

| 模块 | 路径 | 说明 |
|---|---|---|
| 排版后处理 | `py_src/ocr/tbpu/`（`parser_tools/gap_tree.py` 305 行等） | 按阅读顺序合并文本块、段落切分。纯算法，约 1000 行，需人工移植到 Rust `engine::layout` |

## 已识别的宿主侧问题（FeatherOCR 中要避免）

1. **主线程硬等**：`py_src/image_controller/screenshot_controller.py:26-27` 在 Qt 主线程 `time.sleep(wait)`，默认 0.2s（`qt_res/qml/Configs/GlobalConfigs.qml:193`），截图时界面卡住。
2. **图片多次转换**：QPixmap → PNG 编码（`image_provider.py:86-99`）→ base64 → 管道 → 引擎解码。
3. **单线程串行 + 回调阻塞**：`py_src/mission/mission.py:190-269` 一个工作线程跑所有任务，结果回调也在同一线程；`mission.py:255` `msnList.pop(0)` 是 O(n)。
4. **内存管理粗暴**：引擎进程 RSS 超限或空闲后直接重启 exe 重载模型。

## 插件管道协议（阶段 1 桥接时要逐项核对）

参考 `PPOCR_umi.py`。要点：
- 请求含 `image_dict.image_base64`，以及 `limit_side_len` 等选项
- 响应 `code` 101 表示成功；`pr` 是文本块列表（框坐标 + 文本 + 置信度）
- 具体字段名、错误码以源码为准

## 参考

- PaddleOCR-json：https://github.com/hiroi-sora/PaddleOCR-json
- 插件列表：https://github.com/hiroi-sora/Umi-OCR_plugins
- PP-OCRv5 文档：https://www.paddleocr.ai/latest/en/version3.x/algorithm/PP-OCRv5/PP-OCRv5.html
