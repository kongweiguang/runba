// @author kongweiguang

//! 描述符校验、NSH 能力策略与磁盘 JS Bundle 装载。
//!
//! 运行时只消费 P11 校验过的 `RuntimeDescriptor`，但仍独立检查运行时类型、入口
//! 路径边界、命令模式与上下文能力，避免把“管理器已校验”当作运行时无需检查。
//! NSH 原生能力始终从空能力集构造，仅开放唯一受控 host.call 名称 `runba.host`：
//! 剪贴板、文件、网络、进程、pick/no window 等全部保持拒绝，敏感操作只能经
//! HostChannel 由宿主按 v1 权限逐次核验后转发给受控服务。

use std::fs;
use std::path::{Path, PathBuf};

use nsh_core::access::Capabilities;
use nsh_engine::{Bundle, Policy};
use runba_contracts::{
    CommandMode, Context, ContextKind, ManifestCommand, Request, Runtime, validate_context,
    validate_request,
};
use runba_plugin_manager::RuntimeDescriptor;

use crate::error::{NshError, NshErrorKind};

/// P14/P17 共用的唯一 NSH host.call 方法名；其他名称在 NSH 能力层即被拒绝。
pub const HOST_CALL_NAME: &str = "runba.host";

/// 宿主向插件发送 v1 Event 的 NSH 事件名；P14 监听同名事件。
pub const HOST_EVENT_NAME: &str = "runba.event";

/// 一次已校验的 view 命令与入口信息。
#[derive(Debug, Clone)]
pub struct SelectedCommand {
    /// 清单命令快照，包含可选命令级权限收窄。
    pub command: ManifestCommand,
    /// P11 安装目录下的真实入口路径。
    pub entry_path: PathBuf,
    /// 规范化后的插件根目录，用于阻止入口逃逸。
    pub root_dir: PathBuf,
}

/// 运行时会话内固定的启动参数；替代插件自行拼装 v1 Request 的自由度。
#[derive(Debug, Clone)]
pub struct NshLaunch {
    /// 清单内命令 ID。
    pub command_id: String,
    /// 宿主明确交给该命令的上下文；进入实例时冻结为请求副本。
    pub context: Context,
    /// 可选 BCP 47 风格 locale。
    pub locale: Option<String>,
    /// 可选请求超时（毫秒，合同范围 1000–600000）。
    pub timeout_ms: Option<u32>,
}

impl NshLaunch {
    /// 构造以空上下文打开面板的默认启动参数。
    pub fn empty(command_id: impl Into<String>) -> Self {
        Self {
            command_id: command_id.into(),
            context: Context {
                kind: ContextKind::Empty,
                handle: None,
                handles: None,
                text: None,
                url: None,
            },
            locale: None,
            timeout_ms: None,
        }
    }

    /// 构造文本上下文启动参数；调用前仍会在打开时走 v1 上下文校验收紧。
    pub fn text(command_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            command_id: command_id.into(),
            context: Context {
                kind: ContextKind::Text,
                handle: None,
                handles: None,
                text: Some(text.into()),
                url: None,
            },
            locale: None,
            timeout_ms: None,
        }
    }
}

/// 校验描述符与启动参数，选中唯一 view 命令并检查上下文是否被接受。
pub fn select_view_command(
    descriptor: &RuntimeDescriptor,
    launch: &NshLaunch,
) -> Result<SelectedCommand, NshError> {
    let (root, entry) = resolve_entry(descriptor)?;
    let command = descriptor
        .manifest
        .commands
        .iter()
        .find(|command| command.id.as_str() == launch.command_id)
        .cloned()
        .ok_or_else(|| {
            NshError::new(
                NshErrorKind::InvalidRequest,
                format!("请求的命令 `{}` 不在清单中", launch.command_id),
            )
        })?;
    if command.mode != CommandMode::View {
        return Err(NshError::new(
            NshErrorKind::InvalidRequest,
            format!(
                "命令 `{}` 不是 view 模式，不能打开 AppView",
                launch.command_id
            ),
        ));
    }
    validate_context(&launch.context).map_err(|error| {
        NshError::new(
            NshErrorKind::InvalidRequest,
            format!("启动上下文无效：{error}"),
        )
    })?;
    if !command.accepts.contains(&launch.context.kind) {
        return Err(NshError::new(
            NshErrorKind::InvalidRequest,
            format!(
                "命令 `{}` 不接受上下文 {}",
                launch.command_id,
                launch.context.kind.as_str()
            ),
        ));
    }
    Ok(SelectedCommand {
        command,
        entry_path: entry,
        root_dir: root,
    })
}

