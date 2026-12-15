// @author kongweiguang

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use runba_application::{HostError, HostPhase};
use runba_platform::{DEFAULT_LOGICAL_HEIGHT, DEFAULT_LOGICAL_WIDTH};
use runba_platform::{DEFAULT_PROFILE, DEFAULT_SHORTCUT, SessionConfig};
#[cfg(windows)]
use runba_platform::{RequestError, SessionRequest};
use runba_ui::present_error;

use crate::run_smoke;

/// Windows 便携标记文件名；只有可执行文件同级的空普通文件才启用便携 Production 数据根。
const PORTABLE_MARKER_NAME: &str = "Runba.portable";
/// 便携模式默认 profile；与安装版 `default` 分开，避免单实例互斥量和 IPC 命名冲突。
const PORTABLE_DEFAULT_PROFILE: &str = "portable";
/// 显式隔离根启动的默认 profile；与安装版/便携版默认值分开，避免隔离实例误转发或控制正式实例。
const ISOLATED_DEFAULT_PROFILE: &str = "isolated";
/// 内部更新交接 helper 模式标志：仅无参数隐藏调用，参数只从父进程匿名 stdin 管道读取。
pub(crate) const UPDATE_HANDOFF_FLAG: &str = "--internal-update-handoff";
/// 交接 helper 接受的安装包大小上限，与更新清单 v1 的制品上限一致。
const MAX_HANDOFF_INSTALLER_BYTES: u64 = 512 * 1024 * 1024;
/// 父子进程私有匿名管道的握手协议版本行。
const HANDOFF_PROTOCOL_MAGIC: &str = "runba-update-handoff-v1";
/// 协议结束行；父进程随后保持管道写端打开直至自身进程退出。
const HANDOFF_PROTOCOL_END: &str = "end";
/// 等待父实例有序退出/进程结束的上限，避免 helper 永久滞留。
const HANDOFF_PARENT_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

/// 内部交接可信参数：只包含受控暂存相对标识与校验值，不接受命令行路径/profile。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UpdateHandoffRequest {
    pub(crate) version: String,
    pub(crate) filename: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

/// 编码父进程通过匿名管道写给 helper 的可信参数；路径由 helper 从受控暂存根自行解析。
pub(crate) fn encode_update_handoff_request(request: &UpdateHandoffRequest) -> String {
    format!(
        "{HANDOFF_PROTOCOL_MAGIC}\nversion={}\nfilename={}\nsize={}\nsha256={}\n{HANDOFF_PROTOCOL_END}\n",
        request.version, request.filename, request.size, request.sha256
    )
}

const USAGE: &str = "用法：
  runba [start] [--profile <名称>] [--shortcut <快捷键>] [--hidden]
        [--isolated-root <绝对路径>] [--test-market <绝对路径>]
        [--include-system-apps]
                      启动平台会话（单实例、托盘、全局热键与 IPC；
                      隔离根仅用于测试/验收，使用临时目录与自定义应用来源；
                      --test-market 仅可搭配显式 --isolated-root 与独立 --profile，
                      读取解包后的离线测试市场快照并始终使用 Test 环境；
                      --include-system-apps 仅可与 --isolated-root 搭配，显式为
                      隔离试用开启本机系统应用发现/索引/用户主动启动，仍使用 Test
                      存储与 Test 插件/剪贴板隔离）
  runba toggle [--profile <名称>]
                      切换已运行实例的显示/隐藏
  runba quit [--profile <名称>]
                      请求已运行实例退出并等待回收完成
  runba status [--profile <名称>]
                      输出运行实例状态 JSON
  runba rebind <快捷键> [--profile <名称>]
                      为运行实例更换全局快捷键
  runba <插件包路径> [start 选项]
                      打开单个绝对 .runba 插件包并进入现有预检/确认（不会直接安装）
  runba --version     输出版本号
  runba --smoke       运行无窗口隔离冒烟并输出 JSON 报告
  runba --help        显示本帮助

便携启动：
  Windows 在 runba.exe 同目录放置无内容的普通文件 Runba.portable 后，直接双击或
  命令行启动均使用同级 data/ 下的 Production 存储（data/runba-production/...），
  不修改 APPDATA/LOCALAPPDATA 等环境变量；未显式 --profile 时默认 profile 为
  portable（安装版仍为 default），手动 --profile 原样保留，toggle/quit/status/rebind
  按同一规则解析默认 profile。便携启动保持真实系统索引与 Production 权限绑定。
  便携目录及其子目录不得经符号链接或重解析点（如目录联接）跳转到其他位置；
  缺少 Runba.portable 但同级已有便携数据时会失败关闭并提示恢复，不会静默写入用户正式目录。
  便携数据目录不可写或标记非法时在启动平台前明确报错。

隔离启动：
  显式 --isolated-root 完全优先于便携标记与默认 IPC：不检查或创建便携 data/，
  始终使用隔离根下 Test 存储与自定义应用来源；未显式 --profile 时默认 profile 为
  isolated（与安装版 default、便携版 portable 均独立，不能唤起或控制它们）。
  控制默认隔离实例请显式使用 `runba toggle|quit|status|rebind --profile isolated`；
  若启动时指定了自定义 --profile，控制命令沿用同一 profile。

隔离本机应用发现（试用显式开关）：
  默认隔离启动只扫描 <隔离根>/apps 自定义目录，保留原 Test 默认边界。
  --include-system-apps 仅可与 --isolated-root 一起使用：在当前平台标准系统来源
  （Windows 开始菜单、桌面快捷方式、App Paths、Store 应用）与 <隔离根>/apps 中
  发现本机应用，索引/图标缓存仍只写入隔离根 runba-test 下；插件权限、真实系统
  剪贴板、真实文件对话框、正式市场与系统设置隔离保持不变，不切换到 Production。

隔离测试市场：
  --test-market <绝对路径> 必须同时指定 --isolated-root <绝对路径> 与显式独立
  --profile（不能为 default、portable 或 isolated）。快照根需包含 catalog.json、
  catalog.json.minisig、public-key.txt 与 artifacts/，且不得与隔离根相同或嵌套；
  缓存与数据仅落在隔离根 runba-test 下，始终使用 Test 环境，不写入正式数据，
  也不接受运行时环境变量注入生产公钥。";

/// 校验请求中的版本目录名/文件名/大小/摘要与当前平台安装包类型，拒绝路径穿越与非法摘要。
fn validate_handoff_request_fields(request: &UpdateHandoffRequest) -> Result<(), String> {
    if request.version.is_empty()
        || request.version.len() > 128
        || request.version == "."
        || request.version == ".."
        || request.version.contains("..")
        || !request
            .version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-' | b'_'))
    {
        return Err("交接请求版本目录名非法".to_owned());
    }
    if !is_safe_handoff_filename(&request.filename)
        || !handoff_extension_allowed_for_current_os(&request.filename)
    {
        return Err("交接请求安装包文件名或类型不被当前平台允许".to_owned());
    }
    if request.size == 0 || request.size > MAX_HANDOFF_INSTALLER_BYTES {
        return Err("交接请求安装包大小超出允许范围".to_owned());
    }
    if request.sha256.len() != 64
        || !request
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("交接请求摘要必须是 64 位小写十六进制".to_owned());
    }
    Ok(())
}

/// 判断文件名是否是单路径组件的安全 ASCII 名称，拒绝盘符、分隔符与 `..`。
fn is_safe_handoff_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.contains("..")
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// 按当前宿主操作系统校验安装包扩展名，仅接受生产安装版类型（Windows .exe / macOS .dmg /
/// Linux .deb），与更新清单 v1 的 TargetPlatform::allows_file_name 及 Node 发布侧 TARGETS 一致。
fn handoff_extension_allowed_for_current_os(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    match std::env::consts::OS {
        "windows" => lower.ends_with(".exe"),
        "macos" => lower.ends_with(".dmg"),
        "linux" => lower.ends_with(".deb"),
        _ => false,
    }
}

/// 从字节流读取一行协议文本，逐字节限制长度避免恶意管道输入占用无界内存。
fn read_handoff_line(reader: &mut impl std::io::Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let read = reader
            .read(&mut byte)
            .map_err(|error| format!("读取退出交接协议失败：{error}"))?;
        if read == 0 {
            return Err("退出交接协议提前结束".to_owned());
        }
        if byte[0] == b'\n' {
            break;
        }
        bytes.push(byte[0]);
        if bytes.len() > 512 {
            return Err("退出交接协议行过长".to_owned());
        }
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes).map_err(|_| "退出交接协议不是合法 UTF-8".to_owned())
}

/// 读取带固定前缀的协议字段并校验前缀，避免解析歧义。
fn read_handoff_field(reader: &mut impl std::io::Read, prefix: &str) -> Result<String, String> {
    let line = read_handoff_line(reader)?;
    line.strip_prefix(prefix)
        .map(str::to_owned)
        .ok_or_else(|| format!("退出交接协议缺少 {prefix} 字段"))
}

/// 从匿名管道读取并严格校验内部交接请求；不接受任何命令行路径/摘要/profile 参数。
fn read_update_handoff_request(
    reader: &mut impl std::io::Read,
) -> Result<UpdateHandoffRequest, String> {
    let magic = read_handoff_line(reader)?;
    if magic != HANDOFF_PROTOCOL_MAGIC {
        return Err("退出交接协议版本不匹配".to_owned());
    }
    let version = read_handoff_field(reader, "version=")?;
    let filename = read_handoff_field(reader, "filename=")?;
    let size_text = read_handoff_field(reader, "size=")?;
    if size_text.is_empty()
        || size_text.starts_with('0')
        || !size_text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err("退出交接协议 size 必须是规范正整数".to_owned());
    }
    let size = size_text
        .parse::<u64>()
        .map_err(|_| "退出交接协议 size 超出范围".to_owned())?;
    let sha256 = read_handoff_field(reader, "sha256=")?;
    let end = read_handoff_line(reader)?;
    if end != HANDOFF_PROTOCOL_END {
        return Err("退出交接协议缺少结束标记".to_owned());
    }
    let request = UpdateHandoffRequest {
        version,
        filename,
        size,
        sha256,
    };
    validate_handoff_request_fields(&request)?;
    Ok(request)
}

/// 按受控暂存根解析实际安装包路径并复核来源目录/类型/大小/摘要；任何异常都阻断。
pub(crate) fn verify_staged_installer_handoff(
    staging_root: &Path,
    request: &UpdateHandoffRequest,
) -> Result<PathBuf, String> {
    validate_handoff_request_fields(request)?;
    let root_meta = fs::symlink_metadata(staging_root)
        .map_err(|error| format!("暂存根目录不存在或不可读：{error}"))?;
    if !root_meta.file_type().is_dir()
        || root_meta.file_type().is_symlink()
        || is_reparse_point(&root_meta)
    {
        return Err("暂存根目录不是普通目录".to_owned());
    }
    let version_dir = staging_root.join(&request.version);
    let version_meta = fs::symlink_metadata(&version_dir)
        .map_err(|error| format!("暂存版本目录不可用：{error}"))?;
    if !version_meta.file_type().is_dir()
        || version_meta.file_type().is_symlink()
        || is_reparse_point(&version_meta)
    {
        return Err("暂存版本目录不是普通目录".to_owned());
    }
    let candidate = version_dir.join(&request.filename);
    let candidate_meta =
        fs::symlink_metadata(&candidate).map_err(|error| format!("暂存安装包不可用：{error}"))?;
    if !candidate_meta.file_type().is_file()
        || candidate_meta.file_type().is_symlink()
        || is_reparse_point(&candidate_meta)
    {
        return Err("暂存安装包不是普通文件".to_owned());
    }
    let root_canonical =
        fs::canonicalize(staging_root).map_err(|error| format!("无法规范化暂存根目录：{error}"))?;
    let version_canonical = fs::canonicalize(&version_dir)
        .map_err(|error| format!("无法规范化暂存版本目录：{error}"))?;
    let candidate_canonical =
        fs::canonicalize(&candidate).map_err(|error| format!("无法规范化暂存安装包：{error}"))?;
    if !candidate_canonical.starts_with(&root_canonical)
        || version_canonical.parent() != Some(root_canonical.as_path())
        || candidate_canonical.parent() != Some(version_canonical.as_path())
    {
        return Err("暂存实际路径超出受控更新目录".to_owned());
    }
    if candidate_meta.len() != request.size {
        return Err(format!(
            "暂存安装包大小与请求不一致：期望 {}，实际 {}",
            request.size,
            candidate_meta.len()
        ));
    }
    let digest = handoff_sha256_file(&candidate)?;
    if digest != request.sha256 {
        return Err("暂存安装包 SHA-256 与请求不一致".to_owned());
    }
    Ok(candidate)
}

/// 每次读取时短暂锁定标准输入，使同一匿名管道句柄可安全移入等待线程。
struct HandoffStdinReader;

impl std::io::Read for HandoffStdinReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut stdin = std::io::stdin().lock();
        std::io::Read::read(&mut stdin, buffer)
    }
}

