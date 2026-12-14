// @author kongweiguang

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::OptionalExtension;
use serde_json::Value;

use crate::database::SqliteStore;
use crate::error::{RecoveryAction, StorageError, StorageErrorKind, from_sqlite_error};

const MAX_NAMESPACE_LEN: usize = 128;
const MAX_KEY_LEN: usize = 256;

/// 一条设置记录；值是 JSON，便于应用、插件命名空间与 P21 导入导出统一存储。
#[derive(Debug, Clone, PartialEq)]
pub struct SettingEntry {
    pub namespace: String,
    pub key: String,
    pub value: Value,
    pub updated_at_unix_ms: u64,
}

/// 命名空间设置存储适配器，供宿主设置、插件独立设置和插件键值数据复用。
///
/// 约定命名空间：宿主使用 `app`，插件设置使用 `plugin-settings:{plugin_id}`，
/// 插件存储使用 `plugin:{plugin_id}`。所有读写都走参数化 SQL，值与键永不写入
/// 诊断日志或错误消息；数据库连接锁由底层 `SqliteStore` 串行化。
#[derive(Clone)]
pub struct SettingsStore {
    store: Arc<SqliteStore>,
}

impl SettingsStore {
    /// 绑定到已打开的 SQLite 句柄；不复制连接，多个适配器共享同一存储生命周期。
    pub fn new(store: Arc<SqliteStore>) -> Self {
        Self { store }
    }

    /// 读取指定命名空间和键的 JSON 值；不存在返回 None。
    pub fn get(&self, namespace: &str, key: &str) -> Result<Option<Value>, StorageError> {
        validate_namespace(namespace)?;
        validate_key(key)?;
        let db_path = self.store.paths().database_path();
        let connection = self.store.lock_connection()?;
        let raw: Option<String> = connection
            .query_row(
                "SELECT value_json FROM settings WHERE namespace = ?1 AND key = ?2",
                rusqlite::params![namespace, key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| from_sqlite_error("settings-get", &db_path, error))?;
        match raw {
            None => Ok(None),
            Some(text) => serde_json::from_str::<Value>(&text).map(Some).map_err(|_| {
                // 不回显 value_json，避免损坏或手工修改的设置内容进入诊断。
                StorageError::new(
                    StorageErrorKind::Sqlite,
                    "settings-get",
                    "设置记录的 JSON 内容无效（内容已隐藏）",
                    RecoveryAction::Retry,
                )
                .with_path(self.store.paths().database_path())
            }),
        }
    }

    /// 写入或覆盖单条设置值，使用 SQLite upsert 保证同键更新原子生效。
    pub fn set(&self, namespace: &str, key: &str, value: &Value) -> Result<(), StorageError> {
        validate_namespace(namespace)?;
        validate_key(key)?;
        let serialized = serde_json::to_string(value).map_err(|_| {
            StorageError::new(
                StorageErrorKind::InvalidInput,
                "settings-set",
                "设置值无法序列化为 JSON（内容已隐藏）",
                RecoveryAction::CorrectInput { field: "value" },
            )
        })?;
        let db_path = self.store.paths().database_path();
        let connection = self.store.lock_connection()?;
        connection
            .execute(
                "INSERT INTO settings(namespace, key, value_json, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(namespace, key) DO UPDATE SET
                     value_json = excluded.value_json,
                     updated_at_ms = excluded.updated_at_ms",
                rusqlite::params![namespace, key, serialized, now_unix_ms() as i64],
            )
            .map_err(|error| from_sqlite_error("settings-set", &db_path, error))?;
        Ok(())
    }

    /// 删除单条设置；返回是否确实删除了已有记录。
    pub fn remove(&self, namespace: &str, key: &str) -> Result<bool, StorageError> {
        validate_namespace(namespace)?;
        validate_key(key)?;
        let db_path = self.store.paths().database_path();
        let connection = self.store.lock_connection()?;
        let affected = connection
            .execute(
                "DELETE FROM settings WHERE namespace = ?1 AND key = ?2",
                rusqlite::params![namespace, key],
            )
            .map_err(|error| from_sqlite_error("settings-remove", &db_path, error))?;
        Ok(affected > 0)
    }

    /// 列出命名空间下全部或指定前缀的设置，按 key 升序返回；值解析失败不回显原文。
    pub fn list(
        &self,
        namespace: &str,
        prefix: Option<&str>,
    ) -> Result<Vec<SettingEntry>, StorageError> {
        validate_namespace(namespace)?;
        if let Some(prefix) = prefix
            && prefix.len() > MAX_KEY_LEN
        {
            return Err(invalid_input("prefix"));
        }
        let db_path = self.store.paths().database_path();
        let connection = self.store.lock_connection()?;
        let mut statement = connection
            .prepare(
                "SELECT key, value_json, updated_at_ms FROM settings
                 WHERE namespace = ?1 ORDER BY key ASC",
            )
            .map_err(|error| from_sqlite_error("settings-list", &db_path, error))?;
        let rows = statement
            .query_map(rusqlite::params![namespace], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|error| from_sqlite_error("settings-list", &db_path, error))?;
        let mut entries = Vec::new();
        for row in rows {
            let (key, raw_value, updated_at_ms) =
                row.map_err(|error| from_sqlite_error("settings-list", &db_path, error))?;
            if let Some(prefix) = prefix
                && !key.starts_with(prefix)
            {
                continue;
            }
            let value = serde_json::from_str::<Value>(&raw_value).map_err(|_| {
                StorageError::new(
                    StorageErrorKind::Sqlite,
                    "settings-list",
                    "设置记录的 JSON 内容无效（内容已隐藏）",
                    RecoveryAction::Retry,
                )
                .with_path(self.store.paths().database_path())
            })?;
            entries.push(SettingEntry {
                namespace: namespace.to_owned(),
                key,
                value,
                updated_at_unix_ms: u64::try_from(updated_at_ms).unwrap_or(0),
            });
        }
        Ok(entries)
    }

    /// 删除整个命名空间并返回删除条数，供插件卸载或设置重置显式调用。
    pub fn delete_namespace(&self, namespace: &str) -> Result<usize, StorageError> {
        validate_namespace(namespace)?;
        let db_path = self.store.paths().database_path();
        let connection = self.store.lock_connection()?;
        let affected = connection
            .execute(
                "DELETE FROM settings WHERE namespace = ?1",
                rusqlite::params![namespace],
            )
            .map_err(|error| from_sqlite_error("settings-delete-namespace", &db_path, error))?;
        Ok(affected)
    }
}

/// 校验命名空间非空、长度受限且不含控制字符；避免空键或跨行注入日志键。
fn validate_namespace(namespace: &str) -> Result<(), StorageError> {
    if namespace.is_empty() {
        return Err(invalid_input("namespace"));
    }
    if namespace.len() > MAX_NAMESPACE_LEN {
        return Err(StorageError::new(
            StorageErrorKind::InvalidInput,
            "settings",
            format!("命名空间长度超过 {MAX_NAMESPACE_LEN} 字节"),
            RecoveryAction::CorrectInput { field: "namespace" },
        ));
    }
    if namespace.chars().any(char::is_control) {
        return Err(invalid_input("namespace"));
    }
    Ok(())
}

/// 校验设置键非空、长度受限且不含控制字符；键名本身可读但不参与诊断输出。
fn validate_key(key: &str) -> Result<(), StorageError> {
    if key.is_empty() {
        return Err(invalid_input("key"));
    }
    if key.len() > MAX_KEY_LEN {
        return Err(StorageError::new(
            StorageErrorKind::InvalidInput,
            "settings",
            format!("设置键长度超过 {MAX_KEY_LEN} 字节"),
            RecoveryAction::CorrectInput { field: "key" },
        ));
    }
    if key.chars().any(char::is_control) {
        return Err(invalid_input("key"));
    }
    Ok(())
}

/// 构造字段级输入错误，让调用方知道修正哪个参数而不是重试无效写入。
fn invalid_input(field: &'static str) -> StorageError {
    StorageError::new(
        StorageErrorKind::InvalidInput,
        "settings",
        format!("设置字段 `{field}` 非法：不能为空、超长或包含控制字符"),
        RecoveryAction::CorrectInput { field },
    )
}

/// 返回当前 Unix 毫秒时间戳；时钟异常回退为 0，不影响读写语义。
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IsolatedWorkspace;
    use crate::database::{SqliteConfig, SqliteStore};
    use crate::paths::{StorageEnvironment, StoragePaths};

