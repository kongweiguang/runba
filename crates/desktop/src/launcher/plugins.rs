// @author kongweiguang

//! P17 真实桌面插件组合：一个 `PluginHostEngine` 同时驱动 P11 管理、P12 脚本、
//! P13 NSH 面板、P16 插件中心与 P21 设置。
//!
//! 线程边界：`initialize_services` 只在共享 Tokio 运行时的阻塞池执行，打开引擎、
//! 插件中心缓存与设置服务；命令执行、即时计算也在同一共享句柄的阻塞池运行，完成
//! 后通过回调回到启动器消息队列。只有打开窗口/嵌入面板等需要 GPUI 的动作进入
//! `HostAction` 队列，由 `LauncherRuntime::tick` 在主线程处理。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};

use runba_application::CancelToken;
use runba_contracts::{
    Action, ActionKind, CommandId, CommandMode, Context, ContextKind, ErrorCode, HttpUrl, Icon,
    IconKind, IconName, Output, OutputKind, PluginId, PluginRef, ResponseStatus, Runtime,
};
use runba_infrastructure::{StorageEnvironment, StoragePaths, StorageService};
use runba_launcher_view::{
    ActionFeedback, FeedbackAction, FeedbackKind, HostUiSession, HostUiUpdate, IconSpec,
    InstantResult, ItemKind, ItemSource, LauncherContext, LauncherItem, begin_host_ui_session,
    clear_host_ui_updates, end_host_ui_session, is_host_ui_session_active, push_host_ui_update,
};
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_center::{MarketConfig, PluginCenterBackend};
use runba_plugin_host::{
    ClipboardBackend, ClipboardFile, ClipboardHistoryContent, ClipboardHistoryImage,
    CommandRequest, HostAccessContext, PluginHostConfig, PluginHostEngine, RoutedCommand,
    UnsupportedClipboardBackend,
};
use runba_plugin_manager::{ManagerConfig, RegisteredCommand};
use runba_search::CommandItem;
use runba_settings_view::{
    SettingsService, SettingsState, clear_shortcut_setup_requests, request_settings_window_focus,
    request_shortcut_setup,
};
use tokio::runtime::Handle;

use super::integration::{
    HostAction, InstantCallback, PluginCallCallback, PluginCallResult, PluginCommand,
    PluginIntegration,
};
use super::resources::{DesktopHostCalls, DesktopHostServices, ExplicitResources};
use super::settings_host::DesktopSettingsHost;
use super::system::{DesktopSystemPort, system_port_for};
use super::update::UpdateRuntime;

/// 主界面粘贴允许的最大文本字节数；超过上限不回显正文也不交给插件，避免占满界面内存。
const MAX_LAUNCHER_CLIPBOARD_BYTES: usize = 1024 * 1024;
/// 剪贴板任务队列上限；工作线程串行执行，满时明确报排队繁忙而不无限占用内存。
const CLIPBOARD_QUEUE_CAPACITY: usize = 16;

/// 剪贴板工作线程消息；只接受纯闭包，由单线程按用户操作顺序串行执行。
type ClipboardTask = Box<dyn FnOnce() + Send>;

/// 单线程剪贴板执行器；首次需要时惰性创建，退出/恢复时丢弃发送端让其自行退出。
struct ClipboardWorker {
    sender: SyncSender<ClipboardTask>,
}

/// 复制请求排序状态；只有最新序号允许写系统剪贴板与回填反馈，旧响应直接丢弃。
#[derive(Default)]
struct CopyGate {
    session: Option<HostUiSession>,
    next_seq: u64,
    latest_seq: u64,
}

/// 粘贴请求排序状态；只有最新序号允许读取剪贴板与投递上下文，避免乱序覆盖新输入。
#[derive(Default)]
struct PasteGate {
    session: Option<HostUiSession>,
    next_seq: u64,
    latest_seq: u64,
}

/// 真实插件组合根；通过 `Arc<LivePlugins>` 注入 `LauncherStartOptions::integration`。
pub struct LivePlugins {
    environment: StorageEnvironment,
    system: Arc<dyn DesktopSystemPort>,
    resources: Arc<ExplicitResources>,
    clipboard: Mutex<Option<Arc<dyn ClipboardBackend>>>,
    /// 隔离验收注入的主界面剪贴板替身；只影响复制/粘贴入口，不改变插件权限服务绑定。
    host_clipboard_for_testing: Mutex<Option<Arc<dyn ClipboardBackend>>>,
    /// 当前宿主 UI 投递会话；退出/恢复结束旧会话，新会话令牌使迟到剪贴板任务全部失效。
    host_ui_session: Mutex<Option<HostUiSession>>,
    /// 当前生命周期内的有界串行剪贴板执行器；未触发剪贴板动作时不创建线程。
    clipboard_worker: Mutex<Option<ClipboardWorker>>,
    copy_gate: Arc<Mutex<CopyGate>>,
    paste_gate: Arc<Mutex<PasteGate>>,
    nsh_services: Mutex<Option<Arc<DesktopHostServices>>>,
    handle: Mutex<Option<Handle>>,
    engine: Mutex<Option<Arc<PluginHostEngine>>>,
    center: Mutex<Option<PluginCenterBackend>>,
    settings: Mutex<Option<SettingsService>>,
    initial_settings: Mutex<Option<SettingsState>>,
    host: Arc<DesktopSettingsHost>,
    host_actions: Mutex<VecDeque<HostAction>>,
    host_actions_wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    market_override: Mutex<Option<MarketConfig>>,
    instant_cancel: Mutex<Option<CancelToken>>,
    update: UpdateRuntime,
    update_profile: Mutex<String>,
    update_portable: AtomicBool,
    shutdown_started: AtomicBool,
}

impl Default for LivePlugins {
    /// 默认使用正式（当前未配置站点）市场配置；真实启动与隔离测试数据都不访问网络。
    fn default() -> Self {
        Self::new()
    }
}

impl LivePlugins {
    /// 创建默认隔离环境组合，供 P17/P10 验收与单元测试使用；不触碰真实系统能力。
    /// 正式 CLI 必须通过 `for_environment(StorageEnvironment::Production)` 构造真实适配器。
    pub fn new() -> Self {
        Self::for_environment(StorageEnvironment::Test)
    }

    /// 按 P06 存储环境构造组合：Test 使用隔离系统端口，非 Test 装配真实系统端口。
    pub fn for_environment(environment: StorageEnvironment) -> Self {
        Self {
            environment,
            system: system_port_for(environment),
            resources: Arc::new(ExplicitResources::new()),
            clipboard: Mutex::new(None),
            host_clipboard_for_testing: Mutex::new(None),
            host_ui_session: Mutex::new(Some(begin_host_ui_session())),
            clipboard_worker: Mutex::new(None),
            copy_gate: Arc::new(Mutex::new(CopyGate::default())),
            paste_gate: Arc::new(Mutex::new(PasteGate::default())),
            nsh_services: Mutex::new(None),
            handle: Mutex::new(None),
            engine: Mutex::new(None),
            center: Mutex::new(None),
            settings: Mutex::new(None),
            initial_settings: Mutex::new(None),
            host: Arc::new(DesktopSettingsHost::new()),
            host_actions: Mutex::new(VecDeque::new()),
            host_actions_wake: Mutex::new(None),
            market_override: Mutex::new(None),
            instant_cancel: Mutex::new(None),
            update: UpdateRuntime::new(),
            update_profile: Mutex::new("default".to_owned()),
            update_portable: AtomicBool::new(false),
            shutdown_started: AtomicBool::new(false),
        }
    }

    /// 使用显式市场配置构造 Test 环境组合（验收注入临时签名站点，不修改正式默认）。
    pub fn with_market(market: MarketConfig) -> Self {
        let plugins = Self::new();
        *lock(&plugins.market_override) = Some(market);
        plugins
    }

    /// 仅隔离验收注入主界面复制/粘贴使用的内存替身。
    ///
    /// 正式生产路径必须保持未注入，继续走 P06 环境绑定的剪贴板适配器；Test 环境的
    /// 插件权限绑定保持全拒绝，因此测试只验证替身行为，不会触达真实系统剪贴板。
    pub fn set_host_clipboard_for_testing(&self, backend: Arc<dyn ClipboardBackend>) {
        *lock(&self.host_clipboard_for_testing) = Some(backend);
    }

    /// 配置生产更新交接所需的实例 profile 与安装形态。
    ///
    /// 便携版必须在启动初始化前显式标记，更新入口才能改为保留 data/ 的手动引导，
    /// 而不是把安装版 setup 当作便携升级路径。
    pub fn configure_update_runtime(&self, profile: &str, portable: bool) {
        let profile = profile.trim();
        *lock(&self.update_profile) = if profile.is_empty() {
            "default".to_owned()
        } else {
            profile.to_owned()
        };
        self.update_portable.store(portable, Ordering::SeqCst);
    }

    /// 当前组合根是否标记为便携版更新模式；供 CLI 接线测试核对。
    pub fn update_portable(&self) -> bool {
        self.update_portable.load(Ordering::SeqCst)
    }

    /// 当前组合根传递的更新实例 profile；供 CLI 接线测试核对。
    pub fn update_profile(&self) -> String {
        lock(&self.update_profile).clone()
    }

