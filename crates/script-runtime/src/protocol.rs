// @author kongweiguang

//! 宿主与 `runba-script-worker` 之间的有界结构化 IPC。
//!
//! 只传长度前缀（u32 小端）加 UTF-8 JSON；双方在读长度和分配缓冲区前都检查帧上限，
//! 既不依赖文本行分隔，也不把子进程 stdout 当作日志。这里仅承载内部信封，脚本对外的
//! 请求、响应和宿主调用仍使用 `runba_contracts` 的 v1 类型并由宿主再次校验。

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read, Write};

use runba_contracts::{ErrorBody, ErrorCode, HostCallResult, Request, Uuid};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 协议版本；宿主与工作进程必须一致，避免误连旧二进制后按不同语义解析帧。
pub(crate) const WORKER_PROTOCOL_VERSION: u32 = 1;

/// 工作进程侧允许的最大帧字节数；宿主配置更小上限时由宿主侧先拒绝。
pub(crate) const WORKER_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// 清理错误消息为可写入 v1 ErrorBody 的单行文本：去除控制字符、折叠空白、限制长度。
///
/// 脚本异常、宿主实现错误和校验错误都可能带多行堆栈或不可见字符；统一在这里裁剪，
/// 避免坏消息反过来让响应校验失败，也避免把大段正文带进诊断。
pub(crate) fn sanitize_error_message(message: &str, fallback: &str) -> String {
    let mut normalized = String::new();
    for character in message.chars() {
        if character == '\n' || character == '\t' || character.is_whitespace() {
            normalized.push(' ');
        } else if character.is_control() {
            continue;
        } else {
            normalized.push(character);
        }
    }
    let collapsed = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    let source = if collapsed.is_empty() {
        fallback
    } else {
        collapsed.as_str()
    };
    source.chars().take(512).collect()
}

/// 构造经过清理的 v1 ErrorBody，所有运行时合成错误都走这里保持消息合法。
pub(crate) fn sanitized_error_body(
    code: ErrorCode,
    message: &str,
    retryable: Option<bool>,
) -> ErrorBody {
    ErrorBody {
        code,
        message: sanitize_error_message(message, code.as_str()),
        retryable,
    }
}

/// 外部入口文件只能是文本 JS 源码：拒绝 NUL 与二进制控制内容，避免误把字节码/二进制
/// 送入求值路径。QuickJS 只有源码求值入口，不调用任何字节码加载 API。
pub(crate) fn reject_binary_source(source: &str) -> Result<(), &'static str> {
    if source.is_empty() {
        return Err("脚本入口为空");
    }
    if source.as_bytes().contains(&0) {
        return Err("脚本入口包含 NUL 字节，拒绝二进制或字节码内容");
    }
    if source.starts_with('\u{1c}') {
        return Err("脚本入口看起来是 QuickJS 字节码而非源码");
    }
    Ok(())
}

/// 宿主发往工作进程的控制与执行消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum HostToWorker {
    Load {
        protocol_version: u32,
        source: String,
        filename: String,
        memory_limit_bytes: usize,
        stack_limit_bytes: usize,
        max_host_calls: u32,
    },
    Execute {
        request: Request,
    },
    HostCallResult {
        call_seq: u64,
        result: HostCallResult,
    },
    Shutdown,
}

/// 工作进程发往宿主的启动、宿主调用与执行结果消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum WorkerToHost {
    Loaded,
    LoadError {
        error: ErrorBody,
    },
    HostCall {
        call_seq: u64,
        method: String,
        args: BTreeMap<String, Value>,
    },
    Output {
        request_id: Uuid,
        instance_id: Uuid,
        generation: u64,
        output: Value,
    },
    Error {
        request_id: Uuid,
        instance_id: Uuid,
        generation: u64,
        error: ErrorBody,
    },
}

/// 帧编解码错误；区分 IO 断开、上限超限与非法 JSON，便于宿主决定是否重建进程。
#[derive(Debug)]
pub(crate) enum FrameError {
    Io(io::Error),
    Encode(String),
    Decode(String),
    Limit { size: usize, max: usize },
}

