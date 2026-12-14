// @author kongweiguang

//! 直接解释随 crate 嵌入的 JSON Schema v1。
//!
//! 为什么不在 Rust 里再抄一份字段校验：schema 是唯一来源，解释器只支持生成器
//! 已接受的关键字子集；遇到未识别关键字时生成器先失败，运行期只处理已验证的
//! 结构。这样 Rust、TypeScript 和文档对字段约束的理解不会分叉。

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::generated::SCHEMA_JSON;
use crate::issue::{IssueCode, Issues, Result, ValidationError};

const MAX_DEPTH: usize = 64;

struct SchemaDoc {
    defs: Map<String, Value>,
    patterns: HashMap<String, Regex>,
}

static DOC: LazyLock<SchemaDoc> = LazyLock::new(SchemaDoc::load);

impl SchemaDoc {
    /// 解析并预编译 schema。嵌入内容由生成器与测试保证可用，失败属于构建缺陷，
    /// 因此直接 panic 而不是把“内部错误”伪装成用户输入错误。
    fn load() -> Self {
        let value: Value =
            serde_json::from_str(SCHEMA_JSON).expect("embedded runba schema must be valid JSON");
        let defs = value
            .get("$defs")
            .and_then(Value::as_object)
            .expect("embedded runba schema must have $defs")
            .clone();
        let mut patterns = HashMap::new();
        for schema in defs.values() {
            collect_patterns(schema, &mut patterns);
        }
        Self { defs, patterns }
    }
}

/// 校验一个文档对象的 JSON 结构（类型、必填、未知字段、枚举、长度、范围、正则、
/// 数组唯一性、oneOf 判别）。语义规则由上层校验器继续执行。
pub(crate) fn validate_shape(name: &str, value: &Value) -> Result<()> {
    let schema = DOC
        .defs
        .get(name)
        .unwrap_or_else(|| panic!("unknown embedded schema {name}"));
    let mut issues = Issues::new();
    validate_node(schema, value, "$", 0, &mut issues);
    issues.finish(name)
}

/// 解析 JSON 文本；语法错误单独成码，避免与结构错误混淆。
pub(crate) fn parse_json(input: &[u8], document: &str) -> Result<Value> {
    serde_json::from_slice(input).map_err(|error| {
        ValidationError::single(
            document,
            IssueCode::InvalidJson,
            "$",
            format!("invalid JSON: {error}"),
        )
    })
}

/// 结构已通过后解码为生成类型；失败保留原始 serde 原因，归类为结构错误。
pub(crate) fn decode_as<T: DeserializeOwned>(document: &str, value: &Value) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|error| {
        let message = error.to_string();
        let code = if message.contains("unknown field") {
            IssueCode::UnknownField
        } else if message.contains("missing field") {
            IssueCode::MissingField
        } else if message.contains("unknown variant") {
            IssueCode::InvalidEnum
        } else {
            IssueCode::InvalidType
        };
        ValidationError::single(document, code, "$", message)
    })
}

fn collect_patterns(value: &Value, patterns: &mut HashMap<String, Regex>) {
    match value {
        Value::Object(map) => {
            if let Some(pattern) = map.get("pattern").and_then(Value::as_str)
                && !patterns.contains_key(pattern)
            {
                let regex = Regex::new(pattern)
                    .unwrap_or_else(|error| panic!("embedded schema pattern {pattern}: {error}"));
                patterns.insert(pattern.to_owned(), regex);
            }
            for child in map.values() {
                collect_patterns(child, patterns);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_patterns(item, patterns);
            }
        }
        _ => {}
    }
}

