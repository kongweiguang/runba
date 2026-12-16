// @author kongweiguang

//! P10 真实启动器私有桌面验收示例（Windows）。
//!
//! 默认入口先在系统临时目录创建隔离根，再创建 `RunbaP10-*` 私有桌面并把自身
//! 重启到该桌面；子进程只在私有桌面内：
//! 1. 准备临时应用夹具（复制/硬链接当前示例为临时应用，`--fixture-app` 模式写
//!    标记文件后退出，不访问用户应用）；
//! 2. 启动真实 `runba.exe` 子进程，验证 IPC status/toggle/rebind/quit、窗口矩形、
//!    真实进程退出码与资源回收，全部使用 `--isolated-root` 的临时存储/索引；
//! 3. 用同一套 `LauncherRuntime`（P05+P06+P07+P08+P09）在私有桌面打开真实 GPUI
//!    窗口，验证真实索引/懒图标/查询取消/别名/固定/历史、成功隐藏、失败错误卡、
//!    重扫与固定项持久化，并读回真实 D3D 渲染帧保存暗亮截图。
//!
//! 不切换桌面、不抓取用户桌面、不读写系统剪贴板、不安装钩子、不联网、不提权；
//! 报告写到 `target/p10-acceptance.json`（可用 `--report` 覆盖），失败时返回非零。

#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{
    App, AppContext as _, AsyncApp, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PlatformInput, Window, WindowHandle, point, px,
};
use runba_app_index::IndexConfig;
use runba_desktop::launcher::{LauncherRuntime, LauncherStartOptions, PluginIntegration};
use runba_infrastructure::{
    IsolatedWorkspace, LogConfig, SqliteConfig, StorageEnvironment, StoragePaths, StorageService,
};
use runba_launcher_view::controller::PinnedManageAction;
use runba_launcher_view::{ItemMenuAction, ThemeKind};
use runba_platform::SessionConfig;
use runba_settings_view::{SETTINGS_KEY, SETTINGS_NAMESPACE, SettingsState, validate_state};
use serde::{Deserialize, Serialize};

/// 协议视图快照中的单条别名渲染摘要：稳定 ID、别名原文与命中高亮数量。
type PinnedViewItem = (String, Option<String>, usize);
/// 固定项视图快照：当前可见顺序与别名渲染摘要列表。
type PinnedViewSnapshot = (Vec<String>, Vec<PinnedViewItem>);

/// P25g 私有桌面验收用最小插件接线：只记录独立快捷键请求，不启动设置窗口或真实系统热键。
struct RecordingIntegration {
    shortcuts: Arc<Mutex<Vec<String>>>,
}

impl PluginIntegration for RecordingIntegration {
    /// 记录管理栏“快捷键”动作回传的稳定条目 ID，供后续核对跨模块接线点。
    fn request_shortcut(&self, item_id: &str) {
        self.shortcuts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(item_id.to_owned());
    }
}

/// 临时应用夹具图标：复用 launcher-view 已有 PNG 资产，写入隔离目录验证懒图标。
const FIXTURE_ICON_PNG: &[u8] = include_bytes!("../../launcher-view/assets/icons/calculator.png");

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Check {
    name: String,
    pass: bool,
    detail: String,
}

impl Check {
    /// 记录通过检查及本次实测证据文本。
    fn pass(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: true,
            detail: detail.into(),
        }
    }

    /// 记录失败检查，保留实际值供报告定位。
    fn fail(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: false,
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ScreenshotInfo {
    file: String,
    theme: String,
    scenario: String,
    width: u32,
    height: u32,
    viewport_width: f32,
    viewport_height: f32,
    layout_height: f32,
    columns: usize,
    sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ProcessSummary {
    executable: String,
    pid: u32,
    exit_code: u32,
    stdout_contains_clean: bool,
    status_before_quit: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Report {
    mode: String,
    os: String,
    arch: String,
    window_desktop: String,
    data_scope: String,
    real_process: ProcessSummary,
    checks: Vec<Check>,
    screenshots: Vec<ScreenshotInfo>,
    pass: bool,
}

/// 验收参数：报告、截图目录和可选的运行输出；未知参数直接失败避免误跑。
#[derive(Clone)]
struct Args {
    report: PathBuf,
    screenshots: Option<PathBuf>,
}

/// 解析命令行参数；不把仓库绝对路径硬编码进示例。
fn parse_args() -> Result<Args, String> {
    let mut report = PathBuf::from("target/p10-acceptance.json");
    let mut screenshots = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--report" => {
                report = PathBuf::from(args.next().ok_or_else(|| "--report 缺少路径".to_owned())?);
            }
            "--screenshots" => {
                screenshots = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--screenshots 缺少目录".to_owned())?,
                ));
            }
            "--help" | "-h" => return Err("help".to_owned()),
            other => return Err(format!("未知参数：{other}")),
        }
    }
    Ok(Args {
        report,
        screenshots,
    })
}

