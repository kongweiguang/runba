// @author kongweiguang

//! 插件中心控制器：不依赖 GPUI 的纯状态机，负责筛选、选中、提示与确认弹层。
//!
//! 控制器只接收后台已完成的结果并更新可渲染状态，不执行网络、解包或写入磁盘；
//! 这样视图、集成测试与后续 desktop 接线都能通过同一组状态转换复用行为。

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runba_application::CancelToken;
use runba_contracts::{CatalogPlugin, CatalogVersion, compare_semver};
use runba_plugin_manager::{
    InstallReceipt, PluginDetails, PluginState, RetainedDataInfo, SourceKind,
    VerifiedCatalogSnapshot,
};

use crate::backend::{
    CenterError, ConfirmOutcome, InitialData, InstallMode, ManagementOutcome, MarketStatusView,
    PreparedInstall, RefreshOutcome, failure_notice_text,
};
use crate::model::{
    CenterTab, ClearDataConfirmation, InstallConfirmation, InstallStatus, JobKind, JobView,
    MAX_QUEUED_LOCAL_IMPORTS, Notice, NoticeAction, NoticeKind, PluginCenterState, PluginEntryView,
    QueuedLocalImport, RetentionEntry,
};

/// 本地打开请求入队结果；用于区分新排队、重复请求和队列已满三种明确回执。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalImportQueueOutcome {
    Queued { position: usize },
    Duplicate { position: usize },
    Full { limit: usize },
}

/// 视图接收本地打开请求后的回执结果；运行时至路径确认已入队或已开始预检后才移除。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalImportDispatchOutcome {
    Started,
    Queued { position: usize },
    DuplicateActive,
    DuplicateQueued { position: usize },
    RejectedFull { limit: usize },
}

/// 管理动作类别，用于完成后选择提示文案与是否需要额外提示保留数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagementAction {
    Disable,
    Enable,
    Repair,
    Uninstall,
    ClearData,
}

/// 导航栏统计：已安装数量与可更新数量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NavCounts {
    pub installed: usize,
    pub updates: usize,
}

/// 分类筛选条目；分类名从已知市场分类映射，未知 ID 原样展示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CategoryInfo {
    pub id: String,
    pub name: String,
    pub count: usize,
}

/// 插件中心纯状态机，持有当前视图状态和唯一进行中任务的取消令牌。
pub struct PluginCenterController {
    state: PluginCenterState,
    active_cancel: Option<CancelToken>,
    next_job_id: u64,
}

impl PluginCenterController {
    /// 用后台初始数据构造控制器，选中首个可见插件并整理保留数据名称。
    pub fn new(initial: InitialData) -> Self {
        let mut state = PluginCenterState::empty();
        state.market = initial.market;
        state.catalog = initial.catalog;
        state.installed = initial.installed;
        state.retained = build_retention_entries(initial.retained, &state.installed);
        state.recovery = initial.recovery;
        let mut controller = Self {
            state,
            active_cancel: None,
            next_job_id: 1,
        };
        controller.sync_selection();
        controller
    }

    /// 只读状态快照，供视图渲染与验收断言读取。
    pub fn state(&self) -> &PluginCenterState {
        &self.state
    }

    /// 当前选中插件 ID。
    pub fn selected_id(&self) -> Option<&str> {
        self.state.selected_id.as_deref()
    }

    /// 更新当前查询并让选中项回到可见列表内；文本由视图的 TextField 同步进来。
    pub fn set_query(&mut self, query: impl Into<String>) {
        let query = query.into();
        if self.state.query != query {
            self.state.query = query;
            self.sync_selection();
        }
    }

    /// 切换页签或分类；先按新筛选同步选中项，避免详情区出现已不可见的插件。
    pub fn set_tab(&mut self, tab: CenterTab) {
        if self.state.tab != tab {
            self.state.tab = tab;
            self.sync_selection();
        }
    }

    /// 点击列表行选中插件；只有当前可见列表中的插件才能被选中。
    pub fn select_plugin(&mut self, plugin_id: &str) -> bool {
        if self
            .visible_entries()
            .iter()
            .any(|entry| entry.id == plugin_id)
        {
            self.state.selected_id = Some(plugin_id.to_owned());
            true
        } else {
            false
        }
    }

    /// 方向键上下移动选中项；到达边界循环，没有可见项时保持为空。
    pub fn move_selection(&mut self, delta: isize) {
        let entries = self.visible_entries();
        if entries.is_empty() {
            self.state.selected_id = None;
            return;
        }
        let current = self
            .state
            .selected_id
            .as_deref()
            .and_then(|id| entries.iter().position(|entry| entry.id == id));
        let len = entries.len() as isize;
        let next = match current {
            Some(index) => (index as isize + delta).rem_euclid(len) as usize,
            None => 0,
        };
        self.state.selected_id = Some(entries[next].id.clone());
    }

    /// 返回当前选中插件的完整视图条目；列表变化后若选中项不存在返回 None。
    pub fn selected_entry(&self) -> Option<PluginEntryView> {
        let id = self.state.selected_id.as_deref()?;
        self.entries().into_iter().find(|entry| entry.id == id)
    }

