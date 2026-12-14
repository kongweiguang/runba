// @author kongweiguang

//! 编译期类型检查。运行期只做一次占位断言；真正的价值在 `npm run typecheck`:
//! 下面的对象字面量必须能赋给生成类型，错误组合必须被 `@ts-expect-error` 捕获。

import assert from "node:assert/strict";
import test from "node:test";

import type {
  Action,
  Catalog,
  Context,
  Manifest,
  ManifestCommand,
  Request,
  ResourceHandle,
  Response,
} from "../src/index.ts";

const handle: ResourceHandle = {
  id: "018f0c1e-7a2b-7c3d-8e4f-1234567890b1",
  kind: "image",
  name: "screenshot.png",
  mime: "image/png",
  size: 2048,
  origin: "clipboard",
};

const manifest: Manifest = {
  schemaVersion: 1,
  id: "runba.json-editor",
  name: "JSON 编辑器",
  version: "1.0.0",
  description: "JSON 格式化、压缩与校验",
  author: "Runba",
  license: "MIT",
  icon: "icon.png",
  apiVersion: 1,
  minHostVersion: "1.0.0",
  platforms: ["windows", "macos", "linux"],
  runtime: "nsh",
  entry: "dist/main.js",
  commands: [
    {
      id: "format",
      title: "JSON 格式化",
      keywords: ["json", "jsonfmt"],
      accepts: ["json", "text"],
      mode: "view",
    },
  ],
  permissions: ["clipboard.write", "storage"],
};

const command: ManifestCommand = manifest.commands[0]!;

const action: Action = { kind: "copy-text", text: "42" };
const context: Context = { kind: "image", handle };
const request: Request = {
  schemaVersion: 1,
  type: "request",
  requestId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
  instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
  generation: 3,
  pluginId: "runba.json-editor",
  commandId: "format",
  context: { kind: "text", text: "{\"a\":1}" },
  timeoutMs: 15000,
  locale: "zh-Hans",
};
const response: Response = {
  schemaVersion: 1,
  type: "response",
  status: "cancelled",
  requestId: request.requestId,
  instanceId: request.instanceId,
  generation: request.generation,
  cancelReason: "user",
};
const catalog: Catalog = {
  schemaVersion: 1,
  sequence: 42,
  plugins: [],
};

// @ts-expect-error open-url requires a url
const missingUrl: Action = { kind: "open-url" };
// @ts-expect-error text context cannot carry a handle payload
const wrongContext: Context = { kind: "text", text: "x", handle };
// @ts-expect-error wrong command mode
const wrongMode: ManifestCommand = { id: "x", title: "x", accepts: ["text"], mode: "open" };
// @ts-expect-error ok response requires output
const missingOutput: Response = {
  schemaVersion: 1,
  type: "response",
  status: "ok",
  requestId: request.requestId,
  instanceId: request.instanceId,
  generation: 3,
};

test("generated type literals compile", () => {
  assert.equal(manifest.runtime, "nsh");
  assert.equal(command.mode, "view");
  assert.equal(action.kind, "copy-text");
  assert.equal(context.kind, "image");
  assert.equal(response.status, "cancelled");
  assert.equal(catalog.plugins.length, 0);
  void missingUrl;
  void wrongContext;
  void wrongMode;
  void missingOutput;
});
