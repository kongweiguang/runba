// @author kongweiguang

//! P21c 真实桌面闭环验收（Windows 私有桌面）。
//!
//! 在隔离临时根内启动真实 `LauncherRuntime` + `LivePlugins`（唯一 P11/P12/P13
//! 引擎、P16 插件中心、P21 设置窗口、P06 存储与 P07 索引），验证：
//! - P17k 原生绑定在 Test 环境显式拒绝系统能力；
//! - 用户显式拖入文件/图片由桌面签发受控句柄交给脚本插件，不泄露真实路径；
//! - P21b 候选随真实索引/插件/自定义命令刷新，自定义命令与独立快捷键真实执行；
//! - 额外索引目录/忽略规则、字号/密度/动效/ theme/语言/隐私/开机启动即时生效；
//! - 设置失败（开机启动注入失败）回滚持久化并显示错误反馈；
//! - 完整数据库备份恢复重建桌面组合并恢复设置与可用性。
//!
//! 所有窗口只创建在 `RunbaP21C-*` 私有桌面，不切换用户桌面、不读写真实剪贴板、
//! 不修改系统开机项、不访问网络、不做系统跟踪或提权。

#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Check {
    name: String,
    pass: bool,
    detail: String,
}

impl Check {
    fn pass(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: true,
            detail: detail.into(),
        }
    }

    fn fail(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: false,
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Report {
    mode: String,
    os: String,
    arch: String,
    window_desktop: String,
    data_scope: String,
    crate_version: String,
    checks: Vec<Check>,
    pass: bool,
}

#[derive(Clone)]
struct Args {
    report: PathBuf,
}

/// 解析 `--report` 参数；未知参数立即拒绝，避免写错报告路径。
fn parse_args() -> Result<Args, String> {
    let mut report = PathBuf::from("target/p21-acceptance.json");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--report" => {
                report = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--report 缺少文件路径".to_owned())?,
                );
            }
            "--help" | "-h" => return Err("help".to_owned()),
            other => return Err(format!("未知参数：{other}")),
        }
    }
    Ok(Args { report })
}

/// 构造最小合法 Windows `.lnk`；只写入隔离应用目录，供真实 P07 索引发现。
#[cfg(windows)]
fn write_lnk(directory: &Path, stem: &str, target: &Path, args: &str, icon: &Path) -> PathBuf {
    let target = target.to_string_lossy().into_owned();
    let icon = icon.to_string_lossy().into_owned();
    let flags = 0x0000_0002u32 | 0x0000_0080u32 | 0x0000_0020u32 | 0x0000_0040u32;
    let mut header = vec![0u8; 0x4C];
    header[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
    header[4..20].copy_from_slice(&[
        0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x46,
    ]);
    header[20..24].copy_from_slice(&flags.to_le_bytes());
    let mut info = vec![0u8; 0x24];
    let mut data = Vec::new();
    for unit in target.encode_utf16() {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    data.extend_from_slice(&0u16.to_le_bytes());
    let suffix_offset = 0x24u32 + data.len() as u32;
    data.extend_from_slice(&0u16.to_le_bytes());
    let info_size = (0x24 + data.len()) as u32;
    info[0..4].copy_from_slice(&info_size.to_le_bytes());
    info[4..8].copy_from_slice(&0x24u32.to_le_bytes());
    info[8..12].copy_from_slice(&1u32.to_le_bytes());
    info[16..20].copy_from_slice(&0x24u32.to_le_bytes());
    info[24..28].copy_from_slice(&suffix_offset.to_le_bytes());
    info[28..32].copy_from_slice(&0x24u32.to_le_bytes());
    info[32..36].copy_from_slice(&suffix_offset.to_le_bytes());
    info.extend_from_slice(&data);
    let mut strings = Vec::new();
    let mut push_string = |value: &str| {
        let units: Vec<u16> = value.encode_utf16().collect();
        strings.extend_from_slice(&(units.len() as u16).to_le_bytes());
        for unit in units {
            strings.extend_from_slice(&unit.to_le_bytes());
        }
    };
    push_string(args);
    push_string(&icon);
    let mut bytes = header;
    bytes.extend_from_slice(&info);
    bytes.extend_from_slice(&strings);
    let path = directory.join(format!("{stem}.lnk"));
    fs::write(&path, bytes).expect("写入隔离快捷方式");
    path
}

/// 用真实 Deflate ZIP 写出测试 `.runba` 包；只写临时隔离根。
fn write_runba_package(
    root: &Path,
    name: &str,
    manifest: &serde_json::Value,
    files: &[(&str, &[u8])],
) -> Result<PathBuf, String> {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let manifest_bytes = serde_json::to_vec(manifest).map_err(|error| error.to_string())?;
    writer
        .start_file("plugin.json", options)
        .map_err(|error| format!("写清单失败：{error}"))?;
    writer
        .write_all(&manifest_bytes)
        .map_err(|error| format!("写清单内容失败：{error}"))?;
    for (path, bytes) in files {
        writer
            .start_file(*path, options)
            .map_err(|error| format!("写包内文件 {path} 失败：{error}"))?;
        writer
            .write_all(bytes)
            .map_err(|error| format!("写包内文件内容 {path} 失败：{error}"))?;
    }
    let bytes = writer
        .finish()
        .map_err(|error| format!("完成 ZIP 失败：{error}"))?
        .into_inner();
    let path = root.join(name);
    fs::write(&path, bytes).map_err(|error| format!("写入测试包失败：{error}"))?;
    Ok(path)
}

/// 定位已构建的 `runba-script-worker` sidecar；缺失时给出构建命令。
fn resolve_script_worker() -> Result<PathBuf, String> {
    let exe_name = format!("runba-script-worker{}", std::env::consts::EXE_SUFFIX);
    if let Some(configured) = std::env::var_os("RUNBA_SCRIPT_WORKER") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Ok(path);
        }
    }
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR") {
        for profile in ["debug", "release"] {
            let candidate = PathBuf::from(&target_dir).join(profile).join(&exe_name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    let current =
        std::env::current_exe().map_err(|error| format!("获取当前程序路径失败：{error}"))?;
    let mut directory = current.parent();
    for _ in 0..5 {
        let dir = directory.ok_or_else(|| "无法推导 target 目录".to_owned())?;
        let candidate = dir.join(&exe_name);
        if candidate.is_file() {
            return Ok(candidate);
        }
        directory = dir.parent();
    }
    Err("找不到 runba-script-worker：请先构建 cargo build --offline -p runba-script-runtime --bin runba-script-worker".to_owned())
}

/// 定位真实 `runba` 二进制；使用其 toggle IPC 重新打开隐藏启动器。
fn resolve_runba_exe() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_runba") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
    }
    let current =
        std::env::current_exe().map_err(|error| format!("获取当前程序路径失败：{error}"))?;
    let profile_dir = current
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| "无法推导 target 配置目录".to_owned())?;
    let candidate = profile_dir.join(if cfg!(windows) { "runba.exe" } else { "runba" });
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err(format!(
            "找不到真实 runba 二进制：请先执行 cargo build --offline -p runba-desktop --bin runba（期望 {}）",
            candidate.display()
        ))
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("P21c 真实私有桌面验收当前只在 Windows 主机运行");
    std::process::exit(2);
}

#[cfg(windows)]
mod windows_harness {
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
        let mut result = String::from("\"");
        let mut backslashes = 0usize;
        for ch in text.chars() {
            if ch == '\\' {
                backslashes += 1;
            } else if ch == '"' {
                result.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                result.push('"');
                backslashes = 0;
            } else {
                result.extend(std::iter::repeat_n('\\', backslashes));
                result.push(ch);
                backslashes = 0;
            }
        }
        result.extend(std::iter::repeat_n('\\', backslashes * 2));
        result.push('"');
        result
    }

    /// 读取当前线程所属桌面名，确认验收仅运行在私有桌面。
    pub fn current_desktop_name() -> Option<String> {
        // SAFETY: 只查询当前线程桌面只读对象名到栈上定长 UTF-16 缓冲区。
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

    /// 创建私有桌面并重启自身到该桌面，等待退出码后关闭桌面。
    pub fn run_on_private_desktop() -> Result<u32, String> {
        let exe = std::env::current_exe().map_err(|error| format!("获取自身路径失败：{error}"))?;
        let desktop_name = format!("RunbaP21C-{}", std::process::id());
        let desktop_wide = wide(&desktop_name);
        // SAFETY: CreateDesktopW 创建独立桌面对象，不影响当前用户桌面。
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
        let mut command_line = quote_arg(exe.as_os_str());
        for arg in std::env::args_os().skip(1) {
            command_line.push(' ');
            command_line.push_str(&quote_arg(&arg));
        }
        let mut cmdline_wide = wide(&command_line);
        // SAFETY: 只标记当前验收子进程处于私有桌面。
        unsafe {
            std::env::set_var("RUNBA_P21C_ON_PRIVATE_DESKTOP", "1");
            std::env::set_var("RUNBA_P21C_DESKTOP_NAME", &desktop_name);
        }
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: 命令行可写且以 NUL 结尾，子进程在新桌面启动。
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
            let error = std::io::Error::last_os_error();
            // SAFETY: desktop 由本函数创建，仅关闭一次。
            unsafe { CloseDesktop(desktop) };
            return Err(format!("CreateProcessW 失败：{error}"));
        }
        // SAFETY: 等待子进程结束后读取退出码并关闭句柄与私有桌面。
        let code = unsafe {
            WaitForSingleObject(process.hProcess, INFINITE);
            let mut code = 1u32;
            GetExitCodeProcess(process.hProcess, &mut code);
            CloseHandle(process.hThread);
            CloseHandle(process.hProcess);
            CloseDesktop(desktop);
            code
        };
        Ok(code)
    }
}

