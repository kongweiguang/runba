// @author kongweiguang

//! 受控资源、图标和动作的共享校验。

use crate::generated::types::*;
use crate::issue::{IssueCode, Issues};
use crate::rules::{
    ActionScope, PathKind, UrlUse, action_allowed, action_key, check_absolute_path,
    check_relative_path, check_url, has_control, is_trimmed,
};

/// 资源句柄是插件接触外部文件/图片的唯一方式，因此名称、MIME 与种类必须自洽。
pub(crate) fn check_resource_handle(handle: &ResourceHandle, path: &str, issues: &mut Issues) {
    let name = handle.name.as_str();
    if name.contains('/') || name.contains('\\') || name.contains(':') {
        issues.push(
            IssueCode::InvalidResource,
            format!("{path}.name"),
            "resource name must be a plain file name",
        );
    }
    if !is_trimmed(name) || name == "." || name == ".." || has_control(name, false) {
        issues.push(
            IssueCode::InvalidResource,
            format!("{path}.name"),
            "resource name must be trimmed and printable",
        );
    }
    if handle.kind == ResourceKind::Image && !handle.mime.as_str().starts_with("image/") {
        issues.push(
            IssueCode::InvalidResource,
            format!("{path}.mime"),
            "image resources need an image/* MIME type",
        );
    }
}

/// 校验单个资源句柄。
pub fn validate_resource_handle(handle: &ResourceHandle) -> crate::issue::Result<()> {
    let mut issues = Issues::new();
    check_resource_handle(handle, "$", &mut issues);
    super::finish("ResourceHandle", issues)
}

/// 图标只在结果条目中出现；app 图标由宿主应用索引解析，插件结果不能伪造。
pub(crate) fn check_icon(icon: &Icon, path: &str, issues: &mut Issues, allow_app_icon: bool) {
    match icon.kind {
        IconKind::Builtin => {
            if icon.name.is_none() || icon.handle.is_some() || icon.app_id.is_some() {
                issues.push(
                    IssueCode::InvalidResult,
                    path,
                    "builtin icon takes exactly one name",
                );
            }
        }
        IconKind::Resource => {
            if icon.name.is_some() || icon.app_id.is_some() {
                issues.push(
                    IssueCode::InvalidResult,
                    path,
                    "resource icon takes exactly one handle",
                );
            }
            match &icon.handle {
                Some(handle) => {
                    if handle.kind != ResourceKind::Image {
                        issues.push(
                            IssueCode::InvalidResult,
                            format!("{path}.handle"),
                            "icon resource must be an image",
                        );
                    }
                    check_resource_handle(handle, &format!("{path}.handle"), issues);
                }
                None => issues.push(
                    IssueCode::InvalidResult,
                    path,
                    "resource icon is missing its handle",
                ),
            }
        }
        IconKind::App => {
            if !allow_app_icon {
                issues.push(
                    IssueCode::InvalidResult,
                    path,
                    "plugin results cannot reference host app icons",
                );
            }
            if icon.app_id.is_none() || icon.name.is_some() || icon.handle.is_some() {
                issues.push(
                    IssueCode::InvalidResult,
                    path,
                    "app icon takes exactly one appId",
                );
            }
        }
    }
}

