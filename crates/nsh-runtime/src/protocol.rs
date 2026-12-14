// @author kongweiguang

//! P14 所需的受控 `host.call` 线协议辅助。
//!
//! 插件只调用 NSH `host.call("runba.host", envelope)`，envelope 必须严格等于 v1
//! `HostCall` JSON（schemaVersion/type/callId/requestId/instanceId/generation/
//! method/args）。宿主始终返回同关联字段的 v1 `HostCallResult` 对象，即使参数
//! 失败或权限拒绝也使用 `status: "error"` 的标准错误体，避免 P14 另造错误格式。
//! 宿主事件使用 NSH `host.on("runba.event", listener)`，载荷是 v1 `Event`。

use std::collections::BTreeMap;

use runba_contracts::{
    ErrorBody, ErrorCode, HostCall, HostCallResult, HostCallResultStatus, HostCallResultType,
    Request, Uuid, ValidationError, decode_host_call, validate_host_call_result_for_request,
};
use serde_json::Value;

/// v1 合同允许的最大安全整数（2^53-1），与请求/回执 generation 上限一致。
const MAX_SAFE_GENERATION: u64 = 9_007_199_254_740_991;
/// 无法解析原始 callId 时使用的合法占位 UUID；只用于构造标准错误回执。
const PLACEHOLDER_CALL_ID: &str = "00000000-0000-4000-8000-000000000000";
/// 无实例上下文的请求占位 UUID；同样必须满足 v1 小写版本/变体约束。
const PLACEHOLDER_REQUEST_ID: &str = "00000000-0000-4000-8000-000000000001";
/// 无实例上下文的实例占位 UUID。
const PLACEHOLDER_INSTANCE_ID: &str = "00000000-0000-4000-8000-000000000002";

/// 判断字符串是否满足 v1 UUID 约束：小写十六进制、版本 1–8、变体 8–b。
fn is_contract_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        match index {
            8 | 13 | 18 | 23 => {
                if *byte != b'-' {
                    return false;
                }
            }
            14 => {
                if !(b'1'..=b'8').contains(byte) {
                    return false;
                }
            }
            19 => {
                if !matches!(*byte, b'8' | b'9' | b'a' | b'b') {
                    return false;
                }
            }
            _ => {
                if !byte.is_ascii_digit() && !(b'a'..=b'f').contains(byte) {
                    return false;
                }
            }
        }
    }
    true
}

/// 判断 generation 是否在 v1 合法范围（正整数且不超过安全整数上限）。
fn is_contract_generation(value: u64) -> bool {
    (1..=MAX_SAFE_GENERATION).contains(&value)
}

/// 从原始载荷提取合法 UUID；非法值返回 None 由调用方回退，避免回显坏关联。
fn raw_uuid<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| is_contract_uuid(value))
}

/// 从原始载荷提取合法 generation；0、负数、小数与超安全整数都视为无效。
fn raw_generation(payload: &Value) -> Option<u64> {
    payload
        .get("generation")
        .and_then(Value::as_u64)
        .filter(|value| is_contract_generation(*value))
}

/// 传输层关联标识；用于在完整 HostCall 解码前也能构造符合 v1 的错误回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallIdentity {
    pub call_id: Uuid,
    pub request_id: Uuid,
    pub instance_id: Uuid,
    pub generation: u64,
}

impl CallIdentity {
    /// 从已通过 v1 校验的 HostCall 提取关联字段；此时字段已完成严格检查。
    pub(crate) fn from_call(call: &HostCall) -> Self {
        Self {
            call_id: call.call_id.clone(),
            request_id: call.request_id.clone(),
            instance_id: call.instance_id.clone(),
            generation: call.generation,
        }
    }

    /// 从原始载荷尽力提取合法关联；非法字段回退到冻结请求或占位值，保证错误回执仍符合 v1。
    pub(crate) fn from_raw(payload: &Value, fallback: &Request) -> Self {
        let fallback_request_id = if is_contract_uuid(fallback.request_id.as_str()) {
            fallback.request_id.as_str().to_owned()
        } else {
            PLACEHOLDER_REQUEST_ID.to_owned()
        };
        let fallback_instance_id = if is_contract_uuid(fallback.instance_id.as_str()) {
            fallback.instance_id.as_str().to_owned()
        } else {
            PLACEHOLDER_INSTANCE_ID.to_owned()
        };
        let generation = if is_contract_generation(fallback.generation) {
            fallback.generation
        } else {
            1
        };
        Self {
            call_id: Uuid(
                raw_uuid(payload, "callId")
                    .map(str::to_owned)
                    .unwrap_or_else(|| PLACEHOLDER_CALL_ID.to_owned()),
            ),
            request_id: Uuid(
                raw_uuid(payload, "requestId")
                    .map(str::to_owned)
                    .unwrap_or(fallback_request_id),
            ),
            instance_id: Uuid(
                raw_uuid(payload, "instanceId")
                    .map(str::to_owned)
                    .unwrap_or(fallback_instance_id),
            ),
            generation: raw_generation(payload).unwrap_or(generation),
        }
    }

