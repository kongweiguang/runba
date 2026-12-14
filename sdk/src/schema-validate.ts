// @author kongweiguang

//! 直接解释 `sdk/schema/v1/runba.schema.json` 的运行时结构校验。
//!
//! 运行时使用生成器嵌入的 schema，而不是再手写一份字段表；Rust 与 TypeScript
//! 因此对类型、必填、未知字段、枚举、长度、范围、正则和 oneOf 判别保持一致。

import { SCHEMA_DOCUMENT } from "./generated/schema.ts";
import { issue, type IssueCode, type ValidationIssue } from "./issue.ts";

type SchemaNode = Record<string, unknown>;

interface SchemaDocument {
  readonly $defs: Record<string, SchemaNode>;
}

const DOCUMENT = SCHEMA_DOCUMENT as SchemaDocument;
const MAX_DEPTH = 64;
const patternCache = new Map<string, RegExp>();

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asSchema(value: unknown): SchemaNode | undefined {
  return isPlainObject(value) ? value : undefined;
}

function fieldPath(path: string, name: string): string {
  return `${path}.${name}`;
}

function indexPath(path: string, index: number): string {
  return `${path}[${index}]`;
}

function push(issues: ValidationIssue[], code: IssueCode, path: string, message: string): void {
  if (issues.length >= 128) return;
  issues.push(issue(code, path, message));
}

function compact(value: unknown): string {
  let text: string;
  try {
    text = JSON.stringify(value) ?? String(value);
  } catch {
    text = String(value);
  }
  const characters = [...text];
  return characters.length > 80 ? `${characters.slice(0, 77).join("")}...` : text;
}

export function validateShape(name: string, input: unknown): ValidationIssue[] {
  const schema = DOCUMENT.$defs[name];
  if (!schema) {
    return [issue("invalid-schema", "$", `unknown embedded schema ${name}`)];
  }
  const issues: ValidationIssue[] = [];
  validateNode(schema, input, "$", 0, issues);
  return issues;
}

function validateNode(
  node: SchemaNode,
  value: unknown,
  path: string,
  depth: number,
  issues: ValidationIssue[],
): void {
  if (depth > MAX_DEPTH) {
    push(issues, "invalid-schema", path, "schema recursion limit exceeded");
    return;
  }

  const reference = node.$ref;
  if (typeof reference === "string") {
    const target = reference.startsWith("#/$defs/") ? reference.slice("#/$defs/".length) : "";
    const targetSchema = DOCUMENT.$defs[target];
    if (!targetSchema) {
      push(issues, "invalid-schema", path, `unknown schema reference ${reference}`);
      return;
    }
    validateNode(targetSchema, value, path, depth + 1, issues);
    return;
  }

  const oneOf = node.oneOf;
  if (Array.isArray(oneOf)) {
    validateUnion(oneOf, value, path, depth, issues);
    return;
  }

  if (Object.hasOwn(node, "const")) {
    const expected = node.const;
    if (value !== expected) {
      push(issues, "invalid-const", path, `expected constant ${compact(expected)}, got ${compact(value)}`);
      return;
    }
  }

  const enumValues = node.enum;
  if (Array.isArray(enumValues)) {
    const matched = typeof value === "string" && enumValues.includes(value);
    if (!matched) {
      push(issues, "invalid-enum", path, `expected one of ${JSON.stringify(enumValues)}`);
    }
    return;
  }

  const kind = node.type;
  if (kind === undefined && Object.hasOwn(node, "const")) {
    return;
  }
  switch (kind) {
    case "string":
      validateString(node, value, path, issues);
      return;
    case "integer":
      validateInteger(node, value, path, issues);
      return;
    case "boolean":
      if (typeof value !== "boolean") {
        invalidType(path, "boolean", value, issues);
      }
      return;
    case "array":
      validateArray(node, value, path, depth, issues);
      return;
    case "object":
      validateObject(node, value, path, depth, issues);
      return;
    default:
      push(issues, "invalid-schema", path, `unsupported type ${String(kind)}`);
  }
}

function validateString(
  schema: SchemaNode,
  value: unknown,
  path: string,
  issues: ValidationIssue[],
): void {
  if (typeof value !== "string") {
    invalidType(path, "string", value, issues);
    return;
  }
  const length = [...value].length;
  const min = schema.minLength;
  const max = schema.maxLength;
  if (typeof min === "number" && length < min) {
    push(issues, "invalid-range", path, `string is shorter than ${min}`);
  }
  if (typeof max === "number" && length > max) {
    push(issues, "invalid-range", path, `string is longer than ${max}`);
  }
  const pattern = schema.pattern;
  if (typeof pattern === "string") {
    const regex = compiled(pattern);
    if (!regex) {
      push(issues, "invalid-schema", path, `pattern ${pattern} does not compile`);
    } else if (!regex.test(value)) {
      push(issues, "invalid-format", path, `string does not match ${pattern}`);
    }
  }
}

function compiled(pattern: string): RegExp | null {
  const cached = patternCache.get(pattern);
  if (cached) return cached;
  try {
    const regex = new RegExp(pattern, "u");
    patternCache.set(pattern, regex);
    return regex;
  } catch {
    return null;
  }
}

function validateInteger(
  schema: SchemaNode,
  value: unknown,
  path: string,
  issues: ValidationIssue[],
): void {
  if (typeof value !== "number" || !Number.isInteger(value)) {
    invalidType(path, "integer", value, issues);
    return;
  }
  if (!Number.isSafeInteger(value)) {
    push(issues, "invalid-range", path, "integer exceeds the JavaScript-safe range");
    return;
  }
  const min = schema.minimum;
  const max = schema.maximum;
  if (typeof min === "number" && value < min) {
    push(issues, "invalid-range", path, `integer is below ${min}`);
  }
  if (typeof max === "number" && value > max) {
    push(issues, "invalid-range", path, `integer is above ${max}`);
  }
}

