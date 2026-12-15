// @author kongweiguang

//! P24k3 真实跨仓验收：显式读取 sibling `runba-plugins/dist` 官方报告与六包产物。
//!
//! 本文件中的用例全部标记 `#[ignore]`，默认普通测试不会访问 sibling 仓；只有显式运行
//! `cargo test -p runba-plugin-center --test p24_market_cross_repo -- --ignored` 才执行。
//! 输入目录缺失或不完整时直接以中文断言失败，提示需准备真实产物或显式设置参考目录环境变量。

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
use support::{FakeLifecycle, TestEnv, TestMarket, sha256_bytes};

/// 主仓相对官方插件仓只读参考报告目录的位置。
const OFFICIAL_REPORT_REL: &str = "../../../runba-plugins/dist/reports/official-market";
/// 主仓相对官方插件仓真实包目录的位置。
const OFFICIAL_ARTIFACTS_REL: &str = "../../../runba-plugins/dist/artifacts";

/// 解析显式跨仓参考目录：优先使用环境变量，否则使用主仓同级默认路径。
fn reference_dir(env_name: &str, relative: &str) -> PathBuf {
    if let Some(value) = std::env::var_os(env_name).filter(|value| !value.is_empty()) {
        return PathBuf::from(value);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// 把官方报告文件与六个真实 `.runba` 包复制到隔离工作区，形成隔离快照所需根。
///
/// 原始产物目录可保留旧版。只按 P03 目录选取本次六包，验签仍由后台完成。
fn copy_official_snapshot(env: &TestEnv) -> PathBuf {
    let report_dir = reference_dir("RUNBA_OFFICIAL_MARKET_REPORT_DIR", OFFICIAL_REPORT_REL);
    let artifacts_dir = reference_dir(
        "RUNBA_OFFICIAL_MARKET_ARTIFACTS_DIR",
        OFFICIAL_ARTIFACTS_REL,
    );
    assert!(
        report_dir.is_dir(),
        "缺少官方市场参考目录 {}；真实跨仓验收需准备 ../runba-plugins/dist 产物，或设置 RUNBA_OFFICIAL_MARKET_REPORT_DIR",
        report_dir.display()
    );
    assert!(
        artifacts_dir.is_dir(),
        "缺少官方包参考目录 {}；真实跨仓验收需准备 ../runba-plugins/dist 产物，或设置 RUNBA_OFFICIAL_MARKET_ARTIFACTS_DIR",
        artifacts_dir.display()
    );
    let snapshot = env.root_dir().join("official-snapshot");
    fs::create_dir_all(snapshot.join("artifacts")).expect("创建隔离快照 artifacts 目录");
    for name in ["catalog.json", "catalog.json.minisig", "public-key.txt"] {
        let source = report_dir.join(name);
        assert!(
            source.is_file(),
            "缺少官方市场参考文件 {}；无法执行真实跨仓验收",
            source.display()
        );
        fs::copy(&source, snapshot.join(name)).expect("复制官方市场参考文件");
    }
    let catalog = runba_contracts::decode_catalog(
        &fs::read(snapshot.join("catalog.json")).expect("读取官方目录"),
    )
    .expect("验证 P03 目录结构、排序和版本");
    assert_eq!(catalog.plugins.len(), 6);
    for plugin in catalog.plugins {
        let version = plugin.versions.first().expect("目录缺少可安装版本");
        let name = format!("{}-{}.runba", plugin.id.as_str(), version.version.as_str());
        fs::copy(
            artifacts_dir.join(&name),
            snapshot.join("artifacts").join(&name),
        )
        .unwrap_or_else(|error| panic!("复制官方包 {name} 失败：{error}"));
    }
    snapshot
}

/// 递归收集目录内文件相对路径与 SHA-256，用于验证测试快照未被缓存或安装流程改写。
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

/// 读取缓存状态中的最后有效目录序号。
fn cached_sequence(cache_dir: &Path) -> u64 {
    let bytes = fs::read(cache_dir.join("state.json")).expect("读取缓存状态");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("解析缓存状态");
    value["lastSequence"].as_u64().expect("缓存序号")
}

/// 统计下载临时文件数量，用于断言摘要失败或确认后没有残留包。
fn download_count(env: &TestEnv) -> usize {
    fs::read_dir(env.downloads_dir())
        .map(|entries| entries.flatten().count())
        .unwrap_or(0)
}

/// 新试用快照必须越过已缓存的首版序号，并保持六款真实包的非官方测试来源。
#[test]
#[ignore = "显式真实跨仓验收：读取 ../runba-plugins/dist 参考产物，使用 -- --ignored 运行"]
fn isolated_snapshot_real_official_market_installs_all_six_plugins() {
    let env = TestEnv::new("p24k3-official-real");
    let snapshot_dir = copy_official_snapshot(&env);
    let before = snapshot_fingerprint(&snapshot_dir);
    let report_dir = reference_dir("RUNBA_OFFICIAL_MARKET_REPORT_DIR", OFFICIAL_REPORT_REL);
    let expected_bytes =
        fs::read(report_dir.join("expected.json")).expect("读取官方 expected.json");
    let expected: serde_json::Value =
        serde_json::from_slice(&expected_bytes).expect("解析官方 expected.json");

    let market = MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot_dir)
        .expect("组装隔离快照市场配置");
    assert!(market.is_configured());
    assert_eq!(market.source_kind(), MarketSourceKind::IsolatedSnapshot);
    assert_eq!(
        market.source_host().as_deref(),
        Some("snapshot.runba.invalid"),
        "隔离快照入口必须是本地虚拟主机而不是公网正式站"
    );
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend =
        PluginCenterBackend::open(env.paths(), ManagerConfig::default(), lifecycle, market)
            .expect("打开插件中心后台");
    let cancel = CancelToken::new();
    let outcome = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("刷新真实官方签名快照");
    assert_eq!(outcome.sequence, 2);
    assert_eq!(outcome.sequence, expected["sequence"].as_u64().unwrap_or(0));
    assert_eq!(
        outcome.key_id_hex,
        expected["keyIdHex"].as_str().expect("期望 keyIdHex")
    );
    let verified = backend.current_catalog().expect("应保留已验证目录快照");
    assert_eq!(
        verified.digest_hex(),
        expected["catalogSha256"].as_str().expect("期望目录摘要")
    );
    assert_eq!(verified.catalog().plugins.len(), 6);

    let install_targets: Vec<(String, String, String)> = verified
        .catalog()
        .plugins
        .iter()
        .map(|plugin| {
            let version = plugin.versions.first().expect("官方插件至少有一个版本");
            (
                plugin.id.as_str().to_owned(),
                version.version.as_str().to_owned(),
                version.download.sha256.as_str().to_owned(),
            )
        })
        .collect();
    assert_eq!(install_targets.len(), 6);

    for (plugin_id, version, expected_sha) in &install_targets {
        let prepared = backend
            .prepare_market_install(plugin_id, version, &cancel, &mut |_, _| {})
            .unwrap_or_else(|error| panic!("{plugin_id} 市场预检失败：{error:?}"));
        assert!(!prepared.local, "{plugin_id} 必须走市场来源而非本地导入");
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
                .any(|warning| warning.contains("隔离测试快照来源")),
            "{plugin_id} 预检报告必须明确提示隔离测试来源"
        );
        assert_eq!(
            prepared.report.source.publisher_id.as_deref(),
            Some("runba")
        );
        assert_eq!(
            prepared.report.source.catalog_sequence,
            Some(outcome.sequence)
        );
        assert_eq!(&prepared.report.package.sha256, expected_sha);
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
            .unwrap_or_else(|error| panic!("{plugin_id} 确认安装失败：{error:?}"));
        assert_eq!(&confirmed.receipt.plugin_id, plugin_id);
        assert_eq!(&confirmed.receipt.version, version);
        assert_eq!(confirmed.receipt.state, PluginState::Active);
        assert!(!confirmed.receipt.source.official);
        assert_eq!(confirmed.receipt.source.kind, SourceKind::MarketTest);
        assert_eq!(download_count(&env), 0, "{plugin_id} 确认后临时包应清理");
    }
    let installed = backend.installed_snapshot();
    assert_eq!(installed.installed.len(), 6);
    assert!(
        installed
            .installed
            .iter()
            .all(|details| !details.summary.source.official)
    );
    let mut controller = PluginCenterController::new(backend.initial_data());
    let entries = controller.entries();
    assert_eq!(entries.len(), 6);
    assert!(
        entries
            .iter()
            .all(|entry| entry.test_source && !entry.official)
    );
    assert!(controller.state().market.is_isolated_snapshot());
    controller.set_tab(runba_plugin_center::CenterTab::Installed);
    assert_eq!(controller.visible_entries().len(), 6);
    assert_eq!(
        snapshot_fingerprint(&snapshot_dir),
        before,
        "隔离快照目录必须保持只读，不得被缓存或下载写入"
    );
}

