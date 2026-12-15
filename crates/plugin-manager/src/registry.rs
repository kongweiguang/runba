// @author kongweiguang

//! 插件注册表、事务日志与崩溃恢复的磁盘协议。
//!
//! 目录布局完全落在 P06 的 `StoragePaths::plugin_data_dir()` 下：
//! `registry.json` 是权威状态，`transaction.json` 是唯一在途事务日志；插件包按版本
//! 旁路放在 `<plugin_id>/versions/<version>-<摘要前缀>-<事务前缀>/`，独立数据放在
//! `<plugin_id>/data/`，更新备份放在 `backups/<txn_id>/data`。注册表与日志都以同目录
//! 临时文件 + fsync + 改名原子替换，恢复只依据落盘状态而不猜测内存。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{FailureInfo, ManagerError, ManagerErrorKind};
use crate::files::{
    io_error_path, is_link_or_reparse, join_package_path, now_unix_ms, read_json_optional,
    remove_dir_if_exists, write_json_atomic,
};
use crate::model::{
    AuthorizationSnapshot, PluginState, PluginSummary, RuntimeDescriptor, SourceRecord,
    StoredAuthorization,
};

/// 注册表与事务日志的当前结构版本；读到其他版本必须拒绝覆盖，保留原件待升级。
pub(crate) const REGISTRY_SCHEMA_VERSION: u32 = 1;
const JOURNAL_SCHEMA_VERSION: u32 = 1;
const MAX_STATE_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// 单个已安装插件的持久化记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PluginRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub manifest: runba_contracts::Manifest,
    pub install_dir: String,
    pub package_sha256: String,
    pub package_size: u64,
    pub unpacked_size: u64,
    pub file_count: usize,
    pub content_digest: String,
    pub source: SourceRecord,
    pub state: PluginState,
    pub authorization: StoredAuthorization,
    pub installed_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub last_failure: Option<FailureInfo>,
}

impl PluginRecord {
    /// 返回当前授权快照；只有 Active 状态才计算有效权限，禁用/失败不授予任何能力。
    pub(crate) fn authorization_snapshot(&self) -> AuthorizationSnapshot {
        self.authorization.snapshot(
            &self.id,
            &self.version,
            &self.manifest,
            self.state == PluginState::Active,
        )
    }

    /// 生成对外列表摘要，路径按插件根目录展开但不暴露用户原始包路径。
    pub(crate) fn summary(&self, root: &Path) -> PluginSummary {
        PluginSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            state: self.state,
            source: self.source.info(),
            authorization: self.authorization_snapshot(),
            install_dir: root.join(&self.install_dir),
            data_dir: data_dir(root, &self.id),
            last_failure: self.last_failure.clone(),
            installed_at_unix_ms: self.installed_at_unix_ms,
            updated_at_unix_ms: self.updated_at_unix_ms,
        }
    }

    /// 生成运行时描述符；P12/P13 在启动实例前调用 resolve_plugin_runtime 获取。
    pub(crate) fn runtime_descriptor(&self, root: &Path) -> RuntimeDescriptor {
        let root_dir = root.join(&self.install_dir);
        let entry_path = self
            .manifest
            .entry
            .as_ref()
            .map(|path| join_package_path(&root_dir, path.as_str()));
        let instant_entry_path = self
            .manifest
            .instant_entry
            .as_ref()
            .map(|path| join_package_path(&root_dir, path.as_str()));
        let icon_path = self
            .manifest
            .icon
            .as_ref()
            .map(|path| join_package_path(&root_dir, path.as_str()));
        RuntimeDescriptor {
            plugin_id: self.id.clone(),
            plugin_name: self.name.clone(),
            version: self.version.clone(),
            runtime: self.manifest.runtime,
            root_dir,
            entry_path,
            instant_entry_path,
            icon_path,
            manifest: self.manifest.clone(),
            source: self.source.info(),
            data_dir: data_dir(root, &self.id),
            settings_namespace: format!("plugin-settings:{}", self.id),
            storage_namespace: format!("plugin:{}", self.id),
            authorization: self.authorization_snapshot(),
        }
    }

    /// 返回清单声明的权限集合，用于授权与权限差异计算。
    pub(crate) fn declared_permissions(&self) -> BTreeSet<String> {
        self.manifest
            .permissions
            .iter()
            .map(|permission| permission.as_str().to_owned())
            .collect()
    }
}

