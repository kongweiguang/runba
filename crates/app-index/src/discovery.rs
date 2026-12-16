// @author kongweiguang

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use runba_contracts::ApplicationSource;
use sha2::{Digest, Sha256};

use crate::config::IndexConfig;
use crate::desktop_entry::{DesktopFileInput, DesktopOptions, plan_desktop_files};
use crate::error::IndexError;
use crate::model::{AppEntry, Candidate, IndexPlatform, candidate_rank, target_alive};
use crate::{macos, shortcut};

const MAX_SCAN_FILES: usize = 10_000;
const MAX_DESKTOP_BYTES: u64 = 256 * 1024;

/// 发现根类型决定文件遍历与解析方式；所有类型都在任意主机编译，便于用隔离
/// 临时目录验证三端规则，而真正系统来源只按当前平台计划构建。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SourceRootKind {
    WindowsShortcuts,
    DesktopEntries,
    AppBundles,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceRoot {
    pub kind: SourceRootKind,
    pub path: PathBuf,
    pub source: ApplicationSource,
    pub recursive: bool,
    /// 仅 Linux XDG/Flatpak/Snap 标准目录为真：按桌面文件 ID 先到先得，
    /// 高优先级目录中的 Hidden/无效条目也会屏蔽低优先级同名入口。
    pub overrides_ids: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RootScan {
    pub items: Vec<RootScanItem>,
    pub skipped: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct RootScanItem {
    pub desktop_id: Option<String>,
    pub candidate: Option<Candidate>,
}

/// 一次索引实例使用的发现计划：来源根、平台纯规则变量与非文件系统来源开关。
/// 计划只存在内存中，不随快照持久化，避免把用户环境变量写进磁盘数据。
#[derive(Debug, Clone)]
pub(crate) struct DiscoveryPlan {
    pub platform: IndexPlatform,
    pub roots: Vec<SourceRoot>,
    /// 是否启用当前平台标准系统来源；为 false 时只扫描自定义目录。
    /// 该标志写入索引快照并在冷启动时核对，防止旧空快照或不同来源计划
    /// 被误当作当前计划的完整结果而跳过本机应用重建。
    pub include_system_sources: bool,
    pub windows_app_paths: bool,
    pub windows_store: bool,
    /// 内置 Windows 设置页面入口开关：与系统来源总开关同生共死，
    /// 自定义目录/隔离模式不会读取或注入系统设置页。
    pub windows_settings: bool,
    pub macos_launch_services: bool,
    pub locale: Option<String>,
    pub desktop_environments: Vec<String>,
    pub vars: BTreeMap<String, String>,
}

impl DiscoveryPlan {
    /// 按当前平台从配置与环境构造计划；自定义目录必须在计划阶段校验绝对
    /// 路径，系统环境变量缺失只跳过对应来源而不失败。
    pub(crate) fn for_current(config: &IndexConfig) -> Result<Self, IndexError> {
        let custom = config.normalized_custom_directories()?;
        let platform = IndexPlatform::current();
        let vars = capture_env(platform);
        // 仅自定义目录模式不查询系统已知文件夹，保证隔离测试与便携模式
        // 连 Shell 路径解析都不触发，只触碰用户显式给出的目录。
        let known = if config.includes_system_sources() {
            platform_known_folders()
        } else {
            BTreeMap::new()
        };
        Ok(Self::from_inputs(
            platform,
            config.includes_system_sources(),
            custom,
            vars,
            &known,
        ))
    }

    pub(crate) fn from_inputs(
        platform: IndexPlatform,
        include_system: bool,
        custom: Vec<PathBuf>,
        vars: BTreeMap<String, String>,
        known: &BTreeMap<&'static str, PathBuf>,
    ) -> Self {
        let roots = pure_roots(platform, include_system, &vars, known, &custom);
        let locale = locale_from_vars(&vars);
        let desktop_environments = desktop_environments_from_vars(&vars);
        Self {
            platform,
            roots,
            include_system_sources: include_system,
            windows_app_paths: include_system && platform == IndexPlatform::Windows,
            windows_store: include_system && platform == IndexPlatform::Windows,
            windows_settings: include_system && platform == IndexPlatform::Windows,
            macos_launch_services: include_system && platform == IndexPlatform::MacOs,
            locale,
            desktop_environments,
            vars,
        }
    }
}

fn capture_env(platform: IndexPlatform) -> BTreeMap<String, String> {
    let keys: &[&str] = match platform {
        IndexPlatform::Windows => &[
            "APPDATA",
            "PROGRAMDATA",
            "USERPROFILE",
            "PUBLIC",
            "LOCALAPPDATA",
            "SYSTEMROOT",
            "WINDIR",
            "PATH",
            "PROGRAMFILES",
            "ProgramFiles(x86)",
        ],
        IndexPlatform::MacOs | IndexPlatform::Linux => &[
            "HOME",
            "PATH",
            "LANG",
            "LC_ALL",
            "LC_MESSAGES",
            "XDG_DATA_HOME",
            "XDG_DATA_DIRS",
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_DESKTOP",
        ],
    };
    let mut vars = BTreeMap::new();
    for key in keys {
        if let Some(value) = std::env::var_os(key) {
            let value = value.to_string_lossy().into_owned();
            if value.is_empty() {
                continue;
            }
            if platform == IndexPlatform::Windows {
                vars.insert(key.to_ascii_uppercase(), value);
            } else {
                vars.insert((*key).to_owned(), value);
            }
        }
    }
    vars
}

fn platform_known_folders() -> BTreeMap<&'static str, PathBuf> {
    #[cfg(windows)]
    {
        crate::windows::known_folders()
    }
    #[cfg(not(windows))]
    {
        BTreeMap::new()
    }
}

/// 语言标签只取 LC_ALL/LC_MESSAGES/LANG 的主干（如 `zh_CN`），忽略 C/POSIX
/// 与编码后缀，供 `.desktop` 本地化 Name 选择。
pub(crate) fn locale_from_vars(vars: &BTreeMap<String, String>) -> Option<String> {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(raw) = vars
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            let without_modifier = raw.split('@').next().unwrap_or(raw);
            let base = without_modifier
                .split('.')
                .next()
                .unwrap_or(without_modifier);
            if base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
                continue;
            }
            if !base.is_empty() {
                return Some(base.to_owned());
            }
        }
    }
    None
}

