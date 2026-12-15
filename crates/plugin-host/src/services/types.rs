// @author kongweiguang

//! P17 宿主服务的公开上下文、受控系统后端端口与默认安全实现。
//!
//! 系统剪贴板、文件选择器、对话框/通知/窗口动作与网络传输都通过这里的 trait
//! 显式注入；默认实现只返回 `unsupported`（网络除外，默认提供仅 HTTPS、禁重定向
//! 的受控 HTTP 客户端）。这样引擎在无人注入平台适配器时不会触碰用户剪贴板、
//! 文件对话框或通知，测试则注入内存/临时目录后端完成真实 P12/P13 调用验收。

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runba_contracts::{ErrorCode, ResourceKind};
use runba_nsh_runtime::{HostServiceError, HostServiceResult};

/// 后端收到的一次调用只读上下文；不包含插件参数、正文或用户数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAccessContext {
    pub plugin_id: String,
    pub plugin_version: String,
    pub command_id: String,
    pub request_id: String,
    pub instance_id: String,
    pub generation: u64,
    pub data_dir: PathBuf,
    pub dark: bool,
}

/// 剪贴板图片载荷：只由宿主按已授权句柄读取后交给注入后端。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardImage {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// 剪贴板文件载荷：`name` 用于展示，`path` 只在宿主内部复制文件时交给
/// 平台后端，插件协议与历史列表都不暴露真实路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardFile {
    pub name: String,
    pub path: Option<PathBuf>,
    pub size_bytes: u64,
}

/// 系统剪贴板受控接口；实现方不得在宿主默认路径中自动调用。
///
/// 敏感标记必须原样传给平台层，由平台层决定不进入系统剪贴板历史或普通历史；
/// 读取只在插件已获 `clipboard.read` 且运行时校验焦点后由宿主调用。P20 的监听与
/// 历史服务应复用该接口或在其上层实现，而不是绕过权限直接访问系统。
pub trait ClipboardBackend: Send + Sync {
    /// 读取当前剪贴板文本；无文本返回 None。
    fn read_text(&self, _context: &HostAccessContext) -> HostServiceResult<Option<String>> {
        Err(HostServiceError::unsupported("clipboard.readText"))
    }

    /// 显式用户粘贴读取：只在用户主动 Ctrl+V 或菜单粘贴时读取一次当前剪贴板快照，
    /// 按平台优先级返回文本、图片或文件列表之一。
    ///
    /// 默认明确拒绝，防止未注入平台实现时误触系统剪贴板；实现方必须复用与
    /// `ClipboardHistoryContent` 相同的体积、数量与解码上限，不轮询、不落盘、
    /// 不在错误消息中回显正文或真实路径。
    fn read_for_paste(
        &self,
        _context: &HostAccessContext,
    ) -> HostServiceResult<Option<ClipboardHistoryContent>> {
        Err(HostServiceError::unsupported("clipboard.paste"))
    }

    /// 写入纯文本并传递敏感标记。
    fn write_text(
        &self,
        _context: &HostAccessContext,
        _text: &str,
        _sensitive: bool,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("clipboard.writeText"))
    }

    /// 写入受控图片句柄解析出的图片字节并传递敏感标记。
    fn write_image(
        &self,
        _context: &HostAccessContext,
        _image: &ClipboardImage,
        _sensitive: bool,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("clipboard.writeImage"))
    }

    /// 写入历史中的文件列表；默认拒绝，桌面平台适配器实现后文件条目才能复制。
    /// 实现必须只读取宿主传入的可信路径，不把路径回显给插件或日志。
    fn write_files(
        &self,
        _context: &HostAccessContext,
        _files: &[ClipboardFile],
        _sensitive: bool,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("clipboard.writeFiles"))
    }
}

/// 默认剪贴板后端：未注入平台实现时明确拒绝，避免误触系统剪贴板。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedClipboardBackend;

impl ClipboardBackend for UnsupportedClipboardBackend {}

/// 系统剪贴板事件携带的图片元数据与原始字节；历史服务在宿主进程内保存，
/// 列表只返回安全元信息，不把字节回传给插件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardHistoryImage {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// 系统事件源上报的剪贴板内容快照，只表示一次变化，不包含插件上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardHistoryContent {
    Text(String),
    Image(ClipboardHistoryImage),
    Files(Vec<ClipboardFile>),
}

