// @author kongweiguang

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use rusqlite::backup::Backup;

use crate::database::{SqliteConfig, SqliteStore};
use crate::error::{
    RecoveryAction, StorageError, StorageErrorKind, from_io_error, from_sqlite_error,
};
use crate::paths::StoragePaths;
use crate::preflight::{check_sqlite_header, inspect_sqlite_path};

pub(crate) use crate::preflight::{DatabaseState, inspect_database_state};
use crate::recovery::{
    RecoveryFault, RecoveryOperation, inspect_original_set, new_quarantine_file,
    perform_recovery_swap, reconcile_pending_recovery,
};
use crate::schema::{CURRENT_SCHEMA_VERSION, MigrationFault};

static NEXT_BACKUP_ID: AtomicU64 = AtomicU64::new(1);

/// 一次通过完整性检查的备份文件信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub file_name: String,
    pub schema_version: u32,
    pub size_bytes: u64,
    pub created_at_unix_ms: u64,
}

/// 恢复操作结果；无论成功与否，原数据库都会先原样移入隔离区保留。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub original_preserved_at: Option<PathBuf>,
    pub restored_from: Option<PathBuf>,
    pub created_fresh: bool,
    pub schema_version: u32,
}

/// 把内部错误替换为针对损坏数据库的恢复动作，优先指向已有备份目录。
pub(crate) fn corrupt_error(
    paths: &StoragePaths,
    db_path: &Path,
    detail: impl Into<String>,
) -> StorageError {
    let recovery = if has_backup_files(paths) {
        RecoveryAction::RestoreLatestBackup {
            backup_dir: paths.backup_dir(),
        }
    } else {
        RecoveryAction::ResetAfterPreserving {
            original_path: db_path.to_path_buf(),
        }
    };
    StorageError::new(StorageErrorKind::Corrupt, "open-database", detail, recovery)
        .with_path(db_path)
}

/// 检查备份目录中是否存在候选 `.sqlite3` 文件，用于错误恢复动作选择而不修改任何文件。
pub(crate) fn has_backup_files(paths: &StoragePaths) -> bool {
    let Ok(entries) = fs::read_dir(paths.backup_dir()) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with("runba-backup-") && name.ends_with(".sqlite3")
    })
}

/// 校验单个备份文件：必须是可读 SQLite、完整性检查通过且 Schema 不高于当前程序。
///
/// 校验只使用只读连接，不创建或修改备份旁的数据库文件；失败时返回可直接
/// 指导重新选择备份的恢复动作。
pub fn validate_backup(path: &Path) -> Result<BackupInfo, StorageError> {
    let backup_dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.to_path_buf());
    let metadata = fs::metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            StorageError::new(
                StorageErrorKind::BackupNotFound,
                "validate-backup",
                "备份文件不存在",
                RecoveryAction::ChooseAnotherBackup {
                    backup_dir: backup_dir.clone(),
                },
            )
            .with_path(path)
        } else {
            from_io_error("validate-backup", path, error)
        }
    })?;
    if !metadata.is_file() {
        return Err(StorageError::new(
            StorageErrorKind::BackupInvalid,
            "validate-backup",
            "备份路径不是普通文件",
            RecoveryAction::ChooseAnotherBackup {
                backup_dir: backup_dir.clone(),
            },
        )
        .with_path(path));
    }
    if !check_sqlite_header(path)? {
        return Err(StorageError::new(
            StorageErrorKind::BackupInvalid,
            "validate-backup",
            "备份文件不是 SQLite 数据库",
            RecoveryAction::ChooseAnotherBackup { backup_dir },
        )
        .with_path(path));
    }
    let inspection = inspect_sqlite_path(path, true)
        .map_err(|error| invalid_backup_with_message(path, error.message().to_owned()))?;
    let schema_version = match inspection {
        DatabaseState::Healthy(version) => version,
        DatabaseState::Corrupt(detail) => {
            return Err(invalid_backup_with_message(path, detail));
        }
        DatabaseState::Newer(version) => {
            return Err(StorageError::new(
                StorageErrorKind::BackupInvalid,
                "validate-backup",
                format!("备份 Schema 版本 {version} 不在可恢复范围 1..={CURRENT_SCHEMA_VERSION}"),
                RecoveryAction::ChooseAnotherBackup {
                    backup_dir: path
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| PathBuf::from(".")),
                },
            )
            .with_path(path));
        }
        DatabaseState::Missing => {
            return Err(StorageError::new(
                StorageErrorKind::BackupNotFound,
                "validate-backup",
                "备份文件在预检前消失",
                RecoveryAction::ChooseAnotherBackup { backup_dir },
            )
            .with_path(path));
        }
    };
    if schema_version == 0 || schema_version > CURRENT_SCHEMA_VERSION {
        return Err(StorageError::new(
            StorageErrorKind::BackupInvalid,
            "validate-backup",
            format!(
                "备份 Schema 版本 {schema_version} 不在可恢复范围 1..={CURRENT_SCHEMA_VERSION}"
            ),
            RecoveryAction::ChooseAnotherBackup {
                backup_dir: path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from(".")),
            },
        )
        .with_path(path));
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("backup.sqlite3")
        .to_owned();
    let created_at_unix_ms = parse_created_ms(&file_name).unwrap_or_else(|| {
        metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0)
    });
    Ok(BackupInfo {
        path: path.to_path_buf(),
        file_name,
        schema_version,
        size_bytes: metadata.len(),
        created_at_unix_ms,
    })
}

