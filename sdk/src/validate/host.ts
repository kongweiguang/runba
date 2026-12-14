// @author kongweiguang

//! 宿主调用与回执：方法目录、权限授予、参数和结果字段。

import {
  hostMethodPolicy,
  type HostMethodPolicy,
  type HostValueType,
} from "../generated/catalogs.ts";
import { CONTEXT_KIND_VALUES, HOST_METHOD_VALUES, PLATFORM_VALUES } from "../generated/types.ts";
import type {
  Context,
  HostCall,
  HostCallResult,
  HostMethod,
  Permission,
  Request,
  ResourceHandle,
} from "../generated/types.ts";
import {
  failure,
  issue,
  type ValidationIssue,
  type ValidationResult,
} from "../issue.ts";
import {
  base64DecodedLength,
  charLength,
  checkUrl,
  grantAllows,
  hasControl,
  isBase64,
  isCommandId,
  isLocale,
  isMimeType,
  isPluginId,
  isSha256,
  isStorageKey,
  isTrimmed,
  isUuid,
  parseSemver,
  urlHost,
} from "../rules.ts";
import { validateShape } from "../schema-validate.ts";
import { checkContext } from "./context.ts";
import { checkErrorBody } from "./message.ts";
import { checkResourceHandle, push } from "./common.ts";
import { validateDocument } from "./document.ts";

const HOST_STRING_MAX = 8192;
const HOST_TEXT_MAX = 1048576;
const HOST_LIST_MAX = 64;
const HOST_LIST_ITEM_MAX = 1024;
const HOST_RESOURCE_MAX = 100;

export function decodeHostCall(input: unknown): ValidationResult<HostCall> {
  if (typeof input === "object" && input !== null && !Array.isArray(input)) {
    const method = (input as Record<string, unknown>)["method"];
    if (typeof method === "string" && !HOST_METHOD_VALUES.includes(method as HostMethod)) {
      return failure<HostCall>([
        issue("unknown-method", "$.method", `unknown host method ${method}`),
      ]);
    }
  }
  return validateDocument<HostCall>("HostCall", input, () => {
    // 结构与枚举由 schema 覆盖；权限与参数在 validateHostCall 检查。
  });
}

export function validateHostCall(
  input: unknown,
  grants: readonly Permission[],
): ValidationResult<HostCall> {
  if (typeof input === "object" && input !== null && !Array.isArray(input)) {
    const method = (input as Record<string, unknown>)["method"];
    if (typeof method === "string" && !HOST_METHOD_VALUES.includes(method as HostMethod)) {
      return failure<HostCall>([
        issue("unknown-method", "$.method", `unknown host method ${method}`),
      ]);
    }
  }
  return validateDocument<HostCall>("HostCall", input, (call, issues) => {
    checkHostCall(call, grants, "$", issues);
  });
}

export function checkHostCall(
  call: HostCall,
  grants: readonly Permission[],
  path: string,
  issues: ValidationIssue[],
): void {
  const policy = hostMethodPolicy(call.method);
  if (policy === undefined) {
    push(issues, "unknown-method", `${path}.method`, "host method is not present in host-methods.json");
    return;
  }
  checkPermission(call, policy, grants, path, issues);
  checkFieldSet(call.args, policy.args, policy.optional, `${path}.args`, "invalid-argument", issues);
  checkMethodArguments(call, `${path}.args`, issues);
}

function checkPermission(
  call: HostCall,
  policy: HostMethodPolicy,
  grants: readonly Permission[],
  path: string,
  issues: ValidationIssue[],
): void {
  const required = policy.permission;
  if (required === null) return;
  let requiredArgument: string | undefined;
  if (required === "network") {
    const url = call.args["url"];
    requiredArgument = typeof url === "string" ? urlHost(url) : undefined;
  } else if (required === "command.invoke") {
    const pluginId = call.args["pluginId"];
    requiredArgument = typeof pluginId === "string" ? pluginId : undefined;
  }
  const allowed = grants.some((grant) => grantAllows(grant, required, requiredArgument));
  if (!allowed) {
    push(
      issues,
      "permission-denied",
      path,
      `missing granted permission ${required} for ${call.method}`,
    );
  }
}

