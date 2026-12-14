// @author kongweiguang

//! P17k 用户显式交互适配器：确认对话框、系统通知与主动打开链接。
//!
//! 这些能力只在 P17h 服务栈核验 `dialog`/`notification` 权限或执行插件声明
//! `open-url` 动作时被同步调用；普通搜索、后台刷新和插件装载阶段不会触发。
//! 跨插件 `command.invoke` 与 P12 `window.hide/detach` 需要桌面主线程调度，本
//! 适配器明确返回 unsupported，而不是假装成功或直接操作窗口。

use std::sync::Arc;

use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{
    ConfirmDialog, HostAccessContext, InteractionBackend, NotificationRequest, WindowAction,
};

use super::{ensure_context, validate_open_url};

/// 系统交互底层接口；测试用记录器替换，避免在测试中弹出窗口或发送通知。
pub(crate) trait InteractionOps: Send + Sync {
    /// 显示确认对话框并返回用户是否选择确认。
    fn confirm(&self, request: &ConfirmDialog) -> Result<bool, ()>;
    /// 发送系统通知；失败时只返回分类错误，不回显标题/正文。
    fn notify(&self, request: &NotificationRequest) -> Result<(), ()>;
    /// 用系统默认浏览器打开已复核的 HTTPS 地址。
    fn open_url(&self, url: &str) -> Result<(), ()>;
}

/// 桌面真实交互适配器；构造不弹窗、不发通知、不启动浏览器。
pub(crate) struct NativeInteraction {
    ops: Arc<dyn InteractionOps>,
}

impl NativeInteraction {
    /// 创建使用 rfd/notify-rust/open 的真实交互适配器。
    pub(crate) fn new() -> Self {
        Self {
            ops: Arc::new(SystemInteractionOps),
        }
    }
}

impl InteractionBackend for NativeInteraction {
    /// 请求系统确认对话框；用户取消或关闭窗口都按未确认返回 false。
    fn confirm(
        &self,
        context: &HostAccessContext,
        request: &ConfirmDialog,
    ) -> HostServiceResult<bool> {
        ensure_context(context)?;
        self.ops
            .confirm(request)
            .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "无法显示系统确认对话框"))
    }

    /// 发送单次系统通知；不写日志，也不在错误消息中回显通知正文。
    fn notify(
        &self,
        context: &HostAccessContext,
        request: &NotificationRequest,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        self.ops
            .notify(request)
            .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "无法发送系统通知"))
    }

    /// P12 脚本窗口动作依赖启动器主线程队列，本适配器不越权操作 GPUI 窗口。
    fn window_action(
        &self,
        context: &HostAccessContext,
        _action: WindowAction,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        Err(HostServiceError::new(
            ErrorCode::Unsupported,
            "窗口动作需由桌面主线程接线",
        ))
    }

    /// 跨插件命令调度需要数据库/运行时上下文，留给桌面组合根显式接线。
    fn invoke_command(
        &self,
        context: &HostAccessContext,
        _target_plugin: &str,
        _command_id: &str,
    ) -> HostServiceResult<()> {
        ensure_context(context)?;
        Err(HostServiceError::new(
            ErrorCode::Unsupported,
            "跨插件命令需由桌面组合根接线",
        ))
    }

    /// 仅打开通过 v1 契约复核的 HTTPS 地址；声明动作已经由用户显式触发。
    fn open_url(&self, context: &HostAccessContext, url: &str) -> HostServiceResult<()> {
        ensure_context(context)?;
        validate_open_url(url)?;
        self.ops
            .open_url(url)
            .map_err(|_| HostServiceError::new(ErrorCode::Unavailable, "无法打开系统浏览器"))
    }
}

/// 计算确认框最终展示的确认/取消按钮文字。
///
/// 插件可选标签为空或只有空白时回退到默认中文按钮，避免出现空按钮；
/// 自定义标签保留首尾空白以外的原文本，不截断插件文案。
pub(crate) fn confirm_button_labels(request: &ConfirmDialog) -> (String, String) {
    let confirm = request
        .confirm_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or("确定")
        .to_owned();
    let cancel = request
        .cancel_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or("取消")
        .to_owned();
    (confirm, cancel)
}

