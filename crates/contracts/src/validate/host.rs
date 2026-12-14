// @author kongweiguang

//! 宿主调用校验：方法目录、权限授予、扁平参数与结果字段。
//!
//! 参数采用受控的扁平对象而不是任意嵌套 JSON：字段名、必填项和值类型都来自
//! host-methods.json；这样既能保持方法集合可演进，也不会让宽松字典吞掉坏数据。

use std::collections::BTreeSet;

use serde_json::Value;

use crate::generated::catalogs::{HostField, HostMethodPolicy, HostValueType, host_method_policy};
use crate::generated::types::*;
use crate::issue::{IssueCode, Issues, Result};
use crate::rules::{
    UrlUse, base64_decoded_len, char_len, check_url, grant_allows, has_control, is_base64,
    is_command_id, is_locale, is_mime_type, is_plugin_id, is_sha256, is_storage_key, is_trimmed,
    is_uuid, parse_semver, url_host,
};

use super::context::check_context;
use super::finish;
use super::message::check_error_body;
use super::resource::check_resource_handle;
use crate::generated::types::Context as ContractContext;
use crate::schema_validate::validate_shape;

const HOST_STRING_MAX: usize = 8192;
const HOST_TEXT_MAX: usize = 1048576;
const HOST_LIST_MAX: usize = 64;
const HOST_LIST_ITEM_MAX: usize = 1024;
const HOST_RESOURCE_MAX: usize = 100;

pub fn validate_host_call(call: &HostCall, grants: &[Permission]) -> Result<()> {
    let mut issues = Issues::new();
    check_host_call(call, grants, "$", &mut issues);
    finish("HostCall", issues)
}

pub(crate) fn check_host_call(
    call: &HostCall,
    grants: &[Permission],
    path: &str,
    issues: &mut Issues,
) {
    let Some(policy) = host_method_policy(call.method) else {
        issues.push(
            IssueCode::UnknownMethod,
            format!("{path}.method"),
            "host method is not present in host-methods.json",
        );
        return;
    };
    check_permission(call, policy, grants, path, issues);
    check_field_set(
        &call.args,
        policy.args,
        policy.optional,
        &format!("{path}.args"),
        IssueCode::InvalidArgument,
        issues,
    );
    check_method_arguments(call, path, issues);
}

