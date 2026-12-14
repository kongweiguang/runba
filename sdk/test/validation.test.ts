// @author kongweiguang

//! 数值/日期/域名规则、生成摘要和宿主调用的单元测试；跨文档样例在 fixtures.test.ts。

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

import {
  DATA_DIGEST,
  HOST_METHOD_POLICIES,
  HOST_METHOD_VALUES,
  SCHEMA_DIGEST,
  compareSemver,
  checkNetworkHost,
  checkUrl,
  decodeHostCallResult,
  isColorLiteral,
  isHostCompatible,
  isNumberLiteral,
  isPluginId,
  isStorageKey,
  isValidContextDate,
  isValidDateTime,
  parseSemver,
  parseStableKey,
  permissionPolicy,
  validateHostCall,
  validateHostCallResult,
  type HostCall,
  type HostCallResult,
} from "../src/index.ts";

const sdkRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

function sha256(text: string): string {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

test("generated schema and data digests match their sources", () => {
  const schema = readFileSync(resolve(sdkRoot, "schema", "v1", "runba.schema.json"), "utf8").replace(/\r\n/g, "\n");
  const permissions = readFileSync(resolve(sdkRoot, "data", "v1", "permissions.json"), "utf8").replace(/\r\n/g, "\n");
  const methods = readFileSync(resolve(sdkRoot, "data", "v1", "host-methods.json"), "utf8").replace(/\r\n/g, "\n");
  assert.equal(sha256(schema), SCHEMA_DIGEST);
  assert.equal(
    sha256([`permissions.json\n${permissions}`, `host-methods.json\n${methods}`].join("\n---\n")),
    DATA_DIGEST,
  );
});

test("semver ordering follows prerelease precedence", () => {
  assert.equal(compareSemver("1.0.0-beta.2", "1.0.0-beta.11"), -1);
  assert.equal(compareSemver("1.0.0-rc.1", "1.0.0"), -1);
  assert.equal(compareSemver("1.0.0", "1.0.0"), 0);
  assert.equal(compareSemver("1.0.0+build", "1.0.0"), undefined);
  assert.equal(isHostCompatible("1.2.0", "1.10.0"), true);
  assert.equal(isHostCompatible("2.0.0", "1.99.9"), false);
  assert.deepEqual(parseSemver("2.0.0-beta.1"), {
    major: 2,
    minor: 0,
    patch: 0,
    prerelease: ["beta", 1],
  });
});

test("paths, hosts and literals reject ambiguous input", () => {
  assert.equal(checkNetworkHost("api.example.com", false), undefined);
  assert.equal(checkNetworkHost("*.example.com", true), undefined);
  assert.ok(checkNetworkHost("*.com", true));
  assert.ok(checkNetworkHost("localhost", false));
  assert.ok(checkNetworkHost("127.0.0.1", false));
  assert.ok(checkUrl("https://user:pass@example.com/x", "action"));
  assert.ok(checkUrl("https://example.com:8443/x", "action"));
  assert.ok(checkUrl("https://example.com:443/x", "action"));
  assert.equal(checkUrl("https://example.com/x", "action"), undefined);
  assert.equal(checkUrl("http://example.com/x", "context"), undefined);
  assert.ok(checkUrl("https://example.com/pkg.zip", "download"));
  assert.equal(isValidDateTime("2024-02-29T00:00:00Z"), true);
  assert.equal(isValidDateTime("2023-02-29T00:00:00Z"), false);
  assert.equal(isValidContextDate("2026-12-14"), true);
  assert.equal(isValidContextDate("2026-02-30"), false);
  assert.equal(isNumberLiteral("-12.50"), true);
  assert.equal(isNumberLiteral("01"), false);
  assert.equal(isColorLiteral("#1a2b3cff"), true);
  assert.equal(isColorLiteral("#12345"), false);
  assert.equal(isStorageKey("history.v1"), true);
  assert.equal(isStorageKey("a".repeat(65)), false);
  assert.equal(isPluginId("runba.json-editor"), true);
  assert.equal(isPluginId("runba"), false);
  assert.deepEqual(parseStableKey("runba.json-editor:format"), {
    pluginId: "runba.json-editor",
    commandId: "format",
  });
  assert.equal(parseStableKey("runba.json-editor"), undefined);
});

test("host methods and permissions are covered by generated catalogs", () => {
  assert.equal(HOST_METHOD_POLICIES.length, HOST_METHOD_VALUES.length);
  assert.equal(permissionPolicy("storage")?.mediation, "isolated");
  assert.equal(permissionPolicy("network")?.grant, "install");
  assert.equal(permissionPolicy("telepathy"), undefined);
});

test("host call requires the declared grant and validates arguments", () => {
  const call: HostCall = {
    schemaVersion: 1,
    type: "host-call",
    callId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
    requestId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
    instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
    generation: 3,
    method: "storage.set",
    args: { key: "history", value: "line1\nline2" },
  };
  assert.equal(validateHostCall(call, ["storage"]).ok, true);
  assert.equal(validateHostCall(call, []).ok, false);
  const badKey = { ...call, args: { key: "Bad Key", value: "x" } };
  assert.equal(validateHostCall(badKey, ["storage"]).ok, false);
  const unknown = { ...call, method: "shell.exec" };
  assert.equal(validateHostCall(unknown, ["storage"]).ok, false);
});

test("clipboard history call requires watch and bounded JSON payload/result", () => {
  const base = {
    schemaVersion: 1,
    type: "host-call",
    callId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
    requestId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
    instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
    generation: 3,
    method: "clipboard.history",
    args: { op: "status", payload: "{}" },
  } as const;
  assert.equal(validateHostCall(base, ["clipboard.watch"]).ok, true);
  assert.equal(validateHostCall(base, ["clipboard.read"]).ok, false);
  assert.equal(
    validateHostCall({ ...base, args: { op: "shell", payload: "{}" } }, ["clipboard.watch"]).ok,
    false,
  );
  assert.equal(
    validateHostCall({ ...base, args: { op: "status", payload: "{" } }, ["clipboard.watch"]).ok,
    false,
  );
  assert.equal(
    validateHostCall({ ...base, args: { op: "status", payload: "[]" } }, ["clipboard.watch"]).ok,
    false,
  );
  assert.equal(
    validateHostCall(
      { ...base, args: { op: "status", payload: JSON.stringify({ value: "x".repeat(65_537) }) } },
      ["clipboard.watch"],
    ).ok,
    false,
  );
  const result = {
    schemaVersion: 1,
    type: "host-call-result",
    status: "ok",
    callId: base.callId,
    requestId: base.requestId,
    instanceId: base.instanceId,
    generation: base.generation,
    result: { result: "{\"enabled\":false}" },
  } as const;
  assert.equal(validateHostCallResult(base, result).ok, true);
  for (const encoded of ["{", "[]", "null"]) {
    assert.equal(
      validateHostCallResult(base, { ...result, result: { result: encoded } }).ok,
      false,
    );
  }
});

test("P19 PNG copy and openUrl contracts enforce permission, base64 and HTTPS", () => {
  const png =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
  const writeCall: HostCall = {
    schemaVersion: 1,
    type: "host-call",
    callId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
    requestId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
    instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
    generation: 3,
    method: "clipboard.writePng",
    args: { base64: png, sensitive: true },
  };
  assert.equal(validateHostCall(writeCall, ["clipboard.write"]).ok, true);
  assert.equal(validateHostCall(writeCall, []).ok, false);
  assert.equal(
    validateHostCall({ ...writeCall, args: { base64: "not base64!" } }, ["clipboard.write"]).ok,
    false,
  );
  const openCall: HostCall = {
    schemaVersion: 1,
    type: "host-call",
    callId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
    requestId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
    instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
    generation: 3,
    method: "app.openUrl",
    args: { url: "https://example.com/runba" },
  };
  assert.equal(validateHostCall(openCall, []).ok, true);
  for (const badUrl of [
    "http://example.com/runba",
    "https://user:pass@example.com/runba",
    "https://example.com:443/runba",
    "https://localhost/runba",
  ]) {
    assert.equal(validateHostCall({ ...openCall, args: { url: badUrl } }, []).ok, false);
  }
  const result = {
    schemaVersion: 1,
    type: "host-call-result",
    status: "ok",
    callId: openCall.callId,
    requestId: openCall.requestId,
    instanceId: openCall.instanceId,
    generation: openCall.generation,
    result: { opened: true },
  } as const;
  assert.equal(validateHostCallResult(openCall, result).ok, true);
  assert.equal(
    validateHostCallResult(openCall, { ...result, result: { opened: "yes" } }).ok,
    false,
  );
});

test("host call result is correlated and typed by method", () => {
  const call: HostCall = {
    schemaVersion: 1,
    type: "host-call",
    callId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ad",
    requestId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
    instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
    generation: 3,
    method: "storage.get",
    args: { key: "history" },
  };
  const result: HostCallResult = {
    schemaVersion: 1,
    type: "host-call-result",
    status: "ok",
    callId: call.callId,
    requestId: call.requestId,
    instanceId: call.instanceId,
    generation: call.generation,
    result: { value: "saved" },
  };
  assert.equal(validateHostCallResult(call, result).ok, true);
  const decoded = decodeHostCallResult(result);
  assert.equal(decoded.ok, true);
  const missing = { ...result, result: {} };
  assert.equal(validateHostCallResult(call, missing).ok, false);
});
