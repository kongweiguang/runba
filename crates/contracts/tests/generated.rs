// @author kongweiguang

//! 生成物与 schema/数据目录的一致性检查。
//!
//! 类型漂移由 `cd sdk && npm run check` 做逐字节比较；这里重点保证运行期嵌入的
//! schema、摘要常量、方法目录和权限目录没有被手改或漏生成。

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use runba_contracts::{
    DATA_DIGEST, HOST_METHOD_POLICIES, HostMethod, PERMISSION_POLICIES, SCHEMA_DIGEST, SCHEMA_JSON,
    host_method_policy,
};
use serde_json::Value;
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
