// @author kongweiguang

//! 安装契约测试：CLI 只通过宿主桥预检/确认写入临时隔离根；覆盖更新、权限新增、
//! 非交互确认拒绝、非临时根拒绝、外部宿主桥协议与错误路径。

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { spawn } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createInterface } from "node:readline";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
import {
  cleanupWorkspace,
  copyTemplate,
  makeWorkspace,
  parseJsonOutput,
  packageRoot,
  runCli,
} from "./helpers.mjs";

const bridgePath = join(packageRoot, "dist", "isolated-host-bridge.js");
const repoRoot = join(packageRoot, "..", "..", "..");

/** 查找当前仓库构建出的真实 runba-plugin-host；不存在时用于跳过条件测试。 */
function findRepoHostBridge() {
  const names = process.platform === "win32" ? ["runba-plugin-host.exe", "runba-plugin-host"] : ["runba-plugin-host"];
  for (const profile of ["debug", "release"]) {
    for (const name of names) {
      const candidate = join(repoRoot, "target", profile, name);
      if (existsSync(candidate)) return candidate;
    }
  }
  return undefined;
}
const repoHostBridge = findRepoHostBridge();

/** 读取模板/项目 package 文件；测试只操作系统临时目录中的副本。 */
function readJson(path) {
  return JSON.parse(readFileSync(path, "utf8"));
}

/** 打包指定临时项目并返回解析后的 PackReport。 */
function packProjectCli(projectRoot, extraArgs = []) {
  const packed = runCli(["pack", projectRoot, "--json", ...extraArgs]);
  assert.equal(packed.code, 0, packed.stderr);
  return parseJsonOutput(packed);
}

test("隔离参考桥安装 script 到临时根，更新保留数据并展示权限差异", () => {
  const workspace = makeWorkspace("install-update");
  try {
    const project = copyTemplate("script", join(workspace, "project"));
    const iso = join(workspace, "iso");
    const firstPack = packProjectCli(project.root);
    const first = runCli([
      "install",
      firstPack.file,
      "--isolated-root",
      iso,
      "--reference-bridge",
      "--yes",
      "--json",
    ]);
    assert.equal(first.code, 0, first.stderr);
    const firstReport = parseJsonOutput(first);
    assert.equal(firstReport.ok, true);
    assert.equal(firstReport.hostBridgeKind, "reference");
    assert.match(firstReport.hostBridge, /test-only/);
    assert.equal(firstReport.receipt.plugin_id, "dev.example.test-script");
    assert.equal(firstReport.receipt.version, "1.0.0");
    assert.equal(firstReport.receipt.state, "active");
    assert.equal(firstReport.receipt.install_dir.startsWith(iso), true);
    assert.equal(firstReport.receipt.data_dir.startsWith(iso), true);
    assert.deepEqual(firstReport.preflight.required_approval, ["storage"]);
    assert.equal(readdirSync(iso).length > 0, true);
    const registryPath = join(iso, "runba-test", "data", "plugins", "registry.json");
    assert.ok(existsSync(registryPath));
    const registry1 = readJson(registryPath);
    assert.equal(registry1.revision, 1);
    assert.equal(registry1.plugins["dev.example.test-script"].epoch, 1);
    assert.ok(
      existsSync(join(firstReport.receipt.install_dir, "plugin.json")),
      "版本目录应解包 plugin.json",
    );
    assert.equal(
      existsSync(join(firstReport.receipt.install_dir, "dist", "main.js")),
      true,
    );
    // 写入用户数据标记，验证更新不会删除 data 目录。
    writeFileSync(join(firstReport.receipt.data_dir, "user-data.txt"), "keep", "utf8");

    const manifestPath = join(project.root, "plugin.json");
    const manifest = readJson(manifestPath);
    manifest.version = "1.1.0";
    manifest.permissions = ["storage", "clipboard.write"];
    writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
    const secondPack = packProjectCli(project.root);
    const second = runCli([
      "install",
      secondPack.file,
      "--isolated-root",
      iso,
      "--reference-bridge",
      "--yes",
      "--json",
    ]);
    assert.equal(second.code, 0, second.stderr);
    const secondReport = parseJsonOutput(second);
    assert.equal(secondReport.receipt.version, "1.1.0");
    assert.equal(secondReport.receipt.previous_version, "1.0.0");
    assert.deepEqual(secondReport.preflight.permission_diff.added, ["clipboard.write"]);
    assert.deepEqual(secondReport.preflight.permission_diff.unchanged, ["storage"]);
    assert.deepEqual(secondReport.preflight.required_approval, ["storage", "clipboard.write"]);
    assert.equal(readFileSync(join(secondReport.receipt.data_dir, "user-data.txt"), "utf8"), "keep");
    const registry2 = readJson(registryPath);
    assert.equal(registry2.revision, 2);
    assert.equal(registry2.plugins["dev.example.test-script"].epoch, 2);
    const versionsDir = join(iso, "runba-test", "data", "plugins", "dev.example.test-script", "versions");
    assert.equal(readdirSync(versionsDir).length, 1, "升级后旧版本目录应清理");
    assert.equal(readdirSync(versionsDir)[0].startsWith("1.1.0-"), true);
    assert.equal(existsSync(join(secondReport.receipt.install_dir, "dist", "main.js")), true);
  } finally {
    cleanupWorkspace(workspace);
  }
});

