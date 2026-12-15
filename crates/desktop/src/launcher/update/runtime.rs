// @author kongweiguang

//! P24 生产更新运行时：复用插件中心的可信 `HttpTransport` 与后台阻塞池，生产环境使用
//! 简洁 `rfd` 原生对话框，测试/开发环境永不构建或弹出桌面对话框。
//!
//! 线程边界：`try_start` 只修改单飞状态并把执行交给共享 Tokio 阻塞池；网络、哈希、写盘与
//! 模态消息框都在后台线程完成，不阻塞 GPUI 主线程。重复点击会被单飞锁忽略；退出或恢复
//! 前调用 `shutdown` 取消当前令牌，后台在下一步前退出并清理未完成临时文件。

use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use runba_application::CancelToken;
use runba_infrastructure::StorageEnvironment;
use runba_plugin_center::{HttpTransport, MarketTransport};
use semver::Version;
use tokio::runtime::Handle;

use runba_launcher_view::{ActionFeedback, FeedbackKind, UpdateCheckState};

use super::manifest::{Artifact, TargetPlatform, UpdateSource};
use super::service::{
    DialogAction, DialogRequest, HandoffError, InstallationMode, InstallerLauncher, UpdateEngine,
    UpdateLocale, UpdateOutcome, UpdatePaths, UpdateUi,
};

/// 主菜单请求更新检查的启动结果；用于区分已启动、正在运行与当前环境不可用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateStart {
    Started,
    Busy,
    Unavailable,
}

/// 生产更新运行时；插件组合根只持有该薄封装，真正引擎在隔离测试中可独立注入。
pub(crate) struct UpdateRuntime {
    coordinator: Mutex<Option<Arc<UpdateCoordinator>>>,
}

impl UpdateRuntime {
    /// 创建尚未初始化的运行时；构造阶段不读取配置、不访问网络、不创建目录。
    pub(crate) fn new() -> Self {
        Self {
            coordinator: Mutex::new(None),
        }
    }

    /// 在 P17/P21 服务初始化后装配更新引擎；只有 Production 环境构建真实对话框与传输。
    ///
    /// Test/Development 环境（包括隔离根、测试市场和自动化示例）固定不创建协调器，
    /// 从结构上保证手动检查更新不会弹出到用户桌面，也不会访问真实网络。
    pub(crate) fn initialize(
        &self,
        environment: StorageEnvironment,
        state_dir: PathBuf,
        cache_dir: PathBuf,
        profile: String,
        portable: bool,
    ) {
        let next = if environment == StorageEnvironment::Production {
            let version =
                Version::parse(env!("CARGO_PKG_VERSION")).expect("构建版本号必须是 SemVer");
            let installation = if portable {
                InstallationMode::Portable
            } else {
                InstallationMode::Installed
            };
            let staging_root = cache_dir.join("staging");
            let engine = Arc::new(UpdateEngine::new(
                UpdateSource::from_build(),
                production_transport(),
                UpdatePaths::new(state_dir, cache_dir),
                version,
                TargetPlatform::current(),
                Arc::new(RfdUpdateUi),
                Arc::new(SystemInstallerLauncher::new(
                    installation,
                    profile,
                    staging_root,
                )),
            ));
            Some(Arc::new(UpdateCoordinator::new(engine)))
        } else {
            None
        };
        let previous = {
            let mut guard = lock(&self.coordinator);
            std::mem::replace(&mut *guard, next)
        };
        if let Some(previous) = previous {
            previous.shutdown();
        }
    }

    /// 主线程点击“检查更新”入口：单飞启动后台任务，并在完成后回传可信状态与反馈。
    ///
    /// Test/Development 没有真实协调器时返回 `Unavailable`，不创建网络传输也不弹对话框；
    /// 回调只在校验结果产生后由阻塞池调用一次，界面层负责核对 HostUi 会话代次。
    pub(crate) fn check<F>(&self, handle: &Handle, system_locale: &str, on_finish: F) -> UpdateStart
    where
        F: FnOnce(UpdateCheckState, Option<ActionFeedback>) + Send + 'static,
    {
        let Some(coordinator) = lock(&self.coordinator).clone() else {
            return UpdateStart::Unavailable;
        };
        if coordinator.try_start_with(
            handle,
            UpdateLocale::from_tag(system_locale),
            move |outcome| {
                if let Some((state, feedback)) = present_update_outcome(outcome) {
                    on_finish(state, feedback);
                }
            },
        ) {
            UpdateStart::Started
        } else {
            UpdateStart::Busy
        }
    }