fn check_permission(
    call: &HostCall,
    policy: &HostMethodPolicy,
    grants: &[Permission],
    path: &str,
    issues: &mut Issues,
) {
    let Some(required) = policy.permission else {
        return;
    };
    let required_argument = match required {
        "network" => call
            .args
            .get("url")
            .and_then(Value::as_str)
            .and_then(url_host),
        "command.invoke" => call
            .args
            .get("pluginId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        _ => None,
    };
    let allowed = grants
        .iter()
        .any(|grant| grant_allows(grant.as_str(), required, required_argument.as_deref()));
    if !allowed {
        issues.push(
            IssueCode::PermissionDenied,
            path,
            format!(
                "missing granted permission {required} for {}",
                call.method.as_str()
            ),
        );
    }
}

fn check_field_set(
    map: &std::collections::BTreeMap<String, Value>,
    fields: &[HostField],
    optional: &[&str],
    path: &str,
    code: IssueCode,
    issues: &mut Issues,
) {
    let allowed: BTreeSet<&str> = fields.iter().map(|field| field.name).collect();
    for name in map.keys() {
        if !allowed.contains(name.as_str()) {
            issues.push(
                code,
                format!("{path}.{name}"),
                format!("unexpected field {name}"),
            );
        }
    }
    for field in fields {
        let field_path = format!("{path}.{}", field.name);
        match map.get(field.name) {
            Some(value) => check_host_value(value, field.ty, &field_path, code, issues),
            None => {
                if !optional.contains(&field.name) {
                    issues.push(code, field_path, format!("missing field {}", field.name));
                }
            }
        }
    }
}

/// 校验一个 host-methods.json 声明的扁平值。资源句柄复用协议校验，
/// 文字/列表上限在这里执行，避免把大小限制散落到各方法。
fn check_host_value(
    value: &Value,
    ty: HostValueType,
    path: &str,
    code: IssueCode,
    issues: &mut Issues,
) {
    match ty {
        HostValueType::String => match value.as_str() {
            Some(text) if char_len(text) <= HOST_STRING_MAX => {}
            Some(_) => issues.push(code, path, "string is longer than 8192 characters"),
            None => issues.push(code, path, "expected string"),
        },
        HostValueType::Text => match value.as_str() {
            Some(text) if char_len(text) <= HOST_TEXT_MAX => {}
            Some(_) => issues.push(code, path, "text is longer than 1 MiB characters"),
            None => issues.push(code, path, "expected string"),
        },
        HostValueType::Integer => match value.as_i64() {
            Some(number) if number.unsigned_abs() <= 9007199254740991 => {}
            Some(_) => issues.push(code, path, "integer exceeds the JavaScript-safe range"),
            None => issues.push(code, path, "expected integer"),
        },
        HostValueType::Boolean => {
            if !value.is_boolean() {
                issues.push(code, path, "expected boolean");
            }
        }
        HostValueType::Null => {
            if !value.is_null() {
                issues.push(code, path, "expected null");
            }
        }
        HostValueType::StringOrNull => {
            if !value.is_null() && value.as_str().is_none() {
                issues.push(code, path, "expected string or null");
            }
        }
        HostValueType::Uuid => match value.as_str() {
            Some(text) if is_uuid(text) => {}
            Some(_) => issues.push(code, path, "expected lowercase UUID"),
            None => issues.push(code, path, "expected UUID string"),
        },
        HostValueType::Context => {
            if validate_shape("Context", value).is_err() {
                issues.push(code, path, "expected context object");
            } else {
                match serde_json::from_value::<ContractContext>(value.clone()) {
                    Ok(context) => check_context(&context, path, issues),
                    Err(_) => issues.push(code, path, "expected context object"),
                }
            }
        }
        HostValueType::Base64 => match value.as_str() {
            Some(text) if is_base64(text) => {}
            Some(_) => issues.push(code, path, "expected standard base64"),
            None => issues.push(code, path, "expected base64 string"),
        },
        HostValueType::Sha256 => match value.as_str() {
            Some(text) if is_sha256(text) => {}
            Some(_) => issues.push(code, path, "expected lowercase SHA-256"),
            None => issues.push(code, path, "expected SHA-256 string"),
        },
        HostValueType::StringList => match value.as_array() {
            Some(items) if items.len() <= HOST_LIST_MAX => {
                for (index, item) in items.iter().enumerate() {
                    match item.as_str() {
                        Some(text) if char_len(text) <= HOST_LIST_ITEM_MAX => {}
                        Some(_) => issues.push(
                            code,
                            format!("{path}[{index}]"),
                            "list item is longer than 1024 characters",
                        ),
                        None => issues.push(
                            code,
                            format!("{path}[{index}]"),
                            "list item must be a string",
                        ),
                    }
                }
            }
            Some(_) => issues.push(code, path, "list has more than 64 items"),
            None => issues.push(code, path, "expected string array"),
        },
        HostValueType::ResourceHandle => {
            match serde_json::from_value::<ResourceHandle>(value.clone()) {
                Ok(handle) => check_resource_handle(&handle, path, issues),
                Err(_) => issues.push(code, path, "expected resource handle"),
            }
        }
        HostValueType::ResourceHandles => match value.as_array() {
            Some(items) if items.len() <= HOST_RESOURCE_MAX => {
                let mut ids = BTreeSet::new();
                for (index, item) in items.iter().enumerate() {
                    let item_path = format!("{path}[{index}]");
                    match serde_json::from_value::<ResourceHandle>(item.clone()) {
                        Ok(handle) => {
                            if !ids.insert(handle.id.as_str().to_owned()) {
                                issues.push(code, item_path.clone(), "duplicate resource handle");
                            }
                            check_resource_handle(&handle, &item_path, issues);
                        }
                        Err(_) => issues.push(code, item_path, "expected resource handle"),
                    }
                }
            }
            Some(_) => issues.push(code, path, "resource list has more than 100 items"),
            None => issues.push(code, path, "expected resource handle array"),
        },
    }
}

fn check_method_arguments(call: &HostCall, path: &str, issues: &mut Issues) {
    let args_path = format!("{path}.args");
    match call.method {
        HostMethod::StorageGet | HostMethod::StorageDelete | HostMethod::SettingsGet => {
            check_key(call, "key", &args_path, issues);
        }
        HostMethod::StorageSet | HostMethod::SettingsSet => {
            check_key(call, "key", &args_path, issues);
        }
        HostMethod::StorageList => {
            if let Some(prefix) = call.args.get("prefix").and_then(Value::as_str)
                && !prefix.is_empty()
                && !is_storage_key(prefix)
            {
                issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.prefix"),
                    "prefix must be a storage key prefix",
                );
            }
        }
        HostMethod::NetworkFetch => check_network_arguments(call, &args_path, issues),
        HostMethod::AppOpenUrl => check_open_url_arguments(call, &args_path, issues),
        HostMethod::FilesPick => check_extensions(call, &args_path, issues),
        HostMethod::FilesSave => check_save_arguments(call, &args_path, issues),
        HostMethod::FilesReadText => {
            check_optional_integer(call, "maxBytes", 1, 1_048_576, &args_path, issues);
        }
        HostMethod::FilesReadBytes => {
            check_optional_integer(call, "offset", 0, 268_435_456, &args_path, issues);
            check_optional_integer(call, "maxBytes", 1, 4_194_304, &args_path, issues);
        }
        HostMethod::FilesWriteText | HostMethod::FilesWriteBytes => {
            // handleId/base64/append 的结构和大小由 host-methods.json 的 HostValueType 覆盖；
            // 句柄归属、读写方向与容量由宿主按句柄记录核验。
        }
        HostMethod::RandomBytes => {
            if let Some(length) = call.args.get("length").and_then(Value::as_i64)
                && !(1..=1024).contains(&length)
            {
                issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.length"),
                    "random length must be 1..=1024 bytes",
                );
            }
        }
        HostMethod::ClipboardWriteImage | HostMethod::ClipboardWritePng => {
            // 图片句柄归属/方向或 PNG 字节内容与体积/像素上限由宿主服务逐次核验；
            // 合同层先校验字段形状、base64 上限与权限。
        }
        HostMethod::ThemeSubscribe
        | HostMethod::ThemeUnsubscribe
        | HostMethod::ClipboardSubscribe
        | HostMethod::ClipboardUnsubscribe => {}
        HostMethod::ClipboardHistory => {
            check_clipboard_history_arguments(call, &args_path, issues);
        }
        HostMethod::ClipboardWriteText => {
            if let Some(text) = call.args.get("text").and_then(Value::as_str)
                && has_control(text, true)
            {
                issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.text"),
                    "clipboard text contains control characters",
                );
            }
        }
        HostMethod::DialogConfirm => {
            check_single_line_argument(call, "title", &args_path, issues);
            check_single_line_argument(call, "message", &args_path, issues);
            check_single_line_argument(call, "confirmLabel", &args_path, issues);
            check_single_line_argument(call, "cancelLabel", &args_path, issues);
        }
        HostMethod::NotificationShow => {
            check_single_line_argument(call, "title", &args_path, issues);
            if let Some(body) = call.args.get("body").and_then(Value::as_str)
                && has_control(body, true)
            {
                issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.body"),
                    "notification body contains control characters",
                );
            }
        }
        HostMethod::LoggerLog => {
            match call.args.get("level").and_then(Value::as_str) {
                Some("debug" | "info" | "warn" | "error") => {}
                Some(_) => issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.level"),
                    "logger level must be debug, info, warn or error",
                ),
                None => {}
            }
            if let Some(message) = call.args.get("message").and_then(Value::as_str)
                && has_control(message, true)
            {
                issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.message"),
                    "log message contains control characters",
                );
            }
        }
        HostMethod::CommandInvoke => {
            if let Some(target) = call.args.get("pluginId").and_then(Value::as_str)
                && !is_plugin_id(target)
            {
                issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.pluginId"),
                    "command.invoke target must be a plugin id",
                );
            }
            if let Some(command) = call.args.get("commandId").and_then(Value::as_str)
                && !is_command_id(command)
            {
                issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.commandId"),
                    "command.invoke target must be a command id",
                );
            }
        }
        _ => {}
    }
}

