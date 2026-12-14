// @author kongweiguang

//! P24k2/P24k3 隔离快照默认回归：只使用本仓可构造的本地测试夹具，不读取 sibling 仓产物。
//!
//! 本地夹具完整覆盖隔离快照的离线传输、完整验签、测试来源投影、坏签名/降序/错误摘要、
//! 缓存整代提交失败恢复与重启加载；真实官方六包跨仓验收在显式 `p24_market_cross_repo`
//! 用例中按需运行。

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runba_application::CancelToken;
use runba_plugin_center::{
    InstallMode, MarketConfig, MarketSourceKind, PluginCenterBackend, PluginCenterController,
};
use runba_plugin_manager::{InstallApproval, ManagerConfig, PluginState, SourceKind};
use support::{
    FakeLifecycle, TestEnv, TestMarket, catalog_json, catalog_plugin, catalog_version, nsh_package,
    sha256_bytes,
};

/// 本地隔离快照夹具：临时目录、签名密钥与包字节全部由本仓测试代码生成。
struct LocalSnapshot {
    dir: PathBuf,
    market: TestMarket,
    packages: BTreeMap<(String, String), Vec<u8>>,
}

impl LocalSnapshot {
    /// 构造临时快照根并写入初始 seq=1 目录与真实 `.runba` 包，不接触任何外部参考目录。
    fn new(env: &TestEnv) -> Self {
        let market = TestMarket::new(16);
        let packages = local_packages();
        let dir = env.root_dir().join("local-snapshot");
        fs::create_dir_all(dir.join("artifacts")).expect("创建本地快照 artifacts 目录");
        fs::write(dir.join("public-key.txt"), market.public_key_text()).expect("写入本地测试公钥");
        for ((_, version), bytes) in &packages {
            let name = artifact_name(version, bytes);
            fs::write(dir.join("artifacts").join(name), bytes).expect("写入本地测试包");
        }
        let snapshot = Self {
            dir,
            market,
            packages,
        };
        snapshot.write_sequence(1);
        snapshot
    }

    /// 用夹具测试密钥重新签发指定序号的目录与签名，供正常刷新、降序与重启恢复用例复用。
    fn write_sequence(&self, sequence: u64) {
        let catalog = local_catalog(sequence, &self.packages);
        let signature = self.market.sign_catalog(&catalog, sequence);
        fs::write(self.dir.join("catalog.json"), &catalog).expect("写入本地目录");
        fs::write(self.dir.join("catalog.json.minisig"), signature.as_bytes())
            .expect("写入本地目录签名");
    }

    /// 返回指定插件版本的本地 `.runba` 包路径。
    fn artifact_path(&self, plugin_id: &str, version: &str) -> PathBuf {
        let bytes = self
            .packages
            .get(&(plugin_id.to_owned(), version.to_owned()))
            .expect("本地夹具包存在");
        self.dir
            .join("artifacts")
            .join(artifact_name(version, bytes))
    }

    /// 以隔离快照模式打开插件中心后台，缓存与存储根均由 TestEnv 隔离。
    fn open_backend(&self, env: &TestEnv, lifecycle: Arc<FakeLifecycle>) -> PluginCenterBackend {
        let market = MarketConfig::isolated_snapshot(&env.cache_dir(), &self.dir)
            .expect("构造隔离快照市场配置");
        PluginCenterBackend::open(env.paths(), ManagerConfig::default(), lifecycle, market)
            .expect("打开插件中心后台")
    }
}

/// 生成两组真实 NSH 包的本地夹具字节；权限与目录条目严格一致以通过 P11 契约校验。
fn local_packages() -> BTreeMap<(String, String), Vec<u8>> {
    let mut packages = BTreeMap::new();
    let json = nsh_package(
        "com.example.json",
        "JSON 编辑器",
        "1.0.0",
        "本地隔离夹具 JSON 编辑器。",
        "Example Studio",
        &["storage", "files.open"],
        None,
    );
    packages.insert(("com.example.json".to_owned(), "1.0.0".to_owned()), json);
    let calc_v1 = nsh_package(
        "runba.calculator",
        "计算稿纸",
        "1.0.0",
        "本地隔离夹具计算稿纸。",
        "Runba",
        &["storage"],
        None,
    );
    packages.insert(("runba.calculator".to_owned(), "1.0.0".to_owned()), calc_v1);
    let calc_v2 = nsh_package(
        "runba.calculator",
        "计算稿纸",
        "1.1.0",
        "本地隔离夹具计算稿纸。",
        "Runba",
        &["storage", "clipboard.write"],
        None,
    );
    packages.insert(("runba.calculator".to_owned(), "1.1.0".to_owned()), calc_v2);
    packages
}

