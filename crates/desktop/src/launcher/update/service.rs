// @author kongweiguang

//! P24 手动更新检查、签名校验、限长下载与隔离暂存执行器。
//!
//! 本模块只负责后台逻辑与状态转换，不触碰 GPUI 主线程：启用真实对话框的生产组合根在
//! `runtime` 子模块中通过 `UpdateUi` / `InstallerLauncher` 注入；测试一律使用内存对话框、
//! 隔离传输与临时目录，永不弹到用户桌面。下载写入环境隔离的缓存暂存目录，校验完成后必须
//! 由用户在对话框中明确选择“打开安装程序”才调用平台打开动作；程序自身不替换正在运行的文件，
//! 也不修改用户配置、插件或数据库。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use runba_application::CancelToken;
use runba_market_signature::MAX_SEQUENCE;
use runba_plugin_center::{FetchError, FetchErrorKind, FetchOptions, MarketTransport};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::manifest::{
    Artifact, MANIFEST_FILE_NAME, MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, Manifest, ManifestError,
    ManifestErrorKind, SIGNATURE_FILE_NAME, SequenceDecision, TargetPlatform, UpdateSource,
    VerifiedManifest, compare_sequence, hex_lower, verify_update_signature,
};

/// 防回滚状态文件名；存放在环境数据目录下的 `update/` 子目录，缓存清理不应丢失它。
const STATE_FILE_NAME: &str = "state.json";
/// 状态文件格式版本；与更新清单 v1 分开演进。
const STATE_SCHEMA_VERSION: u32 = 1;
/// 状态文件大小上限，避免损坏文件导致无界读取。
const MAX_STATE_BYTES: u64 = 8 * 1024;
/// 暂存临时文件前缀，只允许清理本模块自己创建的半成品。
const TEMP_FILE_PREFIX: &str = ".part-";
/// 临时文件名随机后缀长度（字节）。
const TEMP_RANDOM_BYTES: usize = 8;
/// 独立进程内自增序号，避免同一进程并发测试/重试产生同名临时文件。
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// 更新界面语言；跟随系统区域设置解析为简体中文或英文，不在更新模块持久化用户设置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateLocale {
    ZhCn,
    EnUs,
}

impl UpdateLocale {
    /// 把系统 BCP-47 风格标签解析为双语之一；中文开头用简体中文，其余回退英文。
    pub(crate) fn from_tag(tag: &str) -> Self {
        if tag.trim().to_ascii_lowercase().starts_with("zh") {
            Self::ZhCn
        } else {
            Self::EnUs
        }
    }

    /// 是否使用简体中文文案，供平台名称等共享格式化函数复用同一判断。
    fn is_zh(self) -> bool {
        self == Self::ZhCn
    }
}

/// 对话框按钮集合选择；三按钮只用于“已暂存后可打开安装程序/文件夹/稍后”场景。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogAction {
    Primary,
    Secondary,
    Cancel,
}

/// 与具体 UI 无关的对话框请求；生产用 `rfd` 原生消息框，测试记录请求并返回脚本动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DialogRequest {
    pub(crate) title: String,
    pub(crate) message: String,
    pub(crate) primary: Option<String>,
    pub(crate) secondary: Option<String>,
    pub(crate) cancel: Option<String>,
}

/// 用户可见反馈端口；实现必须允许在后台阻塞线程调用，且不能触碰 GPUI 实体。
pub(crate) trait UpdateUi: Send + Sync {
    /// 展示一条更新相关消息并返回用户选择；关闭窗口/对话框实现方必须映射为 Cancel。
    fn ask(&self, request: &DialogRequest) -> DialogAction;
}

/// 当前 Runba 的安装形态；便携版绝不能走已安装版安装包或覆盖便携 data。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InstallationMode {
    Installed,
    Portable,
}

/// 已安装版交接失败分类：校验失败必须阻断且只能重新检查下载，不能引导打开存疑文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HandoffError {
    /// 实际路径、来源、类型或摘要校验失败：阻断打开并删除存疑暂存，只允许重新检查下载。
    Verification(String),
    /// 交接 helper/退出协调启动失败：此前暂存已通过校验，可提示手动退出后运行已验证包或重新检查下载。
    Unavailable(String),
}

impl HandoffError {
    /// 返回用于诊断/提示的已清理单行原因；当前仅隔离测试核对错误分类。
    #[cfg(test)]
    pub(crate) fn reason(&self) -> &str {
        match self {
            Self::Verification(reason) | Self::Unavailable(reason) => reason,
        }
    }
}

/// 平台安装程序/文件夹交接端口；生产走有序退出后安装器交接流程，测试记录调用而不启动进程。
pub(crate) trait InstallerLauncher: Send + Sync {
    /// 返回当前运行形态；默认按已安装版处理，便携版实现必须显式覆盖。
    fn installation_mode(&self) -> InstallationMode {
        InstallationMode::Installed
    }

    /// 已安装版在用户明确同意并完成完整性校验后，安排有序退出并交接安装器。
    ///
    /// 返回 `Ok(())` 只表示已将可信参数交给退出后的交接流程并请求本实例有序退出，
    /// 不表示安装器已经打开；校验失败必须返回 `Verification` 且不得打开/引导打开文件。
    fn handoff_installed(&self, path: &Path, artifact: &Artifact) -> Result<(), HandoffError>;

    /// 打开暂存目录，便于用户稍后手动运行安装程序。
    fn open_folder(&self, path: &Path) -> Result<(), String>;
}

/// 状态目录与暂存目录分离：状态放数据目录，安装包与临时文件放缓存目录。
#[derive(Clone, Debug)]
pub(crate) struct UpdatePaths {
    pub(crate) state_dir: PathBuf,
    pub(crate) cache_dir: PathBuf,
}

impl UpdatePaths {
    /// 显式传入两个环境隔离根目录；正式组合根分别传 `data_dir/update` 与 `cache_dir/update`。
    pub(crate) fn new(state_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            cache_dir: cache_dir.into(),
        }
    }
}

/// 反序列化/序列化用的序号状态；字段严格，损坏状态必须失败关闭而不是当成首次使用。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredState {
    schema_version: u32,
    last_sequence: u64,
    last_manifest_sha256: String,
}

/// 内部执行失败分类；对话框按分类生成双语友好文案，不直接暴露网络响应或凭据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EngineError {
    Cancelled,
    Offline,
    Server(u16),
    TooLarge,
    Manifest(ManifestError),
    SizeMismatch(String),
    DigestMismatch(String),
    State(String),
    Storage(String),
    Launcher(String),
}

/// 一次手动检查的终态；供测试和组合根未来接入界面提示时区分结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpdateOutcome {
    Unconfigured {
        invalid: bool,
    },
    UnsupportedPlatform,
    UpToDate {
        current: String,
    },
    Declined,
    Cancelled,
    Deferred {
        staged_path: PathBuf,
    },
    FolderOpened {
        staged_path: PathBuf,
    },
    /// 已安装版已安排有序退出后交接安装器；父进程不假报安装器已打开。
    HandoffRequested {
        staged_path: PathBuf,
    },
    /// 便携版发现新版本，仅展示保留 data/ 的手动升级步骤，不下载安装版安装包。
    PortableManualGuide {
        version: String,
    },
    Failed,
}

/// 共享执行器后台运行的更新引擎；不持有运行时或主线程 UI，只通过注入端口交互。
pub(crate) struct UpdateEngine {
    source: UpdateSource,
    transport: Arc<dyn MarketTransport>,
    paths: UpdatePaths,
    current_version: Version,
    target: Option<TargetPlatform>,
    ui: Arc<dyn UpdateUi>,
    launcher: Arc<dyn InstallerLauncher>,
}

impl UpdateEngine {
    /// 组装执行器；所有依赖显式注入，便于测试用临时密钥/隔离传输替换生产配置。
    pub(crate) fn new(
        source: UpdateSource,
        transport: Arc<dyn MarketTransport>,
        paths: UpdatePaths,
        current_version: Version,
        target: Option<TargetPlatform>,
        ui: Arc<dyn UpdateUi>,
        launcher: Arc<dyn InstallerLauncher>,
    ) -> Self {
        Self {
            source,
            transport,
            paths,
            current_version,
            target,
            ui,
            launcher,
        }
    }

