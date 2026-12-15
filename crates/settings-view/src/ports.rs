// @author kongweiguang

//! 宿主应用端口与隔离测试适配器。
//!
//! 设置服务通过 `SettingsHostPort` 把已持久化的分组交给桌面真实适配器应用，
//! 再读取宿主回报实际状态完成回读校验；真实桌面适配器（窗口宽度/主题/快捷键/
//! 开机启动等）由桌面组合根注入。本模块的 `MemoryHostPort` 只用于单元测试和
//! 隔离示例，不写系统开机项、快捷键注册表或任何正式数据。

use std::collections::BTreeSet;
use std::sync::Mutex;

use runba_platform::conflict_suggestions;
use serde::{Deserialize, Serialize};

use crate::model::{
    AppearanceSettings, CustomSettings, GeneralSettings, ItemShortcut, PluginSettings,
    PrivacySettings, SearchSettings, SettingsSection, SettingsState, ShortcutConflict,
};

/// 宿主端口错误；只包含稳定码与单行原因，不携带用户设置内容。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortError {
    code: String,
    message: String,
}

impl PortError {
    /// 构造端口错误；调用方按 code 分类，message 用于界面就地提示。
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: crate::error::sanitize_single_line(&message.into()),
        }
    }

    /// 稳定错误码。
    pub fn code(&self) -> &str {
        &self.code
    }

    /// 单行可读原因。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for PortError {
    /// 输出稳定码与原因，便于应用层拼装可恢复错误。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PortError {}

/// 宿主端口会话令牌；设置视图/服务生命周期结束后，旧令牌的排队请求与后续请求必须被拒绝。
///
/// 默认实现返回 0 供简单内存替身兼容；桌面适配器使用递增非零令牌隔离每次设置会话。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HostSessionId(pub u64);

/// 快捷键分组回读；`conflict` 仅在某次应用被占用时出现在 apply 返回值中。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutReadback {
    pub global: String,
    pub item_shortcuts: Vec<ItemShortcut>,
    pub conflict: Option<ShortcutConflict>,
}

/// 宿主回报实际生效的分组值；服务用它与期望分组逐字段比较，不一致即触发回滚。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "section", content = "value", rename_all = "kebab-case")]
pub enum HostReadback {
    General(GeneralSettings),
    Appearance(AppearanceSettings),
    Shortcut(ShortcutReadback),
    Search(SearchSettings),
    Custom(CustomSettings),
    Privacy(PrivacySettings),
    Plugins(PluginSettings),
}

impl HostReadback {
    /// 返回回读对应的分组，检验端口没有错位返回其它分组。
    pub fn section(&self) -> SettingsSection {
        match self {
            Self::General(_) => SettingsSection::General,
            Self::Appearance(_) => SettingsSection::Appearance,
            Self::Shortcut(_) => SettingsSection::Shortcut,
            Self::Search(_) => SettingsSection::Search,
            Self::Custom(_) => SettingsSection::Custom,
            Self::Privacy(_) => SettingsSection::Privacy,
            Self::Plugins(_) => SettingsSection::Plugins,
        }
    }
}

/// 桌面组合根实现的应用与回读端口。
///
/// 实现必须同步返回真实应用后的状态或错误：不能只写内存假装成功，也不能在
/// UI 线程调用；服务已在独立后台线程调用它。快捷键冲突应返回 `conflict`，
/// 不要返回 Err 或静默换成其它组合。开机启动只保存用户意图，真实系统登录项
/// 操作由桌面适配器在用户显式操作后完成并回读，本 crate 不直接修改系统设置。
pub trait SettingsHostPort: Send + Sync {
    /// 建立一次新的宿主通信会话；关闭窗口/恢复后旧会话令牌失效。
    fn open_session(&self) -> HostSessionId {
        HostSessionId(0)
    }

    /// 关闭并拒绝指定会话的队列请求与后续调用；实现必须快速唤醒等待方。
    fn close_session(&self, _session: HostSessionId) {}