    /// 当前页签、分类和搜索共同过滤后的列表。
    pub fn visible_entries(&self) -> Vec<PluginEntryView> {
        let entries = self.entries();
        let query = self.state.query.trim().to_lowercase();
        entries
            .into_iter()
            .filter(|entry| self.matches_tab(entry))
            .filter(|entry| matches_query(entry, &query))
            .collect()
    }

    /// 全量插件条目：可信目录条目按目录顺序在前，仅本地安装的插件按 ID 排在其后。
    pub fn entries(&self) -> Vec<PluginEntryView> {
        let installed_by_id: BTreeMap<&str, &PluginDetails> = self
            .state
            .installed
            .iter()
            .map(|details| (details.summary.id.as_str(), details))
            .collect();
        let mut entries = Vec::new();
        let mut seen = BTreeSet::new();
        let test_source = self.state.market.source_kind.is_isolated_snapshot();
        if let Some(snapshot) = &self.state.catalog {
            for plugin in &snapshot.catalog().plugins {
                let id = plugin.id.as_str();
                let installed = installed_by_id.get(id).copied();
                let entry = build_catalog_entry(plugin, installed, test_source);
                seen.insert(entry.id.clone());
                entries.push(entry);
            }
        }
        let mut local_only: Vec<PluginEntryView> = self
            .state
            .installed
            .iter()
            .filter(|details| !seen.contains(details.summary.id.as_str()))
            .map(build_local_entry)
            .collect();
        local_only.sort_by(|left, right| left.id.cmp(&right.id));
        entries.extend(local_only);
        entries
    }

    /// 导航栏计数：已安装（含禁用/失败/本地）与可更新数量从同一份条目派生。
    pub fn nav_counts(&self) -> NavCounts {
        let entries = self.entries();
        let installed = entries
            .iter()
            .filter(|entry| entry.installed.is_some())
            .count();
        let updates = entries
            .iter()
            .filter(|entry| entry.update_version.is_some())
            .count();
        NavCounts { installed, updates }
    }

