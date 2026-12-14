// @author kongweiguang

//! 真实 runba 二进制的 Windows 双进程集成测试。
//!
//! 所有服务进程通过 `CreateProcessW` 的 `lpDesktop` 启动在独立私有桌面，热键/窗口
//! 不会注册或显示在真实用户桌面；IPC 客户端只连接本地命名管道，不创建窗口、不改
//! 剪贴板、不发送全局输入。每个测试使用唯一 profile 并确保子进程退出回收。

#![cfg(windows)]

use std::fs::File;
use std::mem::{size_of, zeroed};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use runba_infrastructure::IsolatedWorkspace;
use serde_json::Value;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, HDESK};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 本测试进程使用的临时隔离根；子进程只通过 --isolated-root 使用其中的 Test 目录与自定义应用目录。
struct IsolatedRoot {
    workspace: IsolatedWorkspace,
    root: String,
}

impl IsolatedRoot {
    /// 创建唯一临时根供真实 runba 子进程隔离存储/索引，Drop 时清理所有临时数据。
    fn new(tag: &str) -> Self {
        let workspace = IsolatedWorkspace::create(tag).expect("创建隔离工作区");
        let root = workspace.root().to_string_lossy().into_owned();
        Self { workspace, root }
    }
}

impl Drop for IsolatedRoot {
    /// 所有子进程先于本结构销毁；此处幂等清理临时目录，失败不掩盖主断言。
    fn drop(&mut self) {
        let _ = self.workspace.cleanup();
    }
}

/// 生成测试进程内唯一标签，避免并行测试的 profile/文件名/桌面名冲突。
fn unique_tag(prefix: &str) -> String {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    format!("{prefix}-{}-{id}", std::process::id())
}

/// 转换为 NUL 结尾 UTF-16 供 CreateProcessW/CreateDesktopW 使用。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 按 Windows 命令行规则给单个参数加引号，兼容路径含空格和嵌入式引号。
fn quote_arg(target: &mut String, arg: &str) {
    if !arg.is_empty() && !arg.chars().any(|ch| ch.is_whitespace() || ch == '"') {
        target.push_str(arg);
        return;
    }
    target.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            target.push_str(&"\\".repeat(backslashes * 2 + 1));
            target.push('"');
            backslashes = 0;
        } else {
            target.push_str(&"\\".repeat(backslashes));
            backslashes = 0;
            target.push(ch);
        }
    }
    if backslashes > 0 {
        target.push_str(&"\\".repeat(backslashes * 2));
    }
    target.push('"');
}

/// 私有 Win32 桌面；测试进程本身不附着，只把子进程启动到该桌面。
struct TestDesktop {
    name: String,
    handle: isize,
}

impl TestDesktop {
    /// 创建唯一命名的私有桌面，使用当前用户全部桌面访问权限，绝不调用 SwitchDesktop。
    fn new(tag: &str) -> Self {
        let name = format!("RunbaP05-{tag}");
        let wide_name = wide(&name);
        let access: u32 = 0x000F_01FF;
        let handle = unsafe {
            CreateDesktopW(
                wide_name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                access,
                std::ptr::null(),
            )
        };
        if handle.is_null() {
            panic!("创建私有桌面失败：{}", unsafe { GetLastError() });
        }
        Self {
            name,
            handle: handle as isize,
        }
    }
}

