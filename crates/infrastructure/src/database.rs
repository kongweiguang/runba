// @author kongweiguang

use std::fs;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::Connection;

use crate::backup::corrupt_error;
use crate::error::{
    RecoveryAction, StorageError, StorageErrorKind, from_io_error, from_sqlite_error,
};
use crate::paths::StoragePaths;
use crate::preflight::{DatabaseState, inspect_sqlite_path};
use crate::recovery::reconcile_pending_recovery;
use crate::schema::{CURRENT_SCHEMA_VERSION, MigrationFault, migrate_if_needed, read_user_version};

/// SQLite 持久化模式配置；WAL 支持并发读写，同步级别控制掉电耐久与吞吐取舍。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Synchronous {
    Normal,
    Full,
}

/// SQLite 连接配置：默认 WAL + FULL 同步、5 秒忙等待并在打开时做完整性检查。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteConfig {
    pub busy_timeout: Duration,
    pub synchronous: Synchronous,
    pub verify_on_open: bool,
}

impl Default for SqliteConfig {
    /// 默认值优先保证数据安全：打开时检查损坏与较新版本，写入采用 FULL 同步。
    fn default() -> Self {
        Self {
            busy_timeout: Duration::from_secs(5),
            synchronous: Synchronous::Full,
            verify_on_open: true,
        }
    }
}

/// 面向桌面宿主的同步 SQLite 存储句柄。
///
/// 内部用 `Mutex<Connection>` 串行化跨线程调用，但每个 `SqliteStore::open`
/// 都会创建独立 SQLite 连接，因此同一数据库允许多个句柄或多进程同时打开；
/// 桌面 UI 线程应通过 `StorageService` 把阻塞操作转到共享 Tokio 阻塞线程池。
pub struct SqliteStore {
    paths: StoragePaths,
    config: SqliteConfig,
    connection: Mutex<Connection>,
}

impl std::fmt::Debug for SqliteStore {
    /// 仅展示路径与配置，不输出数据库连接或表内容，便于测试与诊断安全打印。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStore")
            .field("paths", &self.paths)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// 打开数据库、校验布局与损坏状态、执行迁移并配置 WAL 与同步级别。
    ///
    /// 打开流程先只读判断文件头、版本与完整性，再决定是否迁移或写入配置；
    /// 较新版本或损坏文件在确认前不会被修改，原数据完整保留在磁盘上。
    pub fn open(paths: &StoragePaths, config: SqliteConfig) -> Result<Self, StorageError> {
        Self::open_with_fault(paths, config, MigrationFault::None)
    }

    /// 带内部故障注入点的打开实现；仅供 crate 内测试模拟迁移中断，不对外暴露。
    fn open_with_fault(
        paths: &StoragePaths,
        config: SqliteConfig,
        fault: MigrationFault,
    ) -> Result<Self, StorageError> {
        paths.ensure_created()?;
        reconcile_pending_recovery(paths)?;
        Self::open_after_recovery(paths, config, fault)
    }