    /// 安装桌面主循环唤醒回调；设置端口、设置副作用与后台插件宿主动作共用。
    pub fn set_wake_notifier(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.host.set_wake_notifier(Arc::clone(&wake));
        if let Some(settings) = self.settings_service() {
            settings.set_wake_notifier(Arc::clone(&wake));
        }
        *lock(&self.host_actions_wake) = Some(wake);
    }

    /// 排队一个宿主动作并在释放队列锁后唤醒桌面主循环。
    fn push_host_action(&self, action: HostAction) {
        lock(&self.host_actions).push_back(action);
        let wake = lock(&self.host_actions_wake).clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// 返回当前系统端口；验收据此核对开机启动与自定义动作的真实结果。
    pub fn system_port(&self) -> Arc<dyn DesktopSystemPort> {
        self.system.clone()
    }

    /// 当前显式资源句柄数；验收用于确认禁用/卸载/关闭后句柄不会滞留。
    pub fn explicit_resource_count(&self) -> usize {
        self.resources.len()
    }

    /// 当前未过期的剪贴板图片暂存数；验收用于确认替换、过期与退出回收。
    pub fn staged_clipboard_count(&self) -> usize {
        self.resources.staged_clipboard_count()
    }

    /// 按当前活动插件版本清理显式资源句柄；禁用、卸载、升级后旧句柄立即失效。
    pub fn prune_explicit_resources(&self, active: &HashMap<String, String>) {
        self.resources.prune_active(active);
    }

    /// 权限变更后立即撤销指定插件的显式句柄；授权收窄不能继续读取旧上下文资源。
    pub fn revoke_explicit_resources_for(&self, plugin_id: &str) {
        self.resources.revoke_plugin(plugin_id);
    }

    /// 从唯一 P11 管理器列出当前 Active 插件及版本并清理旧显式句柄。
    ///
    /// P11 是该信息的唯一权威；资源包装层只据此淘汰失效条目，不自行猜测插件状态。
    pub fn prune_resources_from_manager(&self) {
        let Some(engine) = lock(&self.engine).clone() else {
            self.resources.clear();
            return;
        };
        let active: HashMap<String, String> = engine
            .manager()
            .list_plugins()
            .into_iter()
            .filter(|summary| summary.state == runba_plugin_manager::PluginState::Active)
            .map(|summary| (summary.id, summary.version))
            .collect();
        self.resources.prune_active(&active);
    }

    /// 返回当前共享剪贴板绑定副本；未初始化时提供明确拒绝的隔离后端。
    fn clipboard_binding(&self) -> Arc<dyn ClipboardBackend> {
        lock(&self.clipboard)
            .clone()
            .unwrap_or_else(|| Arc::new(UnsupportedClipboardBackend))
    }

    /// 返回共享引擎副本供验收与诊断查看真实 P11/P12/P13 状态。
    pub fn engine(&self) -> Option<Arc<PluginHostEngine>> {
        lock(&self.engine).clone()
    }

    /// 返回共享插件中心后台句柄；未初始化或启动失败时为 None。
    pub fn center_backend(&self) -> Option<PluginCenterBackend> {
        lock(&self.center).clone()
    }

    /// 返回共享设置服务句柄；与启动器/插件中心使用同一 P11 管理器与 P06 存储。
    pub fn settings_service(&self) -> Option<SettingsService> {
        lock(&self.settings).clone()
    }

    /// 返回设置宿主通道，供 `LauncherRuntime` 在主线程处理应用/回读请求。
    pub fn settings_host(&self) -> Arc<DesktopSettingsHost> {
        self.host.clone()
    }

    /// 读取初始化时从 P06 载入的设置快照；启动就绪后用于应用主题/宽度/快捷键等。
    pub fn initial_settings(&self) -> Option<SettingsState> {
        lock(&self.initial_settings).clone()
    }

    /// 停止所有插件实例并释放脚本工作进程/NSH 实例；幂等，供退出前调用。
    pub fn shutdown(&self) {
        if self.shutdown_started.swap(true, Ordering::SeqCst) {
            return;
        }
        self.update.shutdown();
        if let Some(session) = lock(&self.host_ui_session).take() {
            end_host_ui_session(session);
        } else {
            clear_host_ui_updates();
        }
        lock(&self.clipboard_worker).take();
        clear_shortcut_setup_requests();
        if let Some(cancel) = lock(&self.instant_cancel).take() {
            cancel.cancel();
        }
        self.host.close();
        let engine = lock(&self.engine).take();
        // 退出时同样结束设置生命周期并等待旧 worker 退出，避免关闭后继续写配置。
        if let Some(settings) = lock(&self.settings).take() {
            settings.close_for_restore_and_wait();
            drop(settings);
        }
        lock(&self.center).take();
        lock(&self.nsh_services).take();
        lock(&self.clipboard).take();
        if let Some(engine) = engine {
            let report = engine.shutdown();
            let _ = report;
        }
        self.resources.clear();
    }

    /// 为完整数据库恢复释放引擎、设置与插件中心句柄，但保留桌面设置通道与后端句柄。
    ///
    /// P06 恢复要求没有活动 SQLite 连接；因此恢复前必须先关闭唯一引擎及其管理器、
    /// 插件中心和设置服务。恢复后由后端重新初始化同一组合根，不复用旧插件代次。
    pub fn release_for_restore(&self) {
        self.update.shutdown();
        if let Some(session) = lock(&self.host_ui_session).take() {
            end_host_ui_session(session);
        } else {
            clear_host_ui_updates();
        }
        lock(&self.clipboard_worker).take();
        clear_shortcut_setup_requests();
        if let Some(cancel) = lock(&self.instant_cancel).take() {
            cancel.cancel();
        }
        let engine = lock(&self.engine).take();
        // 先关闭并在后台等待设置生命周期结束，再释放引擎/存储；旧 worker 不跨恢复写入。
        if let Some(settings) = lock(&self.settings).take() {
            settings.close_for_restore_and_wait();
            drop(settings);
        }
        lock(&self.center).take();
        lock(&self.nsh_services).take();
        lock(&self.clipboard).take();
        if let Some(engine) = engine {
            let _ = engine.shutdown();
        }
        self.resources.clear();
        lock(&self.initial_settings).take();
        self.host_actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// 取消进行中的即时计算并清空令牌；只在主线程/退出路径调用。
    pub fn cancel_instant(&self) {
        if let Some(cancel) = lock(&self.instant_cancel).take() {
            cancel.cancel();
        }
    }

    /// 安全读取内部锁；锁中毒时仍返回内部状态，避免一次 panic 让插件入口永久失效。
    fn handle(&self) -> Option<Handle> {
        lock(&self.handle).clone()
    }

    /// 当前宿主 UI 投递会话；退出/恢复结束后为 None，旧任务与旧入口均不得再写界面。
    fn current_host_session(&self) -> Option<HostUiSession> {
        *lock(&self.host_ui_session)
    }

    /// 取当前主循环唤醒回调；每次用户动作捕获一份，后台完成后只唤醒不加锁阻塞。
    fn current_wake(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        lock(&self.host_actions_wake).clone()
    }

    /// 将任务投递到有界串行剪贴板工作线程；队列满或线程不可用时返回可重试原因。
    fn enqueue_clipboard(&self, task: ClipboardTask) -> Result<(), String> {
        let sender = {
            let mut guard = lock(&self.clipboard_worker);
            if guard.is_none() {
                let (sender, receiver) = sync_channel::<ClipboardTask>(CLIPBOARD_QUEUE_CAPACITY);
                std::thread::Builder::new()
                    .name("runba-clipboard-actions".to_owned())
                    .spawn(move || {
                        while let Ok(task) = receiver.recv() {
                            task();
                        }
                    })
                    .map_err(|error| format!("无法创建剪贴板工作线程：{error}"))?;
                *guard = Some(ClipboardWorker { sender });
            }
            guard
                .as_ref()
                .map(|worker| worker.sender.clone())
                .ok_or_else(|| "剪贴板工作线程尚未就绪，请稍后重试。".to_owned())?
        };
        match sender.try_send(task) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err("剪贴板操作排队已满，请稍后重试。".to_owned()),
            Err(TrySendError::Disconnected(_)) => {
                lock(&self.clipboard_worker).take();
                Err("剪贴板工作线程不可用，请稍后重试。".to_owned())
            }
        }
    }

    /// 解析主界面复制/粘贴使用的剪贴板后端；测试注入优先，否则沿用 P06 环境绑定。
    ///
    /// 夹具初始化前返回明确可重试提示，而不是把“未就绪”伪装成空剪贴板或成功写入。
    fn host_clipboard_backend(&self) -> Result<Arc<dyn ClipboardBackend>, String> {
        if let Some(backend) = lock(&self.host_clipboard_for_testing).clone() {
            return Ok(backend);
        }
        lock(&self.clipboard)
            .clone()
            .ok_or_else(|| "剪贴板服务尚未就绪，请稍后重试或重新启动 Runba。".to_owned())
    }

    /// 当前活动命令的原始 P11 注册项；用于路由前解析模式、清单与权限收窄。
    fn active_registered(&self, plugin_id: &str, command_id: &str) -> Option<RegisteredCommand> {
        let engine = lock(&self.engine).clone()?;
        engine
            .manager()
            .active_commands()
            .into_iter()
            .find(|command| command.plugin_id == plugin_id && command.command_id == command_id)
    }

    /// 根据注册命令构造启动器目录/搜索/上下文共用条目。
    fn build_plugin_command(command: &RegisteredCommand) -> PluginCommand {
        let icon_name = plugin_icon_name(&command.plugin_id);
        let plugin_ref = PluginRef {
            plugin_id: PluginId(command.plugin_id.clone()),
            command_id: CommandId(command.command_id.clone()),
        };
        let action = Action {
            kind: ActionKind::InvokeCommand,
            app_id: None,
            arguments: None,
            command_id: Some(CommandId(command.command_id.clone())),
            path: None,
            plugin_id: Some(PluginId(command.plugin_id.clone())),
            sensitive: None,
            text: None,
            url: None,
        };
        let mut search = CommandItem::plugin(plugin_ref, command.title.clone(), action)
            .with_keywords(command.keywords.iter().cloned())
            .with_icon(Icon {
                kind: IconKind::Builtin,
                app_id: None,
                handle: None,
                name: Some(IconName(icon_name.clone())),
            });
        if let Some(description) = &command.description {
            search = search.with_subtitle(description.clone());
        }
        let accepts: Vec<String> = command
            .accepts
            .iter()
            .map(|kind| kind.as_str().to_owned())
            .collect();
        let item_id = format!("plugin:{}:{}", command.plugin_id, command.command_id);
        let item = LauncherItem {
            id: item_id,
            title: command.title.clone(),
            subtitle: command.description.clone(),
            icon: IconSpec::Named(icon_name),
            kind: ItemKind::Command,
            source: ItemSource::Plugin,
            target: Some(command.plugin_id.clone()),
            accepts: accepts.clone(),
            highlights: Vec::new(),
        };
        PluginCommand {
            search,
            item,
            accepts,
            mode: command.mode,
            plugin_id: command.plugin_id.clone(),
            command_id: command.command_id.clone(),
        }
    }

    /// 解析已选条目中的插件命令键；只接受稳定 `plugin:<pluginId>:<commandId>` ID。
    fn parse_item_command(item: &LauncherItem) -> Option<(String, String)> {
        let rest = item.id.strip_prefix("plugin:")?;
        let (plugin_id, command_id) = rest.split_once(':')?;
        (!plugin_id.is_empty() && !command_id.is_empty())
            .then(|| (plugin_id.to_owned(), command_id.to_owned()))
    }

    /// 把文本/网址 LauncherContext 转换成 v1 上下文；文件/图片必须走显式资源签发。
    fn context_from_launcher(context: &LauncherContext) -> Result<Context, String> {
        match context.kind {
            runba_launcher_view::ContextKind::Text => {
                Ok(text_context(ContextKind::Text, &context.input)?)
            }
            runba_launcher_view::ContextKind::Json => {
                Ok(text_context(ContextKind::Json, &context.input)?)
            }
            runba_launcher_view::ContextKind::Url => {
                if !context.input.starts_with("http://") && !context.input.starts_with("https://") {
                    return Err("链接上下文必须是 http/https 地址".to_owned());
                }
                Ok(Context {
                    kind: ContextKind::Url,
                    handle: None,
                    handles: None,
                    text: None,
                    url: Some(HttpUrl(context.input.clone())),
                })
            }
            runba_launcher_view::ContextKind::File
            | runba_launcher_view::ContextKind::Files
            | runba_launcher_view::ContextKind::Image => {
                Err("文件/图片上下文必须由宿主签发受控资源句柄".to_owned())
            }
        }
    }

    /// 为已选命令构造 v1 上下文：显式内容优先，其次按命令 accepts 从查询生成必要内容。
    ///
    /// 文件/图片显式上下文先由桌面资源表绑定插件、版本与授权代次签发句柄；
    /// 普通搜索不会调用这里，避免把内容广播给未选中插件。
    fn context_for_command(
        &self,
        descriptor: &runba_plugin_manager::RuntimeDescriptor,
        command: &RegisteredCommand,
        explicit: Option<&LauncherContext>,
        query: &str,
        fallback_text: &str,
    ) -> Result<Context, String> {
        if let Some(context) = explicit {
            let key = context.kind.accepts_key();
            if !command.accepts.iter().any(|kind| kind.as_str() == key) {
                return Err(format!(
                    "命令“{}”不接受当前内容类型（{}）",
                    command.title, key
                ));
            }
            if matches!(
                context.kind,
                runba_launcher_view::ContextKind::File
                    | runba_launcher_view::ContextKind::Files
                    | runba_launcher_view::ContextKind::Image
            ) {
                return self.resources.issue_launcher_context(
                    &descriptor.plugin_id,
                    &descriptor.version,
                    descriptor.authorization.epoch,
                    context,
                );
            }
            return Self::context_from_launcher(context);
        }
        let trimmed = query.trim();
        if trimmed.is_empty() {
            if command.accepts.contains(&ContextKind::Empty) {
                return Ok(empty_context());
            }
            let fallback = if fallback_text.trim().is_empty() {
                command.title.clone()
            } else {
                fallback_text.trim().to_owned()
            };
            if command.accepts.contains(&ContextKind::Text) {
                return text_context(ContextKind::Text, &fallback);
            }
            if command.accepts.contains(&ContextKind::Expression) {
                return text_context(ContextKind::Expression, &fallback);
            }
            return Err(format!(
                "命令“{}”需要实际输入，不能在空输入下执行",
                command.title
            ));
        }
        let best_kind = select_context_kind(&command.accepts, trimmed).ok_or_else(|| {
            format!(
                "命令“{}”不接受当前输入（可用：{}）",
                command.title,
                command
                    .accepts
                    .iter()
                    .map(|kind| kind.as_str())
                    .collect::<Vec<_>>()
                    .join("、")
            )
        })?;
        match best_kind {
            ContextKind::Url => Ok(Context {
                kind: ContextKind::Url,
                handle: None,
                handles: None,
                text: None,
                url: Some(HttpUrl(trimmed.to_owned())),
            }),
            ContextKind::Empty => Ok(empty_context()),
            kind => Ok(text_context(kind, trimmed)?),
        }
    }

    /// 查找某插件第一个 view 命令完整元数据，供“立即使用”打开对应面板。
    pub(crate) fn view_command_for_plugin(&self, plugin_id: &str) -> Option<PluginCommand> {
        let engine = lock(&self.engine).clone()?;
        engine
            .manager()
            .active_commands()
            .into_iter()
            .find(|command| command.plugin_id == plugin_id && command.mode == CommandMode::View)
            .map(|command| Self::build_plugin_command(&command))
    }

    /// 查找某插件首个活动命令条目，供“立即使用”在无界面插件时触发默认命令。
    pub(crate) fn first_command_for_plugin(&self, plugin_id: &str) -> Option<PluginCommand> {
        let engine = lock(&self.engine).clone()?;
        engine
            .manager()
            .active_commands()
            .into_iter()
            .find(|command| command.plugin_id == plugin_id)
            .map(|command| Self::build_plugin_command(&command))
    }

    /// 在当前查询上异步执行所有适配的即时命令；完成回调携带查询代次，迟到结果由后端丢弃。
    fn spawn_instant(&self, query: String, generation: u64, done: InstantCallback) {
        let Some(handle) = self.handle() else {
            done(generation, None);
            return;
        };
        let Some(engine) = lock(&self.engine).clone() else {
            done(generation, None);
            return;
        };
        let cancel = CancelToken::new();
        if let Some(previous) = lock(&self.instant_cancel).replace(cancel.clone()) {
            previous.cancel();
        }
        let commands = engine.manager().active_commands();
        let resources = self.resources.clone();
        let clipboard = self.clipboard_binding();
        handle.spawn_blocking(move || {
            let result =
                compute_instant(&engine, &resources, &clipboard, &commands, &query, &cancel);
            done(generation, result);
        });
    }

    /// 发起非 NSH 面板命令的后台执行；最终结果通过回调送回启动器后端。
    fn spawn_script_command(
        &self,
        item_id: String,
        query: String,
        plugin_id: String,
        command_id: String,
        context: Context,
        done: PluginCallCallback,
    ) {
        let Some(handle) = self.handle() else {
            done(PluginCallResult::Failed {
                title: None,
                reason: "共享运行时尚未就绪，无法执行插件命令".to_owned(),
            });
            return;
        };
        let Some(engine) = lock(&self.engine).clone() else {
            done(PluginCallResult::Failed {
                title: None,
                reason: "插件宿主引擎尚未就绪".to_owned(),
            });
            return;
        };
        let _ = (item_id, query);
        let resources = self.resources.clone();
        let clipboard = self.clipboard_binding();
        handle.spawn_blocking(move || {
            let result = execute_script_command(
                &engine,
                &resources,
                &clipboard,
                &plugin_id,
                &command_id,
                context,
            );
            done(result);
        });
    }
}

impl PluginIntegration for LivePlugins {
    /// 从同一 P11 管理器读取活动命令并构造搜索/目录/上下文共用元数据。
    fn commands(&self) -> Vec<PluginCommand> {
        let Some(engine) = lock(&self.engine).clone() else {
            return Vec::new();
        };
        engine
            .manager()
            .active_commands()
            .iter()
            .map(Self::build_plugin_command)
            .collect()
    }

