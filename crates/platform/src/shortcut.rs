// @author kongweiguang

//! 全局快捷键的跨平台解析与校验。
//!
//! 解析结果用同一套结构同时服务 Windows 注册、冲突提示候选和 P09 设置界面；
//! 放在独立模块是为了避免平台 API 依赖污染纯解析逻辑，也便于在无桌面环境验证。

use std::fmt;

/// 快捷键主键；只接受字母、数字、常用命名键和功能键，避免把任意符号映射成
/// 依赖键盘布局的虚拟键而产生平台差异。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutKey {
    Letter(char),
    Digit(u8),
    Space,
    Tab,
    Enter,
    Function(u8),
}

/// 规范化后的全局快捷键。
///
/// 修饰键单独布尔字段便于注册时映射到平台位掩码；展示顺序固定为
/// `Ctrl+Alt+Shift+Win`，保证解析、展示、状态报告和冲突建议一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: ShortcutKey,
}

impl Shortcut {
    /// 返回界面设计约定的默认快捷键 `Alt+Space`；单独构造函数让默认值只有一处来源。
    pub fn default_shortcut() -> Self {
        Self {
            ctrl: false,
            alt: true,
            shift: false,
            win: false,
            key: ShortcutKey::Space,
        }
    }

    /// 解析用户或配置文件输入的快捷键文本。
    ///
    /// 至少要求一个修饰键，避免误注册纯字母或单独空格导致普通输入被劫持；
    /// 重复修饰键直接拒绝，防止同一文本存在多种解释而破坏回显一致性。
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("快捷键不能为空".to_owned());
        }
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut win = false;
        let mut key: Option<ShortcutKey> = None;
        for raw_part in trimmed.split('+') {
            let part = raw_part.trim();
            if part.is_empty() {
                return Err(format!("快捷键 `{trimmed}` 含空段"));
            }
            let lower = part.to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" => {
                    if ctrl {
                        return Err(format!("快捷键 `{trimmed}` 重复声明 Ctrl"));
                    }
                    ctrl = true;
                }
                "alt" => {
                    if alt {
                        return Err(format!("快捷键 `{trimmed}` 重复声明 Alt"));
                    }
                    alt = true;
                }
                "shift" => {
                    if shift {
                        return Err(format!("快捷键 `{trimmed}` 重复声明 Shift"));
                    }
                    shift = true;
                }
                "win" | "super" | "meta" => {
                    if win {
                        return Err(format!("快捷键 `{trimmed}` 重复声明 Win"));
                    }
                    win = true;
                }
                _ => {
                    let parsed_key = parse_key(part, &lower)
                        .ok_or_else(|| format!("快捷键 `{trimmed}` 含不支持的按键 `{part}`"))?;
                    if key.replace(parsed_key).is_some() {
                        return Err(format!("快捷键 `{trimmed}` 声明了多个主键"));
                    }
                }
            }
        }
        let Some(key) = key else {
            return Err(format!("快捷键 `{trimmed}` 缺少主键"));
        };
        if !(ctrl || alt || shift || win) {
            return Err(format!(
                "快捷键 `{trimmed}` 至少需要一个修饰键（Ctrl/Alt/Shift/Win）"
            ));
        }
        Ok(Self {
            ctrl,
            alt,
            shift,
            win,
            key,
        })
    }

    /// 规范化展示文本；也作为 IPC 与状态报告的稳定键，调用方不要自行拼写修饰键顺序。
    pub fn normalized(&self) -> String {
        let mut parts = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl".to_owned());
        }
        if self.alt {
            parts.push("Alt".to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        if self.win {
            parts.push("Win".to_owned());
        }
        parts.push(self.key.label());
        parts.join("+")
    }

    /// 判断当前快捷键是否命中平台保留或明显不可用的组合，供错误说明和建议过滤使用。
    pub fn is_reserved(&self) -> bool {
        // Win+L 是锁定工作站、Win+D 显示桌面等系统保留键，提前提示可以避免用户反复尝试。
        self.win
            && !self.ctrl
            && !self.alt
            && !self.shift
            && matches!(
                self.key,
                ShortcutKey::Letter('L') | ShortcutKey::Letter('D')
            )
    }
}

impl ShortcutKey {
    /// 生成展示与序列化共用的按键名称，字母统一大写避免 `alt+a` 与 `Alt+A` 双身份。
    pub fn label(&self) -> String {
        match self {
            Self::Letter(letter) => letter.to_string(),
            Self::Digit(digit) => digit.to_string(),
            Self::Space => "Space".to_owned(),
            Self::Tab => "Tab".to_owned(),
            Self::Enter => "Enter".to_owned(),
            Self::Function(number) => format!("F{number}"),
        }
    }
}

