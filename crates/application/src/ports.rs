// @author kongweiguang

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use runba_domain::Generation;

use crate::HostError;

/// 应用层使用的异步任务类型。用标准库 Future 抹去具体类型，
/// 让应用层不依赖 Tokio；真正运行时由 desktop 通过端口注入。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 共享执行器端口：应用层只提交已组合好的任务，不创建或关闭运行时。
pub trait TaskExecutor: Send + Sync + 'static {
    /// 把任务提交到共享执行器，并返回可用于兜底中止的控制句柄。
    fn spawn(
        &self,
        name: &'static str,
        future: BoxFuture<'static, ()>,
    ) -> Result<Arc<dyn TaskControl>, HostError>;
}

/// 单个后台任务的控制端口；取消必须允许重复调用，便于退出流程多次触发。
pub trait TaskControl: Send + Sync {
    /// 请求中止底层任务；协作式取消由应用层令牌负责，这里作为强制兜底。
    fn cancel(&self);

    /// 返回到底层任务真正停止后才完成的 future。
    ///
    /// 实现必须保留真实执行句柄（例如 Tokio JoinHandle），让应用层在清理资源前
    /// 能异步、有界地确认任务已终结；重复调用和取消后调用都必须安全，不能阻塞线程。
    fn wait_stopped(&self) -> BoxFuture<'static, ()>;
}

/// 计时端口：应用层用可注入的睡眠 future 实现超时，测试不需要真实等待。
pub trait Timer: Send + Sync + 'static {
    /// 返回在指定时长后完成的 future；实现必须能在当前进程的共享运行环境中被轮询。
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()>;
}

/// 平台探测结果 DTO，只含展示/诊断必需的只读信息，不暴露系统路径或用户数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformDescriptor {
    pub os: String,
    pub arch: String,
    pub family: String,
}

/// 平台信息端口；P05/P07 的平台能力扩展应在自己的适配器内实现，不扩大这个基础端口。
pub trait PlatformInfo: Send + Sync + 'static {
    /// 探测当前平台基础信息；失败时返回带组件上下文的错误而不是空字符串。
    fn describe(&self) -> Result<PlatformDescriptor, HostError>;
}

/// 插件运行时端口：P04 只冻结激活/回收和实例代次边界。
///
/// 真正的脚本工作进程、NSH 实例、权限核验与超时终止属于 P12/P13，
/// 届时在实现内部扩展，不改变应用层对“何时可以接受回调”的判定方式。
pub trait PluginRuntime: Send + Sync + 'static {
    /// 激活运行时并返回本次实例代次；重复激活必须失败。
    fn activate(&self) -> Result<Generation, HostError>;

    /// 停用运行时并切断旧代次；返回是否确实从激活状态切换，重复调用必须幂等。
    fn deactivate(&self) -> Result<bool, HostError>;

    /// 判断给定代次的回调是否仍属于当前活实例。
    fn accepts_callback(&self, generation: Generation) -> bool;
}

/// 应用层所依赖的全部端口集合；由 desktop 唯一组合根实际装配后注入。
#[derive(Clone)]
pub struct HostPorts {
    pub executor: Arc<dyn TaskExecutor>,
    pub timer: Arc<dyn Timer>,
    pub platform: Arc<dyn PlatformInfo>,
    pub plugins: Arc<dyn PluginRuntime>,
}

impl HostPorts {
    /// 显式收集四个基础端口，避免 AppHost 在内部自行构造任何运行时或平台实现。
    pub fn new(
        executor: Arc<dyn TaskExecutor>,
        timer: Arc<dyn Timer>,
        platform: Arc<dyn PlatformInfo>,
        plugins: Arc<dyn PluginRuntime>,
    ) -> Self {
        Self {
            executor,
            timer,
            platform,
            plugins,
        }
    }
}
