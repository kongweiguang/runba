// @author kongweiguang

//! 插件清单校验：运行时、入口、命令模式、权限粒度和声明式动作必须互相匹配。

use std::collections::BTreeSet;

use crate::generated::permission_policy;
use crate::generated::types::*;
use crate::issue::{IssueCode, Issues, Result};
use crate::rules::{
    ActionScope, PathKind, check_network_host, is_dangerous_permission, is_plugin_id, parse_semver,
    permission_parts,
};

use super::check_display_text;
use super::finish;
use super::resource::{check_actions, check_manifest_path};

pub fn validate_manifest(manifest: &Manifest) -> Result<()> {
    let mut issues = Issues::new();
    check_manifest(manifest, "$", &mut issues);
    finish("Manifest", issues)
}

pub(crate) fn check_manifest(manifest: &Manifest, path: &str, issues: &mut Issues) {
    check_display_text(&manifest.name, &format!("{path}.name"), issues, false);
    check_display_text(&manifest.author, &format!("{path}.author"), issues, false);
    check_display_text(
        &manifest.description,
        &format!("{path}.description"),
        issues,
        false,
    );
    if parse_semver(manifest.version.as_str()).is_none() {
        issues.push(
            IssueCode::InvalidVersion,
            format!("{path}.version"),
            "version is not a valid semantic version",
        );
    }
    if parse_semver(manifest.min_host_version.as_str()).is_none() {
        issues.push(
            IssueCode::InvalidVersion,
            format!("{path}.minHostVersion"),
            "minHostVersion is not a valid semantic version",
        );
    }

    if let Some(icon) = &manifest.icon {
        check_manifest_path(
            icon.as_str(),
            &format!("{path}.icon"),
            issues,
            PathKind::Icon,
        );
    }

    if let Some(instant_entry) = &manifest.instant_entry {
        check_manifest_path(
            instant_entry.as_str(),
            &format!("{path}.instantEntry"),
            issues,
            PathKind::Entry,
        );
    }
    let has_instant_commands = manifest
        .commands
        .iter()
        .any(|command| command.mode == CommandMode::Instant);

    match manifest.runtime {
        Runtime::Action => {
            if manifest.entry.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.entry"),
                    "action runtime must not declare an entry",
                );
            }
            if manifest.instant_entry.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.instantEntry"),
                    "only nsh may declare instantEntry",
                );
            }
        }
        Runtime::Script => {
            match &manifest.entry {
                Some(entry) => check_manifest_path(
                    entry.as_str(),
                    &format!("{path}.entry"),
                    issues,
                    PathKind::Entry,
                ),
                None => issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.entry"),
                    "script runtime requires an entry",
                ),
            }
            if manifest.instant_entry.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.instantEntry"),
                    "only nsh may declare instantEntry",
                );
            }
        }
        Runtime::Nsh => {
            match &manifest.entry {
                Some(entry) => check_manifest_path(
                    entry.as_str(),
                    &format!("{path}.entry"),
                    issues,
                    PathKind::Entry,
                ),
                None => issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.entry"),
                    "nsh requires a view entry",
                ),
            }
            match (&manifest.entry, &manifest.instant_entry) {
                (Some(entry), Some(instant_entry)) if entry == instant_entry => issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.instantEntry"),
                    "instantEntry must be an independent file from entry",
                ),
                (_, Some(_)) if !has_instant_commands => issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.instantEntry"),
                    "instantEntry is only allowed when an instant command exists",
                ),
                (_, None) if has_instant_commands => issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.instantEntry"),
                    "nsh instant commands require instantEntry",
                ),
                _ => {}
            }
        }
    }

    check_permissions(
        &manifest.permissions,
        manifest.runtime,
        &format!("{path}.permissions"),
        Some(&manifest.id),
        issues,
    );

    let mut command_ids = BTreeSet::new();
    for (index, command) in manifest.commands.iter().enumerate() {
        let command_path = format!("{path}.commands[{index}]");
        if !command_ids.insert(command.id.as_str().to_owned()) {
            issues.push(
                IssueCode::DuplicateId,
                format!("{command_path}.id"),
                "duplicate command id",
            );
        }
        check_display_text(
            &command.title,
            &format!("{command_path}.title"),
            issues,
            false,
        );
        if let Some(description) = &command.description {
            check_display_text(
                description,
                &format!("{command_path}.description"),
                issues,
                false,
            );
        }
        let mut keywords = BTreeSet::new();
        for (keyword_index, keyword) in command.keywords.iter().flatten().enumerate() {
            let keyword_path = format!("{command_path}.keywords[{keyword_index}]");
            check_display_text(keyword, &keyword_path, issues, false);
            if !keywords.insert(keyword.to_lowercase()) {
                issues.push(
                    IssueCode::DuplicateValue,
                    keyword_path,
                    "duplicate keyword ignoring case",
                );
            }
        }
        for (accept_index, accept) in command.accepts.iter().enumerate() {
            if *accept == ContextKind::Empty && command.mode == CommandMode::Instant {
                issues.push(
                    IssueCode::InvalidContext,
                    format!("{command_path}.accepts[{accept_index}]"),
                    "instant commands must consume real input, not empty",
                );
            }
        }

        if let Some(command_permissions) = &command.permissions {
            let manifest_permissions: BTreeSet<&str> = manifest
                .permissions
                .iter()
                .map(Permission::as_str)
                .collect();
            for (permission_index, permission) in command_permissions.iter().enumerate() {
                if !manifest_permissions.contains(permission.as_str()) {
                    issues.push(
                        IssueCode::InvalidPermission,
                        format!("{command_path}.permissions[{permission_index}]"),
                        "command permissions may only narrow the manifest permissions",
                    );
                }
            }
            check_permissions(
                command_permissions,
                manifest.runtime,
                &format!("{command_path}.permissions"),
                Some(&manifest.id),
                issues,
            );
        }

        match manifest.runtime {
            Runtime::Action => {
                if command.mode != CommandMode::Action {
                    issues.push(
                        IssueCode::InvalidCombination,
                        format!("{command_path}.mode"),
                        "action runtime commands must use mode action",
                    );
                }
                match &command.actions {
                    Some(actions) => {
                        if actions.is_empty() {
                            issues.push(
                                IssueCode::InvalidAction,
                                format!("{command_path}.actions"),
                                "action command needs at least one action",
                            );
                        }
                        check_actions(
                            actions,
                            &format!("{command_path}.actions"),
                            issues,
                            ActionScope::Manifest,
                            None,
                        );
                    }
                    None => issues.push(
                        IssueCode::MissingField,
                        format!("{command_path}.actions"),
                        "action runtime commands must declare actions",
                    ),
                }
            }
            Runtime::Script => {
                if command.mode == CommandMode::View {
                    issues.push(
                        IssueCode::InvalidCombination,
                        format!("{command_path}.mode"),
                        "script runtime does not render views",
                    );
                }
                if command.actions.is_some() {
                    issues.push(
                        IssueCode::InvalidCombination,
                        format!("{command_path}.actions"),
                        "script runtime cannot declare manifest actions",
                    );
                }
            }
            Runtime::Nsh => {
                if !matches!(command.mode, CommandMode::View | CommandMode::Instant) {
                    issues.push(
                        IssueCode::InvalidCombination,
                        format!("{command_path}.mode"),
                        "nsh runtime commands must use mode view or instant",
                    );
                }
                if command.actions.is_some() {
                    issues.push(
                        IssueCode::InvalidCombination,
                        format!("{command_path}.actions"),
                        "nsh runtime cannot declare manifest actions",
                    );
                }
            }
        }
    }
}

