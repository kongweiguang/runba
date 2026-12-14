// @author kongweiguang
//! P16 真实后台 GPUI 验收示例：私有桌面真实窗口、真实签名目录、本地临时 HTTPS 站点与真实包。
//!
//! 运行方式（工作区已接入且锁文件已由维护方更新）：
//! `cargo run -p runba-plugin-center --example p16_acceptance --locked -- --report target/p16-acceptance.json --screenshots ../../design/native-center`
//!
//! 示例只在 Windows 私有桌面运行，不激活桌面、不使用系统跟踪/提权/正式数据/真实密钥；
//! 网络由工作线程在本地回环 HTTPS 站点完成，验收通过真实键鼠事件与截图验证 UI 与事务结果。

#[path = "../tests/support/mod.rs"]
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{
    App, AppContext as _, AsyncApp, Bounds, Entity, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, PlatformInput, Subscription, Window, WindowHandle, point, px,
    size,
};
use runba_plugin_center::{
    ACTION_BUTTON_HEIGHT, CLEAR_DATA_MODAL_HEIGHT, CLEAR_DATA_MODAL_WIDTH, CenterTab, CenterTheme,
    DETAIL_ACTIONS_TOP, DETAIL_PAD, InstallStatus, JobKind, LIST_HEAD_HEIGHT, LIST_ROW_HEIGHT,
    LIST_WIDTH, MODAL_HEIGHT, MODAL_WIDTH, NAV_WIDTH, PluginCenterBackend, PluginCenterEvent,
    PluginCenterState, PluginCenterView, PluginCenterViewOptions, TOPBAR_HEIGHT,
    open_plugin_center_window, plugin_center_window_options,
};
use runba_plugin_manager::{InstallApproval, PluginState};
use serde::Serialize;

use support::{
    FakeLifecycle, StandardFixtures, TestEnv, publish_standard_catalog, standard_fixtures,
};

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
        CloseDesktop, CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, INFINITE, PROCESS_INFORMATION,
        STARTUPINFOW, WaitForSingleObject,
    };

    /// 当前线程所属桌面名，用于核对确实在 RunbaP16 私有桌面而非用户桌面。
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
        let desktop_name = format!("RunbaP16-{}", std::process::id());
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
            std::env::set_var("RUNBA_P16_ON_PRIVATE_DESKTOP", "1");
            std::env::set_var("RUNBA_P16_DESKTOP_NAME", &desktop_name);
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
    let mut report = std::env::var_os("RUNBA_P16_REPORT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/p16-acceptance.json"));
    let mut screenshots = std::env::var_os("RUNBA_P16_SCREENSHOTS").map(PathBuf::from);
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
                println!("用法: p16_acceptance [--report <json>] [--screenshots <dir>]");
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

/// 验收宿主：真实视图、后台服务、隔离站点与事件日志共同完成断言。
struct Harness {
    view: Entity<PluginCenterView>,
    window: WindowHandle<PluginCenterView>,
    backend: PluginCenterBackend,
    lifecycle: Arc<FakeLifecycle>,
    env: TestEnv,
    fixtures: StandardFixtures,
    events: Arc<Mutex<Vec<PluginCenterEvent>>>,
    _subscription: Subscription,
}

impl Harness {
    /// 打开已配置测试市场的主验收窗口，并在打开前准备已安装的 1.0.0 计算稿纸。
    async fn open_configured(cx: &mut AsyncApp) -> Result<Self, String> {
        let env = TestEnv::new("p16-acceptance-main");
        let fixtures = standard_fixtures();
        let lifecycle = Arc::new(FakeLifecycle::default());
        let backend = env.backend(
            fixtures.transport.clone(),
            fixtures.market.key_ring.clone(),
            lifecycle.clone(),
        );
        let cancel = runba_application::CancelToken::new();
        backend
            .refresh_catalog(&cancel, &mut |_, _| {})
            .map_err(|error| format!("准备阶段刷新目录失败：{error}"))?;
        let prepared = backend
            .prepare_market_install("runba.calculator", "1.0.0", &cancel, &mut |_, _| {})
            .map_err(|error| format!("准备阶段预检失败：{error}"))?;
        let approval = InstallApproval {
            approved_permissions: prepared.report.required_approval.clone(),
        };
        backend
            .confirm_preflight(
                &prepared.report.preflight_id,
                &approval,
                &cancel,
                &mut |_, _| {},
            )
            .map_err(|error| format!("准备阶段安装失败：{error}"))?;
        let initial = backend.initial_data();
        let view = cx.update(|app| {
            app.new(|cx| {
                PluginCenterView::new(
                    backend.clone(),
                    initial,
                    PluginCenterViewOptions {
                        theme: CenterTheme::default(),
                        auto_refresh: false,
                    },
                    cx,
                )
            })
        });
        let events: Arc<Mutex<Vec<PluginCenterEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_for_sub = events.clone();
        let subscription = cx.update(|app| {
            app.subscribe(&view, move |_view, event: &PluginCenterEvent, _cx| {
                events_for_sub
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(event.clone());
            })
        });
        let bounds = Bounds::new(point(px(48.0), px(32.0)), size(px(1120.0), px(760.0)));
        let window = open_plugin_center_window(cx, view.clone(), bounds, true, false, true).await?;
        Ok(Self {
            view,
            window,
            backend,
            lifecycle,
            env,
            fixtures,
            events,
            _subscription: subscription,
        })
    }

    /// 打开正式未配置市场窗口，用于验证明确提示与本地导入可用。
    async fn open_unconfigured(cx: &mut AsyncApp) -> Result<Self, String> {
        let env = TestEnv::new("p16-acceptance-unconfigured");
        let fixtures = standard_fixtures();
        let lifecycle = Arc::new(FakeLifecycle::default());
        let backend = env.unconfigured_backend(lifecycle.clone());
        let initial = backend.initial_data();
        let view = cx.update(|app| {
            app.new(|cx| {
                PluginCenterView::new(
                    backend.clone(),
                    initial,
                    PluginCenterViewOptions {
                        theme: CenterTheme::default(),
                        auto_refresh: false,
                    },
                    cx,
                )
            })
        });
        let events: Arc<Mutex<Vec<PluginCenterEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_for_sub = events.clone();
        let subscription = cx.update(|app| {
            app.subscribe(&view, move |_view, event: &PluginCenterEvent, _cx| {
                events_for_sub
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(event.clone());
            })
        });
        let bounds = Bounds::new(point(px(48.0), px(32.0)), size(px(1120.0), px(760.0)));
        let window = open_plugin_center_window(cx, view.clone(), bounds, true, false, true).await?;
        Ok(Self {
            view,
            window,
            backend,
            lifecycle,
            env,
            fixtures,
            events,
            _subscription: subscription,
        })
    }

    /// 读取事件数量，用于断言“立即使用”等事件按顺序发出。
    fn events_len(&self) -> usize {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// 读取指定索引之后的事件副本。
    fn events_since(&self, index: usize) -> Vec<PluginCenterEvent> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .skip(index)
            .cloned()
            .collect()
    }
}

