// @author kongweiguang

//! 可复用的宿主引擎：组合 P11 管理器、P12 脚本运行时与 P13 NSH 运行时。
//!
//! 设计原因：P11 预检令牌只存在于单个 `PluginManager` 实例内存中，桌面插件中心与
//! CLI 宿主桥必须共享同一个真实管理器/生命周期组合，而不是各自维护安装逻辑。
//! 这里不复制任何安装、权限或回退规则：预检/确认直接委托 P11，命令执行与 NSH
//! 会话直接委托 P12/P13，本层只负责隔离根锁定、组合健康/停止回调、授权代次透传
//! 与命令路由。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};

use runba_application::CancelToken;
use runba_contracts::{
    CommandId, CommandMode, Context, ContextKind, Locale, PluginId, Request, RequestType, Runtime,
    Uuid, validate_request,
};
use runba_infrastructure::{StorageEnvironment, StoragePaths};
use runba_nsh_runtime::{
    HostServices, LocalHostServices, NshLaunch, NshLifecycle, NshRuntime, NshRuntimeConfig,
    NshSession, NshStopReason,
};
use runba_plugin_manager::{
    InstallApproval, InstallReceipt, LifecycleError, ManagerConfig, PackageSource, PluginLifecycle,
    PluginManager, PreflightReport, RegisteredCommand, RuntimeDescriptor, ShutdownReport,
    StopReason,
};
use runba_script_runtime::{CommandOutcome, HostCallHandler, ScriptRuntime, ScriptRuntimeConfig};

use crate::error::{PluginHostError, sanitize_message};
use crate::isolated::{IsolatedRoot, IsolationLock};
use crate::services::{
    ClipboardHistoryHostConfig, DeclaredActionOutcome, HostServiceBindings, HostServiceStack,
};

static UUID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 生成进程内唯一、形状合法的小写 UUID v4 关联 ID。
///
/// 只用于 requestId/instanceId 关联，不作为安全随机数或密钥；与 P12/P13 的生成
/// 策略一致，避免为关联 UUID 引入额外的密码学依赖。
pub fn new_uuid() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let counter = UUID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let first = splitmix64(nanos ^ pid.rotate_left(17));
    let second = splitmix64(counter ^ first.rotate_left(29));
    let mut bytes = [0_u8; 16];
    bytes[..8].copy_from_slice(&first.to_le_bytes());
    bytes[8..].copy_from_slice(&second.to_le_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

/// 64 位混合函数，为进程内关联 UUID 提供足够分散的伪随机分布。
fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = value;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// 宿主引擎配置：默认只使用隔离存储与本地受控服务，不触碰真实系统能力。
///
/// 桌面组合根可注入自己的 `HostServices` 与资源限额，但仍应保持 `manager` 与
/// `nsh` 的宿主版本一致；打开引擎时会把 `manager.host_version` 同步给 NSH 配置，
/// 避免 P11 与 P13 对同一宿主版本产生分歧。
pub struct PluginHostConfig {
    pub manager: ManagerConfig,
    pub script: ScriptRuntimeConfig,
    pub nsh: NshRuntimeConfig,
    pub host_services: Arc<dyn HostServices>,
    /// P20 剪贴板历史的系统事件源/密钥/自动粘贴/时钟注入端口；默认全部拒绝。
    pub clipboard_history: ClipboardHistoryHostConfig,
}

impl Default for PluginHostConfig {
    /// 构造与 P11/P12/P13 默认值对齐的隔离测试配置；不读取真实用户目录。
    fn default() -> Self {
        let manager = ManagerConfig::default();
        let nsh = NshRuntimeConfig {
            host_version: manager.host_version.clone(),
            ..NshRuntimeConfig::default()
        };
        Self {
            manager,
            script: ScriptRuntimeConfig::default(),
            nsh,
            host_services: default_local_host_services_arc(),
            clipboard_history: ClipboardHistoryHostConfig::default(),
        }
    }
}

/// 默认 P14 占位服务单例；引擎识别此标记后替换为 P12/P13 共用的
/// `HostServiceStack`，调用方显式注入的其他 `HostServices` 仍按原语义保留。
fn default_local_host_services_marker() -> &'static Arc<LocalHostServices> {
    static MARKER: OnceLock<Arc<LocalHostServices>> = OnceLock::new();
    MARKER.get_or_init(|| Arc::new(LocalHostServices::new()))
}

