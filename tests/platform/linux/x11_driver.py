#!/usr/bin/env python3
# @author kongweiguang
# X11 隔离验收辅助：通过现有 libX11/libXtst 查找 Runba 窗口、设置输入焦点、
# 发送真实 XTest 键盘事件并读取窗口状态；不依赖未安装的 xdotool，不触碰真实桌面。
import ctypes
import ctypes.util
import os
import re
import subprocess
import sys
import time

libx11_path = ctypes.util.find_library("X11") or "libX11.so.6"
libxtst_path = ctypes.util.find_library("Xtst") or "libXtst.so.6"
x11 = ctypes.CDLL(libx11_path)
xtst = ctypes.CDLL(libxtst_path)

x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
x11.XOpenDisplay.restype = ctypes.c_void_p
x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
x11.XFlush.argtypes = [ctypes.c_void_p]
x11.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
x11.XStringToKeysym.argtypes = [ctypes.c_char_p]
x11.XStringToKeysym.restype = ctypes.c_ulong
x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
x11.XKeysymToKeycode.restype = ctypes.c_uint
x11.XKeycodeToKeysym.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int]
x11.XKeycodeToKeysym.restype = ctypes.c_ulong
x11.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
x11.XRaiseWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
x11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
x11.XDefaultRootWindow.restype = ctypes.c_ulong
x11.XCreateSimpleWindow.argtypes = [
    ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int,
    ctypes.c_uint, ctypes.c_uint, ctypes.c_uint, ctypes.c_ulong, ctypes.c_ulong,
]
x11.XCreateSimpleWindow.restype = ctypes.c_ulong
x11.XStoreName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_char_p]
x11.XSetClassHint.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_void_p]
x11.XMapWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
x11.XGetInputFocus.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_int)]


class XClassHint(ctypes.Structure):
    # XSetClassHint 的 C 结构；仅用于给隔离前置窗口设置固定 WM_CLASS 便于验收确认。
    _fields_ = [("res_name", ctypes.c_char_p), ("res_class", ctypes.c_char_p)]
xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
xtst.XTestFakeKeyEvent.restype = ctypes.c_int
xtst.XTestFakeMotionEvent.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong]
xtst.XTestFakeMotionEvent.restype = ctypes.c_int
xtst.XTestFakeButtonEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
xtst.XTestFakeButtonEvent.restype = ctypes.c_int


# 打开当前隔离 DISPLAY 的 X11 连接；失败立即报错，避免把空显示当成无窗口。
def open_display():
    display = x11.XOpenDisplay(os.environ.get("DISPLAY", "").encode())
    if not display:
        raise RuntimeError("无法连接 X11 DISPLAY")
    return display


# 读取根窗口树；使用现有 xwininfo 避免依赖 xdotool，并保持每次从 X 服务器实时查询。
def window_tree():
    return subprocess.check_output(["xwininfo", "-root", "-tree"], text=True)


# 解析所有带标题与 WM_CLASS 的客户端窗口，供插件中心等普通窗口按标题定位。
def all_titled_windows():
    pattern = re.compile(
        r'^\s*(0x[0-9a-fA-F]+)\s+"([^"]*)":\s+\("([^"]*)"\s+"([^"]*)"\)\s+'
        r'(\d+)x(\d+)\+(-?\d+)\+(-?\d+)'
    )
    result = []
    for line in window_tree().splitlines():
        match = pattern.search(line)
        if match:
            result.append(
                {
                    "id": match.group(1),
                    "title": match.group(2),
                    "res_name": match.group(3),
                    "res_class": match.group(4),
                    "width": int(match.group(5)),
                    "height": int(match.group(6)),
                    "x": int(match.group(7)),
                    "y": int(match.group(8)),
                }
            )
    return result


# 按标题子串查找第一个真实客户端窗口；找不到返回 None 由验收脚本轮询。
def find_window_by_title(needle):
    for window in all_titled_windows():
        if needle in window["title"]:
            return window
    return None


# 解析 Runba 真实客户端窗口列表；只认 WM_CLASS("runba","runba")，避免命中 Openbox 装饰框。
def parse_runba_windows(tree):
    # 只匹配带 WM_CLASS("runba","runba") 的真实客户端窗口，避免命中 Openbox 装饰框。
    pattern = re.compile(
        r'(0x[0-9a-fA-F]+)\s+"Runba":\s+\("runba"\s+"runba"\)\s+(\d+)x(\d+)\+(-?\d+)\+(-?\d+)'
    )
    result = []
    for line in tree.splitlines():
        match = pattern.search(line)
        if match:
            result.append(
                {
                    "id": match.group(1),
                    "width": int(match.group(2)),
                    "height": int(match.group(3)),
                    "x": int(match.group(4)),
                    "y": int(match.group(5)),
                }
            )
    return result


# 返回当前根窗口树中的 Runba 客户端窗口摘要列表。
def runba_windows():
    return parse_runba_windows(window_tree())


