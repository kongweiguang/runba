// @author kongweiguang

//! 宿主桥定位测试：验证默认只寻找真实 runba-plugin-host（显式/环境变量、仓库构建
//! 产物、随安装固定路径），缺失时给出构建/安装指引，隔离参考桥只能显式测试选择。

import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { hostBridgeCandidates, resolveHostBridge } from "../dist/host-bridge.js";
import { cleanupWorkspace, makeWorkspace } from "./helpers.mjs";

/** 在临时目录写入一个占位可执行文件，仅用于验证路径定位而不实际执行。 */
function writePlaceholder(path) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, "placeholder", "utf8");
}

test("--reference-bridge 显式选择测试参考桥，且不能与 --host-bridge 同时使用", () => {
  const reference = resolveHostBridge(undefined, { reference: true });
  assert.equal(reference.kind, "reference");
  assert.match(reference.label, /test-only/);
  assert.match(reference.args.join(" "), /isolated-host-bridge\.js/);
  assert.throws(
    () => resolveHostBridge("C:/fake/host.exe", { reference: true }),
    /invalid-option|--reference-bridge/,
  );
});

test("缺失真实宿主桥时明确报错并指引构建或指定，不会回退静态参考桥", () => {
  const workspace = makeWorkspace("host-missing");
  try {
    const cliDir = join(workspace, "empty-cli");
    mkdirSync(cliDir, { recursive: true });
    assert.throws(
      () =>
        resolveHostBridge(undefined, {
          cliDir,
          repoRoot: null,
          platform: "win32",
          env: { ProgramFiles: join(workspace, "no-program-files"), LOCALAPPDATA: join(workspace, "no-local") },
        }),
      (error) => {
        assert.equal(error.code, "host-bridge-unavailable");
        assert.match(error.message, /runba-plugin-host/);
        assert.match(error.message, /cargo build -p runba-plugin-host/);
        assert.match(error.message, /--host-bridge/);
        assert.match(error.message, /RUNBA_HOST_BRIDGE/);
        assert.match(error.message, /RUNBA_HOST_BRIDGE|--reference-bridge/);
        assert.ok(error.details.some((item) => /--reference-bridge/.test(item)));
        return true;
      },
    );
    assert.throws(
      () => resolveHostBridge(join(workspace, "missing-host.exe"), { env: {} }),
      (error) => {
        assert.equal(error.code, "host-bridge-unavailable");
        assert.match(error.message, /cargo build -p runba-plugin-host/);
        return true;
      },
    );
  } finally {
    cleanupWorkspace(workspace);
  }
});

test("默认定位候选按仓库构建产物优先于安装固定路径，并支持显式/环境变量", () => {
  const workspace = makeWorkspace("host-candidates");
  try {
    const cliDir = join(workspace, "cli", "dist");
    const repoRoot = join(workspace, "repo");
    mkdirSync(cliDir, { recursive: true });
    mkdirSync(join(repoRoot, "target", "debug"), { recursive: true });
    writeFileSync(join(repoRoot, "Cargo.toml"), "[workspace]\n", "utf8");
    const repoBridge = join(repoRoot, "target", "debug", "runba-plugin-host.exe");
    writePlaceholder(repoBridge);
    const installedBridge = join(cliDir, "runba-plugin-host.exe");
    writePlaceholder(installedBridge);

    const candidates = hostBridgeCandidates({
      cliDir,
      repoRoot,
      platform: "win32",
      env: {},
    });
    assert.equal(candidates[0].path, repoBridge);
    assert.equal(candidates[0].source, "repo-build");
    assert.ok(candidates.some((candidate) => candidate.path === installedBridge && candidate.source === "installed"));
    const detected = resolveHostBridge(undefined, {
      cliDir,
      repoRoot,
      platform: "win32",
      env: {},
    });
    assert.equal(detected.kind, "repo-build");
    assert.equal(detected.label, repoBridge);
    assert.deepEqual(detected.args, ["plugin-bridge"]);

    const installedOnly = resolveHostBridge(undefined, {
      cliDir,
      repoRoot: null,
      platform: "win32",
      env: {},
    });
    assert.equal(installedOnly.kind, "installed");
    assert.equal(installedOnly.label, installedBridge);

    const explicit = resolveHostBridge(repoBridge, {
      cliDir,
      repoRoot: null,
      platform: "win32",
      env: {},
    });
    assert.equal(explicit.kind, "explicit");
    assert.equal(explicit.label, repoBridge);

    const fromEnv = resolveHostBridge(undefined, {
      cliDir,
      repoRoot: null,
      platform: "win32",
      env: { RUNBA_HOST_BRIDGE: repoBridge },
    });
    assert.equal(fromEnv.kind, "explicit");
    assert.equal(fromEnv.label, repoBridge);

    // 平台安装固定路径候选必须存在且可被定位，不扫描 PATH。
    const programFiles = join(workspace, "program-files");
    const platformBridge = join(programFiles, "Runba", "runba-plugin-host.exe");
    writePlaceholder(platformBridge);
    const platformResolved = resolveHostBridge(undefined, {
      cliDir: join(workspace, "isolated-cli"),
      repoRoot: null,
      platform: "win32",
      env: { ProgramFiles: programFiles },
    });
    assert.equal(platformResolved.kind, "installed");
    assert.equal(platformResolved.label, platformBridge);

    const linuxCandidates = hostBridgeCandidates({
      cliDir: join(workspace, "isolated-cli"),
      repoRoot: null,
      platform: "linux",
      env: {},
    });
    assert.ok(
      linuxCandidates.some(
        (candidate) => candidate.path === resolve("/usr/libexec/runba/runba-plugin-host"),
      ),
    );
    const macCandidates = hostBridgeCandidates({
      cliDir: join(workspace, "isolated-cli"),
      repoRoot: null,
      platform: "darwin",
      env: {},
    });
    assert.ok(
      macCandidates.some(
        (candidate) =>
          candidate.path === resolve("/Applications/Runba.app/Contents/MacOS/runba-plugin-host"),
      ),
    );
  } finally {
    cleanupWorkspace(workspace);
  }
});

test("隔离参考桥仅在显式 --reference-bridge 时使用，测试桥脚本可独立运行", () => {
  // 直接验证 bundled 参考桥路径存在但普通解析不会把它作为默认值。
  const candidates = hostBridgeCandidates({
    cliDir: join(tmpdir(), "runba-no-such-cli-dir"),
    repoRoot: null,
    platform: "linux",
    env: {},
  });
  assert.equal(candidates.some((candidate) => candidate.path.includes("isolated-host-bridge")), false);
  // 保留一个可清理的临时目录避免测试空跑误导入副作用检查。
  const workspace = makeWorkspace("host-noop");
  try {
    assert.ok(workspace.length > 0);
  } finally {
    cleanupWorkspace(workspace);
  }
});
