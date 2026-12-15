// @author kongweiguang

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use runba_contracts::AppId;
use runba_infrastructure::StoragePaths;

use crate::config::IndexConfig;
use crate::discovery::{
    DiscoveryPlan, RootScan, assemble_scan_candidates, fingerprint_root, merge_candidates,
    scan_root, virtual_candidates,
};
use crate::error::{IndexError, IndexErrorKind};
use crate::icon::{AppIcon, cleanup_icon_cache, load_icon_for};
use crate::launch::{LaunchOutcome, launch_entry, reveal_entry};
use crate::model::{AppEntry, IndexPlatform, target_alive};
use crate::snapshot::{SnapshotLoad, load_snapshot, preserve_corrupt, save_snapshot};
use crate::watch::{IndexWatcher, WatchConfig, WatchEvent};

/// 一次冷启动或重建的结果。报告只含计数、标志与索引目录内的备份路径，
/// 不列出应用名称或来源目录，避免进入日志时泄露桌面内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenReport {
    pub restored_from_snapshot: bool,
    pub rebuilt: bool,
    pub corrupt_backup: Option<PathBuf>,
    pub entry_count: usize,
    pub skipped_candidates: usize,
    pub cache_removed: usize,
}

/// 增量刷新差异报告：ID 均为不透明散列，可安全用于诊断和监听通知；
/// `cache_removed` 记录本轮失效清理删除的图标缓存文件数。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshReport {
    pub added: Vec<AppId>,
    pub removed: Vec<AppId>,
    pub updated: Vec<AppId>,
    pub unchanged: usize,
    pub skipped_candidates: usize,
    pub cache_removed: usize,
}

impl RefreshReport {
    /// 只有应用集合或条目内容变化才算业务更新；仅跳过计数或缓存清理变化
    /// 不触发界面重排，但仍会出现在显式 `refresh` 的完整报告中。
    pub fn changed(&self) -> bool {
        !self.added.is_empty() || !self.removed.is_empty() || !self.updated.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        !self.changed() && self.cache_removed == 0
    }
}

#[derive(Clone)]
struct CachedRoot {
    fingerprint: u64,
    scan: RootScan,
}

/// 应用索引核心适配器。所有方法同步执行阻塞 I/O，桌面应在后台线程或
/// `spawn_blocking` 中调用；内部不创建 Tokio 运行时，也不读取用户配置。
pub struct AppIndex {
    paths: StoragePaths,
    plan: DiscoveryPlan,
    entries: BTreeMap<String, AppEntry>,
    root_cache: Vec<Option<CachedRoot>>,
    dirty: bool,
}

impl AppIndex {
    /// 冷启动入口：优先恢复并校验快照，快照缺失则扫描明确来源后落盘；快照
    /// 损坏或版本不兼容时先保留原件再重建。返回的 `OpenReport` 区分恢复与重建，
    /// 调用方可据 `rebuilt` 决定是否立即在后台再次增量刷新。
    pub fn open(
        paths: StoragePaths,
        config: IndexConfig,
    ) -> Result<(Self, OpenReport), IndexError> {
        let plan = DiscoveryPlan::for_current(&config)?;
        let platform = plan.platform;
        let root_count = plan.roots.len();
        let mut index = Self {
            paths,
            plan,
            entries: BTreeMap::new(),
            root_cache: vec![None; root_count],
            dirty: false,
        };
        let expected_system_sources = index.plan.include_system_sources;
        match load_snapshot(&index.paths, platform)? {
            SnapshotLoad::Loaded {
                entries,
                include_system_sources,
            } => {
                // 只有快照记录的发现来源范围与当前计划一致才直接恢复；旧版快照缺少范围
                // 或当前显式开启了本机系统来源时按当前计划重建，避免旧试用空快照恢复后
                // 搜索不到任何应用；快照仍是可重建缓存，不保留为损坏备份。
                if include_system_sources != Some(expected_system_sources) {
                    let (entry_count, skipped_candidates, cache_removed) = index.rebuild()?;
                    return Ok((
                        index,
                        OpenReport {
                            restored_from_snapshot: false,
                            rebuilt: true,
                            corrupt_backup: None,
                            entry_count,
                            skipped_candidates,
                            cache_removed,
                        },
                    ));
                }
                let count = entries.len();
                index.entries = entries;
                Ok((
                    index,
                    OpenReport {
                        restored_from_snapshot: true,
                        rebuilt: false,
                        corrupt_backup: None,
                        entry_count: count,
                        skipped_candidates: 0,
                        cache_removed: 0,
                    },
                ))
            }
            SnapshotLoad::Missing => {
                let (entry_count, skipped_candidates, cache_removed) = index.rebuild()?;
                Ok((
                    index,
                    OpenReport {
                        restored_from_snapshot: false,
                        rebuilt: true,
                        corrupt_backup: None,
                        entry_count,
                        skipped_candidates,
                        cache_removed,
                    },
                ))
            }
            SnapshotLoad::Invalid => {
                let corrupt_backup = preserve_corrupt(&index.paths)?;
                let (entry_count, skipped_candidates, cache_removed) = index.rebuild()?;
                Ok((
                    index,
                    OpenReport {
                        restored_from_snapshot: false,
                        rebuilt: true,
                        corrupt_backup,
                        entry_count,
                        skipped_candidates,
                        cache_removed,
                    },
                ))
            }
        }
    }

