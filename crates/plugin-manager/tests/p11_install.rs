// @author kongweiguang

//! P11 预检、安装、权限差异、确认复核与 ZIP 安全边界集成测试。

mod common;

use std::sync::Arc;

use common::{
    FakeLifecycle, TestEnv, ZipEntry, assert_kind, build_raw_zip, build_zip, nsh_manifest,
    nsh_package, script_manifest, script_package, sha256_bytes,
};
use runba_contracts::{PermissionGrant, PermissionMediation};
use runba_plugin_manager::{
    InstallApproval, ManagerConfig, ManagerErrorKind, PackageSource, PluginState, SourceKind,
};

/// 验证真实包预检展示真实权限与差异，确认需完整权限列表，安装后可查询、授权并跨重启持久化。
#[test]
fn preflight_install_persists_permissions_and_runtime_descriptor() {
    let env = TestEnv::new("p11-install");
    assert_eq!(env.config().host_version, "0.1.0");
    let manager = env.manager();
    let package = nsh_package(
        "com.example.demo",
        "0.1.0",
        &[
            "storage",
            "clipboard.write",
            "clipboard.read",
            "network:api.example.com",
        ],
    );
    let path = env.write_package("demo-0.1.0.runba", &package);

    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检成功");
    assert_eq!(report.manifest.id.as_str(), "com.example.demo");
    assert_eq!(report.manifest.min_host_version.as_str(), "0.1.0");
    assert_eq!(report.source.kind, SourceKind::Local);
    assert!(!report.source.official);
    assert_eq!(report.source.origin, "demo-0.1.0.runba");
    assert_eq!(report.package.sha256, sha256_bytes(&package));
    assert_eq!(report.package.size, package.len() as u64);
    assert_eq!(report.package.file_count, 6);
    assert!(report.existing.is_none());
    assert_eq!(report.required_approval.len(), 4);
    assert_eq!(report.permission_diff.added, report.required_approval);
    assert!(report.permission_diff.removed.is_empty());
    assert!(report.permission_diff.unchanged.is_empty());
    let read = report
        .permissions
        .iter()
        .find(|item| item.permission == "clipboard.read")
        .expect("包含 clipboard.read 说明");
    assert_eq!(read.grant, PermissionGrant::Runtime);
    assert_eq!(read.mediation, PermissionMediation::Host);
    assert!(!read.description.is_empty());
    let storage = report
        .permissions
        .iter()
        .find(|item| item.permission == "storage")
        .expect("包含 storage 说明");
    assert_eq!(storage.grant, PermissionGrant::Install);
    let network = report
        .permissions
        .iter()
        .find(|item| item.permission == "network:api.example.com")
        .expect("包含 network 说明");
    assert_eq!(network.base, "network");
    assert_eq!(network.argument.as_deref(), Some("api.example.com"));

    // 权限列表不完整时拒绝但保留预检令牌，修正后仍可确认。
    let incomplete = InstallApproval {
        approved_permissions: vec![
            "storage".to_owned(),
            "clipboard.write".to_owned(),
            "clipboard.read".to_owned(),
        ],
    };
    assert_kind(
        manager.confirm_install(&report.preflight_id, &incomplete),
        ManagerErrorKind::PermissionsNotApproved,
    );
    let extra = InstallApproval {
        approved_permissions: vec![
            "storage".to_owned(),
            "clipboard.write".to_owned(),
            "clipboard.read".to_owned(),
            "network:api.example.com".to_owned(),
            "window".to_owned(),
        ],
    };
    assert_kind(
        manager.confirm_install(&report.preflight_id, &extra),
        ManagerErrorKind::PermissionsNotApproved,
    );

    let approval = InstallApproval::all(&report.manifest);
    let receipt = manager
        .confirm_install(&report.preflight_id, &approval)
        .expect("确认安装成功");
    assert_eq!(receipt.plugin_id, "com.example.demo");
    assert_eq!(receipt.version, "0.1.0");
    assert_eq!(receipt.previous_version, None);
    assert_eq!(receipt.state, PluginState::Active);
    assert!(receipt.health_checked);
    assert!(receipt.install_dir.join("plugin.json").is_file());
    assert!(receipt.install_dir.join("dist/view.js").is_file());
    assert!(receipt.install_dir.join("dist/instant.js").is_file());
    assert_eq!(
        receipt.authorization.effective_granted,
        vec![
            "clipboard.write".to_owned(),
            "network:api.example.com".to_owned(),
            "storage".to_owned()
        ]
    );

    // 令牌一次性使用，重复确认返回未找到。
    assert_kind(
        manager.confirm_install(&report.preflight_id, &approval),
        ManagerErrorKind::PreflightNotFound,
    );

    let commands = manager.active_commands();
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0].stable_key, "com.example.demo:view");
    assert_eq!(commands[1].stable_key, "com.example.demo:instant");
    assert_eq!(commands[1].mode, runba_contracts::CommandMode::Instant);
    assert_eq!(
        manager
            .registered_commands("com.example.demo")
            .expect("查询命令")
            .len(),
        2
    );

    let runtime = manager
        .resolve_plugin_runtime("com.example.demo")
        .expect("获取运行时描述符");
    assert_eq!(
        runtime.settings_namespace,
        "plugin-settings:com.example.demo"
    );
    assert_eq!(runtime.storage_namespace, "plugin:com.example.demo");
    assert!(runtime.entry_path.expect("entry 路径").is_file());
    assert!(
        runtime
            .instant_entry_path
            .expect("instantEntry 路径")
            .is_file()
    );
    assert!(runtime.icon_path.expect("icon 路径").is_file());
    assert_eq!(runtime.source.kind, SourceKind::Local);

    assert!(manager.has_permission("com.example.demo", "storage"));
    assert!(manager.has_permission("com.example.demo", "clipboard.write"));
    assert!(!manager.has_permission("com.example.demo", "clipboard.read"));
    assert!(manager.has_permission("com.example.demo", "network:api.example.com"));
    assert!(manager.has_network_permission("com.example.demo", "api.example.com"));
    assert!(!manager.has_network_permission("com.example.demo", "evil.example.com"));
    assert!(!manager.has_permission("missing.plugin", "storage"));

    // 运行时权限首次使用授权；显式撤销后立即阻塞并停止实例。
    let granted = manager
        .grant_permission("com.example.demo", "clipboard.read")
        .expect("首次使用授权");
    assert!(granted.has_permission("clipboard.read"));
    assert!(manager.has_permission("com.example.demo", "clipboard.read"));
    let revoked = manager
        .revoke_permission("com.example.demo", "network:api.example.com")
        .expect("撤销权限");
    assert!(
        revoked
            .revoked
            .contains(&"network:api.example.com".to_owned())
    );
    assert!(!manager.has_permission("com.example.demo", "network:api.example.com"));
    assert!(!manager.has_network_permission("com.example.demo", "api.example.com"));
    assert_kind(
        manager.revoke_permission("com.example.demo", "window"),
        ManagerErrorKind::PermissionNotDeclared,
    );
    let regranted = manager
        .grant_permission("com.example.demo", "network:api.example.com")
        .expect("重新授权");
    assert!(
        !regranted
            .revoked
            .contains(&"network:api.example.com".to_owned())
    );
    assert!(manager.has_permission("com.example.demo", "network:api.example.com"));
    drop(manager);

    // 重新打开确认授权、命令和活动版本已持久化。
    let reopened = env.manager();
    let details = reopened
        .get_plugin("com.example.demo")
        .expect("读取已安装插件");
    assert_eq!(details.summary.state, PluginState::Active);
    assert_eq!(details.summary.version, "0.1.0");
    assert!(details.summary.last_failure.is_none());
    assert!(reopened.has_permission("com.example.demo", "clipboard.read"));
    assert!(reopened.has_permission("com.example.demo", "storage"));
    assert_eq!(reopened.active_commands().len(), 2);
    let data = reopened
        .ensure_plugin_data_dir("com.example.demo")
        .expect("创建独立数据目录");
    assert_eq!(
        data,
        reopened
            .plugin_data_dir("com.example.demo")
            .expect("数据路径")
    );
    assert!(data.is_dir());
}

