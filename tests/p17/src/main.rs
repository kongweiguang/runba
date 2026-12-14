// @author kongweiguang

//! P17 独立验收工程入口：把同一份验收实现以 p17-market 特性编译，
//! 从而在独立 Cargo 工作区里复用 P16 测试夹具完成签名测试市场全链路。

#![allow(unexpected_cfgs)]

#[path = "../../../crates/plugin-host/examples/p17_plugin_host_acceptance.rs"]
mod acceptance;

/// 独立验收工程直接委托共享实现运行并返回其进程退出码。
fn main() {
    std::process::exit(acceptance::run_acceptance_cli());
}
