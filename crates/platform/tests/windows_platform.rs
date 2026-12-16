// @author kongweiguang

//! Windows 平台运行时集成测试：全部在独立私有桌面内创建窗口和注册热键。
//!
//! 测试不切换输入桌面、不发送全局输入、不修改用户剪贴板，也不在真实桌面安装托盘
//! 或热键；每个用例使用唯一 profile/快捷键并在结束时回收子资源。

#![cfg(windows)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use runba_platform::placement::Rect;
use runba_platform::session::{
    HotkeyState, LauncherUi, RequestError, SessionConfig, SessionNotice, SessionRequest,
    SessionStatus,
};
use runba_platform::windows::{
    MENU_QUIT, MENU_REBIND, MENU_TOGGLE, NativeShellUi, PlatformRuntime, WM_APP_TRAY,
    cursor_display_info, placement_for_cursor, request_with_timeout,
};
use windows_sys::Win32::Foundation::{GetLastError, HWND, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, HDESK, SetThreadDesktop,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetForegroundWindow, IDC_ARROW, LoadCursorW,
    PostMessageW, RegisterClassExW, SW_SHOWNOACTIVATE, ShowWindow, WM_COMMAND, WM_DISPLAYCHANGE,
    WM_HOTKEY, WM_LBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 同一集成测试进程的多个私有桌面用例仍共享系统会话热键表；串行化热键选择与运行期。
///
/// 这样每个用例都能在用户不占用固定键位的情况下选到空闲热键，又不会因为测试彼此
/// 并行选中同一候选而互相制造伪冲突；锁只约束测试线程，不触碰真实桌面或用户热键。
static HOTKEY_TEST_LOCK: Mutex<()> = Mutex::new(());

/// 获取热键测试串行锁；前一个断言失败毒化锁时恢复内部值，保证后续用例仍可独立验证。
fn lock_hotkey_tests() -> MutexGuard<'static, ()> {
    HOTKEY_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 生成当前测试进程唯一的标签，隔离 profile 与桌面名。
fn unique_tag(prefix: &str) -> String {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    format!("{prefix}-{}-{id}", std::process::id())
}

/// 把 Rust 文本转为 NUL 结尾 UTF-16，供 Win32 测试 API 使用。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 私有 Win32 桌面测试环境；Drop 关闭句柄，子线程必须在 Drop 前结束。
struct PrivateDesktop {
    handle: isize,
}

impl PrivateDesktop {
    /// 创建唯一命名的私有桌面；授予当前用户创建窗口/枚举/同步等访问权限，不切换桌面。
    fn new(tag: &str) -> Self {
        let name = format!("RunbaTest-{tag}");
        let wide_name = wide(&name);
        // DESKTOP_ALL_ACCESS = STANDARD_RIGHTS_REQUIRED | DESKTOP_READ..SWITCHDESKTOP 权限位。
        let access: u32 = 0x000F_01FF;
        // 安全：名称以 NUL 结尾，其他参数为空表示默认显示设备和当前用户安全属性。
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
            panic!(
                "创建私有桌面失败：{}",
                std::io::Error::from_raw_os_error(unsafe { GetLastError() } as i32)
            );
        }
        Self {
            handle: handle as isize,
        }
    }

    /// 在新线程先 SetThreadDesktop 再运行闭包，确保任何窗口/热键都属于私有桌面。
    fn run<F, T>(&self, body: F) -> T
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let handle = self.handle;
        let join = std::thread::Builder::new()
            .name("runba-platform-test".to_owned())
            .spawn(move || {
                // 安全：SetThreadDesktop 必须在创建任何窗口/消息队列前调用。
                let ok = unsafe { SetThreadDesktop(handle as HDESK) };
                assert_ne!(ok, 0, "SetThreadDesktop 失败：{}", unsafe {
                    GetLastError()
                });
                body()
            })
            .expect("创建私有桌面测试线程失败");
        match join.join() {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

impl Drop for PrivateDesktop {
    /// 关闭私有桌面句柄；若桌面内仍有未销毁窗口会失败，测试子线程负责先清理运行时。
    fn drop(&mut self) {
        // 安全：句柄由 PrivateDesktop 独占，仅在所有线程结束后关闭。
        let ok = unsafe { CloseDesktop(self.handle as HDESK) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            panic!("关闭私有桌面失败：{code}");
        }
    }
}

/// 创建私有桌面内隐藏会话的基础配置；快捷键由调用方给出以区分并行用例。
fn hidden_config(profile: &str, shortcut: &str) -> SessionConfig {
    let mut config = SessionConfig::new(profile, shortcut);
    config.show_on_start = false;
    config
}

/// 在私有桌面探测并返回一个当前未被用户或系统占用的 Ctrl+Alt+Shift+F1..F24 测试热键。
///
/// 程序通过临时隐藏窗口真实调用 RegisterHotKey 逐个探测：被占用的组合会直接失败，
/// 不会被抢占；首个成功的空闲组合立即注销后再交由平台会话注册，既保留真实注册与
/// 冲突验证，也不依赖用户机器上恰巧空闲的固定键位。全部功能键候选都忙时扩展探测
/// Ctrl+Alt+Shift+A..Z，仍无可用组合才明确报错，不静默跳过测试。
fn choose_free_test_hotkey() -> String {
    let probe = create_focus_target();
    let modifiers = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
    let function_order = [
        10u8, 11, 12, 9, 8, 7, 6, 5, 4, 3, 2, 1, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
    ];
    let mut candidates: Vec<(String, u32)> = function_order
        .into_iter()
        .map(|number| {
            (
                format!("Ctrl+Alt+Shift+F{number}"),
                u32::from(0x70u8 + number - 1),
            )
        })
        .collect();
    candidates.extend((b'A'..=b'Z').map(|letter| {
        (
            format!("Ctrl+Alt+Shift+{}", char::from(letter)),
            u32::from(letter),
        )
    }));
    for (slot, (label, virtual_key)) in candidates.into_iter().enumerate() {
        let id = 0x7000 + slot as i32;
        // 安全：probe 是本测试在私有桌面创建的隐藏窗口；RegisterHotKey 只登记热键。
        let registered = unsafe { RegisterHotKey(probe, id, modifiers, virtual_key) } != 0;
        if registered {
            // 安全：同一隐藏窗口与 ID 由本函数独占，探测成功后立即释放避免占用系统热键。
            let _ = unsafe { UnregisterHotKey(probe, id) };
            // 安全：probe 由本函数创建并在返回前销毁，避免残留隐藏窗口。
            let _ = unsafe { DestroyWindow(probe) };
            return label;
        }
    }
    // 安全：候选全部被占用时也销毁探测窗口再报错，避免窗口句柄泄漏。
    let _ = unsafe { DestroyWindow(probe) };
    panic!("没有可用的空闲测试热键候选（Ctrl+Alt+Shift+F1..F24 / A..Z）");
}

/// 投递窗口消息后循环泵事件直到条件满足或超时，仅驱动本测试私有桌面里的会话。
fn pump_until<F>(runtime: &mut PlatformRuntime, timeout: Duration, mut predicate: F)
where
    F: FnMut(&mut PlatformRuntime) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let outcome = runtime
            .pump_events(Some(Duration::from_millis(5)))
            .expect("泵消息失败");
        if predicate(runtime) || outcome.quit_requested {
            return;
        }
        if Instant::now() >= deadline {
            panic!("等待条件超时");
        }
    }
}

