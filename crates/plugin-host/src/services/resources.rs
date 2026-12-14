// @author kongweiguang

//! 受控资源句柄与有界文件读写。
//!
//! 插件永远看不到真实路径：宿主只在内存句柄表中保存 `路径 -> {插件, 代次, 方向}`。
//! 选择/保存位置必须由注入的 `ResourceBackend` 提供并经绝对路径、普通文件、大小
//! 与扩展名复核；读取按 v1 上限截断，写入返回实际字节数与 SHA-256。句柄、插件、
//! 代次或方向不匹配一律拒绝，停止/卸载/撤权时由服务层清理句柄表。

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use runba_contracts::{
    ErrorCode, ResourceHandle, ResourceKind, ResourceOrigin, Uuid, validate_resource_handle,
};
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use sha2::{Digest, Sha256};

/// v1 资源句柄展示大小上限（256 MiB）。
pub(super) const MAX_RESOURCE_BYTES: u64 = 268_435_456;
/// `files.readText` 默认与最大读取字节数。
pub(super) const MAX_READ_TEXT_BYTES: usize = 1_048_576;
/// `files.readBytes` 默认与最大读取字节数。
pub(super) const MAX_READ_BYTES: usize = 4_194_304;
/// 写入剪贴板的图片最大字节数。
pub(super) const MAX_CLIPBOARD_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// 句柄允许的访问方向；选择句柄只读，保存句柄只写。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HandleDirection {
    Read,
    Write,
}

/// 签发句柄的请求参数；收拢长参数表避免调用处字段顺序歧义。
pub(super) struct IssueRequest<'a> {
    pub owner_plugin: &'a str,
    pub generation: u64,
    pub path: PathBuf,
    pub direction: HandleDirection,
    pub origin: ResourceOrigin,
    pub name: Option<String>,
    pub mime: Option<String>,
    pub kind: Option<ResourceKind>,
    pub extension_filter: Option<&'a [String]>,
}

/// 内存中的句柄记录；真实路径只在此内部保存。
#[derive(Debug, Clone)]
pub(super) struct ResourceRecord {
    pub owner_plugin: String,
    pub generation: u64,
    pub path: PathBuf,
    pub direction: HandleDirection,
    pub handle: ResourceHandle,
}

/// 进程内资源句柄表；只保存当前引擎生命周期内的句柄，不持久化路径。
#[derive(Default)]
pub(super) struct ResourceStore {
    handles: Mutex<HashMap<String, ResourceRecord>>,
}

impl ResourceStore {
    /// 创建空句柄表；新引擎不继承任何旧进程的句柄。
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// 签发一个句柄并登记归属、代次与方向；先完整校验再写入句柄表。
    pub(super) fn issue(&self, request: IssueRequest<'_>) -> HostServiceResult<ResourceHandle> {
        let record = prepare_record(request)?;
        let id = record.handle.id.as_str().to_owned();
        let handle = record.handle.clone();
        let mut handles = self
            .handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if handles.contains_key(&id) {
            return Err(HostServiceError::new(
                ErrorCode::Internal,
                "资源句柄 ID 冲突",
            ));
        }
        handles.insert(id, record);
        Ok(handle)
    }