/// 用已有消息构造备份无效错误，避免二次分类覆盖原始 SQLite 原因。
fn invalid_backup_with_message(path: &Path, message: String) -> StorageError {
    StorageError::new(
        StorageErrorKind::BackupInvalid,
        "validate-backup",
        message,
        RecoveryAction::ChooseAnotherBackup {
            backup_dir: path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(".")),
        },
    )
    .with_path(path)
}

/// 列出备份目录中全部通过校验的备份，按创建时间与文件名倒序排列。
///
/// 目录不存在视为没有备份；损坏或不兼容的候选文件被跳过，避免恢复流程选中
/// 坏文件，同时保留原文件供人工排查。
pub fn list_backups(paths: &StoragePaths) -> Result<Vec<BackupInfo>, StorageError> {
    let directory = paths.backup_dir();
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(from_io_error("list-backups", &directory, error)),
    };
    let mut backups = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| from_io_error("list-backups", &directory, error))?;
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if !file_name.starts_with("runba-backup-") || !file_name.ends_with(".sqlite3") {
            continue;
        }
        if let Ok(info) = validate_backup(&entry.path()) {
            backups.push(info);
        }
    }
    backups.sort_by(|left, right| {
        (right.created_at_unix_ms, &right.file_name)
            .cmp(&(left.created_at_unix_ms, &left.file_name))
    });
    Ok(backups)
}

/// 从备份目录选择最新有效备份；没有有效备份时返回 None。
pub(crate) fn latest_valid_backup(
    paths: &StoragePaths,
) -> Result<Option<BackupInfo>, StorageError> {
    Ok(list_backups(paths)?.into_iter().next())
}

