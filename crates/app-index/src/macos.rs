// @author kongweiguang

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::discovery::{RootScan, RootScanItem, SourceRoot};
use crate::model::{Candidate, IconSource, LaunchTarget};

const MAX_PLIST_BYTES: u64 = 256 * 1024;
const MAX_BUNDLE_DEPTH: usize = 4;

/// 解析 macOS `Info.plist` 的 XML 键值字符串子集；二进制 plist 不引入额外
/// 解析依赖，返回空表后由目录名与 `Contents/MacOS` 单可执行文件规则回退。
pub(crate) fn parse_plist_strings(bytes: &[u8]) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    if bytes.starts_with(b"bplist00") {
        return values;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return values;
    };
    let mut rest = text;
    while let Some(start) = rest.find("<key>") {
        rest = &rest[start + 5..];
        let Some(end) = rest.find("</key>") else {
            break;
        };
        let key = decode_xml(rest[..end].trim());
        rest = &rest[end + 6..];
        let trimmed = rest.trim_start();
        let Some(after_string) = trimmed.strip_prefix("<string>") else {
            rest = trimmed;
            continue;
        };
        let Some(value_end) = after_string.find("</string>") else {
            break;
        };
        values.insert(key, decode_xml(after_string[..value_end].trim()));
        rest = &after_string[value_end + 9..];
    }
    values
}

fn decode_xml(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '&' {
            output.push(ch);
            continue;
        }
        let mut entity = String::new();
        let mut closed = false;
        for next in chars.by_ref() {
            if next == ';' {
                closed = true;
                break;
            }
            if entity.len() > 16 {
                break;
            }
            entity.push(next);
        }
        if !closed {
            output.push('&');
            output.push_str(&entity);
            continue;
        }
        match entity.as_str() {
            "amp" => output.push('&'),
            "lt" => output.push('<'),
            "gt" => output.push('>'),
            "quot" => output.push('"'),
            "apos" => output.push('\''),
            other if other.starts_with("#x") || other.starts_with("#X") => {
                if let Ok(code) = u32::from_str_radix(&other[2..], 16)
                    && let Some(decoded) = char::from_u32(code)
                {
                    output.push(decoded);
                }
            }
            other if other.starts_with('#') => {
                if let Ok(code) = other[1..].parse::<u32>()
                    && let Some(decoded) = char::from_u32(code)
                {
                    output.push(decoded);
                }
            }
            _ => {
                output.push('&');
                output.push_str(&entity);
                output.push(';');
            }
        }
    }
    output
}

/// 读取 `.app` 包内必要元数据：显示名、可执行文件与图标路径。包不完整或缺少
/// 可执行文件时返回 `None`，由扫描计入跳过，避免索引无法启动的入口。
pub(crate) fn inspect_app_bundle(bundle: &Path) -> Option<(String, PathBuf, Option<PathBuf>)> {
    let contents = bundle.join("Contents");
    let info_path = contents.join("Info.plist");
    let info = match fs::metadata(&info_path) {
        Ok(metadata) if metadata.len() <= MAX_PLIST_BYTES => fs::read(&info_path)
            .map(|bytes| parse_plist_strings(&bytes))
            .unwrap_or_default(),
        _ => BTreeMap::new(),
    };
    let fallback_title = bundle
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.strip_suffix(".app").unwrap_or(name).to_owned())?;
    let title = info
        .get("CFBundleDisplayName")
        .or_else(|| info.get("CFBundleName"))
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .unwrap_or(fallback_title);
    let macos_dir = contents.join("MacOS");
    let executable = match info
        .get("CFBundleExecutable")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        Some(name) => macos_dir.join(name),
        None => {
            let mut files = Vec::new();
            if let Ok(entries) = fs::read_dir(&macos_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let hidden = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_none_or(|name| name.starts_with('.'));
                    if path.is_file() && !hidden {
                        files.push(path);
                    }
                }
            }
            if files.len() == 1 {
                files.remove(0)
            } else {
                return None;
            }
        }
    };
    if !executable.is_file() {
        return None;
    }
    let resources = contents.join("Resources");
    let mut icon = None;
    if let Some(raw) = info
        .get("CFBundleIconFile")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        let direct = resources.join(raw);
        if direct.is_file() {
            icon = Some(direct);
        } else if !raw.to_ascii_lowercase().ends_with(".icns") {
            let with_ext = resources.join(format!("{raw}.icns"));
            if with_ext.is_file() {
                icon = Some(with_ext);
            }
        }
    }
    if icon.is_none() {
        for fallback in ["AppIcon.icns", "AppIcon.png"] {
            let candidate = resources.join(fallback);
            if candidate.is_file() {
                icon = Some(candidate);
                break;
            }
        }
    }
    Some((title, executable, icon))
}

