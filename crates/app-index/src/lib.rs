// @author kongweiguang

//! 应用索引适配器：三端只读发现、稳定 ID、真实启动目标去重、图标延迟缓存、
//! 增量刷新与失效清理、冷启动快照与损坏自动重建。
//!
//! 本 crate 只做基础设施适配，不依赖 UI、不创建 Tokio 运行时、不读取剪贴板、
//! 不记录搜索输入或敏感文件名。公开 API 分为三层：
//! - `AppIndex`：加载/重建快照、增量刷新、按稳定 ID 查询、启动/定位和懒加载图标；
//! - `AppEntry`：仅供宿主搜索与执行使用的不透明应用记录（可按契约生成动作与图标）；
//! - `IndexWatcher`：显式来源目录的轮询监听，变更时触发增量刷新并回传差异。
//!
//! 普通扫描、快照和图标缓存都是阻塞文件 I/O，调用方应在后台线程或
//! `spawn_blocking` 中调用；`launch`/`reveal` 只发起结构化进程创建，不拼接 Shell。

#![deny(unsafe_op_in_unsafe_fn)]

mod config;
mod desktop_entry;
mod discovery;
mod error;
mod icon;
mod index;
mod launch;
mod macos;
mod model;
mod shortcut;
mod snapshot;
mod watch;
mod windows_settings;

#[cfg(windows)]
mod windows;