/// 校验清理报告全部资源回收并为 true。
fn assert_cleanup_complete(report: &runba_platform::CleanupReport) {
    assert!(report.hotkey_unregistered, "热键未注销: {report:?}");
    assert!(report.tray_removed, "托盘未清理: {report:?}");
    assert!(report.ui_closed, "UI 未关闭: {report:?}");
    assert!(report.host_window_destroyed, "宿主窗口未销毁: {report:?}");
    assert!(report.ipc_stopped, "IPC 未停止: {report:?}");
    assert!(report.mutex_released, "互斥量未释放: {report:?}");
}

/// 校验窗口矩形尺寸与工作区关系，避免只断言字段存在而没真正约束几何。
fn assert_rect_inside_work_area(rect: Rect, status: &SessionStatus) {
    let placement = status.last_placement.expect("应有放置记录");
    let work = placement.work_area;
    assert_eq!(rect, placement.rect, "真实窗口矩形应与放置结果一致");
    assert!(rect.width > 0 && rect.height > 0);
    assert!(rect.x >= work.x, "rect={rect:?} work={work:?}");
    assert!(rect.y >= work.y, "rect={rect:?} work={work:?}");
    assert!(
        rect.x.saturating_add(rect.width) <= work.x.saturating_add(work.width),
        "rect={rect:?} work={work:?}"
    );
    assert!(
        rect.y.saturating_add(rect.height) <= work.y.saturating_add(work.height),
        "rect={rect:?} work={work:?}"
    );
}

