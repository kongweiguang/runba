// @author kongweiguang

//! P24 主程序手动检查更新与隔离暂存交付。
//!
//! 模块边界：
//! - `manifest`：更新清单 v1 字段、公网 HTTPS 约束、Minisign 兼容 Ed25519 验签与序号防回滚；
//! - `service`：后台检查流程、双语反馈文案、限长下载、摘要校验、隔离暂存与显式安装确认；
//! - `runtime`：共享阻塞池单飞协调器、Production `rfd` 对话框与平台安装包打开适配器。
//!
//! 正式更新源与公钥只来自编译期 `RUNBA_UPDATE_URL` / `RUNBA_UPDATE_PUBLIC_KEY`；未配置或
//! 配置无效时明确给出手动升级方法，不回退到运行时环境、目录响应或测试公钥。测试只使用
//! 临时密钥与隔离传输，Test/Development 环境不创建真实对话框或网络传输。

mod manifest;
mod runtime;
mod service;

pub(crate) use runtime::{UpdateRuntime, UpdateStart};