/// 构造 P03 v1 合法目录字节，下载 URL 沿用真实测试 CDN 形状并由隔离传输映射到 artifacts。
fn local_catalog(sequence: u64, packages: &BTreeMap<(String, String), Vec<u8>>) -> Vec<u8> {
    let json = packages
        .get(&("com.example.json".to_owned(), "1.0.0".to_owned()))
        .expect("JSON 包存在");
    let calc_v1 = packages
        .get(&("runba.calculator".to_owned(), "1.0.0".to_owned()))
        .expect("计算稿纸 1.0.0 存在");
    let calc_v2 = packages
        .get(&("runba.calculator".to_owned(), "1.1.0".to_owned()))
        .expect("计算稿纸 1.1.0 存在");
    let plugins = vec![
        catalog_plugin(
            "com.example.json",
            "JSON 编辑器",
            "本地隔离夹具 JSON 编辑器。",
            "example",
            "Example Studio",
            &["developer-tools"],
            vec![catalog_version(
                "1.0.0",
                &["storage", "files.open"],
                &sha256_bytes(json),
                json.len(),
                false,
            )],
        ),
        catalog_plugin(
            "runba.calculator",
            "计算稿纸",
            "本地隔离夹具计算稿纸。",
            "runba",
            "Runba",
            &["productivity"],
            vec![
                catalog_version(
                    "1.1.0",
                    &["storage", "clipboard.write"],
                    &sha256_bytes(calc_v2),
                    calc_v2.len(),
                    false,
                ),
                catalog_version(
                    "1.0.0",
                    &["storage"],
                    &sha256_bytes(calc_v1),
                    calc_v1.len(),
                    false,
                ),
            ],
        ),
    ];
    catalog_json(sequence, plugins)
}

/// 计算隔离传输在 artifacts 内期望的包文件：`<版本>-<sha256>.runba`。
fn artifact_name(version: &str, bytes: &[u8]) -> String {
    format!("{version}-{}.runba", sha256_bytes(bytes))
}

/// 递归收集快照目录文件相对路径与 SHA-256，用于断言隔离快照不会被安装或缓存污染。
fn collect_fingerprint(root: &Path, current: &Path, output: &mut BTreeMap<String, String>) {
    let mut entries: Vec<_> = fs::read_dir(current)
        .expect("读取指纹目录")
        .map(|entry| entry.expect("读取指纹目录项"))
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_fingerprint(root, &path, output);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("文件位于快照根内")
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&path).expect("读取快照文件用于指纹");
            output.insert(relative, sha256_bytes(&bytes));
        }
    }
}

/// 生成整个快照目录的稳定指纹表。
fn snapshot_fingerprint(root: &Path) -> BTreeMap<String, String> {
    let mut output = BTreeMap::new();
    collect_fingerprint(root, root, &mut output);
    output
}

/// 读取缓存提交状态中的最后有效目录序号。
fn cached_sequence(cache_dir: &Path) -> u64 {
    let bytes = fs::read(cache_dir.join("state.json")).expect("读取缓存状态");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("解析缓存状态");
    value["lastSequence"].as_u64().expect("缓存序号")
}

/// 读取缓存提交指针中的当前代数名，供破坏当前代以验证回退。
fn committed_generation(cache_dir: &Path) -> String {
    let bytes = fs::read(cache_dir.join("state.json")).expect("读取提交指针");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("解析提交指针");
    value["cacheGeneration"]
        .as_str()
        .expect("缓存状态必须包含代数指针")
        .to_owned()
}

/// 统计下载临时文件数量，用于断言摘要失败或确认后没有残留包。
fn download_count(env: &TestEnv) -> usize {
    fs::read_dir(env.downloads_dir())
        .map(|entries| entries.flatten().count())
        .unwrap_or(0)
}

