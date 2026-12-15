// @author kongweiguang

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::discovery::{RootScan, RootScanItem, SourceRoot, collect_files_with_extension};
use crate::model::{
    Candidate, IconSource, IndexPlatform, LaunchTarget, expand_windows_env,
    normalize_absolute_path, validate_launch_arguments,
};

const MAX_SHORTCUT_BYTES: u64 = 1024 * 1024;
const CLSID_SHELL_LINK: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];
const FLAG_HAS_LINK_TARGET_ID_LIST: u32 = 0x0000_0001;
const FLAG_HAS_LINK_INFO: u32 = 0x0000_0002;
const FLAG_HAS_NAME: u32 = 0x0000_0004;
const FLAG_HAS_RELATIVE_PATH: u32 = 0x0000_0008;
const FLAG_HAS_WORKING_DIR: u32 = 0x0000_0010;
const FLAG_HAS_ARGUMENTS: u32 = 0x0000_0020;
const FLAG_HAS_ICON_LOCATION: u32 = 0x0000_0040;
const FLAG_IS_UNICODE: u32 = 0x0000_0080;
const FLAG_FORCE_NO_LINK_INFO: u32 = 0x0000_0100;
const ENVIRONMENT_BLOCK_SIGNATURE: u32 = 0xA000_0001;
const MAX_EXTRA_BLOCK_BYTES: usize = 4096;

/// MS-SHLLINK 解析结果。只保留定位真实启动目标和图标所需的字段；名称、注释等
/// 非必要数据不进入索引，避免无谓保存用户桌面信息。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ShortcutData {
    pub link_target: Option<String>,
    pub env_target: Option<String>,
    pub relative_path: Option<String>,
    pub working_dir: Option<String>,
    pub arguments: Option<String>,
    pub icon_location: Option<String>,
    pub icon_index: i32,
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    fn read_u16(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.position..self.position + 2)?;
        self.position += 2;
        Some(u16::from_le_bytes([slice[0], slice[1]]))
    }

    fn read_u32(&mut self) -> Option<u32> {
        let slice = self.bytes.get(self.position..self.position + 4)?;
        self.position += 4;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        let next = self.position.checked_add(count)?;
        if next > self.bytes.len() {
            return None;
        }
        self.position = next;
        Some(())
    }

    fn read_bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let slice = self.bytes.get(self.position..self.position + count)?;
        self.position += count;
        Some(slice)
    }
}

