// @author kongweiguang

//! Runba 插件管理（P11）：安装预检、权限记录、版本切换、事务恢复与独立数据管理。
//!
//! 本 crate 把 `.runba` 包从本地文件或经签名的市场快照，经过与 P03 契约一致的
//! 预检、确认复核、旁路解包、旧实例停止、数据备份、原子注册表切换与首次激活健康
//! 确认，落到 P06 `StoragePaths::plugin_data_dir()` 下的版本目录与持久授权记录。
//!
//! 对外接口供 P12/P13 运行时、P14 CLI 与 P16 插件中心直接消费：
//! - 预检与确认：[`PluginManager::preflight`] / [`PluginManager::confirm_install`]；
//! - 生命周期：[`PluginManager::disable_plugin`] / [`PluginManager::enable_plugin`] /
//!   [`PluginManager::repair_plugin`] / [`PluginManager::uninstall_plugin`] /
//!   [`PluginManager::stop_plugin`] / [`PluginManager::stop_all`]；
//! - 权限：[`PluginManager::grant_permission`] / [`PluginManager::revoke_permission`] /
//!   [`PluginManager::has_permission`] / [`PluginManager::has_network_permission`]；
//! - 运行时与命令：[`PluginManager::resolve_plugin_runtime`] /
//!   [`PluginManager::active_commands`] / [`PluginManager::registered_commands`]；
//! - 数据：[`PluginManager::plugin_data_dir`] / [`PluginManager::clear_plugin_data`]。
//!
//! 管理器本身是同步文件与事务 API，不创建运行时；桌面端应在阻塞线程池调用，并在
//! 打开时注入实现 [`PluginLifecycle`] 的运行时端口。默认 [`NoopLifecycle`] 只执行
//! 管理器内置的静态文件/清单/摘要检查，不加载插件代码。

#![forbid(unsafe_code)]

mod catalog;
mod error;
mod files;
mod manager;
mod model;
mod package;
mod registry;

pub use catalog::{CatalogAcceptance, VerifiedCatalogSnapshot, verify_catalog_snapshot};
pub use error::{FailureInfo, ManagerError, ManagerErrorKind};
pub use manager::PluginManager;
pub use model::{
    AuthorizationSnapshot, DEFAULT_OFFICIAL_PLUGIN_IDS, DEFAULT_OFFICIAL_PUBLISHER_ID,
    DataClearReport, ExistingPluginSummary, InstallApproval, InstallReceipt, LifecycleError,
    ManagerConfig, NoopLifecycle, PackageDigest, PackageLimits, PackageSource, PermissionDetail,
    PermissionDiff, PluginDetails, PluginLifecycle, PluginState, PluginSummary, PreflightReport,
    RecoveryOutcome, RecoveryReport, RegisteredCommand, RetainedDataInfo, RuntimeDescriptor,
    ShutdownFailure, ShutdownReport, SourceInfo, SourceKind, StopReason, UninstallReport,
    current_platform,
};

#[cfg(test)]
mod crash_tests;
