// @author kongweiguang

//! P21 设置服务：真实 P06 SQLite 持久化、宿主端口应用与回读、失败回滚、配置
//! 导入导出、备份恢复入口、隐私清除以及 P11 真实插件权限管理。
//!
//! 线程边界：所有方法都是阻塞 API，内部通过共享 Tokio `Handle` 调用
//! `StorageService` 的 `spawn_blocking` 操作；视图在自己的工作线程调用，不得在
//! GPUI 主线程直接执行。服务自身不创建或关闭 Tokio 运行时，也不直接修改系统
//! 开机项或插件权限文件。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use runba_contracts::{PermissionGrant, permission_policy};
use runba_infrastructure::{
    BackupInfo, LogConfig, RecoveryReport, SqliteConfig, StorageError, StoragePaths, StorageService,
};
use runba_plugin_manager::{
    AuthorizationSnapshot, ManagerError, PluginManager, PluginState, PluginSummary,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::runtime::Handle;

use crate::error::{
    RollbackStatus, SettingsError, SettingsErrorKind, rollback_failed, storage_error,
};
use crate::model::{
    AliasBinding, AppearanceSettings, CustomAction, CustomEntry, CustomSettings, GeneralSettings,
    ItemShortcut, LAUNCHER_STATE_KEY, MAX_IMPORT_BYTES, PluginSettings, PrivacySettings,
    SETTINGS_KEY, SETTINGS_NAMESPACE, SearchSettings, SettingsSection, SettingsState,
    ShortcutSettings, build_export_json, next_custom_entry_id, normalize_shortcut_input,
    now_unix_ms, parse_export_json, state_digest, validate_path_text, validate_state,
};
use crate::ports::{HostReadback, HostSessionId, SettingsHostPort};

/// 初始快照：视图打开前由后台线程一次性读取，不在 GPUI 主线程执行磁盘或插件查询。
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsInitial {
    pub state: SettingsState,
    pub load_error: Option<SettingsError>,
    pub plugins: Vec<PluginPermissionView>,
    pub backups: Vec<BackupInfo>,
}

/// 一次分组应用的回读确认结果；视图与宿主事件据此同步主题、别名、搜索配置等。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    pub section: SettingsSection,
    pub state: SettingsState,
    pub events: Vec<SettingsEvent>,
}

/// 导入/恢复默认的事务结果；包含应用过的分组、备份路径与事件列表。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigOutcome {
    pub state: SettingsState,
    pub applied_sections: Vec<SettingsSection>,
    pub backup_path: Option<PathBuf>,
    pub events: Vec<SettingsEvent>,
}

/// 清除搜索历史后的回执；保留别名与固定项不变。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryClearReport {
    pub removed_history_entries: usize,
    pub removed_recent_entries: usize,
    pub backup_path: Option<PathBuf>,
}

/// 主窗口别名同步的三方快照：`base` 为本地编辑前的设置条目 ID 映射，
/// `desired` 为编辑后的完整快照。服务端按字段与最新设置快照做三方合并，
/// 只应用仍保持 `base` 值的条目，避免旧整组快照覆盖设置页并发提交的新别名。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AliasSync {
    pub base: Vec<AliasBinding>,
    pub desired: Vec<AliasBinding>,
    /// 主窗口捕获快照时观察到的设置页别名修订号；用于拒绝时间上更早的并发新增/删除。
    pub observed_revision: u64,
}

/// 设置事务成功后需要主窗口补做的后续宿主处理。
///
/// 设置窗口可能在 worker 返回前关闭，视图会丢弃迟到结果；这些副作用由共享服务队列
/// 保留，宿主每帧取走，避免历史清除、权限撤销等已持久化的动作在关闭窗口后丢失。
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsHostEffect {
    HistoryCleared {
        report: HistoryClearReport,
        /// 清除提交时的单调代次；宿主旧状态持久化必须据此防止恢复旧历史。
        generation: u64,
    },
    PluginPermissionsChanged(Box<PluginPermissionOutcome>),
}

/// 插件权限行视图；描述与授予时机来自 P03 契约权限目录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRowView {
    pub permission: String,
    pub description: String,
    pub runtime_granted_required: bool,
    pub install_approved: bool,
    pub runtime_granted: bool,
    pub revoked: bool,
    pub effective: bool,
}

/// 单个插件命令的只读调试摘要；开发者模式下在设置页展示，不参与权限判定。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCommandDebug {
    pub command_id: String,
    pub title: String,
    pub stable_key: String,
    pub mode: String,
    pub accepts: Vec<String>,
    /// 命令声明或继承的权限范围原文，只读展示，不提升或收窄真实授权。
    pub permissions: Vec<String>,
}

/// 单个插件的权限摘要；来自 P11 `list_plugins` 与 `authorization` 回读。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPermissionView {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub state: PluginState,
    pub effective: bool,
    pub epoch: u64,
    pub runtime: String,
    pub commands: Vec<PluginCommandDebug>,
    pub permissions: Vec<PermissionRowView>,
}

impl PluginPermissionView {
    /// 判断插件是否允许清除独立数据；Active 插件必须先禁用或卸载。
    pub fn can_clear_data(&self) -> bool {
        self.state != PluginState::Active
    }

    /// 返回插件状态的中文稳定标签，供视图与报告复用而不重复映射。
    pub fn state_label(&self) -> &'static str {
        match self.state {
            PluginState::Active => "已启用",
            PluginState::Disabled => "已禁用",
            PluginState::Failed => "需修复",
        }
    }
}

/// 插件权限授权/撤销回执；`plugins` 是动作后从 P11 重新读取的权威列表。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPermissionOutcome {
    pub plugin_id: String,
    pub permission: String,
    pub snapshot: AuthorizationSnapshot,
    pub plugins: Vec<PluginPermissionView>,
}

/// 插件独立数据清除回执，包含 P11 数据目录与 P06 两个插件命名空间的回读结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDataClearReport {
    pub plugin_id: String,
    pub removed: bool,
    pub settings_deleted: usize,
    pub storage_deleted: usize,
    pub data_dir: PathBuf,
}

/// 导出文件回执；包含写入字节数、配置摘要与路径，供界面显示可核对结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedFile {
    pub path: PathBuf,
    pub bytes: usize,
    pub sha256: String,
    pub exported_at_unix_ms: u64,
}

/// 服务与视图共享的领域事件；通过端口应用后仍会返回给宿主刷新搜索/别名/历史等。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SettingsEvent {
    SectionApplied {
        section: SettingsSection,
        state: SettingsState,
    },
    ShortcutApplied {
        global: String,
        item_shortcuts: Vec<ItemShortcut>,
    },
    SearchConfigChanged {
        index_directories: Vec<String>,
        ignore_patterns: Vec<String>,
    },
    AliasesChanged {
        aliases: Vec<AliasBinding>,
    },
    CustomEntriesChanged {
        entries: Vec<CustomEntry>,
    },
    PluginDeveloperModeChanged {
        enabled: bool,
    },
    SearchHistoryCleared {
        removed_history_entries: usize,
        removed_recent_entries: usize,
        backup_path: Option<PathBuf>,
    },
    PluginPermissionsChanged {
        plugin_id: String,
        authorization: AuthorizationSnapshot,
    },
    PluginDataCleared {
        plugin_id: String,
        settings_deleted: usize,
        storage_deleted: usize,
    },
    ConfigImported {
        backup_path: Option<PathBuf>,
    },
    DefaultsRestored {
        backup_path: Option<PathBuf>,
    },
}

/// 单个设置会话的生命周期计数；窗口关闭后仅标记失效，已运行事务仍持操作锁完成/回滚。
struct SessionLifecycleState {
    active: bool,
    host_session: HostSessionId,
    active_ops: usize,
    host_closed: bool,
}

/// 跨所有设置服务克隆共享的生命周期状态；恢复/关闭时用它拒绝新事务并等待旧任务退出。
struct LifecycleState {
    next_session: u64,
    sessions: HashMap<u64, SessionLifecycleState>,
    closing: bool,
    active_ops: usize,
    active_workers: usize,
}

/// 设置页别名变更版本：全局单调递增，并记录每个条目最近一次被设置页修改的版本。
///
/// 主窗口旧快照只带一个观察版本；逐条记录让不同条目的主窗口编辑仍能合并，
/// 同时拦截设置页已并发删除/改写同一条目后旧快照的新增/删除/修改。
#[derive(Default)]
struct AliasRevisionState {
    next: u64,
    latest_by_item: HashMap<String, u64>,
}

/// 共享操作锁与会话表：事务串行化、旧会话取消和恢复等待都集中在这里。
struct SettingsLifecycle {
    operation: Mutex<()>,
    state: Mutex<LifecycleState>,
    condvar: Condvar,
    /// 桌面主循环唤醒回调；副作用入队后锁外调用，防止在无事件时拖到 5 分钟兜底。
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// 历史清除提交代次；所有会话共享，供后台启动器持久化拒绝旧历史快照。
    history_clear_generation: AtomicU64,
    /// 设置页别名修改版本；仅在操作锁内由设置事务成功提交后推进。
    alias_revisions: Mutex<AliasRevisionState>,
}

impl SettingsLifecycle {
    /// 为初始服务创建唯一活动会话；操作锁初始空闲。
    fn new(host_session: HostSessionId) -> Self {
        let mut sessions = HashMap::new();
        sessions.insert(
            1,
            SessionLifecycleState {
                active: true,
                host_session,
                active_ops: 0,
                host_closed: false,
            },
        );
        Self {
            operation: Mutex::new(()),
            state: Mutex::new(LifecycleState {
                next_session: 1,
                sessions,
                closing: false,
                active_ops: 0,
                active_workers: 0,
            }),
            condvar: Condvar::new(),
            wake: Mutex::new(None),
            history_clear_generation: AtomicU64::new(0),
            alias_revisions: Mutex::new(AliasRevisionState::default()),
        }
    }

    /// 统一处理状态锁中毒；生命周期只含计数与令牌，继续运行避免服务工作永久失效。
    fn lock_state(&self) -> MutexGuard<'_, LifecycleState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 保存桌面主循环唤醒回调；回调只在释放队列锁后调用，避免重入死锁。
    fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(wake);
    }

    /// 通知主循环有新副作用待消费；无回调时保持静默，后续 tick 仍可正常取走队列。
    fn notify_wake(&self) {
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// 读取当前历史清除代次；后台持久化用它与提交代次比较来丢弃旧历史快照。
    fn history_generation(&self) -> u64 {
        self.history_clear_generation.load(Ordering::SeqCst)
    }

    /// 提交一次历史清除后递增代次并返回新值；只在操作锁内调用保证无并发丢失。
    fn bump_history_generation(&self) -> u64 {
        self.history_clear_generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1)
    }

    /// 读取当前设置页别名修订号，供桌面端在捕获主窗口快照时携带观察点。
    fn alias_revision(&self) -> u64 {
        self.alias_revisions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .next
    }

    /// 判断条目在观察版本之后是否被设置页修改/删除；旧主窗口快照需跳过该条目。
    fn alias_changed_after(&self, item_id: &str, observed_revision: u64) -> bool {
        self.alias_revisions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .latest_by_item
            .get(item_id)
            .is_some_and(|revision| *revision > observed_revision)
    }

    /// 设置页事务成功提交后为实际变化的别名条目记录新版本。
    ///
    /// 同一事务内多项别名共享一个递增版本；未变化项不推进映射，避免影响无关条目
    /// 与主窗口旧快照的字段级合并。
    fn record_alias_changes(&self, old: &[AliasBinding], new: &[AliasBinding]) {
        let old_map = alias_binding_map(old);
        let new_map = alias_binding_map(new);
        let mut keys: BTreeSet<String> = BTreeSet::new();
        keys.extend(old_map.keys().cloned());
        keys.extend(new_map.keys().cloned());
        let changed: Vec<String> = keys
            .into_iter()
            .filter(|item_id| old_map.get(item_id) != new_map.get(item_id))
            .collect();
        if changed.is_empty() {
            return;
        }
        let mut state = self
            .alias_revisions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.next = state.next.saturating_add(1).max(1);
        let revision = state.next;
        for item_id in changed {
            state.latest_by_item.insert(item_id, revision);
        }
    }
}

