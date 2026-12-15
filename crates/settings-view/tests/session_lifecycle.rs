// @author kongweiguang

//! P25v3 设置生命周期回归：跨视图共享操作锁、关闭旧会话拒绝排队写入，以及恢复前
//! 关闭会话并等待旧 worker/事务退出，避免旧连接与新视图/备份恢复并发写配置。
//!
//! 使用真实隔离 SQLite 与 P11 管理器、注入可阻塞宿主端口；不访问真实系统设置或用户数据。

mod support;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use runba_infrastructure::{LogConfig, SqliteConfig, StoragePaths};
use runba_plugin_manager::{
    InstallApproval, LifecycleError, ManagerConfig, NoopLifecycle, PackageSource, PluginLifecycle,
    PluginManager, StopReason,
};
use runba_settings_view::{
    AliasBinding, AliasSync, FontSize, HostReadback, HostSessionId, LAUNCHER_STATE_KEY,
    MemoryHostPort, PortError, SETTINGS_KEY, SETTINGS_NAMESPACE, SettingsHostEffect,
    SettingsHostPort, SettingsSection, SettingsService, SettingsState, ThemeSetting,
    block_on_handle,
};

/// 读取互斥锁；测试端口只保存内存状态，锁中毒仍继续以便暴露真正断言。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 可阻塞一次宿主应用调用的内存端口；模拟旧 worker 等待主线程应答时关闭/恢复的场景。
struct BlockingHost {
    inner: MemoryHostPort,
    sessions: Mutex<(u64, BTreeSet<u64>)>,
    gate: Mutex<Option<Arc<ApplyGate>>>,
}

/// 宿主应用闸门；读取到达后进入并等待测试释放或会话关闭取消。
struct ApplyGate {
    state: Mutex<GateState>,
    condvar: Condvar,
}

/// 闸门状态；`consumed` 确保只有第一个应用请求被阻塞。
#[derive(Default)]
struct GateState {
    armed: bool,
    consumed: bool,
    entered: bool,
    released: bool,
    cancelled: bool,
    session: Option<u64>,
}

impl ApplyGate {
    /// 创建未武装闸门；默认不阻塞任何宿主调用。
    fn new() -> Self {
        Self {
            state: Mutex::new(GateState::default()),
            condvar: Condvar::new(),
        }
    }

    /// 标记只阻塞下一次宿主应用；测试随后等待 `entered` 再关闭/恢复或放行。
    fn arm(&self) {
        lock(&self.state).armed = true;
    }

    /// 有界等待第一个应用请求进入闸门，避免实现缺陷导致测试永久卡住。
    fn wait_entered(&self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut state = lock(&self.state);
        while !state.entered {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (guard, timeout) = self
                .condvar
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
            if timeout.timed_out() && !state.entered {
                return false;
            }
        }
        true
    }

    /// 放行阻塞中的宿主应用请求；可重复调用。
    fn release(&self) {
        lock(&self.state).released = true;
        self.condvar.notify_all();
    }

    /// 关闭指定会话时取消对应阻塞请求并唤醒等待线程。
    fn cancel_session(&self, session: u64) {
        let mut state = lock(&self.state);
        if state.session == Some(session) {
            state.cancelled = true;
            self.condvar.notify_all();
        }
    }

    /// 若闸门已武装，标记进入并阻塞到释放或取消；取消返回稳定会话关闭错误。
    fn enter_if_armed(&self, session: HostSessionId) -> Result<(), PortError> {
        let mut state = lock(&self.state);
        if !state.armed || state.consumed {
            return Ok(());
        }
        state.consumed = true;
        state.entered = true;
        state.session = Some(session.0);
        self.condvar.notify_all();
        while !state.released && !state.cancelled {
            state = self
                .condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if state.cancelled {
            Err(PortError::new(
                "host-session-closed",
                "设置会话已关闭，旧请求已拒绝",
            ))
        } else {
            Ok(())
        }
    }
}

impl BlockingHost {
    /// 创建空内存端口并登记初始默认期望值。
    fn new() -> Self {
        Self {
            inner: MemoryHostPort::new(&SettingsState::default()),
            sessions: Mutex::new((0, BTreeSet::new())),
            gate: Mutex::new(None),
        }
    }

    /// 武装一次宿主应用闸门并返回句柄供测试同步。
    fn arm_gate(&self) -> Arc<ApplyGate> {
        let gate = Arc::new(ApplyGate::new());
        gate.arm();
        *lock(&self.gate) = Some(gate.clone());
        gate
    }

    /// 从底层内存端口读取实际生效状态供断言。
    fn applied(&self) -> SettingsState {
        self.inner.applied()
    }

