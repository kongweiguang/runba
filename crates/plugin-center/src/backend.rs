// @author kongweiguang

//! 插件中心后台服务：市场验签/缓存/下载、P11 预检确认与插件动作。
//!
//! 所有方法都是同步阻塞 API，调用方必须放到后台线程或共享阻塞池，不能在 GPUI 前台
//! 调用；视图通过线程通道接收进度与结果，从而保证网络 IO、ZIP 解包、版本切换都不占 UI 线程。

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use runba_application::CancelToken;
use runba_infrastructure::StoragePaths;
use runba_market_signature::{CatalogState, MAX_CATALOG_BYTES, MAX_SIGNATURE_FILE_BYTES};
use runba_plugin_manager::{
    InstallApproval, InstallReceipt, ManagerConfig, ManagerError, PackageSource, PluginDetails,
    PluginLifecycle, PluginManager, PluginState, PreflightReport, RecoveryReport, RetainedDataInfo,
    SourceKind, UninstallReport, VerifiedCatalogSnapshot, verify_catalog_snapshot,
};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::market::{
    FetchError, FetchErrorKind, FetchOptions, MarketConfig, MarketSourceKind, now_unix_ms,
    relative_time_text,
};
use crate::model::CachedMarketState;

/// 状态文件版本；读到其他版本时保留原件并提示缓存损坏，不静默覆盖。
const CACHE_SCHEMA_VERSION: u32 = 1;
/// 状态 JSON 上限，避免损坏的大文件拖垮界面启动。
const MAX_STATE_BYTES: usize = 1024 * 1024;
/// 下载临时文件序号，保证同一毫秒内并发准备也不会重名。
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// 后台错误：保留稳定码、可展示原因、是否可重试以及回滚恢复的旧版本。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CenterError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub plugin_id: Option<String>,
    pub restored_version: Option<String>,
}

impl CenterError {
    /// 构造一条可展示错误，默认允许重试；凭据/配置类错误由调用方显式标记不可重试。
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: crate::market::sanitize_line(&message.into()),
            retryable: true,
            plugin_id: None,
            restored_version: None,
        }
    }

    /// 用户取消不是错误诊断，统一使用稳定码 cancelled 供视图清理进度并提示。
    pub fn cancelled() -> Self {
        Self {
            code: "cancelled".to_owned(),
            message: "操作已取消，临时文件已清理".to_owned(),
            retryable: false,
            plugin_id: None,
            restored_version: None,
        }
    }

    /// 是否由取消触发；确认与下载阶段都需要用同一判断避免重复提示错误。
    pub fn is_cancelled(&self) -> bool {
        self.code == "cancelled"
    }

    /// 投影 P11 管理器错误；回滚成功时把恢复的旧版本单独保存在 restored_version。
    pub fn from_manager(error: ManagerError) -> Self {
        let mut mapped = Self {
            code: error.code().to_owned(),
            message: crate::market::sanitize_line(&format!(
                "{}（{}）",
                error.message(),
                error.operation()
            )),
            retryable: !matches!(
                error.kind(),
                runba_plugin_manager::ManagerErrorKind::PreflightNotFound
            ),
            plugin_id: error.plugin_id().map(str::to_owned),
            restored_version: error.restored_version().map(str::to_owned),
        };
        if mapped.code == "preflight-stale" {
            mapped.message = format!(
                "安装包或插件状态已变化，请重新预检后再确认：{}",
                mapped.message
            );
        }
        if mapped.code == "permissions-not-approved" {
            mapped.retryable = true;
        }
        mapped
    }

    /// 投影传输层错误；取消与网络/HTTP/超限分类保留，保留缓存旧目录的上层提示。
    pub fn from_fetch(error: FetchError) -> Self {
        if error.is_cancelled() {
            return Self::cancelled();
        }
        let code = match error.kind {
            FetchErrorKind::Cancelled => "cancelled",
            FetchErrorKind::Network => "market-offline",
            FetchErrorKind::HttpStatus(code) => {
                if code == 404 {
                    "market-not-found"
                } else {
                    "market-http-error"
                }
            }
            FetchErrorKind::TooLarge => "market-too-large",
            FetchErrorKind::InvalidUrl => "market-invalid-url",
        };
        Self::new(code, error.message)
    }
}

impl std::fmt::Display for CenterError {
    /// 直接展示单行原因，界面再按 code 选择标题和恢复操作。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CenterError {}

/// 市场状态视图：不含签名快照本体，供控制器/界面判断离线、未配置与缓存时间。
#[derive(Clone, Debug, Default)]
pub struct MarketStatusView {
    pub configured: bool,
    /// 市场配置来源类型；隔离快照必须明确显示为测试来源，不能被当成正式发布。
    pub source_kind: MarketSourceKind,
    pub source_url: Option<String>,
    pub sequence: Option<u64>,
    pub digest_hex: Option<String>,
    pub key_id_hex: Option<String>,
    pub fetched_at_unix_ms: Option<u64>,
    pub from_cache: bool,
    pub offline: bool,
    pub refresh_error: Option<String>,
    pub cache_error: Option<String>,
}

impl MarketStatusView {
    /// 是否处于“正式未配置”状态；界面据此固定显示本地导入提示。
    pub fn unconfigured(&self) -> bool {
        !self.configured
    }

    /// 缓存时间相对描述，供离线条和页脚展示。
    pub fn cache_time_text(&self) -> String {
        relative_time_text(self.fetched_at_unix_ms, now_unix_ms())
    }

    /// 是否存在可用的已验证目录快照。
    pub fn has_catalog(&self) -> bool {
        self.sequence.is_some()
    }

    /// 是否为显式隔离测试快照；界面据此展示测试来源提示并避免正式发布措辞。
    pub fn is_isolated_snapshot(&self) -> bool {
        self.source_kind.is_isolated_snapshot()
    }
}

/// 打开时从缓存与 P11 拉取的初始数据。
#[derive(Clone, Debug)]
pub struct InitialData {
    pub market: MarketStatusView,
    pub catalog: Option<VerifiedCatalogSnapshot>,
    pub installed: Vec<PluginDetails>,
    pub retained: Vec<RetainedDataInfo>,
    pub recovery: Option<RecoveryReport>,
}

/// 安装模式：已有记录为更新，否则为全新安装。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallMode {
    Install,
    Update,
}

impl InstallMode {
    /// 用于进度和提示文案的中文动作名。
    pub fn verb(self) -> &'static str {
        match self {
            Self::Install => "安装",
            Self::Update => "更新",
        }
    }
}

/// 预检完成后的待确认安装；市场包记录临时文件路径以便确认/取消后清理。
#[derive(Clone, Debug)]
pub struct PreparedInstall {
    pub report: PreflightReport,
    pub mode: InstallMode,
    pub local: bool,
    pub temp_package: Option<PathBuf>,
}

/// 刷新目录成功后的结果摘要。
#[derive(Clone, Debug)]
pub struct RefreshOutcome {
    pub sequence: u64,
    pub idempotent: bool,
    pub fetched_at_unix_ms: u64,
    pub key_id_hex: String,
}

/// 安装确认成功后的回执与最新已安装列表。
#[derive(Clone, Debug)]
pub struct ConfirmOutcome {
    pub receipt: InstallReceipt,
    pub mode: InstallMode,
    pub installed: Vec<PluginDetails>,
    pub retained: Vec<RetainedDataInfo>,
}

/// 插件管理动作结果，后台线程一次返回最新列表避免 UI 再发一次阻塞调用。
#[derive(Clone, Debug)]
pub struct ManagementOutcome {
    pub installed: Vec<PluginDetails>,
    pub retained: Vec<RetainedDataInfo>,
    pub uninstall: Option<UninstallReport>,
}

/// 插件中心后台选项：只注入显式市场配置与传输，不信任任何外部公钥。
#[derive(Clone, Debug)]
pub struct PluginCenterOptions {
    pub market: MarketConfig,
}

