// @author kongweiguang

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;

use runba_contracts::ApplicationSource;
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows_sys::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_CommonPrograms, FOLDERID_Desktop,
    FOLDERID_Programs, FOLDERID_PublicDesktop, KF_FLAG_DEFAULT, SHGetKnownFolderItem,
    SHGetKnownFolderPath, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows_sys::core::{GUID, HRESULT, PWSTR};

use crate::model::{
    Candidate, IconSource, IndexPlatform, LaunchTarget, expand_windows_env, lookup_var_ci,
    normalize_absolute_path,
};

const APP_PATHS_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths";
/// Store 包注册表：只读获取 PackageRootFolder 以定位 AppxManifest 与图标资源。
const APP_MODEL_PACKAGES_SUBKEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
/// 系统“设置”打包应用的 AUMID：系统设置页复用它的真实包图标，不伪造资源。
const SETTINGS_PACKAGE_AUMID: &str =
    "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";
/// Settings 页面注册二进制大小上限，避免异常系统文件导致整次刷新读入过大内存。
const MAX_SETTINGS_CATALOG_BYTES: u64 = 32 * 1024 * 1024;
const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
const IID_IENUM_SHELL_ITEMS: GUID = GUID::from_u128(0x70629033_e363_4a28_a567_0db78006e6d7);

#[repr(C)]
struct IShellItemVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    bind_to_handler: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const GUID,
        *const GUID,
        *mut *mut c_void,
    ) -> HRESULT,
    get_parent: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    get_display_name: unsafe extern "system" fn(*mut c_void, i32, *mut PWSTR) -> HRESULT,
}

#[repr(C)]
struct IEnumShellItemsVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    next: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut u32) -> HRESULT,
}

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 读取 Shell 已知文件夹的实际重定向路径（开始菜单、桌面），让发现的来源
/// 跟随系统配置而不是硬编码用户目录；单个文件夹失败时返回空表项，由计划回退环境变量。
pub(crate) fn known_folders() -> BTreeMap<&'static str, PathBuf> {
    let mut result = BTreeMap::new();
    let items: [(&'static str, &GUID); 4] = [
        ("Programs", &FOLDERID_Programs),
        ("CommonPrograms", &FOLDERID_CommonPrograms),
        ("Desktop", &FOLDERID_Desktop),
        ("PublicDesktop", &FOLDERID_PublicDesktop),
    ];
    // SAFETY: GUID 常量为静态引用，SHGetKnownFolderPath 成功时返回需 CoTaskMemFree 的字符串。
    unsafe {
        for (name, folder_id) in items {
            let mut raw: PWSTR = ptr::null_mut();
            let hr = SHGetKnownFolderPath(
                folder_id as *const GUID,
                KF_FLAG_DEFAULT as u32,
                ptr::null_mut(),
                &mut raw,
            );
            if hr >= 0 && !raw.is_null() {
                let text = take_wide_string(raw);
                if !text.is_empty() {
                    result.insert(name, PathBuf::from(text));
                }
            }
        }
    }
    result
}

/// 读取并释放 COM 分配的 UTF-16 字符串；长度上限防止异常指针导致无限扫描，
/// 转换后立刻 `CoTaskMemFree`，保证每个成功分支都归还 Shell 分配的内存。
unsafe fn take_wide_string(raw: PWSTR) -> String {
    if raw.is_null() {
        return String::new();
    }
    let mut length = 0usize;
    // SAFETY: Shell 返回的字符串以 NUL 结尾；限制最大 32768 个 UTF-16 单元。
    unsafe {
        while length < 32_768 && *raw.add(length) != 0 {
            length += 1;
        }
        let slice = std::slice::from_raw_parts(raw, length);
        let text = String::from_utf16_lossy(slice);
        CoTaskMemFree(raw as *const c_void);
        text
    }
}

