// @author kongweiguang

//! P16 后台集成测试：真实签名目录、本地临时 HTTPS 站点、真实 ZIP 包与 P11 事务。
//!
//! 测试只使用临时工作区、测试 CA/密钥与本地回环端口，验证坏签名、序号回退、断网缓存、
//! 下载复核、权限差异确认、更新失败回滚旧版本数据、本地导入、禁用修复卸载与临时包清理。

mod support;

use std::fs;
use std::sync::Arc;

use runba_application::CancelToken;
use runba_plugin_center::{
    CenterError, CenterTab, InstallMode, InstallStatus, ManagementAction, PluginCenterBackend,
    PluginCenterController, PluginCenterState,
};
use runba_plugin_manager::{InstallApproval, PluginState, SourceKind};

use support::{
    FakeLifecycle, MARKET_BASE_URL, TestEnv, nsh_package, publish_standard_catalog, sha256_bytes,
    standard_fixtures,
};

/// 用后台完整执行市场准备与确认；返回回执结果并清理进度回调。
fn market_install(
    backend: &PluginCenterBackend,
    plugin_id: &str,
    version: &str,
) -> Result<runba_plugin_manager::InstallReceipt, CenterError> {
    let cancel = CancelToken::new();
    let prepared = backend.prepare_market_install(plugin_id, version, &cancel, &mut |_, _| {})?;
    let approval = InstallApproval {
        approved_permissions: prepared.report.required_approval.clone(),
    };
    let outcome = backend.confirm_preflight(
        &prepared.report.preflight_id,
        &approval,
        &cancel,
        &mut |_, _| {},
    )?;
    Ok(outcome.receipt)
}

/// 清理下载目录中的缓存包数量，用于断言取消/失败/确认后无临时文件残留。
fn download_count(env: &TestEnv) -> usize {
    fs::read_dir(env.downloads_dir())
        .map(|entries| entries.flatten().count())
        .unwrap_or(0)
}

/// 读取缓存状态文件里的 lastSequence 与 lastDigest，核对防回退状态确实落盘。
fn read_cached_state(env: &TestEnv) -> (u64, String) {
    let bytes = fs::read(env.cache_dir().join("state.json")).expect("读取缓存状态");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("解析缓存状态");
    (
        value["lastSequence"].as_u64().expect("序号"),
        value["lastDigest"].as_str().expect("摘要").to_owned(),
    )
}

/// 未配置正式市场时明确提示但本地导入可用，并拒绝本地包接管官方保留 ID。
#[test]
fn production_unconfigured_allows_local_import_and_rejects_official_takeover() {
    let env = TestEnv::new("p16-unconfigured");
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend = env.unconfigured_backend(lifecycle);
    let initial = backend.initial_data();
    assert!(!initial.market.configured);
    assert!(initial.market.unconfigured());
    assert!(initial.catalog.is_none());
    assert!(initial.installed.is_empty());

    let error = backend
        .refresh_catalog(&CancelToken::new(), &mut |_, _| {})
        .expect_err("未配置市场刷新必须明确失败");
    assert_eq!(error.code, "market-unconfigured");
    assert!(error.message.contains("正式市场尚未配置") || error.message.contains("尚未配置"));
    assert!(backend.market_status().unconfigured());

    let local = nsh_package(
        "com.example.local",
        "本地导入示例",
        "0.1.0",
        "本地包仍可安装。",
        "Local Author",
        &["storage"],
        None,
    );
    let local_path = env.write_fixture("com.example.local-0.1.0.runba", &local);
    let cancel = CancelToken::new();
    let prepared = backend
        .prepare_local_import(&local_path, &cancel, &mut |_, _| {})
        .expect("本地预检成功");
    assert!(prepared.local);
    assert_eq!(prepared.mode, InstallMode::Install);
    assert_eq!(prepared.report.source.kind, SourceKind::Local);
    assert!(!prepared.report.source.official);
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
        .expect("本地确认成功");
    assert_eq!(confirmed.receipt.state, PluginState::Active);
    assert_eq!(confirmed.receipt.source.kind, SourceKind::Local);
    assert!(local_path.exists(), "本地导入不得删除用户源文件");

    let spoof = nsh_package(
        "runba.calculator",
        "伪装计算稿纸",
        "9.9.9",
        "本地包不能接管官方 ID。",
        "Spoof",
        &["storage"],
        None,
    );
    let spoof_path = env.write_fixture("spoof.runba", &spoof);
    let error = backend
        .prepare_local_import(&spoof_path, &cancel, &mut |_, _| {})
        .expect_err("本地包不能接管官方保留 ID");
    assert_eq!(error.code, "official-id-takeover");
    assert_eq!(error.plugin_id.as_deref(), Some("runba.calculator"));
}

