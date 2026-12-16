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
//! - 完整数据库备份恢复重建桌面组合并恢复设置与可用性；
//! - 主窗口菜单复制路径/插件 ID、Ctrl+V 内容标签、反馈重试/撤销与菜单直达独立快捷键设置。
//!
//! 所有窗口只创建在 `RunbaP21C-*` 私有桌面，不切换用户桌面、不读写真实剪贴板、
//! 不修改系统开机项、不访问网络、不做系统跟踪或提权；主界面剪贴板使用注入内存替身，
//! 插件受控剪贴板绑定在 Test 环境仍按要求返回 `unsupported`。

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
    use runba_contracts::ErrorCode;
    use runba_desktop::launcher::{
        LauncherRuntime, LauncherStartOptions, LivePlugins, SystemAction,
    };
    use runba_infrastructure::{BackupInfo, StorageEnvironment, StoragePaths};
    use runba_launcher_view::{
        ActionFeedback, ContextKind, FeedbackAction, FeedbackKind, LauncherContext, ThemeKind,
        pending_host_ui_count, wait_for_window_frame,
    };
    use runba_nsh_runtime::{HostServiceError, HostServiceResult};
    use runba_platform::SessionConfig;
    use runba_plugin_center::PluginCenterView;
    use runba_plugin_host::{
        ClipboardBackend, ClipboardFile, ClipboardHistoryContent, ClipboardHistoryImage,
        HostAccessContext,
    };
    use runba_settings_view::{
        CommandTab, FieldId, FontSize, IconDensity, LanguageSetting, MotionSetting, NoticeKind,
        SettingsPage, SettingsState, SettingsView, ThemeSetting, WindowWidth,
    };

    const PLUGIN_ID: &str = "dev.runba.p21.script";
    const PLUGIN_COMMAND: &str = "plugin:dev.runba.p21.script:read";

    static STAGE: std::sync::OnceLock<std::sync::Mutex<String>> = std::sync::OnceLock::new();

    /// 主界面复制/粘贴验收替身；只记录调用与返回预设结果，不访问真实系统剪贴板。
    struct MockClipboard {
        state: std::sync::Mutex<MockClipboardState>,
        read_gate: std::sync::Mutex<Option<Arc<MockReadGate>>>,
    }

    /// 可阻塞的模拟读取闸门；用于在读取进行中隐藏窗口、继续键入或发起第二次粘贴。
    struct MockReadGate {
        entered: std::sync::atomic::AtomicBool,
        released: std::sync::atomic::AtomicBool,
        lock: std::sync::Mutex<()>,
        condvar: std::sync::Condvar,
    }

    impl MockReadGate {
        /// 创建未进入、未释放的闸门。
        fn new() -> Self {
            Self {
                entered: std::sync::atomic::AtomicBool::new(false),
                released: std::sync::atomic::AtomicBool::new(false),
                lock: std::sync::Mutex::new(()),
                condvar: std::sync::Condvar::new(),
            }
        }

        /// 标记读取已进入闸门并阻塞工作线程直到测试释放。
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

        /// 测试断言工作线程是否已到达阻塞读取点。
        fn has_entered(&self) -> bool {
            self.entered.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// 释放阻塞读取；可重复调用且不持有状态锁。
        fn release(&self) {
            self.released
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.condvar.notify_all();
        }
    }

    /// 内存剪贴板状态；错误注入保持到显式清除，用于验证失败反馈与重试恢复。
    #[derive(Default)]
    struct MockClipboardState {
        content: Option<ClipboardHistoryContent>,
        read_error: Option<String>,
        write_error: Option<String>,
        reads: usize,
        write_attempts: usize,
        writes: Vec<(String, bool)>,
        contexts: Vec<(String, String)>,
    }

    impl MockClipboard {
        /// 创建空文本剪贴板替身；未注入错误前所有操作立即返回内存状态。
        fn new() -> Self {
            Self {
                state: std::sync::Mutex::new(MockClipboardState::default()),
                read_gate: std::sync::Mutex::new(None),
            }
        }

        /// 让下一次显式读取在快照后阻塞，返回测试可控闸门。
        fn block_next_read(&self) -> Arc<MockReadGate> {
            let gate = Arc::new(MockReadGate::new());
            *self
                .read_gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(gate.clone());
            gate
        }

        /// 设置或清空当前可粘贴内容；仅验收测试调用，不接触真实剪贴板。
        fn set_content(&self, content: Option<ClipboardHistoryContent>) {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .content = content;
        }

        /// 设置或清空当前可粘贴文本；保留既有文本粘贴回归接口。
        fn set_text(&self, text: Option<&str>) {
            self.set_content(text.map(|text| ClipboardHistoryContent::Text(text.to_owned())));
        }

        /// 设置当前可粘贴文件列表；使用隔离根中的真实临时文件以验证路径校验。
        fn set_files(&self, files: Vec<ClipboardFile>) {
            self.set_content(Some(ClipboardHistoryContent::Files(files)));
        }

        /// 设置当前可粘贴 PNG 图片；字节仅保存在内存替身，不写入磁盘或真实剪贴板。
        fn set_image(&self, name: &str, bytes: Vec<u8>) {
            self.set_content(Some(ClipboardHistoryContent::Image(
                ClipboardHistoryImage {
                    name: name.to_owned(),
                    mime: "image/png".to_owned(),
                    bytes,
                    width: None,
                    height: None,
                },
            )));
        }

        /// 设置或清空下一次及后续读取失败；错误文案不含真实剪贴板内容。
        fn set_read_error(&self, message: Option<&str>) {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .read_error = message.map(str::to_owned);
        }

        /// 设置或清空下一次及后续写入失败；用于验证错误反馈与重试成功。
        fn set_write_error(&self, message: Option<&str>) {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .write_error = message.map(str::to_owned);
        }

        /// 当前累计显式读取次数；用于证明启动/搜索/撤销不会自动读取剪贴板。
        fn reads(&self) -> usize {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .reads
        }

        /// 当前累计写入尝试次数（含失败），用于验证重试确实再次调用后端。
        fn write_attempts(&self) -> usize {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .write_attempts
        }

        /// 成功写入的文本与敏感标记快照。
        fn writes(&self) -> Vec<(String, bool)> {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .writes
                .clone()
        }

        /// 调用后端时携带的身份标识快照；核对主界面走宿主通道而非插件权限身份。
        fn contexts(&self) -> Vec<(String, String)> {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contexts
                .clone()
        }
    }

    impl ClipboardBackend for MockClipboard {
        /// 兼容旧文本读取入口：复用同一显式读取计数与内存快照，仅返回文本内容。
        fn read_text(&self, context: &HostAccessContext) -> HostServiceResult<Option<String>> {
            match self.read_for_paste(context)? {
                Some(ClipboardHistoryContent::Text(text)) => Ok(Some(text)),
                _ => Ok(None),
            }
        }

        /// 模拟一次显式用户粘贴读取：先计数与记录身份，支持文本/文件/图片内存内容与
        /// 可阻塞闸门；绝不访问真实系统剪贴板。
        fn read_for_paste(
            &self,
            context: &HostAccessContext,
        ) -> HostServiceResult<Option<ClipboardHistoryContent>> {
            let gate = self
                .read_gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            let snapshot = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.reads += 1;
                state
                    .contexts
                    .push((context.plugin_id.clone(), context.command_id.clone()));
                if let Some(message) = state.read_error.clone() {
                    Err(HostServiceError::new(ErrorCode::Unavailable, message).retryable())
                } else {
                    Ok(state.content.clone())
                }
            };
            if let Some(gate) = gate {
                gate.wait_in_read();
            }
            snapshot
        }

        /// 模拟单次文本写入：失败不写入成功列表，成功记录原文与敏感标记供断言。
        fn write_text(
            &self,
            context: &HostAccessContext,
            text: &str,
            sensitive: bool,
        ) -> HostServiceResult<()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.write_attempts += 1;
            state
                .contexts
                .push((context.plugin_id.clone(), context.command_id.clone()));
            if let Some(message) = state.write_error.clone() {
                return Err(HostServiceError::new(ErrorCode::Unavailable, message).retryable());
            }
            state.writes.push((text.to_owned(), sensitive));
            Ok(())
        }
    }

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
            if let Some(window) = session.window()
                && session.status().visible
            {
                wait_for_window_frame(cx, window, Duration::from_secs(5)).await?;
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
        let window = session
            .plugin_center_window()
            .ok_or_else(|| "插件中心窗口未打开".to_owned())?;
        wait_for_window_frame(cx, window, Duration::from_secs(5)).await?;
        Ok(window)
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
        // 确认安装成功后状态机已关闭弹层，但 GPUI 鼠标派发使用上一帧 hitbox；
        // 先等待最新状态真实绘制一帧，避免旧确认弹层遮罩吞掉顶栏返回按钮点击。
        wait_for_window_frame(cx, center, Duration::from_secs(5)).await?;
        click_at(cx, center, 28.0, 29.0)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            tick_once(cx, session).await?;
            if session.plugin_center_window().is_none()
                && session.window().is_some()
                && session.status().visible
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "关闭插件中心超时：center_window={} launcher_window={} visible={}",
                    session.plugin_center_window().is_some(),
                    session.window().is_some(),
                    session.status().visible
                ));
            }
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
        let launcher = session
            .window()
            .ok_or_else(|| "关闭插件中心后启动器窗口未打开".to_owned())?;
        wait_for_window_frame(cx, launcher, Duration::from_secs(5)).await?;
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
        wait_for_window_frame(cx, window, Duration::from_secs(5)).await?;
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

    /// 构造验收用剪贴板文件条目；只填纯文件名、绝对路径与只读大小。
    fn clipboard_file(path: &Path) -> ClipboardFile {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("file")
            .to_owned();
        let size_bytes = fs::metadata(path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        ClipboardFile {
            name,
            path: Some(path.to_path_buf()),
            size_bytes,
        }
    }

    /// 在触发新的插件动作前移除上一轮结果文件，确保验收等待的是本次句柄读取结果而非旧值。
    fn clear_plugin_result(paths: &StoragePaths) {
        let storage_path = paths
            .plugin_data_dir()
            .join(PLUGIN_ID)
            .join("data")
            .join("runtime-host")
            .join("storage.json");
        let _ = fs::remove_file(storage_path);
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

    /// 读取主界面当前动作反馈快照，供验收核对真实回填结果。
    fn launcher_feedback(cx: &mut AsyncApp, session: &LauncherRuntime) -> Option<ActionFeedback> {
        let view = session.view().clone();
        cx.update(|app| view.read(app).controller().feedback().cloned())
    }

    /// 通过真实查询、真实 Ctrl+K 菜单与键盘导航执行当前条目的指定操作。
    ///
    /// 先等待真实搜索选中目标条目，再按菜单 enabled 项顺序计算下移次数，避免禁用项
    /// （如自定义条目的复制/定位）导致固定次数偏移；最后用 Enter 触发与用户相同的视图事件。
    async fn trigger_item_menu_action(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        query: &str,
        item_id: &str,
        label: &str,
    ) -> Result<(), String> {
        set_query(cx, session, query).await?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let selected_item = cx.update(|app| {
                let view = view.read(app);
                let controller = view.controller();
                let selected = controller.selected_key().map(str::to_owned);
                controller
                    .visible_items()
                    .into_iter()
                    .find(|item| Some(&item.key) == selected.as_ref())
                    .map(|item| item.item_id)
            });
            if selected_item.as_deref() == Some(item_id) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 1).await?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "k", None, true, false, false)?;
        pump(cx, session, 1).await?;
        let view = session.view().clone();
        let downs = cx.update(|app| {
            let view = view.read(app);
            let entries = view.controller().item_menu_entries();
            let target = entries
                .iter()
                .position(|entry| entry.label == label && entry.enabled)
                .ok_or_else(|| format!("条目菜单缺少可用动作：{label}"))?;
            Ok::<usize, String>(
                entries
                    .iter()
                    .take(target + 1)
                    .filter(|entry| entry.enabled)
                    .count()
                    .saturating_sub(1),
            )
        })?;
        for _ in 0..downs {
            dispatch_key(cx, launcher, "down", None, false, false, false)?;
        }
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        pump(cx, session, 2).await?;
        Ok(())
    }

    /// 记录一条检查结果。
    fn record(checks: &mut Vec<Check>, name: &str, passed: bool, detail: impl Into<String>) {
        if passed {
            checks.push(Check::pass(name, detail));
        } else {
            checks.push(Check::fail(name, detail));
        }
    }

    /// 主界面复制/粘贴接线阶段：独立异步函数收拢本段局部变量，降低调试构建下
    /// 单一超大验收 future 的轮询栈帧，确保默认主线程栈可运行真实私有桌面验收。
    async fn run_clipboard_paste_checks(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        checks: &mut Vec<Check>,
        clipboard: &Arc<MockClipboard>,
        runba_exe: &Path,
        profile: &str,
    ) -> Result<(), String> {
        // 1b. 主界面复制/粘贴接线：真实菜单与 Ctrl+V → LivePlugins → 模拟剪贴板 → 视图反馈。
        mark("copy-path-success");
        let (app_id, app_target) = session
            .catalog()
            .values()
            .find(|item| item.title == "P21 Real App")
            .map(|item| (item.id.clone(), item.target.clone()))
            .ok_or_else(|| "目录缺少 P21 Real App".to_owned())?;
        let app_target = app_target.ok_or_else(|| "P21 Real App 缺少路径目标".to_owned())?;
        record(
            checks,
            "clipboard_not_read_before_explicit_paste",
            clipboard.reads() == 0 && clipboard.writes().is_empty(),
            format!(
                "reads={} writes={}",
                clipboard.reads(),
                clipboard.writes().len()
            ),
        );
        trigger_item_menu_action(cx, session, "P21 Real App", &app_id, "复制路径").await?;
        let copy_path_feedback = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            if clipboard.writes().len() != 1 {
                return Ok(None);
            }
            let feedback = launcher_feedback(cx, session);
            if feedback
                .as_ref()
                .is_some_and(|feedback| feedback.kind == FeedbackKind::Success)
            {
                Ok(feedback)
            } else {
                Ok(None)
            }
        })
        .await?;
        let copy_path_writes = clipboard.writes();
        let copy_path_contexts = clipboard.contexts();
        record(
            checks,
            "item_menu_copy_path_writes_host_clipboard_and_feedback",
            copy_path_writes.len() == 1
                && copy_path_writes[0].0 == app_target
                && !copy_path_writes[0].1
                && copy_path_feedback.title == "路径已复制"
                && copy_path_feedback.action.is_none()
                && copy_path_contexts.iter().any(|(plugin_id, command_id)| {
                    plugin_id == "runba.launcher"
                        && command_id == "copy-text"
                        && !command_id.contains("runba.p21")
                }),
            format!(
                "writes={copy_path_writes:?} feedback={copy_path_feedback:?} contexts={copy_path_contexts:?}"
            ),
        );

        mark("copy-plugin-id-success");
        trigger_item_menu_action(cx, session, "P21 文件读取", PLUGIN_COMMAND, "复制插件 ID")
            .await?;
        let copy_plugin_feedback = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            if clipboard.writes().len() != 2 {
                return Ok(None);
            }
            let feedback = launcher_feedback(cx, session);
            if feedback
                .as_ref()
                .is_some_and(|feedback| feedback.kind == FeedbackKind::Success)
            {
                Ok(feedback)
            } else {
                Ok(None)
            }
        })
        .await?;
        let copy_plugin_writes = clipboard.writes();
        record(
            checks,
            "item_menu_copy_plugin_id_writes_plugin_id_and_feedback",
            copy_plugin_writes.len() == 2
                && copy_plugin_writes[1].0 == PLUGIN_ID
                && !copy_plugin_writes[1].1
                && copy_plugin_feedback.title == "插件 ID 已复制",
            format!(
                "write={:?} feedback={copy_plugin_feedback:?}",
                copy_plugin_writes.get(1)
            ),
        );

        mark("copy-failure-retry");
        clipboard.set_write_error(Some("验收注入：系统剪贴板正被占用"));
        let write_attempts_before_fail = clipboard.write_attempts();
        trigger_item_menu_action(cx, session, "P21 Real App", &app_id, "复制路径").await?;
        let copy_failure_feedback =
            wait_for(cx, session, Duration::from_secs(10), |cx, session| {
                let feedback = launcher_feedback(cx, session);
                if feedback.as_ref().is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Error
                        && feedback.action == Some(FeedbackAction::RetryCopy)
                }) {
                    Ok(feedback)
                } else {
                    Ok(None)
                }
            })
            .await?;
        record(
            checks,
            "copy_failure_shows_error_without_claiming_success",
            copy_failure_feedback.title == "无法复制路径"
                && copy_failure_feedback
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("验收注入"))
                && clipboard.write_attempts() == write_attempts_before_fail + 1
                && clipboard.writes().len() == 2,
            format!(
                "feedback={copy_failure_feedback:?} attempts={} writes={}",
                clipboard.write_attempts(),
                clipboard.writes().len()
            ),
        );
        clipboard.set_write_error(None);
        let view_entity = session.view().clone();
        cx.update(|app| {
            view_entity.update(app, |view, cx| {
                view.activate_feedback_action(cx);
            });
        });
        let copy_retry_feedback = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            if clipboard.writes().len() != 3 {
                return Ok(None);
            }
            let feedback = launcher_feedback(cx, session);
            if feedback
                .as_ref()
                .is_some_and(|feedback| feedback.kind == FeedbackKind::Success)
            {
                Ok(feedback)
            } else {
                Ok(None)
            }
        })
        .await?;
        let retried_write = clipboard.writes().get(2).cloned().unwrap_or_default();
        record(
            checks,
            "copy_retry_action_writes_clipboard_and_replaces_error",
            retried_write.0 == app_target
                && !retried_write.1
                && copy_retry_feedback.title == "路径已复制"
                && copy_retry_feedback.kind == FeedbackKind::Success
                && clipboard.write_attempts() == write_attempts_before_fail + 2,
            format!(
                "write={retried_write:?} feedback={copy_retry_feedback:?} attempts={}",
                clipboard.write_attempts()
            ),
        );

        mark("paste-success-privacy-undo");
        set_query(cx, session, "p21 keep").await?;
        let secret = "p21-secret-令牌-very-sensitive-42\nsecond-line";
        clipboard.set_text(Some(secret));
        let reads_before_paste = clipboard.reads();
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            if clipboard.reads() != reads_before_paste + 1 {
                return Ok(None);
            }
            let view = session.view().clone();
            let (has_context, has_match) = cx.update(|app| {
                let view = view.read(app);
                let controller = view.controller();
                (
                    controller.context().is_some(),
                    controller
                        .data()
                        .context_matches
                        .iter()
                        .any(|item| item.id == PLUGIN_COMMAND),
                )
            });
            if has_context && has_match && launcher_feedback(cx, session).is_some() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let (context_after_paste, query_after_paste, paste_feedback, matches_plugin) =
            cx.update(|app| {
                let view = session.view().clone();
                let view = view.read(app);
                let controller = view.controller();
                (
                    controller.context().cloned(),
                    controller.query().to_owned(),
                    controller.feedback().cloned(),
                    controller
                        .data()
                        .context_matches
                        .iter()
                        .any(|item| item.id == PLUGIN_COMMAND),
                )
            });
        let context_after_paste =
            context_after_paste.ok_or_else(|| "粘贴成功后缺少内容标签".to_owned())?;
        let paste_feedback = paste_feedback.ok_or_else(|| "粘贴成功后缺少反馈".to_owned())?;
        let expected_paste_label = format!("剪贴板文本 · {} 字符", secret.chars().count());
        let paste_detail = paste_feedback.detail.as_deref().unwrap_or("");
        record(
            checks,
            "ctrl_v_reads_clipboard_on_user_action_and_protects_secret",
            clipboard.reads() == reads_before_paste + 1
                && context_after_paste.kind == ContextKind::Text
                && context_after_paste.input == secret
                && context_after_paste.label == expected_paste_label
                && !context_after_paste.label.contains("p21-secret")
                && !context_after_paste.label.contains("令牌")
                && query_after_paste.is_empty()
                && matches_plugin
                && paste_feedback.kind == FeedbackKind::Success
                && paste_feedback.action == Some(FeedbackAction::UndoPaste)
                && paste_feedback.title == "已粘贴剪贴板内容"
                && !paste_detail.contains("p21-secret")
                && !paste_detail.contains("令牌")
                && clipboard.contexts().iter().any(|(plugin_id, command_id)| {
                    plugin_id == "runba.launcher" && command_id == "paste-text"
                }),
            format!(
                "kind={:?} label={:?} query={query_after_paste:?} matches_plugin={matches_plugin} feedback={paste_feedback:?} reads={}",
                context_after_paste.kind,
                context_after_paste.label,
                clipboard.reads()
            ),
        );

        let reads_before_undo = clipboard.reads();
        dispatch_key(cx, launcher, "z", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let (context_cleared, query, feedback_cleared) = cx.update(|app| {
                let view = view.read(app);
                let controller = view.controller();
                (
                    controller.context().is_none(),
                    controller.query().to_owned(),
                    controller.feedback().is_none(),
                )
            });
            if context_cleared && query == "p21 keep" && feedback_cleared {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            checks,
            "ctrl_z_undo_restores_query_without_reading_clipboard",
            clipboard.reads() == reads_before_undo,
            format!(
                "query={:?} reads_before={reads_before_undo} reads_after={}",
                cx.update(|app| {
                    let view = session.view().clone();
                    let view = view.read(app);
                    view.controller().query().to_owned()
                }),
                clipboard.reads()
            ),
        );

        mark("paste-feedback-undo");
        clipboard.set_text(Some("p21-second-paste"));
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let has_context = cx.update(|app| view.read(app).controller().context().is_some());
            let feedback = launcher_feedback(cx, session);
            if has_context && feedback.is_some() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let reads_before_button_undo = clipboard.reads();
        cx.update(|app| {
            view_entity.update(app, |view, cx| {
                view.activate_feedback_action(cx);
            });
        });
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let (context_cleared, query, feedback_cleared) = cx.update(|app| {
                let view = view.read(app);
                let controller = view.controller();
                (
                    controller.context().is_none(),
                    controller.query().to_owned(),
                    controller.feedback().is_none(),
                )
            });
            if context_cleared && query == "p21 keep" && feedback_cleared {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            checks,
            "paste_feedback_undo_action_restores_previous_query",
            clipboard.reads() == reads_before_button_undo,
            format!(
                "query={:?} reads={} writes={}",
                cx.update(|app| {
                    let view = session.view().clone();
                    let view = view.read(app);
                    view.controller().query().to_owned()
                }),
                clipboard.reads(),
                clipboard.writes().len()
            ),
        );

        mark("paste-failure-retry");
        set_query(cx, session, "p21 keep on failure").await?;
        let selection_before_failure = cx.update(|app| {
            let view = session.view().clone();
            let view = view.read(app);
            (
                view.controller().text_selection(),
                view.controller().text_caret(),
                view.controller().text_marked(),
            )
        });
        let reads_before_failure = clipboard.reads();
        clipboard.set_read_error(Some("验收注入：系统剪贴板正被其他程序占用"));
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        let paste_failure_feedback =
            wait_for(cx, session, Duration::from_secs(10), |cx, session| {
                if clipboard.reads() != reads_before_failure + 1 {
                    return Ok(None);
                }
                let feedback = launcher_feedback(cx, session);
                if feedback.as_ref().is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Error
                        && feedback.action == Some(FeedbackAction::RetryPaste)
                }) {
                    Ok(feedback)
                } else {
                    Ok(None)
                }
            })
            .await?;
        let (query_after_failure, context_after_failure, selection_after_failure) =
            cx.update(|app| {
                let view = session.view().clone();
                let view = view.read(app);
                let controller = view.controller();
                (
                    controller.query().to_owned(),
                    controller.context().cloned(),
                    (
                        controller.text_selection(),
                        controller.text_caret(),
                        controller.text_marked(),
                    ),
                )
            });
        record(
            checks,
            "paste_failure_keeps_input_selection_and_offers_retry",
            paste_failure_feedback.title == "无法读取剪贴板"
                && paste_failure_feedback
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("验收注入"))
                && query_after_failure == "p21 keep on failure"
                && context_after_failure.is_none()
                && selection_after_failure == selection_before_failure
                && clipboard.reads() == reads_before_failure + 1,
            format!(
                "feedback={paste_failure_feedback:?} query={query_after_failure:?} selection_equal={}",
                selection_after_failure == selection_before_failure
            ),
        );
        clipboard.set_read_error(None);
        clipboard.set_text(Some("p21-retry-paste"));
        cx.update(|app| {
            view_entity.update(app, |view, cx| {
                view.activate_feedback_action(cx);
            });
        });
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let input = cx.update(|app| {
                view.read(app)
                    .controller()
                    .context()
                    .map(|context| context.input.clone())
            });
            if input.as_deref() == Some("p21-retry-paste")
                && launcher_feedback(cx, session).is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Success
                        && feedback.action == Some(FeedbackAction::UndoPaste)
                })
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            checks,
            "paste_retry_action_reads_clipboard_again_and_pastes",
            clipboard.reads() == reads_before_failure + 2,
            format!(
                "reads={} input={:?}",
                clipboard.reads(),
                cx.update(|app| {
                    let view = session.view().clone();
                    let view = view.read(app);
                    view.controller()
                        .context()
                        .map(|context| context.input.clone())
                })
            ),
        );
        cx.update(|app| {
            view_entity.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, session, 2).await?;

        mark("paste-empty");
        set_query(cx, session, "p21 keep empty").await?;
        clipboard.set_text(None);
        let reads_before_empty = clipboard.reads();
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        let empty_feedback = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            if clipboard.reads() != reads_before_empty + 1 {
                return Ok(None);
            }
            let feedback = launcher_feedback(cx, session);
            if feedback.as_ref().is_some_and(|feedback| {
                feedback.kind == FeedbackKind::Warning
                    && feedback.action == Some(FeedbackAction::RetryPaste)
            }) {
                Ok(feedback)
            } else {
                Ok(None)
            }
        })
        .await?;
        let (query_after_empty, context_after_empty) = cx.update(|app| {
            let view = session.view().clone();
            let view = view.read(app);
            let controller = view.controller();
            (controller.query().to_owned(), controller.context().cloned())
        });
        record(
            checks,
            "paste_empty_explains_alternative_and_keeps_query",
            empty_feedback.title == "剪贴板里没有可粘贴的内容"
                && empty_feedback
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("拖入"))
                && query_after_empty == "p21 keep empty"
                && context_after_empty.is_none()
                && clipboard.reads() == reads_before_empty + 1,
            format!("feedback={empty_feedback:?} query={query_after_empty:?}"),
        );
        cx.update(|app| {
            view_entity.update(app, |view, cx| {
                view.dismiss_feedback(cx);
                view.clear_context(cx);
                view.set_query_text("", cx);
            });
        });
        pump(cx, session, 2).await?;

        // 1c. 隐藏窗口期间返回的粘贴不得在新界面补应用敏感正文或反馈。
        mark("paste-hidden-discard");
        set_query(cx, session, "p21 hidden base").await?;
        let hidden_gate = clipboard.block_next_read();
        clipboard.set_text(Some("p21-hidden-sensitive-secret"));
        let reads_before_hidden = clipboard.reads();
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |_cx, _session| {
            if hidden_gate.has_entered() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        dispatch_key(cx, launcher, "space", None, false, true, false)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            !session.status().visible && session.window().is_none()
        })
        .await?;
        pump(cx, session, 2).await?;
        hidden_gate.release();
        cx.background_executor()
            .timer(Duration::from_millis(80))
            .await;
        pump(cx, session, 4).await?;
        let (hidden_context, hidden_feedback, hidden_query, hidden_pending) = cx.update(|app| {
            let view = session.view().clone();
            let view = view.read(app);
            let controller = view.controller();
            (
                controller.context().cloned(),
                controller.feedback().cloned(),
                controller.query().to_owned(),
                controller.paste_pending(),
            )
        });
        reopen_launcher(cx, session, runba_exe, profile).await?;
        pump(cx, session, 4).await?;
        let (reopened_context, reopened_feedback, reopened_query) = cx.update(|app| {
            let view = session.view().clone();
            let view = view.read(app);
            let controller = view.controller();
            (
                controller.context().cloned(),
                controller.feedback().cloned(),
                controller.query().to_owned(),
            )
        });
        record(
            checks,
            "hidden_window_discards_late_paste_context_and_feedback",
            clipboard.reads() == reads_before_hidden + 1
                && hidden_context.is_none()
                && hidden_feedback.is_none()
                && !hidden_pending
                && hidden_query == "p21 hidden base"
                && reopened_context.is_none()
                && reopened_feedback.is_none()
                && reopened_query == "p21 hidden base",
            format!(
                "reads={} hidden_pending={hidden_pending} query={reopened_query:?} context_after_reopen={} feedback_after_reopen={}",
                clipboard.reads(),
                reopened_context.is_some(),
                reopened_feedback.is_some()
            ),
        );

        // 1d. 粘贴读取期间重新键入：迟到正文/错误不得覆盖新输入。
        mark("paste-retype-discard");
        set_query(cx, session, "p21 retype").await?;
        let retype_gate = clipboard.block_next_read();
        clipboard.set_text(Some("p21-stale-retype-secret"));
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |_cx, _session| {
            if retype_gate.has_entered() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        dispatch_key(cx, launcher, "x", Some("x"), false, false, false)?;
        pump(cx, session, 2).await?;
        let (query_after_typing, pending_after_typing) = cx.update(|app| {
            let view = session.view().clone();
            let view = view.read(app);
            let controller = view.controller();
            (controller.query().to_owned(), controller.paste_pending())
        });
        retype_gate.release();
        cx.background_executor()
            .timer(Duration::from_millis(80))
            .await;
        pump(cx, session, 4).await?;
        let (retyped_context, retyped_feedback, retyped_query) = cx.update(|app| {
            let view = session.view().clone();
            let view = view.read(app);
            let controller = view.controller();
            (
                controller.context().cloned(),
                controller.feedback().cloned(),
                controller.query().to_owned(),
            )
        });
        record(
            checks,
            "paste_response_after_retyping_does_not_replace_input",
            query_after_typing == "p21 retypex"
                && !pending_after_typing
                && retyped_context.is_none()
                && retyped_feedback.is_none()
                && retyped_query == query_after_typing,
            format!(
                "query_after_typing={query_after_typing:?} pending_after_typing={pending_after_typing} context_after_response={} feedback_after_response={} final_query={retyped_query:?}",
                retyped_context.is_some(),
                retyped_feedback.is_some()
            ),
        );

        // 1e. 连续两次粘贴且首次响应被阻塞：乱序旧响应必须丢弃，只应用最新粘贴文本。
        mark("paste-latest-wins");
        set_query(cx, session, "").await?;
        let out_of_order_gate = clipboard.block_next_read();
        clipboard.set_text(Some("p21-old-sensitive-secret"));
        let reads_before_out_of_order = clipboard.reads();
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |_cx, _session| {
            if out_of_order_gate.has_entered() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        clipboard.set_text(Some("p21-newest-safe"));
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        pump(cx, session, 1).await?;
        out_of_order_gate.release();
        let latest_input = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let input = cx.update(|app| {
                view.read(app)
                    .controller()
                    .context()
                    .map(|context| context.input.clone())
            });
            if input.as_deref() == Some("p21-newest-safe")
                && launcher_feedback(cx, session).is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Success
                        && feedback.action == Some(FeedbackAction::UndoPaste)
                })
            {
                Ok(input)
            } else {
                Ok(None)
            }
        })
        .await?;
        let latest_label = cx.update(|app| {
            let view = session.view().clone();
            let view = view.read(app);
            view.controller()
                .context()
                .map(|context| context.label.clone())
                .unwrap_or_default()
        });
        record(
            checks,
            "out_of_order_paste_only_applies_latest_response",
            latest_input == "p21-newest-safe"
                && !latest_label.contains("p21-newest")
                && !latest_label.contains("old-sensitive")
                && clipboard.reads() == reads_before_out_of_order + 2,
            format!(
                "input={latest_input:?} label={latest_label:?} reads={}",
                clipboard.reads()
            ),
        );
        cx.update(|app| {
            view_entity.update(app, |view, cx| {
                view.dismiss_feedback(cx);
                view.clear_context(cx);
                view.set_query_text("", cx);
            });
        });
        pump(cx, session, 2).await?;

        // 1f. 老粘贴响应已经进入 host_ui 队列但尚未消费时用户又发出新 Ctrl+V：
        // 控制器已切到新请求令牌，旧结果不得被新请求接受，只有最新读取结果生效。
        mark("paste-queued-old-token");
        set_query(cx, session, "").await?;
        let queued_old_gate = clipboard.block_next_read();
        clipboard.set_text(Some("p21-old-queued-secret"));
        let reads_before_queued_old = clipboard.reads();
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |_cx, _session| {
            if queued_old_gate.has_entered() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let old_token = cx.update(|app| {
            let view = session.view().clone();
            let view = view.read(app);
            view.controller().pending_paste_token()
        });
        queued_old_gate.release();
        let queue_deadline = Instant::now() + Duration::from_secs(5);
        while pending_host_ui_count() == 0 {
            if Instant::now() >= queue_deadline {
                return Err("等待旧粘贴响应入队超时".to_owned());
            }
            cx.background_executor()
                .timer(Duration::from_millis(4))
                .await;
        }
        clipboard.set_text(Some("p21-fresh-after-queued"));
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        let new_token = cx.update(|app| {
            let view = session.view().clone();
            let view = view.read(app);
            view.controller().pending_paste_token()
        });
        let fresh_input = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let input = cx.update(|app| {
                view.read(app)
                    .controller()
                    .context()
                    .map(|context| context.input.clone())
            });
            if input.as_deref() == Some("p21-fresh-after-queued")
                && launcher_feedback(cx, session).is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Success
                        && feedback.action == Some(FeedbackAction::UndoPaste)
                })
            {
                Ok(input)
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            checks,
            "queued_old_paste_result_rejected_after_new_request_token",
            old_token.is_some()
                && old_token != new_token
                && fresh_input == "p21-fresh-after-queued"
                && clipboard.reads() == reads_before_queued_old + 2,
            format!(
                "old_token={old_token:?} new_token={new_token:?} input={fresh_input:?} reads={}",
                clipboard.reads()
            ),
        );
        cx.update(|app| {
            view_entity.update(app, |view, cx| {
                view.dismiss_feedback(cx);
                view.clear_context(cx);
                view.set_query_text("", cx);
            });
        });
        pump(cx, session, 2).await?;

        Ok(())
    }

    /// P25c8 真实主循环回归：已有图片 A 时先让旧文本结果进入 Host UI 队列，再发起
    /// 第二次 Ctrl+V 得到空结果；旧令牌结果被视图拒绝后不得清掉 A 的暂存，新请求
    /// 失败后 A 仍须能经真实插件命令签发并读取图片句柄。
    async fn run_queued_stale_paste_image_stage_regression(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        clipboard: &Arc<MockClipboard>,
        live_plugins: &Arc<LivePlugins>,
        paths: &StoragePaths,
    ) -> Result<(bool, String), String> {
        mark("p25c8-stale-text-image-stage");
        clipboard.set_image("p25c8-active.png", vec![137, 80, 78, 71, 1, 2, 3, 4]);
        let launcher = session.window().ok_or("P25c8 窗口未打开（初始）")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let has_active_image = cx.update(|app| {
                view.read(app)
                    .controller()
                    .context()
                    .is_some_and(|context| {
                        context.kind == ContextKind::Image
                            && context.label.starts_with("剪贴板图片 · ")
                            && context.handle.is_some()
                    })
            });
            let feedback = launcher_feedback(cx, session);
            if has_active_image
                && live_plugins.staged_clipboard_count() == 1
                && feedback.as_ref().is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Success
                        && feedback.action == Some(FeedbackAction::UndoPaste)
                })
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;

        let old_gate = clipboard.block_next_read();
        clipboard.set_text(Some("p25c8-old-queued-secret"));
        let reads_before_old = clipboard.reads();
        let launcher = session.window().ok_or("P25c8 窗口未打开（旧请求）")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |_cx, _session| {
            if old_gate.has_entered() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let old_token = cx.update(|app| {
            let view = session.view().clone();
            view.read(app).controller().pending_paste_token()
        });
        old_gate.release();
        let queue_deadline = Instant::now() + Duration::from_secs(5);
        while pending_host_ui_count() == 0 {
            if Instant::now() >= queue_deadline {
                return Err("等待旧粘贴结果进入 Host UI 队列超时".to_owned());
            }
            cx.background_executor()
                .timer(Duration::from_millis(4))
                .await;
        }
        // 第二次 Ctrl+V 读取空剪贴板；旧结果虽已入队但令牌过期，必须被视图拒绝。
        clipboard.set_text(None);
        let launcher = session.window().ok_or("P25c8 窗口未打开（新请求）")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        let new_token = cx.update(|app| {
            let view = session.view().clone();
            view.read(app).controller().pending_paste_token()
        });
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let has_active_image = cx.update(|app| {
                view.read(app)
                    .controller()
                    .context()
                    .is_some_and(|context| {
                        context.kind == ContextKind::Image
                            && context.label.starts_with("剪贴板图片 · ")
                            && context.handle.is_some()
                    })
            });
            let feedback = launcher_feedback(cx, session);
            if has_active_image
                && live_plugins.staged_clipboard_count() == 1
                && feedback.as_ref().is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Warning
                        && feedback.action == Some(FeedbackAction::RetryPaste)
                })
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let staged_after_rejection = live_plugins.staged_clipboard_count();
        let active_label = cx
            .update(|app| {
                session
                    .view()
                    .read(app)
                    .controller()
                    .context()
                    .map(|context| context.label.clone())
            })
            .unwrap_or_default();
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let matches =
                cx.update(|app| view.read(app).controller().data().context_matches.clone());
            if matches.iter().any(|item| item.id == PLUGIN_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        clear_plugin_result(paths);
        let launcher = session.window().ok_or("P25c8 窗口未打开（执行）")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_for(
            cx,
            session,
            Duration::from_secs(10),
            |_cx, _session| match read_plugin_result(paths) {
                Ok(result)
                    if result.get("kind").and_then(|value| value.as_str()) == Some("image")
                        && result.get("readError").is_none()
                        && result
                            .get("base64")
                            .and_then(|value| value.as_str())
                            .is_some_and(|text| !text.is_empty()) =>
                {
                    Ok(Some(()))
                }
                _ => Ok(None),
            },
        )
        .await?;
        let result = read_plugin_result(paths)?;
        let passed = old_token.is_some()
            && new_token.is_some()
            && old_token != new_token
            && staged_after_rejection == 1
            && clipboard.reads() == reads_before_old + 2
            && result.get("kind").and_then(|value| value.as_str()) == Some("image")
            && result.get("readError").is_none()
            && result
                .get("base64")
                .and_then(|value| value.as_str())
                .is_some_and(|text| !text.is_empty());
        let detail = format!(
            "old_token={old_token:?} new_token={new_token:?} staged={staged_after_rejection} reads={} label={active_label:?}",
            clipboard.reads()
        );
        clear_plugin_result(paths);
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| view.clear_context(cx));
        });
        pump(cx, session, 2).await?;
        Ok((passed, detail))
    }

    /// 文件/图片与显式剪贴板上下文阶段：拆为独立异步函数，避免调试构建下单一大
    /// future 的轮询栈帧叠加超过默认主线程栈；返回恢复前暂存图片计数供后续断言。
    #[allow(clippy::too_many_arguments)]
    async fn run_file_and_clipboard_context_checks(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        checks: &mut Vec<Check>,
        settings: WindowHandle<SettingsView>,
        clipboard: &Arc<MockClipboard>,
        live_plugins: &Arc<LivePlugins>,
        paths: &StoragePaths,
        root: &Path,
        file_path: &Path,
        second_file_path: &Path,
        image_path: &Path,
        icon_bytes: &[u8],
        runba_exe: &Path,
        profile: &str,
    ) -> Result<usize, String> {
        // 8. 文件/图片受控上下文：拖入文本文件与显式图片上下文，脚本只拿句柄读取，不暴露路径。
        mark("file-image-context");
        dispatch_key(cx, settings, "escape", None, false, false, false)?;
        wait_until(cx, session, Duration::from_secs(10), |session| {
            session.settings_view_entity().is_none()
                && session.window().is_some()
                && session.status().visible
        })
        .await?;
        pump(cx, session, 4).await?;
        let view = session.view().clone();
        mark("file-drop-paths");
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.drop_paths(std::slice::from_ref(&file_path), cx);
            });
        });
        mark("file-context-match");
        wait_for(cx, session, Duration::from_secs(10), |cx, _session| {
            let matches =
                cx.update(|app| view.read(app).controller().data().context_matches.clone());
            if matches.iter().any(|item| item.id == PLUGIN_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 2).await?;
        mark("file-execute");
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        mark("file-result");
        wait_for(cx, session, Duration::from_secs(10), |_cx, _session| {
            let result = match read_plugin_result(paths) {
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
        })
        .await?;
        // 读取插件执行后的结果（上面 wait_for 返回前资源可能已清理；用存储直接核对与路径泄露）。
        let file_result = read_plugin_result(paths)?;
        let file_json = file_result
            .get("contextJson")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let file_context_json: serde_json::Value =
            serde_json::from_str(file_json).unwrap_or(serde_json::Value::Null);
        let file_origin = file_context_json
            .get("handle")
            .and_then(|handle| handle.get("origin"))
            .and_then(|origin| origin.as_str())
            .unwrap_or_default();
        let file_path_leaked = file_json.contains("secret-folder")
            || file_json.contains(&root.to_string_lossy().to_string());
        record(
            checks,
            "file_context_issued_as_handle_without_path",
            file_result.get("kind").and_then(|v| v.as_str()) == Some("file")
                && file_result.get("hasHandle").and_then(|v| v.as_bool()) == Some(true)
                && file_result.get("handleKind").and_then(|v| v.as_str()) == Some("file")
                && file_result.get("name").and_then(|v| v.as_str()) == Some("p21-note.txt")
                && file_result.get("text").and_then(|v| v.as_str()) == Some("p21-file-content")
                && file_result.get("clipboard").and_then(|v| v.as_str()) == Some("unsupported")
                && file_origin == "drop"
                && !file_path_leaked,
            format!(
                "result={file_result} origin={file_origin} path_leaked={file_path_leaked} explicit_resources={}",
                session
                    .live_plugins()
                    .map(|live| live.explicit_resource_count())
                    .unwrap_or(0)
            ),
        );
        wait_until(cx, session, Duration::from_secs(10), |session| {
            !session.status().visible
        })
        .await?;
        mark("file-reopen");
        reopen_launcher(cx, session, runba_exe, profile).await?;
        pump(cx, session, 4).await?;
        // 清空上下文并显式设置图片上下文。
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, session, 2).await?;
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
        wait_for(cx, session, Duration::from_secs(10), |cx, _session| {
            let matches =
                cx.update(|app| view.read(app).controller().data().context_matches.clone());
            if matches.iter().any(|item| item.id == PLUGIN_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 2).await?;
        mark("image-execute");
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        mark("image-result");
        wait_for(
            cx,
            session,
            Duration::from_secs(10),
            |_cx, _session| match read_plugin_result(paths) {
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
        let image_result = read_plugin_result(paths)?;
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
        let image_context_json: serde_json::Value =
            serde_json::from_str(image_json).unwrap_or(serde_json::Value::Null);
        let image_origin = image_context_json
            .get("handle")
            .and_then(|handle| handle.get("origin"))
            .and_then(|origin| origin.as_str())
            .unwrap_or_default();
        let image_path_leaked = image_json.contains("p21-image.png\\")
            || image_json.contains("p21-image.png/")
            || image_json.contains(&root.to_string_lossy().to_string());
        record(
            checks,
            "image_context_issued_as_handle_without_path",
            image_result.get("kind").and_then(|v| v.as_str()) == Some("image")
                && image_result.get("hasHandle").and_then(|v| v.as_bool()) == Some(true)
                && image_result.get("handleKind").and_then(|v| v.as_str()) == Some("image")
                && image_result.get("name").and_then(|v| v.as_str()) == Some("p21-image.png")
                && !decoded.is_empty()
                && decoded.len() <= icon_bytes.len()
                && decoded.as_slice() == &icon_bytes[..decoded.len()]
                && image_result.get("clipboard").and_then(|v| v.as_str()) == Some("unsupported")
                && image_origin == "drop"
                && !image_path_leaked,
            format!(
                "kind={:?} handle={:?} origin={image_origin} decoded_len={} truncated={:?} clipboard={:?} path_leaked={image_path_leaked}",
                image_result.get("kind"),
                image_result.get("handleKind"),
                decoded.len(),
                image_result.get("truncated"),
                image_result.get("clipboard")
            ),
        );
        wait_until(cx, session, Duration::from_secs(10), |session| {
            !session.status().visible
        })
        .await?;
        reopen_launcher(cx, session, runba_exe, profile).await?;
        pump(cx, session, 4).await?;
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, session, 2).await?;

        // 8b. 显式 Ctrl+V 文本/文件/多文件/图片上下文：内存替身读取，选中动作签发的
        // 句柄可读，标签/反馈/插件 Context 不泄露路径或图片字节；不触碰真实剪贴板。
        mark("clipboard-paste-file");
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        clipboard.set_files(vec![clipboard_file(file_path)]);
        let reads_before_file_paste = clipboard.reads();
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        let file_paste_feedback = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let context = cx.update(|app| view.read(app).controller().context().cloned());
            let feedback = launcher_feedback(cx, session);
            if context.as_ref().is_some_and(|context| {
                context.kind == ContextKind::File && context.label == "p21-note.txt"
            }) && feedback.as_ref().is_some_and(|feedback| {
                feedback.kind == FeedbackKind::Success
                    && feedback.action == Some(FeedbackAction::UndoPaste)
            }) {
                Ok(feedback)
            } else {
                Ok(None)
            }
        })
        .await?;
        let file_paste_context = cx
            .update(|app| {
                let view = session.view().clone();
                let view = view.read(app);
                view.controller().context().cloned()
            })
            .ok_or_else(|| "文件剪贴板粘贴缺少上下文".to_owned())?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let matches =
                cx.update(|app| view.read(app).controller().data().context_matches.clone());
            if matches.iter().any(|item| item.id == PLUGIN_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 2).await?;
        clear_plugin_result(paths);
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_for(
            cx,
            session,
            Duration::from_secs(10),
            |_cx, _session| match read_plugin_result(paths) {
                Ok(result)
                    if result.get("kind").and_then(|v| v.as_str()) == Some("file")
                        && result.get("readError").is_none()
                        && result.get("text").and_then(|v| v.as_str())
                            == Some("p21-file-content") =>
                {
                    Ok(Some(()))
                }
                _ => Ok(None),
            },
        )
        .await?;
        let file_paste_result = read_plugin_result(paths)?;
        let file_paste_json = file_paste_result
            .get("contextJson")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let file_paste_context_json: serde_json::Value =
            serde_json::from_str(file_paste_json).unwrap_or(serde_json::Value::Null);
        let file_paste_origin = file_paste_context_json
            .get("handle")
            .and_then(|handle| handle.get("origin"))
            .and_then(|origin| origin.as_str())
            .unwrap_or_default();
        let file_paste_path_leaked = file_paste_json.contains("secret-folder")
            || file_paste_json.contains(&root.to_string_lossy().to_string());
        let file_paste_detail = file_paste_feedback.detail.as_deref().unwrap_or("");
        record(
            checks,
            "clipboard_ctrl_v_file_paste_issues_readable_handle_without_path",
            clipboard.reads() == reads_before_file_paste + 1
                && file_paste_context.kind == ContextKind::File
                && file_paste_context.label == "p21-note.txt"
                && !file_paste_context.label.contains("secret-folder")
                && file_paste_context.origin_paths == vec![file_path.to_string_lossy().to_string()]
                && !file_paste_detail.contains("secret-folder")
                && !file_paste_detail.contains(&root.to_string_lossy().to_string())
                && file_paste_result.get("kind").and_then(|v| v.as_str()) == Some("file")
                && file_paste_result.get("hasHandle").and_then(|v| v.as_bool()) == Some(true)
                && file_paste_result.get("handleKind").and_then(|v| v.as_str()) == Some("file")
                && file_paste_result.get("name").and_then(|v| v.as_str()) == Some("p21-note.txt")
                && file_paste_result.get("text").and_then(|v| v.as_str())
                    == Some("p21-file-content")
                && file_paste_origin == "clipboard"
                && !file_paste_path_leaked
                && clipboard.contexts().iter().any(|(plugin_id, command_id)| {
                    plugin_id == "runba.launcher" && command_id == "paste-text"
                }),
            format!(
                "label={:?} detail_has_path={} origin={file_paste_origin} result={file_paste_result} path_leaked={file_paste_path_leaked} reads={}",
                file_paste_context.label,
                file_paste_detail.contains("secret-folder"),
                clipboard.reads()
            ),
        );
        wait_until(cx, session, Duration::from_secs(10), |session| {
            !session.status().visible
        })
        .await?;
        mark("clipboard-file-reopen");
        reopen_launcher(cx, session, runba_exe, profile).await?;
        pump(cx, session, 4).await?;
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, session, 2).await?;

        mark("clipboard-paste-multi-files");
        clipboard.set_files(vec![
            clipboard_file(file_path),
            clipboard_file(second_file_path),
        ]);
        let reads_before_multi_paste = clipboard.reads();
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        let multi_paste_feedback = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let context = cx.update(|app| view.read(app).controller().context().cloned());
            let feedback = launcher_feedback(cx, session);
            if context.as_ref().is_some_and(|context| {
                context.kind == ContextKind::Files && context.label == "p21-note.txt 等 2 个文件"
            }) && feedback.as_ref().is_some_and(|feedback| {
                feedback.kind == FeedbackKind::Success
                    && feedback.action == Some(FeedbackAction::UndoPaste)
            }) {
                Ok(feedback)
            } else {
                Ok(None)
            }
        })
        .await?;
        let multi_paste_context = cx
            .update(|app| {
                let view = session.view().clone();
                let view = view.read(app);
                view.controller().context().cloned()
            })
            .ok_or_else(|| "多文件剪贴板粘贴缺少上下文".to_owned())?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let matches =
                cx.update(|app| view.read(app).controller().data().context_matches.clone());
            if matches.iter().any(|item| item.id == PLUGIN_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 2).await?;
        clear_plugin_result(paths);
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_for(
            cx,
            session,
            Duration::from_secs(10),
            |_cx, _session| match read_plugin_result(paths) {
                Ok(result)
                    if result.get("kind").and_then(|v| v.as_str()) == Some("files")
                        && result.get("readError").is_none()
                        && result.get("handleCount").and_then(|v| v.as_u64()) == Some(2)
                        && result.get("text").and_then(|v| v.as_str())
                            == Some("p21-file-content|p21-second-content") =>
                {
                    Ok(Some(()))
                }
                _ => Ok(None),
            },
        )
        .await?;
        let multi_paste_result = read_plugin_result(paths)?;
        let multi_paste_json = multi_paste_result
            .get("contextJson")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let multi_names = multi_paste_result
            .get("names")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let multi_paste_context_json: serde_json::Value =
            serde_json::from_str(multi_paste_json).unwrap_or(serde_json::Value::Null);
        let multi_paste_origins: Vec<String> = multi_paste_context_json
            .get("handles")
            .and_then(|handles| handles.as_array())
            .map(|handles| {
                handles
                    .iter()
                    .map(|handle| {
                        handle
                            .get("origin")
                            .and_then(|origin| origin.as_str())
                            .unwrap_or_default()
                            .to_owned()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let multi_paste_detail = multi_paste_feedback.detail.as_deref().unwrap_or("");
        record(
            checks,
            "clipboard_ctrl_v_multi_file_paste_issues_readable_handles_without_path",
            clipboard.reads() == reads_before_multi_paste + 1
                && multi_paste_context.kind == ContextKind::Files
                && multi_paste_context.label == "p21-note.txt 等 2 个文件"
                && multi_paste_context.origin_paths.len() == 2
                && !multi_paste_context.label.contains("secret-folder")
                && !multi_paste_detail.contains("secret-folder")
                && multi_paste_result.get("kind").and_then(|v| v.as_str()) == Some("files")
                && multi_paste_result
                    .get("hasHandle")
                    .and_then(|v| v.as_bool())
                    == Some(true)
                && multi_paste_result
                    .get("handleKind")
                    .and_then(|v| v.as_str())
                    == Some("file")
                && multi_paste_result
                    .get("handleCount")
                    .and_then(|v| v.as_u64())
                    == Some(2)
                && multi_names == vec!["p21-note.txt", "p21-second.txt"]
                && multi_paste_origins == vec!["clipboard", "clipboard"]
                && multi_paste_result.get("text").and_then(|v| v.as_str())
                    == Some("p21-file-content|p21-second-content")
                && !multi_paste_json.contains("secret-folder")
                && !multi_paste_json.contains(&root.to_string_lossy().to_string()),
            format!(
                "label={:?} names={multi_names:?} origins={multi_paste_origins:?} result={multi_paste_result} reads={}",
                multi_paste_context.label,
                clipboard.reads()
            ),
        );
        wait_until(cx, session, Duration::from_secs(10), |session| {
            !session.status().visible
        })
        .await?;
        mark("clipboard-multi-reopen");
        reopen_launcher(cx, session, runba_exe, profile).await?;
        pump(cx, session, 4).await?;
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, session, 2).await?;

        mark("clipboard-paste-image");
        clipboard.set_image("clipboard.png", icon_bytes.to_vec());
        let reads_before_image_paste = clipboard.reads();
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        let image_paste_feedback = wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let context = cx.update(|app| view.read(app).controller().context().cloned());
            let feedback = launcher_feedback(cx, session);
            if context.as_ref().is_some_and(|context| {
                context.kind == ContextKind::Image
                    && context.label.starts_with("剪贴板图片 · ")
                    && context.handle.is_some()
            }) && feedback.as_ref().is_some_and(|feedback| {
                feedback.kind == FeedbackKind::Success
                    && feedback.action == Some(FeedbackAction::UndoPaste)
            }) && live_plugins.staged_clipboard_count() == 1
            {
                Ok(feedback)
            } else {
                Ok(None)
            }
        })
        .await?;
        let image_paste_context = cx
            .update(|app| {
                let view = session.view().clone();
                let view = view.read(app);
                view.controller().context().cloned()
            })
            .ok_or_else(|| "图片剪贴板粘贴缺少上下文".to_owned())?;
        let staged_after_image_paste = live_plugins.staged_clipboard_count();
        let ui_stage_token = image_paste_context.handle.clone().unwrap_or_default();
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let matches =
                cx.update(|app| view.read(app).controller().data().context_matches.clone());
            if matches.iter().any(|item| item.id == PLUGIN_COMMAND) {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        pump(cx, session, 2).await?;
        clear_plugin_result(paths);
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        wait_for(
            cx,
            session,
            Duration::from_secs(10),
            |_cx, _session| match read_plugin_result(paths) {
                Ok(result)
                    if result.get("kind").and_then(|v| v.as_str()) == Some("image")
                        && result.get("readError").is_none()
                        && result.get("base64").and_then(|v| v.as_str()).is_some() =>
                {
                    Ok(Some(()))
                }
                _ => Ok(None),
            },
        )
        .await?;
        let image_paste_result = read_plugin_result(paths)?;
        let image_paste_decoded = image_paste_result
            .get("base64")
            .and_then(|v| v.as_str())
            .map(|text| {
                base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let image_paste_json_text = image_paste_result
            .get("contextJson")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let image_paste_json: serde_json::Value =
            serde_json::from_str(image_paste_json_text).unwrap_or(serde_json::Value::Null);
        let plugin_image_handle_id = image_paste_json
            .get("handle")
            .and_then(|handle| handle.get("id"))
            .and_then(|id| id.as_str())
            .unwrap_or_default()
            .to_owned();
        let plugin_image_origin = image_paste_json
            .get("handle")
            .and_then(|handle| handle.get("origin"))
            .and_then(|origin| origin.as_str())
            .unwrap_or_default()
            .to_owned();
        let image_paste_detail = image_paste_feedback.detail.as_deref().unwrap_or("");
        let image_path_leaked = image_paste_json_text.contains("secret-folder")
            || image_paste_json_text.contains(&root.to_string_lossy().to_string());
        record(
            checks,
            "clipboard_ctrl_v_image_paste_issues_readable_memory_handle_without_path",
            clipboard.reads() == reads_before_image_paste + 1
                && staged_after_image_paste == 1
                && !ui_stage_token.is_empty()
                && image_paste_context.label.starts_with("剪贴板图片 · ")
                && !image_paste_context.label.contains("clipboard-stage")
                && !image_paste_detail.contains("secret-folder")
                && image_paste_result.get("kind").and_then(|v| v.as_str()) == Some("image")
                && image_paste_result
                    .get("hasHandle")
                    .and_then(|v| v.as_bool())
                    == Some(true)
                && image_paste_result
                    .get("handleKind")
                    .and_then(|v| v.as_str())
                    == Some("image")
                && image_paste_result.get("name").and_then(|v| v.as_str()) == Some("clipboard.png")
                && !image_paste_decoded.is_empty()
                && image_paste_decoded.len() <= icon_bytes.len()
                && image_paste_decoded.as_slice() == &icon_bytes[..image_paste_decoded.len()]
                && !plugin_image_handle_id.is_empty()
                && plugin_image_handle_id != ui_stage_token
                && plugin_image_origin == "clipboard"
                && image_paste_result.get("clipboard").and_then(|v| v.as_str())
                    == Some("unsupported")
                && !image_path_leaked,
            format!(
                "label={:?} staged={staged_after_image_paste} stage_vs_handle={} origin={plugin_image_origin} decoded_len={} result={image_paste_result} path_leaked={image_path_leaked}",
                image_paste_context.label,
                plugin_image_handle_id != ui_stage_token,
                image_paste_decoded.len()
            ),
        );
        wait_until(cx, session, Duration::from_secs(10), |session| {
            !session.status().visible
        })
        .await?;
        mark("clipboard-image-reopen");
        reopen_launcher(cx, session, runba_exe, profile).await?;
        pump(cx, session, 4).await?;
        let view = session.view().clone();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, session, 2).await?;

        // 新文本粘贴成功替换旧上下文时必须回收旧图片暂存；退出/恢复清空全部句柄与暂存。
        mark("clipboard-image-replace");
        clipboard.set_text(Some("p21-replace-clipboard-image"));
        let reads_before_replace = clipboard.reads();
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let input = cx.update(|app| {
                view.read(app)
                    .controller()
                    .context()
                    .map(|context| context.input.clone())
            });
            let feedback = launcher_feedback(cx, session);
            if input.as_deref() == Some("p21-replace-clipboard-image")
                && feedback.as_ref().is_some_and(|feedback| {
                    feedback.kind == FeedbackKind::Success
                        && feedback.action == Some(FeedbackAction::UndoPaste)
                })
                && live_plugins.staged_clipboard_count() == 0
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let staged_after_replace = live_plugins.staged_clipboard_count();
        record(
            checks,
            "clipboard_new_paste_clears_replaced_image_stage",
            clipboard.reads() == reads_before_replace + 1 && staged_after_replace == 0,
            format!(
                "reads={} staged_after_replace={staged_after_replace}",
                clipboard.reads()
            ),
        );
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, session, 2).await?;
        let (stale_stage_passed, stale_stage_detail) =
            Box::pin(run_queued_stale_paste_image_stage_regression(
                cx,
                session,
                clipboard,
                live_plugins,
                paths,
            ))
            .await?;
        record(
            checks,
            "queued_stale_text_paste_preserves_active_image_stage",
            stale_stage_passed,
            stale_stage_detail,
        );
        // 插件命令执行后启动器会隐藏；重新打开再做恢复前暂存检查。
        if session.window().is_none() {
            mark("clipboard-image-reopen-after-stale-regression");
            reopen_launcher(cx, session, runba_exe, profile).await?;
            pump(cx, session, 4).await?;
        }
        // 再粘贴一张图片并保留到数据库恢复，验证恢复/退出路径清空未消费暂存与句柄。
        clipboard.set_image("clipboard.png", icon_bytes.to_vec());
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "v", None, true, false, false)?;
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let view = session.view().clone();
            let has_image = cx.update(|app| {
                view.read(app)
                    .controller()
                    .context()
                    .is_some_and(|context| context.kind == ContextKind::Image)
            });
            if has_image && live_plugins.staged_clipboard_count() == 1 {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await?;
        let staged_before_restore = live_plugins.staged_clipboard_count();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.clear_context(cx);
            });
        });
        pump(cx, session, 2).await?;

        Ok(staged_before_restore)
    }

    /// 自定义关键词带参数时也必须直接命中上组首项，实际选中后才派发回车。
    /// 同时检查下组没有同名伪动作，防止把匹配动作误当成自定义命令执行。
    async fn execute_custom_query(
        cx: &mut AsyncApp,
        session: &mut LauncherRuntime,
        query: &str,
        id: &str,
    ) -> Result<(), String> {
        set_query(cx, session, query).await?;
        let selected = format!("results:{id}");
        wait_for(cx, session, Duration::from_secs(10), |cx, session| {
            let found = session.current_search().is_some_and(|search| {
                search.query == query
                    && search.results.first().is_some_and(|hit| hit.item.id == id)
                    && !search.matches.iter().any(|item| item.id == id)
            });
            let ready = found
                && cx.update(|app| {
                    session.view().read(app).controller().selected_key() == Some(selected.as_str())
                });
            Ok(ready.then_some(()))
        })
        .await
        .map_err(|error| format!("等待自定义命令 {id} 选中：{error}"))?;
        let launcher = session.window().ok_or("启动器窗口未打开")?;
        dispatch_key(cx, launcher, "enter", None, false, false, false)?;
        Ok(())
    }

    /// 自定义动作只按稳定 ID 累计使用频次，检查全部同 ID 记录，避免旧的空查询掩盖新泄露。
    fn custom_usage_recorded(session: &LauncherRuntime, id: &str) -> bool {
        let state = session.state();
        state.recent_ids.iter().any(|recent| recent == id)
            && state.history.iter().any(|event| event.id == id)
            && state
                .history
                .iter()
                .filter(|event| event.id == id)
                .all(|event| event.query.is_none())
    }

    /// 私有桌面闭环覆盖自定义命令、网址、模板及恢复后的同一条键盘执行路径。
    /// 分别核对执行端的完整参数与历史中的无正文记录，防止靠丢弃参数通过隐私检查。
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
        let second_file_path = file_dir.join("p21-second.txt");
        fs::write(&second_file_path, b"p21-second-content")
            .map_err(|error| format!("写第二个文本样例失败：{error}"))?;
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
                    "accepts": ["file", "files", "image", "text"],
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
  var handles = ctx.handles || [];
  var out = {
    kind: ctx.kind || "",
    hasHandle: !!(handle && handle.id),
    handleCount: handles.length,
    handleKind: handle && handle.kind ? handle.kind : (handles[0] && handles[0].kind ? handles[0].kind : ""),
    name: handle && handle.name ? handle.name : (handles[0] && handles[0].name ? handles[0].name : ""),
    names: handles.map(function (h) { return h && h.name ? h.name : ""; }),
    contextJson: JSON.stringify(ctx)
  };
  try {
    if (ctx.kind === "image") {
      var img = await globalThis.runbaHost.call("files.readBytes", { handleId: handle.id, maxBytes: 64 });
      out.base64 = img.base64;
      out.truncated = !!img.truncated;
      out.size = img.size;
    } else if (ctx.kind === "files") {
      var texts = [];
      for (var i = 0; i < handles.length; i++) {
        var item = await globalThis.runbaHost.call("files.readText", { handleId: handles[i].id, maxBytes: 4096 });
        texts.push(item.text);
      }
      out.hasHandle = handles.length > 0;
      out.text = texts.join("|");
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
        // 并发验收/基准会占用 F6–F12 热键，本私有桌面验收使用未占用的 F3/F4 验证同一路径。
        let shortcut = "Ctrl+Alt+Shift+F3";
        let session_config = SessionConfig {
            profile: profile.clone(),
            shortcut: shortcut.to_owned(),
            show_on_start: true,
            logical_width: 800.0,
            logical_height: 560.0,
            product_version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        // 主界面复制/粘贴使用注入的内存剪贴板替身；插件受控绑定仍是 Test 拒绝端口，
        // 因此本验收不会读写真实系统剪贴板，也能验证成功、失败与重试的真实后端调用。
        let clipboard = Arc::new(MockClipboard::new());
        let live_plugins = Arc::new(LivePlugins::new());
        live_plugins.set_host_clipboard_for_testing(clipboard.clone());
        let options = LauncherStartOptions {
            session: session_config,
            show_when_ready: true,
            storage_paths: paths.clone(),
            index_config: IndexConfig::only_directories([apps.clone()]),
            refresh_interval: Duration::from_secs(30),
            theme: ThemeKind::Dark,
            integration: live_plugins.clone(),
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
        mark("import-plugin");
        let permissions = import_in_center(cx, &mut session, center, package).await?;
        mark("confirm-plugin");
        confirm_in_center(cx, &mut session, center).await?;
        mark("wait-plugin-active");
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
        mark("close-plugin-center");
        close_center_via_button(cx, &mut session, center).await?;
        record(
            &mut checks,
            "plugin_center_closes_after_modal_dismiss_render_and_launcher_ready",
            session.plugin_center_window().is_none()
                && session.window().is_some()
                && session.status().visible,
            format!(
                "center_closed={} launcher_window={} visible={} frame_barrier=passed",
                session.plugin_center_window().is_none(),
                session.window().is_some(),
                session.status().visible
            ),
        );

        run_clipboard_paste_checks(
            cx,
            &mut session,
            &mut checks,
            &clipboard,
            runba_exe,
            &profile,
        )
        .await?;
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
        // 当前实际全局键（避开并发测试可能占用的 F6–F12），再测试独立快捷键与失败回滚。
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

        // 4. 从主窗口条目菜单“设置独立快捷键…”进入现有设置页，按名称定位条目后保存；
        // 随后通过真实 WM_HOTKEY 投递验证原生快捷键闭环。
        mark("shortcut-menu-opens-settings");
        let custom_target_id = read_view(cx, settings, |view| {
            view.available_targets()
                .into_iter()
                .find(|target| target.name == "P21 工具")
                .map(|target| target.id)
                .ok_or_else(|| "候选列表缺少 P21 工具".to_owned())
        })?;
        // 4a. 设置窗口已存在时：先用真实 toggle 显示启动器，再从条目菜单请求独立快捷键，
        // 设置窗口必须被置前激活并切到目标条目，避免已有窗口时点击看似无响应。
        mark("shortcut-existing-window");
        reopen_launcher(cx, &mut session, runba_exe, &profile).await?;
        pump(cx, &mut session, 2).await?;
        trigger_item_menu_action(
            cx,
            &mut session,
            "p21cmd",
            "user:custom:1",
            "设置独立快捷键…",
        )
        .await?;
        let existing_shortcut_settings = session
            .settings_view_window()
            .ok_or_else(|| "已有设置窗口在请求后丢失".to_owned())?;
        wait_for(cx, &mut session, Duration::from_secs(10), |cx, _session| {
            let (page, target_field) = read_view(cx, existing_shortcut_settings, |view| {
                Ok((view.page(), view.field_text(FieldId::ItemId).to_owned()))
            })?;
            let active = with_window(cx, existing_shortcut_settings, |window, _| {
                window.is_window_active()
            })?;
            if page == SettingsPage::Shortcuts && target_field == custom_target_id && active {
                Ok(Some(active))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "existing_settings_window_is_activated_and_routes_shortcut_request",
            session.settings_view_window().is_some()
                && read_view(cx, existing_shortcut_settings, |view| {
                    Ok(view.page() == SettingsPage::Shortcuts
                        && view.field_text(FieldId::ItemId) == custom_target_id)
                })?
                && with_window(cx, existing_shortcut_settings, |window, _| {
                    window.is_window_active()
                })?,
            format!(
                "page={:?} target={:?} active={}",
                read_view(cx, existing_shortcut_settings, |view| Ok(view.page()))?,
                read_view(cx, existing_shortcut_settings, |view| {
                    Ok(view.field_text(FieldId::ItemId).to_owned())
                })?,
                with_window(cx, existing_shortcut_settings, |window, _| {
                    window.is_window_active()
                })?
            ),
        );
        let settings_focused = read_view(cx, settings, |view| Ok(view.focused_field()))?;
        if settings_focused.is_some() {
            dispatch_key(cx, settings, "escape", None, false, false, false)?;
            pump(cx, &mut session, 1).await?;
        }
        dispatch_key(cx, settings, "escape", None, false, false, false)?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.settings_view_entity().is_none()
                && session.window().is_some()
                && session.status().visible
        })
        .await?;
        pump(cx, &mut session, 4).await?;
        trigger_item_menu_action(
            cx,
            &mut session,
            "p21cmd",
            "user:custom:1",
            "设置独立快捷键…",
        )
        .await?;
        wait_until(cx, &mut session, Duration::from_secs(15), |session| {
            session.settings_view_window().is_some()
        })
        .await?;
        let shortcut_settings = session
            .settings_view_window()
            .ok_or_else(|| "条目菜单未打开设置窗口".to_owned())?;
        pump(cx, &mut session, 4).await?;
        let (shortcut_page, shortcut_target_field, shortcut_focused, shortcut_notice) =
            wait_for(cx, &mut session, Duration::from_secs(10), |cx, _session| {
                let snapshot = read_view(cx, shortcut_settings, |view| {
                    Ok((
                        view.page(),
                        view.field_text(FieldId::ItemId).to_owned(),
                        view.focused_field(),
                        view.notice().map(|notice| {
                            (notice.kind, notice.title.clone(), notice.message.clone())
                        }),
                    ))
                })?;
                if snapshot.0 == SettingsPage::Shortcuts
                    && snapshot.1 == custom_target_id
                    && snapshot.2 == Some(FieldId::ItemShortcut)
                    && snapshot.3.is_some()
                {
                    Ok(Some(snapshot))
                } else {
                    Ok(None)
                }
            })
            .await?;
        record(
            &mut checks,
            "item_menu_shortcut_opens_settings_with_target_preselected",
            shortcut_page == SettingsPage::Shortcuts
                && custom_target_id == "custom:1"
                && shortcut_target_field == custom_target_id
                && shortcut_focused == Some(FieldId::ItemShortcut)
                && shortcut_notice
                    .as_ref()
                    .is_some_and(|notice| notice.0 == NoticeKind::Info)
                && session.settings_view_window().is_some(),
            format!(
                "page={shortcut_page:?} target_field={shortcut_target_field:?} focused={shortcut_focused:?} notice={:?}",
                shortcut_notice
                    .as_ref()
                    .map(|notice| (&notice.0, &notice.1))
            ),
        );
        mark("add-item-shortcut");
        update_view(cx, shortcut_settings, |view, _window, cx| {
            view.set_field_text(FieldId::ItemShortcut, "Ctrl+Alt+Shift+F4", cx);
            view.add_item_shortcut_from_fields(cx);
        })?;
        let (notice_shortcut, state_shortcut) =
            wait_settings_idle(cx, &mut session, shortcut_settings).await?;
        record(
            &mut checks,
            "independent_shortcut_saved_and_registered",
            notice_shortcut
                .as_ref()
                .is_some_and(|n| n.0 == NoticeKind::Success)
                && custom_target_id == "custom:1"
                && state_shortcut.shortcut.item_shortcuts.iter().any(|item| {
                    item.item_id == custom_target_id && item.shortcut == "Ctrl+Alt+Shift+F4"
                }),
            format!(
                "target_id={custom_target_id:?} item_shortcuts={:?} notice={:?}",
                state_shortcut.shortcut.item_shortcuts,
                notice_shortcut
                    .as_ref()
                    .map(|notice| format!("{:?}:{}:{}", notice.0, notice.1, notice.2))
            ),
        );
        let settings = shortcut_settings;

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

        let staged_before_restore = run_file_and_clipboard_context_checks(
            cx,
            &mut session,
            &mut checks,
            settings,
            &clipboard,
            &live_plugins,
            &paths,
            root,
            &file_path,
            &second_file_path,
            &image_path,
            icon_bytes,
            runba_exe,
            &profile,
        )
        .await?;
        // 9. 自定义命令真实执行（命令/网址/模板）与独立快捷键真实 WM_HOTKEY 触发。
        mark("execute-custom-command");
        execute_custom_query(cx, &mut session, "p21cmd alpha beta", "user:custom:1").await?;
        let command_action = wait_action(cx, &mut session, |action| {
            matches!(
                action,
                SystemAction::RunCommand { program, args }
                    if program == "p21-tool" && args == &["--flag".to_owned(), "alpha beta".to_owned()]
            )
        })
        .await?;
        wait_until(cx, &mut session, Duration::from_secs(10), |session| {
            session.window().is_none()
                && !session.status().visible
                && session
                    .state()
                    .recent_ids
                    .iter()
                    .any(|id| id == "user:custom:1")
        })
        .await?;
        // 即使参数被误写到其他条目的 ID 或查询中，也必须让本次验收失败。
        let args_absent = session.state().history.iter().all(|event| {
            !event.id.contains("alpha beta")
                && event
                    .query
                    .as_deref()
                    .is_none_or(|query| !query.contains("alpha beta"))
        });
        let usage_recorded = custom_usage_recorded(&session, "user:custom:1");
        record(
            &mut checks,
            "custom_command_executes_structured_args",
            matches!(command_action, SystemAction::RunCommand { .. })
                && usage_recorded
                && args_absent,
            format!(
                "usage_recorded={usage_recorded} args_absent={args_absent} history_len={}",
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
                && custom_usage_recorded(&session, "user:custom:1")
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
        execute_custom_query(cx, &mut session, "p21web hello world", "user:custom:2").await?;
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
        execute_custom_query(cx, &mut session, "p21txt hi", "user:custom:3").await?;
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
                && matches!(template_action, SystemAction::WriteClipboard(_))
                && custom_usage_recorded(&session, "user:custom:2")
                && custom_usage_recorded(&session, "user:custom:3"),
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

        // 清除搜索历史：验证共享设置事务落盘后，主窗口历史/最近在无设置窗口事件时
        // 也能通过副作用队列立即收敛，不再把旧内存状态写回数据库。
        mark("clear-history");
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Privacy, cx);
            view.clear_search_history(cx);
        })?;
        let (history_notice, _) = wait_settings_idle(cx, &mut session, settings).await?;
        pump(cx, &mut session, 4).await?;
        let data_after_clear =
            cx.update(|app| session.view().read(app).controller().data().clone());
        let history_notice_ok = history_notice
            .as_ref()
            .is_some_and(|(kind, _, _)| *kind == NoticeKind::Success);
        record(
            &mut checks,
            "history_clear_updates_persisted_and_launcher_state",
            history_notice_ok
                && !state_recent.is_empty()
                && session.state().recent_ids.is_empty()
                && session.state().history.is_empty()
                && data_after_clear.recent.is_empty(),
            format!(
                "notice={} stored_recent={} stored_history={} data_recent={} prior_recent={}",
                history_notice_ok,
                session.state().recent_ids.len(),
                session.state().history.len(),
                data_after_clear.recent.len(),
                state_recent.len()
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

        // 设置异步写入期间点击恢复备份必须在界面就地拒绝，不发射恢复事件、不替换数据库。
        mark("restore-busy-guard");
        update_view(cx, settings, |view, _window, cx| {
            view.select_page(SettingsPage::Config, cx);
            view.create_backup(cx);
            view.request_restore_backup(backup.path.clone(), cx);
        })?;
        let (busy_seen, busy_notice_kind, busy_notice_title) = read_view(cx, settings, |view| {
            Ok((
                view.busy(),
                view.notice().map(|notice| notice.kind),
                view.notice().map(|notice| notice.title.clone()),
            ))
        })?;
        let _ = wait_settings_idle(cx, &mut session, settings).await?;
        record(
            &mut checks,
            "restore_backup_rejected_while_settings_busy",
            busy_seen
                && busy_notice_kind == Some(NoticeKind::Warning)
                && matches!(
                    busy_notice_title.as_deref(),
                    Some("暂不能恢复备份" | "Cannot restore yet")
                )
                && session.settings_view_window().is_some()
                && read_view(cx, settings, |view| Ok(view.page() == SettingsPage::Config))?,
            format!(
                "busy={busy_seen} notice={busy_notice_kind:?}:{busy_notice_title:?} settings_open={}",
                session.settings_view_window().is_some()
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
        let restored_staged = live_plugins.staged_clipboard_count();
        let restored_resources = live_plugins.explicit_resource_count();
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
                    .any(|item| item.title == "P21 Extra App")
                && staged_before_restore == 1
                && restored_staged == 0
                && restored_resources == 0,
            format!(
                "theme={restored_theme:?} width={restored_width} columns={restored_columns} font={restored_font} motion={restored_motion} lang={restored_lang_launcher:?} custom={} dirs={:?} catalog={} staged_before_restore={staged_before_restore} restored_staged={restored_staged} restored_resources={restored_resources}",
                restored_state.custom.entries.len(),
                restored_state.search.index_directories,
                session.catalog().len()
            ),
        );

        // 别名保存与设置页事务共用同一操作锁：主窗口改别名后立即保存另一分组，
        // 两者必须合并持久化，不能互相覆盖丢失字段。
        mark("alias-settings-merge");
        let auth_before_dev = restored_engine
            .manager()
            .authorization(PLUGIN_ID)
            .map_err(|error| format!("读取开发者模式前授权失败：{}", error.message()))?;
        session
            .set_alias("user:custom:1", Some("p21after"))
            .map_err(|reason| format!("恢复后设置别名失败：{reason}"))?;
        update_view(cx, new_settings, |view, _window, cx| {
            view.select_page(SettingsPage::Plugins, cx);
            view.set_developer_mode(true, cx);
        })?;
        let (_, merged_settings) = wait_settings_idle(cx, &mut session, new_settings).await?;
        let persisted = wait_for(cx, &mut session, Duration::from_secs(10), |_cx, session| {
            let Some(service) = session
                .live_plugins()
                .and_then(|live| live.settings_service())
            else {
                return Ok(None);
            };
            let Ok(state) = service.load() else {
                return Ok(None);
            };
            let alias_ok = state
                .custom
                .aliases
                .iter()
                .any(|binding| binding.item_id == "custom:1" && binding.alias == "p21after");
            if alias_ok && state.plugins.developer_mode {
                Ok(Some(state))
            } else {
                Ok(None)
            }
        })
        .await?;
        record(
            &mut checks,
            "alias_persist_and_settings_update_merge_in_live_host",
            merged_settings.plugins.developer_mode
                && persisted.plugins.developer_mode
                && persisted
                    .custom
                    .aliases
                    .iter()
                    .any(|binding| binding.item_id == "custom:1" && binding.alias == "p21after")
                && session
                    .state()
                    .aliases
                    .get("user:custom:1")
                    .map(String::as_str)
                    == Some("p21after"),
            format!(
                "developer_mode={} aliases={:?} state_alias={:?}",
                persisted.plugins.developer_mode,
                persisted.custom.aliases,
                session.state().aliases.get("user:custom:1")
            ),
        );

        let debug_plugins = read_view(cx, new_settings, |view| Ok(view.plugins().to_vec()))?;
        let auth_after_dev = restored_engine
            .manager()
            .authorization(PLUGIN_ID)
            .map_err(|error| format!("读取开发者模式后授权失败：{}", error.message()))?;
        let debug_plugin = debug_plugins
            .iter()
            .find(|plugin| plugin.plugin_id == PLUGIN_ID);
        record(
            &mut checks,
            "developer_mode_shows_readonly_plugin_debug_details",
            merged_settings.plugins.developer_mode
                && auth_after_dev == auth_before_dev
                && debug_plugin.is_some_and(|plugin| {
                    plugin.runtime == "script"
                        && plugin.commands.iter().any(|command| {
                            command.command_id == "read"
                                && command.stable_key == format!("{PLUGIN_ID}:read")
                                && command.mode == "action"
                                && command.permissions.iter().any(|item| item == "storage")
                        })
                }),
            format!(
                "developer_mode={} auth_unchanged={} plugin={:?}",
                merged_settings.plugins.developer_mode,
                auth_after_dev == auth_before_dev,
                debug_plugin.map(|plugin| {
                    (
                        plugin.runtime.as_str(),
                        plugin
                            .commands
                            .iter()
                            .map(|command| command.command_id.clone())
                            .collect::<Vec<_>>(),
                    )
                })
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
        execute_custom_query(cx, &mut session, "p21cmd after-restore", "user:custom:1").await?;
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
        let staged_after_shutdown = live_plugins.staged_clipboard_count();
        let resources_after_shutdown = live_plugins.explicit_resource_count();
        record(
            &mut checks,
            "session_shutdown_cleans_workers_and_resources",
            shutdown.cleanup.ui_closed
                && shutdown.cleanup.hotkey_unregistered
                && shutdown.cleanup.ipc_stopped
                && shutdown.cleanup.mutex_released
                && shutdown.host_error.is_none()
                && engine_before_shutdown.script_runtime().worker_count() == 0
                && staged_after_shutdown == 0
                && resources_after_shutdown == 0,
            format!(
                "ui_closed={} hotkey={} ipc={} mutex={} host_error={:?} workers={} staged={staged_after_shutdown} resources={resources_after_shutdown}",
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
