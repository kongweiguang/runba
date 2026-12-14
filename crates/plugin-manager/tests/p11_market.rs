// @author kongweiguang

//! P11 可信市场目录验签、来源绑定、官方 ID 与包摘要复核集成测试。

mod common;

use std::sync::Arc;

use common::{
    FakeLifecycle, TestEnv, TestMarket, assert_kind, catalog_json, catalog_plugin, catalog_version,
    nsh_package, official_calculator_package, sha256_bytes,
};
use runba_plugin_manager::{
    InstallApproval, ManagerConfig, ManagerErrorKind, PackageSource, PluginState, SourceKind,
    VerifiedCatalogSnapshot, verify_catalog_snapshot,
};

/// 用真实 Ed25519 密钥与四行 minisign 兼容签名生成已验证快照，并断言幂等/回退与篡改拒绝。
#[test]
fn signed_catalog_verification_enforces_signature_and_sequence() {
    let market = TestMarket::new(11);
    let package = nsh_package(
        "com.example.market",
        "1.0.0",
        &["storage", "network:api.example.com"],
    );
    let sha = sha256_bytes(&package);
    let size = package.len();
    let catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example Publisher",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["network:api.example.com", "storage"],
                &sha,
                size,
                false,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 1);
    let accepted = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("合法目录验签成功");
    assert!(!accepted.idempotent);
    assert_eq!(accepted.next_state.last_sequence(), 1);
    assert_eq!(
        accepted.next_state.last_digest_hex(),
        sha256_bytes(&catalog)
    );
    let snapshot: VerifiedCatalogSnapshot = accepted.snapshot.clone();
    assert_eq!(snapshot.sequence(), 1);
    assert_eq!(snapshot.digest_hex(), sha256_bytes(&catalog));
    assert_eq!(snapshot.catalog().plugins.len(), 1);
    assert!(
        snapshot
            .find_version("com.example.market", "1.0.0")
            .is_some()
    );
    assert!(
        snapshot
            .find_version("com.example.market", "2.0.0")
            .is_none()
    );

    // 同序同字节幂等接受。
    let again = verify_catalog_snapshot(
        &catalog,
        &signature,
        &market.key_ring,
        Some(&accepted.next_state),
    )
    .expect("幂等接受");
    assert!(again.idempotent);
    assert_eq!(again.next_state, accepted.next_state);

    // 篡改目录字节、篡改签名文本、错误密钥环全部拒绝。
    let mut tampered = catalog.clone();
    let last = tampered.len() - 1;
    tampered[last] = if tampered[last] == b'}' { b' ' } else { b'}' };
    assert_kind(
        verify_catalog_snapshot(&tampered, &signature, &market.key_ring, None),
        ManagerErrorKind::CatalogInvalid,
    );
    let bad_signature = signature.replacen("\ntrusted comment: ", "\ntrusted comment: X", 1);
    assert_kind(
        verify_catalog_snapshot(&catalog, &bad_signature, &market.key_ring, None),
        ManagerErrorKind::CatalogInvalid,
    );
    let other_market = TestMarket::new(12);
    assert_kind(
        verify_catalog_snapshot(&catalog, &signature, &other_market.key_ring, None),
        ManagerErrorKind::CatalogInvalid,
    );

    // 序号回退与同序不同字节拒绝：先用 seq=2 构造状态，再验证 seq=1。
    let catalog2 = catalog_json(
        2,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example Publisher",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["network:api.example.com", "storage"],
                &sha,
                size,
                false,
            )],
        )],
    );
    let signature2 = market.sign_catalog(&catalog2, 2);
    let accepted2 = verify_catalog_snapshot(&catalog2, &signature2, &market.key_ring, None)
        .expect("seq=2 验签成功");
    assert_eq!(accepted2.next_state.last_sequence(), 2);
    assert_kind(
        verify_catalog_snapshot(
            &catalog,
            &signature,
            &market.key_ring,
            Some(&accepted2.next_state),
        ),
        ManagerErrorKind::CatalogInvalid,
    );

    // 签名合法但目录语义不合法（未按 ID 排序的两个插件）仍须被契约拒绝。
    let invalid_catalog = catalog_json(
        3,
        vec![
            catalog_plugin(
                "z.example.b",
                "example",
                "E",
                vec![catalog_version("1.0.0", "nsh", &[], &sha, size, false)],
            ),
            catalog_plugin(
                "a.example.a",
                "example",
                "E",
                vec![catalog_version("1.0.0", "nsh", &[], &sha, size, false)],
            ),
        ],
    );
    let invalid_signature = market.sign_catalog(&invalid_catalog, 3);
    assert_kind(
        verify_catalog_snapshot(&invalid_catalog, &invalid_signature, &market.key_ring, None),
        ManagerErrorKind::CatalogInvalid,
    );
}