/// 真实验签、坏签名拒绝、序号回退拒绝、幂等接受、离线缓存与重试恢复共享同一状态链。
#[test]
fn signed_catalog_rejects_bad_signature_and_rollback_while_offline_cache_retries() {
    let env = TestEnv::new("p16-catalog");
    let fixtures = standard_fixtures();
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend = env.backend(
        fixtures.transport.clone(),
        fixtures.market.key_ring.clone(),
        lifecycle.clone(),
    );
    let cancel = CancelToken::new();
    let initial = backend.initial_data();
    assert!(initial.market.configured);
    assert!(initial.catalog.is_none());
    let mut progress = Vec::new();
    let outcome = backend
        .refresh_catalog(&cancel, &mut |value, stage| {
            progress.push((value, stage.to_owned()));
        })
        .expect("首次刷新成功");
    assert_eq!(outcome.sequence, 20);
    assert!(!progress.is_empty());
    assert_eq!(
        backend.current_catalog().expect("目录已缓存").sequence(),
        20
    );
    assert_eq!(read_cached_state(&env).0, 20);
    let cache_catalog_before = fs::read(env.cache_dir().join("catalog.json")).expect("缓存目录");
    let cache_sig_before =
        fs::read(env.cache_dir().join("catalog.json.minisig")).expect("缓存签名");

    // 发布 seq=21 后把目录字节改坏：签名失败必须保留旧快照与旧缓存文件。
    let (mut catalog21, _signature21) = publish_standard_catalog(&fixtures, 21, true);
    catalog21[10] ^= 0x01;
    fixtures
        .site
        .set_asset("/catalog.json", 200, "application/json", catalog21.clone());
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("坏签名必须拒绝");
    assert_eq!(error.code, "catalog-invalid");
    assert_eq!(
        backend.current_catalog().expect("保留旧目录").sequence(),
        20
    );
    assert_eq!(
        fs::read(env.cache_dir().join("catalog.json")).expect("缓存仍在"),
        cache_catalog_before
    );
    assert_eq!(
        fs::read(env.cache_dir().join("catalog.json.minisig")).expect("签名仍在"),
        cache_sig_before
    );
    assert_eq!(read_cached_state(&env).0, 20);
    assert!(backend.market_status().refresh_error.is_some());

    // 恢复合法 seq=21，刷新成功后再次发布旧 seq=20，序号回退必须拒绝且保留 21。
    publish_standard_catalog(&fixtures, 21, true);
    let outcome = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("合法新快照通过");
    assert_eq!(outcome.sequence, 21);
    assert!(!outcome.idempotent);
    assert_eq!(read_cached_state(&env).0, 21);
    let cache21 = fs::read(env.cache_dir().join("catalog.json")).expect("缓存 21");
    publish_standard_catalog(&fixtures, 20, true);
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("序号回退必须拒绝");
    assert_eq!(error.code, "catalog-invalid");
    assert_eq!(backend.current_catalog().expect("仍是 21").sequence(), 21);
    assert_eq!(
        fs::read(env.cache_dir().join("catalog.json")).expect("缓存 21 未变"),
        cache21
    );
    assert_eq!(read_cached_state(&env).0, 21);

    // 同序同字节幂等接受。
    publish_standard_catalog(&fixtures, 21, true);
    let outcome = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("同序同字节幂等");
    assert!(outcome.idempotent);
    assert_eq!(outcome.sequence, 21);

    // 新后端从磁盘缓存恢复（离线），断网刷新失败保留序号 21，重试成功后推进到 22。
    fixtures.transport.set_online(false);
    let lifecycle2 = Arc::new(FakeLifecycle::default());
    let backend2 = env.backend(
        fixtures.transport.clone(),
        fixtures.market.key_ring.clone(),
        lifecycle2,
    );
    let cached = backend2.initial_data();
    assert!(cached.market.from_cache);
    assert_eq!(cached.market.sequence, Some(21));
    assert_eq!(cached.catalog.expect("缓存目录可读").sequence(), 21);
    let error = backend2
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("断网刷新失败");
    assert_eq!(error.code, "market-offline");
    assert!(backend2.market_status().offline);
    assert_eq!(
        backend2
            .current_catalog()
            .expect("离线仍保留缓存")
            .sequence(),
        21
    );
    assert!(backend2.market_status().refresh_error.is_some());

    fixtures.transport.set_online(true);
    publish_standard_catalog(&fixtures, 22, true);
    let outcome = backend2
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("恢复在线重试成功");
    assert_eq!(outcome.sequence, 22);
    let status = backend2.market_status();
    assert!(!status.offline);
    assert!(!status.from_cache);
    assert_eq!(status.sequence, Some(22));
    assert_eq!(read_cached_state(&env).0, 22);
}

