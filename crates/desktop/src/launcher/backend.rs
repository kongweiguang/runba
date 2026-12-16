// @author kongweiguang

//! 真实启动器宿主后端：把 P06 持久化、P07 索引、P08 搜索与 P09 视图事件接到
//! 共享 Tokio 执行器上，不依赖 GPUI 类型，便于用假窗口外壳做单元/集成回归。
//!
//! 线程模型：所有 `LauncherBackend` 方法都在桌面主线程调用；磁盘、SQLite、索引
//! 扫描/刷新、图标派生、应用启动与搜索计算都通过组合根传入的 `Handle` 派发到
//! 共享执行器，完成后把 `UiMessage` 放进线程安全队列，由主线程 tick 排空并更新
//! 视图。启动器成功隐藏、失败保留错误卡与重扫恢复都在这里有明确状态转换。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures::channel::oneshot;
use runba_app_index::{
    AppIndex, IconMediaType, IndexConfig, IndexError, IndexErrorKind, LaunchOutcome, OpenReport,
    RefreshReport,
};
use runba_contracts::{Action, ActionKind, AppId, Icon, IconKind, IconName, ItemId, ResultSource};
use runba_infrastructure::{
    DiagnosticField, DiagnosticLevel, LogConfig, SqliteConfig, StorageError, StoragePaths,
    StorageService,
};
use runba_launcher_view::model::{
    PLUGIN_CENTER_SEARCH_ACTION_ID, is_ephemeral_match_action_id, plugin_center_search_action,
};
use runba_launcher_view::{
    IconSpec, InstantResult, ItemKind, ItemSource, LauncherContext, LauncherData, LauncherEvent,
    LauncherItem, SearchOutcome, normalize_alias_input,
};
use runba_platform::{HotkeyState, SessionStatus};
use runba_search::{CommandItem, QuerySession, SearchEngine, SearchError};
use runba_settings_view::{
    AliasBinding, AliasSync, CommandTarget, CustomAction, CustomEntry, CustomSettings,
    HostReadback, PortError, SETTINGS_KEY, SETTINGS_NAMESPACE, SearchSettings, SettingsState,
    apply_alias_sync_to_settings, expand_command_args, expand_text_template, validate_state,
    web_search_url,
};
use tokio::runtime::Handle;

use super::integration::{
    InstantInput, PluginCallResult, PluginCommand, PluginIntegration, query_accepts_command,
    query_input_kind,
};
use super::state::{
    LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY, LauncherPersistedState,
    PERSISTED_STATE_VERSION, build_catalog, build_launcher_data, convert_search_outcome,
    patch_search_icons, should_persist_history_query,
};
use super::system::{DesktopSystemPort, TestSystemPort};

/// 内部错误卡条目的稳定标识；视图用标题字段显示真实主题，重试事件按此路由。
pub(super) const STARTUP_ERROR_ID: &str = "host:startup";
pub(super) const INDEX_ERROR_ID: &str = "host:index";
pub(super) const HOTKEY_ERROR_ID: &str = "host:hotkey";
pub(super) const HOST_WINDOW_ERROR_ID: &str = "host:window";
pub(super) const PERSIST_ERROR_ID: &str = "host:persist";

/// 视图更新指令；由后端在事件处理后排队，GPUI 会话统一应用到 `LauncherView`。
pub(super) enum ViewUpdate {
    Data(LauncherData),
    Search(SearchOutcome),
    Error {
        item_id: String,
        title: Option<String>,
        reason: String,
    },
    ClearError,
    ClearContext,
    ContextMatches(Vec<LauncherItem>),
    /// 同步主窗口持久固定态到视图；启动恢复、菜单切换与后端确认共用同一路径。
    WindowPinned(bool),
}

/// 初始化成功后的服务与首份状态；后台任务不能直接触碰 GPUI，只能经消息回传。
pub(super) struct InitReadyPayload {
    storage: StorageService,
    index: Arc<Mutex<AppIndex>>,
    engine: SearchEngine,
    state: LauncherPersistedState,
    report: OpenReport,
    parse_warning: bool,
}

/// 刷新触发来源：用户点击错误卡重扫时需把错误反馈到界面，周期监听失败只记诊断。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RefreshSource {
    User { failed_item_id: Option<String> },
    Watch,
}

/// 后台任务回传主线程的消息；所有字段均为可发送的纯数据或共享服务句柄。
pub(super) enum UiMessage {
    InitReady(Box<InitReadyPayload>),
    InitFailed {
        component: &'static str,
        reason: String,
    },
    SearchFinished {
        outcome: Result<runba_search::SearchOutcome, SearchError>,
    },
    IconLoaded {
        item_id: String,
        icon: Option<IconSpec>,
        /// 发起请求时分配的图标代次；刷新/重载后旧任务结果必须被丢弃。
        generation: u64,
    },
    /// 周期索引无变化时的轻量唤醒：只重试此前暂时失败的图标，不重建视图。
    RetryFailedIcons,
    LaunchFinished {
        item_id: String,
        query: String,
        result: Result<LaunchOutcome, IndexError>,
    },
    RevealFinished {
        item_id: String,
        result: Result<LaunchOutcome, IndexError>,
    },
    RefreshFinished {
        sequence: u64,
        source: RefreshSource,
        result: Result<RefreshReport, IndexError>,
    },
    PersistFinished {
        result: Result<(), String>,
    },
    /// 持久化任务对一轮主窗口别名编辑的确认/失败结果；协调器状态已由写线程更新，
    /// 主线程据此刷回内存/搜索/界面并决定是否重试剩余未确认编辑。
    AliasPersistFinished {
        result: Result<(), String>,
    },
    PluginFinished {
        item_id: String,
        query: String,
        result: PluginCallResult,
    },
    InstantFinished {
        query: String,
        generation: u64,
        instant: Option<InstantResult>,
    },
    CustomFinished {
        item_id: String,
        query: String,
        result: Result<(), String>,
    },
    IndexReloadFinished {
        search: SearchSettings,
        result: Result<AppIndex, IndexError>,
        /// 本次重载代号；超时回滚、新请求或恢复/退出后旧消息不得再应用索引。
        generation: u64,
        /// 是否需要向设置宿主回复；回复发送端保留在后端槽位，取消时可立即断开唤醒 worker。
        expects_reply: bool,
    },
}

/// 索引重载设置回复发送端；由后端槽位统一保管，取消/替换时可直接断开唤醒等待方。
type IndexReplySender = std::sync::mpsc::SyncSender<Result<HostReadback, PortError>>;

/// 持久化写队列命令；带 ack 的命令用于退出前 flush，写入任务按到达顺序串行落盘。
/// `alias_sync` 非空时携带基准/期望别名快照交设置服务字段级合并；
/// `invalidate_alias_sync` 表示设置页已给出权威别名列表，应丢弃更早的主窗口快照。
struct PersistCommand {
    state: LauncherPersistedState,
    alias_sync: Option<AliasSync>,
    invalidate_alias_sync: bool,
    /// 状态生成时宿主已观察到的历史清除代次；旧代次写入不得恢复已清除历史。
    history_generation: u64,
    ack: Option<oneshot::Sender<Result<(), String>>>,
}

/// 尚未被持久化确认的主窗口别名编辑；按提交顺序叠加在已确认基线上。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingAliasEdit {
    id: u64,
    /// 启动器内部稳定 ID（自定义条目可能含 `user:` 前缀）。
    item_id: String,
    next: Option<String>,
    observed_revision: u64,
}

/// 仅测试使用的持久化闸门：阻塞写线程直到测试放行，用确定性交错验证并发合并。
#[cfg(test)]
struct PersistTestGate {
    state: std::sync::Mutex<(bool, bool)>,
    condvar: std::sync::Condvar,
}

#[cfg(test)]
impl PersistTestGate {
    /// 创建未进入、未放行的闸门。
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new((false, false)),
            condvar: std::sync::Condvar::new(),
        }
    }

    /// 写线程到达后标记进入并等待放行；放行后后续写入直接通过。
    fn enter(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.0 = true;
        self.condvar.notify_all();
        while !state.1 {
            state = self
                .condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// 有界等待写线程进入闸门，超时返回 false 供测试稳定失败而不死锁。
    fn wait_entered(&self) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !state.0 {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            let (guard, timeout) = self
                .condvar
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
            if timeout.timed_out() && !state.0 {
                return false;
            }
        }
        true
    }

    /// 永久放行等待中的写线程。
    fn release(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.1 = true;
        self.condvar.notify_all();
    }
}

/// 主线程与持久化写线程共享的别名协调状态。
///
/// `baseline` 只保存最近一次设置页/已确认写入的权威别名；主窗口编辑作为 `pending`
/// 叠加在其上。写线程每次落盘前按最新基线+待确认编辑生成字段合并快照，成功时提交
/// 已确认编辑，失败时只移除最早失败编辑并保留更新编辑重试，避免旧快照覆盖或整批丢失。
#[derive(Default)]
struct AliasRuntimeState {
    baseline: BTreeMap<String, String>,
    pending: Vec<PendingAliasEdit>,
    custom_entry_ids: Vec<String>,
    next_edit_id: u64,
    #[cfg(test)]
    test_gate: Option<Arc<PersistTestGate>>,
    #[cfg(test)]
    test_fail_next_persist: bool,
    #[cfg(test)]
    snapshot_count: u64,
}

/// 把启动器内部别名键映射回设置页条目 ID；自定义条目存在时去掉 `user:` 前缀。
fn internal_alias_to_settings_id(item_id: &str, custom_entry_ids: &[String]) -> String {
    if let Some(stripped) = item_id.strip_prefix("user:")
        && custom_entry_ids.iter().any(|id| id == stripped)
    {
        stripped.to_owned()
    } else {
        item_id.to_owned()
    }
}

/// 把设置页条目 ID 映射回启动器内部稳定 ID；自定义条目补 `user:` 前缀。
fn settings_alias_to_internal_id(item_id: &str, custom_entry_ids: &[String]) -> String {
    if custom_entry_ids.iter().any(|id| id == item_id) {
        format!("user:{item_id}")
    } else {
        item_id.to_owned()
    }
}

/// 把内部别名映射转为设置快照使用的排序绑定列表。
fn alias_bindings_from_internal(
    aliases: &BTreeMap<String, String>,
    custom_entry_ids: &[String],
) -> Vec<AliasBinding> {
    let mut bindings: Vec<AliasBinding> = aliases
        .iter()
        .map(|(item_id, alias)| AliasBinding {
            item_id: internal_alias_to_settings_id(item_id, custom_entry_ids),
            alias: alias.clone(),
        })
        .collect();
    bindings.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    bindings
}

impl AliasRuntimeState {
    /// 用当前自定义条目 ID 表刷新映射；不改动基线与待确认编辑内容。
    fn set_custom_entries(&mut self, entries: &[CustomEntry]) {
        self.custom_entry_ids = entries.iter().map(|entry| entry.id.clone()).collect();
    }

    /// 计算基线叠加全部待确认编辑后的当前本地别名映射。
    fn materialized(&self) -> BTreeMap<String, String> {
        let mut aliases = self.baseline.clone();
        for edit in &self.pending {
            match &edit.next {
                Some(alias) => {
                    aliases.insert(edit.item_id.clone(), alias.clone());
                }
                None => {
                    aliases.remove(&edit.item_id);
                }
            }
        }
        aliases
    }

    /// 生成写线程本轮持久化所需的当前别名、设置同步快照与待确认编辑 ID。
    fn persist_snapshot(&self) -> (BTreeMap<String, String>, Option<AliasSync>, Vec<u64>) {
        let materialized = self.materialized();
        if self.pending.is_empty() {
            return (materialized, None, Vec::new());
        }
        let observed_revision = self
            .pending
            .iter()
            .map(|edit| edit.observed_revision)
            .max()
            .unwrap_or(0);
        let sync = AliasSync {
            base: alias_bindings_from_internal(&self.baseline, &self.custom_entry_ids),
            desired: alias_bindings_from_internal(&materialized, &self.custom_entry_ids),
            observed_revision,
        };
        let edit_ids = self.pending.iter().map(|edit| edit.id).collect();
        (materialized, Some(sync), edit_ids)
    }

    /// 追加一条已校验的主窗口别名编辑并返回其单调确认 ID。
    fn push_edit(&mut self, item_id: String, next: Option<String>, observed_revision: u64) -> u64 {
        self.next_edit_id = self.next_edit_id.wrapping_add(1).max(1);
        let id = self.next_edit_id;
        self.pending.push(PendingAliasEdit {
            id,
            item_id,
            next,
            observed_revision,
        });
        id
    }

    /// 设置页权威别名应用前更新基线并丢弃已被新设置修订覆盖的旧主窗编辑。
    fn apply_settings_baseline(
        &mut self,
        baseline: BTreeMap<String, String>,
        changed_after: impl Fn(&str, u64) -> bool,
    ) -> BTreeMap<String, String> {
        self.baseline = baseline;
        self.pending.retain(|edit| {
            let settings_id = internal_alias_to_settings_id(&edit.item_id, &self.custom_entry_ids);
            !changed_after(&settings_id, edit.observed_revision)
        });
        // 设置页整组替换可能与旧主窗编辑产生重名；按顺序只保留仍能通过统一校验的编辑。
        let mut materialized = self.baseline.clone();
        let mut kept = Vec::with_capacity(self.pending.len());
        for edit in std::mem::take(&mut self.pending) {
            let mut probe = LauncherPersistedState {
                aliases: materialized.clone(),
                ..LauncherPersistedState::default()
            };
            match probe.set_alias_checked(&edit.item_id, edit.next.as_deref()) {
                Ok(_) => {
                    materialized = probe.aliases;
                    kept.push(edit);
                }
                Err(_) => {
                    // 冲突编辑不阻塞设置页基线；对应旧持久化快照由修订号/设置快照拦截。
                }
            }
        }
        self.pending = kept;
        materialized
    }

    /// 写入成功后按服务实际回读的 settings.v1 别名校准基线，并移除本轮 attempted 编辑。
    ///
    /// 服务端可能跳过旧冲突编辑仍返回 Ok；以真实回读为准才能保证内存/搜索与磁盘、重启一致。
    fn confirm_readback(&mut self, aliases: &[AliasBinding], attempted: &[u64]) {
        let custom_ids = self.custom_entry_ids.clone();
        self.baseline = aliases
            .iter()
            .map(|binding| {
                (
                    settings_alias_to_internal_id(&binding.item_id, &custom_ids),
                    binding.alias.clone(),
                )
            })
            .collect();
        self.pending.retain(|edit| !attempted.contains(&edit.id));
    }

    /// 持久化失败时仅移除最早失败的待确认编辑并返回其 ID；更新编辑留待重试。
    fn fail_oldest_attempted(&mut self, attempted: &[u64]) -> Option<u64> {
        let index = self
            .pending
            .iter()
            .position(|edit| attempted.contains(&edit.id))?;
        Some(self.pending.remove(index).id)
    }

    /// 撤回刚追加但尚未成功应用到本地状态/引擎的编辑，保持基线与待确认队列一致。
    fn remove_edit(&mut self, edit_id: u64) {
        self.pending.retain(|edit| edit.id != edit_id);
    }
}

/// 把较新的持久化命令合并到队首命令；按顺序处理权威别名失效与本地编辑链。
///
/// 设置页提交的权威别名状态必须清除更早的主窗口旧快照；连续本地别名编辑保留
/// 最早基准与最新期望供设置服务做三方合并，较新普通状态只推进终态与代次。
fn coalesce_persist_command(
    command: &mut PersistCommand,
    mut next: PersistCommand,
) -> Option<oneshot::Sender<Result<(), String>>> {
    command.state = next.state;
    if next.invalidate_alias_sync {
        command.alias_sync = None;
    }
    if let Some(next_sync) = next.alias_sync {
        command.alias_sync = Some(match command.alias_sync.take() {
            Some(previous) => AliasSync {
                base: previous.base,
                desired: next_sync.desired,
                observed_revision: previous.observed_revision.max(next_sync.observed_revision),
            },
            None => next_sync,
        });
    }
    command.invalidate_alias_sync = false;
    command.history_generation = command.history_generation.max(next.history_generation);
    next.ack.take()
}

/// 桌面平台会话的最小外壳接口；抽出来让后端可在没有 GPUI/Win32 的测试里驱动。
pub(super) trait HostShell {
    fn show(&mut self) -> Result<(), String>;
    fn hide(&mut self) -> Result<(), String>;
    fn hide_for_launch(&mut self) -> Result<(), String>;
    fn request_quit(&mut self);
    fn status(&self) -> SessionStatus;
    fn rebind(&mut self, shortcut: &str) -> Result<SessionStatus, String>;

    /// 平台实现独立条目快捷键注册；缺省仅允许空集合，避免把不支持伪装成功。
    fn set_item_shortcuts(&mut self, bindings: &[(String, String)]) -> Result<(), String> {
        if bindings.is_empty() {
            Ok(())
        } else {
            Err("当前平台尚未接入独立快捷键注册".to_owned())
        }
    }

    /// 取出由独立快捷键触发的条目 ID；缺省平台没有触发事件。
    fn take_item_triggers(&mut self) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(windows)]
impl HostShell for runba_platform::windows::PlatformRuntime {
    /// 平台层负责屏幕放置与焦点捕获，后端只表达“显示窗口”的意图。
    fn show(&mut self) -> Result<(), String> {
        runba_platform::windows::PlatformRuntime::show(self).map(|_| ())
    }

    /// 普通隐藏会恢复先前前台窗口；错误卡/快捷键路径沿用平台语义。
    fn hide(&mut self) -> Result<(), String> {
        runba_platform::windows::PlatformRuntime::hide(self).map(|_| ())
    }

    /// 应用启动成功必须保留目标应用焦点，不能恢复旧的启动器前窗口。
    fn hide_for_launch(&mut self) -> Result<(), String> {
        runba_platform::windows::PlatformRuntime::hide_for_launch(self).map(|_| ())
    }

    /// 把视图退出请求转交给平台会话，由主循环统一执行 shutdown。
    fn request_quit(&mut self) {
        runba_platform::windows::PlatformRuntime::request_quit(self);
    }

    /// 读取真实平台状态用于热键冲突/托盘提示；不依赖界面回调里的临时字段。
    fn status(&self) -> SessionStatus {
        runba_platform::windows::PlatformRuntime::status(self)
    }

    /// 冲突改键复用平台事务式 rebind，失败时旧快捷键保持不变。
    fn rebind(&mut self, shortcut: &str) -> Result<SessionStatus, String> {
        runba_platform::windows::PlatformRuntime::rebind_shortcut(self, shortcut)
    }

    /// 复用 P05 Windows 运行时的独立热键表，与全局唤起键共用同一隐藏窗口消息循环。
    fn set_item_shortcuts(&mut self, bindings: &[(String, String)]) -> Result<(), String> {
        runba_platform::windows::PlatformRuntime::set_item_shortcuts(self, bindings)
    }

    /// 取出 WM_HOTKEY 翻译出的条目 ID，交由启动器后端执行真实条目。
    fn take_item_triggers(&mut self) -> Vec<String> {
        runba_platform::windows::PlatformRuntime::take_item_triggers(self)
    }
}

/// 主线程后台消息队列：除消息外携带可选唤醒回调，后台完成时立即唤醒桌面主循环。
///
/// 调用方仍只在主线程 drain；回调在释放消息锁后执行，避免唤醒路径再次进入
/// 队列而产生锁顺序问题。
struct LauncherQueue {
    messages: Mutex<VecDeque<UiMessage>>,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl LauncherQueue {
    /// 构造空队列；唤醒回调由桌面组合根在启动后安装。
    fn new() -> Self {
        Self {
            messages: Mutex::new(VecDeque::new()),
            wake: Mutex::new(None),
        }
    }

    /// 安装唤醒回调，后续任意后台消息都会立即通知主循环。
    fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(wake);
    }

    /// 通知主循环处理新消息；回调只在锁外调用。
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
}

/// 主线程排空的后台队列；用短临界区避免回调线程阻塞，tick 取出全部消息。
type MessageQueue = Arc<LauncherQueue>;

/// 向后台消息队列追加一条完成通知；锁中毒时仍保留消息，避免静默丢结果。
fn send_message(queue: &MessageQueue, message: UiMessage) {
    queue
        .messages
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push_back(message);
    queue.notify_wake();
}

/// 取出队列中的全部后台消息；主线程处理期间不持有队列锁，防止后台任务被卡住。
fn drain_messages(queue: &MessageQueue) -> Vec<UiMessage> {
    let mut guard = queue
        .messages
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.drain(..).collect()
}

/// 判断 P07 应用条目是否被 P21 忽略规则命中；标题/路径/稳定 ID 任一匹配即隐藏。
///
/// 规则支持 `*`/`?` 通配与大小写不敏感子串；仅作用于应用条目，不误伤插件命令、
/// 自定义条目或启动器内部错误卡。
fn entry_ignored(entry: &runba_app_index::AppEntry, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let title = entry.title().to_lowercase();
    let id = entry.id().as_str().to_lowercase();
    let path = entry
        .target_path()
        .map(|path| path.to_string_lossy().to_lowercase());
    patterns.iter().any(|pattern| {
        let pattern = pattern.trim().to_lowercase();
        if pattern.is_empty() {
            return false;
        }
        let matches = |value: &str| {
            if pattern.contains('*') || pattern.contains('?') {
                wildcard_match(&pattern, value)
            } else {
                value.contains(&pattern)
            }
        };
        matches(&title) || matches(&id) || path.as_deref().is_some_and(&matches)
    })
}

/// 简单通配匹配（`*` 任意序列、`?` 单字符）；用于设置页忽略规则，不引入正则依赖。
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(star_pos) = star {
            pi = star_pos + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// 自定义条目对应内置图标名；使用已注册图标避免空白格。
fn custom_icon_name(action: &CustomAction) -> &'static str {
    match action {
        CustomAction::Command { .. } => "terminal",
        CustomAction::WebSearch { .. } => "url",
        CustomAction::Folder { .. } => "folder",
        CustomAction::TextTemplate { .. } => "notes",
    }
}

/// 自定义条目副标题：说明真实动作类型与触发词，便于设置/搜索核对。
fn custom_subtitle(entry: &CustomEntry) -> String {
    let kind = match entry.action {
        CustomAction::Command { .. } => "命令",
        CustomAction::WebSearch { .. } => "网址搜索",
        CustomAction::Folder { .. } => "目录",
        CustomAction::TextTemplate { .. } => "文本模板",
    };
    format!("自定义{kind} · 触发词 {}", entry.keyword)
}

/// 构造自定义条目的 P08 搜索项；占位动作仅满足契约，真实执行由后端按 user ID 路由。
fn custom_search_item(entry: &CustomEntry) -> CommandItem {
    let action = Action {
        kind: ActionKind::CopyText,
        app_id: None,
        arguments: None,
        command_id: None,
        path: None,
        plugin_id: None,
        sensitive: None,
        text: Some("runba".to_owned()),
        url: None,
    };
    let icon_name = custom_icon_name(&entry.action);
    let icon = Icon {
        kind: IconKind::Builtin,
        app_id: None,
        handle: None,
        name: Some(IconName(icon_name.to_owned())),
    };
    CommandItem::new(
        ItemId(format!("user:{}", entry.id)),
        entry.name.clone(),
        ResultSource::User,
        action,
    )
    .with_keywords([entry.keyword.clone()])
    .with_subtitle(custom_subtitle(entry))
    .with_icon(icon)
}

/// 构造自定义条目的启动器目录/上下文展示项；图标与搜索保持一致。
fn custom_launcher_item(entry: &CustomEntry) -> LauncherItem {
    LauncherItem {
        id: format!("user:{}", entry.id),
        title: entry.name.clone(),
        subtitle: Some(custom_subtitle(entry)),
        icon: IconSpec::Named(custom_icon_name(&entry.action).to_owned()),
        kind: ItemKind::Custom,
        source: ItemSource::User,
        target: None,
        accepts: Vec::new(),
        highlights: Vec::new(),
    }
}

/// 提取自定义条目参数：查询首词等于触发词时返回其余文本，否则保留整段查询。
fn custom_query_argument(query: &str, keyword: &str) -> String {
    let trimmed = query.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or_default();
    if first.eq_ignore_ascii_case(keyword) {
        parts.next().unwrap_or_default().trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 在后台执行一条自定义动作；只调用注入的系统端口，隔离模式不触达真实系统能力。
fn execute_custom_action(
    entry: &CustomEntry,
    argument: &str,
    system: &dyn DesktopSystemPort,
) -> Result<(), String> {
    match &entry.action {
        CustomAction::Command { program, args } => {
            let expanded = expand_command_args(args, argument);
            system.run_command(program, &expanded)
        }
        CustomAction::WebSearch { url_template } => {
            let url = web_search_url(url_template, argument);
            system.open_url(&url)
        }
        CustomAction::Folder { path } => system.open_folder(path),
        CustomAction::TextTemplate { content } => {
            let text = expand_text_template(content, argument);
            system.write_clipboard(&text)
        }
    }
}

/// 从拖入/粘贴上下文中找出本地 `.runba` 包路径；只读扩展名，不读取内容。
fn plugin_package_from_context(context: &LauncherContext) -> Option<std::path::PathBuf> {
    context
        .origin_paths
        .iter()
        .map(std::path::PathBuf::from)
        .find(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("runba"))
        })
}

/// 存储错误投影成单行可恢复文本；包含稳定类别与恢复说明，不包含设置值或用户输入。
fn storage_error_text(error: &StorageError) -> String {
    format!(
        "{}（{}）；{}",
        error.message(),
        error.kind().as_str(),
        error.recovery().instruction()
    )
}

/// 把带基准的启动器别名同步合并进设置快照 `app/settings.v1` 并回读验证。
///
/// 仅用于无共享设置服务的隔离回退路径；合并规则与生产服务一致，只应用仍等于
/// 基准的字段，保留设置页其他分组与并发新别名；损坏设置拒绝覆盖。
async fn sync_settings_aliases(
    storage: &StorageService,
    sync: &AliasSync,
) -> Result<Vec<AliasBinding>, String> {
    let raw = storage
        .settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY)
        .await
        .map_err(|error| storage_error_text(&error))?;
    let mut settings: SettingsState = match raw {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| format!("设置快照无法解析，别名未写入（内容已隐藏）：{error}"))?,
        None => SettingsState::default(),
    };
    apply_alias_sync_to_settings(&mut settings, sync);
    validate_state(&settings)
        .map_err(|error| format!("别名与设置校验失败：{}", error.message()))?;
    let value =
        serde_json::to_value(&settings).map_err(|error| format!("设置快照序列化失败：{error}"))?;
    storage
        .settings_set(SETTINGS_NAMESPACE, SETTINGS_KEY, value)
        .await
        .map_err(|error| storage_error_text(&error))?;
    let stored = storage
        .settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY)
        .await
        .map_err(|error| storage_error_text(&error))?
        .ok_or_else(|| "设置别名写入后未读回设置快照".to_owned())?;
    let readback: SettingsState =
        serde_json::from_value(stored).map_err(|error| format!("设置别名回读解析失败：{error}"))?;
    if readback.custom.aliases != settings.custom.aliases {
        return Err("设置别名回读与期望不一致".to_owned());
    }
    Ok(readback.custom.aliases)
}

/// 按 v1 规则清理临时入口、插件和自定义动作历史正文；不处理未来版本，避免丢失未知字段。
/// 迁移在插件与设置服务初始化前执行，损坏状态仍交给既有恢复流程。
async fn purge_ephemeral_persisted_state(storage: &StorageService) -> Result<(), StorageError> {
    if let Some(value) = storage
        .settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY)
        .await?
        && !is_future_launcher_state(&value)
        && let Ok(parsed) = serde_json::from_value::<LauncherPersistedState>(value)
    {
        let cleaned = parsed.clone().sanitized();
        if cleaned != parsed
            && let Ok(value) = serde_json::to_value(&cleaned)
        {
            storage
                .settings_set(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY, value)
                .await?;
        }
    }
    if let Some(value) = storage
        .settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY)
        .await?
        && let Ok(mut settings) = serde_json::from_value::<SettingsState>(value)
    {
        let before_aliases = settings.custom.aliases.len();
        let before_shortcuts = settings.shortcut.item_shortcuts.len();
        settings
            .custom
            .aliases
            .retain(|binding| !is_ephemeral_match_action_id(&binding.item_id));
        settings
            .shortcut
            .item_shortcuts
            .retain(|shortcut| !is_ephemeral_match_action_id(&shortcut.item_id));
        if (settings.custom.aliases.len() != before_aliases
            || settings.shortcut.item_shortcuts.len() != before_shortcuts)
            && let Ok(value) = serde_json::to_value(&settings)
        {
            storage
                .settings_set(SETTINGS_NAMESPACE, SETTINGS_KEY, value)
                .await?;
        }
    }
    Ok(())
}