    /// 取消进行中的更新并关闭入口；退出、恢复备份或测试收尾时幂等调用。
    pub(crate) fn shutdown(&self) {
        let previous = lock(&self.coordinator).take();
        if let Some(previous) = previous {
            previous.shutdown();
        }
    }
}

/// 后台更新单飞协调器；保证同一时刻只有一次检查/下载流程，并持有可取消令牌。
pub(crate) struct UpdateCoordinator {
    engine: Arc<UpdateEngine>,
    state: Mutex<RunState>,
}

#[derive(Default)]
struct RunState {
    next_id: u64,
    active: Option<(u64, CancelToken)>,
    closed: bool,
}

/// 后台任务守卫：无论正常完成、传输失败还是任务被丢弃，都释放单飞占用。
struct ActiveRunGuard {
    coordinator: Arc<UpdateCoordinator>,
    id: u64,
}

impl Drop for ActiveRunGuard {
    /// 只在仍是当前代次时清除占用，避免迟到旧任务误释放新任务的状态。
    fn drop(&mut self) {
        let mut state = lock(&self.coordinator.state);
        if state.active.as_ref().is_some_and(|(id, _)| *id == self.id) {
            state.active = None;
        }
    }
}

impl UpdateCoordinator {
    /// 包装一个更新引擎；构造阶段无网络、无对话框。
    pub(crate) fn new(engine: Arc<UpdateEngine>) -> Self {
        Self {
            engine,
            state: Mutex::new(RunState::default()),
        }
    }

    /// 尝试启动一次后台检查；正在运行或已关闭时立即返回 false，不排队重复任务。
    ///
    /// 既有测试入口不带结果回调；生产入口经 `try_start_with` 在引擎终态后投递主界面反馈。
    #[cfg(test)]
    pub(crate) fn try_start(self: &Arc<Self>, handle: &Handle, locale: UpdateLocale) -> bool {
        self.try_start_with(handle, locale, |_| {})
    }

    /// 启动后台检查并在终态回调中交付可信结果；回调与任务守卫同为一次执行。
    ///
    /// 在锁内完成“检查忙闲 + 建立取消令牌 + 登记代次”，避免关闭操作恰好发生在登记之前
    /// 导致活动任务收不到取消令牌。
    pub(crate) fn try_start_with<F>(
        self: &Arc<Self>,
        handle: &Handle,
        locale: UpdateLocale,
        on_finish: F,
    ) -> bool
    where
        F: FnOnce(UpdateOutcome) + Send + 'static,
    {
        let (token, guard) = {
            let mut state = lock(&self.state);
            if state.closed || state.active.is_some() {
                return false;
            }
            state.next_id = state.next_id.wrapping_add(1);
            let id = state.next_id;
            let token = CancelToken::new();
            state.active = Some((id, token.clone()));
            let guard = ActiveRunGuard {
                coordinator: Arc::clone(self),
                id,
            };
            (token, guard)
        };
        let engine = Arc::clone(&self.engine);
        handle.spawn_blocking(move || {
            let _guard = guard;
            let outcome = engine.run(&token, locale);
            on_finish(outcome);
        });
        true
    }

    /// 关闭入口并取消当前任务；不阻塞等待后台线程结束，由守卫在退出后释放占用。
    pub(crate) fn shutdown(&self) {
        let token = {
            let mut state = lock(&self.state);
            state.closed = true;
            state.active.as_ref().map(|(_, token)| token.clone())
        };
        if let Some(token) = token {
            token.cancel();
        }
    }

    /// 当前是否有后台检查/下载在运行；测试据此等待单飞状态释放。
    #[cfg(test)]
    pub(crate) fn is_busy(&self) -> bool {
        lock(&self.state).active.is_some()
    }
}