/// 读取注册表字符串值（REG_SZ/REG_EXPAND_SZ）：先查询长度再一次性读取，
/// 非字符串或空值返回 `None`；`value_name` 为空时读取默认值，不触碰其他值项。
unsafe fn read_registry_string(key: HKEY, value_name: Option<&str>) -> Option<String> {
    let name_wide = value_name.map(wide_null);
    let name_ptr = name_wide.as_ref().map_or(ptr::null(), |name| name.as_ptr());
    let mut value_type: REG_VALUE_TYPE = 0;
    let mut size: u32 = 0;
    // SAFETY: key 是已打开的有效句柄；name_ptr 指向以 NUL 结尾的值名或空指针。
    let status = unsafe {
        RegQueryValueExW(
            key,
            name_ptr,
            ptr::null(),
            &mut value_type,
            ptr::null_mut(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS
        || (value_type != REG_SZ && value_type != REG_EXPAND_SZ)
        || size == 0
        || size > 65_536
    {
        return None;
    }
    let mut buffer = vec![0u16; (size as usize + 1).div_ceil(2) + 1];
    let mut actual = size;
    // SAFETY: buffer 足够容纳 size 字节（向上取整为 u16 数量并留终止空位）。
    let status = unsafe {
        RegQueryValueExW(
            key,
            name_ptr,
            ptr::null(),
            &mut value_type,
            buffer.as_mut_ptr().cast::<u8>(),
            &mut actual,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let end = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

/// 读取注册表默认值字符串，供 App Paths 保持原有行为。
unsafe fn read_default_value(key: HKEY) -> Option<String> {
    // SAFETY: 调用方传入已打开的有效注册表句柄。
    unsafe { read_registry_string(key, None) }
}

/// 枚举单个 App Paths 注册表视图：每个子键默认值就是真实启动目标；只读查询，
/// 目标不存在的条目计入跳过，不写入日志或索引。
fn scan_app_paths_key(
    root: HKEY,
    view_flags: u32,
    vars: &BTreeMap<String, String>,
    candidates: &mut Vec<Candidate>,
    skipped: &mut usize,
) {
    let subkey = wide_null(APP_PATHS_SUBKEY);
    let mut key: HKEY = ptr::null_mut();
    // SAFETY: 子键名以 NUL 结尾，输出句柄仅在成功时有效并在此函数内关闭。
    let status =
        unsafe { RegOpenKeyExW(root, subkey.as_ptr(), 0, KEY_READ | view_flags, &mut key) };
    if status != ERROR_SUCCESS || key.is_null() {
        return;
    }
    let mut index = 0u32;
    loop {
        let mut name_buffer = [0u16; 256];
        let mut name_length = name_buffer.len() as u32;
        // SAFETY: name_buffer 容量以 u16 数量传入，不提供类名与时间输出。
        let status = unsafe {
            RegEnumKeyExW(
                key,
                index,
                name_buffer.as_mut_ptr(),
                &mut name_length,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status != ERROR_SUCCESS {
            break;
        }
        index += 1;
        let name = String::from_utf16_lossy(&name_buffer[..name_length as usize]);
        let mut child: HKEY = ptr::null_mut();
        let wide_name = wide_null(&name);
        // SAFETY: wide_name 以 NUL 结尾，child 成功打开后在本轮立即关闭。
        let open_status = unsafe {
            RegOpenKeyExW(
                key,
                wide_name.as_ptr(),
                0,
                KEY_READ | view_flags,
                &mut child,
            )
        };
        if open_status != ERROR_SUCCESS || child.is_null() {
            *skipped += 1;
            continue;
        }
        // SAFETY: child 为本轮打开的有效注册表句柄。
        let raw_value = unsafe { read_default_value(child) };
        // SAFETY: child 有效且仅在本轮使用，查询后立即关闭。
        unsafe {
            RegCloseKey(child);
        }
        let Some(raw_value) = raw_value else {
            *skipped += 1;
            continue;
        };
        let expanded = expand_windows_env(raw_value.trim().trim_matches('"'), vars);
        let Some(path) = normalize_absolute_path(&expanded, IndexPlatform::Windows) else {
            *skipped += 1;
            continue;
        };
        if !path.is_file() {
            *skipped += 1;
            continue;
        }
        let title = name
            .strip_suffix(".exe")
            .or_else(|| name.strip_suffix(".EXE"))
            .unwrap_or(&name);
        let icon = Some(IconSource::File {
            path: path.clone(),
            index: None,
        });
        candidates.push(Candidate {
            title: title.to_owned(),
            source: ApplicationSource::AppPaths,
            launch: LaunchTarget::Program {
                path,
                env: BTreeMap::new(),
            },
            arguments: Vec::new(),
            working_dir: None,
            icon,
        });
    }
    // SAFETY: key 由 RegOpenKeyExW 成功打开且不再使用。
    unsafe {
        RegCloseKey(key);
    }
}

/// 只读枚举用户与机器（32/64 位视图）App Paths 键，按真实可执行路径生成候选；
/// 同一目标可能被多个视图或多位宽重复登记，后续按稳定 ID 合并去重。
pub(crate) fn scan_app_paths(vars: &BTreeMap<String, String>) -> (Vec<Candidate>, usize) {
    let mut candidates = Vec::new();
    let mut skipped = 0usize;
    scan_app_paths_key(HKEY_CURRENT_USER, 0, vars, &mut candidates, &mut skipped);
    for flags in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
        scan_app_paths_key(
            HKEY_LOCAL_MACHINE,
            flags,
            vars,
            &mut candidates,
            &mut skipped,
        );
    }
    (candidates, skipped)
}

/// 从 PackageFullName 推导 PackageFamilyName：Appx 全名以首个 `_` 前的名称
/// 与最后一个 `_` 后的发布者 ID 组成 family，用于把 AppsFolder AUMID 映射到包目录。
fn package_family_from_full_name(full_name: &str) -> Option<String> {
    let first = full_name.find('_')?;
    let last = full_name.rfind('_')?;
    if last <= first {
        return None;
    }
    Some(format!(
        "{}_{}",
        &full_name[..first],
        &full_name[last + 1..]
    ))
}

/// 只读枚举 AppModel 包注册表，按 family 收集存在的 PackageRootFolder。
/// 同一 family 可能有多个版本/拆分包，保留多个候选供后续按清单匹配，不写系统。
fn package_roots_by_family() -> BTreeMap<String, Vec<PathBuf>> {
    let mut result: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let subkey = wide_null(APP_MODEL_PACKAGES_SUBKEY);
    let mut key: HKEY = ptr::null_mut();
    // SAFETY: 子键名以 NUL 结尾，输出句柄仅在成功时有效并在函数末尾关闭。
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key) };
    if status != ERROR_SUCCESS || key.is_null() {
        return result;
    }
    let mut index = 0u32;
    loop {
        let mut name_buffer = [0u16; 256];
        let mut name_length = name_buffer.len() as u32;
        // SAFETY: name_buffer 容量以 u16 数量传入，不提供类名与时间输出。
        let status = unsafe {
            RegEnumKeyExW(
                key,
                index,
                name_buffer.as_mut_ptr(),
                &mut name_length,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status != ERROR_SUCCESS {
            break;
        }
        index += 1;
        let full_name = String::from_utf16_lossy(&name_buffer[..name_length as usize]);
        let Some(family) = package_family_from_full_name(&full_name) else {
            continue;
        };
        let mut child: HKEY = ptr::null_mut();
        let wide_name = wide_null(&full_name);
        // SAFETY: wide_name 以 NUL 结尾；child 每轮成功打开后立即关闭。
        let open = unsafe { RegOpenKeyExW(key, wide_name.as_ptr(), 0, KEY_READ, &mut child) };
        if open != ERROR_SUCCESS || child.is_null() {
            continue;
        }
        // SAFETY: child 是本轮打开的有效注册表句柄。
        let root = unsafe { read_registry_string(child, Some("PackageRootFolder")) };
        // SAFETY: child 仅在本轮使用，查询后立即关闭。
        unsafe {
            RegCloseKey(child);
        }
        let Some(root) = root.map(PathBuf::from) else {
            continue;
        };
        if !root.is_dir() {
            continue;
        }
        let roots = result.entry(family).or_default();
        if !roots.iter().any(|existing| existing == &root) {
            roots.push(root);
        }
    }
    // SAFETY: key 由 RegOpenKeyExW 成功打开且不再使用。
    unsafe {
        RegCloseKey(key);
    }
    result
}

/// Store 清单中解析到的应用执行文件与图标路径（均为清单内相对路径）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct StoreAppIdentity {
    executable: Option<String>,
    logo: Option<String>,
}

/// 解析 XML 标签属性；只支持清单需要的双引号/单引号/无引号属性形式，
/// 不引入完整 XML 依赖，避免为读取系统应用图标扩大索引层依赖面。
fn parse_xml_attributes(tag: &str) -> Vec<(String, String)> {
    let bytes = tag.as_bytes();
    let mut attributes = Vec::new();
    let mut index = 0usize;
    while index < bytes.len()
        && bytes[index] != b' '
        && bytes[index] != b'\t'
        && bytes[index] != b'\r'
        && bytes[index] != b'\n'
        && bytes[index] != b'>'
        && bytes[index] != b'/'
    {
        index += 1;
    }
    loop {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b'/') {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] == b'>' {
            break;
        }
        let name_start = index;
        while index < bytes.len()
            && bytes[index] != b'='
            && !bytes[index].is_ascii_whitespace()
            && bytes[index] != b'>'
            && bytes[index] != b'/'
        {
            index += 1;
        }
        let name = tag[name_start..index].trim();
        if name.is_empty() {
            index += 1;
            continue;
        }
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b'=') {
            if bytes[index] == b'=' {
                index += 1;
                break;
            }
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let quote = bytes[index];
        let value = if quote == b'"' || quote == b'\'' {
            index += 1;
            let start = index;
            while index < bytes.len() && bytes[index] != quote {
                index += 1;
            }
            let value = tag[start..index].to_owned();
            if index < bytes.len() {
                index += 1;
            }
            value
        } else {
            let start = index;
            while index < bytes.len()
                && !bytes[index].is_ascii_whitespace()
                && bytes[index] != b'>'
                && bytes[index] != b'/'
            {
                index += 1;
            }
            tag[start..index].to_owned()
        };
        attributes.push((name.to_owned(), decode_xml_entities(&value)));
    }
    attributes
}

/// 解开清单属性中常见的 XML 实体，保证路径里的 `&` 等字符不被错误保留。
fn decode_xml_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// 从已解析属性中按大小写不敏感名称取值；空字符串视为缺省，避免后续解析空路径。
fn attribute_value(attributes: &[(String, String)], name: &str) -> Option<String> {
    attributes
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
        .filter(|value| !value.trim().is_empty())
}

/// 找到从 `<` 开始的标签结束位置（包含 `>`），跳过引号内字符以免误截断属性。
fn xml_tag_end(xml: &str, start: usize) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut index = start;
    let mut quote: Option<u8> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(active) if byte == active => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(index),
            None => {}
        }
        index += 1;
    }
    None
}

/// 从 Application 标签后的片段读取 VisualElements 的 Square44x44Logo（缺失时
/// 回退 Square150x150Logo/Logo），保留透明无底板的高分辨率 PNG 来源。
fn visual_logo_from_body(body: &str) -> Option<String> {
    let mut search = 0usize;
    while let Some(relative) = body[search..].find("VisualElements") {
        let position = search + relative;
        search = position + "VisualElements".len();
        let Some(tag_start) = body[..position].rfind('<') else {
            continue;
        };
        if body.as_bytes().get(tag_start + 1) == Some(&b'/') {
            continue;
        }
        let Some(tag_end) = xml_tag_end(body, tag_start) else {
            continue;
        };
        let attributes = parse_xml_attributes(&body[tag_start..=tag_end]);
        if let Some(logo) = attribute_value(&attributes, "Square44x44Logo")
            .or_else(|| attribute_value(&attributes, "Square150x150Logo"))
            .or_else(|| attribute_value(&attributes, "Logo"))
        {
            return Some(logo);
        }
    }
    None
}

/// 解析 AppxManifest 的 Application 列表，优先返回 Id 与 AUMID 应用部分一致者；
/// 包内只有一个应用时才允许回退，避免多应用包映射到错误图标。
fn parse_store_manifest(xml: &str, app_id: &str) -> Option<StoreAppIdentity> {
    let mut cursor = 0usize;
    let mut fallback: Option<StoreAppIdentity> = None;
    let mut application_count = 0usize;
    while let Some(relative) = xml[cursor..].find("<Application") {
        let start = cursor + relative;
        let after = xml
            .as_bytes()
            .get(start + "<Application".len())
            .copied()
            .unwrap_or(b'>');
        if !(after.is_ascii_whitespace() || after == b'>' || after == b'/') {
            cursor = start + "<Application".len();
            continue;
        }
        let Some(tag_end) = xml_tag_end(xml, start) else {
            break;
        };
        application_count += 1;
        let attributes = parse_xml_attributes(&xml[start..=tag_end]);
        let id = attribute_value(&attributes, "Id");
        let executable = attribute_value(&attributes, "Executable");
        let body_start = tag_end + 1;
        let next_application = xml[body_start..]
            .find("<Application")
            .map(|offset| body_start + offset)
            .unwrap_or(xml.len());
        let close_application = xml[body_start..]
            .find("</Application")
            .map(|offset| body_start + offset)
            .unwrap_or(next_application);
        let body_end = next_application.min(close_application).max(body_start);
        let logo = visual_logo_from_body(&xml[body_start..body_end]);
        let identity = StoreAppIdentity { executable, logo };
        if id
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(app_id))
        {
            return Some(identity);
        }
        if fallback.is_none() {
            fallback = Some(identity);
        }
        cursor = tag_end + 1;
    }
    if application_count == 1 {
        fallback
    } else {
        None
    }
}

/// 把清单相对路径安全地拼到包根目录，拒绝绝对路径与 `..` 目录穿越。
fn resolve_package_relative(root: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with(['\\', '/']) || trimmed.contains(':') {
        return None;
    }
    let normalized = trimmed.replace('/', "\\");
    let mut path = root.to_path_buf();
    for segment in normalized.split('\\') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return None;
        }
        path.push(segment);
    }
    Some(path)
}