/// 未知新版本必须保持原样；反序列化会忽略未来字段，不能把它当 v1 清理或写回。
fn is_future_launcher_state(value: &serde_json::Value) -> bool {
    value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|version| version > u64::from(PERSISTED_STATE_VERSION))
}

/// 在共享 Tokio 执行器上打开 P06 存储、读取持久化状态并打开 P07 真实索引。
///
/// 全部阻塞 I/O 使用 `spawn_blocking`；未知未来版本在迁移和服务初始化前拒绝，
/// 原始数据保持不变并通过错误卡引导升级，避免旧版后续写入覆盖新字段。
async fn initialize_services(
    handle: Handle,
    paths: StoragePaths,
    index_config: IndexConfig,
    integration: Arc<dyn PluginIntegration>,
) -> Result<InitReadyPayload, (&'static str, String)> {
    let storage = StorageService::open(
        handle.clone(),
        paths.clone(),
        SqliteConfig::default(),
        LogConfig::default(),
    )
    .await
    .map_err(|error| ("storage", storage_error_text(&error)))?;
    let raw_state = storage
        .settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY)
        .await
        .map_err(|error| ("storage", storage_error_text(&error)))?;
    if raw_state.as_ref().is_some_and(is_future_launcher_state) {
        return Err((
            "storage",
            "启动器数据由更新版本创建，请使用更新版本打开；原数据未修改".to_owned(),
        ));
    }
    purge_ephemeral_persisted_state(&storage)
        .await
        .map_err(|error| ("storage", storage_error_text(&error)))?;
    let mut parse_warning = false;
    let state = match storage
        .settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY)
        .await
    {
        Ok(Some(value)) => match serde_json::from_value::<LauncherPersistedState>(value) {
            Ok(state) => state.sanitized(),
            Err(_) => {
                parse_warning = true;
                let _ = storage
                    .log(
                        DiagnosticLevel::Warn,
                        "launcher",
                        "state-parse-failed",
                        vec![DiagnosticField::redacted("launcher_state")],
                    )
                    .await;
                LauncherPersistedState::default()
            }
        },
        Ok(None) => LauncherPersistedState::default(),
        Err(error) => return Err(("storage", storage_error_text(&error))),
    };
    let index_paths = paths.clone();
    let open_config = index_config.clone();
    let index_result = handle
        .spawn_blocking(move || {
            let (index, report) = AppIndex::open(index_paths, open_config)?;
            // 打开旧快照时同时清理不再被引用的旧版/失效图标缓存，避免无条目变化时永久残留。
            let _ = index.prune_icon_cache();
            Ok::<_, IndexError>((index, report))
        })
        .await
        .map_err(|error| ("index", format!("应用索引后台任务异常终止：{error}")))?;
    let (index, report) = index_result.map_err(|error| {
        (
            "index",
            format!("{}（{}）", error.message(), error.kind().as_str()),
        )
    })?;
    let plugin_handle = handle.clone();
    let plugin_storage = storage.clone();
    let plugin_paths = paths.clone();
    let plugin_integration = Arc::clone(&integration);
    handle
        .spawn_blocking(move || {
            plugin_integration.initialize_services(plugin_handle, plugin_storage, plugin_paths)
        })
        .await
        .map_err(|error| ("plugins", format!("插件宿主后台任务异常终止：{error}")))?
        .map_err(|reason| ("plugins", reason))?;
    let mut engine = SearchEngine::new();
    engine.sync_app_index(&index);
    state.apply_to_engine(&mut engine);
    Ok(InitReadyPayload {
        storage,
        index: Arc::new(Mutex::new(index)),
        engine,
        state,
        report,
        parse_warning,
    })
}

/// 启动器宿主后端；持有权威持久状态、查询会话、懒图标状态与后台任务句柄。
pub(super) struct LauncherBackend {
    handle: Handle,
    storage_paths: StoragePaths,
    index_config: IndexConfig,
    refresh_interval: Duration,
    show_when_ready: bool,
    integration: Arc<dyn PluginIntegration>,
    queue: MessageQueue,
    state: LauncherPersistedState,
    storage: Option<StorageService>,
    index: Option<Arc<Mutex<AppIndex>>>,
    engine: Option<Arc<RwLock<SearchEngine>>>,
    catalog: HashMap<String, LauncherItem>,
    loaded_icons: HashMap<String, IconSpec>,
    /// 在途图标请求代次；值变化/移除使旧后台结果失效，成功或失败后移除。
    icon_requested: HashMap<String, u64>,
    /// 暂时加载失败、等待下一次搜索/刷新重试的条目；不阻塞当前兜底显示。
    icon_failed: HashSet<String>,
    next_icon_generation: u64,
    context_matches: Vec<LauncherItem>,
    current_context: Option<LauncherContext>,
    plugin_commands: HashMap<String, PluginCommand>,
    /// 活动插件命令的稳定顺序（来自集成层清单顺序），用于查询匹配动作的确定性排序。
    plugin_command_order: Vec<String>,
    custom_entries: Vec<CustomEntry>,
    custom_items: HashMap<String, CustomEntry>,
    ignore_patterns: Vec<String>,
    catalog_version: u64,
    persist_task: Option<tokio::task::JoinHandle<()>>,
    query_session: QuerySession,
    current_query: String,
    current_search: Option<SearchOutcome>,
    view_updates: VecDeque<ViewUpdate>,
    ready: bool,
    initializing: bool,
    startup_error_shown: bool,
    index_report: Option<OpenReport>,
    refresh_task: Option<tokio::task::JoinHandle<()>>,
    stop_refresh: Arc<AtomicBool>,
    /// 后端上次观察到的窗口可见性；隐藏时暂停周期索引扫描，显示时立即刷新一次，
    /// 避免常驻隐藏态按 15 秒轮询磁盘与唤醒后台线程。
    refresh_visible: Arc<AtomicBool>,
    refresh_wake: Arc<tokio::sync::Notify>,
    refresh_gate: Arc<tokio::sync::Mutex<()>>,
    refresh_sequence: Arc<std::sync::atomic::AtomicU64>,
    applied_refresh_sequence: u64,
    /// 搜索目录异步重载代号；新请求、退出与恢复均递增使旧任务/旧消息失效。
    index_reload_generation: Arc<AtomicU64>,
    /// 当前等待主线程应答的索引重载回复发送端；取消时直接丢弃以立即唤醒设置 worker。
    active_index_reply: Arc<Mutex<Option<(u64, IndexReplySender)>>>,
    /// 在途索引重载的最新候选搜索配置；同目录过滤保存只更新它而不取消加载。
    pending_index_reload: Option<(u64, SearchSettings)>,
    /// 当前窗口已应用的历史清除代次；用于宿主持久化拒绝旧历史快照。
    history_clear_generation: u64,
    /// 主线程与写线程共享的别名基线/待确认编辑协调器。
    alias_runtime: Arc<Mutex<AliasRuntimeState>>,
    instant_generation: u64,
    pending_instant: Option<(u64, String, InstantResult)>,
    history_enabled: bool,
    persist_tx: Option<tokio::sync::mpsc::UnboundedSender<PersistCommand>>,
    last_persist_error: Option<String>,
    launch_inflight: bool,
    quit_requested: bool,
    hotkey_error_active: bool,
    last_hotkey_key: Option<String>,
    current_error_item: Option<String>,
}

impl LauncherBackend {
    /// 创建后端并立即在共享执行器上启动异步初始化；窗口可先隐藏等待就绪。
    pub(super) fn new(
        handle: Handle,
        storage_paths: StoragePaths,
        index_config: IndexConfig,
        refresh_interval: Duration,
        show_when_ready: bool,
        integration: Arc<dyn PluginIntegration>,
    ) -> Self {
        let queue: MessageQueue = Arc::new(LauncherQueue::new());
        let mut backend = Self {
            custom_entries: Vec::new(),
            custom_items: HashMap::new(),
            ignore_patterns: Vec::new(),
            catalog_version: 0,
            persist_task: None,
            handle,
            storage_paths,
            index_config,
            refresh_interval,
            refresh_visible: Arc::new(AtomicBool::new(false)),
            refresh_wake: Arc::new(tokio::sync::Notify::new()),
            show_when_ready,
            integration,
            queue,
            state: LauncherPersistedState::default(),
            storage: None,
            index: None,
            engine: None,
            catalog: HashMap::new(),
            loaded_icons: HashMap::new(),
            icon_requested: HashMap::new(),
            icon_failed: HashSet::new(),
            next_icon_generation: 0,
            context_matches: Vec::new(),
            current_context: None,
            plugin_commands: HashMap::new(),
            plugin_command_order: Vec::new(),
            query_session: QuerySession::new(),
            current_query: String::new(),
            current_search: None,
            view_updates: VecDeque::new(),
            ready: false,
            initializing: false,
            startup_error_shown: false,
            index_report: None,
            refresh_task: None,
            stop_refresh: Arc::new(AtomicBool::new(false)),
            refresh_gate: Arc::new(tokio::sync::Mutex::new(())),
            refresh_sequence: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            applied_refresh_sequence: 0,
            index_reload_generation: Arc::new(AtomicU64::new(0)),
            active_index_reply: Arc::new(Mutex::new(None)),
            pending_index_reload: None,
            history_clear_generation: 0,
            alias_runtime: Arc::new(Mutex::new(AliasRuntimeState::default())),
            instant_generation: 0,
            pending_instant: None,
            history_enabled: true,
            persist_tx: None,
            last_persist_error: None,
            launch_inflight: false,
            quit_requested: false,
            hotkey_error_active: false,
            last_hotkey_key: None,
            current_error_item: None,
        };
        backend.spawn_initialize();
        backend
    }

    /// 在共享执行器上打开存储与索引；同一时刻只允许一次初始化，避免重试竞态。
    fn spawn_initialize(&mut self) {
        if self.initializing || self.ready {
            return;
        }
        self.initializing = true;
        let handle = self.handle.clone();
        let task_handle = handle.clone();
        let paths = self.storage_paths.clone();
        let config = self.index_config.clone();
        let queue = self.queue.clone();
        let integration = Arc::clone(&self.integration);
        handle.spawn(async move {
            let result = initialize_services(task_handle, paths, config, integration).await;
            match result {
                Ok(payload) => send_message(&queue, UiMessage::InitReady(Box::new(payload))),
                Err((component, reason)) => {
                    send_message(&queue, UiMessage::InitFailed { component, reason })
                }
            }
        });
    }

    /// 取出后台完成消息；仅在桌面主线程调用。
    pub(super) fn take_messages(&mut self) -> Vec<UiMessage> {
        drain_messages(&self.queue)
    }

    /// 取出待应用的视图更新；GPUI 会话据此调用 `set_data` / `set_search_outcome` 等 API。
    pub(super) fn take_view_updates(&mut self) -> Vec<ViewUpdate> {
        self.view_updates.drain(..).collect()
    }

    /// 当前是否已完成存储/索引初始化。
    pub(super) fn ready(&self) -> bool {
        self.ready
    }

    /// 读取当前权威持久状态，供验收与后续设置界面核对。
    pub(super) fn state(&self) -> &LauncherPersistedState {
        &self.state
    }

    /// 当前已被会话接受并展示的搜索结果。
    pub(super) fn current_search(&self) -> Option<&SearchOutcome> {
        self.current_search.as_ref()
    }

    /// 应用条目目录（真实索引 + 宿主字段覆盖），供验收确认目标/图标来源。
    pub(super) fn catalog(&self) -> &HashMap<String, LauncherItem> {
        &self.catalog
    }

    /// 最近一次持久化失败原因；成功写入不清空旧记录，便于诊断。
    pub(super) fn last_persist_error(&self) -> Option<&str> {
        self.last_persist_error.as_deref()
    }

    /// 索引首次打开报告，供诊断确认冷启动恢复或重建。
    pub(super) fn index_report(&self) -> Option<&OpenReport> {
        self.index_report.as_ref()
    }

    /// 主线程已按序应用的最近一次刷新序号；测试据此等待真实界面状态落地，
    /// 而不是观察后台已修改但尚未回传的共享索引中间态。
    #[cfg(test)]
    pub(super) fn applied_refresh_sequence(&self) -> u64 {
        self.applied_refresh_sequence
    }

    /// 安装后台消息唤醒回调，使搜索/图标/初始化完成能立即驱动主循环 tick。
    pub(super) fn set_wake_notifier(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.queue.set_wake(wake);
    }

    /// 后端是否收到退出意图。
    pub(super) fn quit_requested(&self) -> bool {
        self.quit_requested
    }

    /// 当前错误卡对应的条目/宿主主题 ID；清除错误卡时同步清空，供真实窗口验收等待。
    pub(super) fn current_error_item(&self) -> Option<&str> {
        self.current_error_item.as_deref()
    }

    /// 队列中追加一条视图更新；清除错误卡时同步维护当前错误标识。
    fn push_update(&mut self, update: ViewUpdate) {
        if matches!(update, ViewUpdate::ClearError) {
            self.current_error_item = None;
        }
        self.view_updates.push_back(update);
    }

    /// 运行时层宿主错误（插件中心/设置窗口启动失败等）进入统一错误卡。
    pub(super) fn report_host_error(
        &mut self,
        item_id: &str,
        title: &str,
        reason: impl Into<String>,
    ) {
        self.emit_error(item_id, Some(title), reason.into());
    }

    /// 推送可恢复错误卡；标题为空时由视图按条目 ID 回退。
    fn emit_error(&mut self, item_id: &str, title: Option<&str>, reason: String) {
        self.current_error_item = Some(item_id.to_owned());
        self.push_update(ViewUpdate::Error {
            item_id: item_id.to_owned(),
            title: title.map(str::to_owned),
            reason,
        });
    }