/// 等待父进程关闭匿名管道写端（父实例真正退出）；中止字节、超时或读错都失败关闭。
fn wait_for_parent_exit_with_timeout(
    mut reader: impl std::io::Read + Send + 'static,
    timeout: Duration,
) -> Result<(), String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 64];
        let result = match reader.read(&mut buffer) {
            Ok(0) => Ok(()),
            Ok(_) => Err("父实例在完成有序退出前发送了中止信号，已放弃打开安装包".to_owned()),
            Err(error) => Err(format!("等待父实例退出时读取管道失败：{error}")),
        };
        let _ = sender.send(result);
    });
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Err("等待父实例有序退出超时，已放弃打开安装包".to_owned())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("等待父实例退出的后台线程意外结束，已放弃打开安装包".to_owned())
        }
    }
}

/// helper 的退出后顺序：等待父实例收尾 → 复核实际路径/来源/类型/大小/摘要 → 打开安装器。
///
/// 任一步失败都不调用打开动作；校验失败只允许后续重新启动 Runba 重新检查下载。
fn complete_update_handoff_child(
    request: &UpdateHandoffRequest,
    staging_root: &Path,
    wait_parent: impl FnOnce() -> Result<(), String>,
    launch: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    wait_parent()?;
    let verified = verify_staged_installer_handoff(staging_root, request)?;
    launch(&verified)?;
    Ok(verified)
}

/// 向用户展示阻断/失败提示：不显示存疑文件路径、不打开文件夹、不引导运行任何安装包。
fn report_handoff_child_failure(reason: &str) {
    let zh = runba_platform::system_locale()
        .trim()
        .to_ascii_lowercase()
        .starts_with("zh");
    let reason: String = reason
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(160)
        .collect();
    let message = if zh {
        format!(
            "升级交接未完成（{reason}）。\n\n已阻断打开任何安装包。请重新启动 Runba，在“检查更新”中重新检查并下载，或从可信发行渠道手动升级。"
        )
    } else {
        format!(
            "Update handoff did not complete ({reason}).\n\nOpening any installer has been blocked. Restart Runba, check for updates and download again, or upgrade manually from a trusted release channel."
        )
    };
    rfd::MessageDialog::new()
        .set_title(if zh { "Runba 更新" } else { "Runba Update" })
        .set_description(message)
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

/// 执行内部更新交接 helper：不接受任何命令行路径/摘要/profile，只读父进程匿名管道并在退出后复核。
fn run_update_handoff_command(args: &[String]) -> ExitCode {
    use std::io::IsTerminal as _;

    if args.len() != 1 || std::io::stdin().is_terminal() {
        eprintln!("runba 内部更新交接不接受命令行参数，且只允许父进程私有匿名管道调用");
        return ExitCode::from(2);
    }
    let request = {
        let stdin = std::io::stdin();
        let mut locked = stdin.lock();
        match read_update_handoff_request(&mut locked) {
            Ok(request) => request,
            Err(error) => {
                // 协议不完整时父进程仍可能存活并展示自己的回退提示，helper 不额外弹窗。
                eprintln!("runba 内部更新交接请求无效：{error}");
                return ExitCode::FAILURE;
            }
        }
    };
    let staging_root = match runba_infrastructure::StoragePaths::for_environment(
        runba_infrastructure::StorageEnvironment::Production,
    ) {
        Ok(paths) => paths.cache_dir().join("update").join("staging"),
        Err(error) => {
            report_handoff_child_failure(&format!("无法定位受控更新暂存目录：{error}"));
            return ExitCode::FAILURE;
        }
    };
    let wait_parent =
        || wait_for_parent_exit_with_timeout(HandoffStdinReader, HANDOFF_PARENT_WAIT_TIMEOUT);
    let launch = |path: &Path| {
        open::that_detached(path).map_err(|error| format!("无法打开安装程序：{error}"))
    };
    match complete_update_handoff_child(&request, &staging_root, wait_parent, launch) {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            // 父进程主动发 abort 表示它仍存活并会显示手动回退提示，避免重复弹窗。
            if !error.contains("中止信号") {
                report_handoff_child_failure(&error);
            }
            eprintln!("runba 更新交接未完成：{error}");
            ExitCode::FAILURE
        }
    }
}

/// 计算暂存安装包 SHA-256 小写十六进制，供父进程与 helper 在退出后复核文件未被替换。
fn handoff_sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read as _;

    let mut file =
        std::fs::File::open(path).map_err(|error| format!("无法读取暂存安装包：{error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("读取暂存安装包失败：{error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}
///
/// profile 保留 `Option`：显式值原样保留，缺省值等运行时检查可执行文件同级便携标记后
/// 再解析，避免解析阶段提前固定为安装版 default 而破坏便携命令控制一致性。
#[derive(Debug, PartialEq, Eq)]
enum CliCommand {
    Version,
    Help,
    Smoke,
    Start {
        profile: Option<String>,
        shortcut: String,
        /// 是否由命令行显式指定 `--shortcut`；显式配置优先于持久化/默认设置。
        shortcut_explicit: bool,
        hidden: bool,
        isolated_root: Option<String>,
        test_market: Option<String>,
        include_system_apps: bool,
    },
    Toggle {
        profile: Option<String>,
    },
    Quit {
        profile: Option<String>,
    },
    Status {
        profile: Option<String>,
    },
    Rebind {
        profile: Option<String>,
        shortcut: String,
    },
    OpenFile {
        path: String,
        profile: Option<String>,
        shortcut: String,
        shortcut_explicit: bool,
        hidden: bool,
        isolated_root: Option<String>,
        test_market: Option<String>,
        include_system_apps: bool,
    },
}

/// 便携模式上下文：只在 exe 同级存在空普通标记文件时构造，保存 Production 存储根。
#[derive(Debug, Clone, PartialEq, Eq)]
struct PortableContext {
    /// `StoragePaths::under_root(Production, data_root)` 的根，即 `<exe_dir>/data`。
    data_root: PathBuf,
}

/// 缺省 profile 的作用域；显式 `--profile` 始终优先，作用域只决定未指定时的默认实例名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProfileScope {
    Installed,
    Portable,
    Isolated,
}

/// 解析后的选项集合；集中保留各选项是否显式提供，供启动组合规则和测试核对。
#[derive(Debug, PartialEq, Eq)]
struct ParsedOptions {
    profile: Option<String>,
    shortcut: Option<String>,
    hidden: bool,
    isolated_root: Option<String>,
    test_market: Option<String>,
    include_system_apps: bool,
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

/// 判断元数据是否带 Windows 重解析点标记（符号链接、目录联接等）。
///
/// 便携标记只接受普通文件，必须显式排除 junction 等对象，防止把重解析路径误当便携根。
#[cfg(windows)]
fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// 非 Windows 平台没有独立的重解析属性，由符号链接检查承担等价职责。
#[cfg(not(windows))]
fn is_reparse_point(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// 校验便携标记只接受无内容的普通文件。
///
/// 标记存在但类型或大小不符时直接报错而不是静默回落用户正式目录，避免用户以为在便携
/// 模式却把数据写入 `%APPDATA%`；标记缺失才是正常安装版路径。
fn check_portable_marker(marker: &Path) -> Result<bool, String> {
    let metadata = match std::fs::symlink_metadata(marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "无法检查便携标记 {}：{error}；请确认程序目录可读取，或移除该标记后重试",
                marker.display()
            ));
        }
    };
    if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err(format!(
            "便携标记 {} 不能是符号链接或重解析点；请删除后创建空的普通文件，或移除标记以使用安装版数据目录",
            marker.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!(
            "便携标记 {} 必须是普通空文件（当前不是普通文件）；请删除该目录或其他对象后重新创建空文件",
            marker.display()
        ));
    }
    if metadata.len() != 0 {
        return Err(format!(
            "便携标记 {} 必须是无内容的普通空文件（当前 {} 字节）；请清空该文件或删除后重新创建空文件",
            marker.display(),
            metadata.len()
        ));
    }
    Ok(true)
}

/// 拒绝符号链接或 Windows 重解析点，并给出不会泄露到其他目录的修复提示。
///
/// 便携目录、数据根及其后代子目录必须保持为真实普通目录；使用 junction 等重解析点
/// 会把数据库、缓存或日志重定向到便携目录外（例如用户正式 AppData），因此统一在
/// 读取元数据阶段失败关闭，而不是尝试跟随链接清理。
fn ensure_no_reparse_metadata(
    metadata: &std::fs::Metadata,
    path: &Path,
    label: &str,
) -> Result<(), String> {
    if metadata.file_type().is_symlink() || is_reparse_point(metadata) {
        return Err(format!(
            "{label} {} 不能是符号链接或重解析点（例如目录联接）；便携目录及其子目录不得跳转到其他位置，请移除链接并改用普通目录后重试",
            path.display()
        ));
    }
    Ok(())
}

/// 递归检查便携目录及其已存在子目录没有符号链接、目录联接或其他重解析点。
///
/// 从便携根目录出发遍历已存在项，发现重解析点即报出具体路径并停止，避免数据写入
/// 被重定向到正式目录；只读取元数据，不创建、不跟随链接。根目录不存在时返回 Ok，
/// 由后续启动步骤在明确位置创建真实目录后再次复核。
fn ensure_portable_tree_no_reparse(root: &Path, label: &str) -> Result<(), String> {
    let metadata = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "无法检查{label} {}：{error}；请检查路径可访问性后重试",
                root.display()
            ));
        }
    };
    ensure_no_reparse_metadata(&metadata, root, label)?;
    if !metadata.is_dir() {
        return Ok(());
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|error| {
            format!(
                "无法读取{label} {}：{error}；请检查路径访问权限后重试",
                dir.display()
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!(
                    "无法读取{label} {} 的目录项：{error}；请检查路径访问权限后重试",
                    dir.display()
                )
            })?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                format!(
                    "无法检查{label}中的路径 {}：{error}；请检查路径访问权限后重试",
                    path.display()
                )
            })?;
            ensure_no_reparse_metadata(&metadata, &path, label)?;
            if metadata.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

/// 查找程序目录同级已存在的便携数据目录，用于标记丢失时的失败关闭与恢复提示。
///
/// 同时识别当前 `data/runba-production` 布局与旧 `Runba.cmd` 环境重定向布局
/// `data/Roaming/Runba`、`data/Local/Runba`；仅检查路径本身是否存在（不跟随链接），
/// 避免用户误删 `Runba.portable` 后静默改用正式用户目录。
fn existing_portable_data(exe_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        exe_dir.join("data").join("runba-production"),
        exe_dir.join("data").join("Roaming").join("Runba"),
        exe_dir.join("data").join("Local").join("Runba"),
    ];
    candidates
        .into_iter()
        .find(|path| std::fs::symlink_metadata(path).is_ok())
}

/// 根据可执行文件路径判断便携模式；只读取元数据并校验目录树，不修改进程环境。
///
/// 标记存在时必须为空普通文件，且便携目录及已存在子目录不得经重解析点跳转；
/// 标记缺失但同级已有便携数据时直接报错并给出恢复步骤，绝不静默回落正式目录。
/// `exe_dir/data` 作为 Production `StoragePaths::under_root` 的根，数据落在
/// `data/runba-production/...`，因此直接双击或命令启动都不依赖 APPDATA 重定向。
fn detect_portable_for_exe(exe_path: &Path) -> Result<Option<PortableContext>, String> {
    let exe_dir = exe_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| "无法定位 Runba 可执行文件所在目录".to_owned())?;
    if !exe_dir.is_absolute() {
        return Err(format!(
            "Runba 可执行文件所在目录不是绝对路径：{}；无法安全判断便携模式",
            exe_dir.display()
        ));
    }
    let marker = exe_dir.join(PORTABLE_MARKER_NAME);
    if !check_portable_marker(&marker)? {
        if let Some(data_path) = existing_portable_data(exe_dir) {
            return Err(format!(
                "检测到程序目录同级已有便携数据 {}，但缺少便携标记文件 {}；为避免误写入用户正式数据目录，已停止启动。恢复操作：若继续使用便携版，请在 {} 创建无内容的普通空文件 {} 后重试；若改用安装版，请先备份并移走同级便携数据目录后再启动",
                data_path.display(),
                marker.display(),
                exe_dir.display(),
                PORTABLE_MARKER_NAME
            ));
        }
        return Ok(None);
    }
    ensure_portable_tree_no_reparse(exe_dir, "便携目录")?;
    Ok(Some(PortableContext {
        data_root: exe_dir.join("data"),
    }))
}

/// 运行时定位当前可执行文件并检查便携标记。
///
/// 定位失败时直接报错而非回落到用户正式目录，确保无法判断模式时不会误写 `%APPDATA%`。
fn detect_portable() -> Result<Option<PortableContext>, String> {
    let exe = std::env::current_exe().map_err(|error| {
        format!(
            "无法定位当前 Runba 可执行文件路径：{error}；不能判断便携模式，已停止以避免写入用户目录"
        )
    })?;
    detect_portable_for_exe(&exe)
}

/// 解析实际使用的 profile：显式值始终优先，缺省值按安装版/便携版/隔离版作用域分别取默认。
fn resolve_profile(explicit: Option<&str>, scope: ProfileScope) -> String {
    explicit.map(str::to_owned).unwrap_or_else(|| match scope {
        ProfileScope::Installed => DEFAULT_PROFILE.to_owned(),
        ProfileScope::Portable => PORTABLE_DEFAULT_PROFILE.to_owned(),
        ProfileScope::Isolated => ISOLATED_DEFAULT_PROFILE.to_owned(),
    })
}