    /// 分类列表与计数：仅取可信目录中的分类，固定常见分类顺序，其余按 ID 排序。
    pub fn categories(&self) -> Vec<CategoryInfo> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        if let Some(snapshot) = &self.state.catalog {
            for plugin in &snapshot.catalog().plugins {
                for category in &plugin.categories {
                    *counts.entry(category.as_str().to_owned()).or_insert(0) += 1;
                }
            }
        }
        const ORDER: &[&str] = &["productivity", "developer-tools", "security", "utilities"];
        let mut result = Vec::new();
        for id in ORDER {
            if let Some(count) = counts.get(*id) {
                result.push(CategoryInfo {
                    id: (*id).to_owned(),
                    name: category_label(id).to_owned(),
                    count: *count,
                });
            }
        }
        for (id, count) in counts {
            if !ORDER.contains(&id.as_str()) {
                result.push(CategoryInfo {
                    id: id.clone(),
                    name: category_label(&id).to_owned(),
                    count,
                });
            }
        }
        result
    }

    /// 当前列表标题所用分类名（仅分类页签需要）。
    pub fn current_category_name(&self) -> Option<String> {
        match &self.state.tab {
            CenterTab::Category(id) => Some(category_label(id).to_owned()),
            _ => None,
        }
    }

    /// 同步市场状态与可信目录快照；先替换目录再同步选中项，保持同 ID 选中不跳动。
    pub fn apply_market(
        &mut self,
        market: MarketStatusView,
        catalog: Option<VerifiedCatalogSnapshot>,
    ) {
        if let Some(snapshot) = &catalog {
            self.state.market.sequence = Some(snapshot.sequence());
            self.state.market.digest_hex = Some(snapshot.digest_hex().to_owned());
            self.state.market.key_id_hex = Some(snapshot.key_id_hex().to_owned());
        }
        self.state.market = market;
        if let Some(snapshot) = catalog {
            self.state.catalog = Some(snapshot);
        }
        self.sync_selection();
    }

    /// 刷新完成后更新状态；刷新失败保留旧快照，只在状态里记录错误供离线/验签失败提示。
    pub fn apply_refresh(
        &mut self,
        result: Result<RefreshOutcome, CenterError>,
        market: MarketStatusView,
        catalog: Option<VerifiedCatalogSnapshot>,
    ) {
        self.finish_job_internal(JobKind::Refresh);
        self.apply_market(market, catalog);
        if let Err(error) = result
            && !error.is_cancelled()
            && error.code != "market-unconfigured"
        {
            self.state.notice = Some(Notice::new(
                NoticeKind::Warning,
                "目录更新失败，已保留上次有效内容",
                error.message,
                Some(NoticeAction::RefreshMarket),
                Some("重试"),
            ));
        }
    }

    /// 开启唯一后台任务并创建取消令牌；返回任务 ID 与令牌供工作线程使用。
    pub fn begin_job(
        &mut self,
        kind: JobKind,
        plugin_id: Option<String>,
        plugin_name: impl Into<String>,
        stage: impl Into<String>,
        progress: f32,
        cancellable: bool,
    ) -> (u64, CancelToken) {
        let id = self.next_job_id;
        self.next_job_id = self.next_job_id.wrapping_add(1);
        let token = CancelToken::new();
        self.active_cancel = Some(token.clone());
        // 新任务开始时清掉上一次操作的通知，避免旧提示浮层遮挡进度或误导当前状态。
        self.state.notice = None;
        self.state.job = Some(JobView {
            id,
            kind,
            plugin_id,
            plugin_name: plugin_name.into(),
            stage: stage.into(),
            progress,
            cancellable,
        });
        (id, token)
    }

    /// 带阶段文案的任务进度更新；只接受当前任务 ID，防止旧回调覆盖新任务。
    pub fn update_job_stage(
        &mut self,
        job_id: u64,
        progress: f32,
        stage: impl Into<String>,
    ) -> bool {
        let Some(job) = self.state.job.as_mut() else {
            return false;
        };
        if job.id != job_id {
            return false;
        }
        job.progress = progress.clamp(0.0, 100.0);
        let stage = stage.into();
        if !stage.is_empty() {
            job.stage = stage;
        }
        true
    }

    /// 请求取消当前可取消任务；没有任务或任务已完成时返回 false。
    pub fn request_cancel(&mut self) -> bool {
        let Some(job) = self.state.job.as_mut() else {
            return false;
        };
        if !job.cancellable {
            return false;
        }
        if let Some(token) = &self.active_cancel {
            if token.is_cancelled() {
                return false;
            }
            token.cancel();
            job.stage = "正在取消，等待后台清理临时文件".to_owned();
            return true;
        }
        false
    }

    /// 返回当前任务取消令牌的克隆，供视图在工作线程中观察取消。
    pub fn active_cancel_token(&self) -> Option<CancelToken> {
        self.active_cancel.clone()
    }

    /// 结束指定后台任务；只清理匹配 ID，避免迟到结果清掉后来启动的任务。
    pub fn finish_job(&mut self, job_id: u64) -> bool {
        if self.state.job.as_ref().is_some_and(|job| job.id == job_id) {
            self.state.job = None;
            self.active_cancel = None;
            true
        } else {
            false
        }
    }

    /// 结束指定类别的任务，用于刷新与旧任务清理。
    fn finish_job_internal(&mut self, kind: JobKind) {
        if self.state.job.as_ref().is_some_and(|job| job.kind == kind) {
            self.state.job = None;
            self.active_cancel = None;
        }
    }

    /// 预检成功：关闭任务并打开安装确认弹层；本地导入也走同一确认流程。
    ///
    /// 已有任何确认弹层时拒绝替换待确认目标，避免后台迟到结果或穿透交互替换用户正在确认的操作。
    pub fn apply_prepare_success(&mut self, job_id: u64, prepared: PreparedInstall) -> bool {
        if self.state.confirmation.is_some() || self.state.clear_data_confirmation.is_some() {
            let _ = self.finish_job(job_id);
            return false;
        }
        if !self.finish_job(job_id) {
            return false;
        }
        let plugin_id = prepared.report.manifest.id.as_str().to_owned();
        if self
            .visible_entries()
            .iter()
            .any(|entry| entry.id == plugin_id)
        {
            self.state.selected_id = Some(plugin_id);
        }
        self.state.confirmation = Some(InstallConfirmation {
            preflight_id: prepared.report.preflight_id.clone(),
            report: prepared.report,
            mode: prepared.mode,
            local: prepared.local,
        });
        true
    }

    /// 预检失败或取消：关闭任务并按错误类型提示，取消显示为警告而非故障。
    pub fn apply_prepare_error(
        &mut self,
        job_id: u64,
        plugin_id: Option<String>,
        version: Option<String>,
        error: CenterError,
    ) -> bool {
        if !self.finish_job(job_id) {
            return false;
        }
        if error.is_cancelled() {
            self.state.notice = Some(Notice::new(
                NoticeKind::Warning,
                "已取消",
                error.message,
                None,
                None,
            ));
        } else {
            let action =
                plugin_id.map(|plugin_id| NoticeAction::RetryInstall { plugin_id, version });
            self.state.notice = Some(Notice::new(
                NoticeKind::Error,
                "无法准备安装",
                error.message,
                action,
                Some("重试"),
            ));
        }
        true
    }

    /// 用户放弃确认弹层：只清 UI 状态，临时包清理由视图调用后台完成。
    pub fn dismiss_confirmation(&mut self) -> Option<InstallConfirmation> {
        self.state.confirmation.take()
    }

    /// 请求清除插件数据的二次确认；只打开确认状态，不调用后台删除。
    ///
    /// 已有安装确认或清除数据确认时拒绝覆盖，保证待确认目标不可被底层点击/迟到请求替换。
    pub fn request_clear_data_confirmation(
        &mut self,
        plugin_id: &str,
        plugin_name: impl Into<String>,
    ) -> bool {
        if self.state.job.is_some()
            || self.state.confirmation.is_some()
            || self.state.clear_data_confirmation.is_some()
        {
            return false;
        }
        let exists_installed = self
            .state
            .installed
            .iter()
            .any(|details| details.summary.id == plugin_id);
        let exists_retained = self
            .state
            .retained
            .iter()
            .any(|entry| entry.info.plugin_id == plugin_id);
        if !exists_installed && !exists_retained {
            return false;
        }
        self.state.clear_data_confirmation = Some(ClearDataConfirmation {
            plugin_id: plugin_id.to_owned(),
            plugin_name: plugin_name.into(),
        });
        true
    }

    /// 取消清除数据确认：丢弃确认状态且绝不触碰插件数据。
    pub fn cancel_clear_data_confirmation(&mut self) -> Option<ClearDataConfirmation> {
        self.state.clear_data_confirmation.take()
    }

    /// 取出已确认的清除数据请求；确认后由视图调用后台执行实际删除。
    pub fn take_clear_data_confirmation(&mut self) -> Option<ClearDataConfirmation> {
        self.state.clear_data_confirmation.take()
    }

    /// 确认安装成功：更新权威已安装列表、关闭确认弹层并给出“立即使用”动作。
    pub fn apply_confirm_success(
        &mut self,
        job_id: u64,
        outcome: ConfirmOutcome,
        local_import: bool,
    ) -> bool {
        if !self.finish_job(job_id) {
            return false;
        }
        let receipt: &InstallReceipt = &outcome.receipt;
        let plugin_id = receipt.plugin_id.clone();
        let version = receipt.version.clone();
        let name = outcome
            .installed
            .iter()
            .find(|details| details.summary.id == plugin_id)
            .map(|details| details.summary.name.clone())
            .unwrap_or_else(|| plugin_id.clone());
        self.state.installed = outcome.installed;
        self.state.retained = build_retention_entries(outcome.retained, &self.state.installed);
        self.state.confirmation = None;
        if local_import || receipt.source.kind == SourceKind::Local {
            self.state.tab = CenterTab::Installed;
        }
        if self
            .visible_entries()
            .iter()
            .any(|entry| entry.id == plugin_id)
        {
            self.state.selected_id = Some(plugin_id.clone());
        }
        let (title, message) = match outcome.mode {
            InstallMode::Install => (
                format!("已安装 · {name}"),
                format!("v{version} 已通过健康检查并启用，可立即使用。"),
            ),
            InstallMode::Update => (
                format!("已更新到 v{version}"),
                format!("{name} 已切换到新版本，设置与插件数据已保留，可立即使用。"),
            ),
        };
        self.state.notice = Some(Notice::new(
            NoticeKind::Success,
            title,
            message,
            Some(NoticeAction::UsePlugin {
                plugin_id: plugin_id.clone(),
            }),
            Some("立即使用"),
        ));
        self.sync_selection();
        true
    }

    /// 确认安装失败：关闭确认弹层并提示实际回滚结果，旧版本保留时明确告知。
    pub fn apply_confirm_error(
        &mut self,
        job_id: u64,
        plugin_id: Option<String>,
        version: Option<String>,
        local_import: bool,
        error: CenterError,
    ) -> bool {
        if !self.finish_job(job_id) {
            return false;
        }
        self.state.confirmation = None;
        if error.is_cancelled() {
            self.state.notice = Some(Notice::new(
                NoticeKind::Warning,
                "已取消安装",
                error.message,
                None,
                None,
            ));
        } else if error.restored_version.is_some() {
            self.state.notice = Some(Notice::new(
                NoticeKind::Error,
                "更新失败，已保留旧版本",
                failure_notice_text(&error),
                if local_import {
                    None
                } else {
                    plugin_id.map(|plugin_id| NoticeAction::RetryInstall { plugin_id, version })
                },
                if local_import { None } else { Some("重试") },
            ));
        } else {
            self.state.notice = Some(Notice::new(
                NoticeKind::Error,
                "安装失败",
                failure_notice_text(&error),
                if local_import {
                    None
                } else {
                    plugin_id.map(|plugin_id| NoticeAction::RetryInstall { plugin_id, version })
                },
                if local_import { None } else { Some("重试") },
            ));
        }
        true
    }

    /// 管理动作成功：用 P11 回读结果替换已安装与保留数据列表并更新提示。
    pub fn apply_management_success(
        &mut self,
        job_id: u64,
        plugin_id: &str,
        action: ManagementAction,
        outcome: ManagementOutcome,
    ) -> bool {
        if !self.finish_job(job_id) {
            return false;
        }
        let name = self
            .entries()
            .into_iter()
            .find(|entry| entry.id == plugin_id)
            .map(|entry| entry.name)
            .unwrap_or_else(|| plugin_id.to_owned());
        self.state.installed = outcome.installed;
        self.state.retained = build_retention_entries(outcome.retained, &self.state.installed);
        let (title, message) = match action {
            ManagementAction::Disable => (
                "已禁用插件",
                format!("{name} 的实例、命令与订阅已停止，数据保留。"),
            ),
            ManagementAction::Enable => (
                "已启用插件",
                format!("{name} 已重新通过健康检查并注册命令。"),
            ),
            ManagementAction::Repair => ("修复成功", format!("{name} 已重新激活并通过健康检查。")),
            ManagementAction::Uninstall => {
                let retained = outcome
                    .uninstall
                    .as_ref()
                    .map(|report| report.data_retained)
                    .unwrap_or(false);
                if retained {
                    (
                        "已卸载插件",
                        format!("{name} 已移除；独立数据目录仍保留，可在“已安装”页底部清理。"),
                    )
                } else {
                    ("已卸载插件", format!("{name} 已移除，命令与资源已回收。"))
                }
            }
            ManagementAction::ClearData => {
                ("已清除插件数据", format!("{name} 的独立数据目录已删除。"))
            }
        };
        self.state.notice = Some(Notice::new(NoticeKind::Success, title, message, None, None));
        self.sync_selection();
        true
    }

    /// 管理动作失败：保留 P11 权威状态并展示原因；修复/停止失败仍允许再次操作。
    pub fn apply_management_error(
        &mut self,
        job_id: u64,
        action: ManagementAction,
        error: CenterError,
    ) -> bool {
        if !self.finish_job(job_id) {
            return false;
        }
        let title = match action {
            ManagementAction::Disable => "禁用失败",
            ManagementAction::Enable => "启用失败",
            ManagementAction::Repair => "修复失败",
            ManagementAction::Uninstall => "卸载失败",
            ManagementAction::ClearData => "清除数据失败",
        };
        let notice = if error.is_cancelled() {
            Notice::new(NoticeKind::Warning, "已取消", error.message, None, None)
        } else {
            Notice::new(
                NoticeKind::Error,
                title,
                failure_notice_text(&error),
                None,
                None,
            )
        };
        self.state.notice = Some(notice);
        true
    }

    /// 点击提示条动作后清掉当前提示；具体动作由视图或事件层执行。
    pub fn dismiss_notice(&mut self) -> Option<Notice> {
        self.state.notice.take()
    }

    /// 关闭上次中断恢复提示；不改变 P11 状态。
    pub fn dismiss_recovery(&mut self) {
        self.state.recovery = None;
    }

    /// 将忙碌期间收到的本地包加入有界队列；重复路径保留原位置且不重复入队。
    ///
    /// 队列只存路径和显示名，不读包内容；容量由共享常量限制，剩余请求明确返回
    /// Full 让视图呈现拒绝回执，避免后台冲突或连续外部打开造成静默丢失。
    pub fn enqueue_local_import(&mut self, path: PathBuf) -> LocalImportQueueOutcome {
        if let Some(index) = self
            .state
            .queued_local_imports
            .iter()
            .position(|queued| queued.matches_path(&path))
        {
            return LocalImportQueueOutcome::Duplicate {
                position: index + 1,
            };
        }
        if self.state.queued_local_imports.len() >= MAX_QUEUED_LOCAL_IMPORTS {
            return LocalImportQueueOutcome::Full {
                limit: MAX_QUEUED_LOCAL_IMPORTS,
            };
        }
        self.state
            .queued_local_imports
            .push(QueuedLocalImport::from_path(path));
        LocalImportQueueOutcome::Queued {
            position: self.state.queued_local_imports.len(),
        }
    }

    /// 按 FIFO 取出下一个待预检本地路径；视图仅在无后台任务、弹层与恢复提示时调用。
    pub fn pop_queued_local_import(&mut self) -> Option<PathBuf> {
        if self.state.queued_local_imports.is_empty() {
            return None;
        }
        Some(self.state.queued_local_imports.remove(0).path)
    }

    /// 检查某路径是否已经在排队；用于拒绝重复请求时不暴露内部位置索引。
    pub fn queued_local_import_position(&self, path: &Path) -> Option<usize> {
        self.state
            .queued_local_imports
            .iter()
            .position(|queued| queued.matches_path(path))
            .map(|index| index + 1)
    }

    /// 清空待打开队列；仅在视图销毁/显式恢复清理时使用，返回丢弃数量供诊断。
    pub fn clear_queued_local_imports(&mut self) -> usize {
        let count = self.state.queued_local_imports.len();
        self.state.queued_local_imports.clear();
        count
    }

    /// 用后台权威快照替换已安装/保留数据列表；确认失败后尤其需要刷新 Failed 记录。
    pub fn set_installed(
        &mut self,
        installed: Vec<PluginDetails>,
        retained: Vec<RetainedDataInfo>,
    ) {
        self.state.installed = installed;
        self.state.retained = build_retention_entries(retained, &self.state.installed);
        self.sync_selection();
    }

    /// 设置拖入悬停状态，供视图绘制虚线高亮层。
    pub fn set_drag_hover(&mut self, hover: bool) {
        if self.state.drag_hover != hover {
            self.state.drag_hover = hover;
        }
    }

    /// 设置成功/失败提示，供视图在同步后生成即时提示。
    pub fn set_notice(&mut self, notice: Notice) {
        self.state.notice = Some(notice);
    }

    /// 当前选中条目是否在筛选结果中；不在时回落到首个可见项或清空。
    fn sync_selection(&mut self) {
        let visible = self.visible_entries();
        if let Some(selected) = self.state.selected_id.as_deref()
            && visible.iter().any(|entry| entry.id == selected)
        {
            return;
        }
        self.state.selected_id = visible.first().map(|entry| entry.id.clone());
    }

    /// 判断插件条目是否属于当前页签；分类只在可信目录条目中匹配。
    fn matches_tab(&self, entry: &PluginEntryView) -> bool {
        match &self.state.tab {
            CenterTab::Discover => entry.catalog.is_some(),
            CenterTab::Installed => entry.installed.is_some(),
            CenterTab::Updates => entry.update_version.is_some(),
            CenterTab::Category(id) => entry
                .catalog
                .as_ref()
                .is_some_and(|plugin| plugin.categories.iter().any(|item| item.as_str() == id)),
        }
    }
}