    /// 在已处理恢复事务记录后打开数据库；供恢复事务验证新库时直接调用以避免递归回滚。
    pub(crate) fn open_after_recovery(
        paths: &StoragePaths,
        config: SqliteConfig,
        fault: MigrationFault,
    ) -> Result<Self, StorageError> {
        paths.ensure_created()?;
        let db_path = paths.database_path();
        let metadata = match fs::metadata(&db_path) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(from_io_error("open-database", &db_path, error)),
        };
        if let Some(metadata) = &metadata {
            if !metadata.is_file() {
                return Err(StorageError::new(
                    StorageErrorKind::InvalidLayout,
                    "open-database",
                    "数据库路径已被目录占用，应为普通文件",
                    RecoveryAction::ReviewStorageLayout,
                )
                .with_path(&db_path));
            }
            if metadata.permissions().readonly() {
                return Err(read_only_error(&db_path));
            }
        }
        // 正式读写前先做无损预检：覆盖损坏、较新 user_version（含 WAL 中最新页）与
        // 主库缺失但残留侧车的情况；预检失败不会打开可写连接或修改任何原件字节。
        let state = inspect_sqlite_path(&db_path, config.verify_on_open).map_err(|error| {
            if error.kind() == StorageErrorKind::Corrupt {
                corrupt_error(paths, &db_path, error.message().to_owned())
            } else {
                error
            }
        })?;
        let version = match state {
            DatabaseState::Missing => 0,
            DatabaseState::Healthy(version) => version,
            DatabaseState::Corrupt(detail) => {
                return Err(corrupt_error(paths, &db_path, detail));
            }
            DatabaseState::Newer(found) => {
                return Err(newer_schema_error(&db_path, found));
            }
        };
        let mut connection =
            Connection::open(&db_path).map_err(|error| map_open_error(paths, &db_path, error))?;
        connection
            .busy_timeout(config.busy_timeout)
            .map_err(|error| from_sqlite_error("open-database", &db_path, error))?;
        // 即使版本已是当前值也要调用迁移入口，以便清理“提交后未清标记”的残留。
        migrate_if_needed(&mut connection, paths, &db_path, version, fault)?;
        configure_connection(&connection, paths, &db_path, &config)?;
        Ok(Self {
            paths: paths.clone(),
            config,
            connection: Mutex::new(connection),
        })
    }

    /// 返回该句柄绑定的目录布局，供调用方派生备份、索引与缓存路径。
    pub fn paths(&self) -> &StoragePaths {
        &self.paths
    }

    /// 返回打开时使用的 SQLite 配置副本。
    pub fn config(&self) -> &SqliteConfig {
        &self.config
    }

    /// 读取当前 Schema 版本，用于验收与迁移后核对，不暴露表内容。
    pub fn schema_version(&self) -> Result<u32, StorageError> {
        let db_path = self.paths.database_path();
        let connection = self.lock_connection()?;
        read_user_version(&connection, "schema-version", &db_path)
    }

    /// 执行 SQLite 快速完整性检查，供健康检查或恢复后确认数据库可用。
    pub fn verify_integrity(&self) -> Result<(), StorageError> {
        let db_path = self.paths.database_path();
        let connection = self.lock_connection()?;
        verify_integrity_connection(&connection, &self.paths, &db_path)
    }

    /// 获取连接互斥锁；锁中毒说明此前持有线程 panic，返回可重试错误而不 panic。
    pub(crate) fn lock_connection(&self) -> Result<MutexGuard<'_, Connection>, StorageError> {
        self.connection.lock().map_err(|_| {
            StorageError::new(
                StorageErrorKind::Sqlite,
                "database-lock",
                "数据库连接互斥锁已损坏，需重新打开存储句柄",
                RecoveryAction::Retry,
            )
            .with_path(self.paths.database_path())
        })
    }
}

/// 构造数据库文件只读错误，明确原文件未被修改并给出权限修复路径。
fn read_only_error(db_path: &Path) -> StorageError {
    StorageError::new(
        StorageErrorKind::ReadOnly,
        "open-database",
        "数据库文件为只读，无法打开读写存储",
        RecoveryAction::FixPermissions {
            path: db_path.to_path_buf(),
        },
    )
    .with_path(db_path)
}

/// 构造较新 Schema 错误，保留原件并提示升级程序或显式备份恢复。
fn newer_schema_error(db_path: &Path, found_schema: u32) -> StorageError {
    StorageError::new(
        StorageErrorKind::NewerSchema,
        "open-database",
        format!(
            "数据库 Schema 版本 {found_schema} 高于当前程序支持的 {CURRENT_SCHEMA_VERSION}，已拒绝修改原件"
        ),
        RecoveryAction::UpgradeApplication {
            found_schema,
            supported_schema: CURRENT_SCHEMA_VERSION,
        },
    )
    .with_path(db_path)
}

/// 映射 SQLite 打开错误；损坏类错误替换为带备份提示的明确恢复动作。
fn map_open_error(paths: &StoragePaths, db_path: &Path, error: rusqlite::Error) -> StorageError {
    let mapped = from_sqlite_error("open-database", db_path, error);
    if mapped.kind() == StorageErrorKind::Corrupt {
        corrupt_error(paths, db_path, mapped.message().to_owned())
    } else {
        mapped
    }
}