/// 系统事件源上报的一次剪贴板变化；`sensitive` 由平台层根据排除格式等
/// 可信信号给出，历史服务还会叠加文本模式识别，不保证识别所有第三方密码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardHistoryEvent {
    pub content: ClipboardHistoryContent,
    pub source_app: Option<String>,
    pub sensitive: bool,
    pub timestamp_ms: Option<u64>,
}

/// 系统电源事件：睡眠期间丢弃变化，唤醒后恢复采集而不丢历史。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardSystemEvent {
    Suspend,
    Resume,
}

/// 系统事件源回调接收端；实现必须短小且不阻塞系统消息循环，历史服务负责
/// 加锁、过滤、去重与持久化，事件源不得直接把内容写入日志。
pub trait ClipboardHistoryEventSink: Send + Sync {
    fn on_clipboard_event(&self, event: ClipboardHistoryEvent);
    fn on_system_event(&self, event: ClipboardSystemEvent);
}

/// 真实系统事件源端口；桌面 Windows 适配器可独立实现并在 `start` 中注册
/// 剪贴板/电源消息，在 `stop` 中同步移除监听，构造阶段不得启动线程或读写剪贴板。
pub trait ClipboardHistoryEventSource: Send + Sync {
    fn start(&self, sink: Arc<dyn ClipboardHistoryEventSink>) -> HostServiceResult<()>;
    fn stop(&self) -> HostServiceResult<()>;
}

/// 默认事件源：未注入平台实现时明确拒绝启用历史监听，避免误触系统剪贴板。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedClipboardHistoryEventSource;

impl ClipboardHistoryEventSource for UnsupportedClipboardHistoryEventSource {
    /// 默认实现不创建监听线程，启用历史时返回稳定的 unsupported。
    fn start(&self, _sink: Arc<dyn ClipboardHistoryEventSink>) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("clipboard.history"))
    }

    /// 未启动时停止是幂等成功，避免宿主清理阶段误报。
    fn stop(&self) -> HostServiceResult<()> {
        Ok(())
    }
}

/// 系统密钥服务可用性；不可用时历史只驻留内存并让状态明确提示仅会话。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardHistoryKeyStatus {
    pub available: bool,
    pub notice: Option<String>,
}

/// 系统密钥与认证加密端口：实现方从系统密钥库取得/创建受保护密钥，并使用
/// 成熟 AEAD 完成 `seal`/`open`。宿主只负责调用与文件原子替换，绝不自造加密。
pub trait ClipboardHistoryKeyService: Send + Sync {
    fn status(&self) -> ClipboardHistoryKeyStatus;
    fn seal(&self, plaintext: &[u8], aad: &[u8]) -> HostServiceResult<Vec<u8>>;
    fn open(&self, ciphertext: &[u8], aad: &[u8]) -> HostServiceResult<Vec<u8>>;
}

/// 默认密钥服务：没有系统密钥实现时返回不可用，历史服务因此只保留会话数据。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableClipboardHistoryKeyService;

impl ClipboardHistoryKeyService for UnavailableClipboardHistoryKeyService {
    /// 明确报告不可用，供状态返回 sessionOnly 与提示，而不是静默写明文。
    fn status(&self) -> ClipboardHistoryKeyStatus {
        ClipboardHistoryKeyStatus {
            available: false,
            notice: Some("系统密钥服务不可用，剪贴板历史仅保留在本次会话".to_owned()),
        }
    }

    /// 无密钥时拒绝任何加密请求，防止调用方误以为数据已落盘。
    fn seal(&self, _plaintext: &[u8], _aad: &[u8]) -> HostServiceResult<Vec<u8>> {
        Err(HostServiceError::unsupported("clipboard.history.key"))
    }

    /// 无密钥时拒绝解密请求，调用方必须保留原文件并回退会话模式。
    fn open(&self, _ciphertext: &[u8], _aad: &[u8]) -> HostServiceResult<Vec<u8>> {
        Err(HostServiceError::unsupported("clipboard.history.key"))
    }
}

/// 自动粘贴端口：不可用或失败时历史服务退回复制并返回明确回执。
/// `available` 不得触发系统输入或弹窗，构造阶段也不得发起粘贴。
pub trait ClipboardAutoPasteBackend: Send + Sync {
    fn available(&self) -> bool {
        false
    }

    fn paste(&self, _context: &HostAccessContext) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("clipboard.history.paste"))
    }

    /// 撤权或退出时取消尚未完成的主线程交接；默认无操作，生产队列会唤醒等待线程。
    fn cancel_pending(&self) {}
}

