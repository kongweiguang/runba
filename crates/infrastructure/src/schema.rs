// @author kongweiguang

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::backup::create_backup_file;
use crate::error::{
    RecoveryAction, StorageError, StorageErrorKind, from_io_error, from_sqlite_error,
};
use crate::paths::StoragePaths;

/// 当前程序支持的最高数据库 Schema 版本。
///
/// 后续 P07/P11 扩展表结构时只能追加新的 Migration 并提高该版本号，已发布
/// 的迁移 SQL 不可修改，确保旧数据库可逐级升级并在中断后幂等重试。
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// 单个 Schema 迁移；SQL 必须可重复收敛，运行器在事务内执行并记录审计。
#[derive(Debug, Clone, Copy)]
struct Migration {
    version: u32,
    description: &'static str,
    sql: &'static str,
}

/// 有序迁移列表；版本号必须严格递增且从 1 开始连续，测试会核对这一不变量。
const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        description: "创建设置键值表与迁移审计表",
        sql: "
            CREATE TABLE settings (
                namespace TEXT NOT NULL,
                key TEXT NOT NULL,
                value_json TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (namespace, key)
            );
            CREATE TABLE migration_audit (
                version INTEGER PRIMARY KEY,
                description TEXT NOT NULL,
                applied_at_ms INTEGER NOT NULL
            );
        ",
    },
    Migration {
        version: 2,
        description: "为设置命名空间查询增加时间索引",
        sql: "
            CREATE INDEX idx_settings_namespace_updated
            ON settings(namespace, updated_at_ms DESC);
        ",
    },
];

/// 测试用故障注入点；生产路径固定使用 `None`，不暴露给外部 API。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MigrationFault {
    None,
    DuringVersion(u32),
    AfterCommitBeforeClear,
}

/// 持久化在数据目录中的待恢复迁移标记，用于识别进程在备份或提交前后中断。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct MigrationMarker {
    from_version: u32,
    target_version: u32,
    backup_file: Option<String>,
    started_at_ms: u64,
}

static NEXT_MARKER_TEMP: AtomicU64 = AtomicU64::new(1);

/// 返回待恢复迁移标记文件路径；位于数据目录而非缓存目录，清理缓存不会破坏恢复依据。
pub(crate) fn pending_marker_path(paths: &StoragePaths) -> PathBuf {
    paths.migration_dir().join("pending.json")
}

/// 读取 SQLite `user_version`，把负数或越界值视为数据库异常而不是静默截断。
pub(crate) fn read_user_version(
    conn: &Connection,
    operation: &'static str,
    db_path: &Path,
) -> Result<u32, StorageError> {
    let raw: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|error| from_sqlite_error(operation, db_path, error))?;
    u32::try_from(raw).map_err(|_| {
        StorageError::new(
            StorageErrorKind::Corrupt,
            operation,
            format!("数据库 user_version 非法：{raw}"),
            RecoveryAction::ReviewStorageLayout,
        )
        .with_path(db_path)
    })
}

