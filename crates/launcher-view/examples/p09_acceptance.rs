// @author kongweiguang
//! P09 真实后台窗口验收入口。
//!
//! 运行方式（集成进 workspace 后，或在隔离临时工作区）：
//! `cargo run -p runba-launcher-view --example p09_acceptance -- --report target/p09-acceptance.json --screenshots <design/native>`
//!
//! 本示例用真实 GPUI 窗口（Windows D3D11 后端、屏幕外不激活、不切换桌面）渲染启动器，
//! 通过真实按键/鼠标/滚轮事件驱动输入、导航、菜单、上下文、错误回退、迟到结果与 IME，
//! 并用 `Window::render_to_image` 把最后一帧真实渲染场景读回为 PNG。不使用系统剪贴板、
//! 不启动任何系统应用、不操作真实桌面窗口；`gpui-kit/test-support` 仅由开发依赖提供，
//! 不影响正式库构建。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{
    App, AppContext as _, AsyncApp, Bounds, Context, Entity, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent,
    ScrollSource, Subscription, TouchPhase, Window, WindowHandle, point, px, size,
};
use runba_launcher_view::adapter::{GpuiLauncherDriver, LauncherUiBridge};
use runba_launcher_view::controller::{
    ActionMenuState, EmptyKind, GroupKind, LauncherLayout, MenuEntryView,
};
use runba_launcher_view::layout::{
    BRAND_SIZE, BRAND_TOP_EXTRA, CELL_PAD_TOP, TOPBAR_PAD_RIGHT, TOPBAR_PAD_TOP,
};
use runba_launcher_view::model::{
    BrandMenuAction, ContextKind, ItemMenuAction, LauncherContext, LauncherData, LauncherEvent,
    SearchOutcome, TextHighlight,
};
use runba_launcher_view::sample::{
    BROKEN_ITEM_ID, BROKEN_REASON, sample_context_matches, sample_data, sample_first_run_data,
    sample_search,
};
use runba_launcher_view::theme::{
    CONTENT_PAD_X, ICON_BOX, MIN_WINDOW_HEIGHT, NOTICE_GAP, ThemeKind,
};
use runba_launcher_view::view::LauncherView;
use runba_launcher_view::window::{open_view_window, wait_for_window_frame};
use runba_launcher_view::{CRATE_VERSION, LauncherOptions};
use runba_platform::{LauncherUi, Rect, WindowPlacement};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
struct Check {
    name: String,
    pass: bool,
    detail: String,
}

impl Check {
    /// 记录通过项，`detail` 写入可复核的实际值。
    fn pass(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: true,
            detail: detail.into(),
        }
    }

    /// 记录失败项，保留首轮失败原因供报告定位。
    fn fail(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: false,
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct ScreenshotInfo {
    file: String,
    theme: &'static str,
    scenario: &'static str,
    width: u32,
    height: u32,
    viewport_width: f32,
    viewport_height: f32,
    layout_height: f32,
    columns: usize,
}

#[derive(Clone, Debug, Serialize)]
struct Report {
    mode: String,
    crate_version: String,
    os: String,
    arch: String,
    window_desktop: String,
    checks: Vec<Check>,
    screenshots: Vec<ScreenshotInfo>,
    pass: bool,
}

/// Windows 私有桌面隔离：验收进程先在独立桌面创建不激活窗口运行子进程自己，
/// 不调用 `SwitchDesktop`、不接触用户当前桌面、不注入系统输入；子进程退出后清理桌面。
#[cfg(windows)]
mod private_desktop {
    use std::ffi::{OsStr, c_void};
    use std::mem::size_of;
    use std::ptr;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, INFINITE, PROCESS_INFORMATION,
        STARTUPINFOW, WaitForSingleObject,
    };

    /// 当前线程所属桌面的名称；用于核对确实运行在私有桌面上而不是用户桌面。
    pub fn current_desktop_name() -> Option<String> {
        // SAFETY: 只查询当前线程桌面的只读用户对象名，缓冲区为栈上定长 UTF-16 数组。
        unsafe {
            let desktop = GetThreadDesktop(GetCurrentThreadId());
            if desktop.is_null() {
                return None;
            }
            let mut buffer = [0u16; 256];
            let mut needed = 0u32;
            let ok = GetUserObjectInformationW(
                desktop as HANDLE,
                windows_sys::Win32::System::StationsAndDesktops::UOI_NAME,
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

    /// 把字符串转为以 NUL 结尾的 UTF-16，供 Win32 W 接口使用。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 按 Windows 命令行规则包住单个参数：含空白或引号时加双引号并处理尾随反斜杠。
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
                quoted.push(ch);
                backslashes = 0;
            }
        }
        quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
        quoted.push('"');
        quoted
    }

    /// 创建私有桌面并以相同参数启动验收子进程，等待退出并返回退出码。
    ///
    /// 子进程通过环境变量获知运行在隔离桌面；当前进程在子进程结束前一直持有桌面句柄，
    /// 退出时关闭桌面，不修改用户桌面、不切换输入桌面。
    pub fn run_on_private_desktop() -> Result<u32, String> {
        let exe = std::env::current_exe().map_err(|error| format!("获取自身路径失败：{error}"))?;
        let desktop_name = format!("RunbaP09-{}", std::process::id());
        let desktop_wide = wide(&desktop_name);
        // SAFETY: CreateDesktopW 仅创建新的私有桌面对象，参数均为有效 NUL 结尾 UTF-16 指针或空指针。
        let desktop = unsafe {
            CreateDesktopW(
                desktop_wide.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                0x1000_0000, // GENERIC_ALL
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
            // SAFETY: desktop 由 CreateDesktopW 返回，只在此处关闭一次。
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
        // SAFETY: 子进程继承当前进程环境变量；这两个变量仅标记隔离桌面名称，不含用户数据。
        unsafe {
            std::env::set_var("RUNBA_P09_ON_PRIVATE_DESKTOP", "1");
            std::env::set_var("RUNBA_P09_DESKTOP_NAME", &desktop_name);
        }
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: 命令行缓冲区以 NUL 结尾且可写；STARTUPINFOW 已填充 cb 与 lpDesktop；
        // 不继承句柄、不新建控制台/桌面，只把子进程放到刚创建的私有桌面。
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
        // SAFETY: process 结构由成功的 CreateProcessW 填充，等待后读取退出码并关闭两个句柄。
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
}

#[cfg(not(windows))]
mod private_desktop {
    /// 非 Windows 主机不在本任务已验范围；返回空桌面名供报告如实标注。
    pub fn current_desktop_name() -> Option<String> {
        None
    }
}

/// 验收选项：报告路径与可选截图目录（不在仓库内硬编码绝对路径）。
#[derive(Clone)]
struct Args {
    report: PathBuf,
    screenshots: Option<PathBuf>,
}

/// 解析命令行参数；未知参数立即失败，避免把拼写错误当默认运行。
fn parse_args() -> Result<Args, String> {
    let mut report = std::env::var_os("RUNBA_P09_REPORT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/p09-acceptance.json"));
    let mut screenshots = std::env::var_os("RUNBA_P09_SCREENSHOTS").map(PathBuf::from);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--report" => {
                report = args
                    .next()
                    .map(PathBuf::from)
                    .ok_or_else(|| "--report 需要路径".to_owned())?;
            }
            "--screenshots" => {
                screenshots = Some(
                    args.next()
                        .map(PathBuf::from)
                        .ok_or_else(|| "--screenshots 需要目录".to_owned())?,
                );
            }
            "--help" | "-h" => {
                println!("用法: p09_acceptance [--report <json>] [--screenshots <dir>]");
                std::process::exit(0);
            }
            other => return Err(format!("未知参数：{other}")),
        }
    }
    Ok(Args {
        report,
        screenshots,
    })
}

/// 验收宿主：连接真实视图、屏幕外真实窗口与 P10 风格事件应答，并保留事件日志用于断言。
struct Harness {
    view: Entity<LauncherView>,
    window: WindowHandle<LauncherView>,
    events: Arc<Mutex<Vec<LauncherEvent>>>,
    _subscription: Subscription,
}

/// 分组断言快照。
struct GroupSnapshot {
    kind: GroupKind,
    title: String,
    subtitle: Option<String>,
    action: Option<String>,
    total: usize,
    keys: Vec<String>,
    titles: Vec<String>,
    highlights: Vec<Vec<TextHighlight>>,
}

impl Harness {
    /// 创建视图、订阅事件应答（搜索/上下文/执行成功移动最近/失败展示错误卡）并打开真实后台窗口。
    async fn open(
        cx: &mut AsyncApp,
        data: LauncherData,
        theme: ThemeKind,
        width: f32,
    ) -> Result<Self, String> {
        let options = LauncherOptions {
            theme,
            width,
            ..Default::default()
        };
        let view = cx.update(|app| app.new(|cx| LauncherView::new(data, options, cx)));
        let events: Arc<Mutex<Vec<LauncherEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_for_sub = events.clone();
        let subscription = cx.update(|app| {
            app.subscribe(&view, move |view, event: &LauncherEvent, cx| {
                events_for_sub
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(event.clone());
                match event {
                    LauncherEvent::QueryChanged { query } => {
                        let trimmed = query.trim();
                        if !trimmed.is_empty() {
                            let outcome = sample_search(trimmed);
                            view.update(cx, |view, cx| {
                                view.set_search_outcome(outcome, cx);
                            });
                        }
                    }
                    LauncherEvent::ContextChanged {
                        context: Some(context),
                    } => {
                        let matches = sample_context_matches(context);
                        view.update(cx, |view, cx| {
                            view.set_context_matches(matches, cx);
                        });
                    }
                    LauncherEvent::Execute { item } => {
                        if item.id == BROKEN_ITEM_ID {
                            let id = item.id.clone();
                            view.update(cx, |view, cx| {
                                view.show_launch_error(id, BROKEN_REASON, cx);
                            });
                        } else {
                            let recent_id = item.id.clone();
                            let mut updated = view.read(cx).controller().data().clone();
                            if let Some(position) = updated
                                .recent
                                .iter()
                                .position(|entry| entry.id == recent_id)
                            {
                                let entry = updated.recent.remove(position);
                                updated.recent.insert(0, entry);
                            }
                            view.update(cx, |view, cx| view.set_data(updated, cx));
                        }
                    }
                    LauncherEvent::RetryLaunch { item_id } if item_id == BROKEN_ITEM_ID => {
                        let id = item_id.clone();
                        view.update(cx, |view, cx| {
                            view.show_launch_error(id, BROKEN_REASON, cx);
                        });
                    }
                    LauncherEvent::RescanRequested { failed_item_id } => {
                        let mut data = view.read(cx).controller().data().clone();
                        if let Some(failed) = failed_item_id {
                            data.recent.retain(|entry| &entry.id != failed);
                            data.pinned.retain(|entry| &entry.id != failed);
                        }
                        view.update(cx, |view, cx| {
                            view.clear_launch_error(cx);
                            view.set_data(data, cx);
                        });
                    }
                    _ => {}
                }
            })
        });
        let height = cx.update(|app| view.read(app).desired_window_height());
        // 运行在启动器创建的私有桌面上：窗口位置 (48,32) 位于该桌面左上，用户当前桌面不可见且无输入焦点。
        let bounds = Bounds::new(point(px(48.0), px(32.0)), size(px(width), px(height)));
        let window = open_view_window(cx, view.clone(), bounds, true, false, false).await?;
        Ok(Self {
            view,
            window,
            events,
            _subscription: subscription,
        })
    }

    /// 读取当前事件数量。
    fn events_len(&self) -> usize {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// 读取指定索引之后的事件副本。
    fn events_since(&self, index: usize) -> Vec<LauncherEvent> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .skip(index)
            .cloned()
            .collect()
    }

    /// 读取当前布局快照。
    fn layout(&self, cx: &mut AsyncApp) -> LauncherLayout {
        cx.update(|app| self.view.read(app).controller().layout())
    }

    /// 读取当前查询文本。
    fn query(&self, cx: &mut AsyncApp) -> String {
        cx.update(|app| self.view.read(app).controller().query().to_owned())
    }

    /// 读取当前选中键。
    fn selected(&self, cx: &mut AsyncApp) -> Option<String> {
        cx.update(|app| {
            self.view
                .read(app)
                .controller()
                .selected_key()
                .map(str::to_owned)
        })
    }

    /// 读取当前悬停键。
    fn hovered(&self, cx: &mut AsyncApp) -> Option<String> {
        cx.update(|app| {
            self.view
                .read(app)
                .controller()
                .hovered_key()
                .map(str::to_owned)
        })
    }

    /// 读取输入法组合状态。
    fn is_composing(&self, cx: &mut AsyncApp) -> bool {
        cx.update(|app| self.view.read(app).controller().is_composing())
    }

    /// 读取输入法组合区（UTF-16）。
    fn marked_range(&self, cx: &mut AsyncApp) -> Option<std::ops::Range<usize>> {
        cx.update(|app| self.view.read(app).controller().ime_marked_range())
    }

    /// 读取当前上下文种类（无上下文时为 None）。
    fn context_kind(&self, cx: &mut AsyncApp) -> Option<ContextKind> {
        cx.update(|app| {
            self.view
                .read(app)
                .controller()
                .context()
                .map(|context| context.kind)
        })
    }

    /// 读取当前启动错误。
    fn launch_error(&self, cx: &mut AsyncApp) -> Option<runba_launcher_view::LaunchError> {
        cx.update(|app| self.view.read(app).controller().launch_error().cloned())
    }

    /// 读取当前项操作菜单状态。
    fn action_menu(&self, cx: &mut AsyncApp) -> Option<ActionMenuState> {
        cx.update(|app| self.view.read(app).controller().action_menu().cloned())
    }