/// 后台内部市场状态；快照与签名状态只在持有锁时更新，网络阶段不持锁。
struct MarketRuntime {
    status: MarketStatusView,
    catalog: Option<VerifiedCatalogSnapshot>,
    state: Option<CatalogState>,
    bytes: Option<Vec<u8>>,
    signature: Option<String>,
    /// 当前内存中已验证可用的缓存代数名；回退恢复后指向有效旧代，供下次提交保留。
    generation: Option<String>,
    /// 根状态损坏/缺失且无任何可验签缓存能建立防回滚下限时置真，刷新失败关闭。
    cache_recovery_blocked: bool,
}

/// 插件中心后台服务句柄；克隆共享同一个 P11 管理器、市场状态与临时文件登记。
#[derive(Clone)]
pub struct PluginCenterBackend {
    inner: Arc<BackendInner>,
}

struct BackendInner {
    manager: PluginManager,
    market: MarketConfig,
    runtime: Mutex<MarketRuntime>,
    refresh_lock: Mutex<()>,
    pending_files: Mutex<HashMap<String, PathBuf>>,
    downloads_dir: PathBuf,
}

impl PluginCenterBackend {
    /// 打开 P11 管理器并加载隔离缓存；缓存损坏只提示，不删除原件也不阻止本地导入。
    pub fn open(
        paths: StoragePaths,
        manager_config: ManagerConfig,
        lifecycle: Arc<dyn PluginLifecycle>,
        market: MarketConfig,
    ) -> Result<Self, CenterError> {
        let manager = PluginManager::open(paths, manager_config, lifecycle)
            .map_err(CenterError::from_manager)?;
        Self::new(manager, market)
    }

    /// 在已由桌面组合根打开的 P11 管理器上构造后台服务。
    pub fn new(manager: PluginManager, market: MarketConfig) -> Result<Self, CenterError> {
        let downloads_dir = market.cache_dir.join("downloads");
        fs::create_dir_all(&downloads_dir).map_err(|error| {
            CenterError::new(
                "cache-io",
                format!(
                    "无法创建插件中心缓存目录：{}",
                    crate::market::sanitize_line(&error.to_string())
                ),
            )
        })?;
        // 上次进程的临时包都已随预检令牌失效，启动时清理，避免临时下载无限积累。
        cleanup_dir_files(&downloads_dir);
        let mut runtime = MarketRuntime {
            status: MarketStatusView {
                configured: market.is_configured(),
                source_kind: market.source_kind(),
                source_url: market.source_host(),
                ..Default::default()
            },
            catalog: None,
            state: None,
            bytes: None,
            signature: None,
            generation: None,
            cache_recovery_blocked: false,
        };
        load_cache(&market, &mut runtime);
        let inner = Arc::new(BackendInner {
            manager,
            market,
            runtime: Mutex::new(runtime),
            refresh_lock: Mutex::new(()),
            pending_files: Mutex::new(HashMap::new()),
            downloads_dir,
        });
        Ok(Self { inner })
    }

    /// 返回底层 P11 管理器，供组合根需要共享生命周期/命令注册时做只读访问。
    pub fn manager(&self) -> &PluginManager {
        &self.inner.manager
    }

    /// 返回市场缓存/状态只读视图。
    pub fn market_status(&self) -> MarketStatusView {
        self.inner
            .runtime
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .status
            .clone()
    }

    /// 返回当前已验证目录快照；调用方不得自行缓存旧快照绕过序号检查。
    pub fn current_catalog(&self) -> Option<VerifiedCatalogSnapshot> {
        self.inner
            .runtime
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .catalog
            .clone()
    }

    /// 汇总初始数据：缓存市场视图、已安装详情、保留数据与中断恢复报告。
    pub fn initial_data(&self) -> InitialData {
        let runtime = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
        let market = runtime.status.clone();
        let catalog = runtime.catalog.clone();
        drop(runtime);
        let retained = self.installed_snapshot();
        InitialData {
            market,
            catalog,
            installed: retained.installed,
            retained: retained.retained,
            recovery: self.inner.manager.recovery_report(),
        }
    }

    /// 返回已安装插件详情与保留数据目录；挂起事务时返回空列表，由界面提示需重新打开。
    ///
    /// 隔离测试快照模式在插件中心边界把已安装市场来源统一投影为非官方测试来源，
    /// 防止原始 P11 按发布者字符串得出的 official 状态在重启或详情页中泄露为正式发布。
    pub fn installed_snapshot(&self) -> InstalledSnapshot {
        let mut installed: Vec<PluginDetails> = self
            .inner
            .manager
            .list_plugins()
            .into_iter()
            .filter_map(|summary| self.inner.manager.get_plugin(&summary.id).ok())
            .collect();
        if self.inner.market.is_isolated_snapshot() {
            for details in &mut installed {
                if matches!(
                    details.summary.source.kind,
                    SourceKind::Market | SourceKind::MarketTest
                ) {
                    details.summary.source.official = false;
                }
            }
        }
        let retained = self.inner.manager.list_retained_data().unwrap_or_default();
        InstalledSnapshot {
            installed,
            retained,
        }
    }

    /// 标记隔离测试快照预检报告：保留原 ID/签名/权限，但清除官方状态并加入测试来源警告。
    fn mark_test_source_report(&self, report: &mut PreflightReport) {
        if !self.inner.market.is_isolated_snapshot() {
            return;
        }
        report.source.official = false;
        const WARNING: &str = "隔离测试快照来源（非正式发布）：目录与包通过原 P03 签名校验，但不会被标记为官方或已发布来源";
        if !report.warnings.iter().any(|warning| warning == WARNING) {
            report.warnings.push(WARNING.to_owned());
        }
    }

    /// 读取并清除上次中断恢复报告，供界面只提示一次。
    pub fn take_recovery_report(&self) -> Option<RecoveryReport> {
        self.inner.manager.take_recovery_report()
    }