    /// 校验包装会话仍活动，旧窗口请求直接拒绝而不触达底层状态。
    fn ensure_session(&self, session: HostSessionId) -> Result<(), PortError> {
        let guard = lock(&self.sessions);
        if session.0 != 0 && guard.1.contains(&session.0) {
            Ok(())
        } else {
            Err(PortError::new(
                "host-session-closed",
                "设置会话已关闭，旧请求已拒绝",
            ))
        }
    }
}

impl SettingsHostPort for BlockingHost {
    /// 分配递增会话号并登记到包装状态表。
    fn open_session(&self) -> HostSessionId {
        let mut guard = lock(&self.sessions);
        guard.0 = guard.0.saturating_add(1).max(1);
        let id = guard.0;
        guard.1.insert(id);
        HostSessionId(id)
    }

    /// 关闭会话并取消正在等待该会话的阻塞应用请求。
    fn close_session(&self, session: HostSessionId) {
        lock(&self.sessions).1.remove(&session.0);
        if let Some(gate) = lock(&self.gate).clone() {
            gate.cancel_session(session.0);
        }
    }

    /// 直接应用入口（旧测试兼容）；不经过会话校验。
    fn apply_section(
        &self,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        self.inner.apply_section(section, state)
    }

    /// 直接读取入口（旧测试兼容）。
    fn read_section(&self, section: SettingsSection) -> Result<HostReadback, PortError> {
        self.inner.read_section(section)
    }

    /// 会话校验后应用；若闸门已武装则阻塞以便测试关闭/恢复竞态。
    fn apply_section_for(
        &self,
        session: HostSessionId,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        self.ensure_session(session)?;
        let gate = lock(&self.gate).clone();
        if let Some(gate) = gate {
            gate.enter_if_armed(session)?;
        }
        self.inner.apply_section(section, state)
    }

    /// 会话校验后回读，确保旧会话后续回读也被拒绝。
    fn read_section_for(
        &self,
        session: HostSessionId,
        section: SettingsSection,
    ) -> Result<HostReadback, PortError> {
        self.ensure_session(session)?;
        self.inner.read_section(section)
    }
}

/// 隔离测试环境：临时工作区、真实 SQLite/P11 与可阻塞宿主端口。
struct LifecycleEnv {
    workspace: runba_infrastructure::IsolatedWorkspace,
    runtime: tokio::runtime::Runtime,
    manager: PluginManager,
    host: Arc<BlockingHost>,
    service: SettingsService,
}

/// 模拟撤销权限已持久化但停止插件实例失败的生命周期；其余停止类型保持成功。
struct FailingRevokeLifecycle;

impl PluginLifecycle for FailingRevokeLifecycle {
    /// 仅 PermissionRevoked 停止返回失败，验证服务仍投递撤权副作用。
    fn stop_instance(&self, _plugin_id: &str, reason: StopReason) -> Result<(), LifecycleError> {
        if matches!(reason, StopReason::PermissionRevoked) {
            Err(LifecycleError::new("模拟停止插件实例失败"))
        } else {
            Ok(())
        }
    }
}

impl LifecycleEnv {
    /// 创建仅写入系统临时目录的隔离环境。
    fn new(label: &str) -> Self {
        Self::new_with_lifecycle(label, Arc::new(NoopLifecycle))
    }

    /// 按指定生命周期构造隔离环境，供撤权停止失败等边界回归使用。
    fn new_with_lifecycle(label: &str, lifecycle: Arc<dyn PluginLifecycle>) -> Self {
        let workspace = runba_infrastructure::IsolatedWorkspace::create(label).expect("隔离工作区");
        let paths = StoragePaths::under_root(
            runba_infrastructure::StorageEnvironment::Test,
            workspace.root(),
        )
        .expect("隔离路径");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("测试运行时");
        let manager = PluginManager::open(paths.clone(), ManagerConfig::default(), lifecycle)
            .expect("P11 管理器");
        let host = Arc::new(BlockingHost::new());
        let service = SettingsService::new(
            runba_infrastructure::StorageService::open_blocking(
                runtime.handle().clone(),
                paths,
                SqliteConfig::default(),
                LogConfig::default(),
            )
            .expect("P06 存储"),
            runtime.handle().clone(),
            manager.clone(),
            host.clone(),
        );
        Self {
            workspace,
            runtime,
            manager,
            host,
            service,
        }
    }