/// 验证真实注册/切换/托盘消息/退出清理，并在退出后可重新注册相同 profile 与热键。
#[test]
fn runtime_registers_hotkey_toggles_and_cleans_up() {
    let _hotkey_guard = lock_hotkey_tests();
    let desktop = PrivateDesktop::new(&unique_tag("lifecycle"));
    desktop.run(|| {
        let profile = unique_tag("profile-lifecycle");
        let shortcut = choose_free_test_hotkey();
        let config = hidden_config(&profile, &shortcut);
        let mut runtime = PlatformRuntime::start(config.clone(), Box::new(NativeShellUi::new()))
            .expect("启动会话失败");
        let status = runtime.status();
        assert!(status.running);
        assert!(!status.visible);
        assert_eq!(status.shortcut.state, HotkeyState::Active);
        assert_eq!(status.shortcut.active.as_deref(), Some(shortcut.as_str()));
        assert!(
            status
                .fallback_entries
                .iter()
                .any(|item| item == "runba toggle"),
            "应保留 IPC 备用入口"
        );
        if !status.tray.available {
            assert!(
                status
                    .tray
                    .reason
                    .as_deref()
                    .is_some_and(|reason| !reason.is_empty())
            );
        }
        let host = runtime.host_window_raw();
        assert_ne!(host, 0);

        // 显示：真实窗口矩形应与放置一致并位于工作区，屏幕查询也应可用。
        let shown = runtime.show().expect("显示失败");
        assert!(shown.visible);
        let rect = shown.visible_rect.expect("可见时应返回窗口矩形");
        assert_rect_inside_work_area(rect, &shown);
        let display = cursor_display_info().expect("应能读取当前显示器");
        assert!(display.work_area.width > 0 && display.work_area.height > 0);
        assert!(display.dpi >= 96);
        let computed = placement_for_cursor(800.0, 560.0).expect("光标显示器放置");
        assert!(computed.work_area.width > 0);

        // 投递 WM_HOTKEY 到已注册热键的宿主窗口，验证窗口过程到切换路径。
        // 安全：只向本测试运行时自己的隐藏窗口投递消息。
        assert_ne!(unsafe { PostMessageW(host as HWND, WM_HOTKEY, 1, 0) }, 0);
        pump_until(&mut runtime, Duration::from_secs(2), |rt| {
            !rt.status().visible
        });
        assert!(!runtime.status().visible, "WM_HOTKEY 应隐藏窗口");
        assert_ne!(unsafe { PostMessageW(host as HWND, WM_HOTKEY, 1, 0) }, 0);
        pump_until(&mut runtime, Duration::from_secs(2), |rt| {
            rt.status().visible
        });
        assert!(runtime.status().visible, "第二次 WM_HOTKEY 应显示窗口");

        // 屏幕布局变化事件只重新核对位置不隐藏窗口，窗口矩形仍应落在工作区。
        assert_ne!(
            unsafe { PostMessageW(host as HWND, WM_DISPLAYCHANGE, 0, 0) },
            0
        );
        pump_until(&mut runtime, Duration::from_secs(2), |rt| {
            rt.status().last_placement.is_some()
        });
        let after_display = runtime.status();
        assert!(after_display.visible);
        let rect_after = after_display.visible_rect.expect("显示变化后仍应可见");
        assert_rect_inside_work_area(rect_after, &after_display);

        // 托盘左键回调消息与菜单命令共用切换逻辑，覆盖托盘不可用时的消息路径。
        assert_ne!(
            unsafe { PostMessageW(host as HWND, WM_APP_TRAY, 0, WM_LBUTTONUP as isize) },
            0
        );
        pump_until(&mut runtime, Duration::from_secs(2), |rt| {
            !rt.status().visible
        });
        assert!(!runtime.status().visible);
        assert_ne!(
            unsafe { PostMessageW(host as HWND, WM_COMMAND, MENU_TOGGLE as WPARAM, 0) },
            0
        );
        pump_until(&mut runtime, Duration::from_secs(2), |rt| {
            rt.status().visible
        });
        assert!(runtime.status().visible);

        // 模拟托盘菜单退出命令，确认循环收到退出请求并完整清理。
        assert_ne!(
            unsafe { PostMessageW(host as HWND, WM_COMMAND, MENU_QUIT as WPARAM, 0) },
            0
        );
        let mut quit_requested = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let outcome = runtime
                .pump_events(Some(Duration::from_millis(5)))
                .expect("泵消息失败");
            if outcome.quit_requested {
                quit_requested = true;
                break;
            }
        }
        assert!(quit_requested, "菜单退出命令应设置退出请求");
        let cleanup = runtime.shutdown();
        assert_cleanup_complete(&cleanup);
        assert!(
            cleanup.focus_restored.is_some(),
            "退出清理应记录焦点恢复结果"
        );
        let stopped = runtime.status();
        assert!(!stopped.running);
        assert!(!stopped.visible);
        assert_eq!(stopped.shortcut.state, HotkeyState::Inactive);
        drop(runtime);

        // 重新启动相同 profile/快捷键成功，验证互斥量、IPC、窗口与热键已真正回收。
        let mut restarted = PlatformRuntime::start(config, Box::new(NativeShellUi::new()))
            .expect("清理后应可重新启动");
        assert_eq!(restarted.status().shortcut.state, HotkeyState::Active);
        let cleanup = restarted.shutdown();
        assert_cleanup_complete(&cleanup);
    });
}