/// 在私有桌面中运行的子进程入口；非 Windows 平台不执行本验收。
#[cfg(windows)]
mod windows_harness {
    use super::*;
    use std::ffi::{OsStr, c_void};
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use std::ptr;
    use std::sync::atomic::{AtomicU64, Ordering};

    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CreateProcessW, GetCurrentThreadId, GetExitCodeProcess,
        PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess,
        WaitForSingleObject,
    };

    static NEXT_CHILD_ID: AtomicU64 = AtomicU64::new(1);

    /// 把字符串转成以 NUL 结尾的 UTF-16 数组，供 Win32 W 接口使用。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 按 Windows 命令行规则引用单个参数，支持路径空格与嵌入引号。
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

    /// 查询当前线程所属桌面名称，用来确认验收只在私有桌面运行。
    pub fn current_desktop_name() -> Option<String> {
        // SAFETY: 只读取当前线程桌面对象名称到栈上定长缓冲区。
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

    /// 创建私有桌面并把自身重启到该桌面；返回值是子进程退出码，结束后关闭桌面。
    pub fn run_on_private_desktop() -> Result<u32, String> {
        let exe = std::env::current_exe().map_err(|error| format!("获取自身路径失败：{error}"))?;
        let desktop_name = format!("RunbaP10-{}", std::process::id());
        let desktop_wide = wide(&desktop_name);
        // SAFETY: CreateDesktopW 只创建新的私有桌面，不切换当前桌面。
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
        // SAFETY: 只标记子进程运行在私有桌面；隔离根已由父进程通过环境继承。
        unsafe {
            std::env::set_var("RUNBA_P10_ON_PRIVATE_DESKTOP", "1");
            std::env::set_var("RUNBA_P10_DESKTOP_NAME", &desktop_name);
        }
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: 命令行缓冲区可写且以 NUL 结尾；只把子进程放到新私有桌面。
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
            // SAFETY: desktop 由本函数创建且只关闭一次。
            unsafe {
                CloseDesktop(desktop);
            }
            return Err(format!("CreateProcessW 失败：{error}"));
        }
        // SAFETY: process 由成功的 CreateProcessW 填充；等待后读取真实退出码并关闭句柄。
        let code = unsafe {
            WaitForSingleObject(
                process.hProcess,
                windows_sys::Win32::System::Threading::INFINITE,
            );
            let mut code = 1u32;
            GetExitCodeProcess(process.hProcess, &mut code);
            CloseHandle(process.hThread);
            CloseHandle(process.hProcess);
            CloseDesktop(desktop);
            code
        };
        Ok(code)
    }

    /// 真实 runba 子进程句柄与输出临时文件；Drop 兜底终止并清理。
    struct RealRunbaChild {
        process: HANDLE,
        pid: u32,
        stdout_path: PathBuf,
        stderr_path: PathBuf,
    }

    impl RealRunbaChild {
        /// 把真实 runba 二进制放到指定私有桌面启动，并把输出重定向到隔离临时文件。
        fn spawn(desktop_name: &str, exe: &Path, args: &[String]) -> Result<Self, String> {
            let mut command_line = quote_arg(exe.as_os_str());
            for arg in args {
                command_line.push(' ');
                command_line.push_str(&quote_arg(OsStr::new(arg)));
            }
            let mut cmdline_wide = wide(&command_line);
            let exe_wide = wide(&exe.to_string_lossy());
            let desktop_wide = wide(desktop_name);
            let temp = std::env::temp_dir();
            let id = format!(
                "{}-{}",
                std::process::id(),
                NEXT_CHILD_ID.fetch_add(1, Ordering::SeqCst)
            );
            let stdout_path = temp.join(format!("runba-p10-{id}.out"));
            let stderr_path = temp.join(format!("runba-p10-{id}.err"));
            let stdout_file = fs::File::create(&stdout_path)
                .map_err(|error| format!("创建子进程 stdout 失败：{error}"))?;
            let stderr_file = fs::File::create(&stderr_path)
                .map_err(|error| format!("创建子进程 stderr 失败：{error}"))?;
            let stdin_file =
                fs::File::open("NUL").map_err(|error| format!("打开 NUL 失败：{error}"))?;
            let stdout_handle = stdout_file.as_raw_handle() as HANDLE;
            let stderr_handle = stderr_file.as_raw_handle() as HANDLE;
            let stdin_handle = stdin_file.as_raw_handle() as HANDLE;
            for handle in [stdout_handle, stderr_handle, stdin_handle] {
                // SAFETY: 只继承本函数创建的输出文件与 NUL，不继承其他句柄。
                assert_ne!(
                    unsafe {
                        SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)
                    },
                    0,
                    "设置子进程句柄继承失败"
                );
            }
            let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
            startup.dwFlags = STARTF_USESTDHANDLES;
            startup.hStdInput = stdin_handle;
            startup.hStdOutput = stdout_handle;
            startup.hStdError = stderr_handle;
            let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: 指针均指向函数内有效 NUL 结尾缓冲区；桌面为已创建的私有桌面。
            let created = unsafe {
                CreateProcessW(
                    exe_wide.as_ptr(),
                    cmdline_wide.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    1,
                    CREATE_NO_WINDOW,
                    ptr::null(),
                    ptr::null(),
                    &startup,
                    &mut process,
                )
            };
            drop(stdout_file);
            drop(stderr_file);
            drop(stdin_file);
            if created == 0 {
                let error = std::io::Error::last_os_error();
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                return Err(format!("启动真实 runba 失败：{error}"));
            }
            // SAFETY: 线程句柄不再需要，立即关闭；进程句柄由本结构持有。
            unsafe {
                CloseHandle(process.hThread);
            }
            Ok(Self {
                process: process.hProcess,
                pid: process.dwProcessId,
                stdout_path,
                stderr_path,
            })
        }

        /// 有界等待子进程退出并返回退出码；超时终止自己的子进程并报错。
        fn wait_exit(&self, timeout: Duration) -> Result<u32, String> {
            let deadline = Instant::now() + timeout;
            loop {
                let millis = Duration::from_millis(20).as_millis() as u32;
                // SAFETY: process 句柄由本结构独占持有。
                let waited = unsafe { WaitForSingleObject(self.process, millis) };
                match waited {
                    WAIT_OBJECT_0 => {
                        let mut code = 0u32;
                        // SAFETY: 进程已 signaled，读取真实退出码。
                        assert_ne!(unsafe { GetExitCodeProcess(self.process, &mut code) }, 0);
                        return Ok(code);
                    }
                    WAIT_TIMEOUT => {
                        if Instant::now() >= deadline {
                            let stdout = self.stdout_text();
                            let stderr = self.stderr_text();
                            return Err(format!(
                                "等待真实 runba 退出超时；stdout:\n{stdout}\nstderr:\n{stderr}"
                            ));
                        }
                    }
                    other => return Err(format!("等待子进程返回未知状态 {other}")),
                }
            }
        }

        /// 读取重定向的 stdout 文件。
        fn stdout_text(&self) -> String {
            fs::read_to_string(&self.stdout_path).unwrap_or_default()
        }

        /// 读取重定向的 stderr 文件。
        fn stderr_text(&self) -> String {
            fs::read_to_string(&self.stderr_path).unwrap_or_default()
        }
    }

    impl Drop for RealRunbaChild {
        /// 失败路径兜底终止并等待真实进程结束，清理临时输出文件。
        fn drop(&mut self) {
            // SAFETY: 只终止本结构启动且尚未退出的子进程。
            unsafe {
                if WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT {
                    TerminateProcess(self.process, 137);
                    WaitForSingleObject(self.process, 5000);
                }
                CloseHandle(self.process);
            }
            let _ = fs::remove_file(&self.stdout_path);
            let _ = fs::remove_file(&self.stderr_path);
        }
    }

    /// 运行不带窗口的 runba IPC 客户端命令并返回输出；不注册桌面窗口。
    pub fn run_client(exe: &Path, args: &[&str]) -> Result<std::process::Output, String> {
        use std::os::windows::process::CommandExt;
        std::process::Command::new(exe)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|error| format!("启动 runba 客户端失败：{error}"))
    }

    /// 等待真实服务进程响应 status 并返回 JSON；超时附带真实输出诊断。
    fn wait_status(
        child: &RealRunbaChild,
        exe: &Path,
        profile: &str,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let output = run_client(exe, &["status", "--profile", profile])?;
            if output.status.success()
                && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&output.stdout)
                && value["running"] == serde_json::Value::Bool(true)
            {
                return Ok(value);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "等待真实 runba 就绪超时；stdout:\n{}\nstderr:\n{}",
                    child.stdout_text(),
                    child.stderr_text()
                ));
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// 启动并验收真实 runba 进程：单实例转发、显示/隐藏矩形、改键与退出回收。
    pub fn verify_real_process(
        desktop_name: &str,
        runba_exe: &Path,
        isolated_root: &str,
        profile: &str,
        shortcut: &str,
        rebound: &str,
    ) -> Result<ProcessSummary, String> {
        let args = vec![
            "start".to_owned(),
            "--profile".to_owned(),
            profile.to_owned(),
            "--shortcut".to_owned(),
            shortcut.to_owned(),
            "--hidden".to_owned(),
            "--isolated-root".to_owned(),
            isolated_root.to_owned(),
        ];
        let child = RealRunbaChild::spawn(desktop_name, runba_exe, &args)?;
        let status = wait_status(&child, runba_exe, profile, Duration::from_secs(15))?;
        if status["pid"] != serde_json::json!(child.pid) {
            return Err(format!("真实进程 PID 不一致：{status}"));
        }
        if status["visible"] != serde_json::Value::Bool(false) {
            return Err(format!("--hidden 启动不应显示窗口：{status}"));
        }
        if status["shortcut"]["state"] != "active" {
            return Err(format!("真实进程热键未生效：{status}"));
        }
        // 第二个同 profile 进程必须转发 show 后退出且 PID 不变。
        let second_args = args.clone();
        let second = RealRunbaChild::spawn(desktop_name, runba_exe, &second_args)?;
        let second_code = second.wait_exit(Duration::from_secs(10))?;
        if second_code != 0 || !second.stdout_text().contains("已在运行") {
            return Err(format!(
                "第二实例未转发显示请求：code={second_code} stdout={} stderr={}",
                second.stdout_text(),
                second.stderr_text()
            ));
        }
        let forward_status = wait_status(&child, runba_exe, profile, Duration::from_secs(10))?;
        if forward_status["pid"] != serde_json::json!(child.pid)
            || forward_status["visible"] != serde_json::Value::Bool(true)
        {
            return Err(format!("转发 show 后状态不正确：{forward_status}"));
        }
        let placement = &forward_status["lastPlacement"];
        let rect = &forward_status["visibleRect"];
        let work = &placement["workArea"];
        let rx = rect["x"].as_i64().unwrap_or_default();
        let ry = rect["y"].as_i64().unwrap_or_default();
        let rw = rect["width"].as_i64().unwrap_or_default();
        let rh = rect["height"].as_i64().unwrap_or_default();
        let wx = work["x"].as_i64().unwrap_or_default();
        let wy = work["y"].as_i64().unwrap_or_default();
        let ww = work["width"].as_i64().unwrap_or_default();
        let wh = work["height"].as_i64().unwrap_or_default();
        if rw <= 0
            || rh <= 0
            || rx < wx
            || ry < wy
            || rx + rw > wx + ww
            || ry + rh > wy + wh
            || rect["x"] != placement["rect"]["x"]
            || rect["y"] != placement["rect"]["y"]
            || rect["width"] != placement["rect"]["width"]
        {
            return Err(format!(
                "真实窗口矩形无效：rect={rect} placement={placement}"
            ));
        }
        // IPC toggle 隐藏/显示、rebind 新快捷键，均验证真实状态返回。
        let hide = run_client(runba_exe, &["toggle", "--profile", profile])?;
        if !hide.status.success() {
            return Err(format!(
                "toggle 隐藏失败：{}",
                String::from_utf8_lossy(&hide.stderr)
            ));
        }
        let hide_status: serde_json::Value = serde_json::from_slice(&hide.stdout)
            .map_err(|error| format!("解析 toggle 隐藏响应失败：{error}"))?;
        if hide_status["visible"] != serde_json::Value::Bool(false)
            || !hide_status["visibleRect"].is_null()
        {
            return Err(format!("隐藏后状态不正确：{hide_status}"));
        }
        let show = run_client(runba_exe, &["toggle", "--profile", profile])?;
        if !show.status.success() {
            return Err(format!(
                "toggle 显示失败：{}",
                String::from_utf8_lossy(&show.stderr)
            ));
        }
        let rebound_out = run_client(runba_exe, &["rebind", rebound, "--profile", profile])?;
        if !rebound_out.status.success() {
            return Err(format!(
                "rebind 失败：{}",
                String::from_utf8_lossy(&rebound_out.stderr)
            ));
        }
        let rebound_status: serde_json::Value = serde_json::from_slice(&rebound_out.stdout)
            .map_err(|error| format!("解析 rebind 响应失败：{error}"))?;
        if rebound_status["shortcut"]["state"] != "active"
            || rebound_status["shortcut"]["active"] != rebound
        {
            return Err(format!("改键后热键状态不正确：{rebound_status}"));
        }
        let quit = run_client(runba_exe, &["quit", "--profile", profile])?;
        if !quit.status.success() {
            return Err(format!(
                "quit 失败：{}",
                String::from_utf8_lossy(&quit.stderr)
            ));
        }
        let exit_code = child.wait_exit(Duration::from_secs(10))?;
        let stdout = child.stdout_text();
        let stdout_contains_clean = stdout.contains("有序退出") && stdout.contains("清理=true");
        if exit_code != 0 || !stdout_contains_clean {
            return Err(format!(
                "真实进程未有序退出：code={exit_code} stdout={stdout} stderr={}",
                child.stderr_text()
            ));
        }
        Ok(ProcessSummary {
            executable: runba_exe
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            pid: child.pid,
            exit_code,
            stdout_contains_clean,
            status_before_quit: "visible+rebound".to_owned(),
        })
    }
}

/// 非 Windows 平台不执行私有桌面验收。
#[cfg(not(windows))]
fn main() {
    eprintln!("P10 真实私有桌面验收当前只在 Windows 主机运行");
    std::process::exit(2);
}

/// 计算 SHA-256 十六进制字符串，供截图清单核对；不引入额外依赖。
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (index, word) in w.iter_mut().take(16).enumerate() {
            let start = index * 4;
            *word = u32::from_be_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut result = String::with_capacity(64);
    for word in h {
        result.push_str(&format!("{word:08x}"));
    }
    result
}

/// 构造最小合法 Windows .lnk，包含 LinkInfo 目标、参数与图标位置。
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

/// 写标记文件供临时应用夹具证明真实进程启动；由 `--fixture-app` 子进程调用。
fn run_fixture_app(marker: &Path) -> ! {
    if let Err(error) = fs::write(marker, b"fixture-app-ran") {
        eprintln!("临时应用写标记失败：{error}");
        std::process::exit(1);
    }
    std::process::exit(0);
}