    /// 在隔离工作区安装真实测试插件，供权限撤销副作用在关闭会话后仍可达的回归使用。
    fn install_plugin(&self, id: &str, permissions: &[&str]) -> String {
        let bytes = support::build_plugin_package(id, "P25v4 隔离插件", permissions);
        let path = self.workspace.root().join(format!("{id}.runba"));
        std::fs::write(&path, bytes).expect("写入隔离插件包");
        let report = self
            .manager
            .preflight(PackageSource::local(&path))
            .expect("预检隔离插件");
        let approval = InstallApproval::all(&report.manifest);
        self.manager
            .confirm_install(&report.preflight_id, &approval)
            .expect("确认安装隔离插件");
        id.to_owned()
    }
}

impl Drop for LifecycleEnv {
    /// 先结束服务生命周期并释放句柄再清理隔离目录，避免 Windows 占用文件。
    fn drop(&mut self) {
        self.service.close_for_restore_and_wait();
        let _ = lock(&self.host.gate).take();
        let _ = self.workspace.cleanup();
    }
}

/// 在工作线程运行设置操作并返回带超时的结果通道，避免断言线程永久阻塞。
fn spawn_operation<F>(work: F) -> mpsc::Receiver<String>
where
    F: FnOnce() -> String + Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver
}

/// 有界等待线程结果，超时视为并发实现卡死测试失败。
fn wait_result(receiver: mpsc::Receiver<String>, label: &str) -> String {
    match receiver.recv_timeout(Duration::from_secs(8)) {
        Ok(value) => value,
        Err(RecvTimeoutError::Timeout) => panic!("{label} 超时未返回"),
        Err(RecvTimeoutError::Disconnected) => panic!("{label} 线程异常退出"),
    }
}

/// 关闭旧窗口会话后：已运行事务可完成，排队旧事务被拒绝，新窗口事务在共享锁后覆盖为最新。
#[test]
fn closed_view_session_rejects_queued_worker_and_serializes_new_view_writes() {
    let env = LifecycleEnv::new("p25v3-session-close");
    let old_view = env.service.fork_session();
    let gate = env.host.arm_gate();

    let old_active = spawn_operation({
        let service = old_view.clone();
        move || match service.set_theme(ThemeSetting::Light) {
            Ok(outcome) => format!("ok:{:?}", outcome.state.appearance.theme),
            Err(error) => format!("err:{}:{}", error.code(), error.operation()),
        }
    });
    assert!(gate.wait_entered(), "旧事务应已进入宿主应用等待");

    let old_queued = spawn_operation({
        let service = old_view.clone();
        move || match service.set_font_size(FontSize::Large) {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("err:{}:{}", error.code(), error.operation()),
        }
    });

    let new_view = env.service.fork_session();
    let new_write = spawn_operation({
        let service = new_view.clone();
        move || match service.set_theme(ThemeSetting::Dark) {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("err:{}:{}", error.code(), error.operation()),
        }
    });

    // 等待旧事务持锁期间，新写入不能完成（共享操作锁串行化）。
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        matches!(new_write.try_recv(), Err(TryRecvError::Empty)),
        "旧事务持锁期间新窗口写入不得并发完成"
    );

    old_view.close_session();
    gate.release();

    let active_result = wait_result(old_active, "旧活动事务");
    let queued_result = wait_result(old_queued, "旧排队事务");
    let new_result = wait_result(new_write, "新窗口事务");
    assert!(active_result.starts_with("ok:"), "{active_result}");
    assert!(
        queued_result.starts_with("err:port:settings-session"),
        "关闭会话后排队旧事务必须被拒绝：{queued_result}"
    );
    assert_eq!(new_result, "ok", "新窗口事务应在共享锁后成功");

    let final_state = env.service.load().expect("加载最终设置");
    assert_eq!(final_state.appearance.theme, ThemeSetting::Dark);
    assert_ne!(final_state.appearance.font_size, FontSize::Large);
    assert_eq!(env.host.applied().appearance.theme, ThemeSetting::Dark);
    assert!(old_view.set_theme(ThemeSetting::Light).is_err());
}

