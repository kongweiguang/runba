// @author kongweiguang

//! P17a 真实桌面产品组合验收（Windows 私有桌面）。
//!
//! 使用真实 `LauncherRuntime` + `LivePlugins` 在同一隔离根内组合 P06 存储、唯一
//! `PluginHostEngine`（P11+P12+P13）、P16 插件中心与 P21 设置，覆盖本地包拖放/导入、
//! 权限确认、安装后立即使用、脚本即时计算、升级失败回滚、命令索引刷新、NSH 面板
//! 打开/返回与历史焦点、设置保存应用真实反馈。所有窗口只创建在私有桌面
//! `RunbaP17-*`，不切换/抓取用户桌面、不访问网络、不操作真实剪贴板/开机配置、
//! 不做系统跟踪或提权。

#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Check {
    name: String,
    pass: bool,
    detail: String,
}

impl Check {
    /// 记录通过项与可复核的实际证据文本。
    fn pass(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: true,
            detail: detail.into(),
        }
    }

    /// 记录失败项，保留真实状态供报告定位。
    fn fail(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            pass: false,
            detail: detail.into(),
        }
    }
}

type SharedOutcome = Arc<std::sync::Mutex<Option<Result<Vec<Check>, String>>>>;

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

/// 解析验收参数；未知参数直接报错，避免误写报告路径。
fn parse_args() -> Result<Args, String> {
    let mut report = PathBuf::from("target/p17-acceptance.json");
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

#[cfg(windows)]
mod windows_harness {
    use std::ffi::{OsStr, c_void};
    use std::fs;
    use std::mem::size_of;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, INFINITE,
        PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess,
        WaitForSingleObject,
    };

    static NEXT_CHILD_ID: AtomicU64 = AtomicU64::new(1);

    /// 转 NUL 结尾 UTF-16，供 Win32 W 接口使用。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 按 Windows 命令行规则引用单个参数，避免路径空格破坏子进程启动。
    pub fn quote_arg(arg: &OsStr) -> String {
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

    /// 读取当前线程桌面名称，确认验收只在私有桌面运行。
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

    /// 创建私有桌面并把自身重启到该桌面；等待退出码后关闭桌面。
    pub fn run_on_private_desktop() -> Result<u32, String> {
        let exe = std::env::current_exe().map_err(|error| format!("获取自身路径失败：{error}"))?;
        let desktop_name = format!("RunbaP17-{}", std::process::id());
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
        // SAFETY: 只标记当前验收子进程运行在私有桌面。
        unsafe {
            std::env::set_var("RUNBA_P17_ON_PRIVATE_DESKTOP", "1");
            std::env::set_var("RUNBA_P17_DESKTOP_NAME", &desktop_name);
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
            // SAFETY: desktop 由本函数创建，仅此处关闭一次。
            unsafe {
                CloseDesktop(desktop);
            }
            return Err(format!("CreateProcessW 失败：{error}"));
        }
        // SAFETY: process 已由 CreateProcessW 填充；等待后读取退出码并关闭句柄与桌面。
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

    /// 真实 `runba` 子进程句柄与临时输出文件；Drop 兜底终止未退出子进程。
    pub struct RealRunbaChild {
        process: HANDLE,
        pub pid: u32,
        stdout_path: PathBuf,
        stderr_path: PathBuf,
    }

    impl RealRunbaChild {
        /// 把真实 `runba` 二进制启动到指定私有桌面，并重定向输出。
        pub fn spawn(desktop_name: &str, exe: &Path, args: &[String]) -> Result<Self, String> {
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
            let stdout_path = temp.join(format!("runba-p17-{id}.out"));
            let stderr_path = temp.join(format!("runba-p17-{id}.err"));
            let stdout_file = fs::File::create(&stdout_path)
                .map_err(|error| format!("创建子进程 stdout 失败：{error}"))?;
            let stderr_file = fs::File::create(&stderr_path)
                .map_err(|error| format!("创建子进程 stderr 失败：{error}"))?;
            let stdin_file =
                fs::File::open("NUL").map_err(|error| format!("打开 NUL 失败：{error}"))?;
            use std::os::windows::io::AsRawHandle;
            let stdout_handle = stdout_file.as_raw_handle() as HANDLE;
            let stderr_handle = stderr_file.as_raw_handle() as HANDLE;
            let stdin_handle = stdin_file.as_raw_handle() as HANDLE;
            for handle in [stdout_handle, stderr_handle, stdin_handle] {
                // SAFETY: 只继承本函数创建的标准句柄，不继承其他句柄。
                assert_ne!(
                    unsafe {
                        SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)
                    },
                    0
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
            // SAFETY: 不再需要线程句柄，进程句柄由本结构持有。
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

        /// 有界等待子进程退出并返回真实退出码；超时终止自己的子进程并报错。
        pub fn wait_exit(&self, timeout: Duration) -> Result<u32, String> {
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
                            return Err(format!(
                                "等待真实 runba 退出超时；stdout:\n{}\nstderr:\n{}",
                                self.stdout_text(),
                                self.stderr_text()
                            ));
                        }
                    }
                    other => return Err(format!("等待子进程返回未知状态 {other}")),
                }
            }
        }

        /// 读取重定向 stdout。
        pub fn stdout_text(&self) -> String {
            fs::read_to_string(&self.stdout_path).unwrap_or_default()
        }

        /// 读取重定向 stderr。
        pub fn stderr_text(&self) -> String {
            fs::read_to_string(&self.stderr_path).unwrap_or_default()
        }
    }

    impl Drop for RealRunbaChild {
        /// 失败路径兜底终止并等待本结构启动的子进程。
        fn drop(&mut self) {
            // SAFETY: 只 terminate 本结构持有的子进程句柄。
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
}

#[cfg(not(windows))]
fn main() {
    eprintln!("P17 真实私有桌面验收当前只在 Windows 主机运行");
    std::process::exit(2);
}

#[cfg(not(windows))]
mod windows_harness {}

/// 在普通子进程中以无窗口标志运行 `runba` IPC 客户端命令。
#[cfg(windows)]
fn run_client(exe: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(exe)
        .args(args)
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|error| format!("启动 runba 客户端失败：{error}"))
}

/// 解析真实 `runba` 二进制路径；需要先构建 `runba` bin。
fn resolve_runba_exe() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_runba") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
    }
    let current =
        std::env::current_exe().map_err(|error| format!("获取当前示例路径失败：{error}"))?;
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