/// 市场来源预检与确认：绑定可信目录序号/摘要与包摘要，官方发布者通过，本地不能接管官方 ID。
#[test]
fn market_preflight_binds_catalog_source_and_blocks_official_takeover() {
    let env = TestEnv::new("p11-market");
    let market = TestMarket::new(21);
    let manager = env.manager();

    // 普通第三方市场包。
    let package = nsh_package("com.example.market", "1.0.0", &["storage"]);
    let path = env.write_package("market-1.0.0.runba", &package);
    let sha = sha256_bytes(&package);
    let catalog = catalog_json(
        4,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example Publisher",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["storage"],
                &sha,
                package.len(),
                false,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 4);
    let accepted = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("目录验签成功");
    let snapshot = accepted.snapshot.clone();
    let report = manager
        .preflight(PackageSource::market(&path, snapshot))
        .expect("市场预检成功");
    assert_eq!(report.source.kind, SourceKind::Market);
    assert!(!report.source.official);
    assert_eq!(report.source.publisher_id.as_deref(), Some("example"));
    assert_eq!(
        report.source.publisher_name.as_deref(),
        Some("Example Publisher")
    );
    assert_eq!(report.source.catalog_sequence, Some(4));
    assert_eq!(
        report.source.catalog_digest.as_deref(),
        Some(sha256_bytes(&catalog).as_str())
    );
    assert_eq!(report.source.download_sha256.as_deref(), Some(sha.as_str()));
    assert_eq!(report.source.download_size, Some(package.len() as u64));
    assert_eq!(report.source.origin, "com.example.market@1.0.0");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("市场包安装成功");
    assert_eq!(receipt.state, PluginState::Active);
    assert_eq!(receipt.source.kind, SourceKind::Market);
    let details = manager.get_plugin("com.example.market").expect("读取插件");
    assert_eq!(details.summary.source.catalog_sequence, Some(4));

    // 官方 calculator：可信目录中官方发布者提供可以安装。
    let official_pkg = official_calculator_package("1.0.0");
    let official_path = env.write_package("market-official.runba", &official_pkg);
    let official_sha = sha256_bytes(&official_pkg);
    let official_catalog = catalog_json(
        5,
        vec![catalog_plugin(
            "runba.calculator",
            "runba",
            "Runba",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["clipboard.write", "storage"],
                &official_sha,
                official_pkg.len(),
                false,
            )],
        )],
    );
    let official_signature = market.sign_catalog(&official_catalog, 5);
    let accepted = verify_catalog_snapshot(
        &official_catalog,
        &official_signature,
        &market.key_ring,
        None,
    )
    .expect("官方目录验签成功");
    let report = manager
        .preflight(PackageSource::market(
            &official_path,
            accepted.snapshot.clone(),
        ))
        .expect("官方市场包预检成功");
    assert!(report.source.official);
    assert_eq!(report.source.publisher_id.as_deref(), Some("runba"));
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("官方市场包安装成功");
    assert!(receipt.source.official);
    assert_eq!(receipt.version, "1.0.0");

    // 已由官方市场安装后，本地文件即使同版本/新版本也不能接管该 ID。
    let local_official_path = env.write_package(
        "local-official-v2.runba",
        &official_calculator_package("2.0.0"),
    );
    let error = assert_kind(
        manager.preflight(PackageSource::local(&local_official_path)),
        ManagerErrorKind::OfficialIdTakeover,
    );
    assert_eq!(error.plugin_id(), Some("runba.calculator"));

    // 非官方发布者在可信目录中声明官方保留 ID 也被拒绝。
    let rogue_catalog = catalog_json(
        6,
        vec![catalog_plugin(
            "runba.calculator",
            "evil",
            "Evil Publisher",
            vec![catalog_version(
                "2.0.0",
                "nsh",
                &["clipboard.write", "storage"],
                &sha256_bytes(&official_calculator_package("2.0.0")),
                official_calculator_package("2.0.0").len(),
                false,
            )],
        )],
    );
    let rogue_signature = market.sign_catalog(&rogue_catalog, 6);
    let accepted =
        verify_catalog_snapshot(&rogue_catalog, &rogue_signature, &market.key_ring, None)
            .expect("恶意目录签名格式合法");
    let rogue_path = env.write_package(
        "rogue-official.runba",
        &official_calculator_package("2.0.0"),
    );
    assert_kind(
        manager.preflight(PackageSource::market(&rogue_path, accepted.snapshot)),
        ManagerErrorKind::OfficialIdTakeover,
    );

    // 自定义官方保留 ID：任何发布者（含可信目录别名）都不能绕过本地保护，目录非官方发布者也被拒。
    let custom_config = ManagerConfig {
        official_plugin_ids: {
            let mut ids = env.config().official_plugin_ids;
            ids.insert("com.example.reserved".to_owned());
            ids
        },
        ..env.config()
    };
    let custom_manager = env.manager_with(custom_config, Arc::new(FakeLifecycle::default()));
    let reserved = nsh_package("com.example.reserved", "1.0.0", &["storage"]);
    let reserved_path = env.write_package("reserved-market.runba", &reserved);
    let reserved_catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.reserved",
            "other",
            "Other",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["storage"],
                &sha256_bytes(&reserved),
                reserved.len(),
                false,
            )],
        )],
    );
    let reserved_signature = market.sign_catalog(&reserved_catalog, 1);
    let accepted = verify_catalog_snapshot(
        &reserved_catalog,
        &reserved_signature,
        &market.key_ring,
        None,
    )
    .expect("目录验签成功");
    assert_kind(
        custom_manager.preflight(PackageSource::market(&reserved_path, accepted.snapshot)),
        ManagerErrorKind::OfficialIdTakeover,
    );
    let _ = manager;
}