/// 对已验签的新目录注入坏签名、旧序号与错误摘要，确认缓存和包校验没有随升级放宽。
#[test]
#[ignore = "显式真实跨仓验收：读取 ../runba-plugins/dist 参考产物，使用 -- --ignored 运行"]
fn isolated_snapshot_rejects_bad_signature_rollback_and_wrong_digest() {
    let env = TestEnv::new("p24k3-official-reject");
    let snapshot_dir = copy_official_snapshot(&env);
    let catalog_path = snapshot_dir.join("catalog.json");
    let signature_path = snapshot_dir.join("catalog.json.minisig");
    let catalog = runba_contracts::decode_catalog(&fs::read(&catalog_path).expect("读取目录"))
        .expect("解析官方目录");
    let calculator = catalog
        .plugins
        .iter()
        .find(|plugin| plugin.id.as_str() == "runba.calculator")
        .expect("缺少计算稿纸");
    let version = calculator.versions[0].version.as_str();
    let artifact_path = snapshot_dir
        .join("artifacts")
        .join(format!("runba.calculator-{version}.runba"));
    let original_catalog = fs::read(&catalog_path).expect("读取原始目录");
    let original_signature = fs::read(&signature_path).expect("读取原始签名");
    let original_artifact = fs::read(&artifact_path).expect("读取原始计算稿纸包");

    let market =
        MarketConfig::isolated_snapshot(&env.cache_dir(), &snapshot_dir).expect("构造隔离快照配置");
    let lifecycle = Arc::new(FakeLifecycle::default());
    let backend =
        PluginCenterBackend::open(env.paths(), ManagerConfig::default(), lifecycle, market)
            .expect("打开后台");
    let cancel = CancelToken::new();
    let outcome = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect("首次刷新真实快照");
    let cached_catalog = fs::read(env.cache_dir().join("catalog.json")).expect("读取缓存目录");

    // 坏签名：只改目录字节不改签名，必须拒绝且不写缓存、不推进内存快照。
    let mut tampered_catalog = original_catalog.clone();
    let last_index = tampered_catalog.len() - 2;
    tampered_catalog[last_index] ^= 0x01;
    fs::write(&catalog_path, &tampered_catalog).expect("写入篡改目录");
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("坏签名必须拒绝");
    assert_eq!(error.code, "catalog-invalid");
    assert_eq!(
        backend.current_catalog().expect("保留旧快照").sequence(),
        outcome.sequence
    );
    assert_eq!(download_count(&env), 0);
    assert_eq!(
        fs::read(env.cache_dir().join("catalog.json")).expect("缓存目录未被覆盖"),
        cached_catalog
    );
    assert_eq!(cached_sequence(&env.cache_dir()), outcome.sequence);
    assert!(backend.market_status().refresh_error.is_some());

    // 用原测试签名器构造合法低序号，排除因签名无效而误判为拒绝回退。
    let signer = TestMarket::new(16);
    assert_eq!(
        signer.key_ring.entries()[0].key_id_hex(),
        "D5BE4E41EF38FB79",
        "测试签名器必须与官方快照公钥一致"
    );
    let mut catalog_value: serde_json::Value =
        serde_json::from_slice(&original_catalog).expect("解析原始目录");
    catalog_value["sequence"] = serde_json::json!(1);
    let older = serde_json::to_vec(&catalog_value).expect("序列化旧序号目录");
    fs::write(&catalog_path, &older).expect("写入旧序号目录");
    fs::write(&signature_path, signer.sign_catalog(&older, 1)).expect("写入旧序号签名");
    let error = backend
        .refresh_catalog(&cancel, &mut |_, _| {})
        .expect_err("序号降序必须拒绝");
    assert_eq!(error.code, "catalog-invalid");
    assert_eq!(
        backend.current_catalog().expect("保留新快照").sequence(),
        outcome.sequence
    );
    assert_eq!(cached_sequence(&env.cache_dir()), outcome.sequence);
    fs::write(&catalog_path, &original_catalog).expect("恢复原始目录");
    fs::write(&signature_path, &original_signature).expect("恢复原始签名");

    // 错误摘要：替换为同长度篡改包，下载复核必须失败且清理临时文件。
    let mut corrupted_artifact = original_artifact.clone();
    corrupted_artifact[0] ^= 0x01;
    assert_eq!(corrupted_artifact.len(), original_artifact.len());
    fs::write(&artifact_path, &corrupted_artifact).expect("写入同长度篡改包");
    let error = backend
        .prepare_market_install("runba.calculator", version, &cancel, &mut |_, _| {})
        .expect_err("包摘要不符必须拒绝");
    assert_eq!(error.code, "package-digest-mismatch");
    assert_eq!(download_count(&env), 0, "摘要失败后不得残留临时包");
    assert!(backend.installed_snapshot().installed.is_empty());

    // 恢复原始包后同一隔离配置应重新通过预检，丢弃预检也清理临时文件。
    fs::write(&artifact_path, &original_artifact).expect("恢复原始包");
    let prepared = backend
        .prepare_market_install("runba.calculator", version, &cancel, &mut |_, _| {})
        .expect("恢复原始包后预检成功");
    assert!(!prepared.report.source.official);
    assert!(
        prepared
            .report
            .warnings
            .iter()
            .any(|warning| warning.contains("隔离测试快照来源"))
    );
    assert_eq!(
        prepared.report.source.catalog_sequence,
        Some(outcome.sequence)
    );
    backend.discard_preflight(&prepared.report.preflight_id);
    assert_eq!(download_count(&env), 0);
}