/// 损坏缓存不当作首次使用放行：界面得到 cache_error，刷新后恢复有效快照。
#[test]
fn corrupt_cache_is_ignored_with_visible_error_and_refresh_recovers() {
    let env = TestEnv::new("p16-cache-corrupt");
    let fixtures = standard_fixtures();
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend = env.backend(
        fixtures.transport.clone(),
        fixtures.market.key_ring.clone(),
        lifecycle.clone(),
    );
    let cancel = CancelToken::new();
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("先写入有效缓存");
    fs::write(env.cache_dir().join("state.json"), b"{ not-json").expect("破坏状态缓存");
    let backend2 = env.backend(
        fixtures.transport.clone(),
        fixtures.market.key_ring.clone(),
        lifecycle,
    );
    let initial = backend2.initial_data();
    assert_eq!(
        initial.catalog.as_ref().map(|catalog| catalog.sequence()),
        Some(20),
        "根状态损坏后仍应保留最后可验签目录"
    );
    assert!(
        initial
            .market
            .cache_error
            .as_deref()
            .is_some_and(|error| error.contains("防回滚下限"))
    );
    assert!(initial.market.configured);
    let outcome = backend2
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("刷新恢复");
    assert_eq!(outcome.sequence, 20);
    let initial = backend2.initial_data();
    assert!(initial.catalog.is_some());
    assert!(initial.market.cache_error.is_none());
}