    fn rebuild(&mut self) -> Result<(usize, usize, usize), IndexError> {
        let (entries, skipped) = self.discover_merged()?;
        let cache_removed = cleanup_icon_cache(&entries, &self.paths.icon_cache_dir());
        save_snapshot(
            &self.paths,
            self.plan.platform,
            self.plan.include_system_sources,
            &entries,
        )?;
        self.entries = entries;
        self.dirty = false;
        Ok((self.entries.len(), skipped, cache_removed))
    }

    /// 合并所有来源根与虚拟来源，并按稳定 ID 去重；未变化的文件根复用本进程
    /// 缓存的解析结果，只重新读取发生变化的根，随后每次校验目标是否仍存在。
    fn discover_merged(&mut self) -> Result<(BTreeMap<String, AppEntry>, usize), IndexError> {
        let mut scans = Vec::with_capacity(self.plan.roots.len());
        for root_index in 0..self.plan.roots.len() {
            let root = self.plan.roots[root_index].clone();
            let fingerprint = fingerprint_root(&root);
            let scan = match &self.root_cache[root_index] {
                Some(cached) if cached.fingerprint == fingerprint => cached.scan.clone(),
                _ => {
                    let scan = scan_root(&root, &self.plan);
                    self.root_cache[root_index] = Some(CachedRoot {
                        fingerprint,
                        scan: scan.clone(),
                    });
                    scan
                }
            };
            scans.push(scan);
        }
        let (mut candidates, mut skipped) = assemble_scan_candidates(&self.plan.roots, &scans);
        let (virtual_items, virtual_skipped) = virtual_candidates(&self.plan);
        skipped += virtual_skipped;
        for candidate in virtual_items {
            if target_alive(&candidate.launch) {
                candidates.push(candidate);
            } else {
                skipped += 1;
            }
        }
        let (entries, merge_skipped) = merge_candidates(self.plan.platform, candidates);
        skipped += merge_skipped;
        Ok((entries, skipped))
    }

    /// 显式增量刷新：复用未变化来源根，重算差异，有变化时原子保存快照并
    /// 清理失效图标缓存；即使条目未变化也会执行一次缓存清理并返回完整报告。
    pub fn refresh(&mut self) -> Result<RefreshReport, IndexError> {
        let (entries, skipped) = self.discover_merged()?;
        let report = self.apply_entries(entries, skipped, true)?;
        Ok(report.unwrap_or_default())
    }

    /// 轻量刷新供后台监听轮询：没有条目变化且没有待重试保存时不写磁盘、
    /// 不清理缓存并返回 `None`，避免空闲时反复写用户数据目录。
    pub fn refresh_if_changed(&mut self) -> Result<Option<RefreshReport>, IndexError> {
        let (entries, skipped) = self.discover_merged()?;
        self.apply_entries(entries, skipped, false)
    }

    fn apply_entries(
        &mut self,
        new_entries: BTreeMap<String, AppEntry>,
        skipped_candidates: usize,
        force_cleanup: bool,
    ) -> Result<Option<RefreshReport>, IndexError> {
        let old_entries = std::mem::replace(&mut self.entries, new_entries);
        let mut report = RefreshReport {
            skipped_candidates,
            ..RefreshReport::default()
        };
        for (id, entry) in &self.entries {
            match old_entries.get(id) {
                None => report.added.push(entry.id.clone()),
                Some(previous) if previous != entry => report.updated.push(entry.id.clone()),
                Some(_) => report.unchanged += 1,
            }
        }
        for (id, entry) in &old_entries {
            if !self.entries.contains_key(id) {
                report.removed.push(entry.id.clone());
            }
        }
        if report.changed() {
            self.dirty = true;
        }
        if self.dirty {
            save_snapshot(
                &self.paths,
                self.plan.platform,
                self.plan.include_system_sources,
                &self.entries,
            )?;
            self.dirty = false;
        }
        if force_cleanup || report.changed() {
            report.cache_removed = cleanup_icon_cache(&self.entries, &self.paths.icon_cache_dir());
        }
        if force_cleanup || report.changed() {
            Ok(Some(report))
        } else {
            Ok(None)
        }
    }

