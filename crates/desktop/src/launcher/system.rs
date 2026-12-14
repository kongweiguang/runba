// @author kongweiguang

//! P21 桌面系统动作与状态端口。
//!
//! 设置窗口的“开机启动 / 跟随系统 / 自定义命令”等意图必须由桌面组合根真实应用并
//! 回读。`NativeSystemPort` 只在非隔离环境使用，所有写入都发生在用户显式保存或
//! 执行自定义条目时；`TestSystemPort` 把动作记录在内存中，供隔离验收断言而不触碰
//! 真实开机项、浏览器、文件夹或剪贴板。

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};

use runba_infrastructure::StorageEnvironment;

/// 桌面系统动作记录；隔离端口保存它以验证自定义条目真实执行了对应语义。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemAction {
    OpenUrl(String),
    OpenFolder(String),
    RunCommand { program: String, args: Vec<String> },
    WriteClipboard(String),
    SetStartOnBoot(bool),
}

/// 桌面宿主系统能力抽象；应用设置与执行自定义条目只通过该端口，便于隔离测试。
pub trait DesktopSystemPort: Send + Sync {
    /// 查询当前用户是否真的配置了 Runba 开机启动。
    fn is_start_on_boot(&self) -> Result<bool, String>;
    /// 设置开机启动并返回回读状态；失败不能伪装成功。
    fn set_start_on_boot(&self, enabled: bool) -> Result<bool, String>;
    /// 当前系统是否偏好深色主题。
    fn system_prefers_dark(&self) -> bool;
    /// 当前系统界面语言（BCP-47 风格）。
    fn system_locale(&self) -> String;
    /// 当前系统是否要求减弱动效。
    fn system_reduced_motion(&self) -> bool;
    /// 打开用户显式触发的 http/https 网址。
    fn open_url(&self, url: &str) -> Result<(), String>;
    /// 打开用户配置的本地目录。
    fn open_folder(&self, path: &str) -> Result<(), String>;
    /// 按结构化参数启动程序，不经过 Shell 拼接。
    fn run_command(&self, program: &str, args: &[String]) -> Result<(), String>;
    /// 将文本写入剪贴板（仅用户显式自定义文本模板动作触发）。
    fn write_clipboard(&self, text: &str) -> Result<(), String>;
    /// 返回隔离端口记录的动作；真实端口不保留历史记录。
    fn recorded_actions(&self) -> Vec<SystemAction> {
        Vec::new()
    }

    /// 测试/验收注入一次开机启动应用失败；生产适配器忽略该钩子。
    ///
    /// 设置服务需要真实失败分支来验证“失败不写成功、持久化回滚”，生产端口无副作用，
    /// 只有隔离验收显式调用才让 TestSystemPort 返回一次错误。
    fn inject_start_on_boot_failure(&self, _message: Option<&str>) {}
}

/// 隔离环境内存端口：不访问任何真实系统能力，只记录用户意图供断言与回读。
pub struct TestSystemPort {
    start_on_boot: Mutex<bool>,
    fail_start_on_boot: Mutex<Option<String>>,
    actions: Mutex<Vec<SystemAction>>,
    dark: bool,
    locale: String,
    reduced_motion: bool,
}

impl TestSystemPort {
    /// 创建隔离端口；默认系统暗色/中文，与既有 P17 私有桌面默认外观一致。
    pub fn new() -> Self {
        Self {
            start_on_boot: Mutex::new(false),
            fail_start_on_boot: Mutex::new(None),
            actions: Mutex::new(Vec::new()),
            dark: true,
            locale: "zh-CN".to_owned(),
            reduced_motion: false,
        }
    }
}

impl Default for TestSystemPort {
    /// 默认与 `new` 一致，方便 `NoPlugins` 回归场景使用安全的隔离端口。
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopSystemPort for TestSystemPort {
    /// 读取隔离端口内存状态，不访问真实注册表。
    fn is_start_on_boot(&self) -> Result<bool, String> {
        Ok(*lock(&self.start_on_boot))
    }

    /// 更新隔离端口开机启动状态并返回回读值，同时记录动作。
    fn set_start_on_boot(&self, enabled: bool) -> Result<bool, String> {
        if let Some(reason) = lock(&self.fail_start_on_boot).take() {
            return Err(reason);
        }
        *lock(&self.start_on_boot) = enabled;
        lock(&self.actions).push(SystemAction::SetStartOnBoot(enabled));
        Ok(enabled)
    }

    /// 固定返回暗色偏好；验收可据此验证“跟随系统”解析。
    fn system_prefers_dark(&self) -> bool {
        self.dark
    }

    /// 固定返回 zh-CN；验收可据此验证语言解析。
    fn system_locale(&self) -> String {
        self.locale.clone()
    }

    /// 固定返回未开启减弱动效；验收可在设置中显式切换。
    fn system_reduced_motion(&self) -> bool {
        self.reduced_motion
    }

    /// 记录打开网址动作，不启动浏览器或访问网络。
    fn open_url(&self, url: &str) -> Result<(), String> {
        validate_user_url(url)?;
        lock(&self.actions).push(SystemAction::OpenUrl(url.to_owned()));
        Ok(())
    }

    /// 记录打开目录动作，不访问真实文件系统。
    fn open_folder(&self, path: &str) -> Result<(), String> {
        validate_user_path(path)?;
        lock(&self.actions).push(SystemAction::OpenFolder(path.to_owned()));
        Ok(())
    }

    /// 记录结构化启动命令，不实际创建进程。
    fn run_command(&self, program: &str, args: &[String]) -> Result<(), String> {
        validate_program(program, args)?;
        lock(&self.actions).push(SystemAction::RunCommand {
            program: program.to_owned(),
            args: args.to_vec(),
        });
        Ok(())
    }

    /// 记录文本模板写入动作，不触碰真实剪贴板。
    fn write_clipboard(&self, text: &str) -> Result<(), String> {
        lock(&self.actions).push(SystemAction::WriteClipboard(text.to_owned()));
        Ok(())
    }

    /// 返回当前记录的动作序列；验收据此验证自定义命令真实执行而非只入搜索目录。
    fn recorded_actions(&self) -> Vec<SystemAction> {
        lock(&self.actions).clone()
    }

    /// 注入一次开机启动失败；仅隔离测试端口生效，下一次调用失败并自动清除。
    fn inject_start_on_boot_failure(&self, message: Option<&str>) {
        *lock(&self.fail_start_on_boot) = message.map(str::to_owned);
    }
}

/// 生产环境真实系统端口；所有系统调用只发生在用户显式保存设置或执行自定义条目。
pub struct NativeSystemPort {
    executable: PathBuf,
}

impl NativeSystemPort {
    /// 构造真实端口；仅读取当前可执行路径，构造阶段不写注册表/剪贴板或启动进程。
    pub fn new() -> Self {
        Self {
            executable: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("runba")),
        }
    }
}

