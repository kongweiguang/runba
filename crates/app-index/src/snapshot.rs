// @author kongweiguang

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use runba_infrastructure::StoragePaths;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{IndexError, IndexErrorKind};
use crate::model::{
    AppEntry, IndexPlatform, SNAPSHOT_FILE_NAME, SNAPSHOT_FORMAT, SNAPSHOT_VERSION,
    corrupt_backup_path, snapshot_file_path,
};

const MAX_SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SNAPSHOT_ENTRIES: usize = 50_000;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 快照加载结果：缺失与损坏分开，调用方据此区分首次扫描和保留原件后的
/// 损坏重建；真实 I/O 权限错误单独向上返回，不伪装成损坏。
pub(crate) enum SnapshotLoad {
    Missing,
    Loaded {
        entries: BTreeMap<String, AppEntry>,
        /// 新版快照记录生成时的发现来源范围；旧版快照缺失该字段时为 None，
        /// 由调用方视为来源计划未知并按当前计划安全重建（不标为损坏备份）。
        include_system_sources: Option<bool>,
    },
    Invalid,
}

#[derive(Serialize)]
struct SnapshotPayloadRef<'a> {
    platform: IndexPlatform,
    entries: Vec<&'a AppEntry>,
    /// 旧版快照没有此字段；缺省省略时序列化字节与旧版完全一致，保持旧校验和可读。
    #[serde(skip_serializing_if = "Option::is_none")]
    include_system_sources: Option<bool>,
}

#[derive(Deserialize)]
struct SnapshotPayload {
    platform: IndexPlatform,
    #[serde(default)]
    entries: Vec<AppEntry>,
    #[serde(default)]
    include_system_sources: Option<bool>,
}

#[derive(Serialize)]
struct SnapshotEnvelopeRef<'a> {
    format: &'static str,
    version: u32,
    checksum: String,
    payload: SnapshotPayloadRef<'a>,
}

fn checksum_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// 读取并校验冷启动快照：格式、版本、校验和、平台、ID 重算与每条记录
/// 语义全部通过才返回可用索引，任何不一致都交给调用方保留原件并重建。
pub(crate) fn load_snapshot(
    paths: &StoragePaths,
    platform: IndexPlatform,
) -> Result<SnapshotLoad, IndexError> {
    let path = snapshot_file_path(paths);
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SnapshotLoad::Missing);
        }
        Err(error) => return Err(IndexError::from_io("read-snapshot", &error)),
    };
    if metadata.is_dir() || metadata.len() > MAX_SNAPSHOT_BYTES {
        return Ok(SnapshotLoad::Invalid);
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SnapshotLoad::Missing);
        }
        Err(error) => return Err(IndexError::from_io("read-snapshot", &error)),
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(SnapshotLoad::Invalid);
    };
    if value.get("format").and_then(|item| item.as_str()) != Some(SNAPSHOT_FORMAT)
        || value.get("version").and_then(|item| item.as_u64()) != Some(u64::from(SNAPSHOT_VERSION))
    {
        return Ok(SnapshotLoad::Invalid);
    }
    let Some(checksum) = value.get("checksum").and_then(|item| item.as_str()) else {
        return Ok(SnapshotLoad::Invalid);
    };
    let Some(payload_value) = value.get("payload").cloned() else {
        return Ok(SnapshotLoad::Invalid);
    };
    let Ok(payload) = serde_json::from_value::<SnapshotPayload>(payload_value) else {
        return Ok(SnapshotLoad::Invalid);
    };
    let Ok(payload_bytes) = serde_json::to_vec(&SnapshotPayloadRef {
        platform: payload.platform,
        entries: payload.entries.iter().collect(),
        include_system_sources: payload.include_system_sources,
    }) else {
        return Ok(SnapshotLoad::Invalid);
    };
    if checksum_hex(&payload_bytes) != checksum {
        return Ok(SnapshotLoad::Invalid);
    }
    if payload.platform != platform || payload.entries.len() > MAX_SNAPSHOT_ENTRIES {
        return Ok(SnapshotLoad::Invalid);
    }
    let include_system_sources = payload.include_system_sources;
    let mut entries: BTreeMap<String, AppEntry> = BTreeMap::new();
    for entry in payload.entries {
        // 系统设置入口仅在本机系统发现启用时生成；关闭系统发现后即使收到
        // 校验和正确的快照也不得恢复，防止持久化数据绕过来源开关。
        if entry.is_windows_settings() && include_system_sources != Some(true) {
            return Ok(SnapshotLoad::Invalid);
        }
        if !entry.validate(platform) || entries.contains_key(entry.id.as_str()) {
            return Ok(SnapshotLoad::Invalid);
        }
        entries.insert(entry.id.as_str().to_owned(), entry);
    }
    Ok(SnapshotLoad::Loaded {
        entries,
        include_system_sources,
    })
}

