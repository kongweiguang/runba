// @author kongweiguang

//! 插件管理器的公开数据模型与生命周期端口。
//!
//! 这些类型是 P12/P13 运行时、P14 CLI 与 P16 插件中心共同消费的稳定接口：
//! 预检报告只展示已校验的真实权限与来源；确认回执与权限快照以持久化记录为准；
//! 运行时描述符把路径、清单、权限和命名空间一次交给运行时，避免调用方自行拼接路径。

use std::collections::BTreeSet;
use std::path::PathBuf;

use runba_contracts::{
    Action, CommandMode, ContextKind, Manifest, PermissionGrant, PermissionMediation, Platform,
    PluginId, Runtime,
};
use serde::{Deserialize, Serialize};

use crate::catalog::VerifiedCatalogSnapshot;
use crate::error::{FailureInfo, ManagerError};

/// 官方插件仓库默认发布者 ID；可信目录中该发布者发布的 ID 视为官方保留。
pub const DEFAULT_OFFICIAL_PUBLISHER_ID: &str = "runba";

/// 首发六款官方插件的保留 ID；宿主可通过配置追加或覆盖，但不会自动解除已识别官方 ID 的保护。
pub const DEFAULT_OFFICIAL_PLUGIN_IDS: &[&str] = &[
    "runba.calculator",
    "runba.code-helper",
    "runba.password",
    "runba.json-editor",
    "runba.qrcode",
    "runba.clipboard",
];

/// `.runba` 包预检与解包的资源上限。
///
/// 默认值覆盖首发插件及常见资源包，又限制内存峰值与解压炸弹；所有限额在读取前按
/// 中央目录声明值拒绝，并在实际流式解压时再次计数，不能只依赖 ZIP 自报大小。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageLimits {
    pub max_package_bytes: u64,
    pub max_unpacked_bytes: u64,
    pub max_file_bytes: u64,
    pub max_manifest_bytes: u64,
    pub max_entries: usize,
    pub max_path_len: usize,
}

impl Default for PackageLimits {
    /// 默认 64 MiB 包体、128 MiB 总解压、32 MiB 单文件、256 KiB 清单与 1024 条目。
    fn default() -> Self {
        Self {
            max_package_bytes: 64 * 1024 * 1024,
            max_unpacked_bytes: 128 * 1024 * 1024,
            max_file_bytes: 32 * 1024 * 1024,
            max_manifest_bytes: 256 * 1024,
            max_entries: 1024,
            max_path_len: 200,
        }
    }
}

impl PackageLimits {
    /// 校验配置限额非零且清单上限不超过单文件上限，避免出现无法满足的组合。
    pub fn validate(&self) -> Result<(), ManagerError> {
        if self.max_package_bytes == 0
            || self.max_unpacked_bytes == 0
            || self.max_file_bytes == 0
            || self.max_manifest_bytes == 0
            || self.max_entries == 0
            || self.max_path_len == 0
        {
            return Err(ManagerError::new(
                crate::error::ManagerErrorKind::InvalidInput,
                "validate-limits",
                "包大小、解压、条目和路径上限必须大于 0",
            ));
        }
        if self.max_manifest_bytes > self.max_file_bytes {
            return Err(ManagerError::new(
                crate::error::ManagerErrorKind::InvalidInput,
                "validate-limits",
                "清单大小上限不能超过单文件上限",
            ));
        }
        Ok(())
    }
}

/// 管理器配置：宿主版本、平台、官方保留 ID 与包限额。
///
/// 平台与宿主版本显式配置而不是在每次预检时读取全局状态，便于测试跨平台规则和
/// 宿主升级流程；默认值取当前编译目标和工作区版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerConfig {
    pub host_version: String,
    pub host_platform: Platform,
    pub official_publisher_id: String,
    pub official_plugin_ids: BTreeSet<String>,
    pub limits: PackageLimits,
}

impl Default for ManagerConfig {
    /// 与同批构建的桌面宿主共享版本，避免独立插件桥对最低宿主版本作出不同判断。
    fn default() -> Self {
        Self {
            host_version: env!("CARGO_PKG_VERSION").to_owned(),
            host_platform: current_platform(),
            official_publisher_id: DEFAULT_OFFICIAL_PUBLISHER_ID.to_owned(),
            official_plugin_ids: DEFAULT_OFFICIAL_PLUGIN_IDS
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            limits: PackageLimits::default(),
        }
    }
}

/// 返回当前编译目标对应的契约平台枚举。
pub fn current_platform() -> Platform {
    if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::Macos
    } else {
        Platform::Linux
    }
}

