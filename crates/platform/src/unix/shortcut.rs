// @author kongweiguang

//! 快捷键解析、系统占用预检与 Wayland Portal / 外部绑定降级说明。

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use super::desktop::{DesktopSession, detect_session, probe_wayland_portal};
use super::process::run_tool;

/// 快捷键能力报告：始终诚实标明未自动注册原生热键，并给出绑定 `runba toggle` 的替代路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutStatus {
    pub session: DesktopSession,
    pub requested: String,
    pub native_registration: bool,
    pub native_shortcut: Option<String>,
    pub tray_available: bool,
    pub tray_reason: Option<String>,
    pub conflict: Option<String>,
    pub portal: Option<PortalStatus>,
    pub fallback_command: String,
    pub instructions: Vec<String>,
}

/// Wayland `GlobalShortcuts` Portal 只读探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalStatus {
    pub available: bool,
    pub detail: String,
}

/// 组合后的修饰键集合；解析时忽略重复修饰键但保留至少一个修饰键的约束。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Modifiers {
    pub(crate) ctrl: bool,
    pub(crate) alt: bool,
    pub(crate) shift: bool,
    pub(crate) super_key: bool,
}

impl Modifiers {
    /// 是否至少包含一个修饰键；无修饰键的全局快捷键容易误触，因此解析阶段直接拒绝。
    fn any(self) -> bool {
        self.ctrl || self.alt || self.shift || self.super_key
    }

    /// 生成跨 GNOME/KDE/macOS 冲突比较使用的规范键序字符串。
    fn canonical(self, key: Key) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("ctrl".to_owned());
        }
        if self.alt {
            parts.push("alt".to_owned());
        }
        if self.shift {
            parts.push("shift".to_owned());
        }
        if self.super_key {
            parts.push("super".to_owned());
        }
        parts.push(key.canonical_name());
        parts.join("+")
    }

    /// 按平台习惯生成可读显示名，macOS 用 Command/Option，其余用 Super。
    fn display(self, key: Key, session: DesktopSession) -> String {
        let mut parts = Vec::new();
        if session == DesktopSession::MacOs {
            if self.ctrl {
                parts.push("Control".to_owned());
            }
            if self.alt {
                parts.push("Option".to_owned());
            }
            if self.shift {
                parts.push("Shift".to_owned());
            }
            if self.super_key {
                parts.push("Command".to_owned());
            }
        } else {
            if self.ctrl {
                parts.push("Ctrl".to_owned());
            }
            if self.alt {
                parts.push("Alt".to_owned());
            }
            if self.shift {
                parts.push("Shift".to_owned());
            }
            if self.super_key {
                parts.push("Super".to_owned());
            }
        }
        parts.push(key.display_name());
        parts.join("+")
    }

    /// 转换为 macOS symbolic hotkeys 使用的 NSEvent 修饰位标志。
    fn mac_flags(self) -> i64 {
        let mut flags = 0;
        if self.shift {
            flags |= 1 << 17;
        }
        if self.ctrl {
            flags |= 1 << 18;
        }
        if self.alt {
            flags |= 1 << 19;
        }
        if self.super_key {
            flags |= 1 << 20;
        }
        flags
    }
}

/// 允许解析的快捷键主键；覆盖设计默认 Space、字母数字和 F1–F24。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    Space,
    Tab,
    Enter,
    Letter(char),
    Digit(char),
    Function(u8),
}

impl Key {
    /// 解析主键 token；大小写不敏感，但拒绝未知键名以免产生无法比较的冲突结果。
    fn parse(token: &str) -> Result<Self, String> {
        let lower = token.trim().to_ascii_lowercase();
        match lower.as_str() {
            "space" | "空格" => return Ok(Self::Space),
            "tab" => return Ok(Self::Tab),
            "enter" | "return" | "回车" => return Ok(Self::Enter),
            _ => {}
        }
        let mut chars = lower.chars();
        if let (Some(character), None) = (chars.next(), chars.next()) {
            if character.is_ascii_alphabetic() {
                return Ok(Self::Letter(character.to_ascii_uppercase()));
            }
            if character.is_ascii_digit() {
                return Ok(Self::Digit(character));
            }
        }
        if let Some(rest) = lower.strip_prefix('f')
            && !rest.is_empty()
            && rest.chars().all(|character| character.is_ascii_digit())
            && let Ok(number) = rest.parse::<u8>()
            && (1..=24).contains(&number)
        {
            return Ok(Self::Function(number));
        }
        Err(format!("不支持的快捷键主键：{token}"))
    }