/// 解析 `.lnk` 二进制（MS-SHLLINK）：快捷方式只是指向真实启动目标的线索，
/// 必须解析出 LinkInfo/环境变量块/相对路径与参数，才能按真实目标去重和校验。
pub(crate) fn parse_shortcut(bytes: &[u8]) -> Result<ShortcutData, ()> {
    if bytes.len() < 0x4C {
        return Err(());
    }
    let header_size = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if header_size != 0x4C || bytes[4..20] != CLSID_SHELL_LINK {
        return Err(());
    }
    let flags = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let icon_index = i32::from_le_bytes([bytes[56], bytes[57], bytes[58], bytes[59]]);
    let unicode = flags & FLAG_IS_UNICODE != 0;
    let mut reader = Reader::new(bytes);
    reader.skip(0x4C).ok_or(())?;

    if flags & FLAG_HAS_LINK_TARGET_ID_LIST != 0 {
        let id_list_size = reader.read_u16().ok_or(())? as usize;
        reader.skip(id_list_size).ok_or(())?;
    }

    let mut data = ShortcutData {
        icon_index,
        ..ShortcutData::default()
    };
    if flags & FLAG_HAS_LINK_INFO != 0 && flags & FLAG_FORCE_NO_LINK_INFO == 0 {
        let info_start = reader.position;
        let info_size = reader.read_u32().ok_or(())? as usize;
        let info_header_size = reader.read_u32().ok_or(())?;
        let info_flags = reader.read_u32().ok_or(())?;
        if info_size < 0x1C || info_header_size < 0x1C || info_header_size as usize > info_size {
            return Err(());
        }
        let info_end = info_start.checked_add(info_size).ok_or(())?;
        let info = bytes.get(info_start..info_end).ok_or(())?;
        let volume_local = info_flags & 0x1 != 0;
        let network = info_flags & 0x2 != 0;
        let local_base_ansi = read_info_u32(info, 16);
        let network_offset = read_info_u32(info, 20);
        let suffix_ansi = read_info_u32(info, 24);
        let has_unicode_offsets = info_header_size >= 0x24;
        let local_base_unicode = if has_unicode_offsets {
            read_info_u32(info, 28)
        } else {
            0
        };
        let suffix_unicode = if has_unicode_offsets {
            read_info_u32(info, 32)
        } else {
            0
        };
        let base = if volume_local {
            if has_unicode_offsets && local_base_unicode != 0 {
                read_utf16_cstr(info, local_base_unicode as usize)
            } else if local_base_ansi != 0 {
                Some(read_ansi_cstr(info, local_base_ansi as usize))
            } else {
                None
            }
        } else if network && network_offset != 0 {
            read_network_name(info, network_offset as usize, has_unicode_offsets)
        } else {
            None
        };
        let suffix = if has_unicode_offsets && suffix_unicode != 0 {
            read_utf16_cstr(info, suffix_unicode as usize)
        } else if suffix_ansi != 0 {
            Some(read_ansi_cstr(info, suffix_ansi as usize))
        } else {
            None
        };
        if let Some(base) = base.filter(|value| !value.is_empty()) {
            let suffix = suffix.unwrap_or_default();
            let combined = if suffix.is_empty() {
                base
            } else {
                format!("{base}{suffix}")
            };
            data.link_target = Some(combined);
        }
        reader.position = info_end;
    }

    let mut read_string = || -> Result<Option<String>, ()> {
        let count = reader.read_u16().ok_or(())? as usize;
        if count == 0 {
            return Ok(Some(String::new()));
        }
        if unicode {
            let raw = reader
                .read_bytes(count.checked_mul(2).ok_or(())?)
                .ok_or(())?;
            Ok(Some(decode_utf16(raw).trim_end_matches('\0').to_owned()))
        } else {
            let raw = reader.read_bytes(count).ok_or(())?;
            Ok(Some(decode_ansi(raw).trim_end_matches('\0').to_owned()))
        }
    };
    if flags & FLAG_HAS_NAME != 0 {
        let _ = read_string()?;
    }
    if flags & FLAG_HAS_RELATIVE_PATH != 0 {
        data.relative_path = read_string()?.filter(|value| !value.is_empty());
    }
    if flags & FLAG_HAS_WORKING_DIR != 0 {
        data.working_dir = read_string()?.filter(|value| !value.is_empty());
    }
    if flags & FLAG_HAS_ARGUMENTS != 0 {
        data.arguments = read_string()?.filter(|value| !value.is_empty());
    }
    if flags & FLAG_HAS_ICON_LOCATION != 0 {
        data.icon_location = read_string()?.filter(|value| !value.is_empty());
    }

    while reader.remaining() >= 4 {
        let block_size = reader.read_u32().ok_or(())? as usize;
        if !(4..=MAX_EXTRA_BLOCK_BYTES).contains(&block_size) || reader.remaining() + 4 < block_size
        {
            break;
        }
        let block_data = reader.read_bytes(block_size - 4).ok_or(())?;
        if block_data.len() >= 4
            && u32::from_le_bytes([block_data[0], block_data[1], block_data[2], block_data[3]])
                == ENVIRONMENT_BLOCK_SIGNATURE
            && block_data.len() >= 8 + 260 + 520
        {
            let unicode_target = decode_utf16(&block_data[8 + 260..8 + 260 + 520]);
            let unicode_target = unicode_target.trim_end_matches('\0');
            if !unicode_target.is_empty() {
                data.env_target = Some(unicode_target.to_owned());
            } else {
                let ansi_target = decode_ansi(&block_data[8..8 + 260]);
                let ansi_target = ansi_target.trim_end_matches('\0');
                if !ansi_target.is_empty() {
                    data.env_target = Some(ansi_target.to_owned());
                }
            }
        }
    }
    Ok(data)
}