/// 默认自动粘贴：明确不可用，`paste` 操作因此总退回复制而不是伪造粘贴成功。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedClipboardAutoPasteBackend;

impl ClipboardAutoPasteBackend for UnsupportedClipboardAutoPasteBackend {}

/// 历史服务时钟端口：生产使用系统时间，测试注入隔离时钟验证保留期与限额清理。
pub trait ClipboardHistoryClock: Send + Sync {
    fn now_unix_ms(&self) -> u64;
}

/// 默认系统时钟；只用于条目时间戳、重复计数与保留期清理。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClipboardHistoryClock;

impl ClipboardHistoryClock for SystemClipboardHistoryClock {
    /// 读取当前 Unix 毫秒；时钟倒退时返回 0，不 panic。
    fn now_unix_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// 剪贴板历史宿主配置：通过 `PluginHostConfig` 注入，不改变既有
/// `HostServiceBindings` 字段布局，保持桌面 P17 调用点源码兼容。
#[derive(Clone)]
pub struct ClipboardHistoryHostConfig {
    pub event_source: Arc<dyn ClipboardHistoryEventSource>,
    pub key_service: Arc<dyn ClipboardHistoryKeyService>,
    pub auto_paste: Arc<dyn ClipboardAutoPasteBackend>,
    pub clock: Arc<dyn ClipboardHistoryClock>,
}

impl std::fmt::Debug for ClipboardHistoryHostConfig {
    /// 只输出实现类型名，避免调试格式暴露密钥服务内部状态。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClipboardHistoryHostConfig")
            .field(
                "event_source",
                &std::any::type_name_of_val(&*self.event_source),
            )
            .field(
                "key_service",
                &std::any::type_name_of_val(&*self.key_service),
            )
            .field("auto_paste", &std::any::type_name_of_val(&*self.auto_paste))
            .field("clock", &std::any::type_name_of_val(&*self.clock))
            .finish()
    }
}

impl Default for ClipboardHistoryHostConfig {
    /// 默认全部安全拒绝，保证隔离模式/测试不接触系统剪贴板、密钥或输入。
    fn default() -> Self {
        Self {
            event_source: Arc::new(UnsupportedClipboardHistoryEventSource),
            key_service: Arc::new(UnavailableClipboardHistoryKeyService),
            auto_paste: Arc::new(UnsupportedClipboardAutoPasteBackend),
            clock: Arc::new(SystemClipboardHistoryClock),
        }
    }
}

/// 文件选择器返回的一个待读资源；路径只在宿主内部保存，不进入协议。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedResource {
    pub path: PathBuf,
    pub name: Option<String>,
    pub mime: Option<String>,
    pub kind: Option<ResourceKind>,
}

impl SelectedResource {
    /// 仅用路径构造选中资源，名称/MIME/种类由宿主按扩展名推导。
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            name: None,
            mime: None,
            kind: None,
        }
    }

    /// 显式提供展示名、MIME 与种类，供需要精确元数据的平台选择器使用。
    pub fn with_metadata(
        path: impl Into<PathBuf>,
        name: impl Into<String>,
        mime: impl Into<String>,
        kind: ResourceKind,
    ) -> Self {
        Self {
            path: path.into(),
            name: Some(name.into()),
            mime: Some(mime.into()),
            kind: Some(kind),
        }
    }
}

/// 保存对话框返回的目标位置；服务据此签发只写句柄。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveTarget {
    pub path: PathBuf,
    pub name: Option<String>,
    pub mime: Option<String>,
    pub kind: Option<ResourceKind>,
}

impl SaveTarget {
    /// 仅用路径构造保存目标，展示名/MIME/种类由宿主推导。
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            name: None,
            mime: None,
            kind: None,
        }
    }
}

/// 受控资源选择接口；只允许用户逐次选择，不能按插件提供的路径打开文件。
pub trait ResourceBackend: Send + Sync {
    /// 让用户选择待读取文件并返回宿主可信路径与元数据。
    fn pick_files(
        &self,
        _context: &HostAccessContext,
        _extensions: Option<&[String]>,
    ) -> HostServiceResult<Vec<SelectedResource>> {
        Err(HostServiceError::unsupported("files.pick"))
    }

    /// 让用户选择保存位置并返回宿主可信路径与元数据。
    fn save_file(
        &self,
        _context: &HostAccessContext,
        _suggested_name: &str,
        _mime: Option<&str>,
    ) -> HostServiceResult<SaveTarget> {
        Err(HostServiceError::unsupported("files.save"))
    }
}

