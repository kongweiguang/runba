// @author kongweiguang

//! 语义校验层。结构由 schema 解释器负责，这里只处理跨字段、跨对象和需要外部
//! 上下文（权限、请求关联、排序）的规则。

mod catalog;
mod context;
mod event;
mod host;
mod manifest;
mod message;
mod resource;
mod result;

pub use catalog::{validate_catalog, validate_catalog_version_manifest};
pub use context::validate_context;
pub use event::{validate_event, validate_event_for_instance};
pub use host::{
    validate_host_call, validate_host_call_for_request, validate_host_call_result,
    validate_host_call_result_for_request,
};
pub use manifest::validate_manifest;
pub use message::{
    validate_cancel, validate_cancel_exchange, validate_exchange, validate_request,
    validate_response,
};
pub use resource::{validate_action, validate_resource_handle};
pub use result::{validate_output, validate_result_item, validate_result_set};

use crate::issue::{IssueCode, Issues, Result};
use crate::rules::{has_control, is_trimmed};

/// 完成一次校验；空问题列表转为 Ok，其他转为带文档名的错误。
pub(crate) fn finish(document: &str, issues: Issues) -> Result<()> {
    issues.finish(document)
}

/// 展示文本的通用规则：不允许首尾空白或控制字符。标题、名称、说明都走这里，
/// 避免带隐藏字符的字符串进入搜索索引和界面。
pub(crate) fn check_display_text(
    value: &str,
    path: &str,
    issues: &mut Issues,
    allow_newline_tab: bool,
) {
    if !is_trimmed(value) {
        issues.push(
            IssueCode::InvalidContent,
            path,
            "text must not start or end with whitespace",
        );
    }
    if has_control(value, allow_newline_tab) {
        issues.push(
            IssueCode::InvalidContent,
            path,
            "text contains control characters",
        );
    }
}