/// 根据便携上下文选择控制命令的缺省 profile 作用域；隔离实例需显式 `--profile isolated`。
fn control_profile_scope(portable: Option<&PortableContext>) -> ProfileScope {
    if portable.is_some() {
        ProfileScope::Portable
    } else {
        ProfileScope::Installed
    }
}

/// 解析启动时的 profile 与便携上下文，保证显式隔离根完全优先于便携标记和默认 IPC。
///
/// 隔离启动即使携带便携上下文也强制丢弃，默认使用独立的 `isolated` profile，绝不能命中
/// 安装版 `default` 或便携版 `portable` 的 IPC 命名空间；调用方在隔离模式下也不应探测
/// 便携标记，避免损坏标记或缺失标记提示阻塞隔离启动。
fn resolve_start_context(
    explicit_profile: Option<&str>,
    has_isolated_root: bool,
    portable: Option<PortableContext>,
) -> (String, Option<PortableContext>) {
    if has_isolated_root {
        (
            resolve_profile(explicit_profile, ProfileScope::Isolated),
            None,
        )
    } else {
        let scope = control_profile_scope(portable.as_ref());
        (resolve_profile(explicit_profile, scope), portable)
    }
}

/// 把写入权限/只读错误整理为带路径和恢复建议的说明。
///
/// 底层 `io::Error` 可能只给出系统错误码，这里补充“只读/权限不足”语义，便于用户和脚本
/// 直接判断应修正目录权限或移动便携包位置。
fn describe_storage_write_failure(label: &str, dir: &Path, error: &std::io::Error) -> String {
    let hint = match error.kind() {
        std::io::ErrorKind::PermissionDenied => "权限不足或目录只读",
        std::io::ErrorKind::NotFound => "目录不存在",
        _ => "无法写入",
    };
    format!(
        "{label}不可写（{hint}）：{}：{error}；请检查目录权限、只读属性或磁盘空间，将{label}放到可写位置后重试",
        dir.display()
    )
}

/// 生成进程内唯一的写入探针文件名序号，避免同进程并发测试或启动互相覆盖探针。
fn next_probe_sequence() -> u64 {
    static NEXT_PROBE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT_PROBE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// 校验便携数据根若已存在必须是目录，避免父路径被普通文件阻塞时只暴露底层系统错误。
///
/// `StoragePaths::under_root` 只做词法校验；若 `<exe>/data` 是普通文件，三端
/// `create_dir_all` 返回的错误类型不同（Linux ENOTDIR、Windows AlreadyExists 等）。
/// 在启动前先检查路径类型并给出统一处理建议，同时保持不修改已有文件。
fn validate_portable_data_root(root: &Path) -> Result<(), String> {
    match std::fs::metadata(root) {
        Ok(metadata) if !metadata.is_dir() => Err(format!(
            "无法准备便携数据目录 {}：该路径已被文件占用，必须是目录；请检查并移走同名文件后重试",
            root.display()
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "无法检查便携数据目录 {}：{error}；请检查路径可访问性与目录权限后重试",
            root.display()
        )),
    }
}

/// 创建并实际探测四个存储目录的写入能力，在启动平台资源前明确报告只读路径。
///
/// `StoragePaths::ensure_created` 只保证目录存在与布局隔离，已有只读目录仍会通过；
/// 这里逐目录创建并立即清理唯一探针文件，避免后台初始化阶段才暴露权限错误。
fn ensure_storage_dirs_writable(
    paths: &runba_infrastructure::StoragePaths,
    label: &str,
) -> Result<(), String> {
    paths.ensure_created().map_err(|error| {
        let location = error
            .path()
            .map(|path| format!("（{}）", path.display()))
            .unwrap_or_default();
        let guidance = match error.kind().as_str() {
            "permission-denied" | "read-only" => "请检查目录权限与只读属性，修正后重试",
            "invalid-layout" => "请检查便携存储目录布局，确保各路径为目录且互不重叠",
            _ => "请检查目标路径是否被普通文件占用、父目录是否可访问，并确认磁盘空间后重试",
        };
        format!(
            "无法准备{label}：{}（{}）{}；{}；{guidance}",
            error.message(),
            error.kind().as_str(),
            location,
            error.recovery().instruction()
        )
    })?;
    for (name, dir) in [
        ("配置", paths.config_dir()),
        ("数据", paths.data_dir()),
        ("缓存", paths.cache_dir()),
        ("日志", paths.log_dir()),
    ] {
        let probe = dir.join(format!(
            ".runba-write-check-{}-{}",
            std::process::id(),
            next_probe_sequence()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                drop(file);
                if let Err(error) = std::fs::remove_file(&probe) {
                    return Err(format!(
                        "无法清理{label}的写入探针 {}：{error}；请检查目录权限后重试",
                        probe.display()
                    ));
                }
            }
            Err(error) => {
                return Err(describe_storage_write_failure(
                    &format!("{label}的{name}目录"),
                    dir,
                    &error,
                ));
            }
        }
    }
    Ok(())
}

/// 词法消除当前目录与父目录组件，不访问文件系统，用于尚未创建路径的重叠预判。
fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                output.push(component.as_os_str());
            }
        }
    }
    output
}

/// 规范化路径身份：已存在祖先取真实路径，未创建尾部按词法拼接，避免目录未创建时漏判嵌套。
fn resolve_path_identity(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("无法获取当前目录：{error}"))?
            .join(path)
    };
    let normalized = normalize_lexical_path(&absolute);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = normalized.as_path();
    loop {
        match std::fs::symlink_metadata(cursor) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = cursor.file_name() else {
                    return Err(format!(
                        "无法解析路径 {}：缺少可检查的父目录",
                        normalized.display()
                    ));
                };
                tail.push(name.to_os_string());
                let Some(parent) = cursor.parent() else {
                    return Err(format!("无法解析路径 {}：缺少父目录", normalized.display()));
                };
                cursor = parent;
            }
            Err(error) => return Err(format!("无法读取路径 {}：{error}", cursor.display())),
        }
    }
    let mut resolved = std::fs::canonicalize(cursor)
        .map_err(|error| format!("无法解析路径 {}：{error}", cursor.display()))?;
    for component in tail.iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

/// 把路径拆成可比较组件；Windows 忽略 ASCII 大小写，与存储层路径隔离规则一致。
fn comparable_path_components(path: &Path) -> Vec<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(value) => {
                let text = value.to_string_lossy();
                if cfg!(windows) {
                    parts.push(text.to_ascii_lowercase());
                } else {
                    parts.push(text.into_owned());
                }
            }
            Component::RootDir => parts.push("/".to_owned()),
            Component::Prefix(prefix) => {
                let text = prefix.as_os_str().to_string_lossy();
                if cfg!(windows) {
                    parts.push(text.to_ascii_lowercase());
                } else {
                    parts.push(text.into_owned());
                }
            }
            Component::ParentDir => parts.push("..".to_owned()),
        }
    }
    parts
}

/// 判断两个规范化路径是否相同或互为祖先，覆盖大小写差异与未创建后缀。
fn path_identities_overlap(left: &Path, right: &Path) -> bool {
    let left = comparable_path_components(left);
    let right = comparable_path_components(right);
    left.starts_with(&right) || right.starts_with(&left)
}

/// 判断规范化路径是否位于指定祖先目录内（包含 Windows 大小写无关比较）。
fn path_is_within(path: &Path, ancestor: &Path) -> bool {
    comparable_path_components(path).starts_with(&comparable_path_components(ancestor))
}

/// 在创建/探测目录后复核便携存储真实路径仍位于 `<exe_dir>/data` 内，且目录树无重解析点。
///
/// 预检只能确认检查时已有的目录项；此处在 ensure_created 后再次确认 canonical 路径没有经
/// junction/symlink 逃逸到正式 AppData 等外部位置，并逐一核对配置、数据、缓存与日志目录。
fn validate_portable_storage_containment(
    portable_data_root: &Path,
    paths: &runba_infrastructure::StoragePaths,
) -> Result<(), String> {
    let portable_dir = portable_data_root.parent().ok_or_else(|| {
        format!(
            "无法确定便携目录 {} 的父目录；请检查便携路径后重试",
            portable_data_root.display()
        )
    })?;
    ensure_portable_tree_no_reparse(portable_dir, "便携目录")?;
    let root_real = std::fs::canonicalize(portable_data_root).map_err(|error| {
        format!(
            "无法解析便携数据目录 {}：{error}；请检查目录权限与路径是否存在后重试",
            portable_data_root.display()
        )
    })?;
    for (name, dir) in [
        ("配置", paths.config_dir()),
        ("数据", paths.data_dir()),
        ("缓存", paths.cache_dir()),
        ("日志", paths.log_dir()),
    ] {
        let real = std::fs::canonicalize(dir).map_err(|error| {
            format!(
                "无法解析便携{name}目录 {}：{error}；请检查目录权限后重试",
                dir.display()
            )
        })?;
        if !path_is_within(&real, &root_real) {
            return Err(format!(
                "便携{name}目录 {} 的真实路径 {} 越出便携数据根 {}；便携目录及其子目录不得经符号链接或重解析点跳转到其他位置，请移除链接并改用普通目录后重试",
                dir.display(),
                real.display(),
                portable_data_root.display()
            ));
        }
    }
    Ok(())
}

/// 拒绝隔离根与测试市场快照相同或嵌套，在任何目录创建前阻断缓存/插件数据写入快照。
fn ensure_isolated_paths_disjoint(isolated_root: &Path, snapshot_dir: &Path) -> Result<(), String> {
    let isolated = resolve_path_identity(isolated_root)?;
    let snapshot = resolve_path_identity(snapshot_dir)?;
    if path_identities_overlap(&isolated, &snapshot) {
        return Err(format!(
            "隔离根目录 {} 与 --test-market 快照目录 {} 不得相同或互相嵌套；请选择彼此完全分离的绝对路径，避免缓存或插件数据污染测试市场快照",
            isolated_root.display(),
            snapshot_dir.display()
        ));
    }
    Ok(())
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
///
/// 新增 `--test-market` 仅在启动命令允许，并在解析期强制绝对路径；与其他参数的组合规则
/// 留给 `finish_start` 统一校验，避免两个启动入口（显式 start 与省略 start）行为不一致。
fn parse_options(
    args: &[String],
    start_index: usize,
    allow_shortcut: bool,
    allow_hidden: bool,
    allow_isolated: bool,
    allow_test_market: bool,
) -> Result<ParsedOptions, String> {
    let mut options = ParsedOptions {
        profile: None,
        shortcut: None,
        hidden: false,
        isolated_root: None,
        test_market: None,
        include_system_apps: false,
    };
    let mut index = start_index;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        match name {
            "--profile" => {
                if options.profile.is_some() {
                    return Err("参数 --profile 重复指定".to_owned());
                }
                options.profile = Some(take_option_value(args, &mut index, "--profile", inline)?);
            }
            "--shortcut" if allow_shortcut => {
                if options.shortcut.is_some() {
                    return Err("参数 --shortcut 重复指定".to_owned());
                }
                options.shortcut = Some(take_option_value(args, &mut index, "--shortcut", inline)?);
            }
            "--hidden" if allow_hidden => {
                if inline.is_some() {
                    return Err("参数 --hidden 不接受值".to_owned());
                }
                options.hidden = true;
            }
            "--isolated-root" if allow_isolated => {
                if options.isolated_root.is_some() {
                    return Err("参数 --isolated-root 重复指定".to_owned());
                }
                let value = take_option_value(args, &mut index, "--isolated-root", inline)?;
                if !PathBuf::from(&value).is_absolute() {
                    return Err("参数 --isolated-root 必须是绝对路径".to_owned());
                }
                options.isolated_root = Some(value);
            }
            "--test-market" if allow_test_market => {
                if options.test_market.is_some() {
                    return Err("参数 --test-market 重复指定".to_owned());
                }
                let value = take_option_value(args, &mut index, "--test-market", inline)?;
                if !PathBuf::from(&value).is_absolute() {
                    return Err("参数 --test-market 必须是绝对路径".to_owned());
                }
                options.test_market = Some(value);
            }
            "--include-system-apps" if allow_isolated => {
                if inline.is_some() {
                    return Err("参数 --include-system-apps 不接受值".to_owned());
                }
                if options.include_system_apps {
                    return Err("参数 --include-system-apps 重复指定".to_owned());
                }
                options.include_system_apps = true;
            }
            _ => return Err(format!("未知参数：{arg}")),
        }
        index += 1;
    }
    Ok(options)
}