    /// 仅按清单 accepts 匹配上下文命令，不读取拖入文件或剪贴板内容。
    fn context_matches(&self, context: &LauncherContext) -> Vec<LauncherItem> {
        let key = context.kind.accepts_key();
        let Some(engine) = lock(&self.engine).clone() else {
            return Vec::new();
        };
        engine
            .manager()
            .active_commands()
            .into_iter()
            .filter(|command| command.accepts.iter().any(|kind| kind.as_str() == key))
            .map(|command| {
                Self::build_plugin_command(&command)
                    .item
                    .without_highlights()
            })
            .collect()
    }

    /// 选中插件条目：NSH view 排入主线程打开面板，其余命令在共享阻塞池执行。
    fn start_execute(
        &self,
        item: &LauncherItem,
        context: Option<&LauncherContext>,
        query: &str,
        done: PluginCallCallback,
    ) {
        let Some((plugin_id, command_id)) = Self::parse_item_command(item) else {
            done(PluginCallResult::Failed {
                title: None,
                reason: "该条目不是可执行的插件命令".to_owned(),
            });
            return;
        };
        let Some(registered) = self.active_registered(&plugin_id, &command_id) else {
            done(PluginCallResult::Failed {
                title: None,
                reason: "插件命令已卸载或禁用，请刷新后重试".to_owned(),
            });
            return;
        };
        let Some(engine) = lock(&self.engine).clone() else {
            done(PluginCallResult::Failed {
                title: None,
                reason: "插件宿主引擎尚未就绪".to_owned(),
            });
            return;
        };
        let descriptor = match engine.resolve_descriptor(&plugin_id) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                done(PluginCallResult::Failed {
                    title: Some(item.title.clone()),
                    reason: error.message().to_owned(),
                });
                return;
            }
        };
        let context =
            match self.context_for_command(&descriptor, &registered, context, query, &item.title) {
                Ok(context) => context,
                Err(reason) => {
                    done(PluginCallResult::Failed {
                        title: Some(item.title.clone()),
                        reason,
                    });
                    return;
                }
            };
        let command_mode = descriptor
            .manifest
            .commands
            .iter()
            .find(|command| command.id.as_str() == command_id)
            .map(|command| command.mode);
        if descriptor.runtime == Runtime::Nsh && command_mode == Some(CommandMode::View) {
            self.push_host_action(HostAction::OpenNshPanel {
                item_id: item.id.clone(),
                query: query.to_owned(),
                plugin_id,
                command_id,
                context: Box::new(context),
                done,
            });
            return;
        }
        self.spawn_script_command(
            item.id.clone(),
            query.to_owned(),
            plugin_id,
            command_id,
            context,
            done,
        );
    }

    /// 同步入口仅供旧代码/测试显式调用；真实异步执行走 `start_execute`。
    fn execute(&self, _item: &LauncherItem) -> Result<(), String> {
        Err("真实插件命令必须通过共享执行器异步执行".to_owned())
    }

    /// 只在查询适配清单声明为 instant 的命令时执行即时计算；取消上一轮并丢弃迟到结果。
    fn start_instant(&self, query: &str, generation: u64, done: InstantCallback) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            done(generation, None);
            return;
        }
        self.spawn_instant(trimmed.to_owned(), generation, done);
    }

    /// 回车执行即时结果：按打开目标重新路由（面板打开面板，脚本按原表达式执行）。
    ///
    /// 不直接把表达式构造成固定 Text 上下文，而是交给命令 accepts 选择合适
    /// 类型，避免只接受 Expression 的计算类插件在回车时被误判类型不符。
    fn execute_instant(
        &self,
        expression: &str,
        _result: &str,
        open: &LauncherItem,
        done: PluginCallCallback,
    ) {
        self.start_execute(open, None, expression, done);
    }

    /// 排队打开插件中心，由主线程创建独立窗口。
    fn open_plugin_center(&self, query: Option<&str>) {
        self.push_host_action(HostAction::OpenPluginCenter {
            query: query.map(str::to_owned),
            import: None,
        });
    }

    /// 拖入本地 `.runba`：打开插件中心并立即进入后台预检。
    fn open_plugin_package(&self, path: PathBuf) {
        self.push_host_action(HostAction::OpenPluginCenter {
            query: None,
            import: Some(path),
        });
    }

    /// 取消当前即时计算令牌，避免旧查询继续占用工作进程。
    fn cancel_instant(&self) {
        LivePlugins::cancel_instant(self);
    }

    /// 排队打开设置窗口；普通入口先清空遗留快捷键定位意图，避免旧请求意外改页。
    fn open_settings(&self) {
        clear_shortcut_setup_requests();
        // 设置窗口已存在时运行时会直接返回；置前意图由已打开视图的轮询消费，避免点击无响应。
        request_settings_window_focus();
        self.push_host_action(HostAction::OpenSettings);
    }

    /// 从条目菜单请求独立快捷键：校验命令仍有效后把意图排给设置窗口并打开设置。
    ///
    /// 主窗口不直接写设置库或注册系统热键；真正的保存/事务回滚仍由 P21 设置服务与
    /// 平台事务式 `set_item_shortcuts` 完成，失败时可从反馈条重试该入口。
    fn request_shortcut(&self, item_id: &str) {
        if self.shutdown_started.load(Ordering::SeqCst) {
            return;
        }
        let Some(session) = self.current_host_session() else {
            return;
        };
        let wake = self.current_wake();
        let item_id = item_id.trim();
        let fail = |title: &str, detail: &str| {
            push_ui_updates_for_session(
                session,
                &wake,
                vec![HostUiUpdate::Feedback(ActionFeedback {
                    kind: FeedbackKind::Error,
                    title: title.to_owned(),
                    detail: Some(detail.to_owned()),
                    action: Some(FeedbackAction::RetryShortcut),
                })],
            );
        };
        if item_id.is_empty() {
            fail("无法设置独立快捷键", "该条目缺少稳定标识，请刷新后重试。");
            return;
        }
        if let Some(rest) = item_id.strip_prefix("plugin:") {
            let Some((plugin_id, command_id)) = rest.split_once(':') else {
                fail("无法设置独立快捷键", "该插件条目标识无效，请刷新后重试。");
                return;
            };
            if self.active_registered(plugin_id, command_id).is_none() {
                fail(
                    "无法设置独立快捷键",
                    "该插件命令已卸载或禁用，请刷新后在设置中选择可用条目。",
                );
                return;
            }
        }
        if self.settings_service().is_none() {
            fail(
                "无法设置独立快捷键",
                "设置服务尚未就绪，请稍后重试或重新启动 Runba。",
            );
            return;
        }
        request_shortcut_setup(item_id);
        request_settings_window_focus();
        self.push_host_action(HostAction::OpenSettings);
    }

    /// 在用户显式选择复制菜单后异步写入剪贴板，并把成功/可重试失败反馈回主窗口。
    ///
    /// 复制请求按递增序号串行执行：若同一时刻连续复制多个目标，只有最新请求实际写
    /// 系统剪贴板并回填反馈，旧响应即使迟到或失败也不会覆盖新回执。
    fn copy_text(&self, text: &str, label: &str) {
        if self.shutdown_started.load(Ordering::SeqCst) {
            return;
        }
        let Some(session) = self.current_host_session() else {
            return;
        };
        let wake = self.current_wake();
        let label = if label.trim().is_empty() {
            "已复制".to_owned()
        } else {
            label.to_owned()
        };
        let gate = Arc::clone(&self.copy_gate);
        let seq = {
            let mut guard = lock(&gate);
            if guard.session != Some(session) {
                guard.session = Some(session);
                guard.next_seq = 0;
                guard.latest_seq = 0;
            }
            guard.next_seq = guard.next_seq.wrapping_add(1).max(1);
            guard.latest_seq = guard.next_seq;
            guard.latest_seq
        };
        let push_immediate = |feedback: ActionFeedback| {
            push_ui_updates_for_session(session, &wake, vec![HostUiUpdate::Feedback(feedback)]);
        };
        if text.is_empty() {
            push_immediate(copy_failure_feedback(&label, "没有可复制的文本。", false));
            return;
        }
        if text.len() > MAX_LAUNCHER_CLIPBOARD_BYTES {
            push_immediate(copy_failure_feedback(
                &label,
                "目标文本超过 1 MiB 上限，未写入剪贴板。",
                false,
            ));
            return;
        }
        let backend = match self.host_clipboard_backend() {
            Ok(backend) => backend,
            Err(detail) => {
                push_immediate(copy_failure_feedback(&label, &detail, true));
                return;
            }
        };
        let task = CopyTask {
            session,
            seq,
            gate,
            backend,
            text: text.to_owned(),
            label: label.clone(),
            wake: wake.clone(),
        };
        if let Err(detail) = self.enqueue_clipboard(Box::new(move || task.run())) {
            push_immediate(copy_failure_feedback(&label, &detail, true));
        }
    }

    /// 仅在用户显式 Ctrl+V/点击重试后读取剪贴板文本，并回填可移除上下文或可重试反馈。
    ///
    /// 读取按最新请求序号串行执行：旧请求排队时直接跳过读取，已开始的旧响应在回填前
    /// 再次核对序号，只有最新一次显式粘贴能把内容交给主窗口。
    fn paste_requested(&self, request_token: u64) {
        if self.shutdown_started.load(Ordering::SeqCst) {
            return;
        }
        let Some(session) = self.current_host_session() else {
            return;
        };
        // 只清理过期暂存，不提前清掉仍显示的有效图片上下文；新结果成功时再替换。
        self.resources.prune_expired_staged_clipboard();
        let wake = self.current_wake();
        let gate = Arc::clone(&self.paste_gate);
        let seq = {
            let mut guard = lock(&gate);
            if guard.session != Some(session) {
                guard.session = Some(session);
                guard.next_seq = 0;
                guard.latest_seq = 0;
            }
            guard.next_seq = guard.next_seq.wrapping_add(1).max(1);
            guard.latest_seq = guard.next_seq;
            guard.latest_seq
        };
        let backend = match self.host_clipboard_backend() {
            Ok(backend) => backend,
            Err(detail) => {
                push_ui_updates_for_session(
                    session,
                    &wake,
                    vec![HostUiUpdate::PasteFailed {
                        token: request_token,
                        feedback: ActionFeedback {
                            kind: FeedbackKind::Error,
                            title: "无法读取剪贴板".to_owned(),
                            detail: Some(detail),
                            action: Some(FeedbackAction::RetryPaste),
                        },
                    }],
                );
                return;
            }
        };
        let task = PasteTask {
            session,
            seq,
            request_token,
            gate,
            backend,
            resources: self.resources.clone(),
            wake: wake.clone(),
        };
        if let Err(detail) = self.enqueue_clipboard(Box::new(move || task.run())) {
            push_ui_updates_for_session(
                session,
                &wake,
                vec![HostUiUpdate::PasteFailed {
                    token: request_token,
                    feedback: ActionFeedback {
                        kind: FeedbackKind::Error,
                        title: "无法读取剪贴板".to_owned(),
                        detail: Some(detail),
                        action: Some(FeedbackAction::RetryPaste),
                    },
                }],
            );
        }
    }

    /// P24 手动检查更新：Production 在共享阻塞池执行并显示原生消息框；
    /// Test/Development、未初始化或退出流程中不弹桌面、不访问网络。
    fn check_updates(&self) {
        if self.shutdown_started.load(Ordering::SeqCst) {
            return;
        }
        let Some(handle) = self.handle() else {
            return;
        };
        let locale = self.system.system_locale();
        let _ = self.update.check(&handle, &locale);
    }

    /// 排空待主线程处理的窗口/面板动作。
    fn take_host_actions(&self) -> Vec<HostAction> {
        let mut guard = lock(&self.host_actions);
        guard.drain(..).collect()
    }

    /// 暴露组合根给 `LauncherRuntime` 访问共享引擎、窗口服务与设置宿主通道。
    fn as_live_plugins(&self) -> Option<&LivePlugins> {
        Some(self)
    }

    /// 在共享阻塞池上打开唯一 `PluginHostEngine`，并装配插件中心与设置服务。
    ///
    /// 先按 P06 环境构造 P17k 绑定（Test 显式拒绝所有系统能力），再用桌面包装拦截
    /// 显式资源句柄；其余方法仍委托同一 P17h 栈，P12/P13/P11 共享唯一管理器。
    fn initialize_services(
        &self,
        handle: Handle,
        storage: StorageService,
        paths: StoragePaths,
    ) -> Result<(), String> {
        if lock(&self.engine).is_some() {
            return Ok(());
        }
        if lock(&self.host_ui_session).is_none() {
            *lock(&self.host_ui_session) = Some(begin_host_ui_session());
        }
        self.shutdown_started.store(false, Ordering::SeqCst);
        let update_state_dir = paths.data_dir().join("update");
        let update_cache_dir = paths.cache_dir().join("update");
        let bindings = super::native_services::bindings(paths.environment());
        let clipboard = bindings.clipboard.clone();
        let nsh_services = Arc::new(DesktopHostServices::new(
            self.resources.clone(),
            clipboard.clone(),
        ));
        let market = lock(&self.market_override)
            .take()
            .unwrap_or_else(|| MarketConfig::production(paths.cache_dir().join("plugin-center")));
        let mut config = PluginHostConfig {
            manager: ManagerConfig {
                host_version: env!("CARGO_PKG_VERSION").to_owned(),
                ..ManagerConfig::default()
            },
            ..PluginHostConfig::default()
        };
        config.host_services = nsh_services.clone();
        // P20m：按 P06 存储环境注入剪贴板历史端口；LivePlugins 或路径任一方为 Test
        // 都固定全拒绝，生产适配器本身惰性，只有 P20h 核验用户单独授权并启用后
        // 才启动系统监听。
        let history_environment = if self.environment == StorageEnvironment::Test
            || paths.environment() == StorageEnvironment::Test
        {
            StorageEnvironment::Test
        } else {
            paths.environment()
        };
        config.clipboard_history = super::native_services::history_config(history_environment);
        let engine =
            PluginHostEngine::open_with_storage_paths_and_bindings(paths, config, bindings)
                .map_err(|error| {
                    format!(
                        "无法打开插件宿主引擎（{}）：{}",
                        error.code(),
                        error.message()
                    )
                })?;
        let engine = Arc::new(engine);
        nsh_services.attach(engine.host_service_stack(), engine.manager().clone());
        let center = PluginCenterBackend::new(engine.manager().clone(), market)
            .map_err(|error| format!("无法加载插件中心：{}", error.message))?;
        let settings = SettingsService::new(
            storage,
            handle.clone(),
            engine.manager().clone(),
            self.host.clone(),
        );
        // 主循环通常在初始化前已安装唤醒回调；给新设置服务补挂，
        // 保证关窗后副作用入队和恢复重建后的新服务都能立即唤醒 tick。
        if let Some(wake) = lock(&self.host_actions_wake).clone() {
            settings.set_wake_notifier(wake);
        }
        let initial = settings.load().ok();
        *lock(&self.handle) = Some(handle);
        *lock(&self.clipboard) = Some(clipboard);
        *lock(&self.nsh_services) = Some(nsh_services);
        *lock(&self.settings) = Some(settings);
        *lock(&self.center) = Some(center);
        *lock(&self.initial_settings) = initial;
        *lock(&self.engine) = Some(engine);
        let update_profile = lock(&self.update_profile).clone();
        let update_portable = self.update_portable.load(Ordering::SeqCst);
        self.update.initialize(
            history_environment,
            update_state_dir,
            update_cache_dir,
            update_profile,
            update_portable,
        );
        Ok(())
    }

    /// 返回桌面绑定的系统端口，供后端与主线程共享同一真实/隔离状态。
    fn system_port(&self) -> Option<Arc<dyn DesktopSystemPort>> {
        Some(self.system.clone())
    }

    /// 退出前停止全部插件实例并关闭设置宿主通道。
    fn shutdown(&self) {
        LivePlugins::shutdown(self);
    }
}