/// 验证 nsh 的 entry/instantEntry 规则、平台与宿主版本兼容性检查在预检阶段生效。
#[test]
fn preflight_enforces_manifest_entries_platform_and_host_version() {
    let env = TestEnv::new("p11-compat");
    let manager = env.manager();

    // 合法 nsh 包（独立入口与图标齐全）应通过预检。
    let valid = nsh_package("com.example.nsh", "1.0.0", &["storage"]);
    let path = env.write_package("nsh-ok.runba", &valid);
    manager
        .preflight(PackageSource::local(&path))
        .expect("nsh 预检通过");

    // 清单声明 instantEntry 但包内缺文件。
    let manifest = nsh_manifest("com.example.nsh", "1.0.0", &[]);
    let missing = build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/view.js", b"view"),
        ZipEntry::File("icon.png", common::PNG_BYTES),
    ]);
    let path = env.write_package("nsh-missing-instant.runba", &missing);
    let error = assert_kind(
        manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::EntryMissing,
    );
    assert!(error.message().contains("instantEntry"));

    // 清单缺 entry 文件。
    let manifest = script_manifest("com.example.script", "1.0.0", &[]);
    let missing_entry = build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("README.md", b"readme"),
    ]);
    let path = env.write_package("script-missing-entry.runba", &missing_entry);
    assert_kind(
        manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::EntryMissing,
    );

    // nsh 有 instant 命令却省略 instantEntry：由 P03 contracts 语义校验拒绝。
    let mut manifest_value: serde_json::Value =
        serde_json::from_slice(&nsh_manifest("com.example.nsh", "1.0.0", &[])).expect("解析清单");
    manifest_value
        .as_object_mut()
        .expect("对象")
        .remove("instantEntry");
    let manifest = serde_json::to_vec(&manifest_value).expect("序列化");
    let bad = build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/view.js", b"view"),
        ZipEntry::File("dist/instant.js", b"instant"),
        ZipEntry::File("icon.png", common::PNG_BYTES),
    ]);
    let path = env.write_package("nsh-no-instant.runba", &bad);
    assert_kind(
        manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::ManifestInvalid,
    );

    // script 运行时声明 instantEntry 同样被契约拒绝。
    let mut manifest_value: serde_json::Value =
        serde_json::from_slice(&script_manifest("com.example.script", "1.0.0", &[]))
            .expect("解析清单");
    manifest_value["instantEntry"] = serde_json::Value::String("dist/instant.js".to_owned());
    let manifest = serde_json::to_vec(&manifest_value).expect("序列化");
    let bad = build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/main.js", b"main"),
        ZipEntry::File("dist/instant.js", b"instant"),
    ]);
    let path = env.write_package("script-instant.runba", &bad);
    assert_kind(
        manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::ManifestInvalid,
    );

    // 清单图标不存在。
    let manifest = nsh_manifest("com.example.nsh", "1.0.0", &[]);
    let no_icon = build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/view.js", b"view"),
        ZipEntry::File("dist/instant.js", b"instant"),
    ]);
    let path = env.write_package("nsh-no-icon.runba", &no_icon);
    assert_kind(
        manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::EntryMissing,
    );

    // 平台不匹配：清单只支持 linux，当前配置为 windows。
    let mut manifest_value: serde_json::Value =
        serde_json::from_slice(&script_manifest("com.example.platform", "1.0.0", &[]))
            .expect("解析清单");
    manifest_value["platforms"] = serde_json::json!(["linux"]);
    let manifest = serde_json::to_vec(&manifest_value).expect("序列化");
    let platform_pkg = build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/main.js", b"main"),
    ]);
    let path = env.write_package("platform.runba", &platform_pkg);
    let mut config = env.config();
    config.host_platform = runba_contracts::Platform::Windows;
    let linux_config = ManagerConfig {
        host_platform: runba_contracts::Platform::Linux,
        ..config.clone()
    };
    let windows_manager = env.manager_with(config, Arc::new(FakeLifecycle::default()));
    assert_kind(
        windows_manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::PlatformUnsupported,
    );
    let linux_manager = env.manager_with(linux_config, Arc::new(FakeLifecycle::default()));
    linux_manager
        .preflight(PackageSource::local(&path))
        .expect("linux 平台配置可接受");

    // 宿主版本低于 minHostVersion。
    let mut manifest_value: serde_json::Value =
        serde_json::from_slice(&script_manifest("com.example.future", "1.0.0", &[]))
            .expect("解析清单");
    manifest_value["minHostVersion"] = serde_json::Value::String("0.1.1".to_owned());
    let manifest = serde_json::to_vec(&manifest_value).expect("序列化");
    let future_pkg = build_zip(&[
        ZipEntry::File("plugin.json", &manifest),
        ZipEntry::File("dist/main.js", b"main"),
    ]);
    let path = env.write_package("future.runba", &future_pkg);
    assert_kind(
        manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::HostIncompatible,
    );
    let future_config = ManagerConfig {
        host_version: "2.1.0".to_owned(),
        ..env.config()
    };
    let future_manager = env.manager_with(future_config, Arc::new(FakeLifecycle::default()));
    future_manager
        .preflight(PackageSource::local(&path))
        .expect("更高宿主编本可接受");
}

