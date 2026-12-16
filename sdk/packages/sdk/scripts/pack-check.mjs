// @author kongweiguang

//! 独立打包验证：npm pack 到本包临时目录，检查 tarball 清单，
//! 解压到隔离 consumer 的 node_modules/@runba/sdk，并提供 mock nsh，
//! 实际从 tarball 导入 @runba/sdk 与 @runba/sdk/nsh 执行最小脚本与 NSH 调用。

import { spawnSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = dirname(here);
const tempRoot = join(packageRoot, "test", ".tmp");
mkdirSync(tempRoot, { recursive: true });
const work = mkdtempSync(join(tempRoot, "pack-"));

/** 执行子命令并统一失败输出；仅用于临时隔离目录中的打包与验证命令。 */
function run(command, args, options = {}) {
  const result = spawnSync(command, args, {
    encoding: "utf8",
    ...options,
  });
  if (result.status !== 0) {
    throw new Error(
      `命令失败：${command} ${args.join(" ")}\nstatus=${result.status}\nstdout=${result.stdout}\nstderr=${result.stderr}`,
    );
  }
  return result;
}

try {
  const packageJson = JSON.parse(readFileSync(join(packageRoot, "package.json"), "utf8"));
  if (packageJson.name !== "@runba/sdk" || packageJson.version !== "0.1.0") {
    throw new Error("package.json 必须是 @runba/sdk 0.1.0");
  }
  if (packageJson.dependencies !== undefined && Object.keys(packageJson.dependencies).length > 0) {
    throw new Error("公开 SDK 不应声明外部 dependencies；应复用包内 vendor/contracts");
  }

  // 优先用当前 Node 同目录的 npm-cli.js，避免 Windows shell 转义与弃用警告；
  // 找不到时才回退到系统 npm 命令。
  const npmCliCandidates = [
    join(dirname(dirname(process.execPath)), "node_modules", "npm", "bin", "npm-cli.js"),
    join(dirname(process.execPath), "node_modules", "npm", "bin", "npm-cli.js"),
  ];
  const npmCli = npmCliCandidates.find((candidate) => existsSync(candidate));
  const packResult =
    npmCli !== undefined
      ? run(process.execPath, [npmCli, "pack", "--json", "--pack-destination", work], {
          cwd: packageRoot,
        })
      : run(
          process.platform === "win32" ? "npm.cmd" : "npm",
          ["pack", "--json", "--pack-destination", work],
          { cwd: packageRoot, shell: process.platform === "win32" },
        );
  let packMeta;
  try {
    packMeta = JSON.parse(packResult.stdout.trim());
  } catch (error) {
    throw new Error(`无法解析 npm pack --json 输出：${packResult.stdout}\n${packResult.stderr}`);
  }
  if (!Array.isArray(packMeta) || packMeta.length !== 1) {
    throw new Error(`npm pack 应产生一个 tarball：${packResult.stdout}`);
  }
  const filename = packMeta[0].filename;
  const tarball = join(work, filename);
  if (!existsSync(tarball)) {
    throw new Error(`未找到打包产物：${tarball}`);
  }
  const packedFiles = packMeta[0].files.map((entry) => entry.path.replaceAll("\\", "/"));
  const required = [
    "package.json",
    "README.md",
    "dist/index.js",
    "dist/index.d.ts",
    "dist/nsh.js",
    "dist/nsh.d.ts",
    "dist/vendor/contracts/index.js",
    "dist/vendor/contracts/index.d.ts",
  ];
  for (const file of required) {
    if (!packedFiles.includes(file)) {
      throw new Error(`tarball 缺少必需文件：${file}；实际=${packedFiles.join(", ")}`);
    }
  }
  for (const file of packedFiles) {
    if (file.startsWith("src/") || file.startsWith("test/") || file.startsWith("scripts/")) {
      throw new Error(`tarball 不应包含开发文件：${file}`);
    }
  }

  const tarList = run("tar", ["-tzf", tarball]).stdout
    .split(/\r?\n/)
    .filter((line) => line.length > 0);
  if (!tarList.some((line) => line.endsWith("dist/nsh.js"))) {
    throw new Error("tar 清单缺少 dist/nsh.js");
  }
  if (tarList.some((line) => line.includes("/src/") || line.includes("/test/"))) {
    throw new Error("tar 清单包含开发源码或测试");
  }

  const extractDir = join(work, "extract");
  const consumer = join(work, "consumer");
  mkdirSync(extractDir, { recursive: true });
  mkdirSync(join(consumer, "node_modules", "@runba"), { recursive: true });
  run("tar", ["-xzf", tarball, "-C", extractDir]);
  const extracted = join(extractDir, "package");
  const sdkTarget = join(consumer, "node_modules", "@runba", "sdk");
  cpSync(extracted, sdkTarget, { recursive: true });
  // 独立 consumer 也要有自己的 package.json，避免 Node 向上找到本包 package.json
  // 并按 self-reference 错误解析 @runba/sdk；这正模拟真实独立项目的安装布局。
  writeFileSync(
    join(consumer, "package.json"),
    JSON.stringify({ name: "runba-sdk-pack-consumer", private: true, type: "module" }),
  );

  const nshTarget = join(consumer, "node_modules", "nsh");
  mkdirSync(nshTarget, { recursive: true });
  writeFileSync(
    join(nshTarget, "package.json"),
    JSON.stringify({ name: "nsh", version: "0.0.0-pack", type: "module", exports: "./index.js" }),
  );
  writeFileSync(
    join(nshTarget, "index.js"),
    `export const host = {
  get params() { return globalThis.__runbaNshPackState.params; },
  call(name, payload, options) {
    return globalThis.__runbaNshPackState.call(name, payload, options);
  },
  on(name, listener) {
    globalThis.__runbaNshPackState.listeners.push({ name, listener });
    return () => {};
  },
  off() {},
};
`,
  );

  writeFileSync(
    join(consumer, "run.mjs"),
    `import assert from "node:assert/strict";
import { defineCommand, textOutput } from "@runba/sdk";
import { createSDK as createNshSDK } from "@runba/sdk/nsh";

const calls = [];
globalThis.runbaHost = {
  async call(method, args) {
    calls.push({ method, args });
    if (method === "storage.get") return { value: "from-tarball" };
    return {};
  },
};
delete globalThis.runbaMain;
defineCommand({
  accepts: ["text"],
  permissions: ["storage"],
  async run(ctx) {
    const value = await ctx.host.storage.get("draft");
    return textOutput(ctx.text() + ":" + (value ?? ""), { sensitive: true });
  },
});
assert.equal(typeof globalThis.runbaMain, "function");
const output = await globalThis.runbaMain({
  schemaVersion: 1,
  type: "request",
  requestId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
  instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
  generation: 1,
  pluginId: "dev.pack",
  commandId: "run",
  context: { kind: "text", text: "hi" },
});
assert.equal(output.kind, "text");
assert.equal(output.text, "hi:from-tarball");
assert.equal(output.sensitive, true);
assert.deepEqual(calls, [{ method: "storage.get", args: { key: "draft" } }]);

const state = {
  params: {
    requestId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
    instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
    generation: 2,
    pluginId: "dev.pack",
    commandId: "view",
    context: { kind: "empty" },
  },
  calls: [],
  listeners: [],
  async call(name, payload, options) {
    this.calls.push({ name, payload, options });
    return {
      schemaVersion: 1,
      type: "host-call-result",
      status: "ok",
      callId: payload.callId,
      requestId: payload.requestId,
      instanceId: payload.instanceId,
      generation: payload.generation,
      result: { version: "0.1.0", platform: "windows" },
    };
  },
};
globalThis.__runbaNshPackState = state;
const sdk = createNshSDK();
const info = await sdk.host.call("app.info");
assert.deepEqual(info, { version: "0.1.0", platform: "windows" });
assert.equal(state.calls.length, 1);
assert.equal(state.calls[0].name, "runba.host");
assert.equal(state.calls[0].payload.method, "app.info");
console.log("PACK_OK");
`,
  );

  const runResult = run(process.execPath, ["run.mjs"], { cwd: consumer });
  if (!runResult.stdout.includes("PACK_OK")) {
    throw new Error(`独立 consumer 未输出 PACK_OK：${runResult.stdout}\n${runResult.stderr}`);
  }
  console.log(`@runba/sdk tarball 验证通过：${filename}（${packedFiles.length} 个文件）`);
} finally {
  rmSync(work, { recursive: true, force: true });
}
