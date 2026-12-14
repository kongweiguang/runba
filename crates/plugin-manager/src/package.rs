// @author kongweiguang

//! `.runba` ZIP 包的真实预检与解包校验。
//!
//! 预检与确认解包共用同一套扫描逻辑：在写入磁盘或切换版本之前就拒绝路径穿越、
//! Windows 保留名、大小写冲突、符号链接、加密条目、越界大小、未知布局以及缺失的
//! 入口/即时入口；解包时从已计算摘要的同一份内存字节读取，避免确认后被替换。

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::Path;

use runba_contracts::decode_manifest;
use zip::{CompressionMethod, ZipArchive};

use crate::error::{ManagerError, ManagerErrorKind, sanitize_single_line};
use crate::files::join_package_path;
use crate::model::PackageLimits;

/// 禁止出现在任何包布局中的扩展名：QuickJS 字节码、source map 与可执行/原生库。
///
/// 插件运行时只接收经过检查的 JavaScript 源码 Bundle，宿主不加载动态库或外部可执行
/// 文件；提前拒绝这些类型，避免打包事故或恶意包把危险产物带进安装目录。
const FORBIDDEN_EXTENSIONS: &[&str] = &[
    "nshc", "map", "exe", "dll", "so", "dylib", "node", "com", "bat", "cmd", "ps1", "sh", "msi",
    "scr", "cpl", "jar",
];

/// 扫描结果：清单与摘要统计，供跨文件引用和来源绑定复核。
#[derive(Debug, Clone)]
pub(crate) struct PackageInspection {
    pub manifest: runba_contracts::Manifest,
    pub file_count: usize,
    pub unpacked_size: u64,
}

/// 节点类型用于检测大小写不敏感重复条目以及文件/目录同名冲突。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    File,
    Dir,
}

/// 只做预检：完整流式读取每个条目以验证压缩流与 CRC，但不写磁盘。
pub(crate) fn inspect_package_bytes(
    bytes: &[u8],
    limits: &PackageLimits,
) -> Result<PackageInspection, ManagerError> {
    scan_package(bytes, limits, None)
}

/// 解包到调用方已准备好的全新临时目录，同时返回同一份校验结果。
///
/// 调用方必须保证 destination 位于本次事务独占的 staging 目录下且不存在；本函数只
/// 使用 create_new 写文件，不覆盖任何既有文件，任何失败由调用方整体清理暂存目录。
pub(crate) fn unpack_package_bytes(
    bytes: &[u8],
    limits: &PackageLimits,
    destination: &Path,
) -> Result<PackageInspection, ManagerError> {
    fs::create_dir_all(destination)
        .map_err(|error| crate::files::io_error_path("unpack-package", destination, error))?;
    scan_package(bytes, limits, Some(destination))
}