/// 默认资源后端：未注入选择器时拒绝选择与保存。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedResourceBackend;

impl ResourceBackend for UnsupportedResourceBackend {}

/// 宿主确认对话框请求；字段来自已通过 v1 校验的调用参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmDialog {
    pub title: String,
    pub message: String,
    pub confirm_label: Option<String>,
    pub cancel_label: Option<String>,
}

/// 宿主通知请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationRequest {
    pub title: String,
    pub body: String,
}

/// 插件只能控制自己的界面；映射 `window.hide`/`window.detach`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    Hide,
    Detach,
}

/// 界面与跨插件交互回调接口；默认全部拒绝。
///
/// P13 的窗口隐藏/分离与主题订阅由 P13 运行时内部处理，不经过本接口；本接口
/// 覆盖 P12 脚本的同名宿主调用，以及 P12/P13 共用的确认/通知/跨插件调用回调。
pub trait InteractionBackend: Send + Sync {
    /// 请求宿主显示确认对话框并返回用户选择。
    fn confirm(
        &self,
        _context: &HostAccessContext,
        _request: &ConfirmDialog,
    ) -> HostServiceResult<bool> {
        Err(HostServiceError::unsupported("dialog.confirm"))
    }

    /// 请求宿主显示受控通知，不直接调用系统通知 API。
    fn notify(
        &self,
        _context: &HostAccessContext,
        _request: &NotificationRequest,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("notification.show"))
    }

    /// 执行脚本发起的自身窗口动作。
    fn window_action(
        &self,
        _context: &HostAccessContext,
        _action: WindowAction,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("window"))
    }

    /// 转发已授权的跨插件命令调用；实现方负责实际调度目标插件命令。
    fn invoke_command(
        &self,
        _context: &HostAccessContext,
        _target_plugin: &str,
        _command_id: &str,
    ) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("command.invoke"))
    }

    /// 执行插件声明动作中的 HTTPS 打开请求；调用方应保证来自用户主动动作。
    fn open_url(&self, _context: &HostAccessContext, _url: &str) -> HostServiceResult<()> {
        Err(HostServiceError::unsupported("open-url"))
    }
}

/// 默认交互后端：无界面/自动化环境明确拒绝而不弹窗或发通知。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedInteractionBackend;

impl InteractionBackend for UnsupportedInteractionBackend {}

/// 受控网络请求；由服务完成 URL、权限与大小限制后交给传输实现。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkFetchRequest {
    pub url: String,
    pub method: String,
    pub max_bytes: usize,
}

/// 受控网络响应；正文为原始字节，由服务层有界截断并按文本结果编码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkFetchResponse {
    pub status: u16,
    pub mime: String,
    pub body: Vec<u8>,
    pub truncated: bool,
}

/// 可注入的 HTTPS 传输端口；测试用脚本化响应替代真实外网。
pub trait NetworkTransport: Send + Sync {
    /// 执行一次受限 GET/HEAD 请求，不跟随重定向。
    fn fetch(&self, request: &NetworkFetchRequest) -> HostServiceResult<NetworkFetchResponse>;
}

/// 生产默认网络传输：基于 ureq 的 HTTPS 客户端，禁止重定向并限制超时。
pub struct UreqNetworkTransport {
    agent: ureq::Agent,
}

impl std::fmt::Debug for UreqNetworkTransport {
    /// 只输出类型名，避免调试输出代理或证书配置细节。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("UreqNetworkTransport")
    }
}

impl UreqNetworkTransport {
    /// 构造默认受控 HTTPS 客户端；仅启用 https、禁止重定向、限制总耗时与连接耗时。
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(15)))
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_recv_body(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            .user_agent("runba-host/0.1")
            .build();
        Self {
            agent: config.new_agent(),
        }
    }
}