/// 核对当前数据库能否运行到目标 Schema，执行迁移并维护中断恢复标记。
///
/// 每个版本迁移在独立 Immediate 事务中完成，中途失败自动回滚并保留标记；
/// 重试时复用已完成迁移与升级前备份，事务内重新读取版本避免重复执行。
/// 仅当已有用户数据（版本号大于 0）时创建升级前备份，空库初始迁移中断后
/// 重试无需也不应该备份一个没有 Schema 版本的空文件。
pub(crate) fn migrate_if_needed(
    conn: &mut Connection,
    paths: &StoragePaths,
    db_path: &Path,
    current_version: u32,
    fault: MigrationFault,
) -> Result<(), StorageError> {
    let marker_path = pending_marker_path(paths);
    let mut existing_marker = load_marker(&marker_path);
    if let Some(marker) = &existing_marker {
        if marker.target_version > CURRENT_SCHEMA_VERSION {
            return Err(StorageError::new(
                StorageErrorKind::MigrationInterrupted,
                "migration",
                format!(
                    "待恢复迁移目标版本为 {}，当前程序仅支持到 {}",
                    marker.target_version, CURRENT_SCHEMA_VERSION
                ),
                RecoveryAction::UpgradeApplication {
                    found_schema: marker.target_version,
                    supported_schema: CURRENT_SCHEMA_VERSION,
                },
            )
            .with_path(&marker_path));
        }
        if current_version >= marker.target_version {
            // 上次迁移事务已提交但标记尚未清除：验证后直接幂等清标记，不重跑迁移。
            clear_marker(
                &marker_path,
                db_path,
                &StorageError::new(
                    StorageErrorKind::MigrationFailed,
                    "migration",
                    "清理已完成的迁移标记失败",
                    RecoveryAction::RetryMigration {
                        marker_path: marker_path.clone(),
                        backup_path: None,
                    },
                ),
            )?;
            existing_marker = None;
        }
    }
    if current_version >= CURRENT_SCHEMA_VERSION {
        return Ok(());
    }

    let mut backup_file = existing_marker
        .as_ref()
        .and_then(|marker| marker.backup_file.clone())
        .filter(|name| paths.backup_dir().join(name).is_file());
    if backup_file.is_none() && current_version > 0 {
        let reason = format!("pre-migration-v{current_version}-to-v{CURRENT_SCHEMA_VERSION}");
        let backup = create_backup_file(conn, paths, &reason)?;
        backup_file = backup
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned);
    }
    let backup_path = backup_file
        .as_ref()
        .map(|name| paths.backup_dir().join(name));
    let marker = MigrationMarker {
        from_version: current_version,
        target_version: CURRENT_SCHEMA_VERSION,
        backup_file: backup_file.clone(),
        started_at_ms: existing_marker
            .as_ref()
            .map(|existing| existing.started_at_ms)
            .unwrap_or_else(now_unix_ms),
    };
    write_marker(paths, &marker, db_path)?;

    for migration in MIGRATIONS {
        if migration.version <= current_version {
            continue;
        }
        apply_migration_transaction(
            conn,
            migration,
            paths,
            db_path,
            &marker_path,
            backup_path.as_deref(),
            fault,
        )?;
    }

    // 迁移后确认数据库可读再清除标记；若检查失败保留标记和升级前备份供恢复。
    let check: String = match conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0)) {
        Ok(value) => value,
        Err(error) => {
            let mapped = from_sqlite_error("migration-verify", db_path, error);
            return Err(migration_error(
                db_path,
                &marker_path,
                backup_path.as_deref(),
                format!("迁移后完整性检查执行失败：{}", mapped.message()),
            ));
        }
    };
    if !check.eq_ignore_ascii_case("ok") {
        return Err(migration_error(
            db_path,
            &marker_path,
            backup_path.as_deref(),
            format!("迁移后完整性检查未通过：{check}"),
        ));
    }
    clear_marker(
        &marker_path,
        db_path,
        &migration_error(
            db_path,
            &marker_path,
            backup_path.as_deref(),
            "迁移完成但清理待恢复标记失败",
        ),
    )?;
    Ok(())
}

/// 在独立 Immediate 事务中执行一个版本迁移，并在事务内复核版本防止并发重复应用。
fn apply_migration_transaction(
    conn: &mut Connection,
    migration: &Migration,
    _paths: &StoragePaths,
    db_path: &Path,
    marker_path: &Path,
    backup_path: Option<&Path>,
    fault: MigrationFault,
) -> Result<(), StorageError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| {
            let mapped = from_sqlite_error("migration-begin", db_path, error);
            migration_error(
                db_path,
                marker_path,
                backup_path,
                mapped.message().to_owned(),
            )
        })?;
    let actual_version: i64 = tx
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|error| {
            let mapped = from_sqlite_error("migration-version", db_path, error);
            migration_error(
                db_path,
                marker_path,
                backup_path,
                mapped.message().to_owned(),
            )
        })?;
    if actual_version >= i64::from(migration.version) {
        // 另一连接已完成该迁移；本事务无写入，回滚即可避免覆盖并发结果。
        return Ok(());
    }
    tx.execute_batch(migration.sql).map_err(|error| {
        let mapped = from_sqlite_error("migration-sql", db_path, error);
        migration_error(
            db_path,
            marker_path,
            backup_path,
            format!(
                "迁移到版本 {} 失败：{}",
                migration.version,
                mapped.message()
            ),
        )
    })?;
    tx.execute(
        "INSERT OR REPLACE INTO migration_audit(version, description, applied_at_ms)
         VALUES (?1, ?2, ?3)",
        params![
            i64::from(migration.version),
            migration.description,
            now_unix_ms() as i64
        ],
    )
    .map_err(|error| {
        let mapped = from_sqlite_error("migration-audit", db_path, error);
        migration_error(
            db_path,
            marker_path,
            backup_path,
            mapped.message().to_owned(),
        )
    })?;
    tx.pragma_update(None, "user_version", i64::from(migration.version))
        .map_err(|error| {
            let mapped = from_sqlite_error("migration-version", db_path, error);
            migration_error(
                db_path,
                marker_path,
                backup_path,
                mapped.message().to_owned(),
            )
        })?;
    if fault == MigrationFault::DuringVersion(migration.version) {
        // 显式返回错误触发事务回滚，模拟进程在迁移提交前中断。
        return Err(migration_error(
            db_path,
            marker_path,
            backup_path,
            format!("模拟迁移到版本 {} 时中断，事务已回滚", migration.version),
        ));
    }
    tx.commit().map_err(|error| {
        let mapped = from_sqlite_error("migration-commit", db_path, error);
        migration_error(
            db_path,
            marker_path,
            backup_path,
            mapped.message().to_owned(),
        )
    })?;
    if fault == MigrationFault::AfterCommitBeforeClear
        && migration.version == CURRENT_SCHEMA_VERSION
    {
        // 模拟事务提交成功但进程在清除标记前退出，重试应只清标记而不重跑迁移。
        return Err(migration_error(
            db_path,
            marker_path,
            backup_path,
            "模拟迁移提交后、清理标记前中断",
        ));
    }
    Ok(())
}

