#!/usr/bin/env node
// @author kongweiguang
//! P24x2 发行检查工具的独立隔离负测：只在系统临时目录构造合成夹具与临时测试密钥，
//! 不读取真实发行包、用户凭据或私钥，不访问网络；覆盖 P24k2 三项市场配置、P24u 更新
//! 清单签名/验签、Windows 空 Runba.portable/Authenticode 证据、macOS 正式证据、Linux
//! 外部签名更新清单与六目标 attest 失败关闭。

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  MANIFEST_FILE_NAME,
  SIGNATURE_FILE_NAME,
  buildManifestBytes,
  createKeyPairFromSeed,
  signManifest,
} from "../../update/manifest-v1.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const SCRIPT = path.resolve(HERE, "..", "release-check.mjs");
const VERSION = "1.0.0";
const SIGN_SUBJECT = "CN=Runba Test";
const SIGN_THUMBPRINT = "0123456789ABCDEF0123456789ABCDEF01234567";

/** 构造键值表并把所有 RUNBA_* 清空，避免宿主环境污染负测。 */
function cleanEnv(overrides = {}) {
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    if (key.startsWith("RUNBA_")) delete env[key];
  }
  return { ...env, ...overrides };
}

/** 运行 release-check CLI 并同时返回退出码与输出，便于断言输出不泄露配置原值。 */
function runCli(args, envOverrides = {}) {
  const result = spawnSync(process.execPath, [SCRIPT, ...args], {
    encoding: "utf8",
    env: cleanEnv(envOverrides),
    timeout: 30000,
  });
  if (result.error) throw result.error;
  return { code: result.status ?? 1, stdout: result.stdout ?? "", stderr: result.stderr ?? "" };
}

/** 创建唯一临时夹具目录并在测试结束后删除，避免遗留文件。 */
function makeTempDir(t, label) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), `runba-release-check-${label}-`));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

/** 计算合成夹具的 SHA-256 小写十六进制。 */
function sha256(data) {
  return crypto.createHash("sha256").update(data).digest("hex");
}

/** 生成指定重复字节的原始 Minisign 公钥夹具，仅用于验证共享测试指纹清单拒绝规则。 */
function makeRawPublicKey(seedByte) {
  const raw = Buffer.alloc(32, seedByte);
  const digest = crypto.createHash("sha256").update(raw).digest();
  const blob = Buffer.concat([Buffer.from("Ed", "ascii"), digest.subarray(0, 8), raw]);
  return {
    text: `untrusted comment: shared test fixture\n${blob.toString("base64")}`,
    fingerprint: digest.toString("hex"),
  };
}

/** 生成临时测试 Minisign 兼容公钥文本及派生指纹，不生成或保存真实私钥（不在共享测试指纹清单中）。 */
function makePublicKey() {
  const raw = crypto.randomBytes(32);
  const digest = crypto.createHash("sha256").update(raw).digest();
  const blob = Buffer.concat([Buffer.from("Ed", "ascii"), digest.subarray(0, 8), raw]);
  return {
    text: `untrusted comment: fixture only\n${blob.toString("base64")}`,
    fingerprint: digest.toString("hex"),
  };
}

/** 构造完整正式环境：独立授权、P24k2 三项市场配置、P24u 三项更新配置与 Windows 公开签名配置。 */
function makeFormalEnv(overrides = {}) {
  const market = makePublicKey();
  const update = createKeyPairFromSeed(crypto.randomBytes(32));
  const env = {
    RUNBA_FORMAL_RELEASE_AUTHORIZATION: "fixture-authorization-token",
    RUNBA_MARKET_URL: "https://market.fixture.local",
    RUNBA_MARKET_PUBLIC_KEY: market.text,
    RUNBA_MARKET_PUBLIC_KEY_SHA256: market.fingerprint,
    RUNBA_UPDATE_URL: "https://update.fixture.local",
    RUNBA_UPDATE_PUBLIC_KEY: update.publicKeyText,
    RUNBA_UPDATE_PUBLIC_KEY_SHA256: update.fingerprintSha256,
    RUNBA_WINDOWS_SIGN_SUBJECT: SIGN_SUBJECT,
    RUNBA_WINDOWS_SIGN_THUMBPRINT: SIGN_THUMBPRINT,
    RUNBA_WINDOWS_TIMESTAMP_URL: "https://timestamp.fixture.local",
    ...overrides,
  };
  return { env, market, update };
}

/** 写入标准 `<sha>  <name>` 校验文件并返回该文本，模拟真实打包脚本输出。 */
function writeChecksum(dir, checksumName, names) {
  const lines = names.map((name) => {
    const data = fs.readFileSync(path.join(dir, name));
    return `${sha256(data)}  ${name}`;
  });
  fs.writeFileSync(path.join(dir, checksumName), `${lines.join("\n")}\n`, "utf8");
  return lines.join("\n");
}

