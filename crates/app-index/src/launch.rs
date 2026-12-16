// @author kongweiguang

use std::process::{Child, Command, Stdio};

use runba_contracts::AppId;

use crate::error::{IndexError, IndexErrorKind};
use crate::model::{AppEntry, LaunchTarget, is_valid_argument, validate_launch_arguments};
use crate::windows_settings::WindowsSettingsPage;

/// 启动或定位请求已成功交给操作系统后的回执。返回 PID 只用于诊断和测试，
/// 不等待应用退出；宿主不把“进程创建成功”当应用业务已完成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOutcome {
    app_id: AppId,
    pid: u32,
}

impl LaunchOutcome {
    pub fn app_id(&self) -> &AppId {
        &self.app_id
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }
}

/// 组装结构化启动命令并等待系统创建进程：程序路径、参数、工作目录与环境
/// 变量分别传入，绝不经过 Shell 拼接；标准输入输出指向空设备，避免占用宿主
/// 终端。返回 `Child` 供公开入口挂回收线程、测试等待隔离进程结束。
pub(crate) fn spawn_child(entry: &AppEntry, extra_args: &[String]) -> Result<Child, IndexError> {
    if !extra_args
        .iter()
        .all(|argument| is_valid_argument(argument))
    {
        return Err(IndexError::invalid_input(
            "launch-app",
            "附加启动参数必须是非空、无控制字符且不超过 512 字符的文本",
        ));
    }
    // 系统设置页只允许封闭白名单页面与固定 explorer 激活方式；额外参数
    // 一律在创建子进程前拒绝，避免借 explorer.exe 注入任意协议或命令行。
    if matches!(entry.launch, LaunchTarget::WindowsSettings { .. })
        && (!extra_args.is_empty() || !entry.arguments.is_empty())
    {
        return Err(IndexError::invalid_input(
            "launch-app",
            "系统设置入口不接受附加启动参数",
        ));
    }
    let mut arguments = entry.arguments.clone();
    arguments.extend_from_slice(extra_args);
    if !validate_launch_arguments(&arguments) {
        return Err(IndexError::invalid_input(
            "launch-app",
            "启动参数合并后超过 16 项或包含非法文本",
        ));
    }
    let mut command = match &entry.launch {
        LaunchTarget::Program { path, env } => {
            if !path.is_file() {
                return Err(IndexError::new(
                    IndexErrorKind::TargetUnavailable,
                    "launch-app",
                    "目标程序已不存在，请重新扫描应用索引",
                ));
            }
            let mut command = Command::new(path);
            command.args(&arguments);
            if let Some(directory) = &entry.working_dir
                && directory.is_dir()
            {
                command.current_dir(directory);
            }
            for (key, value) in env {
                command.env(key, value);
            }
            command
        }
        LaunchTarget::MacBundle { path } => {
            if !path.is_dir() {
                return Err(IndexError::new(
                    IndexErrorKind::TargetUnavailable,
                    "launch-app",
                    "应用包已不存在，请重新扫描应用索引",
                ));
            }
            let mut command = Command::new("open");
            command.arg("-na").arg(path);
            if !arguments.is_empty() {
                command.arg("--args").args(&arguments);
            }
            command
        }
        LaunchTarget::WindowsStore { app_user_model_id } => {
            let mut command = Command::new("explorer.exe");
            command.arg(format!("shell:AppsFolder\\{app_user_model_id}"));
            command
        }
        LaunchTarget::WindowsSettings { page } => {
            #[cfg(windows)]
            {
                // 沿用 WindowsStore 的 explorer.exe 激活方式，参数只能是枚举
                // 固定的 ms-settings 页面 URI，不接受外部拼接或附加参数。
                let (program, uri) = windows_settings_launch_target(*page);
                let mut command = Command::new(program);
                command.arg(uri);
                command
            }
            #[cfg(not(windows))]
            {
                let _ = page;
                return Err(IndexError::new(
                    IndexErrorKind::TargetUnavailable,
                    "launch-app",
                    "系统设置入口仅在 Windows 可用",
                ));
            }
        }
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map_err(|error| spawn_error("launch-app", &error))
}

fn spawn_error(operation: &'static str, error: &std::io::Error) -> IndexError {
    if error.kind() == std::io::ErrorKind::NotFound {
        IndexError::new(
            IndexErrorKind::TargetUnavailable,
            operation,
            "目标程序不可用，请重新扫描应用索引后再试",
        )
    } else if error.kind() == std::io::ErrorKind::PermissionDenied {
        IndexError::new(
            IndexErrorKind::PermissionDenied,
            operation,
            "没有权限启动目标程序，请检查系统权限或改用其他入口",
        )
    } else {
        IndexError::new(
            IndexErrorKind::LaunchFailed,
            operation,
            "无法启动目标程序，请确认应用仍可用后重新扫描",
        )
    }
}

/// 系统设置页的最终激活目标：统一返回 `explorer.exe` 与枚举内固定 URI，
/// 测试直接核对这对参数即可验证最终目标而不启动真实系统设置界面。
pub(crate) fn windows_settings_launch_target(
    page: WindowsSettingsPage,
) -> (&'static str, &'static str) {
    ("explorer.exe", page.uri())
}

/// 把已创建子进程交给后台回收线程，避免 Unix 上应用退出后留下僵尸进程；
/// 回收线程创建失败时直接丢弃句柄，不影响前台启动回执。
fn detach_and_reap(mut child: Child) -> u32 {
    let pid = child.id();
    let spawned = std::thread::Builder::new()
        .name("runba-launch-reap".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
    drop(spawned);
    pid
}

/// 启动已知应用并追加宿主提供的结构化参数；子进程在后台回收，立即返回
/// 已创建进程的 PID，不阻塞 UI 线程也不等待应用加载完成。
pub(crate) fn launch_entry(
    entry: &AppEntry,
    extra_args: &[String],
) -> Result<LaunchOutcome, IndexError> {
    let child = spawn_child(entry, extra_args)?;
    let pid = detach_and_reap(child);
    Ok(LaunchOutcome {
        app_id: entry.id.clone(),
        pid,
    })
}

/// 在系统文件管理器中定位应用：只接受索引记录内的本地目标，Store 应用没有
/// 本地路径时返回明确的“不可定位”错误，不暴露路径给插件协议。
pub(crate) fn reveal_entry(entry: &AppEntry) -> Result<LaunchOutcome, IndexError> {
    let path = match &entry.launch {
        LaunchTarget::Program { path, .. } | LaunchTarget::MacBundle { path } => {
            if !path.exists() {
                return Err(IndexError::new(
                    IndexErrorKind::TargetUnavailable,
                    "reveal-app",
                    "目标应用位置已不存在，请重新扫描应用索引",
                ));
            }
            path
        }
        LaunchTarget::WindowsStore { .. } | LaunchTarget::WindowsSettings { .. } => {
            return Err(IndexError::new(
                IndexErrorKind::RevealUnsupported,
                "reveal-app",
                "该来源的应用没有可定位的本地路径，可直接打开或使用系统应用列表",
            ));
        }
    };
    let mut command = {
        #[cfg(windows)]
        {
            let mut command = Command::new("explorer.exe");
            command.arg(format!("/select,{}", path.to_string_lossy()));
            command
        }
        #[cfg(target_os = "macos")]
        {
            let mut command = Command::new("open");
            command.arg("-R").arg(path);
            command
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let directory = path.parent().unwrap_or(path);
            let mut command = Command::new("xdg-open");
            command.arg(directory);
            command
        }
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command
        .spawn()
        .map_err(|error| spawn_error("reveal-app", &error))?;
    let pid = detach_and_reap(child);
    Ok(LaunchOutcome {
        app_id: entry.id.clone(),
        pid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ApplicationSource, Candidate, IndexPlatform};
    use crate::test_support::TestEnv;
    use std::collections::BTreeMap;

    fn program_entry(target: &std::path::Path, platform: IndexPlatform) -> AppEntry {
        Candidate {
            title: "Launch Probe".to_owned(),
            source: ApplicationSource::UserDirectory,
            launch: LaunchTarget::Program {
                path: target.to_path_buf(),
                env: BTreeMap::new(),
            },
            arguments: Vec::new(),
            working_dir: None,
            icon: None,
        }
        .into_entry(platform)
        .expect("构造启动测试条目")
    }

    /// 结构化参数通过真实进程创建传入：只启动隔离测试进程自身并等待退出，
    /// 验证不经过 Shell 拼接、退出码正确；不运行任何用户应用。
    #[test]
    fn spawn_child_passes_structured_args_to_isolated_test_process() {
        let current_exe = std::env::current_exe().expect("获取测试进程路径");
        let platform = IndexPlatform::current();
        let entry = program_entry(&current_exe, platform);
        let mut child = spawn_child(&entry, &["--list".to_owned()]).expect("创建隔离测试进程");
        let status = child.wait().expect("等待测试进程退出");
        assert!(status.success(), "隔离测试进程应成功列出用例后退出");
        let mut child = spawn_child(&entry, &["--exact".to_owned(), "no such test".to_owned()])
            .expect("创建带空格参数进程");
        let status = child.wait().expect("等待退出");
        assert!(status.code().is_some());
    }

    /// 非法附加参数、参数超限与目标缺失都在创建进程前返回类型化错误，
    /// 不把路径或参数内容写入错误。
    #[test]
    fn launch_validation_and_missing_target_do_not_spawn() {
        let env = TestEnv::new("p07-launch-unit");
        let target = env.root().join("tool.exe");
        std::fs::write(&target, b"placeholder").expect("写目标占位");
        let platform = IndexPlatform::current();
        let entry = program_entry(&target, platform);
        assert_eq!(
            spawn_child(&entry, &["bad\targ".to_owned()])
                .expect_err("控制字符参数应拒绝")
                .kind(),
            IndexErrorKind::InvalidInput
        );
        assert_eq!(
            spawn_child(&entry, &vec!["a".to_owned(); 17])
                .expect_err("参数超过上限应拒绝")
                .kind(),
            IndexErrorKind::InvalidInput
        );
        std::fs::remove_file(&target).expect("移除目标");
        let error = spawn_child(&entry, &[]).expect_err("缺失目标应返回不可用");
        assert_eq!(error.kind(), IndexErrorKind::TargetUnavailable);
        assert!(!error.to_string().contains("tool.exe"));
    }

    /// 系统设置页最终目标只由封闭白名单枚举决定，统一为 explorer.exe + 固定
    /// ms-settings URI；条目不带参数、不接受附加参数、不可定位，且有纯函数
    /// 目标校验，不需要启动真实系统设置界面。
    #[test]
    fn settings_pages_have_closed_final_target_and_reject_extra_arguments() {
        for &page in WindowsSettingsPage::ALL {
            let (program, uri) = windows_settings_launch_target(page);
            assert_eq!(program, "explorer.exe");
            assert_eq!(uri, page.uri());
            assert!(uri.starts_with("ms-settings:"));
            let entry = Candidate {
                title: page.title().to_owned(),
                source: ApplicationSource::StartMenu,
                launch: LaunchTarget::WindowsSettings { page },
                arguments: Vec::new(),
                working_dir: None,
                icon: None,
            }
            .into_entry(IndexPlatform::Windows)
            .expect("系统设置白名单条目应可构造");
            assert!(entry.launch_action().arguments.is_none());
            assert_eq!(entry.target_path(), None);
            assert_eq!(
                reveal_entry(&entry).expect_err("设置页不可定位").kind(),
                IndexErrorKind::RevealUnsupported
            );
            let error = spawn_child(&entry, &["--evil=1".to_owned()])
                .expect_err("附加参数必须在启动前拒绝");
            assert_eq!(error.kind(), IndexErrorKind::InvalidInput);
            assert!(!error.to_string().contains("ms-settings"));
            let extra_entry = {
                let mut entry = entry;
                entry.arguments = vec!["--evil=1".to_owned()];
                entry
            };
            assert_eq!(
                spawn_child(&extra_entry, &[])
                    .expect_err("条目自带参数也必须拒绝")
                    .kind(),
                IndexErrorKind::InvalidInput
            );
        }
    }

    /// Store 应用没有本地可定位路径，定位操作明确返回不支持而不是
    /// 启动 explorer 或伪造文件路径。
    #[test]
    fn reveal_store_app_returns_unsupported_without_spawning() {
        let entry = Candidate {
            title: "Store App".to_owned(),
            source: ApplicationSource::Store,
            launch: LaunchTarget::WindowsStore {
                app_user_model_id: "Contoso.Package_123!App".to_owned(),
            },
            arguments: Vec::new(),
            working_dir: None,
            icon: None,
        }
        .into_entry(IndexPlatform::Windows)
        .expect("构造 Store 条目");
        assert_eq!(entry.target_path(), None);
        let error = reveal_entry(&entry).expect_err("Store 应用不支持定位");
        assert_eq!(error.kind(), IndexErrorKind::RevealUnsupported);
        assert!(!error.to_string().contains("Contoso"));
    }
}