    /// 统一的主键规范名，用于跨桌面配置比较。
    fn canonical_name(self) -> String {
        match self {
            Self::Space => "space".to_owned(),
            Self::Tab => "tab".to_owned(),
            Self::Enter => "enter".to_owned(),
            Self::Letter(character) => character.to_ascii_lowercase().to_string(),
            Self::Digit(digit) => digit.to_string(),
            Self::Function(number) => format!("f{number}"),
        }
    }

    /// 用于状态和引导文案的显示名。
    pub(crate) fn display_name(self) -> String {
        match self {
            Self::Space => "Space".to_owned(),
            Self::Tab => "Tab".to_owned(),
            Self::Enter => "Enter".to_owned(),
            Self::Letter(character) => character.to_string(),
            Self::Digit(digit) => digit.to_string(),
            Self::Function(number) => format!("F{number}"),
        }
    }

    /// 美国布局下 macOS 虚拟键码，仅用于读取系统符号热键冲突；未知键返回 `None`。
    pub(crate) fn mac_keycode(self) -> Option<i64> {
        let code = match self {
            Self::Space => 49,
            Self::Tab => 48,
            Self::Enter => 36,
            Self::Letter(character) => match character {
                'A' => 0,
                'S' => 1,
                'D' => 2,
                'F' => 3,
                'H' => 4,
                'G' => 5,
                'Z' => 6,
                'X' => 7,
                'C' => 8,
                'V' => 9,
                'B' => 11,
                'Q' => 12,
                'W' => 13,
                'E' => 14,
                'R' => 15,
                'Y' => 16,
                'T' => 17,
                'O' => 31,
                'U' => 32,
                'I' => 34,
                'P' => 35,
                'L' => 37,
                'J' => 38,
                'K' => 40,
                'N' => 45,
                'M' => 46,
                _ => return None,
            },
            Self::Digit(character) => match character {
                '1' => 18,
                '2' => 19,
                '3' => 20,
                '4' => 21,
                '6' => 22,
                '5' => 23,
                '9' => 25,
                '7' => 26,
                '8' => 28,
                '0' => 29,
                _ => return None,
            },
            Self::Function(number) => match number {
                1 => 122,
                2 => 120,
                3 => 99,
                4 => 118,
                5 => 96,
                6 => 97,
                7 => 98,
                8 => 100,
                9 => 101,
                10 => 109,
                11 => 103,
                12 => 111,
                13 => 105,
                14 => 107,
                15 => 113,
                16 => 106,
                17 => 64,
                18 => 79,
                19 => 80,
                20 => 90,
                _ => return None,
            },
        };
        Some(code)
    }
}

/// 已解析并规范化的快捷键规格。
#[derive(Debug, Clone)]
pub(crate) struct ShortcutSpec {
    pub(crate) modifiers: Modifiers,
    pub(crate) key: Key,
    pub(crate) display: String,
    pub(crate) canonical: String,
}

impl ShortcutSpec {
    /// 转换为共享设置模型使用的规范写法（Ctrl/Alt/Shift/Win 顺序）；
    /// 不直接用平台显示名，避免 macOS 的 Option/Command 或 Linux 的 Super 导致设置回读不一致。
    pub(crate) fn shared_label(&self) -> String {
        let mut parts = Vec::new();
        if self.modifiers.ctrl {
            parts.push("Ctrl".to_owned());
        }
        if self.modifiers.alt {
            parts.push("Alt".to_owned());
        }
        if self.modifiers.shift {
            parts.push("Shift".to_owned());
        }
        if self.modifiers.super_key {
            parts.push("Win".to_owned());
        }
        parts.push(self.key.display_name());
        parts.join("+")
    }
}

impl ShortcutStatus {
    /// 返回共享设置模型可直接比对的请求快捷键标签；无法解析时保留原值以免丢失诊断信息。
    pub fn shared_requested_label(&self) -> String {
        parse_spec(&self.requested, self.session)
            .map(|spec| spec.shared_label())
            .unwrap_or_else(|_| self.requested.clone())
    }

    /// 返回当前实际生效快捷键的共享规范标签；未注册时返回 None，避免把请求值冒充生效值。
    pub fn shared_active_label(&self) -> Option<String> {
        self.native_shortcut.as_ref().map(|raw| {
            parse_spec(raw, self.session)
                .map(|spec| spec.shared_label())
                .unwrap_or_else(|_| raw.clone())
        })
    }
}

