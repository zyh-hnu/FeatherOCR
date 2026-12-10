#!/usr/bin/env python3
"""汇总 int8 实验各变体结果：门禁通过数、平均 CER、加载耗时、峰值内存。"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCREENS = REPO / "test-data/screenshots"


def thresholds() -> dict[str, float]:
    thr = {}
    for txt in SCREENS.glob("*.txt"):
        m = re.search(r"#\s*cer_max=([\d.]+)", txt.read_text(encoding="utf-8"))
        if m:
            thr[txt.stem] = float(m.group(1))
    return thr


def summarize(path: Path) -> dict:
    rep = json.load(open(path, encoding="utf-8"))
    thr = thresholds()
    tot = ok = 0
    cers = []
    empty = 0
    for r in rep["images"]:
        if r["cer"] is not None:
            cers.append(r["cer"])
        if not r["text"].strip():
            empty += 1
        t = thr.get(r["name"])
        if t is not None:
            tot += 1
            if (r["cer"] if r["cer"] is not None else 1.0) <= t:
                ok += 1
    return {
        "pass": ok,
        "tot": tot,
        "empty": empty,
        "mean_cer": sum(cers) / len(cers) if cers else float("nan"),
        "load_ms": rep["load_ms"],
        "peak_ws": rep["mem_peak_mb"],
        "peak_pv": rep["private_peak_mb"],
        "after_load": rep["mem_after_load_mb"],
    }


def main() -> int:
    runs = {
        "FP32 baseline": "bench-results/int8/baseline_fp32.json",
        "int8 动态": "bench-results/int8/dynamic_int8.json",
        "int8 静态 QDQ": "bench-results/int8/static_qdq.json",
        "DML FP32": "bench-results/int8/dml_baseline_fp32.json",
        "DML int8 动态": "bench-results/int8/dml_dynamic_int8.json",
    }
    print(f'{"变体":<16} {"门禁":>6} {"空文本":>5} {"平均CER":>8} {"加载ms":>8} {"加载后WS":>9} {"峰值WS":>8}')
    for tag, rel in runs.items():
        p = REPO / rel
        if not p.exists():
            print(f"{tag:<16} (无结果)")
            continue
        s = summarize(p)
        print(
            f"{tag:<16} {s['pass']:>3}/{s['tot']:<2} {s['empty']:>5} {s['mean_cer']:>8.4f} "
            f"{s['load_ms']:>8.1f} {s['after_load']:>9.0f} {s['peak_ws']:>8.0f}"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