/// 包来源类别：本地文件与经签名快照绑定的市场包必须明确区分，不能互相冒充。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    Local,
    Market,
    /// 显式隔离测试快照来源：保留 P03 原 ID/签名，可安装原官方 ID，但永不标记为官方发布。
    MarketTest,
}

impl SourceKind {
    /// 输出稳定小写标识，供报告和诊断引用。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Market => "market",
            Self::MarketTest => "market-test",
        }
    }
}

/// 预检报告、回执和列表共同展示的来源信息。
///
/// 本地来源只保留文件名，不把用户完整路径写入序列化报告或持久记录；市场来源记录
/// 目录序号、摘要和下载摘要，确认时据此复核来源未变化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceInfo {
    pub kind: SourceKind,
    pub origin: String,
    pub official: bool,
    pub publisher_id: Option<String>,
    pub publisher_name: Option<String>,
    pub catalog_sequence: Option<u64>,
    pub catalog_digest: Option<String>,
    pub download_sha256: Option<String>,
    pub download_size: Option<u64>,
}

/// 一条真实清单权限的展示信息，来自 P03 权限目录而非本地猜测。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDetail {
    pub permission: String,
    pub base: String,
    pub argument: Option<String>,
    pub grant: PermissionGrant,
    pub mediation: PermissionMediation,
    pub description: String,
}

/// 新旧版本之间的权限差异；首次安装时 added 等于全部清单权限。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub unchanged: Vec<String>,
    pub previously_revoked: Vec<String>,
}

/// 已通过 ZIP 与清单检查的包摘要信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageDigest {
    pub sha256: String,
    pub size: u64,
    pub file_count: usize,
    pub unpacked_size: u64,
}

/// 预检时已安装插件的只读摘要，用于确认前检测状态变化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExistingPluginSummary {
    pub version: String,
    pub state: PluginState,
    pub source_kind: SourceKind,
    pub official: bool,
}

/// 安装预检报告：确认界面的唯一依据，也是确认令牌绑定内容的可读副本。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreflightReport {
    pub preflight_id: String,
    pub manifest: Manifest,
    pub package: PackageDigest,
    pub source: SourceInfo,
    pub permissions: Vec<PermissionDetail>,
    pub permission_diff: PermissionDiff,
    pub existing: Option<ExistingPluginSummary>,
    pub required_approval: Vec<String>,
    pub warnings: Vec<String>,
    pub created_at_unix_ms: u64,
}

/// 用户确认安装/更新时提交的授权信息。
///
/// approved_permissions 必须与清单权限集合完全一致：多传或漏传都拒绝，这样新增权限
/// 必须由界面显式带回，不能通过空数组或旧权限列表静默跳过差异确认。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallApproval {
    pub approved_permissions: Vec<String>,
}

impl InstallApproval {
    /// 按清单权限生成完整确认，供 CLI 与测试在已展示全部权限后显式确认。
    pub fn all(manifest: &Manifest) -> Self {
        Self {
            approved_permissions: manifest
                .permissions
                .iter()
                .map(|permission| permission.as_str().to_owned())
                .collect(),
        }
    }
}

/// 插件生命周期状态：只有 Active 会注册命令并允许权限检查通过。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginState {
    Active,
    Disabled,
    Failed,
}

impl PluginState {
    /// 输出稳定状态字符串，供报告与诊断使用。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
            Self::Failed => "failed",
        }
    }
}

/// 持久化的授权与运行时授权快照。
///
/// install_approved 记录安装/更新确认时批准的权限集合；runtime_granted 记录首次使用
/// 授权；revoked 优先级最高，必须显式重新授权才会移除。effective_granted 只在插件
/// Active 时计算，禁用、失败或未启用运行时不授予任何能力。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationSnapshot {
    pub plugin_id: String,
    pub plugin_version: String,
    pub declared: Vec<String>,
    pub install_approved: Vec<String>,
    pub runtime_granted: Vec<String>,
    pub revoked: Vec<String>,
    pub effective_granted: Vec<String>,
    pub effective: bool,
    pub epoch: u64,
}

impl AuthorizationSnapshot {
    /// 判断某个精确权限当前是否生效；通配网络权限由 has_network_permission 判断。
    pub fn has_permission(&self, permission: &str) -> bool {
        self.effective_granted.iter().any(|item| item == permission)
    }
}

