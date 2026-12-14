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
    UninstallReport, VerifiedCatalogSnapshot, verify_catalog_snapshot,
};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::market::{
    FetchError, FetchErrorKind, FetchOptions, MarketConfig, now_unix_ms, relative_time_text,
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
                source_url: market.source_host(),
                ..Default::default()
            },
            catalog: None,
            state: None,
            bytes: None,
            signature: None,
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
    pub fn installed_snapshot(&self) -> InstalledSnapshot {
        let installed = self
            .inner
            .manager
            .list_plugins()
            .into_iter()
            .filter_map(|summary| self.inner.manager.get_plugin(&summary.id).ok())
            .collect();
        let retained = self.inner.manager.list_retained_data().unwrap_or_default();
        InstalledSnapshot {
            installed,
            retained,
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
        if let Err(error) = persist_cache(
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
            },
        ) {
            return self.fail_refresh(error);
        }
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
        let source = PackageSource::market(&temp_path, snapshot);
        let report = match self.inner.manager.preflight(source) {
            Ok(report) => report,
            Err(error) => {
                let _ = fs::remove_file(&temp_path);
                let mut mapped = CenterError::from_manager(error);
                mapped.retryable = true;
                return Err(mapped);
            }
        };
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
            Ok(receipt) => {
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

/// 加载磁盘上最后有效缓存；先验签与单调性检查，失败只记录 cache_error，原件保留。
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
    if !catalog_path.exists() && !signature_path.exists() && !state_path.exists() {
        return;
    }
    let read_catalog = read_bounded(&catalog_path, MAX_CATALOG_BYTES as u64);
    let read_signature = read_bounded(&signature_path, MAX_SIGNATURE_FILE_BYTES as u64);
    let read_state = read_bounded(&state_path, MAX_STATE_BYTES as u64);
    let (catalog_bytes, signature_bytes, state_bytes) =
        match (read_catalog, read_signature, read_state) {
            (Ok(catalog), Ok(signature), Ok(state)) => (catalog, signature, state),
            _ => {
                runtime.status.cache_error =
                    Some("本地目录缓存不完整，已忽略并保留原件".to_owned());
                return;
            }
        };
    let signature_text = match String::from_utf8(signature_bytes) {
        Ok(text) => text,
        Err(_) => {
            runtime.status.cache_error = Some("本地目录签名缓存不是合法 UTF-8，已忽略".to_owned());
            return;
        }
    };
    let persisted: CachedMarketState = match serde_json::from_slice(&state_bytes) {
        Ok(state) => state,
        Err(_) => {
            runtime.status.cache_error = Some("本地目录状态缓存损坏，已忽略并保留原件".to_owned());
            return;
        }
    };
    if persisted.schema_version != CACHE_SCHEMA_VERSION {
        runtime.status.cache_error = Some(format!(
            "本地目录缓存版本 {} 不受支持，已保留原件",
            persisted.schema_version
        ));
        return;
    }
    let saved_state = match CatalogState::from_hex(persisted.last_sequence, &persisted.last_digest)
    {
        Ok(state) => state,
        Err(_) => {
            runtime.status.cache_error =
                Some("本地目录缓存序号或摘要损坏，已忽略并保留原件".to_owned());
            return;
        }
    };
    match verify_catalog_snapshot(&catalog_bytes, &signature_text, keyring, Some(&saved_state)) {
        Ok(accepted) => {
            runtime.status.configured = true;
            runtime.status.sequence = Some(accepted.snapshot.sequence());
            runtime.status.digest_hex = Some(accepted.snapshot.digest_hex().to_owned());
            runtime.status.key_id_hex = Some(accepted.snapshot.key_id_hex().to_owned());
            runtime.status.fetched_at_unix_ms = Some(persisted.fetched_at_unix_ms);
            runtime.status.from_cache = true;
            runtime.status.offline = false;
            runtime.status.cache_error = None;
            runtime.catalog = Some(accepted.snapshot);
            runtime.state = Some(accepted.next_state);
            runtime.bytes = Some(catalog_bytes);
            runtime.signature = Some(signature_text);
        }
        Err(error) => {
            runtime.status.cache_error = Some(format!(
                "本地目录缓存未通过验签或序号检查：{}",
                error.message()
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

/// 原子持久化目录字节、签名与最后有效状态；状态最后写入，保证回退依据优先。
fn persist_cache(
    cache_dir: &Path,
    catalog_bytes: &[u8],
    signature_text: &str,
    state: &CachedMarketState,
) -> Result<(), CenterError> {
    fs::create_dir_all(cache_dir).map_err(|error| {
        CenterError::new(
            "cache-io",
            format!(
                "无法创建缓存目录：{}",
                crate::market::sanitize_line(&error.to_string())
            ),
        )
    })?;
    write_atomic(&cache_dir.join("catalog.json"), catalog_bytes)?;
    write_atomic(
        &cache_dir.join("catalog.json.minisig"),
        signature_text.as_bytes(),
    )?;
    let state_bytes = serde_json::to_vec_pretty(state).map_err(|error| {
        CenterError::new(
            "cache-io",
            format!(
                "无法序列化目录状态：{}",
                crate::market::sanitize_line(&error.to_string())
            ),
        )
    })?;
    write_atomic(&cache_dir.join("state.json"), &state_bytes)?;
    Ok(())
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
