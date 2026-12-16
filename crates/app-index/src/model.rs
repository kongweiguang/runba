// @author kongweiguang

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use runba_contracts::{Action, ActionKind, Icon, IconKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use runba_contracts::{AppId, ApplicationSource};

use crate::windows_settings::WindowsSettingsPage;

/// 当前索引快照格式版本；字段或校验规则变化时递增，旧版本损坏或过新快照
/// 都会保留原件并触发重建，避免静默误读。
pub const SNAPSHOT_VERSION: u32 = 1;
pub const SNAPSHOT_FORMAT: &str = "runba-app-index";
/// 快照文件名固定在 `StoragePaths::index_dir()` 下，属于可重建数据。
pub const SNAPSHOT_FILE_NAME: &str = "apps.v1.json";
const CORRUPT_BACKUP_FILE_NAME: &str = "apps.v1.json.corrupt";
const MAX_TITLE_CHARS: usize = 256;
const MAX_ARGUMENTS: usize = 16;
const MAX_ARGUMENT_CHARS: usize = 512;

/// 返回应用索引快照文件路径，供诊断、恢复界面和测试核对写入位置。
pub fn snapshot_file_path(paths: &runba_infrastructure::StoragePaths) -> PathBuf {
    paths.index_dir().join(SNAPSHOT_FILE_NAME)
}

pub(crate) fn corrupt_backup_path(paths: &runba_infrastructure::StoragePaths) -> PathBuf {
    paths.index_dir().join(CORRUPT_BACKUP_FILE_NAME)
}

/// 索引平台决定稳定 ID 前缀、路径归一键和启动目标语义；显式枚举便于在
/// 任意主机上测试三端纯规则，而不依赖当前编译目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IndexPlatform {
    Windows,
    MacOs,
    Linux,
}

impl IndexPlatform {
    /// 按编译目标选择平台规则，未知 Unix 变体按 Linux XDG 规则处理。
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::MacOs => "macos",
            Self::Linux => "linux",
        }
    }

    /// AppId 使用单字符平台前缀加完整 SHA-256 十六进制，长度 66，满足契约
    /// `^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$` 且不暴露任何路径信息。
    fn id_prefix(self) -> &'static str {
        match self {
            Self::Windows => "w",
            Self::MacOs => "m",
            Self::Linux => "l",
        }
    }
}

/// 真实启动目标。路径只在宿主内部保存，不进入协议；稳定 ID、去重和启动都
/// 以它和参数为准，展示名或快捷方式名称变化不会改变 ID。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum LaunchTarget {
    Program {
        path: PathBuf,
        /// Linux `.desktop` 的 `env KEY=VALUE` 前缀在启动时按结构化环境变量传入，
        /// 不拼接命令行；已知桌面提示变量在发现阶段剔除以便同目标去重。
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    MacBundle {
        path: PathBuf,
    },
    WindowsStore {
        app_user_model_id: String,
    },
    /// 内置 Windows 系统设置页面：只保存封闭白名单页面枚举，不保存任意
    /// `ms-settings:` URI；启动目标由枚举固定映射，快照无法注入协议或参数。
    #[serde(rename = "windows-settings")]
    WindowsSettings {
        page: WindowsSettingsPage,
    },
}

/// 图标来源描述，只记录定位信息，不读取图标内容；真正读取和写缓存发生在
/// `AppIndex::load_icon`，满足延迟加载与图标变化自动换缓存键的要求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum IconSource {
    File {
        path: PathBuf,
        /// Windows 图标资源索引可为负（按资源号），其余平台通常为空。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<i32>,
    },
    Theme {
        name: String,
        roots: Vec<PathBuf>,
    },
}

/// 发现阶段产生的候选应用；经过标题、参数和目标校验后才转成 `AppEntry`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub title: String,
    pub source: ApplicationSource,
    pub launch: LaunchTarget,
    pub arguments: Vec<String>,
    pub working_dir: Option<PathBuf>,
    pub icon: Option<IconSource>,
}

/// 公开给宿主的应用索引记录。字段私有，避免调用方绕过校验修改内部启动目标；
/// 搜索使用展示字段与稳定 ID，执行通过 `AppIndex::launch`/`reveal` 完成。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    pub(crate) id: AppId,
    pub(crate) title: String,
    pub(crate) source: ApplicationSource,
    pub(crate) launch: LaunchTarget,
    pub(crate) arguments: Vec<String>,
    pub(crate) working_dir: Option<PathBuf>,
    pub(crate) icon: Option<IconSource>,
}

impl AppEntry {
    /// 返回宿主内部稳定的不透明应用 ID；可直接写入契约动作的 `appId`。
    pub fn id(&self) -> &AppId {
        &self.id
    }

    /// 返回展示名称；发现阶段已确保非空、去首尾空白且不含控制字符。
    pub fn title(&self) -> &str {
        &self.title
    }

    /// 返回主来源，仅用于展示与诊断，不参与启动决策。
    pub fn source(&self) -> ApplicationSource {
        self.source
    }

    /// 返回快捷方式或桌面入口携带的结构化参数，供宿主搜索展示或调试；
    /// 插件不能读取它，启动时由宿主按 argv 传递。
    pub fn arguments(&self) -> &[String] {
        &self.arguments
    }

