// @author kongweiguang

//! 插件管理器：预检、确认复核、安装事务、权限记录、启停与卸载。
//!
//! 设计约束：
//! - 所有外部 JSON 都经 P03 contracts 校验，市场目录与摘要来自经签名的快照；
//! - 预检与确认共用同一套 ZIP 扫描逻辑，确认时重新读取并核对摘要、来源、注册表指纹；
//! - 版本目录旁路安装，注册表以原子改名作为唯一活动指针，旧版本在健康确认前保留；
//! - 生命周期端口只在操作锁内调用，不持有状态读写锁，允许钩子只读查询管理器；
//! - 进程中断后的恢复只读事务日志与磁盘注册表，绝不把未确认版本当成成功。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use runba_application::CancelToken;
use runba_contracts::{
    Manifest, Permission, PermissionGrant, decode_manifest, domain_matches, format_stable_key,
    is_host_compatible, parse_semver, permission_policy,
};
use runba_infrastructure::StoragePaths;

use crate::error::{FailureInfo, ManagerError, ManagerErrorKind, sanitize_single_line};
use crate::files::{
    compute_tree_digest, copy_dir_recursive, io_error_path, is_link_or_reparse, join_package_path,
    new_token, now_unix_ms, read_file_bounded, remove_dir_if_exists, sha256_hex,
};
use crate::model::{
    AuthorizationSnapshot, DataClearReport, ExistingPluginSummary, InstallApproval, InstallReceipt,
    ManagerConfig, PackageDigest, PackageSource, PermissionDetail, PermissionDiff, PluginDetails,
    PluginLifecycle, PluginState, PluginSummary, PreflightReport, RecoveryReport,
    RegisteredCommand, RetainedDataInfo, RuntimeDescriptor, ShutdownFailure, ShutdownReport,
    SourceInfo, SourceKind, SourceRecord, StopReason, StoredAuthorization, UninstallReport,
    validate_plugin_id,
};
use crate::package::{PackageInspection, inspect_package_bytes, unpack_package_bytes};
use crate::registry::{
    InstallJournal, JournalPhase, PluginRecord, Registry, cleanup_txn_paths, clear_journal,
    data_dir, gc_unreferenced, load_registry, recover_pending, restore_data_backup, save_journal,
    save_registry, staging_root,
};

/// 待确认预检的容量上限；超出时淘汰最早的预检令牌，防止长时间运行累积无界内存。
const MAX_PENDING_PREFLIGHTS: usize = 64;

/// 预检令牌内部保存的注册表指纹，用于确认时检测目标插件是否在预检后被改动。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordFingerprint {
    version: String,
    install_dir: String,
    state: PluginState,
    package_sha256: String,
}

impl RecordFingerprint {
    /// 从已有插件记录提取指纹；只比较影响安装目标的字段，不因无关授权变化误判过期。
    fn from_record(record: &PluginRecord) -> Self {
        Self {
            version: record.version.clone(),
            install_dir: record.install_dir.clone(),
            state: record.state,
            package_sha256: record.package_sha256.clone(),
        }
    }
}

/// 预检完成后留在内存中的确认上下文；不持久化，重启后必须重新预检。
#[derive(Debug, Clone)]
struct PendingPreflight {
    report: PreflightReport,
    source: PackageSource,
    existing_fingerprint: Option<RecordFingerprint>,
}

/// 受读写锁保护的内存状态；磁盘注册表是权威，每次成功写入后同步更新这里。
struct ManagerState {
    registry: Registry,
    pending: BTreeMap<String, PendingPreflight>,
    pending_order: VecDeque<String>,
    recovery: Option<RecoveryReport>,
    journal_pending: bool,
}

/// 管理器共享内部状态。
struct Inner {
    root: PathBuf,
    paths: StoragePaths,
    config: ManagerConfig,
    lifecycle: Arc<dyn PluginLifecycle>,
    state: RwLock<ManagerState>,
    op_lock: Mutex<()>,
    #[cfg(test)]
    test_fault: Mutex<Option<FaultPoint>>,
    #[cfg(test)]
    test_soft_fault: Mutex<Option<SoftFault>>,
}

/// 插件管理器句柄；克隆共享同一状态与操作锁，供 P12/P13/P16 在阻塞线程池中调用。
#[derive(Clone)]
pub struct PluginManager {
    inner: Arc<Inner>,
}

/// 测试专用崩溃注入点；仅 test 编译存在，用于验证事务各阶段中断后的恢复。
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FaultPoint {
    JournalPrepared,
    Unpacked,
    VersionInstalled,
    StopDone,
    DataBackup,
    SwitchJournal,
    RegistrySwitch,
    HealthChecked,
    CommittedJournal,
    RollingBackJournal,
}

/// 测试专用软失败注入点，用于验证事务清理和日志写入失败后的可重试与读隔离。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum SoftFault {
    SaveRollingBackJournal,
    SaveCommittedJournal,
    CleanupAfterRollback,
    ClearJournalAfterRollback,
    CleanupAfterCommit,
    ClearJournalAfterCommit,
}

impl PluginManager {
    /// 在 P06 隔离目录下打开插件管理器并先完成上次未完成事务的恢复。
    pub fn open(
        paths: StoragePaths,
        config: ManagerConfig,
        lifecycle: Arc<dyn PluginLifecycle>,
    ) -> Result<Self, ManagerError> {
        validate_config(&config)?;
        paths.ensure_created().map_err(|error| {
            ManagerError::new(
                ManagerErrorKind::Io,
                "open",
                format!(
                    "无法准备插件存储基础目录：{}",
                    sanitize_single_line(&error.to_string())
                ),
            )
        })?;
        let root = paths.plugin_data_dir();
        fs::create_dir_all(&root).map_err(|error| io_error_path("open", &root, error))?;
        let metadata =
            fs::symlink_metadata(&root).map_err(|error| io_error_path("open", &root, error))?;
        if !metadata.is_dir() || is_link_or_reparse(&metadata) {
            return Err(ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                "open",
                "插件数据根目录被非目录、符号链接或重解析点占用，拒绝使用",
            ));
        }
        let recovery = recover_pending(&root)?;
        let registry = load_registry(&root)?;
        gc_unreferenced(&root, &registry);
        let inner = Inner {
            root,
            paths,
            config,
            lifecycle,
            state: RwLock::new(ManagerState {
                registry,
                pending: BTreeMap::new(),
                pending_order: VecDeque::new(),
                recovery,
                journal_pending: false,
            }),
            op_lock: Mutex::new(()),
            #[cfg(test)]
            test_fault: Mutex::new(None),
            #[cfg(test)]
            test_soft_fault: Mutex::new(None),
        };
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// 使用无运行时钩子（只做静态检查）打开管理器，供 CLI、测试与未接运行时的阶段使用。
    pub fn open_default(paths: StoragePaths, config: ManagerConfig) -> Result<Self, ManagerError> {
        Self::open(paths, config, Arc::new(crate::model::NoopLifecycle))
    }

    /// 返回 P06 存储目录布局，供调用方定位日志/数据库/诊断信息。
    pub fn paths(&self) -> &StoragePaths {
        &self.inner.paths
    }

    /// 返回插件数据根目录（`StoragePaths::plugin_data_dir()`）。
    pub fn plugin_root(&self) -> &Path {
        &self.inner.root
    }

    /// 返回管理器生效配置的只读引用。
    pub fn config(&self) -> &ManagerConfig {
        &self.inner.config
    }

    /// 读取打开时执行过的中断恢复报告（若有），不消费报告。
    pub fn recovery_report(&self) -> Option<RecoveryReport> {
        self.read_state()
            .ok()
            .and_then(|state| state.recovery.clone())
    }

    /// 取走中断恢复报告，供 P16 只提示一次“上次安装被中断”。
    pub fn take_recovery_report(&self) -> Option<RecoveryReport> {
        self.write_state()
            .ok()
            .and_then(|mut state| state.recovery.take())
    }

    /// 是否存在尚未恢复的失败回滚事务；为真时所有写操作应拒绝并提示重新打开管理器。
    pub fn has_pending_transaction(&self) -> bool {
        self.read_state()
            .map(|state| state.journal_pending)
            .unwrap_or(true)
    }

