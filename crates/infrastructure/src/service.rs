// @author kongweiguang

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use tokio::runtime::Handle;

use crate::backup::{BackupInfo, RecoveryReport, list_backups};
use crate::database::{SqliteConfig, SqliteStore};
use crate::diagnostics::{DiagnosticField, DiagnosticLevel, DiagnosticLogger, LogConfig};
use crate::error::{RecoveryAction, StorageError, StorageErrorKind};
use crate::paths::StoragePaths;
use crate::settings::{SettingEntry, SettingsStore};

struct StorageInner {
    paths: StoragePaths,
    store: Arc<SqliteStore>,
    settings: SettingsStore,
    logger: DiagnosticLogger,
}

/// 桌面宿主的非阻塞存储服务。
///
/// 仅借用组合根传入的共享 Tokio `Handle`，通过 `spawn_blocking` 把 SQLite 与
/// 日志文件操作移出 UI/事件循环线程；服务自身不创建或关闭运行时，可在桌面
/// 组合根里作为单个共享实例克隆使用。每个异步调用都等待真实结果返回，不把
/// 提交成功误报为业务完成。
#[derive(Clone)]
pub struct StorageService {
    inner: Arc<StorageInner>,
    handle: Handle,
}

impl StorageService {
    /// 在共享运行时的阻塞线程池中打开存储、执行迁移并初始化脱敏日志。
    ///
    /// 打开失败（包括损坏、较新版本、只读或权限异常）原样返回带恢复动作的
    /// 错误；调用线程不执行磁盘或 SQLite 阻塞工作。
    pub async fn open(
        handle: Handle,
        paths: StoragePaths,
        sqlite: SqliteConfig,
        log: LogConfig,
    ) -> Result<Self, StorageError> {
        let blocking_handle = handle.clone();
        let join = blocking_handle.spawn_blocking(move || open_inner(paths, sqlite, log));
        match join.await {
            Ok(result) => result.map(|inner| Self {
                inner: Arc::new(inner),
                handle,
            }),
            Err(error) => Err(join_error("storage-open", error)),
        }
    }

    /// 同步打开入口，仅供 CLI、测试或已经在后台线程中的调用方使用。
    ///
    /// 桌面 UI 和事件循环线程必须使用异步 `open`，避免在界面线程执行迁移或
    /// 文件 I/O；该入口仍保留共享 Handle 供后续异步调用使用。
    pub fn open_blocking(
        handle: Handle,
        paths: StoragePaths,
        sqlite: SqliteConfig,
        log: LogConfig,
    ) -> Result<Self, StorageError> {
        let inner = open_inner(paths, sqlite, log)?;
        Ok(Self {
            inner: Arc::new(inner),
            handle,
        })
    }

    /// 返回当前服务使用的目录布局，便于宿主展示隔离路径和派生缓存位置。
    pub fn paths(&self) -> &StoragePaths {
        &self.inner.paths
    }