/** 构造可被中央目录读取的最小 stored ZIP；只用于验证条目列表、空标记与插件载荷拒绝。 */
function makeStoredZip(entries) {
  const localChunks = [];
  const centralChunks = [];
  let offset = 0;
  for (const { name, data } of entries) {
    const nameBytes = Buffer.from(name, "utf8");
    const payload = Buffer.from(data);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x0800, 6);
    local.writeUInt16LE(0, 8);
    local.writeUInt32LE(0, 14);
    local.writeUInt32LE(payload.length, 18);
    local.writeUInt32LE(payload.length, 22);
    local.writeUInt16LE(nameBytes.length, 26);
    localChunks.push(local, nameBytes, payload);
    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x0800, 8);
    central.writeUInt16LE(0, 10);
    central.writeUInt32LE(0, 16);
    central.writeUInt32LE(payload.length, 20);
    central.writeUInt32LE(payload.length, 24);
    central.writeUInt16LE(nameBytes.length, 28);
    central.writeUInt32LE(offset, 42);
    centralChunks.push(central, nameBytes);
    offset += local.length + nameBytes.length + payload.length;
  }
  const central = Buffer.concat(centralChunks);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(central.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...localChunks, central, end]);
}

/** 构造 Windows 测试/正式合成产物与正式 Independent Authenticode 证据文件。 */
function makeWindowsFixture(dir, mode, arch = "x64") {
  const setupName = `Runba-${VERSION}-windows-${arch}-setup.exe`;
  const portableName = `Runba-${VERSION}-windows-${arch}-portable.zip`;
  const manifestName = `Runba-${VERSION}-windows-${arch}-manifest.json`;
  const entryNames = [
    "runba.exe",
    "runba-script-worker.exe",
    "runba-plugin-host.exe",
    "Runba.portable",
    "README.txt",
    "SHA256SUMS.txt",
  ];
  const zip = makeStoredZip(entryNames.map((name) => ({ name, data: name === "Runba.portable" ? Buffer.alloc(0) : Buffer.from(`fixture-${name}`) })));
  const setup = Buffer.from(`fixture-windows-setup-${arch}`);
  fs.writeFileSync(path.join(dir, setupName), setup);
  fs.writeFileSync(path.join(dir, portableName), zip);
  fs.writeFileSync(path.join(dir, "SHA256SUMS.txt"), `${sha256(setup)}  ${setupName}\n${sha256(zip)}  ${portableName}\n`, "utf8");
  const formal = mode === "formal";
  const binaries = ["runba.exe", "runba-script-worker.exe", "runba-plugin-host.exe"].map((name) => ({
    name,
    size: 12,
    sha256: sha256(Buffer.from(`binary-${name}`)),
    peMachine: arch === "x64" ? "0x8664" : "0xAA64",
    authenticodeStatus: formal ? "Valid" : "NotSigned",
  }));
  const manifest = {
    schemaVersion: 1,
    product: "Runba",
    version: VERSION,
    arch,
    generator: "packaging/windows/package.ps1",
    binaries,
    artifacts: {
      setup: {
        name: setupName,
        size: setup.length,
        sha256: sha256(setup),
        authenticodeStatus: formal ? "Valid" : "NotSigned",
      },
      portableZip: {
        name: portableName,
        size: zip.length,
        sha256: sha256(zip),
        entries: entryNames,
      },
    },
    signing: formal
      ? {
          performed: true,
          verified: true,
          verifiedBy: "packaging/windows/signing-gate.ps1",
          setupAuthenticodeStatus: "Valid",
          signerSubject: SIGN_SUBJECT,
          signerThumbprint: SIGN_THUMBPRINT,
          timestampPresent: true,
        }
      : {
          performed: false,
          verified: false,
          setupAuthenticodeStatus: "NotSigned",
        },
  };
  const manifestBytes = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, "utf8");
  fs.writeFileSync(path.join(dir, manifestName), manifestBytes, "utf8");
  const evidenceName = "windows-authenticode.json";
  if (formal) {
    const evidence = {
      schemaVersion: 1,
      tool: "packaging/release/windows-evidence.ps1",
      version: VERSION,
      arch,
      generatedAtUtc: "2026-12-15T00:00:00.000Z",
      manifest: { name: manifestName, sha256: sha256(manifestBytes) },
      setup: {
        name: setupName,
        size: setup.length,
        sha256: sha256(setup),
        status: "Valid",
        signerSubject: SIGN_SUBJECT,
        signerThumbprint: SIGN_THUMBPRINT,
        timestampPresent: true,
        timestampSubject: "CN=Timestamp Test",
        timestampThumbprint: "ABCDEF0123456789ABCDEF0123456789ABCDEF01",
      },
      binaries: binaries.map((binary) => ({
        name: binary.name,
        size: binary.size,
        sha256: binary.sha256,
        status: "Valid",
        signerSubject: SIGN_SUBJECT,
        signerThumbprint: SIGN_THUMBPRINT,
        timestampPresent: true,
        timestampSubject: "CN=Timestamp Test",
        timestampThumbprint: "ABCDEF0123456789ABCDEF0123456789ABCDEF01",
      })),
      portableZip: {
        name: portableName,
        size: zip.length,
        sha256: sha256(zip),
        entries: [...entryNames].sort(),
        portableMarkerEmpty: true,
        runbaCmdAbsent: true,
      },
    };
    fs.writeFileSync(path.join(dir, evidenceName), `${JSON.stringify(evidence, null, 2)}\n`, "utf8");
  }
  return {
    manifestName,
    manifest,
    manifestPath: path.join(dir, manifestName),
    setupName,
    portableName,
    evidenceName,
    evidencePath: path.join(dir, evidenceName),
  };
}

