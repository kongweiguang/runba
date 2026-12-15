// @author kongweiguang

//! 平台探测、屏幕定位计算、焦点捕获/恢复与 Wayland Portal 可用性预检。

use std::time::Duration;

#[cfg(target_os = "macos")]
use objc2::MainThreadMarker;
#[cfg(target_os = "macos")]
use objc2_app_kit::{
    NSApplicationActivationOptions, NSEvent, NSRunningApplication, NSScreen, NSWorkspace,
};

use super::process::run_tool;

/// P05 传入会话的默认窗口尺寸，仅用于没有 P09 实测尺寸时的定位计算与日志。
pub const DEFAULT_WINDOW_WIDTH: u32 = 800;
pub const DEFAULT_WINDOW_HEIGHT: u32 = 560;

/// 当前 Unix 图形会话类型；用于选择探测工具与降级说明，不代表已具备全部原生能力。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopSession {
    MacOs,
    X11,
    Wayland,
    Unknown,
}

impl DesktopSession {
    /// 返回稳定的短名称，用于日志、菜单状态和错误说明。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::X11 => "x11",
            Self::Wayland => "wayland",
            Self::Unknown => "unknown",
        }
    }
}

/// 单个显示器的几何与缩放信息；坐标统一为平台窗口坐标下的左上原点。
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub work_x: i32,
    pub work_y: i32,
    pub work_width: u32,
    pub work_height: u32,
    pub scale: f64,
    pub primary: bool,
}

/// 显示器探测结果：显示器列表与可选的光标坐标。
type MonitorProbe = Result<(Vec<MonitorInfo>, Option<(i32, i32)>), String>;

/// 平台层计算出的窗口位置；`monitor` 为 `None` 表示无法可靠查询屏幕，交给 UI/合成器自行放置。
#[derive(Debug, Clone, PartialEq)]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub monitor: Option<MonitorInfo>,
    pub degraded: Option<String>,
}

/// 需要在隐藏窗口后恢复焦点的前台应用标识。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusTarget {
    MacOs {
        bundle: Option<String>,
        name: String,
    },
    X11 {
        window_id: String,
    },
}

/// 识别当前图形会话；仅做环境与编译目标判断，不启动任何外部进程。
pub(crate) fn detect_session() -> DesktopSession {
    if cfg!(target_os = "macos") {
        return DesktopSession::MacOs;
    }
    if !cfg!(target_os = "linux") {
        return DesktopSession::Unknown;
    }
    let xdg = std::env::var("XDG_SESSION_TYPE")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let wayland = std::env::var_os("WAYLAND_DISPLAY")
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    let display = std::env::var_os("DISPLAY")
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    if xdg == "wayland" || (wayland && xdg != "x11") {
        DesktopSession::Wayland
    } else if xdg == "x11" || display {
        DesktopSession::X11
    } else {
        DesktopSession::Unknown
    }
}

/// 按当前会话计算窗口位置；屏幕探测失败时返回 `monitor = None` 与可读降级原因，不伪造屏幕尺寸。
pub fn compute_window_placement(width: u32, height: u32) -> WindowPlacement {
    compute_window_placement_for(detect_session(), width, height)
}

/// 按指定会话类型计算窗口位置，便于测试与内部路径复用同一逻辑。
pub(crate) fn compute_window_placement_for(
    session: DesktopSession,
    width: u32,
    height: u32,
) -> WindowPlacement {
    let width = width.max(1);
    let height = height.max(1);
    match session {
        DesktopSession::MacOs => match probe_macos_layout() {
            Ok((monitors, cursor)) => place_window(width, height, &monitors, cursor, None),
            Err(error) => no_monitor(width, height, format!("macOS 屏幕探测失败：{error}")),
        },
        DesktopSession::X11 => match probe_x11_layout() {
            Ok((monitors, cursor)) => place_window(width, height, &monitors, cursor, None),
            Err(error) => no_monitor(width, height, format!("X11 屏幕探测失败：{error}")),
        },
        DesktopSession::Wayland => {
            if std::env::var_os("DISPLAY")
                .map(|value| !value.is_empty())
                .unwrap_or(false)
            {
                match probe_x11_layout() {
                    Ok((monitors, cursor)) => place_window(
                        width,
                        height,
                        &monitors,
                        cursor,
                        Some(
                            "Wayland 会话中通过 XWayland/xrandr 获取的屏幕几何仅供参考，窗口最终位置由合成器约束"
                                .to_owned(),
                        ),
                    ),
                    Err(error) => no_monitor(
                        width,
                        height,
                        format!("Wayland 屏幕探测降级：无法通过 XWayland 查询几何（{error}）"),
                    ),
                }
            } else {
                no_monitor(
                    width,
                    height,
                    "Wayland 合成器未提供通用的屏幕几何查询接口，窗口位置交给合成器".to_owned(),
                )
            }
        }
        DesktopSession::Unknown => no_monitor(
            width,
            height,
            "无法识别图形会话（XDG_SESSION_TYPE、DISPLAY、WAYLAND_DISPLAY 均不可用）".to_owned(),
        ),
    }
}

/// 无法可靠获取屏幕信息时的诚实降级结果：保留请求尺寸但不声称已定位到具体显示器。
fn no_monitor(width: u32, height: u32, reason: String) -> WindowPlacement {
    WindowPlacement {
        x: 0,
        y: 0,
        width,
        height,
        monitor: None,
        degraded: Some(reason),
    }
}