pub use config::IndexConfig;
pub use error::{IndexError, IndexErrorKind};
pub use icon::{AppIcon, IconMediaType};
pub use index::{AppIndex, OpenReport, RefreshReport};
pub use launch::LaunchOutcome;
pub use model::{
    AppEntry, AppId, ApplicationSource, IndexPlatform, SNAPSHOT_FILE_NAME, snapshot_file_path,
};
pub use watch::{IndexWatcher, WatchConfig, WatchEvent};

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::path::{Path, PathBuf};

    use runba_infrastructure::{IsolatedWorkspace, StorageEnvironment, StoragePaths};

    /// 隔离测试环境：复用 P06 的临时目录与 StoragePaths 规则，Drop 时清理，
    /// 不读取或写入真实用户配置、桌面或索引目录。
    pub(crate) struct TestEnv {
        workspace: IsolatedWorkspace,
        paths: StoragePaths,
    }

    impl TestEnv {
        pub(crate) fn new(label: &str) -> Self {
            let workspace = IsolatedWorkspace::create(label).expect("创建隔离工作目录");
            let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
                .expect("构造隔离存储路径");
            Self { workspace, paths }
        }

        pub(crate) fn paths(&self) -> StoragePaths {
            self.paths.clone()
        }

        pub(crate) fn root(&self) -> &Path {
            self.workspace.root()
        }
    }

    impl Drop for TestEnv {
        /// 测试结束自动删除隔离目录，避免在系统临时目录堆积应用索引样本。
        fn drop(&mut self) {
            let _ = self.workspace.cleanup();
        }
    }

    pub(crate) struct LnkSpec<'a> {
        pub target: &'a str,
        pub args: Option<&'a str>,
        pub working_dir: Option<&'a str>,
        pub icon_location: Option<&'a str>,
        pub icon_index: i32,
    }

    /// 构造最小合法 MS-SHLLINK 二进制用于隔离测试：包含 LinkInfo Unicode 目标、
    /// 可选参数/工作目录/图标位置，等价于 Windows 生成的普通快捷方式关键字段。
    pub(crate) fn build_lnk(spec: &LnkSpec<'_>) -> Vec<u8> {
        let mut flags = 0x0000_0002u32 | 0x0000_0080u32;
        if spec.args.is_some() {
            flags |= 0x0000_0020;
        }
        if spec.working_dir.is_some() {
            flags |= 0x0000_0010;
        }
        if spec.icon_location.is_some() {
            flags |= 0x0000_0040;
        }
        let mut header = vec![0u8; 0x4C];
        header[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        header[4..20].copy_from_slice(&[
            0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x46,
        ]);
        header[20..24].copy_from_slice(&flags.to_le_bytes());
        header[56..60].copy_from_slice(&spec.icon_index.to_le_bytes());

        let mut info = vec![0u8; 0x24];
        let mut data = Vec::new();
        let target_utf16: Vec<u16> = spec.target.encode_utf16().collect();
        let base_offset = 0x24u32;
        for unit in &target_utf16 {
            data.extend_from_slice(&unit.to_le_bytes());
        }
        data.extend_from_slice(&0u16.to_le_bytes());
        let suffix_offset = base_offset + data.len() as u32;
        data.extend_from_slice(&0u16.to_le_bytes());
        let info_size = (0x24 + data.len()) as u32;
        info[0..4].copy_from_slice(&info_size.to_le_bytes());
        info[4..8].copy_from_slice(&0x24u32.to_le_bytes());
        info[8..12].copy_from_slice(&1u32.to_le_bytes());
        info[16..20].copy_from_slice(&base_offset.to_le_bytes());
        info[24..28].copy_from_slice(&suffix_offset.to_le_bytes());
        info[28..32].copy_from_slice(&base_offset.to_le_bytes());
        info[32..36].copy_from_slice(&suffix_offset.to_le_bytes());
        info.extend_from_slice(&data);

        let mut strings = Vec::new();
        let mut push_string = |value: &str| {
            let units: Vec<u16> = value.encode_utf16().collect();
            strings.extend_from_slice(&(units.len() as u16).to_le_bytes());
            for unit in units {
                strings.extend_from_slice(&unit.to_le_bytes());
            }
        };
        if let Some(value) = spec.working_dir {
            push_string(value);
        }
        if let Some(value) = spec.args {
            push_string(value);
        }
        if let Some(value) = spec.icon_location {
            push_string(value);
        }
        let mut bytes = header;
        bytes.extend_from_slice(&info);
        bytes.extend_from_slice(&strings);
        bytes
    }

    /// 生成当前平台会被计划识别的临时应用入口，返回入口文件路径；只写隔离
    /// 临时目录，不自动运行目标程序，便于跨平台验证发现与增量刷新。
    #[allow(dead_code)]
    pub(crate) fn write_native_entry(
        directory: &Path,
        file_stem: &str,
        target: &Path,
        args: &[&str],
    ) -> PathBuf {
        #[cfg(windows)]
        {
            let joined = args
                .iter()
                .map(|arg| {
                    if arg.chars().any(char::is_whitespace) {
                        format!("\"{arg}\"")
                    } else {
                        (*arg).to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let bytes = build_lnk(&LnkSpec {
                target: &target.to_string_lossy(),
                args: if joined.is_empty() {
                    None
                } else {
                    Some(&joined)
                },
                working_dir: None,
                icon_location: None,
                icon_index: 0,
            });
            let path = directory.join(format!("{file_stem}.lnk"));
            fs::write(&path, bytes).expect("写入测试快捷方式");
            path
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(target, fs::Permissions::from_mode(0o755));
            let mut exec = format!("\"{}\"", target.to_string_lossy());
            for arg in args {
                exec.push_str(&format!(" \"{}\"", arg));
            }
            let content = format!(
                "[Desktop Entry]\nType=Application\nName={file_stem}\nExec={exec}\nIcon=test\n"
            );
            let path = directory.join(format!("{file_stem}.desktop"));
            fs::write(&path, content).expect("写入测试桌面条目");
            path
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::PermissionsExt;
            let bundle = directory.join(format!("{file_stem}.app"));
            let macos = bundle.join("Contents").join("MacOS");
            fs::create_dir_all(&macos).expect("创建测试应用包");
            let executable = macos.join(file_stem);
            fs::write(&executable, b"#!/bin/sh\nexit 0\n").expect("写入测试可执行文件");
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))
                .expect("设置测试可执行权限");
            let plist = format!(
                "<?xml version=\"1.0\"?>\n<dict><key>CFBundleExecutable</key><string>{file_stem}</string><key>CFBundleName</key><string>{file_stem}</string></dict>"
            );
            fs::write(bundle.join("Contents").join("Info.plist"), plist)
                .expect("写入测试 Info.plist");
            let _ = target;
            let _ = args;
            bundle
        }
    }

    #[allow(dead_code)]
    pub(crate) fn touch_modified(path: &Path) {
        let _ = fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .map(|time| {
                let later = time + std::time::Duration::from_secs(5);
                let file = fs::File::options().write(true).open(path).ok();
                if let Some(file) = file {
                    let _ = file.set_modified(later);
                }
            });
    }
}