/// 统一处理锁中毒：插件组合根状态不包含临时半写引用，仍继续提供可恢复操作。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 主界面调用宿主剪贴板适配器时使用的内部访问身份。
///
/// P17k 适配器只校验身份字段非空以防空壳绕过，权限核验属于插件服务栈；主界面复制/粘贴
/// 已由用户显式菜单/按键授权，不经过插件权限但仍复用同一平台适配器，不缓存正文。
fn launcher_host_context(command_id: &str) -> HostAccessContext {
    HostAccessContext {
        plugin_id: "runba.launcher".to_owned(),
        plugin_version: env!("CARGO_PKG_VERSION").to_owned(),
        command_id: command_id.to_owned(),
        request_id: format!("launcher-{command_id}"),
        instance_id: "main-window".to_owned(),
        generation: 1,
        data_dir: PathBuf::new(),
        dark: false,
    }
}

/// 会话仍活动时投递 UI 更新并只唤醒一次主循环；旧会话/已结束会话直接拒绝。
fn push_ui_updates_for_session(
    session: HostUiSession,
    wake: &Option<Arc<dyn Fn() + Send + Sync>>,
    updates: Vec<HostUiUpdate>,
) {
    if !is_host_ui_session_active(session) {
        return;
    }
    let mut pushed = false;
    for update in updates {
        if !push_host_ui_update(session, update) {
            return;
        }
        pushed = true;
    }
    if pushed && let Some(wake) = wake {
        wake();
    }
}