/// 本地夹具完整验证隔离快照刷新、安装、测试来源标记与快照只读。
#[test]
fn isolated_snapshot_local_fixture_installs_and_marks_test_source() {
    let env = TestEnv::new("p24k3-local-source");
    let snapshot = LocalSnapshot::new(&env);
    let before = snapshot_fingerprint(&snapshot.dir);
    let market =
        MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot.dir).expect("构造隔离快照配置");
    assert_eq!(market.source_kind(), MarketSourceKind::IsolatedSnapshot);
    assert!(market.is_isolated_snapshot());
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let cancel = CancelToken::new();
    let outcome = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("刷新本地隔离快照目录");
    assert_eq!(outcome.sequence, 1);
    assert_eq!(
        outcome.key_id_hex,
        snapshot.market.key_ring.entries()[0].key_id_hex()
    );
    assert_eq!(
        backend
            .current_catalog()
            .expect("目录已验证")
            .catalog()
            .plugins
            .len(),
        2
    );

    for (plugin_id, version, permission) in [
        ("com.example.json", "1.0.0", "storage"),
        ("runba.calculator", "1.0.0", "storage"),
    ] {
        let prepared = backend
            .prepare_market_install(plugin_id, version, &cancel, &mut |_, _| {})
            .unwrap_or_else(|error| panic!("{plugin_id} 本地快照预检失败：{error:?}"));
        assert!(!prepared.local);
        assert_eq!(prepared.mode, InstallMode::Install);
        assert_eq!(prepared.report.source.kind, SourceKind::MarketTest);
        assert!(
            !prepared.report.source.official,
            "{plugin_id} 隔离快照来源不得标记为官方"
        );
        assert!(
            prepared
                .report
                .warnings
                .iter()
                .any(|warning| warning.contains("隔离测试快照来源"))
        );
        assert!(
            prepared
                .report
                .required_approval
                .contains(&permission.to_owned())
        );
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
            .unwrap_or_else(|error| panic!("{plugin_id} 确认失败：{error:?}"));
        assert_eq!(confirmed.receipt.state, PluginState::Active);
        assert_eq!(confirmed.receipt.source.kind, SourceKind::MarketTest);
        assert!(!confirmed.receipt.source.official);
        assert_eq!(download_count(&env), 0);
    }

    let installed = backend.installed_snapshot();
    assert_eq!(installed.installed.len(), 2);
    assert!(
        installed
            .installed
            .iter()
            .all(|details| !details.summary.source.official)
    );
    let mut controller = PluginCenterController::new(backend.initial_data());
    let entries = controller.entries();
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .all(|entry| entry.test_source && !entry.official)
    );
    assert!(controller.state().market.is_isolated_snapshot());
    controller.set_tab(runba_plugin_center::CenterTab::Installed);
    assert_eq!(controller.visible_entries().len(), 2);
    assert_eq!(
        snapshot_fingerprint(&snapshot.dir),
        before,
        "隔离快照目录必须保持只读，不得被缓存或下载写入"
    );
}