/// 在给定显示器列表上计算上缘居中的窗口位置并夹取到工作区内部。
///
/// 有光标位置时优先使用光标所在显示器，否则使用主显示器或首个显示器；窗口宽度
/// 超过工作区时收窄到工作区宽度，顶部留白按工作区高度 8% 且不小于 12、不超过
/// 剩余高度，与共享 `placement::compute_placement` 的上缘策略一致，避免小屏或
/// 高缩放时窗口越出可见范围。传入宽高按平台窗口坐标单位处理，`scale` 仅作参考。
fn place_window(
    width: u32,
    height: u32,
    monitors: &[MonitorInfo],
    cursor: Option<(i32, i32)>,
    degraded: Option<String>,
) -> WindowPlacement {
    if monitors.is_empty() {
        return no_monitor(
            width,
            height,
            degraded.unwrap_or_else(|| "屏幕探测没有返回可用显示器".to_owned()),
        );
    }
    let target = cursor
        .and_then(|(x, y)| monitors.iter().find(|monitor| point_inside(monitor, x, y)))
        .or_else(|| monitors.iter().find(|monitor| monitor.primary))
        .unwrap_or(&monitors[0]);
    let (area_x, area_y, area_width, area_height) =
        if target.work_width > 0 && target.work_height > 0 {
            (
                target.work_x,
                target.work_y,
                target.work_width,
                target.work_height,
            )
        } else {
            (
                target.x,
                target.y,
                target.width.max(1),
                target.height.max(1),
            )
        };
    let placed_width = width.min(area_width).max(1);
    let placed_height = height.min(area_height).max(1);
    let centered_x = area_x as i64 + (i64::from(area_width) - i64::from(placed_width)) / 2;
    let available_below_top = area_height.saturating_sub(placed_height);
    let preferred_top = ((f64::from(area_height) * 0.08).round() as u32).max(12);
    let top_gap = preferred_top.min(available_below_top);
    let placed_y = area_y as i64 + i64::from(top_gap);
    WindowPlacement {
        x: centered_x as i32,
        y: placed_y as i32,
        width: placed_width,
        height: placed_height,
        monitor: Some(target.clone()),
        degraded,
    }
}

/// 判断点是否位于显示器完整边界内，用于光标所在屏幕选择。
fn point_inside(monitor: &MonitorInfo, x: i32, y: i32) -> bool {
    let right = i64::from(monitor.x) + i64::from(monitor.width);
    let bottom = i64::from(monitor.y) + i64::from(monitor.height);
    i64::from(x) >= i64::from(monitor.x)
        && i64::from(x) < right
        && i64::from(y) >= i64::from(monitor.y)
        && i64::from(y) < bottom
}

/// 查询 X11 显示器几何与光标位置；优先 xrandr，缺失时退回 xdpyinfo。
fn probe_x11_layout() -> MonitorProbe {
    let mut errors = Vec::new();
    match run_tool("xrandr", &["--query"], Duration::from_millis(900)) {
        Ok(output) => match parse_xrandr(&output) {
            Ok(mut monitors) if !monitors.is_empty() => {
                let scale = probe_xft_scale().unwrap_or(1.0);
                for monitor in &mut monitors {
                    monitor.scale = scale;
                }
                return Ok((monitors, probe_x11_cursor()));
            }
            Ok(_) => errors.push("xrandr 没有报告已连接显示器".to_owned()),
            Err(error) => errors.push(error),
        },
        Err(error) => errors.push(format!("xrandr：{error}")),
    }
    match run_tool("xdpyinfo", &[], Duration::from_millis(700)) {
        Ok(output) => match parse_xdpyinfo(&output) {
            Some(monitor) => Ok((vec![monitor], probe_x11_cursor())),
            None => {
                errors.push("xdpyinfo 输出缺少 dimensions".to_owned());
                Err(format!("无法查询 X11 屏幕布局（{}）", errors.join("；")))
            }
        },
        Err(error) => {
            errors.push(format!("xdpyinfo：{error}"));
            Err(format!("无法查询 X11 屏幕布局（{}）", errors.join("；")))
        }
    }
}

/// 解析 `xrandr --query` 中已连接输出行；只接受当前几何，未启用输出会被跳过。
fn parse_xrandr(output: &str) -> Result<Vec<MonitorInfo>, String> {
    let mut monitors = Vec::new();
    for line in output.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 3 || tokens[1] != "connected" {
            continue;
        }
        let primary = tokens[2..].contains(&"primary");
        let geometry = tokens
            .iter()
            .skip(2)
            .find_map(|token| parse_geometry_token(token));
        let Some((width, height, x, y)) = geometry else {
            continue;
        };
        monitors.push(MonitorInfo {
            name: tokens[0].to_owned(),
            x,
            y,
            width,
            height,
            work_x: x,
            work_y: y,
            work_width: width,
            work_height: height,
            scale: 1.0,
            primary,
        });
    }
    if monitors.is_empty() {
        Err("xrandr 输出中没有可解析的已连接显示器".to_owned())
    } else {
        Ok(monitors)
    }
}

