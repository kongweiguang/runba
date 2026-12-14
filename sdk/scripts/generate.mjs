#!/usr/bin/env node
// @author kongweiguang
//
// 从 sdk/schema/v1/runba.schema.json 与 sdk/data/v1/*.json 生成 Rust 与 TypeScript 类型。
// 为什么手写生成器而不引入第三方 codegen：只支持本协议实际用到的 JSON Schema 子集，
// 任何未识别关键字都直接失败，避免“生成器悄悄忽略规则”。所有输出不含时间戳，
// 同一输入必须逐字节一致；--check 用于 CI/本地漂移检查。

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const sdkRoot = dirname(here);
const repoRoot = dirname(sdkRoot);
const checkOnly = process.argv.includes("--check");

const SCHEMA_FILE = join(sdkRoot, "schema", "v1", "runba.schema.json");
const PERMISSIONS_FILE = join(sdkRoot, "data", "v1", "permissions.json");
const METHODS_FILE = join(sdkRoot, "data", "v1", "host-methods.json");

const OUT_TS_TYPES = join(sdkRoot, "src", "generated", "types.ts");
const OUT_TS_CATALOGS = join(sdkRoot, "src", "generated", "catalogs.ts");
const OUT_TS_SCHEMA = join(sdkRoot, "src", "generated", "schema.ts");
const OUT_RS_DIR = join(repoRoot, "crates", "contracts", "src", "generated");
const OUT_RS_TYPES = join(OUT_RS_DIR, "types.rs");
const OUT_RS_CATALOGS = join(OUT_RS_DIR, "catalogs.rs");
const OUT_RS_SCHEMA = join(OUT_RS_DIR, "schema.rs");
const OUT_RS_MOD = join(OUT_RS_DIR, "mod.rs");

const SAFE_INTEGER = 9007199254740991;
const IDENT = /^[A-Z][A-Za-z0-9]*$/;
const KEYWORDS = new Set([
  "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
  "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
  "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe",
  "use", "where", "while", "abstract", "become", "box", "do", "final", "macro", "override", "priv",
  "try", "typeof", "unsized", "virtual", "yield",
]);

function fail(message) {
  throw new Error(message);
}

function readJson(path) {
  const text = readFileSync(path, "utf8").replace(/\r\n/g, "\n");
  try {
    return { value: JSON.parse(text), text };
  } catch (error) {
    fail(`${path}: invalid JSON: ${error.message}`);
  }
}

function stable(value) {
  if (Array.isArray(value)) return `[${value.map(stable).join(",")}]`;
  if (value && typeof value === "object") {
    return `{${Object.keys(value).sort().map((key) => `${JSON.stringify(key)}:${stable(value[key])}`).join(",")}}`;
  }
  return JSON.stringify(value);
}

