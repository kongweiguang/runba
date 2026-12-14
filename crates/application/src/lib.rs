// @author kongweiguang

//! Runba 应用层：编排生命周期、任务、取消与超时，并定义外部能力端口。
//!
//! 应用层不创建 Tokio 运行时、不访问文件系统或平台 API；具体实现由
//! `runba-infrastructure`、`runba-platform`、`runba-plugin-runtime` 提供，
//! 由 `runba-desktop` 唯一组合根装配。

#![forbid(unsafe_code)]

mod cancel;
mod error;
mod host;
mod ports;
mod task;

pub use cancel::{CancelFuture, CancelToken};
pub use error::{HostError, HostErrorKind};
pub use host::{AppHost, ShutdownReport, StartupReport};
pub use ports::{
    BoxFuture, HostPorts, PlatformDescriptor, PlatformInfo, PluginRuntime, TaskControl,
    TaskExecutor, Timer,
};
pub use runba_domain::{Generation, GenerationTracker, HostPhase};
pub use task::{RequestId, RequestTicket, TaskHandle};

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use futures::channel::oneshot;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    type SharedStopped = futures::future::Shared<BoxFuture<'static, ()>>;

    /// 构造可重复等待的停止信号；底层任务结束或丢弃时由发送端唤醒所有克隆等待者。
    fn shared_stop_signal(receiver: oneshot::Receiver<()>) -> SharedStopped {
        async move {
            let _ = receiver.await;
        }
        .boxed()
        .shared()
    }

    /// 测试用执行器：每个任务放到独立线程上用纯 futures 执行器运行，不引入 Tokio。
    struct ThreadExecutor;

    impl TaskExecutor for ThreadExecutor {
        /// 模拟真实执行器异步运行任务，并在 future 完全结束后才发出停止信号。
        fn spawn(
            &self,
            _name: &'static str,
            future: BoxFuture<'static, ()>,
        ) -> Result<Arc<dyn TaskControl>, HostError> {
            let (done_tx, done_rx) = oneshot::channel();
            let stopped = shared_stop_signal(done_rx);
            std::thread::spawn(move || {
                futures::executor::block_on(future);
                let _ = done_tx.send(());
            });
            Ok(Arc::new(ThreadTaskControl { stopped }))
        }
    }

    /// 测试用任务控制：取消由 CancelToken 处理，停止信号在任务线程结束后才完成。
    struct ThreadTaskControl {
        stopped: SharedStopped,
    }

    impl TaskControl for ThreadTaskControl {
        /// 测试场景不强制中止线程，依赖协作取消让 future 自行结束。
        fn cancel(&self) {}

        /// 等待任务线程真正结束再报告停止，避免测试把“已调用 cancel”当作停止。
        fn wait_stopped(&self) -> BoxFuture<'static, ()> {
            Box::pin(self.stopped.clone())
        }
    }

    /// 可暂存任务 future 的执行器，供测试在取消之后再手动轮询首次 work。
    struct StagedExecutor {
        future: Mutex<Option<BoxFuture<'static, ()>>>,
    }

    impl StagedExecutor {
        /// 创建没有待处理任务的暂存执行器。
        fn new() -> Self {
            Self {
                future: Mutex::new(None),
            }
        }

        /// 取走最近提交的任务 future；测试据此控制首次轮询时机。
        fn take_future(&self) -> BoxFuture<'static, ()> {
            self.future
                .lock()
                .expect("暂存锁未损坏")
                .take()
                .expect("应存在暂存的测试任务")
        }
    }

    impl TaskExecutor for StagedExecutor {
        /// 仅保存任务 future 和停止信号，不主动轮询，确保取消优先测试完全确定。
        fn spawn(
            &self,
            _name: &'static str,
            future: BoxFuture<'static, ()>,
        ) -> Result<Arc<dyn TaskControl>, HostError> {
            let (done_tx, done_rx) = oneshot::channel();
            let stopped = shared_stop_signal(done_rx);
            let wrapped: BoxFuture<'static, ()> = Box::pin(async move {
                future.await;
                let _ = done_tx.send(());
            });
            *self.future.lock().expect("暂存锁未损坏") = Some(wrapped);
            Ok(Arc::new(StagedControl { stopped }))
        }
    }

    /// 测试用暂存任务控制：cancel 故意 no-op，验证应用层自身不会在取消后触碰工作。
    struct StagedControl {
        stopped: SharedStopped,
    }

    impl TaskControl for StagedControl {
        /// 不提供执行器级强制中止，使测试只观察应用层取消优先级和停止句柄。
        fn cancel(&self) {}

        /// 只有暂存 future 被测试轮询到结束才报告停止；未轮询时保持 Pending。
        fn wait_stopped(&self) -> BoxFuture<'static, ()> {
            Box::pin(self.stopped.clone())
        }
    }

    /// 永远等待的计时器；用于让“任务先完成”的成功/失败用例总走结果分支。
    struct NeverTimer;

    impl Timer for NeverTimer {
        /// 永远 Pending，直到接收端先就绪并被 select 选中。
        fn sleep(&self, _duration: Duration) -> BoxFuture<'static, ()> {
            Box::pin(std::future::pending())
        }
    }

    /// 立即完成的计时器；用于确定性触发超时或停止等待上界，不真实等待。
    struct ImmediateTimer;

    impl Timer for ImmediateTimer {
        /// 直接返回 Ready，让 await_task/shutdown 的失败分支测试没有时间抖动。
        fn sleep(&self, _duration: Duration) -> BoxFuture<'static, ()> {
            Box::pin(std::future::ready(()))
        }
    }

    /// 仅第一次立即完成的计时器；用于先确定性触发 await 超时，再让停止等待真实完成。
    struct OnceImmediateTimer {
        calls: AtomicUsize,
    }

    impl OnceImmediateTimer {
        /// 创建尚未触发过立即超时的计时器。
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl Timer for OnceImmediateTimer {
        /// 首次请求直接 Ready 触发超时分支，后续等待停止的截止 future 保持 Pending。
        fn sleep(&self, _duration: Duration) -> BoxFuture<'static, ()> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Box::pin(std::future::ready(()))
            } else {
                Box::pin(std::future::pending())
            }
        }
    }

    /// 可切换成功的平台端口；用于隔离启动成功与平台故障路径。
    struct FakePlatform {
        should_fail: bool,
    }

    impl PlatformInfo for FakePlatform {
        /// 失败时返回端口错误，成功时返回固定的非空平台描述。
        fn describe(&self) -> Result<PlatformDescriptor, HostError> {
            if self.should_fail {
                return Err(HostError::port("platform", "模拟平台探测失败"));
            }
            Ok(PlatformDescriptor {
                os: "test-os".to_owned(),
                arch: "test-arch".to_owned(),
                family: "test-family".to_owned(),
            })
        }
    }

    /// 可切换激活失败的插件端口；记录启停次数以验证清理只执行一次。
    struct FakePlugins {
        fail_activate: bool,
        active: Mutex<bool>,
        activations: AtomicUsize,
        deactivations: AtomicUsize,
    }

    impl FakePlugins {
        /// 构造指定激活结果的假插件运行时。
        fn new(fail_activate: bool) -> Self {
            Self {
                fail_activate,
                active: Mutex::new(false),
                activations: AtomicUsize::new(0),
                deactivations: AtomicUsize::new(0),
            }
        }
    }

    impl PluginRuntime for FakePlugins {
        /// 按测试开关激活或返回显式错误，同时记录调用次数。
        fn activate(&self) -> Result<Generation, HostError> {
            if self.fail_activate {
                return Err(HostError::port("plugin-runtime", "模拟插件运行时激活失败"));
            }
            self.activations.fetch_add(1, Ordering::SeqCst);
            *self.active.lock().expect("测试锁未损坏") = true;
            Ok(Generation::FIRST)
        }

        /// 仅首次从激活状态停用时返回 true，保证重复清理可验证。
        fn deactivate(&self) -> Result<bool, HostError> {
            let mut active = self.active.lock().expect("测试锁未损坏");
            if !*active {
                return Ok(false);
            }
            *active = false;
            self.deactivations.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        }

        /// 仅激活时接受第一代次回调，供应用层生命周期测试使用。
        fn accepts_callback(&self, generation: Generation) -> bool {
            *self.active.lock().expect("测试锁未损坏") && generation == Generation::FIRST
        }
    }

    /// 总是返回端口错误的执行器，用来验证提交失败会原样向上传播。
    struct FailingExecutor;

    impl TaskExecutor for FailingExecutor {
        /// 模拟共享执行器无法接收任务，不启动任何后台线程。
        fn spawn(
            &self,
            _name: &'static str,
            _future: BoxFuture<'static, ()>,
        ) -> Result<Arc<dyn TaskControl>, HostError> {
            Err(HostError::port("executor", "模拟执行器拒绝任务"))
        }
    }

    /// 组装可控端口的宿主，减少各测试的重复初始化。
    fn host_with(
        platform_fail: bool,
        plugin_fail: bool,
        timer: Arc<dyn Timer>,
        executor: Arc<dyn TaskExecutor>,
    ) -> (AppHost, Arc<FakePlugins>) {
        let plugins = Arc::new(FakePlugins::new(plugin_fail));
        let ports = HostPorts::new(
            executor,
            timer,
            Arc::new(FakePlatform {
                should_fail: platform_fail,
            }),
            plugins.clone(),
        );
        (AppHost::new(ports), plugins)
    }

    /// 用纯 futures 执行器驱动异步退出，确保应用层测试不依赖 Tokio 运行时。
    fn shutdown_blocking(host: &mut AppHost) -> Result<ShutdownReport, HostError> {
        futures::executor::block_on(host.shutdown())
    }

    /// 启动失败应向上传播端口错误，退出清理仍可运行且重复退出不再触及插件。
    #[test]
    fn startup_failure_propagates_and_cleanup_still_runs() {
        let (mut host, plugins) =
            host_with(true, false, Arc::new(NeverTimer), Arc::new(ThreadExecutor));
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        host.register_cleanup("test-cleanup", move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("启动阶段可注册清理");

        let error = host.start().expect_err("平台探测失败应阻止启动");
        assert_eq!(error.kind(), HostErrorKind::Port);
        assert_eq!(host.phase(), HostPhase::Starting);

        let first = shutdown_blocking(&mut host).expect("启动失败后仍应完成清理");
        assert!(!first.already_stopped);
        assert_eq!(first.cleanup_executed, vec!["test-cleanup"]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(plugins.activations.load(Ordering::SeqCst), 0);

        let second = shutdown_blocking(&mut host).expect("重复退出应幂等成功");
        assert!(second.already_stopped);
        assert!(second.cleanup_executed.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// 插件激活失败同样传播错误；启动成功路径应注册并执行插件回收钩子。
    #[test]
    fn plugin_activation_failure_and_success_cleanup_are_observable() {
        let (mut failing, plugins) =
            host_with(false, true, Arc::new(NeverTimer), Arc::new(ThreadExecutor));
        let error = failing.start().expect_err("插件激活失败应阻止启动");
        assert_eq!(error.kind(), HostErrorKind::Port);
        assert_eq!(plugins.deactivations.load(Ordering::SeqCst), 0);
        let report = shutdown_blocking(&mut failing).expect("清理应成功");
        assert!(report.cleanup_executed.is_empty());

        let (mut host, plugins) =
            host_with(false, false, Arc::new(NeverTimer), Arc::new(ThreadExecutor));
        let startup = host.start().expect("启动成功");
        assert_eq!(startup.plugin_generation, Generation::FIRST);
        assert_eq!(host.phase(), HostPhase::Running);
        assert!(plugins.accepts_callback(startup.plugin_generation));

        let report = shutdown_blocking(&mut host).expect("退出成功");
        assert_eq!(report.cleanup_executed, vec!["plugin-runtime"]);
        assert_eq!(plugins.deactivations.load(Ordering::SeqCst), 1);
        assert!(!plugins.accepts_callback(startup.plugin_generation));
        let repeat = shutdown_blocking(&mut host).expect("重复退出成功");
        assert!(repeat.already_stopped);
        assert_eq!(plugins.deactivations.load(Ordering::SeqCst), 1);
    }

    /// 清理失败必须返回错误并停留在 Stopping；重试只再次执行失败钩子，
    /// 成功钩子只执行一次，直到失败钩子成功后阶段才进入 Stopped。
    #[test]
    fn cleanup_failure_is_retried_without_repeating_successful_hooks() {
        let (mut host, _plugins) =
            host_with(false, false, Arc::new(NeverTimer), Arc::new(ThreadExecutor));
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let first_events = events.clone();
        let first_calls = Arc::new(AtomicUsize::new(0));
        let first_counter = first_calls.clone();
        host.register_cleanup("first", move || {
            first_events
                .lock()
                .expect("测试锁未损坏")
                .push("first".to_owned());
            first_counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("注册第一个清理");
        let broken_events = events.clone();
        let broken_attempts = Arc::new(AtomicUsize::new(0));
        let broken_counter = broken_attempts.clone();
        host.register_cleanup("broken", move || {
            let attempt = broken_counter.fetch_add(1, Ordering::SeqCst) + 1;
            broken_events
                .lock()
                .expect("测试锁未损坏")
                .push(format!("broken:{attempt}"));
            if attempt < 3 {
                Err(HostError::port("cleanup", "模拟清理失败"))
            } else {
                Ok(())
            }
        })
        .expect("注册失败清理");
        let last_events = events.clone();
        let last_calls = Arc::new(AtomicUsize::new(0));
        let last_counter = last_calls.clone();
        host.register_cleanup("last", move || {
            last_events
                .lock()
                .expect("测试锁未损坏")
                .push("last".to_owned());
            last_counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("注册最后清理");
        host.start().expect("启动成功");

        let first = shutdown_blocking(&mut host).expect_err("首次清理失败应返回错误");
        assert_eq!(first.kind(), HostErrorKind::Shutdown);
        assert!(first.message().contains("broken"));
        assert_eq!(host.phase(), HostPhase::Stopping);
        assert_eq!(
            *events.lock().expect("测试锁未损坏"),
            vec!["last", "broken:1", "first"]
        );
        assert_eq!(first_calls.load(Ordering::SeqCst), 1);
        assert_eq!(last_calls.load(Ordering::SeqCst), 1);
        assert_eq!(broken_attempts.load(Ordering::SeqCst), 1);

        let second = shutdown_blocking(&mut host).expect_err("失败钩子未恢复前仍应返回错误");
        assert_eq!(second.kind(), HostErrorKind::Shutdown);
        assert_eq!(host.phase(), HostPhase::Stopping);
        assert_eq!(
            *events.lock().expect("测试锁未损坏"),
            vec!["last", "broken:1", "first", "broken:2"]
        );
        assert_eq!(first_calls.load(Ordering::SeqCst), 1);
        assert_eq!(last_calls.load(Ordering::SeqCst), 1);

        let third = shutdown_blocking(&mut host).expect("失败钩子第三次成功后应清理完成");
        assert!(!third.already_stopped);
        assert_eq!(third.phase, HostPhase::Stopped);
        assert_eq!(third.cleanup_executed, vec!["broken"]);
        assert_eq!(
            *events.lock().expect("测试锁未损坏"),
            vec!["last", "broken:1", "first", "broken:2", "broken:3"]
        );
        assert_eq!(first_calls.load(Ordering::SeqCst), 1);
        assert_eq!(last_calls.load(Ordering::SeqCst), 1);

        let fourth = shutdown_blocking(&mut host).expect("已停止后的重复退出不应再次执行钩子");
        assert!(fourth.already_stopped);
        assert!(fourth.cleanup_executed.is_empty());
        assert_eq!(events.lock().expect("测试锁未损坏").len(), 5);
    }

    /// 执行器提交失败应保留端口类别；停机后提交任务必须被生命周期规则拒绝。
    #[test]
    fn executor_error_propagates_and_submit_after_shutdown_is_rejected() {
        let (mut host, _plugins) = host_with(
            false,
            false,
            Arc::new(NeverTimer),
            Arc::new(FailingExecutor),
        );
        host.start().expect("启动成功");
        let error = host
            .submit("failing", async { Ok::<(), HostError>(()) })
            .expect_err("执行器拒绝任务应返回错误");
        assert_eq!(error.kind(), HostErrorKind::Port);
        assert!(error.message().contains("模拟执行器拒绝任务"));
        assert_eq!(host.active_task_count(), 0);

        shutdown_blocking(&mut host).expect("退出成功");
        let error = host
            .submit("after-stop", async { Ok::<(), HostError>(()) })
            .expect_err("停止后不允许提交任务");
        assert_eq!(error.kind(), HostErrorKind::Lifecycle);
    }

    /// 一次性验证成功、任务失败、取消、超时和过期代次过滤全部经过应用编排层。
    #[test]
    fn task_success_failure_cancel_timeout_and_stale_generation() {
        // 成功任务。
        let (mut host, _plugins) =
            host_with(false, false, Arc::new(NeverTimer), Arc::new(ThreadExecutor));
        host.start().expect("启动成功");
        let handle = host
            .submit("success", async { Ok::<u32, HostError>(7) })
            .expect("提交成功任务");
        let value = futures::executor::block_on(host.await_task(handle, Duration::from_secs(1)))
            .expect("任务应成功");
        assert_eq!(value, 7);
        assert_eq!(host.active_task_count(), 0);

        // 任务失败。
        let handle = host
            .submit("failure", async {
                Err::<(), HostError>(HostError::task_failed("test", "模拟任务失败"))
            })
            .expect("提交失败任务");
        let error = futures::executor::block_on(host.await_task(handle, Duration::from_secs(1)))
            .expect_err("任务错误应传播");
        assert_eq!(error.kind(), HostErrorKind::TaskFailed);
        assert_eq!(error.message(), "模拟任务失败");

        // 显式取消：任务等待门控，取消令牌应使接收端得到取消错误并等任务真正停止。
        let (gate_tx, gate_rx) = oneshot::channel::<()>();
        let handle = host
            .submit("cancel", async move {
                gate_rx
                    .await
                    .map_err(|_| HostError::task_failed("test", "门控关闭"))?;
                Ok(())
            })
            .expect("提交取消任务");
        handle.cancel();
        let error = futures::executor::block_on(host.await_task(handle, Duration::from_secs(1)))
            .expect_err("取消应返回错误");
        assert_eq!(error.kind(), HostErrorKind::TaskCancelled);
        assert_eq!(host.active_task_count(), 0);
        drop(gate_tx);
        shutdown_blocking(&mut host).expect("退出成功");

        // 超时：立即计时器保证确定性命中超时分支，并等任务停止后再返回超时。
        let (mut timeout_host, _plugins) = host_with(
            false,
            false,
            Arc::new(OnceImmediateTimer::new()),
            Arc::new(ThreadExecutor),
        );
        timeout_host.start().expect("启动成功");
        let handle = timeout_host
            .submit("timeout", std::future::pending::<Result<(), HostError>>())
            .expect("提交超时任务");
        let error =
            futures::executor::block_on(timeout_host.await_task(handle, Duration::from_millis(1)))
                .expect_err("任务应超时");
        assert_eq!(error.kind(), HostErrorKind::TaskTimedOut);
        assert_eq!(timeout_host.active_task_count(), 0);
        shutdown_blocking(&mut timeout_host).expect("退出成功");

        // 过期任务：完成后宿主代次已推进，结果必须被丢弃。
        let (mut stale_host, _plugins) =
            host_with(false, false, Arc::new(NeverTimer), Arc::new(ThreadExecutor));
        stale_host.start().expect("启动成功");
        let (gate_tx, gate_rx) = oneshot::channel::<u32>();
        let handle = stale_host
            .submit("stale", async move {
                let value = gate_rx
                    .await
                    .map_err(|_| HostError::task_failed("test", "门控关闭"))?;
                Ok(value)
            })
            .expect("提交过期任务");
        stale_host.advance_generation().expect("推进代次成功");
        gate_tx.send(99).expect("门控仍开放");
        let error =
            futures::executor::block_on(stale_host.await_task(handle, Duration::from_secs(1)))
                .expect_err("旧代次结果应被丢弃");
        assert_eq!(error.kind(), HostErrorKind::StaleTask);
        shutdown_blocking(&mut stale_host).expect("退出成功");
    }

    /// 取消已请求时首次轮询不得触碰工作 future，即使它立即就能返回成功。
    #[test]
    fn cancelled_task_never_polls_ready_side_effect_work() {
        let executor = Arc::new(StagedExecutor::new());
        let (mut host, _plugins) = host_with(false, false, Arc::new(NeverTimer), executor.clone());
        host.start().expect("启动成功");

        let side_effect = Arc::new(AtomicBool::new(false));
        let flag = side_effect.clone();
        let handle = host
            .submit("ready-side-effect", async move {
                flag.store(true, Ordering::SeqCst);
                Ok::<(), HostError>(())
            })
            .expect("提交任务");
        handle.cancel();
        let staged = executor.take_future();
        futures::executor::block_on(staged);

        let error = futures::executor::block_on(host.await_task(handle, Duration::from_secs(1)))
            .expect_err("取消应先于已就绪工作生效");
        assert_eq!(error.kind(), HostErrorKind::TaskCancelled);
        assert!(
            !side_effect.load(Ordering::SeqCst),
            "已取消任务的工作 future 不能被首次轮询"
        );
        assert_eq!(host.active_task_count(), 0);
        shutdown_blocking(&mut host).expect("退出成功");
    }

    /// 任务在等待上界内未真正停止时必须保留为活动任务，并阻止退出清理误报成功。
    #[test]
    fn unstoppable_task_blocks_cleanup_and_reports_failure() {
        let executor = Arc::new(StagedExecutor::new());
        let (mut host, _plugins) =
            host_with(false, false, Arc::new(ImmediateTimer), executor.clone());
        host.start().expect("启动成功");
        host.set_task_stop_timeout(Duration::from_millis(10));
        let cleanup_calls = Arc::new(AtomicUsize::new(0));
        let counter = cleanup_calls.clone();
        host.register_cleanup("must-not-run", move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("注册清理钩子");

        let handle = host
            .submit("stuck", std::future::pending::<Result<(), HostError>>())
            .expect("提交卡住任务");
        let await_error =
            futures::executor::block_on(host.await_task(handle, Duration::from_secs(1)))
                .expect_err("任务未停止不能静默丢弃");
        assert_eq!(await_error.kind(), HostErrorKind::TaskTimedOut);
        assert!(await_error.message().contains("未真正停止"));
        assert_eq!(host.active_task_count(), 1);

        let shutdown_error = shutdown_blocking(&mut host).expect_err("任务未停不能报告清理成功");
        assert_eq!(shutdown_error.kind(), HostErrorKind::Shutdown);
        assert!(shutdown_error.message().contains("stuck"));
        assert_eq!(host.phase(), HostPhase::Stopping);
        assert_eq!(
            cleanup_calls.load(Ordering::SeqCst),
            0,
            "任务未真正停止前不得执行清理钩子"
        );
    }
}
