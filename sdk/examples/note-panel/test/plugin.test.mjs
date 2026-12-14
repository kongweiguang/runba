// @author kongweiguang

//! nsh 模板测试：校验清单与 nsh.json 能力边界，并确认真实 nsh build 产出纯 JS 且无字节码文件。

import assert from "node:assert/strict";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";

const root = process.env["RUNBA_PROJECT_ROOT"] ?? process.cwd();

test("nsh 清单与 nsh.json 只授权受控宿主通道", () => {
  const manifest = JSON.parse(readFileSync(join(root, "plugin.json"), "utf8"));
  const nshConfig = JSON.parse(readFileSync(join(root, "nsh.json"), "utf8"));
  assert.equal(manifest.runtime, "nsh");
  assert.equal(nshConfig.id, manifest.id);
  assert.deepEqual(nshConfig.capabilities.host, ["runba.host"]);
  assert.equal(nshConfig.capabilities.clipboard, undefined);
  assert.equal(nshConfig.capabilities.network, undefined);
  assert.equal(nshConfig.capabilities.fs, undefined);
});

test("nsh build 产物是纯 JS 且不含外部字节码", () => {
  const entry = join(root, "dist", "main.js");
  assert.equal(existsSync(entry), true, "runba test 应先构建 dist/main.js");
  const bytes = readFileSync(entry);
  assert.equal(bytes.includes(0), false, "入口不能包含 NUL/二进制字节");
  assert.notEqual(bytes[0], 0x1c, "入口不能是 QuickJS 字节码");
  const code = bytes.toString("utf8");
  assert.match(code, /nsh:rt|nsh/);
  const distFiles = readdirSync(join(root, "dist"));
  assert.equal(distFiles.some((name) => name.endsWith(".nshc")), false, "dist 不应残留 .nshc");
  assert.equal(distFiles.some((name) => name.endsWith(".map")), false, "dist 不应残留 source map");
});
