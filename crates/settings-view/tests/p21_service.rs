// @author kongweiguang

//! P21 设置服务集成测试：真实 P06 SQLite、真实 P11 插件管理器、内存宿主端口与
//! 真实临时 ZIP 插件包，覆盖应用回读、冲突与失败回滚、权限不随导入提升、隐私清除
//! 与 P06 备份恢复。

mod support;

use std::sync::Arc;

use runba_infrastructure::{LogConfig, SqliteConfig, StoragePaths};
use runba_plugin_manager::{ManagerConfig, NoopLifecycle, PluginManager, PluginState};
use runba_settings_view::{
    AliasBinding, CustomAction, CustomEntry, FontSize, IconDensity, LanguageSetting,
    MemoryHostPort, MotionSetting, SETTINGS_KEY, SETTINGS_NAMESPACE, SearchSettings,
    SettingsErrorKind, SettingsEvent, SettingsSection, SettingsService, SettingsState,
    ShortcutConflict, ThemeSetting, WindowWidth, block_on_handle, build_export_json,
    parse_export_json, recover_database_with_backup, restore_database_backup,
};
use serde_json::json;

use support::TestEnv;

/// 构造通用默认状态下的测试环境；失败直接 panic 并带上底层原因。
fn env(label: &str) -> TestEnv {
    TestEnv::new(label).expect("创建隔离测试环境")
}

/// 读取 P06 设置原始 JSON，用于验证持久化回读与损坏原文保留。
fn stored_state(env: &TestEnv) -> Option<serde_json::Value> {
    block_on_handle(
        env.runtime.handle(),
        env.service()
            .storage()
            .settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY),
    )
    .expect("读取设置原始值")
}

/// 在测试环境内写入任意设置键原始值，模拟损坏快照或 P10 启动器状态。
fn write_setting(env: &TestEnv, namespace: &str, key: &str, value: serde_json::Value) {
    block_on_handle(
        env.runtime.handle(),
        env.service().storage().settings_set(namespace, key, value),
    )
    .expect("写入测试设置值");
}

/// 在测试环境中创建新的服务句柄，用于验证跨进程/跨连接重启后的持久化回读。
fn reopen_service(env: &TestEnv) -> SettingsService {
    SettingsService::new(
        env.service().storage().clone(),
        env.runtime.handle().clone(),
        env.manager.clone(),
        env.host.clone(),
    )
}

/// 默认设置可加载、写入真实 SQLite，并在新服务句柄打开后保持一致。
#[test]
fn defaults_load_and_persist_through_real_sqlite() {
    let env = env("p21-defaults");
    let defaults = env.service().load().expect("加载默认设置");
    assert_eq!(defaults, SettingsState::default());
    assert_eq!(defaults.shortcut.global, "Alt+Space");
    assert!(stored_state(&env).is_none());

    let outcome = env
        .service()
        .set_theme(ThemeSetting::Dark)
        .expect("设置暗色主题");
    assert_eq!(outcome.section, SettingsSection::Appearance);
    assert!(matches!(
        outcome.events.first(),
        Some(SettingsEvent::SectionApplied {
            section: SettingsSection::Appearance,
            ..
        })
    ));
    let raw = stored_state(&env).expect("SQLite 中应写入设置快照");
    assert_eq!(raw["appearance"]["theme"], "dark");

    let reopened = reopen_service(&env);
    let loaded = reopened.load().expect("新句柄加载设置");
    assert_eq!(loaded.appearance.theme, ThemeSetting::Dark);
}

/// 外观各字段逐项应用时均持久化、经端口回读并反映到宿主状态。
#[test]
fn appearance_update_persists_applies_and_reads_back() {
    let env = env("p21-appearance");
    env.service().set_theme(ThemeSetting::Light).expect("主题");
    env.service().set_font_size(FontSize::Large).expect("字号");
    env.service()
        .set_icon_density(IconDensity::Six)
        .expect("密度");
    env.service()
        .set_window_width(WindowWidth::Compact)
        .expect("宽度");
    env.service()
        .set_motion(MotionSetting::Reduced)
        .expect("动效");

    let state = env.service().load().expect("读取");
    assert_eq!(state.appearance.theme, ThemeSetting::Light);
    assert_eq!(state.appearance.font_size, FontSize::Large);
    assert_eq!(state.appearance.icon_density, IconDensity::Six);
    assert_eq!(state.appearance.window_width, WindowWidth::Compact);
    assert_eq!(state.appearance.motion, MotionSetting::Reduced);
    assert_eq!(env.host.applied().appearance, state.appearance);
    assert!(env.host.apply_log().contains(&SettingsSection::Appearance));
    assert_eq!(
        env.service()
            .set_icon_density(IconDensity::Six)
            .expect("幂等设置"),
        runba_settings_view::ApplyOutcome {
            section: SettingsSection::Appearance,
            state,
            events: Vec::new(),
        }
    );
}