    /// 列出全部已安装插件摘要，按插件 ID 排序；Failed 记录也会列出以便展示修复入口。
    ///
    /// 事务未确认或回滚挂起时返回空列表，避免把磁盘上尚未确认的新版本当作活动插件暴露。
    pub fn list_plugins(&self) -> Vec<PluginSummary> {
        match self.read_state() {
            Ok(state) if !state.journal_pending => state
                .registry
                .plugins
                .values()
                .map(|record| record.summary(&self.inner.root))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// 查询单个插件详情（含经契约校验的清单副本）。
    ///
    /// 存在未确认/回滚挂起事务时拒绝返回，要求先重新打开管理器完成恢复。
    pub fn get_plugin(&self, plugin_id: &str) -> Result<PluginDetails, ManagerError> {
        validate_plugin_id(plugin_id)?;
        let state = self.read_state()?;
        self.reject_pending_state(&state, "get-plugin")?;
        let record = state
            .registry
            .plugins
            .get(plugin_id)
            .ok_or_else(|| not_installed("get-plugin", plugin_id))?;
        Ok(PluginDetails {
            summary: record.summary(&self.inner.root),
            manifest: record.manifest.clone(),
        })
    }

    /// 返回当前活动插件的全部命令，供搜索/命令面板注册；挂起事务期间不暴露任何活动命令。
    pub fn active_commands(&self) -> Vec<RegisteredCommand> {
        match self.read_state() {
            Ok(state) if !state.journal_pending => collect_commands(&state.registry.plugins),
            _ => Vec::new(),
        }
    }

    /// 返回指定插件当前注册的命令；Failed/Disabled 插件与挂起事务期间没有活动命令。
    pub fn registered_commands(
        &self,
        plugin_id: &str,
    ) -> Result<Vec<RegisteredCommand>, ManagerError> {
        validate_plugin_id(plugin_id)?;
        let state = self.read_state()?;
        self.reject_pending_state(&state, "registered-commands")?;
        let record = state
            .registry
            .plugins
            .get(plugin_id)
            .ok_or_else(|| not_installed("registered-commands", plugin_id))?;
        if record.state != PluginState::Active {
            return Ok(Vec::new());
        }
        let mut map = BTreeMap::new();
        map.insert(record.id.clone(), record.clone());
        Ok(collect_commands(&map))
    }

    /// 解析活动插件的运行时描述符；仅 Active 可用，挂起事务期间拒绝暴露。
    pub fn resolve_plugin_runtime(
        &self,
        plugin_id: &str,
    ) -> Result<RuntimeDescriptor, ManagerError> {
        validate_plugin_id(plugin_id)?;
        let state = self.read_state()?;
        self.reject_pending_state(&state, "resolve-runtime")?;
        let record = state
            .registry
            .plugins
            .get(plugin_id)
            .ok_or_else(|| not_installed("resolve-runtime", plugin_id))?;
        match record.state {
            PluginState::Active => Ok(record.runtime_descriptor(&self.inner.root)),
            PluginState::Disabled => Err(ManagerError::new(
                ManagerErrorKind::PluginDisabled,
                "resolve-runtime",
                "插件已禁用，不提供运行时描述符",
            )
            .with_plugin(plugin_id)),
            PluginState::Failed => Err(ManagerError::new(
                ManagerErrorKind::NotActive,
                "resolve-runtime",
                "插件最近一次激活失败，需修复或重新安装后才能运行",
            )
            .with_plugin(plugin_id)),
        }
    }

    /// 返回插件当前授权快照；未安装返回 NotInstalled，挂起事务期间拒绝返回。
    pub fn authorization(&self, plugin_id: &str) -> Result<AuthorizationSnapshot, ManagerError> {
        self.authorization_with_binding(plugin_id)
            .map(|(snapshot, _)| snapshot)
    }

    /// 一次状态读取同时返回授权快照与实例绑定代次，供 NSH 运行时保持一致校验。
    ///
    /// 分开读取快照与绑定代次会在并发撤销/重授事务间拼出不一致组合；因此必须
    /// 从同一份已发布注册表记录派生。`binding_epoch` 只在真正失效事件提升，
    /// 纯新增权限保持原值；旧格式字段缺失时退回当前授权 epoch。
    pub fn authorization_with_binding(
        &self,
        plugin_id: &str,
    ) -> Result<(AuthorizationSnapshot, u64), ManagerError> {
        validate_plugin_id(plugin_id)?;
        let state = self.read_state()?;
        self.reject_pending_state(&state, "authorization")?;
        let record = state
            .registry
            .plugins
            .get(plugin_id)
            .ok_or_else(|| not_installed("authorization", plugin_id))?;
        Ok((
            record.authorization_snapshot(),
            record.authorization.effective_binding_epoch(),
        ))
    }

    /// 运行时逐次权限核验入口：只核对当前 Active 插件的有效权限精确字符串。
    ///
    /// 事务挂起或清理未完成时一律拒绝，避免未确认新版本或未知状态获得权限。
    pub fn has_permission(&self, plugin_id: &str, permission: &str) -> bool {
        let Ok(state) = self.read_state() else {
            return false;
        };
        if state.journal_pending {
            return false;
        }
        state
            .registry
            .plugins
            .get(plugin_id)
            .filter(|record| record.state == PluginState::Active)
            .is_some_and(|record| record.authorization_snapshot().has_permission(permission))
    }

    /// 网络权限核验：按契约 domain_matches 规则匹配已生效的 network 通配/精确授权。
    pub fn has_network_permission(&self, plugin_id: &str, host: &str) -> bool {
        let Ok(state) = self.read_state() else {
            return false;
        };
        if state.journal_pending {
            return false;
        }
        let Some(record) = state
            .registry
            .plugins
            .get(plugin_id)
            .filter(|record| record.state == PluginState::Active)
        else {
            return false;
        };
        let snapshot = record.authorization_snapshot();
        snapshot.effective_granted.iter().any(|grant| {
            grant
                .strip_prefix("network:")
                .is_some_and(|domain| domain_matches(domain, host))
        })
    }

    /// 返回插件独立数据目录路径（不创建）；挂起事务期间拒绝返回未知数据位置。
    pub fn plugin_data_dir(&self, plugin_id: &str) -> Result<PathBuf, ManagerError> {
        validate_plugin_id(plugin_id)?;
        let state = self.read_state()?;
        self.reject_pending_state(&state, "plugin-data-dir")?;
        Ok(data_dir(&self.inner.root, plugin_id))
    }

    /// 返回并确保插件独立数据目录存在，供运行时按插件隔离写入数据。
    pub fn ensure_plugin_data_dir(&self, plugin_id: &str) -> Result<PathBuf, ManagerError> {
        validate_plugin_id(plugin_id)?;
        {
            let state = self.read_state()?;
            self.reject_pending_state(&state, "ensure-data-dir")?;
        }
        let path = data_dir(&self.inner.root, plugin_id);
        fs::create_dir_all(&path)
            .map_err(|error| io_error_path("ensure-data-dir", &path, error))?;
        Ok(path)
    }

    /// 列出仍保留数据目录的插件 ID（包括已卸载但选择保留数据的插件）。
    pub fn list_retained_data(&self) -> Result<Vec<RetainedDataInfo>, ManagerError> {
        let state = self.read_state()?;
        self.reject_pending_state(&state, "list-retained-data")?;
        let mut output = Vec::new();
        for entry in fs::read_dir(&self.inner.root)
            .map_err(|error| io_error_path("list-retained-data", &self.inner.root, error))?
        {
            let entry = entry
                .map_err(|error| io_error_path("list-retained-data", &self.inner.root, error))?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if matches!(name.as_str(), "staging" | "backups")
                || !runba_contracts::is_plugin_id(&name)
            {
                continue;
            }
            let path = data_dir(&self.inner.root, &name);
            if fs::symlink_metadata(&path)
                .map(|meta| meta.is_dir())
                .unwrap_or(false)
            {
                output.push(RetainedDataInfo {
                    installed: state.registry.plugins.contains_key(&name),
                    plugin_id: name,
                    data_dir: path,
                });
            }
        }
        output.sort_by(|left, right| left.plugin_id.cmp(&right.plugin_id));
        Ok(output)
    }

    /// 对 `.runba` 包执行完整预检并签发一次性确认令牌。
    ///
    /// 本地文件与市场文件走同一解析链：读取有界字节、验证 ZIP 布局/摘要/清单/入口、
    /// 检查平台与宿主版本、计算权限差异与官方 ID 保护，最后把真实来源与摘要记入待确认
    /// 上下文；只返回预检报告，不写注册表也不启用插件。
    pub fn preflight(&self, source: PackageSource) -> Result<PreflightReport, ManagerError> {
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        let limits = self.inner.config.limits;
        let path = source.path().clone();
        let bytes = read_file_bounded(
            &path,
            limits.max_package_bytes,
            "preflight",
            ManagerErrorKind::PackageTooLarge,
        )?;
        let package_sha256 = sha256_hex(&bytes);
        let package_size = bytes.len() as u64;
        let inspection = inspect_package_bytes(&bytes, &limits)?;
        let manifest = inspection.manifest.clone();
        let id = manifest.id.as_str().to_owned();
        validate_plugin_id(&id)?;
        check_platform_and_host(&manifest, &self.inner.config)?;

        let (state, existing_record) = {
            let state = self.read_state()?;
            let existing = state.registry.plugins.get(&id).cloned();
            (state.registry.clone(), existing)
        };
        let (source_record, warnings) = match &source {
            PackageSource::Local { .. } => {
                let origin = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| "package.runba".to_owned());
                let record = SourceRecord {
                    kind: SourceKind::Local,
                    origin,
                    official: false,
                    publisher_id: None,
                    publisher_name: None,
                    catalog_sequence: None,
                    catalog_digest: None,
                    download_sha256: None,
                    download_size: None,
                };
                let warnings = check_source_authority(
                    &manifest,
                    &record,
                    existing_record.as_ref(),
                    &self.inner.config,
                )?;
                (record, warnings)
            }
            PackageSource::Market { snapshot, .. } | PackageSource::MarketTest { snapshot, .. } => {
                let source_kind = if matches!(&source, PackageSource::MarketTest { .. }) {
                    SourceKind::MarketTest
                } else {
                    SourceKind::Market
                };
                let record = snapshot.bind_market_source(
                    &manifest,
                    &package_sha256,
                    package_size,
                    &self.inner.config.official_publisher_id,
                    source_kind,
                )?;
                let warnings = check_source_authority(
                    &manifest,
                    &record,
                    existing_record.as_ref(),
                    &self.inner.config,
                )?;
                (record, warnings)
            }
        };

        let permissions = build_permission_details(&manifest.permissions)?;
        let permission_diff = build_permission_diff(&manifest, existing_record.as_ref());
        let existing = existing_record
            .as_ref()
            .map(|record| ExistingPluginSummary {
                version: record.version.clone(),
                state: record.state,
                source_kind: record.source.kind,
                official: record.source.official,
            });
        let required_approval: Vec<String> = manifest
            .permissions
            .iter()
            .map(|permission| permission.as_str().to_owned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let preflight_id = new_token("preflight");
        let report = PreflightReport {
            preflight_id: preflight_id.clone(),
            manifest: manifest.clone(),
            package: PackageDigest {
                sha256: package_sha256,
                size: package_size,
                file_count: inspection.file_count,
                unpacked_size: inspection.unpacked_size,
            },
            source: source_record.info(),
            permissions,
            permission_diff,
            existing,
            required_approval,
            warnings,
            created_at_unix_ms: now_unix_ms(),
        };
        let existing_fingerprint = existing_record.as_ref().map(RecordFingerprint::from_record);
        let pending = PendingPreflight {
            report: report.clone(),
            source,
            existing_fingerprint,
        };
        {
            let mut state_guard = self.write_state()?;
            state_guard.pending.insert(preflight_id.clone(), pending);
            state_guard.pending_order.push_back(preflight_id);
            while state_guard.pending_order.len() > MAX_PENDING_PREFLIGHTS {
                if let Some(oldest) = state_guard.pending_order.pop_front() {
                    state_guard.pending.remove(&oldest);
                } else {
                    break;
                }
            }
        }
        let _ = state;
        Ok(report)
    }

    /// 确认并执行安装/更新：重新核对包摘要、来源绑定、注册表指纹与权限确认。
    ///
    /// 任何一步与预检不一致都会使令牌失效并要求重新预检；权限列表不完整则保留令牌
    /// 允许修正后重试。通过后进入旁路解包、备份、原子切换与健康检查事务。
    pub fn confirm_install(
        &self,
        preflight_id: &str,
        approval: &InstallApproval,
    ) -> Result<InstallReceipt, ManagerError> {
        self.confirm_install_cancellable(preflight_id, approval, &CancelToken::new())
    }

    /// 支持协作式取消的确认入口；取消仅在活动版本切换前生效。
    ///
    /// 为什么只在切换前响应取消：注册表一旦切换，就必须由健康确认或回滚决定最终状态，
    /// 不能把半提交状态留给调用方；切换前的每个阶段取消都会清理暂存/新版本/备份并保留
    /// 旧版本与数据，同时失效本次预检令牌。切换后下载/进度取消由 P16 在调用前处理。
    pub fn confirm_install_cancellable(
        &self,
        preflight_id: &str,
        approval: &InstallApproval,
        cancel: &CancelToken,
    ) -> Result<InstallReceipt, ManagerError> {
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        if cancel.is_cancelled() {
            self.remove_pending(preflight_id);
            return Err(ManagerError::new(
                ManagerErrorKind::Cancelled,
                "confirm-install",
                "安装确认已取消，未改动任何插件",
            ));
        }
        let pending = {
            let state = self.read_state()?;
            state.pending.get(preflight_id).cloned()
        }
        .ok_or_else(|| {
            ManagerError::new(
                ManagerErrorKind::PreflightNotFound,
                "confirm-install",
                "预检令牌不存在或已使用，请重新预检",
            )
        })?;
        let id = pending.report.manifest.id.as_str().to_owned();
        let limits = self.inner.config.limits;
        let path = pending.source.path().clone();
        let bytes = match read_file_bounded(
            &path,
            limits.max_package_bytes,
            "confirm-install",
            ManagerErrorKind::PackageTooLarge,
        ) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.remove_pending(preflight_id);
                return Err(
                    stale_preflight(format!("包文件无法重新读取：{}", error.message()))
                        .with_plugin(id),
                );
            }
        };
        let package_sha256 = sha256_hex(&bytes);
        let package_size = bytes.len() as u64;
        if package_sha256 != pending.report.package.sha256
            || package_size != pending.report.package.size
        {
            self.remove_pending(preflight_id);
            return Err(
                stale_preflight("包文件内容或大小已在预检后变化，请重新预检").with_plugin(id),
            );
        }
        let inspection = match inspect_package_bytes(&bytes, &limits) {
            Ok(inspection) => inspection,
            Err(error) => {
                self.remove_pending(preflight_id);
                return Err(error.with_plugin(id));
            }
        };
        if inspection.manifest != pending.report.manifest
            || inspection.file_count != pending.report.package.file_count
            || inspection.unpacked_size != pending.report.package.unpacked_size
        {
            self.remove_pending(preflight_id);
            return Err(stale_preflight("解包校验结果与预检不一致，请重新预检").with_plugin(id));
        }
        check_platform_and_host(&inspection.manifest, &self.inner.config)?;

        let current_registry = { self.read_state()?.registry.clone() };
        let current_record = current_registry.plugins.get(&id).cloned();
        let current_fingerprint = current_record.as_ref().map(RecordFingerprint::from_record);
        if current_fingerprint != pending.existing_fingerprint {
            self.remove_pending(preflight_id);
            return Err(stale_preflight("插件安装状态已在预检后变化，请重新预检").with_plugin(id));
        }
        let source_record = match &pending.source {
            PackageSource::Local { .. } => {
                let mut record = source_record_from_info(&pending.report.source);
                record.origin = pending.report.source.origin.clone();
                check_source_authority(
                    &inspection.manifest,
                    &record,
                    current_record.as_ref(),
                    &self.inner.config,
                )?;
                record
            }
            PackageSource::Market { snapshot, .. } | PackageSource::MarketTest { snapshot, .. } => {
                let source_kind = if matches!(&pending.source, PackageSource::MarketTest { .. }) {
                    SourceKind::MarketTest
                } else {
                    SourceKind::Market
                };
                let record = match snapshot.bind_market_source(
                    &inspection.manifest,
                    &package_sha256,
                    package_size,
                    &self.inner.config.official_publisher_id,
                    source_kind,
                ) {
                    Ok(record) => record,
                    Err(error) => {
                        self.remove_pending(preflight_id);
                        return Err(stale_preflight(format!(
                            "可信目录来源绑定复核失败：{}",
                            error.message()
                        ))
                        .with_plugin(id));
                    }
                };
                check_source_authority(
                    &inspection.manifest,
                    &record,
                    current_record.as_ref(),
                    &self.inner.config,
                )?;
                if record.info() != pending.report.source {
                    self.remove_pending(preflight_id);
                    return Err(
                        stale_preflight("可信目录来源信息与预检不一致，请重新预检").with_plugin(id)
                    );
                }
                record
            }
        };

        // 权限确认必须在所有过期检查之后：确认列表不完整时令牌仍保留，允许界面修正后重试。
        let approved = validate_approval(&inspection.manifest, approval)
            .map_err(|error| error.with_plugin(id.clone()))?;
        self.remove_pending(preflight_id);
        if cancel.is_cancelled() {
            return Err(ManagerError::new(
                ManagerErrorKind::Cancelled,
                "confirm-install",
                "安装确认已取消，未改动任何插件",
            )
            .with_plugin(id));
        }
        self.execute_install(
            &pending.report,
            &inspection,
            &bytes,
            source_record,
            approved,
            cancel,
        )
    }