#[cfg(windows)]
fn run_client(exe: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(exe)
        .args(args)
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|error| format!("启动 runba 客户端失败：{error}"))
}

#[cfg(windows)]
mod acceptance {
    use super::*;

    use std::sync::Arc;
    use std::time::Instant;

    use base64::Engine as _;
    use gpui_kit::{
        App, AppContext as _, AsyncApp, Keystroke, Modifiers, MouseButton, MouseDownEvent,
        MouseUpEvent, PlatformInput, Render, Window, WindowHandle, point, px,
    };
    use runba_app_index::IndexConfig;
    use runba_desktop::launcher::{
        LauncherRuntime, LauncherStartOptions, LivePlugins, SystemAction,
    };
    use runba_infrastructure::{BackupInfo, StorageEnvironment, StoragePaths};
    use runba_launcher_view::{ContextKind, LauncherContext, ThemeKind};
    use runba_platform::SessionConfig;
    use runba_plugin_center::PluginCenterView;
    use runba_settings_view::{
        CommandTab, FieldId, FontSize, IconDensity, LanguageSetting, MotionSetting, NoticeKind,
        SettingsPage, SettingsState, SettingsView, ThemeSetting, WindowWidth,
    };

    const PLUGIN_ID: &str = "dev.runba.p21.script";
    const PLUGIN_COMMAND: &str = "plugin:dev.runba.p21.script:read";

    static STAGE: std::sync::OnceLock<std::sync::Mutex<String>> = std::sync::OnceLock::new();

    /// 记录验收当前阶段，便于超时错误直接定位；只写测试进程日志。
    fn mark(stage: &str) {
        *STAGE
            .get_or_init(|| std::sync::Mutex::new(String::new()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = stage.to_owned();
        eprintln!("[p21c] {stage}");
    }

    /// 当前验收阶段名称，供超时错误附加诊断。
    fn current_stage() -> String {
        STAGE
            .get_or_init(|| std::sync::Mutex::new(String::new()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 保持主循环 tick 推进并让后台任务完成。
    async fn tick_once(cx: &mut AsyncApp, session: &mut LauncherRuntime) -> Result<(), String> {
        let tick = session.tick(cx).await?;
        if tick.quit_requested {
            return Err("验收期间收到意外退出请求".to_owned());
        }
        Ok(())
    }

    /// 推进若干帧。
    async fn pump(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        frames: usize,
    ) -> Result<(), String> {
        for _ in 0..frames {
            tick_once(cx, session).await?;
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
        Ok(())
    }

    /// 有界等待状态条件。
    async fn wait_until(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        timeout: Duration,
        mut condition: impl FnMut(&LauncherRuntime) -> bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            tick_once(cx, session).await?;
            if condition(session) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "等待真实启动器状态超时（stage={}）",
                    current_stage()
                ));
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    }

    /// 通用异步条件等待，同时驱动 GPUI tick。
    async fn wait_for<T>(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        timeout: Duration,
        mut probe: impl FnMut(&mut AsyncApp, &mut LauncherRuntime) -> Result<Option<T>, String>,
    ) -> Result<T, String> {
        let deadline = Instant::now() + timeout;
        loop {
            tick_once(cx, session).await?;
            if let Some(value) = probe(cx, session)? {
                return Ok(value);
            }
            if Instant::now() >= deadline {
                let launch_error = cx.update(|app| {
                    session
                        .view()
                        .read(app)
                        .controller()
                        .launch_error()
                        .map(|error| format!("{}: {}", error.title, error.reason))
                });
                let workers = session
                    .live_plugins()
                    .and_then(|live| live.engine())
                    .map(|engine| engine.script_runtime().worker_count())
                    .unwrap_or(usize::MAX);
                return Err(format!(
                    "等待异步状态超时（stage={} error_item={:?} launch_error={:?} workers={} recent={:?}）",
                    current_stage(),
                    session.current_error_item(),
                    launch_error,
                    workers,
                    session.state().recent_ids
                ));
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    }

    /// 在窗口更新闭包中操作窗口（不嵌套读取视图）。
    fn with_window<R, T: 'static + Render>(
        cx: &mut AsyncApp,
        window: WindowHandle<T>,
        f: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> Result<R, String> {
        cx.update(|app| app.update_window(window.into(), |_, window, cx| f(window, cx)))
            .map_err(|error| format!("窗口更新失败：{error}"))
    }

    /// 在独立 App 更新中更新窗口根视图，避免嵌套 window 表移除错误。
    fn update_view<R, T: 'static + Render>(
        cx: &mut AsyncApp,
        window: WindowHandle<T>,
        f: impl FnOnce(&mut T, &mut Window, &mut gpui_kit::Context<T>) -> R,
    ) -> Result<R, String> {
        cx.update(|app| {
            window
                .update(app, |view, window, cx| f(view, window, cx))
                .map_err(|error| format!("更新窗口失败：{error}"))
        })
    }

    /// 读取窗口根视图；独立更新而不是嵌套在窗口更新内。
    fn read_view<R, T: 'static + Render>(
        cx: &mut AsyncApp,
        window: WindowHandle<T>,
        f: impl FnOnce(&T) -> Result<R, String>,
    ) -> Result<R, String> {
        cx.update(|app| {
            let view = window
                .read(app)
                .map_err(|error| format!("读取窗口失败：{error}"))?;
            f(view)
        })
    }

    /// 派发真实按键事件。
    fn dispatch_key<T: 'static + Render>(
        cx: &mut AsyncApp,
        window: WindowHandle<T>,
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
        with_window(cx, window, |window, cx| {
            window.dispatch_keystroke(keystroke, cx)
        })
    }

    /// 派发真实鼠标点击。
    fn click_at<T: 'static + Render>(
        cx: &mut AsyncApp,
        window: WindowHandle<T>,
        x: f32,
        y: f32,
    ) -> Result<(), String> {
        let position = point(px(x), px(y));
        with_window(cx, window, |window, cx| {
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
        })
    }

    /// 通过后台 IPC 客户端重新打开隐藏启动器，同时持续 tick 主循环。
    async fn reopen_launcher(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        runba_exe: &Path,
        profile: &str,
    ) -> Result<(), String> {
        let exe = runba_exe.to_path_buf();
        let profile = profile.to_owned();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(run_client(&exe, &["toggle", "--profile", &profile]));
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            tick_once(cx, session).await?;
            if session.window().is_some() && session.status().visible {
                return Ok(());
            }
            match receiver.try_recv() {
                Ok(Ok(output)) if !output.status.success() => {
                    return Err(format!(
                        "runba toggle 失败：{}",
                        String::from_utf8_lossy(&output.stderr)
                    ));
                }
                Ok(Err(error)) => return Err(error),
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err("等待 runba toggle 重新打开启动器超时".to_owned());
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    }

    /// 通过公开视图方法设置查询并等待后端处理帧。
    async fn set_query(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        query: &str,
    ) -> Result<(), String> {
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.set_query_text(query, cx));
        });
        pump(cx, session, 3).await
    }