/// 查询当前会话的快捷键状态与降级引导。
///
/// 空字符串与非法规格直接返回错误，与共享 `Shortcut::parse` 及 CLI 预检一致；
/// 检测到已知系统占用时仍返回状态，由界面显示冲突并引导改键。
pub fn shortcut_status(shortcut: &str) -> Result<ShortcutStatus, String> {
    shortcut_status_for(shortcut, detect_session())
}

/// 指定会话类型的快捷键状态入口；显式查询可执行只读系统探测，主线程会话启动不走这里。
pub(crate) fn shortcut_status_for(
    shortcut: &str,
    session: DesktopSession,
) -> Result<ShortcutStatus, String> {
    let spec = parse_spec(shortcut, session)?;
    Ok(status_from_spec_inner(&spec, session, true))
}

/// 基于已解析快捷键生成不启动外部探测进程的状态。
///
/// 会话在启动原生注册前复用该状态；macOS 的 `defaults`、Linux 的 `gsettings` 与
/// Wayland `gdbus` 探测均在主线程之外不可用，因此这里保持纯计算，真实冲突与
/// Portal 结果由原生注册/后台线程回写 `ShortcutStatus`，避免阻塞主线程与 IPC。
pub(crate) fn status_from_spec(spec: &ShortcutSpec, session: DesktopSession) -> ShortcutStatus {
    status_from_spec_inner(spec, session, false)
}

/// 组装快捷键状态；仅显式 `shortcut_status` 查询允许执行外部只读探测。
fn status_from_spec_inner(
    spec: &ShortcutSpec,
    session: DesktopSession,
    probe_external: bool,
) -> ShortcutStatus {
    let conflict = if probe_external {
        match session {
            DesktopSession::MacOs => detect_macos_conflict(spec),
            DesktopSession::X11 | DesktopSession::Wayland => detect_linux_conflict(spec),
            DesktopSession::Unknown => None,
        }
    } else {
        None
    };
    let portal = if probe_external && session == DesktopSession::Wayland {
        Some(match probe_wayland_portal() {
            Ok(true) => PortalStatus {
                available: true,
                detail: "检测到 org.freedesktop.portal.GlobalShortcuts 接口".to_owned(),
            },
            Ok(false) => PortalStatus {
                available: false,
                detail: "xdg-desktop-portal 未公开 GlobalShortcuts 接口".to_owned(),
            },
            Err(error) => PortalStatus {
                available: false,
                detail: error,
            },
        })
    } else {
        None
    };
    let instructions = build_instructions(session, spec, conflict.as_deref(), portal.as_ref());
    ShortcutStatus {
        session,
        requested: spec.display.clone(),
        native_registration: false,
        native_shortcut: None,
        tray_available: false,
        tray_reason: None,
        conflict,
        portal,
        fallback_command: "runba toggle".to_owned(),
        instructions,
    }
}

/// 为冲突提示生成稳定的改键候选；候选都经过同一解析器与平台显示转换。
pub(crate) fn suggestions_for(spec: &ShortcutSpec, session: DesktopSession) -> Vec<String> {
    [
        "Ctrl+Alt+Space",
        "Alt+Shift+Space",
        "Ctrl+Shift+Space",
        "Ctrl+Alt+Shift+F12",
    ]
    .into_iter()
    .filter_map(|candidate| parse_spec(candidate, session).ok())
    .filter(|candidate| candidate.canonical != spec.canonical)
    .map(|candidate| candidate.display)
    .take(3)
    .collect()
}