    /// 生成契约 v1 的应用图标引用；真实位图由宿主通过 `AppIndex::load_icon`
    /// 按需获取，协议中只传不透明的 `appId`。
    pub fn icon(&self) -> Icon {
        Icon {
            kind: IconKind::App,
            app_id: Some(self.id.clone()),
            handle: None,
            name: None,
        }
    }

    /// 生成宿主结果可用的 `launch-app` 主操作；参数在发现阶段已按契约限制
    /// 校验，因此这里总能构造出能通过 v1 校验的动作。
    pub fn launch_action(&self) -> Action {
        Action {
            kind: ActionKind::LaunchApp,
            app_id: Some(self.id.clone()),
            arguments: if self.arguments.is_empty() {
                None
            } else {
                Some(self.arguments.clone())
            },
            command_id: None,
            path: None,
            plugin_id: None,
            sensitive: None,
            text: None,
            url: None,
        }
    }

    /// 生成宿主结果的 `reveal-app` 附加操作，只暴露稳定 ID 不暴露路径。
    pub fn reveal_action(&self) -> Action {
        Action {
            kind: ActionKind::RevealApp,
            app_id: Some(self.id.clone()),
            arguments: None,
            command_id: None,
            path: None,
            plugin_id: None,
            sensitive: None,
            text: None,
            url: None,
        }
    }

    /// 仅供宿主“复制路径”等受控操作读取本地目标路径；Store 应用没有本地
    /// 路径返回 `None`，插件永远拿不到该返回值。
    pub fn target_path(&self) -> Option<&Path> {
        match &self.launch {
            LaunchTarget::Program { path, .. } | LaunchTarget::MacBundle { path } => Some(path),
            LaunchTarget::WindowsStore { .. } | LaunchTarget::WindowsSettings { .. } => None,
        }
    }

    /// 是否为内置 Windows 系统设置页条目；快照校验用它确保关闭系统发现时
    /// 不会恢复设置入口，搜索与测试也用它区分来源。
    pub(crate) fn is_windows_settings(&self) -> bool {
        matches!(self.launch, LaunchTarget::WindowsSettings { .. })
    }

    /// 判断条目是否属于搜索中可展示的真实应用：新扫描已在发现阶段过滤卸载器与
    /// 打包应用辅助程序，旧快照可能仍保留它们，搜索层用同一规则兜底，避免升级后
    /// 在后台刷新完成前短暂出现无关结果。
    pub fn is_searchable(&self) -> bool {
        !is_auxiliary_launch(&self.launch, self.source, &self.arguments)
    }

    /// 计算“同一应用”的展示去重键：真实启动目标、结构化环境与去掉来源说明类
    /// 参数后的有效参数。保留 profile、独立数据目录等有意义参数，避免合并不同
    /// 有效入口；不改变稳定 ID，固定、最近与历史仍按各自原始 AppId 恢复。
    pub fn dedup_key(&self) -> String {
        let platform = match self.id.as_str().as_bytes().first() {
            Some(b'm') => IndexPlatform::MacOs,
            Some(b'l') => IndexPlatform::Linux,
            _ => IndexPlatform::Windows,
        };
        let arguments = meaningful_arguments(&self.arguments);
        let argument_key = arguments.join("\u{1f}");
        match &self.launch {
            LaunchTarget::Program { path, env } => {
                let env_key = env
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join(";");
                format!(
                    "program:{}|env:{}|args:{}",
                    target_key_path(platform, path),
                    env_key,
                    argument_key
                )
            }
            LaunchTarget::MacBundle { path } => format!(
                "mac-bundle:{}|args:{}",
                target_key_path(platform, path),
                argument_key
            ),
            LaunchTarget::WindowsStore { app_user_model_id } => format!(
                "store:{}|args:{}",
                app_user_model_id.to_ascii_lowercase(),
                argument_key
            ),
            LaunchTarget::WindowsSettings { page } => {
                format!("windows-settings:{}", page.slug())
            }
        }
    }

    /// 校验快照或发现候选构造出的记录，防止损坏快照绕过 ID 规则或注入畸形
    /// 参数；校验失败按损坏快照处理并重建，而不是把不可信记录交给执行层。
    pub(crate) fn validate(&self, platform: IndexPlatform) -> bool {
        if !is_valid_app_id(self.id.as_str()) || !is_valid_title(&self.title) {
            return false;
        }
        if !validate_launch_arguments(&self.arguments) {
            return false;
        }
        if let Some(dir) = &self.working_dir
            && !is_absolute_path(dir, platform)
        {
            return false;
        }
        if !match &self.launch {
            LaunchTarget::Program { path, env } => {
                is_absolute_path(path, platform)
                    && env.iter().all(|(key, value)| {
                        !key.is_empty()
                            && key
                                .chars()
                                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                            && !value.chars().any(char::is_control)
                    })
            }
            LaunchTarget::MacBundle { path } => {
                platform == IndexPlatform::MacOs && is_absolute_path(path, platform)
            }
            LaunchTarget::WindowsStore { app_user_model_id } => {
                platform == IndexPlatform::Windows
                    && !app_user_model_id.is_empty()
                    && app_user_model_id.len() <= 256
                    && !app_user_model_id.chars().any(char::is_control)
            }
            // 系统设置页是封闭枚举目标，只允许内置系统入口来源，禁止携带
            // 参数或工作目录，避免外部数据经由索引/启动参数注入 explorer 协议命令。
            LaunchTarget::WindowsSettings { .. } => {
                platform == IndexPlatform::Windows
                    && self.source == ApplicationSource::StartMenu
                    && self.arguments.is_empty()
                    && self.working_dir.is_none()
            }
        } {
            return false;
        }
        if let Some(icon) = &self.icon
            && !match icon {
                IconSource::File { path, .. } => is_absolute_path(path, platform),
                IconSource::Theme { name, roots } => {
                    platform == IndexPlatform::Linux
                        && !name.is_empty()
                        && !name.contains('/')
                        && !name.contains('\\')
                        && !name.contains("..")
                        && roots.iter().all(|root| is_absolute_path(root, platform))
                }
            }
        {
            return false;
        }
        let expected = stable_id(platform, &self.launch, &self.arguments);
        expected == self.id
    }
}