/// 定位真实 `runba-script-worker` sidecar；验收子进程显式写入环境变量供 P14 引擎使用。
fn resolve_script_worker() -> Option<PathBuf> {
    let exe_name = format!("runba-script-worker{}", std::env::consts::EXE_SUFFIX);
    if let Some(configured) = std::env::var_os("RUNBA_SCRIPT_WORKER") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR") {
        for profile in ["debug", "release"] {
            let candidate = PathBuf::from(&target_dir).join(profile).join(&exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let current = std::env::current_exe().ok()?;
    let mut directory = current.parent();
    for _ in 0..5 {
        let dir = directory?;
        let candidate = dir.join(&exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        directory = dir.parent();
    }
    None
}

/// 用真实 Deflate ZIP 写出 `.runba` 包；只让测试数据落在临时根目录。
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

#[cfg(windows)]
mod acceptance {
    use super::*;

    use gpui_kit::{
        App, AppContext as _, AsyncApp, Bounds, Entity, EntityInputHandler as _, Focusable as _,
        Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, Render,
        Window, WindowBounds, WindowHandle, WindowOptions, point, px, size,
    };
    use runba_app_index::IndexConfig;
    use runba_desktop::launcher::{LauncherRuntime, LauncherStartOptions, LivePlugins, PanelHost};
    use runba_infrastructure::{StorageEnvironment, StoragePaths};
    use runba_launcher_view::{
        BrandMenuAction, FeedbackKind, LauncherContext, ThemeKind, UpdateCheckState,
        pending_host_ui_count,
    };
    use runba_nsh_runtime::HostServiceResult;
    use runba_platform::SessionConfig;
    use runba_plugin_center::{CenterTab, ManagementAction, NoticeAction, PluginCenterView};
    use runba_plugin_host::{ClipboardBackend, ClipboardHistoryContent, HostAccessContext};
    use runba_plugin_manager::PluginState;
    use runba_settings_view::{CommandTab, FieldId, SettingsView, ThemeSetting, WindowWidth};

    const SCRIPT_ID: &str = "dev.runba.p17.script";
    const NSH_ID: &str = "dev.runba.p17.panel";
    const SCRIPT_COMMAND: &str = "plugin:dev.runba.p17.script:count";
    const PANEL_COMMAND: &str = "plugin:dev.runba.p17.panel:panel";

    /// 主界面显式粘贴验收替身：只在内存保存文本并支持阻塞读取，不触碰真实剪贴板。
    struct MockPasteClipboard {
        content: std::sync::Mutex<Option<ClipboardHistoryContent>>,
        reads: std::sync::atomic::AtomicUsize,
        gate: std::sync::Mutex<Option<Arc<MockPasteGate>>>,
    }

    /// 可控阻塞闸门；用于在读取进行中关闭/分离面板并释放迟到回调。
    struct MockPasteGate {
        entered: std::sync::atomic::AtomicBool,
        released: std::sync::atomic::AtomicBool,
        lock: std::sync::Mutex<()>,
        condvar: std::sync::Condvar,
    }

    impl MockPasteGate {
        /// 创建未进入、未释放的读取闸门。
        fn new() -> Self {
            Self {
                entered: std::sync::atomic::AtomicBool::new(false),
                released: std::sync::atomic::AtomicBool::new(false),
                lock: std::sync::Mutex::new(()),
                condvar: std::sync::Condvar::new(),
            }
        }

        /// 标记读取已进入闸门并等待测试释放。
        fn wait_in_read(&self) {
            self.entered
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let mut guard = self
                .lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while !self.released.load(std::sync::atomic::Ordering::SeqCst) {
                guard = self
                    .condvar
                    .wait(guard)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }

        /// 测试断言后台读取已到达阻塞点。
        fn has_entered(&self) -> bool {
            self.entered.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// 释放阻塞读取；可重复调用。
        fn release(&self) {
            self.released
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.condvar.notify_all();
        }
    }

    impl MockPasteClipboard {
        /// 创建空文本剪贴板替身与阻塞闸门槽位。
        fn new() -> Self {
            Self {
                content: std::sync::Mutex::new(None),
                reads: std::sync::atomic::AtomicUsize::new(0),
                gate: std::sync::Mutex::new(None),
            }
        }

        /// 设置当前可粘贴文本；仅内存有效，不读取系统剪贴板。
        fn set_text(&self, text: &str) {
            *self
                .content
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some(ClipboardHistoryContent::Text(text.to_owned()));
        }

        /// 让下一次显式读取在读取计数后阻塞，返回可释放闸门。
        fn block_next_read(&self) -> Arc<MockPasteGate> {
            let gate = Arc::new(MockPasteGate::new());
            *self
                .gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(gate.clone());
            gate
        }

        /// 当前累计显式读取次数；用于断言粘贴请求确实进入宿主通道。
        fn reads(&self) -> usize {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl ClipboardBackend for MockPasteClipboard {
        /// 兼容旧文本入口，复用同一显式粘贴读取。
        fn read_text(&self, context: &HostAccessContext) -> HostServiceResult<Option<String>> {
            match self.read_for_paste(context)? {
                Some(ClipboardHistoryContent::Text(text)) => Ok(Some(text)),
                _ => Ok(None),
            }
        }

        /// 记录一次显式粘贴读取；按闸门阻塞后再返回内存快照。
        fn read_for_paste(
            &self,
            _context: &HostAccessContext,
        ) -> HostServiceResult<Option<ClipboardHistoryContent>> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let content = self
                .content
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let gate = self
                .gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(gate) = gate {
                gate.wait_in_read();
            }
            Ok(content)
        }
    }

    /// 读取当前启动器逻辑宽度；面板顶栏按钮坐标与布局宽度共用，避免硬编码 800/680。
    fn launcher_logical_width(cx: &mut AsyncApp, session: &LauncherRuntime) -> f32 {
        let view = session.view().clone();
        cx.update(|app| view.read(app).controller().width())
    }

    /// 嵌入面板顶栏按钮中心坐标：返回/关闭共用 48 高顶栏，右侧依次为独立/固定/关闭。
    fn panel_topbar_button_x(width: f32, slot_from_right: usize) -> f32 {
        width - 12.0 - 15.0 - slot_from_right as f32 * 40.0
    }

    /// 错误页操作按钮点击坐标：48 顶栏 + PanelHost 内部固定几何（132/34/24/132+8）。
    fn panel_error_action_center(action_index: usize) -> (f32, f32) {
        (
            24.0 + action_index as f32 * (132.0 + 8.0) + 66.0,
            48.0 + 132.0 + 17.0,
        )
    }

    /// 读取面板 AppView 输入框文本；兼容嵌入与独立窗口两种宿主。
    fn read_panel_input(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        detached: bool,
    ) -> Result<Option<String>, String> {
        let host = if detached {
            session.detached_panel_entity()
        } else {
            session.active_panel_entity()
        }
        .ok_or("读取面板输入时面板不存在")?;
        let app_entity = cx
            .update(|app| host.read(app).app_entity())
            .ok_or("读取面板输入时 AppView 缺失")?;
        if detached {
            let text = session
                .with_detached_panel_window(cx, |window, app| {
                    app_entity.update(app, |view, cx| {
                        let mut adjusted = None;
                        view.text_for_range(0..512, &mut adjusted, window, cx)
                    })
                })
                .flatten();
            Ok(text)
        } else {
            let window = session.window().ok_or("启动器窗口未打开")?;
            with_window(cx, window, |window, app| {
                app_entity.update(app, |view, cx| {
                    let mut adjusted = None;
                    view.text_for_range(0..512, &mut adjusted, window, cx)
                })
            })
        }
    }

    /// 等待用阻塞循环驱动主会话，同时让 GPUI 定时任务与后台线程有机会推进。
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

    /// 在创建 future 时记录调用位置，避免多个异步等待共用超时信息而无法定位失败步骤。
    #[track_caller]
    fn wait_until<'a>(
        cx: &'a mut AsyncApp,
        session: &'a mut LauncherRuntime,
        timeout: Duration,
        mut condition: impl FnMut(&LauncherRuntime) -> bool + 'a,
    ) -> impl std::future::Future<Output = Result<(), String>> + 'a {
        let caller = std::panic::Location::caller();
        async move {
            let deadline = Instant::now() + timeout;
            loop {
                tick_once(cx, session).await?;
                if condition(session) {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "等待真实启动器状态超时：{}:{}",
                        caller.file(),
                        caller.line()
                    ));
                }
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
        }
    }

    /// 保留调用位置并持续驱动会话，确保异步验收超时能定位到原始等待点。
    #[track_caller]
    fn wait_for<'a, T: 'a>(
        cx: &'a mut AsyncApp,
        session: &'a mut LauncherRuntime,
        timeout: Duration,
        mut probe: impl FnMut(&mut AsyncApp, &mut LauncherRuntime) -> Result<Option<T>, String> + 'a,
    ) -> impl std::future::Future<Output = Result<T, String>> + 'a {
        let caller = std::panic::Location::caller();
        async move {
            let deadline = Instant::now() + timeout;
            loop {
                tick_once(cx, session).await?;
                if let Some(value) = probe(cx, session)? {
                    return Ok(value);
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "等待异步状态超时：{}:{}",
                        caller.file(),
                        caller.line()
                    ));
                }
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
        }
    }

    /// 只更新窗口/App，避免在事件分发渲染期间重复租借根实体。
    fn with_window<R, T: 'static + Render>(
        cx: &mut AsyncApp,
        window: WindowHandle<T>,
        f: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> Result<R, String> {
        cx.update(|app| app.update_window(window.into(), |_, window, cx| f(window, cx)))
            .map_err(|error| format!("窗口更新失败：{error}"))
    }

    /// 在独立 App 更新中更新窗口根视图；不与 `update_window` 嵌套避免窗口表
    /// 临时移除导致的 `window not found`。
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

    /// 在普通 App 更新中读取窗口根实体；GPUI 在 `update_window` 期间会把窗口
    /// 临时移出窗口表，因此只读查询必须走独立更新而不是嵌套在窗口更新闭包里。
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

    /// 派发真实鼠标点击，走 GPUI 命中测试与 on_click。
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
        })?;
        Ok(())
    }

    /// 读取启动器窗口当前逻辑视口尺寸；窗口未打开返回 None。
    fn launcher_viewport(cx: &mut AsyncApp, session: &LauncherRuntime) -> Option<(f32, f32)> {
        let window = session.window()?;
        with_window(cx, window, |window, _| {
            let viewport = window.viewport_size();
            (viewport.width.as_f32(), viewport.height.as_f32())
        })
        .ok()
    }

    /// 有界等待真实窗口视口高度收敛到当前布局高度；避免固定帧数在忙时
    /// 尚未等到下一帧 resize 就误报高度恢复失败，保证面板返回回归稳定。
    async fn wait_launcher_viewport_matches_layout(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
    ) -> Result<(), String> {
        wait_for(cx, session, Duration::from_secs(5), |cx, session| {
            let (layout_height, _, _, _) = launcher_state(cx, session);
            let Some((_, viewport_height)) = launcher_viewport(cx, session) else {
                return Ok(None);
            };
            if (viewport_height - layout_height).abs() < 2.0 {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        Ok(())
    }

    type CenterSummary = (
        bool,
        Option<String>,
        bool,
        Option<String>,
        Option<(String, String)>,
    );
    /// 读取启动器布局高度与面板状态。
    fn launcher_state(
        cx: &mut AsyncApp,
        session: &LauncherRuntime,
    ) -> (f32, bool, Option<String>, Option<String>) {
        let view = session.view().clone();
        cx.update(|app| {
            let view = view.read(app);
            (
                view.controller().layout().height,
                view.panel_active(),
                view.panel_title().map(str::to_owned),
                view.controller().query().to_owned().into(),
            )
        })
    }

    /// 读取启动器视图查询与选中键。
    fn launcher_query_selected(
        cx: &mut AsyncApp,
        session: &LauncherRuntime,
    ) -> (String, Option<String>) {
        let view = session.view().clone();
        cx.update(|app| {
            let view = view.read(app);
            (
                view.controller().query().to_owned(),
                view.controller().selected_key().map(str::to_owned),
            )
        })
    }

    /// 空渲染激活探针窗口：只在本私有桌面内真实占用一次激活状态，
    /// 用来复现其它应用抢焦点后返回 Runba 的窗口激活观察器路径。
    struct ActivationProbeView;

    impl Render for ActivationProbeView {
        /// 空视图只负责让窗口可激活并完成一帧绘制，不读取/修改任何用户数据。
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            gpui_kit::div()
        }
    }

    /// 在本进程私有桌面打开并聚焦独立探针窗口，用真实 Windows 激活切换
    /// 驱动启动器失焦；不向用户当前桌面或外部应用投递输入。
    async fn open_activation_probe_window(
        cx: &mut AsyncApp,
    ) -> Result<WindowHandle<ActivationProbeView>, String> {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(24.0), px(24.0)),
                size(px(220.0), px(140.0)),
            ))),
            focus: true,
            show: true,
            ..Default::default()
        };
        let opening = cx.update(|app| {
            app.open_window(options, |_window, cx| cx.new(|_cx| ActivationProbeView))
        });
        opening
            .await
            .map_err(|error| format!("打开焦点探针窗口失败：{error}"))
    }

    /// 驱动真实会话并等待启动器窗口 active 状态达到预期；用于确认 OS
    /// 激活切换已经进入 GPUI 窗口状态，而不是只检查发送了消息。
    async fn wait_launcher_active(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        expected: bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            tick_once(cx, session).await?;
            let active = if let Some(window) = session.window() {
                with_window(cx, window, |window, _| window.is_window_active())?
            } else {
                false
            };
            if active == expected {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("等待启动器窗口 active={expected} 超时"));
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    }

    /// 读取 GPUI 当前焦点是否落在启动器查询句柄或真实面板 AppView 句柄。
    ///
    /// 这是失焦再激活/重显示回归的直接判据：即使输入法窗口在底层仍能收到事件，
    /// 只要焦点句柄仍是启动器保留查询框，平台文本输入就会走错输入上下文。
    fn launcher_focus_state(
        cx: &mut AsyncApp,
        session: &LauncherRuntime,
    ) -> Result<(bool, bool), String> {
        let view = session.view().clone();
        let panel_app = session
            .active_panel_entity()
            .and_then(|panel| cx.update(|app| panel.read(app).app_entity()));
        let window = session.window().ok_or("启动器窗口未打开")?;
        with_window(cx, window, |window, app| {
            let launcher_focused = view.read(app).focus_handle().is_focused(window);
            let panel_focused = panel_app
                .is_some_and(|entity| entity.read(app).focus_handle(app).is_focused(window));
            (launcher_focused, panel_focused)
        })
    }

    /// 读取真实面板 AppView 输入框文本与 IME 组合标志；无焦点输入框时文本为 None。
    fn panel_input_snapshot(
        cx: &mut AsyncApp,
        session: &LauncherRuntime,
    ) -> Result<(Option<String>, bool), String> {
        let panel = session
            .active_panel_entity()
            .ok_or("读取面板输入前面板不存在")?;
        let app_entity = cx
            .update(|app| panel.read(app).app_entity())
            .ok_or("读取面板输入前 AppView 缺失")?;
        let window = session.window().ok_or("启动器窗口未打开")?;
        with_window(cx, window, |window, app| {
            app_entity.update(app, |view, cx| {
                let mut adjusted = None;
                let text = view.text_for_range(0..512, &mut adjusted, window, cx);
                let composing = view.marked_text_range(window, cx).is_some();
                (text, composing)
            })
        })
    }

    /// 通过公开视图方法设置查询并等待后端结果落地。
    async fn set_query(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        query: &str,
    ) -> Result<(), String> {
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_query_text(query, cx);
            });
        });
        pump(cx, session, 2).await
    }

    /// 通过真实品牌菜单切换主窗口固定态，供多个阶段共享同一用户路径与持久化回读。
    async fn set_window_pin_via_menu(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        desired: bool,
    ) -> Result<(), String> {
        let current = cx.update(|app| session.view().read(app).controller().window_pinned());
        if current == desired {
            return Ok(());
        }
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.open_brand_menu(cx));
        });
        pump(cx, session, 2).await?;
        let launcher = session.window().ok_or("固定菜单前启动器窗口未打开")?;
        for _ in 0..3 {
            dispatch_key(cx, launcher, "down", None, false, false, false)?;
        }
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_until(cx, session, Duration::from_secs(5), |session| {
            session.state().window_pinned == desired
        })
        .await?;
        pump(cx, session, 2).await?;
        Ok(())
    }

    /// 名称与别名须在上组首项，面板还须在下组；回车前必须等视图实际选中该结果，
    /// 避免搜索回包早于 UI 更新时误执行旧的匹配动作。
    async fn wait_named_command(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        query: &str,
        id: &str,
    ) -> Result<(), String> {
        let expected_selection = format!("results:{id}");
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let found = session.current_search().is_some_and(|search| {
                search.query == query
                    && search.results.first().is_some_and(|hit| hit.item.id == id)
                    && search.matches.iter().any(|item| item.id == id) == (id == PANEL_COMMAND)
            });
            let selected = found
                && cx.update(|app| {
                    session.view().read(app).controller().selected_key()
                        == Some(expected_selection.as_str())
                });
            Ok(selected.then_some(()))
        })
        .await
        .map_err(|error| {
            let actual = launcher_query_selected(cx, session);
            let navigated = cx.update(|app| {
                session.view().read(app).controller().has_user_navigated()
            });
            format!(
                "等待命令 {id} 的名称命中、动作分组与选中状态：{error}，实际查询及选中={actual:?}，用户已导航={navigated}"
            )
        })
    }

    /// 从真实搜索路径打开 NSH 面板，核对关键词命中后再回车，避免仅凭下组动作判定成功。
    async fn open_nsh_panel_from_search(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
    ) -> Result<Entity<PanelHost>, String> {
        let before_search = launcher_query_selected(cx, session);
        set_query(cx, session, "p17panel").await?;
        wait_named_command(cx, session, "p17panel", PANEL_COMMAND)
            .await
            .map_err(|error| format!("{error}，查询前状态={before_search:?}"))?;
        pump(cx, session, 2).await?;
        let selected_before_enter = launcher_query_selected(cx, session);
        let launcher = session.window().ok_or("打开面板前启动器窗口未显示")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.active_panel_entity().is_some()
        })
        .await
        .map_err(|error| {
            format!("搜索打开面板失败：{error}，回车前查询及选中={selected_before_enter:?}")
        })?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let Some(panel) = session.active_panel_entity() else {
                return Ok(None);
            };
            let ready = cx.update(|app| {
                let host = panel.read(app);
                host.is_open() && host.request().is_some()
            });
            if ready { Ok(Some(())) } else { Ok(None) }
        })
        .await?;
        pump(cx, session, 4).await?;
        session
            .active_panel_entity()
            .ok_or_else(|| "搜索打开后面板实体缺失".to_owned())
    }

    /// 向当前面板发送一个测试宿主事件；兼容嵌入与独立窗口持有的同一实体。
    fn send_panel_event(
        cx: &mut AsyncApp,
        session: &LauncherRuntime,
        detached: bool,
        event: &str,
        payload: serde_json::Value,
    ) -> Result<(), String> {
        let host = if detached {
            session.detached_panel_entity()
        } else {
            session.active_panel_entity()
        }
        .ok_or_else(|| "发送面板事件时面板不存在".to_owned())?;
        let channel = cx
            .update(|app| host.read(app).host_channel())
            .ok_or_else(|| "发送面板事件时 HostChannel 缺失".to_owned())?;
        channel
            .send(event, payload)
            .map_err(|error| format!("发送面板事件失败：{error}"))
    }

    /// 在独立面板窗口派发真实鼠标点击；只操作本进程私有桌面窗口。
    fn click_detached_at(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        x: f32,
        y: f32,
    ) -> Result<(), String> {
        session
            .with_detached_panel_window(cx, |window, app| {
                let position = point(px(x), px(y));
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    app,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    app,
                );
            })
            .ok_or_else(|| "独立面板窗口不存在".to_owned())?;
        Ok(())
    }

    /// 读取独立面板窗口逻辑视口宽度；窗口不存在时返回 None。
    fn detached_panel_viewport(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
    ) -> Option<(f32, f32)> {
        session.with_detached_panel_window(cx, |window, _| {
            let viewport = window.viewport_size();
            (viewport.width.as_f32(), viewport.height.as_f32())
        })
    }

    /// 打开插件中心：使用真实品牌菜单（默认首项插件中心）+ Enter 键盘路径。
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

    /// 读取插件中心当前状态摘要：窗口作业、确认中的包、已安装版本与提示。
    fn center_summary(
        cx: &mut AsyncApp,
        window: WindowHandle<PluginCenterView>,
    ) -> Result<CenterSummary, String> {
        read_view(cx, window, |view| {
            let state = view.state();
            Ok((
                state.job.is_some(),
                state
                    .confirmation
                    .as_ref()
                    .map(|confirm| confirm.report.manifest.id.as_str().to_owned()),
                state.confirmation.is_some(),
                state
                    .installed
                    .iter()
                    .find(|details| details.summary.id == SCRIPT_ID || details.summary.id == NSH_ID)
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

    /// 在插件中心后台导入本地包并等待权限确认弹层出现，返回真实预检权限。
    async fn import_in_center(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        center: WindowHandle<PluginCenterView>,
        path: PathBuf,
        expected_id: &str,
    ) -> Result<Vec<String>, String> {
        cx.update(|app| {
            center.update(app, |view, _window, cx| {
                view.import_local_path(path, cx);
            })
        })
        .map_err(|error| format!("触发本地导入失败：{error}"))?;
        wait_for(cx, session, Duration::from_secs(15), |cx, _session| {
            let summary = center_summary(cx, center)?;
            if summary.2 {
                Ok(Some(summary))
            } else if !summary.0 && summary.4.is_some() {
                Err(format!("导入未进入确认弹层：{:?}", summary.4))
            } else {
                Ok(None)
            }
        })
        .await?;
        // 读取确认弹层中的真实权限列表与候选 ID。
        let (id, permissions) = read_view(cx, center, |view| {
            let confirm = view
                .state()
                .confirmation
                .as_ref()
                .ok_or_else(|| "确认弹层已关闭".to_owned())?;
            let permissions: Vec<String> = confirm
                .report
                .permissions
                .iter()
                .map(|permission| permission.permission.clone())
                .collect();
            Ok((confirm.report.manifest.id.as_str().to_owned(), permissions))
        })?;
        if id != expected_id {
            return Err(format!("预检插件 ID 不符：期望 {expected_id} 实际 {id}"));
        }
        Ok(permissions)
    }

    /// 确认当前插件中心待确认安装并等待后台作业结束。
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
            if !summary.0 && !summary.2 {
                Ok(Some(summary))
            } else {
                Ok(None)
            }
        })
        .await?;
        Ok(())
    }

    /// 触发插件中心“立即使用”提示动作（与点击通知按钮共用同一事件路径）。
    async fn activate_use_plugin(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        center: WindowHandle<PluginCenterView>,
        plugin_id: &str,
    ) -> Result<(), String> {
        cx.update(|app| {
            center.update(app, |view, _window, cx| {
                view.activate_notice_action(
                    NoticeAction::UsePlugin {
                        plugin_id: plugin_id.to_owned(),
                    },
                    cx,
                );
            })
        })
        .map_err(|error| format!("触发立即使用失败：{error}"))?;
        pump(cx, session, 3).await
    }

    /// 通过后台窗口真实返回按钮关闭插件中心，等待启动器重新显示。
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

    /// 运行插件中心管理动作并等待作业结束与命令索引刷新。
    async fn management_in_center(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        center: WindowHandle<PluginCenterView>,
        plugin_id: &str,
        action: ManagementAction,
    ) -> Result<(), String> {
        cx.update(|app| {
            center.update(app, |view, _window, cx| {
                view.select_tab(CenterTab::Installed, cx);
                view.management_action(plugin_id, action, cx);
            })
        })
        .map_err(|error| format!("触发插件管理动作失败：{error}"))?;
        wait_for(cx, session, Duration::from_secs(15), |cx, _session| {
            let summary = center_summary(cx, center)?;
            if !summary.0 { Ok(Some(())) } else { Ok(None) }
        })
        .await?;
        pump(cx, session, 3).await
    }

    /// 打开设置窗口：真实品牌菜单向下选择“设置”并回车。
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

    /// 等待设置视图后台任务结束并返回真实提示标题/消息。
    async fn wait_settings_idle(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        window: WindowHandle<SettingsView>,
    ) -> Result<(Option<(String, String)>, String), String> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            tick_once(cx, session).await?;
            let (busy, notice, theme) = read_view(cx, window, |view| {
                Ok::<(bool, Option<(String, String)>, String), String>((
                    view.busy(),
                    view.notice()
                        .map(|notice| (notice.title.clone(), notice.message.clone())),
                    view.state().appearance.theme.as_str().to_owned(),
                ))
            })?;
            if !busy {
                return Ok((notice, theme));
            }
            if Instant::now() >= deadline {
                return Err("等待设置后台任务结束超时".to_owned());
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
    }

    /// 等待后台 IPC 客户端返回，同时持续 tick 主循环避免命名管道死锁。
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
            let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
            let _ = sender.send(run_client(&exe, &borrowed));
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

    /// 记录一条检查结果。
    fn record(checks: &mut Vec<Check>, name: &str, passed: bool, detail: impl Into<String>) {
        if passed {
            checks.push(Check::pass(name, detail));
        } else {
            checks.push(Check::fail(name, detail));
        }
    }

    async fn wait_idle_job(cx: &mut AsyncApp, session: &mut LauncherRuntime) -> Result<(), String> {
        for _ in 0..600 {
            tick_once(cx, session).await?;
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        Ok(())
    }

    /// P25p 第 7 项：主窗口失焦隐藏、菜单与固定抑制、真实品牌菜单持久固定。
    async fn run_p25p_focus_pin(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        runba_exe: &Path,
        profile: &str,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        // 7. 主窗口失焦自动隐藏、菜单/固定抑制与持久固定态。
        let probe = open_activation_probe_window(cx).await?;
        wait_launcher_active(cx, session, false).await?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.window().is_none() && !session.status().visible
        })
        .await?;
        pump(cx, session, 3).await?;
        let hidden_on_blur = session.window().is_none() && !session.status().visible;
        cx.update(|app| {
            let _ = probe.update(app, |_, window, _| window.remove_window());
        });
        pump(cx, session, 2).await?;
        let toggle_hidden =
            client_while_pumping(cx, session, runba_exe, &["toggle", "--profile", profile]).await?;
        if !toggle_hidden.status.success() {
            return Err(format!(
                "自动隐藏后 toggle 重显失败：{}",
                String::from_utf8_lossy(&toggle_hidden.stderr)
            ));
        }
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.window().is_some() && session.status().visible
        })
        .await?;
        pump(cx, session, 4).await?;
        let (query_after_blur, _) = launcher_query_selected(cx, session);
        record(
            checks,
            "focus_loss_hides_unpinned_launcher_and_toggle_restores",
            hidden_on_blur && query_after_blur.is_empty(),
            format!("hidden={hidden_on_blur} query_after={query_after_blur:?}"),
        );

        // 菜单打开时失焦不隐藏：品牌菜单 overlay 抑制误隐藏。
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.open_brand_menu(cx));
        });
        pump(cx, session, 2).await?;
        let probe = open_activation_probe_window(cx).await?;
        wait_launcher_active(cx, session, false).await?;
        pump(cx, session, 6).await?;
        let menu_suppressed_hide = session.window().is_some() && session.status().visible;
        cx.update(|app| {
            let _ = probe.update(app, |_, window, _| window.remove_window());
        });
        pump(cx, session, 2).await?;
        let launcher = session.window().ok_or("菜单抑制后启动器窗口丢失")?;
        with_window(cx, launcher, |window, _| window.activate_window())?;
        wait_launcher_active(cx, session, true).await?;
        dispatch_key(cx, launcher, "escape", None, false, false, false)?;
        pump(cx, session, 2).await?;
        let menu_closed = cx.update(|app| !session.view().read(app).controller().overlay_open());

        // 通过品牌菜单真实切换持久固定，再验证固定后失焦保持可见。
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.open_brand_menu(cx));
        });
        pump(cx, session, 2).await?;
        let launcher = session.window().ok_or("固定菜单前启动器窗口未打开")?;
        for _ in 0..3 {
            dispatch_key(cx, launcher, "down", None, false, false, false)?;
        }
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_until(cx, session, Duration::from_secs(5), |session| {
            session.state().window_pinned
        })
        .await?;
        pump(cx, session, 2).await?;
        let view_pinned = cx.update(|app| session.view().read(app).controller().window_pinned());
        let probe = open_activation_probe_window(cx).await?;
        wait_launcher_active(cx, session, false).await?;
        pump(cx, session, 6).await?;
        let pinned_suppressed_hide = session.window().is_some() && session.status().visible;
        cx.update(|app| {
            let _ = probe.update(app, |_, window, _| window.remove_window());
        });
        pump(cx, session, 2).await?;
        let launcher = session.window().ok_or("固定失焦后启动器窗口丢失")?;
        with_window(cx, launcher, |window, _| window.activate_window())?;
        wait_launcher_active(cx, session, true).await?;
        pump(cx, session, 2).await?;
        record(
            checks,
            "menu_and_window_pin_suppress_blur_hide",
            menu_closed
                && menu_suppressed_hide
                && session.state().window_pinned
                && view_pinned
                && pinned_suppressed_hide,
            format!(
                "menu_closed={menu_closed} menu_suppressed_hide={menu_suppressed_hide} state_pinned={} view_pinned={view_pinned} pinned_suppressed_hide={pinned_suppressed_hide}",
                session.state().window_pinned
            ),
        );
        // 后续子窗口/分离提示抑制验收必须在未固定主窗口状态下完成；
        // 退出前再通过同一菜单路径重新固定以验证重启恢复。
        set_window_pin_via_menu(cx, session, false).await?;
        Ok(())
    }

    /// P25p3：原生模态期间失焦不误隐藏、计数恢复，以及主菜单更新检查状态与反馈。
    async fn run_p25p3_native_modal_and_update_menu(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        runba_exe: &Path,
        profile: &str,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        let view = session.view().clone();
        let check_updates_entry = |cx: &mut AsyncApp| -> Option<(Option<String>, bool, bool)> {
            cx.update(|app| {
                view.read(app)
                    .controller()
                    .brand_menu_entries()
                    .into_iter()
                    .find(|entry| entry.action == BrandMenuAction::CheckUpdates)
                    .map(|entry| (entry.shortcut, entry.dot, entry.enabled))
            })
        };

        // 1) 未检查不得显示“最新”或提示点；可信 Available 才显示提示点。
        let initial_entry = check_updates_entry(cx).ok_or("品牌菜单缺少检查更新入口")?;
        let initial_ok = initial_entry.0.is_none() && !initial_entry.1 && initial_entry.2;
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_update_check_state(UpdateCheckState::Available, cx);
            });
        });
        let available_entry = check_updates_entry(cx).ok_or("品牌菜单缺少检查更新入口")?;
        let available_ok = available_entry.1 && available_entry.0.is_none();

        // 2) 通过真实品牌菜单触发检查：Test 环境无协调器，进入不可用并给出清晰反馈，
        // 同时清空旧更新提示点；菜单不再保留“检查中…”或旧的提示点。
        cx.update(|app| {
            view.update(app, |view, cx| view.open_brand_menu(cx));
        });
        pump(cx, session, 2).await?;
        let launcher = session.window().ok_or("更新菜单验收前启动器窗口未打开")?;
        dispatch_key(cx, launcher, "down", None, false, false, false)?;
        dispatch_key(cx, launcher, "down", None, false, false, false)?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_for(cx, session, Duration::from_secs(5), |cx, session| {
            let view = session.view().clone();
            let state = cx.update(|app| view.read(app).controller().update_check_state());
            if state == UpdateCheckState::Unavailable {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 4).await?;
        let unavailable_entry = check_updates_entry(cx).ok_or("品牌菜单缺少检查更新入口")?;
        let unavailable_feedback = cx.update(|app| {
            let controller = view.read(app).controller();
            (
                controller.update_available(),
                controller.feedback().cloned(),
                controller.update_check_state(),
            )
        });
        let unavailable_ok = !unavailable_feedback.0
            && unavailable_feedback.2 == UpdateCheckState::Unavailable
            && !unavailable_entry.1
            && unavailable_entry.2
            && matches!(
                unavailable_entry.0.as_deref(),
                Some("不可用" | "Unavailable")
            )
            && unavailable_feedback.1.as_ref().is_some_and(|feedback| {
                feedback.kind == FeedbackKind::Warning
                    && feedback.title.contains("更新检查不可用")
                    && feedback.detail.is_some()
            });

        // 3) 可信最新/失败状态互斥：仅“最新”显示文案且不显示提示点，失败清空提示点。
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_update_check_state(UpdateCheckState::UpToDate, cx);
            });
        });
        let up_to_date_entry = check_updates_entry(cx).ok_or("品牌菜单缺少检查更新入口")?;
        let up_to_date_ok = !up_to_date_entry.1
            && matches!(up_to_date_entry.0.as_deref(), Some("最新" | "Up to date"));
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_update_check_state(UpdateCheckState::Failed, cx);
            });
        });
        let failed_entry = check_updates_entry(cx).ok_or("品牌菜单缺少检查更新入口")?;
        let failed_ok =
            !failed_entry.1 && matches!(failed_entry.0.as_deref(), Some("失败" | "Failed"));
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_update_check_state(UpdateCheckState::Initial, cx);
            });
        });
        record(
            checks,
            "update_menu_initial_not_latest_and_unavailable_feedback_clears_dot",
            initial_ok && available_ok && unavailable_ok && up_to_date_ok && failed_ok,
            format!(
                "initial={initial_ok} available_dot={available_ok} unavailable={unavailable_ok} latest={up_to_date_ok} failed={failed_ok} feedback={:?}",
                unavailable_feedback.1.map(|feedback| feedback.title)
            ),
        );

        // 4) 原生模态期间失焦不隐藏；结束后计数归零，普通失焦隐藏恢复。
        wait_launcher_active(cx, session, true).await?;
        let modal_begun = session.begin_native_modal_for_testing();
        let probe = open_activation_probe_window(cx).await?;
        wait_launcher_active(cx, session, false).await?;
        pump(cx, session, 6).await?;
        let modal_suppressed = session.window().is_some()
            && session.status().visible
            && !session.native_modal_inactive_for_testing();
        cx.update(|app| {
            let _ = probe.update(app, |_, window, _| window.remove_window());
        });
        let launcher = session.window().ok_or("模态抑制后启动器窗口丢失")?;
        with_window(cx, launcher, |window, _| window.activate_window())?;
        wait_launcher_active(cx, session, true).await?;
        pump(cx, session, 2).await?;
        let modal_ended = session.end_native_modal_for_testing();
        let modal_restored = modal_ended && session.native_modal_inactive_for_testing();
        let probe = open_activation_probe_window(cx).await?;
        wait_launcher_active(cx, session, false).await?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.window().is_none() && !session.status().visible
        })
        .await?;
        pump(cx, session, 3).await?;
        let hidden_after_modal = session.window().is_none() && !session.status().visible;
        cx.update(|app| {
            let _ = probe.update(app, |_, window, _| window.remove_window());
        });
        pump(cx, session, 2).await?;
        let toggle =
            client_while_pumping(cx, session, runba_exe, &["toggle", "--profile", profile]).await?;
        if !toggle.status.success() {
            return Err(format!(
                "模态验收后 toggle 重显失败：{}",
                String::from_utf8_lossy(&toggle.stderr)
            ));
        }
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.window().is_some() && session.status().visible
        })
        .await?;
        pump(cx, session, 4).await?;
        let launcher = session.window().ok_or("模态验收重显后启动器窗口丢失")?;
        with_window(cx, launcher, |window, _| window.activate_window())?;
        wait_launcher_active(cx, session, true).await?;
        pump(cx, session, 2).await?;
        record(
            checks,
            "native_modal_suppresses_blur_hide_and_restores_after_close",
            modal_begun && modal_suppressed && modal_restored && hidden_after_modal,
            format!(
                "begun={modal_begun} suppressed={modal_suppressed} restored={modal_restored} hidden_after={hidden_after_modal}"
            ),
        );
        Ok(())
    }

    /// P25p 第 8 项：独立打开原地转移实时保留输入与实例，并验证缩放和关闭回收。
    async fn run_p25p_detach_in_place(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        let engine = session
            .live_plugins()
            .and_then(|live| live.engine())
            .ok_or("P25p 面板验收缺少插件引擎")?;
        // 8. 独立打开：原位转移保留面板实例、输入与启动器查询；窗口真实可缩放并可从关闭按钮回收。
        let panel = open_nsh_panel_from_search(cx, session).await?;
        send_panel_event(cx, session, false, "p13.focus-input", serde_json::json!({}))?;
        send_panel_event(
            cx,
            session,
            false,
            "p13.set-draft",
            serde_json::json!({"text": "P25保留输入"}),
        )?;
        wait_for(
            cx,
            session,
            Duration::from_secs(10),
            |cx, session| match read_panel_input(cx, session, false)? {
                Some(text) if text.contains("P25保留输入") => Ok(Some(text)),
                _ => Ok(None),
            },
        )
        .await?;
        let old_instance = cx
            .update(|app| panel.read(app).instance_id().map(str::to_owned))
            .ok_or("面板实例缺失")?;
        let old_app_entity =
            cx.update(|app| panel.read(app).app_entity().map(|app| app.entity_id()));
        let launcher = session.window().ok_or("分离前启动器窗口未打开")?;
        let width = launcher_logical_width(cx, session);
        click_at(cx, launcher, panel_topbar_button_x(width, 2), 24.0)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.detached_panel_entity().is_some() && session.active_panel_entity().is_none()
        })
        .await?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            if detached_panel_viewport(cx, session).is_some() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let detached_active = wait_for(cx, session, Duration::from_secs(5), |cx, session| {
            if session.with_detached_panel_window(cx, |window, _| window.is_window_active())
                == Some(true)
            {
                Ok(Some(true))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 6).await?;
        let detached_host = session
            .detached_panel_entity()
            .ok_or("分离后面板实体缺失")?;
        let detached_instance = cx
            .update(|app| detached_host.read(app).instance_id().map(str::to_owned))
            .unwrap_or_default();
        let detached_app_entity = cx.update(|app| {
            detached_host
                .read(app)
                .app_entity()
                .map(|app| app.entity_id())
        });
        let detached_input = read_panel_input(cx, session, true)?;
        let launcher_kept = session.window().is_some() && session.status().visible;
        let viewport_before = detached_panel_viewport(cx, session).unwrap_or((0.0, 0.0));
        session.with_detached_panel_window(cx, |window, _| {
            window.resize(size(px(860.0), px(560.0)));
        });
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let now = detached_panel_viewport(cx, session).unwrap_or((0.0, 0.0));
            if (now.0 - viewport_before.0).abs() > 20.0 || (now.1 - viewport_before.1).abs() > 20.0
            {
                Ok(Some(now))
            } else {
                Ok(None)
            }
        })
        .await?;
        let viewport_after = detached_panel_viewport(cx, session).unwrap_or((0.0, 0.0));
        // P25j3：关闭 NSH 独立面板只移除自身链，不得删除其他存活面板以它为祖先的链。
        let live_child_instance = "p25p3-live-child-panel";
        let live_child_chain = vec![NSH_ID.to_owned(), "dev.runba.p17.live-child".to_owned()];
        let live_chain_bound =
            session.bind_instance_chain_for_testing(live_child_instance, live_child_chain.clone());
        pump(cx, session, 4).await?;
        click_detached_at(cx, session, viewport_after.0 - 27.0, 24.0)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.detached_panel_entity().is_none()
        })
        .await?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.window().is_some() && session.status().visible
        })
        .await?;
        pump(cx, session, 4).await?;
        let (query_after_detached, _) = launcher_query_selected(cx, session);
        let released = engine
            .nsh_runtime()
            .instance_status(&old_instance)
            .is_none();
        let live_chain_preserved =
            session.instance_chain_for_testing(live_child_instance) == Some(live_child_chain);
        let live_chain_released = session.release_instance_chain_for_testing(live_child_instance);
        record(
            checks,
            "panel_close_keeps_other_live_ancestor_chain",
            live_chain_bound && live_chain_preserved && live_chain_released,
            format!(
                "bound={live_chain_bound} preserved={live_chain_preserved} released={live_chain_released}"
            ),
        );
        record(
            checks,
            "panel_detach_moves_live_instance_resizable_and_closes_cleanly",
            detached_instance == old_instance
                && detached_app_entity == old_app_entity
                && detached_input
                    .as_deref()
                    .is_some_and(|text| text.contains("P25保留输入"))
                && launcher_kept
                && detached_active
                && (viewport_after.0 - viewport_before.0).abs() > 20.0
                && query_after_detached == "p17panel"
                && released,
            format!(
                "same_instance={} same_app={} input={detached_input:?} launcher_kept={launcher_kept} detached_active={detached_active} viewport_before={viewport_before:?} viewport_after={viewport_after:?} query={query_after_detached:?} released={released}",
                detached_instance == old_instance,
                detached_app_entity == old_app_entity
            ),
        );
        set_query(cx, session, "").await?;

        Ok(())
    }

    /// P25p 第 9 项：IME 组合下不安全转移显示提示与选择，确认后新实例重开。
    async fn run_p25p_detach_prompt(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        let engine = session
            .live_plugins()
            .and_then(|live| live.engine())
            .ok_or("P25p 面板验收缺少插件引擎")?;
        // 9. 不能安全转移时显示提示与选择：IME 组合态取消保持嵌入，确认后新实例重开。
        let panel = open_nsh_panel_from_search(cx, session).await?;
        let old_instance = cx
            .update(|app| panel.read(app).instance_id().map(str::to_owned))
            .unwrap_or_default();
        let app_entity = cx
            .update(|app| panel.read(app).app_entity())
            .ok_or("分离提示前 AppView 缺失")?;
        let launcher = session.window().ok_or("分离提示前启动器窗口未打开")?;
        with_window(cx, launcher, |window, app| {
            app_entity.update(app, |view, cx| {
                view.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
            });
        })?;
        pump(cx, session, 2).await?;
        let width = launcher_logical_width(cx, session);
        click_at(cx, launcher, panel_topbar_button_x(width, 2), 24.0)?;
        wait_for(cx, session, Duration::from_secs(5), |cx, session| {
            if cx.update(|app| session.view().read(app).panel_detach_prompt().is_some()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 4).await?;
        let prompt_pending =
            session.active_panel_entity().is_some() && session.detached_panel_entity().is_none();
        // 分离确认弹层本身属于宿主对话框：失焦必须保持父窗口与提示不丢失。
        let probe = open_activation_probe_window(cx).await?;
        wait_launcher_active(cx, session, false).await?;
        pump(cx, session, 6).await?;
        let prompt_suppressed_hide = session.window().is_some()
            && session.status().visible
            && cx.update(|app| session.view().read(app).panel_detach_prompt().is_some());
        cx.update(|app| {
            let _ = probe.update(app, |_, window, _| window.remove_window());
        });
        pump(cx, session, 2).await?;
        let launcher = session.window().ok_or("提示抑制后启动器窗口丢失")?;
        with_window(cx, launcher, |window, _| window.activate_window())?;
        wait_launcher_active(cx, session, true).await?;
        pump(cx, session, 2).await?;
        let (cancel_x, cancel_y) = cx
            .update(|app| {
                session
                    .view()
                    .read(app)
                    .panel_detach_prompt_button_center(false)
            })
            .ok_or("分离提示取消按钮坐标缺失")?;
        let launcher = session.window().ok_or("取消提示前启动器窗口未打开")?;
        click_at(cx, launcher, cancel_x, cancel_y)?;
        wait_for(cx, session, Duration::from_secs(5), |cx, session| {
            if cx.update(|app| session.view().read(app).panel_detach_prompt().is_none()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let cancelled_kept =
            session.active_panel_entity().is_some() && session.detached_panel_entity().is_none();
        let width = launcher_logical_width(cx, session);
        click_at(cx, launcher, panel_topbar_button_x(width, 2), 24.0)?;
        wait_for(cx, session, Duration::from_secs(5), |cx, session| {
            if cx.update(|app| session.view().read(app).panel_detach_prompt().is_some()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let (confirm_x, confirm_y) = cx
            .update(|app| {
                session
                    .view()
                    .read(app)
                    .panel_detach_prompt_button_center(true)
            })
            .ok_or("分离提示确认按钮坐标缺失")?;
        pump(cx, session, 4).await?;
        let launcher = session.window().ok_or("确认提示前启动器窗口未打开")?;
        click_at(cx, launcher, confirm_x, confirm_y)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.detached_panel_entity().is_some() && session.active_panel_entity().is_none()
        })
        .await?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            if detached_panel_viewport(cx, session).is_some() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 6).await?;
        let fresh_host = session
            .detached_panel_entity()
            .ok_or("确认分离后面板缺失")?;
        let fresh_instance = cx
            .update(|app| fresh_host.read(app).instance_id().map(str::to_owned))
            .unwrap_or_default();
        let fresh_open = cx.update(|app| fresh_host.read(app).is_open());
        let old_released = engine
            .nsh_runtime()
            .instance_status(&old_instance)
            .is_none();
        let viewport = detached_panel_viewport(cx, session).unwrap_or((0.0, 0.0));
        click_detached_at(cx, session, viewport.0 - 27.0, 24.0)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.detached_panel_entity().is_none()
        })
        .await?;
        pump(cx, session, 4).await?;
        record(
            checks,
            "panel_detach_unsafe_prompts_and_reopens_fresh_on_confirm",
            prompt_pending
                && prompt_suppressed_hide
                && cancelled_kept
                && fresh_instance != old_instance
                && fresh_open
                && old_released,
            format!(
                "prompt_pending={prompt_pending} prompt_suppressed_hide={prompt_suppressed_hide} cancelled_kept={cancelled_kept} old={old_instance:?} fresh={fresh_instance:?} fresh_open={fresh_open} old_released={old_released}"
            ),
        );
        set_query(cx, session, "").await?;

        Ok(())
    }

    /// P25p2 第 4 项：强制重建分离失败时必须保留原嵌入面板、祖先链与已输入内容。
    ///
    /// 通过暂时移走已安装入口文件注入读取失败，真实走 ForceFresh 确认路径；失败后
    /// 恢复文件并验证旧实例/AppView/输入与错误卡，随后从顶栏返回清理面板。
    async fn run_p25p_force_detach_failure_preserves_input(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        let engine = session
            .live_plugins()
            .and_then(|live| live.engine())
            .ok_or("P25p2 强制分离失败验收缺少插件引擎")?;
        let panel = open_nsh_panel_from_search(cx, session).await?;
        send_panel_event(cx, session, false, "p13.focus-input", serde_json::json!({}))?;
        send_panel_event(
            cx,
            session,
            false,
            "p13.set-draft",
            serde_json::json!({"text": "强制分离保留输入"}),
        )?;
        wait_for(
            cx,
            session,
            Duration::from_secs(10),
            |cx, session| match read_panel_input(cx, session, false)? {
                Some(text) if text.contains("强制分离保留输入") => Ok(Some(text)),
                _ => Ok(None),
            },
        )
        .await?;
        let old_instance = cx
            .update(|app| panel.read(app).instance_id().map(str::to_owned))
            .ok_or("P25p2 强制分离前面板实例缺失")?;
        let old_app_entity = cx.update(|app| {
            panel
                .read(app)
                .app_entity()
                .map(|app_entity| app_entity.entity_id())
        });
        let app_entity = cx
            .update(|app| panel.read(app).app_entity())
            .ok_or("P25p2 强制分离前 AppView 缺失")?;
        let launcher = session.window().ok_or("P25p2 强制分离前启动器窗口未打开")?;
        with_window(cx, launcher, |window, app| {
            app_entity.update(app, |view, cx| {
                view.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
            });
        })?;
        pump(cx, session, 2).await?;
        let descriptor = engine
            .resolve_descriptor(NSH_ID)
            .map_err(|error| format!("读取 NSH 描述符失败：{}", error.message()))?;
        let entry_path = descriptor.entry_path.ok_or("NSH 描述符缺少入口文件路径")?;
        let backup_path = entry_path.with_extension("js.p25p2-bak");
        let _ = fs::remove_file(&backup_path);
        fs::rename(&entry_path, &backup_path)
            .map_err(|error| format!("注入入口文件故障失败：{error}"))?;
        let width = launcher_logical_width(cx, session);
        click_at(cx, launcher, panel_topbar_button_x(width, 2), 24.0)?;
        let wait_prompt = wait_for(cx, session, Duration::from_secs(5), |cx, session| {
            if cx.update(|app| session.view().read(app).panel_detach_prompt().is_some()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await;
        if let Err(error) = wait_prompt {
            let _ = fs::rename(&backup_path, &entry_path);
            return Err(error);
        }
        pump(cx, session, 4).await?;
        let (confirm_x, confirm_y) = cx
            .update(|app| {
                session
                    .view()
                    .read(app)
                    .panel_detach_prompt_button_center(true)
            })
            .ok_or("P25p2 强制分离确认按钮坐标缺失")?;
        let launcher = session.window().ok_or("P25p2 强制分离确认前窗口丢失")?;
        click_at(cx, launcher, confirm_x, confirm_y)?;
        let wait_failure = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let failed = cx.update(|app| {
                let view = view.read(app);
                view.panel_detach_prompt().is_none()
                    && view
                        .controller()
                        .launch_error()
                        .is_some_and(|error| error.reason.contains("强制独立打开失败"))
            });
            if failed
                && session.active_panel_entity().is_some()
                && session.detached_panel_entity().is_none()
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await;
        let restore_result = fs::rename(&backup_path, &entry_path)
            .map_err(|error| format!("恢复入口文件失败：{error}"));
        restore_result?;
        wait_failure?;
        pump(cx, session, 4).await?;
        let active_host = session
            .active_panel_entity()
            .ok_or("P25p2 强制分离失败后原面板被关闭")?;
        let (same_instance, same_app, still_open) = cx.update(|app| {
            let host = active_host.read(app);
            (
                host.instance_id() == Some(old_instance.as_str()),
                host.app_entity().map(|app_entity| app_entity.entity_id()) == old_app_entity,
                host.is_open(),
            )
        });
        let input = read_panel_input(cx, session, false)?;
        let error_card = cx.update(|app| {
            session
                .view()
                .read(app)
                .controller()
                .launch_error()
                .is_some_and(|error| error.reason.contains("强制独立打开失败"))
        });
        let no_new_detached = session
            .with_detached_panel_window(cx, |_window, _app| ())
            .is_none();
        record(
            checks,
            "panel_force_detach_failure_preserves_original_panel_and_input",
            same_instance
                && same_app
                && still_open
                && input
                    .as_deref()
                    .is_some_and(|text| text.contains("强制分离保留输入"))
                && error_card
                && no_new_detached,
            format!(
                "same_instance={same_instance} same_app={same_app} still_open={still_open} input={input:?} error_card={error_card} no_new_detached={no_new_detached}"
            ),
        );
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.clear_launch_error(cx));
        });
        let launcher = session
            .window()
            .ok_or("P25p2 强制分离失败后启动器窗口丢失")?;
        click_at(cx, launcher, 24.0, 24.0)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.active_panel_entity().is_none()
        })
        .await?;
        pump(cx, session, 4).await?;
        set_query(cx, session, "").await?;
        Ok(())
    }

    /// P25p2 第 3 项：授予运行时权限保留嵌入面板与显式资源，真实撤权才关闭并回收。
    async fn run_p25p_permission_grant_keeps_panel(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        runba_exe: &Path,
        profile: &str,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        let engine = session
            .live_plugins()
            .and_then(|live| live.engine())
            .ok_or("P25p2 授权/撤权验收缺少插件引擎")?;
        let service = session
            .live_plugins()
            .and_then(|live| live.settings_service())
            .ok_or("P25p2 授权/撤权验收缺少设置服务")?;
        let handle_path =
            std::env::temp_dir().join(format!("runba-p17-p25p2-handle-{}.txt", std::process::id()));
        fs::write(&handle_path, b"p25p2-explicit-handle")
            .map_err(|error| format!("写入显式资源临时文件失败：{error}"))?;
        let outcome: Result<(), String> = async {
            let context = LauncherContext::from_paths(std::slice::from_ref(&handle_path));
            let view = session.view().clone();
            cx.update(|app| {
                view.update(app, |view, cx| {
                    if let Some(context) = context {
                        view.set_context(context, cx);
                    }
                });
            });
            wait_for(cx, session, Duration::from_secs(10), |cx, session| {
                let view = session.view().clone();
                let matched = cx.update(|app| {
                    view.read(app)
                        .controller()
                        .data()
                        .context_matches
                        .iter()
                        .any(|item| item.id == PANEL_COMMAND)
                });
                if matched { Ok(Some(())) } else { Ok(None) }
            })
            .await?;
            pump(cx, session, 2).await?;
            let launcher = session.window().ok_or("P25p2 授权验收前启动器窗口未打开")?;
            dispatch_key(cx, launcher, "enter", None, false, false, false)?;
            wait_until(cx, session, Duration::from_secs(10), |session| {
                session.active_panel_entity().is_some()
            })
            .await?;
            wait_for(cx, session, Duration::from_secs(10), |cx, session| {
                let Some(panel) = session.active_panel_entity() else {
                    return Ok(None);
                };
                if cx.update(|app| panel.read(app).is_open()) {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            })
            .await?;
            pump(cx, session, 4).await?;
            let panel = session
                .active_panel_entity()
                .ok_or("P25p2 授权验收面板打开后缺失")?;
            let old_instance = cx
                .update(|app| panel.read(app).instance_id().map(str::to_owned))
                .unwrap_or_default();
            let old_app_entity = cx.update(|app| {
                panel
                    .read(app)
                    .app_entity()
                    .map(|app_entity| app_entity.entity_id())
            });
            send_panel_event(cx, session, false, "p13.focus-input", serde_json::json!({}))?;
            send_panel_event(
                cx,
                session,
                false,
                "p13.set-draft",
                serde_json::json!({"text": "P25p4授权保留输入"}),
            )?;
            wait_for(
                cx,
                session,
                Duration::from_secs(10),
                |cx, session| match read_panel_input(cx, session, false)? {
                    Some(text) if text.contains("P25p4授权保留输入") => Ok(Some(text)),
                    _ => Ok(None),
                },
            )
            .await?;
            let call_logs = || -> Vec<String> {
                engine
                    .nsh_runtime()
                    .logs()
                    .into_iter()
                    .filter_map(|entry| {
                        entry
                            .message
                            .strip_prefix("p25p4.calls:")
                            .map(str::to_owned)
                    })
                    .collect()
            };
            let before_calls = call_logs().len();
            send_panel_event(cx, session, false, "p25p4.calls", serde_json::json!({}))?;
            wait_for(cx, session, Duration::from_secs(10), |_cx, _session| {
                if call_logs().len() > before_calls {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            })
            .await?;
            let pre_grant_call = call_logs().last().cloned().unwrap_or_default();
            let pre_grant_denied = pre_grant_call.contains("\"clip\":\"permission-denied\"")
                && pre_grant_call.contains("\"file\":\"permission-denied\"");
            let resources_after_open = session
                .live_plugins()
                .map(|live| live.explicit_resource_count())
                .unwrap_or(0);
            let before_grant = engine
                .manager()
                .authorization(NSH_ID)
                .is_ok_and(|snapshot| {
                    snapshot.effective
                        && !snapshot.has_permission("clipboard.read")
                        && !snapshot.has_permission("files.open")
                });
            let clipboard_grant_ok = service.grant_permission(NSH_ID, "clipboard.read").is_ok();
            let files_grant_ok = service.grant_permission(NSH_ID, "files.open").is_ok();
            let grant_ok = clipboard_grant_ok && files_grant_ok;
            pump(cx, session, 4).await?;
            let panel = session
                .active_panel_entity()
                .ok_or("P25p2 grant 后面板被关闭")?;
            let (panel_kept, same_instance, same_app) = cx.update(|app| {
                let host = panel.read(app);
                (
                    host.is_open(),
                    host.instance_id() == Some(old_instance.as_str()),
                    host.app_entity().map(|app_entity| app_entity.entity_id())
                        == old_app_entity,
                )
            });
            let resources_kept = session
                .live_plugins()
                .map(|live| live.explicit_resource_count())
                .unwrap_or(0);
            let granted = engine.manager().authorization(NSH_ID).is_ok_and(|snapshot| {
                snapshot.has_permission("clipboard.read") && snapshot.has_permission("files.open")
            });
            let after_grant_calls = call_logs().len();
            send_panel_event(cx, session, false, "p25p4.calls", serde_json::json!({}))?;
            wait_for(cx, session, Duration::from_secs(10), |_cx, _session| {
                if call_logs().len() > after_grant_calls {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            })
            .await?;
            let post_grant_call = call_logs().last().cloned().unwrap_or_default();
            let post_grant_call_ok = post_grant_call.contains("\"clip\":\"unsupported\"")
                && post_grant_call.contains("\"file\":\"ok\"")
                && !post_grant_call.contains("permission-denied")
                && !post_grant_call.contains("calls-error");
            let panel_after_call = session
                .active_panel_entity()
                .ok_or("P25p4 host.call 后存活面板丢失")?;
            let (still_same_instance, still_same_app, still_open) = cx.update(|app| {
                let host = panel_after_call.read(app);
                (
                    host.instance_id() == Some(old_instance.as_str()),
                    host.app_entity().map(|app_entity| app_entity.entity_id())
                        == old_app_entity,
                    host.is_open(),
                )
            });
            let input_after_grant = read_panel_input(cx, session, false)?;
            let input_kept = input_after_grant
                .as_deref()
                .is_some_and(|text| text.contains("P25p4授权保留输入"));
            send_panel_event(cx, session, false, "p25.hide", serde_json::json!({}))?;
            wait_until(cx, session, Duration::from_secs(10), |session| {
                session.window().is_none()
                    && !session.status().visible
                    && session.active_panel_entity().is_some()
            })
            .await?;
            pump(cx, session, 4).await?;
            let hidden_after_grant_action = session.window().is_none()
                && !session.status().visible
                && session.active_panel_entity().is_some();
            let show_toggle = client_while_pumping(
                cx,
                session,
                runba_exe,
                &["toggle", "--profile", profile],
            )
            .await?;
            if !show_toggle.status.success() {
                return Err(format!(
                    "P25p4 授权后切换显隐失败：{}",
                    String::from_utf8_lossy(&show_toggle.stderr)
                ));
            }
            wait_until(cx, session, Duration::from_secs(10), |session| {
                session.window().is_some() && session.status().visible
            })
            .await?;
            pump(cx, session, 4).await?;
            let revoke_ok = service.revoke_permission(NSH_ID, "clipboard.read").is_ok();
            wait_until(cx, session, Duration::from_secs(10), |session| {
                session.active_panel_entity().is_none()
                    && session.detached_panel_entity().is_none()
            })
            .await?;
            pump(cx, session, 4).await?;
            let resources_revoked = session
                .live_plugins()
                .map(|live| live.explicit_resource_count())
                .unwrap_or(0);
            let instance_released = engine
                .nsh_runtime()
                .instance_status(&old_instance)
                .is_none();
            record(
                checks,
                "grant_permission_keeps_panel_and_handles_revoke_closes",
                before_grant
                    && pre_grant_denied
                    && grant_ok
                    && panel_kept
                    && same_instance
                    && same_app
                    && resources_after_open > 0
                    && resources_kept == resources_after_open
                    && granted
                    && post_grant_call_ok
                    && still_same_instance
                    && still_same_app
                    && still_open
                    && input_kept
                    && hidden_after_grant_action
                    && revoke_ok
                    && resources_revoked == 0
                    && instance_released,
                format!(
                    "before_grant={before_grant} pre_call={pre_grant_call:?} grant_ok={grant_ok} panel_kept={panel_kept} same_instance={same_instance} same_app={same_app} resources_after_open={resources_after_open} resources_kept={resources_kept} granted={granted} post_call={post_grant_call:?} still_same={still_same_instance}/{still_same_app} still_open={still_open} input={input_after_grant:?} hidden_action={hidden_after_grant_action} revoke_ok={revoke_ok} resources_revoked={resources_revoked} instance_released={instance_released}"
                ),
            );
            let view = session.view().clone();
            cx.update(|app| {
                view.update(app, |view, cx| view.clear_context(cx));
            });
            pump(cx, session, 2).await?;
            set_query(cx, session, "").await?;
            Ok(())
        }
        .await;
        let _ = fs::remove_file(&handle_path);
        outcome
    }

    /// P25p 第 10 项：接通 NSH window.hide / window.detach 面板动作。
    async fn run_p25p_nsh_window_actions(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        runba_exe: &Path,
        profile: &str,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        // 10. 接通 NSH window.hide / window.detach 面板动作。
        let panel = open_nsh_panel_from_search(cx, session).await?;
        let hidden_instance = cx
            .update(|app| panel.read(app).instance_id().map(str::to_owned))
            .unwrap_or_default();
        send_panel_event(cx, session, false, "p25.hide", serde_json::json!({}))?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.window().is_none()
                && !session.status().visible
                && session.active_panel_entity().is_some()
        })
        .await?;
        pump(cx, session, 3).await?;
        let hide_survived = cx.update(|app| {
            session.active_panel_entity().is_some_and(|panel| {
                panel.read(app).instance_id() == Some(hidden_instance.as_str())
            })
        });
        let show_hidden =
            client_while_pumping(cx, session, runba_exe, &["toggle", "--profile", profile]).await?;
        if !show_hidden.status.success() {
            return Err(format!(
                "NSH hide 后 toggle 重显失败：{}",
                String::from_utf8_lossy(&show_hidden.stderr)
            ));
        }
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.window().is_some() && session.status().visible
        })
        .await?;
        pump(cx, session, 4).await?;
        send_panel_event(cx, session, false, "p25.detach", serde_json::json!({}))?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.detached_panel_entity().is_some() && session.active_panel_entity().is_none()
        })
        .await?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            if detached_panel_viewport(cx, session).is_some() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 6).await?;
        let detached_host = session
            .detached_panel_entity()
            .ok_or("NSH detach 后面板缺失")?;
        let detach_same_instance = cx
            .update(|app| detached_host.read(app).instance_id() == Some(hidden_instance.as_str()));
        let viewport = detached_panel_viewport(cx, session).unwrap_or((0.0, 0.0));
        click_detached_at(cx, session, viewport.0 - 27.0, 24.0)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.detached_panel_entity().is_none()
        })
        .await?;
        pump(cx, session, 4).await?;
        record(
            checks,
            "nsh_window_hide_and_detach_actions_wired",
            hide_survived && detach_same_instance,
            format!("hide_survived={hide_survived} detach_same_instance={detach_same_instance}"),
        );
        set_query(cx, session, "").await?;

        Ok(())
    }

    /// P25p 第 10b 项：撤权停止独立面板实例并完整回收，随后恢复授权供后续验收。
    async fn run_p25p_revoke_cleanup(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        let engine = session
            .live_plugins()
            .and_then(|live| live.engine())
            .ok_or("P25p 撤权验收缺少插件引擎")?;
        let panel = open_nsh_panel_from_search(cx, session).await?;
        let old_instance = cx
            .update(|app| panel.read(app).instance_id().map(str::to_owned))
            .unwrap_or_default();
        let launcher = session.window().ok_or("撤权前启动器窗口未打开")?;
        let width = launcher_logical_width(cx, session);
        click_at(cx, launcher, panel_topbar_button_x(width, 2), 24.0)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.detached_panel_entity().is_some() && session.active_panel_entity().is_none()
        })
        .await?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            if detached_panel_viewport(cx, session).is_some() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 6).await?;
        let detached_ready = session.detached_panel_entity().is_some_and(|host| {
            cx.update(|app| host.read(app).instance_id() == Some(old_instance.as_str()))
        });
        let service = session
            .live_plugins()
            .and_then(|live| live.settings_service())
            .ok_or("P25p 撤权验收缺少设置服务")?;
        let revoke_ok = service.revoke_permission(NSH_ID, "window").is_ok();
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.detached_panel_entity().is_none() && session.active_panel_entity().is_none()
        })
        .await?;
        pump(cx, session, 4).await?;
        let released = engine
            .nsh_runtime()
            .instance_status(&old_instance)
            .is_none();
        let grant_ok = service.grant_permission(NSH_ID, "window").is_ok();
        pump(cx, session, 4).await?;
        record(
            checks,
            "panel_permission_revoke_stops_detached_instance_and_reclaims",
            detached_ready && revoke_ok && released && grant_ok,
            format!(
                "detached_ready={detached_ready} revoke_ok={revoke_ok} released={released} grant_ok={grant_ok}"
            ),
        );
        set_query(cx, session, "").await?;
        Ok(())
    }

    /// P25p 第 11 项：内存剪贴板粘贴回调出现，隐藏窗口后迟到回调销毁。
    async fn run_p25p_paste_callback(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        runba_exe: &Path,
        profile: &str,
        paste_clipboard: &MockPasteClipboard,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        // 11. 粘贴回调出现与销毁：内存剪贴板进入上下文；隐藏窗口后迟到回调被清空。
        paste_clipboard.set_text("p17-paste-visible");
        let launcher = session.window().ok_or("粘贴验收前启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", Some("v"), true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let applied = cx.update(|app| {
                let view = view.read(app);
                view.controller()
                    .context()
                    .is_some_and(|context| context.input == "p17-paste-visible")
                    && !view.controller().paste_pending()
            });
            if applied { Ok(Some(())) } else { Ok(None) }
        })
        .await?;
        let paste_appeared = cx.update(|app| {
            session
                .view()
                .read(app)
                .controller()
                .context()
                .is_some_and(|context| context.input == "p17-paste-visible")
        }) && paste_clipboard.reads() == 1;
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.clear_context(cx));
        });
        pump(cx, session, 2).await?;
        paste_clipboard.set_text("p17-paste-late");
        let gate = paste_clipboard.block_next_read();
        let launcher = session.window().ok_or("迟到粘贴前启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", Some("v"), true, false, false)?;
        wait_until(cx, session, Duration::from_secs(10), |_session| {
            gate.has_entered()
        })
        .await?;
        let hide_paste =
            client_while_pumping(cx, session, runba_exe, &["toggle", "--profile", profile]).await?;
        if !hide_paste.status.success() {
            return Err(format!(
                "迟到粘贴隐藏窗口失败：{}",
                String::from_utf8_lossy(&hide_paste.stderr)
            ));
        }
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.window().is_none() && !session.status().visible
        })
        .await?;
        gate.release();
        pump(cx, session, 8).await?;
        let late_cleared = pending_host_ui_count() == 0
            && cx.update(|app| {
                let view = session.view().read(app);
                view.controller().context().is_none() && !view.controller().paste_pending()
            });
        let show_after_paste =
            client_while_pumping(cx, session, runba_exe, &["toggle", "--profile", profile]).await?;
        if !show_after_paste.status.success() {
            return Err(format!(
                "迟到粘贴后 toggle 重显失败：{}",
                String::from_utf8_lossy(&show_after_paste.stderr)
            ));
        }
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.window().is_some() && session.status().visible
        })
        .await?;
        pump(cx, session, 4).await?;
        let late_still_absent = cx.update(|app| {
            let view = session.view().read(app);
            view.controller().context().is_none() && !view.controller().paste_pending()
        });
        record(
            checks,
            "paste_callback_appears_and_late_result_is_destroyed_on_hide",
            paste_appeared && late_cleared && late_still_absent,
            format!(
                "paste_appeared={paste_appeared} reads={} late_cleared={late_cleared} late_still_absent={late_still_absent}",
                paste_clipboard.reads()
            ),
        );

        Ok(())
    }

    /// P25p 第 12 项：面板错误页诊断、重新加载、重试、禁用与实例回收。
    async fn run_p25p_panel_error_actions(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        checks: &mut Vec<Check>,
    ) -> Result<Option<String>, String> {
        let engine = session
            .live_plugins()
            .and_then(|live| live.engine())
            .ok_or("P25p 面板验收缺少插件引擎")?;
        // 12. 面板失败页：诊断、重新加载、重试与禁用可用并完整回收实例。
        let panel = open_nsh_panel_from_search(cx, session).await?;
        let first_instance = cx
            .update(|app| panel.read(app).instance_id().map(str::to_owned))
            .unwrap_or_default();
        send_panel_event(cx, session, false, "p13.throw", serde_json::json!({}))?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let Some(panel) = session.active_panel_entity() else {
                return Ok(None);
            };
            let failed = cx.update(|app| panel.read(app).error().is_some());
            if failed { Ok(Some(())) } else { Ok(None) }
        })
        .await?;
        pump(cx, session, 4).await?;
        let launcher = session.window().ok_or("错误页操作前启动器窗口未打开")?;
        let (diag_x, diag_y) = panel_error_action_center(2);
        click_at(cx, launcher, diag_x, diag_y)?;
        wait_for(cx, session, Duration::from_secs(5), |cx, session| {
            let Some(panel) = session.active_panel_entity() else {
                return Ok(None);
            };
            if cx.update(|app| panel.read(app).diagnostics_visible()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let diagnostics_lines = cx
            .update(|app| {
                session
                    .active_panel_entity()
                    .map(|panel| panel.read(app).diagnostics_lines())
            })
            .unwrap_or_default();
        let diagnostics_ok = diagnostics_lines.iter().any(|line| line.contains(NSH_ID))
            && diagnostics_lines
                .iter()
                .any(|line| line.contains("Failures:"));
        let (reload_x, reload_y) = panel_error_action_center(1);
        click_at(cx, launcher, reload_x, reload_y)?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let Some(panel) = session.active_panel_entity() else {
                return Ok(None);
            };
            if cx.update(|app| panel.read(app).is_open()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 4).await?;
        let second_instance = cx
            .update(|app| {
                session
                    .active_panel_entity()
                    .and_then(|panel| panel.read(app).instance_id().map(str::to_owned))
            })
            .unwrap_or_default();
        send_panel_event(cx, session, false, "p13.throw", serde_json::json!({}))?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let Some(panel) = session.active_panel_entity() else {
                return Ok(None);
            };
            if cx.update(|app| panel.read(app).error().is_some()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 4).await?;
        let launcher = session.window().ok_or("重试前启动器窗口未打开")?;
        let (retry_x, retry_y) = panel_error_action_center(0);
        click_at(cx, launcher, retry_x, retry_y)?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let Some(panel) = session.active_panel_entity() else {
                return Ok(None);
            };
            if cx.update(|app| panel.read(app).is_open()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 4).await?;
        let third_instance = cx
            .update(|app| {
                session
                    .active_panel_entity()
                    .and_then(|panel| panel.read(app).instance_id().map(str::to_owned))
            })
            .unwrap_or_default();
        send_panel_event(cx, session, false, "p13.throw", serde_json::json!({}))?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let Some(panel) = session.active_panel_entity() else {
                return Ok(None);
            };
            if cx.update(|app| panel.read(app).error().is_some()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 4).await?;
        let launcher = session.window().ok_or("禁用前启动器窗口未打开")?;
        // P25j3：真正禁用插件后必须回收包含该插件的祖先链，同时保留无关插件的链。
        let revoke_chain_id = "p25p3-disable-ancestor-chain";
        let keep_chain_id = "p25p3-disable-unrelated-chain";
        let revoke_bound = session.bind_instance_chain_for_testing(
            revoke_chain_id,
            vec![
                NSH_ID.to_owned(),
                "dev.runba.p17.disable-dependent".to_owned(),
            ],
        );
        let keep_bound = session.bind_instance_chain_for_testing(
            keep_chain_id,
            vec![
                "dev.runba.p17.unrelated-a".to_owned(),
                "dev.runba.p17.unrelated-b".to_owned(),
            ],
        );
        let (disable_x, disable_y) = panel_error_action_center(3);
        click_at(cx, launcher, disable_x, disable_y)?;
        wait_until(cx, session, Duration::from_secs(15), |session| {
            session.active_panel_entity().is_none()
                && !session.catalog().contains_key(PANEL_COMMAND)
        })
        .await?;
        pump(cx, session, 6).await?;
        let disabled_state = engine
            .manager()
            .get_plugin(NSH_ID)
            .is_ok_and(|details| details.summary.state == PluginState::Disabled);
        let disable_chain_revoked = session
            .instance_chain_for_testing(revoke_chain_id)
            .is_none();
        let unrelated_chain_kept = session.instance_chain_for_testing(keep_chain_id).is_some();
        let unrelated_chain_released = session.release_instance_chain_for_testing(keep_chain_id);
        record(
            checks,
            "plugin_disable_revokes_containing_chains_and_preserves_unrelated",
            revoke_bound
                && keep_bound
                && disable_chain_revoked
                && unrelated_chain_kept
                && unrelated_chain_released,
            format!(
                "revoke_bound={revoke_bound} keep_bound={keep_bound} revoked={disable_chain_revoked} unrelated_kept={unrelated_chain_kept} released={unrelated_chain_released}"
            ),
        );
        let stale_before = engine.nsh_runtime().stale_rejections();
        let _ = engine
            .nsh_runtime()
            .dispatch_host_call(&first_instance, serde_json::json!({}));
        let stale_rejected = engine.nsh_runtime().stale_rejections() > stale_before;
        let instances_released = [
            first_instance.as_str(),
            second_instance.as_str(),
            third_instance.as_str(),
        ]
        .iter()
        .all(|id| engine.nsh_runtime().instance_status(id).is_none());
        record(
            checks,
            "panel_error_actions_retry_reload_diagnostics_disable_and_reclaim",
            diagnostics_ok
                && first_instance != second_instance
                && second_instance != third_instance
                && disabled_state
                && stale_rejected
                && instances_released,
            format!(
                "diagnostics={diagnostics_ok} instances={first_instance:?}/{second_instance:?}/{third_instance:?} disabled={disabled_state} stale_rejected={stale_rejected} released={instances_released} diag_lines={}",
                diagnostics_lines.len()
            ),
        );
        // 重新启用插件并留下一个独立窗口面板，供退出流程验证关闭与实例回收。
        let mut shutdown_instance = None;
        let reenabled = session
            .live_plugins()
            .and_then(|live| live.center_backend())
            .is_some_and(|center| center.enable_plugin(NSH_ID).is_ok());
        if reenabled {
            session.refresh_plugin_commands();
            pump(cx, session, 4).await?;
            if session.catalog().contains_key(PANEL_COMMAND) {
                let panel = open_nsh_panel_from_search(cx, session).await?;
                let instance_id = cx
                    .update(|app| panel.read(app).instance_id().map(str::to_owned))
                    .unwrap_or_default();
                let launcher = session.window().ok_or("退出回收前启动器窗口未打开")?;
                let width = launcher_logical_width(cx, session);
                click_at(cx, launcher, panel_topbar_button_x(width, 2), 24.0)?;
                wait_until(cx, session, Duration::from_secs(10), |session| {
                    session.detached_panel_entity().is_some()
                        && session.active_panel_entity().is_none()
                })
                .await?;
                wait_for(cx, session, Duration::from_secs(10), |cx, session| {
                    if detached_panel_viewport(cx, session).is_some() {
                        Ok(Some(()))
                    } else {
                        Ok(None)
                    }
                })
                .await?;
                pump(cx, session, 6).await?;
                shutdown_instance = Some(instance_id);
            }
        }
        record(
            checks,
            "plugin_reenabled_and_detached_panel_opened_for_exit_cleanup",
            reenabled && shutdown_instance.is_some(),
            format!(
                "reenabled={reenabled} detached_open={}",
                shutdown_instance.is_some()
            ),
        );
        Ok(shutdown_instance)
    }

    /// 私有桌面的全局热键仍可能与试用版冲突，改键与重启回读使用同一专用验收键。
    /// 即时预览和执行共用插件命令，只核对回车新增的历史，避免旧记录掩盖输入正文泄露。
    pub async fn run_in_process(
        cx: &mut AsyncApp,
        root: &Path,
        runba_exe: &Path,
    ) -> Result<Vec<Check>, String> {
        let mut checks = Vec::new();
        let script_v1 = write_runba_package(
            root,
            "p17-script-v1.runba",
            &serde_json::json!({
                "schemaVersion": 1,
                "id": SCRIPT_ID,
                "name": "P17 脚本计数",
                "version": "1.0.0",
                "description": "P17 真实即时脚本与存储夹具",
                "author": "Runba Test",
                "license": "MIT",
                "apiVersion": 1,
                "minHostVersion": "1.0.0",
                "platforms": ["windows", "macos", "linux"],
                "runtime": "script",
                "entry": "dist/main.js",
                "commands": [{
                    "id": "count",
                    "title": "P17 计数",
                    "keywords": ["p17count", "count"],
                    "accepts": ["text", "number"],
                    "mode": "instant",
                    "permissions": ["storage"]
                }],
                "permissions": ["storage"]
            }),
            &[(
                "dist/main.js",
                br#"globalThis.runbaMain = async function (request) {
  var text = String(request.context && request.context.text ? request.context.text : "");
  if (text === "boom") { throw new Error("p17 boom"); }
  var prev = await globalThis.runbaHost.call("storage.get", { key: "last" });
  await globalThis.runbaHost.call("storage.set", { key: "last", value: text });
  return { kind: "text", text: "P17:" + text + ":" + String(prev && prev.value ? prev.value : "-") };
};"#,
            )],
        )?;
        let script_v2 = write_runba_package(
            root,
            "p17-script-v2.runba",
            &serde_json::json!({
                "schemaVersion": 1,
                "id": SCRIPT_ID,
                "name": "P17 脚本计数",
                "version": "2.0.0",
                "description": "P17 升级验证版本",
                "author": "Runba Test",
                "license": "MIT",
                "apiVersion": 1,
                "minHostVersion": "1.0.0",
                "platforms": ["windows", "macos", "linux"],
                "runtime": "script",
                "entry": "dist/main.js",
                "commands": [{
                    "id": "count",
                    "title": "P17 计数",
                    "keywords": ["p17count", "count"],
                    "accepts": ["text", "number"],
                    "mode": "instant",
                    "permissions": ["storage"]
                }],
                "permissions": ["storage"]
            }),
            &[(
                "dist/main.js",
                br#"globalThis.runbaMain = async function (request) {
  var text = String(request.context && request.context.text ? request.context.text : "");
  return { kind: "text", text: "V2:" + text };
};"#,
            )],
        )?;
        let script_bad = write_runba_package(
            root,
            "p17-script-v3-bad.runba",
            &serde_json::json!({
                "schemaVersion": 1,
                "id": SCRIPT_ID,
                "name": "P17 脚本计数",
                "version": "3.0.0",
                "description": "P17 坏包回滚验证",
                "author": "Runba Test",
                "license": "MIT",
                "apiVersion": 1,
                "minHostVersion": "1.0.0",
                "platforms": ["windows", "macos", "linux"],
                "runtime": "script",
                "entry": "dist/main.js",
                "commands": [{
                    "id": "count",
                    "title": "P17 计数",
                    "keywords": ["p17count", "count"],
                    "accepts": ["text", "number"],
                    "mode": "instant",
                    "permissions": ["storage"]
                }],
                "permissions": ["storage"]
            }),
            &[("dist/main.js", b"globalThis.runbaMain = function ( {")],
        )?;
        let nsh_source_base = include_str!("../../nsh-runtime/fixtures/p13-plugin/dist/main.js");
        // 验收夹具补充 NSH window.hide/window.detach 事件入口；只调用现有受控
        // HostCall，不新增协议或绕过 window 权限校验。
        let nsh_source = nsh_source_base.replace(
            "report(\"ready\");",
            r#"host.on("p25.hide", async () => {
  try { await callHost("window.hide", {}); await report("p25.hide.ok"); }
  catch (error) { await report("p25.hide.error:" + describe(error).code); }
});
host.on("p25.detach", async () => {
  try { await callHost("window.detach", {}); await report("p25.detach.ok"); }
  catch (error) { await report("p25.detach.error:" + describe(error).code); }
});
host.on("p25p4.calls", async () => {
  try {
    const stored = await callHost("storage.get", { key: "draft" });
    if (!stored || stored.status !== "ok") {
      await report("p25p4.calls-error:" + String(stored?.error?.code ?? "storage"));
      return;
    }
    const clipped = await callHost("clipboard.readText", {});
    const clip = clipped && clipped.status === "error"
      ? String(clipped.error?.code ?? "error")
      : "ok";
    const fileHandle = params.context && params.context.handle && params.context.handle.id;
    let file = "none";
    if (fileHandle) {
      const read = await callHost("files.readText", { handleId: fileHandle, maxBytes: 4096 });
      if (read && read.status === "ok") {
        file = read.result && read.result.text === "p25p2-explicit-handle" ? "ok" : "mismatch";
      } else {
        file = String(read && read.error && read.error.code || "error");
      }
    }
    await report("p25p4.calls:" + JSON.stringify({ clip, file }));
  } catch (error) {
    await report("p25p4.calls-error:" + describe(error).code);
  }
});
report("ready");"#,
        );
        let nsh_package = write_runba_package(
            root,
            "p17-panel.runba",
            &serde_json::json!({
                "schemaVersion": 1,
                "id": NSH_ID,
                "name": "P17 面板",
                "version": "1.0.0",
                "description": "P17 真实 TSX 编译 NSH 面板",
                "author": "Runba Test",
                "license": "MIT",
                "apiVersion": 1,
                "minHostVersion": "1.0.0",
                "platforms": ["windows", "macos", "linux"],
                "runtime": "nsh",
                "entry": "dist/main.js",
                "commands": [
                    {
                        "id": "panel",
                        "title": "P17 面板",
                        "keywords": ["p17panel", "panel"],
                        "accepts": ["empty", "text", "json", "file"],
                        "mode": "view",
                        "permissions": ["storage", "window", "clipboard.read", "files.open"]
                    },
                    {
                        "id": "note",
                        "title": "P17 文本面板",
                        "keywords": ["p17note"],
                        "accepts": ["text"],
                        "mode": "view",
                        "permissions": ["storage", "window"]
                    }
                ],
                "permissions": ["storage", "window", "clipboard.read", "files.open"]
            }),
            &[("dist/main.js", nsh_source.as_bytes())],
        )?;

        let paths = StoragePaths::under_root(StorageEnvironment::Test, root)
            .map_err(|error| format!("构造隔离存储路径失败：{error}"))?;
        let apps = root.join("apps");
        fs::create_dir_all(&apps).map_err(|error| format!("创建隔离应用目录失败：{error}"))?;
        let profile = format!("p17-gui-{}", std::process::id());
        let shortcut = "Ctrl+Alt+Shift+F11";
        const REBOUND_SHORTCUT: &str = "Ctrl+Alt+Shift+F7";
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
            index_config: IndexConfig::only_directories([apps]),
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
        let engine = live.engine().ok_or("PluginHostEngine 未打开")?;
        let paste_clipboard = Arc::new(MockPasteClipboard::new());
        live.set_host_clipboard_for_testing(paste_clipboard.clone());
        record(
            &mut checks,
            "default_composition_single_host_engine",
            live.center_backend().is_some()
                && live.settings_service().is_some()
                && live.initial_settings().is_some()
                && paths.data_dir().join(".runba-plugin-host.lock").is_file()
                && session.catalog().is_empty(),
            format!(
                "engine_root={} lock={} initial_settings={} catalog={}",
                engine.root().display(),
                engine.lock_path().is_file(),
                live.initial_settings().is_some(),
                session.catalog().len()
            ),
        );

        // 1. 通过真实品牌菜单打开插件中心，导入脚本包并确认权限，验证命令刷新。
        let center = open_center_via_menu(cx, &mut session).await?;
        record(
            &mut checks,
            "plugin_center_window_reachable",
            session.plugin_center_window().is_some() && session.window().is_none(),
            format!(
                "center_open={} launcher_visible={}",
                session.plugin_center_window().is_some(),
                session.status().visible
            ),
        );
        let permissions =
            import_in_center(cx, &mut session, center, script_v1.clone(), SCRIPT_ID).await?;
        record(
            &mut checks,
            "local_import_permission_preflight",
            permissions.iter().any(|permission| permission == "storage") && permissions.len() == 1,
            format!("permissions={permissions:?}"),
        );
        confirm_in_center(cx, &mut session, center).await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, _session| {
            let summary = center_summary(cx, center)?;
            if summary.3.as_deref() == Some("dev.runba.p17.script@1.0.0:active") {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session.catalog().contains_key(SCRIPT_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "install_refreshes_plugin_commands",
            session.catalog().contains_key(SCRIPT_COMMAND)
                && engine
                    .manager()
                    .active_commands()
                    .iter()
                    .any(|command| command.plugin_id == SCRIPT_ID),
            format!(
                "catalog_keys={:?}",
                session.catalog().keys().cloned().collect::<Vec<_>>()
            ),
        );

        // 立即使用：关闭中心并回到启动器预填命令查询。
        activate_use_plugin(cx, &mut session, center, SCRIPT_ID).await?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.plugin_center_window().is_none()
                && session.window().is_some()
                && session.status().visible
        })
        .await?;
        pump(cx, &mut session, 4).await?;
        let (prefill_query, _) = launcher_query_selected(cx, &session);
        wait_named_command(cx, &mut session, &prefill_query, SCRIPT_COMMAND).await?;
        record(
            &mut checks,
            "center_install_then_use_plugin_immediate",
            prefill_query == "p17count"
                && session.current_search().is_some_and(|search| {
                    search
                        .results
                        .iter()
                        .any(|hit| hit.item.id == SCRIPT_COMMAND)
                }),
            format!("query={prefill_query:?}"),
        );
        set_query(cx, &mut session, "").await?;
        // 即时调用仅处理清单声明的结构化输入，数字夹具同时保留显式文本执行覆盖。
        set_query(cx, &mut session, "123").await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session
                .current_search()
                .is_some_and(|search| search.query == "123" && search.instant.is_some())
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let instant_v1 = session
            .current_search()
            .and_then(|search| search.instant.clone())
            .ok_or("脚本即时结果缺失")?;
        let storage_path = paths
            .plugin_data_dir()
            .join(SCRIPT_ID)
            .join("data")
            .join("runtime-host")
            .join("storage.json");
        let stored = fs::read_to_string(&storage_path).unwrap_or_default();
        record(
            &mut checks,
            "real_script_instant_uses_shared_host_services",
            instant_v1.result.contains("P17:123")
                && stored.contains("123")
                && instant_v1.expression == "123",
            format!(
                "instant={:?} storage_exists={} stored_contains_query={}",
                instant_v1.result,
                storage_path.is_file(),
                stored.contains("123")
            ),
        );
        // 回车执行即时结果：真实脚本重新执行、记录历史并隐藏窗口。
        let history_before_enter = session.state().history.len();
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.window().is_none()
                && !session.status().visible
                && session
                    .state()
                    .recent_ids
                    .iter()
                    .any(|id| id == SCRIPT_COMMAND)
        })
        .await?;
        let state = session.state();
        let hidden = session.window().is_none() && !session.status().visible;
        let recent = state.recent_ids.first().map(String::as_str);
        let command = state.history.last().map(|event| event.id.as_str());
        let query_absent = state
            .history
            .last()
            .is_some_and(|event| event.query.is_none());
        record(
            &mut checks,
            "instant_enter_records_history_and_hides",
            hidden
                && recent == Some(SCRIPT_COMMAND)
                && state.history.len() == history_before_enter + 1
                && command == Some(SCRIPT_COMMAND)
                && query_absent,
            format!(
                "hidden={hidden} recent={recent:?} history_len={history_before_enter}->{} command={command:?} query_absent={query_absent}",
                state.history.len()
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
        pump(cx, &mut session, 4).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        let (restored_query, _) = launcher_query_selected(cx, &session);
        let selection = cx.update(|app| session.view().read(app).controller().text_selection());
        let (focused, _) = launcher_focus_state(cx, &session)?;
        dispatch_key(cx, launcher, "x", Some("x"), false, false, false)?;
        pump(cx, &mut session, 2).await?;
        let (after_reopen_query, _) = launcher_query_selected(cx, &session);
        record(
            &mut checks,
            "reopen_restores_query_history_and_focus",
            restored_query == "123"
                && selection == (0..restored_query.len())
                && focused
                && after_reopen_query == "x",
            format!(
                "selection={selection:?} focused={focused} query_after_type={after_reopen_query:?}"
            ),
        );
        set_query(cx, &mut session, "").await?;

        // 2. 显式上下文只在选中执行时交给插件；失败显示可恢复错误卡且不隐藏窗口。
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.set_context(LauncherContext::from_text("boom"), cx);
            });
        });
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session.catalog().contains_key(SCRIPT_COMMAND) {
                let view = session.view().clone();
                let matches = _cx.update(|app| {
                    let view = view.read(app);
                    view.controller().data().context_matches.clone()
                });
                if matches.iter().any(|item| item.id == SCRIPT_COMMAND) {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, &mut session, 2).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.current_error_item() == Some(SCRIPT_COMMAND)
        })
        .await?;
        let error_text = cx.update(|app| {
            session
                .view()
                .read(app)
                .controller()
                .launch_error()
                .map(|error| error.reason.clone())
                .unwrap_or_default()
        });
        record(
            &mut checks,
            "context_only_on_selected_and_script_failure_recoverable",
            session.window().is_some() && session.status().visible && !error_text.is_empty(),
            format!("error={error_text:?} visible={}", session.status().visible),
        );
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
                view.clear_launch_error(cx);
            });
        });
        pump(cx, &mut session, 2).await?;

        // 3. 升级 v2、坏包 v3 健康失败回滚旧版本且命令仍可执行。
        let center = open_center_via_menu(cx, &mut session).await?;
        import_in_center(cx, &mut session, center, script_v2.clone(), SCRIPT_ID).await?;
        confirm_in_center(cx, &mut session, center).await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, _session| {
            let summary = center_summary(cx, center)?;
            if summary.3.as_deref() == Some("dev.runba.p17.script@2.0.0:active") {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        import_in_center(cx, &mut session, center, script_bad.clone(), SCRIPT_ID).await?;
        confirm_in_center(cx, &mut session, center).await?;
        wait_idle_job(cx, &mut session).await?;
        pump(cx, &mut session, 6).await?;
        let rolled_back = engine
            .manager()
            .get_plugin(SCRIPT_ID)
            .map(|details| {
                details.summary.version == "2.0.0" && details.summary.state == PluginState::Active
            })
            .unwrap_or(false);
        let summary_after_bad = center_summary(cx, center)?;
        record(
            &mut checks,
            "upgrade_bad_package_rolls_back_old_version",
            rolled_back
                && session.catalog().contains_key(SCRIPT_COMMAND)
                && summary_after_bad.4.is_some(),
            format!(
                "rolled_back={rolled_back} installed={:?} notice={:?}",
                summary_after_bad.3, summary_after_bad.4
            ),
        );
        close_center_via_button(cx, &mut session, center).await?;
        set_query(cx, &mut session, "123").await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session
                .current_search()
                .and_then(|search| search.instant.as_ref())
                .is_some_and(|instant| instant.result.contains("V2:123"))
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "upgraded_script_version_executes",
            session
                .current_search()
                .and_then(|search| search.instant.as_ref())
                .is_some_and(|instant| instant.result.contains("V2:123")),
            format!(
                "instant={:?}",
                session
                    .current_search()
                    .and_then(|search| search.instant.as_ref())
                    .map(|instant| instant.result.clone())
            ),
        );
        set_query(cx, &mut session, "").await?;

        // 4. 设置窗口：主题/宽度/快捷键/别名保存并应用有真实反馈。
        let settings = open_settings_via_menu(cx, &mut session).await?;
        update_view(cx, settings, |view, _window, cx| {
            view.apply_theme(ThemeSetting::Light, cx);
        })
        .map_err(|error| format!("应用主题失败：{error}"))?;
        let (notice, _) = wait_settings_idle(cx, &mut session, settings).await?;
        pump(cx, &mut session, 4).await?;
        let launcher_theme = cx.update(|app| session.view().read(app).controller().theme());
        record(
            &mut checks,
            "settings_theme_applied_with_feedback",
            session.current_theme() == ThemeKind::Light
                && launcher_theme == ThemeKind::Light
                && notice.is_some(),
            format!(
                "runtime_theme={:?} launcher_theme={:?} notice={notice:?}",
                session.current_theme(),
                launcher_theme
            ),
        );
        update_view(cx, settings, |view, _window, cx| {
            view.apply_window_width(WindowWidth::Compact, cx);
        })
        .map_err(|error| format!("应用宽度失败：{error}"))?;
        let (_width_notice, _) = wait_settings_idle(cx, &mut session, settings).await?;
        pump(cx, &mut session, 4).await?;
        let layout_width = cx.update(|app| session.view().read(app).controller().width());
        update_view(cx, settings, |view, _window, cx| {
            view.set_global_shortcut(REBOUND_SHORTCUT, cx);
        })
        .map_err(|error| format!("应用快捷键失败：{error}"))?;
        let (_shortcut_notice, _) = wait_settings_idle(cx, &mut session, settings).await?;
        pump(cx, &mut session, 4).await?;
        let active_shortcut = session.status().shortcut.active.clone().unwrap_or_default();
        record(
            &mut checks,
            "settings_shortcut_rebound_platform",
            active_shortcut == REBOUND_SHORTCUT,
            format!("active_shortcut={active_shortcut:?}"),
        );
        update_view(cx, settings, |view, _window, cx| {
            view.select_command_tab(CommandTab::Alias, cx);
            view.set_field_text(FieldId::CustomName, SCRIPT_COMMAND, cx);
            view.set_field_text(FieldId::CustomKeyword, "p17alias", cx);
            view.add_custom_from_form(cx);
        })
        .map_err(|error| format!("保存别名失败：{error}"))?;
        let (alias_notice, _) = wait_settings_idle(cx, &mut session, settings).await?;
        // 隐私页“清除搜索历史”：清空最近与历史但保留别名与固定项。
        update_view(cx, settings, |view, _window, cx| {
            view.clear_search_history(cx);
        })
        .map_err(|error| format!("清除历史失败：{error}"))?;
        let (history_notice, _) = wait_settings_idle(cx, &mut session, settings).await?;
        pump(cx, &mut session, 4).await?;
        record(
            &mut checks,
            "settings_clear_history_updates_launcher_and_keeps_alias",
            history_notice.is_some()
                && session.state().recent_ids.is_empty()
                && session.state().history.is_empty()
                && session
                    .state()
                    .aliases
                    .get(SCRIPT_COMMAND)
                    .map(String::as_str)
                    == Some("p17alias"),
            format!(
                "notice={history_notice:?} recent={:?} history={} aliases={:?}",
                session.state().recent_ids,
                session.state().history.len(),
                session.state().aliases
            ),
        );
        // 关闭设置窗口（Esc 无活动字段时返回）。
        dispatch_key(cx, settings, "escape", None, false, false, false)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.settings_view_entity().is_none()
                && session.window().is_some()
                && session.status().visible
        })
        .await?;
        pump(cx, &mut session, 8).await?;
        let width = launcher_viewport(cx, &session)
            .map(|(width, _)| width)
            .unwrap_or_default();
        record(
            &mut checks,
            "settings_window_width_applied_to_real_window",
            (layout_width - 680.0).abs() < 0.5 && (width - 680.0).abs() < 2.0,
            format!("controller_width={layout_width} window_width={width}"),
        );
        set_query(cx, &mut session, "p17alias").await?;
        wait_named_command(cx, &mut session, "p17alias", SCRIPT_COMMAND).await?;
        record(
            &mut checks,
            "settings_alias_applied_to_live_search",
            alias_notice.is_some()
                && session
                    .state()
                    .aliases
                    .get(SCRIPT_COMMAND)
                    .map(String::as_str)
                    == Some("p17alias")
                && session.current_search().is_some_and(|search| {
                    search
                        .results
                        .iter()
                        .any(|hit| hit.item.id == SCRIPT_COMMAND)
                }),
            format!(
                "aliases={:?} notice={alias_notice:?}",
                session.state().aliases
            ),
        );
        set_query(cx, &mut session, "").await?;

        // 5. 插件中心禁用/启用/卸载即时刷新命令与最近/固定引用。
        let center = open_center_via_menu(cx, &mut session).await?;
        management_in_center(
            cx,
            &mut session,
            center,
            SCRIPT_ID,
            ManagementAction::Disable,
        )
        .await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if !session.catalog().contains_key(SCRIPT_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let disabled_refresh = engine
            .manager()
            .get_plugin(SCRIPT_ID)
            .is_ok_and(|details| details.summary.state == PluginState::Disabled)
            && !session.catalog().contains_key(SCRIPT_COMMAND);
        management_in_center(
            cx,
            &mut session,
            center,
            SCRIPT_ID,
            ManagementAction::Enable,
        )
        .await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if session.catalog().contains_key(SCRIPT_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let enabled_refresh = engine
            .manager()
            .get_plugin(SCRIPT_ID)
            .is_ok_and(|details| details.summary.state == PluginState::Active)
            && session.catalog().contains_key(SCRIPT_COMMAND);
        management_in_center(
            cx,
            &mut session,
            center,
            SCRIPT_ID,
            ManagementAction::Uninstall,
        )
        .await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            if !session.catalog().contains_key(SCRIPT_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let removed_recent = !session
            .state()
            .recent_ids
            .iter()
            .any(|id| id == SCRIPT_COMMAND);
        record(
            &mut checks,
            "disable_enable_uninstall_refresh_commands",
            disabled_refresh && enabled_refresh && removed_recent,
            format!(
                "disabled={disabled_refresh} enabled={enabled_refresh} uninstalled_recent_removed={removed_recent}"
            ),
        );
        close_center_via_button(cx, &mut session, center).await?;

        // 6. 启动器拖入 .runba：清除上下文并打开插件中心预检；安装后立即使用 NSH 面板。
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.drop_paths(std::slice::from_ref(&nsh_package), cx);
            });
        });
        wait_until(cx, &mut session, Duration::from_secs(15), |session| {
            session.plugin_center_window().is_some()
        })
        .await?;
        let center = session
            .plugin_center_window()
            .ok_or_else(|| "拖入包未打开插件中心".to_owned())?;
        let context_cleared =
            cx.update(|app| session.view().read(app).controller().context().is_none());
        record(
            &mut checks,
            "launcher_runba_drop_opens_center_without_context_leak",
            context_cleared && session.window().is_none(),
            format!("context_cleared={context_cleared}"),
        );
        wait_for(cx, &mut session, Duration::from_secs(15), |cx, _session| {
            let summary = center_summary(cx, center)?;
            if summary.2
                && read_view(cx, center, |view| {
                    Ok::<bool, String>(
                        view.state()
                            .confirmation
                            .as_ref()
                            .is_some_and(|confirm| confirm.report.manifest.id.as_str() == NSH_ID),
                    )
                })?
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        confirm_in_center(cx, &mut session, center).await?;
        wait_for(cx, &mut session, Duration::from_secs(15), |cx, _session| {
            let summary = center_summary(cx, center)?;
            if summary.3.as_deref() == Some("dev.runba.p17.panel@1.0.0:active") {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "nsh_package_installed_from_launcher_drop",
            session.catalog().contains_key(PANEL_COMMAND),
            format!(
                "catalog_has_panel={}",
                session.catalog().contains_key(PANEL_COMMAND)
            ),
        );
        activate_use_plugin(cx, &mut session, center, NSH_ID).await?;
        wait_until(cx, &mut session, Duration::from_secs(15), |session| {
            session.plugin_center_window().is_none()
                && session.window().is_some()
                && session.active_panel_entity().is_some()
        })
        .await?;
        pump(cx, &mut session, 8).await?;
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, session| {
            let Some(panel) = session.active_panel_entity() else {
                return Ok(None);
            };
            let is_open =
                cx.update(|app| panel.read(app).is_open() && panel.read(app).request().is_some());
            if is_open { Ok(Some(())) } else { Ok(None) }
        })
        .await?;
        wait_for(
            cx,
            &mut session,
            Duration::from_secs(10),
            |_cx, _session| {
                if engine
                    .nsh_runtime()
                    .logs()
                    .iter()
                    .any(|entry| entry.message.contains("ready"))
                {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            },
        )
        .await?;
        let panel_state = launcher_state(cx, &session);
        let panel_viewport = launcher_viewport(cx, &session).unwrap_or((0.0, 0.0));
        record(
            &mut checks,
            "center_use_plugin_opens_real_nsh_panel_in_launcher",
            panel_state.1
                && panel_state.2.as_deref() == Some("P17 面板")
                && panel_viewport.1 > panel_state.0 + 100.0
                && engine
                    .nsh_runtime()
                    .logs()
                    .iter()
                    .any(|entry| entry.message.contains("ready")),
            format!(
                "panel_active={} title={:?} layout_height={} viewport={:?} nsh_ready={}",
                panel_state.1,
                panel_state.2,
                panel_state.0,
                panel_viewport,
                engine
                    .nsh_runtime()
                    .logs()
                    .iter()
                    .any(|entry| entry.message.contains("ready"))
            ),
        );
        // 点击面板顶栏返回按钮，核对面板关闭、窗口高度恢复与历史记录。
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        click_at(cx, launcher, 24.0, 24.0)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.active_panel_entity().is_none()
        })
        .await?;
        wait_launcher_viewport_matches_layout(cx, &mut session).await?;
        pump(cx, &mut session, 2).await?;
        let after_back = launcher_state(cx, &session);
        let after_back_viewport = launcher_viewport(cx, &session).unwrap_or((0.0, 0.0));
        record(
            &mut checks,
            "nsh_panel_back_closes_and_restores_layout",
            !after_back.1
                && (after_back_viewport.1 - after_back.0).abs() < 2.0
                && session
                    .state()
                    .recent_ids
                    .iter()
                    .any(|id| id == PANEL_COMMAND),
            format!(
                "panel_active={} layout_height={} viewport={:?} recent={:?}",
                after_back.1,
                after_back.0,
                after_back_viewport,
                session.state().recent_ids
            ),
        );

        // 从启动器搜索打开 NSH 面板并保留查询/选中，返回后输入焦点恢复。
        set_query(cx, &mut session, "p17panel").await?;
        wait_named_command(cx, &mut session, "p17panel", PANEL_COMMAND).await?;
        pump(cx, &mut session, 2).await?;
        let (before_query, before_selected) = launcher_query_selected(cx, &session);
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.active_panel_entity().is_some()
        })
        .await?;
        pump(cx, &mut session, 6).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        click_at(cx, launcher, 24.0, 24.0)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.active_panel_entity().is_none()
        })
        .await?;
        pump(cx, &mut session, 6).await?;
        let (after_query, after_selected) = launcher_query_selected(cx, &session);
        // P23d 真实回归：在真实 NSH 面板覆盖失焦再激活/隐藏重显示时的焦点恢复；
        // 重显示后再验证输入、非组合 Esc 与返回后的查询/选中恢复，IME 组合 Esc
        // 在激活恢复后验证。折叠进同一检查项以保持 P17 报告的既有检查数量契约。
        let focus_logs_before = engine
            .nsh_runtime()
            .logs()
            .iter()
            .filter(|entry| entry.message.contains("input.focus"))
            .count();
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.active_panel_entity().is_some()
        })
        .await?;
        wait_for(
            cx,
            &mut session,
            Duration::from_secs(10),
            |_cx, _session| {
                let focused = engine
                    .nsh_runtime()
                    .logs()
                    .iter()
                    .filter(|entry| entry.message.contains("input.focus"))
                    .count()
                    > focus_logs_before;
                if focused { Ok(Some(())) } else { Ok(None) }
            },
        )
        .await?;
        pump(cx, &mut session, 4).await?;
        let panel = session
            .active_panel_entity()
            .ok_or("面板焦点回归前 NSH 面板未打开")?;
        let app_entity = cx
            .update(|app| panel.read(app).app_entity())
            .ok_or("面板焦点回归前 NSH AppView 缺失")?;

        // 1) 失焦再激活：打开并关闭独立探针窗口真实抢占/归还 OS 激活状态，
        // 激活观察器必须把焦点恢复到真实面板而不是启动器保留查询框。
        // 先点击面板顶栏固定按钮，验证固定面板在真实失焦时抑制自动隐藏；
        // 未固定时的自动隐藏另由下方独立窗口验收覆盖。
        let launcher = session.window().ok_or("面板固定前面启动器窗口未打开")?;
        let width = launcher_logical_width(cx, &session);
        click_at(cx, launcher, panel_topbar_button_x(width, 1), 24.0)?;
        wait_for(cx, &mut session, Duration::from_secs(5), |cx, session| {
            if cx.update(|app| session.view().read(app).panel_pinned()) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, &mut session, 2).await?;
        let probe = open_activation_probe_window(cx).await?;
        wait_launcher_active(cx, &mut session, false).await?;
        cx.update(|app| {
            let _ = probe.update(app, |_, window, _| window.remove_window());
        });
        pump(cx, &mut session, 2).await?;
        let launcher = session.window().ok_or("激活探针关闭后启动器窗口未打开")?;
        with_window(cx, launcher, |window, _| window.activate_window())?;
        wait_launcher_active(cx, &mut session, true).await?;
        pump(cx, &mut session, 4).await?;
        let (active_launcher_focused, active_panel_focused) = launcher_focus_state(cx, &session)?;
        let launcher = session.window().ok_or("重新激活后启动器窗口未打开")?;
        dispatch_key(cx, launcher, "u", Some("u"), false, false, false)?;
        pump(cx, &mut session, 2).await?;
        let (activation_input, activation_composing) = panel_input_snapshot(cx, &session)?;
        let (activation_query, _) = launcher_query_selected(cx, &session);
        let activation_ok = !active_launcher_focused
            && active_panel_focused
            && !activation_composing
            && activation_input
                .as_deref()
                .is_some_and(|text| text.contains('u'))
            && activation_query == before_query;

        // 2) 激活恢复后建立真实 AppView IME 组合态；Esc 必须保留面板并清理组合。
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        let composition_marked = with_window(cx, launcher, |window, app| {
            app_entity.update(app, |view, cx| {
                view.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
                view.marked_text_range(window, cx).is_some()
            })
        })?;
        if !composition_marked {
            return Err("无法在真实 NSH 输入框建立 IME 组合态".to_owned());
        }
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "escape", None, false, false, false)?;
        pump(cx, &mut session, 6).await?;
        let composing_panel_open = session.active_panel_entity().is_some();
        let composing_escape_cleared = if composing_panel_open {
            let launcher = session.window().ok_or("启动器窗口未打开")?;
            with_window(cx, launcher, |window, app| {
                app_entity.update(app, |view, cx| view.marked_text_range(window, cx).is_none())
            })?
        } else {
            false
        };

        // 3) 隐藏窗口再通过真实 IPC toggle 显示：面板实例与视图保持，焦点必须回到
        // 真实 AppView，随后输入不改变启动器保留查询，非组合 Esc 仍能关闭面板。
        let hide_toggle = client_while_pumping(
            cx,
            &mut session,
            runba_exe,
            &["toggle", "--profile", &profile],
        )
        .await?;
        if !hide_toggle.status.success() {
            return Err(format!(
                "面板模式隐藏窗口 toggle 失败：{}",
                String::from_utf8_lossy(&hide_toggle.stderr)
            ));
        }
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.window().is_none() && !session.status().visible
        })
        .await?;
        pump(cx, &mut session, 4).await?;
        let panel_survived_hide = session.active_panel_entity().is_some();
        let show_toggle = client_while_pumping(
            cx,
            &mut session,
            runba_exe,
            &["toggle", "--profile", &profile],
        )
        .await?;
        if !show_toggle.status.success() {
            return Err(format!(
                "面板模式重显示窗口 toggle 失败：{}",
                String::from_utf8_lossy(&show_toggle.stderr)
            ));
        }
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.window().is_some() && session.status().visible
        })
        .await?;
        pump(cx, &mut session, 6).await?;
        let launcher = session.window().ok_or("重显示后启动器窗口未打开")?;
        with_window(cx, launcher, |window, _| window.activate_window())?;
        wait_launcher_active(cx, &mut session, true).await?;
        pump(cx, &mut session, 4).await?;
        let (reshow_launcher_focused, reshow_panel_focused) = launcher_focus_state(cx, &session)?;
        let channel = cx
            .update(|app| panel.read(app).host_channel())
            .ok_or("重显示后缺少面板 HostChannel")?;
        let reshow_focus_before = engine
            .nsh_runtime()
            .logs()
            .iter()
            .filter(|entry| entry.message.contains("input.focus"))
            .count();
        channel
            .send("p13.focus-input", serde_json::json!({}))
            .map_err(|error| format!("发送面板输入聚焦事件失败：{error}"))?;
        wait_for(
            cx,
            &mut session,
            Duration::from_secs(10),
            |_cx, _session| {
                let focused = engine
                    .nsh_runtime()
                    .logs()
                    .iter()
                    .filter(|entry| entry.message.contains("input.focus"))
                    .count()
                    > reshow_focus_before;
                if focused { Ok(Some(())) } else { Ok(None) }
            },
        )
        .await?;
        pump(cx, &mut session, 2).await?;
        let launcher = session.window().ok_or("重显示后启动器窗口未打开")?;
        dispatch_key(cx, launcher, "r", Some("r"), false, false, false)?;
        pump(cx, &mut session, 2).await?;
        let (reshow_input, reshow_composing) = panel_input_snapshot(cx, &session)?;
        let (reshow_query, _) = launcher_query_selected(cx, &session);
        let reshow_ok = panel_survived_hide
            && session.active_panel_entity().is_some()
            && !reshow_launcher_focused
            && reshow_panel_focused
            && !reshow_composing
            && reshow_input
                .as_deref()
                .is_some_and(|text| text.contains('r'))
            && reshow_query == before_query;

        // 4) 重显示后的普通 Esc 由宿主捕获关闭面板，恢复高度、查询、选中与输入焦点。
        if session.active_panel_entity().is_some() {
            let launcher = session.window().ok_or("重显示后启动器窗口未打开")?;
            dispatch_key(cx, launcher, "escape", None, false, false, false)?;
            wait_until(cx, &mut session, Duration::from_secs(10), |session| {
                session.active_panel_entity().is_none()
            })
            .await?;
            pump(cx, &mut session, 2).await?;
            wait_launcher_viewport_matches_layout(cx, &mut session).await?;
        }
        let (escape_query, escape_selected) = launcher_query_selected(cx, &session);
        let (escape_layout_height, _, _, _) = launcher_state(cx, &session);
        let escape_viewport = launcher_viewport(cx, &session).unwrap_or((0.0, 0.0));
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "x", Some("x"), false, false, false)?;
        pump(cx, &mut session, 2).await?;
        let (typed_query, _) = launcher_query_selected(cx, &session);
        record(
            &mut checks,
            "nsh_panel_return_restores_query_selection_and_focus",
            before_query == "p17panel"
                && after_query == before_query
                && before_selected == after_selected
                && activation_ok
                && composing_panel_open
                && composing_escape_cleared
                && reshow_ok
                && escape_query == before_query
                && escape_selected == before_selected
                && (escape_viewport.1 - escape_layout_height).abs() < 2.0
                && typed_query == "p17panelx",
            format!(
                "before_query={before_query:?} after_query={after_query:?} activation_ok={activation_ok} launcher_focused={active_launcher_focused} panel_focused={active_panel_focused} activation_query={activation_query:?} activation_input={activation_input:?} composing_panel_open={composing_panel_open} composing_escape_cleared={composing_escape_cleared} reshow_ok={reshow_ok} panel_survived_hide={panel_survived_hide} reshow_launcher_focused={reshow_launcher_focused} reshow_panel_focused={reshow_panel_focused} reshow_query={reshow_query:?} reshow_input={reshow_input:?} escape_query={escape_query:?} selected={after_selected:?} escape_selected={escape_selected:?} escape_viewport={escape_viewport:?} escape_layout={escape_layout_height} typed={typed_query:?}"
            ),
        );
        set_query(cx, &mut session, "").await?;
        Box::pin(run_p25p_focus_pin(
            cx,
            &mut session,
            runba_exe,
            &profile,
            &mut checks,
        ))
        .await?;
        Box::pin(run_p25p3_native_modal_and_update_menu(
            cx,
            &mut session,
            runba_exe,
            &profile,
            &mut checks,
        ))
        .await?;
        Box::pin(run_p25p_detach_in_place(cx, &mut session, &mut checks)).await?;
        Box::pin(run_p25p_detach_prompt(cx, &mut session, &mut checks)).await?;
        Box::pin(run_p25p_force_detach_failure_preserves_input(
            cx,
            &mut session,
            &mut checks,
        ))
        .await?;
        Box::pin(run_p25p_nsh_window_actions(
            cx,
            &mut session,
            runba_exe,
            &profile,
            &mut checks,
        ))
        .await?;
        Box::pin(run_p25p_permission_grant_keeps_panel(
            cx,
            &mut session,
            runba_exe,
            &profile,
            &mut checks,
        ))
        .await?;
        Box::pin(run_p25p_revoke_cleanup(cx, &mut session, &mut checks)).await?;
        Box::pin(run_p25p_paste_callback(
            cx,
            &mut session,
            runba_exe,
            &profile,
            &paste_clipboard,
            &mut checks,
        ))
        .await?;
        let shutdown_panel_instance =
            Box::pin(run_p25p_panel_error_actions(cx, &mut session, &mut checks)).await?;
        let detached_before_shutdown =
            shutdown_panel_instance.is_some() && session.detached_panel_entity().is_some();
        // 重新固定主窗口，让退出后的重启验证持久固定态确实被恢复。
        set_window_pin_via_menu(cx, &mut session, true).await?;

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
        let engine_before_shutdown = engine.clone();
        let shutdown = session.shutdown(cx).await;
        let detached_released_after_shutdown =
            shutdown_panel_instance.as_deref().is_some_and(|id| {
                engine_before_shutdown
                    .nsh_runtime()
                    .instance_status(id)
                    .is_none()
            });
        record(
            &mut checks,
            "session_shutdown_stops_plugins_and_cleans_up",
            shutdown.cleanup.ui_closed
                && shutdown.cleanup.hotkey_unregistered
                && shutdown.cleanup.ipc_stopped
                && shutdown.cleanup.mutex_released
                && shutdown.host_error.is_none()
                && engine_before_shutdown.script_runtime().worker_count() == 0
                && detached_before_shutdown
                && detached_released_after_shutdown,
            format!(
                "ui_closed={} hotkey={} ipc={} mutex={} host_error={:?} script_workers={} detached_before={detached_before_shutdown} detached_released={detached_released_after_shutdown}",
                shutdown.cleanup.ui_closed,
                shutdown.cleanup.hotkey_unregistered,
                shutdown.cleanup.ipc_stopped,
                shutdown.cleanup.mutex_released,
                shutdown.host_error,
                engine_before_shutdown.script_runtime().worker_count()
            ),
        );
        drop(engine_before_shutdown);
        drop(engine);
        drop(session);

        // 7. 同隔离根重启：持久化的主题/宽度/快捷键由新会话真实加载并应用。
        let restart_config = SessionConfig {
            profile: format!("p17-restart-{}", std::process::id()),
            shortcut: "Ctrl+Alt+Shift+F11".to_owned(),
            show_on_start: true,
            logical_width: 800.0,
            logical_height: 560.0,
            product_version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        let restart_options = LauncherStartOptions {
            session: restart_config,
            show_when_ready: true,
            storage_paths: paths.clone(),
            index_config: IndexConfig::only_directories([root.join("apps")]),
            refresh_interval: Duration::from_secs(30),
            theme: ThemeKind::Dark,
            integration: Arc::new(LivePlugins::new()),
        };
        let mut restarted = cx.update(|app| LauncherRuntime::start(app, restart_options))?;
        wait_until(cx, &mut restarted, Duration::from_secs(15), |session| {
            session.ready() && session.window().is_some()
        })
        .await?;
        pump(cx, &mut restarted, 10).await?;
        let restart_layout_width = cx.update(|app| restarted.view().read(app).controller().width());
        let restart_theme = cx.update(|app| restarted.view().read(app).controller().theme());
        let restart_window_width = launcher_viewport(cx, &restarted)
            .map(|(width, _)| width)
            .unwrap_or_default();
        let restart_shortcut = restarted
            .status()
            .shortcut
            .active
            .clone()
            .unwrap_or_default();
        let restart_show_shortcut = cx.update(|app| {
            restarted
                .view()
                .read(app)
                .controller()
                .hide_shortcut()
                .to_owned()
        });
        record(
            &mut checks,
            "restart_applies_persisted_theme_width_and_shortcut",
            restart_theme == ThemeKind::Light
                && (restart_layout_width - 680.0).abs() < 0.5
                && (restart_window_width - 680.0).abs() < 2.0
                && restart_shortcut == REBOUND_SHORTCUT
                && restart_show_shortcut == REBOUND_SHORTCUT,
            format!(
                "theme={restart_theme:?} controller_width={restart_layout_width} window_width={restart_window_width} shortcut={restart_shortcut:?} menu_shortcut={restart_show_shortcut:?}"
            ),
        );
        let restart_state_pinned = restarted.state().window_pinned;
        let restart_view_pinned =
            cx.update(|app| restarted.view().read(app).controller().window_pinned());
        record(
            &mut checks,
            "restart_restores_persisted_window_pin",
            restart_state_pinned && restart_view_pinned,
            format!("state_pinned={restart_state_pinned} view_pinned={restart_view_pinned}"),
        );
        let restart_shutdown = restarted.shutdown(cx).await;
        record(
            &mut checks,
            "restarted_session_shutdown_clean",
            restart_shutdown.cleanup.ui_closed
                && restart_shutdown.cleanup.hotkey_unregistered
                && restart_shutdown.cleanup.ipc_stopped
                && restart_shutdown.cleanup.mutex_released
                && restart_shutdown.host_error.is_none(),
            format!(
                "ui_closed={} hotkey={} ipc={} mutex={} host_error={:?}",
                restart_shutdown.cleanup.ui_closed,
                restart_shutdown.cleanup.hotkey_unregistered,
                restart_shutdown.cleanup.ipc_stopped,
                restart_shutdown.cleanup.mutex_released,
                restart_shutdown.host_error
            ),
        );
        Ok(checks)
    }
}