    /// 执行一次完整的手动检查流程，包含失败重试、下载确认、暂存校验与明确安装确认。
    ///
    /// 循环只会在用户点击重试或首次进入流程时继续；取消令牌会在每次网络、写盘和对话框
    /// 前后检查，关闭取消或应用退出后不再进入下一步，也不弹出新的提示。
    pub(crate) fn run(&self, cancel: &CancelToken, locale: UpdateLocale) -> UpdateOutcome {
        if cancel.is_cancelled() {
            return UpdateOutcome::Cancelled;
        }
        match &self.source {
            UpdateSource::Unconfigured => {
                self.show_info(locale, self.unconfigured_message(locale, None));
                return UpdateOutcome::Unconfigured { invalid: false };
            }
            UpdateSource::Invalid(detail) => {
                let detail = detail.clone();
                self.show_info(locale, self.unconfigured_message(locale, Some(&detail)));
                return UpdateOutcome::Unconfigured { invalid: true };
            }
            UpdateSource::Configured { .. } => {}
        }
        let Some(target) = self.target else {
            self.show_info(locale, self.unsupported_message(locale, None));
            return UpdateOutcome::UnsupportedPlatform;
        };
        'outer: loop {
            if cancel.is_cancelled() {
                return UpdateOutcome::Cancelled;
            }
            let verified = match self.fetch_manifest(cancel, locale) {
                Ok(verified) => verified,
                Err(EngineError::Cancelled) => return UpdateOutcome::Cancelled,
                Err(error) => {
                    if cancel.is_cancelled() {
                        return UpdateOutcome::Cancelled;
                    }
                    if self.ask_retry(cancel, locale, &error) {
                        continue 'outer;
                    }
                    return if cancel.is_cancelled() {
                        UpdateOutcome::Cancelled
                    } else {
                        UpdateOutcome::Failed
                    };
                }
            };
            let Some(artifact) = verified.manifest.artifact_for(target) else {
                self.show_info(locale, self.unsupported_message(locale, Some(target)));
                return UpdateOutcome::UnsupportedPlatform;
            };
            let installation = self.launcher.installation_mode();
            if verified.manifest.version <= self.current_version {
                let message = match (locale, installation) {
                    (UpdateLocale::ZhCn, InstallationMode::Installed) => {
                        format!("当前已是最新版本 Runba {}。", self.current_version)
                    }
                    (UpdateLocale::EnUs, InstallationMode::Installed) => {
                        format!("Runba {} is up to date.", self.current_version)
                    }
                    (UpdateLocale::ZhCn, InstallationMode::Portable) => {
                        format!("当前便携版 Runba {} 已是最新版本。", self.current_version)
                    }
                    (UpdateLocale::EnUs, InstallationMode::Portable) => {
                        format!("Portable Runba {} is up to date.", self.current_version)
                    }
                };
                self.show_info(locale, message);
                return UpdateOutcome::UpToDate {
                    current: self.current_version.to_string(),
                };
            }
            if installation == InstallationMode::Portable {
                // 清单 v1 的 Windows 制品仍是安装版 setup；便携版不得下载或引导运行它。
                self.show_info(
                    locale,
                    self.portable_upgrade_message(locale, &verified.manifest),
                );
                return UpdateOutcome::PortableManualGuide {
                    version: verified.manifest.version.to_string(),
                };
            }
            let available = self.available_request(locale, &verified.manifest, artifact);
            if cancel.is_cancelled() {
                return UpdateOutcome::Cancelled;
            }
            let choice = self.ui.ask(&available);
            if cancel.is_cancelled() {
                return UpdateOutcome::Cancelled;
            }
            if choice != DialogAction::Primary {
                return UpdateOutcome::Declined;
            }
            let staged_path = match self.stage_artifact(&verified.manifest, artifact, cancel) {
                Ok(path) => path,
                Err(EngineError::Cancelled) => return UpdateOutcome::Cancelled,
                Err(error) => {
                    if cancel.is_cancelled() {
                        return UpdateOutcome::Cancelled;
                    }
                    if self.ask_retry(cancel, locale, &error) {
                        continue 'outer;
                    }
                    return if cancel.is_cancelled() {
                        UpdateOutcome::Cancelled
                    } else {
                        UpdateOutcome::Failed
                    };
                }
            };
            if cancel.is_cancelled() {
                return UpdateOutcome::Cancelled;
            }
            let mut action =
                self.ui
                    .ask(&self.staged_request(locale, &verified.manifest, &staged_path));
            if cancel.is_cancelled() {
                return UpdateOutcome::Cancelled;
            }
            loop {
                match action {
                    DialogAction::Primary => {
                        // 打开安装程序前重新核对暂存文件，防止对话框等待期间被替换或删改。
                        if let Err(error) =
                            self.verify_staged_artifact(&staged_path, artifact, cancel)
                        {
                            if matches!(error, EngineError::Cancelled) {
                                return UpdateOutcome::Cancelled;
                            }
                            if matches!(
                                error,
                                EngineError::SizeMismatch(_) | EngineError::DigestMismatch(_)
                            ) {
                                let _ = fs::remove_file(&staged_path);
                            }
                            if cancel.is_cancelled() {
                                return UpdateOutcome::Cancelled;
                            }
                            if self.ask_retry(cancel, locale, &error) {
                                continue 'outer;
                            }
                            return if cancel.is_cancelled() {
                                UpdateOutcome::Cancelled
                            } else {
                                UpdateOutcome::Failed
                            };
                        }
                        if cancel.is_cancelled() {
                            return UpdateOutcome::Cancelled;
                        }
                        match self.launcher.handoff_installed(&staged_path, artifact) {
                            Ok(()) => {
                                // 不假报安装器已打开：仅表示已安排有序退出与退出后交接。
                                return UpdateOutcome::HandoffRequested { staged_path };
                            }
                            Err(HandoffError::Verification(reason)) => {
                                // 校验失败阻断：删除存疑暂存，只允许重新检查下载，绝不打开/引导打开文件。
                                let _ = fs::remove_file(&staged_path);
                                let blocked = self.handoff_blocked_request(locale, &reason);
                                let choice = self.ui.ask(&blocked);
                                if cancel.is_cancelled() {
                                    return UpdateOutcome::Cancelled;
                                }
                                if choice == DialogAction::Primary {
                                    continue 'outer;
                                }
                                return if cancel.is_cancelled() {
                                    UpdateOutcome::Cancelled
                                } else {
                                    UpdateOutcome::Failed
                                };
                            }
                            Err(HandoffError::Unavailable(reason)) => {
                                if cancel.is_cancelled() {
                                    return UpdateOutcome::Cancelled;
                                }
                                // 交接程序启动失败（文件已由本引擎校验）：提供手动退出后运行已验证包或重试下载。
                                let fallback =
                                    self.handoff_fallback_request(locale, &staged_path, &reason);
                                let choice = self.ui.ask(&fallback);
                                if cancel.is_cancelled() {
                                    return UpdateOutcome::Cancelled;
                                }
                                match choice {
                                    DialogAction::Primary => {
                                        let folder = staged_path
                                            .parent()
                                            .map(Path::to_path_buf)
                                            .unwrap_or_else(|| staged_path.clone());
                                        match self.launcher.open_folder(&folder) {
                                            Ok(()) => {
                                                return UpdateOutcome::FolderOpened { staged_path };
                                            }
                                            Err(error) => {
                                                if !self.ask_retry(
                                                    cancel,
                                                    locale,
                                                    &EngineError::Launcher(error),
                                                ) {
                                                    return if cancel.is_cancelled() {
                                                        UpdateOutcome::Cancelled
                                                    } else {
                                                        UpdateOutcome::Failed
                                                    };
                                                }
                                                return UpdateOutcome::Failed;
                                            }
                                        }
                                    }
                                    DialogAction::Secondary => continue 'outer,
                                    DialogAction::Cancel => {
                                        return if cancel.is_cancelled() {
                                            UpdateOutcome::Cancelled
                                        } else {
                                            UpdateOutcome::Failed
                                        };
                                    }
                                }
                            }
                        }
                    }
                    DialogAction::Secondary => {
                        let folder = staged_path
                            .parent()
                            .map(Path::to_path_buf)
                            .unwrap_or_else(|| staged_path.clone());
                        match self.launcher.open_folder(&folder) {
                            Ok(()) => {
                                return UpdateOutcome::FolderOpened { staged_path };
                            }
                            Err(error) => {
                                let error = EngineError::Launcher(error);
                                if !self.ask_retry(cancel, locale, &error) {
                                    return if cancel.is_cancelled() {
                                        UpdateOutcome::Cancelled
                                    } else {
                                        UpdateOutcome::Failed
                                    };
                                }
                                action = DialogAction::Secondary;
                            }
                        }
                    }
                    DialogAction::Cancel => {
                        return UpdateOutcome::Deferred { staged_path };
                    }
                }
            }
        }
    }

    /// 拉取固定入口清单与签名，完成验签、结构校验、序号防回滚与状态推进。
    fn fetch_manifest(
        &self,
        cancel: &CancelToken,
        _locale: UpdateLocale,
    ) -> Result<VerifiedManifest, EngineError> {
        let Some((base_url, keyring)) = self.source.configured_parts() else {
            return Err(EngineError::Cancelled);
        };
        let manifest_url = format!("{base_url}/{MANIFEST_FILE_NAME}");
        let signature_url = format!("{base_url}/{SIGNATURE_FILE_NAME}");
        let manifest_bytes = self.fetch_bytes(&manifest_url, MAX_MANIFEST_BYTES as u64, cancel)?;
        let signature_bytes =
            self.fetch_bytes(&signature_url, MAX_SIGNATURE_BYTES as u64, cancel)?;
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let signature_text = std::str::from_utf8(&signature_bytes).map_err(|_| {
            EngineError::Manifest(ManifestError::new(
                ManifestErrorKind::SignatureFormat,
                "更新签名文件不是合法 UTF-8",
            ))
        })?;
        let verified = verify_update_signature(&manifest_bytes, signature_text, keyring)
            .map_err(EngineError::Manifest)?;
        let state_path = self.paths.state_dir.join(STATE_FILE_NAME);
        let existing = load_state(&state_path)?;
        let decision = match &existing {
            Some(last) => compare_sequence(
                verified.manifest.sequence,
                &verified.manifest_sha256,
                last.last_sequence,
                &last.last_manifest_sha256,
            )
            .map_err(EngineError::Manifest)?,
            None => SequenceDecision::Ahead,
        };
        if decision == SequenceDecision::Ahead {
            let next = StoredState {
                schema_version: STATE_SCHEMA_VERSION,
                last_sequence: verified.manifest.sequence,
                last_manifest_sha256: verified.manifest_sha256.clone(),
            };
            save_state(&self.paths.state_dir, &state_path, &next)?;
        }
        Ok(verified)
    }

    /// 通过可信传输读取有界字节；所有传输错误映射为稳定分类，不原样显示市场层文案。
    fn fetch_bytes(
        &self,
        url: &str,
        max_bytes: u64,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, EngineError> {
        let mut bytes = Vec::new();
        let mut progress = |_: u64, _: Option<u64>| {};
        let result = {
            let mut sink = |chunk: &[u8]| {
                if cancel.is_cancelled() {
                    return Err(FetchError::new(FetchErrorKind::Cancelled, "cancelled"));
                }
                bytes.extend_from_slice(chunk);
                Ok(())
            };
            self.transport.fetch(
                FetchOptions {
                    url,
                    max_bytes,
                    cancel,
                    on_progress: &mut progress,
                },
                &mut sink,
            )
        };
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        result.map_err(map_fetch_error)?;
        if bytes.len() as u64 > max_bytes {
            return Err(EngineError::TooLarge);
        }
        Ok(bytes)
    }

    /// 核对暂存文件仍是隔离目录中的普通文件且大小/SHA-256 与签名清单一致。
    ///
    /// 复用已有暂存、落定后回读与打开安装程序前都调用这一处，避免校验与使用之间被替换。
    fn verify_staged_artifact(
        &self,
        path: &Path,
        artifact: &Artifact,
        cancel: &CancelToken,
    ) -> Result<(), EngineError> {
        let metadata = fs::symlink_metadata(path)
            .map_err(|error| EngineError::Storage(format!("无法检查暂存文件：{error}")))?;
        if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
            return Err(EngineError::Storage(
                "暂存路径不是普通文件，拒绝使用".to_owned(),
            ));
        }
        if metadata.len() != artifact.size {
            return Err(EngineError::SizeMismatch(format!(
                "暂存文件大小 {} 与清单 {} 不一致",
                metadata.len(),
                artifact.size
            )));
        }
        let digest = hash_file(path, cancel)?;
        if digest != artifact.sha256 {
            return Err(EngineError::DigestMismatch(
                "暂存文件 SHA-256 与清单不一致".to_owned(),
            ));
        }
        Ok(())
    }

    /// 下载或复用已暂存的安装包，强制长度/摘要校验并在落定后回读磁盘摘要。
    fn stage_artifact(
        &self,
        manifest: &Manifest,
        artifact: &Artifact,
        cancel: &CancelToken,
    ) -> Result<PathBuf, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let staging_root = self.paths.cache_dir.join("staging");
        let tmp_dir = self.paths.cache_dir.join("tmp");
        prepare_isolated_dir(&staging_root)?;
        prepare_isolated_dir(&tmp_dir)?;
        let version_dir = staging_root.join(manifest.version.to_string());
        prepare_isolated_dir(&version_dir)?;
        let final_path = version_dir.join(&artifact.file_name);
        match fs::symlink_metadata(&final_path) {
            Ok(metadata)
                if metadata.file_type().is_file() && !metadata.file_type().is_symlink() =>
            {
                match self.verify_staged_artifact(&final_path, artifact, cancel) {
                    Ok(()) => return Ok(final_path),
                    Err(EngineError::Cancelled) => return Err(EngineError::Cancelled),
                    Err(EngineError::SizeMismatch(_) | EngineError::DigestMismatch(_)) => {
                        if cancel.is_cancelled() {
                            return Err(EngineError::Cancelled);
                        }
                        fs::remove_file(&final_path).map_err(|error| {
                            EngineError::Storage(format!("无法移除旧暂存文件：{error}"))
                        })?;
                    }
                    Err(error) => return Err(error),
                }
            }
            Ok(_) => {
                return Err(EngineError::Storage(
                    "暂存路径不是普通文件，拒绝覆盖".to_owned(),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(EngineError::Storage(format!("无法检查暂存路径：{error}")));
            }
        }
        cleanup_stale_parts(&tmp_dir);
        let (temp_path, mut file) = create_temp_file(&tmp_dir)?;
        let mut guard = TempGuard::new(temp_path.clone());
        let mut hasher = Sha256::new();
        let mut received = 0u64;
        let mut sink_error: Option<String> = None;
        let result = {
            let mut sink = |chunk: &[u8]| {
                if cancel.is_cancelled() {
                    return Err(FetchError::new(FetchErrorKind::Cancelled, "cancelled"));
                }
                let next = received.saturating_add(chunk.len() as u64);
                if next > artifact.size {
                    return Err(FetchError::new(
                        FetchErrorKind::TooLarge,
                        "响应超过清单声明大小",
                    ));
                }
                if let Err(error) = file.write_all(chunk) {
                    sink_error = Some(format!("写入隔离暂存失败：{error}"));
                    return Err(FetchError::new(
                        FetchErrorKind::Network,
                        "staging write failed",
                    ));
                }
                hasher.update(chunk);
                received = next;
                Ok(())
            };
            let mut progress = |_: u64, _: Option<u64>| {};
            self.transport.fetch(
                FetchOptions {
                    url: &artifact.url,
                    max_bytes: artifact.size,
                    cancel,
                    on_progress: &mut progress,
                },
                &mut sink,
            )
        };
        if let Some(detail) = sink_error {
            return Err(EngineError::Storage(detail));
        }
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        result.map_err(map_fetch_error)?;
        if received != artifact.size {
            return Err(EngineError::SizeMismatch(format!(
                "期望 {} 字节，实际 {received} 字节",
                artifact.size
            )));
        }
        let digest = hex_lower(&hasher.finalize());
        if digest != artifact.sha256 {
            return Err(EngineError::DigestMismatch(
                "SHA-256 与签名清单不一致".to_owned(),
            ));
        }
        file.sync_all()
            .map_err(|error| EngineError::Storage(format!("同步暂存文件失败：{error}")))?;
        drop(file);
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        fs::rename(&temp_path, &final_path)
            .map_err(|error| EngineError::Storage(format!("移入隔离暂存失败：{error}")))?;
        guard.defuse();
        if let Err(error) = self.verify_staged_artifact(&final_path, artifact, cancel) {
            let _ = fs::remove_file(&final_path);
            return Err(error);
        }
        Ok(final_path)
    }

    /// 展示仅告知类的双语消息；关闭对话框等价于确认已知晓，不触发任何后续动作。
    fn show_info(&self, locale: UpdateLocale, message: String) {
        let _ = self.ui.ask(&DialogRequest {
            title: dialog_title(locale),
            message,
            primary: None,
            secondary: None,
            cancel: None,
        });
    }

    /// 失败提示带重试/取消两个按钮；只有用户选择重试且未取消时才返回 true。
    fn ask_retry(&self, cancel: &CancelToken, locale: UpdateLocale, error: &EngineError) -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        let request = DialogRequest {
            title: dialog_title(locale),
            message: failure_message(locale, error, self.launcher.installation_mode()),
            primary: Some(tr(locale, "重试", "Retry").to_owned()),
            secondary: None,
            cancel: Some(tr(locale, "取消", "Cancel").to_owned()),
        };
        let action = self.ui.ask(&request);
        action == DialogAction::Primary && !cancel.is_cancelled()
    }

    /// 未配置或配置无效时的说明，明确给出可信渠道手动升级方法，避免让用户以为功能损坏。
    fn unconfigured_message(&self, locale: UpdateLocale, detail: Option<&str>) -> String {
        let manual = manual_upgrade_text(locale, self.target, self.launcher.installation_mode());
        match locale {
            UpdateLocale::ZhCn => match detail {
                Some(detail) => format!(
                    "当前构建的更新源配置不完整或无效（{detail}），无法在线检查更新。\n\n{manual}"
                ),
                None => format!("当前构建未配置更新源，无法在线检查更新。\n\n{manual}"),
            },
            UpdateLocale::EnUs => match detail {
                Some(_) => format!(
                    "This build does not have a valid update source configured, so online update checks are unavailable.\n\n{manual}"
                ),
                None => format!(
                    "This build has no update source configured, so online update checks are unavailable.\n\n{manual}"
                ),
            },
        }
    }

    /// 当前平台没有对应制品时的说明，强调不会下载其他平台或架构的安装包。
    fn unsupported_message(&self, locale: UpdateLocale, target: Option<TargetPlatform>) -> String {
        let manual = manual_upgrade_text(
            locale,
            target.or(self.target),
            self.launcher.installation_mode(),
        );
        let platform = target
            .or(self.target)
            .map(|target| target.display_name(locale.is_zh()))
            .unwrap_or_else(|| match locale {
                UpdateLocale::ZhCn => std::env::consts::OS.to_owned(),
                UpdateLocale::EnUs => std::env::consts::OS.to_owned(),
            });
        match locale {
            UpdateLocale::ZhCn => format!(
                "当前平台（{platform}）没有可用的更新安装包，未下载其他架构的文件。\n\n{manual}"
            ),
            UpdateLocale::EnUs => format!(
                "No update package is available for this platform ({platform}); no package for another architecture was downloaded.\n\n{manual}"
            ),
        }
    }

    /// 组装“发现可用更新”的确认请求，展示版本、发布说明与包大小，按钮为下载并暂存/稍后。
    fn available_request(
        &self,
        locale: UpdateLocale,
        manifest: &Manifest,
        artifact: &Artifact,
    ) -> DialogRequest {
        let notes = manifest
            .notes_for(locale.is_zh())
            .map(|notes| format!("\n\n{notes}"))
            .unwrap_or_default();
        let size = format_size(artifact.size);
        let message = match locale {
            UpdateLocale::ZhCn => format!(
                "发现新版本 Runba {}（当前 {}）。{notes}\n\n安装包大小：{size}。是否下载并暂存到隔离目录？下载后仍需你明确确认才会打开安装程序。",
                manifest.version, self.current_version
            ),
            UpdateLocale::EnUs => format!(
                "Runba {} is available (current {}).{notes}\n\nPackage size: {size}. Download and stage it in an isolated directory? Nothing runs until you explicitly confirm after download.",
                manifest.version, self.current_version
            ),
        };
        DialogRequest {
            title: dialog_title(locale),
            message,
            primary: Some(tr(locale, "下载并暂存", "Download and stage").to_owned()),
            secondary: None,
            cancel: Some(tr(locale, "稍后", "Later").to_owned()),
        }
    }

    /// 组装“已校验暂存”的确认请求：用户必须明确同意先有序退出再交接安装器。
    fn staged_request(
        &self,
        locale: UpdateLocale,
        manifest: &Manifest,
        staged_path: &Path,
    ) -> DialogRequest {
        let location = staged_path.display();
        let message = match locale {
            UpdateLocale::ZhCn => format!(
                "Runba {} 已下载、通过签名与摘要校验并暂存在隔离目录。\n\n位置：{location}\n\n是否安排有序退出 Runba，并在退出完成后打开平台安装程序？点击后先请求 Runba 正常退出，确认退出后才运行安装包；不会强杀进程，也不会后台静默安装。",
                manifest.version
            ),
            UpdateLocale::EnUs => format!(
                "Runba {} has been downloaded, verified, and staged in an isolated directory.\n\nLocation: {location}\n\nExit Runba in an orderly way and open the platform installer after exit? Runba is asked to exit normally first; the installer starts only after exit is confirmed. Nothing is force-killed or installed silently.",
                manifest.version
            ),
        };
        DialogRequest {
            title: dialog_title(locale),
            message,
            primary: Some(tr(locale, "退出并打开安装程序", "Exit and open installer").to_owned()),
            secondary: Some(tr(locale, "打开所在文件夹", "Show folder").to_owned()),
            cancel: Some(tr(locale, "稍后", "Later").to_owned()),
        }
    }

    /// 便携版发现新版本时只给出保留 data/ 的手动升级步骤，不提供安装版安装包下载或打开。
    fn portable_upgrade_message(&self, locale: UpdateLocale, manifest: &Manifest) -> String {
        let notes = manifest
            .notes_for(locale.is_zh())
            .map(|notes| format!("\n\n{notes}"))
            .unwrap_or_default();
        match locale {
            UpdateLocale::ZhCn => format!(
                "发现新版本 Runba {}（当前 {}）。{notes}\n\n便携版请手动升级：请从可信发行渠道下载对应版本的 Windows 便携 ZIP，完全退出 Runba 后解压并替换程序文件，同时保留现有便携目录中的 data/ 目录与 Runba.portable 标记（配置、插件和历史都在 data/ 中）。不要运行安装版 setup.exe，以免安装第二份程序或覆盖数据。",
                manifest.version, self.current_version
            ),
            UpdateLocale::EnUs => format!(
                "Runba {} is available (current {}).{notes}\n\nPortable upgrade: obtain the Windows portable ZIP for this version from a trusted release channel, quit Runba completely, then extract and replace the program files while keeping the existing data/ directory and Runba.portable marker (settings, plugins, and history live in data/). Do not run the installed-version setup.exe; it would install a separate copy or risk overwriting data.",
                manifest.version, self.current_version
            ),
        }
    }

    /// 暂存路径/来源/类型/摘要校验失败的阻断提示：不显示文件路径、不提供打开文件夹，只允许重新检查下载。
    fn handoff_blocked_request(&self, locale: UpdateLocale, reason: &str) -> DialogRequest {
        let reason = sanitize_reason(reason);
        let message = match locale {
            UpdateLocale::ZhCn => format!(
                "安装包路径、来源或完整性校验失败，已阻断打开（{reason}）。\n\nRunba 不会打开或引导运行该文件。请重新检查更新并下载，或从可信发行渠道手动升级。"
            ),
            UpdateLocale::EnUs => format!(
                "Installer path, source, or integrity verification failed; opening is blocked ({reason}).\n\nRunba will not open or direct you to run this file. Check for updates and download again, or upgrade manually from a trusted release channel."
            ),
        };
        DialogRequest {
            title: dialog_title(locale),
            message,
            primary: Some(tr(locale, "重新检查下载", "Check and download again").to_owned()),
            secondary: None,
            cancel: Some(tr(locale, "取消", "Cancel").to_owned()),
        }
    }

    /// 交接 helper 启动失败的降级提示：文件此前已校验，允许打开暂存文件夹或重新检查下载，不假报完成。
    fn handoff_fallback_request(
        &self,
        locale: UpdateLocale,
        staged_path: &Path,
        reason: &str,
    ) -> DialogRequest {
        let location = staged_path.display();
        let reason = sanitize_reason(reason);
        let message = match locale {
            UpdateLocale::ZhCn => format!(
                "未能启动退出交接程序（{reason}）。\n\nRunba 未被强杀，也未执行任何安装。请手动退出 Runba，再运行此前已通过完整性校验的暂存安装程序完成升级：\n{location}\n\n安装与回滚仍由平台安装包处理，程序不会自动安装。"
            ),
            UpdateLocale::EnUs => format!(
                "Could not start the exit handoff helper ({reason}).\n\nRunba was not force-killed and no installation was started. Quit Runba manually, then run the previously verified staged installer to upgrade:\n{location}\n\nInstallation and rollback remain handled by the platform installer; nothing is installed automatically."
            ),
        };
        DialogRequest {
            title: dialog_title(locale),
            message,
            primary: Some(tr(locale, "打开所在文件夹", "Show folder").to_owned()),
            secondary: Some(tr(locale, "重新检查下载", "Check and download again").to_owned()),
            cancel: Some(tr(locale, "关闭", "Close").to_owned()),
        }
    }
}