function checkFieldSet(
  args: Readonly<Record<string, unknown>>,
  fields: Readonly<Record<string, HostValueType>>,
  optional: readonly string[],
  path: string,
  code: ValidationIssue["code"],
  issues: ValidationIssue[],
): void {
  for (const name of Object.keys(args)) {
    if (!Object.hasOwn(fields, name)) {
      push(issues, code, `${path}.${name}`, `unexpected field ${name}`);
    }
  }
  for (const [name, type] of Object.entries(fields)) {
    const fieldPath = `${path}.${name}`;
    if (!Object.hasOwn(args, name)) {
      if (!optional.includes(name)) push(issues, code, fieldPath, `missing field ${name}`);
      continue;
    }
    checkHostValue(args[name], type, fieldPath, code, issues);
  }
}

function checkHostValue(
  value: unknown,
  type: HostValueType,
  path: string,
  code: ValidationIssue["code"],
  issues: ValidationIssue[],
): void {
  switch (type) {
    case "string":
      if (typeof value !== "string") {
        push(issues, code, path, "expected string");
      } else if (charLength(value) > HOST_STRING_MAX) {
        push(issues, code, path, "string is longer than 8192 characters");
      }
      return;
    case "text":
      if (typeof value !== "string") {
        push(issues, code, path, "expected string");
      } else if (charLength(value) > HOST_TEXT_MAX) {
        push(issues, code, path, "text is longer than 1 MiB characters");
      }
      return;
    case "integer":
      if (typeof value !== "number" || !Number.isInteger(value) || !Number.isSafeInteger(value)) {
        push(issues, code, path, "expected integer");
      }
      return;
    case "boolean":
      if (typeof value !== "boolean") push(issues, code, path, "expected boolean");
      return;
    case "null":
      if (value !== null) push(issues, code, path, "expected null");
      return;
    case "string|null":
      if (value !== null && typeof value !== "string") {
        push(issues, code, path, "expected string or null");
      }
      return;
    case "uuid":
      if (typeof value !== "string" || !isUuid(value)) {
        push(issues, code, path, "expected lowercase UUID");
      }
      return;
    case "context":
      if (validateShape("Context", value).length > 0) {
        push(issues, code, path, "expected context object");
      } else {
        checkContext(value as Context, path, issues);
      }
      return;
    case "base64":
      if (typeof value !== "string" || !isBase64(value)) {
        push(issues, code, path, "expected standard base64");
      }
      return;
    case "sha256":
      if (typeof value !== "string" || !isSha256(value)) {
        push(issues, code, path, "expected lowercase SHA-256");
      }
      return;
    case "string[]":
      if (!Array.isArray(value)) {
        push(issues, code, path, "expected string array");
      } else if (value.length > HOST_LIST_MAX) {
        push(issues, code, path, "list has more than 64 items");
      } else {
        value.forEach((item, index) => {
          if (typeof item !== "string") {
            push(issues, code, `${path}[${index}]`, "list item must be a string");
          } else if (charLength(item) > HOST_LIST_ITEM_MAX) {
            push(issues, code, `${path}[${index}]`, "list item is longer than 1024 characters");
          }
        });
      }
      return;
    case "resource-handle":
      checkHandleValue(value, path, code, issues);
      return;
    case "resource-handles":
      if (!Array.isArray(value)) {
        push(issues, code, path, "expected resource handle array");
      } else if (value.length > HOST_RESOURCE_MAX) {
        push(issues, code, path, "resource list has more than 100 items");
      } else {
        const ids = new Set<string>();
        value.forEach((item, index) => {
          const itemPath = `${path}[${index}]`;
          const handle = asHandle(item);
          if (handle === undefined) {
            push(issues, code, itemPath, "expected resource handle");
            return;
          }
          if (ids.has(handle.id)) push(issues, code, itemPath, "duplicate resource handle");
          ids.add(handle.id);
          checkResourceHandle(handle, itemPath, issues);
        });
      }
      return;
  }
}

