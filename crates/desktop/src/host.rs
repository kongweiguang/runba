// @author kongweiguang

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runba_application::{AppHost, HostError, HostPhase, HostPorts, ShutdownReport, StartupReport};
use runba_infrastructure::{IsolatedWorkspace, TokioExecutor, TokioTimer};
use runba_platform::SystemPlatform;
use runba_plugin_runtime::RuntimeOwner;
use tokio::runtime::{Builder, Handle, Runtime};

/// 启动选项。P04 只有是否创建一次性隔离工作目录这一个开关，
/// 正式目录/配置选择留给 P06，避免在这里提前冻结不稳定契约。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BootOptions {
    pub isolated_workspace: bool,
}

impl BootOptions {
    /// `--smoke` 使用系统临时目录下的隔离目录，不读取任何正式数据路径。
    pub fn smoke() -> Self {
        Self {
            isolated_workspace: true,
        }
    }
}

/// 桌面组合根：拥有共享 Tokio 运行时、应用宿主、插件运行时和可选隔离目录。
///
/// 所有后台任务、计时器和清理都挂在同一个宿主/运行时上；退出时先让应用层
/// 取消任务并执行钩子，再关闭运行时，保证资源回收顺序可验证。
pub struct DesktopHost {
    runtime: Option<Runtime>,
    host: AppHost,
    plugins: Arc<RuntimeOwner>,
    workspace: Option<Arc<Mutex<IsolatedWorkspace>>>,
    workspace_root: Option<PathBuf>,
    startup: StartupReport,
}

impl DesktopHost {
    /// 使用真实适配器装配并启动宿主。
    ///
    /// 运行时只在这里创建一次；执行器和计时器共享同一个 Handle，平台探测使用
    /// 编译期常量适配器，插件运行时使用 P04 的生命周期/代次守卫。
    pub fn boot(options: BootOptions) -> Result<Self, HostError> {
        Self::boot_with(options, |handle| {
            let executor = Arc::new(TokioExecutor::new(handle.clone()));
            let timer = Arc::new(TokioTimer::new(handle.clone()));
            let plugins = Arc::new(RuntimeOwner::new());
            let ports = HostPorts::new(
                executor,
                timer,
                Arc::new(SystemPlatform::new()),
                plugins.clone(),
            );
            (ports, plugins)
        })
    }

    /// 内部装配入口，允许单元测试注入故障端口而仍走同一条运行时/启动/清理路径。
    pub(crate) fn boot_with<F>(options: BootOptions, build_ports: F) -> Result<Self, HostError>
    where
        F: FnOnce(&Handle) -> (HostPorts, Arc<RuntimeOwner>),
    {
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("runba-worker")
            .enable_time()
            .build()
            .map_err(|error| {
                HostError::port("runtime", format!("创建共享 Tokio 运行时失败：{error}"))
            })?;
        let handle = runtime.handle().clone();
        let (ports, plugins) = build_ports(&handle);
        let mut host = AppHost::new(ports);

        let mut workspace = None;
        let mut workspace_root = None;
        if options.isolated_workspace {
            let created = match IsolatedWorkspace::create("smoke") {
                Ok(created) => created,
                Err(error) => {
                    runtime.shutdown_timeout(Duration::from_millis(250));
                    return Err(error);
                }
            };
            let root = created.root().to_path_buf();
            let shared = Arc::new(Mutex::new(created));
            let cleanup_shared = shared.clone();
            if let Err(error) = host.register_cleanup("isolated-workspace", move || {
                let mut guard = cleanup_shared.lock().map_err(|_| {
                    HostError::port("workspace", "隔离工作目录锁已损坏，无法执行清理")
                })?;
                guard.cleanup().map(|_| ())
            }) {
                if let Ok(mut guard) = shared.lock() {
                    let _ = guard.cleanup();
                }
                runtime.shutdown_timeout(Duration::from_millis(250));
                return Err(error);
            }
            workspace = Some(shared);
            workspace_root = Some(root);
        }

        let startup = match host.start() {
            Ok(report) => report,
            Err(error) => {
                // 启动失败同样要执行已注册清理并关闭运行时，不能把临时目录或工作线程留给进程。
                let _ = runtime.block_on(host.shutdown());
                runtime.shutdown_timeout(Duration::from_millis(250));
                return Err(error);
            }
        };

        Ok(Self {
            runtime: Some(runtime),
            host,
            plugins,
            workspace,
            workspace_root,
            startup,
        })
    }

    /// 异步有序退出：供 UI/事件循环线程调用，不阻塞当前线程。
    ///
    /// 先等待应用层取消并确认所有任务真正停止、重试可重试的清理钩子；只有宿主确已进入
    /// `Stopped` 才关闭共享运行时。若任务未停或清理失败，保留运行时与宿主状态供下次重试，
    /// 返回错误而不误报清理成功。运行时关闭使用后台方式，避免在 UI 线程等待超时。
    pub async fn shutdown_async(&mut self) -> Result<ShutdownReport, HostError> {
        let result = self.host.shutdown().await;
        if result.is_ok()
            && let Some(runtime) = self.runtime.take()
        {
            runtime.shutdown_background();
        }
        result
    }