    /// 事务化批量签发：先校验全部项目并生成记录，全部成功后在单次锁内一次性写入。
    ///
    /// 任一项校验/生成失败时直接返回错误，不留下任何部分登记句柄，避免插件收不到
    /// 随机句柄 ID 却让路径驻留内存直到插件停止。
    pub(super) fn issue_batch<'a>(
        &self,
        requests: Vec<IssueRequest<'a>>,
    ) -> HostServiceResult<Vec<ResourceHandle>> {
        let mut records = Vec::with_capacity(requests.len());
        for request in requests {
            records.push(prepare_record(request)?);
        }
        let mut handles = self
            .handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut batch_ids = BTreeSet::new();
        for record in &records {
            let id = record.handle.id.as_str();
            if !batch_ids.insert(id.to_owned()) || handles.contains_key(id) {
                return Err(HostServiceError::new(
                    ErrorCode::Internal,
                    "资源句柄 ID 冲突",
                ));
            }
        }
        let mut output = Vec::with_capacity(records.len());
        for record in records {
            let handle = record.handle.clone();
            let id = handle.id.as_str().to_owned();
            handles.insert(id, record);
            output.push(handle);
        }
        Ok(output)
    }

    /// 按插件、代次与方向取回句柄记录；不匹配时返回稳定错误且不泄漏其他插件句柄。
    pub(super) fn lookup(
        &self,
        plugin_id: &str,
        generation: u64,
        handle_id: &str,
        direction: HandleDirection,
    ) -> HostServiceResult<ResourceRecord> {
        let handles = self
            .handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(record) = handles.get(handle_id) else {
            return Err(HostServiceError::new(
                ErrorCode::NotFound,
                "资源句柄不存在或已失效",
            ));
        };
        if record.owner_plugin != plugin_id || record.generation != generation {
            return Err(HostServiceError::new(
                ErrorCode::PermissionDenied,
                "资源句柄不属于当前插件或授权代次",
            ));
        }
        if record.direction != direction {
            return Err(HostServiceError::new(
                ErrorCode::PermissionDenied,
                "资源句柄不允许该读写方向",
            ));
        }
        Ok(record.clone())
    }

    /// 清理指定插件的全部句柄；停止、禁用、撤权、更新与卸载都会触发。
    pub(super) fn revoke_plugin(&self, plugin_id: &str) {
        self.handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|_, record| record.owner_plugin != plugin_id);
    }

    /// 清理全部句柄；宿主退出或关闭引擎时使用。
    pub(super) fn revoke_all(&self) {
        self.handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// 返回当前句柄总数，供测试确认清理和隔离状态。
    pub(super) fn count(&self) -> usize {
        self.handles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

/// 校验一个选择/保存目标并生成待插入句柄记录；失败时不接触句柄表，供单发与
/// 批量签发共用，保证所有验证在登记前完成。
fn prepare_record(request: IssueRequest<'_>) -> HostServiceResult<ResourceRecord> {
    let IssueRequest {
        owner_plugin,
        generation,
        path,
        direction,
        origin,
        name,
        mime,
        kind,
        extension_filter,
    } = request;
    validate_source_path(&path, direction)?;
    if direction == HandleDirection::Read
        && let Some(filter) = extension_filter
        && !filter.is_empty()
    {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !filter
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&extension))
        {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "所选文件不符合扩展名筛选",
            ));
        }
    }
    let metadata = if path.exists() {
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| HostServiceError::new(ErrorCode::Internal, "无法读取所选文件元数据"))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "所选路径必须是普通文件",
            ));
        }
        Some(metadata)
    } else {
        None
    };
    let size = metadata
        .as_ref()
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if size > MAX_RESOURCE_BYTES {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            format!("资源大小超过 {} MiB 上限", MAX_RESOURCE_BYTES / 1024 / 1024),
        ));
    }
    let resolved_mime = resolve_mime(mime, &path);
    let resolved_kind = kind.unwrap_or_else(|| {
        if resolved_mime.starts_with("image/") {
            ResourceKind::Image
        } else {
            ResourceKind::File
        }
    });
    let resolved_name = resolve_name(name, &path)?;
    let id = super::secure_uuid()?;
    let handle = ResourceHandle {
        id: Uuid(id),
        kind: resolved_kind,
        name: resolved_name,
        mime: runba_contracts::MimeType(resolved_mime),
        size: u32::try_from(size).map_err(|_| {
            HostServiceError::new(ErrorCode::ResourceLimit, "资源大小超过协议字段上限")
        })?,
        sha256: None,
        origin,
    };
    validate_resource_handle(&handle).map_err(|_| {
        HostServiceError::new(ErrorCode::InvalidRequest, "资源元数据不符合 v1 契约")
    })?;
    Ok(ResourceRecord {
        owner_plugin: owner_plugin.to_owned(),
        generation,
        path,
        direction,
        handle,
    })
}