    /// 读取品牌菜单当前高亮索引。
    fn brand_active(&self, cx: &mut AsyncApp) -> Option<usize> {
        cx.update(|app| {
            self.view
                .read(app)
                .controller()
                .brand_menu()
                .map(|menu| menu.active)
        })
    }

    /// 读取分组简洁摘要（标题、条目键、动作文案、副标题、命中高亮），用于断言。
    fn groups(&self, cx: &mut AsyncApp) -> Vec<GroupSnapshot> {
        cx.update(|app| {
            self.view
                .read(app)
                .controller()
                .build_groups()
                .into_iter()
                .map(|group| GroupSnapshot {
                    kind: group.kind,
                    title: group.title.to_owned(),
                    subtitle: group.subtitle.map(str::to_owned),
                    action: group.action.map(|action| action.label),
                    total: group.total,
                    keys: group.items.iter().map(|item| item.key.clone()).collect(),
                    titles: group
                        .items
                        .iter()
                        .map(|item| item.item.title.clone())
                        .collect(),
                    highlights: group
                        .items
                        .iter()
                        .map(|item| item.highlights.clone())
                        .collect(),
                })
                .collect()
        })
    }

    /// 读取当前项操作菜单条目。
    fn action_menu_entries(&self, cx: &mut AsyncApp) -> Vec<MenuEntryView<ItemMenuAction>> {
        cx.update(|app| self.view.read(app).controller().item_menu_entries())
    }

    /// 读取品牌菜单条目。
    fn brand_menu_entries(&self, cx: &mut AsyncApp) -> Vec<MenuEntryView<BrandMenuAction>> {
        cx.update(|app| self.view.read(app).controller().brand_menu_entries())
    }
}

/// 在窗口更新闭包中运行操作（只借窗口与 App，不经过根视图更新）。
fn with_window<R>(
    cx: &mut AsyncApp,
    window: WindowHandle<LauncherView>,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Result<R, String> {
    cx.update(|app| app.update_window(window.into(), |_, window, cx| f(window, cx)))
        .map_err(|error| format!("窗口更新失败：{error}"))
}

/// 在视图更新闭包中运行操作（需要 `Context<LauncherView>` 的公开视图方法）。
fn with_view<R>(
    cx: &mut AsyncApp,
    window: WindowHandle<LauncherView>,
    f: impl FnOnce(&mut LauncherView, &mut Window, &mut Context<LauncherView>) -> R,
) -> Result<R, String> {
    cx.update(|app| window.update(app, |view, window, cx| f(view, window, cx)))
        .map_err(|error| format!("视图更新失败：{error}"))
}

/// 等待若干帧，让 GPUI 处理通知、窗口高度同步与重绘。
async fn pump(cx: &mut AsyncApp, ticks: usize) {
    for _ in 0..ticks {
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 等待当前状态真正完成下一次绘制，确保菜单/浮层新命中区域已进入 rendered frame。
///
/// 仅靠固定时间等待在真实 D3D/玻璃渲染下会出现“控制器已打开菜单但命中框仍是上一帧”
/// 的竞态，导致真实点击穿过菜单落到下层单元格；这里用 GPUI 帧回调而不是重试点击，
/// 点击仍只以真实坐标派发一次，不掩盖菜单本身无法点击的问题。
async fn wait_ui_frame(cx: &mut AsyncApp, harness: &Harness) -> Result<(), String> {
    wait_for_window_frame(cx, harness.window, Duration::from_secs(5)).await
}

/// 等待窗口内容尺寸与视图配置宽度、布局高度一致，并再等一帧确保该尺寸已绘制。
async fn settle(cx: &mut AsyncApp, harness: &Harness) -> Result<(), String> {
    let mut last = (0.0f32, 0.0f32, 0.0f32);
    for _ in 0..40 {
        pump(cx, 2).await;
        let layout = harness.layout(cx);
        let (window_width, window_height) = with_window(cx, harness.window, |window, _| {
            let viewport = window.viewport_size();
            (viewport.width.as_f32(), viewport.height.as_f32())
        })?;
        last = (layout.height, window_height, window_width);
        if (layout.height - window_height).abs() < 1.0 && (layout.width - window_width).abs() < 1.0
        {
            pump(cx, 1).await;
            let layout = harness.layout(cx);
            let (window_width, window_height) = with_window(cx, harness.window, |window, _| {
                let viewport = window.viewport_size();
                (viewport.width.as_f32(), viewport.height.as_f32())
            })?;
            if (layout.height - window_height).abs() < 1.0
                && (layout.width - window_width).abs() < 1.0
            {
                return Ok(());
            }
        }
    }
    Err(format!(
        "窗口尺寸未跟随布局：layout_h={:.1} window_h={:.1} window_w={:.1}",
        last.0, last.1, last.2
    ))
}

/// 派发一次真实按键（合成按键同样走 GPUI 的 KeyDown → InputHandler 路径）。
fn dispatch_key(
    cx: &mut AsyncApp,
    harness: &Harness,
    key: &str,
    key_char: Option<&str>,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Result<bool, String> {
    let keystroke = Keystroke {
        modifiers: Modifiers {
            control: ctrl,
            alt,
            shift,
            platform: false,
            function: false,
        },
        key: key.to_owned(),
        key_char: key_char.map(str::to_owned),
    };
    with_window(cx, harness.window, |window, cx| {
        window.dispatch_keystroke(keystroke, cx)
    })
}

/// 逐个字符派发普通按键；文本经 `EntityInputHandler::replace_text_in_range` 提交。
async fn type_text(cx: &mut AsyncApp, harness: &Harness, text: &str) -> Result<(), String> {
    for ch in text.chars() {
        let key = ch.to_string();
        dispatch_key(cx, harness, &key, Some(&key), false, false, false)?;
    }
    pump(cx, 2).await;
    Ok(())
}

/// 派发真实鼠标移动，触发 GPUI 命中与悬停监听。
fn dispatch_mouse_move(cx: &mut AsyncApp, harness: &Harness, x: f32, y: f32) -> Result<(), String> {
    with_window(cx, harness.window, |window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(x), px(y)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        true
    })?;
    Ok(())
}

/// 派发真实鼠标按下与抬起，走 GPUI 点击识别与元素的 `on_click` 处理器。
async fn dispatch_mouse_click(
    cx: &mut AsyncApp,
    harness: &Harness,
    x: f32,
    y: f32,
    button: MouseButton,
) -> Result<(), String> {
    let position = point(px(x), px(y));
    with_window(cx, harness.window, |window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        true
    })?;
    pump(cx, 2).await;
    Ok(())
}

/// 点击品牌按钮打开菜单并等待菜单命中框完成绘制，避免在上一帧上误点下层元素。
async fn click_brand_button(
    cx: &mut AsyncApp,
    harness: &Harness,
    x: f32,
    y: f32,
) -> Result<(), String> {
    // 先等上一菜单关闭绘制完成，避免旧菜单遮罩/命中框拦截品牌按钮点击；
    // 点击菜单项前也必须等新菜单绘制完成，否则仍按上一帧命中下层单元格。
    wait_ui_frame(cx, harness).await?;
    dispatch_mouse_click(cx, harness, x, y, MouseButton::Left).await?;
    pump(cx, 1).await;
    wait_ui_frame(cx, harness).await
}

/// 派发鼠标滚轮事件；`lines` 为正向下滚动。
async fn dispatch_scroll(
    cx: &mut AsyncApp,
    harness: &Harness,
    x: f32,
    y: f32,
    lines: f32,
) -> Result<(), String> {
    with_window(cx, harness.window, |window, cx| {
        window.dispatch_event(
            PlatformInput::Scroll(ScrollEvent {
                position: point(px(x), px(y)),
                delta: ScrollDelta::Lines(point(0.0, lines)),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::default(),
                source: ScrollSource::Pointer,
            }),
            cx,
        );
        true
    })?;
    pump(cx, 2).await;
    Ok(())
}

/// 计算条目图标在窗口坐标中的实际中心点，供真实鼠标事件定位。
///
/// 图标区域位于单元顶部内距之后、46px 图标盒中心，而不是整个单元或标题中心；
/// 紧凑布局调整单元高度、顶栏或内距时，鼠标命中点随布局常量与当前矩形移动。
fn item_icon_center(layout: &LauncherLayout, key: &str) -> Option<(f32, f32)> {
    let rect = layout.item_window_rect(key)?;
    Some((rect.center_x(), rect.y + CELL_PAD_TOP + ICON_BOX / 2.0))
}

/// 校验真实窗口视口尺寸与当前控制器布局一致，避免按历史写死高度验收。
fn window_matches_layout(
    cx: &mut AsyncApp,
    harness: &Harness,
    layout: &LauncherLayout,
) -> Result<bool, String> {
    let viewport = with_window(cx, harness.window, |window, _| window.viewport_size())?;
    Ok((viewport.width.as_f32() - layout.width).abs() < 1.0
        && (viewport.height.as_f32() - layout.height).abs() < 1.0)
}

/// 从真实主显示器获取工作区和缩放，避免验收把固定分辨率当作当前机器的几何。
#[cfg(windows)]
fn adapter_test_placement() -> Result<WindowPlacement, String> {
    runba_platform::windows::display_info_for_point(0, 0)
        .map(|display| display.placement(800.0, 560.0))
}

/// Unix 验收复用平台会话的显示器探测，不能把 Windows 的固定工作区带到其他环境。
#[cfg(unix)]
fn adapter_test_placement() -> Result<WindowPlacement, String> {
    let placement = runba_platform::unix::compute_window_placement(800, 560);
    let monitor = placement.monitor.ok_or_else(|| {
        placement
            .degraded
            .unwrap_or_else(|| "无法读取显示器".to_owned())
    })?;
    let scale = if monitor.scale.is_finite() && monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    };
    let dpi = (scale * 96.0).round().clamp(96.0, 768.0) as u32;
    Ok(WindowPlacement {
        rect: Rect::new(
            placement.x,
            placement.y,
            placement.width as i32,
            placement.height as i32,
        ),
        work_area: Rect::new(
            monitor.work_x,
            monitor.work_y,
            monitor.work_width as i32,
            monitor.work_height as i32,
        ),
        monitor: Rect::new(
            monitor.x,
            monitor.y,
            monitor.width as i32,
            monitor.height as i32,
        ),
        dpi,
    })
}

/// 未接入显示器探测的平台明确报错，不能用虚构工作区冒充真实验收。
#[cfg(not(any(windows, unix)))]
fn adapter_test_placement() -> Result<WindowPlacement, String> {
    Err("当前平台不支持读取验收显示器工作区".to_owned())
}

/// 直接读取私有桌面中本窗口的 Win32 外框和客户区，独立核对桥接矩形与实际尺寸。
#[cfg(windows)]
fn adapter_window_geometry(
    cx: &mut AsyncApp,
    handle: WindowHandle<LauncherView>,
) -> Result<(Rect, Rect), String> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};

    with_window(cx, handle, |window, _| {
        let raw = window
            .window_handle()
            .map_err(|error| format!("读取窗口句柄失败：{error}"))?;
        let hwnd = match raw.as_raw() {
            RawWindowHandle::Win32(handle) => handle.hwnd.get() as HWND,
            _ => return Err("验收窗口不是 Win32 窗口".to_owned()),
        };
        let mut outer: RECT = unsafe { std::mem::zeroed() };
        let mut client: RECT = unsafe { std::mem::zeroed() };
        let mut origin = POINT { x: 0, y: 0 };
        // 安全：句柄来自本验收窗口；三个 API 只读几何，输出均指向有效栈变量。
        if unsafe { GetWindowRect(hwnd, &mut outer) } == 0
            || unsafe { GetClientRect(hwnd, &mut client) } == 0
            || unsafe { ClientToScreen(hwnd, &mut origin) } == 0
        {
            return Err(format!(
                "读取窗口几何失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        Ok((
            Rect::new(
                outer.left,
                outer.top,
                outer.right - outer.left,
                outer.bottom - outer.top,
            ),
            Rect::new(
                origin.x,
                origin.y,
                client.right - client.left,
                client.bottom - client.top,
            ),
        ))
    })?
}

/// 非 Windows 暂以 GPUI 窗口边界核对；原生外框的独立证据仅在 Windows 提供。
#[cfg(not(windows))]
fn adapter_window_geometry(
    cx: &mut AsyncApp,
    handle: WindowHandle<LauncherView>,
) -> Result<(Rect, Rect), String> {
    with_window(cx, handle, |window, _| {
        let bounds = window.bounds();
        let scale = window.scale_factor();
        let rect = Rect::new(
            (bounds.origin.x.as_f32() * scale).round() as i32,
            (bounds.origin.y.as_f32() * scale).round() as i32,
            (bounds.size.width.as_f32() * scale).round() as i32,
            (bounds.size.height.as_f32() * scale).round() as i32,
        );
        (rect, rect)
    })
}

/// 校验布局高度满足顶部栏/上下文行 + 视口高度约束（不低于窗口最小高度）。
fn layout_height_consistent(layout: &LauncherLayout) -> bool {
    let expected = (layout.viewport_y + layout.viewport_height).max(MIN_WINDOW_HEIGHT);
    (layout.height - expected).abs() < 0.5
}

/// 计算分组右侧展开按钮的点击点（分组头在窗口坐标中的右侧）。
fn group_action_point(layout: &LauncherLayout, index: usize) -> Option<(f32, f32)> {
    let group = layout.groups.get(index)?;
    let y = layout.viewport_y + group.head.y + group.head.height / 2.0 - layout.scroll_top;
    Some((group.head.right() - 26.0, y))
}

