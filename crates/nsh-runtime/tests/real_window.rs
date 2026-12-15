// @author kongweiguang

//! P13 真实 GPUI/NSH AppView 后台窗口验收。
//!
//! 默认测试会在 Windows 私有桌面上重启自身子进程执行 `private_desktop_child`：
//! 不切换用户桌面、不激活窗口、不读写系统剪贴板、不启动系统应用、不联网、不提权。
//! 子进程安装真实 `.runba` 包，打开由磁盘 TSX 编译 JS 驱动的面板，并通过真实按键/
//! 焦点/主题/隐藏/撤权/坏包替换验证 HostChannel 与错误边界。

#![cfg(windows)]

use std::collections::BTreeSet;
use std::ffi::{OsStr, c_void};
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;

use common::{
    PLUGIN_ID, RecordingServices, TestWorkspace, call_payload, fixture_base_ui_js,
    fixture_broken_js, fixture_extra_ui_js, fixture_main_js, install_fixture,
};
use gpui_kit::{
    App, AppContext as _, AsyncApp, Bounds, Context, Entity, FocusHandle, InteractiveElement,
    IntoElement, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, PlatformInput, Render, Styled, Window, WindowHandle, WindowKind, WindowOptions,
    div, point, px, size,
};
use nsh_core::element::Registry as NshUiSetRegistry;
use nsh_platform_gpui::Appearance;
use runba_contracts::{ContextKind, ErrorCode, HostCallResultStatus, Request};
use runba_nsh_runtime::{
    HostServices, InstanceStatus, NshErrorKind, NshLaunch, NshPanel, NshPanelOptions,
    NshPanelStatus, NshRuntime, NshRuntimeConfig, NshStopReason, NshVmConfig,
    configured_nsh_ui_sets, register_nsh_ui_set,
};
use serde::Serialize;
use serde_json::{Value, json};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetCurrentProcessId, GetCurrentThreadId, GetExitCodeProcess,
    GetThreadDescription, INFINITE, OpenThread, PROCESS_INFORMATION, STARTUPINFOW,
    THREAD_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};

const THEME_JSON: &str = r##"{"cssVars":{"light":{"primary":"#123456","background":"#fafafa"},"dark":{"primary":"#abcdef"}}}"##;

#[derive(Clone, Debug, Serialize)]
struct Check {
    name: String,
    pass: bool,
    detail: String,
}

impl Check {
    /// 生成通过项并携带可复核的实际证据，失败路径由 panic/退出码体现。
    fn pass(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: true,
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct Report {
    mode: String,
    crate_version: String,
    window_desktop: String,
    checks: Vec<Check>,
    pass: bool,
}

/// 宿主的焦点探针；与 NSH AppView 同处一个窗口，验证焦点往返不丢插件状态。
struct HostProbe {
    text: String,
    focus: FocusHandle,
}

impl HostProbe {
    /// 创建可 Tab 到的宿主焦点句柄，与 NSH AppView 共用同一窗口焦点链。
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            text: String::new(),
            focus: cx.focus_handle().tab_stop(true),
        }
    }
}

impl Render for HostProbe {
    /// 只在获得焦点时记录字符，证明键盘焦点确实离开并回到 NSH 面板。
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        div()
            .size_full()
            .flex()
            .items_center()
            .track_focus(&self.focus)
            .on_key_down(move |event, _, cx| {
                if let Some(text) = &event.keystroke.key_char {
                    entity.update(cx, |probe, cx| {
                        probe.text.push_str(text);
                        cx.notify();
                    });
                }
            })
            .child(format!("probe:{}", self.text))
    }
}

/// 窗口根：上方宿主焦点探针，下方真实 NSH 面板。
struct PanelHarness {
    panel: Entity<NshPanel>,
    probe: Entity<HostProbe>,
}

impl Render for PanelHarness {
    /// 把宿主探针与真实 NSH 面板放在同一窗口，模拟 P17 的嵌入方式。
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().h(px(36.0)).px_2().child(self.probe.clone()))
            .child(div().flex_1().min_h_0().child(self.panel.clone()))
    }
}

/// 构造私有桌面上的后台工具窗口：不激活、不加任务栏，但真实渲染 AppView。
fn window_options() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(gpui_kit::WindowBounds::Windowed(Bounds::new(
            point(px(40.0), px(40.0)),
            size(px(720.0), px(480.0)),
        ))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        app_id: Some("runba-p13-acceptance".to_owned()),
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        inactive_frame_interval: None,
        ..Default::default()
    }
}

/// 在 GPUI 主线程更新面板实体，并把窗口与面板上下文同时交给调用方。
fn with_panel<R>(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
    f: impl FnOnce(&mut NshPanel, &mut Window, &mut Context<NshPanel>) -> R,
) -> Result<R, String> {
    cx.update(|app| {
        handle.update(app, |root, window, cx| {
            root.panel.update(cx, |panel, cx| f(panel, window, cx))
        })
    })
    .map_err(|error| format!("面板更新失败：{error}"))
}

/// 只借窗口发送真实按键/焦点事件，避免在根视图借用期间触发 double-lease。
fn update_window_only<R>(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Result<R, String> {
    cx.update(|app| app.update_window(handle.into(), |_, window, cx| f(window, cx)))
        .map_err(|error| format!("窗口更新失败：{error}"))
}

/// 读取或更新窗口根实体，用于取得宿主探针焦点与文本。
fn with_window<R>(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
    f: impl FnOnce(&mut PanelHarness, &mut Window, &mut Context<PanelHarness>) -> R,
) -> Result<R, String> {
    cx.update(|app| handle.update(app, f))
        .map_err(|error| format!("读取窗口失败：{error}"))
}

/// 通过面板当前实例的 HostChannel 发送 NSH 事件，驱动真实 JS 回调。
fn send_event(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
    name: &str,
    data: Value,
) -> Result<(), String> {
    with_panel(cx, handle, |panel, _, _| {
        panel
            .send_host_event(name, data)
            .map_err(|error| error.to_string())
    })?
}

/// 读取面板冻结的 v1 请求副本，用于核对代次、实例 ID 与关联回调。
fn panel_request(cx: &mut AsyncApp, handle: WindowHandle<PanelHarness>) -> Result<Request, String> {
    with_panel(cx, handle, |panel, _, _| panel.request().cloned())?
        .ok_or_else(|| "面板没有冻结请求".to_owned())
}

/// 读取面板有效状态（隐藏时综合 visible 与底层状态）。
fn panel_status(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
) -> Result<NshPanelStatus, String> {
    with_panel(cx, handle, |panel, _, _| panel.status())
}

/// 读取最近一次错误边界记录，不消费记录以免测试重复检查。
fn panel_boundary(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
) -> Result<Option<runba_nsh_runtime::NshBoundaryError>, String> {
    with_panel(cx, handle, |panel, _, _| panel.boundary_error())
}

/// 读取面板是否处于非用户隐藏的有效可见态。
fn panel_is_visible(cx: &mut AsyncApp, handle: WindowHandle<PanelHarness>) -> Result<bool, String> {
    with_panel(cx, handle, |panel, _, _| panel.is_visible())
}

/// 读取底层状态，区分用户主动隐藏与真实 Failed/SafeMode 状态。
fn panel_underlying_status(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
) -> Result<NshPanelStatus, String> {
    with_panel(cx, handle, |panel, _, _| panel.underlying_status())
}

/// 读取用户是否已经通过诊断页“退出”按钮请求宿主关闭面板。
fn panel_exit_requested(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
) -> Result<bool, String> {
    with_panel(cx, handle, |panel, _, _| panel.exit_requested())
}

/// 等待错误边界被成功重试/恢复清空；用于确认诊断页真正收起而不是只变状态。
async fn wait_boundary_cleared(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if panel_boundary(cx, handle)?.is_none() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "等待错误边界清空超时：{:?}",
                panel_boundary(cx, handle)?
            ));
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 采样渲染帧颜色数；拒绝全透明/纯色空白截图伪装成可见诊断页。
fn sampled_colors(raw: &[u8], width: u32, height: u32) -> usize {
    let mut colors = BTreeSet::new();
    let step = 8u32;
    let mut y = 0u32;
    while y < height {
        let mut x = 0u32;
        while x < width {
            let index = ((y * width + x) * 4) as usize;
            if index + 3 < raw.len() {
                colors.insert(u32::from_be_bytes([
                    raw[index],
                    raw[index + 1],
                    raw[index + 2],
                    raw[index + 3],
                ]));
            }
            x += step;
        }
        y += step;
    }
    colors.len()
}