    /// 刷新签名目录：从已配置基础地址拉取固定入口，验签/防回退通过后才写缓存。
    ///
    /// 失败时绝不覆盖当前有效快照与缓存文件；断网保留缓存并标记离线，坏签名或回退
    /// 把具体错误放进 refresh_error，界面据此提供重试且保留旧版列表。
    pub fn refresh_catalog(
        &self,
        cancel: &CancelToken,
        on_progress: &mut dyn FnMut(f32, &str),
    ) -> Result<RefreshOutcome, CenterError> {
        if !self.inner.market.is_configured() {
            let mut runtime = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
            runtime.status.configured = false;
            runtime.status.source_kind = self.inner.market.source_kind();
            runtime.status.source_url = self.inner.market.source_host();
            return Err(CenterError::new(
                "market-unconfigured",
                "正式市场尚未配置站点或内置公钥，当前仅支持本地导入 .runba 包",
            ));
        }
        let _refresh_guard = self
            .inner
            .refresh_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cancel.is_cancelled() {
            return Err(CenterError::cancelled());
        }
        let recovery_blocked = {
            let runtime = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
            runtime.cache_recovery_blocked
        };
        if recovery_blocked {
            return self.fail_refresh(CenterError::new(
                "cache-invalid",
                "本地目录状态缓存损坏或缺失且无法建立防回滚下限；已拒绝把当前目录当作首次安装，请修复或清理缓存后再刷新",
            ));
        }
        let keyring = self
            .inner
            .market
            .keyring
            .as_ref()
            .ok_or_else(|| CenterError::new("market-unconfigured", "缺少宿主内置市场公钥"))?;
        on_progress(5.0, "正在连接市场");
        let catalog_url = self
            .inner
            .market
            .entry_url("catalog.json")
            .map_err(|mut error| {
                error.retryable = false;
                error
            })?;
        let signature_url = self
            .inner
            .market
            .entry_url("catalog.json.minisig")
            .map_err(|mut error| {
                error.retryable = false;
                error
            })?;
        let mut catalog_bytes = Vec::new();
        let mut signature_phase = 0.0f32;
        let fetch_catalog = self.inner.market.transport.fetch(
            FetchOptions {
                url: &catalog_url,
                max_bytes: MAX_CATALOG_BYTES as u64,
                cancel,
                on_progress: &mut |received, total| {
                    if let Some(total) = total.filter(|total| *total > 0) {
                        let ratio = (received as f32 / total as f32).clamp(0.0, 1.0);
                        signature_phase = 5.0 + ratio * 55.0;
                    } else {
                        signature_phase = 30.0;
                    }
                    on_progress(signature_phase, "正在下载已签名目录");
                },
            },
            &mut |chunk| {
                catalog_bytes.extend_from_slice(chunk);
                Ok(())
            },
        );
        if let Err(error) = fetch_catalog {
            return self.fail_refresh(CenterError::from_fetch(error));
        }
        let mut signature_bytes = Vec::new();
        let fetch_signature = self.inner.market.transport.fetch(
            FetchOptions {
                url: &signature_url,
                max_bytes: MAX_SIGNATURE_FILE_BYTES as u64,
                cancel,
                on_progress: &mut |_received, _total| {
                    on_progress(64.0, "正在下载目录签名");
                },
            },
            &mut |chunk| {
                signature_bytes.extend_from_slice(chunk);
                Ok(())
            },
        );
        if let Err(error) = fetch_signature {
            return self.fail_refresh(CenterError::from_fetch(error));
        }
        let signature_text = match String::from_utf8(signature_bytes) {
            Ok(text) => text,
            Err(_) => {
                return self.fail_refresh(CenterError::new(
                    "catalog-invalid",
                    "目录签名文件不是合法 UTF-8 文本",
                ));
            }
        };
        on_progress(70.0, "正在校验 Ed25519 签名与序号");
        let current_state = {
            let runtime = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
            runtime.state
        };
        let accepted = match verify_catalog_snapshot(
            &catalog_bytes,
            &signature_text,
            keyring,
            current_state.as_ref(),
        ) {
            Ok(accepted) => accepted,
            Err(error) => return self.fail_refresh(CenterError::from_manager(error)),
        };
        let sequence = accepted.snapshot.sequence();
        let digest_hex = accepted.snapshot.digest_hex().to_owned();
        let key_id_hex = accepted.snapshot.key_id_hex().to_owned();
        let fetched_at = now_unix_ms();
        let snapshot = accepted.snapshot.clone();
        let next_state = accepted.next_state;
        on_progress(82.0, "正在写入最后有效缓存");
        let previous_valid_generation = {
            let runtime = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
            runtime.generation.clone()
        };
        let new_generation = match persist_cache(
            &self.inner.market.cache_dir,
            &catalog_bytes,
            &signature_text,
            &CachedMarketState {
                schema_version: CACHE_SCHEMA_VERSION,
                last_sequence: next_state.last_sequence(),
                last_digest: next_state.last_digest_hex(),
                fetched_at_unix_ms: fetched_at,
                source_host: self.inner.market.source_host(),
                key_id_hex: Some(key_id_hex.clone()),
                cache_generation: None,
            },
            previous_valid_generation.as_deref(),
        ) {
            Ok(generation) => generation,
            Err(error) => return self.fail_refresh(error),
        };
        {
            let mut runtime = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
            runtime.status.configured = true;
            runtime.status.sequence = Some(sequence);
            runtime.status.digest_hex = Some(digest_hex);
            runtime.status.key_id_hex = Some(key_id_hex.clone());
            runtime.status.fetched_at_unix_ms = Some(fetched_at);
            runtime.status.from_cache = false;
            runtime.status.offline = false;
            runtime.status.refresh_error = None;
            runtime.status.cache_error = None;
            runtime.catalog = Some(snapshot);
            runtime.state = Some(next_state);
            runtime.bytes = Some(catalog_bytes);
            runtime.signature = Some(signature_text);
            runtime.generation = Some(new_generation);
            runtime.cache_recovery_blocked = false;
        }
        on_progress(100.0, "目录已更新并验证签名");
        Ok(RefreshOutcome {
            sequence,
            idempotent: accepted.idempotent,
            fetched_at_unix_ms: fetched_at,
            key_id_hex,
        })
    }

    /// 统一更新刷新失败状态并保留旧目录：网络错误标离线，验签失败保留 refresh_error。
    fn fail_refresh(&self, error: CenterError) -> Result<RefreshOutcome, CenterError> {
        let mut runtime = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
        if error.code == "market-offline"
            || error.code == "market-http-error"
            || error.code == "market-too-large"
        {
            runtime.status.offline = true;
        }
        runtime.status.refresh_error = Some(error.message.clone());
        runtime.status.from_cache = runtime.catalog.is_some();
        Err(error)
    }