/// 把保留数据目录与已安装名称关联；未安装插件显示其稳定 ID 作为名称。
fn build_retention_entries(
    retained: Vec<RetainedDataInfo>,
    installed: &[PluginDetails],
) -> Vec<RetentionEntry> {
    retained
        .into_iter()
        .map(|info| {
            let name = installed
                .iter()
                .find(|details| details.summary.id == info.plugin_id)
                .map(|details| details.summary.name.clone())
                .unwrap_or_else(|| info.plugin_id.clone());
            RetentionEntry { info, name }
        })
        .collect()
}

/// 从目录条目与已安装详情合成稳定视图条目，明确区分目标版本、已装版本与更新版本。
fn build_catalog_entry(
    plugin: &CatalogPlugin,
    installed: Option<&PluginDetails>,
    market_test_source: bool,
) -> PluginEntryView {
    let test_source = market_test_source
        || installed.is_some_and(|details| details.summary.source.kind == SourceKind::MarketTest);
    let installed_version = installed.map(|details| details.summary.version.clone());
    let target = latest_available_version(plugin);
    let update_version = match (&target, &installed_version) {
        (Some(target), Some(installed_version)) => {
            let ordering = compare_semver(target.version.as_str(), installed_version)
                .unwrap_or(Ordering::Equal);
            if ordering == Ordering::Greater {
                Some(target.version.as_str().to_owned())
            } else {
                None
            }
        }
        _ => None,
    };
    let status = match installed {
        None => InstallStatus::NotInstalled,
        Some(details) => {
            if update_version.is_some() {
                InstallStatus::UpdateAvailable
            } else {
                match details.summary.state {
                    PluginState::Active => InstallStatus::Installed,
                    PluginState::Disabled => InstallStatus::Disabled,
                    PluginState::Failed => InstallStatus::Failed,
                }
            }
        }
    };
    let official = !test_source
        && plugin.publisher.id.as_str() == runba_plugin_manager::DEFAULT_OFFICIAL_PUBLISHER_ID;
    let categories: Vec<String> = plugin
        .categories
        .iter()
        .map(|category| category.as_str().to_owned())
        .collect();
    let description = installed
        .map(|details| details.manifest.description.clone())
        .unwrap_or_else(|| plugin.summary.clone());
    PluginEntryView {
        id: plugin.id.as_str().to_owned(),
        name: plugin.name.clone(),
        summary: plugin.summary.clone(),
        description,
        publisher_name: Some(plugin.publisher.name.clone()),
        publisher_id: Some(plugin.publisher.id.as_str().to_owned()),
        official,
        test_source,
        icon_key: icon_key_for(plugin.id.as_str(), categories.first().map(String::as_str)),
        categories,
        catalog: Some(plugin.clone()),
        target: target.clone(),
        installed: installed.cloned(),
        status,
        latest_version: target
            .as_ref()
            .map(|version| version.version.as_str().to_owned()),
        installed_version,
        update_version,
    }
}

