// @author kongweiguang

//! Runba 工程任务入口（xtask，纯 std）。
//!
//! 只负责串行转交标准工程命令，不依赖第三方库，也不在进程内保存 Cargo 锁。
//! 所有子命令的工作目录固定由编译期清单路径推导，避免从子目录调用时漂移。

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// xtask 支持的入口；后续阶段入口单列为未实现，防止调用方把占位行为误当成功。
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Help,
    Check,
    Smoke,
    P01SelfTest,
    Unimplemented {
        name: &'static str,
        phase: &'static str,
    },
}

/// 一条外部命令的完整描述；构造时固定参数和工作目录，执行阶段不再读取调用者当前目录。
#[derive(Debug, PartialEq, Eq)]
struct Step {
    display: String,
    program: String,
    args: Vec<String>,
    cwd: PathBuf,
}

impl Step {
    /// 把标准命令原样保存为独立参数，并生成只用于日志展示的命令文本。
    /// 参数不拼接成 shell 字符串，避免引号、空格或 Windows 批处理转义改变实际执行语义。
    fn new(cwd: &Path, program: &str, args: &[&str]) -> Self {
        let owned_args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
        let display = format_command(program, &owned_args);
        Self {
            display,
            program: program.to_string(),
            args: owned_args,
            cwd: cwd.to_path_buf(),
        }
    }
}

/// 步骤失败的可传播上下文；退出码透传给调用方，消息保留命令、目录和失败原因。
#[derive(Debug)]
struct StepFailure {
    exit_code: i32,
    message: String,
}

/// 推导工作区根目录，固定取编译期清单目录的上两级。
/// 不用 canonicalize 是为了避免 Windows 的 `\\?\` 前缀影响子进程，也避免运行时 I/O 失败改变工作目录。
fn workspace_root() -> PathBuf {
    workspace_root_from_manifest(Path::new(env!("CARGO_MANIFEST_DIR")))
}

/// 从 `crates/xtask` 清单目录向上两级求工作区根；抽成纯函数便于验证目录布局假设。
fn workspace_root_from_manifest(manifest_dir: &Path) -> PathBuf {
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest_dir.to_path_buf())
}

/// npm 在 Windows 上由批处理入口 `npm.cmd` 提供，Rust 的 Command 可直接启动它；
/// 不额外包一层 shell，保持参数直传并兼容 PATH 查找。其他平台仍使用 `npm`。
fn npm_program() -> &'static str {
    if cfg!(windows) { "npm.cmd" } else { "npm" }
}

/// 生成仅用于日志的命令展示文本；含空白或引号的参数用调试引号包住，避免日志误读。
fn format_command(program: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    for part in std::iter::once(program).chain(args.iter().map(String::as_str)) {
        if part.is_empty()
            || part
                .chars()
                .any(|c| c.is_whitespace() || c == '"' || c == '\'')
        {
            parts.push(format!("{part:?}"));
        } else {
            parts.push(part.to_string());
        }
    }
    parts.join(" ")
}

/// 写一行 stdout 并立即刷新：子进程继承同一终端，先刷新可保证步骤标题与子进程输出顺序不乱。
fn log_line(message: &str) {
    let mut stdout = std::io::stdout();
    let _ = writeln!(stdout, "{message}");
    let _ = stdout.flush();
}

/// 写一行 stderr 并刷新，让失败上下文在进程返回非零前后都不会滞留在缓冲区。
fn error_line(message: &str) {
    let mut stderr = std::io::stderr();
    let _ = writeln!(stderr, "{message}");
    let _ = stderr.flush();
}