/// 解析形如 `1920x1080+0+0`、`2560x1440+1920+0` 或带 `i` 后缀的几何 token。
fn parse_geometry_token(token: &str) -> Option<(u32, u32, i32, i32)> {
    let (width_text, after_width) = token.split_once('x')?;
    let width = width_text.parse::<u32>().ok()?;
    let split = after_width.find(['+', '-'])?;
    let height_text = after_width[..split].trim_end_matches(['i', 'I']);
    let height = height_text.parse::<u32>().ok()?;
    let (x, consumed) = parse_signed_offset(&after_width[split..], 0)?;
    let (y, consumed_y) = parse_signed_offset(&after_width[split..], consumed)?;
    if consumed + consumed_y != after_width[split..].len() {
        return None;
    }
    Some((width, height, x, y))
}

/// 从字符串指定位置解析一个带 `+`/`-` 的整数偏移并返回消耗的字节数。
fn parse_signed_offset(text: &str, start: usize) -> Option<(i32, usize)> {
    let bytes = text.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    let sign = match bytes[start] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let mut index = start + 1;
    let digit_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == digit_start {
        return None;
    }
    let value = text[digit_start..index].parse::<i32>().ok()?;
    Some((sign * value, index - start))
}

/// 解析 `xdpyinfo` 的 `dimensions: WxH pixels` 作为单屏降级来源。
fn parse_xdpyinfo(output: &str) -> Option<MonitorInfo> {
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("dimensions:") else {
            continue;
        };
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if let Some((width, height)) = tokens.first().and_then(|token| token.split_once('x'))
            && let (Ok(width), Ok(height)) = (width.parse::<u32>(), height.parse::<u32>())
            && width > 0
            && height > 0
        {
            return Some(MonitorInfo {
                name: "x11".to_owned(),
                x: 0,
                y: 0,
                width,
                height,
                work_x: 0,
                work_y: 0,
                work_width: width,
                work_height: height,
                scale: 1.0,
                primary: true,
            });
        }
    }
    None
}

/// 读取 X11 全局 `Xft.dpi` 推断缩放；失败或无意义值时保持 1.0 而不是阻断定位。
fn probe_xft_scale() -> Option<f64> {
    let output = run_tool("xrdb", &["-query"], Duration::from_millis(300)).ok()?;
    for line in output.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim() == "Xft.dpi" {
            let dpi = value.trim().parse::<f64>().ok()?;
            if (48.0..=384.0).contains(&dpi) {
                return Some(dpi / 96.0);
            }
        }
    }
    None
}

/// 查询 X11 指针位置，仅用于优先选择多屏中的活动显示器；工具缺失时返回 `None`。
fn probe_x11_cursor() -> Option<(i32, i32)> {
    let output = run_tool(
        "xdotool",
        &["getmouselocation", "--shell"],
        Duration::from_millis(250),
    )
    .ok()?;
    let mut x = None;
    let mut y = None;
    for line in output.lines() {
        if let Some(value) = line.strip_prefix("X=") {
            x = value.trim().parse::<i32>().ok();
        } else if let Some(value) = line.strip_prefix("Y=") {
            y = value.trim().parse::<i32>().ok();
        }
    }
    x.zip(y)
}

/// 在当前线程用 AppKit 原生读取显示器几何、工作区与光标；不启动外部进程。
///
/// NSScreen 属于 MainThreadOnly，必须在主线程调用；坐标从 AppKit 的左下原点
/// 转换为与其它平台一致的左上原点，并以主屏（frame 原点为 0,0 的屏幕）高度为基准。
/// 实际的 AppKit 实现与共享 match 的编译占位分开，确保 Linux 目标也保持可编译。
fn probe_macos_layout() -> MonitorProbe {
    #[cfg(target_os = "macos")]
    {
        probe_macos_layout_macos()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("macOS 屏幕探测仅在 macOS 主机可用".to_owned())
    }
}