/// 校验隔离测试市场参数组合并生成启动命令。
///
/// `--test-market` 必须同时具备绝对 `--isolated-root` 和显式独立 profile，且禁用
/// `default`/`portable`/`isolated` 三个默认实例名，防止测试实例与安装版、便携版或
/// 默认隔离实例共用同一个 IPC 命名空间；这些约束在解析期失败返回退出码 2，绝不进入平台初始化。
fn validate_market_profile(options: &ParsedOptions) -> Result<(), String> {
    let Some(market) = options.test_market.as_deref() else {
        return Ok(());
    };
    if options.isolated_root.is_none() {
        return Err(format!(
            "参数 --test-market {market} 必须同时指定 --isolated-root <绝对路径>；隔离测试市场只允许在 Test 环境运行，不能注入 Production 或正式数据"
        ));
    }
    let Some(profile) = options.profile.as_deref() else {
        return Err(
            "参数 --test-market 必须通过 --profile 指定与安装版/便携版分离的独立 profile"
                .to_owned(),
        );
    };
    if profile == DEFAULT_PROFILE
        || profile == PORTABLE_DEFAULT_PROFILE
        || profile == ISOLATED_DEFAULT_PROFILE
    {
        return Err(format!(
            "参数 --test-market 的 profile `{profile}` 不是独立 profile；请通过 --profile 指定除 default/portable/isolated 之外的独立名称"
        ));
    }
    Ok(())
}

/// 校验 `--include-system-apps` 只能显式配合隔离根使用，避免误以为它能改变安装版/
/// 便携版行为或借此放宽隔离默认边界；该开关只切换应用来源范围，不切换环境或权限。
fn validate_include_system_apps(options: &ParsedOptions) -> Result<(), String> {
    if options.include_system_apps && options.isolated_root.is_none() {
        return Err(
            "参数 --include-system-apps 必须同时指定 --isolated-root <绝对路径>；它仅在隔离 Test 环境中显式开启本机应用发现，不改变安装版或便携版的 Production 行为"
                .to_owned(),
        );
    }
    Ok(())
}

fn finish_start(options: ParsedOptions) -> Result<CliCommand, String> {
    validate_market_profile(&options)?;
    validate_include_system_apps(&options)?;
    let shortcut_explicit = options.shortcut.is_some();
    Ok(CliCommand::Start {
        profile: options.profile,
        shortcut: options
            .shortcut
            .unwrap_or_else(|| DEFAULT_SHORTCUT.to_owned()),
        shortcut_explicit,
        hidden: options.hidden,
        isolated_root: options.isolated_root,
        test_market: options.test_market,
        include_system_apps: options.include_system_apps,
    })
}

fn finish_open(options: ParsedOptions, path: String) -> Result<CliCommand, String> {
    runba_platform::validate_open_file_path_text(Path::new(&path))?;
    validate_market_profile(&options)?;
    validate_include_system_apps(&options)?;
    let shortcut_explicit = options.shortcut.is_some();
    Ok(CliCommand::OpenFile {
        path,
        profile: options.profile,
        shortcut: options
            .shortcut
            .unwrap_or_else(|| DEFAULT_SHORTCUT.to_owned()),
        shortcut_explicit,
        hidden: options.hidden,
        isolated_root: options.isolated_root,
        test_market: options.test_market,
        include_system_apps: options.include_system_apps,
    })
}