/// 恢复关闭生命周期：无需释放宿主闸门即可取消等待、回滚已持久化候选并等待旧线程退出。
#[test]
fn restore_close_cancels_active_host_wait_and_rolls_back_without_leaking_old_session() {
    let env = LifecycleEnv::new("p25v3-restore-close");
    let old_view = env.service.fork_session();
    let gate = env.host.arm_gate();

    let active = spawn_operation({
        let service = old_view.clone();
        move || match service.set_theme(ThemeSetting::Light) {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("err:{}:{}", error.code(), error.operation()),
        }
    });
    assert!(gate.wait_entered(), "恢复前旧事务应进入宿主阻塞");
    let queued = spawn_operation({
        let service = old_view.clone();
        move || match service.set_font_size(FontSize::Large) {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("err:{}:{}", error.code(), error.operation()),
        }
    });

    // close_for_restore_and_wait 必须在旧 worker 仍阻塞时通过关闭会话取消它并等待退出。
    env.service.close_for_restore_and_wait();
    let active_result = wait_result(active, "恢复前活动事务");
    let queued_result = wait_result(queued, "恢复前排队事务");
    assert!(active_result.starts_with("err:"), "{active_result}");
    assert!(queued_result.starts_with("err:"), "{queued_result}");
    assert!(!env.host.applied().appearance.theme.eq(&ThemeSetting::Light));

    // 恢复到原状态前，旧候选 Light 的持久化已被回滚（无旧值时键不存在或等于默认）。
    let stored = block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY),
    )
    .expect("读取持久化设置");
    if let Some(value) = stored {
        let state: SettingsState = serde_json::from_value(value).expect("解析设置");
        assert_ne!(state.appearance.theme, ThemeSetting::Light);
    }

    // 恢复后的新服务重新建立会话，不受旧生命周期 closing 影响。
    let new_service = SettingsService::new(
        env.service.storage().clone(),
        env.runtime.handle().clone(),
        env.manager.clone(),
        env.host.clone(),
    );
    new_service
        .set_theme(ThemeSetting::Dark)
        .expect("恢复后新服务写入");
    assert_eq!(
        new_service.load().expect("读取").appearance.theme,
        ThemeSetting::Dark
    );
    assert_eq!(env.host.applied().appearance.theme, ThemeSetting::Dark);
    drop(new_service);
}

/// 成功事务的历史清除/权限撤销副作用在窗口会话关闭后仍留存在共享队列，
/// 恢复关闭生命周期时清空，避免旧窗口丢弃 worker 结果后宿主脱节或恢复后误用。
#[test]
fn committed_effects_survive_closed_view_session_and_clear_before_restore() {
    let env = LifecycleEnv::new("p25v4-settings-effects");
    let plugin_id = env.install_plugin("com.example.p25v4", &["storage"]);
    block_on_handle(
        env.runtime.handle(),
        env.service.storage().settings_set(
            "app",
            LAUNCHER_STATE_KEY,
            serde_json::json!({
                "version": 1,
                "aliases": {"app:demo": "demo"},
                "pinnedIds": ["app:demo"],
                "recentIds": ["app:demo"],
                "history": [{"id": "app:demo", "query": "demo"}]
            }),
        ),
    )
    .expect("写入隔离启动器状态");

    let old_view = env.service.fork_session();
    let report = old_view.clear_search_history().expect("清除搜索历史");
    assert_eq!(report.removed_history_entries, 1);
    assert_eq!(report.removed_recent_entries, 1);
    let revoked = old_view
        .revoke_permission(&plugin_id, "storage")
        .expect("撤销插件权限");
    assert!(
        revoked
            .snapshot
            .revoked
            .iter()
            .any(|item| item == "storage")
    );

    // 视图在 worker 返回前关闭会丢弃 WorkerMessage 且不再发事件；副作用队列必须仍在。
    old_view.close_session();
    assert!(old_view.clear_search_history().is_err());
    let effects = env.service.take_host_effects();
    assert_eq!(effects.len(), 2, "应保留两条已提交事务副作用：{effects:?}");
    assert!(matches!(
        &effects[0],
        SettingsHostEffect::HistoryCleared { report: cleared, generation }
            if cleared.removed_history_entries == 1
                && cleared.removed_recent_entries == 1
                && *generation == 1
    ));
    assert!(matches!(
        &effects[1],
        SettingsHostEffect::PluginPermissionsChanged(outcome)
            if outcome.plugin_id == plugin_id
                && outcome.permission == "storage"
                && outcome.snapshot.revoked.iter().any(|item| item == "storage")
    ));

    // 恢复替换数据库前必须清空未消费的旧副作用，防止作用到恢复后的新宿主。
    env.service
        .clear_search_history()
        .expect("空历史清除仍形成成功回执");
    env.service.close_for_restore_and_wait();
    assert!(env.service.take_host_effects().is_empty());
}