/// 构造确认对话框按钮集合；Windows 依赖 common-controls-v6 特性才能显示自定义标签。
pub(crate) fn confirm_buttons(request: &ConfirmDialog) -> rfd::MessageButtons {
    let (confirm, cancel) = confirm_button_labels(request);
    rfd::MessageButtons::OkCancelCustom(confirm, cancel)
}

/// 把 rfd 对话框返回值映射为布尔确认结果。
///
/// 自定义按钮返回被点击按钮的文字，因此与确认标签比较；同文按钮（确认和取消
/// 标签相同）无法区分时按未确认处理更保守，避免误把取消当确认。这里通过先比较
/// 取消标签来保证同文本时不误确认。
pub(crate) fn confirm_result(
    confirm_label: &str,
    cancel_label: &str,
    result: rfd::MessageDialogResult,
) -> bool {
    match result {
        rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes => true,
        rfd::MessageDialogResult::No | rfd::MessageDialogResult::Cancel => false,
        rfd::MessageDialogResult::Custom(label) => {
            label == confirm_label && confirm_label != cancel_label
        }
    }
}

/// rfd/notify-rust/open 的真实系统交互实现。
struct SystemInteractionOps;

impl InteractionOps for SystemInteractionOps {
    /// 使用 rfd 模态消息框展示确认请求并返回用户选择。
    fn confirm(&self, request: &ConfirmDialog) -> Result<bool, ()> {
        let (confirm_label, cancel_label) = confirm_button_labels(request);
        let buttons = confirm_buttons(request);
        let result = rfd::MessageDialog::new()
            .set_title(&request.title)
            .set_description(&request.message)
            .set_level(rfd::MessageLevel::Info)
            .set_buttons(buttons)
            .show();
        Ok(confirm_result(&confirm_label, &cancel_label, result))
    }

    /// 使用系统通知服务发送一次短时通知；不附加点击动作或持久通知。
    fn notify(&self, request: &NotificationRequest) -> Result<(), ()> {
        notify_rust::Notification::new()
            .appname("Runba")
            .summary(&request.title)
            .body(&request.body)
            .timeout(notify_rust::Timeout::Milliseconds(5000))
            .show()
            .map(|_| ())
            .map_err(|_| ())
    }

