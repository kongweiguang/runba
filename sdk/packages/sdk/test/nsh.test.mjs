// @author kongweiguang

//! 真实编译产物 `dist/nsh.js` 的 NSH 入口验证：在隔离临时包结构中提供
//! mock `nsh` 模块，检查唯一 `runba.host` 信封、随机 callId、关联校验、
//! 权限门、错误映射、runba.event 订阅过滤、退订与销毁后清理。

import assert from "node:assert/strict";
import { after, test } from "node:test";
import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = join(here, "..");
const tempRoot = join(here, ".tmp");
mkdirSync(tempRoot, { recursive: true });
const fixtureRoot = mkdtempSync(join(tempRoot, "nsh-"));
const sdkPackageRoot = join(fixtureRoot, "node_modules", "@runba", "sdk");
const nshPackageRoot = join(fixtureRoot, "node_modules", "nsh");
mkdirSync(sdkPackageRoot, { recursive: true });
mkdirSync(nshPackageRoot, { recursive: true });
cpSync(join(packageRoot, "dist"), join(sdkPackageRoot, "dist"), { recursive: true });
cpSync(join(packageRoot, "package.json"), join(sdkPackageRoot, "package.json"));
writeFileSync(
  join(nshPackageRoot, "package.json"),
  JSON.stringify({
    name: "nsh",
    version: "0.0.0-test",
    type: "module",
    exports: "./index.js",
  }),
);
writeFileSync(
  join(nshPackageRoot, "index.js"),
  `export const host = {
  get params() { return globalThis.__runbaNshTestState.params; },
  call(name, payload, options) {
    return globalThis.__runbaNshTestState.call(name, payload, options);
  },
  on(name, listener) {
    const state = globalThis.__runbaNshTestState;
    const entry = { name, listener };
    state.listeners.push(entry);
    return () => {
      const index = state.listeners.indexOf(entry);
      if (index >= 0) state.listeners.splice(index, 1);
    };
  },
  off(name, listener) {
    const state = globalThis.__runbaNshTestState;
    const index = state.listeners.findIndex((item) => item.name === name && item.listener === listener);
    if (index >= 0) state.listeners.splice(index, 1);
  },
};
`,
);
const nshModule = await import(pathToFileURL(join(sdkPackageRoot, "dist", "nsh.js")).href);

after(() => {
  delete globalThis.__runbaNshTestState;
  rmSync(fixtureRoot, { recursive: true, force: true });
});

const REQUEST_ID = "018f0c1e-7a2b-7c3d-8e4f-1234567890ab";
const INSTANCE_ID = "018f0c1e-7a2b-7c3d-8e4f-1234567890ac";
const HANDLE_ID = "018f0c1e-7a2b-7c3d-8e4f-1234567890ad";
const THEME_SUB = "018f0c1e-7a2b-7c3d-8e4f-1234567890ae";
const TINY_PNG_BASE64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const CLIP_SUB = "018f0c1e-7a2b-7c3d-8e4f-1234567890af";

/** 构造 NSH host.params 样本，固定实例与代次以验证 SDK 冻结关联。 */
function baseParams(overrides = {}) {
  return {
    requestId: REQUEST_ID,
    instanceId: INSTANCE_ID,
    generation: 3,
    pluginId: "dev.runba.nsh",
    commandId: "panel",
    context: { kind: "text", text: "nsh-input" },
    locale: "zh-Hans",
    ...overrides,
  };
}

/** 按请求信封构造合法 HostCallResult 成功回执，便于逐项覆盖错误分支。 */
function okResult(envelope, result) {
  return {
    schemaVersion: 1,
    type: "host-call-result",
    status: "ok",
    callId: envelope.callId,
    requestId: envelope.requestId,
    instanceId: envelope.instanceId,
    generation: envelope.generation,
    result,
  };
}

/** 构造与调用关联一致的 HostCallResult 错误回执。 */
function errorResult(envelope, error) {
  return {
    schemaVersion: 1,
    type: "host-call-result",
    status: "error",
    callId: envelope.callId,
    requestId: envelope.requestId,
    instanceId: envelope.instanceId,
    generation: envelope.generation,
    error,
  };
}

