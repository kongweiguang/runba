// @author kongweiguang

//! 生成物与 schema/数据目录的一致性检查。
//!
//! 类型漂移由 `cd sdk && npm run check` 做逐字节比较；这里重点保证运行期嵌入的
//! schema、摘要常量、方法目录和权限目录没有被手改或漏生成。

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use runba_contracts::{
    DATA_DIGEST, HOST_METHOD_POLICIES, HostCall, HostCallResult, HostMethod, PERMISSION_POLICIES,
    Permission, SCHEMA_DIGEST, SCHEMA_JSON, host_method_policy, validate_host_call,
    validate_host_call_result,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn digest(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn repo_data(path: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    fs::read_to_string(root.join(path))
        .unwrap_or_else(|error| panic!("read {path}: {error}"))
        .replace("\r\n", "\n")
}

#[test]
fn embedded_schema_matches_its_digest() {
    assert_eq!(digest(SCHEMA_JSON), SCHEMA_DIGEST);
    let schema: Value = serde_json::from_str(SCHEMA_JSON).expect("embedded schema is JSON");
    let defs = schema["$defs"].as_object().expect("$defs");
    for name in [
        "Manifest",
        "Catalog",
        "Context",
        "Request",
        "Response",
        "Cancel",
        "ResultSet",
        "Output",
        "HostCall",
        "HostCallResult",
        "ResourceHandle",
        "Action",
    ] {
        assert!(defs.contains_key(name), "schema is missing {name}");
    }
}

#[test]
fn catalog_data_matches_its_digest() {
    let combined = [
        format!(
            "permissions.json\n{}",
            repo_data("sdk/data/v1/permissions.json")
        ),
        format!(
            "host-methods.json\n{}",
            repo_data("sdk/data/v1/host-methods.json")
        ),
    ]
    .join("\n---\n");
    assert_eq!(digest(&combined), DATA_DIGEST);
}

#[test]
fn every_host_method_has_exactly_one_policy() {
    let mut seen = BTreeSet::new();
    for method in HostMethod::ALL {
        assert!(
            host_method_policy(*method).is_some(),
            "missing policy for {}",
            method.as_str()
        );
        assert!(
            seen.insert(method.as_str()),
            "duplicate policy for {}",
            method.as_str()
        );
    }
    assert_eq!(HOST_METHOD_POLICIES.len(), HostMethod::ALL.len());
}

#[test]
fn permission_catalog_is_unique_and_well_formed() {
    let mut names = BTreeSet::new();
    for policy in PERMISSION_POLICIES {
        assert!(
            names.insert(policy.name),
            "duplicate permission {}",
            policy.name
        );
        assert!(
            policy.name.contains('.')
                || policy
                    .name
                    .chars()
                    .all(|character| character.is_ascii_lowercase())
        );
        assert!(!policy.description.is_empty());
    }
    assert!(names.contains("clipboard.read"));
    assert!(names.contains("network"));
    assert!(names.contains("command.invoke"));
}

/// 剪贴板历史方法必须同时出现在生成目录与策略中，并要求 clipboard.watch；
/// 超长/非对象 payload 与非法 JSON 回执都在契约层被拒绝，避免进入宿主服务。
#[test]
fn clipboard_history_contract_enforces_watch_and_bounded_json() {
    let policy = host_method_policy(HostMethod::ClipboardHistory).expect("clipboard.history 策略");
    assert_eq!(policy.permission, Some("clipboard.watch"));
    assert_eq!(policy.args.len(), 2);
    assert_eq!(policy.result.len(), 1);

    let call_value = json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
        "requestId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
        "instanceId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
        "generation": 3,
        "method": "clipboard.history",
        "args": { "op": "status", "payload": "{}" }
    });
    let call: HostCall = serde_json::from_value(call_value.clone()).expect("解码合法 host-call");
    let watch = [Permission("clipboard.watch".to_owned())];
    assert!(validate_host_call(&call, &watch).is_ok());
    assert_eq!(
        validate_host_call(&call, &[])
            .expect_err("缺少 watch 必须拒绝")
            .codes()
            .iter()
            .map(|code| code.as_str())
            .collect::<Vec<_>>(),
        vec!["permission-denied"]
    );

    for (name, args) in [
        ("未知 op", json!({ "op": "shell", "payload": "{}" })),
        ("非法 JSON", json!({ "op": "status", "payload": "{" })),
        ("数组 payload", json!({ "op": "status", "payload": "[]" })),
        (
            "超长 payload",
            json!({
                "op": "status",
                "payload": format!("{{\"value\":\"{}\"}}", "x".repeat(65_537))
            }),
        ),
    ] {
        let mut candidate = call_value.clone();
        candidate["args"] = args;
        let candidate: HostCall = serde_json::from_value(candidate).expect("解码反例 host-call");
        let error = validate_host_call(&candidate, &watch).expect_err(name);
        assert!(
            error
                .codes()
                .iter()
                .any(|code| code.as_str() == "invalid-argument"),
            "{name} 应返回 invalid-argument：{error}"
        );
    }

    let ok_result: HostCallResult = serde_json::from_value(json!({
        "schemaVersion": 1,
        "type": "host-call-result",
        "status": "ok",
        "callId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
        "requestId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
        "instanceId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
        "generation": 3,
        "result": { "result": "{\"enabled\":false}" }
    }))
    .expect("解码合法回执");
    assert!(validate_host_call_result(&call, &ok_result).is_ok());
    for encoded in ["{", "[]", "null"] {
        let bad: HostCallResult = serde_json::from_value(json!({
            "schemaVersion": 1,
            "type": "host-call-result",
            "status": "ok",
            "callId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
            "requestId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
            "instanceId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
            "generation": 3,
            "result": { "result": encoded }
        }))
        .expect("解码非法回执");
        let error = validate_host_call_result(&call, &bad).expect_err("非法结果对象必须拒绝");
        assert!(
            error
                .codes()
                .iter()
                .any(|code| code.as_str() == "invalid-result"),
            "回执 {encoded} 应返回 invalid-result：{error}"
        );
    }
}