/// 原子写入快照：临时文件与正式文件同目录，写完同步后重命名覆盖；失败时
/// 清理临时文件并保留旧快照，避免半截 JSON 让下次冷启动进入损坏重建。
pub(crate) fn save_snapshot(
    paths: &StoragePaths,
    platform: IndexPlatform,
    include_system_sources: bool,
    entries: &BTreeMap<String, AppEntry>,
) -> Result<(), IndexError> {
    let directory = paths.index_dir();
    fs::create_dir_all(&directory)
        .map_err(|error| IndexError::from_io("create-index-directory", &error))?;
    let payload = SnapshotPayloadRef {
        platform,
        entries: entries.values().collect(),
        include_system_sources: Some(include_system_sources),
    };
    let payload_bytes = serde_json::to_vec(&payload).map_err(|_| {
        IndexError::new(
            IndexErrorKind::Io,
            "serialize-snapshot",
            "无法序列化应用索引快照",
        )
    })?;
    let envelope = SnapshotEnvelopeRef {
        format: SNAPSHOT_FORMAT,
        version: SNAPSHOT_VERSION,
        checksum: checksum_hex(&payload_bytes),
        payload,
    };
    let bytes = serde_json::to_vec(&envelope).map_err(|_| {
        IndexError::new(
            IndexErrorKind::Io,
            "serialize-snapshot",
            "无法序列化应用索引快照",
        )
    })?;
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = directory.join(format!(
        "{SNAPSHOT_FILE_NAME}.tmp-{}-{counter}",
        std::process::id()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(IndexError::from_io("write-snapshot", &error));
    }
    if let Err(error) = fs::rename(&temp_path, snapshot_file_path(paths)) {
        let _ = fs::remove_file(&temp_path);
        return Err(IndexError::from_io("replace-snapshot", &error));
    }
    Ok(())
}

/// 损坏或版本不兼容的快照先原样改名保留再重建，绝不直接覆盖用户磁盘上
/// 可能用于排查的原件；旧备份被本次原件替换，避免无限堆积。
pub(crate) fn preserve_corrupt(paths: &StoragePaths) -> Result<Option<PathBuf>, IndexError> {
    let snapshot = snapshot_file_path(paths);
    if !snapshot.exists() {
        return Ok(None);
    }
    let backup = corrupt_backup_path(paths);
    if backup.exists() {
        let removal = if backup.is_dir() {
            fs::remove_dir_all(&backup)
        } else {
            fs::remove_file(&backup)
        };
        if let Err(error) = removal
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(IndexError::from_io("replace-corrupt-backup", &error));
        }
    }
    fs::rename(&snapshot, &backup)
        .map_err(|error| IndexError::from_io("preserve-corrupt-snapshot", &error))?;
    Ok(Some(backup))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ApplicationSource, Candidate, LaunchTarget, stable_id};
    use crate::test_support::TestEnv;
    use crate::windows_settings::WindowsSettingsPage;

    /// 构造一个合法的内置系统设置条目，供隔离快照读写测试。
    fn settings_entry(page: WindowsSettingsPage) -> AppEntry {
        Candidate {
            title: page.title().to_owned(),
            source: ApplicationSource::StartMenu,
            launch: LaunchTarget::WindowsSettings { page },
            arguments: Vec::new(),
            working_dir: None,
            icon: None,
        }
        .into_entry(IndexPlatform::Windows)
        .expect("白名单设置页条目")
    }

    /// 写入单条快照并回读；测试全部在隔离临时目录，不读取真实用户索引。
    fn write_single(env: &TestEnv, include_system: bool, entry: AppEntry) {
        let mut entries = BTreeMap::new();
        entries.insert(entry.id.as_str().to_owned(), entry);
        save_snapshot(
            &env.paths(),
            IndexPlatform::Windows,
            include_system,
            &entries,
        )
        .expect("写入隔离快照");
    }

    /// 合法系统设置快照仅在记录系统发现启用时可恢复；关闭系统来源时即使
    /// 校验和匹配也必须拒绝，防止把设置入口恢复到自定义/隔离索引。
    #[test]
    fn settings_snapshot_requires_system_sources_enabled() {
        let env = TestEnv::new("p07-settings-snapshot-scope");
        let entry = settings_entry(WindowsSettingsPage::NetworkWifi);
        write_single(&env, true, entry.clone());
        match load_snapshot(&env.paths(), IndexPlatform::Windows).expect("加载快照") {
            SnapshotLoad::Loaded {
                entries,
                include_system_sources,
            } => {
                assert_eq!(include_system_sources, Some(true));
                assert_eq!(entries.len(), 1);
                assert_eq!(entries.values().next().expect("条目").title(), "无线网络");
            }
            _ => panic!("合法系统设置快照应可恢复"),
        }

        write_single(&env, false, entry);
        assert!(matches!(
            load_snapshot(&env.paths(), IndexPlatform::Windows).expect("加载快照"),
            SnapshotLoad::Invalid
        ));
    }

    /// 非法系统设置快照必须在语义校验阶段被拒绝：参数注入、工作目录、
    /// 页面与稳定 ID 不匹配、未知启动类型或未知页面字符串都不得恢复。
    #[test]
    fn illegal_settings_snapshots_are_rejected() {
        let env = TestEnv::new("p07-settings-snapshot-illegal");

        // 参数注入：即使重算稳定 ID 且校验和正确，settings 目标仍禁止参数。
        let mut injected = settings_entry(WindowsSettingsPage::NetworkWifi);
        injected.arguments = vec!["--evil=1".to_owned()];
        injected.id = stable_id(
            IndexPlatform::Windows,
            &injected.launch,
            &injected.arguments,
        );
        write_single(&env, true, injected);
        assert!(matches!(
            load_snapshot(&env.paths(), IndexPlatform::Windows).expect("加载快照"),
            SnapshotLoad::Invalid
        ));

        // 工作目录注入：设置页不允许附带工作目录。
        let mut bad_dir = settings_entry(WindowsSettingsPage::NetworkWifi);
        bad_dir.working_dir = Some(PathBuf::from(r"C:\\Windows"));
        write_single(&env, true, bad_dir);
        assert!(matches!(
            load_snapshot(&env.paths(), IndexPlatform::Windows).expect("加载快照"),
            SnapshotLoad::Invalid
        ));

        // 来源篡改：系统设置页只允许内置系统入口来源 StartMenu。
        let mut bad_source = settings_entry(WindowsSettingsPage::NetworkWifi);
        bad_source.source = ApplicationSource::Store;
        write_single(&env, true, bad_source);
        assert!(matches!(
            load_snapshot(&env.paths(), IndexPlatform::Windows).expect("加载快照"),
            SnapshotLoad::Invalid
        ));

        // 页面与稳定 ID 不匹配（用另一个页面 ID 冒充当前页面）。
        let mut swapped = settings_entry(WindowsSettingsPage::NetworkWifi);
        swapped.id = stable_id(
            IndexPlatform::Windows,
            &LaunchTarget::WindowsSettings {
                page: WindowsSettingsPage::NetworkEthernet,
            },
            &[],
        );
        write_single(&env, true, swapped);
        assert!(matches!(
            load_snapshot(&env.paths(), IndexPlatform::Windows).expect("加载快照"),
            SnapshotLoad::Invalid
        ));

        // 校验和正确的合法快照被改写为任意协议页面/未知启动类型时也必须拒绝。
        let valid = settings_entry(WindowsSettingsPage::NetworkWifi);
        write_single(&env, true, valid);
        let snapshot_path = snapshot_file_path(&env.paths());
        let original = fs::read_to_string(&snapshot_path).expect("读快照文本");
        for (from, to) in [
            ("\"network-wifi\"", "\"arbitrary-protocol\""),
            ("\"windows-settings\"", "\"windows-store\""),
        ] {
            let tampered = original.replace(from, to);
            assert_ne!(tampered, original);
            fs::write(&snapshot_path, tampered).expect("写篡改快照");
            assert!(matches!(
                load_snapshot(&env.paths(), IndexPlatform::Windows).expect("加载篡改快照"),
                SnapshotLoad::Invalid
            ));
        }
    }
}