/// 市场预检必须拒绝摘要/大小/权限/运行时/版本/撤回状态不一致，并在确认时复核来源文件和快照绑定。
#[test]
fn market_preflight_rejects_mismatched_catalog_and_rechecks_confirm() {
    let env = TestEnv::new("p11-market-mismatch");
    let market = TestMarket::new(31);
    let manager = env.manager();
    let package = nsh_package(
        "com.example.market",
        "1.0.0",
        &["storage", "network:api.example.com"],
    );
    let sha = sha256_bytes(&package);
    let size = package.len();

    // 摘要不一致。
    let wrong_sha = "0".repeat(64);
    let catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["network:api.example.com", "storage"],
                &wrong_sha,
                size,
                false,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 1);
    let snapshot = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("目录合法")
        .snapshot;
    let path = env.write_package("mismatch-sha.runba", &package);
    assert_kind(
        manager.preflight(PackageSource::market(&path, snapshot)),
        ManagerErrorKind::PackageDigestMismatch,
    );

    // 大小不一致。
    let catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["network:api.example.com", "storage"],
                &sha,
                size + 1,
                false,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 1);
    let snapshot = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("目录合法")
        .snapshot;
    assert_kind(
        manager.preflight(PackageSource::market(&path, snapshot)),
        ManagerErrorKind::PackageDigestMismatch,
    );

    // 权限少报：目录与清单权限集合必须一致。
    let catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["storage"],
                &sha,
                size,
                false,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 1);
    let snapshot = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("目录自身合法")
        .snapshot;
    assert_kind(
        manager.preflight(PackageSource::market(&path, snapshot)),
        ManagerErrorKind::CatalogMismatch,
    );

    // 运行时不一致。
    let catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example",
            vec![catalog_version(
                "1.0.0",
                "script",
                &["network:api.example.com", "storage"],
                &sha,
                size,
                false,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 1);
    let snapshot = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("目录自身合法")
        .snapshot;
    assert_kind(
        manager.preflight(PackageSource::market(&path, snapshot)),
        ManagerErrorKind::CatalogMismatch,
    );

    // 版本未登记。
    let catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example",
            vec![catalog_version(
                "2.0.0",
                "nsh",
                &["network:api.example.com", "storage"],
                &sha,
                size,
                false,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 1);
    let snapshot = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("目录自身合法")
        .snapshot;
    assert_kind(
        manager.preflight(PackageSource::market(&path, snapshot)),
        ManagerErrorKind::CatalogMismatch,
    );

    // 插件 ID 未登记。
    let catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.other",
            "example",
            "Example",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["network:api.example.com", "storage"],
                &sha,
                size,
                false,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 1);
    let snapshot = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("目录自身合法")
        .snapshot;
    assert_kind(
        manager.preflight(PackageSource::market(&path, snapshot)),
        ManagerErrorKind::CatalogMismatch,
    );

    // 撤回版本禁止新装。
    let catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["network:api.example.com", "storage"],
                &sha,
                size,
                true,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 1);
    let snapshot = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("目录自身合法")
        .snapshot;
    assert_kind(
        manager.preflight(PackageSource::market(&path, snapshot)),
        ManagerErrorKind::VersionYanked,
    );

    // 正确的市场预检后替换文件内容，确认必须返回 PreflightStale。
    let catalog = catalog_json(
        1,
        vec![catalog_plugin(
            "com.example.market",
            "example",
            "Example",
            vec![catalog_version(
                "1.0.0",
                "nsh",
                &["network:api.example.com", "storage"],
                &sha,
                size,
                false,
            )],
        )],
    );
    let signature = market.sign_catalog(&catalog, 1);
    let snapshot = verify_catalog_snapshot(&catalog, &signature, &market.key_ring, None)
        .expect("目录合法")
        .snapshot;
    let report = manager
        .preflight(PackageSource::market(&path, snapshot.clone()))
        .expect("市场预检成功");
    let mut changed = package.clone();
    changed.push(0);
    std::fs::write(&path, &changed).expect("替换包文件");
    assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::PreflightStale,
    );
    // 换回同一份包也必须重新预检，旧令牌已失效。
    std::fs::write(&path, &package).expect("恢复包文件");
    assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::PreflightNotFound,
    );
    let _ = snapshot;
}
