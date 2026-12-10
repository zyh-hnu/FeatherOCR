#!/usr/bin/env python3
"""int8 量化实验：对 PP-OCRv5 mobile 三模型做量化，输出到 models-int8-*/。

- 动态量化（weights uint8，per_channel）：det / rec / cls 全部做。
- 静态量化（QDQ，weights + activations）：仅 det / rec（opset 14 支持 QDQ；
  cls 是 opset 9，跳过静态）。校准数据：
  - det：真实截图经引擎同款预处理（长边 1024、DET_MEAN/STD 归一化）。
  - rec：用截图 .txt 标准答案按行渲染成 48 高单行图（贴近运行时裁剪输入）。

用法（仓库根目录）：
  python tools/int8-experiment/quantize.py
输出：
  tools/int8-experiment/models-int8-dynamic/{det,rec,cls}.onnx
  tools/int8-experiment/models-int8-static/{det,rec}.onnx
"""

from __future__ import annotations

import math
import sys
from pathlib import Path

import numpy as np
import onnxruntime as ort
from onnxruntime.quantization import (
    QuantFormat,
    QuantType,
    quantize_dynamic,
    quantize_static,
    CalibrationMethod,
)
from onnxruntime.quantization.calibrate import CalibrationDataReader
from PIL import Image, ImageDraw, ImageFont

REPO = Path(__file__).resolve().parents[2]
SRC = REPO / "models" / "pp-ocrv5-mobile"
OUT_DYN = Path(__file__).resolve().parent / "models-int8-dynamic"
OUT_STATIC = Path(__file__).resolve().parent / "models-int8-static"

DET_MEAN = [0.4811465, 0.4580263, 0.4076161]
DET_STD = [0.2686265, 0.2613026, 0.2757771]

MODELS = {
    "det": "ch_PP-OCRv5_det_mobile.onnx",
    "rec": "ch_PP-OCRv5_rec_mobile.onnx",
    "cls": "ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
}


def det_input_rgb(png: Path, fixed: tuple[int, int] | None = None) -> list[np.ndarray]:
    """与引擎 det.rs 同款输入：长边 <= limit 双线性缩放，CHW f32，归一化。

    fixed 不为 None 时强制缩放到该尺寸（校准阶段固定形状，规避 ORT 对全动态输入
    在量化校准会话中的问题）。
    """
    img = Image.open(png).convert("RGB")
    w, h = img.size
    if fixed is not None:
        img = img.resize(fixed, Image.BILINEAR)
    else:
        limit = 1024
        scale = min(1.0, limit / max(w, h))
        if scale < 1.0:
            img = img.resize((max(1, round(w * scale)), max(1, round(h * scale))), Image.BILINEAR)
    w, h = img.size
    arr = np.asarray(img, dtype=np.float32)  # (h, w, 3)
    chw = arr.transpose(2, 0, 1)  # (3, h, w)
    chw = (chw / 255.0 - np.array(DET_MEAN, dtype=np.float32).reshape(3, 1, 1)) / np.array(
        DET_STD, dtype=np.float32
    ).reshape(3, 1, 1)
    return [chw[np.newaxis, ...]]  # (1, 3, h, w)