/// 本地夹具上坏签名、序号降序与包摘要篡改都必须拒绝并保留最后有效目录/状态。
#[test]
fn isolated_snapshot_local_fixture_rejects_bad_signature_rollback_and_wrong_digest() {
    let env = TestEnv::new("p24k3-local-reject");
    let snapshot = LocalSnapshot::new(&env);
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let cancel = CancelToken::new();
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("首次刷新本地快照");
    let original_catalog = fs::read(snapshot.dir.join("catalog.json")).expect("读取原始目录");
    let cached_catalog = fs::read(env.cache_dir().join("catalog.json")).expect("读取缓存目录");

    // 坏签名：只改目录字节不改签名，必须拒绝且不写缓存、不推进内存快照。
    let mut tampered = original_catalog.clone();
    let last_index = tampered.len() - 2;
    tampered[last_index] ^= 0x01;
    fs::write(snapshot.dir.join("catalog.json"), &tampered).expect("写入篡改目录");
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("坏签名必须拒绝");
    assert_eq!(error.code, "catalog-invalid");
    assert_eq!(backend.current_catalog().expect("保留旧快照").sequence(), 1);
    assert_eq!(
        fs::read(env.cache_dir().join("catalog.json")).expect("缓存目录未被覆盖"),
        cached_catalog
    );
    assert_eq!(cached_sequence(&env.cache_dir()), 1);
    assert!(backend.market_status().refresh_error.is_some());
    snapshot.write_sequence(1);

    // 合法 seq=2 推进后再写回 seq=1，降序必须被拒绝且保留 seq=2。
    snapshot.write_sequence(2);
    let outcome = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("合法 seq=2 应通过");
    assert_eq!(outcome.sequence, 2);
    assert_eq!(cached_sequence(&env.cache_dir()), 2);
    snapshot.write_sequence(1);
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("序号降序必须拒绝");
    assert_eq!(error.code, "catalog-invalid");
    assert_eq!(backend.current_catalog().expect("保留 seq=2").sequence(), 2);
    assert_eq!(cached_sequence(&env.cache_dir()), 2);

    // 错误摘要：替换为同长度篡改包，下载复核必须失败且清理临时文件。
    let artifact_path = snapshot.artifact_path("runba.calculator", "1.0.0");
    let original_artifact = snapshot
        .packages
        .get(&("runba.calculator".to_owned(), "1.0.0".to_owned()))
        .expect("计算稿纸包存在")
        .clone();
    let mut corrupted_artifact = original_artifact.clone();
    corrupted_artifact[0] ^= 0x01;
    assert_eq!(corrupted_artifact.len(), original_artifact.len());
    fs::write(&artifact_path, &corrupted_artifact).expect("写入同长度篡改包");
    let error = backend
        .prepare_market_install("runba.calculator", "1.0.0", &cancel, &mut |_, _| {})
        .expect_err("包摘要不符必须拒绝");
    assert_eq!(error.code, "package-digest-mismatch");
    assert_eq!(download_count(&env), 0, "摘要失败后不得残留临时包");
    assert!(backend.installed_snapshot().installed.is_empty());

    // 恢复原始包后同一隔离配置应重新通过预检，丢弃预检也清理临时文件。
    fs::write(&artifact_path, &original_artifact).expect("恢复原始包");
    let prepared = backend
        .prepare_market_install("runba.calculator", "1.0.0", &cancel, &mut |_, _| {})
        .expect("恢复原始包后预检成功");
    assert!(!prepared.report.source.official);
    assert!(
        prepared
            .report
            .warnings
            .iter()
            .any(|warning| warning.contains("隔离测试快照来源"))
    );
    assert_eq!(prepared.report.source.catalog_sequence, Some(2));
    backend.discard_preflight(&prepared.report.preflight_id);
    assert_eq!(download_count(&env), 0);
}