    /// 异步读取设置值；数据库操作在阻塞线程池完成。
    pub async fn settings_get(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<Option<Value>, StorageError> {
        let namespace = namespace.to_owned();
        let key = key.to_owned();
        self.run_blocking("settings-get", move |inner| {
            inner.settings.get(&namespace, &key)
        })
        .await
    }

    /// 异步写入设置值；设置内容不会进入日志或错误文本。
    pub async fn settings_set(
        &self,
        namespace: &str,
        key: &str,
        value: Value,
    ) -> Result<(), StorageError> {
        let namespace = namespace.to_owned();
        let key = key.to_owned();
        self.run_blocking("settings-set", move |inner| {
            inner.settings.set(&namespace, &key, &value)
        })
        .await
    }

    /// 异步删除单条设置并返回是否命中已有记录。
    pub async fn settings_remove(&self, namespace: &str, key: &str) -> Result<bool, StorageError> {
        let namespace = namespace.to_owned();
        let key = key.to_owned();
        self.run_blocking("settings-remove", move |inner| {
            inner.settings.remove(&namespace, &key)
        })
        .await
    }

    /// 异步列出命名空间设置，可按 key 前缀过滤。
    pub async fn settings_list(
        &self,
        namespace: &str,
        prefix: Option<&str>,
    ) -> Result<Vec<SettingEntry>, StorageError> {
        let namespace = namespace.to_owned();
        let prefix = prefix.map(str::to_owned);
        self.run_blocking("settings-list", move |inner| {
            inner.settings.list(&namespace, prefix.as_deref())
        })
        .await
    }

    /// 异步删除整个命名空间设置，供插件卸载或设置重置调用。
    pub async fn settings_delete_namespace(&self, namespace: &str) -> Result<usize, StorageError> {
        let namespace = namespace.to_owned();
        self.run_blocking("settings-delete-namespace", move |inner| {
            inner.settings.delete_namespace(&namespace)
        })
        .await
    }

    /// 异步创建一致性备份，完成后返回已校验的备份信息。
    pub async fn create_backup(&self, reason: &str) -> Result<BackupInfo, StorageError> {
        let reason = reason.to_owned();
        self.run_blocking("backup-create", move |inner| {
            inner.store.create_backup(&reason)
        })
        .await
    }

    /// 异步列出全部有效备份。
    pub async fn list_backups(&self) -> Result<Vec<BackupInfo>, StorageError> {
        self.run_blocking("list-backups", move |inner| list_backups(&inner.paths))
            .await
    }

    /// 异步写入脱敏结构化诊断日志；敏感字段在进入阻塞线程前已脱敏。
    pub async fn log(
        &self,
        level: DiagnosticLevel,
        component: &str,
        event: &str,
        fields: Vec<DiagnosticField>,
    ) -> Result<(), StorageError> {
        let component = component.to_owned();
        let event = event.to_owned();
        self.run_blocking("log-write", move |inner| {
            inner.logger.log(level, &component, &event, &fields)
        })
        .await
    }

    /// 异步读取当前 Schema 版本。
    pub async fn schema_version(&self) -> Result<u32, StorageError> {
        self.run_blocking("schema-version", move |inner| inner.store.schema_version())
            .await
    }

    /// 异步执行数据库快速完整性检查。
    pub async fn verify_integrity(&self) -> Result<(), StorageError> {
        self.run_blocking("integrity-check", move |inner| {
            inner.store.verify_integrity()
        })
        .await
    }

    /// 异步从最新兼容备份恢复并保留当前原件，供桌面恢复对话框直接调用。
    pub async fn recover_with_backup(
        handle: Handle,
        paths: StoragePaths,
        config: SqliteConfig,
    ) -> Result<RecoveryReport, StorageError> {
        let blocking_handle = handle;
        let join = blocking_handle
            .spawn_blocking(move || SqliteStore::recover_with_backup(&paths, config));
        match join.await {
            Ok(result) => result,
            Err(error) => Err(join_error("recover-with-backup", error)),
        }
    }

    /// 异步保留损坏或较新版本原件后创建新库，供明确确认的恢复流程调用。
    pub async fn reset_after_preserving(
        handle: Handle,
        paths: StoragePaths,
        config: SqliteConfig,
    ) -> Result<RecoveryReport, StorageError> {
        let blocking_handle = handle;
        let join = blocking_handle
            .spawn_blocking(move || SqliteStore::reset_after_preserving(&paths, config));
        match join.await {
            Ok(result) => result,
            Err(error) => Err(join_error("reset-after-preserving", error)),
        }
    }

    /// 异步从指定备份文件恢复并保留当前原件，供用户选择备份后调用。
    pub async fn restore_backup(
        handle: Handle,
        paths: StoragePaths,
        backup_path: PathBuf,
        config: SqliteConfig,
    ) -> Result<RecoveryReport, StorageError> {
        let blocking_handle = handle;
        let join = blocking_handle
            .spawn_blocking(move || SqliteStore::restore_backup(&paths, &backup_path, config));
        match join.await {
            Ok(result) => result,
            Err(error) => Err(join_error("restore-backup", error)),
        }
    }

    /// 将闭包提交到共享阻塞线程池并等待结果；JoinError 只报告任务异常终止原因。
    async fn run_blocking<T, F>(&self, operation: &'static str, work: F) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&StorageInner) -> Result<T, StorageError> + Send + 'static,
    {
        let inner = self.inner.clone();
        let join = self.handle.spawn_blocking(move || work(&inner));
        match join.await {
            Ok(result) => result,
            Err(error) => Err(join_error(operation, error)),
        }
    }
}

/// 同步打开存储与日志器，供异步入口和同步入口共用。
fn open_inner(
    paths: StoragePaths,
    sqlite: SqliteConfig,
    log: LogConfig,
) -> Result<StorageInner, StorageError> {
    let store = Arc::new(SqliteStore::open(&paths, sqlite)?);
    let logger = DiagnosticLogger::open(&paths, log)?;
    let settings = SettingsStore::new(store.clone());
    Ok(StorageInner {
        paths,
        store,
        settings,
        logger,
    })
}

/// 把 Tokio JoinError 转成存储端口错误；不包含闭包内的用户数据，仅报告任务异常。
fn join_error(operation: &'static str, error: tokio::task::JoinError) -> StorageError {
    let reason = if error.is_cancelled() {
        "后台任务被取消"
    } else if error.is_panic() {
        "后台任务异常终止"
    } else {
        "后台任务未能完成"
    };
    StorageError::new(
        StorageErrorKind::Io,
        operation,
        format!("{reason}：{error}"),
        RecoveryAction::Retry,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IsolatedWorkspace;
    use crate::paths::StorageEnvironment;
    use rusqlite::Connection as RawConnection;
    use std::time::{Duration, Instant};

    /// 验证异步服务可在注入运行时中完成打开、设置、日志、备份与完整性检查。
    #[test]
    fn async_storage_service_runs_all_operations_on_blocking_pool() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("创建隔离测试运行时");
        let mut workspace = IsolatedWorkspace::create("p06-service").expect("创建隔离目录");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, workspace.root()).expect("构造路径");
        let handle = runtime.handle().clone();
        runtime.block_on(async move {
            let service = StorageService::open(
                handle.clone(),
                paths.clone(),
                SqliteConfig::default(),
                LogConfig::default(),
            )
            .await
            .expect("异步打开服务");
            service
                .settings_set("app", "language", serde_json::json!("zh-CN"))
                .await
                .expect("异步写入设置");
            assert_eq!(
                service
                    .settings_get("app", "language")
                    .await
                    .expect("读取设置"),
                Some(serde_json::json!("zh-CN"))
            );
            assert_eq!(
                service
                    .settings_list("app", None)
                    .await
                    .expect("列表")
                    .len(),
                1
            );
            service
                .log(
                    DiagnosticLevel::Info,
                    "desktop",
                    "storage-ready",
                    vec![
                        DiagnosticField::public("password", "hidden-value"),
                        DiagnosticField::count("backups", 1),
                    ],
                )
                .await
                .expect("写入诊断日志");
            let backup = service.create_backup("manual").await.expect("创建备份");
            assert_eq!(backup.schema_version, crate::CURRENT_SCHEMA_VERSION);
            assert_eq!(service.list_backups().await.expect("列出备份").len(), 1);
            assert_eq!(
                service.schema_version().await.expect("版本"),
                crate::CURRENT_SCHEMA_VERSION
            );
            service.verify_integrity().await.expect("完整性检查");
            let log_text = std::fs::read_to_string(paths.log_file()).expect("读取诊断日志");
            assert!(!log_text.contains("hidden-value"));
            assert!(
                service
                    .settings_remove("app", "language")
                    .await
                    .expect("删除设置")
            );
            assert!(
                service
                    .settings_get("app", "language")
                    .await
                    .expect("删除后读取")
                    .is_none()
            );
            drop(service);
        });
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证数据库被占用时异步设置操作不会阻塞当前线程的计时器，并返回可重试错误。
    #[test]
    fn async_settings_do_not_block_current_thread_while_database_is_busy() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("创建隔离测试运行时");
        let mut workspace = IsolatedWorkspace::create("p06-service-busy").expect("创建隔离目录");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, workspace.root()).expect("构造路径");
        let handle = runtime.handle().clone();
        runtime.block_on(async {
            let service = StorageService::open(
                handle.clone(),
                paths.clone(),
                SqliteConfig {
                    busy_timeout: Duration::from_millis(350),
                    ..SqliteConfig::default()
                },
                LogConfig::default(),
            )
            .await
            .expect("打开服务");
            let raw = RawConnection::open(paths.database_path()).expect("打开占用连接");
            raw.execute_batch("BEGIN IMMEDIATE;").expect("占用写锁");
            let start = Instant::now();
            let busy_service = service.clone();
            let busy_task = tokio::spawn(async move {
                busy_service
                    .settings_set("app", "blocked", serde_json::json!(1))
                    .await
            });
            tokio::time::sleep(Duration::from_millis(30)).await;
            let timer_elapsed = start.elapsed();
            let result = busy_task.await.expect("后台写任务不应 panic");
            let error = result.expect_err("写锁被占用应返回 Busy");
            assert_eq!(error.kind(), StorageErrorKind::Busy);
            assert!(
                timer_elapsed < Duration::from_millis(250),
                "阻塞数据库操作不得卡住当前线程计时器，实际耗时 {timer_elapsed:?}"
            );
            raw.execute_batch("ROLLBACK;").expect("释放写锁");
            drop(raw);
            drop(service);
        });
        workspace.cleanup().expect("清理隔离目录");
    }
}