/// 插件注册表：插件 ID 到持久化记录的映射，revision 每次写入递增便于诊断。
///
/// epoch_watermarks 按插件 ID 保存已分配过的最大授权代次，注册记录被卸载删除后仍保留；
/// 这样同 ID 重装、禁用/启用、手动停止和回滚都不会回退或复用旧代次。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Registry {
    pub schema_version: u32,
    pub revision: u64,
    pub plugins: BTreeMap<String, PluginRecord>,
    #[serde(default)]
    pub epoch_watermarks: BTreeMap<String, u64>,
}

impl Registry {
    /// 构造空注册表，首次使用且没有 registry.json 时采用。
    pub(crate) fn empty() -> Self {
        Self {
            schema_version: REGISTRY_SCHEMA_VERSION,
            revision: 0,
            plugins: BTreeMap::new(),
            epoch_watermarks: BTreeMap::new(),
        }
    }

    /// 把每个现存记录的代次同步进水位表，并补齐旧注册表缺失的绑定代次。
    ///
    /// 旧版本注册表不含 `binding_epoch`；载入时以当前授权 epoch 作为绑定下界，
    /// 避免旧值借默认 0 与新授权碰撞。已完成保存的注册表不再出现 0 绑定代次。
    pub(crate) fn normalize_epoch_watermarks(&mut self) {
        for record in self.plugins.values_mut() {
            if record.authorization.binding_epoch == 0 {
                record.authorization.binding_epoch = record.authorization.epoch;
            }
        }
        for (id, record) in &self.plugins {
            let entry = self.epoch_watermarks.entry(id.clone()).or_insert(0);
            *entry = (*entry).max(record.authorization.epoch);
        }
    }

    /// 为指定插件分配严格大于历史水位、当前记录与下限的新授权代次，并回写水位。
    ///
    /// 所有生命周期、权限、回滚与安装路径必须共用此分配器；不能仅对当前记录 +1，
    /// 否则卸载删除记录后同 ID 重装会从 1 重新开始，与运行时按插件 ID 保存的撤销代次冲突。
    pub(crate) fn allocate_epoch(&mut self, plugin_id: &str, minimum_ceiling: u64) -> u64 {
        let record_epoch = self
            .plugins
            .get(plugin_id)
            .map_or(0, |record| record.authorization.epoch);
        let watermark = self.epoch_watermarks.get(plugin_id).copied().unwrap_or(0);
        let ceiling = watermark.max(record_epoch).max(minimum_ceiling);
        let next = ceiling.saturating_add(1);
        self.epoch_watermarks.insert(plugin_id.to_owned(), next);
        next
    }

    /// 删除记录前保留并抬高水位，确保卸载后历史最高代次不会因记录消失而丢失。
    pub(crate) fn retain_epoch_watermark(&mut self, plugin_id: &str, minimum: u64) {
        let record_epoch = self
            .plugins
            .get(plugin_id)
            .map_or(0, |record| record.authorization.epoch);
        let watermark = self.epoch_watermarks.get(plugin_id).copied().unwrap_or(0);
        let next = watermark.max(record_epoch).max(minimum);
        if next > 0 {
            self.epoch_watermarks.insert(plugin_id.to_owned(), next);
        }
    }

    /// 校验结构版本和每条记录的关键路径约束；损坏状态保留原件并返回 StateCorrupt。
    pub(crate) fn validate(&self, operation: &'static str) -> Result<(), ManagerError> {
        if self.schema_version != REGISTRY_SCHEMA_VERSION {
            return Err(ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                operation,
                format!(
                    "插件注册表版本 {} 不受支持（当前 {}），原件已保留",
                    self.schema_version, REGISTRY_SCHEMA_VERSION
                ),
            ));
        }
        for (id, record) in &self.plugins {
            if id != &record.id || record.manifest.id.as_str() != record.id {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "插件注册表键、记录 ID 与清单 ID 不一致",
                ));
            }
            if record.manifest.version.as_str() != record.version {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "插件记录的版本与清单版本不一致",
                ));
            }
            if !is_safe_relative(&record.install_dir)
                || !record
                    .install_dir
                    .starts_with(&format!("{}/versions/", record.id))
            {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "插件记录的安装目录不在允许的版本子目录内",
                ));
            }
            if !is_sha256_hex(&record.package_sha256) || !is_sha256_hex(&record.content_digest) {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "插件记录包含非法摘要字段",
                ));
            }
            runba_contracts::validate_manifest(&record.manifest).map_err(|_| {
                ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "插件记录内嵌清单未通过契约校验，原件已保留",
                )
            })?;
            if record.authorization.epoch == 0 || record.authorization.epoch == u64::MAX {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "插件记录的授权代次越界，原件已保留",
                ));
            }
            if record.authorization.binding_epoch == 0
                || record.authorization.binding_epoch > record.authorization.epoch
            {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "插件记录的实例绑定代次无效，原件已保留",
                ));
            }
        }
        for (id, watermark) in &self.epoch_watermarks {
            if !runba_contracts::is_plugin_id(id) || *watermark == 0 || *watermark == u64::MAX {
                return Err(ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    operation,
                    "授权代次水位表包含非法插件 ID 或越界值，原件已保留",
                ));
            }
        }
        Ok(())
    }
}

