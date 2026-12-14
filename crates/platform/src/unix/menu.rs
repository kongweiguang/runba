// @author kongweiguang

//! 菜单/托盘动作模型，供 P09 或后续原生托盘实现渲染并转发到同一 IPC 动作。

use super::shortcut::ShortcutStatus;

/// 菜单项对应的会话动作；不直接包含系统句柄，便于 GPUI/原生托盘共享。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Toggle,
    Quit,
}

/// 单项菜单描述：`action` 为空表示只读状态行，`enabled` 控制是否可点击。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub action: Option<MenuAction>,
}

/// 根据当前可见状态和快捷键状态生成菜单模型。
///
/// 切换项与退出项固定可用，快捷键行明确提示需要系统绑定或冲突，避免把未注册的
/// 原生热键显示为已生效；P09 可将这些条目映射为 macOS 菜单栏或 Linux 托盘菜单。
pub fn menu_entries(visible: bool, shortcut: &ShortcutStatus) -> Vec<MenuEntry> {
    let toggle_label = if visible {
        "隐藏 Runba"
    } else {
        "显示 Runba"
    };
    let shortcut_label = if shortcut.native_registration {
        format!(
            "快捷键：{}（已注册）",
            shortcut
                .native_shortcut
                .as_deref()
                .unwrap_or(shortcut.requested.as_str())
        )
    } else if let Some(conflict) = &shortcut.conflict {
        format!("快捷键：{conflict}")
    } else {
        format!(
            "快捷键：{}（需系统绑定 {}）",
            shortcut.requested, shortcut.fallback_command
        )
    };
    vec![
        MenuEntry {
            id: "toggle".to_owned(),
            label: toggle_label.to_owned(),
            enabled: true,
            action: Some(MenuAction::Toggle),
        },
        MenuEntry {
            id: "shortcut-status".to_owned(),
            label: shortcut_label,
            enabled: false,
            action: None,
        },
        MenuEntry {
            id: "quit".to_owned(),
            label: "退出 Runba".to_owned(),
            enabled: true,
            action: Some(MenuAction::Quit),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unix::desktop::DesktopSession;
    use crate::unix::shortcut::shortcut_status_for;

    /// 菜单模型随可见状态切换文案，并且只把真实动作暴露为可点击项。
    #[test]
    fn menu_entries_reflect_state() {
        let status = shortcut_status_for("Alt+Space", DesktopSession::Unknown).expect("状态");
        let hidden = menu_entries(false, &status);
        assert_eq!(hidden[0].label, "显示 Runba");
        assert_eq!(hidden[0].action, Some(MenuAction::Toggle));
        assert!(hidden[1].action.is_none());
        assert_eq!(hidden[2].action, Some(MenuAction::Quit));

        let shown = menu_entries(true, &status);
        assert_eq!(shown[0].label, "隐藏 Runba");
        assert!(shown[1].label.contains("runba toggle"));
    }
}
