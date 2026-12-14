// @author kongweiguang

use std::path::PathBuf;

use crate::error::IndexError;

/// 应用索引的输入配置。默认扫描当前平台的标准系统来源；测试、便携模式或
/// 显式只索引目录时关闭系统来源，只扫描用户给出的自定义目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexConfig {
    custom_directories: Vec<PathBuf>,
    include_system_sources: bool,
}

impl Default for IndexConfig {
    /// 默认包含系统应用来源且没有自定义目录，符合首次启动“扫描明确来源”的约定。
    fn default() -> Self {
        Self {
            custom_directories: Vec::new(),
            include_system_sources: true,
        }
    }
}

impl IndexConfig {
    /// 只扫描指定自定义目录，不触碰开始菜单、注册表、Store 或桌面等系统来源；
    /// 用于隔离测试、便携目录或用户明确选择的额外索引范围。
    pub fn only_directories<I, P>(directories: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        Self {
            custom_directories: directories.into_iter().map(Into::into).collect(),
            include_system_sources: false,
        }
    }

    /// 追加一个自定义目录并保留原有系统来源开关，便于链式构造配置。
    pub fn with_custom_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.custom_directories.push(directory.into());
        self
    }

    /// 切换是否包含当前平台的标准系统来源；关闭后只保留自定义目录。
    pub fn include_system_sources(mut self, include: bool) -> Self {
        self.include_system_sources = include;
        self
    }

    pub fn custom_directories(&self) -> &[PathBuf] {
        &self.custom_directories
    }

    pub fn includes_system_sources(&self) -> bool {
        self.include_system_sources
    }

    /// 校验自定义目录必须是非空绝对路径，去重并保持用户给定顺序；不存在的
    /// 目录留给扫描阶段跳过，避免可移动磁盘暂时离线时让整个索引打开失败。
    pub(crate) fn normalized_custom_directories(&self) -> Result<Vec<PathBuf>, IndexError> {
        let mut seen = Vec::new();
        let mut result = Vec::new();
        for directory in &self.custom_directories {
            if directory.as_os_str().is_empty() || !directory.is_absolute() {
                return Err(IndexError::invalid_input(
                    "validate-config",
                    "自定义索引目录必须是非空绝对路径",
                ));
            }
            let normalized = directory.to_path_buf();
            if seen
                .iter()
                .any(|existing: &PathBuf| existing == &normalized)
            {
                continue;
            }
            seen.push(normalized.clone());
            result.push(normalized);
        }
        Ok(result)
    }
}
