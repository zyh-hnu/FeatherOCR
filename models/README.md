# 模型目录

模型权重体积大，**不入 Git**（见根 `.gitignore`）。运行 `powershell -File tools\fetch-models.ps1` 自动下载。

| 目录 | 内容 | 用途 |
|---|---|---|
| `pp-ocrv5-mobile/` | 检测 + 识别 + 方向分类 + 字典 | 默认引擎 |
| `pp-ocrv4-mobile/` | 检测 + 识别 + 字典 | 基准对比用 |

## 文件清单（下载后应存在）

```
pp-ocrv5-mobile/
  ch_PP-OCRv5_det_mobile.onnx                     ~4.8 MB  文本检测
  ch_PP-OCRv5_rec_mobile.onnx                     ~16.6 MB 文本识别
  ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx  <1 MB    文本行 0°/180° 方向分类
  ppocrv5_dict.txt                                 37 KB    18383 个字符的识别字典
pp-ocrv4-mobile/
  ch_PP-OCRv4_det_mobile.onnx
  ch_PP-OCRv4_rec_mobile.onnx
  ppocr_keys_v1.txt                                13 KB    6623 个字符
```

## 许可

模型来自 [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR)，Apache-2.0 许可。
若随发行包分发模型，必须附带其版权声明和许可证文本。
