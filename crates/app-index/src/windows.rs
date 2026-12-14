// @author kongweiguang

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::PathBuf;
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
    Candidate, IconSource, IndexPlatform, LaunchTarget, expand_windows_env, normalize_absolute_path,
};

const APP_PATHS_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths";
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

/// 读取注册表默认值字符串（REG_SZ/REG_EXPAND_SZ）：先查询长度再一次性读取，
/// 非字符串或空值返回 `None`，不读取/记录其他值项。
unsafe fn read_default_value(key: HKEY) -> Option<String> {
    let mut value_type: REG_VALUE_TYPE = 0;
    let mut size: u32 = 0;
    // SAFETY: key 是已打开的有效句柄；默认值名传空指针，先查所需字节数。
    let status = unsafe {
        RegQueryValueExW(
            key,
            ptr::null(),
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
            ptr::null(),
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

/// 通过 Shell `AppsFolder` 只读枚举 Store/打包应用：保留带 `!` 的包应用
/// 模型 ID（AUMID），跳过桌面程序以避免与开始菜单/App Paths 重复；显示名和
/// AUMID 都来自 Shell 自身，不读取用户包数据目录。
fn enumerate_store_apps() -> (Vec<Candidate>, usize) {
    let mut candidates = Vec::new();
    let mut skipped = 0usize;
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
                        || !aumid.contains('!')
                        || aumid.len() > 256
                        || aumid.contains('\\')
                        || aumid.chars().any(char::is_control)
                    {
                        skipped += 1;
                        continue;
                    }
                    candidates.push(Candidate {
                        title,
                        source: ApplicationSource::Store,
                        launch: LaunchTarget::WindowsStore {
                            app_user_model_id: aumid.to_owned(),
                        },
                        arguments: Vec::new(),
                        working_dir: None,
                        icon: None,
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