/// 解析快捷键字符串为规范规格，并生成平台显示名。
///
/// 兼容平台共享 `Shortcut::parse` 的主键/修饰键写法，同时接受 macOS 习惯的
/// `Option`/`Command` 别名；空字符串、重复修饰键、多主键和系统保留组合直接拒绝，
/// 与 Windows 入口保持一致，避免配置在两端得到不同解释。
pub(crate) fn parse_spec(raw: &str, session: DesktopSession) -> Result<ShortcutSpec, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("快捷键不能为空".to_owned());
    }
    let mut modifiers = Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
        super_key: false,
    };
    let mut key: Option<Key> = None;
    for raw_part in text.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            return Err(format!("快捷键 `{text}` 含空段"));
        }
        let lower = part.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" => {
                if modifiers.ctrl {
                    return Err(format!("快捷键 `{text}` 重复声明 Ctrl"));
                }
                modifiers.ctrl = true;
            }
            "alt" | "option" | "opt" => {
                if modifiers.alt {
                    return Err(format!("快捷键 `{text}` 重复声明 Alt/Option"));
                }
                modifiers.alt = true;
            }
            "shift" => {
                if modifiers.shift {
                    return Err(format!("快捷键 `{text}` 重复声明 Shift"));
                }
                modifiers.shift = true;
            }
            "super" | "meta" | "cmd" | "command" | "win" | "windows" | "logo" => {
                if modifiers.super_key {
                    return Err(format!("快捷键 `{text}` 重复声明 Super/Win/Command"));
                }
                modifiers.super_key = true;
            }
            _ => {
                let parsed_key = Key::parse(part)?;
                if key.replace(parsed_key).is_some() {
                    return Err(format!("快捷键 `{text}` 声明了多个主键"));
                }
            }
        }
    }
    let Some(key) = key else {
        return Err(format!("快捷键 `{text}` 缺少主键"));
    };
    if !modifiers.any() {
        return Err(format!(
            "快捷键 `{text}` 至少需要一个修饰键（Ctrl/Alt/Shift/Super）"
        ));
    }
    if modifiers.super_key
        && !modifiers.ctrl
        && !modifiers.alt
        && !modifiers.shift
        && matches!(key, Key::Letter('L' | 'D'))
    {
        return Err(format!("快捷键 `{text}` 被系统保留，请改用其他组合"));
    }
    Ok(ShortcutSpec {
        modifiers,
        key,
        display: modifiers.display(key, session),
        canonical: modifiers.canonical(key),
    })
}

/// 根据会话、冲突和 Portal 探测结果生成简洁的中文降级说明，不自动修改系统设置。
fn build_instructions(
    session: DesktopSession,
    spec: &ShortcutSpec,
    conflict: Option<&str>,
    portal: Option<&PortalStatus>,
) -> Vec<String> {
    let mut lines = Vec::new();
    match session {
        DesktopSession::MacOs => {
            if let Some(conflict) = conflict {
                lines.push(format!(
                    "快捷键冲突：{conflict}；请改用其他组合，菜单与 IPC 入口仍可用。"
                ));
            }
            lines.push(format!(
                "macOS 原生全局热键未在本模块注册；请在系统设置/快捷指令中为命令 runba toggle 绑定 {}。",
                spec.display
            ));
        }
        DesktopSession::Wayland => {
            if let Some(portal) = portal {
                lines.push(format!(
                    "Wayland Portal：{}（{}）；本模块仅做只读探测，未建立持久 D-Bus 会话注册快捷键。",
                    if portal.available { "检测到 GlobalShortcuts" } else { "不可用" },
                    portal.detail
                ));
            }
            if let Some(conflict) = conflict {
                lines.push(format!("快捷键冲突：{conflict}；请改用其他组合。"));
            }
            lines.push(custom_binding_instruction(spec, true));
            lines.push(
                "Wayland 下窗口定位与跨应用焦点恢复受合成器限制；不可用时由 P09/合成器处理。"
                    .to_owned(),
            );
        }
        DesktopSession::X11 => {
            if let Some(conflict) = conflict {
                lines.push(format!("快捷键冲突：{conflict}；请改用其他组合。"));
            }
            lines.push(custom_binding_instruction(spec, false));
            lines.push(
                "X11 原生抓键需要平台依赖或 X11 绑定；当前降级为系统快捷键调用 runba toggle。"
                    .to_owned(),
            );
        }
        DesktopSession::Unknown => {
            if let Some(conflict) = conflict {
                lines.push(format!("快捷键冲突：{conflict}。"));
            }
            lines.push(format!(
                "未识别图形会话类型；请在可用桌面中为命令 runba toggle 绑定 {}。",
                spec.display
            ));
        }
    }
    lines
}

/// 按桌面环境给出不修改系统的绑定指引；Wayland 额外明确合成器设置入口。
fn custom_binding_instruction(spec: &ShortcutSpec, wayland: bool) -> String {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if desktop.contains("kde") {
        format!(
            "请在 KDE 系统设置 → 快捷键 → 自定义 → 命令或 URL 中新增 runba toggle 并绑定 {}。",
            spec.display
        )
    } else if desktop.contains("gnome")
        || desktop.contains("unity")
        || desktop.contains("cinnamon")
        || desktop.contains("mate")
    {
        format!(
            "请在 GNOME 设置 → 键盘 → 自定义快捷键中新增命令 runba toggle 并绑定 {}。",
            spec.display
        )
    } else if wayland {
        format!(
            "请在当前 Wayland 合成器的快捷键设置中新增命令 runba toggle 并绑定 {}。",
            spec.display
        )
    } else {
        format!(
            "请在桌面环境的键盘快捷键设置中为命令 runba toggle 绑定 {}。",
            spec.display
        )
    }
}