/// 历史清除提交会唤醒宿主并记录代次；旧代次启动器快照不得恢复已清除历史，
/// 同时保留同一快照中的新别名/固定项；新代次写入仍可记录清除后的新事件。
#[test]
fn history_clear_wake_and_generation_reject_stale_launcher_state() {
    let env = LifecycleEnv::new("p25v5-history-generation");
    block_on_handle(
        env.runtime.handle(),
        env.service.storage().settings_set(
            "app",
            LAUNCHER_STATE_KEY,
            serde_json::json!({
                "version": 1,
                "aliases": {"app:demo": "demo"},
                "pinnedIds": ["app:pin"],
                "recentIds": ["app:old"],
                "history": [{"id": "app:old", "query": "old"}]
            }),
        ),
    )
    .expect("写入启动器旧状态");
    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_counter = Arc::clone(&wakes);
    env.service.set_wake_notifier(Arc::new(move || {
        wake_counter.fetch_add(1, Ordering::SeqCst);
    }));

    let report = env.service.clear_search_history().expect("清除历史");
    assert_eq!(report.removed_history_entries, 1);
    assert_eq!(report.removed_recent_entries, 1);
    let generation = env.service.launcher_history_generation();
    assert_eq!(generation, 1);
    assert!(wakes.load(Ordering::SeqCst) >= 1, "副作用入队必须唤醒宿主");
    let effects = env.service.take_host_effects();
    assert!(matches!(
        effects.as_slice(),
        [SettingsHostEffect::HistoryCleared {
            report: cleared,
            generation: effect_generation,
        }] if cleared.removed_history_entries == 1 && *effect_generation == 1
    ));

    // 旧代次快照仍可能来自退出/关窗前的内存状态：必须剥离历史与最近，但保留新别名/固定项。
    env.service
        .persist_launcher_state(
            serde_json::json!({
                "version": 1,
                "aliases": {"app:demo": "renamed"},
                "pinnedIds": ["app:pin", "app:newpin"],
                "recentIds": ["app:old"],
                "history": [{"id": "app:old", "query": "old"}]
            }),
            None,
            0,
        )
        .expect("旧代次写入应收敛历史字段");
    let stored = block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_get("app", LAUNCHER_STATE_KEY),
    )
    .expect("读取启动器状态")
    .expect("状态存在");
    assert_eq!(stored["recentIds"], serde_json::json!([]));
    assert_eq!(stored["history"], serde_json::json!([]));
    assert_eq!(
        stored["aliases"],
        serde_json::json!({"app:demo": "renamed"})
    );
    assert_eq!(
        stored["pinnedIds"],
        serde_json::json!(["app:pin", "app:newpin"])
    );

    // 已观察新代次后的正常持久化可记录清除之后产生的新历史。
    env.service
        .persist_launcher_state(
            serde_json::json!({
                "version": 1,
                "aliases": {"app:demo": "renamed"},
                "pinnedIds": ["app:pin", "app:newpin"],
                "recentIds": ["app:fresh"],
                "history": [{"id": "app:fresh", "query": "fresh"}]
            }),
            None,
            generation,
        )
        .expect("新代次写入应生效");
    let stored = block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_get("app", LAUNCHER_STATE_KEY),
    )
    .expect("读取启动器状态")
    .expect("状态存在");
    assert_eq!(stored["recentIds"], serde_json::json!(["app:fresh"]));
    assert_eq!(stored["history"][0]["id"], "app:fresh");
}

/// 主窗口别名持久化与设置页事务共用操作锁：设置事务阻塞期间别名写入排队，
/// 放行后两者字段都保留，不再出现 settings.v1 读改写旧主题覆盖新主题。
#[test]
fn alias_persistence_and_settings_transaction_serialize_without_lost_update() {
    let env = LifecycleEnv::new("p25v5-alias-concurrent");
    let gate = env.host.arm_gate();
    let theme_write = spawn_operation({
        let service = env.service.clone();
        move || match service.set_theme(ThemeSetting::Dark) {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("err:{}:{}", error.code(), error.operation()),
        }
    });
    assert!(gate.wait_entered(), "主题事务应持锁等待宿主回读");
    let alias_write = spawn_operation({
        let service = env.service.clone();
        move || {
            let launcher = serde_json::json!({
                "version": 1,
                "aliases": {"app:alpha": "demo"},
                "pinnedIds": ["app:alpha"],
                "recentIds": ["app:alpha"],
                "history": [{"id": "app:alpha", "query": "demo"}]
            });
            match service.persist_launcher_state(
                launcher,
                Some(vec![AliasBinding {
                    item_id: "app:alpha".to_owned(),
                    alias: "demo".to_owned(),
                }]),
                0,
            ) {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("err:{}:{}", error.code(), error.operation()),
            }
        }
    });
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        matches!(alias_write.try_recv(), Err(TryRecvError::Empty)),
        "别名持久化必须等待设置事务释放操作锁"
    );
    gate.release();
    assert_eq!(wait_result(theme_write, "主题事务"), "ok");
    assert_eq!(wait_result(alias_write, "别名持久化"), "ok");

    let state = env.service.load().expect("读取最终设置");
    assert_eq!(state.appearance.theme, ThemeSetting::Dark);
    assert!(
        state
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:alpha" && binding.alias == "demo")
    );
    let launcher = block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_get("app", LAUNCHER_STATE_KEY),
    )
    .expect("读取启动器状态")
    .expect("启动器状态存在");
    assert_eq!(
        launcher["aliases"],
        serde_json::json!({"app:alpha": "demo"})
    );
    assert_eq!(launcher["history"][0]["id"], "app:alpha");
}