/// 缓存镜像覆盖失败、重启恢复上一代、重试成功，以及当前代损坏回退上一代的完整回归。
#[test]
fn cache_commit_failure_restart_recovery_and_generation_fallback() {
    let env = TestEnv::new("p24k3-cache-recovery");
    let snapshot = LocalSnapshot::new(&env);
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let cancel = CancelToken::new();
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("首次刷新 seq=1 写入有效缓存");
    let first_generation = committed_generation(&env.cache_dir());

    // 写入 seq=2 后把根签名镜像替换为目录，模拟覆盖中途失败；必须保留旧指针/旧代。
    snapshot.write_sequence(2);
    let mirror_signature = env.cache_dir().join("catalog.json.minisig");
    fs::remove_file(&mirror_signature).expect("移除根签名镜像");
    fs::create_dir(&mirror_signature).expect("用目录阻塞根签名替换");
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("根签名镜像替换失败必须拒绝刷新");
    assert_eq!(error.code, "cache-io");
    assert_eq!(
        backend
            .current_catalog()
            .expect("内存保留 seq=1")
            .sequence(),
        1
    );
    assert_eq!(cached_sequence(&env.cache_dir()), 1);
    assert_eq!(committed_generation(&env.cache_dir()), first_generation);

    drop(backend);
    let backend_restart = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let recovered = backend_restart.initial_data();
    assert!(recovered.market.from_cache);
    assert_eq!(recovered.market.sequence, Some(1));
    assert_eq!(
        recovered
            .catalog
            .expect("重启后应恢复上一代目录")
            .sequence(),
        1
    );
    assert_eq!(
        backend_restart
            .current_catalog()
            .expect("重启内存中有恢复目录")
            .sequence(),
        1
    );

    // 移除阻塞目录后重试 seq=2 成功，再重启应从新缓存代读取 seq=2。
    fs::remove_dir_all(&mirror_signature).expect("移除阻塞目录");
    let outcome = backend_restart
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("重试 seq=2 成功");
    assert_eq!(outcome.sequence, 2);
    let second_generation = committed_generation(&env.cache_dir());
    assert_ne!(second_generation, first_generation);
    drop(backend_restart);
    let backend_seq2 = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let seq2_initial = backend_seq2.initial_data();
    assert_eq!(seq2_initial.market.sequence, Some(2));
    assert_eq!(
        seq2_initial.catalog.expect("重启应读取 seq=2").sequence(),
        2
    );
    drop(backend_seq2);

    // 破坏当前代目录，重启必须回退上一代 seq=1 并给出可见缓存恢复提示。
    let current_generation_dir = env.cache_dir().join("generations").join(&second_generation);
    fs::write(
        current_generation_dir.join("catalog.json"),
        b"corrupted generation",
    )
    .expect("破坏当前缓存代目录");
    let backend_fallback = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let fallback_initial = backend_fallback.initial_data();
    assert!(fallback_initial.market.from_cache);
    assert_eq!(fallback_initial.market.sequence, Some(1));
    assert_eq!(
        fallback_initial
            .catalog
            .expect("应回退到上一代目录")
            .sequence(),
        1
    );
    assert!(
        fallback_initial
            .market
            .cache_error
            .as_deref()
            .is_some_and(|error| error.contains("恢复上一代")),
        "回退必须带可见恢复提示"
    );

    // 修复能力：重新刷新合法 seq=2 后重启恢复 seq=2 且无缓存错误。
    let healed = backend_fallback
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("从上一代恢复后重新刷新 seq=2");
    assert_eq!(healed.sequence, 2);
    drop(backend_fallback);
    let backend_healed = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let healed_initial = backend_healed.initial_data();
    assert_eq!(healed_initial.market.sequence, Some(2));
    assert_eq!(
        healed_initial.catalog.expect("修复后应有 seq=2").sequence(),
        2
    );
    assert!(healed_initial.market.cache_error.is_none());
    drop(backend_healed);

    // 连续第二次损坏当前有效代：必须再次回退到仍保留的最后有效旧代并可在修复后重启。
    let third_generation = committed_generation(&env.cache_dir());
    let third_generation_dir = env.cache_dir().join("generations").join(&third_generation);
    fs::write(
        third_generation_dir.join("catalog.json"),
        b"corrupted generation again",
    )
    .expect("第二次破坏当前缓存代目录");
    let backend_second_fallback = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let second_initial = backend_second_fallback.initial_data();
    assert_eq!(second_initial.market.sequence, Some(1));
    assert_eq!(
        second_initial
            .catalog
            .expect("第二次损坏仍应回退到最后有效旧代")
            .sequence(),
        1
    );
    assert!(
        second_initial
            .market
            .cache_error
            .as_deref()
            .is_some_and(|error| error.contains("恢复上一代"))
    );
    let re_healed = backend_second_fallback
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("第二次回退后重新刷新 seq=2");
    assert_eq!(re_healed.sequence, 2);
    drop(backend_second_fallback);
    let backend_re_healed = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    assert_eq!(
        backend_re_healed
            .initial_data()
            .catalog
            .expect("最终重启应仍有最后有效目录")
            .sequence(),
        2
    );
}

/// 旧版根三件缓存没有代数指针时仍可兼容加载，不因升级缓存格式丢失原有离线目录。
#[test]
fn legacy_root_cache_without_generation_pointer_still_loads() {
    let env = TestEnv::new("p24k3-cache-legacy");
    let snapshot = LocalSnapshot::new(&env);
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let cancel = CancelToken::new();
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("刷新 seq=1");
    drop(backend);
    fs::remove_dir_all(env.cache_dir().join("generations")).expect("移除版本化代数目录");
    let state_path = env.cache_dir().join("state.json");
    let mut state_value: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).expect("读取缓存状态"))
            .expect("解析缓存状态");
    state_value
        .as_object_mut()
        .expect("状态对象")
        .remove("cacheGeneration");
    fs::write(
        &state_path,
        serde_json::to_vec_pretty(&state_value).expect("序列化旧状态"),
    )
    .expect("写回旧状态");
    let legacy_backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let initial = legacy_backend.initial_data();
    assert_eq!(initial.market.sequence, Some(1));
    assert!(initial.market.cache_error.is_none());
    assert_eq!(initial.catalog.expect("旧缓存目录可用").sequence(), 1);
}