    /// 禁用插件：先在原状态下推进授权代次使其已停实例与旧描述符失效，再停止实例，
    /// 最后原子切换为 Disabled、清空运行时授权。
    ///
    /// 两段持久化确保即使停止钩子失败或最终状态写入失败，旧代次也不会继续被当作有效
    /// 描述符；停止失败时记录保持原状态（Active/Failed）但代次已推进，可安全重试。
    pub fn disable_plugin(&self, plugin_id: &str) -> Result<PluginSummary, ManagerError> {
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        validate_plugin_id(plugin_id)?;
        let (mut updated, record) = self.record_snapshot(plugin_id, "disable-plugin")?;
        match record.state {
            PluginState::Disabled => {
                return Ok(record.summary(&self.inner.root));
            }
            PluginState::Active | PluginState::Failed => {}
        }
        let bumped_epoch = updated.allocate_epoch(plugin_id, 0);
        if let Some(item) = updated.plugins.get_mut(plugin_id) {
            item.authorization.invalidate_at(bumped_epoch);
            item.updated_at_unix_ms = now_unix_ms();
        }
        updated.revision = updated.revision.saturating_add(1);
        save_registry(&self.inner.root, &updated)?;
        self.publish_registry(updated.clone());
        if let Err(error) = self
            .inner
            .lifecycle
            .stop_instance(plugin_id, StopReason::Disabled)
        {
            let state_label = if record.state == PluginState::Failed {
                "Failed"
            } else {
                "启用"
            };
            return Err(ManagerError::new(
                ManagerErrorKind::StopFailed,
                "disable-plugin",
                format!(
                    "停止插件实例失败，状态保持 {state_label} 且旧描述符已换代：{}",
                    error.message()
                ),
            )
            .with_plugin(plugin_id));
        }
        let mut disabled = updated;
        if let Some(item) = disabled.plugins.get_mut(plugin_id) {
            item.state = PluginState::Disabled;
            item.authorization.runtime_granted.clear();
            item.updated_at_unix_ms = now_unix_ms();
        }
        disabled.revision = disabled.revision.saturating_add(1);
        save_registry(&self.inner.root, &disabled)?;
        self.publish_registry(disabled.clone());
        self.notify_commands_changed();
        Ok(disabled
            .plugins
            .get(plugin_id)
            .expect("刚写入的记录存在")
            .summary(&self.inner.root))
    }

    /// 启用或修复插件：执行静态文件校验与运行时健康检查，成功后切换为 Active。
    ///
    /// 健康检查失败时保留 Disabled/Failed 状态并记录可重试诊断，不会把未通过加载的
    /// 插件命令暴露到搜索；禁用插件重新启用后运行时权限仍需首次使用重新授权。
    pub fn enable_plugin(&self, plugin_id: &str) -> Result<PluginSummary, ManagerError> {
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        validate_plugin_id(plugin_id)?;
        let (_, record) = self.record_snapshot(plugin_id, "enable-plugin")?;
        match record.state {
            PluginState::Active => Ok(record.summary(&self.inner.root)),
            PluginState::Disabled => self.activate_record(record, PluginState::Disabled),
            PluginState::Failed => Err(ManagerError::new(
                ManagerErrorKind::NotActive,
                "enable-plugin",
                "插件处于激活失败状态，请先执行修复或重新安装",
            )
            .with_plugin(plugin_id)),
        }
    }

    /// 修复 Failed 插件：重新进行静态摘要校验与运行时健康检查，成功后恢复 Active。
    pub fn repair_plugin(&self, plugin_id: &str) -> Result<PluginSummary, ManagerError> {
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        validate_plugin_id(plugin_id)?;
        let (_, record) = self.record_snapshot(plugin_id, "repair-plugin")?;
        match record.state {
            PluginState::Failed => self.activate_record(record, PluginState::Failed),
            PluginState::Active => Ok(record.summary(&self.inner.root)),
            PluginState::Disabled => Err(ManagerError::new(
                ManagerErrorKind::PluginDisabled,
                "repair-plugin",
                "插件已禁用；如需重新校验请先启用",
            )
            .with_plugin(plugin_id)),
        }
    }

    /// 卸载插件：默认保留独立数据目录，仅移除注册记录与已安装版本文件。
    ///
    /// 先在记录中推进授权代次并持久化水位，再停止 Active/Failed 实例并删除记录；
    /// 即使停止或删除失败，旧描述符也因代次提升而无法继续使用，卸载后同 ID 重装会
    /// 分配严格大于历史最高值的代次。数据仍保留，需通过 clear_plugin_data 显式清理。
    pub fn uninstall_plugin(&self, plugin_id: &str) -> Result<UninstallReport, ManagerError> {
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        validate_plugin_id(plugin_id)?;
        let (mut updated, record) = self.record_snapshot(plugin_id, "uninstall-plugin")?;
        let bumped_epoch = updated.allocate_epoch(plugin_id, 0);
        if let Some(item) = updated.plugins.get_mut(plugin_id) {
            item.authorization.invalidate_at(bumped_epoch);
        }
        updated.revision = updated.revision.saturating_add(1);
        save_registry(&self.inner.root, &updated)?;
        self.publish_registry(updated.clone());
        if matches!(record.state, PluginState::Active | PluginState::Failed)
            && let Err(error) = self
                .inner
                .lifecycle
                .stop_instance(plugin_id, StopReason::Uninstalled)
        {
            return Err(ManagerError::new(
                ManagerErrorKind::StopFailed,
                "uninstall-plugin",
                format!(
                    "停止插件实例失败，已取消卸载且旧描述符已换代：{}",
                    error.message()
                ),
            )
            .with_plugin(plugin_id));
        }
        updated.retain_epoch_watermark(plugin_id, bumped_epoch);
        updated.plugins.remove(plugin_id);
        updated.revision = updated.revision.saturating_add(1);
        save_registry(&self.inner.root, &updated)?;
        self.publish_registry(updated.clone());
        self.remove_pending_for_plugin(plugin_id);
        gc_unreferenced(&self.inner.root, &updated);
        self.notify_commands_changed();
        let data_path = data_dir(&self.inner.root, plugin_id);
        let data_retained = fs::symlink_metadata(&data_path).is_ok();
        Ok(UninstallReport {
            plugin_id: plugin_id.to_owned(),
            version: record.version,
            data_retained,
            data_dir: data_path,
        })
    }

