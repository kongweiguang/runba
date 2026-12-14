// @author kongweiguang

//! P20k 自动粘贴适配器。
//!
//! 自动粘贴只在存在明确、非 Runba 自身的前台交互目标时执行；没有目标、目标切换
//! 或平台输入发送失败时返回错误，由 P20h 历史服务按既定契约退回复制回执，绝不把
//! 失败伪装成粘贴成功。构造与 `available` 均不发送任何输入，只有 `paste` 才转交
//! 平台驱动执行一次按键序列。

use std::sync::Arc;

use runba_clipboard_native::{
    InteractiveTarget, NativeError, NativeErrorKind, foreground_interactive_target, send_paste_to,
};
use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{ClipboardAutoPasteBackend, HostAccessContext};

/// 自动粘贴平台驱动端口；测试可注入假目标并记录是否尝试发送输入。
pub trait AutoPasteDriver: Send + Sync {
    /// 查询当前明确可用的前景交互目标；不得触发输入、弹窗或修改焦点。
    fn interactive_target(&self) -> Option<InteractiveTarget>;

    /// 向已捕获目标发送一次粘贴按键；实现方发送前应再次核对目标未变化。
    fn send_paste(&self, target: InteractiveTarget) -> Result<(), NativeError>;
}

/// 生产平台驱动：包装平台隔离层的只读目标查询与受控 Ctrl+V。
struct SystemAutoPasteDriver;

impl AutoPasteDriver for SystemAutoPasteDriver {
    /// 只读查询前台窗口，不发送输入。
    fn interactive_target(&self) -> Option<InteractiveTarget> {
        foreground_interactive_target()
    }

    /// 发送前由平台隔离层核对目标仍是同一前台窗口，失败返回稳定错误。
    fn send_paste(&self, target: InteractiveTarget) -> Result<(), NativeError> {
        send_paste_to(target)
    }
}

/// Windows 自动粘贴后端（非 Windows 平台在 `available` 返回 false 并退回复制）。
pub struct NativeClipboardAutoPasteBackend {
    driver: Arc<dyn AutoPasteDriver>,
}

impl std::fmt::Debug for NativeClipboardAutoPasteBackend {
    /// 仅输出适配器类型，不暴露前台窗口或进程标识。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NativeClipboardAutoPasteBackend")
    }
}

impl NativeClipboardAutoPasteBackend {
    /// 构造生产自动粘贴适配器；构造阶段不检查真实前台窗口。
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
    /// 只有存在明确前台交互目标时才报告自动粘贴可用，不触发任何输入。
    fn available(&self) -> bool {
        self.driver.interactive_target().is_some()
    }

    /// 复核调用上下文后向明确目标发送粘贴；失败返回错误供 P20h 退回复制。
    fn paste(&self, context: &HostAccessContext) -> HostServiceResult<()> {
        ensure_paste_context(context)?;
        let target = self.driver.interactive_target().ok_or_else(|| {
            HostServiceError::new(
                ErrorCode::Unavailable,
                "当前没有明确的自动粘贴目标，已退回复制",
            )
        })?;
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
    use std::sync::atomic::Ordering;

    use super::*;

    /// 内存自动粘贴驱动：测试显式设置目标与发送结果，不读取真实前台窗口。
    struct FakePasteDriver {
        target: std::sync::Mutex<Option<InteractiveTarget>>,
        sent: std::sync::Mutex<Vec<InteractiveTarget>>,
        fail: std::sync::atomic::AtomicBool,
        target_queries: std::sync::atomic::AtomicUsize,
    }

    impl FakePasteDriver {
        /// 创建默认无可粘贴目标的替身。
        fn new() -> Self {
            Self {
                target: std::sync::Mutex::new(None),
                sent: std::sync::Mutex::new(Vec::new()),
                fail: std::sync::atomic::AtomicBool::new(false),
                target_queries: std::sync::atomic::AtomicUsize::new(0),
            }
        }
    }

    impl AutoPasteDriver for FakePasteDriver {
        /// 记录目标查询并返回预置目标。
        fn interactive_target(&self) -> Option<InteractiveTarget> {
            self.target_queries.fetch_add(1, Ordering::SeqCst);
            *self
                .target
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        /// 记录发送目标；可按开关模拟按键失败。
        fn send_paste(&self, target: InteractiveTarget) -> Result<(), NativeError> {
            self.sent
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(target);
            if self.fail.load(Ordering::SeqCst) {
                return Err(NativeError::unavailable("测试输入失败"));
            }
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

    /// 没有明确目标时可用性为 false，paste 明确失败且不调用发送。
    #[test]
    fn no_interactive_target_falls_back_without_input() {
        let (backend, driver) = fake_backend();
        assert!(!backend.available());
        let context = test_context();
        let error = backend.paste(&context).expect_err("无目标必须拒绝自动粘贴");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(driver.sent.lock().unwrap().is_empty());
    }

    /// 目标存在只执行一次发送；发送失败映射为稳定错误便于服务退回复制。
    #[test]
    fn target_is_checked_and_sent_once_or_fails_cleanly() {
        let (backend, driver) = fake_backend();
        let target = InteractiveTarget {
            window: 11,
            process_id: 22,
            thread_id: 33,
        };
        *driver.target.lock().unwrap() = Some(target);
        assert!(backend.available());
        let context = test_context();
        backend.paste(&context).expect("目标存在时应调用驱动");
        assert_eq!(*driver.sent.lock().unwrap(), vec![target]);
        assert!(
            driver.target_queries.load(Ordering::SeqCst) >= 2,
            "可用性检查与粘贴前都应查询目标"
        );

        driver.fail.store(true, Ordering::SeqCst);
        let error = backend.paste(&context).expect_err("发送失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(driver.sent.lock().unwrap().len(), 2);
    }

    /// 空壳上下文必须在查询目标与发送输入前被拒绝。
    #[test]
    fn invalid_context_is_rejected_before_target_or_input() {
        let (backend, driver) = fake_backend();
        *driver.target.lock().unwrap() = Some(InteractiveTarget {
            window: 1,
            process_id: 2,
            thread_id: 3,
        });
        let mut context = test_context();
        context.plugin_id.clear();
        let error = backend.paste(&context).expect_err("无效上下文必须拒绝");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert!(driver.sent.lock().unwrap().is_empty());
        assert_eq!(
            driver.target_queries.load(Ordering::SeqCst),
            0,
            "上下文校验失败时不应查询真实目标"
        );
    }
}