/// 扫描并可选解包 ZIP 的核心实现；预检和解包都走这里保证判断完全一致。
fn scan_package(
    bytes: &[u8],
    limits: &PackageLimits,
    destination: Option<&Path>,
) -> Result<PackageInspection, ManagerError> {
    limits.validate()?;
    if bytes.len() as u64 > limits.max_package_bytes {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageTooLarge,
            "inspect-package",
            format!(
                "包体 {} 字节超过上限 {} 字节",
                bytes.len(),
                limits.max_package_bytes
            ),
        ));
    }
    if bytes.is_empty() {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageInvalid,
            "inspect-package",
            "包文件为空，不是合法 ZIP",
        ));
    }
    reject_duplicate_central_entries(bytes, limits.max_entries)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|error| {
        ManagerError::new(
            ManagerErrorKind::PackageInvalid,
            "inspect-package",
            format!("ZIP 结构无效：{}", sanitize_single_line(&error.to_string())),
        )
    })?;
    if archive.len() > limits.max_entries {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageLimitExceeded,
            "inspect-package",
            format!(
                "ZIP 条目数 {} 超过上限 {}",
                archive.len(),
                limits.max_entries
            ),
        ));
    }

    let mut nodes: BTreeMap<String, NodeKind> = BTreeMap::new();
    let mut files: BTreeMap<String, u64> = BTreeMap::new();
    let mut manifest_bytes: Option<Vec<u8>> = None;
    let mut file_count = 0usize;
    let mut unpacked_size = 0u64;

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| {
            ManagerError::new(
                ManagerErrorKind::PackageInvalid,
                "inspect-package",
                format!(
                    "无法读取 ZIP 条目：{}",
                    sanitize_single_line(&error.to_string())
                ),
            )
        })?;
        let raw_name = std::str::from_utf8(entry.name_raw()).map_err(|_| {
            ManagerError::new(
                ManagerErrorKind::PackagePathInvalid,
                "inspect-package",
                "ZIP 条目名不是合法 UTF-8",
            )
        })?;
        let (path, is_dir) = validate_entry_path(raw_name, limits.max_path_len)?;
        validate_entry_kind(&entry, is_dir, &path)?;
        check_entry_layout(&path, is_dir)?;

        let declared_size = entry.size();
        if is_dir {
            if declared_size != 0 {
                return Err(ManagerError::new(
                    ManagerErrorKind::PackageInvalid,
                    "inspect-package",
                    format!("目录条目 {path} 不应携带文件内容"),
                ));
            }
            record_node(&mut nodes, &path, NodeKind::Dir)?;
            if let Some(destination) = destination {
                let dir_path = join_package_path(destination, &path);
                fs::create_dir_all(&dir_path).map_err(|error| {
                    crate::files::io_error_path("unpack-package", &dir_path, error)
                })?;
            }
            continue;
        }

        if path == "plugin.json" && declared_size > limits.max_manifest_bytes {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageLimitExceeded,
                "inspect-package",
                format!(
                    "plugin.json 大小 {declared_size} 字节超过上限 {} 字节",
                    limits.max_manifest_bytes
                ),
            ));
        }
        if declared_size > limits.max_file_bytes {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageLimitExceeded,
                "inspect-package",
                format!(
                    "条目 {path} 声明大小 {declared_size} 字节超过单文件上限 {} 字节",
                    limits.max_file_bytes
                ),
            ));
        }
        unpacked_size = unpacked_size.checked_add(declared_size).ok_or_else(|| {
            ManagerError::new(
                ManagerErrorKind::PackageLimitExceeded,
                "inspect-package",
                "解压总大小溢出上限计算",
            )
        })?;
        if unpacked_size > limits.max_unpacked_bytes {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageLimitExceeded,
                "inspect-package",
                format!("解压总大小超过上限 {} 字节", limits.max_unpacked_bytes),
            ));
        }
        record_node(&mut nodes, &path, NodeKind::File)?;
        file_count += 1;
        files.insert(path.clone(), declared_size);

        let capture_manifest = path == "plugin.json";
        let mut manifest_capture = if capture_manifest {
            Some(Vec::with_capacity(
                usize::try_from(declared_size).unwrap_or(0),
            ))
        } else {
            None
        };
        let mut output_file = if let Some(destination) = destination {
            let file_path = join_package_path(destination, &path);
            if let Some(parent) = file_path.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    crate::files::io_error_path("unpack-package", parent, error)
                })?;
            }
            Some(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&file_path)
                    .map_err(|error| {
                        crate::files::io_error_path("unpack-package", &file_path, error)
                    })?,
            )
        } else {
            None
        };

        let mut actual = 0u64;
        let mut chunk = [0u8; 16 * 1024];
        loop {
            // 多读 1 字节用于识别解压流比目录声明更长的情况；读到 EOF 才能触发 zip 的 CRC 校验。
            let remaining = declared_size.saturating_sub(actual);
            let allow = remaining.saturating_add(1).min(chunk.len() as u64) as usize;
            if allow == 0 {
                break;
            }
            let read = entry.read(&mut chunk[..allow]).map_err(|error| {
                ManagerError::new(
                    ManagerErrorKind::PackageInvalid,
                    "inspect-package",
                    format!(
                        "解压条目 {path} 失败（可能损坏或校验和不符）：{}",
                        sanitize_single_line(&error.to_string())
                    ),
                )
            })?;
            if read == 0 {
                break;
            }
            actual = actual.saturating_add(read as u64);
            if actual > declared_size {
                return Err(ManagerError::new(
                    ManagerErrorKind::PackageInvalid,
                    "inspect-package",
                    format!("条目 {path} 实际解压内容超过目录声明大小"),
                ));
            }
            if actual > limits.max_file_bytes {
                return Err(ManagerError::new(
                    ManagerErrorKind::PackageLimitExceeded,
                    "inspect-package",
                    format!(
                        "条目 {path} 实际解压超过单文件上限 {}",
                        limits.max_file_bytes
                    ),
                ));
            }
            if let Some(capture) = manifest_capture.as_mut() {
                if capture.len() as u64 + read as u64 > limits.max_manifest_bytes {
                    return Err(ManagerError::new(
                        ManagerErrorKind::PackageLimitExceeded,
                        "inspect-package",
                        format!(
                            "plugin.json 内容超过上限 {} 字节",
                            limits.max_manifest_bytes
                        ),
                    ));
                }
                capture.extend_from_slice(&chunk[..read]);
            }
            if let Some(file) = output_file.as_mut() {
                file.write_all(&chunk[..read]).map_err(|error| {
                    crate::files::io_error_path(
                        "unpack-package",
                        destination.unwrap_or(Path::new(".")),
                        error,
                    )
                })?;
            }
        }
        if actual != declared_size {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageInvalid,
                "inspect-package",
                format!("条目 {path} 实际解压大小与目录声明不一致"),
            ));
        }
        if let Some(file) = output_file.as_mut() {
            file.sync_all().map_err(|error| {
                crate::files::io_error_path(
                    "unpack-package",
                    destination.unwrap_or(Path::new(".")),
                    error,
                )
            })?;
        }
        if let Some(capture) = manifest_capture {
            manifest_bytes = Some(capture);
        }
    }

    let manifest_bytes = manifest_bytes.ok_or_else(|| {
        ManagerError::new(
            ManagerErrorKind::ManifestInvalid,
            "inspect-package",
            "包根部缺少 plugin.json",
        )
    })?;
    let manifest = decode_manifest(&manifest_bytes).map_err(|error| {
        let first = error
            .issues()
            .first()
            .map(|issue| format!("{} {}: {}", issue.code, issue.path, issue.message))
            .unwrap_or_else(|| error.to_string());
        ManagerError::new(
            ManagerErrorKind::ManifestInvalid,
            "inspect-package",
            format!(
                "plugin.json 未通过契约校验：{}",
                sanitize_single_line(&first)
            ),
        )
    })?;

    // 清单引用的图标和入口必须真实存在于包内且脚本入口非空，避免安装后第一次激活才发现缺件。
    if let Some(icon) = &manifest.icon
        && !files.contains_key(icon.as_str())
    {
        return Err(ManagerError::new(
            ManagerErrorKind::EntryMissing,
            "inspect-package",
            format!("清单声明的图标 {} 不在包内", icon.as_str()),
        ));
    }
    for (label, entry) in [
        ("entry", manifest.entry.as_ref()),
        ("instantEntry", manifest.instant_entry.as_ref()),
    ] {
        if let Some(entry) = entry {
            let Some(size) = files.get(entry.as_str()) else {
                return Err(ManagerError::new(
                    ManagerErrorKind::EntryMissing,
                    "inspect-package",
                    format!("清单声明的 {label} {} 不在包内", entry.as_str()),
                ));
            };
            if *size == 0 {
                return Err(ManagerError::new(
                    ManagerErrorKind::EntryMissing,
                    "inspect-package",
                    format!("清单声明的 {label} {} 为空文件", entry.as_str()),
                ));
            }
        }
    }

    Ok(PackageInspection {
        manifest,
        file_count,
        unpacked_size,
    })
}