/// 将传输层错误映射为更新分类，屏蔽插件市场文案并区分离线/HTTP/超限。
fn map_fetch_error(error: FetchError) -> EngineError {
    match error.kind {
        FetchErrorKind::Cancelled => EngineError::Cancelled,
        FetchErrorKind::Network => EngineError::Offline,
        FetchErrorKind::HttpStatus(code) => EngineError::Server(code),
        FetchErrorKind::TooLarge => EngineError::TooLarge,
        FetchErrorKind::InvalidUrl => EngineError::Manifest(ManifestError::new(
            ManifestErrorKind::UnsafeUrl,
            error.message,
        )),
    }
}

/// 对话框标题保持产品名与用途简洁一致。
fn dialog_title(locale: UpdateLocale) -> String {
    match locale {
        UpdateLocale::ZhCn => "Runba 更新".to_owned(),
        UpdateLocale::EnUs => "Runba Update".to_owned(),
    }
}

/// 选择当前语言短文案；所有按钮与固定标签集中在此，避免各分支拼写不一致。
fn tr(locale: UpdateLocale, zh: &'static str, en: &'static str) -> &'static str {
    match locale {
        UpdateLocale::ZhCn => zh,
        UpdateLocale::EnUs => en,
    }
}

/// 生成双语手动升级指引：已安装版引导退出后运行平台安装包，便携版只引导保留 data/ 的便携 ZIP 手动替换。
fn manual_upgrade_text(
    locale: UpdateLocale,
    target: Option<TargetPlatform>,
    installation: InstallationMode,
) -> String {
    let platform = match target {
        Some(target) => target.display_name(locale.is_zh()),
        None => match locale {
            UpdateLocale::ZhCn => "当前平台".to_owned(),
            UpdateLocale::EnUs => "this platform".to_owned(),
        },
    };
    match installation {
        InstallationMode::Installed => match locale {
            UpdateLocale::ZhCn => format!(
                "手动升级：请从可信发行渠道获取适用于 {platform} 的 Runba 安装包，退出 Runba 后运行平台安装程序；升级与回滚由安装包处理，不会删除你的配置和插件数据。"
            ),
            UpdateLocale::EnUs => format!(
                "Manual upgrade: obtain the Runba installer for {platform} from a trusted release channel, quit Runba, then run the platform installer. The installer handles upgrade and rollback and keeps your settings and plugin data."
            ),
        },
        InstallationMode::Portable => match locale {
            UpdateLocale::ZhCn => format!(
                "便携版手动升级：请从可信发行渠道获取适用于 {platform} 的 Runba 便携 ZIP，完全退出 Runba 后解压并替换程序文件，同时保留便携目录中的 data/ 目录与 Runba.portable 标记；不要运行安装版 setup.exe，以免安装第二份程序或覆盖数据。"
            ),
            UpdateLocale::EnUs => format!(
                "Portable upgrade: obtain the Runba portable ZIP for {platform} from a trusted release channel, quit Runba completely, then extract and replace the program files while keeping the existing data/ directory and Runba.portable marker. Do not run the installed-version setup.exe; it would install a separate copy or risk overwriting data."
            ),
        },
    }
}

