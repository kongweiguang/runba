// @author kongweiguang

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use runba_application::{HostError, HostPhase};
use runba_platform::{DEFAULT_LOGICAL_HEIGHT, DEFAULT_LOGICAL_WIDTH};
use runba_platform::{DEFAULT_PROFILE, DEFAULT_SHORTCUT, SessionConfig};
#[cfg(windows)]
use runba_platform::{RequestError, SessionRequest};
use runba_ui::present_error;

use crate::run_smoke;

const USAGE: &str = "用法：
  runba [start] [--profile <名称>] [--shortcut <快捷键>] [--hidden]
        [--isolated-root <绝对路径>]
                      启动平台会话（单实例、托盘、全局热键与 IPC；
                      隔离根仅用于测试/验收，使用临时目录与自定义应用来源）
  runba toggle [--profile <名称>]
                      切换已运行实例的显示/隐藏
  runba quit [--profile <名称>]
                      请求已运行实例退出并等待回收完成
  runba status [--profile <名称>]
                      输出运行实例状态 JSON（Windows）
  runba rebind <快捷键> [--profile <名称>]
                      为运行实例更换全局快捷键（Windows）
  runba --version     输出版本号
  runba --smoke       运行无窗口隔离冒烟并输出 JSON 报告
  runba --help        显示本帮助";

/// 解析后的 CLI 命令；把参数校验和平台调用分开，未知参数统一返回用法错误码 2。
#[derive(Debug, PartialEq, Eq)]
enum CliCommand {
    Version,
    Help,
    Smoke,
    Start {
        profile: String,
        shortcut: String,
        hidden: bool,
        isolated_root: Option<String>,
    },
    Toggle {
        profile: String,
    },
    Quit {
        profile: String,
    },
    Status {
        profile: String,
    },
    Rebind {
        profile: String,
        shortcut: String,
    },
}

/// 把错误按“原因、实际状态、恢复操作”输出到 stderr，避免只暴露内部错误码。
fn report_error(error: &HostError, phase: HostPhase) {
    let presentation = present_error(error, phase);
    eprintln!("runba 错误：");
    eprintln!("原因：{}", presentation.reason);
    eprintln!("实际状态：{}", presentation.state);
    eprintln!("恢复操作：{}", presentation.recovery);
}

/// 把平台/CLI 原因转换为统一错误呈现，复用原因/状态/恢复三段输出而不新造格式。
fn report_message_error(component: &'static str, message: impl Into<String>) {
    let error = HostError::port(component, message.into());
    report_error(&error, HostPhase::Stopped);
}

/// 解析 `--name value` 或 `--name=value` 形式的选项值。
///
/// 缺少值属于参数用法错误而非平台失败，因此返回 Err 由 CLI 统一打印用法并退出 2；
/// 多次指定同一选项直接拒绝，避免后值静默覆盖前值导致 profile 混淆。
fn take_option_value(
    args: &[String],
    index: &mut usize,
    name: &str,
    inline: Option<&str>,
) -> Result<String, String> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(format!("参数 {name} 不能为空"));
        }
        return Ok(value.to_owned());
    }
    let Some(value) = args.get(*index + 1) else {
        return Err(format!("参数 {name} 缺少值"));
    };
    if value.starts_with("--") {
        return Err(format!("参数 {name} 缺少值"));
    }
    *index += 1;
    Ok(value.clone())
}