/// 解析主键部分；只支持稳定名称，中文别名仅覆盖空格和回车以减少键盘布局歧义。
fn parse_key(part: &str, lower: &str) -> Option<ShortcutKey> {
    match lower {
        "space" | "空格" => return Some(ShortcutKey::Space),
        "tab" => return Some(ShortcutKey::Tab),
        "enter" | "return" | "回车" => return Some(ShortcutKey::Enter),
        _ => {}
    }
    if let Some(number) = lower.strip_prefix('f') {
        if let Ok(index) = number.parse::<u8>()
            && (1..=24).contains(&index)
        {
            return Some(ShortcutKey::Function(index));
        }
        return None;
    }
    let mut chars = part.chars();
    let first = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if first.is_ascii_alphabetic() {
        return Some(ShortcutKey::Letter(first.to_ascii_uppercase()));
    }
    if let Some(digit) = first.to_digit(10) {
        return Some(ShortcutKey::Digit(digit as u8));
    }
    None
}

/// 为冲突提示生成改键候选；固定候选顺序便于界面展示稳定，也避免随机建议导致测试不确定。
pub fn conflict_suggestions(requested: &Shortcut) -> Vec<String> {
    let candidates = [
        Shortcut {
            ctrl: true,
            alt: true,
            shift: false,
            win: false,
            key: ShortcutKey::Space,
        },
        Shortcut {
            ctrl: false,
            alt: true,
            shift: true,
            win: false,
            key: ShortcutKey::Space,
        },
        Shortcut {
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            key: ShortcutKey::Space,
        },
        Shortcut {
            ctrl: true,
            alt: true,
            shift: true,
            win: false,
            key: ShortcutKey::Function(12),
        },
    ];
    candidates
        .into_iter()
        .filter(|candidate| candidate != requested)
        .take(3)
        .map(|candidate| candidate.normalized())
        .collect()
}

/// 输出规范化文本，日志和错误消息中不泄露未经校验的原始输入结构。
impl fmt::Display for Shortcut {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.normalized())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认值与常见大小写、空格写法必须归一为同一快捷键，防止配置和展示漂移。
    #[test]
    fn parses_default_and_normalizes_spelling() {
        let default = Shortcut::default_shortcut();
        assert_eq!(default.normalized(), "Alt+Space");
        assert_eq!(Shortcut::parse("alt+space").unwrap(), default);
        assert_eq!(Shortcut::parse("  Alt + Space ").unwrap(), default);
        assert_eq!(Shortcut::parse("Alt+空格").unwrap(), default);
        assert_eq!(
            Shortcut::parse("ctrl+shift+f12").unwrap().normalized(),
            "Ctrl+Shift+F12"
        );
        assert_eq!(Shortcut::parse("Win+9").unwrap().normalized(), "Win+9");
        assert_eq!(
            Shortcut::parse("Super+Tab").unwrap().normalized(),
            "Win+Tab"
        );
    }

    /// 非法或危险输入必须显式报错，不能悄悄注册成其他按键或空快捷键。
    #[test]
    fn rejects_invalid_shortcuts() {
        for bad in [
            "",
            "Alt",
            "Space",
            "Alt+",
            "Alt+Space+Space",
            "Alt+Ctrl+Alt+Space",
            "Alt+F25",
            "Alt+Foo",
            "Alt+!",
            "Alt+Space+F1",
        ] {
            assert!(Shortcut::parse(bad).is_err(), "应拒绝 {bad:?}");
        }
        let win_l = Shortcut::parse("Win+L").unwrap();
        assert!(win_l.is_reserved());
        assert!(!Shortcut::parse("Alt+Space").unwrap().is_reserved());
    }

    /// 冲突候选不能重复当前快捷键，且每项都能被同一解析器重新接受。
    #[test]
    fn conflict_suggestions_are_valid_and_distinct() {
        let requested = Shortcut::parse("Alt+Space").unwrap();
        let suggestions = conflict_suggestions(&requested);
        assert_eq!(suggestions.len(), 3);
        assert!(!suggestions.iter().any(|item| item == "Alt+Space"));
        for item in &suggestions {
            let parsed = Shortcut::parse(item).expect("候选必须可解析");
            assert_eq!(parsed.normalized(), *item);
        }
    }
}
