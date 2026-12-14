// @author kongweiguang

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::error::{RecoveryAction, StorageError, StorageErrorKind, from_io_error};
use crate::paths::StoragePaths;

const MAX_EVENT_CHARS: usize = 96;
const MAX_COMPONENT_CHARS: usize = 48;
const MAX_FIELD_KEY_CHARS: usize = 64;
const MAX_SAFE_SCALAR_BYTES: usize = 20;
const REDACTED_FIELD_KEY: &str = "redacted_field";
const REDACTED_VALUE: &str = "[REDACTED]";

/// 允许以非脱敏方式写入的结构化字段键白名单。
///
/// 只允许固定语义的计数、标志与版本类字段；任何未知键名都改为脱敏字段，
/// 避免调用方把敏感值藏在任意自定义字段名下写出。
const SAFE_FIELD_KEYS: &[&str] = &[
    "backup_count",
    "backups",
    "bytes",
    "count",
    "duration_ms",
    "elapsed_ms",
    "entries",
    "files",
    "healthy",
    "integrity_ok",
    "items",
    "migrated",
    "ok",
    "read_only",
    "result_count",
    "retries",
    "schema_version",
    "sequence",
    "size",
    "size_bytes",
    "version",
    "wal_ok",
];

/// 诊断日志级别；序列化为小写稳定字符串，方便日志检索与测试断言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl DiagnosticLevel {
    /// 输出稳定级别文本，不随 UI 文案变化。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// 日志轮转配置：限制单文件大小和保留的轮转文件数量，避免诊断无限增长。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogConfig {
    pub max_bytes: u64,
    pub max_files: u32,
}

impl Default for LogConfig {
    /// 默认单文件 1 MiB、保留 3 个轮转文件，满足桌面常驻体积约束。
    fn default() -> Self {
        Self {
            max_bytes: 1024 * 1024,
            max_files: 3,
        }
    }
}

/// 一条安全结构化诊断字段。
///
/// 非脱敏字段必须同时满足：完整键名不在敏感集合、键名在白名单内、值仅为布尔
/// 或十进制整数；任何其他输入都输出固定键 `redacted_field` 与 `[REDACTED]`，
/// 从结构上阻止敏感值借任意字段名或任意自由文本绕过脱敏。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticField {
    key: String,
    value: String,
    redacted: bool,
}

impl DiagnosticField {
    /// 构造公开字段；仅白名单键名与安全标量值会保留，其余全部强制脱敏。
    ///
    /// 敏感判断在键名清洗与截断之前对完整原始键名执行，并把 `-`、`.`、`_`
    /// 等分隔符归一化后匹配，同时覆盖中文敏感词，防止超长键名或非 ASCII 键绕过。
    pub fn public(key: impl Into<String>, value: impl Into<String>) -> Self {
        let raw_key = key.into();
        let raw_value = value.into();
        if is_sensitive_key(&raw_key) {
            return Self::redacted_unknown();
        }
        let normalized_key = sanitize_key(&raw_key);
        if is_safe_field_key(&normalized_key) && is_safe_scalar(&raw_value) {
            Self {
                key: normalized_key,
                value: raw_value,
                redacted: false,
            }
        } else if is_safe_field_key(&normalized_key) {
            Self {
                key: normalized_key,
                value: REDACTED_VALUE.to_owned(),
                redacted: true,
            }
        } else {
            Self::redacted_unknown()
        }
    }

    /// 构造强制脱敏字段；API 不接收原始值，也不把任意键名写入日志。
    pub fn redacted(_key: impl Into<String>) -> Self {
        Self::redacted_unknown()
    }

    /// 构造非敏感计数或容量字段；数值仍受白名单键名与完整敏感检查约束。
    pub fn count(key: impl Into<String>, count: usize) -> Self {
        Self::public(key, count.to_string())
    }

    /// 返回用于落盘的字段键名；脱敏字段统一使用固定安全键。
    pub fn key(&self) -> &str {
        &self.key
    }

    /// 返回最终落盘值；脱敏字段固定为 `[REDACTED]`。
    pub fn value(&self) -> &str {
        &self.value
    }

    /// 返回该字段是否已被脱敏。
    pub fn is_redacted(&self) -> bool {
        self.redacted
    }

    /// 构造固定安全键的脱敏字段，避免把可能夹带敏感内容的原始键名写进日志。
    fn redacted_unknown() -> Self {
        Self {
            key: REDACTED_FIELD_KEY.to_owned(),
            value: REDACTED_VALUE.to_owned(),
            redacted: true,
        }
    }
}

