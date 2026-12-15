// @author kongweiguang

//! 插件管理器内部文件、摘要与原子写入工具。
//!
//! 只使用安全路径拼接与同目录临时文件改名，确保 Windows 上替换元数据文件不会出现
//! 半写状态；测试与正式目录都经调用方传入的 StoragePaths 约束，不读取用户目录。

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{ManagerError, ManagerErrorKind};

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// 返回当前 Unix 毫秒时间；时钟异常时返回 0 而不是回绕到未来。
pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// 生成进程内唯一的短期令牌（事务 ID、预检 ID、临时文件名后缀）。
///
/// 不依赖随机数库：令牌只用于本地防重复与路径隔离，不能作为安全认证凭据；
/// 进程号、纳秒时间与原子计数足以避免并发调用或快速重启时碰撞。
pub(crate) fn new_token(prefix: &str) -> String {
    let counter = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{prefix}-{}-{nanos:x}-{counter}", std::process::id())
}

/// 把字节摘要编码为小写十六进制；大小写变化会破坏幂等比较，因此只提供这一种写法。
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

/// 计算字节的 SHA-256 小写十六进制，包摘要与清单绑定共用同一实现。
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    hex_lower(&digest)
}

/// 带上路径的 IO 错误只保存路径文件名，避免把完整用户目录写进错误或日志。
pub(crate) fn io_error_path(
    operation: &'static str,
    path: &Path,
    error: std::io::Error,
) -> ManagerError {
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "路径".to_owned());
    ManagerError::new(
        ManagerErrorKind::Io,
        operation,
        format!(
            "{name} 文件操作失败：{}",
            crate::error::sanitize_single_line(&error.to_string())
        ),
    )
}

/// 原子写入 JSON 元数据：先写同目录唯一临时文件并 fsync，再整体改名覆盖目标。
///
/// 为什么需要：注册表与事务日志是崩溃恢复的权威依据，中途断电只能看到旧文件或完整
/// 新文件；临时文件与目标同目录保证 Windows 改名不跨卷，失败时清理临时文件不碰旧文件。
pub(crate) fn write_json_atomic<T: Serialize>(
    path: &Path,
    value: &T,
    operation: &'static str,
) -> Result<(), ManagerError> {
    let parent = path
        .parent()
        .ok_or_else(|| ManagerError::new(ManagerErrorKind::Io, operation, "目标文件缺少父目录"))?;
    fs::create_dir_all(parent).map_err(|error| io_error_path(operation, parent, error))?;
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| {
        ManagerError::new(
            ManagerErrorKind::StateCorrupt,
            operation,
            format!("无法序列化状态：{error}"),
        )
    })?;
    let file_name = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state".to_owned());
    let temp = parent.join(format!(".{file_name}.{}.tmp", new_token("tmp")));
    let write_result = (|| -> Result<(), std::io::Error> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(io_error_path(operation, path, error));
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(io_error_path(operation, path, error));
    }
    Ok(())
}

/// 读取有上限的普通文件到内存；包文件确认后直接对同一份字节解包以避免哈希后替换竞态。
pub(crate) fn read_file_bounded(
    path: &Path,
    max_bytes: u64,
    operation: &'static str,
    too_large_kind: ManagerErrorKind,
) -> Result<Vec<u8>, ManagerError> {
    let metadata = fs::metadata(path).map_err(|error| io_error_path(operation, path, error))?;
    if !metadata.is_file() {
        return Err(ManagerError::new(
            ManagerErrorKind::InvalidInput,
            operation,
            "包路径不是普通文件",
        ));
    }
    if metadata.len() > max_bytes {
        return Err(ManagerError::new(
            too_large_kind,
            operation,
            format!("文件大小 {} 字节超过上限 {max_bytes} 字节", metadata.len()),
        ));
    }
    let file = File::open(path).map_err(|error| io_error_path(operation, path, error))?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| io_error_path(operation, path, error))?;
    if bytes.len() as u64 > max_bytes {
        return Err(ManagerError::new(
            too_large_kind,
            operation,
            format!("读取内容超过上限 {max_bytes} 字节"),
        ));
    }
    Ok(bytes)
}

/// 读取可选 JSON 文件；不存在返回 None，损坏或超限返回 StateCorrupt 且不改动原件。
pub(crate) fn read_json_optional<T: serde::de::DeserializeOwned>(
    path: &Path,
    max_bytes: u64,
    operation: &'static str,
) -> Result<Option<T>, ManagerError> {
    match fs::metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "状态记录路径被非普通文件占用，原件已保留",
                ));
            }
            if metadata.len() > max_bytes {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "状态记录超过大小上限，原件已保留",
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error_path(operation, path, error)),
    }
    let bytes = fs::read(path).map_err(|error| io_error_path(operation, path, error))?;
    serde_json::from_slice(&bytes).map(Some).map_err(|error| {
        ManagerError::new(
            ManagerErrorKind::StateCorrupt,
            operation,
            format!(
                "状态记录不是合法 JSON，原件已保留：{}",
                crate::error::sanitize_single_line(&error.to_string())
            ),
        )
    })
}