/// macOS 主机的 NSScreen 原生探测实现；仅在 macOS 目标编译。
#[cfg(target_os = "macos")]
fn probe_macos_layout_macos() -> MonitorProbe {
    let mtm = MainThreadMarker::new().ok_or_else(|| "macOS 屏幕探测必须在主线程执行".to_owned())?;
    let screens = NSScreen::screens(mtm);
    let count = screens.count();
    if count == 0 {
        return Err("macOS 系统没有返回可用显示器".to_owned());
    }

    // 主屏的全局坐标原点固定为 (0,0)；不依赖 screens 数组首项顺序，仍以主屏高度换算 Y。
    let mut primary_height = None;
    for index in 0..count {
        let frame = screens.objectAtIndex(index).frame();
        if frame.origin.x.abs() < 0.5 && frame.origin.y.abs() < 0.5 {
            primary_height = Some(frame.size.height);
            break;
        }
    }
    let primary_height =
        primary_height.unwrap_or_else(|| screens.objectAtIndex(0).frame().size.height);
    if !primary_height.is_finite() || primary_height <= 0.0 {
        return Err("macOS 主显示器高度无效".to_owned());
    }

    let mut monitors = Vec::with_capacity(count);
    for index in 0..count {
        let screen = screens.objectAtIndex(index);
        let frame = screen.frame();
        let visible = screen.visibleFrame();
        let width = frame.size.width.round();
        let height = frame.size.height.round();
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            continue;
        }
        let x = frame.origin.x.round() as i32;
        let y = (primary_height - (frame.origin.y + height)).round() as i32;
        let work_width = visible.size.width.round();
        let work_height = visible.size.height.round();
        let (work_x, work_y, work_width, work_height) = if work_width.is_finite()
            && work_height.is_finite()
            && work_width > 0.0
            && work_height > 0.0
        {
            (
                visible.origin.x.round() as i32,
                (primary_height - (visible.origin.y + work_height)).round() as i32,
                work_width as u32,
                work_height as u32,
            )
        } else {
            (x, y, width as u32, height as u32)
        };
        let scale = screen.backingScaleFactor();
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let raw_name = screen.localizedName().to_string();
        let sanitized: String = raw_name
            .chars()
            .map(|character| match character {
                '\t' | '\r' | '\n' => ' ',
                other => other,
            })
            .collect();
        let name = if sanitized.trim().is_empty() {
            format!("display-{}", monitors.len() + 1)
        } else {
            sanitized.trim().to_owned()
        };
        let primary = frame.origin.x.abs() < 0.5 && frame.origin.y.abs() < 0.5;
        monitors.push(MonitorInfo {
            name,
            x,
            y,
            width: width as u32,
            height: height as u32,
            work_x,
            work_y,
            work_width,
            work_height,
            scale,
            primary,
        });
    }
    if monitors.is_empty() {
        return Err("macOS 没有可用的显示器几何".to_owned());
    }
    let cursor = NSEvent::mouseLocation();
    let cursor_x = cursor.x;
    let cursor_y = cursor.y;
    let cursor = if cursor_x.is_finite() && cursor_y.is_finite() {
        Some((
            cursor_x.round() as i32,
            (primary_height - cursor_y).round() as i32,
        ))
    } else {
        None
    };
    Ok((monitors, cursor))
}

/// 解析旧版 JXA 行式显示器清单；保留为纯函数回归用例，生产路径已改用 AppKit 原生查询。
#[cfg(test)]
fn parse_macos_displays(output: &str) -> MonitorProbe {
    let mut monitors = Vec::new();
    let mut cursor = None;
    for line in output.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.first() == Some(&"C") && fields.len() >= 3 {
            if let (Ok(x), Ok(y)) = (
                fields[1].trim().parse::<f64>(),
                fields[2].trim().parse::<f64>(),
            ) {
                cursor = Some((x.round() as i32, y.round() as i32));
            }
            continue;
        }
        if fields.first() != Some(&"M") || fields.len() < 12 {
            continue;
        }
        let name = if fields[1].trim().is_empty() {
            format!("display-{}", monitors.len() + 1)
        } else {
            fields[1].trim().to_owned()
        };
        let Some((x, y, width, height)) = parse_macos_rect(&fields[2..6]) else {
            continue;
        };
        let Some((work_x, work_y, work_width, work_height)) = parse_macos_rect(&fields[6..10])
        else {
            continue;
        };
        let scale = fields[10]
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| *value > 0.0)
            .unwrap_or(1.0);
        let primary = fields[11].trim() == "1";
        monitors.push(MonitorInfo {
            name,
            x,
            y,
            width,
            height,
            work_x,
            work_y,
            work_width,
            work_height,
            scale,
            primary,
        });
    }
    if monitors.is_empty() {
        Err("macOS 显示器输出中没有可解析条目".to_owned())
    } else {
        Ok((monitors, cursor))
    }
}

/// 把四个浮点字段解析为整数矩形；宽高必须为正数。
#[cfg(test)]
fn parse_macos_rect(fields: &[&str]) -> Option<(i32, i32, u32, u32)> {
    if fields.len() < 4 {
        return None;
    }
    let x = fields[0].trim().parse::<f64>().ok()?.round() as i32;
    let y = fields[1].trim().parse::<f64>().ok()?.round() as i32;
    let width = fields[2].trim().parse::<f64>().ok()?;
    let height = fields[3].trim().parse::<f64>().ok()?;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some((x, y, width.round() as u32, height.round() as u32))
}

/// 捕获当前前台应用/窗口；`Ok(None)` 表示无需恢复（无活动目标或前台就是 Runba）。
pub fn capture_focus() -> Result<Option<FocusTarget>, String> {
    capture_focus_for(detect_session())
}

/// 按会话类型捕获焦点，内部入口让测试与指定模式复用同一实现。
pub(crate) fn capture_focus_for(session: DesktopSession) -> Result<Option<FocusTarget>, String> {
    match session {
        DesktopSession::MacOs => capture_macos_focus(),
        DesktopSession::X11 => capture_x11_focus(),
        DesktopSession::Wayland => Err(
            "Wayland 合成器通常不允许客户端读取其他应用焦点，平台层无法自动捕获前台应用".to_owned(),
        ),
        DesktopSession::Unknown => Err("当前会话没有可用的桌面焦点接口".to_owned()),
    }
}

/// 恢复先前捕获的前台应用；目标来自其他会话类型或窗口标识非法时拒绝执行。
pub fn restore_focus(target: &FocusTarget) -> Result<(), String> {
    restore_focus_for(detect_session(), target)
}