test("非交互未传 --yes 拒绝确认且隔离根外拒绝安装", () => {
  const workspace = makeWorkspace("install-guard");
  try {
    const project = copyTemplate("action", join(workspace, "project"));
    const pack = packProjectCli(project.root);
    const iso = join(workspace, "iso");
    const noYes = runCli([
      "install",
      pack.file,
      "--isolated-root",
      iso,
      "--reference-bridge",
      "--json",
    ]);
    assert.equal(noYes.code, 2);
    assert.match(noYes.stderr, /confirmation-required/);
    const registryPath = join(iso, "runba-test", "data", "plugins", "registry.json");
    assert.equal(existsSync(registryPath), false, "未确认不得写注册表");
    const outside = join(packageRoot, ".runba-not-allowed-root");
    rmSync(outside, { recursive: true, force: true });
    const escaped = runCli([
      "install",
      pack.file,
      "--isolated-root",
      outside,
      "--reference-bridge",
      "--yes",
      "--json",
    ]);
    assert.equal(escaped.code, 2);
    assert.match(escaped.stderr, /invalid-isolated-root/);
    assert.equal(existsSync(outside), false);
  } finally {
    cleanupWorkspace(workspace);
  }
});

test("缺失真实宿主桥时安装失败并指引构建/指定，不回落静态参考实现", () => {
  const workspace = makeWorkspace("install-missing-bridge");
  try {
    const project = copyTemplate("action", join(workspace, "project"));
    const pack = packProjectCli(project.root);
    const iso = join(workspace, "iso");
    const missing = join(workspace, "missing", "runba-plugin-host.exe");
    const result = runCli(
      ["install", pack.file, "--isolated-root", iso, "--yes", "--json"],
      { env: { RUNBA_HOST_BRIDGE: missing } },
    );
    assert.equal(result.code, 1);
    const error = JSON.parse(result.stderr.trim());
    assert.equal(error.error.code, "host-bridge-unavailable");
    assert.match(error.error.message, /cargo build -p runba-plugin-host/);
    assert.match(error.error.message, /--host-bridge/);
    assert.equal(existsSync(join(iso, "runba-test", "data", "plugins", "registry.json")), false);
    const conflict = runCli([
      "install",
      pack.file,
      "--isolated-root",
      iso,
      "--host-bridge",
      repoHostBridge ?? join(workspace, "fake-host.exe"),
      "--reference-bridge",
      "--yes",
      "--json",
    ]);
    assert.equal(conflict.code, 2);
    assert.match(conflict.stderr, /invalid-option/);
  } finally {
    cleanupWorkspace(workspace);
  }
});