/// 一次已进入共享操作锁的调用；Drop 时归还计数并在会话已关闭且无活动事务时关宿主通道。
struct SettingsOperationGuard<'a> {
    _operation: MutexGuard<'a, ()>,
    lifecycle: &'a SettingsLifecycle,
    host: &'a Arc<dyn SettingsHostPort>,
    session_id: u64,
}

impl SettingsOperationGuard<'_> {
    /// 在持久化/宿主应用等不可逆步骤前核对会话仍有效，旧窗口操作尽早停止。
    fn ensure_active(&self) -> Result<(), SettingsError> {
        let state = self.lifecycle.lock_state();
        let intact = !state.closing
            && state
                .sessions
                .get(&self.session_id)
                .is_some_and(|session| session.active);
        if intact {
            Ok(())
        } else {
            Err(SettingsError::new(
                SettingsErrorKind::Port,
                "settings-session",
                "设置窗口已关闭或正在恢复，操作已取消",
            ))
        }
    }
}

impl Drop for SettingsOperationGuard<'_> {
    /// 释放操作计数；若旧会话已关闭且最后一个事务结束，立即关闭对应宿主通道。
    fn drop(&mut self) {
        let close_host = {
            let mut state = self.lifecycle.lock_state();
            state.active_ops = state.active_ops.saturating_sub(1);
            let mut close = None;
            if let Some(session) = state.sessions.get_mut(&self.session_id) {
                session.active_ops = session.active_ops.saturating_sub(1);
                if !session.active && session.active_ops == 0 && !session.host_closed {
                    session.host_closed = true;
                    close = Some(session.host_session);
                }
            }
            self.lifecycle.condvar.notify_all();
            close
        };
        if let Some(session) = close_host {
            self.host.close_session(session);
        }
    }
}

/// 后台 worker 线程租约；恢复前等待所有旧线程退出，不阻塞 GPUI 主线程。
pub struct SettingsWorkerLease {
    lifecycle: Arc<SettingsLifecycle>,
}

impl Drop for SettingsWorkerLease {
    /// 线程退出时归还租约并唤醒正在等待恢复的服务线程。
    fn drop(&mut self) {
        let mut state = self.lifecycle.lock_state();
        state.active_workers = state.active_workers.saturating_sub(1);
        self.lifecycle.condvar.notify_all();
    }
}

/// 设置服务句柄；克隆共享同一个 P06 存储、P11 管理器与宿主端口，
/// 并通过共享生命周期串行化事务与隔离窗口/恢复会话。
#[derive(Clone)]
pub struct SettingsService {
    storage: StorageService,
    handle: Handle,
    manager: PluginManager,
    host: std::sync::Arc<dyn SettingsHostPort>,
    lifecycle: Arc<SettingsLifecycle>,
    /// 所有分叉会话共享的成功副作用队列；恢复关闭时清空，防止旧事务影响恢复后的宿主。
    host_effects: Arc<Mutex<VecDeque<SettingsHostEffect>>>,
    session_id: u64,
    host_session: HostSessionId,
}

impl SettingsService {
    /// 组合根在持有共享 Tokio 运行时与已打开的 P06/P11 实例后构造服务。
    pub fn new(
        storage: StorageService,
        handle: Handle,
        manager: PluginManager,
        host: std::sync::Arc<dyn SettingsHostPort>,
    ) -> Self {
        let host_session = host.open_session();
        Self {
            storage,
            handle,
            manager,
            host,
            lifecycle: Arc::new(SettingsLifecycle::new(host_session)),
            host_effects: Arc::new(Mutex::new(VecDeque::new())),
            session_id: 1,
            host_session,
        }
    }

    /// 安装桌面主循环唤醒回调；设置窗口关闭后副作用入队仍可立即驱动 tick。
    pub fn set_wake_notifier(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.lifecycle.set_wake(wake);
    }

    /// 记录已提交事务的宿主后续动作；入队后在锁外唤醒主循环，按完成顺序保留。
    fn push_host_effect(&self, effect: SettingsHostEffect) {
        self.host_effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(effect);
        self.lifecycle.notify_wake();
    }

    /// 取出累计的宿主后续动作，供主线程下一次 tick 幂等应用，不受设置窗口存活影响。
    pub fn take_host_effects(&self) -> Vec<SettingsHostEffect> {
        self.host_effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
            .collect()
    }

    /// 返回当前已提交历史清除代次；退出前宿主同步内存状态与后续持久化据此对齐。
    pub fn launcher_history_generation(&self) -> u64 {
        self.lifecycle.history_generation()
    }

    /// 返回当前设置页别名修订号；主窗口捕获别名基准快照时一并记录。
    pub fn alias_revision(&self) -> u64 {
        self.lifecycle.alias_revision()
    }

    /// 判断条目是否在观察版本后被设置页事务修改/删除；供后端在应用新基线时丢弃过期编辑。
    pub fn alias_changed_after(&self, item_id: &str, observed_revision: u64) -> bool {
        self.lifecycle
            .alias_changed_after(item_id, observed_revision)
    }

    /// 等待运行中的设置事务与 worker 线程退出，但暂不置 closing，供宿主导出最终状态。
    ///
    /// 退出阶段先关闭窗口/宿主通道让阻塞请求快速失败，再在后台线程等待本方法；
    /// 随后宿主取走全部已提交副作用并完成最后一次持久化，最后才关闭整个服务生命周期。
    pub fn wait_for_workers_idle(&self) {
        let mut state = self.lifecycle.lock_state();
        while state.active_ops > 0 || state.active_workers > 0 {
            state = self
                .lifecycle
                .condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// 为新的设置窗口分叉独立会话：共享存储/管理器/操作锁，但拥有独立宿主会话令牌。
    ///
    /// 旧窗口关闭只关闭其会话，不再接受排队或后续操作；已进入操作锁的事务会先完成/回滚，
    /// 新窗口事务在共享锁后等待，保证不会并发覆写。恢复关闭生命周期时拒绝继续分叉。
    pub fn fork_session(&self) -> Self {
        let mut state = self.lifecycle.lock_state();
        if state.closing {
            let host_session = self.host_session;
            return Self {
                storage: self.storage.clone(),
                handle: self.handle.clone(),
                manager: self.manager.clone(),
                host: self.host.clone(),
                lifecycle: self.lifecycle.clone(),
                host_effects: self.host_effects.clone(),
                session_id: self.session_id,
                host_session,
            };
        }
        let host_session = self.host.open_session();
        state.next_session = state.next_session.wrapping_add(1).max(1);
        let session_id = state.next_session;
        state.sessions.insert(
            session_id,
            SessionLifecycleState {
                active: true,
                host_session,
                active_ops: 0,
                host_closed: false,
            },
        );
        Self {
            storage: self.storage.clone(),
            handle: self.handle.clone(),
            manager: self.manager.clone(),
            host: self.host.clone(),
            lifecycle: self.lifecycle.clone(),
            host_effects: self.host_effects.clone(),
            session_id,
            host_session,
        }
    }

    /// 关闭当前窗口会话并拒绝新请求；运行中的旧事务仍持共享锁完成或回滚后再关闭宿主通道。
    pub fn close_session(&self) {
        let close_host = {
            let mut state = self.lifecycle.lock_state();
            let Some(session) = state.sessions.get_mut(&self.session_id) else {
                return;
            };
            if !session.active && session.host_closed {
                return;
            }
            session.active = false;
            if session.active_ops == 0 && !session.host_closed {
                session.host_closed = true;
                Some(session.host_session)
            } else {
                None
            }
        };
        if let Some(session) = close_host {
            self.host.close_session(session);
        }
    }

    /// 恢复数据库前关闭整个服务生命周期：拒绝所有新事务/会话，取消宿主请求并等待旧任务退出。
    ///
    /// 此方法只在后台阻塞线程调用，不占用 GPUI 主线程；返回时旧 worker 已退出且无设置写事务
    /// 在运行，但调用方仍需丢弃自身 `SettingsService` 句柄后再替换数据库。
    pub fn close_for_restore_and_wait(&self) {
        // 恢复会替换数据库与宿主状态，恢复前的成功副作用不能作用到恢复后的实例。
        self.host_effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        let host_sessions: Vec<HostSessionId> = {
            let mut state = self.lifecycle.lock_state();
            state.closing = true;
            let mut sessions = Vec::new();
            for session in state.sessions.values_mut() {
                session.active = false;
                if !session.host_closed {
                    session.host_closed = true;
                    sessions.push(session.host_session);
                }
            }
            sessions
        };
        for session in host_sessions {
            self.host.close_session(session);
        }
        let mut state = self.lifecycle.lock_state();
        while state.active_ops > 0 || state.active_workers > 0 {
            state = self
                .lifecycle
                .condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        // 等待期间仍可能有旧事务越过检查后提交并补推副作用；恢复前最后清一次避免污染新库。
        self.host_effects
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// 为后台 worker 线程建立租约；恢复关闭期间拒绝新线程，避免释放后启动旧任务。
    pub fn worker_lease(&self) -> Option<SettingsWorkerLease> {
        let mut state = self.lifecycle.lock_state();
        if state.closing {
            return None;
        }
        state.active_workers = state.active_workers.saturating_add(1);
        Some(SettingsWorkerLease {
            lifecycle: self.lifecycle.clone(),
        })
    }

    /// 进入本次会话的串行操作：先排他锁事务/读快照，再核对会话与恢复状态并登记活动计数。
    fn begin_operation(&self) -> Result<SettingsOperationGuard<'_>, SettingsError> {
        let operation = self
            .lifecycle
            .operation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let mut state = self.lifecycle.lock_state();
            if state.closing {
                return Err(SettingsError::new(
                    SettingsErrorKind::Port,
                    "settings-session",
                    "设置服务正在恢复或关闭，操作已取消",
                ));
            }
            let Some(session) = state.sessions.get_mut(&self.session_id) else {
                return Err(SettingsError::new(
                    SettingsErrorKind::Port,
                    "settings-session",
                    "设置窗口已关闭，操作已取消",
                ));
            };
            if !session.active {
                return Err(SettingsError::new(
                    SettingsErrorKind::Port,
                    "settings-session",
                    "设置窗口已关闭，操作已取消",
                ));
            }
            session.active_ops = session.active_ops.saturating_add(1);
            state.active_ops = state.active_ops.saturating_add(1);
        }
        Ok(SettingsOperationGuard {
            _operation: operation,
            lifecycle: &self.lifecycle,
            host: &self.host,
            session_id: self.session_id,
        })
    }

    /// 阻塞打开 P06 存储（含迁移与脱敏日志）并装配服务，供 CLI、测试与后台线程使用。
    pub fn open_blocking(
        handle: Handle,
        paths: StoragePaths,
        sqlite: SqliteConfig,
        log: LogConfig,
        manager: PluginManager,
        host: std::sync::Arc<dyn SettingsHostPort>,
    ) -> Result<Self, SettingsError> {
        let storage = StorageService::open_blocking(handle.clone(), paths, sqlite, log)
            .map_err(|error| storage_error("open-storage", error))?;
        Ok(Self::new(storage, handle, manager, host))
    }

    /// 异步打开 P06 存储并装配服务，供桌面组合根在共享执行器上调用。
    pub async fn open(
        handle: Handle,
        paths: StoragePaths,
        sqlite: SqliteConfig,
        log: LogConfig,
        manager: PluginManager,
        host: std::sync::Arc<dyn SettingsHostPort>,
    ) -> Result<Self, SettingsError> {
        let storage = StorageService::open(handle.clone(), paths, sqlite, log)
            .await
            .map_err(|error| storage_error("open-storage", error))?;
        Ok(Self::new(storage, handle, manager, host))
    }

    /// 返回底层 P06 服务，供宿主读取目录、备份或诊断信息。
    pub fn storage(&self) -> &StorageService {
        &self.storage
    }

    /// 返回共享 P11 管理器，供宿主其他模块复用同一实例。
    pub fn manager(&self) -> &PluginManager {
        &self.manager
    }

    /// 读取严格校验后的设置状态；损坏/非法快照返回 `StateCorrupt` 并保留原件。
    pub fn load(&self) -> Result<SettingsState, SettingsError> {
        let _guard = self.begin_operation()?;
        self.load_inner()
    }

    /// 在操作锁内读取设置快照，避免调用方重复加锁或读到事务中间态。
    fn load_inner(&self) -> Result<SettingsState, SettingsError> {
        match self.read_stored_value()? {
            None => Ok(SettingsState::default()),
            Some(value) => parse_settings_value(value),
        }
    }

    /// 构造视图初始快照：设置损坏时退回默认并携带可见错误，同时读取真实插件权限与备份。
    ///
    /// 在同一共享操作锁内读取三部分，等待旧窗口正在进行的设置事务结束；不会与旧写入
    /// 交错或读到持久化已改但宿主尚未回读的中间态。
    pub fn initial_snapshot(&self) -> SettingsInitial {
        let _guard = match self.begin_operation() {
            Ok(guard) => guard,
            Err(error) => {
                return SettingsInitial {
                    state: SettingsState::default(),
                    load_error: Some(error),
                    plugins: Vec::new(),
                    backups: Vec::new(),
                };
            }
        };
        let (state, mut load_error) = match self.load_inner() {
            Ok(state) => (state, None),
            Err(error) => (SettingsState::default(), Some(error)),
        };
        let plugins = match self.list_plugins_inner() {
            Ok(plugins) => plugins,
            Err(error) => {
                if load_error.is_none() {
                    load_error = Some(error);
                }
                Vec::new()
            }
        };
        let backups = match self.list_backups_inner() {
            Ok(backups) => backups,
            Err(error) => {
                if load_error.is_none() {
                    load_error = Some(error);
                }
                Vec::new()
            }
        };
        SettingsInitial {
            state,
            load_error,
            plugins,
            backups,
        }
    }

    /// 整组替换通用设置；用于宿主或测试一次性提交语言与开机启动意图。
    pub fn update_general(&self, general: GeneralSettings) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::General, move |state| {
            state.general = general.clone();
            Ok(())
        })
    }