impl Default for UreqNetworkTransport {
    /// 默认构造受控 HTTPS 客户端，避免调用方漏配超时与重定向策略。
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkTransport for UreqNetworkTransport {
    /// 发出 GET/HEAD 请求并按 `max_bytes` 有界读取正文；任何传输错误只给稳定分类，
    /// 不回显 URL 查询参数或响应正文，防止敏感内容进入错误日志。
    fn fetch(&self, request: &NetworkFetchRequest) -> HostServiceResult<NetworkFetchResponse> {
        let response = match request.method.as_str() {
            "HEAD" => self.agent.head(&request.url).call(),
            _ => self.agent.get(&request.url).call(),
        };
        let response = response.map_err(|error| {
            let (message, retryable) = match error {
                ureq::Error::Timeout(_) => ("受控网络请求超时", true),
                _ => ("受控网络请求失败", true),
            };
            let mut mapped = HostServiceError::new(ErrorCode::Unavailable, message);
            mapped.retryable = retryable;
            mapped
        })?;
        let status = response.status().as_u16();
        let mime = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(normalize_mime)
            .unwrap_or_else(|| "text/plain".to_owned());
        let mut body = Vec::new();
        let mut truncated = false;
        if request.method != "HEAD" {
            let mut reader = response.into_body().into_reader();
            let mut buffer = [0u8; 16 * 1024];
            loop {
                let read = reader.read(&mut buffer).map_err(|_| {
                    HostServiceError::new(ErrorCode::Unavailable, "读取受控网络响应失败")
                        .retryable()
                })?;
                if read == 0 {
                    break;
                }
                let remaining = request.max_bytes.saturating_sub(body.len());
                if read > remaining {
                    body.extend_from_slice(&buffer[..remaining]);
                    truncated = true;
                    break;
                }
                body.extend_from_slice(&buffer[..read]);
            }
        }
        Ok(NetworkFetchResponse {
            status,
            mime,
            body,
            truncated,
        })
    }
}

/// 归一化 Content-Type 为 v1 允许的小写 `type/subtype`；非法值回退 `text/plain`。
fn normalize_mime(raw: &str) -> String {
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let valid = base.split_once('/').is_some_and(|(kind, subtype)| {
        !kind.is_empty()
            && !subtype.is_empty()
            && kind.chars().all(|character| character.is_ascii_lowercase())
            && subtype.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || matches!(character, '.' | '+' | '-')
            })
    });
    if valid { base } else { "text/plain".to_owned() }
}

/// 一次宿主服务组合的全部受控后端；未显式注入的能力保持安全拒绝。
#[derive(Clone)]
pub struct HostServiceBindings {
    pub clipboard: Arc<dyn ClipboardBackend>,
    pub resources: Arc<dyn ResourceBackend>,
    pub interaction: Arc<dyn InteractionBackend>,
    pub network: Arc<dyn NetworkTransport>,
}

impl std::fmt::Debug for HostServiceBindings {
    /// 只展示可替换后端的类别，不输出实现内部状态或用户数据。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HostServiceBindings")
            .field("clipboard", &std::any::type_name_of_val(&*self.clipboard))
            .field("resources", &std::any::type_name_of_val(&*self.resources))
            .field(
                "interaction",
                &std::any::type_name_of_val(&*self.interaction),
            )
            .field("network", &std::any::type_name_of_val(&*self.network))
            .finish()
    }
}

impl HostServiceBindings {
    /// 创建默认绑定：剪贴板/资源/交互明确拒绝，网络使用受控 HTTPS 客户端。
    pub fn new() -> Self {
        Self::default()
    }

    /// 替换系统剪贴板后端；桌面组合根必须显式传入平台实现。
    pub fn with_clipboard(mut self, clipboard: Arc<dyn ClipboardBackend>) -> Self {
        self.clipboard = clipboard;
        self
    }

    /// 替换文件选择与保存路径后端；测试注入隔离临时目录实现。
    pub fn with_resources(mut self, resources: Arc<dyn ResourceBackend>) -> Self {
        self.resources = resources;
        self
    }

    /// 替换确认/通知/窗口/跨插件回调后端。
    pub fn with_interaction(mut self, interaction: Arc<dyn InteractionBackend>) -> Self {
        self.interaction = interaction;
        self
    }

    /// 替换受控网络传输；测试注入脚本化响应而不访问外网。
    pub fn with_network(mut self, network: Arc<dyn NetworkTransport>) -> Self {
        self.network = network;
        self
    }
}

impl Default for HostServiceBindings {
    /// 默认绑定不触碰真实剪贴板、选择器或界面，网络仍受权限与 HTTPS 约束。
    fn default() -> Self {
        Self {
            clipboard: Arc::new(UnsupportedClipboardBackend),
            resources: Arc::new(UnsupportedResourceBackend),
            interaction: Arc::new(UnsupportedInteractionBackend),
            network: Arc::new(UreqNetworkTransport::new()),
        }
    }
}