/// 将真实 runba 可执行文件路径解析出来；需要先构建桌面二进制。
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
            "找不到真实 runba 二进制：请先执行 cargo build --locked -p runba-desktop --bin runba（期望 {}）",
            candidate.display()
        ))
    }
}

/// 复用当前示例可执行文件创建临时应用目标；硬链接失败时复制到隔离根。
fn link_or_copy(source: &Path, destination: &Path) -> Result<(), String> {
    if fs::hard_link(source, destination).is_ok() {
        return Ok(());
    }
    fs::copy(source, destination)
        .map(|_| ())
        .map_err(|error| format!("复制临时应用失败：{error}"))
}

/// 真实窗口验收在 GPUI 主线程内的检查与截图结果。
struct InProcessOutcome {
    checks: Vec<Check>,
    screenshots: Vec<ScreenshotInfo>,
}

/// 主链路需在真实窗口验证。视图等待失败标明对应操作，避免多个异步步骤共用同一超时报错。
#[cfg(windows)]
async fn run_in_process(
    cx: &mut AsyncApp,
    root: &Path,
    runba_exe: &Path,
    args: &Args,
) -> Result<InProcessOutcome, String> {
    let mut checks = Vec::new();
    let mut screenshots = Vec::new();
    let profile = format!("p10-gui-{}", std::process::id());
    let shortcut = "Ctrl+Alt+Shift+F11";
    let paths = StoragePaths::under_root(StorageEnvironment::Test, root)
        .map_err(|error| format!("构造隔离存储路径失败：{error}"))?;
    let apps = root.join("apps");
    fs::create_dir_all(&apps).map_err(|error| format!("创建隔离应用目录失败：{error}"))?;
    let fixture_exe = root.join("RunbaTempApp.exe");
    link_or_copy(
        &std::env::current_exe().map_err(|e| format!("当前程序路径失败：{e}"))?,
        &fixture_exe,
    )?;
    let icon_file = root.join("fixture-icon.png");
    fs::write(&icon_file, FIXTURE_ICON_PNG)
        .map_err(|error| format!("写入隔离图标失败：{error}"))?;
    let marker = root.join("fixture-marker.txt");
    let fixture_args = format!("--fixture-app \"{}\"", marker.to_string_lossy());
    write_lnk(
        &apps,
        "Runba Temp App",
        &fixture_exe,
        &fixture_args,
        &icon_file,
    );

    let session_config = SessionConfig {
        profile: profile.clone(),
        shortcut: shortcut.to_owned(),
        show_on_start: true,
        logical_width: 800.0,
        logical_height: 560.0,
        product_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let shortcuts = Arc::new(Mutex::new(Vec::new()));
    let integration: Arc<dyn PluginIntegration> = Arc::new(RecordingIntegration {
        shortcuts: Arc::clone(&shortcuts),
    });
    let make_options = |theme: ThemeKind| LauncherStartOptions {
        session: session_config.clone(),
        show_when_ready: true,
        storage_paths: paths.clone(),
        index_config: IndexConfig::only_directories([apps.clone()]),
        // 验收显式调用 refresh_index 控制刷新时序，避免周期刷新与失败重扫竞态。
        refresh_interval: Duration::from_secs(30),
        theme,
        integration: Arc::clone(&integration),
    };
    let mut session =
        cx.update(|app| LauncherRuntime::start(app, make_options(ThemeKind::Dark)))?;
    wait_until(cx, &mut session, Duration::from_secs(15), |session| {
        session.ready() && session.window().is_some()
    })
    .await?;
    let item_id = session
        .catalog()
        .keys()
        .next()
        .cloned()
        .ok_or_else(|| "真实索引未发现临时应用条目".to_owned())?;
    let item_title = session
        .catalog()
        .get(&item_id)
        .map(|item| item.title.clone())
        .unwrap_or_default();
    record(
        &mut checks,
        "real_index_and_no_plugins",
        item_title == "Runba Temp App"
            && session.catalog().len() == 1
            && session
                .index_report()
                .is_some_and(|report| report.entry_count == 1),
        format!(
            "entries={} title={:?} rebuilt={:?}",
            session.catalog().len(),
            item_title,
            session.index_report().map(|report| report.rebuilt)
        ),
    );
    // 懒图标：真实 P07 只应在条目显示后派生 PNG 字节并写入隔离缓存。
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        matches!(
            session.catalog().get(&item_id).map(|item| &item.icon),
            Some(runba_launcher_view::IconSpec::Png(_))
        )
    })
    .await?;
    record(
        &mut checks,
        "lazy_real_icon_cached",
        paths.icon_cache_dir().is_dir()
            && matches!(
                session.catalog().get(&item_id).map(|item| &item.icon),
                Some(runba_launcher_view::IconSpec::Png(_))
            ),
        format!("cache_dir_exists={}", paths.icon_cache_dir().is_dir()),
    );
    settle(cx, &mut session).await?;

    // 固定首项（真实 Ctrl+D 按键 → PinChanged → P06 持久化）并截取暗/亮首页。
    dispatch_key(cx, &session, "d", None, true, false, false)?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().pinned_ids.iter().any(|id| id == &item_id) && session.window().is_some()
    })
    .await?;
    settle(cx, &mut session).await?;
    let pinned_groups = groups(cx, &session);
    record(
        &mut checks,
        "real_pin_persisted_to_state",
        pinned_groups.iter().any(|(kind, titles)| {
            kind == "pinned" && titles.contains(&"Runba Temp App".to_owned())
        }) && session.state().pinned_ids == vec![item_id.clone()],
        format!("pinned_ids={:?}", session.state().pinned_ids),
    );
    push_shot(
        &mut screenshots,
        capture_if(
            cx,
            &mut session,
            args.screenshots.as_deref(),
            "dark-home-real.png",
            "dark",
            "real-home-pinned",
        )
        .await?,
    );
    session.set_theme(cx, ThemeKind::Light);
    settle(cx, &mut session).await?;
    push_shot(
        &mut screenshots,
        capture_if(
            cx,
            &mut session,
            args.screenshots.as_deref(),
            "light-home-real.png",
            "light",
            "real-home-pinned",
        )
        .await?,
    );
    session.set_theme(cx, ThemeKind::Dark);
    settle(cx, &mut session).await?;

    // Ctrl+K → 菜单“设置别名…” → 内联输入 demo → Enter，查询/焦点/选中不变并持久化。
    let before_alias_query =
        cx.update(|app| session.view().read(app).controller().query().to_owned());
    let before_alias_selected = selected_key(cx, &session);
    dispatch_key(cx, &session, "k", None, true, false, false)?;
    pump(cx, &mut session, 2).await?;
    settle(cx, &mut session).await?;
    let alias_menu_point = action_menu_point(cx, &session, ItemMenuAction::SetAlias)
        .ok_or_else(|| "Ctrl+K 菜单缺少设置别名入口".to_owned())?;
    dispatch_mouse_click(
        cx,
        &session,
        alias_menu_point.0,
        alias_menu_point.1,
        MouseButton::Left,
    )
    .await?;
    pump(cx, &mut session, 2).await?;
    settle(cx, &mut session).await?;
    let alias_editor_opened = cx.update(|app| {
        let controller = session.view().read(app).controller();
        controller.alias_editor().is_some()
            && controller.query().is_empty()
            && controller.selected_key() == before_alias_selected.as_deref()
    });
    type_text(cx, &session, "demo").await?;
    pump(cx, &mut session, 2).await?;
    dispatch_key(cx, &session, "enter", None, false, false, false)?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().aliases.get(&item_id).map(String::as_str) == Some("demo")
    })
    .await?;
    pump(cx, &mut session, 2).await?;
    let after_alias_query =
        cx.update(|app| session.view().read(app).controller().query().to_owned());
    let after_alias_selected = selected_key(cx, &session);
    let alias_rendered = cx.update(|app| {
        let controller = session.view().read(app).controller();
        controller.alias_for(&item_id) == Some("demo")
            && controller
                .data()
                .pinned
                .iter()
                .any(|item| item.id == item_id && item.title == "Runba Temp App")
    });
    record(
        &mut checks,
        "ctrl_k_alias_inline_persists",
        alias_editor_opened
            && after_alias_query == before_alias_query
            && after_alias_selected == before_alias_selected
            && alias_rendered,
        format!(
            "opened={alias_editor_opened} query={after_alias_query:?} selected={after_alias_selected:?} alias={:?}",
            session.state().aliases.get(&item_id)
        ),
    );
    clear_query(cx, &session);
    settle(cx, &mut session).await?;
    type_text(cx, &session, "demo").await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session
            .current_search()
            .is_some_and(|search| search.query == "demo" && !search.results.is_empty())
    })
    .await?;
    settle(cx, &mut session).await?;
    let search = session.current_search().cloned().ok_or("别名搜索无结果")?;
    let selected_after_search = selected_key(cx, &session);
    let alias_highlighted = cx.update(|app| {
        let controller = session.view().read(app).controller();
        controller.build_groups().into_iter().any(|group| {
            group.items.into_iter().any(|item| {
                item.item.id == item_id
                    && item.alias.as_deref() == Some("demo")
                    && !item.alias_highlights.is_empty()
            })
        })
    });
    record(
        &mut checks,
        "alias_search_returns_real_app",
        search.results.first().map(|hit| hit.item.id.as_str()) == Some(item_id.as_str())
            && session.state().aliases.get(&item_id).map(String::as_str) == Some("demo")
            && alias_highlighted
            && selected_after_search
                .as_deref()
                .is_some_and(|key| key.contains(&item_id)),
        format!(
            "results={} first={:?} selected={selected_after_search:?} highlighted={alias_highlighted}",
            search.results.len(),
            search.results.first().map(|hit| hit.item.id.clone())
        ),
    );
    push_shot(
        &mut screenshots,
        capture_if(
            cx,
            &mut session,
            args.screenshots.as_deref(),
            "dark-search-alias.png",
            "dark",
            "real-search-alias",
        )
        .await?,
    );
    session.set_theme(cx, ThemeKind::Light);
    settle(cx, &mut session).await?;
    push_shot(
        &mut screenshots,
        capture_if(
            cx,
            &mut session,
            args.screenshots.as_deref(),
            "light-search-alias.png",
            "light",
            "real-search-alias",
        )
        .await?,
    );
    session.set_theme(cx, ThemeKind::Dark);
    settle(cx, &mut session).await?;

    // 查询取消：连续提交两个查询后界面只能展示最后查询的结果。
    let view = session.view().clone();
    cx.update(|app| {
        view.update(app, |view, cx| {
            view.set_query_text("zzzz", cx);
            view.set_query_text("demo", cx);
        });
    });
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session
            .current_search()
            .is_some_and(|search| search.query == "demo" && !search.results.is_empty())
    })
    .await?;
    let final_query = cx.update(|app| session.view().read(app).controller().query().to_owned());
    record(
        &mut checks,
        "query_cancel_drops_stale_result",
        final_query == "demo"
            && session
                .current_search()
                .is_some_and(|search| search.query == "demo" && !search.results.is_empty()),
        format!("query={final_query:?}"),
    );

    // 真实鼠标点击输入区左端/右端应移动光标，随后插入字符验证不是总在末尾。
    clear_query(cx, &session);
    pump(cx, &mut session, 2).await?;
    cx.update(|app| {
        view.update(app, |view, cx| {
            view.set_query_text("ab", cx);
        });
    });
    settle(cx, &mut session).await?;
    dispatch_mouse_click(cx, &session, 21.0, 32.0, MouseButton::Left).await?;
    dispatch_key(cx, &session, "x", Some("x"), false, false, false)?;
    pump(cx, &mut session, 2).await?;
    let after_left_click =
        cx.update(|app| session.view().read(app).controller().query().to_owned());
    dispatch_mouse_click(cx, &session, 560.0, 32.0, MouseButton::Left).await?;
    dispatch_key(cx, &session, "y", Some("y"), false, false, false)?;
    pump(cx, &mut session, 2).await?;
    let after_right_click =
        cx.update(|app| session.view().read(app).controller().query().to_owned());
    record(
        &mut checks,
        "mouse_click_positions_query_caret",
        after_left_click == "xab" && after_right_click == "xaby",
        format!("left={after_left_click:?} right={after_right_click:?}"),
    );

    // 回到别名查询与菜单，验证当前项菜单不遮挡选中格。
    clear_query(cx, &session);
    type_text(cx, &session, "demo").await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session
            .current_search()
            .is_some_and(|search| search.query == "demo" && !search.results.is_empty())
    })
    .await?;
    settle(cx, &mut session).await?;
    dispatch_key(cx, &session, "k", None, true, false, false)?;
    pump(cx, &mut session, 2).await?;
    let menu_geometry = cx.update(|app| {
        let view = session.view().read(app);
        let controller = view.controller();
        let menu = controller
            .action_menu()
            .map(|menu| (menu.target_key.clone(), menu.placement));
        let selected = controller.selected_key().map(str::to_owned);
        let anchor = selected
            .as_deref()
            .and_then(|key| controller.layout().item_window_rect(key));
        (menu, selected, anchor)
    });
    let menu_avoids_anchor = match (&menu_geometry.0, menu_geometry.2) {
        (Some((_, placement)), Some(anchor)) => {
            let overlap_x = (placement.left + placement.width).min(anchor.right())
                - placement.left.max(anchor.x);
            let overlap_y = (placement.top + placement.height).min(anchor.bottom())
                - placement.top.max(anchor.y);
            overlap_x <= 0.01 || overlap_y <= 0.01
        }
        _ => false,
    };
    record(
        &mut checks,
        "action_menu_avoids_selected_item",
        menu_geometry.0.is_some() && menu_avoids_anchor,
        format!(
            "menu={:?} selected={:?} anchor={:?}",
            menu_geometry.0, menu_geometry.1, menu_geometry.2
        ),
    );
    push_shot(
        &mut screenshots,
        capture_if(
            cx,
            &mut session,
            args.screenshots.as_deref(),
            "dark-action-menu-real.png",
            "dark",
            "real-action-menu",
        )
        .await?,
    );
    dispatch_key(cx, &session, "escape", None, false, false, false)?;
    pump(cx, &mut session, 2).await?;

    // 索引刷新（新增/移除另一个真实快捷方式）不丢选中与学习状态。
    let extra_tmp = root.join("extra-marker.txt");
    let extra_args = format!("--fixture-app \"{}\"", extra_tmp.to_string_lossy());
    let extra_path = write_lnk(&apps, "Later App", &fixture_exe, &extra_args, &icon_file);
    session.refresh_index();
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.catalog().len() == 2
    })
    .await?;
    settle(cx, &mut session).await?;
    let selected_after_add = selected_key(cx, &session);
    record(
        &mut checks,
        "refresh_keeps_selection_and_alias",
        selected_after_add == selected_after_search
            && session.state().aliases.get(&item_id).map(String::as_str) == Some("demo"),
        format!(
            "before={selected_after_search:?} after={selected_after_add:?} entries={}",
            session.catalog().len()
        ),
    );
    let later_id = session
        .catalog()
        .iter()
        .find(|(_, item)| item.title == "Later App")
        .map(|(id, _)| id.clone())
        .ok_or_else(|| "刷新后未发现 Later App 条目".to_owned())?;

    // 搜索 Later 并真实 Ctrl+D 固定、Ctrl+K 内联设置别名，形成两项固定管理场景。
    clear_query(cx, &session);
    type_text(cx, &session, "later").await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.current_search().is_some_and(|search| {
            search.query == "later"
                && search.results.first().map(|hit| hit.item.id.as_str()) == Some(later_id.as_str())
        })
    })
    .await?;
    settle(cx, &mut session).await?;
    dispatch_key(cx, &session, "d", None, true, false, false)?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().pinned_ids == vec![item_id.clone(), later_id.clone()]
    })
    .await?;
    dispatch_key(cx, &session, "k", None, true, false, false)?;
    pump(cx, &mut session, 2).await?;
    settle(cx, &mut session).await?;
    let later_alias_point = action_menu_point(cx, &session, ItemMenuAction::SetAlias)
        .ok_or_else(|| "Later App 菜单缺少设置别名入口".to_owned())?;
    dispatch_mouse_click(
        cx,
        &session,
        later_alias_point.0,
        later_alias_point.1,
        MouseButton::Left,
    )
    .await?;
    pump(cx, &mut session, 2).await?;
    settle(cx, &mut session).await?;
    wait_view_until(cx, &mut session, Duration::from_secs(5), |app, session| {
        session
            .view()
            .read(app)
            .controller()
            .alias_editor()
            .is_some()
    })
    .await
    .map_err(|error| format!("Later 应用菜单打开别名编辑器：{error}"))?;
    type_text(cx, &session, "later").await?;
    pump(cx, &mut session, 2).await?;
    dispatch_key(cx, &session, "enter", None, false, false, false)?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().aliases.get(&later_id).map(String::as_str) == Some("later")
    })
    .await?;
    pump(cx, &mut session, 2).await?;
    record(
        &mut checks,
        "second_pinned_item_alias_inline",
        session.state().pinned_ids == vec![item_id.clone(), later_id.clone()]
            && session.state().aliases.get(&later_id).map(String::as_str) == Some("later")
            && cx.update(|app| {
                session
                    .view()
                    .read(app)
                    .controller()
                    .alias_editor()
                    .is_none()
            }),
        format!(
            "pinned={:?} aliases={:?}",
            session.state().pinned_ids,
            session.state().aliases
        ),
    );
    clear_query(cx, &session);
    settle(cx, &mut session).await?;

    // 点击“全部”展开固定管理视图，首个固定项自动选中，管理栏所有动作可用。
    let pinned_action = pinned_group_action_point(cx, &session)
        .ok_or_else(|| "未找到已固定组“全部”动作".to_owned())?;
    dispatch_mouse_move(cx, &session, pinned_action.0, pinned_action.1, None)?;
    pump(cx, &mut session, 1).await?;
    dispatch_mouse_click(
        cx,
        &session,
        pinned_action.0,
        pinned_action.1,
        MouseButton::Left,
    )
    .await?;
    pump(cx, &mut session, 2).await?;
    settle(cx, &mut session).await?;
    wait_view_until(cx, &mut session, Duration::from_secs(5), |app, session| {
        let controller = session.view().read(app).controller();
        controller.expanded_pinned()
            && controller.selected_pinned_item_id() == Some(item_id.as_str())
            && controller.pinned_manage_buttons().len() == 7
    })
    .await
    .map_err(|error| format!("展开全部固定项并选中首项，显示七个管理操作：{error}"))?;
    let (expanded_order, _) = pinned_view_snapshot(cx, &session);
    record(
        &mut checks,
        "pinned_all_view_manage_bar_visible",
        expanded_order == vec![item_id.clone(), later_id.clone()]
            && pinned_manage_point(cx, &session, PinnedManageAction::SetAlias).is_some()
            && pinned_manage_point(cx, &session, PinnedManageAction::SetShortcut).is_some()
            && pinned_manage_point(cx, &session, PinnedManageAction::Unpin).is_some()
            && pinned_manage_point(cx, &session, PinnedManageAction::MoveRight).is_some(),
        format!("order={expanded_order:?}"),
    );

    // 管理栏进入别名编辑，输入与另一项冲突的 later：保留草稿/旧别名，恢复后提交生效。
    let before_conflict_query =
        cx.update(|app| session.view().read(app).controller().query().to_owned());
    let before_conflict_selected = selected_key(cx, &session);
    let manage_alias_point = pinned_manage_point(cx, &session, PinnedManageAction::SetAlias)
        .ok_or_else(|| "管理栏别名按钮不可用".to_owned())?;
    dispatch_mouse_click(
        cx,
        &session,
        manage_alias_point.0,
        manage_alias_point.1,
        MouseButton::Left,
    )
    .await?;
    pump(cx, &mut session, 2).await?;
    settle(cx, &mut session).await?;
    wait_view_until(cx, &mut session, Duration::from_secs(5), |app, session| {
        session
            .view()
            .read(app)
            .controller()
            .alias_editor()
            .is_some_and(|editor| editor.original_alias.as_deref() == Some("demo"))
    })
    .await
    .map_err(|error| format!("管理栏打开原别名 demo：{error}"))?;
    type_text(cx, &session, "later").await?;
    pump(cx, &mut session, 2).await?;
    dispatch_key(cx, &session, "enter", None, false, false, false)?;
    pump(cx, &mut session, 2).await?;
    let conflict_editor = cx.update(|app| {
        let controller = session.view().read(app).controller();
        controller.alias_editor().map(|editor| {
            (
                editor.error.clone(),
                editor.input.text().to_owned(),
                controller.query().to_owned(),
                controller.selected_key().map(str::to_owned),
            )
        })
    });
    record(
        &mut checks,
        "alias_conflict_keeps_old_value_and_editor",
        conflict_editor
            .as_ref()
            .is_some_and(|(error, draft, query, selected)| {
                error
                    .as_deref()
                    .is_some_and(|message| message.contains("已被"))
                    && draft == "later"
                    && query == &before_conflict_query
                    && selected.as_deref() == before_conflict_selected.as_deref()
            })
            && session.state().aliases.get(&item_id).map(String::as_str) == Some("demo")
            && session.state().aliases.get(&later_id).map(String::as_str) == Some("later"),
        format!(
            "editor={:?} aliases={:?}",
            conflict_editor
                .as_ref()
                .map(|(error, draft, _, _)| (error, draft)),
            session.state().aliases
        ),
    );
    // 冲突后 Ctrl+A 改为合法别名 demo2，保存后立即持久化；再改回 demo 供后续查询验收。
    dispatch_key(cx, &session, "a", None, true, false, false)?;
    type_text(cx, &session, "demo2").await?;
    pump(cx, &mut session, 2).await?;
    dispatch_key(cx, &session, "enter", None, false, false, false)?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().aliases.get(&item_id).map(String::as_str) == Some("demo2")
    })
    .await?;
    pump(cx, &mut session, 2).await?;
    wait_view_until(cx, &mut session, Duration::from_secs(5), |app, session| {
        session
            .view()
            .read(app)
            .controller()
            .alias_editor()
            .is_none()
    })
    .await
    .map_err(|error| format!("保存新别名后关闭编辑器：{error}"))?;
    let recovered_alias = cx.update(|app| {
        let controller = session.view().read(app).controller();
        (
            controller.alias_for(&item_id).map(str::to_owned),
            controller.query().to_owned(),
            controller.selected_key().map(str::to_owned),
        )
    });
    let restore_alias_point = pinned_manage_point(cx, &session, PinnedManageAction::SetAlias)
        .ok_or_else(|| "恢复后管理栏别名按钮不可用".to_owned())?;
    dispatch_mouse_click(
        cx,
        &session,
        restore_alias_point.0,
        restore_alias_point.1,
        MouseButton::Left,
    )
    .await?;
    pump(cx, &mut session, 2).await?;
    settle(cx, &mut session).await?;
    wait_view_until(cx, &mut session, Duration::from_secs(5), |app, session| {
        session
            .view()
            .read(app)
            .controller()
            .alias_editor()
            .is_some_and(|editor| editor.original_alias.as_deref() == Some("demo2"))
    })
    .await
    .map_err(|error| format!("管理栏再次打开原别名 demo2：{error}"))?;
    type_text(cx, &session, "demo").await?;
    pump(cx, &mut session, 2).await?;
    dispatch_key(cx, &session, "enter", None, false, false, false)?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().aliases.get(&item_id).map(String::as_str) == Some("demo")
    })
    .await?;
    pump(cx, &mut session, 2).await?;
    wait_view_until(cx, &mut session, Duration::from_secs(5), |app, session| {
        session
            .view()
            .read(app)
            .controller()
            .alias_editor()
            .is_none()
    })
    .await
    .map_err(|error| format!("还原别名后关闭编辑器：{error}"))?;
    record(
        &mut checks,
        "alias_conflict_recovery_persists",
        recovered_alias.0.as_deref() == Some("demo2")
            && recovered_alias.1 == before_conflict_query
            && recovered_alias.2 == before_conflict_selected
            && session.state().aliases.get(&item_id).map(String::as_str) == Some("demo"),
        format!(
            "recovered={recovered_alias:?} final={:?}",
            session.state().aliases.get(&item_id)
        ),
    );

    // 真实鼠标从首项拖到次项：稳定 ID 顺序变为 [Later, 主应用] 并立即持久化。
    let main_key = format!("pinned:{item_id}");
    let later_key = format!("pinned:{later_id}");
    let main_center = cell_window_center(cx, &session, &main_key)
        .ok_or_else(|| "未找到主应用固定格".to_owned())?;
    let later_center = cell_window_center(cx, &session, &later_key)
        .ok_or_else(|| "未找到 Later App 固定格".to_owned())?;
    dispatch_mouse_drag(cx, &mut session, main_center, later_center).await?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().pinned_ids == vec![later_id.clone(), item_id.clone()]
    })
    .await?;
    pump(cx, &mut session, 2).await?;
    let (dragged_order, _) = pinned_view_snapshot(cx, &session);
    record(
        &mut checks,
        "pinned_drag_reorder_persists",
        session.state().pinned_ids == vec![later_id.clone(), item_id.clone()]
            && dragged_order == vec![later_id.clone(), item_id.clone()],
        format!(
            "state={:?} view={dragged_order:?}",
            session.state().pinned_ids
        ),
    );

    // 键盘 Alt+Left 将选中的主应用移回首位，再通过管理栏左右按钮往复调整。
    let drag_selected = selected_key(cx, &session);
    dispatch_key(cx, &session, "left", None, false, true, false)?;
    pump(cx, &mut session, 2).await?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().pinned_ids == vec![item_id.clone(), later_id.clone()]
    })
    .await?;
    let (keyboard_order, _) = pinned_view_snapshot(cx, &session);
    record(
        &mut checks,
        "pinned_keyboard_reorder_persists",
        drag_selected.as_deref() == Some(main_key.as_str())
            && session.state().pinned_ids == vec![item_id.clone(), later_id.clone()]
            && keyboard_order == vec![item_id.clone(), later_id.clone()]
            && selected_key(cx, &session).as_deref() == Some(main_key.as_str()),
        format!(
            "state={:?} view={keyboard_order:?} selected={drag_selected:?}",
            session.state().pinned_ids
        ),
    );
    let move_right = pinned_manage_point(cx, &session, PinnedManageAction::MoveRight)
        .ok_or_else(|| "管理栏右移按钮不可用".to_owned())?;
    dispatch_mouse_click(cx, &session, move_right.0, move_right.1, MouseButton::Left).await?;
    pump(cx, &mut session, 2).await?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().pinned_ids == vec![later_id.clone(), item_id.clone()]
    })
    .await?;
    let move_left = pinned_manage_point(cx, &session, PinnedManageAction::MoveLeft)
        .ok_or_else(|| "管理栏左移按钮不可用".to_owned())?;
    dispatch_mouse_click(cx, &session, move_left.0, move_left.1, MouseButton::Left).await?;
    pump(cx, &mut session, 2).await?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().pinned_ids == vec![item_id.clone(), later_id.clone()]
    })
    .await?;
    pump(cx, &mut session, 2).await?;
    record(
        &mut checks,
        "pinned_manage_sort_buttons_persist",
        session.state().pinned_ids == vec![item_id.clone(), later_id.clone()],
        format!("pinned={:?}", session.state().pinned_ids),
    );

    // 管理栏“快捷键”延用既有独立快捷键设置接线点，交回稳定条目 ID。
    let shortcut_point = pinned_manage_point(cx, &session, PinnedManageAction::SetShortcut)
        .ok_or_else(|| "管理栏快捷键按钮不可用".to_owned())?;
    dispatch_mouse_click(
        cx,
        &session,
        shortcut_point.0,
        shortcut_point.1,
        MouseButton::Left,
    )
    .await?;
    pump(cx, &mut session, 2).await?;
    let shortcut_recorded = shortcuts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .last()
        .is_some_and(|recorded| recorded == &item_id);
    record(
        &mut checks,
        "pinned_manage_shortcut_wiring",
        shortcut_recorded,
        format!("recorded={shortcut_recorded}"),
    );

    // “全部”视图点击固定格只选中不启动；再用管理栏取消固定持久化，随后重新固定供重启验证。
    let later_center = cell_window_center(cx, &session, &later_key)
        .ok_or_else(|| "取消固定前未找到 Later App 固定格".to_owned())?;
    let recents_before_click = session.state().recent_ids.clone();
    dispatch_mouse_click(
        cx,
        &session,
        later_center.0,
        later_center.1,
        MouseButton::Left,
    )
    .await?;
    pump(cx, &mut session, 2).await?;
    let select_only = cx.update(|app| {
        session
            .view()
            .read(app)
            .controller()
            .selected_key()
            .map(str::to_owned)
    });
    record(
        &mut checks,
        "pinned_manage_click_selects_without_execute",
        session.window().is_some()
            && session.status().visible
            && select_only.as_deref() == Some(later_key.as_str())
            && session.state().recent_ids == recents_before_click,
        format!(
            "selected={select_only:?} recent={:?}",
            session.state().recent_ids
        ),
    );
    let unpin_point = pinned_manage_point(cx, &session, PinnedManageAction::Unpin)
        .ok_or_else(|| "管理栏取消固定按钮不可用".to_owned())?;
    dispatch_mouse_click(
        cx,
        &session,
        unpin_point.0,
        unpin_point.1,
        MouseButton::Left,
    )
    .await?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().pinned_ids == vec![item_id.clone()]
    })
    .await?;
    pump(cx, &mut session, 2).await?;
    let (unpinned_order, _) = pinned_view_snapshot(cx, &session);
    record(
        &mut checks,
        "pinned_manage_unpin_persists",
        session.state().pinned_ids == vec![item_id.clone()]
            && unpinned_order == vec![item_id.clone()],
        format!("pinned={:?}", session.state().pinned_ids),
    );

    // 重新固定 Later App，恢复两项固定以验证重启后顺序与设置页别名保持一致。
    clear_query(cx, &session);
    type_text(cx, &session, "later").await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.current_search().is_some_and(|search| {
            search.query == "later"
                && search.results.first().map(|hit| hit.item.id.as_str()) == Some(later_id.as_str())
        })
    })
    .await?;
    settle(cx, &mut session).await?;
    dispatch_key(cx, &session, "d", None, true, false, false)?;
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.state().pinned_ids == vec![item_id.clone(), later_id.clone()]
    })
    .await?;
    clear_query(cx, &session);
    settle(cx, &mut session).await?;

    // 首次退出并读取隔离 SQLite 设置快照，再以同一存储重启验证顺序/别名恢复。
    let first_shutdown = session.shutdown(cx).await;
    drop(session);
    let settings_snapshot = read_persisted_settings(&paths);
    let settings_synced = settings_snapshot.as_ref().is_ok_and(|settings| {
        validate_state(settings).is_ok()
            && settings
                .custom
                .aliases
                .iter()
                .any(|binding| binding.item_id == item_id && binding.alias == "demo")
            && settings
                .custom
                .aliases
                .iter()
                .any(|binding| binding.item_id == later_id && binding.alias == "later")
    });
    record(
        &mut checks,
        "settings_alias_synced_with_settings_page",
        settings_synced,
        format!(
            "snapshot={:?}",
            settings_snapshot.as_ref().map(|settings| {
                settings
                    .custom
                    .aliases
                    .iter()
                    .map(|binding| (binding.item_id.clone(), binding.alias.clone()))
                    .collect::<Vec<_>>()
            })
        ),
    );
    let mut session =
        cx.update(|app| LauncherRuntime::start(app, make_options(ThemeKind::Dark)))?;
    wait_until(cx, &mut session, Duration::from_secs(15), |session| {
        session.ready() && session.window().is_some()
    })
    .await?;
    settle(cx, &mut session).await?;
    let restored_pinned = session.state().pinned_ids.clone();
    let restored_aliases = (
        session.state().aliases.get(&item_id).cloned(),
        session.state().aliases.get(&later_id).cloned(),
    );
    let (restored_order, _) = pinned_view_snapshot(cx, &session);
    record(
        &mut checks,
        "restart_restores_pinned_order_and_alias",
        first_shutdown.host_error.is_none()
            && first_shutdown.cleanup.ui_closed
            && first_shutdown.cleanup.hotkey_unregistered
            && restored_pinned == vec![item_id.clone(), later_id.clone()]
            && restored_aliases == (Some("demo".to_owned()), Some("later".to_owned()))
            && restored_order == vec![item_id.clone(), later_id.clone()]
            && settings_synced,
        format!(
            "pinned={restored_pinned:?} aliases={restored_aliases:?} view={restored_order:?} settings_synced={settings_synced}"
        ),
    );

    // 重启后回到别名查询并验证移除额外快捷方式仍按稳定 ID 保留选中与别名。
    type_text(cx, &session, "demo").await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session
            .current_search()
            .is_some_and(|search| search.query == "demo" && !search.results.is_empty())
    })
    .await?;
    settle(cx, &mut session).await?;
    fs::remove_file(&extra_path).map_err(|error| format!("移除额外快捷方式失败：{error}"))?;
    session.refresh_index();
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.catalog().len() == 1
    })
    .await?;
    settle(cx, &mut session).await?;
    let selected_after_remove = selected_key(cx, &session);
    record(
        &mut checks,
        "refresh_removal_keeps_existing_selection",
        selected_after_remove == selected_after_search
            && session.state().aliases.get(&item_id).map(String::as_str) == Some("demo")
            && session.state().pinned_ids == vec![item_id.clone()],
        format!(
            "after={selected_after_remove:?} pinned={:?}",
            session.state().pinned_ids
        ),
    );

    // 启动临时应用：成功写标记、隐藏窗口且不把焦点还给旧窗口；重开保留查询/选中。
    dispatch_key(cx, &session, "enter", None, false, false, false)?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.state().recent_ids.first().map(String::as_str) == Some(item_id.as_str())
            && session.window().is_none()
            && !session.status().visible
    })
    .await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |_| {
        fs::read_to_string(&marker).ok().as_deref() == Some("fixture-app-ran")
    })
    .await?;
    let marker_text = fs::read_to_string(&marker).unwrap_or_default();
    let focus_reason = session
        .status()
        .last_focus_restore
        .and_then(|record| record.reason)
        .unwrap_or_default();
    let hidden_query = cx.update(|app| session.view().read(app).controller().query().to_owned());
    record(
        &mut checks,
        "launch_success_runs_temp_app_and_hides",
        marker_text == "fixture-app-ran"
            && session
                .state()
                .history
                .iter()
                .any(|event| event.id == item_id && event.query.as_deref() == Some("demo"))
            && hidden_query == "demo"
            && focus_reason.contains("目标应用"),
        format!(
            "marker={marker_text:?} history={} hidden_query={hidden_query:?} focus={focus_reason:?}",
            session.state().history.len()
        ),
    );
    let toggle = client_while_pumping(
        cx,
        &mut session,
        runba_exe,
        &["toggle", "--profile", &profile],
    )
    .await?;
    if !toggle.status.success() {
        return Err(format!(
            "重开窗口 toggle 失败：{}",
            String::from_utf8_lossy(&toggle.stderr)
        ));
    }
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.window().is_some() && session.status().visible
    })
    .await?;
    settle(cx, &mut session).await?;
    let reopened_query = cx.update(|app| session.view().read(app).controller().query().to_owned());
    let reopened_selected = selected_key(cx, &session);
    let reopened_range = cx.update(|app| session.view().read(app).controller().text_selection());
    record(
        &mut checks,
        "reopen_restores_query_selection_and_history",
        reopened_query == "demo"
            && reopened_range == (0..reopened_query.len())
            && reopened_selected.as_deref() == selected_after_search.as_deref()
            && session.state().recent_ids.first().map(String::as_str) == Some(item_id.as_str()),
        format!("query={reopened_query:?} range={reopened_range:?} selected={reopened_selected:?}"),
    );

    // 启动失败：移除目标后回车，保留窗口与错误卡；点击重新扫描清理失效入口。
    fs::remove_file(&fixture_exe).map_err(|error| format!("移除临时应用失败：{error}"))?;
    dispatch_key(cx, &session, "enter", None, false, false, false)?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.current_error_item() == Some(item_id.as_str())
    })
    .await?;
    let error_state = cx.update(|app| {
        let controller = session.view().read(app).controller();
        let error = controller.launch_error().cloned();
        (error, controller.layout().notice.is_some())
    });
    record(
        &mut checks,
        "launch_failure_keeps_window_with_recoverable_error",
        session.window().is_some()
            && session.status().visible
            && error_state.1
            && error_state
                .0
                .as_ref()
                .is_some_and(|error| error.item_id == item_id && !error.reason.is_empty()),
        format!(
            "error={:?} notice={} visible={}",
            error_state
                .0
                .as_ref()
                .map(|error| (&error.title, &error.reason)),
            error_state.1,
            session.status().visible
        ),
    );
    push_shot(
        &mut screenshots,
        capture_if(
            cx,
            &mut session,
            args.screenshots.as_deref(),
            "dark-error-rescan.png",
            "dark",
            "real-launch-error",
        )
        .await?,
    );
    session.set_theme(cx, ThemeKind::Light);
    settle(cx, &mut session).await?;
    push_shot(
        &mut screenshots,
        capture_if(
            cx,
            &mut session,
            args.screenshots.as_deref(),
            "light-error-rescan.png",
            "light",
            "real-launch-error",
        )
        .await?,
    );
    session.set_theme(cx, ThemeKind::Dark);
    settle(cx, &mut session).await?;
    let rescan_point = cx.update(|app| {
        let controller = session.view().read(app).controller();
        let layout = controller.layout();
        let notice = layout.notice?;
        let y = notice.y + layout.viewport_y - layout.scroll_top + notice.height / 2.0;
        let diagnose_x = layout.width - 20.0 - 12.0 - 12.0;
        let rescan_x = diagnose_x - 12.0 - 4.0 - 29.0;
        Some((rescan_x, y))
    });
    let (rescan_x, rescan_y) =
        rescan_point.ok_or_else(|| "错误卡缺少重新扫描按钮坐标".to_owned())?;
    dispatch_mouse_click(cx, &session, rescan_x, rescan_y, MouseButton::Left).await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.catalog().is_empty()
            && session.state().recent_ids.is_empty()
            && session.state().pinned_ids.is_empty()
            && session.current_error_item().is_none()
    })
    .await?;
    record(
        &mut checks,
        "rescan_removes_stale_app_and_clears_error",
        session.catalog().is_empty()
            && session.state().recent_ids.is_empty()
            && session.state().pinned_ids.is_empty()
            && session.current_error_item().is_none(),
        format!(
            "entries={} recent={:?} pinned={:?}",
            session.catalog().len(),
            session.state().recent_ids,
            session.state().pinned_ids
        ),
    );

    // 退出前 flush 状态并验证没有持久化错误；随后正常关闭会话窗口。
    if let Some(error) = session.last_persist_error() {
        record(
            &mut checks,
            "persistence_written_without_error",
            false,
            format!("persist_error={error}"),
        );
    } else {
        record(
            &mut checks,
            "persistence_written_without_error",
            paths.database_path().is_file(),
            format!("db_exists={}", paths.database_path().is_file()),
        );
    }
    let shutdown = session.shutdown(cx).await;
    record(
        &mut checks,
        "session_shutdown_clean",
        shutdown.cleanup.ui_closed
            && shutdown.cleanup.hotkey_unregistered
            && shutdown.cleanup.ipc_stopped
            && shutdown.cleanup.mutex_released
            && shutdown.host_error.is_none(),
        format!(
            "ui_closed={} hotkey={} ipc={} mutex={} host_error={:?}",
            shutdown.cleanup.ui_closed,
            shutdown.cleanup.hotkey_unregistered,
            shutdown.cleanup.ipc_stopped,
            shutdown.cleanup.mutex_released,
            shutdown.host_error
        ),
    );
    Ok(InProcessOutcome {
        checks,
        screenshots,
    })
}