/// 品牌按钮中心：按共享顶栏内距、品牌尺寸和顶部偏移计算，跟随紧凑顶栏。
fn brand_button_point(width: f32) -> (f32, f32) {
    (
        width - TOPBAR_PAD_RIGHT - BRAND_SIZE / 2.0,
        TOPBAR_PAD_TOP + BRAND_TOP_EXTRA + BRAND_SIZE / 2.0,
    )
}

/// 品牌菜单第 `index` 项的点击点，按渲染常量（内距 6、标签 24、项高 34、分隔 11）计算。
fn brand_menu_item_point(
    width: f32,
    entries: &[MenuEntryView<BrandMenuAction>],
    index: usize,
) -> Option<(f32, f32)> {
    let left = width - 16.0 - 238.0;
    let mut y = 60.0 + 6.0 + 24.0;
    for (position, entry) in entries.iter().enumerate() {
        if entry.separator_before {
            y += 11.0;
        }
        if position == index {
            return Some((left + 238.0 / 2.0, y + 17.0));
        }
        y += 34.0;
    }
    None
}

/// 按动作定位品牌菜单项索引，避免新增菜单项后依赖旧位置误触其他动作。
fn brand_menu_action_index(
    entries: &[MenuEntryView<BrandMenuAction>],
    action: BrandMenuAction,
) -> Option<usize> {
    entries
        .iter()
        .position(|entry| entry.action == action && entry.enabled)
}

/// 按动作计算品牌菜单项点击点，与按位置定位共用同一真实渲染几何。
///
/// 固定/取消固定与隐藏等动作在菜单中位置可能随产品迭代改变；用动作查找索引
/// 再计算坐标，既不绕过真实鼠标路径，也不会在菜单新增项后点错动作。
fn brand_menu_action_point(
    width: f32,
    entries: &[MenuEntryView<BrandMenuAction>],
    action: BrandMenuAction,
) -> Option<(f32, f32)> {
    let index = brand_menu_action_index(entries, action)?;
    brand_menu_item_point(width, entries, index)
}

/// 当前项操作菜单第 `index` 项的点击点，按渲染常量（内距 6、标签 24、项高 33）计算。
fn action_menu_item_point(menu: &ActionMenuState, index: usize) -> (f32, f32) {
    let placement = menu.placement;
    (
        placement.left + placement.width / 2.0,
        placement.top + 6.0 + 24.0 + 33.0 * index as f32 + 16.5,
    )
}

/// 界面坐标点（逻辑像素）。
type PointF = (f32, f32);

/// 一次验收运行产出的检查项与截图清单。
type CheckBundle = (Vec<Check>, Vec<ScreenshotInfo>);

/// 验收任务返回给主线程的结果类型。
type AcceptanceOutcome = Result<CheckBundle, String>;

/// 启动失败提示卡三个操作按钮的窗口坐标中心：重试、重新扫描、查看诊断。
fn notice_button_points(layout: &LauncherLayout, width: f32) -> Option<(PointF, PointF, PointF)> {
    let notice = layout.notice?;
    let y = notice.y + layout.viewport_y - layout.scroll_top + notice.height / 2.0;
    let diagnose_x = width - CONTENT_PAD_X - notice.width + notice.width - 12.0 - 12.0;
    let diagnose = (diagnose_x, y);
    let rescan = (diagnose_x - 12.0 - 4.0 - 29.0, y);
    let retry = (rescan.0 - 29.0 - 4.0 - 19.5, y);
    Some((retry, rescan, diagnose))
}

/// 读取真实窗口渲染帧并保存为 PNG；返回物理像素尺寸供报告记录。
async fn capture(
    cx: &mut AsyncApp,
    harness: &Harness,
    dir: &Path,
    file: &str,
    theme: &'static str,
    scenario: &'static str,
    columns: usize,
) -> Result<ScreenshotInfo, String> {
    settle(cx, harness).await?;
    let image = cx
        .update(|app| {
            harness
                .window
                .update(app, |_, window, _| window.render_to_image())
        })
        .map_err(|error| format!("截取窗口帧失败（窗口更新）：{error}"))?
        .map_err(|error| format!("截取窗口帧失败（D3D 读回）：{error}"))?;
    let width = image.width();
    let height = image.height();
    let target = dir.join(file);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("创建截图目录失败：{error}"))?;
    }
    image
        .save(&target)
        .map_err(|error| format!("保存截图 {} 失败：{error}", target.display()))?;
    let viewport = with_window(cx, harness.window, |window, _| window.viewport_size())?;
    let layout = harness.layout(cx);
    Ok(ScreenshotInfo {
        file: file.to_owned(),
        theme,
        scenario,
        width,
        height,
        viewport_width: viewport.width.as_f32(),
        viewport_height: viewport.height.as_f32(),
        layout_height: layout.height,
        columns,
    })
}

/// 若配置了截图目录则保存当前真实窗口帧；否则只等待布局与窗口尺寸同步。
async fn capture_if(
    cx: &mut AsyncApp,
    save_dir: &Option<PathBuf>,
    harness: &Harness,
    file: &str,
    theme: &'static str,
    scenario: &'static str,
    columns: usize,
) -> Result<Option<ScreenshotInfo>, String> {
    match save_dir {
        Some(dir) => Ok(Some(
            capture(cx, harness, dir, file, theme, scenario, columns).await?,
        )),
        None => {
            settle(cx, harness).await?;
            Ok(None)
        }
    }
}

/// 记录一条检查结果。
fn record(checks: &mut Vec<Check>, name: &str, condition: bool, detail: impl Into<String>) {
    if condition {
        checks.push(Check::pass(name, detail));
    } else {
        checks.push(Check::fail(name, detail));
    }
}

/// 记录截图结果（如配置了目录）。
fn push_shot(shots: &mut Vec<ScreenshotInfo>, info: Option<ScreenshotInfo>) {
    if let Some(info) = info {
        shots.push(info);
    }
}

/// 切换主题并同步一帧。
async fn set_theme(cx: &mut AsyncApp, harness: &Harness, theme: ThemeKind) -> Result<(), String> {
    with_view(cx, harness.window, |view, _, cx| view.set_theme(theme, cx))?;
    settle(cx, harness).await
}