/// 撤权已持久化但停止实例失败时，服务仍返回错误且必须投递撤权副作用，
/// 使宿主刷新命令、清理显式资源并关闭旧面板，关窗后也不丢失。
#[test]
fn revoke_stop_failure_still_emits_permission_effect_after_session_close() {
    let env = LifecycleEnv::new_with_lifecycle(
        "p25v5-revoke-stop-failed",
        Arc::new(FailingRevokeLifecycle),
    );
    let plugin_id = env.install_plugin("com.example.p25v5", &["storage"]);
    let old_view = env.service.fork_session();
    let error = old_view
        .revoke_permission(&plugin_id, "storage")
        .expect_err("停止失败仍应把错误返回界面");
    assert_eq!(error.code(), "plugin");
    old_view.close_session();
    let authorization = env.manager.authorization(&plugin_id).expect("回读授权");
    assert!(authorization.revoked.iter().any(|item| item == "storage"));
    let effects = env.service.take_host_effects();
    assert!(
        matches!(
            effects.as_slice(),
            [SettingsHostEffect::PluginPermissionsChanged(outcome)]
                if outcome.plugin_id == plugin_id
                    && outcome.permission == "storage"
                    && outcome.snapshot.revoked.iter().any(|item| item == "storage")
        ),
        "停止失败后必须保留撤权副作用：{effects:?}"
    );
}

/// 复现 P25rx2 第 2 项阻塞交错：设置页新别名事务持有操作锁时，主窗口旧快照
/// 排队等待；放行后旧条目被跳过、无关条目仍合并入最新设置快照，重启后保持新值。
#[test]
fn stale_launcher_alias_snapshot_preserves_blocked_settings_alias_and_merges_unrelated() {
    let env = LifecycleEnv::new("p25v6-alias-blocked");
    let observed_revision = env.service.alias_revision();
    let gate = env.host.arm_gate();
    let settings_write = spawn_operation({
        let service = env.service.clone();
        move || match service.upsert_alias("app:x", "settings-new") {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("err:{}:{}", error.code(), error.operation()),
        }
    });
    assert!(gate.wait_entered(), "设置页别名事务应持锁等待宿主回读");
    let stale_write = spawn_operation({
        let service = env.service.clone();
        move || {
            let launcher = serde_json::json!({
                "version": 1,
                "aliases": {"app:x": "launcher-old", "app:y": "keep"},
                "pinnedIds": [],
                "recentIds": ["app:y"],
                "history": [{"id": "app:y", "query": "keep"}]
            });
            match service.persist_launcher_state_with_alias_sync(
                launcher,
                Some(AliasSync {
                    base: Vec::new(),
                    desired: vec![
                        AliasBinding {
                            item_id: "app:x".to_owned(),
                            alias: "launcher-old".to_owned(),
                        },
                        AliasBinding {
                            item_id: "app:y".to_owned(),
                            alias: "keep".to_owned(),
                        },
                    ],
                    observed_revision,
                }),
                0,
            ) {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("err:{}:{}", error.code(), error.operation()),
            }
        }
    });
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        matches!(stale_write.try_recv(), Err(TryRecvError::Empty)),
        "旧别名快照必须等待设置事务释放操作锁"
    );
    gate.release();
    assert_eq!(wait_result(settings_write, "设置页别名事务"), "ok");
    assert_eq!(wait_result(stale_write, "旧别名快照"), "ok");

    let state = env.service.load().expect("读取最终设置");
    assert!(
        state
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:x" && binding.alias == "settings-new")
    );
    assert!(
        state
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:y" && binding.alias == "keep")
    );
    let launcher = block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_get("app", LAUNCHER_STATE_KEY),
    )
    .expect("读取启动器状态")
    .expect("启动器状态存在");
    assert_eq!(
        launcher["aliases"],
        serde_json::json!({"app:x": "settings-new", "app:y": "keep"})
    );
    assert_eq!(launcher["history"][0]["id"], "app:y");

    let reopened = SettingsService::new(
        env.service.storage().clone(),
        env.runtime.handle().clone(),
        env.manager.clone(),
        env.host.clone(),
    );
    let restarted = reopened.load().expect("重启后读取设置");
    assert!(
        restarted
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:x" && binding.alias == "settings-new")
    );
    assert!(
        restarted
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:y" && binding.alias == "keep")
    );
    drop(reopened);
}

