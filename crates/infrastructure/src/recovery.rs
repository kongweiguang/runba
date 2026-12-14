// @author kongweiguang

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{RecoveryAction, StorageError, StorageErrorKind, from_io_error};
use crate::paths::StoragePaths;
use crate::preflight::sidecar_path;

const RECOVERY_JOURNAL_VERSION: u32 = 1;
const SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

static NEXT_RECOVERY_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_JOURNAL_TEMP: AtomicU64 = AtomicU64::new(1);

/// 恢复事务类型；用于持久化记录和故障诊断，不包含任何用户数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RecoveryOperation {
    Restore,
    Reset,
}

/// 恢复事务阶段；每个阶段在切换文件前原子写入，用于崩溃后决定回滚或收尾。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RecoveryPhase {
    Prepared,
    MovingOriginal,
    Installing,
    Verifying,
    Committed,
}

/// 测试用故障注入点；生产入口固定传 `None`，不对外暴露。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecoveryFault {
    None,
    FailStageCopy,
    FailMovingSidecar,
    FailInstall,
    FailVerify,
    CrashAfterPrepared,
    CrashAfterMovingSidecars,
    CrashAfterMovingOriginal,
    CrashAfterInstall,
    CrashAfterVerify,
    CrashAfterCommit,
}

/// 恢复前活动文件集合；主库与侧车文件的原始字节通过同目录重命名保留。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OriginalSet {
    pub main_exists: bool,
    pub sidecars: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecoveryJournal {
    version: u32,
    operation: RecoveryOperation,
    phase: RecoveryPhase,
    quarantine_file: String,
    original_main: bool,
    original_sidecars: Vec<String>,
    staged_file: Option<String>,
}

/// 返回恢复事务记录文件路径；位于持久化数据目录中，不属于可清理缓存。
pub(crate) fn journal_path(paths: &StoragePaths) -> PathBuf {
    paths.recovery_dir().join("pending.json")
}

/// 生成隔离区中唯一的主库文件名；侧车文件以其为基名追加 SQLite 后缀。
pub(crate) fn new_quarantine_file(tag: &str) -> String {
    let sequence = NEXT_RECOVERY_ID.fetch_add(1, Ordering::Relaxed);
    let safe_tag = sanitize_tag(tag);
    format!(
        "runba-{safe_tag}-{:013}-{sequence:06}.sqlite3",
        now_unix_ms()
    )
}

/// 检查当前主库与侧车是否存在，任何非普通文件或读取失败都在移动前拒绝。
pub(crate) fn inspect_original_set(paths: &StoragePaths) -> Result<OriginalSet, StorageError> {
    let db_path = paths.database_path();
    let main_exists = match fs::metadata(&db_path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err(StorageError::new(
                    StorageErrorKind::InvalidLayout,
                    "recovery-inspect",
                    "数据库路径不是普通文件，拒绝开始恢复切换",
                    RecoveryAction::ReviewStorageLayout,
                )
                .with_path(&db_path));
            }
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(from_io_error("recovery-inspect", &db_path, error)),
    };
    let mut sidecars = Vec::new();
    for suffix in SIDECAR_SUFFIXES {
        let path = sidecar_path(&db_path, suffix);
        match fs::metadata(&path) {
            Ok(metadata) => {
                if !metadata.is_file() {
                    return Err(StorageError::new(
                        StorageErrorKind::InvalidLayout,
                        "recovery-inspect",
                        format!("SQLite 侧车路径 {suffix} 不是普通文件，拒绝开始恢复切换"),
                        RecoveryAction::ReviewStorageLayout,
                    )
                    .with_path(&path));
                }
                sidecars.push(suffix.to_owned());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(from_io_error("recovery-inspect", &path, error)),
        }
    }
    Ok(OriginalSet {
        main_exists,
        sidecars,
    })
}