impl Candidate {
    /// 将候选转为可持久化记录；标题与参数不合法时返回 `None`，由合并逻辑计入
    /// 跳过数量，避免单个畸形快捷方式中断整次扫描。
    pub(crate) fn into_entry(self, platform: IndexPlatform) -> Option<AppEntry> {
        let title = sanitize_title(&self.title)?;
        if !validate_launch_arguments(&self.arguments) || !target_alive(&self.launch) {
            return None;
        }
        let id = stable_id(platform, &self.launch, &self.arguments);
        let entry = AppEntry {
            id,
            title,
            source: self.source,
            launch: self.launch,
            arguments: self.arguments,
            working_dir: self.working_dir,
            icon: self.icon,
        };
        if entry.validate(platform) {
            Some(entry)
        } else {
            None
        }
    }
}

/// 判断参数是否只在描述快捷方式/启动入口的来源，而非改变应用行为：例如
/// `--scene=desktop`、`--source-shortcut-location=start-menu`、`/from=desktop_shortcut`。
/// 只有键名属于来源/场景类且值明确是菜单、桌面或快捷方式标记时才忽略，避免
/// 把 profile、数据目录等有效参数误判成噪声。
fn is_launch_provenance_argument(argument: &str) -> bool {
    let trimmed = argument.trim();
    let stripped = trimmed
        .trim_start_matches("--")
        .trim_start_matches('/')
        .trim_start_matches('-');
    let Some((key, value)) = stripped.split_once('=') else {
        return false;
    };
    let key = key.trim().to_ascii_lowercase().replace('_', "-");
    if !matches!(
        key.as_str(),
        "scene"
            | "source-shortcut-location"
            | "shortcut-location"
            | "launch-source"
            | "launched-from"
            | "from"
    ) {
        return false;
    }
    let value = value.trim().to_ascii_lowercase().replace('_', "-");
    !value.is_empty()
        && [
            "start-menu",
            "startmenu",
            "desktop",
            "taskbar",
            "shortcut",
            "explorer",
            "shell",
        ]
        .iter()
        .any(|token| value.contains(token))
}

/// 只保留会改变应用入口语义的参数；来源说明类参数仅用于系统自带快捷方式
/// 记录是从桌面还是开始菜单启动，不构成用户可区分的第二个应用。
fn meaningful_arguments(arguments: &[String]) -> Vec<&str> {
    arguments
        .iter()
        .map(String::as_str)
        .filter(|argument| !is_launch_provenance_argument(argument))
        .collect()
}

/// 可执行文件名是否明显是卸载器：精确名称、Inno/NSIS 的 `uninsNNN` 或
/// `*Uninstall`/`*Uninstaller` 后缀。像 `UninstallTool` 这类独立卸载工具不会
/// 命中后缀规则，避免把用户主动安装的工具一并过滤。
fn is_uninstaller_executable(stem: &str) -> bool {
    if matches!(
        stem,
        "uninstall" | "uninstaller" | "uninst" | "uninstall64" | "uninstaller64"
    ) {
        return true;
    }
    if let Some(rest) = stem.strip_prefix("unins")
        && !rest.is_empty()
        && rest.chars().all(|ch| ch.is_ascii_digit())
    {
        return true;
    }
    ["uninstall", "uninstaller", "uninst"]
        .iter()
        .any(|suffix| stem.ends_with(suffix))
}

/// 参数中带有卸载标记（如 `--uninstall`、`--mod=uninstall`、`/uninstall`）
/// 说明该快捷方式承载的是卸载动作而不是应用主入口。
fn is_uninstall_argument(argument: &str) -> bool {
    argument.trim().to_ascii_lowercase().contains("uninstall")
}

/// 判断 App Paths 中常见但不应作为用户应用展示的辅助程序文件名：更新器、
/// 帮助进程、崩溃报告、服务/代理、安装器和系统诊断工具。只在 App Paths
/// 来源使用，避免误伤开始菜单里用户主动保留的同名快捷方式。
fn looks_like_auxiliary_executable(stem: &str) -> bool {
    const MARKERS: &[&str] = &[
        "helper",
        "askpass",
        "uninstall",
        "uninst",
        "unins0",
        "updater",
        "update",
        "crash",
        "service",
        "server",
        "daemon",
        "proxy",
        "messagehost",
        "packaging",
        "diag",
        "licensemanager",
        "make-data-folder",
        "installer",
        "agent",
    ];
    if MARKERS.iter().any(|marker| stem.contains(marker)) {
        return true;
    }
    matches!(
        stem,
        "unopkg" | "setup" | "install" | "tabtip" | "wab" | "wabmig" | "dfshim" | "fsquirt"
    )
}