/// 在途安装事务的阶段；只有 Committed 表示新版本已通过健康检查并确认。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum JournalPhase {
    Prepared,
    VersionInstalled,
    DataBackedUp,
    Switched,
    RollingBack,
    Committed,
}

/// 安装/更新事务日志，保存回滚所需的完整前置注册表与数据备份位置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct InstallJournal {
    pub schema_version: u32,
    pub txn_id: String,
    pub plugin_id: String,
    pub target_version: String,
    pub target_install_dir: String,
    pub previous_registry: Registry,
    /// 旧版本是否处于可运行/可回退记录（Active 或 Disabled）；False 表示全新安装或替换 Failed。
    pub has_previous_active: bool,
    pub backup_rel: Option<String>,
    pub data_existed_before: bool,
    /// 新版本在健康检查中会收到的授权代次；旧日志缺少该字段时由恢复逻辑按记录推导。
    #[serde(default)]
    pub attempted_epoch: u64,
    pub failure: Option<FailureInfo>,
    pub phase: JournalPhase,
    pub started_at_unix_ms: u64,
}

impl InstallJournal {
    /// 校验事务日志结构与路径安全，防止损坏日志驱动删除根目录外的文件。
    pub(crate) fn validate(&self, operation: &'static str) -> Result<(), ManagerError> {
        if self.schema_version != JOURNAL_SCHEMA_VERSION {
            return Err(ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                operation,
                "事务日志版本不受支持，原件已保留",
            ));
        }
        if !runba_contracts::is_plugin_id(&self.plugin_id)
            || !is_safe_relative(&self.target_install_dir)
            || !self
                .target_install_dir
                .starts_with(&format!("{}/versions/", self.plugin_id))
        {
            return Err(ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                operation,
                "事务日志的插件 ID 或目标版本目录不安全",
            ));
        }
        if let Some(backup) = &self.backup_rel
            && (!is_safe_relative(backup)
                || !backup.starts_with(&format!("backups/{}/", self.txn_id)))
        {
            return Err(ManagerError::new(
                ManagerErrorKind::StateCorrupt,
                operation,
                "事务日志的备份路径不安全",
            ));
        }
        self.previous_registry.validate(operation)?;
        Ok(())
    }
}

/// 插件根目录（P06 StoragePaths::plugin_data_dir）。
pub(crate) fn registry_path(root: &Path) -> PathBuf {
    root.join("registry.json")
}

/// 唯一在途事务日志路径。
pub(crate) fn journal_path(root: &Path) -> PathBuf {
    root.join("transaction.json")
}

/// 暂存目录根，事务结束后由 GC 清空。
pub(crate) fn staging_root(root: &Path) -> PathBuf {
    root.join("staging")
}

/// 更新前数据备份根，事务结束后由 GC 清空。
pub(crate) fn backups_root(root: &Path) -> PathBuf {
    root.join("backups")
}

/// 插件独立数据目录（保留在卸载后的目录）。
pub(crate) fn data_dir(root: &Path, plugin_id: &str) -> PathBuf {
    root.join(plugin_id).join("data")
}

/// 读取注册表；缺失视为全新状态，损坏或版本不支持直接报错且不覆盖原件。
pub(crate) fn load_registry(root: &Path) -> Result<Registry, ManagerError> {
    let path = registry_path(root);
    let registry: Option<Registry> =
        read_json_optional(&path, MAX_STATE_FILE_BYTES, "load-registry")?;
    match registry {
        Some(mut registry) => {
            // 先为旧注册表补齐绑定代次/水位，再统一校验落盘不变量。
            registry.normalize_epoch_watermarks();
            registry.validate("load-registry")?;
            Ok(registry)
        }
        None => Ok(Registry::empty()),
    }
}

/// 原子保存注册表；调用方负责保证已在操作锁内并更新内存快照。
pub(crate) fn save_registry(root: &Path, registry: &Registry) -> Result<(), ManagerError> {
    registry.validate("save-registry")?;
    write_json_atomic(&registry_path(root), registry, "save-registry")
}