/** 安装可替换的 mock nsh host 状态，记录 host.call 并支持向 runba.event 监听者投递事件。 */
function installNshState(handler, params = baseParams()) {
  const calls = [];
  const listeners = [];
  const state = {
    params,
    calls,
    listeners,
    call(name, payload, options) {
      calls.push({ name, payload, options });
      return handler(name, payload, options, calls.length);
    },
    emit(event) {
      for (const entry of [...listeners]) {
        if (entry.name === "runba.event") entry.listener(event);
      }
    },
  };
  globalThis.__runbaNshTestState = state;
  return state;
}

const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

test("NSH createSDK 冻结 host.params，只经 runba.host 发送完整关联信封", async () => {
  const state = installNshState(async (_name, envelope) => {
    switch (envelope.method) {
      case "app.info":
        return okResult(envelope, { version: "1.0.0", platform: "windows" });
      case "storage.get":
        return okResult(envelope, { value: "saved" });
      case "storage.set":
        return okResult(envelope, {});
      case "clipboard.history":
        return okResult(envelope, {
          result: JSON.stringify({ ok: true, echoed: JSON.parse(envelope.args.payload) }),
        });
      case "app.openUrl":
        return okResult(envelope, { opened: true });
      case "clipboard.writePng":
        return okResult(envelope, {});
      default:
        return okResult(envelope, {});
    }
  });
  const sdk = nshModule.createSDK({ permissions: ["storage"] });
  assert.equal(sdk.runtime, "nsh");
  assert.equal(Object.isFrozen(sdk.request), true);
  assert.equal(sdk.context.kind, "text");
  assert.equal(sdk.context.text(), "nsh-input");
  assert.deepEqual(sdk.request.context, { kind: "text", text: "nsh-input" });

  // 创建后篡改宿主参数对象，SDK 仍只用冻结的关联值。
  state.params.requestId = "00000000-0000-4000-8000-000000000001";
  state.params.generation = 99;

  const info = await sdk.host.call("app.info");
  assert.deepEqual(info, { version: "1.0.0", platform: "windows" });
  const first = state.calls.at(-1);
  assert.equal(first.name, "runba.host");
  assert.equal(first.options, undefined);
  assert.equal(first.payload.schemaVersion, 1);
  assert.equal(first.payload.type, "host-call");
  assert.equal(first.payload.requestId, REQUEST_ID);
  assert.equal(first.payload.instanceId, INSTANCE_ID);
  assert.equal(first.payload.generation, 3);
  assert.equal(first.payload.method, "app.info");
  assert.deepEqual(first.payload.args, {});
  assert.match(first.payload.callId, UUID_V4);

  await sdk.host.call("app.info", { timeoutMs: 0 });
  const second = state.calls.at(-1);
  assert.deepEqual(second.options, { timeout: 0 });
  assert.notEqual(second.payload.callId, first.payload.callId);

  assert.equal(await sdk.host.storage.get("draft"), "saved");
  assert.deepEqual(state.calls.at(-1).payload.args, { key: "draft" });
  await sdk.host.storage.set("draft", "next", { timeoutMs: 250 });
  assert.deepEqual(state.calls.at(-1).payload.args, { key: "draft", value: "next" });
  assert.deepEqual(state.calls.at(-1).options, { timeout: 250 });

  // 剪贴板历史公开 API 经 NSH 信封发送有界 JSON 负载并解析对象回执。
  const historySdk = nshModule.createSDK({ permissions: ["clipboard.watch"] });
  assert.equal(historySdk.clipboard, historySdk.host.clipboard);
  assert.deepEqual(await historySdk.clipboard.history({ op: "status", payload: { probe: 1 } }), {
    ok: true,
    echoed: { probe: 1 },
  });
  assert.equal(state.calls.at(-1).payload.method, "clipboard.history");
  assert.deepEqual(state.calls.at(-1).payload.args, {
    op: "status",
    payload: JSON.stringify({ probe: 1 }),
  });

  // 未声明权限的方法在本地门被拒且不发送任何 host.call。
  const before = state.calls.length;
  await assert.rejects(
    sdk.host.clipboard.readText(),
    (error) => error instanceof nshModule.RunbaError && error.code === "permission-denied",
  );
  assert.equal(state.calls.length, before);

  const writer = nshModule.createSDK({ permissions: ["clipboard.write", "files.open"] });
  await writer.host.clipboard.writeText("secret", { sensitive: true });
  assert.deepEqual(state.calls.at(-1).payload.args, { text: "secret", sensitive: true });
  const image = {
    id: HANDLE_ID,
    kind: "image",
    name: "a.png",
    mime: "image/png",
    size: 5,
    origin: "clipboard",
  };
  await writer.host.clipboard.writeImage(image, { sensitive: true });
  assert.deepEqual(state.calls.at(-1).payload.args, { handleId: HANDLE_ID, sensitive: true });
  assert.equal(sdk.app, sdk.host.app);
  assert.equal(await sdk.app.openUrl("https://example.com/runba"), true);
  assert.equal(state.calls.at(-1).payload.method, "app.openUrl");
  assert.deepEqual(state.calls.at(-1).payload.args, { url: "https://example.com/runba" });
  assert.equal(await writer.clipboard.writePng(TINY_PNG_BASE64, { sensitive: true }), undefined);
  assert.equal(state.calls.at(-1).payload.method, "clipboard.writePng");
  assert.deepEqual(state.calls.at(-1).payload.args, {
    base64: TINY_PNG_BASE64,
    sensitive: true,
  });
});