    /// 下载指定市场版本到隔离临时文件并复核目录摘要，之后交给 P11 预检。
    ///
    /// 下载与预检都在调用方后台线程执行；取消、摘要/大小不符或预检失败都会删除临时包，
    /// 成功时登记 preflight_id 供确认后清理。绝不使用目录之外的 URL 或摘要。
    pub fn prepare_market_install(
        &self,
        plugin_id: &str,
        version: &str,
        cancel: &CancelToken,
        on_progress: &mut dyn FnMut(f32, &str),
    ) -> Result<PreparedInstall, CenterError> {
        if cancel.is_cancelled() {
            return Err(CenterError::cancelled());
        }
        let snapshot = self.current_catalog().ok_or_else(|| {
            CenterError::new(
                "market-unavailable",
                "尚未取得已签名的有效目录，无法从市场安装；可重试刷新或本地导入",
            )
        })?;
        let (_plugin, catalog_version) = snapshot
            .find_version(plugin_id, version)
            .ok_or_else(|| CenterError::new("catalog-missing", "可信目录中没有所选插件版本"))?;
        if catalog_version.yanked == Some(true) {
            return Err(CenterError::new(
                "version-yanked",
                "该版本已在可信目录中撤回，不能新装或更新",
            ));
        }
        let expected_sha = catalog_version.download.sha256.as_str().to_owned();
        let expected_size = u64::from(catalog_version.download.size);
        let url = catalog_version.download.url.as_str().to_owned();
        let max_bytes = expected_size;
        let file_name = format!(
            "{}-{}-{}-{}.runba",
            sanitize_file_component(plugin_id),
            sanitize_file_component(version),
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::SeqCst)
        );
        let temp_path = self.inner.downloads_dir.join(file_name);
        let mut file = fs::File::create(&temp_path).map_err(|error| {
            CenterError::new(
                "download-io",
                format!(
                    "无法创建临时下载文件：{}",
                    crate::market::sanitize_line(&error.to_string())
                ),
            )
        })?;
        let mut hasher = Sha256::new();
        let mut received = 0u64;
        on_progress(2.0, "正在下载插件包");
        let mut write_failure: Option<String> = None;
        let result = self.inner.market.transport.fetch(
            FetchOptions {
                url: &url,
                max_bytes,
                cancel,
                on_progress: &mut |bytes, total| {
                    let denominator = total
                        .filter(|total| *total > 0)
                        .unwrap_or(expected_size.max(1));
                    let ratio = (bytes as f32 / denominator as f32).clamp(0.0, 1.0);
                    on_progress(5.0 + ratio * 60.0, "正在下载插件包");
                },
            },
            &mut |chunk| {
                if let Err(error) = file.write_all(chunk) {
                    let message = format!(
                        "写入临时包失败：{}",
                        crate::market::sanitize_line(&error.to_string())
                    );
                    write_failure = Some(message.clone());
                    return Err(FetchError::new(FetchErrorKind::Network, message));
                }
                hasher.update(chunk);
                received = received.saturating_add(chunk.len() as u64);
                Ok(())
            },
        );
        if let Err(error) = result {
            let _ = file.flush();
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return Err(match write_failure {
                Some(message) => CenterError::new("download-io", message),
                None => CenterError::from_fetch(error),
            });
        }
        if let Err(error) = file.flush() {
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return Err(CenterError::new(
                "download-io",
                format!(
                    "刷新临时包失败：{}",
                    crate::market::sanitize_line(&error.to_string())
                ),
            ));
        }
        drop(file);
        if cancel.is_cancelled() {
            let _ = fs::remove_file(&temp_path);
            return Err(CenterError::cancelled());
        }
        let actual_sha: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if received != expected_size || actual_sha != expected_sha {
            let _ = fs::remove_file(&temp_path);
            return Err(CenterError::new(
                "package-digest-mismatch",
                format!(
                    "下载复核失败：大小 {} / 期望 {}，SHA-256 与可信目录不一致；已删除临时包",
                    received, expected_size
                ),
            ));
        }
        on_progress(70.0, "下载摘要复核通过，正在预检插件包");
        let source = if self.inner.market.is_isolated_snapshot() {
            PackageSource::market_test(&temp_path, snapshot)
        } else {
            PackageSource::market(&temp_path, snapshot)
        };
        let mut report = match self.inner.manager.preflight(source) {
            Ok(report) => report,
            Err(error) => {
                let _ = fs::remove_file(&temp_path);
                let mut mapped = CenterError::from_manager(error);
                mapped.retryable = true;
                return Err(mapped);
            }
        };
        self.mark_test_source_report(&mut report);
        if cancel.is_cancelled() {
            let preflight_id = report.preflight_id.clone();
            let _ = fs::remove_file(&temp_path);
            self.discard_preflight(&preflight_id);
            return Err(CenterError::cancelled());
        }
        let mode = if report.existing.is_some() {
            InstallMode::Update
        } else {
            InstallMode::Install
        };
        self.inner
            .pending_files
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(report.preflight_id.clone(), temp_path.clone());
        on_progress(92.0, "预检完成，等待确认");
        Ok(PreparedInstall {
            report,
            mode,
            local: false,
            temp_package: Some(temp_path),
        })
    }

    /// 本地文件导入：只走 P11 本地来源预检，明确标记本地来源并拒绝静默接管官方 ID。
    pub fn prepare_local_import(
        &self,
        path: &Path,
        cancel: &CancelToken,
        on_progress: &mut dyn FnMut(f32, &str),
    ) -> Result<PreparedInstall, CenterError> {
        if cancel.is_cancelled() {
            return Err(CenterError::cancelled());
        }
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase);
        if extension.as_deref() != Some("runba") {
            return Err(CenterError::new(
                "invalid-package",
                "请选择 .runba 插件包文件",
            ));
        }
        if !path.is_file() {
            return Err(CenterError::new(
                "invalid-package",
                "所选插件包文件不存在或不是普通文件",
            ));
        }
        on_progress(20.0, "正在预检本地插件包");
        let report = match self.inner.manager.preflight(PackageSource::local(path)) {
            Ok(report) => report,
            Err(error) => return Err(CenterError::from_manager(error)),
        };
        if cancel.is_cancelled() {
            self.discard_preflight(&report.preflight_id);
            return Err(CenterError::cancelled());
        }
        let mode = if report.existing.is_some() {
            InstallMode::Update
        } else {
            InstallMode::Install
        };
        on_progress(90.0, "本地包预检完成，等待确认");
        Ok(PreparedInstall {
            report,
            mode,
            local: true,
            temp_package: None,
        })
    }

    /// 确认 P11 安装事务；取消令牌只在切换活动版本前生效，切换后由健康确认/回滚决定。
    pub fn confirm_preflight(
        &self,
        preflight_id: &str,
        approval: &InstallApproval,
        cancel: &CancelToken,
        on_progress: &mut dyn FnMut(f32, &str),
    ) -> Result<ConfirmOutcome, CenterError> {
        on_progress(15.0, "正在复核包摘要与来源绑定");
        let temp_path = self
            .inner
            .pending_files
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(preflight_id);
        let result = self
            .inner
            .manager
            .confirm_install_cancellable(preflight_id, approval, cancel);
        if let Some(temp_path) = temp_path {
            let _ = fs::remove_file(temp_path);
        }
        match result {
            Ok(mut receipt) => {
                if self.inner.market.is_isolated_snapshot()
                    && matches!(
                        receipt.source.kind,
                        SourceKind::Market | SourceKind::MarketTest
                    )
                {
                    receipt.source.official = false;
                }
                on_progress(92.0, "版本已切换并通过健康检查");
                let snapshot = self.installed_snapshot();
                let mode = if receipt.previous_version.is_some() {
                    InstallMode::Update
                } else {
                    InstallMode::Install
                };
                on_progress(100.0, "安装完成");
                Ok(ConfirmOutcome {
                    receipt,
                    mode,
                    installed: snapshot.installed,
                    retained: snapshot.retained,
                })
            }
            Err(error) => Err(CenterError::from_manager(error)),
        }
    }

    /// 取消待确认预检并清理临时包；用已取消令牌让 P11 移除待确认记录而不写注册表。
    pub fn discard_preflight(&self, preflight_id: &str) {
        if let Some(path) = self
            .inner
            .pending_files
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(preflight_id)
        {
            let _ = fs::remove_file(path);
        }
        let cancelled = CancelToken::new();
        cancelled.cancel();
        let _ = self.inner.manager.confirm_install_cancellable(
            preflight_id,
            &InstallApproval {
                approved_permissions: Vec::new(),
            },
            &cancelled,
        );
    }

    /// 禁用插件：加载失败/禁用状态变化后重新读取权威列表。
    pub fn disable_plugin(&self, plugin_id: &str) -> Result<ManagementOutcome, CenterError> {
        self.inner
            .manager
            .disable_plugin(plugin_id)
            .map_err(CenterError::from_manager)?;
        Ok(self.management_outcome(None))
    }

    /// 启用插件：只处理 Disabled，Failed 需先修复或重装。
    pub fn enable_plugin(&self, plugin_id: &str) -> Result<ManagementOutcome, CenterError> {
        self.inner
            .manager
            .enable_plugin(plugin_id)
            .map_err(CenterError::from_manager)?;
        Ok(self.management_outcome(None))
    }

    /// 修复 Failed 插件：重新执行静态与运行时健康检查，失败保留失败状态供重试。
    pub fn repair_plugin(&self, plugin_id: &str) -> Result<ManagementOutcome, CenterError> {
        self.inner
            .manager
            .repair_plugin(plugin_id)
            .map_err(CenterError::from_manager)?;
        Ok(self.management_outcome(None))
    }

    /// 卸载插件：默认保留独立数据目录，返回回执供界面说明是否保留数据。
    pub fn uninstall_plugin(&self, plugin_id: &str) -> Result<ManagementOutcome, CenterError> {
        let report = self
            .inner
            .manager
            .uninstall_plugin(plugin_id)
            .map_err(CenterError::from_manager)?;
        Ok(self.management_outcome(Some(report)))
    }

    /// 清除插件独立数据目录；Active 插件由 P11 拒绝，界面需先禁用或卸载。
    pub fn clear_plugin_data(&self, plugin_id: &str) -> Result<ManagementOutcome, CenterError> {
        self.inner
            .manager
            .clear_plugin_data(plugin_id)
            .map_err(CenterError::from_manager)?;
        Ok(self.management_outcome(None))
    }

    /// 授权运行时权限；供桌面端在插件首次使用时复用同一后台边界。
    pub fn grant_permission(
        &self,
        plugin_id: &str,
        permission: &str,
    ) -> Result<ManagementOutcome, CenterError> {
        self.inner
            .manager
            .grant_permission(plugin_id, permission)
            .map_err(CenterError::from_manager)?;
        Ok(self.management_outcome(None))
    }

    /// 撤销权限：先持久化撤销并递增代次，再通知运行时停止旧实例。
    pub fn revoke_permission(
        &self,
        plugin_id: &str,
        permission: &str,
    ) -> Result<ManagementOutcome, CenterError> {
        self.inner
            .manager
            .revoke_permission(plugin_id, permission)
            .map_err(CenterError::from_manager)?;
        Ok(self.management_outcome(None))
    }

    /// 组装管理动作后的权威快照；所有成功动作都回读 P11 列表而不在 UI 侧猜状态。
    fn management_outcome(&self, uninstall: Option<UninstallReport>) -> ManagementOutcome {
        let snapshot = self.installed_snapshot();
        ManagementOutcome {
            installed: snapshot.installed,
            retained: snapshot.retained,
            uninstall,
        }
    }
}