/// 记录一条真实观测检查；失败不中断后续场景，最终汇总 pass。
fn record(checks: &mut Vec<Check>, name: &str, passed: bool, detail: impl Into<String>) {
    if passed {
        checks.push(Check::pass(name, detail));
    } else {
        checks.push(Check::fail(name, detail));
    }
}

/// 读取视图分组摘要（分组类型 key 与标题列表），供真实运行时断言使用。
#[cfg(windows)]
fn groups(cx: &mut AsyncApp, session: &LauncherRuntime) -> Vec<(String, Vec<String>)> {
    cx.update(|app| {
        session
            .view()
            .read(app)
            .controller()
            .build_groups()
            .into_iter()
            .map(|group| {
                (
                    group.kind.key().to_owned(),
                    group
                        .items
                        .into_iter()
                        .map(|item| item.item.title)
                        .collect(),
                )
            })
            .collect()
    })
}

/// 读取当前选中键（组前缀:稳定 ID）。
#[cfg(windows)]
fn selected_key(cx: &mut AsyncApp, session: &LauncherRuntime) -> Option<String> {
    cx.update(|app| {
        session
            .view()
            .read(app)
            .controller()
            .selected_key()
            .map(str::to_owned)
    })
}

/// 通过视图公开方法清空查询，保证与真实输入事件走同一状态机路径。
#[cfg(windows)]
fn clear_query(cx: &mut AsyncApp, session: &LauncherRuntime) {
    let view = session.view().clone();
    cx.update(|app| {
        view.update(app, |view, cx| {
            view.set_query_text("", cx);
        });
    });
}