#[derive(Serialize)]
struct LogRecord<'a> {
    time_unix_ms: u64,
    level: &'static str,
    component: &'a str,
    event: &'a str,
    fields: &'a [DiagnosticField],
}

/// 脱敏结构化诊断日志器。
///
/// 日志与用户数据目录分离存放；每次写入前在进程内互斥并检查轮转，不持有
/// 跨调用文件句柄，降低 Windows 上测试清理或升级替换时的文件占用概率。
#[derive(Debug)]
pub struct DiagnosticLogger {
    paths: StoragePaths,
    config: LogConfig,
    write_lock: Mutex<()>,
}

impl DiagnosticLogger {
    /// 打开日志器并校验配置与日志目录；不会写入任何历史事件或用户数据。
    pub fn open(paths: &StoragePaths, config: LogConfig) -> Result<Self, StorageError> {
        if config.max_bytes == 0 {
            return Err(StorageError::new(
                StorageErrorKind::InvalidInput,
                "log-config",
                "日志单文件大小上限必须大于 0",
                RecoveryAction::CorrectInput { field: "max_bytes" },
            ));
        }
        if config.max_files == 0 || config.max_files > 32 {
            return Err(StorageError::new(
                StorageErrorKind::InvalidInput,
                "log-config",
                "轮转日志保留数量必须在 1 到 32 之间",
                RecoveryAction::CorrectInput { field: "max_files" },
            ));
        }
        let log_dir = paths.log_dir();
        if let Ok(metadata) = fs::metadata(log_dir)
            && !metadata.is_dir()
        {
            return Err(StorageError::new(
                StorageErrorKind::InvalidLayout,
                "log-open",
                "日志路径已被文件占用，应为目录",
                RecoveryAction::ReviewStorageLayout,
            )
            .with_path(log_dir));
        }
        fs::create_dir_all(log_dir).map_err(|error| from_io_error("log-open", log_dir, error))?;
        Ok(Self {
            paths: paths.clone(),
            config,
            write_lock: Mutex::new(()),
        })
    }

    /// 写入一条结构化诊断记录。
    ///
    /// component 与 event 应使用固定标签，只保留安全字符并截断控制字符；
    /// 字段值必须通过 `DiagnosticField` 构造，结构化白名单之外的内容全部脱敏。
    pub fn log(
        &self,
        level: DiagnosticLevel,
        component: &str,
        event: &str,
        fields: &[DiagnosticField],
    ) -> Result<(), StorageError> {
        let _guard = self.write_lock.lock().map_err(|_| {
            StorageError::new(
                StorageErrorKind::Io,
                "log-write",
                "诊断日志写锁已损坏",
                RecoveryAction::Retry,
            )
            .with_path(self.paths.log_file())
        })?;
        let log_file = self.paths.log_file();
        self.rotate_if_needed(&log_file)?;
        let component = sanitize_label(component, MAX_COMPONENT_CHARS, "unknown-component");
        let event = sanitize_label(event, MAX_EVENT_CHARS, "unknown-event");
        let record = LogRecord {
            time_unix_ms: now_unix_ms(),
            level: level.as_str(),
            component: &component,
            event: &event,
            fields,
        };
        let mut line = serde_json::to_string(&record).map_err(|_| {
            StorageError::new(
                StorageErrorKind::Io,
                "log-write",
                "序列化诊断日志失败",
                RecoveryAction::Retry,
            )
            .with_path(&log_file)
        })?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_file)
            .map_err(|error| from_io_error("log-open", &log_file, error))?;
        file.write_all(line.as_bytes())
            .map_err(|error| from_io_error("log-write", &log_file, error))?;
        Ok(())
    }

    /// 返回当前日志路径，供诊断界面展示或测试读取，不暴露用户数据内容。
    pub fn log_file(&self) -> PathBuf {
        self.paths.log_file()
    }

    /// 在写入前检查活动日志大小并在超限时轮转，最多保留配置的轮转数量。
    fn rotate_if_needed(&self, log_file: &Path) -> Result<(), StorageError> {
        let metadata = match fs::metadata(log_file) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(from_io_error("log-inspect", log_file, error)),
        };
        if metadata.len() < self.config.max_bytes {
            return Ok(());
        }
        let directory = self.paths.log_dir();
        let oldest = rotated_path(directory, self.config.max_files);
        remove_if_exists(&oldest)?;
        for index in (1..self.config.max_files).rev() {
            let from = rotated_path(directory, index);
            let to = rotated_path(directory, index + 1);
            if from.exists() {
                remove_if_exists(&to)?;
                fs::rename(&from, &to)
                    .map_err(|error| from_io_error("log-rotate", &from, error))?;
            }
        }
        let first = rotated_path(directory, 1);
        remove_if_exists(&first)?;
        fs::rename(log_file, &first)
            .map_err(|error| from_io_error("log-rotate", log_file, error))?;
        Ok(())
    }
}

