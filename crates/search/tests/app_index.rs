// @author kongweiguang

//! 消费 P07 `runba-app-index` 的集成验收：只使用隔离临时目录和测试快捷方式，
//! 不读取真实开始菜单/注册表/Store，不启动任何用户应用，也不写正式数据目录。

mod support;

use runba_app_index::{AppIndex, IndexConfig};
use runba_infrastructure::{IsolatedWorkspace, StorageEnvironment, StoragePaths};
use runba_search::SearchEngine;
use support::builtin_command;

/// 同步空应用索引也不应影响已注入的命令条目；隔离存储只落在临时工作区。
#[test]
fn sync_empty_app_index_keeps_commands_and_cleans_workspace() {
    let mut workspace = IsolatedWorkspace::create("p08-empty-apps").expect("创建隔离目录");
    let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
        .expect("构造隔离存储路径");
    let custom = workspace.root().join("custom");
    std::fs::create_dir_all(&custom).expect("创建自定义目录");
    let (index, report) =
        AppIndex::open(paths, IndexConfig::only_directories([custom])).expect("打开空索引");
    assert_eq!(report.entry_count, 0);

    let mut engine = SearchEngine::new();
    engine
        .upsert_command(builtin_command("keep", "保留命令", &["keep"]))
        .expect("写入命令");
    assert_eq!(engine.sync_app_index(&index), 0);
    assert_eq!(engine.len(), 1);
    assert_eq!(engine.search("keep").hits[0].item.title, "保留命令");
    workspace.cleanup().expect("清理隔离目录");
}

#[cfg(windows)]
mod windows_apps {
    use super::*;

    use super::support::{assert_match, assert_valid_outcome};
    use runba_app_index::IndexPlatform;
    use runba_contracts::ItemId;
    use runba_contracts::{ActionKind, IconKind, MatchField, ResultKind, ResultSource};