/// 验证热键冲突提示、备用入口、改键事务性（失败保留旧键）及退出释放可再次注册。
#[test]
fn hotkey_conflict_reports_fallback_and_rebind_is_transactional() {
    let _hotkey_guard = lock_hotkey_tests();
    let desktop = PrivateDesktop::new(&unique_tag("conflict"));
    desktop.run(|| {
        let shortcut = choose_free_test_hotkey();
        let profile_a = unique_tag("profile-a");
        let profile_b = unique_tag("profile-b");
        let mut runtime_a = PlatformRuntime::start(
            hidden_config(&profile_a, &shortcut),
            Box::new(NativeShellUi::new()),
        )
        .expect("启动 A 失败");
        assert_eq!(runtime_a.status().shortcut.state, HotkeyState::Active);

        // 第二个 profile 在私有桌面注册同一组合必须被系统判定为冲突，而不是误报成功。
        let mut runtime_b = PlatformRuntime::start(
            hidden_config(&profile_b, &shortcut),
            Box::new(NativeShellUi::new()),
        )
        .expect("冲突时 B 仍应启动并保留备用入口");
        let conflict = runtime_b.status();
        assert!(conflict.running);
        assert_eq!(conflict.shortcut.state, HotkeyState::Conflict);
        assert!(conflict.shortcut.active.is_none());
        let reason = conflict.shortcut.reason.clone().expect("冲突应给出原因");
        assert!(
            reason.contains("占用") || reason.contains("1409"),
            "冲突原因应可识别: {reason}"
        );
        assert!(
            !conflict.shortcut.suggestions.is_empty(),
            "冲突应提供改键候选"
        );
        assert!(
            conflict
                .fallback_entries
                .iter()
                .any(|item| item == "runba toggle"),
            "冲突应保留 IPC 备用入口"
        );
        assert_eq!(
            runtime_a.status().shortcut.state,
            HotkeyState::Active,
            "B 冲突不应影响 A"
        );

        // 冲突期间通过平台显示/隐藏入口仍可用，证明备用入口逻辑独立于热键。
        let shown = runtime_b.show().expect("冲突时仍应可显示");
        assert!(shown.visible);
        let hidden = runtime_b.hide().expect("冲突时仍应可隐藏");
        assert!(!hidden.visible);

        // 改回 A 占用的快捷键失败且不破坏冲突状态；改用候选成功。
        let error = runtime_b
            .rebind_shortcut(&shortcut)
            .expect_err("占用中的快捷键不能改绑成功");
        assert!(error.contains("占用") || error.contains("1409"), "{error}");
        assert_eq!(runtime_b.status().shortcut.state, HotkeyState::Conflict);
        let suggestion = runtime_b.status().shortcut.suggestions[0].clone();
        // 通过托盘菜单“改用候选”命令路径完成改键，覆盖菜单消息到事务改键的接线。
        let host_b_menu = runtime_b.host_window_raw();
        assert_ne!(
            unsafe { PostMessageW(host_b_menu as HWND, WM_COMMAND, MENU_REBIND as WPARAM, 0) },
            0
        );
        pump_until(&mut runtime_b, Duration::from_secs(2), |rt| {
            rt.status().shortcut.state == HotkeyState::Active
        });
        let rebound = runtime_b.status();
        assert_eq!(rebound.shortcut.state, HotkeyState::Active);
        assert_eq!(
            rebound.shortcut.active.as_deref(),
            Some(suggestion.as_str())
        );
        assert!(rebound.shortcut.suggestions.is_empty());
        assert_eq!(
            runtime_a.status().shortcut.state,
            HotkeyState::Active,
            "B 改用候选不应影响 A 的热键"
        );

        // 已是激活态时改绑到冲突组合必须失败并继续保留原快捷键。
        let error = runtime_b
            .rebind_shortcut(&shortcut)
            .expect_err("激活态改绑到冲突组合应失败");
        assert!(
            error.contains("占用") || error.contains("1409") || error.contains("继续保留"),
            "{error}"
        );
        let still = runtime_b.status();
        assert_eq!(still.shortcut.state, HotkeyState::Active);
        assert_eq!(still.shortcut.active.as_deref(), Some(suggestion.as_str()));

        // B 在冲突解除后获得 id=1；投递 WM_HOTKEY 应可切换，证明新注册真实生效。
        let host_b = runtime_b.host_window_raw();
        assert_ne!(unsafe { PostMessageW(host_b as HWND, WM_HOTKEY, 1, 0) }, 0);
        pump_until(&mut runtime_b, Duration::from_secs(2), |rt| {
            rt.status().visible
        });
        assert!(runtime_b.status().visible, "改键成功后 WM_HOTKEY 应生效");

        let cleanup_b = runtime_b.shutdown();
        assert_cleanup_complete(&cleanup_b);
        let cleanup_a = runtime_a.shutdown();
        assert_cleanup_complete(&cleanup_a);
        drop(runtime_b);
        drop(runtime_a);

        // 退出后原快捷键和候选快捷键都应释放，可被新 profile 真实注册。
        let profile_c = unique_tag("profile-c");
        let mut runtime_c = PlatformRuntime::start(
            hidden_config(&profile_c, &shortcut),
            Box::new(NativeShellUi::new()),
        )
        .expect("A 退出后原快捷键应可重新注册");
        assert_eq!(runtime_c.status().shortcut.state, HotkeyState::Active);
        let profile_d = unique_tag("profile-d");
        let mut runtime_d = PlatformRuntime::start(
            hidden_config(&profile_d, &suggestion),
            Box::new(NativeShellUi::new()),
        )
        .expect("B 退出后候选快捷键应可重新注册");
        assert_eq!(runtime_d.status().shortcut.state, HotkeyState::Active);
        let cleanup_c = runtime_c.shutdown();
        assert_cleanup_complete(&cleanup_c);
        let cleanup_d = runtime_d.shutdown();
        assert_cleanup_complete(&cleanup_d);
    });
}

