// @author kongweiguang

//! 编译产物 `dist/index.js` 的运行时回归：目录一致性、权限门、脚本桥调用、
//! 生命周期与取消、上下文资源敏感值错误、defineCommand 语义与清理。

import assert from "node:assert/strict";
import test from "node:test";
import * as sdk from "../dist/index.js";

const REQUEST_ID = "018f0c1e-7a2b-7c3d-8e4f-1234567890ab";
const INSTANCE_ID = "018f0c1e-7a2b-7c3d-8e4f-1234567890ac";
const HANDLE_ID = "018f0c1e-7a2b-7c3d-8e4f-1234567890ad";
const TINY_PNG_BASE64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

/** 构造合法 v1 Request 样本；仅在测试内存中使用，不触碰任何宿主数据。 */
function baseRequest(overrides = {}) {
  return {
    schemaVersion: 1,
    type: "request",
    requestId: REQUEST_ID,
    instanceId: INSTANCE_ID,
    generation: 3,
    pluginId: "dev.runba.test",
    commandId: "run",
    context: { kind: "text", text: "hello" },
    locale: "zh-Hans",
    ...overrides,
  };
}

/** 安装脚本桥 mock 并记录调用；每个用例独立覆盖，结束后按需删除。 */
function installScriptHost(handler) {
  const calls = [];
  globalThis.runbaHost = {
    async call(method, args) {
      calls.push({ method, args });
      return await handler(method, args, calls.length);
    },
  };
  return calls;
}

test("复用 @runba/contracts 的生成目录，宿主方法策略与强类型覆盖一致", () => {
  assert.equal(sdk.HOST_METHOD_VALUES.length, 34);
  assert.equal(sdk.HOST_METHOD_POLICIES.length, 34);
  assert.deepEqual(
    sdk.HOST_METHOD_POLICIES.map((policy) => policy.method).sort(),
    [...sdk.HOST_METHOD_VALUES].sort(),
  );
  assert.equal(sdk.PERMISSION_POLICIES.length, 13);
  for (const policy of sdk.HOST_METHOD_POLICIES) {
    if (policy.permission === null) {
      assert.equal(sdk.permissionForMethod(policy.method), null);
    } else if (policy.permission === "network") {
      assert.equal(
        sdk.permissionForMethod("network.fetch", { url: "https://api.example.com/v1" }),
        "network:api.example.com",
      );
    } else if (policy.permission === "command.invoke") {
      assert.equal(
        sdk.permissionForMethod("command.invoke", { pluginId: "runba.other" }),
        "command.invoke:runba.other",
      );
    } else {
      assert.equal(sdk.permissionForMethod(policy.method), policy.permission);
    }
  }
  assert.equal(sdk.permissionPolicy("storage")?.mediation, "isolated");
  assert.equal(sdk.hostMethodPolicy("storage.get")?.permission, "storage");
  assert.equal(sdk.isErrorCode("permission-denied"), true);
  assert.equal(sdk.isErrorCode("not-a-code"), false);
});

