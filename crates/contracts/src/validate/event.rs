// @author kongweiguang

//! 宿主事件：主题与剪贴板订阅的最小载荷，必须带实例代次和订阅 ID。

use std::collections::BTreeSet;

use crate::generated::types::*;
use crate::issue::{IssueCode, Issues, Result};

use super::finish;
use super::resource::check_resource_handle;

pub fn validate_event(event: &Event) -> Result<()> {
    let mut issues = Issues::new();
    check_event(event, "$", &mut issues);
    finish("Event", issues)
}

/// 事件必须属于当前活实例和代次；过期事件由宿主直接丢弃，而不是投递后让插件猜测。
pub fn validate_event_for_instance(
    event: &Event,
    instance_id: &Uuid,
    generation: u64,
) -> Result<()> {
    let mut issues = Issues::new();
    check_event(event, "$", &mut issues);
    if &event.instance_id != instance_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            "$.instanceId",
            "event instanceId does not match the live instance",
        );
    }
    if event.generation != generation {
        issues.push(
            IssueCode::InvalidCorrelation,
            "$.generation",
            "event generation does not match the live instance generation",
        );
    }
    finish("Event", issues)
}

pub(crate) fn check_event(event: &Event, path: &str, issues: &mut Issues) {
    match event.kind {
        EventKind::ThemeChanged => {
            if event.dark.is_none()
                || event.entry_kind.is_some()
                || event.text.is_some()
                || event.handle.is_some()
                || event.handles.is_some()
                || event.sensitive.is_some()
            {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "theme.changed takes exactly one dark flag",
                );
            }
        }
        EventKind::ClipboardChanged => {
            if event.dark.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "clipboard.changed cannot carry a theme flag",
                );
            }
            let entry_kind = event.entry_kind;
            let payload_count = [
                event.text.is_some(),
                event.handle.is_some(),
                event.handles.is_some(),
            ]
            .iter()
            .filter(|present| **present)
            .count();
            if entry_kind.is_none() || payload_count != 1 {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "clipboard.changed takes exactly one payload matching entryKind",
                );
            }
            match entry_kind {
                Some(ClipboardEntryKind::Text) => {
                    if event.text.is_none() || event.handle.is_some() || event.handles.is_some() {
                        issues.push(
                            IssueCode::InvalidContext,
                            path,
                            "text clipboard event requires text only",
                        );
                    }
                }
                Some(ClipboardEntryKind::Image) => match &event.handle {
                    Some(handle) => {
                        if event.text.is_some() || event.handles.is_some() {
                            issues.push(
                                IssueCode::InvalidContext,
                                path,
                                "image clipboard event requires one handle only",
                            );
                        }
                        if handle.kind != ResourceKind::Image {
                            issues.push(
                                IssueCode::InvalidContext,
                                format!("{path}.handle.kind"),
                                "image clipboard event requires an image resource",
                            );
                        }
                        check_resource_handle(handle, &format!("{path}.handle"), issues);
                    }
                    None => issues.push(
                        IssueCode::InvalidContext,
                        path,
                        "image clipboard event is missing its handle",
                    ),
                },
                Some(ClipboardEntryKind::Files) => match &event.handles {
                    Some(handles) => {
                        if event.text.is_some() || event.handle.is_some() {
                            issues.push(
                                IssueCode::InvalidContext,
                                path,
                                "files clipboard event requires handles only",
                            );
                        }
                        if handles.is_empty() {
                            issues.push(
                                IssueCode::InvalidContext,
                                format!("{path}.handles"),
                                "files clipboard event needs at least one handle",
                            );
                        }
                        let mut ids = BTreeSet::new();
                        for (index, handle) in handles.iter().enumerate() {
                            let handle_path = format!("{path}.handles[{index}]");
                            if !ids.insert(handle.id.as_str().to_owned()) {
                                issues.push(
                                    IssueCode::InvalidResource,
                                    format!("{handle_path}.id"),
                                    "duplicate resource handle",
                                );
                            }
                            if handle.kind != ResourceKind::File {
                                issues.push(
                                    IssueCode::InvalidContext,
                                    format!("{handle_path}.kind"),
                                    "files clipboard event only accepts file resources",
                                );
                            }
                            check_resource_handle(handle, &handle_path, issues);
                        }
                    }
                    None => issues.push(
                        IssueCode::InvalidContext,
                        path,
                        "files clipboard event is missing its handles",
                    ),
                },
                None => {}
            }
        }
    }
}