fn desktop_environments_from_vars(vars: &BTreeMap<String, String>) -> Vec<String> {
    let mut result = Vec::new();
    for key in ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP"] {
        if let Some(raw) = vars.get(key) {
            for item in raw.split(':') {
                let item = item.trim();
                if !item.is_empty() && !result.iter().any(|e: &String| e.eq_ignore_ascii_case(item))
                {
                    result.push(item.to_ascii_uppercase());
                }
            }
        }
    }
    result
}

/// 三端来源根构造的纯规则入口；不访问真实文件或环境，只依赖传入变量与目录。
/// 系统根即使不存在也保留（扫描时跳过），这样纯规则测试与真实运行看到同一计划。
pub(crate) fn pure_roots(
    platform: IndexPlatform,
    include_system: bool,
    vars: &BTreeMap<String, String>,
    known: &BTreeMap<&'static str, PathBuf>,
    custom: &[PathBuf],
) -> Vec<SourceRoot> {
    let mut roots = match platform {
        IndexPlatform::Windows => windows_roots(include_system, vars, known),
        IndexPlatform::MacOs => macos_roots(include_system, vars),
        IndexPlatform::Linux => linux_roots(include_system, vars),
    };
    for directory in custom {
        let kind = match platform {
            IndexPlatform::Windows => SourceRootKind::WindowsShortcuts,
            IndexPlatform::MacOs => SourceRootKind::AppBundles,
            IndexPlatform::Linux => SourceRootKind::DesktopEntries,
        };
        roots.push(SourceRoot {
            kind,
            path: directory.clone(),
            source: ApplicationSource::UserDirectory,
            recursive: true,
            overrides_ids: false,
        });
    }
    let mut seen = HashSet::new();
    roots.retain(|root| {
        let key = (
            root.kind as u8,
            root.path.to_string_lossy().into_owned(),
            root.source as u8,
        );
        seen.insert(key)
    });
    roots
}

/// Windows 明确来源：用户/公共开始菜单、用户/公共桌面；App Paths 与 Store
/// 由计划开关单独枚举。已知文件夹重定向路径由 `known` 注入，缺失时回退环境变量。
fn windows_roots(
    include_system: bool,
    vars: &BTreeMap<String, String>,
    known: &BTreeMap<&'static str, PathBuf>,
) -> Vec<SourceRoot> {
    if !include_system {
        return Vec::new();
    }
    let mut roots = Vec::new();
    let programs = known.get("Programs").cloned().or_else(|| {
        var_path(vars, "APPDATA").map(|base| {
            base.join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        })
    });
    let common_programs = known.get("CommonPrograms").cloned().or_else(|| {
        var_path(vars, "PROGRAMDATA").map(|base| {
            base.join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        })
    });
    let desktop = known
        .get("Desktop")
        .cloned()
        .or_else(|| var_path(vars, "USERPROFILE").map(|base| base.join("Desktop")));
    let public_desktop = known
        .get("PublicDesktop")
        .cloned()
        .or_else(|| var_path(vars, "PUBLIC").map(|base| base.join("Desktop")));
    for (path, source) in [
        (programs, ApplicationSource::StartMenu),
        (common_programs, ApplicationSource::StartMenu),
        (desktop, ApplicationSource::Desktop),
        (public_desktop, ApplicationSource::Desktop),
    ] {
        if let Some(path) =
            path.filter(|path| crate::model::is_absolute_path(path, IndexPlatform::Windows))
        {
            roots.push(SourceRoot {
                kind: SourceRootKind::WindowsShortcuts,
                path,
                source,
                recursive: true,
                overrides_ids: false,
            });
        }
    }
    roots
}

