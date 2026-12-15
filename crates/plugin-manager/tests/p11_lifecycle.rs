// @author kongweiguang

//! P11 更新回滚、权限差异、禁用/卸载保留与显式清理、首次激活健康确认集成测试。

mod common;

use std::fs;
use std::sync::Arc;

use common::{FakeLifecycle, TestEnv, assert_kind, script_package};
use runba_plugin_manager::{
    InstallApproval, ManagerErrorKind, PackageSource, PluginState, StopReason,
};

/// 验证更新权限差异、健康失败回滚版本与数据、成功后清理旧版本并保留升级后数据。
#[test]
fn update_rolls_back_version_and_data_when_health_check_fails() {
    let env = TestEnv::new("p11-rollback");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);

    let v1 = common::nsh_package(
        "com.example.life",
        "1.0.0",
        &[
            "clipboard.read",
            "clipboard.write",
            "storage",
            "network:api.example.com",
        ],
    );
    let path = env.write_package("life-1.0.0.runba", &v1);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("v1 预检");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("v1 安装");
    let old_install_dir = receipt.install_dir.clone();
    let data_dir = manager
        .ensure_plugin_data_dir("com.example.life")
        .expect("数据目录");
    fs::write(data_dir.join("state.txt"), b"v1-data").expect("写入 v1 数据");
    manager
        .grant_permission("com.example.life", "clipboard.read")
        .expect("运行时授权");
    assert!(manager.has_permission("com.example.life", "clipboard.read"));
    assert_eq!(
        fake.health_call_versions(),
        vec![("com.example.life".to_owned(), "1.0.0".to_owned())]
    );

    // v2 新增 files.open 与通配网络，移除精确网络，保留三项旧权限。
    let v2 = common::nsh_package(
        "com.example.life",
        "2.0.0",
        &[
            "clipboard.write",
            "storage",
            "clipboard.read",
            "network:*.example.com",
            "files.open",
        ],
    );
    let path = env.write_package("life-2.0.0.runba", &v2);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("v2 预检");
    assert_eq!(
        report.existing.as_ref().map(|item| item.version.as_str()),
        Some("1.0.0")
    );
    assert_eq!(
        report.permission_diff.added,
        vec!["files.open".to_owned(), "network:*.example.com".to_owned()]
    );
    assert_eq!(
        report.permission_diff.removed,
        vec!["network:api.example.com".to_owned()]
    );
    assert_eq!(
        report.permission_diff.unchanged,
        vec![
            "clipboard.read".to_owned(),
            "clipboard.write".to_owned(),
            "storage".to_owned()
        ]
    );
    assert!(report.permission_diff.previously_revoked.is_empty());

    // 健康检查前模拟新版本迁移写坏了数据，然后健康检查失败：必须恢复 v1 数据与活动版本。
    fake.set_fail_health("2.0.0", Some("模拟新版本 JS 加载失败"));
    fake.set_mutate_before_failing(Some(("2.0.0", "state.txt", "v2-corrupt")));
    let error = assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::ActivationFailed,
    );
    assert_eq!(error.restored_version(), Some("1.0.0"));
    assert_eq!(error.plugin_id(), Some("com.example.life"));
    assert!(error.message().contains("已恢复旧版本与数据"));
    assert_eq!(
        fs::read(data_dir.join("state.txt")).expect("读取恢复后的数据"),
        b"v1-data"
    );
    let details = manager.get_plugin("com.example.life").expect("读取插件");
    assert_eq!(details.summary.state, PluginState::Active);
    assert_eq!(details.summary.version, "1.0.0");
    assert!(old_install_dir.is_dir());
    let failure = details.summary.last_failure.expect("保留可重试诊断");
    assert_eq!(failure.code, "activation-failed");
    assert!(failure.retryable);
    assert!(failure.message.contains("模拟新版本 JS 加载失败"));
    assert_eq!(manager.active_commands().len(), 2);
    assert_eq!(
        manager
            .registered_commands("com.example.life")
            .expect("命令")
            .first()
            .map(|command| command.plugin_version.as_str()),
        Some("1.0.0")
    );
    // 回滚保留原运行时授权；旧版本目录下只保留 v1 一个版本。
    assert!(manager.has_permission("com.example.life", "clipboard.read"));
    let versions = fs::read_dir(
        manager
            .plugin_root()
            .join("com.example.life")
            .join("versions"),
    )
    .expect("版本目录")
    .count();
    assert_eq!(versions, 1);
    assert!(
        fake.stop_calls()
            .contains(&("com.example.life".to_owned(), StopReason::Updated))
    );

    // 清除故障后重试同一更新：v2 生效，旧版本目录被清理，数据保留，运行时授权重置。
    fake.set_fail_health("2.0.0", None);
    fake.set_mutate_before_failing(None);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("v2 重新预检");
    assert_eq!(
        report.existing.as_ref().map(|item| item.version.as_str()),
        Some("1.0.0")
    );
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("v2 更新成功");
    assert_eq!(receipt.previous_version.as_deref(), Some("1.0.0"));
    assert_eq!(receipt.version, "2.0.0");
    assert_eq!(receipt.state, PluginState::Active);
    assert!(!old_install_dir.exists(), "旧版本目录应在确认后清理");
    assert_eq!(
        fs::read(data_dir.join("state.txt")).expect("升级保留数据"),
        b"v1-data"
    );
    let details = manager.get_plugin("com.example.life").expect("读取插件");
    assert_eq!(details.summary.version, "2.0.0");
    assert!(details.summary.last_failure.is_none());
    assert!(
        !manager.has_permission("com.example.life", "clipboard.read"),
        "更新应清空运行时授权"
    );
    assert!(manager.has_permission("com.example.life", "network:*.example.com"));
    assert!(manager.has_network_permission("com.example.life", "api.example.com"));
    assert!(!manager.has_network_permission("com.example.life", "example.com"));
    assert!(
        !manager.has_permission("com.example.life", "files.open"),
        "runtime 权限需首次使用授权"
    );
    assert!(!manager.has_permission("com.example.life", "network:api.example.com"));
    manager
        .grant_permission("com.example.life", "clipboard.read")
        .expect("重新授权运行时权限");
    manager
        .grant_permission("com.example.life", "files.open")
        .expect("授权 files.open");
    assert!(manager.has_permission("com.example.life", "files.open"));
    assert_kind(
        manager.grant_permission("com.example.life", "network:api.example.com"),
        ManagerErrorKind::PermissionNotDeclared,
    );

    // 撤销权限：持久化优先于停止失败，恢复需再次显式授权并清除 revoked。
    let snapshot = manager
        .revoke_permission("com.example.life", "storage")
        .expect("撤销 storage");
    assert!(!snapshot.has_permission("storage"));
    assert!(snapshot.revoked.contains(&"storage".to_owned()));
    assert!(!manager.has_permission("com.example.life", "storage"));
    fake.set_fail_stop(Some("模拟实例无法停止"));
    assert_kind(
        manager.revoke_permission("com.example.life", "clipboard.write"),
        ManagerErrorKind::StopFailed,
    );
    let snapshot = manager.authorization("com.example.life").expect("授权快照");
    assert!(!snapshot.has_permission("clipboard.write"));
    assert!(snapshot.revoked.contains(&"clipboard.write".to_owned()));
    fake.set_fail_stop(None);
    manager
        .grant_permission("com.example.life", "clipboard.write")
        .expect("恢复 clipboard.write");
    assert!(manager.has_permission("com.example.life", "clipboard.write"));
    manager
        .grant_permission("com.example.life", "storage")
        .expect("恢复 storage");
    assert!(manager.has_permission("com.example.life", "storage"));
}