/// 主循环单次 tick 并拒绝意外退出请求。
#[cfg(windows)]
async fn tick_once(cx: &mut AsyncApp, session: &mut LauncherRuntime) -> Result<(), String> {
    let tick = session.tick(cx).await?;
    if tick.quit_requested {
        return Err("验收期间收到意外退出请求".to_owned());
    }
    Ok(())
}

/// 在后台线程运行 IPC 客户端，同时主线程持续 tick 处理命名管道请求。
///
/// 真实单线程事件循环中若在主线程同步等待客户端输出，会话无法 poll 请求会死锁；
/// 验收用独立线程模拟外部 `runba toggle` 客户端并让主循环照常调度。
#[cfg(windows)]
async fn client_while_pumping(
    cx: &mut AsyncApp,
    session: &mut LauncherRuntime,
    exe: &Path,
    args: &[&str],
) -> Result<std::process::Output, String> {
    let exe = exe.to_path_buf();
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
        let _ = sender.send(windows_harness::run_client(&exe, &args_ref));
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        tick_once(cx, session).await?;
        match receiver.try_recv() {
            Ok(result) => return result,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                return Err("IPC 客户端线程提前断开".to_owned());
            }
        }
        if Instant::now() >= deadline {
            return Err("等待 IPC 客户端响应超时".to_owned());
        }
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
}