/// 从真实 GPUI 窗口读回当前渲染帧并统计采样颜色数；不写磁盘、不依赖系统截图 API。
async fn render_color_count(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
) -> Result<(usize, u32, u32), String> {
    cx.background_executor()
        .timer(Duration::from_millis(80))
        .await;
    let image = cx
        .update(|app| handle.update(app, |_, window, _| window.render_to_image()))
        .map_err(|error| format!("读取渲染帧失败：{error}"))?
        .map_err(|error| format!("D3D 读回失败：{error}"))?;
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return Err("render_to_image 返回空尺寸".to_owned());
    }
    Ok((sampled_colors(image.as_raw(), width, height), width, height))
}

/// 通过真实鼠标按下/抬起事件点击逻辑坐标；用于验证用户按钮路径而非仅调用方法。
async fn click_at(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
    x: f32,
    y: f32,
) -> Result<(), String> {
    // 先让当前诊断页完成一帧布局并注册按钮 hitbox，再发送真实鼠标事件。
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    let position = point(px(x), px(y));
    update_window_only(cx, handle, |window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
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
    })?;
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    Ok(())
}

/// 按错误诊断页固定几何点击重试/恢复/退出按钮；探针头高 36px，按钮中心局部 y=268。
async fn click_diagnostic_button(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
    button_left: f32,
) -> Result<(), String> {
    click_at(cx, handle, button_left + 52.0, 36.0 + 250.0 + 18.0).await
}

/// 通过两次坏 JS 重载强制进入 SafeMode，返回新终态请求；用于真实按钮恢复/退出回归。
async fn trigger_safe_mode(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
    entry_path: &Path,
) -> Result<Request, String> {
    fs::write(entry_path, fixture_broken_js()).map_err(|error| format!("写入坏包失败：{error}"))?;
    with_panel(cx, handle, |panel, _, cx| {
        panel.reload(cx).map_err(|error| error.to_string())
    })
    .map_err(|error| format!("坏包重载调用失败：{error}"))??;
    wait_boundary(cx, handle, |error| {
        error.fatal && error.kind == "Load" && error.fallback_used
    })
    .await?;
    wait_status(cx, handle, NshPanelStatus::Ready, Duration::from_secs(5)).await?;
    fs::write(entry_path, fixture_broken_js())
        .map_err(|error| format!("再次写入坏包失败：{error}"))?;
    with_panel(cx, handle, |panel, _, cx| {
        panel.reload(cx).map_err(|error| error.to_string())
    })
    .map_err(|error| format!("第二次坏包重载调用失败：{error}"))??;
    wait_status(cx, handle, NshPanelStatus::SafeMode, Duration::from_secs(6)).await?;
    panel_request(cx, handle)
}

/// 在运行时日志缓冲区中末尾优先查找匹配文本，作为 JS→宿主探针通道。
fn find_log(runtime: &NshRuntime, needle: &str) -> Option<runba_nsh_runtime::HostLogEntry> {
    runtime
        .logs()
        .into_iter()
        .rev()
        .find(|entry| entry.message.contains(needle))
}