/// 生成迁移失败错误，统一携带标记路径、升级前备份路径与幂等重试动作。
fn migration_error(
    db_path: &Path,
    marker_path: &Path,
    backup_path: Option<&Path>,
    message: impl Into<String>,
) -> StorageError {
    StorageError::new(
        StorageErrorKind::MigrationFailed,
        "migration",
        message,
        RecoveryAction::RetryMigration {
            marker_path: marker_path.to_path_buf(),
            backup_path: backup_path.map(Path::to_path_buf),
        },
    )
    .with_path(db_path)
}

/// 读取待恢复标记；不存在、损坏或字段非法都按无标记处理并清理元数据文件。
fn load_marker(marker_path: &Path) -> Option<MigrationMarker> {
    let raw = fs::read_to_string(marker_path).ok()?;
    match serde_json::from_str::<MigrationMarker>(&raw) {
        Ok(marker) => Some(marker),
        Err(_) => {
            // 标记只是恢复提示，损坏时删除后按正常流程重新备份并执行迁移。
            let _ = fs::remove_file(marker_path);
            None
        }
    }
}

/// 原子写入迁移标记：先写唯一临时文件，再重命名覆盖正式标记。
fn write_marker(
    paths: &StoragePaths,
    marker: &MigrationMarker,
    db_path: &Path,
) -> Result<(), StorageError> {
    let directory = paths.migration_dir();
    fs::create_dir_all(&directory)
        .map_err(|error| from_io_error("migration-marker", &directory, error))?;
    let marker_path = pending_marker_path(paths);
    let temp_id = NEXT_MARKER_TEMP.fetch_add(1, Ordering::Relaxed);
    let temp_path = directory.join(format!(
        "pending-{}-{}-{}.tmp",
        std::process::id(),
        now_unix_ms(),
        temp_id
    ));
    let payload = serde_json::to_vec_pretty(marker).map_err(|error| {
        StorageError::new(
            StorageErrorKind::MigrationFailed,
            "migration-marker",
            format!("序列化迁移标记失败：{error}"),
            RecoveryAction::Retry,
        )
        .with_path(&marker_path)
    })?;
    fs::write(&temp_path, payload)
        .map_err(|error| from_io_error("migration-marker", &temp_path, error))?;
    if let Err(error) = fs::rename(&temp_path, &marker_path) {
        let _ = fs::remove_file(&temp_path);
        return Err(StorageError::new(
            StorageErrorKind::MigrationFailed,
            "migration-marker",
            format!("写入迁移标记失败：{error}"),
            RecoveryAction::RetryMigration {
                marker_path: marker_path.clone(),
                backup_path: marker
                    .backup_file
                    .as_ref()
                    .map(|name| paths.backup_dir().join(name)),
            },
        )
        .with_path(&marker_path));
    }
    let _ = db_path;
    Ok(())
}

/// 删除迁移标记；不存在视为已清理，其他 I/O 失败返回传入错误供上层重试。
fn clear_marker(
    marker_path: &Path,
    _db_path: &Path,
    failure: &StorageError,
) -> Result<(), StorageError> {
    match fs::remove_file(marker_path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(failure.clone()),
    }
}

/// 返回当前 Unix 毫秒时间戳，供迁移审计与标记排序使用。
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证迁移列表版本连续递增，避免未来新增版本时漏号导致旧库无法升级。
    #[test]
    fn migration_table_is_contiguous_and_sorted() {
        assert_eq!(MIGRATIONS.len() as u32, CURRENT_SCHEMA_VERSION);
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            assert_eq!(migration.version, index as u32 + 1);
            assert!(!migration.description.trim().is_empty());
            assert!(!migration.sql.trim().is_empty());
        }
    }

    /// 验证非法标记内容读取时被忽略，损坏元数据不会阻止正常迁移流程。
    #[test]
    fn invalid_marker_is_discarded() {
        let mut workspace = crate::IsolatedWorkspace::create("p06-marker").expect("创建隔离目录");
        let paths = StoragePaths::under_root(crate::StorageEnvironment::Test, workspace.root())
            .expect("构造路径");
        fs::create_dir_all(paths.migration_dir()).expect("创建迁移目录");
        let marker_path = pending_marker_path(&paths);
        fs::write(&marker_path, b"not-json").expect("写入坏标记");
        assert_eq!(load_marker(&marker_path), None);
        assert!(!marker_path.exists());
        workspace.cleanup().expect("清理隔离目录");
    }
}