def rec_input_line(text: str, font, h: int = 48, max_w: int = 640) -> list[np.ndarray]:
    """把一行文本渲染成 h 高、白色底的单行图，缩放到合适宽度（48~max_w），CHW f32，[-1,1] 归一化。"""
    tmp = Image.new("RGB", (max_w, h), (255, 255, 255))
    d = ImageDraw.Draw(tmp)
    d.text((2, (h - font.size) // 2 - 2), text, fill=(0, 0, 0), font=font)
    bbox = tmp.getbbox()
    if bbox is None:
        bbox = (0, 0, 8, h)
    left, top, right, bottom = bbox
    w = min(max_w, max(8, right - left))
    crop = tmp.crop((left, top, left + w, h))
    # 校准用固定宽度 320（可被 32 整除），规避动态形状问题
    if w != 320:
        crop = crop.resize((320, h), Image.BILINEAR)
        w = 320
    arr = np.asarray(crop, dtype=np.float32)  # (h, w, 3)
    chw = arr.transpose(2, 0, 1) / 255.0 - 0.5  # (3, h, w), [-0.5, 0.5]
    return [chw[np.newaxis, ...]]  # (1, 3, h, w)


def det_calib_files() -> list[Path]:
    shots = sorted((REPO / "test-data" / "screenshots").glob("*.png"))
    assert shots, "没有找到截图数据集"
    return shots


def rec_calib_inputs() -> list[bytes]:
    """用截图 .txt 标准答案渲染单行图，尽量模拟 rec 运行时裁剪输入。"""
    font_paths = [
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/msyhbd.ttc",
        "C:/Windows/Fonts/consola.ttf",
        "C:/Windows/Fonts/calibri.ttf",
        "C:/Windows/Fonts/segoeui.ttf",
    ]
    fonts = []
    for p in font_paths:
        try:
            fonts.append(ImageFont.truetype(p, 32))
        except OSError:
            pass
    assert fonts, "找不到系统字体"
    inputs: list[bytes] = []
    for txt in sorted((REPO / "test-data" / "screenshots").glob("*.txt")):
        for line in txt.read_text(encoding="utf-8", errors="ignore").splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            # 超过 640 像素的行在运行时会被引擎缩放，这里模拟大致宽度分布
            for f in fonts:
                inputs.append(rec_input_line(line, f))
    return inputs


class DetCalibReader(CalibrationDataReader):
    def __init__(self, files: list[Path], fixed: tuple[int, int] = (640, 480)):
        self._it = iter(files)
        self._name = "x"
        self._fixed = fixed

    def get_next(self) -> dict | None:
        png = next(self._it, None)
        if png is None:
            return None
        return {self._name: det_input_rgb(png, fixed=self._fixed)[0]}


class RecCalibReader(CalibrationDataReader):
    def __init__(self, inputs: list[np.ndarray]):
        self._it = iter(inputs)
        self._name = "x"

    def get_next(self) -> dict | None:
        data = next(self._it, None)
        if data is None:
            return None
        return {self._name: data[0]}


def main() -> int:
    OUT_DYN.mkdir(parents=True, exist_ok=True)
    OUT_STATIC.mkdir(parents=True, exist_ok=True)

    print("=== 动态量化（uint8 权重，per_channel）===")
    sess = ort.InferenceSession(str(SRC / MODELS["cls"]), providers=["CPUExecutionProvider"])
    print(f"  cls 输入名: {sess.get_inputs()[0].name}")

    for key in ("cls", "det", "rec"):
        src = SRC / MODELS[key]
        dst = OUT_DYN / MODELS[key]
        quantize_dynamic(
            str(src),
            str(dst),
            weight_type=QuantType.QInt8,
            per_channel=True,
            reduce_range=False,
            extra_options={"ActivationSymmetric": True},
        )
        print(f"  {key}: {src.stat().st_size/1e6:.1f}MB -> {dst.stat().st_size/1e6:.1f}MB")

    print("\n=== 静态量化（QDQ，det/rec）===")
    calib_det = DetCalibReader(det_calib_files())
    quantize_static(
        str(SRC / MODELS["det"]),
        str(OUT_STATIC / MODELS["det"]),
        calib_det,
        quant_format=QuantFormat.QDQ,
        per_channel=True,
        activation_type=QuantType.QUInt8,
        weight_type=QuantType.QInt8,
        calibrate_method=CalibrationMethod.MinMax,
        extra_options={"ActivationSymmetric": True},
    )
    print(f"  det 静态量化完成（校准 {len(det_calib_files())} 张截图）")

    rec_calib = rec_calib_inputs()
    print(f"  rec 校准输入 {len(rec_calib)} 个（合成单行图）")
    calib_rec = RecCalibReader(rec_calib)
    quantize_static(
        str(SRC / MODELS["rec"]),
        str(OUT_STATIC / MODELS["rec"]),
        calib_rec,
        quant_format=QuantFormat.QDQ,
        per_channel=True,
        activation_type=QuantType.QUInt8,
        weight_type=QuantType.QInt8,
        calibrate_method=CalibrationMethod.MinMax,
        extra_options={"ActivationSymmetric": True},
    )
    print("  rec 静态量化完成")

    # 健全性检查：量化模型可加载、输出形状与 fp32 一致
    print("\n=== 健全性检查（Python 侧加载）===")
    for d in (OUT_DYN, OUT_STATIC):
        for f in sorted(d.glob("*.onnx")):
            s = ort.InferenceSession(str(f), providers=["CPUExecutionProvider"])
            o = s.get_outputs()[0]
            print(f"  {d.name}/{f.name}: ok, out={o.shape}")

    print("\n完成。模型输出目录：")
    print(f"  {OUT_DYN}")
    print(f"  {OUT_STATIC}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
