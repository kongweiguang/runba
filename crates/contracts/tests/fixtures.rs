// @author kongweiguang

//! 与 TypeScript 共享同一组样例。每条失败样例声明期望错误码；两侧都必须命中，
//! 才能证明生成类型、schema 解释器和手写语义规则没有分叉。

use std::fs;
use std::path::{Path, PathBuf};

use runba_contracts::{
    Catalog, Context, Event, Manifest, Permission, Request, Response, ResultSet, Uuid,
    ValidationError, decode_cancel, decode_catalog, decode_context, decode_event, decode_host_call,
    decode_host_call_result, decode_manifest, decode_request, decode_response, decode_result_set,
    validate_cancel_exchange, validate_catalog_version_manifest, validate_event_for_instance,
    validate_exchange, validate_host_call, validate_host_call_for_request,
    validate_host_call_result, validate_host_call_result_for_request,
};
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

#[derive(Debug, Deserialize)]
struct Index {
    cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    validator: String,
    file: String,
    valid: bool,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    grants: Vec<String>,
    #[serde(default)]
    response: Option<String>,
    #[serde(default)]
    call: Option<String>,
    #[serde(default)]
    request: Option<String>,
    #[serde(default)]
    manifest: Option<String>,
    #[serde(default)]
    plugin_id: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    instance_id: Option<String>,
    #[serde(default)]
    generation: Option<u64>,
}

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("sdk")
        .join("fixtures")
}

