// @author kongweiguang

//! 单实例锁、用户隔离运行目录与 profile 路径派生。

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::desktop::DesktopSession;

unsafe extern "C" {
    fn geteuid() -> u32;
}

/// macOS 的 `sun_path` 上限为 104 字节，预留 NUL 与余量后统一限制为 100 字节。
const SOCKET_PATH_LIMIT: usize = 100;
const LOCK_FILE_NAME: &str = "session.lock";
const SOCKET_FILE_NAME: &str = "session.sock";

/// 单个 profile 的隔离路径集合；目录权限固定为 0700，文件固定为 0600。
#[derive(Debug, Clone)]
pub(crate) struct RuntimePaths {
    pub(crate) lock_path: PathBuf,
    pub(crate) socket_path: PathBuf,
    pub(crate) profile_label: String,
    pub(crate) uid: u32,
}

/// 单实例锁的失败分类；上层据此区分“已有实例”和真实的文件系统故障。
#[derive(Debug)]
pub(crate) enum LockFailure {
    AlreadyRunning,
    Error(String),
}

/// 持有会话期间必须保持存活的文件锁；进程崩溃时由内核自动释放。
#[derive(Debug)]
pub(crate) struct SessionLock {
    _file: File,
}

/// 校验 profile 字符与长度，约束与平台共享 `session::validate_profile` 保持一致。
///
/// 本模块保持 std-only 以便在隔离工程中独立编译验证，因此这里重复实现同一规则；
/// 只允许 ASCII 字母、数字、点、下划线和连字符，长度 1–64 字节，不隐式修剪空白。
pub(crate) fn validate_profile(profile: &str) -> Result<(), String> {
    if profile.is_empty() {
        return Err("profile 不能为空".to_owned());
    }
    if profile.len() > 64 {
        return Err("profile 长度不能超过 64 字节".to_owned());
    }
    if !profile
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
    {
        return Err(format!(
            "profile `{profile}` 只允许 ASCII 字母、数字、点、下划线和连字符"
        ));
    }
    Ok(())
}

/// 解析并准备 profile 的运行目录，供 `start` 使用。
///
/// 优先使用权限安全的 `XDG_RUNTIME_DIR`，否则退到 `/tmp/runba-<uid>`；
/// macOS 固定使用短路径避免 Unix 套接字路径超长。所有目录创建后复核所有者与
/// 权限，防止同机其他用户通过宽松目录接管套接字。
pub(crate) fn prepare(profile: &str, mode: DesktopSession) -> Result<RuntimePaths, String> {
    let uid = current_uid()?;
    let component = profile_component(profile)?;
    let primary = primary_base_dir(mode, uid);
    let mut base = primary;
    if !socket_fits(&base, &component) {
        let fallback = PathBuf::from(format!("/tmp/runba-{uid}"));
        if !socket_fits(&fallback, &component) {
            return Err(format!(
                "Unix 套接字路径超过 {SOCKET_PATH_LIMIT} 字节，请缩短 profile 或设置较短的 XDG_RUNTIME_DIR"
            ));
        }
        base = fallback;
    }
    for_base(&base, profile, uid, true)
}

/// 解析客户端使用的路径但不创建目录；没有会话时调用方会得到明确的未运行错误。
pub(crate) fn resolve(profile: &str, mode: DesktopSession) -> Result<RuntimePaths, String> {
    let uid = current_uid()?;
    let component = profile_component(profile)?;
    let mut base = primary_base_dir(mode, uid);
    if !socket_fits(&base, &component) {
        base = PathBuf::from(format!("/tmp/runba-{uid}"));
        if !socket_fits(&base, &component) {
            return Err(format!(
                "Unix 套接字路径超过 {SOCKET_PATH_LIMIT} 字节，请缩短 profile 或设置较短的 XDG_RUNTIME_DIR"
            ));
        }
    }
    for_base(&base, profile, uid, false)
}

/// 在指定基础目录下派生 profile 路径；测试与生产共用同一命名和权限校验。
pub(crate) fn for_base(
    base: &Path,
    profile: &str,
    uid: u32,
    create: bool,
) -> Result<RuntimePaths, String> {
    let component = profile_component(profile)?;
    let profile_dir = base.join(component);
    let lock_path = profile_dir.join(LOCK_FILE_NAME);
    let socket_path = profile_dir.join(SOCKET_FILE_NAME);
    check_socket_length(&socket_path)?;

    if create {
        ensure_private_dir(base, uid)?;
        ensure_private_dir(&profile_dir, uid)?;
    } else {
        validate_private_dir_if_exists(base, uid)?;
        validate_private_dir_if_exists(&profile_dir, uid)?;
    }

    Ok(RuntimePaths {
        lock_path,
        socket_path,
        profile_label: profile_label(profile),
        uid,
    })
}

