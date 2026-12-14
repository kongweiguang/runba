// @author kongweiguang

//! Runba 插件协议 v1 的 Rust 契约。
//!
//! JSON Schema 是唯一来源：`sdk/scripts/generate.mjs` 生成 `generated/types.rs`，
//! 运行时校验器直接解释嵌入的 schema。手写部分只补充 schema 无法表达的跨字段、
//! 权限、排序和请求关联规则。
//!
//! 使用方式：
//! - 宿主/市场/CLI 一律通过 `decode_*` 读取不可信 JSON，不要先 serde 再跳过校验；
//! - 已持有生成类型时，调用对应的 `validate_*`；
//! - 请求与回执成对出现时，使用 `validate_exchange` / `validate_host_call_result`。

#![forbid(unsafe_code)]

pub mod generated;
mod issue;
mod rules;
mod schema_validate;
pub mod validate;

pub use generated::catalogs::{
    DATA_DIGEST, HOST_METHOD_POLICIES, HostField, HostMethodPolicy, HostValueType,
    PERMISSION_POLICIES, PermissionPolicy, host_method_policy, permission_policy,
};
pub use generated::schema::{SCHEMA_DIGEST, SCHEMA_JSON, SCHEMA_VERSION};
pub use generated::types::*;
pub use issue::{Issue, IssueCode, ValidationError};
pub use rules::{
    Version, compare_semver, domain_matches, format_stable_key, is_command_id, is_host_compatible,
    is_plugin_id, parse_semver, parse_stable_key,
};
pub use validate::{
    validate_action, validate_cancel, validate_cancel_exchange, validate_catalog,
    validate_catalog_version_manifest, validate_context, validate_event,
    validate_event_for_instance, validate_exchange, validate_host_call,
    validate_host_call_for_request, validate_host_call_result,
    validate_host_call_result_for_request, validate_manifest, validate_output, validate_request,
    validate_resource_handle, validate_response, validate_result_item, validate_result_set,
};

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::issue::Result;
use crate::schema_validate::{decode_as, parse_json, validate_shape};

/// 一个可独立校验的协议文档。`SCHEMA` 是 schema `$defs` 中的名字。
pub trait Document: DeserializeOwned {
    const SCHEMA: &'static str;

    /// 结构通过后的语义校验；实现只做跨字段规则，不重复 schema 已保证的约束。
    fn validate_semantic(&self) -> Result<()>;
}

impl Document for Manifest {
    const SCHEMA: &'static str = "Manifest";

    fn validate_semantic(&self) -> Result<()> {
        validate_manifest(self)
    }
}

impl Document for Catalog {
    const SCHEMA: &'static str = "Catalog";

    fn validate_semantic(&self) -> Result<()> {
        validate_catalog(self)
    }
}

impl Document for Context {
    const SCHEMA: &'static str = "Context";

    fn validate_semantic(&self) -> Result<()> {
        validate_context(self)
    }
}

impl Document for Request {
    const SCHEMA: &'static str = "Request";

    fn validate_semantic(&self) -> Result<()> {
        validate_request(self)
    }
}

impl Document for Response {
    const SCHEMA: &'static str = "Response";

    fn validate_semantic(&self) -> Result<()> {
        validate_response(self)
    }
}

impl Document for Cancel {
    const SCHEMA: &'static str = "Cancel";

    fn validate_semantic(&self) -> Result<()> {
        validate_cancel(self)
    }
}

impl Document for Event {
    const SCHEMA: &'static str = "Event";

    fn validate_semantic(&self) -> Result<()> {
        validate_event(self)
    }
}

impl Document for ResultSet {
    const SCHEMA: &'static str = "ResultSet";

    fn validate_semantic(&self) -> Result<()> {
        validate_result_set(self)
    }
}

impl Document for Output {
    const SCHEMA: &'static str = "Output";

    fn validate_semantic(&self) -> Result<()> {
        validate_output(self)
    }
}

impl Document for ResourceHandle {
    const SCHEMA: &'static str = "ResourceHandle";

    fn validate_semantic(&self) -> Result<()> {
        validate_resource_handle(self)
    }
}

impl Document for Action {
    const SCHEMA: &'static str = "Action";

    fn validate_semantic(&self) -> Result<()> {
        validate_action(self)
    }
}

/// 解析、结构校验、解码并执行语义校验。调用方只需处理一个错误类型。
pub fn decode_document<T: Document>(input: &[u8]) -> Result<T> {
    let value = parse_json(input, T::SCHEMA)?;
    validate_shape(T::SCHEMA, &value)?;
    let decoded: T = decode_as(T::SCHEMA, &value)?;
    decoded.validate_semantic()?;
    Ok(decoded)
}

pub fn decode_manifest(input: &[u8]) -> Result<Manifest> {
    decode_document(input)
}

pub fn decode_catalog(input: &[u8]) -> Result<Catalog> {
    decode_document(input)
}

pub fn decode_context(input: &[u8]) -> Result<Context> {
    decode_document(input)
}

pub fn decode_request(input: &[u8]) -> Result<Request> {
    decode_document(input)
}

pub fn decode_response(input: &[u8]) -> Result<Response> {
    decode_document(input)
}

pub fn decode_cancel(input: &[u8]) -> Result<Cancel> {
    decode_document(input)
}

pub fn decode_event(input: &[u8]) -> Result<Event> {
    decode_document(input)
}

pub fn decode_result_set(input: &[u8]) -> Result<ResultSet> {
    decode_document(input)
}

pub fn decode_output(input: &[u8]) -> Result<Output> {
    decode_document(input)
}

pub fn decode_resource_handle(input: &[u8]) -> Result<ResourceHandle> {
    decode_document(input)
}

pub fn decode_action(input: &[u8]) -> Result<Action> {
    decode_document(input)
}

/// host-call 的方法未知时优先返回 `unknown-method`，而不是泛化的枚举错误，
/// 这样宿主日志能直接区分“协议版本不匹配”和“参数写错”。
pub fn decode_host_call(input: &[u8]) -> Result<HostCall> {
    let value = parse_json(input, "HostCall")?;
    if let Some(method) = value.get("method").and_then(Value::as_str)
        && !HostMethod::ALL.iter().any(|known| known.as_str() == method)
    {
        return Err(ValidationError::single(
            "HostCall",
            IssueCode::UnknownMethod,
            "$.method",
            format!("unknown host method {method}"),
        ));
    }
    validate_shape("HostCall", &value)?;
    decode_as("HostCall", &value)
}

pub fn decode_host_call_result(input: &[u8]) -> Result<HostCallResult> {
    let value = parse_json(input, "HostCallResult")?;
    validate_shape("HostCallResult", &value)?;
    decode_as("HostCallResult", &value)
}