/// 宿主端口应用失败时，持久化与宿主状态均回滚到原设置且错误带明确回滚标记。
#[test]
fn apply_failure_rolls_back_persisted_and_host_state() {
    let env = env("p21-apply-failure");
    env.service()
        .set_theme(ThemeSetting::Dark)
        .expect("初始暗色");
    env.host.fail_next(SettingsSection::Appearance);
    let error = env
        .service()
        .set_theme(ThemeSetting::Light)
        .expect_err("端口失败应返回错误");
    assert_eq!(error.kind(), SettingsErrorKind::Port);
    assert!(error.rollback().is_restored());
    assert_eq!(
        env.service().load().expect("读取").appearance.theme,
        ThemeSetting::Dark
    );
    assert_eq!(env.host.applied().appearance.theme, ThemeSetting::Dark);
    assert_eq!(
        stored_state(&env).expect("快照")["appearance"]["theme"],
        "dark"
    );
}

/// 宿主返回成功但回读不一致时必须判定失败并回滚，不能把“Ok”当成业务成功。
#[test]
fn readback_mismatch_rolls_back() {
    let env = env("p21-readback-mismatch");
    env.service()
        .set_theme(ThemeSetting::Dark)
        .expect("初始暗色");
    env.host.mismatch_next(SettingsSection::Appearance);
    let error = env
        .service()
        .set_theme(ThemeSetting::Light)
        .expect_err("回读不一致应失败");
    assert_eq!(error.kind(), SettingsErrorKind::ApplyMismatch);
    assert!(error.rollback().is_restored());
    assert_eq!(
        env.service().load().expect("读取").appearance.theme,
        ThemeSetting::Dark
    );
    assert_eq!(env.host.applied().appearance.theme, ThemeSetting::Dark);
}

/// 全局快捷键冲突时保留原键并返回候选，选择候选后可成功改绑并持久化。
#[test]
fn shortcut_conflict_keeps_old_and_suggestion_retry_succeeds() {
    let env = env("p21-shortcut-conflict");
    env.host
        .add_conflict("Ctrl+Alt+Space")
        .expect("注入冲突组合");
    let error = env
        .service()
        .set_global_shortcut("Ctrl+Alt+Space")
        .expect_err("冲突应失败");
    assert_eq!(error.kind(), SettingsErrorKind::ShortcutConflict);
    let conflict: &ShortcutConflict = error.conflict().expect("应携带冲突详情");
    assert_eq!(conflict.requested, "Ctrl+Alt+Space");
    assert_eq!(conflict.active, "Alt+Space");
    assert!(!conflict.suggestions.is_empty());
    assert!(error.rollback().is_restored());
    assert_eq!(
        env.service().load().expect("读取").shortcut.global,
        "Alt+Space"
    );
    assert_eq!(env.host.applied().shortcut.global, "Alt+Space");
    assert_eq!(
        stored_state(&env).expect("快照")["shortcut"]["global"],
        "Alt+Space"
    );

    let suggestion = conflict.suggestions[0].clone();
    let outcome = env
        .service()
        .set_global_shortcut(&suggestion)
        .expect("改绑候选应成功");
    assert_eq!(outcome.state.shortcut.global, suggestion);
    assert_eq!(env.host.applied().shortcut.global, suggestion);
    assert!(matches!(
        outcome.events.as_slice(),
        [_, SettingsEvent::ShortcutApplied { global, .. }] if *global == suggestion
    ));
}

/// 非法、保留、重复的快捷键输入必须拒绝；独立快捷键可增删且与全局键冲突校验。
#[test]
fn shortcut_validation_rejects_reserved_invalid_and_duplicates() {
    let env = env("p21-shortcut-validation");
    for bad in ["", "Alt+", "Win+L", "Space", "Ctrl+Foo"] {
        let error = env
            .service()
            .set_global_shortcut(bad)
            .expect_err("非法快捷键应拒绝");
        assert_eq!(error.kind(), SettingsErrorKind::InvalidInput, "{bad:?}");
    }
    // 小写输入会被规范化后接受；与当前值相同时是幂等成功而不是错误。
    let normalized = env
        .service()
        .set_global_shortcut("alt+space")
        .expect("规范化输入");
    assert_eq!(normalized.state.shortcut.global, "Alt+Space");
    assert!(normalized.events.is_empty());
    assert!(
        env.service()
            .add_item_shortcut("app:demo", "Alt+Space")
            .is_err()
    );
    assert!(
        env.service()
            .add_item_shortcut("app:demo", "Ctrl+Shift+K")
            .is_ok()
    );
    assert!(
        env.service()
            .add_item_shortcut("app:demo", "Ctrl+Shift+J")
            .is_err()
    );
    assert!(
        env.service()
            .add_item_shortcut("app:other", "Ctrl+Shift+K")
            .is_err()
    );
    let state = env.service().load().expect("读取");
    assert_eq!(state.shortcut.item_shortcuts.len(), 1);
    assert_eq!(state.shortcut.item_shortcuts[0].shortcut, "Ctrl+Shift+K");
    assert_eq!(
        env.host.applied().shortcut.item_shortcuts,
        state.shortcut.item_shortcuts
    );
    assert!(env.service().remove_item_shortcut("app:demo").is_ok());
    let error = env
        .service()
        .remove_item_shortcut("app:demo")
        .expect_err("重复移除应报错");
    assert_eq!(error.kind(), SettingsErrorKind::InvalidInput);
}