/// 安装/更新成功回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallReceipt {
    pub plugin_id: String,
    pub version: String,
    pub previous_version: Option<String>,
    pub state: PluginState,
    pub install_dir: PathBuf,
    pub data_dir: PathBuf,
    pub source: SourceInfo,
    pub authorization: AuthorizationSnapshot,
    pub health_checked: bool,
    pub committed_at_unix_ms: u64,
}

/// 插件列表项摘要，供 P16 插件中心与 P10 搜索消费。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub state: PluginState,
    pub source: SourceInfo,
    pub authorization: AuthorizationSnapshot,
    pub install_dir: PathBuf,
    pub data_dir: PathBuf,
    pub last_failure: Option<FailureInfo>,
    pub installed_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

/// 单个插件的完整信息，含经过契约校验的清单副本。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginDetails {
    pub summary: PluginSummary,
    pub manifest: Manifest,
}

/// 运行时直接消费的激活描述符：路径、清单、权限与命名空间一次给全。
///
/// P12/P13 不应自行从插件 ID 拼接路径或猜测权限；resolve_plugin_runtime 只在插件
/// Active 时返回，并把 P06 约定的设置/存储命名空间一并带出。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeDescriptor {
    pub plugin_id: String,
    pub plugin_name: String,
    pub version: String,
    pub runtime: Runtime,
    pub root_dir: PathBuf,
    pub entry_path: Option<PathBuf>,
    pub instant_entry_path: Option<PathBuf>,
    pub icon_path: Option<PathBuf>,
    pub manifest: Manifest,
    pub source: SourceInfo,
    pub data_dir: PathBuf,
    pub settings_namespace: String,
    pub storage_namespace: String,
    pub authorization: AuthorizationSnapshot,
}

/// 注册给搜索/命令面板的命令条目，由活动插件的已确认清单生成。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegisteredCommand {
    pub plugin_id: String,
    pub plugin_name: String,
    pub plugin_version: String,
    pub command_id: String,
    pub stable_key: String,
    pub title: String,
    pub description: Option<String>,
    pub keywords: Vec<String>,
    pub accepts: Vec<ContextKind>,
    pub mode: CommandMode,
    pub permissions: Vec<String>,
    pub actions: Option<Vec<Action>>,
}

/// 停止插件实例的原因；生命周期端口据此撤销订阅、授权与旧代次回调。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StopReason {
    Disabled,
    Updated,
    Uninstalled,
    PermissionRevoked,
    Repair,
    ActivationFailed,
    HostShutdown,
    Manual,
}

impl StopReason {
    /// 输出稳定原因字符串，供生命周期实现记录与测试断言。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Updated => "updated",
            Self::Uninstalled => "uninstalled",
            Self::PermissionRevoked => "permission-revoked",
            Self::Repair => "repair",
            Self::ActivationFailed => "activation-failed",
            Self::HostShutdown => "host-shutdown",
            Self::Manual => "manual",
        }
    }
}

/// 生命周期端口返回的错误；只保留单行原因，不携带插件数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleError {
    message: String,
}

impl LifecycleError {
    /// 构造生命周期错误；原因由运行时实现提供，管理器会清洗后写入诊断。
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: crate::error::sanitize_single_line(&message.into()),
        }
    }

    /// 返回单行原因。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for LifecycleError {
    /// 直接输出单行原因，避免上层再包一层前缀导致诊断膨胀。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LifecycleError {}

/// 运行时/宿主提供给管理器的生命周期端口。
///
/// stop_instance 必须在返回 Ok 前真正停止该插件所有实例并撤销订阅、指令、临时能力与
/// 资源，保证旧实例的迟到回调被运行时拒绝；check_health 是首次激活的额外运行时
/// 健康检查，只有返回 Ok 才确认新版本。两个回调都在管理器操作锁内被调用，因此实现
/// 不得再次调用会改变管理器状态的接口，可以只读查询权限/描述符。
pub trait PluginLifecycle: Send + Sync {
    /// 停止插件实例；默认实现无实例可停，返回成功。
    fn stop_instance(&self, plugin_id: &str, reason: StopReason) -> Result<(), LifecycleError> {
        let _ = (plugin_id, reason);
        Ok(())
    }

    /// 运行时健康检查；默认实现不加载代码，仅依赖管理器的静态文件与摘要校验。
    fn check_health(&self, activation: &RuntimeDescriptor) -> Result<(), LifecycleError> {
        let _ = activation;
        Ok(())
    }

    /// 活动命令集合变化通知；只做通知，失败不能回滚已提交事务，因此不返回错误。
    fn commands_changed(&self, commands: &[RegisteredCommand]) {
        let _ = commands;
    }
}