    /// 应用指定分组并返回宿主实际生效状态。
    fn apply_section(
        &self,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError>;

    /// 读取宿主当前实际生效的分组状态，用于应用后回读与导入失败回滚。
    fn read_section(&self, section: SettingsSection) -> Result<HostReadback, PortError>;

    /// 带会话令牌的应用入口；旧会话请求在到达主线程前被拒绝。
    fn apply_section_for(
        &self,
        _session: HostSessionId,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        self.apply_section(section, state)
    }

    /// 带会话令牌的回读入口；旧会话请求在到达主线程前被拒绝。
    fn read_section_for(
        &self,
        _session: HostSessionId,
        section: SettingsSection,
    ) -> Result<HostReadback, PortError> {
        self.read_section(section)
    }
}

/// 仅用于测试与隔离示例的内存端口；记录调用历史并支持故障/冲突注入。
pub struct MemoryHostPort {
    applied: Mutex<SettingsState>,
    conflicts: Mutex<BTreeSet<String>>,
    fail_next: Mutex<Option<SettingsSection>>,
    mismatch_next: Mutex<Option<SettingsSection>>,
    apply_log: Mutex<Vec<SettingsSection>>,
    startup_history: Mutex<Vec<bool>>,
    sessions: Mutex<(u64, BTreeSet<u64>)>,
}

impl MemoryHostPort {
    /// 用给定初始状态创建内存端口；不接触任何系统配置或正式数据。
    pub fn new(initial: &SettingsState) -> Self {
        Self {
            applied: Mutex::new(initial.clone()),
            conflicts: Mutex::new(BTreeSet::new()),
            fail_next: Mutex::new(None),
            mismatch_next: Mutex::new(None),
            apply_log: Mutex::new(Vec::new()),
            startup_history: Mutex::new(Vec::new()),
            sessions: Mutex::new((0, BTreeSet::new())),
        }
    }

    /// 校验会话令牌仍有效；测试内存端口与桌面端口保持同一旧会话拒绝语义。
    fn ensure_session(&self, session: HostSessionId) -> Result<(), PortError> {
        let guard = lock(&self.sessions);
        if session.0 != 0 && guard.1.contains(&session.0) {
            Ok(())
        } else {
            Err(PortError::new(
                "host-session-closed",
                "设置会话已关闭，旧请求已拒绝",
            ))
        }
    }

    /// 标记某个快捷键组合会被占用；保存规范化文本，避免大小写差异漏判。
    pub fn add_conflict(&self, shortcut: &str) -> Result<(), PortError> {
        let parsed = runba_platform::Shortcut::parse(shortcut)
            .map_err(|reason| PortError::new("invalid-shortcut", reason))?;
        lock(&self.conflicts).insert(parsed.normalized());
        Ok(())
    }

    /// 解除某个快捷键的占用标记，便于测试候选重试成功。
    pub fn remove_conflict(&self, shortcut: &str) -> Result<(), PortError> {
        let parsed = runba_platform::Shortcut::parse(shortcut)
            .map_err(|reason| PortError::new("invalid-shortcut", reason))?;
        lock(&self.conflicts).remove(&parsed.normalized());
        Ok(())
    }

    /// 注入下一次指定分组应用失败，用于验证持久化与宿主状态回滚。
    pub fn fail_next(&self, section: SettingsSection) {
        *lock(&self.fail_next) = Some(section);
    }

    /// 注入下一次指定分组回读不一致，用于验证回读校验会触发回滚。
    pub fn mismatch_next(&self, section: SettingsSection) {
        *lock(&self.mismatch_next) = Some(section);
    }

    /// 返回当前内存中宿主实际生效的完整设置快照。
    pub fn applied(&self) -> SettingsState {
        lock(&self.applied).clone()
    }

    /// 返回已应用到端口的分组调用顺序。
    pub fn apply_log(&self) -> Vec<SettingsSection> {
        lock(&self.apply_log).clone()
    }

    /// 返回端口观察到的开机启动意图变化序列，供测试确认只写入隔离端口。
    pub fn startup_history(&self) -> Vec<bool> {
        lock(&self.startup_history).clone()
    }