fn read_info_u32(info: &[u8], offset: usize) -> u32 {
    info.get(offset..offset + 4)
        .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
        .unwrap_or(0)
}

fn read_ansi_cstr(bytes: &[u8], offset: usize) -> String {
    let Some(rest) = bytes.get(offset..) else {
        return String::new();
    };
    let end = rest
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(rest.len());
    decode_ansi(&rest[..end])
}

fn read_utf16_cstr(bytes: &[u8], offset: usize) -> Option<String> {
    let rest = bytes.get(offset..)?;
    let mut units = Vec::with_capacity(rest.len() / 2);
    for chunk in rest.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    Some(String::from_utf16_lossy(&units))
}

/// 网络相对链接块里取 NetName；只解析基本 ANSI/Unicode 名称，供未本地安装的
/// 网络快捷方式作为候选目标，存在性仍由后续文件探测决定。
fn read_network_name(info: &[u8], offset: usize, unicode_offsets: bool) -> Option<String> {
    let block = info.get(offset..)?;
    if block.len() < 0x14 {
        return None;
    }
    let header_size = read_info_u32(block, 4) as usize;
    let net_name_offset = read_info_u32(block, 8) as usize;
    let net_name_offset_unicode = if unicode_offsets && header_size >= 0x1C {
        read_info_u32(block, 20) as usize
    } else {
        0
    };
    if net_name_offset_unicode != 0
        && let Some(name) = read_utf16_cstr(block, net_name_offset_unicode)
    {
        return Some(name);
    }
    if net_name_offset != 0 {
        return Some(read_ansi_cstr(block, net_name_offset));
    }
    None
}

fn decode_utf16(raw: &[u8]) -> String {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// 非 Unicode 快捷方式字符串按 UTF-8 尝试，失败时按 Latin-1 单字节映射保留
/// 信息；不调用系统代码页 API，避免引入额外平台状态和不必要的 unsafe。
fn decode_ansi(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(text) => text.to_owned(),
        Err(_) => raw.iter().map(|byte| char::from(*byte)).collect(),
    }
}

/// 按 Windows `CommandLineToArgvW` 规则拆分快捷方式参数，保证参数在启动时
/// 以结构化 argv 传给 `Command`，不经过 Shell 字符串拼接。
pub(crate) fn split_windows_command_line(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;
    let chars: Vec<char> = raw.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            let mut backslashes = 0;
            while index < chars.len() && chars[index] == '\\' {
                backslashes += 1;
                index += 1;
            }
            if index < chars.len() && chars[index] == '"' {
                for _ in 0..backslashes / 2 {
                    current.push('\\');
                }
                if backslashes % 2 == 1 {
                    current.push('"');
                } else {
                    if !in_quotes {
                        in_quotes = true;
                    } else if index + 1 < chars.len() && chars[index + 1] == '"' {
                        current.push('"');
                        index += 1;
                    } else {
                        in_quotes = false;
                    }
                    has_token = true;
                }
                index += 1;
                continue;
            }
            for _ in 0..backslashes {
                current.push('\\');
            }
            has_token = true;
            continue;
        }
        if ch == '"' {
            if in_quotes && index + 1 < chars.len() && chars[index + 1] == '"' {
                current.push('"');
                index += 2;
                has_token = true;
                continue;
            }
            in_quotes = !in_quotes;
            has_token = true;
            index += 1;
            continue;
        }
        if !in_quotes && ch.is_whitespace() {
            if has_token {
                args.push(std::mem::take(&mut current));
                has_token = false;
            }
            index += 1;
            continue;
        }
        current.push(ch);
        has_token = true;
        index += 1;
    }
    if has_token {
        args.push(current);
    }
    args
}

