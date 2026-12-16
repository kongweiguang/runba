// @author kongweiguang

//! P25o 打开本地 `.runba` 包的真实私有桌面验收。
//!
//! 在独立私有桌面与隔离临时根内启动真实 LauncherRuntime：
//! - 首次启动携带含空格中文的绝对 `.runba` 路径，只能进入预检确认，不能直接安装；
//! - 真实 `runba <路径>` 对已有实例可靠转交 IPC，确认弹层不被第二次请求覆盖；
//! - 取消确认后不写入插件，随后重试同一路径能重新进入确认；
//! - 错误后缀、相对路径、失效文件、超长与多路径在平台初始化前被拒绝；
//! - 隔离 profile/根不触碰正式数据与生产 IPC。
//!
//! 所有窗口仅位于 `RunbaP25O-*` 私有桌面，不切换桌面、不写用户配置、不联网。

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
    /// 记录通过检查及其可核对细节。
    fn pass(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: true,
            detail: detail.into(),
        }
    }

    /// 记录失败检查及原因。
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

/// 解析 `--report`；未知参数在创建私有桌面和临时目录前拒绝。
fn parse_args() -> Result<Args, String> {
    let mut report = PathBuf::from("target/p25-open-acceptance.json");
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

/// 写入最小合法 `.runba` ZIP 包；只写临时隔离目录，不产生安装或注册表副作用。
fn write_runba_package(
    root: &Path,
    file_name: &str,
    plugin_id: &str,
    plugin_name: &str,
) -> Result<PathBuf, String> {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "id": plugin_id,
        "name": plugin_name,
        "version": "1.0.0",
        "description": "P25o 打开包预检验收",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [{
            "id": "run",
            "title": "P25o 运行",
            "keywords": ["p25o"],
            "accepts": ["empty"],
            "mode": "action"
        }],
        "permissions": []
    });
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer
        .start_file("plugin.json", options)
        .map_err(|error| format!("写入清单失败：{error}"))?;
    writer
        .write_all(&serde_json::to_vec(&manifest).map_err(|error| error.to_string())?)
        .map_err(|error| format!("写入清单内容失败：{error}"))?;
    writer
        .start_file("dist/main.js", options)
        .map_err(|error| format!("写入入口失败：{error}"))?;
    writer
        .write_all(
            br#"globalThis.runbaMain = async function () { return { kind: "text", items: [] }; };"#,
        )
        .map_err(|error| format!("写入入口内容失败：{error}"))?;
    let bytes = writer
        .finish()
        .map_err(|error| format!("完成 ZIP 失败：{error}"))?
        .into_inner();
    let directory = root.join("包 目录");
    fs::create_dir_all(&directory).map_err(|error| format!("创建包目录失败：{error}"))?;
    let path = directory.join(file_name);
    fs::write(&path, bytes).map_err(|error| format!("写入测试包失败：{error}"))?;
    Ok(path)
}

/// 定位已构建的 `runba-script-worker` sidecar；真实确认安装后的健康检查需要它。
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

/// 定位当前测试构建的 `runba` 二进制；只运行既有 debug 产物，不执行构建。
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
    let candidate = profile_dir.join("runba.exe");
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
    eprintln!("P25o 真实私有桌面验收当前只在 Windows 主机运行");
    std::process::exit(2);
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

    /// 按 Windows 命令行规则引用单个参数，兼容路径空格与中文。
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

    /// 读取当前线程所属桌面名，确认验收只在私有桌面运行。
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
        let desktop_name = format!("RunbaP25O-{}", std::process::id());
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
            std::env::set_var("RUNBA_P25O_ON_PRIVATE_DESKTOP", "1");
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
mod acceptance {
    use super::*;

    use std::os::windows::process::CommandExt;
    use std::process::Stdio;

    use gpui_kit::{AppContext as _, AsyncApp, Entity, WindowHandle};
    use runba_app_index::IndexConfig;
    use runba_desktop::launcher::{LauncherRuntime, LauncherStartOptions, LivePlugins};
    use runba_infrastructure::{StorageEnvironment, StoragePaths};
    use runba_launcher_view::ThemeKind;
    use runba_platform::SessionConfig;
    use runba_plugin_center::{
        CenterTheme, InitialData, NoticeAction, PluginCenterState, PluginCenterView,
        PluginCenterViewOptions,
    };
    use runba_plugin_manager::{RecoveryOutcome, RecoveryReport};
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows_sys::core::BOOL;

    /// 当前阶段标记，超时或失败时给出定位信息。
    static STAGE: std::sync::OnceLock<std::sync::Mutex<String>> = std::sync::OnceLock::new();