/// 动作的字段组合必须与 kind 一致；不能靠可选字段把多个动作混在一起。
pub(crate) fn check_action(
    action: &Action,
    path: &str,
    issues: &mut Issues,
    scope: ActionScope,
    owner_plugin: Option<&PluginId>,
) {
    if !action_allowed(scope, action.kind) {
        issues.push(
            IssueCode::InvalidAction,
            path,
            format!("action {:?} is not allowed in this context", action.kind),
        );
    }
    match action.kind {
        ActionKind::OpenUrl => {
            if action.text.is_some()
                || action.app_id.is_some()
                || action.plugin_id.is_some()
                || action.command_id.is_some()
                || action.sensitive.is_some()
                || action.path.is_some()
                || action.arguments.is_some()
            {
                issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "open-url action contains unrelated fields",
                );
            }
            match &action.url {
                Some(url) => {
                    if let Err(reason) = check_url(url.as_str(), UrlUse::Action) {
                        issues.push(IssueCode::InvalidAction, format!("{path}.url"), reason);
                    }
                }
                None => issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "open-url action is missing url",
                ),
            }
        }
        ActionKind::CopyText => {
            if action.url.is_some()
                || action.app_id.is_some()
                || action.plugin_id.is_some()
                || action.command_id.is_some()
                || action.path.is_some()
                || action.arguments.is_some()
            {
                issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "copy-text action contains unrelated fields",
                );
            }
            match action.text.as_deref() {
                Some(text) => {
                    if has_control(text, true) {
                        issues.push(
                            IssueCode::InvalidContent,
                            format!("{path}.text"),
                            "copy text contains control characters",
                        );
                    }
                }
                None => issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "copy-text action is missing text",
                ),
            }
        }
        ActionKind::LaunchApp => {
            if action.text.is_some()
                || action.url.is_some()
                || action.plugin_id.is_some()
                || action.command_id.is_some()
                || action.sensitive.is_some()
                || action.path.is_some()
            {
                issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "launch-app action contains unrelated fields",
                );
            }
            if action.app_id.is_none() {
                issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "launch-app action is missing appId",
                );
            }
            if let Some(arguments) = &action.arguments {
                if arguments.len() > 16 {
                    issues.push(
                        IssueCode::InvalidAction,
                        format!("{path}.arguments"),
                        "launch arguments exceed 16 items",
                    );
                }
                for (index, argument) in arguments.iter().enumerate() {
                    if argument.is_empty() || has_control(argument, false) {
                        issues.push(
                            IssueCode::InvalidAction,
                            format!("{path}.arguments[{index}]"),
                            "launch argument must be non-empty printable text",
                        );
                    }
                }
            }
        }
        ActionKind::RevealApp => {
            if action.text.is_some()
                || action.url.is_some()
                || action.plugin_id.is_some()
                || action.command_id.is_some()
                || action.sensitive.is_some()
                || action.path.is_some()
                || action.arguments.is_some()
            {
                issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "reveal-app action contains unrelated fields",
                );
            }
            if action.app_id.is_none() {
                issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "reveal-app action is missing appId",
                );
            }
        }
        ActionKind::OpenPath | ActionKind::RevealPath => {
            if action.text.is_some()
                || action.url.is_some()
                || action.app_id.is_some()
                || action.plugin_id.is_some()
                || action.command_id.is_some()
                || action.sensitive.is_some()
                || action.arguments.is_some()
            {
                issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "path action contains unrelated fields",
                );
            }
            match &action.path {
                Some(path_value) => {
                    if let Err(reason) = check_absolute_path(path_value.as_str()) {
                        issues.push(IssueCode::InvalidAction, format!("{path}.path"), reason);
                    }
                }
                None => issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "path action is missing path",
                ),
            }
        }
        ActionKind::InvokeCommand => {
            if action.text.is_some()
                || action.url.is_some()
                || action.app_id.is_some()
                || action.sensitive.is_some()
                || action.path.is_some()
                || action.arguments.is_some()
            {
                issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "invoke-command action contains unrelated fields",
                );
            }
            if action.plugin_id.is_none() || action.command_id.is_none() {
                issues.push(
                    IssueCode::InvalidAction,
                    path,
                    "invoke-command action is missing pluginId or commandId",
                );
            }
            if scope == ActionScope::Plugin {
                match (&action.plugin_id, owner_plugin) {
                    (Some(target), Some(owner)) if target != owner => issues.push(
                        IssueCode::InvalidAction,
                        format!("{path}.pluginId"),
                        "plugin output can only invoke its own commands",
                    ),
                    (None, _) => {}
                    _ => {}
                }
            }
        }
    }
}

/// 动作列表去重。重复动作不一定破坏结构，但会让键盘选择和权限提示出现歧义，
/// 因此按行为目标而不是展示文案判定。
pub(crate) fn check_actions(
    actions: &[Action],
    path: &str,
    issues: &mut Issues,
    scope: ActionScope,
    owner_plugin: Option<&PluginId>,
) {
    let mut seen = std::collections::BTreeSet::new();
    for (index, action) in actions.iter().enumerate() {
        let item_path = format!("{path}[{index}]");
        check_action(action, &item_path, issues, scope, owner_plugin);
        let key = action_key(action);
        if !seen.insert(key) {
            issues.push(
                IssueCode::InvalidAction,
                item_path,
                "duplicate action target",
            );
        }
    }
}

/// 校验单个动作（宿主视角，允许全部受控动作）。
pub fn validate_action(action: &Action) -> crate::issue::Result<()> {
    let mut issues = Issues::new();
    check_action(action, "$", &mut issues, ActionScope::Host, None);
    super::finish("Action", issues)
}

/// 仅为清单中的相对路径预留统一入口，方便后续图标/入口分别检查。
pub(crate) fn check_manifest_path(value: &str, path: &str, issues: &mut Issues, kind: PathKind) {
    if let Err(reason) = check_relative_path(value, kind) {
        issues.push(IssueCode::InvalidPath, path, reason);
    }
}