test("NSH 回执错误、非法关联与非法外壳均转为稳定错误", async () => {
  let mode = "error";
  const state = installNshState(async (_name, envelope) => {
    if (envelope.method === "storage.get") {
      if (mode === "error") {
        return errorResult(envelope, {
          code: "not-found",
          message: "gone\nnow",
          retryable: true,
        });
      }
      if (mode === "bad-code") {
        return errorResult(envelope, { code: "not-valid-code", message: "bad" });
      }
      if (mode === "bad-call-id") {
        const result = okResult(envelope, { value: "x" });
        result.callId = "018f0c1e-7a2b-7c3d-8e4f-1234567890ff";
        return result;
      }
      if (mode === "bad-request-id") {
        const result = okResult(envelope, { value: "x" });
        result.requestId = "018f0c1e-7a2b-7c3d-8e4f-1234567890ff";
        return result;
      }
      if (mode === "bad-generation") {
        const result = okResult(envelope, { value: "x" });
        result.generation = 4;
        return result;
      }
      if (mode === "bad-status") {
        const result = okResult(envelope, { value: "x" });
        result.status = "maybe";
        return result;
      }
      if (mode === "bad-envelope") {
        return { ...okResult(envelope, { value: "x" }), schemaVersion: 2 };
      }
      if (mode === "bad-result") {
        return okResult(envelope, null);
      }
      if (mode === "reject") {
        const error = new Error("nsh\ntimeout");
        error.code = "ETIMEDOUT";
        throw error;
      }
      return okResult(envelope, { value: "ok" });
    }
    return okResult(envelope, {});
  });
  const sdk = nshModule.createSDK({ permissions: ["storage"] });
  await assert.rejects(
    sdk.host.storage.get("x"),
    (error) =>
      error instanceof nshModule.RunbaHostError &&
      error.code === "not-found" &&
      error.message === "gone now" &&
      error.retryable === true,
  );
  mode = "bad-code";
  await assert.rejects(
    sdk.host.storage.get("x"),
    (error) => error instanceof nshModule.RunbaHostError && error.code === "internal",
  );
  for (const correlationMode of ["bad-call-id", "bad-request-id", "bad-generation"]) {
    mode = correlationMode;
    await assert.rejects(
      sdk.host.storage.get("x"),
      (error) => error instanceof nshModule.RunbaHostError && error.code === "internal",
    );
  }
  for (const malformedMode of ["bad-status", "bad-envelope", "bad-result"]) {
    mode = malformedMode;
    await assert.rejects(
      sdk.host.storage.get("x"),
      (error) => error instanceof nshModule.RunbaHostError && error.code === "internal",
    );
  }
  mode = "reject";
  await assert.rejects(
    sdk.host.storage.get("x"),
    (error) =>
      error instanceof nshModule.RunbaHostError &&
      error.code === "timeout" &&
      error.retryable === true,
  );
  mode = "ok";
  assert.equal(await sdk.host.storage.get("x"), "ok");
  assert.equal(state.calls.every((call) => call.name === "runba.host"), true);

  // host.params 缺少合法关联字段时拒绝创建 SDK。
  installNshState(async (_name, envelope) => okResult(envelope, {}), {
    ...baseParams(),
    requestId: "not-a-uuid",
  });
  assert.throws(
    () => nshModule.createSDK(),
    (error) => error instanceof nshModule.RunbaError && error.code === "invalid-request",
  );
  installNshState(async (_name, envelope) => okResult(envelope, {}), {
    ...baseParams(),
    generation: 0,
  });
  assert.throws(
    () => nshModule.createSDK(),
    (error) => error instanceof nshModule.RunbaError && error.code === "invalid-request",
  );
});

