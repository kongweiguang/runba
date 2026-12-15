// @author kongweiguang

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{RecoveryAction, StorageError, StorageErrorKind, from_io_error};

/// 存储环境：开发、测试与正式目录必须互不复用，避免测试或开发数据污染正式数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageEnvironment {
    Development,
    Test,
    Production,
}

impl StorageEnvironment {
    /// 返回稳定环境名，用于路径隔离、日志和诊断报告。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Test => "test",
            Self::Production => "production",
        }
    }

    /// 返回跨平台安全的目录前缀，确保三种环境即使共用根目录也不会重叠。
    fn directory_prefix(self) -> &'static str {
        match self {
            Self::Development => "runba-development",
            Self::Test => "runba-test",
            Self::Production => "runba-production",
        }
    }

    /// 返回 Windows 与 macOS 使用的品牌目录名；三端后缀保持环境区分。
    fn display_name(self) -> &'static str {
        match self {
            Self::Development => "RunbaDevelopment",
            Self::Test => "RunbaTest",
            Self::Production => "Runba",
        }
    }

    /// 返回 Linux 等 XDG 平台使用的小写目录名，符合平台惯例且与环境一一对应。
    fn xdg_name(self) -> &'static str {
        match self {
            Self::Development => "runba-development",
            Self::Test => "runba-test",
            Self::Production => "runba",
        }
    }
}

/// 跨平台默认目录计算所需的平台标识；独立枚举便于在任意主机测试三端规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StoragePlatform {
    Windows,
    MacOs,
    Linux,
}

impl StoragePlatform {
    /// 返回当前编译目标的存储平台；未知 Unix 变体按 XDG/Linux 规则处理。
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// 一组互相隔离的存储目录，用户数据、缓存与日志分开存放。
///
/// 目录只描述路径与布局约束，不隐式创建或迁移任何内容；创建动作集中在
/// `ensure_created`，便于调用方在隔离测试或桌面后台线程中显式控制。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePaths {
    environment: StorageEnvironment,
    config_dir: PathBuf,
    data_dir: PathBuf,
    cache_dir: PathBuf,
    log_dir: PathBuf,
}

/// 读取环境变量的纯函数形态，测试可注入假变量而不修改进程环境。
type EnvLookup<'a> = dyn Fn(&str) -> Option<OsString> + 'a;

/// 过滤空环境变量并把有效值转为 PathBuf。
fn non_empty_path(value: Option<OsString>) -> Option<PathBuf> {
    value.and_then(|raw| {
        if raw.is_empty() {
            None
        } else {
            Some(PathBuf::from(raw))
        }
    })
}

/// 读取必填环境变量或根据回退构造目录；缺失时返回可执行的设置建议。
fn required_path(
    lookup: &EnvLookup<'_>,
    variable: &'static str,
    fallback: Option<PathBuf>,
) -> Result<PathBuf, StorageError> {
    if let Some(path) = non_empty_path(lookup(variable)) {
        return Ok(path);
    }
    if let Some(path) = fallback {
        return Ok(path);
    }
    Err(StorageError::new(
        StorageErrorKind::PathUnavailable,
        "resolve-paths",
        format!("缺少计算默认存储目录所需的环境变量 {variable}"),
        RecoveryAction::SetEnvironmentVariable { variable },
    ))
}

/// 解析 XDG 目录：忽略相对路径变量，未设置或非法时回退到 `$HOME` 下的标准位置。
fn xdg_path(
    lookup: &EnvLookup<'_>,
    variable: &'static str,
    home: &Path,
    fallback_relative: &str,
) -> PathBuf {
    if let Some(path) = non_empty_path(lookup(variable))
        && is_absolute_for(StoragePlatform::Linux, &path)
    {
        return path;
    }
    let parts: Vec<&str> = fallback_relative.split('/').collect();
    join_platform_path(StoragePlatform::Linux, home, &parts)
}