/// 执行主库与全套侧车的可回滚切换，并在验证成功后提交新库。
///
/// `verify` 在活动路径已安装新库后执行；任何普通失败都会立即回滚到原始文件集合，
/// 只有故障注入模拟“进程崩溃”时才故意保留持久化记录，交给下次打开/恢复入口
/// 幂等回滚或收尾。返回验证结果与保留原件所在隔离路径。
pub(crate) fn perform_recovery_swap<T, F>(
    paths: &StoragePaths,
    operation: RecoveryOperation,
    quarantine_file: String,
    original: OriginalSet,
    staged_file: Option<PathBuf>,
    fault: RecoveryFault,
    verify: F,
) -> Result<(T, Option<PathBuf>), StorageError>
where
    F: FnOnce() -> Result<T, StorageError>,
{
    let db_path = paths.database_path();
    let quarantine_main = paths.quarantine_dir().join(&quarantine_file);
    let staged_name = staged_file
        .as_ref()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(str::to_owned);
    fs::create_dir_all(paths.recovery_dir()).map_err(|error| {
        if let Some(staged) = &staged_file {
            let _ = fs::remove_file(staged);
        }
        from_io_error("recovery-journal", &paths.recovery_dir(), error)
    })?;
    fs::create_dir_all(paths.quarantine_dir()).map_err(|error| {
        if let Some(staged) = &staged_file {
            let _ = fs::remove_file(staged);
        }
        from_io_error("recovery-quarantine", &paths.quarantine_dir(), error)
    })?;
    let mut journal = RecoveryJournal {
        version: RECOVERY_JOURNAL_VERSION,
        operation,
        phase: RecoveryPhase::Prepared,
        quarantine_file,
        original_main: original.main_exists,
        original_sidecars: original.sidecars,
        staged_file: staged_name,
    };
    if let Err(error) = write_journal(paths, &journal) {
        if let Some(staged) = &staged_file {
            let _ = fs::remove_file(staged);
        }
        return Err(error);
    }
    if fault == RecoveryFault::CrashAfterPrepared {
        return Err(pending_interrupted(paths));
    }
    let previous_phase = journal.phase;
    journal.phase = RecoveryPhase::MovingOriginal;
    if let Err(error) = write_journal(paths, &journal) {
        journal.phase = previous_phase;
        return Err(abort_with_rollback(paths, &journal, error));
    }

    // 先移动侧车再移动主库：被占用侧车在触碰主库前就失败并回滚，降低半移动窗口。
    for suffix in &journal.original_sidecars {
        let source = sidecar_path(&db_path, suffix);
        let target = sidecar_path(&quarantine_main, suffix);
        if fault == RecoveryFault::FailMovingSidecar {
            let error = StorageError::new(
                StorageErrorKind::Io,
                "recovery-move",
                format!("模拟移动侧车 {suffix} 失败"),
                RecoveryAction::Retry,
            )
            .with_path(&source);
            return Err(abort_with_rollback(paths, &journal, error));
        }
        if let Err(error) = fs::rename(&source, &target) {
            let mapped = from_io_error("recovery-move", &source, error);
            return Err(abort_with_rollback(paths, &journal, mapped));
        }
        if fault == RecoveryFault::CrashAfterMovingSidecars {
            return Err(pending_interrupted(paths));
        }
    }
    if journal.original_main
        && let Err(error) = fs::rename(&db_path, &quarantine_main)
    {
        let mapped = from_io_error("recovery-move", &db_path, error);
        return Err(abort_with_rollback(paths, &journal, mapped));
    }
    if fault == RecoveryFault::CrashAfterMovingOriginal {
        return Err(pending_interrupted(paths));
    }

    let previous_phase = journal.phase;
    journal.phase = RecoveryPhase::Installing;
    if let Err(error) = write_journal(paths, &journal) {
        journal.phase = previous_phase;
        return Err(abort_with_rollback(paths, &journal, error));
    }
    if let Some(staged) = &staged_file {
        if db_path.exists() {
            let error = StorageError::new(
                StorageErrorKind::Io,
                "recovery-install",
                "恢复安装前活动数据库路径仍被占用，已中止并回滚",
                RecoveryAction::Retry,
            )
            .with_path(&db_path);
            return Err(abort_with_rollback(paths, &journal, error));
        }
        if fault == RecoveryFault::FailInstall {
            let error = StorageError::new(
                StorageErrorKind::Io,
                "recovery-install",
                "模拟安装新库失败",
                RecoveryAction::Retry,
            )
            .with_path(&db_path);
            return Err(abort_with_rollback(paths, &journal, error));
        }
        if let Err(error) = fs::rename(staged, &db_path) {
            let mapped = from_io_error("recovery-install", &db_path, error);
            return Err(abort_with_rollback(paths, &journal, mapped));
        }
        if fault == RecoveryFault::CrashAfterInstall {
            return Err(pending_interrupted(paths));
        }
    }

    let previous_phase = journal.phase;
    journal.phase = RecoveryPhase::Verifying;
    if let Err(error) = write_journal(paths, &journal) {
        journal.phase = previous_phase;
        return Err(abort_with_rollback(paths, &journal, error));
    }
    if fault == RecoveryFault::FailVerify {
        let error = StorageError::new(
            StorageErrorKind::Io,
            "recovery-verify",
            "模拟恢复后验证失败",
            RecoveryAction::Retry,
        )
        .with_path(&db_path);
        return Err(abort_with_rollback(paths, &journal, error));
    }
    let verified = match verify() {
        Ok(value) => value,
        Err(error) => return Err(abort_with_rollback(paths, &journal, error)),
    };
    if fault == RecoveryFault::CrashAfterVerify {
        return Err(pending_interrupted(paths));
    }

    let previous_phase = journal.phase;
    journal.phase = RecoveryPhase::Committed;
    if let Err(error) = write_journal(paths, &journal) {
        journal.phase = previous_phase;
        return Err(abort_with_rollback(paths, &journal, error));
    }
    if fault == RecoveryFault::CrashAfterCommit {
        return Err(pending_interrupted(paths));
    }
    if let Err(error) = remove_journal(paths) {
        return Err(StorageError::new(
            StorageErrorKind::RecoveryPending,
            "recovery-commit",
            format!("恢复已完成但清理恢复记录失败：{}", error.message()),
            RecoveryAction::RetryRecovery {
                journal_path: journal_path(paths),
            },
        )
        .with_path(&db_path));
    }
    let preserved = if journal.original_main || !journal.original_sidecars.is_empty() {
        Some(quarantine_main)
    } else {
        None
    };
    Ok((verified, preserved))
}

