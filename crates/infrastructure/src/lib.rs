// @author kongweiguang

//! Runba 基础设施适配器。
//!
//! 所有 Tokio 调度都通过组合根传入的共享 `Handle` 使用，crate 内不创建或关闭
//! 运行时；P04 的任务派发、计时和一次性隔离工作目录保持原接口。P06 在此提供
//! SQLite 持久化、命名空间设置、脱敏诊断日志、环境目录隔离、备份与损坏/较新
//! 版本恢复；所有磁盘与数据库阻塞操作都可通过 `StorageService` 转到共享阻塞
//! 线程池，供桌面组合根非阻塞接入。

#![forbid(unsafe_code)]

mod backup;
mod database;
mod diagnostics;
mod error;
mod executor;
mod paths;
mod preflight;
mod recovery;
mod schema;
mod service;
mod settings;
mod timer;
mod workspace;

pub use backup::{BackupInfo, RecoveryReport, list_backups, validate_backup};
pub use database::{SqliteConfig, SqliteStore, Synchronous};
pub use diagnostics::{DiagnosticField, DiagnosticLevel, DiagnosticLogger, LogConfig};
pub use error::{RecoveryAction, StorageError, StorageErrorKind};
pub use executor::TokioExecutor;
pub use paths::{StorageEnvironment, StoragePaths, StoragePlatform, resolve_default_paths};
pub use schema::CURRENT_SCHEMA_VERSION;
pub use service::StorageService;
pub use settings::{SettingEntry, SettingsStore};
pub use timer::TokioTimer;
pub use workspace::IsolatedWorkspace;