/// macOS 冲突检测：读取系统符号热键 plist，失败时只对已知默认系统组合做保守提示。
fn detect_macos_conflict(spec: &ShortcutSpec) -> Option<String> {
    match run_tool(
        "defaults",
        &["export", "com.apple.symbolichotkeys", "-"],
        Duration::from_millis(600),
    ) {
        Ok(xml) => macos_conflict_from_symbolic_hotkeys(&xml, spec),
        Err(_) => {
            if spec.key == Key::Space
                && spec.modifiers.super_key
                && !spec.modifiers.ctrl
                && !spec.modifiers.alt
                && !spec.modifiers.shift
            {
                Some("macOS 默认 Spotlight（Command+Space）可能占用该组合".to_owned())
            } else if spec.key == Key::Space
                && spec.modifiers.ctrl
                && !spec.modifiers.super_key
                && !spec.modifiers.alt
                && !spec.modifiers.shift
            {
                Some("macOS 默认输入法切换（Control+Space）可能占用该组合".to_owned())
            } else {
                None
            }
        }
    }
}

/// 解析 AppleSymbolicHotKeys plist 中启用条目的 keycode 与修饰标志。
///
/// 只扫描空格/字母/数字/F 键对应的键码与 NSEvent 修饰位，避免为只读冲突检查引入
/// 额外 XML 依赖；解析失败时上层仍保留默认组合的保守提示。
fn macos_conflict_from_symbolic_hotkeys(xml: &str, spec: &ShortcutSpec) -> Option<String> {
    let keycode = spec.key.mac_keycode()?;
    let flags = spec.modifiers.mac_flags();
    let root_key = "<key>AppleSymbolicHotKeys</key>";
    let root_start = xml.find(root_key)? + root_key.len();
    let dict_open = root_start + xml[root_start..].find("<dict>")?;
    let dict_close = find_matching_dict(xml, dict_open)?;
    let block = &xml[dict_open + "<dict>".len()..dict_close];
    let mut position = 0;
    while let Some(relative) = block[position..].find("<key>") {
        let key_start = position + relative + "<key>".len();
        let Some(key_end_relative) = block[key_start..].find("</key>") else {
            break;
        };
        let key_end = key_start + key_end_relative;
        let id = block[key_start..key_end].trim();
        let Some(dict_relative) = block[key_end..].find("<dict>") else {
            break;
        };
        let entry_open = key_end + dict_relative;
        let Some(entry_close) = find_matching_dict(block, entry_open) else {
            break;
        };
        let entry = &block[entry_open..entry_close + "</dict>".len()];
        if id.chars().all(|character| character.is_ascii_digit())
            && entry_enabled(entry)
            && let Some(parameters) = parse_parameters(entry)
            && parameters.len() >= 3
            && parameters[1] == keycode
            && parameters[2] == flags
        {
            return Some(format!("macOS 系统符号热键 #{id} 已占用 {}", spec.display));
        }
        position = entry_close + "</dict>".len();
    }
    None
}

/// 找到与指定起始 `<dict>` 匹配的 `</dict>` 起始下标，支持嵌套字典。
fn find_matching_dict(text: &str, open_index: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut position = open_index;
    loop {
        let next_open = text[position..]
            .find("<dict>")
            .map(|offset| position + offset);
        let next_close = text[position..]
            .find("</dict>")
            .map(|offset| position + offset);
        match (next_open, next_close) {
            (Some(open), Some(close)) if open < close => {
                depth += 1;
                position = open + "<dict>".len();
            }
            (_, Some(close)) => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(close);
                }
                position = close + "</dict>".len();
            }
            _ => return None,
        }
    }
}

/// 判断单个符号热键条目是否启用了 `<true/>`，限定在 enabled 键附近的紧邻值。
fn entry_enabled(entry: &str) -> bool {
    let marker = "<key>enabled</key>";
    let Some(start) = entry.find(marker) else {
        return false;
    };
    let rest = &entry[start + marker.len()..];
    let end = rest.find("<key>").unwrap_or(rest.len());
    rest[..end].contains("<true/>")
}