function checkHandleValue(
  value: unknown,
  path: string,
  code: ValidationIssue["code"],
  issues: ValidationIssue[],
): void {
  const shapeIssues = validateShape("ResourceHandle", value);
  if (shapeIssues.length > 0) {
    push(issues, code, path, "expected resource handle");
    return;
  }
  const handle = value as ResourceHandle;
  checkResourceHandle(handle, path, issues);
}

function asHandle(value: unknown): ResourceHandle | undefined {
  return validateShape("ResourceHandle", value).length === 0 ? (value as ResourceHandle) : undefined;
}

function checkMethodArguments(call: HostCall, argsPath: string, issues: ValidationIssue[]): void {
  switch (call.method) {
    case "storage.get":
    case "storage.set":
    case "storage.delete":
    case "settings.get":
    case "settings.set":
      checkKey(call, "key", argsPath, issues);
      return;
    case "storage.list": {
      const prefix = call.args["prefix"];
      if (typeof prefix === "string" && prefix.length > 0 && !isStorageKey(prefix)) {
        push(issues, "invalid-argument", `${argsPath}.prefix`, "prefix must be a storage key prefix");
      }
      return;
    }
    case "network.fetch": {
      const url = call.args["url"];
      if (typeof url === "string") {
        const reason = checkUrl(url, "action");
        if (reason) push(issues, "invalid-argument", `${argsPath}.url`, reason);
      }
      const method = call.args["method"];
      if (method !== undefined && method !== "GET" && method !== "HEAD") {
        push(issues, "invalid-argument", `${argsPath}.method`, "network method must be GET or HEAD");
      }
      return;
    }
    case "app.openUrl": {
      const url = call.args["url"];
      if (typeof url === "string") {
        const reason = checkUrl(url, "action");
        if (reason) push(issues, "invalid-argument", `${argsPath}.url`, reason);
      }
      return;
    }
    case "files.pick": {
      const extensions = call.args["extensions"];
      if (Array.isArray(extensions)) {
        if (extensions.length > 16) {
          push(issues, "invalid-argument", `${argsPath}.extensions`, "at most 16 extensions are allowed");
        }
        extensions.forEach((extension, index) => {
          if (
            typeof extension !== "string" ||
            extension.length === 0 ||
            extension.length > 16 ||
            !/^[a-z0-9]+$/u.test(extension)
          ) {
            push(
              issues,
              "invalid-argument",
              `${argsPath}.extensions[${index}]`,
              "extension must be short lowercase ASCII",
            );
          }
        });
      }
      return;
    }
    case "files.readText":
      checkOptionalInteger(call, "maxBytes", 1, 1_048_576, argsPath, issues);
      return;
    case "files.readBytes":
      checkOptionalInteger(call, "offset", 0, 268_435_456, argsPath, issues);
      checkOptionalInteger(call, "maxBytes", 1, 4_194_304, argsPath, issues);
      return;
    case "files.writeText":
    case "files.writeBytes":
      return;
    case "random.bytes": {
      const length = call.args["length"];
      if (typeof length === "number" && (length < 1 || length > 1024)) {
        push(issues, "invalid-argument", `${argsPath}.length`, "random length must be 1..=1024 bytes");
      }
      return;
    }
    case "clipboard.writeImage":
    case "clipboard.writePng":
    case "theme.subscribe":
    case "theme.unsubscribe":
    case "clipboard.subscribe":
    case "clipboard.unsubscribe":
      return;
    case "clipboard.history": {
      const op = call.args["op"];
      if (
        typeof op === "string" &&
        ![
          "status",
          "configure",
          "list",
          "favorite",
          "pin",
          "copy",
          "paste",
          "merge",
          "remove",
          "clear",
          "pause",
          "resume",
        ].includes(op)
      ) {
        push(issues, "invalid-argument", `${argsPath}.op`, "clipboard.history op is not supported");
      }
      const payload = call.args["payload"];
      if (typeof payload === "string") {
        if (charLength(payload) > 65_536) {
          push(
            issues,
            "invalid-argument",
            `${argsPath}.payload`,
            "payload is longer than 65536 characters",
          );
        } else {
          let parsed: unknown;
          let parsedOk = true;
          try {
            parsed = JSON.parse(payload) as unknown;
          } catch {
            parsed = undefined;
            parsedOk = false;
          }
          if (!parsedOk) {
            push(issues, "invalid-argument", `${argsPath}.payload`, "payload must be valid JSON");
          } else if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
            push(
              issues,
              "invalid-argument",
              `${argsPath}.payload`,
              "payload must be a JSON object",
            );
          }
        }
      }
      return;
    }
    case "files.save": {
      const name = call.args["suggestedName"];
      if (typeof name === "string" && (name.includes("/") || name.includes("\\") || name.includes(":") || !isTrimmed(name))) {
        push(
          issues,
          "invalid-argument",
          `${argsPath}.suggestedName`,
          "suggestedName must be a plain, trimmed file name",
        );
      }
      const mime = call.args["mime"];
      if (typeof mime === "string" && !isMimeType(mime)) {
        push(issues, "invalid-argument", `${argsPath}.mime`, "mime must be a lowercase MIME type");
      }
      return;
    }
    case "clipboard.writeText": {
      const text = call.args["text"];
      if (typeof text === "string" && hasControl(text, true)) {
        push(issues, "invalid-argument", `${argsPath}.text`, "clipboard text contains control characters");
      }
      return;
    }
    case "dialog.confirm":
      checkSingleLine(call, "title", argsPath, issues);
      checkSingleLine(call, "message", argsPath, issues);
      checkSingleLine(call, "confirmLabel", argsPath, issues);
      checkSingleLine(call, "cancelLabel", argsPath, issues);
      return;
    case "notification.show": {
      checkSingleLine(call, "title", argsPath, issues);
      const body = call.args["body"];
      if (typeof body === "string" && hasControl(body, true)) {
        push(issues, "invalid-argument", `${argsPath}.body`, "notification body contains control characters");
      }
      return;
    }
    case "logger.log": {
      const level = call.args["level"];
      if (level !== undefined && level !== "debug" && level !== "info" && level !== "warn" && level !== "error") {
        push(issues, "invalid-argument", `${argsPath}.level`, "logger level must be debug, info, warn or error");
      }
      const message = call.args["message"];
      if (typeof message === "string" && hasControl(message, true)) {
        push(issues, "invalid-argument", `${argsPath}.message`, "log message contains control characters");
      }
      return;
    }
    case "command.invoke": {
      const target = call.args["pluginId"];
      if (typeof target === "string" && !isPluginId(target)) {
        push(issues, "invalid-argument", `${argsPath}.pluginId`, "command.invoke target must be a plugin id");
      }
      const command = call.args["commandId"];
      if (typeof command === "string" && !isCommandId(command)) {
        push(issues, "invalid-argument", `${argsPath}.commandId`, "command.invoke target must be a command id");
      }
      return;
    }
    default:
      return;
  }
}

