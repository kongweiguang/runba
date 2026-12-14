// @author kongweiguang

//! 按 profile 隔离的 Unix 域套接字 IPC：单连接一行请求、一行响应。

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) const MAX_REQUEST_BYTES: usize = 64;
const MAX_RESPONSE_BYTES: usize = 256;
const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);

/// 套接字文件守卫：正常退出显式清理，异常返回时 Drop 兜底删除，避免留下假在线端点。
pub(crate) struct SocketGuard {
    path: PathBuf,
    uid: u32,
    armed: bool,
}

impl SocketGuard {
    /// 绑定成功后接管套接字文件删除责任；只删除属于当前用户且确为套接字的路径。
    fn new(path: PathBuf, uid: u32) -> Self {
        Self {
            path,
            uid,
            armed: true,
        }
    }

    /// 会话正常结束时显式删除套接字并返回错误；失败时仍由 Drop 再尝试一次。
    pub(crate) fn remove(&mut self) -> Result<(), String> {
        if !self.armed {
            return Ok(());
        }
        self.armed = false;
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == self.uid => {
                fs::remove_file(&self.path)
                    .map_err(|error| format!("无法删除会话套接字 {}：{error}", self.path.display()))
            }
            Ok(_) => Err(format!(
                "会话套接字路径 {} 已被其他文件替换，拒绝删除",
                self.path.display()
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "无法检查会话套接字 {}：{error}",
                self.path.display()
            )),
        }
    }
}

impl Drop for SocketGuard {
    /// 异常路径兜底清理本进程创建的套接字，忽略删除失败以免在 Drop 中 panic。
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(metadata) = fs::symlink_metadata(&self.path)
            && metadata.file_type().is_socket()
            && metadata.uid() == self.uid
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 在持有单实例锁后绑定监听套接字，并清理上一次崩溃遗留的旧套接字。
///
/// 锁已保证同 profile 没有其他活动实例，因此此处删除旧套接字不存在竞态；
/// 若路径被非套接字文件占用则拒绝覆盖，避免误删用户文件。
pub(crate) fn bind_listener(path: &Path, uid: u32) -> Result<(UnixListener, SocketGuard), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_socket() || metadata.uid() != uid {
                return Err(format!(
                    "会话套接字路径 {} 被非本用户套接字或其他文件占用",
                    path.display()
                ));
            }
            fs::remove_file(path)
                .map_err(|error| format!("无法清理旧会话套接字 {}：{error}", path.display()))?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("无法检查会话套接字 {}：{error}", path.display()));
        }
    }

    let guard = SocketGuard::new(path.to_path_buf(), uid);
    let listener = UnixListener::bind(path)
        .map_err(|error| format!("无法绑定会话套接字 {}：{error}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("无法设置会话套接字权限 {}：{error}", path.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("无法设置会话套接字非阻塞模式：{error}"))?;
    Ok((listener, guard))
}

/// 从客户端连接读取一行受限请求；超长、非 UTF-8 或提前关闭均返回明确错误。
pub(crate) fn read_request(stream: &mut UnixStream, max_bytes: usize) -> Result<String, String> {
    let mut out = Vec::new();
    let mut buffer = [0u8; 64];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                for byte in &buffer[..read] {
                    if *byte == b'\n' {
                        return decode_request(out, max_bytes);
                    }
                    out.push(*byte);
                    if out.len() > max_bytes {
                        return Err(format!("请求超过 {max_bytes} 字节上限"));
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("读取请求失败：{error}")),
        }
    }
    if out.is_empty() {
        Err("连接在发送请求前关闭".to_owned())
    } else {
        decode_request(out, max_bytes)
    }
}

/// 把原始字节解码为请求文本并去掉 CR；拒绝空行和控制字符以外的意外内容。
fn decode_request(mut bytes: Vec<u8>, max_bytes: usize) -> Result<String, String> {
    if bytes.len() > max_bytes {
        return Err(format!("请求超过 {max_bytes} 字节上限"));
    }
    while bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    let line = String::from_utf8(bytes).map_err(|_| "请求不是有效 UTF-8".to_owned())?;
    let line = line.trim().to_owned();
    if line.is_empty() {
        return Err("请求为空".to_owned());
    }
    if line.chars().any(|character| character.is_control()) {
        return Err("请求包含控制字符".to_owned());
    }
    Ok(line)
}