/// 构造生产更新 Agent：强制 HTTPS、禁止任何重定向（3xx 由传输层作为 HTTP 错误失败关闭），
/// 并设置连接 5 秒、整体 10 分钟、空闲读取 30 秒超时以适配较大安装包下载。
fn production_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_global(Some(Duration::from_secs(600)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .user_agent("runba-update/1.0")
        .build()
        .new_agent()
}

/// 生产更新传输：复用插件中心 `HttpTransport` 的逐块读取/限长/取消实现，仅替换为更严格的
/// HTTPS-only、零重定向 Agent；固定清单入口与制品 URL 不应依赖跳转。
fn production_transport() -> Arc<dyn MarketTransport> {
    Arc::new(HttpTransport::from_agent(production_agent()))
}

/// 生产原生对话框适配器；只在 Production 环境由后台阻塞线程调用。
struct RfdUpdateUi;

impl UpdateUi for RfdUpdateUi {
    /// 使用 rfd 消息框展示更新文案并按按钮标签映射结果；关闭窗口一律映射为取消。
    ///
    /// 原生弹窗期间登记模态守卫，防止父启动器因系统失焦而隐藏；`show()` 返回或 panic
    /// 展开都通过 RAII 归还计数。
    fn ask(&self, request: &DialogRequest) -> DialogAction {
        let mut dialog = rfd::MessageDialog::new()
            .set_title(&request.title)
            .set_description(&request.message)
            .set_level(rfd::MessageLevel::Info);
        dialog = match (&request.primary, &request.secondary, &request.cancel) {
            (Some(primary), None, Some(cancel)) => dialog.set_buttons(
                rfd::MessageButtons::OkCancelCustom(primary.clone(), cancel.clone()),
            ),
            (Some(primary), Some(secondary), Some(cancel)) => {
                dialog.set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                    primary.clone(),
                    secondary.clone(),
                    cancel.clone(),
                ))
            }
            _ => dialog.set_buttons(rfd::MessageButtons::Ok),
        };
        let result = with_update_modal(|| dialog.show());
        map_rfd_result(request, result)
    }
}

/// 在原生模态守卫内执行更新对话框调用；取消、错误返回和 panic 展开都自动归还计数。
fn with_update_modal<T>(f: impl FnOnce() -> T) -> T {
    let _modal = super::super::native_services::enter_native_modal();
    f()
}

/// 将更新引擎终态映射为菜单状态与主界面反馈；仅验签确认有更新时返回 Available。
///
/// 取消（仅退出/恢复触发的令牌取消）不覆盖界面，其余终态都清空过期提示点或给出
/// 明确的不可用/失败原因；原生更新对话框已提供细节时这里保持简短可读的反馈。
fn present_update_outcome(
    outcome: UpdateOutcome,
) -> Option<(UpdateCheckState, Option<ActionFeedback>)> {
    let feedback = |kind, title: &str, detail: Option<String>| {
        Some(ActionFeedback {
            kind,
            title: title.to_owned(),
            detail,
            action: None,
        })
    };
    match outcome {
        UpdateOutcome::Cancelled => None,
        UpdateOutcome::Unconfigured { .. } => Some((
            UpdateCheckState::Unavailable,
            feedback(
                FeedbackKind::Warning,
                "更新检查不可用",
                Some("当前构建未配置有效的更新源，请按提示手动升级。".to_owned()),
            ),
        )),
        UpdateOutcome::UnsupportedPlatform => Some((
            UpdateCheckState::Unavailable,
            feedback(
                FeedbackKind::Warning,
                "更新检查不可用",
                Some("当前平台没有可用的更新包，请按提示手动升级。".to_owned()),
            ),
        )),
        UpdateOutcome::UpToDate { current } => Some((
            UpdateCheckState::UpToDate,
            feedback(
                FeedbackKind::Info,
                "当前已是最新版本",
                Some(format!("Runba {current}")),
            ),
        )),
        UpdateOutcome::Declined => Some((
            UpdateCheckState::Available,
            feedback(
                FeedbackKind::Info,
                "发现新版本",
                Some("已取消本次下载，可稍后再次检查更新。".to_owned()),
            ),
        )),
        UpdateOutcome::Deferred { .. } => Some((
            UpdateCheckState::Available,
            feedback(
                FeedbackKind::Info,
                "更新已暂存",
                Some("可稍后再次检查并确认安装。".to_owned()),
            ),
        )),
        UpdateOutcome::FolderOpened { .. } => Some((
            UpdateCheckState::Available,
            feedback(
                FeedbackKind::Info,
                "已打开暂存文件夹",
                Some("可在其中手动运行已校验的安装包。".to_owned()),
            ),
        )),
        UpdateOutcome::HandoffRequested { .. } => Some((
            UpdateCheckState::Available,
            feedback(
                FeedbackKind::Success,
                "正在安排安装",
                Some("应用退出后将交接已验证的安装包。".to_owned()),
            ),
        )),
        UpdateOutcome::PortableManualGuide { version } => Some((
            UpdateCheckState::Available,
            feedback(
                FeedbackKind::Info,
                "发现新版本",
                Some(format!("便携版 Runba {version} 请按提示手动升级。")),
            ),
        )),
        UpdateOutcome::Failed => Some((
            UpdateCheckState::Failed,
            feedback(
                FeedbackKind::Error,
                "更新检查失败",
                Some("未完成检查，可稍后重试。".to_owned()),
            ),
        )),
    }
}