test("权限门按目录收窄、匹配通配域名并拒绝未声明/未授予调用", () => {
  const gate = sdk.createPermissionGate({
    permissions: ["storage", "network:*.example.com", "command.invoke:runba.other"],
  });
  assert.equal(gate.canMethod("storage.get", { key: "k" }), true);
  assert.equal(gate.canMethod("clipboard.readText"), false);
  assert.equal(gate.canMethod("network.fetch", { url: "https://api.example.com/x" }), true);
  assert.equal(gate.canMethod("network.fetch", { url: "https://example.com/x" }), false);
  assert.equal(gate.canMethod("network.fetch", { url: "https://evil.test/x" }), false);
  assert.equal(gate.canMethod("network.fetch", {}), false);
  assert.equal(gate.canMethod("command.invoke", { pluginId: "runba.other" }), true);
  assert.equal(gate.canMethod("command.invoke", { pluginId: "runba.other2" }), false);
  assert.equal(gate.has("storage"), true);
  assert.equal(gate.has("clipboard.write"), false);
  assert.throws(
    () => gate.assertPermission("clipboard.read"),
    (error) => error instanceof sdk.RunbaError && error.code === "permission-denied",
  );
  assert.throws(
    () => gate.assertMethod("unknown.method"),
    (error) => error instanceof sdk.RunbaError && error.code === "unsupported",
  );

  assert.deepEqual(sdk.effectiveCommandPermissions(["storage", "clipboard.write"], ["storage"]), ["storage"]);
  // 命令级权限不得扩权，超出清单的项被过滤。
  assert.deepEqual(
    sdk.effectiveCommandPermissions(["storage"], ["storage", "clipboard.write"]),
    ["storage"],
  );
  const narrowed = sdk.createPermissionGate({
    permissions: ["storage", "clipboard.write"],
    commandPermissions: ["storage"],
  });
  assert.equal(narrowed.canMethod("storage.get", { key: "k" }), true);
  assert.equal(narrowed.canMethod("clipboard.writeText", { text: "x" }), false);

  const ungranted = sdk.createPermissionGate({
    permissions: ["storage"],
    granted: [],
  });
  assert.equal(ungranted.canMethod("storage.get", { key: "k" }), false);

  const unrestricted = sdk.createPermissionGate({});
  assert.equal(unrestricted.canMethod("clipboard.readText"), true);
  assert.equal(unrestricted.canMethod("unknown.method"), false);
});