/// 验证禁用、启用、卸载、数据保留与显式清理，以及运行时权限重新确认与生命周期调用。
#[test]
fn disable_enable_uninstall_retain_data_and_clear_explicitly() {
    let env = TestEnv::new("p11-lifecycle");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let package = common::nsh_package(
        "com.example.manage",
        "1.0.0",
        &["storage", "clipboard.read"],
    );
    let path = env.write_package("manage.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装");
    let install_dir = receipt.install_dir.clone();
    let data_dir = manager
        .ensure_plugin_data_dir("com.example.manage")
        .expect("数据目录");
    fs::write(data_dir.join("keep.txt"), b"user data").expect("写入数据");
    manager
        .grant_permission("com.example.manage", "clipboard.read")
        .expect("运行时授权");
    assert!(manager.has_permission("com.example.manage", "clipboard.read"));

    // 禁用：停止实例、清空运行时授权、状态 Disabled、命令注销、数据保留。
    let summary = manager.disable_plugin("com.example.manage").expect("禁用");
    assert_eq!(summary.state, PluginState::Disabled);
    assert!(summary.authorization.runtime_granted.is_empty());
    assert!(!manager.has_permission("com.example.manage", "storage"));
    assert!(!manager.has_permission("com.example.manage", "clipboard.read"));
    assert!(manager.active_commands().is_empty());
    assert!(
        manager
            .registered_commands("com.example.manage")
            .expect("命令")
            .is_empty()
    );
    assert_eq!(
        manager
            .resolve_plugin_runtime("com.example.manage")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::PluginDisabled
    );
    assert_eq!(
        fake.stop_calls().last(),
        Some(&("com.example.manage".to_owned(), StopReason::Disabled))
    );
    assert!(data_dir.join("keep.txt").is_file());
    // 重复禁用保持幂等且不再调用停止钩子。
    let stop_count = fake.stop_calls().len();
    manager
        .disable_plugin("com.example.manage")
        .expect("重复禁用");
    assert_eq!(fake.stop_calls().len(), stop_count);

    // 启用：健康检查通过后恢复 Active；安装权限恢复生效，运行时权限需重新授权。
    let summary = manager.enable_plugin("com.example.manage").expect("启用");
    assert_eq!(summary.state, PluginState::Active);
    assert!(manager.has_permission("com.example.manage", "storage"));
    assert!(!manager.has_permission("com.example.manage", "clipboard.read"));
    assert_eq!(manager.active_commands().len(), 2);
    assert!(
        fake.health_call_versions()
            .contains(&("com.example.manage".to_owned(), "1.0.0".to_owned()))
    );
    manager
        .grant_permission("com.example.manage", "clipboard.read")
        .expect("重新授权");
    assert!(manager.has_permission("com.example.manage", "clipboard.read"));

    // 启用健康失败时保持 Disabled 并记录诊断。
    manager
        .disable_plugin("com.example.manage")
        .expect("再次禁用");
    fake.set_fail_health("1.0.0", Some("启用健康失败"));
    assert_kind(
        manager.enable_plugin("com.example.manage"),
        ManagerErrorKind::ActivationFailed,
    );
    let details = manager.get_plugin("com.example.manage").expect("读取");
    assert_eq!(details.summary.state, PluginState::Disabled);
    assert_eq!(
        details
            .summary
            .last_failure
            .as_ref()
            .map(|failure| failure.code.as_str()),
        Some("activation-failed")
    );
    fake.set_fail_health("1.0.0", None);
    manager
        .enable_plugin("com.example.manage")
        .expect("恢复启用");

    // 活动插件拒绝直接清理数据。
    assert_kind(
        manager.clear_plugin_data("com.example.manage"),
        ManagerErrorKind::PluginActive,
    );

    // 卸载：停止实例、移除注册记录与版本目录，但默认保留独立数据。
    let report = manager
        .uninstall_plugin("com.example.manage")
        .expect("卸载");
    assert_eq!(report.version, "1.0.0");
    assert!(report.data_retained);
    assert!(report.data_dir.join("keep.txt").is_file());
    assert!(!install_dir.exists(), "卸载应移除已安装版本目录");
    assert_eq!(
        fake.stop_calls().last(),
        Some(&("com.example.manage".to_owned(), StopReason::Uninstalled))
    );
    assert_kind(
        manager.get_plugin("com.example.manage"),
        ManagerErrorKind::NotInstalled,
    );
    assert_eq!(
        manager
            .resolve_plugin_runtime("com.example.manage")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::NotInstalled
    );
    assert!(manager.active_commands().is_empty());
    let retained = manager.list_retained_data().expect("列出保留数据");
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].plugin_id, "com.example.manage");
    assert!(!retained[0].installed);

    // 重装保留数据可继续使用。
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("重装预检");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("重装");
    assert_eq!(receipt.previous_version, None);
    assert_eq!(
        fs::read(data_dir.join("keep.txt")).expect("重装保留数据"),
        b"user data"
    );
    manager
        .uninstall_plugin("com.example.manage")
        .expect("再次卸载");

    // 显式清理卸载后保留的数据目录。
    let cleared = manager
        .clear_plugin_data("com.example.manage")
        .expect("清理数据");
    assert!(cleared.removed);
    assert!(!data_dir.exists());
    assert!(manager.list_retained_data().expect("保留数据").is_empty());
    let cleared_again = manager
        .clear_plugin_data("com.example.manage")
        .expect("重复清理幂等");
    assert!(!cleared_again.removed);
    assert_kind(
        manager.uninstall_plugin("com.example.manage"),
        ManagerErrorKind::NotInstalled,
    );
    assert_kind(
        manager.disable_plugin("com.example.manage"),
        ManagerErrorKind::NotInstalled,
    );
}