/// 根据清单 Logo 基名搜索同目录的目标尺寸/缩放变体，优先 256px 且 unplated
/// 透明版本；找不到时返回 None 由调用方改用清单 Executable 的 PE 图标。
fn resolve_store_logo_variant(root: &Path, logo: &str) -> Option<PathBuf> {
    let base = resolve_package_relative(root, logo)?;
    let parent = base.parent()?;
    let stem = base.file_stem()?.to_str()?.to_ascii_lowercase();
    let base_is_png = base
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("png"));
    let mut best: Option<((u32, u8, u8), PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten().take(4096) {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            let (pixel_size, unplated, is_target) = if lower == format!("{stem}.png") {
                (44u32, 0u8, 0u8)
            } else {
                let Some(rest) = lower
                    .strip_prefix(&format!("{stem}."))
                    .and_then(|rest| rest.strip_suffix(".png"))
                else {
                    continue;
                };
                if let Some(after) = rest.strip_prefix("targetsize-") {
                    let digits_end = after
                        .find(|ch: char| !ch.is_ascii_digit())
                        .unwrap_or(after.len());
                    let Ok(size) = after[..digits_end].parse::<u32>() else {
                        continue;
                    };
                    let suffix = &after[digits_end..];
                    if !suffix.is_empty() && !suffix.starts_with("_altform-") {
                        continue;
                    }
                    (size, u8::from(suffix.contains("unplated")), 1u8)
                } else if let Some(after) = rest.strip_prefix("scale-") {
                    let Ok(scale) = after.parse::<u32>() else {
                        continue;
                    };
                    (44u32.saturating_mul(scale) / 100, 0u8, 0u8)
                } else {
                    continue;
                }
            };
            let score = (pixel_size, unplated, is_target);
            let path = entry.path();
            if path.is_file() && best.as_ref().is_none_or(|(current, _)| score > *current) {
                best = Some((score, path));
            }
        }
    }
    best.map(|(_, path)| path)
        .or_else(|| (base_is_png && base.is_file()).then_some(base))
}