/// 写入一行响应并立即 flush；响应文本中的换行会被替换为空格以保持单行协议。
pub(crate) fn write_line(stream: &mut UnixStream, line: &str) -> io::Result<()> {
    let sanitized: String = line
        .trim_end_matches(['\r', '\n'])
        .chars()
        .map(|character| {
            if character == '\n' || character == '\r' {
                ' '
            } else {
                character
            }
        })
        .collect();
    let payload = format!("{sanitized}\n").into_bytes();
    stream.write_all(&payload)?;
    stream.flush()
}

/// 构造统一错误响应行，调用方直接写入连接。
pub(crate) fn error_line(message: &str) -> String {
    format!("err {}\n", message.replace(['\r', '\n'], " "))
}

/// 客户端向活动实例发送一条请求并读取一行响应。
///
/// 连接前复核套接字类型、所有者和权限，避免把同目录中被替换的文件当作会话；
/// 超时覆盖整个请求/响应交换，防止界面线程被挂起的实例无限拖住。
pub(crate) fn send_request(
    path: &Path,
    uid: u32,
    request: &str,
    profile_label: &str,
) -> Result<String, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_socket()
                || metadata.uid() != uid
                || metadata.mode() & 0o077 != 0
            {
                return Err(format!(
                    "会话套接字 {} 类型、所有者或权限异常",
                    path.display()
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(format!(
                "没有运行中的 Runba 会话（profile={profile_label}）；请先执行 runba start"
            ));
        }
        Err(error) => {
            return Err(format!("无法检查会话套接字 {}：{error}", path.display()));
        }
    }

    let mut stream = UnixStream::connect(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            format!("没有运行中的 Runba 会话（profile={profile_label}）；请先执行 runba start")
        }
        _ => format!("连接 Runba 会话失败：{error}"),
    })?;
    stream
        .set_read_timeout(Some(CLIENT_TIMEOUT))
        .map_err(|error| format!("无法设置会话读取超时：{error}"))?;
    stream
        .set_write_timeout(Some(CLIENT_TIMEOUT))
        .map_err(|error| format!("无法设置会话写入超时：{error}"))?;
    stream
        .write_all(format!("{request}\n").as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|error| format!("发送会话请求失败：{error}"))?;

    let mut out = Vec::new();
    let mut buffer = [0u8; 64];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                for byte in &buffer[..read] {
                    if *byte == b'\n' {
                        return decode_response(out);
                    }
                    out.push(*byte);
                    if out.len() > MAX_RESPONSE_BYTES {
                        return Err("会话响应过长".to_owned());
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("读取会话响应失败：{error}")),
        }
    }
    if out.is_empty() {
        Err("会话在返回响应前关闭".to_owned())
    } else {
        decode_response(out)
    }
}

/// 解码并校验会话响应为单行文本。
fn decode_response(bytes: Vec<u8>) -> Result<String, String> {
    let text = String::from_utf8(bytes).map_err(|_| "会话响应不是有效 UTF-8".to_owned())?;
    let text = text.trim().to_owned();
    if text.is_empty() {
        Err("会话返回空响应".to_owned())
    } else {
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 套接字协议应拒绝空行、控制字符与超长请求，避免主循环被异常连接拖垮。
    #[test]
    fn request_validation_rejects_bad_input() {
        assert_eq!(
            decode_request(b"toggle\r".to_vec(), 64).expect("有效"),
            "toggle"
        );
        assert!(decode_request(Vec::new(), 64).is_err());
        assert!(decode_request(b"toggle\0".to_vec(), 64).is_err());
        assert!(decode_request(vec![b'a'; 65], 64).is_err());
    }

    /// 错误响应必须保持单行，避免客户端按行解析时被嵌入换行拆断。
    #[test]
    fn error_line_is_single_line() {
        assert_eq!(error_line("bad\nthing\r"), "err bad thing \n");
    }
}