/// 后台读取的已安装列表快照。
#[derive(Clone, Debug, Default)]
pub struct InstalledSnapshot {
    pub installed: Vec<PluginDetails>,
    pub retained: Vec<RetainedDataInfo>,
}

/// 清除缓存下载目录里的全部普通文件；不删除子目录或缓存目录外的任何路径。
fn cleanup_dir_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            let _ = fs::remove_file(path);
        }
    }
}

/// 把插件 ID/版本转成安全的临时文件名片段，避免路径分隔符进入缓存目录。
fn sanitize_file_component(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// 缓存代数目录名；每代三件完整写入后再由根 `state.json` 原子提交指向。
const CACHE_GENERATIONS_DIR: &str = "generations";

/// 把 IO 故障转成稳定 cache-io 错误，保留单行原因避免诊断被系统换行撑开。
fn cache_io_error(action: &str, error: &std::io::Error) -> CenterError {
    CenterError::new(
        "cache-io",
        format!(
            "{action}：{}",
            crate::market::sanitize_line(&error.to_string())
        ),
    )
}

/// 判断缓存代数目录名是否为单个安全组件，防止损坏状态指针导致路径穿越。
fn is_safe_generation_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && !name.contains("..")
}

/// 序列化缓存状态为 UTF-8 JSON 字节，供代内状态与原子提交指针共用。
fn serialize_cache_state(state: &CachedMarketState) -> Result<Vec<u8>, CenterError> {
    serde_json::to_vec_pretty(state).map_err(|error| {
        CenterError::new(
            "cache-io",
            format!(
                "无法序列化目录状态：{}",
                crate::market::sanitize_line(&error.to_string())
            ),
        )
    })
}

/// 在新代数目录内写入并同步单个完整文件；目录唯一且尚未被指针引用，无需覆盖旧文件。
fn write_generation_file(path: &Path, bytes: &[u8]) -> Result<(), CenterError> {
    let mut file =
        fs::File::create(path).map_err(|error| cache_io_error("创建缓存代文件失败", &error))?;
    file.write_all(bytes)
        .map_err(|error| cache_io_error("写入缓存代文件失败", &error))?;
    file.sync_all()
        .map_err(|error| cache_io_error("同步缓存代文件失败", &error))?;
    Ok(())
}

/// 生成唯一缓存代数名，包含序号、摘要前缀、进程与自增序号便于诊断且保证文件安全。
fn next_generation_name(sequence: u64, digest_hex: &str) -> String {
    let digest_prefix: String = digest_hex.chars().take(12).collect();
    format!(
        "seq-{sequence}-{digest_prefix}-{}-{}",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::SeqCst)
    )
}

/// 先把目录、签名与状态完整写入独立代数目录并同步，失败时清理半成品目录。
fn write_cache_generation(
    cache_dir: &Path,
    catalog_bytes: &[u8],
    signature_text: &str,
    state: &CachedMarketState,
) -> Result<(String, CachedMarketState, Vec<u8>), CenterError> {
    let generations_dir = cache_dir.join(CACHE_GENERATIONS_DIR);
    fs::create_dir_all(&generations_dir)
        .map_err(|error| cache_io_error("创建缓存代目录失败", &error))?;
    let generation = next_generation_name(state.last_sequence, &state.last_digest);
    let generation_dir = generations_dir.join(&generation);
    fs::create_dir(&generation_dir).map_err(|error| cache_io_error("创建缓存代失败", &error))?;
    let mut generation_state = state.clone();
    generation_state.cache_generation = Some(generation.clone());
    let write_result = (|| -> Result<Vec<u8>, CenterError> {
        let state_bytes = serialize_cache_state(&generation_state)?;
        write_generation_file(&generation_dir.join("catalog.json"), catalog_bytes)?;
        write_generation_file(
            &generation_dir.join("catalog.json.minisig"),
            signature_text.as_bytes(),
        )?;
        write_generation_file(&generation_dir.join("state.json"), &state_bytes)?;
        Ok(state_bytes)
    })();
    match write_result {
        Ok(state_bytes) => Ok((generation, generation_state, state_bytes)),
        Err(error) => {
            let _ = fs::remove_dir_all(&generation_dir);
            Err(error)
        }
    }
}

/// 从根状态文件读取当前已提交代数名；仅作为备份/清理提示，损坏时返回 None 不主动报错。
fn read_committed_generation(cache_dir: &Path) -> Option<String> {
    let bytes = read_bounded(&cache_dir.join("state.json"), MAX_STATE_BYTES as u64).ok()?;
    let persisted: CachedMarketState = serde_json::from_slice(&bytes).ok()?;
    persisted
        .cache_generation
        .filter(|name| is_safe_generation_name(name))
}

/// 根目录镜像旧三件的可恢复备份，用于任一镜像覆盖/指针写入失败时回滚根文件。
struct MirrorBackup {
    catalog: Option<Vec<u8>>,
    signature: Option<Vec<u8>>,
}

/// 在任何根镜像替换前读取旧目录与签名（优先上一代目录，回退旧根文件）。
fn capture_mirror_backup(cache_dir: &Path, previous_generation: Option<&str>) -> MirrorBackup {
    if let Some(generation) = previous_generation.filter(|name| is_safe_generation_name(name)) {
        let generation_dir = cache_dir.join(CACHE_GENERATIONS_DIR).join(generation);
        let catalog = read_bounded(
            &generation_dir.join("catalog.json"),
            MAX_CATALOG_BYTES as u64,
        )
        .ok();
        let signature = read_bounded(
            &generation_dir.join("catalog.json.minisig"),
            MAX_SIGNATURE_FILE_BYTES as u64,
        )
        .ok();
        if catalog.is_some() || signature.is_some() {
            return MirrorBackup { catalog, signature };
        }
    }
    MirrorBackup {
        catalog: read_bounded(&cache_dir.join("catalog.json"), MAX_CATALOG_BYTES as u64).ok(),
        signature: read_bounded(
            &cache_dir.join("catalog.json.minisig"),
            MAX_SIGNATURE_FILE_BYTES as u64,
        )
        .ok(),
    }
}

/// 尽力恢复旧根镜像；恢复失败不覆盖原始持久化错误，旧代数与状态指针仍是权威回退依据。
fn restore_mirror_backup(cache_dir: &Path, backup: &MirrorBackup) {
    if let Some(catalog) = &backup.catalog {
        let _ = write_atomic(&cache_dir.join("catalog.json"), catalog);
    }
    if let Some(signature) = &backup.signature {
        let _ = write_atomic(&cache_dir.join("catalog.json.minisig"), signature);
    }
}

