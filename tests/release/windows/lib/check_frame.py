# @author kongweiguang
"""只分析本次私有桌面保存的 PNG。Python 需有 OpenCV 和 NumPy，不连接桌面或相机。"""

import json
import sys
from pathlib import Path

import cv2
import numpy as np

# 下组排除即时命令，按结构化类型、text + url 分享能力或精确关键词匹配，末尾追加插件中心。
# 两个即时场景在各自插件刚安装时执行，离线算式和普通文本则在六包齐备后执行。
LAYOUTS = {
    # 即时行、直接命中数、可用动作数（含插件中心）
    "zero": (False, 2, 1),
    "calculator": (True, 0, 2),
    "code-helper": (True, 0, 1),  # Base64 即时解码，二维码还未安装
    "wx": (False, 2, 2),
    "six": (True, 0, 3),  # 计算稿纸、生成二维码、插件中心
    "six-text": (False, 0, 2),  # 停用探针，仅生成二维码、插件中心
    "probe": (False, 1, 3),  # 精确关键词让探针同时出现在直接命中和下组
}


def check_grid(gray, layout, expected):
    """按每行八列核对标题、唯一选中和分组高度，单行布局沿用启动器的最小窗口高度。"""
    instant, results, actions = LAYOUTS[layout]
    selected = []
    occupied = {}
    y = 84  # 顶栏 60 + 组标题 24
    if instant:
        # 只检查结果区确有字形；非空白行、选中底色本身不能冒充即时结果。
        result = gray[y + 10:y + 48, 430:730].astype(float)
        background = float(np.median(gray[y + 4:y + 12, 5:11]))
        if np.count_nonzero(np.abs(result - background) > 48) < 20:
            raise ValueError("即时结果值区域为空")
        if abs(float(np.median(gray[y + 4:y + 12, 260:520])) - background) > 18:
            selected.append("instant")
        y += 58 + 14 + 24
    for group, count in (("result", results), ("action", actions)):
        if not count:
            continue
        cells = []
        rows = (count + 7) // 8
        if y + rows * 88 > gray.shape[0]:
            raise ValueError(f"{group} 缺行或截图裁切，客户区高度 {gray.shape[0]}")
        for index in range(rows * 8):
            top = y + index // 8 * 88
            left = 16 + index % 8 * 96
            cell = gray[top:top + 88, left:left + 96]
            fill = float(np.median(cell[14:42, 9:17]))
            edge = float(np.median(gray[top + 14:top + 42, 5:11]))
            if abs(fill - edge) > 18:
                selected.append(f"{group}{index + 1}")
            if np.count_nonzero(np.abs(cell[51:83, 6:90].astype(float) - fill) > 48) > 12:
                cells.append(index + 1)
        if cells != list(range(1, count + 1)):
            raise ValueError(f"{group} 期望连续 {count} 格，实际 {cells}")
        occupied[group] = count
        y += rows * 88 + 14 + 24
    # 扣除末尾虚拟组间距及标题，补上底部留白，再应用 launcher-view 的 MIN_WINDOW_HEIGHT。
    expected_height = max(200, y - 38 + 16)
    if abs(gray.shape[0] - expected_height) > 8:
        raise ValueError(f"{layout} 有额外分组或布局变化，客户区高度 {gray.shape[0]}")
    if selected != [expected]:
        raise ValueError(f"{layout} 期望唯一选中 {expected}，实际 {selected}")
    return {"selected": selected[0], "cells": occupied}


def selected_grid_rect(gray):
    """由同帧边缘背景及选中块面积反推单元格，无需固定 DPI、窗口像素或临时坐标。"""
    height, width = gray.shape
    rows = gray[int(height * 0.3):int(height * 0.95)]
    border = np.concatenate((rows[:, int(width * 0.01):int(width * 0.02)].ravel(),
                             rows[:, int(width * 0.96):int(width * 0.98)].ravel()))
    background = float(np.median(border))
    mask = np.uint8(np.abs(gray.astype(np.int16) - background) > 20)
    _, _, stats, _ = cv2.connectedComponentsWithStats(mask)
    candidates = []
    for x, y, cell_width, cell_height, area in stats:
        if (0.07 * width < cell_width < 0.20 * width and
                0.12 * height < cell_height < 0.50 * height and
                area / (cell_width * cell_height) > 0.45):
            candidates.append((int(x), int(y), int(cell_width), int(cell_height), int(area)))
    if len(candidates) != 1:
        raise ValueError(f"未找到唯一的网格选中底色，候选数={len(candidates)}")
    return candidates[0][:4]