/// 验证真实 ZIP 中的路径穿越、保留名、重复/大小写冲突、符号链接、未知布局、越界与损坏包都会被预检拒绝。
#[test]
fn preflight_rejects_unsafe_zip_entries_layout_and_limits() {
    let env = TestEnv::new("p11-zip-guards");
    let manager = env.manager();
    let manifest = script_manifest("com.example.zip", "1.0.0", &[]);
    let main = b"export const ok = true;\n";

    let cases: Vec<(&str, Vec<u8>, ManagerErrorKind)> = vec![
        (
            "traversal",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::File("../evil.js", b"evil"),
            ]),
            ManagerErrorKind::PackagePathInvalid,
        ),
        (
            "absolute",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("/evil.js", b"evil"),
            ]),
            ManagerErrorKind::PackagePathInvalid,
        ),
        (
            "backslash",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist\\main.js", main),
            ]),
            ManagerErrorKind::PackagePathInvalid,
        ),
        (
            "reserved",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::File("dist/CON.js", b"x"),
            ]),
            ManagerErrorKind::PackagePathInvalid,
        ),
        (
            "trailing-dot",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js.", main),
            ]),
            ManagerErrorKind::PackagePathInvalid,
        ),
        (
            "unknown-top",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::File("secret.txt", b"secret"),
            ]),
            ManagerErrorKind::PackageLayout,
        ),
        (
            "case-conflict",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::File("dist/Main.js", main),
            ]),
            ManagerErrorKind::PackageEntryConflict,
        ),
        (
            "file-dir-conflict",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::File("dist/main.js/inner.js", main),
            ]),
            ManagerErrorKind::PackageEntryConflict,
        ),
        (
            "symlink",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::FileMode("dist/link.js", b"target", 0o120777),
            ]),
            ManagerErrorKind::PackageEntryType,
        ),
        (
            "nshc",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::File("dist/main.nshc", b"bytecode"),
            ]),
            ManagerErrorKind::PackageEntryType,
        ),
        (
            "dist-map",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::File("dist/main.js.map", b"map"),
            ]),
            ManagerErrorKind::PackageEntryType,
        ),
        (
            "dist-non-js",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::File("dist/style.css", b"body{}"),
            ]),
            ManagerErrorKind::PackageEntryType,
        ),
        (
            "native-asset",
            build_zip(&[
                ZipEntry::File("plugin.json", &manifest),
                ZipEntry::File("dist/main.js", main),
                ZipEntry::File("assets/evil.dll", b"MZ"),
            ]),
            ManagerErrorKind::PackageEntryType,
        ),
        (
            "missing-manifest",
            build_zip(&[ZipEntry::File("README.md", b"no manifest")]),
            ManagerErrorKind::ManifestInvalid,
        ),
        (
            "corrupt-zip",
            b"not a zip file".to_vec(),
            ManagerErrorKind::PackageInvalid,
        ),
        (
            "bad-manifest-json",
            build_zip(&[
                ZipEntry::File("plugin.json", b"{broken"),
                ZipEntry::File("dist/main.js", main),
            ]),
            ManagerErrorKind::ManifestInvalid,
        ),
    ];
    for (label, bytes, expected) in cases {
        let path = env.write_package(&format!("{label}.runba"), &bytes);
        let error = manager
            .preflight(PackageSource::local(&path))
            .expect_err(&format!("样本 {label} 应被拒绝"));
        assert_eq!(error.kind(), expected, "{label}: {error}");
    }

    // 重复的完全同名条目由手工 ZIP 构造：预检不得静默覆盖。
    let raw = build_raw_zip(&[
        common::RawZipEntry {
            name: "plugin.json",
            data: &manifest,
            flags: 0,
            method: 0,
        },
        common::RawZipEntry {
            name: "dist/main.js",
            data: main,
            flags: 0,
            method: 0,
        },
        common::RawZipEntry {
            name: "dist/main.js",
            data: main,
            flags: 0,
            method: 0,
        },
    ]);
    let path = env.write_package("duplicate.runba", &raw);
    assert_kind(
        manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::PackageEntryConflict,
    );

    // 加密标记条目应被类型检查拒绝。
    let encrypted = build_raw_zip(&[
        common::RawZipEntry {
            name: "plugin.json",
            data: &manifest,
            flags: 0,
            method: 0,
        },
        common::RawZipEntry {
            name: "dist/main.js",
            data: main,
            flags: 1,
            method: 0,
        },
    ]);
    let path = env.write_package("encrypted.runba", &encrypted);
    let error = manager
        .preflight(PackageSource::local(&path))
        .expect_err("加密条目应被拒绝");
    assert!(
        matches!(
            error.kind(),
            ManagerErrorKind::PackageEntryType | ManagerErrorKind::PackageInvalid
        ),
        "{error}"
    );

    // 单文件大小上限与总解压上限在任何写入之前就拒绝。
    let package = script_package("com.example.limit", "1.0.0", &[]);
    let path = env.write_package("limit.runba", &package);
    let limits = runba_plugin_manager::PackageLimits {
        max_file_bytes: 1024,
        max_manifest_bytes: 1024,
        max_unpacked_bytes: 4096,
        ..Default::default()
    };
    let small_file = ManagerConfig {
        limits: runba_plugin_manager::PackageLimits {
            max_file_bytes: 512,
            max_manifest_bytes: 512,
            ..limits
        },
        ..env.config()
    };
    let small_file_manager = env.manager_with(small_file, Arc::new(FakeLifecycle::default()));
    // 清单自身可能超过 512 字节，因此用更大但小于主脚本内容的上限构造单文件越界。
    let manifest_len = script_manifest("com.example.limit", "1.0.0", &[]).len() as u64;
    let manifest_json = script_manifest("com.example.limit", "1.0.0", &[]);
    let big_zip = build_zip(&[
        ZipEntry::File("plugin.json", &manifest_json),
        ZipEntry::File("dist/main.js", &vec![b'a'; 3000]),
    ]);
    let big_path = env.write_package("big-file.runba", &big_zip);
    let single_file_manager = env.manager_with(
        ManagerConfig {
            limits: runba_plugin_manager::PackageLimits {
                max_file_bytes: manifest_len + 100,
                max_manifest_bytes: manifest_len + 10,
                max_unpacked_bytes: 100_000,
                ..Default::default()
            },
            ..env.config()
        },
        Arc::new(FakeLifecycle::default()),
    );
    assert_kind(
        single_file_manager.preflight(PackageSource::local(&big_path)),
        ManagerErrorKind::PackageLimitExceeded,
    );
    let total_manager = env.manager_with(
        ManagerConfig {
            limits: runba_plugin_manager::PackageLimits {
                max_file_bytes: 10_000,
                max_manifest_bytes: manifest_len + 10,
                max_unpacked_bytes: manifest_len + 500,
                ..Default::default()
            },
            ..env.config()
        },
        Arc::new(FakeLifecycle::default()),
    );
    assert_kind(
        total_manager.preflight(PackageSource::local(&big_path)),
        ManagerErrorKind::PackageLimitExceeded,
    );
    let _ = path;
    let entries_manager = env.manager_with(
        ManagerConfig {
            limits: runba_plugin_manager::PackageLimits {
                max_entries: 2,
                ..Default::default()
            },
            ..env.config()
        },
        Arc::new(FakeLifecycle::default()),
    );
    assert_kind(
        entries_manager.preflight(PackageSource::local(
            env.write_package("entries.runba", &package),
        )),
        ManagerErrorKind::PackageLimitExceeded,
    );
    let package_size_manager = env.manager_with(
        ManagerConfig {
            limits: runba_plugin_manager::PackageLimits {
                max_package_bytes: 64,
                ..Default::default()
            },
            ..env.config()
        },
        Arc::new(FakeLifecycle::default()),
    );
    assert_kind(
        package_size_manager.preflight(PackageSource::local(
            env.write_package("too-big.runba", &package),
        )),
        ManagerErrorKind::PackageTooLarge,
    );
    let path_len_manager = env.manager_with(
        ManagerConfig {
            limits: runba_plugin_manager::PackageLimits {
                max_path_len: 8,
                ..Default::default()
            },
            ..env.config()
        },
        Arc::new(FakeLifecycle::default()),
    );
    assert_kind(
        path_len_manager.preflight(PackageSource::local(
            env.write_package("long-path.runba", &package),
        )),
        ManagerErrorKind::PackagePathInvalid,
    );
    let _ = (limits, small_file_manager, manager);
}