/// 清理不再需要的历史代数，只保留刚提交代与上一代以便损坏时回退。
fn prune_old_generations(cache_dir: &Path, current: &str, previous: Option<&str>) {
    let generations_dir = cache_dir.join(CACHE_GENERATIONS_DIR);
    let Ok(entries) = fs::read_dir(&generations_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_safe_generation_name(&name) || name == current || previous == Some(name.as_str()) {
            continue;
        }
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// 一代缓存加载结果：保留原始字节、签名与已验证快照，供运行时状态回填。
struct LoadedCacheGeneration {
    generation: Option<String>,
    metadata: CachedMarketState,
    saved_state: CatalogState,
    accepted: runba_plugin_manager::CatalogAcceptance,
    catalog_bytes: Vec<u8>,
    signature_text: String,
}

/// 读取并验证单个版本化缓存代；要求目录、签名、状态与可选提交指针逐项一致。
fn load_cache_generation(
    keyring: &runba_market_signature::KeyRing,
    generation_dir: &Path,
    generation: Option<&str>,
    expected: Option<(u64, &str)>,
) -> Result<LoadedCacheGeneration, CenterError> {
    let state_bytes = read_bounded(&generation_dir.join("state.json"), MAX_STATE_BYTES as u64)?;
    let metadata: CachedMarketState = serde_json::from_slice(&state_bytes)
        .map_err(|_| CenterError::new("cache-io", "缓存代状态不是合法 JSON"))?;
    if metadata.schema_version != CACHE_SCHEMA_VERSION {
        return Err(CenterError::new("cache-io", "缓存代状态版本不受支持"));
    }
    let saved_state = CatalogState::from_hex(metadata.last_sequence, &metadata.last_digest)
        .map_err(|error| CenterError::new("cache-io", error.message()))?;
    if let Some((expected_sequence, expected_digest)) = expected
        && (metadata.last_sequence != expected_sequence || metadata.last_digest != expected_digest)
    {
        return Err(CenterError::new("cache-io", "缓存代状态与已提交指针不一致"));
    }
    let catalog_bytes = read_bounded(
        &generation_dir.join("catalog.json"),
        MAX_CATALOG_BYTES as u64,
    )?;
    let signature_bytes = read_bounded(
        &generation_dir.join("catalog.json.minisig"),
        MAX_SIGNATURE_FILE_BYTES as u64,
    )?;
    let signature_text = String::from_utf8(signature_bytes)
        .map_err(|_| CenterError::new("cache-io", "缓存代签名不是合法 UTF-8"))?;
    let accepted =
        verify_catalog_snapshot(&catalog_bytes, &signature_text, keyring, Some(&saved_state))
            .map_err(|error| CenterError::new("cache-io", error.message()))?;
    if accepted.snapshot.sequence() != saved_state.last_sequence()
        || accepted.snapshot.digest_hex() != saved_state.last_digest_hex()
    {
        return Err(CenterError::new(
            "cache-io",
            "缓存代目录序号或摘要与其状态不一致",
        ));
    }
    Ok(LoadedCacheGeneration {
        generation: generation.map(str::to_owned),
        metadata,
        saved_state,
        accepted,
        catalog_bytes,
        signature_text,
    })
}

/// 在提交指针所指代数不可用时，从历史代数中选择序号不超最后提交状态的最新有效一代。
fn find_fallback_generation(
    keyring: &runba_market_signature::KeyRing,
    cache_dir: &Path,
    skip_generation: &str,
    committed_state: &CatalogState,
) -> Option<LoadedCacheGeneration> {
    let generations_dir = cache_dir.join(CACHE_GENERATIONS_DIR);
    let entries = fs::read_dir(&generations_dir).ok()?;
    let mut best: Option<LoadedCacheGeneration> = None;
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_safe_generation_name(&name) || name == skip_generation {
            continue;
        }
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let Ok(candidate) = load_cache_generation(keyring, &entry.path(), Some(&name), None) else {
            continue;
        };
        if candidate.saved_state.last_sequence() > committed_state.last_sequence() {
            continue;
        }
        if candidate.saved_state.last_sequence() == committed_state.last_sequence()
            && candidate.saved_state.last_digest_hex() != committed_state.last_digest_hex()
        {
            continue;
        }
        let replace = best.as_ref().is_none_or(|current| {
            candidate.saved_state.last_sequence() > current.saved_state.last_sequence()
                || (candidate.saved_state.last_sequence() == current.saved_state.last_sequence()
                    && candidate.metadata.fetched_at_unix_ms > current.metadata.fetched_at_unix_ms)
        });
        if replace {
            best = Some(candidate);
        }
    }
    best
}

/// 把已验证的缓存内容回填到运行时；warning 只在从旧代恢复时显示，不覆盖最后提交序号状态。
fn apply_loaded_cache(
    runtime: &mut MarketRuntime,
    metadata: &CachedMarketState,
    loaded: LoadedCacheGeneration,
    committed_state: CatalogState,
    warning: Option<String>,
) {
    runtime.status.configured = true;
    runtime.status.sequence = Some(loaded.accepted.snapshot.sequence());
    runtime.status.digest_hex = Some(loaded.accepted.snapshot.digest_hex().to_owned());
    runtime.status.key_id_hex = Some(loaded.accepted.snapshot.key_id_hex().to_owned());
    runtime.status.fetched_at_unix_ms = Some(metadata.fetched_at_unix_ms);
    runtime.status.from_cache = true;
    runtime.status.offline = false;
    runtime.status.cache_error = warning;
    runtime.generation = loaded.generation;
    runtime.catalog = Some(loaded.accepted.snapshot);
    runtime.state = Some(committed_state);
    runtime.bytes = Some(loaded.catalog_bytes);
    runtime.signature = Some(loaded.signature_text);
    runtime.cache_recovery_blocked = false;
    let _ = loaded.saved_state;
}

/// 根状态文件损坏或缺失时，从可验签缓存代与根镜像恢复最后有效目录和防回滚下限。
///
/// 只在签名与 P03 契约校验通过后采信候选；同序号出现不同目录摘要视为冲突并失败关闭，
/// 找不到任何可验签数据时置 `cache_recovery_blocked`，绝不让后续刷新退化成首次安装。
fn recover_cache_without_state(
    keyring: &runba_market_signature::KeyRing,
    cache_dir: &Path,
    root_catalog: &Path,
    root_signature: &Path,
    runtime: &mut MarketRuntime,
    reason: &str,
) {
    let mut best: Option<LoadedCacheGeneration> = None;
    let mut conflict_sequence: Option<u64> = None;
    let mut consider = |candidate: LoadedCacheGeneration| {
        let sequence = candidate.saved_state.last_sequence();
        let digest = candidate.saved_state.last_digest_hex();
        match &best {
            None => {
                best = Some(candidate);
                conflict_sequence = None;
            }
            Some(current) => {
                let current_sequence = current.saved_state.last_sequence();
                if sequence > current_sequence {
                    best = Some(candidate);
                    conflict_sequence = None;
                } else if sequence == current_sequence {
                    if digest != current.saved_state.last_digest_hex() {
                        conflict_sequence = Some(sequence);
                    } else if current.generation.is_none() && candidate.generation.is_some() {
                        best = Some(candidate);
                    }
                }
            }
        }
    };

    let generations_dir = cache_dir.join(CACHE_GENERATIONS_DIR);
    if let Ok(entries) = fs::read_dir(&generations_dir) {
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !is_safe_generation_name(&name)
                || !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
            {
                continue;
            }
            if let Ok(candidate) = load_cache_generation(keyring, &entry.path(), Some(&name), None)
            {
                consider(candidate);
            }
        }
    }
    let root_candidate = (|| -> Option<LoadedCacheGeneration> {
        let catalog_bytes = read_bounded(root_catalog, MAX_CATALOG_BYTES as u64).ok()?;
        let signature_bytes = read_bounded(root_signature, MAX_SIGNATURE_FILE_BYTES as u64).ok()?;
        let signature_text = String::from_utf8(signature_bytes).ok()?;
        let accepted =
            verify_catalog_snapshot(&catalog_bytes, &signature_text, keyring, None).ok()?;
        let fetched_at_unix_ms = fs::metadata(root_catalog)
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0);
        let metadata = CachedMarketState {
            schema_version: CACHE_SCHEMA_VERSION,
            last_sequence: accepted.snapshot.sequence(),
            last_digest: accepted.snapshot.digest_hex().to_owned(),
            fetched_at_unix_ms,
            source_host: None,
            key_id_hex: Some(accepted.snapshot.key_id_hex().to_owned()),
            cache_generation: None,
        };
        Some(LoadedCacheGeneration {
            generation: None,
            metadata,
            saved_state: accepted.next_state,
            accepted,
            catalog_bytes,
            signature_text,
        })
    })();
    if let Some(candidate) = root_candidate {
        consider(candidate);
    }

    if let Some(sequence) = conflict_sequence {
        runtime.cache_recovery_blocked = true;
        runtime.status.cache_error = Some(format!(
            "本地目录状态缓存{reason}，且序号 {sequence} 存在冲突的可验签缓存，无法建立唯一防回滚下限；已保留原件并拒绝刷新"
        ));
        return;
    }
    match best {
        Some(candidate) => {
            let committed_state = candidate.saved_state;
            let metadata = candidate.metadata.clone();
            let sequence = candidate.accepted.snapshot.sequence();
            let warning = format!(
                "本地目录状态缓存{reason}，已从可验签缓存恢复防回滚下限（序号 {sequence}）并保留最后有效目录"
            );
            apply_loaded_cache(
                runtime,
                &metadata,
                candidate,
                committed_state,
                Some(warning),
            );
        }
        None => {
            runtime.cache_recovery_blocked = true;
            runtime.status.cache_error = Some(format!(
                "本地目录状态缓存{reason}，且未找到可验签缓存，无法建立防回滚下限；已保留原件并拒绝按首次安装刷新"
            ));
        }
    }
}

