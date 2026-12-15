// @author kongweiguang

//! 插件中心的视图模型、状态与事件。
//!
//! 这里只放可克隆、可序列化或可直接渲染的数据，不触碰网络、磁盘或 GPUI；
//! 控制器、后台服务与视图共享这一份结构，避免界面从多处自行拼装来源和版本。

use std::path::{Path, PathBuf};

use runba_contracts::{CatalogPlugin, CatalogVersion, Manifest, Permission};

use runba_plugin_manager::{
    FailureInfo, PluginDetails, PluginState, PreflightReport, RecoveryReport, RetainedDataInfo,
    SourceInfo, SourceKind,
};
use serde::{Deserialize, Serialize};

use crate::backend::InstallMode;

/// 顶部搜索框查询过滤；分类作为独立状态保存在控制器里。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CenterTab {
    Discover,
    Installed,
    Updates,
    Category(String),
}

impl CenterTab {
    /// 输出稳定的页签标识，用于列表行/导航项的选中判断和诊断。
    pub fn key(&self) -> String {
        match self {
            Self::Discover => "discover".to_owned(),
            Self::Installed => "installed".to_owned(),
            Self::Updates => "updates".to_owned(),
            Self::Category(id) => format!("category:{id}"),
        }
    }

    /// 列表标题使用的中文名称；分类名由调用方传入映射结果。
    pub fn title(&self, category_name: Option<&str>) -> String {
        match self {
            Self::Discover => "发现".to_owned(),
            Self::Installed => "已安装".to_owned(),
            Self::Updates => "可更新".to_owned(),
            Self::Category(id) => category_name.unwrap_or(id).to_owned(),
        }
    }
}

/// 列表与详情共同展示的安装状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InstallStatus {
    NotInstalled,
    Installed,
    UpdateAvailable,
    Disabled,
    Failed,
}

impl InstallStatus {
    /// 列表行状态胶囊的短文案。
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInstalled => "可安装",
            Self::Installed => "已安装",
            Self::UpdateAvailable => "可更新",
            Self::Disabled => "已禁用",
            Self::Failed => "需修复",
        }
    }

    /// 详情主操作是否应当是“安装/更新”，而不是打开或修复。
    pub fn needs_install(self) -> bool {
        matches!(self, Self::NotInstalled | Self::UpdateAvailable)
    }
}

/// 一条插件列表项：同时携带可信目录条目、已安装详情和可操作目标版本。
///
/// 目录条目与已安装详情分开保留，界面才能明确区分“目录里的发布者/权限”与
/// “本机已安装版本/来源”；本地导入包没有目录条目时也能完整展示已装信息。
#[derive(Clone, Debug)]
pub struct PluginEntryView {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub publisher_name: Option<String>,
    pub publisher_id: Option<String>,
    pub official: bool,
    /// 是否来自显式隔离测试快照；为真时界面必须显示测试来源且禁止官方/已发布措辞。
    pub test_source: bool,
    pub categories: Vec<String>,
    pub icon_key: String,
    pub catalog: Option<CatalogPlugin>,
    pub target: Option<CatalogVersion>,
    pub installed: Option<PluginDetails>,
    pub status: InstallStatus,
    pub latest_version: Option<String>,
    pub installed_version: Option<String>,
    pub update_version: Option<String>,
}

impl PluginEntryView {
    /// 是否来自本地文件导入（已安装、无目录条目且来源确为本地）。
    pub fn local_only(&self) -> bool {
        self.catalog.is_none() && self.installed_is_local()
    }

    /// 已安装版本的来源信息；未安装返回目录来源或 None。
    pub fn installed_source(&self) -> Option<&SourceInfo> {
        self.installed
            .as_ref()
            .map(|details| &details.summary.source)
    }

    /// 已安装是否来自本地文件，用于详情中明确标注“本地来源”。
    pub fn installed_is_local(&self) -> bool {
        self.installed_source()
            .is_some_and(|source| source.kind == SourceKind::Local)
    }

