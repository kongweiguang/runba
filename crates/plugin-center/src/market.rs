// @author kongweiguang

//! 市场网络配置与 HTTP 传输：所有网络 IO 只在此模块和后台线程发生。
//!
//! 正式站点、公钥与独立指纹固定值只在编译期由 `RUNBA_MARKET_URL` /
//! `RUNBA_MARKET_PUBLIC_KEY` / `RUNBA_MARKET_PUBLIC_KEY_SHA256` 成组内置，未配置时返回
//! None，调用方必须继续允许本地导入并明确提示；运行时环境变量、目录响应、缓存文件、
//! 随包公钥或界面输入都不能提供、补充或自证正式公钥信任。

use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use runba_application::CancelToken;
use runba_market_signature::{KeyEntry, KeyRing};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::backend::CenterError;

include!(concat!(env!("OUT_DIR"), "/production_market.rs"));

/// 返回编译期 `RUNBA_MARKET_URL` 内置的正式站点地址；未配置时为 `None`。
///
/// 只读取构建期生成常量，不在运行时读取同名环境变量；三项成组性与独立指纹固定值由
/// `build.rs` 在编译前强制校验，部分、测试源或非法配置不会产生可运行产物。
pub fn production_market_base_url() -> Option<String> {
    PRODUCTION_MARKET_BASE_URL.map(str::to_owned)
}

/// 返回编译期 `RUNBA_MARKET_PUBLIC_KEY` 组成的正式预信任密钥环；未配置时为 `None`。
///
/// 公钥已在构建期通过 Minisign 格式、key id、非测试密钥与独立指纹固定校验；测试或演示
/// 必须显式走隔离配置，不能把测试公钥写进生产默认值，否则任何测试签名都能在正式宿主中
/// 被信任。
pub fn production_keyring() -> Option<KeyRing> {
    let public_key = PRODUCTION_MARKET_PUBLIC_KEY?;
    let entry = KeyEntry::active(public_key).expect("构建期校验过的正式公钥必须合法");
    Some(KeyRing::new(vec![entry]).expect("构建期校验过的正式密钥环必须有效"))
}

/// 计算 Minisign 公钥块的正式指纹：SHA-256(原始 32 字节 Ed25519 公钥)，小写十六进制。
///
/// 指纹口径避开不受保护的 untrusted comment，也不截断为 8 字节 key id；发行门禁可用它
/// 与独立受保护渠道固定的 `RUNBA_MARKET_PUBLIC_KEY_SHA256` 逐字核对。
pub fn production_market_key_fingerprint() -> Option<String> {
    let keyring = production_keyring()?;
    let entry = keyring.entries().first()?;
    let digest: [u8; 32] = Sha256::digest(entry.public_key().bytes()).into();
    let computed: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let pinned = PRODUCTION_MARKET_PUBLIC_KEY_SHA256?;
    if computed != pinned {
        return None;
    }
    Some(computed)
}

/// 返回编译期正式公钥的展示序 key id；未配置时为 `None`。
pub fn production_market_key_id_hex() -> Option<String> {
    let keyring = production_keyring()?;
    keyring.entries().first().map(|entry| entry.key_id_hex())
}

/// 正式市场内置信任摘要：供发行门禁回读站点主机、公钥指纹与 key id，核验没有混入测试源。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionMarketTrust {
    pub base_url: String,
    pub source_host: String,
    pub key_id_hex: String,
    pub key_fingerprint_sha256: String,
}

/// 返回当前构建内置的正式市场信任摘要；未配置时返回 `None`。
///
/// 摘要只从编译期常量与同一密钥环派生，不读取运行时环境或网络；未配置和配置状态都可
/// 被发行验收程序直接判断，配置状态还必须通过构建期测试源/测试密钥与指纹固定校验。
pub fn production_market_trust() -> Option<ProductionMarketTrust> {
    let base_url = production_market_base_url()?;
    let parsed = url::Url::parse(&base_url).ok()?;
    let host = parsed.host_str()?;
    let source_host = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    Some(ProductionMarketTrust {
        base_url,
        source_host,
        key_id_hex: production_market_key_id_hex()?,
        key_fingerprint_sha256: production_market_key_fingerprint()?,
    })
}

/// 生产默认配置摘要，供宿主在未配置时生成清晰提示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProductionMarket {
    pub base_url_configured: bool,
    pub keyring_configured: bool,
}