function checkOptionalInteger(
  call: HostCall,
  field: string,
  min: number,
  max: number,
  argsPath: string,
  issues: ValidationIssue[],
): void {
  const value = call.args[field];
  if (typeof value === "number" && (value < min || value > max)) {
    push(issues, "invalid-argument", `${argsPath}.${field}`, `${field} must be in ${min}..=${max}`);
  }
}

function checkKey(call: HostCall, field: string, argsPath: string, issues: ValidationIssue[]): void {
  const key = call.args[field];
  if (typeof key === "string" && !isStorageKey(key)) {
    push(
      issues,
      "invalid-argument",
      `${argsPath}.${field}`,
      "key must match [a-z0-9][a-z0-9._-]{0,63}",
    );
  }
}

function checkSingleLine(call: HostCall, field: string, argsPath: string, issues: ValidationIssue[]): void {
  const value = call.args[field];
  if (typeof value === "string" && (!isTrimmed(value) || hasControl(value, false))) {
    push(
      issues,
      "invalid-argument",
      `${argsPath}.${field}`,
      "value must be trimmed single-line text",
    );
  }
}

export function validateHostCallResult(
  call: HostCall,
  result: HostCallResult,
): ValidationResult<HostCallResult> {
  const policy = hostMethodPolicy(call.method);
  if (policy === undefined) {
    return failure<HostCallResult>([issue("unknown-method", "$.method", "host method is not present in host-methods.json")]);
  }
  const issues: ValidationIssue[] = [];
  if (call.callId !== result.callId) {
    push(issues, "invalid-correlation", "$.callId", "host result callId does not match the call");
  }
  if (call.requestId !== result.requestId) {
    push(issues, "invalid-correlation", "$.requestId", "host result requestId does not match the call");
  }
  if (call.instanceId !== result.instanceId) {
    push(issues, "invalid-correlation", "$.instanceId", "host result instanceId does not match the call");
  }
  if (call.generation !== result.generation) {
    push(issues, "invalid-correlation", "$.generation", "host result generation does not match the call");
  }
  if (result.status === "ok") {
    checkFieldSet(result.result, policy.result, [], "$.result", "invalid-result", issues);
    checkMethodResult(call.method, result.result, issues);
  } else {
    checkErrorBody(result.error, "$.error", issues);
  }
  return issues.length > 0
    ? { ok: false, issues }
    : { ok: true, value: result };
}