    /// 显式清理插件独立数据目录；Active 插件拒绝清理以避免运行中数据被抽走。
    pub fn clear_plugin_data(&self, plugin_id: &str) -> Result<DataClearReport, ManagerError> {
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        validate_plugin_id(plugin_id)?;
        let registry = { self.read_state()?.registry.clone() };
        if let Some(record) = registry.plugins.get(plugin_id)
            && record.state == PluginState::Active
        {
            return Err(ManagerError::new(
                ManagerErrorKind::PluginActive,
                "clear-plugin-data",
                "插件正在启用，请先禁用或卸载后再清理数据",
            )
            .with_plugin(plugin_id));
        }
        let plugin_dir = self.inner.root.join(plugin_id);
        if let Ok(metadata) = fs::symlink_metadata(&plugin_dir)
            && (!metadata.is_dir() || is_link_or_reparse(&metadata))
        {
            return Err(ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                "clear-plugin-data",
                "插件目录被非目录、符号链接或重解析点占用，拒绝清理数据",
            )
            .with_plugin(plugin_id));
        }
        let path = data_dir(&self.inner.root, plugin_id);
        if let Ok(metadata) = fs::symlink_metadata(&path)
            && (!metadata.is_dir() || is_link_or_reparse(&metadata))
        {
            return Err(ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                "clear-plugin-data",
                "插件数据目录被非目录、符号链接或重解析点占用，拒绝清理数据",
            )
            .with_plugin(plugin_id));
        }
        let removed = remove_dir_if_exists(&path, "clear-plugin-data")?;
        gc_unreferenced(&self.inner.root, &registry);
        Ok(DataClearReport {
            plugin_id: plugin_id.to_owned(),
            removed,
            data_dir: path,
        })
    }

    /// 显式授予或恢复一个已在清单中声明的权限。
    ///
    /// 对首次使用权限（clipboard.read/watch、files.open/save 等）写入 runtime_granted；
    /// 同时清除 revoked 标记，表示用户重新确认授权。权限字符串必须与清单声明完全一致。
    pub fn grant_permission(
        &self,
        plugin_id: &str,
        permission: &str,
    ) -> Result<AuthorizationSnapshot, ManagerError> {
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        validate_plugin_id(plugin_id)?;
        let (registry, record) = self.record_snapshot(plugin_id, "grant-permission")?;
        validate_declared_permission(&record, permission)?;
        let base = permission.split(':').next().unwrap_or(permission);
        let policy = permission_policy(base).ok_or_else(|| {
            ManagerError::new(
                ManagerErrorKind::InvalidPermission,
                "grant-permission",
                "权限不在 v1 权限目录中",
            )
            .with_plugin(plugin_id)
        })?;
        let mut updated = registry;
        let next_epoch = updated.allocate_epoch(plugin_id, 0);
        let item = updated
            .plugins
            .get_mut(plugin_id)
            .expect("record snapshot 保证存在");
        let restores_revoked = item.authorization.revoked.contains(permission);
        item.authorization.revoked.remove(permission);
        if policy.grant == PermissionGrant::Runtime {
            item.authorization
                .runtime_granted
                .insert(permission.to_owned());
        }
        // 真正新增授权保持绑定代次，让存活面板继续调用；撤销后重新授予属于
        // 失效边界，必须同时提升绑定代次，使撤销窗口内打开的令牌也不能复活。
        item.authorization.grant_at(next_epoch, restores_revoked);
        updated.revision = updated.revision.saturating_add(1);
        save_registry(&self.inner.root, &updated)?;
        let snapshot = updated
            .plugins
            .get(plugin_id)
            .expect("记录存在")
            .authorization_snapshot();
        self.publish_registry(updated);
        Ok(snapshot)
    }

    /// 撤销一个已声明权限并立即通知运行时停止旧实例；撤销结果先持久化。
    ///
    /// 即使生命周期停止失败也保留撤销记录并返回 StopFailed，调用方可以重试停止；
    /// 这样不会因为运行时不配合而让已撤销能力继续生效。恢复需再次显式 grant_permission。
    pub fn revoke_permission(
        &self,
        plugin_id: &str,
        permission: &str,
    ) -> Result<AuthorizationSnapshot, ManagerError> {
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        validate_plugin_id(plugin_id)?;
        let (registry, record) = self.record_snapshot(plugin_id, "revoke-permission")?;
        validate_declared_permission(&record, permission)?;
        let mut updated = registry;
        let next_epoch = updated.allocate_epoch(plugin_id, 0);
        let item = updated
            .plugins
            .get_mut(plugin_id)
            .expect("record snapshot 保证存在");
        item.authorization.revoked.insert(permission.to_owned());
        item.authorization.runtime_granted.remove(permission);
        item.authorization.invalidate_at(next_epoch);
        updated.revision = updated.revision.saturating_add(1);
        save_registry(&self.inner.root, &updated)?;
        let snapshot = updated
            .plugins
            .get(plugin_id)
            .expect("记录存在")
            .authorization_snapshot();
        self.publish_registry(updated);
        if matches!(record.state, PluginState::Active | PluginState::Failed)
            && let Err(error) = self
                .inner
                .lifecycle
                .stop_instance(plugin_id, StopReason::PermissionRevoked)
        {
            return Err(ManagerError::new(
                ManagerErrorKind::StopFailed,
                "revoke-permission",
                format!(
                    "权限已撤销并持久化，但停止插件实例失败，请重试停止或禁用插件：{}",
                    error.message()
                ),
            )
            .with_plugin(plugin_id));
        }
        Ok(snapshot)
    }

    /// 停止单个活动插件实例；记录保持原状态，但立即持久化更高授权代次使旧描述符失效。
    ///
    /// 即使停止钩子返回失败，代次也已推进并落盘，避免运行时撤销了旧代次而 P11 仍以
    /// 同一代次 Active 暴露；调用方可直接重新解析到新代次描述符或在修复后重试。
    pub fn stop_plugin(&self, plugin_id: &str, reason: StopReason) -> Result<bool, ManagerError> {
        validate_plugin_id(plugin_id)?;
        let _op = self.lock_op()?;
        self.ensure_journal_clear()?;
        let (mut updated, record) = self.record_snapshot(plugin_id, "stop-plugin")?;
        if !matches!(record.state, PluginState::Active | PluginState::Failed) {
            return Ok(false);
        }
        let next_epoch = updated.allocate_epoch(plugin_id, 0);
        if let Some(item) = updated.plugins.get_mut(plugin_id) {
            item.authorization.invalidate_at(next_epoch);
            item.updated_at_unix_ms = now_unix_ms();
        }
        updated.revision = updated.revision.saturating_add(1);
        save_registry(&self.inner.root, &updated)?;
        self.publish_registry(updated);
        if let Err(error) = self.inner.lifecycle.stop_instance(plugin_id, reason) {
            return Err(ManagerError::new(
                ManagerErrorKind::StopFailed,
                "stop-plugin",
                format!(
                    "停止插件实例失败，已推进授权代次使旧描述符失效：{}",
                    error.message()
                ),
            )
            .with_plugin(plugin_id));
        }
        Ok(true)
    }

    /// 宿主退出时批量停止活动/Failed 插件实例，并在调用钩子前为每条记录持久化新代次。
    ///
    /// 这样 stop_all 后仍为 Active 的记录也拥有严格更高的 epoch，旧描述符立即失效，
    /// 运行时无需修改启用状态即可按新代次重新激活；单项停止或持久化失败不阻止其余插件清理。
    pub fn stop_all(&self, reason: StopReason) -> ShutdownReport {
        let mut stopped = Vec::new();
        let mut failures = Vec::new();
        let _op = match self.lock_op() {
            Ok(guard) => guard,
            Err(error) => {
                return ShutdownReport {
                    stopped,
                    failures: vec![ShutdownFailure {
                        plugin_id: "plugin-manager".to_owned(),
                        message: error.message().to_owned(),
                    }],
                };
            }
        };
        let (targets, updated_registry, persist_failure) = {
            let state = match self.read_state() {
                Ok(state) => state,
                Err(error) => {
                    return ShutdownReport {
                        stopped,
                        failures: vec![ShutdownFailure {
                            plugin_id: "plugin-manager".to_owned(),
                            message: error.message().to_owned(),
                        }],
                    };
                }
            };
            let ids: Vec<String> = state
                .registry
                .plugins
                .values()
                .filter(|record| matches!(record.state, PluginState::Active | PluginState::Failed))
                .map(|record| record.id.clone())
                .collect();
            if ids.is_empty() {
                return ShutdownReport { stopped, failures };
            }
            if state.journal_pending {
                (
                    ids,
                    None,
                    Some("存在未确认或未恢复事务，停止后无法持久化新授权代次".to_owned()),
                )
            } else {
                let mut updated = state.registry.clone();
                for id in &ids {
                    let next_epoch = updated.allocate_epoch(id, 0);
                    if let Some(item) = updated.plugins.get_mut(id) {
                        item.authorization.invalidate_at(next_epoch);
                        item.updated_at_unix_ms = now_unix_ms();
                    }
                }
                updated.revision = updated.revision.saturating_add(1);
                match save_registry(&self.inner.root, &updated) {
                    Ok(()) => (ids, Some(updated), None),
                    Err(error) => (
                        ids,
                        None,
                        Some(format!("持久化停止后的授权代次失败：{}", error.message())),
                    ),
                }
            }
        };
        if let Some(updated) = updated_registry {
            self.publish_registry(updated);
            self.notify_commands_changed();
        }
        for plugin_id in targets {
            if let Some(message) = &persist_failure {
                failures.push(ShutdownFailure {
                    plugin_id: plugin_id.clone(),
                    message: message.clone(),
                });
            }
            match self.inner.lifecycle.stop_instance(&plugin_id, reason) {
                Ok(()) => stopped.push(plugin_id),
                Err(error) => failures.push(ShutdownFailure {
                    plugin_id,
                    message: error.message().to_owned(),
                }),
            }
        }
        ShutdownReport { stopped, failures }
    }

    /// 测试专用：在指定事务阶段注入 panic 模拟进程在落盘后立即死亡。
    #[cfg(test)]
    pub(crate) fn set_test_fault(&self, fault: Option<FaultPoint>) {
        if let Ok(mut guard) = self.inner.test_fault.lock() {
            *guard = fault;
        }
    }

    /// 测试专用：设置软失败注入点，模拟日志写入或事务清理失败而不破坏磁盘。
    #[cfg(test)]
    pub(crate) fn set_test_soft_fault(&self, fault: Option<SoftFault>) {
        if let Ok(mut guard) = self.inner.test_soft_fault.lock() {
            *guard = fault;
        }
    }

    /// 判断当前命中的测试软失败点；仅在 test 编译生效。
    #[cfg(test)]
    fn soft_fault_active(&self, fault: SoftFault) -> bool {
        self.inner
            .test_soft_fault
            .lock()
            .map(|guard| *guard == Some(fault))
            .unwrap_or(false)
    }

    /// 若当前测试设置了匹配崩溃点则 panic；不执行任何清理，让磁盘保留真实中途状态。
    #[cfg(test)]
    fn maybe_crash(&self, point: FaultPoint) {
        let should = self
            .inner
            .test_fault
            .lock()
            .map(|guard| *guard == Some(point))
            .unwrap_or(false);
        if should {
            // 先把注入点清掉，确保重新打开管理器执行恢复时不会再次触发同一崩溃。
            if let Ok(mut guard) = self.inner.test_fault.lock() {
                *guard = None;
            }
            panic!("runba-plugin-manager 测试注入崩溃：{point:?}");
        }
    }

    /// 执行安装/更新事务核心：旁路解包、停止旧实例、备份数据、原子切换与健康确认。
    fn execute_install(
        &self,
        report: &PreflightReport,
        inspection: &PackageInspection,
        bytes: &[u8],
        source_record: SourceRecord,
        approved: BTreeSet<String>,
        cancel: &CancelToken,
    ) -> Result<InstallReceipt, ManagerError> {
        let root = self.inner.root.clone();
        let manifest = &inspection.manifest;
        let id = manifest.id.as_str().to_owned();
        let version = manifest.version.as_str().to_owned();
        let mut registry_before = { self.read_state()?.registry.clone() };
        let previous_record = registry_before.plugins.get(&id).cloned();
        let has_previous_active = previous_record.as_ref().is_some_and(|record| {
            matches!(record.state, PluginState::Active | PluginState::Disabled)
        });
        let previous_version = if has_previous_active {
            previous_record
                .as_ref()
                .map(|record| record.version.clone())
        } else {
            None
        };
        let txn_id = new_token("txn");
        let digest_prefix: String = report.package.sha256.chars().take(12).collect();
        let dir_name = format!("{version}-{digest_prefix}-{txn_id}");
        let target_install_dir_rel = format!("{id}/versions/{dir_name}");
        let target_abs = root.join(&target_install_dir_rel);
        let staging_abs = staging_root(&root).join(&txn_id);
        let staging_pkg = staging_abs.join("package");
        let data_path = data_dir(&root, &id);
        let data_existed_before = match fs::symlink_metadata(&data_path) {
            Ok(metadata) if metadata.is_dir() && !is_link_or_reparse(&metadata) => true,
            Ok(_) => {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    "confirm-install",
                    "插件独立数据路径被非目录、符号链接或重解析点占用",
                )
                .with_plugin(id));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(io_error_path("confirm-install", &data_path, error)),
        };
        // 统一由水位表分配本次尝试的新代次，并在创建事务日志前落盘水位与 revision；
        // 这样取消/切换前失败也会消耗该代次，旧日志/后续重装都不会复用旧值。
        let attempted_epoch = registry_before.allocate_epoch(&id, 0);
        registry_before.revision = registry_before.revision.saturating_add(1);
        save_registry(&self.inner.root, &registry_before)
            .map_err(|error| error.with_plugin(id.clone()))?;
        self.publish_registry(registry_before.clone());

        let mut journal = InstallJournal {
            schema_version: 1,
            txn_id: txn_id.clone(),
            plugin_id: id.clone(),
            target_version: version.clone(),
            target_install_dir: target_install_dir_rel.clone(),
            previous_registry: registry_before.clone(),
            has_previous_active,
            backup_rel: None,
            data_existed_before,
            attempted_epoch,
            failure: None,
            phase: JournalPhase::Prepared,
            started_at_unix_ms: now_unix_ms(),
        };
        save_journal(&root, &journal)?;
        #[cfg(test)]
        {
            self.maybe_crash(FaultPoint::JournalPrepared);
        }
        if cancel.is_cancelled() {
            return Err(self.abort_before_switch(&root, &journal, &id));
        }

        // 1. 在事务独占的 staging 目录解包并校验；失败只清理暂存目录。
        let unpacked = match unpack_package_bytes(bytes, &self.inner.config.limits, &staging_pkg) {
            Ok(unpacked) => unpacked,
            Err(error) => {
                let error = error.with_plugin(id.clone());
                return Err(self.cleanup_and_report_failure(&root, &journal, error));
            }
        };
        if unpacked.manifest != report.manifest {
            let error = stale_preflight("解包后的清单与预检不一致").with_plugin(id.clone());
            return Err(self.cleanup_and_report_failure(&root, &journal, error));
        }
        let content_digest = match compute_tree_digest(&staging_pkg, "install-content") {
            Ok(digest) => digest,
            Err(error) => {
                let error = error.with_plugin(id.clone());
                return Err(self.cleanup_and_report_failure(&root, &journal, error));
            }
        };
        #[cfg(test)]
        {
            self.maybe_crash(FaultPoint::Unpacked);
        }
        if cancel.is_cancelled() {
            return Err(self.abort_before_switch(&root, &journal, &id));
        }

        // 2. 旁路安装：把暂存的包目录改名到最终版本目录，不触碰当前活动版本。
        if let Some(parent) = target_abs.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            let error = io_error_path("confirm-install", parent, error).with_plugin(id.clone());
            return Err(self.cleanup_and_report_failure(&root, &journal, error));
        }
        if target_abs.exists() {
            let error = ManagerError::new(
                ManagerErrorKind::PackageEntryConflict,
                "confirm-install",
                "目标版本安装目录已存在，拒绝覆盖",
            )
            .with_plugin(id.clone());
            return Err(self.cleanup_and_report_failure(&root, &journal, error));
        }
        if let Err(error) = fs::rename(&staging_pkg, &target_abs) {
            let error =
                io_error_path("confirm-install", &target_abs, error).with_plugin(id.clone());
            return Err(self.cleanup_and_report_failure(&root, &journal, error));
        }
        let _ = remove_dir_if_exists(&staging_abs, "confirm-install");
        journal.phase = JournalPhase::VersionInstalled;
        if let Err(error) = save_journal(&root, &journal) {
            let error = error.with_plugin(id.clone());
            return Err(self.cleanup_and_report_failure(&root, &journal, error));
        }
        #[cfg(test)]
        {
            self.maybe_crash(FaultPoint::VersionInstalled);
        }
        if cancel.is_cancelled() {
            return Err(self.abort_before_switch(&root, &journal, &id));
        }

        // 3. 停止旧实例：旧版本仍保持安装，停止失败就清理新版本并放弃切换。
        if previous_record
            .as_ref()
            .is_some_and(|record| record.state == PluginState::Active)
            && let Err(error) = self.inner.lifecycle.stop_instance(&id, StopReason::Updated)
        {
            let stop_error = ManagerError::new(
                ManagerErrorKind::StopFailed,
                "confirm-install",
                format!("停止旧版本失败，未切换版本：{}", error.message()),
            )
            .with_plugin(id.clone());
            return Err(self.cleanup_and_report_failure(&root, &journal, stop_error));
        }
        #[cfg(test)]
        {
            self.maybe_crash(FaultPoint::StopDone);
        }
        if cancel.is_cancelled() {
            return Err(self.abort_before_switch(&root, &journal, &id));
        }

        // 4. 备份现有插件数据；没有数据目录时在回滚中删除失败激活新建的数据。
        if data_existed_before {
            let backup_rel = format!("backups/{txn_id}/data");
            let backup_abs = root.join(&backup_rel);
            if let Err(error) = copy_dir_recursive(&data_path, &backup_abs, "backup-plugin-data") {
                let error = error.with_plugin(id.clone());
                return Err(self.cleanup_and_report_failure(&root, &journal, error));
            }
            journal.backup_rel = Some(backup_rel);
        }
        journal.phase = JournalPhase::DataBackedUp;
        if let Err(error) = save_journal(&root, &journal) {
            let error = error.with_plugin(id.clone());
            return Err(self.cleanup_and_report_failure(&root, &journal, error));
        }
        #[cfg(test)]
        {
            self.maybe_crash(FaultPoint::DataBackup);
        }
        if cancel.is_cancelled() {
            return Err(self.abort_before_switch(&root, &journal, &id));
        }

        // 5. 构造新记录并原子切换活动指针；Disabled 插件更新保持禁用，不启动运行时检查。
        let now = now_unix_ms();
        let new_state = match previous_record.as_ref().map(|record| record.state) {
            Some(PluginState::Disabled) => PluginState::Disabled,
            _ => PluginState::Active,
        };
        let new_record = PluginRecord {
            id: id.clone(),
            name: manifest.name.clone(),
            version: version.clone(),
            manifest: manifest.clone(),
            install_dir: target_install_dir_rel.clone(),
            package_sha256: report.package.sha256.clone(),
            package_size: report.package.size,
            unpacked_size: report.package.unpacked_size,
            file_count: report.package.file_count,
            content_digest,
            source: source_record.clone(),
            state: new_state,
            authorization: StoredAuthorization {
                install_approved: approved,
                runtime_granted: BTreeSet::new(),
                revoked: BTreeSet::new(),
                epoch: attempted_epoch,
                binding_epoch: attempted_epoch,
            },
            installed_at_unix_ms: if has_previous_active {
                previous_record
                    .as_ref()
                    .map_or(now, |record| record.installed_at_unix_ms)
            } else {
                now
            },
            updated_at_unix_ms: now,
            last_failure: None,
        };
        let mut switched_registry = registry_before;
        switched_registry
            .plugins
            .insert(id.clone(), new_record.clone());
        switched_registry.revision = switched_registry.revision.saturating_add(1);
        journal.phase = JournalPhase::Switched;
        if let Err(error) = save_journal(&root, &journal) {
            let error = error.with_plugin(id.clone());
            return Err(self.cleanup_and_report_failure(&root, &journal, error));
        }
        #[cfg(test)]
        {
            self.maybe_crash(FaultPoint::SwitchJournal);
        }
        if cancel.is_cancelled() {
            return Err(self.abort_before_switch(&root, &journal, &id));
        }
        // 未确认的新版本只先落盘注册表供崩溃恢复判断，不发布到内存读视图；
        // 从切换开始进入挂起态，读接口不再暴露任何活动命令或权限，直到健康确认、
        // 回滚以及事务日志清理全部成功后才原子发布最终状态。
        self.mark_journal_pending();
        if let Err(error) = save_registry(&root, &switched_registry) {
            let error = error.with_plugin(id.clone());
            return Err(self.cleanup_and_report_failure(&root, &journal, error));
        }
        #[cfg(test)]
        {
            self.maybe_crash(FaultPoint::RegistrySwitch);
        }

        // 6. 首次激活健康检查：静态摘要/清单/入口检查始终执行，运行时钩子仅启用时调用。
        let health_result = if new_state == PluginState::Active {
            self.check_activation_health(&new_record)
        } else {
            Ok(())
        };
        #[cfg(test)]
        {
            self.maybe_crash(FaultPoint::HealthChecked);
        }
        match health_result {
            Ok(()) => {
                journal.phase = JournalPhase::Committed;
                #[cfg(test)]
                if self.soft_fault_active(SoftFault::SaveCommittedJournal) {
                    let _ = self
                        .inner
                        .lifecycle
                        .stop_instance(&id, StopReason::ActivationFailed);
                    self.mark_journal_pending();
                    return Err(rollback_pending_error(
                        &id,
                        "写入提交日志失败（测试注入），保持未确认状态待重启恢复",
                    ));
                }
                if let Err(error) = save_journal(&root, &journal) {
                    let _ = self
                        .inner
                        .lifecycle
                        .stop_instance(&id, StopReason::ActivationFailed);
                    self.mark_journal_pending();
                    return Err(rollback_pending_error(
                        &id,
                        &format!(
                            "激活已通过但写入提交日志失败，保持未确认状态待重启恢复：{}",
                            error.message()
                        ),
                    ));
                }
                #[cfg(test)]
                {
                    self.maybe_crash(FaultPoint::CommittedJournal);
                }
                // 先清理事务文件并删除日志，成功后才把已确认的新版本发布到读视图；
                // 任何清理/删除失败都保留日志与挂起标志，等待重新打开重试。
                self.finalize_transaction_cleanup(&root, &journal, false)?;
                self.publish_registry(switched_registry.clone());
                gc_unreferenced(&root, &switched_registry);
                self.notify_commands_changed();
                let snapshot = new_record.authorization_snapshot();
                Ok(InstallReceipt {
                    plugin_id: id,
                    version,
                    previous_version,
                    state: new_state,
                    install_dir: target_abs,
                    data_dir: data_path,
                    source: source_record.info(),
                    authorization: snapshot,
                    health_checked: new_state == PluginState::Active,
                    committed_at_unix_ms: now_unix_ms(),
                })
            }
            Err(health_error) => {
                let failure = FailureInfo::from_error(&health_error, true, now_unix_ms());
                // 一旦健康失败就进入挂起态，回滚完成前读接口不再暴露活动命令或权限；
                // 回滚清理与日志删除成功后由 finalize_transaction_cleanup 解除挂起。
                self.mark_journal_pending();
                // 健康检查失败后先停止新版本可能已部分启动的实例，释放订阅与文件句柄，
                // 再写回滚日志并恢复数据；停止失败时保持挂起等待重启恢复，避免半活实例。
                if let Err(stop_error) = self
                    .inner
                    .lifecycle
                    .stop_instance(&id, StopReason::ActivationFailed)
                {
                    self.mark_journal_pending();
                    return Err(rollback_pending_error(
                        &id,
                        &format!(
                            "健康检查失败后停止新版本实例失败，事务日志已保留待重启重试：{}",
                            stop_error.message()
                        ),
                    ));
                }
                journal.failure = Some(failure.clone());
                journal.phase = JournalPhase::RollingBack;
                #[cfg(test)]
                if self.soft_fault_active(SoftFault::SaveRollingBackJournal) {
                    self.mark_journal_pending();
                    return Err(rollback_pending_error(
                        &id,
                        "写入回滚日志失败（测试注入），待重启恢复",
                    ));
                }
                if let Err(error) = save_journal(&root, &journal) {
                    self.mark_journal_pending();
                    return Err(rollback_pending_error(
                        &id,
                        &format!("写入回滚日志失败，待重启恢复：{}", error.message()),
                    ));
                }
                #[cfg(test)]
                {
                    self.maybe_crash(FaultPoint::RollingBackJournal);
                }
                if let Err(error) = restore_data_backup(&root, &journal) {
                    self.mark_journal_pending();
                    return Err(rollback_pending_error(
                        &id,
                        &format!("恢复插件数据失败，待重启恢复：{}", error.message()),
                    ));
                }
                let restored_result: Result<(Registry, Option<String>), ManagerError> =
                    if has_previous_active {
                        let mut restored = journal.previous_registry.clone();
                        let restored_epoch = restored.allocate_epoch(&id, attempted_epoch);
                        if let Some(record) = restored.plugins.get_mut(&id) {
                            record.last_failure = Some(failure.clone());
                            record.authorization.invalidate_at(restored_epoch);
                        }
                        restored.revision = switched_registry.revision.saturating_add(1);
                        save_registry(&root, &restored).map(|_| {
                            let version = restored
                                .plugins
                                .get(&id)
                                .map(|record| record.version.clone());
                            (restored, version)
                        })
                    } else {
                        let mut updated = switched_registry.clone();
                        let failed_epoch = updated.allocate_epoch(&id, attempted_epoch);
                        if let Some(record) = updated.plugins.get_mut(&id) {
                            record.state = PluginState::Failed;
                            record.last_failure = Some(failure.clone());
                            record.authorization.invalidate_at(failed_epoch);
                        }
                        updated.revision = switched_registry.revision.saturating_add(1);
                        save_registry(&root, &updated).map(|_| (updated, None))
                    };
                match restored_result {
                    Ok((restored_registry, restored_version)) => {
                        // 清理与删日志必须全部成功才发布已恢复状态；失败保留挂起与日志供重启重试。
                        self.finalize_transaction_cleanup(&root, &journal, has_previous_active)?;
                        self.publish_registry(restored_registry.clone());
                        gc_unreferenced(&root, &restored_registry);
                        self.notify_commands_changed();
                        let message = if has_previous_active {
                            format!(
                                "新版本首次激活健康检查失败，已恢复旧版本与数据：{}",
                                failure.message
                            )
                        } else {
                            format!(
                                "全新安装首次激活健康检查失败，已保留版本目录供修复：{}",
                                failure.message
                            )
                        };
                        let mut error = ManagerError::new(
                            ManagerErrorKind::ActivationFailed,
                            "confirm-install",
                            message,
                        )
                        .with_plugin(id);
                        if let Some(restored_version) = restored_version {
                            error = error.with_restored_version(restored_version);
                        }
                        Err(error)
                    }
                    Err(error) => {
                        self.mark_journal_pending();
                        Err(rollback_pending_error(
                            &id,
                            &format!("固化回滚状态失败，待重启恢复：{}", error.message()),
                        ))
                    }
                }
            }
        }
    }

    /// 执行启用/修复的静态与运行时健康检查，并把结果原子写入注册表。
    ///
    /// 先持久化提高后的预览代次再触发健康钩子，使钩子拿到的代次与权威记录一致；
    /// 健康失败时先停止新实例，再把记录置为失败态并写入更高代次，保证失败实例的
    /// 迟到回调因代次落后与未启用状态而被拒绝。
    fn activate_record(
        &self,
        record: PluginRecord,
        failure_state: PluginState,
    ) -> Result<PluginSummary, ManagerError> {
        let plugin_id = record.id.clone();
        let mut registry = { self.read_state()?.registry.clone() };
        let preview_epoch = registry.allocate_epoch(&plugin_id, 0);
        {
            let item = registry
                .plugins
                .get_mut(&plugin_id)
                .ok_or_else(|| not_installed("activate-plugin", &plugin_id))?;
            item.authorization.invalidate_at(preview_epoch);
            item.updated_at_unix_ms = now_unix_ms();
        }
        registry.revision = registry.revision.saturating_add(1);
        save_registry(&self.inner.root, &registry)?;
        self.publish_registry(registry.clone());
        let mut check_record = record.clone();
        check_record.authorization.invalidate_at(preview_epoch);
        match self.check_activation_health(&check_record) {
            Ok(()) => {
                let mut updated = registry;
                if let Some(item) = updated.plugins.get_mut(&plugin_id) {
                    item.state = PluginState::Active;
                    item.last_failure = None;
                    item.updated_at_unix_ms = now_unix_ms();
                }
                updated.revision = updated.revision.saturating_add(1);
                if let Err(error) = save_registry(&self.inner.root, &updated) {
                    let _ = self
                        .inner
                        .lifecycle
                        .stop_instance(&plugin_id, StopReason::ActivationFailed);
                    self.mark_journal_pending();
                    return Err(rollback_pending_error(
                        &plugin_id,
                        &format!(
                            "激活已通过但保存注册表失败，需重新打开重试：{}",
                            error.message()
                        ),
                    ));
                }
                let summary = updated
                    .plugins
                    .get(&plugin_id)
                    .expect("记录存在")
                    .summary(&self.inner.root);
                self.publish_registry(updated);
                self.notify_commands_changed();
                Ok(summary)
            }
            Err(health_error) => {
                let failure = FailureInfo::from_error(&health_error, true, now_unix_ms());
                let stop_result = self
                    .inner
                    .lifecycle
                    .stop_instance(&plugin_id, StopReason::ActivationFailed);
                let mut updated = registry;
                let final_epoch = updated.allocate_epoch(&plugin_id, preview_epoch);
                if let Some(item) = updated.plugins.get_mut(&plugin_id) {
                    item.state = failure_state;
                    item.last_failure = Some(failure.clone());
                    item.authorization.invalidate_at(final_epoch);
                    item.authorization.runtime_granted.clear();
                    item.updated_at_unix_ms = now_unix_ms();
                }
                updated.revision = updated.revision.saturating_add(1);
                if let Err(error) = save_registry(&self.inner.root, &updated) {
                    self.mark_journal_pending();
                    return Err(rollback_pending_error(
                        &plugin_id,
                        &format!("写入激活失败状态失败，需重新打开重试：{}", error.message()),
                    ));
                }
                self.publish_registry(updated);
                self.notify_commands_changed();
                if let Err(stop_error) = stop_result {
                    return Err(ManagerError::new(
                        ManagerErrorKind::StopFailed,
                        "activate-plugin",
                        format!(
                            "激活健康检查失败且停止实例失败，失败状态已持久化：{}",
                            stop_error.message()
                        ),
                    )
                    .with_plugin(plugin_id));
                }
                Err(ManagerError::new(
                    ManagerErrorKind::ActivationFailed,
                    "activate-plugin",
                    format!("激活健康检查失败：{}", failure.message),
                )
                .with_plugin(plugin_id))
            }
        }
    }

    /// 静态检查已安装版本目录、清单、内容摘要、入口文件与图标，再调用运行时健康钩子。
    ///
    /// 静态检查不依赖 P12/P13 即可发现文件缺失或篡改；运行时钩子获得按 Active 计算的
    /// 权限快照，但此时尚未对外注册命令，因此健康失败不会暴露半启动状态。
    fn check_activation_health(&self, record: &PluginRecord) -> Result<(), ManagerError> {
        let root_dir = self.inner.root.join(&record.install_dir);
        let metadata = fs::symlink_metadata(&root_dir).map_err(|error| {
            ManagerError::new(
                ManagerErrorKind::ActivationFailed,
                "activation-health-check",
                format!(
                    "已安装版本目录不可用：{}",
                    sanitize_single_line(&error.to_string())
                ),
            )
            .with_plugin(record.id.clone())
        })?;
        if !metadata.is_dir() || is_link_or_reparse(&metadata) {
            return Err(activation_error(&record.id, "已安装版本目录不是普通目录"));
        }
        let plugin_json = root_dir.join("plugin.json");
        let manifest_bytes = fs::read(&plugin_json).map_err(|error| {
            io_error_path("activation-health-check", &plugin_json, error)
                .with_plugin(record.id.clone())
        })?;
        let manifest = decode_manifest(&manifest_bytes).map_err(|error| {
            activation_error(
                &record.id,
                &format!(
                    "已安装清单校验失败：{}",
                    sanitize_single_line(&error.to_string())
                ),
            )
        })?;
        if manifest != record.manifest {
            return Err(activation_error(&record.id, "已安装清单与注册记录不一致"));
        }
        let digest = compute_tree_digest(&root_dir, "activation-health-check")?;
        if digest != record.content_digest {
            return Err(activation_error(&record.id, "已安装文件摘要与记录不一致"));
        }
        for (label, entry) in [
            ("entry", record.manifest.entry.as_ref()),
            ("instantEntry", record.manifest.instant_entry.as_ref()),
        ] {
            if let Some(entry) = entry {
                let path = join_package_path(&root_dir, entry.as_str());
                let metadata = fs::metadata(&path).map_err(|_| {
                    activation_error(&record.id, &format!("{label} 文件缺失或不可读"))
                })?;
                if !metadata.is_file() || metadata.len() == 0 {
                    return Err(activation_error(
                        &record.id,
                        &format!("{label} 文件为空或不是普通文件"),
                    ));
                }
            }
        }
        if let Some(icon) = &record.manifest.icon {
            let path = join_package_path(&root_dir, icon.as_str());
            if !path.is_file() {
                return Err(activation_error(&record.id, "图标文件缺失"));
            }
        }
        let mut active_record = record.clone();
        active_record.state = PluginState::Active;
        let descriptor = active_record.runtime_descriptor(&self.inner.root);
        self.inner
            .lifecycle
            .check_health(&descriptor)
            .map_err(|error| activation_error(&record.id, error.message()))
    }

    /// 获取并克隆指定插件记录与当前注册表；不存在时返回 NotInstalled。
    fn record_snapshot(
        &self,
        plugin_id: &str,
        operation: &'static str,
    ) -> Result<(Registry, PluginRecord), ManagerError> {
        let state = self.read_state()?;
        let record = state
            .registry
            .plugins
            .get(plugin_id)
            .cloned()
            .ok_or_else(|| not_installed(operation, plugin_id))?;
        Ok((state.registry.clone(), record))
    }

    /// 移除指定插件的未确认预检，避免卸载/版本变化后旧令牌继续被确认。
    fn remove_pending_for_plugin(&self, plugin_id: &str) {
        if let Ok(mut state) = self.write_state() {
            state
                .pending
                .retain(|_, pending| pending.report.manifest.id.as_str() != plugin_id);
        }
    }

    /// 移除单个预检令牌，不级联报错。
    fn remove_pending(&self, preflight_id: &str) {
        if let Ok(mut state) = self.write_state() {
            state.pending.remove(preflight_id);
        }
    }

    /// 原子发布内存注册表副本；磁盘写入成功后调用，确保持久状态与查询一致。
    ///
    /// 不修改 journal_pending：只有事务日志清理成功后才能清除挂起标记，避免把
    /// 已经回滚/提交但日志未删除的状态误当可继续写入。
    fn publish_registry(&self, registry: Registry) {
        if let Ok(mut state) = self.write_state() {
            state.registry = registry;
        }
    }

    /// 标记内存存在未确认或未恢复事务，拒绝后续写操作和活动状态读取直到重新打开。
    fn mark_journal_pending(&self) {
        if let Ok(mut state) = self.write_state() {
            state.journal_pending = true;
        }
    }

    /// 事务日志确认删除后清除挂起标记，恢复幂等读写。
    fn clear_journal_pending(&self) {
        if let Ok(mut state) = self.write_state() {
            state.journal_pending = false;
        }
    }

    /// 清理事务文件并移除日志；任何一步失败都保留日志、标记挂起并返回 RollbackPending。
    ///
    /// 顺序上先清理引用文件再删日志：清理失败时日志仍可让下次打开重试；删除日志失败时
    /// 清理已幂等完成，下次重试只会再次尝试删除日志，不会重复修改注册表或递增代次。
    fn finalize_transaction_cleanup(
        &self,
        root: &Path,
        journal: &InstallJournal,
        remove_target: bool,
    ) -> Result<(), ManagerError> {
        let cleanup_fault = if remove_target {
            SoftFault::CleanupAfterRollback
        } else {
            SoftFault::CleanupAfterCommit
        };
        let clear_fault = if remove_target {
            SoftFault::ClearJournalAfterRollback
        } else {
            SoftFault::ClearJournalAfterCommit
        };
        #[cfg(test)]
        let cleanup_fault_hit = self.soft_fault_active(cleanup_fault);
        #[cfg(not(test))]
        let cleanup_fault_hit = {
            let _ = cleanup_fault;
            false
        };
        if cleanup_fault_hit {
            self.mark_journal_pending();
            return Err(rollback_pending_error(
                &journal.plugin_id,
                "清理事务文件失败（测试注入），事务日志已保留待重试",
            ));
        }
        if let Err(error) = cleanup_txn_paths(root, journal, remove_target) {
            self.mark_journal_pending();
            return Err(rollback_pending_error(
                &journal.plugin_id,
                &format!(
                    "清理事务文件失败，事务日志已保留待重启重试：{}",
                    error.message()
                ),
            ));
        }
        #[cfg(test)]
        let clear_fault_hit = self.soft_fault_active(clear_fault);
        #[cfg(not(test))]
        let clear_fault_hit = {
            let _ = clear_fault;
            false
        };
        if clear_fault_hit {
            self.mark_journal_pending();
            return Err(rollback_pending_error(
                &journal.plugin_id,
                "移除事务日志失败（测试注入），已保留待重启重试",
            ));
        }
        if let Err(error) = clear_journal(root) {
            self.mark_journal_pending();
            return Err(rollback_pending_error(
                &journal.plugin_id,
                &format!("移除事务日志失败，已保留待重启重试：{}", error.message()),
            ));
        }
        self.clear_journal_pending();
        Ok(())
    }

    /// 取消切换前事务：清理暂存/新版本/备份与日志，清理失败时优先返回可重试错误。
    fn abort_before_switch(
        &self,
        root: &Path,
        journal: &InstallJournal,
        plugin_id: &str,
    ) -> ManagerError {
        let cancelled = ManagerError::new(
            ManagerErrorKind::Cancelled,
            "confirm-install",
            "安装确认已取消，活动版本与数据保持不变",
        )
        .with_plugin(plugin_id);
        match self.finalize_transaction_cleanup(root, journal, true) {
            Ok(()) => cancelled,
            Err(cleanup_error) => cleanup_error,
        }
    }

    /// 回滚/中止前清理日志的辅助函数：保存当前阶段日志失败后仍尽力清理并保留挂起语义。
    fn cleanup_and_report_failure(
        &self,
        root: &Path,
        journal: &InstallJournal,
        original: ManagerError,
    ) -> ManagerError {
        match self.finalize_transaction_cleanup(root, journal, true) {
            Ok(()) => original,
            Err(cleanup_error) => cleanup_error,
        }
    }

    /// 确认当前没有挂起的失败回滚事务；存在时要求重新打开管理器完成恢复。
    fn ensure_journal_clear(&self) -> Result<(), ManagerError> {
        if self.has_pending_transaction() {
            return Err(ManagerError::new(
                ManagerErrorKind::TransactionPending,
                "check-transaction",
                "存在未恢复的安装事务；请重新打开插件管理器以重试恢复",
            ));
        }
        Ok(())
    }

    /// 读接口守卫：事务未确认或挂起时拒绝暴露活动注册、权限与未知数据位置。
    fn reject_pending_state(
        &self,
        state: &ManagerState,
        operation: &'static str,
    ) -> Result<(), ManagerError> {
        if state.journal_pending {
            return Err(ManagerError::new(
                ManagerErrorKind::TransactionPending,
                operation,
                "存在未确认或未恢复的安装事务；请重新打开插件管理器后再读取",
            ));
        }
        Ok(())
    }

    /// 获取操作锁，串行化所有会改变注册表或磁盘状态的动作。
    fn lock_op(&self) -> Result<MutexGuard<'_, ()>, ManagerError> {
        self.inner.op_lock.lock().map_err(|_| {
            ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                "lock-operation",
                "插件管理器操作锁已损坏",
            )
        })
    }

    /// 获取状态读锁，把锁中毒统一翻译为 StateCorrupt。
    fn read_state(&self) -> Result<RwLockReadGuard<'_, ManagerState>, ManagerError> {
        self.inner.state.read().map_err(|_| {
            ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                "read-state",
                "插件管理器内存状态锁已损坏",
            )
        })
    }

    /// 获取状态写锁，只在更新内存快照的极短阶段持有。
    fn write_state(&self) -> Result<RwLockWriteGuard<'_, ManagerState>, ManagerError> {
        self.inner.state.write().map_err(|_| {
            ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                "write-state",
                "插件管理器内存状态锁已损坏",
            )
        })
    }

    /// 通知生命周期端口活动命令集合已变化；通知失败不影响已提交事务。
    fn notify_commands_changed(&self) {
        let commands = self.active_commands();
        self.inner.lifecycle.commands_changed(&commands);
    }
}