    /// 仅修改界面语言，读取当前配置后按分组事务应用。
    pub fn set_language(
        &self,
        language: crate::model::LanguageSetting,
    ) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::General, move |state| {
            state.general.language = language;
            Ok(())
        })
    }

    /// 仅修改开机启动意图；真实系统登录项由宿主端口负责回读确认。
    pub fn set_start_on_boot(&self, enabled: bool) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::General, move |state| {
            state.general.start_on_boot = enabled;
            Ok(())
        })
    }

    /// 整组替换外观设置。
    pub fn update_appearance(
        &self,
        appearance: AppearanceSettings,
    ) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Appearance, move |state| {
            state.appearance = appearance.clone();
            Ok(())
        })
    }

    /// 仅修改主题设置。
    pub fn set_theme(
        &self,
        theme: crate::model::ThemeSetting,
    ) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Appearance, move |state| {
            state.appearance.theme = theme;
            Ok(())
        })
    }

    /// 仅修改字号档位。
    pub fn set_font_size(
        &self,
        font_size: crate::model::FontSize,
    ) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Appearance, move |state| {
            state.appearance.font_size = font_size;
            Ok(())
        })
    }

    /// 仅修改图标密度。
    pub fn set_icon_density(
        &self,
        density: crate::model::IconDensity,
    ) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Appearance, move |state| {
            state.appearance.icon_density = density;
            Ok(())
        })
    }

    /// 仅修改主窗口宽度档位。
    pub fn set_window_width(
        &self,
        width: crate::model::WindowWidth,
    ) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Appearance, move |state| {
            state.appearance.window_width = width;
            Ok(())
        })
    }

    /// 仅修改动效档位。
    pub fn set_motion(
        &self,
        motion: crate::model::MotionSetting,
    ) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Appearance, move |state| {
            state.appearance.motion = motion;
            Ok(())
        })
    }

    /// 整组替换快捷键设置。
    pub fn update_shortcut(
        &self,
        shortcut: ShortcutSettings,
    ) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Shortcut, move |state| {
            state.shortcut = shortcut.clone();
            Ok(())
        })
    }

    /// 改绑全局快捷键：输入先规范化，冲突由宿主端口回报后回滚且保留原键。
    pub fn set_global_shortcut(&self, shortcut: &str) -> Result<ApplyOutcome, SettingsError> {
        let normalized = normalize_shortcut_input("shortcut.global", shortcut)?;
        self.mutate_section(SettingsSection::Shortcut, move |state| {
            state.shortcut.global = normalized;
            Ok(())
        })
    }

    /// 为稳定条目 ID 添加独立快捷键；条目重复、快捷键重复或与全局冲突都会拒绝。
    pub fn add_item_shortcut(
        &self,
        item_id: &str,
        shortcut: &str,
    ) -> Result<ApplyOutcome, SettingsError> {
        let item_id = item_id.trim().to_owned();
        let normalized = normalize_shortcut_input("shortcut.itemShortcuts.shortcut", shortcut)?;
        self.mutate_section(SettingsSection::Shortcut, move |state| {
            state.shortcut.item_shortcuts.push(ItemShortcut {
                item_id,
                shortcut: normalized,
            });
            Ok(())
        })
    }

    /// 移除指定条目的独立快捷键；不存在时显式报错而不是静默成功。
    pub fn remove_item_shortcut(&self, item_id: &str) -> Result<ApplyOutcome, SettingsError> {
        let item_id = item_id.trim().to_owned();
        self.mutate_section(SettingsSection::Shortcut, move |state| {
            let before = state.shortcut.item_shortcuts.len();
            state
                .shortcut
                .item_shortcuts
                .retain(|item| item.item_id != item_id);
            if state.shortcut.item_shortcuts.len() == before {
                return Err(SettingsError::invalid(
                    "shortcut.itemShortcuts",
                    "该条目没有独立快捷键",
                ));
            }
            Ok(())
        })
    }

    /// 整组替换搜索设置。
    pub fn update_search(&self, search: SearchSettings) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Search, move |state| {
            state.search = search.clone();
            Ok(())
        })
    }

    /// 追加一个绝对路径索引目录；去重与合法性由统一状态校验负责。
    pub fn add_index_directory(&self, path: &str) -> Result<ApplyOutcome, SettingsError> {
        let path = path.trim().to_owned();
        validate_path_text("search.indexDirectories", &path, 1024, true)?;
        self.mutate_section(SettingsSection::Search, move |state| {
            state.search.index_directories.push(path);
            Ok(())
        })
    }

    /// 移除一个索引目录；路径必须与已保存条目完全一致。
    pub fn remove_index_directory(&self, path: &str) -> Result<ApplyOutcome, SettingsError> {
        let path = path.trim().to_owned();
        self.mutate_section(SettingsSection::Search, move |state| {
            let before = state.search.index_directories.len();
            state.search.index_directories.retain(|item| item != &path);
            if state.search.index_directories.len() == before {
                return Err(SettingsError::invalid(
                    "search.indexDirectories",
                    "索引目录不存在",
                ));
            }
            Ok(())
        })
    }

    /// 追加一个忽略模式，供宿主在 P07 索引刷新时过滤条目。
    pub fn add_ignore_pattern(&self, pattern: &str) -> Result<ApplyOutcome, SettingsError> {
        let pattern = pattern.trim().to_owned();
        self.mutate_section(SettingsSection::Search, move |state| {
            state.search.ignore_patterns.push(pattern);
            Ok(())
        })
    }

    /// 移除一个忽略模式；不存在时返回字段级错误。
    pub fn remove_ignore_pattern(&self, pattern: &str) -> Result<ApplyOutcome, SettingsError> {
        let pattern = pattern.trim().to_owned();
        self.mutate_section(SettingsSection::Search, move |state| {
            let before = state.search.ignore_patterns.len();
            state.search.ignore_patterns.retain(|item| item != &pattern);
            if state.search.ignore_patterns.len() == before {
                return Err(SettingsError::invalid(
                    "search.ignorePatterns",
                    "忽略条目不存在",
                ));
            }
            Ok(())
        })
    }

    /// 整组替换自定义设置。
    pub fn update_custom(&self, custom: CustomSettings) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Custom, move |state| {
            state.custom = custom.clone();
            Ok(())
        })
    }

    /// 新增或覆盖某条目的别名；别名冲突与条目重复由统一校验拒绝。
    pub fn upsert_alias(&self, item_id: &str, alias: &str) -> Result<ApplyOutcome, SettingsError> {
        let item_id = item_id.trim().to_owned();
        let alias = alias.trim().to_owned();
        self.mutate_section(SettingsSection::Custom, move |state| {
            if let Some(existing) = state
                .custom
                .aliases
                .iter_mut()
                .find(|binding| binding.item_id == item_id)
            {
                existing.alias = alias;
            } else {
                state.custom.aliases.push(AliasBinding { item_id, alias });
            }
            Ok(())
        })
    }

    /// 移除某条目的别名；不存在时返回字段级错误。
    pub fn remove_alias(&self, item_id: &str) -> Result<ApplyOutcome, SettingsError> {
        let item_id = item_id.trim().to_owned();
        self.mutate_section(SettingsSection::Custom, move |state| {
            let before = state.custom.aliases.len();
            state
                .custom
                .aliases
                .retain(|binding| binding.item_id != item_id);
            if state.custom.aliases.len() == before {
                return Err(SettingsError::invalid("custom.aliases", "别名不存在"));
            }
            Ok(())
        })
    }

    /// 新增自定义条目；ID 为空时按当前条目生成确定性 `custom:N`，其余字段统一去空白。
    pub fn add_custom_entry(&self, entry: CustomEntry) -> Result<ApplyOutcome, SettingsError> {
        let mut entry = normalize_custom_entry(entry);
        self.mutate_section(SettingsSection::Custom, move |state| {
            if entry.id.is_empty() {
                entry.id = next_custom_entry_id(&state.custom);
            }
            state.custom.entries.push(entry);
            Ok(())
        })
    }

    /// 覆盖已有 ID 的自定义条目；ID 为空直接拒绝，避免意外生成新条目。
    pub fn upsert_custom_entry(&self, entry: CustomEntry) -> Result<ApplyOutcome, SettingsError> {
        let entry = normalize_custom_entry(entry);
        if entry.id.is_empty() {
            return Err(SettingsError::invalid(
                "custom.entries.id",
                "条目 ID 不能为空",
            ));
        }
        self.mutate_section(SettingsSection::Custom, move |state| {
            if let Some(existing) = state
                .custom
                .entries
                .iter_mut()
                .find(|item| item.id == entry.id)
            {
                *existing = entry;
            } else {
                state.custom.entries.push(entry);
            }
            Ok(())
        })
    }

    /// 移除指定 ID 的自定义条目；不存在时返回字段级错误。
    pub fn remove_custom_entry(&self, id: &str) -> Result<ApplyOutcome, SettingsError> {
        let id = id.trim().to_owned();
        self.mutate_section(SettingsSection::Custom, move |state| {
            let before = state.custom.entries.len();
            state.custom.entries.retain(|entry| entry.id != id);
            if state.custom.entries.len() == before {
                return Err(SettingsError::invalid("custom.entries", "自定义条目不存在"));
            }
            Ok(())
        })
    }

    /// 启用或停用指定自定义条目，保留其配置与触发词占位。
    pub fn set_custom_entry_enabled(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<ApplyOutcome, SettingsError> {
        let id = id.trim().to_owned();
        self.mutate_section(SettingsSection::Custom, move |state| {
            let Some(entry) = state.custom.entries.iter_mut().find(|item| item.id == id) else {
                return Err(SettingsError::invalid("custom.entries", "自定义条目不存在"));
            };
            entry.enabled = enabled;
            Ok(())
        })
    }

    /// 整组替换隐私设置。
    pub fn update_privacy(&self, privacy: PrivacySettings) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Privacy, move |state| {
            state.privacy = privacy.clone();
            Ok(())
        })
    }

    /// 设置是否保留搜索历史与最近使用显示；不直接清除已有历史数据。
    pub fn set_keep_search_history(&self, enabled: bool) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Privacy, move |state| {
            state.privacy.keep_search_history = enabled;
            Ok(())
        })
    }

    /// 整组替换插件相关宿主设置；只包含开发者模式，不触碰 P11 权限。
    pub fn update_plugin_settings(
        &self,
        settings: PluginSettings,
    ) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Plugins, move |state| {
            state.plugins = settings.clone();
            Ok(())
        })
    }

    /// 开启或关闭开发者模式；与 P11 权限授权完全分离，不自动授予任何权限。
    pub fn set_developer_mode(&self, enabled: bool) -> Result<ApplyOutcome, SettingsError> {
        self.mutate_section(SettingsSection::Plugins, move |state| {
            state.plugins.developer_mode = enabled;
            Ok(())
        })
    }

    /// 在设置事务锁内统一提交启动器状态与别名映射，供旧调用方兼容使用。
    ///
    /// `aliases` 视为完整期望快照，基准从存储中的启动器状态推断，再按字段做三方
    /// 合并；兼容入口也绝不会用旧快照整组覆盖设置页已提交的新别名。
    pub fn persist_launcher_state(
        &self,
        launcher: Value,
        aliases: Option<Vec<AliasBinding>>,
        observed_history_generation: u64,
    ) -> Result<(), SettingsError> {
        let guard = self.begin_operation()?;
        let alias_sync = match aliases {
            Some(desired) => {
                let old_launcher = self.read_raw_value(LAUNCHER_STATE_KEY)?;
                let old_settings = self.read_raw_value(SETTINGS_KEY)?;
                let base = infer_base_alias_bindings(old_launcher.as_ref(), old_settings.as_ref());
                Some(AliasSync {
                    base,
                    desired,
                    observed_revision: 0,
                })
            }
            None => None,
        };
        self.persist_launcher_state_guarded(
            guard,
            launcher,
            alias_sync,
            observed_history_generation,
        )
        .map(|_| ())
    }

    /// 在设置事务锁内提交启动器状态与带基准的三方别名同步，并返回设置快照回读确认值。
    ///
    /// 返回 `Some(aliases)` 为实际写入并回读的 `custom.aliases`；服务端因并发冲突跳过
    /// 某个旧编辑时该列表不会包含它，写线程必须据此校准运行时基线与待确认编辑，不能
    /// 仅凭 `Ok` 假定所有候选均已落盘。
    pub fn persist_launcher_state_with_alias_sync_confirmed(
        &self,
        launcher: Value,
        alias_sync: Option<AliasSync>,
        observed_history_generation: u64,
    ) -> Result<Option<Vec<AliasBinding>>, SettingsError> {
        let guard = self.begin_operation()?;
        self.persist_launcher_state_guarded(
            guard,
            launcher,
            alias_sync,
            observed_history_generation,
        )
    }

    /// 兼容入口：保持旧 `Result<(), _>` 签名，内部走带回读确认值的事务实现。
    pub fn persist_launcher_state_with_alias_sync(
        &self,
        launcher: Value,
        alias_sync: Option<AliasSync>,
        observed_history_generation: u64,
    ) -> Result<(), SettingsError> {
        self.persist_launcher_state_with_alias_sync_confirmed(
            launcher,
            alias_sync,
            observed_history_generation,
        )
        .map(|_| ())
    }

    /// 持有操作锁后的统一持久化实现：校验历史代次、合并别名、写后回读与失败回滚。
    fn persist_launcher_state_guarded(
        &self,
        guard: SettingsOperationGuard<'_>,
        mut launcher: Value,
        alias_sync: Option<AliasSync>,
        observed_history_generation: u64,
    ) -> Result<Option<Vec<AliasBinding>>, SettingsError> {
        let current_generation = self.lifecycle.history_generation();
        let Some(object) = launcher.as_object_mut() else {
            return Err(SettingsError::new(
                SettingsErrorKind::StateCorrupt,
                "persist-launcher",
                "启动器状态不是 JSON 对象（内容已隐藏）",
            ));
        };
        if observed_history_generation != current_generation {
            object.insert("recentIds".to_owned(), Value::Array(Vec::new()));
            object.insert("history".to_owned(), Value::Array(Vec::new()));
        }
        let old_launcher = self.read_raw_value(LAUNCHER_STATE_KEY)?;
        let old_settings = if alias_sync.is_some() {
            self.read_raw_value(SETTINGS_KEY)?
        } else {
            None
        };
        let new_settings = if let Some(sync) = alias_sync {
            let mut settings = match old_settings.clone() {
                Some(value) => serde_json::from_value::<SettingsState>(value).map_err(|_| {
                    SettingsError::new(
                        SettingsErrorKind::StateCorrupt,
                        "persist-launcher",
                        "设置快照无法解析，别名未写入（内容已隐藏）",
                    )
                })?,
                None => SettingsState::default(),
            };
            let observed_revision = sync.observed_revision;
            merge_alias_sync_into_settings(&mut settings, &sync, |item_id| {
                self.lifecycle
                    .alias_changed_after(item_id, observed_revision)
            });
            validate_state(&settings)?;
            apply_settings_aliases_to_launcher(&mut launcher, &settings);
            let value = serde_json::to_value(&settings).map_err(|error| {
                SettingsError::new(
                    SettingsErrorKind::StateCorrupt,
                    "persist-launcher",
                    format!("设置快照序列化失败：{error}"),
                )
            })?;
            Some((value, settings.custom.aliases.clone()))
        } else {
            None
        };
        guard.ensure_active()?;
        let mut settings_written = false;
        let mut launcher_written = false;
        let mut confirmed_aliases: Option<Vec<AliasBinding>> = None;
        let write_result: Result<(), SettingsError> = (|| {
            if let Some((value, _)) = &new_settings {
                self.write_raw_key(SETTINGS_KEY, value)?;
                settings_written = true;
            }
            self.write_raw_key(LAUNCHER_STATE_KEY, &launcher)?;
            launcher_written = true;
            guard.ensure_active()?;
            let stored_launcher = self.read_raw_value(LAUNCHER_STATE_KEY)?;
            if stored_launcher.as_ref() != Some(&launcher) {
                return Err(self.mismatch_error("persist-launcher", "启动器状态写入后回读不一致"));
            }
            if let Some((_, expected_aliases)) = &new_settings {
                let stored_settings = self.read_raw_value(SETTINGS_KEY)?.ok_or_else(|| {
                    self.mismatch_error("persist-launcher", "设置别名写入后未读回设置快照")
                })?;
                let readback = parse_settings_value(stored_settings)?;
                if readback.custom.aliases != *expected_aliases {
                    return Err(self.mismatch_error("persist-launcher", "设置别名回读与期望不一致"));
                }
                // 以真实回读值作为确认结果；被服务端合并规则跳过的旧编辑不在其中。
                confirmed_aliases = Some(readback.custom.aliases);
            }
            Ok(())
        })();
        if let Err(error) = write_result {
            let mut problems = Vec::new();
            if settings_written {
                let restored = self
                    .write_raw_or_remove(SETTINGS_KEY, old_settings.clone())
                    .and_then(|_| {
                        let readback = self.read_raw_value(SETTINGS_KEY)?;
                        if readback == old_settings {
                            Ok(())
                        } else {
                            Err(self
                                .mismatch_error("rollback-launcher", "设置快照回滚后与旧值不一致"))
                        }
                    });
                if let Err(rollback_error) = restored {
                    problems.push(format!("设置回滚失败：{}", rollback_error.message()));
                }
            }
            if launcher_written {
                let restored = self
                    .write_raw_or_remove(LAUNCHER_STATE_KEY, old_launcher.clone())
                    .and_then(|_| {
                        let readback = self.read_raw_value(LAUNCHER_STATE_KEY)?;
                        if readback == old_launcher {
                            Ok(())
                        } else {
                            Err(self.mismatch_error(
                                "rollback-launcher",
                                "启动器状态回滚后与旧值不一致",
                            ))
                        }
                    });
                if let Err(rollback_error) = restored {
                    problems.push(format!("启动器状态回滚失败：{}", rollback_error.message()));
                }
            }
            let status = if problems.is_empty() {
                RollbackStatus::Restored
            } else {
                RollbackStatus::Failed {
                    message: problems.join("；"),
                }
            };
            return Err(error.with_rollback(status));
        }
        Ok(confirmed_aliases)
    }

    /// 记录一次已提交的历史清除：递增代次并入队带代次的宿主副作用，唤醒主循环。
    fn record_history_cleared(&self, report: &HistoryClearReport) {
        let generation = self.lifecycle.bump_history_generation();
        self.push_host_effect(SettingsHostEffect::HistoryCleared {
            report: report.clone(),
            generation,
        });
    }

    /// 清除 P10 启动器状态中的搜索历史与最近使用，保留别名和固定项。
    ///
    /// 先创建 P06 备份，写入后回读确认；失败时恢复原 JSON 原文，避免只清一半。
    pub fn clear_search_history(&self) -> Result<HistoryClearReport, SettingsError> {
        let guard = self.begin_operation()?;
        let Some(raw) = self.read_raw_value(LAUNCHER_STATE_KEY)? else {
            let report = HistoryClearReport {
                removed_history_entries: 0,
                removed_recent_entries: 0,
                backup_path: None,
            };
            self.record_history_cleared(&report);
            return Ok(report);
        };
        let Some(object) = raw.as_object() else {
            return Err(SettingsError::new(
                SettingsErrorKind::StateCorrupt,
                "clear-search-history",
                "启动器状态不是 JSON 对象（内容已隐藏）；原件已保留",
            ));
        };
        let removed_history_entries = object
            .get("history")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let removed_recent_entries = object
            .get("recentIds")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if removed_history_entries == 0 && removed_recent_entries == 0 {
            let report = HistoryClearReport {
                removed_history_entries: 0,
                removed_recent_entries: 0,
                backup_path: None,
            };
            self.record_history_cleared(&report);
            return Ok(report);
        }
        guard.ensure_active()?;
        let backup = self.create_backup_inner("before-clear-history")?;
        guard.ensure_active()?;
        let mut updated = raw.clone();
        if let Some(map) = updated.as_object_mut() {
            map.insert("history".to_owned(), Value::Array(Vec::new()));
            map.insert("recentIds".to_owned(), Value::Array(Vec::new()));
        }
        let write_result = self
            .write_raw_key(LAUNCHER_STATE_KEY, &updated)
            .and_then(|_| {
                let readback = self
                    .read_raw_value(LAUNCHER_STATE_KEY)?
                    .ok_or_else(|| self.mismatch_error("clear-search-history", "清除后状态缺失"))?;
                let history_empty = readback
                    .get("history")
                    .and_then(Value::as_array)
                    .is_some_and(|items| items.is_empty());
                let recent_empty = readback
                    .get("recentIds")
                    .and_then(Value::as_array)
                    .is_some_and(|items| items.is_empty());
                if !history_empty || !recent_empty {
                    return Err(
                        self.mismatch_error("clear-search-history", "清除后回读仍含历史条目")
                    );
                }
                Ok(())
            });
        if let Err(error) = write_result {
            let rollback = self.write_raw_key(LAUNCHER_STATE_KEY, &raw).and_then(|_| {
                let restored = self.read_raw_value(LAUNCHER_STATE_KEY)?;
                if restored.as_ref() == Some(&raw) {
                    Ok(())
                } else {
                    Err(self.mismatch_error("clear-search-history", "回滚后状态与原件不一致"))
                }
            });
            let status = match rollback {
                Ok(()) => RollbackStatus::Restored,
                Err(rollback_error) => RollbackStatus::Failed {
                    message: rollback_error.message().to_owned(),
                },
            };
            return Err(error.with_rollback(status));
        }
        let report = HistoryClearReport {
            removed_history_entries,
            removed_recent_entries,
            backup_path: Some(backup.path),
        };
        self.record_history_cleared(&report);
        Ok(report)
    }

    /// 读取真实 P11 插件列表及权限行，作为插件设置页与权限动作后的权威回读。
    pub fn list_plugins(&self) -> Result<Vec<PluginPermissionView>, SettingsError> {
        let _guard = self.begin_operation()?;
        self.list_plugins_inner()
    }

    /// 在操作锁内读取 P11 权限列表；供授权/撤销回读与 initial_snapshot 复用。
    fn list_plugins_inner(&self) -> Result<Vec<PluginPermissionView>, SettingsError> {
        if self.manager.has_pending_transaction() {
            return Err(SettingsError::new(
                SettingsErrorKind::Plugin,
                "list-plugins",
                "插件事务尚未确认或回滚；请完成事务或重启恢复后再管理权限",
            ));
        }
        let summaries = self.manager.list_plugins();
        let mut views = Vec::with_capacity(summaries.len());
        for summary in summaries {
            // 开发者模式调试详情只读清单/运行时候选；读取失败不阻断权限管理。
            let details = self.manager.get_plugin(&summary.id).ok();
            views.push(plugin_view_from_summary(&summary, details.as_ref()));
        }
        Ok(views)
    }

    /// 通过 P11 授权一个已声明权限，并立刻用 `authorization` 回读验证结果。
    pub fn grant_permission(
        &self,
        plugin_id: &str,
        permission: &str,
    ) -> Result<PluginPermissionOutcome, SettingsError> {
        let guard = self.begin_operation()?;
        guard.ensure_active()?;
        self.manager
            .grant_permission(plugin_id, permission)
            .map_err(|error| plugin_error("grant-permission", error))?;
        let readback = self
            .manager
            .authorization(plugin_id)
            .map_err(|error| plugin_error("authorization", error))?;
        let runtime_scoped = permission_policy(permission_base(permission))
            .is_some_and(|policy| policy.grant == PermissionGrant::Runtime);
        if readback.revoked.iter().any(|item| item == permission)
            || (runtime_scoped
                && !readback
                    .runtime_granted
                    .iter()
                    .any(|item| item == permission))
        {
            return Err(self.mismatch_error(
                "grant-permission",
                "P11 授权后回读仍未生效，请刷新插件权限列表",
            ));
        }
        let plugins = self.list_plugins_inner()?;
        let outcome = PluginPermissionOutcome {
            plugin_id: plugin_id.to_owned(),
            permission: permission.to_owned(),
            snapshot: readback,
            plugins,
        };
        self.push_host_effect(SettingsHostEffect::PluginPermissionsChanged(Box::new(
            outcome.clone(),
        )));
        Ok(outcome)
    }

    /// 通过 P11 撤销一个已声明权限，并立刻回读确认撤销已持久化且不再生效。
    ///
    /// P11 在停止插件实例失败时已先持久化撤销与新 epoch；此时仍需回读并投递
    /// 权限变更副作用，保证关窗/退出后主窗口命令、活动面板与显式资源不会滞留旧授权。
    pub fn revoke_permission(
        &self,
        plugin_id: &str,
        permission: &str,
    ) -> Result<PluginPermissionOutcome, SettingsError> {
        let guard = self.begin_operation()?;
        guard.ensure_active()?;
        let revoke_error = self
            .manager
            .revoke_permission(plugin_id, permission)
            .err()
            .map(|error| plugin_error("revoke-permission", error));
        match self.manager.authorization(plugin_id) {
            Ok(readback) => {
                let revoked_persisted = readback.revoked.iter().any(|item| item == permission)
                    && !readback
                        .effective_granted
                        .iter()
                        .any(|item| item == permission);
                if revoked_persisted {
                    let plugins = if revoke_error.is_some() {
                        self.list_plugins_inner().unwrap_or_default()
                    } else {
                        self.list_plugins_inner()?
                    };
                    let outcome = PluginPermissionOutcome {
                        plugin_id: plugin_id.to_owned(),
                        permission: permission.to_owned(),
                        snapshot: readback,
                        plugins,
                    };
                    self.push_host_effect(SettingsHostEffect::PluginPermissionsChanged(Box::new(
                        outcome.clone(),
                    )));
                    return match revoke_error {
                        Some(error) => Err(error),
                        None => Ok(outcome),
                    };
                }
                if let Some(error) = revoke_error {
                    return Err(error);
                }
                Err(self.mismatch_error(
                    "revoke-permission",
                    "P11 撤销后回读仍显示权限生效，请刷新插件权限列表",
                ))
            }
            Err(error) => {
                if let Some(error) = revoke_error {
                    return Err(error);
                }
                Err(plugin_error("authorization", error))
            }
        }
    }

    /// 清除非活动插件的 P11 独立数据目录与 P06 两个插件命名空间，并回读确认。
    pub fn clear_plugin_data(
        &self,
        plugin_id: &str,
    ) -> Result<PluginDataClearReport, SettingsError> {
        let guard = self.begin_operation()?;
        guard.ensure_active()?;
        let report = self
            .manager
            .clear_plugin_data(plugin_id)
            .map_err(|error| plugin_error("clear-plugin-data", error))?;
        let settings_namespace = format!("plugin-settings:{plugin_id}");
        let storage_namespace = format!("plugin:{plugin_id}");
        let settings_deleted = self.delete_namespace(&settings_namespace)?;
        let storage_deleted = self.delete_namespace(&storage_namespace)?;
        let remaining_settings = self
            .read_namespace_count(&settings_namespace)
            .map_err(|error| storage_error("verify-plugin-settings", error))?;
        let remaining_storage = self
            .read_namespace_count(&storage_namespace)
            .map_err(|error| storage_error("verify-plugin-storage", error))?;
        if report.data_dir.exists() || remaining_settings != 0 || remaining_storage != 0 {
            return Err(self.mismatch_error("clear-plugin-data", "插件数据清除后回读仍存在残留"));
        }
        Ok(PluginDataClearReport {
            plugin_id: plugin_id.to_owned(),
            removed: report.removed,
            settings_deleted,
            storage_deleted,
            data_dir: report.data_dir,
        })
    }

    /// 返回可用 P06 数据库备份列表，供配置页展示与宿主恢复选择。
    pub fn list_backups(&self) -> Result<Vec<BackupInfo>, SettingsError> {
        let _guard = self.begin_operation()?;
        self.list_backups_inner()
    }

    /// 在操作锁内读取备份列表，避免与设置写入或恢复准备交错。
    fn list_backups_inner(&self) -> Result<Vec<BackupInfo>, SettingsError> {
        self.block_on(self.storage.list_backups())
            .map_err(|error| storage_error("list-backups", error))
    }

    /// 手动创建一致性 P06 备份，返回校验后的备份信息。
    pub fn create_backup(&self, reason: &str) -> Result<BackupInfo, SettingsError> {
        let _guard = self.begin_operation()?;
        self.create_backup_inner(reason)
    }

    /// 在操作锁内创建备份；供公开入口与清除历史/导入恢复复用避免嵌套加锁。
    fn create_backup_inner(&self, reason: &str) -> Result<BackupInfo, SettingsError> {
        self.block_on(self.storage.create_backup(reason))
            .map_err(|error| storage_error("create-backup", error))
    }

    /// 导出当前有效配置为带摘要的 JSON 文本；配置损坏时拒绝导出并保留原件。
    pub fn export_json(&self) -> Result<String, SettingsError> {
        let _guard = self.begin_operation()?;
        let state = self.load_inner()?;
        build_export_json(&state, now_unix_ms(), crate::CRATE_VERSION)
    }

    /// 导出配置到指定文件，返回字节数与摘要供界面展示与核对。
    pub fn export_to_file(&self, path: &Path) -> Result<ExportedFile, SettingsError> {
        let _guard = self.begin_operation()?;
        if path.as_os_str().is_empty() {
            return Err(SettingsError::invalid(
                "config.export.path",
                "导出路径不能为空",
            ));
        }
        let state = self.load_inner()?;
        let exported_at_unix_ms = now_unix_ms();
        let json = build_export_json(&state, exported_at_unix_ms, crate::CRATE_VERSION)?;
        let sha256 = state_digest(&state)?;
        std::fs::write(path, json.as_bytes()).map_err(|error| {
            SettingsError::new(
                SettingsErrorKind::ExportFailed,
                "export-file",
                format!("写入导出文件失败：{error}"),
            )
        })?;
        Ok(ExportedFile {
            path: path.to_path_buf(),
            bytes: json.len(),
            sha256,
            exported_at_unix_ms,
        })
    }

    /// 从 JSON 文本导入配置：完整校验 → 创建备份 → 持久化 → 分组应用与回读 → 失败回滚。
    ///
    /// 该路径完全不读写 P11 插件授权记录，因此即使导入旧配置或伪造字段也无法
    /// 提升插件权限；`SettingsState` 本身也不包含任何插件权限字段。
    pub fn import_json(&self, text: &str) -> Result<ConfigOutcome, SettingsError> {
        let candidate = parse_export_json(text)?;
        self.apply_full_state(candidate, "import-config", "before-settings-import", true)
    }

    /// 从隔离文件读取配置并导入；先按上限检查，拒绝超大或非 UTF-8 文件。
    pub fn import_from_file(&self, path: &Path) -> Result<ConfigOutcome, SettingsError> {
        if path.as_os_str().is_empty() {
            return Err(SettingsError::invalid(
                "config.import.path",
                "导入路径不能为空",
            ));
        }
        let metadata = std::fs::metadata(path).map_err(|error| {
            SettingsError::new(
                SettingsErrorKind::ImportInvalid,
                "import-file",
                format!("无法读取导入文件：{error}"),
            )
        })?;
        if metadata.len() > MAX_IMPORT_BYTES as u64 {
            return Err(SettingsError::new(
                SettingsErrorKind::ImportInvalid,
                "import-file",
                format!("配置文件超过 {MAX_IMPORT_BYTES} 字节上限"),
            ));
        }
        let bytes = std::fs::read(path).map_err(|error| {
            SettingsError::new(
                SettingsErrorKind::ImportInvalid,
                "import-file",
                format!("无法读取导入文件：{error}"),
            )
        })?;
        let text = String::from_utf8(bytes).map_err(|_| {
            SettingsError::new(
                SettingsErrorKind::ImportInvalid,
                "import-file",
                "配置文件不是有效 UTF-8 文本",
            )
        })?;
        self.import_json(&text)
    }

    /// 恢复全部默认设置：先创建备份，再按分组应用与回读，失败时回滚原配置与宿主状态。
    pub fn restore_defaults(&self) -> Result<ConfigOutcome, SettingsError> {
        self.apply_full_state(
            SettingsState::default(),
            "restore-defaults",
            "before-restore-defaults",
            false,
        )
    }

    /// 通用分组事务：读取旧值 → 校验候选 → 写库回读 → 应用宿主回读 → 失败双向回滚。
    fn mutate_section<F>(
        &self,
        section: SettingsSection,
        mutate: F,
    ) -> Result<ApplyOutcome, SettingsError>
    where
        F: FnOnce(&mut SettingsState) -> Result<(), SettingsError>,
    {
        let guard = self.begin_operation()?;
        let old = self.load_inner()?;
        let mut candidate = old.clone();
        mutate(&mut candidate)?;
        validate_state(&candidate)?;
        if candidate == old {
            return Ok(ApplyOutcome {
                section,
                state: candidate,
                events: Vec::new(),
            });
        }
        let old_value = serde_json::to_value(&old).map_err(|error| {
            SettingsError::new(
                SettingsErrorKind::StateCorrupt,
                "serialize-state",
                format!("设置快照序列化失败：{error}"),
            )
        })?;
        let new_value = serde_json::to_value(&candidate).map_err(|error| {
            SettingsError::new(
                SettingsErrorKind::StateCorrupt,
                "serialize-state",
                format!("设置快照序列化失败：{error}"),
            )
        })?;
        guard.ensure_active()?;
        let persist_result = self.persist_and_verify(&new_value, &candidate);
        if let Err(error) = persist_result {
            let status = self.restore_persisted_status(&old_value);
            return Err(error.with_rollback(status));
        }
        if let Err(error) = guard.ensure_active() {
            let status = self.restore_persisted_status(&old_value);
            return Err(error.with_rollback(status));
        }
        // 在宿主应用回调前推进别名版本，保证主线程在此期间捕获的快照能看到新版本；
        // 即使后续回滚，旧快照因观察版本落后也会保守跳过并发条目，不会覆盖新值。
        self.lifecycle
            .record_alias_changes(&old.custom.aliases, &candidate.custom.aliases);
        if let Err(error) = self.apply_and_verify_host(section, &candidate) {
            let status = self.rollback_section(&old_value, &old, section, &error, None);
            return Err(error.with_rollback(status));
        }
        Ok(ApplyOutcome {
            section,
            state: candidate.clone(),
            events: events_for(section, &old, &candidate),
        })
    }

    /// 导入/恢复默认的整份事务：备份、持久化、按变化分组应用并在失败时双向回滚。
    fn apply_full_state(
        &self,
        candidate: SettingsState,
        operation: &str,
        backup_reason: &str,
        imported: bool,
    ) -> Result<ConfigOutcome, SettingsError> {
        let guard = self.begin_operation()?;
        validate_state(&candidate)?;
        let old_raw = self.read_raw_value(SETTINGS_KEY)?;
        let old_valid = old_raw
            .as_ref()
            .and_then(|value| parse_settings_value(value.clone()).ok());
        let host_before = self.read_host_state()?;
        guard.ensure_active()?;
        let backup = self.create_backup_inner(backup_reason)?;
        guard.ensure_active()?;
        let new_value = serde_json::to_value(&candidate).map_err(|error| {
            SettingsError::new(
                SettingsErrorKind::StateCorrupt,
                "serialize-state",
                format!("设置快照序列化失败：{error}"),
            )
        })?;
        let changed_sections: Vec<SettingsSection> = SettingsSection::ALL
            .into_iter()
            .filter(|section| {
                old_valid
                    .as_ref()
                    .is_none_or(|old| old.section(*section) != candidate.section(*section))
            })
            .collect();
        if let Err(error) = self.persist_and_verify(&new_value, &candidate) {
            let status = self.restore_persisted_only_with_backup(
                &old_raw,
                &error,
                operation,
                Some(&backup.path),
            );
            return Err(error.with_rollback(status));
        }
        if let Err(error) = guard.ensure_active() {
            let status = self.restore_persisted_only_with_backup(
                &old_raw,
                &error,
                operation,
                Some(&backup.path),
            );
            return Err(error.with_rollback(status));
        }
        let old_aliases = old_valid
            .as_ref()
            .map(|state| state.custom.aliases.clone())
            .unwrap_or_else(|| host_before.custom.aliases.clone());
        self.lifecycle
            .record_alias_changes(&old_aliases, &candidate.custom.aliases);
        for section in &changed_sections {
            if let Err(error) = guard.ensure_active() {
                let rolled = self.rollback_config_transaction(
                    operation,
                    &error,
                    &old_raw,
                    &host_before,
                    &changed_sections,
                    Some(&backup.path),
                );
                return Err(rolled);
            }
            if let Err(error) = self.apply_and_verify_host(*section, &candidate) {
                let rolled = self.rollback_config_transaction(
                    operation,
                    &error,
                    &old_raw,
                    &host_before,
                    &changed_sections,
                    Some(&backup.path),
                );
                return Err(rolled);
            }
        }
        let old_for_events = old_valid.unwrap_or_else(|| host_before.clone());
        let mut events = Vec::new();
        for section in &changed_sections {
            events.extend(events_for(*section, &old_for_events, &candidate));
        }
        if imported {
            events.push(SettingsEvent::ConfigImported {
                backup_path: Some(backup.path.clone()),
            });
        } else {
            events.push(SettingsEvent::DefaultsRestored {
                backup_path: Some(backup.path.clone()),
            });
        }
        Ok(ConfigOutcome {
            state: candidate,
            applied_sections: changed_sections,
            backup_path: Some(backup.path),
            events,
        })
    }

    /// 写入候选快照并从 P06 重新读取整份状态，确认持久化结果与候选完全一致。
    fn persist_and_verify(
        &self,
        value: &Value,
        expected: &SettingsState,
    ) -> Result<(), SettingsError> {
        self.write_raw_key(SETTINGS_KEY, value)?;
        let stored = self
            .read_raw_value(SETTINGS_KEY)?
            .ok_or_else(|| self.mismatch_error("persist", "写入后未读回设置快照"))?;
        let readback = parse_settings_value(stored)?;
        if readback != *expected {
            return Err(self.mismatch_error("persist", "持久化回读与期望设置不一致"));
        }
        Ok(())
    }

    /// 应用指定分组到宿主端口，依次校验 apply 返回与独立 read 回读，任一不符即报错。
    fn apply_and_verify_host(
        &self,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<(), SettingsError> {
        let applied = self
            .host
            .apply_section_for(self.host_session, section, state)
            .map_err(|error| port_error("apply", section, error))?;
        validate_host_readback(section, state, applied, "apply")?;
        let readback = self
            .host
            .read_section_for(self.host_session, section)
            .map_err(|error| port_error("read", section, error))?;
        validate_host_readback(section, state, readback, "read")
    }

    /// 读取宿主当前各分组状态并拼成完整快照，作为整份事务失败时的宿主回滚基线。
    fn read_host_state(&self) -> Result<SettingsState, SettingsError> {
        let mut state = SettingsState::default();
        for section in SettingsSection::ALL {
            let readback = self
                .host
                .read_section_for(self.host_session, section)
                .map_err(|error| port_error("read", section, error))?;
            if readback.section() != section {
                return Err(self.mismatch_error(
                    "read-host",
                    &format!("宿主端口返回了其它分组（期望 {}）", section.as_str()),
                ));
            }
            match readback {
                HostReadback::General(value) => state.general = value,
                HostReadback::Appearance(value) => state.appearance = value,
                HostReadback::Shortcut(value) => {
                    state.shortcut = ShortcutSettings {
                        global: value.global,
                        item_shortcuts: value.item_shortcuts,
                    };
                }
                HostReadback::Search(value) => state.search = value,
                HostReadback::Custom(value) => state.custom = value,
                HostReadback::Privacy(value) => state.privacy = value,
                HostReadback::Plugins(value) => state.plugins = value,
            }
        }
        Ok(state)
    }

    /// 只恢复持久化旧值（宿主尚未或无需改动），并回读确认旧 JSON 已恢复。
    fn restore_persisted_only(&self, old_value: &Value) -> Result<(), SettingsError> {
        self.restore_raw_stored(Some(old_value.clone()))
    }

    /// 把恢复持久化旧值的失败折叠为回滚状态，供普通分组事务统一写回错误。
    fn restore_persisted_status(&self, old_value: &Value) -> RollbackStatus {
        match self.restore_persisted_only(old_value) {
            Ok(()) => RollbackStatus::Restored,
            Err(error) => RollbackStatus::Failed {
                message: error.message().to_owned(),
            },
        }
    }

    /// 整份事务持久化失败时恢复旧原文；记录原始错误与备份位置，避免回滚失败被忽略。
    fn restore_persisted_only_with_backup(
        &self,
        old_raw: &Option<Value>,
        original: &SettingsError,
        operation: &str,
        backup: Option<&PathBuf>,
    ) -> RollbackStatus {
        match self.restore_raw_stored(old_raw.clone()) {
            Ok(()) => RollbackStatus::Restored,
            Err(error) => RollbackStatus::Failed {
                message: rollback_failed(operation, original, error.message(), backup)
                    .message()
                    .to_owned(),
            },
        }
    }

    /// 把存储恢复为给定 JSON 原文或删除键，并回读比对，用于回滚持久化状态。
    fn restore_raw_stored(&self, raw: Option<Value>) -> Result<(), SettingsError> {
        self.write_raw_or_remove(SETTINGS_KEY, raw.clone())?;
        let restored = self.read_raw_value(SETTINGS_KEY)?;
        if restored == raw {
            Ok(())
        } else {
            Err(self.mismatch_error("rollback", "回滚后设置原文与旧值不一致"))
        }
    }

    /// 正常分组事务失败回滚：先恢复持久化旧值，再把旧分组重新应用到宿主并回读校验。
    fn rollback_section(
        &self,
        old_value: &Value,
        old_state: &SettingsState,
        section: SettingsSection,
        original: &SettingsError,
        backup: Option<&PathBuf>,
    ) -> RollbackStatus {
        let mut problems = Vec::new();
        if let Err(error) = self.restore_persisted_only(old_value) {
            problems.push(format!("持久化恢复失败：{}", error.message()));
        }
        if let Err(error) = self.apply_and_verify_host(section, old_state) {
            problems.push(format!(
                "宿主 {} 分组恢复失败：{}",
                section.as_str(),
                error.message()
            ));
        }
        if problems.is_empty() {
            RollbackStatus::Restored
        } else {
            RollbackStatus::Failed {
                message: rollback_failed("rollback", original, problems.join("；"), backup)
                    .message()
                    .to_owned(),
            }
        }
    }

    /// 整份事务失败回滚：恢复旧原文并按相反顺序把改动分组恢复到宿主基线并回读。
    fn rollback_config_transaction(
        &self,
        operation: &str,
        original: &SettingsError,
        old_raw: &Option<Value>,
        host_before: &SettingsState,
        changed_sections: &[SettingsSection],
        backup: Option<&PathBuf>,
    ) -> SettingsError {
        let mut problems = Vec::new();
        if let Err(error) = self.restore_raw_stored(old_raw.clone()) {
            problems.push(format!("持久化恢复失败：{}", error.message()));
        }
        for section in changed_sections.iter().rev() {
            if let Err(error) = self.apply_and_verify_host(*section, host_before) {
                problems.push(format!(
                    "宿主 {} 分组恢复失败：{}",
                    section.as_str(),
                    error.message()
                ));
            }
        }
        if problems.is_empty() {
            original.clone().with_rollback(RollbackStatus::Restored)
        } else {
            rollback_failed(operation, original, problems.join("；"), backup)
        }
    }

    /// 构造回读不一致错误，消息不包含配置原文，便于界面直接展示。
    fn mismatch_error(&self, operation: &str, detail: &str) -> SettingsError {
        SettingsError::new(SettingsErrorKind::ApplyMismatch, operation, detail)
    }

    /// 读取 `app/settings.v1` 原始 JSON，不存在返回 None。
    fn read_raw_value(&self, key: &str) -> Result<Option<Value>, SettingsError> {
        self.block_on(self.storage.settings_get(SETTINGS_NAMESPACE, key))
            .map_err(|error| storage_error("settings-get", error))
    }

    /// 读取设置快照原始值，供导入/恢复默认保存并回滚损坏原文。
    fn read_stored_value(&self) -> Result<Option<Value>, SettingsError> {
        self.read_raw_value(SETTINGS_KEY)
    }

    /// 写入指定设置键的 JSON 值。
    fn write_raw_key(&self, key: &str, value: &Value) -> Result<(), SettingsError> {
        self.block_on(
            self.storage
                .settings_set(SETTINGS_NAMESPACE, key, value.clone()),
        )
        .map_err(|error| storage_error("settings-set", error))
    }

    /// 写入或删除设置快照键，用于回滚到“原本不存在”的初始状态。
    fn write_raw_or_remove(&self, key: &str, value: Option<Value>) -> Result<(), SettingsError> {
        match value {
            Some(value) => self.write_raw_key(key, &value),
            None => {
                self.block_on(self.storage.settings_remove(SETTINGS_NAMESPACE, key))
                    .map_err(|error| storage_error("settings-remove", error))?;
                Ok(())
            }
        }
    }

    /// 删除指定命名空间的全部 P06 设置，供插件数据清理。
    fn delete_namespace(&self, namespace: &str) -> Result<usize, SettingsError> {
        self.block_on(self.storage.settings_delete_namespace(namespace))
            .map_err(|error| storage_error("settings-delete-namespace", error))
    }

    /// 回读命名空间剩余条数，确认插件清理没有残留。
    fn read_namespace_count(&self, namespace: &str) -> Result<usize, StorageError> {
        let entries = self.block_on(self.storage.settings_list(namespace, None))?;
        Ok(entries.len())
    }

    /// 通过共享 Handle 阻塞等待异步存储/恢复调用完成。
    fn block_on<F>(&self, future: F) -> F::Output
    where
        F: Future + Send,
        F::Output: Send,
    {
        block_on_handle(&self.handle, future)
    }
}

