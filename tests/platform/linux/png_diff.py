#!/usr/bin/env python3
# @author kongweiguang
# 截图差异辅助：用本机既有 Pillow 比较两张 PNG 的差异像素与包围盒，
# 让 Xvfb 真实渲染变化成为可记录的数据证据；不依赖缺失的 OCR 或 ImageMagick。
import json
import sys
from PIL import Image, ImageChops

if len(sys.argv) != 3:
    print("用法: png_diff.py <before.png> <after.png>", file=sys.stderr)
    raise SystemExit(2)

before = Image.open(sys.argv[1]).convert("RGB")
after = Image.open(sys.argv[2]).convert("RGB")
if before.size != after.size:
    result = {
        "comparable": False,
        "before": list(before.size),
        "after": list(after.size),
    }
else:
    diff = ImageChops.difference(before, after)
    bbox = diff.getbbox()
    gray = diff.convert("L")
    histogram = gray.histogram()
    changed = sum(histogram[1:])
    total = before.size[0] * before.size[1]
    result = {
        "comparable": True,
        "size": list(before.size),
        "bbox": list(bbox) if bbox else None,
        "changedPixels": changed,
        "changedRatio": round(changed / total, 6) if total else 0,
        "extrema": list(diff.getextrema()),
    }
print(json.dumps(result, ensure_ascii=False))