/// 本地导入且不在目录中的已安装插件视图；保留真实本地来源与失败诊断。
fn build_local_entry(details: &PluginDetails) -> PluginEntryView {
    let summary = &details.summary;
    let status = match summary.state {
        PluginState::Active => InstallStatus::Installed,
        PluginState::Disabled => InstallStatus::Disabled,
        PluginState::Failed => InstallStatus::Failed,
    };
    PluginEntryView {
        id: summary.id.clone(),
        name: summary.name.clone(),
        summary: details.manifest.description.clone(),
        description: details.manifest.description.clone(),
        publisher_name: Some(details.manifest.author.clone()),
        publisher_id: None,
        official: false,
        test_source: summary.source.kind == SourceKind::MarketTest,
        categories: vec!["local".to_owned()],
        icon_key: icon_key_for(&summary.id, None),
        catalog: None,
        target: None,
        installed: Some(details.clone()),
        status,
        latest_version: None,
        installed_version: Some(summary.version.clone()),
        update_version: None,
    }
}

/// 选择目录中最高版本的非撤回版本；全部撤回时返回 None 而不是推荐旧坏版本。
fn latest_available_version(plugin: &CatalogPlugin) -> Option<CatalogVersion> {
    plugin
        .versions
        .iter()
        .filter(|version| version.yanked != Some(true))
        .max_by(|left, right| {
            compare_semver(left.version.as_str(), right.version.as_str())
                .unwrap_or_else(|| left.version.as_str().cmp(right.version.as_str()))
        })
        .cloned()
}