    /// 记录验收阶段名。
    fn mark(stage: &str) {
        *STAGE
            .get_or_init(|| std::sync::Mutex::new(String::new()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = stage.to_owned();
        eprintln!("[p25o] {stage}");
    }

    /// 返回当前阶段名。
    fn current_stage() -> String {
        STAGE
            .get_or_init(|| std::sync::Mutex::new(String::new()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 记录一条检查结果。
    fn record(checks: &mut Vec<Check>, name: &str, passed: bool, detail: impl Into<String>) {
        checks.push(if passed {
            Check::pass(name, detail)
        } else {
            Check::fail(name, detail)
        });
    }

    /// 推进一次主循环并拒绝意外退出请求。
    async fn tick_once(cx: &mut AsyncApp, session: &mut LauncherRuntime) -> Result<(), String> {
        let tick = session.tick(cx).await?;
        if tick.quit_requested {
            return Err("验收期间收到意外退出请求".to_owned());
        }
        Ok(())
    }

    /// 推进若干帧以让后台预检/UI 状态落地。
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

    /// 在限定时间内等待异步条件成立。
    async fn wait_for<T>(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        timeout: Duration,
        mut probe: impl FnMut(&mut AsyncApp, &LauncherRuntime) -> Result<Option<T>, String>,
    ) -> Result<T, String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            tick_once(cx, session).await?;
            if let Some(value) = probe(cx, session)? {
                return Ok(value);
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "等待状态超时（stage={} center={} ready={}）",
                    current_stage(),
                    session.plugin_center_window().is_some(),
                    session.ready()
                ));
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    }

    /// 插件中心状态快照：作业、确认/清除数据弹层、已安装、提示、恢复提示与打开队列。
    #[derive(Clone, Debug)]
    struct CenterSnapshot {
        job: bool,
        confirmation: Option<String>,
        clear_data: Option<String>,
        installed: Vec<String>,
        notice: Option<(String, String)>,
        recovery: bool,
        queued: Vec<String>,
    }

    /// 从只读控制器状态提取验收摘要，窗口实体与独立恢复测试实体共用同一映射。
    fn snapshot_state(state: &PluginCenterState) -> CenterSnapshot {
        CenterSnapshot {
            job: state.job.is_some(),
            confirmation: state
                .confirmation
                .as_ref()
                .map(|confirmation| confirmation.report.manifest.id.as_str().to_owned()),
            clear_data: state
                .clear_data_confirmation
                .as_ref()
                .map(|confirmation| confirmation.plugin_id.clone()),
            installed: state
                .installed
                .iter()
                .map(|details| details.summary.id.clone())
                .collect(),
            notice: state
                .notice
                .as_ref()
                .map(|notice| (notice.title.clone(), notice.message.clone())),
            recovery: state.recovery.is_some(),
            queued: state
                .queued_local_imports
                .iter()
                .map(|queued| queued.display_name.clone())
                .collect(),
        }
    }

    /// 读取插件中心窗口当前状态摘要；所有字段都在 GPUI 主线程一次性复制。
    fn center_summary(
        cx: &mut AsyncApp,
        window: WindowHandle<PluginCenterView>,
    ) -> Result<CenterSnapshot, String> {
        cx.update(|app| {
            let view = window
                .read(app)
                .map_err(|error| format!("读取插件中心失败：{error}"))?;
            Ok(snapshot_state(view.state()))
        })
    }

    /// 读取独立实体（恢复提示忙碌态测试）的状态摘要。
    fn entity_summary(
        cx: &mut AsyncApp,
        entity: &Entity<PluginCenterView>,
    ) -> Result<CenterSnapshot, String> {
        Ok(cx.update(|app| snapshot_state(entity.read(app).state())))
    }

    /// 构造指向已有实例的 CLI 打开参数，统一 profile/隔离根/快捷键。
    fn cli_open_args(package: &Path, root: &Path, profile: &str, shortcut: &str) -> Vec<String> {
        vec![
            package.to_string_lossy().into_owned(),
            "--isolated-root".to_owned(),
            root.to_string_lossy().into_owned(),
            "--profile".to_owned(),
            profile.to_owned(),
            "--shortcut".to_owned(),
            shortcut.to_owned(),
        ]
    }

    /// 在 tick 主循环期间运行真实 CLI 客户端并等待其退出结果。
    async fn run_client_while_ticking(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        exe: &Path,
        args: Vec<String>,
    ) -> Result<std::process::Output, String> {
        let exe = exe.to_path_buf();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let _ = sender.send(run_client(&exe, &refs));
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            tick_once(cx, session).await?;
            if let Ok(result) = receiver.try_recv() {
                return result;
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "等待 runba CLI 退出超时（stage={}）",
                    current_stage()
                ));
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    }

    /// 枚举当前私有桌面中属于指定 PID 的可见插件中心窗口，用于真实 CLI 冷启动验收。
    fn process_has_plugin_center_window(pid: u32) -> bool {
        struct State {
            pid: u32,
            found: bool,
        }

        /// 回调只识别当前测试子进程拥有的可见插件中心窗口，不触碰其他进程。
        unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: lparam 由本函数传入且在整个 EnumWindows 调用期间有效。
            let state = unsafe { &mut *(lparam as *mut State) };
            let mut owner = 0u32;
            // SAFETY: 只读查询窗口所属进程与可见性。
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut owner);
            }
            if owner == state.pid && unsafe { IsWindowVisible(hwnd) } != 0 {
                let mut buffer = [0u16; 256];
                // SAFETY: 缓冲区长度与容量一致，窗口标题以 UTF-16 写入。
                let len = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
                if len > 0 {
                    let title = String::from_utf16_lossy(&buffer[..len as usize]);
                    if title.contains("Runba 插件中心") {
                        state.found = true;
                        return 0;
                    }
                }
            }
            1
        }