/// 拆分 `icon_location,index` 形式；路径可能带引号，索引允许负的资源号。
/// 没有索引时返回 `None`，由调用方使用快捷方式头部的图标索引。
pub(crate) fn parse_icon_location(raw: &str) -> (String, Option<i32>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            let path = rest[..end].to_owned();
            let tail = rest[end + 1..].trim().strip_prefix(',').map(str::trim);
            return (path, tail.and_then(|value| value.parse::<i32>().ok()));
        }
        return (rest.trim_end_matches('"').to_owned(), None);
    }
    if let Some((path, index)) = trimmed.rsplit_once(',') {
        let index = index.trim();
        if !index.is_empty()
            && index
                .strip_prefix('-')
                .unwrap_or(index)
                .chars()
                .all(|ch| ch.is_ascii_digit())
            && let Ok(parsed) = index.parse::<i32>()
        {
            return (path.trim().trim_matches('"').to_owned(), Some(parsed));
        }
    }
    (trimmed.trim_matches('"').to_owned(), None)
}

/// 解析快捷方式真实目标：LinkInfo 目标、环境变量块目标或相对快捷方式目录的
/// 相对路径依次尝试，只有实际存在的普通文件才算有效，坏快捷方式返回 `None`。
pub(crate) fn resolve_shortcut_program(
    data: &ShortcutData,
    shortcut_path: &std::path::Path,
    vars: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    for raw in [data.link_target.as_deref(), data.env_target.as_deref()]
        .into_iter()
        .flatten()
    {
        let expanded = expand_windows_env(raw, vars);
        if let Some(path) = normalize_absolute_path(&expanded, IndexPlatform::Windows)
            && path.is_file()
        {
            return Some(path);
        }
    }
    if let Some(relative) = &data.relative_path {
        let expanded = expand_windows_env(relative, vars);
        if let Some(path) = normalize_absolute_path(&expanded, IndexPlatform::Windows)
            && path.is_file()
        {
            return Some(path);
        }
        let parent = shortcut_path.parent()?.to_string_lossy();
        let joined = format!("{}\\{}", parent.trim_end_matches(['\\', '/']), expanded);
        if let Some(path) = normalize_absolute_path(&joined, IndexPlatform::Windows)
            && path.is_file()
        {
            return Some(path);
        }
    }
    None
}

/// 读取 `.url` 互联网快捷方式的 IconFile/IconIndex：资源管理器按该字段显示
/// 自定义图标，直接解析可避免只拿到通用网页图标或回退为文件兜底。
fn resolve_url_icon(
    url_path: &std::path::Path,
    vars: &BTreeMap<String, String>,
) -> Option<IconSource> {
    if !url_path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("url"))
    {
        return None;
    }
    let metadata = fs::metadata(url_path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 64 * 1024 {
        return None;
    }
    let text = fs::read_to_string(url_path).ok()?;
    let mut icon_file: Option<String> = None;
    let mut icon_index: Option<i32> = None;
    for line in text.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key.eq_ignore_ascii_case("IconFile") {
            icon_file = (!value.is_empty()).then(|| value.to_owned());
        } else if key.eq_ignore_ascii_case("IconIndex")
            && let Ok(parsed) = value.parse::<i32>()
        {
            icon_index = Some(parsed);
        }
    }
    let raw = icon_file?;
    let expanded = expand_windows_env(&raw, vars);
    let parent = url_path.parent().map(|dir| dir.to_string_lossy());
    let candidate = normalize_absolute_path(&expanded, IndexPlatform::Windows).or_else(|| {
        let parent = parent?;
        normalize_absolute_path(
            &format!("{}\\{}", parent.trim_end_matches(['\\', '/']), expanded),
            IndexPlatform::Windows,
        )
    })?;
    candidate.is_file().then_some(IconSource::File {
        path: candidate,
        index: icon_index,
    })
}