function sha256(text) {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

function pascal(value) {
  const parts = String(value).split(/[^A-Za-z0-9]+/).filter(Boolean);
  const out = parts.map((part) => part.charAt(0).toUpperCase() + part.slice(1)).join("");
  if (!out) fail(`cannot make a PascalCase identifier from ${JSON.stringify(value)}`);
  return out;
}

function screaming(value) {
  return value
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1_$2")
    .toUpperCase();
}

function snake(value) {
  return value
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1_$2")
    .toLowerCase();
}

function camel(value) {
  return value.replace(/_([a-z0-9])/g, (_, ch) => ch.toUpperCase());
}

function rustField(value) {
  const name = snake(value);
  return KEYWORDS.has(name) ? `r#${name}` : name;
}

function tsDoc(text, indent = "") {
  if (text === undefined || text === null) return "";
  const lines = String(text).replace(/\r?\n/g, " ").trim();
  return lines ? `${indent}/** ${lines.replace(/\*\//g, "* /")} */\n` : "";
}

function rustDoc(text, indent = "") {
  if (text === undefined || text === null) return "";
  const lines = String(text).replace(/\r?\n/g, " ").trim();
  return lines ? `${indent}/// ${lines.replace(/[{}]/g, "")}\n` : "";
}

function rustRawString(text) {
  for (let count = 1; count <= 32; count += 1) {
    const hashes = "#".repeat(count);
    if (!text.includes(`"${hashes}`)) return `r${hashes}"${text}"${hashes}`;
  }
  fail("schema text contains every raw-string delimiter candidate");
}

// 生成的 Rust 必须与 `cargo fmt --check` 的结果一致；用项目 rustfmt 统一格式，
// 避免生成器自己实现一套排版规则。SDK 的 --check 也走同一路径，保证漂移检查
// 不会因为格式化差异误报或漏报。
function formatRust(content) {
  try {
    return execFileSync("rustfmt", ["--edition", "2024", "--emit", "stdout"], {
      input: content,
      encoding: "utf8",
    });
  } catch (error) {
    fail(`rustfmt is required to generate Rust contracts: ${error.message}`);
  }
}

// ---------------------------------------------------------------------------
// Schema subset validation
// ---------------------------------------------------------------------------

const ROOT_KEYS = new Set(["$schema", "$comment", "title", "description", "$defs"]);
const NODE_KEYS = new Set([
  "$comment", "title", "description", "$ref", "type", "const", "enum", "pattern",
  "minLength", "maxLength", "minimum", "maximum", "properties", "required",
  "additionalProperties", "items", "minItems", "maxItems", "uniqueItems",
  "maxProperties", "oneOf",
]);
const TYPES = new Set(["object", "array", "string", "integer", "boolean"]);

function isPlainObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function checkPattern(pattern, path) {
  if (typeof pattern !== "string" || pattern.length === 0) fail(`${path}: pattern must be a non-empty string`);
  try {
    new RegExp(pattern, "u");
  } catch (error) {
    fail(`${path}: pattern does not compile: ${error.message}`);
  }
  // Rust regex 与 JS RegExp 只在双方都支持的语法上一致；出现差异构造时直接拒绝。
  if (/\\[dDsSwW]/.test(pattern)) fail(`${path}: use explicit ASCII classes instead of \\d/\\s/\\w`);
  if (/\(\?<?[=!]/.test(pattern)) fail(`${path}: lookaround is not portable to Rust regex`);
  if (/\\[1-9]/.test(pattern)) fail(`${path}: backreferences are not portable to Rust regex`);
  if (/\\k</.test(pattern)) fail(`${path}: named backreferences are not portable to Rust regex`);
}

function checkNumber(value, path, label) {
  if (!Number.isInteger(value)) fail(`${path}: ${label} must be an integer`);
  if (Math.abs(value) > SAFE_INTEGER) fail(`${path}: ${label} exceeds the JavaScript-safe integer range`);
}

function checkStringRule(node, path, defRoot) {
  if (node.pattern !== undefined) {
    checkPattern(node.pattern, `${path}.pattern`);
    if (!defRoot) fail(`${path}: pattern is only supported on a $defs root`);
  }
  if (node.enum !== undefined) {
    if (!Array.isArray(node.enum) || node.enum.length === 0) fail(`${path}: enum must be a non-empty array`);
    if (node.enum.some((item) => typeof item !== "string")) fail(`${path}: enum values must be strings`);
    if (new Set(node.enum).size !== node.enum.length) fail(`${path}: enum values must be unique`);
  }
  if (node.maxLength !== undefined) checkNumber(node.maxLength, `${path}.maxLength`, "maxLength");
  if (node.minLength !== undefined) checkNumber(node.minLength, `${path}.minLength`, "minLength");
  if (node.maxLength !== undefined && node.minLength !== undefined && node.minLength > node.maxLength) {
    fail(`${path}: minLength exceeds maxLength`);
  }
  if (node.enum === undefined && node.const === undefined && node.maxLength === undefined) {
    fail(`${path}: string schemas must declare maxLength`);
  }
}

function taggedUnion(node, path) {
  const branches = node.oneOf;
  if (!Array.isArray(branches) || branches.length < 2) fail(`${path}: oneOf must have at least two branches`);
  const objectBranches = branches.map((branch, index) => {
    if (!isPlainObject(branch)) fail(`${path}.oneOf[${index}]: branch must be an object schema`);
    if (branch.type !== "object") fail(`${path}.oneOf[${index}]: oneOf branches must be objects`);
    if (branch.additionalProperties !== false) fail(`${path}.oneOf[${index}]: oneOf branches must be closed objects`);
    if (!isPlainObject(branch.properties)) fail(`${path}.oneOf[${index}]: oneOf branch needs properties`);
    return branch;
  });
  // 所有分支共享的 const 字符串属性中，只有一个且取值互异时才是稳定的判别字段。
  const first = objectBranches[0];
  const candidates = Object.keys(first.properties).filter((name) => {
    const property = first.properties[name];
    return isPlainObject(property) && typeof property.const === "string";
  });
  const uniqueCandidates = candidates.filter((name) => {
    return objectBranches.every((branch) => {
      const property = branch.properties[name];
      return isPlainObject(property) && typeof property.const === "string";
    });
  }).filter((name) => {
    const values = objectBranches.map((branch) => branch.properties[name].const);
    return new Set(values).size === values.length;
  });
  if (uniqueCandidates.length !== 1) fail(`${path}: oneOf needs exactly one unique const discriminator property`);
  const tag = uniqueCandidates[0];
  const values = objectBranches.map((branch) => {
    if (!branch.required.includes(tag)) fail(`${path}: every oneOf branch must require the discriminator ${tag}`);
    return branch.properties[tag].const;
  });
  return { branches: objectBranches, tag, values };
}

function walkSchema(node, path, defs, options = {}) {
  const { defRoot = false } = options;
  if (!isPlainObject(node)) fail(`${path}: schema must be an object`);
  for (const key of Object.keys(node)) {
    if (!NODE_KEYS.has(key)) fail(`${path}: unsupported keyword ${key}`);
  }
  if (node.description !== undefined && typeof node.description !== "string") fail(`${path}.description: must be a string`);
  if (node.title !== undefined && typeof node.title !== "string") fail(`${path}.title: must be a string`);
  if (node.$comment !== undefined && typeof node.$comment !== "string") fail(`${path}.$comment: must be a string`);

  if (node.$ref !== undefined) {
    if (typeof node.$ref !== "string" || !node.$ref.startsWith("#/$defs/")) {
      fail(`${path}.$ref: only local #/$defs references are supported`);
    }
    const target = node.$ref.slice("#/$defs/".length);
    if (!defs[target]) fail(`${path}.$ref: unknown definition ${target}`);
    const extraKeys = Object.keys(node).filter((key) => !["$ref", "description", "$comment", "title"].includes(key));
    if (extraKeys.length > 0) fail(`${path}: $ref cannot be combined with ${extraKeys.join(", ")}`);
    return;
  }

  if (node.oneOf !== undefined) {
    if (!defRoot) fail(`${path}: oneOf is only supported on a $defs root`);
    const union = taggedUnion(node, path);
    for (let index = 0; index < union.branches.length; index += 1) {
      walkSchema(union.branches[index], `${path}.oneOf[${index}]`, defs);
    }
    return;
  }

  const declaredType = node.type;
  const inferredType = typeof node.const === "string"
    ? "string"
    : typeof node.const === "number"
      ? "integer"
      : typeof node.const === "boolean"
        ? "boolean"
        : undefined;
  const type = declaredType ?? inferredType;
  if (node.const !== undefined) {
    if (typeof node.const === "string") {
      if (type !== "string") fail(`${path}: string const needs type string`);
    } else if (typeof node.const === "number") {
      if (type !== "integer" || !Number.isInteger(node.const)) fail(`${path}: number const needs integer type`);
      checkNumber(node.const, `${path}.const`, "const");
    } else if (typeof node.const !== "boolean") {
      fail(`${path}.const: unsupported const type`);
    }
  }
  if (!TYPES.has(type)) fail(`${path}: unsupported or missing type ${JSON.stringify(type)}`);

  if (type === "string") {
    checkStringRule(node, path, defRoot);
    if (node.minimum !== undefined || node.maximum !== undefined) fail(`${path}: integer bounds on string`);
    return;
  }
  if (type === "integer") {
    if (node.const !== undefined) return;
    if (node.minimum === undefined || node.maximum === undefined) fail(`${path}: integer schemas must declare minimum and maximum`);
    checkNumber(node.minimum, `${path}.minimum`, "minimum");
    checkNumber(node.maximum, `${path}.maximum`, "maximum");
    if (node.minimum > node.maximum) fail(`${path}: minimum exceeds maximum`);
    return;
  }
  if (type === "boolean") {
    if (node.const !== undefined && typeof node.const !== "boolean") fail(`${path}: boolean const expected`);
    return;
  }
  if (type === "array") {
    if (!isPlainObject(node.items)) fail(`${path}: array schemas must declare items`);
    if (node.maxItems === undefined) fail(`${path}: array schemas must declare maxItems`);
    checkNumber(node.maxItems, `${path}.maxItems`, "maxItems");
    if (node.minItems !== undefined) checkNumber(node.minItems, `${path}.minItems`, "minItems");
    if (node.minItems !== undefined && node.minItems > node.maxItems) fail(`${path}: minItems exceeds maxItems`);
    if (node.uniqueItems !== undefined && typeof node.uniqueItems !== "boolean") fail(`${path}: uniqueItems must be boolean`);
    walkSchema(node.items, `${path}.items`, defs);
    return;
  }
  if (type === "object") {
    if (typeof node.additionalProperties !== "boolean") fail(`${path}: object schemas must declare additionalProperties as a boolean`);
    if (node.additionalProperties) {
      if (node.maxProperties === undefined) fail(`${path}: open objects must declare maxProperties`);
      checkNumber(node.maxProperties, `${path}.maxProperties`, "maxProperties");
      if (node.properties !== undefined) fail(`${path}: open objects cannot declare properties`);
    } else if (node.properties !== undefined) {
      if (node.maxProperties !== undefined) {
        fail(`${path}: closed objects cannot declare maxProperties`);
      }
      if (!isPlainObject(node.properties)) fail(`${path}: properties must be an object`);
      if (!Array.isArray(node.required)) fail(`${path}: closed objects must declare required (possibly empty)`);
      const names = Object.keys(node.properties);
      for (const name of node.required) {
        if (typeof name !== "string" || !names.includes(name)) fail(`${path}: required ${JSON.stringify(name)} is not a property`);
      }
      if (new Set(node.required).size !== node.required.length) fail(`${path}: required contains duplicates`);
      for (const [name, property] of Object.entries(node.properties)) {
        if (!/^[A-Za-z][A-Za-z0-9]*$/.test(name)) fail(`${path}: property ${JSON.stringify(name)} must be camelCase ASCII`);
        walkSchema(property, `${path}.properties.${name}`, defs);
      }
    } else {
      fail(`${path}: closed objects must declare properties`);
    }
    return;
  }
  fail(`${path}: unhandled type ${type}`);
}

function validateSchema(document) {
  if (!isPlainObject(document)) fail("schema root must be an object");
  for (const key of Object.keys(document)) {
    if (!ROOT_KEYS.has(key)) fail(`schema root: unsupported keyword ${key}`);
  }
  if (document.$schema !== "https://json-schema.org/draft/2020-12/schema") {
    fail("schema root must declare JSON Schema 2020-12");
  }
  if (!isPlainObject(document.$defs)) fail("schema root must declare $defs");
  const defs = document.$defs;
  const names = Object.keys(defs);
  if (names.length === 0) fail("schema $defs is empty");
  for (const name of names) {
    if (!IDENT.test(name)) fail(`$defs name ${JSON.stringify(name)} must be PascalCase ASCII`);
    walkSchema(defs[name], `#/$defs/${name}`, defs, { defRoot: true });
  }
  const seen = new Set();
  for (const [name, schema] of Object.entries(defs)) {
    if (schema.oneOf) {
      const union = taggedUnion(schema, `#/$defs/${name}`);
      if (new Set(union.values).size !== union.values.length) fail(`${name}: discriminator values must be unique`);
    }
    if (seen.has(name)) fail(`duplicate definition ${name}`);
    seen.add(name);
  }
  return defs;
}

// ---------------------------------------------------------------------------
// Data catalogs
// ---------------------------------------------------------------------------

const HOST_VALUE_TYPES = new Map([
  ["string", "String"],
  ["text", "Text"],
  ["integer", "Integer"],
  ["boolean", "Boolean"],
  ["null", "Null"],
  ["string|null", "StringOrNull"],
  ["string[]", "StringList"],
  ["uuid", "Uuid"],
  ["context", "Context"],
  ["base64", "Base64"],
  ["sha256", "Sha256"],
  ["resource-handle", "ResourceHandle"],
  ["resource-handles", "ResourceHandles"],
]);

function validateData(defs, permissionsDocument, methodsDocument) {
  if (permissionsDocument.schemaVersion !== 1) fail("permissions.json: schemaVersion must be 1");
  if (!Array.isArray(permissionsDocument.permissions) || permissionsDocument.permissions.length === 0) {
    fail("permissions.json: permissions must be a non-empty array");
  }
  const permissionNames = new Set();
  const grants = new Set(defs.PermissionGrant.enum);
  const mediations = new Set(defs.PermissionMediation.enum);
  for (const entry of permissionsDocument.permissions) {
    if (!isPlainObject(entry)) fail("permissions.json: entry must be an object");
    if (typeof entry.name !== "string" || !/^[a-z][a-z0-9]*(?:\.[a-z][a-z0-9-]*)*$/.test(entry.name)) {
      fail(`permissions.json: invalid base name ${JSON.stringify(entry.name)}`);
    }
    if (permissionNames.has(entry.name)) fail(`permissions.json: duplicate ${entry.name}`);
    permissionNames.add(entry.name);
    if (!grants.has(entry.grant)) fail(`permissions.json: ${entry.name} has unknown grant`);
    if (!mediations.has(entry.mediation)) fail(`permissions.json: ${entry.name} has unknown mediation`);
    if (typeof entry.description !== "string" || entry.description.length === 0 || entry.description.length > 240) {
      fail(`permissions.json: ${entry.name} needs a description of 1..240 chars`);
    }
  }

  if (methodsDocument.schemaVersion !== 1) fail("host-methods.json: schemaVersion must be 1");
  if (!Array.isArray(methodsDocument.methods)) fail("host-methods.json: methods must be an array");
  const methodNames = new Set(defs.HostMethod.enum);
  const policies = new Map();
  for (const entry of methodsDocument.methods) {
    if (!isPlainObject(entry)) fail("host-methods.json: entry must be an object");
    if (typeof entry.method !== "string" || !methodNames.has(entry.method)) {
      fail(`host-methods.json: unknown method ${JSON.stringify(entry.method)}`);
    }
    if (policies.has(entry.method)) fail(`host-methods.json: duplicate method ${entry.method}`);
    if (entry.permission !== null && !permissionNames.has(entry.permission)) {
      fail(`host-methods.json: ${entry.method} references unknown permission ${JSON.stringify(entry.permission)}`);
    }
    if (!isPlainObject(entry.args) || !isPlainObject(entry.result)) fail(`host-methods.json: ${entry.method} needs args/result objects`);
    const optional = entry.optional ?? [];
    if (!Array.isArray(optional) || optional.some((name) => typeof name !== "string")) {
      fail(`host-methods.json: ${entry.method} optional must be an array of strings`);
    }
    for (const name of optional) {
      if (!Object.hasOwn(entry.args, name)) fail(`host-methods.json: ${entry.method} optional ${name} is not an argument`);
    }
    for (const [name, type] of Object.entries(entry.args)) {
      if (!/^[a-z][A-Za-z0-9]{0,31}$/.test(name)) fail(`host-methods.json: ${entry.method} arg ${name} is not camelCase`);
      if (!HOST_VALUE_TYPES.has(type)) fail(`host-methods.json: ${entry.method}.${name} has unknown type ${type}`);
    }
    for (const [name, type] of Object.entries(entry.result)) {
      if (!/^[a-z][A-Za-z0-9]{0,31}$/.test(name)) fail(`host-methods.json: ${entry.method} result ${name} is not camelCase`);
      if (!HOST_VALUE_TYPES.has(type)) fail(`host-methods.json: ${entry.method}.result.${name} has unknown type ${type}`);
    }
    if (Object.keys(entry.args).length > 16 || Object.keys(entry.result).length > 16) fail(`host-methods.json: ${entry.method} exceeds 16 fields`);
    policies.set(entry.method, entry);
  }
  if (policies.size !== methodNames.size) {
    const missing = [...methodNames].filter((method) => !policies.has(method));
    fail(`host-methods.json: missing policies for ${missing.join(", ")}`);
  }
  return { permissionNames, permissionEntries: permissionsDocument.permissions, methodEntries: methodsDocument.methods, policies };
}

// ---------------------------------------------------------------------------
// Type generation
// ---------------------------------------------------------------------------

function defKind(schema) {
  if (schema.oneOf) return "union";
  if (schema.type === "object") return "object";
  if (schema.type === "string" && schema.enum) return "enum";
  if (schema.type === "string" && schema.pattern) return "newtype";
  if (schema.type === "integer" && schema.const !== undefined) return "alias";
  fail(`definition cannot be generated: ${JSON.stringify(schema).slice(0, 120)}`);
}

function rustInteger(min, max) {
  if (min >= 0) {
    if (max <= 65535) return "u16";
    if (max <= 4294967295) return "u32";
    return "u64";
  }
  if (min >= -2147483648 && max <= 2147483647) return "i32";
  return "i64";
}

function createGenerator(defs) {
  const extraEnums = new Map();

  function enumNameFor(owner, field) {
    return `${owner}${pascal(field)}`;
  }

  function addEnum(name, values, description) {
    if (defs[name]) {
      const def = defs[name];
      if (!def.enum || stable(def.enum) !== stable(values)) {
        fail(`generated enum ${name} collides with a schema definition`);
      }
      return name;
    }
    const existing = extraEnums.get(name);
    if (existing) {
      if (stable(existing.values) !== stable(values)) fail(`generated enum ${name} has conflicting values`);
      return name;
    }
    extraEnums.set(name, { values, description: description ?? "" });
    return name;
  }

  function typeExpr(schema, owner, field) {
    if (schema.$ref) {
      const name = schema.$ref.slice("#/$defs/".length);
      return { ts: name, rust: name };
    }
    if (schema.oneOf) fail(`${owner}.${field}: inline oneOf is not supported; use a $defs reference`);
    if (schema.type === undefined && schema.const !== undefined) {
      const inferred = typeof schema.const === "string"
        ? "string"
        : typeof schema.const === "number"
          ? "integer"
          : "boolean";
      return typeExpr({ ...schema, type: inferred }, owner, field);
    }
    if (schema.type === "string") {
      if (schema.const !== undefined) {
        const name = addEnum(enumNameFor(owner, field), [schema.const], schema.description);
        return { ts: JSON.stringify(schema.const), rust: name };
      }
      if (schema.enum) {
        const name = addEnum(enumNameFor(owner, field), schema.enum, schema.description);
        return { ts: schema.enum.map((value) => JSON.stringify(value)).join(" | "), rust: name };
      }
      if (schema.pattern) fail(`${owner}.${field}: inline pattern is not supported; use a $defs reference`);
      return { ts: "string", rust: "String" };
    }
    if (schema.type === "integer") {
      if (schema.const !== undefined) {
        const rust = rustInteger(schema.const, schema.const);
        return { ts: String(schema.const), rust };
      }
      return { ts: "number", rust: rustInteger(schema.minimum, schema.maximum) };
    }
    if (schema.type === "boolean") {
      if (schema.const !== undefined) return { ts: String(schema.const), rust: "bool" };
      return { ts: "boolean", rust: "bool" };
    }
    if (schema.type === "array") {
      const item = typeExpr(schema.items, owner, `${field}Item`);
      return { ts: `${item.ts}[]`, rust: `Vec<${item.rust}>` };
    }
    if (schema.type === "object") {
      if (schema.additionalProperties === true) {
        return { ts: "Record<string, unknown>", rust: "BTreeMap<String, serde_json::Value>" };
      }
      fail(`${owner}.${field}: inline closed objects are not supported; use a $defs reference`);
    }
    fail(`${owner}.${field}: unsupported schema`);
  }

  function fieldInfo(schema, owner, field, required) {
    const type = typeExpr(schema, owner, field);
    return {
      name: field,
      rustName: rustField(field),
      tsType: type.ts,
      rustType: type.rust,
      required,
      description: schema.description ?? "",
    };
  }

  function objectFields(schema, owner) {
    const required = new Set(schema.required);
    return Object.entries(schema.properties ?? {}).map(([name, property]) =>
      fieldInfo(property, owner, name, required.has(name)),
    );
  }

  function unionInfo(name, schema) {
    const union = taggedUnion(schema, `#/$defs/${name}`);
    const tagEnum = addEnum(enumNameFor(name, union.tag), union.values, schema.description);
    const byName = new Map();
    for (const branch of union.branches) {
      for (const [field, property] of Object.entries(branch.properties)) {
        if (field === union.tag) continue;
        const expr = typeExpr(property, name, field);
        if (!byName.has(field)) {
          byName.set(field, { schema: property, expr, requiredIn: 0, presentIn: 0 });
        }
        const entry = byName.get(field);
        if (stable(entry.expr) !== stable(expr)) {
          fail(`${name}.${field}: oneOf branches declare conflicting generated types`);
        }
        entry.presentIn += 1;
        if (branch.required.includes(field)) entry.requiredIn += 1;
      }
    }
    const fields = [];
    for (const [field, entry] of [...byName.entries()].sort(([a], [b]) => a.localeCompare(b))) {
      const required = entry.presentIn === union.branches.length && entry.requiredIn === union.branches.length;
      fields.push(fieldInfo(entry.schema, name, field, required));
    }
    return { union, tagEnum, fields };
  }

  function emitRustEnum(name, values, description) {
    const variants = values.map((value) => ({ value, variant: pascal(value) }));
    if (new Set(variants.map((item) => item.variant)).size !== variants.length) {
      fail(`${name}: enum values collide after PascalCase conversion`);
    }
    let out = "";
    out += rustDoc(description);
    out += "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]\n";
    out += `pub enum ${name} {\n`;
    for (const item of variants) {
      out += `    #[serde(rename = ${JSON.stringify(item.value)})]\n`;
      out += `    ${item.variant},\n`;
    }
    out += "}\n\n";
    out += `impl ${name} {\n`;
    out += `    pub const ALL: &[Self] = &[${variants.map((item) => `Self::${item.variant}`).join(", ")}];\n\n`;
    out += "    pub fn as_str(self) -> &'static str {\n";
    out += "        match self {\n";
    for (const item of variants) out += `            Self::${item.variant} => ${JSON.stringify(item.value)},\n`;
    out += "        }\n    }\n}\n";
    return out;
  }

  function emitTsEnum(name, values, description) {
    let out = "";
    out += tsDoc(description);
    out += `export type ${name} = ${values.map((value) => JSON.stringify(value)).join(" | ")};\n`;
    out += `export const ${screaming(name)}_VALUES: readonly ${name}[] = [${values.map((value) => JSON.stringify(value)).join(", ")}];\n`;
    return out;
  }

  function emitRustNewtype(name, schema) {
    let out = "";
    out += rustDoc(schema.description);
    out += "#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]\n";
    out += "#[serde(transparent)]\n";
    out += `pub struct ${name}(pub String);\n\n`;
    out += `impl ${name} {\n`;
    out += "    pub fn as_str(&self) -> &str {\n        &self.0\n    }\n}\n\n";
    out += `impl std::fmt::Display for ${name} {\n`;
    out += "    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n";
    out += "        formatter.write_str(&self.0)\n    }\n}\n";
    return out;
  }

  function emitRustStruct(name, fields, description) {
    let out = "";
    out += rustDoc(description);
    out += "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]\n";
    out += "#[serde(rename_all = \"camelCase\", deny_unknown_fields)]\n";
    out += `pub struct ${name} {\n`;
    for (const field of fields) {
      if (field.description) out += rustDoc(field.description, "    ");
      const rustName = field.rustName;
      const rawName = rustName.startsWith("r#") ? rustName.slice(2) : rustName;
      if (camel(rawName) !== field.name) out += `    #[serde(rename = ${JSON.stringify(field.name)})]\n`;
      if (!field.required) out += "    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n";
      const type = field.required ? field.rustType : `Option<${field.rustType}>`;
      out += `    pub ${rustName}: ${type},\n`;
    }
    out += "}\n";
    return out;
  }

  function emitTsObject(name, fields, description) {
    let out = "";
    out += tsDoc(description);
    out += `export interface ${name} {\n`;
    for (const field of fields) {
      if (field.description) out += tsDoc(field.description, "  ");
      out += `  ${field.name}${field.required ? "" : "?"}: ${field.tsType};\n`;
    }
    out += "}\n";
    return out;
  }

  function emitTsUnion(name, union, description) {
    const branches = union.branches.map((branch) => {
      const required = new Set(branch.required);
      const fields = [];
      fields.push(`${union.tag}: ${JSON.stringify(branch.properties[union.tag].const)};`);
      for (const [field, property] of Object.entries(branch.properties)) {
        if (field === union.tag) continue;
        const type = typeExpr(property, name, field);
        fields.push(`${field}${required.has(field) ? "" : "?"}: ${type.ts};`);
      }
      return `  | {\n${fields.map((line) => `      ${line}`).join("\n")}\n    }`;
    });
    return `${tsDoc(description)}export type ${name} =\n${branches.join("\n")};\n`;
  }

  function rustPatternConstants() {
    let out = "";
    for (const [name, schema] of Object.entries(defs).sort(([a], [b]) => a.localeCompare(b))) {
      if (schema.type === "string" && schema.pattern) {
        out += `pub const ${screaming(name)}_PATTERN: &str = ${JSON.stringify(schema.pattern)};\n`;
      }
    }
    return out;
  }

  function tsPatternConstants() {
    let out = "";
    for (const [name, schema] of Object.entries(defs).sort(([a], [b]) => a.localeCompare(b))) {
      if (schema.type === "string" && schema.pattern) {
        out += `export const ${screaming(name)}_PATTERN = ${JSON.stringify(schema.pattern)};\n`;
      }
    }
    return out;
  }

  function generateRust() {
    let out = "use serde::{Deserialize, Serialize};\nuse std::collections::BTreeMap;\n\n";
    out += rustPatternConstants();
    out += "\n";
    for (const [name, schema] of Object.entries(defs).sort(([a], [b]) => a.localeCompare(b))) {
      const kind = defKind(schema);
      if (kind === "enum") out += `${emitRustEnum(name, schema.enum, schema.description)}\n\n`;
      if (kind === "newtype") out += `${emitRustNewtype(name, schema)}\n\n`;
      if (kind === "alias") out += `${rustDoc(schema.description)}pub type ${name} = ${rustInteger(schema.const, schema.const)};\n\n`;
      if (kind === "object") out += `${emitRustStruct(name, objectFields(schema, name), schema.description)}\n\n`;
      if (kind === "union") {
        const info = unionInfo(name, schema);
        const tagField = {
          name: info.union.tag,
          rustName: rustField(info.union.tag),
          tsType: info.tagEnum,
          rustType: info.tagEnum,
          required: true,
          description: "",
        };
        out += `${emitRustStruct(name, [tagField, ...info.fields], schema.description)}\n\n`;
      }
    }
    for (const [name, entry] of [...extraEnums.entries()].sort(([a], [b]) => a.localeCompare(b))) {
      out += `${emitRustEnum(name, entry.values, entry.description)}\n\n`;
    }
    return out.trimEnd() + "\n";
  }

  function generateTs() {
    let out = "";
    for (const [name, schema] of Object.entries(defs).sort(([a], [b]) => a.localeCompare(b))) {
      const kind = defKind(schema);
      if (kind === "enum") out += `${emitTsEnum(name, schema.enum, schema.description)}\n`;
      if (kind === "newtype") out += `${tsDoc(schema.description)}export type ${name} = string;\n`;
      if (kind === "alias") out += `${tsDoc(schema.description)}export type ${name} = ${schema.const};\n`;
      if (kind === "object") out += `${emitTsObject(name, objectFields(schema, name), schema.description)}\n`;
      if (kind === "union") out += `${emitTsUnion(name, unionInfo(name, schema).union, schema.description)}\n`;
    }
    for (const [name, entry] of [...extraEnums.entries()].sort(([a], [b]) => a.localeCompare(b))) {
      out += `${emitTsEnum(name, entry.values, entry.description)}\n`;
    }
    out += `\n${tsPatternConstants()}`;
    return out.trimEnd() + "\n";
  }

  return { generateRust, generateTs };
}

// ---------------------------------------------------------------------------
// Catalogs
// ---------------------------------------------------------------------------

function emitRustCatalogs(data) {
  const valueTypeVariants = [...HOST_VALUE_TYPES.entries()].map(([value, variant]) => ({ value, variant }));
  let out = "use crate::generated::types::{HostMethod, PermissionGrant, PermissionMediation};\n\n";
  out += "/// 宿主调用参数的允许值类型；具体字段规则来自 host-methods.json。\n";
  out += "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]\n";
  out += "pub enum HostValueType {\n";
  for (const item of valueTypeVariants) out += `    ${item.variant},\n`;
  out += "}\n\n";
  out += "impl HostValueType {\n";
  out += "    pub fn as_str(self) -> &'static str {\n        match self {\n";
  for (const item of valueTypeVariants) out += `            Self::${item.variant} => ${JSON.stringify(item.value)},\n`;
  out += "        }\n    }\n}\n\n";
  out += "/// 权限在安装或首次使用时的确认策略，以及执行位置。\n";
  out += "pub struct PermissionPolicy {\n";
  out += "    pub name: &'static str,\n";
  out += "    pub grant: PermissionGrant,\n";
  out += "    pub mediation: PermissionMediation,\n";
  out += "    pub description: &'static str,\n";
  out += "}\n\n";
  out += "pub const PERMISSION_POLICIES: &[PermissionPolicy] = &[\n";
  for (const entry of data.permissionEntries) {
    out += `    PermissionPolicy { name: ${JSON.stringify(entry.name)}, grant: PermissionGrant::${pascal(entry.grant)}, mediation: PermissionMediation::${pascal(entry.mediation)}, description: ${JSON.stringify(entry.description)} },\n`;
  }
  out += "];\n\n";
  out += "pub struct HostField {\n    pub name: &'static str,\n    pub ty: HostValueType,\n}\n\n";
  out += "pub struct HostMethodPolicy {\n";
  out += "    pub method: HostMethod,\n";
  out += "    pub permission: Option<&'static str>,\n";
  out += "    pub args: &'static [HostField],\n";
  out += "    pub optional: &'static [&'static str],\n";
  out += "    pub result: &'static [HostField],\n";
  out += "}\n\n";
  out += "pub const HOST_METHOD_POLICIES: &[HostMethodPolicy] = &[\n";
  for (const entry of data.methodEntries) {
    const args = Object.entries(entry.args).map(([name, type]) => `HostField { name: ${JSON.stringify(name)}, ty: HostValueType::${HOST_VALUE_TYPES.get(type)} }`).join(", ");
    const result = Object.entries(entry.result).map(([name, type]) => `HostField { name: ${JSON.stringify(name)}, ty: HostValueType::${HOST_VALUE_TYPES.get(type)} }`).join(", ");
    const optional = (entry.optional ?? []).map((name) => JSON.stringify(name)).join(", ");
    out += `    HostMethodPolicy { method: HostMethod::${pascal(entry.method)}, permission: ${entry.permission === null ? "None" : `Some(${JSON.stringify(entry.permission)})`}, args: &[${args}], optional: &[${optional}], result: &[${result}] },\n`;
  }
  out += "];\n\n";
  out += "pub fn permission_policy(name: &str) -> Option<&'static PermissionPolicy> {\n";
  out += "    PERMISSION_POLICIES.iter().find(|policy| policy.name == name)\n}\n\n";
  out += "pub fn host_method_policy(method: HostMethod) -> Option<&'static HostMethodPolicy> {\n";
  out += "    HOST_METHOD_POLICIES.iter().find(|policy| policy.method == method)\n}\n";
  return out;
}

function emitTsCatalogs(data) {
  let out = "import type { HostMethod, PermissionGrant, PermissionMediation } from \"./types.ts\";\n\n";
  out += "export type HostValueType = \"string\" | \"text\" | \"integer\" | \"boolean\" | \"null\" | \"string|null\" | \"string[]\" | \"uuid\" | \"context\" | \"base64\" | \"sha256\" | \"resource-handle\" | \"resource-handles\";\n\n";
  out += "export interface PermissionPolicy {\n";
  out += "  readonly name: string;\n  readonly grant: PermissionGrant;\n  readonly mediation: PermissionMediation;\n  readonly description: string;\n}\n\n";
  out += "export const PERMISSION_POLICIES = [\n";
  for (const entry of data.permissionEntries) {
    out += `  { name: ${JSON.stringify(entry.name)}, grant: ${JSON.stringify(entry.grant)}, mediation: ${JSON.stringify(entry.mediation)}, description: ${JSON.stringify(entry.description)} },\n`;
  }
  out += "] as const satisfies readonly PermissionPolicy[];\n\n";
  out += "export interface HostMethodPolicy {\n";
  out += "  readonly method: HostMethod;\n";
  out += "  readonly permission: string | null;\n";
  out += "  readonly args: Readonly<Record<string, HostValueType>>;\n";
  out += "  readonly optional: readonly string[];\n";
  out += "  readonly result: Readonly<Record<string, HostValueType>>;\n}\n\n";
  out += "export const HOST_METHOD_POLICIES = [\n";
  for (const entry of data.methodEntries) {
    const args = Object.entries(entry.args).map(([name, type]) => `${JSON.stringify(name)}: ${JSON.stringify(type)}`).join(", ");
    const result = Object.entries(entry.result).map(([name, type]) => `${JSON.stringify(name)}: ${JSON.stringify(type)}`).join(", ");
    const optional = (entry.optional ?? []).map((name) => JSON.stringify(name)).join(", ");
    out += `  { method: ${JSON.stringify(entry.method)}, permission: ${entry.permission === null ? "null" : JSON.stringify(entry.permission)}, args: { ${args} }, optional: [${optional}], result: { ${result} } },\n`;
  }
  out += "] as const satisfies readonly HostMethodPolicy[];\n\n";
  out += "export function permissionPolicy(name: string): PermissionPolicy | undefined {\n";
  out += "  return PERMISSION_POLICIES.find((policy) => policy.name === name);\n}\n\n";
  out += "export function hostMethodPolicy(method: HostMethod): HostMethodPolicy | undefined {\n";
  out += "  return HOST_METHOD_POLICIES.find((policy) => policy.method === method);\n}\n";
  return out;
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

const schemaFile = readJson(SCHEMA_FILE);
const schemaText = schemaFile.text;
const schema = schemaFile.value;
const defs = validateSchema(schema);
const permissionsFile = readJson(PERMISSIONS_FILE);
const methodsFile = readJson(METHODS_FILE);
const data = validateData(defs, permissionsFile.value, methodsFile.value);

const generator = createGenerator(defs);
const rustTypes = generator.generateRust();
const tsTypes = generator.generateTs();
const schemaDigest = sha256(schemaText);
const dataDigest = sha256(
  [
    `permissions.json\n${permissionsFile.text}`,
    `host-methods.json\n${methodsFile.text}`,
  ].join("\n---\n"),
);

const header = (source) =>
  `// @generated by sdk/scripts/generate.mjs from ${source}. DO NOT EDIT.\n// Run: cd sdk && npm run generate\n\n`;

const tsSchema = `${header("sdk/schema/v1/runba.schema.json")}export const SCHEMA_DIGEST = ${JSON.stringify(schemaDigest)};\nexport const SCHEMA_VERSION = 1;\n\n/** 原样嵌入的 JSON Schema，供运行时校验器解释；禁止手改。 */\nexport const SCHEMA_DOCUMENT: unknown = ${JSON.stringify(schema, null, 2)};\n`;

const rustSchema = `${header("sdk/schema/v1/runba.schema.json")}pub const SCHEMA_DIGEST: &str = ${JSON.stringify(schemaDigest)};\npub const SCHEMA_VERSION: u32 = 1;\n\npub const SCHEMA_JSON: &str = ${rustRawString(schemaText)};\n`;

const rustCatalogs = `${header("sdk/data/v1/permissions.json and host-methods.json")}pub const DATA_DIGEST: &str = ${JSON.stringify(dataDigest)};\n\n${emitRustCatalogs(data)}`;
const tsCatalogs = `${header("sdk/data/v1/permissions.json and host-methods.json")}export const DATA_DIGEST = ${JSON.stringify(dataDigest)};\n\n${emitTsCatalogs(data)}`;

const rustMod = `${header("sdk/schema/v1/runba.schema.json")}pub mod catalogs;\npub mod schema;\npub mod types;\n\npub use catalogs::*;\npub use schema::{SCHEMA_DIGEST, SCHEMA_JSON, SCHEMA_VERSION};\npub use types::*;\n`;

const outputs = [
  [OUT_TS_TYPES, `${header("sdk/schema/v1/runba.schema.json")}${tsTypes}`],
  [OUT_TS_CATALOGS, tsCatalogs],
  [OUT_TS_SCHEMA, tsSchema],
  [OUT_RS_TYPES, `${header("sdk/schema/v1/runba.schema.json")}${rustTypes}`],
  [OUT_RS_CATALOGS, rustCatalogs],
  [OUT_RS_SCHEMA, rustSchema],
  [OUT_RS_MOD, rustMod],
];

let drift = false;
for (const [path, content] of outputs) {
  const formatted = path.endsWith(".rs") ? formatRust(content) : content;
  const normalized = formatted.replace(/\r\n/g, "\n");
  mkdirSync(dirname(path), { recursive: true });
  if (checkOnly) {
    if (!existsSync(path)) {
      console.error(`missing generated file: ${path}`);
      drift = true;
      continue;
    }
    const existing = readFileSync(path, "utf8").replace(/\r\n/g, "\n");
    if (existing !== normalized) {
      console.error(`generated file is stale: ${path}`);
      drift = true;
    }
  } else {
    writeFileSync(path, normalized, "utf8");
  }
}

if (checkOnly && drift) process.exitCode = 1;
if (!checkOnly) {
  console.log(`generated ${outputs.length} files (schema ${schemaDigest.slice(0, 12)}, data ${dataDigest.slice(0, 12)})`);
}