fn var_path(vars: &BTreeMap<String, String>, key: &str) -> Option<PathBuf> {
    vars.get(key)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn macos_roots(include_system: bool, vars: &BTreeMap<String, String>) -> Vec<SourceRoot> {
    let mut roots = Vec::new();
    if include_system {
        for (path, source) in [
            (
                PathBuf::from("/Applications"),
                ApplicationSource::Applications,
            ),
            (
                PathBuf::from("/System/Applications"),
                ApplicationSource::Applications,
            ),
        ] {
            roots.push(SourceRoot {
                kind: SourceRootKind::AppBundles,
                path,
                source,
                recursive: true,
                overrides_ids: false,
            });
        }
        if let Some(home) = var_path(vars, "HOME").filter(|path| is_posix_absolute(path)) {
            roots.push(SourceRoot {
                kind: SourceRootKind::AppBundles,
                path: home.join("Applications"),
                source: ApplicationSource::UserDirectory,
                recursive: false,
                overrides_ids: false,
            });
        }
    }
    roots
}

fn linux_roots(include_system: bool, vars: &BTreeMap<String, String>) -> Vec<SourceRoot> {
    if !include_system {
        return Vec::new();
    }
    let mut roots = Vec::new();
    let home = var_path(vars, "HOME").filter(|path| is_posix_absolute(path));
    let data_home = vars
        .get("XDG_DATA_HOME")
        .map(|value| value.trim())
        .filter(|value| value.starts_with('/'))
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".local").join("share")));
    if let Some(data_home) = &data_home {
        roots.push(desktop_root(
            data_home.join("applications"),
            ApplicationSource::XdgData,
        ));
    }
    let data_dirs = vars
        .get("XDG_DATA_DIRS")
        .map(|raw| {
            raw.split(':')
                .map(str::trim)
                .filter(|entry| entry.starts_with('/'))
                .map(PathBuf::from)
                .collect::<Vec<_>>()
        })
        .filter(|entries| !entries.is_empty())
        .unwrap_or_else(|| {
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        });
    for base in &data_dirs {
        roots.push(desktop_root(
            base.join("applications"),
            ApplicationSource::XdgData,
        ));
    }
    if let Some(home) = &home {
        roots.push(desktop_root(
            home.join(".local")
                .join("share")
                .join("flatpak")
                .join("exports")
                .join("share")
                .join("applications"),
            ApplicationSource::Flatpak,
        ));
    }
    roots.push(desktop_root(
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        ApplicationSource::Flatpak,
    ));
    for base in &data_dirs {
        roots.push(desktop_root(
            base.join("flatpak")
                .join("exports")
                .join("share")
                .join("applications"),
            ApplicationSource::Flatpak,
        ));
    }
    roots.push(desktop_root(
        PathBuf::from("/var/lib/snapd/desktop/applications"),
        ApplicationSource::XdgData,
    ));
    roots
}

fn desktop_root(path: PathBuf, source: ApplicationSource) -> SourceRoot {
    SourceRoot {
        kind: SourceRootKind::DesktopEntries,
        path,
        source,
        recursive: true,
        overrides_ids: true,
    }
}

fn is_posix_absolute(path: &Path) -> bool {
    path.to_string_lossy().starts_with('/')
}

/// 构建 Linux 主题图标搜索根：XDG 图标目录与 pixmaps；真正查找在延迟加载
/// 图标时进行，计划阶段不访问这些目录。
pub(crate) fn linux_icon_roots(vars: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let home = var_path(vars, "HOME").filter(|path| is_posix_absolute(path));
    if let Some(home) = &home {
        roots.push(home.join(".icons"));
    }
    let data_home = vars
        .get("XDG_DATA_HOME")
        .map(|value| value.trim())
        .filter(|value| value.starts_with('/'))
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".local").join("share")));
    if let Some(data_home) = &data_home {
        roots.push(data_home.join("icons"));
    }
    let data_dirs = vars
        .get("XDG_DATA_DIRS")
        .map(|raw| {
            raw.split(':')
                .map(str::trim)
                .filter(|entry| entry.starts_with('/'))
                .map(|entry| PathBuf::from(entry).join("icons"))
                .collect::<Vec<_>>()
        })
        .filter(|entries| !entries.is_empty())
        .unwrap_or_else(|| {
            vec![
                PathBuf::from("/usr/local/share/icons"),
                PathBuf::from("/usr/share/icons"),
            ]
        });
    roots.extend(data_dirs);
    roots.push(PathBuf::from("/usr/share/pixmaps"));
    let mut seen = HashSet::new();
    roots.retain(|path| seen.insert(path.to_string_lossy().into_owned()));
    roots
}

/// 列表遍历：只收集目标扩展名的普通文件，跳过符号链接与 Windows 重解析点，
/// 深度与文件数设上限，避免用户误选大目录或循环链接拖垮索引。
pub(crate) fn collect_files_with_extension(
    root: &Path,
    recursive: bool,
    extension: &str,
    max_depth: usize,
) -> Vec<PathBuf> {
    let mut output = Vec::new();
    collect_files_inner(root, recursive, extension, 0, max_depth, &mut output);
    output.sort();
    output
}

