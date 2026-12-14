// @author kongweiguang

//! P17k 桌面原生系统服务适配器。
//!
//! 本模块只提供 P17h `HostServiceBindings` 的真实系统实现与隔离拒绝实现，不
//! 维护第二套权限系统：每次调用仍由 `HostServiceStack` 先核验插件有效授权、
//! 命令级收窄与资源句柄归属，适配器只在已授权且由用户显式触发插件命令/声明
//! 动作时被调用。普通搜索不会调用本模块，也不会读取系统剪贴板。
//!
//! 边界：
//! - 单次剪贴板读写只提供服务栈已授权的显式调用，不轮询；P20 历史模块的持续监听
//!   仅在用户单独授权启用后由 `start` 启动，并在停用/撤权/退出时同步停止；
//! - `StorageEnvironment::Test` 使用显式拒绝绑定（含网络与剪贴板历史端口），绝不
//!   触碰系统剪贴板、系统凭据库、前台输入、系统对话框、通知、浏览器或外网；
//!   `Development`/`Production` 才装配真实后端；
//! - 后端不写日志、不把用户正文/路径回显到错误消息，也不缓存用户数据；
//! - 同步对话框会阻塞调用线程，调用方必须只在用户显式操作时经后台命令路径触发。

mod clipboard;
pub(crate) mod history;
mod interaction;
mod resources;

use std::sync::Arc;

use runba_contracts::{Action, ActionKind, ErrorCode, HttpsUrl, validate_action};
use runba_infrastructure::StorageEnvironment;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{
    ClipboardHistoryHostConfig, HostAccessContext, HostServiceBindings, NetworkFetchRequest,
    NetworkFetchResponse, NetworkTransport, UnsupportedClipboardBackend,
    UnsupportedInteractionBackend, UnsupportedResourceBackend,
};

use clipboard::NativeClipboard;
use interaction::NativeInteraction;
use resources::NativeResources;

/// 为桌面组合根构造受控系统绑定。
///
/// 只有 `Production`/`Development` 使用真实系统后端；`Test` 对应 `--isolated-root`
/// 与自动化验收环境，必须显式拒绝所有系统能力（包括网络），避免测试进程误用
/// 真实剪贴板、占用桌面弹窗或访问外网。网络在非隔离环境沿用 P17h 默认的
/// `UreqNetworkTransport`（HTTPS-only、禁重定向、超时与字节上限）。
pub fn bindings(environment: StorageEnvironment) -> HostServiceBindings {
    match environment {
        StorageEnvironment::Test => isolated_bindings(),
        // 显式列出非隔离环境，未来新增存储环境时必须先决定其系统权限，避免默认放开。
        StorageEnvironment::Development | StorageEnvironment::Production => system_bindings(),
    }
}

/// 按存储环境选择剪贴板历史端口：Test 与所有隔离根固定使用全拒绝默认配置。
///
/// 与 `bindings` 共用同一环境判断，避免桌面测试、CLI 隔离根或验收进程因为漏传
/// 配置而触碰真实剪贴板监听、系统凭据库或前台输入；`Development`/`Production`
/// 才装配惰性生产适配器，真正启动监听仍由 P20h 用户单独授权驱动。
pub(crate) fn history_config(environment: StorageEnvironment) -> ClipboardHistoryHostConfig {
    match environment {
        StorageEnvironment::Test => ClipboardHistoryHostConfig::default(),
        StorageEnvironment::Development | StorageEnvironment::Production => {
            history::system_history_config()
        }
    }
}

/// 构造全部能力显式拒绝的隔离绑定。
///
/// 即使 P17h 默认实现后续变化，这里也固定注入 `Unsupported*` 与拒绝型网络传输，
/// 保证隔离验收不会因为默认值漂移而接触真实系统或网络。
fn isolated_bindings() -> HostServiceBindings {
    HostServiceBindings {
        clipboard: Arc::new(UnsupportedClipboardBackend),
        resources: Arc::new(UnsupportedResourceBackend),
        interaction: Arc::new(UnsupportedInteractionBackend),
        network: Arc::new(DeniedNetworkTransport),
    }
}

/// 构造真实系统适配器；构造本身无 I/O，只有实际服务调用才会访问平台 API。
///
/// `NativeClipboard`/`NativeResources`/`NativeInteraction` 都是无状态惰性适配器，
/// 不在创建时打开剪贴板、弹出对话框、注册通知或启动监听，避免仅注入绑定就产生
/// 桌面副作用。
fn system_bindings() -> HostServiceBindings {
    HostServiceBindings::default()
        .with_clipboard(Arc::new(NativeClipboard::new()))
        .with_resources(Arc::new(NativeResources::new()))
        .with_interaction(Arc::new(NativeInteraction::new()))
}