/// 解析选项列表和可选位置参数；只接受命令允许的开关，未知参数一律返回用法错误。
fn parse_options(
    args: &[String],
    start_index: usize,
    allow_shortcut: bool,
    allow_hidden: bool,
    allow_isolated: bool,
) -> Result<(String, Option<String>, bool, Option<String>), String> {
    let mut profile: Option<String> = None;
    let mut shortcut: Option<String> = None;
    let mut hidden = false;
    let mut isolated_root: Option<String> = None;
    let mut index = start_index;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        match name {
            "--profile" => {
                if profile.is_some() {
                    return Err("参数 --profile 重复指定".to_owned());
                }
                profile = Some(take_option_value(args, &mut index, "--profile", inline)?);
            }
            "--shortcut" if allow_shortcut => {
                if shortcut.is_some() {
                    return Err("参数 --shortcut 重复指定".to_owned());
                }
                shortcut = Some(take_option_value(args, &mut index, "--shortcut", inline)?);
            }
            "--hidden" if allow_hidden => {
                if inline.is_some() {
                    return Err("参数 --hidden 不接受值".to_owned());
                }
                hidden = true;
            }
            "--isolated-root" if allow_isolated => {
                if isolated_root.is_some() {
                    return Err("参数 --isolated-root 重复指定".to_owned());
                }
                let value = take_option_value(args, &mut index, "--isolated-root", inline)?;
                if !PathBuf::from(&value).is_absolute() {
                    return Err("参数 --isolated-root 必须是绝对路径".to_owned());
                }
                isolated_root = Some(value);
            }
            _ => return Err(format!("未知参数：{arg}")),
        }
        index += 1;
    }
    Ok((
        profile.unwrap_or_else(|| DEFAULT_PROFILE.to_owned()),
        shortcut,
        hidden,
        isolated_root,
    ))
}

/// 解析完整命令行；无参数默认启动会话，保留 P04 的版本/冒烟/帮助单参数行为。
fn parse_args(args: &[String]) -> Result<CliCommand, String> {
    if args.is_empty() {
        return Ok(CliCommand::Start {
            profile: DEFAULT_PROFILE.to_owned(),
            shortcut: DEFAULT_SHORTCUT.to_owned(),
            hidden: false,
            isolated_root: None,
        });
    }
    if args.len() == 1 {
        match args[0].as_str() {
            "--version" | "-V" => return Ok(CliCommand::Version),
            "--smoke" => return Ok(CliCommand::Smoke),
            "--help" | "-h" => return Ok(CliCommand::Help),
            _ => {}
        }
    }
    match args[0].as_str() {
        "start" => {
            let (profile, shortcut, hidden, isolated_root) =
                parse_options(args, 1, true, true, true)?;
            Ok(CliCommand::Start {
                profile,
                shortcut: shortcut.unwrap_or_else(|| DEFAULT_SHORTCUT.to_owned()),
                hidden,
                isolated_root,
            })
        }
        "toggle" => {
            let (profile, _, _, _) = parse_options(args, 1, false, false, false)?;
            Ok(CliCommand::Toggle { profile })
        }
        "quit" => {
            let (profile, _, _, _) = parse_options(args, 1, false, false, false)?;
            Ok(CliCommand::Quit { profile })
        }
        "status" => {
            let (profile, _, _, _) = parse_options(args, 1, false, false, false)?;
            Ok(CliCommand::Status { profile })
        }
        "rebind" => {
            if args.len() < 2 {
                return Err("rebind 需要提供快捷键，例如 `runba rebind Ctrl+Alt+Space`".to_owned());
            }
            let shortcut = args[1].clone();
            let (profile, _, _, _) = parse_options(args, 2, false, false, false)?;
            Ok(CliCommand::Rebind { profile, shortcut })
        }
        first if first.starts_with("--") => {
            // 省略 start 直接跟选项时按启动处理，保持 `runba --profile dev` 可用。
            let (profile, shortcut, hidden, isolated_root) =
                parse_options(args, 0, true, true, true)?;
            Ok(CliCommand::Start {
                profile,
                shortcut: shortcut.unwrap_or_else(|| DEFAULT_SHORTCUT.to_owned()),
                hidden,
                isolated_root,
            })
        }
        _ => Err("参数无法识别或过多".to_owned()),
    }
}

