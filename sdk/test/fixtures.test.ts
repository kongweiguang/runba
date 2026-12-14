// @author kongweiguang

//! 同一组正反例同时驱动 TypeScript 与 Rust。样例索引是唯一清单，
//! 每条失败样例声明期望错误码，避免两侧对“坏数据”判断分叉。

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

import {
  decodeHostCall,
  decodeHostCallResult,
  validateCancel,
  validateCancelExchange,
  validateCatalog,
  validateCatalogVersionManifest,
  validateContext,
  validateEvent,
  validateEventForInstance,
  validateExchange,
  validateHostCall,
  validateHostCallForRequest,
  validateHostCallResult,
  validateHostCallResultForRequest,
  validateManifest,
  validateRequest,
  validateResponse,
  validateResultSet,
  type ValidationResult,
} from "../src/index.ts";
import type { IssueCode } from "../src/issue.ts";

interface Case {
  readonly name: string;
  readonly validator: string;
  readonly file: string;
  readonly valid: boolean;
  readonly code?: IssueCode;
  readonly grants?: string[];
  readonly response?: string;
  readonly call?: string;
  readonly request?: string;
  readonly manifest?: string;
  readonly pluginId?: string;
  readonly version?: string;
  readonly instanceId?: string;
  readonly generation?: number;
}

interface Index {
  readonly schemaVersion: number;
  readonly cases: Case[];
}

const fixturesRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..", "fixtures");
const index = JSON.parse(readFileSync(resolve(fixturesRoot, "index.json"), "utf8")) as Index;

function read(relative: string): unknown {
  return JSON.parse(readFileSync(resolve(fixturesRoot, relative), "utf8")) as unknown;
}

function runSingle(entry: Case): ValidationResult<unknown> {
  const data = read(entry.file);
  switch (entry.validator) {
    case "manifest":
      return validateManifest(data);
    case "catalog":
      return validateCatalog(data);
    case "context":
      return validateContext(data);
    case "request":
      return validateRequest(data);
    case "response":
      return validateResponse(data);
    case "cancel":
      return validateCancel(data);
    case "result-set":
      return validateResultSet(data);
    case "host-call": {
      const call = decodeHostCall(data);
      if (!call.ok) return call;
      if (entry.request !== undefined) {
        const request = validateRequest(read(entry.request));
        if (!request.ok) return request;
        return validateHostCallForRequest(call.value, request.value, entry.grants ?? []);
      }
      return validateHostCall(call.value, entry.grants ?? []);
    }
    case "host-call-result": {
      const call = decodeHostCall(read(entry.call ?? ""));
      if (!call.ok) return call;
      const result = decodeHostCallResult(data);
      if (!result.ok) return result;
      if (entry.request !== undefined) {
        const request = validateRequest(read(entry.request));
        if (!request.ok) return request;
        return validateHostCallResultForRequest(call.value, result.value, request.value);
      }
      return validateHostCallResult(call.value, result.value);
    }
    case "event":
      return validateEvent(data);
    case "event-instance": {
      const event = validateEvent(data);
      if (!event.ok) return event;
      return validateEventForInstance(event.value, entry.instanceId ?? "", entry.generation ?? 0);
    }
    case "catalog-manifest": {
      const catalog = validateCatalog(data);
      if (!catalog.ok) return catalog;
      const plugin = catalog.value.plugins.find((item) => item.id === entry.pluginId);
      const version = plugin?.versions.find((item) => item.version === entry.version);
      if (!plugin || !version) {
        throw new Error(`catalog-manifest case ${entry.name} has no matching plugin version`);
      }
      const manifest = validateManifest(read(entry.manifest ?? ""));
      if (!manifest.ok) return manifest;
      return validateCatalogVersionManifest(plugin, version, manifest.value);
    }
    case "exchange": {
      const request = validateRequest(data);
      const response = validateResponse(read(entry.response ?? ""));
      if (!request.ok) return request;
      if (!response.ok) return response;
      return validateExchange(request.value, response.value);
    }
    case "cancel-exchange": {
      const request = validateRequest(data);
      const cancel = validateCancel(read(entry.response ?? ""));
      if (!request.ok) return request;
      if (!cancel.ok) return cancel;
      return validateCancelExchange(request.value, cancel.value);
    }
    default:
      throw new Error(`unknown validator ${entry.validator}`);
  }
}

test("fixture index is complete enough to cover all validators", () => {
  assert.ok(index.cases.length >= 180);
  const validators = new Set(index.cases.map((entry) => entry.validator));
  for (const name of [
    "manifest",
    "catalog",
    "context",
    "request",
    "response",
    "cancel",
    "result-set",
    "host-call",
    "host-call-result",
    "event",
    "event-instance",
    "catalog-manifest",
    "exchange",
    "cancel-exchange",
  ]) {
    assert.ok(validators.has(name), `missing validator ${name}`);
  }
});

for (const entry of index.cases) {
  test(`${entry.valid ? "valid" : "invalid"} ${entry.name}`, () => {
    const result = runSingle(entry);
    if (entry.valid) {
      assert.equal(result.ok, true, result.ok ? "" : JSON.stringify(result.issues, null, 2));
    } else {
      assert.equal(result.ok, false, "expected the fixture to be rejected");
      const expected = entry.code;
      assert.ok(expected, "invalid fixture must declare an expected code");
      const codes = result.ok ? [] : result.issues.map((issue) => issue.code);
      assert.ok(
        codes.includes(expected),
        `expected ${entry.code}, got ${codes.join(", ")} for ${entry.name}`,
      );
    }
  });
}