/// 将 AUMID 映射到 Store 包中的真实 PNG 图标或清单 Executable，供延迟图标
/// 缓存按普通文件路径读取，不修改冻结的应用模型与快照格式。
fn resolve_store_icon(
    aumid: &str,
    packages: &BTreeMap<String, Vec<PathBuf>>,
) -> Option<IconSource> {
    let (family, app_id) = aumid.split_once('!')?;
    let roots = packages.get(family)?;
    for root in roots {
        let manifest_path = root.join("AppxManifest.xml");
        let Ok(metadata) = fs::metadata(&manifest_path) else {
            continue;
        };
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 4 * 1024 * 1024 {
            continue;
        }
        let Ok(xml) = fs::read_to_string(&manifest_path) else {
            continue;
        };
        let xml = xml.trim_start_matches('\u{feff}');
        let Some(identity) = parse_store_manifest(xml, app_id) else {
            continue;
        };
        if let Some(logo) = identity.logo.as_deref()
            && let Some(path) = resolve_store_logo_variant(root, logo)
        {
            return Some(IconSource::File { path, index: None });
        }
        if let Some(executable) = identity.executable.as_deref()
            && let Some(path) = resolve_package_relative(root, executable)
            && path.is_file()
        {
            return Some(IconSource::File { path, index: None });
        }
    }
    None
}

