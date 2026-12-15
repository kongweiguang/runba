// @author kongweiguang

//! P25c5 原前台自动粘贴安全交接私有桌面验收。
//!
//! 在独立 `RunbaP25c5-*` Windows 私有桌面启动真实 `LauncherRuntime` + `LivePlugins`
//! （隔离 Test 环境与临时存储），仅用无效测试目标驱动真实主循环：
//! - 主线程隐藏启动器 → 等待窗口真实移除 → 目标失效回绝 → 恢复启动器显示；
//! - 撤权/面板关闭取消唤醒等待线程并恢复启动器；
//! - 退出清理立即取消未完成交接，不让后台线程悬挂到队列超时。
//!
//! 不读取/写入真实系统剪贴板，不查询或操作用户真实前台窗口，不发送任何键盘输入，
//! 不触碰正式数据、系统设置、系统跟踪或 `target/soak`。

#![cfg(windows)]

use std::ffi::{OsStr, c_void};
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::{Either, select};
use futures::pin_mut;
use runba_desktop::launcher::{LauncherRuntime, LauncherStartOptions, LivePlugins};
use runba_infrastructure::{StorageEnvironment, StoragePaths};
use runba_launcher_view::{ContextKind, LauncherContext, ThemeKind};
use runba_platform::SessionConfig;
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

/// 转 NUL 结尾 UTF-16，供 Win32 W 接口使用；只操作栈/堆自有缓冲区。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 按 Windows 命令行规则引用单个参数，避免临时目录空格破坏子进程启动。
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

