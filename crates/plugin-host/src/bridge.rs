// @author kongweiguang

//! `plugin-bridge --isolated-root <root>` 的 NDJSON 协议实现。
//!
//! stdout 只输出与请求 `id` 关联的一行 JSON 响应；stderr 留给启动/清理诊断。
//! 请求按 stdin 顺序串行处理，因此预检令牌与确认发生在同一引擎/管理器实例内；
//! `shutdown` 与 stdin EOF 都会触发引擎退出清理后正常结束进程。

use std::ffi::{OsStr, OsString};
use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::{HostCleanupReport, PluginHostEngine};
use crate::error::{PluginHostError, sanitize_message};

/// 宿主桥子命令名；`runba install --host-bridge` 以 `<bin> plugin-bridge ...` 启动。
pub const BRIDGE_SUBCOMMAND: &str = "plugin-bridge";

/// NDJSON 请求模型（camelCase 字段与 CLI 契约一致）；解析时仍优先手工校验类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeRequest {
    pub id: String,
    pub action: String,
    #[serde(
        rename = "packagePath",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub package_path: Option<String>,
    #[serde(
        rename = "preflightId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub preflight_id: Option<String>,
    #[serde(
        rename = "approvedPermissions",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub approved_permissions: Option<Vec<String>>,
}

/// 宿主桥错误体；字段与 CLI `HostBridgeErrorBody` 对齐。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeErrorBody {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_version: Option<String>,
}

/// 宿主桥响应；成功与失败都复用同一外层结构，按 `ok` 区分并省略空字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeResponse {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<BridgeErrorBody>,
}

/// `shutdown` 动作的成功结果；与参考桥保持 `{stopped:true}` 兼容。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeShutdownResult {
    pub stopped: bool,
}

/// 解析宿主桥命令行参数，返回待校验的隔离根路径。
///
/// 支持 `<bin> plugin-bridge --isolated-root <root>`、`--isolated-root=<root>` 以及
/// 环境变量 `RUNBA_ISOLATED_ROOT` 回退（CLI 会同时传入参数与环境变量）。这里只
/// 解析语法，不创建目录或打开存储；路径合法性由 [`PluginHostEngine`] 的隔离根
/// 校验与排他锁统一负责。
pub fn parse_bridge_args<I, S>(args: I) -> Result<PathBuf, PluginHostError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut values: Vec<OsString> = args
        .into_iter()
        .map(|value| value.as_ref().to_os_string())
        .collect();
    if values
        .first()
        .is_some_and(|first| first == BRIDGE_SUBCOMMAND)
    {
        values.remove(0);
    }
    let mut root: Option<OsString> = None;
    let mut index = 0;
    while index < values.len() {
        let arg = &values[index];
        let text = arg.to_string_lossy();
        if text == "--isolated-root" {
            let Some(next) = values.get(index + 1) else {
                return Err(PluginHostError::protocol(
                    "invalid-isolated-root",
                    "--isolated-root 缺少绝对路径",
                ));
            };
            if next.to_string_lossy().starts_with("--") {
                return Err(PluginHostError::protocol(
                    "invalid-isolated-root",
                    "--isolated-root 缺少绝对路径",
                ));
            }
            if root.is_some() {
                return Err(PluginHostError::protocol(
                    "invalid-argument",
                    "--isolated-root 不能重复指定",
                ));
            }
            root = Some(next.clone());
            index += 2;
            continue;
        }
        if let Some(value) = text.strip_prefix("--isolated-root=") {
            if value.is_empty() {
                return Err(PluginHostError::protocol(
                    "invalid-isolated-root",
                    "--isolated-root 缺少绝对路径",
                ));
            }
            if root.is_some() {
                return Err(PluginHostError::protocol(
                    "invalid-argument",
                    "--isolated-root 不能重复指定",
                ));
            }
            root = Some(OsString::from(value));
            index += 1;
            continue;
        }
        return Err(PluginHostError::protocol(
            "invalid-argument",
            format!("未知参数：{}", text),
        ));
    }
    let raw = root
        .or_else(|| std::env::var_os("RUNBA_ISOLATED_ROOT").filter(|value| !value.is_empty()))
        .ok_or_else(|| {
            PluginHostError::protocol(
                "invalid-isolated-root",
                "必须提供 --isolated-root <系统临时目录内的绝对路径>",
            )
        })?;
    if raw.to_string_lossy().trim().is_empty() {
        return Err(PluginHostError::protocol(
            "invalid-isolated-root",
            "必须提供 --isolated-root <系统临时目录内的绝对路径>",
        ));
    }
    Ok(PathBuf::from(raw))
}