/// 按目标平台路径语义拼接路径，避免在非目标主机上运行纯规则测试时混入宿主分隔符。
///
/// `PathBuf::push` 使用当前编译目标的分隔符；当 Windows 规则在 Unix 上执行或 Linux/macOS
/// 规则在 Windows 上执行时，仅转换宿主分隔符为目标分隔符，宿主与目标一致时保留原路径，
/// 不误改 Unix 文件名中合法的反斜杠。
fn join_platform_path(platform: StoragePlatform, base: &Path, parts: &[&str]) -> PathBuf {
    let mut path = base.to_path_buf();
    for part in parts {
        path.push(part);
    }
    let target_separator = match platform {
        StoragePlatform::Windows => '\\',
        StoragePlatform::MacOs | StoragePlatform::Linux => '/',
    };
    let host_separator = std::path::MAIN_SEPARATOR;
    if host_separator == target_separator {
        return path;
    }
    let text = path
        .to_string_lossy()
        .replace(host_separator, &target_separator.to_string());
    PathBuf::from(text)
}

/// 按指定平台和环境解析默认目录，不读取当前进程环境。
///
/// 把平台规则做成纯函数是为了在 Windows 主机上验证 macOS 与 Linux 路径规则，
/// 同时又不在测试中调用不安全的进程级环境变量修改。默认路径全部为绝对目录：
/// Windows 配置/数据放 Roaming、缓存/日志放 Local；macOS 使用 Library 目录；
/// Linux 使用 XDG 基础目录并把日志放 state 目录。
pub fn resolve_default_paths<F>(
    environment: StorageEnvironment,
    platform: StoragePlatform,
    lookup: F,
) -> Result<StoragePaths, StorageError>
where
    F: Fn(&str) -> Option<OsString>,
{
    match platform {
        StoragePlatform::Windows => {
            let home =
                non_empty_path(lookup("USERPROFILE")).or_else(|| non_empty_path(lookup("HOME")));
            let roaming_fallback = home.as_ref().map(|home| {
                join_platform_path(StoragePlatform::Windows, home, &["AppData", "Roaming"])
            });
            let local_fallback = home.as_ref().map(|home| {
                join_platform_path(StoragePlatform::Windows, home, &["AppData", "Local"])
            });
            let roaming = required_path(&lookup, "APPDATA", roaming_fallback)?;
            let local = required_path(&lookup, "LOCALAPPDATA", local_fallback)?;
            let app = environment.display_name();
            StoragePaths::from_parts_for(
                platform,
                environment,
                join_platform_path(StoragePlatform::Windows, &roaming, &[app, "config"]),
                join_platform_path(StoragePlatform::Windows, &roaming, &[app, "data"]),
                join_platform_path(StoragePlatform::Windows, &local, &[app, "cache"]),
                join_platform_path(StoragePlatform::Windows, &local, &[app, "logs"]),
            )
        }
        StoragePlatform::MacOs => {
            let home = required_path(&lookup, "HOME", non_empty_path(lookup("USERPROFILE")))?;
            let app = environment.display_name();
            let support = join_platform_path(
                StoragePlatform::MacOs,
                &home,
                &["Library", "Application Support", app],
            );
            StoragePaths::from_parts_for(
                platform,
                environment,
                join_platform_path(StoragePlatform::MacOs, &support, &["config"]),
                join_platform_path(StoragePlatform::MacOs, &support, &["data"]),
                join_platform_path(StoragePlatform::MacOs, &home, &["Library", "Caches", app]),
                join_platform_path(StoragePlatform::MacOs, &home, &["Library", "Logs", app]),
            )
        }
        StoragePlatform::Linux => {
            let home = required_path(&lookup, "HOME", non_empty_path(lookup("USERPROFILE")))?;
            let app = environment.xdg_name();
            let config_base = xdg_path(&lookup, "XDG_CONFIG_HOME", &home, ".config");
            let data_base = xdg_path(&lookup, "XDG_DATA_HOME", &home, ".local/share");
            let cache_base = xdg_path(&lookup, "XDG_CACHE_HOME", &home, ".cache");
            let state_base = xdg_path(&lookup, "XDG_STATE_HOME", &home, ".local/state");
            StoragePaths::from_parts_for(
                platform,
                environment,
                join_platform_path(StoragePlatform::Linux, &config_base, &[app]),
                join_platform_path(StoragePlatform::Linux, &data_base, &[app]),
                join_platform_path(StoragePlatform::Linux, &cache_base, &[app]),
                join_platform_path(StoragePlatform::Linux, &state_base, &[app, "logs"]),
            )
        }
    }
}

