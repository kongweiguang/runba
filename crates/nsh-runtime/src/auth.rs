// @author kongweiguang

//! 权限核验端口与 P11 管理器接线。
//!
//! 运行时不在启动时缓存一份权限清单就长期沿用，而是每次 host.call 都查询当前
//! 授权快照、当前生效集合、授权代次与细项权限。这样 P11 的撤销、禁用、卸载和
//! 更新的即时生效不依赖调用方主动刷新缓存；P11 `PluginManager` 直接实现该端口，
//! 验收也可用 `StaticOracle` 构造受控样本。

use std::collections::BTreeMap;
use std::sync::Mutex;

use runba_contracts::Permission;
use runba_plugin_manager::{AuthorizationSnapshot, PluginManager};

/// 运行时所需的实时授权查询端口。
///
/// 同时提供完整快照与逐项检查，目的是让契约校验（需要 grants 列表）和宿主侧
/// 实际敏感方法执行（需要 has_permission / has_network_permission）使用同一
/// 时刻的权威状态；实现不得返回缓存过期数据。
pub trait AuthorizationOracle: Send + Sync {
    /// 返回指定插件当前授权快照；不存在、挂起或未激活时返回 `None`。
    fn snapshot(&self, plugin_id: &str) -> Option<AuthorizationSnapshot>;

    /// 一次读取同时返回授权快照与实例绑定代次，避免并发变更拼接出不一致状态。
    ///
    /// 默认实现把快照 epoch 当作绑定代次，保持隔离测试端口原有失效语义；
    /// P11 管理器会覆盖此方法，使纯新增授权推进 epoch 但保留绑定代次。
    fn snapshot_with_binding(&self, plugin_id: &str) -> Option<(AuthorizationSnapshot, u64)> {
        self.snapshot(plugin_id).map(|snapshot| {
            let binding = snapshot.epoch;
            (snapshot, binding)
        })
    }

    /// 精确核验某条权限当前是否生效。
    fn has_permission(&self, plugin_id: &str, permission: &str) -> bool;

    /// 按 v1 域名规则核验网络权限；用于执行前的独立复核。
    fn has_network_permission(&self, plugin_id: &str, host: &str) -> bool;
}

impl AuthorizationOracle for PluginManager {
    /// P11 管理器的授权快照接口；读取失败或挂起事务期间返回 `None` 拒绝执行。
    fn snapshot(&self, plugin_id: &str) -> Option<AuthorizationSnapshot> {
        self.authorization(plugin_id).ok()
    }

    /// 复用 P11 同一注册表记录的原子读取，返回快照与实例绑定代次。
    ///
    /// 不能用快照权限集合推断连续性：撤销后重授、禁用重启、版本切换与重装
    /// 都会改变绑定代次，即使权限集合重新变回超集也必须让旧 NSH 令牌失败。
    fn snapshot_with_binding(&self, plugin_id: &str) -> Option<(AuthorizationSnapshot, u64)> {
        PluginManager::authorization_with_binding(self, plugin_id).ok()
    }

    /// 每次都回读管理器持久化后的有效权限集合，不做本地正向缓存。
    fn has_permission(&self, plugin_id: &str, permission: &str) -> bool {
        PluginManager::has_permission(self, plugin_id, permission)
    }

    /// 网络权限交给 P11 的 domain_matches 规则，避免运行时实现第二套通配语义。
    fn has_network_permission(&self, plugin_id: &str, host: &str) -> bool {
        PluginManager::has_network_permission(self, plugin_id, host)
    }
}

/// 可测试的静态授权实现：保存快照并允许测试显式改变生效集合或授权代次。
#[derive(Debug)]
pub struct StaticOracle {
    snapshots: Mutex<BTreeMap<String, AuthorizationSnapshot>>,
}

impl StaticOracle {
    /// 从单个描述符的授权快照构造；测试可按需追加更多插件。
    pub fn from_snapshot(snapshot: AuthorizationSnapshot) -> Self {
        let mut snapshots = BTreeMap::new();
        snapshots.insert(snapshot.plugin_id.clone(), snapshot);
        Self {
            snapshots: Mutex::new(snapshots),
        }
    }

    /// 替换指定插件的授权快照，用于模拟授权变化或 epoch 递增。
    pub fn replace(&self, snapshot: AuthorizationSnapshot) {
        self.snapshots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(snapshot.plugin_id.clone(), snapshot);
    }

    /// 撤销一条权限并递增 epoch，同时从 effective_granted 移除；用于不接 P11 的
    /// 单测模拟真实撤销后的状态，不绕过生产代码的逐次核验路径。
    pub fn revoke(&self, plugin_id: &str, permission: &str) {
        let mut snapshots = self
            .snapshots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(snapshot) = snapshots.get_mut(plugin_id) {
            snapshot.revoked.push(permission.to_owned());
            snapshot.revoked.sort();
            snapshot.revoked.dedup();
            snapshot
                .effective_granted
                .retain(|grant| grant != permission);
            snapshot.epoch = snapshot.epoch.saturating_add(1);
        }
    }

    /// 停用插件快照：有效权限清空且 effective=false，模拟禁用/卸载后的拒绝。
    pub fn disable(&self, plugin_id: &str) {
        let mut snapshots = self
            .snapshots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(snapshot) = snapshots.get_mut(plugin_id) {
            snapshot.effective = false;
            snapshot.effective_granted.clear();
            snapshot.epoch = snapshot.epoch.saturating_add(1);
        }
    }
}

impl AuthorizationOracle for StaticOracle {
    /// 返回当前快照；未激活返回 `None`，与 P11 的有效权限语义一致。
    fn snapshot(&self, plugin_id: &str) -> Option<AuthorizationSnapshot> {
        self.snapshots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(plugin_id)
            .cloned()
    }

    /// 精确检查生效权限集合。
    fn has_permission(&self, plugin_id: &str, permission: &str) -> bool {
        self.snapshot(plugin_id)
            .is_some_and(|snapshot| snapshot.effective && snapshot.has_permission(permission))
    }

    /// 与合同 domain_matches 一致的域名核验，避免测试夹具放宽网络通配语义。
    fn has_network_permission(&self, plugin_id: &str, host: &str) -> bool {
        let Some(snapshot) = self
            .snapshot(plugin_id)
            .filter(|snapshot| snapshot.effective)
        else {
            return false;
        };
        snapshot.effective_granted.iter().any(|permission| {
            let Some(granted_host) = permission.strip_prefix("network:") else {
                return false;
            };
            runba_contracts::domain_matches(granted_host, host)
        })
    }
}

/// 将当前生效集合与命令级收窄求交，构造合同校验所需的权限列表。
///
/// 命令级 `permissions` 只收窄、不扩张；省略时继承清单。返回值仍只代表校验输入，
/// 真正执行敏感方法前还会按方法目录逐项回调 oracle，防止快照与执行间发生撤销。
pub fn effective_grants(
    snapshot: &AuthorizationSnapshot,
    command_permissions: Option<&Vec<Permission>>,
) -> Vec<Permission> {
    if !snapshot.effective {
        return Vec::new();
    }
    snapshot
        .effective_granted
        .iter()
        .filter(|granted| {
            command_permissions.is_none_or(|allowed| {
                allowed
                    .iter()
                    .any(|permission| permission.as_str() == granted.as_str())
            })
        })
        .map(|granted| Permission(granted.clone()))
        .collect()
}
