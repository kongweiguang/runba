// @author kongweiguang

//! 桌面宿主需要的系统信息与开机启动适配。
//!
//! P21 设置只保存用户意图，真实系统项必须由宿主在主线程应用后回读；本模块把
//! Windows 注册表操作集中到平台层，避免桌面 UI 直接操作注册表或跨平台分散
//! `cfg` 判断。Unix 上主题/动效读取桌面配置与原生接口，自启使用 XDG Autostart
//! 或 LaunchAgent 文件；所有写操作仅在用户显式保存设置时触发，并保持旧配置或
//! 返回可操作的权限替代说明。所有函数都是显式调用才产生系统 I/O，构造时不会
//! 探测或修改系统。

use std::path::Path;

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
    #[cfg(unix)]
    {
        unix::prefers_dark_from_process()
    }
    #[cfg(not(any(windows, unix)))]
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
    #[cfg(unix)]
    {
        unix::reduced_motion_from_process()
    }
    #[cfg(not(any(windows, unix)))]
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
    #[cfg(unix)]
    {
        unix::is_start_on_boot_from_process()
    }
    #[cfg(not(any(windows, unix)))]
    {
        Err("当前平台尚未接入开机启动查询".to_owned())
    }
}

/// 设置或移除当前用户登录项；仅在用户显式操作设置页时调用。
///
/// `executable` 为当前可执行文件绝对路径；写入时使用带引号路径，避免用户名含空格
/// 时被系统命令解析拆开。函数返回写入后回读的真实状态，调用方据此校验是否生效。
pub fn set_start_on_boot(executable: &Path, enabled: bool) -> Result<bool, String> {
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
    #[cfg(unix)]
    {
        unix::set_start_on_boot_from_process(executable, enabled)
    }
    #[cfg(not(any(windows, unix)))]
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

#[cfg(unix)]
mod unix {
    #[cfg(target_os = "linux")]
    use std::collections::BTreeMap;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    #[cfg(target_os = "linux")]
    use std::time::Duration;

    use super::STARTUP_ENTRY_NAME;

    /// Linux XDG Autostart 文件固定名；重复写入与卸载都操作同一路径。
    #[allow(dead_code)]
    const LINUX_AUTOSTART_FILE: &str = "runba.desktop";
    /// macOS LaunchAgent 固定 Label 与 plist 文件名，避免升级后残留多项。
    #[allow(dead_code)]
    const MACOS_LAUNCH_AGENT_LABEL: &str = "dev.runba.launcher";
    #[allow(dead_code)]
    const MACOS_LAUNCH_AGENT_FILE: &str = "dev.runba.launcher.plist";
    /// 自启文件内标记，回读时只把 Runba 管理的项认作已启用，避免误删用户自建文件。
    const MANAGED_AUTOSTART_MARKER: &str = "X-Runba-Autostart=true";
    const MACOS_MANAGED_COMMENT: &str = "Runba managed autostart";
    /// 测试与故障注入用的环境变量；只在显式设置时覆盖系统探测。
    const ENV_THEME: &str = "RUNBA_THEME";
    const ENV_REDUCED_MOTION: &str = "RUNBA_REDUCED_MOTION";
    /// 原子替换临时文件序号，避免同一进程并发写入时临时名冲突。
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    /// 系统探测输入快照：生产取进程环境，测试可注入 fake HOME 与环境，不触碰真实配置。
    #[cfg(target_os = "linux")]
    #[derive(Debug, Clone)]
    struct Probe {
        home: Option<PathBuf>,
        xdg_config_home: Option<PathBuf>,
        env: BTreeMap<String, String>,
        external: bool,
    }

    #[cfg(target_os = "linux")]
    impl Probe {
        /// 从当前进程环境构造探测快照；只在需要时才执行外部只读工具查询。
        fn from_process() -> Self {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
            let mut env = BTreeMap::new();
            for key in [
                "XDG_CURRENT_DESKTOP",
                "GTK_THEME",
                "KDE_FULL_SESSION",
                ENV_THEME,
                ENV_REDUCED_MOTION,
            ] {
                if let Ok(value) = std::env::var(key) {
                    env.insert(key.to_owned(), value);
                }
            }
            Self {
                home,
                xdg_config_home,
                env,
                external: true,
            }
        }

        /// 测试用时注入 fake HOME/XDG 与环境；关闭外部工具查询，保证测试完全隔离。
        #[cfg(test)]
        fn injected(
            home: Option<PathBuf>,
            xdg_config_home: Option<PathBuf>,
            env: &[(&str, &str)],
        ) -> Self {
            Self {
                home,
                xdg_config_home,
                env: env
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect(),
                external: false,
            }
        }

        /// 读取注入环境变量；不存在时返回 None，由后续配置来源继续解析。
        fn env(&self, key: &str) -> Option<&str> {
            self.env.get(key).map(String::as_str)
        }

        /// 解析 XDG 配置根；相对 XDG_CONFIG_HOME 按规范忽略，退回 `$HOME/.config`。
        fn config_home(&self) -> Option<PathBuf> {
            if let Some(xdg) = &self.xdg_config_home
                && xdg.is_absolute()
            {
                return Some(xdg.clone());
            }
            self.home.as_ref().map(|home| home.join(".config"))
        }
    }

    /// Unix 开机启动路径解析输入；注入结构便于测试使用临时 fake HOME。
    #[derive(Debug, Clone)]
    struct StartupPaths {
        home: Option<PathBuf>,
        xdg_config_home: Option<PathBuf>,
    }

    impl StartupPaths {
        /// 从进程环境读取 HOME/XDG_CONFIG_HOME；不创建目录也不读取配置文件。
        fn from_process() -> Self {
            Self {
                home: std::env::var_os("HOME").map(PathBuf::from),
                xdg_config_home: std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
            }
        }

        /// 测试用显式 fake HOME 路径。
        #[cfg(test)]
        fn injected(home: PathBuf) -> Self {
            Self {
                home: Some(home),
                xdg_config_home: None,
            }
        }

        /// 提取 XDG 配置目录；相对路径忽略，避免把相对路径解析到当前工作目录。
        #[cfg(target_os = "linux")]
        fn config_home(&self) -> Option<PathBuf> {
            if let Some(xdg) = &self.xdg_config_home
                && xdg.is_absolute()
            {
                return Some(xdg.clone());
            }
            self.home.as_ref().map(|home| home.join(".config"))
        }

        /// 计算当前平台的开机启动文件路径；缺少 HOME/XDG 配置目录时返回可读错误。
        fn entry_path(&self) -> Result<PathBuf, String> {
            #[cfg(target_os = "linux")]
            {
                let config = self.config_home().ok_or_else(|| {
                    "无法确定 Linux 开机启动目录（HOME/XDG_CONFIG_HOME 未设置）；可手动在 ~/.config/autostart/runba.desktop 创建启动项".to_owned()
                })?;
                Ok(config.join("autostart").join(LINUX_AUTOSTART_FILE))
            }
            #[cfg(target_os = "macos")]
            {
                let home = self.home.as_ref().ok_or_else(|| {
                    "无法确定 macOS LaunchAgents 目录（HOME 未设置）；可手动在 ~/Library/LaunchAgents/dev.runba.launcher.plist 创建启动项".to_owned()
                })?;
                Ok(home
                    .join("Library")
                    .join("LaunchAgents")
                    .join(MACOS_LAUNCH_AGENT_FILE))
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                let _ = (self.home.as_ref(), self.xdg_config_home.as_ref());
                Err("当前 Unix 目标尚未接入开机启动设置；可手动在桌面环境的启动应用中添加 runba start --hidden".to_owned())
            }
        }
    }

    /// 解析布尔文本；兼容大小写与 0/1、true/false、yes/no、on/off。
    fn parse_bool(text: &str) -> Option<bool> {
        match text.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        }
    }

    /// 解析环境变量 `RUNBA_THEME`：dark/1/true 视为深色，light/0/false 视为亮色。
    fn parse_theme_override(text: &str) -> Option<bool> {
        match text.trim().to_ascii_lowercase().as_str() {
            "dark" | "1" | "true" => Some(true),
            "light" | "0" | "false" => Some(false),
            _ => None,
        }
    }

    /// 去除 gsettings 输出外层单引号并 trim。
    #[cfg(target_os = "linux")]
    fn strip_quotes(text: &str) -> &str {
        text.trim().trim_matches('\'').trim_matches('"')
    }

    /// 解析 INI 风格配置中指定 section/key 的值；只做逐行轻量解析，不引入新依赖。
    #[cfg(target_os = "linux")]
    fn ini_value<'a>(content: &'a str, section: &str, key: &str) -> Option<&'a str> {
        let mut current = None;
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(inner) = line.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                current = Some(inner.trim());
                continue;
            }
            if current != Some(section) {
                continue;
            }
            if let Some((name, value)) = line.split_once('=')
                && name.trim() == key
            {
                return Some(value.trim());
            }
        }
        None
    }

    /// 从 GTK settings.ini 推导亮暗偏好；主题名含 dark 或 prefer-dark 为深色。
    #[cfg(target_os = "linux")]
    fn gtk_settings_dark(content: &str) -> Option<bool> {
        if let Some(theme) = ini_value(content, "Settings", "gtk-theme-name") {
            let lower = theme.to_ascii_lowercase();
            if lower.contains("dark") {
                return Some(true);
            }
        }
        if let Some(prefer) = ini_value(content, "Settings", "gtk-application-prefer-dark-theme")
            && let Some(flag) = parse_bool(prefer)
        {
            return Some(flag);
        }
        if let Some(theme) = ini_value(content, "Settings", "gtk-theme-name")
            && !theme.is_empty()
        {
            return Some(false);
        }
        None
    }

    /// 解析 KDE 颜色值 `r,g,b`（或空格分隔）并估计亮度；只用于没有明确 ColorScheme 时。
    #[cfg(target_os = "linux")]
    fn kde_background_dark(value: &str) -> Option<bool> {
        let parts: Vec<u32> = value
            .split([',', ' ', '\t'])
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse::<u32>().ok())
            .collect();
        if parts.len() < 3 {
            return None;
        }
        let average = (parts[0] + parts[1] + parts[2]) / 3;
        Some(average < 96)
    }

    /// 从 kdeglobals 推导亮暗偏好；ColorScheme 含 dark 或窗口背景较暗时为深色。
    #[cfg(target_os = "linux")]
    fn kde_dark(content: &str) -> Option<bool> {
        if let Some(scheme) = ini_value(content, "General", "ColorScheme") {
            let lower = scheme.to_ascii_lowercase();
            if lower.contains("dark") {
                return Some(true);
            }
            if !scheme.is_empty() {
                return Some(false);
            }
        }
        if let Some(background) = ini_value(content, "Colors:Window", "BackgroundNormal")
            && let Some(dark) = kde_background_dark(background)
        {
            return Some(dark);
        }
        None
    }

    /// 判断当前桌面是否为 KDE；KDE 主题/动效优先读 kdeglobals，不调用 GNOME gsettings。
    #[cfg(target_os = "linux")]
    fn is_kde(probe: &Probe) -> bool {
        probe
            .env("XDG_CURRENT_DESKTOP")
            .is_some_and(|value| value.to_ascii_lowercase().contains("kde"))
            || probe
                .env("KDE_FULL_SESSION")
                .is_some_and(|value| !value.trim().is_empty())
    }

    /// 查询 GNOME/GTK 桌面色板；仅在 Linux 生产探测且未命中本地配置时调用。
    #[cfg(target_os = "linux")]
    fn gnome_gsettings_dark() -> Option<bool> {
        use crate::unix::process::run_tool;

        if let Ok(output) = run_tool(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "color-scheme"],
            Duration::from_millis(250),
        ) {
            let value = strip_quotes(&output).to_ascii_lowercase();
            if value.contains("prefer-dark") {
                return Some(true);
            }
            if value.contains("prefer-light") {
                return Some(false);
            }
            if !value.is_empty() && value != "default" {
                return None;
            }
        }
        run_tool(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "gtk-theme"],
            Duration::from_millis(250),
        )
        .ok()
        .map(|theme| theme.to_ascii_lowercase().contains("dark"))
    }

    /// 查询 GNOME/GTK 动画开关；false 表示用户要求减弱动效。
    #[cfg(target_os = "linux")]
    fn gnome_gsettings_reduced_motion() -> Option<bool> {
        use crate::unix::process::run_tool;

        let output = run_tool(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "enable-animations"],
            Duration::from_millis(250),
        )
        .ok()?;
        parse_bool(strip_quotes(&output)).map(|enabled| !enabled)
    }

    /// 读取 GTK 配置中的减弱动效设置；`gtk-enable-animations=false` 表示减弱。
    #[cfg(target_os = "linux")]
    fn gtk_settings_reduced_motion(content: &str) -> Option<bool> {
        let value = ini_value(content, "Settings", "gtk-enable-animations")?;
        parse_bool(value).map(|enabled| !enabled)
    }

    /// 读取 KDE 动效时长因子；`AnimationDurationFactor<=0` 表示减弱或关闭动效。
    #[cfg(target_os = "linux")]
    fn kde_reduced_motion(content: &str) -> Option<bool> {
        let value = ini_value(content, "KDE", "AnimationDurationFactor")?;
        value.trim().parse::<f64>().ok().map(|factor| factor <= 0.0)
    }

    /// 读取配置根下指定文件的文本；缺失或权限失败都折叠为 None 继续其他来源。
    #[cfg(target_os = "linux")]
    fn read_config(config: &Path, relative: &str) -> Option<String> {
        fs::read_to_string(config.join(relative)).ok()
    }

    /// 按显式覆盖、GTK/KDE 配置、GNOME gsettings 顺序推导深色偏好；失败回退亮色。
    #[cfg(target_os = "linux")]
    fn prefers_dark(probe: &Probe) -> bool {
        if let Some(forced) = probe.env(ENV_THEME).and_then(parse_theme_override) {
            return forced;
        }
        if let Some(gtk) = probe.env("GTK_THEME").map(str::trim)
            && !gtk.is_empty()
        {
            return gtk.to_ascii_lowercase().contains("dark");
        }
        if let Some(config) = probe.config_home() {
            for relative in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
                if let Some(content) = read_config(&config, relative)
                    && let Some(dark) = gtk_settings_dark(&content)
                {
                    return dark;
                }
            }
            if let Some(content) = read_config(&config, "kdeglobals")
                && let Some(dark) = kde_dark(&content)
            {
                return dark;
            }
        }
        #[cfg(target_os = "linux")]
        if probe.external
            && !is_kde(probe)
            && let Some(dark) = gnome_gsettings_dark()
        {
            return dark;
        }
        let _ = probe;
        false
    }

    /// 按显式覆盖、GTK/KDE 配置、GNOME gsettings 顺序推导减弱动效；失败默认允许动效。
    #[cfg(target_os = "linux")]
    fn reduced_motion(probe: &Probe) -> bool {
        if let Some(forced) = probe.env(ENV_REDUCED_MOTION).and_then(parse_bool) {
            return forced;
        }
        if let Some(config) = probe.config_home() {
            for relative in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
                if let Some(content) = read_config(&config, relative)
                    && let Some(reduced) = gtk_settings_reduced_motion(&content)
                {
                    return reduced;
                }
            }
            if let Some(content) = read_config(&config, "kdeglobals")
                && let Some(reduced) = kde_reduced_motion(&content)
            {
                return reduced;
            }
        }
        #[cfg(target_os = "linux")]
        if probe.external
            && !is_kde(probe)
            && let Some(reduced) = gnome_gsettings_reduced_motion()
        {
            return reduced;
        }
        let _ = probe;
        false
    }

    /// 生产主题探测：macOS 走 AppKit 与偏好兼容回退，Linux 走配置和只读 gsettings。
    pub(super) fn prefers_dark_from_process() -> bool {
        #[cfg(target_os = "macos")]
        {
            if let Some(forced) = std::env::var(ENV_THEME)
                .ok()
                .and_then(|value| parse_theme_override(&value))
            {
                return forced;
            }
            return macos_prefers_dark_native();
        }
        #[cfg(target_os = "linux")]
        {
            prefers_dark(&Probe::from_process())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            false
        }
    }

    /// 生产动效探测：macOS 走 AppKit 辅助功能属性，Linux 走配置和只读 gsettings。
    pub(super) fn reduced_motion_from_process() -> bool {
        #[cfg(target_os = "macos")]
        {
            if let Some(forced) = std::env::var(ENV_REDUCED_MOTION)
                .ok()
                .and_then(|value| parse_bool(&value))
            {
                return forced;
            }
            return macos_reduced_motion_native();
        }
        #[cfg(target_os = "linux")]
        {
            reduced_motion(&Probe::from_process())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            false
        }
    }

    /// macOS 主线程读取应用有效外观名称是否含 Dark；无主线程标记时安全回退亮色。
    #[cfg(target_os = "macos")]
    fn macos_prefers_dark_native() -> bool {
        use objc2::MainThreadMarker;
        use objc2::msg_send;
        use objc2::rc::Retained;
        use objc2::runtime::AnyObject;
        use objc2_app_kit::NSApplication;
        use objc2_foundation::NSString;

        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: AppKit 主线程上 sharedApplication 有效；effectiveAppearance 与 name 为标准只读属性。
        let appearance: Retained<AnyObject> = unsafe { msg_send![&*app, effectiveAppearance] };
        let name: Retained<NSString> = unsafe { msg_send![&*appearance, name] };
        name.to_string().to_ascii_lowercase().contains("dark")
    }

    /// macOS 读取“减弱动态效果”辅助功能偏好；AppKit 非主线程或不可用时回退 false。
    #[cfg(target_os = "macos")]
    fn macos_reduced_motion_native() -> bool {
        use objc2::MainThreadMarker;
        use objc2::msg_send;
        use objc2_app_kit::NSWorkspace;

        if MainThreadMarker::new().is_none() {
            return false;
        }
        let workspace = NSWorkspace::sharedWorkspace();
        // SAFETY: NSWorkspace 在主线程可用；accessibilityDisplayShouldReduceMotion 为只读布尔属性。
        unsafe { msg_send![&*workspace, accessibilityDisplayShouldReduceMotion] }
    }

    /// 按 Desktop Entry 规范为 Exec 参数加引号并转义 `%` 与特殊字符。
    fn desktop_exec_argument(value: &str) -> String {
        let mut escaped = String::with_capacity(value.len() + 2);
        escaped.push('"');
        for character in value.chars() {
            match character {
                '"' | '`' | '$' | '\\' => {
                    escaped.push('\\');
                    escaped.push(character);
                }
                '%' => escaped.push_str("%%"),
                '\n' | '\r' => {}
                other => escaped.push(other),
            }
        }
        escaped.push('"');
        escaped
    }

    /// 生成 Linux XDG Autostart 内容；保持稳定字段与显式标记，回读时只认 Runba 管理的项。
    #[allow(dead_code)]
    fn render_linux_desktop_entry(executable: &Path) -> Result<String, String> {
        let executable = executable
            .to_str()
            .ok_or_else(|| "可执行路径不是有效 UTF-8，无法写入 Linux 开机启动项；可手动创建 ~/.config/autostart/runba.desktop".to_owned())?;
        if executable.chars().any(|character| character.is_control()) {
            return Err(
                "可执行路径含控制字符，无法写入 Linux 开机启动项；请改用不含换行的路径".to_owned(),
            );
        }
        Ok(format!(
            "[Desktop Entry]\nType=Application\nVersion=1.0\nName={}\nComment=Runba launcher\nExec={} start --hidden\nTerminal=false\nHidden=false\nX-GNOME-Autostart-enabled=true\n{}\n",
            STARTUP_ENTRY_NAME,
            desktop_exec_argument(executable),
            MANAGED_AUTOSTART_MARKER
        ))
    }

    /// 生成 macOS LaunchAgent plist 内容；XML 转义可执行路径并保留管理标记。
    #[allow(dead_code)]
    fn render_launch_agent_plist(executable: &Path) -> Result<String, String> {
        let executable = executable
            .to_str()
            .ok_or_else(|| "可执行路径不是有效 UTF-8，无法写入 macOS LaunchAgent；可手动在 ~/Library/LaunchAgents/dev.runba.launcher.plist 创建启动项".to_owned())?;
        if executable.chars().any(|character| character.is_control()) {
            return Err(
                "可执行路径含控制字符，无法写入 macOS LaunchAgent；请改用不含换行的路径".to_owned(),
            );
        }
        let escaped = executable
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;");
        Ok(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<!-- {MACOS_MANAGED_COMMENT} / {MANAGED_AUTOSTART_MARKER} -->\n<dict>\n  <key>Label</key>\n  <string>{MACOS_LAUNCH_AGENT_LABEL}</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>{escaped}</string>\n    <string>start</string>\n    <string>--hidden</string>\n  </array>\n  <key>RunAtLoad</key>\n  <true/>\n</dict>\n</plist>\n"
        ))
    }

    /// 判断 Linux desktop 文件是否为启用的 Runba 管理项；外来或禁用文件返回 false。
    #[allow(dead_code)]
    fn linux_entry_enabled(content: &str) -> bool {
        let has_section = content.lines().any(|line| line.trim() == "[Desktop Entry]");
        let marker = content
            .lines()
            .any(|line| line.trim() == MANAGED_AUTOSTART_MARKER);
        let hidden = content
            .lines()
            .any(|line| line.trim().eq_ignore_ascii_case("Hidden=true"));
        let disabled = content.lines().any(|line| {
            line.trim()
                .eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
        });
        let exec_ok = content
            .lines()
            .any(|line| line.trim_start().starts_with("Exec=") && line.contains(" start --hidden"));
        has_section && marker && !hidden && !disabled && exec_ok
    }

    /// 判断 macOS plist 是否为启用的 Runba LaunchAgent；只做稳定标记校验，不解析任意 XML。
    #[allow(dead_code)]
    fn macos_entry_enabled(content: &str) -> bool {
        content.contains(MACOS_MANAGED_COMMENT)
            && content.contains(&format!(
                "<key>Label</key>\n  <string>{MACOS_LAUNCH_AGENT_LABEL}</string>"
            ))
            && content.contains("<string>start</string>")
            && content.contains("<string>--hidden</string>")
            && content.contains("<key>RunAtLoad</key>")
    }

    /// 生成带路径的权限/手动替代提示；不泄露其他用户信息。
    fn startup_fallback(path: &Path, detail: &str) -> String {
        #[cfg(target_os = "macos")]
        let manual = format!(
            "可检查 {} 的目录权限，或手动创建/删除该 LaunchAgent（ProgramArguments 为可执行文件、start、--hidden）",
            path.display()
        );
        #[cfg(not(target_os = "macos"))]
        let manual = format!(
            "可检查 {} 的目录写权限，或手动创建/删除该 .desktop 文件（Exec 为可执行文件、start、--hidden）",
            path.display()
        );
        format!("{detail}；{manual}")
    }

    /// 读取开机启动文件文本；不存在返回 Ok(None)，权限或其他错误返回可读错误。
    fn read_startup_file(path: &Path) -> Result<Option<String>, String> {
        match fs::read_to_string(path) {
            Ok(content) => Ok(Some(content)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(startup_fallback(
                path,
                &format!("无法读取开机启动配置：{error}"),
            )),
        }
    }

    /// 判断文件是否为 Runba 管理的自启项；外来同名文件不得被覆盖或删除。
    fn entry_managed(content: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            content.contains(MACOS_MANAGED_COMMENT)
        }
        #[cfg(not(target_os = "macos"))]
        {
            content.lines().any(|line| line.trim() == "[Desktop Entry]")
                && content
                    .lines()
                    .any(|line| line.trim() == MANAGED_AUTOSTART_MARKER)
        }
    }

    /// 计算文件内容是否处于启用状态；Linux 使用 desktop entry，macOS 使用 plist。
    fn entry_enabled(content: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            macos_entry_enabled(content)
        }
        #[cfg(not(target_os = "macos"))]
        {
            linux_entry_enabled(content)
        }
    }

    /// 生成当前平台自启文件内容；Linux/macOS 分别生成 desktop/plist。
    fn render_entry(executable: &Path) -> Result<String, String> {
        #[cfg(target_os = "macos")]
        {
            render_launch_agent_plist(executable)
        }
        #[cfg(not(target_os = "macos"))]
        {
            render_linux_desktop_entry(executable)
        }
    }

    /// 创建父目录；只对尚不存在的路径逐级创建并设置 0700，不收紧既有目录权限。
    fn ensure_parent_dir(path: &Path) -> Result<(), String> {
        let Some(parent) = path.parent() else {
            return Err(startup_fallback(path, "开机启动路径缺少父目录"));
        };
        if parent.is_dir() {
            return Ok(());
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(parent)
            .map_err(|error| startup_fallback(path, &format!("无法创建开机启动目录：{error}")))
    }

    /// 原子替换文件：先在同目录写临时文件并 fsync，再 rename；失败时原路径保持不变。
    fn atomic_replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
        ensure_parent_dir(path)?;
        let parent = path
            .parent()
            .ok_or_else(|| startup_fallback(path, "开机启动路径缺少父目录"))?;
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(
            ".runba-autostart-{}-{sequence}.tmp",
            std::process::id()
        ));
        let write_result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp_path, path)
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(startup_fallback(
                path,
                &format!("无法写入开机启动配置：{error}"),
            ));
        }
        Ok(())
    }

    /// 恢复写前内容；用于写入后回读不一致或删除失败时保持旧值不丢。
    fn restore_previous(path: &Path, previous: Option<&[u8]>) -> Result<(), String> {
        match previous {
            Some(bytes) => atomic_replace(path, bytes),
            None => match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(startup_fallback(
                    path,
                    &format!("无法恢复原开机启动状态：{error}"),
                )),
            },
        }
    }

    /// 查询当前用户开机启动是否启用；只读取自启文件，不创建目录或写入配置。
    fn is_start_on_boot_in(paths: &StartupPaths) -> Result<bool, String> {
        let path = paths.entry_path()?;
        match read_startup_file(&path)? {
            None => Ok(false),
            Some(content) => Ok(entry_enabled(&content)),
        }
    }

    /// 事务式设置开机启动：写入/删除后回读，失败时恢复旧内容并返回含替代方案的原因。
    fn set_start_on_boot_in(
        paths: &StartupPaths,
        executable: &Path,
        enabled: bool,
    ) -> Result<bool, String> {
        if enabled && !executable.is_absolute() {
            return Err("无法为相对可执行路径注册开机启动".to_owned());
        }
        let path = paths.entry_path()?;
        let previous = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(startup_fallback(
                    &path,
                    &format!("无法读取原开机启动配置：{error}"),
                ));
            }
        };
        if let Some(bytes) = previous.as_deref() {
            let content = std::str::from_utf8(bytes).map_err(|_| {
                startup_fallback(&path, "现有开机启动文件不是 UTF-8 文本，拒绝覆盖或删除")
            })?;
            if !entry_managed(content) {
                return Err(startup_fallback(
                    &path,
                    "现有开机启动文件不是 Runba 管理项，拒绝覆盖或删除",
                ));
            }
        }
        let result = if enabled {
            let content = render_entry(executable)?;
            atomic_replace(&path, content.as_bytes())?;
            let reread = is_start_on_boot_in(paths)?;
            if !reread {
                let _ = restore_previous(&path, previous.as_deref());
                return Err(startup_fallback(
                    &path,
                    "写入后回读未处于启用状态，已尝试恢复原配置",
                ));
            }
            true
        } else {
            if previous.is_some() {
                fs::remove_file(&path).map_err(|error| {
                    startup_fallback(&path, &format!("无法移除开机启动配置：{error}"))
                })?;
            }
            let reread = is_start_on_boot_in(paths)?;
            if reread {
                let _ = restore_previous(&path, previous.as_deref());
                return Err(startup_fallback(
                    &path,
                    "移除后回读仍处于启用状态，已尝试恢复原配置",
                ));
            }
            false
        };
        Ok(result)
    }

    /// 生产开机启动查询入口；只读取用户自启文件。
    pub(super) fn is_start_on_boot_from_process() -> Result<bool, String> {
        is_start_on_boot_in(&StartupPaths::from_process())
    }

    /// 生产开机启动设置入口；仅在用户显式保存设置时触发一次原子写/删与回读。
    pub(super) fn set_start_on_boot_from_process(
        executable: &Path,
        enabled: bool,
    ) -> Result<bool, String> {
        set_start_on_boot_in(&StartupPaths::from_process(), executable, enabled)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::AtomicU64 as TestCounter;

        static TEST_NEXT: TestCounter = TestCounter::new(0);

        /// 创建隔离临时根目录；测试只使用该目录模拟 HOME，不触碰真实用户配置。
        fn temp_root(tag: &str) -> PathBuf {
            let root = std::env::temp_dir().join(format!(
                "runba-system-{tag}-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("系统时间有效")
                    .as_nanos(),
                TEST_NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).expect("创建临时根目录");
            root
        }

        /// 创建带内容的配置文件路径，确保父目录存在。
        fn write_config(root: &Path, relative: &str, content: &str) {
            let path = root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("创建配置目录");
            }
            fs::write(path, content).expect("写入测试配置");
        }

        /// 环境覆盖、GTK 配置、KDE 配置必须分别驱动主题与减弱动效探测。
        #[cfg(target_os = "linux")]
        #[test]
        fn unix_theme_and_motion_honor_overrides_and_configs() {
            let root = temp_root("theme");
            let dark_probe = Probe::injected(Some(root.clone()), None, &[(ENV_THEME, "dark")]);
            assert!(prefers_dark(&dark_probe));
            let light_probe = Probe::injected(Some(root.clone()), None, &[(ENV_THEME, "light")]);
            assert!(!prefers_dark(&light_probe));
            let motion_probe =
                Probe::injected(Some(root.clone()), None, &[(ENV_REDUCED_MOTION, "1")]);
            assert!(reduced_motion(&motion_probe));

            write_config(
                &root,
                ".config/gtk-3.0/settings.ini",
                "[Settings]\ngtk-application-prefer-dark-theme=1\ngtk-enable-animations=false\n",
            );
            let config_probe = Probe::injected(Some(root.clone()), None, &[]);
            assert!(prefers_dark(&config_probe));
            assert!(reduced_motion(&config_probe));

            let kde_root = temp_root("kde");
            write_config(
                &kde_root,
                ".config/kdeglobals",
                "[General]\nColorScheme=BreezeDark\n[KDE]\nAnimationDurationFactor=0\n",
            );
            let kde_probe = Probe::injected(Some(kde_root.clone()), None, &[]);
            assert!(prefers_dark(&kde_probe));
            assert!(reduced_motion(&kde_probe));

            let light_root = temp_root("light");
            write_config(
                &light_root,
                ".config/gtk-4.0/settings.ini",
                "[Settings]\ngtk-theme-name=Adwaita\ngtk-enable-animations=true\n",
            );
            let light = Probe::injected(Some(light_root.clone()), None, &[]);
            assert!(!prefers_dark(&light));
            assert!(!reduced_motion(&light));

            let _ = fs::remove_dir_all(root);
            let _ = fs::remove_dir_all(kde_root);
            let _ = fs::remove_dir_all(light_root);
        }

        /// 主题/动效配置解析应兼容大小写、空行与不同键值格式。
        #[cfg(target_os = "linux")]
        #[test]
        fn unix_config_parsers_are_robust_to_variants() {
            assert_eq!(parse_bool(" YES "), Some(true));
            assert_eq!(parse_bool("off"), Some(false));
            assert_eq!(parse_theme_override("Dark"), Some(true));
            assert_eq!(parse_theme_override("light"), Some(false));
            assert_eq!(parse_theme_override("auto"), None);
            assert_eq!(
                gtk_settings_dark("[Settings]\ngtk-theme-name=Adwaita-dark\n"),
                Some(true)
            );
            assert_eq!(
                gtk_settings_dark("[Settings]\ngtk-application-prefer-dark-theme=true\n"),
                Some(true)
            );
            assert_eq!(
                kde_dark("[Colors:Window]\nBackgroundNormal=30,30,30\n"),
                Some(true)
            );
            assert_eq!(
                kde_reduced_motion("[KDE]\nAnimationDurationFactor=0.0\n"),
                Some(true)
            );
            assert_eq!(
                kde_reduced_motion("[KDE]\nAnimationDurationFactor=1.0\n"),
                Some(false)
            );
        }

        /// Linux desktop/LaunchAgent 文本应包含稳定标记、启动参数与正确转义。
        #[test]
        fn unix_autostart_rendering_and_parsing() {
            let desktop = render_linux_desktop_entry(Path::new("/opt/Runba App/runba"))
                .expect("生成 desktop entry");
            assert!(desktop.contains("[Desktop Entry]"));
            assert!(desktop.contains("Exec=\"/opt/Runba App/runba\" start --hidden"));
            assert!(desktop.contains(MANAGED_AUTOSTART_MARKER));
            assert!(linux_entry_enabled(&desktop));
            assert!(!linux_entry_enabled(
                &desktop.replace(MANAGED_AUTOSTART_MARKER, "X-Other=true")
            ));
            assert!(!linux_entry_enabled(
                &desktop.replace("Hidden=false", "Hidden=true")
            ));

            let plist = render_launch_agent_plist(Path::new("/Applications/Runba & Co/runba"))
                .expect("生成 plist");
            assert!(plist.contains(MACOS_LAUNCH_AGENT_LABEL));
            assert!(plist.contains("/Applications/Runba &amp; Co/runba"));
            assert!(plist.contains("<key>RunAtLoad</key>"));
            assert!(macos_entry_enabled(&plist));
            assert!(!macos_entry_enabled("<plist><dict></dict></plist>"));
        }

        /// 自启轮询写/读/撤销只在隔离 fake HOME 内闭环，不触碰真实用户目录。
        #[test]
        fn unix_autostart_roundtrip_uses_fake_home_only() {
            let root = temp_root("autostart");
            let paths = StartupPaths::injected(root.clone());
            let executable = Path::new("/opt/Runba Test/runba");
            assert!(!is_start_on_boot_in(&paths).expect("初始查询"));

            let enabled = set_start_on_boot_in(&paths, executable, true).expect("启用自启");
            assert!(enabled);
            let entry = paths.entry_path().expect("路径");
            let content = fs::read_to_string(&entry).expect("读取自启文件");
            assert!(entry_enabled(&content));
            if cfg!(target_os = "linux") {
                assert!(content.contains("\"/opt/Runba Test/runba\" start --hidden"));
            } else if cfg!(target_os = "macos") {
                assert!(content.contains("/opt/Runba Test/runba"));
            }

            // 相对路径失败必须在写入前拒绝，旧配置保持不变。
            assert!(
                set_start_on_boot_in(&paths, Path::new("relative/runba"), true)
                    .expect_err("相对路径应拒绝")
                    .contains("相对")
            );
            assert!(is_start_on_boot_in(&paths).expect("旧配置保持"));

            // 外来同名文件不能被删除或覆盖，且返回包含手动替代提示的错误。
            fs::write(&entry, "[Desktop Entry]\nName=Other\n").expect("写入外来文件");
            let enable_error =
                set_start_on_boot_in(&paths, executable, true).expect_err("拒绝覆盖外来项");
            assert!(
                enable_error.contains("拒绝覆盖或删除") || enable_error.contains("手动"),
                "{enable_error}"
            );
            assert_eq!(
                fs::read_to_string(&entry).expect("外来文件保持"),
                "[Desktop Entry]\nName=Other\n"
            );
            let error =
                set_start_on_boot_in(&paths, executable, false).expect_err("拒绝删除外来项");
            assert!(
                error.contains("拒绝覆盖或删除") || error.contains("手动"),
                "{error}"
            );
            assert_eq!(
                fs::read_to_string(&entry).expect("外来文件保持"),
                "[Desktop Entry]\nName=Other\n"
            );
            fs::remove_file(&entry).expect("清理外来文件");

            let disabled = set_start_on_boot_in(&paths, executable, false).expect("停用自启");
            assert!(!disabled);
            assert!(!entry.exists());
            let _ = fs::remove_dir_all(root);
        }

        /// 路径被普通文件占用时应在写入前给出权限/手动替代错误，不覆盖或残留临时文件。
        #[cfg(target_os = "linux")]
        #[test]
        fn unix_autostart_reports_permission_or_layout_alternative() {
            let root = temp_root("blocked");
            let blocked = root.join(".config");
            fs::create_dir_all(&root).expect("创建根");
            fs::write(&blocked, "not a directory").expect("制造阻塞文件");
            let paths = StartupPaths::injected(root.clone());
            let error = set_start_on_boot_in(&paths, Path::new("/opt/runba"), true)
                .expect_err("目录被文件占用应失败");
            assert!(error.contains("手动") || error.contains("权限"), "{error}");
            assert!(is_start_on_boot_in(&paths).is_err());
            let _ = fs::remove_dir_all(root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 登录项名称必须稳定，避免升级版本后残留旧项或重复项。
    #[test]
    fn startup_entry_name_is_stable() {
        assert_eq!(STARTUP_ENTRY_NAME, "Runba");
    }

    /// 相对可执行路径必须在接触注册表或自启文件前被拒绝，防止写入无效登录命令。
    #[test]
    fn startup_rejects_relative_executable_before_system_write() {
        let error =
            set_start_on_boot(Path::new("relative/runba"), true).expect_err("相对路径必须被拒绝");
        assert!(error.contains("相对"), "{error}");
    }
}