/// 对指定设置状态应用一次别名三方合并；供桌面回退写入路径与事务内合并共用。
///
/// 该函数只修改 `custom.aliases`，调用方仍需校验完整状态并在写后回读，避免把
/// 旧快照整组覆盖设置页新别名；返回后若存在字段冲突会由 `validate_state` 拒绝。
pub fn apply_alias_sync_to_settings(state: &mut SettingsState, sync: &AliasSync) {
    merge_alias_sync_into_settings(state, sync, |_| false);
}

/// 把别名列表按条目 ID 转成映射；同 ID 重复仅保留最后一项，冲突由后续校验拦截。
fn alias_binding_map(bindings: &[AliasBinding]) -> BTreeMap<String, String> {
    bindings
        .iter()
        .map(|binding| (binding.item_id.clone(), binding.alias.clone()))
        .collect()
}

/// 以字段级三方合并处理主窗口别名同步：只在当前值仍等于基准时应用变更。
///
/// 设置页并发修改同一别名、删除、切换整组别名时当前值已不同于基准，此处跳过
/// 旧快照变更保留设置页新值；不同条目的主窗口编辑与设置页变更可同时保留。
fn merge_alias_sync_into_settings(
    state: &mut SettingsState,
    sync: &AliasSync,
    blocked: impl Fn(&str) -> bool,
) {
    let base = alias_binding_map(&sync.base);
    let desired = alias_binding_map(&sync.desired);
    let mut current = alias_binding_map(&state.custom.aliases);
    let mut keys: BTreeSet<String> = BTreeSet::new();
    keys.extend(base.keys().cloned());
    keys.extend(desired.keys().cloned());
    for item_id in keys {
        if blocked(&item_id) {
            // 设置页在快照观察版本之后已修改/删除该条目，旧快照不得覆盖或复活。
            continue;
        }
        let base_alias = base.get(&item_id);
        let desired_alias = desired.get(&item_id);
        if desired_alias == base_alias {
            continue;
        }
        if current.get(&item_id) != base_alias {
            // 设置页已并发提交该条目的新值/删除；旧基准不能覆盖或复活。
            continue;
        }
        match desired_alias {
            Some(alias) => {
                current.insert(item_id, alias.clone());
            }
            None => {
                current.remove(&item_id);
            }
        }
    }
    let mut merged = Vec::with_capacity(current.len());
    let mut seen = HashSet::new();
    for binding in std::mem::take(&mut state.custom.aliases) {
        if let Some(alias) = current.get(&binding.item_id)
            && seen.insert(binding.item_id.clone())
        {
            merged.push(AliasBinding {
                item_id: binding.item_id,
                alias: alias.clone(),
            });
        }
    }
    let remaining: Vec<(String, String)> = current
        .into_iter()
        .filter(|(item_id, _)| !seen.contains(item_id))
        .collect();
    for (item_id, alias) in remaining {
        merged.push(AliasBinding { item_id, alias });
    }
    state.custom.aliases = merged;
}

