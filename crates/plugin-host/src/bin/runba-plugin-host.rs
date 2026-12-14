// @author kongweiguang

//! `runba-plugin-host` 二进制入口：提供桌面与 CLI 共用的 `plugin-bridge` NDJSON 子进程。
//!
//! 用法：`runba-plugin-host plugin-bridge --isolated-root <系统临时目录绝对路径>`。
//! stdout 只承载协议 JSON 行；启动失败把稳定错误码写到 stderr 并以退出码 2 结束，
//! 正常 EOF/`shutdown` 会在清理运行时子进程后以 0 退出。

#![forbid(unsafe_code)]

use std::io::{self, BufWriter};
use std::process::ExitCode;

use runba_plugin_host::{PluginHostEngine, parse_bridge_args, serve_bridge};

/// 进程入口：只返回退出码，协议之外的诊断全部走 stderr。
fn main() -> ExitCode {
    run_bridge()
}

/// 解析参数、打开隔离引擎并运行 NDJSON 循环；失败码区分启动失败(2)与协议 IO 失败(1)。
fn run_bridge() -> ExitCode {
    let root = match parse_bridge_args(std::env::args_os().skip(1)) {
        Ok(root) => root,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let engine = match PluginHostEngine::open_isolated(&root) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let stdin = io::stdin();
    let stdout = io::stdout();
    let result = serve_bridge(&engine, stdin.lock(), BufWriter::new(stdout.lock()));
    match result {
        Ok(report) => {
            for failure in report.failures {
                eprintln!("cleanup: {failure}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(1)
        }
    }
}
