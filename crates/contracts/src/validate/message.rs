// @author kongweiguang

//! 请求、响应、取消与请求/回执关联校验。

use crate::generated::types::*;
use crate::issue::{IssueCode, Issues, Result};
use crate::rules::has_control;

use super::context::check_context;
use super::finish;
use super::result::check_output;

pub(crate) fn check_request(request: &Request, path: &str, issues: &mut Issues) {
    check_context(&request.context, &format!("{path}.context"), issues);
}

pub(crate) fn check_response(response: &Response, path: &str, issues: &mut Issues) {
    match response.status {
        ResponseStatus::Ok => {
            if response.error.is_some() || response.cancel_reason.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "ok response cannot carry error or cancelReason",
                );
            }
            match &response.output {
                Some(output) => check_output(output, &format!("{path}.output"), issues, None),
                None => issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "ok response is missing output",
                ),
            }
        }
        ResponseStatus::Error => {
            if response.output.is_some() || response.cancel_reason.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "error response cannot carry output or cancelReason",
                );
            }
            match &response.error {
                Some(error) => check_error_body(error, &format!("{path}.error"), issues),
                None => issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "error response is missing error",
                ),
            }
        }
        ResponseStatus::Cancelled => {
            if response.output.is_some() || response.error.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "cancelled response cannot carry output or error",
                );
            }
            if response.cancel_reason.is_none() {
                issues.push(
                    IssueCode::InvalidCombination,
                    path,
                    "cancelled response is missing cancelReason",
                );
            }
        }
    }
}

pub(crate) fn check_error_body(error: &ErrorBody, path: &str, issues: &mut Issues) {
    if !error.message.trim().is_empty()
        && (has_control(&error.message, true) || error.message.trim() != error.message)
    {
        issues.push(
            IssueCode::InvalidContent,
            format!("{path}.message"),
            "error message must be trimmed text without control characters",
        );
    }
}

/// 校验请求；上下文资源句柄在内部逐项检查。
pub fn validate_request(request: &Request) -> Result<()> {
    let mut issues = Issues::new();
    check_request(request, "$", &mut issues);
    finish("Request", issues)
}

/// 校验响应；输出条目必须来自插件，但具体插件由 exchange 校验补充。
pub fn validate_response(response: &Response) -> Result<()> {
    let mut issues = Issues::new();
    check_response(response, "$", &mut issues);
    finish("Response", issues)
}

/// 校验取消消息。
pub fn validate_cancel(_cancel: &Cancel) -> Result<()> {
    finish("Cancel", Issues::new())
}

/// 请求与响应必须属于同一实例、同一代次、同一请求。输出条目还必须指向请求的
/// 插件和命令，防止插件把结果伪装成别的命令。
pub fn validate_exchange(request: &Request, response: &Response) -> Result<()> {
    let mut issues = Issues::new();
    check_request(request, "request", &mut issues);
    check_response(response, "response", &mut issues);
    if request.request_id != response.request_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            "response.requestId",
            "response requestId does not match the request",
        );
    }
    if request.instance_id != response.instance_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            "response.instanceId",
            "response instanceId does not match the request",
        );
    }
    if request.generation != response.generation {
        issues.push(
            IssueCode::InvalidCorrelation,
            "response.generation",
            "response generation does not match the request",
        );
    }
    if let Some(output) = &response.output {
        check_output(
            output,
            "response.output",
            &mut issues,
            Some((&request.plugin_id, &request.command_id)),
        );
    }
    finish("Exchange", issues)
}

/// 取消消息与请求的关联校验。
pub fn validate_cancel_exchange(request: &Request, cancel: &Cancel) -> Result<()> {
    let mut issues = Issues::new();
    check_request(request, "request", &mut issues);
    if request.request_id != cancel.request_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            "cancel.requestId",
            "cancel requestId does not match the request",
        );
    }
    if request.instance_id != cancel.instance_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            "cancel.instanceId",
            "cancel instanceId does not match the request",
        );
    }
    if request.generation != cancel.generation {
        issues.push(
            IssueCode::InvalidCorrelation,
            "cancel.generation",
            "cancel generation does not match the request",
        );
    }
    finish("CancelExchange", issues)
}