/// 把 rfd 原始结果映射为内部动作；自定义标签相同或未知时保守按取消处理。
fn map_rfd_result(request: &DialogRequest, result: rfd::MessageDialogResult) -> DialogAction {
    match (&request.primary, &request.secondary, &request.cancel) {
        (None, None, None) => match result {
            rfd::MessageDialogResult::Cancel => DialogAction::Cancel,
            _ => DialogAction::Primary,
        },
        (Some(primary), None, Some(cancel)) => match result {
            rfd::MessageDialogResult::Ok => DialogAction::Primary,
            rfd::MessageDialogResult::Cancel => DialogAction::Cancel,
            rfd::MessageDialogResult::Custom(label) => {
                if primary != cancel && label == *primary {
                    DialogAction::Primary
                } else {
                    DialogAction::Cancel
                }
            }
            _ => DialogAction::Cancel,
        },
        (Some(primary), Some(secondary), Some(cancel)) => match result {
            rfd::MessageDialogResult::Yes => DialogAction::Primary,
            rfd::MessageDialogResult::No => DialogAction::Secondary,
            rfd::MessageDialogResult::Cancel => DialogAction::Cancel,
            rfd::MessageDialogResult::Custom(label) => {
                let distinct = primary != secondary && primary != cancel && secondary != cancel;
                if distinct && label == *primary {
                    DialogAction::Primary
                } else if distinct && label == *secondary {
                    DialogAction::Secondary
                } else {
                    DialogAction::Cancel
                }
            }
            rfd::MessageDialogResult::Ok => DialogAction::Cancel,
        },
        _ => DialogAction::Cancel,
    }
}

/// 平台安装包交接适配器：父进程只通过匿名 stdin 管道传递可信参数，子进程等待父进程退出后
/// 再复核实际路径/来源/类型/摘要；便携版不走该路径，文件夹打开仅在非校验失败时由用户选择。
struct SystemInstallerLauncher {
    mode: InstallationMode,
    profile: String,
    staging_root: PathBuf,
}

impl SystemInstallerLauncher {
    /// 记录安装形态、启动实例 profile 与受控暂存根，用于父进程自身有序退出和来源校验。
    fn new(mode: InstallationMode, profile: String, staging_root: PathBuf) -> Self {
        Self {
            mode,
            profile,
            staging_root,
        }
    }

    /// 从暂存实际路径派生可信请求并复核路径仅在受控暂存版本目录内、类型/大小/摘要匹配。
    fn validate_handoff_target(
        &self,
        path: &Path,
        artifact: &Artifact,
    ) -> Result<crate::cli::UpdateHandoffRequest, HandoffError> {
        let relative = path
            .strip_prefix(&self.staging_root)
            .map_err(|_| HandoffError::Verification("暂存路径不在受控更新目录内".to_owned()))?;
        let components: Vec<Component<'_>> = relative.components().collect();
        let (version, filename) = match components.as_slice() {
            [Component::Normal(version), Component::Normal(filename)] => {
                let version = version
                    .to_str()
                    .ok_or_else(|| HandoffError::Verification("暂存版本目录名非法".to_owned()))?;
                let filename = filename
                    .to_str()
                    .ok_or_else(|| HandoffError::Verification("暂存文件名非法".to_owned()))?;
                (version, filename)
            }
            _ => {
                return Err(HandoffError::Verification(
                    "暂存路径不是受控版本目录中的单个文件".to_owned(),
                ));
            }
        };
        if filename != artifact.file_name {
            return Err(HandoffError::Verification(
                "暂存文件名与签名清单不一致".to_owned(),
            ));
        }
        let request = crate::cli::UpdateHandoffRequest {
            version: version.to_owned(),
            filename: filename.to_owned(),
            size: artifact.size,
            sha256: artifact.sha256.clone(),
        };
        let verified = crate::cli::verify_staged_installer_handoff(&self.staging_root, &request)
            .map_err(HandoffError::Verification)?;
        if verified != path {
            return Err(HandoffError::Verification(
                "暂存实际路径与受控解析结果不一致".to_owned(),
            ));
        }
        Ok(request)
    }
}

impl InstallerLauncher for SystemInstallerLauncher {
    /// 返回当前安装形态，便携版由引擎改为纯手动升级引导。
    fn installation_mode(&self) -> InstallationMode {
        self.mode
    }