/// 语言与开机启动只经宿主端口应用/回读；启动意图历史证明未接触真实系统项。
#[test]
fn general_language_and_startup_intent_use_port_only() {
    let env = env("p21-general");
    let outcome = env
        .service()
        .set_language(LanguageSetting::EnUs)
        .expect("切换英文");
    assert_eq!(outcome.state.general.language, LanguageSetting::EnUs);
    env.service().set_start_on_boot(true).expect("开启意图");
    env.service().set_start_on_boot(false).expect("关闭意图");
    assert_eq!(env.host.startup_history(), vec![true, false]);
    assert!(!env.service().load().expect("读取").general.start_on_boot);

    env.host.fail_next(SettingsSection::General);
    let error = env
        .service()
        .set_start_on_boot(true)
        .expect_err("端口失败应回滚");
    assert!(error.rollback().is_restored());
    assert!(!env.host.applied().general.start_on_boot);
    assert!(!env.service().load().expect("读取").general.start_on_boot);
}

/// 索引目录与忽略列表校验绝对路径/重复项，成功应用后可从宿主与 SQLite 回读。
#[test]
fn search_directories_and_ignore_patterns_validate_apply_and_remove() {
    let env = env("p21-search");
    let extra = env.root().join("extra-apps");
    let extra_text = extra.to_string_lossy().into_owned();
    let outcome = env
        .service()
        .add_index_directory(&extra_text)
        .expect("添加索引目录");
    assert!(matches!(
        outcome.events.as_slice(),
        [_, SettingsEvent::SearchConfigChanged { index_directories, .. }] if index_directories == &vec![extra_text.clone()]
    ));
    assert!(env.service().add_index_directory(&extra_text).is_err());
    let relative = "relative/apps";
    assert!(env.service().add_index_directory(relative).is_err());
    assert!(env.service().add_ignore_pattern("*.tmp").is_ok());
    assert!(env.service().add_ignore_pattern("*.tmp").is_err());
    assert!(env.service().add_ignore_pattern("").is_err());

    let state = env.service().load().expect("读取");
    assert_eq!(
        state.search,
        SearchSettings {
            index_directories: vec![extra_text.clone()],
            ignore_patterns: vec!["*.tmp".to_owned()],
        }
    );
    assert_eq!(env.host.applied().search, state.search);
    assert!(env.service().remove_index_directory(&extra_text).is_ok());
    assert!(env.service().remove_ignore_pattern("*.tmp").is_ok());
    assert!(env.service().remove_index_directory(&extra_text).is_err());
    assert!(
        env.service()
            .load()
            .expect("读取")
            .search
            .index_directories
            .is_empty()
    );
}