/// 启动平台会话的配置构造；产品版本来自桌面二进制而不是平台 crate，避免状态显示错版本。
fn build_session_config(profile: String, shortcut: String, hidden: bool) -> SessionConfig {
    SessionConfig {
        profile,
        shortcut,
        show_on_start: !hidden,
        logical_width: DEFAULT_LOGICAL_WIDTH,
        logical_height: DEFAULT_LOGICAL_HEIGHT,
        product_version: env!("CARGO_PKG_VERSION").to_owned(),
    }
}

/// 启动真实桌面会话：Windows 与 Unix 都在 GPUI 主线程接入真实索引/搜索/存储
/// 与 P05 平台会话；Unix 通过 P05 `SessionUi` 逐步驱动同一会话状态机。
///
/// 先校验 profile/快捷键再检查已有实例，避免第二个进程重复初始化数据库与
/// GUI；同一 profile 已运行时只转发显示请求并成功退出。隔离根只在显式参数下
/// 使用 Test 存储与自定义应用目录，生产默认绝不读取或写入测试数据。
fn run_start(
    profile: String,
    shortcut: String,
    hidden: bool,
    isolated_root: Option<String>,
) -> ExitCode {
    let config = build_session_config(profile, shortcut, hidden);
    if let Err(error) = config.validate() {
        report_message_error("cli", error);
        return ExitCode::FAILURE;
    }

    #[cfg(windows)]
    {
        run_start_windows(config, hidden, isolated_root)
    }

    #[cfg(unix)]
    {
        run_start_unix(config, hidden, isolated_root)
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = (config, hidden, isolated_root);
        report_message_error("platform", "当前目标平台尚未实现桌面启动器");
        ExitCode::FAILURE
    }
}

/// 解析生产/隔离存储与索引配置，生成跨平台一致的 GPUI 启动选项。
///
/// 隔离根只接受绝对路径并创建 `<root>/apps`，使用 Test 存储与 500ms 刷新周期；
/// 生产使用正式平台目录与默认索引来源，不读写任何测试数据。
fn build_launcher_options(
    config: SessionConfig,
    hidden: bool,
    isolated_root: Option<String>,
) -> Result<crate::launcher::LauncherStartOptions, String> {
    use std::sync::Arc;

    use runba_app_index::IndexConfig;
    use runba_infrastructure::{StorageEnvironment, StoragePaths};
    use runba_launcher_view::ThemeKind;

    use crate::launcher::{LauncherStartOptions, LivePlugins};

    let environment = if isolated_root.is_some() {
        StorageEnvironment::Test
    } else {
        StorageEnvironment::Production
    };
    let (storage_paths, index_config, refresh_interval) = match isolated_root.as_deref() {
        Some(root) => {
            let root_path = PathBuf::from(root);
            if !root_path.is_absolute() {
                return Err("隔离根目录必须是绝对路径".to_owned());
            }
            let paths = StoragePaths::under_root(StorageEnvironment::Test, &root_path).map_err(
                |error| {
                    format!(
                        "无法解析隔离存储目录：{}；{}",
                        error.message(),
                        error.recovery().instruction()
                    )
                },
            )?;
            let apps = root_path.join("apps");
            std::fs::create_dir_all(&apps)
                .map_err(|error| format!("无法创建隔离应用目录：{error}"))?;
            (
                paths,
                IndexConfig::only_directories([apps]),
                Duration::from_millis(500),
            )
        }
        None => {
            let paths =
                StoragePaths::for_environment(StorageEnvironment::Production).map_err(|error| {
                    format!(
                        "无法解析正式存储目录：{}；{}",
                        error.message(),
                        error.recovery().instruction()
                    )
                })?;
            (paths, IndexConfig::default(), Duration::from_secs(15))
        }
    };
    Ok(LauncherStartOptions {
        session: config,
        show_when_ready: !hidden,
        storage_paths,
        index_config,
        refresh_interval,
        theme: ThemeKind::Dark,
        integration: Arc::new(LivePlugins::for_environment(environment)),
    })
}