/// Windows 目录联接作为插件数据目录时必须拒绝清理，不能删除指向的外部数据。
#[cfg(windows)]
#[test]
fn clear_data_rejects_junction_data_dir_without_touching_outside() {
    let env = TestEnv::new("p24k4-clear-reparse");
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend = env.unconfigured_backend(lifecycle);
    let cancel = CancelToken::new();
    let package = nsh_package(
        "com.example.junction",
        "联结测试",
        "1.0.0",
        "验证清理数据拒绝目录联接。",
        "Local Author",
        &["storage"],
        None,
    );
    let package_path = env.write_fixture("junction-test.runba", &package);
    let prepared = backend
        .prepare_local_import(&package_path, &cancel, &mut |_, _| {})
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
    backend
        .disable_plugin("com.example.junction")
        .expect("禁用插件");
    let data_dir = backend
        .manager()
        .plugin_data_dir("com.example.junction")
        .expect("数据目录");
    if data_dir.exists() {
        fs::remove_dir_all(&data_dir).expect("移除原数据目录以放置联接");
    }
    let outside = env.root_dir().join("junction-outside");
    fs::create_dir_all(&outside).expect("创建外部哨兵目录");
    fs::write(outside.join("keep.txt"), b"do-not-delete").expect("写入外部哨兵");
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            data_dir.to_str().expect("数据目录 UTF-8"),
            outside.to_str().expect("外部目录 UTF-8"),
        ])
        .status()
        .expect("创建目录联接命令");
    if !status.success() {
        eprintln!("当前环境无法创建目录联接，跳过清理重解析点用例");
        return;
    }
    let error = backend
        .clear_plugin_data("com.example.junction")
        .expect_err("数据目录为目录联接时必须拒绝清理");
    assert_eq!(error.code, "state-corrupt");
    assert_eq!(
        fs::read(outside.join("keep.txt")).expect("外部哨兵文件仍在"),
        b"do-not-delete"
    );
    let _ = std::process::Command::new("cmd")
        .args(["/C", "rmdir", data_dir.to_str().expect("数据目录 UTF-8")])
        .status();
}

/// 旧格式缓存升级刷新途中失败时，先迁移旧代再覆盖根镜像，重启仍保留旧目录且重试成功。
#[allow(clippy::permissions_set_readonly_false)]
#[test]
fn legacy_cache_migration_failure_keeps_last_valid_generation_and_recovers() {
    let env = TestEnv::new("p24k4-legacy-migration");
    let snapshot = LocalSnapshot::new(&env);
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let cancel = CancelToken::new();
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("刷新 seq=1");
    drop(backend);
    // 退回旧版无代数指针的根三件磁盘布局。
    fs::remove_dir_all(env.cache_dir().join("generations")).expect("移除代数目录");
    let state_path = env.cache_dir().join("state.json");
    let mut state_value: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).expect("读取状态")).expect("解析状态");
    state_value
        .as_object_mut()
        .expect("状态对象")
        .remove("cacheGeneration");
    fs::write(
        &state_path,
        serde_json::to_vec_pretty(&state_value).expect("序列化旧状态"),
    )
    .expect("写回旧状态");

    snapshot.write_sequence(2);
    let root_signature = env.cache_dir().join("catalog.json.minisig");
    let mut permissions = fs::metadata(&root_signature)
        .expect("读取根签名权限")
        .permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&root_signature, permissions).expect("设置根签名只读");
    let backend_retry = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let refresh_result = backend_retry.refresh_catalog(&cancel, &mut |_, _| {});
    // Windows 只读目标会阻止根签名原子替换；若平台允许覆盖则至少验证迁移成功。
    let failure_observed = refresh_result.is_err();
    if cfg!(windows) {
        assert!(
            failure_observed,
            "Windows 只读根签名应阻止原子替换以验证迁移失败恢复"
        );
    }
    let pointer_after: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).expect("读取提交指针"))
            .expect("解析提交指针");
    assert!(
        pointer_after["cacheGeneration"].is_string(),
        "旧格式迁移完成后根指针必须指向可回退旧代"
    );
    drop(backend_retry);
    let mut permissions = fs::metadata(&root_signature)
        .expect("读取根签名权限")
        .permissions();
    permissions.set_readonly(false);
    fs::set_permissions(&root_signature, permissions).expect("恢复根签名可写");

    let reopened = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let recovered = reopened.initial_data();
    assert!(recovered.market.from_cache);
    assert!(
        recovered.catalog.is_some(),
        "迁移失败或成功后重启都必须保留最后有效目录"
    );
    if failure_observed {
        assert_eq!(recovered.market.sequence, Some(1));
        let outcome = reopened
            .refresh_catalog(&cancel, &mut |_, _| {})
            .expect("恢复可写后重试 seq=2 成功");
        assert_eq!(outcome.sequence, 2);
    }
    drop(reopened);
    let final_backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    assert_eq!(
        final_backend
            .initial_data()
            .catalog
            .expect("最终重启仍能读取最后有效目录")
            .sequence(),
        2
    );
}