def check_wx_grid(gray, reference, expected):
    """以零插件时选中的插件中心为同尺寸参照，推导行列并拒绝新增即时组。"""
    if reference is None or reference.shape != gray.shape:
        raise ValueError("wx 与零插件参照的客户区尺寸不同，可能出现额外分组")
    ref_x, ref_y, ref_w, ref_h = selected_grid_rect(reference)
    x, y, width, height = selected_grid_rect(gray)
    if ref_x >= ref_w / 2 or abs(width - ref_w) > ref_w * 0.2 or abs(height - ref_h) > ref_h * 0.2:
        raise ValueError("wx 网格尺寸或首列与零插件参照不一致")
    if expected not in ("result1", "result2", "action1", "action2"):
        raise ValueError(f"无效 wx 目标：{expected}")
    column = int(expected[-1]) - 1
    if abs(x - (ref_x + column * ref_w)) > ref_w * 0.2:
        raise ValueError(f"wx 选中列错误：期望 {expected}，实际 x={x}")
    if expected.startswith("action"):
        if abs(y - ref_y) > ref_h * 0.2:
            raise ValueError(f"wx 未选中匹配组：期望 {expected}，实际 y={y}")
    elif not (ref_h * 0.75 < ref_y - y < ref_h * 2.0):
        raise ValueError(f"wx 未选中搜索组：期望 {expected}，实际 y={y}")
    return {"selected": expected, "rect": [x, y, width, height], "reference": [ref_x, ref_y, ref_w, ref_h]}


def check_panel(gray, original):
    """对照同一轮立即使用打开的面板标题及空输入内容，防止回车打开了其他插件或未承接输入。"""
    if original is None or original.shape[0] < gray.shape[0] or original.shape[1] < gray.shape[1]:
        raise ValueError("基准面板截图缺失或尺寸不匹配")
    dx = (original.shape[1] - gray.shape[1]) // 2
    original = original[:gray.shape[0], dx:dx + gray.shape[1]]
    size = (800, 600)
    before = cv2.resize(original, size, interpolation=cv2.INTER_AREA)
    after = cv2.resize(gray, size, interpolation=cv2.INTER_AREA)
    title_before, title_after = before[4:44, 50:240], after[4:44, 50:240]
    score = float(cv2.matchTemplate(title_after, title_before, cv2.TM_CCOEFF_NORMED)[0, 0])
    changed = float(np.mean(cv2.absdiff(before[60:580, 16:784], after[60:580, 16:784]) > 25))
    if score < 0.92 or changed < 0.005:
        raise ValueError(f"回车后面板标题或输入承接不匹配：title={score:.3f} changed={changed:.4f}")
    return {"titleCorrelation": round(score, 4), "contentChangedRatio": round(changed, 4)}


def check_qr(gray, expected):
    """严格匹配本次夹具的原始文本，拒绝空预览、其他内容及上次面板残留的二维码。"""
    decoded, points, _ = cv2.QRCodeDetector().detectAndDecode(gray)
    if not expected or points is None or decoded != expected:
        raise ValueError("二维码面板未解码出本次查询的原始文本")
    return {"decoded": decoded}


def main():
    """按客户区裁切 PrintWindow，网格统一换算到逻辑像素，二维码保留原分辨率供解码。"""
    if sys.argv[1:] == ["--check"]:
        cv2.QRCodeDetector()
        return {"opencv": cv2.__version__, "numpy": np.__version__}
    path, width, height, scale, layout, selected, *extras = sys.argv[1:]
    png = cv2.imdecode(np.frombuffer(Path(path).read_bytes(), np.uint8), cv2.IMREAD_GRAYSCALE)
    width, height = int(width), int(height)
    if png is None or width <= 0 or height <= 0 or png.shape[1] < width or png.shape[0] < height:
        raise ValueError("无法读取完整客户区 PNG")
    x = (png.shape[1] - width) // 2
    client = png[:height, x:x + width]
    if layout == "qr":
        return check_qr(client, selected)
    if layout == "panel":
        reference = cv2.imdecode(np.frombuffer(Path(selected).read_bytes(), np.uint8), cv2.IMREAD_GRAYSCALE)
        return check_panel(client, reference)
    if abs(width / float(scale) - 800) > 1:
        raise ValueError("验收预期默认 800 逻辑像素宽的八列窗口")
    logical = cv2.resize(client, (800, round(height / float(scale))), interpolation=cv2.INTER_AREA)
    observed = check_grid(logical, layout, selected)
    if layout == "wx":
        if len(extras) != 1:
            raise ValueError("wx 网格需要零插件截图参照")
        reference = cv2.imdecode(np.frombuffer(Path(extras[0]).read_bytes(), np.uint8), cv2.IMREAD_GRAYSCALE)
        if reference is None or reference.shape != png.shape:
            raise ValueError("wx 与零插件截图尺寸不一致")
        observed.update(check_wx_grid(client, reference[:height, x:x + width], selected))
    return observed


if __name__ == "__main__":
    try:
        print(json.dumps(main()))
    except (ValueError, OSError, cv2.error) as error:
        sys.exit(str(error))