    /// 按分组把期望值写入内存状态；快捷键冲突时保持旧绑定不变。
    fn apply_inner(
        &self,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        if *lock(&self.fail_next) == Some(section) {
            *lock(&self.fail_next) = None;
            return Err(PortError::new(
                "injected-failure",
                format!("宿主端口模拟应用 {} 分组失败", section.as_str()),
            ));
        }
        if section == SettingsSection::Shortcut {
            let requested = state.shortcut.global.clone();
            if lock(&self.conflicts).contains(&requested) {
                let applied = lock(&self.applied);
                let parsed = runba_platform::Shortcut::parse(&requested)
                    .map_err(|reason| PortError::new("invalid-shortcut", reason))?;
                let conflicts = lock(&self.conflicts);
                let suggestions = conflict_suggestions(&parsed)
                    .into_iter()
                    .filter(|candidate| !conflicts.contains(candidate))
                    .collect::<Vec<_>>();
                lock(&self.apply_log).push(section);
                return Ok(HostReadback::Shortcut(ShortcutReadback {
                    global: applied.shortcut.global.clone(),
                    item_shortcuts: applied.shortcut.item_shortcuts.clone(),
                    conflict: Some(ShortcutConflict {
                        requested,
                        active: applied.shortcut.global.clone(),
                        suggestions,
                    }),
                }));
            }
        }
        let startup_change = if section == SettingsSection::General {
            let applied_before = lock(&self.applied).general.start_on_boot;
            Some((applied_before, state.general.start_on_boot))
        } else {
            None
        };
        {
            let mut applied = lock(&self.applied);
            match section {
                SettingsSection::General => applied.general = state.general.clone(),
                SettingsSection::Appearance => applied.appearance = state.appearance.clone(),
                SettingsSection::Shortcut => applied.shortcut = state.shortcut.clone(),
                SettingsSection::Search => applied.search = state.search.clone(),
                SettingsSection::Custom => applied.custom = state.custom.clone(),
                SettingsSection::Privacy => applied.privacy = state.privacy.clone(),
                SettingsSection::Plugins => applied.plugins = state.plugins.clone(),
            }
        }
        if let Some((before, after)) = startup_change
            && before != after
        {
            lock(&self.startup_history).push(after);
        }
        lock(&self.apply_log).push(section);
        if *lock(&self.mismatch_next) == Some(section) {
            *lock(&self.mismatch_next) = None;
            return Ok(mismatched_readback(section, state));
        }
        self.read_section(section)
    }

    /// 从内存状态读取指定分组，构造与真实桌面适配器一致的回报形状。
    fn read_inner(&self, section: SettingsSection) -> Result<HostReadback, PortError> {
        let applied = lock(&self.applied);
        Ok(match section {
            SettingsSection::General => HostReadback::General(applied.general.clone()),
            SettingsSection::Appearance => HostReadback::Appearance(applied.appearance.clone()),
            SettingsSection::Shortcut => HostReadback::Shortcut(ShortcutReadback {
                global: applied.shortcut.global.clone(),
                item_shortcuts: applied.shortcut.item_shortcuts.clone(),
                conflict: None,
            }),
            SettingsSection::Search => HostReadback::Search(applied.search.clone()),
            SettingsSection::Custom => HostReadback::Custom(applied.custom.clone()),
            SettingsSection::Privacy => HostReadback::Privacy(applied.privacy.clone()),
            SettingsSection::Plugins => HostReadback::Plugins(applied.plugins.clone()),
        })
    }
}

impl SettingsHostPort for MemoryHostPort {
    /// 分配递增会话号，供生命周期测试核对旧会话请求被拒绝。
    fn open_session(&self) -> HostSessionId {
        let mut guard = lock(&self.sessions);
        guard.0 = guard.0.saturating_add(1).max(1);
        let id = guard.0;
        guard.1.insert(id);
        HostSessionId(id)
    }

    /// 关闭会话令牌并移除登记；后续读写按旧会话拒绝。
    fn close_session(&self, session: HostSessionId) {
        lock(&self.sessions).1.remove(&session.0);
    }

    /// 在隔离内存里应用分组，供测试验证服务回读、冲突与回滚而不触碰真实系统。
    fn apply_section(
        &self,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        self.apply_inner(section, state)
    }

    /// 读取隔离内存当前分组，作为回读校验的另一条路径。
    fn read_section(&self, section: SettingsSection) -> Result<HostReadback, PortError> {
        self.read_inner(section)
    }

    /// 带会话校验的应用入口，模拟桌面端口拒绝旧窗口/恢复前请求。
    fn apply_section_for(
        &self,
        session: HostSessionId,
        section: SettingsSection,
        state: &SettingsState,
    ) -> Result<HostReadback, PortError> {
        self.ensure_session(session)?;
        self.apply_inner(section, state)
    }