/// 按统一规则验证 ZIP 条目类型：拒绝加密、未知压缩、符号链接、设备与 setuid 条目。
fn validate_entry_kind(
    entry: &zip::read::ZipFile<'_, Cursor<&[u8]>>,
    is_dir: bool,
    path: &str,
) -> Result<(), ManagerError> {
    if entry.encrypted() {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageEntryType,
            "inspect-package",
            format!("条目 {path} 使用加密，不在受支持格式内"),
        ));
    }
    match entry.compression() {
        CompressionMethod::Stored | CompressionMethod::Deflated => {}
        _ => {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageEntryType,
                "inspect-package",
                format!("条目 {path} 使用不支持的压缩方法"),
            ));
        }
    }
    if let Some(mode) = entry.unix_mode() {
        if mode & 0o6000 != 0 {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageEntryType,
                "inspect-package",
                format!("条目 {path} 带有 setuid/setgid 权限位"),
            ));
        }
        let kind_bits = mode & 0o170000;
        if kind_bits != 0 {
            match kind_bits {
                0o100000 if !is_dir => {}
                0o040000 if is_dir => {}
                0o120000 => {
                    return Err(ManagerError::new(
                        ManagerErrorKind::PackageEntryType,
                        "inspect-package",
                        format!("条目 {path} 是符号链接，包内只允许普通文件和目录"),
                    ));
                }
                _ => {
                    return Err(ManagerError::new(
                        ManagerErrorKind::PackageEntryType,
                        "inspect-package",
                        format!("条目 {path} 的文件类型不受支持"),
                    ));
                }
            }
        }
    }
    if entry.is_dir() != is_dir {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageEntryType,
            "inspect-package",
            format!("条目 {path} 的目录标记与名称不一致"),
        ));
    }
    Ok(())
}