/// 加载磁盘上最后有效缓存；优先读取原子指针所指完整缓存代，损坏时回退上一代并保留旧原件。
///
/// 旧版无 `cacheGeneration` 的根三件缓存仍按兼容路径读取。根 `state.json` 是唯一原子提交
/// 指针：先完整写入新代目录再替换根镜像，最后原子替换状态文件；任一阶段失败都会保留
/// 旧指针与旧代，重启时不会因多文件覆盖不一致丢弃最后有效目录。
fn load_cache(market: &MarketConfig, runtime: &mut MarketRuntime) {
    if !market.is_configured() {
        return;
    }
    let keyring = match market.keyring.as_ref() {
        Some(keyring) => keyring,
        None => return,
    };
    let catalog_path = market.cache_dir.join("catalog.json");
    let signature_path = market.cache_dir.join("catalog.json.minisig");
    let state_path = market.cache_dir.join("state.json");
    let generations_dir = market.cache_dir.join(CACHE_GENERATIONS_DIR);
    if !catalog_path.exists()
        && !signature_path.exists()
        && !state_path.exists()
        && !generations_dir.exists()
    {
        return;
    }
    let state_bytes = match read_bounded(&state_path, MAX_STATE_BYTES as u64) {
        Ok(state) => state,
        Err(_) => {
            recover_cache_without_state(
                keyring,
                &market.cache_dir,
                &catalog_path,
                &signature_path,
                runtime,
                "缺失或无法读取",
            );
            return;
        }
    };
    let persisted: CachedMarketState = match serde_json::from_slice(&state_bytes) {
        Ok(state) => state,
        Err(_) => {
            recover_cache_without_state(
                keyring,
                &market.cache_dir,
                &catalog_path,
                &signature_path,
                runtime,
                "损坏",
            );
            return;
        }
    };
    if persisted.schema_version != CACHE_SCHEMA_VERSION {
        recover_cache_without_state(
            keyring,
            &market.cache_dir,
            &catalog_path,
            &signature_path,
            runtime,
            "版本不受支持",
        );
        return;
    }
    let saved_state = match CatalogState::from_hex(persisted.last_sequence, &persisted.last_digest)
    {
        Ok(state) => state,
        Err(_) => {
            recover_cache_without_state(
                keyring,
                &market.cache_dir,
                &catalog_path,
                &signature_path,
                runtime,
                "序号或摘要损坏",
            );
            return;
        }
    };

    if let Some(generation) = persisted.cache_generation.as_deref() {
        if !is_safe_generation_name(generation) {
            recover_cache_without_state(
                keyring,
                &market.cache_dir,
                &catalog_path,
                &signature_path,
                runtime,
                "版本指针非法",
            );
            return;
        }
        let generation_dir = generations_dir.join(generation);
        match load_cache_generation(
            keyring,
            &generation_dir,
            Some(generation),
            Some((persisted.last_sequence, persisted.last_digest.as_str())),
        ) {
            Ok(loaded) => {
                apply_loaded_cache(runtime, &persisted, loaded, saved_state, None);
                return;
            }
            Err(primary_error) => {
                if let Some(fallback) =
                    find_fallback_generation(keyring, &market.cache_dir, generation, &saved_state)
                {
                    let warning = format!(
                        "最新缓存代不可用，已恢复上一代有效缓存（序号 {}）：{}",
                        fallback.accepted.snapshot.sequence(),
                        primary_error.message
                    );
                    let metadata = fallback.metadata.clone();
                    apply_loaded_cache(runtime, &metadata, fallback, saved_state, Some(warning));
                    return;
                }
                // 代数目录缺失时，若根镜像恰好仍是已提交段完整且匹配的组合，也作为恢复候选。
                if let Ok(catalog_bytes) = read_bounded(&catalog_path, MAX_CATALOG_BYTES as u64)
                    && let Ok(signature_bytes) =
                        read_bounded(&signature_path, MAX_SIGNATURE_FILE_BYTES as u64)
                    && let Ok(signature_text) = String::from_utf8(signature_bytes)
                    && let Ok(accepted) = verify_catalog_snapshot(
                        &catalog_bytes,
                        &signature_text,
                        keyring,
                        Some(&saved_state),
                    )
                    && accepted.snapshot.sequence() == saved_state.last_sequence()
                    && accepted.snapshot.digest_hex() == saved_state.last_digest_hex()
                {
                    let warning = format!(
                        "最新缓存代不可用，已从完整根缓存镜像恢复：{}",
                        primary_error.message
                    );
                    apply_loaded_cache(
                        runtime,
                        &persisted,
                        LoadedCacheGeneration {
                            generation: None,
                            metadata: persisted.clone(),
                            saved_state,
                            accepted,
                            catalog_bytes,
                            signature_text,
                        },
                        saved_state,
                        Some(warning),
                    );
                    return;
                }
                runtime.state = Some(saved_state);
                runtime.status.cache_error = Some(format!(
                    "本地目录缓存未通过验签或序号检查：{}；已保留最后已知序号 {} 作为防回滚下限",
                    primary_error.message,
                    saved_state.last_sequence()
                ));
                return;
            }
        }
    }

    // 旧版缓存没有版本指针：保持原有根三件兼容读取与失败提示。
    let read_catalog = read_bounded(&catalog_path, MAX_CATALOG_BYTES as u64);
    let read_signature = read_bounded(&signature_path, MAX_SIGNATURE_FILE_BYTES as u64);
    let (catalog_bytes, signature_bytes) = match (read_catalog, read_signature) {
        (Ok(catalog), Ok(signature)) => (catalog, signature),
        _ => {
            runtime.state = Some(saved_state);
            runtime.status.cache_error = Some(format!(
                "本地目录缓存不完整，已忽略并保留原件；已保留最后已知序号 {} 作为防回滚下限",
                saved_state.last_sequence()
            ));
            return;
        }
    };
    let signature_text = match String::from_utf8(signature_bytes) {
        Ok(text) => text,
        Err(_) => {
            runtime.state = Some(saved_state);
            runtime.status.cache_error = Some(format!(
                "本地目录签名缓存不是合法 UTF-8，已忽略；已保留最后已知序号 {} 作为防回滚下限",
                saved_state.last_sequence()
            ));
            return;
        }
    };
    match verify_catalog_snapshot(&catalog_bytes, &signature_text, keyring, Some(&saved_state)) {
        Ok(accepted)
            if accepted.snapshot.sequence() == saved_state.last_sequence()
                && accepted.snapshot.digest_hex() == saved_state.last_digest_hex() =>
        {
            apply_loaded_cache(
                runtime,
                &persisted,
                LoadedCacheGeneration {
                    generation: None,
                    metadata: persisted.clone(),
                    saved_state,
                    accepted,
                    catalog_bytes,
                    signature_text,
                },
                saved_state,
                None,
            );
        }
        Ok(_) => {
            runtime.state = Some(saved_state);
            runtime.status.cache_error = Some(format!(
                "本地目录缓存未通过验签或序号检查：缓存目录序号或摘要与其状态不一致；已保留最后已知序号 {} 作为防回滚下限",
                saved_state.last_sequence()
            ));
        }
        Err(error) => {
            runtime.state = Some(saved_state);
            runtime.status.cache_error = Some(format!(
                "本地目录缓存未通过验签或序号检查：{}；已保留最后已知序号 {} 作为防回滚下限",
                error.message(),
                saved_state.last_sequence()
            ));
        }
    }
}