/// 自定义网址/目录/模板/命令与别名通过服务增删、校验并生成确定性 ID。
#[test]
fn custom_entries_aliases_expansion_and_validation() {
    let env = env("p21-custom");
    let web = CustomEntry {
        id: String::new(),
        name: " GitHub 搜索 ".to_owned(),
        keyword: " gh ".to_owned(),
        enabled: true,
        action: CustomAction::WebSearch {
            url_template: "https://github.com/search?q={query}".to_owned(),
        },
    };
    let outcome = env.service().add_custom_entry(web).expect("添加网址搜索");
    let first = &outcome.state.custom.entries[0];
    assert_eq!(first.id, "custom:1");
    assert_eq!(first.name, "GitHub 搜索");
    assert_eq!(first.keyword, "gh");
    assert!(outcome.events.iter().any(|event| matches!(
        event,
        SettingsEvent::CustomEntriesChanged { entries } if entries.len() == 1
    )));

    let folder = env.root().join("notes");
    let folder_text = folder.to_string_lossy().into_owned();
    env.service()
        .add_custom_entry(CustomEntry {
            id: String::new(),
            name: "笔记目录".to_owned(),
            keyword: "notes".to_owned(),
            enabled: true,
            action: CustomAction::Folder {
                path: folder_text.clone(),
            },
        })
        .expect("添加目录");
    env.service()
        .add_custom_entry(CustomEntry {
            id: String::new(),
            name: "模板".to_owned(),
            keyword: "tpl".to_owned(),
            enabled: true,
            action: CustomAction::TextTemplate {
                content: "结果：{query}".to_owned(),
            },
        })
        .expect("添加模板");
    env.service()
        .add_custom_entry(CustomEntry {
            id: String::new(),
            name: "独立命令".to_owned(),
            keyword: "cmd".to_owned(),
            enabled: true,
            action: CustomAction::Command {
                program: "C:\\Tools\\demo.exe".to_owned(),
                args: vec!["--query".to_owned(), "{query}".to_owned()],
            },
        })
        .expect("添加命令");

    let state = env.service().load().expect("读取");
    assert_eq!(state.custom.entries.len(), 4);
    let ids: std::collections::BTreeSet<_> = state
        .custom
        .entries
        .iter()
        .map(|entry| entry.id.clone())
        .collect();
    assert_eq!(ids.len(), 4);
    assert_eq!(env.host.applied().custom, state.custom);

    let duplicate_keyword = CustomEntry {
        id: String::new(),
        name: "重复".to_owned(),
        keyword: "GH".to_owned(),
        enabled: true,
        action: CustomAction::TextTemplate {
            content: "x".to_owned(),
        },
    };
    assert!(env.service().add_custom_entry(duplicate_keyword).is_err());
    let relative_folder = CustomEntry {
        id: String::new(),
        name: "相对".to_owned(),
        keyword: "rel".to_owned(),
        enabled: true,
        action: CustomAction::Folder {
            path: "relative/path".to_owned(),
        },
    };
    assert!(env.service().add_custom_entry(relative_folder).is_err());

    let alias_outcome = env
        .service()
        .upsert_alias("app:demo.zed", "editor")
        .expect("添加别名");
    assert_eq!(
        alias_outcome.state.custom.aliases,
        vec![AliasBinding {
            item_id: "app:demo.zed".to_owned(),
            alias: "editor".to_owned(),
        }]
    );
    assert!(alias_outcome.events.iter().any(|event| matches!(
        event,
        SettingsEvent::AliasesChanged { aliases } if aliases.len() == 1
    )));
    assert!(env.service().upsert_alias("app:other", "editor").is_err());
    assert!(env.service().upsert_alias("app:demo.zed", "ed").is_ok());
    assert_eq!(
        env.service().load().expect("读取").custom.aliases[0].alias,
        "ed"
    );
    assert!(env.service().remove_alias("app:demo.zed").is_ok());
    assert!(env.service().remove_alias("app:demo.zed").is_err());
    assert!(env.service().remove_custom_entry("custom:1").is_ok());
    assert!(env.service().remove_custom_entry("custom:1").is_err());
    assert_eq!(
        runba_settings_view::web_search_url("https://example.com/?q={query}", "a b&c"),
        "https://example.com/?q=a%20b%26c"
    );
    assert_eq!(
        runba_settings_view::expand_text_template("结果：{query}", "x"),
        "结果：x"
    );
}

/// 隐私开关持久化；清除历史保留别名与固定项并自动备份，非法启动器状态保留原件。
#[test]
fn privacy_toggle_and_clear_history_preserves_aliases_pins() {
    let env = env("p21-privacy");
    let launcher_state = json!({
        "version": 1,
        "aliases": {"app:demo": "demo"},
        "pinnedIds": ["app:demo"],
        "recentIds": ["app:demo", "app:other"],
        "history": [
            {"id": "app:demo", "query": "demo"},
            {"id": "app:other", "query": "other"}
        ]
    });
    write_setting(&env, "app", "launcher.state.v1", launcher_state);
    env.service()
        .set_keep_search_history(false)
        .expect("关闭历史保留");
    assert!(
        !env.service()
            .load()
            .expect("读取")
            .privacy
            .keep_search_history
    );

    let report = env.service().clear_search_history().expect("清除历史");
    assert_eq!(report.removed_history_entries, 2);
    assert_eq!(report.removed_recent_entries, 2);
    let backup = report.backup_path.expect("应创建备份");
    assert!(backup.exists());
    let stored = block_on_handle(
        env.runtime.handle(),
        env.service()
            .storage()
            .settings_get("app", "launcher.state.v1"),
    )
    .expect("读取启动器状态")
    .expect("启动器状态存在");
    assert_eq!(stored["history"], json!([]));
    assert_eq!(stored["recentIds"], json!([]));
    assert_eq!(stored["aliases"], json!({"app:demo": "demo"}));
    assert_eq!(stored["pinnedIds"], json!(["app:demo"]));

    let empty = env.service().clear_search_history().expect("再次清除");
    assert_eq!(empty.removed_history_entries, 0);
    assert!(empty.backup_path.is_none());

    write_setting(&env, "app", "launcher.state.v1", json!("not-an-object"));
    let error = env
        .service()
        .clear_search_history()
        .expect_err("非法状态应拒绝清除");
    assert_eq!(error.kind(), SettingsErrorKind::StateCorrupt);
    let preserved = block_on_handle(
        env.runtime.handle(),
        env.service()
            .storage()
            .settings_get("app", "launcher.state.v1"),
    )
    .expect("读取")
    .expect("原件保留");
    assert_eq!(preserved, json!("not-an-object"));
}