/// 生成轮转日志文件路径，编号从 1 开始递增表示越旧。
fn rotated_path(log_dir: &Path, index: u32) -> PathBuf {
    log_dir.join(format!("runba.log.{index}"))
}

/// 删除已存在的旧轮转文件；不存在视为成功，其他错误带路径返回。
fn remove_if_exists(path: &Path) -> Result<(), StorageError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(from_io_error("log-rotate-remove", path, error)),
    }
}

/// 清洗字段键名：仅保留 ASCII 字母数字和 `_`、`-`、`.`，并截断到输出上限。
///
/// 仅用于输出显示与白名单匹配，敏感判断必须在这之前基于完整原始键名完成。
fn sanitize_key(input: &str) -> String {
    let mut output = String::new();
    for ch in input.chars() {
        if output.len() >= MAX_FIELD_KEY_CHARS {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            output.push(ch.to_ascii_lowercase());
        } else {
            output.push('_');
        }
    }
    if output.is_empty() {
        REDACTED_FIELD_KEY.to_owned()
    } else {
        output
    }
}

/// 判断清洗后的键名是否位于允许公开的安全结构化字段白名单。
fn is_safe_field_key(key: &str) -> bool {
    SAFE_FIELD_KEYS.contains(&key)
}

/// 判断公开值是否为布尔或有限长度十进制整数，拒绝任何任意自由文本进入日志。
fn is_safe_scalar(value: &str) -> bool {
    matches!(value, "true" | "false")
        || (!value.is_empty()
            && value.len() <= MAX_SAFE_SCALAR_BYTES
            && value.bytes().all(|byte| byte.is_ascii_digit()))
}

/// 对完整原始键名做敏感判断：先归一化分隔符，再覆盖 ASCII 与中文敏感词。
///
/// 检查发生在清洗和 64 字符截断之前，`api-key`、`private.key` 与
/// `"a"*64 + "password"` 都会命中；非 ASCII 键保留原字符检查中文敏感词。
fn is_sensitive_key(raw_key: &str) -> bool {
    let lower = raw_key.to_lowercase();
    if SENSITIVE_UNICODE_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return true;
    }
    let compact: String = lower
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect();
    SENSITIVE_ASCII_MARKERS
        .iter()
        .any(|marker| compact.contains(marker))
}

const SENSITIVE_ASCII_MARKERS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "authorization",
    "cookie",
    "credential",
    "apikey",
    "privatekey",
    "accesskey",
    "sessionkey",
    "clipboard",
    "input",
    "content",
    "body",
    "query",
    "prompt",
    "payload",
    "value",
    "text",
    "key",
];

const SENSITIVE_UNICODE_MARKERS: &[&str] = &[
    "密码",
    "口令",
    "密钥",
    "秘钥",
    "私钥",
    "令牌",
    "授权",
    "凭据",
    "凭证",
    "剪贴板",
    "输入",
    "内容",
    "正文",
    "敏感",
    "隐私",
    "会话",
];