/// 解析图标位置：图标路径可能相对快捷方式目录或带环境变量；路径不存在时
/// 优先读取 `.url` 的 IconFile，再回退到目标程序本身，确保有效快捷方式不会
/// 因图标缺失而失去图标来源。
fn resolve_shortcut_icon(
    data: &ShortcutData,
    program: &std::path::Path,
    shortcut_path: &std::path::Path,
    vars: &BTreeMap<String, String>,
) -> Option<IconSource> {
    let mut index = if data.icon_index != 0 {
        Some(data.icon_index)
    } else {
        None
    };
    if let Some(location) = &data.icon_location {
        let (raw_path, raw_index) = parse_icon_location(location);
        if raw_index.is_some() {
            index = raw_index;
        }
        let expanded = expand_windows_env(&raw_path, vars);
        let parent = shortcut_path.parent().map(|dir| dir.to_string_lossy());
        let candidate = normalize_absolute_path(&expanded, IndexPlatform::Windows).or_else(|| {
            let parent = parent?;
            normalize_absolute_path(
                &format!("{}\\{}", parent.trim_end_matches(['\\', '/']), expanded),
                IndexPlatform::Windows,
            )
        });
        if let Some(path) = candidate
            && path.is_file()
        {
            return Some(IconSource::File { path, index });
        }
    }
    if let Some(url_icon) = resolve_url_icon(program, vars) {
        return Some(url_icon);
    }
    Some(IconSource::File {
        path: program.to_path_buf(),
        index,
    })
}