/// 隔离市场身份持久跨重启：非隔离市场重启后仍为 MarketTest 非官方，原官方 ID 与权限边界不变。
#[test]
fn isolated_market_identity_persists_across_restart_and_keeps_official_boundary() {
    let env = TestEnv::new("p24k4-persistent-source");
    let snapshot = LocalSnapshot::new(&env);
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let cancel = CancelToken::new();
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("刷新隔离快照");
    let prepared = backend
        .prepare_market_install("runba.calculator", "1.0.0", &cancel, &mut |_, _| {})
        .expect("预检隔离快照原官方 ID 插件");
    assert_eq!(prepared.report.source.kind, SourceKind::MarketTest);
    assert!(!prepared.report.source.official);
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
        .expect("确认安装隔离快照插件");
    drop(backend);

    // 以不含隔离市场的普通重启路径读取同一存储根，身份标记必须来自持久化记录。
    let production_market = MarketConfig::production(env.root_dir().join("plain-cache"));
    let restarted = PluginCenterBackend::open(
        env.paths(),
        ManagerConfig::default(),
        Arc::new(FakeLifecycle::default()),
        production_market,
    )
    .expect("非隔离市场重启后台");
    let raw = restarted
        .manager()
        .get_plugin("runba.calculator")
        .expect("持久化记录存在");
    assert_eq!(raw.summary.source.kind, SourceKind::MarketTest);
    assert!(!raw.summary.source.official);
    assert_eq!(raw.summary.id, "runba.calculator");
    assert_eq!(raw.summary.version, "1.0.0");
    let initial = restarted.initial_data();
    assert_eq!(initial.installed.len(), 1);
    assert_eq!(
        initial.installed[0].summary.source.kind,
        SourceKind::MarketTest
    );
    assert!(!initial.installed[0].summary.source.official);
    let mut controller = PluginCenterController::new(initial);
    controller.set_tab(runba_plugin_center::CenterTab::Installed);
    let entries = controller.visible_entries();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].test_source);
    assert!(!entries[0].official);
    assert!(!entries[0].local_only());

    // 原官方 ID 的本地导入边界不变：仍禁止本地包接管官方保留 ID。
    let spoof = nsh_package(
        "runba.calculator",
        "本地伪装计算稿纸",
        "9.9.9",
        "本地包不能接管官方保留 ID。",
        "Spoof",
        &["storage"],
        None,
    );
    let spoof_path = env.write_fixture("spoof-isolated.runba", &spoof);
    let error = restarted
        .prepare_local_import(&spoof_path, &cancel, &mut |_, _| {})
        .expect_err("本地包不得接管官方保留 ID");
    assert_eq!(error.code, "official-id-takeover");
}