fn validate_node(node: &Value, value: &Value, path: &str, depth: usize, issues: &mut Issues) {
    if depth > MAX_DEPTH {
        issues.push(
            IssueCode::InvalidSchema,
            path,
            "schema recursion limit exceeded",
        );
        return;
    }
    let Some(schema) = node.as_object() else {
        issues.push(
            IssueCode::InvalidSchema,
            path,
            "schema node must be an object",
        );
        return;
    };

    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        let name = reference.strip_prefix("#/$defs/").unwrap_or_default();
        if let Some(target) = DOC.defs.get(name) {
            validate_node(target, value, path, depth + 1, issues);
        } else {
            issues.push(
                IssueCode::InvalidSchema,
                path,
                format!("unknown schema reference {reference}"),
            );
        }
        return;
    }

    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        validate_union(branches, value, path, depth, issues);
        return;
    }

    if let Some(expected) = schema.get("const")
        && !value_eq(value, expected)
    {
        issues.push(
            IssueCode::InvalidConst,
            path,
            format!(
                "expected constant {}, got {}",
                compact(expected),
                compact(value)
            ),
        );
        return;
    }

    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        let matched = value
            .as_str()
            .is_some_and(|text| values.iter().any(|item| item.as_str() == Some(text)));
        if !matched {
            issues.push(
                IssueCode::InvalidEnum,
                path,
                format!("expected one of {}", compact(&Value::Array(values.clone()))),
            );
        }
        return;
    }

    let kind = schema.get("type").and_then(Value::as_str);
    let Some(kind) = kind else {
        if schema.contains_key("const") {
            return;
        }
        issues.push(IssueCode::InvalidSchema, path, "schema node has no type");
        return;
    };

    match kind {
        "string" => validate_string(schema, value, path, issues),
        "integer" => validate_integer(schema, value, path, issues),
        "boolean" => {
            if !value.is_boolean() {
                invalid_type(path, "boolean", value, issues);
            }
        }
        "array" => validate_array(schema, value, path, depth, issues),
        "object" => validate_object(schema, value, path, depth, issues),
        other => issues.push(
            IssueCode::InvalidSchema,
            path,
            format!("unsupported type {other}"),
        ),
    }
}

fn validate_string(schema: &Map<String, Value>, value: &Value, path: &str, issues: &mut Issues) {
    let Some(text) = value.as_str() else {
        invalid_type(path, "string", value, issues);
        return;
    };
    let length = text.chars().count() as u64;
    if let Some(min) = schema.get("minLength").and_then(Value::as_u64)
        && length < min
    {
        issues.push(
            IssueCode::InvalidRange,
            path,
            format!("string is shorter than {min}"),
        );
    }
    if let Some(max) = schema.get("maxLength").and_then(Value::as_u64)
        && length > max
    {
        issues.push(
            IssueCode::InvalidRange,
            path,
            format!("string is longer than {max}"),
        );
    }
    if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
        let regex = DOC
            .patterns
            .get(pattern)
            .unwrap_or_else(|| panic!("embedded schema pattern {pattern} was not compiled"));
        if !regex.is_match(text) {
            issues.push(
                IssueCode::InvalidFormat,
                path,
                format!("string does not match {pattern}"),
            );
        }
    }
}

fn validate_integer(schema: &Map<String, Value>, value: &Value, path: &str, issues: &mut Issues) {
    let Some(number) = value.as_i64() else {
        invalid_type(path, "integer", value, issues);
        return;
    };
    if let Some(min) = schema.get("minimum").and_then(Value::as_i64)
        && number < min
    {
        issues.push(
            IssueCode::InvalidRange,
            path,
            format!("integer is below {min}"),
        );
    }
    if let Some(max) = schema.get("maximum").and_then(Value::as_i64)
        && number > max
    {
        issues.push(
            IssueCode::InvalidRange,
            path,
            format!("integer is above {max}"),
        );
    }
}

fn validate_array(
    schema: &Map<String, Value>,
    value: &Value,
    path: &str,
    depth: usize,
    issues: &mut Issues,
) {
    let Some(items) = value.as_array() else {
        invalid_type(path, "array", value, issues);
        return;
    };
    if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
        && items.len() < min as usize
    {
        issues.push(
            IssueCode::InvalidRange,
            path,
            format!("array has fewer than {min} items"),
        );
    }
    if let Some(max) = schema.get("maxItems").and_then(Value::as_u64)
        && items.len() > max as usize
    {
        issues.push(
            IssueCode::InvalidRange,
            path,
            format!("array has more than {max} items"),
        );
    }
    if schema.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
        for index in 0..items.len() {
            if let Some(previous) = items[..index].iter().position(|item| item == &items[index]) {
                issues.push(
                    IssueCode::DuplicateValue,
                    index_path(path, index),
                    format!("array items {previous} and {index} are identical"),
                );
            }
        }
    }
    if let Some(item_schema) = schema.get("items") {
        for (index, item) in items.iter().enumerate() {
            validate_node(
                item_schema,
                item,
                &index_path(path, index),
                depth + 1,
                issues,
            );
        }
    }
}