/// 校验宿主配置：版本必须是规范 SemVer、官方发布者非空、保留 ID 合法、限额非零。
fn validate_config(config: &ManagerConfig) -> Result<(), ManagerError> {
    if parse_semver(&config.host_version).is_none() {
        return Err(ManagerError::new(
            ManagerErrorKind::InvalidInput,
            "validate-config",
            "宿主版本必须是规范 SemVer",
        ));
    }
    if config.official_publisher_id.trim().is_empty() || config.official_publisher_id.len() > 64 {
        return Err(ManagerError::new(
            ManagerErrorKind::InvalidInput,
            "validate-config",
            "官方发布者 ID 必须为 1-64 个字符",
        ));
    }
    for id in &config.official_plugin_ids {
        if !runba_contracts::is_plugin_id(id) {
            return Err(ManagerError::new(
                ManagerErrorKind::InvalidInput,
                "validate-config",
                "官方保留插件 ID 不符合 v1 规则",
            ));
        }
    }
    config.limits.validate()
}

/// 校验清单平台与宿主版本兼容性；不匹配在预检阶段即拒绝，不进入确认。
fn check_platform_and_host(
    manifest: &Manifest,
    config: &ManagerConfig,
) -> Result<(), ManagerError> {
    if !manifest.platforms.contains(&config.host_platform) {
        return Err(ManagerError::new(
            ManagerErrorKind::PlatformUnsupported,
            "check-compatibility",
            format!("插件清单不支持当前平台 {}", config.host_platform.as_str()),
        )
        .with_plugin(manifest.id.as_str()));
    }
    match is_host_compatible(manifest.min_host_version.as_str(), &config.host_version) {
        Some(true) => Ok(()),
        Some(false) => Err(ManagerError::new(
            ManagerErrorKind::HostIncompatible,
            "check-compatibility",
            format!(
                "插件要求宿主版本不低于 {}，当前宿主为 {}",
                manifest.min_host_version.as_str(),
                config.host_version
            ),
        )
        .with_plugin(manifest.id.as_str())),
        None => Err(ManagerError::new(
            ManagerErrorKind::InvalidInput,
            "check-compatibility",
            "宿主版本或最低宿主版本不是合法 SemVer",
        )),
    }
}