/// 本地文件不能接管官方保留 ID，也不能接管已经由官方市场安装的同 ID 插件。
#[test]
fn local_source_cannot_take_over_official_ids() {
    let env = TestEnv::new("p11-official");
    let manager = env.manager();
    let official = common::official_calculator_package("1.0.0");
    let path = env.write_package("official-local.runba", &official);
    let error = assert_kind(
        manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::OfficialIdTakeover,
    );
    assert_eq!(error.plugin_id(), Some("runba.calculator"));

    // 配置追加的官方保留 ID 同样保护。
    let mut config = env.config();
    config
        .official_plugin_ids
        .insert("com.example.reserved".to_owned());
    let reserved_manager = env.manager_with(config.clone(), Arc::new(FakeLifecycle::default()));
    let reserved = script_package("com.example.reserved", "1.0.0", &[]);
    let path = env.write_package("reserved.runba", &reserved);
    assert_kind(
        reserved_manager.preflight(PackageSource::local(&path)),
        ManagerErrorKind::OfficialIdTakeover,
    );
    // 未配置为官方的第三方 ID 可正常安装并本地更新。
    let third_party = script_package("com.example.third", "1.0.0", &["storage"]);
    let path = env.write_package("third-1.runba", &third_party);
    let report = reserved_manager
        .preflight(PackageSource::local(&path))
        .expect("第三方本地预检成功");
    let approval = InstallApproval::all(&report.manifest);
    reserved_manager
        .confirm_install(&report.preflight_id, &approval)
        .expect("第三方安装成功");
    let update = script_package("com.example.third", "2.0.0", &["storage"]);
    let path = env.write_package("third-2.runba", &update);
    let report = reserved_manager
        .preflight(PackageSource::local(&path))
        .expect("第三方本地更新预检成功");
    assert_eq!(
        report.existing.as_ref().map(|item| item.version.as_str()),
        Some("1.0.0")
    );
    let approval = InstallApproval::all(&report.manifest);
    let receipt = reserved_manager
        .confirm_install(&report.preflight_id, &approval)
        .expect("第三方本地更新成功");
    assert_eq!(receipt.previous_version.as_deref(), Some("1.0.0"));
    assert_eq!(receipt.source.kind, SourceKind::Local);
    let _ = (manager, approval);
}