/// 执行全部真实窗口验收；返回 `Err` 表示未捕获的底层错误，检查项自身失败记录在报告中。
/// 定位场景使用实际工作区和窗口客户区，避免固定 DPI 或占位尺寸掩盖重开时的错误；
/// 手动选中的失效条目移除后需验证回车保护与重新导航，避免把选中回退当成恢复；
/// 全程仅驱动隔离窗口，不借用用户桌面或系统剪贴板。
async fn run_all(
    cx: &mut AsyncApp,
    args: &Args,
) -> Result<(Vec<Check>, Vec<ScreenshotInfo>), String> {
    let mut checks = Vec::new();
    let mut shots = Vec::new();
    let save_dir = &args.screenshots;
    let max_window_height = LauncherOptions::default().max_window_height;

    // ---------------------------------------------------------------------
    // 1. 日常首页：8 列、两行最近 + 一行固定、双主题、展开/收起、悬停与键盘/鼠标切换
    // ---------------------------------------------------------------------
    {
        let harness = Harness::open(cx, sample_data(), ThemeKind::Dark, 800.0).await?;
        settle(cx, &harness).await?;
        let layout = harness.layout(cx);
        let groups = harness.groups(cx);
        record(
            &mut checks,
            "home_800_eight_columns",
            layout.columns == 8 && (layout.width - 800.0).abs() < 0.5,
            format!(
                "列数 {}，逻辑宽 {:.1}，单元格宽 {:.1}",
                layout.columns,
                layout.width,
                layout.content_width / 8.0
            ),
        );
        record(
            &mut checks,
            "home_groups_recent_pinned",
            groups.len() == 2
                && groups[0].kind == GroupKind::Recent
                && groups[0].title == "最近使用"
                && groups[0].total == 26
                && groups[0].keys.len() == 16
                && groups[0].action.as_deref() == Some("展开（26）")
                && groups[1].kind == GroupKind::Pinned
                && groups[1].title == "已固定"
                && groups[1].total == 10
                && groups[1].keys.len() == 8
                && groups[1].action.as_deref() == Some("全部"),
            format!(
                "最近 {}/{} 动作 {:?}；固定 {}/{} 动作 {:?}",
                groups[0].keys.len(),
                groups[0].total,
                groups[0].action,
                groups[1].keys.len(),
                groups[1].total,
                groups[1].action
            ),
        );
        record(
            &mut checks,
            "home_first_item_selected",
            harness.selected(cx).as_deref() == Some("recent:app:zed"),
            format!("选中 {:?}", harness.selected(cx)),
        );
        let collapsed_home_height = layout.height;
        record(
            &mut checks,
            "home_window_matches_layout_800x440",
            layout_height_consistent(&layout)
                && layout.height <= max_window_height + 0.5
                && layout.content_height <= layout.viewport_height + 0.5
                && window_matches_layout(cx, &harness, &layout)?,
            format!(
                "布局 {:.0}x{:.0} content={:.1} viewport={:.1}",
                layout.width, layout.height, layout.content_height, layout.viewport_height
            ),
        );
        push_shot(
            &mut shots,
            capture_if(cx, save_dir, &harness, "dark-home.png", "dark", "home", 8).await?,
        );

        // 展开最近使用：真实鼠标点击分组右侧动作，高度随内容增长，再点击收起。
        let layout = harness.layout(cx);
        let (action_x, action_y) = group_action_point(&layout, 0).ok_or("找不到第一个分组动作")?;
        dispatch_mouse_click(cx, &harness, action_x, action_y, MouseButton::Left).await?;
        settle(cx, &harness).await?;
        let layout = harness.layout(cx);
        let groups = harness.groups(cx);
        let expanded = cx.update(|app| harness.view.read(app).controller().expanded_recent());
        record(
            &mut checks,
            "mouse_click_expands_recent_to_26",
            expanded
                && groups[0].keys.len() == 26
                && groups[0].action.as_deref() == Some("收起")
                && layout.height > collapsed_home_height + 0.5
                && layout.height <= max_window_height + 0.5
                && layout_height_consistent(&layout)
                && window_matches_layout(cx, &harness, &layout)?,
            format!(
                "shown={} action={:?} height={:.1} collapsed={:.1} max={:.1}",
                groups[0].keys.len(),
                groups[0].action,
                layout.height,
                collapsed_home_height,
                max_window_height
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-expanded-recent.png",
                "dark",
                "expanded-recent",
                8,
            )
            .await?,
        );
        let layout = harness.layout(cx);
        let (action_x, action_y) = group_action_point(&layout, 0).ok_or("找不到收起动作")?;
        dispatch_mouse_click(cx, &harness, action_x, action_y, MouseButton::Left).await?;
        settle(cx, &harness).await?;
        let collapsed_layout = harness.layout(cx);
        record(
            &mut checks,
            "mouse_click_collapses_recent_to_two_rows",
            harness.groups(cx)[0].keys.len() == 16
                && (collapsed_layout.height - collapsed_home_height).abs() < 0.5
                && layout_height_consistent(&collapsed_layout)
                && window_matches_layout(cx, &harness, &collapsed_layout)?,
            format!(
                "shown={} height={:.1} expected={:.1}",
                harness.groups(cx)[0].keys.len(),
                collapsed_layout.height,
                collapsed_home_height
            ),
        );

        // 双主题：切到亮色截图后回暗色。
        set_theme(cx, &harness, ThemeKind::Light).await?;
        push_shot(
            &mut shots,
            capture_if(cx, save_dir, &harness, "light-home.png", "light", "home", 8).await?,
        );
        set_theme(cx, &harness, ThemeKind::Dark).await?;

        // 悬停只随真实鼠标移动变化：方向键移动选中项不改悬停键。
        let layout = harness.layout(cx);
        let (zed_x, zed_y) =
            item_icon_center(&layout, "recent:app:zed").ok_or("找不到 zed 格图标")?;
        dispatch_mouse_move(cx, &harness, zed_x, zed_y)?;
        pump(cx, 2).await;
        record(
            &mut checks,
            "hover_follows_real_mouse_move",
            harness.hovered(cx).as_deref() == Some("recent:app:zed"),
            format!("悬停 {:?}", harness.hovered(cx)),
        );
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        pump(cx, 1).await;
        record(
            &mut checks,
            "keyboard_moves_selection_without_moving_hover",
            harness.selected(cx).as_deref() == Some("recent:app:vscode")
                && harness.hovered(cx).as_deref() == Some("recent:app:zed"),
            format!(
                "选中 {:?}，悬停 {:?}",
                harness.selected(cx),
                harness.hovered(cx)
            ),
        );
        let (vscode_x, vscode_y) =
            item_icon_center(&layout, "recent:app:vscode").ok_or("找不到 vscode 格图标")?;
        dispatch_mouse_move(cx, &harness, vscode_x, vscode_y)?;
        pump(cx, 2).await;
        record(
            &mut checks,
            "hover_switches_on_new_pointer_position",
            harness.hovered(cx).as_deref() == Some("recent:app:vscode")
                && harness.selected(cx).as_deref() == Some("recent:app:vscode"),
            format!(
                "选中 {:?}，悬停 {:?}",
                harness.selected(cx),
                harness.hovered(cx)
            ),
        );

        // 跨组二维导航：col1 下移一行、再到固定组 col1，再上移回原格。
        dispatch_key(cx, &harness, "left", None, false, false, false)?;
        pump(cx, 1).await;
        dispatch_key(cx, &harness, "down", None, false, false, false)?;
        pump(cx, 1).await;
        let after_down = harness.selected(cx);
        dispatch_key(cx, &harness, "down", None, false, false, false)?;
        pump(cx, 1).await;
        let after_down2 = harness.selected(cx);
        dispatch_key(cx, &harness, "up", None, false, false, false)?;
        pump(cx, 1).await;
        let after_up = harness.selected(cx);
        record(
            &mut checks,
            "arrow_navigation_crosses_rows_and_groups",
            after_down.as_deref() == Some("recent:app:cockpit")
                && after_down2.as_deref() == Some("pinned:app:screenshot")
                && after_up.as_deref() == Some("recent:app:cockpit"),
            format!("down={after_down:?} down2={after_down2:?} up={after_up:?}"),
        );

        // 鼠标点击第二格 kerminal：选中并执行；宿主把最近项提到首位，选中仍按 ID 保持。
        let before_click = harness.events_len();
        let (kerm_x, kerm_y) =
            item_icon_center(&layout, "recent:app:kerminal").ok_or("找不到 kerminal 格图标")?;
        dispatch_mouse_click(cx, &harness, kerm_x, kerm_y, MouseButton::Left).await?;
        pump(cx, 2).await;
        let click_events = harness.events_since(before_click);
        let executed_id = click_events.iter().find_map(|event| match event {
            LauncherEvent::Execute { item } => Some(item.id.clone()),
            _ => None,
        });
        let recent_first = cx.update(|app| {
            harness
                .view
                .read(app)
                .controller()
                .data()
                .recent
                .first()
                .map(|item| item.id.clone())
        });
        record(
            &mut checks,
            "mouse_click_executes_and_host_moves_recent",
            executed_id.as_deref() == Some("app:kerminal")
                && recent_first.as_deref() == Some("app:kerminal")
                && harness.selected(cx).as_deref() == Some("recent:app:kerminal"),
            format!(
                "executed={executed_id:?} recent_first={recent_first:?} selected={:?}",
                harness.selected(cx)
            ),
        );
        drop(harness);
    }

    // ---------------------------------------------------------------------
    // 2. 输入 k 搜索：契约样本、高亮、迟到结果按 ID 保持与目标消失不误启动、Esc 恢复首页选择、未修饰方向键始终导航
    // ---------------------------------------------------------------------
    {
        let harness = Harness::open(cx, sample_data(), ThemeKind::Dark, 800.0).await?;
        settle(cx, &harness).await?;
        let before_type = harness.events_len();
        type_text(cx, &harness, "k").await?;
        settle(cx, &harness).await?;
        let groups = harness.groups(cx);
        let event_ok = harness
            .events_since(before_type)
            .iter()
            .any(|event| matches!(event, LauncherEvent::QueryChanged { query } if query == "k"));
        let control_hit = groups.first().and_then(|group| {
            group
                .titles
                .iter()
                .position(|title| title == "控制面板")
                .map(|index| (index, group.highlights[index].clone()))
        });
        record(
            &mut checks,
            "type_k_runs_contract_sample_search",
            harness.query(cx) == "k"
                && event_ok
                && groups.len() == 2
                && groups[0].kind == GroupKind::Results
                && groups[0].title == "搜索结果"
                && groups[0].subtitle.as_deref() == Some("应用与系统入口")
                && groups[0].total == 19
                && groups[0].keys.len() == 16
                && groups[0].action.as_deref() == Some("展开（19）")
                && groups[1].kind == GroupKind::Matches
                && groups[1].title == "匹配结果"
                && groups[1].subtitle.as_deref() == Some("可直接处理当前输入")
                && groups[1].titles.len() == 4
                && groups[1].titles.iter().any(|title| title == "计算稿纸")
                && control_hit.as_ref().is_some_and(|(index, hit)| {
                    *index < 8 && hit == &vec![TextHighlight::new(0, 1)]
                })
                && harness.selected(cx).as_deref() == Some("results:app:kerminal"),
            format!(
                "query={:?} results={}/{} action={:?} matches={} control_hit={:?} selected={:?}",
                harness.query(cx),
                groups[0].keys.len(),
                groups[0].total,
                groups[0].action,
                groups.get(1).map(|group| group.titles.len()).unwrap_or(0),
                control_hit,
                harness.selected(cx)
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-search-k.png",
                "dark",
                "search-k",
                8,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Light).await?;
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "light-search-k.png",
                "light",
                "search-k",
                8,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Dark).await?;

        // 展开搜索结果：真实鼠标点击右侧动作，第三行 3 项出现，选中项按 ID 保持。
        let layout = harness.layout(cx);
        let collapsed_search_height = layout.height;
        let (action_x, action_y) =
            group_action_point(&layout, 0).ok_or("找不到搜索结果展开动作")?;
        dispatch_mouse_click(cx, &harness, action_x, action_y, MouseButton::Left).await?;
        settle(cx, &harness).await?;
        let layout = harness.layout(cx);
        let groups = harness.groups(cx);
        record(
            &mut checks,
            "mouse_expands_search_results_by_id",
            groups[0].keys.len() == 19
                && groups[0].action.as_deref() == Some("收起")
                && harness.selected(cx).as_deref() == Some("results:app:kerminal")
                && layout.height > collapsed_search_height + 0.5
                && layout.height <= max_window_height + 0.5
                && layout_height_consistent(&layout)
                && window_matches_layout(cx, &harness, &layout)?,
            format!(
                "shown={} action={:?} selected={:?} height={:.1} collapsed={:.1}",
                groups[0].keys.len(),
                groups[0].action,
                harness.selected(cx),
                layout.height,
                collapsed_search_height
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-search-k-expanded.png",
                "dark",
                "expanded-search",
                8,
            )
            .await?,
        );
        let layout = harness.layout(cx);
        let (action_x, action_y) =
            group_action_point(&layout, 0).ok_or("找不到搜索结果收起动作")?;
        dispatch_mouse_click(cx, &harness, action_x, action_y, MouseButton::Left).await?;
        settle(cx, &harness).await?;

        // 未修饰四方向键在结果存在时始终二维导航，即使光标在末尾或中间也不移动光标。
        let caret_at_end = cx.update(|app| harness.view.read(app).controller().text_caret());
        dispatch_key(cx, &harness, "left", None, false, false, false)?;
        pump(cx, 1).await;
        let left_selected = harness.selected(cx);
        let left_caret = cx.update(|app| harness.view.read(app).controller().text_caret());
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        pump(cx, 1).await;
        let right_selected = harness.selected(cx);
        let right_caret = cx.update(|app| harness.view.read(app).controller().text_caret());
        dispatch_key(cx, &harness, "down", None, false, false, false)?;
        pump(cx, 1).await;
        let down_selected = harness.selected(cx);
        let down_caret = cx.update(|app| harness.view.read(app).controller().text_caret());
        dispatch_key(cx, &harness, "up", None, false, false, false)?;
        pump(cx, 1).await;
        let up_selected = harness.selected(cx);
        dispatch_key(cx, &harness, "home", None, false, false, false)?;
        pump(cx, 1).await;
        let home_caret = cx.update(|app| harness.view.read(app).controller().text_caret());
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        pump(cx, 1).await;
        let mid_selected = harness.selected(cx);
        let mid_caret = cx.update(|app| harness.view.read(app).controller().text_caret());
        let selected_before_shift = harness.selected(cx);
        dispatch_key(cx, &harness, "right", None, false, false, true)?;
        pump(cx, 1).await;
        let shifted_selected = harness.selected(cx);
        let shifted_selection =
            cx.update(|app| harness.view.read(app).controller().text_selection());
        dispatch_key(cx, &harness, "end", None, false, false, false)?;
        pump(cx, 1).await;
        let end_caret = cx.update(|app| harness.view.read(app).controller().text_caret());
        record(
            &mut checks,
            "plain_arrows_navigate_results_and_preserve_caret",
            caret_at_end == 1
                && left_selected.as_deref() == Some("results:app:kerminal")
                && left_caret == 1
                && right_selected.as_deref() == Some("results:app:krita")
                && right_caret == 1
                && down_selected != right_selected
                && down_caret == 1
                && up_selected.as_deref() == Some("results:app:krita")
                && home_caret == 0
                && mid_selected.as_deref() == Some("results:app:kimi")
                && mid_caret == 0
                && shifted_selected == selected_before_shift
                && shifted_selection == (0..1)
                && end_caret == 1,
            format!(
                "left={left_selected:?}@{left_caret} right={right_selected:?}@{right_caret} down={down_selected:?}@{down_caret} up={up_selected:?} home@{home_caret} mid={mid_selected:?}@{mid_caret} shift={shifted_selected:?}/{shifted_selection:?} end@{end_caret}"
            ),
        );

        // 迟到结果：同查询重排保持原 ID 选中（kimi 提前到首位）；用户已导航且目标消失时清空选择，回车不误启动。
        let before_late = harness.selected(cx);
        let mut late = sample_search("k");
        late.results.retain(|hit| hit.item.id != "app:kerminal");
        if let Some(pos) = late
            .results
            .iter()
            .position(|hit| hit.item.id == "app:kimi")
        {
            let hit = late.results.remove(pos);
            late.results.insert(0, hit);
        }
        let accepted = with_view(cx, harness.window, |view, _, cx| {
            view.set_search_outcome(late.clone(), cx)
        })?;
        pump(cx, 1).await;
        let after_late = harness.selected(cx);
        let mut removed = late.clone();
        removed.results.retain(|hit| hit.item.id != "app:kimi");
        let accepted2 = with_view(cx, harness.window, |view, _, cx| {
            view.set_search_outcome(removed, cx)
        })?;
        pump(cx, 1).await;
        let after_removed = harness.selected(cx);
        let before_enter = harness.events_len();
        dispatch_key(cx, &harness, "enter", None, false, false, false)?;
        pump(cx, 1).await;
        let enter_events = harness.events_since(before_enter);
        let no_execute = !enter_events.iter().any(|event| {
            matches!(
                event,
                LauncherEvent::Execute { .. } | LauncherEvent::ExecuteInstant { .. }
            )
        });
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        pump(cx, 1).await;
        let recovered = harness.selected(cx);
        let stale_rejected = with_view(cx, harness.window, |view, _, cx| {
            view.set_search_outcome(SearchOutcome::empty("old-query"), cx)
        })?;
        record(
            &mut checks,
            "late_results_keep_selection_by_id",
            accepted
                && before_late.as_deref() == Some("results:app:kimi")
                && after_late.as_deref() == Some("results:app:kimi"),
            format!("before={before_late:?} after={after_late:?} accepted={accepted}"),
        );
        record(
            &mut checks,
            "late_removed_target_clears_selection_until_next_navigation",
            accepted2
                && after_removed.is_none()
                && no_execute
                && recovered.as_deref() == Some("results:app:krita")
                && !stale_rejected,
            format!(
                "after_removed={after_removed:?} no_execute={no_execute} recovered={recovered:?} stale_accepted={stale_rejected}"
            ),
        );

        // 方向键导航后继续键入：输入框保持焦点，字符提交直接更新查询并触发新搜索。
        let before_typing = harness.events_len();
        type_text(cx, &harness, "x").await?;
        pump(cx, 2).await;
        let typed_query = harness.query(cx);
        let query_changed = harness
            .events_since(before_typing)
            .iter()
            .any(|event| matches!(event, LauncherEvent::QueryChanged { query } if query == "kx"));
        record(
            &mut checks,
            "typing_after_arrow_navigation_updates_query",
            typed_query == "kx" && query_changed,
            format!("query={typed_query:?} query_changed={query_changed}"),
        );

        // Esc 清空查询并恢复离开首页前的选择（首页未移动过 → zed）。
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        settle(cx, &harness).await?;
        record(
            &mut checks,
            "escape_clears_query_and_restores_home_selection",
            harness.query(cx).is_empty()
                && harness.selected(cx).as_deref() == Some("recent:app:zed"),
            format!(
                "query={:?} selected={:?}",
                harness.query(cx),
                harness.selected(cx)
            ),
        );
        drop(harness);
    }

    // ---------------------------------------------------------------------
    // 3. 首页选择恢复：先在首页移动选中项，再输入查询、Esc 应回到记住的那一格
    // ---------------------------------------------------------------------
    {
        let harness = Harness::open(cx, sample_data(), ThemeKind::Dark, 800.0).await?;
        settle(cx, &harness).await?;
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        pump(cx, 1).await;
        let home_pick = harness.selected(cx);
        type_text(cx, &harness, "k").await?;
        dispatch_key(cx, &harness, "down", None, false, false, false)?;
        pump(cx, 1).await;
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        settle(cx, &harness).await?;
        record(
            &mut checks,
            "home_selection_restored_after_query_clear",
            home_pick.as_deref() == Some("recent:app:vscode")
                && harness.selected(cx).as_deref() == Some("recent:app:vscode")
                && harness.query(cx).is_empty()
                && harness.layout(cx).scroll_top == 0.0,
            format!(
                "home_pick={home_pick:?} restored={:?}",
                harness.selected(cx)
            ),
        );
        drop(harness);
    }

    // ---------------------------------------------------------------------
    // 4. 当前项菜单、品牌菜单、固定切换与焦点保持
    // ---------------------------------------------------------------------
    {
        let harness = Harness::open(cx, sample_data(), ThemeKind::Dark, 800.0).await?;
        settle(cx, &harness).await?;
        let before_menu = harness.events_len();
        dispatch_key(cx, &harness, "k", None, true, false, false)?;
        pump(cx, 2).await;
        let menu = harness.action_menu(cx);
        let entries = harness.action_menu_entries(cx);
        let labels: Vec<String> = entries.iter().map(|entry| entry.label.clone()).collect();
        record(
            &mut checks,
            "ctrl_k_opens_item_menu_for_selection",
            menu.as_ref()
                .is_some_and(|menu| menu.target_key == "recent:app:zed" && menu.active == 0)
                && labels.len() == 7
                && labels[0] == "打开"
                && labels[1] == "复制路径"
                && labels[2] == "固定到首页"
                && labels[3] == "设置别名…"
                && labels[4] == "设置独立快捷键…"
                && labels[5] == "在文件夹中显示"
                && labels[6] == "从最近使用中移除"
                && entries.iter().all(|entry| entry.enabled),
            format!(
                "labels={labels:?} menu={:?}",
                menu.map(|menu| (menu.target_key, menu.active))
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-action-menu.png",
                "dark",
                "action-menu",
                8,
            )
            .await?,
        );
        dispatch_key(cx, &harness, "down", None, false, false, false)?;
        pump(cx, 1).await;
        let active = harness.action_menu(cx).map(|menu| menu.active);
        dispatch_key(cx, &harness, "enter", None, false, false, false)?;
        pump(cx, 2).await;
        let copy_events = harness.events_since(before_menu);
        let copied = copy_events.iter().find_map(|event| match event {
            LauncherEvent::CopyText { text, label } => Some((text.clone(), label.clone())),
            _ => None,
        });
        record(
            &mut checks,
            "item_menu_copy_path_emits_copy_event_without_clipboard_io",
            active == Some(1)
                && copied.as_ref().is_some_and(|(text, label)| {
                    text.ends_with("zed.exe") && label == "路径已复制"
                })
                && harness.action_menu(cx).is_none()
                && harness.selected(cx).as_deref() == Some("recent:app:zed"),
            format!("active={active:?} copied={copied:?}"),
        );

        // Ctrl+K → Esc 只关菜单，不清空查询与选中；再按 Ctrl+K 后立即键入不应改写查询。
        type_text(cx, &harness, "k").await?;
        dispatch_key(cx, &harness, "k", None, true, false, false)?;
        pump(cx, 1).await;
        let opened_on_search = harness.action_menu(cx).is_some();
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        pump(cx, 1).await;
        dispatch_key(cx, &harness, "x", Some("x"), false, false, false)?;
        pump(cx, 1).await;
        record(
            &mut checks,
            "escape_closes_menu_and_returns_focus_to_query",
            opened_on_search
                && harness.action_menu(cx).is_none()
                && harness.query(cx) == "kx"
                && harness.selected(cx).is_some(),
            format!("opened={opened_on_search} query={:?}", harness.query(cx)),
        );
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        settle(cx, &harness).await?;

        // Ctrl+D 固定/取消固定：本地列表与事件同步，选中保持不变。
        let before_pin = harness.events_len();
        dispatch_key(cx, &harness, "d", None, true, false, false)?;
        pump(cx, 1).await;
        let pinned_after = harness.groups(cx)[1].total;
        dispatch_key(cx, &harness, "d", None, true, false, false)?;
        pump(cx, 1).await;
        let pinned_restored = harness.groups(cx)[1].total;
        let pin_events: Vec<bool> = harness
            .events_since(before_pin)
            .into_iter()
            .filter_map(|event| match event {
                LauncherEvent::PinChanged { item, pinned } if item.id == "app:zed" => Some(pinned),
                _ => None,
            })
            .collect();
        record(
            &mut checks,
            "ctrl_d_toggles_pin_and_emits_events",
            pin_events == vec![true, false]
                && pinned_after == 11
                && pinned_restored == 10
                && harness.selected(cx).as_deref() == Some("recent:app:zed"),
            format!("events={pin_events:?} pinned_total={pinned_after}->{pinned_restored}"),
        );

        // 右键单元格：选中并把菜单锚定在该格，不立即执行；再用鼠标点击菜单里的“固定到首页”。
        let layout = harness.layout(cx);
        let (vscode_x, vscode_y) =
            item_icon_center(&layout, "recent:app:vscode").ok_or("找不到 vscode 格图标")?;
        dispatch_mouse_click(cx, &harness, vscode_x, vscode_y, MouseButton::Right).await?;
        pump(cx, 1).await;
        wait_ui_frame(cx, &harness).await?;
        let right_menu = harness.action_menu(cx);
        let menu_entries = harness.action_menu_entries(cx);
        let pin_index = menu_entries
            .iter()
            .position(|entry| entry.label == "固定到首页");
        let pin_label = pin_index.map(|index| menu_entries[index].label.clone());
        let before_menu_click = harness.events_len();
        if let (Some(menu), Some(index)) = (&right_menu, pin_index) {
            let (item_x, item_y) = action_menu_item_point(menu, index);
            dispatch_mouse_click(cx, &harness, item_x, item_y, MouseButton::Left).await?;
        }
        pump(cx, 2).await;
        let menu_click_events = harness.events_since(before_menu_click);
        let no_execute_from_menu = !menu_click_events
            .iter()
            .any(|event| matches!(event, LauncherEvent::Execute { .. }));
        let pin_from_menu = cx.update(|app| {
            harness
                .view
                .read(app)
                .controller()
                .data()
                .pinned
                .iter()
                .any(|item| item.id == "app:vscode")
        });
        record(
            &mut checks,
            "right_click_menu_pins_selected_without_execute",
            right_menu
                .as_ref()
                .is_some_and(|menu| menu.target_key == "recent:app:vscode" && menu.active == 0)
                && pin_label.as_deref() == Some("固定到首页")
                && harness.selected(cx).as_deref() == Some("recent:app:vscode")
                && pin_from_menu
                && no_execute_from_menu
                && harness.action_menu(cx).is_none()
                && harness.groups(cx)[1].total == 11,
            format!(
                "menu={:?} label={pin_label:?} selected={:?} pinned={pin_from_menu} no_execute={no_execute_from_menu} menu_open={}",
                right_menu.as_ref().map(|m| &m.target_key),
                harness.selected(cx),
                harness.action_menu(cx).is_some()
            ),
        );

        // 点击菜单外区域关闭菜单：重新右键 zed，再点击顶栏输入区空白处。
        wait_ui_frame(cx, &harness).await?;
        let (zed_x, zed_y) =
            item_icon_center(&layout, "recent:app:zed").ok_or("找不到 zed 格图标")?;
        dispatch_mouse_click(cx, &harness, zed_x, zed_y, MouseButton::Right).await?;
        pump(cx, 1).await;
        wait_ui_frame(cx, &harness).await?;
        let reopened = harness.action_menu(cx).is_some();
        dispatch_mouse_click(cx, &harness, 320.0, 35.0, MouseButton::Left).await?;
        pump(cx, 2).await;
        record(
            &mut checks,
            "click_outside_closes_action_menu",
            reopened && harness.action_menu(cx).is_none() && harness.query(cx).is_empty(),
            format!(
                "reopened={reopened} menu={:?}",
                harness.action_menu(cx).is_some()
            ),
        );

        // 品牌菜单：真实鼠标点击品牌按钮打开，截图，键盘导航到“设置”回车，发出 OpenSettings。
        let (brand_x, brand_y) = brand_button_point(800.0);
        click_brand_button(cx, &harness, brand_x, brand_y).await?;
        let brand_entries = harness.brand_menu_entries(cx);
        let brand_labels: Vec<String> = brand_entries
            .iter()
            .map(|entry| entry.label.clone())
            .collect();
        let brand_actions: Vec<BrandMenuAction> =
            brand_entries.iter().map(|entry| entry.action).collect();
        let pin_entry = brand_entries
            .iter()
            .find(|entry| entry.action == BrandMenuAction::ToggleWindowPin);
        let hide_entry = brand_entries
            .iter()
            .find(|entry| entry.action == BrandMenuAction::Hide);
        let quit_entry = brand_entries
            .iter()
            .find(|entry| entry.action == BrandMenuAction::Quit);
        let six_entry_semantics = brand_entries.iter().all(|entry| entry.enabled)
            && pin_entry.is_some_and(|entry| {
                entry.label == "固定窗口"
                    && entry.shortcut.is_none()
                    && !entry.dot
                    && !entry.danger
                    && !entry.separator_before
            })
            && hide_entry.is_some_and(|entry| {
                entry.label == "隐藏窗口"
                    && entry.shortcut.as_deref() == Some("Alt+Space")
                    && !entry.dot
                    && entry.separator_before
            })
            && quit_entry.is_some_and(|entry| {
                entry.label == "退出 Runba" && entry.shortcut.is_none() && entry.danger
            });
        record(
            &mut checks,
            "brand_button_opens_menu_with_six_entries",
            harness.brand_active(cx) == Some(0)
                && brand_labels
                    == vec![
                        "插件中心".to_owned(),
                        "设置".to_owned(),
                        "检查更新".to_owned(),
                        "固定窗口".to_owned(),
                        "隐藏窗口".to_owned(),
                        "退出 Runba".to_owned(),
                    ]
                && brand_actions
                    == vec![
                        BrandMenuAction::PluginCenter,
                        BrandMenuAction::Settings,
                        BrandMenuAction::CheckUpdates,
                        BrandMenuAction::ToggleWindowPin,
                        BrandMenuAction::Hide,
                        BrandMenuAction::Quit,
                    ]
                && six_entry_semantics,
            format!(
                "labels={brand_labels:?} actions={brand_actions:?} active={:?} semantics={six_entry_semantics}",
                harness.brand_active(cx)
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-brand-menu.png",
                "dark",
                "brand-menu",
                8,
            )
            .await?,
        );
        let before_brand = harness.events_len();
        dispatch_key(cx, &harness, "down", None, false, false, false)?;
        pump(cx, 1).await;
        let brand_active = harness.brand_active(cx);
        dispatch_key(cx, &harness, "enter", None, false, false, false)?;
        pump(cx, 2).await;
        let settings_sent = harness
            .events_since(before_brand)
            .iter()
            .any(|event| matches!(event, LauncherEvent::OpenSettings));
        record(
            &mut checks,
            "brand_menu_keyboard_activates_settings",
            brand_active == Some(1) && settings_sent && harness.brand_active(cx).is_none(),
            format!("active={brand_active:?} settings={settings_sent}"),
        );

        // 鼠标点击品牌菜单“插件中心”（第 0 项）。
        let (brand_x, brand_y) = brand_button_point(800.0);
        click_brand_button(cx, &harness, brand_x, brand_y).await?;
        let entries = harness.brand_menu_entries(cx);
        let (item_x, item_y) =
            brand_menu_action_point(800.0, &entries, BrandMenuAction::PluginCenter)
                .ok_or("品牌菜单插件中心入口坐标")?;
        let before_center = harness.events_len();
        dispatch_mouse_click(cx, &harness, item_x, item_y, MouseButton::Left).await?;
        pump(cx, 2).await;
        let center_event = harness
            .events_since(before_center)
            .iter()
            .any(|event| matches!(event, LauncherEvent::OpenPluginCenter { query: None }));
        record(
            &mut checks,
            "brand_menu_mouse_click_opens_plugin_center",
            center_event && harness.brand_active(cx).is_none(),
            format!(
                "centered={center_event} menu_open={}",
                harness.brand_active(cx).is_some()
            ),
        );

        // 更新提示点与“检查更新”动作。
        with_view(cx, harness.window, |view, _, cx| {
            view.set_update_available(true, cx)
        })?;
        let updated_entries = harness.brand_menu_entries(cx);
        let dot_on = updated_entries
            .iter()
            .find(|entry| entry.action == BrandMenuAction::CheckUpdates)
            .is_some_and(|entry| entry.dot && entry.shortcut.is_none());
        with_view(cx, harness.window, |view, _, cx| {
            view.set_update_available(false, cx)
        })?;
        let plain_entries = harness.brand_menu_entries(cx);
        let dot_off = plain_entries
            .iter()
            .find(|entry| entry.action == BrandMenuAction::CheckUpdates)
            .is_some_and(|entry| !entry.dot && entry.shortcut.as_deref() == Some("最新"));
        let check_updates_index =
            brand_menu_action_index(&plain_entries, BrandMenuAction::CheckUpdates)
                .ok_or("品牌菜单缺少检查更新动作")?;
        click_brand_button(cx, &harness, brand_x, brand_y).await?;
        for _ in 0..check_updates_index {
            dispatch_key(cx, &harness, "down", None, false, false, false)?;
        }
        pump(cx, 1).await;
        let active_before_update = harness.brand_active(cx);
        let before_update = harness.events_len();
        dispatch_key(cx, &harness, "enter", None, false, false, false)?;
        pump(cx, 2).await;
        let check_update = harness
            .events_since(before_update)
            .iter()
            .any(|event| matches!(event, LauncherEvent::CheckUpdates));
        record(
            &mut checks,
            "update_dot_and_check_updates_action",
            dot_on
                && dot_off
                && active_before_update == Some(check_updates_index)
                && check_update
                && harness.brand_active(cx).is_none(),
            format!(
                "dot_on={dot_on} dot_off={dot_off} index={check_updates_index} active={active_before_update:?} check_update={check_update}"
            ),
        );

        // 固定与取消固定：按动作定位真实菜单项，先固定再取消固定，分别校验事件、
        // 控制器状态与菜单文案/提示点，避免依赖旧五项位置。
        click_brand_button(cx, &harness, brand_x, brand_y).await?;
        let pin_entries = harness.brand_menu_entries(cx);
        let pin_index = brand_menu_action_index(&pin_entries, BrandMenuAction::ToggleWindowPin)
            .ok_or("品牌菜单缺少固定窗口动作")?;
        let pin_label_before = pin_entries[pin_index].label.clone();
        let (pin_x, pin_y) =
            brand_menu_action_point(800.0, &pin_entries, BrandMenuAction::ToggleWindowPin)
                .ok_or("品牌菜单固定窗口项坐标")?;
        let before_pin = harness.events_len();
        dispatch_mouse_click(cx, &harness, pin_x, pin_y, MouseButton::Left).await?;
        pump(cx, 2).await;
        let pin_events = harness.events_since(before_pin);
        let pin_event = pin_events
            .iter()
            .any(|event| matches!(event, LauncherEvent::WindowPinChanged { pinned: true }));
        let pin_menu_closed = harness.brand_active(cx).is_none();
        let pinned_now = with_view(cx, harness.window, |view, _, _| {
            view.controller().window_pinned()
        })?;
        let unpin_entries = harness.brand_menu_entries(cx);
        let unpin_entry = unpin_entries
            .iter()
            .find(|entry| entry.action == BrandMenuAction::ToggleWindowPin);
        let unpin_label_ready = unpin_entry
            .is_some_and(|entry| entry.label == "取消固定窗口" && entry.dot && entry.enabled);
        let pin_index_stable =
            brand_menu_action_index(&unpin_entries, BrandMenuAction::ToggleWindowPin)
                == Some(pin_index);
        record(
            &mut checks,
            "brand_menu_toggle_window_pin_updates_state_and_label",
            pin_index_stable
                && pin_label_before == "固定窗口"
                && pin_event
                && pin_menu_closed
                && pinned_now
                && unpin_label_ready,
            format!(
                "pin_index={pin_index} label_before={pin_label_before:?} pinned={pinned_now} event={pin_event} menu_closed={pin_menu_closed} unpin_label={:?}",
                unpin_entry.map(|entry| entry.label.clone())
            ),
        );

        click_brand_button(cx, &harness, brand_x, brand_y).await?;
        let unpin_entries = harness.brand_menu_entries(cx);
        let unpin_index = brand_menu_action_index(&unpin_entries, BrandMenuAction::ToggleWindowPin)
            .ok_or("品牌菜单缺少取消固定窗口动作")?;
        let unpin_label = unpin_entries[unpin_index].label.clone();
        let (unpin_x, unpin_y) =
            brand_menu_action_point(800.0, &unpin_entries, BrandMenuAction::ToggleWindowPin)
                .ok_or("品牌菜单取消固定窗口项坐标")?;
        let before_unpin = harness.events_len();
        dispatch_mouse_click(cx, &harness, unpin_x, unpin_y, MouseButton::Left).await?;
        pump(cx, 2).await;
        let unpin_events = harness.events_since(before_unpin);
        let unpin_event = unpin_events
            .iter()
            .any(|event| matches!(event, LauncherEvent::WindowPinChanged { pinned: false }));
        let unpin_menu_closed = harness.brand_active(cx).is_none();
        let unpinned_now = with_view(cx, harness.window, |view, _, _| {
            !view.controller().window_pinned()
        })?;
        let pin_restored_entries = harness.brand_menu_entries(cx);
        let pin_restored = pin_restored_entries
            .iter()
            .find(|entry| entry.action == BrandMenuAction::ToggleWindowPin)
            .is_some_and(|entry| entry.label == "固定窗口" && !entry.dot && entry.enabled);
        let unpin_index_stable =
            brand_menu_action_index(&pin_restored_entries, BrandMenuAction::ToggleWindowPin)
                == Some(unpin_index);
        record(
            &mut checks,
            "brand_menu_unpin_window_restores_unpinned_state",
            unpin_label == "取消固定窗口"
                && unpin_index_stable
                && unpin_event
                && unpin_menu_closed
                && unpinned_now
                && pin_restored,
            format!(
                "unpin_index={unpin_index} label={unpin_label:?} unpinned={unpinned_now} event={unpin_event} menu_closed={unpin_menu_closed} restored={pin_restored}"
            ),
        );

        // 隐藏动作按动作定位真实菜单项；只发 HideRequested，不得误触固定或关闭窗口。
        click_brand_button(cx, &harness, brand_x, brand_y).await?;
        let hide_entries = harness.brand_menu_entries(cx);
        let hide_index = brand_menu_action_index(&hide_entries, BrandMenuAction::Hide)
            .ok_or("品牌菜单缺少隐藏窗口动作")?;
        let hide_label = hide_entries[hide_index].label.clone();
        let hide_shortcut = hide_entries[hide_index].shortcut.clone();
        let (hide_x, hide_y) = brand_menu_action_point(800.0, &hide_entries, BrandMenuAction::Hide)
            .ok_or("品牌菜单隐藏窗口项坐标")?;
        let before_hide = harness.events_len();
        dispatch_mouse_click(cx, &harness, hide_x, hide_y, MouseButton::Left).await?;
        pump(cx, 2).await;
        let hide_events = harness.events_since(before_hide);
        let hide_sent = hide_events
            .iter()
            .any(|event| matches!(event, LauncherEvent::HideRequested));
        let hide_no_pin_change = !hide_events
            .iter()
            .any(|event| matches!(event, LauncherEvent::WindowPinChanged { .. }));
        let hide_menu_closed = harness.brand_active(cx).is_none();
        record(
            &mut checks,
            "brand_menu_hide_emits_hide_requested",
            hide_index == 4
                && hide_label == "隐藏窗口"
                && hide_shortcut.as_deref() == Some("Alt+Space")
                && hide_sent
                && hide_no_pin_change
                && hide_menu_closed,
            format!(
                "hide_index={hide_index} label={hide_label:?} shortcut={hide_shortcut:?} hide_sent={hide_sent} no_pin_change={hide_no_pin_change} menu_closed={hide_menu_closed}"
            ),
        );
        drop(harness);
    }

    // ---------------------------------------------------------------------
    // 5. 粘贴意图、上下文标签、文件拖入与即时结果
    // ---------------------------------------------------------------------
    {
        let harness = Harness::open(cx, sample_data(), ThemeKind::Dark, 800.0).await?;
        settle(cx, &harness).await?;
        let before_paste = harness.events_len();
        dispatch_key(cx, &harness, "v", None, true, false, false)?;
        pump(cx, 1).await;
        let paste_requested = harness
            .events_since(before_paste)
            .iter()
            .any(|event| matches!(event, LauncherEvent::PasteRequested { .. }));
        record(
            &mut checks,
            "ctrl_v_emits_paste_request_without_system_clipboard",
            paste_requested && harness.query(cx).is_empty() && harness.context_kind(cx).is_none(),
            format!("paste_requested={paste_requested}"),
        );

        // 宿主受控粘贴：设置文本上下文标签 → 订阅回填可处理命令。
        let before_ctx = harness.events_len();
        with_view(cx, harness.window, |view, _, cx| {
            view.set_context(
                LauncherContext::from_text("本次迭代先冻结命令契约，再接入搜索索引。"),
                cx,
            );
        })?;
        settle(cx, &harness).await?;
        let groups = harness.groups(cx);
        let ctx_event = harness.events_since(before_ctx).iter().any(|event| {
            matches!(
                event,
                LauncherEvent::ContextChanged { context: Some(context) }
                    if context.kind == ContextKind::Text && context.input.contains("冻结命令契约")
            )
        });
        record(
            &mut checks,
            "text_context_chip_and_available_commands",
            ctx_event
                && harness.query(cx).is_empty()
                && groups.len() == 1
                && groups[0].kind == GroupKind::Context
                && groups[0].title == "可处理此内容"
                && groups[0].subtitle.as_deref() == Some("本地处理")
                && groups[0].titles.len() >= 3
                && groups[0].titles.iter().any(|title| title == "计算稿纸")
                && groups[0]
                    .titles
                    .iter()
                    .any(|title| title == "插件应用市场 搜一搜")
                && harness.selected(cx).as_deref() == Some("context:plugin:runba.calculator:calc")
                && harness.layout(cx).chips_height > 30.0,
            format!(
                "groups={} titles={:?} selected={:?} chips_h={:.1}",
                groups.len(),
                groups.first().map(|group| &group.titles),
                harness.selected(cx),
                harness.layout(cx).chips_height
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-context-text.png",
                "dark",
                "context-text",
                8,
            )
            .await?,
        );
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        settle(cx, &harness).await?;
        let after_ctx_esc = harness.groups(cx);
        record(
            &mut checks,
            "escape_removes_context_and_restores_home",
            harness.context_kind(cx).is_none()
                && harness.query(cx).is_empty()
                && after_ctx_esc.len() == 2
                && after_ctx_esc[0].kind == GroupKind::Recent
                && harness.selected(cx).as_deref() == Some("recent:app:zed"),
            format!(
                "context={:?} selected={:?}",
                harness.context_kind(cx),
                harness.selected(cx)
            ),
        );

        // 文件拖入路径（与真实 OS drop 共用 from_paths 构造）：只显示纯文件名，完整路径回传宿主。
        let dropped_path = r"C:\Users\demo\Documents\季度报告.pdf";
        let before_drop = harness.events_len();
        let dropped = with_view(cx, harness.window, |view, _, cx| {
            view.drop_paths(&[dropped_path], cx)
        })?;
        settle(cx, &harness).await?;
        let drop_context = harness
            .events_since(before_drop)
            .into_iter()
            .find_map(|event| match event {
                LauncherEvent::ContextChanged {
                    context: Some(context),
                } => Some(context),
                _ => None,
            });
        let drop_groups = harness.groups(cx);
        record(
            &mut checks,
            "file_drop_shows_filename_chip_and_keeps_origin_for_host",
            dropped
                && drop_context.as_ref().is_some_and(|context| {
                    context.kind == ContextKind::File
                        && context.label == "季度报告.pdf"
                        && !context.label.contains("demo")
                        && context.origin_paths == vec![dropped_path.to_owned()]
                })
                && drop_groups.len() == 1
                && drop_groups[0].kind == GroupKind::Context
                && drop_groups[0]
                    .titles
                    .iter()
                    .any(|title| title == "JSON 编辑器")
                && drop_groups[0]
                    .titles
                    .iter()
                    .any(|title| title == "二维码工具")
                && harness.selected(cx).as_deref()
                    == Some("context:plugin:runba.json-editor:format"),
            format!(
                "dropped={dropped} context={:?} titles={:?} selected={:?}",
                drop_context
                    .as_ref()
                    .map(|context| (&context.kind, &context.label)),
                drop_groups.first().map(|group| &group.titles),
                harness.selected(cx)
            ),
        );
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        settle(cx, &harness).await?;

        // 即时结果：真实键入 123*456，首项为即时结果行，回车发出 ExecuteInstant。
        type_text(cx, &harness, "123*456").await?;
        settle(cx, &harness).await?;
        let groups = harness.groups(cx);
        let instant_ready = groups.len() == 2
            && groups[0].kind == GroupKind::Instant
            && groups[0].title == "即时结果"
            && groups[0].keys == vec!["instant:instant".to_owned()]
            && groups[1].kind == GroupKind::Matches
            && harness.selected(cx).as_deref() == Some("instant:instant");
        let before_instant = harness.events_len();
        dispatch_key(cx, &harness, "enter", None, false, false, false)?;
        pump(cx, 2).await;
        let instant_event = harness
            .events_since(before_instant)
            .into_iter()
            .find_map(|event| match event {
                LauncherEvent::ExecuteInstant {
                    expression,
                    result,
                    open,
                } => Some((expression, result, open.id)),
                _ => None,
            });
        record(
            &mut checks,
            "instant_result_renders_and_enter_opens_calculator",
            instant_ready
                && instant_event
                    .as_ref()
                    .is_some_and(|(expression, result, open)| {
                        expression == "123*456"
                            && result == "56088"
                            && open == "plugin:runba.calculator:calc"
                    }),
            format!("ready={instant_ready} event={instant_event:?}"),
        );
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        settle(cx, &harness).await?;
        drop(harness);
    }

    // ---------------------------------------------------------------------
    // 6. 无结果空态、Esc 隐藏意图与输入法组合/提交/取消
    // ---------------------------------------------------------------------
    {
        let harness = Harness::open(cx, sample_data(), ThemeKind::Dark, 800.0).await?;
        settle(cx, &harness).await?;
        type_text(cx, &harness, "zzzz").await?;
        settle(cx, &harness).await?;
        let layout = harness.layout(cx);
        let groups = harness.groups(cx);
        record(
            &mut checks,
            "no_result_shows_empty_state_without_fake_matches",
            groups.is_empty()
                && layout.empty_kind == Some(EmptyKind::NoResults)
                && harness.selected(cx).is_none()
                && harness.query(cx) == "zzzz"
                && layout_height_consistent(&layout)
                && layout.content_height <= layout.viewport_height + 0.5
                && window_matches_layout(cx, &harness, &layout)?,
            format!(
                "groups={} empty={:?} height={:.1} content={:.1}",
                groups.len(),
                layout.empty_kind,
                layout.height,
                layout.content_height
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-empty-zzzz.png",
                "dark",
                "empty",
                8,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Light).await?;
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "light-empty-zzzz.png",
                "light",
                "empty",
                8,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Dark).await?;
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        settle(cx, &harness).await?;
        record(
            &mut checks,
            "escape_from_empty_result_clears_query",
            harness.query(cx).is_empty()
                && harness.selected(cx).as_deref() == Some("recent:app:zed"),
            format!(
                "query={:?} selected={:?}",
                harness.query(cx),
                harness.selected(cx)
            ),
        );

        // 空首页再按 Esc 只发出 HideRequested 意图，视图状态保留由 P05 适配器决定真实隐藏。
        let before_hide = harness.events_len();
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        pump(cx, 1).await;
        let hide_requested = harness
            .events_since(before_hide)
            .iter()
            .any(|event| matches!(event, LauncherEvent::HideRequested));
        record(
            &mut checks,
            "escape_on_empty_home_emits_hide_requested",
            hide_requested
                && harness.query(cx).is_empty()
                && harness.selected(cx).as_deref() == Some("recent:app:zed"),
            format!("hide_requested={hide_requested}"),
        );

        // 输入法组合：预编辑文本不触发搜索事件；组合期间 Esc 不退出/不清空；提交后才搜索。
        let before_compose = harness.events_len();
        with_view(cx, harness.window, |view, window, cx| {
            view.ime_compose_for_test(None, "kong", None, window, cx)
        })?;
        pump(cx, 1).await;
        let composing_started = harness.is_composing(cx)
            && harness.query(cx) == "kong"
            && harness.marked_range(cx) == Some(0..4)
            && harness.events_len() == before_compose;
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        pump(cx, 1).await;
        let esc_ignored_in_composition = harness.is_composing(cx)
            && harness.query(cx) == "kong"
            && harness.events_len() == before_compose;
        with_view(cx, harness.window, |view, window, cx| {
            view.ime_compose_for_test(None, "kongzhi", None, window, cx)
        })?;
        pump(cx, 1).await;
        let extended = harness.query(cx) == "kongzhi"
            && harness.marked_range(cx) == Some(0..7)
            && harness.events_len() == before_compose;
        with_view(cx, harness.window, |view, window, cx| {
            view.ime_commit_for_test(None, "控制", window, cx)
        })?;
        settle(cx, &harness).await?;
        let groups = harness.groups(cx);
        let committed_event = harness
            .events_since(before_compose)
            .iter()
            .any(|event| matches!(event, LauncherEvent::QueryChanged { query } if query == "控制"));
        record(
            &mut checks,
            "ime_composition_blocks_search_and_enter_until_commit",
            composing_started
                && esc_ignored_in_composition
                && extended
                && !harness.is_composing(cx)
                && harness.query(cx) == "控制"
                && committed_event
                && groups.first().is_some_and(|group| {
                    group.kind == GroupKind::Results && group.titles[0] == "控制面板"
                })
                && harness.selected(cx).as_deref() == Some("results:app:control"),
            format!(
                "started={composing_started} esc_ignored={esc_ignored_in_composition} extended={extended} query={:?} first={:?}",
                harness.query(cx),
                groups.first().and_then(|group| group.titles.first())
            ),
        );

        // 取消组合：预编辑文本被移除并回到原查询（空），不留下半截拼音。
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        settle(cx, &harness).await?;
        with_view(cx, harness.window, |view, window, cx| {
            view.ime_compose_for_test(None, "kong", None, window, cx)
        })?;
        pump(cx, 1).await;
        with_view(cx, harness.window, |view, window, cx| {
            view.ime_commit_for_test(None, "", window, cx)
        })?;
        settle(cx, &harness).await?;
        record(
            &mut checks,
            "ime_cancel_removes_preedit_and_restores_home",
            !harness.is_composing(cx)
                && harness.query(cx).is_empty()
                && harness.selected(cx).as_deref() == Some("recent:app:zed"),
            format!(
                "composing={} query={:?} selected={:?}",
                harness.is_composing(cx),
                harness.query(cx),
                harness.selected(cx)
            ),
        );
        drop(harness);
    }

    // ---------------------------------------------------------------------
    // 7. 启动失败错误回退：保留界面与选择、原因/重试/诊断/重新扫描、窗口收缩
    // ---------------------------------------------------------------------
    {
        let harness = Harness::open(cx, sample_data(), ThemeKind::Dark, 800.0).await?;
        settle(cx, &harness).await?;
        let base_height = harness.layout(cx).height;
        dispatch_key(cx, &harness, "down", None, false, false, false)?;
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        pump(cx, 1).await;
        let broken_selected = harness.selected(cx);
        let before_enter = harness.events_len();
        dispatch_key(cx, &harness, "enter", None, false, false, false)?;
        settle(cx, &harness).await?;
        let error = harness.launch_error(cx);
        let layout = harness.layout(cx);
        let executed_broken = harness.events_since(before_enter).iter().any(
            |event| matches!(event, LauncherEvent::Execute { item } if item.id == BROKEN_ITEM_ID),
        );
        let notice_height_consistent = layout.notice.is_some_and(|notice| {
            layout.height > base_height + 0.5
                && (layout.height - base_height - notice.height - NOTICE_GAP).abs() < 0.5
        });
        let window_matches = window_matches_layout(cx, &harness, &layout)?;
        record(
            &mut checks,
            "launch_failure_keeps_state_and_shows_recoverable_notice",
            broken_selected.as_deref() == Some("recent:app:v2rayn")
                && executed_broken
                && error.as_ref().is_some_and(|error| {
                    error.item_id == BROKEN_ITEM_ID
                        && error.title == "v2rayN.exe - 快捷方式"
                        && error.reason == BROKEN_REASON
                })
                && harness.selected(cx).as_deref() == Some("recent:app:v2rayn")
                && layout.notice.is_some()
                && notice_height_consistent
                && layout_height_consistent(&layout)
                && window_matches,
            format!(
                "selected={:?} error={:?} notice={} height={:.1} base={:.1}",
                harness.selected(cx),
                error.as_ref().map(|error| (&error.title, &error.reason)),
                layout.notice.is_some(),
                layout.height,
                base_height
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-error-launch.png",
                "dark",
                "launch-error",
                8,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Light).await?;
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "light-error-launch.png",
                "light",
                "launch-error",
                8,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Dark).await?;

        let layout = harness.layout(cx);
        let (retry_point, rescan_point, diagnose_point) =
            notice_button_points(&layout, 800.0).ok_or("找不到启动失败提示卡按钮")?;
        let before_diag = harness.events_len();
        dispatch_mouse_click(
            cx,
            &harness,
            diagnose_point.0,
            diagnose_point.1,
            MouseButton::Left,
        )
        .await?;
        pump(cx, 1).await;
        let diagnose_ok = harness.events_since(before_diag).iter().any(|event| {
            matches!(event, LauncherEvent::Diagnose { item_id: Some(id) } if id == BROKEN_ITEM_ID)
        }) && harness.launch_error(cx).is_some();
        let before_retry = harness.events_len();
        dispatch_mouse_click(
            cx,
            &harness,
            retry_point.0,
            retry_point.1,
            MouseButton::Left,
        )
        .await?;
        pump(cx, 2).await;
        let retry_ok = harness.events_since(before_retry).iter().any(|event| {
            matches!(event, LauncherEvent::RetryLaunch { item_id } if item_id == BROKEN_ITEM_ID)
        }) && harness.launch_error(cx).is_some();
        record(
            &mut checks,
            "notice_diagnose_and_retry_buttons_emit_events",
            diagnose_ok && retry_ok,
            format!("diagnose={diagnose_ok} retry={retry_ok}"),
        );
        let before_rescan = harness.events_len();
        let selected_before_rescan = harness.selected(cx);
        let navigated_before_rescan =
            cx.update(|app| harness.view.read(app).controller().has_user_navigated());
        dispatch_mouse_click(
            cx,
            &harness,
            rescan_point.0,
            rescan_point.1,
            MouseButton::Left,
        )
        .await?;
        settle(cx, &harness).await?;
        let recent_has_broken = cx.update(|app| {
            harness
                .view
                .read(app)
                .controller()
                .data()
                .recent
                .iter()
                .any(|item| item.id == BROKEN_ITEM_ID)
        });
        let rescan_event = harness.events_since(before_rescan).iter().any(|event| {
            matches!(
                event,
                LauncherEvent::RescanRequested { failed_item_id: Some(id) } if id == BROKEN_ITEM_ID
            )
        });
        let cleared_layout = harness.layout(cx);
        let window_matches = window_matches_layout(cx, &harness, &cleared_layout)?;
        let error_after_rescan = harness.launch_error(cx);
        let selected_after_rescan = harness.selected(cx);

        // 失效目标被手动选中后，空选择期间回车不能把其他条目当作用户选择执行。
        let before_blocked_enter = harness.events_len();
        dispatch_key(cx, &harness, "enter", None, false, false, false)?;
        pump(cx, 2).await;
        let selected_after_enter = harness.selected(cx);
        let blocked_enter_events = harness.events_since(before_blocked_enter);
        let blocked_enter_launched = blocked_enter_events.iter().any(|event| {
            matches!(
                event,
                LauncherEvent::Execute { .. }
                    | LauncherEvent::ExecuteInstant { .. }
                    | LauncherEvent::RetryLaunch { .. }
                    | LauncherEvent::OpenPluginCenter { .. }
                    | LauncherEvent::OpenSettings
            )
        });

        // 用户再次使用方向键后，首项应重新获得选择并且只有该项能被回车执行。
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        pump(cx, 1).await;
        let selected_after_navigation = harness.selected(cx);
        let before_recovered_enter = harness.events_len();
        dispatch_key(cx, &harness, "enter", None, false, false, false)?;
        pump(cx, 2).await;
        let recovered_events = harness.events_since(before_recovered_enter);
        let recovered_only_zed = recovered_events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    LauncherEvent::Execute { .. }
                        | LauncherEvent::ExecuteInstant { .. }
                        | LauncherEvent::RetryLaunch { .. }
                        | LauncherEvent::OpenPluginCenter { .. }
                        | LauncherEvent::OpenSettings
                )
            })
            .collect::<Vec<_>>();
        let recovered_only_zed = matches!(
            recovered_only_zed.as_slice(),
            [LauncherEvent::Execute { item }] if item.id == "app:zed"
        );
        record(
            &mut checks,
            "notice_rescan_clears_error_and_removes_broken_entry",
            rescan_event
                && error_after_rescan.is_none()
                && harness.launch_error(cx).is_none()
                && !recent_has_broken
                && cleared_layout.notice.is_none()
                && (cleared_layout.height - base_height).abs() < 0.5
                && layout_height_consistent(&cleared_layout)
                && window_matches
                && navigated_before_rescan
                && selected_before_rescan.as_deref() == Some("recent:app:v2rayn")
                && selected_after_rescan.is_none()
                && selected_after_enter.is_none()
                && !blocked_enter_launched
                && selected_after_navigation.as_deref() == Some("recent:app:zed")
                && recovered_only_zed,
            format!(
                "rescan_event={rescan_event} error={:?} recent_has_broken={recent_has_broken} navigated={navigated_before_rescan} selected={selected_before_rescan:?}->{selected_after_rescan:?}->{selected_after_enter:?}->{selected_after_navigation:?} blocked_events={blocked_enter_events:?} recovered_events={recovered_events:?} height={:.1} base={:.1}",
                error_after_rescan.is_some(),
                cleared_layout.height,
                base_height
            ),
        );
        drop(harness);
    }

    // ---------------------------------------------------------------------
    // 8. 680 宽六列、首次启动、长列表滚动（滚轮 + 键盘）与部分末行导航
    // ---------------------------------------------------------------------
    {
        let harness = Harness::open(cx, sample_first_run_data(), ThemeKind::Light, 680.0).await?;
        settle(cx, &harness).await?;
        let layout = harness.layout(cx);
        let groups = harness.groups(cx);
        record(
            &mut checks,
            "compact_680_six_columns_first_run",
            (layout.width - 680.0).abs() < 0.5
                && layout.columns == 6
                && layout.first_note
                && groups.len() == 2
                && groups[0].kind == GroupKind::First
                && groups[0].title == "开始使用"
                && groups[0].subtitle.as_deref() == Some("推荐入口")
                && groups[0].total == 8
                && groups[0].keys.len() == 6
                && groups[0].action.as_deref() == Some("展开（8）")
                && groups[1].kind == GroupKind::Tools
                && groups[1].title == "系统工具"
                && groups[1].subtitle.as_deref() == Some("已在本机发现")
                && groups[1].total == 6
                && groups[1].keys.len() == 6
                && groups[1].action.is_none()
                && harness.selected(cx).as_deref() == Some("first:builtin:market"),
            format!(
                "columns={} width={:.0} first={}/{} action={:?} tools={}/{} selected={:?}",
                layout.columns,
                layout.width,
                groups[0].keys.len(),
                groups[0].total,
                groups[0].action,
                groups[1].keys.len(),
                groups[1].total,
                harness.selected(cx)
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "light-first-run-680.png",
                "light",
                "first-run",
                6,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Dark).await?;
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-first-run-680.png",
                "dark",
                "first-run",
                6,
            )
            .await?,
        );

        // 切换到日常数据：6 列下最近两行 12 项、固定一行 6 项；按稳定 ID 保持选中（固定组里的市场入口）。
        with_view(cx, harness.window, |view, _, cx| {
            view.set_data(sample_data(), cx)
        })?;
        settle(cx, &harness).await?;
        let groups = harness.groups(cx);
        record(
            &mut checks,
            "compact_680_home_truncates_for_six_columns",
            groups.len() == 2
                && groups[0].kind == GroupKind::Recent
                && groups[0].keys.len() == 12
                && groups[0].total == 26
                && groups[0].action.as_deref() == Some("展开（26）")
                && groups[1].kind == GroupKind::Pinned
                && groups[1].keys.len() == 6
                && groups[1].total == 10
                && groups[1].action.as_deref() == Some("全部")
                && harness.selected(cx).as_deref() == Some("pinned:builtin:market"),
            format!(
                "recent={}/{} pinned={}/{} selected={:?}",
                groups[0].keys.len(),
                groups[0].total,
                groups[1].keys.len(),
                groups[1].total,
                harness.selected(cx)
            ),
        );
        set_theme(cx, &harness, ThemeKind::Light).await?;
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "light-home-680.png",
                "light",
                "home-680",
                6,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Dark).await?;
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-home-680.png",
                "dark",
                "home-680",
                6,
            )
            .await?,
        );

        // 6 列搜索 k：收起 12 项、总数 19、动作“展开（19）”。
        type_text(cx, &harness, "k").await?;
        settle(cx, &harness).await?;
        let groups = harness.groups(cx);
        record(
            &mut checks,
            "compact_680_search_shows_twelve_of_nineteen",
            groups.len() == 2
                && groups[0].keys.len() == 12
                && groups[0].total == 19
                && groups[0].action.as_deref() == Some("展开（19）")
                && groups[1].titles.len() == 4
                && harness.selected(cx).as_deref() == Some("results:app:kerminal"),
            format!(
                "results={}/{} action={:?} matches={}",
                groups[0].keys.len(),
                groups[0].total,
                groups[0].action,
                groups[1].titles.len()
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-search-k-680.png",
                "dark",
                "search-k-680",
                6,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Light).await?;
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "light-search-k-680.png",
                "light",
                "search-k-680",
                6,
            )
            .await?,
        );
        set_theme(cx, &harness, ThemeKind::Dark).await?;
        dispatch_key(cx, &harness, "escape", None, false, false, false)?;
        settle(cx, &harness).await?;
        wait_ui_frame(cx, &harness).await?;

        // 展开最近使用：26 项 → 6 列多行，内容超过可用视口时窗口封顶且仅内容区滚动。
        let layout = harness.layout(cx);
        let collapsed_680_height = layout.height;
        let (action_x, action_y) = group_action_point(&layout, 0).ok_or("找不到 680 展开动作")?;
        dispatch_mouse_click(cx, &harness, action_x, action_y, MouseButton::Left).await?;
        settle(cx, &harness).await?;
        let layout = harness.layout(cx);
        let groups = harness.groups(cx);
        let max_scroll = (layout.content_height - layout.viewport_height).max(0.0);
        let window_matches = window_matches_layout(cx, &harness, &layout)?;
        record(
            &mut checks,
            "compact_680_expanded_recent_caps_window_and_scrolls_content",
            groups[0].keys.len() == 26
                && layout.columns == 6
                && layout.content_height > layout.viewport_height + 1.0
                && layout.height > collapsed_680_height + 0.5
                && (layout.height - max_window_height).abs() < 0.5
                && (layout.viewport_height - (layout.height - layout.viewport_y)).abs() < 0.5
                && layout.scroll_top <= max_scroll + 0.01
                && layout_height_consistent(&layout)
                && window_matches,
            format!(
                "shown={} content_h={:.1} viewport_h={:.1} window_h={:.1} max_h={:.1} max_scroll={:.1}",
                groups[0].keys.len(),
                layout.content_height,
                layout.viewport_height,
                layout.height,
                max_window_height,
                max_scroll
            ),
        );
        let before_wheel = harness.layout(cx).scroll_top;
        let wheel_x = layout.width / 2.0;
        let wheel_y = layout.viewport_y + layout.viewport_height / 2.0;
        dispatch_scroll(cx, &harness, wheel_x, wheel_y, 8.0).await?;
        let after_wheel_down = harness.layout(cx).scroll_top;
        dispatch_scroll(cx, &harness, wheel_x, wheel_y, -8.0).await?;
        let after_wheel_up = harness.layout(cx).scroll_top;
        record(
            &mut checks,
            "mouse_wheel_scrolls_only_content_within_bounds",
            before_wheel <= max_scroll
                && (after_wheel_down - max_scroll).abs() < 0.5
                && after_wheel_down > 0.0
                && after_wheel_up == 0.0,
            format!(
                "before={before_wheel:.1} down={after_wheel_down:.1} max={max_scroll:.1} up={after_wheel_up:.1} wheel=({wheel_x:.1},{wheel_y:.1})"
            ),
        );
        push_shot(
            &mut shots,
            capture_if(
                cx,
                save_dir,
                &harness,
                "dark-expanded-680.png",
                "dark",
                "expanded-680",
                6,
            )
            .await?,
        );

        // 6 列末行不足与跨组导航：选中固定组市场入口（或先把选中设到最近使用第 4 行）；
        // 这里用向上方向键从固定组市场入口移到最近使用末行第 1 格，再用右方向键到末行第 2 格，
        // 然后向下跨回固定组同列。
        // 先把选中滚回可视区：展开后选中固定组市场入口，按上进入最近使用末行。
        dispatch_key(cx, &harness, "up", None, false, false, false)?;
        pump(cx, 1).await;
        let up_key = harness.selected(cx);
        dispatch_key(cx, &harness, "right", None, false, false, false)?;
        pump(cx, 1).await;
        let right_key = harness.selected(cx);
        dispatch_key(cx, &harness, "down", None, false, false, false)?;
        pump(cx, 1).await;
        let down_key = harness.selected(cx);
        record(
            &mut checks,
            "six_column_partial_last_row_navigation",
            up_key.as_deref() == Some("recent:builtin:docs")
                && right_key.as_deref() == Some("recent:builtin:projects")
                && down_key.as_deref() == Some("pinned:app:screenshot"),
            format!("up={up_key:?} right={right_key:?} down={down_key:?}"),
        );
        drop(harness);
    }

    // ---------------------------------------------------------------------
    // 9. P05 LauncherUi 适配器：非阻塞 show/hide、真实窗口开合、物理可见矩形回写与隐藏后状态恢复
    // ---------------------------------------------------------------------
    {
        let bridge = LauncherUiBridge::new();
        let mut driver = cx.update(|app| {
            GpuiLauncherDriver::new(
                bridge.clone(),
                sample_data(),
                LauncherOptions::default(),
                app,
            )
        });
        let view = driver.view().clone();
        let placement = adapter_test_placement()?;
        bridge.show(&placement).expect("show 应非阻塞受理");
        let visible_immediately = bridge.is_visible();
        let show_rect = bridge.visible_rect();
        driver.tick(cx).await;
        pump(cx, 6).await;
        driver.tick(cx).await;
        pump(cx, 2).await;
        let opened = driver.window().is_some();
        let logical_width = cx.update(|app| view.read(app).desired_window_width());
        let layout_height = cx.update(|app| view.read(app).desired_window_height());
        let rect_after_open = bridge.visible_rect();
        let (native_open, client_open) =
            adapter_window_geometry(cx, driver.window().ok_or("适配器未创建窗口")?)?;
        // 外框含不可见系统边框；客户区必须与桥接矩形一致，两者均应围绕工作区中心。
        let center_tolerance = ((placement.dpi as f32 / 96.0) * 8.0).ceil() as i32 + 2;
        let centered_in_work = |rect: &Rect| {
            let work = placement.work_area;
            (rect.x + rect.width / 2 - (work.x + work.width / 2)).abs() <= center_tolerance
                && (rect.y + rect.height / 2 - (work.y + work.height / 2)).abs() <= center_tolerance
        };
        let geometry_matches = |rect: Option<Rect>, outer: Rect, client: Rect, height: f32| {
            let scale = placement.dpi as f32 / 96.0;
            let close = |a: i32, b: i32| (a - b).abs() <= 2;
            rect.is_some_and(|rect| {
                close(rect.x, client.x)
                    && close(rect.y, client.y)
                    && close(rect.width, client.width)
                    && close(rect.height, client.height)
                    && close(client.width, (logical_width * scale).round() as i32)
                    && close(client.height, (height * scale).round() as i32)
                    && centered_in_work(&client)
                    && centered_in_work(&outer)
            })
        };
        let centered_after_open =
            geometry_matches(rect_after_open, native_open, client_open, layout_height);
        // 展开最近使用并输入查询，随后隐藏窗口验证视图实体状态保留与重新显示。
        with_view(
            cx,
            driver.window().ok_or("适配器未创建窗口")?,
            |view, _, cx| {
                view.toggle_group(GroupKind::Recent, cx);
            },
        )?;
        with_view(
            cx,
            driver.window().ok_or("适配器未创建窗口")?,
            |view, _, cx| {
                view.set_query_text("k", cx);
                view.set_search_outcome(sample_search("k"), cx);
                view.toggle_group(GroupKind::Results, cx);
            },
        )?;
        pump(cx, 4).await;
        driver.tick(cx).await;
        pump(cx, 2).await;
        let (before_height, before_selected, before_results) = cx.update(|app| {
            let controller = view.read(app).controller();
            (
                controller.layout().height,
                controller.selected_key().map(str::to_owned),
                controller
                    .build_groups()
                    .into_iter()
                    .find(|group| group.kind == GroupKind::Results)
                    .map(|group| group.items.len()),
            )
        });
        bridge.hide().expect("hide 应非阻塞受理");
        driver.tick(cx).await;
        pump(cx, 4).await;
        let hidden_window = driver.window().is_none();
        let hidden_invisible = !bridge.is_visible() && bridge.visible_rect().is_none();
        bridge.show(&placement).expect("重新 show 应受理");
        driver.tick(cx).await;
        pump(cx, 6).await;
        driver.tick(cx).await;
        pump(cx, 2).await;
        let reopened = driver.window().is_some();
        let restored_query = cx.update(|app| view.read(app).controller().query().to_owned());
        let restored_expanded = cx.update(|app| view.read(app).controller().expanded_recent());
        let (reopened_height, reopened_selected, reopened_results) = cx.update(|app| {
            let controller = view.read(app).controller();
            (
                controller.layout().height,
                controller.selected_key().map(str::to_owned),
                controller
                    .build_groups()
                    .into_iter()
                    .find(|group| group.kind == GroupKind::Results)
                    .map(|group| group.items.len()),
            )
        });
        let reopened_rect = bridge.visible_rect();
        let (native_reopen, client_reopen) =
            adapter_window_geometry(cx, driver.window().ok_or("适配器未重新创建窗口")?)?;
        let recentered_after_reopen =
            geometry_matches(reopened_rect, native_reopen, client_reopen, reopened_height);
        bridge.close();
        driver.tick(cx).await;
        pump(cx, 3).await;
        let closed_window = driver.window().is_none();
        record(
            &mut checks,
            "adapter_bridge_show_hide_reopen_restores_view_state",
            visible_immediately
                && show_rect == Some(placement.rect)
                && opened
                && (logical_width - 800.0).abs() < 0.5
                && centered_after_open
                && hidden_window
                && hidden_invisible
                && reopened
                && restored_query == "k"
                && restored_expanded
                && before_results == Some(19)
                && reopened_results == before_results
                && before_selected.is_some()
                && reopened_selected == before_selected
                && before_height > layout_height
                && (reopened_height - before_height).abs() < 0.5
                && recentered_after_reopen
                && closed_window
                && bridge.is_closed(),
            format!(
                "visible_now={visible_immediately} opened={opened} work={:?} monitor={:?} dpi={} logical_w={logical_width:.0} layout_h={layout_height:.1} rect_open={rect_after_open:?} outer_open={native_open:?} client_open={client_open:?} centered_open={centered_after_open} hidden_window={hidden_window} reopened={reopened} query={restored_query:?} expanded={restored_expanded} results={before_results:?}->{reopened_results:?} selected={before_selected:?}->{reopened_selected:?} height={before_height:.1}->{reopened_height:.1} rect_reopen={reopened_rect:?} outer_reopen={native_reopen:?} client_reopen={client_reopen:?} recentered={recentered_after_reopen} closed={closed_window} native_checked={}",
                placement.work_area,
                placement.monitor,
                placement.dpi,
                cfg!(windows)
            ),
        );
    }

    Ok((checks, shots))
}