    /// 通过真实品牌菜单打开插件中心。
    async fn open_center_via_menu(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
    ) -> Result<WindowHandle<PluginCenterView>, String> {
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.open_brand_menu(cx));
        });
        pump(cx, session, 2).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_until(cx, session, Duration::from_secs(15), |session| {
            session.plugin_center_window().is_some()
        })
        .await?;
        pump(cx, session, 3).await?;
        session
            .plugin_center_window()
            .ok_or_else(|| "插件中心窗口未打开".to_owned())
    }

    /// 插件中心状态摘要：后台作业、确认弹层、目标插件状态与提示。
    type CenterSummary = (bool, bool, Option<String>, Option<(String, String)>);

    /// 读取插件中心真实状态摘要。
    fn center_summary(
        cx: &mut AsyncApp,
        window: WindowHandle<PluginCenterView>,
    ) -> Result<CenterSummary, String> {
        read_view(cx, window, |view| {
            let state = view.state();
            Ok((
                state.job.is_some(),
                state.confirmation.is_some(),
                state
                    .installed
                    .iter()
                    .find(|details| details.summary.id == PLUGIN_ID)
                    .map(|details| {
                        format!(
                            "{}@{}:{}",
                            details.summary.id,
                            details.summary.version,
                            details.summary.state.as_str()
                        )
                    }),
                state
                    .notice
                    .as_ref()
                    .map(|notice| (notice.title.clone(), notice.message.clone())),
            ))
        })
    }

    /// 在插件中心导入本地包并等待权限确认弹层。
    async fn import_in_center(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        center: WindowHandle<PluginCenterView>,
        path: PathBuf,
    ) -> Result<Vec<String>, String> {
        cx.update(|app| {
            center.update(app, |view, _window, cx| {
                view.import_local_path(path, cx);
            })
        })
        .map_err(|error| format!("触发本地导入失败：{error}"))?;
        wait_for(cx, session, Duration::from_secs(15), |cx, _session| {
            let summary = center_summary(cx, center)?;
            if summary.1 {
                Ok(Some(summary))
            } else if !summary.0 && summary.3.is_some() {
                Err(format!("导入未进入确认弹层：{:?}", summary.3))
            } else {
                Ok(None)
            }
        })
        .await?;
        read_view(cx, center, |view| {
            let confirm = view
                .state()
                .confirmation
                .as_ref()
                .ok_or_else(|| "确认弹层已关闭".to_owned())?;
            if confirm.report.manifest.id.as_str() != PLUGIN_ID {
                return Err(format!(
                    "预检插件 ID 不符：{}",
                    confirm.report.manifest.id.as_str()
                ));
            }
            Ok(confirm
                .report
                .permissions
                .iter()
                .map(|permission| permission.permission.clone())
                .collect())
        })
    }

    /// 确认当前安装并等待后台作业结束。
    async fn confirm_in_center(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        center: WindowHandle<PluginCenterView>,
    ) -> Result<(), String> {
        cx.update(|app| {
            center.update(app, |view, _window, cx| {
                view.confirm_install(cx);
            })
        })
        .map_err(|error| format!("触发确认安装失败：{error}"))?;
        wait_for(cx, session, Duration::from_secs(20), |cx, _session| {
            let summary = center_summary(cx, center)?;
            if !summary.0 && !summary.1 {
                Ok(Some(summary))
            } else {
                Ok(None)
            }
        })
        .await?;
        Ok(())
    }

    /// 点击插件中心返回按钮关闭窗口并等待启动器显示。
    async fn close_center_via_button(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        center: WindowHandle<PluginCenterView>,
    ) -> Result<(), String> {
        click_at(cx, center, 28.0, 29.0)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.plugin_center_window().is_none()
                && session.window().is_some()
                && session.status().visible
        })
        .await?;
        pump(cx, session, 4).await
    }

    /// 通过真实品牌菜单向下选择“设置”并回车打开设置窗口。
    async fn open_settings_via_menu(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
    ) -> Result<WindowHandle<SettingsView>, String> {
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.open_brand_menu(cx));
        });
        pump(cx, session, 2).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "down", None, false, false, false)?;
        pump(cx, session, 1).await?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_until(cx, session, Duration::from_secs(15), |session| {
            session.settings_view_entity().is_some()
        })
        .await?;
        let window = session
            .settings_view_window()
            .ok_or_else(|| "设置窗口未打开".to_owned())?;
        pump(cx, session, 4).await?;
        Ok(window)
    }

    /// 等待设置视图后台任务完成并返回最新提示、忙碌状态与状态快照。
    async fn wait_settings_idle(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        window: WindowHandle<SettingsView>,
    ) -> Result<(Option<(NoticeKind, String, String)>, SettingsState), String> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            tick_once(cx, session).await?;
            let busy = read_view(cx, window, |view| Ok(view.busy()))?;
            if !busy {
                pump(cx, session, 3).await?;
                let (notice_after, state_after) = read_view(cx, window, |view| {
                    Ok((
                        view.notice().map(|notice| {
                            (notice.kind, notice.title.clone(), notice.message.clone())
                        }),
                        view.state().clone(),
                    ))
                })?;
                return Ok((notice_after, state_after));
            }
            if Instant::now() >= deadline {
                return Err("等待设置后台任务结束超时".to_owned());
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    }

    /// 运行真实插件动作，读取其写入隔离存储的结果 JSON。
    fn read_plugin_result(paths: &StoragePaths) -> Result<serde_json::Value, String> {
        let storage_path = paths
            .plugin_data_dir()
            .join(PLUGIN_ID)
            .join("data")
            .join("runtime-host")
            .join("storage.json");
        let raw = fs::read_to_string(&storage_path).map_err(|error| {
            format!(
                "读取插件结果存储失败（{}）：{error}",
                storage_path.display()
            )
        })?;
        let outer: serde_json::Value =
            serde_json::from_str(&raw).map_err(|error| format!("解析插件存储失败：{error}"))?;
        let text = outer
            .get("result")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "插件存储缺少 result 字段".to_owned())?;
        serde_json::from_str(text).map_err(|error| format!("解析插件结果 JSON 失败：{error}"))
    }

    /// 等待动作记录中出现指定预期动作，同时驱动主循环 tick。
    async fn wait_action(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        expected: impl Fn(&SystemAction) -> bool,
    ) -> Result<SystemAction, String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            tick_once(cx, session).await?;
            let live = session
                .live_plugins()
                .ok_or_else(|| "LivePlugins 不存在".to_owned())?;
            let actions = live.system_port().recorded_actions();
            if let Some(action) = actions.into_iter().rev().find(|action| expected(action)) {
                return Ok(action);
            }
            if Instant::now() >= deadline {
                return Err("等待自定义命令真实动作超时".to_owned());
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    }

    /// 记录一条检查结果。
    fn record(checks: &mut Vec<Check>, name: &str, passed: bool, detail: impl Into<String>) {
        if passed {
            checks.push(Check::pass(name, detail));
        } else {
            checks.push(Check::fail(name, detail));
        }
    }

    /// 私有桌面内真实桌面闭环验收主流程。
    pub async fn run_in_process(
        cx: &mut AsyncApp,
        root: &Path,
        runba_exe: &Path,
    ) -> Result<Vec<Check>, String> {
        let mut checks = Vec::new();
        let apps = root.join("apps");
        let extra_dir = root.join("extra-apps");
        fs::create_dir_all(&apps).map_err(|error| format!("创建 apps 失败：{error}"))?;
        fs::create_dir_all(&extra_dir).map_err(|error| format!("创建 extra-apps 失败：{error}"))?;
        let icon_path = root.join("fixture-icon.png");
        let icon_bytes: &[u8] = include_bytes!("../../launcher-view/assets/icons/calculator.png");
        fs::write(&icon_path, icon_bytes).map_err(|error| format!("写图标失败：{error}"))?;
        let target =
            std::env::current_exe().map_err(|error| format!("当前程序路径失败：{error}"))?;
        write_lnk(&apps, "P21 Real App", &target, "", &icon_path);
        write_lnk(&extra_dir, "P21 Extra App", &target, "", &icon_path);
        let file_dir = root.join("secret-folder");
        fs::create_dir_all(&file_dir).map_err(|error| format!("创建文件目录失败：{error}"))?;
        let file_path = file_dir.join("p21-note.txt");
        fs::write(&file_path, b"p21-file-content")
            .map_err(|error| format!("写文本样例失败：{error}"))?;
        let image_path = root.join("p21-image.png");
        fs::write(&image_path, icon_bytes).map_err(|error| format!("写图片样例失败：{error}"))?;

        let package = write_runba_package(
            root,
            "p21-script.runba",
            &serde_json::json!({
                "schemaVersion": 1,
                "id": PLUGIN_ID,
                "name": "P21 安全读取",
                "version": "1.0.0",
                "description": "P21 受控文件/图片句柄与隔离能力验证",
                "author": "Runba Test",
                "license": "MIT",
                "apiVersion": 1,
                "minHostVersion": "1.0.0",
                "platforms": ["windows", "macos", "linux"],
                "runtime": "script",
                "entry": "dist/main.js",
                "commands": [{
                    "id": "read",
                    "title": "P21 文件读取",
                    "keywords": ["p21file", "p21read"],
                    "accepts": ["file", "image"],
                    "mode": "action",
                    "permissions": ["files.open", "storage", "clipboard.read"]
                }],
                "permissions": ["files.open", "storage", "clipboard.read"]
            }),
            &[(
                "dist/main.js",
                br#"globalThis.runbaMain = async function (request) {
  var ctx = request.context || {};
  var handle = ctx.handle || null;
  var out = {
    kind: ctx.kind || "",
    hasHandle: !!(handle && handle.id),
    handleKind: handle && handle.kind ? handle.kind : "",
    name: handle && handle.name ? handle.name : "",
    contextJson: JSON.stringify(ctx)
  };
  try {
    if (ctx.kind === "image") {
      var img = await globalThis.runbaHost.call("files.readBytes", { handleId: handle.id, maxBytes: 64 });
      out.base64 = img.base64;
      out.truncated = !!img.truncated;
      out.size = img.size;
    } else {
      var file = await globalThis.runbaHost.call("files.readText", { handleId: handle.id, maxBytes: 4096 });
      out.text = file.text;
      out.size = file.size;
    }
  } catch (e) {
    out.readError = (e && (e.code || e.message)) || String(e);
  }
  try {
    await globalThis.runbaHost.call("clipboard.readText", {});
    out.clipboard = "allowed";
  } catch (e) {
    out.clipboard = (e && (e.code || e.message)) || "error";
  }
  await globalThis.runbaHost.call("storage.set", { key: "result", value: JSON.stringify(out) });
  return { kind: "text", text: "P21-DONE" };
};"#,
            )],
        )?;

        let paths = StoragePaths::under_root(StorageEnvironment::Test, root)
            .map_err(|error| format!("构造隔离存储路径失败：{error}"))?;
        let profile = format!("p21c-gui-{}", std::process::id());
        let shortcut = "Ctrl+Alt+Shift+F11";
        let session_config = SessionConfig {
            profile: profile.clone(),
            shortcut: shortcut.to_owned(),
            show_on_start: true,
            logical_width: 800.0,
            logical_height: 560.0,
            product_version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        let options = LauncherStartOptions {
            session: session_config,
            show_when_ready: true,
            storage_paths: paths.clone(),
            index_config: IndexConfig::only_directories([apps.clone()]),
            refresh_interval: Duration::from_secs(30),
            theme: ThemeKind::Dark,
            integration: Arc::new(LivePlugins::new()),
        };
        let mut session = cx.update(|app| LauncherRuntime::start(app, options))?;
        wait_until(cx, &mut session, Duration::from_secs(15), |session| {
            session.ready() && session.window().is_some()
        })
        .await?;
        pump(cx, &mut session, 4).await?;
        let live = session
            .live_plugins()
            .ok_or_else(|| "默认启动未注入 LivePlugins".to_owned())?;
        let system = live.system_port();
        let engine = live.engine().ok_or("PluginHostEngine 未打开")?;

        // 1. 安装真实测试插件（文件/图片读取 + 隔离能力拒绝）。
        mark("install-plugin");
        let center = open_center_via_menu(cx, &mut session).await?;
        let permissions = import_in_center(cx, &mut session, center, package).await?;
        confirm_in_center(cx, &mut session, center).await?;
        wait_for(cx, &mut session, Duration::from_secs(15), |cx, _session| {
            let summary = center_summary(cx, center)?;
            if summary.2.as_deref() == Some("dev.runba.p21.script@1.0.0:active") {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session.catalog().contains_key(PLUGIN_COMMAND)
                && session
                    .catalog()
                    .values()
                    .any(|item| item.title == "P21 Real App")
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "real_plugin_installed_and_commands_indexed",
            permissions.contains(&"files.open".to_owned())
                && permissions.contains(&"clipboard.read".to_owned())
                && session.catalog().contains_key(PLUGIN_COMMAND)
                && session
                    .catalog()
                    .values()
                    .any(|item| item.title == "P21 Real App"),
            format!(
                "permissions={permissions:?} catalog={}",
                session.catalog().len()
            ),
        );
        close_center_via_button(cx, &mut session, center).await?;

        // 2. 打开设置窗口，验证候选名称来自真实索引与插件命令，随后随自定义条目/新增目录刷新。
        mark("open-settings");
        let settings = open_settings_via_menu(cx, &mut session).await?;
        mark("settings-targets-initial");
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, _session| {
            let targets = read_view(cx, settings, |view| Ok(view.available_targets()))?;
            if targets.iter().any(|target| target.name == "P21 Real App")
                && targets.iter().any(|target| target.name == "P21 文件读取")
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let initial_targets = read_view(cx, settings, |view| Ok(view.available_targets()))?;
        record(
            &mut checks,
            "settings_targets_refresh_from_real_index_and_commands",
            initial_targets
                .iter()
                .any(|target| target.name == "P21 Real App")
                && initial_targets
                    .iter()
                    .any(|target| target.name == "P21 文件读取" && target.id == PLUGIN_COMMAND),
            format!(
                "targets={:?}",
                initial_targets
                    .iter()
                    .map(|target| target.name.clone())
                    .collect::<Vec<_>>()
            ),
        );

        // 验收会话使用私有桌面上可注册的全局键；先把已保存的默认 Alt+Space 对齐到
        // 当前实际全局键（后者在部分环境会被系统占用），再测试独立快捷键与失败回滚。
        mark("align-global-shortcut");
        update_view(cx, settings, |view, _window, cx| {
            view.set_global_shortcut(shortcut, cx);
        })?;
        let (notice_global, _) = wait_settings_idle(cx, &mut session, settings).await?;
        record(
            &mut checks,
            "global_shortcut_saved_aligned_with_platform",
            notice_global
                .as_ref()
                .is_some_and(|n| n.0 == NoticeKind::Success)
                && session.status().shortcut.active.as_deref() == Some(shortcut),
            format!(
                "active={:?} notice={:?}",
                session.status().shortcut.active,
                notice_global.as_ref().map(notice_cmd_title)
            ),
        );

        // 2b. 通过设置页插件权限区授予运行时权限（files.open / clipboard.read）。
        mark("grant-runtime-permissions");
        update_view(cx, settings, |view, _window, cx| {
            view.grant_permission(PLUGIN_ID, "files.open", cx);
        })?;
        let (notice_grant_file, _) = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.grant_permission(PLUGIN_ID, "clipboard.read", cx);
        })?;
        let (notice_grant_clip, state_grant) =
            wait_settings_idle(cx, &mut session, settings).await?;
        let permissions_effective = read_view(cx, settings, |view| {
            Ok(view.plugins().iter().any(|plugin| {
                plugin.plugin_id == PLUGIN_ID
                    && plugin.effective
                    && plugin
                        .permissions
                        .iter()
                        .any(|row| row.permission == "files.open" && row.effective)
                    && plugin
                        .permissions
                        .iter()
                        .any(|row| row.permission == "clipboard.read" && row.effective)
            }))
        })?;
        record(
            &mut checks,
            "runtime_permissions_granted_via_settings",
            notice_grant_file
                .as_ref()
                .is_some_and(|n| n.0 == NoticeKind::Success)
                && notice_grant_clip
                    .as_ref()
                    .is_some_and(|n| n.0 == NoticeKind::Success)
                && permissions_effective
                && engine.manager().has_permission(PLUGIN_ID, "files.open")
                && engine.manager().has_permission(PLUGIN_ID, "clipboard.read"),
            format!(
                "effective={permissions_effective} settings_custom_entries={}",
                state_grant.custom.entries.len()
            ),
        );

        // 3. 通过真实设置页添加 Command / WebSearch / TextTemplate 自定义条目。
        mark("add-custom-entries");
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Commands, cx);
            view.select_command_tab(CommandTab::Command, cx);
            view.set_field_text(FieldId::CustomName, "P21 工具", cx);
            view.set_field_text(FieldId::CustomKeyword, "p21cmd", cx);
            view.set_field_text(FieldId::CustomPrimary, "p21-tool", cx);
            view.set_field_text(FieldId::CustomSecondary, "--flag {query}", cx);
            view.add_custom_from_form(cx);
        })?;
        let (notice_cmd, state_cmd) = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.select_command_tab(CommandTab::WebSearch, cx);
            view.set_field_text(FieldId::CustomName, "P21 搜索", cx);
            view.set_field_text(FieldId::CustomKeyword, "p21web", cx);
            view.set_field_text(
                FieldId::CustomPrimary,
                "https://example.com/search?q={query}",
                cx,
            );
            view.add_custom_from_form(cx);
        })?;
        let (notice_web, state_web) = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.select_command_tab(CommandTab::Template, cx);
            view.set_field_text(FieldId::CustomName, "P21 文本", cx);
            view.set_field_text(FieldId::CustomKeyword, "p21txt", cx);
            view.set_field_text(FieldId::CustomPrimary, "note:{query}", cx);
            view.add_custom_from_form(cx);
        })?;
        let (notice_tpl, state_tpl) = wait_settings_idle(cx, &mut session, settings).await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, _session| {
            let targets = read_view(cx, settings, |view| Ok(view.available_targets()))?;
            if targets.iter().any(|target| target.name == "P21 工具")
                && targets.iter().any(|target| target.name == "P21 搜索")
                && targets.iter().any(|target| target.name == "P21 文本")
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "custom_entries_created_and_targets_refreshed",
            notice_cmd
                .as_ref()
                .is_some_and(|n| n.0 == NoticeKind::Success)
                && state_cmd.custom.entries.len() == 1
                && state_web.custom.entries.len() == 2
                && state_tpl.custom.entries.len() == 3
                && session.catalog().contains_key("user:custom:1")
                && session.catalog().contains_key("user:custom:2")
                && session.catalog().contains_key("user:custom:3"),
            format!(
                "entries={:?} notices={:?}/{:?}/{:?}",
                state_tpl
                    .custom
                    .entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect::<Vec<_>>(),
                notice_cmd.as_ref().map(notice_cmd_title),
                notice_web.as_ref().map(notice_cmd_title),
                notice_tpl.as_ref().map(notice_cmd_title),
            ),
        );

        // 4. 独立快捷键绑定自定义条目；随后通过真实 WM_HOTKEY 投递验证执行。
        mark("add-item-shortcut");
        let custom_target_id = read_view(cx, settings, |view| {
            view.available_targets()
                .into_iter()
                .find(|target| target.name == "P21 工具")
                .map(|target| target.id)
                .ok_or_else(|| "候选列表缺少 P21 工具".to_owned())
        })?;
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Shortcuts, cx);
            view.set_field_text(FieldId::ItemId, &custom_target_id, cx);
            view.set_field_text(FieldId::ItemShortcut, "Ctrl+Alt+Shift+F8", cx);
            view.add_item_shortcut_from_fields(cx);
        })?;
        let (notice_shortcut, state_shortcut) =
            wait_settings_idle(cx, &mut session, settings).await?;
        record(
            &mut checks,
            "independent_shortcut_saved_and_registered",
            notice_shortcut
                .as_ref()
                .is_some_and(|n| n.0 == NoticeKind::Success)
                && custom_target_id == "custom:1"
                && state_shortcut.shortcut.item_shortcuts.iter().any(|item| {
                    item.item_id == custom_target_id && item.shortcut == "Ctrl+Alt+Shift+F8"
                }),
            format!(
                "target_id={custom_target_id:?} item_shortcuts={:?} notice={:?}",
                state_shortcut.shortcut.item_shortcuts,
                notice_shortcut.as_ref().map(notice_cmd_title)
            ),
        );

        // 5. 外观即时应用：主题/宽度/固定密度/字号/动效（设置视图一次只接受一个作业）。
        mark("appearance");
        update_view(cx, settings, |view, _window, cx| {
            view.apply_theme(ThemeSetting::Light, cx);
        })?;
        let (notice_theme, _) = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.apply_window_width(WindowWidth::Compact, cx);
        })?;
        let (notice_width, _) = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.apply_icon_density(IconDensity::Eight, cx);
        })?;
        let (notice_density, _) = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.apply_font_size(FontSize::Large, cx);
        })?;
        let (notice_font, _) = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.apply_motion(MotionSetting::Reduced, cx);
        })?;
        let (notice_motion, state_appearance) =
            wait_settings_idle(cx, &mut session, settings).await?;
        let (app_theme, app_width, app_columns, app_font, app_motion, app_settings_theme) = cx
            .update(|app| {
                let view = session.view().read(app);
                let controller = view.controller();
                (
                    controller.theme(),
                    controller.width(),
                    controller.columns(),
                    controller.font_scale(),
                    controller.motion_enabled(),
                    session.current_theme(),
                )
            });
        let appearance_notices_ok = [
            &notice_theme,
            &notice_width,
            &notice_density,
            &notice_font,
            &notice_motion,
        ]
        .iter()
        .all(|notice| notice.as_ref().is_some_and(|n| n.0 == NoticeKind::Success));
        record(
            &mut checks,
            "appearance_theme_width_density_font_motion_applied",
            appearance_notices_ok
                && state_appearance.appearance.theme == ThemeSetting::Light
                && state_appearance.appearance.window_width == WindowWidth::Compact
                && state_appearance.appearance.icon_density == IconDensity::Eight
                && state_appearance.appearance.font_size == FontSize::Large
                && state_appearance.appearance.motion == MotionSetting::Reduced
                && app_theme == ThemeKind::Light
                && app_settings_theme == ThemeKind::Light
                && (app_width - 680.0).abs() < 0.5
                && app_columns == 8
                && (app_font - 1.08).abs() < 0.001
                && !app_motion,
            format!(
                "theme={app_theme:?} width={app_width} columns={app_columns} font_scale={app_font} motion={app_motion} notices_ok={appearance_notices_ok}"
            ),
        );

        // 6. 语言、开机启动真实回读与失败回滚。
        mark("language-and-boot");
        update_view(cx, settings, |view, _window, cx| {
            view.apply_language(LanguageSetting::EnUs, cx);
        })?;
        let (notice_lang, _) = wait_settings_idle(cx, &mut session, settings).await?;
        let (launcher_lang, menu_label, settings_lang) = cx.update(|app| {
            let view = session.view().read(app);
            let menu = view
                .controller()
                .brand_menu_entries()
                .first()
                .map(|entry| entry.label.clone())
                .unwrap_or_default();
            let settings_lang = session
                .settings_view_entity()
                .map(|entity| format!("{:?}", entity.read(app).resolved_language()))
                .unwrap_or_default();
            (view.controller().language(), menu, settings_lang)
        });
        record(
            &mut checks,
            "language_applied_immediately",
            notice_lang
                .as_ref()
                .is_some_and(|n| n.0 == NoticeKind::Success)
                && launcher_lang == runba_launcher_view::LanguageKind::EnUs
                && menu_label == "Plugin Center"
                && settings_lang == "EnUs",
            format!("launcher={launcher_lang:?} menu={menu_label:?} settings={settings_lang}"),
        );

        update_view(cx, settings, |view, _window, cx| {
            view.set_start_on_boot(true, cx);
        })?;
        let (notice_boot_on, state_boot_on) =
            wait_settings_idle(cx, &mut session, settings).await?;
        let actual_on = system.is_start_on_boot().unwrap_or(false);
        system.inject_start_on_boot_failure(Some("验收注入：系统拒绝写入登录项"));
        update_view(cx, settings, |view, _window, cx| {
            view.set_start_on_boot(false, cx);
        })?;
        let (notice_boot_fail, state_boot_fail) =
            wait_settings_idle(cx, &mut session, settings).await?;
        let actual_after_fail = system.is_start_on_boot().unwrap_or(true);
        record(
            &mut checks,
            "startup_setting_applied_and_failure_rolls_back",
            notice_boot_on
                .as_ref()
                .is_some_and(|n| n.0 == NoticeKind::Success)
                && state_boot_on.general.start_on_boot
                && actual_on
                && notice_boot_fail
                    .as_ref()
                    .is_some_and(|n| n.0 == NoticeKind::Error)
                && state_boot_fail.general.start_on_boot
                && actual_after_fail,
            format!(
                "on_notice={:?} on_state={} port_on={actual_on} fail_notice={:?} fail_state={} port_after_fail={actual_after_fail}",
                notice_boot_on.as_ref().map(notice_cmd_title),
                state_boot_on.general.start_on_boot,
                notice_boot_fail.as_ref().map(notice_cmd_title),
                state_boot_fail.general.start_on_boot
            ),
        );

        // 7. 搜索额外索引目录与忽略规则即时生效并刷新候选。
        mark("search-dir");
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Search, cx);
            view.set_field_text(FieldId::IndexDir, &extra_dir.to_string_lossy(), cx);
            view.add_index_directory_from_field(cx);
        })?;
        wait_for(cx, &mut session, Duration::from_secs(15), |cx, session| {
            let state = read_view(cx, settings, |view| Ok(view.state().clone()))?;
            let busy = read_view(cx, settings, |view| Ok(view.busy()))?;
            if !busy
                && state
                    .search
                    .index_directories
                    .iter()
                    .any(|dir| dir == &extra_dir.to_string_lossy())
                && session
                    .catalog()
                    .values()
                    .any(|item| item.title == "P21 Extra App")
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let (notice_dir, _) = wait_settings_idle(cx, &mut session, settings).await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, _session| {
            let targets = read_view(cx, settings, |view| Ok(view.available_targets()))?;
            if targets.iter().any(|target| target.name == "P21 Extra App") {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        update_view(cx, settings, |view, _window, cx| {
            view.set_field_text(FieldId::IgnorePattern, "Extra", cx);
            view.add_ignore_pattern_from_field(cx);
        })?;
        let (notice_ignore, state_ignore) = wait_settings_idle(cx, &mut session, settings).await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if !session
                .catalog()
                .values()
                .any(|item| item.title == "P21 Extra App")
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        update_view(cx, settings, |view, _window, cx| {
            view.remove_ignore_pattern("Extra", cx);
        })?;
        let _ = wait_settings_idle(cx, &mut session, settings).await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session
                .catalog()
                .values()
                .any(|item| item.title == "P21 Extra App")
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "index_directory_and_ignore_pattern_applied",
            notice_dir
                .as_ref()
                .is_some_and(|n| n.0 == NoticeKind::Success)
                && notice_ignore
                    .as_ref()
                    .is_some_and(|n| n.0 == NoticeKind::Success)
                && state_ignore
                    .search
                    .ignore_patterns
                    .iter()
                    .any(|p| p == "Extra")
                && session
                    .catalog()
                    .values()
                    .any(|item| item.title == "P21 Extra App")
                && engine
                    .manager()
                    .list_plugins()
                    .iter()
                    .any(|summary| summary.id == PLUGIN_ID),
            format!(
                "dir_notice={:?} ignore_notice={:?} ignore_patterns={:?}",
                notice_dir.as_ref().map(notice_cmd_title),
                notice_ignore.as_ref().map(notice_cmd_title),
                state_ignore.search.ignore_patterns
            ),
        );

        // 8. 文件/图片受控上下文：拖入文本文件与显式图片上下文，脚本只拿句柄读取，不暴露路径。
        mark("file-image-context");
        dispatch_key(cx, settings, "escape", None, false, false, false)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.settings_view_entity().is_none()
                && session.window().is_some()
                && session.status().visible
        })
        .await?;
        pump(cx, &mut session, 4).await?;
        let view = session.view().clone();
        mark("file-drop-paths");
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.drop_paths(std::slice::from_ref(&file_path), cx);
            });
        });
        mark("file-context-match");
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, _session| {
            let matches =
                cx.update(|app| view.read(app).controller().data().context_matches.clone());
            if matches.iter().any(|item| item.id == PLUGIN_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, &mut session, 2).await?;
        mark("file-execute");
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        mark("file-result");
        wait_for(
            cx,
            &mut session,
            Duration::from_secs(10),
            |_cx, _session| {
                let result = match read_plugin_result(&paths) {
                    Ok(value) => value,
                    Err(_) => return Ok(None),
                };
                if result.get("kind").and_then(|v| v.as_str()) == Some("file")
                    && result.get("text").and_then(|v| v.as_str()) == Some("p21-file-content")
                {
                    Ok(Some(result))
                } else {
                    Ok(None)
                }
            },
        )
        .await?;
        // 读取插件执行后的结果（上面 wait_for 返回前资源可能已清理；用存储直接核对与路径泄露）。
        let file_result = read_plugin_result(&paths)?;
        let file_json = file_result
            .get("contextJson")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let file_path_leaked = file_json.contains("secret-folder")
            || file_json.contains(&root.to_string_lossy().to_string());
        record(
            &mut checks,
            "file_context_issued_as_handle_without_path",
            file_result.get("kind").and_then(|v| v.as_str()) == Some("file")
                && file_result.get("hasHandle").and_then(|v| v.as_bool()) == Some(true)
                && file_result.get("handleKind").and_then(|v| v.as_str()) == Some("file")
                && file_result.get("name").and_then(|v| v.as_str()) == Some("p21-note.txt")
                && file_result.get("text").and_then(|v| v.as_str()) == Some("p21-file-content")
                && file_result.get("clipboard").and_then(|v| v.as_str()) == Some("unsupported")
                && !file_path_leaked,
            format!(
                "result={file_result} path_leaked={file_path_leaked} explicit_resources={}",
                session
                    .live_plugins()
                    .map(|live| live.explicit_resource_count())
                    .unwrap_or(0)
            ),
        );
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            !session.status().visible
        })
        .await?;
        mark("file-reopen");
        reopen_launcher(cx, &mut session, runba_exe, &profile).await?;
        pump(cx, &mut session, 4).await?;
        // 清空上下文并显式设置图片上下文。
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, &mut session, 2).await?;
        let image_context = LauncherContext {
            kind: ContextKind::Image,
            label: "p21-image.png".to_owned(),
            input: String::new(),
            handle: None,
            origin_paths: vec![image_path.to_string_lossy().into_owned()],
            icon: "image",
        };
        mark("image-context-set");
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_context(image_context.clone(), cx);
            });
        });
        mark("image-context-match");
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, _session| {
            let matches =
                cx.update(|app| view.read(app).controller().data().context_matches.clone());
            if matches.iter().any(|item| item.id == PLUGIN_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, &mut session, 2).await?;
        mark("image-execute");
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        mark("image-result");
        wait_for(
            cx,
            &mut session,
            Duration::from_secs(10),
            |_cx, _session| match read_plugin_result(&paths) {
                Ok(result)
                    if result.get("kind").and_then(|v| v.as_str()) == Some("image")
                        && result.get("base64").and_then(|v| v.as_str()).is_some() =>
                {
                    Ok(Some(()))
                }
                _ => Ok(None),
            },
        )
        .await?;
        let image_result = read_plugin_result(&paths)?;
        let decoded = image_result
            .get("base64")
            .and_then(|v| v.as_str())
            .map(|text| {
                base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let image_json = image_result
            .get("contextJson")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let image_path_leaked = image_json.contains("p21-image.png\\")
            || image_json.contains("p21-image.png/")
            || image_json.contains(&root.to_string_lossy().to_string());
        record(
            &mut checks,
            "image_context_issued_as_handle_without_path",
            image_result.get("kind").and_then(|v| v.as_str()) == Some("image")
                && image_result.get("hasHandle").and_then(|v| v.as_bool()) == Some(true)
                && image_result.get("handleKind").and_then(|v| v.as_str()) == Some("image")
                && image_result.get("name").and_then(|v| v.as_str()) == Some("p21-image.png")
                && !decoded.is_empty()
                && decoded.len() <= icon_bytes.len()
                && decoded.as_slice() == &icon_bytes[..decoded.len()]
                && image_result.get("clipboard").and_then(|v| v.as_str()) == Some("unsupported")
                && !image_path_leaked,
            format!(
                "kind={:?} handle={:?} decoded_len={} truncated={:?} clipboard={:?} path_leaked={image_path_leaked}",
                image_result.get("kind"),
                image_result.get("handleKind"),
                decoded.len(),
                image_result.get("truncated"),
                image_result.get("clipboard")
            ),
        );
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            !session.status().visible
        })
        .await?;
        reopen_launcher(cx, &mut session, runba_exe, &profile).await?;
        pump(cx, &mut session, 4).await?;
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, &mut session, 2).await?;

        // 9. 自定义命令真实执行（命令/网址/模板）与独立快捷键真实 WM_HOTKEY 触发。
        mark("execute-custom-command");
        set_query(cx, &mut session, "p21cmd alpha beta").await?;
        wait_for(
            cx,
            &mut session,
            Duration::from_secs(10),
            |_cx, _session| {
                if _session.current_search().is_some_and(|search| {
                    search.matches.iter().any(|item| item.id == "user:custom:1")
                }) {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            },
        )
        .await?;
        pump(cx, &mut session, 2).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        let command_action = wait_action(cx, &mut session, |action| {
            matches!(
                action,
                SystemAction::RunCommand { program, args }
                    if program == "p21-tool" && args == &["--flag".to_owned(), "alpha beta".to_owned()]
            )
        })
        .await?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            !session.status().visible
                && session
                    .state()
                    .recent_ids
                    .iter()
                    .any(|id| id == "user:custom:1")
        })
        .await?;
        record(
            &mut checks,
            "custom_command_executes_structured_args",
            matches!(command_action, SystemAction::RunCommand { .. })
                && session.state().history.iter().any(|event| {
                    event.id == "user:custom:1"
                        && event.query.as_deref() == Some("p21cmd alpha beta")
                }),
            format!(
                "action={command_action:?} recent={:?} history_len={}",
                session.state().recent_ids,
                session.state().history.len()
            ),
        );
        // 真实 WM_HOTKEY 投递到平台隐藏窗口，触发已保存的独立快捷键（首条 ID=100）。
        let host_raw = session
            .host_window_raw()
            .ok_or_else(|| "缺少平台隐藏窗口句柄".to_owned())?;
        let hwnd = host_raw as *mut core::ffi::c_void;
        // SAFETY: 只向当前私有桌面上的本进程隐藏宿主窗口投递 WM_HOTKEY。
        let posted = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                hwnd,
                windows_sys::Win32::UI::WindowsAndMessaging::WM_HOTKEY,
                100,
                0,
            )
        };
        if posted == 0 {
            return Err(format!(
                "PostMessageW WM_HOTKEY 失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        let shortcut_action = wait_action(cx, &mut session, |action| {
            matches!(
                action,
                SystemAction::RunCommand { program, args }
                    if program == "p21-tool" && args == &["--flag".to_owned(), "alpha beta".to_owned()]
            )
        })
        .await?;
        pump(cx, &mut session, 4).await?;
        record(
            &mut checks,
            "independent_shortcut_hotkey_executes_item",
            matches!(shortcut_action, SystemAction::RunCommand { .. })
                && session
                    .state()
                    .history
                    .iter()
                    .filter(|event| event.id == "user:custom:1")
                    .count()
                    >= 2,
            format!(
                "action={shortcut_action:?} history={}",
                session.state().history.len()
            ),
        );
        reopen_launcher(cx, &mut session, runba_exe, &profile).await?;
        pump(cx, &mut session, 4).await?;
        set_query(cx, &mut session, "p21web hello world").await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session
                .current_search()
                .is_some_and(|search| search.matches.iter().any(|item| item.id == "user:custom:2"))
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, &mut session, 2).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        let web_action = wait_action(cx, &mut session, |action| {
            matches!(
                action,
                SystemAction::OpenUrl(url) if url == "https://example.com/search?q=hello%20world"
            )
        })
        .await?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            !session.status().visible
        })
        .await?;
        reopen_launcher(cx, &mut session, runba_exe, &profile).await?;
        pump(cx, &mut session, 4).await?;
        set_query(cx, &mut session, "p21txt hi").await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session
                .current_search()
                .is_some_and(|search| search.matches.iter().any(|item| item.id == "user:custom:3"))
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, &mut session, 2).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        let template_action = wait_action(
            cx,
            &mut session,
            |action| matches!(action, SystemAction::WriteClipboard(text) if text == "note:hi"),
        )
        .await?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            !session.status().visible
        })
        .await?;
        record(
            &mut checks,
            "custom_web_and_text_actions_execute",
            matches!(web_action, SystemAction::OpenUrl(_))
                && matches!(template_action, SystemAction::WriteClipboard(_)),
            format!("web={web_action:?} template={template_action:?}"),
        );
        reopen_launcher(cx, &mut session, runba_exe, &profile).await?;
        pump(cx, &mut session, 4).await?;
        set_query(cx, &mut session, "").await?;

        // 10. 隐私开关、备份与恢复：先创建备份，再改回不同状态并恢复。
        mark("privacy-and-backup");
        let settings = open_settings_via_menu(cx, &mut session).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Privacy, cx);
            view.set_keep_search_history(false, cx);
        })?;
        let (_privacy_off_notice, privacy_off_state) =
            wait_settings_idle(cx, &mut session, settings).await?;
        pump(cx, &mut session, 4).await?;
        let data_after_off = cx.update(|app| session.view().read(app).controller().data().clone());
        let state_recent = session.state().recent_ids.clone();
        update_view(cx, settings, |view, _window, cx| {
            view.set_keep_search_history(true, cx);
        })?;
        let _ = wait_settings_idle(cx, &mut session, settings).await?;
        pump(cx, &mut session, 4).await?;
        let data_after_on = cx.update(|app| session.view().read(app).controller().data().clone());
        update_view(cx, settings, |view, _window, cx| {
            view.set_keep_search_history(false, cx);
        })?;
        let _ = wait_settings_idle(cx, &mut session, settings).await?;
        pump(cx, &mut session, 4).await?;
        record(
            &mut checks,
            "privacy_history_switch_applies_immediately",
            !privacy_off_state.privacy.keep_search_history
                && data_after_off.recent.is_empty()
                && !state_recent.is_empty()
                && !data_after_on.recent.is_empty()
                && data_after_on
                    .recent
                    .iter()
                    .any(|item| item.id == "user:custom:1"),
            format!(
                "state_recent={state_recent:?} off_recent={:?} on_recent={:?}",
                data_after_off
                    .recent
                    .iter()
                    .map(|i| i.id.clone())
                    .collect::<Vec<_>>(),
                data_after_on
                    .recent
                    .iter()
                    .map(|i| i.id.clone())
                    .collect::<Vec<_>>()
            ),
        );

        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Config, cx);
            view.create_backup(cx);
        })?;
        let backups = wait_for(cx, &mut session, Duration::from_secs(15), |cx, _session| {
            let busy = read_view(cx, settings, |view| Ok(view.busy()))?;
            if !busy {
                let list = read_view(cx, settings, |view| Ok(view.backups().to_vec()))?;
                if !list.is_empty() {
                    Ok(Some(list))
                } else {
                    Ok(None)
                }
            } else {
                Ok(None)
            }
        })
        .await?;
        let backup: BackupInfo = backups
            .iter()
            .max_by_key(|info| info.created_at_unix_ms)
            .cloned()
            .ok_or("备份列表为空")?;
        let expected_restored = read_view(cx, settings, |view| Ok(view.state().clone()))?;
        record(
            &mut checks,
            "database_backup_created_via_real_view",
            notice_ok(&read_view(cx, settings, |view| {
                Ok(view.notice().map(|n| (n.kind, n.title.clone())))
            })?) && backup.path.is_file(),
            format!(
                "backup={} schema={} size={}",
                backup.file_name, backup.schema_version, backup.size_bytes
            ),
        );

        // 修改状态：主题/宽度/语言/隐私/删除自定义条目与额外索引目录（逐项等待，
        // 避免设置视图 busy 时丢弃并发操作，确保每个变更都真正生效）。
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Appearance, cx);
            view.apply_theme(ThemeSetting::Dark, cx);
        })?;
        let _ = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.apply_window_width(WindowWidth::Standard, cx);
        })?;
        let _ = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::General, cx);
            view.apply_language(LanguageSetting::ZhCn, cx);
        })?;
        let _ = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Commands, cx);
            view.select_command_tab(CommandTab::Command, cx);
            view.remove_custom_entry("custom:1", cx);
        })?;
        let _ = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Search, cx);
            view.remove_index_directory(&extra_dir.to_string_lossy(), cx);
        })?;
        let _ = wait_settings_idle(cx, &mut session, settings).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Privacy, cx);
            view.set_keep_search_history(true, cx);
        })?;
        let (_, state_before_restore) = wait_settings_idle(cx, &mut session, settings).await?;
        pump(cx, &mut session, 4).await?;
        record(
            &mut checks,
            "settings_mutations_before_restore_applied",
            state_before_restore.appearance.theme == ThemeSetting::Dark
                && state_before_restore.appearance.window_width == WindowWidth::Standard
                && !state_before_restore
                    .custom
                    .entries
                    .iter()
                    .any(|entry| entry.id == "custom:1")
                && !state_before_restore
                    .search
                    .index_directories
                    .iter()
                    .any(|dir| dir == &extra_dir.to_string_lossy())
                && state_before_restore.privacy.keep_search_history,
            format!(
                "theme={:?} width={:?} custom_entries={} dirs={:?} keep_history={}",
                state_before_restore.appearance.theme,
                state_before_restore.appearance.window_width,
                state_before_restore.custom.entries.len(),
                state_before_restore.search.index_directories,
                state_before_restore.privacy.keep_search_history
            ),
        );

        // 验收自身持有的旧引擎 Arc 会阻止真实应用释放隔离根锁；真实产品中运行时不
        // 额外持有该副本。请求恢复前先释放，恢复后再从新组合根重新获取。
        drop(engine);
        // 请求完整数据库恢复：宿主关闭窗口、释放服务、恢复备份并重新打开设置窗口。
        update_view(cx, settings, |view, _window, cx| {
            view.request_restore_backup(backup.path.clone(), cx);
        })?;
        wait_for(cx, &mut session, Duration::from_secs(30), |cx, session| {
            let Some(entity) = session.settings_view_entity() else {
                return Ok(None);
            };
            let state = cx.update(|app| entity.read(app).state().clone());
            if state == expected_restored
                && session.window().is_none()
                && session.catalog().contains_key(PLUGIN_COMMAND)
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, &mut session, 8).await?;
        let restored_engine = session
            .live_plugins()
            .and_then(|live| live.engine())
            .ok_or_else(|| "恢复后插件引擎未重新打开".to_owned())?;
        let new_settings = session
            .settings_view_window()
            .ok_or_else(|| "恢复后设置窗口未重新打开".to_owned())?;
        let (restored_state, restored_lang, restored_theme_view) =
            read_view(cx, new_settings, |view| {
                Ok((
                    view.state().clone(),
                    view.resolved_language(),
                    view.resolved_theme(),
                ))
            })?;
        let (
            restored_theme,
            restored_width,
            restored_columns,
            restored_font,
            restored_motion,
            restored_lang_launcher,
        ) = cx.update(|app| {
            let view = session.view().read(app);
            let controller = view.controller();
            (
                controller.theme(),
                controller.width(),
                controller.columns(),
                controller.font_scale(),
                controller.motion_enabled(),
                controller.language(),
            )
        });
        record(
            &mut checks,
            "database_restore_rebuilds_host_and_restores_settings",
            restored_state == expected_restored
                && restored_theme == ThemeKind::Light
                && restored_theme_view == ThemeKind::Light
                && (restored_width - 680.0).abs() < 0.5
                && restored_columns == 8
                && (restored_font - 1.08).abs() < 0.001
                && !restored_motion
                && restored_lang_launcher == runba_launcher_view::LanguageKind::EnUs
                && restored_lang == runba_settings_view::Lang::EnUs
                && restored_state
                    .custom
                    .entries
                    .iter()
                    .any(|entry| entry.id == "custom:1")
                && restored_state
                    .search
                    .index_directories
                    .iter()
                    .any(|dir| dir == &extra_dir.to_string_lossy())
                && session.catalog().contains_key(PLUGIN_COMMAND)
                && session
                    .catalog()
                    .values()
                    .any(|item| item.title == "P21 Extra App"),
            format!(
                "theme={restored_theme:?} width={restored_width} columns={restored_columns} font={restored_font} motion={restored_motion} lang={restored_lang_launcher:?} custom={} dirs={:?} catalog={}",
                restored_state.custom.entries.len(),
                restored_state.search.index_directories,
                session.catalog().len()
            ),
        );

        // 恢复后引擎与自定义命令仍可真实执行（执行前记录当前动作数量）。
        let _ = wait_settings_idle(cx, &mut session, new_settings).await?;
        dispatch_key(cx, new_settings, "escape", None, false, false, false)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.settings_view_entity().is_none()
                && session.window().is_some()
                && session.status().visible
        })
        .await?;
        pump(cx, &mut session, 6).await?;
        let before_actions = system.recorded_actions().len();
        set_query(cx, &mut session, "p21cmd after-restore").await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session
                .current_search()
                .is_some_and(|search| search.matches.iter().any(|item| item.id == "user:custom:1"))
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, &mut session, 2).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_for(
            cx,
            &mut session,
            Duration::from_secs(10),
            |_cx, _session| {
                let actions = system.recorded_actions();
                if actions.len() > before_actions
                    && actions.iter().rev().any(|action| {
                        matches!(
                            action,
                            SystemAction::RunCommand { program, args }
                                if program == "p21-tool"
                                    && args == &["--flag".to_owned(), "after-restore".to_owned()]
                        )
                    })
                {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            },
        )
        .await?;
        record(
            &mut checks,
            "restored_host_executes_custom_command_again",
            system.recorded_actions().iter().any(|action| {
                matches!(
                    action,
                    SystemAction::RunCommand { program, args }
                        if program == "p21-tool"
                            && args == &["--flag".to_owned(), "after-restore".to_owned()]
                )
            }) && session
                .live_plugins()
                .and_then(|live| live.engine())
                .is_some_and(|engine| {
                    engine
                        .manager()
                        .list_plugins()
                        .iter()
                        .any(|summary| summary.id == PLUGIN_ID)
                }),
            format!(
                "actions={} plugins={}",
                system.recorded_actions().len(),
                restored_engine.manager().list_plugins().len()
            ),
        );

        // 退出清理：关闭插件/设置/工作进程与显式资源句柄。
        let engine_before_shutdown = restored_engine;
        let shutdown = session.shutdown(cx).await;
        record(
            &mut checks,
            "session_shutdown_cleans_workers_and_resources",
            shutdown.cleanup.ui_closed
                && shutdown.cleanup.hotkey_unregistered
                && shutdown.cleanup.ipc_stopped
                && shutdown.cleanup.mutex_released
                && shutdown.host_error.is_none()
                && engine_before_shutdown.script_runtime().worker_count() == 0,
            format!(
                "ui_closed={} hotkey={} ipc={} mutex={} host_error={:?} workers={}",
                shutdown.cleanup.ui_closed,
                shutdown.cleanup.hotkey_unregistered,
                shutdown.cleanup.ipc_stopped,
                shutdown.cleanup.mutex_released,
                shutdown.host_error,
                engine_before_shutdown.script_runtime().worker_count()
            ),
        );
        Ok(checks)
    }

    /// 从等待结果里取提示标题，供报告诊断。
    fn notice_cmd_title(notice: &(NoticeKind, String, String)) -> String {
        format!("{:?}:{}", notice.0, notice.1)
    }

    /// 判断当前提示是否为成功反馈。
    fn notice_ok(notice: &Option<(NoticeKind, String)>) -> bool {
        matches!(notice, Some((NoticeKind::Success, _)))
    }
}