test(
  "默认定位当前仓库构建的真实 runba-plugin-host 完成隔离预检确认",
  { skip: repoHostBridge === undefined ? "当前仓库尚未构建 real runba-plugin-host" : false },
  () => {
    const workspace = makeWorkspace("install-real-bridge");
    try {
      const project = copyTemplate("action", join(workspace, "project"));
      const pack = packProjectCli(project.root);
      const iso = join(workspace, "iso");
      const result = runCli(
        ["install", pack.file, "--isolated-root", iso, "--yes", "--json"],
        { env: { RUNBA_HOST_BRIDGE: "" } },
      );
      assert.equal(result.code, 0, result.stderr);
      const report = parseJsonOutput(result);
      assert.equal(report.ok, true);
      assert.equal(report.hostBridgeKind, "repo-build");
      assert.match(report.hostBridge, /runba-plugin-host(?:\.exe)?$/u);
      assert.equal(report.hostBridge.includes("test-only"), false);
      assert.equal(report.receipt.state, "active");
      assert.equal(report.receipt.install_dir.startsWith(iso), true);
      assert.equal(report.receipt.data_dir.startsWith(iso), true);
      assert.ok(
        existsSync(join(iso, "runba-test", "data", "plugins", "registry.json")),
        "真实 P11 宿主应在隔离根写入注册表",
      );
    } finally {
      cleanupWorkspace(workspace);
    }
  },
);

test("隔离参考桥拒绝不完整权限确认并保持预检令牌", async () => {
  const workspace = makeWorkspace("bridge-perms");
  try {
    const project = copyTemplate("script", join(workspace, "project"));
    const pack = packProjectCli(project.root);
    const iso = join(workspace, "iso");
    const child = spawn(process.execPath, [bridgePath, "--isolated-root", iso], {
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    });
    const lines = createInterface({ input: child.stdout });
    const responses = [];
    lines.on("line", (line) => responses.push(JSON.parse(line)));
    const send = (request) => child.stdin.write(`${JSON.stringify(request)}\n`);
    const waitResponse = async (count) => {
      const started = Date.now();
      while (responses.length < count) {
        if (Date.now() - started > 5000) throw new Error("桥响应超时");
        await new Promise((resolvePromise) => setTimeout(resolvePromise, 20));
      }
      return responses[count - 1];
    };
    send({ id: "1", action: "preflight", packagePath: pack.file });
    const preflight = await waitResponse(1);
    assert.equal(preflight.ok, true);
    const preflightId = preflight.result.preflight_id;
    send({ id: "2", action: "confirm", preflightId, approvedPermissions: [] });
    const rejected = await waitResponse(2);
    assert.equal(rejected.ok, false);
    assert.equal(rejected.error.code, "permissions-not-approved");
    send({ id: "3", action: "confirm", preflightId, approvedPermissions: ["storage"] });
    const accepted = await waitResponse(3);
    assert.equal(accepted.ok, true);
    assert.equal(accepted.result.version, "1.0.0");
    child.stdin.end();
    await new Promise((resolvePromise) => child.once("exit", resolvePromise));
  } finally {
    cleanupWorkspace(workspace);
  }
});