/// 连续推进若干帧，让 GPUI 重绘/平台泵/后台消息落地。
#[cfg(windows)]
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

/// 有界等待条件成立，同时持续驱动会话 tick 与后台消息。
#[cfg(windows)]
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
            return Err("等待真实启动器状态超时".to_owned());
        }
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
}

/// 有界等待同时检查视图/控制器状态的场景（如展开固定管理视图与内联编辑关闭）。
#[cfg(windows)]
async fn wait_view_until(
    cx: &mut AsyncApp,
    session: &mut LauncherRuntime,
    timeout: Duration,
    mut condition: impl FnMut(&App, &LauncherRuntime) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        tick_once(cx, session).await?;
        if cx.update(|app| condition(app, session)) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("等待真实启动器视图状态超时".to_owned());
        }
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
}

/// 只更新窗口/App 而不租借根视图实体，避免在事件分发触发同步渲染时再次租借视图。
#[cfg(windows)]
fn with_window<R>(
    cx: &mut AsyncApp,
    window: WindowHandle<runba_launcher_view::LauncherView>,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Result<R, String> {
    cx.update(|app| app.update_window(window.into(), |_, window, cx| f(window, cx)))
        .map_err(|error| format!("窗口更新失败：{error}"))
}

/// 等待窗口尺寸与当前布局稳定，保证截图与点击坐标对应真实渲染帧。
#[cfg(windows)]
async fn settle(cx: &mut AsyncApp, session: &mut LauncherRuntime) -> Result<(), String> {
    let mut last = (0.0f32, 0.0f32);
    for _ in 0..40 {
        pump(cx, session, 2).await?;
        let window = session.window().ok_or("窗口未打开，无法稳定尺寸")?;
        let viewport = with_window(cx, window, |window, _| window.viewport_size())?;
        let layout = cx.update(|app| session.view().read(app).controller().layout());
        last = (viewport.width.as_f32(), viewport.height.as_f32());
        if (last.0 - layout.width).abs() < 1.0 && (last.1 - layout.height).abs() < 1.0 {
            pump(cx, session, 1).await?;
            return Ok(());
        }
    }
    Err(format!("窗口尺寸未跟随布局：viewport={:?}", last))
}

/// 派发真实按键事件，走 GPUI KeyDown → EntityInputHandler 路径。
#[cfg(windows)]
fn dispatch_key(
    cx: &mut AsyncApp,
    session: &LauncherRuntime,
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
    let window = session.window().ok_or("窗口未打开，无法派发按键")?;
    with_window(cx, window, |window, cx| {
        window.dispatch_keystroke(keystroke, cx)
    })
}

/// 逐个字符输入文本，验证真实输入处理器提交与查询事件。
#[cfg(windows)]
async fn type_text(cx: &mut AsyncApp, session: &LauncherRuntime, text: &str) -> Result<(), String> {
    for ch in text.chars() {
        let key = ch.to_string();
        dispatch_key(cx, session, &key, Some(&key), false, false, false)?;
    }
    Ok(())
}

/// GPUI 鼠标按上一帧命中，弹层关闭不一定改变窗口尺寸。先绘制当前帧，防止旧遮罩吞掉点击。
#[cfg(windows)]
async fn dispatch_mouse_click(
    cx: &mut AsyncApp,
    session: &LauncherRuntime,
    x: f32,
    y: f32,
    button: MouseButton,
) -> Result<(), String> {
    let window = session.window().ok_or("窗口未打开，无法派发鼠标")?;
    let position = point(px(x), px(y));
    with_window(cx, window, |window, cx| {
        window.draw(cx).clear(cx);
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
    })?;
    Ok(())
}

/// 派发真实鼠标移动事件；`pressed` 用于内部固定项拖拽过程。
#[cfg(windows)]
fn dispatch_mouse_move(
    cx: &mut AsyncApp,
    session: &LauncherRuntime,
    x: f32,
    y: f32,
    pressed: Option<MouseButton>,
) -> Result<(), String> {
    let window = session.window().ok_or("窗口未打开，无法派发鼠标移动")?;
    with_window(cx, window, |window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(x), px(y)),
                pressed_button: pressed,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
    })?;
    Ok(())
}