/// 跨 GPUI 主线程回传检查结果或失败原因的共享槽位。
type SharedOutcome = std::sync::Arc<std::sync::Mutex<Option<Result<Vec<Check>, String>>>>;

#[cfg(windows)]
fn run_child_acceptance(_args: &Args) -> Result<Report, String> {
    let desktop_name =
        windows_harness::current_desktop_name().unwrap_or_else(|| "unknown".to_owned());
    if !desktop_name.starts_with("RunbaP21C-") {
        return Err(format!("未运行在 RunbaP21C 私有桌面：{desktop_name}"));
    }
    let worker = resolve_script_worker()?;
    // SAFETY: 只设置当前验收子进程的 sidecar 路径，不修改系统配置。
    unsafe {
        std::env::set_var("RUNBA_SCRIPT_WORKER", &worker);
    }
    let runba_exe = resolve_runba_exe()?;
    let root = std::env::temp_dir().join(format!(
        "runba-p21c-acceptance-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&root).map_err(|error| format!("创建隔离根失败：{error}"))?;
    let outcome: SharedOutcome = std::sync::Arc::new(std::sync::Mutex::new(None));
    let outcome_for_run = std::sync::Arc::clone(&outcome);
    let root_for_run = root.clone();
    let runba_for_run = runba_exe.clone();
    gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .run(move |cx: &mut gpui_kit::App| {
            let outcome = std::sync::Arc::clone(&outcome_for_run);
            cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                let result = acceptance::run_in_process(cx, &root_for_run, &runba_for_run).await;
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
        .ok_or_else(|| "GPUI 验收未产生结果".to_owned());
    let outcome = result.and_then(|inner| inner);
    let _ = fs::remove_dir_all(&root);
    let checks = outcome?;
    let pass = checks.iter().all(|check| check.pass);
    let report = Report {
        mode: "p21c-real-desktop-private-desktop".to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        window_desktop: desktop_name,
        data_scope: "isolated-temp".to_owned(),
        crate_version: env!("CARGO_PKG_VERSION").to_owned(),
        checks,
        pass,
    };
    Ok(report)
}

#[cfg(windows)]
fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) if error == "help" => {
            println!("用法: p21_acceptance [--report <json>]");
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("参数错误：{error}");
            std::process::exit(2);
        }
    };
    if std::env::var("RUNBA_P21C_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        let code = match windows_harness::run_on_private_desktop() {
            Ok(code) => code,
            Err(error) => {
                eprintln!("无法在私有桌面运行验收：{error}");
                std::process::exit(1);
            }
        };
        std::process::exit(code as i32);
    }
    let report = match run_child_acceptance(&args) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("P21c 验收失败：{error}");
            std::process::exit(1);
        }
    };
    if let Some(parent) = args.report.parent()
        && !parent.as_os_str().is_empty()
        && let Err(error) = fs::create_dir_all(parent)
    {
        eprintln!("创建报告目录失败：{error}");
        std::process::exit(1);
    }
    let bytes = serde_json::to_vec_pretty(&report).unwrap_or_default();
    if let Err(error) = fs::write(&args.report, bytes) {
        eprintln!("写入报告失败：{error}");
        std::process::exit(1);
    }
    println!(
        "P21c real-desktop acceptance: {} ({}/{} checks)",
        if report.pass { "PASS" } else { "FAIL" },
        report.checks.iter().filter(|check| check.pass).count(),
        report.checks.len()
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