/// P19 补充方法契约：writePng 必须显式授权 clipboard.write 并使用标准 Base64，
/// app.openUrl 无权限捷径但只允许 HTTPS 且拒绝凭据/显式端口；结果字段类型由目录校验。
#[test]
fn p19_png_and_open_url_contracts_match_catalog_rules() {
    let write_png = host_method_policy(HostMethod::ClipboardWritePng).expect("writePng 策略");
    assert_eq!(write_png.permission, Some("clipboard.write"));
    assert_eq!(write_png.args.len(), 2);
    assert!(write_png.result.is_empty());
    let open_url = host_method_policy(HostMethod::AppOpenUrl).expect("openUrl 策略");
    assert_eq!(open_url.permission, None);
    assert_eq!(open_url.args.len(), 1);
    assert_eq!(open_url.result.len(), 1);

    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let write_call: HostCall = serde_json::from_value(json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
        "requestId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
        "instanceId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
        "generation": 3,
        "method": "clipboard.writePng",
        "args": { "base64": png, "sensitive": true }
    }))
    .expect("解码 writePng call");
    let write_grant = [Permission("clipboard.write".to_owned())];
    assert!(validate_host_call(&write_call, &write_grant).is_ok());
    assert!(
        validate_host_call(&write_call, &[])
            .expect_err("缺少 clipboard.write 必须拒绝")
            .codes()
            .iter()
            .any(|code| code.as_str() == "permission-denied")
    );
    let mut bad_png = write_call.clone();
    bad_png
        .args
        .insert("base64".to_owned(), json!("not base64!"));
    assert!(
        validate_host_call(&bad_png, &write_grant)
            .expect_err("坏 Base64 必须拒绝")
            .codes()
            .iter()
            .any(|code| code.as_str() == "invalid-argument")
    );

    let open_call: HostCall = serde_json::from_value(json!({
        "schemaVersion": 1,
        "type": "host-call",
        "callId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
        "requestId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
        "instanceId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
        "generation": 3,
        "method": "app.openUrl",
        "args": { "url": "https://example.com/runba" }
    }))
    .expect("解码 openUrl call");
    assert!(validate_host_call(&open_call, &[]).is_ok());
    for bad_url in [
        "http://example.com/runba",
        "https://user:pass@example.com/runba",
        "https://example.com:443/runba",
        "https://localhost/runba",
    ] {
        let mut candidate = open_call.clone();
        candidate.args.insert("url".to_owned(), json!(bad_url));
        assert!(
            validate_host_call(&candidate, &[])
                .expect_err("非法打开 URL 必须拒绝")
                .codes()
                .iter()
                .any(|code| code.as_str() == "invalid-argument"),
            "{bad_url} 必须返回 invalid-argument"
        );
    }

    let ok_result: HostCallResult = serde_json::from_value(json!({
        "schemaVersion": 1,
        "type": "host-call-result",
        "status": "ok",
        "callId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
        "requestId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
        "instanceId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
        "generation": 3,
        "result": { "opened": true }
    }))
    .expect("解码 openUrl 回执");
    assert!(validate_host_call_result(&open_call, &ok_result).is_ok());
    let bad_result: HostCallResult = serde_json::from_value(json!({
        "schemaVersion": 1,
        "type": "host-call-result",
        "status": "ok",
        "callId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
        "requestId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
        "instanceId": "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
        "generation": 3,
        "result": { "opened": "yes" }
    }))
    .expect("解码反例回执");
    assert!(
        validate_host_call_result(&open_call, &bad_result)
            .expect_err("opened 必须为布尔")
            .codes()
            .iter()
            .any(|code| code.as_str() == "invalid-result")
    );
}

#[test]
fn every_embedded_pattern_compiles() {
    fn walk(value: &Value, patterns: &mut BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                if let Some(pattern) = map.get("pattern").and_then(Value::as_str) {
                    patterns.insert(pattern.to_owned());
                }
                for child in map.values() {
                    walk(child, patterns);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, patterns);
                }
            }
            _ => {}
        }
    }
    let schema: Value = serde_json::from_str(SCHEMA_JSON).expect("embedded schema is JSON");
    let mut patterns = BTreeSet::new();
    walk(&schema, &mut patterns);
    assert!(patterns.len() >= 15);
    for pattern in patterns {
        regex::Regex::new(&pattern)
            .unwrap_or_else(|error| panic!("pattern {pattern} does not compile: {error}"));
    }
}