fn collect_bundles(directory: &Path, recursive: bool, depth: usize, output: &mut Vec<PathBuf>) {
    if depth > MAX_BUNDLE_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let is_bundle = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".app"));
        if is_bundle {
            output.push(path);
        } else if recursive {
            collect_bundles(&path, true, depth + 1, output);
        }
    }
}

/// 列出根目录下 `.app` 包路径，供扫描与指纹计算共用同一遍历规则。
pub(crate) fn collect_bundle_paths(directory: &Path, recursive: bool) -> Vec<PathBuf> {
    let mut bundles = Vec::new();
    collect_bundles(directory, recursive, 0, &mut bundles);
    bundles.sort();
    bundles
}

/// 扫描一个 macOS 应用目录根：递归查找 `.app` 包但不进入包内部，逐个读取
/// 元数据并生成候选；应用以真实包路径作为启动目标，图标延迟到实际请求再读取。
pub(crate) fn scan_app_bundles(root: &SourceRoot) -> RootScan {
    let bundles = collect_bundle_paths(&root.path, root.recursive);
    let mut scan = RootScan::default();
    for bundle in bundles {
        let Some((title, _executable, icon)) = inspect_app_bundle(&bundle) else {
            scan.skipped += 1;
            continue;
        };
        let icon = icon.map(|path| IconSource::File { path, index: None });
        scan.items.push(RootScanItem {
            desktop_id: None,
            candidate: Some(Candidate {
                title,
                source: root.source,
                launch: LaunchTarget::MacBundle {
                    path: bundle.clone(),
                },
                arguments: Vec::new(),
                working_dir: None,
                icon,
            }),
        });
    }
    scan
}