/** 构造 macOS 测试/正式合成产物与独立签名/公证/Gatekeeper/图标证据文件。 */
function makeMacosFixture(dir, mode, arch = "arm64") {
  const dmgName = `Runba-${VERSION}-macos-${arch}.dmg`;
  const manifestName = `Runba-${VERSION}-macos-${arch}.manifest.json`;
  const dmg = Buffer.from(`fixture-macos-dmg-${arch}`);
  fs.writeFileSync(path.join(dir, dmgName), dmg);
  const formal = mode === "formal";
  const manifest = {
    format: "runba-macos-package-v1",
    version: VERSION,
    arch,
    bundleId: "dev.runba.app",
    minimumMacOS: "11.0",
    mode: formal ? "formal-release" : "local-test",
    formalRelease: formal,
    signing: formal ? "developer-id" : "adhoc",
    notarization: formal ? "accepted-stapled" : "not-run",
    dmg: { file: dmgName, bytes: dmg.length, sha256: sha256(dmg) },
    binaries: ["runba", "runba-script-worker", "runba-plugin-host"].map((name) => ({
      path: `Contents/MacOS/${name}`,
      role: "fixture",
      bytes: 4,
      sha256: "0".repeat(64),
    })),
  };
  const manifestBytes = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, "utf8");
  fs.writeFileSync(path.join(dir, manifestName), manifestBytes, "utf8");
  fs.writeFileSync(path.join(dir, `${dmgName}.sha256`), `${sha256(dmg)}  ${dmgName}\n`, "utf8");
  const evidenceName = "macos-notarization.json";
  if (formal) {
    const sign = {
      authority: "Developer ID Application: Runba Test (ABCDE12345)",
      teamIdentifier: "ABCDE12345",
      cdHash: "a".repeat(40),
    };
    const evidence = {
      schemaVersion: 1,
      tool: "packaging/release/macos-evidence.mjs",
      version: VERSION,
      arch,
      generatedAtUtc: "2026-12-15T00:00:00.000Z",
      manifest: { name: manifestName, sha256: sha256(manifestBytes) },
      dmg: {
        name: dmgName,
        size: dmg.length,
        sha256: sha256(dmg),
        staplerValidated: true,
        spctlAccepted: true,
        codeSign: sign,
      },
      app: {
        path: "Runba.app",
        codesignValid: true,
        hardenedRuntime: true,
        authority: sign.authority,
        teamIdentifier: sign.teamIdentifier,
        cdHash: "b".repeat(40),
        staplerValidated: true,
        spctlAccepted: true,
        infoPlistVersion: VERSION,
        icon: { path: "Contents/Resources/AppIcon.icns", magic: "icns", bytes: 1234 },
      },
      binaries: ["runba", "runba-script-worker", "runba-plugin-host"].map((name) => ({
        path: `Contents/MacOS/${name}`,
        codesignValid: true,
      })),
    };
    fs.writeFileSync(path.join(dir, evidenceName), `${JSON.stringify(evidence, null, 2)}\n`, "utf8");
  }
  return {
    dmgName,
    manifestName,
    manifestPath: path.join(dir, manifestName),
    evidenceName,
    evidencePath: path.join(dir, evidenceName),
  };
}