    /// 构造最小合法 MS-SHLLINK 二进制（仅目标路径），与 P07 测试夹具相同，
    /// 用于在隔离自定义目录中伪造真实 Windows 快捷方式入口。
    fn build_lnk(target: &str) -> Vec<u8> {
        let flags = 0x0000_0002u32 | 0x0000_0080u32;
        let mut header = vec![0u8; 0x4C];
        header[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        header[4..20].copy_from_slice(&[
            0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x46,
        ]);
        header[20..24].copy_from_slice(&flags.to_le_bytes());

        let mut info = vec![0u8; 0x24];
        let mut data = Vec::new();
        let units: Vec<u16> = target.encode_utf16().collect();
        let base_offset = 0x24u32;
        for unit in &units {
            data.extend_from_slice(&unit.to_le_bytes());
        }
        data.extend_from_slice(&0u16.to_le_bytes());
        let suffix_offset = base_offset + data.len() as u32;
        data.extend_from_slice(&0u16.to_le_bytes());
        let info_size = (0x24 + data.len()) as u32;
        info[0..4].copy_from_slice(&info_size.to_le_bytes());
        info[4..8].copy_from_slice(&0x24u32.to_le_bytes());
        info[8..12].copy_from_slice(&1u32.to_le_bytes());
        info[16..20].copy_from_slice(&base_offset.to_le_bytes());
        info[24..28].copy_from_slice(&suffix_offset.to_le_bytes());
        info[28..32].copy_from_slice(&base_offset.to_le_bytes());
        info[32..36].copy_from_slice(&suffix_offset.to_le_bytes());
        info.extend_from_slice(&data);

        let mut bytes = header;
        bytes.extend_from_slice(&info);
        bytes
    }

    /// 真实 P07 AppIndex 扫描隔离目录中的「微信.lnk」后同步到搜索引擎：
    /// 搜索 `wx` 高亮汉字 0..2，条目保持 `app:` 稳定 ID、StartMenu 之外的
    /// UserDirectory 来源、App 图标与 launch/reveal 动作；应用改名（仍是同一
    /// 真实目标和参数）后稳定 ID 不变，别名、历史和命令均保留。
    #[test]
    fn app_index_sync_preserves_stable_id_alias_history_and_commands() {
        let mut workspace = IsolatedWorkspace::create("p08-apps-sync").expect("创建隔离目录");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造隔离存储路径");
        let custom = workspace.root().join("custom");
        std::fs::create_dir_all(&custom).expect("创建自定义目录");
        let target = workspace.root().join("wechat-probe.exe");
        std::fs::write(&target, b"placeholder").expect("写入测试目标占位");

        let entry_path = custom.join("微信.lnk");
        std::fs::write(&entry_path, build_lnk(&target.to_string_lossy())).expect("写入快捷方式");
        let config = IndexConfig::only_directories([custom.clone()]);
        let (mut index, report) = AppIndex::open(paths, config.clone()).expect("打开隔离应用索引");
        assert_eq!(report.entry_count, 1);
        assert_eq!(index.platform(), IndexPlatform::current());

        let mut engine = SearchEngine::new();
        engine
            .upsert_command(builtin_command("keep", "保留命令", &["keep"]))
            .expect("写入命令");
        assert_eq!(engine.sync_app_index(&index), 1);
        assert_eq!(engine.len(), 2);

        let outcome = engine.search("wx");
        assert_valid_outcome(&outcome);
        let wechat = outcome
            .hits
            .iter()
            .find(|hit| hit.item.title == "微信")
            .expect("微信条目应命中");
        assert_match(wechat, MatchField::Title, &[(0, 2)]);
        let app_id = wechat.id().clone();
        assert!(app_id.as_str().starts_with("app:w:"));
        assert_eq!(wechat.item.kind, ResultKind::Application);
        assert_eq!(wechat.item.source, ResultSource::AppIndex);
        assert_eq!(
            wechat.item.application_source,
            Some(runba_contracts::ApplicationSource::UserDirectory)
        );
        let icon = wechat.item.icon.as_ref().expect("应用图标引用");
        assert_eq!(icon.kind, IconKind::App);
        assert_eq!(
            icon.app_id.as_ref(),
            Some(&runba_contracts::AppId(app_id.as_str()[4..].to_owned()))
        );
        assert_eq!(wechat.item.primary_action.kind, ActionKind::LaunchApp);
        assert_eq!(
            wechat.item.actions.as_ref().map(Vec::len),
            Some(1),
            "应用结果应附带 reveal 动作"
        );
        assert_eq!(
            wechat.item.actions.as_ref().unwrap()[0].kind,
            ActionKind::RevealApp
        );

        // 设置别名并记录同输入选择，随后通过 P07 刷新改名（目标与参数不变，ID 不变）。
        engine.set_alias(&app_id, "chat").expect("设置应用别名");
        engine.record_selection(&app_id, "wx");
        let alias_outcome = engine.search("chat");
        assert_valid_outcome(&alias_outcome);
        assert_eq!(alias_outcome.hits[0].id(), &app_id);
        assert_eq!(
            alias_outcome.hits[0].match_kind,
            runba_search::MatchKind::Alias
        );

        std::fs::remove_file(&entry_path).expect("移除旧名称快捷方式");
        std::fs::write(
            custom.join("微信新版.lnk"),
            build_lnk(&target.to_string_lossy()),
        )
        .expect("写入新名称快捷方式");
        let refresh = index.refresh().expect("增量刷新应用索引");
        assert_eq!(
            refresh.updated,
            vec![runba_contracts::AppId(app_id.as_str()[4..].to_owned())]
        );
        assert_eq!(engine.sync_app_index(&index), 1);
        assert_eq!(engine.len(), 2, "重新同步应用仍保留命令条目");

        let renamed = engine.search("wx");
        assert_valid_outcome(&renamed);
        let renamed_hit = renamed
            .hits
            .iter()
            .find(|hit| hit.item.title == "微信新版")
            .expect("改名后的应用仍命中");
        assert_eq!(renamed_hit.id(), &app_id, "改名不改变稳定 ID");
        assert_match(renamed_hit, MatchField::Title, &[(0, 2)]);
        assert_eq!(
            renamed.hits[0].id(),
            &app_id,
            "同输入历史学习应让原稳定 ID 保持首选"
        );
        let alias_after = engine.search("chat");
        assert_eq!(alias_after.hits[0].id(), &app_id, "别名随稳定 ID 保留");
        assert_eq!(engine.search("keep").hits[0].item.title, "保留命令");
        let _ = engine.get(&ItemId("app:missing".to_owned()));

        workspace.cleanup().expect("清理隔离目录");
        assert!(!config.includes_system_sources());
    }
}