/// 把启动器内部别名键映射回设置条目 ID；自定义条目仅在仍存在时去掉 `user:` 前缀。
fn launcher_alias_to_settings_id(item_id: &str, entries: &[CustomEntry]) -> String {
    if let Some(stripped) = item_id.strip_prefix("user:")
        && entries.iter().any(|entry| entry.id == stripped)
    {
        stripped.to_owned()
    } else {
        item_id.to_owned()
    }
}

/// 从旧启动器状态与设置快照推断兼容入口的三方合并基准。
///
/// 旧 LauncherPersistedState 使用内部 ID（自定义条目含 `user:` 前缀）；这里复用
/// 设置快照中的自定义条目表标准化为设置条目 ID，保证与后端传入的期望列表同键。
fn infer_base_alias_bindings(
    old_launcher: Option<&Value>,
    old_settings: Option<&Value>,
) -> Vec<AliasBinding> {
    let entries: Vec<CustomEntry> = old_settings
        .and_then(|value| serde_json::from_value::<SettingsState>(value.clone()).ok())
        .map(|state| state.custom.entries)
        .unwrap_or_default();
    let Some(aliases) = old_launcher
        .and_then(|value| value.get("aliases"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut bindings: Vec<AliasBinding> = aliases
        .iter()
        .filter_map(|(item_id, alias)| {
            alias.as_str().map(|alias| AliasBinding {
                item_id: launcher_alias_to_settings_id(item_id, &entries),
                alias: alias.to_owned(),
            })
        })
        .collect();
    bindings.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    bindings
}

/// 将合并后的设置别名写回启动器状态 JSON，保持与 `settings.v1` 权威快照一致。
///
/// 即使旧主窗口快照的冲突修改被跳过，持久化的启动器状态也会对齐设置页新值，
/// 避免重启或后续普通状态写入把旧别名重新带回来。
fn apply_settings_aliases_to_launcher(launcher: &mut Value, settings: &SettingsState) {
    let Some(object) = launcher.as_object_mut() else {
        return;
    };
    let mut aliases = serde_json::Map::new();
    for binding in &settings.custom.aliases {
        let key = if settings
            .custom
            .entries
            .iter()
            .any(|entry| entry.id == binding.item_id)
        {
            format!("user:{}", binding.item_id)
        } else {
            binding.item_id.clone()
        };
        aliases.insert(key, Value::String(binding.alias.clone()));
    }
    object.insert("aliases".to_owned(), Value::Object(aliases));
}

/// 解析并严格校验持久化设置值；解析失败只返回“内容已隐藏”的错误，不回显原文。
fn parse_settings_value(value: Value) -> Result<SettingsState, SettingsError> {
    let state: SettingsState = serde_json::from_value(value).map_err(|error| {
        SettingsError::new(
            SettingsErrorKind::StateCorrupt,
            "settings-parse",
            format!("设置快照无法解析（内容已隐藏）：{error}"),
        )
    })?;
    validate_state(&state).map_err(|error| {
        SettingsError::new(
            SettingsErrorKind::StateCorrupt,
            "settings-validate",
            format!("设置快照校验失败（内容已隐藏）：{}", error.message()),
        )
    })?;
    Ok(state)
}

/// 校验宿主回读形状与字段；快捷键冲突转为专用错误，其它差异统一为回读不一致。
fn validate_host_readback(
    section: SettingsSection,
    state: &SettingsState,
    readback: HostReadback,
    phase: &str,
) -> Result<(), SettingsError> {
    if readback.section() != section {
        return Err(SettingsError::new(
            SettingsErrorKind::ApplyMismatch,
            format!("host-{phase}"),
            format!("宿主端口返回了其它分组（期望 {}）", section.as_str()),
        ));
    }
    match (section, readback) {
        (SettingsSection::General, HostReadback::General(value)) => {
            if value == state.general {
                Ok(())
            } else {
                Err(readback_mismatch(section, phase))
            }
        }
        (SettingsSection::Appearance, HostReadback::Appearance(value)) => {
            if value == state.appearance {
                Ok(())
            } else {
                Err(readback_mismatch(section, phase))
            }
        }
        (SettingsSection::Shortcut, HostReadback::Shortcut(value)) => {
            if let Some(conflict) = value.conflict {
                return Err(SettingsError::shortcut_conflict(
                    &format!("host-{phase}"),
                    conflict,
                ));
            }
            if value.global == state.shortcut.global
                && value.item_shortcuts == state.shortcut.item_shortcuts
            {
                Ok(())
            } else {
                Err(readback_mismatch(section, phase))
            }
        }
        (SettingsSection::Search, HostReadback::Search(value)) => {
            if value == state.search {
                Ok(())
            } else {
                Err(readback_mismatch(section, phase))
            }
        }
        (SettingsSection::Custom, HostReadback::Custom(value)) => {
            if value == state.custom {
                Ok(())
            } else {
                Err(readback_mismatch(section, phase))
            }
        }
        (SettingsSection::Privacy, HostReadback::Privacy(value)) => {
            if value == state.privacy {
                Ok(())
            } else {
                Err(readback_mismatch(section, phase))
            }
        }
        (SettingsSection::Plugins, HostReadback::Plugins(value)) => {
            if value == state.plugins {
                Ok(())
            } else {
                Err(readback_mismatch(section, phase))
            }
        }
        _ => Err(readback_mismatch(section, phase)),
    }
}

/// 构造宿主回读不一致错误，说明阶段（apply/read/rollback）但不回显用户设置值。
fn readback_mismatch(section: SettingsSection, phase: &str) -> SettingsError {
    SettingsError::new(
        SettingsErrorKind::ApplyMismatch,
        format!("host-{phase}"),
        format!("宿主 {} 分组回读与期望不一致", section.as_str()),
    )
}

/// 把宿主端口错误映射为设置错误，保留端口稳定码与原因。
fn port_error(
    phase: &str,
    section: SettingsSection,
    error: crate::ports::PortError,
) -> SettingsError {
    SettingsError::new(
        SettingsErrorKind::Port,
        format!("host-{phase}"),
        format!(
            "宿主应用 {} 分组失败（{}）：{}",
            section.as_str(),
            error.code(),
            error.message()
        ),
    )
}

/// 根据分组差异生成领域事件；只有相关分组包含针对性事件，避免宿主误刷新无关状态。
fn events_for(
    section: SettingsSection,
    old: &SettingsState,
    new: &SettingsState,
) -> Vec<SettingsEvent> {
    let mut events = vec![SettingsEvent::SectionApplied {
        section,
        state: new.clone(),
    }];
    match section {
        SettingsSection::Shortcut => events.push(SettingsEvent::ShortcutApplied {
            global: new.shortcut.global.clone(),
            item_shortcuts: new.shortcut.item_shortcuts.clone(),
        }),
        SettingsSection::Search => events.push(SettingsEvent::SearchConfigChanged {
            index_directories: new.search.index_directories.clone(),
            ignore_patterns: new.search.ignore_patterns.clone(),
        }),
        SettingsSection::Custom => {
            if old.custom.aliases != new.custom.aliases {
                events.push(SettingsEvent::AliasesChanged {
                    aliases: new.custom.aliases.clone(),
                });
            }
            if old.custom.entries != new.custom.entries {
                events.push(SettingsEvent::CustomEntriesChanged {
                    entries: new.custom.entries.clone(),
                });
            }
        }
        SettingsSection::Plugins => events.push(SettingsEvent::PluginDeveloperModeChanged {
            enabled: new.plugins.developer_mode,
        }),
        SettingsSection::General | SettingsSection::Appearance | SettingsSection::Privacy => {}
    }
    events
}

/// 规范化自定义条目文本字段：去首尾空白但不改模板正文，避免误删模板空格。
fn normalize_custom_entry(mut entry: CustomEntry) -> CustomEntry {
    entry.id = entry.id.trim().to_owned();
    entry.name = entry.name.trim().to_owned();
    entry.keyword = entry.keyword.trim().to_owned();
    match &mut entry.action {
        CustomAction::Command { program, .. } => *program = program.trim().to_owned(),
        CustomAction::WebSearch { url_template } => *url_template = url_template.trim().to_owned(),
        CustomAction::Folder { path } => *path = path.trim().to_owned(),
        CustomAction::TextTemplate { .. } => {}
    }
    entry
}

/// 从 P11 插件摘要构造权限视图；权限描述与授予时机来自契约目录，不本地编造。
fn plugin_view_from_summary(
    summary: &PluginSummary,
    details: Option<&runba_plugin_manager::PluginDetails>,
) -> PluginPermissionView {
    let auth = &summary.authorization;
    let mut permissions = Vec::with_capacity(auth.declared.len());
    for permission in &auth.declared {
        let base = permission_base(permission);
        let policy = permission_policy(base);
        let description = policy
            .map(|item| item.description.to_owned())
            .unwrap_or_else(|| "插件声明权限（契约目录未找到说明）".to_owned());
        let runtime_granted_required =
            policy.is_some_and(|item| item.grant == PermissionGrant::Runtime);
        permissions.push(PermissionRowView {
            permission: permission.clone(),
            description,
            runtime_granted_required,
            install_approved: auth.install_approved.iter().any(|item| item == permission),
            runtime_granted: auth.runtime_granted.iter().any(|item| item == permission),
            revoked: auth.revoked.iter().any(|item| item == permission),
            effective: auth.effective_granted.iter().any(|item| item == permission),
        });
    }
    let (runtime, commands) = match details {
        Some(details) => {
            let runtime = details.manifest.runtime.as_str().to_owned();
            let commands = details
                .manifest
                .commands
                .iter()
                .map(|command| {
                    let permissions = command
                        .permissions
                        .as_ref()
                        .map(|list| list.iter().map(|item| item.as_str().to_owned()).collect())
                        .unwrap_or_else(|| {
                            details
                                .manifest
                                .permissions
                                .iter()
                                .map(|item| item.as_str().to_owned())
                                .collect()
                        });
                    PluginCommandDebug {
                        command_id: command.id.as_str().to_owned(),
                        title: command.title.clone(),
                        stable_key: format!("{}:{}", summary.id, command.id.as_str()),
                        mode: command.mode.as_str().to_owned(),
                        accepts: command
                            .accepts
                            .iter()
                            .map(|kind| kind.as_str().to_owned())
                            .collect(),
                        permissions,
                    }
                })
                .collect();
            (runtime, commands)
        }
        None => ("unknown".to_owned(), Vec::new()),
    };
    PluginPermissionView {
        plugin_id: summary.id.clone(),
        name: summary.name.clone(),
        version: summary.version.clone(),
        state: summary.state,
        effective: auth.effective,
        epoch: auth.epoch,
        runtime,
        commands,
        permissions,
    }
}

/// 提取权限基名以查询契约目录；带参数权限（如 network:host）只取冒号前部分。
fn permission_base(permission: &str) -> &str {
    permission.split(':').next().unwrap_or(permission)
}

/// 把 P11 管理器错误映射为设置错误，保留稳定码并提示当前权威状态仍可回读。
fn plugin_error(operation: &str, error: ManagerError) -> SettingsError {
    let detail = if error.code() == "stop-failed" {
        format!(
            "{}（{}）；权限或状态已持久化，请刷新列表查看当前权威状态",
            error.message(),
            error.code()
        )
    } else {
        format!("{}（{}）", error.message(), error.code())
    };
    SettingsError::new(SettingsErrorKind::Plugin, operation, detail)
}

/// 在任意线程安全等待共享 Tokio Handle；若当前线程已在运行时上下文内则改用
/// 独立作用域线程，避免 `Handle::block_on` 在运行时代码中嵌套 panic。
pub fn block_on_handle<F>(handle: &Handle, future: F) -> F::Output
where
    F: Future + Send,
    F::Output: Send,
{
    if Handle::try_current().is_ok() {
        std::thread::scope(
            |scope| match scope.spawn(|| handle.block_on(future)).join() {
                Ok(value) => value,
                Err(payload) => std::panic::resume_unwind(payload),
            },
        )
    } else {
        handle.block_on(future)
    }
}

/// 保留 P06 完整备份恢复入口：调用方必须释放活动 `StorageService`/`PluginManager`
/// 句柄后执行，恢复会保留隔离原件并重建连接；本函数不删除任何数据库或备份。
pub fn restore_database_backup(
    handle: Handle,
    paths: StoragePaths,
    backup_path: PathBuf,
    sqlite: SqliteConfig,
) -> Result<RecoveryReport, SettingsError> {
    block_on_handle(
        &handle,
        StorageService::restore_backup(handle.clone(), paths, backup_path, sqlite),
    )
    .map_err(|error| storage_error("restore-backup", error))
}

/// 从最新有效备份恢复损坏/较新版本数据库；调用方需先释放活动存储句柄。
pub fn recover_database_with_backup(
    handle: Handle,
    paths: StoragePaths,
    sqlite: SqliteConfig,
) -> Result<RecoveryReport, SettingsError> {
    block_on_handle(
        &handle,
        StorageService::recover_with_backup(handle.clone(), paths, sqlite),
    )
    .map_err(|error| storage_error("recover-with-backup", error))
}

/// 保留损坏/较新版本原件后重置数据库；调用方需先释放活动存储句柄。
pub fn reset_database_preserving(
    handle: Handle,
    paths: StoragePaths,
    sqlite: SqliteConfig,
) -> Result<RecoveryReport, SettingsError> {
    block_on_handle(
        &handle,
        StorageService::reset_after_preserving(handle.clone(), paths, sqlite),
    )
    .map_err(|error| storage_error("reset-after-preserving", error))
}
