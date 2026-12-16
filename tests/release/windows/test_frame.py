# @author kongweiguang
"""离线验证截图判定器的正反例，不创建窗口、不读取成品或测试市场。"""

import unittest

import cv2
import numpy as np

# 兼容仓根 unittest 模块发现和 test-static.ps1 直接运行。
if __package__:
    from .lib import check_frame
else:
    from lib import check_frame


def synthetic_grid(instant, results, actions, selected):
    """按测试用例独立给出的分组构造标题和选中底色，避免复用被测预期造成假通过。"""
    rows = []
    if instant:
        rows.append(np.full((58, 800), 20, np.uint8))
        if selected == "instant":
            rows[-1][:, 16:-16] = 55
        rows[-1][16:32, 480:520] = 220
    for group, count in (("result", results), ("action", actions)):
        if not count:
            continue
        row = np.full((88, 800), 20, np.uint8)
        for index in range(count):
            left = 16 + index * 96
            if selected == f"{group}{index + 1}":
                row[:, left:left + 96] = 55
            row[55:61, left + 20:left + 30] = 220
        rows.append(row)
    frame = np.full((84, 800), 20, np.uint8)
    for index, row in enumerate(rows):
        if index:
            frame = np.vstack((frame, np.full((38, 800), 20, np.uint8)))
        frame = np.vstack((frame, row))
    return np.pad(frame, ((0, max(16, 200 - len(frame))), (0, 0)), constant_values=20)


def synthetic_wx(selected, scale=1.0):
    """按两组各两格生成不同缩放的 wx 参照图，独立检查方向键导航位置。"""
    frame = synthetic_grid(False, 2, 2, selected)
    return cv2.resize(frame, None, fx=scale, fy=scale, interpolation=cv2.INTER_NEAREST)


class FrameChecks(unittest.TestCase):
    """用错误选中、空二维码和错误面板证明判定器不会因非空截图假通过。"""

    def test_exact_match_groups(self):
        """禁用前后和不同安装阶段的格数必须精确，增减动作、额外分组或双选均失败。"""
        cases = (
            ("zero", False, 2, 1, "action1"),
            ("calculator", True, 0, 2, "instant"),
            ("code-helper", True, 0, 1, "instant"),
            ("wx", False, 2, 2, "result1"),
            ("six", True, 0, 3, "instant"),
            ("six-text", False, 0, 2, "action1"),
            ("probe", False, 1, 3, "result1"),
        )
        for layout, instant, results, actions, selected in cases:
            with self.subTest(layout=layout):
                frame = synthetic_grid(instant, results, actions, selected)
                observed = check_frame.check_grid(frame, layout, selected)
                self.assertEqual(observed["cells"], {"result": results, "action": actions} if results else {"action": actions})
                self.assertEqual(observed["selected"], selected)
                for wrong_count in (actions - 1, actions + 1):
                    with self.assertRaises(ValueError):
                        check_frame.check_grid(synthetic_grid(instant, results, wrong_count, selected), layout, selected)
                with self.assertRaises(ValueError):
                    check_frame.check_grid(synthetic_grid(not instant, results, actions, selected), layout, selected)
                with self.assertRaises(ValueError):
                    check_frame.check_grid(synthetic_grid(instant, results + 1, actions, selected), layout, selected)
                duplicate = "action2" if selected == "action1" else "action1"
                if actions > 1 or duplicate == "action1":
                    second = synthetic_grid(instant, results, actions, duplicate)
                    with self.assertRaises(ValueError):
                        check_frame.check_grid(np.maximum(frame, second), layout, selected)

    def test_wx_selection(self):
        """两种缩放均需正确识别四个目标；错误列、错误分组和额外行都必须拒绝。"""
        for scale in (1.0, 1.5):
            reference = synthetic_wx('action1', scale)
            for selected in ("result1", "result2", "action1", "action2"):
                self.assertEqual(check_frame.check_wx_grid(synthetic_wx(selected, scale), reference, selected)["selected"], selected)
            with self.assertRaises(ValueError):
                check_frame.check_wx_grid(synthetic_wx("action2", scale), reference, "result1")
            with self.assertRaises(ValueError):
                check_frame.check_wx_grid(synthetic_wx("result1", scale), reference, "result2")
            with self.assertRaises(ValueError):
                check_frame.check_wx_grid(synthetic_wx("result1", scale)[:-10], reference, "result1")

    def test_qr_payload(self):
        """两次回车必须分别解出自己的原文，旧预览、其他文本或空图都不能通过。"""
        for payload, stale in (("wx", "p25probe"), ("p25probe", "wx")):
            code = cv2.QRCodeEncoder_create().encode(payload)
            code = cv2.copyMakeBorder(code, 4, 4, 4, 4, cv2.BORDER_CONSTANT, value=255)
            code = cv2.resize(code, None, fx=8, fy=8, interpolation=cv2.INTER_NEAREST)
            self.assertEqual(check_frame.check_qr(code, payload)["decoded"], payload)
            for other in (stale, payload.upper()):
                with self.assertRaises(ValueError):
                    check_frame.check_qr(code, other)
            with self.assertRaises(ValueError):
                check_frame.check_qr(np.full_like(code, 255), payload)

    def test_panel_identity_and_content(self):
        """相同标题且输入区变化才通过，错误标题和空输入分别单独拒绝。"""
        original = np.full((900, 1222), 20, np.uint8)
        cv2.putText(original, "CODE", (90, 45), cv2.FONT_HERSHEY_SIMPLEX, 1, 230, 2)
        client = original[:, 11:1211].copy()
        changed = client.copy()
        changed[250:380, 300:500] = 220
        self.assertGreater(check_frame.check_panel(changed, original)["titleCorrelation"], 0.92)
        wrong = np.full_like(original, 20)
        cv2.putText(wrong, "CALC", (90, 45), cv2.FONT_HERSHEY_SIMPLEX, 1, 230, 2)
        with self.assertRaises(ValueError):
            check_frame.check_panel(changed, wrong)
        with self.assertRaises(ValueError):
            check_frame.check_panel(client, original)


if __name__ == "__main__":
    unittest.main(verbosity=2)