/// 清洗标签文本：替换控制字符并截断，避免换行破坏单行日志结构。
fn sanitize_label(input: &str, max_chars: usize, fallback: &str) -> String {
    let mut output = String::new();
    for (index, ch) in input.chars().enumerate() {
        if index >= max_chars {
            output.push_str("…[截断]");
            break;
        }
        if ch.is_control() {
            output.push(' ');
        } else {
            output.push(ch);
        }
    }
    let trimmed = output.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 返回当前 Unix 毫秒时间戳；系统时钟异常时退回 0，避免诊断路径 panic。
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::StorageEnvironment;

    /// 验证可疑键名与显式脱敏字段不会写入原始值，控制字符不会拆成多行。
    #[test]
    fn diagnostics_redact_sensitive_fields_and_control_characters() {
        let mut workspace =
            crate::IsolatedWorkspace::create("p06-log-redact").expect("创建隔离目录");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造测试路径");
        let logger = DiagnosticLogger::open(&paths, LogConfig::default()).expect("打开日志器");
        let fields = vec![
            DiagnosticField::public("password", "super-secret-password"),
            DiagnosticField::redacted("authorization"),
            DiagnosticField::public("clipboard", "private clipboard body"),
            DiagnosticField::public("note", "line1\nline2\tend"),
            DiagnosticField::count("result_count", 4),
        ];
        logger
            .log(
                DiagnosticLevel::Warn,
                "settings\nmodule",
                "startup",
                &fields,
            )
            .expect("写入日志");
        let content = fs::read_to_string(logger.log_file()).expect("读取日志");
        assert!(!content.contains("super-secret-password"));
        assert!(!content.contains("private clipboard body"));
        assert!(!content.contains("line1"));
        assert!(content.contains("[REDACTED]"));
        assert!(content.contains("result_count"));
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 1, "控制字符必须被清洗，不能注入额外行");
        let parsed: serde_json::Value = serde_json::from_str(lines[0]).expect("合法 JSON 行");
        assert_eq!(parsed["level"], "warn");
        assert_eq!(parsed["component"], "settings module");
        let fields = parsed["fields"].as_array().expect("字段数组");
        assert_eq!(fields[0]["value"], "[REDACTED]");
        assert_eq!(fields[1]["value"], "[REDACTED]");
        assert_eq!(fields[2]["value"], "[REDACTED]");
        assert_eq!(fields[3]["value"], "[REDACTED]");
        assert_eq!(fields[4]["key"], "result_count");
        assert_eq!(fields[4]["value"], "4");

        workspace.cleanup().expect("清理隔离目录");
    }

    /// 回归审查绕过：长键名截断前、连字符/点号分隔与非 ASCII 键名都必须脱敏。
    #[test]
    fn diagnostics_redact_bypass_variants_and_arbitrary_field_names() {
        let mut workspace =
            crate::IsolatedWorkspace::create("p06-log-bypass").expect("创建隔离目录");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造测试路径");
        let logger = DiagnosticLogger::open(&paths, LogConfig::default()).expect("打开日志器");
        let long_key = format!("{}password", "a".repeat(80));
        let fields = vec![
            DiagnosticField::public("api-key", "sk-live-secret"),
            DiagnosticField::public("private-key", "-----BEGIN PRIVATE KEY-----"),
            DiagnosticField::public("private.key", "private-dot-secret"),
            DiagnosticField::public(&long_key, "super-secret"),
            DiagnosticField::public("密码", "中文敏感值"),
            DiagnosticField::public("arbitrary_field", "secret-arbitrary-name"),
            DiagnosticField::public("result_count", "not-a-number-secret"),
            DiagnosticField::public("api_key", "another-secret"),
        ];
        logger
            .log(DiagnosticLevel::Info, "storage", "ready", &fields)
            .expect("写入日志");
        let content = fs::read_to_string(logger.log_file()).expect("读取日志");
        for secret in [
            "sk-live-secret",
            "BEGIN PRIVATE KEY",
            "private-dot-secret",
            "super-secret",
            "中文敏感值",
            "secret-arbitrary-name",
            "not-a-number-secret",
            "another-secret",
        ] {
            assert!(!content.contains(secret), "日志泄露敏感值：{secret}");
        }
        let parsed: serde_json::Value = serde_json::from_str(content.trim()).expect("合法 JSON");
        let logged = parsed["fields"].as_array().expect("字段数组");
        assert_eq!(logged.len(), fields.len());
        for field in logged {
            assert_eq!(field["value"], "[REDACTED]");
        }
        assert!(!content.contains("api-key"));
        assert!(!content.contains("private-key"));
        assert!(!content.contains("arbitrary_field"));

        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证公开字段仅允许白名单键与布尔/整数标量，其余统一输出固定脱敏结构。
    #[test]
    fn diagnostics_allow_only_safe_structured_fields() {
        let mut workspace =
            crate::IsolatedWorkspace::create("p06-log-allowlist").expect("创建隔离目录");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造测试路径");
        let logger = DiagnosticLogger::open(&paths, LogConfig::default()).expect("打开日志器");
        let fields = vec![
            DiagnosticField::public("schema_version", "2"),
            DiagnosticField::public("healthy", "true"),
            DiagnosticField::public("retries", "false"),
            DiagnosticField::public("count", "123"),
            DiagnosticField::public("count", "123-secret"),
            DiagnosticField::public("unknown_metric", "42"),
            DiagnosticField::redacted("authorization"),
        ];
        logger
            .log(DiagnosticLevel::Info, "storage", "check", &fields)
            .expect("写入日志");
        let content = fs::read_to_string(logger.log_file()).expect("读取日志");
        let parsed: serde_json::Value = serde_json::from_str(content.trim()).expect("合法 JSON");
        let logged = parsed["fields"].as_array().expect("字段数组");
        assert_eq!(logged[0]["key"], "schema_version");
        assert_eq!(logged[0]["value"], "2");
        assert_eq!(logged[1]["key"], "healthy");
        assert_eq!(logged[1]["value"], "true");
        assert_eq!(logged[2]["key"], "retries");
        assert_eq!(logged[2]["value"], "false");
        assert_eq!(logged[3]["key"], "count");
        assert_eq!(logged[3]["value"], "123");
        assert_eq!(logged[4]["value"], "[REDACTED]");
        assert_eq!(logged[5]["key"], "redacted_field");
        assert_eq!(logged[5]["value"], "[REDACTED]");
        assert_eq!(logged[6]["key"], "redacted_field");
        assert_eq!(logged[6]["value"], "[REDACTED]");
        assert!(!content.contains("123-secret"));
        assert!(!content.contains("unknown_metric"));

        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证日志超过大小上限会轮转且只保留配置数量，旧文件中的敏感值同样不存在。
    #[test]
    fn diagnostics_rotate_with_bounded_file_count() {
        let mut workspace =
            crate::IsolatedWorkspace::create("p06-log-rotate").expect("创建隔离目录");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造测试路径");
        let logger = DiagnosticLogger::open(
            &paths,
            LogConfig {
                max_bytes: 220,
                max_files: 2,
            },
        )
        .expect("打开日志器");
        for index in 0..12 {
            logger
                .log(
                    DiagnosticLevel::Info,
                    "storage",
                    "rotation-check",
                    &[
                        DiagnosticField::public("password", "never-log-this"),
                        DiagnosticField::count("sequence", index),
                    ],
                )
                .expect("写入日志");
        }
        let entries: Vec<PathBuf> = fs::read_dir(paths.log_dir())
            .expect("读取日志目录")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect();
        assert!(entries.len() <= 3, "最多活动文件加两个轮转文件");
        assert!(paths.log_dir().join("runba.log").exists());
        assert!(paths.log_dir().join("runba.log.1").exists());
        assert!(!paths.log_dir().join("runba.log.3").exists());
        for path in entries {
            let content = fs::read_to_string(path).expect("读取日志文件");
            assert!(!content.contains("never-log-this"));
        }

        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证日志目录被文件占用时明确返回布局错误，而不是误写到用户或缓存目录。
    #[test]
    fn diagnostics_reject_log_directory_occupied_by_file() {
        let mut workspace =
            crate::IsolatedWorkspace::create("p06-log-dir-file").expect("创建隔离目录");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造测试路径");
        fs::create_dir_all(paths.log_dir().parent().expect("日志目录应有父目录"))
            .expect("创建父目录");
        fs::write(paths.log_dir(), b"occupied").expect("在日志目录位置写入文件");
        let error = DiagnosticLogger::open(&paths, LogConfig::default())
            .expect_err("日志路径被文件占用应失败");
        assert_eq!(error.kind(), StorageErrorKind::InvalidLayout);
        assert_eq!(error.recovery(), &RecoveryAction::ReviewStorageLayout);
        workspace.cleanup().expect("清理隔离目录");
    }

    /// 验证非法日志配置返回输入错误而不是静默关闭轮转或接受 0 文件。
    #[test]
    fn diagnostics_reject_invalid_rotation_config() {
        let mut workspace =
            crate::IsolatedWorkspace::create("p06-log-config").expect("创建隔离目录");
        let paths = StoragePaths::under_root(StorageEnvironment::Test, workspace.root())
            .expect("构造测试路径");
        let error = DiagnosticLogger::open(
            &paths,
            LogConfig {
                max_bytes: 0,
                max_files: 1,
            },
        )
        .expect_err("0 字节上限应被拒绝");
        assert_eq!(error.kind(), StorageErrorKind::InvalidInput);
        let error = DiagnosticLogger::open(
            &paths,
            LogConfig {
                max_bytes: 1024,
                max_files: 0,
            },
        )
        .expect_err("0 个轮转文件应被拒绝");
        assert_eq!(error.kind(), StorageErrorKind::InvalidInput);
        workspace.cleanup().expect("清理隔离目录");
    }
}