/// 返回默认占位服务句柄；默认配置始终克隆同一个 Arc 以支持指针识别。
fn default_local_host_services_arc() -> Arc<dyn HostServices> {
    default_local_host_services_marker().clone() as Arc<dyn HostServices>
}

/// 判断配置里的 P13 服务是否为默认占位值；自定义值会保留只注入 NSH 的兼容行为。
fn is_default_local_host_services(services: &Arc<dyn HostServices>) -> bool {
    let marker = default_local_host_services_marker();
    std::ptr::addr_eq(
        Arc::as_ptr(services) as *const (),
        Arc::as_ptr(marker) as *const (),
    )
}

/// 组合生命周期端口：脚本运行时覆盖 action/script/nsh instantEntry，NSH 运行时覆盖 view。
///
/// P11 只接受一个 `PluginLifecycle`，因此这里统一组合两者的健康检查与停止回调；
/// 停止时即使一侧失败也继续停止另一侧并汇总单行原因，避免残留旧实例。健康检查
/// 按运行时路由：NSH 先做 P13 静态入口校验，再由 P12 检查 instantEntry（若有）并
/// 登记授权代次；action/script 只交给 P12，不误用 NSH 静态校验拒绝它们。
struct CompositeLifecycle {
    script: ScriptRuntime,
    nsh: NshLifecycle,
    /// 服务组合在管理器打开后才构造；通过共享槽位挂入，使禁用/更新/卸载/撤权
    /// 触发 P11 生命周期回调时同步撤销该插件的资源句柄与订阅。
    services: Arc<Mutex<Option<Arc<HostServiceStack>>>>,
}

impl PluginLifecycle for CompositeLifecycle {
    /// 同时停止 P12 工作进程与 P13 实例；两侧都执行后再合并失败，防止漏停。
    fn stop_instance(&self, plugin_id: &str, reason: StopReason) -> Result<(), LifecycleError> {
        let services = self
            .services
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(services) = services {
            services.revoke_plugin(plugin_id);
        }
        let script_result = self.script.stop_instance(plugin_id, reason);
        let nsh_result = self.nsh.stop_instance(plugin_id, reason);
        match (script_result, nsh_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(script_error), Ok(())) => Err(LifecycleError::new(format!(
                "脚本运行时停止失败：{}",
                script_error.message()
            ))),
            (Ok(()), Err(nsh_error)) => Err(LifecycleError::new(format!(
                "NSH 运行时停止失败：{}",
                nsh_error.message()
            ))),
            (Err(script_error), Err(nsh_error)) => Err(LifecycleError::new(format!(
                "脚本运行时停止失败：{}；NSH 运行时停止失败：{}",
                script_error.message(),
                nsh_error.message()
            ))),
        }
    }

    /// 按描述符运行时类型组合健康检查；任何一侧失败都会让 P11 触发停止与回滚。
    fn check_health(&self, activation: &RuntimeDescriptor) -> Result<(), LifecycleError> {
        match activation.runtime {
            Runtime::Nsh => {
                // 先做无副作用的 NSH 入口/描述符静态校验，失败时不让 P12 提前登记代次。
                self.nsh.check_health(activation)?;
                self.script.check_health(activation)
            }
            Runtime::Action | Runtime::Script => self.script.check_health(activation),
        }
    }

    /// 把命令变更通知转发给两侧实现；当前 P12/P13 无需缓存，保持端口语义完整。
    fn commands_changed(&self, commands: &[RegisteredCommand]) {
        self.script.commands_changed(commands);
        self.nsh.commands_changed(commands);
    }
}

/// 宿主引擎退出清理报告；列出已停止插件与未清理失败原因。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostCleanupReport {
    pub stopped: Vec<String>,
    pub failures: Vec<String>,
}

impl HostCleanupReport {
    /// 是否所有运行时进程与实例均成功清理。
    pub fn is_clean(&self) -> bool {
        self.failures.is_empty()
    }
}

/// 一次命令调用参数；未提供 requestId/instanceId 时由引擎生成关联 UUID。
#[derive(Debug, Clone)]
pub struct CommandRequest {
    pub plugin_id: String,
    pub command_id: String,
    pub context: Context,
    pub request_id: Option<String>,
    pub instance_id: Option<String>,
    pub timeout_ms: Option<u32>,
    pub locale: Option<String>,
}

