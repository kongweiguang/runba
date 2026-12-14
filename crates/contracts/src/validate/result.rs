// @author kongweiguang

//! 结果条目、搜索结果集合与命令输出的校验。

use std::collections::BTreeSet;

use crate::generated::types::*;
use crate::issue::{IssueCode, Issues, Result};
use crate::rules::{ActionScope, action_key, char_len, format_stable_key, has_control, is_trimmed};

use super::finish;
use super::resource::{check_actions, check_icon};

/// 插件输出必须属于发起请求的插件；宿主搜索结果没有 owner。
pub(crate) type Owner<'a> = Option<(&'a PluginId, &'a CommandId)>;

pub(crate) fn check_result_item(
    item: &ResultItem,
    path: &str,
    issues: &mut Issues,
    owner: Owner<'_>,
) {
    if !is_trimmed(&item.title) || has_control(&item.title, false) {
        issues.push(
            IssueCode::InvalidContent,
            format!("{path}.title"),
            "title must be trimmed single-line text",
        );
    }
    if let Some(subtitle) = &item.subtitle
        && (!is_trimmed(subtitle) || has_control(subtitle, false))
    {
        issues.push(
            IssueCode::InvalidContent,
            format!("{path}.subtitle"),
            "subtitle must be trimmed single-line text",
        );
    }

    let id = item.id.as_str();
    match item.kind {
        ResultKind::Application => {
            if item.source != ResultSource::AppIndex {
                issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.source"),
                    "application items must come from app-index",
                );
            }
            if item.application_source.is_none() {
                issues.push(
                    IssueCode::MissingField,
                    format!("{path}.applicationSource"),
                    "application items must declare applicationSource",
                );
            }
            if item.plugin.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.plugin"),
                    "application items cannot reference a plugin command",
                );
            }
            if !id.starts_with("app:") {
                issues.push(
                    IssueCode::InvalidId,
                    format!("{path}.id"),
                    "application item id must start with app:",
                );
            }
        }
        ResultKind::Command => {
            if item.source != ResultSource::Plugin {
                issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.source"),
                    "command items must come from a plugin",
                );
            }
            if item.application_source.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.applicationSource"),
                    "command items cannot declare applicationSource",
                );
            }
            match &item.plugin {
                Some(reference) => {
                    let expected = format_stable_key(&reference.plugin_id, &reference.command_id);
                    if id != format!("plugin:{expected}") {
                        issues.push(
                            IssueCode::InvalidId,
                            format!("{path}.id"),
                            "command item id must equal plugin:<pluginId>:<commandId>",
                        );
                    }
                    if let Some((owner_plugin, owner_command)) = owner
                        && (&reference.plugin_id != owner_plugin
                            || &reference.command_id != owner_command)
                    {
                        issues.push(
                            IssueCode::InvalidResult,
                            format!("{path}.plugin"),
                            "plugin output references a different plugin command",
                        );
                    }
                }
                None => issues.push(
                    IssueCode::MissingField,
                    format!("{path}.plugin"),
                    "command items must declare their plugin reference",
                ),
            }
        }
        ResultKind::Custom => {
            if !matches!(item.source, ResultSource::Builtin | ResultSource::User) {
                issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.source"),
                    "custom items must come from builtin or user sources",
                );
            }
            if item.plugin.is_some() || item.application_source.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "custom items cannot reference plugins or application sources",
                );
            }
            let prefix_ok = match item.source {
                ResultSource::Builtin => id.starts_with("builtin:"),
                ResultSource::User => id.starts_with("user:"),
                _ => false,
            };
            if !prefix_ok {
                issues.push(
                    IssueCode::InvalidId,
                    format!("{path}.id"),
                    "custom item id prefix must match its source",
                );
            }
        }
    }

    let plugin_scope = item.source == ResultSource::Plugin;

    if let Some(icon) = &item.icon {
        check_icon(icon, &format!("{path}.icon"), issues, !plugin_scope);
    }

    check_match(item, path, issues);

    let scope = if plugin_scope {
        ActionScope::Plugin
    } else {
        ActionScope::Host
    };
    let owner_plugin = owner.map(|(plugin, _)| plugin);
    check_actions(
        std::slice::from_ref(&item.primary_action),
        &format!("{path}.primaryAction"),
        issues,
        scope,
        owner_plugin,
    );
    if let Some(actions) = &item.actions {
        check_actions(
            actions,
            &format!("{path}.actions"),
            issues,
            scope,
            owner_plugin,
        );
        let primary = action_key(&item.primary_action);
        if actions.iter().any(|action| action_key(action) == primary) {
            issues.push(
                IssueCode::InvalidAction,
                format!("{path}.actions"),
                "secondary actions must not repeat the primary action",
            );
        }
    }
}

