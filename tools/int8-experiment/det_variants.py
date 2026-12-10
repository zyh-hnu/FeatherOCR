#!/usr/bin/env python3
"""det 静态量化变体试验：QOperator vs QDQ × MinMax vs Entropy。"""

from __future__ import annotations

import sys
from pathlib import Path

import numpy as np
import onnxruntime as ort
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
from quantize import det_input_rgb, DET_MEAN, DET_STD
from onnxruntime.quantization import (
    CalibrationMethod,
    QuantFormat,
    QuantType,
    quantize_static,
)
from onnxruntime.quantization.calibrate import CalibrationDataReader

REPO = Path(__file__).resolve().parents[2]


class R(CalibrationDataReader):
    def __init__(self, files):
        self.it = iter(files)
        self.name = "x"

    def get_next(self):
        p = next(self.it, None)
        return None if p is None else {self.name: det_input_rgb(p, fixed=(640, 480))[0]}


def main() -> int:
    files = sorted((REPO / "test-data/screenshots").glob("*.png"))
    src = REPO / "models/pp-ocrv5-mobile/ch_PP-OCRv5_det_mobile.onnx"

    img = Image.open(REPO / "test-data/screenshots/shot_20261203_100135_1920x60.png").convert("RGB")
    im = img.resize((640, 480), Image.BILINEAR)
    arr = np.asarray(im, dtype=np.float32).transpose(2, 0, 1)
    x = ((arr / 255.0 - np.array(DET_MEAN).reshape(3, 1, 1)) / np.array(DET_STD).reshape(3, 1, 1))[
        None
    ].astype(np.float32)

    variants = [
        ("QOperator_minmax", dict(quant_format=QuantFormat.QOperator, calibrate_method=CalibrationMethod.MinMax)),
        ("QDQ_entropy", dict(quant_format=QuantFormat.QDQ, calibrate_method=CalibrationMethod.Entropy)),
        ("QOperator_entropy", dict(quant_format=QuantFormat.QOperator, calibrate_method=CalibrationMethod.Entropy)),
    ]
    for tag, kw in variants:
        out = Path(__file__).resolve().parent / f"_dbg_{tag}.onnx"
        quantize_static(
            str(src),
            str(out),
            R(files),
            per_channel=False,
            activation_type=QuantType.QUInt8,
            weight_type=QuantType.QInt8,
            **kw,
        )
        s = ort.InferenceSession(str(out), providers=["CPUExecutionProvider"])
        y = s.run(None, {"x": x})[0]
        print(f"{tag}: max={y.max():.4f} mean={y.mean():.5f} >0.5={(y > 0.5).sum()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