export function validateHostCallForRequest(
  call: HostCall,
  request: Request,
  grants: readonly Permission[],
): ValidationResult<HostCall> {
  const issues: ValidationIssue[] = [];
  checkCallRequestCorrelation(call, request, "call", issues);
  checkHostCall(call, grants, "call", issues);
  return issues.length > 0 ? { ok: false, issues } : { ok: true, value: call };
}

export function validateHostCallResultForRequest(
  call: HostCall,
  result: HostCallResult,
  request: Request,
): ValidationResult<HostCallResult> {
  const validated = validateHostCallResult(call, result);
  if (!validated.ok) return validated;
  const issues: ValidationIssue[] = [];
  checkCallRequestCorrelation(call, request, "call", issues);
  if (call.method === "context.current" && result.status === "ok") {
    if (!sameJson(result.result["context"], request.context)) {
      push(
        issues,
        "invalid-correlation",
        "$.result.context",
        "context.current must return the request's frozen context",
      );
    }
  }
  return issues.length > 0 ? { ok: false, issues } : { ok: true, value: result };
}

function checkCallRequestCorrelation(
  call: HostCall,
  request: Request,
  path: string,
  issues: ValidationIssue[],
): void {
  if (call.requestId !== request.requestId) {
    push(issues, "invalid-correlation", `${path}.requestId`, "host call requestId does not match the live request");
  }
  if (call.instanceId !== request.instanceId) {
    push(issues, "invalid-correlation", `${path}.instanceId`, "host call instanceId does not match the live request");
  }
  if (call.generation !== request.generation) {
    push(issues, "invalid-correlation", `${path}.generation`, "host call generation does not match the live request");
  }
}

function sameJson(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true;
  if (Array.isArray(left) && Array.isArray(right)) {
    return left.length === right.length && left.every((item, index) => sameJson(item, right[index]));
  }
  if (typeof left === "object" && left !== null && typeof right === "object" && right !== null) {
    const leftKeys = Object.keys(left).sort();
    const rightKeys = Object.keys(right).sort();
    return (
      leftKeys.length === rightKeys.length &&
      leftKeys.every(
        (key, index) =>
          key === rightKeys[index] &&
          sameJson((left as Record<string, unknown>)[key], (right as Record<string, unknown>)[key]),
      )
    );
  }
  return false;
}

export function decodeHostCallResult(input: unknown): ValidationResult<HostCallResult> {
  return validateDocument<HostCallResult>("HostCallResult", input, () => {
    // 结构与状态联合由 schema 覆盖；关联与方法字段在 validateHostCallResult 检查。
  });
}