/// 校验剪贴板任务是否仍属于当前会话且仍是该类型最新请求。
fn clipboard_task_is_current(
    session: HostUiSession,
    session_slot: &Option<HostUiSession>,
    latest_seq: u64,
    seq: u64,
) -> bool {
    *session_slot == Some(session) && latest_seq == seq && is_host_ui_session_active(session)
}

/// 一次复制写任务；由单线程工作器串行执行，旧序号在写入前和回填前各核对一次。
struct CopyTask {
    session: HostUiSession,
    seq: u64,
    gate: Arc<Mutex<CopyGate>>,
    backend: Arc<dyn ClipboardBackend>,
    text: String,
    label: String,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl CopyTask {
    /// 执行最新一次复制；若期间来了更新的复制请求或会话结束，则不写旧内容也不回填反馈。
    fn run(self) {
        {
            let gate = lock(&self.gate);
            if !clipboard_task_is_current(self.session, &gate.session, gate.latest_seq, self.seq) {
                return;
            }
        }
        let context = launcher_host_context("copy-text");
        let result = self.backend.write_text(&context, &self.text, false);
        {
            let gate = lock(&self.gate);
            if !clipboard_task_is_current(self.session, &gate.session, gate.latest_seq, self.seq) {
                return;
            }
        }
        let feedback = copy_result_feedback(&self.label, result);
        push_ui_updates_for_session(
            self.session,
            &self.wake,
            vec![HostUiUpdate::Feedback(feedback)],
        );
    }
}

/// 一次粘贴读任务；读取前核对最新序号以跳过排队中的旧请求，读取后再核对以防乱序。
struct PasteTask {
    session: HostUiSession,
    seq: u64,
    request_token: u64,
    gate: Arc<Mutex<PasteGate>>,
    backend: Arc<dyn ClipboardBackend>,
    resources: Arc<ExplicitResources>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl PasteTask {
    /// 显式读取一次剪贴板快照并只在仍为最新请求时投递上下文或反馈；旧任务在转换前
    /// 即被丢弃，不会为过期文本/文件/图片创建暂存或授权资源。
    fn run(self) {
        {
            let gate = lock(&self.gate);
            if !clipboard_task_is_current(self.session, &gate.session, gate.latest_seq, self.seq) {
                return;
            }
        }
        let context = launcher_host_context("paste-text");
        let result = self.backend.read_for_paste(&context);
        {
            let gate = lock(&self.gate);
            if !clipboard_task_is_current(self.session, &gate.session, gate.latest_seq, self.seq) {
                return;
            }
        }
        let update = paste_result_update(self.request_token, &self.resources, result);
        push_ui_updates_for_session(self.session, &self.wake, vec![update]);
    }
}

/// 把平台剪贴板错误翻译为不包含正文、文件路径或图片字节的可读原因与是否值得重试。
fn describe_clipboard_failure(error: &HostServiceError) -> (String, bool) {
    match error.code {
        ErrorCode::Unsupported => (
            "当前环境未启用系统剪贴板（隔离测试或系统不支持）；可手动选择文本、文件或图片，或拖入窗口作为替代。"
                .to_owned(),
            false,
        ),
        ErrorCode::Unavailable => {
            let detail = if error.message.trim().is_empty() {
                "系统剪贴板当前不可用，请稍后重试。".to_owned()
            } else {
                error.message.clone()
            };
            (detail, true)
        }
        ErrorCode::NotFound => (
            "系统剪贴板中没有可用内容；可复制文本、文件或图片，或直接拖入窗口。".to_owned(),
            true,
        ),
        code => {
            let detail = if error.message.trim().is_empty() {
                format!("剪贴板操作失败（{}）", code.as_str())
            } else {
                error.message.clone()
            };
            (
                detail,
                error.retryable
                    || matches!(code, ErrorCode::Timeout | ErrorCode::Internal),
            )
        }
    }
}

/// 构造复制失败反馈；从成功回执文案反推对象名称，避免失败时仍显示“已复制”。
fn copy_failure_feedback(label: &str, detail: &str, retryable: bool) -> ActionFeedback {
    let title = if label.contains("插件") {
        "无法复制插件 ID"
    } else if label.contains("路径") {
        "无法复制路径"
    } else {
        "无法复制"
    };
    ActionFeedback {
        kind: FeedbackKind::Error,
        title: title.to_owned(),
        detail: Some(detail.to_owned()),
        action: retryable.then_some(FeedbackAction::RetryCopy),
    }
}

/// 将一次受控复制结果转为成功回执或带恢复动作的错误反馈。
fn copy_result_feedback(label: &str, result: Result<(), HostServiceError>) -> ActionFeedback {
    match result {
        Ok(()) => ActionFeedback {
            kind: FeedbackKind::Success,
            title: label.to_owned(),
            detail: None,
            action: None,
        },
        Err(error) => {
            let (detail, retryable) = describe_clipboard_failure(&error);
            copy_failure_feedback(label, &detail, retryable)
        }
    }
}

/// 空剪贴板/无可用内容的反馈；明确给出替代路径并保留重试按钮。
fn paste_empty_feedback() -> ActionFeedback {
    ActionFeedback {
        kind: FeedbackKind::Warning,
        title: "剪贴板里没有可粘贴的内容".to_owned(),
        detail: Some("请先复制文本、文件或图片，或直接拖入窗口；不会自动读取其他内容。".to_owned()),
        action: Some(FeedbackAction::RetryPaste),
    }
}

/// 构造通用粘贴成功反馈；详情只包含类型、数量或字节数，不回显正文、文件名路径或内容。
fn paste_success_update(
    request_token: u64,
    context: LauncherContext,
    detail: String,
) -> HostUiUpdate {
    HostUiUpdate::PasteSucceeded {
        token: request_token,
        context,
        feedback: ActionFeedback {
            kind: FeedbackKind::Success,
            title: "已粘贴剪贴板内容".to_owned(),
            detail: Some(detail),
            action: Some(FeedbackAction::UndoPaste),
        },
    }
}

/// 构造带重试动作的粘贴失败反馈；错误文本由调用方提供且不得包含用户内容或路径。
fn paste_failure_update(
    request_token: u64,
    title: &str,
    detail: String,
    retryable: bool,
) -> HostUiUpdate {
    HostUiUpdate::PasteFailed {
        token: request_token,
        feedback: ActionFeedback {
            kind: FeedbackKind::Error,
            title: title.to_owned(),
            detail: Some(detail),
            action: retryable.then_some(FeedbackAction::RetryPaste),
        },
    }
}

/// 将一次显式粘贴读取结果转为携带请求令牌的原子 UI 更新；空/失败也保留令牌供视图核对。
/// 文本、文件与多文件只使用受控路径/名称；图片只暂存在宿主内存并返回不透明暂存令牌，
/// 真正资源句柄在用户选中动作时按插件/版本/代次签发。
fn paste_result_update(
    request_token: u64,
    resources: &ExplicitResources,
    result: HostServiceResult<Option<ClipboardHistoryContent>>,
) -> HostUiUpdate {
    match result {
        Ok(Some(ClipboardHistoryContent::Text(text))) => {
            paste_text_update(request_token, resources, text)
        }
        Ok(Some(ClipboardHistoryContent::Files(files))) => {
            paste_files_update(request_token, resources, files)
        }
        Ok(Some(ClipboardHistoryContent::Image(image))) => {
            paste_image_update(request_token, resources, image)
        }
        Ok(None) => HostUiUpdate::PasteFailed {
            token: request_token,
            feedback: paste_empty_feedback(),
        },
        Err(error) => {
            let (detail, retryable) = describe_clipboard_failure(&error);
            paste_failure_update(request_token, "无法读取剪贴板", detail, retryable)
        }
    }
}

/// 文本粘贴映射；保留 P25v3 的隐私标签/长度限制，并在成功后清除旧图片暂存。
fn paste_text_update(
    request_token: u64,
    resources: &ExplicitResources,
    text: String,
) -> HostUiUpdate {
    if text.trim().is_empty() {
        return HostUiUpdate::PasteFailed {
            token: request_token,
            feedback: paste_empty_feedback(),
        };
    }
    if text.len() > MAX_LAUNCHER_CLIPBOARD_BYTES {
        return paste_failure_update(
            request_token,
            "剪贴板文本过大",
            "文本超过 1 MiB 上限，未粘贴；请缩小复制范围后重试。".to_owned(),
            false,
        );
    }
    let chars = text.chars().count();
    let context = LauncherContext::from_clipboard_text(text);
    let kind_label = context.kind.label();
    resources.clear_staged_clipboard();
    paste_success_update(
        request_token,
        context,
        format!(
            "已放入可移除标签（{kind_label} · {chars} 字符），选择命令后才会交给插件；按 Esc 或点击撤销可返回原输入。"
        ),
    )
}

/// 文件/多文件粘贴映射；只接受宿主返回的绝对路径，标签与反馈只显示文件名/数量，
/// 真实路径留在上下文的宿主字段中供选中动作签发句柄，不进入插件 Context 或反馈。
fn paste_files_update(
    request_token: u64,
    resources: &ExplicitResources,
    files: Vec<ClipboardFile>,
) -> HostUiUpdate {
    if files.is_empty() {
        return HostUiUpdate::PasteFailed {
            token: request_token,
            feedback: paste_empty_feedback(),
        };
    }
    if files.len() > 100 {
        return paste_failure_update(
            request_token,
            "剪贴板文件列表过大",
            "剪贴板文件数量超过 100 项上限，未粘贴。".to_owned(),
            false,
        );
    }
    let mut paths = Vec::with_capacity(files.len());
    for file in &files {
        let Some(path) = file.path.as_ref() else {
            return paste_failure_update(
                request_token,
                "剪贴板文件列表无效",
                "剪贴板文件缺少可读取路径，未粘贴；请重新复制后重试。".to_owned(),
                true,
            );
        };
        let Some(raw) = path.to_str() else {
            return paste_failure_update(
                request_token,
                "剪贴板文件列表无效",
                "剪贴板文件路径包含无法传递的字符，未粘贴。".to_owned(),
                false,
            );
        };
        if raw.is_empty() || raw.contains('\0') || !path.is_absolute() {
            return paste_failure_update(
                request_token,
                "剪贴板文件列表无效",
                "剪贴板文件路径必须是绝对路径，未粘贴。".to_owned(),
                false,
            );
        }
        paths.push(path.clone());
    }
    let Some(context) = LauncherContext::from_paths(&paths) else {
        return HostUiUpdate::PasteFailed {
            token: request_token,
            feedback: paste_empty_feedback(),
        };
    };
    let count = paths.len();
    let kind_label = context.kind.label();
    resources.clear_staged_clipboard();
    paste_success_update(
        request_token,
        context,
        format!(
            "已放入可移除标签（{kind_label} · {count} 个文件），选择命令后才会交给插件；按 Esc 或点击撤销可返回原输入。"
        ),
    )
}

/// 剪贴板图片粘贴映射；只把已由平台端口验证的字节暂存在宿主内存，上下文携带
/// 不透明暂存令牌与中性标签，不回显图片字节、文件名路径或历史内容。
fn paste_image_update(
    request_token: u64,
    resources: &ExplicitResources,
    image: ClipboardHistoryImage,
) -> HostUiUpdate {
    let size = image.bytes.len();
    if size == 0 {
        return HostUiUpdate::PasteFailed {
            token: request_token,
            feedback: paste_empty_feedback(),
        };
    }
    let stage_token =
        match resources.replace_staged_clipboard_image(&image.name, &image.mime, image.bytes) {
            Ok(token) => token,
            Err(detail) => {
                return paste_failure_update(request_token, "无法粘贴剪贴板图片", detail, false);
            }
        };
    let mut context = LauncherContext::image_handle(stage_token, None);
    context.label = format!("剪贴板图片 · {size} 字节");
    paste_success_update(
        request_token,
        context,
        format!(
            "已放入可移除标签（图片 · {size} 字节），选择命令后才会交给插件；按 Esc 或点击撤销可返回原输入。"
        ),
    )
}

/// 空上下文构造。
fn empty_context() -> Context {
    Context {
        kind: ContextKind::Empty,
        handle: None,
        handles: None,
        text: None,
        url: None,
    }
}

/// 构造单行文本类上下文并做最小长度校验，避免生成通不过 v1 契约的请求。
fn text_context(kind: ContextKind, text: &str) -> Result<Context, String> {
    if text.is_empty() {
        return Err("上下文不能为空".to_owned());
    }
    if matches!(kind, ContextKind::Expression) && (text.len() > 4096 || text.contains('\n')) {
        return Err("表达式上下文必须是 4096 字符以内的单行文本".to_owned());
    }
    Ok(Context {
        kind,
        handle: None,
        handles: None,
        text: Some(text.to_owned()),
        url: None,
    })
}

/// 根据命令 accepts 与输入文本选择最合适的上下文种类；只返回契约可表达的简要类型。
fn select_context_kind(accepts: &[ContextKind], query: &str) -> Option<ContextKind> {
    let is_json = query.starts_with('{') || query.starts_with('[');
    let json_valid = is_json && serde_json::from_str::<serde_json::Value>(query).is_ok();
    let url_valid = query.starts_with("http://") || query.starts_with("https://");
    let color_valid = query.starts_with('#')
        && matches!(query.len(), 7 | 9)
        && query[1..].chars().all(|ch| ch.is_ascii_hexdigit());
    let number_valid = !query.is_empty()
        && query
            .chars()
            .all(|ch| ch.is_ascii_digit() || ch == '.' || ch == '-')
        && query.chars().any(|ch| ch.is_ascii_digit());
    let expression_valid =
        !query.contains('\n') && !query.chars().any(char::is_control) && query.len() <= 4096;
    let has = |kind: ContextKind| accepts.contains(&kind);
    if json_valid && has(ContextKind::Json) {
        return Some(ContextKind::Json);
    }
    if url_valid && has(ContextKind::Url) {
        return Some(ContextKind::Url);
    }
    if color_valid && has(ContextKind::Color) {
        return Some(ContextKind::Color);
    }
    if number_valid && has(ContextKind::Number) {
        return Some(ContextKind::Number);
    }
    if has(ContextKind::Text) {
        return Some(ContextKind::Text);
    }
    if expression_valid && has(ContextKind::Expression) {
        return Some(ContextKind::Expression);
    }
    if json_valid && has(ContextKind::Json) {
        return Some(ContextKind::Json);
    }
    if has(ContextKind::Empty) {
        return Some(ContextKind::Empty);
    }
    None
}

/// 为插件条目挑选已注册的内置图标名；未知插件回退中性文件图标。
fn plugin_icon_name(plugin_id: &str) -> String {
    let lower = plugin_id.to_ascii_lowercase();
    if lower.contains("json") {
        "json".to_owned()
    } else if lower.contains("qr") {
        "qrcode".to_owned()
    } else if lower.contains("calc") {
        "calculator".to_owned()
    } else if lower.contains("clipboard") {
        "clipboard".to_owned()
    } else if lower.contains("code-helper")
        || lower.contains("codehelper")
        || lower.contains("code_helper")
    {
        "codehelper".to_owned()
    } else if lower.contains("password") {
        "password".to_owned()
    } else {
        "file".to_owned()
    }
}

/// 在后台执行一次非 view 插件命令；显式资源经桌面包装读取，其余校验仍由引擎/运行时完成。
fn execute_script_command(
    engine: &Arc<PluginHostEngine>,
    resources: &Arc<ExplicitResources>,
    clipboard: &Arc<dyn ClipboardBackend>,
    plugin_id: &str,
    command_id: &str,
    context: Context,
) -> PluginCallResult {
    let cancel = CancelToken::new();
    let mut request = CommandRequest::new(plugin_id, command_id, context);
    request.timeout_ms = Some(15_000);
    let host_calls = DesktopHostCalls::new(
        engine.host_service_stack(),
        engine.manager().clone(),
        resources.clone(),
        clipboard.clone(),
    );
    match engine.route_command(&request, &host_calls, &cancel) {
        Ok(RoutedCommand::Script { outcome, .. }) => match outcome.response.status {
            ResponseStatus::Ok => {
                if !outcome.declared_actions.is_empty() {
                    // 声明式动作仍由宿主持有执行器处理，并复用 P17k 按当前环境注入的绑定。
                    match engine.execute_declared_actions(plugin_id, &outcome.declared_actions) {
                        Ok(_) => PluginCallResult::Completed {
                            hide_for_launch: true,
                        },
                        Err(error) => PluginCallResult::Failed {
                            title: None,
                            reason: format!(
                                "插件动作无法在宿主执行（{}）：{}",
                                error.code(),
                                error.message()
                            ),
                        },
                    }
                } else {
                    PluginCallResult::Completed {
                        hide_for_launch: true,
                    }
                }
            }
            ResponseStatus::Error => PluginCallResult::Failed {
                title: None,
                reason: outcome
                    .response
                    .error
                    .as_ref()
                    .map(|error| format!("{}（{}）", error.message, error.code.as_str()))
                    .unwrap_or_else(|| "插件执行失败".to_owned()),
            },
            ResponseStatus::Cancelled => PluginCallResult::Failed {
                title: None,
                reason: format!(
                    "插件执行已取消（{}）",
                    outcome
                        .response
                        .cancel_reason
                        .map(|reason| reason.as_str())
                        .unwrap_or("cancelled")
                ),
            },
        },
        Ok(RoutedCommand::NshView { .. }) => PluginCallResult::Failed {
            title: None,
            reason: "NSH 面板必须在主线程打开".to_owned(),
        },
        Err(error) => PluginCallResult::Failed {
            title: None,
            reason: format!("{}（{}）", error.message(), error.code()),
        },
    }
}

/// 依次尝试活动即时命令；只接受清单声明为 instant 且 accepts 适配查询的命令。
fn compute_instant(
    engine: &PluginHostEngine,
    resources: &Arc<ExplicitResources>,
    clipboard: &Arc<dyn ClipboardBackend>,
    commands: &[RegisteredCommand],
    query: &str,
    cancel: &CancelToken,
) -> Option<InstantResult> {
    for command in commands {
        if cancel.is_cancelled() {
            return None;
        }
        if command.mode != CommandMode::Instant {
            continue;
        }
        let Some(kind) = select_context_kind(&command.accepts, query) else {
            continue;
        };
        let context = match kind {
            ContextKind::Url => Context {
                kind: ContextKind::Url,
                handle: None,
                handles: None,
                text: None,
                url: Some(HttpUrl(query.to_owned())),
            },
            ContextKind::Empty => continue,
            kind => match text_context(kind, query) {
                Ok(context) => context,
                Err(_) => continue,
            },
        };
        let mut request = CommandRequest::new(&command.plugin_id, &command.command_id, context);
        request.timeout_ms = Some(3_000);
        let host_calls = DesktopHostCalls::new(
            engine.host_service_stack(),
            engine.manager().clone(),
            resources.clone(),
            clipboard.clone(),
        );
        let Ok(RoutedCommand::Script { outcome, .. }) =
            engine.route_command(&request, &host_calls, cancel)
        else {
            continue;
        };
        if outcome.response.status != ResponseStatus::Ok {
            continue;
        }
        let Some(output) = outcome.response.output.as_ref() else {
            continue;
        };
        let Some(result) = output_display_text(output) else {
            continue;
        };
        let open = engine
            .manager()
            .active_commands()
            .into_iter()
            .find(|item| item.plugin_id == command.plugin_id && item.mode == CommandMode::View)
            .map(|item| LivePlugins::build_plugin_command(&item).item)
            .unwrap_or_else(|| LivePlugins::build_plugin_command(command).item);
        return Some(InstantResult {
            expression: query.to_owned(),
            result,
            open,
        });
    }
    None
}

/// 提取即时结果行的可展示文本；items 输出取首行标题与可选副标题。
fn output_display_text(output: &Output) -> Option<String> {
    match output.kind {
        OutputKind::Text => output
            .text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
        OutputKind::Items => output.items.as_ref().and_then(|items| {
            let first = items.first()?;
            let title = first.title.trim();
            if title.is_empty() {
                return None;
            }
            Some(
                match first
                    .subtitle
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(subtitle) => format!("{title} · {subtitle}"),
                    None => title.to_owned(),
                },
            )
        }),
        OutputKind::None => None,
    }
}

#[cfg(test)]
mod action_tests {
    use super::*;
    use crate::launcher::integration::PluginIntegration;
    use runba_launcher_view::take_host_ui_updates;
    use runba_settings_view::has_pending_shortcut_setup_requests;

