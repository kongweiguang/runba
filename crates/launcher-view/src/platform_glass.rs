// @author kongweiguang

//! 启动器窗口的平台外观适配：DWM 圆角、系统模糊背景、透明降级与窗口拖动。
//!
//! Windows 上通过只读查询 DWM 合成、系统版本、系统透明效果与高对比度设置决定
//! 是否启用真实亚克力背景；不修改注册表、系统主题或用户配置。启用时由 DWM
//! 负责裁切圆角和系统模糊，GPUI 只把根视图背景设为半透明；前景文字与图标始终
//! 保持不透明，绝不调整整个窗口的 alpha。系统禁用效果、使用高对比度或系统不支持
//! 圆角/合成时降级为透明窗口上的实色圆角背景。窗口平移用于应用自有的标题区拖动，
//! 不依赖系统标题栏命中，避免与文本选择、按钮点击相互抢占。

use gpui_kit::{Window, WindowBackgroundAppearance};

use crate::theme::ThemeKind;

/// 启动器窗口背景的最终呈现模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceMode {
    /// 系统模糊背景 + 半透明根视图，前景保持清晰。
    Glass,
    /// 系统禁用透明或不支持时使用实色圆角背景。
    Solid,
}

/// 当前窗口表面策略及原因，供绘制、验收报告与降级说明共用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfacePlan {
    pub mode: SurfaceMode,
    pub rounded: bool,
    pub reason: &'static str,
}

impl SurfacePlan {
    /// 是否应绘制半透明玻璃色板；实色降级直接使用不透明主题色。
    pub fn is_glass(self) -> bool {
        self.mode == SurfaceMode::Glass
    }

    /// 仅用于测试和降级诊断的稳定字符串。
    pub fn mode_label(self) -> &'static str {
        match self.mode {
            SurfaceMode::Glass => "glass",
            SurfaceMode::Solid => "solid",
        }
    }
}

/// 从可注入的环境事实推导表面策略，便于单元测试覆盖系统禁用与不支持分支。
///
/// 判定顺序保证原因稳定：DWM 合成关闭优先于版本，高对比度和系统透明开关
/// 再覆盖玻璃效果；Windows 11 22000 以下没有可对齐的 DWM 圆角，统一降级实色。
pub fn plan_from_environment(
    windows_build: u32,
    dwm_composition: bool,
    system_transparency: bool,
    high_contrast: bool,
) -> SurfacePlan {
    if !dwm_composition {
        return SurfacePlan {
            mode: SurfaceMode::Solid,
            rounded: false,
            reason: "dwm-composition-disabled",
        };
    }
    if high_contrast {
        return SurfacePlan {
            mode: SurfaceMode::Solid,
            rounded: windows_build >= 22000,
            reason: "high-contrast",
        };
    }
    if windows_build < 22000 {
        return SurfacePlan {
            mode: SurfaceMode::Solid,
            rounded: false,
            reason: "dwm-rounded-corners-unsupported",
        };
    }
    if !system_transparency {
        return SurfacePlan {
            mode: SurfaceMode::Solid,
            rounded: true,
            reason: "system-transparency-disabled",
        };
    }
    SurfacePlan {
        mode: SurfaceMode::Glass,
        rounded: true,
        reason: "dwm-system-backdrop",
    }
}