impl StoragePaths {
    /// 按当前操作系统的标准目录解析指定环境路径。
    pub fn for_environment(environment: StorageEnvironment) -> Result<Self, StorageError> {
        resolve_default_paths(environment, StoragePlatform::current(), |key| {
            std::env::var_os(key)
        })
    }

    /// 在给定根目录下为指定环境构造互不重叠的测试/便携目录。
    ///
    /// 路径固定包含 `runba-{environment}` 命名空间，因此即使开发、测试、正式
    /// 共用同一个根目录也不会碰撞；该入口只用于隔离工作区或显式便携目录，
    /// 不替代正式环境的平台默认目录。
    pub fn under_root(environment: StorageEnvironment, root: &Path) -> Result<Self, StorageError> {
        if root.as_os_str().is_empty() || !root.is_absolute() {
            return Err(StorageError::new(
                StorageErrorKind::InvalidLayout,
                "resolve-paths",
                "隔离存储根目录必须是非空绝对路径",
                RecoveryAction::ReviewStorageLayout,
            ));
        }
        let base = root.join(environment.directory_prefix());
        Self::from_parts(
            environment,
            base.join("config"),
            base.join("data"),
            base.join("cache"),
            base.join("logs"),
        )
    }

    /// 从显式目录构造路径并立即校验隔离规则。
    ///
    /// 四个目录都必须是绝对路径且两两不相等、互不为祖先，防止缓存或日志写进
    /// 用户数据目录，或测试目录与正式目录因嵌套而共享数据。
    pub fn from_parts(
        environment: StorageEnvironment,
        config_dir: PathBuf,
        data_dir: PathBuf,
        cache_dir: PathBuf,
        log_dir: PathBuf,
    ) -> Result<Self, StorageError> {
        Self::from_parts_for(
            StoragePlatform::current(),
            environment,
            config_dir,
            data_dir,
            cache_dir,
            log_dir,
        )
    }

    /// 按目标平台语义校验并构造路径，供纯平台规则解析和当前主机目录共用。
    fn from_parts_for(
        platform: StoragePlatform,
        environment: StorageEnvironment,
        config_dir: PathBuf,
        data_dir: PathBuf,
        cache_dir: PathBuf,
        log_dir: PathBuf,
    ) -> Result<Self, StorageError> {
        let candidates = [
            ("config", config_dir),
            ("data", data_dir),
            ("cache", cache_dir),
            ("log", log_dir),
        ];
        for (name, path) in &candidates {
            if path.as_os_str().is_empty() || !is_absolute_for(platform, path) {
                return Err(StorageError::new(
                    StorageErrorKind::InvalidLayout,
                    "resolve-paths",
                    format!("{name} 目录必须是非空绝对路径"),
                    RecoveryAction::ReviewStorageLayout,
                )
                .with_path(path));
            }
        }
        for left in 0..candidates.len() {
            for right in (left + 1)..candidates.len() {
                let (left_name, left_path) = &candidates[left];
                let (right_name, right_path) = &candidates[right];
                if paths_overlap_for(platform, left_path, right_path) {
                    return Err(StorageError::new(
                        StorageErrorKind::InvalidLayout,
                        "resolve-paths",
                        format!(
                            "{left_name} 目录与 {right_name} 目录重叠，用户数据、缓存和日志必须分离"
                        ),
                        RecoveryAction::ReviewStorageLayout,
                    )
                    .with_path(left_path));
                }
            }
        }
        Ok(Self {
            environment,
            config_dir: candidates[0].1.clone(),
            data_dir: candidates[1].1.clone(),
            cache_dir: candidates[2].1.clone(),
            log_dir: candidates[3].1.clone(),
        })
    }