/** 构造 Linux 合成产物与三份校验文件，字段与 packaging/linux/package.sh 输出一致。 */
function makeLinuxFixture(dir, arch = "x64") {
  const appImageName = `Runba-${VERSION}-linux-${arch}.AppImage`;
  const debName = `Runba-${VERSION}-linux-${arch}.deb`;
  fs.writeFileSync(path.join(dir, appImageName), Buffer.from(`fixture-linux-appimage-${arch}`));
  fs.writeFileSync(path.join(dir, debName), Buffer.from(`fixture-linux-deb-${arch}`));
  writeChecksum(dir, `${appImageName}.sha256`, [appImageName]);
  writeChecksum(dir, `${debName}.sha256`, [debName]);
  writeChecksum(dir, "SHA256SUMS", [appImageName, debName]);
  return { appImageName, debName };
}

/** 用临时测试密钥生成 P24u 签名更新清单（含指定目标制品），并返回目录与期望摘要。 */
function writeUpdateManifest(workDir, keyPair, artifacts, baseUrl = "https://update.fixture.local", sequence = 1) {
  const dir = path.join(workDir, "update-manifest");
  fs.mkdirSync(dir, { recursive: true });
  const manifestArtifacts = {};
  for (const [target, filePath] of Object.entries(artifacts)) {
    const data = fs.readFileSync(filePath);
    manifestArtifacts[target] = {
      url: `${baseUrl}/${path.basename(filePath)}`,
      fileName: path.basename(filePath),
      size: data.length,
      sha256: sha256(data),
    };
  }
  const manifestBytes = buildManifestBytes({
    version: VERSION,
    sequence,
    notes: null,
    artifacts: manifestArtifacts,
  });
  const signed = signManifest(manifestBytes, sequence, keyPair.privateKey);
  fs.writeFileSync(path.join(dir, MANIFEST_FILE_NAME), manifestBytes);
  fs.writeFileSync(path.join(dir, SIGNATURE_FILE_NAME), signed.signatureText, "utf8");
  return { dir, manifestBytes, signature: signed.signatureText };
}

test("version 子命令读取桌面清单版本", () => {
  const result = runCli(["version"]);
  assert.equal(result.code, 0, result.stderr);
  assert.equal(result.stdout.trim(), VERSION);
});

test("preflight 测试模式拒绝所有正式变量，正式模式校验 P24k2 三项市场与 P24u 更新配置", () => {
  const testOk = runCli(["preflight", "--mode", "test"]);
  assert.equal(testOk.code, 0, testOk.stderr);
  for (const key of [
    "RUNBA_MARKET_URL",
    "RUNBA_UPDATE_PRIVATE_KEY_PATH",
    "RUNBA_UPDATE_PUBLIC_KEY_SHA256",
    "RUNBA_WINDOWS_TIMESTAMP_URL",
    "RUNBA_FORMAL_RELEASE_AUTHORIZATION",
  ]) {
    const rejected = runCli(["preflight", "--mode", "test"], { [key]: "https://fixture.local/value" });
    assert.notEqual(rejected.code, 0, `test 模式必须拒绝 ${key}`);
    assert.match(rejected.stderr, /正式发行环境变量/u);
  }

  const { env, market, update } = makeFormalEnv();
  assert.notEqual(runCli(["preflight", "--mode", "formal"], { ...env, RUNBA_FORMAL_RELEASE_AUTHORIZATION: "" }).code, 0);
  assert.notEqual(runCli(["preflight", "--mode", "formal"], { ...env, RUNBA_UPDATE_PUBLIC_KEY: "" }).code, 0);
  assert.notEqual(runCli(["preflight", "--mode", "formal"], { ...env, RUNBA_UPDATE_PUBLIC_KEY_SHA256: "" }).code, 0);
  assert.notEqual(
    runCli(["preflight", "--mode", "formal"], { ...env, RUNBA_UPDATE_PUBLIC_KEY_SHA256: "0".repeat(64) }).code,
    0,
  );
  const knownUpdateKey = createKeyPairFromSeed(Buffer.alloc(32, 0x42));
  assert.notEqual(
    runCli(["preflight", "--mode", "formal"], {
      ...env,
      RUNBA_UPDATE_PUBLIC_KEY: knownUpdateKey.publicKeyText,
      RUNBA_UPDATE_PUBLIC_KEY_SHA256: knownUpdateKey.fingerprintSha256,
    }).code,
    0,
  );
  const knownRawKey = makeRawPublicKey(0x42);
  assert.notEqual(
    runCli(["preflight", "--mode", "formal"], {
      ...env,
      RUNBA_MARKET_PUBLIC_KEY: knownRawKey.text,
      RUNBA_MARKET_PUBLIC_KEY_SHA256: knownRawKey.fingerprint,
    }).code,
    0,
  );
  for (const badUrl of [
    "https://market.runba.test",
    "https://singlelabel",
    "https://[fd00::1]",
    "https://[::ffff:127.0.0.1]",
    "https://[::ffff:8.8.8.8]",
    "https://[::127.0.0.1]",
    "https://[64:ff9b::127.0.0.1]",
    "https://[2002:7f00:1::]",
    "https://[fe80::1]",
    "https://[fc00::1]",
    "https://100.64.0.1",
  ]) {
    assert.notEqual(
      runCli(["preflight", "--mode", "formal"], { ...env, RUNBA_MARKET_URL: badUrl }).code,
      0,
      `应拒绝非公网 URL：${badUrl}`,
    );
  }
  assert.equal(
    runCli(["preflight", "--mode", "formal"], { ...env, RUNBA_MARKET_URL: "https://[2606:4700:4700::1111]" }).code,
    0,
  );
  assert.notEqual(runCli(["preflight", "--mode", "formal"], { ...env, RUNBA_UPDATE_URL: "http://update.fixture.local" }).code, 0);
  assert.notEqual(runCli(["preflight", "--mode", "formal"], { ...env, RUNBA_MARKET_PUBLIC_KEY_SHA256: "0".repeat(64) }).code, 0);
  const officialTestKey = "RWR5+zjvQU6+1VycbfJhycuEBHV3aq782US0BTKPqyj5s6le9ASQ096E";
  assert.notEqual(
    runCli(["preflight", "--mode", "formal"], {
      ...env,
      RUNBA_MARKET_PUBLIC_KEY: officialTestKey,
      RUNBA_MARKET_PUBLIC_KEY_SHA256: "79fb38ef414ebed57f2f3a5ba81799ed7a357623cdb1e363a724a4bb9d92bfc4",
    }).code,
    0,
  );
  const formalOk = runCli(["preflight", "--mode", "formal"], env);
  assert.equal(formalOk.code, 0, formalOk.stderr);
  assert.ok(!formalOk.stdout.includes(env.RUNBA_FORMAL_RELEASE_AUTHORIZATION));
  assert.ok(!formalOk.stdout.includes(market.text.split("\n")[1]));
  assert.ok(!formalOk.stdout.includes(update.publicKeyText.split("\n")[1]));
});