/// 在下次打开或恢复前处理未完成事务：已完成事务只清记录，其余阶段回滚原件。
pub(crate) fn reconcile_pending_recovery(paths: &StoragePaths) -> Result<(), StorageError> {
    let Some(journal) = read_journal(paths)? else {
        return Ok(());
    };
    match journal.phase {
        RecoveryPhase::Committed => {
            remove_staged_file(paths, &journal)?;
            remove_journal(paths)
        }
        _ => rollback_journal(paths, &journal),
    }
}

/// 读取并校验持久化恢复记录；记录损坏时拒绝继续，避免误判为空库或覆盖原件。
fn read_journal(paths: &StoragePaths) -> Result<Option<RecoveryJournal>, StorageError> {
    let path = journal_path(paths);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(from_io_error("recovery-journal", &path, error)),
    };
    let journal: RecoveryJournal = serde_json::from_str(&raw).map_err(|_| {
        StorageError::new(
            StorageErrorKind::RecoveryPending,
            "recovery-journal",
            "恢复事务记录无效或损坏，拒绝在状态不明时创建空库或覆盖原件",
            RecoveryAction::RetryRecovery {
                journal_path: path.clone(),
            },
        )
        .with_path(&path)
    })?;
    validate_journal(&journal).map_err(|message| {
        StorageError::new(
            StorageErrorKind::RecoveryPending,
            "recovery-journal",
            message,
            RecoveryAction::RetryRecovery {
                journal_path: path.clone(),
            },
        )
        .with_path(&path)
    })?;
    Ok(Some(journal))
}