/// 把内部失败分类转为简洁双语提示；离线单独成句，其余都提示可重试或适合当前安装形态的手动升级。
fn failure_message(
    locale: UpdateLocale,
    error: &EngineError,
    installation: InstallationMode,
) -> String {
    match error {
        EngineError::Offline => match locale {
            UpdateLocale::ZhCn => format!(
                "无法连接更新服务，可能处于离线状态。请检查网络后重试。\n\n{}",
                manual_upgrade_text(locale, None, installation)
            ),
            UpdateLocale::EnUs => format!(
                "Cannot reach the update service; you may be offline. Check your network and retry.\n\n{}",
                manual_upgrade_text(locale, None, installation)
            ),
        },
        _ => {
            let detail = failure_detail(locale, error);
            match locale {
                UpdateLocale::ZhCn => format!(
                    "检查更新失败：{detail}。可重试。\n\n{}",
                    manual_upgrade_text(locale, None, installation)
                ),
                UpdateLocale::EnUs => format!(
                    "Update check failed: {detail}. You can retry.\n\n{}",
                    manual_upgrade_text(locale, None, installation)
                ),
            }
        }
    }
}

/// 生成失败原因短句；只描述本地可确认的分类，不回显响应正文、URL 或私钥材料。
fn failure_detail(locale: UpdateLocale, error: &EngineError) -> String {
    match error {
        EngineError::Cancelled => "已取消 / cancelled".to_owned(),
        EngineError::Offline => "无法连接更新服务 / cannot reach update service".to_owned(),
        EngineError::Server(code) => match locale {
            UpdateLocale::ZhCn => format!("更新服务器返回 HTTP {code}"),
            UpdateLocale::EnUs => format!("update server returned HTTP {code}"),
        },
        EngineError::TooLarge => match locale {
            UpdateLocale::ZhCn => "更新文件超过允许的大小上限".to_owned(),
            UpdateLocale::EnUs => "update file exceeds the size limit".to_owned(),
        },
        EngineError::Manifest(manifest_error) => match manifest_error.kind {
            ManifestErrorKind::SequenceRollback => match locale {
                UpdateLocale::ZhCn => {
                    "更新清单序号低于本地已保存序号，已拒绝可能的版本回退".to_owned()
                }
                UpdateLocale::EnUs => {
                    "update manifest sequence is lower than the saved sequence; rollback rejected"
                        .to_owned()
                }
            },
            ManifestErrorKind::SequenceConflict => match locale {
                UpdateLocale::ZhCn => "同一更新序号对应了不同的清单内容".to_owned(),
                UpdateLocale::EnUs => {
                    "the same update sequence has different manifest content".to_owned()
                }
            },
            ManifestErrorKind::UnsafeUrl => match locale {
                UpdateLocale::ZhCn => "更新地址不是受信任的公网 HTTPS 地址".to_owned(),
                UpdateLocale::EnUs => "update address is not a trusted public HTTPS URL".to_owned(),
            },
            _ => match locale {
                UpdateLocale::ZhCn => "更新清单签名或内容校验失败".to_owned(),
                UpdateLocale::EnUs => {
                    "update manifest signature or content verification failed".to_owned()
                }
            },
        },
        EngineError::SizeMismatch(_) => match locale {
            UpdateLocale::ZhCn => "下载大小与清单不一致".to_owned(),
            UpdateLocale::EnUs => "downloaded size does not match the manifest".to_owned(),
        },
        EngineError::DigestMismatch(_) => match locale {
            UpdateLocale::ZhCn => "下载文件摘要与清单不一致".to_owned(),
            UpdateLocale::EnUs => "downloaded file digest does not match the manifest".to_owned(),
        },
        EngineError::State(_) => match locale {
            UpdateLocale::ZhCn => "本地更新状态损坏，无法确认没有回退".to_owned(),
            UpdateLocale::EnUs => {
                "local update state is corrupted; rollback protection cannot be confirmed"
                    .to_owned()
            }
        },
        EngineError::Storage(_) => match locale {
            UpdateLocale::ZhCn => "无法写入隔离暂存目录".to_owned(),
            UpdateLocale::EnUs => "cannot write to the isolated staging directory".to_owned(),
        },
        EngineError::Launcher(_) => match locale {
            UpdateLocale::ZhCn => "无法打开安装程序或所在文件夹".to_owned(),
            UpdateLocale::EnUs => "cannot open the installer or its folder".to_owned(),
        },
    }
}

/// 清理端口返回的单行原因，避免控制字符或过长文本污染对话框。
fn sanitize_reason(reason: &str) -> String {
    reason
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(160)
        .collect()
}

/// 以易读单位展示安装包大小，避免在对话框中直接显示大整数。
fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// 读取并校验状态文件；不存在视作首次使用，损坏、符号链接或越界都失败关闭。
fn load_state(path: &Path) -> Result<Option<StoredState>, EngineError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(EngineError::State(format!("无法读取更新状态：{error}")));
        }
    };
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err(EngineError::State("更新状态路径不是普通文件".to_owned()));
    }
    if metadata.len() > MAX_STATE_BYTES {
        return Err(EngineError::State("更新状态文件超过大小上限".to_owned()));
    }
    let bytes =
        fs::read(path).map_err(|error| EngineError::State(format!("读取更新状态失败：{error}")))?;
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Err(EngineError::State("更新状态文件不得包含 BOM".to_owned()));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| EngineError::State("更新状态文件不是合法 UTF-8".to_owned()))?;
    let state: StoredState = serde_json::from_str(text)
        .map_err(|error| EngineError::State(format!("更新状态文件不是合法 JSON：{error}")))?;
    if state.schema_version != STATE_SCHEMA_VERSION {
        return Err(EngineError::State(format!(
            "不支持的更新状态版本 {}",
            state.schema_version
        )));
    }
    if state.last_sequence == 0 || state.last_sequence > MAX_SEQUENCE {
        return Err(EngineError::State("更新状态序号超出安全范围".to_owned()));
    }
    if state.last_manifest_sha256.len() != 64
        || !state
            .last_manifest_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(EngineError::State(
            "更新状态摘要不是 64 位小写十六进制".to_owned(),
        ));
    }
    Ok(Some(state))
}

/// 原子写入状态文件：先写同目录临时文件并同步，再替换目标，失败清理临时文件。
fn save_state(state_dir: &Path, target: &Path, state: &StoredState) -> Result<(), EngineError> {
    prepare_isolated_dir(state_dir)?;
    let mut bytes = serde_json::to_vec_pretty(state)
        .map_err(|error| EngineError::State(format!("无法序列化更新状态：{error}")))?;
    bytes.push(b'\n');
    let temp = state_dir.join(format!(
        ".state.json.tmp-{}-{}",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::SeqCst)
    ));
    let write = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, target)?;
        Ok(())
    })();
    if let Err(error) = write {
        let _ = fs::remove_file(&temp);
        return Err(EngineError::State(format!("写入更新状态失败：{error}")));
    }
    Ok(())
}

/// 创建并核对隔离目录不是符号链接；避免暂存写入沿链接越界到用户目录。
fn prepare_isolated_dir(path: &Path) -> Result<(), EngineError> {
    fs::create_dir_all(path)
        .map_err(|error| EngineError::Storage(format!("创建隔离目录失败：{error}")))?;
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| EngineError::Storage(format!("检查隔离目录失败：{error}")))?;
    if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
        return Err(EngineError::Storage(format!(
            "隔离目录不是普通文件夹：{}",
            path.display()
        )));
    }
    Ok(())
}