fn check_match(item: &ResultItem, path: &str, issues: &mut Issues) {
    let Some(result_match) = &item.r#match else {
        return;
    };
    let match_path = format!("{path}.match");
    let field_length = match result_match.field {
        MatchField::Title => Some(char_len(&item.title)),
        MatchField::Subtitle => match &item.subtitle {
            Some(subtitle) => Some(char_len(subtitle)),
            None => {
                issues.push(
                    IssueCode::InvalidResult,
                    format!("{match_path}.field"),
                    "match field subtitle requires a subtitle",
                );
                None
            }
        },
        MatchField::Keywords => None,
    };
    let mut ranges = result_match.ranges.clone();
    ranges.sort_by_key(|range| (range.start, range.end));
    if ranges != result_match.ranges {
        issues.push(
            IssueCode::InvalidOrder,
            format!("{match_path}.ranges"),
            "match ranges must be sorted by start offset",
        );
    }
    let mut previous_end = 0_u32;
    for (index, range) in result_match.ranges.iter().enumerate() {
        let range_path = format!("{match_path}.ranges[{index}]");
        if range.end <= range.start {
            issues.push(
                IssueCode::InvalidRange,
                range_path.clone(),
                "match range end must be greater than start",
            );
        }
        if range.start < previous_end {
            issues.push(
                IssueCode::InvalidOrder,
                range_path.clone(),
                "match ranges must not overlap",
            );
        }
        if let Some(length) = field_length
            && range.end as usize > length
        {
            issues.push(
                IssueCode::InvalidResult,
                range_path.clone(),
                "match range exceeds the matched text length",
            );
        }
        previous_end = range.end;
    }
}

pub(crate) fn check_result_items(
    items: &[ResultItem],
    path: &str,
    issues: &mut Issues,
    owner: Owner<'_>,
) {
    let mut ids = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}[{index}]");
        if !ids.insert(item.id.as_str().to_owned()) {
            issues.push(
                IssueCode::DuplicateId,
                format!("{item_path}.id"),
                "duplicate result item id",
            );
        }
        check_result_item(item, &item_path, issues, owner);
    }
}

fn check_output_item(item: &OutputItem, path: &str, issues: &mut Issues, owner: Owner<'_>) {
    if !is_trimmed(&item.title) || has_control(&item.title, false) {
        issues.push(
            IssueCode::InvalidContent,
            format!("{path}.title"),
            "title must be trimmed single-line text",
        );
    }
    if let Some(subtitle) = &item.subtitle
        && (!is_trimmed(subtitle) || has_control(subtitle, false))
    {
        issues.push(
            IssueCode::InvalidContent,
            format!("{path}.subtitle"),
            "subtitle must be trimmed single-line text",
        );
    }
    if let Some(icon) = &item.icon {
        check_icon(icon, &format!("{path}.icon"), issues, false);
    }
    if let Some(actions) = &item.actions {
        check_actions(
            actions,
            &format!("{path}.actions"),
            issues,
            ActionScope::Plugin,
            owner.map(|(plugin, _)| plugin),
        );
    }
}

fn check_output_items(items: &[OutputItem], path: &str, issues: &mut Issues, owner: Owner<'_>) {
    for (index, item) in items.iter().enumerate() {
        check_output_item(item, &format!("{path}[{index}]"), issues, owner);
    }
}

pub(crate) fn check_output(output: &Output, path: &str, issues: &mut Issues, owner: Owner<'_>) {
    match output.kind {
        OutputKind::None => {
            if output.text.is_some() || output.items.is_some() || output.sensitive.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "none output cannot carry text, items or sensitivity",
                );
            }
        }
        OutputKind::Text => {
            if output.items.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    format!("{path}.items"),
                    "text output cannot carry items",
                );
            }
            match &output.text {
                Some(text) => {
                    if has_control(text, true) {
                        issues.push(
                            IssueCode::InvalidContent,
                            format!("{path}.text"),
                            "output text contains control characters",
                        );
                    }
                }
                None => issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "text output is missing text",
                ),
            }
        }
        OutputKind::Items => {
            if output.text.is_some() || output.sensitive.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "items output cannot carry text or sensitivity",
                );
            }
            match &output.items {
                Some(items) => {
                    if items.is_empty() {
                        issues.push(
                            IssueCode::InvalidRange,
                            format!("{path}.items"),
                            "items output needs at least one item",
                        );
                    }
                    check_output_items(items, &format!("{path}.items"), issues, owner);
                }
                None => issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "items output is missing items",
                ),
            }
        }
    }
}

/// 校验一个结果条目（宿主视角）。
pub fn validate_result_item(item: &ResultItem) -> Result<()> {
    let mut issues = Issues::new();
    check_result_item(item, "$", &mut issues, None);
    finish("ResultItem", issues)
}

/// 校验搜索结果集合；允许空集合，但条目 ID 必须唯一。
pub fn validate_result_set(set: &ResultSet) -> Result<()> {
    let mut issues = Issues::new();
    check_result_items(&set.items, "$.items", &mut issues, None);
    finish("ResultSet", issues)
}

/// 校验命令输出（不含请求上下文；输出条目仍必须是插件来源）。
pub fn validate_output(output: &Output) -> Result<()> {
    let mut issues = Issues::new();
    check_output(output, "$", &mut issues, None);
    finish("Output", issues)
}