/** 生成一个实现 NDJSON 契约的假外部宿主桥，用于验证 CLI 接线而不触碰正式安装器。 */
function writeFakeBridge(workspace, manifest, mode) {
  const manifestJson = JSON.stringify(manifest);
  const source = `#!/usr/bin/env node
// @author kongweiguang
// 测试用外部宿主桥：只响应 preflight/confirm，不访问真实目录。
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
const args = process.argv.slice(2);
const rootIndex = args.indexOf("--isolated-root");
const root = rootIndex >= 0 ? args[rootIndex + 1] : process.env.RUNBA_ISOLATED_ROOT;
const manifest = ${manifestJson};
const mode = ${JSON.stringify(mode)};
const rl = createInterface({ input: process.stdin });
let chain = Promise.resolve();
rl.on("line", (line) => {
  chain = chain.then(() => {
    const req = JSON.parse(line);
    if (req.action === "shutdown") {
      process.stdout.write(JSON.stringify({ id: req.id, ok: true, result: {} }) + "\\n");
      return;
    }
    if (req.action === "preflight") {
      process.stdout.write(JSON.stringify({
        id: req.id,
        ok: true,
        result: {
          preflight_id: "fake-preflight-1",
          manifest,
          package: { sha256: "a".repeat(64), size: 10, file_count: 2, unpacked_size: 20 },
          source: { kind: "local", origin: "fake.runba", official: false, publisher_id: null, publisher_name: null },
          permissions: manifest.permissions.map((p) => ({ permission: p, base: p, argument: null, grant: "install", mediation: "isolated", description: "fake" })),
          permission_diff: { added: manifest.permissions, removed: [], unchanged: [], previously_revoked: [] },
          required_approval: manifest.permissions,
          warnings: ["fake bridge"],
          created_at_unix_ms: 1
        }
      }) + "\\n");
      return;
    }
    if (req.action === "confirm") {
      if (JSON.stringify(req.approvedPermissions) !== JSON.stringify(manifest.permissions)) {
        process.stdout.write(JSON.stringify({ id: req.id, ok: false, error: { code: "permissions-not-approved", message: "bad approval" } }) + "\\n");
        return;
      }
      const installDir = mode === "escape" ? join(root, "..", "escaped-install") : join(root, "fake", "install");
      const dataDir = mode === "escape" ? join(root, "..", "escaped-data") : join(root, "fake", "data");
      if (mode !== "escape") {
        mkdirSync(installDir, { recursive: true });
        mkdirSync(dataDir, { recursive: true });
        writeFileSync(join(installDir, "receipt.txt"), "ok", "utf8");
      }
      process.stdout.write(JSON.stringify({
        id: req.id,
        ok: true,
        result: {
          plugin_id: manifest.id,
          version: manifest.version,
          previous_version: null,
          state: "active",
          install_dir: installDir,
          data_dir: dataDir,
          source: { kind: "local", origin: "fake.runba", official: false },
          health_checked: false,
          committed_at_unix_ms: 1
        }
      }) + "\\n");
      return;
    }
    process.stdout.write(JSON.stringify({ id: req.id, ok: false, error: { code: "invalid-action", message: "unknown" } }) + "\\n");
  });
});
rl.on("close", () => { void chain.finally(() => process.exit(0)); });
`;
  const path = join(workspace, `fake-bridge-${mode}.mjs`);
  writeFileSync(path, source, "utf8");
  return path;
}

test("外部宿主桥通过 NDJSON 契约接收完整权限并校验回执路径位于隔离根", () => {
  const workspace = makeWorkspace("external-bridge");
  try {
    const project = copyTemplate("action", join(workspace, "project"));
    const manifest = readJson(join(project.root, "plugin.json"));
    const pack = packProjectCli(project.root);
    const iso = join(workspace, "iso");
    const goodBridge = writeFakeBridge(workspace, manifest, "ok");
    const ok = runCli([
      "install",
      pack.file,
      "--isolated-root",
      iso,
      "--host-bridge",
      goodBridge,
      "--yes",
      "--json",
    ]);
    assert.equal(ok.code, 0, ok.stderr);
    const report = parseJsonOutput(ok);
    assert.equal(report.hostBridge, goodBridge);
    assert.equal(report.hostBridgeKind, "explicit");
    assert.equal(report.receipt.state, "active");
    assert.equal(existsSync(join(iso, "fake", "install", "receipt.txt")), true);
    const escapeBridge = writeFakeBridge(workspace, manifest, "escape");
    const escapeIso = join(workspace, "iso2");
    const escaped = runCli([
      "install",
      pack.file,
      "--isolated-root",
      escapeIso,
      "--host-bridge",
      escapeBridge,
      "--yes",
      "--json",
    ]);
    assert.equal(escaped.code, 1);
    assert.match(escaped.stderr, /host-bridge-protocol/);
    assert.match(escaped.stderr, /不在隔离根内|越出隔离根/);
  } finally {
    cleanupWorkspace(workspace);
  }
});