/// 启动真实 `runba.exe`（默认 LivePlugins 组合）：隐藏启动、IPC status、quit 并核对
/// 有序退出；使用独立隔离子目录与 profile，不影响后面的主链路验收。
#[cfg(windows)]
fn verify_real_runba_process(desktop_name: &str, runba_exe: &Path, root: &Path) -> Check {
    let process_root = root.join("process");
    if let Err(error) = fs::create_dir_all(&process_root) {
        return Check::fail("real_runba_process_default_composition", error.to_string());
    }
    let profile = format!("p17-proc-{}", std::process::id());
    let args = vec![
        "start".to_owned(),
        "--profile".to_owned(),
        profile.clone(),
        "--shortcut".to_owned(),
        "Ctrl+Alt+Shift+F9".to_owned(),
        "--hidden".to_owned(),
        "--isolated-root".to_owned(),
        process_root.to_string_lossy().into_owned(),
    ];
    let child = match windows_harness::RealRunbaChild::spawn(desktop_name, runba_exe, &args) {
        Ok(child) => child,
        Err(error) => return Check::fail("real_runba_process_default_composition", error),
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut ready = None;
    while Instant::now() < deadline {
        if let Ok(output) = run_client(runba_exe, &["status", "--profile", &profile])
            && output.status.success()
            && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&output.stdout)
            && value["running"] == serde_json::Value::Bool(true)
        {
            ready = Some(value);
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let Some(status) = ready else {
        return Check::fail(
            "real_runba_process_default_composition",
            format!(
                "等待真实 runba 就绪超时；stdout={:?} stderr={:?}",
                child.stdout_text(),
                child.stderr_text()
            ),
        );
    };
    let quit = match run_client(runba_exe, &["quit", "--profile", &profile]) {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            return Check::fail(
                "real_runba_process_default_composition",
                format!("quit 失败：{}", String::from_utf8_lossy(&output.stderr)),
            );
        }
        Err(error) => return Check::fail("real_runba_process_default_composition", error),
    };
    let _ = quit;
    let exit_code = match child.wait_exit(Duration::from_secs(15)) {
        Ok(code) => code,
        Err(error) => return Check::fail("real_runba_process_default_composition", error),
    };
    let stdout = child.stdout_text();
    let clean = stdout.contains("有序退出") && stdout.contains("清理=true");
    let ok = exit_code == 0
        && clean
        && status["pid"] == serde_json::json!(child.pid)
        && status["visible"] == serde_json::Value::Bool(false)
        && process_root.join("runba-test").join("data").is_dir();
    if ok {
        Check::pass(
            "real_runba_process_default_composition",
            format!(
                "pid={} exit={exit_code} clean={clean} visible={} isolated_data={}",
                child.pid,
                status["visible"],
                process_root.join("runba-test").join("data").is_dir()
            ),
        )
    } else {
        Check::fail(
            "real_runba_process_default_composition",
            format!(
                "exit={exit_code} clean={clean} status={status} stdout={stdout:?} stderr={:?}",
                child.stderr_text()
            ),
        )
    }
}

/// 子进程入口：隔离根准备、私有桌面内运行真实桌面验收并写出报告。
#[cfg(windows)]
fn run_child_acceptance(_args: &Args) -> Result<Report, String> {
    let desktop_name =
        windows_harness::current_desktop_name().unwrap_or_else(|| "unknown".to_owned());
    if !desktop_name.starts_with("RunbaP17-") {
        return Err(format!("未运行在 RunbaP17 私有桌面：{desktop_name}"));
    }
    let worker = resolve_script_worker().ok_or_else(|| {
        "未找到 runba-script-worker：请先构建 cargo build --locked -p runba-script-runtime --bin runba-script-worker".to_owned()
    })?;
    // SAFETY: 只给当前验收子进程及其读取者设置 sidecar 路径，不改系统配置。
    unsafe {
        std::env::set_var("RUNBA_SCRIPT_WORKER", &worker);
    }
    let runba_exe = resolve_runba_exe()?;
    let root = std::env::temp_dir().join(format!(
        "runba-p17-acceptance-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    fs::create_dir_all(&root).map_err(|error| format!("创建隔离根失败：{error}"))?;
    let process_check = verify_real_runba_process(&desktop_name, &runba_exe, &root);
    let outcome: SharedOutcome = Arc::new(std::sync::Mutex::new(None));
    let outcome_for_run = Arc::clone(&outcome);
    let root_for_run = root.clone();
    let runba_for_run = runba_exe.clone();
    gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .run(move |cx: &mut gpui_kit::App| {
            let outcome = Arc::clone(&outcome_for_run);
            cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                let result = acceptance::run_in_process(cx, &root_for_run, &runba_for_run).await;
                *outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                cx.update(|app| app.quit());
            })
            .detach();
        });
    let mut checks = vec![process_check];
    checks.extend(
        outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .ok_or_else(|| "GPUI 验收未产生结果".to_owned())??,
    );
    let pass = checks.iter().all(|check| check.pass);
    let report = Report {
        mode: "p17a-real-desktop-private-desktop".to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        window_desktop: desktop_name,
        data_scope: "isolated-temp".to_owned(),
        crate_version: env!("CARGO_PKG_VERSION").to_owned(),
        checks,
        pass,
    };
    let _ = fs::remove_dir_all(&root);
    Ok(report)
}

#[cfg(windows)]
fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) if error == "help" => {
            println!("用法: p17_acceptance [--report <json>]");
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("参数错误：{error}");
            std::process::exit(2);
        }
    };
    if std::env::var("RUNBA_P17_ON_PRIVATE_DESKTOP")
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
            eprintln!("P17 验收失败：{error}");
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
        "P17a real-desktop acceptance: {} ({}/{} checks)",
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