/// 真实 P11 权限列表、授权/撤销与回读；开发者模式与权限记录完全分离。
#[test]
fn plugin_permissions_use_real_p11_grant_revoke_readback() {
    let env = env("p21-plugin-permissions");
    let id = env
        .install_plugin("com.example.p21", &["storage", "clipboard.read"])
        .expect("安装真实测试插件");
    let plugins = env.service().list_plugins().expect("列出插件");
    assert_eq!(plugins.len(), 1);
    let plugin = &plugins[0];
    assert_eq!(plugin.plugin_id, id);
    assert_eq!(plugin.state, PluginState::Active);
    assert_eq!(plugin.runtime, "nsh");
    assert!(plugin.commands.iter().any(|command| {
        command.command_id == "open"
            && command.title == "打开插件"
            && command.stable_key == format!("{id}:open")
            && command.mode == "view"
            && command.accepts == vec!["empty".to_owned(), "text".to_owned()]
            && command.permissions == vec!["storage".to_owned(), "clipboard.read".to_owned()]
    }));
    let storage = plugin
        .permissions
        .iter()
        .find(|row| row.permission == "storage")
        .expect("storage 权限");
    assert!(storage.install_approved && storage.effective && !storage.revoked);
    let clipboard = plugin
        .permissions
        .iter()
        .find(|row| row.permission == "clipboard.read")
        .expect("clipboard.read 权限");
    assert!(clipboard.runtime_granted_required && !clipboard.effective);
    let initial_epoch = plugin.epoch;

    let revoked = env
        .service()
        .revoke_permission(&id, "storage")
        .expect("撤销 storage");
    assert!(
        revoked
            .snapshot
            .revoked
            .iter()
            .any(|item| item == "storage")
    );
    assert!(
        !revoked
            .snapshot
            .effective_granted
            .iter()
            .any(|item| item == "storage")
    );
    assert!(revoked.snapshot.epoch > initial_epoch);
    let readback = env.service().list_plugins().expect("回读插件列表");
    let storage_row = readback[0]
        .permissions
        .iter()
        .find(|row| row.permission == "storage")
        .expect("storage 行");
    assert!(storage_row.revoked && !storage_row.effective);

    let granted = env
        .service()
        .grant_permission(&id, "storage")
        .expect("恢复 storage");
    assert!(
        !granted
            .snapshot
            .revoked
            .iter()
            .any(|item| item == "storage")
    );
    assert!(
        granted
            .snapshot
            .effective_granted
            .iter()
            .any(|item| item == "storage")
    );

    let runtime_granted = env
        .service()
        .grant_permission(&id, "clipboard.read")
        .expect("首次授权 clipboard.read");
    assert!(
        runtime_granted
            .snapshot
            .runtime_granted
            .iter()
            .any(|item| item == "clipboard.read")
    );
    assert!(
        runtime_granted
            .snapshot
            .effective_granted
            .iter()
            .any(|item| item == "clipboard.read")
    );
    let runtime_revoked = env
        .service()
        .revoke_permission(&id, "clipboard.read")
        .expect("撤销 clipboard.read");
    assert!(
        runtime_revoked
            .snapshot
            .revoked
            .iter()
            .any(|item| item == "clipboard.read")
    );
    assert!(
        !runtime_revoked
            .snapshot
            .runtime_granted
            .iter()
            .any(|item| item == "clipboard.read")
    );

    let before_epoch = env.manager.authorization(&id).expect("读取授权").epoch;
    env.service()
        .set_developer_mode(true)
        .expect("开启开发者模式");
    let after = env.manager.authorization(&id).expect("读取授权");
    assert_eq!(after.epoch, before_epoch);
    assert!(env.manager.has_permission(&id, "storage"));
    assert!(!env.manager.has_permission(&id, "clipboard.read"));
    let debug_view = env
        .service()
        .list_plugins()
        .expect("开发者模式回读插件调试信息");
    assert_eq!(debug_view[0].runtime, "nsh");
    assert_eq!(debug_view[0].commands.len(), 1);
    assert_eq!(debug_view[0].commands[0].command_id, "open");

    let error = env
        .service()
        .grant_permission(&id, "not.declared")
        .expect_err("未声明权限应拒绝");
    assert_eq!(error.kind(), SettingsErrorKind::Plugin);
}

