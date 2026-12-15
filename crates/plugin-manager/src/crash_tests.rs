// @author kongweiguang

//! 事务中断恢复单元测试：直接使用 crate 内部崩溃注入点验证各落盘阶段的恢复结果。

use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::FailureInfo;
use crate::files::now_unix_ms;
use crate::{
    InstallApproval, InstallReceipt, LifecycleError, ManagerConfig, ManagerErrorKind,
    NoopLifecycle, PackageSource, PluginLifecycle, PluginManager, PluginState, RecoveryOutcome,
    RuntimeDescriptor, StopReason,
};
use runba_infrastructure::{IsolatedWorkspace, StorageEnvironment, StoragePaths};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::manager::{FaultPoint, SoftFault};
use crate::registry::{InstallJournal, JournalPhase, load_registry, save_journal};

static NEXT_TEST: AtomicU64 = AtomicU64::new(1);

/// 测试隔离环境：包装 IsolatedWorkspace 与 P06 测试路径，Drop 时清理临时目录。
struct CrashEnv {
    workspace: IsolatedWorkspace,
    paths: StoragePaths,
    root: PathBuf,
}

impl CrashEnv {
    /// 创建唯一隔离工作区并构造测试存储路径。
    fn new() -> Self {
        let workspace = IsolatedWorkspace::create("p11-crash").expect("创建隔离工作区");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, workspace.root()).expect("构造路径");
        let root = workspace.root().to_path_buf();
        Self {
            workspace,
            paths,
            root,
        }
    }

    /// 写入真实 ZIP 包并返回路径；编号用于避免同一测试中文件覆盖。
    fn write(&self, bytes: &[u8]) -> PathBuf {
        let index = NEXT_TEST.fetch_add(1, Ordering::Relaxed);
        let path = self.root.join(format!("package-{index}.runba"));
        fs::write(&path, bytes).expect("写入测试包");
        path
    }

    /// 用指定生命周期端口打开管理器。
    fn open(&self, lifecycle: Arc<dyn PluginLifecycle>) -> PluginManager {
        PluginManager::open(self.paths.clone(), ManagerConfig::default(), lifecycle)
            .expect("打开插件管理器")
    }
}

impl Drop for CrashEnv {
    /// 清理隔离工作区，避免在系统临时目录留下测试数据。
    fn drop(&mut self) {
        let _ = self.workspace.cleanup();
    }
}

/// 构造最小合法 script 清单 JSON，权限固定为 storage。
fn script_manifest(id: &str, version: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 1,
        "id": id,
        "name": "崩溃恢复测试插件",
        "version": version,
        "description": "用于事务中断恢复测试",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "1.0.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [
            {
                "id": "run",
                "title": "运行",
                "accepts": ["text"],
                "mode": "instant"
            }
        ],
        "permissions": ["storage"]
    }))
    .expect("序列化清单")
}

/// 生成真实 ZIP 压缩包；包内入口随版本变化以区分新旧安装目录。
fn script_zip(id: &str, version: &str) -> Vec<u8> {
    let manifest = script_manifest(id, version);
    let script = format!("export const version = '{version}';\n");
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("plugin.json", options).expect("写清单");
    writer.write_all(&manifest).expect("写清单内容");
    writer.start_file("dist/main.js", options).expect("写入口");
    writer.write_all(script.as_bytes()).expect("写入口内容");
    writer.finish().expect("完成 ZIP").into_inner()
}

/// 通过预检和完整权限确认安装包并返回回执。
fn install(manager: &PluginManager, path: &Path) -> InstallReceipt {
    let report = manager
        .preflight(PackageSource::local(path))
        .expect("预检成功");
    manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("安装成功")
}

/// 对指定包执行预检并返回预检 ID 与确认列表，供崩溃注入使用。
fn prepare_confirm(manager: &PluginManager, path: &Path) -> (String, InstallApproval) {
    let report = manager
        .preflight(PackageSource::local(path))
        .expect("预检成功");
    let approval = InstallApproval::all(&report.manifest);
    (report.preflight_id, approval)
}

/// 在建议 panic 注入点执行确认，返回 panic 是否按预期发生。
fn confirm_expect_crash(
    manager: &PluginManager,
    preflight_id: &str,
    approval: &InstallApproval,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = manager.confirm_install(preflight_id, approval);
    }))
    .is_err()
}

/// 可注入健康失败、数据写入并记录代次/停止调用的测试生命周期端口。
#[derive(Default)]
struct CrashLifecycle {
    fail_version: Mutex<Option<String>>,
    mutate: Mutex<Option<(String, String, String)>>,
    health_epochs: Mutex<Vec<(String, u64)>>,
    stops: Mutex<Vec<(String, StopReason)>>,
    fail_stop: Mutex<Option<String>>,
}

impl PluginLifecycle for CrashLifecycle {
    /// 记录停止原因；可按测试需要返回失败，默认成功。
    fn stop_instance(&self, plugin_id: &str, reason: StopReason) -> Result<(), LifecycleError> {
        self.stops
            .lock()
            .expect("锁正常")
            .push((plugin_id.to_owned(), reason));
        if let Some(message) = self.fail_stop.lock().expect("锁正常").clone() {
            return Err(LifecycleError::new(message));
        }
        Ok(())
    }

    /// 按配置先模拟新版本迁移写入再返回失败，并记录描述符授权代次。
    fn check_health(&self, activation: &RuntimeDescriptor) -> Result<(), LifecycleError> {
        self.health_epochs
            .lock()
            .expect("锁正常")
            .push((activation.version.clone(), activation.authorization.epoch));
        if let Some((version, file, content)) = self.mutate.lock().expect("锁正常").clone()
            && version == activation.version
        {
            fs::create_dir_all(&activation.data_dir).expect("创建数据目录");
            fs::write(activation.data_dir.join(file), content).expect("写入模拟迁移");
        }
        if self.fail_version.lock().expect("锁正常").as_deref() == Some(activation.version.as_str())
        {
            return Err(LifecycleError::new("模拟健康检查失败"));
        }
        Ok(())
    }
}