impl Drop for TestDesktop {
    /// 所有子进程已退出后关闭私有桌面；若仍有窗口/句柄残留则失败并显式报告。
    fn drop(&mut self) {
        let mut last_code = 0u32;
        for _ in 0..20 {
            // 安全：句柄由 TestDesktop 独占，子进程全部等待退出后才关闭。
            let ok = unsafe { CloseDesktop(self.handle as HDESK) };
            if ok != 0 {
                return;
            }
            last_code = unsafe { GetLastError() };
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("关闭私有桌面 {} 失败：错误 {last_code}", self.name);
    }
}

/// 启动在私有桌面上的 runba 子进程句柄与输出文件；Drop 必杀未退出测试进程。
struct DesktopChild {
    process: HANDLE,
    pid: u32,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
    args: Vec<String>,
}

impl DesktopChild {
    /// 启动真实 runba 二进制到指定私有桌面，重定向输出到临时文件以便失败诊断。
    ///
    /// 只继承显式设为可继承的 stdout/stderr/NUL 输入句柄，不继承其他测试进程句柄。
    fn spawn(desktop_name: &str, args: &[&str], tag: &str) -> Self {
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_runba"));
        let mut command_line = String::new();
        quote_arg(&mut command_line, &exe.to_string_lossy());
        for arg in args {
            command_line.push(' ');
            quote_arg(&mut command_line, arg);
        }
        let mut cmdline_wide = wide(&command_line);
        let exe_wide = wide(&exe.to_string_lossy());
        let desktop_wide = wide(desktop_name);

        let id = unique_tag(tag);
        let stdout_path = std::env::temp_dir().join(format!("runba-p05-{id}.out"));
        let stderr_path = std::env::temp_dir().join(format!("runba-p05-{id}.err"));
        let stdout_file = File::create(&stdout_path).expect("创建子进程 stdout 文件失败");
        let stderr_file = File::create(&stderr_path).expect("创建子进程 stderr 文件失败");
        let stdin_file = File::open("NUL").expect("打开 NUL 输入设备失败");
        let stdout_handle = stdout_file.as_raw_handle() as HANDLE;
        let stderr_handle = stderr_file.as_raw_handle() as HANDLE;
        let stdin_handle = stdin_file.as_raw_handle() as HANDLE;
        for handle in [stdout_handle, stderr_handle, stdin_handle] {
            // 安全：只把本函数刚创建的临时文件句柄标记为可继承供子进程使用。
            assert_ne!(
                unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) },
                0,
                "设置子进程句柄可继承失败"
            );
        }

        let mut startup: STARTUPINFOW = unsafe { zeroed() };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        // STARTUPINFOW.lpDesktop 类型为 PWSTR；字符串缓存在调用期间保持存活，系统只读取。
        startup.lpDesktop = desktop_wide.as_ptr() as *mut u16;
        startup.dwFlags = STARTF_USESTDHANDLES;
        startup.hStdInput = stdin_handle;
        startup.hStdOutput = stdout_handle;
        startup.hStdError = stderr_handle;
        let mut process_info: PROCESS_INFORMATION = unsafe { zeroed() };
        // 安全：所有指针指向本函数持有且以 NUL 结尾的缓冲区；子进程继承已标记句柄。
        let created = unsafe {
            CreateProcessW(
                exe_wide.as_ptr(),
                cmdline_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                CREATE_NO_WINDOW,
                std::ptr::null(),
                std::ptr::null(),
                &startup,
                &mut process_info,
            )
        };
        drop(stdout_file);
        drop(stderr_file);
        drop(stdin_file);
        if created == 0 {
            let code = unsafe { GetLastError() };
            let _ = std::fs::remove_file(&stdout_path);
            let _ = std::fs::remove_file(&stderr_path);
            panic!("CreateProcessW 启动 runba 失败：错误 {code}，参数 {args:?}");
        }
        // 安全：线程句柄不再需要，立即关闭；进程句柄保存到 DesktopChild。
        unsafe {
            CloseHandle(process_info.hThread);
        }
        Self {
            process: process_info.hProcess,
            pid: process_info.dwProcessId,
            stdout_path,
            stderr_path,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }

    /// 非阻塞查询是否退出；退出时返回真实退出码。
    fn wait_timeout(&self, timeout: Duration) -> Option<u32> {
        let millis = timeout.as_millis().min(u128::from(u32::MAX)) as u32;
        // 安全：process 句柄由 DesktopChild 独占且直到 Drop 才关闭。
        let result = unsafe { WaitForSingleObject(self.process, millis) };
        match result {
            WAIT_OBJECT_0 => {
                let mut code = 0u32;
                // 安全：进程已 signaled，GetExitCodeProcess 写回真实退出码。
                assert_ne!(
                    unsafe { GetExitCodeProcess(self.process, &mut code) },
                    0,
                    "读取子进程退出码失败"
                );
                Some(code)
            }
            WAIT_TIMEOUT => None,
            other => panic!("等待子进程返回未知状态 {other}"),
        }
    }

    /// 有界等待子进程退出并返回退出码；超时附带输出与参数便于定位。
    fn wait_exit(&self, timeout: Duration) -> u32 {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(code) = self.wait_timeout(Duration::from_millis(20)) {
                return code;
            }
            if Instant::now() >= deadline {
                panic!(
                    "等待 runba 进程 pid={} args={:?} 退出超时；stdout:\n{}\nstderr:\n{}",
                    self.pid,
                    self.args,
                    self.stdout_text(),
                    self.stderr_text()
                );
            }
        }
    }

    /// 读取子进程 stdout 临时文件内容；进程未退出时也可用于诊断。
    fn stdout_text(&self) -> String {
        std::fs::read_to_string(&self.stdout_path).unwrap_or_default()
    }

    /// 读取子进程 stderr 临时文件内容。
    fn stderr_text(&self) -> String {
        std::fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }
}