    /// 返回本路径组对应的环境，便于诊断确认测试没有误用正式目录。
    pub fn environment(&self) -> StorageEnvironment {
        self.environment
    }

    /// 配置目录：仅保存需要用户可编辑或备份的配置。
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// 数据目录：保存 SQLite、备份、迁移标记、插件数据与持久化索引。
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// 可重建缓存目录：保存图标等可删除缓存，绝不放入用户设置或数据库。
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// 日志目录：保存轮转诊断日志，与用户数据和缓存分离。
    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    /// SQLite 主数据库路径；WAL/SHM 侧车文件由 SQLite 放在同目录。
    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("runba.sqlite3")
    }

    /// 备份目录：保存一致性备份与迁移前备份。
    pub fn backup_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    /// 迁移标记目录：保存中断恢复标记，属于持久化数据而非缓存。
    pub fn migration_dir(&self) -> PathBuf {
        self.data_dir.join("migrations")
    }

    /// 隔离目录：损坏或较新版本数据库在恢复前原样移动到这里保留。
    pub fn quarantine_dir(&self) -> PathBuf {
        self.data_dir.join("quarantine")
    }

    /// 恢复事务记录目录：保存主库与侧车切换的持久化回滚依据，属于持久化数据。
    pub fn recovery_dir(&self) -> PathBuf {
        self.data_dir.join("recovery")
    }

    /// 持久化索引目录，供 P07 存放可重建但跨重启恢复的应用索引快照。
    pub fn index_dir(&self) -> PathBuf {
        self.data_dir.join("index")
    }

    /// 插件独立数据根目录，P11 按插件 ID 在其下再建隔离子目录。
    pub fn plugin_data_dir(&self) -> PathBuf {
        self.data_dir.join("plugins")
    }

    /// 图标等可重建缓存目录，供 P07 存放派生资源。
    pub fn icon_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("icons")
    }

    /// 当前活动日志文件路径；轮转文件位于同目录的 `runba.log.N`。
    pub fn log_file(&self) -> PathBuf {
        self.log_dir.join("runba.log")
    }

    /// 创建并校验四个基础目录，同时确认创建后的真实路径仍互不重叠。
    ///
    /// 创建前校验覆盖词法路径，创建后校验 canonicalize 结果覆盖符号链接或
    /// Windows junction 把缓存指向数据目录的情况；失败时返回权限或布局错误，
    /// 不删除任何已有内容。
    pub fn ensure_created(&self) -> Result<(), StorageError> {
        for path in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.log_dir,
        ] {
            if let Ok(metadata) = fs::metadata(path)
                && !metadata.is_dir()
            {
                return Err(StorageError::new(
                    StorageErrorKind::InvalidLayout,
                    "create-directory",
                    "存储路径已被文件占用，应为目录",
                    RecoveryAction::ReviewStorageLayout,
                )
                .with_path(path));
            }
            fs::create_dir_all(path)
                .map_err(|error| from_io_error("create-directory", path, error))?;
            let metadata = fs::metadata(path)
                .map_err(|error| from_io_error("inspect-directory", path, error))?;
            if !metadata.is_dir() {
                return Err(StorageError::new(
                    StorageErrorKind::InvalidLayout,
                    "create-directory",
                    "创建后的存储路径不是目录",
                    RecoveryAction::ReviewStorageLayout,
                )
                .with_path(path));
            }
        }
        self.verify_existing_isolation()
    }

    /// 校验已存在目录的真实路径两两隔离，防止符号链接绕过词法检查。
    pub fn verify_existing_isolation(&self) -> Result<(), StorageError> {
        let paths = [
            ("config", &self.config_dir),
            ("data", &self.data_dir),
            ("cache", &self.cache_dir),
            ("log", &self.log_dir),
        ];
        let mut canonical = Vec::with_capacity(paths.len());
        for (name, path) in paths {
            let real = fs::canonicalize(path)
                .map_err(|error| from_io_error("canonicalize-directory", path, error))?;
            canonical.push((name, path, real));
        }
        for left in 0..canonical.len() {
            for right in (left + 1)..canonical.len() {
                let (left_name, left_original, left_real) = &canonical[left];
                let (right_name, right_original, right_real) = &canonical[right];
                if paths_overlap_for(StoragePlatform::current(), left_real, right_real) {
                    return Err(StorageError::new(
                        StorageErrorKind::InvalidLayout,
                        "verify-layout",
                        format!(
                            "{left_name} 与 {right_name} 目录实际指向重叠位置，拒绝使用嵌套或同义链接目录"
                        ),
                        RecoveryAction::ReviewStorageLayout,
                    )
                    .with_path(*left_original)
                    .with_path(*right_original));
                }
            }
        }
        Ok(())
    }
}