/// 提取符号热键条目中 `parameters` 数组的整数列表。
fn parse_parameters(entry: &str) -> Option<Vec<i64>> {
    let key = "<key>parameters</key>";
    let start = entry.find(key)? + key.len();
    let rest = &entry[start..];
    let array_start = rest.find("<array>")? + "<array>".len();
    let array_end = rest[array_start..].find("</array>")? + array_start;
    let array = &rest[array_start..array_end];
    let mut values = Vec::new();
    let mut position = 0;
    while let Some(relative) = array[position..].find("<integer>") {
        let value_start = position + relative + "<integer>".len();
        let Some(value_end_relative) = array[value_start..].find("</integer>") else {
            break;
        };
        let value_end = value_start + value_end_relative;
        if let Ok(value) = array[value_start..value_end].trim().parse::<i64>() {
            values.push(value);
        }
        position = value_end + "</integer>".len();
    }
    Some(values)
}

/// Linux 冲突检测：只读 GNOME gsettings 与 KDE kglobalshortcutsrc，不写入系统配置。
fn detect_linux_conflict(spec: &ShortcutSpec) -> Option<String> {
    gnome_conflict(spec).or_else(|| kde_conflict(spec))
}

/// 检查 GNOME 内置键位与自定义键位是否已使用当前组合。
fn gnome_conflict(spec: &ShortcutSpec) -> Option<String> {
    for schema in [
        "org.gnome.shell.keybindings",
        "org.gnome.desktop.wm.keybindings",
    ] {
        if let Ok(output) = run_tool(
            "gsettings",
            &["list-recursively", schema],
            Duration::from_millis(700),
        ) && let Some((schema, key)) =
            gnome_conflict_in_listing(schema, &output, &spec.canonical)
        {
            return Some(format!(
                "GNOME 快捷键 {schema}.{key} 已占用 {}",
                spec.display
            ));
        }
    }
    let custom = run_tool(
        "gsettings",
        &[
            "get",
            "org.gnome.settings-daemon.plugins.media-keys",
            "custom-keybindings",
        ],
        Duration::from_millis(500),
    )
    .ok()?;
    for path in extract_quoted_strings(&custom).into_iter().take(16) {
        let schema =
            format!("org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:{path}");
        let Ok(binding) = run_tool(
            "gsettings",
            &["get", &schema, "binding"],
            Duration::from_millis(400),
        ) else {
            continue;
        };
        let Some(value) = strip_single_quoted(binding.trim()) else {
            continue;
        };
        if gnome_accelerator_canonical(value).as_deref() == Some(spec.canonical.as_str()) {
            let name = run_tool(
                "gsettings",
                &["get", &schema, "name"],
                Duration::from_millis(400),
            )
            .ok()
            .and_then(|output| strip_single_quoted(output.trim()).map(str::to_owned))
            .unwrap_or_else(|| path.to_owned());
            return Some(format!("GNOME 自定义快捷键“{name}”已占用 {}", spec.display));
        }
    }
    None
}

/// 在 `gsettings list-recursively` 输出中查找与规范组合一致的绑定项。
fn gnome_conflict_in_listing(
    default_schema: &str,
    output: &str,
    canonical: &str,
) -> Option<(String, String)> {
    for line in output.lines() {
        let mut parts = line.splitn(3, ' ');
        let Some(schema) = parts.next() else {
            continue;
        };
        let Some(key) = parts.next() else {
            continue;
        };
        let value = parts.next().unwrap_or("");
        let schema = if schema.is_empty() {
            default_schema
        } else {
            schema
        };
        for quoted in extract_quoted_strings(value) {
            if gnome_accelerator_canonical(quoted).as_deref() == Some(canonical) {
                return Some((schema.to_owned(), key.to_owned()));
            }
        }
    }
    None
}

/// 把 GNOME 快捷键语法（如 `<Control><Alt>space`、`<Super>t`）归一化为比较串。
fn gnome_accelerator_canonical(value: &str) -> Option<String> {
    let mut rest = value.trim();
    let mut modifiers = Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
        super_key: false,
    };
    let mut saw_modifier = false;
    while let Some(after_open) = rest.strip_prefix('<') {
        let close = after_open.find('>')?;
        let name = after_open[..close].to_ascii_lowercase();
        match name.as_str() {
            "control" | "ctrl" | "primary" => modifiers.ctrl = true,
            "alt" | "mod1" => modifiers.alt = true,
            "shift" => modifiers.shift = true,
            "super" | "mod4" | "meta" => modifiers.super_key = true,
            _ => return None,
        }
        saw_modifier = true;
        rest = &after_open[close + 1..];
    }
    if !saw_modifier || rest.is_empty() {
        return None;
    }
    let key = Key::parse(rest).ok()?;
    Some(modifiers.canonical(key))
}