/// 直接启动步骤程序并等待退出，不经过 shell，标准输出和标准错误原样继承。
/// 失败消息带上命令和工作目录便于定位；子命令非零退出码原样透传，无法启动或无退出码时返回 1。
fn run_step(step: &Step) -> Result<(), StepFailure> {
    let status = Command::new(&step.program)
        .args(&step.args)
        .current_dir(&step.cwd)
        .status();

    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => {
            let exit_code = status.code().filter(|&code| code != 0).unwrap_or(1);
            let detail = match status.code() {
                Some(code) => format!("退出码 {code}"),
                None => "异常终止且无退出码".to_string(),
            };
            Err(StepFailure {
                exit_code,
                message: format!(
                    "步骤 `{}` 失败（{detail}，工作目录 {}）",
                    step.display,
                    step.cwd.display()
                ),
            })
        }
        Err(error) => Err(StepFailure {
            exit_code: 1,
            message: format!(
                "步骤 `{}` 无法启动（工作目录 {}）: {error}",
                step.display,
                step.cwd.display()
            ),
        }),
    }
}

/// 按顺序串行执行步骤并在首个失败处停止：避免并行调用 cargo 争抢同一 target 锁或互相等待。
fn run_steps(steps: &[Step]) -> Result<(), StepFailure> {
    let total = steps.len();
    for (index, step) in steps.iter().enumerate() {
        let position = index + 1;
        log_line(&format!(
            "[xtask] ({position}/{total}) 执行: {}",
            step.display
        ));
        run_step(step)?;
        log_line(&format!(
            "[xtask] ({position}/{total}) 通过: {}",
            step.display
        ));
    }
    Ok(())
}

/// check 固定四道门禁及顺序；每一步等待完成后才启动下一步，失败即停，防止继续争抢锁。
fn check_steps(root: &Path) -> Vec<Step> {
    let sdk = root.join("sdk");
    vec![
        Step::new(root, "cargo", &["fmt", "--all", "--", "--check"]),
        Step::new(
            root,
            "cargo",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--locked",
                "--",
                "-D",
                "warnings",
            ],
        ),
        Step::new(root, "cargo", &["test", "--workspace", "--locked"]),
        Step::new(&sdk, npm_program(), &["run", "verify"]),
    ]
}

/// smoke 严格转交桌面冒烟命令，由 runba-desktop 自己决定退出码，xtask 不预判或伪造成功。
fn smoke_steps(root: &Path) -> Vec<Step> {
    vec![Step::new(
        root,
        "cargo",
        &[
            "run",
            "--locked",
            "-p",
            "runba-desktop",
            "--bin",
            "runba",
            "--",
            "--smoke",
        ],
    )]
}

/// P01 后台自测只在显式调用时运行，报告固定写入 target 下的隔离路径，避免触碰用户数据。
fn p01_self_test_steps(root: &Path) -> Vec<Step> {
    vec![Step::new(
        root,
        "cargo",
        &[
            "run",
            "--locked",
            "-p",
            "runba-p01-prototype",
            "--",
            "--self-test",
            "--report",
            "target/p01-report.json",
        ],
    )]
}

/// 帮助文本集中维护，写清标准命令、未实现入口和退出码语义，避免调用方误解后续阶段入口。
fn help_text() -> &'static str {
    r#"Runba 工程任务入口（xtask，纯 std）

用法:
  cargo xtask <子命令>
  cargo xtask --help

子命令:
  check
      串行执行全部默认门禁（任一失败立即停止并返回非零）:
        1. cargo fmt --all -- --check
        2. cargo clippy --workspace --all-targets --locked -- -D warnings
        3. cargo test --workspace --locked
        4. 在 sdk/ 目录执行 npm run verify（Windows 使用 npm.cmd）
  smoke
      实际启动桌面冒烟（由 runba-desktop 实现并返回退出码）:
        cargo run --locked -p runba-desktop --bin runba -- --smoke
  p01-self-test
      运行 P01 后台窗口自测（屏幕外，不抢焦点；报告写到 target/p01-report.json）:
        cargo run --locked -p runba-p01-prototype -- --self-test --report target/p01-report.json
  help, -h, --help
      显示本帮助

尚未实现（调用会报错并返回非零，不会伪成功）:
  acceptance    后续验收入口（待实施）
  bench         后续基准入口（待实施）
  package       后续打包入口（待实施）

