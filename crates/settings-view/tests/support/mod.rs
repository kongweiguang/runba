// @author kongweiguang

//! P21 测试与验收共用夹具：隔离工作区、P06 真实 SQLite、P11 真实管理器与测试 ZIP 包。
//!
//! 全部数据只写入系统临时目录下的 `IsolatedWorkspace`，宿主端口使用内存适配器，
//! 不修改系统开机项、正式配置、用户桌面或真实插件目录。

#![allow(dead_code)]

use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runba_infrastructure::{
    IsolatedWorkspace, LogConfig, SqliteConfig, StorageEnvironment, StoragePaths,
};
use runba_plugin_manager::{
    InstallApproval, ManagerConfig, NoopLifecycle, PackageSource, PluginManager,
};
use runba_settings_view::{MemoryHostPort, SettingsService};
use tokio::runtime::Runtime;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const ICON_BYTES: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];

/// 隔离测试环境：持有唯一 Tokio 运行时、P06 存储服务、P11 管理器和内存宿主端口。
pub struct TestEnv {
    pub workspace: IsolatedWorkspace,
    pub paths: StoragePaths,
    pub runtime: Runtime,
    pub host: Arc<MemoryHostPort>,
    pub manager: PluginManager,
    pub service: Option<SettingsService>,
}

impl TestEnv {
    /// 创建隔离环境并打开真实 SQLite 与 P11 管理器；默认设置在打开时尚未写入数据库。
    pub fn new(label: &str) -> Result<Self, String> {
        let workspace = IsolatedWorkspace::create(label)
            .map_err(|error| format!("创建隔离工作区失败：{error}"))?;
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .map_err(|error| format!("构造隔离存储路径失败：{error}"))?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|error| format!("创建隔离测试运行时失败：{error}"))?;
        let manager = PluginManager::open(
            paths.clone(),
            ManagerConfig::default(),
            Arc::new(NoopLifecycle),
        )
        .map_err(|error| format!("打开 P11 管理器失败：{error}"))?;
        let initial = runba_settings_view::SettingsState::default();
        let host = Arc::new(MemoryHostPort::new(&initial));
        let service = SettingsService::open_blocking(
            runtime.handle().clone(),
            paths.clone(),
            SqliteConfig::default(),
            LogConfig::default(),
            manager.clone(),
            host.clone(),
        )
        .map_err(|error| format!("打开 P21 服务失败：{error}"))?;
        Ok(Self {
            workspace,
            paths,
            runtime,
            host,
            manager,
            service: Some(service),
        })
    }

    /// 借用当前设置服务；测试期间由环境持有唯一实例，Drop 时先关闭存储再删除目录。
    pub fn service(&self) -> &SettingsService {
        self.service.as_ref().expect("测试环境服务尚未关闭")
    }

    /// 隔离工作区根目录，供测试构造唯一临时目录与导出文件路径。
    pub fn root(&self) -> &Path {
        self.workspace.root()
    }

    /// 在隔离工作区生成一个真实 `.runba` 包文件，返回绝对路径。
    pub fn write_plugin_package(
        &self,
        id: &str,
        name: &str,
        permissions: &[&str],
    ) -> Result<PathBuf, String> {
        let bytes = build_plugin_package(id, name, permissions);
        let path = self.root().join(format!("{id}.runba"));
        fs::write(&path, bytes).map_err(|error| format!("写入测试包失败：{error}"))?;
        Ok(path)
    }

    /// 通过真实 P11 预检与确认安装测试插件并返回安装后的插件 ID。
    pub fn install_plugin(&self, id: &str, permissions: &[&str]) -> Result<String, String> {
        let path = self.write_plugin_package(id, "P21 测试插件", permissions)?;
        let report = self
            .manager
            .preflight(PackageSource::local(&path))
            .map_err(|error| format!("预检测试插件失败：{} ({})", error.message(), error.code()))?;
        let approval = InstallApproval::all(&report.manifest);
        self.manager
            .confirm_install(&report.preflight_id, &approval)
            .map_err(|error| {
                format!(
                    "确认安装测试插件失败：{} ({})",
                    error.message(),
                    error.code()
                )
            })?;
        Ok(id.to_owned())
    }
}

impl Drop for TestEnv {
    /// 先释放共享 SQLite 句柄再清理隔离目录，避免 Windows 占用文件导致清理失败。
    fn drop(&mut self) {
        let _ = self.service.take();
        let _ = self.workspace.cleanup();
    }
}

/// 生成声明 `storage`/运行时权限的最小真实 NSH 插件包；仅用于隔离测试与验收。
pub fn build_plugin_package(id: &str, name: &str, permissions: &[&str]) -> Vec<u8> {
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "id": id,
        "name": name,
        "version": "1.0.0",
        "description": "P21 隔离权限测试插件",
        "author": "Runba Test",
        "license": "MIT",
        "icon": "icon.png",
        "apiVersion": 1,
        "minHostVersion": "1.0.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/view.js",
        "commands": [
            {
                "id": "open",
                "title": "打开插件",
                "accepts": ["empty", "text"],
                "mode": "view"
            }
        ],
        "permissions": permissions
    });
    let manifest_bytes = serde_json::to_vec(&manifest).expect("序列化测试清单");
    let script = format!("export const plugin = {{ id: '{id}' }};\n");
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in [
        ("plugin.json", manifest_bytes.as_slice()),
        ("dist/view.js", script.as_bytes()),
        ("icon.png", ICON_BYTES),
        ("README.md", b"# P21 Test Plugin\n"),
    ] {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file(name, options).expect("写入测试包条目");
        writer.write_all(data).expect("写入测试包内容");
    }
    writer.finish().expect("完成测试 ZIP").into_inner()
}

/// 计算字节 SHA-256 十六进制摘要，供测试核对导出回执与备份文件。
pub fn sha256_bytes(bytes: &[u8]) -> String {
    runba_settings_view::sha256_hex(bytes)
}