    /// 空复制与缺失设置服务必须给出可读可重试反馈；粘贴成功序列不得泄露正文且先上下文后反馈。
    #[test]
    fn action_feedback_helpers_keep_privacy_and_actionable_errors() {
        clear_host_ui_updates();
        clear_shortcut_setup_requests();
        let live = LivePlugins::new();

        live.copy_text("", "路径已复制");
        let empty_updates = take_host_ui_updates();
        assert!(matches!(
            empty_updates.as_slice(),
            [HostUiUpdate::Feedback(ActionFeedback {
                kind: FeedbackKind::Error,
                title,
                action: None,
                ..
            })] if title == "无法复制路径"
        ));

        live.request_shortcut("app:demo");
        let shortcut_updates = take_host_ui_updates();
        assert!(matches!(
            shortcut_updates.as_slice(),
            [HostUiUpdate::Feedback(ActionFeedback {
                kind: FeedbackKind::Error,
                action: Some(FeedbackAction::RetryShortcut),
                ..
            })]
        ));
        assert!(live.take_host_actions().is_empty());
        assert!(!has_pending_shortcut_setup_requests());

        let resources = ExplicitResources::new();
        let secret = "p21-secret-令牌";
        let pasted = paste_result_update(
            7,
            &resources,
            Ok(Some(ClipboardHistoryContent::Text(secret.to_owned()))),
        );
        let (context, feedback) = match &pasted {
            HostUiUpdate::PasteSucceeded {
                token,
                context,
                feedback,
            } if *token == 7 => (context, feedback),
            other => panic!("粘贴成功应为携带请求令牌的原子更新：{other:?}"),
        };
        assert_eq!(context.input, secret);
        assert!(!context.label.contains("p21-secret"));
        assert!(!context.label.contains("令牌"));
        assert_eq!(feedback.kind, FeedbackKind::Success);
        assert_eq!(feedback.action, Some(FeedbackAction::UndoPaste));
        assert!(!feedback.detail.as_deref().unwrap_or("").contains("令牌"));

        assert!(matches!(
            paste_result_update(
                8,
                &resources,
                Ok(Some(ClipboardHistoryContent::Text(String::new())))
            ),
            HostUiUpdate::PasteFailed {
                token: 8,
                feedback: ActionFeedback {
                    kind: FeedbackKind::Warning,
                    action: Some(FeedbackAction::RetryPaste),
                    ..
                }
            }
        ));
        let oversized = "x".repeat(MAX_LAUNCHER_CLIPBOARD_BYTES + 1);
        assert!(matches!(
            paste_result_update(
                9,
                &resources,
                Ok(Some(ClipboardHistoryContent::Text(oversized)))
            ),
            HostUiUpdate::PasteFailed {
                token: 9,
                feedback: ActionFeedback {
                    kind: FeedbackKind::Error,
                    action: None,
                    ..
                }
            }
        ));

        // 剪贴板图片只暂存在宿主内存并返回不透明令牌；标签/反馈不泄露原文件名路径或字节。
        let image_update = paste_result_update(
            10,
            &resources,
            Ok(Some(ClipboardHistoryContent::Image(
                ClipboardHistoryImage {
                    name: "secret-folder/令牌.png".to_owned(),
                    mime: "image/png".to_owned(),
                    bytes: vec![137, 80, 78, 71],
                    width: Some(1),
                    height: Some(1),
                },
            ))),
        );
        let (image_context, image_feedback) = match &image_update {
            HostUiUpdate::PasteSucceeded {
                token,
                context,
                feedback,
            } if *token == 10 => (context, feedback),
            other => panic!("图片粘贴应成功并携带令牌：{other:?}"),
        };
        assert_eq!(image_context.kind, runba_launcher_view::ContextKind::Image);
        assert!(image_context.handle.is_some());
        assert_eq!(image_context.label, "剪贴板图片 · 4 字节");
        assert!(!image_context.label.contains("secret-folder"));
        assert!(!image_context.label.contains("令牌"));
        assert!(
            !image_feedback
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("令牌")
        );
        assert_eq!(resources.staged_clipboard_count(), 1);
        let issued = resources
            .issue_launcher_context("dev.runba.p21.script", "1.0.0", 1, image_context)
            .expect("选中动作时应签发图片句柄");
        assert_eq!(issued.kind, ContextKind::Image);
        let image_handle = issued.handle.expect("图片上下文必须包含句柄");
        assert_eq!(
            image_handle.origin,
            runba_contracts::ResourceOrigin::Clipboard
        );
        assert!(resources.contains(image_handle.id.as_str()));

        // 新的文本粘贴成功会回收旧图片暂存，但已经签发给插件的句柄仍可读取。
        assert!(matches!(
            paste_result_update(
                11,
                &resources,
                Ok(Some(ClipboardHistoryContent::Text(
                    "after-image".to_owned()
                )))
            ),
            HostUiUpdate::PasteSucceeded { token: 11, .. }
        ));
        assert_eq!(resources.staged_clipboard_count(), 0);
        assert!(resources.contains(image_handle.id.as_str()));

        // 单文件与多文件粘贴使用纯文件名标签，完整路径只保留在上下文的宿主字段中。
        let first = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let second = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs");
        let file_update = paste_result_update(
            12,
            &resources,
            Ok(Some(ClipboardHistoryContent::Files(vec![ClipboardFile {
                name: "Cargo.toml".to_owned(),
                path: Some(first.clone()),
                size_bytes: 1,
            }]))),
        );
        let (file_context, file_feedback) = match &file_update {
            HostUiUpdate::PasteSucceeded {
                token,
                context,
                feedback,
            } if *token == 12 => (context, feedback),
            other => panic!("单文件粘贴应成功：{other:?}"),
        };
        assert_eq!(file_context.kind, runba_launcher_view::ContextKind::File);
        assert_eq!(file_context.label, "Cargo.toml");
        assert_eq!(
            file_context.origin_paths,
            vec![first.to_string_lossy().to_string()]
        );
        assert!(
            !file_feedback
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("personal-projects")
        );
        let issued_file = resources
            .issue_launcher_context("dev.runba.p21.script", "1.0.0", 1, file_context)
            .expect("选中动作时应签发文件句柄");
        assert_eq!(issued_file.kind, ContextKind::File);
        let multi_update = paste_result_update(
            13,
            &resources,
            Ok(Some(ClipboardHistoryContent::Files(vec![
                ClipboardFile {
                    name: "Cargo.toml".to_owned(),
                    path: Some(first),
                    size_bytes: 1,
                },
                ClipboardFile {
                    name: "lib.rs".to_owned(),
                    path: Some(second),
                    size_bytes: 1,
                },
            ]))),
        );
        let (multi_context, multi_feedback) = match &multi_update {
            HostUiUpdate::PasteSucceeded {
                token,
                context,
                feedback,
            } if *token == 13 => (context, feedback),
            other => panic!("多文件粘贴应成功：{other:?}"),
        };
        assert_eq!(multi_context.kind, runba_launcher_view::ContextKind::Files);
        assert_eq!(multi_context.label, "Cargo.toml 等 2 个文件");
        assert_eq!(multi_context.origin_paths.len(), 2);
        assert!(
            !multi_feedback
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("personal-projects")
        );
        let issued_many = resources
            .issue_launcher_context("dev.runba.p21.script", "1.0.0", 1, multi_context)
            .expect("多文件上下文应签发多个句柄");
        assert_eq!(issued_many.kind, ContextKind::Files);
        assert_eq!(issued_many.handles.as_ref().map(Vec::len), Some(2));

        // 无效文件路径和非法图片在进入上下文前拒绝，不创建暂存也不泄露路径。
        let invalid_file = paste_result_update(
            14,
            &resources,
            Ok(Some(ClipboardHistoryContent::Files(vec![ClipboardFile {
                name: "rel.txt".to_owned(),
                path: Some(PathBuf::from("relative.txt")),
                size_bytes: 0,
            }]))),
        );
        match invalid_file {
            HostUiUpdate::PasteFailed {
                token: 14,
                feedback,
            } => {
                assert_eq!(feedback.title, "剪贴板文件列表无效");
                assert!(
                    !feedback
                        .detail
                        .as_deref()
                        .unwrap_or("")
                        .contains("relative.txt")
                );
            }
            other => panic!("相对路径必须拒绝：{other:?}"),
        }

        // 退出/恢复结束旧 UI 会话：已排队反馈立即清空，旧会话令牌与旧入口都不能再投递。
        let old_session = live
            .current_host_session()
            .expect("LivePlugins 应有活动 UI 会话");
        assert!(push_host_ui_update(
            old_session,
            HostUiUpdate::Feedback(ActionFeedback {
                kind: FeedbackKind::Success,
                title: "旧会话待消费反馈".to_owned(),
                detail: None,
                action: None,
            })
        ));
        live.release_for_restore();
        assert!(!is_host_ui_session_active(old_session));
        assert!(take_host_ui_updates().is_empty());
        live.copy_text("stale-after-release", "路径已复制");
        assert!(take_host_ui_updates().is_empty());
        clear_host_ui_updates();
        clear_shortcut_setup_requests();
    }
}