unsafe fn release_com(object: *mut c_void) {
    if object.is_null() {
        return;
    }
    // SAFETY: object 是有效 COM 接口指针，其首字段为 vtable 指针，Release 位于第 3 槽。
    unsafe {
        let vtable = *(object as *const *const *const c_void);
        let release: unsafe extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(*vtable.add(2));
        let _ = release(object);
    }
}

/// 判断 AppsFolder 的 AUMID 是否是 Windows 自带命名空间入口（如控制面板、
/// 运行、文件资源管理器）：这类项不含 `!`，但解析名是稳定的 `Microsoft.Windows.*`
/// 标识且不含路径分隔符；桌面应用或自动生成的快捷方式镜像不满足前缀规则，
/// 继续跳过以避免与开始菜单重复。
fn is_windows_shell_namespace_aumid(aumid: &str) -> bool {
    aumid.starts_with("Microsoft.Windows.")
        && !aumid.contains('!')
        && !aumid.contains('\\')
        && !aumid.contains('/')
        && aumid.len() <= 256
        && !aumid.chars().any(char::is_control)
}

/// 通过 Shell `AppsFolder` 只读枚举 Store/打包应用：保留带 `!` 的包应用
/// 模型 ID（AUMID）与少量真实 Windows 命名空间入口（控制面板等），跳过桌面
/// 程序与自动生成的重复项；显示名和 AUMID 都来自 Shell 自身，不读取用户包数据目录。
fn enumerate_store_apps() -> (Vec<Candidate>, usize) {
    let mut candidates = Vec::new();
    let mut skipped = 0usize;
    let package_roots = package_roots_by_family();
    // SAFETY: CoInitializeEx 允许在已有其他并发模型线程上返回失败；只有返回
    // S_OK/S_FALSE 时才配对调用 CoUninitialize，Shell 对象在 inner 中释放。
    unsafe {
        let init = CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let should_uninitialize = init >= 0;
        let mut item: *mut c_void = ptr::null_mut();
        let hr = SHGetKnownFolderItem(
            &FOLDERID_AppsFolder as *const GUID,
            KF_FLAG_DEFAULT,
            ptr::null_mut::<c_void>() as HANDLE,
            &IID_ISHELL_ITEM as *const GUID,
            &mut item,
        );
        if hr >= 0 && !item.is_null() {
            let vtable = *(item as *const *const IShellItemVtbl);
            let mut enumerator: *mut c_void = ptr::null_mut();
            let bind_hr = ((*vtable).bind_to_handler)(
                item,
                ptr::null_mut(),
                &BHID_EnumItems as *const GUID,
                &IID_IENUM_SHELL_ITEMS as *const GUID,
                &mut enumerator,
            );
            if bind_hr >= 0 && !enumerator.is_null() {
                let enum_vtable = *(enumerator as *const *const IEnumShellItemsVtbl);
                loop {
                    let mut child: *mut c_void = ptr::null_mut();
                    let mut fetched = 0u32;
                    let next_hr = ((*enum_vtable).next)(enumerator, 1, &mut child, &mut fetched);
                    if next_hr < 0 || fetched == 0 || child.is_null() {
                        break;
                    }
                    let child_vtable = *(child as *const *const IShellItemVtbl);
                    let mut display: PWSTR = ptr::null_mut();
                    let title = if ((*child_vtable).get_display_name)(
                        child,
                        SIGDN_NORMALDISPLAY,
                        &mut display,
                    ) >= 0
                    {
                        take_wide_string(display)
                    } else {
                        String::new()
                    };
                    let mut parsing: PWSTR = ptr::null_mut();
                    let parsing_name = if ((*child_vtable).get_display_name)(
                        child,
                        SIGDN_PARENTRELATIVEPARSING,
                        &mut parsing,
                    ) >= 0
                    {
                        take_wide_string(parsing)
                    } else {
                        String::new()
                    };
                    release_com(child);
                    let aumid = parsing_name
                        .strip_prefix("shell:AppsFolder\\")
                        .unwrap_or(&parsing_name);
                    if title.trim().is_empty()
                        || !(aumid.contains('!') || is_windows_shell_namespace_aumid(aumid))
                        || aumid.len() > 256
                        || aumid.contains('\\')
                        || aumid.chars().any(char::is_control)
                    {
                        skipped += 1;
                        continue;
                    }
                    let icon = resolve_store_icon(aumid, &package_roots);
                    candidates.push(Candidate {
                        title,
                        source: ApplicationSource::Store,
                        launch: LaunchTarget::WindowsStore {
                            app_user_model_id: aumid.to_owned(),
                        },
                        arguments: Vec::new(),
                        working_dir: None,
                        icon,
                    });
                }
                release_com(enumerator);
            }
            release_com(item);
        }
        if should_uninitialize {
            CoUninitialize();
        }
    }
    (candidates, skipped)
}