/// 在窗口更新闭包中操作窗口（不经过视图更新）。
fn with_window<R>(
    cx: &mut AsyncApp,
    window: WindowHandle<PluginCenterView>,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Result<R, String> {
    cx.update(|app| app.update_window(window.into(), |_, window, cx| f(window, cx)))
        .map_err(|error| format!("窗口更新失败：{error}"))
}

/// 在视图更新闭包中调用公开视图方法。
fn with_view<R>(
    cx: &mut AsyncApp,
    window: WindowHandle<PluginCenterView>,
    f: impl FnOnce(&mut PluginCenterView, &mut Window, &mut gpui_kit::Context<PluginCenterView>) -> R,
) -> Result<R, String> {
    cx.update(|app| window.update(app, |view, window, cx| f(view, window, cx)))
        .map_err(|error| format!("视图更新失败：{error}"))
}

/// 等待若干帧，让 GPUI 处理通知、后台轮询与重绘。
async fn pump(cx: &mut AsyncApp, ticks: usize) {
    for _ in 0..ticks {
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 读取当前视图状态快照。
fn snapshot(cx: &mut AsyncApp, harness: &Harness) -> PluginCenterState {
    cx.update(|app| harness.view.read(app).state().clone())
}

/// 轮询等待视图状态满足条件；超时返回 false 并保留最后一次状态供断言输出。
async fn wait_state(
    cx: &mut AsyncApp,
    harness: &Harness,
    timeout_ms: u64,
    mut predicate: impl FnMut(&PluginCenterState) -> bool,
) -> bool {
    let start = Instant::now();
    loop {
        let state = snapshot(cx, harness);
        if predicate(&state) {
            return true;
        }
        if start.elapsed() >= Duration::from_millis(timeout_ms) {
            return false;
        }
        pump(cx, 2).await;
    }
}

/// 等待指定插件（或任意插件）的确认弹层出现，并确保渲染帧已包含弹层。
async fn wait_confirmation(
    cx: &mut AsyncApp,
    harness: &Harness,
    plugin_id: Option<&str>,
    timeout_ms: u64,
) -> bool {
    let expected = plugin_id.map(str::to_owned);
    let ok = wait_state(cx, harness, timeout_ms, |state| {
        state.confirmation.as_ref().is_some_and(|confirmation| {
            expected
                .as_deref()
                .is_none_or(|id| confirmation.report.manifest.id.as_str() == id)
        })
    })
    .await;
    if ok {
        pump(cx, 4).await;
    }
    ok
}

/// 等待下载目录清空，吸收后台丢弃预检后的短暂文件删除延迟。
async fn wait_downloads_empty(cx: &mut AsyncApp, env: &TestEnv, timeout_ms: u64) -> bool {
    let start = Instant::now();
    loop {
        let count = fs::read_dir(env.downloads_dir())
            .map(|entries| entries.flatten().count())
            .unwrap_or(0);
        if count == 0 {
            return true;
        }
        if start.elapsed() >= Duration::from_millis(timeout_ms) {
            return false;
        }
        pump(cx, 2).await;
    }
}

/// 读取窗口当前视口逻辑尺寸，用于按真实窗口计算点击坐标。
fn viewport(cx: &mut AsyncApp, harness: &Harness) -> Result<(f32, f32), String> {
    with_window(cx, harness.window, |window, _| {
        let viewport = window.viewport_size();
        (viewport.width.as_f32(), viewport.height.as_f32())
    })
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
    pump(cx, 2).await;
    Ok(())
}

/// 列表状态条是否可见及高度；验收点击坐标与渲染布局共用这一判定。
fn status_bar_height(state: &PluginCenterState) -> f32 {
    let visible = !state.market.configured
        || state.market.offline
        || state.market.refresh_error.is_some()
        || state.market.cache_error.is_some()
        || state
            .job
            .as_ref()
            .is_some_and(|job| job.kind == JobKind::Refresh);
    if visible { 64.0 } else { 0.0 }
}

/// 计算当前可见列表第 index 行的中心点。
fn list_row_point(w: f32, state: &PluginCenterState, index: usize) -> (f32, f32) {
    let top = TOPBAR_HEIGHT + LIST_HEAD_HEIGHT + status_bar_height(state);
    let x = NAV_WIDTH + LIST_WIDTH / 2.0;
    let y = top + index as f32 * LIST_ROW_HEIGHT + LIST_ROW_HEIGHT / 2.0;
    let _ = w;
    (x, y)
}

/// 按插件 ID 找到当前可见列表行中心；不存在返回 None。
fn row_point_for(
    cx: &mut AsyncApp,
    harness: &Harness,
    plugin_id: &str,
    w: f32,
) -> Option<(f32, f32)> {
    let state = snapshot(cx, harness);
    let index = cx.update(|app| {
        harness
            .view
            .read(app)
            .controller()
            .visible_entries()
            .iter()
            .position(|entry| entry.id == plugin_id)
    })?;
    Some(list_row_point(w, &state, index))
}

/// 导航页签点击点：发现/已安装/可更新分别对应 0/1/2。
fn nav_tab_point(index: usize) -> (f32, f32) {
    (
        NAV_WIDTH / 2.0,
        TOPBAR_HEIGHT + 12.0 + index as f32 * 35.0 + 16.5,
    )
}

/// 确认弹层按钮中心：confirm=false 返回取消，true 返回确认。
fn modal_button_point(w: f32, h: f32, confirm: bool) -> (f32, f32) {
    let left = (w - MODAL_WIDTH) / 2.0;
    let top = (h - MODAL_HEIGHT) / 2.0;
    // 与 build_modal 的 72 高 footer 居中按钮保持一致：y = card_top + 560 - 36。
    let button_y = top + MODAL_HEIGHT - 36.0;
    let x = if confirm {
        left + MODAL_WIDTH - 20.0 - 59.0
    } else {
        left + MODAL_WIDTH - 20.0 - 118.0 - 8.0 - 42.0
    };
    (x, button_y)
}

/// 清除数据二次确认弹层按钮中心：confirm=false 返回取消，true 返回确认。
fn clear_data_modal_button_point(w: f32, h: f32, confirm: bool) -> (f32, f32) {
    let left = (w - CLEAR_DATA_MODAL_WIDTH) / 2.0;
    let top = (h - CLEAR_DATA_MODAL_HEIGHT) / 2.0;
    let button_y = top + CLEAR_DATA_MODAL_HEIGHT - 32.0;
    let x = if confirm {
        left + CLEAR_DATA_MODAL_WIDTH - 20.0 - 66.0
    } else {
        left + CLEAR_DATA_MODAL_WIDTH - 20.0 - 132.0 - 8.0 - 44.0
    };
    (x, button_y)
}

/// 右下角提示浮层动作按钮中心（“立即使用”）。
fn toast_action_point(w: f32, h: f32) -> (f32, f32) {
    (w - 63.0, h - 63.0)
}

/// 详情主按钮中心。
fn primary_point() -> (f32, f32) {
    (
        NAV_WIDTH + LIST_WIDTH + DETAIL_PAD + 55.0,
        DETAIL_ACTIONS_TOP + ACTION_BUTTON_HEIGHT / 2.0,
    )
}

/// 详情右侧“卸载”按钮中心。
fn uninstall_point(w: f32) -> (f32, f32) {
    (
        w - DETAIL_PAD - 18.5,
        DETAIL_ACTIONS_TOP + ACTION_BUTTON_HEIGHT / 2.0,
    )
}

/// 详情右侧“禁用”按钮中心。
fn disable_point(w: f32) -> (f32, f32) {
    (
        w - DETAIL_PAD - 37.0 - 8.0 - 18.5,
        DETAIL_ACTIONS_TOP + ACTION_BUTTON_HEIGHT / 2.0,
    )
}

/// 详情右侧“清除数据”按钮中心：卸载按钮宽约 37、间距 8、清除按钮半宽 29。
fn clear_data_point(w: f32) -> (f32, f32) {
    (
        w - DETAIL_PAD - 37.0 - 8.0 - 29.0,
        DETAIL_ACTIONS_TOP + ACTION_BUTTON_HEIGHT / 2.0,
    )
}

/// 详情任务进度卡“取消”链接中心。
fn job_cancel_point(w: f32, _h: f32) -> (f32, f32) {
    (
        w - DETAIL_PAD - 11.0 - 10.5,
        TOPBAR_HEIGHT + 22.0 + 112.0 + 18.0 + ACTION_BUTTON_HEIGHT + 18.0 + 17.5,
    )
}

/// 列表状态条“重试”按钮中心。
fn status_retry_point() -> (f32, f32) {
    (
        NAV_WIDTH + LIST_WIDTH - 10.0 - 10.0 - 17.0,
        TOPBAR_HEIGHT + LIST_HEAD_HEIGHT + 6.0 + 27.0,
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
        sha256: support::sha256_bytes(&bytes),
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

/// 记录一条检查结果。
fn record(checks: &mut Vec<Check>, name: &str, condition: bool, detail: impl Into<String>) {
    if condition {
        checks.push(Check::pass(name, detail));
    } else {
        checks.push(Check::fail(name, detail));
    }
}

/// 把截图追加到报告列表。
fn push_shot(shots: &mut Vec<ScreenshotInfo>, info: Option<ScreenshotInfo>) {
    if let Some(info) = info {
        shots.push(info);
    }
}

/// 计算当前可见列表数量。
fn visible_count(cx: &mut AsyncApp, harness: &Harness) -> usize {
    cx.update(|app| harness.view.read(app).controller().visible_entries().len())
}

/// 在隔离后台真实执行全流程验收，返回检查项与截图清单。
async fn run_all(
    cx: &mut AsyncApp,
    args: &Args,
) -> Result<(Vec<Check>, Vec<ScreenshotInfo>), String> {
    let mut checks = Vec::new();
    let mut shots = Vec::new();

    // -----------------------------------------------------------------
    // 1. 已配置市场主窗口：初始签名目录、更新提示、亮暗主题截图与窗口缩放
    // -----------------------------------------------------------------
    let main = Harness::open_configured(cx).await?;
    pump(cx, 4).await;
    let (w, h) = viewport(cx, &main)?;
    let options = plugin_center_window_options(
        Bounds::new(point(px(0.0), px(0.0)), size(px(w), px(h))),
        true,
        false,
        true,
    );
    let initial_state = snapshot(cx, &main);
    let counts = cx.update(|app| main.view.read(app).controller().nav_counts());
    let entries = cx.update(|app| main.view.read(app).controller().visible_entries());
    record(
        &mut checks,
        "configured_catalog_and_update_visible",
        initial_state.market.configured
            && initial_state.market.sequence == Some(20)
            && !initial_state.market.offline
            && initial_state.catalog.is_some()
            && entries.len() == 3
            && counts.installed == 1
            && counts.updates == 1
            && initial_state.selected_id.as_deref() == Some("com.example.json"),
        format!(
            "sequence={:?} entries={} installed={} updates={} selected={:?}",
            initial_state.market.sequence,
            entries.len(),
            counts.installed,
            counts.updates,
            initial_state.selected_id
        ),
    );
    record(
        &mut checks,
        "independent_window_is_resizable_normal_window",
        options.is_resizable
            && options.is_movable
            && options.is_minimizable
            && options.window_min_size.is_some()
            && matches!(options.kind, gpui_kit::WindowKind::Normal)
            && w > 800.0
            && h > 500.0,
        format!(
            "kind={:?} resizable={} viewport={:.0}x{:.0}",
            options.kind, options.is_resizable, w, h
        ),
    );
    // 真实窗口缩放：内容区宽度随原生窗口变化，再恢复默认尺寸继续截图/操作。
    with_window(cx, main.window, |window, _| {
        window.resize(size(px(980.0), px(680.0)));
    })?;
    pump(cx, 6).await;
    let (resized_w, resized_h) = viewport(cx, &main)?;
    with_window(cx, main.window, |window, _| {
        window.resize(size(px(1120.0), px(760.0)));
    })?;
    pump(cx, 6).await;
    let (w, h) = viewport(cx, &main)?;
    record(
        &mut checks,
        "real_window_resize_changes_viewport",
        (resized_w - w).abs() > 20.0 || (resized_h - h).abs() > 20.0,
        format!("resized={resized_w:.0}x{resized_h:.0} restored={w:.0}x{h:.0}"),
    );
    push_shot(
        &mut shots,
        capture_if(cx, args, &main, "dark-discover.png", "dark", "discover").await?,
    );
    with_view(cx, main.window, |view, _, cx| {
        view.set_theme(runba_launcher_view::theme::ThemeKind::Light, cx)
    })?;
    push_shot(
        &mut shots,
        capture_if(cx, args, &main, "light-discover.png", "light", "discover").await?,
    );
    with_view(cx, main.window, |view, _, cx| {
        view.set_theme(runba_launcher_view::theme::ThemeKind::Dark, cx)
    })?;
    pump(cx, 3).await;

    // -----------------------------------------------------------------
    // 2. 真实键盘搜索、Esc 清空与列表/详情联动
    // -----------------------------------------------------------------
    type_text(cx, &main, "json").await?;
    pump(cx, 2).await;
    let search_state = snapshot(cx, &main);
    let search_count = visible_count(cx, &main);
    record(
        &mut checks,
        "keyboard_search_filters_list_and_selection",
        search_state.query == "json"
            && search_count == 1
            && search_state.selected_id.as_deref() == Some("com.example.json"),
        format!(
            "query={:?} visible={} selected={:?}",
            search_state.query, search_count, search_state.selected_id
        ),
    );
    push_shot(
        &mut shots,
        capture_if(
            cx,
            args,
            &main,
            "dark-search-json.png",
            "dark",
            "search-json",
        )
        .await?,
    );
    dispatch_key(cx, &main, "escape", None, false, false, false).await?;
    pump(cx, 2).await;
    let after_escape = snapshot(cx, &main);
    record(
        &mut checks,
        "escape_clears_search_and_restores_catalog_list",
        after_escape.query.is_empty() && visible_count(cx, &main) == 3,
        format!(
            "query={:?} visible={}",
            after_escape.query,
            visible_count(cx, &main)
        ),
    );

    // 点击“已安装”页签：真实鼠标坐标，验证详情切到已装计算稿纸并可更新。
    let (tab_x, tab_y) = nav_tab_point(1);
    click_at(cx, &main, tab_x, tab_y).await?;
    pump(cx, 2).await;
    let installed_state = snapshot(cx, &main);
    let installed_entries = cx.update(|app| main.view.read(app).controller().visible_entries());
    record(
        &mut checks,
        "mouse_click_installed_tab_shows_update_state",
        installed_state.tab == CenterTab::Installed
            && installed_entries.len() == 1
            && installed_entries[0].id == "runba.calculator"
            && installed_entries[0].status == InstallStatus::UpdateAvailable
            && installed_entries[0].update_version.as_deref() == Some("1.1.0"),
        format!(
            "tab={:?} installed={} selected={:?} status={:?}",
            installed_state.tab,
            installed_entries.len(),
            installed_state.selected_id,
            installed_entries.first().map(|entry| entry.status)
        ),
    );
    let (discover_x, discover_y) = nav_tab_point(0);
    click_at(cx, &main, discover_x, discover_y).await?;
    pump(cx, 2).await;

    // -----------------------------------------------------------------
    // 3. 市场安装：真实下载/预检→权限确认弹层→确认→立即使用事件
    // -----------------------------------------------------------------
    let (row_x, row_y) =
        row_point_for(cx, &main, "com.example.json", w).ok_or("找不到 JSON 编辑器列表行")?;
    click_at(cx, &main, row_x, row_y).await?;
    pump(cx, 2).await;
    let (primary_x, primary_y) = primary_point();
    click_at(cx, &main, primary_x, primary_y).await?;
    let modal_ready = wait_confirmation(cx, &main, Some("com.example.json"), 6000).await;
    let confirm_state = snapshot(cx, &main);
    let pending_downloads = fs::read_dir(main.env.downloads_dir())
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    record(
        &mut checks,
        "market_install_preflight_opens_real_confirmation",
        modal_ready
            && confirm_state
                .confirmation
                .as_ref()
                .is_some_and(|confirmation| {
                    !confirmation.local
                        && confirmation.report.source.kind
                            == runba_plugin_manager::SourceKind::Market
                        && confirmation
                            .report
                            .permission_diff
                            .added
                            .contains(&"storage".to_owned())
                        && confirmation
                            .report
                            .permission_diff
                            .added
                            .contains(&"files.open".to_owned())
                })
            && pending_downloads == 1,
        format!(
            "confirmation={} downloads={} mode={:?}",
            confirm_state.confirmation.is_some(),
            pending_downloads,
            confirm_state.confirmation.as_ref().map(|c| c.mode)
        ),
    );
    push_shot(
        &mut shots,
        capture_if(
            cx,
            args,
            &main,
            "dark-confirm-install.png",
            "dark",
            "confirm-install",
        )
        .await?,
    );
    let (confirm_x, confirm_y) = modal_button_point(w, h, true);
    let before_use_events = main.events_len();
    click_at(cx, &main, confirm_x, confirm_y).await?;
    let installed_ready = wait_state(cx, &main, 6000, |state| {
        state.confirmation.is_none()
            && state.installed.iter().any(|details| {
                details.summary.id == "com.example.json" && details.summary.version == "1.0.0"
            })
            && state.job.is_none()
    })
    .await;
    pump(cx, 4).await;
    let installed_state = snapshot(cx, &main);
    let downloads_after_confirm = fs::read_dir(main.env.downloads_dir())
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    let notice_action_ok = installed_state.notice.as_ref().is_some_and(|notice| {
        matches!(
            &notice.action,
            Some(runba_plugin_center::NoticeAction::UsePlugin { plugin_id })
                if plugin_id == "com.example.json"
        )
    });
    let installed_details = main
        .backend
        .manager()
        .get_plugin("com.example.json")
        .map(|details| details.summary.clone())
        .ok();
    record(
        &mut checks,
        "market_install_confirms_and_offers_immediate_use",
        installed_ready
            && notice_action_ok
            && downloads_after_confirm == 0
            && installed_details.as_ref().is_some_and(|summary| {
                summary.state == PluginState::Active
                    && summary.source.kind == runba_plugin_manager::SourceKind::Market
            }),
        format!(
            "installed={} downloads={} notice_action={} state={:?}",
            installed_ready,
            downloads_after_confirm,
            notice_action_ok,
            installed_details.as_ref().map(|summary| summary.state)
        ),
    );
    let (toast_x, toast_y) = toast_action_point(w, h);
    click_at(cx, &main, toast_x, toast_y).await?;
    pump(cx, 2).await;
    let use_event =
        main.events_since(before_use_events)
            .into_iter()
            .find_map(|event| match event {
                PluginCenterEvent::UsePlugin { plugin_id, version }
                    if plugin_id == "com.example.json" && version == "1.0.0" =>
                {
                    Some((plugin_id, version))
                }
                _ => None,
            });
    record(
        &mut checks,
        "toast_immediate_use_emits_plugin_event",
        use_event.is_some(),
        format!("use_event={use_event:?}"),
    );

    // -----------------------------------------------------------------
    // 4. 更新权限确认与取消：取消不写入新版本，临时包清理
    // -----------------------------------------------------------------
    let (row_x, row_y) =
        row_point_for(cx, &main, "runba.calculator", w).ok_or("找不到计算稿纸列表行")?;
    click_at(cx, &main, row_x, row_y).await?;
    pump(cx, 2).await;
    click_at(cx, &main, primary_x, primary_y).await?;
    let update_modal = wait_confirmation(cx, &main, Some("runba.calculator"), 6000).await;
    let update_state = snapshot(cx, &main);
    record(
        &mut checks,
        "update_confirmation_shows_permission_diff",
        update_modal
            && update_state
                .confirmation
                .as_ref()
                .is_some_and(|confirmation| {
                    confirmation.mode == runba_plugin_center::InstallMode::Update
                        && confirmation
                            .report
                            .permission_diff
                            .added
                            .contains(&"clipboard.write".to_owned())
                        && confirmation
                            .report
                            .permission_diff
                            .unchanged
                            .contains(&"storage".to_owned())
                }),
        format!(
            "modal={} mode={:?}",
            update_modal,
            update_state.confirmation.as_ref().map(|c| c.mode)
        ),
    );
    push_shot(
        &mut shots,
        capture_if(
            cx,
            args,
            &main,
            "dark-confirm-update.png",
            "dark",
            "confirm-update",
        )
        .await?,
    );
    pump(cx, 3).await;
    let selected_before_modal_click = snapshot(cx, &main).selected_id.clone();
    if let Some((json_row_x, json_row_y)) = row_point_for(cx, &main, "com.example.json", w) {
        click_at(cx, &main, json_row_x, json_row_y).await?;
    }
    let after_modal_click = snapshot(cx, &main);
    let update_modal_click_blocked = after_modal_click.confirmation.is_some()
        && after_modal_click.selected_id == selected_before_modal_click;
    record(
        &mut checks,
        "install_confirmation_blocks_underlying_click",
        update_modal_click_blocked,
        format!(
            "modal={} selected={:?}",
            after_modal_click.confirmation.is_some(),
            after_modal_click.selected_id
        ),
    );
    let (cancel_x, cancel_y) = modal_button_point(w, h, false);
    click_at(cx, &main, cancel_x, cancel_y).await?;
    pump(cx, 4).await;
    let downloads_cleared = wait_downloads_empty(cx, &main.env, 3000).await;
    let cancelled_state = snapshot(cx, &main);
    let downloads_after_cancel = fs::read_dir(main.env.downloads_dir())
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    let calc_version = main
        .backend
        .manager()
        .get_plugin("runba.calculator")
        .map(|details| details.summary.version)
        .ok();
    record(
        &mut checks,
        "cancel_confirmation_keeps_old_version_and_cleans_temp",
        cancelled_state.confirmation.is_none()
            && calc_version.as_deref() == Some("1.0.0")
            && downloads_cleared
            && downloads_after_cancel == 0
            && cancelled_state
                .notice
                .as_ref()
                .is_some_and(|notice| notice.title == "已取消安装"),
        format!(
            "confirmation={} calc={calc_version:?} downloads={} notice={:?}",
            cancelled_state.confirmation.is_some(),
            downloads_after_cancel,
            cancelled_state
                .notice
                .as_ref()
                .map(|notice| notice.title.clone())
        ),
    );

    // -----------------------------------------------------------------
    // 5. 下载进度与取消：慢速本地站点下载中取消，临时文件清理且无半安装版本
    // -----------------------------------------------------------------
    main.fixtures.transport.set_chunk_delay_ms(100);
    let (slow_x, slow_y) =
        row_point_for(cx, &main, "com.example.slow", w).ok_or("找不到慢速插件列表行")?;
    click_at(cx, &main, slow_x, slow_y).await?;
    pump(cx, 2).await;
    click_at(cx, &main, primary_x, primary_y).await?;
    let saw_progress = wait_state(cx, &main, 4000, |state| {
        state.job.as_ref().is_some_and(|job| {
            job.kind == JobKind::InstallPrepare && job.progress > 5.0 && job.progress < 68.0
        })
    })
    .await;
    let progress_snapshot = snapshot(cx, &main).job.clone();
    push_shot(
        &mut shots,
        capture_if(
            cx,
            args,
            &main,
            "dark-downloading.png",
            "dark",
            "download-progress",
        )
        .await?,
    );
    let (job_cancel_x, job_cancel_y) = job_cancel_point(w, h);
    click_at(cx, &main, job_cancel_x, job_cancel_y).await?;
    let job_finished = wait_state(cx, &main, 5000, |state| state.job.is_none()).await;
    pump(cx, 4).await;
    let downloads_cleared_after_job = wait_downloads_empty(cx, &main.env, 3000).await;
    main.fixtures.transport.set_chunk_delay_ms(0);
    let after_download_cancel = snapshot(cx, &main);
    let slow_installed = main
        .backend
        .manager()
        .get_plugin("com.example.slow")
        .is_ok();
    let downloads_after_job_cancel = fs::read_dir(main.env.downloads_dir())
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    record(
        &mut checks,
        "cancel_download_during_progress_cleans_temp",
        saw_progress
            && job_finished
            && !slow_installed
            && downloads_cleared_after_job
            && downloads_after_job_cancel == 0
            && after_download_cancel
                .notice
                .as_ref()
                .is_some_and(|notice| notice.title == "已取消"),
        format!(
            "progress={:?} finished={} installed={} downloads={} notice={:?}",
            progress_snapshot.as_ref().map(|job| job.percent()),
            job_finished,
            slow_installed,
            downloads_after_job_cancel,
            after_download_cancel
                .notice
                .as_ref()
                .map(|notice| notice.title.clone())
        ),
    );

    // -----------------------------------------------------------------
    // 6. 断网缓存、重试推进序号、坏签名拒绝与防回退
    // -----------------------------------------------------------------
    pump(cx, 4).await;
    main.fixtures.transport.set_online(false);
    let refresh_point = (w - 66.0, 29.0);
    click_at(cx, &main, refresh_point.0, refresh_point.1).await?;
    pump(cx, 3).await;
    let offline = wait_state(cx, &main, 4000, |state| {
        state.market.offline && state.job.is_none()
    })
    .await;
    let offline_state = snapshot(cx, &main);
    let offline_entries = visible_count(cx, &main);
    record(
        &mut checks,
        "offline_refresh_keeps_cached_catalog",
        offline
            && offline_state.market.sequence == Some(20)
            && offline_state.catalog.is_some()
            && offline_entries == 3
            && offline_state.market.refresh_error.is_some(),
        format!(
            "offline={} sequence={:?} entries={} error={:?}",
            offline,
            offline_state.market.sequence,
            offline_entries,
            offline_state.market.refresh_error
        ),
    );
    push_shot(
        &mut shots,
        capture_if(cx, args, &main, "dark-offline.png", "dark", "offline-cache").await?,
    );
    // 恢复在线并发布 seq=21，点击状态条重试。
    main.fixtures.transport.set_online(true);
    publish_standard_catalog(&main.fixtures, 21, true);
    pump(cx, 4).await;
    let (retry_x, retry_y) = status_retry_point();
    click_at(cx, &main, retry_x, retry_y).await?;
    let retried = wait_state(cx, &main, 5000, |state| {
        state.job.is_none() && state.market.sequence == Some(21) && !state.market.offline
    })
    .await;
    pump(cx, 4).await;
    let cache_state: serde_json::Value = fs::read(main.env.cache_dir().join("state.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    record(
        &mut checks,
        "retry_after_offline_advances_verified_sequence",
        retried && cache_state["lastSequence"].as_u64() == Some(21),
        format!(
            "retried={} sequence={:?} cache_seq={:?}",
            retried,
            snapshot(cx, &main).market.sequence,
            cache_state["lastSequence"]
        ),
    );
    // 坏签名：签发 seq=22 后篡改目录字节，验证旧目录与缓存均保留。
    let (mut tampered22, _sig22) = publish_standard_catalog(&main.fixtures, 22, true);
    tampered22[8] ^= 0x01;
    main.fixtures
        .site
        .set_asset("/catalog.json", 200, "application/json", tampered22);
    pump(cx, 4).await;
    click_at(cx, &main, refresh_point.0, refresh_point.1).await?;
    pump(cx, 3).await;
    let bad_sig = wait_state(cx, &main, 4000, |state| {
        state.job.is_none() && state.market.refresh_error.is_some()
    })
    .await;
    let after_bad_sig = snapshot(cx, &main);
    let cache_after_bad_sig: serde_json::Value = fs::read(main.env.cache_dir().join("state.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    record(
        &mut checks,
        "bad_signature_rejected_and_old_catalog_retained",
        bad_sig
            && after_bad_sig.market.sequence == Some(21)
            && after_bad_sig.catalog.is_some()
            && after_bad_sig.market.refresh_error.is_some()
            && cache_after_bad_sig["lastSequence"].as_u64() == Some(21),
        format!(
            "bad_sig={} sequence={:?} cache_seq={:?} error={:?}",
            bad_sig,
            after_bad_sig.market.sequence,
            cache_after_bad_sig["lastSequence"],
            after_bad_sig.market.refresh_error
        ),
    );
    push_shot(
        &mut shots,
        capture_if(
            cx,
            args,
            &main,
            "dark-verify-failed.png",
            "dark",
            "verify-failed",
        )
        .await?,
    );
    // 恢复有效 seq=22 并通过状态条重试清除错误。
    publish_standard_catalog(&main.fixtures, 22, true);
    pump(cx, 4).await;
    let (retry_x, retry_y) = status_retry_point();
    click_at(cx, &main, retry_x, retry_y).await?;
    let recovered = wait_state(cx, &main, 5000, |state| {
        state.job.is_none()
            && state.market.sequence == Some(22)
            && state.market.refresh_error.is_none()
    })
    .await;
    // 防回退：再发布旧 seq=21，刷新必须拒绝并保留 seq=22。
    publish_standard_catalog(&main.fixtures, 21, true);
    pump(cx, 4).await;
    click_at(cx, &main, refresh_point.0, refresh_point.1).await?;
    pump(cx, 3).await;
    let rollback_rejected = wait_state(cx, &main, 4000, |state| {
        state.job.is_none() && state.market.refresh_error.is_some()
    })
    .await;
    let after_rollback = snapshot(cx, &main);
    record(
        &mut checks,
        "directory_rollback_rejected_and_sequence_preserved",
        recovered
            && rollback_rejected
            && after_rollback.market.sequence == Some(22)
            && after_rollback.catalog.is_some(),
        format!(
            "recovered={recovered} rollback_rejected={rollback_rejected} sequence={:?} error={:?}",
            after_rollback.market.sequence, after_rollback.market.refresh_error
        ),
    );
    // 恢复 seq=23 并清掉错误提示，后续操作在正常状态下进行。
    publish_standard_catalog(&main.fixtures, 23, true);
    pump(cx, 4).await;
    let (retry_x, retry_y) = status_retry_point();
    click_at(cx, &main, retry_x, retry_y).await?;
    let _ = wait_state(cx, &main, 5000, |state| {
        state.job.is_none()
            && state.market.sequence == Some(23)
            && state.market.refresh_error.is_none()
    })
    .await;

    // -----------------------------------------------------------------
    // 7. 更新健康失败自动回滚旧版本与旧数据，详情保留修复/失败原因
    // -----------------------------------------------------------------
    let data_dir = main
        .backend
        .manager()
        .ensure_plugin_data_dir("runba.calculator")
        .map_err(|error| format!("准备插件数据目录失败：{error}"))?;
    fs::write(data_dir.join("acceptance.txt"), b"keep-old-version-data")
        .map_err(|error| format!("写入旧数据失败：{error}"))?;
    main.lifecycle
        .set_fail_health("1.1.0", Some("验收注入：新版本健康检查失败"));
    let (tab_x, tab_y) = nav_tab_point(1);
    click_at(cx, &main, tab_x, tab_y).await?;
    pump(cx, 2).await;
    let (calc_x, calc_y) =
        row_point_for(cx, &main, "runba.calculator", w).ok_or("找不到已安装计算稿纸行")?;
    click_at(cx, &main, calc_x, calc_y).await?;
    pump(cx, 2).await;
    click_at(cx, &main, primary_x, primary_y).await?;
    let _ = wait_confirmation(cx, &main, Some("runba.calculator"), 6000).await;
    let (confirm_x, confirm_y) = modal_button_point(w, h, true);
    click_at(cx, &main, confirm_x, confirm_y).await?;
    let rollback_done = wait_state(cx, &main, 6000, |state| {
        state.job.is_none()
            && state.confirmation.is_none()
            && state
                .notice
                .as_ref()
                .is_some_and(|notice| notice.kind == runba_plugin_center::NoticeKind::Error)
    })
    .await;
    pump(cx, 4).await;
    let rollback_state = snapshot(cx, &main);
    let calc_details = main
        .backend
        .manager()
        .get_plugin("runba.calculator")
        .map(|details| details.summary.clone())
        .ok();
    let old_data_ok = fs::read(data_dir.join("acceptance.txt"))
        .map(|bytes| bytes == b"keep-old-version-data")
        .unwrap_or(false);
    record(
        &mut checks,
        "failed_update_rolls_back_old_version_and_preserves_data",
        rollback_done
            && calc_details.as_ref().is_some_and(|summary| {
                summary.version == "1.0.0"
                    && summary.state == PluginState::Active
                    && summary.last_failure.is_some()
            })
            && old_data_ok
            && rollback_state.notice.as_ref().is_some_and(|notice| {
                notice.title.contains("已保留旧版本")
                    && notice.message.contains("已恢复旧版本 v1.0.0")
            }),
        format!(
            "done={} version={:?} data_ok={} notice={:?}",
            rollback_done,
            calc_details.as_ref().map(|summary| summary.version.clone()),
            old_data_ok,
            rollback_state
                .notice
                .as_ref()
                .map(|notice| notice.title.clone())
        ),
    );
    push_shot(
        &mut shots,
        capture_if(
            cx,
            args,
            &main,
            "dark-update-rollback.png",
            "dark",
            "update-rollback",
        )
        .await?,
    );
    main.lifecycle.set_fail_health("1.1.0", None);

    // -----------------------------------------------------------------
    // 8. 禁用、清除数据、启用、卸载保留数据，以及全新安装失败后的修复
    // -----------------------------------------------------------------
    let (json_x, json_y) =
        row_point_for(cx, &main, "com.example.json", w).ok_or("找不到已安装 JSON 行")?;
    click_at(cx, &main, json_x, json_y).await?;
    pump(cx, 2).await;
    let json_data_dir = main
        .backend
        .manager()
        .ensure_plugin_data_dir("com.example.json")
        .map_err(|error| format!("准备 JSON 数据目录失败：{error}"))?;
    fs::write(json_data_dir.join("state.json"), b"{\"keep\":true}").ok();
    let (disable_x, disable_y) = disable_point(w);
    click_at(cx, &main, disable_x, disable_y).await?;
    let disabled = wait_state(cx, &main, 4000, |state| {
        state.job.is_none()
            && state.installed.iter().any(|details| {
                details.summary.id == "com.example.json"
                    && details.summary.state == PluginState::Disabled
            })
    })
    .await;
    pump(cx, 4).await;
    push_shot(
        &mut shots,
        capture_if(
            cx,
            args,
            &main,
            "dark-disabled.png",
            "dark",
            "disabled-actions",
        )
        .await?,
    );
    let (clear_x, clear_y) = clear_data_point(w);
    click_at(cx, &main, clear_x, clear_y).await?;
    let clear_confirm_open = wait_state(cx, &main, 4000, |state| {
        state.clear_data_confirmation.is_some()
    })
    .await;
    pump(cx, 4).await;
    let data_state_file = json_data_dir.join("state.json");
    let data_before_cancel = fs::read(&data_state_file).ok();
    let calc_marker_before = fs::read(data_dir.join("acceptance.txt")).ok();
    // 控制器层约束：弹层打开期间程序化请求另一目标不得替换待确认对象。
    with_view(cx, main.window, |view, _, cx| {
        view.request_clear_data_confirmation("runba.calculator", cx);
    })?;
    // 界面层约束：点击遮罩下另一插件列表行不得穿透改变选中项或确认目标。
    let selected_before_click_through = snapshot(cx, &main).selected_id.clone();
    if let Some((calc_row_x, calc_row_y)) = row_point_for(cx, &main, "runba.calculator", w) {
        click_at(cx, &main, calc_row_x, calc_row_y).await?;
    }
    let after_click_through = snapshot(cx, &main);
    let click_through_blocked = after_click_through
        .clear_data_confirmation
        .as_ref()
        .is_some_and(|confirmation| confirmation.plugin_id == "com.example.json")
        && after_click_through.selected_id == selected_before_click_through;
    let (cancel_x, cancel_y) = clear_data_modal_button_point(w, h, false);
    click_at(cx, &main, cancel_x, cancel_y).await?;
    let clear_cancel_closed = wait_state(cx, &main, 4000, |state| {
        state.clear_data_confirmation.is_none() && state.job.is_none()
    })
    .await;
    pump(cx, 4).await;
    let data_after_cancel = fs::read(&data_state_file).ok();
    let cancel_lossless = clear_cancel_closed
        && json_data_dir.exists()
        && data_before_cancel.is_some()
        && data_after_cancel == data_before_cancel;
    let (clear_x, clear_y) = clear_data_point(w);
    click_at(cx, &main, clear_x, clear_y).await?;
    let clear_reopened = wait_state(cx, &main, 4000, |state| {
        state.clear_data_confirmation.is_some()
    })
    .await;
    pump(cx, 4).await;
    let (clear_confirm_x, clear_confirm_y) = clear_data_modal_button_point(w, h, true);
    click_at(cx, &main, clear_confirm_x, clear_confirm_y).await?;
    let cleared = wait_state(cx, &main, 4000, |state| {
        state.job.is_none() && !json_data_dir.exists()
    })
    .await;
    let calc_marker_after = fs::read(data_dir.join("acceptance.txt")).ok();
    let target_only_cleared = cleared
        && calc_marker_after == calc_marker_before
        && calc_marker_after.as_deref() == Some(b"keep-old-version-data".as_slice());
    record(
        &mut checks,
        "clear_data_confirmation_cancel_lossless_and_confirm_deletes",
        clear_confirm_open
            && click_through_blocked
            && cancel_lossless
            && clear_reopened
            && target_only_cleared,
        format!(
            "confirm_open={clear_confirm_open} click_through_blocked={click_through_blocked} cancel_closed={clear_cancel_closed} cancel_lossless={cancel_lossless} reopened={clear_reopened} cleared={cleared} target_only={target_only_cleared}"
        ),
    );
    // 启用：主按钮（处于 Disabled 时主按钮是“启用”）。
    click_at(cx, &main, primary_x, primary_y).await?;
    let enabled = wait_state(cx, &main, 4000, |state| {
        state.job.is_none()
            && state.installed.iter().any(|details| {
                details.summary.id == "com.example.json"
                    && details.summary.state == PluginState::Active
            })
    })
    .await;
    pump(cx, 4).await;
    let json_data_dir = main
        .backend
        .manager()
        .ensure_plugin_data_dir("com.example.json")
        .map_err(|error| format!("重建 JSON 数据目录失败：{error}"))?;
    fs::write(json_data_dir.join("state.json"), b"{\"keep\":true}").ok();
    let (uninstall_x, uninstall_y) = uninstall_point(w);
    click_at(cx, &main, uninstall_x, uninstall_y).await?;
    let uninstalled = wait_state(cx, &main, 4000, |state| {
        state.job.is_none()
            && !state
                .installed
                .iter()
                .any(|details| details.summary.id == "com.example.json")
    })
    .await;
    let retained_after_uninstall = snapshot(cx, &main)
        .retained
        .iter()
        .any(|retention| retention.info.plugin_id == "com.example.json");
    with_view(cx, main.window, |view, _, cx| {
        view.request_clear_data_confirmation("com.example.json", cx);
        view.confirm_clear_data_confirmation(cx);
    })?;
    let retained_cleared = wait_state(cx, &main, 4000, |state| {
        state.job.is_none()
            && !state
                .retained
                .iter()
                .any(|retention| retention.info.plugin_id == "com.example.json")
    })
    .await;
    record(
        &mut checks,
        "disable_clear_enable_uninstall_and_retained_data_cleanup",
        disabled
            && clear_confirm_open
            && cleared
            && enabled
            && uninstalled
            && retained_after_uninstall
            && retained_cleared,
        format!(
            "disabled={disabled} confirm_open={clear_confirm_open} cleared={cleared} enabled={enabled} uninstalled={uninstalled} retained={retained_after_uninstall} retained_cleared={retained_cleared}"
        ),
    );

    // 全新本地包健康失败：标记 Failed 保留修复入口；修复仍失败保持原状，恢复后修复 Active。
    let failed_path = main.env.write_fixture(
        "acceptance-failed.runba",
        &main.fixtures.local_failed_package,
    );
    main.lifecycle
        .set_fail_health("0.1.0", Some("验收注入：首次激活失败"));
    with_view(cx, main.window, |view, _, cx| {
        view.drop_paths(&[failed_path], cx);
    })?;
    let _ = wait_confirmation(cx, &main, Some("com.example.failed"), 4000).await;
    let (confirm_x, confirm_y) = modal_button_point(w, h, true);
    click_at(cx, &main, confirm_x, confirm_y).await?;
    let failed_installed = wait_state(cx, &main, 5000, |state| {
        state.job.is_none()
            && state.confirmation.is_none()
            && state.installed.iter().any(|details| {
                details.summary.id == "com.example.failed"
                    && details.summary.state == PluginState::Failed
            })
    })
    .await;
    pump(cx, 4).await;
    // 选中失败插件并点击“修复”（预计仍失败）。
    let (failed_row_x, failed_row_y) =
        row_point_for(cx, &main, "com.example.failed", w).unwrap_or((0.0, 0.0));
    click_at(cx, &main, failed_row_x, failed_row_y).await?;
    pump(cx, 3).await;
    click_at(cx, &main, primary_x, primary_y).await?;
    let repair_failed = wait_state(cx, &main, 4000, |state| {
        state.job.is_none()
            && state
                .notice
                .as_ref()
                .is_some_and(|notice| notice.title == "修复失败")
            && state.installed.iter().any(|details| {
                details.summary.id == "com.example.failed"
                    && details.summary.state == PluginState::Failed
            })
    })
    .await;
    pump(cx, 4).await;
    main.lifecycle.set_fail_health("0.1.0", None);
    click_at(cx, &main, primary_x, primary_y).await?;
    let repaired = wait_state(cx, &main, 4000, |state| {
        state.job.is_none()
            && state.installed.iter().any(|details| {
                details.summary.id == "com.example.failed"
                    && details.summary.state == PluginState::Active
            })
    })
    .await;
    pump(cx, 4).await;
    record(
        &mut checks,
        "failed_fresh_install_repair_entry_and_recovery",
        failed_installed && repair_failed && repaired,
        format!(
            "failed_installed={failed_installed} repair_failed={repair_failed} repaired={repaired}"
        ),
    );

    // -----------------------------------------------------------------
    // 9. 拖入本地 .runba：本地来源明确标记→确认→安装后立即使用
    // -----------------------------------------------------------------
    let local_path = main
        .env
        .write_fixture("acceptance-local.runba", &main.fixtures.local_package);
    with_view(cx, main.window, |view, _, cx| {
        view.drop_paths(&[local_path], cx);
    })?;
    let local_modal = wait_confirmation(cx, &main, Some("com.example.local"), 4000).await;
    let local_confirm_state = snapshot(cx, &main);
    let local_marked = local_confirm_state
        .confirmation
        .as_ref()
        .is_some_and(|confirmation| {
            confirmation.local
                && confirmation.report.source.kind == runba_plugin_manager::SourceKind::Local
                && !confirmation.report.source.official
        });
    record(
        &mut checks,
        "drag_drop_local_runba_opens_local_confirmation",
        local_modal && local_marked,
        format!("modal={local_modal} local_marked={local_marked}"),
    );
    push_shot(
        &mut shots,
        capture_if(
            cx,
            args,
            &main,
            "dark-local-confirm.png",
            "dark",
            "local-confirm",
        )
        .await?,
    );
    let before_local_use = main.events_len();
    let (confirm_x, confirm_y) = modal_button_point(w, h, true);
    click_at(cx, &main, confirm_x, confirm_y).await?;
    let local_installed = wait_state(cx, &main, 5000, |state| {
        state.job.is_none()
            && state.confirmation.is_none()
            && state.tab == CenterTab::Installed
            && state.selected_id.as_deref() == Some("com.example.local")
            && state.installed.iter().any(|details| {
                details.summary.id == "com.example.local"
                    && details.summary.state == PluginState::Active
            })
    })
    .await;
    pump(cx, 4).await;
    let (toast_x, toast_y) = toast_action_point(w, h);
    click_at(cx, &main, toast_x, toast_y).await?;
    pump(cx, 2).await;
    let local_use = main
        .events_since(before_local_use)
        .into_iter()
        .any(|event| {
            matches!(
                event,
                PluginCenterEvent::UsePlugin { ref plugin_id, ref version }
                    if plugin_id == "com.example.local" && version == "0.1.0"
            )
        });
    let local_source = main
        .backend
        .manager()
        .get_plugin("com.example.local")
        .map(|details| details.summary.source.kind)
        .ok();
    record(
        &mut checks,
        "local_import_installs_and_immediate_use_event",
        local_installed
            && local_use
            && local_source == Some(runba_plugin_manager::SourceKind::Local),
        format!("installed={local_installed} use_event={local_use} source={local_source:?}"),
    );
    drop(main);

    // -----------------------------------------------------------------
    // 10. 正式市场未配置：明确提示但本地导入仍可用
    // -----------------------------------------------------------------
    let unconfigured = Harness::open_unconfigured(cx).await?;
    pump(cx, 4).await;
    let (uw, uh) = viewport(cx, &unconfigured)?;
    let unconfigured_state = snapshot(cx, &unconfigured);
    record(
        &mut checks,
        "unconfigured_market_shows_explicit_notice",
        !unconfigured_state.market.configured
            && unconfigured_state.catalog.is_none()
            && unconfigured_state.market.unconfigured(),
        format!(
            "configured={} sequence={:?}",
            unconfigured_state.market.configured, unconfigured_state.market.sequence
        ),
    );
    push_shot(
        &mut shots,
        capture_if(
            cx,
            args,
            &unconfigured,
            "dark-unconfigured.png",
            "dark",
            "unconfigured",
        )
        .await?,
    );
    let local2 = unconfigured.env.write_fixture(
        "unconfigured-local.runba",
        &unconfigured.fixtures.local_package,
    );
    with_view(cx, unconfigured.window, |view, _, cx| {
        view.drop_paths(&[local2], cx);
    })?;
    let _ = wait_confirmation(cx, &unconfigured, Some("com.example.local"), 4000).await;
    let (confirm_x, confirm_y) = modal_button_point(uw, uh, true);
    click_at(cx, &unconfigured, confirm_x, confirm_y).await?;
    let unconfigured_installed = wait_state(cx, &unconfigured, 5000, |state| {
        state.job.is_none()
            && state.confirmation.is_none()
            && state.installed.iter().any(|details| {
                details.summary.id == "com.example.local"
                    && details.summary.state == PluginState::Active
            })
    })
    .await;
    record(
        &mut checks,
        "unconfigured_market_local_import_still_works",
        unconfigured_installed,
        format!("installed={unconfigured_installed}"),
    );
    drop(unconfigured);
    Ok((checks, shots))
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
        mode: "p16-real-window-private-desktop".to_owned(),
        crate_version: runba_plugin_center::CRATE_VERSION.to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        window_desktop: private_desktop::current_desktop_name()
            .unwrap_or_else(|| "unknown".to_owned()),
        checks,
        screenshots,
        pass,
    })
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
    if std::env::var("RUNBA_P16_ON_PRIVATE_DESKTOP")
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
    if !desktop_name.starts_with("RunbaP16-") {
        eprintln!(
            "P16 验收拒绝在非隔离桌面 `{desktop_name}` 运行：请直接执行本示例，它会自行创建私有桌面；不要设置 RUNBA_P16_ON_PRIVATE_DESKTOP。"
        );
        std::process::exit(1);
    }
    let report = match run_acceptance(&args) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("P16 验收失败：{error}");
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
            "tool": "P16 real GPUI window render_to_image on private desktop",
            "note": "Screenshots use isolated test CA/key, local loopback HTTPS site and real ZIP packages; no production data or real keys.",
            "crateVersion": report.crate_version,
            "os": report.os,
            "arch": report.arch,
            "windowDesktop": report.window_desktop,
            "pass": report.pass,
            "checks": report.checks,
            "screenshots": report.screenshots,
        });
        if let Ok(bytes) = serde_json::to_vec_pretty(&manifest) {
            let _ = fs::write(dir.join("manifest.json"), bytes);
        }
    }
    println!(
        "P16 real-window acceptance: {} ({}/{} checks, {} screenshots)",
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