/// 复核后端返回的路径：必须绝对、普通文件（读）或普通目标（写），拒绝符号链接。
fn validate_source_path(path: &Path, direction: HandleDirection) -> HostServiceResult<()> {
    if !path.is_absolute() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "资源路径必须是绝对路径",
        ));
    }
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || metadata.is_dir() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "资源路径不能是符号链接或目录",
            ));
        }
        if !metadata.is_file() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "资源路径必须是普通文件",
            ));
        }
    } else if direction == HandleDirection::Read {
        return Err(HostServiceError::new(
            ErrorCode::NotFound,
            "待读取文件不存在",
        ));
    } else {
        let parent = path.parent().ok_or_else(|| {
            HostServiceError::new(ErrorCode::InvalidRequest, "保存路径缺少父目录")
        })?;
        let metadata = fs::symlink_metadata(parent).map_err(|_| {
            HostServiceError::new(ErrorCode::InvalidRequest, "保存路径的父目录不存在")
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(HostServiceError::new(
                ErrorCode::InvalidRequest,
                "保存路径的父目录必须是普通目录",
            ));
        }
    }
    Ok(())
}

/// 从扩展名推导稳定小写 MIME；未知类型使用 application/octet-stream。
fn infer_mime(path: &Path) -> String {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
    .to_owned()
}

/// 选择后端 MIME 或按扩展名推导，并确保其满足 v1 小写 MIME 规则。
fn resolve_mime(mime: Option<String>, path: &Path) -> String {
    let candidate = mime
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| is_valid_mime(value))
        .unwrap_or_else(|| infer_mime(path));
    if is_valid_mime(&candidate) {
        candidate
    } else {
        "application/octet-stream".to_owned()
    }
}

/// 判断 MIME 是否为 v1 允许的小写 `type/subtype` 形式。
pub(super) fn is_valid_mime(value: &str) -> bool {
    let Some((kind, subtype)) = value.split_once('/') else {
        return false;
    };
    !kind.is_empty()
        && !subtype.is_empty()
        && kind.chars().all(|character| character.is_ascii_lowercase())
        && subtype.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '.' | '+' | '-')
        })
}

/// 解析纯展示文件名；拒绝路径分隔符、控制字符与空白首尾，保证句柄可安全展示。
fn resolve_name(name: Option<String>, path: &Path) -> HostServiceResult<String> {
    let raw = match name {
        Some(name) => name,
        None => path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("resource")
            .to_owned(),
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_control)
    {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "资源名称必须是纯展示文件名",
        ));
    }
    Ok(trimmed.to_owned())
}

/// 有界读取文本：默认/最大 1 MiB；截断时回退到合法 UTF-8 字符边界，非法文本拒绝。
pub(super) fn read_text_bounded(
    path: &Path,
    max_bytes: Option<i64>,
) -> HostServiceResult<(String, bool, i64)> {
    let limit = max_bytes
        .map(|value| value.clamp(1, MAX_READ_TEXT_BYTES as i64) as usize)
        .unwrap_or(MAX_READ_TEXT_BYTES);
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| HostServiceError::new(ErrorCode::NotFound, "待读取文件不存在或不可访问"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "待读取路径必须是普通文件",
        ));
    }
    let size = metadata.len();
    let mut file = fs::File::open(path)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "打开待读取文件失败"))?;
    let mut bytes = Vec::with_capacity(limit.min(size as usize));
    Read::by_ref(&mut file)
        .take(limit as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "读取文件失败"))?;
    let truncated = size > limit as u64;
    // 只有“截断点恰好落在合法多字节字符中间”（from_utf8 的 error_len 为 None）才回退
    // 到 valid_up_to；若出现非法字节（error_len 为 Some），即使发生在截断点前 1–4
    // 字节也必须拒绝，不能靠逐字节回退吞掉损坏内容。
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text.to_owned(),
        Err(error) if truncated && error.error_len().is_none() => {
            let valid_up_to = error.valid_up_to();
            if bytes.len().saturating_sub(valid_up_to) > 3 {
                return Err(invalid_utf8_error());
            }
            std::str::from_utf8(&bytes[..valid_up_to])
                .map(str::to_owned)
                .map_err(|_| invalid_utf8_error())?
        }
        Err(_) => return Err(invalid_utf8_error()),
    };
    Ok((text, truncated, i64::try_from(size).unwrap_or(i64::MAX)))
}