/// 只读枚举 Store 应用；COM 初始化失败或 Shell 不可用时返回空补充来源，
/// 不阻塞开始菜单/App Paths 等基础来源工作。
pub(crate) fn scan_store_apps() -> (Vec<Candidate>, usize) {
    enumerate_store_apps()
}

/// 将 Settings 安装二进制按 UTF-16LE 解码为只读文本，供白名单 URI 精确核对；
/// 二进制内字符串是 UTF-16LE 编码，奇数尾字节按不可用处理，不构造可执行数据。
fn decode_settings_catalog(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    String::from_utf16_lossy(&units)
}

/// 从本机 `%SystemRoot%\ImmersiveControlPanel\SystemSettings.dll` 读取页面
/// 注册文本；文件缺失、越界或不可读时返回 `None`，调用方不加入任何设置入口。
fn settings_catalog_from_vars(vars: &BTreeMap<String, String>) -> Option<String> {
    let root = lookup_var_ci(vars, "SYSTEMROOT").or_else(|| lookup_var_ci(vars, "WINDIR"))?;
    let path = PathBuf::from(root)
        .join("ImmersiveControlPanel")
        .join("SystemSettings.dll");
    let metadata = fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SETTINGS_CATALOG_BYTES {
        return None;
    }
    let bytes = fs::read(&path).ok()?;
    Some(decode_settings_catalog(&bytes))
}

/// 只读确认 `ms-settings` 协议确实注册到本机 Settings 应用 AUMID；注册表
/// 缺失、值不匹配或无法访问时按未注册处理，不生成可启动但会失败的入口。
fn is_settings_protocol_registered() -> bool {
    let subkey = wide_null(r"Software\Classes\ms-settings\Application");
    let mut key: HKEY = ptr::null_mut();
    // SAFETY: subkey 以 NUL 结尾；key 仅在成功打开后读取一次并立即关闭。
    let status =
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut key) };
    if status != ERROR_SUCCESS || key.is_null() {
        return false;
    }
    // SAFETY: key 是本函数打开的有效注册表句柄。
    let aumid = unsafe { read_registry_string(key, Some("AppUserModelId")) };
    // SAFETY: key 不再使用，立即关闭。
    unsafe {
        RegCloseKey(key);
    }
    aumid.is_some_and(|value| value.eq_ignore_ascii_case(SETTINGS_PACKAGE_AUMID))
}