/// 有界读取小文件，超过上限直接拒绝，避免损坏缓存占用无界内存。
fn read_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, CenterError> {
    let metadata = fs::metadata(path).map_err(|error| {
        CenterError::new(
            "cache-io",
            format!(
                "无法读取缓存文件：{}",
                crate::market::sanitize_line(&error.to_string())
            ),
        )
    })?;
    if metadata.len() > max_bytes {
        return Err(CenterError::new("cache-io", "缓存文件超过大小上限"));
    }
    fs::read(path).map_err(|error| {
        CenterError::new(
            "cache-io",
            format!(
                "无法读取缓存文件：{}",
                crate::market::sanitize_line(&error.to_string())
            ),
        )
    })
}

/// 把旧版无代数指针的根三件缓存先迁移成完整缓存代并原子提交指针。
///
/// 迁移必须发生在覆盖任何根镜像之前：进程即使在新快照写入根目录途中被强杀，旧
/// `state.json`（此时已带旧代指针）仍能定位完整旧代，不会因新目录配旧状态丢失离线目录。
fn bootstrap_legacy_cache_generation(cache_dir: &Path) -> Result<Option<String>, CenterError> {
    let state_path = cache_dir.join("state.json");
    let Ok(state_bytes) = read_bounded(&state_path, MAX_STATE_BYTES as u64) else {
        return Ok(None);
    };
    let Ok(persisted) = serde_json::from_slice::<CachedMarketState>(&state_bytes) else {
        return Ok(None);
    };
    if persisted.schema_version != CACHE_SCHEMA_VERSION || persisted.cache_generation.is_some() {
        return Ok(None);
    }
    if CatalogState::from_hex(persisted.last_sequence, &persisted.last_digest).is_err() {
        return Ok(None);
    }
    let Ok(catalog) = read_bounded(&cache_dir.join("catalog.json"), MAX_CATALOG_BYTES as u64)
    else {
        return Ok(None);
    };
    let Ok(signature_bytes) = read_bounded(
        &cache_dir.join("catalog.json.minisig"),
        MAX_SIGNATURE_FILE_BYTES as u64,
    ) else {
        return Ok(None);
    };
    let Ok(signature_text) = String::from_utf8(signature_bytes) else {
        return Ok(None);
    };
    let (generation, _, pointer_bytes) =
        write_cache_generation(cache_dir, &catalog, &signature_text, &persisted)?;
    if let Err(error) = write_atomic(&state_path, &pointer_bytes) {
        let _ = fs::remove_dir_all(cache_dir.join(CACHE_GENERATIONS_DIR).join(&generation));
        return Err(error);
    }
    Ok(Some(generation))
}

/// 提交一代缓存：先写完整版本化目录，再替换根镜像，最后原子替换根状态指针。
///
/// 任一镜像或指针写入失败都会尽力恢复根旧镜像并删除未提交新代，旧指针与旧代保持不变；
/// 进程在任一 `rename` 间中断时，重启按旧指针加载旧代，仍保留最后有效目录。
/// 回退后修复时使用调用方记录的有效旧代做备份与修剪依据，避免把损坏的目标代当作上一代保留。
fn persist_cache(
    cache_dir: &Path,
    catalog_bytes: &[u8],
    signature_text: &str,
    state: &CachedMarketState,
    previous_valid_generation: Option<&str>,
) -> Result<String, CenterError> {
    fs::create_dir_all(cache_dir).map_err(|error| cache_io_error("创建缓存目录失败", &error))?;
    let mut previous_generation = previous_valid_generation
        .filter(|name| {
            is_safe_generation_name(name)
                && cache_dir.join(CACHE_GENERATIONS_DIR).join(name).is_dir()
        })
        .map(str::to_owned);
    if previous_generation.is_none() {
        let pointer = read_committed_generation(cache_dir)
            .filter(|name| cache_dir.join(CACHE_GENERATIONS_DIR).join(name).is_dir());
        previous_generation = match pointer {
            Some(name) => Some(name),
            None => bootstrap_legacy_cache_generation(cache_dir)?,
        };
    }
    let backup = capture_mirror_backup(cache_dir, previous_generation.as_deref());
    let (generation, _, state_bytes) =
        write_cache_generation(cache_dir, catalog_bytes, signature_text, state)?;
    let mirror_result = (|| -> Result<(), CenterError> {
        write_atomic(&cache_dir.join("catalog.json"), catalog_bytes)?;
        write_atomic(
            &cache_dir.join("catalog.json.minisig"),
            signature_text.as_bytes(),
        )?;
        write_atomic(&cache_dir.join("state.json"), &state_bytes)?;
        Ok(())
    })();
    if let Err(error) = mirror_result {
        restore_mirror_backup(cache_dir, &backup);
        let _ = fs::remove_dir_all(cache_dir.join(CACHE_GENERATIONS_DIR).join(&generation));
        return Err(error);
    }
    prune_old_generations(cache_dir, &generation, previous_generation.as_deref());
    Ok(generation)
}

/// 同目录临时文件 + sync + 改名，避免中途崩溃留下半个目录或半份签名。
fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), CenterError> {
    let parent = target
        .parent()
        .ok_or_else(|| CenterError::new("cache-io", "缓存目标缺少父目录"))?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| CenterError::new("cache-io", "缓存文件名无效"))?;
    let temp = parent.join(format!(
        "{file_name}.tmp-{}-{}",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::SeqCst)
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, target)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(CenterError::new(
            "cache-io",
            format!(
                "写入缓存失败：{}",
                crate::market::sanitize_line(&error.to_string())
            ),
        ));
    }
    Ok(())
}

/// 生成一段可读的安装失败恢复文案，包含回滚恢复版本（若有）。
pub fn failure_notice_text(error: &CenterError) -> String {
    match &error.restored_version {
        Some(version) => format!(
            "{}；已恢复旧版本 v{} 与对应插件数据，可重试更新或修复",
            error.message, version
        ),
        None => error.message.clone(),
    }
}

/// 构造测试/演示需要的插件状态摘要 JSON 文本，仅用于诊断报告而非正式数据。
pub fn state_diagnostic_json(
    plugin_id: &str,
    state: PluginState,
    version: &str,
    source_kind: &str,
) -> String {
    json!({
        "pluginId": plugin_id,
        "state": state.as_str(),
        "version": version,
        "sourceKind": source_kind,
    })
    .to_string()
}