    /// 已安装状态中文标签。
    pub fn installed_state_label(&self) -> Option<&'static str> {
        self.installed
            .as_ref()
            .map(|details| match details.summary.state {
                PluginState::Active => "已启用",
                PluginState::Disabled => "已禁用",
                PluginState::Failed => "需要修复",
            })
    }

    /// 已安装版本的最后失败信息，供详情展示真实原因与修复入口。
    pub fn last_failure(&self) -> Option<&FailureInfo> {
        self.installed
            .as_ref()
            .and_then(|details| details.summary.last_failure.as_ref())
    }

    /// 详情权限列表：更新/安装时展示目标版本权限，否则展示已装清单权限。
    ///
    /// 返回字符串权限名，描述与执行时机由详情渲染从契约权限目录派生，避免复制一份目录。
    pub fn permission_names(&self) -> Vec<String> {
        if let Some(target) = &self.target
            && (self
                .update_version
                .as_deref()
                .is_some_and(|version| version == target.version.as_str())
                || self.installed.is_none())
        {
            return target
                .permissions
                .iter()
                .map(|permission| permission.as_str().to_owned())
                .collect();
        }
        self.installed
            .as_ref()
            .map(|details| details.summary.authorization.declared.clone())
            .unwrap_or_default()
    }

    /// 详情展示的清单（优先已安装清单，其次目录版本只读字段组装不在此处做）。
    pub fn installed_manifest(&self) -> Option<&Manifest> {
        self.installed.as_ref().map(|details| &details.manifest)
    }

    /// 是否处于需要显示修复按钮的失败状态。
    pub fn is_failed(&self) -> bool {
        self.installed
            .as_ref()
            .is_some_and(|details| details.summary.state == PluginState::Failed)
    }
}

/// 目录版本权限展示描述，取自 P03 权限目录；未知权限回退到通用说明。
pub fn permission_description(permission: &str) -> String {
    let base = permission.split(':').next().unwrap_or(permission);
    match runba_contracts::permission_policy(base) {
        Some(policy) => policy.description.to_owned(),
        None => format!("按清单声明使用权限 {permission}"),
    }
}

/// 权限的授予时机与执行位置标签，供详情和确认弹层并排显示。
pub fn permission_policy_labels(permission: &str) -> (String, String) {
    let base = permission.split(':').next().unwrap_or(permission);
    match runba_contracts::permission_policy(base) {
        Some(policy) => {
            let grant = match policy.grant {
                runba_contracts::PermissionGrant::Install => "安装时确认",
                runba_contracts::PermissionGrant::Runtime => "首次使用授权",
            };
            let mediation = match policy.mediation {
                runba_contracts::PermissionMediation::Isolated => "隔离数据",
                runba_contracts::PermissionMediation::Host => "宿主受控通道",
                runba_contracts::PermissionMediation::User => "仅限你选择的内容",
                runba_contracts::PermissionMediation::Target => "仅限目标插件",
            };
            (grant.to_owned(), mediation.to_owned())
        }
        None => ("按清单声明".to_owned(), "受控通道".to_owned()),
    }
}

/// 权限集合转换辅助：把目录权限转成字符串列表并保持稳定顺序。
pub fn permission_names_from_contract(permissions: &[Permission]) -> Vec<String> {
    permissions
        .iter()
        .map(|permission| permission.as_str().to_owned())
        .collect()
}

/// 更新/安装确认弹层所需的数据；确认时直接把完整权限列表交给 P11。
#[derive(Clone, Debug)]
pub struct InstallConfirmation {
    pub preflight_id: String,
    pub report: PreflightReport,
    pub mode: InstallMode,
    pub local: bool,
}

/// 清除插件数据二次确认弹层数据；只有用户再次点击确认才会调用后台删除。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearDataConfirmation {
    pub plugin_id: String,
    pub plugin_name: String,
}

/// 提示条/浮层动作；界面点击后回到控制器或事件层执行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeAction {
    RefreshMarket,
    RetryInstall {
        plugin_id: String,
        version: Option<String>,
    },
    UsePlugin {
        plugin_id: String,
    },
    DismissRecovery,
}

/// 提示类别，决定颜色和图标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Success,
    Warning,
    Error,
}

/// 视图顶部/底部显示的提示，统一表达成功、取消、离线与失败恢复操作。
#[derive(Clone, Debug)]
pub struct Notice {
    pub kind: NoticeKind,
    pub title: String,
    pub message: String,
    pub action: Option<NoticeAction>,
    pub action_label: Option<String>,
}

impl Notice {
    /// 构造一条带可选动作的提示。
    pub fn new(
        kind: NoticeKind,
        title: impl Into<String>,
        message: impl Into<String>,
        action: Option<NoticeAction>,
        action_label: Option<&str>,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            message: message.into(),
            action,
            action_label: action_label.map(str::to_owned),
        }
    }
}

/// 后台任务类别，决定进度卡文案和是否允许取消。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Refresh,
    InstallPrepare,
    InstallConfirm,
    PluginAction,
}

/// 当前唯一进行中的后台任务视图；进度来自后台线程回传，不在 UI 线程估算。
#[derive(Clone, Debug)]
pub struct JobView {
    pub id: u64,
    pub kind: JobKind,
    pub plugin_id: Option<String>,
    pub plugin_name: String,
    pub stage: String,
    pub progress: f32,
    pub cancellable: bool,
}

