// @author kongweiguang

//! `.runba` 打开请求的共享路径校验与 IPC 编码。
//!
//! CLI、Windows/Unix IPC 和桌面运行时共用同一套约束，避免只在校验客户端后
//! 把相对路径、错误后缀、失效文件或过长内容转交到已有实例；路径以 UTF-8
//! 十六进制编码进入单行文本协议，支持空格和中文且不依赖 Shell 引用规则。

use std::fs;
use std::path::{Component, Path, PathBuf};

/// 单个 `.runba` 路径的 UTF-8 字节上限；与共享请求行上限配套，拒绝超长滥用。
pub const MAX_OPEN_FILE_PATH_BYTES: usize = 4096;
/// 单行 IPC 请求上限；需容纳 4096 字节路径的十六进制编码（约 8 KiB）及协议前缀。
pub const MAX_SESSION_REQUEST_BYTES: usize = 16 * 1024;
/// 同一实例待处理的打开插件包请求上限，避免连续转发占满内存。
pub const MAX_PENDING_OPEN_FILES: usize = 16;

/// 判断元数据是否带 Windows 重解析点属性（符号链接、目录联接等）。
#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// 非 Windows 平台没有重解析点属性，由符号链接检查承担等价职责。
#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

/// 只做不访问文件系统的词法校验：绝对路径、长度、控制字符、目录穿越和 `.runba` 后缀。
///
/// parse 阶段先调用它，能在创建平台会话或隔离目录前把用法错误拒绝掉；接收端还会
/// 调用 [`validate_open_file_path`] 复核文件仍然存在且仍是普通文件。
pub fn validate_open_file_path_text(path: &Path) -> Result<PathBuf, String> {
    let text = path
        .to_str()
        .ok_or_else(|| "插件包路径必须是有效 UTF-8 文本".to_owned())?;
    if text.is_empty() {
        return Err("插件包路径不能为空".to_owned());
    }
    if text.len() > MAX_OPEN_FILE_PATH_BYTES {
        return Err(format!(
            "插件包路径过长（上限 {MAX_OPEN_FILE_PATH_BYTES} 字节）"
        ));
    }
    if text.chars().any(char::is_control) {
        return Err("插件包路径不能包含控制字符或换行".to_owned());
    }
    let parsed = Path::new(text);
    if !parsed.is_absolute() {
        return Err("插件包路径必须是绝对路径".to_owned());
    }
    if parsed
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("插件包路径不能包含 .. 目录穿越".to_owned());
    }
    let file_name = parsed
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "插件包路径缺少有效文件名".to_owned())?;
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return Err("插件包路径缺少有效文件名".to_owned());
    }
    let extension = parsed.extension().and_then(|extension| extension.to_str());
    if !extension.is_some_and(|extension| extension.eq_ignore_ascii_case("runba")) {
        return Err("只支持打开 .runba 插件包文件".to_owned());
    }
    Ok(parsed.to_path_buf())
}

/// 校验并解析实际待打开的单个 `.runba` 文件：除词法约束外拒绝失效文件、目录与链接。
///
/// 这里拒绝符号链接/重解析点，避免文件关联或已有实例转发被用来把路径指向别名目标；
/// 调用方仍应保留文件摘要校验和现有安装预检，不能把本函数当作包内容验证。
pub fn validate_open_file_path(path: &Path) -> Result<PathBuf, String> {
    let parsed = validate_open_file_path_text(path)?;
    let metadata = fs::symlink_metadata(&parsed).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "插件包文件不存在或已失效".to_owned(),
        _ => format!("无法读取插件包元数据：{error}"),
    })?;
    if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err("插件包路径不能是符号链接或重解析点".to_owned());
    }
    if !metadata.file_type().is_file() {
        return Err("插件包路径必须是普通文件".to_owned());
    }
    Ok(parsed)
}

/// 把已通过词法校验的路径编码为十六进制文本，避免空格、中文或分隔符破坏单行协议。
pub(crate) fn encode_open_file_path(path: &Path) -> Result<String, String> {
    let parsed = validate_open_file_path_text(path)?;
    let text = parsed
        .to_str()
        .ok_or_else(|| "插件包路径必须是有效 UTF-8 文本".to_owned())?;
    let mut encoded = String::with_capacity(text.len() * 2);
    for byte in text.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(&mut encoded, "{byte:02x}");
    }
    Ok(encoded)
}