/// 验证预检令牌绑定注册表指纹：预检后目标插件状态变化时确认返回过期并失效令牌。
#[test]
fn confirm_rechecks_registry_state_and_invalidates_stale_token() {
    let env = TestEnv::new("p11-stale");
    let manager = env.manager();
    let package = script_package("com.example.stale", "1.0.0", &["storage"]);
    let path = env.write_package("stale.runba", &package);
    let first = manager
        .preflight(PackageSource::local(&path))
        .expect("第一次预检");
    let second = manager
        .preflight(PackageSource::local(&path))
        .expect("第二次预检");
    let approval = InstallApproval::all(&second.manifest);
    manager
        .confirm_install(&second.preflight_id, &approval)
        .expect("第二次预检安装成功");
    let error = assert_kind(
        manager.confirm_install(&first.preflight_id, &approval),
        ManagerErrorKind::PreflightStale,
    );
    assert!(error.message().contains("安装状态"));
    assert_kind(
        manager.confirm_install(&first.preflight_id, &approval),
        ManagerErrorKind::PreflightNotFound,
    );

    // 文件内容在预检后变化：确认前重新计算摘要并拒绝。
    let update = script_package("com.example.stale", "2.0.0", &["storage"]);
    let path = env.write_package("stale-update.runba", &update);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("更新预检");
    let changed = build_zip(&[
        ZipEntry::File(
            "plugin.json",
            &script_manifest("com.example.stale", "2.0.0", &["storage"]),
        ),
        ZipEntry::File("dist/main.js", b"export const changed = true;\n"),
    ]);
    std::fs::write(&path, &changed).expect("替换为另一份合法包");
    assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::PreflightStale,
    );
    // 预检后删除文件同样要求重新预检。
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("重新预检");
    std::fs::remove_file(&path).expect("删除包文件");
    assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::PreflightStale,
    );
    // 超时/过期令牌或未知令牌明确返回 PreflightNotFound。
    assert_kind(
        manager.confirm_install("missing-token", &approval),
        ManagerErrorKind::PreflightNotFound,
    );
    assert_eq!(
        manager
            .get_plugin("com.example.stale")
            .expect("插件仍可用")
            .summary
            .version,
        "1.0.0"
    );
}