test("Linux artifacts 回读校验和，正式模式必须由外部签名 P24u 更新清单覆盖且拒绝篡改", (t) => {
  const work = makeTempDir(t, "linux");
  const dist = path.join(work, "linux-x64");
  fs.mkdirSync(dist, { recursive: true });
  const { debName, appImageName } = makeLinuxFixture(dist);
  const { env, update } = makeFormalEnv();
  const manifest = writeUpdateManifest(work, update, { "linux-x64": path.join(dist, debName) });
  const baseArgs = ["artifacts", "--platform", "linux", "--arch", "x64", "--dir", dist, "--version", VERSION];
  const testOk = runCli([...baseArgs, "--mode", "test"]);
  assert.equal(testOk.code, 0, testOk.stderr);
  const missingManifest = runCli([...baseArgs, "--mode", "formal"], env);
  assert.notEqual(missingManifest.code, 0);
  assert.match(missingManifest.stderr, /update-manifest-dir/u);
  const formalOk = runCli([...baseArgs, "--mode", "formal", "--update-manifest-dir", manifest.dir, "--report", path.join(work, "report.json")], env);
  assert.equal(formalOk.code, 0, formalOk.stderr);
  const report = JSON.parse(fs.readFileSync(path.join(work, "report.json"), "utf8"));
  assert.equal(report.signing.mode, "external-signed-update-manifest");
  assert.equal(report.signing.fingerprintSha256, update.fingerprintSha256);
  assert.equal(report.signing.artifact.fileName, debName);
  assert.ok(report.files.some((file) => file.name === appImageName));

  // 篡改制品后，即使校验文件本身一致也会被签名更新清单摘要拒绝。
  fs.appendFileSync(path.join(dist, debName), "tampered");
  writeChecksum(dist, `${debName}.sha256`, [debName]);
  writeChecksum(dist, "SHA256SUMS", [appImageName, debName]);
  const tamperedArtifact = runCli([...baseArgs, "--mode", "formal", "--update-manifest-dir", manifest.dir], env);
  assert.notEqual(tamperedArtifact.code, 0);
  assert.match(tamperedArtifact.stderr, /大小|SHA-256|摘要|校验/u);

  // 篡改签名清单字节后必须验签失败，而不是只看布尔标记。
  const { debName: deb2, appImageName: app2 } = makeLinuxFixture(dist);
  writeUpdateManifest(work, update, { "linux-x64": path.join(dist, deb2) });
  fs.appendFileSync(path.join(manifest.dir, MANIFEST_FILE_NAME), " ");
  const tamperedManifest = runCli([...baseArgs, "--mode", "formal", "--update-manifest-dir", manifest.dir], env);
  assert.notEqual(tamperedManifest.code, 0);
  assert.match(tamperedManifest.stderr, /签名|不匹配/u);
  assert.ok(app2.length > 0 && deb2.length > 0);
});

