// @author kongweiguang

//! 在无 Node/DOM 的 `vm` 沙箱执行由真实 dist 编译产物打包出的单文件 IIFE，
//! 验证 script 入口自动注册 `globalThis.runbaMain`、只依赖 `runbaHost.call`，
//! 以及权限门、上下文/资源工具和敏感输出在受限全局中可运行。

import assert from "node:assert/strict";
import { test } from "node:test";
import vm from "node:vm";
import { bundlePluginForQuickJs } from "./helpers/bundle.mjs";

const REQUEST_ID = "018f0c1e-7a2b-7c3d-8e4f-1234567890ab";
const INSTANCE_ID = "018f0c1e-7a2b-7c3d-8e4f-1234567890ac";

/** 构造受限沙箱内执行的 v1 Request 样本。 */
function request(text) {
  return {
    schemaVersion: 1,
    type: "request",
    requestId: REQUEST_ID,
    instanceId: INSTANCE_ID,
    generation: 2,
    pluginId: "dev.runba.quickjs",
    commandId: "run",
    context: { kind: "text", text },
    timeoutMs: 15000,
    locale: "zh-Hans",
  };
}

test("真实 dist 打成的 script IIFE 可在无 DOM/Node 沙箱运行并自动安装 runbaMain", async () => {
  const pluginSource = `
    import { defineCommand, base64ToBytes, bytesToBase64, textOutput } from "@runba/sdk";

    defineCommand({
      id: "run",
      accepts: ["text", "json"],
      permissions: ["storage"],
      async run(ctx) {
        if (ctx.text() === "deny") {
          await ctx.host.clipboard.readText();
          return textOutput("unreachable");
        }
        const stored = await ctx.host.storage.get("draft");
        const info = await ctx.host.app.info();
        const globals = [
          typeof process,
          typeof Buffer,
          typeof document,
          typeof window,
          typeof fetch,
          typeof setTimeout,
        ];
        const roundtrip = bytesToBase64(base64ToBytes("aGVsbG8="));
        return textOutput(
          JSON.stringify({
            stored: stored ?? "",
            version: info.version,
            globals,
            roundtrip,
            context: ctx.text() ?? "",
          }),
          { sensitive: true },
        );
      },
    });
  `;
  const bundle = bundlePluginForQuickJs(pluginSource);
  assert.equal(bundle.modules.includes("nsh.js"), false);
  assert.equal(/require\(["']nsh["']\)/.test(bundle.source), false);

  const calls = [];
  const sandbox = {
    runbaHost: {
      async call(method, args) {
        calls.push({ method, args });
        switch (method) {
          case "storage.get":
            return { value: "saved" };
          case "app.info":
            return { version: "1.0.0", platform: "windows" };
          case "clipboard.readText":
            return { text: "should-not-be-called" };
          default:
            return {};
        }
      },
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(bundle.source, sandbox, { filename: "dist/main.js" });
  assert.equal(typeof sandbox.runbaMain, "function");

  const output = await sandbox.runbaMain(request("hello"));
  assert.equal(output.kind, "text");
  assert.equal(output.sensitive, true);
  const payload = JSON.parse(output.text);
  assert.equal(payload.stored, "saved");
  assert.equal(payload.version, "1.0.0");
  assert.equal(payload.roundtrip, "aGVsbG8=");
  assert.equal(payload.context, "hello");
  assert.deepEqual(payload.globals, [
    "undefined",
    "undefined",
    "undefined",
    "undefined",
    "undefined",
    "undefined",
  ]);
  assert.deepEqual(
    calls.map((call) => call.method),
    ["storage.get", "app.info"],
  );

  await assert.rejects(
    sandbox.runbaMain(request("deny")),
    (error) =>
      typeof error === "object" &&
      error !== null &&
      error.code === "permission-denied" &&
      String(error.message).includes("clipboard.read") &&
      calls.some((call) => call.method === "clipboard.readText") === false,
  );
});
