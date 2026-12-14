// @author kongweiguang

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use runba_application::{
    BoxFuture, Generation, HostError, HostErrorKind, HostPhase, HostPorts, PlatformDescriptor,
    PlatformInfo, PluginRuntime, TaskControl, TaskExecutor, Timer,
};
use runba_plugin_runtime::RuntimeOwner;

use crate::BootOptions;
use crate::host::DesktopHost;
use crate::smoke::run_smoke;

/// 测试用永不完成的计时器，仅用于注入启动失败场景，不会真正等待。
struct NeverTimer;

impl Timer for NeverTimer {
    /// 启动失败测试不会进入任务等待分支，返回 Pending 避免引入额外时间依赖。
    fn sleep(&self, _duration: Duration) -> BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }
}

/// 测试用总是失败的执行器，用于确认 DesktopHost 装配路径不吞掉端口错误。
struct FailingExecutor;

impl TaskExecutor for FailingExecutor {
    /// 直接返回端口错误，不创建任何后台任务。
    fn spawn(
        &self,
        _name: &'static str,
        _future: BoxFuture<'static, ()>,
    ) -> Result<Arc<dyn TaskControl>, HostError> {
        Err(HostError::port("executor", "模拟执行器拒绝任务"))
    }
}

/// 测试用总是失败的平台适配器，用于验证组合根启动失败传播。
struct FailingPlatform;

impl PlatformInfo for FailingPlatform {
    /// 返回显式端口错误，阻止宿主进入运行阶段。
    fn describe(&self) -> Result<PlatformDescriptor, HostError> {
        Err(HostError::port("platform", "模拟平台探测失败"))
    }
}

/// 测试用插件运行时，用于启动失败路径中保持可观察状态。
struct IdlePlugins;

impl PluginRuntime for IdlePlugins {
    /// 返回错误以模拟插件运行时无法激活。
    fn activate(&self) -> Result<Generation, HostError> {
        Err(HostError::port("plugin-runtime", "模拟插件激活失败"))
    }

    /// 未激活时停用返回 false，符合端口幂等约定。
    fn deactivate(&self) -> Result<bool, HostError> {
        Ok(false)
    }

    /// 未激活时拒绝所有回调。
    fn accepts_callback(&self, _generation: Generation) -> bool {
        false
    }
}

/// 默认启动应真实探测平台、激活插件运行时，并在首次退出执行清理、重复退出保持幂等。
#[test]
fn boot_default_starts_and_shuts_down_idempotently() {
    let mut host = DesktopHost::boot(BootOptions::default()).expect("默认启动成功");
    assert_eq!(host.phase(), HostPhase::Running);
    assert!(!host.startup().platform.os.is_empty());
    assert!(host.workspace_root().is_none());
    assert!(host.startup().plugin_generation.get() >= 1);

    let first = host.shutdown().expect("首次退出成功");
    assert!(!first.already_stopped);
    assert_eq!(first.phase, HostPhase::Stopped);
    assert_eq!(first.cleanup_executed, vec!["plugin-runtime"]);

    let second = host.shutdown().expect("重复退出成功");
    assert!(second.already_stopped);
    assert!(second.cleanup_executed.is_empty());
    assert_eq!(second.phase, HostPhase::Stopped);
}

/// 隔离启动应把工作目录建在系统临时目录、探针可读写、退出后目录被删除且旧回调失效。
#[test]
fn isolated_boot_probes_and_removes_workspace_after_shutdown() {
    let mut host = DesktopHost::boot(BootOptions::smoke()).expect("隔离启动成功");
    let root = host.workspace_root().expect("应存在隔离目录").to_path_buf();
    assert!(root.starts_with(std::env::temp_dir()));
    assert!(host.workspace_exists().expect("可查询目录存在"));
    host.probe_workspace(b"desktop-unit-probe")
        .expect("隔离探针读写应成功");

    let plugin_generation = host.startup().plugin_generation;
    assert!(
        host.plugins().accepts_callback(plugin_generation),
        "运行中当前代次回调应被接受"
    );

    let report = host.shutdown().expect("退出成功");
    assert_eq!(
        report.cleanup_executed,
        vec!["plugin-runtime", "isolated-workspace"]
    );
    assert!(!root.exists());
    assert!(!host.workspace_exists().expect("退出后可查询目录"));
    assert!(
        !host.plugins().accepts_callback(plugin_generation),
        "退出后旧代次回调必须被拒绝"
    );
    assert_eq!(host.phase(), HostPhase::Stopped);

    let repeat = host.shutdown().expect("重复退出成功");
    assert!(repeat.already_stopped);
    assert!(repeat.cleanup_executed.is_empty());
}

