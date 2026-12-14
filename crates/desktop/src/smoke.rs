// @author kongweiguang

use std::time::Duration;

use futures::channel::oneshot;
use runba_application::{AppHost, HostError, HostErrorKind, HostPhase, PluginRuntime};
use serde::Serialize;

use crate::{BootOptions, DesktopHost};

const SMOKE_PROBE: &[u8] = b"runba-p04-isolated-workspace-probe";

/// 结构化冒烟报告；字段来自本次真实运行结果，任一项检查失败都不会输出成功报告。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SmokeReport {
    pub status: &'static str,
    pub product: &'static str,
    pub version: &'static str,
    pub mode: &'static str,
    pub data_scope: &'static str,
    pub platform: PlatformSummary,
    pub checks: Vec<SmokeCheck>,
    pub shutdown: ShutdownSummary,
}

/// 平台探测摘要，复用启动时实际拿到的平台端口结果。
#[derive(Debug, Serialize)]
pub struct PlatformSummary {
    pub os: String,
    pub arch: String,
    pub family: String,
}

/// 单项检查结果；`passed` 由实际观测值计算，detail 保留原始证据方便定位。
#[derive(Debug, Serialize)]
pub struct SmokeCheck {
    pub name: &'static str,
    pub passed: bool,
    pub detail: String,
}

/// 退出与重复退出摘要，证明资源清理只执行一次且外部回调/任务已被切断。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShutdownSummary {
    pub first_cleanup: Vec<&'static str>,
    pub already_stopped_on_repeat: bool,
    pub repeat_cleanup: Vec<&'static str>,
    pub workspace_removed: bool,
    pub callback_rejected_after_shutdown: bool,
    pub submit_rejected_after_shutdown: bool,
}

struct SuccessEvidence {
    has_runtime_context: bool,
    on_worker_thread: bool,
    thread_name: Option<String>,
}

struct TaskFacts {
    success: SuccessEvidence,
    failure_kind: Option<HostErrorKind>,
    failure_message: Option<String>,
    timeout_kind: Option<HostErrorKind>,
    cancel_started: bool,
    cancel_kind: Option<HostErrorKind>,
    stale_kind: Option<HostErrorKind>,
    stale_generation_advanced: bool,
}

/// 构造单项检查结果；调用方传入由真实运行计算出的布尔值和证据文本。
fn check(name: &'static str, passed: bool, detail: impl Into<String>) -> SmokeCheck {
    SmokeCheck {
        name,
        passed,
        detail: detail.into(),
    }
}

/// 在当前共享 Tokio 运行时上驱动真实任务，覆盖成功、故障、超时、取消和过期代次。
async fn run_task_checks(host: &mut AppHost) -> Result<TaskFacts, HostError> {
    let caller_id = std::thread::current().id();
    let handle = host.submit("smoke-success", async move {
        let has_runtime_context = tokio::runtime::Handle::try_current().is_ok();
        let current_id = std::thread::current().id();
        let thread_name = std::thread::current().name().map(str::to_owned);
        Ok::<SuccessEvidence, HostError>(SuccessEvidence {
            has_runtime_context,
            on_worker_thread: current_id != caller_id,
            thread_name,
        })
    })?;
    let success = host.await_task(handle, Duration::from_secs(5)).await?;

    let failure_handle = host.submit("smoke-failure", async {
        Err::<(), HostError>(HostError::task_failed("smoke", "预期的任务故障"))
    })?;
    let failure = host
        .await_task(failure_handle, Duration::from_secs(5))
        .await
        .err();
    let failure_kind = failure.as_ref().map(HostError::kind);
    let failure_message = failure.as_ref().map(|error| error.message().to_owned());

    let timeout_handle = host.submit(
        "smoke-timeout",
        std::future::pending::<Result<(), HostError>>(),
    )?;
    let timeout_kind = host
        .await_task(timeout_handle, Duration::from_millis(60))
        .await
        .err()
        .map(|error| error.kind());

    let (started_sender, started_receiver) = oneshot::channel::<()>();
    let cancel_handle = host.submit("smoke-cancel", async move {
        let _ = started_sender.send(());
        std::future::pending::<Result<(), HostError>>().await
    })?;
    let cancel_started = started_receiver.await.is_ok();
    cancel_handle.cancel();
    let cancel_kind = host
        .await_task(cancel_handle, Duration::from_secs(5))
        .await
        .err()
        .map(|error| error.kind());

    let generation_before = host.generation();
    let (gate_sender, gate_receiver) = oneshot::channel::<u32>();
    let stale_handle = host.submit("smoke-stale", async move {
        let value = gate_receiver
            .await
            .map_err(|_| HostError::task_failed("smoke", "过期任务门控通道关闭"))?;
        Ok(value)
    })?;
    let generation_after = host.advance_generation()?;
    let _ = gate_sender.send(42);
    let stale_kind = host
        .await_task(stale_handle, Duration::from_secs(5))
        .await
        .err()
        .map(|error| error.kind());

    Ok(TaskFacts {
        success,
        failure_kind,
        failure_message,
        timeout_kind,
        cancel_started,
        cancel_kind,
        stale_kind,
        stale_generation_advanced: generation_after != generation_before,
    })
}