    /// 已安装版：复核实际暂存路径/来源/类型/摘要后，仅通过匿名 stdin 管道传递可信参数生成
    /// 隐藏 helper，再请求当前实例有序退出；父进程不等待、不强杀、不在退出前打开安装器。
    fn handoff_installed(&self, path: &Path, artifact: &Artifact) -> Result<(), HandoffError> {
        if self.mode == InstallationMode::Portable {
            return Err(HandoffError::Verification(
                "便携版不能运行已安装版安装程序".to_owned(),
            ));
        }
        runba_platform::session::validate_profile(&self.profile)
            .map_err(HandoffError::Unavailable)?;
        let request = self.validate_handoff_target(path, artifact)?;
        let payload = crate::cli::encode_update_handoff_request(&request);
        let executable = std::env::current_exe().map_err(|error| {
            HandoffError::Unavailable(format!("无法定位当前程序以安排有序退出：{error}"))
        })?;
        let mut command = Command::new(executable);
        // 子进程只接收内部模式标志，绝不从命令行接受路径、profile 或摘要。
        command
            .arg(crate::cli::UPDATE_HANDOFF_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|error| HandoffError::Unavailable(format!("无法启动退出交接程序：{error}")))?;
        let Some(mut stdin) = child.stdin.take() else {
            return Err(HandoffError::Unavailable(
                "无法建立退出交接私有管道".to_owned(),
            ));
        };
        if let Err(error) = stdin
            .write_all(payload.as_bytes())
            .and_then(|()| stdin.flush())
        {
            drop(stdin);
            let _ = child.wait();
            return Err(HandoffError::Unavailable(format!(
                "无法向退出交接程序传递参数：{error}"
            )));
        }
        // 父进程自己请求同一 profile 有序退出；子进程只等待本进程退出，不持有 profile/退出权限。
        match runba_platform::run_session("quit", &self.profile, runba_platform::DEFAULT_SHORTCUT) {
            Ok(()) => {
                // 保持匿名管道写端打开到本进程真正退出，子进程据此确认父实例已完成收尾。
                std::mem::forget(stdin);
                drop(child);
                Ok(())
            }
            Err(error) => {
                // 通知子进程放弃，绝不在父实例仍运行时打开安装器。
                let _ = stdin.write_all(b"abort\n");
                let _ = stdin.flush();
                drop(stdin);
                let _ = child.wait();
                Err(HandoffError::Unavailable(format!(
                    "无法请求有序退出：{error}"
                )))
            }
        }
    }

    /// 打开已存在的暂存文件夹，便于用户稍后手动运行安装包。
    fn open_folder(&self, path: &Path) -> Result<(), String> {
        if !path.is_dir() {
            return Err("暂存文件夹不存在".to_owned());
        }
        open::that_detached(path).map_err(|error| format!("无法打开暂存文件夹：{error}"))
    }
}

