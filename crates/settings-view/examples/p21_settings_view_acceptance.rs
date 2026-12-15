// @author kongweiguang

//! P21 真实后台 GPUI 验收示例：私有桌面真实窗口、P06 真实 SQLite、P11 真实插件
//! 管理器、内存宿主端口与真实键鼠事件/截图。
//!
//! 运行方式（工作区已接入且锁文件已由维护方更新）：
//! `cargo run -p runba-settings-view --example p21_settings_view_acceptance --locked -- --report target/p21-acceptance.json --screenshots ../../design/native-settings`
//!
//! 示例只在 Windows 私有桌面运行，不激活桌面、不使用系统跟踪/提权/正式数据；
//! 插件权限使用真实临时 `.runba` 包与 P11 事务，开机启动仅写入内存端口，绝不修改
//! 系统登录项、用户桌面或真实配置。

#[path = "../tests/support/mod.rs"]
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{
    App, AppContext as _, AsyncApp, Bounds, Entity, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, PlatformInput, Subscription, Window, WindowHandle, point, px,
    size,
};
use runba_settings_view::{
    ADD_BUTTON_WIDTH, BANNER_GAP, BANNER_HEIGHT, COMMAND_FORM_ACTION_HEIGHT, COMMAND_TAB_GAP,
    COMMAND_TAB_HEIGHT, COMMAND_TAB_WIDTH, CONFIG_BACKUP_HEADER_HEIGHT, CONTENT_PAD_X, CONTENT_TOP,
    CommandTarget, CustomAction, FieldId, INPUT_WIDTH, LIST_ROW_HEIGHT, NAV_WIDTH,
    PAGE_HEADER_HEIGHT, PERMISSION_ROW_HEIGHT, PLUGIN_HEADER_HEIGHT, ROW_HEIGHT, ROW_PAD_X,
    SECTION_GAP, SEGMENT_OPTION_WIDTH, SEGMENT_PADDING, SMALL_BUTTON_WIDTH, SUGGESTION_CHIP_WIDTH,
    SettingsPage, SettingsView, SettingsViewEvent, SettingsViewOptions, ShortcutCaptureKind,
    TARGET_PICKER_HEADER_HEIGHT, TARGET_PICKER_HEIGHT, TARGET_PICKER_ROW_HEIGHT,
    TARGET_PICKER_SEARCH_HEIGHT, TOGGLE_WIDTH, TOPBAR_HEIGHT, TargetPickerKind, ThemeSetting,
    open_settings_window, parse_export_json,
};
use serde::Serialize;
use serde_json::json;

use support::TestEnv;

#[derive(Clone, Debug, Serialize)]
struct Check {
    name: String,
    pass: bool,
    detail: String,
}

impl Check {
    /// 记录通过项，detail 写入可复核的实际值。
    fn pass(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: true,
            detail: detail.into(),
        }
    }

    /// 记录失败项，保留实际状态供报告定位。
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
    sha256: String,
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