/// 兼容整组入口也不得覆盖设置页新别名；主窗口删除正常生效，设置页并发删除后
/// 旧观察版本的“新增”快照不得把已删除条目复活。
#[test]
fn legacy_alias_snapshot_and_deletions_keep_settings_authority() {
    let env = LifecycleEnv::new("p25v6-alias-delete");
    block_on_handle(
        env.runtime.handle(),
        env.service.storage().settings_set(
            "app",
            LAUNCHER_STATE_KEY,
            serde_json::json!({
                "version": 1,
                "aliases": {"app:x": "launcher-old"},
                "pinnedIds": [],
                "recentIds": [],
                "history": []
            }),
        ),
    )
    .expect("写入旧启动器状态");
    env.service
        .upsert_alias("app:x", "settings-new")
        .expect("设置页保存新别名");
    env.service
        .persist_launcher_state(
            serde_json::json!({
                "version": 1,
                "aliases": {"app:x": "launcher-old"},
                "pinnedIds": [],
                "recentIds": [],
                "history": []
            }),
            Some(vec![AliasBinding {
                item_id: "app:x".to_owned(),
                alias: "launcher-old".to_owned(),
            }]),
            0,
        )
        .expect("旧整组快照应安全跳过冲突");
    let state = env.service.load().expect("读取设置");
    assert!(
        state
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:x" && binding.alias == "settings-new")
    );
    let launcher = block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_get("app", LAUNCHER_STATE_KEY),
    )
    .expect("读取启动器状态")
    .expect("启动器状态存在");
    assert_eq!(
        launcher["aliases"],
        serde_json::json!({"app:x": "settings-new"})
    );

    // 设置页并发删除：旧观察版本的添加快照必须被修订号拦截，不得复活条目。
    env.service
        .upsert_alias("app:y", "keep")
        .expect("添加另一别名");
    let observed = env.service.alias_revision();
    let gate = env.host.arm_gate();
    let removal = spawn_operation({
        let service = env.service.clone();
        move || match service.remove_alias("app:x") {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("err:{}:{}", error.code(), error.operation()),
        }
    });
    assert!(gate.wait_entered(), "设置页删除应持锁等待宿主回读");
    let stale_add = spawn_operation({
        let service = env.service.clone();
        move || {
            let launcher = serde_json::json!({
                "version": 1,
                "aliases": {"app:x": "settings-new", "app:y": "keep"},
                "pinnedIds": [],
                "recentIds": [],
                "history": []
            });
            match service.persist_launcher_state_with_alias_sync(
                launcher,
                Some(AliasSync {
                    base: vec![AliasBinding {
                        item_id: "app:y".to_owned(),
                        alias: "keep".to_owned(),
                    }],
                    desired: vec![
                        AliasBinding {
                            item_id: "app:x".to_owned(),
                            alias: "settings-new".to_owned(),
                        },
                        AliasBinding {
                            item_id: "app:y".to_owned(),
                            alias: "keep".to_owned(),
                        },
                    ],
                    observed_revision: observed,
                }),
                0,
            ) {
                Ok(()) => "ok".to_owned(),
                Err(error) => format!("err:{}:{}", error.code(), error.operation()),
            }
        }
    });
    std::thread::sleep(Duration::from_millis(60));
    assert!(matches!(stale_add.try_recv(), Err(TryRecvError::Empty)));
    gate.release();
    assert_eq!(wait_result(removal, "设置页删除"), "ok");
    assert_eq!(wait_result(stale_add, "旧添加快照"), "ok");
    let state = env.service.load().expect("读取删除后的设置");
    assert!(
        !state
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:x")
    );
    assert!(
        state
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:y" && binding.alias == "keep")
    );

    // 主窗口正常删除另一个条目：基准仍匹配时允许删除并同步落盘。
    let observed_after = env.service.alias_revision();
    env.service
        .persist_launcher_state_with_alias_sync(
            serde_json::json!({
                "version": 1,
                "aliases": {},
                "pinnedIds": [],
                "recentIds": [],
                "history": []
            }),
            Some(AliasSync {
                base: vec![AliasBinding {
                    item_id: "app:y".to_owned(),
                    alias: "keep".to_owned(),
                }],
                desired: Vec::new(),
                observed_revision: observed_after,
            }),
            0,
        )
        .expect("主窗口删除别名");
    let state = env.service.load().expect("读取删除后的设置");
    assert!(state.custom.aliases.is_empty());
    let launcher = block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_get("app", LAUNCHER_STATE_KEY),
    )
    .expect("读取启动器状态")
    .expect("启动器状态存在");
    assert_eq!(launcher["aliases"], serde_json::json!({}));
}