/// 检查来源权限与官方 ID 保护，返回需要提示但不阻断安装的警告。
///
/// 本地包不得接管官方保留 ID，也不得接管已由官方市场来源安装的同 ID 插件；市场包
/// 若声明官方保留 ID 则必须来自官方发布者。普通第三方本地更新允许，但提示来源切换。
fn check_source_authority(
    manifest: &Manifest,
    source: &SourceRecord,
    existing: Option<&PluginRecord>,
    config: &ManagerConfig,
) -> Result<Vec<String>, ManagerError> {
    let id = manifest.id.as_str();
    let reserved = config.official_plugin_ids.contains(id)
        || existing.is_some_and(|record| record.source.official);
    let mut warnings = Vec::new();
    match source.kind {
        SourceKind::Local => {
            if reserved {
                return Err(ManagerError::new(
                    ManagerErrorKind::OfficialIdTakeover,
                    "check-source-authority",
                    "本地文件不能接管官方保留 ID 或已由官方市场安装的同 ID 插件",
                )
                .with_plugin(id));
            }
            if let Some(record) = existing
                && record.source.kind == SourceKind::Market
            {
                warnings.push("当前安装来源为受信市场，本次确认将替换为本地来源".to_owned());
            }
        }
        SourceKind::Market => {
            if (reserved || source.official) && !source.official {
                return Err(ManagerError::new(
                    ManagerErrorKind::OfficialIdTakeover,
                    "check-source-authority",
                    "官方保留 ID 只能由可信目录中的官方发布者提供",
                )
                .with_plugin(id));
            }
        }
        SourceKind::MarketTest => {
            // 隔离测试快照允许验证原官方 ID 与签名，但绝不能降级替换已安装的正式官方来源。
            if existing.is_some_and(|record| record.source.official) {
                return Err(ManagerError::new(
                    ManagerErrorKind::OfficialIdTakeover,
                    "check-source-authority",
                    "正式官方来源插件不能被隔离测试快照替代",
                )
                .with_plugin(id));
            }
        }
    }
    Ok(warnings)
}