    /// 使用 open 的默认平台启动器打开 HTTPS 地址；未启用 insecure 的 cmd/shell 路径。
    fn open_url(&self, url: &str) -> Result<(), ()> {
        open::that_detached(url).map_err(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use runba_plugin_host::InteractionBackend;

    /// 构造字段完整但不对应真实文件的测试上下文。
    fn test_context() -> HostAccessContext {
        HostAccessContext {
            plugin_id: "dev.runba.p17.native".to_owned(),
            plugin_version: "1.0.0".to_owned(),
            command_id: "run".to_owned(),
            request_id: "request-interaction".to_owned(),
            instance_id: "instance-interaction".to_owned(),
            generation: 1,
            data_dir: PathBuf::from("runba-test-placeholder"),
            dark: false,
        }
    }

    /// 测试交互替身记录请求参数，不弹窗、不发送系统通知、不打开浏览器。
    #[derive(Default)]
    struct FakeInteractionState {
        confirm_result: bool,
        fail: bool,
        confirms: Vec<ConfirmDialog>,
        notifications: Vec<NotificationRequest>,
        urls: Vec<String>,
    }

    #[derive(Default)]
    struct FakeInteractionOps {
        state: Mutex<FakeInteractionState>,
    }

    impl InteractionOps for FakeInteractionOps {
        /// 记录确认请求并返回预置结果。
        fn confirm(&self, request: &ConfirmDialog) -> Result<bool, ()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.confirms.push(request.clone());
            if state.fail {
                return Err(());
            }
            Ok(state.confirm_result)
        }

        /// 记录通知请求，不调用系统通知服务。
        fn notify(&self, request: &NotificationRequest) -> Result<(), ()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.notifications.push(request.clone());
            if state.fail {
                return Err(());
            }
            Ok(())
        }

        /// 记录已通过校验的打开地址，不启动浏览器。
        fn open_url(&self, url: &str) -> Result<(), ()> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.urls.push(url.to_owned());
            if state.fail {
                return Err(());
            }
            Ok(())
        }
    }

    /// 构造使用内存替身的交互适配器。
    fn fake_interaction() -> (NativeInteraction, Arc<FakeInteractionOps>) {
        let ops = Arc::new(FakeInteractionOps::default());
        let backend = NativeInteraction {
            ops: ops.clone() as Arc<dyn InteractionOps>,
        };
        (backend, ops)
    }

    /// 确认/通知应透传请求，失败映射为不含正文的 unavailable。
    #[test]
    fn confirm_and_notify_propagate_requests_and_hide_body_errors() {
        let (interaction, ops) = fake_interaction();
        let context = test_context();
        let confirm = ConfirmDialog {
            title: "确认".to_owned(),
            message: "正文".to_owned(),
            confirm_label: Some(" 继续 ".to_owned()),
            cancel_label: Some(" 返回 ".to_owned()),
        };
        ops.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .confirm_result = true;
        assert!(
            interaction
                .confirm(&context, &confirm)
                .expect("确认请求应成功")
        );
        let notification = NotificationRequest {
            title: "标题".to_owned(),
            body: "正文".to_owned(),
        };
        interaction
            .notify(&context, &notification)
            .expect("通知请求应成功");
        let state = ops
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(state.confirms, vec![confirm.clone()]);
        assert_eq!(state.notifications, vec![notification.clone()]);
        drop(state);

        ops.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail = true;
        let error = interaction
            .confirm(&context, &confirm)
            .expect_err("底层失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("正文"));
        let error = interaction
            .notify(&context, &notification)
            .expect_err("底层失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("标题"));
    }

    /// 打开地址必须先按契约复核，非法地址不能到达系统启动器。
    #[test]
    fn open_url_validates_contract_and_maps_launcher_errors() {
        let (interaction, ops) = fake_interaction();
        let context = test_context();
        interaction
            .open_url(&context, "https://example.com/path?q=1")
            .expect("合法 HTTPS 地址应打开");
        let state = ops
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(state.urls, vec!["https://example.com/path?q=1".to_owned()]);
        drop(state);

        for rejected in [
            "http://example.com/",
            "https://user@example.com/",
            "https://example.com:8443/",
            "https://localhost/",
            "file:///etc/passwd",
        ] {
            let error = interaction
                .open_url(&context, rejected)
                .expect_err("非法地址必须拒绝");
            assert_eq!(error.code, ErrorCode::InvalidRequest);
        }
        assert_eq!(
            ops.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .urls
                .len(),
            1,
            "非法地址不能到达底层启动器"
        );

        ops.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail = true;
        let error = interaction
            .open_url(&context, "https://example.com/")
            .expect_err("启动器失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("example.com"));
    }

    /// 确认按钮标签与结果映射覆盖默认值、自定义值和同文按钮的保守处理。
    #[test]
    fn confirm_buttons_and_result_mapping_are_safe() {
        let default_request = ConfirmDialog {
            title: "T".to_owned(),
            message: "M".to_owned(),
            confirm_label: None,
            cancel_label: Some("   ".to_owned()),
        };
        assert_eq!(
            confirm_button_labels(&default_request),
            ("确定".to_owned(), "取消".to_owned())
        );
        assert!(confirm_result(
            "继续",
            "返回",
            rfd::MessageDialogResult::Custom("继续".to_owned())
        ));
        assert!(!confirm_result(
            "继续",
            "返回",
            rfd::MessageDialogResult::Custom("返回".to_owned())
        ));
        assert!(confirm_result("确定", "取消", rfd::MessageDialogResult::Ok));
        assert!(!confirm_result(
            "确定",
            "取消",
            rfd::MessageDialogResult::Cancel
        ));
        assert!(!confirm_result(
            "相同",
            "相同",
            rfd::MessageDialogResult::Custom("相同".to_owned())
        ));
    }

    /// 未接线的窗口动作与跨插件命令必须明确拒绝，不能伪装成功。
    #[test]
    fn unconnected_host_callbacks_are_explicitly_unsupported() {
        let (interaction, _ops) = fake_interaction();
        let context = test_context();
        assert_eq!(
            interaction
                .window_action(&context, WindowAction::Hide)
                .expect_err("窗口动作未接线")
                .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            interaction
                .invoke_command(&context, "target.plugin", "run")
                .expect_err("跨插件命令未接线")
                .code,
            ErrorCode::Unsupported
        );
        let mut invalid = test_context();
        invalid.command_id.clear();
        assert_eq!(
            interaction
                .open_url(&invalid, "https://example.com/")
                .expect_err("无效上下文必须拒绝")
                .code,
            ErrorCode::PermissionDenied
        );
    }
}