test("Windows 测试 ZIP 必须含空 Runba.portable 且无 Runba.cmd；正式模式拒绝仅凭布尔标记", (t) => {
  const dir = makeTempDir(t, "windows");
  const fixture = makeWindowsFixture(dir, "test");
  const baseArgs = ["artifacts", "--platform", "windows", "--arch", "x64", "--dir", dir, "--version", VERSION];
  const ok = runCli([...baseArgs, "--mode", "test"]);
  assert.equal(ok.code, 0, ok.stderr);

  const originalZip = fs.readFileSync(path.join(dir, fixture.portableName));
  const originalSums = fs.readFileSync(path.join(dir, "SHA256SUMS.txt"));
  const originalManifest = fs.readFileSync(fixture.manifestPath);
  const names = fixture.manifest.artifacts.portableZip.entries;
  for (const [label, entries, pattern] of [
    ["marker-not-empty", names.map((name) => ({ name, data: name === "Runba.portable" ? Buffer.from("x") : Buffer.from(name) })), /Runba\.portable 必须是 0 字节/u],
    ["legacy-cmd", [...names.filter((name) => name !== "README.txt"), "Runba.cmd"].map((name) => ({ name, data: Buffer.from(name) })), /六条目|Runba\.cmd/u],
    ["plugin-entry", [...names, "plugins/evil.json"].map((name) => ({ name, data: Buffer.from(name) })), /插件载荷|六条目/u],
  ]) {
    const zip = makeStoredZip(entries);
    fs.writeFileSync(path.join(dir, fixture.portableName), zip);
    const sumText = `${sha256(fs.readFileSync(path.join(dir, fixture.setupName)))}  ${fixture.setupName}\n${sha256(zip)}  ${fixture.portableName}\n`;
    fs.writeFileSync(path.join(dir, "SHA256SUMS.txt"), sumText, "utf8");
    const manifest = JSON.parse(originalManifest.toString("utf8"));
    manifest.artifacts.portableZip.entries = entries.map((entry) => entry.name);
    manifest.artifacts.portableZip.sha256 = sha256(zip);
    manifest.artifacts.portableZip.size = zip.length;
    fs.writeFileSync(fixture.manifestPath, JSON.stringify(manifest), "utf8");
    const bad = runCli([...baseArgs, "--mode", "test"]);
    assert.notEqual(bad.code, 0, label);
    assert.match(bad.stderr, pattern, label);
  }
  fs.writeFileSync(path.join(dir, fixture.portableName), originalZip);
  fs.writeFileSync(path.join(dir, "SHA256SUMS.txt"), originalSums);
  fs.writeFileSync(fixture.manifestPath, originalManifest);

  const formalDir = makeTempDir(t, "windows-formal");
  const formalFixture = makeWindowsFixture(formalDir, "formal");
  const formalArgs = ["artifacts", "--platform", "windows", "--arch", "x64", "--dir", formalDir, "--version", VERSION, "--mode", "formal"];
  const { env } = makeFormalEnv();
  const boolOnly = runCli(formalArgs, env);
  assert.notEqual(boolOnly.code, 0);
  assert.match(boolOnly.stderr, /仅 manifest 布尔标记不可信|windows-evidence/u);
  const formalOk = runCli([...formalArgs, "--windows-evidence", formalFixture.evidencePath], env);
  assert.equal(formalOk.code, 0, formalOk.stderr);

  const evidence = JSON.parse(fs.readFileSync(formalFixture.evidencePath, "utf8"));
  evidence.setup.status = "NotSigned";
  fs.writeFileSync(formalFixture.evidencePath, JSON.stringify(evidence), "utf8");
  const badEvidence = runCli([...formalArgs, "--windows-evidence", formalFixture.evidencePath], env);
  assert.notEqual(badEvidence.code, 0);
  assert.match(badEvidence.stderr, /Authenticode 证据状态不是 Valid/u);
});