/// 从公开来源信息还原内部来源记录；仅用于本地来源确认复核，市场来源必须重新绑定。
fn source_record_from_info(info: &SourceInfo) -> SourceRecord {
    SourceRecord {
        kind: info.kind,
        origin: info.origin.clone(),
        official: info.official,
        publisher_id: info.publisher_id.clone(),
        publisher_name: info.publisher_name.clone(),
        catalog_sequence: info.catalog_sequence,
        catalog_digest: info.catalog_digest.clone(),
        download_sha256: info.download_sha256.clone(),
        download_size: info.download_size,
    }
}

/// 由清单权限生成真实展示信息，权限目录未知时拒绝而不是静默展示空说明。
fn build_permission_details(
    permissions: &[Permission],
) -> Result<Vec<PermissionDetail>, ManagerError> {
    let mut details = Vec::with_capacity(permissions.len());
    for permission in permissions {
        let text = permission.as_str();
        let (base, argument) = match text.split_once(':') {
            Some((base, argument)) => (base, Some(argument.to_owned())),
            None => (text, None),
        };
        let policy = permission_policy(base).ok_or_else(|| {
            ManagerError::new(
                ManagerErrorKind::InvalidPermission,
                "preflight",
                "清单包含权限目录之外的权限",
            )
        })?;
        details.push(PermissionDetail {
            permission: text.to_owned(),
            base: base.to_owned(),
            argument,
            grant: policy.grant,
            mediation: policy.mediation,
            description: policy.description.to_owned(),
        });
    }
    details.sort_by(|left, right| left.permission.cmp(&right.permission));
    Ok(details)
}