impl ProductionMarket {
    /// 描述当前宿主版本内置的正式配置状态。
    pub fn current() -> Self {
        Self {
            base_url_configured: production_market_base_url().is_some(),
            keyring_configured: production_keyring().is_some(),
        }
    }

    /// 站点与密钥环都配置后才能访问签名市场。
    pub fn configured(self) -> bool {
        self.base_url_configured && self.keyring_configured
    }

    /// 返回当前构建的正式信任摘要；未配置时为 `None`。
    pub fn trust(self) -> Option<ProductionMarketTrust> {
        production_market_trust()
    }
}

/// 市场配置来源类型：正式构建、显式注入或隔离测试快照。
///
/// 插件中心据此把隔离快照明确标注为测试来源并禁止产生“官方/已发布”状态，同时保留
/// P03 v1 原 ID、原签名与原安装路径；显式注入入口保持既有 P16 回归语义不变。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MarketSourceKind {
    #[default]
    Production,
    Configured,
    IsolatedSnapshot,
}

impl MarketSourceKind {
    /// 是否为显式隔离测试快照来源；界面和报告据此使用测试来源标记而非正式发布措辞。
    pub fn is_isolated_snapshot(self) -> bool {
        self == Self::IsolatedSnapshot
    }
}

/// 网络传输错误分类，供界面区分取消、断网、HTTP 错误与超限。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchErrorKind {
    Cancelled,
    Network,
    HttpStatus(u16),
    TooLarge,
    InvalidUrl,
}

/// 传输层错误，只保留单行原因，不包含凭据或响应正文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchError {
    pub kind: FetchErrorKind,
    pub message: String,
}

impl FetchError {
    /// 构造单行错误；原因清洗换行，避免诊断或提示条被响应内容撑开。
    pub fn new(kind: FetchErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: sanitize_line(&message.into()),
        }
    }

    /// 是否由协作取消触发；调用方据此区分用户取消与真实网络失败。
    pub fn is_cancelled(&self) -> bool {
        self.kind == FetchErrorKind::Cancelled
    }
}

impl std::fmt::Display for FetchError {
    /// 直接展示单行原因，交由上层补充标题与恢复动作。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

/// 单次拉取的选项；回调只上报已接收字节与可选总长度，不接触 UI。
pub struct FetchOptions<'a> {
    pub url: &'a str,
    pub max_bytes: u64,
    pub cancel: &'a CancelToken,
    pub on_progress: &'a mut dyn FnMut(u64, Option<u64>),
}

/// 可注入的传输端口；生产使用 ureq HTTPS，测试注入指向本地临时 HTTPS 站点的实现。
pub trait MarketTransport: Send + Sync {
    /// 按块读取资源并交给 sink；必须在每块前后检查取消，超限时失败关闭。
    fn fetch(
        &self,
        options: FetchOptions<'_>,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
    ) -> Result<(), FetchError>;
}

/// 基于 ureq 的 HTTPS 传输；禁止在正式宿主中关闭证书校验。
pub struct HttpTransport {
    agent: ureq::Agent,
}

impl HttpTransport {
    /// 创建带连接/总超时的标准 HTTPS 客户端；使用 Mozilla 根证书校验服务器。
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .timeout_connect(Some(Duration::from_secs(5)))
            .http_status_as_error(false)
            .user_agent("runba-plugin-center/0.1")
            .build();
        Self {
            agent: config.new_agent(),
        }
    }

    /// 使用调用方配置好的代理（测试用本地根证书），供隔离站点验证而不削弱生产校验。
    pub fn from_agent(agent: ureq::Agent) -> Self {
        Self { agent }
    }
}

impl Default for HttpTransport {
    /// 默认构造标准 HTTPS 客户端，避免调用方忘记配置超时。
    fn default() -> Self {
        Self::new()
    }
}