/// 校验条目路径并返回规范化路径及是否目录。
///
/// 在解包到 Windows 之前就拒绝绝对路径、`..`、空段、反斜杠、冒号、段首尾空白、
/// 段尾点、Windows 保留设备名和控制字符；同时按小写不敏感口径限制重复路径冲突。
fn validate_entry_path(raw: &str, max_path_len: usize) -> Result<(String, bool), ManagerError> {
    if raw.is_empty() || raw.starts_with('\u{feff}') {
        return Err(path_error("ZIP 条目名为空或带 BOM"));
    }
    if raw.starts_with('/') || raw.contains('\\') || raw.contains(':') || raw.contains('\0') {
        return Err(path_error("ZIP 条目路径包含绝对前缀、反斜杠或冒号"));
    }
    let (trimmed, is_dir) = match raw.strip_suffix('/') {
        Some(value) => (value, true),
        None => (raw, false),
    };
    if trimmed.is_empty() || trimmed.ends_with('/') {
        return Err(path_error("ZIP 条目路径包含空段"));
    }
    let mut segments = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment != segment.trim()
            || segment.ends_with('.')
            || segment.chars().any(|ch| ch.is_control())
            || segment
                .chars()
                .any(|ch| matches!(ch, '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return Err(path_error("ZIP 条目路径包含穿越段、非法字符或首尾空白"));
        }
        if is_reserved_device_name(segment) {
            return Err(path_error("ZIP 条目路径包含 Windows 保留设备名"));
        }
        segments.push(segment);
    }
    let normalized = segments.join("/");
    let limit = max_path_len.min(200);
    if normalized.chars().count() > limit {
        return Err(path_error("ZIP 条目路径超过路径长度上限"));
    }
    Ok((normalized, is_dir))
}

/// 识别 Windows 保留设备名（含带扩展名写法如 CON.txt），避免解包后在 Windows 失败或逃逸。
fn is_reserved_device_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = stem.as_bytes();
    bytes.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && bytes[3].is_ascii_digit()
        && bytes[3] != b'0'
}

/// 构造路径校验错误，刻意不回显原始恶意路径内容，避免诊断被控制字符污染。
fn path_error(reason: &str) -> ManagerError {
    ManagerError::new(
        ManagerErrorKind::PackagePathInvalid,
        "inspect-package",
        reason,
    )
}

/// 读取小端整数并检查边界；中央目录解析面对不可信字节，不能依赖 panic 或越界索引。
fn read_le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