/// 读取当前线程桌面名称，确认验收子进程只在私有桌面运行。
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
    fn create(suffix: &str) -> Result<Self, String> {
        let name = format!("RunbaP25c5-{}-{}", std::process::id(), suffix);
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

/// 在私有桌面上重启当前测试二进制的子进程；输出重定向到临时根便于失败诊断。
fn spawn_child_on_desktop(
    desktop: &PrivateDesktop,
    root: &Path,
    test_name: &str,
    mode: &str,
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
    for arg in ["--exact", test_name, "--ignored", "--nocapture"] {
        command_line.push(' ');
        command_line.push_str(arg);
    }
    let mut cmdline_wide = wide(&command_line);
    let desktop_wide = wide(&desktop.name);
    // SAFETY: 设置仅由当前测试子进程继承的环境标记、模式与隔离路径。
    unsafe {
        std::env::set_var("RUNBA_P25C5_ON_PRIVATE_DESKTOP", "1");
        std::env::set_var("RUNBA_P25C5_ROOT", root);
        std::env::set_var("RUNBA_P25C5_MODE", mode);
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

/// 父测试：依次创建两个私有桌面，运行主流程与初始隐藏状态子验收并清理隔离根目录。
#[test]
fn private_desktop_paste_handoff_hide_restore_cancel_and_exit() {
    for (suffix, test_name, mode) in [
        ("main", "private_desktop_child", "main"),
        ("hidden", "private_desktop_hidden_child", "hidden"),
    ] {
        let root = std::env::temp_dir().join(format!(
            "runba-p25c5-desktop-{}-{}-{}",
            suffix,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).expect("创建隔离根");
        let desktop = PrivateDesktop::create(suffix).expect("创建私有桌面");
        let code =
            spawn_child_on_desktop(&desktop, &root, test_name, mode).expect("启动私有桌面子进程");
        drop(desktop);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(
            code, 0,
            "私有桌面 P25c5 {mode} 交接验收子进程失败（退出码 {code}）"
        );
    }
}

/// 子进程入口：仅允许父测试在 RunbaP25c5-* 私有桌面调起，正常测试列表忽略。
#[test]
#[ignore]
fn private_desktop_child() {
    if std::env::var("RUNBA_P25C5_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        return;
    }
    let desktop = current_desktop_name().unwrap_or_default();
    assert!(
        desktop.starts_with("RunbaP25c5-"),
        "P25c5 验收拒绝在非隔离桌面 `{desktop}` 运行"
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
        eprintln!("P25c5 私有桌面主流程验收失败：{error}");
        std::process::exit(1);
    }
}

/// 隐藏态子进程入口：验证启动器初始不可见时发起交接仍能按时推进并回绝。
#[test]
#[ignore]
fn private_desktop_hidden_child() {
    if std::env::var("RUNBA_P25C5_ON_PRIVATE_DESKTOP")
        .ok()
        .as_deref()
        != Some("1")
    {
        return;
    }
    let desktop = current_desktop_name().unwrap_or_default();
    assert!(
        desktop.starts_with("RunbaP25c5-"),
        "P25c5 隐藏态验收拒绝在非隔离桌面 `{desktop}` 运行"
    );
    let outcome: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
    let outcome_for_run = Arc::clone(&outcome);
    gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .run(move |cx: &mut gpui_kit::App| {
            let outcome = Arc::clone(&outcome_for_run);
            cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                let result = run_hidden_in_process(cx).await;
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
        eprintln!("P25c5 私有桌面隐藏态验收失败：{error}");
        std::process::exit(1);
    }
}

/// 驱动主循环直至条件成立或超时，并记录每 tick 真实状态。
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
            return Err("等待私有桌面启动器状态超时".to_owned());
        }
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
}

/// 按 `run_session_foreground` 的真实等待路径推进一帧：使用会话返回的
/// `next_wait_timeout` 等待唤醒，同时用独立 watchdog 防止回归到 300 秒休眠而挂死。
async fn wait_real_step(
    cx: &mut gpui_kit::AsyncApp,
    session: &LauncherRuntime,
    watchdog: Duration,
) -> Result<bool, String> {
    let timeout = session.next_wait_timeout();
    let wait = session.wait_for_activity(cx, timeout);
    pin_mut!(wait);
    let timer = cx.background_executor().timer(watchdog);
    pin_mut!(timer);
    match select(wait, timer).await {
        Either::Left((notified, _)) => Ok(notified),
        Either::Right(_) => Err(format!(
            "真实主循环等待未被唤醒：next_wait_timeout={timeout:?} watchdog={watchdog:?}"
        )),
    }
}

/// 启动一次无效目标交接探针并通过真实等待驱动主循环直至窗口隐藏。
async fn start_probe_and_wait_hidden(
    cx: &mut gpui_kit::AsyncApp,
    session: &mut LauncherRuntime,
    live: &LivePlugins,
) -> Result<std::sync::mpsc::Receiver<Result<(), String>>, String> {
    let receiver = live.probe_paste_handoff_for_testing(0, 0, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let _ = session.tick(cx).await?;
        if session.window().is_none() {
            return Ok(receiver);
        }
        if Instant::now() >= deadline {
            return Err("交接请求未使启动器窗口真实隐藏".to_owned());
        }
        let bound = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(700));
        wait_real_step(cx, session, bound).await?;
    }
}

/// 等待探针结果与启动器恢复显示同时成立，证明失败回退不会把窗口留在隐藏态。
async fn wait_probe_result_and_restored(
    cx: &mut gpui_kit::AsyncApp,
    session: &mut LauncherRuntime,
    receiver: std::sync::mpsc::Receiver<Result<(), String>>,
    label: &str,
) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut result = None;
    loop {
        let _ = session.tick(cx).await?;
        if result.is_none() {
            match receiver.try_recv() {
                Ok(value) => result = Some(value),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err(format!("{label}：探针结果通道提前关闭"));
                }
            }
        }
        let restored = session.window().is_some() && session.status().visible;
        if let Some(Ok(())) = &result {
            return Err(format!("{label}：探针意外成功"));
        }
        if let Some(Err(error)) = &result
            && restored
        {
            return Ok(error.clone());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{label} 等待恢复超时：result_ready={} window={} visible={}",
                result.is_some(),
                session.window().is_some(),
                session.status().visible
            ));
        }
        let bound = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(700));
        wait_real_step(cx, session, bound).await?;
    }
}

/// 隐藏态等待的唤醒来源：主循环活动通知，或后台探针已收到回执。
enum ProbeWait {
    /// 主循环的 Notify 被唤醒或 `next_wait_timeout` 到期，需要继续 tick。
    Activity,
    /// 探针线程已完成回执并通过独立结果通道返回。
    ProbeResult(Result<(), String>),
}