    /// 验证设置增删改查、前缀过滤和命名空间清理，非法输入返回字段级错误。
    #[test]
    fn settings_crud_prefixes_and_validation() {
        let mut workspace = IsolatedWorkspace::create("p06-settings").expect("创建隔离目录");
        let paths =
            StoragePaths::under_root(StorageEnvironment::Test, workspace.root()).expect("构造路径");
        let store = Arc::new(SqliteStore::open(&paths, SqliteConfig::default()).expect("打开存储"));
        let settings = SettingsStore::new(store.clone());
        settings
            .set("app", "window.width", &serde_json::json!(800))
            .expect("写入宽度");
        settings
            .set("app", "window.height", &serde_json::json!(600))
            .expect("写入高度");
        settings
            .set("app", "hotkey", &serde_json::json!("Alt+Space"))
            .expect("写入快捷键");
        settings
            .set(
                "plugin:runba.calculator",
                "precision",
                &serde_json::json!(12),
            )
            .expect("写入插件设置");
        assert_eq!(
            settings.get("app", "window.width").expect("读取"),
            Some(serde_json::json!(800))
        );
        let window_entries = settings.list("app", Some("window.")).expect("前缀列表");
        assert_eq!(window_entries.len(), 2);
        assert_eq!(window_entries[0].key, "window.height");
        assert_eq!(window_entries[1].key, "window.width");
        assert_eq!(settings.list("app", None).expect("全部列表").len(), 3);
        assert_eq!(
            settings
                .get("plugin:runba.calculator", "precision")
                .expect("插件读取"),
            Some(serde_json::json!(12))
        );
        assert!(settings.remove("app", "hotkey").expect("删除"));
        assert!(
            !settings
                .remove("app", "hotkey")
                .expect("重复删除幂等返回 false")
        );
        assert_eq!(
            settings
                .delete_namespace("plugin:runba.calculator")
                .expect("删除命名空间"),
            1
        );
        assert!(
            settings
                .list("plugin:runba.calculator", None)
                .expect("列表")
                .is_empty()
        );

        let error = settings
            .set("app", "bad\nkey", &serde_json::json!(1))
            .expect_err("控制字符键应被拒绝");
        assert_eq!(error.kind(), StorageErrorKind::InvalidInput);
        assert_eq!(
            error.recovery(),
            &RecoveryAction::CorrectInput { field: "key" }
        );
        assert!(error.to_string().contains("修正输入字段"));
        drop(settings);
        drop(store);
        workspace.cleanup().expect("清理隔离目录");
    }
}