/// 计算新旧版本权限差异与曾经撤销项；首次安装时全部清单权限都列为新增。
fn build_permission_diff(manifest: &Manifest, existing: Option<&PluginRecord>) -> PermissionDiff {
    let new_permissions: BTreeSet<String> = manifest
        .permissions
        .iter()
        .map(|permission| permission.as_str().to_owned())
        .collect();
    let old_permissions = existing
        .map(PluginRecord::declared_permissions)
        .unwrap_or_default();
    let revoked = existing
        .map(|record| &record.authorization.revoked)
        .cloned()
        .unwrap_or_default();
    PermissionDiff {
        added: new_permissions
            .difference(&old_permissions)
            .cloned()
            .collect(),
        removed: old_permissions
            .difference(&new_permissions)
            .cloned()
            .collect(),
        unchanged: new_permissions
            .intersection(&old_permissions)
            .cloned()
            .collect(),
        previously_revoked: new_permissions.intersection(&revoked).cloned().collect(),
    }
}

/// 校验用户确认的权限集合必须与清单权限完全一致，防止漏传新增权限或夹带未知项。
fn validate_approval(
    manifest: &Manifest,
    approval: &InstallApproval,
) -> Result<BTreeSet<String>, ManagerError> {
    let required: BTreeSet<String> = manifest
        .permissions
        .iter()
        .map(|permission| permission.as_str().to_owned())
        .collect();
    let mut approved = BTreeSet::new();
    for permission in &approval.approved_permissions {
        if !approved.insert(permission.clone()) {
            return Err(ManagerError::new(
                ManagerErrorKind::PermissionsNotApproved,
                "confirm-install",
                format!("确认列表包含重复权限 {permission}"),
            ));
        }
    }
    if approved != required {
        let missing: Vec<&str> = required.difference(&approved).map(String::as_str).collect();
        let extra: Vec<&str> = approved.difference(&required).map(String::as_str).collect();
        let mut parts = Vec::new();
        if !missing.is_empty() {
            parts.push(format!("缺少 {}", missing.join(", ")));
        }
        if !extra.is_empty() {
            parts.push(format!("多出 {}", extra.join(", ")));
        }
        return Err(ManagerError::new(
            ManagerErrorKind::PermissionsNotApproved,
            "confirm-install",
            format!("确认的权限与清单不一致：{}", parts.join("；")),
        ));
    }
    Ok(approved)
}

/// 校验权限已由清单声明且属于 v1 权限目录。
fn validate_declared_permission(
    record: &PluginRecord,
    permission: &str,
) -> Result<(), ManagerError> {
    if !record
        .manifest
        .permissions
        .iter()
        .any(|declared| declared.as_str() == permission)
    {
        return Err(ManagerError::new(
            ManagerErrorKind::PermissionNotDeclared,
            "validate-permission",
            "权限未在清单中声明",
        )
        .with_plugin(&record.id));
    }
    let base = permission.split(':').next().unwrap_or(permission);
    if permission_policy(base).is_none() {
        return Err(ManagerError::new(
            ManagerErrorKind::InvalidPermission,
            "validate-permission",
            "权限不在 v1 权限目录中",
        )
        .with_plugin(&record.id));
    }
    Ok(())
}

/// 从活动插件记录派生命令列表；插件顺序与命令顺序保持清单顺序稳定。
fn collect_commands(plugins: &BTreeMap<String, PluginRecord>) -> Vec<RegisteredCommand> {
    let mut output = Vec::new();
    for record in plugins.values() {
        if record.state != PluginState::Active {
            continue;
        }
        for command in &record.manifest.commands {
            let permissions: Vec<String> = command
                .permissions
                .as_ref()
                .unwrap_or(&record.manifest.permissions)
                .iter()
                .map(|permission| permission.as_str().to_owned())
                .collect();
            output.push(RegisteredCommand {
                plugin_id: record.id.clone(),
                plugin_name: record.name.clone(),
                plugin_version: record.version.clone(),
                command_id: command.id.as_str().to_owned(),
                stable_key: format_stable_key(&record.manifest.id, &command.id),
                title: command.title.clone(),
                description: command.description.clone(),
                keywords: command.keywords.clone().unwrap_or_default(),
                accepts: command.accepts.clone(),
                mode: command.mode,
                permissions,
                actions: command.actions.clone(),
            });
        }
    }
    output
}

/// 构造未安装错误，统一带插件上下文。
fn not_installed(operation: &'static str, plugin_id: &str) -> ManagerError {
    ManagerError::new(
        ManagerErrorKind::NotInstalled,
        operation,
        "插件未安装或记录不存在",
    )
    .with_plugin(plugin_id)
}

/// 构造预检过期错误，要求调用方重新执行预检而不是继续使用旧确认。
fn stale_preflight(message: impl Into<String>) -> ManagerError {
    ManagerError::new(ManagerErrorKind::PreflightStale, "confirm-install", message)
}

/// 构造激活健康检查失败错误，附带插件 ID 供展示。
fn activation_error(plugin_id: &str, message: &str) -> ManagerError {
    ManagerError::new(
        ManagerErrorKind::ActivationFailed,
        "activation-health-check",
        message,
    )
    .with_plugin(plugin_id)
}

/// 构造回滚待恢复错误；调用方应提示重新打开管理器让日志恢复继续。
fn rollback_pending_error(plugin_id: &str, message: &str) -> ManagerError {
    ManagerError::new(
        ManagerErrorKind::RollbackPending,
        "confirm-install",
        message,
    )
    .with_plugin(plugin_id)
}