    /// 无实例上下文的早期拒绝回执关联；只保留原始载荷中的合法字段，其余用合法占位值。
    pub(crate) fn without_request(payload: &Value) -> Self {
        Self {
            call_id: Uuid(
                raw_uuid(payload, "callId")
                    .map(str::to_owned)
                    .unwrap_or_else(|| PLACEHOLDER_CALL_ID.to_owned()),
            ),
            request_id: Uuid(
                raw_uuid(payload, "requestId")
                    .map(str::to_owned)
                    .unwrap_or_else(|| PLACEHOLDER_REQUEST_ID.to_owned()),
            ),
            instance_id: Uuid(
                raw_uuid(payload, "instanceId")
                    .map(str::to_owned)
                    .unwrap_or_else(|| PLACEHOLDER_INSTANCE_ID.to_owned()),
            ),
            generation: raw_generation(payload).unwrap_or(1),
        }
    }
}

/// 解析并做 v1 结构/未知方法校验；不检查权限或请求关联，调用方随后执行逐次核验。
pub(crate) fn decode_host_call_value(payload: &Value) -> Result<HostCall, ValidationError> {
    let bytes = serde_json::to_vec(payload).map_err(|error| {
        ValidationError::single(
            "HostCall",
            runba_contracts::IssueCode::InvalidJson,
            "$",
            format!("HostCall 无法序列化：{error}"),
        )
    })?;
    decode_host_call(&bytes)
}

/// 把 v1 校验错误映射到 HostCallResult 封闭错误码；权限错与未知方法保持可区分。
pub(crate) fn map_validation_error(error: &ValidationError) -> ErrorCode {
    let codes = error.codes();
    if codes.contains(&runba_contracts::IssueCode::PermissionDenied) {
        ErrorCode::PermissionDenied
    } else if codes.contains(&runba_contracts::IssueCode::UnknownMethod) {
        ErrorCode::Unsupported
    } else {
        ErrorCode::InvalidRequest
    }
}

/// 构造成功回执，字段顺序与 v1 HostCallResult 一致。
pub(crate) fn ok_result(
    identity: &CallIdentity,
    result: BTreeMap<String, Value>,
) -> HostCallResult {
    HostCallResult {
        status: HostCallResultStatus::Ok,
        call_id: identity.call_id.clone(),
        error: None,
        generation: identity.generation,
        instance_id: identity.instance_id.clone(),
        request_id: identity.request_id.clone(),
        result: Some(result),
        schema_version: 1,
        r#type: HostCallResultType::HostCallResult,
    }
}

/// 构造标准错误回执；说明先清洗，保证错误体符合 v1 文本约束。
pub(crate) fn error_result(
    identity: &CallIdentity,
    code: ErrorCode,
    message: impl Into<String>,
    retryable: bool,
) -> HostCallResult {
    HostCallResult {
        status: HostCallResultStatus::Error,
        call_id: identity.call_id.clone(),
        error: Some(ErrorBody {
            code,
            message: crate::error::sanitize_message(&message.into()),
            retryable: retryable.then_some(true),
        }),
        generation: identity.generation,
        instance_id: identity.instance_id.clone(),
        request_id: identity.request_id.clone(),
        result: None,
        schema_version: 1,
        r#type: HostCallResultType::HostCallResult,
    }
}

/// 在返回给 JS 之前复核回执与冻结请求/调用完全关联；失败则改为内部错误回执。
///
/// 这一步同时验证 `context.current` 必须原样返回冻结上下文，防止后端或未来改动
/// 偷偷读取更新后的全局输入。
pub(crate) fn validate_result_before_reply(
    call: &HostCall,
    result: HostCallResult,
    frozen_request: &Request,
) -> HostCallResult {
    if validate_host_call_result_for_request(call, &result, frozen_request).is_ok() {
        result
    } else {
        error_result(
            &CallIdentity::from_call(call),
            ErrorCode::Internal,
            "宿主回执未通过 v1 关联或字段校验",
            false,
        )
    }
}