说明:
  所有步骤固定在工作区根目录执行，sdk 检查固定在其 sdk/ 子目录执行，不依赖调用者当前目录。
  外部命令以独立参数直接启动，不经过 shell；步骤串行执行，避免嵌套 Cargo 锁争抢。

退出码:
  0  成功或显示帮助
  1  步骤无法启动，或步骤失败但子命令无可用非零退出码
  其他非零  步骤失败时透传失败子命令的退出码
  2  用法错误、未知子命令或调用尚未实现的入口
"#
}

/// 输出帮助并刷新 stdout，确保重定向或管道场景也能及时看到完整用法。
fn print_help() {
    log_line(help_text().trim_end());
}

/// 拒绝已识别子命令后的额外参数，防止拼写或误加参数被静默忽略而执行了非预期检查。
fn reject_extra_args(name: &str, rest: &[OsString]) -> Result<(), String> {
    if rest.is_empty() {
        return Ok(());
    }
    let rendered = rest
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    Err(format!("子命令 `{name}` 不接受额外参数: {rendered}"))
}

/// 解析子命令和参数：实现入口严格校验参数，后续入口明确标记未实现，未知输入返回用法错误。
fn parse_action(args: &[OsString]) -> Result<Action, String> {
    let Some(first_raw) = args.first() else {
        return Ok(Action::Help);
    };
    let Some(first) = first_raw.to_str() else {
        return Err(format!(
            "子命令不是有效的 UTF-8 文本: {}",
            first_raw.to_string_lossy()
        ));
    };
    let rest = &args[1..];

    match first {
        "help" | "-h" | "--help" => {
            reject_extra_args(first, rest)?;
            Ok(Action::Help)
        }
        "check" => {
            reject_extra_args("check", rest)?;
            Ok(Action::Check)
        }
        "smoke" => {
            reject_extra_args("smoke", rest)?;
            Ok(Action::Smoke)
        }
        "p01-self-test" => {
            reject_extra_args("p01-self-test", rest)?;
            Ok(Action::P01SelfTest)
        }
        "acceptance" => {
            reject_extra_args("acceptance", rest)?;
            Ok(Action::Unimplemented {
                name: "acceptance",
                phase: "后续验收",
            })
        }
        "bench" => {
            reject_extra_args("bench", rest)?;
            Ok(Action::Unimplemented {
                name: "bench",
                phase: "性能基准",
            })
        }
        "package" => {
            reject_extra_args("package", rest)?;
            Ok(Action::Unimplemented {
                name: "package",
                phase: "发行打包",
            })
        }
        other => Err(format!("未知子命令 `{other}`")),
    }
}

/// 把步骤执行结果映射为进程退出码，并把完整失败上下文写到 stderr；成功时不额外输出。
fn finish(result: Result<(), StepFailure>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(failure) => {
            error_line(&format!("[xtask] 错误: {}", failure.message));
            if failure.exit_code == 0 {
                1
            } else {
                failure.exit_code
            }
        }
    }
}

/// 汇总解析、工作目录和退出码：帮助与成功为 0，执行失败非零，用法错误或未实现固定 2。
fn run_cli(args: &[OsString]) -> i32 {
    match parse_action(args) {
        Ok(Action::Help) => {
            print_help();
            0
        }
        Ok(Action::Check) => finish(run_steps(&check_steps(&workspace_root()))),
        Ok(Action::Smoke) => finish(run_steps(&smoke_steps(&workspace_root()))),
        Ok(Action::P01SelfTest) => finish(run_steps(&p01_self_test_steps(&workspace_root()))),
        Ok(Action::Unimplemented { name, phase }) => {
            error_line(&format!(
                "[xtask] 错误: 子命令 `{name}` 尚未实现（{phase}阶段提供），本次未执行任何操作。"
            ));
            2
        }
        Err(message) => {
            error_line(&format!("[xtask] 错误: {message}"));
            error_line("运行 `cargo xtask --help` 查看用法。");
            2
        }
    }
}

