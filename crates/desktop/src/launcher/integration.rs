// @author kongweiguang

//! P10 为后续插件运行时、NSH 面板与插件中心保留的独立接线点。
//!
//! 默认 `NoPlugins` 不提供任何命令/上下文动作，真实 runba 启动后只有 P07 应用
//! 索引的条目，不使用 P09 演示样本冒充插件。P12 脚本运行时、P13 NSH 运行时与
//! P16 插件中心可各自实现该 trait 并注入 `LauncherStartOptions`，无需改动桌面
//! 主循环、搜索或持久化路径。

use runba_launcher_view::{LauncherContext, LauncherItem};
use runba_search::CommandItem;

/// 插件命令、上下文匹配与宿主外壳动作的接线接口；所有回调都从桌面主线程调用，
/// 实现方若做耗时工作应自行交给共享异步/后台通道并回传结果。
pub trait PluginIntegration: Send + Sync {
    /// 返回当前已安装/启用的插件命令；P10 默认空列表，P12/P13/P16 后续注入。
    fn commands(&self) -> Vec<CommandItem> {
        Vec::new()
    }

    /// 执行非应用条目（插件命令或自定义入口）；失败文本直接显示在启动器错误卡。
    fn execute(&self, _item: &LauncherItem) -> Result<(), String> {
        Err("插件运行时尚未接入".to_owned())
    }

    /// 执行即时结果（如计算稿纸）；默认无插件时返回可恢复错误。
    fn execute_instant(
        &self,
        _expression: &str,
        _result: &str,
        _open: &LauncherItem,
    ) -> Result<(), String> {
        Err("尚无已安装的即时命令插件".to_owned())
    }

    /// 根据上下文（文本、JSON、网址、图片、文件等）返回可处理命令；默认不假装支持。
    fn context_matches(&self, _context: &LauncherContext) -> Vec<LauncherItem> {
        Vec::new()
    }

    /// P16 插件中心入口；默认无窗口可打开，由桌面记录诊断而不伪造页面。
    fn open_plugin_center(&self, _query: Option<&str>) {}

    /// P21 设置入口接线点。
    fn open_settings(&self) {}

    /// P24 更新检查接线点。
    fn check_updates(&self) {}

    /// P21 独立快捷键设置接线点。
    fn request_shortcut(&self, _item_id: &str) {}

    /// P20 受控剪贴板接线点；P10 默认实现明确不读写系统剪贴板。
    fn copy_text(&self, _text: &str, _label: &str) {}

    /// P20 受控粘贴接线点；视图只发出请求，P10 默认不读取系统剪贴板。
    fn paste_requested(&self) {}

    /// 诊断入口接线点；宿主同时记录脱敏诊断事件。
    fn diagnose(&self, _item_id: Option<&str>) {}
}

/// 默认无插件实现：不注册命令、不执行插件动作，保证干净安装只展示真实应用。
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPlugins;

impl PluginIntegration for NoPlugins {}
