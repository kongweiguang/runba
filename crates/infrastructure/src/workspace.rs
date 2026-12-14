// @author kongweiguang

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use runba_application::HostError;

static NEXT_WORKSPACE_ID: AtomicU64 = AtomicU64::new(1);

/// P04 冒烟专用的一次性隔离工作目录，创建在系统临时目录下。
///
/// 正式配置、数据、缓存和迁移目录由 P06 冻结；这里刻意不读取任何环境变量
/// 指向的用户目录，也不把该路径当正式存储契约，避免提前固化错误路径约定。
pub struct IsolatedWorkspace {
    root: PathBuf,
    cleaned: bool,
}

impl IsolatedWorkspace {
    /// 在系统临时目录下创建唯一子目录。
    ///
    /// 目录名保留过滤后的 label 便于排查，同时带进程号、时间戳和原子计数；
    /// 使用 `create_dir` 而非 `create_dir_all` 保证不会意外复用已有目录。
    pub fn create(label: &str) -> Result<Self, HostError> {
        let filtered: String = label
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
            .take(24)
            .collect();
        let label = if filtered.is_empty() {
            "workspace".to_owned()
        } else {
            filtered
        };
        let base = std::env::temp_dir();
        for _ in 0..16 {
            let unique = NEXT_WORKSPACE_ID.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let root = base.join(format!(
                "runba-{label}-{}-{nanos}-{unique}",
                std::process::id()
            ));
            match fs::create_dir(&root) {
                Ok(()) => {
                    return Ok(Self {
                        root,
                        cleaned: false,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(HostError::port(
                        "workspace",
                        format!("创建隔离工作目录失败：{error}"),
                    ));
                }
            }
        }
        Err(HostError::port(
            "workspace",
            "多次尝试后仍无法创建唯一的隔离工作目录",
        ))
    }

    /// 返回隔离根目录；调用方只能用于探针或存在性检查，不得当作用户数据目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 返回目录当前是否存在，用于退出后确认清理真的发生而不是只记录日志。
    pub fn exists(&self) -> bool {
        self.root.exists()
    }

    /// 写入并读回探针文件，验证隔离目录是真实可用而不是只创建了路径。
    ///
    /// 任何写入、读取或内容不一致都返回端口错误，避免 smoke 用硬编码成功绕过 I/O。
    pub fn verify_roundtrip(&self, marker: &[u8]) -> Result<PathBuf, HostError> {
        if self.cleaned {
            return Err(HostError::port("workspace", "隔离工作目录已经清理"));
        }
        let probe = self.root.join("smoke-probe.bin");
        fs::write(&probe, marker)
            .map_err(|error| HostError::port("workspace", format!("写入隔离探针失败：{error}")))?;
        let loaded = fs::read(&probe)
            .map_err(|error| HostError::port("workspace", format!("读取隔离探针失败：{error}")))?;
        if loaded != marker {
            return Err(HostError::port("workspace", "隔离探针读回内容与写入不一致"));
        }
        Ok(probe)
    }

    /// 幂等删除隔离目录。
    ///
    /// 首次清理返回 true，重复清理返回 false；删除后再次检查目录不存在，
    /// 防止 Windows 文件占用时报告成功却留下临时目录。
    pub fn cleanup(&mut self) -> Result<bool, HostError> {
        if self.cleaned {
            return Ok(false);
        }
        if self.root.exists() {
            fs::remove_dir_all(&self.root).map_err(|error| {
                HostError::port("workspace", format!("清理隔离工作目录失败：{error}"))
            })?;
        }
        if self.root.exists() {
            return Err(HostError::port("workspace", "清理后隔离工作目录仍然存在"));
        }
        self.cleaned = true;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证探针文件真实往返，清理后目录消失且重复清理幂等返回 false。
    #[test]
    fn workspace_roundtrip_and_cleanup_are_idempotent() {
        let mut workspace = IsolatedWorkspace::create("unit/test").expect("创建隔离目录");
        assert!(workspace.root().starts_with(std::env::temp_dir()));
        let probe = workspace
            .verify_roundtrip(b"runba-workspace-probe")
            .expect("探针读写成功");
        assert_eq!(fs::read(probe).expect("探针存在"), b"runba-workspace-probe");

        assert!(workspace.cleanup().expect("首次清理成功"));
        assert!(!workspace.exists());
        assert!(!workspace.cleanup().expect("重复清理成功"));
        assert!(workspace.verify_roundtrip(b"after-clean").is_err());
    }

    /// 验证两个隔离目录不会复用同一路径，避免并行测试互相删除。
    #[test]
    fn workspaces_use_distinct_directories() {
        let mut first = IsolatedWorkspace::create("unique").expect("创建第一个目录");
        let mut second = IsolatedWorkspace::create("unique").expect("创建第二个目录");
        assert_ne!(first.root(), second.root());
        first.cleanup().expect("清理第一个目录");
        second.cleanup().expect("清理第二个目录");
    }
}