/// 捕获运行时对外发出的通知，验证冲突和托盘不可用会传给 P09 适配器接口。
struct RecordingUi {
    inner: NativeShellUi,
    notices: Arc<Mutex<Vec<SessionNotice>>>,
}

impl RecordingUi {
    /// 创建带原生窗口和共享通知记录列表的测试适配器。
    fn new(notices: Arc<Mutex<Vec<SessionNotice>>>) -> Self {
        Self {
            inner: NativeShellUi::new(),
            notices,
        }
    }
}

impl LauncherUi for RecordingUi {
    /// 直接复用原生窗口显示，通知观察与窗口行为解耦。
    fn show(&self, placement: &runba_platform::WindowPlacement) -> Result<(), String> {
        self.inner.show(placement)
    }

    /// 复用原生窗口隐藏逻辑。
    fn hide(&self) -> Result<(), String> {
        self.inner.hide()
    }

    /// 复用原生窗口重新定位逻辑。
    fn relocate(&self, placement: &runba_platform::WindowPlacement) -> Result<(), String> {
        self.inner.relocate(placement)
    }

    /// 返回真实窗口可见性。
    fn is_visible(&self) -> bool {
        self.inner.is_visible()
    }

    /// 返回真实窗口矩形。
    fn visible_rect(&self) -> Option<Rect> {
        self.inner.visible_rect()
    }