/// 验证全新安装健康失败保留待修复记录、修复入口成功恢复，以及重新安装清理旧失败目录。
#[test]
fn fresh_install_health_failure_keeps_repair_entry() {
    let env = TestEnv::new("p11-repair");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let package = common::nsh_package("com.example.broken", "1.0.0", &["storage"]);
    let path = env.write_package("broken.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    let approval = InstallApproval::all(&report.manifest);
    fake.set_fail_health("1.0.0", Some("运行时初始化失败"));
    let error = assert_kind(
        manager.confirm_install(&report.preflight_id, &approval),
        ManagerErrorKind::ActivationFailed,
    );
    assert_eq!(error.restored_version(), None);
    assert!(error.message().contains("保留版本目录供修复"));
    let details = manager
        .get_plugin("com.example.broken")
        .expect("失败记录可读");
    assert_eq!(details.summary.state, PluginState::Failed);
    assert_eq!(details.summary.version, "1.0.0");
    assert!(details.summary.install_dir.join("plugin.json").is_file());
    assert!(details.summary.install_dir.join("dist/view.js").is_file());
    let failure = details.summary.last_failure.expect("失败诊断");
    assert!(failure.retryable);
    assert!(failure.message.contains("运行时初始化失败"));
    assert!(manager.active_commands().is_empty());
    assert!(!manager.has_permission("com.example.broken", "storage"));
    assert_eq!(
        manager
            .resolve_plugin_runtime("com.example.broken")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::NotActive
    );
    assert_kind(
        manager.enable_plugin("com.example.broken"),
        ManagerErrorKind::NotActive,
    );

    // 修复仍失败保持 Failed；故障解除后 repair_plugin 激活并清理失败诊断。
    assert_kind(
        manager.repair_plugin("com.example.broken"),
        ManagerErrorKind::ActivationFailed,
    );
    assert_eq!(
        manager
            .get_plugin("com.example.broken")
            .expect("读取")
            .summary
            .state,
        PluginState::Failed
    );
    fake.set_fail_health("1.0.0", None);
    let summary = manager
        .repair_plugin("com.example.broken")
        .expect("修复成功");
    assert_eq!(summary.state, PluginState::Active);
    assert!(summary.last_failure.is_none());
    assert!(manager.has_permission("com.example.broken", "storage"));
    assert_eq!(manager.active_commands().len(), 2);

    // 另一个失败插件通过重新预检/确认安装替换 Failed 记录并清理旧失败版本目录。
    let other = common::script_package("com.example.replace", "1.0.0", &["storage"]);
    let other_path = env.write_package("replace.runba", &other);
    let report = manager
        .preflight(PackageSource::local(&other_path))
        .expect("预检");
    fake.set_fail_health("1.0.0", Some("失败"));
    let failed = assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::ActivationFailed,
    );
    assert_eq!(failed.restored_version(), None);
    let failed_dir = manager
        .get_plugin("com.example.replace")
        .expect("读取")
        .summary
        .install_dir;
    assert!(failed_dir.is_dir());
    fake.set_fail_health("1.0.0", None);
    let report = manager
        .preflight(PackageSource::local(&other_path))
        .expect("重新预检");
    assert_eq!(
        report.existing.as_ref().map(|item| item.state),
        Some(PluginState::Failed)
    );
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("替换失败安装成功");
    assert_eq!(receipt.previous_version, None);
    assert_eq!(receipt.state, PluginState::Active);
    assert!(!failed_dir.exists(), "替换失败安装后旧失败目录应清理");
}

/// 验证禁用状态下更新保持禁用且不触发运行时健康检查，启用时才校验并恢复命令。
#[test]
fn update_disabled_plugin_keeps_disabled_without_runtime_health_check() {
    let env = TestEnv::new("p11-disabled-update");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let v1 = common::nsh_package("com.example.off", "1.0.0", &["storage"]);
    let path = env.write_package("off-1.runba", &v1);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装");
    let data_dir = manager
        .ensure_plugin_data_dir("com.example.off")
        .expect("数据目录");
    fs::write(data_dir.join("data.txt"), b"off-data").expect("写入数据");
    manager.disable_plugin("com.example.off").expect("禁用");

    let v2 = common::nsh_package("com.example.off", "2.0.0", &["storage"]);
    let path = env.write_package("off-2.runba", &v2);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("更新预检");
    fake.set_fail_health("2.0.0", Some("禁用插件不应调用运行时健康检查"));
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("禁用状态更新成功");
    assert_eq!(receipt.version, "2.0.0");
    assert_eq!(receipt.state, PluginState::Disabled);
    assert!(!receipt.health_checked);
    assert!(
        !fake
            .health_call_versions()
            .contains(&("com.example.off".to_owned(), "2.0.0".to_owned()))
    );
    assert_eq!(
        fs::read(data_dir.join("data.txt")).expect("读取"),
        b"off-data"
    );
    assert!(manager.active_commands().is_empty());

    fake.set_fail_health("2.0.0", None);
    let summary = manager
        .enable_plugin("com.example.off")
        .expect("启用新版本");
    assert_eq!(summary.state, PluginState::Active);
    assert_eq!(summary.version, "2.0.0");
    assert!(
        fake.health_call_versions()
            .contains(&("com.example.off".to_owned(), "2.0.0".to_owned()))
    );

    // 退出停止接口：逐个停止活动插件并收集失败。
    fake.set_fail_stop(Some("退出时占用"));
    let report = manager.stop_all(StopReason::HostShutdown);
    assert!(report.stopped.is_empty());
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].plugin_id, "com.example.off");
    fake.set_fail_stop(None);
    let report = manager.stop_all(StopReason::HostShutdown);
    assert_eq!(report.stopped, vec!["com.example.off".to_owned()]);
    assert!(report.failures.is_empty());
    assert!(
        manager
            .stop_plugin("com.example.off", StopReason::Manual)
            .expect("手动停止")
    );
    assert_eq!(
        manager
            .stop_plugin("missing.plugin", StopReason::Manual)
            .unwrap_err()
            .kind(),
        ManagerErrorKind::NotInstalled
    );
}

/// 在停止旧实例时触发取消令牌的生命周期端口，用于验证切换前取消清理与旧版本保留。
struct CancelOnStop {
    token: runba_application::CancelToken,
    stops: std::sync::Mutex<usize>,
}

impl runba_plugin_manager::PluginLifecycle for CancelOnStop {
    /// 停止调用模拟用户取消，返回成功但取消标记使事务在备份前终止。
    fn stop_instance(
        &self,
        _plugin_id: &str,
        _reason: StopReason,
    ) -> Result<(), runba_plugin_manager::LifecycleError> {
        *self.stops.lock().expect("锁正常") += 1;
        self.token.cancel();
        Ok(())
    }
}

/// 验证取消在切换前生效：已取消令牌立即拒绝，停止阶段取消会清理新版本与备份并保留旧版本数据。
#[test]
fn cancellation_before_switch_cleans_up_and_preserves_old_version() {
    let env = TestEnv::new("p11-cancel");
    let token = runba_application::CancelToken::new();
    let lifecycle = Arc::new(CancelOnStop {
        token: token.clone(),
        stops: std::sync::Mutex::new(0),
    });
    let manager = env.manager_with(env.config(), lifecycle);
    let v1 = script_package("com.example.cancel", "1.0.0", &["storage"]);
    let path = env.write_package("cancel-1.runba", &v1);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装 v1");
    let data = manager
        .ensure_plugin_data_dir("com.example.cancel")
        .expect("数据目录");
    fs::write(data.join("keep.txt"), b"v1").expect("写入数据");
    let v2 = script_package("com.example.cancel", "2.0.0", &["storage"]);
    let update_path = env.write_package("cancel-2.runba", &v2);

    // 入口即取消：不进入事务，预检令牌失效并返回 Cancelled。
    let report = manager
        .preflight(PackageSource::local(&update_path))
        .expect("预检");
    token.cancel();
    let error = assert_kind(
        manager.confirm_install_cancellable(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
            &token,
        ),
        ManagerErrorKind::Cancelled,
    );
    assert_eq!(error.plugin_id(), None);
    assert_eq!(
        manager
            .get_plugin("com.example.cancel")
            .expect("读取")
            .summary
            .version,
        "1.0.0"
    );
    assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::PreflightNotFound,
    );

    // 停止旧实例阶段触发取消：清理新版本并保持 v1 活动与数据不变。
    let fresh_token = runba_application::CancelToken::new();
    let manager = env.manager_with(
        env.config(),
        Arc::new(CancelOnStop {
            token: fresh_token.clone(),
            stops: std::sync::Mutex::new(0),
        }),
    );
    let report = manager
        .preflight(PackageSource::local(&update_path))
        .expect("重新预检");
    let error = assert_kind(
        manager.confirm_install_cancellable(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
            &fresh_token,
        ),
        ManagerErrorKind::Cancelled,
    );
    assert_eq!(error.plugin_id(), Some("com.example.cancel"));
    let details = manager.get_plugin("com.example.cancel").expect("读取");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    assert_eq!(fs::read(data.join("keep.txt")).expect("数据保留"), b"v1");
    let versions = fs::read_dir(
        manager
            .plugin_root()
            .join("com.example.cancel")
            .join("versions"),
    )
    .expect("版本目录")
    .count();
    assert_eq!(versions, 1);
    assert!(!manager.plugin_root().join("transaction.json").exists());
    assert!(!manager.has_pending_transaction());
}