        let mut state = State { pid, found: false };
        // SAFETY: state 在调用期间有效；回调仅检查指定 PID 窗口。
        unsafe {
            EnumWindows(Some(callback), &mut state as *mut State as LPARAM);
        }
        state.found
    }

    /// 真实 `runba <路径>` 冷启动主机子进程并确认插件中心成功打开后有序退出。
    async fn verify_cli_cold_start(
        cx: &mut AsyncApp,
        exe: &Path,
        root: &Path,
        package: &Path,
        profile: &str,
        shortcut: &str,
    ) -> Result<(bool, String), String> {
        let cold_root = root.join("cold-start-root");
        fs::create_dir_all(&cold_root).map_err(|error| format!("创建冷启动隔离根失败：{error}"))?;
        let mut child = std::process::Command::new(exe)
            .args([
                package.to_string_lossy().as_ref(),
                "--isolated-root",
                cold_root.to_string_lossy().as_ref(),
                "--profile",
                profile,
                "--shortcut",
                shortcut,
                "--hidden",
            ])
            .creation_flags(0x0800_0000)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("启动冷启动 CLI 失败：{error}"))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(25);
        let mut window_seen = false;
        while std::time::Instant::now() < deadline {
            if process_has_plugin_center_window(child.id()) {
                window_seen = true;
                break;
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("检查冷启动进程失败：{error}"))?
            {
                return Ok((false, format!("冷启动进程提前退出：{status:?}")));
            }
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
        }
        if !window_seen {
            let _ = child.kill();
            let _ = child.wait();
            return Ok((false, "等待冷启动插件中心窗口超时".to_owned()));
        }
        let quit = run_client(exe, &["quit", "--profile", profile])?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("检查冷启动退出失败：{error}"))?
            {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Ok((window_seen, "quit 后等待冷启动进程退出超时".to_owned()));
            }
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
        };
        Ok((
            window_seen && quit.status.success() && status.success(),
            format!(
                "window={window_seen} quit_exit={:?} host_exit={status:?} stderr={:?}",
                quit.status.code(),
                String::from_utf8_lossy(&quit.stderr)
            ),
        ))
    }

    /// 等待插件中心空闲：无后台任务、无安装/清除确认且无恢复提示。
    async fn wait_for_idle_center(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        window: WindowHandle<PluginCenterView>,
    ) -> Result<CenterSnapshot, String> {
        wait_for(cx, session, Duration::from_secs(20), |cx, _session| {
            let snapshot = center_summary(cx, window)?;
            if !snapshot.job && snapshot.confirmation.is_none() && snapshot.clear_data.is_none() {
                Ok(Some(snapshot))
            } else {
                Ok(None)
            }
        })
        .await
    }

    /// 等待启动器就绪并出现插件中心确认弹层，返回中心窗口句柄与目标插件 ID。
    async fn wait_for_confirmation(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        expected_plugin: &str,
    ) -> Result<WindowHandle<PluginCenterView>, String> {
        wait_for(cx, session, Duration::from_secs(20), |cx, session| {
            let Some(window) = session.plugin_center_window() else {
                return Ok(None);
            };
            let snapshot = center_summary(cx, window)?;
            if snapshot.confirmation.as_deref() == Some(expected_plugin) && !snapshot.job {
                Ok(Some(window))
            } else if !snapshot.job && snapshot.confirmation.is_none() {
                Err(format!(
                    "未进入确认弹层：installed={:?} queued={:?} notice={:?}",
                    snapshot.installed, snapshot.queued, snapshot.notice
                ))
            } else {
                Ok(None)
            }
        })
        .await
    }

    /// 取消当前安装确认；若队列中有下一包，视图像素会同步启动下一包预检。
    fn cancel_confirmation_now(
        cx: &mut AsyncApp,
        window: WindowHandle<PluginCenterView>,
    ) -> Result<(), String> {
        cx.update(|app| {
            window
                .update(app, |view, _window, cx| view.cancel_confirmation(cx))
                .map_err(|error| format!("取消确认失败：{error}"))
        })?;
        Ok(())
    }

    /// 触发当前确认弹层的确认安装；后续排队包只能在本次完成后进入自己的确认。
    fn confirm_install_now(
        cx: &mut AsyncApp,
        window: WindowHandle<PluginCenterView>,
    ) -> Result<(), String> {
        cx.update(|app| {
            window
                .update(app, |view, _window, cx| view.confirm_install(cx))
                .map_err(|error| format!("确认安装失败：{error}"))
        })?;
        Ok(())
    }

    /// 私有桌面内完整验收流程：冷启动转交、已有实例排队、逐个确认、清除/恢复忙碌态与非法路径拒绝。
    pub async fn run_in_process(
        cx: &mut AsyncApp,
        root: &Path,
        runba_exe: &Path,
    ) -> Result<Vec<Check>, String> {
        let mut checks = Vec::new();
        let apps = root.join("apps");
        fs::create_dir_all(&apps).map_err(|error| format!("创建 apps 失败：{error}"))?;
        let profile = format!("p25o-open-{}", std::process::id());
        let shortcut = "Ctrl+Alt+Shift+F5";
        let alpha_id = "dev.runba.p25.alpha";
        let beta_id = "dev.runba.p25.beta";
        let gamma_id = "dev.runba.p25.gamma";
        let package_alpha =
            write_runba_package(root, "插件 包 Alpha.runba", alpha_id, "P25 Alpha")?;
        let package_beta = write_runba_package(root, "插件 包 Beta.runba", beta_id, "P25 Beta")?;
        let package_gamma =
            write_runba_package(root, "插件 包 Gamma.runba", gamma_id, "P25 Gamma")?;
        let wrong_suffix = root.join("错误后缀.zip");
        fs::write(&wrong_suffix, b"zip").map_err(|error| format!("写错误后缀文件失败：{error}"))?;
        let missing = root.join("不存在的包.runba");

        let paths = StoragePaths::under_root(StorageEnvironment::Test, root)
            .map_err(|error| format!("构造隔离存储失败：{error}"))?;
        let options = LauncherStartOptions {
            session: SessionConfig {
                profile: profile.clone(),
                shortcut: shortcut.to_owned(),
                show_on_start: false,
                logical_width: 800.0,
                logical_height: 560.0,
                product_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            show_when_ready: false,
            storage_paths: paths,
            index_config: IndexConfig::only_directories([apps]),
            refresh_interval: Duration::from_secs(30),
            theme: ThemeKind::Dark,
            integration: std::sync::Arc::new(LivePlugins::new()),
        };

        mark("cold-start-open");
        let mut session = cx.update(|app| {
            LauncherRuntime::start_with_shortcut_priority_and_open_file(
                app,
                options,
                false,
                Some(package_alpha.clone()),
            )
        })?;
        let center = wait_for_confirmation(cx, &mut session, alpha_id).await?;
        let snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "cold_start_opens_precheck_confirmation_without_install",
            !snap.job
                && snap.confirmation.as_deref() == Some(alpha_id)
                && snap.installed.is_empty()
                && snap.queued.is_empty()
                && session.plugin_center_window().is_some(),
            format!(
                "confirmation={:?} installed={:?} notice={:?}",
                snap.confirmation, snap.installed, snap.notice
            ),
        );

        mark("existing-instance-forward-queued");
        let second_output = run_client_while_ticking(
            cx,
            &mut session,
            runba_exe,
            cli_open_args(&package_beta, root, &profile, shortcut),
        )
        .await?;
        pump(cx, &mut session, 4).await?;
        let second_stdout = String::from_utf8_lossy(&second_output.stdout).into_owned();
        let second_stderr = String::from_utf8_lossy(&second_output.stderr).into_owned();
        let snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "existing_instance_accepts_unicode_path_and_queues_while_confirmation_open",
            second_output.status.success()
                && second_stdout.contains("已转交打开插件包请求")
                && !snap.job
                && snap.confirmation.as_deref() == Some(alpha_id)
                && snap.installed.is_empty()
                && snap.queued.iter().any(|name| name.contains("Beta"))
                && snap.notice.as_ref().is_some_and(|(title, message)| {
                    title == "已加入打开队列" && message.contains("第 1 位")
                }),
            format!(
                "exit={:?} stdout={second_stdout:?} stderr={second_stderr:?} confirmation={:?} queued={:?} notice={:?}",
                second_output.status.code(),
                snap.confirmation,
                snap.queued,
                snap.notice
            ),
        );

        mark("duplicate-open-receipt");
        let duplicate_output = run_client_while_ticking(
            cx,
            &mut session,
            runba_exe,
            cli_open_args(&package_beta, root, &profile, shortcut),
        )
        .await?;
        pump(cx, &mut session, 4).await?;
        let duplicate_stdout = String::from_utf8_lossy(&duplicate_output.stdout).into_owned();
        let snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "duplicate_queued_open_is_deduped_with_receipt",
            duplicate_output.status.success()
                && duplicate_stdout.contains("已转交打开插件包请求")
                && snap.confirmation.as_deref() == Some(alpha_id)
                && snap.queued.len() == 1
                && snap.notice.as_ref().is_some_and(|(title, message)| {
                    title == "已在打开队列中" && message.contains("Beta")
                }),
            format!(
                "exit={:?} stdout={duplicate_stdout:?} confirmation={:?} queued={:?} notice={:?}",
                duplicate_output.status.code(),
                snap.confirmation,
                snap.queued,
                snap.notice
            ),
        );

        mark("cancel-alpha-auto-start-beta");
        cancel_confirmation_now(cx, center)?;
        let _ = wait_for_confirmation(cx, &mut session, beta_id).await?;
        let snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "cancel_current_confirmation_auto_preflights_queued_package_without_install",
            !snap.job
                && snap.confirmation.as_deref() == Some(beta_id)
                && snap.installed.is_empty()
                && snap.queued.is_empty(),
            format!(
                "confirmation={:?} installed={:?} queued={:?} notice={:?}",
                snap.confirmation, snap.installed, snap.queued, snap.notice
            ),
        );

        mark("cancel-beta-idle");
        cancel_confirmation_now(cx, center)?;
        let snap_idle = wait_for_idle_center(cx, &mut session, center).await?;
        record(
            &mut checks,
            "cancelled_confirmations_do_not_install",
            !snap_idle.job
                && snap_idle.confirmation.is_none()
                && snap_idle.clear_data.is_none()
                && snap_idle.installed.is_empty()
                && snap_idle.queued.is_empty(),
            format!(
                "confirmation={:?} installed={:?} queued={:?}",
                snap_idle.confirmation, snap_idle.installed, snap_idle.queued
            ),
        );

        mark("retry-alpha-existing-instance");
        let retry_output = run_client_while_ticking(
            cx,
            &mut session,
            runba_exe,
            cli_open_args(&package_alpha, root, &profile, shortcut),
        )
        .await?;
        let retry_stdout = String::from_utf8_lossy(&retry_output.stdout).into_owned();
        let retry_stderr = String::from_utf8_lossy(&retry_output.stderr).into_owned();
        let center_retry = wait_for_confirmation(cx, &mut session, alpha_id).await?;
        let snap_retry = center_summary(cx, center_retry)?;
        record(
            &mut checks,
            "retry_after_reject_reopens_confirmation_without_install",
            retry_output.status.success()
                && retry_stdout.contains("已转交打开插件包请求")
                && !snap_retry.job
                && snap_retry.confirmation.as_deref() == Some(alpha_id)
                && snap_retry.installed.is_empty()
                && snap_retry.queued.is_empty(),
            format!(
                "exit={:?} stdout={retry_stdout:?} stderr={retry_stderr:?} confirmation={:?} installed={:?}",
                retry_output.status.code(),
                snap_retry.confirmation,
                snap_retry.installed
            ),
        );

        mark("duplicate-active-open-receipt");
        let active_duplicate_output = run_client_while_ticking(
            cx,
            &mut session,
            runba_exe,
            cli_open_args(&package_alpha, root, &profile, shortcut),
        )
        .await?;
        pump(cx, &mut session, 4).await?;
        let snap = center_summary(cx, center_retry)?;
        record(
            &mut checks,
            "duplicate_open_of_active_confirmation_keeps_modal_and_receipt",
            active_duplicate_output.status.success()
                && snap.confirmation.as_deref() == Some(alpha_id)
                && snap.queued.is_empty()
                && snap.notice.as_ref().is_some_and(|(title, message)| {
                    title == "该插件包正在处理中" && message.contains("插件 包 Alpha.runba")
                }),
            format!(
                "confirmation={:?} queued={:?} notice={:?}",
                snap.confirmation, snap.queued, snap.notice
            ),
        );

        mark("reject-invalid-cli-paths");
        let root_arg = root.to_string_lossy().into_owned();
        let suffix_arg = wrong_suffix.to_string_lossy().into_owned();
        let missing_arg = missing.to_string_lossy().into_owned();
        let alpha_arg = package_alpha.to_string_lossy().into_owned();
        let beta_arg = package_beta.to_string_lossy().into_owned();
        let relative_output = run_client(runba_exe, &["relative.runba"])?;
        let suffix_output = run_client(
            runba_exe,
            &[
                suffix_arg.as_str(),
                "--isolated-root",
                root_arg.as_str(),
                "--profile",
                profile.as_str(),
            ],
        )?;
        let missing_output = run_client(
            runba_exe,
            &[
                missing_arg.as_str(),
                "--isolated-root",
                root_arg.as_str(),
                "--profile",
                profile.as_str(),
            ],
        )?;
        let multi_output = run_client(
            runba_exe,
            &[
                alpha_arg.as_str(),
                beta_arg.as_str(),
                "--profile",
                profile.as_str(),
            ],
        )?;
        let too_long = format!("{alpha_arg}{}", "a".repeat(4200));
        let long_output = run_client(
            runba_exe,
            &[
                too_long.as_str(),
                "--isolated-root",
                root_arg.as_str(),
                "--profile",
                profile.as_str(),
            ],
        )?;
        let invalid_detail = format!(
            "relative={:?} suffix={:?} missing={:?} multi={:?} long={:?}",
            relative_output.status.code(),
            suffix_output.status.code(),
            missing_output.status.code(),
            multi_output.status.code(),
            long_output.status.code()
        );
        record(
            &mut checks,
            "invalid_paths_rejected_before_touching_current_confirmation",
            !relative_output.status.success()
                && !suffix_output.status.success()
                && !missing_output.status.success()
                && !multi_output.status.success()
                && !long_output.status.success()
                && String::from_utf8_lossy(&suffix_output.stderr).contains(".runba")
                && String::from_utf8_lossy(&missing_output.stderr).contains("失效")
                && String::from_utf8_lossy(&relative_output.stderr).contains("绝对路径")
                && String::from_utf8_lossy(&long_output.stderr).contains("过长"),
            invalid_detail,
        );
        let snap_after_invalid = center_summary(cx, center_retry)?;
        record(
            &mut checks,
            "invalid_paths_leave_existing_confirmation_and_install_state_unchanged",
            snap_after_invalid.confirmation.as_deref() == Some(alpha_id)
                && snap_after_invalid.installed.is_empty()
                && snap_after_invalid.queued.is_empty(),
            format!(
                "confirmation={:?} installed={:?} queued={:?}",
                snap_after_invalid.confirmation,
                snap_after_invalid.installed,
                snap_after_invalid.queued
            ),
        );

        mark("cli-status");
        let status_output = run_client_while_ticking(
            cx,
            &mut session,
            runba_exe,
            vec!["status".to_owned(), "--profile".to_owned(), profile.clone()],
        )
        .await?;
        let status_json: serde_json::Value =
            serde_json::from_slice(&status_output.stdout).unwrap_or(serde_json::Value::Null);
        record(
            &mut checks,
            "cli_status_reports_isolated_profile_without_touching_production",
            status_output.status.success()
                && status_json["running"] == true
                && status_json["profile"] == profile
                && snap_after_invalid.installed.is_empty(),
            format!(
                "exit={:?} stdout={:?}",
                status_output.status.code(),
                String::from_utf8_lossy(&status_output.stdout).trim()
            ),
        );

        mark("queue-beta-before-confirm");
        let queue_beta_output = run_client_while_ticking(
            cx,
            &mut session,
            runba_exe,
            cli_open_args(&package_beta, root, &profile, shortcut),
        )
        .await?;
        pump(cx, &mut session, 4).await?;
        let queue_beta_stdout = String::from_utf8_lossy(&queue_beta_output.stdout).into_owned();
        let snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "queued_package_waits_for_current_alpha_confirmation",
            queue_beta_output.status.success()
                && queue_beta_stdout.contains("已转交打开插件包请求")
                && snap.confirmation.as_deref() == Some(alpha_id)
                && snap.queued.iter().any(|name| name.contains("Beta"))
                && snap
                    .notice
                    .as_ref()
                    .is_some_and(|(title, _)| title == "已加入打开队列"),
            format!(
                "confirmation={:?} queued={:?} notice={:?}",
                snap.confirmation, snap.queued, snap.notice
            ),
        );

        mark("confirm-alpha-install-one-by-one");
        confirm_install_now(cx, center)?;
        let after_confirm = wait_for(cx, &mut session, Duration::from_secs(25), |cx, _| {
            let snap = center_summary(cx, center)?;
            if !snap.job
                && snap.confirmation.as_deref() == Some(beta_id)
                && snap.installed.iter().any(|id| id == alpha_id)
                && !snap.installed.iter().any(|id| id == beta_id)
            {
                Ok(Some(snap))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "install_confirmed_only_for_explicit_package_and_next_waits_for_own_confirmation",
            after_confirm.installed.iter().any(|id| id == alpha_id)
                && !after_confirm.installed.iter().any(|id| id == beta_id)
                && after_confirm.confirmation.as_deref() == Some(beta_id)
                && after_confirm.queued.is_empty(),
            format!(
                "installed={:?} confirmation={:?} queued={:?} notice={:?}",
                after_confirm.installed,
                after_confirm.confirmation,
                after_confirm.queued,
                after_confirm.notice
            ),
        );

        mark("cancel-beta-after-install");
        cancel_confirmation_now(cx, center)?;
        let snap_installed = wait_for_idle_center(cx, &mut session, center).await?;
        record(
            &mut checks,
            "cancel_queued_package_after_install_keeps_only_confirmed_install",
            !snap_installed.job
                && snap_installed.confirmation.is_none()
                && snap_installed.installed.iter().any(|id| id == alpha_id)
                && !snap_installed.installed.iter().any(|id| id == beta_id),
            format!(
                "installed={:?} confirmation={:?}",
                snap_installed.installed, snap_installed.confirmation
            ),
        );

        mark("clear-data-modal-busy-queue");
        cx.update(|app| {
            center
                .update(app, |view, _window, cx| {
                    view.request_clear_data_confirmation(alpha_id, cx);
                })
                .map_err(|error| format!("打开清除数据模态失败：{error}"))
        })?;
        let clear_snap = wait_for(cx, &mut session, Duration::from_secs(10), |cx, _| {
            let snap = center_summary(cx, center)?;
            if snap.clear_data.as_deref() == Some(alpha_id) && !snap.job {
                Ok(Some(snap))
            } else {
                Ok(None)
            }
        })
        .await?;
        let gamma_output = run_client_while_ticking(
            cx,
            &mut session,
            runba_exe,
            cli_open_args(&package_gamma, root, &profile, shortcut),
        )
        .await?;
        pump(cx, &mut session, 4).await?;
        let snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "clear_data_modal_preserved_and_open_queued_with_receipt",
            clear_snap.clear_data.as_deref() == Some(alpha_id)
                && gamma_output.status.success()
                && snap.clear_data.as_deref() == Some(alpha_id)
                && snap.confirmation.is_none()
                && !snap.job
                && snap.queued.iter().any(|name| name.contains("Gamma"))
                && snap.installed.iter().any(|id| id == alpha_id)
                && !snap.installed.iter().any(|id| id == gamma_id)
                && snap.notice.as_ref().is_some_and(|(title, message)| {
                    title == "已加入打开队列" && message.contains("Gamma")
                }),
            format!(
                "clear_data={:?} confirmation={:?} queued={:?} installed={:?} notice={:?}",
                snap.clear_data, snap.confirmation, snap.queued, snap.installed, snap.notice
            ),
        );
        cx.update(|app| {
            center
                .update(app, |view, _window, cx| {
                    view.cancel_clear_data_confirmation(cx);
                })
                .map_err(|error| format!("取消清除数据模态失败：{error}"))
        })?;
        let _ = wait_for_confirmation(cx, &mut session, gamma_id).await?;
        let snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "clear_data_cancel_drains_queued_package_to_preflight_confirmation",
            !snap.job
                && snap.clear_data.is_none()
                && snap.confirmation.as_deref() == Some(gamma_id)
                && snap.installed.iter().any(|id| id == alpha_id)
                && !snap.installed.iter().any(|id| id == gamma_id)
                && snap.queued.is_empty(),
            format!(
                "confirmation={:?} installed={:?} queued={:?}",
                snap.confirmation, snap.installed, snap.queued
            ),
        );
        cancel_confirmation_now(cx, center)?;
        let _ = wait_for_idle_center(cx, &mut session, center).await?;

        mark("background-job-busy-queue");
        cx.update(|app| {
            center
                .update(app, |view, _window, cx| {
                    view.import_local_path(package_alpha.clone(), cx);
                    view.import_local_path(package_beta.clone(), cx);
                })
                .map_err(|error| format!("启动后台任务忙碌测试失败：{error}"))
        })?;
        let busy_snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "background_job_busy_queues_second_open_without_dropping",
            busy_snap.job
                && busy_snap.queued.iter().any(|name| name.contains("Beta"))
                && busy_snap.notice.as_ref().is_some_and(|(title, message)| {
                    title == "已加入打开队列" && message.contains("Beta")
                }),
            format!(
                "job={} queued={:?} notice={:?}",
                busy_snap.job, busy_snap.queued, busy_snap.notice
            ),
        );
        let _ = wait_for_confirmation(cx, &mut session, alpha_id).await?;
        let snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "background_job_completion_shows_first_confirmation_with_next_still_queued",
            !snap.job
                && snap.confirmation.as_deref() == Some(alpha_id)
                && snap.queued.iter().any(|name| name.contains("Beta")),
            format!(
                "confirmation={:?} queued={:?}",
                snap.confirmation, snap.queued
            ),
        );
        cancel_confirmation_now(cx, center)?;
        let _ = wait_for_confirmation(cx, &mut session, beta_id).await?;
        let snap = center_summary(cx, center)?;
        record(
            &mut checks,
            "cancel_first_confirmation_after_job_shows_second",
            !snap.job && snap.confirmation.as_deref() == Some(beta_id) && snap.queued.is_empty(),
            format!(
                "confirmation={:?} queued={:?}",
                snap.confirmation, snap.queued
            ),
        );
        cancel_confirmation_now(cx, center)?;
        let _ = wait_for_idle_center(cx, &mut session, center).await?;

        mark("recovery-banner-busy-queue");
        let recovery_view = {
            let backend = session
                .live_plugins()
                .and_then(|live| live.center_backend())
                .ok_or_else(|| "插件中心后台不可用".to_owned())?;
            let installed_snapshot = backend.installed_snapshot();
            let initial = InitialData {
                market: backend.market_status(),
                catalog: backend.current_catalog(),
                installed: installed_snapshot.installed,
                retained: installed_snapshot.retained,
                recovery: Some(RecoveryReport {
                    txn_id: "p25o-recovery-busy".to_owned(),
                    outcome: RecoveryOutcome::BeforeSwitchCleaned {
                        plugin_id: alpha_id.to_owned(),
                        attempted_version: "0.9.0".to_owned(),
                    },
                    detail: "P25o 恢复提示忙碌态回归".to_owned(),
                }),
            };
            cx.update(|app| {
                app.new(|cx| {
                    PluginCenterView::new(
                        backend,
                        initial,
                        PluginCenterViewOptions {
                            theme: CenterTheme::new(ThemeKind::Dark),
                            auto_refresh: false,
                        },
                        cx,
                    )
                })
            })
        };
        cx.update(|app| {
            recovery_view.update(app, |view, cx| {
                view.import_local_path(package_gamma.clone(), cx);
            });
        });
        let recovery_busy = entity_summary(cx, &recovery_view)?;
        record(
            &mut checks,
            "recovery_prompt_busy_queues_open_with_receipt",
            recovery_busy.recovery
                && !recovery_busy.job
                && recovery_busy.confirmation.is_none()
                && recovery_busy
                    .queued
                    .iter()
                    .any(|name| name.contains("Gamma"))
                && recovery_busy
                    .notice
                    .as_ref()
                    .is_some_and(|(title, _)| title == "已加入打开队列"),
            format!(
                "recovery={} job={} queued={:?} notice={:?}",
                recovery_busy.recovery,
                recovery_busy.job,
                recovery_busy.queued,
                recovery_busy.notice
            ),
        );
        cx.update(|app| {
            recovery_view.update(app, |view, cx| {
                view.activate_notice_action(NoticeAction::DismissRecovery, cx);
            });
        });
        let recovery_confirmation = wait_for(cx, &mut session, Duration::from_secs(20), |cx, _| {
            let snap = entity_summary(cx, &recovery_view)?;
            if !snap.job && !snap.recovery && snap.confirmation.as_deref() == Some(gamma_id) {
                Ok(Some(snap))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "dismiss_recovery_drains_queued_open_to_confirmation",
            recovery_confirmation.confirmation.as_deref() == Some(gamma_id)
                && recovery_confirmation.queued.is_empty()
                && recovery_confirmation
                    .installed
                    .iter()
                    .any(|id| id == alpha_id)
                && !recovery_confirmation
                    .installed
                    .iter()
                    .any(|id| id == gamma_id),
            format!(
                "confirmation={:?} queued={:?} installed={:?}",
                recovery_confirmation.confirmation,
                recovery_confirmation.queued,
                recovery_confirmation.installed
            ),
        );
        cx.update(|app| {
            recovery_view.update(app, |view, cx| {
                view.cancel_confirmation(cx);
            });
        });
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, _| {
            let snap = entity_summary(cx, &recovery_view)?;
            if !snap.job && snap.confirmation.is_none() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        drop(recovery_view);

        mark("queue-full-bounded-receipt");
        let full_view = {
            let backend = session
                .live_plugins()
                .and_then(|live| live.center_backend())
                .ok_or_else(|| "插件中心后台不可用".to_owned())?;
            let installed_snapshot = backend.installed_snapshot();
            let initial = InitialData {
                market: backend.market_status(),
                catalog: backend.current_catalog(),
                installed: installed_snapshot.installed,
                retained: installed_snapshot.retained,
                recovery: Some(RecoveryReport {
                    txn_id: "p25o-queue-full".to_owned(),
                    outcome: RecoveryOutcome::BeforeSwitchCleaned {
                        plugin_id: alpha_id.to_owned(),
                        attempted_version: "0.9.0".to_owned(),
                    },
                    detail: "P25o 有界队列满额回执测试".to_owned(),
                }),
            };
            cx.update(|app| {
                app.new(|cx| {
                    PluginCenterView::new(
                        backend,
                        initial,
                        PluginCenterViewOptions {
                            theme: CenterTheme::new(ThemeKind::Dark),
                            auto_refresh: false,
                        },
                        cx,
                    )
                })
            })
        };
        cx.update(|app| {
            full_view.update(app, |view, cx| {
                for index in 0..=runba_plugin_center::MAX_QUEUED_LOCAL_IMPORTS {
                    view.import_local_path(root.join(format!("queue-full-{index}.runba")), cx);
                }
            });
        });
        let full_snap = entity_summary(cx, &full_view)?;
        record(
            &mut checks,
            "queue_is_bounded_deduped_and_over_limit_has_explicit_receipt",
            full_snap.recovery
                && !full_snap.job
                && full_snap.queued.len() == runba_plugin_center::MAX_QUEUED_LOCAL_IMPORTS
                && full_snap.notice.as_ref().is_some_and(|(title, message)| {
                    title == "打开队列已满" && message.contains("16")
                }),
            format!(
                "queued={} notice={:?}",
                full_snap.queued.len(),
                full_snap.notice
            ),
        );
        drop(full_view);

        mark("open-failure-retry");
        session.close_plugin_center_for_test(cx);
        pump(cx, &mut session, 2).await?;
        session.inject_open_file_faults_for_test(1, 2);
        session.queue_open_file_for_test(package_gamma.clone());
        pump(cx, &mut session, 1).await?;
        let failed_once_pending = session.pending_open_file_count_for_test();
        let failed_once_center = session.plugin_center_window().is_some();
        let failed_once_error = session.current_error_item().map(str::to_owned);
        let failed_once_reports = session.open_file_failure_reports_for_test();
        let failed_once_attempts = session.open_file_retry_total_attempts_for_test();
        record(
            &mut checks,
            "missing_runtime_handle_retains_open_path_and_reports_once",
            !failed_once_center
                && failed_once_pending == 1
                && failed_once_error.as_deref() == Some("host:plugin-center")
                && failed_once_reports == 1
                && failed_once_attempts == 1,
            format!(
                "center={failed_once_center} pending={failed_once_pending} error={failed_once_error:?} reports={failed_once_reports} attempts={failed_once_attempts}"
            ),
        );
        session.queue_open_file_for_test(package_beta.clone());
        let recovered_snapshot =
            wait_for(cx, &mut session, Duration::from_secs(25), |cx, session| {
                let Some(window) = session.plugin_center_window() else {
                    return Ok(None);
                };
                let snap = center_summary(cx, window)?;
                if snap.confirmation.as_deref() == Some(gamma_id)
                    && snap.queued.iter().any(|name| name.contains("Beta"))
                {
                    Ok(Some(snap))
                } else {
                    Ok(None)
                }
            })
            .await?;
        let recovered_center = session
            .plugin_center_window()
            .ok_or_else(|| "重试后插件中心窗口未恢复".to_owned())?;
        let recovered_attempts = session.open_file_retry_total_attempts_for_test();
        let recovered_reports = session.open_file_failure_reports_for_test();
        let recovered_pending = session.pending_open_file_count_for_test();
        let recovered_error = session.current_error_item().map(str::to_owned);
        record(
            &mut checks,
            "center_window_failures_backoff_without_repeated_error_card",
            recovered_snapshot.confirmation.as_deref() == Some(gamma_id)
                && recovered_snapshot
                    .queued
                    .iter()
                    .any(|name| name.contains("Beta"))
                && recovered_snapshot.installed.iter().any(|id| id == alpha_id)
                && !recovered_snapshot.installed.iter().any(|id| id == gamma_id)
                && !recovered_snapshot.installed.iter().any(|id| id == beta_id)
                && recovered_pending == 0
                && recovered_error.is_none()
                && recovered_reports == 1
                && recovered_attempts == 3,
            format!(
                "confirmation={:?} queued={:?} installed={:?} pending={recovered_pending} error={recovered_error:?} reports={recovered_reports} attempts={recovered_attempts}",
                recovered_snapshot.confirmation,
                recovered_snapshot.queued,
                recovered_snapshot.installed
            ),
        );
        record(
            &mut checks,
            "preserved_inflight_paths_after_window_failure_keep_fifo_without_auto_install",
            recovered_attempts == 3
                && recovered_snapshot.confirmation.as_deref() == Some(gamma_id)
                && recovered_snapshot
                    .queued
                    .iter()
                    .any(|name| name.contains("Beta")),
            format!(
                "confirmation={:?} queued={:?} attempts={recovered_attempts}",
                recovered_snapshot.confirmation, recovered_snapshot.queued
            ),
        );
        cancel_confirmation_now(cx, recovered_center)?;
        let _ = wait_for_confirmation(cx, &mut session, beta_id).await?;
        cancel_confirmation_now(cx, recovered_center)?;
        let recovered_idle = wait_for_idle_center(cx, &mut session, recovered_center).await?;
        record(
            &mut checks,
            "retried_queue_drains_one_by_one_after_each_cancel",
            recovered_idle.confirmation.is_none()
                && recovered_idle.queued.is_empty()
                && recovered_idle.installed.iter().any(|id| id == alpha_id)
                && !recovered_idle.installed.iter().any(|id| id == beta_id)
                && !recovered_idle.installed.iter().any(|id| id == gamma_id),
            format!(
                "confirmation={:?} queued={:?} installed={:?}",
                recovered_idle.confirmation, recovered_idle.queued, recovered_idle.installed
            ),
        );

        mark("backup-restore-clears-open-queue-and-stale-events");
        let settings_service = session
            .live_plugins()
            .and_then(|live| live.settings_service())
            .ok_or_else(|| "设置服务不可用，无法创建验收备份".to_owned())?;
        let backup = settings_service
            .create_backup("p25o3-restore-cleanup")
            .map_err(|error| format!("创建验收备份失败：{}：{}", error.code(), error.message()))?;
        // 验收持有的服务句柄必须先释放；否则恢复时旧 SQLite 连接仍被克隆句柄占用。
        drop(settings_service);
        session.queue_open_file_for_test(package_gamma.clone());
        let pending_before_restore = session.pending_open_file_count_for_test();
        session.begin_restore_for_test(backup.path.clone());
        wait_for(cx, &mut session, Duration::from_secs(30), |_, session| {
            if !session.restore_in_progress_for_test() && session.ready() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let pending_after_restore = session.pending_open_file_count_for_test();
        let center_after_restore = session.plugin_center_window().is_some();
        let error_after_restore = session.current_error_item().map(str::to_owned);
        let stale_injected = session.enqueue_stale_center_ready_for_test();
        pump(cx, &mut session, 6).await?;
        let center_after_stale = session.plugin_center_window().is_some();
        let pending_after_stale = session.pending_open_file_count_for_test();
        record(
            &mut checks,
            "backup_restore_clears_inflight_open_queue_and_rejects_stale_center_ready",
            pending_before_restore == 1
                && pending_after_restore == 0
                && !center_after_restore
                && error_after_restore.is_none()
                && stale_injected
                && !center_after_stale
                && pending_after_stale == 0,
            format!(
                "backup={:?} pending_before={pending_before_restore} pending_after={pending_after_restore} center_after={center_after_restore} error_after={error_after_restore:?} stale_injected={stale_injected} center_after_stale={center_after_stale} pending_after_stale={pending_after_stale}",
                backup.path
            ),
        );

        mark("shutdown");
        let shutdown = session.shutdown(cx).await;
        record(
            &mut checks,
            "shutdown_cleanup_reported",
            shutdown.cleanup.ipc_stopped
                && shutdown.cleanup.mutex_released
                && shutdown.cleanup.hotkey_unregistered
                && shutdown.host_error.is_none(),
            format!(
                "cleanup={:?} host_error={:?}",
                shutdown.cleanup, shutdown.host_error
            ),
        );

        mark("real-cli-cold-start");
        let cold_profile = format!("p25o-cold-{}", std::process::id());
        let (cold_ok, cold_detail) = verify_cli_cold_start(
            cx,
            runba_exe,
            root,
            &package_alpha,
            &cold_profile,
            "Ctrl+Alt+Shift+F4",
        )
        .await?;
        record(
            &mut checks,
            "real_cli_cold_start_opens_plugin_center_and_quits_cleanly",
            cold_ok,
            cold_detail,
        );
        Ok(checks)
    }
}

/// 跨 GPUI 主线程回传检查结果的共享槽位。
type SharedOutcome = std::sync::Arc<std::sync::Mutex<Option<Result<Vec<Check>, String>>>>;

#[cfg(windows)]
fn run_child_acceptance(_args: &Args) -> Result<Report, String> {
    let desktop_name =
        windows_harness::current_desktop_name().unwrap_or_else(|| "unknown".to_owned());
    if !desktop_name.starts_with("RunbaP25O-") {
        return Err(format!("未运行在 RunbaP25O 私有桌面：{desktop_name}"));
    }
    let worker = resolve_script_worker()?;
    // SAFETY: 只设置当前验收子进程的隔离 sidecar 路径，不修改系统配置或父进程环境。
    unsafe {
        std::env::set_var("RUNBA_SCRIPT_WORKER", &worker);
    }
    let runba_exe = resolve_runba_exe()?;
    let root = std::env::temp_dir().join(format!(
        "runba-p25o-acceptance-{}-{}",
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
    Ok(Report {
        mode: "p25o-open-private-desktop".to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        window_desktop: desktop_name,
        data_scope: "isolated-temp".to_owned(),
        crate_version: env!("CARGO_PKG_VERSION").to_owned(),
        checks,
        pass,
    })
}

#[cfg(windows)]
fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) if error == "help" => {
            println!("用法: p25_open_acceptance [--report <json>]");
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("参数错误：{error}");
            std::process::exit(2);
        }
    };
    if std::env::var("RUNBA_P25O_ON_PRIVATE_DESKTOP")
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
            eprintln!("P25o 验收失败：{error}");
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
        "P25o open-local-package acceptance: {} ({}/{} checks)",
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
