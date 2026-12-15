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
        "minHostVersion": "1.0.0",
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

    use gpui_kit::{AsyncApp, WindowHandle};
    use runba_app_index::IndexConfig;
    use runba_desktop::launcher::{LauncherRuntime, LauncherStartOptions, LivePlugins};
    use runba_infrastructure::{StorageEnvironment, StoragePaths};
    use runba_launcher_view::ThemeKind;
    use runba_platform::SessionConfig;
    use runba_plugin_center::PluginCenterView;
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

    /// 插件中心状态摘要：作业是否运行、确认目标、已安装 ID 与当前提示。
    type CenterSummary = (bool, Option<String>, Vec<String>, Option<(String, String)>);

    /// 读取插件中心当前状态摘要：作业、确认目标与已安装插件 ID。
    fn center_summary(
        cx: &mut AsyncApp,
        window: WindowHandle<PluginCenterView>,
    ) -> Result<CenterSummary, String> {
        cx.update(|app| {
            let view = window
                .read(app)
                .map_err(|error| format!("读取插件中心失败：{error}"))?;
            let state = view.state();
            Ok((
                state.job.is_some(),
                state
                    .confirmation
                    .as_ref()
                    .map(|confirmation| confirmation.report.manifest.id.as_str().to_owned()),
                state
                    .installed
                    .iter()
                    .map(|details| details.summary.id.clone())
                    .collect(),
                state
                    .notice
                    .as_ref()
                    .map(|notice| (notice.title.clone(), notice.message.clone())),
            ))
        })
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
            let (job, confirmation, installed, notice) = center_summary(cx, window)?;
            if confirmation.as_deref() == Some(expected_plugin) && !job {
                Ok(Some(window))
            } else if !job && confirmation.is_none() {
                Err(format!(
                    "未进入确认弹层：installed={installed:?} notice={notice:?}"
                ))
            } else {
                Ok(None)
            }
        })
        .await
    }

    /// 取消当前安装确认弹层并等待状态清空，确保拒绝不触发安装。
    async fn cancel_confirmation(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        window: WindowHandle<PluginCenterView>,
    ) -> Result<(), String> {
        cx.update(|app| {
            window
                .update(app, |view, _window, cx| view.cancel_confirmation(cx))
                .map_err(|error| format!("取消确认失败：{error}"))
        })?;
        wait_for(cx, session, Duration::from_secs(10), |cx, _session| {
            let (job, confirmation, _installed, _notice) = center_summary(cx, window)?;
            if !job && confirmation.is_none() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        Ok(())
    }

    /// 私有桌面内完整验收流程：冷启动转交、已有实例 IPC、确认保护、拒绝重试与非法路径拒绝。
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
        let package_alpha =
            write_runba_package(root, "插件 包 Alpha.runba", alpha_id, "P25 Alpha")?;
        let package_beta = write_runba_package(root, "插件 包 Beta.runba", beta_id, "P25 Beta")?;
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
        let (job, confirmation, installed, notice) = center_summary(cx, center)?;
        record(
            &mut checks,
            "cold_start_opens_precheck_confirmation_without_install",
            !job && confirmation.as_deref() == Some(alpha_id)
                && installed.is_empty()
                && session.plugin_center_window().is_some(),
            format!("confirmation={confirmation:?} installed={installed:?} notice={notice:?}"),
        );

        mark("existing-instance-forward");
        let second_output = run_client_while_ticking(
            cx,
            &mut session,
            runba_exe,
            vec![
                package_beta.to_string_lossy().into_owned(),
                "--isolated-root".to_owned(),
                root.to_string_lossy().into_owned(),
                "--profile".to_owned(),
                profile.clone(),
                "--shortcut".to_owned(),
                shortcut.to_owned(),
            ],
        )
        .await?;
        pump(cx, &mut session, 4).await?;
        let second_stdout = String::from_utf8_lossy(&second_output.stdout).into_owned();
        let second_stderr = String::from_utf8_lossy(&second_output.stderr).into_owned();
        let (job, confirmation, installed, _notice) = center_summary(cx, center)?;
        record(
            &mut checks,
            "existing_instance_accepts_unicode_path_and_keeps_current_confirmation",
            second_output.status.success()
                && second_stdout.contains("已转交打开插件包请求")
                && !job
                && confirmation.as_deref() == Some(alpha_id)
                && installed.is_empty(),
            format!(
                "exit={:?} stdout={second_stdout:?} stderr={second_stderr:?} confirmation={confirmation:?} installed={installed:?}",
                second_output.status.code()
            ),
        );

        mark("reject-and-retry");
        cancel_confirmation(cx, &mut session, center).await?;
        let (job, confirmation, installed, _notice) = center_summary(cx, center)?;
        record(
            &mut checks,
            "cancelled_confirmation_does_not_install",
            !job && confirmation.is_none() && installed.is_empty(),
            format!("confirmation={confirmation:?} installed={installed:?}"),
        );
        let retry_output = run_client_while_ticking(
            cx,
            &mut session,
            runba_exe,
            vec![
                package_alpha.to_string_lossy().into_owned(),
                "--isolated-root".to_owned(),
                root.to_string_lossy().into_owned(),
                "--profile".to_owned(),
                profile.clone(),
                "--shortcut".to_owned(),
                shortcut.to_owned(),
            ],
        )
        .await?;
        let retry_stdout = String::from_utf8_lossy(&retry_output.stdout).into_owned();
        let retry_stderr = String::from_utf8_lossy(&retry_output.stderr).into_owned();
        let center_retry = wait_for_confirmation(cx, &mut session, alpha_id).await?;
        let (job_retry, confirmation_retry, installed_retry, _notice) =
            center_summary(cx, center_retry)?;
        record(
            &mut checks,
            "retry_after_reject_reopens_confirmation_without_install",
            retry_output.status.success()
                && retry_stdout.contains("已转交打开插件包请求")
                && !job_retry
                && confirmation_retry.as_deref() == Some(alpha_id)
                && installed_retry.is_empty(),
            format!(
                "exit={:?} stdout={retry_stdout:?} stderr={retry_stderr:?} confirmation={confirmation_retry:?} installed={installed_retry:?}",
                retry_output.status.code()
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
        let (_, confirmation_after_invalid, installed_after_invalid, _) =
            center_summary(cx, center_retry)?;
        record(
            &mut checks,
            "invalid_paths_leave_existing_confirmation_and_install_state_unchanged",
            confirmation_after_invalid.as_deref() == Some(alpha_id)
                && installed_after_invalid.is_empty(),
            format!(
                "confirmation={confirmation_after_invalid:?} installed={installed_after_invalid:?}"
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
                && installed_after_invalid.is_empty(),
            format!(
                "exit={:?} stdout={:?}",
                status_output.status.code(),
                String::from_utf8_lossy(&status_output.stdout).trim()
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