/// 验证停止旧实例失败时更新不切换、不备份、不改注册表，旧版本保持活动。
#[test]
fn failed_stop_aborts_update_before_switch() {
    let env = TestEnv::new("p11-stop-fail");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let v1 = script_package("com.example.stopfail", "1.0.0", &["storage"]);
    let path = env.write_package("stopfail-1.runba", &v1);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装");
    let old_dir = manager
        .get_plugin("com.example.stopfail")
        .expect("读取")
        .summary
        .install_dir;

    let v2 = script_package("com.example.stopfail", "2.0.0", &["storage"]);
    let path = env.write_package("stopfail-2.runba", &v2);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("更新预检");
    fake.set_fail_stop(Some("旧实例仍被占用"));
    assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::StopFailed,
    );
    let details = manager.get_plugin("com.example.stopfail").expect("读取");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    assert!(old_dir.is_dir());
    let versions = fs::read_dir(
        manager
            .plugin_root()
            .join("com.example.stopfail")
            .join("versions"),
    )
    .expect("版本目录")
    .count();
    assert_eq!(versions, 1, "停止失败后不应残留新版本目录");
    fake.set_fail_stop(None);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("重新预检");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("停止恢复后更新成功");
    assert_eq!(receipt.version, "2.0.0");
}

/// 验证健康失败先停止新版本实例、旧版本恢复后的授权代次严格大于失败新版本，且读接口不暴露未确认版本。
#[test]
fn health_failure_stops_new_instance_and_restored_epoch_is_stricter() {
    let env = TestEnv::new("p11-epoch-stop");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let package = common::nsh_package("com.example.epoch", "1.0.0", &["storage", "clipboard.read"]);
    let path = env.write_package("epoch-1.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装 v1");
    let data = manager
        .ensure_plugin_data_dir("com.example.epoch")
        .expect("数据目录");
    fs::write(data.join("state.txt"), b"v1").expect("写入 v1 数据");
    manager
        .grant_permission("com.example.epoch", "clipboard.read")
        .expect("运行时授权");
    let v1_epoch = manager
        .get_plugin("com.example.epoch")
        .expect("读取 v1")
        .summary
        .authorization
        .epoch;

    let v2 = common::nsh_package("com.example.epoch", "2.0.0", &["storage", "clipboard.read"]);
    let v2_path = env.write_package("epoch-2.runba", &v2);
    let report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("预检 v2");
    fake.set_fail_health("2.0.0", Some("模拟 v2 健康失败"));
    fake.set_fail_stop(None);
    let error = assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::ActivationFailed,
    );
    assert_eq!(error.restored_version(), Some("1.0.0"));
    let failed_v2_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, version, _)| id == "com.example.epoch" && version == "2.0.0")
        .map(|(_, _, epoch)| epoch)
        .expect("记录 v2 健康检查代次");
    assert_eq!(failed_v2_epoch, v1_epoch.saturating_add(1));
    let stops = fake.stop_calls();
    assert!(stops.contains(&("com.example.epoch".to_owned(), StopReason::Updated)));
    assert!(
        stops.contains(&("com.example.epoch".to_owned(), StopReason::ActivationFailed)),
        "健康失败必须先停止新版本实例: {stops:?}"
    );
    assert_eq!(
        stops.last(),
        Some(&("com.example.epoch".to_owned(), StopReason::ActivationFailed))
    );
    let details = manager
        .get_plugin("com.example.epoch")
        .expect("读取回滚后的 v1");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    assert!(
        details.summary.authorization.epoch > failed_v2_epoch,
        "旧版本授权代次 {} 必须严格大于失败新版本 {}",
        details.summary.authorization.epoch,
        failed_v2_epoch
    );
    assert_eq!(fs::read(data.join("state.txt")).expect("数据恢复"), b"v1");
    assert!(manager.has_permission("com.example.epoch", "clipboard.read"));
    assert_eq!(manager.active_commands().len(), 2);

    // 新版本健康失败且停止新实例失败：返回 rollback-pending、读接口关闭；重启后恢复旧版本并保持代次严格递增。
    let report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("重新预检 v2");
    fake.set_fail_stop_for_reason(Some("模拟新版本实例无法停止"), StopReason::ActivationFailed);
    let error = assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::RollbackPending,
    );
    assert_eq!(error.plugin_id(), Some("com.example.epoch"));
    let failed_second_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, version, _)| id == "com.example.epoch" && version == "2.0.0")
        .map(|(_, _, epoch)| epoch)
        .expect("记录第二次 v2 健康检查代次");
    assert!(manager.has_pending_transaction());
    assert!(manager.plugin_root().join("transaction.json").exists());
    assert_eq!(
        manager.get_plugin("com.example.epoch").unwrap_err().kind(),
        ManagerErrorKind::TransactionPending
    );
    assert!(manager.list_plugins().is_empty());
    assert!(manager.active_commands().is_empty());
    assert!(!manager.has_permission("com.example.epoch", "storage"));
    assert_eq!(
        manager
            .resolve_plugin_runtime("com.example.epoch")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    assert_eq!(
        manager
            .authorization("com.example.epoch")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    drop(manager);

    fake.set_fail_stop(None);
    let reopened = env.manager_with(env.config(), fake.clone());
    let recovery = reopened.recovery_report().expect("恢复报告");
    assert!(
        matches!(
            &recovery.outcome,
            runba_plugin_manager::RecoveryOutcome::RolledBack {
                restored_version: Some(version),
                ..
            } if version == "1.0.0"
        ),
        "{recovery:?}"
    );
    let details = reopened
        .get_plugin("com.example.epoch")
        .expect("恢复后读取");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    assert!(
        details.summary.authorization.epoch > failed_second_epoch,
        "重启恢复后的旧版本代次 {} 必须大于失败新版本 {}",
        details.summary.authorization.epoch,
        failed_second_epoch
    );
    assert_eq!(fs::read(data.join("state.txt")).expect("数据恢复"), b"v1");
    assert!(!reopened.has_pending_transaction());
    assert!(!reopened.plugin_root().join("transaction.json").exists());
    assert_eq!(reopened.active_commands().len(), 2);
}

/// 验证健康失败期间数据目录被独占句柄占用时进入挂起，释放占用并重启后可完成数据回滚。
#[test]
fn held_file_handle_during_failed_activation_requires_restart_to_recover() {
    let env = TestEnv::new("p11-held-handle");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let package = common::nsh_package("com.example.lock", "1.0.0", &["storage"]);
    let path = env.write_package("lock-1.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装 v1");
    let data = manager
        .ensure_plugin_data_dir("com.example.lock")
        .expect("数据目录");
    fs::write(data.join("state.txt"), b"v1-lock").expect("写入 v1 数据");

    let v2 = common::nsh_package("com.example.lock", "2.0.0", &["storage"]);
    let v2_path = env.write_package("lock-2.runba", &v2);
    let report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("预检 v2");
    fake.set_fail_health("2.0.0", Some("v2 健康失败并占用数据文件"));
    fake.set_lock_on_fail(Some(("2.0.0", "locked.bin")));
    let result = manager.confirm_install(
        &report.preflight_id,
        &InstallApproval::all(&report.manifest),
    );
    #[cfg(windows)]
    {
        assert_kind(result, ManagerErrorKind::RollbackPending);
        let failed_epoch = fake
            .health_epoch_calls()
            .into_iter()
            .rev()
            .find(|(id, version, _)| id == "com.example.lock" && version == "2.0.0")
            .map(|(_, _, epoch)| epoch)
            .expect("记录失败 v2 代次");
        assert!(manager.has_pending_transaction());
        assert_eq!(
            manager.get_plugin("com.example.lock").unwrap_err().kind(),
            ManagerErrorKind::TransactionPending
        );
        assert!(manager.active_commands().is_empty());
        assert!(!manager.has_permission("com.example.lock", "storage"));
        assert!(manager.plugin_root().join("transaction.json").exists());
        assert!(
            fake.stop_calls()
                .contains(&("com.example.lock".to_owned(), StopReason::ActivationFailed))
        );
        fake.release_held_lock();
        drop(manager);
        fake.set_fail_health("2.0.0", None);
        fake.set_lock_on_fail(None);
        let reopened = env.manager_with(env.config(), fake.clone());
        let recovery = reopened.recovery_report().expect("恢复报告");
        assert!(
            matches!(
                &recovery.outcome,
                runba_plugin_manager::RecoveryOutcome::RolledBack {
                    restored_version: Some(version),
                    ..
                } if version == "1.0.0"
            ),
            "{recovery:?}"
        );
        let details = reopened.get_plugin("com.example.lock").expect("恢复读取");
        assert_eq!(details.summary.version, "1.0.0");
        assert_eq!(details.summary.state, PluginState::Active);
        assert!(details.summary.authorization.epoch > failed_epoch);
        assert_eq!(
            fs::read(data.join("state.txt")).expect("数据恢复"),
            b"v1-lock"
        );
        assert!(!data.join("locked.bin").exists());
        assert!(!reopened.plugin_root().join("transaction.json").exists());
    }
    #[cfg(not(windows))]
    {
        // 非 Windows 平台不强制依赖文件共享语义；释放句柄并确保状态一致后结束。
        let _ = result;
        fake.release_held_lock();
        drop(manager);
    }
}

/// 验证启用/修复失败会停止新实例并写入严格更高的代次，成功时代次与健康钩子看到的一致；Failed 禁用/卸载也停止残留。
#[test]
fn enable_repair_and_failed_lifecycle_paths_keep_epochs_strict() {
    let env = TestEnv::new("p11-lifecycle-epochs");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let package = common::nsh_package("com.example.paths", "1.0.0", &["storage", "clipboard.read"]);
    let path = env.write_package("paths.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    let approval = InstallApproval::all(&report.manifest);
    fake.set_fail_health("1.0.0", Some("首次激活失败"));
    assert_kind(
        manager.confirm_install(&report.preflight_id, &approval),
        ManagerErrorKind::ActivationFailed,
    );
    let install_failed_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, version, _)| id == "com.example.paths" && version == "1.0.0")
        .map(|(_, _, epoch)| epoch)
        .expect("首次健康代次");
    assert!(
        fake.stop_calls()
            .contains(&("com.example.paths".to_owned(), StopReason::ActivationFailed))
    );
    let stored_after_install_failure = manager
        .get_plugin("com.example.paths")
        .expect("读取")
        .summary
        .authorization
        .epoch;
    assert!(stored_after_install_failure > install_failed_epoch);

    // 修复失败：预览代次高于当前记录，失败后记录代次再严格高于预览代次，且停止失败实例。
    assert_kind(
        manager.repair_plugin("com.example.paths"),
        ManagerErrorKind::ActivationFailed,
    );
    let repair_failed_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, version, _)| id == "com.example.paths" && version == "1.0.0")
        .map(|(_, _, epoch)| epoch)
        .expect("修复健康代次");
    assert!(repair_failed_epoch > stored_after_install_failure);
    assert_eq!(
        fake.stop_calls().last(),
        Some(&("com.example.paths".to_owned(), StopReason::ActivationFailed))
    );
    let stored_after_repair_failure = manager
        .get_plugin("com.example.paths")
        .expect("读取")
        .summary
        .authorization
        .epoch;
    assert!(stored_after_repair_failure > repair_failed_epoch);

    // Failed → Disabled：停止残留；停止失败不改变状态。
    fake.set_fail_stop(Some("残留实例拒绝停止"));
    assert_kind(
        manager.disable_plugin("com.example.paths"),
        ManagerErrorKind::StopFailed,
    );
    assert_eq!(
        manager
            .get_plugin("com.example.paths")
            .expect("读取")
            .summary
            .state,
        PluginState::Failed
    );
    fake.set_fail_stop(None);
    let disabled = manager.disable_plugin("com.example.paths").expect("禁用");
    assert_eq!(disabled.state, PluginState::Disabled);
    assert_eq!(
        fake.stop_calls().last(),
        Some(&("com.example.paths".to_owned(), StopReason::Disabled))
    );
    let stored_disabled_epoch = disabled.authorization.epoch;
    assert!(stored_disabled_epoch > stored_after_repair_failure);

    // 启用失败：健康代次为旧记录+1，失败后停止新实例并写入更高代次。
    assert_kind(
        manager.enable_plugin("com.example.paths"),
        ManagerErrorKind::ActivationFailed,
    );
    let enable_failed_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, version, _)| id == "com.example.paths" && version == "1.0.0")
        .map(|(_, _, epoch)| epoch)
        .expect("启用健康代次");
    assert_eq!(enable_failed_epoch, stored_disabled_epoch.saturating_add(1));
    assert_eq!(
        fake.stop_calls().last(),
        Some(&("com.example.paths".to_owned(), StopReason::ActivationFailed))
    );
    let stored_after_enable_failure = manager
        .get_plugin("com.example.paths")
        .expect("读取")
        .summary
        .authorization
        .epoch;
    assert!(stored_after_enable_failure > enable_failed_epoch);
    assert_eq!(
        manager
            .get_plugin("com.example.paths")
            .expect("读取")
            .summary
            .state,
        PluginState::Disabled
    );

    // 启用健康失败且停止新实例失败：持久化更高失败代次并返回 StopFailed，不暴露活动状态。
    fake.set_fail_stop_for_reason(
        Some("启用失败后新实例无法停止"),
        StopReason::ActivationFailed,
    );
    let error = assert_kind(
        manager.enable_plugin("com.example.paths"),
        ManagerErrorKind::StopFailed,
    );
    assert!(error.message().contains("失败状态已持久化"));
    let enable_stop_failed_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, version, _)| id == "com.example.paths" && version == "1.0.0")
        .map(|(_, _, epoch)| epoch)
        .expect("启用停止失败健康代次");
    let stored_after_enable_stop_failure = manager
        .get_plugin("com.example.paths")
        .expect("读取")
        .summary
        .authorization
        .epoch;
    assert!(stored_after_enable_stop_failure > enable_stop_failed_epoch);
    assert_eq!(
        manager
            .get_plugin("com.example.paths")
            .expect("读取")
            .summary
            .state,
        PluginState::Disabled
    );
    assert!(manager.active_commands().is_empty());
    assert!(!manager.has_permission("com.example.paths", "storage"));
    fake.set_fail_stop(None);

    // 启用成功：激活记录代次与健康钩子收到的代次一致。
    fake.set_fail_health("1.0.0", None);
    let enabled = manager
        .enable_plugin("com.example.paths")
        .expect("启用成功");
    let enable_success_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, version, _)| id == "com.example.paths" && version == "1.0.0")
        .map(|(_, _, epoch)| epoch)
        .expect("启用成功健康代次");
    assert_eq!(enabled.authorization.epoch, enable_success_epoch);
    assert!(enabled.authorization.epoch > stored_after_enable_stop_failure);

    // 全新失败插件的启用失败也会停止新实例并推进代次；成功修复时代次一致。
    let second = common::nsh_package("com.example.paths2", "1.0.0", &["storage"]);
    let second_path = env.write_package("paths2.runba", &second);
    let report = manager
        .preflight(PackageSource::local(&second_path))
        .expect("预检2");
    fake.set_fail_health("1.0.0", Some("初始化失败"));
    assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::ActivationFailed,
    );
    let second_failed_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, _, _)| id == "com.example.paths2")
        .map(|(_, _, epoch)| epoch)
        .expect("第二次失败代次");
    let second_stored = manager
        .get_plugin("com.example.paths2")
        .expect("读取2")
        .summary
        .authorization
        .epoch;
    assert!(second_stored > second_failed_epoch);

    // Failed 卸载停止残留；停止失败时保留记录。
    fake.set_fail_stop(Some("残留实例拒绝卸载"));
    assert_kind(
        manager.uninstall_plugin("com.example.paths2"),
        ManagerErrorKind::StopFailed,
    );
    assert_eq!(
        manager
            .get_plugin("com.example.paths2")
            .expect("读取2")
            .summary
            .state,
        PluginState::Failed
    );
    fake.set_fail_stop(None);
    manager
        .uninstall_plugin("com.example.paths2")
        .expect("卸载失败插件");
    assert_eq!(
        fake.stop_calls().last(),
        Some(&("com.example.paths2".to_owned(), StopReason::Uninstalled))
    );
    assert_kind(
        manager.get_plugin("com.example.paths2"),
        ManagerErrorKind::NotInstalled,
    );

    // 全新失败插件修复失败同样走停止新实例并严格推进代次。
    let third = common::nsh_package("com.example.paths3", "1.0.0", &["storage"]);
    let third_path = env.write_package("paths3.runba", &third);
    let report = manager
        .preflight(PackageSource::local(&third_path))
        .expect("预检3");
    assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::ActivationFailed,
    );
    assert_kind(
        manager.repair_plugin("com.example.paths3"),
        ManagerErrorKind::ActivationFailed,
    );
    let third_repair_failed_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, _, _)| id == "com.example.paths3")
        .map(|(_, _, epoch)| epoch)
        .expect("第三次修复失败代次");
    let third_stored = manager
        .get_plugin("com.example.paths3")
        .expect("读取3")
        .summary
        .authorization
        .epoch;
    assert!(third_stored > third_repair_failed_epoch);
    fake.set_fail_health("1.0.0", None);
    let repaired = manager
        .repair_plugin("com.example.paths3")
        .expect("修复成功");
    let repair_success_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, _, _)| id == "com.example.paths3")
        .map(|(_, _, epoch)| epoch)
        .expect("修复成功代次");
    assert_eq!(repaired.authorization.epoch, repair_success_epoch);
    assert!(repaired.authorization.epoch > third_stored);
}