/// 清除插件独立数据同时清理 P11 目录与 P06 两个命名空间，并回读确认无残留。
#[test]
fn plugin_data_clear_removes_p11_dir_and_p06_namespaces_with_readback() {
    let env = env("p21-plugin-clear");
    let id = env
        .install_plugin("com.example.p21", &["storage"])
        .expect("安装插件");
    let data_dir = env
        .manager
        .ensure_plugin_data_dir(&id)
        .expect("创建插件数据目录");
    std::fs::write(data_dir.join("state.bin"), b"plugin-data").expect("写入插件数据");
    write_setting(
        &env,
        &format!("plugin:{id}"),
        "token",
        json!("secret-value"),
    );
    write_setting(
        &env,
        &format!("plugin-settings:{id}"),
        "theme",
        json!("dark"),
    );

    let error = env
        .service()
        .clear_plugin_data(&id)
        .expect_err("Active 插件应拒绝清除数据");
    assert_eq!(error.kind(), SettingsErrorKind::Plugin);
    assert!(data_dir.exists());

    env.manager.disable_plugin(&id).expect("禁用插件");
    let report = env.service().clear_plugin_data(&id).expect("清除插件数据");
    assert!(report.removed);
    assert_eq!(report.settings_deleted, 1);
    assert_eq!(report.storage_deleted, 1);
    assert!(!report.data_dir.exists());
    for namespace in [format!("plugin:{id}"), format!("plugin-settings:{id}")] {
        let entries = block_on_handle(
            env.runtime.handle(),
            env.service().storage().settings_list(&namespace, None),
        )
        .expect("回读命名空间");
        assert!(entries.is_empty(), "命名空间 {namespace} 应已清空");
    }
    let retained = env.manager.list_retained_data().expect("列出保留数据");
    assert!(!retained.iter().any(|item| item.plugin_id == id));
    let repeated = env.service().clear_plugin_data(&id).expect("重复清理幂等");
    assert!(!repeated.removed);
    assert_eq!(repeated.settings_deleted, 0);
}

/// 开发者模式单独应用/回读并在端口失败时回滚，不触碰 P11 权限。
#[test]
fn developer_mode_applies_reads_back_and_rolls_back_on_failure() {
    let env = env("p21-developer-mode");
    let outcome = env.service().set_developer_mode(true).expect("开启");
    assert!(outcome.state.plugins.developer_mode);
    assert!(env.host.applied().plugins.developer_mode);
    assert!(outcome.events.iter().any(|event| matches!(
        event,
        SettingsEvent::PluginDeveloperModeChanged { enabled: true }
    )));
    env.host.fail_next(SettingsSection::Plugins);
    let error = env
        .service()
        .set_developer_mode(false)
        .expect_err("端口失败");
    assert!(error.rollback().is_restored());
    assert!(env.service().load().expect("读取").plugins.developer_mode);
    assert!(env.host.applied().plugins.developer_mode);
}

/// 导出/导入往返创建备份并回读；导入绝不修改 P11 权限，伪造权限字段被拒绝。
#[test]
fn export_import_roundtrip_creates_backup_and_does_not_touch_plugin_permissions() {
    let env = env("p21-export-import");
    let id = env
        .install_plugin("com.example.p21", &["storage", "clipboard.read"])
        .expect("安装插件");
    env.service()
        .revoke_permission(&id, "storage")
        .expect("撤销");
    let auth_at_export = env.manager.authorization(&id).expect("授权");

    env.service().set_theme(ThemeSetting::Dark).expect("暗色");
    env.service()
        .set_language(LanguageSetting::EnUs)
        .expect("英文");
    env.service()
        .add_custom_entry(CustomEntry {
            id: String::new(),
            name: "Search".to_owned(),
            keyword: "s".to_owned(),
            enabled: true,
            action: CustomAction::WebSearch {
                url_template: "https://example.com/?q={query}".to_owned(),
            },
        })
        .expect("添加搜索");
    let exported_state = env.service().load().expect("加载待导出状态");
    let json_text = env.service().export_json().expect("导出 JSON");
    let parsed = parse_export_json(&json_text).expect("解析导出信封");
    assert_eq!(parsed, exported_state);
    assert!(!json_text.contains("clipboard.read"));

    let export_path = env.root().join("settings-export.json");
    let exported = env
        .service()
        .export_to_file(&export_path)
        .expect("导出文件");
    assert_eq!(exported.path, export_path);
    assert_eq!(exported.bytes, json_text.len());
    assert_eq!(
        exported.sha256,
        runba_settings_view::state_digest(&exported_state).expect("摘要")
    );
    assert!(export_path.exists());

    // 导出后改变设置并恢复 storage 权限，导入不得把权限改回导出时的撤销状态。
    env.service().set_theme(ThemeSetting::Light).expect("亮色");
    env.service()
        .set_language(LanguageSetting::ZhCn)
        .expect("中文");
    env.service()
        .grant_permission(&id, "storage")
        .expect("恢复权限");
    env.service().set_developer_mode(true).expect("开发者模式");
    let auth_after_export = env.manager.authorization(&id).expect("授权");
    assert_ne!(auth_after_export.epoch, auth_at_export.epoch);

    let backups_before = env.service().list_backups().expect("备份列表").len();
    let imported = env
        .service()
        .import_from_file(&export_path)
        .expect("导入文件");
    assert_eq!(imported.state, exported_state);
    assert_eq!(
        env.service().load().expect("读取").appearance.theme,
        ThemeSetting::Dark
    );
    assert_eq!(env.host.applied().appearance.theme, ThemeSetting::Dark);
    assert!(imported.events.iter().any(|event| matches!(
        event,
        SettingsEvent::ConfigImported {
            backup_path: Some(_)
        }
    )));
    assert!(
        imported
            .backup_path
            .as_ref()
            .is_some_and(|path| path.exists())
    );
    assert_eq!(
        env.service().list_backups().expect("备份").len(),
        backups_before + 1
    );
    let auth_after_import = env.manager.authorization(&id).expect("授权");
    assert_eq!(auth_after_import, auth_after_export);
    assert!(env.manager.has_permission(&id, "storage"));

    // 伪造顶层权限字段与状态内权限字段都必须被严格反序列化拒绝。
    let mut forged: serde_json::Value = serde_json::from_str(&json_text).expect("JSON");
    forged["pluginPermissions"] = json!({"com.example.p21": ["clipboard.read"]});
    let forged_text = serde_json::to_string(&forged).expect("序列化");
    let error = env
        .service()
        .import_json(&forged_text)
        .expect_err("伪造权限字段应拒绝");
    assert_eq!(error.kind(), SettingsErrorKind::ImportInvalid);
    let mut forged_state: serde_json::Value = serde_json::from_str(&json_text).expect("JSON");
    forged_state["state"]["plugins"]["grants"] = json!(["storage"]);
    let forged_state_text = serde_json::to_string(&forged_state).expect("序列化");
    assert!(env.service().import_json(&forged_state_text).is_err());
    assert_eq!(env.service().load().expect("读取"), exported_state);
    assert_eq!(
        env.manager.authorization(&id).expect("授权"),
        auth_after_export
    );

    // 篡改摘要后拒绝导入，原状态与权限不变。
    let tampered = json_text.replace("Search", "Injected");
    let error = env
        .service()
        .import_json(&tampered)
        .expect_err("摘要不符应拒绝");
    assert_eq!(error.kind(), SettingsErrorKind::ImportInvalid);
    assert_eq!(env.service().load().expect("读取"), exported_state);
    assert_eq!(
        env.manager.authorization(&id).expect("授权"),
        auth_after_export
    );
}