impl CommandRequest {
    /// 用插件 ID、命令 ID 与已验证的上下文构造调用参数。
    pub fn new(
        plugin_id: impl Into<String>,
        command_id: impl Into<String>,
        context: Context,
    ) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            command_id: command_id.into(),
            context,
            request_id: None,
            instance_id: None,
            timeout_ms: None,
            locale: None,
        }
    }

    /// 构造空上下文命令参数，便于 view/action 命令验收。
    pub fn empty(plugin_id: impl Into<String>, command_id: impl Into<String>) -> Self {
        Self::new(
            plugin_id,
            command_id,
            Context {
                kind: ContextKind::Empty,
                handle: None,
                handles: None,
                text: None,
                url: None,
            },
        )
    }

    /// 构造文本上下文命令参数。
    pub fn text(
        plugin_id: impl Into<String>,
        command_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self::new(
            plugin_id,
            command_id,
            Context {
                kind: ContextKind::Text,
                handle: None,
                handles: None,
                text: Some(text.into()),
                url: None,
            },
        )
    }

    /// 指定稳定实例 ID 以复用同一脚本工作进程槽位。
    pub fn with_instance_id(mut self, instance_id: impl Into<String>) -> Self {
        self.instance_id = Some(instance_id.into());
        self
    }

    /// 指定超时毫秒，交给 v1 请求范围校验。
    pub fn with_timeout_ms(mut self, timeout_ms: u32) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    /// 指定 locale，交给 v1 请求范围校验。
    pub fn with_locale(mut self, locale: impl Into<String>) -> Self {
        self.locale = Some(locale.into());
        self
    }
}

/// 命令路由结果：脚本/动作/即时入口返回 P12 结果，NSH view 返回 P13 实例会话。
///
/// 大字段装箱以避免在每次调用返回值上搬运完整描述符/结果结构，同时保持模式
/// 匹配字段访问指向同一权威描述符与会话。
#[derive(Debug, Clone)]
pub enum RoutedCommand {
    Script {
        descriptor: Box<RuntimeDescriptor>,
        outcome: Box<CommandOutcome>,
    },
    NshView {
        descriptor: Box<RuntimeDescriptor>,
        session: Box<NshSession>,
    },
}

/// 引擎根目录的排他锁来源：隔离根与桌面自管存储根共用同一种锁对象。
enum RootGuard {
    Isolated(IsolatedRoot),
    Storage(IsolationLock),
}

impl RootGuard {
    /// 返回锁文件路径，供诊断与测试确认锁位于对应根目录。
    fn lock_path(&self) -> &Path {
        match self {
            Self::Isolated(isolated) => isolated.lock_path(),
            Self::Storage(lock) => lock.path(),
        }
    }
}

/// 基于 P11/P12/P13 的宿主引擎；唯一拥有根目录锁与运行时生命周期。
///
/// 不实现 `Clone`：克隆句柄会在其中一个句柄 drop 时提前触发宿主清理与换代；
/// 桌面需要共享管理器/运行时能力时通过 [`PluginHostEngine::manager`]、
/// [`PluginHostEngine::script_runtime`] 与 [`PluginHostEngine::nsh_runtime`] 取引用或
/// 按需克隆 P11/P12/P13 自身句柄。
pub struct PluginHostEngine {
    root: PathBuf,
    root_guard: RootGuard,
    paths: StoragePaths,
    manager: PluginManager,
    script: ScriptRuntime,
    nsh: NshRuntime,
    services: Arc<HostServiceStack>,
    lifecycle: Arc<CompositeLifecycle>,
    install_lock: Mutex<()>,
    cleanup_report: Mutex<Option<HostCleanupReport>>,
}

impl PluginHostEngine {
    /// 在系统临时隔离根下用默认配置打开引擎；拒绝非临时路径与并发占用。
    pub fn open_isolated(root: impl AsRef<Path>) -> Result<Self, PluginHostError> {
        Self::open_isolated_with_config(root, PluginHostConfig::default())
    }

    /// 用自定义配置打开引擎：先锁定隔离根与校验 P06 路径，再组合真实运行时与管理器。
    ///
    /// 打开顺序保证 P11 管理器注入的组合生命周期已持有 P12/P13 运行时；NSH 管理器
    /// 授权端口直接使用同一个 P11 `PluginManager`，因此每次 host.call 都读取最新
    /// 授权快照与代次，不维护第二份权限缓存。
    pub fn open_isolated_with_config(
        root: impl AsRef<Path>,
        config: PluginHostConfig,
    ) -> Result<Self, PluginHostError> {
        Self::open_isolated_with_bindings(root, config, HostServiceBindings::default())
    }