/// 读取小端 u32 并检查边界。
fn read_le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 读取小端 u64 并检查边界。
fn read_le_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// 在交给 zip 解析器前扫描中央目录，拒绝精确重名条目。
///
/// zip 9 的索引结构以条目名为键，重复中央目录项会被后者覆盖而只剩一条；只在解压后
/// 检查无法发现恶意包把两个同名条目塞进包内。这里直接按 ZIP 中央目录结构线性扫描，
/// 既拒绝精确重名（包括大小写相同），也提前限制条目数；支持 ZIP64 中央目录定位。
fn reject_duplicate_central_entries(bytes: &[u8], max_entries: usize) -> Result<(), ManagerError> {
    if bytes.len() < 22 {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageInvalid,
            "inspect-package",
            "ZIP 文件过短，缺少中央目录结尾记录",
        ));
    }
    let search_start = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd = None;
    let mut position = bytes.len() - 22;
    loop {
        if bytes[position..position + 4] == [0x50, 0x4b, 0x05, 0x06] {
            let comment_len = read_le_u16(bytes, position + 20).unwrap_or(0) as usize;
            if position + 22 + comment_len == bytes.len() {
                eocd = Some(position);
                break;
            }
        }
        if position == search_start {
            break;
        }
        position -= 1;
    }
    let Some(eocd) = eocd else {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageInvalid,
            "inspect-package",
            "ZIP 缺少中央目录结尾记录",
        ));
    };
    let mut entries = read_le_u16(bytes, eocd + 10).unwrap_or(0) as u64;
    let mut central_size = read_le_u32(bytes, eocd + 12).unwrap_or(0) as u64;
    let mut central_offset = read_le_u32(bytes, eocd + 16).unwrap_or(0) as u64;
    let needs_zip64 =
        entries == 0xffff || central_size == 0xffff_ffff || central_offset == 0xffff_ffff;
    if eocd >= 20
        && bytes[eocd - 20..eocd - 16] == [0x50, 0x4b, 0x06, 0x07]
        && (needs_zip64 || read_le_u64(bytes, eocd - 12).is_some())
    {
        let zip64_offset = read_le_u64(bytes, eocd - 12).ok_or_else(|| {
            ManagerError::new(
                ManagerErrorKind::PackageInvalid,
                "inspect-package",
                "ZIP64 定位记录无效",
            )
        })?;
        let zip64_offset = usize::try_from(zip64_offset).map_err(|_| {
            ManagerError::new(
                ManagerErrorKind::PackageInvalid,
                "inspect-package",
                "ZIP64 中央目录偏移超出范围",
            )
        })?;
        if bytes.get(zip64_offset..zip64_offset + 4) != Some(&[0x50, 0x4b, 0x06, 0x06][..]) {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageInvalid,
                "inspect-package",
                "ZIP64 结尾记录签名无效",
            ));
        }
        entries = read_le_u64(bytes, zip64_offset + 32).unwrap_or(entries);
        central_size = read_le_u64(bytes, zip64_offset + 40).unwrap_or(central_size);
        central_offset = read_le_u64(bytes, zip64_offset + 48).unwrap_or(central_offset);
    }
    if entries > max_entries as u64 {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageLimitExceeded,
            "inspect-package",
            format!("ZIP 条目数 {entries} 超过上限 {max_entries}"),
        ));
    }
    let central_offset = usize::try_from(central_offset).map_err(|_| {
        ManagerError::new(
            ManagerErrorKind::PackageInvalid,
            "inspect-package",
            "中央目录偏移无效",
        )
    })?;
    let central_size = usize::try_from(central_size).map_err(|_| {
        ManagerError::new(
            ManagerErrorKind::PackageInvalid,
            "inspect-package",
            "中央目录大小无效",
        )
    })?;
    let central_end = central_offset.checked_add(central_size).ok_or_else(|| {
        ManagerError::new(
            ManagerErrorKind::PackageInvalid,
            "inspect-package",
            "中央目录越界",
        )
    })?;
    if central_end > bytes.len() {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageInvalid,
            "inspect-package",
            "ZIP 中央目录超出文件范围",
        ));
    }
    let mut seen: BTreeMap<Vec<u8>, ()> = BTreeMap::new();
    let mut cursor = central_offset;
    let mut count = 0u64;
    while cursor < central_end {
        if cursor + 46 > central_end
            || bytes.get(cursor..cursor + 4) != Some(&[0x50, 0x4b, 0x01, 0x02][..])
        {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageInvalid,
                "inspect-package",
                "ZIP 中央目录项签名或长度无效",
            ));
        }
        let name_len = read_le_u16(bytes, cursor + 28).unwrap_or(0) as usize;
        let extra_len = read_le_u16(bytes, cursor + 30).unwrap_or(0) as usize;
        let comment_len = read_le_u16(bytes, cursor + 32).unwrap_or(0) as usize;
        let name_start = cursor + 46;
        let name_end = name_start.checked_add(name_len).ok_or_else(|| {
            ManagerError::new(
                ManagerErrorKind::PackageInvalid,
                "inspect-package",
                "条目名长度溢出",
            )
        })?;
        let entry_end = name_end
            .checked_add(extra_len)
            .and_then(|value| value.checked_add(comment_len))
            .ok_or_else(|| {
                ManagerError::new(
                    ManagerErrorKind::PackageInvalid,
                    "inspect-package",
                    "中央目录条目越界",
                )
            })?;
        if entry_end > central_end {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageInvalid,
                "inspect-package",
                "ZIP 中央目录条目超出目录范围",
            ));
        }
        let name = bytes[name_start..name_end].to_vec();
        if seen.insert(name, ()).is_some() {
            return Err(conflict_error("ZIP 中央目录包含重复条目名"));
        }
        count += 1;
        if count > max_entries as u64 {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageLimitExceeded,
                "inspect-package",
                format!("ZIP 条目数超过上限 {max_entries}"),
            ));
        }
        cursor = entry_end;
    }
    if cursor != central_end || (entries != 0xffff && count != entries) {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageInvalid,
            "inspect-package",
            "ZIP 中央目录条目数与结尾记录不一致",
        ));
    }
    Ok(())
}