/// 读取可选事务日志并校验；缺失返回 None，损坏返回 StateCorrupt 保留原件。
///
/// 旧版本写出的 `transaction.json` 没有 `binding_epoch` 与水位字段，必须在
/// `previous_registry.validate` 前沿用注册表迁移逻辑补齐，否则恢复逻辑根本
/// 无法启动；补齐后的绑定代次以旧 epoch 为下界，恢复阶段仍会按失效操作提升。
pub(crate) fn load_journal(root: &Path) -> Result<Option<InstallJournal>, ManagerError> {
    let journal: Option<InstallJournal> =
        read_json_optional(&journal_path(root), MAX_STATE_FILE_BYTES, "load-journal")?;
    match journal {
        Some(mut journal) => {
            journal.previous_registry.normalize_epoch_watermarks();
            journal.validate("load-journal")?;
            Ok(Some(journal))
        }
        None => Ok(None),
    }
}

/// 原子写入事务日志；每个阶段切换前调用，保证崩溃后能判断恢复方向。
pub(crate) fn save_journal(root: &Path, journal: &InstallJournal) -> Result<(), ManagerError> {
    journal.validate("save-journal")?;
    write_json_atomic(&journal_path(root), journal, "save-journal")
}

/// 移除事务日志；只有恢复或提交清理完成后才允许调用。
pub(crate) fn clear_journal(root: &Path) -> Result<(), ManagerError> {
    let path = journal_path(root);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error_path("clear-journal", &path, error)),
    }
}

/// 清理事务相关临时路径；remove_target 仅在回滚确认不需要保留新版本目录时传 true。
pub(crate) fn cleanup_txn_paths(
    root: &Path,
    journal: &InstallJournal,
    remove_target: bool,
) -> Result<(), ManagerError> {
    if remove_target {
        remove_dir_if_exists(
            &root.join(&journal.target_install_dir),
            "cleanup-transaction",
        )?;
    }
    remove_dir_if_exists(
        &backups_root(root).join(&journal.txn_id),
        "cleanup-transaction",
    )?;
    remove_dir_if_exists(
        &staging_root(root).join(&journal.txn_id),
        "cleanup-transaction",
    )?;
    Ok(())
}

/// 从备份恢复插件数据；幂等实现以支持回滚中断后的重启重试。
///
/// backup_rel 指向的备份存在时先移除当前数据目录再把备份整体改名回来；备份目录缺失
/// 但数据目录存在视为上次恢复已完成；没有备份且原先不存在数据目录时删除失败激活
/// 留下的新数据，保证旧版本（或全新失败态）看到激活前的数据集合。
pub(crate) fn restore_data_backup(
    root: &Path,
    journal: &InstallJournal,
) -> Result<(), ManagerError> {
    let data = data_dir(root, &journal.plugin_id);
    let data_exists = fs::symlink_metadata(&data).is_ok();
    if let Some(rel) = &journal.backup_rel {
        let backup = root.join(rel);
        match fs::symlink_metadata(&backup) {
            Ok(metadata) => {
                if !metadata.is_dir() {
                    return Err(ManagerError::new(
                        ManagerErrorKind::StateCorrupt,
                        "restore-data",
                        "数据备份位置不是目录",
                    ));
                }
                if data_exists {
                    remove_dir_if_exists(&data, "restore-data")?;
                }
                if let Some(parent) = data.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|error| io_error_path("restore-data", parent, error))?;
                }
                fs::rename(&backup, &data)
                    .map_err(|error| io_error_path("restore-data", &data, error))?;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if data_exists {
                    // 备份已在上一次回滚中被改名回数据目录；幂等重试无需再动。
                    Ok(())
                } else {
                    Err(ManagerError::new(
                        ManagerErrorKind::Io,
                        "restore-data",
                        "数据备份与插件数据目录都不存在，无法确认回滚结果",
                    ))
                }
            }
            Err(error) => Err(io_error_path("restore-data", &backup, error)),
        }
    } else if journal.data_existed_before {
        Err(ManagerError::new(
            ManagerErrorKind::StateCorrupt,
            "restore-data",
            "事务日志声称数据目录原先存在但缺少备份路径",
        ))
    } else {
        remove_dir_if_exists(&data, "restore-data")?;
        Ok(())
    }
}