/// 按会话类型恢复焦点；调用方不得把 X11 窗口标识传给 macOS 分支。
pub(crate) fn restore_focus_for(
    session: DesktopSession,
    target: &FocusTarget,
) -> Result<(), String> {
    match target {
        FocusTarget::MacOs { bundle, name } => {
            if session != DesktopSession::MacOs {
                return Err("焦点目标来自 macOS，与当前会话类型不一致".to_owned());
            }
            restore_macos_focus(bundle.as_deref(), name)
        }
        FocusTarget::X11 { window_id } => {
            if session != DesktopSession::X11 {
                return Err("焦点目标来自 X11，与当前会话类型不一致".to_owned());
            }
            if !valid_x11_window_id(window_id) {
                return Err(format!("无效的 X11 窗口标识：{window_id}"));
            }
            let mut errors = Vec::new();
            if let Some(window) = x11_window_number(window_id) {
                match restore_x11_focus_native(window) {
                    Ok(()) => return Ok(()),
                    Err(error) => errors.push(format!("x11rb：{error}")),
                }
            } else {
                errors.push("X11 窗口标识超出 32 位范围".to_owned());
            }
            match run_tool(
                "xdotool",
                &["windowactivate", "--sync", window_id.as_str()],
                Duration::from_millis(700),
            ) {
                Ok(_) => return Ok(()),
                Err(error) => errors.push(format!("xdotool：{error}")),
            }
            match run_tool(
                "wmctrl",
                &["-ia", window_id.as_str()],
                Duration::from_millis(500),
            ) {
                Ok(_) => Ok(()),
                Err(error) => {
                    errors.push(format!("wmctrl：{error}"));
                    Err(format!("无法恢复 X11 窗口焦点（{}）", errors.join("；")))
                }
            }
        }
    }
}

/// macOS 前台应用捕获：主线程直接读取 NSWorkspace.frontmostApplication，不启子进程。
///
/// 前台是 Runba 自身时返回 `Ok(None)`，避免后续隐藏时误把焦点还给自身。
fn capture_macos_focus() -> Result<Option<FocusTarget>, String> {
    #[cfg(target_os = "macos")]
    {
        capture_macos_focus_macos()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("macOS 焦点捕获仅在 macOS 主机可用".to_owned())
    }
}

/// macOS 主机的 NSWorkspace 前台应用捕获实现；仅在 macOS 目标编译。
#[cfg(target_os = "macos")]
fn capture_macos_focus_macos() -> Result<Option<FocusTarget>, String> {
    let _mtm =
        MainThreadMarker::new().ok_or_else(|| "macOS 焦点捕获必须在主线程执行".to_owned())?;
    let workspace = NSWorkspace::sharedWorkspace();
    let Some(app) = workspace.frontmostApplication() else {
        return Err("macOS 没有返回前台应用信息".to_owned());
    };
    let bundle = app.bundleIdentifier().map(|value| value.to_string());
    let name = app.localizedName().map(|value| value.to_string());
    let bundle_text = bundle.as_deref().unwrap_or_default().trim();
    let name_text = name.as_deref().unwrap_or_default().trim();
    if bundle_text.is_empty() && name_text.is_empty() {
        return Err("macOS 没有返回前台应用信息".to_owned());
    }
    let combined = format!("{bundle_text} {name_text}").to_ascii_lowercase();
    if combined.contains("runba") {
        return Ok(None);
    }
    Ok(Some(FocusTarget::MacOs {
        bundle: (!bundle_text.is_empty()).then(|| bundle_text.to_owned()),
        name: if name_text.is_empty() {
            "应用".to_owned()
        } else {
            name_text.to_owned()
        },
    }))
}

/// 通过已运行的 NSRunningApplication 恢复 macOS 前台应用。
///
/// 先按 bundle identifier 精确匹配，再按本地化名称回退；激活是系统异步请求，
/// 主线程不等待外部 `open` 子进程。`IgnoringOtherApps` 在 macOS 14 已弃用，
/// 这里使用非弃用的 `ActivateAllWindows` 选项避免严格 clippy 失败。
/// 共享 match 需要的可编译占位与 AppKit 实现分开，Linux 目标也能通过编译。
fn restore_macos_focus(bundle: Option<&str>, name: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        restore_macos_focus_macos(bundle, name)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (bundle, name);
        Err("macOS 焦点恢复仅在 macOS 主机可用".to_owned())
    }
}

/// macOS 主机的 NSRunningApplication 焦点恢复实现；仅在 macOS 目标编译。
#[cfg(target_os = "macos")]
fn restore_macos_focus_macos(bundle: Option<&str>, name: &str) -> Result<(), String> {
    let _mtm =
        MainThreadMarker::new().ok_or_else(|| "macOS 恢复焦点必须在主线程执行".to_owned())?;
    let bundle = bundle.map(str::trim).filter(|value| !value.is_empty());
    let name = name.trim();
    if bundle.is_none() && name.is_empty() {
        return Err("macOS 焦点目标缺少应用包标识和名称".to_owned());
    }
    let workspace = NSWorkspace::sharedWorkspace();
    let apps = workspace.runningApplications();
    let count = apps.count();
    if let Some(target_bundle) = bundle {
        for index in 0..count {
            let app = apps.objectAtIndex(index);
            let app_bundle = app.bundleIdentifier().map(|value| value.to_string());
            if app_bundle.as_deref() == Some(target_bundle) {
                return activate_macos_app(&app);
            }
        }
    }
    if !name.is_empty() {
        for index in 0..count {
            let app = apps.objectAtIndex(index);
            let app_name = app.localizedName().map(|value| value.to_string());
            if app_name.as_deref().map(str::trim) == Some(name) {
                return activate_macos_app(&app);
            }
        }
    }
    Err("无法恢复 macOS 前台应用（未找到运行中的目标应用）".to_owned())
}