/// 检查包内布局只允许根部清单/图标/README 以及 dist/assets/locales 三个子树。
fn check_entry_layout(path: &str, is_dir: bool) -> Result<(), ManagerError> {
    if matches!(path, "plugin.json" | "README.md" | "icon.png" | "icon.webp") {
        if is_dir {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageLayout,
                "inspect-package",
                format!("包根文件 {path} 不能是目录"),
            ));
        }
        return Ok(());
    }
    let mut parts = path.split('/');
    let root = parts.next().unwrap_or("");
    let has_rest = parts.next().is_some();
    if !matches!(root, "dist" | "assets" | "locales") {
        return Err(ManagerError::new(
            ManagerErrorKind::PackageLayout,
            "inspect-package",
            format!("包内不允许顶层路径 {path}"),
        ));
    }
    if !has_rest {
        if !is_dir {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageLayout,
                "inspect-package",
                format!("包内 {root} 必须是目录"),
            ));
        }
        return Ok(());
    }
    if !is_dir {
        let lower = path.to_ascii_lowercase();
        for extension in FORBIDDEN_EXTENSIONS {
            if lower.ends_with(&format!(".{extension}")) {
                return Err(ManagerError::new(
                    ManagerErrorKind::PackageEntryType,
                    "inspect-package",
                    format!("包内条目 {path} 的类型不被接受（.{extension}）"),
                ));
            }
        }
        if root == "dist" && !path.ends_with(".js") {
            return Err(ManagerError::new(
                ManagerErrorKind::PackageEntryType,
                "inspect-package",
                format!("dist 目录只接受 .js 文件：{path}"),
            ));
        }
    }
    Ok(())
}

/// 把条目登记进大小写不敏感节点表，检测重复文件、目录同名和隐式父目录冲突。
fn record_node(
    nodes: &mut BTreeMap<String, NodeKind>,
    path: &str,
    kind: NodeKind,
) -> Result<(), ManagerError> {
    let segments: Vec<&str> = path.split('/').collect();
    for depth in 1..segments.len() {
        let prefix = segments[..depth].join("/").to_ascii_lowercase();
        if let Some(existing) = nodes.get(&prefix) {
            if *existing == NodeKind::File {
                return Err(conflict_error("包内存在文件与目录同名冲突"));
            }
        } else {
            nodes.insert(prefix, NodeKind::Dir);
        }
    }
    let key = path.to_ascii_lowercase();
    match (nodes.get(&key), kind) {
        (Some(NodeKind::File), _) => Err(conflict_error("包内存在重复条目或大小写冲突")),
        (Some(NodeKind::Dir), NodeKind::File) => Err(conflict_error("包内存在文件与目录同名冲突")),
        (Some(NodeKind::Dir), NodeKind::Dir) => Ok(()),
        (None, _) => {
            nodes.insert(key, kind);
            Ok(())
        }
    }
}

/// 构造条目冲突错误，统一错误类别供预检与确认共用。
fn conflict_error(reason: &str) -> ManagerError {
    ManagerError::new(
        ManagerErrorKind::PackageEntryConflict,
        "inspect-package",
        reason,
    )
}