/// 校验剪贴板历史的有界 JSON 负载：方法保持扁平参数，内部对象由契约先行
/// 解析，避免把任意坏 JSON 交给服务层或让超长负载进入内存队列。
fn check_clipboard_history_arguments(call: &HostCall, args_path: &str, issues: &mut Issues) {
    const MAX_PAYLOAD_CHARS: usize = 65_536;
    if let Some(op) = call.args.get("op").and_then(Value::as_str)
        && !matches!(
            op,
            "status"
                | "configure"
                | "list"
                | "favorite"
                | "pin"
                | "copy"
                | "paste"
                | "merge"
                | "remove"
                | "clear"
                | "pause"
                | "resume"
        )
    {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.op"),
            "clipboard.history op is not supported",
        );
    }
    if let Some(payload) = call.args.get("payload").and_then(Value::as_str) {
        if char_len(payload) > MAX_PAYLOAD_CHARS {
            issues.push(
                IssueCode::InvalidArgument,
                format!("{args_path}.payload"),
                "payload is longer than 65536 characters",
            );
        } else {
            match serde_json::from_str::<Value>(payload) {
                Ok(Value::Object(_)) => {}
                Ok(_) => issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.payload"),
                    "payload must be a JSON object",
                ),
                Err(_) => issues.push(
                    IssueCode::InvalidArgument,
                    format!("{args_path}.payload"),
                    "payload must be valid JSON",
                ),
            }
        }
    }
}