/// 搜索匹配：先按页签过滤，再对名、描述、ID、发布者与分类做全词包含匹配。
fn matches_query(entry: &PluginEntryView, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut haystack = String::new();
    haystack.push_str(&entry.id);
    haystack.push(' ');
    haystack.push_str(&entry.name);
    haystack.push(' ');
    haystack.push_str(&entry.summary);
    haystack.push(' ');
    haystack.push_str(&entry.description);
    if let Some(publisher) = &entry.publisher_name {
        haystack.push(' ');
        haystack.push_str(publisher);
    }
    for category in &entry.categories {
        haystack.push(' ');
        haystack.push_str(category);
        haystack.push(' ');
        haystack.push_str(category_label(category));
    }
    if let Some(installed) = &entry.installed {
        for command in &installed.manifest.commands {
            haystack.push(' ');
            haystack.push_str(&command.title);
            haystack.push(' ');
            haystack.push_str(command.id.as_str());
        }
    }
    let haystack = haystack.to_lowercase();
    query
        .split_whitespace()
        .all(|token| haystack.contains(token))
}

/// 已知分类 ID 的中文展示名；未知分类保持稳定英文 ID，便于第三方扩展。
pub fn category_label(id: &str) -> &str {
    match id {
        "productivity" => "效率",
        "developer-tools" => "开发工具",
        "security" => "安全隐私",
        "utilities" => "实用工具",
        "local" => "本地",
        _ => id,
    }
}