test("脚本 SDK 统一调用宿主、解包便捷方法并映射拒绝错误", async () => {
  const calls = installScriptHost(async (method, args) => {
    switch (method) {
      case "app.info":
        return { version: "1.0.0", platform: "windows" };
      case "platform.info":
        return { platform: "windows", arch: "x86_64", locales: ["zh-Hans", "en"] };
      case "context.current":
        return { context: { kind: "text", text: "frozen" } };
      case "storage.get":
        if (args.key === "bad") return null;
        return { value: "draft" };
      case "storage.list":
        return { keys: ["a", "b"] };
      case "theme.current":
        return { dark: true };
      case "files.readBytes":
        return { base64: "aGVsbG8=", truncated: false, size: 5 };
      case "random.bytes":
        return { base64: "AQID", length: 3 };
      case "files.writeBytes":
        return { written: 2, sha256: "a".repeat(64) };
      case "clipboard.readText":
        return { text: "clip" };
      case "clipboard.writePng":
        return {};
      case "app.openUrl":
        return { opened: args.url === "https://example.com/allow" };
      case "clipboard.history":
        if (args.op === "clear") return { result: "not-json" };
        if (args.op === "pause") return { result: "[]" };
        return {
          result: JSON.stringify({
            ok: true,
            ...(args.op === "list"
              ? { items: [], total: 0, hasMore: false, echoed: JSON.parse(args.payload) }
              : {}),
          }),
        };
      default:
        return {};
    }
  });
  const s = sdk.createSDK({
    permissions: [
      "storage",
      "clipboard.write",
      "clipboard.watch",
      "files.open",
      "files.save",
      "random",
      "logger",
    ],
  });
  const info = await s.host.call("app.info");
  assert.deepEqual(info, { version: "1.0.0", platform: "windows" });
  await s.host.call("app.info", { timeoutMs: 50 });
  assert.deepEqual(calls.at(-1), { method: "app.info", args: {} });
  await assert.rejects(
    s.clipboard.history({ op: "clear" }),
    (error) => error instanceof sdk.RunbaHostError && error.code === "internal",
  );
  await assert.rejects(
    s.clipboard.history({ op: "pause" }),
    (error) => error instanceof sdk.RunbaHostError && error.code === "internal",
  );
  assert.equal(calls.at(-1).method, "clipboard.history");

  assert.equal(await s.host.storage.get("draft"), "draft");
  assert.deepEqual(await s.host.storage.list("a"), ["a", "b"]);
  assert.equal(s.clipboard, s.host.clipboard);
  const historyResult = await s.clipboard.history({
    op: "list",
    payload: { query: "clip", limit: 2 },
  });
  assert.deepEqual(historyResult, {
    ok: true,
    items: [],
    total: 0,
    hasMore: false,
    echoed: { query: "clip", limit: 2 },
  });
  assert.equal(calls.at(-1).method, "clipboard.history");
  assert.equal(calls.at(-1).args.op, "list");
  assert.equal(calls.at(-1).args.payload, JSON.stringify({ query: "clip", limit: 2 }));
  const historyDefault = await s.host.call("clipboard.history", {
    op: "status",
    payload: "{}",
  });
  assert.deepEqual(historyDefault, { result: "{\"ok\":true}" });
  const historyViaHost = await s.host.clipboard.history({ op: "status" });
  assert.deepEqual(historyViaHost, { ok: true });
  assert.equal(calls.at(-1).args.payload, "{}");
  const beforeInvalid = calls.length;
  await assert.rejects(
    s.clipboard.history({ op: "not-an-op", payload: {} }),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
  );
  await assert.rejects(
    s.clipboard.history({ op: "status", payload: [] }),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
  );
  await assert.rejects(
    s.clipboard.history({ op: "status", payload: { huge: "x".repeat(70_000) } }),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
  );
  assert.equal(calls.length, beforeInvalid);
  assert.deepEqual(await s.host.call("storage.list", { prefix: "b" }), { keys: ["a", "b"] });
  await s.host.storage.set("draft", "v");
  assert.deepEqual(calls.at(-1), { method: "storage.set", args: { key: "draft", value: "v" } });
  assert.equal(await s.host.theme.current(), true);

  const imageHandle = {
    id: HANDLE_ID,
    kind: "image",
    name: "shot.png",
    mime: "image/png",
    size: 10,
    origin: "clipboard",
  };
  await s.host.clipboard.writeText("secret", { sensitive: true });
  assert.deepEqual(calls.at(-1).args, { text: "secret", sensitive: true });
  await s.host.clipboard.writeImage(imageHandle, { sensitive: true });
  assert.deepEqual(calls.at(-1).args, { handleId: HANDLE_ID, sensitive: true });
  assert.equal(s.app, s.host.app);
  await s.clipboard.writePng(TINY_PNG_BASE64, { sensitive: true });
  assert.deepEqual(calls.at(-1), {
    method: "clipboard.writePng",
    args: { base64: TINY_PNG_BASE64, sensitive: true },
  });
  assert.equal(await s.app.openUrl("https://example.com/allow"), true);
  assert.deepEqual(calls.at(-1), {
    method: "app.openUrl",
    args: { url: "https://example.com/allow" },
  });
  assert.equal(await s.host.app.openUrl("https://example.com/deny"), false);

  const beforeInvalidUrl = calls.length;
  for (const badUrl of [
    "http://example.com/x",
    "https://user:pass@example.com/x",
    "https://example.com:443/x",
    "https://example.com/a b",
    "",
  ]) {
    await assert.rejects(
      s.app.openUrl(badUrl),
      (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
    );
  }
  await assert.rejects(
    s.clipboard.writePng("not-base64"),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
  );
  await assert.rejects(
    s.clipboard.writePng("AAAA"),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
  );
  assert.equal(calls.length, beforeInvalidUrl);
  const limited = sdk.createSDK({ permissions: ["storage"] });
  await assert.rejects(
    limited.clipboard.writePng(TINY_PNG_BASE64),
    (error) => error instanceof sdk.RunbaError && error.code === "permission-denied",
  );
  assert.equal(await limited.app.openUrl("https://example.com/allow"), true);

  const fileHandle = { ...imageHandle, kind: "file", name: "a.txt", mime: "text/plain" };
  const read = await s.host.files.readBytes(fileHandle, { offset: 0, maxBytes: 5 });
  assert.equal(read.bytes instanceof Uint8Array, true);
  assert.equal(new TextDecoder().decode(read.bytes), "hello");
  const written = await s.host.files.writeBytes(fileHandle, new Uint8Array([104, 105]));
  assert.equal(written.written, 2);
  assert.equal(calls.at(-1).args.base64, "aGk=");
  const random = await s.host.random.bytes(3);
  assert.deepEqual(Array.from(random), [1, 2, 3]);
  await s.host.logger.info("safe");

  await assert.rejects(
    s.host.clipboard.writeImage(fileHandle),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-context",
  );

  // 未声明权限的方法在本地门被拒绝且不会到达桥。
  const countBefore = calls.length;
  await assert.rejects(
    s.host.clipboard.readText(),
    (error) => error instanceof sdk.RunbaError && error.code === "permission-denied",
  );
  assert.equal(calls.length, countBefore);

  // 桥返回非法值/拒绝错误时保持稳定错误码与单行消息。
  await assert.rejects(
    s.host.storage.get("bad"),
    (error) => error instanceof sdk.RunbaHostError && error.code === "internal",
  );
  const original = new Error("missing\nitem");
  original.name = "RunbaHostError";
  original.code = "not-found";
  original.retryable = false;
  globalThis.runbaHost.call = async () => {
    throw original;
  };
  await assert.rejects(
    s.host.storage.get("err"),
    (error) =>
      error instanceof sdk.RunbaHostError &&
      error.code === "not-found" &&
      error.message === "missing item" &&
      error.retryable === false,
  );

  delete globalThis.runbaHost;
  await assert.rejects(
    s.host.call("app.info"),
    (error) => error instanceof sdk.RunbaHostError && error.code === "unavailable",
  );
});

test("生命周期停止、取消令牌与迟到结果均被拒绝", async () => {
  let resolveDeferred;
  let callCount = 0;
  globalThis.runbaHost = {
    call() {
      callCount += 1;
      return new Promise((resolve) => {
        resolveDeferred = resolve;
      });
    },
  };
  const s = sdk.createSDK();
  const pending = s.host.storage.get("k");
  await Promise.resolve();
  assert.equal(s.cancel("user"), true);
  assert.equal(s.cancel("timeout"), false);
  assert.equal(s.signal.aborted, true);
  assert.equal(s.signal.reason, "user");
  resolveDeferred({ value: "late" });
  await assert.rejects(
    pending,
    (error) => error instanceof sdk.RunbaCancelledError && error.reason === "user",
  );
  assert.equal(callCount, 1);

  const s2 = sdk.createSDK();
  let resolveLate;
  globalThis.runbaHost = {
    call() {
      callCount += 1;
      return new Promise((resolve) => {
        resolveLate = resolve;
      });
    },
  };
  const late = s2.host.storage.get("k");
  s2.dispose("test");
  assert.equal(s2.disposed, true);
  assert.equal(callCount, 2);
  resolveLate({ value: "too-late" });
  await assert.rejects(
    late,
    (error) => error instanceof sdk.RunbaError && error.code === "unavailable",
  );
  await assert.rejects(
    s2.host.call("app.info"),
    (error) => error instanceof sdk.RunbaError && error.code === "unavailable",
  );
  assert.equal(s2.signal.reason, "shutdown");

  const source = sdk.createCancellationSource();
  const reasons = [];
  source.token.onCancel((reason) => reasons.push(reason));
  assert.equal(source.cancel("timeout"), true);
  assert.equal(source.cancel("user"), false);
  assert.deepEqual(reasons, ["timeout"]);
  assert.throws(
    () => source.token.throwIfCancelled(),
    (error) => error instanceof sdk.RunbaCancelledError && error.code === "timeout" && error.reason === "timeout",
  );
  await assert.rejects(
    sdk.awaitWithCancellation(Promise.resolve(1), source.token),
    (error) => error instanceof sdk.RunbaCancelledError,
  );
  const immediate = [];
  source.token.onCancel((reason) => immediate.push(reason));
  assert.deepEqual(immediate, ["timeout"]);
});

test("上下文、资源句柄、敏感值与错误清洗保持契约边界", () => {
  const textContext = { kind: "text", text: "hello" };
  assert.equal(sdk.getContextText(textContext), "hello");
  assert.equal(sdk.requireContext(textContext, "text").text, "hello");
  assert.throws(
    () => sdk.requireContext(textContext, "json"),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-context",
  );
  assert.equal(sdk.parseJsonContext({ kind: "json", text: '{"a":1}' }).a, 1);
  assert.throws(
    () => sdk.parseJsonContext({ kind: "json", text: "{" }),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-context",
  );
  assert.equal(sdk.contextAccepts(["text", "json"], textContext), true);
  assert.throws(
    () => sdk.assertContextAccepted(["json"], textContext),
    (error) => error instanceof sdk.RunbaError && error.code === "unsupported-context",
  );
  const reader = sdk.createContextReader({ kind: "files", handles: [] });
  assert.equal(reader.kind, "files");
  assert.deepEqual(reader.handles(), []);
  assert.equal(Object.isFrozen(reader.raw), true);
  assert.throws(
    () => reader.handle(),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-context",
  );

  const image = {
    id: HANDLE_ID,
    kind: "image",
    name: "a.png",
    mime: "image/png",
    size: 1,
    origin: "clipboard",
  };
  assert.equal(sdk.requireImageHandle(image).kind, "image");
  assert.throws(
    () => sdk.requireFileHandle(image),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-context",
  );
  assert.equal(sdk.resourceId(image), HANDLE_ID);
  assert.throws(
    () => sdk.resourceId("not-uuid"),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
  );
  const encoded = sdk.bytesToBase64(new Uint8Array([0, 1, 2, 250, 255]));
  assert.deepEqual(Array.from(sdk.base64ToBytes(encoded)), [0, 1, 2, 250, 255]);
  assert.equal(sdk.bytesToBase64(new Uint8Array()), "");
  assert.throws(
    () => sdk.base64ToBytes("bad"),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
  );
  assert.throws(
    () => sdk.base64ToBytes("!!!!"),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
  );

  const secret = sdk.sensitive("top-secret");
  assert.equal(secret.toString(), "[sensitive]");
  assert.equal(JSON.stringify({ secret }), '{"secret":"[sensitive]"}');
  assert.equal(secret.reveal(), "top-secret");
  assert.equal(sdk.unwrapSensitive(secret), "top-secret");
  assert.equal(sdk.isSensitiveValue(secret), true);
  assert.deepEqual(sdk.textOutput("plain"), { kind: "text", text: "plain" });
  assert.deepEqual(sdk.textOutput("secret", { sensitive: true }), {
    kind: "text",
    text: "secret",
    sensitive: true,
  });
  assert.deepEqual(sdk.noneOutput(), { kind: "none" });
  assert.deepEqual(sdk.itemsOutput([{ title: "row", sensitive: true }]), {
    kind: "items",
    items: [{ title: "row", sensitive: true }],
  });
  assert.deepEqual(sdk.outputItem("row", { subtitle: "sub" }), { title: "row", subtitle: "sub" });
  assert.deepEqual(sdk.copyTextAction("secret", { sensitive: true }), {
    kind: "copy-text",
    text: "secret",
    sensitive: true,
  });
  assert.deepEqual(sdk.openUrlAction("https://example.com/a"), {
    kind: "open-url",
    url: "https://example.com/a",
  });
  assert.deepEqual(sdk.invokeCommandAction("runba.other", "run"), {
    kind: "invoke-command",
    pluginId: "runba.other",
    commandId: "run",
  });

  assert.equal(sdk.sanitizeErrorMessage("  a\nb\tc  "), "a b c");
  assert.equal(sdk.sanitizeErrorMessage("   "), "Runba 操作失败");
  assert.equal(sdk.sanitizeErrorMessage("x".repeat(600)).length, 512);
  const error = new sdk.RunbaError("invalid-request", "bad\ninput");
  assert.deepEqual(error.toErrorBody(), { code: "invalid-request", message: "bad input" });
  const hostError = sdk.toRunbaError({
    name: "RunbaHostError",
    code: "permission-denied",
    message: "no\naccess",
    retryable: true,
  });
  assert.equal(hostError instanceof sdk.RunbaHostError, true);
  assert.equal(hostError.code, "permission-denied");
  assert.equal(hostError.message, "no access");
  assert.equal(hostError.retryable, true);
  assert.equal(sdk.toRunbaError(new Error("boom")).code, "internal");
  assert.equal(sdk.isRunbaError(error), true);
  assert.equal(sdk.isRunbaHostError(hostError), true);
  assert.deepEqual(sdk.toErrorBody(error), { code: "invalid-request", message: "bad input" });
});

test("defineCommand 自动安装 runbaMain、冻结请求并在请求结束后清理 SDK", async () => {
  const calls = installScriptHost(async (method, args) => {
    if (method === "storage.get") return { value: "stored" };
    if (method === "storage.set") return {};
    if (method === "clipboard.readText") return { text: "clip" };
    return {};
  });
  delete globalThis.runbaMain;
  let capturedContext;
  const command = sdk.defineCommand({
    id: "echo",
    accepts: ["text", "json"],
    permissions: ["storage"],
    async run(ctx) {
      capturedContext = ctx;
      assert.equal(Object.isFrozen(ctx.request), true);
      assert.equal(Object.isFrozen(ctx.contextReader.raw), true);
      assert.throws(() => {
        ctx.request.generation = 99;
      });
      const stored = await ctx.host.storage.get("draft");
      const text = ctx.text();
      return ctx.output.text(`${text ?? ""}:${stored ?? ""}`, { sensitive: false });
    },
  });
  assert.equal(globalThis.runbaMain, command);
  assert.equal(command.id, "echo");
  assert.deepEqual(command.accepts, ["text", "json"]);
  assert.deepEqual(command.permissions, ["storage"]);
  const output = await command(baseRequest({ context: { kind: "text", text: "hi" } }));
  assert.deepEqual(output, { kind: "text", text: "hi:stored" });
  assert.equal(capturedContext.kind, "text");
  assert.equal(capturedContext.text(), "hi");
  assert.equal(capturedContext.requestId, REQUEST_ID);

  // 请求结束后的迟到调用因 SDK 已销毁被拒绝。
  await assert.rejects(
    capturedContext.host.storage.set("late", "x"),
    (error) => error instanceof sdk.RunbaError && error.code === "unavailable",
  );

  // accepts 不匹配与处理器异常归一。
  await assert.rejects(
    command(baseRequest({ context: { kind: "number", text: "1" } })),
    (error) => error instanceof sdk.RunbaError && error.code === "unsupported-context",
  );
  const badResult = sdk.defineCommand(async () => undefined);
  await assert.rejects(
    badResult(baseRequest()),
    (error) => error instanceof sdk.RunbaError && error.code === "invalid-request",
  );
  const failing = sdk.defineCommand(async () => {
    throw new Error("handler\nfailed");
  });
  await assert.rejects(
    failing(baseRequest()),
    (error) =>
      error instanceof sdk.RunbaError &&
      error.code === "internal" &&
      error.message === "handler failed",
  );
  const coded = sdk.defineCommand(async () => {
    throw new sdk.RunbaError("not-found", "missing");
  });
  await assert.rejects(
    coded(baseRequest()),
    (error) => error instanceof sdk.RunbaError && error.code === "not-found",
  );

  // permissions 未配置时不做本地阻断；显式配置时拒绝未声明方法且不到达桥。
  const generic = sdk.defineCommand(async (ctx) => {
    const value = await ctx.host.storage.get("draft");
    return ctx.output.text(value ?? "");
  });
  assert.deepEqual(await generic(baseRequest()), { kind: "text", text: "stored" });
  const beforeDenied = calls.length;
  const denied = sdk.defineCommand({
    permissions: ["storage"],
    async run(ctx) {
      await ctx.host.clipboard.readText();
      return ctx.output.none();
    },
  });
  await assert.rejects(
    denied(baseRequest()),
    (error) => error instanceof sdk.RunbaError && error.code === "permission-denied",
  );
  assert.equal(calls.length, beforeDenied);

  delete globalThis.runbaMain;
  const noAuto = sdk.defineCommand({ autoRegister: false, run: async (ctx) => ctx.output.none() });
  assert.equal(globalThis.runbaMain, undefined);
  await noAuto(baseRequest());
  assert.equal(typeof noAuto.handler, "function");
});

test("script 入口没有 nsh 事件通道时明确返回 unsupported", () => {
  installScriptHost(async () => ({}));
  const s = sdk.createSDK();
  assert.throws(
    () => s.events.on(() => {}),
    (error) => error instanceof sdk.RunbaError && error.code === "unsupported",
  );
  assert.equal(typeof sdk.installScriptMain, "function");
});