/// 执行完整 P04 冒烟：真实启动、隔离目录探针、共享 Tokio 任务、错误/取消/过期与幂等退出。
///
/// 任一步发生未预期错误或检查不通过都返回 `Err`，由 CLI 非零退出；
/// 成功报告中的每项检查都来自本次实际运行观测，不预设通过。
pub fn run_smoke() -> Result<SmokeReport, HostError> {
    let mut host = DesktopHost::boot(BootOptions::smoke())?;
    let startup = host.startup().clone();
    let mut checks = Vec::new();

    let running = host.phase() == HostPhase::Running;
    checks.push(check(
        "startup",
        running,
        format!(
            "phase={}; os={}; arch={}; pluginGeneration={}",
            host.phase().as_str(),
            startup.platform.os,
            startup.platform.arch,
            startup.plugin_generation.get()
        ),
    ));

    let probe = host.probe_workspace(SMOKE_PROBE);
    let probe_passed = probe.is_ok();
    let probe_detail = match &probe {
        Ok(()) => "write/read roundtrip ok".to_owned(),
        Err(error) => error.to_string(),
    };
    checks.push(check(
        "isolated-workspace-probe",
        probe_passed,
        probe_detail,
    ));

    let root_in_temp = host
        .workspace_root()
        .is_some_and(|root| root.starts_with(std::env::temp_dir()));
    checks.push(check(
        "isolated-workspace-root",
        root_in_temp,
        format!("underSystemTemp={root_in_temp}"),
    ));

    let task_facts = {
        let (runtime, app) = host
            .split_mut()
            .ok_or_else(|| HostError::lifecycle("desktop", "共享运行时在启动后不可用"))?;
        runtime.block_on(run_task_checks(app))?
    };

    let success = &task_facts.success;
    checks.push(check(
        "task-success",
        success.has_runtime_context && success.on_worker_thread,
        format!(
            "onWorker={}; hasTokioContext={}; thread={:?}",
            success.on_worker_thread, success.has_runtime_context, success.thread_name
        ),
    ));
    let failure_ok = task_facts.failure_kind == Some(HostErrorKind::TaskFailed)
        && task_facts
            .failure_message
            .as_deref()
            .is_some_and(|message| message.contains("预期的任务故障"));
    checks.push(check(
        "task-error-propagation",
        failure_ok,
        format!(
            "kind={:?}; message={:?}",
            task_facts.failure_kind, task_facts.failure_message
        ),
    ));
    checks.push(check(
        "task-timeout",
        task_facts.timeout_kind == Some(HostErrorKind::TaskTimedOut),
        format!("kind={:?}", task_facts.timeout_kind),
    ));
    checks.push(check(
        "task-cancel",
        task_facts.cancel_started && task_facts.cancel_kind == Some(HostErrorKind::TaskCancelled),
        format!(
            "started={}; kind={:?}",
            task_facts.cancel_started, task_facts.cancel_kind
        ),
    ));
    checks.push(check(
        "task-stale-generation",
        task_facts.stale_generation_advanced
            && task_facts.stale_kind == Some(HostErrorKind::StaleTask),
        format!(
            "generationAdvanced={}; kind={:?}",
            task_facts.stale_generation_advanced, task_facts.stale_kind
        ),
    ));

    let callback_before_shutdown = host.plugins().accepts_callback(startup.plugin_generation);
    checks.push(check(
        "plugin-callback-before-shutdown",
        callback_before_shutdown,
        format!("accepted={callback_before_shutdown}"),
    ));

    let first_shutdown = host.shutdown();
    let workspace_removed = matches!(host.workspace_exists(), Ok(false));
    let callback_after_shutdown = host.plugins().accepts_callback(startup.plugin_generation);
    let submit_after_kind = host
        .app_mut()
        .submit("after-shutdown", async { Ok::<(), HostError>(()) })
        .err()
        .map(|error| error.kind());
    let second_shutdown = host.shutdown();
    let workspace_removed_after_repeat = matches!(host.workspace_exists(), Ok(false));

    let first_error = first_shutdown.as_ref().err().cloned();
    let first_report = first_shutdown.as_ref().ok();
    let first_cleanup = first_report
        .map(|report| report.cleanup_executed.clone())
        .unwrap_or_default();
    let cleanup_ok = first_report.is_some_and(|report| {
        !report.already_stopped
            && report.phase == HostPhase::Stopped
            && report.cleanup_executed == vec!["plugin-runtime", "isolated-workspace"]
    });
    checks.push(check(
        "shutdown-cleanup",
        cleanup_ok,
        format!(
            "firstError={:?}; cleanup={:?}; phase={:?}",
            first_error.as_ref().map(|error| error.kind()),
            first_cleanup,
            host.phase()
        ),
    ));

    checks.push(check(
        "workspace-removed",
        workspace_removed && workspace_removed_after_repeat,
        format!(
            "removedAfterFirst={workspace_removed}; removedAfterRepeat={workspace_removed_after_repeat}"
        ),
    ));
    checks.push(check(
        "plugin-callback-rejected-after-shutdown",
        callback_before_shutdown && !callback_after_shutdown,
        format!("before={callback_before_shutdown}; after={callback_after_shutdown}"),
    ));
    checks.push(check(
        "submit-rejected-after-shutdown",
        submit_after_kind == Some(HostErrorKind::Lifecycle),
        format!("kind={submit_after_kind:?}"),
    ));

    let repeat_ok = second_shutdown
        .as_ref()
        .is_ok_and(|report| report.already_stopped && report.cleanup_executed.is_empty());
    let repeat_cleanup = second_shutdown
        .as_ref()
        .map(|report| report.cleanup_executed.clone())
        .unwrap_or_default();
    let already_stopped_on_repeat = second_shutdown
        .as_ref()
        .is_ok_and(|report| report.already_stopped);
    checks.push(check(
        "repeat-shutdown",
        repeat_ok,
        format!("alreadyStopped={already_stopped_on_repeat}; cleanup={repeat_cleanup:?}"),
    ));

    if let Some(error) = first_error {
        return Err(error);
    }
    second_shutdown?;
    let failed: Vec<&str> = checks
        .iter()
        .filter(|check| !check.passed)
        .map(|check| check.name)
        .collect();
    if !failed.is_empty() {
        return Err(HostError::verification(
            "smoke",
            format!("冒烟检查未通过：{}", failed.join(", ")),
        ));
    }

    Ok(SmokeReport {
        status: "ok",
        product: "runba",
        version: env!("CARGO_PKG_VERSION"),
        mode: "headless-smoke",
        data_scope: "isolated-temp",
        platform: PlatformSummary {
            os: startup.platform.os,
            arch: startup.platform.arch,
            family: startup.platform.family,
        },
        checks,
        shutdown: ShutdownSummary {
            first_cleanup,
            already_stopped_on_repeat,
            repeat_cleanup,
            workspace_removed,
            callback_rejected_after_shutdown: callback_before_shutdown && !callback_after_shutdown,
            submit_rejected_after_shutdown: submit_after_kind == Some(HostErrorKind::Lifecycle),
        },
    })
}