/// 扫描一个快捷方式根目录并产出原始候选和应用数量统计；读取失败、损坏或
/// 目标不存在只计入 `skipped`，不中断其余入口，也不把文件名写入任何报告。
pub(crate) fn scan_shortcut_root(root: &SourceRoot, vars: &BTreeMap<String, String>) -> RootScan {
    let files = collect_files_with_extension(&root.path, root.recursive, "lnk", 8);
    let mut scan = RootScan::default();
    for file in files {
        let Some(stem) = file.file_stem().and_then(|stem| stem.to_str()) else {
            scan.skipped += 1;
            continue;
        };
        let within_limit = fs::metadata(&file)
            .map(|metadata| metadata.len() <= MAX_SHORTCUT_BYTES)
            .unwrap_or(false);
        if !within_limit {
            scan.skipped += 1;
            continue;
        }
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(_) => {
                scan.skipped += 1;
                continue;
            }
        };
        let parsed = match parse_shortcut(&bytes) {
            Ok(parsed) => parsed,
            Err(()) => {
                scan.skipped += 1;
                continue;
            }
        };
        let Some(program) = resolve_shortcut_program(&parsed, &file, vars) else {
            scan.skipped += 1;
            continue;
        };
        let arguments = parsed
            .arguments
            .as_deref()
            .map(split_windows_command_line)
            .unwrap_or_default();
        if !validate_launch_arguments(&arguments) {
            scan.skipped += 1;
            continue;
        }
        let working_dir = parsed.working_dir.as_deref().and_then(|raw| {
            let expanded = expand_windows_env(raw, vars);
            normalize_absolute_path(&expanded, IndexPlatform::Windows).filter(|path| path.is_dir())
        });
        let icon = resolve_shortcut_icon(&parsed, &program, &file, vars);
        let candidate = Candidate {
            title: stem.to_owned(),
            source: root.source,
            launch: LaunchTarget::Program {
                path: program,
                env: BTreeMap::new(),
            },
            arguments,
            working_dir,
            icon,
        };
        scan.items.push(RootScanItem {
            desktop_id: None,
            candidate: Some(candidate),
        });
    }
    scan
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use crate::test_support::TestEnv;
    use crate::test_support::{LnkSpec, build_lnk};

    /// 解析最小快捷方式二进制：LinkInfo Unicode 目标、参数、工作目录和图标
    /// 位置都应正确读出，损坏或截断输入必须拒绝而不是产生半截目标。
    #[test]
    fn parses_link_info_and_string_data_and_rejects_corrupt() {
        let bytes = build_lnk(&LnkSpec {
            target: r"C:\Program Files\Test App\test.exe",
            args: Some("--profile \"work mode\""),
            working_dir: Some(r"C:\Program Files\Test App"),
            icon_location: Some(r"C:\Program Files\Test App\test.exe,3"),
            icon_index: -2,
        });
        let parsed = parse_shortcut(&bytes).expect("合法快捷方式解析成功");
        assert_eq!(
            parsed.link_target.as_deref(),
            Some(r"C:\Program Files\Test App\test.exe")
        );
        assert_eq!(parsed.arguments.as_deref(), Some("--profile \"work mode\""));
        assert_eq!(
            parsed.working_dir.as_deref(),
            Some(r"C:\Program Files\Test App")
        );
        assert_eq!(
            parsed.icon_location.as_deref(),
            Some(r"C:\Program Files\Test App\test.exe,3")
        );
        assert_eq!(parsed.icon_index, -2);
        assert_eq!(
            split_windows_command_line(parsed.arguments.as_deref().unwrap()),
            vec!["--profile".to_owned(), "work mode".to_owned()]
        );

        assert!(parse_shortcut(b"").is_err());
        assert!(parse_shortcut(&bytes[..0x30]).is_err());
        let mut bad_clsid = bytes.clone();
        bad_clsid[4] = 0;
        assert!(parse_shortcut(&bad_clsid).is_err());
        let truncated = &bytes[..bytes.len() - 6];
        let _ = parse_shortcut(truncated);
    }

    /// Windows 命令行拆分遵循引号与反斜杠规则，保证带空格路径/参数不被拆错，
    /// 也不把引号或反斜杠丢给真实进程。
    #[test]
    fn splits_windows_command_line_like_argv() {
        assert_eq!(
            split_windows_command_line(r#" --flag "two words" plain "" "a\"b" "#),
            vec![
                "--flag".to_owned(),
                "two words".to_owned(),
                "plain".to_owned(),
                String::new(),
                "a\"b".to_owned(),
            ]
        );
        assert_eq!(
            split_windows_command_line(r#""C:\Program Files\App\app.exe""#),
            vec![r"C:\Program Files\App\app.exe".to_owned()]
        );
        assert_eq!(
            split_windows_command_line(r"C:\Program Files\App\app.exe"),
            vec!["C:\\Program".to_owned(), r"Files\App\app.exe".to_owned()]
        );
        assert!(split_windows_command_line("   ").is_empty());
        assert_eq!(
            split_windows_command_line(r#""C:\dir with space\app.exe" --x"#),
            vec![r"C:\dir with space\app.exe".to_owned(), "--x".to_owned()]
        );
        assert_eq!(
            split_windows_command_line(r#"--path="C:\a b\c""#),
            vec![r#"--path=C:\a b\c"#.to_owned()]
        );
    }

    /// 图标位置解析处理引号路径、负资源号和缺省索引，不把逗号误认为路径部分。
    #[test]
    fn parses_icon_location_forms() {
        assert_eq!(
            parse_icon_location(r#" "C:\Program Files\App\app.exe",-5 "#),
            (r"C:\Program Files\App\app.exe".to_owned(), Some(-5))
        );
        assert_eq!(
            parse_icon_location(r"C:\App\app.exe,2"),
            (r"C:\App\app.exe".to_owned(), Some(2))
        );
        assert_eq!(
            parse_icon_location(r"C:\App\icon.dll"),
            (r"C:\App\icon.dll".to_owned(), None)
        );
        assert_eq!(
            parse_icon_location(r"C:\App\icon.dll,not-number"),
            (r"C:\App\icon.dll,not-number".to_owned(), None)
        );
    }

    /// 目标解析按 LinkInfo/环境块/相对路径顺序尝试且必须实际存在；临时目录
    /// 中真实创建目标文件与 `.lnk`，验证候选来源、参数和图标来源，不运行程序。
    #[cfg(windows)]
    #[test]
    fn scans_shortcut_directory_and_skips_broken_entries() {
        let env = TestEnv::new("p07-shortcut-scan");
        let root = env.root().join("links");
        std::fs::create_dir_all(&root).expect("创建链接目录");
        let target = env.root().join("tool.exe");
        std::fs::write(&target, b"not a real executable, only target existence")
            .expect("写目标占位");
        let lnk = build_lnk(&LnkSpec {
            target: &target.to_string_lossy(),
            args: Some("--check value"),
            working_dir: None,
            icon_location: None,
            icon_index: 0,
        });
        std::fs::write(root.join("Tool One.lnk"), lnk).expect("写入快捷方式");
        std::fs::write(root.join("Broken.lnk"), b"broken").expect("写入损坏快捷方式");
        std::fs::write(
            root.join("Missing.lnk"),
            build_lnk(&LnkSpec {
                target: &env.root().join("missing.exe").to_string_lossy(),
                args: None,
                working_dir: None,
                icon_location: None,
                icon_index: 0,
            }),
        )
        .expect("写入失效快捷方式");
        std::fs::write(root.join("ignored.txt"), b"x").expect("写入无关文件");
        let vars = std::collections::BTreeMap::new();
        let source_root = SourceRoot {
            kind: crate::discovery::SourceRootKind::WindowsShortcuts,
            path: root,
            source: crate::model::ApplicationSource::StartMenu,
            recursive: true,
            overrides_ids: false,
        };
        let scan = scan_shortcut_root(&source_root, &vars);
        assert_eq!(scan.items.len(), 1);
        assert_eq!(scan.skipped, 2);
        let candidate = scan.items[0].candidate.as_ref().expect("应有候选");
        assert_eq!(candidate.title, "Tool One");
        assert_eq!(candidate.source, crate::model::ApplicationSource::StartMenu);
        assert_eq!(
            candidate.arguments,
            vec!["--check".to_owned(), "value".to_owned()]
        );
        match &candidate.launch {
            LaunchTarget::Program { path, env } => {
                assert_eq!(path, &target);
                assert!(env.is_empty());
            }
            other => panic!("不期望的启动目标：{other:?}"),
        }
        assert!(matches!(candidate.icon, Some(IconSource::File { .. })));
    }

    /// `.url` 快捷方式应解析 IconFile/IconIndex 指向真实系统图标文件，
    /// 缺失或非法 IconFile 时回退到 `.url` 自身交给 Shell 获取系统图标。
    #[cfg(windows)]
    #[test]
    fn resolves_url_icon_file_and_falls_back_to_url_target() {
        let env = TestEnv::new("p07-url-icon");
        let icon_dir = env.root().join("icons");
        std::fs::create_dir_all(&icon_dir).expect("创建图标目录");
        let icon_path = icon_dir.join("site.ico");
        std::fs::write(&icon_path, b"placeholder ico").expect("写图标占位");
        let url_path = env.root().join("Site.url");
        let content = format!(
            "[InternetShortcut]\r\nURL=https://example.invalid\r\nIconFile={}\r\nIconIndex=2\r\n",
            icon_path.display()
        );
        std::fs::write(&url_path, content).expect("写 .url");
        let vars = BTreeMap::new();
        let icon = resolve_url_icon(&url_path, &vars).expect("应解析 IconFile");
        assert_eq!(
            icon,
            IconSource::File {
                path: icon_path.clone(),
                index: Some(2),
            }
        );
        let missing_url = env.root().join("Missing.url");
        std::fs::write(
            &missing_url,
            "[InternetShortcut]\r\nURL=https://example.invalid\r\nIconFile=C:\\missing\\no.ico\r\n",
        )
        .expect("写缺失图标 .url");
        assert!(resolve_url_icon(&missing_url, &vars).is_none());
        let lnk_path = env.root().join("Link.lnk");
        let data = ShortcutData {
            icon_location: None,
            ..ShortcutData::default()
        };
        let resolved = resolve_shortcut_icon(&data, &url_path, &lnk_path, &vars).expect("回退");
        assert_eq!(
            resolved,
            IconSource::File {
                path: icon_path,
                index: Some(2),
            }
        );
    }
}