/// 校验恢复记录字段边界，防止损坏或被篡改的记录把文件移动到隔离目录之外。
fn validate_journal(journal: &RecoveryJournal) -> Result<(), String> {
    if journal.version != RECOVERY_JOURNAL_VERSION {
        return Err(format!("不支持的恢复记录版本：{}", journal.version));
    }
    if !is_plain_file_name(&journal.quarantine_file) {
        return Err("恢复记录中的隔离文件名非法".to_owned());
    }
    if let Some(staged) = &journal.staged_file
        && !is_plain_file_name(staged)
    {
        return Err("恢复记录中的临时文件名非法".to_owned());
    }
    for suffix in &journal.original_sidecars {
        if !SIDECAR_SUFFIXES.contains(&suffix.as_str()) {
            return Err("恢复记录包含未知侧车后缀".to_owned());
        }
    }
    Ok(())
}

/// 恢复记录只允许单级普通文件名，拒绝路径分隔符和 `..` 防止越界移动。
fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// 原子写入恢复阶段：先写临时文件并 fsync，再重命名覆盖正式记录，保证崩溃可恢复。
fn write_journal(paths: &StoragePaths, journal: &RecoveryJournal) -> Result<(), StorageError> {
    let directory = paths.recovery_dir();
    fs::create_dir_all(&directory)
        .map_err(|error| from_io_error("recovery-journal", &directory, error))?;
    let path = journal_path(paths);
    let sequence = NEXT_JOURNAL_TEMP.fetch_add(1, Ordering::Relaxed);
    let temp_path = directory.join(format!(
        "pending-{}-{:013}-{sequence}.tmp",
        std::process::id(),
        now_unix_ms()
    ));
    let payload = serde_json::to_vec_pretty(journal).map_err(|error| {
        StorageError::new(
            StorageErrorKind::Io,
            "recovery-journal",
            format!("序列化恢复记录失败：{error}"),
            RecoveryAction::Retry,
        )
        .with_path(&path)
    })?;
    let write_result = (|| -> Result<(), StorageError> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp_path)
            .map_err(|error| from_io_error("recovery-journal", &temp_path, error))?;
        file.write_all(&payload)
            .map_err(|error| from_io_error("recovery-journal", &temp_path, error))?;
        file.sync_all()
            .map_err(|error| from_io_error("recovery-journal", &temp_path, error))?;
        drop(file);
        fs::rename(&temp_path, &path)
            .map_err(|error| from_io_error("recovery-journal", &path, error))?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}

/// 删除恢复记录；不存在视为已清理，其他错误返回可重试错误。
fn remove_journal(paths: &StoragePaths) -> Result<(), StorageError> {
    let path = journal_path(paths);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(from_io_error("recovery-journal", &path, error)),
    }
}

/// 删除尚未安装的临时新库文件；不存在视为成功。
fn remove_staged_file(paths: &StoragePaths, journal: &RecoveryJournal) -> Result<(), StorageError> {
    let Some(staged) = &journal.staged_file else {
        return Ok(());
    };
    let path = paths.data_dir().join(staged);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(rollback_error(
            paths,
            journal,
            &path,
            format!("删除恢复临时文件失败：{error}"),
        )),
    }
}

/// 按记录阶段把活动文件恢复到原始集合，并保持可重复执行以支持回滚中途再次中断。
fn rollback_journal(paths: &StoragePaths, journal: &RecoveryJournal) -> Result<(), StorageError> {
    let db_path = paths.database_path();
    let quarantine_main = paths.quarantine_dir().join(&journal.quarantine_file);
    match journal.phase {
        RecoveryPhase::Prepared => {
            remove_staged_file(paths, journal)?;
            remove_journal(paths)?;
            Ok(())
        }
        RecoveryPhase::Committed => remove_journal(paths),
        RecoveryPhase::MovingOriginal => {
            rollback_moving_original(paths, journal, &db_path, &quarantine_main)?;
            remove_staged_file(paths, journal)?;
            remove_journal(paths)
        }
        RecoveryPhase::Installing | RecoveryPhase::Verifying => {
            rollback_installed(paths, journal, &db_path, &quarantine_main)?;
            remove_staged_file(paths, journal)?;
            remove_journal(paths)
        }
    }
}