/// 隔离模式网络后端：不联网，统一返回 v1 `unsupported`。
struct DeniedNetworkTransport;

impl NetworkTransport for DeniedNetworkTransport {
    /// 隔离环境必须拒绝网络请求；返回稳定错误且不读取请求 URL，避免日志回显。
    fn fetch(&self, _request: &NetworkFetchRequest) -> HostServiceResult<NetworkFetchResponse> {
        Err(HostServiceError::unsupported("network.fetch"))
    }
}

/// 防御性核验后端收到的访问上下文身份字段。
///
/// 真正的权限、代次、焦点与命令收窄由 P17h `HostServiceStack` 完成；这里只
/// 拒绝缺少插件/命令/请求标识的空壳上下文，避免绕过服务层直接调用适配器。
pub(crate) fn ensure_context(context: &HostAccessContext) -> HostServiceResult<()> {
    if context.plugin_id.trim().is_empty()
        || context.command_id.trim().is_empty()
        || context.request_id.trim().is_empty()
    {
        return Err(HostServiceError::new(
            ErrorCode::PermissionDenied,
            "系统服务调用缺少有效的授权上下文",
        ));
    }
    Ok(())
}

/// 复核声明动作的 HTTPS 打开地址。
///
/// 复用 P03 契约的 `validate_action` 规则（仅公网 HTTPS、禁止凭据和显式端口），
/// 避免适配器被直接调用时绕过 P17h 的前置校验，同时保持与协议一致的拒绝口径。
pub(crate) fn validate_open_url(raw: &str) -> HostServiceResult<()> {
    let action = Action {
        kind: ActionKind::OpenUrl,
        app_id: None,
        arguments: None,
        command_id: None,
        path: None,
        plugin_id: None,
        sensitive: None,
        text: None,
        url: Some(HttpsUrl(raw.to_owned())),
    };
    validate_action(&action).map_err(|_| {
        HostServiceError::new(
            ErrorCode::InvalidRequest,
            "open-url 只允许不含凭据和显式端口的公网 HTTPS 地址",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use runba_plugin_host::{
        ClipboardFile, ClipboardHistoryEvent, ClipboardHistoryEventSink, ClipboardImage,
        ClipboardSystemEvent, ConfirmDialog, NotificationRequest, WindowAction,
    };

    /// 构造一份字段完整但不对应任何真实文件的测试上下文。
    fn test_context() -> HostAccessContext {
        HostAccessContext {
            plugin_id: "dev.runba.p17.native".to_owned(),
            plugin_version: "1.0.0".to_owned(),
            command_id: "run".to_owned(),
            request_id: "request-1".to_owned(),
            instance_id: "instance-1".to_owned(),
            generation: 1,
            data_dir: PathBuf::from("runba-test-placeholder"),
            dark: false,
        }
    }

    /// 隔离绑定必须对全部能力的每次调用显式返回 unsupported，且不触达系统。
    #[test]
    fn isolated_bindings_deny_every_system_capability() {
        let bindings = bindings(StorageEnvironment::Test);
        let context = test_context();
        let image = ClipboardImage {
            name: "pixel.png".to_owned(),
            mime: "image/png".to_owned(),
            bytes: vec![0; 8],
        };
        let confirm = ConfirmDialog {
            title: "T".to_owned(),
            message: "M".to_owned(),
            confirm_label: None,
            cancel_label: None,
        };
        let notification = NotificationRequest {
            title: "T".to_owned(),
            body: "B".to_owned(),
        };

        let read = bindings
            .clipboard
            .read_text(&context)
            .expect_err("隔离剪贴板读取必须拒绝");
        assert_eq!(read.code, ErrorCode::Unsupported);
        let write_text = bindings
            .clipboard
            .write_text(&context, "secret", true)
            .expect_err("隔离剪贴板文本写入必须拒绝");
        assert_eq!(write_text.code, ErrorCode::Unsupported);
        let write_image = bindings
            .clipboard
            .write_image(&context, &image, true)
            .expect_err("隔离剪贴板图片写入必须拒绝");
        assert_eq!(write_image.code, ErrorCode::Unsupported);
        let files = [ClipboardFile {
            name: "file.txt".to_owned(),
            path: Some(PathBuf::from("runba-test-placeholder/file.txt")),
            size_bytes: 1,
        }];
        let write_files = bindings
            .clipboard
            .write_files(&context, &files, false)
            .expect_err("隔离剪贴板文件写入必须拒绝");
        assert_eq!(write_files.code, ErrorCode::Unsupported);

        let pick = bindings
            .resources
            .pick_files(&context, None)
            .expect_err("隔离文件选择必须拒绝");
        assert_eq!(pick.code, ErrorCode::Unsupported);
        let save = bindings
            .resources
            .save_file(&context, "report.json", Some("application/json"))
            .expect_err("隔离保存选择必须拒绝");
        assert_eq!(save.code, ErrorCode::Unsupported);

        let confirm_error = bindings
            .interaction
            .confirm(&context, &confirm)
            .expect_err("隔离确认对话框必须拒绝");
        assert_eq!(confirm_error.code, ErrorCode::Unsupported);
        let notify_error = bindings
            .interaction
            .notify(&context, &notification)
            .expect_err("隔离通知必须拒绝");
        assert_eq!(notify_error.code, ErrorCode::Unsupported);
        let window_error = bindings
            .interaction
            .window_action(&context, WindowAction::Hide)
            .expect_err("隔离窗口动作必须拒绝");
        assert_eq!(window_error.code, ErrorCode::Unsupported);
        let invoke_error = bindings
            .interaction
            .invoke_command(&context, "other.plugin", "run")
            .expect_err("隔离跨插件调用必须拒绝");
        assert_eq!(invoke_error.code, ErrorCode::Unsupported);
        let url_error = bindings
            .interaction
            .open_url(&context, "https://example.com/")
            .expect_err("隔离打开链接必须拒绝");
        assert_eq!(url_error.code, ErrorCode::Unsupported);

        let network_error = bindings
            .network
            .fetch(&NetworkFetchRequest {
                url: "https://example.com/".to_owned(),
                method: "GET".to_owned(),
                max_bytes: 1024,
            })
            .expect_err("隔离网络请求必须拒绝");
        assert_eq!(network_error.code, ErrorCode::Unsupported);
    }

    /// 无副作用的隔离接收端；事件源启动必须在调用 sink 前明确返回 unsupported。
    struct NoopHistorySink;

    impl ClipboardHistoryEventSink for NoopHistorySink {
        /// 隔离配置不应投递任何剪贴板事件。
        fn on_clipboard_event(&self, _event: ClipboardHistoryEvent) {}

        /// 隔离配置不应投递任何电源事件。
        fn on_system_event(&self, _event: ClipboardSystemEvent) {}
    }

    /// Test 环境的剪贴板历史端口必须全部为拒绝/不可用实现，绝不启动真实监听、
    /// 访问系统密钥库或查询前台窗口。
    #[test]
    fn isolated_history_config_denies_all_system_ports() {
        let config = history_config(StorageEnvironment::Test);
        let error = config
            .event_source
            .start(Arc::new(NoopHistorySink))
            .expect_err("隔离事件源必须拒绝启动");
        assert_eq!(error.code, ErrorCode::Unsupported);
        let key_status = config.key_service.status();
        assert!(!key_status.available);
        assert!(
            key_status
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("仅保留在本次会话"))
        );
        assert!(!config.auto_paste.available());
        let error = config
            .auto_paste
            .paste(&test_context())
            .expect_err("隔离自动粘贴必须明确不可用");
        assert_eq!(error.code, ErrorCode::Unsupported);
    }

    /// 空壳上下文必须在进入真实后端前被拒绝，避免直接构造上下文绕过服务层。
    #[test]
    fn ensure_context_rejects_missing_identity_fields() {
        let mut context = test_context();
        context.plugin_id = "  ".to_owned();
        assert_eq!(
            ensure_context(&context)
                .expect_err("空插件 ID 必须拒绝")
                .code,
            ErrorCode::PermissionDenied
        );
        let mut context = test_context();
        context.command_id.clear();
        assert_eq!(
            ensure_context(&context)
                .expect_err("空命令 ID 必须拒绝")
                .code,
            ErrorCode::PermissionDenied
        );
        let mut context = test_context();
        context.request_id = String::new();
        assert_eq!(
            ensure_context(&context)
                .expect_err("空请求 ID 必须拒绝")
                .code,
            ErrorCode::PermissionDenied
        );
        assert!(ensure_context(&test_context()).is_ok());
    }

    /// 打开链接复核必须与 v1 一致：只接受公网 HTTPS 且拒绝凭据/显式端口。
    #[test]
    fn open_url_validation_matches_contract() {
        assert!(validate_open_url("https://example.com/docs?q=1").is_ok());
        for rejected in [
            "",
            "http://example.com/",
            "https://user:pass@example.com/",
            "https://example.com:443/",
            "https://localhost/",
            "https://127.0.0.1/",
            "https://example.local/",
            "javascript:alert(1)",
        ] {
            let result = validate_open_url(rejected);
            assert!(
                result.is_err(),
                "契约必须拒绝非法打开地址 {rejected}: {result:?}"
            );
        }
    }
}