/// 与单击共用最新绘制帧的命中区域，拖动前必须先让刚关闭的编辑遮罩退出事件树。
#[cfg(windows)]
async fn dispatch_mouse_drag(
    cx: &mut AsyncApp,
    session: &mut LauncherRuntime,
    from: (f32, f32),
    to: (f32, f32),
) -> Result<(), String> {
    let window = session.window().ok_or("窗口未打开，无法拖拽")?;
    with_window(cx, window, |window, cx| window.draw(cx).clear(cx))?;
    dispatch_mouse_move(cx, session, from.0, from.1, None)?;
    with_window(cx, window, |window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(from.0), px(from.1)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    })?;
    pump(cx, session, 1).await?;
    let mid = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
    dispatch_mouse_move(cx, session, mid.0, mid.1, Some(MouseButton::Left))?;
    pump(cx, session, 1).await?;
    dispatch_mouse_move(cx, session, to.0, to.1, Some(MouseButton::Left))?;
    pump(cx, session, 1).await?;
    let window = session.window().ok_or("窗口在拖拽中关闭")?;
    with_window(cx, window, |window, cx| {
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(px(to.0), px(to.1)),
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
    })?;
    pump(cx, session, 2).await?;
    Ok(())
}

/// 计算当前项操作菜单中指定动作的点击中心；菜单未打开或缺项时返回 None。
#[cfg(windows)]
fn action_menu_point(
    cx: &mut AsyncApp,
    session: &LauncherRuntime,
    action: ItemMenuAction,
) -> Option<(f32, f32)> {
    cx.update(|app| {
        let controller = session.view().read(app).controller();
        let menu = controller.action_menu()?;
        let index = controller
            .item_menu_entries()
            .iter()
            .position(|entry| entry.action == action)?;
        let placement = menu.placement;
        Some((
            placement.left + placement.width / 2.0,
            placement.top + 6.0 + 24.0 + 33.0 * index as f32 + 16.5,
        ))
    })
}

/// 计算真实窗口内某稳定条目格的中心；供管理视图点击选中与拖拽源/目标定位。
#[cfg(windows)]
fn cell_window_center(
    cx: &mut AsyncApp,
    session: &LauncherRuntime,
    key: &str,
) -> Option<(f32, f32)> {
    cx.update(|app| {
        let controller = session.view().read(app).controller();
        controller
            .layout()
            .item_window_rect(key)
            .map(|rect| (rect.center_x(), rect.center_y()))
    })
}

/// 计算已固定分组右侧“全部/收起”动作的点击中心；用于真实鼠标展开管理视图。
#[cfg(windows)]
fn pinned_group_action_point(cx: &mut AsyncApp, session: &LauncherRuntime) -> Option<(f32, f32)> {
    cx.update(|app| {
        let controller = session.view().read(app).controller();
        let layout = controller.layout();
        let group = layout
            .groups
            .iter()
            .find(|group| group.kind == runba_launcher_view::GroupKind::Pinned)?;
        let y = layout.viewport_y + group.head.y + group.head.height / 2.0 - layout.scroll_top;
        Some((group.head.right() - 26.0, y))
    })
}