impl MarketTransport for HttpTransport {
    /// 逐块读取响应，强制字节上限与取消检查，避免大文件或断网拖住后台任务。
    fn fetch(
        &self,
        options: FetchOptions<'_>,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
    ) -> Result<(), FetchError> {
        if options.cancel.is_cancelled() {
            return Err(FetchError::new(
                FetchErrorKind::Cancelled,
                "请求已取消，未访问网络",
            ));
        }
        let url = url::Url::parse(options.url).map_err(|error| {
            FetchError::new(
                FetchErrorKind::InvalidUrl,
                format!("无效的资源地址：{}", sanitize_line(&error.to_string())),
            )
        })?;
        if url.scheme() != "https" && url.scheme() != "http" {
            return Err(FetchError::new(
                FetchErrorKind::InvalidUrl,
                "市场资源只允许 HTTP(S) 地址",
            ));
        }
        let mut response = self.agent.get(options.url).call().map_err(map_ureq_error)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(FetchError::new(
                FetchErrorKind::HttpStatus(status),
                format!("服务器返回 HTTP {status}"),
            ));
        }
        let total = response.body_mut().content_length();
        let body = response.into_body();
        let mut reader = body.into_reader();
        let mut buffer = [0u8; 16 * 1024];
        let mut received = 0u64;
        (options.on_progress)(0, total);
        loop {
            if options.cancel.is_cancelled() {
                return Err(FetchError::new(
                    FetchErrorKind::Cancelled,
                    "下载已取消，临时数据已丢弃",
                ));
            }
            let read = reader.read(&mut buffer).map_err(|error| {
                FetchError::new(
                    FetchErrorKind::Network,
                    format!("读取响应失败：{}", sanitize_line(&error.to_string())),
                )
            })?;
            if read == 0 {
                break;
            }
            received = received.saturating_add(read as u64);
            if received > options.max_bytes {
                return Err(FetchError::new(
                    FetchErrorKind::TooLarge,
                    format!("响应超过允许的 {} 字节上限", options.max_bytes),
                ));
            }
            sink(&buffer[..read])?;
            (options.on_progress)(received, total);
        }
        Ok(())
    }
}

/// 把 ureq 错误映射成稳定分类；HTTP 状态与网络失败分开，便于界面选择提示措辞。
fn map_ureq_error(error: ureq::Error) -> FetchError {
    match error {
        ureq::Error::StatusCode(code) => FetchError::new(
            FetchErrorKind::HttpStatus(code),
            format!("服务器返回 HTTP {code}"),
        ),
        ureq::Error::Io(io_error) => FetchError::new(
            FetchErrorKind::Network,
            format!("无法连接市场：{}", sanitize_line(&io_error.to_string())),
        ),
        other => FetchError::new(
            FetchErrorKind::Network,
            format!("市场请求失败：{}", sanitize_line(&other.to_string())),
        ),
    }
}

/// 市场配置：站点、密钥环、传输与隔离缓存目录全部由宿主显式注入。
///
/// 缓存目录必须位于当前环境（开发/测试/正式）的独立目录下；本模块不读取
/// 用户正式目录，也不从网络或包内补充公钥环。
#[derive(Clone)]
pub struct MarketConfig {
    // 字段只在本 crate 组合层读取，外部只能经 production/configured/isolated_snapshot 构造，
    // 防止界面或第三方直接把网络/文件中的公钥塞进信任配置。
    pub(crate) base_url: Option<String>,
    pub(crate) keyring: Option<KeyRing>,
    pub(crate) transport: Arc<dyn MarketTransport>,
    pub(crate) cache_dir: std::path::PathBuf,
    pub(crate) source_kind: MarketSourceKind,
}

impl MarketConfig {
    /// 正式默认配置：站点与密钥环均未配置时保持本地导入可用，并给出明确提示。
    pub fn production(cache_dir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            base_url: production_market_base_url(),
            keyring: production_keyring(),
            transport: Arc::new(HttpTransport::new()),
            cache_dir: cache_dir.into(),
            source_kind: MarketSourceKind::Production,
        }
    }

    /// 宿主显式提供服务地址与预信任密钥环；这两个参数只能由组合根传入。
    pub fn configured(
        cache_dir: impl Into<std::path::PathBuf>,
        base_url: impl Into<String>,
        keyring: KeyRing,
        transport: Arc<dyn MarketTransport>,
    ) -> Self {
        Self {
            base_url: Some(base_url.into()),
            keyring: Some(keyring),
            transport,
            cache_dir: cache_dir.into(),
            source_kind: MarketSourceKind::Configured,
        }
    }

    /// 返回当前配置来源类型；正式默认、显式注入与隔离测试快照必须可区分。
    pub fn source_kind(&self) -> MarketSourceKind {
        self.source_kind
    }

    /// 是否为显式隔离测试快照配置；产品默认不会进入该模式。
    pub fn is_isolated_snapshot(&self) -> bool {
        self.source_kind.is_isolated_snapshot()
    }

    /// 站点与密钥环同时存在才视为配置完成；缺一项时仍显示未配置提示。
    pub fn is_configured(&self) -> bool {
        self.base_url
            .as_deref()
            .is_some_and(|url| !url.trim().is_empty())
            && self.keyring.is_some()
    }

    /// 从基础地址拼出固定入口，避免目录文件路径散落在界面层。
    pub fn entry_url(&self, file_name: &str) -> Result<String, CenterError> {
        let base = self
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|base| !base.is_empty())
            .ok_or_else(|| CenterError::new("market-unconfigured", "正式市场尚未配置访问地址"))?;
        let base = base.trim_end_matches('/');
        Ok(format!("{base}/{file_name}"))
    }

    /// 展示用的市场主机名，不把完整路径或查询串写入界面与持久状态。
    pub fn source_host(&self) -> Option<String> {
        let base = self.base_url.as_deref()?.trim();
        let parsed = url::Url::parse(base).ok()?;
        parsed.host_str().map(|host| match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        })
    }
}

