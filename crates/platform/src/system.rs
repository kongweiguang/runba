// @author kongweiguang

//! 桌面宿主需要的系统信息与开机启动适配。
//!
//! P21 设置只保存用户意图，真实系统项必须由宿主在主线程应用后回读；本模块把
//! Windows 注册表操作集中到平台层，避免桌面 UI 直接操作注册表或跨平台分散
//! `cfg` 判断。所有函数都是显式调用才产生系统 I/O，构造时不会探测或修改系统。

/// 系统界面语言（BCP-47 风格）；无法探测时返回中文默认值，供设置页解析跟随系统。
pub fn system_locale() -> String {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
        const LOCALE_NAME_MAX_LENGTH: usize = 85;
        let mut buffer = [0u16; LOCALE_NAME_MAX_LENGTH];
        // SAFETY: 缓冲区长度与 Win32 常量一致，函数写入不超过该长度并保证 NUL 结尾。
        let length = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), buffer.len() as i32) };
        if length > 1 {
            let end = (length as usize - 1).min(buffer.len());
            return String::from_utf16_lossy(&buffer[..end]);
        }
        "zh-CN".to_owned()
    }
    #[cfg(not(windows))]
    {
        std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LC_MESSAGES"))
            .or_else(|_| std::env::var("LANG"))
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|value| value.replace('_', "-"))
            .unwrap_or_else(|| "zh-CN".to_owned())
    }
}

/// 读取系统是否偏好深色应用主题；读取失败或键缺失时回退亮色，避免误把系统键
/// 当成用户已显式选择暗色。
pub fn system_prefers_dark() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW,
        };
        let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let value: Vec<u16> = "AppsUseLightTheme"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut data: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: 注册表键名均以 NUL 结尾，输出缓冲区大小与 u32 匹配。
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                &mut data as *mut u32 as *mut std::ffi::c_void,
                &mut size,
            )
        };
        status == 0 && data == 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 读取系统是否要求减弱动效；查询失败时默认允许动效，避免异常环境误关所有过渡。
pub fn system_reduced_motion() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW;
        const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
        let mut enabled: i32 = 1;
        // SAFETY: pvParam 指向 BOOL 大小的可写缓冲区，符合 SPI_GETCLIENTAREAANIMATION 约定。
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                &mut enabled as *mut i32 as *mut std::ffi::c_void,
                0,
            )
        };
        ok != 0 && enabled == 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Windows 开机启动使用的注册表值名；固定值便于重复写入与撤销保持同一项。
pub const STARTUP_ENTRY_NAME: &str = "Runba";

/// 查询当前用户登录项是否已配置 Runba；不触碰真实配置文件，仅读取当前用户注册表。
pub fn is_start_on_boot() -> Result<bool, String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
        };
        let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let mut key = std::ptr::null_mut();
        // SAFETY: subkey 以 NUL 结尾，key 输出句柄在成功后由本函数关闭。
        let status =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key) };
        if status != 0 {
            // 键不存在等价于未设置开机启动，其他读取失败同样按未启用报告但保留原因。
            return Ok(false);
        }
        let name = wide(STARTUP_ENTRY_NAME);
        let mut kind: u32 = 0;
        let mut length: u32 = 0;
        // SAFETY: 第一次查询只取所需缓冲区大小，传入空数据指针是 Win32 允许的用法。
        let status = unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                std::ptr::null_mut(),
                &mut length,
            )
        };
        // SAFETY: key 由 RegOpenKeyExW 返回，统一关闭避免句柄泄漏。
        unsafe { RegCloseKey(key) };
        Ok(status == 0 && length > 0)
    }
    #[cfg(not(windows))]
    {
        Err("当前平台尚未接入开机启动查询".to_owned())
    }
}

/// 设置或移除当前用户登录项；仅在用户显式操作设置页时调用。
///
/// `executable` 为当前可执行文件绝对路径；写入时使用带引号路径，避免用户名含空格
/// 时被系统命令解析拆开。函数返回写入后回读的真实状态，调用方据此校验是否生效。
pub fn set_start_on_boot(executable: &std::path::Path, enabled: bool) -> Result<bool, String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
            RegSetValueExW,
        };
        if enabled && !executable.is_absolute() {
            return Err("无法为相对可执行路径注册开机启动".to_owned());
        }
        let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let mut key = std::ptr::null_mut();
        // SAFETY: subkey 以 NUL 结尾，输出句柄成功后由本函数关闭。
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut key,
            )
        };
        if status != 0 {
            return Err(format!("无法打开当前用户开机启动配置（错误码 {status}）"));
        }
        let name = wide(STARTUP_ENTRY_NAME);
        if enabled {
            let command = format!("\"{}\" start --hidden", executable.display());
            let data: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = data.len() * std::mem::size_of::<u16>();
            // SAFETY: data 为以 NUL 结尾的 UTF-16 缓冲区，长度与字节数一致。
            let write = unsafe {
                RegSetValueExW(
                    key,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr() as *const u8,
                    bytes as u32,
                )
            };
            // SAFETY: 关闭本次打开的注册表键。
            unsafe { RegCloseKey(key) };
            if write != 0 {
                return Err(format!("写入开机启动配置失败（错误码 {write}）"));
            }
        } else {
            // SAFETY: 名称以 NUL 结尾；值不存在时返回非零但目标状态已经满足。
            let delete = unsafe { RegDeleteValueW(key, name.as_ptr()) };
            // SAFETY: 关闭本次打开的注册表键。
            unsafe { RegCloseKey(key) };
            if delete != 0 && delete != 2 {
                return Err(format!("移除开机启动配置失败（错误码 {delete}）"));
            }
        }
        is_start_on_boot()
    }
    #[cfg(not(windows))]
    {
        let _ = (executable, enabled);
        Err("当前平台尚未接入开机启动设置".to_owned())
    }
}

/// 将字符串转为 Win32 API 需要的 UTF-16 NUL 结尾缓冲区；集中封装避免重复样板。
#[cfg(windows)]
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 登录项名称必须稳定，避免升级版本后残留旧项或重复项。
    #[test]
    fn startup_entry_name_is_stable() {
        assert_eq!(STARTUP_ENTRY_NAME, "Runba");
    }

    /// 相对可执行路径必须在接触注册表前被拒绝，防止写入无效登录命令。
    #[test]
    fn startup_rejects_relative_executable_before_system_write() {
        let error = set_start_on_boot(std::path::Path::new("relative\\runba.exe"), true)
            .expect_err("相对路径必须被拒绝");
        #[cfg(windows)]
        assert!(error.contains("相对"));
        #[cfg(not(windows))]
        let _ = error;
    }
}