/// 检查 KDE 快捷键配置中的已保存组合；只读取用户配置文件。
fn kde_conflict(spec: &ShortcutSpec) -> Option<String> {
    let home = std::env::var_os("HOME")?;
    let path = PathBuf::from(home).join(".config/kglobalshortcutsrc");
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > 2 * 1024 * 1024 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    kde_conflict_in_text(&text, &spec.canonical, &spec.display)
}

/// 在 KDE 配置文本中匹配节/键及逗号分隔的快捷键字段。
fn kde_conflict_in_text(text: &str, canonical: &str, display: &str) -> Option<String> {
    let mut section = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1].to_owned();
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        for field in value.split(',') {
            if let Some(parsed) = parse_kde_shortcut_token(field.trim())
                && parsed == canonical
            {
                return Some(format!(
                    "KDE 快捷键 {}/{} 已占用 {}",
                    section,
                    key.trim(),
                    display
                ));
            }
        }
    }
    None
}

/// 解析 KDE 快捷键 token（如 `Ctrl+Alt+Space`、`Meta+T`）为规范组合串。
fn parse_kde_shortcut_token(token: &str) -> Option<String> {
    if token.is_empty() {
        return None;
    }
    let parts: Vec<&str> = token.split('+').map(str::trim).collect();
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    let mut modifiers = Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
        super_key: false,
    };
    for part in &parts[..parts.len() - 1] {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers.ctrl = true,
            "alt" => modifiers.alt = true,
            "shift" => modifiers.shift = true,
            "meta" | "super" => modifiers.super_key = true,
            _ => return None,
        }
    }
    let key = Key::parse(parts.last()?).ok()?;
    Some(modifiers.canonical(key))
}

/// 从字符串中提取单引号或双引号包裹的简单值，用于解析 gsettings 数组输出。
fn extract_quoted_strings(text: &str) -> Vec<&str> {
    let mut values = Vec::new();
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let quote = bytes[index];
        if quote == b'\'' || quote == b'"' {
            let start = index + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != quote {
                end += 1;
            }
            if end < bytes.len() {
                if let Ok(value) = std::str::from_utf8(&bytes[start..end]) {
                    values.push(value);
                }
                index = end + 1;
                continue;
            }
        }
        index += 1;
    }
    values
}