/// 验证同一插件 ID 卸载后重装（含禁用卸载、重启前后、失败回滚后）授权代次始终严格递增。
#[test]
fn uninstall_reinstall_same_id_keeps_epoch_strictly_monotonic_across_restart() {
    let env = TestEnv::new("p11-epoch-reinstall");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let package = common::nsh_package(
        "com.example.reinstall",
        "1.0.0",
        &["storage", "clipboard.read"],
    );
    let path = env.write_package("reinstall.runba", &package);

    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检1");
    let first = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("首次安装");
    let e1 = first.authorization.epoch;
    assert!(e1 >= 1);
    assert_eq!(
        manager
            .resolve_plugin_runtime("com.example.reinstall")
            .expect("初始描述符")
            .authorization
            .epoch,
        e1
    );

    // Active 卸载会调用 stop_instance（运行时把 e1 写入 revoked），随后重启再重装必须严格大于 e1。
    manager
        .uninstall_plugin("com.example.reinstall")
        .expect("卸载1");
    assert_eq!(
        fake.stop_calls().last(),
        Some(&("com.example.reinstall".to_owned(), StopReason::Uninstalled))
    );
    drop(manager);
    let manager = env.manager_with(env.config(), fake.clone());
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检2");
    let second = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("重启后重装");
    let e2 = second.authorization.epoch;
    assert!(e2 > e1, "重装代次 {e2} 必须严格大于卸载前 {e1}");

    // 禁用推进代次后卸载，再重启重装仍继续递增。
    let disabled = manager
        .disable_plugin("com.example.reinstall")
        .expect("禁用");
    let e_disabled = disabled.authorization.epoch;
    assert!(e_disabled > e2);
    manager
        .uninstall_plugin("com.example.reinstall")
        .expect("卸载禁用插件");
    drop(manager);
    let manager = env.manager_with(env.config(), fake.clone());
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检3");
    let third = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("禁用卸载后重启重装");
    let e3 = third.authorization.epoch;
    assert!(
        e3 > e_disabled,
        "重装代次 {e3} 必须严格大于禁用/卸载前最高值 {e_disabled}"
    );

    // 失败更新回滚后的旧版本代次也必须继续作为后续卸载/重装的下界。
    let v2 = common::nsh_package(
        "com.example.reinstall",
        "2.0.0",
        &["storage", "clipboard.read"],
    );
    let v2_path = env.write_package("reinstall-2.runba", &v2);
    let report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("预检 v2");
    fake.set_fail_health("2.0.0", Some("v2 健康失败"));
    let failed = assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::ActivationFailed,
    );
    assert_eq!(failed.restored_version(), Some("1.0.0"));
    let rolled_back_epoch = manager
        .get_plugin("com.example.reinstall")
        .expect("读取回滚后旧版本")
        .summary
        .authorization
        .epoch;
    let failed_v2_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, version, _)| id == "com.example.reinstall" && version == "2.0.0")
        .map(|(_, _, epoch)| epoch)
        .expect("记录失败 v2 代次");
    assert!(rolled_back_epoch > failed_v2_epoch);
    assert!(rolled_back_epoch > e3);
    manager
        .uninstall_plugin("com.example.reinstall")
        .expect("卸载回滚后插件");
    drop(manager);
    let manager = env.manager_with(env.config(), fake.clone());
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检4");
    let fourth = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("回滚后再重装");
    let e4 = fourth.authorization.epoch;
    assert!(
        e4 > rolled_back_epoch,
        "回滚后重装代次 {e4} 必须严格大于回滚记录 {rolled_back_epoch}"
    );
}

