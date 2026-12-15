// @author kongweiguang

//! P17 真实桌面插件接线接口。
//!
//! 启动器主链路只通过本 trait 接触插件命令、上下文匹配、即时结果与宿主入口动作；
//! 默认 `NoPlugins` 仍保留为空实现，供 P10 回归与隔离测试使用。真实 `runba` 默认
//! 注入 [`LivePlugins`](super::plugins::LivePlugins)，在同一共享执行器上打开
//! P14 `PluginHostEngine`，并复用其中的 P11 管理器、P12/P13 运行时、P16 插件中心
//! 与 P21 设置服务。所有耗时执行都在后台完成，回调只回传纯数据到主线程队列。

use std::path::PathBuf;

use runba_contracts::CommandMode;
use runba_infrastructure::{StoragePaths, StorageService};
use runba_launcher_view::{InstantResult, LauncherContext, LauncherItem};
use runba_search::CommandItem;
use tokio::runtime::Handle;

use std::sync::Arc;

use super::plugins::LivePlugins;
use super::system::DesktopSystemPort;

/// 一个活动插件命令在启动器侧的全部视图元数据。
///
/// `search` 供 P08 索引与排序，`item` 进入目录/最近/固定与上下文匹配，`accepts`
/// 与 `mode` 决定何时把用户输入或上下文交给插件；只在用户选中或插件声明为即时
/// 命令时才会读取必要内容，普通搜索不会广播给所有插件。
#[derive(Clone, Debug)]
pub struct PluginCommand {
    pub search: CommandItem,
    pub item: LauncherItem,
    pub accepts: Vec<String>,
    pub mode: CommandMode,
    pub plugin_id: String,
    pub command_id: String,
}

/// 后台插件命令执行回传到启动器主线程的结果。
#[derive(Clone, Debug)]
pub enum PluginCallResult {
    /// 命令成功完成；`hide_for_launch` 为 false 表示已嵌入插件面板，启动器保持可见。
    Completed { hide_for_launch: bool },
    /// 执行失败，保留在界面错误卡中展示可恢复原因。
    Failed {
        title: Option<String>,
        reason: String,
    },
}

/// 后台任务完成后向启动器后端投递结果的回调；实现必须发送纯数据且不触碰 GPUI。
pub type PluginCallCallback = Box<dyn FnOnce(PluginCallResult) + Send + 'static>;

/// 后台即时计算完成后向启动器后端投递结果的回调；代次用于丢弃迟到结果。
pub type InstantCallback = Box<dyn FnOnce(u64, Option<InstantResult>) + Send + 'static>;

/// 插件接线向 GPUI 主线程提交的宿主动作。
///
/// 打开窗口、嵌入 NSH 面板与返回启动器需要窗口/平台上下文，不能从后台线程直接
/// 调用；`LauncherRuntime::tick` 在主线程排空该队列并执行。回调随面板动作一起
/// 传递，确保面板真正创建成功或被拒绝后才回写历史/错误卡。
pub enum HostAction {
    /// 打开插件中心；`import` 非空时立即在后台预检该 `.runba` 包。
    OpenPluginCenter {
        query: Option<String>,
        import: Option<PathBuf>,
    },
    /// 打开或聚焦设置窗口。
    OpenSettings,
    /// 插件中心“立即使用”：在启动器窗口打开插件面板或执行首个可用命令。
    UsePlugin { plugin_id: String, version: String },
    /// 在主线程以当前窗口创建真实 NSH 面板；成功/失败才回调启动器后端。
    OpenNshPanel {
        item_id: String,
        query: String,
        plugin_id: String,
        command_id: String,
        context: Box<runba_contracts::Context>,
        done: PluginCallCallback,
    },
}

/// 插件命令、上下文匹配、即时结果与宿主外壳动作的接线接口。
///
/// 所有回调都可能从后台线程触发；实现方若做耗时工作必须交给共享执行器/阻塞池，
/// 不得阻塞 GPUI 主线程。真实实现见 `LivePlugins`；`NoPlugins` 明确不提供命令。
pub trait PluginIntegration: Send + Sync {
    /// 返回当前活动插件命令（已安装且启用）；P10 默认空列表。
    fn commands(&self) -> Vec<PluginCommand> {
        Vec::new()
    }

    /// 根据上下文（文本、JSON、网址、文件等）返回可处理命令；只做清单匹配，不读内容。
    fn context_matches(&self, _context: &LauncherContext) -> Vec<LauncherItem> {
        Vec::new()
    }

