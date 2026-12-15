// @author kongweiguang

//! P20k 自动粘贴适配器与 P25c 原前台目标校验、P25c4 主线程安全交接。
//!
//! 自动粘贴只在宿主于启动器获得焦点前显式捕获过原前台交互目标、且粘贴时目标仍
//! 有效时才执行。真正发送按键前，必须先通过 [`PasteHandoff`] 请求主线程隐藏启动器
//! 并核对原目标仍为明确前台窗口；没有端口、没有目标、目标失效、主线程回绝、超时、
//! 取消或平台输入发送失败都会返回错误，由 P20h 历史服务按既定契约退回复制并给出
//! 反馈，绝不把失败伪装成粘贴成功，也绝不向不确定窗口投递按键。构造、`available`
//! 与目标校验均不发送任何输入；只有主线程回执成功后的 `paste` 路径才转交平台驱动
//! 执行一次按键序列。

use std::sync::{Arc, Mutex, MutexGuard};

use runba_clipboard_native::{
    InteractiveTarget, NativeError, NativeErrorKind, foreground_interactive_target, send_paste_to,
    validate_interactive_target,
};
use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{ClipboardAutoPasteBackend, HostAccessContext};

use super::handoff::{PasteHandoff, REJECT_CANCELLED, REJECT_TARGET_INVALID};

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

/// 清除已捕获的原前台目标；启动器普通隐藏、退出或目标已消费后由宿主调用。
pub(crate) fn clear_previous_paste_target() {
    *lock_target() = None;
}

/// 只读复核目标仍是明确交互窗口；供主线程隐藏后与后续运行时接线复核使用。
pub(crate) fn paste_target_is_valid(target: InteractiveTarget) -> bool {
    validate_interactive_target(target)
}

/// 只读复核目标就是当前明确前台交互窗口；无前台、仍是 Runba 自身或已切换均返回 false。
pub(crate) fn paste_target_is_foreground(target: InteractiveTarget) -> bool {
    foreground_interactive_target() == Some(target)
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

    /// 清除捕获目标，防止一次粘贴失败/完成后的旧目标被后续请求复用。
    fn clear_target(&self) {}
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

    /// 消费后立即清除全局捕获目标，避免失败或成功后旧窗口被再次自动粘贴。
    fn clear_target(&self) {
        clear_previous_paste_target();
    }
}

/// Windows/非 Windows 自动粘贴后端；未注入主线程交接端口时安全不可用并退回复制。
pub struct NativeClipboardAutoPasteBackend {
    driver: Arc<dyn AutoPasteDriver>,
    handoff: Option<Arc<dyn PasteHandoff>>,
}

impl std::fmt::Debug for NativeClipboardAutoPasteBackend {
    /// 仅输出适配器类型，不暴露前台窗口、进程标识、捕获目标或交接端口细节。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NativeClipboardAutoPasteBackend")
    }
}

impl NativeClipboardAutoPasteBackend {
    /// 构造未注入交接端口的生产适配器；构造阶段不检查真实前台窗口或捕获目标。
    pub fn new() -> Self {
        Self {
            driver: Arc::new(SystemAutoPasteDriver),
            handoff: None,
        }
    }

    /// 注入主线程交接队列构造生产适配器；只保存端口，不触发隐藏/粘贴动作。
    pub fn with_handoff(handoff: Arc<dyn PasteHandoff>) -> Self {
        Self {
            driver: Arc::new(SystemAutoPasteDriver),
            handoff: Some(handoff),
        }
    }

    /// 使用显式驱动构造且不注入交接端口，供测试验证未接线时拒绝自动粘贴。
    #[cfg(test)]
    pub fn with_driver(driver: Arc<dyn AutoPasteDriver>) -> Self {
        Self {
            driver,
            handoff: None,
        }
    }

    /// 使用显式驱动和交接端口构造，供测试注入内存替身而不触碰真实前台输入。
    #[cfg(test)]
    pub fn with_driver_and_handoff(
        driver: Arc<dyn AutoPasteDriver>,
        handoff: Arc<dyn PasteHandoff>,
    ) -> Self {
        Self {
            driver,
            handoff: Some(handoff),
        }
    }
}