/// 判断路径是否为其所属平台的绝对路径。
///
/// 纯规则测试会在 Windows 上验证 Unix 风格路径，反之亦然；这里识别 `/` 开头与
/// Windows 盘符前缀，避免跨平台默认路径测试依赖当前主机的 Path 绝对性判断。
fn is_absolute_for(platform: StoragePlatform, path: &Path) -> bool {
    if path.is_absolute() {
        return true;
    }
    let text = path.to_string_lossy();
    match platform {
        StoragePlatform::Windows => {
            let bytes = text.as_bytes();
            bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/')
        }
        StoragePlatform::MacOs | StoragePlatform::Linux => text.starts_with('/'),
    }
}

/// 判断两个路径在目标平台词法规则下是否相等或存在祖先/后代关系。
///
/// 词法比较刻意不处理 `..` 之外的符号链接，真实路径隔离在目录创建后再用
/// canonicalize 结果复核；按目标平台而不是宿主平台拆分分隔符与大小写，保证
/// Linux 上也能验证 Windows 嵌套目录规则，反之亦然。
fn paths_overlap_for(platform: StoragePlatform, left: &Path, right: &Path) -> bool {
    let left_components = normalized_components_for(platform, left);
    let right_components = normalized_components_for(platform, right);
    left_components.starts_with(&right_components) || right_components.starts_with(&left_components)
}

/// 按目标平台规则拆分并规范化路径组件；Windows 统一分隔符且忽略大小写，
/// POSIX 仅按 `/` 拆分并保留大小写。
fn normalized_components_for(platform: StoragePlatform, path: &Path) -> Vec<String> {
    let raw = path.to_string_lossy();
    let mut parts = Vec::new();
    match platform {
        StoragePlatform::Windows => {
            let unified = raw.replace('/', "\\").to_ascii_lowercase();
            if let Some(rest) = unified.strip_prefix("\\\\") {
                parts.push("\\\\".to_owned());
                let mut segments = rest.split('\\').filter(|segment| !segment.is_empty());
                if let Some(server) = segments.next() {
                    parts.push(server.to_owned());
                }
                if let Some(share) = segments.next() {
                    parts.push(share.to_owned());
                }
                for segment in segments {
                    push_normalized_component(&mut parts, segment);
                }
            } else if unified.len() >= 2 && unified.as_bytes()[1] == b':' {
                parts.push(unified[..2].to_owned());
                for segment in unified[2..].trim_start_matches('\\').split('\\') {
                    push_normalized_component(&mut parts, segment);
                }
            } else {
                for segment in unified.split('\\') {
                    push_normalized_component(&mut parts, segment);
                }
            }
        }
        StoragePlatform::MacOs | StoragePlatform::Linux => {
            if raw.starts_with('/') {
                parts.push("/".to_owned());
            }
            for segment in raw.split('/') {
                push_normalized_component(&mut parts, segment);
            }
        }
    }
    parts
}