impl std::fmt::Debug for MarketConfig {
    /// 避免 Debug 输出传输对象细节，只保留配置状态与缓存目录。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MarketConfig")
            .field("configured", &self.is_configured())
            .field("source_host", &self.source_host())
            .field("source_kind", &self.source_kind)
            .field("cache_dir", &self.cache_dir)
            .finish()
    }
}

/// 单行清洗：去掉控制字符并截断过长输入，避免响应内容污染提示与诊断。
pub fn sanitize_line(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let cleaned = cleaned.trim();
    let limited: String = cleaned.chars().take(400).collect();
    limited
}

/// 当前 Unix 毫秒时间戳；仅用于缓存时间展示与状态持久化，不写入目录签名输入。
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// 缓存时间相对文案，供离线条显示“12 分钟前”等可读更新时间。
pub fn relative_time_text(fetched_at_unix_ms: Option<u64>, now_unix_ms: u64) -> String {
    let Some(fetched_at) = fetched_at_unix_ms else {
        return "未知时间".to_owned();
    };
    let elapsed_seconds = now_unix_ms.saturating_sub(fetched_at) / 1000;
    if elapsed_seconds < 60 {
        "刚刚".to_owned()
    } else if elapsed_seconds < 3600 {
        format!("{} 分钟前", elapsed_seconds / 60)
    } else if elapsed_seconds < 86_400 {
        format!("{} 小时前", elapsed_seconds / 3600)
    } else {
        format!("{} 天前", elapsed_seconds / 86_400)
    }
}

/// 供 UI/测试构造单行状态标签的序列化辅助结构。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FetchProgressSnapshot {
    pub received: u64,
    pub total: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正式配置只能处于“全未配置”或“站点与密钥环都配置”两种状态。
    ///
    /// 构建脚本已经在编译期拒绝部分或非法输入；本测试再核对生成常量与运行时访问器一致，
    /// 避免有人改成运行时读取环境变量后出现只配置一半的信任状态。
    #[test]
    fn production_market_configuration_is_all_or_nothing() {
        let status = ProductionMarket::current();
        assert_eq!(status.base_url_configured, status.keyring_configured);
        assert_eq!(status.configured(), status.base_url_configured);
        let base_url = production_market_base_url();
        let keyring = production_keyring();
        assert_eq!(base_url.is_some(), keyring.is_some());
        assert_eq!(
            PRODUCTION_MARKET_PUBLIC_KEY_SHA256.is_some(),
            base_url.is_some()
        );
        if let Some(base_url) = base_url {
            assert!(base_url.starts_with("https://"));
            assert!(keyring.is_some());
            let trust = status.trust().expect("已配置构建必须提供可核验摘要");
            assert_eq!(trust.base_url, base_url);
            assert_eq!(trust.key_fingerprint_sha256.len(), 64);
            assert_eq!(
                Some(trust.key_fingerprint_sha256.clone()),
                production_market_key_fingerprint()
            );
            assert_eq!(
                Some(trust.key_id_hex.clone()),
                production_market_key_id_hex()
            );
            assert!(
                !trust.source_host.ends_with(".test")
                    && !trust.source_host.ends_with(".invalid")
                    && trust.source_host != "localhost"
            );
        } else {
            assert!(production_market_key_fingerprint().is_none());
            assert!(production_market_key_id_hex().is_none());
            assert!(status.trust().is_none());
        }
    }
}