function validateArray(
  schema: SchemaNode,
  value: unknown,
  path: string,
  depth: number,
  issues: ValidationIssue[],
): void {
  if (!Array.isArray(value)) {
    invalidType(path, "array", value, issues);
    return;
  }
  const min = schema.minItems;
  const max = schema.maxItems;
  if (typeof min === "number" && value.length < min) {
    push(issues, "invalid-range", path, `array has fewer than ${min} items`);
  }
  if (typeof max === "number" && value.length > max) {
    push(issues, "invalid-range", path, `array has more than ${max} items`);
  }
  if (schema.uniqueItems === true) {
    for (let index = 0; index < value.length; index += 1) {
      for (let previous = 0; previous < index; previous += 1) {
        if (deepEqual(value[previous], value[index])) {
          push(
            issues,
            "duplicate-value",
            indexPath(path, index),
            `array items ${previous} and ${index} are identical`,
          );
          break;
        }
      }
    }
  }
  const items = asSchema(schema.items);
  if (items) {
    for (let index = 0; index < value.length; index += 1) {
      validateNode(items, value[index], indexPath(path, index), depth + 1, issues);
    }
  }
}

function validateObject(
  schema: SchemaNode,
  value: unknown,
  path: string,
  depth: number,
  issues: ValidationIssue[],
): void {
  if (!isPlainObject(value)) {
    invalidType(path, "object", value, issues);
    return;
  }
  const maxProperties = schema.maxProperties;
  if (typeof maxProperties === "number" && Object.keys(value).length > maxProperties) {
    push(issues, "invalid-range", path, `object has more than ${maxProperties} properties`);
  }
  if (schema.additionalProperties === true) {
    return;
  }
  const properties = isPlainObject(schema.properties) ? schema.properties : undefined;
  if (properties) {
    for (const [name, propertySchema] of Object.entries(properties)) {
      if (Object.hasOwn(value, name)) {
        const child = asSchema(propertySchema);
        if (child) {
          validateNode(child, value[name], fieldPath(path, name), depth + 1, issues);
        }
      }
    }
    for (const [name, property] of Object.entries(value)) {
      if (!Object.hasOwn(properties, name)) {
        push(
          issues,
          "unknown-field",
          fieldPath(path, name),
          `unknown field ${name} with value ${compact(property)}`,
        );
      }
    }
  }
  const required = schema.required;
  if (Array.isArray(required)) {
    for (const name of required) {
      if (typeof name === "string" && !Object.hasOwn(value, name)) {
        push(issues, "missing-field", fieldPath(path, name), `missing required field ${name}`);
      }
    }
  }
}

function validateUnion(
  branches: unknown[],
  value: unknown,
  path: string,
  depth: number,
  issues: ValidationIssue[],
): void {
  const tag = unionTag(branches);
  if (!tag) {
    push(issues, "invalid-schema", path, "oneOf has no unique const discriminator");
    return;
  }
  if (!isPlainObject(value)) {
    invalidType(path, "object", value, issues);
    return;
  }
  const tagPath = fieldPath(path, tag.name);
  if (!Object.hasOwn(value, tag.name)) {
    push(issues, "missing-field", tagPath, `missing discriminator ${tag.name}`);
    return;
  }
  const tagValue = value[tag.name];
  if (typeof tagValue !== "string") {
    invalidType(tagPath, "string", tagValue, issues);
    return;
  }
  const index = tag.values.indexOf(tagValue);
  if (index < 0) {
    push(issues, "invalid-enum", tagPath, `expected one of ${tag.values.join(", ")}`);
    return;
  }
  const branch = asSchema(branches[index]);
  if (!branch) {
    push(issues, "invalid-schema", path, "oneOf branch is not an object schema");
    return;
  }
  validateNode(branch, value, path, depth + 1, issues);
}

interface UnionTag {
  readonly name: string;
  readonly values: string[];
}

function unionTag(branches: readonly unknown[]): UnionTag | null {
  const first = asSchema(branches[0]);
  if (!first || !isPlainObject(first.properties)) return null;
  for (const [name, property] of Object.entries(first.properties)) {
    const initial = asSchema(property)?.const;
    if (typeof initial !== "string") continue;
    const values = [initial];
    let complete = true;
    for (const branch of branches.slice(1)) {
      const branchSchema = asSchema(branch);
      const branchProperties = branchSchema && isPlainObject(branchSchema.properties)
        ? branchSchema.properties
        : undefined;
      const propertySchema = branchProperties ? asSchema(branchProperties[name]) : undefined;
      const candidate = propertySchema?.const;
      if (typeof candidate !== "string") {
        complete = false;
        break;
      }
      values.push(candidate);
    }
    if (complete && new Set(values).size === values.length) {
      return { name, values };
    }
  }
  return null;
}

function invalidType(
  path: string,
  expected: string,
  value: unknown,
  issues: ValidationIssue[],
): void {
  push(issues, "invalid-type", path, `expected ${expected}, got ${compact(value)}`);
}

function deepEqual(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true;
  if (Array.isArray(left) && Array.isArray(right)) {
    return left.length === right.length && left.every((item, index) => deepEqual(item, right[index]));
  }
  if (isPlainObject(left) && isPlainObject(right)) {
    const leftKeys = Object.keys(left).sort();
    const rightKeys = Object.keys(right).sort();
    return (
      leftKeys.length === rightKeys.length &&
      leftKeys.every((key, index) => key === rightKeys[index] && deepEqual(left[key], right[key]))
    );
  }
  return false;
}