test("NSH 主题/剪贴板订阅按实例、代次和订阅 ID 过滤，销毁后全部清理", async () => {
  let holdResolve;
  let holdCall = false;
  const state = installNshState(async (_name, envelope) => {
    switch (envelope.method) {
      case "theme.subscribe":
        return okResult(envelope, { subscriptionId: THEME_SUB });
      case "clipboard.subscribe":
        return okResult(envelope, { subscriptionId: CLIP_SUB });
      case "app.info":
        if (holdCall) {
          return await new Promise((resolve) => {
            holdResolve = () => resolve(okResult(envelope, { version: "1.0.0", platform: "windows" }));
          });
        }
        return okResult(envelope, { version: "1.0.0", platform: "windows" });
      default:
        return okResult(envelope, {});
    }
  });
  const sdk = nshModule.createSDK({ permissions: ["clipboard.watch"] });
  const themes = [];
  const unsubTheme = await sdk.subscribeTheme((event) => themes.push(event));
  assert.equal(state.listeners.length, 1);
  const baseEvent = {
    schemaVersion: 1,
    type: "event",
    instanceId: INSTANCE_ID,
    generation: 3,
    subscriptionId: THEME_SUB,
    kind: "theme.changed",
    dark: true,
  };
  state.emit(baseEvent);
  state.emit({ ...baseEvent, generation: 4 });
  state.emit({ ...baseEvent, instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ff" });
  state.emit({ ...baseEvent, subscriptionId: CLIP_SUB });
  state.emit(null);
  state.emit({ ...baseEvent, kind: "clipboard.changed" });
  assert.equal(themes.length, 1);
  assert.equal(themes[0].dark, true);

  await unsubTheme();
  const unsubscribeCall = state.calls.find((call) => call.payload.method === "theme.unsubscribe");
  assert.deepEqual(unsubscribeCall.payload.args, { subscriptionId: THEME_SUB });
  assert.equal(state.listeners.length, 0);
  state.emit(baseEvent);
  assert.equal(themes.length, 1);

  const clips = [];
  const generic = [];
  const unsubClip = await sdk.subscribeClipboard((event) => clips.push(event));
  const offGeneric = sdk.events.on("clipboard.changed", (event) => generic.push(event));
  assert.equal(state.listeners.length, 1);
  const clipEvent = {
    schemaVersion: 1,
    type: "event",
    instanceId: INSTANCE_ID,
    generation: 3,
    subscriptionId: CLIP_SUB,
    kind: "clipboard.changed",
    entryKind: "text",
    text: "copied",
    sensitive: true,
  };
  state.emit(clipEvent);
  state.emit({ ...clipEvent, subscriptionId: THEME_SUB });
  assert.equal(clips.length, 1);
  assert.equal(clips[0].sensitive, true);
  // 通用事件监听看到所有通过实例/代次校验的剪贴板事件，订阅 ID 过滤属于 subscribeClipboard。
  assert.equal(generic.length, 2);
  await unsubClip();
  offGeneric();
  assert.equal(state.listeners.length, 0);

  holdCall = true;
  const pending = sdk.host.app.info();
  await Promise.resolve();
  sdk.dispose("unmount");
  assert.equal(sdk.disposed, true);
  holdResolve();
  await assert.rejects(
    pending,
    (error) => error instanceof nshModule.RunbaError && error.code === "unavailable",
  );
  const countAfterDispose = state.calls.length;
  await assert.rejects(
    sdk.host.app.info(),
    (error) => error instanceof nshModule.RunbaError && error.code === "unavailable",
  );
  assert.equal(state.calls.length, countAfterDispose);
  state.emit(baseEvent);
  assert.equal(themes.length, 1);
  assert.equal(clips.length, 1);
  assert.equal(typeof nshModule.defineCommand, "function");
  assert.equal(typeof nshModule.textOutput, "function");
});