test("macOS artifacts 区分 local-test 与 formal-release，正式模式要求独立证据且核对 AppIcon.icns", (t) => {
  const dir = makeTempDir(t, "macos-test");
  const fixture = makeMacosFixture(dir, "test");
  const baseArgs = ["artifacts", "--platform", "macos", "--arch", "arm64", "--dir", dir, "--version", VERSION];
  const ok = runCli([...baseArgs, "--mode", "test"]);
  assert.equal(ok.code, 0, ok.stderr);
  assert.notEqual(runCli([...baseArgs, "--mode", "formal"], makeFormalEnv().env).code, 0);

  const formalDir = makeTempDir(t, "macos-formal");
  const formalFixture = makeMacosFixture(formalDir, "formal");
  const formalArgs = ["artifacts", "--platform", "macos", "--arch", "arm64", "--dir", formalDir, "--version", VERSION, "--mode", "formal"];
  const boolOnly = runCli(formalArgs, makeFormalEnv().env);
  assert.notEqual(boolOnly.code, 0);
  assert.match(boolOnly.stderr, /仅 manifest 布尔标记不可信|macos-evidence/u);
  const formalOk = runCli([...formalArgs, "--macos-evidence", formalFixture.evidencePath], makeFormalEnv().env);
  assert.equal(formalOk.code, 0, formalOk.stderr);

  const evidence = JSON.parse(fs.readFileSync(formalFixture.evidencePath, "utf8"));
  evidence.app.icon.magic = "nope";
  fs.writeFileSync(formalFixture.evidencePath, JSON.stringify(evidence), "utf8");
  const badIcon = runCli([...formalArgs, "--macos-evidence", formalFixture.evidencePath], makeFormalEnv().env);
  assert.notEqual(badIcon.code, 0);
  assert.match(badIcon.stderr, /AppIcon\.icns/u);
  fs.appendFileSync(path.join(formalDir, fixture.dmgName), "tamper");
  assert.notEqual(runCli([...formalArgs, "--macos-evidence", formalFixture.evidencePath], makeFormalEnv().env).code, 0);
});

test("update-sign 在受控临时测试密钥下生成 P24u 签名清单并可 update-verify，拒绝缺私钥或篡改", (t) => {
  const work = makeTempDir(t, "update-sign");
  const dist = path.join(work, "dist");
  for (const platform of ["windows", "macos", "linux"]) {
    for (const arch of ["x64", "arm64"]) {
      const dir = path.join(dist, `${platform}-${arch}`);
      fs.mkdirSync(dir, { recursive: true });
      if (platform === "windows") makeWindowsFixture(dir, "test", arch);
      else if (platform === "macos") makeMacosFixture(dir, "test", arch);
      else makeLinuxFixture(dir, arch);
    }
  }
  const { env, update } = makeFormalEnv();
  const keyPath = path.join(work, "update-test-key.pem");
  fs.writeFileSync(keyPath, update.privateKey.export({ format: "pem", type: "pkcs8" }), "utf8");
  const out = path.join(work, "release-update");
  const reportPath = path.join(work, "update-report.json");
  const signed = runCli([
    "update-sign",
    "--dist",
    dist,
    "--out",
    out,
    "--version",
    VERSION,
    "--sequence",
    "1",
    "--report",
    reportPath,
  ], { ...env, RUNBA_UPDATE_PRIVATE_KEY_PATH: keyPath });
  assert.equal(signed.code, 0, signed.stderr);
  assert.ok(!`${signed.stdout}${signed.stderr}`.includes(keyPath), "输出不得泄露受控私钥路径");
  const report = JSON.parse(fs.readFileSync(reportPath, "utf8"));
  assert.equal(report.keyIdHex, update.keyIdHex);
  assert.equal(report.artifacts.length, 6);
  assert.equal(fs.existsSync(path.join(out, MANIFEST_FILE_NAME)), true);
  assert.equal(fs.existsSync(path.join(out, SIGNATURE_FILE_NAME)), true);

  const verified = runCli(["update-verify", "--manifest-dir", out, "--version", VERSION, "--min-sequence", "1"], env);
  assert.equal(verified.code, 0, verified.stderr);
  const verifiedSummary = JSON.parse(verified.stdout);
  assert.equal(verifiedSummary.verified, true);
  assert.equal(verifiedSummary.sequence, 1);
  assert.equal(verifiedSummary.fingerprintSha256, env.RUNBA_UPDATE_PUBLIC_KEY_SHA256);
  assert.notEqual(
    runCli(["update-verify", "--manifest-dir", out, "--version", VERSION], {
      ...env,
      RUNBA_UPDATE_PUBLIC_KEY_SHA256: "0".repeat(64),
    }).code,
    0,
  );

  const noKey = runCli(["update-sign", "--dist", dist, "--out", path.join(work, "out2"), "--version", VERSION, "--sequence", "1"], env);
  assert.notEqual(noKey.code, 0);
  assert.match(noKey.stderr, /RUNBA_UPDATE_PRIVATE_KEY_PATH/u);

  fs.appendFileSync(path.join(out, MANIFEST_FILE_NAME), " ");
  const tampered = runCli(["update-verify", "--manifest-dir", out, "--version", VERSION], env);
  assert.notEqual(tampered.code, 0);
  assert.match(tampered.stderr, /签名|不匹配/u);
});