    /// 用自定义配置与受控后端打开隔离引擎：先锁定隔离根与校验 P06 路径，再组合
    /// 真实运行时、管理器与 P12/P13 共用服务组合。
    ///
    /// 打开顺序保证 P11 管理器注入的组合生命周期已持有 P12/P13 运行时；NSH 管理器
    /// 授权端口直接使用同一个 P11 `PluginManager`，因此每次 host.call 都读取最新
    /// 授权快照与代次，不维护第二份权限缓存。
    pub fn open_isolated_with_bindings(
        root: impl AsRef<Path>,
        config: PluginHostConfig,
        bindings: HostServiceBindings,
    ) -> Result<Self, PluginHostError> {
        let isolated = IsolatedRoot::acquire(root.as_ref())?;
        let paths = StoragePaths::under_root(StorageEnvironment::Test, isolated.path()).map_err(
            |error| {
                PluginHostError::new(
                    "invalid-isolated-root",
                    format!(
                        "无法构造隔离存储布局：{}",
                        sanitize_message(&error.to_string())
                    ),
                )
            },
        )?;
        let engine_root = isolated.path().to_path_buf();
        Self::open_inner(
            engine_root,
            RootGuard::Isolated(isolated),
            paths,
            config,
            bindings,
        )
    }

    /// 供桌面组合根使用显式 P06 存储路径打开同一引擎（正式/开发/便携目录）。
    ///
    /// CLI 宿主桥永远只调用 [`PluginHostEngine::open_isolated`]，不会经过此入口；
    /// 桌面插件中心正式安装时传入自己的 `StoragePaths` 即可复用同一 P11 管理器、
    /// 组合 P12/P13 生命周期与命令路由，不另造安装器。本入口同样在数据目录持有
    /// 排他锁，拒绝并发进程写入。
    pub fn open_with_storage_paths(
        paths: StoragePaths,
        config: PluginHostConfig,
    ) -> Result<Self, PluginHostError> {
        Self::open_with_storage_paths_and_bindings(paths, config, HostServiceBindings::default())
    }

    /// 桌面显式存储入口：注入受控系统能力后端，同时复用 P11/P12/P13 组合生命周期。
    pub fn open_with_storage_paths_and_bindings(
        paths: StoragePaths,
        config: PluginHostConfig,
        bindings: HostServiceBindings,
    ) -> Result<Self, PluginHostError> {
        paths.ensure_created().map_err(|error| {
            PluginHostError::new(
                "io",
                format!(
                    "无法准备宿主存储目录：{}",
                    sanitize_message(&error.to_string())
                ),
            )
        })?;
        let lock = IsolationLock::acquire(paths.data_dir())?;
        let root = paths.data_dir().to_path_buf();
        Self::open_inner(root, RootGuard::Storage(lock), paths, config, bindings)
    }

