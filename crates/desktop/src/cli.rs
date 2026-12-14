// @author kongweiguang

use std::process::ExitCode;

use runba_application::{HostError, HostPhase};
use runba_ui::present_error;

use crate::{BootOptions, DesktopHost, run_smoke};

const USAGE: &str = "用法：
  runba --version    输出版本号
  runba --smoke      运行无窗口隔离冒烟并输出 JSON 报告
  runba --help       显示本帮助
  runba              执行一次核心启动与有序退出（P04 阶段暂无图形界面）";

/// 把错误按“原因、实际状态、恢复操作”输出到 stderr，避免只暴露内部错误码。
fn report_error(error: &HostError, phase: HostPhase) {
    let presentation = present_error(error, phase);
    eprintln!("runba 错误：");
    eprintln!("原因：{}", presentation.reason);
    eprintln!("实际状态：{}", presentation.state);
    eprintln!("恢复操作：{}", presentation.recovery);
}

/// 默认模式执行真实的无窗口启动与有序退出；P05/P09 接入事件循环和窗口后替换这里。
fn run_default() -> ExitCode {
    let result = DesktopHost::boot(BootOptions::default()).and_then(|mut host| host.shutdown());
    match result {
        Ok(report) if report.phase == HostPhase::Stopped => {
            println!(
                "runba {} 核心宿主已完成启动与有序退出（P04 阶段无界面；使用 --smoke 查看完整自检）。",
                env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
        Ok(report) => {
            let error =
                HostError::verification("desktop", format!("退出后宿主阶段异常：{}", report.phase));
            report_error(&error, report.phase);
            ExitCode::FAILURE
        }
        Err(error) => {
            report_error(&error, HostPhase::Stopped);
            ExitCode::FAILURE
        }
    }
}

/// 执行 `--smoke` 并输出结构化报告；报告序列化失败或自检失败都返回非零退出码。
fn run_smoke_command() -> ExitCode {
    match run_smoke() {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(json) => {
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                let failure =
                    HostError::verification("cli", format!("冒烟报告序列化失败：{error}"));
                report_error(&failure, HostPhase::Stopped);
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            report_error(&error, HostPhase::Stopped);
            ExitCode::FAILURE
        }
    }
}

/// 解析产品参数并返回进程退出码。
///
/// 只实现 P04 明确需要的版本、冒烟、帮助与默认启动退出入口；未知参数返回 2，
/// 实际运行失败返回 1，便于 xtask 和后续验收入口直接检查退出码。
pub fn run<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = String>,
{
    let args: Vec<String> = args.into_iter().collect();
    match args.as_slice() {
        [] => run_default(),
        [arg] if arg == "--version" || arg == "-V" => {
            println!("runba {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        [arg] if arg == "--smoke" => run_smoke_command(),
        [arg] if arg == "--help" || arg == "-h" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        [arg] if arg.starts_with('-') => {
            eprintln!("未知参数：{arg}");
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        _ => {
            eprintln!("参数无法识别或过多");
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