/// 使用快速完整性检查判断数据库是否损坏，失败时保留原件并返回恢复动作。
fn verify_integrity_connection(
    connection: &Connection,
    paths: &StoragePaths,
    db_path: &Path,
) -> Result<(), StorageError> {
    match connection.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0)) {
        Ok(check) if check.eq_ignore_ascii_case("ok") => Ok(()),
        Ok(check) => Err(corrupt_error(
            paths,
            db_path,
            format!("数据库完整性检查未通过：{check}"),
        )),
        Err(error) => {
            let mapped = from_sqlite_error("integrity-check", db_path, error);
            if mapped.kind() == StorageErrorKind::Corrupt {
                Err(corrupt_error(paths, db_path, mapped.message().to_owned()))
            } else {
                Err(mapped)
            }
        }
    }
}

/// 配置连接级 PRAGMA：外键开启、WAL 日志和指定同步级别。
///
/// 配置放在版本检查与迁移之后，确保较新版本和损坏文件在此之前不会被 WAL
/// 切换等写操作触碰；只读目录或侧车文件权限问题会在此映射为权限恢复错误。
fn configure_connection(
    connection: &Connection,
    paths: &StoragePaths,
    db_path: &Path,
    config: &SqliteConfig,
) -> Result<(), StorageError> {
    let _ = paths;
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|error| from_sqlite_error("configure-database", db_path, error))?;
    let mode: String = connection
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .map_err(|error| from_sqlite_error("configure-database", db_path, error))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::new(
            StorageErrorKind::Sqlite,
            "configure-database",
            format!("SQLite 未能切换到 WAL 日志模式，实际返回：{mode}"),
            RecoveryAction::Retry,
        )
        .with_path(db_path));
    }
    let synchronous_sql = match config.synchronous {
        Synchronous::Normal => "PRAGMA synchronous = NORMAL;",
        Synchronous::Full => "PRAGMA synchronous = FULL;",
    };
    connection
        .execute_batch(synchronous_sql)
        .map_err(|error| from_sqlite_error("configure-database", db_path, error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IsolatedWorkspace;
    use crate::backup::{DatabaseState, inspect_database_state, list_backups};
    use crate::paths::{StorageEnvironment, StoragePaths};
    use crate::schema::MigrationFault;
    use crate::settings::SettingsStore;
    use rusqlite::Connection as RawConnection;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    /// 捕获主库与全部存在侧车的原始字节，用于断言预检失败不改写任何原件文件。
    fn capture_database_files(paths: &StoragePaths) -> BTreeMap<String, Vec<u8>> {
        let mut snapshot = BTreeMap::new();
        let db_path = paths.database_path();
        if let Ok(bytes) = fs::read(&db_path) {
            snapshot.insert("main".to_owned(), bytes);
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let path = crate::preflight::sidecar_path(&db_path, suffix);
            if let Ok(bytes) = fs::read(&path) {
                snapshot.insert(suffix.to_owned(), bytes);
            }
        }
        snapshot
    }

    /// 为测试构造根目录下的隔离测试路径，避免触碰任何正式目录。
    fn test_paths(workspace: &IsolatedWorkspace) -> StoragePaths {
        StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造隔离测试路径")
    }

    /// 手工创建 v1 数据库并写入一条设置，用于验证升级到 v2 的迁移与中断恢复。
    fn create_v1_database(paths: &StoragePaths) {
        fs::create_dir_all(paths.data_dir()).expect("创建数据目录");
        let connection = RawConnection::open(paths.database_path()).expect("打开原始 v1 数据库");
        connection
            .execute_batch(
                "CREATE TABLE settings (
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
                INSERT INTO settings(namespace, key, value_json, updated_at_ms)
                VALUES ('app', 'theme', '\"dark\"', 1);
                PRAGMA user_version = 1;",
            )
            .expect("初始化 v1 Schema");
    }

    /// 读取原始版本号用于核对失败迁移确实回滚，不通过被测打开流程。
    fn raw_user_version(paths: &StoragePaths) -> i64 {
        let connection = RawConnection::open_with_flags(
            paths.database_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("只读打开数据库");
        connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("读取 user_version")
    }

    /// 验证新库初始化到当前版本，双句柄同时打开可互相看到写入与配置。
    #[test]
    fn multiple_opened_stores_share_data_and_schema() {
        let mut workspace = IsolatedWorkspace::create("p06-multi-open").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let first =
            Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("打开第一个句柄"));
        let second =
            Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("打开第二个句柄"));
        assert_eq!(
            first.schema_version().expect("版本"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(
            second.schema_version().expect("版本"),
            CURRENT_SCHEMA_VERSION
        );

        let first_settings = SettingsStore::new(first.clone());
        let second_settings = SettingsStore::new(second.clone());
        first_settings
            .set("app", "theme", &serde_json::json!({"mode": "dark"}))
            .expect("第一个句柄写入");
        assert_eq!(
            second_settings.get("app", "theme").expect("第二个句柄读取"),
            Some(serde_json::json!({"mode": "dark"}))
        );
        second_settings
            .set("app", "theme", &serde_json::json!({"mode": "light"}))
            .expect("第二个句柄更新");
        assert_eq!(
            first_settings.get("app", "theme").expect("第一个句柄读取"),
            Some(serde_json::json!({"mode": "light"}))
        );
        drop(first_settings);
        drop(second_settings);
        drop(second);
        drop(first);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证并发写锁超时会映射为 Busy/Retry，而不是吞掉错误或误报损坏。
    #[test]
    fn locked_database_reports_busy_with_retry_recovery() {
        let mut workspace = IsolatedWorkspace::create("p06-busy").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let writer =
            Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("打开写句柄"));
        let writer_connection = writer.lock_connection().expect("锁定连接");
        writer_connection
            .execute_batch("BEGIN IMMEDIATE;")
            .expect("开启写事务");
        let reader_store = Arc::new(
            SqliteStore::open(
                &paths,
                SqliteConfig {
                    busy_timeout: Duration::from_millis(40),
                    ..SqliteConfig::default()
                },
            )
            .expect("打开第二个句柄"),
        );
        let reader_settings = SettingsStore::new(reader_store);
        let error = reader_settings
            .set("app", "theme", &serde_json::json!("dark"))
            .expect_err("持有写事务时应返回占用错误");
        assert_eq!(error.kind(), StorageErrorKind::Busy);
        assert_eq!(error.recovery(), &RecoveryAction::Retry);
        writer_connection
            .execute_batch("ROLLBACK;")
            .expect("回滚写事务");
        drop(writer_connection);
        drop(reader_settings);
        drop(writer);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证损坏文件头不会被修改，错误给出保留原件并新建或恢复的操作入口。
    #[test]
    fn corrupt_database_preserves_original_and_reports_recovery() {
        let mut workspace = IsolatedWorkspace::create("p06-corrupt").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        paths.ensure_created().expect("创建目录");
        let db_path = paths.database_path();
        let original = b"this is not a sqlite database at all";
        fs::write(&db_path, original).expect("写入损坏样本");
        let error =
            SqliteStore::open(&paths, SqliteConfig::default()).expect_err("损坏库应拒绝打开");
        assert_eq!(error.kind(), StorageErrorKind::Corrupt);
        assert!(matches!(
            error.recovery(),
            RecoveryAction::ResetAfterPreserving { .. }
        ));
        assert_eq!(fs::read(&db_path).expect("原文件仍存在"), original);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证显式重置先保留损坏原件到隔离区，再创建可用的新数据库。
    #[test]
    fn reset_after_preserving_quarantines_corrupt_file_and_creates_fresh_store() {
        let mut workspace = IsolatedWorkspace::create("p06-reset").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        paths.ensure_created().expect("创建目录");
        let db_path = paths.database_path();
        let original = b"broken-database-bytes-for-quarantine";
        fs::write(&db_path, original).expect("写入损坏样本");
        let report = SqliteStore::reset_after_preserving(&paths, SqliteConfig::default())
            .expect("重置应保留原件并新建");
        let preserved = report.original_preserved_at.expect("应返回隔离路径");
        assert!(report.created_fresh);
        assert!(report.restored_from.is_none());
        assert_eq!(report.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(fs::read(&preserved).expect("隔离副本可读"), original);
        let store = SqliteStore::open(&paths, SqliteConfig::default()).expect("新库可打开");
        assert_eq!(
            store.schema_version().expect("版本"),
            CURRENT_SCHEMA_VERSION
        );
        drop(store);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证较新版本数据库打开时保持字节不变，并返回升级程序的恢复动作。
    #[test]
    fn newer_schema_is_not_modified_and_requires_upgrade() {
        let mut workspace = IsolatedWorkspace::create("p06-newer").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        fs::create_dir_all(paths.data_dir()).expect("创建数据目录");
        let db_path = paths.database_path();
        {
            let connection = RawConnection::open(&db_path).expect("创建数据库");
            connection
                .execute_batch(
                    "CREATE TABLE future_data(id INTEGER PRIMARY KEY); PRAGMA user_version = 999;",
                )
                .expect("写入较新版本标记");
        }
        let before = fs::read(&db_path).expect("读取原件");
        let error =
            SqliteStore::open(&paths, SqliteConfig::default()).expect_err("较新版本应拒绝打开");
        assert_eq!(error.kind(), StorageErrorKind::NewerSchema);
        assert!(matches!(
            error.recovery(),
            RecoveryAction::UpgradeApplication {
                found_schema: 999,
                supported_schema: CURRENT_SCHEMA_VERSION
            }
        ));
        assert_eq!(fs::read(&db_path).expect("原件保持"), before);
        assert_eq!(
            inspect_database_state(&paths).expect("检查状态"),
            DatabaseState::Newer(999)
        );
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证 v1 升级到 v2 自动创建升级前备份、记录审计且保留设置数据。
    #[test]
    fn migration_from_v1_creates_backup_and_preserves_settings() {
        let mut workspace = IsolatedWorkspace::create("p06-migrate").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        create_v1_database(&paths);
        let store =
            Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("迁移打开成功"));
        assert_eq!(
            store.schema_version().expect("版本"),
            CURRENT_SCHEMA_VERSION
        );
        let settings = SettingsStore::new(store.clone());
        assert_eq!(
            settings.get("app", "theme").expect("读取迁移前数据"),
            Some(serde_json::json!("dark"))
        );
        let backups = list_backups(&paths).expect("列出备份");
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].schema_version, 1);
        {
            let connection = store.lock_connection().expect("锁定连接");
            let audit_versions: Vec<i64> = connection
                .prepare("SELECT version FROM migration_audit ORDER BY version")
                .expect("查询审计")
                .query_map([], |row| row.get(0))
                .expect("执行审计查询")
                .collect::<Result<Vec<_>, _>>()
                .expect("收集审计版本");
            assert_eq!(audit_versions, vec![2]);
        }
        drop(settings);
        drop(store);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证迁移中途失败会回滚事务、保留标记，再次打开幂等重试并复用同一备份。
    #[test]
    fn interrupted_migration_rolls_back_and_retries_idempotently() {
        let mut workspace = IsolatedWorkspace::create("p06-migrate-fail").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        create_v1_database(&paths);
        let error = SqliteStore::open_with_fault(
            &paths,
            SqliteConfig::default(),
            MigrationFault::DuringVersion(2),
        )
        .expect_err("模拟中断应返回迁移失败");
        assert_eq!(error.kind(), StorageErrorKind::MigrationFailed);
        assert!(matches!(
            error.recovery(),
            RecoveryAction::RetryMigration { .. }
        ));
        assert_eq!(raw_user_version(&paths), 1, "失败迁移必须回滚版本号");
        let marker = paths.migration_dir().join("pending.json");
        assert!(marker.exists(), "中断后应保留待恢复标记");
        let backups_before_retry = list_backups(&paths).expect("列出备份");
        assert_eq!(backups_before_retry.len(), 1);
        assert_eq!(backups_before_retry[0].schema_version, 1);

        let retried =
            Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("重试成功"));
        assert_eq!(
            retried.schema_version().expect("版本"),
            CURRENT_SCHEMA_VERSION
        );
        assert!(!marker.exists(), "重试成功后应清理标记");
        let settings = SettingsStore::new(retried.clone());
        assert_eq!(
            settings.get("app", "theme").expect("数据保留"),
            Some(serde_json::json!("dark"))
        );
        assert_eq!(
            list_backups(&paths).expect("备份数量").len(),
            1,
            "重试复用已有升级前备份"
        );
        drop(settings);
        drop(retried);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证提交后、清标记前中断时，重试只清理标记而不会重复执行迁移或插入重复审计。
    #[test]
    fn interrupted_after_commit_clears_marker_without_rerunning_migration() {
        let mut workspace =
            IsolatedWorkspace::create("p06-migrate-after-commit").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        create_v1_database(&paths);
        let error = SqliteStore::open_with_fault(
            &paths,
            SqliteConfig::default(),
            MigrationFault::AfterCommitBeforeClear,
        )
        .expect_err("提交后中断应返回失败以触发重试");
        assert_eq!(error.kind(), StorageErrorKind::MigrationFailed);
        assert_eq!(raw_user_version(&paths), 2);
        let marker = paths.migration_dir().join("pending.json");
        assert!(marker.exists());

        let retried =
            Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("重试清标记成功"));
        assert!(!marker.exists());
        {
            let connection = retried.lock_connection().expect("锁定连接");
            let count: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM migration_audit WHERE version = 2",
                    [],
                    |row| row.get(0),
                )
                .expect("统计审计行");
            assert_eq!(count, 1, "幂等重试不得重复执行迁移 2");
            let index_exists: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_settings_namespace_updated'",
                    [],
                    |row| row.get(0),
                )
                .expect("检查索引存在");
            assert_eq!(index_exists, 1);
        }
        let settings = SettingsStore::new(retried.clone());
        assert_eq!(
            settings.get("app", "theme").expect("数据保留"),
            Some(serde_json::json!("dark"))
        );
        drop(settings);
        drop(retried);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证全新数据库首次迁移中断后可重试成功，不尝试备份没有 Schema 版本的空库。
    #[test]
    fn fresh_database_migration_interruption_retries_cleanly() {
        let mut workspace =
            IsolatedWorkspace::create("p06-migrate-fresh-fail").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let error = SqliteStore::open_with_fault(
            &paths,
            SqliteConfig::default(),
            MigrationFault::DuringVersion(1),
        )
        .expect_err("首次迁移模拟中断应失败");
        assert_eq!(error.kind(), StorageErrorKind::MigrationFailed);
        let marker = paths.migration_dir().join("pending.json");
        assert!(marker.exists());
        let retried = Arc::new(
            SqliteStore::open(&paths, SqliteConfig::default()).expect("全新库重试迁移成功"),
        );
        assert_eq!(
            retried.schema_version().expect("版本"),
            CURRENT_SCHEMA_VERSION
        );
        assert!(!marker.exists());
        let audit: Vec<i64> = {
            let connection = retried.lock_connection().expect("锁定连接");
            connection
                .prepare("SELECT version FROM migration_audit ORDER BY version")
                .expect("查询审计")
                .query_map([], |row| row.get(0))
                .expect("执行审计查询")
                .collect::<Result<Vec<_>, _>>()
                .expect("收集审计版本")
        };
        assert_eq!(audit, vec![1, 2]);
        assert!(list_backups(&paths).expect("列出备份").is_empty());
        drop(retried);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证文件头有效但页面损坏的数据库同样被识别为 Corrupt 且原字节不被修改。
    #[test]
    fn corrupted_page_database_is_detected_without_modifying_bytes() {
        let mut workspace = IsolatedWorkspace::create("p06-corrupt-page").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let store = Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("打开存储"));
        let settings = SettingsStore::new(store.clone());
        settings
            .set("app", "theme", &serde_json::json!("saved"))
            .expect("写入值");
        drop(settings);
        drop(store);
        let db_path = paths.database_path();
        let original = fs::read(&db_path).expect("读取原始数据库");
        assert!(original.len() > 4096, "应至少包含完整第一页");
        let mut corrupted = original.clone();
        for byte in &mut corrupted[100..4096] {
            *byte ^= 0xFF;
        }
        fs::write(&db_path, &corrupted).expect("写入页面损坏样本");
        let error = SqliteStore::open(&paths, SqliteConfig::default()).expect_err("损坏页面应失败");
        assert_eq!(error.kind(), StorageErrorKind::Corrupt);
        assert_eq!(fs::read(&db_path).expect("原文件仍存在"), corrupted);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证只读数据库文件返回 ReadOnly 与权限修复动作，原文件内容不变。
    #[test]
    fn read_only_database_reports_permission_recovery_without_modification() {
        let mut workspace = IsolatedWorkspace::create("p06-readonly").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        {
            let store = SqliteStore::open(&paths, SqliteConfig::default()).expect("创建数据库");
            assert_eq!(
                store.schema_version().expect("版本"),
                CURRENT_SCHEMA_VERSION
            );
        }
        let db_path = paths.database_path();
        let before = fs::read(&db_path).expect("读取原始字节");
        let original_permissions = fs::metadata(&db_path).expect("元数据").permissions();
        let mut readonly_permissions = original_permissions.clone();
        readonly_permissions.set_readonly(true);
        fs::set_permissions(&db_path, readonly_permissions).expect("设置只读");
        let error =
            SqliteStore::open(&paths, SqliteConfig::default()).expect_err("只读库应拒绝打开");
        assert_eq!(error.kind(), StorageErrorKind::ReadOnly);
        assert!(matches!(
            error.recovery(),
            RecoveryAction::FixPermissions { .. }
        ));
        let after = fs::read(&db_path).expect("只读文件可读");
        assert_eq!(before, after);
        fs::set_permissions(&db_path, original_permissions).expect("恢复原始权限");
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 回归审查：较新 user_version 只存在于 WAL 帧时也必须在可写打开前识别且零修改。
    #[test]
    fn newer_version_only_in_wal_is_detected_without_modifying_original_files() {
        let mut workspace = IsolatedWorkspace::create("p06-wal-newer").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        fs::create_dir_all(paths.data_dir()).expect("创建数据目录");
        let source_dir = workspace.root().join("wal-source");
        fs::create_dir_all(&source_dir).expect("创建 WAL 样本目录");
        let source_db = source_dir.join("source.sqlite3");
        let source_connection = RawConnection::open(&source_db).expect("打开 WAL 样本数据库");
        source_connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE future_data(id INTEGER PRIMARY KEY);
                 INSERT INTO future_data(id) VALUES (1);
                 PRAGMA user_version = 999;",
            )
            .expect("生成仅存在于 WAL 的较新版本");
        let source_wal = crate::preflight::sidecar_path(&source_db, "-wal");
        assert!(source_wal.is_file(), "WAL 样本必须包含未 checkpoint 的 WAL");
        let target_db = paths.database_path();
        fs::copy(&source_db, &target_db).expect("复制主库样本");
        for suffix in ["-wal", "-shm", "-journal"] {
            let source = crate::preflight::sidecar_path(&source_db, suffix);
            if source.exists() {
                let target = crate::preflight::sidecar_path(&target_db, suffix);
                fs::copy(&source, &target).expect("复制侧车样本");
            }
        }
        drop(source_connection);
        let before = capture_database_files(&paths);
        assert!(before.contains_key("-wal"), "目标样本应包含非空 WAL");

        let error = SqliteStore::open(&paths, SqliteConfig::default())
            .expect_err("WAL 中的较新版本必须被拒绝");
        assert_eq!(error.kind(), StorageErrorKind::NewerSchema);
        assert!(matches!(
            error.recovery(),
            RecoveryAction::UpgradeApplication {
                found_schema: 999,
                supported_schema: CURRENT_SCHEMA_VERSION
            }
        ));
        assert_eq!(
            capture_database_files(&paths),
            before,
            "返回 NewerSchema 前不得改写主库、WAL 或 SHM 字节"
        );
        let state = inspect_database_state(&paths).expect("无损状态检查");
        assert_eq!(state, DatabaseState::Newer(999));
        assert_eq!(
            capture_database_files(&paths),
            before,
            "状态检查同样不得触发 WAL checkpoint 或改写侧车"
        );
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 回归审查：损坏主库旁存在 WAL/journal 时打开失败仍保持全部文件与目录零修改。
    #[test]
    fn corrupt_database_with_sidecars_preserves_all_original_bytes() {
        let mut workspace =
            IsolatedWorkspace::create("p06-corrupt-sidecars").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        paths.ensure_created().expect("创建目录");
        let db_path = paths.database_path();
        fs::write(&db_path, b"corrupt-main-with-sidecars").expect("写入损坏主库");
        fs::write(
            crate::preflight::sidecar_path(&db_path, "-wal"),
            b"wal-bytes-keep",
        )
        .expect("写入 WAL 占位");
        fs::write(
            crate::preflight::sidecar_path(&db_path, "-journal"),
            b"journal-bytes-keep",
        )
        .expect("写入热日志占位");
        let before = capture_database_files(&paths);
        let error =
            SqliteStore::open(&paths, SqliteConfig::default()).expect_err("损坏主库应被拒绝");
        assert_eq!(error.kind(), StorageErrorKind::Corrupt);
        assert_eq!(capture_database_files(&paths), before);
        assert!(
            !crate::preflight::sidecar_path(&db_path, "-shm").exists(),
            "预检不得为损坏库创建 shm"
        );
        workspace.cleanup().expect("清理隔离目录");
    }
}
