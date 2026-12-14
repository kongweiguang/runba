// @author kongweiguang

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};

use crate::error::{
    RecoveryAction, StorageError, StorageErrorKind, from_io_error, from_sqlite_error,
};
use crate::paths::StoragePaths;
use crate::schema::{CURRENT_SCHEMA_VERSION, read_user_version};

const SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

static NEXT_PREFLIGHT_ID: AtomicU64 = AtomicU64::new(1);

/// 数据库无损预检结果；区分全新安装、健康、损坏和较新版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DatabaseState {
    Missing,
    Healthy(u32),
    Corrupt(String),
    Newer(u32),
}

/// 检查文件头是否为 SQLite 3 格式；空文件视为可初始化的新库而不是损坏。
pub(crate) fn check_sqlite_header(path: &Path) -> Result<bool, StorageError> {
    let mut file =
        File::open(path).map_err(|error| from_io_error("inspect-header", path, error))?;
    let metadata = file
        .metadata()
        .map_err(|error| from_io_error("inspect-header", path, error))?;
    if metadata.len() == 0 {
        return Ok(true);
    }
    if metadata.len() < 16 {
        return Ok(false);
    }
    let mut header = [0_u8; 16];
    file.read_exact(&mut header)
        .map_err(|error| from_io_error("inspect-header", path, error))?;
    Ok(&header == b"SQLite format 3\0")
}

/// 拼接 SQLite 侧车文件名，例如 `runba.sqlite3-wal`，避免误改主文件扩展名。
pub(crate) fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    let mut raw = base.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

/// 返回主文件旁已存在的侧车文件及其长度，不跟随 SQLite 打开流程或修改任何文件。
fn existing_sidecars(db_path: &Path) -> Result<Vec<(&'static str, u64)>, StorageError> {
    let mut sidecars = Vec::new();
    for suffix in SIDECAR_SUFFIXES {
        let path = sidecar_path(db_path, suffix);
        match fs::metadata(&path) {
            Ok(metadata) => sidecars.push((suffix, metadata.len())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(from_io_error("inspect-sidecar", &path, error)),
        }
    }
    Ok(sidecars)
}

/// 对原始数据库文件做无损预检，返回状态而不执行任何写入、日志回放或 WAL checkpoint。
///
/// 没有活动侧车时使用 `immutable=1` 只读连接；存在非空 WAL/journal 等侧车时，
/// 先把主库与 wal/journal 复制到系统临时快照目录，再在副本上让 SQLite 恢复和
/// 检查，从而读取 WAL 中最新的 `user_version` 与完整性结果而不触碰原件。
pub(crate) fn inspect_sqlite_path(
    path: &Path,
    verify_on_open: bool,
) -> Result<DatabaseState, StorageError> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let sidecars = existing_sidecars(path)?;
            if sidecars.is_empty() {
                return Ok(DatabaseState::Missing);
            }
            let names: Vec<&str> = sidecars.iter().map(|(suffix, _)| *suffix).collect();
            return Ok(DatabaseState::Corrupt(format!(
                "数据库主文件缺失但存在侧车文件（{}），拒绝按全新数据库初始化",
                names.join("、")
            )));
        }
        Err(error) => return Err(from_io_error("inspect-database", path, error)),
    };
    if !metadata.is_file() {
        return Err(StorageError::new(
            StorageErrorKind::InvalidLayout,
            "inspect-database",
            "数据库路径不是普通文件",
            RecoveryAction::ReviewStorageLayout,
        )
        .with_path(path));
    }
    let sidecars = existing_sidecars(path)?;
    if metadata.len() == 0 {
        if sidecars.is_empty() {
            return Ok(DatabaseState::Healthy(0));
        }
        return Ok(DatabaseState::Corrupt(
            "数据库主文件为空但存在侧车文件，拒绝按全新数据库初始化".to_owned(),
        ));
    }
    if !check_sqlite_header(path)? {
        return Ok(DatabaseState::Corrupt(
            "数据库文件头不是 SQLite 3 格式".to_owned(),
        ));
    }
    let has_active_sidecar = sidecars.iter().any(|(_, len)| *len > 0);
    if has_active_sidecar {
        inspect_snapshot_copy(path, verify_on_open)
    } else {
        inspect_immutable(path, verify_on_open)
    }
}

/// 使用 SQLite immutable URI 只读检查无侧车单文件，保证不会创建 shm/journal 或写盘。
fn inspect_immutable(path: &Path, verify_on_open: bool) -> Result<DatabaseState, StorageError> {
    let uri = immutable_uri(path);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_URI;
    let connection = match Connection::open_with_flags(&uri, flags) {
        Ok(connection) => connection,
        Err(error) => return classify_inspection_error(path, error),
    };
    let _ = connection.busy_timeout(Duration::from_millis(250));
    inspect_connection(&connection, path, verify_on_open)
}