/// 只读生成本机已注册的 Windows 设置页候选：协议必须注册到 Settings 应用，
/// 白名单 URI 必须在本机 Settings 注册二进制中完整出现；所有页面复用
/// Settings 包的真实图标。本函数只读文件和注册表，不启动任何设置界面。
pub(crate) fn scan_settings_pages(vars: &BTreeMap<String, String>) -> (Vec<Candidate>, usize) {
    if !is_settings_protocol_registered() {
        return (
            Vec::new(),
            crate::windows_settings::WindowsSettingsPage::ALL.len(),
        );
    }
    let Some(catalog) = settings_catalog_from_vars(vars) else {
        return (
            Vec::new(),
            crate::windows_settings::WindowsSettingsPage::ALL.len(),
        );
    };
    let package_roots = package_roots_by_family();
    let icon = resolve_store_icon(SETTINGS_PACKAGE_AUMID, &package_roots);
    crate::windows_settings::candidates_for_catalog(&catalog, icon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestEnv;

    /// PackageFullName 到 PackageFamilyName 的推导必须覆盖普通包与带点/多下划线名称，
    /// 避免 Store 图标映射因 family 不匹配全部落空。
    #[test]
    fn derives_package_family_from_full_names() {
        assert_eq!(
            package_family_from_full_name("Claude_6.28899.6.0_x64__pzs8sxrjxfjjc").as_deref(),
            Some("Claude_pzs8sxrjxfjjc")
        );
        assert_eq!(
            package_family_from_full_name("ruankaodaren.com-5E6F4D4F_1.0.0.0_x64__r381rbbb0krvc")
                .as_deref(),
            Some("ruankaodaren.com-5E6F4D4F_r381rbbb0krvc")
        );
        assert!(package_family_from_full_name("no-underscore").is_none());
    }

    /// 清单解析按 Application Id 匹配对应 Logo/Executable，能处理单双引号与实体；
    /// 多应用包找不到对应 Id 时不得误用其他应用的图标。
    #[test]
    fn parses_manifest_application_identity() {
        let xml = r#"<Package><Applications>
            <Application Id="App" Executable="app\Camera.exe">
                <uap:VisualElements DisplayName="Camera" Square44x44Logo="Assets\CameraAppList.png" Square150x150Logo="Assets\Tile.png" />
            </Application>
            <Application Id="Other" Executable='other.exe'>
                <uap:VisualElements DisplayName='Other' Square44x44Logo='Assets/other.png' />
            </Application>
        </Applications></Package>"#;
        let first = parse_store_manifest(xml, "App").expect("匹配 App");
        assert_eq!(first.executable.as_deref(), Some("app\\Camera.exe"));
        assert_eq!(first.logo.as_deref(), Some("Assets\\CameraAppList.png"));
        let second = parse_store_manifest(xml, "Other").expect("匹配 Other");
        assert_eq!(second.logo.as_deref(), Some("Assets/other.png"));
        assert!(parse_store_manifest(xml, "Missing").is_none());
        let single = r#"<Package><Applications><Application Id="Solo" Executable="solo.exe"><VisualElements Logo="logo.png" /></Application></Applications></Package>"#;
        assert_eq!(
            parse_store_manifest(single, "SoloOrUnknown").and_then(|item| item.logo),
            Some("logo.png".to_owned())
        );
    }

    /// Logo 变体选择优先最大尺寸的 unplated PNG（透明无底板），再选普通目标尺寸，
    /// 不把较小 scale 图误当成最佳分辨率。
    #[test]
    fn selects_best_store_logo_variant() {
        let env = TestEnv::new("p07-store-logo");
        let root = env.root();
        let assets = root.join("Assets");
        fs::create_dir_all(&assets).expect("创建资源目录");
        for name in [
            "CameraAppList.png",
            "CameraAppList.scale-200.png",
            "CameraAppList.targetsize-64.png",
            "CameraAppList.targetsize-256.png",
        ] {
            fs::write(assets.join(name), b"png-placeholder").expect("写图标占位");
        }
        // 基础清单 PNG 存在时仍要比较同目录更高清变体，不能提前返回 44px 基图。
        let chosen =
            resolve_store_logo_variant(root, "Assets\\CameraAppList.png").expect("应找到变体");
        assert_eq!(
            chosen.file_name().and_then(|v| v.to_str()),
            Some("CameraAppList.targetsize-256.png")
        );
        let unplated = assets.join("CameraAppList.targetsize-256_altform-unplated.png");
        fs::write(&unplated, b"png-unplated").expect("写 unplated 占位");
        let chosen = resolve_store_logo_variant(root, "Assets\\CameraAppList.png")
            .expect("应找到 unplated 变体");
        assert_eq!(chosen, unplated);
        let only_base = root.join("OnlyBase");
        fs::create_dir_all(&only_base).expect("创建仅基图目录");
        fs::write(only_base.join("Base.png"), b"base").expect("写基图");
        assert_eq!(
            resolve_store_logo_variant(root, "OnlyBase\\Base.png"),
            Some(only_base.join("Base.png"))
        );
        assert!(resolve_store_logo_variant(root, "..\\escape.png").is_none());
    }

    /// Windows 命名空间入口只接受 `Microsoft.Windows.*` 且不含 `!` 或路径分隔符；
    /// 自动生成的快捷方式镜像、文件路径和普通 AppID 都不得被误收为 Store 条目。
    #[test]
    fn recognizes_windows_shell_namespace_aumids() {
        assert!(is_windows_shell_namespace_aumid(
            "Microsoft.Windows.ControlPanel"
        ));
        assert!(is_windows_shell_namespace_aumid(
            "Microsoft.Windows.Shell.RunDialog"
        ));
        assert!(!is_windows_shell_namespace_aumid(
            "Microsoft.AutoGenerated.{5FD21F2E-64C7-8F20-F9FB-2514D0A0A64B}"
        ));
        assert!(!is_windows_shell_namespace_aumid(
            "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\cmd.exe"
        ));
        assert!(!is_windows_shell_namespace_aumid(
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        ));
        assert!(!is_windows_shell_namespace_aumid(
            "electron.app.Antigravity"
        ));
    }

    /// UTF-16LE 页面注册字节解码后能被白名单精确识别；奇数尾字节与损坏
    /// 文本不会 panic，也不会伪造出未出现的页面。
    #[test]
    fn decodes_utf16_settings_catalog_and_matches_whitelist() {
        let text = "SettingsPageNetworkWiFi\0ms-settings:network-wifi\0";
        let mut bytes = Vec::new();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.push(0x7f);
        let catalog = decode_settings_catalog(&bytes);
        assert!(crate::windows_settings::contains_registered_uri(
            &catalog,
            "ms-settings:network-wifi"
        ));
        assert!(!crate::windows_settings::contains_registered_uri(
            &catalog,
            "ms-settings:network-ethernet"
        ));
    }

    /// 只读探测本机 Settings 页面白名单与真实图标复用；不启动设置界面，
    /// 不输出绝对路径。手动 --ignored 执行。
    #[cfg(windows)]
    #[test]
    #[ignore = "只读探测真实 Windows 系统设置页面与图标；手动 --ignored 运行"]
    fn windows_real_settings_pages_probe() {
        let mut vars = BTreeMap::new();
        if let Some(root) = std::env::var_os("SystemRoot") {
            vars.insert("SYSTEMROOT".to_owned(), root.to_string_lossy().into_owned());
        }
        let (items, unregistered) = scan_settings_pages(&vars);
        let titles: Vec<&str> = items.iter().map(|item| item.title.as_str()).collect();
        println!(
            "settings_pages={} unregistered={} titles={titles:?}",
            items.len(),
            unregistered
        );
        for expected in [
            "无线网络",
            "网线网络",
            "开机启动",
            "可选功能",
            "开发者设置",
            "开始菜单设置",
            "麦克风权限",
        ] {
            assert!(titles.contains(&expected), "缺少本机已注册页面：{expected}");
        }
        let roots = package_roots_by_family();
        let settings_icon = resolve_store_icon(SETTINGS_PACKAGE_AUMID, &roots);
        assert!(
            matches!(&settings_icon, Some(IconSource::File { path, .. }) if path.is_file()),
            "系统设置包应解析到真实 Logo 文件"
        );
        for item in &items {
            assert_eq!(item.icon, settings_icon, "所有设置页复用系统设置真实图标");
            assert_eq!(item.source, ApplicationSource::StartMenu);
            assert!(item.arguments.is_empty());
            assert!(item.working_dir.is_none());
            assert!(matches!(item.launch, LaunchTarget::WindowsSettings { .. }));
        }
        // 不在本机注册二进制中的页面不得出现（例如旧版 assist 页面）。
        assert!(!titles.contains(&"快捷助手"));
    }

    /// 只读探测当前机器 Store 条目图标解析率，不输出任何应用名或路径；
    /// 手动 --ignored 执行，用于确认真实 AppsFolder 与清单映射可用。带 `!` 的
    /// 打包应用必须全部解析到自身图标；命名空间入口没有包清单图标来源，允许为空。
    #[cfg(windows)]
    #[test]
    #[ignore = "只读探测真实 Windows Store 应用图标解析；手动 --ignored 运行"]
    fn windows_real_store_icons_probe() {
        let (items, _) = scan_store_apps();
        let packaged = items
            .iter()
            .filter(|item| {
                matches!(
                    &item.launch,
                    LaunchTarget::WindowsStore { app_user_model_id }
                        if app_user_model_id.contains('!')
                )
            })
            .count();
        let resolved = items
            .iter()
            .filter(|item| {
                matches!(item.icon.as_ref(), Some(IconSource::File { path, .. }) if path.is_file())
            })
            .count();
        println!(
            "store_total={} packaged={} store_icon_resolved={}",
            items.len(),
            packaged,
            resolved
        );
        assert!(!items.is_empty());
        assert!(packaged > 0, "真实机器应存在带包清单的 Store 应用");
        assert_eq!(
            resolved, packaged,
            "所有带 `!` 的真实 Store 条目都应解析到自身图标文件"
        );
        assert!(items.len() >= packaged);
    }
}