/// 请求激活目标 NSRunningApplication，并把系统拒绝映射为可读降级原因。
#[cfg(target_os = "macos")]
fn activate_macos_app(app: &NSRunningApplication) -> Result<(), String> {
    if app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows) {
        Ok(())
    } else {
        Err("无法恢复 macOS 前台应用（激活请求被系统拒绝）".to_owned())
    }
}

/// X11 前台窗口捕获：优先用 x11rb 读取 `_NET_ACTIVE_WINDOW`，失败时退回 xprop/xdotool。
fn capture_x11_focus() -> Result<Option<FocusTarget>, String> {
    let mut errors = Vec::new();
    match capture_x11_focus_native() {
        Ok(result) => return Ok(result),
        Err(error) => errors.push(format!("x11rb：{error}")),
    }
    match run_tool(
        "xprop",
        &["-root", "_NET_ACTIVE_WINDOW"],
        Duration::from_millis(400),
    ) {
        Ok(output) => {
            if let Some(window_id) = parse_xprop_active_window(&output) {
                return Ok(Some(FocusTarget::X11 { window_id }));
            }
            if output.contains("window id #") {
                // 属性存在但窗口 ID 为 0 或不可解析时视为没有可恢复的活动窗口。
                return Ok(None);
            }
        }
        Err(error) => errors.push(format!("xprop：{error}")),
    }
    match run_tool("xdotool", &["getactivewindow"], Duration::from_millis(400)) {
        Ok(output) => {
            if let Some(window_id) = normalize_x11_window_id(output.trim()) {
                Ok(Some(FocusTarget::X11 { window_id }))
            } else {
                Ok(None)
            }
        }
        Err(error) => {
            errors.push(format!("xdotool：{error}"));
            Err(format!("无法读取 X11 前台窗口（{}）", errors.join("；")))
        }
    }
}

/// 用 x11rb 读取 X11 根窗口的 EWMH `_NET_ACTIVE_WINDOW` 属性，替代缺失的 xprop/xdotool。
///
/// 不开启子进程；窗口管理器未声明该属性或连接失败时返回 Err，由外部工具回退路径处理。
#[cfg(target_os = "linux")]
fn capture_x11_focus_native() -> Result<Option<FocusTarget>, String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto;

    let (connection, screen_num) =
        x11rb::connect(None).map_err(|error| format!("连接 X11 DISPLAY 失败：{error}"))?;
    let root = connection
        .setup()
        .roots
        .get(screen_num)
        .map(|screen| screen.root)
        .ok_or_else(|| "X11 setup 中没有对应的根窗口".to_owned())?;
    let active_atom = xproto::intern_atom(&connection, true, b"_NET_ACTIVE_WINDOW")
        .map_err(|error| format!("查询 _NET_ACTIVE_WINDOW atom 失败：{error}"))?
        .reply()
        .map_err(|error| format!("解析 _NET_ACTIVE_WINDOW atom 失败：{error}"))?
        .atom;
    if active_atom == x11rb::NONE {
        return Err("窗口管理器未声明 _NET_ACTIVE_WINDOW".to_owned());
    }
    let reply = xproto::get_property(&connection, false, root, active_atom, x11rb::NONE, 0, 1)
        .map_err(|error| format!("读取 _NET_ACTIVE_WINDOW 属性失败：{error}"))?
        .reply()
        .map_err(|error| format!("解析 _NET_ACTIVE_WINDOW 属性失败：{error}"))?;
    let Some(window) = reply.value32().and_then(|mut values| values.next()) else {
        return Err("X11 根窗口没有可读取的 _NET_ACTIVE_WINDOW 属性".to_owned());
    };
    if window == 0 {
        return Ok(None);
    }
    Ok(Some(FocusTarget::X11 {
        window_id: format!("0x{window:x}"),
    }))
}

/// 非 Linux 目标的 x11rb 占位：x11rb 仅是 Linux 目标依赖，保持共享模块可编译。
#[cfg(not(target_os = "linux"))]
fn capture_x11_focus_native() -> Result<Option<FocusTarget>, String> {
    Err("x11rb 原生 X11 焦点捕获仅在 Linux 目标可用".to_owned())
}