/// 判断程序是否位于由包管理器维护的目录；这些目录里的 App Paths 项多为
/// Store/打包应用的别名或辅助可执行文件，用户可见入口由 AppsFolder 统一枚举。
fn is_package_managed_path(path: &Path) -> bool {
    let lowered = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    lowered.contains("\\windowsapps\\") || lowered.contains("\\windows\\systemapps\\")
}

/// 统一的发现阶段过滤规则：卸载器、卸载动作参数、MSI 卸载命令以及 App Paths
/// 中的打包辅助程序都不进入索引；旧快照里的同类条目由 `is_searchable` 兜底。
fn is_auxiliary_launch(
    launch: &LaunchTarget,
    source: ApplicationSource,
    arguments: &[String],
) -> bool {
    let LaunchTarget::Program { path, .. } = launch else {
        return false;
    };
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if is_uninstaller_executable(&stem) || arguments.iter().any(|arg| is_uninstall_argument(arg)) {
        return true;
    }
    if stem == "msiexec"
        && arguments.iter().any(|arg| {
            matches!(
                arg.trim().to_ascii_lowercase().as_str(),
                "/x" | "-x" | "/uninstall"
            )
        })
    {
        return true;
    }
    source == ApplicationSource::AppPaths
        && (is_package_managed_path(path) || looks_like_auxiliary_executable(&stem))
}

/// 发现候选版本过滤入口，供合并阶段在计算稳定 ID 前跳过污染项并计入 skipped。
pub(crate) fn candidate_is_auxiliary(candidate: &Candidate) -> bool {
    is_auxiliary_launch(&candidate.launch, candidate.source, &candidate.arguments)
}

/// 来源优先级数字越小越优先；同一真实目标被多个来源发现时保留命名最贴近
/// 用户预期的入口，同时保持不同来源稳定 ID 完全相同。
fn source_rank(source: ApplicationSource) -> u8 {
    match source {
        ApplicationSource::StartMenu => 0,
        ApplicationSource::Desktop => 1,
        ApplicationSource::UserDirectory => 2,
        ApplicationSource::Applications => 3,
        ApplicationSource::LaunchServices => 4,
        ApplicationSource::AppPaths => 5,
        ApplicationSource::Store => 6,
        ApplicationSource::XdgData => 7,
        ApplicationSource::Flatpak => 8,
    }
}

/// 判断新候选是否应替换同 ID 的已有记录：先比来源优先级，再比小写标题与
/// 原标题，保证去重结果不依赖目录遍历顺序或哈希表迭代顺序。
pub(crate) fn candidate_rank(candidate: &AppEntry, existing: &AppEntry) -> bool {
    let candidate_key = (
        source_rank(candidate.source),
        candidate.title.to_lowercase(),
        candidate.title.clone(),
    );
    let existing_key = (
        source_rank(existing.source),
        existing.title.to_lowercase(),
        existing.title.clone(),
    );
    candidate_key < existing_key
}

/// 目标是否仍然可启动：本地程序必须是普通文件，macOS 应用包必须是目录，
/// Store 应用没有本地路径可探测，始终视为可解析（失败由启动阶段给出原因）。
pub(crate) fn target_alive(target: &LaunchTarget) -> bool {
    match target {
        LaunchTarget::Program { path, .. } => path.is_file(),
        LaunchTarget::MacBundle { path } => path.is_dir(),
        LaunchTarget::WindowsStore { app_user_model_id } => !app_user_model_id.is_empty(),
        LaunchTarget::WindowsSettings { .. } => true,
    }
}

/// 计算不透明稳定 ID：材料包含平台、目标类型、归一键与完整参数列表，但不
/// 包含来源、展示名或磁贴顺序，因此同一真实目标跨来源去重后 ID 不变。
pub(crate) fn stable_id(
    platform: IndexPlatform,
    target: &LaunchTarget,
    arguments: &[String],
) -> AppId {
    let mut material = String::with_capacity(128);
    material.push_str("runba-app-id-v1\n");
    material.push_str(platform.as_str());
    material.push('\n');
    match target {
        LaunchTarget::Program { path, env } => {
            material.push_str("program\n");
            material.push_str(&target_key_path(platform, path));
            material.push_str("\nenv\n");
            for (key, value) in env {
                let _ = write!(material, "{}={};", key, value);
            }
        }
        LaunchTarget::MacBundle { path } => {
            material.push_str("mac-bundle\n");
            material.push_str(&target_key_path(platform, path));
        }
        LaunchTarget::WindowsStore { app_user_model_id } => {
            material.push_str("windows-store\n");
            material.push_str(&app_user_model_id.to_ascii_lowercase());
        }
        LaunchTarget::WindowsSettings { page } => {
            material.push_str("windows-settings\n");
            material.push_str(page.slug());
        }
    }
    material.push_str("\nargs\n");
    for argument in arguments {
        let _ = write!(material, "{}:{}", argument.chars().count(), argument);
    }
    let digest = Sha256::digest(material.as_bytes());
    let mut hex = String::with_capacity(66);
    hex.push_str(platform.id_prefix());
    hex.push(':');
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    AppId(hex)
}

/// 归一键路径：Windows 忽略大小写并统一反斜杠，macOS/Linux 保持大小写；
/// 只做词法规范化而不解析符号链接，避免系统升级切换链接目标导致历史丢失。
fn target_key_path(platform: IndexPlatform, path: &Path) -> String {
    let raw = path.to_string_lossy();
    match platform {
        IndexPlatform::Windows => raw.replace('/', "\\").to_ascii_lowercase(),
        IndexPlatform::MacOs | IndexPlatform::Linux => raw.into_owned(),
    }
}