/// 为 `start` 获取独占文件锁；已有实例运行时立即返回 `AlreadyRunning`。
///
/// 锁文件保留在私有运行目录中而不在退出时删除，下一次启动继续对同一 inode
/// 加锁；这样不会出现“删除旧锁文件后另一个进程锁住新 inode”的竞态。
pub(crate) fn acquire_session_lock(path: &Path, uid: u32) -> Result<SessionLock, LockFailure> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).mode(0o600);
    let file = options.open(path).map_err(|error| {
        LockFailure::Error(format!("无法打开会话锁文件 {}：{error}", path.display()))
    })?;
    let metadata = file.metadata().map_err(|error| {
        LockFailure::Error(format!("无法读取会话锁文件 {}：{error}", path.display()))
    })?;
    if !metadata.file_type().is_file() || metadata.uid() != uid {
        return Err(LockFailure::Error(format!(
            "会话锁文件 {} 被其他文件或用户占用",
            path.display()
        )));
    }
    if metadata.mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|error| {
            LockFailure::Error(format!(
                "无法收紧会话锁文件权限 {}：{error}",
                path.display()
            ))
        })?;
    }
    match file.try_lock() {
        Ok(()) => Ok(SessionLock { _file: file }),
        Err(std::fs::TryLockError::WouldBlock) => Err(LockFailure::AlreadyRunning),
        Err(std::fs::TryLockError::Error(error)) if error.kind() == io::ErrorKind::WouldBlock => {
            Err(LockFailure::AlreadyRunning)
        }
        Err(std::fs::TryLockError::Error(error)) => Err(LockFailure::Error(format!(
            "无法锁定会话文件 {}：{error}",
            path.display()
        ))),
    }
}

/// 非侵入式检查会话锁是否已释放：只打开已有锁文件测试 try_lock，不创建或删除锁文件。
///
/// 供 Unix `quit` 客户端等待旧实例清理完成后返回；避免用 `acquire_session_lock` 时
/// 意外创建新锁文件或与立即重启的新实例产生锁竞争。
pub(crate) fn session_lock_released(path: &Path, uid: u32) -> Result<bool, String> {
    let file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => {
            return Err(format!("无法打开会话锁文件 {}：{error}", path.display()));
        }
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("无法读取会话锁文件 {}：{error}", path.display()))?;
    if !metadata.file_type().is_file() || metadata.uid() != uid {
        return Err(format!(
            "会话锁文件 {} 被其他文件或用户占用",
            path.display()
        ));
    }
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) if error.kind() == io::ErrorKind::WouldBlock => {
            Ok(false)
        }
        Err(std::fs::TryLockError::Error(error)) => {
            Err(format!("无法检查会话锁文件 {}：{error}", path.display()))
        }
    }
}

/// 派生可读且确定性的 profile 目录名。
///
/// 原始 profile 可能包含路径分隔符或 Unicode，因此只保留少量 ASCII 前缀便于
/// 排障，完整内容经 FNV-1a 64 位散列后作为隔离键，避免目录穿越和路径过长。
fn profile_component(profile: &str) -> Result<String, String> {
    validate_profile(profile)?;
    let mut prefix = String::new();
    for character in profile.chars().take(10) {
        if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
            prefix.push(character.to_ascii_lowercase());
        } else {
            break;
        }
    }
    if prefix.is_empty() {
        prefix.push('p');
    }
    Ok(format!("{prefix}-{:016x}", fnv1a64(profile.as_bytes())))
}

/// 生成只用于错误提示和日志的 profile 标签，不把控制字符直接写入终端。
fn profile_label(profile: &str) -> String {
    profile
        .chars()
        .map(|character| {
            if character.is_control() {
                '?'
            } else {
                character
            }
        })
        .take(64)
        .collect()
}

/// FNV-1a 64 位散列：只用于稳定派生目录名，不用于安全签名或口令。
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 选择用户私有运行根目录；无效或权限不足的 XDG 目录会回退到 `/tmp/runba-<uid>`。
fn primary_base_dir(mode: DesktopSession, uid: u32) -> PathBuf {
    if mode != DesktopSession::MacOs
        && let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR")
    {
        let candidate = PathBuf::from(xdg);
        if is_private_owned_dir(&candidate, uid) {
            return candidate.join("runba");
        }
    }
    PathBuf::from(format!("/tmp/runba-{uid}"))
}

/// 判断目录是否已存在、不是符号链接、归属当前用户且没有组/其他用户权限。
fn is_private_owned_dir(path: &Path, uid: u32) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            metadata.file_type().is_dir()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == uid
                && metadata.mode() & 0o077 == 0
        }
        Err(_) => false,
    }
}

/// 创建或复核私有目录；对已存在且属于当前用户的目录收紧到 0700 后再次核验。
fn ensure_private_dir(path: &Path, uid: u32) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
                return Err(format!("运行目录不是普通目录：{}", path.display()));
            }
            if metadata.uid() != uid {
                return Err(format!(
                    "运行目录 {} 属于其他用户（期望 UID {uid}）",
                    path.display()
                ));
            }
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("无法设置运行目录权限 {}：{error}", path.display()))?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return ensure_private_dir(path, uid);
                }
                Err(error) => {
                    return Err(format!("无法创建运行目录 {}：{error}", path.display()));
                }
            }
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("无法设置运行目录权限 {}：{error}", path.display()))?;
        }
        Err(error) => {
            return Err(format!("无法检查运行目录 {}：{error}", path.display()));
        }
    }
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("无法复核运行目录 {}：{error}", path.display()))?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != uid
        || metadata.mode() & 0o077 != 0
    {
        return Err(format!("运行目录 {} 权限或所有者不安全", path.display()));
    }
    Ok(())
}