impl Default for NativeClipboardAutoPasteBackend {
    /// 与 `new` 一致，默认无交接端口并安全拒绝，避免组合根遗漏注入时误发送输入。
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardAutoPasteBackend for NativeClipboardAutoPasteBackend {
    /// 只有交接端口已接线且捕获到仍有效的原前台交互目标时才报告可用；不读取当前前台。
    fn available(&self) -> bool {
        if self.handoff.is_none() {
            return false;
        }
        let Some(target) = self.driver.captured_target() else {
            return false;
        };
        self.driver.target_is_valid(target)
    }

    /// 校验上下文与目标后先等待主线程隐藏并确认前台匹配，成功后才发送一次粘贴。
    ///
    /// 主线程交接失败时直接返回其 unavailable 原因，不调用 `send_paste`；无论成功
    /// 或失败都会调用 `finish(success)` 并清除捕获目标，方便主循环恢复界面和防止复用。
    fn paste(&self, context: &HostAccessContext) -> HostServiceResult<()> {
        ensure_paste_context(context)?;
        let Some(handoff) = self.handoff.as_ref() else {
            return Err(paste_unavailable(
                "自动粘贴主线程交接端口未接线，已退回复制",
            ));
        };
        let Some(target) = self.driver.captured_target() else {
            return Err(paste_unavailable("当前没有明确的自动粘贴目标，已退回复制"));
        };
        if !self.driver.target_is_valid(target) {
            self.driver.clear_target();
            return Err(paste_unavailable(REJECT_TARGET_INVALID));
        }
        let result = match handoff.prepare(target) {
            Ok(permit) => {
                // 主线程确认后、真正发送前再次核对撤权/退出取消代次，避免确认瞬间
                // 发生撤权或退出时仍向原目标投递输入；取消许可也必须回传失败完成事件。
                if permit.is_cancelled() {
                    let error = paste_unavailable(REJECT_CANCELLED);
                    handoff.finish(permit, false);
                    Err(error)
                } else {
                    let result = self.driver.send_paste(target).map_err(map_native_error);
                    handoff.finish(permit, result.is_ok());
                    result
                }
            }
            Err(error) => Err(error),
        };
        self.driver.clear_target();
        result
    }

    /// 撤权/退出时同步取消尚未完成的主线程交接，避免后台命令线程悬挂到超时。
    fn cancel_pending(&self) {
        if let Some(handoff) = &self.handoff {
            handoff.cancel_pending();
        }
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

/// 构造自动粘贴失败的统一 unavailable 错误，只使用静态中文原因，不回显目标窗口信息。
fn paste_unavailable(message: &'static str) -> HostServiceError {
    HostServiceError::new(ErrorCode::Unavailable, message)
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
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::super::handoff::{
        PasteHandoffCompletion, PasteHandoffPermit, PasteHandoffQueue, REJECT_FOCUS_MISMATCH,
    };
    use super::*;

    /// 读取测试事件记录；测试替身共用该队列验证 prepare/send/finish/clear 顺序。
    fn event_log(events: &Mutex<Vec<&'static str>>) -> Vec<&'static str> {
        events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 内存自动粘贴驱动：显式设置捕获目标与校验结果，不读取真实前台窗口。
    struct FakePasteDriver {
        state: Mutex<FakeDriverState>,
        events: Arc<Mutex<Vec<&'static str>>>,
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
        /// 创建默认无捕获目标、默认无效的替身，并共用事件队列记录发送/清理顺序。
        fn new(events: Arc<Mutex<Vec<&'static str>>>) -> Self {
            Self {
                state: Mutex::new(FakeDriverState::default()),
                events,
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
            self.events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push("send");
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

        /// 记录目标清理并清空测试目标；真实驱动清除全局捕获目标。
        fn clear_target(&self) {
            self.events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push("clear");
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .target = None;
        }
    }

    /// 内存主线程交接替身：记录 prepare/finish/cancel 调用及成功或失败结果。
    struct FakeHandoff {
        state: Mutex<FakeHandoffState>,
        events: Arc<Mutex<Vec<&'static str>>>,
    }

    struct FakeHandoffState {
        fail_prepare: Option<&'static str>,
        cancel_permit_after_prepare: bool,
        prepares: Vec<InteractiveTarget>,
        finishes: Vec<bool>,
        cancel_calls: usize,
        next_permit_id: u64,
    }

    impl Default for FakeHandoffState {
        /// 初始化默认成功的交接替身状态与递增许可 ID，避免返回重复请求 ID。
        fn default() -> Self {
            Self {
                fail_prepare: None,
                cancel_permit_after_prepare: false,
                prepares: Vec::new(),
                finishes: Vec::new(),
                cancel_calls: 0,
                next_permit_id: 1,
            }
        }
    }

    impl FakeHandoff {
        /// 创建默认成功的交接替身，共享事件队列核对调用顺序。
        fn new(events: Arc<Mutex<Vec<&'static str>>>) -> Self {
            Self {
                state: Mutex::new(FakeHandoffState::default()),
                events,
            }
        }

        /// 设置 prepare 返回的静态失败原因，模拟隐藏失败或前台切换。
        fn set_fail_prepare(&self, reason: Option<&'static str>) {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .fail_prepare = reason;
        }

        /// 令 prepare 返回已取消许可，确定性验证后台发送前的撤权/退出检查。
        fn set_cancel_permit_after_prepare(&self, cancel: bool) {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .cancel_permit_after_prepare = cancel;
        }

        /// 读取 prepare 收到的目标列表。
        fn prepares(&self) -> Vec<InteractiveTarget> {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .prepares
                .clone()
        }

        /// 读取 finish 记录的粘贴结果列表。
        fn finishes(&self) -> Vec<bool> {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .finishes
                .clone()
        }

        /// 读取 cancel_pending 调用次数。
        fn cancel_calls(&self) -> usize {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .cancel_calls
        }
    }

    impl PasteHandoff for FakeHandoff {
        /// 记录 prepare 调用并返回预设失败或测试许可，绝不隐藏真实窗口。
        fn prepare(&self, target: InteractiveTarget) -> HostServiceResult<PasteHandoffPermit> {
            self.events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push("prepare");
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.prepares.push(target);
            if let Some(reason) = state.fail_prepare {
                return Err(HostServiceError::new(ErrorCode::Unavailable, reason));
            }
            let id = state.next_permit_id;
            state.next_permit_id = state.next_permit_id.wrapping_add(1).max(1);
            if state.cancel_permit_after_prepare {
                Ok(PasteHandoffPermit::synthetic_cancelled(id))
            } else {
                Ok(PasteHandoffPermit::synthetic(id))
            }
        }

        /// 记录最终粘贴结果，供测试验证成功/失败/取消都收尾。
        fn finish(&self, _permit: PasteHandoffPermit, success: bool) {
            self.events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push("finish");
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .finishes
                .push(success);
        }

        /// 记录取消调用，验证撤权/退出会传递到交接端口。
        fn cancel_pending(&self) {
            self.events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push("cancel");
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .cancel_calls += 1;
        }
    }

    /// 构造测试目标；仅内存编号，不对应真实窗口。
    fn test_target() -> InteractiveTarget {
        InteractiveTarget {
            window: 11,
            process_id: 22,
            thread_id: 33,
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

    /// 测试后端装配，集中持有假驱动/交接/事件记录，避免复杂元组类型触发 clippy 告警。
    struct FakeBackendRig {
        backend: NativeClipboardAutoPasteBackend,
        driver: Arc<FakePasteDriver>,
        handoff: Arc<FakeHandoff>,
        events: Arc<Mutex<Vec<&'static str>>>,
    }

    /// 构造后端、假驱动、假交接端口与共享事件队列，确保测试不触碰真实前台输入。
    fn fake_backend() -> FakeBackendRig {
        let events = Arc::new(Mutex::new(Vec::new()));
        let driver = Arc::new(FakePasteDriver::new(Arc::clone(&events)));
        let handoff = Arc::new(FakeHandoff::new(Arc::clone(&events)));
        let backend = NativeClipboardAutoPasteBackend::with_driver_and_handoff(
            driver.clone(),
            handoff.clone(),
        );
        FakeBackendRig {
            backend,
            driver,
            handoff,
            events,
        }
    }

    /// 未注入交接端口时即使目标有效也必须不可用并拒绝，不查询目标也不发送输入。
    #[test]
    fn missing_handoff_port_falls_back_without_target_or_input() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let driver = Arc::new(FakePasteDriver::new(Arc::clone(&events)));
        driver.set_target(Some(test_target()), true);
        let backend = NativeClipboardAutoPasteBackend::with_driver(driver.clone());
        assert!(!backend.available());
        let error = backend
            .paste(&test_context())
            .expect_err("无交接端口必须拒绝自动粘贴");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(driver.sent().is_empty());
        assert_eq!(driver.counts(), (0, 0));
        assert!(event_log(&events).is_empty());
    }

    /// 没有捕获目标时可用性为 false，paste 明确失败且不调用交接或发送。
    #[test]
    fn no_captured_target_falls_back_without_input() {
        let FakeBackendRig {
            backend,
            driver,
            handoff,
            events,
        } = fake_backend();
        assert!(!backend.available());
        let error = backend
            .paste(&test_context())
            .expect_err("无目标必须拒绝自动粘贴");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(driver.sent().is_empty());
        assert!(handoff.prepares().is_empty());
        assert!(event_log(&events).is_empty());
    }

    /// 目标失效时即使存在捕获值也不可用，paste 在请求交接和发送前拒绝并清目标。
    #[test]
    fn invalid_captured_target_falls_back_without_input() {
        let FakeBackendRig {
            backend,
            driver,
            handoff,
            events,
        } = fake_backend();
        driver.set_target(Some(test_target()), false);
        assert!(!backend.available());
        let error = backend
            .paste(&test_context())
            .expect_err("失效目标必须拒绝自动粘贴");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(driver.sent().is_empty());
        assert!(handoff.prepares().is_empty());
        assert_eq!(event_log(&events), vec!["clear"]);
        assert!(!backend.available());
    }

    /// 主线程交接回绝（如焦点切换/隐藏失败）时不得发送按键也不得调用 finish。
    #[test]
    fn handoff_rejection_prevents_send_and_clears_target() {
        let FakeBackendRig {
            backend,
            driver,
            handoff,
            events,
        } = fake_backend();
        let target = test_target();
        driver.set_target(Some(target), true);
        handoff.set_fail_prepare(Some(REJECT_FOCUS_MISMATCH));
        assert!(backend.available());
        let error = backend
            .paste(&test_context())
            .expect_err("主线程回绝后不得继续发送按键");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_FOCUS_MISMATCH);
        assert_eq!(handoff.prepares(), vec![target]);
        assert!(handoff.finishes().is_empty());
        assert!(driver.sent().is_empty());
        assert_eq!(event_log(&events), vec!["prepare", "clear"]);
        assert!(!backend.available());
    }

    /// 交接成功后才发送一次按键，完成后记录成功完成并清目标。
    #[test]
    fn successful_handoff_gates_single_send_and_clears_target() {
        let FakeBackendRig {
            backend,
            driver,
            handoff,
            events,
        } = fake_backend();
        let target = test_target();
        driver.set_target(Some(target), true);
        assert!(backend.available());
        let context = test_context();
        backend
            .paste(&context)
            .expect("目标有效且交接确认时应发送一次");
        assert_eq!(driver.sent(), vec![target]);
        assert_eq!(handoff.prepares(), vec![target]);
        assert_eq!(handoff.finishes(), vec![true]);
        assert_eq!(
            event_log(&events),
            vec!["prepare", "send", "finish", "clear"],
            "必须先拿到主线程交接回执再发送，并在 finish 后清目标"
        );
        let (target_queries, validity_queries) = driver.counts();
        assert!(
            target_queries >= 2 && validity_queries >= 2,
            "可用性检查与粘贴前都应复核捕获目标"
        );
        assert!(
            !backend.available(),
            "成功粘贴后必须清除目标，防止旧窗口被再次投递"
        );
    }

    /// 交接成功后驱动发送失败仍须记录失败完成并清目标，映射为稳定错误退回复制。
    #[test]
    fn send_failure_after_handoff_finishes_failure_and_clears_target() {
        let FakeBackendRig {
            backend,
            driver,
            handoff,
            events,
        } = fake_backend();
        driver.set_target(Some(test_target()), true);
        driver.set_fail_send(true);
        let error = backend
            .paste(&test_context())
            .expect_err("发送失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(driver.sent().is_empty());
        assert_eq!(handoff.finishes(), vec![false]);
        assert_eq!(
            event_log(&events),
            vec!["prepare", "send", "finish", "clear"]
        );
        assert!(!backend.available());
    }

    /// 空壳上下文必须在查询目标、请求交接与发送输入前被拒绝。
    #[test]
    fn invalid_context_is_rejected_before_target_or_input() {
        let FakeBackendRig {
            backend,
            driver,
            handoff: _,
            events,
        } = fake_backend();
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
        assert!(event_log(&events).is_empty());
    }

    /// 取消入口必须透传到交接端口，确保撤权/退出能唤醒等待中的主线程交接。
    #[test]
    fn cancel_pending_delegates_to_handoff_port() {
        let FakeBackendRig {
            backend,
            driver: _,
            handoff,
            events,
        } = fake_backend();
        backend.cancel_pending();
        assert_eq!(handoff.cancel_calls(), 1);
        assert_eq!(event_log(&events), vec!["cancel"]);
    }

    /// 真实队列与后端组合时，主线程确认前绝不发送；确认后才发送并产生完成事件。
    #[test]
    fn queued_handoff_blocks_send_until_main_thread_confirmation() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let driver = Arc::new(FakePasteDriver::new(Arc::clone(&events)));
        driver.set_target(Some(test_target()), true);
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (wake_tx, wake_rx) = mpsc::channel();
        queue.set_wake_notifier(Arc::new(move || {
            let _ = wake_tx.send(());
        }));
        let backend = Arc::new(NativeClipboardAutoPasteBackend::with_driver_and_handoff(
            driver.clone(),
            Arc::new(queue.clone()),
        ));
        let worker_backend = Arc::clone(&backend);
        let worker = thread::spawn(move || worker_backend.paste(&test_context()));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("后台请求应唤醒主线程");
        assert!(
            event_log(&events).is_empty(),
            "主线程确认前不得发送按键或清目标"
        );
        let request = queue.take_request().expect("应有待确认交接");
        let request_id = request.id();
        assert_eq!(request.target(), test_target());
        assert!(request.confirm());
        worker
            .join()
            .expect("等待后台线程")
            .expect("主线程确认后应发送成功");
        assert_eq!(event_log(&events), vec!["send", "clear"]);
        assert_eq!(
            queue.take_completion(),
            Some(PasteHandoffCompletion {
                request_id,
                success: true
            })
        );
    }

    /// 真实队列回绝交接时后端不得发送，也不产生完成事件（由主线程回绝路径收尾）。
    #[test]
    fn queued_handoff_rejection_skips_send_without_completion() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let driver = Arc::new(FakePasteDriver::new(Arc::clone(&events)));
        driver.set_target(Some(test_target()), true);
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (wake_tx, wake_rx) = mpsc::channel();
        queue.set_wake_notifier(Arc::new(move || {
            let _ = wake_tx.send(());
        }));
        let backend = NativeClipboardAutoPasteBackend::with_driver_and_handoff(
            driver.clone(),
            Arc::new(queue.clone()),
        );
        let worker = thread::spawn(move || backend.paste(&test_context()));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("后台请求应唤醒主线程");
        let request = queue.take_request().expect("应有待确认交接");
        assert!(request.reject(REJECT_FOCUS_MISMATCH));
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("主线程回绝必须失败");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_FOCUS_MISMATCH);
        assert_eq!(
            event_log(&events),
            vec!["clear"],
            "回绝后不得发送按键但应清目标"
        );
        assert!(queue.take_completion().is_none());
    }

    /// 主线程确认后许可已被撤权/退出取消时，后台不得发送并须回传失败完成。
    #[test]
    fn cancelled_permit_after_prepare_prevents_send_and_finishes_failure() {
        let FakeBackendRig {
            backend,
            driver,
            handoff,
            events,
        } = fake_backend();
        driver.set_target(Some(test_target()), true);
        handoff.set_cancel_permit_after_prepare(true);
        assert!(backend.available());
        let error = backend
            .paste(&test_context())
            .expect_err("已取消许可不得发送按键");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_CANCELLED);
        assert!(driver.sent().is_empty());
        assert_eq!(handoff.finishes(), vec![false]);
        assert_eq!(event_log(&events), vec!["prepare", "finish", "clear"]);
        assert!(!backend.available());
    }

    /// 等待主线程确认期间撤权/退出取消必须唤醒后台、回退且不发送按键。
    #[test]
    fn queued_cancel_pending_before_confirm_prevents_send() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let driver = Arc::new(FakePasteDriver::new(Arc::clone(&events)));
        driver.set_target(Some(test_target()), true);
        let queue = PasteHandoffQueue::with_timeout(Duration::from_millis(1_000));
        let (wake_tx, wake_rx) = mpsc::channel();
        queue.set_wake_notifier(Arc::new(move || {
            let _ = wake_tx.send(());
        }));
        let backend = Arc::new(NativeClipboardAutoPasteBackend::with_driver_and_handoff(
            driver.clone(),
            Arc::new(queue.clone()),
        ));
        let worker_backend = Arc::clone(&backend);
        let worker = thread::spawn(move || worker_backend.paste(&test_context()));
        wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("后台请求应唤醒主线程");
        let request = queue.take_request().expect("应有待确认交接");
        // 模拟撤权/退出调用后端取消端口；确认必须失败，后台等待线程收到取消错误。
        backend.cancel_pending();
        assert!(request.is_cancelled_or_expired());
        assert!(!request.confirm(), "取消后不得迟到确认");
        let error = worker
            .join()
            .expect("等待后台线程")
            .expect_err("取消必须回退失败");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, REJECT_CANCELLED);
        assert!(driver.sent().is_empty());
        assert_eq!(event_log(&events), vec!["clear"]);
        assert!(queue.take_completion().is_none());
    }
}