/// 根 state.json 损坏、缺失或只剩根镜像时，仍恢复最后可验签目录与防回滚下限并拒绝低序号目录。
#[test]
fn corrupt_or_missing_root_state_recovers_rollback_floor_and_rejects_lower_sequence() {
    let env = TestEnv::new("p24k6-state-floor");
    let snapshot = LocalSnapshot::new(&env);
    let cancel = CancelToken::new();
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("写入 seq=1");
    snapshot.write_sequence(2);
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("写入 seq=2");
    drop(backend);

    // 根状态损坏但缓存代/根镜像可验签：恢复 seq=2 下限并保留目录。
    let state_path = env.cache_dir().join("state.json");
    fs::write(&state_path, b"{broken-state").expect("破坏根状态");
    snapshot.write_sequence(1);
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let initial = backend.initial_data();
    assert_eq!(initial.market.sequence, Some(2));
    assert_eq!(
        initial
            .catalog
            .as_ref()
            .expect("保留最后有效目录")
            .sequence(),
        2
    );
    assert!(
        initial
            .market
            .cache_error
            .as_deref()
            .is_some_and(|error| error.contains("防回滚下限") && error.contains("序号 2")),
        "必须给出状态恢复与防回滚下限提示"
    );
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("根状态损坏不得把低序号当首次安装接受");
    assert_eq!(error.code, "catalog-invalid");
    assert_eq!(backend.current_catalog().expect("保留 seq=2").sequence(), 2);
    assert_eq!(
        fs::read(&state_path).expect("根状态仍保留"),
        b"{broken-state"
    );
    snapshot.write_sequence(3);
    let outcome = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("高于下限的合法目录可恢复刷新");
    assert_eq!(outcome.sequence, 3);
    assert_eq!(cached_sequence(&env.cache_dir()), 3);
    drop(backend);

    // 根状态文件缺失：同样恢复下限并拒绝低序号。
    fs::remove_file(&state_path).expect("删除根状态");
    snapshot.write_sequence(1);
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let initial = backend.initial_data();
    assert_eq!(initial.market.sequence, Some(3));
    assert!(
        initial
            .market
            .cache_error
            .as_deref()
            .is_some_and(|error| error.contains("防回滚下限"))
    );
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("状态缺失不得接受旧序号");
    assert_eq!(error.code, "catalog-invalid");
    assert_eq!(backend.current_catalog().expect("保留 seq=3").sequence(), 3);
    drop(backend);

    // 只剩根 catalog/signature 时也可通过无状态验签恢复已知最低序号。
    fs::remove_dir_all(env.cache_dir().join("generations")).expect("移除代数目录");
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let initial = backend.initial_data();
    assert_eq!(initial.market.sequence, Some(3));
    assert!(initial.catalog.is_some());
    assert!(
        initial
            .market
            .cache_error
            .as_deref()
            .is_some_and(|error| error.contains("防回滚下限"))
    );
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("根镜像恢复的下限同样拒绝降序");
    assert_eq!(error.code, "catalog-invalid");
    snapshot.write_sequence(4);
    let outcome = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("合法更高序号可恢复刷新");
    assert_eq!(outcome.sequence, 4);
    assert_eq!(cached_sequence(&env.cache_dir()), 4);
}

/// 根状态损坏且没有任何可验签缓存时，刷新必须失败关闭而不是按首次安装放行。
#[test]
fn corrupt_state_without_verifiable_cache_blocks_refresh_instead_of_first_install() {
    let env = TestEnv::new("p24k6-state-blocked");
    let snapshot = LocalSnapshot::new(&env);
    let cancel = CancelToken::new();
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("写入 seq=1");
    drop(backend);
    let cache_dir = env.cache_dir();
    fs::write(cache_dir.join("state.json"), b"{broken-state").expect("破坏根状态");
    fs::write(cache_dir.join("catalog.json"), b"corrupted catalog").expect("破坏根目录镜像");
    fs::remove_dir_all(cache_dir.join("generations")).expect("移除可验签缓存代");
    let backend = snapshot.open_backend(&env, Arc::new(FakeLifecycle::default()));
    let initial = backend.initial_data();
    assert!(initial.catalog.is_none());
    assert!(
        initial
            .market
            .cache_error
            .as_deref()
            .is_some_and(|error| error.contains("无法建立防回滚下限")),
        "必须明确提示无法建立防回滚下限"
    );
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("无下限时刷新必须失败关闭");
    assert_eq!(error.code, "cache-invalid");
    assert!(backend.current_catalog().is_none());
    assert_eq!(
        fs::read(cache_dir.join("state.json")).expect("损坏状态原件保留"),
        b"{broken-state"
    );
}
