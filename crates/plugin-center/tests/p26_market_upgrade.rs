// @author kongweiguang

//! 两个 ZIP 解包根来自显式参数，测试只向 TestEnv 写入，避免覆盖在用试用版和历史快照。

mod support;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use runba_application::CancelToken;
use runba_plugin_center::{InstallMode, MarketConfig, PluginCenterBackend, PluginCenterController};
use runba_plugin_manager::{InstallApproval, ManagerConfig, PluginState, SourceKind};
use support::{FakeLifecycle, TestEnv};

/// 重开时只切换快照目录，保留同一隔离缓存、插件注册表与数据目录，模拟用户换包重启。
fn open_market(env: &TestEnv, variable: &str) -> PluginCenterBackend {
    let root =
        PathBuf::from(std::env::var_os(variable).unwrap_or_else(|| panic!("缺少 {variable}")));
    let market = MarketConfig::isolated_snapshot(&env.cache_dir(), &root).expect("隔离测试市场");
    PluginCenterBackend::open(
        env.paths(),
        ManagerConfig::default(),
        Arc::new(FakeLifecycle::default()),
        market,
    )
    .expect("重开插件中心")
}

/// 两代快照均走真实预检与确认，防止只刷新目录而未更新插件，或在升级时改变来源。
#[test]
#[ignore = "需提供 RUNBA_PREVIOUS_TEST_MARKET 与 RUNBA_CURRENT_TEST_MARKET 两个离线市场解包根"]
fn cached_trial_updates_all_six_without_losing_data() {
    let env = TestEnv::new("p26-market-upgrade");
    let cancel = CancelToken::new();
    for (root, seq, version, mode) in [
        (
            "RUNBA_PREVIOUS_TEST_MARKET",
            1,
            "1.0.0",
            InstallMode::Install,
        ),
        ("RUNBA_CURRENT_TEST_MARKET", 2, "1.0.1", InstallMode::Update),
    ] {
        let backend = open_market(&env, root);
        if seq == 2 {
            assert_eq!(backend.market_status().sequence, Some(1));
        }
        let refreshed = backend.refresh_catalog(&cancel, &mut |_, _| {}).unwrap();
        assert_eq!(refreshed.sequence, seq);
        assert_eq!(refreshed.key_id_hex, "D5BE4E41EF38FB79");
        let controller = PluginCenterController::new(backend.initial_data());
        let entries = controller.entries();
        assert_eq!(entries.len(), 6);
        for entry in entries {
            let id = &entry.id;
            assert_eq!(entry.latest_version.as_deref(), Some(version));
            if seq == 2 {
                assert_eq!(entry.installed_version.as_deref(), Some("1.0.0"));
                assert_eq!(entry.update_version.as_deref(), Some(version));
            }
            let prepared = backend
                .prepare_market_install(id, version, &cancel, &mut |_, _| {})
                .expect("预检真实插件包");
            assert_eq!(prepared.mode, mode);
            let approval = InstallApproval {
                approved_permissions: prepared.report.required_approval.clone(),
            };
            let confirmed = backend
                .confirm_preflight(
                    &prepared.report.preflight_id,
                    &approval,
                    &cancel,
                    &mut |_, _| {},
                )
                .expect("确认安装或升级");
            let receipt = confirmed.receipt;
            assert_eq!(receipt.version, version);
            assert_eq!(receipt.state, PluginState::Active);
            assert_eq!(receipt.source.kind, SourceKind::MarketTest);
            assert!(!receipt.source.official);
            assert_eq!(receipt.source.catalog_sequence, Some(seq));
            let marker = backend
                .manager()
                .ensure_plugin_data_dir(id)
                .unwrap()
                .join("fixture");
            if seq == 1 {
                fs::write(&marker, id).unwrap();
            }
            assert_eq!(fs::read_to_string(marker).unwrap(), *id);
        }
    }

    let backend = open_market(&env, "RUNBA_PREVIOUS_TEST_MARKET");
    assert_eq!(backend.market_status().sequence, Some(2));
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .unwrap_err();
    assert_eq!(error.code, "catalog-invalid");
    assert_eq!(backend.current_catalog().unwrap().sequence(), 2);
    let controller = PluginCenterController::new(backend.initial_data());
    assert_eq!(controller.nav_counts().installed, 6);
    assert_eq!(controller.nav_counts().updates, 0);
    for entry in controller.entries() {
        assert_eq!(entry.installed_version.as_deref(), Some("1.0.1"));
        assert!(entry.test_source && !entry.official);
    }
}