/// 在给定读写流上运行 NDJSON 协议循环，返回退出清理报告。
///
/// 每行请求独立处理并立即 flush 响应；`shutdown` 或 EOF 跳出循环后一定调用
/// `engine.shutdown()`，即使中途写入错误也会在返回前停止运行时子进程。stdout
/// 只写协议响应行，调用方（二进制入口）负责把启动与清理诊断写 stderr。
pub fn serve_bridge<R, W>(
    engine: &PluginHostEngine,
    mut reader: R,
    mut writer: W,
) -> Result<HostCleanupReport, PluginHostError>
where
    R: BufRead,
    W: Write,
{
    let loop_result = (|| -> Result<(), PluginHostError> {
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line).map_err(|error| {
                PluginHostError::new(
                    "io",
                    format!(
                        "读取宿主桥 stdin 失败：{}",
                        sanitize_message(&error.to_string())
                    ),
                )
            })?;
            if read == 0 {
                break;
            }
            let (response, should_exit) = match std::str::from_utf8(&line) {
                Ok(text) => {
                    if text.trim().is_empty() {
                        continue;
                    }
                    handle_line(engine, text)
                }
                Err(_) => (
                    error_response(
                        "0",
                        PluginHostError::protocol("invalid-json", "请求不是合法 UTF-8 JSON"),
                    ),
                    false,
                ),
            };
            let encoded = serde_json::to_string(&response).map_err(|error| {
                PluginHostError::new(
                    "internal",
                    format!(
                        "无法编码宿主桥响应：{}",
                        sanitize_message(&error.to_string())
                    ),
                )
            })?;
            writer
                .write_all(encoded.as_bytes())
                .and_then(|()| writer.write_all(b"\n"))
                .and_then(|()| writer.flush())
                .map_err(|error| {
                    PluginHostError::new(
                        "io",
                        format!(
                            "写入宿主桥 stdout 失败：{}",
                            sanitize_message(&error.to_string())
                        ),
                    )
                })?;
            if should_exit {
                break;
            }
        }
        Ok(())
    })();
    let cleanup = engine.shutdown();
    match loop_result {
        Ok(()) => Ok(cleanup),
        Err(error) => Err(error),
    }
}