    /// 带会话校验的回读入口，避免已关闭窗口继续读宿主状态。
    fn read_section_for(
        &self,
        session: HostSessionId,
        section: SettingsSection,
    ) -> Result<HostReadback, PortError> {
        self.ensure_session(session)?;
        self.read_inner(section)
    }
}

/// 构造与期望不同的回读值，专门验证服务不会把“端口返回 Ok”误判成应用成功。
fn mismatched_readback(section: SettingsSection, desired: &SettingsState) -> HostReadback {
    match section {
        SettingsSection::General => {
            let mut value = desired.general.clone();
            value.start_on_boot = !value.start_on_boot;
            HostReadback::General(value)
        }
        SettingsSection::Appearance => {
            let mut value = desired.appearance.clone();
            value.theme = match value.theme {
                crate::model::ThemeSetting::Dark => crate::model::ThemeSetting::Light,
                crate::model::ThemeSetting::Light => crate::model::ThemeSetting::Dark,
                crate::model::ThemeSetting::System => crate::model::ThemeSetting::Dark,
            };
            HostReadback::Appearance(value)
        }
        SettingsSection::Shortcut => {
            let mut readback = ShortcutReadback {
                global: desired.shortcut.global.clone(),
                item_shortcuts: desired.shortcut.item_shortcuts.clone(),
                conflict: None,
            };
            readback.global = runba_platform::Shortcut::default_shortcut().normalized();
            if readback.global == desired.shortcut.global {
                readback.global = "Ctrl+Alt+Shift+F11".to_owned();
            }
            HostReadback::Shortcut(readback)
        }
        SettingsSection::Search => {
            let mut value = desired.search.clone();
            value.ignore_patterns.push("__mismatch__".to_owned());
            HostReadback::Search(value)
        }
        SettingsSection::Custom => {
            let mut value = desired.custom.clone();
            value.aliases.push(crate::model::AliasBinding {
                item_id: "app:mismatch".to_owned(),
                alias: "mismatch".to_owned(),
            });
            HostReadback::Custom(value)
        }
        SettingsSection::Privacy => {
            let mut value = desired.privacy.clone();
            value.keep_search_history = !value.keep_search_history;
            HostReadback::Privacy(value)
        }
        SettingsSection::Plugins => {
            let mut value = desired.plugins.clone();
            value.developer_mode = !value.developer_mode;
            HostReadback::Plugins(value)
        }
    }
}

/// 统一处理锁中毒：测试或适配器 panic 后仍读取内部值，避免把毒锁当成业务错误。
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 内存端口必须按分组回读，冲突时不更新已生效快捷键，注入故障后下一次可恢复。
    #[test]
    fn memory_port_tracks_conflict_and_failure() {
        let state = SettingsState::default();
        let port = MemoryHostPort::new(&state);
        port.add_conflict("Ctrl+Alt+Space").expect("添加冲突");
        let mut next = state.clone();
        next.shortcut.global = "Ctrl+Alt+Space".to_owned();
        let readback = port
            .apply_section(SettingsSection::Shortcut, &next)
            .expect("冲突以回读表示");
        match readback {
            HostReadback::Shortcut(value) => {
                assert_eq!(value.global, "Alt+Space");
                let conflict = value.conflict.expect("应携带冲突");
                assert_eq!(conflict.requested, "Ctrl+Alt+Space");
                assert!(!conflict.suggestions.is_empty());
            }
            _ => panic!("应返回快捷键分组"),
        }
        assert_eq!(port.applied().shortcut.global, "Alt+Space");

        port.fail_next(SettingsSection::Appearance);
        let err = port
            .apply_section(SettingsSection::Appearance, &next)
            .expect_err("注入失败应返回错误");
        assert_eq!(err.code(), "injected-failure");
        assert!(
            port.apply_section(SettingsSection::Appearance, &next)
                .is_ok()
        );
    }

    /// 回读不一致注入必须返回错误值供服务触发回滚，不能影响正常读取。
    #[test]
    fn memory_port_can_inject_mismatched_readback() {
        let state = SettingsState::default();
        let port = MemoryHostPort::new(&state);
        port.mismatch_next(SettingsSection::Appearance);
        let readback = port
            .apply_section(SettingsSection::Appearance, &state)
            .expect("注入回读不一致");
        assert_ne!(readback, HostReadback::Appearance(state.appearance.clone()));
        assert_eq!(
            port.read_section(SettingsSection::Appearance)
                .expect("读取"),
            HostReadback::Appearance(state.appearance.clone())
        );
    }
}
