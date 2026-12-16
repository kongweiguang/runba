// @author kongweiguang

//! P25j 真实桌面交互验收：在独立 Windows 私有桌面启动真实 `LauncherRuntime` 与
//! `LivePlugins`，用磁盘测试插件驱动脚本 window.hide / window.detach、脚本与 NSH
//! command.invoke，并核对主线程受理、真实目标执行与实例回收。
//!
//! 仅创建 RunbaP25j-* 私有桌面与系统临时隔离目录；不切换/抓取用户桌面，不访问
//! 真实剪贴板、网络、用户数据、系统配置或提权。失败时子进程退出码非零，由父测试
//! 清理私有桌面与临时目录。

#![cfg(windows)]

use std::ffi::{OsStr, c_void};
use std::fs;
use std::io::{Cursor, Write};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{
    AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, point, px,
};
use runba_desktop::launcher::{
    LauncherRuntime, LauncherStartOptions, LivePlugins, PluginCallResult, PluginIntegration,
};
use runba_infrastructure::{StorageEnvironment, StoragePaths};
use runba_launcher_view::ThemeKind;
use runba_nsh_runtime::NshStopReason;
use runba_platform::SessionConfig;
use runba_plugin_manager::PluginState;
use serde_json::{Value, json};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, GetThreadDesktop, GetUserObjectInformationW, HDESK, UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, INFINITE,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW, WaitForSingleObject,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const SOURCE_ID: &str = "dev.runba.p25j.desktop.source";
const TARGET_ID: &str = "dev.runba.p25j.desktop.target";
const NSH_ID: &str = "dev.runba.p25j.desktop.nsh";
const DECLARED_ID: &str = "dev.runba.p25j.desktop.declared";
const PANEL_A_ID: &str = "dev.runba.p25j.desktop.panel-a";
const PANEL_B_ID: &str = "dev.runba.p25j.desktop.panel-b";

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
            backslashes = 0;
            result.push(ch);
        }
    }
    result.extend(std::iter::repeat_n('\\', backslashes * 2));
    result.push('"');
    result
}