/// Windows 真实启动路径：转发已有实例、解析隔离/正式路径并驱动 GPUI 会话。
#[cfg(windows)]
fn run_start_windows(
    config: SessionConfig,
    hidden: bool,
    isolated_root: Option<String>,
) -> ExitCode {
    use crate::launcher::run_gui_session;

    match runba_platform::windows::request(&config.profile, SessionRequest::Show) {
        Ok(status) => {
            println!(
                "Runba 已在运行（profile={}，pid={}），已转发显示请求。",
                status.profile, status.pid
            );
            return ExitCode::SUCCESS;
        }
        Err(RequestError::NotRunning) => {}
        Err(error) => {
            report_message_error("platform", format!("检查已有 Runba 实例失败：{error}"));
            return ExitCode::FAILURE;
        }
    }
    let options = match build_launcher_options(config.clone(), hidden, isolated_root) {
        Ok(options) => options,
        Err(error) => {
            report_message_error("storage", error);
            return ExitCode::FAILURE;
        }
    };
    let profile = config.profile.clone();
    match run_gui_session(options) {
        Ok(outcome) => {
            println!(
                "Runba {} 会话已有序退出（profile={}，pid={}，热键={}，托盘={}，清理={}）。",
                outcome.status.version,
                outcome.status.profile,
                outcome.status.pid,
                outcome.cleanup.hotkey_unregistered,
                outcome.cleanup.tray_removed,
                outcome.cleanup.ui_closed
                    && outcome.cleanup.host_window_destroyed
                    && outcome.cleanup.ipc_stopped
                    && outcome.cleanup.mutex_released
            );
            if let Some(error) = outcome.host_error {
                report_message_error("desktop", format!("核心宿主退出清理失败：{error}"));
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            // 获取单实例锁时可能刚好与另一进程竞争；再尝试转发一次显示请求。
            if error.contains("已有运行中的 Runba 实例")
                && let Ok(status) = runba_platform::windows::request(&profile, SessionRequest::Show)
            {
                println!(
                    "Runba 已在运行（profile={}，pid={}），已转发显示请求。",
                    status.profile, status.pid
                );
                return ExitCode::SUCCESS;
            }
            report_message_error("platform", error);
            ExitCode::FAILURE
        }
    }
}

/// Unix 真实启动路径：在 GPUI 主线程创建并逐步驱动 P05 `SessionUi` 会话。
///
/// 第二个同 profile 实例由平台会话锁检测并转发 show，CLI 识别转发结果后正常退出；
/// 不伪造 PID/清理字段，退出失败保留具体平台或宿主错误。
#[cfg(unix)]
fn run_start_unix(config: SessionConfig, hidden: bool, isolated_root: Option<String>) -> ExitCode {
    use crate::launcher::run_gui_session;

    let options = match build_launcher_options(config, hidden, isolated_root) {
        Ok(options) => options,
        Err(error) => {
            report_message_error("storage", error);
            return ExitCode::FAILURE;
        }
    };
    match run_gui_session(options) {
        Ok(outcome) => {
            println!(
                "Runba {} 会话已有序退出（profile={}，pid={}，平台={}，清理={}）。",
                outcome.status.version,
                outcome.status.profile,
                outcome.status.pid,
                std::env::consts::OS,
                outcome.cleanup.ui_closed
                    && outcome.cleanup.ipc_stopped
                    && outcome.cleanup.hotkey_unregistered
                    && outcome.cleanup.tray_removed
            );
            if let Some(error) = outcome.host_error {
                report_message_error("desktop", format!("会话退出清理失败：{error}"));
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if error.contains("已转发显示请求") {
                println!("Runba 已在运行，已转发显示请求。");
                return ExitCode::SUCCESS;
            }
            report_message_error("platform", error);
            ExitCode::FAILURE
        }
    }
}

/// 输出成功获取的状态 JSON，便于脚本和验收直接解析同一结构。
#[cfg(windows)]
fn print_status(status: &runba_platform::SessionStatus) -> ExitCode {
    match serde_json::to_string_pretty(status) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            report_message_error("cli", format!("状态序列化失败：{error}"));
            ExitCode::FAILURE
        }
    }
}