/// 判断文件属性是否为符号链接或 Windows 重解析点（含目录联接/挂载点）。
///
/// 只检查 `file_type().is_symlink()` 会漏掉 Windows junction，删除或备份数据前必须同时
/// 检查重解析属性，避免越出插件目录操作外部目标。
pub(crate) fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        metadata.file_type().is_symlink()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// 删除目录树（若存在）；只接受调用方保证位于插件根内的路径。
pub(crate) fn remove_dir_if_exists(
    path: &Path,
    operation: &'static str,
) -> Result<bool, ManagerError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "拒绝跟随符号链接或重解析点清理目录",
                ));
            }
            if metadata.is_dir() {
                fs::remove_dir_all(path).map_err(|error| io_error_path(operation, path, error))?;
            } else {
                fs::remove_file(path).map_err(|error| io_error_path(operation, path, error))?;
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error_path(operation, path, error)),
    }
}

/// 递归复制插件数据目录用于更新前备份；遇到符号链接或特殊文件直接拒绝，避免备份越界。
pub(crate) fn copy_dir_recursive(
    source: &Path,
    target: &Path,
    operation: &'static str,
) -> Result<(), ManagerError> {
    let metadata =
        fs::symlink_metadata(source).map_err(|error| io_error_path(operation, source, error))?;
    if is_link_or_reparse(&metadata) {
        return Err(ManagerError::new(
            ManagerErrorKind::StateCorrupt,
            operation,
            "插件数据目录包含符号链接或重解析点，拒绝备份",
        ));
    }
    if metadata.is_dir() {
        fs::create_dir_all(target).map_err(|error| io_error_path(operation, target, error))?;
        let entries =
            fs::read_dir(source).map_err(|error| io_error_path(operation, source, error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_error_path(operation, source, error))?;
            let child_source = entry.path();
            let child_target = target.join(entry.file_name());
            copy_dir_recursive(&child_source, &child_target, operation)?;
        }
        Ok(())
    } else if metadata.is_file() {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error_path(operation, parent, error))?;
        }
        fs::copy(source, target).map_err(|error| io_error_path(operation, target, error))?;
        Ok(())
    } else {
        Err(ManagerError::new(
            ManagerErrorKind::StateCorrupt,
            operation,
            "插件数据目录包含不支持的特殊文件类型",
        ))
    }
}

/// 收集目录下全部普通文件并按相对路径排序，用于稳定内容摘要。
///
/// 空目录不参与摘要（安装后的空目录可由加载器重新创建），文件路径与内容一起纳入
/// 摘要，因此篡改入口文件或新增隐藏文件都会在健康检查时被发现。
pub(crate) fn collect_files(
    root: &Path,
    operation: &'static str,
) -> Result<BTreeMap<String, PathBuf>, ManagerError> {
    /// 递归遍历目录；显式拒绝符号链接，避免摘要计算跟随链接跳出安装目录。
    fn walk(
        root: &Path,
        current: &Path,
        output: &mut BTreeMap<String, PathBuf>,
        operation: &'static str,
    ) -> Result<(), ManagerError> {
        let metadata = fs::symlink_metadata(current)
            .map_err(|error| io_error_path(operation, current, error))?;
        if is_link_or_reparse(&metadata) {
            return Err(ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                operation,
                "安装目录包含符号链接或重解析点",
            ));
        }
        if metadata.is_dir() {
            let entries =
                fs::read_dir(current).map_err(|error| io_error_path(operation, current, error))?;
            for entry in entries {
                let entry = entry.map_err(|error| io_error_path(operation, current, error))?;
                walk(root, &entry.path(), output, operation)?;
            }
        } else if metadata.is_file() {
            let relative = current
                .strip_prefix(root)
                .map_err(|_| {
                    ManagerError::new(
                        ManagerErrorKind::StateCorrupt,
                        operation,
                        "文件不在安装目录内",
                    )
                })?
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            output.insert(relative, current.to_path_buf());
        } else {
            return Err(ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                operation,
                "安装目录包含特殊文件类型",
            ));
        }
        Ok(())
    }

    let mut output = BTreeMap::new();
    walk(root, root, &mut output, operation)?;
    Ok(output)
}

/// 计算目录内容摘要：按相对路径排序，对每个文件写入路径、分隔符、内容和分隔符。
///
/// 相比只核对清单摘要，这个摘要同时覆盖入口脚本与资源文件，安装后可检测被替换或
/// 截断的产物；路径使用 ZIP 统一的 `/` 分隔，保证跨平台一致。
pub(crate) fn compute_tree_digest(
    root: &Path,
    operation: &'static str,
) -> Result<String, ManagerError> {
    let files = collect_files(root, operation)?;
    let mut hasher = Sha256::new();
    for (relative, absolute) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0u8]);
        let bytes =
            fs::read(&absolute).map_err(|error| io_error_path(operation, &absolute, error))?;
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
        hasher.update([0u8]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok(hex_lower(&digest))
}

/// 把清单里的包内相对路径安全转换为绝对路径；清单校验已拒绝穿越段，这里再按段拼接。
pub(crate) fn join_package_path(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in relative.split('/') {
        path.push(segment);
    }
    path
}