/// 读取当前线程桌面名称，确认子进程只在私有桌面运行。
fn current_desktop_name() -> Option<String> {
    // SAFETY: 只读取当前线程桌面名称到自有栈缓冲区。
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

/// 私有桌面句柄包装；子进程退出后关闭桌面，不触碰用户当前桌面。
struct PrivateDesktop {
    name: String,
    handle: isize,
}

impl PrivateDesktop {
    /// 创建唯一命名的私有桌面；只授予当前测试用户访问，不调用 SwitchDesktop。
    fn create() -> Result<Self, String> {
        let name = format!("RunbaP25j-{}", std::process::id());
        let wide_name = wide(&name);
        // SAFETY: 只创建新的桌面对对象，参数为有效 NUL 结尾字符串或空指针。
        let handle = unsafe {
            CreateDesktopW(
                wide_name.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                0x1000_0000,
                ptr::null(),
            )
        };
        if handle.is_null() {
            return Err(format!(
                "创建私有桌面失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self {
            name,
            handle: handle as isize,
        })
    }
}

impl Drop for PrivateDesktop {
    /// 子进程退出后关闭私有桌面；失败时短暂重试一次，不掩盖主断言。
    fn drop(&mut self) {
        for _ in 0..20 {
            // SAFETY: 句柄由本结构独占，且所有子进程已等待退出。
            if unsafe { CloseDesktop(self.handle as HDESK) } != 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        eprintln!("关闭私有桌面 {} 失败", self.name);
    }
}

/// 在私有桌面上重启当前测试二进制的子进程；输出重定向到临时文件便于失败诊断。
fn spawn_child_on_desktop(
    desktop: &PrivateDesktop,
    root: &Path,
    worker: Option<&Path>,
) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|error| format!("获取自身路径失败：{error}"))?;
    let stdout_path = root.join("child.stdout.txt");
    let stderr_path = root.join("child.stderr.txt");
    let stdout_file = fs::File::create(&stdout_path).map_err(|e| e.to_string())?;
    let stderr_file = fs::File::create(&stderr_path).map_err(|e| e.to_string())?;
    let stdin_file = fs::File::open("NUL").map_err(|e| e.to_string())?;
    use std::os::windows::io::AsRawHandle;
    let handles = [
        stdout_file.as_raw_handle() as HANDLE,
        stderr_file.as_raw_handle() as HANDLE,
        stdin_file.as_raw_handle() as HANDLE,
    ];
    for handle in handles {
        // SAFETY: 只标记本函数创建的三个标准句柄可继承。
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err("设置子进程可继承句柄失败".to_owned());
        }
    }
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
    let desktop_wide = wide(&desktop.name);
    // SAFETY: 设置仅由当前测试子进程继承的环境标记与路径。
    unsafe {
        std::env::set_var("RUNBA_P25J_ON_PRIVATE_DESKTOP", "1");
        std::env::set_var("RUNBA_P25J_ROOT", root);
        if let Some(worker) = worker {
            std::env::set_var("RUNBA_SCRIPT_WORKER", worker);
        }
    }
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = handles[2];
    startup.hStdOutput = handles[0];
    startup.hStdError = handles[1];
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: 命令行缓冲区可写且 NUL 结尾；只把子进程放置到私有桌面。
    let created = unsafe {
        CreateProcessW(
            ptr::null(),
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
        return Err(format!(
            "启动私有桌面子进程失败：{}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: 等待子进程退出后读取退出码并关闭句柄。
    let exit_code = unsafe {
        WaitForSingleObject(process.hProcess, INFINITE);
        let mut code = 1u32;
        GetExitCodeProcess(process.hProcess, &mut code);
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
        code
    };
    if exit_code != 0 {
        let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
        let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
        eprintln!("私有桌面子进程失败 exit={exit_code}\nstdout:\n{stdout}\nstderr:\n{stderr}");
    }
    Ok(exit_code)
}

/// 定位与测试二进制同构建目录的脚本工作进程；缺失时跳过并显式说明。
fn resolve_script_worker() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("RUNBA_SCRIPT_WORKER") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let current = std::env::current_exe().ok()?;
    let mut directory = current.parent();
    for _ in 0..8 {
        let dir = directory?;
        let candidate = dir.join(format!(
            "runba-script-worker{}",
            std::env::consts::EXE_SUFFIX
        ));
        if candidate.is_file() {
            return Some(candidate);
        }
        directory = dir.parent();
    }
    None
}

/// 无人值守私有桌面验收入口：父测试只创建桌面、启动子测试、等待退出并清理临时根。
#[test]
fn private_desktop_script_and_nsh_command_invoke() {
    let worker =
        resolve_script_worker().expect("未找到 runba-script-worker，请先构建 P12 工作进程");
    let root = std::env::temp_dir().join(format!(
        "runba-p25j-desktop-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    fs::create_dir_all(&root).expect("创建隔离根");
    let desktop = PrivateDesktop::create().expect("创建私有桌面");
    let code = spawn_child_on_desktop(&desktop, &root, Some(&worker)).expect("启动私有桌面子进程");
    drop(desktop);
    let _ = fs::remove_dir_all(&root);
    assert_eq!(code, 0, "私有桌面真实交互验收子进程失败（退出码 {code}）");
}

/// 子进程入口：仅允许父测试在 RunbaP25j-* 私有桌面调起，正常测试列表忽略。
#[test]
#[ignore]
fn private_desktop_child() {
    if std::env::var("RUNBA_P25J_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        return;
    }
    let desktop = current_desktop_name().unwrap_or_default();
    assert!(
        desktop.starts_with("RunbaP25j-"),
        "P25j 验收拒绝在非隔离桌面 `{desktop}` 运行"
    );
    let outcome: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
    let outcome_for_run = Arc::clone(&outcome);
    gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .run(move |cx: &mut gpui_kit::App| {
            let outcome = Arc::clone(&outcome_for_run);
            cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                let result = run_in_process(cx).await;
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
    if let Err(error) = result {
        eprintln!("P25j 私有桌面验收失败：{error}");
        std::process::exit(1);
    }
}

/// 构造真实 `.runba` 包字节；只写入隔离根，不触碰正式插件目录。
fn build_package(manifest: &Value, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("plugin.json", options).expect("写清单");
    writer
        .write_all(&serde_json::to_vec(manifest).expect("编码清单"))
        .expect("写清单内容");
    for (name, bytes) in files {
        writer.start_file(*name, options).expect("写包内文件");
        writer.write_all(bytes).expect("写文件内容");
    }
    writer.finish().expect("完成 ZIP").into_inner()
}

/// 把测试包写入隔离根并通过真实 P11 预检确认安装。
fn install_package(
    engine: &runba_plugin_host::PluginHostEngine,
    root: &Path,
    name: &str,
    manifest: &Value,
    files: &[(&str, &[u8])],
) {
    let path = root.join(format!("{name}.runba"));
    fs::write(&path, build_package(manifest, files)).expect("写插件包");
    let report = engine.preflight(&path).expect("预检插件包");
    engine
        .confirm(&report.preflight_id, report.required_approval)
        .expect("确认安装插件包");
}

/// 脚本清单构造器；来源命令按查询文本选择 invoke/invoke-nsh/detach/hide 分支。
fn script_manifest(id: &str, keywords: &[&str], permissions: &[&str]) -> Value {
    json!({
        "schemaVersion": 1,
        "id": id,
        "name": "P25j 桌面测试",
        "version": "1.0.0",
        "description": "P25j private desktop interaction fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [{
            "id": "run",
            "title": "运行桌面交互测试",
            "keywords": keywords,
            "accepts": ["text", "empty"],
            "mode": "action",
            "permissions": permissions
        }],
        "permissions": permissions
    })
}

/// 驱动主循环直到回调完成；每帧真实执行 runtime.tick 与后台交互请求处理。
async fn run_source_until_done(
    cx: &mut gpui_kit::AsyncApp,
    session: &mut LauncherRuntime,
    query: &str,
) -> Result<PluginCallResult, String> {
    let item = session
        .live_plugins()
        .ok_or("缺少 LivePlugins")?
        .commands()
        .into_iter()
        .find(|command| command.plugin_id == SOURCE_ID)
        .map(|command| command.item)
        .ok_or("未找到来源测试命令")?;
    let (sender, receiver) = mpsc::channel();
    session
        .live_plugins()
        .ok_or("缺少 LivePlugins")?
        .start_execute(
            &item,
            None,
            query,
            Box::new(move |result| {
                let _ = sender.send(result);
            }),
        );
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let _ = session.tick(cx).await?;
        match receiver.try_recv() {
            Ok(result) => return Ok(result),
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => return Err("插件回调通道提前关闭".to_owned()),
        }
        if Instant::now() >= deadline {
            return Err(format!("等待来源命令 {query} 完成超时"));
        }
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
}

/// 等待主循环条件成立；所有等待都驱动真实 tick 与 GPUI 定时任务。
async fn wait_until(
    cx: &mut gpui_kit::AsyncApp,
    session: &mut LauncherRuntime,
    timeout: Duration,
    mut condition: impl FnMut(&LauncherRuntime) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let _ = session.tick(cx).await?;
        if condition(session) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("等待真实私有桌面状态超时".to_owned());
        }
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
}

/// 推进若干真实主循环帧，让 GPUI 绘制、面板轮询器与后台任务都获得调度。
async fn pump(
    cx: &mut gpui_kit::AsyncApp,
    session: &mut LauncherRuntime,
    frames: usize,
) -> Result<(), String> {
    for _ in 0..frames {
        let _ = session.tick(cx).await?;
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
    Ok(())
}

/// 带主循环驱动的通用条件等待；探针需要同时读取 GPUI 实体与运行时状态时使用。
async fn wait_for<T>(
    cx: &mut gpui_kit::AsyncApp,
    session: &mut LauncherRuntime,
    timeout: Duration,
    label: &str,
    mut probe: impl FnMut(&mut gpui_kit::AsyncApp, &mut LauncherRuntime) -> Option<T>,
) -> Result<T, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let _ = session.tick(cx).await?;
        if let Some(value) = probe(cx, session) {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(format!("等待真实私有桌面状态超时：{label}"));
        }
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
}

/// 在启动器私有窗口内派发真实鼠标点击。状态改变后先等窗口绘制，避免命中上一帧的遮罩或面板。
async fn click_launcher(
    cx: &mut gpui_kit::AsyncApp,
    session: &LauncherRuntime,
    x: f32,
    y: f32,
) -> Result<(), String> {
    let window = session.window().ok_or("点击时启动器窗口未打开")?;
    runba_launcher_view::wait_for_window_frame(cx, window, Duration::from_secs(5)).await?;
    let delivered = cx.update(|app| {
        app.update_window(window.into(), |_, window, app| {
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
        .is_ok()
    });
    if delivered {
        Ok(())
    } else {
        Err("启动器窗口点击事件未送达".to_owned())
    }
}

/// 向嵌入/独立面板的实例级 HostChannel 发送一个测试事件，驱动真实 NSH JS 回调。
async fn send_panel_event(
    cx: &mut gpui_kit::AsyncApp,
    session: &LauncherRuntime,
    detached: bool,
    event: &str,
) -> Result<(), String> {
    let host = if detached {
        session.detached_panel_entity()
    } else {
        session.active_panel_entity()
    }
    .ok_or("发送面板事件时面板不存在")?;
    let channel = cx
        .update(|app| host.read(app).host_channel())
        .ok_or("发送面板事件时 HostChannel 缺失")?;
    channel
        .send(event, json!({}))
        .map_err(|error| format!("发送面板事件失败：{error}"))
}

/// 在独立面板窗口点击顶栏关闭按钮；只操作本进程私有桌面窗口，触发真实窗口关闭流程。
async fn click_detached_panel_close(
    cx: &mut gpui_kit::AsyncApp,
    session: &mut LauncherRuntime,
) -> Result<(), String> {
    let clicked = session.with_detached_panel_window(cx, |window, app| {
        let viewport = window.viewport_size();
        let position = point(px(viewport.width.as_f32() - 27.0), px(24.0));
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
    });
    clicked
        .map(|_| ())
        .ok_or_else(|| "独立面板窗口未打开，无法点击关闭".to_owned())
}

/// 等待探针结果到达并保持驱动真实主循环，超时返回可读原因。
async fn wait_probe(
    cx: &mut gpui_kit::AsyncApp,
    session: &mut LauncherRuntime,
    receiver: mpsc::Receiver<Result<(), String>>,
    label: &str,
) -> Result<Result<(), String>, String> {
    wait_for(
        cx,
        session,
        Duration::from_secs(15),
        label,
        |_cx, _session| match receiver.try_recv() {
            Ok(result) => Some(Ok(result)),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(format!("{label} 通道提前关闭"))),
        },
    )
    .await?
}

/// 私有桌面验收主体：安装真实脚本/NSH 测试插件并验证脚本窗口与跨插件调用闭环。
async fn run_in_process(cx: &mut gpui_kit::AsyncApp) -> Result<(), String> {
    let root = std::env::var_os("RUNBA_P25J_ROOT")
        .map(PathBuf::from)
        .ok_or("缺少隔离根路径")?;
    let apps = root.join("apps");
    fs::create_dir_all(&apps).map_err(|error| format!("创建隔离应用目录失败：{error}"))?;
    let paths =
        StoragePaths::under_root(StorageEnvironment::Test, &root).map_err(|e| e.to_string())?;
    let shortcut = "Ctrl+Alt+Shift+F12";
    let session_config = SessionConfig {
        profile: format!("p25j-desktop-{}", std::process::id()),
        shortcut: shortcut.to_owned(),
        show_on_start: true,
        logical_width: 800.0,
        logical_height: 560.0,
        product_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let live_plugins = Arc::new(LivePlugins::new());
    let integration: Arc<dyn PluginIntegration> =
        Arc::clone(&live_plugins) as Arc<dyn PluginIntegration>;
    let options = LauncherStartOptions {
        session: session_config,
        show_when_ready: true,
        storage_paths: paths,
        index_config: runba_app_index::IndexConfig::only_directories([apps]),
        refresh_interval: Duration::from_secs(30),
        theme: ThemeKind::Dark,
        integration,
    };
    let mut session = cx.update(|app| LauncherRuntime::start(app, options))?;
    wait_until(cx, &mut session, Duration::from_secs(15), |session| {
        session.ready() && session.window().is_some()
    })
    .await?;

    let live = session.live_plugins().ok_or("缺少 LivePlugins")?;
    let engine = live.engine().ok_or("插件引擎未初始化")?;
    install_package(
        &engine,
        &root,
        "p25j-target",
        &script_manifest(TARGET_ID, &[], &[]),
        &[(
            "dist/main.js",
            b"globalThis.runbaMain = async function () { await runbaHost.call(\"logger.log\", { level: \"info\", message: \"p25j-desktop-target-executed\" }); return { kind: \"none\" }; };",
        )],
    );
    let source_permissions = [
        "window",
        "command.invoke:dev.runba.p25j.desktop.target",
        "command.invoke:dev.runba.p25j.desktop.nsh",
        "command.invoke:dev.runba.p25j.desktop.panel-a",
    ];
    let source_manifest = script_manifest(
        SOURCE_ID,
        &["invoke", "invoke-nsh", "invoke-panel-a", "detach", "hide"],
        &source_permissions,
    );
    let source_script = r#"globalThis.runbaMain = async function (request) {
  const op = String(request.context && request.context.text ? request.context.text : "");
  try {
    if (op === "") {
      await runbaHost.call("logger.log", { level: "info", message: "p25j-desktop-ancestor-executed" });
    } else if (op === "invoke") {
      await runbaHost.call("command.invoke", { pluginId: "dev.runba.p25j.desktop.target", commandId: "run" });
      await runbaHost.call("logger.log", { level: "info", message: "p25j-desktop-source-invoked" });
    } else if (op === "invoke-nsh") {
      await runbaHost.call("command.invoke", { pluginId: "dev.runba.p25j.desktop.nsh", commandId: "panel" });
      await runbaHost.call("logger.log", { level: "info", message: "p25j-desktop-source-invoked-nsh" });
    } else if (op === "invoke-panel-a") {
      await runbaHost.call("command.invoke", { pluginId: "dev.runba.p25j.desktop.panel-a", commandId: "panel" });
      await runbaHost.call("logger.log", { level: "info", message: "p25j-desktop-source-invoked-panel-a" });
    } else if (op === "detach") {
      await runbaHost.call("window.detach", {});
      await runbaHost.call("logger.log", { level: "info", message: "p25j-desktop-window-ok" });
    } else if (op === "hide") {
      await runbaHost.call("window.hide", {});
      await runbaHost.call("logger.log", { level: "info", message: "p25j-desktop-window-ok" });
    }
  } catch (error) {
    await runbaHost.call("logger.log", { level: "info", message: "p25j-desktop-error:" + String(error && error.code || error) });
  }
  return { kind: "none" };
};"#;
    install_package(
        &engine,
        &root,
        "p25j-source",
        &source_manifest,
        &[("dist/main.js", source_script.as_bytes())],
    );
    let declared_manifest = json!({
        "schemaVersion": 1,
        "id": DECLARED_ID,
        "name": "P25j 声明动作测试",
        "version": "1.0.0",
        "description": "P25j declared action self invoke fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [
            {
                "id": "origin",
                "title": "来源命令",
                "accepts": ["empty", "text"],
                "mode": "action",
                "permissions": ["storage"]
            },
            {
                "id": "other",
                "title": "目标命令",
                "accepts": ["empty", "text"],
                "mode": "action",
                "permissions": ["storage"]
            }
        ],
        "permissions": ["storage"]
    });
    let declared_script = r#"globalThis.runbaMain = async function () {
  await runbaHost.call("logger.log", { level: "info", message: "p25j-desktop-declared-self-executed" });
  return { kind: "none" };
};"#;
    install_package(
        &engine,
        &root,
        "p25j-desktop-declared",
        &declared_manifest,
        &[("dist/main.js", declared_script.as_bytes())],
    );
    let nsh_manifest = json!({
        "schemaVersion": 1,
        "id": NSH_ID,
        "name": "P25j 桌面面板",
        "version": "1.0.0",
        "description": "P25j private desktop NSH target fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/main.js",
        "commands": [{
            "id": "panel",
            "title": "P25j 面板",
            "accepts": ["empty"],
            "mode": "view"
        }],
        "permissions": ["storage", "command.invoke:dev.runba.p25j.desktop.source"]
    });
    let nsh_source = format!(
        "{}\n{}",
        include_str!("../../nsh-runtime/fixtures/p13-plugin/dist/main.js"),
        r#"host.on("p25j.invoke-ancestor", async () => {
  try {
    const result = await callHost("command.invoke", { pluginId: "dev.runba.p25j.desktop.source", commandId: "run" });
    if (result && result.status === "error") {
      await report("p25j-invoke-ancestor:" + String(result.error?.code ?? "unknown"));
    } else {
      await report("p25j-invoke-ancestor-ok");
    }
  } catch (error) {
    await report("p25j-invoke-ancestor:" + describe(error).code);
  }
});"#
    );
    install_package(
        &engine,
        &root,
        "p25j-desktop-nsh",
        &nsh_manifest,
        &[("dist/main.js", nsh_source.as_bytes())],
    );
    let panel_manifest = |id: &str, name: &str, invoke_permission: &str| {
        json!({
            "schemaVersion": 1,
            "id": id,
            "name": name,
            "version": "1.0.0",
            "description": "P25j two live panels chain fixture",
            "author": "Runba Test",
            "license": "MIT",
            "apiVersion": 1,
            "minHostVersion": "0.1.0",
            "platforms": ["windows", "macos", "linux"],
            "runtime": "nsh",
            "entry": "dist/main.js",
            "commands": [{
                "id": "panel",
                "title": name,
                "accepts": ["empty"],
                "mode": "view"
            }],
            "permissions": ["storage", "window", invoke_permission]
        })
    };
    let panel_a_manifest = panel_manifest(
        PANEL_A_ID,
        "P25j 双面板 A",
        &format!("command.invoke:{PANEL_B_ID}"),
    );
    let mut panel_a_source =
        include_str!("../../nsh-runtime/fixtures/p13-plugin/dist/main.js").to_owned();
    panel_a_source.push('\n');
    panel_a_source.push_str(&format!(
        r#"host.on("p25j.detach", async () => {{
  const result = await callHost("window.detach", {{}});
  await report("p25j-a-detach:" + String(result?.status ?? "error"));
}});
host.on("p25j.open-b", async () => {{
  const result = await callHost("command.invoke", {{ pluginId: "{PANEL_B_ID}", commandId: "panel" }});
  if (result && result.status === "error") {{
    await report("p25j-a-open-b:" + String(result.error?.code ?? "unknown"));
  }} else {{
    await report("p25j-a-open-b:ok");
  }}
}});"#
    ));
    install_package(
        &engine,
        &root,
        "p25j-desktop-panel-a",
        &panel_a_manifest,
        &[("dist/main.js", panel_a_source.as_bytes())],
    );
    let panel_b_manifest = panel_manifest(
        PANEL_B_ID,
        "P25j 双面板 B",
        &format!("command.invoke:{PANEL_A_ID}"),
    );
    let mut panel_b_source =
        include_str!("../../nsh-runtime/fixtures/p13-plugin/dist/main.js").to_owned();
    panel_b_source.push('\n');
    panel_b_source.push_str(&format!(
        r#"host.on("p25j.invoke-ancestor", async () => {{
  try {{
    const result = await callHost("command.invoke", {{ pluginId: "{PANEL_A_ID}", commandId: "panel" }});
    if (result && result.status === "error") {{
      await report("p25j-b-ancestor:" + String(result.error?.code ?? "unknown"));
    }} else {{
      await report("p25j-b-ancestor-ok");
    }}
  }} catch (error) {{
    await report("p25j-b-ancestor:" + describe(error).code);
  }}
}});"#
    ));
    install_package(
        &engine,
        &root,
        "p25j-desktop-panel-b",
        &panel_b_manifest,
        &[("dist/main.js", panel_b_source.as_bytes())],
    );
    session.refresh_plugin_commands();

    // 0. 声明式动作自调用：真实插件与真实队列/运行时验证自身另一命令可执行，
    // 同命令递归与跨插件无权目标仍被拒绝（主服务权限/循环护栏未放宽）。
    let probe = live_plugins.probe_declared_self_invoke_for_testing(
        DECLARED_ID,
        "origin",
        DECLARED_ID,
        "other",
    );
    let probe_result = wait_probe(cx, &mut session, probe, "声明动作自调用").await?;
    assert!(
        probe_result.is_ok(),
        "声明动作自调用应成功：{probe_result:?}"
    );
    assert!(
        engine
            .host_service_stack()
            .logs()
            .iter()
            .any(|entry| entry.message == "p25j-desktop-declared-self-executed"),
        "声明动作自调用必须真实执行自身目标命令"
    );
    let same_probe = live_plugins.probe_declared_self_invoke_for_testing(
        DECLARED_ID,
        "origin",
        DECLARED_ID,
        "origin",
    );
    let same_result = wait_probe(cx, &mut session, same_probe, "声明动作同命令递归").await?;
    assert!(
        same_result
            .as_ref()
            .is_err_and(|error| error.contains("permission-denied")),
        "同命令递归必须保持拒绝：{same_result:?}"
    );
    let cross_probe = live_plugins.probe_declared_self_invoke_for_testing(
        DECLARED_ID,
        "origin",
        TARGET_ID,
        "run",
    );
    let cross_result = wait_probe(cx, &mut session, cross_probe, "声明动作跨插件").await?;
    assert!(
        cross_result
            .as_ref()
            .is_err_and(|error| error.contains("permission-denied")),
        "跨插件调用未授权目标必须保持拒绝：{cross_result:?}"
    );

    // 1. 纯脚本 window.detach 无对应面板：明确 not-found，不创建无主窗口。
    let result = run_source_until_done(cx, &mut session, "detach").await?;
    assert!(
        matches!(result, PluginCallResult::Completed { .. }),
        "detach 拒绝结果异常：{result:?}"
    );
    let logs = engine.host_service_stack().logs();
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-desktop-error:not-found"),
        "无面板 detach 应返回 not-found：{logs:?}"
    );
    assert!(session.window().is_some(), "拒绝 detach 不应隐藏启动器");

    // 2. 脚本 command.invoke 真实执行目标脚本并完成回传。
    let result = run_source_until_done(cx, &mut session, "invoke").await?;
    assert!(
        matches!(result, PluginCallResult::Completed { .. }),
        "{result:?}"
    );
    let logs = engine.host_service_stack().logs();
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-desktop-target-executed"),
        "目标脚本命令必须真实执行：{logs:?}"
    );
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-desktop-source-invoked"),
        "来源脚本应在目标完成后继续执行：{logs:?}"
    );

    // 3. 脚本 command.invoke 真实打开目标 NSH 面板并回传完成；实例在退出时回收。
    let result = run_source_until_done(cx, &mut session, "invoke-nsh").await?;
    assert!(
        matches!(result, PluginCallResult::Completed { .. }),
        "{result:?}"
    );
    assert_eq!(session.active_panel_plugin(), Some(NSH_ID));
    let panel = session.active_panel_entity().ok_or("NSH 目标面板未打开")?;
    let panel_instance = cx
        .update(|app| panel.read(app).instance_id().map(str::to_owned))
        .ok_or("NSH 目标面板缺少实例")?;
    let logs = engine.host_service_stack().logs();
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-desktop-source-invoked-nsh"),
        "NSH 目标打开完成后来源应继续执行：{logs:?}"
    );
    let count_conflict = || {
        engine
            .nsh_runtime()
            .logs()
            .iter()
            .filter(|entry| entry.message == "p25j-invoke-ancestor:conflict")
            .count()
    };
    let count_ancestor = || {
        engine
            .host_service_stack()
            .logs()
            .iter()
            .filter(|entry| entry.message == "p25j-desktop-ancestor-executed")
            .count()
    };
    let count_ok = || {
        engine
            .nsh_runtime()
            .logs()
            .iter()
            .filter(|entry| entry.message == "p25j-invoke-ancestor-ok")
            .count()
    };

    // 3a. 首次打开链 [source, nsh]：面板反向调用祖先插件必须返回 conflict。
    send_panel_event(cx, &session, false, "p25j.invoke-ancestor").await?;
    wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "首次祖先冲突",
        |_cx, _session| (count_conflict() >= 1).then_some(()),
    )
    .await?;
    assert_eq!(count_ok(), 0, "循环调用不得执行祖先插件命令");
    assert_eq!(count_ancestor(), 0, "循环调用不得触发来源脚本");

    // 3b. 停止实例进入错误页后真实点击“重试”：新实例必须继承原调用链，
    // 旧实例链从队列移除，再反向调用祖先仍应 conflict。
    let _ = engine
        .nsh_runtime()
        .stop_instance(&panel_instance, NshStopReason::Manual);
    wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "面板停止错误页",
        |cx, session| {
            let panel = session.active_panel_entity()?;
            cx.update(|app| panel.read(app).error().is_some())
                .then_some(())
        },
    )
    .await?;
    click_launcher(cx, &session, 90.0, 197.0).await?;
    let retried_instance = wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "重试新实例",
        |cx, session| {
            let panel = session.active_panel_entity()?;
            let (instance_id, open) = cx.update(|app| {
                let panel = panel.read(app);
                (
                    panel.instance_id().map(str::to_owned),
                    panel.is_open() && panel.error().is_none(),
                )
            });
            match instance_id {
                Some(id) if open && id != panel_instance => Some(id),
                _ => None,
            }
        },
    )
    .await?;
    assert_ne!(retried_instance, panel_instance, "重试必须创建新实例");
    send_panel_event(cx, &session, false, "p25j.invoke-ancestor").await?;
    wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "重试后祖先冲突",
        |_cx, _session| (count_conflict() >= 2).then_some(()),
    )
    .await?;
    assert_eq!(count_ok(), 0, "重试后循环调用仍不得执行");
    assert_eq!(count_ancestor(), 0, "重试后循环调用不得触发来源脚本");

    // 3c. 错误态下确认强制分离重建：新独立窗口实例同样必须继承原调用链。
    let _ = engine
        .nsh_runtime()
        .stop_instance(&retried_instance, NshStopReason::Manual);
    wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "强制分离前错误页",
        |cx, session| {
            let panel = session.active_panel_entity()?;
            cx.update(|app| panel.read(app).error().is_some())
                .then_some(())
        },
    )
    .await?;
    pump(cx, &mut session, 4).await?;
    let launcher_width = cx.update(|app| session.view().read(app).controller().width());
    let detach_x = launcher_width - 12.0 - 15.0 - 2.0 * 40.0;
    click_launcher(cx, &session, detach_x, 24.0).await?;
    wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "分离提示出现",
        |cx, session| {
            cx.update(|app| session.view().read(app).panel_detach_prompt().is_some())
                .then_some(())
        },
    )
    .await?;
    pump(cx, &mut session, 4).await?;
    let (confirm_x, confirm_y) = cx
        .update(|app| {
            session
                .view()
                .read(app)
                .panel_detach_prompt_button_center(true)
        })
        .ok_or("分离提示确认按钮坐标缺失")?;
    click_launcher(cx, &session, confirm_x, confirm_y).await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.detached_panel_entity().is_some() && session.active_panel_entity().is_none()
    })
    .await?;
    let detached_instance = wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "强制分离新实例",
        |cx, session| {
            let panel = session.detached_panel_entity()?;
            let (instance_id, open) = cx.update(|app| {
                let panel = panel.read(app);
                (
                    panel.instance_id().map(str::to_owned),
                    panel.is_open() && panel.error().is_none(),
                )
            });
            match instance_id {
                Some(id) if open && id != retried_instance => Some(id),
                _ => None,
            }
        },
    )
    .await?;
    assert_ne!(
        detached_instance, retried_instance,
        "强制分离必须创建新实例"
    );
    send_panel_event(cx, &session, true, "p25j.invoke-ancestor").await?;
    wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "强制重建后祖先冲突",
        |_cx, _session| (count_conflict() >= 3).then_some(()),
    )
    .await?;
    assert_eq!(count_ok(), 0, "强制重建后循环调用仍不得执行");
    assert_eq!(count_ancestor(), 0, "强制重建后循环调用不得触发来源脚本");
    let mut extra_instances = Vec::new();

    // 3d. P25j3 双面板回归：关闭 A 的独立面板后，仍存活的 B 嵌入面板必须保留祖先
    // A 的调用链；B 再调用 A 仍返回 conflict，不被当成无祖先的新调用放行。
    click_detached_panel_close(cx, &mut session).await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.detached_panel_entity().is_none()
    })
    .await?;
    pump(cx, &mut session, 4).await?;
    let result = run_source_until_done(cx, &mut session, "invoke-panel-a").await?;
    assert!(
        matches!(result, PluginCallResult::Completed { .. }),
        "{result:?}"
    );
    assert_eq!(session.active_panel_plugin(), Some(PANEL_A_ID));
    let panel_a_instance = cx
        .update(|app| {
            session
                .active_panel_entity()
                .and_then(|panel| panel.read(app).instance_id().map(str::to_owned))
        })
        .ok_or("面板 A 缺少实例")?;
    extra_instances.push(panel_a_instance.clone());
    send_panel_event(cx, &session, false, "p25j.detach").await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.detached_panel_entity().is_some() && session.active_panel_entity().is_none()
    })
    .await?;
    pump(cx, &mut session, 4).await?;
    let panel_a_detached = cx
        .update(|app| {
            session
                .detached_panel_entity()
                .and_then(|panel| panel.read(app).instance_id().map(str::to_owned))
        })
        .ok_or("独立面板 A 缺少实例")?;
    assert_eq!(panel_a_detached, panel_a_instance, "原位分离应保留 A 实例");
    send_panel_event(cx, &session, true, "p25j.open-b").await?;
    wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "A 调起 B 面板",
        |_cx, _session| {
            engine
                .nsh_runtime()
                .logs()
                .iter()
                .any(|entry| entry.message == "p25j-a-open-b:ok")
                .then_some(())
        },
    )
    .await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.active_panel_plugin() == Some(PANEL_B_ID)
            && session.detached_panel_entity().is_some()
    })
    .await?;
    let panel_b_instance = cx
        .update(|app| {
            session
                .active_panel_entity()
                .and_then(|panel| panel.read(app).instance_id().map(str::to_owned))
        })
        .ok_or("面板 B 缺少实例")?;
    extra_instances.push(panel_b_instance.clone());
    let count_b_conflict = || {
        engine
            .nsh_runtime()
            .logs()
            .iter()
            .filter(|entry| entry.message == "p25j-b-ancestor:conflict")
            .count()
    };
    let count_b_ok = || {
        engine
            .nsh_runtime()
            .logs()
            .iter()
            .filter(|entry| entry.message == "p25j-b-ancestor-ok")
            .count()
    };
    send_panel_event(cx, &session, false, "p25j.invoke-ancestor").await?;
    wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "关闭 A 前 B 调 A 冲突",
        |_cx, _session| (count_b_conflict() >= 1).then_some(()),
    )
    .await?;
    assert_eq!(count_b_ok(), 0, "双面板首次反向调用不得执行");
    click_detached_panel_close(cx, &mut session).await?;
    wait_until(cx, &mut session, Duration::from_secs(10), |session| {
        session.detached_panel_entity().is_none()
            && session.active_panel_plugin() == Some(PANEL_B_ID)
    })
    .await?;
    pump(cx, &mut session, 4).await?;
    assert!(
        engine
            .manager()
            .get_plugin(PANEL_A_ID)
            .is_ok_and(|details| details.summary.state == PluginState::Active),
        "关闭 A 面板不应停用 A 插件"
    );
    assert!(
        engine
            .nsh_runtime()
            .instance_status(&panel_a_instance)
            .is_none(),
        "关闭 A 独立面板应释放 A 实例"
    );
    assert!(
        engine
            .nsh_runtime()
            .instance_status(&panel_b_instance)
            .is_some_and(|(status, _)| status.is_live()),
        "关闭 A 面板不应停止仍存活的 B 实例"
    );
    send_panel_event(cx, &session, false, "p25j.invoke-ancestor").await?;
    wait_for(
        cx,
        &mut session,
        Duration::from_secs(10),
        "关闭 A 后 B 调 A 冲突",
        |_cx, _session| (count_b_conflict() >= 2).then_some(()),
    )
    .await?;
    assert_eq!(count_b_ok(), 0, "关闭 A 面板后 B 调 A 仍不得执行");
    assert_eq!(
        session.active_panel_plugin(),
        Some(PANEL_B_ID),
        "关闭 A 后 B 面板必须仍存活"
    );

    // 4. 脚本 window.hide 隐藏当前启动器窗口并真实完成；关闭面板后退出回收实例。
    let result = run_source_until_done(cx, &mut session, "hide").await?;
    assert!(
        matches!(result, PluginCallResult::Completed { .. }),
        "{result:?}"
    );
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        session.window().is_none() && !session.status().visible
    })
    .await?;
    let logs = engine.host_service_stack().logs();
    assert!(
        logs.iter()
            .any(|entry| entry.message == "p25j-desktop-window-ok"),
        "脚本 window.hide 应真实成功：{logs:?}"
    );
    let shutdown = session.shutdown(cx).await;
    assert!(
        shutdown.host_error.is_none(),
        "退出清理错误：{:?}",
        shutdown.host_error
    );
    for instance in [&panel_instance, &retried_instance, &detached_instance]
        .into_iter()
        .chain(extra_instances.iter())
    {
        assert!(
            engine.nsh_runtime().instance_status(instance).is_none(),
            "退出后 NSH 目标面板实例应被回收：{instance}"
        );
    }
    Ok(())
}