/// 清理恢复或提交需要移除的事务文件，并把失败包装为可重试的 RollbackPending。
///
/// 日志最后删除：清理没成功时保留日志，下次打开继续重试，避免把未完成的引用清理
/// 当成成功；清理已经成功但删除失败时，下次重试幂等跳过已不存在的文件。
fn recover_cleanup(
    root: &Path,
    journal: &InstallJournal,
    remove_target: bool,
) -> Result<(), ManagerError> {
    cleanup_txn_paths(root, journal, remove_target).map_err(|error| {
        rollback_pending(
            "recover-transaction",
            "清理事务文件失败，事务日志已保留待下次重试",
            &error,
        )
    })?;
    clear_journal(root).map_err(|error| {
        rollback_pending(
            "recover-transaction",
            "移除事务日志失败，已保留待下次重试",
            &error,
        )
    })
}

/// 从日志字段或当前目标记录推导失败新版本实际收到的授权代次，兼容缺少新字段的旧日志。
///
/// 旧日志没有 attempted_epoch 时，从旧记录代次与水位表取下界，确保后续恢复分配不会
/// 低于已使用的代次；新日志直接返回记录下来的 attempted_epoch。
fn attempted_epoch_of(journal: &InstallJournal, current_target_epoch: Option<u64>) -> u64 {
    if journal.attempted_epoch > 0 {
        return journal.attempted_epoch;
    }
    let previous_epoch = journal
        .previous_registry
        .plugins
        .get(&journal.plugin_id)
        .map_or(0, |record| record.authorization.epoch);
    let watermark = journal
        .previous_registry
        .epoch_watermarks
        .get(&journal.plugin_id)
        .copied()
        .unwrap_or(0);
    let derived = previous_epoch.max(watermark).saturating_add(1);
    current_target_epoch.map_or(derived, |epoch| derived.max(epoch))
}

/// 处理未完成的安装事务并返回恢复报告；没有事务时返回 None。
///
/// 阶段规则：
/// - Prepared/VersionInstalled/DataBackedUp：注册表尚未切换，清掉新版本与备份；
/// - Switched：先核对注册表是否真的引用目标版本；旧版本存在则只回滚目标插件记录并
///   恢复数据，全新安装则保留新版本目录并标记 Failed 等待修复；
/// - RollingBack：续做数据恢复与按目标插件修补注册表（不覆盖其他插件后续合法变更）；
/// - Committed：只做清理，保留已验证的新版本。
///
/// 所有恢复写入都幂等：重复打开时若注册表已经是目标恢复状态，就不会再次递增
/// revision/epoch，也不会用旧快照覆盖当前注册表。
pub(crate) fn recover_pending(
    root: &Path,
) -> Result<Option<crate::model::RecoveryReport>, ManagerError> {
    let Some(journal) = load_journal(root)? else {
        return Ok(None);
    };
    let report = match journal.phase {
        JournalPhase::Prepared | JournalPhase::VersionInstalled | JournalPhase::DataBackedUp => {
            recover_cleanup(root, &journal, true)?;
            crate::model::RecoveryReport {
                txn_id: journal.txn_id.clone(),
                outcome: crate::model::RecoveryOutcome::BeforeSwitchCleaned {
                    plugin_id: journal.plugin_id.clone(),
                    attempted_version: journal.target_version.clone(),
                },
                detail: "事务在版本切换前中断，已清理暂存版本与备份，原插件未受影响".to_owned(),
            }
        }
        JournalPhase::Switched => recover_switched(root, &journal)?,
        JournalPhase::RollingBack => recover_rolling_back(root, &journal)?,
        JournalPhase::Committed => {
            recover_cleanup(root, &journal, false)?;
            crate::model::RecoveryReport {
                txn_id: journal.txn_id.clone(),
                outcome: crate::model::RecoveryOutcome::CommitFinalized {
                    plugin_id: journal.plugin_id.clone(),
                    version: journal.target_version.clone(),
                },
                detail: "已确认版本的事务中断于清理阶段，已保留新版本并完成清理".to_owned(),
            }
        }
    };
    Ok(Some(report))
}