# 读取单个窗口的尺寸、绝对坐标与映射状态，供几何断言与真实鼠标坐标换算。
def window_details(window_id):
    output = subprocess.check_output(["xwininfo", "-id", window_id], text=True)
    details = {"id": window_id, "raw": output}
    for key, pattern in [
        ("width", r"Width:\s+(\d+)"),
        ("height", r"Height:\s+(\d+)"),
        ("x", r"Absolute upper-left X:\s+(-?\d+)"),
        ("y", r"Absolute upper-left Y:\s+(-?\d+)"),
        ("map_state", r"Map State:\s+(\S+)"),
    ]:
        match = re.search(pattern, output)
        if match:
            details[key] = match.group(1) if key == "map_state" else int(match.group(1))
    return details


# 读取当前 Openbox 活动窗口；缺少 _NET_ACTIVE_WINDOW 时返回 None 并如实记录缺口。
def active_window():
    try:
        output = subprocess.check_output(
            ["xprop", "-root", "_NET_ACTIVE_WINDOW"], text=True, stderr=subprocess.DEVNULL
        )
    except subprocess.CalledProcessError:
        return None
    match = re.search(r"window id #\s*(0x[0-9a-fA-F]+)", output)
    if not match or match.group(1) == "0x0":
        return None
    return match.group(1)


# 读取 X11 实际输入焦点窗口 ID，用于验证原生焦点捕获/恢复和 Esc 后键入焦点保持。
def input_focus_id():
    display = open_display()
    try:
        focus = ctypes.c_ulong(0)
        revert = ctypes.c_int(0)
        x11.XGetInputFocus(display, ctypes.byref(focus), ctypes.byref(revert))
        x11.XSync(display, 0)
        return f"0x{focus.value:x}"
    finally:
        x11.XCloseDisplay(display)


# 创建并映射一个普通隔离窗口作为前台夹具应用；打印窗口 ID 后阻塞直至被验收脚本终止，
# 用于验证 Runba 在 X11/Openbox 下捕获和恢复其他应用焦点，不触碰真实桌面窗口。
def hold_fixture_window(title):
    display = open_display()
    root = x11.XDefaultRootWindow(display)
    window = x11.XCreateSimpleWindow(display, root, 120, 120, 320, 200, 1, 0xFFFFFF, 0x224466)
    x11.XStoreName(display, window, title.encode("utf-8"))
    hint = XClassHint(b"runba-p23-prior", b"RunbaP23Prior")
    x11.XSetClassHint(display, window, ctypes.byref(hint))
    x11.XMapWindow(display, window)
    x11.XSync(display, 0)
    print(f"0x{window:x}", flush=True)
    try:
        while True:
            time.sleep(1.0)
    finally:
        x11.XCloseDisplay(display)


# 通过 XSetInputFocus 把输入焦点交给目标窗口，使 XTest 键入不依赖未安装的 xdotool。
def focus_window(display, window_id):
    value = int(window_id, 16)
    x11.XRaiseWindow(display, value)
    x11.XSetInputFocus(display, value, 2, 0)  # RevertToParent
    x11.XSync(display, 0)
    time.sleep(0.08)


# 把待输入字符映射为 X11 keysym；特殊符号显式列出，避免键盘布局差异。
def keysym_for(char):
    special = {
        " ": 0x0020,
        "\n": 0xFF0D,
        "*": 0x002A,
        "+": 0x002B,
        "-": 0x002D,
        "/": 0x002F,
        ".": 0x002E,
        ",": 0x002C,
        ";": 0x003B,
        "=": 0x003D,
        ":": 0x003A,
        "_": 0x005F,
    }
    if char in special:
        return special[char]
    if char.isascii() and char.isalnum():
        return ord(char.lower())
    key = x11.XStringToKeysym(char.encode())
    if key == 0:
        raise RuntimeError(f"无法映射字符 {char!r}")
    return key


# 查询 keysym 的物理 keycode 并判断是否需要 Shift，支持 * 等上档符号。
def keycode_and_shift(display, keysym):
    keycode = x11.XKeysymToKeycode(display, keysym)
    if keycode == 0:
        raise RuntimeError(f"当前 X11 键盘映射找不到 keysym 0x{keysym:x}")
    unshifted = x11.XKeycodeToKeysym(display, keycode, 0)
    shifted = x11.XKeycodeToKeysym(display, keycode, 1)
    need_shift = unshifted != keysym and shifted == keysym
    return keycode, need_shift


# 发送单次真实 XTest 按键；显式同步保证下一次键入前事件已进入 X 服务器。
def press_key(display, keycode, shift=False):
    shift_code = x11.XKeysymToKeycode(display, x11.XStringToKeysym(b"Shift_L"))
    if shift:
        xtst.XTestFakeKeyEvent(display, shift_code, 1, 0)
    xtst.XTestFakeKeyEvent(display, keycode, 1, 0)
    xtst.XTestFakeKeyEvent(display, keycode, 0, 0)
    if shift:
        xtst.XTestFakeKeyEvent(display, shift_code, 0, 0)
    x11.XSync(display, 0)