/// 安全读取内部锁；中毒时仍返回内部状态，不让一次 panic 使更新入口永久失效。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::Condvar;

    use runba_market_signature::{KeyEntry, KeyRing};
    use runba_plugin_center::{FetchError, FetchErrorKind, FetchOptions};

    use super::*;
    use crate::launcher::update::manifest::{TargetArch, TargetOs};

    /// 测试用公开公钥（不用于生产配置）仅用于构造密钥环，使协调器进入传输阶段。
    const TEST_PUBLIC_KEY: &str = "RWR5+zjvQU6+1VycbfJhycuEBHV3aq782US0BTKPqyj5s6le9ASQ096E";

    /// 阻塞信号类型：布尔标志 + 条件变量，测试只用于同步线程而不访问桌面。
    type Signal = Arc<(Mutex<bool>, Condvar)>;

    /// 生产 Agent 必须禁止明文降级与所有重定向，且保留连接/整体/空闲读取超时。
    #[test]
    fn production_agent_blocks_redirects_and_plain_http() {
        let agent = production_agent();
        assert!(agent.config().https_only());
        assert_eq!(agent.config().max_redirects(), 0);
        assert_eq!(
            agent.config().timeouts().connect,
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            agent.config().timeouts().global,
            Some(Duration::from_secs(600))
        );
        assert_eq!(
            agent.config().timeout_per_read(),
            Some(Duration::from_secs(30))
        );
    }

    /// 阻塞型隔离传输：收到清单请求后通知测试并等待释放或取消，不访问网络。
    struct BlockingTransport {
        calls: Mutex<Vec<String>>,
        started: Signal,
        released: Signal,
    }

    impl MarketTransport for BlockingTransport {
        fn fetch(
            &self,
            options: FetchOptions<'_>,
            _sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
        ) -> Result<(), FetchError> {
            lock(&self.calls).push(options.url.to_owned());
            {
                let (flag, condvar) = self.started.as_ref();
                *lock(flag) = true;
                condvar.notify_all();
            }
            let (flag, condvar) = self.released.as_ref();
            let mut ready = lock(flag);
            while !*ready && !options.cancel.is_cancelled() {
                let (next, timeout) = condvar
                    .wait_timeout(ready, Duration::from_millis(10))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                ready = next;
                if timeout.timed_out() && options.cancel.is_cancelled() {
                    break;
                }
            }
            if options.cancel.is_cancelled() {
                Err(FetchError::new(FetchErrorKind::Cancelled, "cancelled"))
            } else {
                Err(FetchError::new(FetchErrorKind::Network, "offline"))
            }
        }
    }

    /// 记录型界面：默认取消；用于断言取消/关闭后没有弹出后续对话框。
    #[derive(Default)]
    struct RecordingUi {
        requests: Mutex<Vec<DialogRequest>>,
    }

    impl UpdateUi for RecordingUi {
        fn ask(&self, request: &DialogRequest) -> DialogAction {
            lock(&self.requests).push(request.clone());
            DialogAction::Cancel
        }
    }

    /// 空启动器：协调器测试不触发真实打开动作。
    struct NoopLauncher;

    impl InstallerLauncher for NoopLauncher {
        fn handoff_installed(
            &self,
            _path: &Path,
            _artifact: &Artifact,
        ) -> Result<(), HandoffError> {
            Ok(())
        }

        fn open_folder(&self, _path: &Path) -> Result<(), String> {
            Ok(())
        }
    }

    /// 轮询等待条件成立，超时失败；避免依赖固定睡眠时长。
    fn wait_until(mut condition: impl FnMut() -> bool, label: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if condition() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("等待超时：{label}");
    }

    /// 组装使用阻塞传输的协调器；密钥环只使用公开测试公钥，不会用于正式构建。
    fn blocking_coordinator(
        ui: Arc<RecordingUi>,
    ) -> (Arc<UpdateCoordinator>, Arc<BlockingTransport>, Signal) {
        let started = Arc::new((Mutex::new(false), Condvar::new()));
        let released = Arc::new((Mutex::new(false), Condvar::new()));
        let transport = Arc::new(BlockingTransport {
            calls: Mutex::new(Vec::new()),
            started: started.clone(),
            released: released.clone(),
        });
        let keyring = KeyRing::new(vec![
            KeyEntry::active(TEST_PUBLIC_KEY).expect("测试公钥合法"),
        ])
        .expect("测试密钥环");
        let engine = Arc::new(UpdateEngine::new(
            UpdateSource::Configured {
                base_url: "https://updates.runba.dev".to_owned(),
                keyring,
            },
            transport.clone(),
            UpdatePaths::new(
                std::env::temp_dir().join(format!(
                    "runba-update-runtime-test-state-{}",
                    std::process::id()
                )),
                std::env::temp_dir().join(format!(
                    "runba-update-runtime-test-cache-{}",
                    std::process::id()
                )),
            ),
            Version::new(1, 0, 0),
            Some(TargetPlatform::new(TargetOs::Windows, TargetArch::X64)),
            ui,
            Arc::new(NoopLauncher),
        ));
        (Arc::new(UpdateCoordinator::new(engine)), transport, started)
    }

    /// 重复点击只允许启动一次后台流程，第二次调用立即返回 false。
    #[test]
    fn duplicate_click_is_rejected_while_running() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("测试运行时");
        let ui = Arc::new(RecordingUi::default());
        let (coordinator, transport, started) = blocking_coordinator(ui.clone());
        assert!(coordinator.try_start(runtime.handle(), UpdateLocale::ZhCn));
        wait_until(|| *lock(&started.as_ref().0), "阻塞传输开始");
        assert!(!coordinator.try_start(runtime.handle(), UpdateLocale::EnUs));
        assert_eq!(lock(&transport.calls).len(), 1);
        {
            let (flag, condvar) = transport.released.as_ref();
            *lock(flag) = true;
            condvar.notify_all();
        }
        wait_until(|| !coordinator.is_busy(), "后台流程结束");
        assert_eq!(
            lock(&transport.calls)
                .iter()
                .filter(|url| url.ends_with("update-manifest.json"))
                .count(),
            1
        );
        runtime.shutdown_timeout(Duration::from_secs(1));
    }

    /// 关闭取消会尽快结束阻塞中的后台任务，之后不再接收新检查也不弹对话框。
    #[test]
    fn shutdown_cancels_inflight_check_and_closes_entry() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("测试运行时");
        let ui = Arc::new(RecordingUi::default());
        let (coordinator, transport, started) = blocking_coordinator(ui.clone());
        assert!(coordinator.try_start(runtime.handle(), UpdateLocale::ZhCn));
        wait_until(|| *lock(&started.as_ref().0), "阻塞传输开始");
        coordinator.shutdown();
        wait_until(|| !coordinator.is_busy(), "取消后后台结束");
        assert!(!coordinator.try_start(runtime.handle(), UpdateLocale::EnUs));
        assert_eq!(lock(&transport.calls).len(), 1);
        assert!(lock(&ui.requests).is_empty());
        runtime.shutdown_timeout(Duration::from_secs(1));
    }

    /// 生产交接口在便携形态下拒绝运行安装版安装程序，避免引导安装第二份程序。
    #[test]
    fn production_launcher_rejects_installed_handoff_for_portable_mode() {
        let launcher = SystemInstallerLauncher::new(
            InstallationMode::Portable,
            "portable".to_owned(),
            std::env::temp_dir().join("runba-update-portable-staging-unused"),
        );
        assert_eq!(launcher.installation_mode(), InstallationMode::Portable);
        let artifact = Artifact {
            url: "https://updates.runba.dev/Runba-2.0.0-windows-x64-setup.exe".to_owned(),
            file_name: "Runba-2.0.0-windows-x64-setup.exe".to_owned(),
            size: 12,
            sha256: "a".repeat(64),
        };
        let error = launcher
            .handoff_installed(Path::new("Runba-2.0.0-windows-x64-setup.exe"), &artifact)
            .expect_err("便携版不得运行安装版安装程序");
        assert!(matches!(error, HandoffError::Verification(_)));
        assert!(error.reason().contains("便携版"));
    }

    /// 生产父进程在启动 helper 前独立复核路径在受控暂存目录、文件名/类型/大小/摘要一致。
    #[test]
    fn production_launcher_validates_staging_path_type_size_and_digest() {
        use runba_infrastructure::IsolatedWorkspace;
        use sha2::{Digest as _, Sha256};

        let workspace = IsolatedWorkspace::create("p24u4-runtime").expect("隔离工作区");
        let staging_root = workspace.root().join("update").join("staging");
        let version_dir = staging_root.join("2.0.0");
        std::fs::create_dir_all(&version_dir).expect("创建版本暂存目录");
        let payload = b"payload";
        let extension = if cfg!(windows) {
            "exe"
        } else if cfg!(target_os = "macos") {
            "dmg"
        } else {
            "deb"
        };
        let file_name = format!("Runba-2.0.0-candidate.{extension}");
        let path = version_dir.join(&file_name);
        std::fs::write(&path, payload).expect("写入暂存夹具");
        let digest: [u8; 32] = Sha256::digest(payload).into();
        let artifact = Artifact {
            url: format!("https://updates.runba.dev/{file_name}"),
            file_name: file_name.clone(),
            size: payload.len() as u64,
            sha256: super::super::manifest::hex_lower(&digest),
        };
        let launcher = SystemInstallerLauncher::new(
            InstallationMode::Installed,
            "default".to_owned(),
            staging_root.clone(),
        );
        let request = launcher
            .validate_handoff_target(&path, &artifact)
            .expect("受控暂存应通过父进程复核");
        assert_eq!(request.version, "2.0.0");
        assert_eq!(request.filename, file_name);
        assert_eq!(request.size, payload.len() as u64);

        let outside = workspace.root().join("outside.exe");
        std::fs::write(&outside, payload).expect("写入目录外夹具");
        assert!(matches!(
            launcher.validate_handoff_target(&outside, &artifact),
            Err(HandoffError::Verification(_))
        ));
        let mut wrong_digest = artifact.clone();
        wrong_digest.sha256 = "0".repeat(64);
        assert!(matches!(
            launcher.validate_handoff_target(&path, &wrong_digest),
            Err(HandoffError::Verification(_))
        ));
        let mut wrong_size = artifact.clone();
        wrong_size.size += 1;
        assert!(matches!(
            launcher.validate_handoff_target(&path, &wrong_size),
            Err(HandoffError::Verification(_))
        ));
        let wrong_name = Artifact {
            file_name: "Runba-2.0.0-other.exe".to_owned(),
            ..artifact
        };
        assert!(matches!(
            launcher.validate_handoff_target(&path, &wrong_name),
            Err(HandoffError::Verification(_))
        ));
    }

    /// 更新终态只在可信清单确认有更新时进入 Available；不可用/失败必须清空旧提示点。
    #[test]
    fn update_outcomes_drive_menu_state_without_false_latest() {
        assert!(present_update_outcome(UpdateOutcome::Cancelled).is_none());
        for outcome in [
            UpdateOutcome::Unconfigured { invalid: false },
            UpdateOutcome::Unconfigured { invalid: true },
            UpdateOutcome::UnsupportedPlatform,
        ] {
            let (state, feedback) = present_update_outcome(outcome).expect("不可用应有反馈");
            assert_eq!(state, UpdateCheckState::Unavailable);
            assert!(!state.has_update());
            assert!(feedback.is_some());
        }
        let (state, feedback) = present_update_outcome(UpdateOutcome::UpToDate {
            current: "1.0.0".to_owned(),
        })
        .expect("最新应有反馈");
        assert_eq!(state, UpdateCheckState::UpToDate);
        assert!(!state.has_update());
        assert!(
            feedback
                .as_ref()
                .is_some_and(|item| item.title.contains("最新"))
        );
        for outcome in [
            UpdateOutcome::Declined,
            UpdateOutcome::Deferred {
                staged_path: PathBuf::from("unused"),
            },
            UpdateOutcome::FolderOpened {
                staged_path: PathBuf::from("unused"),
            },
            UpdateOutcome::HandoffRequested {
                staged_path: PathBuf::from("unused"),
            },
            UpdateOutcome::PortableManualGuide {
                version: "2.0.0".to_owned(),
            },
        ] {
            let (state, feedback) = present_update_outcome(outcome).expect("有更新应有反馈");
            assert_eq!(state, UpdateCheckState::Available);
            assert!(state.has_update());
            assert!(feedback.is_some());
        }
        let (state, feedback) =
            present_update_outcome(UpdateOutcome::Failed).expect("失败应有反馈");
        assert_eq!(state, UpdateCheckState::Failed);
        assert!(!state.has_update());
        assert!(feedback.is_some_and(|item| item.kind == FeedbackKind::Error));
    }

    /// 更新对话框模态辅助在正常返回与 panic 展开后都归还计数，避免父窗口永久不隐藏。
    #[test]
    fn update_modal_helper_releases_count_on_return_and_panic() {
        let _serial = super::super::super::native_services::modal::modal_test_lock();
        assert!(!super::super::super::native_services::native_modal_active());
        let active_inside =
            with_update_modal(super::super::super::native_services::native_modal_active);
        assert!(active_inside);
        assert!(!super::super::super::native_services::native_modal_active());
        let panicked = std::panic::catch_unwind(|| {
            with_update_modal(|| panic!("模拟更新对话框异常"));
        });
        assert!(panicked.is_err());
        assert!(!super::super::super::native_services::native_modal_active());
    }

    /// rfd 按钮结果映射对关闭/取消和自定义按钮标签保持保守，避免误触发安装。
    #[test]
    fn rfd_result_mapping_is_conservative() {
        let info = DialogRequest {
            title: "T".to_owned(),
            message: "M".to_owned(),
            primary: None,
            secondary: None,
            cancel: None,
        };
        assert_eq!(
            map_rfd_result(&info, rfd::MessageDialogResult::Ok),
            DialogAction::Primary
        );
        assert_eq!(
            map_rfd_result(&info, rfd::MessageDialogResult::Cancel),
            DialogAction::Cancel
        );
        let two = DialogRequest {
            title: "T".to_owned(),
            message: "M".to_owned(),
            primary: Some("下载".to_owned()),
            secondary: None,
            cancel: Some("稍后".to_owned()),
        };
        assert_eq!(
            map_rfd_result(&two, rfd::MessageDialogResult::Custom("下载".to_owned())),
            DialogAction::Primary
        );
        assert_eq!(
            map_rfd_result(&two, rfd::MessageDialogResult::Custom("稍后".to_owned())),
            DialogAction::Cancel
        );
        assert_eq!(
            map_rfd_result(&two, rfd::MessageDialogResult::Cancel),
            DialogAction::Cancel
        );
        let three = DialogRequest {
            title: "T".to_owned(),
            message: "M".to_owned(),
            primary: Some("打开安装程序".to_owned()),
            secondary: Some("打开所在文件夹".to_owned()),
            cancel: Some("稍后".to_owned()),
        };
        assert_eq!(
            map_rfd_result(&three, rfd::MessageDialogResult::Yes),
            DialogAction::Primary
        );
        assert_eq!(
            map_rfd_result(&three, rfd::MessageDialogResult::No),
            DialogAction::Secondary
        );
        assert_eq!(
            map_rfd_result(
                &three,
                rfd::MessageDialogResult::Custom("打开所在文件夹".to_owned())
            ),
            DialogAction::Secondary
        );
        assert_eq!(
            map_rfd_result(&three, rfd::MessageDialogResult::Cancel),
            DialogAction::Cancel
        );
        let ambiguous = DialogRequest {
            title: "T".to_owned(),
            message: "M".to_owned(),
            primary: Some("相同".to_owned()),
            secondary: None,
            cancel: Some("相同".to_owned()),
        };
        assert_eq!(
            map_rfd_result(
                &ambiguous,
                rfd::MessageDialogResult::Custom("相同".to_owned())
            ),
            DialogAction::Cancel
        );
    }
}