/// 在“原文件移动中”阶段把已移入隔离区的侧车/主库移回，未移动的文件保持不动。
fn rollback_moving_original(
    paths: &StoragePaths,
    journal: &RecoveryJournal,
    db_path: &Path,
    quarantine_main: &Path,
) -> Result<(), StorageError> {
    if journal.original_main {
        restore_file_pair(paths, journal, quarantine_main, db_path, "主库", true)?;
    } else {
        if fs::metadata(db_path).is_ok() {
            return Err(rollback_error(
                paths,
                journal,
                db_path,
                "原数据库不存在但活动主库在移动阶段意外出现，拒绝覆盖".to_owned(),
            ));
        }
        if fs::metadata(quarantine_main).is_ok() {
            return Err(rollback_error(
                paths,
                journal,
                quarantine_main,
                "原数据库不存在但隔离区出现主库文件，需人工核对".to_owned(),
            ));
        }
    }
    for suffix in SIDECAR_SUFFIXES {
        let active = sidecar_path(db_path, suffix);
        let quarantined = sidecar_path(quarantine_main, suffix);
        if journal.original_sidecars.iter().any(|item| item == suffix) {
            restore_file_pair(
                paths,
                journal,
                &quarantined,
                &active,
                &format!("侧车 {suffix}"),
                true,
            )?;
        } else if fs::metadata(&quarantined).is_ok() {
            return Err(rollback_error(
                paths,
                journal,
                &quarantined,
                format!("原数据库不含侧车 {suffix}，但隔离区发现该文件，需人工核对"),
            ));
        }
    }
    Ok(())
}

/// 在“安装/验证”阶段移除新库及其侧车，再把隔离区中的完整原件集合恢复回活动路径。
fn rollback_installed(
    paths: &StoragePaths,
    journal: &RecoveryJournal,
    db_path: &Path,
    quarantine_main: &Path,
) -> Result<(), StorageError> {
    if journal.original_main {
        if path_exists(quarantine_main) {
            remove_active_file(paths, journal, db_path, "新安装主库")?;
            fs::rename(quarantine_main, db_path).map_err(|error| {
                rollback_error(paths, journal, db_path, format!("恢复原主库失败：{error}"))
            })?;
        } else if !path_exists(db_path) {
            return Err(rollback_error(
                paths,
                journal,
                db_path,
                "原主库既不在隔离区也不在活动路径，无法完成回滚".to_owned(),
            ));
        }
    } else {
        remove_active_file(paths, journal, db_path, "新安装主库")?;
        if path_exists(quarantine_main) {
            return Err(rollback_error(
                paths,
                journal,
                quarantine_main,
                "原数据库不存在但隔离区出现主库文件，需人工核对".to_owned(),
            ));
        }
    }
    for suffix in SIDECAR_SUFFIXES {
        let active = sidecar_path(db_path, suffix);
        let quarantined = sidecar_path(quarantine_main, suffix);
        if journal.original_sidecars.iter().any(|item| item == suffix) {
            if path_exists(&quarantined) {
                remove_active_file(paths, journal, &active, &format!("新库侧车 {suffix}"))?;
                fs::rename(&quarantined, &active).map_err(|error| {
                    rollback_error(
                        paths,
                        journal,
                        &active,
                        format!("恢复原侧车 {suffix} 失败：{error}"),
                    )
                })?;
            } else if !path_exists(&active) {
                return Err(rollback_error(
                    paths,
                    journal,
                    &active,
                    format!("原侧车 {suffix} 既不在隔离区也不在活动路径，无法完成回滚"),
                ));
            }
        } else {
            remove_active_file(paths, journal, &active, &format!("新库侧车 {suffix}"))?;
            if path_exists(&quarantined) {
                return Err(rollback_error(
                    paths,
                    journal,
                    &quarantined,
                    format!("原数据库不含侧车 {suffix}，但隔离区发现该文件，需人工核对"),
                ));
            }
        }
    }
    Ok(())
}