/// 导入任一后续分组失败时回滚全部已应用分组、持久化与宿主状态，并保留备份。
#[test]
fn import_failure_rolls_back_all_sections_and_persists_old_state() {
    let env = env("p21-import-rollback");
    env.service().set_theme(ThemeSetting::Dark).expect("暗色");
    env.service()
        .add_custom_entry(CustomEntry {
            id: String::new(),
            name: "Template".to_owned(),
            keyword: "tpl".to_owned(),
            enabled: true,
            action: CustomAction::TextTemplate {
                content: "hi {query}".to_owned(),
            },
        })
        .expect("模板");
    let old_state = env.service().load().expect("旧状态");
    let old_host = env.host.applied();
    let backups_before = env.service().list_backups().expect("备份").len();

    let mut candidate = old_state.clone();
    candidate.appearance.theme = ThemeSetting::Light;
    candidate.appearance.font_size = FontSize::Large;
    candidate.custom.entries[0].name = "Changed".to_owned();
    candidate.plugins.developer_mode = true;
    candidate.search.ignore_patterns.push("*.tmp".to_owned());
    let json_text = build_export_json(&candidate, 1234, "test").expect("构造导入 JSON");

    env.host.fail_next(SettingsSection::Appearance);
    let error = env
        .service()
        .import_json(&json_text)
        .expect_err("外观应用失败");
    assert_eq!(error.kind(), SettingsErrorKind::Port);
    assert!(
        error.rollback().is_restored(),
        "应回滚全部改动：{:?}",
        error.rollback()
    );
    assert_eq!(env.service().load().expect("读取"), old_state);
    assert_eq!(env.host.applied(), old_host);
    assert_eq!(
        env.service().list_backups().expect("备份").len(),
        backups_before + 1
    );

    env.host.mismatch_next(SettingsSection::Plugins);
    let error = env
        .service()
        .import_json(&json_text)
        .expect_err("后置分组回读不一致");
    assert_eq!(error.kind(), SettingsErrorKind::ApplyMismatch);
    assert!(error.rollback().is_restored());
    assert_eq!(env.service().load().expect("读取"), old_state);
    assert_eq!(env.host.applied(), old_host);

    let outcome = env
        .service()
        .import_json(&json_text)
        .expect("无故障导入成功");
    assert_eq!(outcome.state, candidate);
    assert_eq!(env.host.applied(), candidate);
    assert_eq!(env.service().load().expect("读取"), candidate);
    assert!(
        outcome
            .backup_path
            .as_ref()
            .is_some_and(|path| path.exists())
    );
}