/// 市场安装、权限差异、下载摘要复核、更新健康失败回滚旧版与旧数据保留。
#[test]
fn market_install_update_rollback_preserves_old_version_and_data() {
    let env = TestEnv::new("p16-install");
    let fixtures = standard_fixtures();
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend = env.backend(
        fixtures.transport.clone(),
        fixtures.market.key_ring.clone(),
        lifecycle.clone(),
    );
    let cancel = CancelToken::new();
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("刷新目录");

    let prepared = backend
        .prepare_market_install("runba.calculator", "1.0.0", &cancel, &mut |_, _| {})
        .expect("准备安装 1.0.0");
    assert_eq!(prepared.mode, InstallMode::Install);
    assert!(!prepared.local);
    assert_eq!(prepared.report.source.kind, SourceKind::Market);
    assert!(prepared.report.source.official);
    assert_eq!(prepared.report.source.catalog_sequence, Some(20));
    assert_eq!(
        prepared.report.permission_diff.added,
        vec!["storage".to_owned()]
    );
    assert_eq!(download_count(&env), 1, "下载后应有待确认临时包");
    let approval = InstallApproval {
        approved_permissions: prepared.report.required_approval.clone(),
    };
    let outcome = backend
        .confirm_preflight(
            &prepared.report.preflight_id,
            &approval,
            &cancel,
            &mut |_, _| {},
        )
        .expect("确认安装 1.0.0");
    assert_eq!(outcome.receipt.version, "1.0.0");
    assert_eq!(outcome.receipt.state, PluginState::Active);
    assert_eq!(download_count(&env), 0, "确认后临时包应清理");
    let data_dir = backend
        .manager()
        .plugin_data_dir("runba.calculator")
        .expect("插件数据目录");
    fs::create_dir_all(&data_dir).expect("创建数据目录");
    fs::write(data_dir.join("notes.txt"), b"keep-old-data").expect("写入旧数据");

    // 1.1.0 新增 clipboard.write：更新预检报告必须展示真实权限差异。
    let prepared = backend
        .prepare_market_install("runba.calculator", "1.1.0", &cancel, &mut |_, _| {})
        .expect("准备更新 1.1.0");
    assert_eq!(prepared.mode, InstallMode::Update);
    assert_eq!(
        prepared
            .report
            .existing
            .as_ref()
            .map(|e| e.version.as_str()),
        Some("1.0.0")
    );
    assert!(
        prepared
            .report
            .permission_diff
            .added
            .contains(&"clipboard.write".to_owned())
    );
    assert!(
        prepared
            .report
            .permission_diff
            .unchanged
            .contains(&"storage".to_owned())
    );
    assert!(prepared.report.permission_diff.removed.is_empty());
    let approval = InstallApproval {
        approved_permissions: prepared.report.required_approval.clone(),
    };
    lifecycle.set_fail_health("1.1.0", Some("模拟新版本健康检查失败"));
    let error = backend
        .confirm_preflight(
            &prepared.report.preflight_id,
            &approval,
            &cancel,
            &mut |_, _| {},
        )
        .expect_err("健康失败必须回滚");
    assert_eq!(error.restored_version.as_deref(), Some("1.0.0"));
    assert!(error.message.contains("健康检查失败"));
    assert_eq!(download_count(&env), 0, "回滚后临时包必须清理");
    let details = backend
        .manager()
        .get_plugin("runba.calculator")
        .expect("旧版本仍已安装");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    assert!(details.summary.last_failure.is_some());
    assert_eq!(
        fs::read(data_dir.join("notes.txt")).expect("旧数据保留"),
        b"keep-old-data"
    );
    assert!(
        backend
            .manager()
            .plugin_data_dir("runba.calculator")
            .expect("数据目录仍在")
            .exists()
    );
    assert_eq!(
        lifecycle.health_versions().last().map(|c| c.1.clone()),
        Some("1.1.0".to_owned())
    );

    // 清除健康失败后重试更新成功，旧数据仍保留。
    lifecycle.set_fail_health("1.1.0", None);
    let receipt = market_install(&backend, "runba.calculator", "1.1.0").expect("重试更新成功");
    assert_eq!(receipt.version, "1.1.0");
    assert_eq!(receipt.previous_version.as_deref(), Some("1.0.0"));
    assert_eq!(
        fs::read(data_dir.join("notes.txt")).expect("更新后数据仍在"),
        b"keep-old-data"
    );
    assert_eq!(
        backend.manager().list_plugins()[0].state,
        PluginState::Active
    );
    assert!(backend.manager().list_plugins()[0].last_failure.is_none());
}