/// 校验 AppId 满足契约 v1 的字符集与长度（1–128），不依赖 regex 包。
pub(crate) fn is_valid_app_id(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || value.chars().count() > 128 {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-'))
}

/// 把展示名称清洗为契约允许的标题：控制字符替换为空格、去首尾空白、截断到
/// 256 字符；全部为空白时返回 `None`，避免产生空标题条目。
pub(crate) fn sanitize_title(raw: &str) -> Option<String> {
    let replaced: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = replaced.trim();
    if trimmed.is_empty() {
        return None;
    }
    let shortened: String = trimmed.chars().take(MAX_TITLE_CHARS).collect();
    let result = shortened.trim_end().to_owned();
    if result.is_empty() || !is_valid_title(&result) {
        None
    } else {
        Some(result)
    }
}

fn is_valid_title(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= MAX_TITLE_CHARS
        && !value.chars().any(char::is_control)
}

/// 启动参数必须与契约 `launch-app.arguments` 保持一致：最多 16 项、每项
/// 1–512 字符且不含控制字符，确保生成的动作可以直接通过 v1 校验。
pub(crate) fn validate_launch_arguments(arguments: &[String]) -> bool {
    arguments.len() <= MAX_ARGUMENTS && arguments.iter().all(|argument| is_valid_argument(argument))
}

pub(crate) fn is_valid_argument(argument: &str) -> bool {
    !argument.is_empty()
        && argument.chars().count() <= MAX_ARGUMENT_CHARS
        && !argument.chars().any(char::is_control)
}

/// 词法绝对路径规范化。自行按目标平台分隔符处理而不是依赖当前主机的
/// `Path::is_absolute`，这样在 Windows 主机上也能验证 macOS/Linux 规则。
pub(crate) fn normalize_absolute_path(raw: &str, platform: IndexPlatform) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let trimmed = trimmed
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(trimmed)
        .trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    match platform {
        IndexPlatform::Windows => normalize_windows_path(trimmed),
        IndexPlatform::MacOs | IndexPlatform::Linux => normalize_posix_path(trimmed),
    }
}

fn normalize_windows_path(raw: &str) -> Option<PathBuf> {
    let unified = raw.replace('/', "\\");
    let (prefix, rest) = if unified.len() >= 2 && unified.as_bytes()[1] == b':' {
        let drive = unified.as_bytes()[0];
        if !drive.is_ascii_alphabetic() {
            return None;
        }
        if unified.as_bytes().get(2) != Some(&b'\\') {
            return None;
        }
        (format!("{}:", &unified[..1]), &unified[3..])
    } else {
        let rest = unified.strip_prefix("\\\\")?;
        let mut parts = rest.splitn(3, '\\');
        let server = parts.next().filter(|value| !value.is_empty())?;
        let share = parts.next().filter(|value| !value.is_empty())?;
        let remainder = parts.next().unwrap_or("");
        (format!("\\\\{server}\\{share}"), remainder)
    };
    let mut segments = Vec::new();
    for segment in rest.split('\\') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut result = prefix;
    for segment in &segments {
        result.push('\\');
        result.push_str(segment);
    }
    if segments.is_empty() && !result.starts_with("\\\\") {
        result.push('\\');
    }
    Some(PathBuf::from(result))
}

fn normalize_posix_path(raw: &str) -> Option<PathBuf> {
    if !raw.starts_with('/') {
        return None;
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        Some(PathBuf::from("/"))
    } else {
        Some(PathBuf::from(format!("/{}", segments.join("/"))))
    }
}

/// 按目标平台判断已存储路径是否绝对；Windows 路径在非 Windows 主机上按
/// 盘符或 UNC 形态识别，用于跨平台快照校验与三端纯规则测试。
pub(crate) fn is_absolute_path(path: &Path, platform: IndexPlatform) -> bool {
    let text = path.to_string_lossy();
    match platform {
        IndexPlatform::Windows => {
            let bytes = text.as_bytes();
            (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/'))
                || text.starts_with("\\\\")
        }
        IndexPlatform::MacOs | IndexPlatform::Linux => text.starts_with('/'),
    }
}

/// 展开 Windows 快捷方式里的 `%VAR%` 环境变量；仅用于把快捷方式记录解析为
/// 真实启动目标，变量缺失时保留原样并由目标存在性校验淘汰坏入口。
pub(crate) fn expand_windows_env(raw: &str, vars: &BTreeMap<String, String>) -> String {
    let mut output = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '%'
            && let Some(end) = chars[index + 1..].iter().position(|ch| *ch == '%')
        {
            let name: String = chars[index + 1..index + 1 + end].iter().collect();
            if !name.is_empty()
                && let Some(value) = lookup_var_ci(vars, &name)
            {
                output.push_str(value);
                index += end + 2;
                continue;
            }
        }
        output.push(chars[index]);
        index += 1;
    }
    output
}