/// 清理本模块上次中断遗留的半成品临时文件；只删除固定前缀文件，不触碰其他缓存内容。
fn cleanup_stale_parts(tmp_dir: &Path) {
    let Ok(entries) = fs::read_dir(tmp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(TEMP_FILE_PREFIX) {
            continue;
        }
        if entry
            .file_type()
            .map(|kind| kind.is_file() && !kind.is_symlink())
            .unwrap_or(false)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 在隔离临时目录用 `create_new` 创建唯一临时文件，返回路径与文件句柄。
fn create_temp_file(tmp_dir: &Path) -> Result<(PathBuf, File), EngineError> {
    let mut last_error = None;
    for _ in 0..4 {
        let mut random = [0u8; TEMP_RANDOM_BYTES];
        getrandom::fill(&mut random)
            .map_err(|_| EngineError::Storage("无法生成临时文件名随机数".to_owned()))?;
        let path = tmp_dir.join(format!(
            "{TEMP_FILE_PREFIX}{}-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::SeqCst),
            hex_lower(&random)
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last_error = Some(error);
            }
            Err(error) => {
                return Err(EngineError::Storage(format!(
                    "创建暂存临时文件失败：{error}"
                )));
            }
        }
    }
    Err(EngineError::Storage(format!(
        "无法创建唯一暂存临时文件：{}",
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "文件名冲突".to_owned())
    )))
}

/// 计算文件 SHA-256 并周期性检查取消；用于复用暂存文件前与落定后的回读校验。
fn hash_file(path: &Path, cancel: &CancelToken) -> Result<String, EngineError> {
    let mut file = File::open(path)
        .map_err(|error| EngineError::Storage(format!("读取暂存文件失败：{error}")))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let read = file
            .read(&mut buffer)
            .map_err(|error| EngineError::Storage(format!("读取暂存文件失败：{error}")))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

/// 临时文件守卫：任何失败、取消或提前返回都会删除半成品，只有成功改名后显式解除。
struct TempGuard {
    path: PathBuf,
    armed: bool,
}

impl TempGuard {
    /// 创建默认开启清理的守卫。
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    /// 成功移入最终暂存路径后解除清理，避免后续回读失败时误删其他路径。
    fn defuse(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempGuard {
    /// 作用域退出时删除未落定的临时文件；清理失败不影响原始错误。
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 安全读取对话框脚本/测试状态锁；中毒时仍返回内部数据，避免更新入口永久失效。
#[cfg(test)]
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::Mutex;

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use ed25519_dalek::{Signer, SigningKey};
    use runba_infrastructure::IsolatedWorkspace;
    use runba_market_signature::{KeyEntry, KeyRing, derive_key_id};
    use sha2::{Digest, Sha256};

    use super::super::manifest::{
        MAX_ARTIFACT_BYTES, TRUSTED_COMMENT_PREFIX, TargetArch, TargetOs, UpdateSource,
    };
    use super::*;

    const BASE_URL: &str = "https://updates.runba.dev";
    const MANIFEST_URL: &str = "https://updates.runba.dev/update-manifest.json";
    const SIGNATURE_URL: &str = "https://updates.runba.dev/update-manifest.json.minisig";

    /// 测试密钥与公钥环：固定公开种子仅用于隔离测试，生产配置会拒绝已知测试公钥。
    fn test_key(seed_byte: u8) -> (SigningKey, KeyRing, String) {
        let seed = [seed_byte; 32];
        let signing = SigningKey::from_bytes(&seed);
        let public_bytes = signing.verifying_key().to_bytes();
        let key_id = derive_key_id(&public_bytes);
        let mut blob = Vec::new();
        blob.extend_from_slice(b"Ed");
        blob.extend_from_slice(&key_id);
        blob.extend_from_slice(&public_bytes);
        let public_text = format!(
            "untrusted comment: runba update test key\n{}\n",
            STANDARD.encode(blob)
        );
        let keyring = KeyRing::new(vec![
            KeyEntry::active(&public_text).expect("测试公钥必须合法"),
        ])
        .expect("测试密钥环");
        (signing, keyring, public_text)
    }

    /// 与发布脚本一致的更新清单四行签名；仅供测试夹具使用。
    fn sign_manifest(signing: &SigningKey, bytes: &[u8], sequence: u64) -> String {
        let public_bytes = signing.verifying_key().to_bytes();
        let key_id = derive_key_id(&public_bytes);
        let signature = signing.sign(bytes).to_bytes();
        let mut blob = Vec::new();
        blob.extend_from_slice(b"Ed");
        blob.extend_from_slice(&key_id);
        blob.extend_from_slice(&signature);
        let trusted_comment = format!("{TRUSTED_COMMENT_PREFIX}{sequence}");
        let mut global_message = Vec::new();
        global_message.extend_from_slice(&signature);
        global_message.extend_from_slice(trusted_comment.as_bytes());
        let global = signing.sign(&global_message).to_bytes();
        format!(
            "untrusted comment: Runba update manifest signature\n{}\ntrusted comment: {}\n{}\n",
            STANDARD.encode(blob),
            trusted_comment,
            STANDARD.encode(global)
        )
    }

    /// 构造指定版本、序号与制品字节的清单 JSON；默认支持 windows-x64 当前测试目标。
    fn manifest_bytes(
        version: &str,
        sequence: u64,
        artifact_bytes: &[u8],
        artifact_name: &str,
        target_id: &str,
    ) -> Vec<u8> {
        let digest: [u8; 32] = Sha256::digest(artifact_bytes).into();
        let body = serde_json::json!({
            "schemaVersion": 1,
            "sequence": sequence,
            "version": version,
            "notes": { "zh-CN": "修复已知问题", "en-US": "Bug fixes" },
            "artifacts": {
                target_id: {
                    "url": format!("{BASE_URL}/{artifact_name}"),
                    "size": artifact_bytes.len() as u64,
                    "sha256": hex_lower(&digest)
                }
            }
        });
        serde_json::to_vec_pretty(&body).expect("序列化测试清单")
    }

    /// 可脚本化隔离传输：按 URL 返回字节/错误/阻塞/取消，不访问任何真实网络。
    struct FakeTransport {
        routes: Mutex<BTreeMap<String, Route>>,
        calls: Mutex<Vec<String>>,
    }

    enum Route {
        Bytes(Vec<u8>),
        Sequence(VecDeque<Result<Vec<u8>, FetchError>>),
    }

    enum FakeResponse {
        Bytes(Vec<u8>),
        Error(FetchError),
    }

    impl FakeTransport {
        /// 创建空路由表；缺失 URL 一律返回离线错误，避免误连网络。
        fn new() -> Self {
            Self {
                routes: Mutex::new(BTreeMap::new()),
                calls: Mutex::new(Vec::new()),
            }
        }

        /// 设置固定字节响应。
        fn insert_bytes(&self, url: &str, bytes: Vec<u8>) {
            lock(&self.routes).insert(url.to_owned(), Route::Bytes(bytes));
        }

        /// 设置按调用顺序变化的响应序列，用于首次离线重试成功场景。
        fn insert_sequence(&self, url: &str, items: Vec<Result<Vec<u8>, FetchError>>) {
            lock(&self.routes).insert(url.to_owned(), Route::Sequence(items.into_iter().collect()));
        }

        /// 返回已请求 URL 快照，断言重复点击未触发第二次传输。
        fn calls(&self) -> Vec<String> {
            lock(&self.calls).clone()
        }
    }

    impl MarketTransport for FakeTransport {
        /// 记录 URL 并按路由返回；路由可重复读取，遵守 max_bytes 与取消令牌。
        fn fetch(
            &self,
            options: FetchOptions<'_>,
            sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
        ) -> Result<(), FetchError> {
            lock(&self.calls).push(options.url.to_owned());
            if options.cancel.is_cancelled() {
                return Err(FetchError::new(FetchErrorKind::Cancelled, "cancelled"));
            }
            let response = {
                let mut routes = lock(&self.routes);
                match routes.get_mut(options.url) {
                    None => {
                        FakeResponse::Error(FetchError::new(FetchErrorKind::Network, "offline"))
                    }
                    Some(Route::Bytes(bytes)) => FakeResponse::Bytes(bytes.clone()),
                    Some(Route::Sequence(items)) => match items.pop_front() {
                        Some(Ok(bytes)) => FakeResponse::Bytes(bytes),
                        Some(Err(error)) => FakeResponse::Error(error),
                        None => {
                            FakeResponse::Error(FetchError::new(FetchErrorKind::Network, "offline"))
                        }
                    },
                }
            };
            let bytes = match response {
                FakeResponse::Bytes(bytes) => bytes,
                FakeResponse::Error(error) => return Err(error),
            };
            if bytes.len() as u64 > options.max_bytes {
                return Err(FetchError::new(FetchErrorKind::TooLarge, "too large"));
            }
            let mut received = 0u64;
            for chunk in bytes.chunks(8 * 1024) {
                if options.cancel.is_cancelled() {
                    return Err(FetchError::new(FetchErrorKind::Cancelled, "cancelled"));
                }
                received += chunk.len() as u64;
                if received > options.max_bytes {
                    return Err(FetchError::new(FetchErrorKind::TooLarge, "too large"));
                }
                sink(chunk)?;
                (options.on_progress)(received, Some(bytes.len() as u64));
            }
            Ok(())
        }
    }

    /// 脚本化对话框：记录请求并按队列返回动作，队列耗尽默认取消（等价关闭窗口）。
    struct FakeUi {
        actions: Mutex<VecDeque<DialogAction>>,
        requests: Mutex<Vec<DialogRequest>>,
        tamper_staged_on_install_prompt: Mutex<Option<PathBuf>>,
    }

    impl FakeUi {
        /// 按给定动作队列构造；空队列即所有对话框都按关闭/取消处理。
        fn new(actions: Vec<DialogAction>) -> Self {
            Self {
                actions: Mutex::new(actions.into_iter().collect()),
                requests: Mutex::new(Vec::new()),
                tamper_staged_on_install_prompt: Mutex::new(None),
            }
        }

        /// 返回已展示请求快照，断言文案、按钮与流程顺序。
        fn requests(&self) -> Vec<DialogRequest> {
            lock(&self.requests).clone()
        }

        /// 在展示“已暂存/打开安装程序”提示时篡改目标文件，模拟校验后被替换的竞态。
        fn arm_staged_tamper(&self, path: PathBuf) {
            *lock(&self.tamper_staged_on_install_prompt) = Some(path);
        }
    }

    impl UpdateUi for FakeUi {
        /// 记录请求并取出脚本动作；不创建任何原生窗口，按需在暂存提示时篡改文件。
        fn ask(&self, request: &DialogRequest) -> DialogAction {
            lock(&self.requests).push(request.clone());
            let action = lock(&self.actions)
                .pop_front()
                .unwrap_or(DialogAction::Cancel);
            let is_install_prompt = matches!(
                request.primary.as_deref(),
                Some("退出并打开安装程序" | "Exit and open installer")
            );
            if is_install_prompt
                && let Some(path) = lock(&self.tamper_staged_on_install_prompt).take()
            {
                let _ = fs::write(&path, b"tamper!");
            }
            action
        }
    }

    /// 模拟安装器交接端口：记录用户明确同意后的交接请求与文件夹动作，不启动真实进程。
    struct FakeLauncher {
        mode: InstallationMode,
        handoffs: Mutex<Vec<(PathBuf, u64, String)>>,
        folders: Mutex<Vec<PathBuf>>,
        verification_failure: Mutex<Option<String>>,
        fail_handoff: Mutex<Option<String>>,
        fail_folder: Mutex<Option<String>>,
    }

    impl FakeLauncher {
        /// 按安装形态构造模拟端口，用于区分已安装版交接与便携版手动引导。
        fn new(mode: InstallationMode) -> Self {
            Self {
                mode,
                handoffs: Mutex::new(Vec::new()),
                folders: Mutex::new(Vec::new()),
                verification_failure: Mutex::new(None),
                fail_handoff: Mutex::new(None),
                fail_folder: Mutex::new(None),
            }
        }
    }

    impl InstallerLauncher for FakeLauncher {
        /// 返回测试配置的安装形态。
        fn installation_mode(&self) -> InstallationMode {
            self.mode
        }

        /// 记录有序退出后交接请求（含期望大小/摘要），可按阶段注入校验失败或交接不可用。
        fn handoff_installed(&self, path: &Path, artifact: &Artifact) -> Result<(), HandoffError> {
            lock(&self.handoffs).push((path.to_path_buf(), artifact.size, artifact.sha256.clone()));
            if let Some(reason) = lock(&self.verification_failure).take() {
                return Err(HandoffError::Verification(reason));
            }
            if let Some(reason) = lock(&self.fail_handoff).clone() {
                Err(HandoffError::Unavailable(reason))
            } else {
                Ok(())
            }
        }

        /// 记录文件夹打开请求，不打开资源管理器。
        fn open_folder(&self, path: &Path) -> Result<(), String> {
            lock(&self.folders).push(path.to_path_buf());
            if let Some(reason) = lock(&self.fail_folder).clone() {
                Err(reason)
            } else {
                Ok(())
            }
        }
    }

    /// 隔离测试环境：独立临时目录、临时密钥、假传输、假对话框和假启动器。
    struct Harness {
        workspace: IsolatedWorkspace,
        signing: SigningKey,
        keyring: KeyRing,
        transport: Arc<FakeTransport>,
        ui: Arc<FakeUi>,
        launcher: Arc<FakeLauncher>,
        target: TargetPlatform,
        current_version: String,
    }

    impl Harness {
        /// 创建默认 windows-x64 目标/1.0.0/已安装版的隔离测试环境。
        fn new(ui_actions: Vec<DialogAction>) -> Self {
            Self::with_mode(ui_actions, InstallationMode::Installed)
        }

        /// 按指定安装形态创建隔离测试环境；便携版用于证明不会下载或打开安装版 setup。
        fn with_mode(ui_actions: Vec<DialogAction>, mode: InstallationMode) -> Self {
            let workspace = IsolatedWorkspace::create("p24u").expect("创建隔离工作区");
            let (signing, keyring, _) = test_key(0x42);
            Self {
                workspace,
                signing,
                keyring,
                transport: Arc::new(FakeTransport::new()),
                ui: Arc::new(FakeUi::new(ui_actions)),
                launcher: Arc::new(FakeLauncher::new(mode)),
                target: TargetPlatform::new(TargetOs::Windows, TargetArch::X64),
                current_version: "1.0.0".to_owned(),
            }
        }

        /// 构造使用当前测试工作区状态/缓存目录的更新引擎。
        fn engine(&self) -> UpdateEngine {
            UpdateEngine::new(
                UpdateSource::Configured {
                    base_url: BASE_URL.to_owned(),
                    keyring: self.keyring.clone(),
                },
                self.transport.clone(),
                UpdatePaths::new(
                    self.workspace.root().join("data-update"),
                    self.workspace.root().join("cache-update"),
                ),
                Version::parse(&self.current_version).expect("测试版本 SemVer"),
                Some(self.target),
                self.ui.clone(),
                self.launcher.clone(),
            )
        }

        /// 发布一条带签名清单及可选制品的路由，返回制品字节。
        fn publish(
            &self,
            version: &str,
            sequence: u64,
            artifact_name: &str,
            artifact_bytes: &[u8],
            target_id: &str,
        ) -> Vec<u8> {
            let manifest =
                manifest_bytes(version, sequence, artifact_bytes, artifact_name, target_id);
            let signature = sign_manifest(&self.signing, &manifest, sequence);
            self.transport.insert_bytes(MANIFEST_URL, manifest);
            self.transport
                .insert_bytes(SIGNATURE_URL, signature.into_bytes());
            if !artifact_bytes.is_empty() {
                self.transport.insert_bytes(
                    &format!("{BASE_URL}/{artifact_name}"),
                    artifact_bytes.to_vec(),
                );
            }
            artifact_bytes.to_vec()
        }
    }

    /// 未配置构建必须立即给出双语手动升级方法，不访问网络、不写状态或暂存目录。
    #[test]
    fn unconfigured_source_explains_manual_upgrade_in_both_languages() {
        for (locale, needle) in [
            (UpdateLocale::ZhCn, "未配置更新源"),
            (UpdateLocale::EnUs, "no update source configured"),
        ] {
            let harness = Harness::new(vec![]);
            let engine = UpdateEngine::new(
                UpdateSource::Unconfigured,
                harness.transport.clone(),
                UpdatePaths::new(
                    harness.workspace.root().join("data-u"),
                    harness.workspace.root().join("cache-u"),
                ),
                Version::new(1, 0, 0),
                Some(harness.target),
                harness.ui.clone(),
                harness.launcher.clone(),
            );
            let outcome = engine.run(&CancelToken::new(), locale);
            assert_eq!(outcome, UpdateOutcome::Unconfigured { invalid: false });
            assert!(harness.transport.calls().is_empty());
            let requests = harness.ui.requests();
            assert_eq!(requests.len(), 1);
            assert!(requests[0].message.contains(needle));
            assert!(
                requests[0].message.contains("手动升级")
                    || requests[0].message.contains("Manual upgrade")
            );
            assert!(requests[0].primary.is_none());
            assert!(!harness.workspace.root().join("data-u").exists());
            assert!(!harness.workspace.root().join("cache-u").exists());
        }
    }

    /// 离线失败后选择重试，第二次拉取成功并显示已是最新版本。
    #[test]
    fn offline_failure_can_retry_and_reach_up_to_date() {
        let harness = Harness::new(vec![DialogAction::Primary, DialogAction::Primary]);
        let artifact = b"installer-bytes";
        let manifest = manifest_bytes(
            "1.0.0",
            1,
            artifact,
            "Runba-1.0.0-windows-x64-setup.exe",
            "windows-x64",
        );
        let signature = sign_manifest(&harness.signing, &manifest, 1);
        harness.transport.insert_sequence(
            MANIFEST_URL,
            vec![
                Err(FetchError::new(FetchErrorKind::Network, "offline")),
                Ok(manifest),
            ],
        );
        harness
            .transport
            .insert_sequence(SIGNATURE_URL, vec![Ok(signature.into_bytes())]);
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(
            outcome,
            UpdateOutcome::UpToDate {
                current: "1.0.0".to_owned()
            }
        );
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].message.contains("离线") || requests[0].message.contains("无法连接"));
        assert_eq!(requests[0].primary.as_deref(), Some("重试"));
        assert!(requests[1].message.contains("已是最新版本"));
        assert_eq!(harness.transport.calls().len(), 3);
    }

    /// 已最新版本不下载制品；状态写入隔离数据目录且重启后同序同摘要幂等。
    #[test]
    fn up_to_date_persists_state_idempotently() {
        let harness = Harness::new(vec![DialogAction::Primary, DialogAction::Primary]);
        let artifact = b"unused-artifact";
        harness.publish(
            "1.0.0",
            3,
            "Runba-1.0.0-windows-x64-setup.exe",
            artifact,
            "windows-x64",
        );
        let engine = harness.engine();
        let outcome = engine.run(&CancelToken::new(), UpdateLocale::EnUs);
        assert_eq!(
            outcome,
            UpdateOutcome::UpToDate {
                current: "1.0.0".to_owned()
            }
        );
        let state_path = harness
            .workspace
            .root()
            .join("data-update")
            .join(STATE_FILE_NAME);
        let first = fs::read(&state_path).expect("状态已写入");
        assert!(String::from_utf8_lossy(&first).contains("\"lastSequence\": 3"));
        // 同一清单再检查一次：同序同摘要属于成功且不重写状态。
        harness.publish(
            "1.0.0",
            3,
            "Runba-1.0.0-windows-x64-setup.exe",
            artifact,
            "windows-x64",
        );
        let outcome = engine.run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(
            outcome,
            UpdateOutcome::UpToDate {
                current: "1.0.0".to_owned()
            }
        );
        assert_eq!(fs::read(&state_path).expect("状态仍在"), first);
        assert!(lock(&harness.launcher.handoffs).is_empty());
    }

    /// 可用更新在用户确认后下载、校验并暂存；未再次明确选择打开安装程序前绝不调用启动器。
    #[test]
    fn available_update_stages_verified_file_and_waits_for_explicit_install_choice() {
        let harness = Harness::new(vec![DialogAction::Primary, DialogAction::Cancel]);
        let bytes = b"real-installer-payload";
        harness.publish(
            "2.0.0",
            7,
            "Runba-2.0.0-windows-x64-setup.exe",
            bytes,
            "windows-x64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        let expected_path = harness
            .workspace
            .root()
            .join("cache-update")
            .join("staging")
            .join("2.0.0")
            .join("Runba-2.0.0-windows-x64-setup.exe");
        assert_eq!(
            outcome,
            UpdateOutcome::Deferred {
                staged_path: expected_path.clone()
            }
        );
        assert_eq!(fs::read(&expected_path).expect("暂存文件存在"), bytes);
        assert!(lock(&harness.launcher.handoffs).is_empty());
        assert!(lock(&harness.launcher.folders).is_empty());
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].message.contains("发现新版本 Runba 2.0.0"));
        assert!(requests[1].message.contains("有序退出"));
        assert!(requests[1].message.contains("不会强杀"));
        assert_eq!(requests[1].primary.as_deref(), Some("退出并打开安装程序"));
        assert_eq!(requests[1].secondary.as_deref(), Some("打开所在文件夹"));
        // 再次检查同一更新：复用已校验暂存文件，不重复下载，仍在用户明确同意后请求退出交接。
        let calls_before = harness.transport.calls().len();
        *lock(&harness.ui.actions) = [DialogAction::Primary, DialogAction::Primary]
            .into_iter()
            .collect();
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::EnUs);
        assert_eq!(
            outcome,
            UpdateOutcome::HandoffRequested {
                staged_path: expected_path.clone()
            }
        );
        let handoffs = lock(&harness.launcher.handoffs).clone();
        assert_eq!(handoffs.len(), 1);
        assert_eq!(handoffs[0].0, expected_path);
        assert_eq!(handoffs[0].1, bytes.len() as u64);
        assert_eq!(
            handoffs[0].2,
            super::super::manifest::hex_lower(&Sha256::digest(bytes))
        );
        let calls = harness.transport.calls();
        assert!(
            calls[calls_before..]
                .iter()
                .all(|url| !url.ends_with("Runba-2.0.0-windows-x64-setup.exe")),
            "已有暂存文件不应重复下载：{calls:?}"
        );
    }

    /// 关闭可用更新对话框（取消）不发起下载；关闭已暂存对话框不打开安装程序。
    #[test]
    fn closing_dialogs_cancels_without_download_or_launch() {
        let harness = Harness::new(vec![DialogAction::Cancel]);
        let bytes = b"payload";
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            bytes,
            "windows-x64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(outcome, UpdateOutcome::Declined);
        assert_eq!(harness.transport.calls(), vec![MANIFEST_URL, SIGNATURE_URL]);
        assert!(lock(&harness.launcher.handoffs).is_empty());
        assert!(!harness.workspace.root().join("cache-update").exists());
    }

    /// 摘要不匹配必须失败并清理临时文件，保留旧暂存状态且不调用启动器；重试可再下载。
    #[test]
    fn digest_mismatch_fails_cleans_temp_and_can_retry() {
        let harness = Harness::new(vec![
            DialogAction::Primary,
            DialogAction::Primary,
            DialogAction::Primary,
            DialogAction::Cancel,
        ]);
        let good = b"correct-payload";
        let manifest = manifest_bytes(
            "2.0.0",
            1,
            good,
            "Runba-2.0.0-windows-x64-setup.exe",
            "windows-x64",
        );
        let signature = sign_manifest(&harness.signing, &manifest, 1);
        harness.transport.insert_bytes(MANIFEST_URL, manifest);
        harness
            .transport
            .insert_bytes(SIGNATURE_URL, signature.into_bytes());
        let bad = b"tampered-payloa";
        harness.transport.insert_bytes(
            &format!("{BASE_URL}/Runba-2.0.0-windows-x64-setup.exe"),
            bad.to_vec(),
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(outcome, UpdateOutcome::Failed);
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 4);
        assert!(requests[3].message.contains("摘要") || requests[3].message.contains("校验"));
        assert!(lock(&harness.launcher.handoffs).is_empty());
        let tmp_dir = harness.workspace.root().join("cache-update").join("tmp");
        if tmp_dir.exists() {
            let leftovers: Vec<_> = fs::read_dir(&tmp_dir)
                .expect("读取临时目录")
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(".part-"))
                .collect();
            assert!(leftovers.is_empty(), "失败后不得残留半成品：{leftovers:?}");
        }
        let staging = harness
            .workspace
            .root()
            .join("cache-update")
            .join("staging")
            .join("2.0.0");
        assert!(!staging.exists() || fs::read_dir(&staging).unwrap().count() == 0);
    }

    /// 制品下载超过清单声明长度时必须中止且不生成最终文件；声明超过总上限在清单校验即拒绝。
    #[test]
    fn oversized_artifact_is_rejected_by_size_limit() {
        let harness = Harness::new(vec![
            DialogAction::Primary,
            DialogAction::Primary,
            DialogAction::Primary,
            DialogAction::Cancel,
        ]);
        let manifest = serde_json::json!({
            "schemaVersion": 1,
            "sequence": 1,
            "version": "2.0.0",
            "artifacts": {
                "windows-x64": {
                    "url": format!("{BASE_URL}/Runba-2.0.0-windows-x64-setup.exe"),
                    "size": 4u64,
                    "sha256": "a".repeat(64)
                }
            }
        });
        let manifest = serde_json::to_vec_pretty(&manifest).expect("序列化");
        let signature = sign_manifest(&harness.signing, &manifest, 1);
        harness.transport.insert_bytes(MANIFEST_URL, manifest);
        harness
            .transport
            .insert_bytes(SIGNATURE_URL, signature.into_bytes());
        let too_large = vec![b'x'; 64];
        harness.transport.insert_bytes(
            &format!("{BASE_URL}/Runba-2.0.0-windows-x64-setup.exe"),
            too_large,
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::EnUs);
        assert_eq!(outcome, UpdateOutcome::Failed);
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 4);
        assert!(requests[3].message.contains("size limit"));
        let oversized_manifest = format!(
            r#"{{"schemaVersion":1,"sequence":2,"version":"2.0.0","artifacts":{{"windows-x64":{{"url":"{BASE_URL}/a.exe","size":{},"sha256":"{}"}}}}}}"#,
            MAX_ARTIFACT_BYTES + 1,
            "a".repeat(64)
        );
        assert!(
            super::super::manifest::parse_manifest_bytes(oversized_manifest.as_bytes()).is_err()
        );
    }

    /// 清单缺少当前架构制品时必须提示不支持并给出手动升级指引，不能下载其他架构包。
    #[test]
    fn architecture_mismatch_does_not_download_other_target() {
        let harness = Harness::new(vec![]);
        let bytes = b"arm64-only";
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-arm64-setup.exe",
            bytes,
            "windows-arm64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(outcome, UpdateOutcome::UnsupportedPlatform);
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].message.contains("没有可用的更新安装包"));
        assert!(requests[0].message.contains("手动升级"));
        assert_eq!(harness.transport.calls(), vec![MANIFEST_URL, SIGNATURE_URL]);
    }

    /// 降级序号与同序不同字节都必须拒绝，且旧状态保持不被覆盖；更高序号可正常推进。
    #[test]
    fn rollback_and_sequence_conflict_are_rejected_and_preserve_state() {
        let harness = Harness::new(vec![
            DialogAction::Cancel,
            DialogAction::Cancel,
            DialogAction::Cancel,
            DialogAction::Cancel,
        ]);
        let artifact = b"payload";
        harness.publish(
            "1.0.0",
            5,
            "Runba-1.0.0-windows-x64-setup.exe",
            artifact,
            "windows-x64",
        );
        let engine = harness.engine();
        assert_eq!(
            engine.run(&CancelToken::new(), UpdateLocale::ZhCn),
            UpdateOutcome::UpToDate {
                current: "1.0.0".to_owned()
            }
        );
        let state_path = harness
            .workspace
            .root()
            .join("data-update")
            .join(STATE_FILE_NAME);
        let saved = fs::read(&state_path).expect("保存状态");
        // 回退序号 4。
        harness.publish(
            "1.0.0",
            4,
            "Runba-1.0.0-windows-x64-setup.exe",
            artifact,
            "windows-x64",
        );
        assert_eq!(
            engine.run(&CancelToken::new(), UpdateLocale::ZhCn),
            UpdateOutcome::Failed
        );
        assert!(
            harness
                .ui
                .requests()
                .last()
                .unwrap()
                .message
                .contains("回退")
        );
        assert_eq!(fs::read(&state_path).expect("状态未变"), saved);
        // 序号 5 但清单字节不同。
        let different = manifest_bytes(
            "1.0.0",
            5,
            b"other",
            "Runba-1.0.0-windows-x64-setup.exe",
            "windows-x64",
        );
        let signature = sign_manifest(&harness.signing, &different, 5);
        harness.transport.insert_bytes(MANIFEST_URL, different);
        harness
            .transport
            .insert_bytes(SIGNATURE_URL, signature.into_bytes());
        assert_eq!(
            engine.run(&CancelToken::new(), UpdateLocale::ZhCn),
            UpdateOutcome::Failed
        );
        assert!(
            harness
                .ui
                .requests()
                .last()
                .unwrap()
                .message
                .contains("同一更新序号")
        );
        assert_eq!(fs::read(&state_path).expect("状态未变"), saved);
    }

    /// 签名错误、损坏状态与过大清单都必须失败关闭并显示可重试提示，且不下载。
    #[test]
    fn invalid_signature_and_corrupted_state_fail_closed() {
        let harness = Harness::new(vec![DialogAction::Cancel, DialogAction::Cancel]);
        let manifest = manifest_bytes(
            "2.0.0",
            1,
            b"payload",
            "Runba-2.0.0-windows-x64-setup.exe",
            "windows-x64",
        );
        let bad_signature = sign_manifest(&harness.signing, &manifest, 2);
        harness.transport.insert_bytes(MANIFEST_URL, manifest);
        harness
            .transport
            .insert_bytes(SIGNATURE_URL, bad_signature.into_bytes());
        let engine = harness.engine();
        assert_eq!(
            engine.run(&CancelToken::new(), UpdateLocale::ZhCn),
            UpdateOutcome::Failed
        );
        assert!(harness.ui.requests()[0].message.contains("签名"));
        // 状态损坏：写入非法 JSON 后检查必须失败关闭。
        let state_dir = harness.workspace.root().join("data-update");
        fs::create_dir_all(&state_dir).expect("创建状态目录");
        fs::write(state_dir.join(STATE_FILE_NAME), b"{not-json").expect("写入损坏状态");
        let good_manifest = manifest_bytes(
            "2.0.0",
            2,
            b"payload",
            "Runba-2.0.0-windows-x64-setup.exe",
            "windows-x64",
        );
        let good_signature = sign_manifest(&harness.signing, &good_manifest, 2);
        harness.transport.insert_bytes(MANIFEST_URL, good_manifest);
        harness
            .transport
            .insert_bytes(SIGNATURE_URL, good_signature.into_bytes());
        assert_eq!(
            engine.run(&CancelToken::new(), UpdateLocale::ZhCn),
            UpdateOutcome::Failed
        );
        assert!(harness.ui.requests()[1].message.contains("状态损坏"));
    }

    /// 下载中途取消（关闭/退出）必须移除临时文件、不写最终暂存且不弹后续对话框。
    #[test]
    fn cancellation_during_download_cleans_temp_without_staging() {
        let harness = Harness::new(vec![DialogAction::Primary]);
        let bytes = b"long-payload";
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            bytes,
            "windows-x64",
        );
        // 让制品路由在读到第一块时检查取消令牌并由测试主动取消。
        struct CancellingTransport {
            inner: Arc<FakeTransport>,
            cancel: CancelToken,
            artifact_url: String,
        }
        impl MarketTransport for CancellingTransport {
            fn fetch(
                &self,
                options: FetchOptions<'_>,
                sink: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
            ) -> Result<(), FetchError> {
                if options.url == self.artifact_url {
                    let _ = sink(b"part");
                    self.cancel.cancel();
                    return Err(FetchError::new(FetchErrorKind::Cancelled, "cancelled"));
                }
                self.inner.fetch(options, sink)
            }
        }
        let cancel = CancelToken::new();
        let transport: Arc<dyn MarketTransport> = Arc::new(CancellingTransport {
            inner: harness.transport.clone(),
            cancel: cancel.clone(),
            artifact_url: format!("{BASE_URL}/Runba-2.0.0-windows-x64-setup.exe"),
        });
        let engine = UpdateEngine::new(
            UpdateSource::Configured {
                base_url: BASE_URL.to_owned(),
                keyring: harness.keyring.clone(),
            },
            transport,
            UpdatePaths::new(
                harness.workspace.root().join("data-update"),
                harness.workspace.root().join("cache-update"),
            ),
            Version::new(1, 0, 0),
            Some(harness.target),
            harness.ui.clone(),
            harness.launcher.clone(),
        );
        let outcome = engine.run(&cancel, UpdateLocale::ZhCn);
        assert_eq!(outcome, UpdateOutcome::Cancelled);
        assert_eq!(harness.ui.requests().len(), 1);
        let tmp_dir = harness.workspace.root().join("cache-update").join("tmp");
        let leftovers = fs::read_dir(tmp_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with(".part-"))
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(leftovers, 0);
        assert!(
            !harness
                .workspace
                .root()
                .join("cache-update")
                .join("staging")
                .join("2.0.0")
                .join("Runba-2.0.0-windows-x64-setup.exe")
                .exists()
        );
    }

    /// 已安装版交接安排失败时不得假报完成，必须给出手动退出后运行安装包与打开文件夹引导。
    #[test]
    fn installed_handoff_failure_falls_back_to_manual_folder_without_claiming_success() {
        let harness = Harness::new(vec![
            DialogAction::Primary,
            DialogAction::Primary,
            DialogAction::Primary,
        ]);
        *lock(&harness.launcher.fail_handoff) = Some("模拟交接程序启动失败".to_owned());
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            b"payload",
            "windows-x64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert!(matches!(outcome, UpdateOutcome::FolderOpened { .. }));
        assert_eq!(lock(&harness.launcher.handoffs).len(), 1);
        assert_eq!(lock(&harness.launcher.folders).len(), 1);
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 3);
        assert!(requests[2].message.contains("未被强杀"));
        assert!(requests[2].message.contains("手动退出"));
        assert!(requests[2].message.contains("模拟交接程序启动失败"));
        assert_eq!(requests[2].primary.as_deref(), Some("打开所在文件夹"));
    }

    /// 暂存路径/来源/摘要校验失败必须阻断并删除存疑暂存，只允许重新检查下载且不提供打开文件夹。
    #[test]
    fn handoff_verification_failure_blocks_open_and_offers_recheck_download() {
        let harness = Harness::new(vec![
            DialogAction::Primary,
            DialogAction::Primary,
            DialogAction::Primary,
            DialogAction::Cancel,
        ]);
        let expected_path = harness
            .workspace
            .root()
            .join("cache-update")
            .join("staging")
            .join("2.0.0")
            .join("Runba-2.0.0-windows-x64-setup.exe");
        *lock(&harness.launcher.verification_failure) = Some("模拟来源复核失败".to_owned());
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            b"payload",
            "windows-x64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(outcome, UpdateOutcome::Declined);
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 4);
        let blocked = &requests[2];
        assert!(blocked.message.contains("已阻断"));
        assert!(blocked.message.contains("重新检查"));
        assert!(blocked.message.contains("不会打开或引导运行"));
        assert_eq!(blocked.primary.as_deref(), Some("重新检查下载"));
        assert!(blocked.secondary.is_none());
        assert!(!blocked.message.contains("打开所在文件夹"));
        assert!(lock(&harness.launcher.folders).is_empty());
        assert_eq!(lock(&harness.launcher.handoffs).len(), 1);
        assert!(!expected_path.exists(), "校验失败应删除存疑暂存");
        let calls = harness.transport.calls();
        assert_eq!(
            calls
                .iter()
                .filter(|url| url.ends_with("Runba-2.0.0-windows-x64-setup.exe"))
                .count(),
            1,
            "重新检查在再次确认前不应重复下载：{calls:?}"
        );
        assert_eq!(
            calls.iter().filter(|url| *url == MANIFEST_URL).count(),
            2,
            "重新检查下载应重新拉取签名清单"
        );
    }

    /// 交接失败后关闭降级提示保持 Failed，不打开文件夹也不声称安装完成。
    #[test]
    fn installed_handoff_failure_close_stays_failed() {
        let harness = Harness::new(vec![
            DialogAction::Primary,
            DialogAction::Primary,
            DialogAction::Cancel,
        ]);
        *lock(&harness.launcher.fail_handoff) = Some("模拟交接失败".to_owned());
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            b"payload",
            "windows-x64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::EnUs);
        assert_eq!(outcome, UpdateOutcome::Failed);
        assert!(lock(&harness.launcher.folders).is_empty());
        let requests = harness.ui.requests();
        assert!(requests[2].message.contains("not force-killed"));
        assert!(requests[2].message.contains("Quit Runba manually"));
    }

    /// 暂存成功后选择打开文件夹只记录文件夹动作，不请求退出后交接安装器。
    #[test]
    fn staged_dialog_can_open_folder_without_running_installer() {
        let harness = Harness::new(vec![DialogAction::Primary, DialogAction::Secondary]);
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            b"payload",
            "windows-x64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert!(matches!(outcome, UpdateOutcome::FolderOpened { .. }));
        assert!(lock(&harness.launcher.handoffs).is_empty());
        assert_eq!(lock(&harness.launcher.folders).len(), 1);
    }

    /// 重定向（3xx）作为 HTTP 失败关闭，不继续请求签名或下载目标。
    #[test]
    fn redirect_status_is_rejected_without_following() {
        let harness = Harness::new(vec![DialogAction::Cancel]);
        harness.transport.insert_sequence(
            MANIFEST_URL,
            vec![Err(FetchError::new(
                FetchErrorKind::HttpStatus(302),
                "blocked redirect",
            ))],
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(outcome, UpdateOutcome::Failed);
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].message.contains("302"));
        assert_eq!(harness.transport.calls(), vec![MANIFEST_URL.to_owned()]);
    }

    /// 暂存后在安装提示期间被替换的文件必须在打开安装程序前被重新校验并拒绝。
    #[test]
    fn tampered_staged_file_is_rejected_before_opening_installer() {
        let harness = Harness::new(vec![
            DialogAction::Primary,
            DialogAction::Primary,
            DialogAction::Cancel,
        ]);
        let bytes = b"payload";
        let expected_path = harness
            .workspace
            .root()
            .join("cache-update")
            .join("staging")
            .join("2.0.0")
            .join("Runba-2.0.0-windows-x64-setup.exe");
        harness.ui.arm_staged_tamper(expected_path.clone());
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            bytes,
            "windows-x64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(outcome, UpdateOutcome::Failed);
        assert!(lock(&harness.launcher.handoffs).is_empty());
        assert!(!expected_path.exists());
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 3);
        assert!(requests[2].message.contains("摘要"));
    }

    /// 复用已有暂存前发现摘要不符必须删除并重新下载，不能继续使用被篡改文件。
    #[test]
    fn corrupted_existing_stage_is_redownloaded_and_verified() {
        let harness = Harness::new(vec![DialogAction::Primary, DialogAction::Cancel]);
        let bytes = b"good-payload";
        let expected_path = harness
            .workspace
            .root()
            .join("cache-update")
            .join("staging")
            .join("2.0.0")
            .join("Runba-2.0.0-windows-x64-setup.exe");
        fs::create_dir_all(expected_path.parent().expect("暂存父目录")).expect("创建暂存父目录");
        fs::write(&expected_path, b"evil-payload").expect("写入损坏暂存");
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            bytes,
            "windows-x64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert!(matches!(outcome, UpdateOutcome::Deferred { .. }));
        assert_eq!(fs::read(&expected_path).expect("重新暂存"), bytes);
        assert!(
            harness
                .transport
                .calls()
                .iter()
                .any(|url| url.ends_with("Runba-2.0.0-windows-x64-setup.exe"))
        );
    }

    /// 下载字节少于签名清单声明大小时必须失败并清理临时文件，不生成最终暂存。
    #[test]
    fn short_download_fails_size_check_and_cleans_temp() {
        let harness = Harness::new(vec![DialogAction::Primary, DialogAction::Cancel]);
        let good = b"0123456789";
        let manifest = manifest_bytes(
            "2.0.0",
            1,
            good,
            "Runba-2.0.0-windows-x64-setup.exe",
            "windows-x64",
        );
        let signature = sign_manifest(&harness.signing, &manifest, 1);
        harness.transport.insert_bytes(MANIFEST_URL, manifest);
        harness
            .transport
            .insert_bytes(SIGNATURE_URL, signature.into_bytes());
        harness.transport.insert_bytes(
            &format!("{BASE_URL}/Runba-2.0.0-windows-x64-setup.exe"),
            b"01234".to_vec(),
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(outcome, UpdateOutcome::Failed);
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].message.contains("大小"));
        let staging = harness
            .workspace
            .root()
            .join("cache-update")
            .join("staging")
            .join("2.0.0")
            .join("Runba-2.0.0-windows-x64-setup.exe");
        assert!(!staging.exists());
        let tmp_dir = harness.workspace.root().join("cache-update").join("tmp");
        let leftovers = fs::read_dir(tmp_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with(".part-"))
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(leftovers, 0);
    }

    /// 便携版发现新版只展示保留 data/ 的便携 ZIP 手动升级步骤，不下载/不打开安装版 setup。
    #[test]
    fn portable_update_guides_manual_zip_upgrade_without_setup_download_or_handoff() {
        let harness = Harness::with_mode(vec![], InstallationMode::Portable);
        harness.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            b"windows-setup-payload",
            "windows-x64",
        );
        let outcome = harness
            .engine()
            .run(&CancelToken::new(), UpdateLocale::ZhCn);
        assert_eq!(
            outcome,
            UpdateOutcome::PortableManualGuide {
                version: "2.0.0".to_owned()
            }
        );
        let requests = harness.ui.requests();
        assert_eq!(requests.len(), 1);
        let message = &requests[0].message;
        assert!(message.contains("便携版"));
        assert!(message.contains("便携 ZIP"));
        assert!(message.contains("data/"));
        assert!(message.contains("Runba.portable"));
        assert!(message.contains("setup.exe"));
        assert!(message.contains("不要运行"));
        assert_eq!(harness.transport.calls(), vec![MANIFEST_URL, SIGNATURE_URL]);
        assert!(lock(&harness.launcher.handoffs).is_empty());
        assert!(!harness.workspace.root().join("cache-update").exists());
        // 英文提示同样明确便携 ZIP、保留 data/ 与禁止安装版 setup。
        let harness_en = Harness::with_mode(vec![], InstallationMode::Portable);
        harness_en.publish(
            "2.0.0",
            1,
            "Runba-2.0.0-windows-x64-setup.exe",
            b"windows-setup-payload",
            "windows-x64",
        );
        let outcome = harness_en
            .engine()
            .run(&CancelToken::new(), UpdateLocale::EnUs);
        assert_eq!(
            outcome,
            UpdateOutcome::PortableManualGuide {
                version: "2.0.0".to_owned()
            }
        );
        let message = &harness_en.ui.requests()[0].message;
        assert!(message.contains("Portable upgrade"));
        assert!(message.contains("data/"));
        assert!(message.contains("setup.exe"));
    }

    /// 便携版未配置/离线说明只引导便携 ZIP 与保留 data/，绝不引导运行安装版安装程序。
    #[test]
    fn portable_unconfigured_and_offline_guides_preserve_data_not_setup() {
        let harness = Harness::with_mode(vec![], InstallationMode::Portable);
        let engine = UpdateEngine::new(
            UpdateSource::Unconfigured,
            harness.transport.clone(),
            UpdatePaths::new(
                harness.workspace.root().join("data-u"),
                harness.workspace.root().join("cache-u"),
            ),
            Version::new(1, 0, 0),
            Some(harness.target),
            harness.ui.clone(),
            harness.launcher.clone(),
        );
        assert_eq!(
            engine.run(&CancelToken::new(), UpdateLocale::ZhCn),
            UpdateOutcome::Unconfigured { invalid: false }
        );
        let message = &harness.ui.requests()[0].message;
        assert!(message.contains("便携版手动升级"));
        assert!(message.contains("data/"));
        assert!(message.contains("setup.exe"));
        assert!(!message.contains("运行平台安装程序"));

        let offline = Harness::with_mode(vec![DialogAction::Cancel], InstallationMode::Portable);
        offline.transport.insert_sequence(
            MANIFEST_URL,
            vec![Err(FetchError::new(FetchErrorKind::Network, "offline"))],
        );
        assert_eq!(
            offline
                .engine()
                .run(&CancelToken::new(), UpdateLocale::EnUs),
            UpdateOutcome::Failed
        );
        let message = &offline.ui.requests()[0].message;
        assert!(message.contains("Portable upgrade"));
        assert!(message.contains("data/"));
        assert!(message.contains("setup.exe"));
        assert!(lock(&offline.launcher.handoffs).is_empty());
    }

    /// 失败提示与按钮在英文环境使用英文文案；状态与日志不得包含私钥或网络正文。
    #[test]
    fn english_messages_and_no_secret_leakage() {
        let harness = Harness::new(vec![DialogAction::Cancel, DialogAction::Cancel]);
        let manifest = manifest_bytes(
            "2.0.0",
            1,
            b"payload",
            "Runba-2.0.0-windows-x64-setup.exe",
            "windows-x64",
        );
        let signature = sign_manifest(&harness.signing, &manifest, 2);
        harness.transport.insert_bytes(MANIFEST_URL, manifest);
        harness
            .transport
            .insert_bytes(SIGNATURE_URL, signature.into_bytes());
        assert_eq!(
            harness
                .engine()
                .run(&CancelToken::new(), UpdateLocale::EnUs),
            UpdateOutcome::Failed
        );
        let requests = harness.ui.requests();
        assert!(requests[0].message.contains("Update check failed"));
        assert!(requests[0].primary.as_deref() == Some("Retry"));
        assert!(requests[0].cancel.as_deref() == Some("Cancel"));
        assert!(!requests[0].message.contains("test key"));
    }
}