/// 使用 rusqlite 在线备份 API 生成一致性备份，先写临时文件校验成功后再原子改名。
///
/// 备份独立成单文件（DELETE 日志模式）以避免依赖 WAL/SHM 侧车；失败时清理临时
/// 文件，不留下看似可用但内容不完整的正式备份。
pub(crate) fn create_backup_file(
    connection: &Connection,
    paths: &StoragePaths,
    reason: &str,
) -> Result<BackupInfo, StorageError> {
    let directory = paths.backup_dir();
    fs::create_dir_all(&directory)
        .map_err(|error| from_io_error("backup-create", &directory, error))?;
    let now_ms = now_unix_ms();
    let sequence = NEXT_BACKUP_ID.fetch_add(1, Ordering::Relaxed);
    let safe_reason = sanitize_reason(reason);
    let file_name = format!("runba-backup-{now_ms:013}-{sequence:06}-{safe_reason}.sqlite3");
    let final_path = directory.join(&file_name);
    let temp_path = directory.join(format!(
        ".runba-backup-tmp-{}-{now_ms}-{sequence}.sqlite3",
        std::process::id()
    ));
    let outcome = (|| -> Result<(), StorageError> {
        let mut destination = Connection::open(&temp_path)
            .map_err(|error| from_sqlite_error("backup-create", &temp_path, error))?;
        {
            let backup = Backup::new(connection, &mut destination)
                .map_err(|error| from_sqlite_error("backup-create", &temp_path, error))?;
            backup
                .run_to_completion(128, Duration::from_millis(5), None)
                .map_err(|error| from_sqlite_error("backup-create", &temp_path, error))?;
        }
        // 备份完成前目标连接处于备份模式，结束后切回普通单文件日志模式以便只读校验。
        let _mode: String = destination
            .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
            .map_err(|error| from_sqlite_error("backup-create", &temp_path, error))?;
        drop(destination);
        let _validated = validate_backup(&temp_path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&temp_path)
            .map_err(|error| from_io_error("backup-sync", &temp_path, error))?;
        file.sync_all()
            .map_err(|error| from_io_error("backup-sync", &temp_path, error))?;
        drop(file);
        fs::rename(&temp_path, &final_path)
            .map_err(|error| from_io_error("backup-create", &final_path, error))?;
        Ok(())
    })();
    if let Err(error) = outcome {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    validate_backup(&final_path)
}

/// 把备份文件名中的 13 位毫秒时间戳提取出来，供恢复时按时间排序。
fn parse_created_ms(file_name: &str) -> Option<u64> {
    file_name.split('-').find_map(|part| {
        if part.len() == 13 && part.chars().all(|ch| ch.is_ascii_digit()) {
            part.parse::<u64>().ok()
        } else {
            None
        }
    })
}

/// 清洗备份原因标签，仅保留 ASCII 安全字符并限制长度，防止路径注入。
fn sanitize_reason(reason: &str) -> String {
    let mut cleaned = String::new();
    for ch in reason.chars() {
        if cleaned.len() >= 32 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            cleaned.push(ch.to_ascii_lowercase());
        } else {
            cleaned.push('-');
        }
    }
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "manual".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 把备份复制到数据目录中的唯一暂存文件并完整校验，失败时清理暂存且不触碰原件。
///
/// 所有可能失败且与备份内容有关的操作都在移动原库之前完成，确保备份复制或校验
/// 失败时活动数据库与侧车集合保持原字节不动。
fn stage_backup_copy(paths: &StoragePaths, backup: &BackupInfo) -> Result<PathBuf, StorageError> {
    let data_dir = paths.data_dir();
    fs::create_dir_all(data_dir)
        .map_err(|error| from_io_error("restore-stage", data_dir, error))?;
    let sequence = NEXT_BACKUP_ID.fetch_add(1, Ordering::Relaxed);
    let staged_path = data_dir.join(format!(
        ".runba-restore-stage-{}-{:013}-{sequence}.sqlite3",
        std::process::id(),
        now_unix_ms()
    ));
    let outcome = (|| -> Result<(), StorageError> {
        fs::copy(&backup.path, &staged_path)
            .map_err(|error| from_io_error("restore-stage", &staged_path, error))?;
        let copied = validate_backup(&staged_path)?;
        if copied.schema_version != backup.schema_version {
            return Err(StorageError::new(
                StorageErrorKind::BackupInvalid,
                "restore-stage",
                "复制后的备份 Schema 版本与校验结果不一致",
                RecoveryAction::ChooseAnotherBackup {
                    backup_dir: paths.backup_dir(),
                },
            )
            .with_path(&staged_path));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&staged_path)
            .map_err(|error| from_io_error("restore-stage", &staged_path, error))?;
        file.sync_all()
            .map_err(|error| from_io_error("restore-stage", &staged_path, error))?;
        Ok(())
    })();
    if let Err(error) = outcome {
        let _ = fs::remove_file(&staged_path);
        return Err(error);
    }
    Ok(staged_path)
}

/// 从已验证备份执行带持久化恢复事务的切换，并返回恢复报告。
///
/// 流程为：校验备份 → 复制并校验暂存新库（原件未动）→ 持久化恢复记录 → 移动
/// 原侧车与主库到隔离区 → 安装新库 → 打开验证/迁移 → 提交并清理记录。任意普通
/// 失败回滚到原文件集合；模拟进程崩溃则保留记录供下次打开幂等回滚或收尾。
fn restore_validated_backup_with_fault(
    paths: &StoragePaths,
    backup: &BackupInfo,
    config: &SqliteConfig,
    fault: RecoveryFault,
) -> Result<RecoveryReport, StorageError> {
    reconcile_pending_recovery(paths)?;
    let db_path = paths.database_path();
    if same_path(&backup.path, &db_path) {
        return Err(StorageError::new(
            StorageErrorKind::BackupInvalid,
            "restore-backup",
            "备份路径与当前数据库路径相同，拒绝覆盖",
            RecoveryAction::ChooseAnotherBackup {
                backup_dir: paths.backup_dir(),
            },
        )
        .with_path(&db_path));
    }
    if fault == RecoveryFault::FailStageCopy {
        return Err(StorageError::new(
            StorageErrorKind::Io,
            "restore-stage",
            "模拟恢复暂存复制失败，原位数据未改动",
            RecoveryAction::Retry,
        )
        .with_path(&db_path));
    }
    let staged = stage_backup_copy(paths, backup)?;
    let original = match inspect_original_set(paths) {
        Ok(original) => original,
        Err(error) => {
            let _ = fs::remove_file(&staged);
            return Err(error);
        }
    };
    let quarantine_file = new_quarantine_file("pre-restore");
    let verify_paths = paths.clone();
    let verify_config = config.clone();
    let (schema_version, original_preserved_at) = perform_recovery_swap(
        paths,
        RecoveryOperation::Restore,
        quarantine_file,
        original,
        Some(staged),
        fault,
        move || -> Result<u32, StorageError> {
            let store = SqliteStore::open_after_recovery(
                &verify_paths,
                verify_config,
                MigrationFault::None,
            )?;
            let version = store.schema_version()?;
            drop(store);
            Ok(version)
        },
    )?;
    Ok(RecoveryReport {
        original_preserved_at,
        restored_from: Some(backup.path.clone()),
        created_fresh: false,
        schema_version,
    })
}

/// 用持久化恢复事务把损坏或较新版本原件留在隔离区，再初始化并验证全新数据库。
fn reset_after_preserving_with_fault(
    paths: &StoragePaths,
    config: SqliteConfig,
    fault: RecoveryFault,
) -> Result<RecoveryReport, StorageError> {
    reconcile_pending_recovery(paths)?;
    let state = inspect_database_state(paths)?;
    let db_path = paths.database_path();
    match state {
        DatabaseState::Missing | DatabaseState::Healthy(_) => Err(StorageError::new(
            StorageErrorKind::RecoveryNotNeeded,
            "reset-after-preserving",
            "当前数据库不存在或处于健康状态，未执行重置",
            RecoveryAction::Retry,
        )
        .with_path(&db_path)),
        DatabaseState::Corrupt(_) | DatabaseState::Newer(_) => {
            let original = inspect_original_set(paths)?;
            let quarantine_file = new_quarantine_file("reset");
            let verify_paths = paths.clone();
            let verify_config = config.clone();
            let (schema_version, original_preserved_at) = perform_recovery_swap(
                paths,
                RecoveryOperation::Reset,
                quarantine_file,
                original,
                None,
                fault,
                move || -> Result<u32, StorageError> {
                    let store = SqliteStore::open_after_recovery(
                        &verify_paths,
                        verify_config,
                        MigrationFault::None,
                    )?;
                    let version = store.schema_version()?;
                    drop(store);
                    Ok(version)
                },
            )?;
            Ok(RecoveryReport {
                original_preserved_at,
                restored_from: None,
                created_fresh: true,
                schema_version,
            })
        }
    }
}
/// 比较两个路径是否指向同一位置；仅做词法规范化，避免恢复时误把备份当主库。
fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || match (fs::canonicalize(left), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
}

/// 返回当前 Unix 毫秒时间戳；异常时钟回退为 0，不影响恢复流程。
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

impl SqliteStore {
    /// 创建一致性备份并返回校验后的信息，供手动备份和后续升级前自动备份复用。
    pub fn create_backup(&self, reason: &str) -> Result<BackupInfo, StorageError> {
        let connection = self.lock_connection()?;
        create_backup_file(&connection, self.paths(), reason)
    }

    /// 列出当前环境目录中的有效备份。
    pub fn list_backups(&self) -> Result<Vec<BackupInfo>, StorageError> {
        list_backups(self.paths())
    }

    /// 从有效备份恢复并保留当前数据库原件。
    ///
    /// 显式调用允许覆盖健康库以便回滚，但原件一定先移入隔离区；返回报告给出
    /// 隔离路径与恢复后的 Schema 版本，便于 UI 展示。
    pub fn restore_backup(
        paths: &StoragePaths,
        backup_path: &Path,
        config: SqliteConfig,
    ) -> Result<RecoveryReport, StorageError> {
        let backup = validate_backup(backup_path)?;
        restore_validated_backup_with_fault(paths, &backup, &config, RecoveryFault::None)
    }

    /// 在损坏或较新版本数据库上执行可见恢复：保留原件并恢复最新兼容备份。
    ///
    /// 原数据库保持不动直到已确认存在有效备份；没有有效备份时返回明确错误，
    /// 不会静默新建空库覆盖原数据。
    pub fn recover_with_backup(
        paths: &StoragePaths,
        config: SqliteConfig,
    ) -> Result<RecoveryReport, StorageError> {
        reconcile_pending_recovery(paths)?;
        let state = inspect_database_state(paths)?;
        let db_path = paths.database_path();
        match state {
            DatabaseState::Missing | DatabaseState::Healthy(_) => Err(StorageError::new(
                StorageErrorKind::RecoveryNotNeeded,
                "recover-with-backup",
                "当前数据库不存在或处于健康状态，未执行恢复",
                RecoveryAction::Retry,
            )
            .with_path(&db_path)),
            DatabaseState::Corrupt(detail) => {
                let Some(backup) = latest_valid_backup(paths)? else {
                    return Err(StorageError::new(
                        StorageErrorKind::BackupNotFound,
                        "recover-with-backup",
                        format!("数据库损坏且没有可用备份：{detail}"),
                        RecoveryAction::ResetAfterPreserving {
                            original_path: db_path,
                        },
                    )
                    .with_path(paths.database_path()));
                };
                restore_validated_backup_with_fault(paths, &backup, &config, RecoveryFault::None)
            }
            DatabaseState::Newer(version) => {
                let Some(backup) = latest_valid_backup(paths)? else {
                    return Err(StorageError::new(
                        StorageErrorKind::BackupNotFound,
                        "recover-with-backup",
                        format!(
                            "数据库版本 {version} 高于当前支持的 {CURRENT_SCHEMA_VERSION}，且没有兼容备份"
                        ),
                        RecoveryAction::UpgradeApplication {
                            found_schema: version,
                            supported_schema: CURRENT_SCHEMA_VERSION,
                        },
                    )
                    .with_path(paths.database_path()));
                };
                restore_validated_backup_with_fault(paths, &backup, &config, RecoveryFault::None)
            }
        }
    }

    /// 在损坏或较新版本数据库上显式新建空库：先把原件原样移入隔离区再初始化。
    ///
    /// 只允许在损坏或较新状态下执行，健康数据库返回 RecoveryNotNeeded，避免误清数据。
    pub fn reset_after_preserving(
        paths: &StoragePaths,
        config: SqliteConfig,
    ) -> Result<RecoveryReport, StorageError> {
        reset_after_preserving_with_fault(paths, config, RecoveryFault::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IsolatedWorkspace;
    use crate::database::{SqliteConfig, SqliteStore};
    use crate::paths::{StorageEnvironment, StoragePaths};
    use crate::preflight::sidecar_path;
    use crate::recovery::{journal_path, reconcile_pending_recovery};
    use crate::settings::SettingsStore;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    /// 构造测试隔离路径，避免发送任何操作到用户真实目录。
    fn test_paths(workspace: &IsolatedWorkspace) -> StoragePaths {
        StoragePaths::under_root(StorageEnvironment::Test, workspace.root()).expect("构造隔离路径")
    }

    /// 捕获当前主库与全部存在的侧车字节，用于断言失败场景原件完全不变。
    fn snapshot_file_set(paths: &StoragePaths) -> BTreeMap<String, Vec<u8>> {
        let mut snapshot = BTreeMap::new();
        let db_path = paths.database_path();
        if let Ok(bytes) = fs::read(&db_path) {
            snapshot.insert("main".to_owned(), bytes);
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let path = sidecar_path(&db_path, suffix);
            if let Ok(bytes) = fs::read(&path) {
                snapshot.insert(suffix.to_owned(), bytes);
            }
        }
        snapshot
    }

    /// 列出数据目录中尚未清理的恢复暂存文件，验证切换失败不会遗留临时新库。
    fn staged_artifacts(paths: &StoragePaths) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(paths.data_dir()) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().starts_with(".runba-restore-stage-"))
                    .unwrap_or(false)
            })
            .collect()
    }

    /// 列出隔离区文件，用于验证回滚后不遗留半切换文件。
    fn quarantine_files(paths: &StoragePaths) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(paths.quarantine_dir()) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file())
            .collect()
    }

    /// 创建写入指定设置的测试库并生成备份，随后释放全部句柄便于恢复测试。
    fn create_store_and_backup(paths: &StoragePaths, theme: &str) -> BackupInfo {
        let store = Arc::new(SqliteStore::open(paths, SqliteConfig::default()).expect("打开存储"));
        let settings = SettingsStore::new(store.clone());
        settings
            .set("app", "theme", &serde_json::json!(theme))
            .expect("写入初始值");
        let backup = store.create_backup("pre").expect("创建备份");
        drop(settings);
        drop(store);
        backup
    }

    /// 重新打开健康库并覆盖主题值，模拟恢复前的数据变化。
    fn write_theme(paths: &StoragePaths, theme: &str) {
        let store = Arc::new(SqliteStore::open(paths, SqliteConfig::default()).expect("打开存储"));
        let settings = SettingsStore::new(store.clone());
        settings
            .set("app", "theme", &serde_json::json!(theme))
            .expect("写入变更值");
        drop(settings);
        drop(store);
    }

    /// 读取恢复后主题值，核对恢复或回滚得到的数据语义。
    fn read_theme(paths: &StoragePaths) -> Option<serde_json::Value> {
        let store = Arc::new(SqliteStore::open(paths, SqliteConfig::default()).expect("打开存储"));
        let settings = SettingsStore::new(store.clone());
        let value = settings.get("app", "theme").expect("读取主题");
        drop(settings);
        drop(store);
        value
    }

    /// 验证备份可列出、可在数据变更后恢复，并把恢复前健康数据库保留到隔离区。
    #[test]
    fn backup_restore_preserves_current_database_and_recovers_old_value() {
        let mut workspace = IsolatedWorkspace::create("p06-backup-restore").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let store = Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("打开存储"));
        let settings = SettingsStore::new(store.clone());
        settings
            .set("app", "theme", &serde_json::json!("saved"))
            .expect("写入备份前值");
        let backup = store.create_backup("manual").expect("创建备份");
        assert_eq!(backup.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(store.list_backups().expect("列出备份").len(), 1);
        settings
            .set("app", "theme", &serde_json::json!("changed"))
            .expect("写入变更值");
        drop(settings);
        drop(store);
        let original_bytes = fs::read(paths.database_path()).expect("读取当前主库");

        let report = SqliteStore::restore_backup(&paths, &backup.path, SqliteConfig::default())
            .expect("从备份恢复");
        let preserved = report.original_preserved_at.expect("应保留恢复前数据库");
        assert_eq!(report.restored_from.as_deref(), Some(backup.path.as_path()));
        assert!(!report.created_fresh);
        assert_eq!(report.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(fs::read(&preserved).expect("隔离副本可读"), original_bytes);

        let restored =
            Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("恢复后可打开"));
        let restored_settings = SettingsStore::new(restored.clone());
        assert_eq!(
            restored_settings.get("app", "theme").expect("读取恢复值"),
            Some(serde_json::json!("saved"))
        );
        drop(restored_settings);
        drop(restored);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证损坏数据库在存在备份时返回恢复动作，恢复后原件字节不变且数据回滚到备份。
    #[test]
    fn recover_corrupt_database_from_backup_preserves_corrupt_original() {
        let mut workspace = IsolatedWorkspace::create("p06-recover-corrupt").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let store = Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("打开存储"));
        let settings = SettingsStore::new(store.clone());
        settings
            .set("app", "theme", &serde_json::json!("saved"))
            .expect("写入值");
        let backup = store.create_backup("before-corruption").expect("创建备份");
        drop(settings);
        drop(store);
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = sidecar_path(&paths.database_path(), suffix);
            let _ = fs::remove_file(sidecar);
        }
        let corrupt_bytes = b"corrupted-database-payload";
        fs::write(paths.database_path(), corrupt_bytes).expect("写入损坏数据");

        let error = SqliteStore::open(&paths, SqliteConfig::default()).expect_err("损坏库应失败");
        assert_eq!(error.kind(), StorageErrorKind::Corrupt);
        assert_eq!(
            error.recovery(),
            &RecoveryAction::RestoreLatestBackup {
                backup_dir: paths.backup_dir()
            }
        );
        let report =
            SqliteStore::recover_with_backup(&paths, SqliteConfig::default()).expect("恢复成功");
        let preserved = report.original_preserved_at.expect("保留损坏原件");
        assert_eq!(fs::read(&preserved).expect("损坏原件可读"), corrupt_bytes);
        assert_eq!(report.restored_from.as_deref(), Some(backup.path.as_path()));

        let restored =
            Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("恢复后可打开"));
        let restored_settings = SettingsStore::new(restored.clone());
        assert_eq!(
            restored_settings.get("app", "theme").expect("读取恢复数据"),
            Some(serde_json::json!("saved"))
        );
        drop(restored_settings);
        drop(restored);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证损坏且没有任何有效备份时不静默覆盖原件，返回备份缺失与保留后重置动作。
    #[test]
    fn recover_without_backup_keeps_corrupt_original_untouched() {
        let mut workspace = IsolatedWorkspace::create("p06-no-backup").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        paths.ensure_created().expect("创建目录");
        let corrupt_bytes = b"broken-without-backup";
        fs::write(paths.database_path(), corrupt_bytes).expect("写入损坏库");
        let error = SqliteStore::recover_with_backup(&paths, SqliteConfig::default())
            .expect_err("没有备份应拒绝恢复");
        assert_eq!(error.kind(), StorageErrorKind::BackupNotFound);
        assert!(matches!(
            error.recovery(),
            RecoveryAction::ResetAfterPreserving { .. }
        ));
        assert_eq!(
            fs::read(paths.database_path()).expect("原件仍存在"),
            corrupt_bytes
        );
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证较新版本数据库可显式保留原件并恢复兼容备份，默认打开仍只提示升级。
    #[test]
    fn recover_newer_schema_from_backup_preserves_original_bytes() {
        let mut workspace = IsolatedWorkspace::create("p06-recover-newer").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let store = Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("打开存储"));
        let settings = SettingsStore::new(store.clone());
        settings
            .set("app", "theme", &serde_json::json!("saved"))
            .expect("写入值");
        let backup = store.create_backup("before-upgrade").expect("创建备份");
        drop(settings);
        drop(store);
        {
            let connection = Connection::open(paths.database_path()).expect("打开原始数据库");
            connection
                .execute_batch("PRAGMA user_version = 999;")
                .expect("标记较新版本");
        }
        let newer_bytes = fs::read(paths.database_path()).expect("读取较新版本原件");
        let error =
            SqliteStore::open(&paths, SqliteConfig::default()).expect_err("较新版本拒绝打开");
        assert_eq!(error.kind(), StorageErrorKind::NewerSchema);
        let report = SqliteStore::recover_with_backup(&paths, SqliteConfig::default())
            .expect("显式恢复兼容备份");
        let preserved = report.original_preserved_at.expect("应保留较新版本原件");
        assert_eq!(fs::read(&preserved).expect("较新原件可读"), newer_bytes);
        assert_eq!(report.restored_from.as_deref(), Some(backup.path.as_path()));
        let restored =
            Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("恢复后可打开"));
        assert_eq!(
            restored.schema_version().expect("版本"),
            CURRENT_SCHEMA_VERSION
        );
        let restored_settings = SettingsStore::new(restored.clone());
        assert_eq!(
            restored_settings.get("app", "theme").expect("读取备份值"),
            Some(serde_json::json!("saved"))
        );
        drop(restored_settings);
        drop(restored);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证无效备份被识别为 BackupInvalid，恢复操作不会触碰当前健康数据库。
    #[test]
    fn invalid_backup_is_rejected_without_touching_current_database() {
        let mut workspace = IsolatedWorkspace::create("p06-invalid-backup").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let store = Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("打开存储"));
        let settings = SettingsStore::new(store.clone());
        settings
            .set("app", "theme", &serde_json::json!("keep"))
            .expect("写入值");
        drop(settings);
        drop(store);
        fs::create_dir_all(paths.backup_dir()).expect("创建备份目录");
        let bad_backup = paths
            .backup_dir()
            .join("runba-backup-0000000000001-000001-bad.sqlite3");
        fs::write(&bad_backup, b"not-a-backup").expect("写入坏备份");
        let error = validate_backup(&bad_backup).expect_err("坏备份应被拒绝");
        assert_eq!(error.kind(), StorageErrorKind::BackupInvalid);
        assert!(matches!(
            error.recovery(),
            RecoveryAction::ChooseAnotherBackup { .. }
        ));
        let before = fs::read(paths.database_path()).expect("读取当前主库");
        let error = SqliteStore::restore_backup(&paths, &bad_backup, SqliteConfig::default())
            .expect_err("恢复坏备份应失败");
        assert_eq!(error.kind(), StorageErrorKind::BackupInvalid);
        assert_eq!(fs::read(paths.database_path()).expect("主库未变"), before);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证健康数据库显式恢复入口拒绝误触发，避免无意义隔离原件。
    #[test]
    fn recover_on_healthy_database_reports_recovery_not_needed() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-not-needed").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let store = SqliteStore::open(&paths, SqliteConfig::default()).expect("打开存储");
        drop(store);
        let error = SqliteStore::recover_with_backup(&paths, SqliteConfig::default())
            .expect_err("健康库不应执行恢复");
        assert_eq!(error.kind(), StorageErrorKind::RecoveryNotNeeded);
        let error = SqliteStore::reset_after_preserving(&paths, SqliteConfig::default())
            .expect_err("健康库不应被重置");
        assert_eq!(error.kind(), StorageErrorKind::RecoveryNotNeeded);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 回归审查：移动侧车失败时必须内联回滚，主库与侧车字节保持原样且不留暂存。
    #[test]
    fn recovery_sidecar_move_failure_rolls_back_original_bytes() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-sidecar-fail").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        write_theme(&paths, "changed");
        let db_path = paths.database_path();
        fs::write(sidecar_path(&db_path, "-wal"), b"original-wal-bytes").expect("写入侧车");
        let before = snapshot_file_set(&paths);
        let error = restore_validated_backup_with_fault(
            &paths,
            &backup,
            &SqliteConfig::default(),
            RecoveryFault::FailMovingSidecar,
        )
        .expect_err("移动侧车失败应返回错误");
        assert_eq!(error.kind(), StorageErrorKind::Io);
        assert!(!journal_path(&paths).exists(), "内联回滚后应清理恢复记录");
        assert!(
            staged_artifacts(&paths).is_empty(),
            "失败后不应遗留暂存新库"
        );
        assert!(
            quarantine_files(&paths).is_empty(),
            "未完成移动不应留下隔离文件"
        );
        assert_eq!(snapshot_file_set(&paths), before, "原件字节必须完全不变");
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 回归审查：安装新库重命名失败时回滚到原文件集合，原件字节与路径均恢复。
    #[test]
    fn recovery_install_failure_rolls_back_original_bytes() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-install-fail").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        write_theme(&paths, "changed");
        let before = snapshot_file_set(&paths);
        let error = restore_validated_backup_with_fault(
            &paths,
            &backup,
            &SqliteConfig::default(),
            RecoveryFault::FailInstall,
        )
        .expect_err("安装失败应返回错误");
        assert_eq!(error.kind(), StorageErrorKind::Io);
        assert!(!journal_path(&paths).exists());
        assert!(staged_artifacts(&paths).is_empty());
        assert_eq!(snapshot_file_set(&paths), before);
        assert_eq!(read_theme(&paths), Some(serde_json::json!("changed")));
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 回归审查：验证阶段失败同样回滚原库，不把半验证的新库或侧车带入下次启动。
    #[test]
    fn recovery_verify_failure_rolls_back_original_bytes() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-verify-fail").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        write_theme(&paths, "changed");
        let before = snapshot_file_set(&paths);
        let error = restore_validated_backup_with_fault(
            &paths,
            &backup,
            &SqliteConfig::default(),
            RecoveryFault::FailVerify,
        )
        .expect_err("验证失败应返回错误");
        assert_eq!(error.kind(), StorageErrorKind::Io);
        assert!(!journal_path(&paths).exists());
        assert!(staged_artifacts(&paths).is_empty());
        assert_eq!(snapshot_file_set(&paths), before);
        assert_eq!(read_theme(&paths), Some(serde_json::json!("changed")));
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证备份暂存复制阶段失败发生在触碰原件之前，文件集合与记录均无变化。
    #[test]
    fn recovery_stage_copy_failure_leaves_original_bytes_unchanged() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-stage-fail").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        write_theme(&paths, "changed");
        let before = snapshot_file_set(&paths);
        let error = restore_validated_backup_with_fault(
            &paths,
            &backup,
            &SqliteConfig::default(),
            RecoveryFault::FailStageCopy,
        )
        .expect_err("暂存失败应返回错误");
        assert_eq!(error.kind(), StorageErrorKind::Io);
        assert!(!journal_path(&paths).exists());
        assert!(staged_artifacts(&paths).is_empty());
        assert!(quarantine_files(&paths).is_empty());
        assert_eq!(snapshot_file_set(&paths), before);
        assert_eq!(read_theme(&paths), Some(serde_json::json!("changed")));
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 模拟移动侧车后进程崩溃：下次打开前回滚必须恢复主库与全套侧车原字节。
    #[test]
    fn recovery_crash_after_moving_sidecars_restores_full_original_set() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-crash-sidecars").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        write_theme(&paths, "changed");
        let db_path = paths.database_path();
        fs::write(sidecar_path(&db_path, "-wal"), b"crash-wal").expect("写入 wal 占位");
        fs::write(sidecar_path(&db_path, "-shm"), b"crash-shm").expect("写入 shm 占位");
        fs::write(sidecar_path(&db_path, "-journal"), b"crash-journal").expect("写入 journal 占位");
        let before = snapshot_file_set(&paths);
        let error = restore_validated_backup_with_fault(
            &paths,
            &backup,
            &SqliteConfig::default(),
            RecoveryFault::CrashAfterMovingSidecars,
        )
        .expect_err("模拟崩溃应保留恢复记录");
        assert_eq!(error.kind(), StorageErrorKind::RecoveryPending);
        assert!(journal_path(&paths).exists());
        assert_eq!(fs::read(&db_path).expect("主库仍在"), before["main"]);
        reconcile_pending_recovery(&paths).expect("回滚恢复全套文件");
        assert!(!journal_path(&paths).exists());
        assert!(staged_artifacts(&paths).is_empty());
        assert_eq!(snapshot_file_set(&paths), before);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 模拟移走原件后崩溃：下次打开不得静默新建空库，而应回滚原件并报告损坏。
    #[test]
    fn recovery_crash_after_moving_original_blocks_empty_recreate() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-crash-original").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        let db_path = paths.database_path();
        let corrupt = b"corrupt-original-after-crash-recovery";
        fs::write(&db_path, corrupt).expect("写入损坏原件");
        let error = restore_validated_backup_with_fault(
            &paths,
            &backup,
            &SqliteConfig::default(),
            RecoveryFault::CrashAfterMovingOriginal,
        )
        .expect_err("模拟崩溃应保留恢复记录");
        assert_eq!(error.kind(), StorageErrorKind::RecoveryPending);
        assert!(journal_path(&paths).exists());
        assert!(!db_path.exists(), "事故现场主库暂时位于隔离区");
        let open_error = SqliteStore::open(&paths, SqliteConfig::default())
            .expect_err("回滚后应按损坏原件报错而不是静默建空库");
        assert_eq!(open_error.kind(), StorageErrorKind::Corrupt);
        assert_eq!(fs::read(&db_path).expect("原主库已回滚"), corrupt);
        assert!(!journal_path(&paths).exists());
        assert!(staged_artifacts(&paths).is_empty());
        let report = SqliteStore::recover_with_backup(&paths, SqliteConfig::default())
            .expect("显式恢复成功");
        let preserved = report.original_preserved_at.expect("损坏原件应保留");
        assert_eq!(fs::read(&preserved).expect("隔离原件可读"), corrupt);
        assert_eq!(read_theme(&paths), Some(serde_json::json!("saved")));
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 模拟新库已安装但验证前崩溃：下次打开先回滚到原字节集合与原始数据。
    #[test]
    fn recovery_crash_after_install_rolls_back_to_original_bytes() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-crash-install").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        write_theme(&paths, "changed");
        let before = snapshot_file_set(&paths);
        let error = restore_validated_backup_with_fault(
            &paths,
            &backup,
            &SqliteConfig::default(),
            RecoveryFault::CrashAfterInstall,
        )
        .expect_err("模拟崩溃应保留恢复记录");
        assert_eq!(error.kind(), StorageErrorKind::RecoveryPending);
        assert!(journal_path(&paths).exists());
        reconcile_pending_recovery(&paths).expect("回滚新库并恢复原件");
        assert!(!journal_path(&paths).exists());
        assert!(staged_artifacts(&paths).is_empty());
        assert_eq!(snapshot_file_set(&paths), before);
        assert_eq!(read_theme(&paths), Some(serde_json::json!("changed")));
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 模拟提交后清记录前崩溃：下次打开完成收尾并保留新库，原库字节留在隔离区。
    #[test]
    fn recovery_crash_after_commit_finalizes_and_preserves_original() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-crash-commit").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        write_theme(&paths, "changed");
        let original_bytes = fs::read(paths.database_path()).expect("读取原主库");
        let error = restore_validated_backup_with_fault(
            &paths,
            &backup,
            &SqliteConfig::default(),
            RecoveryFault::CrashAfterCommit,
        )
        .expect_err("模拟崩溃应保留恢复记录");
        assert_eq!(error.kind(), StorageErrorKind::RecoveryPending);
        assert!(journal_path(&paths).exists());
        reconcile_pending_recovery(&paths).expect("完成提交收尾");
        assert!(!journal_path(&paths).exists());
        let preserved_main = quarantine_files(&paths)
            .into_iter()
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("sqlite3"))
            .any(|path| fs::read(path).expect("读取隔离原件") == original_bytes);
        assert!(preserved_main, "原库字节应保留在隔离区");
        assert_eq!(read_theme(&paths), Some(serde_json::json!("saved")));
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 模拟验证完成后、提交前崩溃：回滚必须移除新库生成的 WAL/SHM 并还原原件侧车。
    #[test]
    fn recovery_crash_after_verify_restores_original_sidecars() {
        let mut workspace =
            IsolatedWorkspace::create("p06-recovery-crash-verify").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        write_theme(&paths, "changed");
        let db_path = paths.database_path();
        fs::write(sidecar_path(&db_path, "-wal"), b"original-wal-after-verify")
            .expect("写入原 wal 占位");
        fs::write(sidecar_path(&db_path, "-shm"), b"original-shm-after-verify")
            .expect("写入原 shm 占位");
        let before = snapshot_file_set(&paths);
        let error = restore_validated_backup_with_fault(
            &paths,
            &backup,
            &SqliteConfig::default(),
            RecoveryFault::CrashAfterVerify,
        )
        .expect_err("模拟崩溃应保留恢复记录");
        assert_eq!(error.kind(), StorageErrorKind::RecoveryPending);
        assert!(journal_path(&paths).exists());
        reconcile_pending_recovery(&paths).expect("回滚验证后的新库及侧车");
        assert!(!journal_path(&paths).exists());
        assert!(staged_artifacts(&paths).is_empty());
        assert_eq!(snapshot_file_set(&paths), before);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 回归审查：主库缺失但残留侧车时必须拒绝建空库，显式恢复备份且隔离旧侧车。
    #[test]
    fn orphan_sidecars_without_main_block_open_and_recover_safely() {
        let mut workspace = IsolatedWorkspace::create("p06-orphan-sidecars").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let _backup = create_store_and_backup(&paths, "saved");
        let db_path = paths.database_path();
        fs::remove_file(&db_path).expect("模拟旧事故遗留主库缺失");
        let orphan_wal = b"orphan-wal-bytes";
        fs::write(sidecar_path(&db_path, "-wal"), orphan_wal).expect("写入孤儿侧车");
        let error = SqliteStore::open(&paths, SqliteConfig::default())
            .expect_err("主库缺失且存在侧车不得新建空库");
        assert_eq!(error.kind(), StorageErrorKind::Corrupt);
        assert!(!db_path.exists(), "打开失败不得静默创建空库");
        assert_eq!(
            fs::read(sidecar_path(&db_path, "-wal")).expect("孤儿侧车仍可读"),
            orphan_wal
        );
        let report = SqliteStore::recover_with_backup(&paths, SqliteConfig::default())
            .expect("显式恢复应隔离旧侧车并恢复备份");
        let preserved = report.original_preserved_at.expect("应返回隔离基名");
        assert_eq!(
            fs::read(sidecar_path(&preserved, "-wal")).expect("隔离侧车可读"),
            orphan_wal
        );
        assert_eq!(read_theme(&paths), Some(serde_json::json!("saved")));
        workspace.cleanup().expect("清理隔离目录");
    }

    /// Windows 实机回归：侧车被不允许删除共享的句柄占用时恢复失败并原位保留全部字节。
    #[cfg(windows)]
    #[test]
    fn locked_sidecar_restore_failure_keeps_original_bytes_and_retries_after_unlock() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let mut workspace = IsolatedWorkspace::create("p06-locked-sidecar").expect("创建隔离目录");
        let paths = test_paths(&workspace);
        let backup = create_store_and_backup(&paths, "saved");
        write_theme(&paths, "changed");
        let db_path = paths.database_path();
        let wal_path = sidecar_path(&db_path, "-wal");
        fs::write(&wal_path, b"locked-wal-placeholder").expect("写入占位侧车");
        let before = snapshot_file_set(&paths);
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&wal_path)
            .expect("以禁止删除共享方式占用侧车");
        let error = SqliteStore::restore_backup(&paths, &backup.path, SqliteConfig::default())
            .expect_err("被占用侧车应阻止恢复");
        assert!(matches!(
            error.kind(),
            StorageErrorKind::PermissionDenied | StorageErrorKind::Io
        ));
        assert!(!journal_path(&paths).exists());
        assert!(staged_artifacts(&paths).is_empty());
        assert!(quarantine_files(&paths).is_empty());
        assert_eq!(
            snapshot_file_set(&paths),
            before,
            "失败后原件集合字节必须不变"
        );
        drop(handle);
        fs::remove_file(&wal_path).expect("清理占位侧车后模拟解锁");
        assert_eq!(read_theme(&paths), Some(serde_json::json!("changed")));
        let report = SqliteStore::restore_backup(&paths, &backup.path, SqliteConfig::default())
            .expect("解除占用后重试恢复应成功");
        let preserved = report.original_preserved_at.expect("恢复前原库应保留");
        assert_eq!(fs::read(&preserved).expect("隔离原件可读"), before["main"]);
        assert_eq!(read_theme(&paths), Some(serde_json::json!("saved")));
        workspace.cleanup().expect("清理隔离目录");
    }
}