impl JobView {
    /// 任务是否属于指定插件，供详情动作按钮显示“处理中”。
    pub fn targets(&self, plugin_id: &str) -> bool {
        self.plugin_id.as_deref() == Some(plugin_id)
    }

    /// 进度百分比（0–100）夹紧后的整数，用于进度条宽度与文案。
    pub fn percent(&self) -> u32 {
        self.progress.clamp(0.0, 100.0).round() as u32
    }
}

/// 卸载后保留的数据目录入口，供“清除数据”操作定位。
#[derive(Clone, Debug)]
pub struct RetentionEntry {
    pub info: RetainedDataInfo,
    pub name: String,
}

/// 插件中心事件：窗口/宿主据此关闭窗口、刷新启动器命令或立即使用插件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginCenterEvent {
    /// 返回启动器（顶栏返回按钮）。
    BackRequested,
    /// 关闭独立窗口（顶栏关闭按钮）。
    CloseRequested,
    /// 安装/更新/禁用/卸载/修复后通知宿主刷新命令注册与搜索结果。
    PluginsChanged { plugin_id: String },
    /// 安装/更新完成后请求立即使用插件。
    UsePlugin { plugin_id: String, version: String },
    /// 用户确认卸载某个插件（宿主可记录诊断，不要求动作）。
    Uninstalled { plugin_id: String },
}

/// 本地 `.runba` 打开队列上限；与桌面平台/运行时的打开请求上限保持一致，
/// 避免连续打开或外部 IPC 洪泛把插件中心内存拖成无界队列。
pub const MAX_QUEUED_LOCAL_IMPORTS: usize = 16;

/// 排队等待插件中心空闲后预检的本地包；只保留路径与展示名，不读取包内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedLocalImport {
    pub path: PathBuf,
    pub display_name: String,
}

impl QueuedLocalImport {
    /// 由路径派生稳定展示名；不把完整路径放入提示文案，避免界面泄露目录信息。
    pub fn from_path(path: PathBuf) -> Self {
        let display_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("本地插件包")
            .to_owned();
        Self { path, display_name }
    }

    /// 路径相等性用于入队去重与当前激活项比对，避免同一包重复排队或重复预检。
    pub fn matches_path(&self, path: &Path) -> bool {
        self.path == path
    }
}

/// 控制器对外暴露的完整只读快照，界面每次重绘直接消费。
#[derive(Clone, Debug)]
pub struct PluginCenterState {
    pub tab: CenterTab,
    pub query: String,
    pub selected_id: Option<String>,
    pub installed: Vec<PluginDetails>,
    pub retained: Vec<RetentionEntry>,
    pub catalog: Option<runba_plugin_manager::VerifiedCatalogSnapshot>,
    pub market: crate::backend::MarketStatusView,
    pub job: Option<JobView>,
    pub confirmation: Option<InstallConfirmation>,
    /// 清除插件数据二次确认；取消必须保持数据原样不动。
    pub clear_data_confirmation: Option<ClearDataConfirmation>,
    pub notice: Option<Notice>,
    pub recovery: Option<RecoveryReport>,
    pub drag_hover: bool,
    /// 忙碌期间暂存、空闲后按 FIFO 逐个预检的本地 `.runba` 队列。
    pub queued_local_imports: Vec<QueuedLocalImport>,
}

impl PluginCenterState {
    /// 构建空初始状态；后续由控制器填入后台缓存与已安装列表。
    pub fn empty() -> Self {
        Self {
            tab: CenterTab::Discover,
            query: String::new(),
            selected_id: None,
            installed: Vec::new(),
            retained: Vec::new(),
            catalog: None,
            market: crate::backend::MarketStatusView::default(),
            job: None,
            confirmation: None,
            clear_data_confirmation: None,
            notice: None,
            recovery: None,
            drag_hover: false,
            queued_local_imports: Vec::new(),
        }
    }

    /// 当前等待打开队列的长度；供视图提示和验收核对显式回执。
    pub fn queued_local_import_count(&self) -> usize {
        self.queued_local_imports.len()
    }
}

/// 市场缓存状态持久化的 JSON 结构；只包含契约允许的单调性字段与展示元数据。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedMarketState {
    pub schema_version: u32,
    pub last_sequence: u64,
    pub last_digest: String,
    pub fetched_at_unix_ms: u64,
    #[serde(default)]
    pub source_host: Option<String>,
    #[serde(default)]
    pub key_id_hex: Option<String>,
    /// 原子提交指针指向的版本化缓存代；旧版缓存无此字段时按根三件兼容读取。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_generation: Option<String>,
}