fn validate_object(
    schema: &Map<String, Value>,
    value: &Value,
    path: &str,
    depth: usize,
    issues: &mut Issues,
) {
    let Some(object) = value.as_object() else {
        invalid_type(path, "object", value, issues);
        return;
    };
    if let Some(max) = schema.get("maxProperties").and_then(Value::as_u64)
        && object.len() > max as usize
    {
        issues.push(
            IssueCode::InvalidRange,
            path,
            format!("object has more than {max} properties"),
        );
    }
    if schema.get("additionalProperties").and_then(Value::as_bool) == Some(true) {
        return;
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(properties) = properties {
        for (name, property_schema) in properties {
            if let Some(property) = object.get(name) {
                validate_node(
                    property_schema,
                    property,
                    &field_path(path, name),
                    depth + 1,
                    issues,
                );
            }
        }
        for (name, property) in object {
            if !properties.contains_key(name) {
                issues.push(
                    IssueCode::UnknownField,
                    field_path(path, name),
                    format!("unknown field {name} with value {}", compact(property)),
                );
            }
        }
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(name) {
                issues.push(
                    IssueCode::MissingField,
                    field_path(path, name),
                    format!("missing required field {name}"),
                );
            }
        }
    }
}

fn validate_union(
    branches: &[Value],
    value: &Value,
    path: &str,
    depth: usize,
    issues: &mut Issues,
) {
    let Some(tag) = union_tag(branches) else {
        issues.push(
            IssueCode::InvalidSchema,
            path,
            "oneOf has no unique const discriminator",
        );
        return;
    };
    let Some(object) = value.as_object() else {
        invalid_type(path, "object", value, issues);
        return;
    };
    let tag_path = field_path(path, tag.name);
    let Some(tag_value) = object.get(tag.name) else {
        issues.push(
            IssueCode::MissingField,
            tag_path,
            format!("missing discriminator {}", tag.name),
        );
        return;
    };
    let Some(tag_text) = tag_value.as_str() else {
        invalid_type(&tag_path, "string", tag_value, issues);
        return;
    };
    let Some(index) = tag
        .values
        .iter()
        .position(|candidate| *candidate == tag_text)
    else {
        issues.push(
            IssueCode::InvalidEnum,
            tag_path,
            format!("expected one of {}", tag.values.join(", ")),
        );
        return;
    };
    validate_node(&branches[index], value, path, depth + 1, issues);
}

struct UnionTag<'a> {
    name: &'a str,
    values: Vec<&'a str>,
}

fn union_tag(branches: &[Value]) -> Option<UnionTag<'_>> {
    let first = branches.first()?.as_object()?;
    let properties = first.get("properties")?.as_object()?;
    for (name, property) in properties {
        let Some(initial) = property.get("const").and_then(Value::as_str) else {
            continue;
        };
        let mut values = vec![initial];
        let mut complete = true;
        for branch in &branches[1..] {
            let Some(candidate) = branch
                .as_object()
                .and_then(|branch| branch.get("properties"))
                .and_then(Value::as_object)
                .and_then(|properties| properties.get(name))
                .and_then(|property| property.get("const"))
                .and_then(Value::as_str)
            else {
                complete = false;
                break;
            };
            values.push(candidate);
        }
        if complete {
            let mut unique = values.clone();
            unique.sort_unstable();
            unique.dedup();
            if unique.len() == values.len() {
                return Some(UnionTag { name, values });
            }
        }
    }
    None
}

fn invalid_type(path: &str, expected: &str, value: &Value, issues: &mut Issues) {
    issues.push(
        IssueCode::InvalidType,
        path,
        format!("expected {expected}, got {}", compact(value)),
    );
}

fn field_path(path: &str, name: &str) -> String {
    format!("{path}.{name}")
}

fn index_path(path: &str, index: usize) -> String {
    format!("{path}[{index}]")
}

fn value_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        _ => left == right,
    }
}

fn compact(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "<unprintable>".to_owned());
    if text.chars().count() > 80 {
        let mut shortened: String = text.chars().take(77).collect();
        shortened.push_str("...");
        shortened
    } else {
        text
    }
}
