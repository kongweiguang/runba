// @author kongweiguang

use std::process::ExitCode;

/// 产品入口只把命令行参数转交库内 CLI 逻辑，方便集成测试直接复用同一退出码语义。
fn main() -> ExitCode {
    runba_desktop::cli::run(std::env::args().skip(1))
}