/// 默认生命周期实现：没有运行时接入时只做静态检查，停止操作视为无实例可停。
#[derive(Debug, Default)]
pub struct NoopLifecycle;

impl PluginLifecycle for NoopLifecycle {}

/// 事务恢复报告的动作类别。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RecoveryOutcome {
    RolledBack {
        plugin_id: String,
        attempted_version: String,
        restored_version: Option<String>,
    },
    ActivationMarkedFailed {
        plugin_id: String,
        attempted_version: String,
    },
    BeforeSwitchCleaned {
        plugin_id: String,
        attempted_version: String,
    },
    CommitFinalized {
        plugin_id: String,
        version: String,
    },
}

/// 打开管理器时发现并处理未完成事务的报告。
///
/// 恢复只依据落盘日志与权威注册表状态；报告保留给 P16 展示“上次安装被中断，已回滚/
/// 需修复”，不能把恢复成功误报成安装成功。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryReport {
    pub txn_id: String,
    pub outcome: RecoveryOutcome,
    pub detail: String,
}

/// 卸载结果：默认保留插件数据，clear 操作单独调用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UninstallReport {
    pub plugin_id: String,
    pub version: String,
    pub data_retained: bool,
    pub data_dir: PathBuf,
}

/// 显式清理插件数据的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataClearReport {
    pub plugin_id: String,
    pub removed: bool,
    pub data_dir: PathBuf,
}

/// 保留数据目录的摘要项，供卸载后清理界面列出。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetainedDataInfo {
    pub plugin_id: String,
    pub installed: bool,
    pub data_dir: PathBuf,
}

/// 宿主退出时批量停止插件实例的报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownReport {
    pub stopped: Vec<String>,
    pub failures: Vec<ShutdownFailure>,
}

/// 单个插件退出停止失败项，保留原因供宿主继续清理剩余插件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownFailure {
    pub plugin_id: String,
    pub message: String,
}

/// 包来源：本地文件或经签名目录快照验证的市场文件。
///
/// 市场源必须在预检前已通过 verify_catalog_snapshot 验签与契约校验；管理器不会信任
/// 调用方临时拼出的摘要，确认时会再次从快照条目核对包摘要和清单一致性。
#[derive(Debug, Clone)]
pub enum PackageSource {
    Local {
        path: PathBuf,
    },
    Market {
        path: PathBuf,
        snapshot: VerifiedCatalogSnapshot,
    },
    /// 隔离测试快照来源；与原市场来源共用完整摘要/清单校验，但持久化身份为非官方测试来源。
    MarketTest {
        path: PathBuf,
        snapshot: VerifiedCatalogSnapshot,
    },
}

impl PackageSource {
    /// 构造本地文件来源；未匹配可信目录的包一律走此路径并被标记为本地来源。
    pub fn local(path: impl Into<PathBuf>) -> Self {
        Self::Local { path: path.into() }
    }

    /// 构造市场来源；快照必须是 verify_catalog_snapshot 成功后的结果对象。
    pub fn market(path: impl Into<PathBuf>, snapshot: VerifiedCatalogSnapshot) -> Self {
        Self::Market {
            path: path.into(),
            snapshot,
        }
    }

    /// 构造隔离测试快照来源；只供显式隔离测试模式使用，独立持久化身份避免重启后冒充正式官方来源。
    pub fn market_test(path: impl Into<PathBuf>, snapshot: VerifiedCatalogSnapshot) -> Self {
        Self::MarketTest {
            path: path.into(),
            snapshot,
        }
    }

    /// 返回实际包文件路径，预检与确认复核都从同一路径重新读取并计算摘要。
    pub fn path(&self) -> &PathBuf {
        match self {
            Self::Local { path } | Self::Market { path, .. } | Self::MarketTest { path, .. } => {
                path
            }
        }
    }
}

/// 确认与持久化共用的内部授权记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub(crate) struct StoredAuthorization {
    pub install_approved: BTreeSet<String>,
    pub runtime_granted: BTreeSet<String>,
    pub revoked: BTreeSet<String>,
    pub epoch: u64,
    /// 实例绑定代次；仅真正新增权限时保留原值，其余失效事件必须提升。
    ///
    /// 该字段与公开 `epoch` 分离：`epoch` 每次权限变更都递增，保证脚本/描述符/
    /// 资源按最新授权代次核验；但存活 NSH 面板只在同一绑定代次内继续调用，
    /// 撤销后重授、禁用重启、版本切换、停止与重装都会提升此值，旧令牌不能复活。
    #[serde(default)]
    pub binding_epoch: u64,
}