/// 从 std 同步通道读取探针结果；空队列返回 `None`，断开视为测试基础设施错误。
fn take_probe_result(
    receiver: &std::sync::mpsc::Receiver<Result<(), String>>,
    label: &str,
) -> Result<Option<Result<(), String>>, String> {
    match receiver.try_recv() {
        Ok(value) => Ok(Some(value)),
        Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            Err(format!("{label}：探针结果通道提前关闭"))
        }
    }
}

/// 非阻塞等待探针结果通道就绪。
///
/// 标准库通道没有异步唤醒句柄，不能阻塞 GPUI 主线程；这里只让出事件循环并
/// 以短间隔检查结果通道，真实主循环状态推进仍由 `wait_for_activity` 驱动。
async fn wait_probe_result_ready(
    cx: &gpui_kit::AsyncApp,
    receiver: &std::sync::mpsc::Receiver<Result<(), String>>,
    label: &str,
) -> Result<Result<(), String>, String> {
    loop {
        if let Some(result) = take_probe_result(receiver, label)? {
            return Ok(result);
        }
        cx.background_executor()
            .timer(Duration::from_millis(4))
            .await;
    }
}

/// 并发等待主循环活动或探针结果，同时保留主循环休眠回归的 watchdog。
///
/// 交接被回绝后协调器会回到空闲态，`next_wait_timeout` 合法恢复为 300 秒；
/// 此时不能再要求运行时的 Notify 来唤醒测试去读取独立结果通道，否则会与后台
/// 线程回执入队竞争。只有探针真正完成（意味着所需 tick 已执行）才提前结束等待；
/// 若交接仍待处理而主循环漏唤醒，探针不会完成，watchdog 仍会按原断言报错。
async fn wait_probe_or_activity(
    cx: &gpui_kit::AsyncApp,
    session: &LauncherRuntime,
    receiver: &std::sync::mpsc::Receiver<Result<(), String>>,
    label: &str,
    watchdog: Duration,
) -> Result<ProbeWait, String> {
    let timeout = session.next_wait_timeout();
    let activity = session.wait_for_activity(cx, timeout);
    let probe = wait_probe_result_ready(cx, receiver, label);
    let timer = cx.background_executor().timer(watchdog);
    pin_mut!(activity, probe, timer);
    let race = select(activity, probe);
    pin_mut!(race);
    match select(race, timer).await {
        Either::Left((Either::Left((_notified, _)), _)) => Ok(ProbeWait::Activity),
        Either::Left((Either::Right((result, _)), _)) => result.map(ProbeWait::ProbeResult),
        Either::Right(_) => Err(format!(
            "真实主循环等待未被唤醒：next_wait_timeout={timeout:?} watchdog={watchdog:?}"
        )),
    }
}

/// 初始隐藏态探针：经真实等待驱动主循环直到回绝，且窗口始终保持隐藏。
async fn wait_probe_rejected_while_hidden(
    cx: &mut gpui_kit::AsyncApp,
    session: &mut LauncherRuntime,
    receiver: std::sync::mpsc::Receiver<Result<(), String>>,
    label: &str,
) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let _ = session.tick(cx).await?;
        if let Some(result) = take_probe_result(&receiver, label)? {
            if session.window().is_some() || session.status().visible {
                return Err(format!(
                    "{label}：原本隐藏的启动器在交接后不应被强制显示（window={} visible={}）",
                    session.window().is_some(),
                    session.status().visible
                ));
            }
            return match result {
                Ok(()) => Err(format!("{label}：探针意外成功")),
                Err(error) => Ok(error),
            };
        }
        if session.window().is_some() || session.status().visible {
            return Err(format!(
                "{label}：原本隐藏的启动器在交接后不应被强制显示（window={} visible={}）",
                session.window().is_some(),
                session.status().visible
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!("{label}：隐藏态交接未在 1 秒内回绝"));
        }
        let bound = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(700));
        match wait_probe_or_activity(cx, session, &receiver, label, bound).await? {
            ProbeWait::Activity => {}
            ProbeWait::ProbeResult(result) => {
                if session.window().is_some() || session.status().visible {
                    return Err(format!(
                        "{label}：原本隐藏的启动器在交接后不应被强制显示（window={} visible={}）",
                        session.window().is_some(),
                        session.status().visible
                    ));
                }
                return match result {
                    Ok(()) => Err(format!("{label}：探针意外成功")),
                    Err(error) => Ok(error),
                };
            }
        }
    }
}