/// 把当前事务日志改写成旧版本格式：删除绑定代次、尝试代次与水位字段。
///
/// 用于验证升级后首次打开仍能恢复旧格式在途事务，而不是在加载校验阶段失败。
fn strip_modern_journal_fields(root: &Path) {
    let path = root.join("transaction.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).expect("读取事务日志")).expect("解析事务日志 JSON");
    let object = journal.as_object_mut().expect("事务日志根对象");
    object.remove("attempted_epoch");
    let previous = object
        .get_mut("previous_registry")
        .and_then(serde_json::Value::as_object_mut)
        .expect("previous_registry 对象");
    previous.remove("epoch_watermarks");
    if let Some(plugins) = previous
        .get_mut("plugins")
        .and_then(serde_json::Value::as_object_mut)
    {
        for record in plugins.values_mut() {
            if let Some(auth) = record
                .get_mut("authorization")
                .and_then(serde_json::Value::as_object_mut)
            {
                auth.remove("binding_epoch");
            }
        }
    }
    fs::write(
        &path,
        serde_json::to_vec_pretty(&journal).expect("编码旧格式事务日志"),
    )
    .expect("写入旧格式事务日志");
}

/// 断言事务日志已清除且暂存/备份目录没有残留子项。
fn assert_clean_txn_dirs(manager: &PluginManager) {
    let root = manager.paths().plugin_data_dir();
    assert!(!root.join("transaction.json").exists(), "事务日志应清除");
    for name in ["staging", "backups"] {
        let dir = root.join(name);
        if dir.exists() {
            let count = fs::read_dir(&dir).expect("读取目录").count();
            assert_eq!(count, 0, "{name} 应清理干净");
        }
    }
}

/// 切换前每个落盘阶段崩溃后，重启都应清理新版本与备份并保留旧版本、旧数据与旧命令。
#[test]
fn crash_before_switch_cleans_target_and_keeps_old_version() {
    let points = [
        FaultPoint::JournalPrepared,
        FaultPoint::Unpacked,
        FaultPoint::VersionInstalled,
        FaultPoint::StopDone,
        FaultPoint::DataBackup,
        FaultPoint::SwitchJournal,
    ];
    for point in points {
        let env = CrashEnv::new();
        let manager = env.open(Arc::new(NoopLifecycle));
        let v1 = env.write(&script_zip("com.example.crash", "1.0.0"));
        let receipt = install(&manager, &v1);
        let old_dir = receipt.install_dir.clone();
        let data = manager
            .ensure_plugin_data_dir("com.example.crash")
            .expect("数据目录");
        fs::write(data.join("state.txt"), b"v1").expect("写入 v1 数据");
        let v2 = env.write(&script_zip("com.example.crash", "2.0.0"));
        let (preflight_id, approval) = prepare_confirm(&manager, &v2);
        manager.set_test_fault(Some(point));
        assert!(
            confirm_expect_crash(&manager, &preflight_id, &approval),
            "{point:?} 应触发注入崩溃"
        );
        drop(manager);

        let reopened = env.open(Arc::new(NoopLifecycle));
        let report = reopened.recovery_report().expect("应生成恢复报告");
        assert!(
            matches!(&report.outcome, RecoveryOutcome::BeforeSwitchCleaned { plugin_id, attempted_version } if plugin_id == "com.example.crash" && attempted_version == "2.0.0"),
            "{point:?}: {report:?}"
        );
        let details = reopened
            .get_plugin("com.example.crash")
            .expect("旧版本可读");
        assert_eq!(details.summary.version, "1.0.0", "{point:?}");
        assert_eq!(details.summary.state, PluginState::Active, "{point:?}");
        assert!(
            details.summary.last_failure.is_none(),
            "{point:?} 未切换不应记失败"
        );
        assert!(old_dir.is_dir(), "{point:?} 旧目录应保留");
        assert_eq!(fs::read(data.join("state.txt")).expect("读取数据"), b"v1");
        assert!(
            reopened
                .active_commands()
                .iter()
                .all(|command| command.plugin_version == "1.0.0")
        );
        let versions = fs::read_dir(
            reopened
                .paths()
                .plugin_data_dir()
                .join("com.example.crash")
                .join("versions"),
        )
        .expect("版本目录")
        .count();
        assert_eq!(versions, 1, "{point:?} 不应残留未提交版本");
        assert_clean_txn_dirs(&reopened);
    }
}

/// 注册表切换后、健康确认前的崩溃必须回滚旧版本与数据，并保留可重试诊断。
#[test]
fn crash_after_switch_rolls_back_old_version_and_data() {
    for point in [FaultPoint::RegistrySwitch, FaultPoint::HealthChecked] {
        let env = CrashEnv::new();
        let manager = env.open(Arc::new(NoopLifecycle));
        let v1 = env.write(&script_zip("com.example.crash", "1.0.0"));
        let receipt = install(&manager, &v1);
        let old_dir = receipt.install_dir.clone();
        let data = manager
            .ensure_plugin_data_dir("com.example.crash")
            .expect("数据目录");
        fs::write(data.join("state.txt"), b"v1").expect("写入 v1 数据");
        let v2 = env.write(&script_zip("com.example.crash", "2.0.0"));
        let (preflight_id, approval) = prepare_confirm(&manager, &v2);
        manager.set_test_fault(Some(point));
        assert!(
            confirm_expect_crash(&manager, &preflight_id, &approval),
            "{point:?}"
        );
        drop(manager);

        let reopened = env.open(Arc::new(NoopLifecycle));
        let report = reopened.recovery_report().expect("应生成恢复报告");
        assert!(
            matches!(&report.outcome, RecoveryOutcome::RolledBack { plugin_id, attempted_version, restored_version: Some(version) } if plugin_id == "com.example.crash" && attempted_version == "2.0.0" && version == "1.0.0"),
            "{point:?}: {report:?}"
        );
        let details = reopened
            .get_plugin("com.example.crash")
            .expect("旧版本可读");
        assert_eq!(details.summary.version, "1.0.0", "{point:?}");
        assert_eq!(details.summary.state, PluginState::Active, "{point:?}");
        assert!(old_dir.is_dir());
        assert_eq!(fs::read(data.join("state.txt")).expect("读取数据"), b"v1");
        let failure = details.summary.last_failure.expect("保留中断诊断");
        assert!(failure.retryable);
        assert_eq!(failure.code, "activation-failed");
        assert!(reopened.has_permission("com.example.crash", "storage"));
        let versions = fs::read_dir(
            reopened
                .paths()
                .plugin_data_dir()
                .join("com.example.crash")
                .join("versions"),
        )
        .expect("版本目录")
        .count();
        assert_eq!(versions, 1, "{point:?} 新版本目录应清理");
        assert_clean_txn_dirs(&reopened);
    }
}

/// 健康检查失败进入 RollingBack 日志后立即崩溃，重启应续做数据恢复与旧注册表回滚。
#[test]
fn crash_during_rollback_continues_restoring_old_data() {
    let env = CrashEnv::new();
    let fake = Arc::new(CrashLifecycle::default());
    let manager = env.open(fake.clone());
    let v1 = env.write(&script_zip("com.example.crash", "1.0.0"));
    let receipt = install(&manager, &v1);
    let old_dir = receipt.install_dir.clone();
    let data = manager
        .ensure_plugin_data_dir("com.example.crash")
        .expect("数据目录");
    fs::write(data.join("state.txt"), b"v1").expect("写入 v1 数据");
    *fake.fail_version.lock().expect("锁正常") = Some("2.0.0".to_owned());
    *fake.mutate.lock().expect("锁正常") = Some((
        "2.0.0".to_owned(),
        "state.txt".to_owned(),
        "v2-corrupt".to_owned(),
    ));
    let v2 = env.write(&script_zip("com.example.crash", "2.0.0"));
    let (preflight_id, approval) = prepare_confirm(&manager, &v2);
    manager.set_test_fault(Some(FaultPoint::RollingBackJournal));
    assert!(confirm_expect_crash(&manager, &preflight_id, &approval));
    // 模拟崩溃现场：数据目录已被新版本写坏，备份与 RollingBack 日志仍在。
    assert_eq!(
        fs::read(data.join("state.txt")).expect("读取"),
        b"v2-corrupt"
    );
    drop(manager);

    let reopened = env.open(Arc::new(NoopLifecycle));
    let report = reopened.recovery_report().expect("恢复报告");
    assert!(
        matches!(&report.outcome, RecoveryOutcome::RolledBack { restored_version: Some(version), .. } if version == "1.0.0"),
        "{report:?}"
    );
    let details = reopened
        .get_plugin("com.example.crash")
        .expect("旧版本可读");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    assert!(old_dir.is_dir());
    assert_eq!(fs::read(data.join("state.txt")).expect("数据恢复"), b"v1");
    let failure = details.summary.last_failure.expect("诊断保留");
    assert!(failure.message.contains("模拟健康检查失败"));
    assert_clean_txn_dirs(&reopened);
}

/// 提交日志写入后、清理前崩溃：重启保留已验证的新版本并清理旧版本、备份与暂存。
#[test]
fn crash_after_committed_keeps_new_version_and_cleans_old() {
    let env = CrashEnv::new();
    let manager = env.open(Arc::new(NoopLifecycle));
    let v1 = env.write(&script_zip("com.example.crash", "1.0.0"));
    let old_dir = install(&manager, &v1).install_dir.clone();
    let data = manager
        .ensure_plugin_data_dir("com.example.crash")
        .expect("数据目录");
    fs::write(data.join("state.txt"), b"v1").expect("写入 v1 数据");
    let v2 = env.write(&script_zip("com.example.crash", "2.0.0"));
    let (preflight_id, approval) = prepare_confirm(&manager, &v2);
    manager.set_test_fault(Some(FaultPoint::CommittedJournal));
    assert!(confirm_expect_crash(&manager, &preflight_id, &approval));
    drop(manager);

    let reopened = env.open(Arc::new(NoopLifecycle));
    let report = reopened.recovery_report().expect("恢复报告");
    assert!(
        matches!(&report.outcome, RecoveryOutcome::CommitFinalized { plugin_id, version } if plugin_id == "com.example.crash" && version == "2.0.0"),
        "{report:?}"
    );
    let details = reopened
        .get_plugin("com.example.crash")
        .expect("新版本可读");
    assert_eq!(details.summary.version, "2.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    assert!(details.summary.last_failure.is_none());
    assert!(!old_dir.exists(), "旧版本目录应由 GC 清理");
    assert_eq!(fs::read(data.join("state.txt")).expect("数据保留"), b"v1");
    assert!(
        reopened
            .active_commands()
            .iter()
            .all(|command| command.plugin_version == "2.0.0")
    );
    assert_clean_txn_dirs(&reopened);
}

/// 全新安装切换后中断：保留版本目录并标记 Failed，修复后恢复 Active。
#[test]
fn crash_fresh_install_after_switch_marks_failed_until_repaired() {
    let env = CrashEnv::new();
    let manager = env.open(Arc::new(NoopLifecycle));
    let v1 = env.write(&script_zip("com.example.fresh", "1.0.0"));
    let (preflight_id, approval) = prepare_confirm(&manager, &v1);
    manager.set_test_fault(Some(FaultPoint::RegistrySwitch));
    assert!(confirm_expect_crash(&manager, &preflight_id, &approval));
    drop(manager);

    let reopened = env.open(Arc::new(NoopLifecycle));
    let report = reopened.recovery_report().expect("恢复报告");
    assert!(
        matches!(&report.outcome, RecoveryOutcome::ActivationMarkedFailed { plugin_id, attempted_version } if plugin_id == "com.example.fresh" && attempted_version == "1.0.0"),
        "{report:?}"
    );
    let details = reopened
        .get_plugin("com.example.fresh")
        .expect("失败记录可读");
    assert_eq!(details.summary.state, PluginState::Failed);
    assert!(details.summary.install_dir.join("plugin.json").is_file());
    let failure = details.summary.last_failure.expect("中断诊断");
    assert!(failure.retryable);
    assert_eq!(failure.code, "activation-failed");
    assert!(reopened.active_commands().is_empty());
    assert_eq!(
        reopened
            .resolve_plugin_runtime("com.example.fresh")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::NotActive
    );
    let summary = reopened
        .repair_plugin("com.example.fresh")
        .expect("修复成功");
    assert_eq!(summary.state, PluginState::Active);
    assert!(summary.last_failure.is_none());
    assert_eq!(reopened.active_commands().len(), 1);
    assert_clean_txn_dirs(&reopened);
}

/// 全新安装尚未切换前中断：清理暂存并保持未安装状态。
#[test]
fn crash_fresh_install_before_switch_leaves_no_record() {
    let env = CrashEnv::new();
    let manager = env.open(Arc::new(NoopLifecycle));
    let v1 = env.write(&script_zip("com.example.fresh", "1.0.0"));
    let (preflight_id, approval) = prepare_confirm(&manager, &v1);
    manager.set_test_fault(Some(FaultPoint::JournalPrepared));
    assert!(confirm_expect_crash(&manager, &preflight_id, &approval));
    drop(manager);

    let reopened = env.open(Arc::new(NoopLifecycle));
    let report = reopened.recovery_report().expect("恢复报告");
    assert!(
        matches!(report.outcome, RecoveryOutcome::BeforeSwitchCleaned { .. }),
        "{report:?}"
    );
    assert_eq!(
        reopened.get_plugin("com.example.fresh").unwrap_err().kind(),
        ManagerErrorKind::NotInstalled
    );
    assert!(reopened.active_commands().is_empty());
    assert_clean_txn_dirs(&reopened);
}

/// 损坏或较新版本的注册表与损坏事务日志必须报 StateCorrupt 并保留磁盘原件。
#[test]
fn corrupt_or_newer_state_is_rejected_and_preserved() {
    let env = CrashEnv::new();
    let manager = env.open(Arc::new(NoopLifecycle));
    let root = manager.paths().plugin_data_dir().to_path_buf();
    drop(manager);

    let registry = root.join("registry.json");
    fs::write(&registry, b"{not json").expect("写入损坏注册表");
    let error = PluginManager::open_default(env.paths.clone(), ManagerConfig::default())
        .err()
        .expect("损坏注册表应打开失败");
    assert_eq!(error.kind(), ManagerErrorKind::StateCorrupt);
    assert_eq!(fs::read(&registry).expect("读取原件"), b"{not json");

    fs::write(
        &registry,
        br#"{"schemaVersion":2,"revision":0,"plugins":{}}"#,
    )
    .expect("写入较新版本注册表");
    let error = PluginManager::open_default(env.paths.clone(), ManagerConfig::default())
        .err()
        .expect("较新版本应打开失败");
    assert_eq!(error.kind(), ManagerErrorKind::StateCorrupt);
    assert!(
        fs::read_to_string(&registry)
            .expect("读取")
            .contains("\"schemaVersion\":2")
    );
    fs::remove_file(&registry).expect("清理测试注册表");

    let journal = root.join("transaction.json");
    fs::write(&journal, b"broken-journal").expect("写入损坏事务日志");
    let error = PluginManager::open_default(env.paths.clone(), ManagerConfig::default())
        .err()
        .expect("损坏事务日志应打开失败");
    assert_eq!(error.kind(), ManagerErrorKind::StateCorrupt);
    assert_eq!(fs::read(&journal).expect("读取原件"), b"broken-journal");
}

/// 旧版本事务日志缺 binding_epoch/attempted_epoch/水位时，各阶段恢复都必须
/// 正常启动、完成对应回滚/清理/提交，且恢复记录的绑定代次不低于新 epoch。
#[test]
fn legacy_journal_without_binding_recovers_every_phase() {
    let id = "com.example.legacyjournal";

    // 1. 切换前 Prepared / VersionInstalled / DataBackedUp：清理新版本，旧记录原样可读。
    for point in [
        FaultPoint::JournalPrepared,
        FaultPoint::VersionInstalled,
        FaultPoint::DataBackup,
    ] {
        let env = CrashEnv::new();
        let manager = env.open(Arc::new(NoopLifecycle));
        let v1 = env.write(&script_zip(id, "1.0.0"));
        install(&manager, &v1);
        let (old_snapshot, old_binding) = manager
            .authorization_with_binding(id)
            .expect("旧版本授权与绑定");
        assert_eq!(old_binding, old_snapshot.epoch);
        let data = manager.ensure_plugin_data_dir(id).expect("插件数据目录");
        fs::write(data.join("state.txt"), b"v1").expect("写入 v1 数据");
        let v2 = env.write(&script_zip(id, "2.0.0"));
        let (preflight_id, approval) = prepare_confirm(&manager, &v2);
        manager.set_test_fault(Some(point));
        assert!(confirm_expect_crash(&manager, &preflight_id, &approval));
        drop(manager);
        strip_modern_journal_fields(&env.paths.plugin_data_dir());

        let reopened = env.open(Arc::new(NoopLifecycle));
        let report = reopened.recovery_report().expect("旧日志恢复报告");
        assert!(
            matches!(
                report.outcome,
                RecoveryOutcome::BeforeSwitchCleaned { ref plugin_id, .. } if plugin_id == id
            ),
            "{point:?}: {report:?}"
        );
        let details = reopened.get_plugin(id).expect("旧版本仍可读");
        assert_eq!(details.summary.version, "1.0.0", "{point:?}");
        assert_eq!(details.summary.state, PluginState::Active, "{point:?}");
        let (snapshot, binding) = reopened
            .authorization_with_binding(id)
            .expect("恢复后授权与绑定");
        assert_eq!(binding, old_binding, "{point:?}");
        assert!(binding >= snapshot.epoch, "{point:?}");
        assert_eq!(fs::read(data.join("state.txt")).expect("读取 v1"), b"v1");
        assert_clean_txn_dirs(&reopened);
    }

    // 2. Switched / HealthChecked / RollingBack：恢复旧版本与数据并提升绑定代次。
    for (point, fail_v2) in [
        (FaultPoint::RegistrySwitch, false),
        (FaultPoint::HealthChecked, false),
        (FaultPoint::RollingBackJournal, true),
    ] {
        let env = CrashEnv::new();
        let fake = Arc::new(CrashLifecycle::default());
        let manager = env.open(fake.clone());
        let v1 = env.write(&script_zip(id, "1.0.0"));
        install(&manager, &v1);
        let (_, old_binding) = manager.authorization_with_binding(id).expect("旧版本绑定");
        let data = manager.ensure_plugin_data_dir(id).expect("插件数据目录");
        fs::write(data.join("state.txt"), b"v1").expect("写入 v1 数据");
        if fail_v2 {
            *fake.fail_version.lock().expect("锁正常") = Some("2.0.0".to_owned());
            *fake.mutate.lock().expect("锁正常") = Some((
                "2.0.0".to_owned(),
                "state.txt".to_owned(),
                "v2-corrupt".to_owned(),
            ));
        }
        let v2 = env.write(&script_zip(id, "2.0.0"));
        let (preflight_id, approval) = prepare_confirm(&manager, &v2);
        manager.set_test_fault(Some(point));
        assert!(confirm_expect_crash(&manager, &preflight_id, &approval));
        drop(manager);
        strip_modern_journal_fields(&env.paths.plugin_data_dir());

        let reopened = env.open(Arc::new(NoopLifecycle));
        let report = reopened.recovery_report().expect("旧日志恢复报告");
        assert!(
            matches!(
                report.outcome,
                RecoveryOutcome::RolledBack { ref plugin_id, restored_version: Some(ref version), .. }
                    if plugin_id == id && version == "1.0.0"
            ),
            "{point:?}: {report:?}"
        );
        let details = reopened.get_plugin(id).expect("旧版本可读");
        assert_eq!(details.summary.version, "1.0.0", "{point:?}");
        assert_eq!(details.summary.state, PluginState::Active, "{point:?}");
        let (snapshot, binding) = reopened
            .authorization_with_binding(id)
            .expect("恢复后授权与绑定");
        assert!(binding > old_binding, "{point:?}: 绑定额必须推进");
        assert!(binding >= snapshot.epoch, "{point:?}");
        assert_eq!(
            fs::read(data.join("state.txt")).expect("读取恢复数据"),
            b"v1"
        );
        assert_clean_txn_dirs(&reopened);
    }

    // 3. Committed：保留已确认新版本，清理旧版本；新绑定高于旧记录且不低于 epoch。
    {
        let env = CrashEnv::new();
        let manager = env.open(Arc::new(NoopLifecycle));
        let v1 = env.write(&script_zip(id, "1.0.0"));
        install(&manager, &v1);
        let (_, old_binding) = manager.authorization_with_binding(id).expect("旧版本绑定");
        let v2 = env.write(&script_zip(id, "2.0.0"));
        let (preflight_id, approval) = prepare_confirm(&manager, &v2);
        manager.set_test_fault(Some(FaultPoint::CommittedJournal));
        assert!(confirm_expect_crash(&manager, &preflight_id, &approval));
        drop(manager);
        strip_modern_journal_fields(&env.paths.plugin_data_dir());

        let reopened = env.open(Arc::new(NoopLifecycle));
        let report = reopened.recovery_report().expect("旧日志恢复报告");
        assert!(
            matches!(
                report.outcome,
                RecoveryOutcome::CommitFinalized { ref plugin_id, ref version }
                    if plugin_id == id && version == "2.0.0"
            ),
            "{report:?}"
        );
        let details = reopened.get_plugin(id).expect("新版本可读");
        assert_eq!(details.summary.version, "2.0.0");
        assert_eq!(details.summary.state, PluginState::Active);
        let (snapshot, binding) = reopened
            .authorization_with_binding(id)
            .expect("提交后授权与绑定");
        assert!(binding > old_binding);
        assert!(binding >= snapshot.epoch);
        assert_clean_txn_dirs(&reopened);
    }

    // 4. 全新安装的旧日志在切换后中断：可恢复并标记 Failed，绑定代次同步提升。
    {
        let env = CrashEnv::new();
        let manager = env.open(Arc::new(NoopLifecycle));
        let v1 = env.write(&script_zip(id, "1.0.0"));
        let (preflight_id, approval) = prepare_confirm(&manager, &v1);
        manager.set_test_fault(Some(FaultPoint::RegistrySwitch));
        assert!(confirm_expect_crash(&manager, &preflight_id, &approval));
        drop(manager);
        strip_modern_journal_fields(&env.paths.plugin_data_dir());

        let reopened = env.open(Arc::new(NoopLifecycle));
        let report = reopened.recovery_report().expect("旧日志恢复报告");
        assert!(
            matches!(
                report.outcome,
                RecoveryOutcome::ActivationMarkedFailed { ref plugin_id, .. } if plugin_id == id
            ),
            "{report:?}"
        );
        let details = reopened.get_plugin(id).expect("失败记录可读");
        assert_eq!(details.summary.state, PluginState::Failed);
        let (snapshot, binding) = reopened
            .authorization_with_binding(id)
            .expect("失败记录授权与绑定");
        assert!(binding >= snapshot.epoch);
        assert_clean_txn_dirs(&reopened);
    }
}

/// 验证写入 RollingBack 日志失败返回挂起且读接口不暴露未确认新版本，重启后恢复旧版本与更高代次。
#[test]
fn rolling_back_journal_save_failure_blocks_reads_and_recovers_after_reopen() {
    let env = CrashEnv::new();
    let fake = Arc::new(CrashLifecycle::default());
    let manager = env.open(fake.clone());
    let v1 = env.write(&script_zip("com.example.soft", "1.0.0"));
    install(&manager, &v1);
    let data = manager
        .ensure_plugin_data_dir("com.example.soft")
        .expect("数据目录");
    fs::write(data.join("state.txt"), b"v1").expect("写入 v1 数据");
    let v2 = env.write(&script_zip("com.example.soft", "2.0.0"));
    let (preflight_id, approval) = prepare_confirm(&manager, &v2);
    *fake.fail_version.lock().expect("锁正常") = Some("2.0.0".to_owned());
    manager.set_test_soft_fault(Some(SoftFault::SaveRollingBackJournal));
    let error = manager
        .confirm_install(&preflight_id, &approval)
        .expect_err("写入回滚日志失败应返回 RollbackPending");
    assert_eq!(error.kind(), ManagerErrorKind::RollbackPending);
    assert_eq!(error.plugin_id(), Some("com.example.soft"));
    let failed_epoch = fake
        .health_epochs
        .lock()
        .expect("锁正常")
        .iter()
        .rev()
        .find(|(version, _)| version == "2.0.0")
        .map(|(_, epoch)| *epoch)
        .expect("记录失败 v2 代次");
    assert!(
        fake.stops
            .lock()
            .expect("锁正常")
            .contains(&("com.example.soft".to_owned(), StopReason::ActivationFailed))
    );
    assert!(manager.has_pending_transaction());
    assert!(manager.plugin_root().join("transaction.json").exists());
    assert_eq!(
        manager.get_plugin("com.example.soft").unwrap_err().kind(),
        ManagerErrorKind::TransactionPending
    );
    assert!(manager.list_plugins().is_empty());
    assert!(manager.active_commands().is_empty());
    assert_eq!(
        manager
            .registered_commands("com.example.soft")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    assert_eq!(
        manager
            .resolve_plugin_runtime("com.example.soft")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    assert_eq!(
        manager
            .authorization("com.example.soft")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    assert!(!manager.has_permission("com.example.soft", "storage"));
    assert!(!manager.has_network_permission("com.example.soft", "api.example.com"));
    assert_eq!(
        manager
            .plugin_data_dir("com.example.soft")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    assert_eq!(
        manager
            .ensure_plugin_data_dir("com.example.soft")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    assert_eq!(
        manager.list_retained_data().unwrap_err().kind(),
        ManagerErrorKind::TransactionPending
    );
    assert_eq!(
        manager
            .preflight(PackageSource::local(&v2))
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    assert_eq!(
        manager
            .disable_plugin("com.example.soft")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    drop(manager);

    let reopened = env.open(Arc::new(NoopLifecycle));
    let report = reopened.recovery_report().expect("恢复报告");
    assert!(
        matches!(
            &report.outcome,
            RecoveryOutcome::RolledBack {
                plugin_id,
                attempted_version,
                restored_version: Some(version),
            } if plugin_id == "com.example.soft"
                && attempted_version == "2.0.0"
                && version == "1.0.0"
        ),
        "{report:?}"
    );
    let details = reopened.get_plugin("com.example.soft").expect("恢复读取");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    assert!(details.summary.authorization.epoch > failed_epoch);
    assert_eq!(fs::read(data.join("state.txt")).expect("数据恢复"), b"v1");
    assert!(!reopened.has_pending_transaction());
    assert!(!reopened.plugin_root().join("transaction.json").exists());
    assert_eq!(reopened.active_commands().len(), 1);
}

/// 验证回滚后清理/删日志失败保持挂起、阻止后续写入并可重启重试，且不丢失其他插件状态。
#[test]
fn rollback_cleanup_failures_block_later_changes_and_retry_on_reopen() {
    for fault in [
        SoftFault::ClearJournalAfterRollback,
        SoftFault::CleanupAfterRollback,
    ] {
        let env = CrashEnv::new();
        let fake = Arc::new(CrashLifecycle::default());
        let manager = env.open(fake.clone());
        let a1 = env.write(&script_zip("com.example.a", "1.0.0"));
        let b1 = env.write(&script_zip("com.example.b", "1.0.0"));
        install(&manager, &a1);
        install(&manager, &b1);
        let data = manager
            .ensure_plugin_data_dir("com.example.a")
            .expect("数据目录");
        fs::write(data.join("state.txt"), b"a-v1").expect("写入数据");
        let a2 = env.write(&script_zip("com.example.a", "2.0.0"));
        let report = manager
            .preflight(PackageSource::local(&a2))
            .expect("预检 v2");
        *fake.fail_version.lock().expect("锁正常") = Some("2.0.0".to_owned());
        manager.set_test_soft_fault(Some(fault));
        let error = manager
            .confirm_install(
                &report.preflight_id,
                &InstallApproval::all(&report.manifest),
            )
            .expect_err("清理或删日志失败应返回 RollbackPending");
        assert_eq!(error.kind(), ManagerErrorKind::RollbackPending, "{fault:?}");
        assert!(manager.has_pending_transaction(), "{fault:?}");
        assert!(
            manager.plugin_root().join("transaction.json").exists(),
            "{fault:?} 应保留事务日志"
        );
        assert_eq!(
            manager.get_plugin("com.example.a").unwrap_err().kind(),
            ManagerErrorKind::TransactionPending
        );
        assert!(manager.list_plugins().is_empty());
        assert!(manager.active_commands().is_empty());
        assert!(!manager.has_permission("com.example.a", "storage"));
        assert_eq!(
            manager.disable_plugin("com.example.b").unwrap_err().kind(),
            ManagerErrorKind::TransactionPending
        );
        assert_eq!(
            manager
                .uninstall_plugin("com.example.b")
                .unwrap_err()
                .kind(),
            ManagerErrorKind::TransactionPending
        );
        drop(manager);

        let reopened = env.open(Arc::new(NoopLifecycle));
        let report = reopened.recovery_report().expect("恢复报告");
        assert!(
            matches!(
                &report.outcome,
                RecoveryOutcome::RolledBack {
                    restored_version: Some(version),
                    ..
                } if version == "1.0.0"
            ),
            "{fault:?}: {report:?}"
        );
        let details = reopened.get_plugin("com.example.a").expect("读取 A");
        assert_eq!(details.summary.version, "1.0.0", "{fault:?}");
        assert_eq!(details.summary.state, PluginState::Active, "{fault:?}");
        assert_eq!(
            fs::read(data.join("state.txt")).expect("数据恢复"),
            b"a-v1",
            "{fault:?}"
        );
        let details_b = reopened.get_plugin("com.example.b").expect("读取 B");
        assert_eq!(details_b.summary.state, PluginState::Active, "{fault:?}");
        assert_eq!(details_b.summary.version, "1.0.0", "{fault:?}");
        assert!(!reopened.has_pending_transaction(), "{fault:?}");
        assert!(
            !reopened.plugin_root().join("transaction.json").exists(),
            "{fault:?}"
        );
        assert_clean_txn_dirs(&reopened);
        // 恢复后后续合法操作可以正常执行并持久化。
        let disabled = reopened
            .disable_plugin("com.example.b")
            .expect("恢复后禁用 B");
        assert_eq!(disabled.state, PluginState::Disabled);
    }
}

/// 验证提交后清理或删日志失败不提前暴露新版本，重启保留已确认版本并清理干净。
#[test]
fn commit_cleanup_failures_block_reads_and_retry_on_reopen() {
    for fault in [
        SoftFault::ClearJournalAfterCommit,
        SoftFault::CleanupAfterCommit,
    ] {
        let env = CrashEnv::new();
        let manager = env.open(Arc::new(NoopLifecycle));
        let v1 = env.write(&script_zip("com.example.commit", "1.0.0"));
        let old_dir = install(&manager, &v1).install_dir.clone();
        let data = manager
            .ensure_plugin_data_dir("com.example.commit")
            .expect("数据目录");
        fs::write(data.join("state.txt"), b"commit-data").expect("写入数据");
        let v2 = env.write(&script_zip("com.example.commit", "2.0.0"));
        let report = manager.preflight(PackageSource::local(&v2)).expect("预检");
        manager.set_test_soft_fault(Some(fault));
        let error = manager
            .confirm_install(
                &report.preflight_id,
                &InstallApproval::all(&report.manifest),
            )
            .expect_err("提交清理失败应返回 RollbackPending");
        assert_eq!(error.kind(), ManagerErrorKind::RollbackPending, "{fault:?}");
        assert!(manager.has_pending_transaction(), "{fault:?}");
        assert!(manager.plugin_root().join("transaction.json").exists());
        assert_eq!(
            manager.get_plugin("com.example.commit").unwrap_err().kind(),
            ManagerErrorKind::TransactionPending
        );
        assert!(manager.list_plugins().is_empty());
        assert!(manager.active_commands().is_empty());
        assert!(!manager.has_permission("com.example.commit", "storage"));
        drop(manager);

        let reopened = env.open(Arc::new(NoopLifecycle));
        let report = reopened.recovery_report().expect("恢复报告");
        assert!(
            matches!(
                &report.outcome,
                RecoveryOutcome::CommitFinalized {
                    plugin_id,
                    version,
                } if plugin_id == "com.example.commit" && version == "2.0.0"
            ),
            "{fault:?}: {report:?}"
        );
        let details = reopened.get_plugin("com.example.commit").expect("读取");
        assert_eq!(details.summary.version, "2.0.0", "{fault:?}");
        assert_eq!(details.summary.state, PluginState::Active, "{fault:?}");
        assert_eq!(
            fs::read(data.join("state.txt")).expect("数据保留"),
            b"commit-data"
        );
        assert!(!old_dir.exists(), "{fault:?} 旧版本应清理");
        assert_eq!(reopened.active_commands().len(), 1);
        assert_eq!(reopened.active_commands()[0].plugin_version, "2.0.0");
        assert!(!reopened.has_pending_transaction(), "{fault:?}");
        assert_clean_txn_dirs(&reopened);
    }
}

/// 验证写 Committed 日志失败时保持挂起且读接口不暴露新版本，重启按未确认版本回滚。
#[test]
fn committed_journal_save_failure_blocks_reads_and_rolls_back_on_reopen() {
    let env = CrashEnv::new();
    let fake = Arc::new(CrashLifecycle::default());
    let manager = env.open(fake.clone());
    let v1 = env.write(&script_zip("com.example.commitlog", "1.0.0"));
    install(&manager, &v1);
    let data = manager
        .ensure_plugin_data_dir("com.example.commitlog")
        .expect("数据");
    fs::write(data.join("state.txt"), b"v1").expect("写数据");
    let v2 = env.write(&script_zip("com.example.commitlog", "2.0.0"));
    let report = manager.preflight(PackageSource::local(&v2)).expect("预检");
    manager.set_test_soft_fault(Some(SoftFault::SaveCommittedJournal));
    let error = manager
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect_err("提交日志失败应返回 RollbackPending");
    assert_eq!(error.kind(), ManagerErrorKind::RollbackPending);
    assert!(manager.has_pending_transaction());
    assert!(fake.stops.lock().expect("锁正常").contains(&(
        "com.example.commitlog".to_owned(),
        StopReason::ActivationFailed
    )));
    let failed_epoch = fake
        .health_epochs
        .lock()
        .expect("锁正常")
        .iter()
        .rev()
        .find(|(version, _)| version == "2.0.0")
        .map(|(_, epoch)| *epoch)
        .expect("记录 v2 代次");
    assert_eq!(
        manager
            .get_plugin("com.example.commitlog")
            .unwrap_err()
            .kind(),
        ManagerErrorKind::TransactionPending
    );
    assert!(manager.active_commands().is_empty());
    assert!(!manager.has_permission("com.example.commitlog", "storage"));
    drop(manager);

    let reopened = env.open(Arc::new(NoopLifecycle));
    let report = reopened.recovery_report().expect("恢复报告");
    assert!(
        matches!(
            &report.outcome,
            RecoveryOutcome::RolledBack {
                restored_version: Some(version),
                ..
            } if version == "1.0.0"
        ),
        "{report:?}"
    );
    let details = reopened.get_plugin("com.example.commitlog").expect("读取");
    assert_eq!(details.summary.version, "1.0.0");
    assert_eq!(details.summary.state, PluginState::Active);
    assert!(details.summary.authorization.epoch > failed_epoch);
    assert_eq!(fs::read(data.join("state.txt")).expect("数据"), b"v1");
    assert_clean_txn_dirs(&reopened);
}

/// 验证残留 RollingBack 日志只修补目标插件、不覆盖其他插件后续合法变更，且重复恢复不重复递增。
#[test]
fn stale_journal_recovery_preserves_later_changes_and_is_idempotent() {
    let env = CrashEnv::new();
    let manager = env.open(Arc::new(NoopLifecycle));
    let a1 = env.write(&script_zip("com.example.stale.a", "1.0.0"));
    let b1 = env.write(&script_zip("com.example.stale.b", "1.0.0"));
    install(&manager, &a1);
    install(&manager, &b1);
    let root = manager.paths().plugin_data_dir().to_path_buf();
    let before_b_disable = load_registry(&root).expect("读取注册表");
    let a_before = before_b_disable
        .plugins
        .get("com.example.stale.a")
        .cloned()
        .expect("A 记录");
    let attempted = a_before.authorization.epoch.saturating_add(1);
    manager
        .disable_plugin("com.example.stale.b")
        .expect("禁用 B");
    drop(manager);

    let stale = InstallJournal {
        schema_version: 1,
        txn_id: "stale-txn".to_owned(),
        plugin_id: "com.example.stale.a".to_owned(),
        target_version: "2.0.0".to_owned(),
        target_install_dir: "com.example.stale.a/versions/2.0.0-stale-txn".to_owned(),
        previous_registry: before_b_disable.clone(),
        has_previous_active: true,
        backup_rel: None,
        data_existed_before: false,
        attempted_epoch: attempted,
        failure: Some(FailureInfo::new(
            ManagerErrorKind::ActivationFailed,
            "stale-recovery",
            "模拟残留回滚日志",
            true,
            now_unix_ms(),
        )),
        phase: JournalPhase::RollingBack,
        started_at_unix_ms: now_unix_ms(),
    };
    save_journal(&root, &stale).expect("写入残留日志");
    let reopened = env.open(Arc::new(NoopLifecycle));
    let report = reopened.recovery_report().expect("恢复报告");
    assert!(matches!(report.outcome, RecoveryOutcome::RolledBack { .. }));
    let b = reopened.get_plugin("com.example.stale.b").expect("读取 B");
    assert_eq!(
        b.summary.state,
        PluginState::Disabled,
        "B 的后续禁用不得被旧快照覆盖"
    );
    assert_eq!(b.summary.version, "1.0.0");
    let a = reopened.get_plugin("com.example.stale.a").expect("读取 A");
    assert_eq!(a.summary.version, "1.0.0");
    let expected_epoch = a_before
        .authorization
        .epoch
        .max(attempted)
        .saturating_add(1);
    assert_eq!(a.summary.authorization.epoch, expected_epoch);
    let revision_after_first = load_registry(&root).expect("读取注册表").revision;
    assert!(!root.join("transaction.json").exists());

    // 重复写入同一残留日志并重新打开：不重复递增 revision/epoch，也不覆盖后续状态变化。
    save_journal(&root, &stale).expect("再次写入残留日志");
    drop(reopened);
    let reopened = env.open(Arc::new(NoopLifecycle));
    let a = reopened
        .get_plugin("com.example.stale.a")
        .expect("再次读取 A");
    assert_eq!(a.summary.authorization.epoch, expected_epoch);
    assert_eq!(
        load_registry(&root).expect("读取注册表").revision,
        revision_after_first
    );
    assert_eq!(
        reopened
            .get_plugin("com.example.stale.b")
            .expect("再次读取 B")
            .summary
            .state,
        PluginState::Disabled
    );

    // 目标插件之后被合法禁用：残留日志恢复也不能把它改回 Active 或重复递增代次。
    reopened
        .disable_plugin("com.example.stale.a")
        .expect("禁用 A");
    let revision_after_disable = load_registry(&root).expect("读取").revision;
    let a_epoch_after_disable = reopened
        .get_plugin("com.example.stale.a")
        .expect("读取 A")
        .summary
        .authorization
        .epoch;
    save_journal(&root, &stale).expect("第三次写入残留日志");
    drop(reopened);
    let reopened = env.open(Arc::new(NoopLifecycle));
    let a = reopened.get_plugin("com.example.stale.a").expect("读取 A");
    assert_eq!(a.summary.state, PluginState::Disabled);
    assert_eq!(a.summary.authorization.epoch, a_epoch_after_disable);
    assert_eq!(
        load_registry(&root).expect("读取").revision,
        revision_after_disable
    );
    assert_eq!(
        reopened
            .get_plugin("com.example.stale.b")
            .expect("读取 B")
            .summary
            .state,
        PluginState::Disabled
    );
}

/// 验证崩溃恢复后的回滚代次高于失败尝试，之后卸载并重启重装继续严格递增。
#[test]
fn crash_recovery_then_uninstall_reinstall_keeps_epoch_monotonic() {
    let env = CrashEnv::new();
    let manager = env.open(Arc::new(NoopLifecycle));
    let v1 = env.write(&script_zip("com.example.epochcrash", "1.0.0"));
    install(&manager, &v1);
    let data = manager
        .ensure_plugin_data_dir("com.example.epochcrash")
        .expect("数据目录");
    fs::write(data.join("state.txt"), b"v1").expect("写入数据");
    let v2 = env.write(&script_zip("com.example.epochcrash", "2.0.0"));
    let (preflight_id, approval) = prepare_confirm(&manager, &v2);
    manager.set_test_fault(Some(FaultPoint::RegistrySwitch));
    assert!(confirm_expect_crash(&manager, &preflight_id, &approval));
    drop(manager);

    let root = env.paths.plugin_data_dir();
    let attempted = load_registry(&root)
        .expect("读取注册表")
        .epoch_watermarks
        .get("com.example.epochcrash")
        .copied()
        .expect("失败尝试已落盘水位");
    let reopened = env.open(Arc::new(NoopLifecycle));
    let report = reopened.recovery_report().expect("恢复报告");
    assert!(matches!(report.outcome, RecoveryOutcome::RolledBack { .. }));
    let rolled_back_epoch = reopened
        .get_plugin("com.example.epochcrash")
        .expect("读取恢复后旧版本")
        .summary
        .authorization
        .epoch;
    assert!(
        rolled_back_epoch > attempted,
        "恢复代次 {rolled_back_epoch} 必须大于失败尝试水位 {attempted}"
    );
    assert_eq!(fs::read(data.join("state.txt")).expect("数据恢复"), b"v1");
    reopened
        .uninstall_plugin("com.example.epochcrash")
        .expect("卸载");
    drop(reopened);

    let reopened = env.open(Arc::new(NoopLifecycle));
    let report = reopened
        .preflight(PackageSource::local(&v1))
        .expect("重装预检");
    let receipt = reopened
        .confirm_install(
            &report.preflight_id,
            &InstallApproval::all(&report.manifest),
        )
        .expect("重启后重装");
    assert!(
        receipt.authorization.epoch > rolled_back_epoch,
        "重装代次 {} 必须大于回滚代次 {rolled_back_epoch}",
        receipt.authorization.epoch
    );
}