    /// 异步执行选中的非应用条目；默认退回同步 `execute` 以兼容无插件实现。
    fn start_execute(
        &self,
        item: &LauncherItem,
        context: Option<&LauncherContext>,
        query: &str,
        done: PluginCallCallback,
    ) {
        let _ = (context, query);
        match self.execute(item) {
            Ok(()) => done(PluginCallResult::Completed {
                hide_for_launch: true,
            }),
            Err(reason) => done(PluginCallResult::Failed {
                title: None,
                reason,
            }),
        }
    }

    /// P10 同步执行入口，保留给无插件默认实现与旧测试；真实插件一律走异步委托。
    fn execute(&self, _item: &LauncherItem) -> Result<(), String> {
        Err("插件运行时尚未接入".to_owned())
    }

    /// 为当前查询计算即时结果行；仅调用清单声明为 instant 的命令。
    fn start_instant(&self, _query: &str, generation: u64, done: InstantCallback) {
        done(generation, None);
    }

    /// 执行即时结果行（如计算稿纸）；真实实现按打开目标路由到面板或脚本命令。
    fn execute_instant(
        &self,
        expression: &str,
        result: &str,
        open: &LauncherItem,
        done: PluginCallCallback,
    ) {
        let _ = (expression, result);
        match self.execute(open) {
            Ok(()) => done(PluginCallResult::Completed {
                hide_for_launch: true,
            }),
            Err(reason) => done(PluginCallResult::Failed {
                title: Some(open.title.clone()),
                reason: format!("尚无已安装的即时命令插件：{reason}"),
            }),
        }
    }

    /// P16 插件中心入口；真实实现排队到主线程打开独立窗口。
    fn open_plugin_center(&self, _query: Option<&str>) {}

    /// 拖入本地 `.runba` 包：在插件中心直接进入后台预检。
    fn open_plugin_package(&self, _path: PathBuf) {}

    /// P21 设置入口。
    fn open_settings(&self) {}

    /// P24 手动检查更新接线点；真实实现由 `LivePlugins` 在共享阻塞池执行并给出可见反馈。
    fn check_updates(&self) {}

    /// P21 独立快捷键设置接线点；`LivePlugins` 会打开设置窗口并预选该条目，
    /// 真实绑定仍走设置服务与平台事务式注册；`NoPlugins` 保持空实现。
    fn request_shortcut(&self, _item_id: &str) {}

    /// P20 受控剪贴板接线点；由用户显式菜单动作触发。
    /// `LivePlugins` 异步写入并回填成功/失败反馈；`NoPlugins` 不读写真实系统剪贴板。
    fn copy_text(&self, _text: &str, _label: &str) {}

    /// P20 受控粘贴接线点；只有用户显式 Ctrl+V 才请求读取剪贴板，`token` 是视图请求令牌。
    /// `LivePlugins` 读取文本后原样回填令牌与原子结果；`NoPlugins` 不自动读取系统剪贴板。
    fn paste_requested(&self, _token: u64) {}

    /// 取消进行中的即时计算（查询清空/切换/退出时）；默认无操作。
    fn cancel_instant(&self) {}

    /// 诊断入口接线点；宿主同时记录脱敏诊断事件。
    fn diagnose(&self, _item_id: Option<&str>) {}

    /// 排空后台插件任务排队的 GPUI 宿主动作；仅主线程调用。
    fn take_host_actions(&self) -> Vec<HostAction> {
        Vec::new()
    }

    /// 暴露真实组合根供 `LauncherRuntime` 访问共享引擎/窗口服务；`NoPlugins` 返回 None。
    fn as_live_plugins(&self) -> Option<&LivePlugins> {
        None
    }

    /// 返回桌面系统端口（隔离或真实）；无插件实现返回 None 时运行时会回退安全隔离端口。
    fn system_port(&self) -> Option<Arc<dyn DesktopSystemPort>> {
        None
    }

    /// 在共享运行时阻塞池上初始化插件引擎与中心/设置服务；失败显示可重试启动错误。
    fn initialize_services(
        &self,
        _handle: Handle,
        _storage: StorageService,
        _paths: StoragePaths,
    ) -> Result<(), String> {
        Ok(())
    }

    /// 停止插件实例与后台即时任务；由桌面退出流程在关闭共享 Tokio 运行时前调用。
    fn shutdown(&self) {}
}

/// 默认无插件实现：不注册命令、不执行插件动作，保证干净安装只展示真实应用。
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPlugins;

impl PluginIntegration for NoPlugins {}