/// 查询当前系统的表面策略；每次附着窗口或切换主题时重新读取系统透明开关。
pub fn detect_surface_plan() -> SurfacePlan {
    #[cfg(windows)]
    {
        windows::detect_surface_plan()
    }
    #[cfg(target_os = "macos")]
    {
        // GPUI 在 macOS 用 NSVisualEffectView 实现真实窗口背景模糊，圆角由根视图裁切；
        // 不读取无障碍偏好，系统“减弱透明度”由 AppKit 自行处理。
        SurfacePlan {
            mode: SurfaceMode::Glass,
            rounded: true,
            reason: "nsvisualeffect",
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        // Linux X11/Wayland 对窗口模糊的支持依赖合成器，无法可靠判定；保持实色圆角
        // 背景可避免出现方形模糊底板或不可读的透明窗口。
        SurfacePlan {
            mode: SurfaceMode::Solid,
            rounded: true,
            reason: "compositor-blur-unverified",
        }
    }
}

/// 把表面策略应用到真实 GPUI 窗口；Windows 同时设置 DWM 圆角、细边框与主题明暗。
///
/// 必须在窗口已经创建后调用。根视图据此选择半透明或实色色板，窗口背景只改变
/// 内容背后的呈现，不会给整个窗口叠加透明度，文字与图标不受影响。
pub fn apply_surface(window: &Window, theme: ThemeKind) -> SurfacePlan {
    let plan = detect_surface_plan();
    #[cfg(windows)]
    windows::apply_dwm_chrome(window, theme, plan);
    #[cfg(not(windows))]
    {
        let _ = theme;
        window.set_background_appearance(match plan.mode {
            SurfaceMode::Glass => WindowBackgroundAppearance::Blurred,
            SurfaceMode::Solid => WindowBackgroundAppearance::Transparent,
        });
    }
    plan
}

/// 创建窗口时应使用的初始背景外观，避免第一帧出现白色或实色闪烁。
pub fn initial_background_appearance() -> WindowBackgroundAppearance {
    if detect_surface_plan().is_glass() {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Transparent
    }
}

/// 当前平台是否由视图层追踪鼠标位移并直接移动窗口。
///
/// Windows 的 GPUI 后端没有实现 `start_window_move`，因此使用自有的拖动状态机；
/// 其他平台仍交给合成器原生移动，减少跨平台行为差异。
pub fn uses_app_owned_drag() -> bool {
    cfg!(windows)
}

/// 把窗口按给定逻辑像素位移平移，成功返回 true。
///
/// Windows 使用 `SetWindowPos` 且仅移动位置、不改尺寸、不抢焦点；位移按当前
/// 窗口缩放因子换算为物理像素，直接作用于含不可见边框的外矩形，避免把客户区
/// 原点误当外框位置。其他平台返回 false，由 `Window::start_window_move` 接管。
pub fn move_window_by(window: &Window, logical_dx: f32, logical_dy: f32) -> bool {
    #[cfg(windows)]
    {
        windows::move_window_by(window, logical_dx, logical_dy)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, logical_dx, logical_dy);
        false
    }
}

#[cfg(windows)]
mod windows {
    //! Windows 原生 DWM 与窗口位置适配；仅使用系统只读查询和窗口自身属性。

    use std::cell::Cell;
    use std::ffi::c_void;

    use gpui_kit::{Window, WindowBackgroundAppearance};

    use super::{SurfaceMode, SurfacePlan};
    use crate::theme::ThemeKind;

    type Hwnd = isize;
    type Hkey = isize;

    const HKEY_CURRENT_USER: Hkey = 0x8000_0001u32 as i32 as isize;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
    const SPI_GETHIGHCONTRAST: u32 = 0x0042;
    const HCF_HIGHCONTRASTON: u32 = 0x0000_0001;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY: u32 = 19;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWA_BORDER_COLOR: u32 = 34;
    const DWMWCP_ROUND: i32 = 2;
    const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;