/// Windows 环境变量大小写不敏感；先按原键查，再按大写查，避免重复建索引。
pub(crate) fn lookup_var_ci<'a>(
    vars: &'a BTreeMap<String, String>,
    key: &str,
) -> Option<&'a String> {
    vars.get(key)
        .or_else(|| vars.get(&key.to_ascii_uppercase()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use runba_contracts::{
        ActionKind, IconKind, ItemId, ResultItem, ResultKind, ResultSource, validate_action,
        validate_result_item,
    };

    fn program(path: &str) -> LaunchTarget {
        LaunchTarget::Program {
            path: PathBuf::from(path),
            env: BTreeMap::new(),
        }
    }

    /// 稳定 ID 必须满足契约 AppId 格式、不暴露路径、忽略 Windows 大小写，
    /// 并对参数敏感，确保同一真实目标的不同参数入口不会被错误合并。
    #[test]
    fn stable_id_is_opaque_valid_and_argument_sensitive() {
        let lower = stable_id(
            IndexPlatform::Windows,
            &program(r"c:\program files\app\app.exe"),
            &[],
        );
        let upper = stable_id(
            IndexPlatform::Windows,
            &program(r"C:\Program Files\App\APP.EXE"),
            &[],
        );
        assert_eq!(lower, upper);
        assert!(is_valid_app_id(lower.as_str()));
        assert!(lower.as_str().starts_with("w:"));
        assert_eq!(lower.as_str().len(), 66);
        assert!(!lower.as_str().to_ascii_lowercase().contains("program"));
        assert!(!lower.as_str().contains('/'));

        let with_args = stable_id(
            IndexPlatform::Windows,
            &program(r"C:\Program Files\App\APP.EXE"),
            &["--profile".to_owned(), "2".to_owned()],
        );
        assert_ne!(lower, with_args);
        let other_args = stable_id(
            IndexPlatform::Windows,
            &program(r"C:\Program Files\App\APP.EXE"),
            &["--profile".to_owned(), "3".to_owned()],
        );
        assert_ne!(with_args, other_args);

        let linux_a = stable_id(IndexPlatform::Linux, &program("/usr/bin/app"), &[]);
        let linux_b = stable_id(IndexPlatform::Linux, &program("/usr/bin/App"), &[]);
        assert_ne!(linux_a, linux_b);
        assert!(linux_a.as_str().starts_with("l:"));
        let mac = stable_id(
            IndexPlatform::MacOs,
            &LaunchTarget::MacBundle {
                path: PathBuf::from("/Applications/Test.app"),
            },
            &[],
        );
        assert!(mac.as_str().starts_with("m:"));
        let store = stable_id(
            IndexPlatform::Windows,
            &LaunchTarget::WindowsStore {
                app_user_model_id: "Contoso.App_123!App".to_owned(),
            },
            &[],
        );
        let store_lower = stable_id(
            IndexPlatform::Windows,
            &LaunchTarget::WindowsStore {
                app_user_model_id: "contoso.app_123!app".to_owned(),
            },
            &[],
        );
        assert_eq!(store, store_lower);
    }

    /// 生成的应用记录必须能直接通过 P03 冻结的 v1 动作与结果条目校验，
    /// 保证搜索层拿着 AppEntry 就能构造合法主操作和附加定位操作。
    #[cfg(windows)]
    #[test]
    fn entry_actions_validate_against_v1_contract() {
        let env = crate::test_support::TestEnv::new("p07-model-contract");
        let target = env.root().join("test.exe");
        std::fs::write(&target, b"placeholder").expect("写目标占位");
        let entry = Candidate {
            title: "Test App".to_owned(),
            source: ApplicationSource::StartMenu,
            launch: LaunchTarget::Program {
                path: target.clone(),
                env: BTreeMap::new(),
            },
            arguments: vec!["--profile".to_owned(), "work".to_owned()],
            working_dir: None,
            icon: None,
        }
        .into_entry(IndexPlatform::Windows)
        .expect("合法候选应转为条目");
        let launch = entry.launch_action();
        assert_eq!(launch.kind, ActionKind::LaunchApp);
        validate_action(&launch).expect("启动动作应通过 v1 校验");
        let reveal = entry.reveal_action();
        assert_eq!(reveal.kind, ActionKind::RevealApp);
        validate_action(&reveal).expect("定位动作应通过 v1 校验");
        assert_eq!(entry.icon().kind, IconKind::App);
        assert_eq!(entry.icon().app_id.as_ref(), Some(entry.id()));
        assert_eq!(entry.target_path(), Some(target.as_path()));

        let item = ResultItem {
            id: ItemId(format!("app:{}", entry.id())),
            kind: ResultKind::Application,
            title: entry.title().to_owned(),
            subtitle: None,
            icon: Some(entry.icon()),
            source: ResultSource::AppIndex,
            application_source: Some(entry.source()),
            plugin: None,
            r#match: None,
            primary_action: launch,
            actions: Some(vec![reveal]),
        };
        validate_result_item(&item).expect("应用结果条目应通过 v1 校验");
    }

    /// 标题和参数按契约清洗/拒绝：控制字符不得进入展示文本，超长参数、
    /// 空参数或含控制字符的参数不能生成可能被插件协议拒绝的动作。
    #[test]
    fn titles_and_arguments_reject_contract_violations() {
        assert_eq!(
            sanitize_title("  Box\u{7}Name \n"),
            Some("Box Name".to_owned())
        );
        assert_eq!(sanitize_title(" \t\n "), None);
        let long = "字".repeat(300);
        let short = sanitize_title(&long).expect("超长标题截断");
        assert_eq!(short.chars().count(), 256);
        assert!(is_valid_title(&short));

        assert!(validate_launch_arguments(&[]));
        assert!(!validate_launch_arguments(&["".to_owned()]));
        assert!(!validate_launch_arguments(&["a\nb".to_owned()]));
        assert!(!validate_launch_arguments(&["x".repeat(513)]));
        assert!(!validate_launch_arguments(&vec!["a".to_owned(); 17]));
        assert!(validate_launch_arguments(&vec!["a".to_owned(); 16]));

        let missing = Candidate {
            title: "Missing".to_owned(),
            source: ApplicationSource::StartMenu,
            launch: program(r"C:\definitely\missing\runba-p07-test.exe"),
            arguments: Vec::new(),
            working_dir: None,
            icon: None,
        };
        assert!(missing.into_entry(IndexPlatform::Windows).is_none());
    }

    /// 三端路径规范化只做词法清洗：Windows 统一分隔符并识别盘符/UNC，
    /// POSIX 保留大小写与根路径，相对路径一律拒绝。
    #[test]
    fn path_normalization_handles_three_platform_rules() {
        assert_eq!(
            normalize_absolute_path(
                r#" "C:/Program Files/./App/../App/app.exe " "#,
                IndexPlatform::Windows
            ),
            Some(PathBuf::from(r"C:\Program Files\App\app.exe"))
        );
        assert_eq!(
            normalize_absolute_path(r"\\server\share\dir\app.exe", IndexPlatform::Windows),
            Some(PathBuf::from(r"\\server\share\dir\app.exe"))
        );
        assert!(normalize_absolute_path(r"relative\app.exe", IndexPlatform::Windows).is_none());
        assert_eq!(
            normalize_absolute_path("/usr//bin/../bin/app", IndexPlatform::Linux),
            Some(PathBuf::from("/usr/bin/app"))
        );
        assert!(normalize_absolute_path("usr/bin/app", IndexPlatform::Linux).is_none());
        assert!(is_absolute_path(
            Path::new(r"C:\App"),
            IndexPlatform::Windows
        ));
        assert!(is_absolute_path(
            Path::new("/Applications"),
            IndexPlatform::MacOs
        ));
        assert!(!is_absolute_path(
            Path::new(r"C:\App"),
            IndexPlatform::MacOs
        ));
    }

    /// 快捷方式环境变量展开忽略大小写并保留未知变量原文，避免错误吞掉路径。
    #[test]
    fn windows_env_expansion_is_case_insensitive() {
        let mut vars = BTreeMap::new();
        vars.insert("PROGRAMFILES".to_owned(), r"C:\Program Files".to_owned());
        assert_eq!(
            expand_windows_env(r"%ProgramFiles%\App\app.exe", &vars),
            r"C:\Program Files\App\app.exe"
        );
        assert_eq!(
            expand_windows_env(r"%UNKNOWN%\app.exe", &vars),
            r"%UNKNOWN%\app.exe"
        );
        let _ = lookup_var_ci(&vars, "programfiles");
    }

    /// 来源说明参数只识别场景/来源键与菜单、桌面、快捷方式取值；
    /// profile、数据目录等会改变入口语义的参数必须保留为有效参数。
    #[test]
    fn launch_provenance_arguments_are_narrowly_classified() {
        for argument in [
            "--scene=desktop",
            "--scene=startmenu",
            "--source-shortcut-location=start-menu",
            "--source-shortcut-location=desktop",
            "/from=desktop_shortcut",
            "/from=startmenu",
        ] {
            assert!(is_launch_provenance_argument(argument), "{argument}");
        }
        for argument in [
            "--profile=work",
            "--user-data-dir=C:\\data",
            "--scene=editor",
            "/from=2026-01-01",
            "--source-shortcut-location=network-share",
            "--incognito",
        ] {
            assert!(!is_launch_provenance_argument(argument), "{argument}");
        }
    }

    /// 同目标、同有效参数但仅来源参数不同的两个入口必须得到相同去重键，
    /// 稳定 ID 仍保留各自参数；不同 profile 或不同目标不得合并。
    #[test]
    fn dedup_key_strips_provenance_but_keeps_meaningful_arguments_and_targets() {
        let env = crate::test_support::TestEnv::new("p07-dedup-key");
        let target = env.root().join("weixin.exe");
        let other = env.root().join("weixin-work.exe");
        std::fs::write(&target, b"placeholder").expect("写目标占位");
        std::fs::write(&other, b"placeholder").expect("写第二目标占位");
        let platform = IndexPlatform::current();
        let candidate = |title: &str, path: &Path, args: &[&str]| {
            Candidate {
                title: title.to_owned(),
                source: ApplicationSource::StartMenu,
                launch: program(path.to_string_lossy().as_ref()),
                arguments: args.iter().map(|value| (*value).to_owned()).collect(),
                working_dir: None,
                icon: None,
            }
            .into_entry(platform)
            .expect("有效候选")
        };
        let start = candidate("微信", &target, &["--scene=startmenu"]);
        let desktop = candidate("微信", &target, &["--scene=desktop"]);
        assert_eq!(start.dedup_key(), desktop.dedup_key());
        assert_ne!(start.id(), desktop.id(), "稳定 ID 保留各自原始参数");
        let profile = candidate("微信", &target, &["--profile=work"]);
        assert_ne!(start.dedup_key(), profile.dedup_key());
        let other_target = candidate("微信", &other, &["--scene=startmenu"]);
        assert_ne!(start.dedup_key(), other_target.dedup_key());
    }

    /// 系统设置页目标只来自封闭白名单枚举：稳定 ID 与去重键按页面唯一，
    /// 不暴露路径，禁止参数/工作目录，且仅 Windows 平台有效；篡改语义字段
    /// 后校验必须失败，防止快照绕过启动约束。
    #[test]
    fn windows_settings_entries_are_closed_validated_and_parameter_free() {
        let mut keys = std::collections::BTreeSet::new();
        for &page in WindowsSettingsPage::ALL {
            let entry = Candidate {
                title: page.title().to_owned(),
                source: ApplicationSource::StartMenu,
                launch: LaunchTarget::WindowsSettings { page },
                arguments: Vec::new(),
                working_dir: None,
                icon: None,
            }
            .into_entry(IndexPlatform::Windows)
            .expect("白名单设置页应可构造");
            assert!(entry.target_path().is_none());
            assert!(entry.launch_action().arguments.is_none());
            assert!(entry.dedup_key().starts_with("windows-settings:"));
            assert!(keys.insert(entry.dedup_key()), "不同设置页去重键必须不同");
            assert!(entry.id().as_str().starts_with("w:"));
            assert!(entry.validate(IndexPlatform::Windows));
            assert!(!entry.validate(IndexPlatform::Linux));

            let mut with_args = entry.clone();
            with_args.arguments = vec!["--evil".to_owned()];
            with_args.id = stable_id(
                IndexPlatform::Windows,
                &with_args.launch,
                &with_args.arguments,
            );
            assert!(!with_args.validate(IndexPlatform::Windows));

            let mut with_dir = entry;
            with_dir.working_dir = Some(PathBuf::from(r"C:\\Windows"));
            assert!(!with_dir.validate(IndexPlatform::Windows));
        }
        let wifi = Candidate {
            title: "无线网络".to_owned(),
            source: ApplicationSource::StartMenu,
            launch: LaunchTarget::WindowsSettings {
                page: WindowsSettingsPage::NetworkWifi,
            },
            arguments: Vec::new(),
            working_dir: None,
            icon: None,
        }
        .into_entry(IndexPlatform::Windows)
        .expect("无线网络条目");
        assert_eq!(wifi.dedup_key(), "windows-settings:network-wifi");
    }

    /// 卸载器按可执行文件名、卸载参数和 MSI /x 识别；独立卸载工具与普通应用
    /// 不被误杀；App Paths 的打包目录与辅助进程被过滤，旧快照可用 is_searchable 兜底。
    #[test]
    fn uninstallers_helpers_and_legitimate_tools_are_classified() {
        for stem in [
            "uninstall",
            "uninstaller",
            "uninst",
            "unins000",
            "wemeetuninstall",
            "sangforcsclientuninstaller",
        ] {
            assert!(is_uninstaller_executable(stem), "{stem}");
        }
        for stem in ["uninstalltool", "weixin", "code", "notepad"] {
            assert!(!is_uninstaller_executable(stem), "{stem}");
        }
        let env = crate::test_support::TestEnv::new("p07-auxiliary-filter");
        let target = env.root().join("app.exe");
        std::fs::write(&target, b"placeholder").expect("写目标占位");
        let make = |title: &str, path: &Path, args: &[&str], source: ApplicationSource| Candidate {
            title: title.to_owned(),
            source,
            launch: program(path.to_string_lossy().as_ref()),
            arguments: args.iter().map(|value| (*value).to_owned()).collect(),
            working_dir: None,
            icon: None,
        };
        let uninstaller_path = env.root().join("Uninstall.exe");
        std::fs::write(&uninstaller_path, b"placeholder").expect("写卸载器占位");
        let uninstaller = make(
            "卸载微信",
            &uninstaller_path,
            &[],
            ApplicationSource::StartMenu,
        );
        assert!(candidate_is_auxiliary(&uninstaller));
        let uninstall_arg = make(
            "卸载向日葵远程控制",
            &target,
            &["--mod=uninstall"],
            ApplicationSource::StartMenu,
        );
        assert!(candidate_is_auxiliary(&uninstall_arg));
        let uninstall_tool = make(
            "Uninstall Tool",
            &env.root().join("UninstallTool.exe"),
            &[],
            ApplicationSource::StartMenu,
        );
        assert!(!candidate_is_auxiliary(&uninstall_tool));
        let helper = make(
            "iCloudPasswordsExtensionHelper",
            &env.root().join("iCloudPasswordsExtensionHelper.exe"),
            &[],
            ApplicationSource::AppPaths,
        );
        assert!(candidate_is_auxiliary(&helper));
        let packaged = make(
            "claude-ssh-askpass",
            &PathBuf::from(r"C:\Program Files\WindowsApps\Claude\claude-ssh-askpass.exe"),
            &[],
            ApplicationSource::AppPaths,
        );
        assert!(candidate_is_auxiliary(&packaged));
        let real_app_path = make(
            "Magpie",
            &env.root().join("magpie.exe"),
            &[],
            ApplicationSource::AppPaths,
        );
        assert!(!candidate_is_auxiliary(&real_app_path));
        let entry = uninstaller
            .clone()
            .into_entry(IndexPlatform::current())
            .expect("条目可构造，供旧快照兜底判断");
        assert!(!entry.is_searchable());
        let real = make(
            "微信",
            &target,
            &["--scene=startmenu"],
            ApplicationSource::StartMenu,
        )
        .into_entry(IndexPlatform::current())
        .expect("真实应用");
        assert!(real.is_searchable());
    }
}