/// 解析完整命令行；无参数默认启动会话，保留 P04 的版本/冒烟/帮助单参数行为。
///
/// 无参数启动不再提前写入安装版 profile，运行时再根据可执行文件同级便携标记解析，
/// 确保同一个便携 exe 的 start 与 toggle/quit/status/rebind 使用同一默认 profile。
fn parse_args(args: &[String]) -> Result<CliCommand, String> {
    // macOS Finder 启动应用时可能附带进程序列号参数；它不是文档路径，
    // 实际文件通过 Apple Event kAEOpenDocuments 送达，启动前忽略该兼容参数。
    #[cfg(target_os = "macos")]
    let filtered_args: Vec<String> = args
        .iter()
        .filter(|arg| !arg.starts_with("-psn_"))
        .cloned()
        .collect();
    #[cfg(target_os = "macos")]
    let args = filtered_args.as_slice();
    if args.is_empty() {
        return finish_start(ParsedOptions {
            profile: None,
            shortcut: None,
            hidden: false,
            isolated_root: None,
            test_market: None,
            include_system_apps: false,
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
        "start" => finish_start(parse_options(args, 1, true, true, true, true)?),
        "toggle" => {
            let options = parse_options(args, 1, false, false, false, false)?;
            Ok(CliCommand::Toggle {
                profile: options.profile,
            })
        }
        "quit" => {
            let options = parse_options(args, 1, false, false, false, false)?;
            Ok(CliCommand::Quit {
                profile: options.profile,
            })
        }
        "status" => {
            let options = parse_options(args, 1, false, false, false, false)?;
            Ok(CliCommand::Status {
                profile: options.profile,
            })
        }
        "rebind" => {
            if args.len() < 2 {
                return Err("rebind 需要提供快捷键，例如 `runba rebind Ctrl+Alt+Space`".to_owned());
            }
            let shortcut = args[1].clone();
            if shortcut.trim().is_empty()
                || shortcut.len() > 256
                || shortcut.chars().any(char::is_control)
            {
                return Err("rebind 快捷键必须是 256 字节以内的单行文本".to_owned());
            }
            let options = parse_options(args, 2, false, false, false, false)?;
            Ok(CliCommand::Rebind {
                profile: options.profile,
                shortcut,
            })
        }
        first if first.starts_with("--") => {
            // 省略 start 直接跟选项时按启动处理，保持 `runba --profile dev` 可用。
            finish_start(parse_options(args, 0, true, true, true, true)?)
        }
        first if !first.starts_with('-') => {
            let path = first.to_owned();
            runba_platform::validate_open_file_path_text(Path::new(&path))?;
            let options = parse_options(args, 1, true, true, true, true)?;
            finish_open(options, path)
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
/// 使用 Test 存储与自定义应用目录；`--test-market` 进一步绑定隔离快照市场；
/// 便携标记只在没有隔离根时选择同级 data/ Production 存储，绝不修改进程环境。
#[allow(clippy::too_many_arguments)]
fn run_start(
    profile: String,
    shortcut: String,
    shortcut_explicit: bool,
    hidden: bool,
    isolated_root: Option<String>,
    test_market: Option<String>,
    include_system_apps: bool,
    portable: Option<PortableContext>,
    initial_open_file: Option<PathBuf>,
) -> ExitCode {
    let config = build_session_config(profile, shortcut, hidden);
    if let Err(error) = config.validate() {
        report_message_error("cli", error);
        return ExitCode::FAILURE;
    }

    #[cfg(windows)]
    {
        run_start_windows(
            config,
            hidden,
            isolated_root,
            test_market,
            include_system_apps,
            portable,
            shortcut_explicit,
            initial_open_file,
        )
    }

    #[cfg(unix)]
    {
        run_start_unix(
            config,
            hidden,
            isolated_root,
            test_market,
            include_system_apps,
            portable,
            shortcut_explicit,
            initial_open_file,
        )
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = (
            config,
            hidden,
            isolated_root,
            test_market,
            include_system_apps,
            portable,
            shortcut_explicit,
            initial_open_file,
        );
        report_message_error("platform", "当前目标平台尚未实现桌面启动器");
        ExitCode::FAILURE
    }
}

/// 解析生产/隔离/便携存储、市场与索引配置，生成跨平台一致的 GPUI 启动选项。
///
/// 隔离根只接受绝对路径，使用 Test 存储、自定义应用目录与同环境插件绑定，并在创建
/// 任何隔离目录前校验 `--test-market` 快照与隔离根完全不重叠；快照通过
/// `MarketConfig::isolated_snapshot` 构造并注入 `LivePlugins::with_market`，该分支
/// 始终是 Test，不读取运行时环境变量公钥，也不会注入 Production。便携标记只在无隔离
/// 根时使用 `StoragePaths::under_root(Production, <exe_dir>/data)`，保持真实系统索引与
/// Production 权限绑定，并在启动平台前验证目录可写；普通安装版仍解析用户平台目录。
fn build_launcher_options(
    config: SessionConfig,
    hidden: bool,
    isolated_root: Option<String>,
    test_market: Option<String>,
    include_system_apps: bool,
    portable: Option<PortableContext>,
) -> Result<crate::launcher::LauncherStartOptions, String> {
    use std::sync::Arc;

    use runba_app_index::IndexConfig;
    use runba_infrastructure::{StorageEnvironment, StoragePaths};
    use runba_launcher_view::ThemeKind;
    use runba_plugin_center::MarketConfig;

    use crate::launcher::{LauncherStartOptions, LivePlugins, PluginIntegration};

    // 防御性再校验：即使绕过 CLI 直接调用，也绝不允许隔离测试市场或本机应用开关落入 Production。
    if test_market.is_some() && isolated_root.is_none() {
        return Err(
            "--test-market 必须同时搭配 --isolated-root；拒绝把隔离测试市场注入 Production 或正式数据"
                .to_owned(),
        );
    }
    if include_system_apps && isolated_root.is_none() {
        return Err(
            "--include-system-apps 必须同时搭配 --isolated-root；它仅在隔离 Test 环境中显式开启本机应用发现"
                .to_owned(),
        );
    }

    let (storage_paths, index_config, refresh_interval, integration): (
        StoragePaths,
        IndexConfig,
        Duration,
        Arc<dyn PluginIntegration>,
    ) = if let Some(root) = isolated_root.as_deref() {
        // 显式隔离根优先级高于便携标记：测试/验收永远使用 Test 存储与拒绝型系统绑定。
        let root_path = PathBuf::from(root);
        if !root_path.is_absolute() {
            return Err("隔离根目录必须是绝对路径".to_owned());
        }
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, &root_path).map_err(|error| {
                format!(
                    "无法解析隔离存储目录：{}；{}",
                    error.message(),
                    error.recovery().instruction()
                )
            })?;
        let isolated_market = if let Some(market_root) = test_market.as_deref() {
            let market_path = PathBuf::from(market_root);
            if !market_path.is_absolute() {
                return Err("隔离测试市场目录必须是绝对路径".to_owned());
            }
            // 在任何目录创建前拒绝重叠，确保缓存/插件写入不会污染测试市场快照或测试输入。
            ensure_isolated_paths_disjoint(&root_path, &market_path)?;
            let cache_dir = paths.cache_dir().join("plugin-center");
            let market = MarketConfig::isolated_snapshot(&cache_dir, &market_path).map_err(
                |error| {
                    format!(
                        "无法加载隔离测试市场（{}）：{}；请确认 --test-market 指向解包后的离线测试市场根目录（包含 catalog.json、catalog.json.minisig、public-key.txt 与 artifacts/），且与隔离根目录完全分离；隔离测试市场仅用于 Test 环境，不接受运行时环境变量注入生产公钥",
                        error.code,
                        error.message
                    )
                },
            )?;
            Some(market)
        } else {
            None
        };
        ensure_storage_dirs_writable(&paths, "隔离存储目录")?;
        let apps = root_path.join("apps");
        std::fs::create_dir_all(&apps).map_err(|error| {
            let hint = if error.kind() == std::io::ErrorKind::PermissionDenied {
                "权限不足或目录只读"
            } else {
                "无法创建"
            };
            format!(
                "无法创建隔离应用目录 {}（{hint}）：{error}；请检查隔离根写入权限或改用可写临时目录后重试",
                apps.display()
            )
        })?;
        let integration: Arc<dyn PluginIntegration> = match isolated_market {
            Some(market) => Arc::new(LivePlugins::with_market(market)),
            None => Arc::new(LivePlugins::for_environment(StorageEnvironment::Test)),
        };
        // 隔离默认保持只扫描 <隔离根>/apps 的 Test 边界；只有显式 --include-system-apps
        // 才启用当前平台标准系统应用来源，并保留 <隔离根>/apps 作为自定义来源兼容旧夹具。
        // 存储路径、插件/剪贴板拒绝绑定与离线测试市场都不改变，绝不进入 Production。
        let index_config = if include_system_apps {
            IndexConfig::default().with_custom_directory(apps)
        } else {
            IndexConfig::only_directories([apps])
        };
        let refresh_interval = if include_system_apps {
            Duration::from_secs(15)
        } else {
            Duration::from_millis(500)
        };
        (paths, index_config, refresh_interval, integration)
    } else if let Some(portable) = portable {
        // 便携分支保持 Production 环境、默认系统索引与真实权限绑定，仅把存储根放同级 data/。
        let portable_dir = portable.data_root.parent().ok_or_else(|| {
            format!(
                "无法确定便携目录 {} 的父目录；请检查便携路径后重试",
                portable.data_root.display()
            )
        })?;
        ensure_portable_tree_no_reparse(portable_dir, "便携目录")?;
        validate_portable_data_root(&portable.data_root)?;
        let paths = StoragePaths::under_root(StorageEnvironment::Production, &portable.data_root)
            .map_err(|error| {
            format!(
                "无法解析便携数据目录 {}：{}；{}",
                portable.data_root.display(),
                error.message(),
                error.recovery().instruction()
            )
        })?;
        ensure_storage_dirs_writable(&paths, "便携数据目录")?;
        validate_portable_storage_containment(&portable.data_root, &paths)?;
        let plugins = LivePlugins::for_environment(StorageEnvironment::Production);
        // 便携版绝不能把安装版 setup 当作升级路径，必须显式传递便携形态。
        plugins.configure_update_runtime(&config.profile, true);
        (
            paths,
            IndexConfig::default(),
            Duration::from_secs(15),
            Arc::new(plugins),
        )
    } else {
        let paths =
            StoragePaths::for_environment(StorageEnvironment::Production).map_err(|error| {
                format!(
                    "无法解析正式存储目录：{}；{}",
                    error.message(),
                    error.recovery().instruction()
                )
            })?;
        let plugins = LivePlugins::for_environment(StorageEnvironment::Production);
        // 安装版把实际 profile 交给有序退出交接 helper，确保退出请求命中同一实例。
        plugins.configure_update_runtime(&config.profile, false);
        (
            paths,
            IndexConfig::default(),
            Duration::from_secs(15),
            Arc::new(plugins),
        )
    };
    Ok(LauncherStartOptions {
        session: config,
        show_when_ready: !hidden,
        storage_paths,
        index_config,
        refresh_interval,
        theme: ThemeKind::Dark,
        integration,
    })
}

/// Windows 真实启动路径：转发已有实例、解析隔离/便携/正式路径并驱动 GPUI 会话。
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_start_windows(
    config: SessionConfig,
    hidden: bool,
    isolated_root: Option<String>,
    test_market: Option<String>,
    include_system_apps: bool,
    portable: Option<PortableContext>,
    shortcut_explicit: bool,
    initial_open_file: Option<PathBuf>,
) -> ExitCode {
    use crate::launcher::{LauncherRuntime, run_gui_session_with_shortcut_priority};

    // 冷启动探活只做一次零等待连接：无实例时立即继续，不能为不存在的命名管道
    // 轮询等待 1.2 秒；管道忙或并存竞争留给后续单实例锁与转发路径处理。
    let probe_request = initial_open_file
        .as_ref()
        .map(|path| SessionRequest::OpenFile(path.clone()))
        .unwrap_or(SessionRequest::Show);
    match runba_platform::windows::request_with_timeout(
        &config.profile,
        probe_request,
        Duration::ZERO,
    ) {
        Ok(status) => {
            if initial_open_file.is_some() {
                println!(
                    "Runba 已在运行（profile={}，pid={}），已转交打开插件包请求。",
                    status.profile, status.pid
                );
            } else {
                println!(
                    "Runba 已在运行（profile={}，pid={}），已转发显示请求。",
                    status.profile, status.pid
                );
            }
            return ExitCode::SUCCESS;
        }
        Err(RequestError::NotRunning) => {}
        Err(_) => {}
    }
    let options = match build_launcher_options(
        config.clone(),
        hidden,
        isolated_root,
        test_market,
        include_system_apps,
        portable,
    ) {
        Ok(options) => options,
        Err(error) => {
            report_message_error("storage", error);
            return ExitCode::FAILURE;
        }
    };
    let profile = config.profile.clone();
    let result = match initial_open_file.clone() {
        Some(path) => {
            LauncherRuntime::run_gui_session_with_open_file(options, shortcut_explicit, Some(path))
        }
        None => run_gui_session_with_shortcut_priority(options, shortcut_explicit),
    };
    match result {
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
            // 获取单实例锁时可能刚好与另一进程竞争；再尝试转发一次同类型请求。
            if error.contains("已有运行中的 Runba 实例") {
                let (request, label) = match initial_open_file.as_ref() {
                    Some(path) => (SessionRequest::OpenFile(path.clone()), "打开插件包请求"),
                    None => (SessionRequest::Show, "显示请求"),
                };
                if let Ok(status) = runba_platform::windows::request_with_timeout(
                    &profile,
                    request,
                    Duration::from_millis(1800),
                ) {
                    println!(
                        "Runba 已在运行（profile={}，pid={}），已转发{label}。",
                        status.profile, status.pid
                    );
                    return ExitCode::SUCCESS;
                }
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
#[allow(clippy::too_many_arguments)]
fn run_start_unix(
    config: SessionConfig,
    hidden: bool,
    isolated_root: Option<String>,
    test_market: Option<String>,
    include_system_apps: bool,
    portable: Option<PortableContext>,
    shortcut_explicit: bool,
    initial_open_file: Option<PathBuf>,
) -> ExitCode {
    use crate::launcher::{LauncherRuntime, run_gui_session_with_shortcut_priority};

    // macOS Finder 文档打开事件不能只假设 argv：无论本次是普通启动还是带路径启动，
    // 都尽早在 GUI 主循环前安装 odoc Apple Event 处理器。
    if let Err(error) = runba_platform::unix::prepare_open_file_events() {
        eprintln!("Runba：安装文件打开事件处理器失败：{error}");
    }
    // macOS 走会话锁内的 argv+Apple Event 合并转发，避免先转发 argv 时丢失
    // 已暂存的 Finder 打开事件；其他 Unix 先尝试轻量转发，无实例再冷启动。
    #[cfg(not(target_os = "macos"))]
    if let Some(path) = initial_open_file.as_ref()
        && let Err(error) = runba_platform::unix::request_open_file(&config.profile, path)
    {
        if !error.contains("没有运行中的 Runba 会话") {
            report_message_error("platform", error);
            return ExitCode::FAILURE;
        }
    } else if initial_open_file.is_some() {
        println!("Runba 已在运行，已转交打开插件包请求。");
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "macos")]
    let _ = &initial_open_file;

    let options = match build_launcher_options(
        config,
        hidden,
        isolated_root,
        test_market,
        include_system_apps,
        portable,
    ) {
        Ok(options) => options,
        Err(error) => {
            report_message_error("storage", error);
            return ExitCode::FAILURE;
        }
    };
    let result = match initial_open_file {
        Some(path) => {
            LauncherRuntime::run_gui_session_with_open_file(options, shortcut_explicit, Some(path))
        }
        None => run_gui_session_with_shortcut_priority(options, shortcut_explicit),
    };
    match result {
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
            if error.contains("已转发打开插件包请求") {
                println!("Runba 已在运行，已转交打开插件包请求。");
                return ExitCode::SUCCESS;
            }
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
///
/// profile 缺省时按可执行文件同级便携标记解析为便携默认 `portable` 或安装版
/// `default`，显式 `--profile` 原样保留；隔离默认实例使用独立 `isolated` profile，
/// 控制命令通过显式 `--profile isolated` 保持可用且不会误触安装版/便携版实例。
fn run_client_command(command: CliCommand, portable: Option<&PortableContext>) -> ExitCode {
    let scope = control_profile_scope(portable);
    match command {
        CliCommand::Toggle { profile } => {
            let profile = resolve_profile(profile.as_deref(), scope);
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
            let profile = resolve_profile(profile.as_deref(), scope);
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
            let profile = resolve_profile(profile.as_deref(), scope);
            #[cfg(windows)]
            {
                match runba_platform::windows::request(&profile, SessionRequest::Status) {
                    Ok(status) => print_status(&status),
                    Err(error) => report_client_error(error, &profile),
                }
            }
            #[cfg(not(windows))]
            {
                match runba_platform::unix::request_status(&profile) {
                    Ok(status) => print_status(&status),
                    Err(error) => {
                        report_message_error("platform", error);
                        ExitCode::FAILURE
                    }
                }
            }
        }
        CliCommand::Rebind { profile, shortcut } => {
            let profile = resolve_profile(profile.as_deref(), scope);
            #[cfg(windows)]
            {
                match runba_platform::windows::request(&profile, SessionRequest::Rebind(shortcut)) {
                    Ok(status) => print_status(&status),
                    Err(error) => report_client_error(error, &profile),
                }
            }
            #[cfg(not(windows))]
            {
                match runba_platform::unix::request_rebind(&profile, &shortcut) {
                    Ok(status) => print_status(&status),
                    Err(error) => {
                        report_message_error("platform", error);
                        ExitCode::FAILURE
                    }
                }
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
///
/// 仅非隔离启动与 IPC 控制命令检查便携标记；显式 `--isolated-root` 完全优先，
/// 不读取标记或便携数据（损坏标记/缺失标记提示都不能阻塞隔离启动），并使用独立
/// 的默认隔离 profile。`--version`/`--help`/`--smoke` 不依赖便携标记，即使程序目录
/// 不可写或标记异常也可用于诊断，且冒烟始终使用自身隔离临时目录。
pub fn run<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = String>,
{
    let args: Vec<String> = args.into_iter().collect();
    // 内部交接 helper 必须在便携检测、单实例锁与任何平台初始化之前独立完成。
    if args.first().map(String::as_str) == Some(UPDATE_HANDOFF_FLAG) {
        return run_update_handoff_command(&args);
    }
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
            shortcut_explicit,
            hidden,
            isolated_root,
            test_market,
            include_system_apps,
        } => {
            let has_isolated_root = isolated_root.is_some();
            let portable = if has_isolated_root {
                None
            } else {
                match detect_portable() {
                    Ok(portable) => portable,
                    Err(message) => {
                        report_message_error("cli", message);
                        return ExitCode::FAILURE;
                    }
                }
            };
            let (profile, portable) =
                resolve_start_context(profile.as_deref(), has_isolated_root, portable);
            run_start(
                profile,
                shortcut,
                shortcut_explicit,
                hidden,
                isolated_root,
                test_market,
                include_system_apps,
                portable,
                None,
            )
        }
        CliCommand::OpenFile {
            path,
            profile,
            shortcut,
            shortcut_explicit,
            hidden,
            isolated_root,
            test_market,
            include_system_apps,
        } => {
            let path = match runba_platform::validate_open_file_path(Path::new(&path)) {
                Ok(path) => path,
                Err(message) => {
                    report_message_error("cli", format!("无法打开插件包：{message}"));
                    return ExitCode::FAILURE;
                }
            };
            let has_isolated_root = isolated_root.is_some();
            let portable = if has_isolated_root {
                None
            } else {
                match detect_portable() {
                    Ok(portable) => portable,
                    Err(message) => {
                        report_message_error("cli", message);
                        return ExitCode::FAILURE;
                    }
                }
            };
            let (profile, portable) =
                resolve_start_context(profile.as_deref(), has_isolated_root, portable);
            run_start(
                profile,
                shortcut,
                shortcut_explicit,
                hidden,
                isolated_root,
                test_market,
                include_system_apps,
                portable,
                Some(path),
            )
        }
        other => {
            let portable = match detect_portable() {
                Ok(portable) => portable,
                Err(message) => {
                    report_message_error("cli", message);
                    return ExitCode::FAILURE;
                }
            };
            run_client_command(other, portable.as_ref())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use crate::launcher::PluginIntegration;
    use runba_infrastructure::{
        IsolatedWorkspace, LogConfig, SqliteConfig, StorageEnvironment, StoragePaths,
        StorageService,
    };

    /// 测试工作区包装：在系统临时目录创建唯一目录，并在测试结束或 panic 时清理。
    struct TestWorkspace {
        inner: Option<IsolatedWorkspace>,
        root: PathBuf,
    }

    impl TestWorkspace {
        /// 创建唯一隔离目录，避免单元测试接触正式数据目录或彼此冲突。
        fn new(label: &str) -> Self {
            let inner = IsolatedWorkspace::create(label).expect("创建测试工作区");
            let root = inner.root().to_path_buf();
            Self {
                inner: Some(inner),
                root,
            }
        }

        /// 返回测试隔离根路径。
        fn root(&self) -> &Path {
            &self.root
        }
    }

    impl Drop for TestWorkspace {
        /// 销毁时尽力清理临时目录，失败不掩盖测试断言。
        fn drop(&mut self) {
            if let Some(mut inner) = self.inner.take() {
                let _ = inner.cleanup();
            }
        }
    }

    /// 测试参数构造辅助，统一将字面量转换为 String 列表。
    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    /// 写入只满足布局检查的最小离线测试市场快照（测试公钥只存在于临时目录）。
    ///
    /// 这里不调用 refresh_catalog，因此目录/签名内容只需满足 `isolated_snapshot` 的
    /// 文件存在与公钥解析检查；真实签名和六包流程由 P24k 专属回归验证。
    fn write_minimal_snapshot(root: &Path) {
        fs::create_dir_all(root.join("artifacts")).expect("创建快照 artifacts 目录");
        fs::write(root.join("catalog.json"), b"{}").expect("写入测试 catalog");
        fs::write(root.join("catalog.json.minisig"), b"test-signature").expect("写入测试签名");
        fs::write(
            root.join("public-key.txt"),
            "untrusted comment: Runba test key\nRWR5+zjvQU6+1VycbfJhycuEBHV3aq782US0BTKPqyj5s6le9ASQ096E\n",
        )
        .expect("写入测试公钥");
    }

    /// 以临时隔离根和最小快照构造启动选项，供测试市场接线断言。
    fn isolated_market_options(
        workspace: &TestWorkspace,
        isolated_root: &Path,
        snapshot: &Path,
    ) -> Result<crate::launcher::LauncherStartOptions, String> {
        let config = build_session_config(
            "p24h-test-market".to_owned(),
            DEFAULT_SHORTCUT.to_owned(),
            true,
        );
        build_launcher_options(
            config,
            true,
            Some(isolated_root.to_string_lossy().into_owned()),
            Some(snapshot.to_string_lossy().into_owned()),
            false,
            None,
        )
        .map_err(|error| format!("{error}（工作区：{}）", workspace.root().display()))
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

    /// 无参数和省略 start 的选项都启动平台会话，profile 留待运行时按便携标记解析。
    #[test]
    fn parses_default_and_start_options() {
        assert_eq!(
            parse_args(&args(&[])).unwrap(),
            CliCommand::Start {
                profile: None,
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                shortcut_explicit: false,
                hidden: false,
                isolated_root: None,
                test_market: None,
                include_system_apps: false,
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
                profile: Some("dev".to_owned()),
                shortcut: "Ctrl+Alt+Space".to_owned(),
                shortcut_explicit: true,
                hidden: true,
                isolated_root: Some(absolute_root.to_owned()),
                test_market: None,
                include_system_apps: false,
            }
        );
        assert_eq!(
            parse_args(&args(&["--profile", "test"])).unwrap(),
            CliCommand::Start {
                profile: Some("test".to_owned()),
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                shortcut_explicit: false,
                hidden: false,
                isolated_root: None,
                test_market: None,
                include_system_apps: false,
            }
        );
        // 显式 `--shortcut Alt+Space` 也必须保留“显式指定”标记，避免与默认值混淆后
        // 被持久化设置覆盖；省略 shortcut 的启动才是非显式默认。
        assert_eq!(
            parse_args(&args(&[
                "start",
                "--profile",
                "test",
                "--shortcut",
                "Alt+Space"
            ]))
            .unwrap(),
            CliCommand::Start {
                profile: Some("test".to_owned()),
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                shortcut_explicit: true,
                hidden: false,
                isolated_root: None,
                test_market: None,
                include_system_apps: false,
            }
        );
        assert!(parse_args(&args(&["start", "--isolated-root", "relative/path"])).is_err());
        assert_eq!(
            parse_args(&args(&[
                "start",
                "--profile",
                "dev",
                "--isolated-root",
                absolute_root,
                "--include-system-apps",
            ]))
            .unwrap(),
            CliCommand::Start {
                profile: Some("dev".to_owned()),
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                shortcut_explicit: false,
                hidden: false,
                isolated_root: Some(absolute_root.to_owned()),
                test_market: None,
                include_system_apps: true,
            }
        );
        let missing_isolated = parse_args(&args(&["start", "--include-system-apps"]))
            .expect_err("本机应用开关必须搭配隔离根");
        assert!(
            missing_isolated.contains("--isolated-root"),
            "{missing_isolated}"
        );
        assert!(
            parse_args(&args(&[
                "start",
                "--isolated-root",
                absolute_root,
                "--include-system-apps",
                "--include-system-apps",
            ]))
            .is_err(),
            "重复指定应拒绝"
        );
    }

    /// 客户端命令只接受自身允许选项；重复、缺值和未知参数必须拒绝。
    #[test]
    fn parses_client_commands_and_rejects_bad_options() {
        assert_eq!(
            parse_args(&args(&["toggle", "--profile", "dev"])).unwrap(),
            CliCommand::Toggle {
                profile: Some("dev".to_owned())
            }
        );
        assert_eq!(
            parse_args(&args(&["quit"])).unwrap(),
            CliCommand::Quit { profile: None }
        );
        assert_eq!(
            parse_args(&args(&["status", "--profile=dev"])).unwrap(),
            CliCommand::Status {
                profile: Some("dev".to_owned())
            }
        );
        assert_eq!(
            parse_args(&args(&["rebind", "Ctrl+Alt+Space", "--profile", "dev"])).unwrap(),
            CliCommand::Rebind {
                profile: Some("dev".to_owned()),
                shortcut: "Ctrl+Alt+Space".to_owned()
            }
        );
        for bad in [
            args(&["rebind"]),
            args(&["toggle", "--hidden"]),
            args(&["toggle", "--isolated-root", "C:\\tmp"]),
            args(&["toggle", "--test-market", "C:\\tmp"]),
            args(&["toggle", "--include-system-apps"]),
            args(&["toggle", "--profile"]),
            args(&["toggle", "--profile", "a", "--profile", "b"]),
            args(&["status", "extra"]),
            args(&["unknown"]),
            args(&["--version", "extra"]),
        ] {
            assert!(parse_args(&bad).is_err(), "应拒绝 {bad:?}");
        }
    }

    /// `runba <path>` 只接受单个绝对 `.runba` 路径，支持空格中文并拒绝相对路径/错误后缀/过长/多路径。
    #[test]
    fn parses_open_file_command_and_rejects_bad_paths() {
        let absolute_pkg = if cfg!(windows) {
            r"C:\temp\插件 包.runba"
        } else {
            "/tmp/插件 包.runba"
        };
        let absolute_root = if cfg!(windows) {
            r"C:\runba-open-root"
        } else {
            "/tmp/runba-open-root"
        };
        assert_eq!(
            parse_args(&args(&[absolute_pkg])).unwrap(),
            CliCommand::OpenFile {
                path: absolute_pkg.to_owned(),
                profile: None,
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                shortcut_explicit: false,
                hidden: false,
                isolated_root: None,
                test_market: None,
                include_system_apps: false,
            }
        );
        assert_eq!(
            parse_args(&args(&[
                absolute_pkg,
                "--profile",
                "dev",
                "--isolated-root",
                absolute_root,
                "--include-system-apps",
                "--hidden",
            ]))
            .unwrap(),
            CliCommand::OpenFile {
                path: absolute_pkg.to_owned(),
                profile: Some("dev".to_owned()),
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                shortcut_explicit: false,
                hidden: true,
                isolated_root: Some(absolute_root.to_owned()),
                test_market: None,
                include_system_apps: true,
            }
        );
        let wrong_suffix = if cfg!(windows) {
            r"C:\temp\插件.zip"
        } else {
            "/tmp/插件.zip"
        };
        let long_pkg = format!(
            "{absolute_pkg}{}",
            "a".repeat(runba_platform::MAX_OPEN_FILE_PATH_BYTES)
        );
        let control_pkg = format!("{absolute_pkg}\n");
        for bad in [
            args(&["relative.runba"]),
            args(&[wrong_suffix]),
            args(&[absolute_pkg, absolute_pkg]),
            args(&[long_pkg.as_str()]),
            args(&[control_pkg.as_str()]),
            args(&[absolute_pkg, "--unknown"]),
        ] {
            assert!(parse_args(&bad).is_err(), "应拒绝 {bad:?}");
        }
    }

    /// 失效路径在进入任何平台/隔离初始化前拒绝，且不创建隔离根或生产目录。
    #[test]
    fn open_file_rejects_stale_path_before_isolated_initialization() {
        let workspace = TestWorkspace::new("open-file-stale-cli");
        let missing = workspace.root().join("不存在.runba");
        let isolated_root = workspace.root().join("isolated-root");
        let code = run(args(&[
            missing.to_string_lossy().as_ref(),
            "--isolated-root",
            isolated_root.to_string_lossy().as_ref(),
            "--profile",
            "open-stale-isolated",
        ]));
        assert_ne!(code, ExitCode::SUCCESS);
        assert!(
            !isolated_root.exists(),
            "失效路径不得在平台初始化前创建隔离根"
        );
    }

    /// `--test-market` 只允许搭配显式绝对隔离根与独立非默认 profile，且两个启动入口规则一致。
    #[test]
    fn test_market_cli_requires_isolated_root_and_independent_profile() {
        let iso = if cfg!(windows) {
            "C:\\runba-isolated-root"
        } else {
            "/tmp/runba-isolated-root"
        };
        let market = if cfg!(windows) {
            "C:\\runba-test-market"
        } else {
            "/tmp/runba-test-market"
        };
        let parsed = parse_args(&args(&[
            "start",
            "--profile",
            "p24h-test",
            "--isolated-root",
            iso,
            "--test-market",
            market,
            "--hidden",
        ]))
        .expect("应接受完整隔离测试市场参数");
        assert_eq!(
            parsed,
            CliCommand::Start {
                profile: Some("p24h-test".to_owned()),
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                shortcut_explicit: false,
                hidden: true,
                isolated_root: Some(iso.to_owned()),
                test_market: Some(market.to_owned()),
                include_system_apps: false,
            }
        );
        assert_eq!(
            parse_args(&args(&[
                "--profile",
                "p24h-direct",
                "--isolated-root",
                iso,
                "--test-market",
                market,
            ]))
            .expect("省略 start 的同一组合也应接受"),
            CliCommand::Start {
                profile: Some("p24h-direct".to_owned()),
                shortcut: DEFAULT_SHORTCUT.to_owned(),
                shortcut_explicit: false,
                hidden: false,
                isolated_root: Some(iso.to_owned()),
                test_market: Some(market.to_owned()),
                include_system_apps: false,
            }
        );
        let cases = [
            (
                args(&["start", "--profile", "p24h", "--test-market", market]),
                "--isolated-root",
            ),
            (
                args(&["start", "--isolated-root", iso, "--test-market", market]),
                "--profile",
            ),
            (
                args(&[
                    "start",
                    "--profile",
                    DEFAULT_PROFILE,
                    "--isolated-root",
                    iso,
                    "--test-market",
                    market,
                ]),
                "独立 profile",
            ),
            (
                args(&[
                    "start",
                    "--profile",
                    PORTABLE_DEFAULT_PROFILE,
                    "--isolated-root",
                    iso,
                    "--test-market",
                    market,
                ]),
                "独立 profile",
            ),
            (
                args(&[
                    "start",
                    "--profile",
                    ISOLATED_DEFAULT_PROFILE,
                    "--isolated-root",
                    iso,
                    "--test-market",
                    market,
                ]),
                "独立 profile",
            ),
            (
                args(&[
                    "start",
                    "--profile",
                    "p24h",
                    "--isolated-root",
                    iso,
                    "--test-market",
                    "relative-market",
                ]),
                "绝对路径",
            ),
            (
                args(&[
                    "start",
                    "--profile",
                    "p24h",
                    "--isolated-root",
                    iso,
                    "--test-market",
                    market,
                    "--test-market",
                    market,
                ]),
                "重复指定",
            ),
        ];
        for (bad, needle) in cases {
            let error = parse_args(&bad).expect_err("应拒绝非法测试市场组合");
            assert!(error.contains(needle), "错误 {error} 缺少 {needle}");
        }
    }

    /// 便携标记只接受空普通文件；默认 profile 独立于安装版，显式 profile 原样保留。
    #[test]
    fn portable_marker_and_profile_resolution() {
        let workspace = TestWorkspace::new("p24h-portable-unit");
        let app_dir = workspace.root().join("portable app");
        fs::create_dir_all(&app_dir).expect("创建模拟便携目录");
        let exe_path = app_dir.join(if cfg!(windows) { "runba.exe" } else { "runba" });

        assert_eq!(
            detect_portable_for_exe(&exe_path).expect("无标记应成功"),
            None
        );
        let marker = app_dir.join(PORTABLE_MARKER_NAME);
        fs::write(&marker, b"x").expect("写入非空标记");
        let error = detect_portable_for_exe(&exe_path).expect_err("非空标记必须拒绝");
        assert!(error.contains("Runba.portable"), "{error}");
        assert!(error.contains("普通空文件"), "{error}");

        fs::write(&marker, b"").expect("写入空标记");
        let portable = detect_portable_for_exe(&exe_path)
            .expect("空普通文件标记应被接受")
            .expect("应得到便携上下文");
        assert_eq!(portable.data_root, app_dir.join("data"));
        assert_eq!(
            resolve_profile(None, ProfileScope::Portable),
            PORTABLE_DEFAULT_PROFILE
        );
        assert_eq!(
            resolve_profile(None, ProfileScope::Installed),
            DEFAULT_PROFILE
        );
        assert_eq!(
            resolve_profile(None, ProfileScope::Isolated),
            ISOLATED_DEFAULT_PROFILE
        );
        assert_ne!(ISOLATED_DEFAULT_PROFILE, DEFAULT_PROFILE);
        assert_ne!(ISOLATED_DEFAULT_PROFILE, PORTABLE_DEFAULT_PROFILE);
        assert_eq!(
            resolve_profile(Some("manual"), ProfileScope::Portable),
            "manual"
        );
        assert_eq!(
            resolve_profile(Some("manual"), ProfileScope::Isolated),
            "manual"
        );

        fs::remove_file(&marker).expect("移除标记文件");
        fs::create_dir(&marker).expect("创建同名目录");
        let error = detect_portable_for_exe(&exe_path).expect_err("目录标记必须拒绝");
        assert!(error.contains("普通空文件"), "{error}");
    }

    /// 显式隔离根必须完全覆盖便携标记与默认 IPC：默认 profile 使用独立 isolated。
    #[test]
    fn isolated_start_context_overrides_portable_marker_and_default_ipc() {
        let portable = PortableContext {
            data_root: PathBuf::from("portable-data-root"),
        };
        let (profile, context) = resolve_start_context(None, true, Some(portable.clone()));
        assert_eq!(profile, ISOLATED_DEFAULT_PROFILE);
        assert!(context.is_none(), "隔离启动必须丢弃便携上下文");
        assert_ne!(profile, DEFAULT_PROFILE);
        assert_ne!(profile, PORTABLE_DEFAULT_PROFILE);

        let (explicit, context) =
            resolve_start_context(Some("manual"), true, Some(portable.clone()));
        assert_eq!(explicit, "manual");
        assert!(context.is_none());

        let (portable_profile, context) = resolve_start_context(None, false, Some(portable));
        assert_eq!(portable_profile, PORTABLE_DEFAULT_PROFILE);
        assert!(context.is_some());
        let (installed_profile, context) = resolve_start_context(None, false, None);
        assert_eq!(installed_profile, DEFAULT_PROFILE);
        assert!(context.is_none());
    }

    /// 丢失 Runba.portable 但已有便携数据时必须失败关闭并提示恢复，不得静默写正式目录。
    #[test]
    fn missing_marker_with_existing_portable_data_requires_recovery() {
        let workspace = TestWorkspace::new("p24h-missing-marker");
        let app_dir = workspace.root().join("missing-marker-app");
        let existing_data = app_dir.join("data").join("runba-production").join("data");
        fs::create_dir_all(&existing_data).expect("创建已有便携数据目录");
        let marker_file = existing_data.join("runba.sqlite3");
        fs::write(&marker_file, b"existing-portable-data").expect("写入已有便携数据哨兵");
        let exe_path = app_dir.join("runba.exe");
        let error = detect_portable_for_exe(&exe_path).expect_err("缺标记但已有数据必须失败");
        assert!(error.contains("Runba.portable"), "{error}");
        assert!(error.contains("便携数据"), "{error}");
        assert!(error.contains("恢复"), "{error}");
        assert_eq!(fs::read(&marker_file).unwrap(), b"existing-portable-data");
        assert!(
            !app_dir.join(PORTABLE_MARKER_NAME).exists(),
            "报错不得自动创建或修改标记"
        );

        fs::write(app_dir.join(PORTABLE_MARKER_NAME), b"").expect("恢复空便携标记");
        let recovered = detect_portable_for_exe(&exe_path)
            .expect("恢复标记后应成功")
            .expect("应得到便携上下文");
        assert_eq!(recovered.data_root, app_dir.join("data"));

        let legacy_app = workspace.root().join("legacy-wrapper-app");
        fs::create_dir_all(legacy_app.join("data").join("Roaming").join("Runba"))
            .expect("创建旧包装布局便携数据");
        let legacy_error = detect_portable_for_exe(&legacy_app.join("runba.exe"))
            .expect_err("旧布局缺标记也必须失败关闭");
        assert!(legacy_error.contains("便携数据"), "{legacy_error}");
    }

    /// Windows 临时目录联接构造辅助；只写入测试隔离根，不触碰系统目录。
    #[cfg(windows)]
    fn create_test_junction(link: &Path, target: &Path) -> std::io::Result<()> {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other("mklink /J 创建临时目录联接失败"))
        }
    }

    /// 便携目录本身、数据根及嵌套子目录出现目录联接时必须拒绝且不能写入联接目标。
    #[cfg(windows)]
    #[test]
    fn portable_tree_rejects_reparse_point_junctions() {
        let workspace = TestWorkspace::new("p24h-junction-unit");
        let outside = workspace.root().join("outside-target");
        fs::create_dir_all(&outside).expect("创建联接目标哨兵目录");
        let outside_sentinel = outside.join("sentinel.txt");
        fs::write(&outside_sentinel, b"keep").expect("写入联接目标哨兵");

        let app_dir = workspace.root().join("junction-app");
        fs::create_dir_all(app_dir.join("data").join("runba-production"))
            .expect("创建便携数据父目录");
        fs::write(app_dir.join(PORTABLE_MARKER_NAME), b"").expect("写入空便携标记");
        let data_link = app_dir.join("data").join("runba-production").join("data");
        create_test_junction(&data_link, &outside).expect("创建数据目录联接");
        let error = detect_portable_for_exe(&app_dir.join("runba.exe"))
            .expect_err("便携数据根联接必须拒绝");
        assert!(
            error.contains("重解析点") || error.contains("符号链接"),
            "{error}"
        );
        assert_eq!(fs::read(&outside_sentinel).unwrap(), b"keep");
        assert_eq!(
            fs::read_dir(&outside).expect("读取联接目标目录").count(),
            1,
            "拒绝联接时不得向目标写入任何文件"
        );
        let _ = fs::remove_dir(&data_link);

        let nested_app = workspace.root().join("junction-nested-app");
        let nested_parent = nested_app
            .join("data")
            .join("runba-production")
            .join("data");
        fs::create_dir_all(&nested_parent).expect("创建嵌套便携数据父目录");
        fs::write(nested_app.join(PORTABLE_MARKER_NAME), b"").expect("写入空便携标记");
        let plugins_link = nested_parent.join("plugins");
        create_test_junction(&plugins_link, &outside).expect("创建嵌套子目录联接");
        let nested_error = detect_portable_for_exe(&nested_app.join("runba.exe"))
            .expect_err("便携子目录联接必须拒绝");
        assert!(
            nested_error.contains("重解析点") || nested_error.contains("符号链接"),
            "{nested_error}"
        );
        assert_eq!(fs::read(&outside_sentinel).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&outside).expect("读取联接目标目录").count(), 1);
        let _ = fs::remove_dir(&plugins_link);

        let real_app = workspace.root().join("real-portable-app");
        fs::create_dir_all(&real_app).expect("创建真实便携目录");
        fs::write(real_app.join(PORTABLE_MARKER_NAME), b"").expect("写入空便携标记");
        let linked_app = workspace.root().join("linked-portable-app");
        create_test_junction(&linked_app, &real_app).expect("创建便携根目录联接");
        let root_error = detect_portable_for_exe(&linked_app.join("runba.exe"))
            .expect_err("便携目录本身是联接必须拒绝");
        assert!(
            root_error.contains("重解析点") || root_error.contains("符号链接"),
            "{root_error}"
        );
        let _ = fs::remove_dir(&linked_app);
    }

    /// 直接构造隔离选项时也必须忽略携带的便携上下文，仅写 Test 隔离根且不创建便携目录。
    #[test]
    fn isolated_options_ignore_portable_context() {
        let workspace = TestWorkspace::new("p24h-isolated-priority");
        let isolated_root = workspace.root().join("isolated-priority-root");
        let portable_root = workspace.root().join("portable-should-not-exist");
        let config = build_session_config(
            resolve_profile(None, ProfileScope::Isolated),
            DEFAULT_SHORTCUT.to_owned(),
            true,
        );
        assert_eq!(config.profile, ISOLATED_DEFAULT_PROFILE);
        let options = build_launcher_options(
            config,
            true,
            Some(isolated_root.to_string_lossy().into_owned()),
            None,
            false,
            Some(PortableContext {
                data_root: portable_root.clone(),
            }),
        )
        .expect("隔离根应完全优先于便携上下文");
        assert_eq!(
            options.storage_paths.environment(),
            StorageEnvironment::Test
        );
        assert!(options.storage_paths.data_dir().starts_with(&isolated_root));
        assert!(!portable_root.exists(), "隔离启动不得创建便携数据根");
    }

    /// 便携启动使用 Production 环境与 `<exe>/data` 下的 under_root 布局，保持真实系统索引。
    #[test]
    fn portable_options_use_production_storage_under_sibling_data() {
        let workspace = TestWorkspace::new("p24h-portable-options");
        let app_dir = workspace.root().join("portable-app");
        fs::create_dir_all(&app_dir).expect("创建模拟便携目录");
        let exe_path = app_dir.join("runba.exe");
        fs::write(app_dir.join(PORTABLE_MARKER_NAME), b"").expect("写入空便携标记");
        let portable = detect_portable_for_exe(&exe_path)
            .expect("检测便携标记")
            .expect("便携上下文");
        let config = build_session_config(
            resolve_profile(None, ProfileScope::Portable),
            DEFAULT_SHORTCUT.to_owned(),
            true,
        );
        assert_eq!(config.profile, PORTABLE_DEFAULT_PROFILE);
        let options = build_launcher_options(config, true, None, None, false, Some(portable))
            .expect("构建便携启动选项");
        let live = options
            .integration
            .as_live_plugins()
            .expect("便携接线应为 LivePlugins");
        assert!(
            live.update_portable(),
            "便携分支必须把便携形态传入更新运行时"
        );
        assert_eq!(live.update_profile(), PORTABLE_DEFAULT_PROFILE);
        let expected =
            StoragePaths::under_root(StorageEnvironment::Production, &app_dir.join("data"))
                .expect("期望便携路径");
        assert_eq!(options.storage_paths, expected);
        assert_eq!(
            options.storage_paths.environment(),
            StorageEnvironment::Production
        );
        assert!(
            options
                .storage_paths
                .config_dir()
                .starts_with(app_dir.join("data"))
        );
        assert!(
            options
                .storage_paths
                .data_dir()
                .ends_with(Path::new("runba-production/data"))
        );
        assert!(!app_dir.join("data").join("runba-test").exists());
        assert_eq!(
            options.index_config,
            runba_app_index::IndexConfig::default()
        );
        assert!(options.index_config.includes_system_sources());
        assert!(options.index_config.custom_directories().is_empty());
        assert_eq!(options.refresh_interval, Duration::from_secs(15));
        assert!(options.integration.as_live_plugins().is_some());
    }

    /// 便携数据路径被文件占用时必须在启动平台前给出明确错误；只读错误说明保留权限与路径语义。
    #[test]
    fn portable_storage_errors_are_explicit_before_platform_start() {
        let workspace = TestWorkspace::new("p24h-portable-error");
        let app_dir = workspace.root().join("portable-blocked");
        fs::create_dir_all(&app_dir).expect("创建模拟便携目录");
        let exe_path = app_dir.join("runba.exe");
        fs::write(app_dir.join(PORTABLE_MARKER_NAME), b"").expect("写入空便携标记");
        fs::write(app_dir.join("data"), b"blocked").expect("用普通文件阻塞 data 目录");
        let portable = detect_portable_for_exe(&exe_path)
            .expect("检测便携标记")
            .expect("便携上下文");
        let config =
            build_session_config("p24h-blocked".to_owned(), DEFAULT_SHORTCUT.to_owned(), true);
        let error = build_launcher_options(config, true, None, None, false, Some(portable))
            .err()
            .expect("data 被文件占用应失败");
        assert!(error.contains("便携数据目录"), "{error}");
        assert!(
            error.contains("恢复") || error.contains("权限") || error.contains("检查"),
            "{error}"
        );

        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let text = describe_storage_write_failure(
            "便携数据目录的数据目录",
            Path::new(r"C:\portable\data\runba-production\data"),
            &denied,
        );
        assert!(text.contains("只读") || text.contains("权限不足"), "{text}");
        assert!(text.contains("可写位置"), "{text}");
        assert!(text.contains("runba-production"), "{text}");
    }

    /// 测试市场通过 isolated_snapshot 注入 with_market，配置来源必须是本地快照且走 Test 布局。
    #[test]
    fn test_market_options_use_isolated_snapshot_and_test_environment() {
        let workspace = TestWorkspace::new("p24h-test-market-options");
        let snapshot = workspace.root().join("snapshot");
        write_minimal_snapshot(&snapshot);
        let isolated_root = workspace.root().join("isolated-root");
        let options = isolated_market_options(&workspace, &isolated_root, &snapshot)
            .expect("应能构建隔离测试市场启动选项");
        assert_eq!(
            options.storage_paths.environment(),
            StorageEnvironment::Test
        );
        assert_eq!(
            options.storage_paths,
            StoragePaths::under_root(StorageEnvironment::Test, &isolated_root)
                .expect("期望隔离测试路径")
        );
        assert!(options.storage_paths.data_dir().starts_with(&isolated_root));
        assert_eq!(
            options.index_config,
            runba_app_index::IndexConfig::only_directories([isolated_root.join("apps")])
        );
        assert!(!options.index_config.includes_system_sources());
        assert_eq!(options.refresh_interval, Duration::from_millis(500));

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("创建测试 Tokio 运行时");
        let handle = runtime.handle().clone();
        let storage = StorageService::open_blocking(
            handle.clone(),
            options.storage_paths.clone(),
            SqliteConfig::default(),
            LogConfig::default(),
        )
        .expect("打开隔离存储服务");
        let live = options
            .integration
            .as_live_plugins()
            .expect("集成层应为真实 LivePlugins");
        live.initialize_services(handle, storage, options.storage_paths.clone())
            .expect("初始化隔离插件组合");
        {
            let backend = live.center_backend().expect("插件中心后台已打开");
            let status = backend.market_status();
            assert!(status.configured, "隔离快照市场应已配置");
            assert_eq!(status.source_url.as_deref(), Some("snapshot.runba.invalid"));
        }
        live.shutdown();
        drop(options);
        runtime.shutdown_timeout(Duration::from_millis(200));
    }

    /// 隔离根与快照重叠或布局缺失时在创建任何隔离目录前失败，避免污染测试输入或正式目录。
    #[test]
    fn test_market_rejects_invalid_snapshot_and_overlapping_isolated_root() {
        let workspace = TestWorkspace::new("p24h-test-market-reject");
        let missing_snapshot = workspace.root().join("missing-snapshot");
        let isolated_root = workspace.root().join("isolated-root");
        let error = isolated_market_options(&workspace, &isolated_root, &missing_snapshot)
            .err()
            .expect("缺少快照布局必须拒绝");
        assert!(error.contains("隔离测试市场"), "{error}");
        assert!(error.contains("snapshot-invalid"), "{error}");
        assert!(!isolated_root.exists(), "失败前不应创建隔离根");

        let overlap_root = workspace.root().join("overlap-root");
        let nested_snapshot = overlap_root.join("snapshot");
        write_minimal_snapshot(&nested_snapshot);
        let error = isolated_market_options(&workspace, &overlap_root, &nested_snapshot)
            .err()
            .expect("隔离根包含快照必须拒绝");
        assert!(error.contains("不得相同或互相嵌套"), "{error}");
        assert!(!overlap_root.join("runba-test").exists());
        assert!(nested_snapshot.join("catalog.json").is_file());

        let config = build_session_config(
            "p24h-test-market".to_owned(),
            DEFAULT_SHORTCUT.to_owned(),
            true,
        );
        let direct = build_launcher_options(
            config.clone(),
            true,
            None,
            Some(nested_snapshot.to_string_lossy().into_owned()),
            false,
            None,
        )
        .err()
        .expect("缺少隔离根时直接调用也不得进入 Production");
        assert!(direct.contains("--isolated-root"), "{direct}");
        let direct_local = build_launcher_options(config, true, None, None, true, None)
            .err()
            .expect("缺少隔离根时本机应用开关也不得进入 Production");
        assert!(direct_local.contains("--isolated-root"), "{direct_local}");
    }

    /// 显式开启本机系统应用发现时仍必须保持隔离根 Test 存储与离线测试市场绑定，
    /// 只把索引来源改为标准系统来源加隔离 apps，刷新周期回到常规 15 秒。
    #[test]
    fn isolated_include_system_apps_keeps_test_environment_and_local_discovery() {
        let workspace = TestWorkspace::new("p25search-isolated-system-apps");
        let snapshot = workspace.root().join("snapshot");
        write_minimal_snapshot(&snapshot);
        let isolated_root = workspace.root().join("isolated-root");
        let config = build_session_config(
            "runba-preview".to_owned(),
            DEFAULT_SHORTCUT.to_owned(),
            false,
        );
        let options = build_launcher_options(
            config,
            false,
            Some(isolated_root.to_string_lossy().into_owned()),
            Some(snapshot.to_string_lossy().into_owned()),
            true,
            None,
        )
        .expect("应能构建显式本机应用发现的隔离选项");
        assert_eq!(
            options.storage_paths.environment(),
            StorageEnvironment::Test
        );
        assert!(options.storage_paths.data_dir().starts_with(&isolated_root));
        assert!(options.index_config.includes_system_sources());
        assert_eq!(
            options.index_config.custom_directories(),
            &[isolated_root.join("apps")]
        );
        assert_eq!(options.refresh_interval, Duration::from_secs(15));
        let live = options
            .integration
            .as_live_plugins()
            .expect("隔离组合仍应为 Test LivePlugins");
        live.shutdown();
        drop(options);
    }

    /// 生成当前宿主平台允许的测试安装包文件名，避免跨平台单测因扩展名类型不符失败。
    fn handoff_test_filename() -> String {
        let extension = if cfg!(windows) {
            "exe"
        } else if cfg!(target_os = "macos") {
            "dmg"
        } else {
            "deb"
        };
        format!("Runba-2.0.0-candidate.{extension}")
    }

    /// 内部交接协议必须从匿名管道往返一致，并拒绝命令行参数、任意路径/版本与非法字段。
    #[test]
    fn update_handoff_protocol_round_trips_and_rejects_cli_or_invalid_fields() {
        let filename = handoff_test_filename();
        let request = UpdateHandoffRequest {
            version: "2.0.0".to_owned(),
            filename: filename.clone(),
            size: 7,
            sha256: "a".repeat(64),
        };
        let encoded = encode_update_handoff_request(&request);
        let decoded = read_update_handoff_request(&mut encoded.as_bytes()).expect("协议应往返成功");
        assert_eq!(decoded, request);

        // helper 仅允许单个内部标志，绝不从命令行接受路径、摘要或 profile。
        assert_ne!(
            run_update_handoff_command(&[
                UPDATE_HANDOFF_FLAG.to_owned(),
                "--installer".to_owned(),
                "C:\\evil.exe".to_owned(),
            ]),
            ExitCode::SUCCESS
        );
        assert_ne!(
            run_update_handoff_command(&[UPDATE_HANDOFF_FLAG.to_owned(), "default".to_owned()]),
            ExitCode::SUCCESS
        );

        for (label, bad) in [
            ("错误魔数", encoded.replace(HANDOFF_PROTOCOL_MAGIC, "other")),
            ("缺少结束", encoded.replace("end\n", "")),
            ("非规范大小", encoded.replace("size=7", "size=07")),
            (
                "大写摘要",
                encoded.replace(&"a".repeat(64), &"A".repeat(64)),
            ),
            (
                "版本穿越",
                encoded.replace("version=2.0.0", "version=../2.0.0"),
            ),
            (
                "文件名穿越",
                encoded.replace(&format!("filename={filename}"), "filename=../evil.exe"),
            ),
            ("非法扩展名", encoded.replace(&filename, "Runba-setup.sh")),
            (
                "额外字段",
                encoded.replace("end\n", "profile=default\nend\n"),
            ),
        ] {
            assert!(
                read_update_handoff_request(&mut bad.as_bytes()).is_err(),
                "{label} 应拒绝"
            );
        }
    }

    /// 安装交接后缀白名单必须只接受生产安装版格式（Windows .exe / macOS .dmg / Linux .deb），
    /// 与更新清单 v1 的 TargetPlatform::allows_file_name 及 Node 发布侧 TARGETS 保持一致。
    #[test]
    fn installer_handoff_extension_contract_matches_installer_only_contract() {
        let valid = handoff_test_filename();
        assert!(
            handoff_extension_allowed_for_current_os(&valid),
            "合法生产安装版应允许：{valid}"
        );
        let legacy = if cfg!(windows) {
            "Runba-2.0.0-candidate.msi"
        } else if cfg!(target_os = "macos") {
            "Runba-2.0.0-candidate.pkg"
        } else {
            "Runba-2.0.0-candidate.AppImage"
        };
        for name in [
            legacy,
            "Runba-2.0.0-candidate.appimage",
            "Runba-2.0.0-candidate.zip",
            "Runba-setup.sh",
        ] {
            assert!(
                !handoff_extension_allowed_for_current_os(name),
                "非安装版后缀应拒绝：{name}"
            );
        }
        // 协议入口也必须拒绝当前平台历史上的非安装后缀，避免只靠上层清单约束。
        let request = UpdateHandoffRequest {
            version: "2.0.0".to_owned(),
            filename: legacy.to_owned(),
            size: 7,
            sha256: "a".repeat(64),
        };
        let encoded = encode_update_handoff_request(&request);
        assert!(
            read_update_handoff_request(&mut encoded.as_bytes()).is_err(),
            "内部交接协议必须拒绝历史非安装版后缀"
        );
    }

    /// 受控暂存解析必须只接受暂存版本目录内的普通文件且类型/大小/摘要匹配，拒绝目录外与伪造字段。
    #[test]
    fn staged_installer_handoff_verification_enforces_source_type_size_and_digest() {
        let workspace = TestWorkspace::new("p24u4-handoff-verify");
        let staging_root = workspace.root().join("update").join("staging");
        let version_dir = staging_root.join("2.0.0");
        fs::create_dir_all(&version_dir).expect("创建暂存版本目录");
        let filename = handoff_test_filename();
        let installer = version_dir.join(&filename);
        fs::write(&installer, b"payload").expect("写入暂存安装包");
        let sha256 = handoff_sha256_file(&installer).expect("计算摘要");
        let mut request = UpdateHandoffRequest {
            version: "2.0.0".to_owned(),
            filename,
            size: 7,
            sha256: sha256.clone(),
        };
        assert_eq!(
            verify_staged_installer_handoff(&staging_root, &request).expect("合法暂存"),
            installer
        );
        request.size = 8;
        assert!(verify_staged_installer_handoff(&staging_root, &request).is_err());
        request.size = 7;
        request.sha256 = "0".repeat(64);
        assert!(verify_staged_installer_handoff(&staging_root, &request).is_err());
        request.sha256 = sha256;
        // 只有版本目录名与文件名可被请求，任意绝对/相对路径与穿越字段都直接拒绝。
        for (label, version, filename) in [
            (
                "绝对版本路径",
                "C:\\outside",
                handoff_test_filename().as_str(),
            ),
            ("父目录穿越", "../outside", handoff_test_filename().as_str()),
            ("文件名穿越", "2.0.0", "../evil.exe"),
            ("非法扩展名", "2.0.0", "Runba-setup.sh"),
        ] {
            let bad = UpdateHandoffRequest {
                version: version.to_owned(),
                filename: filename.to_owned(),
                ..request.clone()
            };
            assert!(
                verify_staged_installer_handoff(&staging_root, &bad).is_err(),
                "{label} 应拒绝"
            );
        }
        // 同名目录不是普通文件。
        let directory_name = format!(
            "Runba-2.0.0-dir.{}",
            handoff_test_filename().rsplit('.').next().unwrap_or("exe")
        );
        fs::create_dir(version_dir.join(&directory_name)).expect("创建同名目录");
        let dir_request = UpdateHandoffRequest {
            version: "2.0.0".to_owned(),
            filename: directory_name,
            ..request.clone()
        };
        assert!(verify_staged_installer_handoff(&staging_root, &dir_request).is_err());
    }

    /// helper 必须先等待父实例退出，再复核实际文件并打开；等待失败或复核失败都绝不打开。
    #[test]
    fn complete_update_handoff_child_waits_before_verify_launch_and_blocks_on_failure() {
        let workspace = TestWorkspace::new("p24u4-handoff-child");
        let staging_root = workspace.root().join("update").join("staging");
        let version_dir = staging_root.join("2.0.0");
        fs::create_dir_all(&version_dir).expect("创建暂存版本目录");
        let filename = handoff_test_filename();
        let installer = version_dir.join(&filename);
        fs::write(&installer, b"payload").expect("写入暂存安装包");
        let sha256 = handoff_sha256_file(&installer).expect("计算摘要");
        let request = UpdateHandoffRequest {
            version: "2.0.0".to_owned(),
            filename,
            size: 7,
            sha256,
        };

        let waited = std::cell::Cell::new(false);
        let launched = std::cell::Cell::new(false);
        let result = complete_update_handoff_child(
            &request,
            &staging_root,
            || {
                waited.set(true);
                Ok(())
            },
            |path| {
                assert!(waited.get(), "必须先等待父实例退出");
                assert_eq!(path, installer);
                launched.set(true);
                Ok(())
            },
        );
        assert_eq!(result.expect("顺序交接应成功"), installer);
        assert!(waited.get());
        assert!(launched.get());

        let launched_on_wait_failure = std::cell::Cell::new(false);
        assert!(
            complete_update_handoff_child(
                &request,
                &staging_root,
                || Err("父实例仍运行或超时".to_owned()),
                |_| {
                    launched_on_wait_failure.set(true);
                    Ok(())
                },
            )
            .is_err()
        );
        assert!(!launched_on_wait_failure.get(), "等待失败不得打开安装包");

        let mut bad_request = request.clone();
        bad_request.sha256 = "0".repeat(64);
        let launched_on_verify_failure = std::cell::Cell::new(false);
        let error = complete_update_handoff_child(
            &bad_request,
            &staging_root,
            || Ok(()),
            |_| {
                launched_on_verify_failure.set(true);
                Ok(())
            },
        )
        .expect_err("摘要不符应阻断");
        assert!(error.contains("SHA-256"));
        assert!(
            !launched_on_verify_failure.get(),
            "校验失败不得打开或引导打开安装包"
        );
    }

    /// 等待父进程关闭管道必须区分正常退出、中止信号与超时，任何异常都失败关闭。
    #[test]
    fn wait_for_parent_exit_rejects_abort_and_timeout() {
        assert!(
            wait_for_parent_exit_with_timeout(
                std::io::Cursor::new(Vec::<u8>::new()),
                Duration::from_millis(200)
            )
            .is_ok()
        );
        let abort = wait_for_parent_exit_with_timeout(
            std::io::Cursor::new(b"abort\n".to_vec()),
            Duration::from_millis(200),
        )
        .expect_err("父进程中止应失败");
        assert!(abort.contains("中止"));

        struct StalledReader {
            hold: std::sync::mpsc::Receiver<()>,
        }
        impl std::io::Read for StalledReader {
            fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
                let _ = self.hold.recv();
                Ok(0)
            }
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let timeout = wait_for_parent_exit_with_timeout(
            StalledReader { hold: receiver },
            Duration::from_millis(30),
        )
        .expect_err("父进程未退出应超时");
        assert!(timeout.contains("超时"));
        drop(sender);
    }
}