    /// 启动显式来源目录的轮询监听；默认周期见 `WatchConfig`，变更事件通过
    /// 通道回传。监听器不跟踪全系统，只按索引计划中的来源目录计算指纹。
    pub fn watch(
        index: &Arc<Mutex<AppIndex>>,
        config: WatchConfig,
    ) -> Result<(IndexWatcher, std::sync::mpsc::Receiver<WatchEvent>), IndexError> {
        IndexWatcher::start(Arc::clone(index), config)
    }

    pub fn platform(&self) -> IndexPlatform {
        self.plan.platform
    }

    pub fn paths(&self) -> &StoragePaths {
        &self.paths
    }

    pub fn snapshot_path(&self) -> PathBuf {
        crate::model::snapshot_file_path(&self.paths)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 按稳定 ID 查询应用记录，供宿主执行前确认目标仍存在。
    pub fn get(&self, app_id: &AppId) -> Option<&AppEntry> {
        self.entries.get(app_id.as_str())
    }

    /// 以字符串查询稳定 ID，便于 IPC/诊断传入不透明 ID 时避免先构造新类型。
    pub fn get_by_id(&self, app_id: &str) -> Option<&AppEntry> {
        self.entries.get(app_id)
    }

    /// 遍历所有应用记录，按稳定 ID 升序输出；搜索层据此建立本地内存索引。
    pub fn entries(&self) -> impl Iterator<Item = &AppEntry> + '_ {
        self.entries.values()
    }

    /// 按应用稳定 ID 启动；返回进程创建回执，不等待应用退出，未知 ID 或
    /// 已失效目标给出明确错误类别，不把目标路径写入错误文本。
    pub fn launch(&self, app_id: &AppId) -> Result<LaunchOutcome, IndexError> {
        self.launch_with_arguments(app_id, &[])
    }

    /// 追加宿主提供的结构化参数后启动应用；参数按 argv 传递、与索引记录
    /// 合并后仍须满足契约上限，绝不拼接到 Shell 命令字符串。
    pub fn launch_with_arguments(
        &self,
        app_id: &AppId,
        extra_args: &[String],
    ) -> Result<LaunchOutcome, IndexError> {
        let entry = self.get(app_id).ok_or_else(|| {
            IndexError::new(
                IndexErrorKind::InvalidInput,
                "launch-app",
                "未知的应用 ID，可能应用已被移除，请重新扫描应用索引",
            )
        })?;
        launch_entry(entry, extra_args)
    }

    /// 在系统文件管理器中定位应用；Store 应用无本地路径时返回可呈现的
    /// `RevealUnsupported`，不尝试伪造路径或启动用户应用。
    pub fn reveal(&self, app_id: &AppId) -> Result<LaunchOutcome, IndexError> {
        let entry = self.get(app_id).ok_or_else(|| {
            IndexError::new(
                IndexErrorKind::InvalidInput,
                "reveal-app",
                "未知的应用 ID，可能应用已被移除，请重新扫描应用索引",
            )
        })?;
        reveal_entry(entry)
    }

    /// 按需加载并缓存图标：首次从程序/图标文件派生或复制到 `icon_cache_dir`，
    /// 之后命中缓存直接返回；条目没有可用图标时返回 `None`，不影响应用启动。
    pub fn load_icon(&self, app_id: &AppId) -> Result<Option<AppIcon>, IndexError> {
        let Some(entry) = self.get(app_id) else {
            return Ok(None);
        };
        let Some(source) = &entry.icon else {
            return Ok(None);
        };
        load_icon_for(app_id, source, &self.paths.icon_cache_dir())
    }

    /// 立即清理未被当前条目引用的图标缓存文件，返回删除数量；供退出前或
    /// 设置页“清理缓存”调用，不删除任何用户数据或快照。
    pub fn prune_icon_cache(&self) -> usize {
        cleanup_icon_cache(&self.entries, &self.paths.icon_cache_dir())
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;
    use crate::model::{ApplicationSource, validate_launch_arguments};
    use crate::test_support::{TestEnv, write_native_entry};
    use crate::watch::WatchEvent;
    use std::time::{Duration, Instant};

    fn custom_setup(label: &str) -> (TestEnv, PathBuf, PathBuf, IndexConfig) {
        let env = TestEnv::new(label);
        let custom = env.root().join("custom");
        std::fs::create_dir_all(&custom).expect("创建自定义来源目录");
        let target = env.root().join("tool.exe");
        std::fs::write(&target, b"placeholder target").expect("写目标占位");
        let config = IndexConfig::only_directories([custom.clone()]);
        (env, custom, target, config)
    }

    fn wait_event(
        receiver: &std::sync::mpsc::Receiver<WatchEvent>,
        mut predicate: impl FnMut(&RefreshReport) -> bool,
    ) -> RefreshReport {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .expect("等待监听事件超时");
            match receiver.recv_timeout(remaining).expect("应收到监听事件") {
                WatchEvent::Updated(report) => {
                    if predicate(&report) {
                        return report;
                    }
                }
                WatchEvent::Failed(error) => panic!("监听返回错误：{error}"),
            }
        }
    }

