// @author kongweiguang
//! P25center 独立私有桌面验收入口。
//!
//! 默认在当前进程创建一个新的私有桌面，并以相同参数在私有桌面中重启自身子进程；
//! 子进程只操作该私有桌面上由 `GpuiLauncherDriver` 创建的真实 GPUI 窗口，通过
//! Win32 `GetWindowRect`/`GetMonitorInfoW` 读取实际窗口坐标与工作区，验证首次唤起
//! 按真实内容宽高双向居中、输入变高保持上沿和拖动后位置、溢出仅收紧高度、隐藏后
//! 再次唤起重新居中以及工作区变化后的重新定位。不切换真实用户桌面、不读写系统
//! 剪贴板、不修改系统设置、不访问用户数据或 `dist`。

fn main() {
    #[cfg(windows)]
    imp::main();
    #[cfg(not(windows))]
    {
        println!("P25center 真实私有桌面验收仅在 Windows 主机执行");
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::{OsStr, c_void};
    use std::fs;
    use std::mem::size_of;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gpui_kit::{App, AsyncApp, WindowHandle};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use runba_launcher_view::adapter::{GpuiLauncherDriver, LauncherUiBridge};
    use runba_launcher_view::controller::{GroupKind, LauncherOptions};
    use runba_launcher_view::sample::{sample_data, sample_search};
    use runba_launcher_view::view::LauncherView;
    use runba_platform::{LauncherUi, Rect, WindowPlacement, compute_placement};
    use serde::Serialize;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
        MonitorFromPoint, MonitorFromWindow,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, INFINITE, PROCESS_INFORMATION,
        STARTUPINFOW, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };

    const CHILD_ENV: &str = "RUNBA_P25CENTER_ON_PRIVATE_DESKTOP";

    #[derive(Clone, Debug, Serialize)]
    struct Check {
        name: String,
        pass: bool,
        detail: String,
    }

    impl Check {
        /// 记录带实际几何证据的检查项，`detail` 必须包含可复核的真实坐标与工作区。。
        fn new(name: &str, pass: bool, detail: impl Into<String>) -> Self {
            Self {
                name: name.to_owned(),
                pass,
                detail: detail.into(),
            }
        }
    }

    #[derive(Debug, Serialize)]
    struct Report {
        mode: String,
        window_desktop: String,
        checks: Vec<Check>,
        pass: bool,
    }

    /// GPUI 异步验收结果跨主线程/前景任务传递的共享通道。
    ///
    /// 用类型别名集中表达“共享可变槽位保存检查结果或错误字符串”，避免在
    /// 创建处出现过深嵌套泛型，同时保留主线程等待子任务完成后统一写报告的结构。
    type AcceptanceOutcome = Arc<Mutex<Option<Result<Vec<Check>, String>>>>;

    /// 把字符串转为 NUL 结尾 UTF-16，供私有桌面与进程创建 API 使用。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 按 Windows 命令行规则包住单个参数，避免重启子进程时路径空格断词。
    fn quote_arg(arg: &OsStr) -> String {
        let text = arg.to_string_lossy();
        if text.is_empty() {
            return "\"\"".to_owned();
        }
        if !text.chars().any(|ch| ch.is_whitespace() || ch == '"') {
            return text.into_owned();
        }
        let mut quoted = String::from("\"");
        let mut backslashes = 0usize;
        for ch in text.chars() {
            if ch == '\\' {
                backslashes += 1;
            } else if ch == '"' {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            } else {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                quoted.push(ch);
            }
        }
        quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
        quoted.push('"');
        quoted
    }

    /// 读取当前线程所属桌面名，用于核对验收确实运行在私有桌面而非用户桌面。
    fn current_desktop_name() -> Option<String> {
        // 安全：只读取当前线程桌面用户对象名，缓冲区为栈上定长 UTF-16 数组。
        unsafe {
            let desktop = GetThreadDesktop(GetCurrentThreadId());
            if desktop.is_null() {
                return None;
            }
            let mut buffer = [0u16; 256];
            let mut needed = 0u32;
            let ok = GetUserObjectInformationW(
                desktop as HANDLE,
                UOI_NAME,
                buffer.as_mut_ptr() as *mut c_void,
                (buffer.len() * size_of::<u16>()) as u32,
                &mut needed,
            );
            if ok == 0 {
                return None;
            }
            let len = buffer
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(buffer.len());
            Some(String::from_utf16_lossy(&buffer[..len]))
        }
    }

    /// 创建私有桌面并以相同参数启动验收子进程，等待退出后关闭桌面。
    ///
    /// 不调用 `SwitchDesktop`，不修改真实用户桌面；只把子进程放到新建桌面对象。
    fn run_on_private_desktop() -> Result<u32, String> {
        let exe = std::env::current_exe().map_err(|error| format!("获取自身路径失败：{error}"))?;
        let desktop_name = format!("RunbaP25center-{}", std::process::id());
        let desktop_wide = wide(&desktop_name);
        // 安全：CreateDesktopW 只创建新的私有桌面，参数均为有效 NUL 结尾 UTF-16 指针。
        let desktop = unsafe {
            CreateDesktopW(
                desktop_wide.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                0x1000_0000,
                ptr::null(),
            )
        };
        if desktop.is_null() {
            return Err(format!(
                "CreateDesktopW 失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        let cleanup = |result: Result<u32, String>| {
            // 安全：desktop 由本函数独占创建，仅在子进程结束后关闭一次。
            unsafe {
                CloseDesktop(desktop);
            }
            result
        };
        let mut command_line = quote_arg(exe.as_os_str());
        for arg in std::env::args_os().skip(1) {
            command_line.push(' ');
            command_line.push_str(&quote_arg(&arg));
        }
        let mut cmdline_wide = wide(&command_line);
        // 安全：这两个环境变量只标记私有桌面隔离状态，子进程继承后读取。
        unsafe {
            std::env::set_var(CHILD_ENV, "1");
        }
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // 安全：命令行缓冲区可写且以 NUL 结尾，STARTUPINFOW 已填 cb 与 lpDesktop。
        let created = unsafe {
            CreateProcessW(
                ptr::null(),
                cmdline_wide.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                0,
                ptr::null(),
                ptr::null(),
                &startup,
                &mut process,
            )
        };
        if created == 0 {
            return cleanup(Err(format!(
                "CreateProcessW 失败：{}",
                std::io::Error::last_os_error()
            )));
        }
        // 安全：process 由成功的 CreateProcessW 填充，等待结束后关闭线程与进程句柄。
        let exit_code = unsafe {
            WaitForSingleObject(process.hProcess, INFINITE);
            let mut code = 1u32;
            GetExitCodeProcess(process.hProcess, &mut code);
            CloseHandle(process.hThread);
            CloseHandle(process.hProcess);
            code
        };
        cleanup(Ok(exit_code))
    }

    /// 读取 GPUI 窗口对应的真实 Win32 HWND，用于查询系统实际矩形而非内部缓存。
    fn window_hwnd(cx: &mut AsyncApp, handle: WindowHandle<LauncherView>) -> Result<isize, String> {
        cx.update(|app| {
            handle
                .update(app, |_, window, _| {
                    let raw = HasWindowHandle::window_handle(window)
                        .map_err(|error| format!("读取窗口原生句柄失败：{error}"))?;
                    match raw.as_raw() {
                        RawWindowHandle::Win32(handle) => Ok(handle.hwnd.get()),
                        other => Err(format!("非 Win32 窗口句柄：{other:?}")),
                    }
                })
                .map_err(|error| format!("更新 GPUI 窗口失败：{error}"))?
        })
    }

    /// 通过系统 API 读取窗口外层物理矩形；边界为半开区间换算后的宽高。
    fn actual_window_rect(hwnd: isize) -> Result<Rect, String> {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        // 安全：hwnd 来自本进程刚创建的 GPUI 窗口，rect 是有效栈内存。
        let ok = unsafe { GetWindowRect(hwnd as HWND, &mut rect) };
        if ok == 0 {
            return Err(format!(
                "GetWindowRect 失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Rect::new(
            rect.left,
            rect.top,
            rect.right.saturating_sub(rect.left),
            rect.bottom.saturating_sub(rect.top),
        ))
    }

    /// 从显示器句柄读取完整矩形、工作区与有效 DPI，供窗口与主屏查询共用。
    fn monitor_info(
        monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR,
    ) -> Result<(Rect, Rect, u32), String> {
        if monitor.is_null() {
            return Err("显示器句柄为空".to_owned());
        }
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = size_of::<MONITORINFO>() as u32;
        // 安全：monitor 为有效句柄，info 已填 cbSize。
        let ok = unsafe { GetMonitorInfoW(monitor, &mut info) };
        if ok == 0 {
            return Err(format!(
                "GetMonitorInfoW 失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        // 安全：只读查询显示器有效 DPI，失败时保留 96 兜底。
        let hr = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        let dpi = if hr >= 0 && dpi_x > 0 { dpi_x } else { 96 };
        let monitor_rect = Rect::new(
            info.rcMonitor.left,
            info.rcMonitor.top,
            info.rcMonitor.right - info.rcMonitor.left,
            info.rcMonitor.bottom - info.rcMonitor.top,
        );
        let work = Rect::new(
            info.rcWork.left,
            info.rcWork.top,
            info.rcWork.right - info.rcWork.left,
            info.rcWork.bottom - info.rcWork.top,
        );
        Ok((monitor_rect, work, dpi))
    }

    /// 读取包含指定窗口的显示器工作区与 DPI，作为真实窗口所在屏幕证据。
    fn monitor_for_window(hwnd: isize) -> Result<(Rect, Rect, u32), String> {
        // 安全：只查询本进程窗口所在显示器，不修改显示配置。
        let monitor = unsafe { MonitorFromWindow(hwnd as HWND, MONITOR_DEFAULTTONEAREST) };
        monitor_info(monitor)
    }

    /// 在创建窗口前查询主显示器工作区与 DPI，模拟平台会话传入的真实屏幕上下文。
    fn primary_monitor_info() -> Result<(Rect, Rect, u32), String> {
        // 安全：只查询主显示器信息，不修改任何显示配置。
        let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        monitor_info(monitor)
    }

    /// 用系统 SetWindowPos 模拟用户拖动后的新坐标；只移动本进程私有桌面窗口。
    fn move_window(hwnd: isize, x: i32, y: i32) -> Result<(), String> {
        // 安全：只操作本进程窗口，不改变大小、Z 顺序或焦点。
        let ok = unsafe {
            SetWindowPos(
                hwnd as HWND,
                ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        if ok == 0 {
            Err(format!(
                "SetWindowPos 失败：{}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }

    /// 等待若干帧并驱动适配器 tick，直到视图目标尺寸与真实窗口 viewport、
    /// GetWindowRect 矩形都连续稳定，避免把 GPUI 尚未应用下一帧 resize 的旧矩形当结果。
    async fn settle(cx: &mut AsyncApp, driver: &mut GpuiLauncherDriver) -> Result<Rect, String> {
        let mut previous = None;
        let mut stable_rounds = 0usize;
        let mut last = None;
        for _ in 0..40 {
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
            driver.tick(cx).await;
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
            let Some(handle) = driver.window() else {
                return Err("窗口在稳定等待期间被移除".to_owned());
            };
            let hwnd = window_hwnd(cx, handle)?;
            let rect = actual_window_rect(hwnd)?;
            let sizes = cx.update(|app| {
                handle
                    .update(app, |view, window, _| {
                        let viewport = window.viewport_size();
                        (
                            view.desired_window_width(),
                            viewport.width.as_f32(),
                            view.desired_window_height(),
                            viewport.height.as_f32(),
                        )
                    })
                    .ok()
            });
            let layout_applied = sizes
                .is_some_and(|(dw, vw, dh, vh)| (dw - vw).abs() <= 1.0 && (dh - vh).abs() <= 1.0);
            if layout_applied && previous == Some(rect) {
                stable_rounds += 1;
            } else {
                stable_rounds = 0;
            }
            if stable_rounds >= 2 {
                return Ok(rect);
            }
            previous = Some(rect);
            last = Some(rect);
        }
        last.ok_or_else(|| "未能读取稳定窗口矩形".to_owned())
    }

    /// 断言窗口在给定工作区内水平、垂直居中（允许 1 像素 Windows 舍入误差）。
    fn centered_in(rect: Rect, work: Rect) -> bool {
        let expected_x = work.x + (work.width - rect.width) / 2;
        let expected_y = work.y + (work.height - rect.height) / 2;
        (rect.x - expected_x).abs() <= 1 && (rect.y - expected_y).abs() <= 1
    }

    /// 当前活动启动器窗口来自测试自己创建的真实窗口；不存在时返回错误。
    fn active_window_rect(
        cx: &mut AsyncApp,
        driver: &GpuiLauncherDriver,
    ) -> Result<(isize, Rect), String> {
        let handle = driver
            .window()
            .ok_or_else(|| "预期启动器窗口存在".to_owned())?;
        let hwnd = window_hwnd(cx, handle)?;
        let rect = actual_window_rect(hwnd)?;
        Ok((hwnd, rect))
    }

    /// 在私有桌面核对真实窗口与显示器几何，避免用计算出的请求矩形代替原生结果。
    /// 重开前后还比较展开搜索、选择与内容高度，确保状态恢复时按实际尺寸重新居中。
    async fn run_checks(cx: &mut AsyncApp) -> Result<Vec<Check>, String> {
        let bridge = LauncherUiBridge::new();
        let mut driver = cx.update(|app| {
            GpuiLauncherDriver::new(
                bridge.clone(),
                sample_data(),
                LauncherOptions::default(),
                app,
            )
        });
        // 平台会话先按默认逻辑配置计算占位 placement；适配器必须只用其真实工作区、
        // 显示器与 DPI，按视图实际宽高重新居中，而不是直接使用占位矩形中心。
        let (monitor, work, dpi) = primary_monitor_info()?;
        let dpi_i = dpi as i32;
        let placeholder = compute_placement(monitor, work, dpi, 800.0, 560.0);
        bridge.show(&placeholder).expect("show 应被桥受理");
        driver.tick(cx).await;
        let initial_hwnd = window_hwnd(
            cx,
            driver
                .window()
                .ok_or_else(|| "首次 show 未创建窗口".to_owned())?,
        )?;
        let (window_monitor, window_work, window_dpi) = monitor_for_window(initial_hwnd)?;
        let initial = settle(cx, &mut driver).await?;
        let visible_initial = bridge.visible_rect();
        let initial_centered = centered_in(initial, work);
        let initial_height_not_placeholder =
            initial.height != placeholder.rect.height && initial.y != placeholder.rect.y;
        let mut checks = vec![Check::new(
            "initial_real_window_centered_by_actual_size",
            initial_centered && initial_height_not_placeholder,
            format!(
                "desktop={} hwnd={initial_hwnd} rect={initial:?} visibleRect={visible_initial:?} work={work:?} monitor={monitor:?} dpi={dpi} placeholder={:?} windowMonitor={window_monitor:?} windowWork={window_work:?} windowDpi={window_dpi}",
                current_desktop_name().unwrap_or_default(),
                placeholder.rect
            ),
        )];

        // 记录初始内容高度；展开最近使用和已固定让真实内容变高，验证上沿与水平位置保持。
        let before_input = initial;
        cx.update(|app| {
            driver.view().update(app, |view, cx| {
                view.toggle_group(GroupKind::Recent, cx);
                view.toggle_group(GroupKind::Pinned, cx);
            });
        });
        let grown = settle(cx, &mut driver).await?;
        checks.push(Check::new(
            "input_growth_keeps_top_and_horizontal_position",
            grown.y == before_input.y
                && grown.x == before_input.x
                && grown.height > before_input.height
                && grown.y + grown.height <= work.y + work.height,
            format!(
                "before={before_input:?} after={grown:?} work={work:?} topKept={} heightGrew={}",
                grown.y == before_input.y,
                grown.height > before_input.height
            ),
        ));

        // 模拟原生拖动：只移动坐标不清空内容，随后继续输入变高必须保持拖后 x/y。
        let (hwnd, before_drag) = active_window_rect(cx, &driver)?;
        let drag_x = (before_drag.x + 48).min(work.x + work.width - before_drag.width - 8);
        let drag_y = (before_drag.y + 36).min(work.y + work.height - before_drag.height - 8);
        move_window(hwnd, drag_x, drag_y)?;
        let dragged = settle(cx, &mut driver).await?;
        let drag_applied = (dragged.x - drag_x).abs() <= 1 && (dragged.y - drag_y).abs() <= 1;
        cx.update(|app| {
            driver.view().update(app, |view, cx| {
                view.set_query_text("k", cx);
                view.set_search_outcome(sample_search("k"), cx);
                view.toggle_group(GroupKind::Results, cx);
            });
        });
        let after_input_after_drag = settle(cx, &mut driver).await?;
        checks.push(Check::new(
            "drag_position_and_top_survive_input_resize",
            drag_applied
                && after_input_after_drag.x == dragged.x
                && after_input_after_drag.y == dragged.y
                && after_input_after_drag.height != dragged.height
                && after_input_after_drag.y + after_input_after_drag.height <= work.y + work.height,
            format!(
                "hwnd={hwnd} dragged={dragged:?} requested=({drag_x},{drag_y}) afterInput={after_input_after_drag:?} work={work:?}"
            ),
        ));

        // 先记录展开搜索的内容及选择，重开后既要恢复状态，也要按这份状态的不同高度定位。
        let before_reopen_state = cx.update(|app| {
            let controller = driver.view().read(app).controller();
            (
                controller.query().to_owned(),
                controller.expanded_search(),
                controller.selected_key().map(str::to_owned),
                controller.layout().height,
                controller
                    .build_groups()
                    .into_iter()
                    .find(|group| group.kind == GroupKind::Results)
                    .map(|group| group.items.len()),
            )
        });
        // 隐藏后重新唤起：即使视图仍保持查询状态与旧尺寸，也必须按当前实际宽高重新居中。
        bridge.hide().expect("hide 应被桥受理");
        driver.tick(cx).await;
        cx.background_executor()
            .timer(Duration::from_millis(30))
            .await;
        let hidden_ok = driver.window().is_none() && !bridge.is_visible();
        let current_work_placement = WindowPlacement {
            rect: Rect::new(work.x, work.y, 800 * dpi_i / 96, 560 * dpi_i / 96),
            work_area: work,
            monitor,
            dpi,
        };
        bridge
            .show(&current_work_placement)
            .expect("重新 show 应被桥受理");
        driver.tick(cx).await;
        let reopened = settle(cx, &mut driver).await?;
        let after_reopen_state = cx.update(|app| {
            let controller = driver.view().read(app).controller();
            (
                controller.query().to_owned(),
                controller.expanded_search(),
                controller.selected_key().map(str::to_owned),
                controller.layout().height,
                controller
                    .build_groups()
                    .into_iter()
                    .find(|group| group.kind == GroupKind::Results)
                    .map(|group| group.items.len()),
            )
        });
        let reopened_centered = centered_in(reopened, work);
        let reopened_not_dragged = (reopened.x - after_input_after_drag.x).abs() > 1
            || (reopened.y - after_input_after_drag.y).abs() > 1;
        checks.push(Check::new(
            "hide_then_show_recenters_actual_window",
            hidden_ok
                && reopened_centered
                && reopened_not_dragged
                && reopened.y + reopened.height <= work.y + work.height,
            format!(
                "hidden={hidden_ok} reopened={reopened:?} oldDragged={after_input_after_drag:?} work={work:?} centered={reopened_centered}"
            ),
        ));

        checks.push(Check::new(
            "hide_then_show_restores_expanded_search_geometry",
            before_reopen_state.0 == "k"
                && before_reopen_state.1
                && before_reopen_state.2.is_some()
                && before_reopen_state.4 == Some(19)
                && before_reopen_state == after_reopen_state
                && after_input_after_drag.height > before_input.height
                && reopened.width == after_input_after_drag.width
                && reopened.height == after_input_after_drag.height
                && reopened_centered,
            format!(
                "beforeState={before_reopen_state:?} afterState={after_reopen_state:?} initial={before_input:?} beforeHide={after_input_after_drag:?} reopened={reopened:?} work={work:?}"
            ),
        ));

        // 工作区变化（Relocate）：以缩小后的工作区重新居中并保持窗口完整可见。
        let changed_work = Rect::new(work.x, work.y, work.width, (work.height - 160).max(400));
        let changed_placement = WindowPlacement {
            rect: Rect::new(work.x, work.y, 800 * dpi_i / 96, 560 * dpi_i / 96),
            work_area: changed_work,
            monitor,
            dpi,
        };
        bridge
            .relocate(&changed_placement)
            .expect("relocate 应被桥受理");
        driver.tick(cx).await;
        let relocated = settle(cx, &mut driver).await?;
        let relocated_centered = centered_in(relocated, changed_work);
        checks.push(Check::new(
            "relocate_centers_in_changed_work_area",
            relocated_centered
                && relocated.y >= changed_work.y
                && relocated.y + relocated.height <= changed_work.y + changed_work.height,
            format!(
                "changedWork={changed_work:?} relocated={relocated:?} work={work:?} centered={relocated_centered}"
            ),
        ));

        // 恢复原工作区并切换回空查询首页，先把分组全部收起，确定可复现的自然高度。
        bridge
            .show(&current_work_placement)
            .expect("恢复完整工作区 show 应被受理");
        driver.tick(cx).await;
        let _ = settle(cx, &mut driver).await?;
        cx.update(|app| {
            driver.view().update(app, |view, cx| {
                view.set_query_text("", cx);
                if view.controller().expanded_recent() {
                    view.toggle_group(GroupKind::Recent, cx);
                }
                if view.controller().expanded_pinned() {
                    view.toggle_group(GroupKind::Pinned, cx);
                }
            });
        });
        let base = settle(cx, &mut driver).await?;
        // 先测出首页完全展开时的自然高度，随后收回并拖到接近底部，留出固定余量。
        cx.update(|app| {
            driver.view().update(app, |view, cx| {
                view.toggle_group(GroupKind::Recent, cx);
                view.toggle_group(GroupKind::Pinned, cx);
            });
        });
        let natural_expanded = settle(cx, &mut driver).await?;
        cx.update(|app| {
            driver.view().update(app, |view, cx| {
                view.toggle_group(GroupKind::Recent, cx);
                view.toggle_group(GroupKind::Pinned, cx);
            });
        });
        let collapsed_again = settle(cx, &mut driver).await?;
        let (hwnd, _) = active_window_rect(cx, &driver)?;
        let target_top =
            (work.y + work.height - collapsed_again.height - 70 * dpi_i / 96).max(work.y + 24);
        move_window(hwnd, collapsed_again.x, target_top)?;
        let moved_near_bottom = settle(cx, &mut driver).await?;
        cx.update(|app| {
            driver.view().update(app, |view, cx| {
                view.toggle_group(GroupKind::Recent, cx);
                view.toggle_group(GroupKind::Pinned, cx);
            });
        });
        let overflow_rect = settle(cx, &mut driver).await?;
        let overflow_ok = moved_near_bottom.y == target_top
            && overflow_rect.y == moved_near_bottom.y
            && overflow_rect.y + overflow_rect.height <= work.y + work.height
            && overflow_rect.height < natural_expanded.height
            && overflow_rect.height > collapsed_again.height;
        checks.push(Check::new(
            "overflow_clamps_height_keeping_dragged_top",
            overflow_ok,
            format!(
                "base={base:?} collapsedAgain={collapsed_again:?} naturalExpanded={natural_expanded:?} movedNearBottom={moved_near_bottom:?} overflowRect={overflow_rect:?} work={work:?} targetTop={target_top}"
            ),
        ));

        bridge.close();
        driver.tick(cx).await;
        Ok(checks)
    }

    /// 在私有桌面子进程内启动 GPUI 应用执行验收、写报告并按结果返回退出码。
    fn run_child() -> Result<(), String> {
        let outcome: AcceptanceOutcome = Arc::new(Mutex::new(None));
        let outcome_for_run = Arc::clone(&outcome);
        gpui_kit::application()
            .with_quit_mode(gpui_kit::QuitMode::Explicit)
            .run(move |cx: &mut App| {
                let outcome = Arc::clone(&outcome_for_run);
                cx.spawn(async move |cx: &mut AsyncApp| {
                    let result = run_checks(cx).await;
                    *outcome
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                    cx.update(|app| app.quit());
                })
                .detach();
            });
        let checks = outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .ok_or_else(|| "验收未产生结果（GPUI 提前退出）".to_owned())??;
        let pass = checks.iter().all(|check| check.pass);
        let report = Report {
            mode: "p25center-real-window-private-desktop".to_owned(),
            window_desktop: current_desktop_name().unwrap_or_else(|| "unknown".to_owned()),
            checks,
            pass,
        };
        let path = std::env::var_os("RUNBA_P25CENTER_REPORT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target/p25-center.json"));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("创建报告目录失败：{error}"))?;
        }
        fs::write(
            &path,
            serde_json::to_string_pretty(&report)
                .map_err(|error| format!("序列化报告失败：{error}"))?,
        )
        .map_err(|error| format!("写入报告失败：{error}"))?;
        println!("P25center 私有桌面报告：{}", path.display());
        for check in &report.checks {
            println!(
                "[{}] {}: {}",
                if check.pass { "通过" } else { "失败" },
                check.name,
                check.detail
            );
        }
        println!(
            "P25center 私有桌面验收结论：{}",
            if pass { "通过" } else { "失败" }
        );
        if pass {
            Ok(())
        } else {
            Err("存在未通过的 P25center 真实窗口检查项".to_owned())
        }
    }

    /// 入口：父进程负责创建私有桌面并等待子进程，子进程执行验收并回报退出码。
    pub fn main() {
        if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
            match run_on_private_desktop() {
                Ok(code) => std::process::exit(code as i32),
                Err(error) => {
                    eprintln!("无法在私有桌面启动 P25center 验收：{error}");
                    std::process::exit(1);
                }
            }
        }
        let desktop = current_desktop_name().unwrap_or_default();
        if !desktop.starts_with("RunbaP25center-") {
            eprintln!("P25center 验收拒绝在非隔离桌面 `{desktop}` 运行");
            std::process::exit(2);
        }
        if let Err(error) = run_child() {
            eprintln!("P25center 验收失败：{error}");
            std::process::exit(1);
        }
    }
}