/// 为 P11 健康钩子执行静态校验：描述符/入口/磁盘 JS 可读取即可，不启动窗口。
///
/// 健康钩子在管理器操作锁内的后台线程运行，不能在这里创建 GPUI 窗口或执行 JS；
/// 真正的 JS 加载与渲染错误由面板的错误边界在首次打开时兜底并触发回退/修复。
/// 这里不构造空上下文 launch，否则只接受非空输入的合法 view 命令会被误拒。
pub fn validate_activation_static(descriptor: &RuntimeDescriptor) -> Result<(), NshError> {
    ensure_descriptor_authorization(descriptor)?;
    let source = read_descriptor_source(descriptor, &DescriptorLimits::default())?;
    if source.trim().is_empty() {
        return Err(NshError::new(
            NshErrorKind::BundleUnsafe,
            "入口 JS 为空，拒绝启动 NSH 实例",
        ));
    }
    Ok(())
}

/// 仅按描述符路径读取入口源码，不构造 launch、不要求命令接受空上下文。
///
/// 健康检查与面板 reload 针对同一个磁盘入口；把命令/上下文接受判断留给真正打开
/// 面板时的 `select_view_command`，这样只接受非空输入的合法 view 命令也能启用与重载。
pub fn read_descriptor_source(
    descriptor: &RuntimeDescriptor,
    limits: &DescriptorLimits,
) -> Result<String, NshError> {
    ensure_descriptor_runtime(descriptor)?;
    let (_, entry) = resolve_entry(descriptor)?;
    read_source_at(&entry, limits)
}

/// 校验描述符运行时类型与清单身份一致；入口与命令校验共用这一最小前置检查。
fn ensure_descriptor_runtime(descriptor: &RuntimeDescriptor) -> Result<(), NshError> {
    if descriptor.runtime != Runtime::Nsh {
        return Err(NshError::new(
            NshErrorKind::InvalidDescriptor,
            "描述符 runtime 不是 nsh，不能交给 NSH AppView",
        ));
    }
    if descriptor.manifest.id.as_str() != descriptor.plugin_id {
        return Err(NshError::new(
            NshErrorKind::InvalidDescriptor,
            "描述符 plugin_id 与清单 id 不一致",
        ));
    }
    Ok(())
}

/// 解析并校验描述符入口位于插件根目录内且为 .js；不依赖任何命令上下文。
fn resolve_entry(descriptor: &RuntimeDescriptor) -> Result<(PathBuf, PathBuf), NshError> {
    ensure_descriptor_runtime(descriptor)?;
    let entry = descriptor.entry_path.as_ref().ok_or_else(|| {
        NshError::new(
            NshErrorKind::InvalidDescriptor,
            "nsh 描述符缺少 entry 入口路径",
        )
    })?;
    let root = canonical_directory(&descriptor.root_dir)?;
    let entry = validate_entry_under_root(entry, &root)?;
    Ok((root, entry))
}

/// 基础描述符授权校验：只有 effective 且 epoch 可用的激活描述符才允许加载。
pub fn ensure_descriptor_authorization(descriptor: &RuntimeDescriptor) -> Result<(), NshError> {
    if !descriptor.authorization.effective {
        return Err(NshError::new(
            NshErrorKind::InvalidDescriptor,
            "描述符授权未生效，拒绝启动 NSH 实例",
        ));
    }
    if descriptor.authorization.epoch == 0 {
        return Err(NshError::new(
            NshErrorKind::InvalidDescriptor,
            "描述符授权代次非法（0）",
        ));
    }
    Ok(())
}

/// 构造 v1 Request；ID 与代次由运行时生成并贯穿实例生命周期。
pub fn build_request(
    descriptor: &RuntimeDescriptor,
    launch: &NshLaunch,
    request_id: &str,
    instance_id: &str,
    generation: u64,
) -> Result<Request, NshError> {
    let locale = launch
        .locale
        .as_ref()
        .map(|value| runba_contracts::Locale(value.clone()));
    let request = Request {
        schema_version: 1,
        r#type: runba_contracts::RequestType::Request,
        request_id: runba_contracts::Uuid(request_id.to_owned()),
        instance_id: runba_contracts::Uuid(instance_id.to_owned()),
        generation,
        plugin_id: descriptor.manifest.id.clone(),
        command_id: runba_contracts::CommandId(launch.command_id.clone()),
        context: launch.context.clone(),
        timeout_ms: launch.timeout_ms,
        locale,
    };
    validate_request(&request).map_err(|error| {
        NshError::new(
            NshErrorKind::InvalidRequest,
            format!("生成的 v1 请求无效：{error}"),
        )
    })?;
    Ok(request)
}