    /// 记录平台通知供断言 P09 能收到冲突信息。
    fn on_notice(&self, notice: &SessionNotice) {
        self.notices
            .lock()
            .expect("通知记录锁未损坏")
            .push(notice.clone());
    }

    /// 关闭底层原生窗口。
    fn close(&self) {
        self.inner.close();
    }
}

/// P09 协调接口应收到托盘不可用和热键冲突通知，并可通过 `poll` 非阻塞消费 IPC/信号。
#[test]
fn launcher_ui_receives_conflict_notice_and_poll_does_not_dispatch_messages() {
    let _hotkey_guard = lock_hotkey_tests();
    let desktop = PrivateDesktop::new(&unique_tag("notice"));
    desktop.run(|| {
        let shortcut = choose_free_test_hotkey();
        let profile_a = unique_tag("notice-a");
        let mut runtime_a = PlatformRuntime::start(
            hidden_config(&profile_a, &shortcut),
            Box::new(NativeShellUi::new()),
        )
        .expect("启动通知测试 A 失败");
        let profile_b = unique_tag("notice-b");
        let notices = Arc::new(Mutex::new(Vec::new()));
        let mut runtime_b = PlatformRuntime::start(
            hidden_config(&profile_b, &shortcut),
            Box::new(RecordingUi::new(notices.clone())),
        )
        .expect("启动通知测试 B 失败");
        let status = runtime_b.status();
        assert_eq!(status.shortcut.state, HotkeyState::Conflict);
        assert!(!status.shortcut.suggestions.is_empty());
        let recorded = notices.lock().expect("通知记录锁未损坏").clone();
        assert!(
            recorded.iter().any(|notice| matches!(
                notice,
                SessionNotice::HotkeyConflict {
                    requested,
                    suggestions,
                    fallback_entries,
                    ..
                } if requested == &shortcut
                    && !suggestions.is_empty()
                    && fallback_entries.iter().any(|item| item == "runba toggle")
            )),
            "应收到热键冲突通知: {recorded:?}"
        );
        if !status.tray.available {
            assert!(
                recorded
                    .iter()
                    .any(|notice| matches!(notice, SessionNotice::TrayUnavailable { .. })),
                "托盘不可用应通知上层: {recorded:?}"
            );
        }
        // poll 不调用 PeekMessage；先投递 WM_COMMAND 不立刻处理，再 pump_events 处理一次。
        let host_b = runtime_b.host_window_raw();
        assert_ne!(
            unsafe { PostMessageW(host_b as HWND, WM_COMMAND, MENU_TOGGLE as WPARAM, 0) },
            0
        );
        let polled = runtime_b.poll().expect("poll 不应失败");
        assert_eq!(
            polled.processed, 0,
            "未分发线程消息前 poll 不应看到 WM_COMMAND"
        );
        assert!(!runtime_b.status().visible);
        pump_until(&mut runtime_b, Duration::from_secs(2), |rt| {
            rt.status().visible
        });
        assert!(runtime_b.status().visible);

        let cleanup_b = runtime_b.shutdown();
        assert_cleanup_complete(&cleanup_b);
        let cleanup_a = runtime_a.shutdown();
        assert_cleanup_complete(&cleanup_a);
    });
}

