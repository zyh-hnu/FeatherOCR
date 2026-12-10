#!/usr/bin/env python3
"""rec 模型 int8 对比：fp32 vs 动态(per_channel) vs 动态(per_tensor) vs 静态 QDQ。

用截图 .txt 标准答案渲染单行图（与 quantize.py 相同逻辑），CTC greedy 解码，
输出 CER 与平均推理毫秒。
"""

from __future__ import annotations

import sys
import time
from pathlib import Path

import numpy as np
import onnxruntime as ort
from PIL import Image, ImageDraw, ImageFont

REPO = Path(__file__).resolve().parents[2]

DICT_PATH = REPO / "models" / "pp-ocrv5-mobile" / "ppocrv5_dict.txt"
CHAR_DICT = [c.strip("\r\n") for c in DICT_PATH.read_text(encoding="utf-8").splitlines()]
# PP-OCRv5 rec 输出宽度 18385 = 1(blank) + 18384；blank 位于索引 0
BLANK = 0

MODELS = {
    "fp32": REPO / "models/pp-ocrv5-mobile/ch_PP-OCRv5_rec_mobile.onnx",
    "dyn_perch": REPO / "tools/int8-experiment/models-int8-dynamic/ch_PP-OCRv5_rec_mobile.onnx",
    "static": REPO / "tools/int8-experiment/models-int8-static/ch_PP-OCRv5_rec_mobile.onnx",
}


def render_line(text: str, font, h: int = 48, max_w: int = 640) -> np.ndarray:
    tmp = Image.new("RGB", (max_w, h), (255, 255, 255))
    d = ImageDraw.Draw(tmp)
    d.text((2, (h - font.size) // 2 - 2), text, fill=(0, 0, 0), font=font)
    bbox = tmp.getbbox()
    if bbox is None:
        return None
    left, top, right, _ = bbox
    w = min(max_w, max(8, right - left))
    crop = tmp.crop((left, top, left + w, h))
    arr = np.asarray(crop, dtype=np.float32).transpose(2, 0, 1) / 255.0 - 0.5
    return arr[np.newaxis, ...]  # (1,3,h,w)


def ctc_decode(logits: np.ndarray) -> str:
    # logits: (T, C) 或 (1, T, C)；类 0 = blank，类 k(k>=1) → CHAR_DICT[k-1]
    if logits.ndim == 3:
        logits = logits[0]
    ids = logits.argmax(axis=1)
    out = []
    prev = -1
    for i in ids:
        if i != prev and i != BLANK and 1 <= i <= len(CHAR_DICT):
            out.append(CHAR_DICT[i - 1])
        prev = i
    return "".join(out)


def edit_distance(a: str, b: str) -> int:
    dp = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        ndp = [i] + [0] * len(b)
        for j, cb in enumerate(b, 1):
            ndp[j] = min(ndp[j - 1] + 1, dp[j] + 1, dp[j - 1] + (ca != cb))
        dp = ndp
    return dp[-1]


def main() -> int:
    fonts = []
    for p in ["C:/Windows/Fonts/msyh.ttc", "C:/Windows/Fonts/msyhbd.ttc",
              "C:/Windows/Fonts/consola.ttf", "C:/Windows/Fonts/segoeui.ttf"]:
        try:
            fonts.append(ImageFont.truetype(p, 32))
        except OSError:
            pass

    lines: list[str] = []
    for txt in sorted((REPO / "test-data/screenshots").glob("*.txt")):
        for line in txt.read_text(encoding="utf-8", errors="ignore").splitlines():
            line = line.strip()
            if line and not line.startswith("#"):
                lines.append(line)
    lines = lines[:500]

    inputs = [(line, render_line(line, f)) for line in lines for f in fonts[:2]
              if render_line(line, f) is not None]
    print(f"样本 {len(inputs)} 个（{len(lines)} 行 GT × {2} 字体）")

    for tag, path in MODELS.items():
        if not path.exists():
            print(f"{tag}: 缺失 {path}")
            continue
        sess = ort.InferenceSession(str(path), providers=["CPUExecutionProvider"])
        total_cer = 0.0
        n = 0
        t0 = time.perf_counter()
        for gt, x in inputs:
            logits = sess.run(None, {"x": x})[0]
            hyp = ctc_decode(logits)
            total_cer += edit_distance(gt, hyp) / max(1, len(gt))
            n += 1
        dt = (time.perf_counter() - t0) / n * 1000
        print(f"{tag:<11} 平均CER={total_cer / n:.4f}  平均耗时={dt:.1f} ms/行")

    return 0


if __name__ == "__main__":
    sys.exit(main())
