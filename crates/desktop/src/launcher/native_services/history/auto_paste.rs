// @author kongweiguang

//! P20k 自动粘贴适配器与 P25c 原前台目标校验。
//!
//! 自动粘贴只在宿主于启动器获得焦点前显式捕获过原前台交互目标、且粘贴时目标仍
//! 有效并确认为当前前台窗口时才执行；没有目标、目标失效、目标切换或平台输入发送
//! 失败都会返回错误，由 P20h 历史服务按既定契约退回复制并给出反馈，绝不把失败伪装
//! 成粘贴成功，也绝不向不确定窗口投递按键。构造、`available` 与目标校验均不发送
//! 任何输入；只有 `paste` 才转交平台驱动执行一次按键序列。

use std::sync::{Arc, Mutex, MutexGuard};

use runba_clipboard_native::{
    InteractiveTarget, NativeError, NativeErrorKind, foreground_interactive_target, send_paste_to,
    validate_interactive_target,
};
use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{ClipboardAutoPasteBackend, HostAccessContext};

/// 宿主最近一次在启动器显示前捕获的原前台交互目标。
///
/// 目标只保留内存中的句柄与进程/线程标识用于粘贴前复核，不写日志、不持久化、
/// 不暴露给插件；宿主在启动器隐藏、退出或重新捕获时覆盖/清除。
static CAPTURED_TARGET: Mutex<Option<InteractiveTarget>> = Mutex::new(None);

/// 记录宿主在启动器取得前台前捕获的原前台目标；返回是否捕获到明确目标。
///
/// 必须由桌面运行时在启动器显示/激活之前调用；若调用时前台已是 Runba 自身或
/// 桌面壳，平台查询返回 None 并清除旧目标，避免复用过期窗口误投递。
pub(crate) fn capture_previous_paste_target() -> bool {
    let target = foreground_interactive_target();
    *lock_target() = target;
    target.is_some()
}

/// 清除已捕获的原前台目标；启动器隐藏、退出或目标已消费后由宿主调用。
pub(crate) fn clear_previous_paste_target() {
    *lock_target() = None;
}

/// 安全获取目标锁；锁中毒时恢复内部状态，避免一次 panic 永久禁用自动粘贴。
fn lock_target() -> MutexGuard<'static, Option<InteractiveTarget>> {
    CAPTURED_TARGET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 自动粘贴平台驱动端口；测试可注入假目标并记录是否尝试发送输入。
pub trait AutoPasteDriver: Send + Sync {
    /// 查询宿主显式捕获的原前台交互目标；不得读取当前前台或发送输入。
    fn captured_target(&self) -> Option<InteractiveTarget>;

    /// 只读校验捕获的目标仍是明确的交互窗口，不要求它此刻已经在前台。
    fn target_is_valid(&self, target: InteractiveTarget) -> bool;

    /// 复核目标仍是当前明确前台窗口后发送一次粘贴按键；失败返回稳定错误。
    fn send_paste(&self, target: InteractiveTarget) -> Result<(), NativeError>;
}

/// 生产平台驱动：只读取显式捕获目标、只读校验窗口状态并转交受控粘贴。
struct SystemAutoPasteDriver;

impl AutoPasteDriver for SystemAutoPasteDriver {
    /// 返回宿主捕获的原前台目标，不查询当前前台，避免把 Runba 自身当目标。
    fn captured_target(&self) -> Option<InteractiveTarget> {
        *lock_target()
    }

    /// 只读校验窗口仍存在且属于原进程/线程，不发送输入或改变焦点。
    fn target_is_valid(&self, target: InteractiveTarget) -> bool {
        validate_interactive_target(target)
    }

    /// 发送前确认捕获目标未被替换，再交由平台隔离层复核当前前台并发送一次粘贴。
    fn send_paste(&self, target: InteractiveTarget) -> Result<(), NativeError> {
        if self.captured_target() != Some(target) {
            return Err(NativeError::unavailable(
                "原自动粘贴目标已更新，取消自动粘贴并退回复制",
            ));
        }
        send_paste_to(target)
    }
}

/// Windows/非 Windows 自动粘贴后端；非 Windows 平台因目标端口返回不可用而退回复制。
pub struct NativeClipboardAutoPasteBackend {
    driver: Arc<dyn AutoPasteDriver>,
}