    #[repr(C)]
    struct OsVersionInfoW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd_version: [u16; 128],
    }

    #[repr(C)]
    struct HighContrastW {
        size: u32,
        flags: u32,
        default_scheme: *mut u16,
    }

    #[repr(C)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: Hwnd,
            attribute: u32,
            value: *const c_void,
            size: u32,
        ) -> i32;
        fn DwmIsCompositionEnabled(enabled: *mut i32) -> i32;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfoW) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(
            callback: Option<unsafe extern "system" fn(Hwnd, isize) -> i32>,
            lparam: isize,
        ) -> i32;
        fn GetWindowThreadProcessId(hwnd: Hwnd, process_id: *mut u32) -> u32;
        fn GetWindowTextW(hwnd: Hwnd, buffer: *mut u16, max_count: i32) -> i32;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut WinRect) -> i32;
        fn IsWindow(hwnd: Hwnd) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            insert_after: Hwnd,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            flags: u32,
        ) -> i32;
        fn SystemParametersInfoW(action: u32, param: u32, data: *mut c_void, win_ini: u32) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            key: Hkey,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            value_type: *mut u32,
            data: *mut c_void,
            data_size: *mut u32,
        ) -> i32;
    }

    thread_local! {
        static CACHED_LAUNCHER_HWND: Cell<Hwnd> = const { Cell::new(0) };
    }

    /// 查询 Windows 构建号；失败返回 0，让策略安全降级为实色。
    fn windows_build_number() -> u32 {
        let mut info = OsVersionInfoW {
            size: std::mem::size_of::<OsVersionInfoW>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            csd_version: [0; 128],
        };
        // SAFETY: info 是可写的 RTL_OSVERSIONINFOW 结构且 size 已填写，不保留任何指针。
        let status = unsafe { RtlGetVersion(&mut info) };
        if status == 0 { info.build } else { 0 }
    }

    /// 查询 DWM 是否启用；调用失败按未启用处理，避免叠加不可见背景。
    fn dwm_composition_enabled() -> bool {
        let mut enabled = 0i32;
        // SAFETY: enabled 指向可写 BOOL，调用只读取该输出。
        let status = unsafe { DwmIsCompositionEnabled(&mut enabled) };
        status == 0 && enabled != 0
    }

    /// 只读查询当前用户“透明效果”开关；缺失值按默认开启，读取失败按关闭降级。
    fn system_transparency_enabled() -> bool {
        let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let value: Vec<u16> = "EnableTransparency"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut data = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: 键名和值名都以 NUL 结尾，输出缓冲区大小与 REG_DWORD 匹配。
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                &mut data as *mut u32 as *mut c_void,
                &mut size,
            )
        };
        if status == 0 {
            data != 0
        } else if status == 2 {
            // ERROR_FILE_NOT_FOUND：新用户配置尚无该值，Windows 默认开启透明效果。
            true
        } else {
            false
        }
    }

    /// 只读查询系统高对比度开关；高对比度下禁用玻璃以保证前景对比度。
    fn high_contrast_enabled() -> bool {
        let mut info = HighContrastW {
            size: std::mem::size_of::<HighContrastW>() as u32,
            flags: 0,
            default_scheme: std::ptr::null_mut(),
        };
        // SAFETY: info 是可写的 HIGHCONTRASTW 且 cbSize 已设置，不写入外部内存。
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                std::mem::size_of::<HighContrastW>() as u32,
                &mut info as *mut HighContrastW as *mut c_void,
                0,
            )
        };
        ok != 0 && (info.flags & HCF_HIGHCONTRASTON) != 0
    }

    /// 读取系统环境并返回表面策略；只在窗口附着或主题切换时调用。
    pub(super) fn detect_surface_plan() -> SurfacePlan {
        super::plan_from_environment(
            windows_build_number(),
            dwm_composition_enabled(),
            system_transparency_enabled(),
            high_contrast_enabled(),
        )
    }

    /// 窗口标题与进程双重校验，确保移动到/配置的始终是当前启动器主窗口。
    fn is_launcher_window(hwnd: Hwnd, process_id: u32) -> bool {
        if hwnd == 0 {
            return false;
        }
        // SAFETY: hwnd 来自 EnumWindows/缓存，只读查询窗口所属进程与标题。
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != process_id {
            return false;
        }
        let mut buffer = [0u16; 64];
        // SAFETY: buffer 是可写的 UTF-16 缓冲，长度与传入上限一致。
        let length = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        if length <= 0 {
            return false;
        }
        let title = String::from_utf16_lossy(&buffer[..length as usize]);
        title == "Runba"
    }

    struct FindContext {
        process_id: u32,
        found: Hwnd,
    }

    /// 枚举回调：找到当前进程标题为 Runba 的顶层窗口后停止枚举。
    unsafe extern "system" fn find_launcher_proc(hwnd: Hwnd, lparam: isize) -> i32 {
        // SAFETY: lparam 由 find_launcher_hwnd 传入，指向存活于同步枚举期间的上下文。
        let context = unsafe { &mut *(lparam as *mut FindContext) };
        if is_launcher_window(hwnd, context.process_id) {
            context.found = hwnd;
            return 0;
        }
        1
    }

    /// 查找当前进程的启动器主窗口句柄；缓存未命中或窗口重建时重新枚举。
    ///
    /// 不依赖 raw-window-handle 直接依赖；GPUI 主窗口标题固定为 Runba，且仅在本进程
    /// 内匹配，不会访问其他应用的窗口。句柄在隐藏期间仍有效，重新显示创建新窗口时
    /// 标题/PID 校验会命中新句柄。
    fn launcher_hwnd() -> Option<Hwnd> {
        // SAFETY: 仅读取当前进程标识。
        let process_id = unsafe { GetCurrentProcessId() };
        let cached = CACHED_LAUNCHER_HWND.with(|slot| slot.get());
        if cached != 0 && is_launcher_window(cached, process_id) {
            // SAFETY: 只查询缓存句柄是否是存活窗口。
            if unsafe { IsWindow(cached) } != 0 {
                return Some(cached);
            }
        }
        let mut context = FindContext {
            process_id,
            found: 0,
        };
        // SAFETY: 回调与上下文都在本次同步 EnumWindows 调用期间有效，不保存指针。
        unsafe {
            EnumWindows(
                Some(find_launcher_proc),
                &mut context as *mut FindContext as isize,
            );
        }
        if context.found != 0 {
            CACHED_LAUNCHER_HWND.with(|slot| slot.set(context.found));
            Some(context.found)
        } else {
            None
        }
    }

    /// 设置 DWM 圆角、去除系统黑边、同步应用明暗，再请求 GPUI 切换背景外观。
    ///
    /// 顺序上先同步 DWM 明暗让系统亚克力的染色与 Runba 主题一致，再设置 GPUI
    /// 背景外观；圆角偏好和透明边框最后写入，确保系统背景与根视图圆角同形。
    pub(super) fn apply_dwm_chrome(window: &Window, theme: ThemeKind, plan: SurfacePlan) {
        if plan.rounded
            && let Some(hwnd) = launcher_hwnd()
        {
            // SAFETY: hwnd 通过本进程标题枚举获得；写入的是 DWM 文档定义的 32 位属性。
            unsafe {
                let corner = DWMWCP_ROUND;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &corner as *const i32 as *const c_void,
                    std::mem::size_of_val(&corner) as u32,
                );
                let dark = i32::from(theme == ThemeKind::Dark);
                let dark_status = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &dark as *const i32 as *const c_void,
                    std::mem::size_of_val(&dark) as u32,
                );
                if dark_status != 0 {
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY,
                        &dark as *const i32 as *const c_void,
                        std::mem::size_of_val(&dark) as u32,
                    );
                }
            }
        }
        window.set_background_appearance(match plan.mode {
            SurfaceMode::Glass => WindowBackgroundAppearance::Blurred,
            SurfaceMode::Solid => WindowBackgroundAppearance::Transparent,
        });
        if plan.rounded
            && let Some(hwnd) = launcher_hwnd()
        {
            // SAFETY: 同上，DWMWA_BORDER_COLOR 接受 COLORREF 风格的 32 位值。
            unsafe {
                let border = DWMWA_COLOR_NONE;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_BORDER_COLOR,
                    &border as *const u32 as *const c_void,
                    std::mem::size_of_val(&border) as u32,
                );
            }
        }
    }

    /// 按逻辑位移平移窗口外矩形，保持尺寸、层级与焦点不变。
    ///
    /// 直接对当前外矩形施加位移，既保留 Windows 不可见缩放边框的偏移，也避免
    /// GPUI 客户区原点与 `SetWindowPos` 外框坐标混用；1.5x 下 120px 拖动与指针一致。
    pub(super) fn move_window_by(window: &Window, logical_dx: f32, logical_dy: f32) -> bool {
        let Some(hwnd) = launcher_hwnd() else {
            return false;
        };
        let scale = window.scale_factor();
        let dx = (logical_dx * scale).round() as i32;
        let dy = (logical_dy * scale).round() as i32;
        if dx == 0 && dy == 0 {
            return true;
        }
        let mut rect = WinRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: hwnd 由本进程校验，rect 为可写输出；只读取外矩形并施加位移。
        let moved = unsafe {
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return false;
            }
            SetWindowPos(
                hwnd,
                0,
                rect.left + dx,
                rect.top + dy,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        moved != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正常 Windows 11 环境启用 DWM 玻璃和圆角。
    #[test]
    fn windows_11_uses_dwm_glass() {
        let plan = plan_from_environment(22631, true, true, false);
        assert_eq!(plan.mode, SurfaceMode::Glass);
        assert!(plan.rounded);
        assert_eq!(plan.mode_label(), "glass");
    }

    /// 系统关闭透明效果、高对比度、旧系统或关闭 DWM 合成时都必须降级实色。
    #[test]
    fn unsupported_or_disabled_systems_degrade_to_solid() {
        let disabled = plan_from_environment(22631, true, false, false);
        assert_eq!(disabled.mode, SurfaceMode::Solid);
        assert_eq!(disabled.reason, "system-transparency-disabled");
        assert!(disabled.rounded);

        let contrast = plan_from_environment(22631, true, true, true);
        assert_eq!(contrast.mode, SurfaceMode::Solid);
        assert_eq!(contrast.reason, "high-contrast");

        let old = plan_from_environment(19045, true, true, false);
        assert_eq!(old.mode, SurfaceMode::Solid);
        assert!(!old.rounded);
        assert_eq!(old.reason, "dwm-rounded-corners-unsupported");

        let no_dwm = plan_from_environment(22631, false, true, false);
        assert_eq!(no_dwm.mode, SurfaceMode::Solid);
        assert_eq!(no_dwm.reason, "dwm-composition-disabled");
    }
}