    /// 共享的打开流程：解析 sidecar、构造 P12/P13 运行时与组合生命周期、打开 P11
    /// 并构造同一 `HostServiceStack` 同时接入 P12 处理器与 P13 宿主服务。
    fn open_inner(
        root: PathBuf,
        root_guard: RootGuard,
        paths: StoragePaths,
        config: PluginHostConfig,
        bindings: HostServiceBindings,
    ) -> Result<Self, PluginHostError> {
        let PluginHostConfig {
            manager: manager_config,
            script: mut script_config,
            nsh: mut nsh_config,
            host_services,
            clipboard_history: history_config,
        } = config;
        if script_config.worker_program.is_none()
            && let Ok(value) = std::env::var("RUNBA_SCRIPT_WORKER")
        {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                script_config.worker_program = Some(PathBuf::from(trimmed));
            }
        }
        if script_config.worker_program.is_none()
            && let Some(found) = locate_sibling_worker_program()
        {
            script_config.worker_program = Some(found);
        }
        let host_version = manager_config.host_version.clone();
        let locales = nsh_config.locales.clone();
        nsh_config.host_version = host_version.clone();
        let custom_host_services = !is_default_local_host_services(&host_services);
        let script = ScriptRuntime::new(script_config)
            .map_err(|error| PluginHostError::new(error.code(), error.to_string()))?;
        let nsh_lifecycle = NshLifecycle::new();
        let services_slot: Arc<Mutex<Option<Arc<HostServiceStack>>>> = Arc::new(Mutex::new(None));
        let lifecycle = Arc::new(CompositeLifecycle {
            script: script.clone(),
            nsh: nsh_lifecycle.clone(),
            services: services_slot.clone(),
        });
        let manager = PluginManager::open(
            paths.clone(),
            manager_config,
            lifecycle.clone() as Arc<dyn PluginLifecycle>,
        )
        .map_err(|error| PluginHostError::from_manager(&error))?;
        let services = Arc::new(HostServiceStack::new_with_metadata_and_history(
            manager.clone(),
            bindings,
            host_version,
            locales,
            history_config,
        ));
        *services_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(services.clone());
        // 默认配置使用同一服务组合喂给 P12 与 P13；显式自定义 HostServices 仍只覆盖
        // P13 NSH，以保留 P14 既有注入语义。
        let nsh_services: Arc<dyn HostServices> = if custom_host_services {
            host_services
        } else {
            services.clone() as Arc<dyn HostServices>
        };
        let nsh = NshRuntime::new(Arc::new(manager.clone()), nsh_services, nsh_config)
            .map_err(|error| PluginHostError::new(error.code(), error.message()))?;
        nsh_lifecycle.attach(nsh.clone());
        Ok(Self {
            root,
            root_guard,
            paths,
            manager,
            script,
            nsh,
            services,
            lifecycle,
            install_lock: Mutex::new(()),
            cleanup_report: Mutex::new(None),
        })
    }

    /// 返回根目录路径：隔离模式下为隔离根，桌面模式下为 P06 数据目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 返回根目录排他锁文件路径，供诊断确认跨进程写入互斥位置。
    pub fn lock_path(&self) -> &Path {
        self.root_guard.lock_path()
    }

    /// 返回 P06 存储路径；隔离引擎固定为 `<root>/runba-test/{config,data,cache,logs}`。
    pub fn storage_paths(&self) -> &StoragePaths {
        &self.paths
    }

    /// 暴露真实 P11 管理器供桌面插件中心复用全部管理/权限接口，不在此复制一套。
    pub fn manager(&self) -> &PluginManager {
        &self.manager
    }

    /// 暴露 P12 脚本运行时，供桌面/测试直接检查工作进程与高级接口。
    pub fn script_runtime(&self) -> &ScriptRuntime {
        &self.script
    }

    /// 暴露 P13 NSH 运行时，供桌面打开面板与检查实例状态。
    pub fn nsh_runtime(&self) -> &NshRuntime {
        &self.nsh
    }

    /// 返回注入 P11 的组合生命周期句柄；桌面也可据此只读检查组合关系。
    pub fn lifecycle(&self) -> Arc<dyn PluginLifecycle> {
        self.lifecycle.clone() as Arc<dyn PluginLifecycle>
    }

    /// 返回 P12/P13 共用的宿主服务组合；桌面只需注入一次后端，两条运行时共用同一实例。
    pub fn host_service_stack(&self) -> Arc<HostServiceStack> {
        self.services.clone()
    }

    /// 以 `HostServices` trait 形式返回同一服务组合，便于诊断或显式 comparator。
    pub fn host_services(&self) -> Arc<dyn HostServices> {
        self.services.clone() as Arc<dyn HostServices>
    }

    /// 同步主题亮暗态：P13 运行时事件与 P12 `theme.current` 使用同一份状态。
    pub fn set_theme_dark(&self, dark: bool) {
        self.nsh.set_theme_dark(dark);
        self.services.set_theme_dark(dark);
    }

    /// 返回当前共享亮暗态；优先读取服务组合，P13 外部直接改主题时保持可观测。
    pub fn theme_dark(&self) -> bool {
        self.services.theme_dark() || self.nsh.theme_dark()
    }

    /// 执行声明式动作（copy-text/open-url/自身 invoke-command），只走注入后端。
    pub fn execute_declared_actions(
        &self,
        plugin_id: &str,
        actions: &[runba_contracts::Action],
    ) -> Result<Vec<DeclaredActionOutcome>, PluginHostError> {
        self.services
            .execute_declared_actions(plugin_id, actions)
            .map_err(|error| PluginHostError::new(error.code.as_str(), error.message))
    }

    /// 在隔离根内执行真实 P11 预检；同一引擎实例内保留内存令牌直至确认/关闭。
    ///
    /// 预检与确认共用一把非阻塞安装锁：若另一个线程正在确认或预检，直接返回
    /// `concurrent-write`，避免两个写入流程交叉消费预检令牌或覆盖事务状态。
    pub fn preflight(
        &self,
        package_path: impl AsRef<Path>,
    ) -> Result<PreflightReport, PluginHostError> {
        let _guard = self.try_install_guard()?;
        let path = package_path.as_ref();
        if path.as_os_str().is_empty() {
            return Err(PluginHostError::protocol(
                "invalid-argument",
                "preflight 需要非空 packagePath",
            ));
        }
        self.manager
            .preflight(PackageSource::local(path))
            .map_err(|error| PluginHostError::from_manager(&error))
    }

    /// 显式确认安装：把完整批准列表交给 P11 复核，并执行首次健康与失败回滚事务。
    pub fn confirm(
        &self,
        preflight_id: &str,
        approved_permissions: Vec<String>,
    ) -> Result<InstallReceipt, PluginHostError> {
        let cancel = CancelToken::new();
        self.confirm_cancellable(preflight_id, approved_permissions, &cancel)
    }

    /// 带取消令牌确认安装；取消只在 P11 切换活动版本前生效，之后按健康/回滚收口。
    pub fn confirm_cancellable(
        &self,
        preflight_id: &str,
        approved_permissions: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<InstallReceipt, PluginHostError> {
        let _guard = self.try_install_guard()?;
        let approval = InstallApproval {
            approved_permissions,
        };
        self.manager
            .confirm_install_cancellable(preflight_id, &approval, cancel)
            .map_err(|error| PluginHostError::from_manager(&error))
    }

    /// 解析当前活动插件的运行时描述符；每次调用读取 P11 权威注册表与最新 epoch。
    pub fn resolve_descriptor(
        &self,
        plugin_id: &str,
    ) -> Result<RuntimeDescriptor, PluginHostError> {
        self.manager
            .resolve_plugin_runtime(plugin_id)
            .map_err(|error| PluginHostError::from_manager(&error))
    }

    /// 只执行 action/script/nsh instant（或交由 P12 拒绝不支持模式）的命令。
    ///
    /// 每次都从 P11 重新解析描述符，确保请求 generation 使用最新授权代次；旧描述符
    /// 与旧代次由 P12 撤销表永久拒绝，调用方不能缓存描述符绕过换代。
    pub fn execute_command(
        &self,
        request: &CommandRequest,
        host: &dyn HostCallHandler,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, PluginHostError> {
        let descriptor = self.resolve_descriptor(&request.plugin_id)?;
        let v1_request = build_v1_request(&descriptor, request)?;
        let outcome = self
            .script
            .execute(&descriptor, &v1_request, host, cancel)
            .map_err(|error| PluginHostError::new(error.code(), error.to_string()))?;
        self.register_declared_actions(&descriptor, v1_request.command_id.as_str(), &outcome);
        Ok(outcome)
    }

    /// 登记成功命令返回的原始声明式动作，绑定当前描述符版本与授权 epoch；
    /// 仅非空声明式结果需要登记，后续执行只认这份原始输出。
    fn register_declared_actions(
        &self,
        descriptor: &RuntimeDescriptor,
        command_id: &str,
        outcome: &CommandOutcome,
    ) {
        if outcome.is_success() && !outcome.declared_actions.is_empty() {
            self.services.register_declared_actions(
                &descriptor.plugin_id,
                &descriptor.version,
                descriptor.authorization.epoch,
                command_id,
                &outcome.declared_actions,
            );
        }
    }

    /// 使用引擎内同一服务组合执行 action/script/nsh instant；保留原 `execute_command`
    /// 接受自定义 `HostCallHandler` 的兼容入口。
    pub fn execute_command_with_services(
        &self,
        request: &CommandRequest,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, PluginHostError> {
        self.execute_command(request, self.services.as_ref(), cancel)
    }

    /// 打开 NSH view 命令实例；仅接受 nsh 运行时的 view 命令，不启动脚本工作进程。
    pub fn open_nsh_view(
        &self,
        request: &CommandRequest,
    ) -> Result<(RuntimeDescriptor, NshSession), PluginHostError> {
        let descriptor = self.resolve_descriptor(&request.plugin_id)?;
        if descriptor.runtime != Runtime::Nsh {
            return Err(PluginHostError::new(
                "unsupported-command-mode",
                "只有 nsh 插件的 view 命令可以打开 NSH 实例",
            ));
        }
        let command = descriptor
            .manifest
            .commands
            .iter()
            .find(|command| command.id.as_str() == request.command_id)
            .ok_or_else(|| PluginHostError::new("invalid-request", "请求命令不在插件清单中"))?;
        if command.mode != CommandMode::View {
            return Err(PluginHostError::new(
                "unsupported-command-mode",
                "只有 view 模式命令可以打开 NSH 面板",
            ));
        }
        let launch = NshLaunch {
            command_id: request.command_id.clone(),
            context: request.context.clone(),
            locale: request.locale.clone(),
            timeout_ms: request.timeout_ms,
        };
        let session = self
            .nsh
            .open_instance(&descriptor, &launch)
            .map_err(|error| PluginHostError::new(error.code(), error.message()))?;
        Ok((descriptor, session))
    }

    /// 使用引擎内同一服务组合路由命令：action/script/nsh instant 走 P12，nsh view 走 P13。
    pub fn route_command_with_services(
        &self,
        request: &CommandRequest,
        cancel: &CancelToken,
    ) -> Result<RoutedCommand, PluginHostError> {
        self.route_command(request, self.services.as_ref(), cancel)
    }

    /// 按清单运行时与命令模式路由：action/script/nsh instant 走 P12，nsh view 走 P13。
    ///
    /// 路由前统一重新解析描述符并校验命令存在，确保请求代次与最新 P11 epoch 对齐；
    /// NSH view 创建实例级 HostChannel 会话，其余命令返回带声明动作的 v1 执行结果。
    pub fn route_command(
        &self,
        request: &CommandRequest,
        host: &dyn HostCallHandler,
        cancel: &CancelToken,
    ) -> Result<RoutedCommand, PluginHostError> {
        let descriptor = self.resolve_descriptor(&request.plugin_id)?;
        let command = descriptor
            .manifest
            .commands
            .iter()
            .find(|command| command.id.as_str() == request.command_id)
            .ok_or_else(|| PluginHostError::new("invalid-request", "请求命令不在插件清单中"))?;
        if descriptor.runtime == Runtime::Nsh && command.mode == CommandMode::View {
            let launch = NshLaunch {
                command_id: request.command_id.clone(),
                context: request.context.clone(),
                locale: request.locale.clone(),
                timeout_ms: request.timeout_ms,
            };
            let session = self
                .nsh
                .open_instance(&descriptor, &launch)
                .map_err(|error| PluginHostError::new(error.code(), error.message()))?;
            return Ok(RoutedCommand::NshView {
                descriptor: Box::new(descriptor),
                session: Box::new(session),
            });
        }
        let v1_request = build_v1_request(&descriptor, request)?;
        let outcome = self
            .script
            .execute(&descriptor, &v1_request, host, cancel)
            .map_err(|error| PluginHostError::new(error.code(), error.to_string()))?;
        self.register_declared_actions(&descriptor, v1_request.command_id.as_str(), &outcome);
        Ok(RoutedCommand::Script {
            descriptor: Box::new(descriptor),
            outcome: Box::new(outcome),
        })
    }

    /// 停止单个插件实例并推进 P11 授权代次；同时触发 P12/P13 组合停止回调。
    pub fn stop_plugin(
        &self,
        plugin_id: &str,
        reason: StopReason,
    ) -> Result<bool, PluginHostError> {
        let _guard = self.try_install_guard()?;
        self.manager
            .stop_plugin(plugin_id, reason)
            .map_err(|error| PluginHostError::from_manager(&error))
    }

    /// 批量停止全部插件实例并返回 P11 汇总报告（单项失败不阻断其余清理）。
    pub fn stop_all(&self, reason: StopReason) -> ShutdownReport {
        self.manager.stop_all(reason)
    }

    /// 退出清理：停止全部实例与脚本工作进程，并缓存幂等结果防止 Drop 再次换代。
    ///
    /// 不删除隔离根中的已安装插件目录与锁文件：前者留给调用方按回执检查/清理，
    /// 后者保持稳定 inode 防止删除与重新加锁之间出现并发窗口；运行时子进程必须在
    /// 返回前终止，避免 CLI 关闭后遗留 `runba-script-worker`。
    pub fn shutdown(&self) -> HostCleanupReport {
        let mut slot = self
            .cleanup_report
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(report) = slot.as_ref() {
            return report.clone();
        }
        let mut report = HostCleanupReport::default();
        // 先标记退出，避免 stop_all 逐插件回调把已授权的持久化配置当成禁用清空。
        self.services.begin_shutdown();
        let shutdown = self.manager.stop_all(StopReason::HostShutdown);
        report.stopped.extend(shutdown.stopped);
        for failure in shutdown.failures {
            report
                .failures
                .push(format!("{}: {}", failure.plugin_id, failure.message));
        }
        let _ = self.nsh.stop_all(NshStopReason::HostShutdown);
        if let Err(error) = self.script.shutdown() {
            report.failures.push(format!("script-shutdown: {}", error));
        }
        self.services.revoke_all();
        *slot = Some(report.clone());
        report
    }

    /// 非阻塞取得安装操作锁；并发 preflight/confirm/stop 写入直接拒绝而非排队。
    fn try_install_guard(&self) -> Result<MutexGuard<'_, ()>, PluginHostError> {
        match self.install_lock.try_lock() {
            Ok(guard) => Ok(guard),
            Err(TryLockError::WouldBlock) => Err(PluginHostError::concurrent_write(
                "宿主已有并发安装/写入操作，已拒绝本次请求",
            )),
            Err(TryLockError::Poisoned(_)) => Err(PluginHostError::new(
                "internal",
                "宿主安装操作锁已损坏，拒绝继续写入",
            )),
        }
    }
}

/// 在宿主可执行文件祖先目录中寻找同包分发的 `runba-script-worker` sidecar。
///
/// P12 默认只向上查找最多两级，覆盖正式安装同目录布局；隔离验证或工作区构建
/// 可能把二进制放在更深层目录，这里扩展搜索深度并在找到时写入显式路径，避免
/// 仅因测试/构建布局不同而误判 worker 缺失；仍找不到时保留 None 交 P12 报错。
fn locate_sibling_worker_program() -> Option<PathBuf> {
    let file_name = format!("runba-script-worker{}", std::env::consts::EXE_SUFFIX);
    let current = std::env::current_exe().ok()?;
    let mut directory = current.parent();
    for _ in 0..8 {
        let dir = directory?;
        let candidate = dir.join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        directory = dir.parent();
    }
    None
}

impl Drop for PluginHostEngine {
    /// 调用方未显式 shutdown 时也尽量停止子进程与实例，避免工作进程泄漏。
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// 为已解析描述符构造与当前授权代次一致的 v1 Request。
///
/// generation 固定取 `descriptor.authorization.epoch`，不接受调用方跨代次覆盖；
/// request/instance 关联 ID 未提供时生成 UUID，并通过 `validate_request` 复核结构。
pub fn build_v1_request(
    descriptor: &RuntimeDescriptor,
    request: &CommandRequest,
) -> Result<Request, PluginHostError> {
    let request_id = request.request_id.clone().unwrap_or_else(new_uuid);
    let instance_id = request.instance_id.clone().unwrap_or_else(new_uuid);
    let v1 = Request {
        schema_version: 1,
        r#type: RequestType::Request,
        request_id: Uuid(request_id),
        instance_id: Uuid(instance_id),
        generation: descriptor.authorization.epoch,
        plugin_id: PluginId(descriptor.plugin_id.clone()),
        command_id: CommandId(request.command_id.clone()),
        context: request.context.clone(),
        timeout_ms: request.timeout_ms,
        locale: request.locale.as_ref().map(|value| Locale(value.clone())),
    };
    validate_request(&v1).map_err(|error| {
        PluginHostError::new(
            "invalid-request",
            format!(
                "生成的 v1 请求无效：{}",
                sanitize_message(&error.to_string())
            ),
        )
    })?;
    Ok(v1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// 临时隔离根仅在系统临时目录内创建并在 Drop 删除，避免测试接触正式目录。
    struct TempRoot {
        path: PathBuf,
    }

    impl TempRoot {
        /// 创建唯一临时根目录并保留其普通绝对路径供隔离校验。
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "runba-p14h-unit-{label}-{}-{}",
                std::process::id(),
                new_uuid()
            ));
            fs::create_dir_all(&path).expect("创建临时根目录");
            Self { path }
        }
    }

    impl Drop for TempRoot {
        /// 测试结束清理临时目录，失败不覆盖断言结果。
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// 验证同一引擎内已有安装操作持锁时，后续写入立即以 concurrent-write 拒绝。
    #[test]
    fn concurrent_install_guard_is_rejected() {
        let temp = TempRoot::new("guard");
        let engine = PluginHostEngine::open_isolated(&temp.path).expect("打开隔离引擎");
        let _guard = engine.try_install_guard().expect("首次取得安装锁");
        let error = engine
            .preflight(temp.path.join("missing.runba"))
            .expect_err("并发预检必须被拒绝");
        assert_eq!(error.code(), "concurrent-write");
        let error = engine
            .confirm("token", Vec::new())
            .expect_err("并发确认必须被拒绝");
        assert_eq!(error.code(), "concurrent-write");
    }
}