/// 通过 Spotlight 元数据只读列出 Launch Services 注册的应用包路径；仅在
/// macOS 真正运行，命令不可用或失败时静默返回空补充，不影响目录来源。
#[cfg(target_os = "macos")]
pub(crate) fn scan_launch_services() -> (Vec<Candidate>, usize) {
    let output = match std::process::Command::new("mdfind")
        .arg("kMDItemContentType == 'com.apple.application-bundle'")
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return (Vec::new(), 1),
    };
    let mut candidates = Vec::new();
    let mut skipped = 0usize;
    let mut seen = std::collections::HashSet::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.ends_with(".app") {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if !seen.insert(path.clone()) || !path.is_dir() {
            continue;
        }
        if candidates.len() >= 5000 {
            break;
        }
        let Some((title, _executable, icon)) = inspect_app_bundle(&path) else {
            skipped += 1;
            continue;
        };
        let icon = icon.map(|icon| IconSource::File {
            path: icon,
            index: None,
        });
        candidates.push(Candidate {
            title,
            source: crate::model::ApplicationSource::LaunchServices,
            launch: LaunchTarget::MacBundle { path },
            arguments: Vec::new(),
            working_dir: None,
            icon,
        });
    }
    (candidates, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::{RootScan, SourceRoot, SourceRootKind};
    use crate::model::ApplicationSource;
    use crate::test_support::TestEnv;

    fn bundle_root(path: PathBuf, recursive: bool) -> SourceRoot {
        SourceRoot {
            kind: SourceRootKind::AppBundles,
            path,
            source: ApplicationSource::Applications,
            recursive,
            overrides_ids: false,
        }
    }

    /// XML plist 字符串键值解析支持实体与数字字符引用；二进制 plist 不引入
    /// 额外解析依赖，返回空表后由目录名与 MacOS 单可执行文件规则回退。
    #[test]
    fn parses_xml_plist_strings_and_ignores_binary() {
        let xml = br#"<?xml version="1.0"?><plist><dict>
            <key>CFBundleDisplayName</key><string>A &amp; B &#x41;</string>
            <key>CFBundleExecutable</key><string>RunMe</string>
            <key>NotString</key><integer>3</integer>
            <key>CFBundleIconFile</key><string>Icon</string>
        </dict></plist>"#;
        let values = parse_plist_strings(xml);
        assert_eq!(
            values.get("CFBundleDisplayName").map(String::as_str),
            Some("A & B A")
        );
        assert_eq!(
            values.get("CFBundleExecutable").map(String::as_str),
            Some("RunMe")
        );
        assert_eq!(
            values.get("CFBundleIconFile").map(String::as_str),
            Some("Icon")
        );
        assert!(parse_plist_strings(b"bplist00\x00\x01").is_empty());
    }

    /// 合成 macOS 应用包目录（普通临时文件，不运行程序）验证元数据读取、
    /// 图标定位、单可执行文件回退、递归 Utilities 发现与缺可执行文件跳过。
    #[test]
    fn scans_app_bundles_with_metadata_and_fallbacks() {
        let env = TestEnv::new("p07-macos-bundles");
        let applications = env.root().join("Applications");
        let sample = applications.join("Sample.app");
        let contents = sample.join("Contents");
        let macos_dir = contents.join("MacOS");
        let resources = contents.join("Resources");
        std::fs::create_dir_all(&macos_dir).expect("创建 MacOS 目录");
        std::fs::create_dir_all(&resources).expect("创建 Resources 目录");
        std::fs::write(macos_dir.join("SampleBin"), b"placeholder").expect("写可执行占位");
        std::fs::write(resources.join("Icon.icns"), b"icns-placeholder").expect("写图标占位");
        std::fs::write(
            contents.join("Info.plist"),
            br#"<?xml version="1.0"?><dict><key>CFBundleDisplayName</key><string>Sample &amp; Co</string><key>CFBundleExecutable</key><string>SampleBin</string><key>CFBundleIconFile</key><string>Icon</string></dict>"#,
        )
        .expect("写 Info.plist");

        let fallback = applications.join("Fallback.app");
        std::fs::create_dir_all(fallback.join("Contents").join("MacOS")).expect("创建回退包");
        std::fs::write(
            fallback.join("Contents").join("MacOS").join("OnlyExec"),
            b"placeholder",
        )
        .expect("写唯一可执行文件");

        let nested = applications.join("Utilities").join("Nested.app");
        std::fs::create_dir_all(nested.join("Contents").join("MacOS")).expect("创建嵌套包");
        std::fs::write(
            nested.join("Contents").join("MacOS").join("Nested"),
            b"placeholder",
        )
        .expect("写嵌套可执行文件");

        let broken = applications.join("Broken.app");
        std::fs::create_dir_all(broken.join("Contents").join("MacOS")).expect("创建不可用包");

        let scan: RootScan = scan_app_bundles(&bundle_root(applications.clone(), true));
        assert_eq!(scan.items.len(), 3);
        assert_eq!(scan.skipped, 1);
        let sample_candidate = scan
            .items
            .iter()
            .filter_map(|item| item.candidate.as_ref())
            .find(|candidate| candidate.title == "Sample & Co")
            .expect("显示名解析成功");
        match &sample_candidate.launch {
            LaunchTarget::MacBundle { path } => assert_eq!(path, &sample),
            other => panic!("不期望启动目标：{other:?}"),
        }
        match sample_candidate.icon.as_ref().expect("图标存在") {
            IconSource::File { path, index } => {
                assert_eq!(path, &resources.join("Icon.icns"));
                assert!(index.is_none());
            }
            other => panic!("不期望图标来源：{other:?}"),
        }
        let fallback_candidate = scan
            .items
            .iter()
            .filter_map(|item| item.candidate.as_ref())
            .find(|candidate| candidate.title == "Fallback")
            .expect("目录名回退");
        assert!(fallback_candidate.icon.is_none());
        assert!(scan.items.iter().any(|item| {
            item.candidate
                .as_ref()
                .is_some_and(|candidate| candidate.title == "Nested")
        }));

        // 非递归时不会进入 Utilities 子目录，但仍发现顶层两个包。
        let shallow = scan_app_bundles(&bundle_root(applications, false));
        assert_eq!(shallow.items.len(), 2);
        assert!(shallow.skipped >= 1);
        assert_eq!(collect_bundle_paths(env.root(), true).len(), 4);
    }
}