/// 重启前读取隔离 SQLite 的 `app/settings.v1`，验证设置页快照与启动器别名一致。
#[cfg(windows)]
fn read_persisted_settings(paths: &StoragePaths) -> Result<SettingsState, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("创建设置读取运行时失败：{error}"))?;
    let handle = runtime.handle().clone();
    let storage = StorageService::open_blocking(
        handle,
        paths.clone(),
        SqliteConfig::default(),
        LogConfig::default(),
    )
    .map_err(|error| format!("打开隔离设置库失败：{}", error.message()))?;
    let raw = runtime
        .block_on(storage.settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY))
        .map_err(|error| format!("读取设置快照失败：{}", error.message()))?;
    let value = raw.ok_or_else(|| "settings.v1 尚未写入".to_owned())?;
    serde_json::from_value::<SettingsState>(value)
        .map_err(|error| format!("设置快照解析失败：{error}"))
}

/// 计算固定项“全部”管理栏指定按钮中心；禁用或未展开时返回 None。
#[cfg(windows)]
fn pinned_manage_point(
    cx: &mut AsyncApp,
    session: &LauncherRuntime,
    action: PinnedManageAction,
) -> Option<(f32, f32)> {
    cx.update(|app| {
        session
            .view()
            .read(app)
            .controller()
            .pinned_manage_buttons()
            .into_iter()
            .find(|button| button.action == action && button.enabled)
            .map(|button| (button.rect.center_x(), button.rect.center_y()))
    })
}

/// 读取真实视图当前可见固定项顺序与当前渲染别名/高亮摘要，供网格闭环断言。
#[cfg(windows)]
fn pinned_view_snapshot(cx: &mut AsyncApp, session: &LauncherRuntime) -> PinnedViewSnapshot {
    cx.update(|app| {
        let controller = session.view().read(app).controller();
        let pinned_order = controller
            .data()
            .pinned
            .iter()
            .map(|item| item.id.clone())
            .collect();
        let aliases = controller
            .build_groups()
            .into_iter()
            .flat_map(|group| group.items)
            .map(|item| (item.item.id, item.alias, item.alias_highlights.len()))
            .collect();
        (pinned_order, aliases)
    })
}

/// 仅在配置了截图目录时收集截图信息；未配置目录不影响验收检查。
#[cfg(windows)]
fn push_shot(shots: &mut Vec<ScreenshotInfo>, shot: Option<ScreenshotInfo>) {
    if let Some(shot) = shot {
        shots.push(shot);
    }
}

/// 读取真实 D3D 渲染帧并保存 PNG；返回尺寸与 SHA-256 供 manifest/report 核对。
#[cfg(windows)]
async fn capture_if(
    cx: &mut AsyncApp,
    session: &mut LauncherRuntime,
    save_dir: Option<&Path>,
    file: &str,
    theme: &str,
    scenario: &str,
) -> Result<Option<ScreenshotInfo>, String> {
    let Some(dir) = save_dir else {
        return Ok(None);
    };
    settle(cx, session).await?;
    let window = session.window().ok_or("窗口未打开，无法截图")?;
    let image = with_window(cx, window, |window, _| window.render_to_image())?
        .map_err(|error| format!("D3D 渲染帧读回失败：{error}"))?;
    let width = image.width();
    let height = image.height();
    fs::create_dir_all(dir).map_err(|error| format!("创建截图目录失败：{error}"))?;
    let path = dir.join(file);
    image
        .save(&path)
        .map_err(|error| format!("保存截图 {} 失败：{error}", path.display()))?;
    let bytes = fs::read(&path).map_err(|error| format!("回读截图失败：{error}"))?;
    let viewport = with_window(cx, window, |window, _| window.viewport_size())?;
    let layout = cx.update(|app| session.view().read(app).controller().layout());
    Ok(Some(ScreenshotInfo {
        file: file.to_owned(),
        theme: theme.to_owned(),
        scenario: scenario.to_owned(),
        width,
        height,
        viewport_width: viewport.width.as_f32(),
        viewport_height: viewport.height.as_f32(),
        layout_height: layout.height,
        columns: layout.columns,
        sha256: sha256_hex(&bytes),
    }))
}

/// 先验真实进程再验窗口。全局热键跨桌面共享，使用少见的 F23/F24 避开在用组合。
#[cfg(windows)]
fn run_child_acceptance(args: &Args) -> Result<Report, String> {
    let desktop_name =
        windows_harness::current_desktop_name().ok_or_else(|| "无法读取当前桌面名称".to_owned())?;
    if !desktop_name.starts_with("RunbaP10-") {
        return Err(format!(
            "拒绝在非隔离桌面 `{desktop_name}` 运行；请直接执行本示例让其自行创建私有桌面"
        ));
    }
    let root = std::env::var_os("RUNBA_P10_ISOLATED_ROOT")
        .map(PathBuf::from)
        .ok_or_else(|| "缺少父进程注入的隔离根目录".to_owned())?;
    if !root.is_absolute() || !root.is_dir() {
        return Err("隔离根目录无效".to_owned());
    }
    let root_text = root.to_string_lossy().into_owned();
    let runba_exe = resolve_runba_exe()?;
    let process_profile = format!("p10-proc-{}", std::process::id());
    let process_summary = windows_harness::verify_real_process(
        &desktop_name,
        &runba_exe,
        &root_text,
        &process_profile,
        "Ctrl+Alt+Shift+F24",
        "Ctrl+Alt+Shift+F23",
    )?;

    let outcome: Arc<Mutex<Option<Result<InProcessOutcome, String>>>> = Arc::new(Mutex::new(None));
    let outcome_for_run = Arc::clone(&outcome);
    let args_for_run = args.clone();
    let root_for_run = root.clone();
    fs::create_dir_all(root.join("gui"))
        .map_err(|error| format!("创建 GUI 隔离子目录失败：{error}"))?;
    let runba_for_run = runba_exe.clone();
    gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .run(move |cx: &mut App| {
            let outcome = Arc::clone(&outcome_for_run);
            cx.spawn(async move |cx: &mut AsyncApp| {
                let result =
                    run_in_process(cx, &root_for_run.join("gui"), &runba_for_run, &args_for_run)
                        .await;
                *outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                cx.update(|app| app.quit());
            })
            .detach();
        });
    let in_process = outcome
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
        .ok_or_else(|| "GPUI 窗口验收未产生结果".to_owned())??;
    let mut checks = vec![
        Check::pass(
            "real_process_start_toggle_rebind_quit",
            format!(
                "pid={} exit={} clean={} executable={}",
                process_summary.pid,
                process_summary.exit_code,
                process_summary.stdout_contains_clean,
                process_summary.executable
            ),
        ),
        Check::pass(
            "private_desktop_isolated",
            format!(
                "desktop={desktop_name} root_namespace={}",
                root.file_name().unwrap_or_default().to_string_lossy()
            ),
        ),
    ];
    checks.extend(in_process.checks);
    let pass = checks.iter().all(|check| check.pass);
    Ok(Report {
        mode: "p10-real-isolated-private-desktop".to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        window_desktop: desktop_name,
        data_scope: "isolated-temp".to_owned(),
        real_process: process_summary,
        checks,
        screenshots: in_process.screenshots,
        pass,
    })
}

/// 主入口：临时应用夹具、私有桌面自举、报告与截图 manifest 写出。
#[cfg(windows)]
fn main() {
    // 临时应用夹具模式：P07 用真实 Command 启动本可执行文件副本，写标记后退出。
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(position) = raw_args.iter().position(|arg| arg == "--fixture-app") {
        let Some(marker) = raw_args.get(position + 1) else {
            eprintln!("--fixture-app 缺少标记路径");
            std::process::exit(2);
        };
        run_fixture_app(Path::new(marker));
    }
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) if error == "help" => {
            println!("用法: p10_acceptance [--report <json>] [--screenshots <dir>]");
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("参数错误：{error}");
            std::process::exit(2);
        }
    };
    if std::env::var("RUNBA_P10_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        let mut workspace = IsolatedWorkspace::create("p10-acceptance").unwrap_or_else(|error| {
            eprintln!("创建隔离根失败：{error}");
            std::process::exit(1);
        });
        let root = workspace.root().to_string_lossy().into_owned();
        // SAFETY: 父进程在 Windows 上设置仅供本验收子进程继承的隔离根环境变量。
        unsafe {
            std::env::set_var("RUNBA_P10_ISOLATED_ROOT", &root);
        }
        let code = match windows_harness::run_on_private_desktop() {
            Ok(code) => code,
            Err(error) => {
                eprintln!("无法在私有桌面运行验收：{error}");
                let _ = workspace.cleanup();
                std::process::exit(1);
            }
        };
        if let Err(error) = workspace.cleanup() {
            eprintln!("清理隔离根失败：{error}");
            std::process::exit(1);
        }
        std::process::exit(code as i32);
    }
    let report = match run_child_acceptance(&args) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("P10 验收失败：{error}");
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
    if let Some(dir) = &args.screenshots {
        let manifest_path = dir.join("manifest.json");
        let manifest = serde_json::json!({
            "source": "runba-desktop p10_acceptance (real GPUI GPUI-Fast D3D11 window on Windows private desktop, Window::render_to_image)",
            "mode": report.mode,
            "os": report.os,
            "arch": report.arch,
            "dataScope": report.data_scope,
            "checksPassed": report.checks.iter().filter(|check| check.pass).count(),
            "checksTotal": report.checks.len(),
            "note": "真实隔离数据/P10 主链路窗口渲染帧；输出为实际设备像素（本机 150% 缩放），未使用原型样本或设计稿叠加。",
            "screenshots": report.screenshots,
        });
        let manifest = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
        if let Err(error) = fs::write(&manifest_path, manifest) {
            eprintln!("写入截图 manifest 失败：{error}");
            std::process::exit(1);
        }
    }
    println!(
        "P10 real-isolated acceptance: {} ({}/{} checks, {} screenshots)",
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