/// 去掉单个 gsettings 字符串值外层的单引号。
fn strip_single_quoted(value: &str) -> Option<&str> {
    value.strip_prefix('\'')?.strip_suffix('\'')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 解析应接受平台别名并规范化显示名，同时拒绝无修饰键或未知键位。
    #[test]
    fn parses_shortcuts_and_rejects_invalid() {
        let mac = parse_spec("Alt+Space", DesktopSession::MacOs).expect("macOS 显示转换");
        assert_eq!(mac.display, "Option+Space");
        assert_eq!(mac.canonical, "alt+space");
        let mac_alias = parse_spec("Command+Shift+K", DesktopSession::MacOs).expect("Command 别名");
        assert_eq!(mac_alias.display, "Shift+Command+K");
        assert_eq!(mac_alias.canonical, "shift+super+k");

        let linux = parse_spec("control+alt+k", DesktopSession::X11).expect("Linux 组合");
        assert_eq!(linux.display, "Ctrl+Alt+K");
        assert_eq!(linux.canonical, "ctrl+alt+k");

        assert!(parse_spec("", DesktopSession::X11).is_err());
        assert!(parse_spec("Space", DesktopSession::X11).is_err());
        assert!(parse_spec("Alt+Banana", DesktopSession::X11).is_err());
        assert!(parse_spec("Alt++Space", DesktopSession::X11).is_err());
        assert!(parse_spec("Ctrl+Ctrl+Space", DesktopSession::X11).is_err());
        assert!(parse_spec("Super+L", DesktopSession::X11).is_err());
    }

    /// macOS 符号热键 XML 样例中启用的 Spotlight 组合应被识别为冲突。
    #[test]
    fn detects_macos_symbolic_hotkey_conflict() {
        let xml = r#"
<dict>
  <key>AppleSymbolicHotKeys</key>
  <dict>
    <key>64</key>
    <dict>
      <key>enabled</key>
      <true/>
      <key>value</key>
      <dict>
        <key>parameters</key>
        <array>
          <integer>32</integer>
          <integer>49</integer>
          <integer>1048576</integer>
        </array>
        <key>type</key>
        <string>standard</string>
      </dict>
    </dict>
    <key>65</key>
    <dict>
      <key>enabled</key>
      <false/>
      <key>value</key>
      <dict>
        <key>parameters</key>
        <array>
          <integer>32</integer>
          <integer>49</integer>
          <integer>524288</integer>
        </array>
      </dict>
    </dict>
  </dict>
</dict>
"#;
        let command = parse_spec("Command+Space", DesktopSession::MacOs).expect("Command+Space");
        let conflict =
            macos_conflict_from_symbolic_hotkeys(xml, &command).expect("Spotlight 应冲突");
        assert!(conflict.contains("#64"), "{conflict}");
        let option = parse_spec("Option+Space", DesktopSession::MacOs).expect("Option+Space");
        assert!(macos_conflict_from_symbolic_hotkeys(xml, &option).is_none());
    }

    /// GNOME 与 KDE 的配置样例应能匹配同一规范组合，同时不把未启用或不同组合误报。
    #[test]
    fn detects_gnome_and_kde_conflicts() {
        let listing = "\
org.gnome.desktop.wm.keybindings activate-window-menu ['<Alt>space']
org.gnome.desktop.wm.keybindings close ['<Alt>F4']
";
        let spec = parse_spec("Alt+Space", DesktopSession::X11).expect("Alt+Space");
        let found =
            gnome_conflict_in_listing("org.gnome.desktop.wm.keybindings", listing, &spec.canonical)
                .expect("应匹配 Alt+Space");
        assert_eq!(found.0, "org.gnome.desktop.wm.keybindings");
        assert_eq!(found.1, "activate-window-menu");
        assert!(
            gnome_conflict_in_listing(
                "org.gnome.desktop.wm.keybindings",
                listing,
                &parse_spec("Super+Space", DesktopSession::X11)
                    .expect("Super+Space")
                    .canonical
            )
            .is_none()
        );

        let kde = "[kwin]\nWindow Menu=Alt+Space,Alt+Space,Window Menu\n";
        let conflict =
            kde_conflict_in_text(kde, &spec.canonical, &spec.display).expect("应匹配 KDE 快捷键");
        assert!(conflict.contains("kwin/Window Menu"), "{conflict}");
        assert!(kde_conflict_in_text(kde, "ctrl+alt+t", "Ctrl+Alt+T").is_none());
    }

    /// 状态必须明确标注未原生注册，并提供绑定 runba toggle 的替代指引。
    #[test]
    fn unknown_session_reports_external_binding() {
        let status = shortcut_status_for("Alt+Space", DesktopSession::Unknown).expect("状态");
        assert!(!status.native_registration);
        assert_eq!(status.fallback_command, "runba toggle");
        assert!(
            status
                .instructions
                .iter()
                .any(|line| line.contains("runba toggle"))
        );
        assert!(status.portal.is_none());
    }

    /// 会话启动状态不得借道外部探测进程；冲突留给原生注册和 Portal 后台线程回写。
    #[test]
    fn offline_startup_status_skips_external_probes() {
        let mac_spec = parse_spec("Command+Space", DesktopSession::MacOs).expect("mac 快捷键");
        let mac_status = status_from_spec(&mac_spec, DesktopSession::MacOs);
        assert!(mac_status.conflict.is_none());
        assert!(mac_status.portal.is_none());

        let wayland_spec =
            parse_spec("Alt+Space", DesktopSession::Wayland).expect("Wayland 快捷键");
        let wayland_status = status_from_spec(&wayland_spec, DesktopSession::Wayland);
        assert!(wayland_status.conflict.is_none());
        assert!(wayland_status.portal.is_none());
    }

    /// 平台显示名回读为共享设置规范写法：macOS Option/Command 与 Linux Super 均不得外泄。
    #[test]
    fn shared_shortcut_labels_match_settings_model() {
        let mac_alt = parse_spec("Alt+Space", DesktopSession::MacOs).expect("mac Option");
        let mac_status = status_from_spec(&mac_alt, DesktopSession::MacOs);
        assert_eq!(mac_status.requested, "Option+Space");
        assert_eq!(mac_status.shared_requested_label(), "Alt+Space");
        let linux_super = parse_spec("Super+Shift+K", DesktopSession::X11).expect("Linux Super");
        let status = status_from_spec(&linux_super, DesktopSession::X11);
        assert_eq!(status.requested, "Shift+Super+K");
        assert_eq!(status.shared_requested_label(), "Shift+Win+K");
        let mut active = status.clone();
        active.native_registration = true;
        active.native_shortcut = Some("Shift+Super+K".to_owned());
        assert_eq!(active.shared_active_label().as_deref(), Some("Shift+Win+K"));
    }
}