impl StoredAuthorization {
    /// 读取可用的实例绑定代次；兼容旧注册表时以当前授权 epoch 作为下界。
    pub(crate) fn effective_binding_epoch(&self) -> u64 {
        if self.binding_epoch == 0 {
            self.epoch
        } else {
            self.binding_epoch
        }
    }

    /// 新增授权：推进授权 epoch；只有真正新增（非恢复已撤销权限）才保留绑定代次。
    ///
    /// 撤销后重新授予属于安全边界变化，必须再次推进绑定代次，使撤销窗口内
    /// 已打开的实例也失效；不能只靠权限集合超集或先前撤销记录推断连续性。
    pub(crate) fn grant_at(&mut self, epoch: u64, restores_revoked: bool) {
        if restores_revoked {
            self.binding_epoch = epoch;
            self.epoch = epoch;
            return;
        }
        if self.binding_epoch == 0 {
            self.binding_epoch = self.epoch;
        }
        self.epoch = epoch;
    }

    /// 失效操作同时推进授权 epoch 与实例绑定代次，立即拒绝旧实例令牌。
    pub(crate) fn invalidate_at(&mut self, epoch: u64) {
        self.epoch = epoch;
        self.binding_epoch = epoch;
    }

    /// 按当前状态与清单权限计算对外快照；被禁用或失败时不授予任何有效权限。
    pub(crate) fn snapshot(
        &self,
        plugin_id: &str,
        plugin_version: &str,
        manifest: &Manifest,
        active: bool,
    ) -> AuthorizationSnapshot {
        let declared: BTreeSet<String> = manifest
            .permissions
            .iter()
            .map(|permission| permission.as_str().to_owned())
            .collect();
        let mut effective_granted = Vec::new();
        if active {
            for permission in &declared {
                if !self.install_approved.contains(permission) || self.revoked.contains(permission)
                {
                    continue;
                }
                let base = permission.split(':').next().unwrap_or(permission);
                let runtime_scoped = runba_contracts::permission_policy(base)
                    .is_some_and(|policy| policy.grant == PermissionGrant::Runtime);
                if runtime_scoped && !self.runtime_granted.contains(permission) {
                    continue;
                }
                effective_granted.push(permission.clone());
            }
        }
        effective_granted.sort();
        AuthorizationSnapshot {
            plugin_id: plugin_id.to_owned(),
            plugin_version: plugin_version.to_owned(),
            declared: declared.into_iter().collect(),
            install_approved: self.install_approved.iter().cloned().collect(),
            runtime_granted: self.runtime_granted.iter().cloned().collect(),
            revoked: self.revoked.iter().cloned().collect(),
            effective_granted,
            effective: active,
            epoch: self.epoch,
        }
    }
}

/// 持久化的包来源记录；不保存用户完整本地路径，只保留可展示文件名与市场身份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SourceRecord {
    pub kind: SourceKind,
    pub origin: String,
    pub official: bool,
    pub publisher_id: Option<String>,
    pub publisher_name: Option<String>,
    pub catalog_sequence: Option<u64>,
    pub catalog_digest: Option<String>,
    pub download_sha256: Option<String>,
    pub download_size: Option<u64>,
}

impl SourceRecord {
    /// 转为公开来源信息，保证预检、回执和列表展示同一份来源字段。
    pub(crate) fn info(&self) -> SourceInfo {
        SourceInfo {
            kind: self.kind,
            origin: self.origin.clone(),
            official: self.official,
            publisher_id: self.publisher_id.clone(),
            publisher_name: self.publisher_name.clone(),
            catalog_sequence: self.catalog_sequence,
            catalog_digest: self.catalog_digest.clone(),
            download_sha256: self.download_sha256.clone(),
            download_size: self.download_size,
        }
    }
}

/// 判断插件 ID 是否符合 v1 稳定 ID 规则，供公开接口提前拒绝路径型输入。
pub(crate) fn validate_plugin_id(plugin_id: &str) -> Result<PluginId, ManagerError> {
    if !runba_contracts::is_plugin_id(plugin_id) {
        return Err(ManagerError::new(
            crate::error::ManagerErrorKind::InvalidInput,
            "validate-plugin-id",
            "插件 ID 必须符合 v1 反向域名规则",
        ));
    }
    Ok(PluginId(plugin_id.to_owned()))
}