fn read_bytes(root: &Path, relative: &str) -> Vec<u8> {
    let path = root.join(relative);
    fs::read(&path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

fn codes(error: &ValidationError) -> Vec<String> {
    error
        .codes()
        .into_iter()
        .map(|code| code.as_str().to_owned())
        .collect()
}

fn assert_outcome(name: &str, result: Result<(), ValidationError>, case: &Case) {
    match (case.valid, result) {
        (true, Ok(())) => {}
        (true, Err(error)) => panic!("{name} should be valid: {error}"),
        (false, Ok(())) => panic!("{name} should be invalid"),
        (false, Err(error)) => {
            let expected = case.code.as_deref().expect("invalid case needs a code");
            let actual = codes(&error);
            assert!(
                actual.iter().any(|code| code == expected),
                "{name}: expected {expected}, got {actual:?}"
            );
        }
    }
}

fn run(root: &Path, case: &Case) -> Result<(), ValidationError> {
    match case.validator.as_str() {
        "manifest" => decode_manifest(&read_bytes(root, &case.file)).map(|_: Manifest| ()),
        "catalog" => decode_catalog(&read_bytes(root, &case.file)).map(|_: Catalog| ()),
        "context" => decode_context(&read_bytes(root, &case.file)).map(|_: Context| ()),
        "request" => decode_request(&read_bytes(root, &case.file)).map(|_: Request| ()),
        "response" => decode_response(&read_bytes(root, &case.file)).map(|_: Response| ()),
        "cancel" => {
            decode_cancel(&read_bytes(root, &case.file)).map(|_: runba_contracts::Cancel| ())
        }
        "result-set" => decode_result_set(&read_bytes(root, &case.file)).map(|_: ResultSet| ()),
        "host-call" => {
            let call = decode_host_call(&read_bytes(root, &case.file))?;
            let grants: Vec<Permission> = case
                .grants
                .iter()
                .map(|grant| Permission(grant.clone()))
                .collect();
            if let Some(request_path) = &case.request {
                let request = decode_request(&read_bytes(root, request_path))?;
                validate_host_call_for_request(&call, &request, &grants)
            } else {
                validate_host_call(&call, &grants)
            }
        }
        "host-call-result" => {
            let call =
                decode_host_call(&read_bytes(root, case.call.as_deref().expect("call path")))?;
            let result = decode_host_call_result(&read_bytes(root, &case.file))?;
            if let Some(request_path) = &case.request {
                let request = decode_request(&read_bytes(root, request_path))?;
                validate_host_call_result_for_request(&call, &result, &request)
            } else {
                validate_host_call_result(&call, &result)
            }
        }
        "event" => decode_event(&read_bytes(root, &case.file)).map(|_: Event| ()),
        "event-instance" => {
            let event = decode_event(&read_bytes(root, &case.file))?;
            let instance = Uuid(case.instance_id.clone().unwrap_or_default());
            validate_event_for_instance(&event, &instance, case.generation.unwrap_or(0))
        }
        "catalog-manifest" => {
            let catalog = decode_catalog(&read_bytes(root, &case.file))?;
            let plugin_id = case.plugin_id.as_deref().expect("plugin id");
            let version_string = case.version.as_deref().expect("version");
            let plugin = catalog
                .plugins
                .iter()
                .find(|plugin| plugin.id.as_str() == plugin_id)
                .unwrap_or_else(|| panic!("{} has no plugin {plugin_id}", case.name));
            let version = plugin
                .versions
                .iter()
                .find(|candidate| candidate.version.as_str() == version_string)
                .unwrap_or_else(|| panic!("{} has no version {version_string}", case.name));
            let manifest = decode_manifest(&read_bytes(
                root,
                case.manifest.as_deref().expect("manifest path"),
            ))?;
            validate_catalog_version_manifest(plugin, version, &manifest)
        }
        "exchange" => {
            let request = decode_request(&read_bytes(root, &case.file))?;
            let response = decode_response(&read_bytes(
                root,
                case.response.as_deref().expect("response path"),
            ))?;
            validate_exchange(&request, &response)
        }
        "cancel-exchange" => {
            let request = decode_request(&read_bytes(root, &case.file))?;
            let cancel = decode_cancel(&read_bytes(
                root,
                case.response.as_deref().expect("cancel path"),
            ))?;
            validate_cancel_exchange(&request, &cancel)
        }
        other => panic!("unknown validator {other}"),
    }
}

#[test]
fn shared_fixtures_match_expected_outcomes() {
    let root = fixtures_root();
    let index_bytes = fs::read(root.join("index.json")).expect("read fixture index");
    let index: Index = serde_json::from_slice(&index_bytes).expect("parse fixture index");
    assert!(index.cases.len() >= 180, "fixture corpus is too small");
    let mut valid = 0;
    let mut invalid = 0;
    for case in &index.cases {
        let result = run(&root, case);
        assert_outcome(&case.name, result, case);
        if case.valid {
            valid += 1;
        } else {
            invalid += 1;
        }
    }
    assert!(valid >= 40, "expected a meaningful set of valid fixtures");
    assert!(
        invalid >= 100,
        "expected a meaningful set of invalid fixtures"
    );
    eprintln!("fixtures: {valid} valid, {invalid} invalid");
}

fn assert_round_trip<T>(name: &str, original: &Value, value: &T)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let projected = serde_json::to_value(value).expect("serialize typed contract");
    assert_eq!(
        original, &projected,
        "{name}: typed serialization changed the document"
    );
    let decoded: T = serde_json::from_value(projected).expect("typed round-trip decode");
    assert_eq!(
        value, &decoded,
        "{name}: typed round-trip changed the value"
    );
}

/// 有效样例先解码为生成类型，再序列化回 JSON 并重解码；这能捕获 serde 改名、
/// 可选字段丢失和 oneOf 合并结构不一致，而不只证明“能读”。
#[test]
fn valid_fixtures_round_trip_through_generated_types() {
    let root = fixtures_root();
    let index: Index =
        serde_json::from_slice(&fs::read(root.join("index.json")).expect("read fixture index"))
            .expect("parse fixture index");
    for case in index.cases.iter().filter(|case| case.valid) {
        let bytes = read_bytes(&root, &case.file);
        let original: Value = serde_json::from_slice(&bytes).expect("fixture JSON");
        match case.validator.as_str() {
            "manifest" => assert_round_trip(
                &case.name,
                &original,
                &decode_manifest(&bytes).expect("valid manifest"),
            ),
            "catalog" => assert_round_trip(
                &case.name,
                &original,
                &decode_catalog(&bytes).expect("valid catalog"),
            ),
            "context" => assert_round_trip(
                &case.name,
                &original,
                &decode_context(&bytes).expect("valid context"),
            ),
            "request" => assert_round_trip(
                &case.name,
                &original,
                &decode_request(&bytes).expect("valid request"),
            ),
            "response" => assert_round_trip(
                &case.name,
                &original,
                &decode_response(&bytes).expect("valid response"),
            ),
            "cancel" => assert_round_trip(
                &case.name,
                &original,
                &decode_cancel(&bytes).expect("valid cancel"),
            ),
            "result-set" => assert_round_trip(
                &case.name,
                &original,
                &decode_result_set(&bytes).expect("valid result set"),
            ),
            "host-call" => assert_round_trip(
                &case.name,
                &original,
                &decode_host_call(&bytes).expect("valid host call"),
            ),
            "host-call-result" => assert_round_trip(
                &case.name,
                &original,
                &decode_host_call_result(&bytes).expect("valid host result"),
            ),
            "event" | "event-instance" => assert_round_trip(
                &case.name,
                &original,
                &decode_event(&bytes).expect("valid event"),
            ),
            "exchange" | "cancel-exchange" | "catalog-manifest" => {}
            other => panic!("unknown validator {other}"),
        }
    }
}