impl std::fmt::Debug for NativeClipboardAutoPasteBackend {
    /// 仅输出适配器类型，不暴露前台窗口、进程标识或捕获目标。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NativeClipboardAutoPasteBackend")
    }
}

impl NativeClipboardAutoPasteBackend {
    /// 构造生产自动粘贴适配器；构造阶段不检查真实前台窗口或捕获目标。
    pub fn new() -> Self {
        Self {
            driver: Arc::new(SystemAutoPasteDriver),
        }
    }

    /// 使用显式驱动构造，供测试注入内存替身而不触碰真实前台输入。
    #[cfg(test)]
    pub fn with_driver(driver: Arc<dyn AutoPasteDriver>) -> Self {
        Self { driver }
    }
}

impl Default for NativeClipboardAutoPasteBackend {
    /// 与 `new` 一致，方便桌面组合根直接注入生产适配器。
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardAutoPasteBackend for NativeClipboardAutoPasteBackend {
    /// 只有捕获到仍有效的原前台交互目标时才报告自动粘贴可用；不读取当前前台。
    fn available(&self) -> bool {
        let Some(target) = self.driver.captured_target() else {
            return false;
        };
        self.driver.target_is_valid(target)
    }

    /// 复核上下文与捕获目标有效性后向明确目标发送粘贴；任何不确定状态失败并退回复制。
    fn paste(&self, context: &HostAccessContext) -> HostServiceResult<()> {
        ensure_paste_context(context)?;
        let target = self.driver.captured_target().ok_or_else(|| {
            HostServiceError::new(
                ErrorCode::Unavailable,
                "当前没有明确的自动粘贴目标，已退回复制",
            )
        })?;
        if !self.driver.target_is_valid(target) {
            return Err(HostServiceError::new(
                ErrorCode::Unavailable,
                "原自动粘贴目标已失效或不再明确，已退回复制",
            ));
        }
        self.driver.send_paste(target).map_err(map_native_error)
    }
}

/// 复核访问上下文必要身份字段；真正权限/代次/焦点仍由 P20h 服务栈先行核验。
fn ensure_paste_context(context: &HostAccessContext) -> HostServiceResult<()> {
    if context.plugin_id.trim().is_empty()
        || context.command_id.trim().is_empty()
        || context.request_id.trim().is_empty()
    {
        return Err(HostServiceError::new(
            ErrorCode::PermissionDenied,
            "自动粘贴调用缺少有效授权上下文",
        ));
    }
    Ok(())
}

/// 将平台驱动错误映射为稳定 v1 错误码，不携带前台窗口或进程信息。
fn map_native_error(error: NativeError) -> HostServiceError {
    let code = match error.kind {
        NativeErrorKind::Unsupported => ErrorCode::Unsupported,
        NativeErrorKind::Unavailable => ErrorCode::Unavailable,
        NativeErrorKind::ResourceLimit => ErrorCode::ResourceLimit,
    };
    HostServiceError::new(code, error.message)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// 内存自动粘贴驱动：显式设置捕获目标与校验结果，不读取真实前台窗口。
    struct FakePasteDriver {
        state: Mutex<FakeDriverState>,
    }

    #[derive(Default)]
    struct FakeDriverState {
        target: Option<InteractiveTarget>,
        target_valid: bool,
        fail_send: bool,
        sent: Vec<InteractiveTarget>,
        target_queries: usize,
        validity_queries: usize,
    }

    impl FakePasteDriver {
        /// 创建默认无捕获目标、默认无效的替身。
        fn new() -> Self {
            Self {
                state: Mutex::new(FakeDriverState::default()),
            }
        }

        /// 设置捕获目标与只读校验结果。
        fn set_target(&self, target: Option<InteractiveTarget>, valid: bool) {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.target = target;
            state.target_valid = valid;
        }

        /// 切换发送失败结果，验证失败映射而不会伪报粘贴成功。
        fn set_fail_send(&self, fail: bool) {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .fail_send = fail;
        }

        /// 读取测试记录的目标查询与校验次数。
        fn counts(&self) -> (usize, usize) {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (state.target_queries, state.validity_queries)
        }

        /// 读取实际发送过的目标副本。
        fn sent(&self) -> Vec<InteractiveTarget> {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .sent
                .clone()
        }
    }

    impl AutoPasteDriver for FakePasteDriver {
        /// 记录目标查询并返回测试设定的捕获目标。
        fn captured_target(&self) -> Option<InteractiveTarget> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.target_queries += 1;
            state.target
        }

        /// 记录只读校验并返回预设有效性。
        fn target_is_valid(&self, _target: InteractiveTarget) -> bool {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.validity_queries += 1;
            state.target_valid
        }

        /// 仅在目标仍与捕获值一致且预置允许时记录发送，绝不触碰真实输入。
        fn send_paste(&self, target: InteractiveTarget) -> Result<(), NativeError> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.target != Some(target) {
                return Err(NativeError::unavailable("测试目标已切换"));
            }
            if state.fail_send {
                return Err(NativeError::unavailable("测试输入失败"));
            }
            state.sent.push(target);
            Ok(())
        }
    }

    /// 构造测试上下文，不对应真实插件或数据目录。
    fn test_context() -> HostAccessContext {
        HostAccessContext {
            plugin_id: "dev.runba.p20.native".to_owned(),
            plugin_version: "1.0.0".to_owned(),
            command_id: "paste".to_owned(),
            request_id: "request-paste".to_owned(),
            instance_id: "instance-paste".to_owned(),
            generation: 1,
            data_dir: PathBuf::from("runba-test-placeholder"),
            dark: false,
        }
    }

    /// 构造后端与假驱动，确保测试发送的目标为内存编号。
    fn fake_backend() -> (NativeClipboardAutoPasteBackend, Arc<FakePasteDriver>) {
        let driver = Arc::new(FakePasteDriver::new());
        (
            NativeClipboardAutoPasteBackend::with_driver(driver.clone()),
            driver,
        )
    }

    /// 没有捕获目标时可用性为 false，paste 明确失败且不调用发送。
    #[test]
    fn no_captured_target_falls_back_without_input() {
        let (backend, driver) = fake_backend();
        assert!(!backend.available());
        let context = test_context();
        let error = backend.paste(&context).expect_err("无目标必须拒绝自动粘贴");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(driver.sent().is_empty());
    }

    /// 目标失效时即使存在捕获值也不可用，paste 在发送前拒绝。
    #[test]
    fn invalid_captured_target_falls_back_without_input() {
        let (backend, driver) = fake_backend();
        let target = InteractiveTarget {
            window: 11,
            process_id: 22,
            thread_id: 33,
        };
        driver.set_target(Some(target), false);
        assert!(!backend.available());
        let context = test_context();
        let error = backend
            .paste(&context)
            .expect_err("失效目标必须拒绝自动粘贴");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(driver.sent().is_empty());
    }

    /// 目标有效时只执行一次发送；发送失败映射为稳定错误便于服务退回复制。
    #[test]
    fn captured_target_is_validated_and_sent_once_or_fails_cleanly() {
        let (backend, driver) = fake_backend();
        let target = InteractiveTarget {
            window: 11,
            process_id: 22,
            thread_id: 33,
        };
        driver.set_target(Some(target), true);
        assert!(backend.available());
        let context = test_context();
        backend.paste(&context).expect("目标有效时应调用驱动");
        assert_eq!(driver.sent(), vec![target]);
        let (target_queries, validity_queries) = driver.counts();
        assert!(
            target_queries >= 2 && validity_queries >= 2,
            "可用性检查与粘贴前都应复核捕获目标"
        );

        driver.set_fail_send(true);
        let error = backend.paste(&context).expect_err("发送失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(driver.sent(), vec![target], "失败发送不得记录成功目标");
    }

    /// 空壳上下文必须在查询捕获目标与发送输入前被拒绝。
    #[test]
    fn invalid_context_is_rejected_before_target_or_input() {
        let (backend, driver) = fake_backend();
        driver.set_target(
            Some(InteractiveTarget {
                window: 1,
                process_id: 2,
                thread_id: 3,
            }),
            true,
        );
        let mut context = test_context();
        context.plugin_id.clear();
        let error = backend.paste(&context).expect_err("无效上下文必须拒绝");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert!(driver.sent().is_empty());
        assert_eq!(
            driver.counts(),
            (0, 0),
            "上下文校验失败时不应查询目标或校验窗口"
        );
    }
}