/// 恢复 Switched 阶段：只修改受影响插件的记录，保留注册表中其他插件的最新状态。
fn recover_switched(
    root: &Path,
    journal: &InstallJournal,
) -> Result<crate::model::RecoveryReport, ManagerError> {
    let mut current = load_registry(root)?;
    let target_record = current
        .plugins
        .get(&journal.plugin_id)
        .filter(|record| {
            record.install_dir == journal.target_install_dir
                && record.version == journal.target_version
        })
        .cloned();
    let Some(target_record) = target_record else {
        recover_cleanup(root, journal, true)?;
        return Ok(crate::model::RecoveryReport {
            txn_id: journal.txn_id.clone(),
            outcome: crate::model::RecoveryOutcome::BeforeSwitchCleaned {
                plugin_id: journal.plugin_id.clone(),
                attempted_version: journal.target_version.clone(),
            },
            detail: "事务在写入注册表前中断，已清理新版本目录，原插件未受影响".to_owned(),
        });
    };
    let attempted = attempted_epoch_of(journal, Some(target_record.authorization.epoch));
    let interrupted = FailureInfo::new(
        ManagerErrorKind::ActivationFailed,
        "recover-transaction",
        "进程在激活确认前中断，未确认的新版本已回滚或标记为待修复",
        true,
        now_unix_ms(),
    );
    let failure = journal.failure.clone().unwrap_or(interrupted);
    restore_data_backup(root, journal).map_err(|error| {
        rollback_pending(
            "recover-switched",
            "恢复插件数据失败，事务日志已保留待下次重试",
            &error,
        )
    })?;
    if journal.has_previous_active {
        let previous_record = journal
            .previous_registry
            .plugins
            .get(&journal.plugin_id)
            .cloned()
            .ok_or_else(|| {
                ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    "recover-switched",
                    "事务日志声称存在旧版本但缺少旧记录",
                )
            })?;
        let restored_epoch = current.allocate_epoch(
            &journal.plugin_id,
            attempted.max(previous_record.authorization.epoch),
        );
        let mut desired = previous_record;
        desired.last_failure = Some(failure);
        desired.authorization.invalidate_at(restored_epoch);
        current.plugins.insert(journal.plugin_id.clone(), desired);
        current.revision = current.revision.saturating_add(1);
        save_registry(root, &current).map_err(|error| {
            rollback_pending(
                "recover-switched",
                "恢复旧插件记录失败，事务日志已保留待下次重试",
                &error,
            )
        })?;
        let restored_version = current
            .plugins
            .get(&journal.plugin_id)
            .map(|record| record.version.clone());
        recover_cleanup(root, journal, true)?;
        Ok(crate::model::RecoveryReport {
            txn_id: journal.txn_id.clone(),
            outcome: crate::model::RecoveryOutcome::RolledBack {
                plugin_id: journal.plugin_id.clone(),
                attempted_version: journal.target_version.clone(),
                restored_version,
            },
            detail: "未确认的新版本已回滚，旧版本与数据已恢复，保留失败诊断供重试".to_owned(),
        })
    } else {
        let mut desired = target_record;
        let mut changed = false;
        match desired.state {
            PluginState::Active => {
                let assigned = current.allocate_epoch(&journal.plugin_id, attempted);
                desired.state = PluginState::Failed;
                desired.last_failure = Some(failure);
                desired.authorization.invalidate_at(assigned);
                changed = true;
            }
            PluginState::Failed => {
                if desired.last_failure.is_none() {
                    desired.last_failure = Some(failure);
                    changed = true;
                }
                if desired.authorization.epoch <= attempted {
                    let assigned = current.allocate_epoch(&journal.plugin_id, attempted);
                    desired.authorization.invalidate_at(assigned);
                    changed = true;
                }
            }
            PluginState::Disabled => {
                // 后续合法操作已把该版本置为禁用时，保留禁用状态，只保证代次不倒退。
                if desired.authorization.epoch <= attempted {
                    let assigned = current.allocate_epoch(&journal.plugin_id, attempted);
                    desired.authorization.invalidate_at(assigned);
                    changed = true;
                }
                if desired.last_failure.is_none() {
                    desired.last_failure = Some(failure);
                    changed = true;
                }
            }
        }
        if changed {
            current.plugins.insert(journal.plugin_id.clone(), desired);
            current.revision = current.revision.saturating_add(1);
            save_registry(root, &current).map_err(|error| {
                rollback_pending(
                    "recover-switched",
                    "标记失败状态失败，事务日志已保留待下次重试",
                    &error,
                )
            })?;
        }
        // 全新安装没有旧版本可回退：保留已解包版本目录作为修复入口，只清理备份与暂存。
        recover_cleanup(root, journal, false)?;
        Ok(crate::model::RecoveryReport {
            txn_id: journal.txn_id.clone(),
            outcome: crate::model::RecoveryOutcome::ActivationMarkedFailed {
                plugin_id: journal.plugin_id.clone(),
                attempted_version: journal.target_version.clone(),
            },
            detail:
                "全新安装进程在健康确认前中断，版本目录已保留并标记为失败，可执行修复或重新安装"
                    .to_owned(),
        })
    }
}