/// 进程入口只收集参数并转交 run_cli；非零时显式退出以保留子命令失败码。
fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let exit_code = run_cli(&args);
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造测试参数的辅助函数，避免每个用例重复转换 OsString。
    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    /// 构造期望字符串参数的辅助函数，用于逐项核对子命令参数未被改写。
    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    /// 构造一个以指定退出码失败的最小命令，用于验证非零透传且不依赖 cargo 或 shell 脚本文件。
    fn exit_step(code: u8) -> Step {
        if cfg!(windows) {
            Step::new(Path::new("."), "cmd", &["/C", &format!("exit {code}")])
        } else {
            Step::new(Path::new("."), "sh", &["-c", &format!("exit {code}")])
        }
    }

    /// 无参数和常见帮助参数都应指向帮助入口，保证初次调用即可发现用法。
    #[test]
    fn help_forms_parse() {
        assert_eq!(parse_action(&[]), Ok(Action::Help));
        assert_eq!(parse_action(&os_args(&["help"])), Ok(Action::Help));
        assert_eq!(parse_action(&os_args(&["-h"])), Ok(Action::Help));
        assert_eq!(parse_action(&os_args(&["--help"])), Ok(Action::Help));
    }

    /// 已实现命令必须精确解析，并拒绝额外参数，避免误输入被静默吞掉。
    #[test]
    fn implemented_commands_parse_and_reject_extras() {
        assert_eq!(parse_action(&os_args(&["check"])), Ok(Action::Check));
        assert_eq!(parse_action(&os_args(&["smoke"])), Ok(Action::Smoke));
        assert_eq!(
            parse_action(&os_args(&["p01-self-test"])),
            Ok(Action::P01SelfTest)
        );

        for command in ["check", "smoke", "p01-self-test", "help", "--help"] {
            let error = parse_action(&os_args(&[command, "extra"])).unwrap_err();
            assert!(
                error.contains("不接受额外参数"),
                "{command} 应拒绝额外参数: {error}"
            );
        }
    }

    /// 后续验收、基准和打包入口必须显式报未实现并返回非零，不能假装成功。
    #[test]
    fn future_commands_are_unimplemented_and_fail() {
        for (command, phase) in [
            ("acceptance", "后续验收"),
            ("bench", "性能基准"),
            ("package", "发行打包"),
        ] {
            assert_eq!(
                parse_action(&os_args(&[command])),
                Ok(Action::Unimplemented {
                    name: command,
                    phase
                })
            );
            assert_eq!(run_cli(&os_args(&[command])), 2, "{command} 必须非零退出");
        }
    }

    /// 未知子命令和非 UTF-8 参数应返回用法错误码，不能落入执行分支。
    #[test]
    fn unknown_or_invalid_command_fails() {
        let error = parse_action(&os_args(&["bogus"])).unwrap_err();
        assert!(error.contains("未知子命令"), "应说明未知子命令: {error}");
        assert_eq!(run_cli(&os_args(&["bogus"])), 2);
    }

    /// check 必须按固定顺序直传四道门禁，并把 sdk 步骤固定到 sdk 子目录。
    #[test]
    fn check_steps_match_contract() {
        let root = Path::new("repo-root");
        let steps = check_steps(root);
        assert_eq!(steps.len(), 4);

        assert_eq!(steps[0].program, "cargo");
        assert_eq!(steps[0].args, strings(&["fmt", "--all", "--", "--check"]));
        assert_eq!(steps[0].cwd, root);
        assert_eq!(steps[0].display, "cargo fmt --all -- --check");

        assert_eq!(steps[1].program, "cargo");
        assert_eq!(
            steps[1].args,
            strings(&[
                "clippy",
                "--workspace",
                "--all-targets",
                "--locked",
                "--",
                "-D",
                "warnings",
            ])
        );
        assert_eq!(steps[1].cwd, root);

        assert_eq!(steps[2].program, "cargo");
        assert_eq!(steps[2].args, strings(&["test", "--workspace", "--locked"]));
        assert_eq!(steps[2].cwd, root);

        assert_eq!(steps[3].program, npm_program());
        assert_eq!(steps[3].args, strings(&["run", "verify"]));
        assert_eq!(steps[3].cwd, root.join("sdk"));
        assert_eq!(steps[3].display, format!("{} run verify", npm_program()));
    }

    /// smoke 必须使用约定的桌面包和二进制参数，且固定在工作区根目录启动。
    #[test]
    fn smoke_steps_match_contract() {
        let root = Path::new("repo-root");
        let steps = smoke_steps(root);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].program, "cargo");
        assert_eq!(
            steps[0].args,
            strings(&[
                "run",
                "--locked",
                "-p",
                "runba-desktop",
                "--bin",
                "runba",
                "--",
                "--smoke",
            ])
        );
        assert_eq!(steps[0].cwd, root);
    }

    /// P01 自测入口必须保持后台参数与隔离报告路径，避免被误改成窗口交互模式或覆盖其他报告。
    #[test]
    fn p01_self_test_steps_match_contract() {
        let root = Path::new("repo-root");
        let steps = p01_self_test_steps(root);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].program, "cargo");
        assert_eq!(
            steps[0].args,
            strings(&[
                "run",
                "--locked",
                "-p",
                "runba-p01-prototype",
                "--",
                "--self-test",
                "--report",
                "target/p01-report.json",
            ])
        );
        assert_eq!(steps[0].cwd, root);
    }

    /// 工作区根必须由清单目录稳定上溯两级，确保从任意子目录调用时命令目录一致。
    #[test]
    fn workspace_root_uses_manifest_parent_twice() {
        assert_eq!(
            workspace_root_from_manifest(Path::new("repo/crates/xtask")),
            PathBuf::from("repo")
        );
        assert_eq!(
            workspace_root().join("crates").join("xtask"),
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        );
    }

    /// 帮助文本必须覆盖实际入口、后续未实现入口和关键命令，便于人工核对。
    #[test]
    fn help_text_lists_all_commands_and_limits() {
        let help = help_text();
        for needle in [
            "check",
            "smoke",
            "p01-self-test",
            "cargo fmt --all -- --check",
            "cargo clippy --workspace --all-targets --locked -- -D warnings",
            "cargo test --workspace --locked",
            "npm run verify",
            "acceptance",
            "bench",
            "package",
            "尚未实现",
            "退出码",
        ] {
            assert!(help.contains(needle), "帮助缺少 `{needle}`");
        }
    }

    /// 子进程失败时必须透传非零退出码并在消息中保留命令和目录上下文。
    #[test]
    fn failing_step_reports_context_and_code() {
        let failure = run_step(&exit_step(7)).unwrap_err();
        assert_eq!(failure.exit_code, 7);
        assert!(failure.message.contains("退出码 7"), "{}", failure.message);
        assert!(failure.message.contains("工作目录"), "{}", failure.message);
    }

    /// 程序无法启动时应返回非零并说明启动失败，避免把未执行当成通过。
    #[test]
    fn missing_program_is_reported_as_spawn_failure() {
        let step = Step::new(
            Path::new("."),
            "runba-xtask-missing-program-for-test",
            &["check"],
        );
        let failure = run_step(&step).unwrap_err();
        assert_eq!(failure.exit_code, 1);
        assert!(failure.message.contains("无法启动"), "{}", failure.message);
        assert!(
            failure
                .message
                .contains("runba-xtask-missing-program-for-test"),
            "{}",
            failure.message
        );
    }

    /// 串行执行在首个失败处立即停止，不继续运行后续可能带不同退出码的步骤。
    #[test]
    fn run_steps_stops_after_first_failure() {
        let steps = vec![exit_step(7), exit_step(9)];
        let failure = run_steps(&steps).unwrap_err();
        assert_eq!(failure.exit_code, 7);
    }
}