    /// 在共享执行器上写一条脱敏诊断事件；失败只忽略日志，不影响主流程。
    fn spawn_diagnostic(
        &self,
        level: DiagnosticLevel,
        event: &'static str,
        fields: Vec<DiagnosticField>,
    ) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        self.handle.spawn(async move {
            let _ = storage.log(level, "launcher", event, fields).await;
        });
    }

    /// 把当前权威状态投递给串行持久化任务；未初始化完成前不落盘。
    fn persist_state(&mut self) {
        let Some(sender) = &self.persist_tx else {
            return;
        };
        let _ = sender.send(PersistCommand {
            state: self.state.clone(),
            alias_sync: None,
            invalidate_alias_sync: false,
            history_generation: self.history_clear_generation,
            ack: None,
        });
    }

    /// 在共享执行器上启动串行写任务，合并连续变更并支持退出前带 ack 的 flush。
    fn spawn_persist_writer(&mut self) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        // 真实桌面组合根提供共享 SettingsService：启动器状态与 settings.v1 别名写入
        // 统一进入设置事务锁，避免与设置窗口并发读改写互相覆盖；纯后端隔离测试无
        // 插件服务时退回直接存储写入。
        let settings_service = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.settings_service());
        let alias_runtime = Arc::clone(&self.alias_runtime);
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<PersistCommand>();
        let queue = self.queue.clone();
        let task = self.handle.spawn(async move {
            while let Some(mut command) = receiver.recv().await {
                let mut acks: Vec<oneshot::Sender<Result<(), String>>> = Vec::new();
                if let Some(ack) = command.ack.take() {
                    acks.push(ack);
                }
                while let Ok(next) = receiver.try_recv() {
                    if let Some(ack) = coalesce_persist_command(&mut command, next) {
                        acks.push(ack);
                    }
                }
                #[cfg(test)]
                {
                    let gate = alias_runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .test_gate
                        .clone();
                    if let Some(gate) = gate {
                        gate.enter();
                    }
                }
                // 写前按共享协调器最新基线+待确认编辑重算别名与同步快照，
                // 防止命令入队后设置页基线变化、或失败后旧命令把无效别名重新写回。
                let (materialized_aliases, alias_sync, attempted_edits) = {
                    let runtime = alias_runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    runtime.persist_snapshot()
                };
                #[cfg(test)]
                {
                    let mut runtime = alias_runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    runtime.snapshot_count = runtime.snapshot_count.wrapping_add(1);
                }
                command.state.aliases = materialized_aliases;
                let serialized = serde_json::to_value(&command.state)
                    .map_err(|error| format!("状态序列化失败：{error}"));
                #[cfg(test)]
                let injected_failure = {
                    let mut runtime = alias_runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if runtime.test_fail_next_persist {
                        runtime.test_fail_next_persist = false;
                        true
                    } else {
                        false
                    }
                };
                #[cfg(not(test))]
                let injected_failure = false;
                let write_result: Result<Option<Vec<AliasBinding>>, String> = if injected_failure {
                    Err("验收注入：别名持久化失败".to_owned())
                } else {
                    match serialized {
                        Err(error) => Err(error),
                        Ok(value) => {
                            if let Some(service) = settings_service.clone() {
                                let generation = command.history_generation;
                                match tokio::task::spawn_blocking(move || {
                                    service.persist_launcher_state_with_alias_sync_confirmed(
                                        value, alias_sync, generation,
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(confirmed)) => Ok(confirmed),
                                    Ok(Err(error)) => Err(format!(
                                        "{}（{}）",
                                        error.message(),
                                        error.kind().as_str()
                                    )),
                                    Err(join) => Err(format!("启动器持久化任务异常终止：{join}")),
                                }
                            } else {
                                async {
                                    let confirmed = if let Some(alias_sync) = &alias_sync {
                                        Some(sync_settings_aliases(&storage, alias_sync).await?)
                                    } else {
                                        None
                                    };
                                    storage
                                        .settings_set(
                                            LAUNCHER_SETTINGS_NAMESPACE,
                                            LAUNCHER_STATE_KEY,
                                            value,
                                        )
                                        .await
                                        .map_err(|error| {
                                            format!(
                                                "{}（{}）",
                                                error.message(),
                                                error.kind().as_str()
                                            )
                                        })?;
                                    Ok(confirmed)
                                }
                                .await
                            }
                        }
                    }
                };
                // 成功后必须按 settings.v1 实际回读别名校准运行时基线；失败只移除
                // 最早失败编辑，保留后续编辑供主线程回退后重试。
                let mut persisted_error: Option<String> = None;
                let alias_result = if attempted_edits.is_empty() {
                    if let Err(error) = write_result {
                        persisted_error = Some(error);
                    }
                    None
                } else {
                    match write_result {
                        Ok(Some(confirmed)) => {
                            let mut runtime = alias_runtime
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            runtime.confirm_readback(&confirmed, &attempted_edits);
                            Some(Ok(()))
                        }
                        Ok(None) => {
                            let error = "别名持久化未返回确认值".to_owned();
                            persisted_error = Some(error.clone());
                            let mut runtime = alias_runtime
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            runtime
                                .fail_oldest_attempted(&attempted_edits)
                                .map(|_| Err(error))
                        }
                        Err(error) => {
                            persisted_error = Some(error.clone());
                            let mut runtime = alias_runtime
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            runtime
                                .fail_oldest_attempted(&attempted_edits)
                                .map(|_| Err(error))
                        }
                    }
                };
                let result = match &persisted_error {
                    Some(error) => {
                        send_message(
                            &queue,
                            UiMessage::PersistFinished {
                                result: Err(error.clone()),
                            },
                        );
                        Err(error.clone())
                    }
                    None => Ok(()),
                };
                if let Some(alias_result) = alias_result {
                    send_message(
                        &queue,
                        UiMessage::AliasPersistFinished {
                            result: alias_result,
                        },
                    );
                }
                for ack in acks {
                    let _ = ack.send(result.clone());
                }
            }
        });
        self.persist_task = Some(task);
        self.persist_tx = Some(sender);
    }

    /// 退出前把最新状态写入 P06 并等待真实完成；只允许在 GPUI 主线程（非 Tokio worker）调用。
    pub(super) fn flush_persistence(&mut self) {
        let Some(sender) = self.persist_tx.take() else {
            return;
        };
        let (ack_sender, ack_receiver) = oneshot::channel();
        let state = self.state.clone();
        if sender
            .send(PersistCommand {
                state,
                alias_sync: None,
                invalidate_alias_sync: false,
                history_generation: self.history_clear_generation,
                ack: Some(ack_sender),
            })
            .is_ok()
        {
            let handle = self.handle.clone();
            match handle.block_on(ack_receiver) {
                Ok(Ok(())) => {}
                Ok(Err(error)) => self.last_persist_error = Some(error),
                Err(_) => {
                    self.last_persist_error = Some("持久化任务在确认前退出".to_owned());
                }
            }
        }
        // 必须先释放 sender，写任务才能收到通道关闭并退出；否则等待任务会与仍存活的
        // 发送句柄互相等待。任务退出后其 StorageService 克隆也释放，供数据库恢复重命名。
        drop(sender);
        if let Some(task) = self.persist_task.take() {
            let _ = self.handle.block_on(task);
        }
    }

    /// 取消进行中的查询与索引周期刷新，业务停止前不再派发新的后台工作。
    pub(super) fn cancel_work(&mut self) {
        self.query_session.cancel_current();
        self.stop_refresh.store(true, Ordering::SeqCst);
        if let Some(task) = self.refresh_task.take() {
            task.abort();
        }
        self.invalidate_index_reloads();
        self.integration.cancel_instant();
        self.launch_inflight = false;
    }

    /// 递增索引重载代号并丢弃等待回复的发送端；代号与槽位在同一把锁内更新，
    /// 避免后台任务在取消与投递消息之间留下仍存活的回复通道使退出等到端口超时。
    fn invalidate_index_reloads(&mut self) {
        self.pending_index_reload = None;
        let pending_reply = {
            let mut slot = self
                .active_index_reply
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.index_reload_generation.fetch_add(1, Ordering::SeqCst);
            slot.take()
        };
        drop(pending_reply);
    }

    /// 取回指定代次在途重载的最新搜索配置；调用方据此应用最新过滤规则。
    pub(super) fn take_pending_index_reload(&mut self, generation: u64) -> Option<SearchSettings> {
        if self
            .pending_index_reload
            .as_ref()
            .is_some_and(|(queued, _)| *queued == generation)
        {
            return self.pending_index_reload.take().map(|(_, search)| search);
        }
        None
    }

    /// 判断索引重载消息是否仍属于当前代次；恢复、退出或新重载后的旧结果必须丢弃。
    pub(super) fn index_reload_is_current(&self, generation: u64) -> bool {
        self.index_reload_generation.load(Ordering::SeqCst) == generation
    }

    /// 取回当前代次的设置回复发送端；已取消/替换时返回 None，调用方不得应用旧索引。
    pub(super) fn take_index_reply(&self, generation: u64) -> Option<IndexReplySender> {
        let mut slot = self
            .active_index_reply
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.index_reload_is_current(generation) {
            return None;
        }
        match slot.as_ref() {
            Some((queued_generation, _)) if *queued_generation == generation => {
                slot.take().map(|(_, sender)| sender)
            }
            _ => None,
        }
    }

    /// 完整数据库恢复前释放本后端持有的 SQLite/索引/消息状态。
    ///
    /// 调用方必须先完成 `flush_persistence` 并关闭插件引擎/设置服务；这里只释放
    /// 启动器和索引连接，重置状态等待恢复后的数据库重新初始化，绝不写入旧状态。
    pub(super) fn release_for_restore(&mut self) {
        self.cancel_work();
        self.query_session = QuerySession::new();
        self.current_query.clear();
        self.current_search = None;
        self.pending_instant = None;
        self.instant_generation = self.instant_generation.wrapping_add(1);
        let _ = self.take_messages();
        self.view_updates.clear();
        self.ready = false;
        self.initializing = false;
        self.startup_error_shown = false;
        self.storage = None;
        self.index = None;
        self.engine = None;
        self.catalog.clear();
        self.loaded_icons.clear();
        self.icon_requested.clear();
        self.icon_failed.clear();
        self.context_matches.clear();
        self.current_context = None;
        self.plugin_commands.clear();
        self.plugin_command_order.clear();
        self.custom_entries.clear();
        self.custom_items.clear();
        self.ignore_patterns.clear();
        self.catalog_version = 0;
        self.state = LauncherPersistedState::default();
        *self
            .alias_runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = AliasRuntimeState::default();
        self.index_report = None;
        self.applied_refresh_sequence = 0;
        self.history_clear_generation = 0;
        self.history_enabled = true;
        self.launch_inflight = false;
        self.last_persist_error = None;
        self.current_error_item = None;
    }

    /// 数据库恢复完成后重新打开 P06/P07/插件组合，由主线程重新载入恢复后的设置。
    pub(super) fn reset_after_restore(&mut self) {
        self.startup_error_shown = false;
        self.spawn_initialize();
    }

    /// 由当前 P07 索引重建应用目录（应用忽略规则），同时保留插件/自定义非 app 条目。
    fn rebuild_catalog(&mut self) {
        let Some(index) = self.index.clone() else {
            return;
        };
        let mut preserved: Vec<(String, LauncherItem)> = self
            .catalog
            .iter()
            .filter(|(id, _)| !id.starts_with("app:"))
            .map(|(id, item)| (id.clone(), item.clone()))
            .collect();
        preserved.sort_by(|a, b| a.0.cmp(&b.0));
        let guard = index
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let allowed: HashSet<String> = guard
            .entries()
            .filter(|entry| !entry_ignored(entry, &self.ignore_patterns))
            .map(|entry| format!("app:{}", entry.id().as_str()))
            .collect();
        let mut fresh = build_catalog(&guard, &self.loaded_icons);
        fresh.retain(|id, _| allowed.contains(id));
        drop(guard);
        self.catalog = fresh;
        for (id, item) in preserved {
            self.catalog.entry(id).or_insert(item);
        }
        self.catalog_version = self.catalog_version.wrapping_add(1);
    }

    /// 当前目录版本号；设置窗口据此只在真实索引/命令变化时刷新名称候选。
    pub(super) fn catalog_version(&self) -> u64 {
        self.catalog_version
    }

    /// 存储路径副本；完整数据库恢复需要原路径重新打开存储。
    pub(super) fn storage_paths(&self) -> &StoragePaths {
        &self.storage_paths
    }

    /// 以当前插件命令与自定义条目刷新 P08 命令索引、目录条目、固定/最近与界面数据。
    ///
    /// 安装、禁用、升级、卸载或设置保存后都走这里：旧命令从搜索和目录消失，被移除的
    /// 最近/固定引用同步清理并持久化；仍活动的条目保留选中与图标字段，不重编宿主。
    pub(super) fn reload_plugin_commands(&mut self) {
        if let Err(error) = self.reload_commands_internal() {
            self.spawn_diagnostic(
                DiagnosticLevel::Warn,
                "commands-reload-failed",
                vec![DiagnosticField::redacted("error")],
            );
            let _ = error;
        }
    }

    /// 内部重建命令与自定义条目；失败时不修改目录，供设置回滚保留上一份可用快照。
    fn reload_commands_internal(&mut self) -> Result<(), String> {
        let plugin_commands = self.integration.commands();
        let mut custom_commands: Vec<(PluginCommand, CustomEntry)> = Vec::new();
        for entry in &self.custom_entries {
            if !entry.enabled {
                continue;
            }
            let search = custom_search_item(entry);
            let item = custom_launcher_item(entry);
            custom_commands.push((
                PluginCommand {
                    search,
                    item,
                    accepts: Vec::new(),
                    mode: runba_contracts::CommandMode::Instant,
                    plugin_id: String::new(),
                    command_id: entry.id.clone(),
                },
                entry.clone(),
            ));
        }
        let plugin_command_order: Vec<String> = plugin_commands
            .iter()
            .map(|command| command.item.id.clone())
            .collect();
        let new_ids: HashSet<String> = plugin_commands
            .iter()
            .map(|cmd| cmd.item.id.clone())
            .chain(custom_commands.iter().map(|(cmd, _)| cmd.item.id.clone()))
            .collect();
        let removed: Vec<String> = self
            .catalog
            .keys()
            .filter(|id| !id.starts_with("app:") && !new_ids.contains(*id))
            .cloned()
            .collect();
        let search_items: Vec<CommandItem> = plugin_commands
            .iter()
            .map(|command| command.search.clone())
            .chain(custom_commands.iter().map(|(cmd, _)| cmd.search.clone()))
            .collect();
        if let Some(engine) = &self.engine {
            let mut guard = engine
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Err(error) = guard.replace_commands(search_items) {
                return Err(format!("刷新命令索引失败：{error}"));
            }
        }
        self.rebuild_catalog();
        for id in &removed {
            self.catalog.remove(id);
            self.loaded_icons.remove(id);
            self.icon_requested.remove(id);
            self.icon_failed.remove(id);
        }
        for command in &plugin_commands {
            self.catalog
                .insert(command.item.id.clone(), command.item.clone());
            self.icon_requested.insert(command.item.id.clone(), 0);
        }
        for (command, _) in &custom_commands {
            self.catalog
                .insert(command.item.id.clone(), command.item.clone());
        }
        self.plugin_commands = plugin_commands
            .into_iter()
            .map(|command| (command.item.id.clone(), command))
            .collect();
        self.plugin_command_order = plugin_command_order;
        self.custom_items = custom_commands
            .into_iter()
            .map(|(command, entry)| (command.item.id.clone(), entry))
            .collect();
        if let Some(live) = self.integration.as_live_plugins() {
            live.prune_resources_from_manager();
        }
        if !removed.is_empty() {
            let refs: Vec<&str> = removed.iter().map(String::as_str).collect();
            if self.state.remove_items(refs) {
                self.persist_state();
            }
        }
        self.rebuild_and_push_data();
        if self.current_query.trim().is_empty() {
            self.instant_generation = self.instant_generation.wrapping_add(1);
            self.integration.cancel_instant();
        } else {
            let query = self.current_query.clone();
            // 插件安装/禁用/卸载后立即同步当前搜索的下组动作，清掉已被移除的命令，
            // 不等后台重新搜索完成；旧查询代次已在前述 replace_commands 后由 start_search 推进，
            // 更早的迟到响应会被 QuerySession 拒绝，不能把已禁用动作重新写回。
            let actions = self.query_match_actions(&query);
            if let Some(search) = self.current_search.as_mut()
                && search.query == query
            {
                let removed_ids: HashSet<&str> = removed.iter().map(String::as_str).collect();
                search
                    .results
                    .retain(|hit| !removed_ids.contains(hit.item.id.as_str()));
                search.matches = actions;
                // 清单变更使旧即时结果的产生者可能失效；先撤销旧行，再启动新代次。
                search.instant = None;
                let updated = search.clone();
                self.push_update(ViewUpdate::Search(updated));
            }
            self.start_search(&query);
        }
        Ok(())
    }

    /// 计算当前查询的可执行动作组：只读活动插件元数据与本机查询文本。
    ///
    /// 每轮只做一次类型校验，逐条核对 accepts，排除不消费输入的 empty 命令与已经由
    /// 即时结果行承担的 instant 命令，避免展示选中后只隐藏窗口却没有产出的假动作；
    /// 按集成层稳定顺序输出，并在末尾始终追加真实的“插件中心搜一搜”内置动作。
    /// 本函数只做内存匹配，不调用插件执行、不读剪贴板、不联网、不广播查询文本。
    fn query_match_actions(&self, query: &str) -> Vec<LauncherItem> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let mut actions = Vec::new();
        let kind = query_input_kind(trimmed);
        let mut seen = HashSet::new();
        for id in &self.plugin_command_order {
            let Some(command) = self.plugin_commands.get(id) else {
                continue;
            };
            if command.mode == runba_contracts::CommandMode::Instant
                || !seen.insert(command.item.id.clone())
            {
                continue;
            }
            if kind.is_some_and(|kind| {
                query_accepts_command(&command.accepts, &command.search.keywords, trimmed, kind)
            }) {
                actions.push(command.item.clone().without_highlights());
            }
        }
        actions.push(plugin_center_search_action());
        actions
    }

    /// 应用 P21 自定义条目快照；校验失败时恢复上一份条目并重建索引，不把失败呈现为成功。
    pub(super) fn apply_custom_settings(&mut self, custom: &CustomSettings) -> Result<(), String> {
        let previous = self.custom_entries.clone();
        self.custom_entries = custom.entries.clone();
        if let Err(error) = self.reload_commands_internal() {
            self.custom_entries = previous;
            let _ = self.reload_commands_internal();
            return Err(error);
        }
        self.alias_runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_custom_entries(&self.custom_entries);
        Ok(())
    }

    /// 把设置页保存的条目 ID 映射回启动器稳定 ID：自定义条目 custom:1 对应
    /// P08 契约要求的 user:custom:1；应用/插件 ID 保持不变。
    pub(super) fn resolve_settings_item_id(&self, item_id: &str) -> String {
        if self.custom_entries.iter().any(|entry| entry.id == item_id) {
            format!("user:{item_id}")
        } else {
            item_id.to_owned()
        }
    }

    /// 生成设置页快捷键/别名候选：来自当前真实应用目录与活动插件命令。
    pub(super) fn settings_command_targets(&self) -> Vec<CommandTarget> {
        let mut entries: Vec<(&String, &LauncherItem)> = self.catalog.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        let mut targets = Vec::with_capacity(entries.len());
        for (id, item) in entries {
            let source = match item.source {
                ItemSource::AppIndex => "应用",
                ItemSource::Plugin => "插件命令",
                ItemSource::Builtin => "内置",
                ItemSource::User => "自定义命令",
            };
            if item.source == ItemSource::User {
                // 自定义条目由设置视图按当前 custom.entries 追加名称候选（ID 为持久化
                // 的 entry.id，如 custom:1）；这里不重复投递 user:<id>，避免界面出现
                // 同名双候选，也保证快捷键/别名绑定 ID 与设置模型一致。
                continue;
            }
            let mut keywords = Vec::new();
            if let Some(command) = self.plugin_commands.get(id) {
                keywords.push(command.plugin_id.clone());
                keywords.push(command.command_id.clone());
                keywords.extend(command.accepts.iter().cloned());
            } else if let Some(entry) = self.custom_items.get(id) {
                keywords.push(entry.keyword.clone());
            } else if let Some(app) = id.strip_prefix("app:") {
                keywords.push(app.to_owned());
            }
            targets.push(CommandTarget {
                id: id.clone(),
                name: item.title.clone(),
                source: source.to_owned(),
                keywords,
            });
        }
        targets
    }

    /// 应用搜索忽略规则并重建目录/搜索引擎；目录列表不变时无需重开索引。
    ///
    /// 同步覆盖搜索配置前使任何在途异步重载失效，避免旧的背景/超时任务稍后完成
    /// 又用旧目录与忽略规则覆盖这次即时生效的结果。
    pub(super) fn apply_search_filters(&mut self, search: &SearchSettings) {
        self.invalidate_index_reloads();
        self.apply_search_filters_inner(search);
    }

    /// 只更新过滤规则并重建目录/搜索引擎，不触碰在途索引重载代号。
    fn apply_search_filters_inner(&mut self, search: &SearchSettings) {
        self.ignore_patterns = search.ignore_patterns.clone();
        if let Some(index) = self.index.clone() {
            let filtered: Vec<runba_app_index::AppEntry> = {
                let guard = index
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard
                    .entries()
                    .filter(|entry| !entry_ignored(entry, &self.ignore_patterns))
                    .cloned()
                    .collect()
            };
            if let Some(engine) = &self.engine {
                let mut guard = engine
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.replace_apps(filtered.iter());
            }
            self.icon_requested.retain(|id, _| !id.starts_with("app:"));
            self.icon_failed.retain(|id| !id.starts_with("app:"));
            self.rebuild_catalog();
        }
        self.current_search = None;
        self.rebuild_and_push_data();
        if self.current_query.trim().is_empty() {
            self.query_session.cancel_current();
        } else {
            let query = self.current_query.clone();
            self.start_search(&query);
        }
    }

    /// 当在途索引重载正是为当前目录列表加载时，保留它并更新候选过滤规则。
    ///
    /// 启动/恢复阶段的自定义目录重载尚未完成时，设置页只改忽略规则不能被即时
    /// 过滤路径取消，否则自定义目录不会加载；目录不同的旧重载仍按原语义失效。
    pub(super) fn apply_search_filters_keeping_matching_reload(
        &mut self,
        search: &SearchSettings,
    ) -> bool {
        let matches_pending = self
            .pending_index_reload
            .as_mut()
            .is_some_and(|(_, pending)| {
                if pending.index_directories == search.index_directories {
                    *pending = search.clone();
                    true
                } else {
                    false
                }
            });
        if matches_pending {
            self.apply_search_filters_inner(search);
        } else {
            self.apply_search_filters(search);
        }
        matches_pending
    }

    /// 在后台按新增索引目录重新打开 P07 `AppIndex`；结果带回主线程后再原子替换旧索引。
    ///
    /// 设置页目录变更不能只写配置：先成功打开新索引，再由调用方确认并回读；打开失败时
    /// 旧索引继续服务，设置服务会回滚持久化值，不把失败的目录列表伪装成已生效。
    pub(super) fn reload_index_for_search(
        &mut self,
        search: SearchSettings,
        reply: Option<IndexReplySender>,
    ) {
        let mut config = self.index_config.clone();
        for directory in &search.index_directories {
            config = config.with_custom_directory(directory);
        }
        let paths = self.storage_paths.clone();
        let queue = self.queue.clone();
        let handle = self.handle.clone();
        let expects_reply = reply.is_some();
        // 代号递增与槽位替换在同一把锁内完成；旧等待方立即收到断开并回滚，
        // 新任务只携带代号投递消息，发送端始终由槽位管理以便退出时立即断开。
        let (generation, previous_reply) = {
            let mut slot = self
                .active_index_reply
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let generation = self
                .index_reload_generation
                .fetch_add(1, Ordering::SeqCst)
                .wrapping_add(1);
            let previous = match reply {
                Some(sender) => slot.replace((generation, sender)),
                None => slot.take(),
            };
            (generation, previous.map(|(_, sender)| sender))
        };
        drop(previous_reply);
        self.pending_index_reload = Some((generation, search.clone()));
        let generation_clock = Arc::clone(&self.index_reload_generation);
        handle.spawn_blocking(move || {
            // P07 打开已有快照时只恢复旧条目，不会按新来源计划重扫；额外目录设置
            // 变化后必须显式 refresh，才能让新增目录/移除目录即时进入或退出索引。
            let result = AppIndex::open(paths, config).and_then(|(mut index, report)| {
                if report.restored_from_snapshot {
                    index.refresh().map(|_| index)
                } else {
                    Ok(index)
                }
            });
            if generation_clock.load(Ordering::SeqCst) != generation {
                return;
            }
            send_message(
                &queue,
                UiMessage::IndexReloadFinished {
                    search,
                    result,
                    generation,
                    expects_reply,
                },
            );
        });
    }

    /// 索引重载成功后在主线程替换索引、应用忽略规则并刷新目录/搜索；失败不改旧索引。
    pub(super) fn apply_reloaded_index(&mut self, index: AppIndex, search: &SearchSettings) {
        self.ignore_patterns = search.ignore_patterns.clone();
        let filtered: Vec<runba_app_index::AppEntry> = index
            .entries()
            .filter(|entry| !entry_ignored(entry, &self.ignore_patterns))
            .cloned()
            .collect();
        self.index = Some(Arc::new(Mutex::new(index)));
        if let Some(engine) = &self.engine {
            let mut guard = engine
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.replace_apps(filtered.iter());
        }
        self.loaded_icons.retain(|id, _| !id.starts_with("app:"));
        self.icon_requested.retain(|id, _| !id.starts_with("app:"));
        self.icon_failed.retain(|id| !id.starts_with("app:"));
        self.rebuild_catalog();
        self.current_search = None;
        self.rebuild_and_push_data();
        if self.current_query.trim().is_empty() {
            self.query_session.cancel_current();
        } else {
            let query = self.current_query.clone();
            self.start_search(&query);
        }
    }

    /// 生成并推送首页数据；同时按当前可见条目触发懒图标加载。
    fn rebuild_and_push_data(&mut self) {
        let data = if self.history_enabled {
            build_launcher_data(&self.state, &self.catalog, &self.context_matches)
        } else {
            // 关闭历史保留时只隐藏最近使用/首次推荐中的历史痕迹，不改动已保存数据；
            // 固定项仍按用户显式选择保留。
            let mut filtered = self.state.clone();
            filtered.recent_ids.clear();
            filtered.history.clear();
            build_launcher_data(&filtered, &self.catalog, &self.context_matches)
        };
        self.schedule_icons_from_data(&data);
        self.push_update(ViewUpdate::Data(data));
        self.push_update(ViewUpdate::WindowPinned(self.state.window_pinned));
    }

    /// 收集首页各分组中的 app 条目并发起尚未请求的图标加载。
    fn schedule_icons_from_data(&mut self, data: &LauncherData) {
        let ids = data
            .recent
            .iter()
            .chain(data.pinned.iter())
            .chain(data.suggested.iter())
            .chain(data.discovered_tools.iter())
            .chain(data.context_matches.iter())
            .map(|item| item.id.clone())
            .collect();
        self.request_icons(ids);
    }

    /// 收集当前搜索结果中的 app 条目并触发懒图标加载。
    fn schedule_icons_from_search(&mut self, outcome: &SearchOutcome) {
        let ids = outcome
            .results
            .iter()
            .map(|hit| hit.item.id.clone())
            .chain(outcome.matches.iter().map(|item| item.id.clone()))
            .collect();
        self.request_icons(ids);
    }

    /// 通过 P07 `load_icon` 在共享阻塞池按需读取图标；只缓存 PNG 字节，其余回退占位。
    /// 每次请求带单调代次，刷新/重载后的旧结果因代次不匹配被丢弃；失败请求移除在途标记并
    /// 记入可重试集合，让后续搜索/刷新能恢复而非永久停留在通用占位。
    fn request_icons(&mut self, ids: Vec<String>) {
        let Some(index) = self.index.clone() else {
            return;
        };
        let mut newly_requested = Vec::new();
        for id in ids {
            let Some(app_id) = id.strip_prefix("app:").map(str::to_owned) else {
                continue;
            };
            if app_id.is_empty()
                || self.icon_requested.contains_key(&id)
                || self.loaded_icons.contains_key(&id)
            {
                continue;
            }
            self.next_icon_generation = self.next_icon_generation.wrapping_add(1).max(1);
            let generation = self.next_icon_generation;
            self.icon_requested.insert(id.clone(), generation);
            self.icon_failed.remove(&id);
            newly_requested.push((id, AppId(app_id), generation));
        }
        for (item_id, app_id, generation) in newly_requested {
            let index = Arc::clone(&index);
            let queue = self.queue.clone();
            self.handle.spawn_blocking(move || {
                let result = {
                    let guard = index
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.load_icon(&app_id)
                };
                let icon = match result {
                    Ok(Some(icon)) if icon.media_type() == IconMediaType::Png => {
                        icon.bytes().ok().map(|bytes| IconSpec::Png(bytes.into()))
                    }
                    _ => None,
                };
                send_message(
                    &queue,
                    UiMessage::IconLoaded {
                        item_id,
                        icon,
                        generation,
                    },
                );
            });
        }
    }

    /// 提交一次 P08 查询并把结果带回主线程；新查询会取消旧令牌并推进代次。
    ///
    /// 每次都取消上一轮。预筛与实际分发共用类型和清单判定，此处只判断有无候选，不选接收方。
    fn start_search(&mut self, query: &str) {
        let trimmed = query.trim();
        self.current_query = trimmed.to_owned();
        self.instant_generation = self.instant_generation.wrapping_add(1);
        self.pending_instant = None;
        let generation = self.instant_generation;
        self.integration.cancel_instant();
        if trimmed.is_empty() {
            self.query_session.cancel_current();
            self.current_search = None;
            return;
        }
        if !self.ready {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let request = self.query_session.submit(trimmed.to_owned());
        let queue = self.queue.clone();
        self.handle.spawn_blocking(move || {
            let outcome = {
                let guard = engine
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.search_request(&request)
            };
            send_message(&queue, UiMessage::SearchFinished { outcome });
        });
        let Some(input) = InstantInput::classify(trimmed) else {
            return;
        };
        if !self.plugin_commands.values().any(|command| {
            input
                .match_priority(
                    command.mode,
                    command.accepts.iter().map(String::as_str),
                    &command.search.keywords,
                )
                .is_some()
        }) {
            return;
        }
        let query_owned = trimmed.to_owned();
        let queue = self.queue.clone();
        self.integration.start_instant(
            trimmed,
            generation,
            Box::new(move |result_generation, instant| {
                send_message(
                    &queue,
                    UiMessage::InstantFinished {
                        query: query_owned,
                        generation: result_generation,
                        instant,
                    },
                );
            }),
        );
    }

    /// 处理视图事件并在主线程核对即时结果的当前目标；异步更新后的旧回车不能执行新插件。
    pub(super) fn handle_event(&mut self, event: LauncherEvent, shell: &mut dyn HostShell) {
        match event {
            LauncherEvent::QueryChanged { query } => {
                self.start_search(&query);
            }
            LauncherEvent::ContextChanged { context } => match context {
                Some(context) => {
                    if let Some(path) = plugin_package_from_context(&context) {
                        // 拖入 .runba 不当作普通文件上下文，也不把路径发给插件；
                        // 直接打开插件中心进入本地来源预检与显式确认。
                        self.current_context = None;
                        self.integration.open_plugin_package(path);
                        self.context_matches.clear();
                        self.push_update(ViewUpdate::ClearContext);
                        self.push_update(ViewUpdate::ContextMatches(Vec::new()));
                        return;
                    }
                    self.current_context = Some(context.clone());
                    let matches = self.integration.context_matches(&context);
                    self.context_matches = matches.clone();
                    self.schedule_icons_from_data(&LauncherData {
                        context_matches: matches.clone(),
                        ..LauncherData::default()
                    });
                    self.push_update(ViewUpdate::ContextMatches(matches));
                }
                None => {
                    self.current_context = None;
                    self.context_matches.clear();
                    self.push_update(ViewUpdate::ContextMatches(Vec::new()));
                }
            },
            LauncherEvent::Execute { item } => self.execute_item(&item, shell),
            LauncherEvent::ExecuteInstant {
                expression,
                result,
                open,
            } => {
                // 事件可能在查询变更或插件禁用前排队，重新核对当前权威结果，避免旧正文或旧目标被执行。
                let current = self
                    .current_search
                    .as_ref()
                    .filter(|search| search.query == self.current_query.trim())
                    .and_then(|search| search.instant.as_ref());
                if self.launch_inflight
                    || !current.is_some_and(|instant| {
                        instant.expression == expression
                            && instant.result == result
                            && instant.open.id == open.id
                    })
                    || (open.id.starts_with("plugin:")
                        && !self.plugin_commands.contains_key(&open.id))
                {
                    return;
                }
                self.launch_inflight = true;
                let queue = self.queue.clone();
                let item_id = open.id.clone();
                let query = self.current_query.clone();
                let callback = Box::new(move |call_result| {
                    send_message(
                        &queue,
                        UiMessage::PluginFinished {
                            item_id,
                            query,
                            result: call_result,
                        },
                    );
                });
                self.integration
                    .execute_instant(&expression, &result, &open, callback);
            }
            LauncherEvent::CopyText { text, label } => {
                self.integration.copy_text(&text, &label);
            }
            LauncherEvent::PinChanged { item, pinned } => {
                // 临时匹配动作不得写入目录或固定状态；收到旧视图/伪造事件时回推权威数据。
                if is_ephemeral_match_action_id(&item.id) {
                    self.rebuild_and_push_data();
                    return;
                }
                self.catalog
                    .entry(item.id.clone())
                    .or_insert_with(|| item.clone());
                let changed = self.state.set_pinned(&item.id, pinned);
                if changed {
                    self.persist_state();
                }
                self.rebuild_and_push_data();
            }
            LauncherEvent::SetAlias { item_id, alias } => {
                if let Err(reason) = self.set_alias(&item_id, alias.as_deref()) {
                    // 后端二次校验失败时保留旧别名，回推权威数据并显示可恢复错误卡。
                    self.emit_error("host:alias", Some("别名"), reason);
                    self.rebuild_and_push_data();
                }
            }
            LauncherEvent::ReorderPinned { ordered_ids } => {
                if self.state.reorder_pinned_visible(&ordered_ids) {
                    self.persist_state();
                    self.rebuild_and_push_data();
                }
            }
            LauncherEvent::RemoveRecent { item_id } => {
                if self.state.remove_recent(&item_id) {
                    self.persist_state();
                }
                self.rebuild_and_push_data();
            }
            LauncherEvent::Reveal { item_id } => self.reveal_item(&item_id),
            LauncherEvent::ShortcutRequested { item_id } => {
                if !is_ephemeral_match_action_id(&item_id) {
                    self.integration.request_shortcut(&item_id);
                }
            }
            LauncherEvent::RetryLaunch { item_id } => self.retry_launch(&item_id, shell),
            LauncherEvent::RescanRequested { failed_item_id } => {
                self.rescan_requested(failed_item_id, shell);
            }
            LauncherEvent::Diagnose { item_id } => {
                self.integration.diagnose(item_id.as_deref());
                self.spawn_diagnostic(
                    DiagnosticLevel::Info,
                    "diagnose-requested",
                    vec![DiagnosticField::redacted("item_id")],
                );
            }
            LauncherEvent::OpenPluginCenter { query } => {
                self.integration.open_plugin_center(query.as_deref());
            }
            LauncherEvent::OpenSettings => self.integration.open_settings(),
            LauncherEvent::CheckUpdates => self.integration.check_updates(),
            LauncherEvent::PasteRequested { token } => {
                // 令牌来自视图请求；宿主受控读取后原样回填，只接受仍匹配的结果。
                self.integration.paste_requested(token);
            }
            LauncherEvent::HideRequested => {
                if let Err(error) = shell.hide() {
                    self.emit_error(
                        HOST_WINDOW_ERROR_ID,
                        Some("启动器窗口"),
                        format!("隐藏启动器失败：{error}"),
                    );
                }
            }
            LauncherEvent::QuitRequested => {
                self.quit_requested = true;
                shell.request_quit();
            }
            LauncherEvent::PanelBackRequested => {}
            LauncherEvent::WindowPinChanged { pinned } => {
                if self.state.window_pinned != pinned {
                    self.state.window_pinned = pinned;
                    self.persist_state();
                }
                self.push_update(ViewUpdate::WindowPinned(pinned));
            }
            // 失焦隐藏与面板/独立窗口生命周期由 GPUI 主线程 runtime 消费；
            // 后端仅保留持久状态与网格数据，不重复处理窗口事件。
            LauncherEvent::WindowFocusLost
            | LauncherEvent::PanelDetachRequested
            | LauncherEvent::PanelPinChanged { .. }
            | LauncherEvent::PanelDetachChoice { .. } => {}
        }
    }

    /// 执行应用、插件或内置动作条目；应用启动在共享阻塞池调用 P07，成功后记录历史并隐藏。
    ///
    /// “插件中心搜一搜”是宿主内置动作而不是预装插件：仅当用户明确选中它时才把
    /// 当前查询词交给插件中心打开流程，不写入应用历史/最近，也不提前联网或广播。
    fn execute_item(&mut self, item: &LauncherItem, _shell: &mut dyn HostShell) {
        if item.id == PLUGIN_CENTER_SEARCH_ACTION_ID {
            let query = self.current_query.trim().to_owned();
            self.integration
                .open_plugin_center((!query.is_empty()).then_some(query.as_str()));
            return;
        }
        if self.launch_inflight {
            return;
        }
        if let Some(app_id) = item.id.strip_prefix("app:") {
            let Some(index) = self.index.clone() else {
                self.emit_error(
                    &item.id,
                    Some(&item.title),
                    "应用索引尚未就绪，请稍后重试或重新扫描".to_owned(),
                );
                return;
            };
            if !self.ready || app_id.is_empty() {
                self.emit_error(
                    &item.id,
                    Some(&item.title),
                    "应用索引尚未就绪，请稍后重试或重新扫描".to_owned(),
                );
                return;
            }
            self.launch_inflight = true;
            let queue = self.queue.clone();
            let item_id = item.id.clone();
            let app_id_owned = app_id.to_owned();
            let query = self.current_query.clone();
            self.handle.spawn_blocking(move || {
                let result = {
                    let guard = index
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.launch(&AppId(app_id_owned))
                };
                send_message(
                    &queue,
                    UiMessage::LaunchFinished {
                        item_id,
                        query,
                        result,
                    },
                );
            });
            return;
        }
        if item.id.starts_with("user:") {
            let entry_id = item.id.trim_start_matches("user:").to_owned();
            // `custom_items` 以启动器稳定条目 ID（含 user: 前缀）为键；不能拿去掉前缀
            // 后的设置条目 ID 去查，否则真实执行会误报“条目不存在”。
            let Some(entry) = self.custom_items.get(&item.id).cloned() else {
                let reason = if self
                    .custom_entries
                    .iter()
                    .any(|candidate| candidate.id == entry_id && !candidate.enabled)
                {
                    "该自定义条目已禁用，请在设置中启用后再试".to_owned()
                } else {
                    "该自定义条目已不存在，请在设置中重新检查".to_owned()
                };
                self.emit_error(&item.id, Some(&item.title), reason);
                return;
            };
            self.launch_inflight = true;
            let argument = custom_query_argument(&self.current_query, &entry.keyword);
            let system = self
                .integration
                .system_port()
                .or_else(|| {
                    self.integration
                        .as_live_plugins()
                        .map(|live| live.system_port())
                })
                .unwrap_or_else(|| Arc::new(TestSystemPort::new()));
            let queue = self.queue.clone();
            let item_id = item.id.clone();
            let query = self.current_query.clone();
            self.handle.spawn_blocking(move || {
                let result = execute_custom_action(&entry, &argument, system.as_ref());
                send_message(
                    &queue,
                    UiMessage::CustomFinished {
                        item_id,
                        query,
                        result,
                    },
                );
            });
            return;
        }
        // 禁用或卸载可能先于旧视图事件到达，旧动作不得再接收当前查询或上下文。
        if item.id.starts_with("plugin:") && !self.plugin_commands.contains_key(&item.id) {
            return;
        }
        let context = self.current_context.clone();
        let query = self.current_query.clone();
        self.start_plugin_execute(item, context, &query);
    }

    /// 执行独立快捷键绑定的条目；平台热键事件只在主线程触发，失败显示可恢复错误卡。
    pub(super) fn execute_shortcut_item(&mut self, item_id: &str, shell: &mut dyn HostShell) {
        if let Some(item) = self.catalog.get(item_id).cloned() {
            self.execute_item(&item, shell);
            return;
        }
        self.emit_error(
            item_id,
            Some("独立快捷键"),
            "绑定的条目已不存在，请在设置中更新或移除该快捷键".to_owned(),
        );
        if !shell.status().visible {
            let _ = shell.show();
        }
    }

    /// 先统一过滤动作参数再更新快照和搜索学习，避免只清理磁盘却让 P08 记住输入。
    ///
    /// `hide_for_launch=false` 用于嵌入式插件面板：面板已经显示在同一窗口，不能把
    /// 窗口隐藏，但仍要记录历史/最近与刷新搜索排序。
    fn record_successful_launch(
        &mut self,
        item_id: &str,
        query: String,
        shell: &mut dyn HostShell,
        hide_for_launch: bool,
    ) {
        let query_trimmed = query.trim();
        let query_option = (should_persist_history_query(item_id) && !query_trimmed.is_empty())
            .then_some(query_trimmed);
        if self.history_enabled {
            self.state.record_launch(item_id, query_option);
            if let Some(engine) = &self.engine {
                let mut guard = engine
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let id = ItemId(item_id.to_owned());
                match query_option {
                    Some(query) => guard.record_selection(&id, query),
                    None => guard.record_use(&id),
                }
            }
            self.persist_state();
        }
        self.push_update(ViewUpdate::ClearError);
        self.rebuild_and_push_data();
        if !self.current_query.trim().is_empty() {
            let query = self.current_query.clone();
            self.start_search(&query);
        }
        if hide_for_launch && let Err(error) = shell.hide_for_launch() {
            self.emit_error(
                HOST_WINDOW_ERROR_ID,
                Some("启动器窗口"),
                format!("启动成功但隐藏窗口失败：{error}"),
            );
        }
    }

    /// 供宿主动作（如插件中心“立即使用”）从主线程发起一次插件命令执行。
    pub(super) fn start_plugin_execute(
        &mut self,
        item: &LauncherItem,
        context: Option<LauncherContext>,
        query: &str,
    ) {
        if self.launch_inflight {
            return;
        }
        self.launch_inflight = true;
        let queue = self.queue.clone();
        let item_id = item.id.clone();
        let query = query.to_owned();
        let callback_query = query.clone();
        let callback = Box::new(move |result| {
            send_message(
                &queue,
                UiMessage::PluginFinished {
                    item_id,
                    query: callback_query,
                    result,
                },
            );
        });
        self.integration
            .start_execute(item, context.as_ref(), query.as_str(), callback);
    }

    /// 用校验后的内部别名映射更新内存状态、搜索引擎别名与视图/搜索。
    ///
    /// 设置页权威应用、主窗口编辑与失败回退共用同一入口，保证内存、搜索高亮和
    /// 持久化基线始终一致；返回 false 时保留旧映射并记录脱敏诊断。
    fn set_internal_aliases(
        &mut self,
        desired: BTreeMap<String, String>,
        force_refresh: bool,
    ) -> bool {
        // 即使设置页或旧快照夹带内置临时动作别名，也不写入搜索、状态或持久化。
        let desired: BTreeMap<String, String> = desired
            .into_iter()
            .filter(|(item_id, _)| !is_ephemeral_match_action_id(item_id))
            .collect();
        let old_ids: Vec<String> = self.state.aliases.keys().cloned().collect();
        let mut next_state = self.state.clone();
        let changed = match next_state.replace_aliases_checked(desired.clone()) {
            Ok(changed) => changed,
            Err(reason) => {
                self.spawn_diagnostic(
                    DiagnosticLevel::Warn,
                    "alias-apply-failed",
                    vec![DiagnosticField::redacted("alias")],
                );
                let _ = reason;
                return false;
            }
        };
        self.state = next_state;
        if let Some(engine) = &self.engine {
            let mut guard = engine
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for id in old_ids {
                guard.clear_alias(&ItemId(id));
            }
            for (id, alias) in &desired {
                let _ = guard.set_alias(&ItemId(id.clone()), alias);
            }
        }
        if changed || force_refresh {
            self.rebuild_and_push_data();
            if !self.current_query.trim().is_empty() {
                let query = self.current_query.clone();
                self.start_search(&query);
            }
        }
        true
    }

    /// 把 P21 设置页编辑的别名同步到 P10 状态与 P08 搜索引擎。
    ///
    /// 设置页事务给出的候选成为新基线；尚未确认的主窗口编辑作为待确认叠加拿保留，
    /// 但已被设置页新修订覆盖的旧编辑会被丢弃，避免整组覆盖丢失最新无关编辑。
    pub(super) fn apply_settings_aliases(&mut self, aliases: &[runba_settings_view::AliasBinding]) {
        let service = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.settings_service());
        let candidate: BTreeMap<String, String> = aliases
            .iter()
            .filter(|binding| !is_ephemeral_match_action_id(&binding.item_id))
            .map(|binding| {
                (
                    self.resolve_settings_item_id(&binding.item_id),
                    binding.alias.clone(),
                )
            })
            .collect();
        let materialized = {
            let mut runtime = self
                .alias_runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            runtime.set_custom_entries(&self.custom_entries);
            runtime.apply_settings_baseline(candidate, |item_id, observed_revision| {
                service
                    .as_ref()
                    .is_some_and(|service| service.alias_changed_after(item_id, observed_revision))
            })
        };
        let _ = self.set_internal_aliases(materialized, true);
        // 写线程会在落盘前按最新基线+待确认编辑重算别名与同步快照，无需丢弃主窗编辑。
        self.persist_state();
    }

    /// 持久化任务确认别名结果后同步内存/搜索/界面；失败时回退无效编辑并重试后续编辑。
    fn handle_alias_persist_finished(&mut self, success: bool) {
        let (materialized, has_pending) = {
            let runtime = self
                .alias_runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (runtime.materialized(), !runtime.pending.is_empty())
        };
        if materialized != self.state.aliases {
            let _ = self.set_internal_aliases(materialized, true);
        }
        if !success && has_pending {
            // 失败只回退了最早编辑，后续无关编辑仍留在协调器队列中继续尝试持久化。
            self.persist_state();
        }
    }

    /// 应用隐私页“保留搜索历史”开关：关闭后停止写入并隐藏最近使用，不删除已有数据。
    pub(super) fn set_history_enabled(&mut self, enabled: bool) {
        if self.history_enabled == enabled {
            return;
        }
        self.history_enabled = enabled;
        self.rebuild_and_push_data();
    }

    /// P21 清除历史成功后同步清空内存状态并记录已提交代次，避免后续持久化恢复旧历史。
    pub(super) fn clear_history_in_memory(&mut self, history_generation: u64) {
        self.history_clear_generation = self.history_clear_generation.max(history_generation);
        self.state.recent_ids.clear();
        self.state.history.clear();
        self.persist_state();
        self.rebuild_and_push_data();
        if !self.current_query.trim().is_empty() {
            let query = self.current_query.clone();
            self.start_search(&query);
        }
    }

    /// 请求 P07 在后台定位应用；成功隐藏启动器，失败保留可恢复错误卡。
    fn reveal_item(&mut self, item_id: &str) {
        let Some(app_id) = item_id.strip_prefix("app:") else {
            self.emit_error(item_id, None, "该条目没有可定位的本地路径".to_owned());
            return;
        };
        let Some(index) = self.index.clone() else {
            self.emit_error(item_id, None, "应用索引尚未就绪".to_owned());
            return;
        };
        let queue = self.queue.clone();
        let item_id_owned = item_id.to_owned();
        let app_id_owned = app_id.to_owned();
        self.handle.spawn_blocking(move || {
            let result = {
                let guard = index
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.reveal(&AppId(app_id_owned))
            };
            send_message(
                &queue,
                UiMessage::RevealFinished {
                    item_id: item_id_owned,
                    result,
                },
            );
        });
    }

    /// 处理错误卡重试：启动失败条目重新执行，宿主错误重跑初始化或冲突改键。
    fn retry_launch(&mut self, item_id: &str, shell: &mut dyn HostShell) {
        match item_id {
            STARTUP_ERROR_ID | INDEX_ERROR_ID => {
                if !self.ready && !self.initializing {
                    self.push_update(ViewUpdate::ClearError);
                    self.startup_error_shown = false;
                    self.spawn_initialize();
                }
            }
            HOTKEY_ERROR_ID => self.rebind_hotkey_suggestion(shell),
            HOST_WINDOW_ERROR_ID => {
                if let Err(error) = shell.show() {
                    self.emit_error(
                        HOST_WINDOW_ERROR_ID,
                        Some("启动器窗口"),
                        format!("重新显示窗口失败：{error}"),
                    );
                } else {
                    self.push_update(ViewUpdate::ClearError);
                }
            }
            PERSIST_ERROR_ID => {
                self.persist_state();
                self.push_update(ViewUpdate::ClearError);
            }
            _ => {
                if let Some(item) = self.catalog.get(item_id).cloned() {
                    self.execute_item(&item, shell);
                } else {
                    self.emit_error(item_id, None, "条目已不存在，请重新扫描应用索引".to_owned());
                }
            }
        }
    }

    /// 错误卡重新扫描：移除失效入口、立即刷新本地展示并触发 P07 增量刷新。
    fn rescan_requested(&mut self, failed_item_id: Option<String>, shell: &mut dyn HostShell) {
        if matches!(
            failed_item_id.as_deref(),
            Some(STARTUP_ERROR_ID | INDEX_ERROR_ID)
        ) {
            self.retry_launch(STARTUP_ERROR_ID, shell);
            return;
        }
        if failed_item_id.as_deref() == Some(HOTKEY_ERROR_ID) {
            self.rebind_hotkey_suggestion(shell);
            return;
        }
        self.push_update(ViewUpdate::ClearError);
        if let Some(item_id) = failed_item_id.as_deref() {
            self.remove_stale_item(item_id);
        }
        self.spawn_refresh(RefreshSource::User { failed_item_id });
    }

    /// 立即从最近/固定/当前结果移除失效条目；后台索引刷新随后同步快照与搜索。
    fn remove_stale_item(&mut self, item_id: &str) {
        if !item_id.starts_with("app:") {
            return;
        }
        let changed = self.state.remove_items([item_id]);
        if changed {
            self.persist_state();
        }
        self.catalog.remove(item_id);
        self.loaded_icons.remove(item_id);
        self.icon_requested.remove(item_id);
        self.icon_failed.remove(item_id);
        if let Some(search) = self.current_search.as_mut() {
            search.results.retain(|hit| hit.item.id != item_id);
            search.matches.retain(|item| item.id != item_id);
            let updated = search.clone();
            self.push_update(ViewUpdate::Search(updated));
        }
        self.rebuild_and_push_data();
    }

    /// 在共享执行器上请求 P07 显式刷新或周期刷新；用异步门串行化执行与消息投递，
    /// 保证删除/新增报告不会因并发完成而乱序覆盖主线程状态。
    fn spawn_refresh(&mut self, source: RefreshSource) {
        let Some(index) = self.index.clone() else {
            return;
        };
        let queue = self.queue.clone();
        let gate = Arc::clone(&self.refresh_gate);
        let refresh_sequence = Arc::clone(&self.refresh_sequence);
        let watch = matches!(source, RefreshSource::Watch);
        let source_clone = source.clone();
        self.handle.spawn(async move {
            // 持门到消息入队之后，确保下一项刷新不能先发送较晚的报告。
            let _guard = gate.lock().await;
            let refresh_result = tokio::task::spawn_blocking(move || {
                let mut guard = index
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if watch {
                    guard.refresh_if_changed()
                } else {
                    guard.refresh().map(Some)
                }
            })
            .await;
            let result = match refresh_result {
                Ok(Ok(Some(report))) => Ok(report),
                Ok(Ok(None)) => return,
                Ok(Err(error)) => Err(error),
                Err(_) => Err(IndexError::new(
                    IndexErrorKind::Io,
                    "refresh-index",
                    "应用索引后台刷新任务异常终止",
                )),
            };
            let sequence = refresh_sequence.fetch_add(1, Ordering::SeqCst) + 1;
            send_message(
                &queue,
                UiMessage::RefreshFinished {
                    sequence,
                    source: source_clone,
                    result,
                },
            );
        });
    }

    /// 启动共享执行器上的周期索引刷新任务；默认 15 秒，隔离测试使用短周期。
    ///
    /// 只有窗口可见（或初始化测试外壳处于可见态）时才按周期扫描索引；隐藏态
    /// 在 Notify 上休眠，不再定时唤醒后台线程；重新显示时被唤醒并立即增量刷新
    /// 一次，再恢复可见期周期，保持用户看到的内容及时更新且隐藏空闲接近零消耗。
    fn spawn_refresh_loop(&mut self) {
        let Some(index) = self.index.clone() else {
            return;
        };
        if let Some(previous) = self.refresh_task.take() {
            previous.abort();
        }
        self.stop_refresh.store(false, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop_refresh);
        let visible = Arc::clone(&self.refresh_visible);
        let wake = Arc::clone(&self.refresh_wake);
        let gate = Arc::clone(&self.refresh_gate);
        let refresh_sequence = Arc::clone(&self.refresh_sequence);
        let queue = self.queue.clone();
        let interval = self.refresh_interval;
        let handle = self.handle.clone();
        let task = handle.spawn(async move {
            // 启动时窗口已可见则立即在后台做一次增量刷新：让旧快照中的 Store
            // 图标来源、新版快捷方式字段与失效缓存尽快修正，而不必等首个周期。
            let mut refresh_now = visible.load(Ordering::SeqCst);
            loop {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if !visible.load(Ordering::SeqCst) {
                    wake.notified().await;
                    // 从隐藏态被显示通知唤醒：若此时仍隐藏则继续等待；若已显示则
                    // 立即补一次刷新，避免等待整个周期。
                    refresh_now = true;
                    continue;
                }
                if !refresh_now {
                    tokio::select! {
                        _ = tokio::time::sleep(interval) => {}
                        _ = wake.notified() => {}
                    }
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if !visible.load(Ordering::SeqCst) {
                        continue;
                    }
                }
                refresh_now = false;
                let _guard = gate.lock().await;
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let index_for_task = Arc::clone(&index);
                let refresh_result = tokio::task::spawn_blocking(move || {
                    let mut guard = index_for_task
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.refresh_if_changed()
                })
                .await;
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let result = match refresh_result {
                    Ok(Ok(Some(report))) => Some(Ok(report)),
                    Ok(Ok(None)) => {
                        // 索引没有变化也要给暂时失败的图标一次重试机会，不重建整页。
                        send_message(&queue, UiMessage::RetryFailedIcons);
                        None
                    }
                    Ok(Err(error)) => Some(Err(error)),
                    Err(_) => Some(Err(IndexError::new(
                        IndexErrorKind::Io,
                        "watch-index",
                        "应用索引后台刷新任务异常终止",
                    ))),
                };
                if let Some(result) = result {
                    let sequence = refresh_sequence.fetch_add(1, Ordering::SeqCst) + 1;
                    send_message(
                        &queue,
                        UiMessage::RefreshFinished {
                            sequence,
                            source: RefreshSource::Watch,
                            result,
                        },
                    );
                }
            }
        });
        self.refresh_task = Some(task);
    }

    /// 显式触发一次用户可见的索引刷新（P21 设置页/验收也可复用）。
    pub(super) fn request_manual_refresh(&mut self) {
        self.spawn_refresh(RefreshSource::User {
            failed_item_id: None,
        });
    }

    /// 尝试把快捷键冲突错误卡重试路由到平台提供的第一候选，失败保留错误卡。
    fn rebind_hotkey_suggestion(&mut self, shell: &mut dyn HostShell) {
        let status = shell.status();
        let Some(suggestion) = status.shortcut.suggestions.first().cloned() else {
            self.emit_error(
                HOTKEY_ERROR_ID,
                Some("全局快捷键"),
                format!(
                    "快捷键 {} 当前不可用，且没有可用候选；备用入口：{}",
                    status.shortcut.requested,
                    status.fallback_entries.join("、")
                ),
            );
            return;
        };
        match shell.rebind(&suggestion) {
            Ok(_) => {
                self.hotkey_error_active = false;
                self.last_hotkey_key = None;
                if self.current_error_item.as_deref() == Some(HOTKEY_ERROR_ID) {
                    self.push_update(ViewUpdate::ClearError);
                }
            }
            Err(error) => self.emit_error(
                HOTKEY_ERROR_ID,
                Some("全局快捷键"),
                format!("改用快捷键 {suggestion} 失败：{error}"),
            ),
        }
    }

    /// 处理后台初始化、搜索、图标、启动、刷新与持久化完成消息。
    pub(super) fn handle_message(&mut self, message: UiMessage, shell: &mut dyn HostShell) {
        match message {
            UiMessage::InitReady(payload) => self.handle_init_ready(*payload, shell),
            UiMessage::InitFailed { component, reason } => {
                self.initializing = false;
                self.startup_error_shown = true;
                let (title, label) = match component {
                    "storage" => ("本地数据", "本地存储"),
                    "plugins" => ("插件宿主", "插件宿主"),
                    _ => ("应用索引", "应用索引"),
                };
                self.emit_error(
                    STARTUP_ERROR_ID,
                    Some(title),
                    format!("无法打开{label}：{reason}"),
                );
                if (self.show_when_ready || shell.status().visible)
                    && let Err(error) = shell.show()
                {
                    self.emit_error(
                        HOST_WINDOW_ERROR_ID,
                        Some("启动器窗口"),
                        format!("启动失败后显示恢复窗口失败：{error}"),
                    );
                }
            }
            UiMessage::SearchFinished { outcome } => {
                if let Ok(outcome) = outcome
                    && let Ok(accepted) = self.query_session.accept(outcome)
                {
                    // 上组来自名称/别名/拼音命中（含命令），下组独立按当前查询计算
                    // 可处理动作并始终包含主动插件中心入口；两者互不替代。
                    let matches = self.query_match_actions(&accepted.query);
                    let mut converted = convert_search_outcome(&accepted, &self.catalog, matches);
                    if let Some((generation, cached_query, instant)) = &self.pending_instant
                        && *generation == self.instant_generation
                        && cached_query == &converted.query
                    {
                        converted.instant = Some(instant.clone());
                    }
                    self.current_search = Some(converted.clone());
                    self.schedule_icons_from_search(&converted);
                    self.push_update(ViewUpdate::Search(converted));
                }
            }
            UiMessage::IconLoaded {
                item_id,
                icon,
                generation,
            } => {
                // 代次校验先于所有写入：刷新/更新/重载或重新发起请求后到达的旧结果一律丢弃。
                if self.icon_requested.get(&item_id).copied() != Some(generation) {
                    return;
                }
                self.icon_requested.remove(&item_id);
                // 刷新/忽略规则可能已移除条目；迟到图标不能重新写回已不存在的目录项。
                if !self.catalog.contains_key(&item_id) {
                    self.loaded_icons.remove(&item_id);
                    self.icon_failed.remove(&item_id);
                    return;
                }
                let mut changed = false;
                if let Some(icon) = icon {
                    self.icon_failed.remove(&item_id);
                    self.loaded_icons.insert(item_id.clone(), icon.clone());
                    if let Some(item) = self.catalog.get_mut(&item_id) {
                        item.icon = icon;
                    }
                    if let Some(search) = self.current_search.as_mut() {
                        patch_search_icons(search, &self.catalog);
                        let updated = search.clone();
                        self.push_update(ViewUpdate::Search(updated));
                    }
                    changed = true;
                } else {
                    // 暂时失败不重建页面避免抖动，但清除在途标记并记入重试集合；
                    // 下一次搜索、手动重扫或周期刷新都会重新尝试。
                    self.icon_failed.insert(item_id);
                }
                if changed {
                    self.rebuild_and_push_data();
                }
            }
            UiMessage::RetryFailedIcons => {
                if !self.icon_failed.is_empty() {
                    let failed: Vec<String> = self.icon_failed.drain().collect();
                    self.request_icons(failed);
                }
            }
            UiMessage::LaunchFinished {
                item_id,
                query,
                result,
            } => {
                self.launch_inflight = false;
                match result {
                    Ok(_) => self.record_successful_launch(&item_id, query, shell, true),
                    Err(error) => {
                        self.spawn_diagnostic(
                            DiagnosticLevel::Warn,
                            "launch-failed",
                            vec![DiagnosticField::redacted("item_id")],
                        );
                        let title = self.catalog.get(&item_id).map(|item| item.title.clone());
                        self.emit_error(&item_id, title.as_deref(), error.to_string());
                    }
                }
            }
            UiMessage::RevealFinished { item_id, result } => match result {
                Ok(_) => {
                    if let Err(error) = shell.hide_for_launch() {
                        self.emit_error(
                            HOST_WINDOW_ERROR_ID,
                            Some("启动器窗口"),
                            format!("定位成功但隐藏窗口失败：{error}"),
                        );
                    }
                }
                Err(error) => {
                    let title = self.catalog.get(&item_id).map(|item| item.title.clone());
                    self.emit_error(&item_id, title.as_deref(), format!("无法定位目标：{error}"));
                }
            },
            UiMessage::RefreshFinished {
                sequence,
                source,
                result,
            } => {
                if sequence <= self.applied_refresh_sequence {
                    return;
                }
                self.applied_refresh_sequence = sequence;
                self.handle_refresh_finished(source, result);
            }
            UiMessage::PersistFinished { result } => {
                if let Err(error) = result {
                    self.last_persist_error = Some(error.clone());
                    self.emit_error(
                        PERSIST_ERROR_ID,
                        Some("本地保存"),
                        format!("保存启动器状态失败：{error}"),
                    );
                }
            }
            UiMessage::AliasPersistFinished { result } => {
                self.handle_alias_persist_finished(result.is_ok());
            }
            UiMessage::PluginFinished {
                item_id,
                query,
                result,
            } => {
                self.launch_inflight = false;
                match result {
                    PluginCallResult::Completed { hide_for_launch } => {
                        self.record_successful_launch(&item_id, query, shell, hide_for_launch);
                    }
                    PluginCallResult::Failed { title, reason } => {
                        self.spawn_diagnostic(
                            DiagnosticLevel::Warn,
                            "plugin-execute-failed",
                            vec![DiagnosticField::redacted("item_id")],
                        );
                        let fallback_title =
                            self.catalog.get(&item_id).map(|item| item.title.clone());
                        let title = title.or(fallback_title);
                        self.emit_error(&item_id, title.as_deref(), reason);
                    }
                }
            }
            UiMessage::CustomFinished {
                item_id,
                query,
                result,
            } => {
                self.launch_inflight = false;
                match result {
                    Ok(()) => self.record_successful_launch(&item_id, query, shell, true),
                    Err(reason) => {
                        self.spawn_diagnostic(
                            DiagnosticLevel::Warn,
                            "custom-execute-failed",
                            vec![DiagnosticField::redacted("item_id")],
                        );
                        let title = self.catalog.get(&item_id).map(|item| item.title.clone());
                        self.emit_error(
                            &item_id,
                            title.as_deref(),
                            format!("自定义命令执行失败：{reason}"),
                        );
                    }
                }
            }
            UiMessage::IndexReloadFinished { .. } => {
                // 主线程运行时在派发后端前拦截异步索引结果，以便同时回写设置回读。
            }
            UiMessage::InstantFinished {
                query,
                generation,
                instant,
            } => {
                if generation != self.instant_generation
                    || query != self.current_query.trim()
                    || self.current_query.trim().is_empty()
                {
                    return;
                }
                if let Some(instant_value) = &instant {
                    self.pending_instant = Some((generation, query.clone(), instant_value.clone()));
                }
                let Some(search) = self.current_search.as_mut() else {
                    return;
                };
                if search.query != query {
                    return;
                }
                let desired = instant.clone();
                if search.instant == desired {
                    return;
                }
                search.instant = desired;
                let updated = search.clone();
                self.push_update(ViewUpdate::Search(updated));
            }
        }
    }

    /// 初始化完成：装配持久化写任务、周期刷新、真实数据与首次显示/恢复错误清理。
    fn handle_init_ready(&mut self, payload: InitReadyPayload, shell: &mut dyn HostShell) {
        let InitReadyPayload {
            storage,
            index,
            engine,
            state,
            report,
            parse_warning,
        } = payload;
        let index_count = report.entry_count;
        self.storage = Some(storage);
        self.index = Some(index);
        self.engine = Some(Arc::new(RwLock::new(engine)));
        self.state = state;
        self.index_report = Some(report);
        self.ready = true;
        self.initializing = false;
        {
            let mut runtime = self
                .alias_runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            runtime.set_custom_entries(&self.custom_entries);
            runtime.baseline = self.state.aliases.clone();
            runtime.pending.clear();
        }
        if self.startup_error_shown {
            self.startup_error_shown = false;
            self.push_update(ViewUpdate::ClearError);
        }
        self.spawn_persist_writer();
        self.reload_plugin_commands();
        if self.show_when_ready
            && !shell.status().visible
            && let Err(error) = shell.show()
        {
            self.emit_error(
                HOST_WINDOW_ERROR_ID,
                Some("启动器窗口"),
                format!("显示启动器窗口失败：{error}"),
            );
        }
        self.refresh_visible
            .store(shell.status().visible, Ordering::SeqCst);
        self.spawn_refresh_loop();
        self.spawn_diagnostic(
            DiagnosticLevel::Info,
            if parse_warning {
                "session-ready-default-state"
            } else {
                "session-ready"
            },
            vec![DiagnosticField::count("result_count", index_count)],
        );
    }

    /// 后台刷新完成：更新目录、图标缓存、搜索索引并保持当前查询与选中稳定 ID。
    fn handle_refresh_finished(
        &mut self,
        source: RefreshSource,
        result: Result<RefreshReport, IndexError>,
    ) {
        match result {
            Ok(report) => {
                // 以当前索引快照为准对账，报告中的删除/更新仅在条目仍不存在/仍存在时
                // 才清理状态或图标缓存，避免迟到报告或并发重新加入被旧增量覆盖。
                let entries_snapshot = if let Some(index) = self.index.clone() {
                    let guard = index
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard
                        .entries()
                        .filter(|entry| !entry_ignored(entry, &self.ignore_patterns))
                        .cloned()
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let present_ids: HashSet<String> = entries_snapshot
                    .iter()
                    .map(|entry| format!("app:{}", entry.id().as_str()))
                    .collect();
                let removed_ids: Vec<String> = report
                    .removed
                    .iter()
                    .map(|id| format!("app:{}", id.as_str()))
                    .filter(|id| !present_ids.contains(id))
                    .collect();
                let updated_ids: Vec<String> = report
                    .updated
                    .iter()
                    .map(|id| format!("app:{}", id.as_str()))
                    .filter(|id| present_ids.contains(id))
                    .collect();
                let mut state_changed = false;
                if !removed_ids.is_empty() {
                    let refs: Vec<&str> = removed_ids.iter().map(String::as_str).collect();
                    state_changed |= self.state.remove_items(refs);
                    for id in &removed_ids {
                        self.catalog.remove(id);
                        self.loaded_icons.remove(id);
                        self.icon_requested.remove(id);
                        self.icon_failed.remove(id);
                    }
                }
                for id in &updated_ids {
                    self.loaded_icons.remove(id);
                    self.icon_requested.remove(id);
                    self.icon_failed.remove(id);
                }
                if state_changed {
                    self.persist_state();
                }
                if let Some(engine) = &self.engine {
                    let mut guard = engine
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.replace_apps(entries_snapshot.iter());
                }
                self.rebuild_catalog();
                if let Some(search) = self.current_search.as_mut() {
                    let removed_refs: Vec<&str> = removed_ids.iter().map(String::as_str).collect();
                    if !removed_refs.is_empty() {
                        search
                            .results
                            .retain(|hit| !removed_refs.contains(&hit.item.id.as_str()));
                        search
                            .matches
                            .retain(|item| !removed_refs.contains(&item.id.as_str()));
                    }
                    patch_search_icons(search, &self.catalog);
                }
                self.rebuild_and_push_data();
                if self.current_query.trim().is_empty() {
                    if let Some(search) = self.current_search.take() {
                        self.push_update(ViewUpdate::Search(search));
                    }
                } else {
                    let query = self.current_query.clone();
                    self.start_search(&query);
                }
                if matches!(source, RefreshSource::User { .. }) {
                    self.push_update(ViewUpdate::ClearError);
                }
                self.spawn_diagnostic(
                    DiagnosticLevel::Info,
                    "index-refreshed",
                    vec![DiagnosticField::count("result_count", self.catalog.len())],
                );
            }
            Err(error) => {
                self.spawn_diagnostic(
                    DiagnosticLevel::Warn,
                    "index-refresh-failed",
                    vec![DiagnosticField::redacted("error")],
                );
                if let RefreshSource::User { failed_item_id } = source {
                    let (item_id, title) = match failed_item_id {
                        Some(item_id) => {
                            let title = self
                                .catalog
                                .get(item_id.as_str())
                                .map(|item| item.title.clone())
                                .unwrap_or_else(|| "应用索引".to_owned());
                            (item_id, title)
                        }
                        None => (INDEX_ERROR_ID.to_owned(), "应用索引".to_owned()),
                    };
                    self.emit_error(
                        &item_id,
                        Some(&title),
                        format!("重新扫描应用索引失败：{error}"),
                    );
                }
            }
        }
    }

    /// 设置或清除别名：先按设置页同规则校验冲突，再同步搜索、启动器状态与 settings.v1。
    pub(super) fn set_alias(&mut self, item_id: &str, alias: Option<&str>) -> Result<(), String> {
        if is_ephemeral_match_action_id(item_id) {
            return Err("临时入口不支持设置别名".to_owned());
        }
        if !self.ready {
            return Err("应用索引尚未就绪".to_owned());
        }
        let Some(engine) = self.engine.clone() else {
            return Err("应用索引尚未就绪".to_owned());
        };
        let normalized = normalize_alias_input(alias.unwrap_or(""))?;
        let observed_alias_revision = self
            .integration
            .as_live_plugins()
            .and_then(|live| live.settings_service())
            .map(|service| service.alias_revision())
            .unwrap_or(0);
        let mut next_state = self.state.clone();
        let changed = next_state.set_alias_checked(item_id, normalized.as_deref())?;
        let _ = engine;
        if changed {
            let (edit_id, materialized) = {
                let mut runtime = self
                    .alias_runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                runtime.set_custom_entries(&self.custom_entries);
                let edit_id = runtime.push_edit(
                    item_id.to_owned(),
                    normalized.clone(),
                    observed_alias_revision,
                );
                (edit_id, runtime.materialized())
            };
            if !self.set_internal_aliases(materialized, true) {
                self.alias_runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove_edit(edit_id);
                return Err("别名未能应用到搜索引擎".to_owned());
            }
            // 写线程落盘时从共享协调器生成字段合并快照与待确认编辑列表。
            self.persist_state();
        } else {
            // 别名显示映射与当前查询命中高亮都依赖最新数据快照，一次本地校验未变更时仍保持刷新。
            self.rebuild_and_push_data();
            if !self.current_query.trim().is_empty() {
                let query = self.current_query.clone();
                self.start_search(&query);
            }
        }
        Ok(())
    }

    /// 按真实窗口或测试外壳状态切换周期索引刷新；只在可见性变化时唤醒任务。
    ///
    /// 隐藏期间刷新任务等待 Notify 而不跑定时器；重新可见时立即执行一次增量刷新，
    /// 再回到可见期周期。调用方必须在窗口驱动完成后用真实窗口存在状态调用本方法，
    /// 避免主线程休眠到 300 秒兜底才恢复可见窗口刷新。
    pub(super) fn set_refresh_visible(&mut self, visible: bool) {
        if self.refresh_visible.load(Ordering::SeqCst) != visible {
            self.refresh_visible.store(visible, Ordering::SeqCst);
            self.refresh_wake.notify_one();
        }
    }

    /// 每次主线程 tick 同步平台热键状态；冲突/不可用只提示一次，恢复后清除对应错误卡。
    ///
    /// 测试外壳与真实平台都提供逻辑可见性；真实桌面会话在 tick 末尾还会用实际
    /// GPUI 窗口存在状态覆盖刷新可见性，保证隐藏暂停、显示立即补刷新语义。
    pub(super) fn sync_session_state(&mut self, shell: &mut dyn HostShell) {
        let status = shell.status();
        self.set_refresh_visible(status.visible);
        let shortcut = status.shortcut;
        match shortcut.state {
            HotkeyState::Conflict | HotkeyState::Unavailable => {
                let reason = shortcut
                    .reason
                    .unwrap_or_else(|| "系统未说明原因".to_owned());
                let key = format!("{:?}:{}:{reason}", shortcut.state, shortcut.requested);
                if self.last_hotkey_key.as_deref() != Some(key.as_str()) {
                    self.last_hotkey_key = Some(key);
                    self.hotkey_error_active = true;
                    let suggestions = if shortcut.suggestions.is_empty() {
                        "无".to_owned()
                    } else {
                        shortcut.suggestions.join("、")
                    };
                    self.emit_error(
                        HOTKEY_ERROR_ID,
                        Some("全局快捷键"),
                        format!(
                            "{} 无法注册：{reason}；可改用：{}；备用入口：{}",
                            shortcut.requested,
                            suggestions,
                            status.fallback_entries.join("、")
                        ),
                    );
                }
            }
            HotkeyState::Active => {
                if self.hotkey_error_active {
                    self.hotkey_error_active = false;
                    if self.current_error_item.as_deref() == Some(HOTKEY_ERROR_ID) {
                        self.push_update(ViewUpdate::ClearError);
                    }
                }
                self.last_hotkey_key = None;
            }
            HotkeyState::Inactive => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use crate::launcher::{InstantCallback, LauncherHistoryEvent, PluginCallCallback};
    use runba_contracts::{CommandId, CommandMode, PluginId, PluginRef};
    use runba_infrastructure::{IsolatedWorkspace, StorageEnvironment};
    use runba_platform::{HotkeyState, HotkeyStatus, TrayStatus};

    use super::*;
    use crate::launcher::integration::NoPlugins;
    use crate::{BootOptions, DesktopHost};

    /// 与 P02 已验收资产一致的 PNG 字节；只写入隔离临时目录验证懒图标缓存。
    const TEST_ICON_PNG: &[u8] =
        include_bytes!("../../../launcher-view/assets/icons/calculator.png");

    /// 临时隔离根，测试结束自动删除 SQLite、索引快照与图标缓存，不触碰真实用户目录。
    struct TestRoot {
        workspace: IsolatedWorkspace,
        root: PathBuf,
    }

    impl TestRoot {
        /// 创建唯一临时目录并保留根路径给测试构造隔离应用来源。
        fn new(label: &str) -> Self {
            let workspace = IsolatedWorkspace::create(label).expect("创建隔离工作区");
            let root = workspace.root().to_path_buf();
            Self { workspace, root }
        }
    }

    impl Drop for TestRoot {
        /// 子测试进程全部退出后幂等清理；清理失败不覆盖主断言结果。
        fn drop(&mut self) {
            let _ = self.workspace.cleanup();
        }
    }

    /// 记录调用顺序的假平台外壳；不创建真实窗口/热键，只验证后端的状态转换。
    struct FakeShell {
        status: SessionStatus,
        shows: usize,
        hides: usize,
        hides_for_launch: usize,
        quits: usize,
        rebound: Vec<String>,
    }

    impl FakeShell {
        /// 构造初始隐藏、快捷键生效的测试用状态快照。
        fn new() -> Self {
            Self {
                status: SessionStatus {
                    running: true,
                    pid: 1,
                    profile: "test".to_owned(),
                    version: "1.0.0".to_owned(),
                    visible: false,
                    shortcut: HotkeyStatus::active("Alt+Space"),
                    tray: TrayStatus::unavailable("private desktop"),
                    fallback_entries: SessionStatus::fallback_entries(),
                    last_placement: None,
                    visible_rect: None,
                    last_focus_restore: None,
                },
                shows: 0,
                hides: 0,
                hides_for_launch: 0,
                quits: 0,
                rebound: Vec::new(),
            }
        }
    }

    impl HostShell for FakeShell {
        /// 模拟平台显示窗口并更新逻辑可见性，供初始化/恢复路径断言。
        fn show(&mut self) -> Result<(), String> {
            self.shows += 1;
            self.status.visible = true;
            Ok(())
        }

        /// 模拟普通隐藏并记录调用。
        fn hide(&mut self) -> Result<(), String> {
            self.hides += 1;
            self.status.visible = false;
            Ok(())
        }

        /// 单独记录启动成功隐藏，验证没有走会抢回焦点的普通 hide。
        fn hide_for_launch(&mut self) -> Result<(), String> {
            self.hides_for_launch += 1;
            self.status.visible = false;
            Ok(())
        }

        /// 记录视图退出请求，实际资源由宿主关闭流程验证。
        fn request_quit(&mut self) {
            self.quits += 1;
        }

        /// 返回最新状态快照供后端同步热键提示。
        fn status(&self) -> SessionStatus {
            self.status.clone()
        }

        /// 模拟平台事务改键成功，并更新状态中的生效快捷键。
        fn rebind(&mut self, shortcut: &str) -> Result<SessionStatus, String> {
            self.rebound.push(shortcut.to_owned());
            self.status.shortcut = HotkeyStatus::active(shortcut);
            Ok(self.status.clone())
        }
    }

    /// 排空后台消息直到条件满足或超时；把真实异步任务结果送回后端主线程逻辑。
    fn pump_until(
        backend: &mut LauncherBackend,
        shell: &mut FakeShell,
        timeout: Duration,
        mut condition: impl FnMut(&LauncherBackend) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let messages = backend.take_messages();
            for message in messages {
                backend.handle_message(message, shell);
            }
            if condition(backend) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 跨平台测试应用夹具：启动目标用于断言/模拟失效，入口文件用于删除或刷新观察；
    /// Unix 夹具额外携带 marker 路径，用来验证目标确实被执行而非只返回 spawn 成功。
    struct AppFixture {
        launch_target: PathBuf,
        entry_path: PathBuf,
        marker_path: Option<PathBuf>,
    }

    /// 构造最小合法 Windows .lnk；带图标路径与结构化参数，验证真实 P07 发现/图标/启动。
    #[cfg(windows)]
    fn write_lnk(directory: &Path, stem: &str, target: &Path, args: &str, icon: &Path) -> PathBuf {
        let target = target.to_string_lossy().into_owned();
        let icon = icon.to_string_lossy().into_owned();
        let flags = 0x0000_0002u32 | 0x0000_0080u32 | 0x0000_0020u32 | 0x0000_0040u32;
        let mut header = vec![0u8; 0x4C];
        header[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        header[4..20].copy_from_slice(&[
            0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x46,
        ]);
        header[20..24].copy_from_slice(&flags.to_le_bytes());
        let mut info = vec![0u8; 0x24];
        let mut data = Vec::new();
        for unit in target.encode_utf16() {
            data.extend_from_slice(&unit.to_le_bytes());
        }
        data.extend_from_slice(&0u16.to_le_bytes());
        let suffix_offset = 0x24u32 + data.len() as u32;
        data.extend_from_slice(&0u16.to_le_bytes());
        let info_size = (0x24 + data.len()) as u32;
        info[0..4].copy_from_slice(&info_size.to_le_bytes());
        info[4..8].copy_from_slice(&0x24u32.to_le_bytes());
        info[8..12].copy_from_slice(&1u32.to_le_bytes());
        info[16..20].copy_from_slice(&0x24u32.to_le_bytes());
        info[24..28].copy_from_slice(&suffix_offset.to_le_bytes());
        info[28..32].copy_from_slice(&0x24u32.to_le_bytes());
        info[32..36].copy_from_slice(&suffix_offset.to_le_bytes());
        info.extend_from_slice(&data);
        let mut strings = Vec::new();
        let mut push_string = |value: &str| {
            let units: Vec<u16> = value.encode_utf16().collect();
            strings.extend_from_slice(&(units.len() as u16).to_le_bytes());
            for unit in units {
                strings.extend_from_slice(&unit.to_le_bytes());
            }
        };
        push_string(args);
        push_string(&icon);
        let mut bytes = header;
        bytes.extend_from_slice(&info);
        bytes.extend_from_slice(&strings);
        let path = directory.join(format!("{stem}.lnk"));
        fs::write(&path, bytes).expect("写入隔离快捷方式");
        path
    }

    /// 复用当前测试可执行文件创建 Windows 临时目标；硬链接失败时退回复制，不碰真实程序。
    #[cfg(windows)]
    fn link_or_copy(source: &Path, destination: &Path) -> Result<(), String> {
        if fs::hard_link(source, destination).is_err() {
            fs::copy(source, destination).map_err(|error| format!("复制测试目标失败：{error}"))?;
        }
        Ok(())
    }

    /// 用单引号包裹 shell 参数，避免隔离根含引号或空格时命令拼接错误。
    #[cfg(unix)]
    fn shell_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }

    /// 写入只记录 marker 后退出的可执行 shell 夹具。
    ///
    /// Unix 夹具不再复制当前 libtest 二进制：macOS `.app` 经 `open -na` 启动时
    /// 不会携带 `--list` 等测试参数，直接执行测试二进制会递归运行整套测试；
    /// 独立脚本先写临时文件再原子改名，避免测试在重定向初创空文件时读到半成品。
    #[cfg(unix)]
    fn write_fixture_script(path: &Path, marker: &Path) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;

        let mut temp_marker_path = marker.as_os_str().to_os_string();
        temp_marker_path.push(".tmp");
        let temp_marker = shell_quote(&temp_marker_path.to_string_lossy());
        let marker = shell_quote(&marker.to_string_lossy());
        let script = format!(
            "#!/bin/sh\ntmp={temp_marker}\nprintf 'runba-p23-fixture' > \"$tmp\" && mv -f \"$tmp\" {marker}\nexit 0\n"
        );
        fs::write(path, script).map_err(|error| format!("写入测试夹具脚本失败：{error}"))?;
        let metadata =
            fs::metadata(path).map_err(|error| format!("读取夹具脚本权限失败：{error}"))?;
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions)
            .map_err(|error| format!("设置夹具脚本执行权限失败：{error}"))
    }

    /// 等待 Unix 夹具脚本写出完整 marker，确认目标真实执行；容忍旧脚本或调度
    /// 间隙导致的空/半成品文件，必须读到完整内容才算通过。
    fn wait_for_fixture_marker(fixture: &AppFixture) {
        let Some(marker) = &fixture.marker_path else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if marker.is_file()
                && fs::read_to_string(marker).is_ok_and(|contents| contents == "runba-p23-fixture")
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "应用夹具未真正执行或 marker 内容不完整：{}",
                marker.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// 在隔离应用目录创建当前平台可被 P07 真实发现的测试应用夹具。
    ///
    /// Windows 写 `.lnk`，Linux 写带绝对 Exec/Icon 的 `.desktop`，macOS 创建最小 `.app`
    /// 包；Unix 启动目标改用只写 marker 的独立脚本而非 libtest 测试二进制，避免
    /// macOS `open -na` 无参数执行测试程序时递归跑测试套件，并让启动测试等待真实执行。
    fn create_app_fixture(
        apps: &Path,
        root: &Path,
        stem: &str,
        title: &str,
        args: &str,
        icon: &Path,
    ) -> AppFixture {
        #[cfg(windows)]
        let source = std::env::current_exe().expect("当前测试程序");
        #[cfg(windows)]
        {
            let launch_target = root.join(format!("{stem}.exe"));
            link_or_copy(&source, &launch_target).expect("创建临时目标可执行文件");
            let entry_path = write_lnk(apps, title, &launch_target, args, icon);
            AppFixture {
                launch_target,
                entry_path,
                marker_path: None,
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let marker_path = root.join(format!("{stem}.ran"));
            let launch_target = root.join(format!("{title}.exe"));
            write_fixture_script(&launch_target, &marker_path).expect("创建临时夹具脚本");
            let entry_path = apps.join(format!("{}.desktop", title.replace(' ', "-")));
            let quoted = launch_target.to_string_lossy().replace('"', "\\\"");
            let content = format!(
                "[Desktop Entry]\nType=Application\nName={title}\nExec=\"{quoted}\" {args}\nIcon={}\nTerminal=false\n",
                icon.display()
            );
            fs::write(&entry_path, content).expect("写入隔离 desktop 条");
            AppFixture {
                launch_target,
                entry_path,
                marker_path: Some(marker_path),
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = args;
            let marker_path = root.join(format!("{stem}.ran"));
            let bundle = apps.join(format!("{stem}.app"));
            let macos_dir = bundle.join("Contents").join("MacOS");
            let resources = bundle.join("Contents").join("Resources");
            fs::create_dir_all(&macos_dir).expect("创建 app bundle MacOS 目录");
            fs::create_dir_all(&resources).expect("创建 app bundle Resources 目录");
            let executable = macos_dir.join("runba-fixture");
            write_fixture_script(&executable, &marker_path)
                .expect("创建 app bundle 可执行夹具脚本");
            fs::copy(icon, resources.join("AppIcon.png")).expect("写入 app bundle 图标");
            let xml_title = title
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let plist = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n\
                 <key>CFBundleDisplayName</key><string>{xml_title}</string>\n\
                 <key>CFBundleName</key><string>{xml_title}</string>\n\
                 <key>CFBundleExecutable</key><string>runba-fixture</string>\n\
                 <key>CFBundleIdentifier</key><string>dev.runba.fixture.{}</string>\n\
                 <key>CFBundlePackageType</key><string>APPL</string>\n\
                 <key>CFBundleShortVersionString</key><string>1.0.0</string>\n\
                 </dict></plist>\n",
                stem.replace(' ', ".")
            );
            fs::write(bundle.join("Contents").join("Info.plist"), plist)
                .expect("写入 app bundle Info.plist");
            AppFixture {
                launch_target: bundle.clone(),
                entry_path: bundle,
                marker_path: Some(marker_path),
            }
        }
    }

    /// 删除夹具的启动目标以模拟应用被移除；macOS 需删除整个 app bundle 目录。
    fn remove_fixture_path(path: &Path) -> std::io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            if path.is_dir() {
                return fs::remove_dir_all(path);
            }
        }
        fs::remove_file(path)
    }

    /// 创建共享宿主上的后端实例；使用指定应用目录和长刷新周期避免干扰显式断言。
    fn start_backend(host: &DesktopHost, paths: StoragePaths, apps: PathBuf) -> LauncherBackend {
        let handle = host.runtime_handle().expect("共享运行时句柄");
        LauncherBackend::new(
            handle,
            paths,
            IndexConfig::only_directories([apps]),
            Duration::from_secs(60),
            true,
            Arc::new(NoPlugins),
        )
    }

    /// 关闭并 flush 一个后端宿主，确保 SQLite/索引写完后重新创建下一个实例。
    fn stop_backend(mut backend: LauncherBackend, mut host: DesktopHost) {
        backend.cancel_work();
        backend.flush_persistence();
        drop(backend);
        let shutdown = host.shutdown();
        assert!(shutdown.is_ok(), "宿主有序退出失败");
    }

    /// 用单帧 PNG 包装成最小 ICO，供后端隔离回归覆盖 `.ico` 解码与异步回填。
    #[cfg(windows)]
    fn ico_from_png(png: &[u8]) -> Vec<u8> {
        let mut ico = vec![0u8, 0, 1, 0, 1, 0];
        let mut entry = [0u8; 16];
        entry[6..8].copy_from_slice(&32u16.to_le_bytes());
        entry[8..12].copy_from_slice(&(png.len() as u32).to_le_bytes());
        entry[12..16].copy_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(&entry);
        ico.extend_from_slice(png);
        ico
    }

    /// 暂时失败的图标不能被永久当作占位：修复来源后再次搜索应重新请求成功；
    /// 同时验证无对应代次的旧异步结果即使携带图标也不会覆盖当前结果。
    #[cfg(windows)]
    #[test]
    fn transient_icon_failure_retries_and_stale_generation_is_ignored() {
        let root = TestRoot::new("p25-icons-retry-stale");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let icon_file = root.root.join("retry.png");
        fs::write(&icon_file, b"not-a-png").expect("写入损坏图标源");
        let fixture = create_app_fixture(
            &apps,
            &root.root,
            "Retry Tool",
            "Retry Tool",
            "--list",
            &icon_file,
        );
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths, apps);
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
        ));
        let item_id = backend
            .catalog()
            .iter()
            .find(|(_, item)| item.title == "Retry Tool")
            .map(|(id, _)| id.clone())
            .expect("应用已发现");
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(10),
                |backend| backend.icon_requested.is_empty()
                    && backend.icon_failed.contains(&item_id)
                    && matches!(
                        backend.catalog().get(&item_id).map(|item| &item.icon),
                        Some(IconSpec::Named(name)) if name == "file"
                    )
            ),
            "首次失败应进入重试集合且仍显示兜底"
        );
        fs::write(&icon_file, TEST_ICON_PNG).expect("修复图标源");
        backend.handle_message(UiMessage::RetryFailedIcons, &mut shell);
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(10),
                |backend| matches!(
                    backend.catalog().get(&item_id).map(|item| &item.icon),
                    Some(IconSpec::Png(bytes)) if bytes.as_ref() == TEST_ICON_PNG
                )
            ),
            "周期重试唤醒后必须重新请求并拿到真实图标"
        );
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "retry".to_owned(),
            },
            &mut shell,
        );
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(10),
                |backend| {
                    backend.current_search().is_some_and(|search| {
                    search.results.iter().any(|hit| {
                        hit.item.id == item_id
                            && matches!(&hit.item.icon, IconSpec::Png(bytes) if bytes.as_ref() == TEST_ICON_PNG)
                    })
                })
                }
            ),
            "重试成功后搜索结果也必须拿到真实图标"
        );
        // 迟到旧代次（错误代次）即使携带另一张图也不能覆盖当前真实图标。
        backend.handle_message(
            UiMessage::IconLoaded {
                item_id: item_id.clone(),
                icon: Some(IconSpec::Png(
                    include_bytes!("../../../launcher-view/assets/icons/chrome.png")
                        .to_vec()
                        .into(),
                )),
                generation: 0,
            },
            &mut shell,
        );
        backend.handle_message(
            UiMessage::IconLoaded {
                item_id: item_id.clone(),
                icon: None,
                generation: 0,
            },
            &mut shell,
        );
        assert!(
            matches!(
                backend.catalog().get(&item_id).map(|item| &item.icon),
                Some(IconSpec::Png(bytes)) if bytes.as_ref() == TEST_ICON_PNG
            ),
            "无匹配代次的迟到消息不得覆盖图标"
        );
        let _ = fixture;
        stop_backend(backend, host);
    }

    /// 手动重新扫描即使索引条目没有变化，也必须清除此前图标失败的在途标记并
    /// 重新请求成功，不能继续停留在通用占位直到重启。
    #[cfg(windows)]
    #[test]
    fn manual_rescan_retries_failed_icon_without_entry_changes() {
        let root = TestRoot::new("p25-icons-rescan-retry");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let icon_file = root.root.join("rescan.png");
        fs::write(&icon_file, b"bad").expect("写入损坏图标源");
        let fixture = create_app_fixture(
            &apps,
            &root.root,
            "Rescan Tool",
            "Rescan Tool",
            "--list",
            &icon_file,
        );
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths, apps);
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
        ));
        let item_id = backend
            .catalog()
            .iter()
            .find(|(_, item)| item.title == "Rescan Tool")
            .map(|(id, _)| id.clone())
            .expect("应用已发现");
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.icon_requested.is_empty() && backend.icon_failed.contains(&item_id)
        ));
        fs::write(&icon_file, TEST_ICON_PNG).expect("修复图标源");
        backend.handle_event(
            LauncherEvent::RescanRequested {
                failed_item_id: None,
            },
            &mut shell,
        );
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(10),
                |backend| matches!(
                    backend.catalog().get(&item_id).map(|item| &item.icon),
                    Some(IconSpec::Png(bytes)) if bytes.as_ref() == TEST_ICON_PNG
                )
            ),
            "无条目变化的手动重扫仍应重试图标"
        );
        let _ = fixture;
        stop_backend(backend, host);
    }

    /// `.ico` 图标来源必须在后台解码为 PNG，并通过 IconLoaded 同时更新目录与
    /// 当前搜索结果；验证异步回调不会让搜索网格继续停留在通用文件占位。
    #[cfg(windows)]
    #[test]
    fn ico_shortcut_icon_arrives_async_in_catalog_and_search() {
        let root = TestRoot::new("p25-icons-ico-async");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let ico = ico_from_png(TEST_ICON_PNG);
        let icon_file = root.root.join("real.ico");
        fs::write(&icon_file, ico).expect("写入隔离 ICO");
        let fixture = create_app_fixture(
            &apps, &root.root, "Ico Tool", "Ico Tool", "--list", &icon_file,
        );
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths, apps);
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
        ));
        let item_id = backend
            .catalog()
            .iter()
            .find(|(_, item)| item.title == "Ico Tool")
            .map(|(id, _)| id.clone())
            .expect("应用已发现");
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend
                .catalog()
                .get(&item_id)
                .is_some_and(|item| matches!(item.icon, IconSpec::Png(_)))
        ));
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "ico".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.current_search().is_some_and(|search| {
                search.query == "ico"
                    && search.results.iter().any(|hit| {
                        hit.item.id == item_id && matches!(hit.item.icon, IconSpec::Png(_))
                    })
            })
        ));
        let _ = fixture;
        stop_backend(backend, host);
    }

    /// 真实 P06/P07/P08/P09 数据链路：索引/懒图标、查询取消、别名/固定/历史跨重启、
    /// 启动成功无焦点恢复隐藏、失败错误卡与失效重扫清理。
    #[test]
    fn real_backend_index_search_persist_launch_failure_rescan() {
        let root = TestRoot::new("p10-backend-real");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let icon_file = root.root.join("demo-icon.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标");
        let fixture = create_app_fixture(
            &apps,
            &root.root,
            "Demo Tool",
            "Demo Tool",
            "--list",
            &icon_file,
        );
        let target = fixture.launch_target.clone();

        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths.clone(), apps.clone());
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(10),
                |backend| { backend.ready() }
            ),
            "真实后端初始化超时"
        );
        assert_eq!(backend.index_report().map(|r| r.entry_count), Some(1));
        assert!(shell.shows >= 1, "初始化完成后应显示窗口");
        let (item_id, item) = backend
            .catalog()
            .iter()
            .next()
            .map(|(id, item)| (id.clone(), item.clone()))
            .expect("真实索引应包含临时应用");
        assert_eq!(item.title, "Demo Tool");
        assert_eq!(
            item.target.as_deref(),
            Some(target.to_string_lossy().as_ref())
        );
        assert!(backend.catalog().len() == 1);
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(10),
                |backend| {
                    matches!(
                        backend.catalog().get(&item_id).map(|item| &item.icon),
                        Some(IconSpec::Png(_))
                    )
                }
            ),
            "懒图标应在显示后加载为真实 PNG 字节"
        );
        assert!(
            paths.icon_cache_dir().is_dir(),
            "P07 应写入隔离图标缓存目录"
        );

        backend.handle_event(
            LauncherEvent::PinChanged {
                item: item.clone(),
                pinned: true,
            },
            &mut shell,
        );
        assert_eq!(backend.state().pinned_ids, vec![item_id.clone()]);
        backend.handle_event(
            LauncherEvent::SetAlias {
                item_id: item_id.clone(),
                alias: Some("demo".to_owned()),
            },
            &mut shell,
        );
        assert_eq!(
            backend.state().aliases.get(&item_id).map(String::as_str),
            Some("demo")
        );
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "demo".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend
                .current_search()
                .is_some_and(|search| search.query == "demo")
        ));
        let outcome = backend.current_search().expect("搜索结果已回填").clone();
        assert_eq!(
            outcome.results.first().map(|hit| hit.item.id.as_str()),
            Some(item_id.as_str())
        );
        // 快速连续提交两个查询：旧代次结果必须被取消/丢弃，最终界面仍对应新查询。
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "zzzz".to_owned(),
            },
            &mut shell,
        );
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "demo".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend
                .current_search()
                .is_some_and(|search| search.query == "demo" && !search.results.is_empty())
        ));

        stop_backend(backend, host);

        // 重新启动同一隔离存储：固定项、别名、搜索排序在重启后保留。
        let host = DesktopHost::boot(BootOptions::default()).expect("重启共享宿主");
        let mut backend = start_backend(&host, paths.clone(), apps.clone());
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| { backend.ready() }
        ));
        assert_eq!(backend.state().pinned_ids, vec![item_id.clone()]);
        assert_eq!(
            backend.state().aliases.get(&item_id).map(String::as_str),
            Some("demo")
        );
        assert!(!backend.state().is_first_run());
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "demo".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend
                .current_search()
                .is_some_and(|search| search.query == "demo" && !search.results.is_empty())
        ));
        let _ = backend.take_view_updates();
        backend.handle_event(LauncherEvent::Execute { item: item.clone() }, &mut shell);
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(10),
                |backend| {
                    !backend.launch_inflight
                        && backend.state().recent_ids.first().map(String::as_str)
                            == Some(item_id.as_str())
                }
            ),
            "真实临时应用启动成功并记录历史超时"
        );
        wait_for_fixture_marker(&fixture);
        assert_eq!(shell.hides_for_launch, 1, "启动成功必须无焦点恢复隐藏");
        assert_eq!(shell.hides, 0, "启动成功不应走普通 hide 抢回焦点");
        assert_eq!(
            backend
                .state()
                .history
                .last()
                .and_then(|event| event.query.as_deref()),
            Some("demo")
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend
                .current_search()
                .is_some_and(|search| search.query == "demo" && !search.results.is_empty())
        ));
        stop_backend(backend, host);

        // 再次重启验证最近使用与查询历史已持久化，然后验证失败与重扫恢复。
        let host = DesktopHost::boot(BootOptions::default()).expect("二次重启共享宿主");
        let mut backend = start_backend(&host, paths.clone(), apps.clone());
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| { backend.ready() }
        ));
        assert_eq!(
            backend.state().recent_ids.first().map(String::as_str),
            Some(item_id.as_str())
        );
        assert!(
            backend
                .state()
                .history
                .iter()
                .any(|event| { event.id == item_id && event.query.as_deref() == Some("demo") })
        );
        let _ = backend.take_view_updates();
        remove_fixture_path(&target).expect("移除临时目标模拟失效应用");
        backend.handle_event(LauncherEvent::Execute { item: item.clone() }, &mut shell);
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| !backend.launch_inflight
        ));
        let updates = backend.take_view_updates();
        assert!(
            updates.iter().any(|update| matches!(
                update,
                ViewUpdate::Error { item_id: error_id, reason, .. }
                    if error_id == &item.id && !reason.is_empty()
            )),
            "启动失败必须保留错误卡原因: {}",
            updates.len()
        );
        assert_eq!(shell.hides_for_launch, 1, "失败不得隐藏启动器");
        let refresh_baseline = backend.applied_refresh_sequence();
        backend.handle_event(
            LauncherEvent::RescanRequested {
                failed_item_id: Some(item_id.clone()),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| {
                backend.applied_refresh_sequence() > refresh_baseline
                    && backend.index.as_ref().is_some_and(|index| {
                        index.lock().unwrap_or_else(|p| p.into_inner()).is_empty()
                    })
                    && !backend.catalog().contains_key(&item_id)
            }
        ));
        assert!(!backend.catalog().contains_key(&item_id));
        assert!(backend.state().recent_ids.is_empty());
        assert!(backend.state().pinned_ids.is_empty());
        let updates = backend.take_view_updates();
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, ViewUpdate::Data(_)))
        );
        stop_backend(backend, host);
    }

    /// P25g 真实后端闭环：固定重排保留隐藏项、别名冲突保持旧值并同步设置快照、重启保持且设置整组互换生效。
    #[test]
    fn grid_reorder_alias_conflict_settings_sync_and_restart() {
        let root = TestRoot::new("p10-grid-manage");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let icon_file = root.root.join("grid-icon.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标");
        let alpha = create_app_fixture(
            &apps,
            &root.root,
            "Alpha Grid",
            "Alpha Grid",
            "--alpha",
            &icon_file,
        );
        let beta = create_app_fixture(
            &apps,
            &root.root,
            "Beta Grid",
            "Beta Grid",
            "--beta",
            &icon_file,
        );
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths.clone(), apps.clone());
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready() && backend.catalog().len() == 2
        ));
        let mut items: Vec<_> = backend.catalog().values().cloned().collect();
        items.sort_by(|left, right| left.title.cmp(&right.title));
        let (alpha_item, beta_item) = (items[0].clone(), items[1].clone());
        assert_eq!(alpha_item.title, "Alpha Grid");
        assert_eq!(beta_item.title, "Beta Grid");
        let (alpha_id, beta_id) = (alpha_item.id.clone(), beta_item.id.clone());

        // 固定两个真实条目后插入一个目录中不存在的隐藏固定 ID，可见重排不能把它丢掉。
        backend.handle_event(
            LauncherEvent::PinChanged {
                item: alpha_item,
                pinned: true,
            },
            &mut shell,
        );
        backend.handle_event(
            LauncherEvent::PinChanged {
                item: beta_item,
                pinned: true,
            },
            &mut shell,
        );
        assert_eq!(
            backend.state().pinned_ids,
            vec![alpha_id.clone(), beta_id.clone()]
        );
        backend
            .state
            .pinned_ids
            .insert(1, "plugin:hidden:cmd".to_owned());
        backend.handle_event(
            LauncherEvent::ReorderPinned {
                ordered_ids: vec![beta_id.clone(), alpha_id.clone()],
            },
            &mut shell,
        );
        let expected_pinned = vec![
            beta_id.clone(),
            "plugin:hidden:cmd".to_owned(),
            alpha_id.clone(),
        ];
        assert_eq!(backend.state().pinned_ids, expected_pinned);
        // 重复 ID 批次整批拒绝，不产生半更新或重复条目。
        backend.handle_event(
            LauncherEvent::ReorderPinned {
                ordered_ids: vec![beta_id.clone(), beta_id.clone()],
            },
            &mut shell,
        );
        assert_eq!(backend.state().pinned_ids, expected_pinned);

        // 通过视图事件设置别名、触发冲突/非法输入；旧别名保持且设置页快照同步一致。
        backend.handle_event(
            LauncherEvent::SetAlias {
                item_id: alpha_id.clone(),
                alias: Some("demo".to_owned()),
            },
            &mut shell,
        );
        backend.handle_event(
            LauncherEvent::SetAlias {
                item_id: beta_id.clone(),
                alias: Some("later".to_owned()),
            },
            &mut shell,
        );
        backend.take_view_updates();
        backend.handle_event(
            LauncherEvent::SetAlias {
                item_id: beta_id.clone(),
                alias: Some("DEMO".to_owned()),
            },
            &mut shell,
        );
        let conflict_updates = backend.take_view_updates();
        assert!(conflict_updates.iter().any(|update| matches!(
            update,
            ViewUpdate::Error { item_id, reason, .. }
                if item_id == "host:alias" && reason.contains("已被占用")
        )));
        backend.handle_event(
            LauncherEvent::SetAlias {
                item_id: beta_id.clone(),
                alias: Some("two words".to_owned()),
            },
            &mut shell,
        );
        assert_eq!(
            backend.state().aliases.get(&beta_id).map(String::as_str),
            Some("later")
        );
        assert_eq!(
            backend.state().aliases.get(&alpha_id).map(String::as_str),
            Some("demo")
        );

        let storage = backend.storage.clone().expect("持久化存储已就绪");
        let handle = host.runtime_handle().expect("共享运行时");
        let expected_aliases = backend.state().aliases.clone();
        assert!(
            pump_until(&mut backend, &mut shell, Duration::from_secs(5), |_| {
                let launcher_raw = handle
                    .block_on(storage.settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY))
                    .ok()
                    .flatten();
                let settings_raw = handle
                    .block_on(storage.settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY))
                    .ok()
                    .flatten();
                let launcher_ok = launcher_raw
                    .and_then(|value| serde_json::from_value::<LauncherPersistedState>(value).ok())
                    .is_some_and(|state| {
                        state.pinned_ids == expected_pinned && state.aliases == expected_aliases
                    });
                let settings_ok = settings_raw
                    .and_then(|value| serde_json::from_value::<SettingsState>(value).ok())
                    .is_some_and(|settings| {
                        validate_state(&settings).is_ok()
                            && settings.custom.aliases.len() == 2
                            && settings.custom.aliases.iter().any(|binding| {
                                binding.item_id == alpha_id && binding.alias == "demo"
                            })
                            && settings.custom.aliases.iter().any(|binding| {
                                binding.item_id == beta_id && binding.alias == "later"
                            })
                    });
                launcher_ok && settings_ok
            }),
            "启动器状态与 settings.v1 别名应同步落盘"
        );

        stop_backend(backend, host);
        let _ = (alpha, beta);

        // 重启后按稳定 ID 恢复固定顺序（含隐藏项）与别名；设置页整组互换别名仍可生效。
        let host = DesktopHost::boot(BootOptions::default()).expect("重启共享宿主");
        let mut backend = start_backend(&host, paths.clone(), apps.clone());
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready() && backend.catalog().len() == 2
        ));
        assert_eq!(backend.state().pinned_ids, expected_pinned);
        assert_eq!(backend.state().aliases, expected_aliases);
        backend.apply_settings_aliases(&[
            AliasBinding {
                item_id: alpha_id.clone(),
                alias: "later".to_owned(),
            },
            AliasBinding {
                item_id: beta_id.clone(),
                alias: "demo".to_owned(),
            },
        ]);
        assert_eq!(
            backend.state().aliases.get(&alpha_id).map(String::as_str),
            Some("later")
        );
        assert_eq!(
            backend.state().aliases.get(&beta_id).map(String::as_str),
            Some("demo")
        );
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "later".to_owned(),
            },
            &mut shell,
        );
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(5),
                |backend| backend.current_search().is_some_and(|search| {
                    search.query == "later"
                        && search.results.first().map(|hit| hit.item.id.as_str())
                            == Some(alpha_id.as_str())
                })
            ),
            "互换后的别名应立即重排当前查询"
        );
        let before_invalid = backend.state().aliases.clone();
        backend.apply_settings_aliases(&[
            AliasBinding {
                item_id: alpha_id.clone(),
                alias: "same".to_owned(),
            },
            AliasBinding {
                item_id: beta_id.clone(),
                alias: "SAME".to_owned(),
            },
        ]);
        assert_eq!(backend.state().aliases, before_invalid);
        stop_backend(backend, host);
    }

    /// 设置页 Custom 别名候选应用与主窗口另一条目编辑交错：主窗待确认编辑
    /// 必须叠加在设置页新基线上，最终内存、搜索、settings.v1 与 launcher.state 一致。
    #[test]
    fn settings_alias_apply_preserves_pending_unrelated_main_edit() {
        let root = TestRoot::new("p25v8-alias-interleave");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建应用目录");
        let icon_file = root.root.join("alias-icon.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标");
        let alpha = create_app_fixture(
            &apps,
            &root.root,
            "Alpha Alias",
            "Alpha Alias",
            "--alpha",
            &icon_file,
        );
        let beta = create_app_fixture(
            &apps,
            &root.root,
            "Beta Alias",
            "Beta Alias",
            "--beta",
            &icon_file,
        );
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths.clone(), apps.clone());
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready() && backend.catalog().len() == 2
        ));
        let mut items: Vec<_> = backend.catalog().values().cloned().collect();
        items.sort_by(|left, right| left.title.cmp(&right.title));
        let (alpha_item, beta_item) = (items[0].clone(), items[1].clone());
        assert_eq!(alpha_item.title, "Alpha Alias");
        assert_eq!(beta_item.title, "Beta Alias");
        let (alpha_id, beta_id) = (alpha_item.id.clone(), beta_item.id.clone());

        // 先写入设置页已提交的基线快照并应用为协调器基线，再阻塞写任务模拟新候选在途。
        let storage = backend.storage.clone().expect("持久化存储已就绪");
        let handle = host.runtime_handle().expect("共享运行时");
        let mut baseline_settings = SettingsState::default();
        baseline_settings.custom.aliases = vec![AliasBinding {
            item_id: alpha_id.clone(),
            alias: "p25v8settings".to_owned(),
        }];
        handle
            .block_on(storage.settings_set(
                SETTINGS_NAMESPACE,
                SETTINGS_KEY,
                serde_json::to_value(&baseline_settings).expect("序列化设置基线"),
            ))
            .expect("写入设置基线");
        backend.apply_settings_aliases(&[AliasBinding {
            item_id: alpha_id.clone(),
            alias: "p25v8settings".to_owned(),
        }]);
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| {
                backend.state().aliases.get(&alpha_id).map(String::as_str) == Some("p25v8settings")
                    && backend
                        .alias_runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .pending
                        .is_empty()
            }
        ));
        let gate = Arc::new(PersistTestGate::new());
        backend
            .alias_runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .test_gate = Some(gate.clone());
        // 主窗口先提交另一条目的别名编辑，写任务被闸门阻塞时再应用设置页候选。
        backend
            .set_alias(&beta_id, Some("p25v8main"))
            .expect("主窗口别名编辑成功");
        assert!(gate.wait_entered(), "写任务应被闸门阻塞以形成确定交错");
        backend.apply_settings_aliases(&[AliasBinding {
            item_id: alpha_id.clone(),
            alias: "p25v8settings".to_owned(),
        }]);
        assert_eq!(
            backend.state().aliases.get(&alpha_id).map(String::as_str),
            Some("p25v8settings")
        );
        assert_eq!(
            backend.state().aliases.get(&beta_id).map(String::as_str),
            Some("p25v8main")
        );

        gate.release();
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(5),
                |backend| {
                    let launcher_raw = handle
                        .block_on(
                            storage.settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY),
                        )
                        .ok()
                        .flatten();
                    let settings_raw = handle
                        .block_on(storage.settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY))
                        .ok()
                        .flatten();
                    let launcher_ok = launcher_raw
                        .and_then(|value| {
                            serde_json::from_value::<LauncherPersistedState>(value).ok()
                        })
                        .is_some_and(|state| {
                            state.aliases.get(&alpha_id).map(String::as_str)
                                == Some("p25v8settings")
                                && state.aliases.get(&beta_id).map(String::as_str)
                                    == Some("p25v8main")
                        });
                    let settings_ok = settings_raw
                        .and_then(|value| serde_json::from_value::<SettingsState>(value).ok())
                        .is_some_and(|settings| {
                            validate_state(&settings).is_ok()
                                && settings.custom.aliases.iter().any(|binding| {
                                    binding.item_id == alpha_id && binding.alias == "p25v8settings"
                                })
                                && settings.custom.aliases.iter().any(|binding| {
                                    binding.item_id == beta_id && binding.alias == "p25v8main"
                                })
                        });
                    let pending_empty = backend
                        .alias_runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .pending
                        .is_empty();
                    launcher_ok && settings_ok && pending_empty
                }
            ),
            "设置页应用与主窗编辑应同时持久化并清空待确认队列"
        );
        // 搜索别名与视图别名映射也保留两条编辑。
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "p25v8settings".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend
                .current_search()
                .is_some_and(|search| { search.results.iter().any(|hit| hit.item.id == alpha_id) })
        ));
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "p25v8main".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend
                .current_search()
                .is_some_and(|search| { search.results.iter().any(|hit| hit.item.id == beta_id) })
        ));
        let data_aliases = backend
            .take_view_updates()
            .into_iter()
            .rev()
            .find_map(|update| match update {
                ViewUpdate::Data(data) => Some(data.aliases),
                _ => None,
            })
            .unwrap_or_default();
        assert_eq!(
            data_aliases.get(&alpha_id).map(String::as_str),
            Some("p25v8settings")
        );
        assert_eq!(
            data_aliases.get(&beta_id).map(String::as_str),
            Some("p25v8main")
        );
        stop_backend(backend, host);
        let _ = (alpha, beta);
    }

    /// 写入失败时回退最早无效编辑到基线/搜索引擎/视图，同时保留并重试后续
    /// 无关编辑，最终持久化快照只剩已成功的最新编辑且保留错误卡。
    #[test]
    fn alias_persist_failure_rolls_back_memory_search_ui_and_keeps_latest_edit() {
        let root = TestRoot::new("p25v8-alias-rollback");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建应用目录");
        let icon_file = root.root.join("alias-rollback-icon.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标");
        let alpha = create_app_fixture(
            &apps,
            &root.root,
            "Alpha Rollback",
            "Alpha Rollback",
            "--alpha",
            &icon_file,
        );
        let beta = create_app_fixture(
            &apps,
            &root.root,
            "Beta Rollback",
            "Beta Rollback",
            "--beta",
            &icon_file,
        );
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths.clone(), apps.clone());
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready() && backend.catalog().len() == 2
        ));
        let mut items: Vec<_> = backend.catalog().values().cloned().collect();
        items.sort_by(|left, right| left.title.cmp(&right.title));
        let (alpha_item, beta_item) = (items[0].clone(), items[1].clone());
        let (alpha_id, beta_id) = (alpha_item.id.clone(), beta_item.id.clone());

        let gate = Arc::new(PersistTestGate::new());
        {
            let mut runtime = backend
                .alias_runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            runtime.test_gate = Some(gate.clone());
            runtime.test_fail_next_persist = true;
        }
        backend
            .set_alias(&beta_id, Some("p25v8bad"))
            .expect("首次主窗口别名编辑乐观生效");
        assert!(gate.wait_entered(), "首条编辑写任务应被闸门阻塞");
        backend
            .set_alias(&alpha_id, Some("p25v8good"))
            .expect("后续无关别名编辑乐观生效");
        assert_eq!(backend.state().aliases.len(), 2);
        gate.release();
        let storage = backend.storage.clone().expect("持久化存储已就绪");
        let handle = host.runtime_handle().expect("共享运行时");
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(5),
                |backend| {
                    let launcher_raw = handle
                        .block_on(
                            storage.settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY),
                        )
                        .ok()
                        .flatten();
                    let settings_raw = handle
                        .block_on(storage.settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY))
                        .ok()
                        .flatten();
                    let persisted_ok = launcher_raw
                        .and_then(|value| {
                            serde_json::from_value::<LauncherPersistedState>(value).ok()
                        })
                        .is_some_and(|state| {
                            state.aliases.get(&alpha_id).map(String::as_str) == Some("p25v8good")
                                && !state.aliases.contains_key(&beta_id)
                        })
                        && settings_raw
                            .and_then(|value| serde_json::from_value::<SettingsState>(value).ok())
                            .is_some_and(|settings| {
                                validate_state(&settings).is_ok()
                                    && settings.custom.aliases.iter().any(|binding| {
                                        binding.item_id == alpha_id && binding.alias == "p25v8good"
                                    })
                                    && !settings
                                        .custom
                                        .aliases
                                        .iter()
                                        .any(|binding| binding.item_id == beta_id)
                            });
                    let pending_empty = backend
                        .alias_runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .pending
                        .is_empty();
                    persisted_ok && pending_empty
                }
            ),
            "失败编辑应回退且后续无关编辑最终成功落盘"
        );
        assert_eq!(backend.state().aliases.len(), 1);
        assert_eq!(
            backend.state().aliases.get(&alpha_id).map(String::as_str),
            Some("p25v8good")
        );
        assert!(!backend.state().aliases.contains_key(&beta_id));
        let updates = backend.take_view_updates();
        assert!(updates.iter().any(|update| matches!(
            update,
            ViewUpdate::Error { item_id, .. } if item_id == PERSIST_ERROR_ID
        )));
        let data_aliases = updates
            .into_iter()
            .rev()
            .find_map(|update| match update {
                ViewUpdate::Data(data) => Some(data.aliases),
                _ => None,
            })
            .unwrap_or_default();
        assert_eq!(
            data_aliases.get(&alpha_id).map(String::as_str),
            Some("p25v8good")
        );
        assert!(!data_aliases.contains_key(&beta_id));
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "p25v8bad".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend.current_search().is_some_and(|search| {
                search.query == "p25v8bad"
                    && !search.results.iter().any(|hit| hit.item.id == beta_id)
            })
        ));
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "p25v8good".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend
                .current_search()
                .is_some_and(|search| { search.results.iter().any(|hit| hit.item.id == alpha_id) })
        ));
        stop_backend(backend, host);
        let _ = (alpha, beta);
    }

    /// 真实损坏 settings.v1 导致持久化失败时，主窗口内存、搜索与视图也回退并保留错误卡，
    /// 不把只在内存里生效的无效别名继续显示给用户。
    #[test]
    fn corrupt_settings_rolls_back_main_alias_and_keeps_corrupt_raw() {
        let root = TestRoot::new("p25v8-alias-corrupt");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建应用目录");
        let icon_file = root.root.join("corrupt-icon.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标");
        let alpha = create_app_fixture(
            &apps,
            &root.root,
            "Alpha Corrupt",
            "Alpha Corrupt",
            "--alpha",
            &icon_file,
        );
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths.clone(), apps.clone());
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready() && backend.catalog().len() == 1
        ));
        let alpha_id = backend.catalog().keys().next().cloned().expect("应用存在");
        let storage = backend.storage.clone().expect("持久化存储已就绪");
        let handle = host.runtime_handle().expect("共享运行时");
        handle
            .block_on(storage.settings_set(
                SETTINGS_NAMESPACE,
                SETTINGS_KEY,
                serde_json::json!("corrupt-settings"),
            ))
            .expect("写入损坏设置快照");
        backend
            .set_alias(&alpha_id, Some("p25v8invalid"))
            .expect("主窗口别名编辑先乐观成功");
        assert!(backend.state().aliases.contains_key(&alpha_id));
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| {
                backend.state().aliases.is_empty()
                    && backend
                        .alias_runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .pending
                        .is_empty()
            }
        ));
        let updates = backend.take_view_updates();
        assert!(updates.iter().any(|update| matches!(
            update,
            ViewUpdate::Error { item_id, .. } if item_id == PERSIST_ERROR_ID
        )));
        let data_aliases = updates
            .into_iter()
            .rev()
            .find_map(|update| match update {
                ViewUpdate::Data(data) => Some(data.aliases),
                _ => None,
            })
            .unwrap_or_default();
        assert!(data_aliases.is_empty());
        let stored = handle
            .block_on(storage.settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY))
            .expect("读取损坏设置");
        assert_eq!(stored, Some(serde_json::json!("corrupt-settings")));
        let stored_launcher = handle
            .block_on(storage.settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY))
            .expect("读取启动器状态");
        assert!(
            stored_launcher
                .and_then(|value| serde_json::from_value::<LauncherPersistedState>(value).ok())
                .is_none_or(|state| !state.aliases.contains_key(&alpha_id)),
            "失败别名不得写入 launcher.state.v1"
        );
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "p25v8invalid".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend.current_search().is_some_and(|search| {
                search.query == "p25v8invalid"
                    && !search.results.iter().any(|hit| hit.item.id == alpha_id)
            })
        ));
        stop_backend(backend, host);
        let _ = alpha;
    }

    /// 强制交错 P25rx4 第 2 项：设置事务持锁且宿主 apply 未回调时，主窗对同一条目
    /// 捕获新修订并提交编辑；服务合并跳过该旧编辑后必须按实际回读值校准内存/磁盘/重启。
    #[test]
    fn skipped_alias_merge_uses_service_readback_baseline_across_restart() {
        let root = TestRoot::new("p25v9-alias-skip-confirm");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建应用目录");
        let icon_file = root.root.join("skip-confirm-icon.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标");
        let app = create_app_fixture(
            &apps,
            &root.root,
            "Skip Merge App",
            "Skip Merge App",
            "--skip",
            &icon_file,
        );
        let mut shell = FakeShell::new();
        let mut host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let live = Arc::new(crate::launcher::LivePlugins::new());
        let handle = host.runtime_handle().expect("共享运行时");
        let mut backend = LauncherBackend::new(
            handle,
            paths.clone(),
            IndexConfig::only_directories([apps.clone()]),
            Duration::from_secs(60),
            true,
            live.clone(),
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(15),
            |backend| backend.ready() && backend.catalog().len() == 1
        ));
        let item_id = backend.catalog().keys().next().cloned().expect("应用存在");
        let service = live
            .settings_service()
            .expect("LivePlugins 应已创建设置服务")
            .fork_session();
        let settings_thread = std::thread::spawn({
            let service = service.clone();
            let item_id = item_id.clone();
            move || match service.upsert_alias(&item_id, "settings-value") {
                Ok(_) => "ok".to_owned(),
                Err(error) => format!("err:{}:{}", error.code(), error.operation()),
            }
        });
        let host_queue = live.settings_host();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut held_request = None;
        while Instant::now() < deadline && held_request.is_none() {
            if let Some(request) = host_queue.take_requests().into_iter().next() {
                held_request = Some(request);
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let held_request = held_request.expect("设置事务应已发出宿主 apply 请求");
        assert_eq!(
            held_request.section,
            runba_settings_view::SettingsSection::Custom
        );
        let candidate = held_request
            .state
            .clone()
            .expect("宿主 apply 应携带候选设置快照");

        let snapshot_before = backend
            .alias_runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot_count;
        backend
            .set_alias(&item_id, Some("main-value"))
            .expect("主窗口同条目别名编辑乐观成功");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let snapshot = backend
                .alias_runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .snapshot_count;
            if snapshot > snapshot_before {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            backend
                .alias_runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .snapshot_count
                > snapshot_before,
            "写线程应在设置锁释放前固定旧基线快照"
        );

        // 宿主 apply 在主线程晚于主窗编辑执行，再放行设置事务；服务合并会跳过错位峰值。
        backend.apply_settings_aliases(&candidate.custom.aliases);
        held_request
            .reply
            .send(Ok(HostReadback::Custom(candidate.custom.clone())))
            .expect("回传设置自定义分组回读");
        // 服务在 apply 后还会发一次 readback 请求；同样回传权威候选以完成事务。
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut replied_read = false;
        while Instant::now() < deadline && !replied_read {
            for request in host_queue.take_requests() {
                if request.section == runba_settings_view::SettingsSection::Custom
                    && request.state.is_none()
                {
                    let _ = request
                        .reply
                        .send(Ok(HostReadback::Custom(candidate.custom.clone())));
                    replied_read = true;
                }
            }
            if !replied_read {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(replied_read, "应收到设置服务的回读请求");
        match settings_thread.join() {
            Ok(result) => assert_eq!(result, "ok"),
            Err(_) => panic!("设置线程异常终止"),
        }
        drop(service);
        let storage = backend.storage.clone().expect("持久化存储已就绪");
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(5),
                |backend| {
                    let launcher_raw = host
                        .runtime_handle()
                        .expect("共享运行时")
                        .block_on(
                            storage.settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY),
                        )
                        .ok()
                        .flatten();
                    let launcher_ok = launcher_raw
                        .and_then(|value| {
                            serde_json::from_value::<LauncherPersistedState>(value).ok()
                        })
                        .is_some_and(|state| {
                            state.aliases.get(&item_id).map(String::as_str)
                                == Some("settings-value")
                        });
                    let pending_empty = backend
                        .alias_runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .pending
                        .is_empty();
                    launcher_ok
                        && pending_empty
                        && backend.state().aliases.get(&item_id).map(String::as_str)
                            == Some("settings-value")
                }
            ),
            "跳过合并后内存与持久化必须回读设置页权威值"
        );
        let settings_raw = host
            .runtime_handle()
            .expect("共享运行时")
            .block_on(storage.settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY))
            .expect("读取设置快照")
            .expect("设置快照存在");
        let persisted: SettingsState = serde_json::from_value(settings_raw).expect("解析设置快照");
        assert!(
            persisted
                .custom
                .aliases
                .iter()
                .any(|binding| binding.item_id == item_id && binding.alias == "settings-value")
        );
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "main-value".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend.current_search().is_some_and(|search| {
                search.query == "main-value" && search.results.is_empty()
            })
        ));
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "settings-value".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend
                .current_search()
                .is_some_and(|search| { search.results.iter().any(|hit| hit.item.id == item_id) })
        ));

        backend.cancel_work();
        backend.flush_persistence();
        drop(backend);
        live.shutdown();
        let shutdown = host.shutdown();
        assert!(shutdown.is_ok(), "原宿主应整洁退出");
        let restarted_host = DesktopHost::boot(BootOptions::default()).expect("重启共享宿主");
        let mut restarted = start_backend(&restarted_host, paths, apps);
        assert!(pump_until(
            &mut restarted,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready() && backend.catalog().len() == 1
        ));
        assert_eq!(
            restarted.state().aliases.get(&item_id).map(String::as_str),
            Some("settings-value")
        );
        stop_backend(restarted, restarted_host);
        let _ = app;
    }

    /// 隐藏态暂停周期扫描；重新显示后立即刷新并把失效条目应用到目录。
    ///
    /// 生产隐藏空闲不再每 15 秒唤醒后台线程和扫描磁盘；显示瞬间补一次增量刷新，
    /// 保持用户看到的内容与索引状态一致，因此必须用真实时间窗口验证暂停与恢复。
    #[test]
    fn background_refresh_pauses_while_hidden_and_resumes_on_show() {
        let root = TestRoot::new("p10-backend-watch-hidden");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let icon_file = root.root.join("hidden-icon.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标");
        let fixture = create_app_fixture(
            &apps,
            &root.root,
            "Hidden Tool",
            "Hidden Tool",
            "--list",
            &icon_file,
        );
        let apps_watch = apps.clone();
        let target = fixture.launch_target.clone();
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let handle = host.runtime_handle().expect("共享运行时句柄");
        let mut backend = LauncherBackend::new(
            handle,
            paths,
            IndexConfig::only_directories([apps]),
            Duration::from_millis(30),
            false,
            Arc::new(NoPlugins),
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready() && backend.catalog().len() == 1
        ));
        let baseline = backend.applied_refresh_sequence();
        assert_eq!(baseline, 0, "隐藏启动不应运行周期刷新");
        // 多倍刷新周期内隐藏，仍不得产生刷新序号或消息。
        std::thread::sleep(Duration::from_millis(120));
        for message in backend.take_messages() {
            backend.handle_message(message, &mut shell);
        }
        assert_eq!(backend.applied_refresh_sequence(), baseline);
        remove_fixture_path(&target).expect("移除目标模拟失效应用");
        shell.show().expect("显示窗口");
        backend.sync_session_state(&mut shell);
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(5),
                |backend| {
                    backend.applied_refresh_sequence() > baseline
                        && backend.catalog().is_empty()
                        && backend.index.as_ref().is_some_and(|index| {
                            index
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .is_empty()
                        })
                }
            ),
            "显示后应立即刷新并清理失效条目"
        );
        // 通过真实窗口存在状态（运行时同步入口）再隐藏，确认暂停不依赖 FakeShell 逻辑值。
        let shown_sequence = backend.applied_refresh_sequence();
        backend.set_refresh_visible(false);
        std::thread::sleep(Duration::from_millis(120));
        for message in backend.take_messages() {
            backend.handle_message(message, &mut shell);
        }
        assert_eq!(backend.applied_refresh_sequence(), shown_sequence);
        // 隐藏期间新增来源条目，真实窗口重新可见时应立即补刷新并出现在目录中。
        let second = create_app_fixture(
            &apps_watch,
            &root.root,
            "Shown Again",
            "Shown Again",
            "--list-again",
            &icon_file,
        );
        let _ = second;
        backend.set_refresh_visible(true);
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(2),
                |backend| {
                    backend.applied_refresh_sequence() > shown_sequence
                        && backend
                            .catalog()
                            .values()
                            .any(|item| item.title == "Shown Again")
                }
            ),
            "真实窗口重新可见后应立即补刷新新增条目"
        );
        stop_backend(backend, host);
    }

    /// 周期后台刷新在无手工事件时也能清理已消失的失效快捷方式。
    #[test]
    fn background_refresh_removes_stale_entry() {
        let root = TestRoot::new("p10-backend-watch");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let icon_file = root.root.join("watch-icon.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标");
        let fixture = create_app_fixture(
            &apps,
            &root.root,
            "Watched Tool",
            "Watched Tool",
            "--list",
            &icon_file,
        );
        let target = fixture.launch_target.clone();
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let handle = host.runtime_handle().expect("共享运行时句柄");
        let mut backend = LauncherBackend::new(
            handle,
            paths,
            IndexConfig::only_directories([apps]),
            Duration::from_millis(40),
            true,
            Arc::new(NoPlugins),
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready() && backend.catalog().len() == 1
        ));
        let baseline = backend.applied_refresh_sequence();
        remove_fixture_path(&target).expect("移除目标模拟失效应用");
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(5),
                |backend| {
                    backend.applied_refresh_sequence() > baseline
                        && backend.catalog().is_empty()
                        && backend.index.as_ref().is_some_and(|index| {
                            index
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .is_empty()
                        })
                }
            ),
            "周期后台刷新未把失效清理应用到主线程状态"
        );
        assert!(backend.applied_refresh_sequence() > baseline);
        assert!(backend.catalog().is_empty());
        stop_backend(backend, host);
    }

    /// 删除与新增在同一/连续刷新中必须按主线程应用顺序生效，固定/最近状态只清理
    /// 真正不再存在的条目，不能丢新增或误删重新存在的条目。
    #[test]
    fn background_refresh_applies_delete_and_add_in_order() {
        let root = TestRoot::new("p10-backend-watch-add-delete");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let icon_file = root.root.join("shared-icon.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标");
        let first = create_app_fixture(
            &apps,
            &root.root,
            "First App",
            "First App",
            "--list",
            &icon_file,
        );
        let first_path = first.entry_path.clone();
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let handle = host.runtime_handle().expect("共享运行时句柄");
        let mut backend = LauncherBackend::new(
            handle,
            paths,
            IndexConfig::only_directories([apps.clone()]),
            Duration::from_millis(30),
            true,
            Arc::new(NoPlugins),
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready() && backend.catalog().len() == 1
        ));
        let (first_id, first_item) = backend
            .catalog()
            .iter()
            .next()
            .map(|(id, item)| (id.clone(), item.clone()))
            .expect("首个应用存在");
        assert_eq!(first_item.title, "First App");
        backend.handle_event(
            LauncherEvent::PinChanged {
                item: first_item.clone(),
                pinned: true,
            },
            &mut shell,
        );
        assert_eq!(backend.state().pinned_ids, vec![first_id.clone()]);
        // 旧序号报告必须丢弃；即使序号前进，报告删除也必须以当前索引快照复核，
        // 索引里仍存在的条目不能被增量报告误删。
        let stale_sequence = backend.applied_refresh_sequence();
        let raw_first_id = first_id.strip_prefix("app:").expect("app: 前缀").to_owned();
        backend.handle_message(
            UiMessage::RefreshFinished {
                sequence: stale_sequence,
                source: RefreshSource::Watch,
                result: Ok(RefreshReport {
                    removed: vec![AppId(raw_first_id.clone())],
                    ..RefreshReport::default()
                }),
            },
            &mut shell,
        );
        assert!(backend.catalog().contains_key(&first_id));
        assert_eq!(backend.state().pinned_ids, vec![first_id.clone()]);
        // 即使刷新报告声称删除，主线程仍需按当前索引快照复核，索引中仍存在的
        // 条目不能被增量报告误删（模拟报告与并发重新加入交错的情况）。
        backend.handle_refresh_finished(
            RefreshSource::Watch,
            Ok(RefreshReport {
                removed: vec![AppId(raw_first_id)],
                ..RefreshReport::default()
            }),
        );
        assert!(
            backend.catalog().contains_key(&first_id),
            "索引中仍存在的条目不得被旧报告删除"
        );
        assert_eq!(backend.state().pinned_ids, vec![first_id.clone()]);
        let baseline = backend.applied_refresh_sequence();
        let second = create_app_fixture(
            &apps,
            &root.root,
            "Second App",
            "Second App",
            "--help",
            &icon_file,
        );
        let second_path = second.entry_path.clone();
        remove_fixture_path(&first_path).expect("移除首个应用夹具");
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(10),
                |backend| {
                    backend.applied_refresh_sequence() > baseline
                        && backend.catalog().len() == 1
                        && backend
                            .catalog()
                            .values()
                            .all(|item| item.title == "Second App")
                }
            ),
            "新增/删除快捷方式未按主线程刷新顺序应用"
        );
        assert!(!backend.catalog().contains_key(&first_id));
        assert!(backend.state().pinned_ids.is_empty());
        let (second_id, second_item) = backend
            .catalog()
            .iter()
            .next()
            .map(|(id, item)| (id.clone(), item.clone()))
            .expect("第二个应用存在");
        backend.handle_event(
            LauncherEvent::PinChanged {
                item: second_item,
                pinned: true,
            },
            &mut shell,
        );
        assert_eq!(backend.state().pinned_ids, vec![second_id.clone()]);
        let second_baseline = backend.applied_refresh_sequence();
        remove_fixture_path(&second_path).expect("移除第二个应用夹具");
        assert!(
            pump_until(
                &mut backend,
                &mut shell,
                Duration::from_secs(10),
                |backend| {
                    backend.applied_refresh_sequence() > second_baseline
                        && backend.catalog().is_empty()
                }
            ),
            "删除唯一应用后主线程状态未同步清空"
        );
        assert!(backend.state().pinned_ids.is_empty());
        stop_backend(backend, host);
    }

    /// 存储打开失败时显示可恢复错误卡并允许重试初始化成功，不伪造空数据成功。
    #[test]
    fn startup_failure_is_recoverable_after_retry() {
        let root = TestRoot::new("p10-backend-recover");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建应用目录");
        let config_dir = paths.config_dir().to_path_buf();
        fs::create_dir_all(config_dir.parent().expect("配置父目录")).expect("创建父目录");
        fs::write(&config_dir, b"blocked").expect("用文件阻塞配置目录");
        let mut shell = FakeShell::new();
        let mut host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let handle = host.runtime_handle().expect("共享运行时句柄");
        let mut backend = LauncherBackend::new(
            handle,
            paths,
            IndexConfig::only_directories([apps]),
            Duration::from_secs(60),
            true,
            Arc::new(NoPlugins),
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| !backend.initializing && !backend.ready
        ));
        let updates = backend.take_view_updates();
        assert!(updates.iter().any(|update| matches!(
            update,
            ViewUpdate::Error { item_id, .. } if item_id == STARTUP_ERROR_ID
        )));
        assert!(shell.shows >= 1, "启动失败时也应显示恢复错误窗口");
        fs::remove_file(&config_dir).expect("解除存储阻塞");
        backend.handle_event(
            LauncherEvent::RetryLaunch {
                item_id: STARTUP_ERROR_ID.to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
        ));
        let updates = backend.take_view_updates();
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, ViewUpdate::ClearError))
        );
        assert!(backend.index_report().is_some());
        backend.cancel_work();
        backend.flush_persistence();
        drop(backend);
        let _ = host.shutdown();
    }

    /// 取消或同步应用搜索过滤必须立即断开旧索引重载回复并使其代号失效，
    /// 保证退出不再等待端口超时，且超时/恢复后的旧结果无法再应用。
    #[test]
    fn cancel_and_immediate_search_apply_wake_and_invalidate_index_reload() {
        let root = TestRoot::new("p25v4-index-reload");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        let extra = root.root.join("extra");
        fs::create_dir_all(&apps).expect("创建应用目录");
        fs::create_dir_all(&extra).expect("创建额外索引目录");
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths, apps);
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
        ));

        let search = SearchSettings {
            index_directories: vec![extra.to_string_lossy().into_owned()],
            ignore_patterns: Vec::new(),
        };
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        backend.reload_index_for_search(search.clone(), Some(sender));
        let generation = backend
            .index_reload_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        assert!(backend.index_reload_is_current(generation));
        // 回复发送端始终留在后端槽位，后台任务独自完成也不会让退出/超时等待方失联。
        assert!(matches!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        let started = Instant::now();
        backend.cancel_work();
        assert!(
            matches!(
                receiver.recv_timeout(Duration::from_secs(1)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
            ),
            "取消索引重载后回复通道应立即断开"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!backend.index_reload_is_current(generation));
        assert!(backend.take_index_reply(generation).is_none());

        let (second_sender, second_receiver) = std::sync::mpsc::sync_channel(1);
        backend.reload_index_for_search(search, Some(second_sender));
        let second_generation = backend
            .index_reload_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        assert!(backend.index_reload_is_current(second_generation));
        backend.apply_search_filters(&SearchSettings::default());
        assert!(!backend.index_reload_is_current(second_generation));
        assert!(
            matches!(
                second_receiver.recv_timeout(Duration::from_secs(1)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
            ),
            "同步应用搜索过滤后旧重载回复通道应立即断开"
        );
        assert!(backend.take_index_reply(second_generation).is_none());
        stop_backend(backend, host);
    }

    /// 启动/恢复在途的自定义目录重载遇到同目录过滤保存时不得被取消；
    /// 过时规则应更新到在途候选并在完成时应用，目录不同的旧重载仍会失效。
    #[test]
    fn matching_pending_index_reload_keeps_directory_load_and_updates_filters() {
        let root = TestRoot::new("p25v5-index-filter-preserve");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        let extra = root.root.join("extra");
        fs::create_dir_all(&apps).expect("创建应用目录");
        fs::create_dir_all(&extra).expect("创建额外目录");
        let mut shell = FakeShell::new();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend(&host, paths, apps);
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
        ));

        let search = SearchSettings {
            index_directories: vec![extra.to_string_lossy().into_owned()],
            ignore_patterns: Vec::new(),
        };
        backend.reload_index_for_search(search, None);
        let generation = backend
            .index_reload_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        let filtered = SearchSettings {
            index_directories: vec![extra.to_string_lossy().into_owned()],
            ignore_patterns: vec!["Extra".to_owned()],
        };
        assert!(backend.apply_search_filters_keeping_matching_reload(&filtered));
        assert!(
            backend.index_reload_is_current(generation),
            "同目录过滤保存不得取消自定义目录重载"
        );
        let pending = backend
            .take_pending_index_reload(generation)
            .expect("应取回在途重载最新过滤配置");
        assert_eq!(pending.ignore_patterns, vec!["Extra".to_owned()]);
        assert_eq!(pending.index_directories, filtered.index_directories);

        let second = SearchSettings {
            index_directories: vec![extra.to_string_lossy().into_owned()],
            ignore_patterns: Vec::new(),
        };
        backend.reload_index_for_search(second, None);
        let second_generation = backend
            .index_reload_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        assert!(!backend.apply_search_filters_keeping_matching_reload(&SearchSettings::default()));
        assert!(!backend.index_reload_is_current(second_generation));
        assert!(
            backend
                .take_pending_index_reload(second_generation)
                .is_none()
        );
        stop_backend(backend, host);
    }

    /// 写线程合并命令时，较新的设置页权威别名状态应清除旧主窗口快照；
    /// 连续主窗口编辑保留最早基准与最新期望及观察版本。
    #[test]
    fn coalesced_commands_invalidate_stale_alias_snapshot_and_combine_edits() {
        let mut alias_map = std::collections::BTreeMap::new();
        alias_map.insert("app:x".to_owned(), "old".to_owned());
        let state_old = LauncherPersistedState {
            aliases: alias_map,
            ..LauncherPersistedState::default()
        };
        let mut alias_map_new = std::collections::BTreeMap::new();
        alias_map_new.insert("app:x".to_owned(), "settings-new".to_owned());
        let state_new = LauncherPersistedState {
            aliases: alias_map_new.clone(),
            ..LauncherPersistedState::default()
        };
        let mut command = PersistCommand {
            state: state_old.clone(),
            alias_sync: Some(AliasSync {
                base: Vec::new(),
                desired: vec![AliasBinding {
                    item_id: "app:x".to_owned(),
                    alias: "launcher-old".to_owned(),
                }],
                observed_revision: 0,
            }),
            invalidate_alias_sync: false,
            history_generation: 1,
            ack: None,
        };
        let authoritative = PersistCommand {
            state: state_new.clone(),
            alias_sync: None,
            invalidate_alias_sync: true,
            history_generation: 3,
            ack: None,
        };
        assert!(coalesce_persist_command(&mut command, authoritative).is_none());
        assert!(command.alias_sync.is_none(), "权威状态必须清除旧别名快照");
        assert_eq!(command.state, state_new);
        assert_eq!(command.history_generation, 3);

        let base = vec![AliasBinding {
            item_id: "app:y".to_owned(),
            alias: "base".to_owned(),
        }];
        let middle = vec![AliasBinding {
            item_id: "app:y".to_owned(),
            alias: "middle".to_owned(),
        }];
        let final_aliases = vec![AliasBinding {
            item_id: "app:y".to_owned(),
            alias: "final".to_owned(),
        }];
        let mut combined = PersistCommand {
            state: state_old.clone(),
            alias_sync: Some(AliasSync {
                base,
                desired: middle,
                observed_revision: 1,
            }),
            invalidate_alias_sync: false,
            history_generation: 1,
            ack: None,
        };
        let next_edit = PersistCommand {
            state: state_new,
            alias_sync: Some(AliasSync {
                base: Vec::new(),
                desired: final_aliases.clone(),
                observed_revision: 2,
            }),
            invalidate_alias_sync: false,
            history_generation: 2,
            ack: None,
        };
        assert!(coalesce_persist_command(&mut combined, next_edit).is_none());
        let sync = combined.alias_sync.expect("连续编辑应保留同步意图");
        assert_eq!(
            sync.base,
            vec![AliasBinding {
                item_id: "app:y".to_owned(),
                alias: "base".to_owned(),
            }]
        );
        assert_eq!(sync.desired, final_aliases);
        assert_eq!(sync.observed_revision, 2);
    }

    /// 平台热键冲突错误卡可通过重试改绑候选快捷键恢复，状态保持事务语义。
    #[test]
    fn hotkey_conflict_notice_can_rebind_with_candidate() {
        let mut shell = FakeShell::new();
        shell.status.shortcut = HotkeyStatus {
            requested: "Alt+Space".to_owned(),
            active: None,
            state: HotkeyState::Conflict,
            reason: Some("已被其他程序注册".to_owned()),
            suggestions: vec!["Ctrl+Alt+Space".to_owned()],
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("创建隔离 Tokio 运行时");
        let mut backend = LauncherBackend {
            handle: runtime.handle().clone(),
            custom_entries: Vec::new(),
            custom_items: HashMap::new(),
            ignore_patterns: Vec::new(),
            catalog_version: 0,
            persist_task: None,
            storage_paths: StoragePaths::under_root(
                StorageEnvironment::Test,
                &std::env::temp_dir(),
            )
            .expect("不会创建文件的路径描述"),
            index_config: IndexConfig::default(),
            refresh_interval: Duration::from_secs(60),
            show_when_ready: false,
            integration: Arc::new(NoPlugins),
            queue: Arc::new(LauncherQueue::new()),
            state: LauncherPersistedState::default(),
            storage: None,
            index: None,
            engine: None,
            catalog: HashMap::new(),
            loaded_icons: HashMap::new(),
            icon_requested: HashMap::new(),
            icon_failed: HashSet::new(),
            next_icon_generation: 0,
            context_matches: Vec::new(),
            current_context: None,
            plugin_commands: HashMap::new(),
            plugin_command_order: Vec::new(),
            query_session: QuerySession::new(),
            current_query: String::new(),
            current_search: None,
            view_updates: VecDeque::new(),
            ready: false,
            initializing: false,
            startup_error_shown: false,
            index_report: None,
            refresh_task: None,
            stop_refresh: Arc::new(AtomicBool::new(false)),
            refresh_visible: Arc::new(AtomicBool::new(false)),
            refresh_wake: Arc::new(tokio::sync::Notify::new()),
            refresh_gate: Arc::new(tokio::sync::Mutex::new(())),
            refresh_sequence: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            applied_refresh_sequence: 0,
            index_reload_generation: Arc::new(AtomicU64::new(0)),
            active_index_reply: Arc::new(Mutex::new(None)),
            pending_index_reload: None,
            history_clear_generation: 0,
            alias_runtime: Arc::new(Mutex::new(AliasRuntimeState::default())),
            instant_generation: 0,
            pending_instant: None,
            history_enabled: true,
            persist_tx: None,
            last_persist_error: None,
            launch_inflight: false,
            quit_requested: false,
            hotkey_error_active: false,
            last_hotkey_key: None,
            current_error_item: None,
        };
        backend.sync_session_state(&mut shell);
        let updates = backend.take_view_updates();
        assert!(updates.iter().any(|update| matches!(
            update,
            ViewUpdate::Error { item_id, .. } if item_id == HOTKEY_ERROR_ID
        )));
        backend.handle_event(
            LauncherEvent::RetryLaunch {
                item_id: HOTKEY_ERROR_ID.to_owned(),
            },
            &mut shell,
        );
        assert_eq!(shell.rebound, vec!["Ctrl+Alt+Space".to_owned()]);
        let updates = backend.take_view_updates();
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, ViewUpdate::ClearError))
        );
    }

    /// 可按测试步骤替换活动命令的插件集成替身；记录所有交互以确认查询阶段不广播。
    #[derive(Default)]
    struct FakePluginIntegration {
        system: Arc<TestSystemPort>,
        commands: Mutex<Vec<PluginCommand>>,
        executed: Mutex<Vec<(String, Option<LauncherContext>, String)>>,
        instant_queries: Mutex<Vec<String>>,
        instant_result: Mutex<Option<InstantResult>>,
        instant_executions: Mutex<Vec<(String, String, String)>>,
        opened_centers: Mutex<Vec<Option<String>>>,
        shortcut_requests: Mutex<Vec<String>>,
        context_match_calls: std::sync::atomic::AtomicUsize,
        clipboard_calls: std::sync::atomic::AtomicUsize,
    }

    impl PluginIntegration for FakePluginIntegration {
        /// 复用同一隔离端口，以便核验执行参数而不启动外部程序或访问剪贴板。
        fn system_port(&self) -> Option<Arc<dyn DesktopSystemPort>> {
            Some(self.system.clone())
        }

        /// 返回当前模拟的活动命令快照，模拟 P11 只暴露已安装且启用命令。
        fn commands(&self) -> Vec<PluginCommand> {
            self.commands
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        /// 记录上下文匹配调用次数；查询匹配动作不得走上下文内容通道。
        fn context_matches(&self, _context: &LauncherContext) -> Vec<LauncherItem> {
            self.context_match_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Vec::new()
        }

        /// 记录用户选中后的真实命令执行参数，并立即回调完成。
        fn start_execute(
            &self,
            item: &LauncherItem,
            context: Option<&LauncherContext>,
            query: &str,
            done: PluginCallCallback,
        ) {
            self.executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((item.id.clone(), context.cloned(), query.to_owned()));
            done(PluginCallResult::Completed {
                hide_for_launch: true,
            });
        }

        /// 记录即时计算通道调用；查询阶段只允许这一受控通道，不得触发其他命令。
        fn start_instant(&self, query: &str, generation: u64, done: InstantCallback) {
            self.instant_queries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(query.to_owned());
            let result = self
                .instant_result
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
                .filter(|instant| instant.expression == query.trim());
            done(generation, result);
        }

        /// 记录用户选定即时结果后的真实执行路由，确认不误走普通动作通道。
        fn execute_instant(
            &self,
            expression: &str,
            result: &str,
            open: &LauncherItem,
            done: PluginCallCallback,
        ) {
            self.instant_executions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((expression.to_owned(), result.to_owned(), open.id.clone()));
            done(PluginCallResult::Completed {
                hide_for_launch: true,
            });
        }

        /// 记录主动选择内置入口后传入插件中心的查询词。
        fn open_plugin_center(&self, query: Option<&str>) {
            self.opened_centers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(query.map(str::to_owned));
        }

        /// 记录独立快捷键请求，验证临时内置入口不会触发设置窗口动作。
        fn request_shortcut(&self, item_id: &str) {
            self.shortcut_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(item_id.to_owned());
        }

        /// 记录任何受控剪贴板请求，测试要求查询与展示阶段保持为零。
        fn copy_text(&self, _text: &str, _label: &str) {
            self.clipboard_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        /// 记录任何显式粘贴请求，测试要求查询动作不读取系统剪贴板。
        fn paste_requested(&self, _token: u64) {
            self.clipboard_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// 构造与 LivePlugins 元数据一致的真实命令条目，用于隔离后端匹配/执行回归。
    fn fake_plugin_command(
        plugin_id: &str,
        command_id: &str,
        title: &str,
        accepts: &[&str],
        mode: CommandMode,
        keywords: &[&str],
        icon: &str,
    ) -> PluginCommand {
        let plugin_ref = PluginRef {
            plugin_id: PluginId(plugin_id.to_owned()),
            command_id: CommandId(command_id.to_owned()),
        };
        let action = Action {
            kind: ActionKind::InvokeCommand,
            app_id: None,
            arguments: None,
            command_id: Some(CommandId(command_id.to_owned())),
            path: None,
            plugin_id: Some(PluginId(plugin_id.to_owned())),
            sensitive: None,
            text: None,
            url: None,
        };
        let search = CommandItem::plugin(plugin_ref, title, action)
            .with_keywords(keywords.iter().map(|value| (*value).to_owned()))
            .with_icon(Icon {
                kind: IconKind::Builtin,
                app_id: None,
                handle: None,
                name: Some(IconName(icon.to_owned())),
            });
        let accepts: Vec<String> = accepts.iter().map(|value| (*value).to_owned()).collect();
        let item = LauncherItem {
            id: format!("plugin:{plugin_id}:{command_id}"),
            title: title.to_owned(),
            subtitle: None,
            icon: IconSpec::Named(icon.to_owned()),
            kind: ItemKind::Command,
            source: ItemSource::Plugin,
            target: Some(plugin_id.to_owned()),
            accepts: accepts.clone(),
            highlights: Vec::new(),
        };
        PluginCommand {
            search,
            item,
            accepts,
            mode,
            plugin_id: plugin_id.to_owned(),
            command_id: command_id.to_owned(),
        }
    }

    /// 用指定插件集成替身打开隔离后端；其余路径与正式后端初始化保持一致。
    fn start_backend_with_integration(
        host: &DesktopHost,
        paths: StoragePaths,
        apps: PathBuf,
        integration: Arc<dyn PluginIntegration>,
    ) -> LauncherBackend {
        let handle = host.runtime_handle().expect("共享运行时句柄");
        LauncherBackend::new(
            handle,
            paths,
            IndexConfig::only_directories([apps]),
            Duration::from_secs(60),
            true,
            integration,
        )
    }

    /// 让真实执行队列和 SQLite 写入器走完三种带参动作，系统操作留在内存端口。
    /// 核对参数送达用户选择的动作，最近及频次保留，查询绑定和持久化快照均无正文。
    #[test]
    fn custom_action_arguments_reach_only_the_selected_action() {
        use crate::launcher::SystemAction;

        let root = TestRoot::new("match7-custom-history");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, &root.root).unwrap();
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).unwrap();
        let host = DesktopHost::boot(BootOptions::default()).unwrap();
        let fake = Arc::new(FakePluginIntegration::default());
        let mut backend = start_backend_with_integration(&host, paths, apps, fake.clone());
        let mut shell = FakeShell::new();
        let timeout = Duration::from_secs(10);
        assert!(pump_until(&mut backend, &mut shell, timeout, |b| b.ready()));

        let entries = [
            (
                "cmd",
                CustomAction::Command {
                    program: "fixture-tool".into(),
                    args: vec!["--arg".into(), "{query}".into()],
                },
            ),
            (
                "web",
                CustomAction::WebSearch {
                    url_template: "https://example.test/?q={query}".into(),
                },
            ),
            (
                "note",
                CustomAction::TextTemplate {
                    content: "note:{query}".into(),
                },
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (keyword, action))| CustomEntry {
            id: format!("custom:{}", index + 1),
            name: keyword.into(),
            keyword: keyword.into(),
            enabled: true,
            action,
        })
        .collect();
        let settings = CustomSettings {
            entries,
            ..Default::default()
        };
        backend.apply_custom_settings(&settings).unwrap();

        for (index, entry) in settings.entries.iter().enumerate() {
            let query = format!("{} private value", entry.keyword);
            let id = format!("user:{}", entry.id);
            backend.handle_event(
                LauncherEvent::QueryChanged {
                    query: query.clone(),
                },
                &mut shell,
            );
            assert!(pump_until(&mut backend, &mut shell, timeout, |b| {
                b.current_search().is_some_and(|search| {
                    search.query == query
                        && search.results.first().is_some_and(|hit| hit.item.id == id)
                })
            }));
            let item = backend.current_search().unwrap().results[0].item.clone();
            backend.handle_event(LauncherEvent::Execute { item }, &mut shell);
            assert!(pump_until(&mut backend, &mut shell, timeout, |b| !b.launch_inflight));
            assert_eq!(backend.state.recent_ids.first(), Some(&id));
            assert_eq!(backend.state.history.len(), index + 1);
            let event = backend.state.history.last().unwrap();
            assert_eq!(event.id, id);
            assert!(event.query.is_none());
            let engine = backend.engine.as_ref().unwrap().read().unwrap();
            assert_eq!(engine.history_len(), index + 1);
            assert_eq!(engine.query_history_len(), 0);
        }
        assert_eq!(
            fake.system.recorded_actions(),
            [
                SystemAction::RunCommand {
                    program: "fixture-tool".into(),
                    args: vec!["--arg".into(), "private value".into()],
                },
                SystemAction::OpenUrl("https://example.test/?q=private%20value".into()),
                SystemAction::WriteClipboard("note:private value".into()),
            ]
        );
        backend.flush_persistence();
        assert!(backend.last_persist_error().is_none());
        let raw = backend
            .handle
            .block_on(
                backend
                    .storage
                    .as_ref()
                    .unwrap()
                    .settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY),
            )
            .unwrap()
            .unwrap();
        assert!(!raw.to_string().contains("private"));
        assert_eq!(raw["history"].as_array().unwrap().len(), 3);
        assert!(
            raw["history"]
                .as_array()
                .unwrap()
                .iter()
                .all(|entry| entry.get("query").is_none())
        );
        assert_eq!(
            serde_json::from_value::<LauncherPersistedState>(raw).unwrap(),
            backend.state
        );
        stop_backend(backend, host);
    }

    /// 预筛必须阻止普通搜索和完整网址到达即时通道，即使命令同时声明 text、url 和编码关键词。
    #[test]
    fn instant_prefilter_blocks_urls_and_plain_queries() {
        let root = TestRoot::new("match7-instant-filter");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, &root.root).unwrap();
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).unwrap();
        let host = DesktopHost::boot(BootOptions::default()).unwrap();
        let fake = Arc::new(FakePluginIntegration::default());
        fake.commands.lock().unwrap().push(fake_plugin_command(
            "test.encoder",
            "decode",
            "解码",
            &["text", "url"],
            CommandMode::Instant,
            &["url", "base64"],
            "codehelper",
        ));
        let mut backend = start_backend_with_integration(&host, paths, apps, fake.clone());
        let mut shell = FakeShell::new();
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |b| b.ready()
        ));
        for query in [
            "wx",
            "普通文本",
            "notepad",
            "https://example.test/a%20b?token=private",
            "http://example.test/?secret=a%20b",
            "file:///C:/private%20note?token=test",
            "123*456",
            "1700000000",
        ] {
            backend.start_search(query);
        }
        assert!(fake.instant_queries.lock().unwrap().is_empty());
        for query in ["SGVsbG8=", "%E4%BD%A0%E5%A5%BD"] {
            backend.start_search(query);
        }
        assert_eq!(
            *fake.instant_queries.lock().unwrap(),
            ["SGVsbG8=", "%E4%BD%A0%E5%A5%BD"]
        );
        stop_backend(backend, host);
    }

    /// 查询 wx 时上组含真实应用与按名称/关键词命中的命令，下组独立包含可处理文本的
    /// 二维码动作与插件中心入口；查询阶段不广播执行、不读剪贴板，选中后才传文本/关键词。
    #[test]
    fn query_actions_match_independently_and_only_selected_action_runs() {
        let root = TestRoot::new("p25match-query-actions");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let icon_file = root.root.join("wechat.png");
        fs::write(&icon_file, TEST_ICON_PNG).expect("写入隔离图标源");
        let _wechat = create_app_fixture(&apps, &root.root, "wechat", "微信", "--list", &icon_file);
        let fake = Arc::new(FakePluginIntegration::default());
        {
            let mut commands = fake.commands.lock().unwrap();
            commands.push(fake_plugin_command(
                "runba.qrcode",
                "generate",
                "生成二维码",
                &["empty", "text", "url"],
                CommandMode::View,
                &["qrcode", "二维码", "生成"],
                "qrcode",
            ));
            commands.push(fake_plugin_command(
                "runba.qrcode",
                "scan",
                "识别二维码",
                &["empty", "image", "file", "files"],
                CommandMode::View,
                &["scan", "识别"],
                "qrcode",
            ));
            commands.push(fake_plugin_command(
                "runba.code-helper",
                "transform",
                "编码转换",
                &["text"],
                CommandMode::Instant,
                &["base64", "编码"],
                "codehelper",
            ));
            commands.push(fake_plugin_command(
                "runba.calculator",
                "evaluate",
                "计算表达式",
                &["expression", "number"],
                CommandMode::Instant,
                &["calc", "计算"],
                "calculator",
            ));
            // 六个官方包的文本能力夹具：短词不应触发密码、JSON、剪贴板、稿纸和批量转换。
            for (plugin, command, title, accepts) in [
                (
                    "runba.calculator",
                    "worksheet",
                    "打开计算稿纸",
                    &["empty", "expression", "text"][..],
                ),
                (
                    "runba.code-helper",
                    "batch",
                    "批量转换",
                    &["empty", "files", "text"][..],
                ),
                (
                    "runba.json-editor",
                    "format",
                    "格式化 JSON",
                    &["empty", "json", "text"][..],
                ),
                (
                    "runba.json-editor",
                    "validate",
                    "校验 JSON",
                    &["empty", "json", "text"][..],
                ),
                (
                    "runba.password",
                    "generate",
                    "生成密码",
                    &["empty", "text", "number"][..],
                ),
                (
                    "runba.clipboard",
                    "open",
                    "打开剪贴板历史",
                    &["empty", "text"][..],
                ),
                (
                    "runba.clipboard",
                    "search",
                    "搜索剪贴板",
                    &["empty", "text"][..],
                ),
            ] {
                commands.push(fake_plugin_command(
                    plugin,
                    command,
                    title,
                    accepts,
                    CommandMode::View,
                    &[],
                    "file",
                ));
            }
            commands.push(fake_plugin_command(
                "demo.wxhelper",
                "open",
                "微信助手",
                &["empty"],
                CommandMode::Action,
                &["wx"],
                "wechat",
            ));
        }
        let integration: Arc<dyn PluginIntegration> = fake.clone();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend_with_integration(&host, paths, apps, integration);
        let mut shell = FakeShell::new();
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| {
                backend.ready()
                    && backend.catalog().values().any(|item| item.title == "微信")
                    && backend
                        .catalog()
                        .contains_key("plugin:runba.qrcode:generate")
            }
        ));

        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "wx".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend
                .current_search()
                .is_some_and(|search| search.query == "wx")
        ));
        let wechat_id = backend
            .catalog()
            .values()
            .find(|item| item.title == "微信")
            .map(|item| item.id.clone())
            .expect("隔离应用夹具已进入目录");
        let search = backend.current_search().expect("wx 结果已回填").clone();
        let result_ids: Vec<&str> = search
            .results
            .iter()
            .map(|hit| hit.item.id.as_str())
            .collect();
        assert!(
            result_ids.contains(&wechat_id.as_str()),
            "上组含名称/拼音命中的应用: {result_ids:?}"
        );
        assert!(
            search
                .results
                .iter()
                .any(|hit| hit.item.id == "plugin:demo.wxhelper:open"),
            "上组含按关键词命中的命令: {result_ids:?}"
        );
        let match_ids: Vec<&str> = search.matches.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(
            match_ids,
            vec![
                "plugin:runba.qrcode:generate",
                PLUGIN_CENTER_SEARCH_ACTION_ID
            ],
            "下组独立展示真实动作与内置插件中心入口"
        );
        assert_eq!(search.matches[0].title, "生成二维码");
        assert_eq!(search.matches[1], plugin_center_search_action());
        assert!(fake.instant_queries.lock().unwrap().is_empty());
        for word in ["weixin", "微信电脑版", "notepad", "微信 电脑版"] {
            assert_eq!(backend.query_match_actions(word), search.matches);
        }
        assert_eq!(
            fake.executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len(),
            0,
            "查询与结果回填阶段不得执行或广播插件命令"
        );
        assert!(
            fake.opened_centers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty(),
            "未主动选择插件中心入口时不得打开中心"
        );
        assert_eq!(
            fake.context_match_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            fake.clipboard_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );

        // 先选内置入口：只把当前关键词交给插件中心，不写历史、不触发插件执行。
        let center_item = search
            .matches
            .iter()
            .find(|item| item.id == PLUGIN_CENTER_SEARCH_ACTION_ID)
            .cloned()
            .expect("内置插件中心动作");
        backend.handle_event(LauncherEvent::Execute { item: center_item }, &mut shell);
        assert_eq!(
            fake.opened_centers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_slice(),
            &[Some("wx".to_owned())]
        );
        assert!(
            fake.executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty(),
            "插件中心入口不得触发任何插件命令"
        );
        assert!(
            !backend
                .state()
                .recent_ids
                .iter()
                .any(|id| id == PLUGIN_CENTER_SEARCH_ACTION_ID)
        );

        // 再选真实二维码动作：仅该命令收到当前文本，成功后历史只记录真实命令。
        let qr_item = search.matches[0].clone();
        backend.handle_event(LauncherEvent::Execute { item: qr_item }, &mut shell);
        let executed = fake
            .executed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(executed.len(), 1);
        assert_eq!(executed[0].0, "plugin:runba.qrcode:generate");
        assert!(executed[0].1.is_none(), "搜索动作不冒充显式上下文");
        assert_eq!(executed[0].2, "wx");
        drop(executed);
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend.state().recent_ids.first().map(String::as_str)
                == Some("plugin:runba.qrcode:generate")
        ));
        assert!(
            backend
                .state()
                .history
                .iter()
                .all(|event| event.id == "plugin:runba.qrcode:generate" && event.query.is_none())
        );
        assert_eq!(
            fake.opened_centers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len(),
            1
        );
        assert_eq!(
            fake.clipboard_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0,
            "匹配动作全程不触碰剪贴板"
        );
        stop_backend(backend, host);
    }

    /// 插件禁用后立即移除下组动作，旧查询迟到响应不得恢复已禁用命令；
    /// 重新启用后动作恢复，输入清空后旧结果也不能写回。
    #[test]
    fn disabled_plugin_action_is_removed_and_late_response_cannot_restore_it() {
        let root = TestRoot::new("p25match-plugin-change");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let qrcode = fake_plugin_command(
            "runba.qrcode",
            "generate",
            "生成二维码",
            &["empty", "text", "url"],
            CommandMode::View,
            &["qrcode", "二维码", "生成"],
            "qrcode",
        );
        let fake = Arc::new(FakePluginIntegration::default());
        fake.commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(qrcode.clone());
        let integration: Arc<dyn PluginIntegration> = fake.clone();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend_with_integration(&host, paths, apps, integration);
        let mut shell = FakeShell::new();
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
                && backend
                    .catalog()
                    .contains_key("plugin:runba.qrcode:generate")
        ));

        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "二维码".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.current_search().is_some_and(|search| {
                search.query == "二维码"
                    && search
                        .matches
                        .iter()
                        .any(|item| item.id == "plugin:runba.qrcode:generate")
                    && search
                        .results
                        .iter()
                        .any(|hit| hit.item.id == "plugin:runba.qrcode:generate")
            })
        ));
        let stale_generation = backend.query_session.current_generation();
        let mut stale_outcome = {
            let engine = backend.engine.as_ref().expect("搜索引擎已初始化");
            let guard = engine
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.search("二维码")
        };
        stale_outcome.generation = stale_generation;
        assert!(
            stale_outcome
                .hits
                .iter()
                .any(|hit| hit.item.id.as_str() == "plugin:runba.qrcode:generate")
        );

        // 模拟插件被禁用：集成层不再返回命令，宿主按既有机制刷新命令索引与动作。
        fake.commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        backend.reload_plugin_commands();
        let updated = backend.current_search().expect("当前查询保留").clone();
        assert!(
            updated
                .matches
                .iter()
                .all(|item| item.id == PLUGIN_CENTER_SEARCH_ACTION_ID),
            "禁用后下组立即只剩内置插件中心入口: {:?}",
            updated
                .matches
                .iter()
                .map(|item| &item.id)
                .collect::<Vec<_>>()
        );
        assert!(
            updated
                .results
                .iter()
                .all(|hit| hit.item.id != "plugin:runba.qrcode:generate"),
            "禁用后上组也不得保留已移除命令"
        );

        // 旧代次迟到响应即使携带旧动作命中也不能通过会话核验覆盖当前状态。
        backend.handle_message(
            UiMessage::SearchFinished {
                outcome: Ok(stale_outcome.clone()),
            },
            &mut shell,
        );
        let after_stale = backend.current_search().expect("当前查询仍保留").clone();
        assert!(
            after_stale
                .matches
                .iter()
                .all(|item| item.id == PLUGIN_CENTER_SEARCH_ACTION_ID)
        );
        assert!(
            after_stale
                .results
                .iter()
                .all(|hit| hit.item.id != "plugin:runba.qrcode:generate")
        );

        // 重新启用后立即恢复可用动作，后台新查询也会正常回填；旧迟到结果仍无效。
        fake.commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(qrcode);
        backend.reload_plugin_commands();
        let reopened = backend.current_search().expect("当前查询仍保留").clone();
        assert_eq!(
            reopened
                .matches
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "plugin:runba.qrcode:generate",
                PLUGIN_CENTER_SEARCH_ACTION_ID
            ]
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.current_search().is_some_and(|search| {
                search.query == "二维码"
                    && search
                        .results
                        .iter()
                        .any(|hit| hit.item.id == "plugin:runba.qrcode:generate")
            })
        ));

        // 清空输入后无搜索结果，迟到的同查询回包不能重新写回。
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: String::new(),
            },
            &mut shell,
        );
        assert!(backend.current_search().is_none());
        backend.handle_message(
            UiMessage::SearchFinished {
                outcome: Ok(stale_outcome.clone()),
            },
            &mut shell,
        );
        assert!(backend.current_search().is_none());
        stop_backend(backend, host);
    }

    /// 没有任何插件时普通文本仍得到内置“插件中心搜一搜”：不预装、不虚假动作，
    /// 只有选中才把关键词交给插件中心；空输入不产生查询或动作。
    #[test]
    fn empty_plugins_expose_only_builtin_center_search_for_plain_text() {
        let root = TestRoot::new("p25match-empty-plugins");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let fake = Arc::new(FakePluginIntegration::default());
        let integration: Arc<dyn PluginIntegration> = fake.clone();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend_with_integration(&host, paths, apps, integration);
        let mut shell = FakeShell::new();
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
        ));
        assert!(backend.catalog().is_empty(), "干净安装不得预装插件命令");
        assert!(backend.take_view_updates().iter().all(|update| !matches!(
            update,
            ViewUpdate::Data(data) if data.suggested.iter().any(|item| item.id.starts_with("plugin:"))
        )));

        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "普通文本".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend
                .current_search()
                .is_some_and(|search| search.query == "普通文本")
        ));
        let search = backend
            .current_search()
            .expect("普通文本结果已回填")
            .clone();
        assert!(search.results.is_empty());
        assert_eq!(search.matches, vec![plugin_center_search_action()]);
        assert!(
            fake.executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
        );
        assert!(
            fake.opened_centers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
        );
        backend.handle_event(
            LauncherEvent::Execute {
                item: search.matches[0].clone(),
            },
            &mut shell,
        );
        assert_eq!(
            fake.opened_centers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_slice(),
            &[Some("普通文本".to_owned())]
        );
        assert!(backend.state().recent_ids.is_empty());
        assert_eq!(
            fake.clipboard_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            fake.context_match_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );

        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: String::new(),
            },
            &mut shell,
        );
        assert!(backend.current_search().is_none());
        assert_eq!(
            fake.instant_queries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len(),
            0,
            "零插件时普通查询和空输入均不得触发即时计算"
        );
        stop_backend(backend, host);
    }

    /// 未知未来版本须在任何清理或宿主初始化前拒绝，并保留原始 JSON（含未知字段）。
    #[test]
    fn future_launcher_state_cannot_be_overwritten_at_startup() {
        let root = TestRoot::new("p25match-future-state");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, &root.root).unwrap();
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).unwrap();
        let mut host = DesktopHost::boot(BootOptions::default()).unwrap();
        let handle = host.runtime_handle().unwrap();
        let storage = handle
            .block_on(StorageService::open(
                handle.clone(),
                paths.clone(),
                SqliteConfig::default(),
                LogConfig::default(),
            ))
            .unwrap();
        let raw = serde_json::json!({"version": 99, "pinnedIds": ["builtin:plugin-center-search"], "futureField": {"keep": true}});
        handle
            .block_on(storage.settings_set(
                LAUNCHER_SETTINGS_NAMESPACE,
                LAUNCHER_STATE_KEY,
                raw.clone(),
            ))
            .unwrap();
        handle
            .block_on(purge_ephemeral_persisted_state(&storage))
            .unwrap();
        let result = handle.block_on(initialize_services(
            handle.clone(),
            paths,
            IndexConfig::only_directories([apps]),
            Arc::new(super::super::integration::NoPlugins),
        ));
        assert!(matches!(result, Err(("storage", _))));
        let after = handle
            .block_on(storage.settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY))
            .unwrap();
        assert_eq!(after, Some(raw));
        drop(storage);
        host.shutdown().expect("关闭隔离宿主");
    }

    /// 旧版本脏状态把内置临时入口写入固定/最近/历史/别名/独立快捷键时，启动清理并回写，
    /// 且后端拒绝后续固定、别名与快捷键事件，不污染目录或持久化快照。
    #[test]
    fn dirty_ephemeral_state_is_cleaned_on_startup_and_direct_events_are_rejected() {
        use runba_settings_view::ItemShortcut;

        let root = TestRoot::new("p25match-dirty-state");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let handle = host.runtime_handle().expect("共享运行时句柄");
        {
            let storage = handle
                .block_on(StorageService::open(
                    handle.clone(),
                    paths.clone(),
                    SqliteConfig::default(),
                    LogConfig::default(),
                ))
                .expect("打开隔离存储");
            let dirty_state = LauncherPersistedState {
                aliases: [
                    (PLUGIN_CENTER_SEARCH_ACTION_ID.to_owned(), "bad".to_owned()),
                    ("app:keep".to_owned(), "keep".to_owned()),
                ]
                .into_iter()
                .collect(),
                pinned_ids: vec![
                    PLUGIN_CENTER_SEARCH_ACTION_ID.to_owned(),
                    "app:keep".to_owned(),
                ],
                recent_ids: vec![
                    PLUGIN_CENTER_SEARCH_ACTION_ID.to_owned(),
                    "app:keep".to_owned(),
                ],
                history: vec![
                    LauncherHistoryEvent {
                        id: PLUGIN_CENTER_SEARCH_ACTION_ID.to_owned(),
                        query: Some("wx".to_owned()),
                    },
                    LauncherHistoryEvent {
                        id: "app:keep".to_owned(),
                        query: Some("keep".to_owned()),
                    },
                ],
                window_pinned: true,
                ..Default::default()
            };
            handle
                .block_on(storage.settings_set(
                    LAUNCHER_SETTINGS_NAMESPACE,
                    LAUNCHER_STATE_KEY,
                    serde_json::to_value(&dirty_state).expect("序列化脏启动器状态"),
                ))
                .expect("写入脏启动器状态");
            let mut settings = SettingsState::default();
            settings.custom.aliases = vec![
                AliasBinding {
                    item_id: PLUGIN_CENTER_SEARCH_ACTION_ID.to_owned(),
                    alias: "bad".to_owned(),
                },
                AliasBinding {
                    item_id: "app:keep".to_owned(),
                    alias: "keep".to_owned(),
                },
            ];
            settings.shortcut.item_shortcuts = vec![
                ItemShortcut {
                    item_id: PLUGIN_CENTER_SEARCH_ACTION_ID.to_owned(),
                    shortcut: "Ctrl+Alt+Shift+F11".to_owned(),
                },
                ItemShortcut {
                    item_id: "app:keep".to_owned(),
                    shortcut: "Ctrl+Alt+Shift+F12".to_owned(),
                },
            ];
            handle
                .block_on(storage.settings_set(
                    SETTINGS_NAMESPACE,
                    SETTINGS_KEY,
                    serde_json::to_value(&settings).expect("序列化脏设置"),
                ))
                .expect("写入脏设置");
        }

        let fake = Arc::new(FakePluginIntegration::default());
        let integration: Arc<dyn PluginIntegration> = fake.clone();
        let mut backend = start_backend_with_integration(&host, paths, apps, integration);
        let mut shell = FakeShell::new();
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
        ));
        let state = backend.state();
        assert_eq!(state.pinned_ids, vec!["app:keep"]);
        assert_eq!(state.recent_ids, vec!["app:keep"]);
        assert_eq!(state.history.len(), 1);
        assert_eq!(state.history[0].id, "app:keep");
        assert!(!state.aliases.contains_key(PLUGIN_CENTER_SEARCH_ACTION_ID));
        assert_eq!(
            state.aliases.get("app:keep").map(String::as_str),
            Some("keep")
        );
        assert!(state.window_pinned);
        assert!(
            !backend
                .catalog()
                .contains_key(PLUGIN_CENTER_SEARCH_ACTION_ID)
        );

        let storage = backend.storage.clone().expect("持久化存储已就绪");
        let stored_state = handle
            .block_on(storage.settings_get(LAUNCHER_SETTINGS_NAMESPACE, LAUNCHER_STATE_KEY))
            .expect("读取清理后启动器状态")
            .and_then(|value| serde_json::from_value::<LauncherPersistedState>(value).ok())
            .expect("清理后启动器状态可解析");
        assert_eq!(stored_state.pinned_ids, vec!["app:keep"]);
        assert_eq!(stored_state.recent_ids, vec!["app:keep"]);
        assert_eq!(stored_state.history.len(), 1);
        assert!(
            !stored_state
                .aliases
                .contains_key(PLUGIN_CENTER_SEARCH_ACTION_ID)
        );
        assert_eq!(
            stored_state.aliases.get("app:keep").map(String::as_str),
            Some("keep")
        );
        let stored_settings = handle
            .block_on(storage.settings_get(SETTINGS_NAMESPACE, SETTINGS_KEY))
            .expect("读取清理后设置")
            .and_then(|value| serde_json::from_value::<SettingsState>(value).ok())
            .expect("清理后设置可解析");
        assert!(
            stored_settings
                .custom
                .aliases
                .iter()
                .all(|binding| binding.item_id != PLUGIN_CENTER_SEARCH_ACTION_ID)
        );
        assert!(
            stored_settings
                .shortcut
                .item_shortcuts
                .iter()
                .all(|shortcut| shortcut.item_id != PLUGIN_CENTER_SEARCH_ACTION_ID)
        );
        assert!(
            stored_settings
                .custom
                .aliases
                .iter()
                .any(|binding| { binding.item_id == "app:keep" && binding.alias == "keep" })
        );
        assert!(
            stored_settings
                .shortcut
                .item_shortcuts
                .iter()
                .any(|shortcut| shortcut.item_id == "app:keep")
        );

        // 直接伪造事件也不能写入目录/固定/别名或转发独立快捷键请求。
        backend.handle_event(
            LauncherEvent::PinChanged {
                item: plugin_center_search_action(),
                pinned: true,
            },
            &mut shell,
        );
        assert_eq!(backend.state().pinned_ids, vec!["app:keep"]);
        assert!(
            !backend
                .catalog()
                .contains_key(PLUGIN_CENTER_SEARCH_ACTION_ID)
        );
        assert!(
            backend
                .set_alias(PLUGIN_CENTER_SEARCH_ACTION_ID, Some("bad"))
                .is_err()
        );
        assert!(
            !backend
                .state()
                .aliases
                .contains_key(PLUGIN_CENTER_SEARCH_ACTION_ID)
        );
        backend.handle_event(
            LauncherEvent::ShortcutRequested {
                item_id: PLUGIN_CENTER_SEARCH_ACTION_ID.to_owned(),
            },
            &mut shell,
        );
        assert!(
            fake.shortcut_requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
        );
        stop_backend(backend, host);
    }

    /// 即时结果与下组动作并存：查询只走受控即时计算通道，不执行任何普通插件动作；
    /// 只有用户选定即时结果后才路由到 execute_instant 并记录对应历史。
    #[test]
    fn instant_result_and_lower_actions_stay_separate_until_selected() {
        let root = TestRoot::new("p25match-instant-actions");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root.root).expect("隔离存储路径");
        let apps = root.root.join("apps");
        fs::create_dir_all(&apps).expect("创建隔离应用目录");
        let batch = fake_plugin_command(
            "runba.code-helper",
            "batch",
            "批量转换",
            &["empty", "text"],
            CommandMode::View,
            &["batch", "转换"],
            "codehelper",
        );
        let fake = Arc::new(FakePluginIntegration::default());
        {
            let mut commands = fake.commands.lock().unwrap();
            commands.push(batch.clone());
            commands.push(fake_plugin_command(
                "runba.code-helper",
                "transform",
                "编码转换",
                &["text"],
                CommandMode::Instant,
                &["base64", "编码"],
                "codehelper",
            ));
            commands.push(fake_plugin_command(
                "runba.qrcode",
                "generate",
                "生成二维码",
                &["empty", "text", "url"],
                CommandMode::View,
                &["qrcode", "二维码"],
                "qrcode",
            ));
        }
        *fake
            .instant_result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(InstantResult {
            expression: "SGVsbG8=".to_owned(),
            result: "Hello".to_owned(),
            open: batch.item.clone(),
        });
        let integration: Arc<dyn PluginIntegration> = fake.clone();
        let host = DesktopHost::boot(BootOptions::default()).expect("启动共享宿主");
        let mut backend = start_backend_with_integration(&host, paths, apps, integration);
        let mut shell = FakeShell::new();
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.ready()
                && backend
                    .catalog()
                    .contains_key("plugin:runba.code-helper:batch")
        ));
        backend.handle_event(
            LauncherEvent::QueryChanged {
                query: "SGVsbG8=".to_owned(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(10),
            |backend| backend.current_search().is_some_and(|search| {
                search.query == "SGVsbG8=" && search.instant.is_some() && !search.matches.is_empty()
            })
        ));
        let search = backend.current_search().expect("搜索结果已回填").clone();
        assert_eq!(
            search.instant.as_ref().map(|item| item.result.as_str()),
            Some("Hello")
        );
        assert!(
            !search
                .matches
                .iter()
                .any(|item| item.id == "plugin:runba.code-helper:batch"),
            "编码即时结果不应将批量文件命令当作匹配动作"
        );
        assert_eq!(
            fake.instant_queries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_slice(),
            &["SGVsbG8=".to_owned()]
        );
        assert!(
            fake.executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty(),
            "即时计算阶段不得执行普通下组动作"
        );
        assert_eq!(
            fake.context_match_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        let instant = search.instant.clone().expect("即时结果存在");
        let mut stale = instant.open.clone();
        stale.id = "plugin:other:view".to_owned();
        backend.handle_event(
            LauncherEvent::ExecuteInstant {
                expression: instant.expression.clone(),
                result: instant.result.clone(),
                open: stale,
            },
            &mut shell,
        );
        assert!(fake.instant_executions.lock().unwrap().is_empty());
        backend.handle_event(
            LauncherEvent::ExecuteInstant {
                expression: instant.expression.clone(),
                result: instant.result.clone(),
                open: instant.open.clone(),
            },
            &mut shell,
        );
        assert!(pump_until(
            &mut backend,
            &mut shell,
            Duration::from_secs(5),
            |backend| backend.state().history.iter().any(|event| {
                event.id == "plugin:runba.code-helper:batch" && event.query.is_none()
            })
        ));
        assert_eq!(
            fake.instant_executions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_slice(),
            &[(
                "SGVsbG8=".to_owned(),
                "Hello".to_owned(),
                "plugin:runba.code-helper:batch".to_owned()
            )]
        );
        assert!(
            fake.executed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty(),
            "选定即时结果后仍不得走普通动作执行通道"
        );
        assert!(
            fake.opened_centers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
        );
        stop_backend(backend, host);
    }
}