/// 有界读取字节：支持偏移与最多 4 MiB，返回原始字节、截断标记与完整文件大小。
pub(super) fn read_bytes_bounded(
    path: &Path,
    offset: Option<i64>,
    max_bytes: Option<i64>,
) -> HostServiceResult<(Vec<u8>, bool, i64)> {
    let offset = offset.unwrap_or(0).max(0) as u64;
    let limit = max_bytes
        .map(|value| value.clamp(1, MAX_READ_BYTES as i64) as usize)
        .unwrap_or(MAX_READ_BYTES);
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| HostServiceError::new(ErrorCode::NotFound, "待读取文件不存在或不可访问"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "待读取路径必须是普通文件",
        ));
    }
    let size = metadata.len();
    let mut file = fs::File::open(path)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "打开待读取文件失败"))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "定位文件读取位置失败"))?;
    let mut bytes = Vec::new();
    file.take(limit as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "读取文件失败"))?;
    let truncated = offset.saturating_add(bytes.len() as u64) < size;
    Ok((bytes, truncated, i64::try_from(size).unwrap_or(i64::MAX)))
}

/// 写入文本或字节并返回实际字节数与内容 SHA-256；拒绝目录/符号链接目标。
pub(super) fn write_bytes_bounded(
    path: &Path,
    bytes: &[u8],
    append: bool,
) -> HostServiceResult<(i64, String)> {
    validate_source_path(path, HandleDirection::Write)?;
    let mut options = OpenOptions::new();
    options.write(true).create(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    let mut file = options
        .open(path)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "打开保存目标失败"))?;
    file.write_all(bytes)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "写入保存目标失败"))?;
    file.flush()
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "刷新保存目标失败"))?;
    let written = i64::try_from(bytes.len())
        .map_err(|_| HostServiceError::new(ErrorCode::ResourceLimit, "写入字节数超出协议范围"))?;
    Ok((written, sha256_hex(bytes)))
}

/// 读取受控图片句柄的完整字节（≤16 MiB），供剪贴板后端写入图片。
pub(super) fn read_image_bounded(path: &Path, expected_size: u32) -> HostServiceResult<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| HostServiceError::new(ErrorCode::NotFound, "图片资源不存在或不可访问"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(HostServiceError::new(
            ErrorCode::InvalidRequest,
            "图片资源必须是普通文件",
        ));
    }
    if metadata.len() > MAX_CLIPBOARD_IMAGE_BYTES
        || u64::from(expected_size) > MAX_CLIPBOARD_IMAGE_BYTES
    {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "图片超过 16 MiB 剪贴板上限",
        ));
    }
    let bytes = fs::read(path)
        .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "读取图片资源失败"))?;
    if bytes.len() as u64 > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(HostServiceError::new(
            ErrorCode::ResourceLimit,
            "图片超过 16 MiB 剪贴板上限",
        ));
    }
    Ok(bytes)
}

/// 构造稳定的非法 UTF-8 错误，不包含文件内容或路径。
fn invalid_utf8_error() -> HostServiceError {
    HostServiceError::new(ErrorCode::InvalidRequest, "文件内容不是合法 UTF-8 文本")
}

/// 计算小写十六进制 SHA-256；只用于写入回执，不记录被写内容。
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}