/// 从描述符构建唯一的 NSH 策略：空原生能力 + 仅 `runba.host` 调用名。
///
/// 声明集与授予集都显式设置，且都不含通配符；即使插件改写自身旧清单，NSH 原生
/// clipboard/fs/network/process 不会被放开。P03 语义权限由运行时在每次 host.call
/// 时再次核验，不映射成 NSH 原生能力。
pub fn build_policy() -> Policy {
    let mut capabilities = Capabilities::default();
    capabilities.host = vec![HOST_CALL_NAME.to_owned()];
    Policy {
        harden: true,
        declared: Some(capabilities.clone()),
        granted: Some(capabilities),
    }
}

/// 构造带策略与插件 ID 的 JS Bundle；每次从磁盘源码重新创建，支持热换载。
pub fn build_bundle(source: String, app_id: &str) -> Bundle {
    Bundle::source(source)
        .with_app_id(Some(app_id))
        .with_policy(build_policy())
}

/// 运行时可调的 Bundle 读取上限；默认 8 MiB 足够容纳编译后的 TSX，又阻止误读大文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescriptorLimits {
    /// 单个入口 JS 最大字节数。
    pub max_bundle_bytes: u64,
}

impl Default for DescriptorLimits {
    /// 默认 8 MiB 入口上限；P11 包体限额仍在外层生效。
    fn default() -> Self {
        Self {
            max_bundle_bytes: 8 * 1024 * 1024,
        }
    }
}

/// 每次都从磁盘读取入口 JS 源码；不缓存编译产物，也不接受 QuickJS 字节码。
pub fn read_bundle_source(
    selected: &SelectedCommand,
    limits: &DescriptorLimits,
) -> Result<String, NshError> {
    read_source_at(&selected.entry_path, limits)
}

/// 对已校验入口路径执行有界读取与 .js 扩展名检查，供打开、健康检查和重载共用。
fn read_source_at(path: &Path, limits: &DescriptorLimits) -> Result<String, NshError> {
    let metadata = fs::metadata(path).map_err(|error| {
        NshError::new(
            NshErrorKind::BundleIo,
            format!("读取入口 JS 失败 {}：{error}", path.display()),
        )
    })?;
    if !metadata.is_file() {
        return Err(NshError::new(
            NshErrorKind::BundleUnsafe,
            "入口路径不是普通文件",
        ));
    }
    if metadata.len() > limits.max_bundle_bytes {
        return Err(NshError::new(
            NshErrorKind::BundleUnsafe,
            format!(
                "入口 JS 大小 {} 超过上限 {}",
                metadata.len(),
                limits.max_bundle_bytes
            ),
        ));
    }
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    if !extension.eq_ignore_ascii_case("js") {
        return Err(NshError::new(
            NshErrorKind::BundleUnsafe,
            "入口必须是 .js 源码，不接受字节码或其他扩展名",
        ));
    }
    fs::read_to_string(path).map_err(|error| {
        NshError::new(
            NshErrorKind::BundleIo,
            format!("读取入口 JS 失败 {}：{error}", path.display()),
        )
    })
}

/// 校验入口位于插件根目录内且扩展名安全；同时解析真实路径防止符号链接逃逸。
fn validate_entry_under_root(entry: &Path, root: &Path) -> Result<PathBuf, NshError> {
    let resolved = fs::canonicalize(entry).map_err(|error| {
        NshError::new(
            NshErrorKind::BundleIo,
            format!("解析入口路径失败 {}：{error}", entry.display()),
        )
    })?;
    if !resolved.starts_with(root) {
        return Err(NshError::new(
            NshErrorKind::BundleUnsafe,
            "入口 JS 逃逸出插件安装目录",
        ));
    }
    let extension = resolved
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("");
    if !extension.eq_ignore_ascii_case("js") {
        return Err(NshError::new(
            NshErrorKind::BundleUnsafe,
            "入口必须是插件目录内的 .js 文件",
        ));
    }
    Ok(resolved)
}

/// 规范化插件根目录；根目录不存在时直接报错，避免静默放宽路径检查。
fn canonical_directory(root: &Path) -> Result<PathBuf, NshError> {
    let canonical = fs::canonicalize(root).map_err(|error| {
        NshError::new(
            NshErrorKind::InvalidDescriptor,
            format!("解析插件根目录失败 {}：{error}", root.display()),
        )
    })?;
    if !canonical.is_dir() {
        return Err(NshError::new(
            NshErrorKind::InvalidDescriptor,
            "插件根目录不是目录",
        ));
    }
    Ok(canonical)
}