/// 创建私有桌面内的测试目标窗口，用于观察显示/隐藏时的焦点捕获与恢复。
fn create_focus_target() -> HWND {
    let class_name = wide("RunbaTestFocusTarget");
    let title = wide("RunbaFocusTarget");
    let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let mut wc: WNDCLASSEXW = unsafe { std::mem::zeroed() };
    wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(DefWindowProcW);
    wc.hInstance = hinstance;
    wc.hCursor = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) };
    wc.hbrBackground = (COLOR_WINDOW + 1) as HBRUSH;
    wc.lpszClassName = class_name.as_ptr();
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        let code = unsafe { GetLastError() };
        assert_eq!(code, 1410, "注册焦点目标窗口类失败：{code}");
    }
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            40,
            40,
            320,
            200,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    };
    assert!(!hwnd.is_null(), "创建焦点目标窗口失败");
    hwnd
}

/// 验证显示捕获先前前台窗口、隐藏后恢复焦点，并记录在状态与退出清理报告中。
///
/// 私有桌面不是当前输入桌面时系统可能不允许真实激活，故把前台设置结果作为分支证据：
/// 若系统允许设置目标窗口为前台则断言完整恢复；若不支持则至少断言平台真实记录了
/// 尝试与系统返回原因，不把未恢复伪报成成功。
#[test]
fn hide_restores_previous_foreground_when_platform_allows() {
    let _hotkey_guard = lock_hotkey_tests();
    let desktop = PrivateDesktop::new(&unique_tag("focus"));
    desktop.run(|| {
        let target = create_focus_target();
        // 非输入桌面不能激活窗口，使用不激活显示观察普通显隐与清理；真实焦点恢复
        // 在输入桌面验收，这里只断言平台如实记录结果而不伪造成功。
        unsafe {
            ShowWindow(target, SW_SHOWNOACTIVATE);
        }
        let initial_foreground = unsafe { GetForegroundWindow() };
        let foreground_available = initial_foreground == target;

        let profile = unique_tag("profile-focus");
        let shortcut = choose_free_test_hotkey();
        let config = hidden_config(&profile, &shortcut);
        let mut runtime = PlatformRuntime::start(config, Box::new(NativeShellUi::new()))
            .expect("启动焦点测试失败");
        let shown = runtime.show().expect("显示失败");
        assert!(shown.visible);
        let hidden = runtime.hide().expect("隐藏失败");
        assert!(!hidden.visible);
        let restore = hidden
            .last_focus_restore
            .clone()
            .expect("隐藏后应记录焦点恢复");
        if foreground_available {
            assert!(restore.attempted, "有先前前台窗口时应尝试恢复");
            assert!(restore.restored, "恢复失败原因: {:?}", restore.reason);
            assert_eq!(
                unsafe { GetForegroundWindow() },
                target,
                "隐藏后应恢复到先前目标窗口"
            );
        } else {
            // 不能伪造成功：若系统未允许私有桌面设前台，则必须如实记录尝试/结果。
            assert!(
                restore.attempted || restore.reason.is_some(),
                "未设置前台时也应真实记录焦点恢复结果: {restore:?}"
            );
        }

        let cleanup = runtime.shutdown();
        assert_cleanup_complete(&cleanup);
        // 安全：目标窗口由本测试创建，销毁后结束私有桌面测试线程。
        let destroyed = unsafe { DestroyWindow(target) };
        assert_ne!(destroyed, 0, "销毁焦点目标窗口失败");
    });
}

/// 在泵动私有桌面会话的同时发送 IPC 请求并返回有界响应。
fn send_request_while_pumping(
    runtime: &mut PlatformRuntime,
    profile: &str,
    request: SessionRequest,
) -> Result<SessionStatus, RequestError> {
    let profile = profile.to_owned();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(request_with_timeout(
            &profile,
            request,
            Duration::from_secs(2),
        ));
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let outcome = runtime
            .pump_events(Some(Duration::from_millis(5)))
            .expect("泵消息失败");
        assert!(!outcome.quit_requested, "IPC 测试不应触发退出");
        if let Ok(result) = receiver.try_recv() {
            return result;
        }
        assert!(Instant::now() < deadline, "等待 IPC 打开文件响应超时");
    }
}