    /// 同步退出包装：供 CLI、测试和 Drop 兜底使用。
    ///
    /// 内部通过共享运行时驱动异步退出 future，等任务真正停止并完成清理后才关闭运行时；
    /// 失败时保留运行时供重复调用重试失败清理或等待残留任务结束。UI 线程应改用
    /// `shutdown_async`，避免在任何等待上阻塞界面线程。
    pub fn shutdown(&mut self) -> Result<ShutdownReport, HostError> {
        let result = {
            let Self { runtime, host, .. } = self;
            match runtime.as_ref() {
                Some(runtime) => runtime.block_on(host.shutdown()),
                None => futures::executor::block_on(host.shutdown()),
            }
        };
        if result.is_ok()
            && let Some(runtime) = self.runtime.take()
        {
            // 所有任务和带 Drop 中止的计时器都已结束，给运行时一个很短的明确收尾窗口，
            // 让 CLI/测试在返回后不再留有工作线程；UI 线程应走上面的异步入口。
            runtime.shutdown_timeout(Duration::from_millis(500));
        }
        result
    }

    /// 向隔离工作目录写入并读回探针，验证数据确实落在系统临时目录的一次性目录中。
    pub fn probe_workspace(&self, marker: &[u8]) -> Result<(), HostError> {
        let shared = self
            .workspace
            .as_ref()
            .ok_or_else(|| HostError::invalid_request("desktop", "当前宿主没有启用隔离工作目录"))?;
        let guard = shared
            .lock()
            .map_err(|_| HostError::port("workspace", "隔离工作目录锁已损坏，无法验证探针"))?;
        guard.verify_roundtrip(marker).map(|_| ())
    }

    /// 查询隔离目录是否仍存在；未启用隔离目录时返回 false。
    pub fn workspace_exists(&self) -> Result<bool, HostError> {
        let Some(shared) = self.workspace.as_ref() else {
            return Ok(false);
        };
        let guard = shared
            .lock()
            .map_err(|_| HostError::port("workspace", "隔离工作目录锁已损坏，无法查询状态"))?;
        Ok(guard.exists())
    }

    /// 返回隔离目录根路径；仅用于验证其位于系统临时目录以及清理前后对照。
    pub fn workspace_root(&self) -> Option<&Path> {
        self.workspace_root.as_deref()
    }

    /// 返回启动报告，包含真实平台探测和插件实例代次。
    pub fn startup(&self) -> &StartupReport {
        &self.startup
    }

    /// 返回宿主当前阶段，供 CLI 和测试核对启动/退出结果。
    pub fn phase(&self) -> HostPhase {
        self.host.phase()
    }

    /// 复制共享运行时句柄供同一进程的 P06/P07/P08 后台任务与存储服务复用。
    ///
    /// 桌面不另建 Tokio 运行时：初始化、搜索、索引刷新、图标读取与持久化全部
    /// 调度到该句柄，退出时由宿主统一关闭。
    pub(crate) fn runtime_handle(&self) -> Option<Handle> {
        self.runtime
            .as_ref()
            .map(|runtime| runtime.handle().clone())
    }

    /// 拆出共享运行时引用和可变应用宿主，供同一 crate 内的 smoke/测试在运行时上驱动任务。
    pub(crate) fn split_mut(&mut self) -> Option<(&Runtime, &mut AppHost)> {
        self.runtime
            .as_ref()
            .map(|runtime| (runtime, &mut self.host))
    }

    /// 获取应用宿主可变引用，供测试注册清理钩子或检查停机后拒绝提交。
    pub(crate) fn app_mut(&mut self) -> &mut AppHost {
        &mut self.host
    }

    /// 获取插件运行时句柄，用于核对退出后旧代次回调是否被拒绝。
    pub(crate) fn plugins(&self) -> &Arc<RuntimeOwner> {
        &self.plugins
    }
}

impl Drop for DesktopHost {
    /// 兜底清理：正常路径应显式调用 `shutdown` 并处理错误，但 panic 或提前返回时
    /// 仍尽力执行应用清理和运行时关闭，避免遗留临时目录或活动线程。
    ///
    /// 若首次重试仍失败（例如任务阻塞住或在清理失败），最后以非阻塞后台方式释放
    /// 运行时，避免 Drop 在调用线程无限等待；资源错误已由显式 shutdown 返回。
    fn drop(&mut self) {
        if self.runtime.is_some() || self.host.phase() != HostPhase::Stopped {
            let _ = self.shutdown();
            if let Some(runtime) = self.runtime.take() {
                runtime.shutdown_background();
            }
        }
    }
}