/// 验证 stop_plugin 与 stop_all 后记录仍为 Active 时已持久化更高代次，旧描述符失效，重启后继续递增。
#[test]
fn stop_plugin_and_stop_all_advance_epoch_for_active_records() {
    let env = TestEnv::new("p11-stop-epoch");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let package_a = common::nsh_package("com.example.stop.a", "1.0.0", &["storage"]);
    let package_b = common::nsh_package("com.example.stop.b", "1.0.0", &["storage"]);
    let package_c = common::nsh_package("com.example.stop.c", "1.0.0", &["storage"]);
    let path_a = env.write_package("stop-a.runba", &package_a);
    let path_b = env.write_package("stop-b.runba", &package_b);
    let path_c = env.write_package("stop-c.runba", &package_c);
    for path in [&path_a, &path_b, &path_c] {
        let report = manager.preflight(PackageSource::local(path)).expect("预检");
        manager
            .confirm_install(
                &report.preflight_id,
                &InstallApproval::all(&report.manifest),
            )
            .expect("安装");
    }
    let old_a = manager
        .resolve_plugin_runtime("com.example.stop.a")
        .expect("旧描述符 A");
    let old_a_epoch = old_a.authorization.epoch;

    // 手动停止活动插件：状态仍 Active、命令仍注册，但代次推进，旧描述符不能继续使用。
    assert!(
        manager
            .stop_plugin("com.example.stop.a", StopReason::Manual)
            .expect("手动停止")
    );
    let new_a = manager
        .resolve_plugin_runtime("com.example.stop.a")
        .expect("新描述符 A");
    assert!(
        new_a.authorization.epoch > old_a_epoch,
        "stop_plugin 后新描述符代次必须大于旧描述符"
    );
    assert_eq!(new_a.authorization.epoch, old_a_epoch.saturating_add(1));
    assert_eq!(
        manager
            .get_plugin("com.example.stop.a")
            .expect("读取 A")
            .summary
            .state,
        PluginState::Active
    );
    assert!(
        manager
            .active_commands()
            .iter()
            .any(|command| command.plugin_id == "com.example.stop.a")
    );
    assert_eq!(
        fake.stop_calls().last(),
        Some(&("com.example.stop.a".to_owned(), StopReason::Manual))
    );

    // 停止钩子失败时仍然持久化新代次：旧描述符立即失效，记录仍 Active，可直接重试或重新解析。
    let epoch_before_failure = new_a.authorization.epoch;
    fake.set_fail_stop_for_reason(Some("手动停止钩子失败"), StopReason::Manual);
    assert_kind(
        manager.stop_plugin("com.example.stop.a", StopReason::Manual),
        ManagerErrorKind::StopFailed,
    );
    let after_failure = manager
        .resolve_plugin_runtime("com.example.stop.a")
        .expect("失败后新描述符");
    assert!(after_failure.authorization.epoch > epoch_before_failure);
    assert_eq!(
        manager
            .get_plugin("com.example.stop.a")
            .expect("读取 A")
            .summary
            .state,
        PluginState::Active
    );
    fake.set_fail_stop(None);

    // stop_all：所有仍 Active 的记录都换代，旧描述符全部失效；再模拟退出钩子失败仍换代。
    let epochs_before_all: Vec<(String, u64)> = [
        "com.example.stop.a",
        "com.example.stop.b",
        "com.example.stop.c",
    ]
    .into_iter()
    .map(|id| {
        (
            id.to_owned(),
            manager
                .resolve_plugin_runtime(id)
                .expect("描述符")
                .authorization
                .epoch,
        )
    })
    .collect();
    let report = manager.stop_all(StopReason::HostShutdown);
    assert_eq!(report.failures.len(), 0, "{report:?}");
    assert_eq!(report.stopped.len(), 3);
    for (id, old_epoch) in &epochs_before_all {
        let new_epoch = manager
            .resolve_plugin_runtime(id)
            .expect("stop_all 后描述符")
            .authorization
            .epoch;
        assert!(
            new_epoch > *old_epoch,
            "stop_all 后 {id} 代次 {new_epoch} 必须大于旧代次 {old_epoch}"
        );
        let details = manager.get_plugin(id).expect("读取");
        assert_eq!(details.summary.state, PluginState::Active);
    }
    assert!(
        manager
            .active_commands()
            .iter()
            .any(|command| command.plugin_id == "com.example.stop.b")
    );

    fake.set_fail_stop_for_reason(Some("退出停止钩子失败"), StopReason::HostShutdown);
    let epochs_before_failed_all: Vec<(String, u64)> = [
        "com.example.stop.a",
        "com.example.stop.b",
        "com.example.stop.c",
    ]
    .into_iter()
    .map(|id| {
        (
            id.to_owned(),
            manager
                .resolve_plugin_runtime(id)
                .expect("描述符")
                .authorization
                .epoch,
        )
    })
    .collect();
    let report = manager.stop_all(StopReason::HostShutdown);
    assert_eq!(report.stopped.len(), 0);
    assert_eq!(report.failures.len(), 3);
    for (id, old_epoch) in &epochs_before_failed_all {
        let new_epoch = manager
            .resolve_plugin_runtime(id)
            .expect("失败 stop_all 后描述符")
            .authorization
            .epoch;
        assert!(new_epoch > *old_epoch);
        assert_eq!(
            manager.get_plugin(id).expect("读取").summary.state,
            PluginState::Active
        );
    }
    fake.set_fail_stop(None);

    // 重启后记录与水位保留，继续 stop_plugin 仍严格递增。
    let before_restart = manager
        .resolve_plugin_runtime("com.example.stop.b")
        .expect("重启前描述符")
        .authorization
        .epoch;
    drop(manager);
    let reopened = env.manager_with(env.config(), fake.clone());
    let after_restart = reopened
        .resolve_plugin_runtime("com.example.stop.b")
        .expect("重启后描述符")
        .authorization
        .epoch;
    assert_eq!(after_restart, before_restart);
    assert!(
        reopened
            .stop_plugin("com.example.stop.b", StopReason::Manual)
            .expect("重启后手动停止")
    );
    let after_restart_stop = reopened
        .resolve_plugin_runtime("com.example.stop.b")
        .expect("重启停止后描述符")
        .authorization
        .epoch;
    assert!(after_restart_stop > before_restart);
}