/// 用 x11rb 发送 EWMH `_NET_ACTIVE_WINDOW` ClientMessage 激活指定窗口。
///
/// 先检查根窗口 `_NET_SUPPORTED` 是否声明该协议，避免无窗口管理器的 Xvfb 静默吞消息；
/// 失败时由调用方回退已有的 xdotool/wmctrl 命令路径。请求本身只包含 32 位窗口 ID、
/// source indication=2（pager）与 CurrentTime，不依赖或猜测焦点窗口内容。
#[cfg(target_os = "linux")]
fn restore_x11_focus_native(window: u32) -> Result<(), String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{self, AtomEnum, ClientMessageEvent, EventMask};

    let (connection, screen_num) =
        x11rb::connect(None).map_err(|error| format!("连接 X11 DISPLAY 失败：{error}"))?;
    let root = connection
        .setup()
        .roots
        .get(screen_num)
        .map(|screen| screen.root)
        .ok_or_else(|| "X11 setup 中没有对应的根窗口".to_owned())?;
    let active_atom = xproto::intern_atom(&connection, true, b"_NET_ACTIVE_WINDOW")
        .map_err(|error| format!("查询 _NET_ACTIVE_WINDOW atom 失败：{error}"))?
        .reply()
        .map_err(|error| format!("解析 _NET_ACTIVE_WINDOW atom 失败：{error}"))?
        .atom;
    if active_atom == x11rb::NONE {
        return Err("窗口管理器未声明 _NET_ACTIVE_WINDOW".to_owned());
    }
    let supported_atom = xproto::intern_atom(&connection, true, b"_NET_SUPPORTED")
        .map_err(|error| format!("查询 _NET_SUPPORTED atom 失败：{error}"))?
        .reply()
        .map_err(|error| format!("解析 _NET_SUPPORTED atom 失败：{error}"))?
        .atom;
    if supported_atom == x11rb::NONE {
        return Err("窗口管理器未声明 _NET_SUPPORTED".to_owned());
    }
    let supported = xproto::get_property(
        &connection,
        false,
        root,
        supported_atom,
        u32::from(AtomEnum::ATOM),
        0,
        1024,
    )
    .map_err(|error| format!("读取 _NET_SUPPORTED 属性失败：{error}"))?
    .reply()
    .map_err(|error| format!("解析 _NET_SUPPORTED 属性失败：{error}"))?;
    let supports_active = supported
        .value32()
        .is_some_and(|mut atoms| atoms.any(|atom| atom == active_atom));
    if !supports_active {
        return Err("窗口管理器未声明支持 _NET_ACTIVE_WINDOW".to_owned());
    }

    let event = ClientMessageEvent::new(
        32,
        root,
        active_atom,
        [window, 2, x11rb::CURRENT_TIME, 0, 0],
    );
    xproto::send_event(
        &connection,
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )
    .map_err(|error| format!("发送 _NET_ACTIVE_WINDOW 请求失败：{error}"))?
    .check()
    .map_err(|error| format!("X11 _NET_ACTIVE_WINDOW 请求被拒绝：{error}"))?;
    connection
        .flush()
        .map_err(|error| format!("刷新 X11 连接失败：{error}"))?;
    Ok(())
}

/// 非 Linux 目标的 x11rb 占位：保持恢复焦点共享分支可编译。
#[cfg(not(target_os = "linux"))]
fn restore_x11_focus_native(_window: u32) -> Result<(), String> {
    Err("x11rb 原生 X11 焦点恢复仅在 Linux 目标可用".to_owned())
}

/// 解析 `xprop -root _NET_ACTIVE_WINDOW` 输出中的窗口 ID；`0x0` 返回 `None`。
pub(crate) fn parse_xprop_active_window(output: &str) -> Option<String> {
    let marker = "window id #";
    let start = output.find(marker)? + marker.len();
    let rest = output[start..].trim();
    let token = rest.split_whitespace().next()?.trim_end_matches(',');
    normalize_x11_window_id(token)
}

/// 把十进制或十六进制 X11 窗口 ID 归一化为 `0x...`；0 与非法值返回 `None`。
pub(crate) fn normalize_x11_window_id(token: &str) -> Option<String> {
    let token = token.trim();
    let value = if let Some(hex) = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok()?
    } else {
        token.parse::<u64>().ok()?
    };
    if value == 0 {
        None
    } else {
        Some(format!("0x{value:x}"))
    }
}

/// 校验 X11 窗口标识格式，避免把异常字符串传给 xdotool/wmctrl。
fn valid_x11_window_id(window_id: &str) -> bool {
    x11_window_number(window_id).is_some()
}

/// 把 `0x...` 窗口标识转换为 X11 32 位 Window 类型；0、负数或超范围返回 `None`。
fn x11_window_number(window_id: &str) -> Option<u32> {
    let hex = window_id.strip_prefix("0x")?;
    u32::from_str_radix(hex, 16)
        .ok()
        .filter(|value| *value != 0)
}