/// 首次启动和已有实例 IPC 均原样转交含空格中文的 `.runba` 路径，并拒绝错误后缀/失效文件。
#[test]
fn ipc_open_file_forwards_unicode_path_and_rejects_invalid_paths() {
    let _hotkey_guard = lock_hotkey_tests();
    let desktop = PrivateDesktop::new(&unique_tag("open-file"));
    desktop.run(|| {
        let profile = unique_tag("profile-open-file");
        let shortcut = choose_free_test_hotkey();
        let dir = std::env::temp_dir().join(unique_tag("runba-open-file-test"));
        std::fs::create_dir_all(&dir).expect("创建打开文件测试目录");
        let first = dir.join("插件 包 一.runba");
        let second = dir.join("Plugin Two.runba");
        let invalid = dir.join("bad.zip");
        let missing = dir.join("空闲.runba");
        std::fs::write(&first, b"zip").expect("写入首个测试包");
        std::fs::write(&second, b"zip").expect("写入第二个测试包");
        std::fs::write(&invalid, b"zip").expect("写入错误后缀测试文件");

        let mut runtime = PlatformRuntime::start_with_open_file(
            hidden_config(&profile, &shortcut),
            Box::new(NativeShellUi::new()),
            Some(first.clone()),
        )
        .expect("带首个插件包路径启动失败");
        assert_eq!(runtime.take_open_files(), vec![first.clone()]);
        assert!(runtime.take_open_files().is_empty());

        let response = send_request_while_pumping(
            &mut runtime,
            &profile,
            SessionRequest::OpenFile(second.clone()),
        )
        .expect("已有实例应接受合法打开请求");
        assert_eq!(response.profile, profile);
        assert_eq!(runtime.take_open_files(), vec![second]);

        let rejected =
            send_request_while_pumping(&mut runtime, &profile, SessionRequest::OpenFile(invalid))
                .expect_err("错误后缀必须被拒绝");
        assert!(
            matches!(rejected, RequestError::Rejected(_)),
            "{rejected:?}"
        );
        let missing_rejected =
            send_request_while_pumping(&mut runtime, &profile, SessionRequest::OpenFile(missing))
                .expect_err("失效路径必须被拒绝");
        assert!(
            matches!(missing_rejected, RequestError::Rejected(_)),
            "{missing_rejected:?}"
        );
        assert!(runtime.take_open_files().is_empty());

        let cleanup = runtime.shutdown();
        assert_cleanup_complete(&cleanup);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

/// 首次启动前校验失效路径，拒绝时不创建平台会话或占用互斥量。
#[test]
fn start_with_open_file_rejects_stale_path_before_lock() {
    let _hotkey_guard = lock_hotkey_tests();
    let desktop = PrivateDesktop::new(&unique_tag("open-file-stale"));
    desktop.run(|| {
        let profile = unique_tag("profile-open-stale");
        let shortcut = choose_free_test_hotkey();
        let dir = std::env::temp_dir().join(unique_tag("runba-open-stale"));
        std::fs::create_dir_all(&dir).expect("创建失效路径测试目录");
        let missing = dir.join("不存在.runba");
        let error = PlatformRuntime::start_with_open_file(
            hidden_config(&profile, &shortcut),
            Box::new(NativeShellUi::new()),
            Some(missing),
        )
        .err()
        .expect("失效路径应拒绝启动");
        assert!(
            error.contains("失效") || error.contains("不存在"),
            "{error}"
        );
        // 拒绝发生在获取单实例前，随后普通启动仍可成功。
        let mut runtime = PlatformRuntime::start(
            hidden_config(&profile, &shortcut),
            Box::new(NativeShellUi::new()),
        )
        .expect("拒绝失效路径后应能正常启动");
        let cleanup = runtime.shutdown();
        assert_cleanup_complete(&cleanup);
        let _ = std::fs::remove_dir_all(&dir);
    });
}