/// Windows 私有桌面隔离：验收进程在独立桌面创建不激活窗口运行自身，不切换桌面。
#[cfg(windows)]
mod private_desktop {
    use std::ffi::{OsStr, c_void};
    use std::mem::size_of;
    use std::ptr;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, INFINITE, PROCESS_INFORMATION,
        STARTUPINFOW, WaitForSingleObject,
    };

    /// 当前线程所属桌面名，用于核对确实在 RunbaP21 私有桌面而非用户桌面。
    pub fn current_desktop_name() -> Option<String> {
        // SAFETY: 只查询当前线程桌面只读用户对象名，缓冲区为栈上定长 UTF-16。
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

    /// 转 NUL 结尾 UTF-16，供 Win32 W 接口使用。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 按 Windows 命令行规则引用单个参数，避免路径空格破坏子进程启动。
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

    /// 创建私有桌面并用相同参数重启自身；等待退出后关闭桌面，不触碰用户桌面。
    pub fn run_on_private_desktop() -> Result<u32, String> {
        let exe = std::env::current_exe().map_err(|error| format!("获取自身路径失败：{error}"))?;
        let desktop_name = format!("RunbaP21-{}", std::process::id());
        let desktop_wide = wide(&desktop_name);
        // SAFETY: CreateDesktopW 创建独立桌面对象，参数均为有效指针；桌面只由本进程使用。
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
            // SAFETY: desktop 由 CreateDesktopW 返回，仅在此处关闭一次。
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
        // SAFETY: 只设置两个隔离标记环境变量，不修改系统配置或用户桌面。
        unsafe {
            std::env::set_var("RUNBA_P21_ON_PRIVATE_DESKTOP", "1");
            std::env::set_var("RUNBA_P21_DESKTOP_NAME", &desktop_name);
        }
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: 命令行缓冲区以 NUL 结尾且可写，子进程在新建私有桌面启动。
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
        // SAFETY: process 由成功的 CreateProcessW 填充，等待后读取退出码并关闭句柄。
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
    /// 非 Windows 主机不在本轮实机验收范围，返回空桌面名如实标注。
    pub fn current_desktop_name() -> Option<String> {
        None
    }
}

/// 验收选项：报告路径与可选截图目录。
#[derive(Clone)]
struct Args {
    report: PathBuf,
    screenshots: Option<PathBuf>,
}

/// 解析命令行参数；未知参数立即失败，避免把拼写错误当默认运行。
fn parse_args() -> Result<Args, String> {
    let mut report = PathBuf::from("target/p21-acceptance.json");
    let mut screenshots = std::env::var_os("RUNBA_P21_SCREENSHOTS").map(PathBuf::from);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--report" => {
                report = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--report 需要文件路径".to_owned())?,
                );
            }
            "--screenshots" => {
                screenshots = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--screenshots 需要目录".to_owned())?,
                ));
            }
            "--help" | "-h" => {
                println!(
                    "用法: p21_settings_view_acceptance [--report <json>] [--screenshots <dir>]"
                );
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

/// 验收宿主：隔离环境、真实视图、私有桌面窗口与事件记录。
struct Harness {
    // 先释放视图/窗口/订阅，让环境中最后一个 SettingsService 克隆先销毁，
    // 再由 TestEnv Drop 关闭 SQLite 并清理隔离临时目录。
    view: Entity<SettingsView>,
    window: WindowHandle<SettingsView>,
    events: Arc<Mutex<Vec<SettingsViewEvent>>>,
    _subscription: Subscription,
    env: TestEnv,
}

impl Harness {
    /// 打开隔离环境、安装真实测试插件并在私有桌面创建不抢焦点的设置窗口。
    async fn open(cx: &mut AsyncApp) -> Result<Self, String> {
        let env = TestEnv::new("p21-acceptance")?;
        env.install_plugin("com.example.p21", &["storage", "clipboard.read"])?;
        let initial = env.service().initial_snapshot();
        let service = env.service().clone();
        let view = cx.update(|app| {
            app.new(|cx| {
                SettingsView::new(
                    service,
                    initial,
                    SettingsViewOptions {
                        system_dark: false,
                        system_locale: "zh-CN".to_owned(),
                    },
                    cx,
                )
            })
        });
        let events: Arc<Mutex<Vec<SettingsViewEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_for_sub = events.clone();
        let subscription = cx.update(|app| {
            app.subscribe(&view, move |_view, event: &SettingsViewEvent, _cx| {
                events_for_sub
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(event.clone());
            })
        });
        let bounds = Bounds::new(point(px(48.0), px(32.0)), size(px(1120.0), px(800.0)));
        let window = open_settings_window(cx, view.clone(), bounds, true, false, true).await?;
        Ok(Self {
            env,
            view,
            window,
            events,
            _subscription: subscription,
        })
    }

    /// 返回指定事件之后的新事件副本，用于逐步断言宿主通知。
    fn events_since(&self, index: usize) -> Vec<SettingsViewEvent> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .skip(index)
            .cloned()
            .collect()
    }

    /// 当前事件数量，配合 events_since 记录增量事件。
    fn events_len(&self) -> usize {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

/// 在窗口更新闭包中操作窗口（不经过视图更新）。
fn with_window<R>(
    cx: &mut AsyncApp,
    window: WindowHandle<SettingsView>,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Result<R, String> {
    cx.update(|app| app.update_window(window.into(), |_, window, cx| f(window, cx)))
        .map_err(|error| format!("窗口更新失败：{error}"))
}

/// 在视图更新闭包中调用公开视图方法。
fn with_view<R>(
    cx: &mut AsyncApp,
    window: WindowHandle<SettingsView>,
    f: impl FnOnce(&mut SettingsView, &mut Window, &mut gpui_kit::Context<SettingsView>) -> R,
) -> Result<R, String> {
    cx.update(|app| window.update(app, |view, window, cx| f(view, window, cx)))
        .map_err(|error| format!("视图更新失败：{error}"))
}

/// 读取窗口当前视口逻辑尺寸，用于按真实窗口计算点击坐标。
fn viewport(cx: &mut AsyncApp, harness: &Harness) -> Result<(f32, f32), String> {
    with_window(cx, harness.window, |window, _| {
        let viewport = window.viewport_size();
        (viewport.width.as_f32(), viewport.height.as_f32())
    })
}

/// 等待若干帧，让 GPUI 处理通知、后台轮询与重绘。
async fn pump(cx: &mut AsyncApp, ticks: usize) {
    for _ in 0..ticks {
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 等待后台工作线程结束并让主线程应用结果，超时返回错误避免测试挂死。
async fn wait_idle(cx: &mut AsyncApp, harness: &Harness) -> Result<(), String> {
    for _ in 0..400 {
        let busy = cx.update(|app| harness.view.read(app).busy());
        if !busy {
            pump(cx, 2).await;
            return Ok(());
        }
        cx.background_executor()
            .timer(Duration::from_millis(10))
            .await;
    }
    Err("等待后台设置任务超时".to_owned())
}

/// 关闭顶部提示条并等待重绘，保证后续坐标点击与截图处于无提示条布局。
async fn dismiss_notice(cx: &mut AsyncApp, harness: &Harness) -> Result<(), String> {
    with_view(cx, harness.window, |view, _window, cx| {
        view.dismiss_notice(cx);
    })?;
    // 等布局与命中测试帧都刷新后再进行下一次点击，避免提示条收起前的旧命中区域。
    pump(cx, 6).await;
    Ok(())
}

/// 派发一次真实按键。
async fn dispatch_key(
    cx: &mut AsyncApp,
    harness: &Harness,
    key: &str,
    key_char: Option<&str>,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Result<bool, String> {
    dispatch_key_platform(cx, harness, key, key_char, ctrl, alt, shift, false).await
}

/// 带平台修饰键（Win/Super）的按键派发，用于验证系统保留组合与直接录入。
#[allow(clippy::too_many_arguments)]
async fn dispatch_key_platform(
    cx: &mut AsyncApp,
    harness: &Harness,
    key: &str,
    key_char: Option<&str>,
    ctrl: bool,
    alt: bool,
    shift: bool,
    platform: bool,
) -> Result<bool, String> {
    let keystroke = Keystroke {
        modifiers: Modifiers {
            control: ctrl,
            alt,
            shift,
            platform,
            function: false,
        },
        key: key.to_owned(),
        key_char: key_char.map(str::to_owned),
    };
    with_window(cx, harness.window, |window, cx| {
        window.dispatch_keystroke(keystroke, cx)
    })
}

/// 逐字符派发普通按键；真实输入法提交路径与合成按键一致。
async fn type_text(cx: &mut AsyncApp, harness: &Harness, text: &str) -> Result<(), String> {
    for ch in text.chars() {
        let key = ch.to_string();
        dispatch_key(cx, harness, &key, Some(&key), false, false, false).await?;
    }
    pump(cx, 2).await;
    Ok(())
}

/// 派发真实鼠标按下与抬起，走 GPUI 点击识别与元素 on_click。
async fn click_at(cx: &mut AsyncApp, harness: &Harness, x: f32, y: f32) -> Result<(), String> {
    let position = point(px(x), px(y));
    with_window(cx, harness.window, |window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        true
    })?;
    // 点击后等待多帧，确保页面切换/提示条收起的布局已用于下一次命中测试。
    pump(cx, 6).await;
    Ok(())
}

/// 读取当前设置状态快照，供检查与坐标计算共用同一权威值。
fn state(cx: &mut AsyncApp, harness: &Harness) -> runba_settings_view::SettingsState {
    cx.update(|app| harness.view.read(app).state().clone())
}

/// 记录一条检查结果。
fn record(checks: &mut Vec<Check>, name: &str, condition: bool, detail: impl Into<String>) {
    if condition {
        checks.push(Check::pass(name, detail));
    } else {
        checks.push(Check::fail(name, detail));
    }
}

/// 内容区页头下方、无提示条时卡片顶部 y 坐标。
fn body_top(banner: bool) -> f32 {
    TOPBAR_HEIGHT
        + CONTENT_TOP
        + PAGE_HEADER_HEIGHT
        + if banner {
            BANNER_HEIGHT + BANNER_GAP
        } else {
            0.0
        }
}

/// 卡片行内右侧内边缘 x 坐标；所有控件按窗口宽度和固定内距右对齐。
fn inner_right(viewport_width: f32) -> f32 {
    viewport_width - CONTENT_PAD_X - ROW_PAD_X
}

/// 分段控件第 i 个选项中心 x 坐标（总选项数 n），与渲染固定宽度一致。
fn segment_x(viewport_width: f32, n: usize, index: usize) -> f32 {
    inner_right(viewport_width) - (n - index) as f32 * SEGMENT_OPTION_WIDTH
        + SEGMENT_PADDING
        + SEGMENT_OPTION_WIDTH / 2.0
        - SEGMENT_PADDING
}

/// 设置行中心 y 坐标。
fn row_y(card_top: f32, row_index: usize) -> f32 {
    card_top + row_index as f32 * ROW_HEIGHT + ROW_HEIGHT / 2.0
}

/// 左侧导航第 index 项中心坐标（General..Config 八个分组）。
fn nav_point(index: usize) -> (f32, f32) {
    (
        NAV_WIDTH / 2.0,
        TOPBAR_HEIGHT + 12.0 + index as f32 * (36.0 + 4.0) + 18.0,
    )
}

/// 自定义命令页第 index 个二级页签中心坐标。
fn command_tab_point(index: usize) -> (f32, f32) {
    (
        NAV_WIDTH
            + CONTENT_PAD_X
            + index as f32 * (COMMAND_TAB_WIDTH + COMMAND_TAB_GAP)
            + COMMAND_TAB_WIDTH / 2.0,
        body_top(false) + COMMAND_TAB_HEIGHT / 2.0,
    )
}

/// 保存当前真实窗口渲染帧为 PNG，并返回带 SHA-256 的截图元数据。
async fn capture(
    cx: &mut AsyncApp,
    harness: &Harness,
    dir: &Path,
    file: &str,
    theme: &'static str,
    scenario: &'static str,
) -> Result<ScreenshotInfo, String> {
    pump(cx, 4).await;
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
    let bytes = fs::read(&target).map_err(|error| format!("回读截图失败：{error}"))?;
    let (vw, vh) = viewport(cx, harness)?;
    Ok(ScreenshotInfo {
        file: file.to_owned(),
        theme,
        scenario,
        width,
        height,
        viewport_width: vw,
        viewport_height: vh,
        sha256: sha256_bytes(&bytes),
    })
}

/// 配置了截图目录时保存截图；否则只等待几帧让 UI 稳定。
async fn capture_if(
    cx: &mut AsyncApp,
    args: &Args,
    harness: &Harness,
    file: &str,
    theme: &'static str,
    scenario: &'static str,
) -> Result<Option<ScreenshotInfo>, String> {
    match &args.screenshots {
        Some(dir) => Ok(Some(
            capture(cx, harness, dir, file, theme, scenario).await?,
        )),
        None => {
            pump(cx, 4).await;
            Ok(None)
        }
    }
}

/// 计算字节 SHA-256 十六进制摘要，供截图清单与导出核对。
fn sha256_bytes(bytes: &[u8]) -> String {
    support::sha256_bytes(bytes)
}

/// 在隔离后台真实执行全流程界面交互验收，返回检查项与截图清单。
async fn run_all(
    cx: &mut AsyncApp,
    args: &Args,
) -> Result<(Vec<Check>, Vec<ScreenshotInfo>), String> {
    let mut checks = Vec::new();
    let mut shots = Vec::new();
    let main = Harness::open(cx).await?;
    pump(cx, 6).await;

    let desktop = private_desktop::current_desktop_name().unwrap_or_default();
    record(
        &mut checks,
        "private_desktop_isolated",
        desktop.starts_with("RunbaP21-"),
        format!("desktop={desktop}"),
    );
    let initial_state = state(cx, &main);
    let plugin_count = cx.update(|app| main.view.read(app).plugins().len());
    record(
        &mut checks,
        "initial_defaults_real_sqlite_and_plugin_list",
        initial_state == runba_settings_view::SettingsState::default()
            && plugin_count == 1
            && cx.update(|app| main.view.read(app).load_error().is_none()),
        format!("plugin_count={plugin_count}"),
    );

    let (w, h) = viewport(cx, &main)?;
    let viewport_width = w;
    let viewport_height = h;
    record(
        &mut checks,
        "window_default_viewport_1120x800",
        (w - 1120.0).abs() <= 2.0 && (h - 800.0).abs() <= 2.0,
        format!("viewport={w}x{h}"),
    );

    // 桌面注入名称候选：设置页不再要求用户输入内部条目 ID。
    with_view(cx, main.window, |view, _window, cx| {
        view.set_command_targets(
            vec![
                CommandTarget::new("app:demo.zed", "Zed")
                    .with_source("应用")
                    .with_keywords(&["editor", "代码编辑器"]),
                CommandTarget::new("app:chrome", "Google Chrome")
                    .with_source("应用")
                    .with_keywords(&["chrome", "browser"]),
                CommandTarget::new("plugin:runba.calculator:calc", "计算稿纸")
                    .with_source("插件命令")
                    .with_keywords(&["calc", "calculator", "计算"]),
                CommandTarget::new("plugin:runba.json-editor:format", "JSON 编辑器")
                    .with_source("插件命令")
                    .with_keywords(&["json", "format"]),
            ],
            cx,
        );
    })?;
    pump(cx, 2).await;
    let target_count = cx.update(|app| main.view.read(app).command_targets().len());
    record(
        &mut checks,
        "command_targets_injected_for_name_selection",
        target_count == 4
            && cx.update(|app| main.view.read(app).search_targets("calc").len()) == 1
            && cx.update(|app| {
                main.view
                    .read(app)
                    .target_name("plugin:runba.calculator:calc")
            }) == "计算稿纸",
        format!("targets={target_count}"),
    );

    // -----------------------------------------------------------------
    // 外观：导航点击、主题暗/亮、字号/密度/宽度/动效、真实截图
    // -----------------------------------------------------------------
    let (nx, ny) = nav_point(1);
    click_at(cx, &main, nx, ny).await?;
    let page = cx.update(|app| main.view.read(app).page());
    record(
        &mut checks,
        "nav_click_opens_appearance",
        page == SettingsPage::Appearance,
        format!("page={:?}", page.as_str()),
    );

    let card_top = body_top(false);
    let theme_y = row_y(card_top, 0);
    // 暗色为第三项 (index 2)。
    click_at(cx, &main, segment_x(w, 3, 2), theme_y).await?;
    wait_idle(cx, &main).await?;
    let after_dark = state(cx, &main);
    let host_dark = main.env.host.applied();
    record(
        &mut checks,
        "theme_dark_click_persisted_readback",
        after_dark.appearance.theme == ThemeSetting::Dark
            && host_dark.appearance.theme == ThemeSetting::Dark
            && cx.update(|app| main.view.read(app).resolved_theme())
                == runba_launcher_view::theme::ThemeKind::Dark,
        format!("theme={:?}", after_dark.appearance.theme),
    );
    dismiss_notice(cx, &main).await?;
    shots.push(capture_if(cx, args, &main, "dark-appearance.png", "dark", "appearance").await?);
    shots.retain(|item| item.is_some());

    // 字号大、密度六列、宽度紧凑、动效减弱。
    click_at(cx, &main, segment_x(w, 3, 2), row_y(card_top, 1)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    click_at(cx, &main, segment_x(w, 3, 1), row_y(card_top, 2)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    click_at(cx, &main, segment_x(w, 2, 1), row_y(card_top, 3)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    click_at(cx, &main, segment_x(w, 3, 2), row_y(card_top, 4)).await?;
    wait_idle(cx, &main).await?;
    let modified = state(cx, &main);
    let host_modified = main.env.host.applied();
    record(
        &mut checks,
        "appearance_font_density_width_motion_clicked",
        modified.appearance.font_size == runba_settings_view::FontSize::Large
            && modified.appearance.icon_density == runba_settings_view::IconDensity::Six
            && modified.appearance.window_width == runba_settings_view::WindowWidth::Compact
            && modified.appearance.motion == runba_settings_view::MotionSetting::Reduced
            && host_modified.appearance == modified.appearance
            && !cx.update(|app| main.view.read(app).motion_effective()),
        format!("appearance={:?}", modified.appearance),
    );
    dismiss_notice(cx, &main).await?;

    // 恢复跟随系统（示例系统为浅色）与标准外观并截图。
    click_at(cx, &main, segment_x(w, 3, 0), row_y(card_top, 0)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    click_at(cx, &main, segment_x(w, 3, 1), row_y(card_top, 1)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    click_at(cx, &main, segment_x(w, 3, 0), row_y(card_top, 2)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    click_at(cx, &main, segment_x(w, 2, 0), row_y(card_top, 3)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    click_at(cx, &main, segment_x(w, 3, 0), row_y(card_top, 4)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    let light_state = state(cx, &main);
    record(
        &mut checks,
        "appearance_light_standard_restored",
        light_state.appearance == runba_settings_view::AppearanceSettings::default()
            && cx.update(|app| main.view.read(app).resolved_theme())
                == runba_launcher_view::theme::ThemeKind::Light,
        format!("appearance={:?}", light_state.appearance),
    );
    shots.push(
        capture_if(
            cx,
            args,
            &main,
            "light-appearance.png",
            "light",
            "appearance",
        )
        .await?,
    );

    // -----------------------------------------------------------------
    // 通用：导航点击、英文切换与开机启动
    // -----------------------------------------------------------------
    let (nx, ny) = nav_point(0);
    click_at(cx, &main, nx, ny).await?;
    let general_top = body_top(false);
    click_at(cx, &main, segment_x(w, 3, 2), row_y(general_top, 0)).await?;
    wait_idle(cx, &main).await?;
    let english = state(cx, &main);
    let english_lang = cx.update(|app| main.view.read(app).resolved_language());
    record(
        &mut checks,
        "language_english_clicked_resolves_ui",
        english.general.language == runba_settings_view::LanguageSetting::EnUs
            && english_lang == runba_settings_view::Lang::EnUs
            && main.env.host.applied().general.language
                == runba_settings_view::LanguageSetting::EnUs,
        format!("language={:?}", english_lang.as_str()),
    );
    dismiss_notice(cx, &main).await?;
    shots.push(
        capture_if(
            cx,
            args,
            &main,
            "light-general-en.png",
            "light",
            "general-english",
        )
        .await?,
    );

    // 切回简体中文并验证界面解析语言。
    click_at(cx, &main, segment_x(w, 3, 1), row_y(general_top, 0)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    let zh_lang = cx.update(|app| main.view.read(app).resolved_language());
    let toggle_x = inner_right(w) - TOGGLE_WIDTH / 2.0;
    click_at(cx, &main, toggle_x, row_y(general_top, 1)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    click_at(cx, &main, toggle_x, row_y(general_top, 1)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    record(
        &mut checks,
        "startup_intent_toggle_uses_isolated_port",
        zh_lang == runba_settings_view::Lang::ZhCn
            && main.env.host.startup_history() == vec![true, false]
            && !state(cx, &main).general.start_on_boot,
        format!("startup_history={:?}", main.env.host.startup_history()),
    );

    // -----------------------------------------------------------------
    // 快捷键：直接按组合键录入（Esc 取消、支持手动编辑）、按名称选择条目、冲突候选重试
    // -----------------------------------------------------------------
    let (ax, ay) = nav_point(1);
    click_at(cx, &main, ax, ay).await?;
    click_at(cx, &main, segment_x(w, 3, 2), row_y(card_top, 0)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    let (nx, ny) = nav_point(2);
    click_at(cx, &main, nx, ny).await?;

    let shortcuts_top = body_top(false);
    let rebind_row_y = row_y(shortcuts_top, 1);
    let global_capture_x = inner_right(w) - 104.0;
    let global_apply_x = inner_right(w) - 32.0;
    let global_input_x = inner_right(w) - 244.0;

    // 1) 点击录入后直接按 Ctrl+Alt+K，组合键规范化并自动应用/回读。
    click_at(cx, &main, global_capture_x, rebind_row_y).await?;
    let capture_started = cx.update(|app| {
        main.view.read(app).active_shortcut_capture() == Some(ShortcutCaptureKind::Global)
    });
    dispatch_key(cx, &main, "k", Some("k"), true, true, false).await?;
    wait_idle(cx, &main).await?;
    let captured = state(cx, &main);
    let captured_field = cx.update(|app| {
        main.view
            .read(app)
            .field_text(FieldId::GlobalShortcut)
            .to_owned()
    });
    record(
        &mut checks,
        "shortcut_capture_records_combo_and_applies",
        capture_started
            && captured.shortcut.global == "Ctrl+Alt+K"
            && captured_field == "Ctrl+Alt+K"
            && main.env.host.applied().shortcut.global == "Ctrl+Alt+K"
            && cx.update(|app| main.view.read(app).active_shortcut_capture().is_none())
            && cx.update(|app| main.view.read(app).notice().is_some()),
        format!("field={captured_field} active={}", captured.shortcut.global),
    );
    dismiss_notice(cx, &main).await?;

    // 2) 开始录入后按 Esc：取消录入且不改变草稿与已生效快捷键。
    click_at(cx, &main, global_capture_x, rebind_row_y).await?;
    dispatch_key(cx, &main, "escape", None, false, false, false).await?;
    pump(cx, 2).await;
    record(
        &mut checks,
        "shortcut_capture_esc_cancels_without_change",
        cx.update(|app| main.view.read(app).active_shortcut_capture().is_none())
            && state(cx, &main).shortcut.global == "Ctrl+Alt+K"
            && cx.update(|app| {
                main.view.read(app).field_text(FieldId::GlobalShortcut) == "Ctrl+Alt+K"
            }),
        "Esc 取消录入".to_owned(),
    );

    // 3) 手动编辑仍可用：点击输入框手填字符串后点击应用。
    click_at(cx, &main, global_input_x, rebind_row_y).await?;
    dispatch_key(cx, &main, "a", Some("a"), true, false, false).await?;
    type_text(cx, &main, "ctrl+shift+j").await?;
    let manual_typed = cx.update(|app| {
        main.view
            .read(app)
            .field_text(FieldId::GlobalShortcut)
            .to_owned()
    });
    click_at(cx, &main, global_apply_x, rebind_row_y).await?;
    wait_idle(cx, &main).await?;
    record(
        &mut checks,
        "shortcut_manual_edit_and_apply_clicked",
        manual_typed == "ctrl+shift+j"
            && state(cx, &main).shortcut.global == "Ctrl+Shift+J"
            && main.env.host.applied().shortcut.global == "Ctrl+Shift+J",
        format!("typed={manual_typed}"),
    );
    dismiss_notice(cx, &main).await?;

    // 4) 独立快捷键：点击选择器按名称搜索并选中“计算稿纸”，再直接按组合键录入并添加。
    let items_top = shortcuts_top + 2.0 * ROW_HEIGHT + SECTION_GAP;
    let selector_x = inner_right(w) - INPUT_WIDTH / 2.0;
    let selector_y = items_top + ROW_HEIGHT / 2.0;
    click_at(cx, &main, selector_x, selector_y).await?;
    let picker_opened = cx.update(|app| {
        main.view.read(app).active_target_picker() == Some(TargetPickerKind::Shortcut)
    });
    type_text(cx, &main, "calc").await?;
    shots.push(
        capture_if(
            cx,
            args,
            &main,
            "dark-target-picker.png",
            "dark",
            "target-picker-search",
        )
        .await?,
    );
    let picker_card_top = (viewport_height - TARGET_PICKER_HEIGHT) / 2.0;
    let picker_row0_y = picker_card_top
        + TARGET_PICKER_HEADER_HEIGHT
        + TARGET_PICKER_SEARCH_HEIGHT
        + TARGET_PICKER_ROW_HEIGHT / 2.0;
    click_at(cx, &main, viewport_width / 2.0, picker_row0_y).await?;
    let selected_target_id =
        cx.update(|app| main.view.read(app).field_text(FieldId::ItemId).to_owned());
    let selected_target_name =
        cx.update(|app| main.view.read(app).target_name(&selected_target_id));
    let item_row_y = items_top + ROW_HEIGHT + ROW_HEIGHT / 2.0;
    click_at(cx, &main, global_capture_x, item_row_y).await?;
    let item_capture_started = cx.update(|app| {
        main.view.read(app).active_shortcut_capture() == Some(ShortcutCaptureKind::Item)
    });
    dispatch_key(cx, &main, "u", Some("u"), true, false, true).await?;
    pump(cx, 2).await;
    let item_combo = cx.update(|app| {
        main.view
            .read(app)
            .field_text(FieldId::ItemShortcut)
            .to_owned()
    });
    click_at(cx, &main, global_apply_x, item_row_y).await?;
    wait_idle(cx, &main).await?;
    let item_state = state(cx, &main);
    record(
        &mut checks,
        "shortcut_item_picker_search_capture_and_add",
        picker_opened
            && cx.update(|app| main.view.read(app).active_target_picker().is_none())
            && selected_target_id == "plugin:runba.calculator:calc"
            && selected_target_name == "计算稿纸"
            && item_capture_started
            && item_combo == "Ctrl+Shift+U"
            && item_state.shortcut.item_shortcuts.len() == 1
            && item_state.shortcut.item_shortcuts[0].item_id == "plugin:runba.calculator:calc"
            && item_state.shortcut.item_shortcuts[0].shortcut == "Ctrl+Shift+U"
            && main.env.host.applied().shortcut.item_shortcuts
                == item_state.shortcut.item_shortcuts,
        format!("target={selected_target_id} name={selected_target_name} combo={item_combo}"),
    );
    dismiss_notice(cx, &main).await?;

    // 5) 冲突组合：直接录入 Ctrl+Alt+Space 保留旧键并显示候选；点击候选重试成功。
    main.env
        .host
        .add_conflict("Ctrl+Alt+Space")
        .map_err(|error| format!("注入快捷键冲突失败：{error}"))?;
    click_at(cx, &main, global_capture_x, rebind_row_y).await?;
    dispatch_key(cx, &main, "space", Some(" "), true, true, false).await?;
    wait_idle(cx, &main).await?;
    let conflict_state = state(cx, &main);
    let conflict = cx.update(|app| main.view.read(app).conflict().cloned());
    let suggestions = conflict
        .as_ref()
        .map(|item| item.suggestions.clone())
        .unwrap_or_default();
    record(
        &mut checks,
        "shortcut_conflict_keeps_old_and_offers_candidates",
        conflict_state.shortcut.global == "Ctrl+Shift+J"
            && conflict_state.shortcut.item_shortcuts.len() == 1
            && main.env.host.applied().shortcut.global == "Ctrl+Shift+J"
            && conflict.as_ref().is_some_and(|item| {
                item.requested == "Ctrl+Alt+Space"
                    && item.active == "Ctrl+Shift+J"
                    && !item.suggestions.is_empty()
            })
            && cx.update(|app| main.view.read(app).notice().is_none()),
        format!("suggestions={suggestions:?}"),
    );
    shots.push(
        capture_if(
            cx,
            args,
            &main,
            "dark-shortcuts-conflict.png",
            "dark",
            "shortcuts-conflict",
        )
        .await?,
    );

    if let Some(first) = suggestions.first().cloned() {
        let conflict_top = shortcuts_top + 2.0 * ROW_HEIGHT + SECTION_GAP;
        let chip_x = NAV_WIDTH + CONTENT_PAD_X + ROW_PAD_X + SUGGESTION_CHIP_WIDTH / 2.0;
        let chip_y = conflict_top + 52.0;
        click_at(cx, &main, chip_x, chip_y).await?;
        wait_idle(cx, &main).await?;
        let after_suggestion = state(cx, &main);
        record(
            &mut checks,
            "shortcut_conflict_suggestion_click_retries",
            after_suggestion.shortcut.global == first
                && after_suggestion.shortcut.item_shortcuts.len() == 1
                && main.env.host.applied().shortcut.global == first
                && cx.update(|app| main.view.read(app).conflict().is_none()),
            format!("global={first}"),
        );
        dismiss_notice(cx, &main).await?;
    } else {
        record(
            &mut checks,
            "shortcut_conflict_suggestion_click_retries",
            false,
            "没有候选可点击",
        );
    }

    // 6) 亮色快捷键页截图：展示按名称选择的独立快捷键与冲突重试后的稳定状态。
    let (ax, ay) = nav_point(1);
    click_at(cx, &main, ax, ay).await?;
    click_at(cx, &main, segment_x(w, 3, 1), row_y(card_top, 0)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    let (nx, ny) = nav_point(2);
    click_at(cx, &main, nx, ny).await?;
    shots.push(
        capture_if(
            cx,
            args,
            &main,
            "light-shortcuts.png",
            "light",
            "shortcuts-name-picker",
        )
        .await?,
    );
    let (ax, ay) = nav_point(1);
    click_at(cx, &main, ax, ay).await?;
    click_at(cx, &main, segment_x(w, 3, 2), row_y(card_top, 0)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    let (nx, ny) = nav_point(2);
    click_at(cx, &main, nx, ny).await?;

    // 7) 直接录入系统保留组合 Win+L：就地拒绝并保持录入态，Esc 可取消且不改旧键。
    click_at(cx, &main, global_capture_x, rebind_row_y).await?;
    dispatch_key_platform(cx, &main, "l", Some("l"), false, false, false, true).await?;
    pump(cx, 2).await;
    let reserved_notice = cx.update(|app| main.view.read(app).notice().cloned());
    let reserved_capture = cx.update(|app| main.view.read(app).active_shortcut_capture());
    let after_reserved = state(cx, &main);
    dispatch_key(cx, &main, "escape", None, false, false, false).await?;
    pump(cx, 2).await;
    record(
        &mut checks,
        "shortcut_reserved_capture_rejected_and_esc_cancels",
        reserved_notice
            .as_ref()
            .is_some_and(|notice| notice.title == "invalid-input")
            && reserved_capture == Some(ShortcutCaptureKind::Global)
            && after_reserved.shortcut.global == suggestions.first().cloned().unwrap_or_default()
            && main.env.host.applied().shortcut.global == after_reserved.shortcut.global
            && cx.update(|app| main.view.read(app).active_shortcut_capture().is_none())
            && cx.update(|app| main.view.read(app).notice().is_none()),
        format!(
            "global={} notice={:?}",
            after_reserved.shortcut.global,
            reserved_notice.as_ref().map(|item| item.title.clone())
        ),
    );

    // -----------------------------------------------------------------
    // 搜索：索引目录与忽略列表通过真实输入框与按钮添加
    // -----------------------------------------------------------------
    let (nx, ny) = nav_point(3);
    click_at(cx, &main, nx, ny).await?;
    let search_top = body_top(false);
    let extra_dir = main.env.root().join("extra-apps");
    let extra_text = extra_dir.to_string_lossy().into_owned();
    with_view(cx, main.window, |view, _window, cx| {
        view.set_field_text(FieldId::IndexDir, &extra_text, cx);
    })?;
    pump(cx, 2).await;
    let add_button_x = inner_right(w) - ADD_BUTTON_WIDTH / 2.0;
    click_at(cx, &main, add_button_x, row_y(search_top, 0)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    with_view(cx, main.window, |view, _window, cx| {
        view.set_field_text(FieldId::IgnorePattern, "*.tmp", cx);
    })?;
    pump(cx, 2).await;
    let search_after_dir = state(cx, &main);
    let ignore_card_top = search_top + ROW_HEIGHT + LIST_ROW_HEIGHT + SECTION_GAP;
    click_at(cx, &main, add_button_x, row_y(ignore_card_top, 0)).await?;
    wait_idle(cx, &main).await?;
    let search_after_ignore = state(cx, &main);
    record(
        &mut checks,
        "search_directory_and_ignore_added_clicked",
        search_after_dir.search.index_directories == vec![extra_text.clone()]
            && search_after_ignore.search.ignore_patterns == vec!["*.tmp".to_owned()]
            && main.env.host.applied().search == search_after_ignore.search,
        format!("search={:?}", search_after_ignore.search),
    );
    dismiss_notice(cx, &main).await?;
    shots.push(capture_if(cx, args, &main, "dark-search.png", "dark", "search").await?);

    // -----------------------------------------------------------------
    // 自定义命令：网址搜索与别名通过页签、表单输入与点击添加
    // -----------------------------------------------------------------
    let (nx, ny) = nav_point(4);
    click_at(cx, &main, nx, ny).await?;
    let (web_tab_x, tab_y) = command_tab_point(0);
    click_at(cx, &main, web_tab_x, tab_y).await?;
    let form_top = body_top(false) + COMMAND_TAB_HEIGHT + SECTION_GAP;
    with_view(cx, main.window, |view, _window, cx| {
        view.set_field_text(FieldId::CustomName, "GitHub 搜索", cx);
        view.set_field_text(FieldId::CustomKeyword, "gh", cx);
        view.set_field_text(
            FieldId::CustomPrimary,
            "https://github.com/search?q={query}",
            cx,
        );
    })?;
    pump(cx, 2).await;
    let add_custom_x = inner_right(w) - ADD_BUTTON_WIDTH / 2.0;
    let custom_add_y = form_top + 3.0 * ROW_HEIGHT + COMMAND_FORM_ACTION_HEIGHT / 2.0;
    click_at(cx, &main, add_custom_x, custom_add_y).await?;
    wait_idle(cx, &main).await?;
    let web_state = state(cx, &main);
    record(
        &mut checks,
        "commands_web_search_added_clicked",
        web_state.custom.entries.len() == 1
            && web_state.custom.entries[0].keyword == "gh"
            && matches!(
                web_state.custom.entries[0].action,
                CustomAction::WebSearch { .. }
            )
            && main.env.host.applied().custom == web_state.custom
            && cx.update(|app| {
                main.view
                    .read(app)
                    .field_text(FieldId::CustomKeyword)
                    .is_empty()
            }),
        format!("entries={}", web_state.custom.entries.len()),
    );
    dismiss_notice(cx, &main).await?;

    // 别名页签：通过名称搜索选择条目（无需内部 ID），再输入别名并点击添加。
    let (alias_tab_x, tab_y) = command_tab_point(4);
    click_at(cx, &main, alias_tab_x, tab_y).await?;
    let target_selector_x = inner_right(w) - INPUT_WIDTH / 2.0;
    let target_selector_y = form_top + ROW_HEIGHT / 2.0;
    click_at(cx, &main, target_selector_x, target_selector_y).await?;
    let alias_picker_opened = cx
        .update(|app| main.view.read(app).active_target_picker() == Some(TargetPickerKind::Alias));
    type_text(cx, &main, "chrome").await?;
    let picker_card_top = (viewport_height - TARGET_PICKER_HEIGHT) / 2.0;
    let picker_row0_y = picker_card_top
        + TARGET_PICKER_HEADER_HEIGHT
        + TARGET_PICKER_SEARCH_HEIGHT
        + TARGET_PICKER_ROW_HEIGHT / 2.0;
    click_at(cx, &main, viewport_width / 2.0, picker_row0_y).await?;
    let alias_target_id = cx.update(|app| {
        main.view
            .read(app)
            .field_text(FieldId::CustomName)
            .to_owned()
    });
    let alias_target_name = cx.update(|app| main.view.read(app).target_name(&alias_target_id));
    type_text(cx, &main, "browser").await?;
    let alias_typed = cx.update(|app| {
        main.view
            .read(app)
            .field_text(FieldId::CustomKeyword)
            .to_owned()
    });
    let alias_add_y = form_top + 2.0 * ROW_HEIGHT + COMMAND_FORM_ACTION_HEIGHT / 2.0;
    click_at(cx, &main, add_custom_x, alias_add_y).await?;
    wait_idle(cx, &main).await?;
    let alias_state = state(cx, &main);
    record(
        &mut checks,
        "commands_alias_picker_search_name_and_add",
        alias_picker_opened
            && cx.update(|app| main.view.read(app).active_target_picker().is_none())
            && alias_target_id == "app:chrome"
            && alias_target_name == "Google Chrome"
            && alias_typed == "browser"
            && alias_state.custom.aliases.len() == 1
            && alias_state.custom.aliases[0].item_id == "app:chrome"
            && alias_state.custom.aliases[0].alias == "browser"
            && main.env.host.applied().custom == alias_state.custom,
        format!("target={alias_target_id} name={alias_target_name} alias={alias_typed}"),
    );
    dismiss_notice(cx, &main).await?;
    shots.push(
        capture_if(
            cx,
            args,
            &main,
            "dark-commands-alias.png",
            "dark",
            "commands-alias-name-picker",
        )
        .await?,
    );
    // 回到网址搜索页签并截图。
    click_at(cx, &main, web_tab_x, tab_y).await?;
    shots.push(capture_if(cx, args, &main, "dark-commands.png", "dark", "commands").await?);

    // -----------------------------------------------------------------
    // 隐私：保留历史开关与清除历史；写入隔离 P10 状态用于验证保留别名/固定项
    // -----------------------------------------------------------------
    let launcher_state = json!({
        "version": 1,
        "aliases": {"app:demo.zed": "editor"},
        "pinnedIds": ["app:demo.zed"],
        "recentIds": ["app:demo.zed", "app:other"],
        "history": [
            {"id": "app:demo.zed", "query": "editor"},
            {"id": "app:other", "query": "other"}
        ]
    });
    runba_settings_view::block_on_handle(
        main.env.runtime.handle(),
        main.env
            .service()
            .storage()
            .settings_set("app", "launcher.state.v1", launcher_state),
    )
    .map_err(|error| format!("写入隔离启动器状态失败：{error}"))?;
    let (nx, ny) = nav_point(6);
    click_at(cx, &main, nx, ny).await?;
    let privacy_top = body_top(false);
    let toggle_x = inner_right(w) - TOGGLE_WIDTH / 2.0;
    click_at(cx, &main, toggle_x, row_y(privacy_top, 0)).await?;
    wait_idle(cx, &main).await?;
    let privacy_off = state(cx, &main);
    record(
        &mut checks,
        "privacy_history_toggle_clicked",
        !privacy_off.privacy.keep_search_history
            && !main.env.host.applied().privacy.keep_search_history,
        format!("keep={}", privacy_off.privacy.keep_search_history),
    );
    dismiss_notice(cx, &main).await?;
    let clear_card_top = privacy_top + ROW_HEIGHT + SECTION_GAP;
    let clear_button_x = inner_right(w) - 96.0 / 2.0;
    let before_clear_events = main.events_len();
    click_at(cx, &main, clear_button_x, row_y(clear_card_top, 0)).await?;
    wait_idle(cx, &main).await?;
    let history_report = cx.update(|app| main.view.read(app).last_history_clear().cloned());
    let stored_launcher = runba_settings_view::block_on_handle(
        main.env.runtime.handle(),
        main.env
            .service()
            .storage()
            .settings_get("app", "launcher.state.v1"),
    )
    .map_err(|error| format!("读取清除后的启动器状态失败：{error}"))?
    .unwrap_or(serde_json::Value::Null);
    let cleared_events = main.events_since(before_clear_events);
    record(
        &mut checks,
        "privacy_clear_history_clicked_preserves_aliases_pins",
        history_report.is_some_and(|report| {
            report.removed_history_entries == 2
                && report.removed_recent_entries == 2
                && report
                    .backup_path
                    .as_ref()
                    .is_some_and(|path| path.exists())
        }) && stored_launcher["history"] == json!([])
            && stored_launcher["recentIds"] == json!([])
            && stored_launcher["aliases"] == json!({"app:demo.zed": "editor"})
            && stored_launcher["pinnedIds"] == json!(["app:demo.zed"])
            && cleared_events
                .iter()
                .any(|event| matches!(event, SettingsViewEvent::HistoryCleared(_))),
        format!("history={cleared_events:?}"),
    );
    dismiss_notice(cx, &main).await?;
    shots.push(capture_if(cx, args, &main, "dark-privacy.png", "dark", "privacy").await?);

    // -----------------------------------------------------------------
    // 插件：开发者模式、真实 P11 授权/撤销与权限回读
    // -----------------------------------------------------------------
    let (nx, ny) = nav_point(5);
    click_at(cx, &main, nx, ny).await?;
    let plugins_top = body_top(false);
    let toggle_x = inner_right(w) - TOGGLE_WIDTH / 2.0;
    click_at(cx, &main, toggle_x, row_y(plugins_top, 0)).await?;
    wait_idle(cx, &main).await?;
    let dev_state = state(cx, &main);
    record(
        &mut checks,
        "plugins_developer_mode_toggle_clicked",
        dev_state.plugins.developer_mode
            && main.env.host.applied().plugins.developer_mode
            && cx.update(|app| {
                let view = main.view.read(app);
                let plugin = &view.plugins()[0];
                plugin.permissions.len() == 2
                    && plugin.runtime == "nsh"
                    && plugin
                        .commands
                        .iter()
                        .any(|command| command.command_id == "open")
            }),
        format!("developer_mode={}", dev_state.plugins.developer_mode),
    );
    dismiss_notice(cx, &main).await?;

    let plugin_card_top =
        plugins_top + ROW_HEIGHT + SECTION_GAP + PLUGIN_HEADER_HEIGHT + SECTION_GAP;
    let plugin_rows = cx.update(|app| main.view.read(app).plugins()[0].permissions.clone());
    let clipboard_index = plugin_rows
        .iter()
        .position(|row| row.permission == "clipboard.read")
        .ok_or_else(|| "未找到 clipboard.read 权限行".to_owned())?;
    let storage_index = plugin_rows
        .iter()
        .position(|row| row.permission == "storage")
        .ok_or_else(|| "未找到 storage 权限行".to_owned())?;
    let permission_button_x = inner_right(w) - SMALL_BUTTON_WIDTH / 2.0;
    let clipboard_y = plugin_card_top
        + PLUGIN_HEADER_HEIGHT
        + clipboard_index as f32 * PERMISSION_ROW_HEIGHT
        + PERMISSION_ROW_HEIGHT / 2.0;
    let before_perm_events = main.events_len();
    click_at(cx, &main, permission_button_x, clipboard_y).await?;
    wait_idle(cx, &main).await?;
    let after_grant_row = cx.update(|app| {
        main.view.read(app).plugins()[0]
            .permissions
            .iter()
            .find(|row| row.permission == "clipboard.read")
            .cloned()
    });
    let auth_after_grant = main
        .env
        .manager
        .authorization("com.example.p21")
        .map_err(|error| format!("读取授权失败：{error}"))?;
    record(
        &mut checks,
        "plugin_runtime_permission_grant_clicked_real_p11",
        after_grant_row.as_ref().is_some_and(|row| row.effective)
            && auth_after_grant
                .runtime_granted
                .iter()
                .any(|item| item == "clipboard.read")
            && auth_after_grant
                .effective_granted
                .iter()
                .any(|item| item == "clipboard.read")
            && main
                .events_since(before_perm_events)
                .iter()
                .any(|event| matches!(event, SettingsViewEvent::PluginPermissionsChanged(_))),
        format!("epoch={}", auth_after_grant.epoch),
    );
    dismiss_notice(cx, &main).await?;
    let storage_y = plugin_card_top
        + PLUGIN_HEADER_HEIGHT
        + storage_index as f32 * PERMISSION_ROW_HEIGHT
        + PERMISSION_ROW_HEIGHT / 2.0;
    let epoch_before_revoke = auth_after_grant.epoch;
    click_at(cx, &main, permission_button_x, storage_y).await?;
    wait_idle(cx, &main).await?;
    let after_revoke_row = cx.update(|app| {
        main.view.read(app).plugins()[0]
            .permissions
            .iter()
            .find(|row| row.permission == "storage")
            .cloned()
    });
    let auth_after_revoke = main
        .env
        .manager
        .authorization("com.example.p21")
        .map_err(|error| format!("读取授权失败：{error}"))?;
    record(
        &mut checks,
        "plugin_permission_revoke_clicked_readback",
        after_revoke_row
            .as_ref()
            .is_some_and(|row| row.revoked && !row.effective)
            && auth_after_revoke
                .revoked
                .iter()
                .any(|item| item == "storage")
            && !main
                .env
                .manager
                .has_permission("com.example.p21", "storage")
            && auth_after_revoke.epoch > epoch_before_revoke,
        format!("epoch={} ", auth_after_revoke.epoch),
    );
    dismiss_notice(cx, &main).await?;
    shots.push(capture_if(cx, args, &main, "dark-plugins.png", "dark", "plugins").await?);

    // -----------------------------------------------------------------
    // 配置：导出文件、UI 改设置后导入回读、伪造权限拒绝、备份与恢复默认
    // -----------------------------------------------------------------
    let (nx, ny) = nav_point(7);
    click_at(cx, &main, nx, ny).await?;
    let config_top = body_top(false);
    let export_path = main.env.root().join("p21-export.json");
    let import_path = export_path.clone();
    with_view(cx, main.window, |view, _window, cx| {
        view.set_field_text(FieldId::ExportPath, &export_path.to_string_lossy(), cx);
        view.set_field_text(FieldId::ImportPath, &import_path.to_string_lossy(), cx);
    })?;
    pump(cx, 2).await;
    let config_input_x = inner_right(w) - 64.0 - 8.0 - 150.0;
    let config_button_x = inner_right(w) - 32.0;
    let _ = config_input_x;
    let exported_events_before = main.events_len();
    click_at(cx, &main, config_button_x, row_y(config_top, 0)).await?;
    wait_idle(cx, &main).await?;
    let exported_state = state(cx, &main);
    let exported_file =
        fs::read_to_string(&export_path).map_err(|error| format!("读取导出文件失败：{error}"))?;
    let parsed_export =
        parse_export_json(&exported_file).map_err(|error| format!("解析导出配置失败：{error}"))?;
    let auth_before_import = main
        .env
        .manager
        .authorization("com.example.p21")
        .map_err(|error| format!("读取授权失败：{error}"))?;
    record(
        &mut checks,
        "config_export_clicked_writes_verified_file",
        parsed_export == exported_state
            && exported_file.len() > 100
            && main
                .events_since(exported_events_before)
                .iter()
                .any(|event| matches!(event, SettingsViewEvent::ConfigExported(_))),
        format!(
            "bytes={} path={}",
            exported_file.len(),
            export_path.display()
        ),
    );
    dismiss_notice(cx, &main).await?;

    // 通过外观页真实点击改成亮色，再把导入路径配置导回来验证回读。
    let (appearance_x, appearance_y) = nav_point(1);
    click_at(cx, &main, appearance_x, appearance_y).await?;
    click_at(cx, &main, segment_x(w, 3, 1), row_y(body_top(false), 0)).await?;
    wait_idle(cx, &main).await?;
    dismiss_notice(cx, &main).await?;
    let changed_state = state(cx, &main);
    let (config_x, config_y) = nav_point(7);
    click_at(cx, &main, config_x, config_y).await?;
    let backups_before_import = main
        .env
        .service()
        .list_backups()
        .map_err(|e| e.to_string())?
        .len();
    let import_events_before = main.events_len();
    click_at(cx, &main, config_button_x, row_y(config_top, 1)).await?;
    wait_idle(cx, &main).await?;
    let imported_state = state(cx, &main);
    let imported_host = main.env.host.applied();
    let auth_after_import = main
        .env
        .manager
        .authorization("com.example.p21")
        .map_err(|error| format!("读取授权失败：{error}"))?;
    let backups_after_import = main
        .env
        .service()
        .list_backups()
        .map_err(|e| e.to_string())?
        .len();
    record(
        &mut checks,
        "config_import_clicked_roundtrip_without_permission_change",
        changed_state.appearance.theme == ThemeSetting::Light
            && imported_state == exported_state
            && imported_host == exported_state
            && auth_after_import == auth_before_import
            && backups_after_import == backups_before_import + 1
            && main
                .events_since(import_events_before)
                .iter()
                .any(|event| matches!(event, SettingsViewEvent::ConfigImported(_))),
        format!(
            "theme={:?} backups={}",
            imported_state.appearance.theme, backups_after_import
        ),
    );
    dismiss_notice(cx, &main).await?;
    shots.push(capture_if(cx, args, &main, "dark-config.png", "dark", "config").await?);

    // 伪造权限字段导入：视图显示错误、配置与 P11 授权均不变。
    let mut forged: serde_json::Value = serde_json::from_str(&exported_file)
        .map_err(|error| format!("解析导出文件失败：{error}"))?;
    forged["pluginPermissions"] = json!({"com.example.p21": ["clipboard.read"]});
    let forged_text =
        serde_json::to_string(&forged).map_err(|error| format!("序列化失败：{error}"))?;
    with_view(cx, main.window, |view, _window, cx| {
        view.import_config_text(forged_text, cx);
    })?;
    wait_idle(cx, &main).await?;
    let forged_notice = cx.update(|app| main.view.read(app).notice().cloned());
    let forged_state = state(cx, &main);
    let forged_auth = main
        .env
        .manager
        .authorization("com.example.p21")
        .map_err(|error| format!("读取授权失败：{error}"))?;
    record(
        &mut checks,
        "forged_permission_import_rejected_no_escalation",
        forged_notice
            .as_ref()
            .is_some_and(|notice| notice.title == "import-invalid")
            && forged_state == exported_state
            && forged_auth == auth_before_import,
        format!(
            "notice={:?}",
            forged_notice.as_ref().map(|notice| notice.title.clone())
        ),
    );
    dismiss_notice(cx, &main).await?;

    // 手动备份按钮与恢复默认按钮。
    let backup_card_top = config_top + 2.0 * ROW_HEIGHT + SECTION_GAP;
    let backup_header_y = backup_card_top + CONFIG_BACKUP_HEADER_HEIGHT / 2.0;
    let create_backup_x = inner_right(w) - 112.0 - 8.0 - 44.0;
    let restore_defaults_x = inner_right(w) - 56.0;
    let backups_before_manual = main
        .env
        .service()
        .list_backups()
        .map_err(|e| e.to_string())?
        .len();
    let backup_events_before = main.events_len();
    click_at(cx, &main, create_backup_x, backup_header_y).await?;
    wait_idle(cx, &main).await?;
    let backups_after_manual = main
        .env
        .service()
        .list_backups()
        .map_err(|e| e.to_string())?
        .len();
    record(
        &mut checks,
        "config_create_backup_clicked",
        backups_after_manual == backups_before_manual + 1
            && main
                .events_since(backup_events_before)
                .iter()
                .any(|event| matches!(event, SettingsViewEvent::BackupCreated(_))),
        format!("backups={backups_after_manual}"),
    );
    dismiss_notice(cx, &main).await?;
    let defaults_events_before = main.events_len();
    click_at(cx, &main, restore_defaults_x, backup_header_y).await?;
    wait_idle(cx, &main).await?;
    let restored_state = state(cx, &main);
    let restored_host = main.env.host.applied();
    let defaults_backups = main
        .env
        .service()
        .list_backups()
        .map_err(|e| e.to_string())?;
    let defaults_events = main.events_since(defaults_events_before);
    record(
        &mut checks,
        "config_restore_defaults_clicked_with_backup",
        restored_state == runba_settings_view::SettingsState::default()
            && restored_host == runba_settings_view::SettingsState::default()
            && defaults_backups
                .iter()
                .any(|backup| backup.file_name.contains("before-restore-defaults"))
            && defaults_events
                .iter()
                .any(|event| matches!(event, SettingsViewEvent::DefaultsRestored(_))),
        format!("backups={}", defaults_backups.len()),
    );

    // 事件集合汇总：桌面可通过视图事件同步状态。
    let all_events = main.events_since(0);
    let has_applied = all_events
        .iter()
        .any(|event| matches!(event, SettingsViewEvent::Applied(_)));
    let has_history = all_events
        .iter()
        .any(|event| matches!(event, SettingsViewEvent::HistoryCleared(_)));
    let has_permission = all_events
        .iter()
        .any(|event| matches!(event, SettingsViewEvent::PluginPermissionsChanged(_)));
    let has_config = all_events
        .iter()
        .any(|event| matches!(event, SettingsViewEvent::ConfigImported(_)))
        && all_events
            .iter()
            .any(|event| matches!(event, SettingsViewEvent::DefaultsRestored(_)));
    record(
        &mut checks,
        "view_events_forwarded_for_desktop_wiring",
        has_applied && has_history && has_permission && has_config,
        format!("events={}", all_events.len()),
    );

    // 真实窗口缩放：视口变化后再恢复，确保可调整窗口路径工作。
    dismiss_notice(cx, &main).await?;
    with_window(cx, main.window, |window, _| {
        window.resize(size(px(980.0), px(680.0)));
    })?;
    pump(cx, 8).await;
    let (resized_w, resized_h) = viewport(cx, &main)?;
    with_window(cx, main.window, |window, _| {
        window.resize(size(px(1120.0), px(800.0)));
    })?;
    pump(cx, 8).await;
    let (restored_w, restored_h) = viewport(cx, &main)?;
    record(
        &mut checks,
        "window_resize_and_restore",
        (resized_w - 980.0).abs() <= 3.0
            && (resized_h - 680.0).abs() <= 3.0
            && (restored_w - 1120.0).abs() <= 3.0
            && (restored_h - 800.0).abs() <= 3.0,
        format!("resized={resized_w}x{resized_h} restored={restored_w}x{restored_h}"),
    );

    Ok((checks, shots.into_iter().flatten().collect()))
}

/// 启动 GPUI 应用并执行真实窗口验收，返回报告。
fn run_acceptance(args: &Args) -> Result<Report, String> {
    type AcceptanceResult = Result<(Vec<Check>, Vec<ScreenshotInfo>), String>;
    let outcome: Arc<Mutex<Option<AcceptanceResult>>> = Arc::new(Mutex::new(None));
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
        mode: "p21-real-window-private-desktop".to_owned(),
        crate_version: runba_settings_view::CRATE_VERSION.to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        window_desktop: private_desktop::current_desktop_name()
            .unwrap_or_else(|| "unknown".to_owned()),
        checks,
        screenshots,
        pass,
    })
}

/// 在 GPUI 应用完全退出、窗口实体与存储句柄释放后清理本次隔离工作区。
/// 只匹配当前进程 ID 的 `runba-p21-acceptance-*` 前缀，不触碰其他目录。
fn cleanup_acceptance_workspaces() {
    let prefix = format!("runba-p21-acceptance-{}-", std::process::id());
    let Ok(entries) = fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// 入口：Windows 自动在私有桌面重启自身，运行验收并输出报告/截图/清单。
fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("参数错误：{error}");
            std::process::exit(2);
        }
    };
    #[cfg(windows)]
    if std::env::var("RUNBA_P21_ON_PRIVATE_DESKTOP")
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
    if !desktop_name.starts_with("RunbaP21-") {
        eprintln!(
            "P21 验收拒绝在非隔离桌面 `{desktop_name}` 运行：请直接执行本示例，它会自行创建私有桌面；不要设置 RUNBA_P21_ON_PRIVATE_DESKTOP。"
        );
        std::process::exit(1);
    }
    let outcome = run_acceptance(&args);
    cleanup_acceptance_workspaces();
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            eprintln!("P21 验收失败：{error}");
            std::process::exit(1);
        }
    };
    if let Some(parent) = args.report.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        eprintln!("创建报告目录失败：{error}");
        std::process::exit(1);
    }
    match serde_json::to_vec_pretty(&report) {
        Ok(bytes) => {
            if let Err(error) = fs::write(&args.report, bytes) {
                eprintln!("写入报告失败：{error}");
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("序列化报告失败：{error}");
            std::process::exit(1);
        }
    }
    if let Some(dir) = &args.screenshots {
        let manifest = serde_json::json!({
            "tool": "P21 real GPUI window render_to_image on private desktop",
            "note": "Screenshots use isolated workspace, real P06 SQLite, real P11 manager with a local test ZIP plugin and a memory host port; no system startup items, production data or real keys are touched.",
            "crateVersion": report.crate_version,
            "os": report.os,
            "arch": report.arch,
            "windowDesktop": report.window_desktop,
            "pass": report.pass,
            "checksPassed": report.checks.iter().filter(|check| check.pass).count(),
            "checksTotal": report.checks.len(),
            "checks": report.checks,
            "screenshots": report.screenshots,
        });
        if let Ok(bytes) = serde_json::to_vec_pretty(&manifest) {
            let _ = fs::write(dir.join("manifest.json"), bytes);
        }
    }
    println!(
        "P21 real-window acceptance: {} ({}/{} checks, {} screenshots)",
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