    /// 首次冷启动扫描明确来源并落盘快照；再次打开先恢复快照而不立即重扫，
    /// 显式增量刷新才删除已消失入口并更新快照。
    #[test]
    fn cold_start_restores_snapshot_then_refresh_removes_stale_entries() {
        let (env, custom, target, config) = custom_setup("p07-cold-start");
        let entry_path = write_native_entry(&custom, "Tool One", &target, &[]);
        let (mut index, report) = AppIndex::open(env.paths(), config.clone()).expect("首次打开");
        assert!(report.rebuilt && !report.restored_from_snapshot);
        assert_eq!(report.entry_count, 1);
        assert_eq!(report.skipped_candidates, 0);
        assert!(report.corrupt_backup.is_none());
        assert!(index.snapshot_path().is_file());
        assert!(
            !env.paths().icon_cache_dir().exists(),
            "扫描阶段不得读取或创建图标缓存"
        );
        let entry = index.entries().next().expect("应有应用条目").clone();
        assert_eq!(entry.title(), "Tool One");
        assert_eq!(entry.source(), ApplicationSource::UserDirectory);
        assert_eq!(entry.target_path(), Some(target.as_path()));
        runba_contracts::validate_action(&entry.launch_action()).expect("动作合法");
        assert!(index.get(entry.id()).is_some());
        assert!(index.get_by_id(entry.id().as_str()).is_some());
        assert_eq!(index.platform(), IndexPlatform::current());

        std::fs::remove_file(&entry_path).expect("移除入口文件");
        let (mut second, second_report) =
            AppIndex::open(env.paths(), config.clone()).expect("恢复打开");
        assert!(second_report.restored_from_snapshot && !second_report.rebuilt);
        assert_eq!(second_report.entry_count, 1);
        assert_eq!(second.len(), 1, "冷启动先恢复快照，不等同于立即重扫");
        let refresh = second.refresh().expect("增量刷新");
        assert_eq!(refresh.removed, vec![entry.id().clone()]);
        assert!(second.is_empty());
        let (_, third_report) = AppIndex::open(env.paths(), config).expect("删除后再次打开");
        assert!(third_report.restored_from_snapshot);
        assert_eq!(third_report.entry_count, 0);
        let _ = index.refresh().expect("显式刷新空索引");
    }

