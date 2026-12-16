// @author kongweiguang

//! P14 宿主桥测试共用：隔离临时目录、真实 `.runba` ZIP 夹具、子进程协议读写与 worker 定位。

#![allow(dead_code)]

use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use runba_plugin_host::{BridgeResponse, new_uuid};
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 隔离测试临时根目录；只在系统临时目录下创建，Drop 时递归清理。
pub struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    /// 创建唯一临时根目录，避免并发测试或残留数据互相影响。
    pub fn new(label: &str) -> Self {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "runba-p14h-{label}-{}-{seq}-{}",
            std::process::id(),
            new_uuid()
        ));
        fs::create_dir_all(&path).expect("创建隔离临时目录");
        Self { path }
    }

    /// 返回临时根目录绝对路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 返回根目录下指定子路径（不自动创建）。
    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempRoot {
    /// 测试结束删除临时目录；清理失败不覆盖断言结果。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 构造最小合法 script 清单 JSON。
pub fn script_manifest(id: &str, version: &str, permissions: &[&str]) -> Value {
    json!({
        "schemaVersion": 1,
        "id": id,
        "name": "P14 Host Script",
        "version": version,
        "description": "P14 host script fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "script",
        "entry": "dist/main.js",
        "commands": [{
            "id": "run",
            "title": "运行",
            "accepts": ["text"],
            "mode": "instant"
        }],
        "permissions": permissions
    })
}

/// 构造最小合法 action 清单 JSON（权限必须为空）。
pub fn action_manifest(id: &str, version: &str) -> Value {
    json!({
        "schemaVersion": 1,
        "id": id,
        "name": "P14 Host Action",
        "version": version,
        "description": "P14 host action fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "action",
        "commands": [{
            "id": "copy",
            "title": "复制",
            "accepts": ["empty", "text"],
            "mode": "action",
            "actions": [{ "kind": "copy-text", "text": "hello from action" }]
        }],
        "permissions": []
    })
}

/// 构造最小合法 nsh 清单 JSON；`with_instant` 为真时同时声明 view 与即时入口。
pub fn nsh_manifest(id: &str, version: &str, permissions: &[&str], with_instant: bool) -> Value {
    let mut commands = vec![json!({
        "id": "panel",
        "title": "面板",
        "accepts": ["empty", "text"],
        "mode": "view",
        "permissions": permissions
    })];
    if with_instant {
        commands.push(json!({
            "id": "quick",
            "title": "即时",
            "accepts": ["text"],
            "mode": "instant",
            "permissions": permissions
        }));
    }
    let mut value = json!({
        "schemaVersion": 1,
        "id": id,
        "name": "P14 Host NSH",
        "version": version,
        "description": "P14 host nsh fixture",
        "author": "Runba Test",
        "license": "MIT",
        "apiVersion": 1,
        "minHostVersion": "0.1.0",
        "platforms": ["windows", "macos", "linux"],
        "runtime": "nsh",
        "entry": "dist/main.js",
        "commands": commands,
        "permissions": permissions
    });
    if with_instant {
        value["instantEntry"] = json!("dist/instant.js");
    }
    value
}

/// 把清单与入口文件写成真实 Deflate `.runba` ZIP 字节。
pub fn build_package(manifest: &Value, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let manifest_bytes = serde_json::to_vec(manifest).expect("编码清单");
    writer.start_file("plugin.json", options).expect("写入清单");
    writer.write_all(&manifest_bytes).expect("写入清单内容");
    for (name, bytes) in files {
        writer.start_file(*name, options).expect("写入包内条目");
        writer.write_all(bytes).expect("写入条目内容");
    }
    writer.finish().expect("完成 ZIP").into_inner()
}

/// 构造 script 包；入口源码由调用方提供以便测试健康失败与真实执行。
pub fn script_package(id: &str, version: &str, source: &str) -> Vec<u8> {
    build_package(
        &script_manifest(id, version, &[]),
        &[
            ("dist/main.js", source.as_bytes()),
            ("README.md", b"# P14 script fixture\n"),
        ],
    )
}

/// 构造 action 包（无入口代码、无权限）。
pub fn action_package(id: &str, version: &str) -> Vec<u8> {
    build_package(
        &action_manifest(id, version),
        &[("README.md", b"# P14 action fixture\n")],
    )
}

/// 构造 nsh 包；简单 JS 仅用于 P13 静态/路由与健康检查，不依赖真实 nsh CLI。
pub fn nsh_package(id: &str, version: &str, permissions: &[&str], with_instant: bool) -> Vec<u8> {
    let view_source = b"globalThis.runbaMain = async function () { return { kind: \"none\" }; };\n";
    let instant_source =
        b"globalThis.runbaMain = async function (request) { return { kind: \"text\", text: \"instant:\" + request.context.text }; };\n";
    let mut files: Vec<(&str, &[u8])> = vec![
        ("dist/main.js", view_source.as_slice()),
        ("README.md", b"# P14 nsh fixture\n"),
    ];
    if with_instant {
        files.push(("dist/instant.js", instant_source.as_slice()));
    }
    build_package(
        &nsh_manifest(id, version, permissions, with_instant),
        &files,
    )
}

/// 把包字节写入临时根目录并返回绝对路径，供宿主桥预检读取。
pub fn write_package(root: &TempRoot, name: &str, bytes: &[u8]) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, bytes).expect("写入测试包");
    path
}

