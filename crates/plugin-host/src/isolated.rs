// @author kongweiguang

//! 隔离根校验与跨进程排他锁。
//!
//! 宿主桥只允许操作位于系统临时目录内、严格低于临时目录根的独立目录；正式数据、
//! 项目目录、相对路径与符号链接根都在创建任何 P06/P11 目录之前被拒绝。打开引擎时
//! 在隔离根内持有排他文件锁，第二个宿主进程或同进程第二实例会立即失败而不是排队
//! 覆盖注册表；锁随进程/文件句柄释放，崩溃后不会留下永久阻塞。

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::error::{PluginHostError, sanitize_message};

/// 隔离根中的排他锁文件名；保持在 P06 `runba-test` 布局之外，不进入插件数据目录。
const LOCK_FILE_NAME: &str = ".runba-plugin-host.lock";

/// 跨进程排他锁句柄；文件句柄释放时自动解锁。
///
/// 不主动删除锁文件：删除持有中的锁文件会在 Unix 上制造新 inode 绕过窗口，而
/// 保留空锁文件本身不影响下一次打开，残留文件也能在进程异常退出后自动解锁。
#[derive(Debug)]
pub struct IsolationLock {
    _file: File,
    path: PathBuf,
}

impl IsolationLock {
    /// 在已校验的隔离根上以非阻塞方式取得排他锁；已有写入者时立即返回忙错误。
    pub fn acquire(root: &Path) -> Result<Self, PluginHostError> {
        let path = root.join(LOCK_FILE_NAME);
        if let Ok(metadata) = fs::symlink_metadata(&path)
            && (metadata.file_type().is_symlink() || !metadata.file_type().is_file())
        {
            return Err(PluginHostError::invalid_root(format!(
                "隔离根锁路径被非普通文件占用：{}",
                path.display()
            )));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| {
                PluginHostError::new(
                    "io",
                    format!(
                        "无法打开隔离根锁文件：{}",
                        sanitize_message(&error.to_string())
                    ),
                )
            })?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file, path }),
            Err(fs::TryLockError::WouldBlock) => Err(PluginHostError::root_busy(format!(
                "隔离根已有宿主进程在写入，拒绝并发打开：{}",
                root.display()
            ))),
            Err(fs::TryLockError::Error(error)) => Err(PluginHostError::new(
                "io",
                format!("无法锁定隔离根：{}", sanitize_message(&error.to_string())),
            )),
        }
    }

    /// 返回锁文件路径，供诊断与测试断言锁位于隔离根内。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// 已校验并持有排他锁的隔离根；引擎持有它直至退出清理完成。
#[derive(Debug)]
pub struct IsolatedRoot {
    root: PathBuf,
    lock: IsolationLock,
}

impl IsolatedRoot {
    /// 校验输入路径位于系统临时目录内并取得排他锁，拒绝任何非临时路径与并发写入。
    pub fn acquire(input: &Path) -> Result<Self, PluginHostError> {
        let root = validate_isolated_root(input)?;
        let lock = IsolationLock::acquire(&root)?;
        Ok(Self { root, lock })
    }

    /// 返回规范化后的隔离根真实路径。
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// 返回排他锁路径（仅诊断使用）。
    pub fn lock_path(&self) -> &Path {
        self.lock.path()
    }
}