/// 解码 `open-file` 请求中的十六进制路径并重新执行词法校验，拒绝畸形、截断和超长输入。
pub(crate) fn decode_open_file_path(encoded: &str) -> Result<PathBuf, String> {
    if encoded.is_empty() {
        return Err("open-file 缺少插件包路径".to_owned());
    }
    if encoded.len() > MAX_OPEN_FILE_PATH_BYTES * 2 {
        return Err(format!(
            "插件包路径过长（上限 {MAX_OPEN_FILE_PATH_BYTES} 字节）"
        ));
    }
    if !encoded.len().is_multiple_of(2) || !encoded.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("open-file 路径编码无效".to_owned());
    }
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    let raw = encoded.as_bytes();
    for pair in raw.as_chunks::<2>().0 {
        let high = hex_value(pair[0]).ok_or_else(|| "open-file 路径编码无效".to_owned())?;
        let low = hex_value(pair[1]).ok_or_else(|| "open-file 路径编码无效".to_owned())?;
        bytes.push((high << 4) | low);
    }
    let text = String::from_utf8(bytes).map_err(|_| "open-file 路径不是有效 UTF-8".to_owned())?;
    validate_open_file_path_text(Path::new(&text))
}

/// 单个十六进制字符转数值；仅接受 ASCII 十六进制，避免宽松解析掩盖损坏请求。
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试临时目录包装；只使用系统临时目录并在结束时尽力清理。
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        /// 创建唯一临时目录，避免与并行测试碰撞。
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "runba-open-file-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("系统时间有效")
                    .as_nanos()
            ));
            fs::create_dir_all(&path).expect("创建测试临时目录");
            Self { path }
        }

        /// 返回临时目录路径。
        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        /// 清理临时目录，失败不掩盖断言结果。
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// 绝对路径中的空格和中文必须保持原样；错误后缀、相对路径、穿越和控制字符都要拒绝。
    #[test]
    fn path_validation_accepts_unicode_spaces_and_rejects_abuse() {
        let dir = TempDir::new("lexical");
        let valid = dir.path().join("插件 包 白名单.runba");
        fs::write(&valid, b"zip").expect("写入测试包");
        assert_eq!(
            validate_open_file_path(&valid).expect("有效路径"),
            valid.clone()
        );
        let upper = dir.path().join("UPPER.RUNBA");
        fs::write(&upper, b"zip").expect("写入大写后缀包");
        assert!(validate_open_file_path(&upper).is_ok());

        let wrong = dir.path().join("插件.zip");
        fs::write(&wrong, b"zip").expect("写入错误后缀");
        assert!(
            validate_open_file_path(&wrong)
                .unwrap_err()
                .contains(".runba")
        );
        let missing = dir.path().join("不存在.runba");
        assert!(
            validate_open_file_path(&missing)
                .unwrap_err()
                .contains("失效")
        );
        let directory = dir.path().join("目录.runba");
        fs::create_dir(&directory).expect("创建目录");
        assert!(
            validate_open_file_path(&directory)
                .unwrap_err()
                .contains("普通文件")
        );

        let relative = Path::new("relative.runba");
        assert!(
            validate_open_file_path_text(relative)
                .unwrap_err()
                .contains("绝对路径")
        );
        let traversal = dir.path().join("..").join("escape.runba");
        assert!(
            validate_open_file_path_text(&traversal)
                .unwrap_err()
                .contains("..")
        );
        let control = format!("{}.runba", dir.path().display());
        let bad = PathBuf::from(format!("{control}\n"));
        assert!(
            validate_open_file_path_text(&bad)
                .unwrap_err()
                .contains("控制字符")
        );
        let too_long = dir
            .path()
            .join(format!("{}.runba", "a".repeat(MAX_OPEN_FILE_PATH_BYTES)));
        assert!(
            validate_open_file_path_text(&too_long)
                .unwrap_err()
                .contains("过长")
        );
    }

    /// IPC 十六进制编码必须支持空格中文并拒绝截断、非十六进制和过长内容。
    #[test]
    fn ipc_path_codec_roundtrips_and_rejects_malformed() {
        let dir = TempDir::new("codec");
        let path = dir.path().join("中文 空格 包.runba");
        fs::write(&path, b"zip").expect("写入测试包");
        let encoded = encode_open_file_path(&path).expect("编码路径");
        assert!(encoded.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(decode_open_file_path(&encoded).expect("解码路径"), path);
        assert!(decode_open_file_path("").is_err());
        assert!(decode_open_file_path("abc").is_err());
        assert!(decode_open_file_path("zz").is_err());
        assert!(decode_open_file_path(&"61".repeat(MAX_OPEN_FILE_PATH_BYTES + 1)).is_err());
    }
}