/// 下载复核失败、断网、取消与丢弃预检都不留下临时包或半安装版本。
#[test]
fn download_mismatch_offline_cancel_and_discard_clean_temporary_state() {
    let env = TestEnv::new("p16-failures");
    let fixtures = standard_fixtures();
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend = env.backend(
        fixtures.transport.clone(),
        fixtures.market.key_ring.clone(),
        lifecycle,
    );
    let cancel = CancelToken::new();
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("刷新目录");

    // 篡改 CDN 上的慢速包内容但保持原文件名/目录摘要：下载复核必须失败并删除临时文件。
    let slow_bytes = fixtures
        .packages
        .get(&("com.example.slow".to_owned(), "1.0.0".to_owned()))
        .expect("慢速包存在");
    let slow_path = format!("/packages/1.0.0-{}.runba", sha256_bytes(slow_bytes));
    fixtures.site.set_asset(
        &slow_path,
        200,
        "application/octet-stream",
        b"corrupted package bytes".to_vec(),
    );
    let error = backend
        .prepare_market_install("com.example.slow", "1.0.0", &cancel, &mut |_, _| {})
        .expect_err("摘要不符必须拒绝");
    assert_eq!(error.code, "package-digest-mismatch");
    assert_eq!(download_count(&env), 0);
    assert!(backend.manager().list_plugins().is_empty());
    fixtures.site.put_package(&slow_path, slow_bytes);

    // 断网准备市场安装失败，保留已安装列表且无临时文件。
    fixtures.transport.set_online(false);
    let error = backend
        .prepare_market_install("com.example.json", "1.0.0", &cancel, &mut |_, _| {})
        .expect_err("断网必须失败");
    assert_eq!(error.code, "market-offline");
    assert_eq!(download_count(&env), 0);
    fixtures.transport.set_online(true);

    // 预检令牌已取消：确认前取消要清理临时包并允许丢弃待确认记录。
    let prepared = backend
        .prepare_market_install("com.example.json", "1.0.0", &cancel, &mut |_, _| {})
        .expect("预检成功");
    assert_eq!(download_count(&env), 1);
    let preflight_id = prepared.report.preflight_id.clone();
    backend.discard_preflight(&preflight_id);
    assert_eq!(download_count(&env), 0);
    let error = backend
        .confirm_preflight(
            &preflight_id,
            &InstallApproval {
                approved_permissions: prepared.report.required_approval.clone(),
            },
            &cancel,
            &mut |_, _| {},
        )
        .expect_err("丢弃后的令牌必须失效");
    assert_eq!(error.code, "preflight-not-found");
    assert!(backend.manager().list_plugins().is_empty());

    // 已取消令牌在校验前就拒绝下载，不产生临时文件。
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let error = backend
        .prepare_market_install("com.example.json", "1.0.0", &cancelled, &mut |_, _| {})
        .expect_err("取消令牌必须阻止下载");
    assert!(error.is_cancelled());
    assert_eq!(download_count(&env), 0);
}