/// 校验并创建隔离根，返回规范化后的真实目录路径。
///
/// 为什么先查最近已存在的祖先再创建：如果直接 `create_dir_all`，一个指向正式数据
/// 目录的符号链接/junction 或 `..` 逃逸可能在检查前就被创建。这里先拒绝 `..` 与
/// 相对路径，逐级确认最近祖先 canonicalize 后仍位于系统临时目录内，再创建缺失层级，
/// 最后对最终路径二次 canonicalize，防止创建期间被替换为越界链接。
pub fn validate_isolated_root(input: &Path) -> Result<PathBuf, PluginHostError> {
    if input.as_os_str().is_empty() {
        return Err(PluginHostError::invalid_root(
            "隔离根必须是非空的系统临时目录内绝对路径",
        ));
    }
    if !input.is_absolute() {
        return Err(PluginHostError::invalid_root(format!(
            "隔离根必须是绝对路径：{}",
            input.display()
        )));
    }
    for component in input.components() {
        if matches!(component, Component::ParentDir) {
            return Err(PluginHostError::invalid_root(format!(
                "隔离根不能包含上级目录跳转（..）：{}",
                input.display()
            )));
        }
    }
    let temp_dir = std::env::temp_dir();
    let temp_canonical = fs::canonicalize(&temp_dir).map_err(|error| {
        PluginHostError::new(
            "io",
            format!(
                "无法解析系统临时目录：{}",
                sanitize_message(&error.to_string())
            ),
        )
    })?;
    if let Ok(metadata) = fs::symlink_metadata(input) {
        if metadata.file_type().is_symlink() {
            return Err(PluginHostError::invalid_root(format!(
                "隔离根不能是符号链接：{}",
                input.display()
            )));
        }
        if !metadata.is_dir() {
            return Err(PluginHostError::invalid_root(format!(
                "隔离根路径不是目录：{}",
                input.display()
            )));
        }
    }

    // 从目标路径向上寻找最近存在项；缺失名称按原顺序保存，稍后拼回规范祖先路径。
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = input.to_path_buf();
    let existing = loop {
        match fs::symlink_metadata(&cursor) {
            Ok(metadata) => {
                if !metadata.is_dir() && !metadata.file_type().is_symlink() {
                    return Err(PluginHostError::invalid_root(format!(
                        "隔离根路径的父级不是目录：{}",
                        cursor.display()
                    )));
                }
                break cursor.clone();
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(name) = cursor.file_name().map(|name| name.to_os_string()) else {
                    return Err(PluginHostError::invalid_root(format!(
                        "隔离根路径没有可用的目录层级：{}",
                        input.display()
                    )));
                };
                missing.push(name);
                let Some(parent) = cursor.parent() else {
                    return Err(PluginHostError::invalid_root(format!(
                        "隔离根路径无法定位已存在的父目录：{}",
                        input.display()
                    )));
                };
                if parent == cursor {
                    return Err(PluginHostError::invalid_root(format!(
                        "隔离根路径没有可用的父目录：{}",
                        input.display()
                    )));
                }
                cursor = parent.to_path_buf();
            }
            Err(error) => {
                return Err(PluginHostError::invalid_root(format!(
                    "无法读取隔离根路径信息：{}",
                    sanitize_message(&error.to_string())
                )));
            }
        }
    };
    let existing_canonical = fs::canonicalize(&existing).map_err(|error| {
        PluginHostError::invalid_root(format!(
            "无法解析隔离根父目录：{}",
            sanitize_message(&error.to_string())
        ))
    })?;
    if !existing_canonical.starts_with(&temp_canonical) {
        return Err(PluginHostError::invalid_root(format!(
            "隔离根必须位于系统临时目录内：{}",
            input.display()
        )));
    }
    let mut candidate = existing_canonical;
    for name in missing.iter().rev() {
        candidate.push(name);
    }
    if candidate == temp_canonical || !candidate.starts_with(&temp_canonical) {
        return Err(PluginHostError::invalid_root(format!(
            "隔离根必须严格位于系统临时目录内的子目录：{}",
            input.display()
        )));
    }
    fs::create_dir_all(&candidate).map_err(|error| {
        PluginHostError::invalid_root(format!(
            "无法创建隔离根目录：{}",
            sanitize_message(&error.to_string())
        ))
    })?;
    let metadata = fs::symlink_metadata(&candidate).map_err(|error| {
        PluginHostError::invalid_root(format!(
            "无法检查隔离根目录：{}",
            sanitize_message(&error.to_string())
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(PluginHostError::invalid_root(format!(
            "隔离根创建后不是普通目录：{}",
            candidate.display()
        )));
    }
    let final_canonical = fs::canonicalize(&candidate).map_err(|error| {
        PluginHostError::invalid_root(format!(
            "无法规范化隔离根目录：{}",
            sanitize_message(&error.to_string())
        ))
    })?;
    if final_canonical == temp_canonical || !final_canonical.starts_with(&temp_canonical) {
        return Err(PluginHostError::invalid_root(format!(
            "隔离根真实路径不在系统临时目录内：{}",
            final_canonical.display()
        )));
    }
    // 返回调用方传入的普通绝对路径，而不是 Windows canonicalize 的 `\\?\` 前缀：
    // CLI 与桌面会把回执路径与原隔离根做词法嵌套校验，保留普通盘符路径可避免
    // 两种路径形态互不识别；真实位置已由上面的 canonicalize 二次确认并拒绝 `..`。
    if input == temp_dir {
        return Err(PluginHostError::invalid_root(format!(
            "隔离根必须严格位于系统临时目录内的子目录：{}",
            input.display()
        )));
    }
    Ok(input.to_path_buf())
}