impl Drop for DesktopChild {
    /// 防止测试失败时遗留本任务子进程；只终止自己创建的进程并等待其真正退出。
    fn drop(&mut self) {
        if self.wait_timeout(Duration::from_millis(0)).is_none() {
            // 安全：只终止本测试创建且尚未退出的子进程，并给予短暂回收时间。
            unsafe {
                TerminateProcess(self.process, 137);
                WaitForSingleObject(self.process, 5000);
            }
        }
        // 安全：进程句柄由 DesktopChild 独占，Drop 关闭一次。
        unsafe {
            CloseHandle(self.process);
        }
        let _ = std::fs::remove_file(&self.stdout_path);
        let _ = std::fs::remove_file(&self.stderr_path);
    }
}

/// 运行不带桌面窗口的 IPC 客户端命令（status/toggle/quit/rebind）。
///
/// 客户端命令不创建窗口，使用 CREATE_NO_WINDOW 避免控制台闪现；不涉及热键/托盘/输入。
fn run_client(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_runba"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .expect("启动 runba 客户端失败")
}

/// 等待真实服务进程响应 status 并返回 JSON；进程提前退出或超时都附带日志失败。
fn wait_running_status(child: &DesktopChild, profile: &str, timeout: Duration) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(code) = child.wait_timeout(Duration::from_millis(0)) {
            panic!(
                "runba 进程 pid={} 在就绪前退出 code={code}；stdout:\n{}\nstderr:\n{}",
                child.pid,
                child.stdout_text(),
                child.stderr_text()
            );
        }
        let output = run_client(&["status", "--profile", profile]);
        if output.status.success() {
            let value: Value =
                serde_json::from_slice(&output.stdout).expect("status 输出必须是合法 JSON");
            if value["running"] == Value::Bool(true) {
                return value;
            }
            if Instant::now() >= deadline {
                panic!(
                    "等待 profile={profile} 会话就绪超时；状态未运行: {value}；子进程 stdout:\n{}\nstderr:\n{}",
                    child.stdout_text(),
                    child.stderr_text()
                );
            }
        } else {
            if Instant::now() >= deadline {
                panic!(
                    "等待 profile={profile} 会话就绪超时；status 退出码 {:?}，stderr: {}；子进程 stdout:\n{}\nstderr:\n{}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr),
                    child.stdout_text(),
                    child.stderr_text()
                );
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// 解析客户端命令输出 JSON；失败时保留完整 stderr 便于诊断。
fn parse_success_json(output: &std::process::Output, context: &str) -> Value {
    assert!(
        output.status.success(),
        "{context} 失败 code={:?} stderr=\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("命令输出必须是合法 JSON")
}

/// 验证窗口矩形位于工作区内且与最近放置一致，避免只检查字段布尔值。
fn assert_visible_rect_valid(status: &Value) {
    let placement = &status["lastPlacement"];
    let rect = &status["visibleRect"];
    let work = &placement["workArea"];
    let x = rect["x"].as_i64().expect("rect.x");
    let y = rect["y"].as_i64().expect("rect.y");
    let width = rect["width"].as_i64().expect("rect.width");
    let height = rect["height"].as_i64().expect("rect.height");
    assert!(width > 0 && height > 0);
    assert_eq!(rect["x"], placement["rect"]["x"]);
    assert_eq!(rect["y"], placement["rect"]["y"]);
    assert_eq!(rect["width"], placement["rect"]["width"]);
    assert!(
        height
            <= placement["rect"]["height"]
                .as_i64()
                .expect("placement.height"),
        "真实内容高度不得超过平台放置高度: rect={rect} placement={placement}"
    );
    let wx = work["x"].as_i64().expect("work.x");
    let wy = work["y"].as_i64().expect("work.y");
    let ww = work["width"].as_i64().expect("work.width");
    let wh = work["height"].as_i64().expect("work.height");
    assert!(x >= wx && y >= wy);
    assert!(x + width <= wx + ww, "rect={rect} work={work}");
    assert!(y + height <= wy + wh, "rect={rect} work={work}");
}

/// 双进程单实例、IPC 切换/改键/退出回收与重新启动验证。
#[test]
fn dual_process_single_instance_toggle_rebind_and_cleanup() {
    let desktop = TestDesktop::new(&unique_tag("dual"));
    let isolated = IsolatedRoot::new("p10-dual");
    let profile = unique_tag("profile-dual");
    let shortcut = "Ctrl+Alt+Shift+F8";
    let new_shortcut = "Ctrl+Alt+Shift+F7";
    let primary = DesktopChild::spawn(
        &desktop.name,
        &[
            "start",
            "--profile",
            &profile,
            "--shortcut",
            shortcut,
            "--hidden",
            "--isolated-root",
            &isolated.root,
        ],
        "primary",
    );
    let status = wait_running_status(&primary, &profile, Duration::from_secs(10));
    assert_eq!(status["running"], true);
    assert_eq!(status["pid"], primary.pid);
    assert_eq!(status["profile"], profile);
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(status["visible"], false);
    assert_eq!(status["shortcut"]["state"], "active");
    assert_eq!(status["shortcut"]["active"], shortcut);
    assert!(
        status["fallbackEntries"]
            .as_array()
            .expect("fallbackEntries 数组")
            .iter()
            .any(|item| item == "runba toggle"),
        "应列出来自 CLI 的备用入口"
    );
    if status["tray"]["available"] == false {
        assert!(
            status["tray"]["reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty())
        );
    }

    // 第二个同 profile 进程必须单实例转发 show 并退出，不替换主进程 PID。
    let second = DesktopChild::spawn(
        &desktop.name,
        &[
            "start",
            "--profile",
            &profile,
            "--shortcut",
            shortcut,
            "--isolated-root",
            &isolated.root,
        ],
        "second",
    );
    let second_code = second.wait_exit(Duration::from_secs(5));
    assert_eq!(
        second_code,
        0,
        "二次启动应成功转发；stdout:\n{}\nstderr:\n{}",
        second.stdout_text(),
        second.stderr_text()
    );
    assert!(
        second.stdout_text().contains("已在运行"),
        "二次启动应说明已有实例: {}",
        second.stdout_text()
    );
    let after_forward = parse_success_json(
        &run_client(&["status", "--profile", &profile]),
        "status(forward)",
    );
    assert_eq!(after_forward["pid"], primary.pid, "单实例 PID 不应变化");
    assert_eq!(after_forward["visible"], true, "转发 show 应显示已有窗口");
    assert_visible_rect_valid(&after_forward);

    // IPC toggle 隐藏与再次显示，真实窗口矩形必须始终落在工作区。
    let toggled_hide = parse_success_json(
        &run_client(&["toggle", "--profile", &profile]),
        "toggle(hide)",
    );
    assert_eq!(toggled_hide["visible"], false);
    assert!(
        toggled_hide["visibleRect"].is_null(),
        "隐藏后不应报告可见矩形"
    );
    let toggled_show = parse_success_json(
        &run_client(&["toggle", "--profile", &profile]),
        "toggle(show)",
    );
    assert_eq!(toggled_show["visible"], true);
    assert_visible_rect_valid(&toggled_show);

    // IPC 改键成功后状态和热键真实切换。
    let rebound = parse_success_json(
        &run_client(&["rebind", new_shortcut, "--profile", &profile]),
        "rebind",
    );
    assert_eq!(rebound["shortcut"]["state"], "active");
    assert_eq!(rebound["shortcut"]["active"], new_shortcut);
    assert!(
        rebound["shortcut"]["suggestions"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );

    // quit 等待进程真正退出，日志确认桌面宿主与平台会话都完成有序清理。
    let quit = run_client(&["quit", "--profile", &profile]);
    assert!(
        quit.status.success(),
        "quit 失败: {}",
        String::from_utf8_lossy(&quit.stderr)
    );
    assert!(String::from_utf8_lossy(&quit.stdout).contains("已退出"));
    let code = primary.wait_exit(Duration::from_secs(5));
    assert_eq!(
        code,
        0,
        "主进程退出码应成功；stdout:\n{}\nstderr:\n{}",
        primary.stdout_text(),
        primary.stderr_text()
    );
    assert!(
        primary.stdout_text().contains("有序退出"),
        "主进程应输出退出清理摘要: {}",
        primary.stdout_text()
    );
    drop(second);
    drop(primary);

    // 退出后同 profile/新快捷键可以重新启动，证明互斥量、管道、窗口和热键已回收。
    let restarted = DesktopChild::spawn(
        &desktop.name,
        &[
            "start",
            "--profile",
            &profile,
            "--shortcut",
            new_shortcut,
            "--hidden",
            "--isolated-root",
            &isolated.root,
        ],
        "restarted",
    );
    let restarted_status = wait_running_status(&restarted, &profile, Duration::from_secs(10));
    assert_eq!(restarted_status["pid"], restarted.pid);
    assert_eq!(restarted_status["shortcut"]["state"], "active");
    assert_eq!(restarted_status["shortcut"]["active"], new_shortcut);

    let quit_again = run_client(&["quit", "--profile", &profile]);
    assert!(quit_again.status.success());
    assert_eq!(restarted.wait_exit(Duration::from_secs(5)), 0);
    drop(restarted);

    // 已退出后 status 明确失败并给恢复操作，quit 保持幂等成功。
    let missing = run_client(&["status", "--profile", &profile]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("没有找到运行中的 Runba 实例"));
    let idempotent_quit = run_client(&["quit", "--profile", &profile]);
    assert!(idempotent_quit.status.success());
    assert!(String::from_utf8_lossy(&idempotent_quit.stdout).contains("未运行"));
}

/// 两个 profile 在私有桌面上注册同一全局热键必须触发真实系统冲突、保留备用入口，
/// 支持候选改键、事务性保留旧键，并在退出后完整释放两个快捷键。
#[test]
fn dual_process_hotkey_conflict_fallback_and_rebind() {
    let desktop = TestDesktop::new(&unique_tag("conflict"));
    let isolated_a = IsolatedRoot::new("p10-conflict-a");
    let isolated_b = IsolatedRoot::new("p10-conflict-b");
    let isolated_c = IsolatedRoot::new("p10-conflict-c");
    let isolated_d = IsolatedRoot::new("p10-conflict-d");
    let profile_a = unique_tag("profile-conflict-a");
    let profile_b = unique_tag("profile-conflict-b");
    let shortcut = "Ctrl+Alt+Shift+F6";

    let process_a = DesktopChild::spawn(
        &desktop.name,
        &[
            "start",
            "--profile",
            &profile_a,
            "--shortcut",
            shortcut,
            "--hidden",
            "--isolated-root",
            &isolated_a.root,
        ],
        "conflict-a",
    );
    let status_a = wait_running_status(&process_a, &profile_a, Duration::from_secs(10));
    assert_eq!(status_a["shortcut"]["state"], "active");
    assert_eq!(status_a["shortcut"]["active"], shortcut);

    // 不同 profile 允许并行启动，但相同快捷键注册必须真实失败为 conflict。
    let process_b = DesktopChild::spawn(
        &desktop.name,
        &[
            "start",
            "--profile",
            &profile_b,
            "--shortcut",
            shortcut,
            "--hidden",
            "--isolated-root",
            &isolated_b.root,
        ],
        "conflict-b",
    );
    let status_b = wait_running_status(&process_b, &profile_b, Duration::from_secs(10));
    assert_eq!(status_b["running"], true);
    assert_eq!(status_b["shortcut"]["state"], "conflict");
    assert!(status_b["shortcut"]["active"].is_null());
    let reason = status_b["shortcut"]["reason"]
        .as_str()
        .expect("冲突必须带原因");
    assert!(
        reason.contains("占用") || reason.contains("1409"),
        "冲突原因应可识别: {reason}"
    );
    let suggestions = status_b["shortcut"]["suggestions"]
        .as_array()
        .expect("冲突建议数组");
    assert!(!suggestions.is_empty(), "冲突必须提供改键候选");
    assert!(
        status_b["fallbackEntries"]
            .as_array()
            .expect("备用入口数组")
            .iter()
            .any(|item| item == "runba toggle"),
        "冲突时必须保留 runba toggle 备用入口"
    );
    let suggestion = suggestions[0].as_str().expect("候选为字符串").to_owned();
    assert_ne!(suggestion, shortcut);

    // 冲突期间 IPC 备用入口仍可显示/隐藏。
    let shown = parse_success_json(
        &run_client(&["toggle", "--profile", &profile_b]),
        "toggle(conflict show)",
    );
    assert_eq!(shown["visible"], true);
    let hidden = parse_success_json(
        &run_client(&["toggle", "--profile", &profile_b]),
        "toggle(conflict hide)",
    );
    assert_eq!(hidden["visible"], false);

    // 冲突状态下改绑到仍被占用的快捷键必须失败并保持冲突状态。
    let failed = run_client(&["rebind", shortcut, "--profile", &profile_b]);
    assert_eq!(failed.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("占用")
            || String::from_utf8_lossy(&failed.stderr).contains("1409")
    );
    let still_conflict = parse_success_json(
        &run_client(&["status", "--profile", &profile_b]),
        "status(conflict unchanged)",
    );
    assert_eq!(still_conflict["shortcut"]["state"], "conflict");

    // 改用候选快捷键成功，且 A 的热键不受影响。
    let rebound = parse_success_json(
        &run_client(&["rebind", &suggestion, "--profile", &profile_b]),
        "rebind(suggestion)",
    );
    assert_eq!(rebound["shortcut"]["state"], "active");
    assert_eq!(rebound["shortcut"]["active"], suggestion);
    assert!(
        rebound["shortcut"]["suggestions"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    let a_after = parse_success_json(
        &run_client(&["status", "--profile", &profile_a]),
        "status(a after b rebind)",
    );
    assert_eq!(a_after["shortcut"]["state"], "active");
    assert_eq!(a_after["shortcut"]["active"], shortcut);

    // 激活态下再改绑到 A 占用的键必须失败且继续保留当前活跃快捷键（事务性）。
    let failed_active = run_client(&["rebind", shortcut, "--profile", &profile_b]);
    assert_eq!(failed_active.status.code(), Some(1));
    let stderr_active = String::from_utf8_lossy(&failed_active.stderr);
    assert!(
        stderr_active.contains("继续保留") || stderr_active.contains("占用"),
        "失败信息应说明保留旧键: {stderr_active}"
    );
    let preserved = parse_success_json(
        &run_client(&["status", "--profile", &profile_b]),
        "status(preserved)",
    );
    assert_eq!(preserved["shortcut"]["state"], "active");
    assert_eq!(preserved["shortcut"]["active"], suggestion);

    // 改键后的热键真实可用：切换显示/隐藏仍成功。
    let toggled = parse_success_json(
        &run_client(&["toggle", "--profile", &profile_b]),
        "toggle(after rebind)",
    );
    assert_eq!(toggled["visible"], true);

    // 两个进程退出后，原快捷键与候选快捷键都应释放并可被新实例注册。
    let quit_b = run_client(&["quit", "--profile", &profile_b]);
    assert!(quit_b.status.success());
    assert_eq!(process_b.wait_exit(Duration::from_secs(5)), 0);
    let quit_a = run_client(&["quit", "--profile", &profile_a]);
    assert!(quit_a.status.success());
    assert_eq!(process_a.wait_exit(Duration::from_secs(5)), 0);
    drop(process_b);
    drop(process_a);

    let profile_c = unique_tag("profile-conflict-c");
    let process_c = DesktopChild::spawn(
        &desktop.name,
        &[
            "start",
            "--profile",
            &profile_c,
            "--shortcut",
            shortcut,
            "--hidden",
            "--isolated-root",
            &isolated_c.root,
        ],
        "conflict-c",
    );
    let status_c = wait_running_status(&process_c, &profile_c, Duration::from_secs(10));
    assert_eq!(
        status_c["shortcut"]["state"], "active",
        "A 退出后原快捷键应可重新注册: {status_c}"
    );
    assert_eq!(status_c["shortcut"]["active"], shortcut);

    let profile_d = unique_tag("profile-conflict-d");
    let process_d = DesktopChild::spawn(
        &desktop.name,
        &[
            "start",
            "--profile",
            &profile_d,
            "--shortcut",
            &suggestion,
            "--hidden",
            "--isolated-root",
            &isolated_d.root,
        ],
        "conflict-d",
    );
    let status_d = wait_running_status(&process_d, &profile_d, Duration::from_secs(10));
    assert_eq!(
        status_d["shortcut"]["state"], "active",
        "B 退出后候选快捷键应可重新注册: {status_d}"
    );
    assert_eq!(status_d["shortcut"]["active"], suggestion);

    for (child, profile) in [(&process_c, &profile_c), (&process_d, &profile_d)] {
        let quit = run_client(&["quit", "--profile", profile]);
        assert!(quit.status.success());
        assert_eq!(child.wait_exit(Duration::from_secs(5)), 0);
    }
}