function checkMethodResult(
  method: HostMethod,
  result: Readonly<Record<string, unknown>>,
  issues: ValidationIssue[],
): void {
  switch (method) {
    case "storage.list": {
      const keys = result["keys"];
      if (Array.isArray(keys)) {
        keys.forEach((key, index) => {
          if (typeof key !== "string" || !isStorageKey(key)) {
            push(issues, "invalid-result", `$.result.keys[${index}]`, "storage result key is invalid");
          }
        });
      }
      return;
    }
    case "files.pick": {
      const handles = result["handles"];
      if (Array.isArray(handles)) {
        handles.forEach((value, index) => {
          const handle = asHandle(value);
          if (!handle) {
            push(issues, "invalid-result", `$.result.handles[${index}]`, "expected resource handle");
          } else {
            checkResourceHandle(handle, `$.result.handles[${index}]`, issues);
          }
        });
      }
      return;
    }
    case "files.save": {
      const handle = asHandle(result["handle"]);
      if (!handle) {
        push(issues, "invalid-result", "$.result.handle", "expected resource handle");
      } else {
        checkResourceHandle(handle, "$.result.handle", issues);
      }
      return;
    }
    case "files.readBytes": {
      const base64 = result["base64"];
      if (typeof base64 === "string" && !isBase64(base64)) {
        push(issues, "invalid-result", "$.result.base64", "expected standard base64");
      }
      return;
    }
    case "files.writeText":
    case "files.writeBytes": {
      const written = result["written"];
      if (typeof written === "number" && written < 0) {
        push(issues, "invalid-result", "$.result.written", "written byte count must be non-negative");
      }
      return;
    }
    case "clipboard.history": {
      const encoded = result["result"];
      if (typeof encoded === "string") {
        let parsed: unknown;
        let parsedOk = true;
        try {
          parsed = JSON.parse(encoded) as unknown;
        } catch {
          parsed = undefined;
          parsedOk = false;
        }
        if (!parsedOk || typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
          push(
            issues,
            "invalid-result",
            "$.result.result",
            "clipboard history result must be a JSON object string",
          );
        }
      }
      return;
    }
    case "random.bytes": {
      const length = result["length"];
      const base64 = result["base64"];
      if (typeof length === "number" && (length < 1 || length > 1024)) {
        push(issues, "invalid-result", "$.result.length", "random length must be 1..=1024 bytes");
      }
      if (typeof length === "number" && typeof base64 === "string") {
        const decoded = base64DecodedLength(base64);
        if (decoded !== undefined && decoded !== length) {
          push(
            issues,
            "invalid-result",
            "$.result.base64",
            "random bytes length does not match the requested length",
          );
        }
      }
      return;
    }
    case "theme.subscribe":
    case "theme.unsubscribe":
    case "clipboard.subscribe":
    case "clipboard.unsubscribe": {
      const subscription = result["subscriptionId"];
      if (typeof subscription === "string" && !isUuid(subscription)) {
        push(issues, "invalid-result", "$.result.subscriptionId", "subscriptionId must be a lowercase UUID");
      }
      return;
    }
    case "app.info": {
      const version = result["version"];
      if (typeof version === "string" && parseSemver(version) === undefined) {
        push(issues, "invalid-result", "$.result.version", "host version must be semantic");
      }
      const platform = result["platform"];
      if (typeof platform === "string" && !PLATFORM_VALUES.includes(platform as (typeof PLATFORM_VALUES)[number])) {
        push(issues, "invalid-result", "$.result.platform", "unknown host platform");
      }
      return;
    }
    case "platform.info": {
      const platform = result["platform"];
      if (typeof platform === "string" && !PLATFORM_VALUES.includes(platform as (typeof PLATFORM_VALUES)[number])) {
        push(issues, "invalid-result", "$.result.platform", "unknown host platform");
      }
      const locales = result["locales"];
      if (Array.isArray(locales)) {
        locales.forEach((locale, index) => {
          if (typeof locale !== "string" || !isLocale(locale)) {
            push(issues, "invalid-result", `$.result.locales[${index}]`, "locale is invalid");
          }
        });
      }
      return;
    }
    case "context.current": {
      const kind = result["kind"];
      if (typeof kind === "string" && !CONTEXT_KIND_VALUES.includes(kind as (typeof CONTEXT_KIND_VALUES)[number])) {
        push(issues, "invalid-result", "$.result.kind", "unknown context kind");
      }
      return;
    }
    case "network.fetch": {
      const status = result["status"];
      if (typeof status === "number" && (status < 100 || status > 599)) {
        push(issues, "invalid-result", "$.result.status", "HTTP status is out of range");
      }
      const mime = result["mime"];
      if (typeof mime === "string" && !isMimeType(mime)) {
        push(issues, "invalid-result", "$.result.mime", "mime must be a lowercase MIME type");
      }
      return;
    }
    default:
      return;
  }
}