/// 权限目录与参数规则由清单和市场共用。`owner` 用于禁止命令调用自身；
/// 市场版本没有运行时语义，但仍检查目录成员和参数形状。
pub(crate) fn check_permissions(
    permissions: &[Permission],
    runtime: Runtime,
    path: &str,
    owner: Option<&PluginId>,
    issues: &mut Issues,
) {
    if runtime == Runtime::Action && !permissions.is_empty() {
        issues.push(
            IssueCode::InvalidCombination,
            path,
            "action runtime cannot request host permissions",
        );
    }
    let mut has_clipboard_read = false;
    for permission in permissions {
        let (base, argument) = permission_parts(permission.as_str());
        if is_dangerous_permission(base) {
            issues.push(
                IssueCode::DangerousPermission,
                path,
                format!("permission {base} is not supported by v1"),
            );
            continue;
        }
        if permission_policy(base).is_none() {
            issues.push(
                IssueCode::InvalidPermission,
                path,
                format!("unknown permission {base}"),
            );
            continue;
        }
        if base == "clipboard.read" {
            has_clipboard_read = true;
        }
        match base {
            "network" => match argument {
                Some(host) => {
                    if let Err(reason) = check_network_host(host, true) {
                        issues.push(
                            IssueCode::InvalidPermission,
                            path,
                            format!("network permission host is invalid: {reason}"),
                        );
                    }
                }
                None => issues.push(
                    IssueCode::InvalidPermission,
                    path,
                    "network permission requires a host argument",
                ),
            },
            "command.invoke" => match argument {
                Some(target) => {
                    if !is_plugin_id(target) {
                        issues.push(
                            IssueCode::InvalidPermission,
                            path,
                            "command.invoke argument must be a plugin id",
                        );
                    } else if owner.is_some_and(|owner| owner.as_str() == target) {
                        issues.push(
                            IssueCode::InvalidPermission,
                            path,
                            "command.invoke cannot target the declaring plugin itself",
                        );
                    }
                }
                None => issues.push(
                    IssueCode::InvalidPermission,
                    path,
                    "command.invoke requires a target plugin id",
                ),
            },
            _ => {
                if argument.is_some() {
                    issues.push(
                        IssueCode::InvalidPermission,
                        path,
                        format!("permission {base} does not take an argument"),
                    );
                }
            }
        }
    }
    if permissions
        .iter()
        .any(|permission| permission.as_str() == "clipboard.watch")
        && !has_clipboard_read
    {
        issues.push(
            IssueCode::InvalidPermission,
            path,
            "clipboard.watch also requires clipboard.read",
        );
    }
}