/// 探测 Wayland 会话是否公开 `GlobalShortcuts` Portal 接口（只读，不注册快捷键）。
pub(crate) fn probe_wayland_portal() -> Result<bool, String> {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS")
        .map(|value| value.is_empty())
        .unwrap_or(true)
    {
        return Err("未设置 DBUS_SESSION_BUS_ADDRESS，无法查询 xdg-desktop-portal".to_owned());
    }
    let mut errors = Vec::new();
    match run_tool(
        "gdbus",
        &[
            "introspect",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
        ],
        Duration::from_millis(700),
    ) {
        Ok(output) => {
            return Ok(output.contains("org.freedesktop.portal.GlobalShortcuts"));
        }
        Err(error) => errors.push(format!("gdbus：{error}")),
    }
    match run_tool(
        "busctl",
        &[
            "--user",
            "introspect",
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
        ],
        Duration::from_millis(700),
    ) {
        Ok(output) => Ok(output.contains("org.freedesktop.portal.GlobalShortcuts")),
        Err(error) => {
            errors.push(format!("busctl：{error}"));
            Err(format!(
                "无法查询 xdg-desktop-portal GlobalShortcuts（{}）",
                errors.join("；")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造样例显示器，测试只覆盖纯解析和定位，不调用真实桌面命令。
    fn monitor(name: &str, x: i32, y: i32, w: u32, h: u32, primary: bool) -> MonitorInfo {
        MonitorInfo {
            name: name.to_owned(),
            x,
            y,
            width: w,
            height: h,
            work_x: x,
            work_y: y,
            work_width: w,
            work_height: h,
            scale: 1.0,
            primary,
        }
    }

    /// 上缘居中定位在多屏、负坐标和小屏下都要夹取到工作区内部。
    #[test]
    fn placement_uses_cursor_monitor_and_clamps() {
        let monitors = vec![
            monitor("primary", 0, 0, 1920, 1080, true),
            monitor("left", -1280, 0, 1280, 1024, false),
        ];
        let primary = place_window(800, 480, &monitors, Some((100, 100)), None);
        assert_eq!(primary.monitor.as_ref().expect("有屏幕").name, "primary");
        assert_eq!(primary.x, 560);
        assert_eq!(primary.y, (1080.0 * 0.08_f64).round() as i32);
        assert_eq!((primary.width, primary.height), (800, 480));

        let left = place_window(800, 480, &monitors, Some((-100, 100)), None);
        assert_eq!(left.monitor.as_ref().expect("有屏幕").name, "left");
        assert_eq!(left.x, -1280 + (1280 - 800) / 2);
        assert_eq!(left.y, (1024.0 * 0.08_f64).round() as i32);

        let tiny = place_window(
            1600,
            900,
            &[monitor("tiny", 0, 0, 680, 480, true)],
            None,
            None,
        );
        assert_eq!((tiny.x, tiny.y), (0, 0));
        assert_eq!((tiny.width, tiny.height), (680, 480));
    }

    /// 没有屏幕数据时必须保留尺寸并报告降级，不能伪造 1920x1080 屏幕。
    #[test]
    fn missing_monitor_is_degraded() {
        let placement = compute_window_placement_for(DesktopSession::Unknown, 800, 480);
        assert!(placement.monitor.is_none());
        assert!(placement.degraded.is_some());
        assert_eq!((placement.width, placement.height), (800, 480));
    }

    /// xrandr 解析应识别 primary、已连接输出和旋转/隔行标记，不把断开输出当作屏幕。
    #[test]
    fn parses_xrandr_monitors() {
        let sample = "\
Screen 0: minimum 8 x 8, current 4480 x 1440, maximum 32767 x 32767
HDMI-1 connected primary 2560x1440+0+0 (normal left inverted right x axis y axis) 597mm x 336mm
DP-1 connected 1920x1080i+2560+0 (normal left inverted right x axis y axis) 527mm x 296mm
DP-2 disconnected (normal left inverted right x axis y axis)
";
        let monitors = parse_xrandr(sample).expect("应解析出两块屏幕");
        assert_eq!(monitors.len(), 2);
        assert_eq!(monitors[0].name, "HDMI-1");
        assert!(monitors[0].primary);
        assert_eq!((monitors[0].width, monitors[0].height), (2560, 1440));
        assert_eq!(monitors[1].name, "DP-1");
        assert!(!monitors[1].primary);
        assert_eq!(
            (
                monitors[1].width,
                monitors[1].height,
                monitors[1].x,
                monitors[1].y
            ),
            (1920, 1080, 2560, 0)
        );
    }

    /// xdpyinfo 和 macOS 行式输出解析保持纯函数可测，不依赖本机安装对应工具。
    #[test]
    fn parses_xdpyinfo_and_macos_displays() {
        let xdpy = "name of display: :0\ndimensions:    1366x768 pixels (361x203 millimeters)\n";
        let monitor = parse_xdpyinfo(xdpy).expect("应解析 dimensions");
        assert_eq!((monitor.width, monitor.height), (1366, 768));
        assert_eq!((monitor.x, monitor.y), (0, 0));

        let mac = "C\t512.5\t300.2\nM\tBuilt-in\t0\t0\t1440\t900\t0\t25\t1440\t850\t2\t1\nM\tExternal\t-1920\t100\t1920\t1080\t-1920\t100\t1920\t1080\t1\t0\n";
        let (monitors, cursor) = parse_macos_displays(mac).expect("应解析 macOS 样例");
        assert_eq!(monitors.len(), 2);
        assert_eq!(cursor, Some((513, 300)));
        assert!(monitors[0].primary);
        assert_eq!(monitors[0].scale, 2.0);
        assert_eq!(monitors[0].work_y, 25);
        assert_eq!(monitors[1].name, "External");
        assert_eq!(monitors[1].x, -1920);
    }

    /// X11 窗口标识解析应拒绝 0 与非法内容，并归一化十六进制大小写。
    #[test]
    fn parses_x11_active_window() {
        let sample = "_NET_ACTIVE_WINDOW(WINDOW): window id # 0x3A00007\n";
        assert_eq!(
            parse_xprop_active_window(sample).as_deref(),
            Some("0x3a00007")
        );
        assert_eq!(parse_xprop_active_window("window id # 0x0"), None);
        assert_eq!(normalize_x11_window_id("1234").as_deref(), Some("0x4d2"));
        assert!(valid_x11_window_id("0x3a00007"));
        assert!(!valid_x11_window_id("3a00007"));
        assert!(!valid_x11_window_id("0x0"));
        assert_eq!(x11_window_number("0x3a00007"), Some(0x3a0_0007));
        assert_eq!(x11_window_number("0x100000000"), None);
    }
}