/// 执行 IPC 客户端命令；Windows 返回结构化状态，Unix 只转发 toggle/quit。
fn run_client_command(command: CliCommand) -> ExitCode {
    match command {
        CliCommand::Toggle { profile } => {
            #[cfg(windows)]
            {
                match runba_platform::windows::request(&profile, SessionRequest::Toggle) {
                    Ok(status) => print_status(&status),
                    Err(error) => report_client_error(error, &profile),
                }
            }
            #[cfg(not(windows))]
            {
                match runba_platform::run_session("toggle", &profile, DEFAULT_SHORTCUT) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        report_message_error("platform", error);
                        ExitCode::FAILURE
                    }
                }
            }
        }
        CliCommand::Quit { profile } => {
            #[cfg(windows)]
            {
                match runba_platform::windows::quit_instance(&profile) {
                    Ok(Some(_)) => {
                        println!("Runba 已退出（profile={profile}）。");
                        ExitCode::SUCCESS
                    }
                    Ok(None) => {
                        println!("Runba 未运行（profile={profile}）。");
                        ExitCode::SUCCESS
                    }
                    Err(error) => report_client_error(error, &profile),
                }
            }
            #[cfg(not(windows))]
            {
                match runba_platform::run_session("quit", &profile, DEFAULT_SHORTCUT) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        report_message_error("platform", error);
                        ExitCode::FAILURE
                    }
                }
            }
        }
        CliCommand::Status { profile } => {
            #[cfg(windows)]
            {
                match runba_platform::windows::request(&profile, SessionRequest::Status) {
                    Ok(status) => print_status(&status),
                    Err(error) => report_client_error(error, &profile),
                }
            }
            #[cfg(not(windows))]
            {
                let _ = profile;
                eprintln!("当前平台暂不支持 status（Unix 平台实现待后续阶段）");
                ExitCode::from(2)
            }
        }
        CliCommand::Rebind { profile, shortcut } => {
            #[cfg(windows)]
            {
                match runba_platform::windows::request(&profile, SessionRequest::Rebind(shortcut)) {
                    Ok(status) => print_status(&status),
                    Err(error) => report_client_error(error, &profile),
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (profile, shortcut);
                eprintln!("当前平台暂不支持 rebind（Unix 平台实现待后续阶段）");
                ExitCode::from(2)
            }
        }
        _ => {
            report_message_error("cli", "内部命令分派错误");
            ExitCode::FAILURE
        }
    }
}