fn check_key(call: &HostCall, field: &str, args_path: &str, issues: &mut Issues) {
    if let Some(key) = call.args.get(field).and_then(Value::as_str)
        && !is_storage_key(key)
    {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.{field}"),
            "key must match [a-z0-9][a-z0-9._-]{0,63}",
        );
    }
}

/// 校验 `app.openUrl` 的 HTTPS 目标：与打开外部动作共用 URL 规则，拒绝 HTTP、
/// 凭据、显式端口、本地/私有 host；是否实际打开仍必须由宿主显式确认。
fn check_open_url_arguments(call: &HostCall, args_path: &str, issues: &mut Issues) {
    if let Some(url) = call.args.get("url").and_then(Value::as_str)
        && let Err(reason) = check_url(url, UrlUse::Action)
    {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.url"),
            reason,
        );
    }
}

fn check_network_arguments(call: &HostCall, args_path: &str, issues: &mut Issues) {
    if let Some(url) = call.args.get("url").and_then(Value::as_str)
        && let Err(reason) = check_url(url, UrlUse::Action)
    {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.url"),
            reason,
        );
    }
    if let Some(method) = call.args.get("method").and_then(Value::as_str)
        && !matches!(method, "GET" | "HEAD")
    {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.method"),
            "network method must be GET or HEAD",
        );
    }
}

fn check_extensions(call: &HostCall, args_path: &str, issues: &mut Issues) {
    let Some(extensions) = call.args.get("extensions").and_then(Value::as_array) else {
        return;
    };
    if extensions.len() > 16 {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.extensions"),
            "at most 16 extensions are allowed",
        );
    }
    for (index, extension) in extensions.iter().enumerate() {
        let valid = extension.as_str().is_some_and(|value| {
            !value.is_empty()
                && value.len() <= 16
                && value
                    .chars()
                    .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit())
        });
        if !valid {
            issues.push(
                IssueCode::InvalidArgument,
                format!("{args_path}.extensions[{index}]"),
                "extension must be short lowercase ASCII",
            );
        }
    }
}

fn check_save_arguments(call: &HostCall, args_path: &str, issues: &mut Issues) {
    if let Some(name) = call.args.get("suggestedName").and_then(Value::as_str)
        && (name.contains('/') || name.contains('\\') || name.contains(':') || !is_trimmed(name))
    {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.suggestedName"),
            "suggestedName must be a plain, trimmed file name",
        );
    }
    if let Some(mime) = call.args.get("mime").and_then(Value::as_str)
        && !is_mime_type(mime)
    {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.mime"),
            "mime must be a lowercase MIME type",
        );
    }
}

fn check_optional_integer(
    call: &HostCall,
    field: &str,
    min: i64,
    max: i64,
    args_path: &str,
    issues: &mut Issues,
) {
    if let Some(value) = call.args.get(field).and_then(Value::as_i64)
        && !(min..=max).contains(&value)
    {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.{field}"),
            format!("{field} must be in {min}..={max}"),
        );
    }
}

fn check_single_line_argument(call: &HostCall, field: &str, args_path: &str, issues: &mut Issues) {
    if let Some(text) = call.args.get(field).and_then(Value::as_str)
        && (!is_trimmed(text) || has_control(text, false))
    {
        issues.push(
            IssueCode::InvalidArgument,
            format!("{args_path}.{field}"),
            "value must be trimmed single-line text",
        );
    }
}