    /// 旧版空快照（缺少发现来源范围字段）与来源范围不一致的快照必须按当前计划
    /// 重建并写回新范围，不误标为损坏、也不让旧试用空索引在升级后继续空结果。
    #[test]
    fn legacy_or_scope_mismatched_snapshot_rebuilds_without_corrupt_backup() {
        use sha2::{Digest, Sha256};

        let (env, custom, target, config) = custom_setup("p07-snapshot-scope");
        write_native_entry(&custom, "Scope Tool", &target, &[]);
        let (index, first) = AppIndex::open(env.paths(), config.clone()).expect("首次打开");
        assert!(first.rebuilt);
        let snapshot_path = index.snapshot_path();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&snapshot_path).expect("读快照"))
                .expect("解析快照");
        assert_eq!(
            saved["payload"]["include_system_sources"],
            serde_json::json!(false),
            "新快照必须记录实际发现来源范围"
        );

        // 构造旧版预览生成的空快照：payload 只含 platform/entries，校验和按旧序列化计算。
        let legacy_payload = format!(
            r#"{{"platform":"{}","entries":[]}}"#,
            IndexPlatform::current().as_str()
        );
        let digest = Sha256::digest(legacy_payload.as_bytes());
        let mut checksum = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut checksum, "{byte:02x}");
        }
        let legacy = serde_json::json!({
            "format": crate::model::SNAPSHOT_FORMAT,
            "version": crate::model::SNAPSHOT_VERSION,
            "checksum": checksum,
            "payload": serde_json::from_str::<serde_json::Value>(&legacy_payload)
                .expect("解析旧 payload"),
        });
        std::fs::write(
            &snapshot_path,
            serde_json::to_vec(&legacy).expect("序列化旧快照"),
        )
        .expect("写旧空快照");

        let (rebuilt, report) =
            AppIndex::open(env.paths(), config.clone()).expect("旧快照按当前计划重建");
        assert!(report.rebuilt && !report.restored_from_snapshot);
        assert!(report.corrupt_backup.is_none());
        assert_eq!(report.entry_count, 1);
        assert!(!crate::model::corrupt_backup_path(&env.paths()).exists());
        let saved_after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&snapshot_path).expect("读新快照"))
                .expect("解析新快照");
        assert_eq!(
            saved_after["payload"]["include_system_sources"],
            serde_json::json!(false)
        );
        let (_, restored) = AppIndex::open(env.paths(), config.clone()).expect("重建后恢复");
        assert!(restored.restored_from_snapshot && !restored.rebuilt);
        assert_eq!(restored.entry_count, 1);

        // 范围不一致（例如从仅自定义目录切到显式系统来源）同样触发重建，保留目标条目。
        let mut entries = BTreeMap::new();
        for entry in rebuilt.entries() {
            entries.insert(entry.id().as_str().to_owned(), entry.clone());
        }
        save_snapshot(&env.paths(), IndexPlatform::current(), true, &entries)
            .expect("写入另一来源范围快照");
        let (_, mismatch) = AppIndex::open(env.paths(), config).expect("范围不匹配重建");
        assert!(mismatch.rebuilt && !mismatch.restored_from_snapshot);
        assert!(mismatch.corrupt_backup.is_none());
        assert_eq!(mismatch.entry_count, 1);
    }

    /// 快照损坏、校验和被篡改或版本过新时都保留原件到 `.corrupt` 再按当前
    /// 来源重建；成功重建后新快照可被下一次冷启动正常恢复。
    #[test]
    fn corrupt_or_newer_snapshot_is_preserved_and_rebuilt() {
        let (env, custom, target, config) = custom_setup("p07-corrupt-snapshot");
        let _entry_path = write_native_entry(&custom, "Recoverable", &target, &[]);
        let (_, first_report) = AppIndex::open(env.paths(), config.clone()).expect("首次打开");
        assert!(first_report.rebuilt);
        let snapshot_path = crate::model::snapshot_file_path(&env.paths());
        let backup_path = crate::model::corrupt_backup_path(&env.paths());
        let valid_snapshot = std::fs::read(&snapshot_path).expect("读取有效快照");

        std::fs::write(&snapshot_path, b"{not valid json").expect("写入损坏快照");
        let (rebuilt, report) = AppIndex::open(env.paths(), config.clone()).expect("损坏重建");
        assert!(report.rebuilt && !report.restored_from_snapshot);
        assert_eq!(
            report.corrupt_backup.as_deref(),
            Some(backup_path.as_path())
        );
        assert_eq!(
            std::fs::read(&backup_path).expect("读取损坏备份"),
            b"{not valid json"
        );
        assert_eq!(rebuilt.len(), 1);
        assert_eq!(
            std::fs::read(&snapshot_path).expect("重建快照"),
            valid_snapshot,
            "相同来源重建出的快照应保持确定一致"
        );
        let (_, restored) = AppIndex::open(env.paths(), config.clone()).expect("重建后可恢复");
        assert!(restored.restored_from_snapshot && restored.corrupt_backup.is_none());

        let mut tampered: serde_json::Value =
            serde_json::from_slice(&valid_snapshot).expect("解析快照 JSON");
        tampered["payload"]["entries"][0]["title"] = serde_json::json!("Tampered");
        let tampered_bytes = serde_json::to_vec(&tampered).expect("序列化篡改快照");
        std::fs::write(&snapshot_path, &tampered_bytes).expect("写篡改快照");
        let (_, report) = AppIndex::open(env.paths(), config.clone()).expect("篡改重建");
        assert!(report.rebuilt);
        assert_eq!(
            std::fs::read(&backup_path).expect("备份篡改原件"),
            tampered_bytes
        );
        assert_eq!(
            AppIndex::open(env.paths(), config.clone())
                .expect("恢复打开")
                .0
                .entries()
                .next()
                .expect("条目存在")
                .title(),
            "Recoverable"
        );

        let mut newer: serde_json::Value =
            serde_json::from_slice(&valid_snapshot).expect("解析快照 JSON");
        newer["version"] = serde_json::json!(99);
        let newer_bytes = serde_json::to_vec(&newer).expect("序列化新版本");
        std::fs::write(&snapshot_path, &newer_bytes).expect("写新版本快照");
        let (_, report) = AppIndex::open(env.paths(), config.clone()).expect("新版本重建");
        assert!(report.rebuilt);
        assert_eq!(
            std::fs::read(&backup_path).expect("保留新版本原件"),
            newer_bytes
        );
        let (_, restored) =
            AppIndex::open(env.paths(), config.clone()).expect("新版本重建后可恢复");
        assert!(restored.restored_from_snapshot);
        assert_eq!(restored.entry_count, 1);

        let mut swapped_platform: serde_json::Value =
            serde_json::from_slice(&valid_snapshot).expect("解析快照 JSON");
        let other = if IndexPlatform::current() == IndexPlatform::Windows {
            "linux"
        } else {
            "windows"
        };
        swapped_platform["payload"]["platform"] = serde_json::json!(other);
        // 仅修改平台而不重算校验和，同样按损坏处理并重建。
        std::fs::write(
            &snapshot_path,
            serde_json::to_vec(&swapped_platform).expect("序列化平台篡改"),
        )
        .expect("写平台篡改快照");
        let (_, report) = AppIndex::open(env.paths(), config).expect("平台篡改重建");
        assert!(report.rebuilt);
    }

    /// 增量刷新区分新增、标题更新、移除与目标失效；仅目标可执行文件被卸载
    /// 而快捷方式残留时也必须清理入口，未变化时 `refresh_if_changed` 返回 `None`。
    #[test]
    fn refresh_reports_added_updated_removed_and_target_invalidation() {
        let (env, custom, target, config) = custom_setup("p07-refresh-diff");
        let first_path = write_native_entry(&custom, "First", &target, &[]);
        let (mut index, _) = AppIndex::open(env.paths(), config).expect("打开索引");
        assert_eq!(index.len(), 1);
        assert!(index.refresh_if_changed().expect("无变化刷新").is_none());
        assert_eq!(index.refresh().expect("显式刷新").cache_removed, 0);

        // 同名目标改快捷方式显示名：ID 不变，报告 updated 而不是删除后新增。
        std::fs::remove_file(&first_path).expect("移除旧名称入口");
        write_native_entry(&custom, "First Renamed", &target, &[]);
        let renamed = index
            .refresh_if_changed()
            .expect("标题刷新")
            .expect("应检测到更新");
        assert!(
            renamed.updated.len() == 1 && renamed.added.is_empty() && renamed.removed.is_empty()
        );
        assert_eq!(renamed.unchanged, 0);
        let first_id = renamed.updated[0].clone();
        assert_eq!(
            index.get(&first_id).expect("条目仍在").title(),
            "First Renamed"
        );
        assert!(index.refresh_if_changed().expect("稳定刷新").is_none());

        let second_target = env.root().join("tool2.exe");
        std::fs::write(&second_target, b"placeholder 2").expect("写第二目标");
        let second_path =
            write_native_entry(&custom, "Second", &second_target, &["--profile", "two"]);
        let added = index
            .refresh_if_changed()
            .expect("新增刷新")
            .expect("新增事件");
        assert_eq!(added.added.len(), 1);
        assert_eq!(added.removed.len(), 0);
        let second_id = added.added[0].clone();
        assert_ne!(first_id, second_id);
        assert_eq!(index.len(), 2);
        assert_eq!(
            index.get(&second_id).expect("第二入口存在").arguments(),
            &["--profile".to_owned(), "two".to_owned()]
        );

        std::fs::remove_file(&second_path).expect("移除第二入口");
        let removed = index
            .refresh_if_changed()
            .expect("移除刷新")
            .expect("移除事件");
        assert_eq!(removed.removed, vec![second_id.clone()]);
        assert_eq!(index.len(), 1);

        // 只删除真实目标文件，快捷方式仍在：缓存扫描结果中目标已失效，必须清理入口。
        std::fs::remove_file(&target).expect("移除真实目标");
        let invalidated = index
            .refresh_if_changed()
            .expect("失效刷新")
            .expect("失效事件");
        assert_eq!(invalidated.removed, vec![first_id.clone()]);
        assert!(index.is_empty());
    }

    /// 轮询监听线程在来源目录新增/删除入口时送出差异事件，停止后立即退出；
    /// 监听只覆盖显式自定义目录，不触碰真实系统来源。
    #[test]
    fn watcher_reports_changes_and_stops_cleanly() {
        let (env, custom, target, config) = custom_setup("p07-watcher");
        let (index, _) = AppIndex::open(env.paths(), config).expect("打开索引");
        let index = Arc::new(Mutex::new(index));
        let (mut watcher, receiver) =
            AppIndex::watch(&index, WatchConfig::new(Duration::from_millis(30))).expect("启动监听");

        let entry_path = write_native_entry(&custom, "Watched", &target, &[]);
        let added = wait_event(&receiver, |report| report.added.len() == 1);
        assert_eq!(added.removed.len(), 0);
        assert_eq!(index_lock(&index).len(), 1);

        std::fs::remove_file(&entry_path).expect("移除被监听入口");
        let removed = wait_event(&receiver, |report| report.removed.len() == 1);
        assert_eq!(removed.added.len(), 0);
        assert_eq!(index_lock(&index).len(), 0);

        let started = Instant::now();
        watcher.stop();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "停止监听应有界且及时"
        );
        assert!(AppIndex::watch(&index, WatchConfig::new(Duration::ZERO)).is_err());
    }

    fn index_lock(index: &Arc<Mutex<AppIndex>>) -> std::sync::MutexGuard<'_, AppIndex> {
        index.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// 目标进程只启动隔离测试自身（`--list`），验证公开启动回执、附加参数
    /// 校验与未知 ID 错误；不启动任何用户应用。
    #[test]
    fn launches_isolated_test_process_and_rejects_bad_arguments() {
        let env = TestEnv::new("p07-launch-isolated");
        let custom = env.root().join("custom");
        std::fs::create_dir_all(&custom).expect("创建来源目录");
        let current_exe = std::env::current_exe().expect("获取测试进程路径");
        write_native_entry(&custom, "Probe", &current_exe, &["--list"]);
        let (index, _) = AppIndex::open(env.paths(), IndexConfig::only_directories([custom]))
            .expect("发现测试入口");
        let entry = index.entries().next().expect("测试入口存在");
        assert_eq!(entry.arguments(), &["--list".to_owned()]);
        let id = entry.id().clone();
        let outcome = index.launch(&id).expect("启动隔离测试进程");
        assert_eq!(outcome.app_id(), &id);
        assert!(outcome.pid() > 0);

        let invalid = index
            .launch_with_arguments(&id, &["bad\narg".to_owned()])
            .expect_err("控制字符参数应被拒绝");
        assert_eq!(invalid.kind(), IndexErrorKind::InvalidInput);
        let too_many = vec!["x".to_owned(); 16];
        let err = index
            .launch_with_arguments(&id, &too_many)
            .expect_err("合并参数超过 16 项应拒绝");
        assert_eq!(err.kind(), IndexErrorKind::InvalidInput);
        let unknown =
            AppId("w:0000000000000000000000000000000000000000000000000000000000000000".to_owned());
        assert_eq!(
            index.launch(&unknown).expect_err("未知 ID").kind(),
            IndexErrorKind::InvalidInput
        );
        assert!(
            index
                .load_icon(&unknown)
                .expect("未知 ID 图标查询")
                .is_none()
        );
        assert_eq!(
            index.reveal(&unknown).expect_err("未知 ID 定位").kind(),
            IndexErrorKind::InvalidInput
        );
        assert!(validate_launch_arguments(entry.arguments()));
    }

    /// 启动前目标被移除时必须返回 `TargetUnavailable`，不尝试启动也不在
    /// 错误文本中带出程序路径或应用名称。
    #[test]
    fn launch_reports_missing_target_without_leaking_paths() {
        let (env, custom, target, config) = custom_setup("p07-launch-missing");
        write_native_entry(&custom, "Vanishing", &target, &[]);
        let (index, _) = AppIndex::open(env.paths(), config).expect("打开索引");
        let id = index.entries().next().expect("条目存在").id().clone();
        std::fs::remove_file(&target).expect("移除目标");
        let error = index.launch(&id).expect_err("目标不存在应失败");
        assert_eq!(error.kind(), IndexErrorKind::TargetUnavailable);
        let text = error.to_string();
        assert!(!text.contains("Vanishing"));
        assert!(!text.contains(&target.to_string_lossy().to_string()));
        let host = error.to_host_error();
        assert_eq!(host.component(), "app-index");
    }

    /// 无效自定义目录在打开阶段直接返回 `InvalidInput`，不写快照、不创建
    /// 索引目录；错误说明不包含原始相对路径。
    #[test]
    fn invalid_custom_directory_is_rejected_without_side_effects() {
        let env = TestEnv::new("p07-invalid-config");
        let config = IndexConfig::only_directories([PathBuf::from("relative/secret-name")]);
        let error = match AppIndex::open(env.paths(), config) {
            Ok(_) => panic!("相对自定义目录应被拒绝"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), IndexErrorKind::InvalidInput);
        assert!(!error.to_string().contains("secret-name"));
        assert!(!crate::model::snapshot_file_path(&env.paths()).exists());
    }

    /// 快捷方式指向的图标在首次请求时才派生缓存；入口删除后刷新必须移除
    /// 对应缓存文件，且不影响同目录无关文件。
    #[cfg(windows)]
    #[test]
    fn refresh_cleans_unreferenced_icon_cache_after_entry_removal() {
        use crate::test_support::{LnkSpec, build_lnk};
        let (env, custom, target, config) = custom_setup("p07-refresh-icons");
        let icon_png = crate::icon::encode_png_rgba(1, 1, &[1, 2, 3, 255]).expect("PNG");
        let icon_path = env.root().join("icon.png");
        std::fs::write(&icon_path, icon_png).expect("写图标文件");
        let icon_location = icon_path.to_string_lossy().into_owned();
        let lnk = build_lnk(&LnkSpec {
            target: &target.to_string_lossy(),
            args: None,
            working_dir: None,
            icon_location: Some(&icon_location),
            icon_index: 0,
        });
        let lnk_path = custom.join("Icon Tool.lnk");
        std::fs::write(&lnk_path, lnk).expect("写快捷方式");
        let (mut index, _) = AppIndex::open(env.paths(), config).expect("打开索引");
        let id = index.entries().next().expect("条目存在").id().clone();
        assert!(!env.paths().icon_cache_dir().exists());
        let icon = index.load_icon(&id).expect("加载图标").expect("图标存在");
        let cache_path = icon.path().to_path_buf();
        assert!(cache_path.is_file());
        std::fs::write(env.paths().icon_cache_dir().join("unrelated.txt"), b"x")
            .expect("写无关文件");
        std::fs::remove_file(&lnk_path).expect("删除入口");
        let report = index.refresh().expect("刷新清理");
        assert_eq!(report.removed, vec![id]);
        assert_eq!(report.cache_removed, 1);
        assert!(!cache_path.exists());
        assert!(env.paths().icon_cache_dir().join("unrelated.txt").is_file());
        assert_eq!(index.prune_icon_cache(), 0);
    }

    /// 真实 Windows 来源只读探测：读取开始菜单、桌面、App Paths、Store 与
    /// 隔离临时自定义目录，只输出各类数量与不透明 ID 统计，不打印任何应用
    /// 名称、快捷方式文件名或路径；不保存到真实用户索引，不启动用户应用。
    #[cfg(windows)]
    #[test]
    #[ignore = "只读探测真实 Windows 应用来源；使用 --ignored --nocapture 手动复验"]
    fn windows_real_sources_read_only_probe() {
        let env = TestEnv::new("p07-real-discovery");
        let custom = env.root().join("custom");
        std::fs::create_dir_all(&custom).expect("创建自定义目录");
        let probe_target = env.root().join("probe-target.exe");
        std::fs::write(&probe_target, b"placeholder").expect("写探测目标");
        write_native_entry(&custom, "Runba Probe Entry", &probe_target, &["--probe"]);
        let config = IndexConfig::default().with_custom_directory(custom);
        let (mut index, report) = AppIndex::open(env.paths(), config).expect("真实来源只读打开");
        assert!(report.rebuilt);
        let mut start_menu = 0usize;
        let mut desktop = 0usize;
        let mut app_paths = 0usize;
        let mut store = 0usize;
        let mut custom_count = 0usize;
        let mut user_directory = 0usize;
        let mut ids = std::collections::HashSet::new();
        for entry in index.entries() {
            assert!(
                ids.insert(entry.id().as_str().to_owned()),
                "真实发现 ID 必须唯一"
            );
            assert!(crate::model::is_valid_app_id(entry.id().as_str()));
            assert!(!entry.title().is_empty());
            runba_contracts::validate_action(&entry.launch_action()).expect("真实条目动作合法");
            match entry.source() {
                ApplicationSource::StartMenu => start_menu += 1,
                ApplicationSource::Desktop => desktop += 1,
                ApplicationSource::AppPaths => app_paths += 1,
                ApplicationSource::Store => store += 1,
                ApplicationSource::UserDirectory => {
                    if entry.target_path() == Some(probe_target.as_path()) {
                        custom_count += 1;
                    }
                    user_directory += 1;
                }
                other => panic!("Windows 计划不应出现来源：{other:?}"),
            }
        }
        assert!(start_menu > 0, "真实开始菜单应发现应用");
        assert!(app_paths > 0, "真实 App Paths 应发现应用");
        assert_eq!(custom_count, 1, "自定义目录入口应被发现且保持可区分");
        let changed = index.refresh_if_changed().expect("真实来源增量刷新");
        assert!(changed.is_none(), "真实来源刚扫描后不应立即产生差异");
        println!(
            "real-discovery counts: start_menu={start_menu} desktop={desktop} app_paths={app_paths} store={store} user_directory={user_directory} total={} skipped={} ids={}",
            index.len(),
            report.skipped_candidates,
            ids.len()
        );
        // 在隔离临时存储内验证损坏重建不会影响真实来源，也不写真实目录。
        let snapshot = crate::model::snapshot_file_path(&env.paths());
        std::fs::write(&snapshot, b"corrupt real probe snapshot").expect("写隔离损坏快照");
        let (rebuilt, report) =
            AppIndex::open(env.paths(), IndexConfig::default()).expect("真实来源重建");
        assert!(report.rebuilt);
        assert!(report.corrupt_backup.is_some());
        assert!(
            rebuilt
                .entries()
                .filter(|entry| entry.source() == ApplicationSource::StartMenu)
                .count()
                > 0
        );
        println!(
            "real-discovery rebuilt total={} skipped={}",
            rebuilt.len(),
            report.skipped_candidates
        );
    }
}