/// 轮询等待指定日志出现；超时打印已有日志辅助定位。
async fn wait_log(
    cx: &mut AsyncApp,
    runtime: &NshRuntime,
    needle: &str,
) -> Result<runba_nsh_runtime::HostLogEntry, String> {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(entry) = find_log(runtime, needle) {
            return Ok(entry);
        }
        if Instant::now() >= deadline {
            let logs = runtime
                .logs()
                .into_iter()
                .map(|entry| entry.message)
                .collect::<Vec<_>>();
            return Err(format!("等待日志 `{needle}` 超时，已有：{logs:?}"));
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 轮询等待面板达到期望状态；使用真实时间而非阻塞主线程。
async fn wait_status(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
    expected: NshPanelStatus,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let status = panel_status(cx, handle)?;
        if status == expected {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("等待面板状态 {expected:?} 超时，当前 {status:?}"));
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 轮询等待错误边界满足条件，返回命中的错误记录。
async fn wait_boundary(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
    mut predicate: impl FnMut(&runba_nsh_runtime::NshBoundaryError) -> bool,
) -> Result<runba_nsh_runtime::NshBoundaryError, String> {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if let Some(error) = panel_boundary(cx, handle)?
            && predicate(&error)
        {
            return Ok(error);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "等待错误边界超时，当前：{:?}",
                panel_boundary(cx, handle)?
            ));
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 解析日志中的 JSON 探针载荷，保留前缀严格匹配避免误读旧日志。
fn parse_prefixed(message: &str, prefix: &str) -> Result<Value, String> {
    let body = message
        .strip_prefix(prefix)
        .ok_or_else(|| format!("日志缺少前缀 {prefix}：{message}"))?;
    serde_json::from_str(body).map_err(|error| format!("解析日志 JSON 失败：{error} / {message}"))
}

/// 读取宿主探针的焦点句柄，用于制造真实失焦与焦点返回。
fn probe_focus(
    cx: &mut AsyncApp,
    handle: WindowHandle<PanelHarness>,
) -> Result<FocusHandle, String> {
    with_window(cx, handle, |root, _, cx| root.probe.read(cx).focus.clone())
}

/// 读取宿主探针已接收的字符，验证失焦期间按键落在宿主而非插件。
fn probe_text(cx: &mut AsyncApp, handle: WindowHandle<PanelHarness>) -> Result<String, String> {
    with_window(cx, handle, |root, _, cx| root.probe.read(cx).text.clone())
}

/// 按 GPUI 按键路径逐字符提交文本，覆盖中文 key_char 与输入处理器路径。
fn type_text(window: &mut Window, cx: &mut App, text: &str) -> bool {
    text.chars().all(|ch| {
        window.dispatch_keystroke(
            Keystroke {
                modifiers: Default::default(),
                key: ch.to_string(),
                key_char: Some(ch.to_string()),
            },
            cx,
        )
    })
}

/// 单独发送 Enter，避免把换行当普通文本提交给输入框。
fn submit(window: &mut Window, cx: &mut App) -> bool {
    window.dispatch_keystroke(
        Keystroke {
            modifiers: Default::default(),
            key: "enter".to_owned(),
            key_char: None,
        },
        cx,
    )
}

/// 枚举当前进程名为 `nsh-engine` 的线程数，用于验证回收/撤权后引擎线程释放。
fn count_engine_threads() -> usize {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let process_id = GetCurrentProcessId();
        let mut count = 0;
        if Thread32First(snapshot, &mut entry) != 0 {
            loop {
                if entry.th32OwnerProcessID == process_id {
                    let thread =
                        OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        let mut description: windows_sys::core::PWSTR = ptr::null_mut();
                        if GetThreadDescription(thread, &mut description) >= 0
                            && !description.is_null()
                        {
                            let mut len = 0;
                            while *description.add(len) != 0 {
                                len += 1;
                            }
                            let name = String::from_utf16_lossy(std::slice::from_raw_parts(
                                description,
                                len,
                            ));
                            if name == "nsh-engine" {
                                count += 1;
                            }
                            LocalFree(description as _);
                        }
                        CloseHandle(thread);
                    }
                }
                if Thread32Next(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        count
    }
}

/// 轮询等待 nsh-engine 线程回落到上限，验证回收/停止真正释放引擎线程。
async fn wait_engine_threads_at_most(cx: &mut AsyncApp, target: usize, timeout: Duration) -> usize {
    let deadline = Instant::now() + timeout;
    loop {
        let count = count_engine_threads();
        if count <= target || Instant::now() >= deadline {
            return count;
        }
        cx.background_executor()
            .timer(Duration::from_millis(30))
            .await;
    }
}

/// 子进程验收主体：在真实 GPUI/NSH 窗口里走完 P13 全部交互与异常场景。
async fn run_all(cx: &mut AsyncApp) -> Result<Report, String> {
    let mut checks = Vec::new();
    let workspace = TestWorkspace::new("p13-window");
    // 在首次真实面板启动前登记额外 UI 集：完整 nsh/base 合并注册不得覆盖它。
    let mut extra_ui_set = NshUiSetRegistry::ui_set("p13/extra");
    extra_ui_set.reexport(&["nextTick"], &[]);
    register_nsh_ui_set(extra_ui_set);
    let configured = configured_nsh_ui_sets();
    assert_eq!(
        configured.first().and_then(|set| set.specifier()),
        Some("nsh/base")
    );
    assert!(
        configured
            .iter()
            .any(|set| set.specifier() == Some("p13/extra")),
        "宿主额外 UI 集必须在合并列表中保留"
    );
    let services = RecordingServices::new();
    let config = NshRuntimeConfig {
        vm: NshVmConfig {
            call_budget: Duration::from_millis(250),
            ..Default::default()
        },
        hidden_retention: Duration::from_millis(450),
        max_hidden_instances: 4,
        safe_mode_threshold: 2,
        ..Default::default()
    };
    let (manager, runtime, descriptor, _lifecycle) = install_fixture(
        &workspace,
        services.clone() as Arc<dyn HostServices>,
        config,
    );
    let baseline_threads = count_engine_threads();
    let entry_path = descriptor.entry_path.clone().expect("描述符 entry");

    let runtime_for_window = runtime.clone();
    let descriptor_for_window = descriptor.clone();
    let handle = cx
        .open_window(window_options(), move |window, cx| {
            let panel = cx.new(|cx| {
                NshPanel::open(
                    runtime_for_window.clone(),
                    descriptor_for_window.clone(),
                    NshLaunch::empty("panel"),
                    NshPanelOptions::visible(),
                    window,
                    cx,
                )
                .expect("打开 P13 面板")
            });
            let probe = cx.new(HostProbe::new);
            cx.new(|_| PanelHarness { panel, probe })
        })
        .await
        .map_err(|error| format!("打开真实窗口失败：{error}"))?;

    let ready = wait_log(cx, &runtime, "ready").await?;
    wait_status(cx, handle, NshPanelStatus::Ready, Duration::from_secs(6)).await?;
    checks.push(Check::pass(
        "真实 AppView 从磁盘加载外部 TSX 编译 JS",
        format!(
            "{}；ready={}",
            entry_path.display(),
            runba_nsh_runtime::CRATE_VERSION
        ),
    ));
    let _ = ready;

    // 主题与 v1 HostCall 探针：app.info、context.current、theme.current、token。
    with_panel(cx, handle, |panel, _, cx| {
        panel
            .set_theme_json(THEME_JSON, cx)
            .map_err(|error| error.to_string())?;
        panel.set_appearance(Appearance::Light, cx);
        Ok::<(), String>(())
    })??;
    cx.background_executor()
        .timer(Duration::from_millis(80))
        .await;
    runtime.clear_logs();
    send_event(cx, handle, "p13.probe", json!({}))?;
    let probe_log = wait_log(cx, &runtime, "probe:").await?;
    let probe_value = parse_prefixed(&probe_log.message, "probe:")?;
    assert_eq!(probe_value["info"]["status"], json!("ok"));
    assert_eq!(probe_value["info"]["result"]["version"], json!("1.0.0"));
    assert_eq!(probe_value["info"]["result"]["platform"], json!("windows"));
    assert_eq!(probe_value["context"]["status"], json!("ok"));
    assert_eq!(
        probe_value["context"]["result"]["context"]["kind"],
        json!("empty")
    );
    assert_eq!(probe_value["theme"]["result"]["dark"], json!(false));
    assert_eq!(probe_value["primary"], json!("#123456ff"));
    checks.push(Check::pass(
        "实例级 HostChannel 与 v1 活请求冻结",
        "app.info/context.current/theme.current 均经 runba.host 信封返回且关联正确",
    ));

    // 中文真实按键路径、焦点、提交与隔离 storage 写入。
    runtime.clear_logs();
    with_panel(cx, handle, |panel, window, cx| panel.focus(window, cx))?;
    cx.background_executor()
        .timer(Duration::from_millis(160))
        .await;
    update_window_only(cx, handle, |window, cx| {
        type_text(window, cx, "你好p13");
        submit(window, cx);
    })?;
    wait_log(cx, &runtime, "submit:你好p13").await?;
    runtime.clear_logs();
    send_event(cx, handle, "p13.storage-get", json!({}))?;
    let stored_log = wait_log(cx, &runtime, "stored:").await?;
    let stored = parse_prefixed(&stored_log.message, "stored:")?;
    assert_eq!(stored["status"], json!("ok"));
    assert_eq!(stored["result"]["value"], json!("你好p13"));
    let storage_path = descriptor
        .data_dir
        .join("runtime-host")
        .join("storage.json");
    let stored_file: Value = serde_json::from_slice(
        &fs::read(&storage_path).map_err(|error| format!("读取隔离存储失败：{error}"))?,
    )
    .map_err(|error| format!("解析隔离存储失败：{error}"))?;
    assert_eq!(stored_file["draft"], json!("你好p13"));
    checks.push(Check::pass(
        "真实中文按键、提交与隔离 storage",
        format!("{} 保存 draft=你好p13", storage_path.display()),
    ));

    // 敏感 API 经受控宿主；NSH 原生剪贴板能力保持拒绝。
    runtime.clear_logs();
    send_event(cx, handle, "p13.clipboard", json!({}))?;
    wait_log(cx, &runtime, "clipboard:ok:ok").await?;
    let writes = services.writes();
    assert_eq!(writes.last(), Some(&("p13-controlled".to_owned(), false)));
    let writes_before_native = services.write_count();
    send_event(cx, handle, "p13.native-clipboard", json!({}))?;
    wait_log(cx, &runtime, "native-clipboard:ERR_ACCESS_DENIED").await?;
    assert_eq!(services.write_count(), writes_before_native);
    checks.push(Check::pass(
        "敏感 API 走受控宿主，原生系统通路拒绝",
        "clipboard.writeText 命中注入服务；nsh/clipboard 返回 ERR_ACCESS_DENIED",
    ));

    // 主题订阅、v1 事件投递与 token 切换。
    runtime.clear_logs();
    send_event(cx, handle, "p13.theme-subscribe", json!({}))?;
    let subscribed = wait_log(cx, &runtime, "subscribed:").await?;
    let subscribed = parse_prefixed(&subscribed.message, "subscribed:")?;
    assert_eq!(subscribed["status"], json!("ok"));
    assert_eq!(
        subscribed["result"]["subscriptionId"]
            .as_str()
            .map(str::len),
        Some(36)
    );
    runtime.clear_logs();
    with_panel(cx, handle, |panel, _, cx| {
        panel.set_appearance(Appearance::Dark, cx)
    })?;
    wait_log(cx, &runtime, "event:theme.changed:true").await?;
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    runtime.clear_logs();
    send_event(cx, handle, "p13.probe", json!({}))?;
    let dark_probe = parse_prefixed(&wait_log(cx, &runtime, "probe:").await?.message, "probe:")?;
    assert_eq!(dark_probe["theme"]["result"]["dark"], json!(true));
    assert_eq!(dark_probe["primary"], json!("#abcdefff"));
    checks.push(Check::pass(
        "主题同步与 v1 theme.changed 事件",
        "亮 #123456ff -> 暗 #abcdefff；订阅收到主题事件并回报 logger",
    ));

    // 焦点切到宿主探针再回到插件，原文保留并可继续输入。
    runtime.clear_logs();
    let focus_probe = probe_focus(cx, handle)?;
    update_window_only(cx, handle, |window, cx| {
        window.blur(cx);
        window.focus(&focus_probe, cx);
        window.dispatch_keystroke(Keystroke::parse("h").expect("h"), cx);
    })?;
    assert_eq!(probe_text(cx, handle)?, "h");
    send_event(cx, handle, "p13.focus-input", json!({}))?;
    wait_log(cx, &runtime, "input.focus").await?;
    cx.background_executor()
        .timer(Duration::from_millis(120))
        .await;
    update_window_only(cx, handle, |window, cx| {
        type_text(window, cx, "!");
        submit(window, cx);
    })?;
    wait_log(cx, &runtime, "submit:你好p13!").await?;
    checks.push(Check::pass(
        "焦点在宿主与 NSH 间往返",
        "宿主探针收到 h；焦点返回后输入追加为 你好p13!",
    ));

    // 内存执行时限：死循环在 call_budget 附近中断，随后同实例仍能响应。
    runtime.clear_logs();
    let burn_started = Instant::now();
    send_event(cx, handle, "p13.burn", json!({}))?;
    let burn_error = wait_boundary(cx, handle, |error| {
        error.message.contains("interrupted") || error.message.contains("budget")
    })
    .await?;
    let burn_elapsed = burn_started.elapsed();
    assert!(!burn_error.fatal, "单次调用超时不应让实例永久停止");
    assert!(
        burn_elapsed >= Duration::from_millis(180),
        "超时中断过早：{}ms",
        burn_elapsed.as_millis()
    );
    send_event(cx, handle, "p13.ping", json!({}))?;
    wait_log(cx, &runtime, "pong:1").await?;
    checks.push(Check::pass(
        "内存执行时限与恢复",
        format!(
            "call_budget=250ms 实际 {}ms 中断，实例继续响应 ping",
            burn_elapsed.as_millis()
        ),
    ));

    // JS 未捕获异常进入错误边界但不破坏宿主；实例仍可继续。
    send_event(cx, handle, "p13.throw", json!({}))?;
    let throw_error =
        wait_boundary(cx, handle, |error| error.message.contains("p13 uncaught")).await?;
    assert!(!throw_error.fatal);
    send_event(cx, handle, "p13.ping", json!({}))?;
    wait_log(cx, &runtime, "pong:1").await?;
    assert_eq!(panel_status(cx, handle)?, NshPanelStatus::Ready);
    checks.push(Check::pass(
        "错误边界捕获 Uncaught",
        format!("kind={} fatal=false；随后 ping 正常", throw_error.kind),
    ));

    // 隐藏保留状态：短时间隐藏后恢复同一实例，输入状态继续存在。
    let preserve_request = panel_request(cx, handle)?;
    with_panel(cx, handle, |panel, _, cx| panel.hide(cx))?;
    assert_eq!(panel_status(cx, handle)?, NshPanelStatus::Hidden);
    cx.background_executor()
        .timer(Duration::from_millis(80))
        .await;
    with_panel(cx, handle, |panel, window, cx| {
        panel.show(window, cx).map_err(|error| error.to_string())
    })
    .map_err(|error| format!("恢复隐藏面板失败：{error}"))??;
    wait_status(cx, handle, NshPanelStatus::Ready, Duration::from_secs(3)).await?;
    assert_eq!(
        panel_request(cx, handle)?.instance_id,
        preserve_request.instance_id
    );
    runtime.clear_logs();
    with_panel(cx, handle, |panel, window, cx| panel.focus(window, cx))?;
    send_event(cx, handle, "p13.focus-input", json!({}))?;
    cx.background_executor()
        .timer(Duration::from_millis(220))
        .await;
    update_window_only(cx, handle, |window, cx| {
        type_text(window, cx, "x");
        submit(window, cx);
    })?;
    wait_log(cx, &runtime, "submit:你好p13!x").await?;
    checks.push(Check::pass(
        "隐藏后短期保留 JS 状态",
        format!(
            "隐藏 80ms 后复用实例 {}，输入继续为 你好p13!x",
            preserve_request.instance_id
        ),
    ));

    // 授权后回收再显示：纯新增授权保持绑定代次，只推进公开 epoch；
    // 回收重开必须按当前授权刷新描述符，不能沿用旧 epoch 陷入失败页。
    let (grant_before_snapshot, grant_binding_before) = manager
        .authorization_with_binding(PLUGIN_ID)
        .map_err(|error| format!("读取授权前绑定失败：{error}"))?;
    let grant_epoch_before = grant_before_snapshot.epoch;
    manager
        .grant_permission(PLUGIN_ID, "clipboard.write")
        .map_err(|error| format!("授权失败：{error}"))?;
    let (grant_snapshot, grant_binding_after) = manager
        .authorization_with_binding(PLUGIN_ID)
        .map_err(|error| format!("读取授权后绑定失败：{error}"))?;
    assert!(grant_snapshot.epoch > grant_epoch_before);
    assert_eq!(grant_binding_after, grant_binding_before);
    runtime.clear_logs();
    send_event(cx, handle, "p13.ping", json!({}))?;
    wait_log(cx, &runtime, "pong:1").await?;

    // 超过保留期自动回收：引擎线程释放，旧实例回调被拒绝，再次显示生成新代次。
    with_panel(cx, handle, |panel, _, cx| panel.hide(cx))?;
    wait_status(
        cx,
        handle,
        NshPanelStatus::Reclaimed,
        Duration::from_secs(3),
    )
    .await?;
    let after_reclaim_threads =
        wait_engine_threads_at_most(cx, baseline_threads, Duration::from_secs(4)).await;
    assert!(
        after_reclaim_threads <= baseline_threads,
        "回收后 nsh-engine 线程未释放：{} > {}",
        after_reclaim_threads,
        baseline_threads
    );
    assert!(
        with_panel(cx, handle, |panel, _, _| panel.app_entity().is_none())?,
        "回收后必须丢弃 AppView 实体"
    );
    runtime.clear_logs();
    with_panel(cx, handle, |panel, window, cx| {
        panel.show(window, cx).map_err(|error| error.to_string())
    })
    .map_err(|error| format!("回收后重新显示失败：{error}"))??;
    wait_status(cx, handle, NshPanelStatus::Ready, Duration::from_secs(5)).await?;
    wait_log(cx, &runtime, "ready").await?;
    send_event(cx, handle, "p13.ping", json!({}))?;
    wait_log(cx, &runtime, "pong:2").await?;
    let reclaimed_request = panel_request(cx, handle)?;
    assert_eq!(reclaimed_request.generation, 2);
    assert_ne!(reclaimed_request.instance_id, preserve_request.instance_id);
    let reopened_token = runtime
        .instance_token(reclaimed_request.instance_id.as_str())
        .ok_or_else(|| "回收重开后缺少实例令牌".to_owned())?;
    assert_eq!(reopened_token.binding_epoch, grant_binding_after);
    let reopened_descriptor_epoch = with_panel(cx, handle, |panel, _, _| {
        panel.descriptor().authorization.epoch
    })?;
    assert_eq!(reopened_descriptor_epoch, grant_snapshot.epoch);
    let old_result = runtime.dispatch_host_call(
        preserve_request.instance_id.as_str(),
        call_payload(&preserve_request, 900, "storage.list", json!({})),
    );
    assert_eq!(old_result.status, HostCallResultStatus::Error);
    assert_eq!(
        old_result.error.as_ref().map(|error| error.code),
        Some(ErrorCode::Unavailable)
    );
    checks.push(Check::pass(
        "隐藏超时回收与旧回调拒绝",
        format!(
            "回收后 nsh-engine 线程={}（基线 {}）；重新显示 generation=2 且旧实例回调拒绝",
            after_reclaim_threads, baseline_threads
        ),
    ));
    checks.push(Check::pass(
        "授权后隐藏回收重开",
        format!(
            "epoch={}->{} binding={}；回收重开 generation=2，描述符与令牌已刷新",
            grant_epoch_before, grant_snapshot.epoch, reopened_token.binding_epoch
        ),
    ));

    // 真实坏包替换：先回退上次成功源码，连续失败进入安全模式，修复后显式恢复。
    fs::write(&entry_path, fixture_broken_js())
        .map_err(|error| format!("写入坏包失败：{error}"))?;
    runtime.clear_logs();
    with_panel(cx, handle, |panel, _, cx| {
        panel.reload(cx).map_err(|error| error.to_string())
    })
    .map_err(|error| format!("坏包重载调用失败：{error}"))??;
    let fallback_error = wait_boundary(cx, handle, |error| {
        error.fatal && error.kind == "Load" && error.fallback_used
    })
    .await?;
    wait_status(cx, handle, NshPanelStatus::Ready, Duration::from_secs(5)).await?;
    send_event(cx, handle, "p13.ping", json!({}))?;
    wait_log(cx, &runtime, "pong:2").await?;
    assert_eq!(panel_request(cx, handle)?.generation, 2);
    checks.push(Check::pass(
        "磁盘坏包异常回退上次成功源码",
        format!(
            "kind={} fatal=true fallback_used=true；同实例恢复 Ready",
            fallback_error.kind
        ),
    ));

    fs::write(&entry_path, fixture_broken_js())
        .map_err(|error| format!("再次写入坏包失败：{error}"))?;
    with_panel(cx, handle, |panel, _, cx| {
        panel.reload(cx).map_err(|error| error.to_string())
    })
    .map_err(|error| format!("第二次坏包重载失败：{error}"))??;
    wait_status(cx, handle, NshPanelStatus::SafeMode, Duration::from_secs(5)).await?;
    let safe_token = panel_request(cx, handle)?;
    let safe_mode_error =
        panel_boundary(cx, handle)?.ok_or_else(|| "安全模式缺少错误记录".to_owned())?;
    assert!(safe_mode_error.fatal);
    assert!(
        with_panel(cx, handle, |panel, _, _| panel.app_entity().is_none())?,
        "安全模式必须停止并丢弃 AppView"
    );
    assert_eq!(
        runtime
            .instance_status(safe_token.instance_id.as_str())
            .map(|state| state.0),
        Some(InstanceStatus::Failed)
    );
    let safe_old = runtime.dispatch_host_call(
        safe_token.instance_id.as_str(),
        call_payload(&safe_token, 901, "storage.list", json!({})),
    );
    assert_eq!(
        safe_old.error.as_ref().map(|error| error.code),
        Some(ErrorCode::Unavailable)
    );

    // 安全模式必须保留宿主诊断页且真实渲染多种颜色；用户主动隐藏才停绘。
    assert_eq!(panel_status(cx, handle)?, NshPanelStatus::SafeMode);
    assert!(
        panel_is_visible(cx, handle)?,
        "SafeMode 不应自动标记为用户隐藏"
    );
    assert_eq!(
        panel_underlying_status(cx, handle)?,
        NshPanelStatus::SafeMode
    );
    let (safe_colors, safe_width, safe_height) = render_color_count(cx, handle).await?;
    assert!(
        safe_colors >= 4,
        "SafeMode 诊断页疑似单色空白：colors={safe_colors}"
    );
    with_panel(cx, handle, |panel, _, cx| panel.hide(cx))?;
    assert_eq!(panel_status(cx, handle)?, NshPanelStatus::Hidden);
    assert!(!panel_is_visible(cx, handle)?);
    assert_eq!(
        panel_underlying_status(cx, handle)?,
        NshPanelStatus::SafeMode,
        "用户隐藏不能改写底层 SafeMode 状态"
    );
    let (hidden_colors, _, _) = render_color_count(cx, handle).await?;
    assert!(
        hidden_colors < safe_colors,
        "用户隐藏后仍绘制内容：hidden={hidden_colors} visible={safe_colors}"
    );
    with_panel(cx, handle, |panel, window, cx| {
        panel.show(window, cx).map_err(|error| error.to_string())
    })
    .map_err(|error| format!("显示 SafeMode 诊断页失败：{error}"))??;
    assert_eq!(panel_status(cx, handle)?, NshPanelStatus::SafeMode);
    assert!(panel_is_visible(cx, handle)?);
    let (shown_colors, _, _) = render_color_count(cx, handle).await?;
    assert!(
        shown_colors >= 4,
        "重新显示后诊断页仍为单色：colors={shown_colors}"
    );
    checks.push(Check::pass(
        "安全模式可信诊断页真实渲染与用户隐藏区分",
        format!(
            "窗口 {safe_width}x{safe_height}；SafeMode 采样颜色 {safe_colors} -> 用户隐藏 {hidden_colors} -> 重新显示 {shown_colors}；底层状态保留 SafeMode"
        ),
    ));

    // 修复磁盘后点击真实“重试”按钮前发生纯新增授权，旧描述符 epoch 已落后；
    // 重试重开必须刷新到新 epoch 且保持同一绑定代次。
    let retry_epoch_before = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .map_err(|error| format!("读取重试前描述符失败：{error}"))?
        .authorization
        .epoch;
    manager
        .grant_permission(PLUGIN_ID, "clipboard.write")
        .map_err(|error| format!("重试前授权失败：{error}"))?;
    let (retry_grant_snapshot, retry_grant_binding) = manager
        .authorization_with_binding(PLUGIN_ID)
        .map_err(|error| format!("读取重试授权后绑定失败：{error}"))?;
    assert!(retry_grant_snapshot.epoch > retry_epoch_before);
    assert_eq!(retry_grant_binding, grant_binding_after);

    // 修复磁盘后点击真实“重试”按钮；按钮回调经新实例重新加载并清空错误边界。
    fs::write(&entry_path, fixture_main_js()).map_err(|error| format!("恢复好包失败：{error}"))?;
    click_diagnostic_button(cx, handle, 48.0).await?;
    wait_status(cx, handle, NshPanelStatus::Ready, Duration::from_secs(6)).await?;
    wait_boundary_cleared(cx, handle).await?;
    runtime.clear_logs();
    send_event(cx, handle, "p13.ping", json!({}))?;
    wait_log(cx, &runtime, "pong:3").await?;
    let recovered = panel_request(cx, handle)?;
    assert_eq!(recovered.generation, 3);
    assert_ne!(recovered.instance_id, safe_token.instance_id);
    let recovered_token = runtime
        .instance_token(recovered.instance_id.as_str())
        .ok_or_else(|| "重试恢复后缺少实例令牌".to_owned())?;
    assert_eq!(recovered_token.binding_epoch, retry_grant_binding);
    let recovered_descriptor_epoch = with_panel(cx, handle, |panel, _, _| {
        panel.descriptor().authorization.epoch
    })?;
    assert_eq!(recovered_descriptor_epoch, retry_grant_snapshot.epoch);
    assert!(!panel_exit_requested(cx, handle)?);
    let retry_old = runtime.dispatch_host_call(
        safe_token.instance_id.as_str(),
        call_payload(&safe_token, 902, "storage.list", json!({})),
    );
    assert_eq!(
        retry_old.error.as_ref().map(|error| error.code),
        Some(ErrorCode::Unavailable)
    );
    checks.push(Check::pass(
        "诊断页重试按钮实际恢复",
        "修复磁盘后真实鼠标点击重试：新实例 generation=3 Ready，错误边界清空，旧 SafeMode 令牌拒绝",
    ));
    checks.push(Check::pass(
        "授权后错误重试重开",
        format!(
            "main epoch={}->{} binding={}；重试 generation=3 且描述符/令牌续接",
            retry_epoch_before, retry_grant_snapshot.epoch, recovered_token.binding_epoch
        ),
    ));

    // 只接受非空 text 的合法 view 命令：真实面板打开与 reload 都不强制 empty。
    let runtime_note = runtime.clone();
    let descriptor_note = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .map_err(|error| format!("解析授权后描述符失败：{error}"))?;
    let note_handle = cx
        .open_window(window_options(), move |window, cx| {
            let panel = cx.new(|cx| {
                NshPanel::open(
                    runtime_note.clone(),
                    descriptor_note.clone(),
                    NshLaunch::text("note", "非空上下文"),
                    NshPanelOptions::visible(),
                    window,
                    cx,
                )
                .expect("打开非空文本面板")
            });
            let probe = cx.new(HostProbe::new);
            cx.new(|_| PanelHarness { panel, probe })
        })
        .await
        .map_err(|error| format!("打开非空文本面板窗口失败：{error}"))?;
    wait_status(
        cx,
        note_handle,
        NshPanelStatus::Ready,
        Duration::from_secs(6),
    )
    .await?;
    runtime.clear_logs();
    send_event(cx, note_handle, "p13.ping", json!({}))?;
    wait_log(cx, &runtime, "pong:4").await?;
    let note_request = panel_request(cx, note_handle)?;
    assert_eq!(note_request.context.kind, ContextKind::Text);
    runtime.clear_logs();
    with_panel(cx, note_handle, |panel, _, cx| {
        panel.reload(cx).map_err(|error| error.to_string())
    })
    .map_err(|error| format!("非空文本面板 reload 调用失败：{error}"))??;
    wait_status(
        cx,
        note_handle,
        NshPanelStatus::Ready,
        Duration::from_secs(5),
    )
    .await?;
    send_event(cx, note_handle, "p13.ping", json!({}))?;
    wait_log(cx, &runtime, "pong:4").await?;
    assert_eq!(
        panel_request(cx, note_handle)?.generation,
        note_request.generation
    );
    checks.push(Check::pass(
        "非空上下文 view 命令打开与重载",
        "note 命令仅 accepts=[text]；真实面板打开与 reload 均 Ready，context.kind=text",
    ));

    // 授权后错误恢复：note 面板打开后发生纯新增授权，恢复重开必须按同绑定
    // 的新 epoch 刷新描述符，不能因旧 epoch 进入安全模式失败页。
    let note_epoch_before = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .map_err(|error| format!("读取错误恢复前描述符失败：{error}"))?
        .authorization
        .epoch;
    manager
        .grant_permission(PLUGIN_ID, "clipboard.write")
        .map_err(|error| format!("错误恢复前授权失败：{error}"))?;
    let (note_grant_snapshot, note_grant_binding) =
        manager
            .authorization_with_binding(PLUGIN_ID)
            .map_err(|error| format!("读取错误恢复后绑定失败：{error}"))?;
    assert!(note_grant_snapshot.epoch > note_epoch_before);
    assert_eq!(note_grant_binding, grant_binding_after);

    // 真实鼠标点击“恢复”按钮：清空失败计数并以新实例加载磁盘入口。
    let note_safe = trigger_safe_mode(cx, note_handle, &entry_path).await?;
    fs::write(&entry_path, fixture_main_js()).map_err(|error| format!("恢复好包失败：{error}"))?;
    click_diagnostic_button(cx, note_handle, 164.0).await?;
    wait_status(
        cx,
        note_handle,
        NshPanelStatus::Ready,
        Duration::from_secs(6),
    )
    .await?;
    wait_boundary_cleared(cx, note_handle).await?;
    let note_recovered = panel_request(cx, note_handle)?;
    assert_eq!(note_recovered.generation, 5);
    assert_ne!(note_recovered.instance_id, note_safe.instance_id);
    let note_reopened_token = runtime
        .instance_token(note_recovered.instance_id.as_str())
        .ok_or_else(|| "note 恢复后缺少实例令牌".to_owned())?;
    assert_eq!(note_reopened_token.binding_epoch, note_grant_binding);
    let note_descriptor_epoch = with_panel(cx, note_handle, |panel, _, _| {
        panel.descriptor().authorization.epoch
    })?;
    assert_eq!(note_descriptor_epoch, note_grant_snapshot.epoch);
    runtime.clear_logs();
    send_event(cx, note_handle, "p13.ping", json!({}))?;
    wait_log(cx, &runtime, "pong:5").await?;
    let note_recover_old = runtime.dispatch_host_call(
        note_safe.instance_id.as_str(),
        call_payload(&note_safe, 903, "storage.list", json!({})),
    );
    assert_eq!(
        note_recover_old.error.as_ref().map(|error| error.code),
        Some(ErrorCode::Unavailable)
    );
    checks.push(Check::pass(
        "诊断页恢复按钮实际恢复",
        "真实鼠标点击恢复：note 新实例 generation=5 Ready，boundary 清空，旧 SafeMode 令牌拒绝",
    ));
    checks.push(Check::pass(
        "授权后错误恢复重开",
        format!(
            "note epoch={}->{} binding={}；恢复 generation=5 且描述符/令牌续接",
            note_epoch_before, note_grant_snapshot.epoch, note_reopened_token.binding_epoch
        ),
    ));

    // 真实鼠标点击“退出”按钮：停止实例并通知宿主关闭面板。
    let note_safe2 = trigger_safe_mode(cx, note_handle, &entry_path).await?;
    fs::write(&entry_path, fixture_main_js()).map_err(|error| format!("恢复好包失败：{error}"))?;
    click_diagnostic_button(cx, note_handle, 280.0).await?;
    wait_status(
        cx,
        note_handle,
        NshPanelStatus::Stopped,
        Duration::from_secs(4),
    )
    .await?;
    assert!(panel_exit_requested(cx, note_handle)?);
    assert!(
        with_panel(cx, note_handle, |panel, _, _| panel.app_entity().is_none())?,
        "退出路径必须释放 AppView"
    );
    let note_exit_old = runtime.dispatch_host_call(
        note_safe2.instance_id.as_str(),
        call_payload(&note_safe2, 904, "storage.list", json!({})),
    );
    assert_eq!(
        note_exit_old.error.as_ref().map(|error| error.code),
        Some(ErrorCode::Unavailable)
    );
    update_window_only(cx, note_handle, |window, _| window.remove_window())?;
    checks.push(Check::pass(
        "诊断页退出按钮路径",
        "真实鼠标点击退出：状态 Stopped，exit_requested=true，AppView 释放，旧令牌拒绝",
    ));

    // Failed 终态（首次坏包且未达到安全阈值）同样保留可信宿主诊断与退出路径。
    let failed_root = workspace.root().join("failed-plugin");
    fs::create_dir_all(failed_root.join("dist"))
        .map_err(|error| format!("创建 Failed 夹具目录失败：{error}"))?;
    fs::create_dir_all(failed_root.join("data"))
        .map_err(|error| format!("创建 Failed 数据目录失败：{error}"))?;
    fs::write(failed_root.join("dist/main.js"), fixture_broken_js())
        .map_err(|error| format!("写入 Failed 坏入口失败：{error}"))?;
    let mut failed_descriptor = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .map_err(|error| format!("解析 Failed 描述符失败：{error}"))?;
    failed_descriptor.root_dir = failed_root.clone();
    failed_descriptor.entry_path = Some(failed_root.join("dist/main.js"));
    failed_descriptor.data_dir = failed_root.join("data");
    let runtime_failed = runtime.clone();
    let failed_handle = cx
        .open_window(window_options(), move |window, cx| {
            let panel = cx.new(|cx| {
                NshPanel::open(
                    runtime_failed.clone(),
                    failed_descriptor.clone(),
                    NshLaunch::empty("panel"),
                    NshPanelOptions::visible(),
                    window,
                    cx,
                )
                .expect("打开 Failed 诊断面板")
            });
            let probe = cx.new(HostProbe::new);
            cx.new(|_| PanelHarness { panel, probe })
        })
        .await
        .map_err(|error| format!("打开 Failed 诊断窗口失败：{error}"))?;
    wait_status(
        cx,
        failed_handle,
        NshPanelStatus::Failed,
        Duration::from_secs(6),
    )
    .await?;
    let failed_token = panel_request(cx, failed_handle)?;
    let failed_error = panel_boundary(cx, failed_handle)?
        .ok_or_else(|| "Failed 终态缺少错误边界记录".to_owned())?;
    assert!(failed_error.fatal);
    assert_eq!(failed_error.failures, 1);
    assert!(panel_is_visible(cx, failed_handle)?);
    assert!(
        with_panel(cx, failed_handle, |panel, _, _| panel
            .app_entity()
            .is_none())?,
        "Failed 终态必须丢弃 AppView"
    );
    let (failed_colors, _, _) = render_color_count(cx, failed_handle).await?;
    assert!(
        failed_colors >= 4,
        "Failed 诊断页疑似单色空白：colors={failed_colors}"
    );
    let failed_old = runtime.dispatch_host_call(
        failed_token.instance_id.as_str(),
        call_payload(&failed_token, 905, "storage.list", json!({})),
    );
    assert_eq!(
        failed_old.error.as_ref().map(|error| error.code),
        Some(ErrorCode::Unavailable)
    );
    click_diagnostic_button(cx, failed_handle, 280.0).await?;
    wait_status(
        cx,
        failed_handle,
        NshPanelStatus::Stopped,
        Duration::from_secs(4),
    )
    .await?;
    assert!(panel_exit_requested(cx, failed_handle)?);
    update_window_only(cx, failed_handle, |window, _| window.remove_window())?;
    checks.push(Check::pass(
        "Failed 宿主诊断页可见与退出路径",
        format!(
            "首次坏包进入 Failed：采样颜色 {failed_colors}，错误边界 kind={} failures=1，旧令牌拒绝，点击退出后 Stopped",
            failed_error.kind
        ),
    ));

    // 真实 nsh/base 完整组件（Toast/ToastStack/Select/Editor）加载回归，走默认公共启动路径。
    let base_ui_root = workspace.root().join("base-ui-plugin");
    fs::create_dir_all(base_ui_root.join("dist"))
        .map_err(|error| format!("创建 base-ui 夹具目录失败：{error}"))?;
    fs::create_dir_all(base_ui_root.join("data"))
        .map_err(|error| format!("创建 base-ui 数据目录失败：{error}"))?;
    fs::write(base_ui_root.join("dist/main.js"), fixture_base_ui_js())
        .map_err(|error| format!("写入 base-ui 夹具失败：{error}"))?;
    let mut base_ui_descriptor = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .map_err(|error| format!("解析 base-ui 描述符失败：{error}"))?;
    base_ui_descriptor.root_dir = base_ui_root.clone();
    base_ui_descriptor.entry_path = Some(base_ui_root.join("dist/main.js"));
    base_ui_descriptor.data_dir = base_ui_root.join("data");
    let runtime_base_ui = runtime.clone();
    let base_ui_handle = cx
        .open_window(window_options(), move |window, cx| {
            let panel = cx.new(|cx| {
                NshPanel::open(
                    runtime_base_ui.clone(),
                    base_ui_descriptor.clone(),
                    NshLaunch::empty("panel"),
                    NshPanelOptions::visible(),
                    window,
                    cx,
                )
                .expect("打开 base-ui 组件面板")
            });
            let probe = cx.new(HostProbe::new);
            cx.new(|_| PanelHarness { panel, probe })
        })
        .await
        .map_err(|error| format!("打开 base-ui 窗口失败：{error}"))?;
    wait_status(
        cx,
        base_ui_handle,
        NshPanelStatus::Ready,
        Duration::from_secs(6),
    )
    .await?;
    assert!(
        panel_boundary(cx, base_ui_handle)?.is_none(),
        "完整 nsh/base 组件夹具不应出现加载错误：{:?}",
        panel_boundary(cx, base_ui_handle)?
    );
    let (base_ui_colors, _, _) = render_color_count(cx, base_ui_handle).await?;
    assert!(base_ui_colors >= 4);
    update_window_only(cx, base_ui_handle, |window, _| window.remove_window())?;
    checks.push(Check::pass(
        "真实 nsh/base 完整组件加载回归",
        format!(
            "默认启动路径加载编译自 TSX 的 Toast/ToastStack/Select/Editor 夹具为 Ready，采样颜色 {base_ui_colors}"
        ),
    ));

    // 宿主额外注册的 p13/extra UI 集与完整 base 集并存，真实 JS 导入 nextTick 成功。
    let extra_ui_root = workspace.root().join("extra-ui-plugin");
    fs::create_dir_all(extra_ui_root.join("dist"))
        .map_err(|error| format!("创建 extra-ui 夹具目录失败：{error}"))?;
    fs::create_dir_all(extra_ui_root.join("data"))
        .map_err(|error| format!("创建 extra-ui 数据目录失败：{error}"))?;
    fs::write(extra_ui_root.join("dist/main.js"), fixture_extra_ui_js())
        .map_err(|error| format!("写入 extra-ui 夹具失败：{error}"))?;
    let mut extra_ui_descriptor = manager
        .resolve_plugin_runtime(PLUGIN_ID)
        .map_err(|error| format!("解析 extra-ui 描述符失败：{error}"))?;
    extra_ui_descriptor.root_dir = extra_ui_root.clone();
    extra_ui_descriptor.entry_path = Some(extra_ui_root.join("dist/main.js"));
    extra_ui_descriptor.data_dir = extra_ui_root.join("data");
    let runtime_extra_ui = runtime.clone();
    let extra_ui_handle = cx
        .open_window(window_options(), move |window, cx| {
            let panel = cx.new(|cx| {
                NshPanel::open(
                    runtime_extra_ui.clone(),
                    extra_ui_descriptor.clone(),
                    NshLaunch::empty("panel"),
                    NshPanelOptions::visible(),
                    window,
                    cx,
                )
                .expect("打开 extra-ui 面板")
            });
            let probe = cx.new(HostProbe::new);
            cx.new(|_| PanelHarness { panel, probe })
        })
        .await
        .map_err(|error| format!("打开 extra-ui 窗口失败：{error}"))?;
    wait_status(
        cx,
        extra_ui_handle,
        NshPanelStatus::Ready,
        Duration::from_secs(6),
    )
    .await?;
    assert!(
        panel_boundary(cx, extra_ui_handle)?.is_none(),
        "额外 UI 集应与完整 base 合并保留：{:?}",
        panel_boundary(cx, extra_ui_handle)?
    );
    let configured_after = configured_nsh_ui_sets();
    assert_eq!(
        configured_after.first().and_then(|set| set.specifier()),
        Some("nsh/base")
    );
    assert!(
        configured_after
            .iter()
            .any(|set| set.specifier() == Some("p13/extra")),
        "多次面板启动后额外 UI 集仍须保留"
    );
    update_window_only(cx, extra_ui_handle, |window, _| window.remove_window())?;
    checks.push(Check::pass(
        "其它已注册 UI 集不被覆盖",
        "p13/extra 与完整 nsh/base 合并注册；真实 JS 导入 nextTick 成功并 Ready",
    ));

    // P11 撤权同步停止面板；旧实例回调拒绝且不可直接 show。
    runtime.clear_logs();
    let writes_before_revoke = services.write_count();
    manager
        .revoke_permission(PLUGIN_ID, "clipboard.write")
        .map_err(|error| format!("撤权失败：{error}"))?;
    wait_status(cx, handle, NshPanelStatus::Stopped, Duration::from_secs(4)).await?;
    assert_eq!(
        runtime
            .instance_status(recovered.instance_id.as_str())
            .map(|state| state.0),
        Some(InstanceStatus::Stopped)
    );
    let stale = runtime.dispatch_host_call(
        recovered.instance_id.as_str(),
        call_payload(
            &recovered,
            902,
            "clipboard.writeText",
            json!({"text": "stale", "sensitive": false}),
        ),
    );
    assert_eq!(stale.status, HostCallResultStatus::Error);
    assert_eq!(
        stale.error.as_ref().map(|error| error.code),
        Some(ErrorCode::Unavailable)
    );
    assert_eq!(services.write_count(), writes_before_revoke);
    let show_error = with_panel(cx, handle, |panel, window, cx| {
        panel.show(window, cx).map_err(|error| error.kind())
    })
    .map_err(|error| format!("已停止面板 show 调用异常：{error}"))?;
    assert!(matches!(show_error, Err(NshErrorKind::InstanceStopped)));
    let stopped_reason = runtime
        .instance_status(recovered.instance_id.as_str())
        .and_then(|(_, reason)| reason);
    assert_eq!(stopped_reason, Some(NshStopReason::PermissionRevoked));
    checks.push(Check::pass(
        "P11 撤权停止与旧回调拒绝",
        "停用后状态 Stopped(PermissionRevoked)；旧 HostCall 返回 unavailable；show 返回 instance-stopped",
    ));

    // 关闭窗口后确认引擎线程回到基线。
    update_window_only(cx, handle, |window, _| window.remove_window())?;
    let final_threads =
        wait_engine_threads_at_most(cx, baseline_threads, Duration::from_secs(5)).await;
    assert!(
        final_threads <= baseline_threads,
        "关闭后 nsh-engine 线程未释放：{} > {}",
        final_threads,
        baseline_threads
    );
    checks.push(Check::pass(
        "关闭后引擎线程释放",
        format!(
            "nsh-engine 线程基线={} 回收后={} 最终={}",
            baseline_threads, after_reclaim_threads, final_threads
        ),
    ));

    let pass = checks.iter().all(|check| check.pass);
    Ok(Report {
        mode: "p13-real-window-private-desktop".to_owned(),
        crate_version: runba_nsh_runtime::CRATE_VERSION.to_owned(),
        window_desktop: private_desktop::current_desktop_name()
            .unwrap_or_else(|| "unknown".to_owned()),
        checks,
        pass,
    })
}

/// 写出验收报告；写入失败返回错误让子进程非零退出，避免旧报告被误认。
fn write_report(path: &PathBuf, report: &Report) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("创建报告目录失败：{error}"))?;
    }
    let bytes =
        serde_json::to_vec_pretty(report).map_err(|error| format!("序列化报告失败：{error}"))?;
    fs::write(path, bytes).map_err(|error| format!("写入报告失败：{error}"))
}

/// 在私有桌面子进程主线程启动 GPUI 应用并执行真实窗口验收。
fn run_child() {
    let outcome: Arc<Mutex<Option<Result<Report, String>>>> = Arc::new(Mutex::new(None));
    let outcome_for_run = outcome.clone();
    gpui_kit::application().run(move |cx| {
        let outcome = outcome_for_run.clone();
        cx.spawn(async move |cx| {
            let result = run_all(cx).await;
            *outcome
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
            cx.update(|app| app.quit());
        })
        .detach();
    });
    let result = outcome
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
        .unwrap_or_else(|| Err("GPUI 提前退出，未产生验收结果".to_owned()));
    match result {
        Ok(report) => {
            let report_path = std::env::var_os("RUNBA_P13_REPORT")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("../../target/p13-acceptance.json")
                });
            if let Err(error) = write_report(&report_path, &report) {
                eprintln!("P13 报告写入失败：{error}");
                std::process::exit(1);
            }
            println!(
                "P13 acceptance: {}",
                if report.pass { "PASS" } else { "FAIL" }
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
        Err(error) => {
            eprintln!("P13 真实窗口验收失败：{error}");
            std::process::exit(1);
        }
    }
}

/// 私有桌面隔离：父进程创建私有桌面并把当前测试二进制子进程放到该桌面执行。
mod private_desktop {
    use super::*;

    /// 查询当前线程桌面名，确认验收确实运行在隔离桌面而非用户桌面。
    pub fn current_desktop_name() -> Option<String> {
        // SAFETY: 只查询当前线程桌面的只读对象名，缓冲区为栈上定长 UTF-16。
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

    /// 转为 NUL 结尾 UTF-16，供 Win32 W 接口安全使用。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 按 Windows 命令行规则转义参数，避免路径空格/引号改变子进程参数。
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

    /// 创建私有桌面并把测试二进制子进程放到该桌面执行，退出后清理桌面句柄。
    pub fn run_child_on_private_desktop() -> Result<u32, String> {
        let exe = std::env::current_exe().map_err(|error| format!("获取自身路径失败：{error}"))?;
        let desktop_name = format!("RunbaP13-{}", std::process::id());
        let desktop_wide = wide(&desktop_name);
        // SAFETY: 创建独立桌面对象，参数均为有效 NUL 结尾 UTF-16 指针或空指针。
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
            // SAFETY: desktop 只在此处关闭一次。
            unsafe {
                CloseDesktop(desktop);
            }
            result
        };

        let mut command_line = quote_arg(exe.as_os_str());
        for arg in [
            "--exact",
            "private_desktop_child",
            "--ignored",
            "--nocapture",
        ] {
            command_line.push(' ');
            command_line.push_str(arg);
        }
        let mut cmdline_wide = wide(&command_line);
        // SAFETY: 仅设置子进程桌面标记，不触碰用户桌面或系统配置。
        unsafe {
            std::env::set_var("RUNBA_P13_ON_PRIVATE_DESKTOP", "1");
        }
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: 命令行以 NUL 结尾且可写；STARTUPINFOW 已填 cb 与 lpDesktop；
        // 不继承句柄、不激活桌面，仅把子进程放到私有桌面。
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

/// 顶层入口：在私有桌面执行真实窗口验收子进程并检查退出码。
#[test]
fn real_window_private_desktop() {
    let code = private_desktop::run_child_on_private_desktop().expect("启动私有桌面子进程");
    assert_eq!(code, 0, "私有桌面真实窗口验收子进程失败（退出码 {code}）");
}

/// 仅供父进程在私有桌面调起的真实窗口验收子测试，正常测试列表忽略。
#[test]
#[ignore]
fn private_desktop_child() {
    if std::env::var("RUNBA_P13_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        eprintln!("跳过：只有父进程可把本测试放到私有桌面运行");
        return;
    }
    let desktop = private_desktop::current_desktop_name().unwrap_or_default();
    assert!(
        desktop.starts_with("RunbaP13-"),
        "P13 验收拒绝在非隔离桌面 `{desktop}` 运行"
    );
    run_child();
}
