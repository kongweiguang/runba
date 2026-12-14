// @author kongweiguang

//! 上下文校验：kind 与 payload 必须一一对应，资源句柄不能跨种类混用。

use std::collections::BTreeSet;

use crate::generated::types::*;
use crate::issue::{IssueCode, Issues, Result};
use crate::rules::{
    UrlUse, check_url, has_control, is_color_literal, is_number_literal, is_valid_context_date,
};

use super::finish;
use super::resource::check_resource_handle;

pub(crate) fn check_context(context: &Context, path: &str, issues: &mut Issues) {
    let payloads = [
        context.text.is_some(),
        context.url.is_some(),
        context.handle.is_some(),
        context.handles.is_some(),
    ];
    let payload_count = payloads.iter().filter(|present| **present).count();

    match context.kind {
        ContextKind::Empty => {
            if payload_count != 0 {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "empty context cannot carry a payload",
                );
            }
        }
        ContextKind::Text
        | ContextKind::Json
        | ContextKind::Number
        | ContextKind::Date
        | ContextKind::Expression
        | ContextKind::Color => {
            if payload_count != 1 || context.text.is_none() {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "text-like context takes exactly one text payload",
                );
            }
            if let Some(text) = &context.text {
                check_text_context(context.kind, text, &format!("{path}.text"), issues);
            }
        }
        ContextKind::Url => {
            if payload_count != 1 || context.url.is_none() {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "url context takes exactly one url payload",
                );
            }
            if let Some(url) = &context.url
                && let Err(reason) = check_url(url.as_str(), UrlUse::Context)
            {
                issues.push(IssueCode::InvalidUrl, format!("{path}.url"), reason);
            }
        }
        ContextKind::Image => {
            if payload_count != 1 || context.handle.is_none() {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "image context takes exactly one handle",
                );
            }
            if let Some(handle) = &context.handle {
                if handle.kind != ResourceKind::Image {
                    issues.push(
                        IssueCode::InvalidContext,
                        format!("{path}.handle.kind"),
                        "image context requires an image resource",
                    );
                }
                check_resource_handle(handle, &format!("{path}.handle"), issues);
            }
        }
        ContextKind::File => {
            if payload_count != 1 || context.handle.is_none() {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "file context takes exactly one handle",
                );
            }
            if let Some(handle) = &context.handle {
                if handle.kind != ResourceKind::File {
                    issues.push(
                        IssueCode::InvalidContext,
                        format!("{path}.handle.kind"),
                        "file context requires a file resource",
                    );
                }
                check_resource_handle(handle, &format!("{path}.handle"), issues);
            }
        }
        ContextKind::Files => {
            if payload_count != 1 || context.handles.is_none() {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "files context takes exactly one handles payload",
                );
            }
            if let Some(handles) = &context.handles {
                if handles.is_empty() {
                    issues.push(
                        IssueCode::InvalidContext,
                        format!("{path}.handles"),
                        "files context needs at least one handle",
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
                            "files context only accepts file resources",
                        );
                    }
                    check_resource_handle(handle, &handle_path, issues);
                }
            }
        }
    }
}

fn check_text_context(kind: ContextKind, text: &str, path: &str, issues: &mut Issues) {
    match kind {
        ContextKind::Json => {
            if serde_json::from_str::<serde_json::Value>(text).is_err() {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "json context text is not valid JSON",
                );
            }
        }
        ContextKind::Number => {
            if !is_number_literal(text) {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "number context must be a plain decimal literal",
                );
            }
        }
        ContextKind::Date => {
            if !is_valid_context_date(text) {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "date context must be an ISO date or UTC date-time",
                );
            }
        }
        ContextKind::Expression => {
            if has_control(text, false) {
                issues.push(
                    IssueCode::InvalidContext,
                    path,
                    "expression context must be single-line printable text",
                );
            }
        }
        ContextKind::Color if !is_color_literal(text) => {
            issues.push(
                IssueCode::InvalidContext,
                path,
                "color context must be #rrggbb or #rrggbbaa",
            );
        }
        _ => {}
    }
}

/// 校验上下文；空上下文、文本、JSON、日期、图片和文件句柄共用同一入口。
pub fn validate_context(context: &Context) -> Result<()> {
    let mut issues = Issues::new();
    check_context(context, "$", &mut issues);
    finish("Context", issues)
}