/// 初始隐藏态验收：不显示启动器时发起失败交接，验证真实等待仍推进并在 1 秒内回绝。
async fn run_hidden_in_process(cx: &mut gpui_kit::AsyncApp) -> Result<(), String> {
    let root = std::env::var_os("RUNBA_P25C5_ROOT")
        .map(PathBuf::from)
        .ok_or("缺少隔离根路径")?;
    let apps = root.join("apps");
    fs::create_dir_all(&apps).map_err(|error| format!("创建隔离应用目录失败：{error}"))?;
    let paths =
        StoragePaths::under_root(StorageEnvironment::Test, &root).map_err(|e| e.to_string())?;
    let session_config = SessionConfig {
        profile: format!("p25c5-hidden-{}", std::process::id()),
        shortcut: "Ctrl+Alt+Shift+F10".to_owned(),
        show_on_start: false,
        logical_width: 800.0,
        logical_height: 560.0,
        product_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let live_plugins = Arc::new(LivePlugins::new());
    let options = LauncherStartOptions {
        session: session_config,
        show_when_ready: false,
        storage_paths: paths,
        index_config: runba_app_index::IndexConfig::only_directories([apps]),
        refresh_interval: Duration::from_secs(30),
        theme: ThemeKind::Dark,
        integration: live_plugins.clone(),
    };
    let mut session = cx.update(|app| LauncherRuntime::start(app, options))?;
    wait_until(cx, &mut session, Duration::from_secs(15), |session| {
        session.ready() && session.window().is_none() && !session.status().visible
    })
    .await?;
    assert!(session.window().is_none() && !session.status().visible);

    let started = Instant::now();
    let receiver = live_plugins.probe_paste_handoff_for_testing(0, 0, 0);
    let message =
        wait_probe_rejected_while_hidden(cx, &mut session, receiver, "隐藏态交接回绝").await?;
    let elapsed = started.elapsed();
    assert!(
        message.contains("已失效") || message.contains("不再明确"),
        "隐藏态无效目标应返回稳定失效原因：{message}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "隐藏态交接应在 1 秒内回绝且不被 1.2 秒队列超时阻塞：{elapsed:?}"
    );
    assert!(session.window().is_none() && !session.status().visible);
    let shutdown = session.shutdown(cx).await;
    assert!(
        shutdown.host_error.is_none(),
        "隐藏态退出清理错误：{:?}",
        shutdown.host_error
    );
    Ok(())
}

/// 私有桌面验收主体：无效目标回绝恢复、撤权取消恢复与退出立即取消。
async fn run_in_process(cx: &mut gpui_kit::AsyncApp) -> Result<(), String> {
    let root = std::env::var_os("RUNBA_P25C5_ROOT")
        .map(PathBuf::from)
        .ok_or("缺少隔离根路径")?;
    let apps = root.join("apps");
    fs::create_dir_all(&apps).map_err(|error| format!("创建隔离应用目录失败：{error}"))?;
    let paths =
        StoragePaths::under_root(StorageEnvironment::Test, &root).map_err(|e| e.to_string())?;
    let session_config = SessionConfig {
        profile: format!("p25c5-desktop-{}", std::process::id()),
        shortcut: "Ctrl+Alt+Shift+F11".to_owned(),
        show_on_start: true,
        logical_width: 800.0,
        logical_height: 560.0,
        product_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let live_plugins = Arc::new(LivePlugins::new());
    let options = LauncherStartOptions {
        session: session_config,
        show_when_ready: true,
        storage_paths: paths,
        index_config: runba_app_index::IndexConfig::only_directories([apps]),
        refresh_interval: Duration::from_secs(30),
        theme: ThemeKind::Dark,
        integration: live_plugins.clone(),
    };
    let mut session = cx.update(|app| LauncherRuntime::start(app, options))?;
    wait_until(cx, &mut session, Duration::from_secs(15), |session| {
        session.ready() && session.window().is_some() && session.status().visible
    })
    .await?;

    // 0. 清空上下文（取消）立即回收未签发图片暂存，当前图片上下文保留暂存。
    let view = session.view().clone();
    let token = live_plugins
        .stage_clipboard_image_for_testing("clip.png", vec![137, 80, 78, 71])
        .map_err(|error| format!("暂存图片失败：{error}"))?;
    cx.update(|app| {
        view.update(app, |view, cx| {
            view.set_context(LauncherContext::image_handle(token, None), cx);
        });
    });
    wait_until(cx, &mut session, Duration::from_secs(5), |session| {
        live_plugins.staged_clipboard_count() == 1 && session.window().is_some()
    })
    .await?;
    cx.update(|app| {
        view.update(app, |view, cx| view.clear_context(cx));
    });
    wait_until(cx, &mut session, Duration::from_secs(5), |_session| {
        live_plugins.staged_clipboard_count() == 0
    })
    .await?;
    let context_kind_after_clear = cx.update(|app| {
        view.read(app)
            .controller()
            .context()
            .map(|context| context.kind)
    });
    assert!(
        context_kind_after_clear != Some(ContextKind::Image),
        "clear_context 后不应保留图片上下文"
    );

    // 1. 目标失效：主线程真实隐藏窗口并等待下一 tick 后回绝，随后恢复启动器。
    let failure_started = Instant::now();
    let receiver = start_probe_and_wait_hidden(cx, &mut session, &live_plugins).await?;
    let message =
        wait_probe_result_and_restored(cx, &mut session, receiver, "无效目标回绝").await?;
    let failure_elapsed = failure_started.elapsed();
    assert!(
        message.contains("已失效") || message.contains("不再明确"),
        "无效目标应返回稳定失效原因：{message}"
    );
    assert!(
        failure_elapsed < Duration::from_secs(1),
        "失效回绝后应在 1 秒内经真实等待重建并恢复启动器：{failure_elapsed:?}"
    );

    // 2. 撤权/禁用取消：隐藏等待中撤权必须唤醒后台线程并恢复启动器显示。
    let receiver = start_probe_and_wait_hidden(cx, &mut session, &live_plugins).await?;
    live_plugins.revoke_explicit_resources_for("dev.runba.p25c5.test");
    let message = wait_probe_result_and_restored(cx, &mut session, receiver, "撤权取消").await?;
    assert!(
        message.contains("取消"),
        "撤权取消应返回稳定取消原因：{message}"
    );

    // 3. 隐藏清理暂存，且退出收尾时持有交接请求必须立即取消，不悬挂到 1200ms 超时。
    let token = live_plugins
        .stage_clipboard_image_for_testing("clip.png", vec![137, 80, 78, 71])
        .map_err(|error| format!("再次暂存图片失败：{error}"))?;
    cx.update(|app| {
        view.update(app, |view, cx| {
            view.set_context(LauncherContext::image_handle(token, None), cx);
        });
    });
    wait_until(cx, &mut session, Duration::from_secs(5), |_session| {
        live_plugins.staged_clipboard_count() == 1
    })
    .await?;
    let receiver = start_probe_and_wait_hidden(cx, &mut session, &live_plugins).await?;
    assert_eq!(
        live_plugins.staged_clipboard_count(),
        0,
        "交接隐藏启动器后必须清理未签发图片暂存"
    );
    let shutdown_started = Instant::now();
    let shutdown = session.shutdown(cx).await;
    let shutdown_elapsed = shutdown_started.elapsed();
    assert!(
        shutdown.host_error.is_none(),
        "退出清理错误：{:?}",
        shutdown.host_error
    );
    let result = receiver
        .recv_timeout(Duration::from_secs(1))
        .map_err(|_| "退出时交接等待线程未及时唤醒".to_owned())?;
    let message = match result {
        Ok(()) => return Err("退出取消探针意外成功".to_owned()),
        Err(message) => message,
    };
    assert!(
        message.contains("取消"),
        "退出取消应返回稳定取消原因：{message}"
    );
    assert!(
        shutdown_elapsed < Duration::from_millis(1_000),
        "退出收尾耗时过长：{shutdown_elapsed:?}"
    );
    Ok(())
}