/// 在隔离临时副本上执行需要 WAL/热日志恢复的预检，原件与侧车只被读取复制。
fn inspect_snapshot_copy(path: &Path, verify_on_open: bool) -> Result<DatabaseState, StorageError> {
    let snapshot = TempInspectionDir::create()?;
    let copy_main = snapshot.path.join("database.sqlite3");
    fs::copy(path, &copy_main).map_err(|error| from_io_error("preflight-snapshot", path, error))?;
    // shm 是可重建共享索引，不复制；仅复制主库、WAL 和回滚日志让副本自行恢复。
    for suffix in ["-wal", "-journal"] {
        let source = sidecar_path(path, suffix);
        match fs::metadata(&source) {
            Ok(metadata) if metadata.len() > 0 => {
                let destination = sidecar_path(&copy_main, suffix);
                fs::copy(&source, &destination)
                    .map_err(|error| from_io_error("preflight-snapshot", &source, error))?;
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(from_io_error("preflight-snapshot", &source, error)),
        }
    }
    let connection = match Connection::open(&copy_main) {
        Ok(connection) => connection,
        Err(error) => return classify_inspection_error(path, error),
    };
    let _ = connection.busy_timeout(Duration::from_millis(250));
    let result = inspect_connection(&connection, path, verify_on_open);
    drop(connection);
    result
}

/// 在只读或副本连接上读取最新版本与完整性检查结果，并把损坏映射为状态而不是写入。
fn inspect_connection(
    connection: &Connection,
    original_path: &Path,
    verify_on_open: bool,
) -> Result<DatabaseState, StorageError> {
    let version = match read_user_version(connection, "inspect-database", original_path) {
        Ok(version) => version,
        Err(error) if error.kind() == StorageErrorKind::Corrupt => {
            return Ok(DatabaseState::Corrupt(error.message().to_owned()));
        }
        Err(error) => return Err(error),
    };
    if version > CURRENT_SCHEMA_VERSION {
        return Ok(DatabaseState::Newer(version));
    }
    if verify_on_open {
        match connection.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0)) {
            Ok(check) if check.eq_ignore_ascii_case("ok") => {}
            Ok(check) => {
                return Ok(DatabaseState::Corrupt(format!(
                    "数据库完整性检查未通过：{check}"
                )));
            }
            Err(error) => {
                let mapped = from_sqlite_error("integrity-check", original_path, error);
                if mapped.kind() == StorageErrorKind::Corrupt {
                    return Ok(DatabaseState::Corrupt(mapped.message().to_owned()));
                }
                return Err(mapped);
            }
        }
    }
    Ok(DatabaseState::Healthy(version))
}

/// 把打开/读取连接时的 SQLite 错误分类：损坏返回状态，其他权限或 I/O 错误继续传播。
fn classify_inspection_error(
    path: &Path,
    error: rusqlite::Error,
) -> Result<DatabaseState, StorageError> {
    let mapped = from_sqlite_error("inspect-database", path, error);
    if mapped.kind() == StorageErrorKind::Corrupt {
        Ok(DatabaseState::Corrupt(mapped.message().to_owned()))
    } else {
        Err(mapped)
    }
}

/// 把普通文件路径转换为 SQLite URI；Windows 反斜杠统一为斜杠并转义空格、`?`、`#`、`%`。
fn immutable_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let normalized = if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    };
    let mut encoded = String::with_capacity(normalized.len() + 8);
    for byte in normalized.as_bytes() {
        let ch = *byte;
        if ch.is_ascii_alphanumeric() || matches!(ch, b'/' | b':' | b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(ch));
        } else {
            encoded.push_str(&format!("%{ch:02X}"));
        }
    }
    if cfg!(windows) {
        format!("file:///{encoded}?immutable=1")
    } else {
        format!("file://{encoded}?immutable=1")
    }
}

/// 系统临时目录中的一次性预检副本；Drop 时尽力递归删除，不触碰任何用户目录。
struct TempInspectionDir {
    path: PathBuf,
}

impl TempInspectionDir {
    /// 创建唯一临时目录，避免并行预检共用文件名导致互相覆盖或删除。
    fn create() -> Result<Self, StorageError> {
        let base = std::env::temp_dir();
        for _ in 0..16 {
            let unique = NEXT_PREFLIGHT_ID.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = base.join(format!(
                "runba-preflight-{}-{nanos}-{unique}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(StorageError::new(
                        StorageErrorKind::Io,
                        "preflight-snapshot",
                        format!("无法创建数据库预检临时目录：{error}"),
                        RecoveryAction::Retry,
                    )
                    .with_path(path));
                }
            }
        }
        Err(StorageError::new(
            StorageErrorKind::Io,
            "preflight-snapshot",
            "多次尝试后仍无法创建唯一的数据库预检临时目录",
            RecoveryAction::Retry,
        ))
    }
}

impl Drop for TempInspectionDir {
    /// 预检副本只含临时数据，连接释放后删除整个目录；失败时不掩盖原始业务错误。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 检查数据库路径状态，复用无损预检逻辑供恢复入口判定是否需要处理。
pub(crate) fn inspect_database_state(paths: &StoragePaths) -> Result<DatabaseState, StorageError> {
    inspect_sqlite_path(&paths.database_path(), true)
}