/// 追加单个规范化路径段：忽略空段与当前目录，父目录回退上一个普通段。
fn push_normalized_component(parts: &mut Vec<String>, segment: &str) {
    match segment {
        "" | "." => {}
        ".." => {
            parts.pop();
        }
        other => parts.push(other.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// 用固定映射构造环境查询闭包，避免测试修改进程级环境变量。
    fn lookup_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: BTreeMap<String, OsString> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), OsString::from(value)))
            .collect();
        move |key| map.get(key).cloned()
    }

    /// 验证 Windows 默认路径覆盖 Roaming/Local 分离且开发、测试、正式目录互异。
    #[test]
    fn windows_default_paths_are_separated_by_environment() {
        let lookup = lookup_from(&[
            ("APPDATA", r"C:\Users\tester\AppData\Roaming"),
            ("LOCALAPPDATA", r"C:\Users\tester\AppData\Local"),
        ]);
        let production = resolve_default_paths(
            StorageEnvironment::Production,
            StoragePlatform::Windows,
            &lookup,
        )
        .expect("生产路径解析成功");
        let development = resolve_default_paths(
            StorageEnvironment::Development,
            StoragePlatform::Windows,
            &lookup,
        )
        .expect("开发路径解析成功");
        let test =
            resolve_default_paths(StorageEnvironment::Test, StoragePlatform::Windows, &lookup)
                .expect("测试路径解析成功");
        assert_eq!(
            production.config_dir(),
            Path::new(r"C:\Users\tester\AppData\Roaming\Runba\config")
        );
        assert_eq!(
            production.data_dir(),
            Path::new(r"C:\Users\tester\AppData\Roaming\Runba\data")
        );
        assert_eq!(
            production.cache_dir(),
            Path::new(r"C:\Users\tester\AppData\Local\Runba\cache")
        );
        assert_eq!(
            production.log_dir(),
            Path::new(r"C:\Users\tester\AppData\Local\Runba\logs")
        );
        assert_ne!(production.data_dir(), development.data_dir());
        assert_ne!(production.data_dir(), test.data_dir());
        assert_ne!(development.data_dir(), test.data_dir());
        assert_ne!(production.data_dir(), production.cache_dir());
    }

    /// 验证 macOS 与 Linux 的 XDG 规则以及环境变量缺失时的明确恢复动作。
    #[test]
    fn macos_and_linux_default_paths_follow_platform_conventions() {
        let mac_lookup = lookup_from(&[("HOME", "/Users/tester")]);
        let mac = resolve_default_paths(
            StorageEnvironment::Production,
            StoragePlatform::MacOs,
            &mac_lookup,
        )
        .expect("macOS 路径解析成功");
        assert_eq!(
            mac.config_dir(),
            Path::new("/Users/tester/Library/Application Support/Runba/config")
        );
        assert_eq!(
            mac.cache_dir(),
            Path::new("/Users/tester/Library/Caches/Runba")
        );
        assert_eq!(mac.log_dir(), Path::new("/Users/tester/Library/Logs/Runba"));

        let linux_lookup = lookup_from(&[
            ("HOME", "/home/tester"),
            ("XDG_CONFIG_HOME", "/home/tester/.cfg"),
            ("XDG_DATA_HOME", "/home/tester/.local/share"),
            ("XDG_CACHE_HOME", "/home/tester/.cache"),
            ("XDG_STATE_HOME", "/home/tester/.local/state"),
        ]);
        let linux = resolve_default_paths(
            StorageEnvironment::Development,
            StoragePlatform::Linux,
            &linux_lookup,
        )
        .expect("Linux 路径解析成功");
        assert_eq!(
            linux.config_dir(),
            Path::new("/home/tester/.cfg/runba-development")
        );
        assert_eq!(
            linux.data_dir(),
            Path::new("/home/tester/.local/share/runba-development")
        );
        assert_eq!(
            linux.cache_dir(),
            Path::new("/home/tester/.cache/runba-development")
        );
        assert_eq!(
            linux.log_dir(),
            Path::new("/home/tester/.local/state/runba-development/logs")
        );

        let empty = lookup_from(&[]);
        let error = resolve_default_paths(
            StorageEnvironment::Production,
            StoragePlatform::Linux,
            &empty,
        )
        .expect_err("缺少 HOME 应返回环境缺失错误");
        assert_eq!(error.kind(), StorageErrorKind::PathUnavailable);
        assert_eq!(
            error.recovery(),
            &RecoveryAction::SetEnvironmentVariable { variable: "HOME" }
        );
    }

    /// Windows 布局重叠校验必须在任意宿主上都按反斜杠组件比较，避免在 Linux/macOS
    /// 上把嵌套 Windows 路径误当成两个互不相干的单段字符串。
    #[test]
    fn windows_layout_validation_is_host_independent() {
        let error = StoragePaths::from_parts_for(
            StoragePlatform::Windows,
            StorageEnvironment::Production,
            PathBuf::from(r"C:\Users\tester\AppData\Roaming\Runba\config"),
            PathBuf::from(r"C:\Users\tester\AppData\Roaming\Runba\data"),
            PathBuf::from(r"C:\Users\tester\AppData\Roaming\Runba\data\cache"),
            PathBuf::from(r"C:\Users\tester\AppData\Local\Runba\logs"),
        )
        .expect_err("嵌套 Windows 缓存目录应被拒绝");
        assert_eq!(error.kind(), StorageErrorKind::InvalidLayout);
    }

    /// 验证同根下三种环境目录不碰撞，且重叠或相对目录被布局校验拒绝。
    #[test]
    fn isolated_roots_are_namespaced_and_layout_rejects_overlap() {
        let root = std::env::temp_dir().join("runba-paths-unit-root");
        let development =
            StoragePaths::under_root(StorageEnvironment::Development, &root).expect("开发隔离路径");
        let test = StoragePaths::under_root(StorageEnvironment::Test, &root).expect("测试隔离路径");
        assert_ne!(development.data_dir(), test.data_dir());
        assert!(test.data_dir().ends_with(Path::new("runba-test/data")));

        let error = StoragePaths::from_parts(
            StorageEnvironment::Test,
            root.join("config"),
            root.join("data"),
            root.join("data").join("cache"),
            root.join("logs"),
        )
        .expect_err("缓存嵌在数据目录内应被拒绝");
        assert_eq!(error.kind(), StorageErrorKind::InvalidLayout);

        let relative = StoragePaths::under_root(StorageEnvironment::Test, Path::new("relative"));
        assert_eq!(
            relative.expect_err("相对根目录应被拒绝").kind(),
            StorageErrorKind::InvalidLayout
        );
    }

    /// 验证实际创建四个目录后布局有效，且文件占用目录路径会明确失败。
    #[test]
    fn ensure_created_builds_directories_and_rejects_file_collision() {
        let mut workspace = crate::IsolatedWorkspace::create("p06-paths").expect("创建隔离目录");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, workspace.root()).expect("构造路径");
        paths.ensure_created().expect("创建标准目录");
        assert!(paths.data_dir().is_dir());
        assert!(paths.cache_dir().is_dir());
        assert!(paths.log_dir().is_dir());
        assert_ne!(paths.data_dir(), paths.cache_dir());

        let blocked = StoragePaths::under_root(StorageEnvironment::Production, workspace.root())
            .expect("构造阻塞路径");
        fs::create_dir_all(
            blocked
                .data_dir()
                .parent()
                .expect("构造后的数据目录应有父目录"),
        )
        .expect("创建阻塞路径父目录");
        fs::write(blocked.data_dir(), b"occupied").expect("在数据目录位置写入占位文件");
        let error = blocked.ensure_created().expect_err("目录被文件占用应失败");
        assert_eq!(error.kind(), StorageErrorKind::InvalidLayout);

        workspace.cleanup().expect("清理隔离目录");
    }
}