/// 验证权限授予/撤销与回滚每次都持久化推进代次（不依赖清空运行时表），并在重启后保持单调。
#[test]
fn revocation_and_rollback_persist_monotonic_epochs_across_restart() {
    let env = TestEnv::new("p11-revoke-epoch");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let package = common::nsh_package(
        "com.example.revoke",
        "1.0.0",
        &["storage", "clipboard.read"],
    );
    let path = env.write_package("revoke.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装");
    let e1 = receipt.authorization.epoch;

    let granted = manager
        .grant_permission("com.example.revoke", "clipboard.read")
        .expect("授权");
    let e2 = granted.epoch;
    assert!(e2 > e1);
    let revoked = manager
        .revoke_permission("com.example.revoke", "storage")
        .expect("撤销权限");
    let e3 = revoked.epoch;
    assert!(e3 > e2);
    assert!(!revoked.has_permission("storage"));
    assert!(revoked.revoked.contains(&"storage".to_owned()));
    assert_eq!(
        fake.stop_calls().last(),
        Some(&(
            "com.example.revoke".to_owned(),
            StopReason::PermissionRevoked
        ))
    );
    let descriptor = manager
        .resolve_plugin_runtime("com.example.revoke")
        .expect("撤销后描述符");
    assert_eq!(descriptor.authorization.epoch, e3);
    assert!(!manager.has_permission("com.example.revoke", "storage"));
    assert!(manager.has_permission("com.example.revoke", "clipboard.read"));

    // 重启后权限撤销与代次保持；旧描述符代次仍低于新代次。
    drop(manager);
    let manager = env.manager_with(env.config(), fake.clone());
    let after_restart = manager
        .resolve_plugin_runtime("com.example.revoke")
        .expect("重启后描述符");
    assert_eq!(after_restart.authorization.epoch, e3);
    assert!(!manager.has_permission("com.example.revoke", "storage"));

    // 更新健康失败回滚：旧版本代次严格大于失败尝试与撤销前的值，并持久化到重启后。
    let v2 = common::nsh_package(
        "com.example.revoke",
        "2.0.0",
        &["storage", "clipboard.read"],
    );
    let v2_path = env.write_package("revoke-2.runba", &v2);
    let report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("预检 v2");
    fake.set_fail_health("2.0.0", Some("v2 健康失败"));
    let failed = assert_kind(
        manager.confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        ),
        ManagerErrorKind::ActivationFailed,
    );
    assert_eq!(failed.restored_version(), Some("1.0.0"));
    let failed_epoch = fake
        .health_epoch_calls()
        .into_iter()
        .rev()
        .find(|(id, version, _)| id == "com.example.revoke" && version == "2.0.0")
        .map(|(_, _, epoch)| epoch)
        .expect("记录失败 v2 代次");
    let rolled_back = manager
        .get_plugin("com.example.revoke")
        .expect("读取回滚后")
        .summary
        .authorization;
    assert!(failed_epoch > e3);
    assert!(rolled_back.epoch > failed_epoch);
    assert_eq!(rolled_back.epoch, failed_epoch.saturating_add(1));
    drop(manager);

    let reopened = env.manager_with(env.config(), fake.clone());
    let persisted = reopened
        .authorization("com.example.revoke")
        .expect("重启后授权");
    assert_eq!(persisted.epoch, rolled_back.epoch);
    assert!(!persisted.has_permission("storage"));
    let before_revoke = persisted.epoch;
    let revoked_again = reopened
        .revoke_permission("com.example.revoke", "clipboard.read")
        .expect("重启后再撤销");
    assert!(revoked_again.epoch > before_revoke);
    assert!(!reopened.has_permission("com.example.revoke", "clipboard.read"));
}

