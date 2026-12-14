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
use std::sync::{Arc, Mutex, MutexGuard};

use runba_application::CancelToken;
use runba_contracts::{
    Action, ActionKind, CommandId, CommandMode, Context, ContextKind, HttpUrl, Icon, IconKind,
    IconName, Output, OutputKind, PluginId, PluginRef, ResponseStatus, Runtime,
};
use runba_infrastructure::{StorageEnvironment, StoragePaths, StorageService};
use runba_launcher_view::{
    IconSpec, InstantResult, ItemKind, ItemSource, LauncherContext, LauncherItem,
};
use runba_plugin_center::{MarketConfig, PluginCenterBackend};
use runba_plugin_host::{
    ClipboardBackend, CommandRequest, PluginHostConfig, PluginHostEngine, RoutedCommand,
    UnsupportedClipboardBackend,
};
use runba_plugin_manager::{ManagerConfig, RegisteredCommand};
use runba_search::CommandItem;
use runba_settings_view::{SettingsService, SettingsState};
use tokio::runtime::Handle;

use super::integration::{
    HostAction, InstantCallback, PluginCallCallback, PluginCallResult, PluginCommand,
    PluginIntegration,
};
use super::resources::{DesktopHostCalls, DesktopHostServices, ExplicitResources};
use super::settings_host::DesktopSettingsHost;
use super::system::{DesktopSystemPort, system_port_for};

/// 真实插件组合根；通过 `Arc<LivePlugins>` 注入 `LauncherStartOptions::integration`。
pub struct LivePlugins {
    environment: StorageEnvironment,
    system: Arc<dyn DesktopSystemPort>,
    resources: Arc<ExplicitResources>,
    clipboard: Mutex<Option<Arc<dyn ClipboardBackend>>>,
    nsh_services: Mutex<Option<Arc<DesktopHostServices>>>,
    handle: Mutex<Option<Handle>>,
    engine: Mutex<Option<Arc<PluginHostEngine>>>,
    center: Mutex<Option<PluginCenterBackend>>,
    settings: Mutex<Option<SettingsService>>,
    initial_settings: Mutex<Option<SettingsState>>,
    host: Arc<DesktopSettingsHost>,
    host_actions: Mutex<VecDeque<HostAction>>,
    market_override: Mutex<Option<MarketConfig>>,
    instant_cancel: Mutex<Option<CancelToken>>,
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
            nsh_services: Mutex::new(None),
            handle: Mutex::new(None),
            engine: Mutex::new(None),
            center: Mutex::new(None),
            settings: Mutex::new(None),
            initial_settings: Mutex::new(None),
            host: Arc::new(DesktopSettingsHost::new()),
            host_actions: Mutex::new(VecDeque::new()),
            market_override: Mutex::new(None),
            instant_cancel: Mutex::new(None),
            shutdown_started: AtomicBool::new(false),
        }
    }

    /// 使用显式市场配置构造 Test 环境组合（验收注入临时签名站点，不修改正式默认）。
    pub fn with_market(market: MarketConfig) -> Self {
        let plugins = Self::new();
        *lock(&plugins.market_override) = Some(market);
        plugins
    }

    /// 返回当前系统端口；验收据此核对开机启动与自定义动作的真实结果。
    pub fn system_port(&self) -> Arc<dyn DesktopSystemPort> {
        self.system.clone()
    }

    /// 当前显式资源句柄数；验收用于确认禁用/卸载/关闭后句柄不会滞留。
    pub fn explicit_resource_count(&self) -> usize {
        self.resources.len()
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
        if let Some(cancel) = lock(&self.instant_cancel).take() {
            cancel.cancel();
        }
        self.host.close();
        let engine = lock(&self.engine).take();
        // 先释放只读句柄，避免管理器的错误快照与关闭后的运行时并存。
        lock(&self.settings).take();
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
        if let Some(cancel) = lock(&self.instant_cancel).take() {
            cancel.cancel();
        }
        let engine = lock(&self.engine).take();
        lock(&self.settings).take();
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
            lock(&self.host_actions).push_back(HostAction::OpenNshPanel {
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
        lock(&self.host_actions).push_back(HostAction::OpenPluginCenter {
            query: query.map(str::to_owned),
            import: None,
        });
    }

    /// 拖入本地 `.runba`：打开插件中心并立即进入后台预检。
    fn open_plugin_package(&self, path: PathBuf) {
        lock(&self.host_actions).push_back(HostAction::OpenPluginCenter {
            query: None,
            import: Some(path),
        });
    }

    /// 取消当前即时计算令牌，避免旧查询继续占用工作进程。
    fn cancel_instant(&self) {
        LivePlugins::cancel_instant(self);
    }

    /// 排队打开设置窗口。
    fn open_settings(&self) {
        lock(&self.host_actions).push_back(HostAction::OpenSettings);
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
        self.shutdown_started.store(false, Ordering::SeqCst);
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
        let initial = settings.load().ok();
        *lock(&self.handle) = Some(handle);
        *lock(&self.clipboard) = Some(clipboard);
        *lock(&self.nsh_services) = Some(nsh_services);
        *lock(&self.settings) = Some(settings);
        *lock(&self.center) = Some(center);
        *lock(&self.initial_settings) = initial;
        *lock(&self.engine) = Some(engine);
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