impl fmt::Display for FrameError {
    /// 输出不包含帧正文的单行诊断，避免脚本数据或宿主调用参数进入日志。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "IPC IO 失败：{error}"),
            Self::Encode(reason) => write!(formatter, "IPC 编码失败：{reason}"),
            Self::Decode(reason) => write!(formatter, "IPC 解码失败：{reason}"),
            Self::Limit { size, max } => {
                write!(formatter, "IPC 帧大小 {size} 超过上限 {max}")
            }
        }
    }
}

impl std::error::Error for FrameError {}

impl From<io::Error> for FrameError {
    /// 让读写调用直接使用 `?`，同时在宿主侧统一按 IO 失败映射为进程不可用。
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// 写入一帧长度前缀 JSON；超过上限时在写出任何字节前拒绝，防止半帧污染管道。
pub(crate) fn write_frame<W: Write, T: Serialize>(
    writer: &mut W,
    message: &T,
    max_bytes: usize,
) -> Result<(), FrameError> {
    let bytes =
        serde_json::to_vec(message).map_err(|error| FrameError::Encode(error.to_string()))?;
    if bytes.is_empty() || bytes.len() > max_bytes || bytes.len() > u32::MAX as usize {
        return Err(FrameError::Limit {
            size: bytes.len(),
            max: max_bytes,
        });
    }
    let length = (bytes.len() as u32).to_le_bytes();
    writer.write_all(&length)?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

/// 读取一帧长度前缀 JSON；无任何字节的干净 EOF 返回 `Ok(None)`，其余损坏都显式报错。
///
/// 先完整读到 4 字节头再校验上限，最后才按声明长度分配缓冲区；这样恶意或损坏的
/// 工作进程不能通过自报超大长度让宿主提前分配内存。
pub(crate) fn read_frame<R: Read, T: DeserializeOwned>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<T>, FrameError> {
    let mut header = [0_u8; 4];
    let mut read = 0;
    while read < header.len() {
        match reader.read(&mut header[read..]) {
            Ok(0) if read == 0 => return Ok(None),
            Ok(0) => {
                return Err(FrameError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "IPC 帧头不完整",
                )));
            }
            Ok(count) => read += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(FrameError::Io(error)),
        }
    }
    let length = u32::from_le_bytes(header) as usize;
    if length == 0 || length > max_bytes {
        return Err(FrameError::Limit {
            size: length,
            max: max_bytes,
        });
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload).map_err(FrameError::Io)?;
    let value =
        serde_json::from_slice(&payload).map_err(|error| FrameError::Decode(error.to_string()))?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证帧编解码保持往返一致，且干净 EOF 不会被误判为协议错误。
    #[test]
    fn frame_roundtrip_and_clean_eof() {
        let message = WorkerToHost::Loaded;
        let mut buffer = Vec::new();
        write_frame(&mut buffer, &message, 1024).expect("编码成功");
        let mut cursor = buffer.as_slice();
        let decoded: WorkerToHost = read_frame(&mut cursor, 1024)
            .expect("解码成功")
            .expect("存在一帧");
        assert!(matches!(decoded, WorkerToHost::Loaded));
        assert!(
            read_frame::<_, WorkerToHost>(&mut cursor, 1024)
                .expect("EOF 正常")
                .is_none()
        );
    }

    /// 验证超限长度在读正文和分配内存之前即被拒绝，防止长度炸弹。
    #[test]
    fn frame_rejects_oversized_header_before_allocation() {
        let mut header = (2048_u32).to_le_bytes().to_vec();
        header.extend_from_slice(b"{}");
        let error =
            read_frame::<_, WorkerToHost>(&mut header.as_slice(), 1024).expect_err("超限必须失败");
        assert!(matches!(
            error,
            FrameError::Limit {
                size: 2048,
                max: 1024
            }
        ));
    }

    /// 验证零长度和截断帧头不会被当作合法消息或干净退出。
    #[test]
    fn frame_rejects_zero_length_and_truncated_header() {
        let zero = 0_u32.to_le_bytes();
        assert!(read_frame::<_, WorkerToHost>(&mut zero.as_slice(), 1024).is_err());
        let truncated = [0x10_u8, 0x00];
        assert!(read_frame::<_, WorkerToHost>(&mut truncated.as_slice(), 1024).is_err());
    }
}