/// 恢复 RollingBack 阶段：幂等恢复数据，只修补目标插件记录，不整体覆盖注册表。
fn recover_rolling_back(
    root: &Path,
    journal: &InstallJournal,
) -> Result<crate::model::RecoveryReport, ManagerError> {
    let failure = journal.failure.clone().unwrap_or_else(|| {
        FailureInfo::new(
            ManagerErrorKind::ActivationFailed,
            "recover-transaction",
            "进程在回滚过程中中断，已继续完成回滚",
            true,
            now_unix_ms(),
        )
    });
    let mut updated = load_registry(root)?;
    let base_revision = updated.revision;
    let target_record = updated
        .plugins
        .get(&journal.plugin_id)
        .filter(|record| {
            record.install_dir == journal.target_install_dir
                && record.version == journal.target_version
        })
        .cloned();
    let attempted = attempted_epoch_of(
        journal,
        target_record
            .as_ref()
            .map(|record| record.authorization.epoch),
    );
    restore_data_backup(root, journal).map_err(|error| {
        rollback_pending(
            "recover-rolling-back",
            "恢复插件数据失败，事务日志已保留待下次重试",
            &error,
        )
    })?;
    let mut changed = false;
    if journal.has_previous_active {
        let previous_record = journal
            .previous_registry
            .plugins
            .get(&journal.plugin_id)
            .cloned()
            .ok_or_else(|| {
                ManagerError::new(
                    ManagerErrorKind::StateCorrupt,
                    "recover-rolling-back",
                    "事务日志声称存在旧版本但缺少旧记录",
                )
            })?;
        let existing = updated.plugins.get(&journal.plugin_id).cloned();
        if let Some(existing) = existing {
            let is_target = existing.install_dir == journal.target_install_dir
                && existing.version == journal.target_version;
            let is_previous = existing.install_dir == previous_record.install_dir
                && existing.version == previous_record.version;
            if is_target {
                let restored_epoch = updated.allocate_epoch(
                    &journal.plugin_id,
                    attempted.max(previous_record.authorization.epoch),
                );
                let mut desired = previous_record;
                desired.last_failure = Some(failure);
                desired.authorization.invalidate_at(restored_epoch);
                updated.plugins.insert(journal.plugin_id.clone(), desired);
                changed = true;
            } else if is_previous {
                // 已回滚（或之后只改了启用/授权状态）：保留现有合法状态，只补齐代次与诊断。
                let needs_failure = existing.last_failure.is_none();
                let needs_epoch = existing.authorization.epoch <= attempted;
                if needs_failure || needs_epoch {
                    let assigned = if needs_epoch {
                        Some(updated.allocate_epoch(&journal.plugin_id, attempted))
                    } else {
                        None
                    };
                    if let Some(record) = updated.plugins.get_mut(&journal.plugin_id) {
                        if needs_failure {
                            record.last_failure = Some(failure);
                            changed = true;
                        }
                        if let Some(epoch) = assigned {
                            record.authorization.invalidate_at(epoch);
                            changed = true;
                        }
                    }
                }
            }
            // 其他版本说明之后发生过合法重装/更新，不再用旧快照覆盖。
        }
        if changed {
            updated.revision = base_revision.saturating_add(1);
            save_registry(root, &updated).map_err(|error| {
                rollback_pending(
                    "recover-rolling-back",
                    "恢复旧插件记录失败，事务日志已保留待下次重试",
                    &error,
                )
            })?;
        }
        let restored_version = updated
            .plugins
            .get(&journal.plugin_id)
            .map(|record| record.version.clone());
        recover_cleanup(root, journal, true)?;
        Ok(crate::model::RecoveryReport {
            txn_id: journal.txn_id.clone(),
            outcome: crate::model::RecoveryOutcome::RolledBack {
                plugin_id: journal.plugin_id.clone(),
                attempted_version: journal.target_version.clone(),
                restored_version,
            },
            detail: "回滚中断后已继续完成，旧版本与数据已恢复".to_owned(),
        })
    } else {
        let current_references_target = updated
            .plugins
            .get(&journal.plugin_id)
            .is_some_and(|record| record.install_dir == journal.target_install_dir);
        if current_references_target {
            if let Some(existing) = updated.plugins.get(&journal.plugin_id).cloned() {
                let state_active = existing.state == PluginState::Active;
                let state_failed = existing.state == PluginState::Failed;
                let needs_failure =
                    (state_active || state_failed) && existing.last_failure.is_none();
                let needs_epoch = existing.authorization.epoch <= attempted || state_active;
                if state_active || needs_failure || needs_epoch {
                    let assigned = if needs_epoch {
                        Some(updated.allocate_epoch(&journal.plugin_id, attempted))
                    } else {
                        None
                    };
                    if let Some(record) = updated.plugins.get_mut(&journal.plugin_id) {
                        if state_active {
                            record.state = PluginState::Failed;
                            changed = true;
                        }
                        if (state_active || state_failed) && record.last_failure.is_none() {
                            record.last_failure = Some(failure);
                            changed = true;
                        }
                        if let Some(epoch) = assigned {
                            record.authorization.invalidate_at(epoch);
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                updated.revision = base_revision.saturating_add(1);
                save_registry(root, &updated).map_err(|error| {
                    rollback_pending(
                        "recover-rolling-back",
                        "标记失败状态失败，事务日志已保留待下次重试",
                        &error,
                    )
                })?;
            }
            recover_cleanup(root, journal, false)?;
            Ok(crate::model::RecoveryReport {
                txn_id: journal.txn_id.clone(),
                outcome: crate::model::RecoveryOutcome::ActivationMarkedFailed {
                    plugin_id: journal.plugin_id.clone(),
                    attempted_version: journal.target_version.clone(),
                },
                detail: "全新安装回滚中断后已继续完成数据恢复，版本保留为待修复状态".to_owned(),
            })
        } else {
            // 当前记录已指向其他版本或已卸载：说明后续合法操作已生效，只清理残留目标目录。
            recover_cleanup(root, journal, true)?;
            Ok(crate::model::RecoveryReport {
                txn_id: journal.txn_id.clone(),
                outcome: crate::model::RecoveryOutcome::BeforeSwitchCleaned {
                    plugin_id: journal.plugin_id.clone(),
                    attempted_version: journal.target_version.clone(),
                },
                detail: "回滚期间注册表仍指向旧状态，已清理未提交版本".to_owned(),
            })
        }
    }
}

/// 把恢复阶段的失败包装为 RollbackPending 并保留事务日志供下次启动继续。
fn rollback_pending(operation: &'static str, message: &str, cause: &ManagerError) -> ManagerError {
    ManagerError::new(
        ManagerErrorKind::RollbackPending,
        operation,
        format!("{message}：{cause}"),
    )
}

/// 清理无引用版本目录、暂存与备份；绝不删除任何插件的 `data/` 保留目录。
///
/// 作为打开管理器与提交/卸载后的统一垃圾回收：即使上次进程在删除旧版本目录或清理
/// 暂存时中断，下次打开也能把磁盘收敛到注册表权威状态，避免残留目录被误当活动版本。
pub(crate) fn gc_unreferenced(root: &Path, registry: &Registry) {
    let staging = staging_root(root);
    if let Ok(entries) = fs::read_dir(&staging) {
        for entry in entries.flatten() {
            let _ = remove_dir_if_exists(&entry.path(), "gc");
        }
    }
    let backups = backups_root(root);
    if let Ok(entries) = fs::read_dir(&backups) {
        for entry in entries.flatten() {
            let _ = remove_dir_if_exists(&entry.path(), "gc");
        }
    }
    let referenced: BTreeSet<PathBuf> = registry
        .plugins
        .values()
        .map(|record| root.join(&record.install_dir))
        .collect();
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if matches!(name, "staging" | "backups") {
            continue;
        }
        let plugin_dir = entry.path();
        let metadata = match fs::symlink_metadata(&plugin_dir) {
            Ok(metadata) if metadata.is_dir() && !is_link_or_reparse(&metadata) => metadata,
            _ => continue,
        };
        let _ = metadata;
        let versions = plugin_dir.join("versions");
        if let Ok(children) = fs::read_dir(&versions) {
            for child in children.flatten() {
                let path = child.path();
                if !referenced.contains(&path) {
                    let _ = remove_dir_if_exists(&path, "gc");
                }
            }
        }
        // 仅当 versions 为空且没有 data 目录时尝试删除空目录；remove_dir 不会递归删除保留数据。
        let _ = fs::remove_dir(&versions);
        if fs::symlink_metadata(plugin_dir.join("data")).is_err() {
            let _ = fs::remove_dir(&plugin_dir);
        }
    }
}

/// 判断相对路径是否安全：只允许普通段与 `/` 分隔，不允许穿越、盘符或反斜杠。
pub(crate) fn is_safe_relative(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.contains(':') {
        return false;
    }
    for segment in path.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.chars().any(|ch| ch.is_control())
        {
            return false;
        }
    }
    true
}

/// 判断是否为 64 位小写十六进制 SHA-256；大小写混写不被接受。
fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