/// 定位真实 `runba-script-worker` 可执行文件；找不到返回 None 让脚本用例明确跳过。
pub fn find_script_worker() -> Option<PathBuf> {
    let exe_name = format!("runba-script-worker{}", std::env::consts::EXE_SUFFIX);
    if let Some(configured) = std::env::var_os("RUNBA_SCRIPT_WORKER") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR") {
        for profile in ["debug", "release"] {
            let candidate = PathBuf::from(&target_dir).join(profile).join(&exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(current) = std::env::current_exe() {
        let mut directory = current.parent();
        for _ in 0..3 {
            let Some(dir) = directory else {
                break;
            };
            let candidate = dir.join(&exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
            directory = dir.parent();
        }
    }
    None
}

/// 若 worker 缺失则打印明确跳过原因，避免干净环境单测误报但也不声称已验证脚本执行。
pub fn worker_available(test_name: &str) -> bool {
    if find_script_worker().is_some() {
        true
    } else {
        eprintln!("跳过 {test_name}：未找到 runba-script-worker（请先构建 P12 工作进程）");
        false
    }
}

/// 持有运行中的宿主桥子进程，按行读写 NDJSON 并在 Drop 中结束进程。
pub struct BridgeChild {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: BufReader<ChildStdout>,
}

impl BridgeChild {
    /// 启动 `runba-plugin-host plugin-bridge --isolated-root <root>` 子进程。
    pub fn spawn(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_runba-plugin-host"))
            .arg("plugin-bridge")
            .arg("--isolated-root")
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("启动宿主桥子进程");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("取得宿主桥 stdout");
        Self {
            child,
            stdin,
            reader: BufReader::new(stdout),
        }
    }

    /// 写入一行原始文本请求并 flush，供协议错误与正常请求测试复用。
    pub fn send_raw(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin 仍可写");
        stdin.write_all(line.as_bytes()).expect("写入请求");
        stdin.write_all(b"\n").expect("写入换行");
        stdin.flush().expect("刷新请求");
    }

    /// 发送结构化 JSON 请求并读取一条 JSON 响应行。
    pub fn request(&mut self, value: &Value) -> BridgeResponse {
        self.send_raw(&serde_json::to_string(value).expect("编码请求"));
        self.read_response()
    }

    /// 读取并解析一行响应；过滤空行以便关闭阶段测试稳定读取。
    pub fn read_response(&mut self) -> BridgeResponse {
        let mut line = String::new();
        loop {
            line.clear();
            let read = self.reader.read_line(&mut line).expect("读取响应");
            assert!(read > 0, "宿主桥在响应前提前关闭 stdout");
            if !line.trim().is_empty() {
                return serde_json::from_str(&line).expect("解析宿主桥响应 JSON");
            }
        }
    }

    /// 关闭 stdin 并等待退出，返回状态码与 stderr 文本。
    pub fn finish(&mut self) -> (i32, String) {
        drop(self.stdin.take());
        let mut stderr = String::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let status = self.child.wait().expect("等待宿主桥退出");
        (status.code().unwrap_or(-1), stderr)
    }

    /// 仅关闭 stdin 后等待并返回完成状态，用于 EOF 正常退出断言。
    pub fn close_and_wait(&mut self) -> std::process::ExitStatus {
        drop(self.stdin.take());
        self.child.wait().expect("等待宿主桥退出")
    }
}

impl Drop for BridgeChild {
    /// 测试失败时兜底终止仍存活的子进程，避免遗留进程占用隔离根锁。
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 运行二进制一次并等待退出，用于非法参数/根路径拒绝断言。
pub fn run_bridge_expect_failure(args: &[&OsStr]) -> (i32, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_runba-plugin-host"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("运行宿主桥子进程");
    assert!(output.stdout.is_empty(), "启动失败时 stdout 不应输出协议行");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}