/// 绑定代次只在真正失效时推进：纯新增授权与撤销后重授不靠权限集合连续性，
/// 禁用重启、版本切换、手动停止与卸载重装都使旧取值失效且持久化。
#[test]
fn binding_epoch_tracks_invalidation_not_permission_set_superset() {
    let env = TestEnv::new("p11-binding-epoch");
    let fake = Arc::new(FakeLifecycle::default());
    let lifecycle: Arc<dyn runba_plugin_manager::PluginLifecycle> = fake.clone();
    let manager = env.manager_with(env.config(), lifecycle);
    let id = "com.example.binding";
    let package = common::nsh_package(id, "1.0.0", &["storage", "clipboard.read"]);
    let path = env.write_package("binding-1.runba", &package);
    let report = manager
        .preflight(PackageSource::local(&path))
        .expect("预检");
    let receipt = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装");
    let epoch0 = receipt.authorization.epoch;
    let (_, binding0) = manager.authorization_with_binding(id).expect("初始绑定");
    assert_eq!(binding0, epoch0);

    // 纯新增权限：公开 epoch 递增，绑定代次保持不变。
    let granted = manager
        .grant_permission(id, "clipboard.read")
        .expect("授权");
    let (_, binding1) = manager.authorization_with_binding(id).expect("授权后绑定");
    assert!(granted.epoch > epoch0);
    assert_eq!(binding1, binding0, "纯新增授权不应中断存活实例绑定");

    // 撤销后重授：权限集合恢复到与授权后完全一致，但绑定代次已因撤销提升且不回落。
    let revoked = manager
        .revoke_permission(id, "clipboard.read")
        .expect("撤销");
    let (_, binding2) = manager.authorization_with_binding(id).expect("撤销后绑定");
    assert!(revoked.epoch > granted.epoch);
    assert!(binding2 > binding1);
    let regranted = manager
        .grant_permission(id, "clipboard.read")
        .expect("重新授权");
    let (regranted_snapshot, binding3) =
        manager.authorization_with_binding(id).expect("重授后绑定");
    assert!(regranted.epoch > revoked.epoch);
    assert!(
        binding3 > binding2,
        "撤销后重授属于失效边界，旧令牌不能复活"
    );
    assert_eq!(
        regranted_snapshot.effective_granted,
        granted.effective_granted
    );

    // 禁用再启用：绑定代次两阶段都提升。
    let disabled = manager.disable_plugin(id).expect("禁用");
    let (_, binding4) = manager.authorization_with_binding(id).expect("禁用后绑定");
    assert!(disabled.authorization.epoch > regranted.epoch);
    assert!(binding4 > binding3);
    let enabled = manager.enable_plugin(id).expect("启用");
    let (_, binding5) = manager.authorization_with_binding(id).expect("启用后绑定");
    assert!(enabled.authorization.epoch > disabled.authorization.epoch);
    assert!(binding5 > binding4);

    // 版本切换：新版本记录使用新绑定代次。
    let v2 = common::nsh_package(id, "2.0.0", &["storage", "clipboard.read"]);
    let v2_path = env.write_package("binding-2.runba", &v2);
    let v2_report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("预检 v2");
    let updated = manager
        .confirm_install(
            &v2_report.preflight_id,
            &InstallApproval::all(&v2_report.manifest),
        )
        .expect("升级 v2");
    let (_, binding6) = manager.authorization_with_binding(id).expect("升级后绑定");
    assert!(updated.authorization.epoch > enabled.authorization.epoch);
    assert!(binding6 > binding5);

    // 手动停止与卸载重装都必须继续推进绑定代次。
    assert!(manager.stop_plugin(id, StopReason::Manual).expect("停止"));
    let (_, binding7) = manager.authorization_with_binding(id).expect("停止后绑定");
    assert!(binding7 > binding6);
    manager.uninstall_plugin(id).expect("卸载");
    let report = manager
        .preflight(PackageSource::local(&v2_path))
        .expect("重装预检");
    let reinstalled = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("重装");
    let (_, binding8) = manager.authorization_with_binding(id).expect("重装后绑定");
    assert!(reinstalled.authorization.epoch > binding7);
    assert!(binding8 > binding7);

    // 重启持久化绑定代次，旧格式缺字段时以当前 epoch 补齐。
    drop(manager);
    let reopened = env.manager_with(env.config(), fake.clone());
    let (_, persisted_binding) = reopened.authorization_with_binding(id).expect("重启后绑定");
    assert_eq!(persisted_binding, binding8);
    let registry_path = reopened.plugin_root().join("registry.json");
    let mut registry: serde_json::Value =
        serde_json::from_slice(&fs::read(&registry_path).expect("读取注册表"))
            .expect("注册表 JSON");
    registry["plugins"][id]["authorization"]
        .as_object_mut()
        .expect("授权对象")
        .remove("binding_epoch");
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).expect("编码旧格式注册表"),
    )
    .expect("写入旧格式注册表");
    drop(reopened);
    let legacy = env.manager_with(env.config(), fake.clone());
    let (snapshot, legacy_binding) = legacy
        .authorization_with_binding(id)
        .expect("旧格式加载绑定");
    assert_eq!(legacy_binding, snapshot.epoch);
    assert_eq!(legacy_binding, binding8);
    let granted_legacy = legacy
        .grant_permission(id, "clipboard.read")
        .expect("旧格式纯授权");
    let (_, legacy_after_grant) = legacy
        .authorization_with_binding(id)
        .expect("旧格式授权后绑定");
    assert!(granted_legacy.epoch > legacy_binding);
    assert_eq!(legacy_after_grant, legacy_binding);
}