/// 宿主回执与调用必须关联到同一 call/实例/代次，并按调用方法校验结果字段。
pub fn validate_host_call_result(call: &HostCall, result: &HostCallResult) -> Result<()> {
    let mut issues = Issues::new();
    let Some(policy) = host_method_policy(call.method) else {
        issues.push(
            IssueCode::UnknownMethod,
            "$.method",
            "host method is not present in host-methods.json",
        );
        return finish("HostCallResult", issues);
    };
    if call.call_id != result.call_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            "$.callId",
            "host result callId does not match the call",
        );
    }
    if call.request_id != result.request_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            "$.requestId",
            "host result requestId does not match the call",
        );
    }
    if call.instance_id != result.instance_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            "$.instanceId",
            "host result instanceId does not match the call",
        );
    }
    if call.generation != result.generation {
        issues.push(
            IssueCode::InvalidCorrelation,
            "$.generation",
            "host result generation does not match the call",
        );
    }
    match result.status {
        HostCallResultStatus::Ok => {
            if result.error.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    "$",
                    "ok host result cannot carry error",
                );
            }
            match &result.result {
                Some(map) => {
                    check_field_set(
                        map,
                        policy.result,
                        &[],
                        "$.result",
                        IssueCode::InvalidResult,
                        &mut issues,
                    );
                    check_method_result(call.method, map, &mut issues);
                }
                None => issues.push(
                    IssueCode::InvalidResult,
                    "$",
                    "ok host result is missing result",
                ),
            }
        }
        HostCallResultStatus::Error => {
            if result.result.is_some() {
                issues.push(
                    IssueCode::InvalidCombination,
                    "$",
                    "error host result cannot carry result",
                );
            }
            match &result.error {
                Some(error) => check_error_body(error, "$.error", &mut issues),
                None => issues.push(
                    IssueCode::InvalidResult,
                    "$",
                    "error host result is missing error",
                ),
            }
        }
    }
    finish("HostCallResult", issues)
}

/// 校验 host-call 属于当前请求：requestId、实例和代次都必须一致。
/// 宿主还必须在调用瞬间确认请求仍存活；契约只能冻结字段关系。
pub fn validate_host_call_for_request(
    call: &HostCall,
    request: &Request,
    grants: &[Permission],
) -> Result<()> {
    let mut issues = Issues::new();
    check_call_request_correlation(call, request, "call", &mut issues);
    check_host_call(call, grants, "call", &mut issues);
    finish("HostCall", issues)
}

/// 在请求关联基础上核对 context.current 的返回值必须等于该请求冻结的上下文；
/// 防止插件用常驻实例读取后续全局输入。
pub fn validate_host_call_result_for_request(
    call: &HostCall,
    result: &HostCallResult,
    request: &Request,
) -> Result<()> {
    validate_host_call_result(call, result)?;
    let mut issues = Issues::new();
    check_call_request_correlation(call, request, "call", &mut issues);
    if call.method == HostMethod::ContextCurrent
        && result.status == HostCallResultStatus::Ok
        && let Some(map) = &result.result
        && let Some(value) = map.get("context")
        && let Ok(context) = serde_json::from_value::<Context>(value.clone())
        && context != request.context
    {
        issues.push(
            IssueCode::InvalidCorrelation,
            "$.result.context",
            "context.current must return the request's frozen context",
        );
    }
    finish("HostCallResult", issues)
}

fn check_call_request_correlation(
    call: &HostCall,
    request: &Request,
    path: &str,
    issues: &mut Issues,
) {
    if call.request_id != request.request_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            format!("{path}.requestId"),
            "host call requestId does not match the live request",
        );
    }
    if call.instance_id != request.instance_id {
        issues.push(
            IssueCode::InvalidCorrelation,
            format!("{path}.instanceId"),
            "host call instanceId does not match the live request",
        );
    }
    if call.generation != request.generation {
        issues.push(
            IssueCode::InvalidCorrelation,
            format!("{path}.generation"),
            "host call generation does not match the live request",
        );
    }
}

