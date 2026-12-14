// @author kongweiguang

//! 受控外部命令执行：所有平台探测都走直接参数数组，不经过 shell 拼接。

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 运行系统工具并返回标准输出；缺失、超时或非零退出都折叠为可读错误。
///
/// 系统命令可能因会话未就绪或工具损坏而挂起，所以这里用独立读取线程避免管道
/// 阻塞，并在调用方给出的上界内轮询等待、超时后强制结束子进程。固定使用
/// `LC_ALL=C` 稳定解析输出，不改变用户环境，也不经过 shell 展开参数。
pub(crate) fn run_tool(program: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("LC_ALL", "C");
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动 {program}：{error}"))?;

    // 先取出管道交给读取线程，避免子进程输出填满管道后卡住退出。
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| format!("无法读取 {program} 标准输出"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| format!("无法读取 {program} 标准错误"))?;
    let stdout_reader = std::thread::spawn(move || read_pipe(stdout_pipe));
    let stderr_reader = std::thread::spawn(move || read_pipe(stderr_pipe));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(format!("{program} 在 {} ms 内未完成", timeout.as_millis()));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(format!("等待 {program} 失败：{error}"));
            }
        }
    };

    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    if status.success() {
        Ok(stdout)
    } else {
        let detail = stderr.trim();
        if detail.is_empty() {
            Err(format!("{program} 退出状态为 {status}"))
        } else {
            Err(format!("{program} 退出状态为 {status}：{detail}"))
        }
    }
}

/// 读取整段管道并丢弃过多内容的上限，防止异常工具输出无界占用内存。
fn read_pipe(mut pipe: impl Read) -> Vec<u8> {
    const MAX_CAPTURE: usize = 512 * 1024;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = MAX_CAPTURE.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(&buf[..n.min(remaining)]);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 缺失工具应是可读错误而不是 panic，便于上层降级到其他探测路径。
    #[test]
    fn reports_missing_tool() {
        let error = run_tool(
            "runba-definitely-missing-tool",
            &[],
            Duration::from_millis(100),
        )
        .expect_err("缺失工具应返回错误");
        assert!(error.contains("无法启动"), "{error}");
    }
}