/// 设置快照损坏时保留原件并拒绝普通写入；恢复默认能成功覆盖且失败会回滚损坏原文。
#[test]
fn restore_defaults_recovers_corrupt_snapshot_with_backup() {
    let env = env("p21-corrupt-recover");
    write_setting(
        &env,
        SETTINGS_NAMESPACE,
        SETTINGS_KEY,
        json!("corrupted-shape"),
    );
    let error = env.service().load().expect_err("损坏快照应报错");
    assert_eq!(error.kind(), SettingsErrorKind::StateCorrupt);
    let error = env
        .service()
        .set_theme(ThemeSetting::Dark)
        .expect_err("损坏状态上普通写入应拒绝");
    assert_eq!(error.kind(), SettingsErrorKind::StateCorrupt);
    assert_eq!(stored_state(&env), Some(json!("corrupted-shape")));

    env.host.fail_next(SettingsSection::General);
    let error = env
        .service()
        .restore_defaults()
        .expect_err("注入失败应回滚");
    assert!(error.rollback().is_restored());
    assert_eq!(stored_state(&env), Some(json!("corrupted-shape")));
    assert!(env.service().load().is_err());

    let outcome = env.service().restore_defaults().expect("恢复默认成功");
    assert_eq!(outcome.state, SettingsState::default());
    assert_eq!(env.host.applied(), SettingsState::default());
    assert_eq!(
        env.service().load().expect("恢复后可加载"),
        SettingsState::default()
    );
    assert!(
        outcome
            .backup_path
            .as_ref()
            .is_some_and(|path| path.exists())
    );
    let raw = stored_state(&env).expect("有效默认快照");
    assert_eq!(raw["appearance"]["theme"], "system");
}

/// 初始快照同时读取真实插件权限、备份列表，并在快照损坏时携带可见加载错误。
#[test]
fn initial_snapshot_captures_plugins_backups_and_corrupt_load_error() {
    let env = env("p21-initial-snapshot");
    env.install_plugin("com.example.p21", &["storage"])
        .expect("安装插件");
    let backup = env
        .service()
        .create_backup("test-initial")
        .expect("创建备份");
    let snapshot = env.service().initial_snapshot();
    assert!(snapshot.load_error.is_none());
    assert_eq!(snapshot.plugins.len(), 1);
    assert_eq!(snapshot.plugins[0].permissions.len(), 1);
    assert!(snapshot.backups.iter().any(|item| item.path == backup.path));

    write_setting(&env, SETTINGS_NAMESPACE, SETTINGS_KEY, json!(42));
    let snapshot = env.service().initial_snapshot();
    assert_eq!(
        snapshot.load_error.as_ref().map(|error| error.kind()),
        Some(SettingsErrorKind::StateCorrupt)
    );
    assert_eq!(snapshot.state, SettingsState::default());
    assert_eq!(snapshot.plugins.len(), 1);
}

/// 通过 P06 恢复入口替换数据库前释放全部存储句柄，恢复后设置回到备份时点。
#[test]
fn config_backup_restore_roundtrip_after_releasing_handles() {
    let mut workspace =
        runba_infrastructure::IsolatedWorkspace::create("p21-restore-backup").expect("创建工作区");
    let paths = StoragePaths::under_root(
        runba_infrastructure::StorageEnvironment::Test,
        workspace.root(),
    )
    .expect("路径");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("运行时");
    let manager = PluginManager::open(
        paths.clone(),
        ManagerConfig::default(),
        Arc::new(NoopLifecycle),
    )
    .expect("打开管理器");
    let host = Arc::new(MemoryHostPort::new(&SettingsState::default()));
    let service = SettingsService::open_blocking(
        runtime.handle().clone(),
        paths.clone(),
        SqliteConfig::default(),
        LogConfig::default(),
        manager.clone(),
        host.clone(),
    )
    .expect("打开服务");
    service.set_theme(ThemeSetting::Dark).expect("暗色");
    let backup = service.create_backup("test-restore").expect("创建备份");
    service.set_font_size(FontSize::Large).expect("大字号");
    service.set_theme(ThemeSetting::Light).expect("亮色");
    assert_eq!(
        service.load().expect("读取").appearance.theme,
        ThemeSetting::Light
    );
    drop(service);

    let report = restore_database_backup(
        runtime.handle().clone(),
        paths.clone(),
        backup.path.clone(),
        SqliteConfig::default(),
    )
    .expect("从备份恢复数据库");
    assert_eq!(report.restored_from.as_ref(), Some(&backup.path));
    assert!(report.original_preserved_at.is_some());

    let host_after = Arc::new(MemoryHostPort::new(&SettingsState::default()));
    let reopened = SettingsService::open_blocking(
        runtime.handle().clone(),
        paths.clone(),
        SqliteConfig::default(),
        LogConfig::default(),
        manager.clone(),
        host_after.clone(),
    )
    .expect("恢复后重新打开服务");
    let state = reopened.load().expect("读取恢复后的设置");
    assert_eq!(state.appearance.theme, ThemeSetting::Dark);
    assert_eq!(state.appearance.font_size, FontSize::Standard);
    drop(reopened);
    let _ = recover_database_with_backup;
    drop(manager);
    drop(runtime);
    workspace.cleanup().expect("清理隔离目录");
}