fn check_method_result(
    method: HostMethod,
    map: &std::collections::BTreeMap<String, Value>,
    issues: &mut Issues,
) {
    match method {
        HostMethod::StorageList => {
            if let Some(keys) = map.get("keys").and_then(Value::as_array) {
                for (index, key) in keys.iter().enumerate() {
                    if !key.as_str().is_some_and(is_storage_key) {
                        issues.push(
                            IssueCode::InvalidResult,
                            format!("$.result.keys[{index}]"),
                            "storage result key is invalid",
                        );
                    }
                }
            }
        }
        HostMethod::FilesPick => {
            if let Some(handles) = map.get("handles").and_then(Value::as_array) {
                for (index, value) in handles.iter().enumerate() {
                    match serde_json::from_value::<ResourceHandle>(value.clone()) {
                        Ok(handle) => check_resource_handle(
                            &handle,
                            &format!("$.result.handles[{index}]"),
                            issues,
                        ),
                        Err(_) => issues.push(
                            IssueCode::InvalidResult,
                            format!("$.result.handles[{index}]"),
                            "expected resource handle",
                        ),
                    }
                }
            }
        }
        HostMethod::FilesSave => {
            if let Some(value) = map.get("handle") {
                match serde_json::from_value::<ResourceHandle>(value.clone()) {
                    Ok(handle) => check_resource_handle(&handle, "$.result.handle", issues),
                    Err(_) => issues.push(
                        IssueCode::InvalidResult,
                        "$.result.handle",
                        "expected resource handle",
                    ),
                }
            }
        }
        HostMethod::FilesReadBytes => {
            if let Some(base64) = map.get("base64").and_then(Value::as_str)
                && !is_base64(base64)
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.base64",
                    "expected standard base64",
                );
            }
        }
        HostMethod::FilesWriteText | HostMethod::FilesWriteBytes => {
            if let Some(written) = map.get("written").and_then(Value::as_i64)
                && written < 0
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.written",
                    "written byte count must be non-negative",
                );
            }
        }
        HostMethod::ClipboardHistory => {
            if let Some(result) = map.get("result").and_then(Value::as_str)
                && !matches!(serde_json::from_str::<Value>(result), Ok(Value::Object(_)))
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.result",
                    "clipboard history result must be a JSON object string",
                );
            }
        }
        HostMethod::RandomBytes => {
            let length = map.get("length").and_then(Value::as_i64);
            if let Some(length) = length
                && !(1..=1024).contains(&length)
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.length",
                    "random length must be 1..=1024 bytes",
                );
            }
            if let (Some(length), Some(base64)) =
                (length, map.get("base64").and_then(Value::as_str))
            {
                match base64_decoded_len(base64) {
                    Some(decoded) if decoded as i64 == length => {}
                    Some(_) => issues.push(
                        IssueCode::InvalidResult,
                        "$.result.base64",
                        "random bytes length does not match the requested length",
                    ),
                    None => {}
                }
            }
        }
        HostMethod::ThemeSubscribe
        | HostMethod::ClipboardSubscribe
        | HostMethod::ThemeUnsubscribe
        | HostMethod::ClipboardUnsubscribe => {
            if let Some(subscription) = map.get("subscriptionId").and_then(Value::as_str)
                && !is_uuid(subscription)
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.subscriptionId",
                    "subscriptionId must be a lowercase UUID",
                );
            }
        }
        HostMethod::AppInfo => {
            if let Some(version) = map.get("version").and_then(Value::as_str)
                && parse_semver(version).is_none()
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.version",
                    "host version must be semantic",
                );
            }
            if let Some(platform) = map.get("platform").and_then(Value::as_str)
                && !Platform::ALL.iter().any(|known| known.as_str() == platform)
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.platform",
                    "unknown host platform",
                );
            }
        }
        HostMethod::PlatformInfo => {
            if let Some(platform) = map.get("platform").and_then(Value::as_str)
                && !Platform::ALL.iter().any(|known| known.as_str() == platform)
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.platform",
                    "unknown host platform",
                );
            }
            if let Some(locales) = map.get("locales").and_then(Value::as_array) {
                for (index, locale) in locales.iter().enumerate() {
                    if !locale.as_str().is_some_and(is_locale) {
                        issues.push(
                            IssueCode::InvalidResult,
                            format!("$.result.locales[{index}]"),
                            "locale is invalid",
                        );
                    }
                }
            }
        }
        HostMethod::ContextCurrent => {
            if let Some(kind) = map.get("kind").and_then(Value::as_str)
                && !ContextKind::ALL.iter().any(|known| known.as_str() == kind)
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.kind",
                    "unknown context kind",
                );
            }
        }
        HostMethod::NetworkFetch => {
            if let Some(status) = map.get("status").and_then(Value::as_i64)
                && !(100..=599).contains(&status)
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.status",
                    "HTTP status is out of range",
                );
            }
            if let Some(mime) = map.get("mime").and_then(Value::as_str)
                && !is_mime_type(mime)
            {
                issues.push(
                    IssueCode::InvalidResult,
                    "$.result.mime",
                    "mime must be a lowercase MIME type",
                );
            }
        }
        _ => {}
    }
}