/// 将隔离文件恢复到活动路径；两边同时存在或同时缺失都视为状态不明并停止。
fn restore_file_pair(
    paths: &StoragePaths,
    journal: &RecoveryJournal,
    quarantine_path: &Path,
    active_path: &Path,
    label: &str,
    must_exist: bool,
) -> Result<(), StorageError> {
    let quarantined = path_exists(quarantine_path);
    let active = path_exists(active_path);
    match (quarantined, active) {
        (true, false) => fs::rename(quarantine_path, active_path).map_err(|error| {
            rollback_error(
                paths,
                journal,
                active_path,
                format!("恢复原{label}失败：{error}"),
            )
        }),
        (false, true) => Ok(()),
        (false, false) if !must_exist => Ok(()),
        (false, false) => Err(rollback_error(
            paths,
            journal,
            active_path,
            format!("原{label}既不在隔离区也不在活动路径，无法完成回滚"),
        )),
        (true, true) => Err(rollback_error(
            paths,
            journal,
            active_path,
            format!("原{label}同时存在于隔离区和活动路径，拒绝覆盖"),
        )),
    }
}

/// 判断路径是否存在且为文件；目录等异常类型会在后续操作中暴露为错误。
fn path_exists(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(metadata) => metadata.is_file(),
        Err(_) => false,
    }
}

/// 删除回滚过程中确认属于新库的活动文件；不存在视为成功。
fn remove_active_file(
    paths: &StoragePaths,
    journal: &RecoveryJournal,
    path: &Path,
    label: &str,
) -> Result<(), StorageError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(rollback_error(
            paths,
            journal,
            path,
            format!("删除{label}失败：{error}"),
        )),
    }
}

/// 普通恢复失败时尝试回滚；回滚失败则保留持久化记录并上报 RecoveryPending。
fn abort_with_rollback(
    paths: &StoragePaths,
    journal: &RecoveryJournal,
    original_error: StorageError,
) -> StorageError {
    match rollback_journal(paths, journal) {
        Ok(()) => original_error,
        Err(rollback_error) => StorageError::new(
            StorageErrorKind::RecoveryPending,
            "recovery-rollback",
            format!(
                "{}；回滚未完成：{}",
                original_error.message(),
                rollback_error.message()
            ),
            RecoveryAction::RetryRecovery {
                journal_path: journal_path(paths),
            },
        )
        .with_path(paths.database_path()),
    }
}

/// 构造回滚期间的文件错误，统一携带恢复记录路径供下次打开重试。
fn rollback_error(
    paths: &StoragePaths,
    _journal: &RecoveryJournal,
    target: &Path,
    detail: String,
) -> StorageError {
    StorageError::new(
        StorageErrorKind::RecoveryPending,
        "recovery-rollback",
        detail,
        RecoveryAction::RetryRecovery {
            journal_path: journal_path(paths),
        },
    )
    .with_path(target)
}

/// 构造模拟中断错误；故意不执行回滚，模拟进程在恢复事务中途退出的持久状态。
fn pending_interrupted(paths: &StoragePaths) -> StorageError {
    StorageError::new(
        StorageErrorKind::RecoveryPending,
        "recovery-interrupted",
        "恢复事务被中断，已保留恢复记录等待下次打开或恢复入口回滚/收尾",
        RecoveryAction::RetryRecovery {
            journal_path: journal_path(paths),
        },
    )
    .with_path(paths.database_path())
}

/// 清洗隔离文件标签，只保留安全 ASCII 字符并限制长度。
fn sanitize_tag(tag: &str) -> String {
    let mut cleaned = String::new();
    for ch in tag.chars() {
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
        "recovery".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 返回当前 Unix 毫秒时间戳；异常时钟回退为 0，不影响恢复唯一命名。
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