/// 本地包的禁用、启用、清除数据、卸载保留数据，以及健康失败后修复入口。
#[test]
fn local_management_disable_repair_uninstall_and_retained_data() {
    let env = TestEnv::new("p16-manage");
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend = env.unconfigured_backend(lifecycle.clone());
    let cancel = CancelToken::new();

    let local = nsh_package(
        "com.example.local",
        "本地导入示例",
        "0.1.0",
        "管理动作测试。",
        "Local Author",
        &["storage"],
        None,
    );
    let local_path = env.write_fixture("manage-local.runba", &local);
    let prepared = backend
        .prepare_local_import(&local_path, &cancel, &mut |_, _| {})
        .expect("本地预检");
    let approval = InstallApproval {
        approved_permissions: prepared.report.required_approval.clone(),
    };
    backend
        .confirm_preflight(
            &prepared.report.preflight_id,
            &approval,
            &cancel,
            &mut |_, _| {},
        )
        .expect("本地安装");

    let disabled = backend
        .disable_plugin("com.example.local")
        .expect("禁用成功");
    assert_eq!(disabled.installed[0].summary.state, PluginState::Disabled);
    assert!(!lifecycle.stop_calls().is_empty());
    let data_dir = backend
        .manager()
        .ensure_plugin_data_dir("com.example.local")
        .expect("数据目录");
    fs::write(data_dir.join("state.txt"), b"data").expect("写入数据");
    let cleared = backend
        .clear_plugin_data("com.example.local")
        .expect("清除数据");
    assert!(
        !cleared
            .retained
            .iter()
            .any(|info| info.plugin_id == "com.example.local")
    );
    assert!(!data_dir.exists());
    let enabled = backend
        .enable_plugin("com.example.local")
        .expect("启用成功");
    assert_eq!(enabled.installed[0].summary.state, PluginState::Active);
    let data_dir = backend
        .manager()
        .ensure_plugin_data_dir("com.example.local")
        .expect("重建数据目录");
    fs::write(data_dir.join("state.txt"), b"keep").expect("写入数据");
    let uninstalled = backend
        .uninstall_plugin("com.example.local")
        .expect("卸载成功");
    let report = uninstalled.uninstall.expect("卸载回执");
    assert!(report.data_retained);
    assert!(uninstalled.installed.is_empty());
    assert!(
        uninstalled
            .retained
            .iter()
            .any(|info| info.plugin_id == "com.example.local" && !info.installed)
    );
    let cleared = backend
        .clear_plugin_data("com.example.local")
        .expect("清理保留数据");
    assert!(cleared.retained.is_empty());

    // 全新安装健康失败保留 Failed 修复入口；再次修复仍失败则保留失败状态，恢复后修复成功。
    let failed = nsh_package(
        "com.example.failed",
        "需要修复示例",
        "0.1.0",
        "健康失败测试。",
        "Local Author",
        &["storage"],
        None,
    );
    let failed_path = env.write_fixture("manage-failed.runba", &failed);
    let prepared = backend
        .prepare_local_import(&failed_path, &cancel, &mut |_, _| {})
        .expect("失败插件预检");
    let approval = InstallApproval {
        approved_permissions: prepared.report.required_approval.clone(),
    };
    lifecycle.set_fail_health("0.1.0", Some("模拟首次激活失败"));
    let error = backend
        .confirm_preflight(
            &prepared.report.preflight_id,
            &approval,
            &cancel,
            &mut |_, _| {},
        )
        .expect_err("首次激活失败");
    assert_eq!(error.code, "activation-failed");
    assert!(error.restored_version.is_none());
    let details = backend
        .manager()
        .get_plugin("com.example.failed")
        .expect("失败记录保留");
    assert_eq!(details.summary.state, PluginState::Failed);
    let repair_error = backend
        .repair_plugin("com.example.failed")
        .expect_err("仍失败时修复失败");
    assert_eq!(repair_error.code, "activation-failed");
    assert_eq!(
        backend
            .manager()
            .get_plugin("com.example.failed")
            .expect("仍存在")
            .summary
            .state,
        PluginState::Failed
    );
    lifecycle.set_fail_health("0.1.0", None);
    let repaired = backend
        .repair_plugin("com.example.failed")
        .expect("修复成功");
    assert_eq!(repaired.installed[0].summary.state, PluginState::Active);
    assert!(repaired.installed[0].summary.last_failure.is_none());
    let _ = MARKET_BASE_URL;
}

/// 控制器对已安装/可更新/本地条目的过滤与选中保持，使用真实后台数据但无需 GPUI。
#[test]
fn controller_filters_updates_and_keeps_selection_by_id() {
    let env = TestEnv::new("p16-controller");
    let fixtures = standard_fixtures();
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend = env.backend(
        fixtures.transport.clone(),
        fixtures.market.key_ring.clone(),
        lifecycle,
    );
    let cancel = CancelToken::new();
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("刷新目录");
    market_install(&backend, "runba.calculator", "1.0.0").expect("安装 1.0.0");
    let initial = backend.initial_data();
    let mut controller = PluginCenterController::new(initial);
    let entries = controller.visible_entries();
    assert_eq!(entries.len(), 3);
    controller.select_plugin("runba.calculator");
    assert_eq!(controller.selected_id(), Some("runba.calculator"));
    let selected = controller.selected_entry().expect("选中项");
    assert_eq!(selected.status, InstallStatus::UpdateAvailable);
    assert_eq!(selected.update_version.as_deref(), Some("1.1.0"));
    let counts = controller.nav_counts();
    assert_eq!(counts.installed, 1);
    assert_eq!(counts.updates, 1);
    controller.set_tab(CenterTab::Updates);
    assert_eq!(controller.visible_entries().len(), 1);
    assert_eq!(controller.visible_entries()[0].id, "runba.calculator");
    controller.set_query("json");
    assert!(controller.visible_entries().is_empty());
    assert!(controller.selected_id().is_none());
    controller.set_query("");
    controller.set_tab(CenterTab::Installed);
    assert_eq!(controller.visible_entries().len(), 1);
    let categories = controller.categories();
    assert!(
        categories
            .iter()
            .any(|category| category.id == "productivity")
    );
    let _: &PluginCenterState = controller.state();
    let _ = ManagementAction::Disable;
}