/// 清理钩子失败必须保留错误与 Stopping 阶段，重试只执行失败钩子且不重复成功钩子。
#[test]
fn shutdown_cleanup_failure_is_retried_without_repeating_success_hooks() {
    let mut host = DesktopHost::boot(BootOptions::smoke()).expect("隔离启动成功");
    let root = host.workspace_root().expect("应存在隔离目录").to_path_buf();
    let success_calls = Arc::new(AtomicUsize::new(0));
    let success_counter = success_calls.clone();
    host.app_mut()
        .register_cleanup("success-hook", move || {
            success_counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("运行阶段可注册成功清理");
    let broken_calls = Arc::new(AtomicUsize::new(0));
    let broken_counter = broken_calls.clone();
    host.app_mut()
        .register_cleanup("failing-hook", move || {
            let attempt = broken_counter.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt < 3 {
                Err(HostError::port("cleanup", "模拟退出清理失败"))
            } else {
                Ok(())
            }
        })
        .expect("运行阶段可注册失败清理");

    let first = host.shutdown().expect_err("首次清理失败应返回错误");
    assert_eq!(first.kind(), HostErrorKind::Shutdown);
    assert!(first.message().contains("failing-hook"));
    assert_eq!(host.phase(), HostPhase::Stopping);
    assert_eq!(success_calls.load(Ordering::SeqCst), 1);
    assert_eq!(broken_calls.load(Ordering::SeqCst), 1);
    assert!(
        !root.exists(),
        "失败钩子报错后仍应继续执行其余清理并删除隔离目录"
    );
    assert!(
        !host
            .plugins()
            .accepts_callback(host.startup().plugin_generation)
    );

    let second = host
        .shutdown()
        .expect_err("失败钩子未恢复前重复退出仍应返回错误");
    assert_eq!(second.kind(), HostErrorKind::Shutdown);
    assert_eq!(host.phase(), HostPhase::Stopping);
    assert_eq!(success_calls.load(Ordering::SeqCst), 1);
    assert_eq!(broken_calls.load(Ordering::SeqCst), 2);

    let third = host.shutdown().expect("失败钩子第三次成功后应完成退出");
    assert!(!third.already_stopped);
    assert_eq!(third.phase, HostPhase::Stopped);
    assert_eq!(third.cleanup_executed, vec!["failing-hook"]);
    assert_eq!(success_calls.load(Ordering::SeqCst), 1);
    assert_eq!(broken_calls.load(Ordering::SeqCst), 3);

    let fourth = host.shutdown().expect("已停止后重复退出应幂等成功");
    assert!(fourth.already_stopped);
    assert!(fourth.cleanup_executed.is_empty());
    assert_eq!(success_calls.load(Ordering::SeqCst), 1);
    assert_eq!(broken_calls.load(Ordering::SeqCst), 3);
}

/// 同步阻塞在 poll 中的活动任务必须先真正停止，退出清理才能删除隔离目录且不残留。
#[test]
fn shutdown_waits_for_blocking_task_before_cleanup() {
    let mut host = DesktopHost::boot(BootOptions::smoke()).expect("隔离启动成功");
    let root = host.workspace_root().expect("应存在隔离目录").to_path_buf();
    let (started_tx, started_rx) = mpsc::channel();
    let effect = Arc::new(AtomicBool::new(false));
    let task_effect = effect.clone();
    let task_root = root.clone();
    {
        let (_, app) = host.split_mut().expect("运行时可用");
        let _handle = app
            .submit("blocking-writer", async move {
                let _ = started_tx.send(());
                std::thread::sleep(Duration::from_millis(100));
                let target = task_root.join("late-write");
                let _ = std::fs::create_dir_all(&target);
                let _ = std::fs::write(target.join("marker.txt"), b"late");
                task_effect.store(true, Ordering::SeqCst);
                Ok::<(), HostError>(())
            })
            .expect("提交阻塞任务");
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("任务应已开始执行");
    }

    let report = host.shutdown().expect("退出应等待任务停止后成功");
    assert_eq!(report.cancelled_tasks, 1);
    assert_eq!(report.phase, HostPhase::Stopped);
    assert_eq!(
        report.cleanup_executed,
        vec!["plugin-runtime", "isolated-workspace"]
    );
    assert!(
        effect.load(Ordering::SeqCst),
        "测试任务应完成其 poll 内副作用"
    );
    assert!(
        !root.exists(),
        "清理必须发生在任务真正停止之后，不能留下任务重建的目录"
    );
    assert!(!host.workspace_exists().expect("退出后可查询目录"));
}

/// 任务超过停止等待上界时退出必须返回错误、保留目录与运行时，待任务真正结束后重试成功。
#[test]
fn shutdown_reports_failure_until_slow_task_actually_stops() {
    let mut host = DesktopHost::boot(BootOptions::smoke()).expect("隔离启动成功");
    let root = host.workspace_root().expect("应存在隔离目录").to_path_buf();
    host.app_mut()
        .set_task_stop_timeout(Duration::from_millis(50));
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let task_root = root.clone();
    {
        let (_, app) = host.split_mut().expect("运行时可用");
        let _handle = app
            .submit("slow-writer", async move {
                let _ = started_tx.send(());
                std::thread::sleep(Duration::from_millis(200));
                let target = task_root.join("slow-write");
                let _ = std::fs::create_dir_all(&target);
                let _ = std::fs::write(target.join("marker.txt"), b"slow");
                let _ = done_tx.send(());
                Ok::<(), HostError>(())
            })
            .expect("提交慢任务");
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("任务应已开始执行");
    }

    let started_at = Instant::now();
    let error = host
        .shutdown()
        .expect_err("任务未在等待上界内停止时不能报告成功");
    assert_eq!(error.kind(), HostErrorKind::Shutdown);
    assert!(
        started_at.elapsed() < Duration::from_secs(1),
        "等待必须有界，不能无限阻塞"
    );
    assert_eq!(host.phase(), HostPhase::Stopping);
    assert!(
        host.workspace_exists().expect("可查询目录"),
        "任务未停止前不得执行目录清理"
    );

    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("慢任务应最终完成");
    let report = host.shutdown().expect("任务真正停止后重试退出应成功");
    assert_eq!(report.phase, HostPhase::Stopped);
    assert_eq!(
        report.cleanup_executed,
        vec!["plugin-runtime", "isolated-workspace"]
    );
    assert!(!root.exists());
    assert!(!host.workspace_exists().expect("退出后可查询目录"));
}

/// 异步退出入口应可在非运行时线程驱动清理、移除目录并保持重复调用幂等。
#[test]
fn async_shutdown_cleans_workspace_without_runtime_block_on_wrapper() {
    let mut host = DesktopHost::boot(BootOptions::smoke()).expect("隔离启动成功");
    let root = host.workspace_root().expect("应存在隔离目录").to_path_buf();

    let report = futures::executor::block_on(host.shutdown_async()).expect("异步退出成功");
    assert_eq!(report.phase, HostPhase::Stopped);
    assert_eq!(
        report.cleanup_executed,
        vec!["plugin-runtime", "isolated-workspace"]
    );
    assert!(!root.exists());

    let repeat = futures::executor::block_on(host.shutdown_async()).expect("异步重复退出成功");
    assert!(repeat.already_stopped);
    assert!(repeat.cleanup_executed.is_empty());
}

/// 组合根启动阶段遇到端口故障应返回原始错误，并清理运行时而不泄漏活动宿主。
#[test]
fn boot_propagates_startup_port_failure() {
    let error = DesktopHost::boot_with(BootOptions::default(), |handle| {
        let executor = Arc::new(FailingExecutor);
        let timer = Arc::new(NeverTimer);
        let ports = HostPorts::new(
            executor,
            timer,
            Arc::new(FailingPlatform),
            Arc::new(IdlePlugins),
        );
        let _ = handle;
        (ports, Arc::new(RuntimeOwner::new()))
    })
    .err()
    .expect("启动失败必须返回错误");
    assert_eq!(error.kind(), HostErrorKind::Port);
    assert!(error.message().contains("模拟平台探测失败"));
}

/// 完整冒烟报告必须来自实际运行：状态成功、检查全部通过、重复退出不重复清理且目录已删除。
#[test]
fn smoke_report_reflects_real_runtime_checks() {
    let report = run_smoke().expect("冒烟应通过");
    assert_eq!(report.status, "ok");
    assert_eq!(report.mode, "headless-smoke");
    assert_eq!(report.data_scope, "isolated-temp");
    assert!(!report.platform.os.is_empty());
    assert!(!report.checks.is_empty());
    for check in &report.checks {
        assert!(check.passed, "检查 {} 未通过：{}", check.name, check.detail);
    }
    for required in [
        "startup",
        "isolated-workspace-probe",
        "task-success",
        "task-error-propagation",
        "task-timeout",
        "task-cancel",
        "task-stale-generation",
        "shutdown-cleanup",
        "workspace-removed",
        "repeat-shutdown",
    ] {
        assert!(
            report.checks.iter().any(|check| check.name == required),
            "报告缺少检查 {required}"
        );
    }
    assert_eq!(
        report.shutdown.first_cleanup,
        vec!["plugin-runtime", "isolated-workspace"]
    );
    assert!(report.shutdown.already_stopped_on_repeat);
    assert!(report.shutdown.repeat_cleanup.is_empty());
    assert!(report.shutdown.workspace_removed);
    assert!(report.shutdown.callback_rejected_after_shutdown);
    assert!(report.shutdown.submit_rejected_after_shutdown);
}