/// 客户端路径解析时只检查目录若存在则必须安全，不主动创建任何目录。
fn validate_private_dir_if_exists(path: &Path, uid: u32) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink()
                || !metadata.file_type().is_dir()
                || metadata.uid() != uid
                || metadata.mode() & 0o077 != 0
            {
                return Err(format!("运行目录 {} 权限或所有者不安全", path.display()));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("无法检查运行目录 {}：{error}", path.display())),
    }
}

/// 当前进程的有效 UID；Linux 优先读 `/proc/self/status`，macOS 等直接调用 `geteuid`。
///
/// 不在主线程启动 `id -u` 外部进程，避免每次启动/客户端命令都同步等待子进程；
/// `geteuid` 是 libc 常量时间调用，且与文件系统权限检查使用的有效 UID 一致。
pub(crate) fn current_uid() -> Result<u32, String> {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                let fields: Vec<&str> = rest.split_whitespace().collect();
                if let Some(effective) = fields.get(1)
                    && let Ok(uid) = effective.parse::<u32>()
                {
                    return Ok(uid);
                }
            }
        }
    }
    // SAFETY: geteuid 无参数、无副作用，只返回当前进程有效 UID；libc 由 std 已链接。
    Ok(unsafe { geteuid() })
}

/// 套接字完整路径必须在 Unix `sun_path` 长度以内，否则提前给出明确配置错误。
fn socket_fits(base: &Path, component: &str) -> bool {
    let candidate = base.join(component).join(SOCKET_FILE_NAME);
    candidate.as_os_str().as_bytes().len() <= SOCKET_PATH_LIMIT
}

/// 校验套接字路径长度，防止 `bind`/`connect` 在系统调用阶段报晦涩错误。
fn check_socket_length(path: &Path) -> Result<(), String> {
    let len = path.as_os_str().as_bytes().len();
    if len > SOCKET_PATH_LIMIT {
        return Err(format!(
            "Unix 套接字路径 {} 为 {len} 字节，超过 {SOCKET_PATH_LIMIT} 字节上限",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    /// 测试专用临时目录：只落在系统临时目录并带唯一后缀，结束后由测试清理。
    fn temp_base(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "runba-p05u-paths-{tag}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("系统时间有效")
                .as_nanos(),
            NEXT_TEMP.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&base).expect("创建测试根目录");
        base
    }

    /// profile 名会散列并隔离到不同子目录，路径穿越字符不会改变目录层级。
    #[test]
    fn profile_paths_are_isolated_and_bounded() {
        let base = temp_base("profiles");
        let uid = current_uid().expect("读取 UID");
        let first = for_base(&base, "work", uid, true).expect("准备 work");
        let second = for_base(&base, "work", uid, true).expect("重复准备 work");
        let other = for_base(&base, "dev_test-1.0", uid, true).expect("准备其他 profile");
        let first_dir = first.socket_path.parent().expect("profile 目录");
        let second_dir = second.socket_path.parent().expect("profile 目录");
        let other_dir = other.socket_path.parent().expect("profile 目录");
        assert_eq!(first_dir, second_dir);
        assert_ne!(first_dir, other_dir);
        assert!(other_dir.starts_with(&base));
        assert!(!other_dir.to_string_lossy().contains(".."));
        assert!(fs::metadata(first_dir).expect("目录存在").is_dir());
        let mode = fs::metadata(first_dir)
            .expect("目录存在")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        let _ = fs::remove_dir_all(base);
    }

    /// 超长 profile 或 NUL 必须拒绝，避免异常输入导致目录名错误或路径越界。
    #[test]
    fn rejects_invalid_profile() {
        for bad in ["", " bad", "bad profile", "../work", "中文", "bad\n"] {
            assert!(profile_component(bad).is_err(), "应拒绝 {bad:?}");
        }
        assert!(profile_component(&"a".repeat(65)).is_err());
    }

    /// Linux 上独立打开同一锁文件会冲突，旧实例持有锁时第二次获取必须报告已运行。
    #[cfg(target_os = "linux")]
    #[test]
    fn lock_rejects_second_holder() {
        let base = temp_base("lock");
        let uid = current_uid().expect("读取 UID");
        let paths = for_base(&base, "default", uid, true).expect("准备路径");
        let first = acquire_session_lock(&paths.lock_path, uid).expect("首次加锁");
        match acquire_session_lock(&paths.lock_path, uid) {
            Err(LockFailure::AlreadyRunning) => {}
            other => panic!("第二次加锁应报告已运行：{other:?}"),
        }
        drop(first);
        acquire_session_lock(&paths.lock_path, uid).expect("释放后可再次加锁");
        let _ = fs::remove_dir_all(base);
    }
}