/// 统一 IPC 客户端错误输出；缺实例时给出明确可恢复操作“先运行 runba start”。
#[cfg(windows)]
fn report_client_error(error: RequestError, profile: &str) -> ExitCode {
    match error {
        RequestError::NotRunning => {
            eprintln!(
                "runba 错误：\n原因：没有找到运行中的 Runba 实例（profile={profile}）\n实际状态：会话未启动或已退出\n恢复操作：先运行 `runba start --profile {profile}`，或检查 profile 是否正确。"
            );
        }
        other => report_message_error("platform", other.to_string()),
    }
    ExitCode::FAILURE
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

/// 解析命令并执行；用法错误返回 2，平台或运行时失败返回 1。
pub fn run<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = String>,
{
    let args: Vec<String> = args.into_iter().collect();
    let command = match parse_args(&args) {
        Ok(command) => command,
        Err(message) => {
            if message.starts_with("未知参数") {
                eprintln!("{message}");
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            eprintln!("{message}");
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match command {
        CliCommand::Version => {
            println!("runba {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliCommand::Help => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        CliCommand::Smoke => run_smoke_command(),
        CliCommand::Start {
            profile,
            shortcut,
            hidden,
            isolated_root,
        } => run_start(profile, shortcut, hidden, isolated_root),
        other => run_client_command(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试参数构造辅助，统一将字面量转换为 String 列表。
    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    /// 保留单参数版本/冒烟/帮助行为，不把它们误判成启动选项。
    #[test]
    fn preserves_single_flag_commands() {
        assert_eq!(
            parse_args(&args(&["--version"])).unwrap(),
            CliCommand::Version
        );
        assert_eq!(parse_args(&args(&["-V"])).unwrap(), CliCommand::Version);
        assert_eq!(parse_args(&args(&["--smoke"])).unwrap(), CliCommand::Smoke);
        assert_eq!(parse_args(&args(&["--help"])).unwrap(), CliCommand::Help);
        assert_eq!(parse_args(&args(&["-h"])).unwrap(), CliCommand::Help);
    }

    /// 无参数和省略 start 的选项都启动平台会话，默认 profile/快捷键与界面设计一致。
    #[test]
    fn parses_default_and_start_options() {
        assert_eq!(
            parse_args(&args(&[])).unwrap(),
            CliCommand::Start {
                profile: DEFAULT_PROFILE.to_owned(),
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                hidden: false,
                isolated_root: None,
            }
        );
        let absolute_root = if cfg!(windows) {
            "C:\\runba-test-root"
        } else {
            "/tmp/runba-test-root"
        };
        assert_eq!(
            parse_args(&args(&[
                "start",
                "--profile",
                "dev",
                "--shortcut=Ctrl+Alt+Space",
                "--hidden",
                "--isolated-root",
                absolute_root,
            ]))
            .unwrap(),
            CliCommand::Start {
                profile: "dev".to_owned(),
                shortcut: "Ctrl+Alt+Space".to_owned(),
                hidden: true,
                isolated_root: Some(absolute_root.to_owned()),
            }
        );
        assert_eq!(
            parse_args(&args(&["--profile", "test"])).unwrap(),
            CliCommand::Start {
                profile: "test".to_owned(),
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                hidden: false,
                isolated_root: None,
            }
        );
        assert!(parse_args(&args(&["start", "--isolated-root", "relative/path"])).is_err());
    }

    /// 客户端命令只接受自身允许选项；重复、缺值和未知参数必须拒绝。
    #[test]
    fn parses_client_commands_and_rejects_bad_options() {
        assert_eq!(
            parse_args(&args(&["toggle", "--profile", "dev"])).unwrap(),
            CliCommand::Toggle {
                profile: "dev".to_owned()
            }
        );
        assert_eq!(
            parse_args(&args(&["quit"])).unwrap(),
            CliCommand::Quit {
                profile: DEFAULT_PROFILE.to_owned()
            }
        );
        assert_eq!(
            parse_args(&args(&["status", "--profile=dev"])).unwrap(),
            CliCommand::Status {
                profile: "dev".to_owned()
            }
        );
        assert_eq!(
            parse_args(&args(&["rebind", "Ctrl+Alt+Space", "--profile", "dev"])).unwrap(),
            CliCommand::Rebind {
                profile: "dev".to_owned(),
                shortcut: "Ctrl+Alt+Space".to_owned()
            }
        );
        for bad in [
            args(&["rebind"]),
            args(&["toggle", "--hidden"]),
            args(&["toggle", "--isolated-root", "C:\\tmp"]),
            args(&["toggle", "--profile"]),
            args(&["toggle", "--profile", "a", "--profile", "b"]),
            args(&["status", "extra"]),
            args(&["unknown"]),
            args(&["--version", "extra"]),
        ] {
            assert!(parse_args(&bad).is_err(), "应拒绝 {bad:?}");
        }
    }
}