test("attest 要求六目标正式证据与覆盖全部制品的签名更新清单，不把布尔字段当认证通过", (t) => {
  const work = makeTempDir(t, "attest");
  const dist = path.join(work, "dist");
  const primary = {};
  for (const platform of ["windows", "macos", "linux"]) {
    for (const arch of ["x64", "arm64"]) {
      const dir = path.join(dist, `${platform}-${arch}`);
      fs.mkdirSync(dir, { recursive: true });
      if (platform === "windows") {
        const fixture = makeWindowsFixture(dir, "formal", arch);
        primary[`${platform}-${arch}`] = path.join(dir, fixture.setupName);
      } else if (platform === "macos") {
        const fixture = makeMacosFixture(dir, "formal", arch);
        primary[`${platform}-${arch}`] = path.join(dir, fixture.dmgName);
      } else {
        const fixture = makeLinuxFixture(dir, arch);
        primary[`${platform}-${arch}`] = path.join(dir, fixture.debName);
      }
    }
  }
  const { env, update } = makeFormalEnv();
  const manifest = writeUpdateManifest(work, update, primary);
  const out = path.join(work, "attestation.json");

  const noAuth = runCli(["attest", "--dist", dist, "--update-manifest-dir", manifest.dir, "--version", VERSION, "--out", out]);
  assert.notEqual(noAuth.code, 0);
  assert.match(noAuth.stderr, /RUNBA_FORMAL_RELEASE_AUTHORIZATION/u);
  const missingDir = runCli(["attest", "--dist", path.join(work, "missing"), "--update-manifest-dir", manifest.dir, "--version", VERSION, "--out", out], env);
  assert.notEqual(missingDir.code, 0);
  assert.equal(fs.existsSync(out), false);

  const ok = runCli(["attest", "--dist", dist, "--update-manifest-dir", manifest.dir, "--version", VERSION, "--out", out], env);
  assert.equal(ok.code, 0, ok.stderr);
  const attestation = JSON.parse(fs.readFileSync(out, "utf8"));
  assert.equal(attestation.targets.length, 6);
  assert.equal(attestation.updateManifest.keyIdHex, update.keyIdHex);
  assert.equal(attestation.updateManifest.manifestSha256, sha256(manifest.manifestBytes));
  for (const target of attestation.targets) {
    assert.equal(target.mode, "formal");
    assert.equal(target.signing.verified, true);
    assert.ok(target.signedDistribution.sha256.length === 64);
    if (target.platform === "linux") assert.equal(target.signing.mode, "external-signed-update-manifest");
    if (target.platform === "windows") assert.equal(target.signing.mode, "authenticode-external-evidence");
    if (target.platform === "macos") assert.equal(target.signing.mode, "developer-id-notarized-stapled");
  }

  // 篡改已签名更新清单：即使目标产物/布尔标记未变也必须失败。
  fs.appendFileSync(path.join(manifest.dir, MANIFEST_FILE_NAME), " ");
  const tampered = runCli(["attest", "--dist", dist, "--update-manifest-dir", manifest.dir, "--version", VERSION, "--out", path.join(work, "attestation-bad.json")], env);
  assert.notEqual(tampered.code, 0);
  assert.match(tampered.stderr, /签名|不匹配/u);
});

test("bundle 在报告可选时仍整理 dist 并在有报告时复制报告目录", (t) => {
  const work = makeTempDir(t, "bundle");
  const dist = path.join(work, "dist");
  const dir = path.join(dist, "linux-x64");
  fs.mkdirSync(dir, { recursive: true });
  const fixture = makeLinuxFixture(dir);
  const out = path.join(work, "bundle");
  const withoutReport = runCli(["bundle", "--platform", "linux", "--arch", "x64", "--dist", dist, "--out", out]);
  assert.equal(withoutReport.code, 0, withoutReport.stderr);
  assert.ok(fs.existsSync(path.join(out, "dist", "linux-x64", fixture.appImageName)));
  const reportDir = path.join(work, "reports");
  fs.mkdirSync(reportDir, { recursive: true });
  const report = path.join(reportDir, "linux-x64.json");
  fs.writeFileSync(report, '{"ok":true}\n', "utf8");
  fs.writeFileSync(path.join(reportDir, "windows-x64-authenticode.json"), '{"ok":false}\n', "utf8");
  const withReport = runCli(["bundle", "--platform", "linux", "--arch", "x64", "--dist", dist, "--report", report, "--out", out]);
  assert.equal(withReport.code, 0, withReport.stderr);
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(out, "release-reports", "linux-x64.json"), "utf8")), { ok: true });
  assert.ok(fs.existsSync(path.join(out, "release-reports", "windows-x64-authenticode.json")));
});