/// 把插件 ID 或分类映射到内嵌图标名；未知插件使用市场/文件回退图标避免空白。
pub fn icon_key_for(plugin_id: &str, category: Option<&str>) -> String {
    match plugin_id {
        "runba.calculator" => "calculator".to_owned(),
        "runba.code-helper" => "codehelper".to_owned(),
        "runba.password" => "password".to_owned(),
        "runba.json-editor" => "json".to_owned(),
        "runba.qrcode" => "qrcode".to_owned(),
        "runba.clipboard" => "clipboard".to_owned(),
        _ => match category {
            Some("developer-tools") => "json".to_owned(),
            Some("security") => "password".to_owned(),
            Some("productivity") => "notes".to_owned(),
            Some("utilities") => "store".to_owned(),
            _ => {
                if plugin_id.contains("market") {
                    "market".to_owned()
                } else {
                    "store".to_owned()
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use runba_plugin_manager::{AuthorizationSnapshot, PluginSummary, SourceInfo};

    /// 构造最小已安装详情样本，用于验证列表状态与本地来源区分。
    fn sample_details(id: &str, name: &str, version: &str, state: PluginState) -> PluginDetails {
        let mut manifest = runba_contracts::decode_manifest(
            br#"{
              "schemaVersion": 1,
              "id": "com.example.demo",
              "name": "Demo",
              "version": "1.0.0",
              "description": "Demo plugin",
              "author": "Example",
              "license": "MIT",
              "apiVersion": 1,
              "minHostVersion": "0.1.0",
              "platforms": ["windows", "macos", "linux"],
              "runtime": "script",
              "entry": "dist/main.js",
              "commands": [{"id":"run","title":"Run","accepts":["text"],"mode":"instant"}],
              "permissions": ["storage"]
            }"#,
        )
        .expect("manifest");
        manifest.id = runba_contracts::PluginId(id.to_owned());
        manifest.name = name.to_owned();
        manifest.version = runba_contracts::Semver(version.to_owned());
        let summary = PluginSummary {
            id: id.to_owned(),
            name: name.to_owned(),
            version: version.to_owned(),
            state,
            source: SourceInfo {
                kind: SourceKind::Local,
                origin: "demo.runba".to_owned(),
                official: false,
                publisher_id: None,
                publisher_name: None,
                catalog_sequence: None,
                catalog_digest: None,
                download_sha256: None,
                download_size: None,
            },
            authorization: AuthorizationSnapshot {
                plugin_id: id.to_owned(),
                plugin_version: version.to_owned(),
                declared: vec!["storage".to_owned()],
                install_approved: vec!["storage".to_owned()],
                runtime_granted: Vec::new(),
                revoked: Vec::new(),
                effective_granted: if state == PluginState::Active {
                    vec!["storage".to_owned()]
                } else {
                    Vec::new()
                },
                effective: state == PluginState::Active,
                epoch: 1,
            },
            install_dir: PathBuf::from("demo"),
            data_dir: PathBuf::from("demo/data"),
            last_failure: None,
            installed_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        PluginDetails { summary, manifest }
    }

    /// 空目录下本地导入的插件仍出现在“已安装”页签并可被选中。
    #[test]
    fn local_only_installed_plugin_is_listed_and_selected() {
        let details = sample_details("com.example.demo", "Demo", "1.0.0", PluginState::Active);
        let initial = InitialData {
            market: MarketStatusView::default(),
            catalog: None,
            installed: vec![details],
            retained: Vec::new(),
            recovery: None,
        };
        let mut controller = PluginCenterController::new(initial);
        controller.set_tab(CenterTab::Installed);
        let entries = controller.visible_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "com.example.demo");
        assert!(entries[0].local_only());
        assert_eq!(controller.selected_id(), Some("com.example.demo"));
    }

    /// 清除数据必须先进入二次确认；已有确认不可被其他目标替换，取消无损且确认只取出一次。
    #[test]
    fn clear_data_confirmation_cancel_is_lossless_and_confirm_takes_once() {
        let details = sample_details("com.example.demo", "Demo", "1.0.0", PluginState::Disabled);
        let other = sample_details("com.example.other", "Other", "1.0.0", PluginState::Disabled);
        let initial = InitialData {
            market: MarketStatusView::default(),
            catalog: None,
            installed: vec![details, other],
            retained: Vec::new(),
            recovery: None,
        };
        let mut controller = PluginCenterController::new(initial);
        assert!(controller.request_clear_data_confirmation("com.example.demo", "Demo"));
        let pending = controller
            .state()
            .clear_data_confirmation
            .as_ref()
            .expect("应进入二次确认");
        assert_eq!(pending.plugin_id, "com.example.demo");
        assert_eq!(pending.plugin_name, "Demo");
        assert_eq!(controller.state().installed.len(), 2);
        assert!(
            !controller.request_clear_data_confirmation("com.example.other", "Other"),
            "已有确认弹层不得替换待确认目标"
        );
        assert_eq!(
            controller
                .state()
                .clear_data_confirmation
                .as_ref()
                .expect("原目标保持")
                .plugin_id,
            "com.example.demo"
        );
        assert!(controller.cancel_clear_data_confirmation().is_some());
        assert!(controller.state().clear_data_confirmation.is_none());
        assert_eq!(controller.state().installed.len(), 2);
        assert!(controller.request_clear_data_confirmation("com.example.other", "Other"));
        assert_eq!(
            controller
                .take_clear_data_confirmation()
                .expect("确认应取出一次")
                .plugin_id,
            "com.example.other"
        );
        assert!(controller.take_clear_data_confirmation().is_none());
        assert!(!controller.request_clear_data_confirmation("missing.plugin", "Missing"));
    }

    /// 空列表与未配置市场时选中项为空，搜索与分类不会崩溃。
    #[test]
    fn empty_state_and_unknown_category_are_safe() {
        let initial = InitialData {
            market: MarketStatusView {
                configured: false,
                ..Default::default()
            },
            catalog: None,
            installed: Vec::new(),
            retained: Vec::new(),
            recovery: None,
        };
        let mut controller = PluginCenterController::new(initial);
        assert!(controller.selected_id().is_none());
        controller.set_query("json");
        controller.set_tab(CenterTab::Category("missing".to_owned()));
        assert!(controller.visible_entries().is_empty());
        assert_eq!(category_label("missing"), "missing");
        assert_eq!(category_label("developer-tools"), "开发工具");
    }

    /// 本地打开队列必须有界、去重且 FIFO；重复不新增，满额明确返回 Full。
    #[test]
    fn local_import_queue_is_bounded_deduped_and_fifo() {
        let initial = InitialData {
            market: MarketStatusView::default(),
            catalog: None,
            installed: Vec::new(),
            retained: Vec::new(),
            recovery: None,
        };
        let mut controller = PluginCenterController::new(initial);
        assert_eq!(controller.state().queued_local_import_count(), 0);

        let first_path = PathBuf::from("alpha.runba");
        assert_eq!(
            controller.enqueue_local_import(first_path.clone()),
            LocalImportQueueOutcome::Queued { position: 1 }
        );
        assert_eq!(
            controller.enqueue_local_import(first_path.clone()),
            LocalImportQueueOutcome::Duplicate { position: 1 }
        );
        assert_eq!(controller.state().queued_local_import_count(), 1);
        assert_eq!(
            controller.state().queued_local_imports[0].display_name,
            "alpha.runba"
        );

        for index in 2..=MAX_QUEUED_LOCAL_IMPORTS {
            let path = PathBuf::from(format!("queued-{index}.runba"));
            assert_eq!(
                controller.enqueue_local_import(path),
                LocalImportQueueOutcome::Queued { position: index }
            );
        }
        assert_eq!(
            controller.enqueue_local_import(PathBuf::from("overflow.runba")),
            LocalImportQueueOutcome::Full {
                limit: MAX_QUEUED_LOCAL_IMPORTS
            }
        );
        assert_eq!(
            controller.state().queued_local_import_count(),
            MAX_QUEUED_LOCAL_IMPORTS
        );
        assert_eq!(
            controller.queued_local_import_position(&first_path),
            Some(1)
        );
        assert_eq!(
            controller.pop_queued_local_import(),
            Some(first_path.clone())
        );
        assert_eq!(controller.queued_local_import_position(&first_path), None);
        assert_eq!(
            controller.pop_queued_local_import(),
            Some(PathBuf::from("queued-2.runba"))
        );
        assert_eq!(
            controller.enqueue_local_import(first_path),
            LocalImportQueueOutcome::Queued {
                position: MAX_QUEUED_LOCAL_IMPORTS - 1
            }
        );
        assert_eq!(
            controller.clear_queued_local_imports(),
            MAX_QUEUED_LOCAL_IMPORTS - 1
        );
        assert!(controller.pop_queued_local_import().is_none());
    }
}