/// 处理单行 JSON 请求，返回响应与是否结束循环。
///
/// 手工检查 `id`/`action`/字段类型是为了在 JSON 合法但结构错误时仍返回带 `id`
/// 的稳定 `invalid-request`/`invalid-argument`，而不是依赖 serde 的整行报错。
fn handle_line(engine: &PluginHostEngine, line: &str) -> (BridgeResponse, bool) {
    let value: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(error) => {
            return (
                error_response(
                    "0",
                    PluginHostError::protocol(
                        "invalid-json",
                        format!("请求不是合法 JSON：{}", error),
                    ),
                ),
                false,
            );
        }
    };
    let Some(object) = value.as_object() else {
        return (
            error_response(
                "0",
                PluginHostError::protocol("invalid-request", "请求必须是 JSON 对象"),
            ),
            false,
        );
    };
    let Some(id) = object.get("id").and_then(Value::as_str) else {
        return (
            error_response(
                "0",
                PluginHostError::protocol("invalid-request", "请求缺少字符串 id"),
            ),
            false,
        );
    };
    let id = id.to_owned();
    let Some(action) = object.get("action").and_then(Value::as_str) else {
        return (
            error_response(
                &id,
                PluginHostError::protocol("invalid-request", "请求缺少字符串 action"),
            ),
            false,
        );
    };
    match action {
        "preflight" => {
            let Some(package_path) = object.get("packagePath").and_then(Value::as_str) else {
                return (
                    error_response(
                        &id,
                        PluginHostError::protocol("invalid-argument", "preflight 需要 packagePath"),
                    ),
                    false,
                );
            };
            if package_path.trim().is_empty() {
                return (
                    error_response(
                        &id,
                        PluginHostError::protocol(
                            "invalid-argument",
                            "preflight 需要非空 packagePath",
                        ),
                    ),
                    false,
                );
            }
            let response = match engine.preflight(package_path) {
                Ok(report) => success_result(&id, &report),
                Err(error) => error_response(&id, error),
            };
            (response, false)
        }
        "confirm" => {
            let Some(preflight_id) = object.get("preflightId").and_then(Value::as_str) else {
                return (
                    error_response(
                        &id,
                        PluginHostError::protocol("invalid-argument", "confirm 需要 preflightId"),
                    ),
                    false,
                );
            };
            let Some(permissions_value) = object.get("approvedPermissions") else {
                return (
                    error_response(
                        &id,
                        PluginHostError::protocol(
                            "invalid-argument",
                            "confirm 需要 approvedPermissions 完整数组",
                        ),
                    ),
                    false,
                );
            };
            let Some(array) = permissions_value.as_array() else {
                return (
                    error_response(
                        &id,
                        PluginHostError::protocol(
                            "invalid-argument",
                            "confirm 需要 approvedPermissions 完整数组",
                        ),
                    ),
                    false,
                );
            };
            let mut approved_permissions = Vec::with_capacity(array.len());
            for item in array {
                let Some(permission) = item.as_str() else {
                    return (
                        error_response(
                            &id,
                            PluginHostError::protocol(
                                "invalid-argument",
                                "approvedPermissions 只能包含字符串权限",
                            ),
                        ),
                        false,
                    );
                };
                approved_permissions.push(permission.to_owned());
            }
            let response = match engine.confirm(preflight_id, approved_permissions) {
                Ok(receipt) => success_result(&id, &receipt),
                Err(error) => error_response(&id, error),
            };
            (response, false)
        }
        "shutdown" => {
            let result = serde_json::to_value(BridgeShutdownResult { stopped: true })
                .unwrap_or_else(|_| serde_json::json!({ "stopped": true }));
            (
                BridgeResponse {
                    id: id.clone(),
                    ok: true,
                    result: Some(result),
                    error: None,
                },
                true,
            )
        }
        other => (
            error_response(
                &id,
                PluginHostError::protocol(
                    "invalid-action",
                    format!("未知桥动作：{}", sanitize_message(other)),
                ),
            ),
            false,
        ),
    }
}

/// 把可序列化结果包装为成功响应；序列化失败按内部错误返回而非输出半行 JSON。
fn success_result<T: Serialize>(id: &str, result: &T) -> BridgeResponse {
    match serde_json::to_value(result) {
        Ok(value) => BridgeResponse {
            id: id.to_owned(),
            ok: true,
            result: Some(value),
            error: None,
        },
        Err(error) => error_response(
            id,
            PluginHostError::new(
                "internal",
                format!("无法编码响应结果：{}", sanitize_message(&error.to_string())),
            ),
        ),
    }
}

/// 把引擎错误转换为协议错误体，保留稳定码与可选上下文。
fn error_response(id: &str, error: PluginHostError) -> BridgeResponse {
    BridgeResponse {
        id: id.to_owned(),
        ok: false,
        result: None,
        error: Some(BridgeErrorBody {
            code: error.code().to_owned(),
            message: error.message().to_owned(),
            retryable: error.retryable(),
            plugin_id: error.plugin_id().map(str::to_owned),
            restored_version: error.restored_version().map(str::to_owned),
        }),
    }
}