/// 在独立验收任务里驱动全部检查，并把结果交回主线程。
fn run_acceptance(args: &Args) -> Result<Report, String> {
    let outcome: Arc<Mutex<Option<AcceptanceOutcome>>> = Arc::new(Mutex::new(None));
    let outcome_for_run = outcome.clone();
    let args_for_run = args.clone();
    gpui_kit::application().run(move |cx: &mut App| {
        let outcome = outcome_for_run.clone();
        let args = args_for_run.clone();
        cx.spawn(async move |cx: &mut AsyncApp| {
            let result = run_all(cx, &args).await;
            *outcome
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
            cx.update(|app| app.quit());
        })
        .detach();
    });
    let (checks, screenshots) = outcome
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
        .unwrap_or_else(|| Err("验收未产生结果（GPUI 提前退出）".to_owned()))?;
    let pass = checks.iter().all(|check| check.pass);
    Ok(Report {
        mode: "p09-real-window-private-desktop".to_owned(),
        crate_version: CRATE_VERSION.to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        window_desktop: private_desktop::current_desktop_name()
            .unwrap_or_else(|| "unknown".to_owned()),
        checks,
        screenshots,
        pass,
    })
}

/// 入口：默认在新建私有桌面上重启自身运行验收，输出报告与截图后按子进程退出码返回。
fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("参数错误：{error}");
            std::process::exit(2);
        }
    };
    #[cfg(windows)]
    if std::env::var("RUNBA_P09_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        match private_desktop::run_on_private_desktop() {
            Ok(code) => std::process::exit(code as i32),
            Err(error) => {
                eprintln!("无法在私有桌面启动验收：{error}");
                std::process::exit(1);
            }
        }
    }
    let desktop_name = private_desktop::current_desktop_name().unwrap_or_default();
    if !desktop_name.starts_with("RunbaP09-") {
        eprintln!(
            "P09 验收拒绝在非隔离桌面 `{desktop_name}` 运行：请直接执行本示例，它会自行创建私有桌面；不要设置 RUNBA_P09_ON_PRIVATE_DESKTOP。"
        );
        std::process::exit(1);
    }
    let report_path = args.report.clone();
    let report = match run_acceptance(&args) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("P09 验收失败：{error}");
            std::process::exit(1);
        }
    };
    if let Some(parent) = report_path.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        eprintln!("创建报告目录失败：{error}");
        std::process::exit(1);
    }
    match serde_json::to_vec_pretty(&report) {
        Ok(bytes) => {
            if let Err(error) = fs::write(&report_path, bytes) {
                eprintln!("写入报告失败：{error}");
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("序列化报告失败：{error}");
            std::process::exit(1);
        }
    }
    println!(
        "P09 real-window acceptance: {} ({}/{} checks, {} screenshots)",
        if report.pass { "PASS" } else { "FAIL" },
        report.checks.iter().filter(|check| check.pass).count(),
        report.checks.len(),
        report.screenshots.len()
    );
    for check in &report.checks {
        println!(
            "[{}] {}: {}",
            if check.pass { "ok" } else { "FAIL" },
            check.name,
            check.detail
        );
    }
    if !report.pass {
        std::process::exit(1);
    }
}