# 逐字符发送 XTest 键入并留短间隔，模拟真实逐键输入以触发搜索与即时计算代次。
def type_text(display, text, delay=0.025):
    for char in text:
        keysym = keysym_for(char)
        keycode, shift = keycode_and_shift(display, keysym)
        press_key(display, keycode, shift)
        time.sleep(delay)


# 解析快捷键/特殊键名；未列别名时复用 XStringToKeysym 或单字符映射。
def named_keysym(name):
    aliases = {
        "enter": "Return",
        "return": "Return",
        "escape": "Escape",
        "esc": "Escape",
        "backspace": "BackSpace",
        "tab": "Tab",
        "space": "space",
        "delete": "Delete",
        "left": "Left",
        "right": "Right",
        "up": "Up",
        "down": "Down",
        "home": "Home",
        "end": "End",
    }
    lowered = name.lower()
    if lowered in aliases:
        return x11.XStringToKeysym(aliases[lowered].encode())
    if len(name) == 1:
        return keysym_for(name)
    return x11.XStringToKeysym(name.encode())


# 查询 Ctrl/Alt/Shift/Super 修饰键的物理 keycode；缺失时报错而非静默忽略。
def modifier_keycode(display, name):
    keysym = x11.XStringToKeysym(
        {"ctrl": b"Control_L", "alt": b"Alt_L", "shift": b"Shift_L", "super": b"Super_L"}[name]
    )
    code = x11.XKeysymToKeycode(display, keysym)
    if code == 0:
        raise RuntimeError(f"找不到修饰键 {name}")
    return code


# 以窗口左上角为基准移动指针并点击左键，验证面板顶栏返回按钮等鼠标命中路径。
def click_relative(display, window_id, rel_x, rel_y):
    # 通过窗口绝对左上角换算屏幕坐标，再用 XTest 真实移动/点击按钮 1；
    # 用于验证面板顶栏返回按钮和鼠标命中路径，不依赖 xdotool。
    details = window_details(window_id)
    screen_x = int(details.get("x", 0)) + int(rel_x)
    screen_y = int(details.get("y", 0)) + int(rel_y)
    xtst.XTestFakeMotionEvent(display, -1, screen_x, screen_y, 0)
    x11.XSync(display, 0)
    time.sleep(0.08)
    xtst.XTestFakeButtonEvent(display, 1, 1, 0)
    xtst.XTestFakeButtonEvent(display, 1, 0, 0)
    x11.XSync(display, 0)


# 发送真实 XTest 组合键（如 ctrl+alt+space、Return、Escape），按住修饰再释放。
def send_combo(display, combo):
    parts = combo.split("+")
    mods = parts[:-1]
    key_name = parts[-1]
    mod_codes = [modifier_keycode(display, mod) for mod in mods]
    keysym = named_keysym(key_name)
    keycode, need_shift = keycode_and_shift(display, keysym)
    if need_shift and "shift" not in mods:
        mod_codes.append(modifier_keycode(display, "shift"))
    for code in mod_codes:
        xtst.XTestFakeKeyEvent(display, code, 1, 0)
    xtst.XTestFakeKeyEvent(display, keycode, 1, 0)
    xtst.XTestFakeKeyEvent(display, keycode, 0, 0)
    for code in reversed(mod_codes):
        xtst.XTestFakeKeyEvent(display, code, 0, 0)
    x11.XSync(display, 0)


# 命令行分派窗口查询、聚焦、键入、组合键与相对点击，供验收脚本直接调用。
def main(argv):
    if len(argv) < 2:
        print(
            "用法: x11_driver.py windows|find-title <text>|details <id>|active|"
            "focus <id>|type <id> <text>|click <id> <rel-x> <rel-y>|combo <combo>|"
            "type-raw <text>|hold-window <title>|input-focus",
            file=sys.stderr,
        )
        return 2
    command = argv[1]
    if command == "windows":
        for window in runba_windows():
            print(f"{window['id']} {window['width']}x{window['height']} {window['x']},{window['y']}")
        return 0
    if command == "find-title":
        window = find_window_by_title(argv[2])
        if window is None:
            return 1
        print(window["id"])
        return 0
    if command == "details":
        details = window_details(argv[2])
        print(
            f"{details['id']} {details.get('width')}x{details.get('height')} "
            f"{details.get('x')},{details.get('y')} state={details.get('map_state')}"
        )
        return 0
    if command == "active":
        print(active_window() or "none")
        return 0
    if command == "input-focus":
        print(input_focus_id())
        return 0
    if command == "hold-window":
        hold_fixture_window(argv[2] if len(argv) > 2 else "Runba P23 Prior")
        return 0
    display = open_display()
    try:
        if command == "focus":
            focus_window(display, argv[2])
            return 0
        if command == "type":
            focus_window(display, argv[2])
            type_text(display, argv[3])
            return 0
        if command == "type-raw":
            type_text(display, argv[2])
            return 0
        if command == "click":
            click_relative(display, argv[2], int(argv[3]), int(argv[4]))
            return 0
        if command == "combo":
            send_combo(display, argv[2])
            return 0
    finally:
        x11.XFlush(display)
        x11.XCloseDisplay(display)
    print(f"未知命令: {command}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