/// 设置事务宿主失败会回滚别名；启动器持久化在设置损坏或合并冲突时整笔失败，
/// settings.v1 与 launcher.state.v1 都保持写入前状态，不留下半写入。
#[test]
fn alias_transaction_failures_roll_back_without_partial_state() {
    let env = LifecycleEnv::new("p25v6-alias-rollback");
    env.service
        .upsert_alias("app:old", "taken")
        .expect("写入初始别名");
    env.host.inner.fail_next(SettingsSection::Custom);
    let error = env
        .service
        .upsert_alias("app:new", "changed")
        .expect_err("宿主应用失败应返回错误");
    assert_eq!(error.kind(), runba_settings_view::SettingsErrorKind::Port);
    let state = env.service.load().expect("读取回滚后的设置");
    assert_eq!(state.custom.aliases.len(), 1);
    assert!(
        state
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:old" && binding.alias == "taken")
    );
    assert!(
        env.host
            .applied()
            .custom
            .aliases
            .iter()
            .any(|binding| binding.item_id == "app:old" && binding.alias == "taken")
    );

    let seed_launcher = serde_json::json!({
        "version": 1,
        "aliases": {"app:old": "taken"},
        "pinnedIds": ["app:old"],
        "recentIds": [],
        "history": []
    });
    block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_set("app", LAUNCHER_STATE_KEY, seed_launcher.clone()),
    )
    .expect("写入启动器基准状态");
    let observed_revision = env.service.alias_revision();
    let conflict = env.service.persist_launcher_state_with_alias_sync(
        serde_json::json!({
            "version": 1,
            "aliases": {"app:old": "taken", "app:new": "TAKEN"},
            "pinnedIds": ["app:old", "app:new"],
            "recentIds": [],
            "history": []
        }),
        Some(AliasSync {
            base: vec![AliasBinding {
                item_id: "app:old".to_owned(),
                alias: "taken".to_owned(),
            }],
            desired: vec![
                AliasBinding {
                    item_id: "app:old".to_owned(),
                    alias: "taken".to_owned(),
                },
                AliasBinding {
                    item_id: "app:new".to_owned(),
                    alias: "TAKEN".to_owned(),
                },
            ],
            observed_revision,
        }),
        0,
    );
    assert!(conflict.is_err(), "重复别名应拒绝整笔写入");
    let state = env.service.load().expect("读取设置");
    assert_eq!(state.custom.aliases.len(), 1);
    let launcher = block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_get("app", LAUNCHER_STATE_KEY),
    )
    .expect("读取启动器状态")
    .expect("启动器状态存在");
    assert_eq!(launcher, seed_launcher);

    // 损坏 settings.v1 时拒绝写入并保留原设置原文，启动器状态也不被改动。
    block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_set("app", SETTINGS_KEY, serde_json::json!("corrupt")),
    )
    .expect("写入损坏设置");
    let error = env
        .service
        .persist_launcher_state_with_alias_sync(
            serde_json::json!({
                "version": 1,
                "aliases": {"app:old": "new"},
                "pinnedIds": ["app:old"],
                "recentIds": [],
                "history": []
            }),
            Some(AliasSync {
                base: vec![AliasBinding {
                    item_id: "app:old".to_owned(),
                    alias: "taken".to_owned(),
                }],
                desired: vec![AliasBinding {
                    item_id: "app:old".to_owned(),
                    alias: "new".to_owned(),
                }],
                observed_revision,
            }),
            0,
        )
        .expect_err("损坏设置应拒绝别名写入");
    assert_eq!(
        error.kind(),
        runba_settings_view::SettingsErrorKind::StateCorrupt
    );
    let stored_settings = block_on_handle(
        env.runtime.handle(),
        env.service.storage().settings_get("app", SETTINGS_KEY),
    )
    .expect("读取损坏设置");
    assert_eq!(stored_settings, Some(serde_json::json!("corrupt")));
    let launcher = block_on_handle(
        env.runtime.handle(),
        env.service
            .storage()
            .settings_get("app", LAUNCHER_STATE_KEY),
    )
    .expect("读取启动器状态");
    assert_eq!(launcher, Some(seed_launcher));
}