fn collect_files_inner(
    directory: &Path,
    recursive: bool,
    extension: &str,
    depth: usize,
    max_depth: usize,
    output: &mut Vec<PathBuf>,
) {
    if depth > max_depth || output.len() >= MAX_SCAN_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if output.len() >= MAX_SCAN_FILES {
            return;
        }
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            if recursive {
                collect_files_inner(&path, true, extension, depth + 1, max_depth, output);
            }
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        let matches_extension = path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case(extension));
        if matches_extension {
            output.push(path);
        }
    }
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

/// 扫描单个来源根，按根类型分派到快捷方式、桌面条目或应用包解析器。
pub(crate) fn scan_root(root: &SourceRoot, plan: &DiscoveryPlan) -> RootScan {
    match root.kind {
        SourceRootKind::WindowsShortcuts => shortcut::scan_shortcut_root(root, &plan.vars),
        SourceRootKind::DesktopEntries => scan_desktop_root(root, plan),
        SourceRootKind::AppBundles => macos::scan_app_bundles(root),
    }
}

fn scan_desktop_root(root: &SourceRoot, plan: &DiscoveryPlan) -> RootScan {
    let files = collect_files_with_extension(&root.path, root.recursive, "desktop", 8);
    let mut inputs = Vec::with_capacity(files.len());
    let mut unreadable = 0usize;
    for file in &files {
        let relative = file.strip_prefix(&root.path).unwrap_or(file);
        let desktop_id = relative
            .components()
            .filter_map(|component| match component {
                std::path::Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("-");
        let content = match fs::metadata(file) {
            Ok(metadata) if metadata.len() <= MAX_DESKTOP_BYTES => fs::read(file)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .unwrap_or_default(),
            _ => {
                unreadable += 1;
                String::new()
            }
        };
        inputs.push(DesktopFileInput {
            desktop_id,
            content,
        });
    }
    let icon_roots = linux_icon_roots(&plan.vars);
    let path_env = plan.vars.get("PATH").map(String::as_str);
    let exists = |path: &Path| desktop_executable_exists(path);
    let options = DesktopOptions {
        locale: plan.locale.as_deref(),
        desktop_environments: &plan.desktop_environments,
        path_env,
        icon_roots: &icon_roots,
        exists: &exists,
        source: root.source,
    };
    let mut result = plan_desktop_files(&inputs, &options);
    result.skipped += unreadable;
    RootScan {
        items: result.items,
        skipped: result.skipped,
    }
}

fn desktop_executable_exists(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = {
        let _ = metadata;
        true
    };
    executable
}

/// 来源轮询指纹：只统计相关入口文件及 macOS 包元数据的路径、大小与修改时间，
/// 不读取内容、不跟踪其他目录；返回值仅用于进程内缓存比对，不写日志。
pub(crate) fn fingerprint_root(root: &SourceRoot) -> u64 {
    let mut material = String::new();
    match root.kind {
        SourceRootKind::WindowsShortcuts => {
            material.push_str("lnk\n");
            for file in collect_files_with_extension(&root.path, root.recursive, "lnk", 8) {
                append_file_fingerprint(&mut material, &root.path, &file);
            }
        }
        SourceRootKind::DesktopEntries => {
            material.push_str("desktop\n");
            for file in collect_files_with_extension(&root.path, root.recursive, "desktop", 8) {
                append_file_fingerprint(&mut material, &root.path, &file);
            }
        }
        SourceRootKind::AppBundles => {
            material.push_str("bundle\n");
            for bundle in macos::collect_bundle_paths(&root.path, root.recursive) {
                append_file_fingerprint(&mut material, &root.path, &bundle);
                let contents = bundle.join("Contents");
                append_file_fingerprint(&mut material, &root.path, &contents.join("Info.plist"));
                append_file_fingerprint(&mut material, &root.path, &contents.join("MacOS"));
            }
        }
    }
    let digest = Sha256::digest(material.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    u64::from_le_bytes(bytes)
}

fn append_file_fingerprint(material: &mut String, root: &Path, path: &Path) {
    let relative = path.strip_prefix(root).unwrap_or(path);
    material.push_str(&relative.to_string_lossy());
    material.push('|');
    if let Ok(metadata) = fs::metadata(path) {
        material.push_str(&metadata.len().to_string());
        material.push('|');
        if let Ok(modified) = metadata.modified()
            && let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH)
        {
            material.push_str(&duration.as_nanos().to_string());
        }
        material.push('|');
        if metadata.is_dir() {
            material.push('d');
        }
    }
    material.push('\n');
}

/// 非文件系统来源（Windows App Paths 注册表、Store AppsFolder、macOS Launch
/// Services）每次刷新重新枚举并和文件根候选合并去重；不可用平台不触碰系统 API。
pub(crate) fn virtual_candidates(plan: &DiscoveryPlan) -> (Vec<Candidate>, usize) {
    #[cfg(any(windows, target_os = "macos"))]
    let (mut candidates, mut skipped) = (Vec::new(), 0usize);
    #[cfg(not(any(windows, target_os = "macos")))]
    let (candidates, skipped) = (Vec::new(), 0usize);
    #[cfg(windows)]
    {
        if plan.windows_app_paths {
            let (items, count) = crate::windows::scan_app_paths(&plan.vars);
            candidates.extend(items);
            skipped += count;
        }
        if plan.windows_store {
            let (items, count) = crate::windows::scan_store_apps();
            candidates.extend(items);
            skipped += count;
        }
        if plan.windows_settings {
            let (items, count) = crate::windows::scan_settings_pages(&plan.vars);
            candidates.extend(items);
            skipped += count;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if plan.macos_launch_services {
            let (items, count) = macos::scan_launch_services();
            candidates.extend(items);
            skipped += count;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (
            plan.windows_app_paths,
            plan.windows_store,
            plan.windows_settings,
        );
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = plan.macos_launch_services;
    }
    (candidates, skipped)
}

/// 按根顺序汇总扫描结果：Linux XDG/Flatpak/Snap 标准目录按桌面文件 ID 先到先得，
/// 高优先级目录里的 Hidden/无效条目也会屏蔽低优先级同名入口；自定义目录不参与
/// 覆盖屏蔽，最终只保留目标仍存在的候选。
pub(crate) fn assemble_scan_candidates(
    roots: &[SourceRoot],
    scans: &[RootScan],
) -> (Vec<Candidate>, usize) {
    let mut seen_desktop_ids = HashSet::new();
    let mut candidates = Vec::new();
    let mut skipped = 0usize;
    for (root, scan) in roots.iter().zip(scans.iter()) {
        skipped += scan.skipped;
        for item in &scan.items {
            if root.overrides_ids
                && let Some(desktop_id) = &item.desktop_id
                && !seen_desktop_ids.insert(desktop_id.clone())
            {
                continue;
            }
            if let Some(candidate) = &item.candidate {
                if target_alive(&candidate.launch) {
                    candidates.push(candidate.clone());
                } else {
                    skipped += 1;
                }
            }
        }
    }
    (candidates, skipped)
}

/// 校验候选、计算稳定 ID 并按 ID 去重：同一真实启动目标+参数只保留一条，
/// 来源优先级和标题排序保证每次扫描选出的展示记录确定一致。
pub(crate) fn merge_candidates(
    platform: IndexPlatform,
    candidates: Vec<Candidate>,
) -> (BTreeMap<String, AppEntry>, usize) {
    let mut merged: BTreeMap<String, AppEntry> = BTreeMap::new();
    let mut skipped = 0usize;
    for candidate in candidates {
        if crate::model::candidate_is_auxiliary(&candidate) {
            skipped += 1;
            continue;
        }
        let Some(entry) = candidate.into_entry(platform) else {
            skipped += 1;
            continue;
        };
        let key = entry.id.as_str().to_owned();
        match merged.get(&key) {
            Some(existing) if !candidate_rank(&entry, existing) => {}
            _ => {
                merged.insert(key, entry);
            }
        }
    }
    (merged, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ApplicationSource, LaunchTarget, validate_launch_arguments};
    use crate::test_support::TestEnv;
    use std::collections::BTreeMap;

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn root(
        kind: SourceRootKind,
        path: &Path,
        source: ApplicationSource,
        overrides_ids: bool,
    ) -> SourceRoot {
        SourceRoot {
            kind,
            path: path.to_path_buf(),
            source,
            recursive: true,
            overrides_ids,
        }
    }

    fn candidate(
        title: &str,
        source: ApplicationSource,
        target: &Path,
        args: &[&str],
    ) -> Candidate {
        Candidate {
            title: title.to_owned(),
            source,
            launch: LaunchTarget::Program {
                path: target.to_path_buf(),
                env: BTreeMap::new(),
            },
            arguments: args.iter().map(|value| (*value).to_owned()).collect(),
            working_dir: None,
            icon: None,
        }
    }

    /// Windows 纯规则按环境变量或已知文件夹重定向给出四类明确来源；关闭系统
    /// 来源时只剩显式自定义目录，保证测试或便携模式不会触碰真实桌面。
    #[test]
    fn windows_roots_follow_env_and_known_folder_overrides() {
        let env = vars(&[
            ("APPDATA", r"C:\Users\tester\AppData\Roaming"),
            ("PROGRAMDATA", r"C:\ProgramData"),
            ("USERPROFILE", r"C:\Users\tester"),
            ("PUBLIC", r"C:\Users\Public"),
        ]);
        let known = BTreeMap::new();
        let roots = pure_roots(IndexPlatform::Windows, true, &env, &known, &[]);
        assert_eq!(roots.len(), 4);
        let start_menu = roots
            .iter()
            .find(|root| {
                root.source == ApplicationSource::StartMenu
                    && root.path.to_string_lossy().contains("tester")
            })
            .expect("用户开始菜单");
        assert_eq!(start_menu.kind, SourceRootKind::WindowsShortcuts);
        assert_eq!(
            start_menu.path,
            PathBuf::from(r"C:\Users\tester\AppData\Roaming")
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        );
        assert!(
            roots
                .iter()
                .any(|root| root.path.to_string_lossy().contains("ProgramData"))
        );
        assert_eq!(
            roots
                .iter()
                .filter(|root| root.source == ApplicationSource::Desktop)
                .count(),
            2
        );

        let custom_dir = PathBuf::from(r"C:\Custom Apps");
        let custom = pure_roots(
            IndexPlatform::Windows,
            false,
            &env,
            &known,
            std::slice::from_ref(&custom_dir),
        );
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].source, ApplicationSource::UserDirectory);
        assert_eq!(custom[0].path, custom_dir);

        let mut redirected = BTreeMap::new();
        redirected.insert("Programs", PathBuf::from(r"D:\Redirected\Programs"));
        let redirected_roots = pure_roots(IndexPlatform::Windows, true, &env, &redirected, &[]);
        assert!(
            redirected_roots
                .iter()
                .any(|root| root.path == Path::new(r"D:\Redirected\Programs"))
        );

        let plan =
            DiscoveryPlan::from_inputs(IndexPlatform::Windows, true, Vec::new(), env, &known);
        assert!(plan.include_system_sources);
        assert!(plan.windows_app_paths && plan.windows_store && plan.windows_settings);
        assert!(!plan.macos_launch_services);
        let custom_plan = DiscoveryPlan::from_inputs(
            IndexPlatform::Windows,
            false,
            vec![custom_dir],
            BTreeMap::new(),
            &known,
        );
        assert!(!custom_plan.include_system_sources);
        assert!(
            !custom_plan.windows_app_paths
                && !custom_plan.windows_store
                && !custom_plan.windows_settings
        );
    }

    /// Linux 纯规则覆盖 XDG 用户/系统目录、Flatpak 用户/系统导出、Snap 与图标
    /// 主题根，并保持用户目录优先顺序；相对 XDG 变量被忽略并回退默认值。
    #[test]
    fn linux_roots_cover_xdg_flatpak_snap_and_icons() {
        let env = vars(&[
            ("HOME", "/home/tester"),
            ("XDG_DATA_HOME", "/home/tester/.local/share"),
            ("XDG_DATA_DIRS", "/usr/local/share:/usr/share"),
            ("XDG_CURRENT_DESKTOP", "GNOME"),
            ("LANG", "zh_CN.UTF-8"),
        ]);
        let roots = pure_roots(IndexPlatform::Linux, true, &env, &BTreeMap::new(), &[]);
        let applications: Vec<&SourceRoot> = roots
            .iter()
            .filter(|root| root.kind == SourceRootKind::DesktopEntries)
            .collect();
        assert!(applications.iter().any(|root| root.path
            == Path::new("/home/tester/.local/share/applications")
            && root.source == ApplicationSource::XdgData
            && root.overrides_ids));
        assert!(applications.iter().any(|root| root.path
            == Path::new("/usr/local/share/applications")
            && root.source == ApplicationSource::XdgData));
        assert!(
            applications
                .iter()
                .any(|root| root.path == Path::new("/usr/share/applications")
                    && root.source == ApplicationSource::XdgData)
        );
        assert!(applications.iter().any(|root| root.path
            == Path::new("/home/tester/.local/share/flatpak/exports/share/applications")
            && root.source == ApplicationSource::Flatpak));
        assert!(applications.iter().any(|root| root.path
            == Path::new("/var/lib/flatpak/exports/share/applications")
            && root.source == ApplicationSource::Flatpak));
        assert!(
            applications
                .iter()
                .any(|root| root.path == Path::new("/var/lib/snapd/desktop/applications"))
        );
        let icon_roots = linux_icon_roots(&env);
        assert!(icon_roots.contains(&PathBuf::from("/home/tester/.local/share/icons")));
        assert!(icon_roots.contains(&PathBuf::from("/usr/share/icons")));
        assert!(icon_roots.contains(&PathBuf::from("/usr/share/pixmaps")));
        assert_eq!(locale_from_vars(&env).as_deref(), Some("zh_CN"));
        assert_eq!(
            desktop_environments_from_vars(&env),
            vec!["GNOME".to_owned()]
        );

        let custom = pure_roots(
            IndexPlatform::Linux,
            false,
            &env,
            &BTreeMap::new(),
            &[PathBuf::from("/opt/drop")],
        );
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].source, ApplicationSource::UserDirectory);
        assert!(!custom[0].overrides_ids);

        let fallback_env = vars(&[("HOME", "/home/tester"), ("XDG_DATA_HOME", "relative/path")]);
        let fallback = pure_roots(
            IndexPlatform::Linux,
            true,
            &fallback_env,
            &BTreeMap::new(),
            &[],
        );
        assert!(
            fallback
                .iter()
                .any(|root| root.path == Path::new("/home/tester/.local/share/applications"))
        );
        assert!(
            fallback
                .iter()
                .any(|root| root.path == Path::new("/usr/local/share/applications"))
        );
        assert!(
            fallback
                .iter()
                .any(|root| root.path == Path::new("/usr/share/applications"))
        );
    }

    /// macOS 纯规则给出 Applications、System/Applications、用户目录和 Launch
    /// Services 开关；Linux 隐藏条件仅匹配当前桌面集合。
    #[test]
    fn macos_roots_and_desktop_visibility_rules() {
        let env = vars(&[("HOME", "/Users/tester")]);
        let roots = pure_roots(IndexPlatform::MacOs, true, &env, &BTreeMap::new(), &[]);
        assert!(
            roots
                .iter()
                .any(|root| root.path == Path::new("/Applications")
                    && root.source == ApplicationSource::Applications)
        );
        assert!(
            roots
                .iter()
                .any(|root| root.path == Path::new("/System/Applications")
                    && root.source == ApplicationSource::Applications)
        );
        assert!(
            roots
                .iter()
                .any(|root| root.path.to_string_lossy().contains("Applications")
                    && root.source == ApplicationSource::UserDirectory)
        );
        let plan = DiscoveryPlan::from_inputs(
            IndexPlatform::MacOs,
            true,
            Vec::new(),
            env,
            &BTreeMap::new(),
        );
        assert!(
            plan.macos_launch_services
                && !plan.windows_app_paths
                && !plan.windows_store
                && !plan.windows_settings
        );
        assert_eq!(locale_from_vars(&vars(&[("LANG", "C.UTF-8")])), None);
        assert_eq!(
            locale_from_vars(&vars(&[("LANG", "en_US.UTF-8"), ("LC_ALL", "de_DE.UTF-8")]))
                .as_deref(),
            Some("de_DE")
        );
    }

    /// 同目标不同来源只保留优先级最高的一条；参数不同则保留多条入口；失效
    /// 目标候选被跳过；最终合并结果按 ID 稳定排序并可直接生成合法启动动作。
    #[test]
    fn merge_candidates_dedups_by_real_target_and_arguments() {
        let env = TestEnv::new("p07-merge");
        let target = env.root().join("tool.exe");
        std::fs::write(&target, b"placeholder").expect("写目标占位");
        let candidates = vec![
            candidate("Desktop Tool", ApplicationSource::Desktop, &target, &[]),
            candidate("Start Tool", ApplicationSource::StartMenu, &target, &[]),
            candidate("App Paths Tool", ApplicationSource::AppPaths, &target, &[]),
            candidate(
                "Profile Tool",
                ApplicationSource::StartMenu,
                &target,
                &["--profile", "work"],
            ),
            candidate(
                "Missing",
                ApplicationSource::Desktop,
                &env.root().join("none.exe"),
                &[],
            ),
        ];
        // 真实临时文件路径只在宿主平台满足绝对路径校验；去重与来源优先级语义与平台
        // 无关，使用当前平台使同一测试在 Windows、macOS、Linux 都验证真实入口。
        let (merged, skipped) = merge_candidates(IndexPlatform::current(), candidates);
        assert_eq!(skipped, 1);
        assert_eq!(merged.len(), 2);
        let plain = merged
            .values()
            .find(|entry| entry.arguments().is_empty())
            .expect("无参数入口");
        assert_eq!(plain.title(), "Start Tool");
        assert_eq!(plain.source(), ApplicationSource::StartMenu);
        runba_contracts::validate_action(&plain.launch_action()).expect("动作通过 v1 校验");
        let with_args = merged
            .values()
            .find(|entry| !entry.arguments().is_empty())
            .expect("带参数入口");
        assert_eq!(
            with_args.arguments(),
            &["--profile".to_owned(), "work".to_owned()]
        );
        assert_ne!(plain.id(), with_args.id());
    }

    /// 同一设置页即使被重复提供也只保留一个稳定条目；不同白名单页面
    /// 保持不同稳定 ID，供搜索按通用拼音与去重键展示。
    #[test]
    fn merge_candidates_dedups_system_settings_pages() {
        use crate::windows_settings::WindowsSettingsPage;
        let make = |page: WindowsSettingsPage| Candidate {
            title: page.title().to_owned(),
            source: ApplicationSource::StartMenu,
            launch: LaunchTarget::WindowsSettings { page },
            arguments: Vec::new(),
            working_dir: None,
            icon: None,
        };
        let (merged, skipped) = merge_candidates(
            IndexPlatform::Windows,
            vec![
                make(WindowsSettingsPage::NetworkWifi),
                make(WindowsSettingsPage::NetworkWifi),
                make(WindowsSettingsPage::NetworkEthernet),
            ],
        );
        assert_eq!(skipped, 0);
        assert_eq!(merged.len(), 2, "重复页面按稳定 ID 去重，不同页面保留");
        let titles: Vec<&str> = merged.values().map(|entry| entry.title()).collect();
        assert!(titles.contains(&"无线网络"));
        assert!(titles.contains(&"网线网络"));
        assert!(merged.values().all(|entry| entry.is_windows_settings()));
    }

    /// 合并阶段在生成稳定 ID 前过滤卸载器、卸载参数与 App Paths 辅助程序，
    /// 普通应用及其有意义参数仍正常进入索引，过滤项计入 skipped。
    #[test]
    fn merge_candidates_filters_uninstallers_and_auxiliary_entries() {
        let env = TestEnv::new("p07-merge-filter");
        let app = env.root().join("weixin.exe");
        let uninstaller = env.root().join("Uninstall.exe");
        let askpass = env.root().join("claude-ssh-askpass.exe");
        for path in [&app, &uninstaller, &askpass] {
            std::fs::write(path, b"placeholder").expect("写测试目标");
        }
        let platform = IndexPlatform::current();
        let candidates = vec![
            candidate(
                "微信",
                ApplicationSource::StartMenu,
                &app,
                &["--scene=startmenu"],
            ),
            candidate("卸载微信", ApplicationSource::StartMenu, &uninstaller, &[]),
            candidate(
                "卸载向日葵",
                ApplicationSource::StartMenu,
                &app,
                &["--mod=uninstall"],
            ),
            candidate(
                "claude-ssh-askpass",
                ApplicationSource::AppPaths,
                &askpass,
                &[],
            ),
            candidate("Uninstall Tool", ApplicationSource::StartMenu, &app, &[]),
        ];
        let (merged, skipped) = merge_candidates(platform, candidates);
        assert_eq!(skipped, 3);
        let titles: Vec<&str> = merged.values().map(|entry| entry.title()).collect();
        assert!(titles.contains(&"微信"));
        assert!(titles.contains(&"Uninstall Tool"));
        assert!(!titles.contains(&"卸载微信"));
        assert!(!titles.contains(&"卸载向日葵"));
        assert!(!titles.contains(&"claude-ssh-askpass"));
    }

    /// Linux 桌面 ID 覆盖：高优先级目录中的 Hidden/无效条目同样屏蔽低优先级
    /// 同名入口；自定义目录不参与覆盖，其条目即使同名也独立保留并按 ID 去重。
    #[test]
    fn desktop_id_overrides_mask_lower_roots_but_not_custom_directories() {
        let env = TestEnv::new("p07-desktop-overrides");
        let target = env.root().join("app");
        std::fs::write(&target, b"placeholder").expect("写目标占位");
        let user_root = root(
            SourceRootKind::DesktopEntries,
            Path::new("/home/u/.local/share/applications"),
            ApplicationSource::XdgData,
            true,
        );
        let system_root = root(
            SourceRootKind::DesktopEntries,
            Path::new("/usr/share/applications"),
            ApplicationSource::XdgData,
            true,
        );
        let custom_root = root(
            SourceRootKind::DesktopEntries,
            env.root(),
            ApplicationSource::UserDirectory,
            false,
        );
        let roots = vec![user_root, system_root, custom_root];
        let scans = vec![
            RootScan {
                items: vec![
                    RootScanItem {
                        desktop_id: Some("foo.desktop".to_owned()),
                        candidate: Some(candidate(
                            "User Foo",
                            ApplicationSource::XdgData,
                            &target,
                            &[],
                        )),
                    },
                    RootScanItem {
                        desktop_id: Some("hidden.desktop".to_owned()),
                        candidate: None,
                    },
                ],
                skipped: 1,
            },
            RootScan {
                items: vec![
                    RootScanItem {
                        desktop_id: Some("foo.desktop".to_owned()),
                        candidate: Some(candidate(
                            "System Foo",
                            ApplicationSource::XdgData,
                            &target,
                            &["--system"],
                        )),
                    },
                    RootScanItem {
                        desktop_id: Some("bar.desktop".to_owned()),
                        candidate: Some(candidate(
                            "Bar",
                            ApplicationSource::XdgData,
                            &target,
                            &["bar"],
                        )),
                    },
                    RootScanItem {
                        desktop_id: Some("hidden.desktop".to_owned()),
                        candidate: Some(candidate(
                            "Should Hide",
                            ApplicationSource::XdgData,
                            &target,
                            &["hidden"],
                        )),
                    },
                ],
                skipped: 0,
            },
            RootScan {
                items: vec![RootScanItem {
                    desktop_id: None,
                    candidate: Some(candidate(
                        "Custom Foo",
                        ApplicationSource::UserDirectory,
                        &target,
                        &[],
                    )),
                }],
                skipped: 0,
            },
        ];
        let (assembled, skipped) = assemble_scan_candidates(&roots, &scans);
        assert_eq!(skipped, 1);
        let titles: Vec<&str> = assembled
            .iter()
            .map(|candidate| candidate.title.as_str())
            .collect();
        assert!(titles.contains(&"User Foo"));
        assert!(titles.contains(&"Bar"));
        assert!(titles.contains(&"Custom Foo"));
        assert!(!titles.contains(&"System Foo"));
        assert!(!titles.contains(&"Should Hide"));
        assert!(validate_launch_arguments(&["ok".to_owned()]));
    }
}