impl Default for NativeSystemPort {
    /// 默认与 `new` 一致。
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopSystemPort for NativeSystemPort {
    /// 查询当前用户真实开机启动项。
    fn is_start_on_boot(&self) -> Result<bool, String> {
        runba_platform::is_start_on_boot()
    }

    /// 写入或移除登录项并回读实际状态；写入前保留现有用户配置，只操作 Runba 自己的值。
    fn set_start_on_boot(&self, enabled: bool) -> Result<bool, String> {
        runba_platform::set_start_on_boot(&self.executable, enabled)
    }

    /// 读取系统亮暗偏好；失败回退亮色，避免把未知状态误报为暗色。
    fn system_prefers_dark(&self) -> bool {
        runba_platform::system_prefers_dark()
    }

    /// 读取系统界面语言；只用于解析“跟随系统”，不写入系统。
    fn system_locale(&self) -> String {
        runba_platform::system_locale()
    }

    /// 读取系统动效偏好；只影响客户端动画开关。
    fn system_reduced_motion(&self) -> bool {
        runba_platform::system_reduced_motion()
    }

    /// 校验 http/https URL 后使用系统默认浏览器打开；不通过 Shell 拼接命令。
    fn open_url(&self, url: &str) -> Result<(), String> {
        validate_user_url(url)?;
        open::that_detached(url).map_err(|error| format!("无法打开浏览器：{error}"))
    }

    /// 校验本地目录存在后使用系统文件管理器打开；路径来自用户配置，不传给插件。
    fn open_folder(&self, path: &str) -> Result<(), String> {
        validate_user_path(path)?;
        let path = std::path::Path::new(path);
        if !path.is_dir() {
            return Err("目录不存在或不是文件夹".to_owned());
        }
        open::that_detached(path).map_err(|error| format!("无法打开目录：{error}"))
    }

    /// 使用结构化 `Command` 启动程序；不拼接 Shell，也不等待长时间阻塞 UI 的后台任务。
    fn run_command(&self, program: &str, args: &[String]) -> Result<(), String> {
        validate_program(program, args)?;
        Command::new(program)
            .args(args)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("无法启动程序：{error}"))
    }

    /// 显式文本模板写入系统剪贴板：只在用户执行对应自定义条目时调用一次。
    fn write_clipboard(&self, text: &str) -> Result<(), String> {
        let mut clipboard =
            arboard::Clipboard::new().map_err(|error| format!("无法打开系统剪贴板：{error}"))?;
        clipboard
            .set_text(text)
            .map_err(|error| format!("无法写入系统剪贴板：{error}"))
    }
}

/// 按环境选择真实或隔离端口；Test 永远不碰真实系统，Development/Production 显式接线。
pub fn system_port_for(environment: StorageEnvironment) -> Arc<dyn DesktopSystemPort> {
    match environment {
        StorageEnvironment::Test => Arc::new(TestSystemPort::new()),
        StorageEnvironment::Development | StorageEnvironment::Production => {
            Arc::new(NativeSystemPort::new())
        }
    }
}

/// 校验自定义网址动作只接受 http/https 且不含控制字符。
fn validate_user_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 8192
        || trimmed.chars().any(char::is_control)
        || !(trimmed.starts_with("https://") || trimmed.starts_with("http://"))
    {
        return Err("自定义网址必须是无控制字符的 http/https 地址".to_owned());
    }
    Ok(())
}

/// 校验自定义目录为绝对路径且非空，避免相对路径在不确定工作目录下打开。
fn validate_user_path(path: &str) -> Result<(), String> {
    if path.trim().is_empty()
        || path.len() > 1024
        || path.chars().any(char::is_control)
        || !std::path::Path::new(path).is_absolute()
    {
        return Err("目录路径必须是绝对路径".to_owned());
    }
    Ok(())
}

/// 校验自定义命令程序与参数不含空程序或控制字符，保持结构化启动语义。
fn validate_program(program: &str, args: &[String]) -> Result<(), String> {
    if program.trim().is_empty() || program.len() > 512 || program.chars().any(char::is_control) {
        return Err("命令程序不能为空或包含控制字符".to_owned());
    }
    if args.len() > 32
        || args
            .iter()
            .any(|arg| arg.len() > 512 || arg.chars().any(char::is_control))
    {
        return Err("命令参数超长或包含控制字符".to_owned());
    }
    Ok(())
}

/// 统一读取内部锁；隔离端口状态只含测试标记，锁中毒时继续可读。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
