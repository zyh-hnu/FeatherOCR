# int8 量化实验（2026-12-08）

验证 `docs/benchmark.md` 中「后续优化方向：int8 量化模型」是否可行。
结论：**int8 不可行**（静态量化输出错误；动态量化精度下降且 CPU 上严重变慢，
DML 上无收益）。维持 FP32 模型。

## 实验设置

- 模型：PP-OCRv5 mobile 三件套（det / rec / cls）。
- 工具链：onnxruntime Python 1.32.0 量化 API；引擎侧 vendor CPU ORT 1.32.0、
  DML ORT 1.24.4（`featherocr-bench`，参数与基线一致：limit=1024，repeat=5，CPU）。
- 数据：`test-data/screenshots` 21 张真实截图（与 docs/benchmark.md 相同）。
- 门禁：逐图 `# cer_max=` 阈值（testing.md §3.1 同款判定）。

## 量化为方案

| 方案 | 说明 |
|---|---|
| 动态（per_channel） | det/rec/cls 全做；权重 QInt8 per_channel；ActivationSymmetric |
| 动态（per_tensor） | rec 变体，对照 |
| 静态 QDQ（MinMax） | det/rec；固定 640×480 / 320 宽校准输入；QUInt8 act / QInt8 w |
| 静态 QDQ（Entropy） | 校准阶段 ORT BFC arena 崩溃，未产出 |
| 静态 QOperator（MinMax） | det 变体，同样全零 |

## 结果

### CPU 与 DirectML

| 变体 | 门禁通过 | 空文本图 | 平均 CER | 模型加载 | 加载后工作集 | 峰值工作集 |
|---|---|---|---|---|---|---|
| FP32 基线（CPU） | 7/20 | 0 | 0.8101 | 696 ms | 92 MB | 354 MB |
| int8 动态（CPU） | 6/20 | 3 | 0.9196 | 343 ms | 81 MB | 393 MB |
| int8 静态 QDQ（CPU） | 5/20* | 20 | 1.0000 | 654 ms | 71 MB | 183 MB |
| FP32（DML） | 7/20 | 0 | 0.8101 | 3195 ms | 172 MB | 262 MB |
| int8 动态（DML） | 6/20 | 2 | 0.9150 | 1813 ms | 176 MB | 270 MB |

\* 静态 det 输出全零 → 20/21 图无任何文本（空文本），CER=1.0 仅因阈值 1.0 而「通过」，
实际等于不可用。

### 精度细节（Python 侧，等价预处理）

- **rec 单行 CER**：FP32 0.4575，动态 per_channel 0.5501（+20%），静态 QDQ 0.9956（几乎全错）。
- **det 分数图**：FP32 在 1920×60 上 >0.5 像素 369；动态 int8 只剩 133（漏检）；
  静态 QDQ 全零。

### 速度（CPU，Rust 引擎端到端）

| 阶段 | FP32 | 动态 int8 | 退化 |
|---|---|---|---|
| det | 10–310 ms | 47–1114 ms | ~4× |
| rec 推理 | 32–1916 ms | 86–11110 ms | ~10× |

per_tensor 与 per_channel 同样慢（Python 侧 263 vs 24 ms/行）。

## 结论

1. **静态量化不可用**：onnxruntime 1.32 对 PP-OCRv5 mobile 图结构（ConvTranspose/Resize/
   GlobalAveragePool 等）量化后输出错误；尝试了 QDQ/QOperator × MinMax/Entropy ×
   per_channel/per_tensor 均失败。
2. **动态量化精度下降明显**：det 漏检加剧、rec 平均 CER +20%（CPU 与 DML 一致）。
3. **动态量化在 CPU 上大幅变慢**：ORT CPU 整数算子（MatMulInteger/ConvInteger）对这些
   形状与 batch 无优化路径，rec 反而慢 ~10×。
4. **DML 上无收益**：int8 动态在 DML 上精度同样下降，且 DML 本身启动/常驻开销大
   （决策 0006 已知），加载后工作集 176 MB vs CPU 81 MB。
5. **内存收益有限**：模型文件 22→6 MB，但进程工作集仅 92→81 MB，峰值反升（int8 缓冲）。
6. 维持 `docs/benchmark.md` 中优化方向判定：**int8 关闭**；如未来仍想压缩体积，
   应评估 PP-OCRv4/PP-OCRv5 官方的「已量化」发布模型（Paddle 官方 int8 出品），
   而非自量化。

## 产出/位置

- 量化/校验脚本：`tools/int8-experiment/`（quantize.py、rec_check.py、det_variants.py、summarize.py）
- 量化模型（未入库）：`tools/int8-experiment/models-int8-*`、`models/pp-ocrv5-mobile-int8-*`
- bench 结果：`bench-results/int8/*.json / .log`
