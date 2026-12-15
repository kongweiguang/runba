// @author kongweiguang

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use runba_contracts::{Action, ActionKind, Icon, IconKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use runba_contracts::{AppId, ApplicationSource};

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
            LaunchTarget::WindowsStore { .. } => None,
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
}
