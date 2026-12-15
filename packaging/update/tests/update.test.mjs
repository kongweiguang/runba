// @author kongweiguang
//! P24 更新清单 v1 生成/验证工具测试：只用临时密钥与临时目录，不访问网络或用户目录。

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash, generateKeyPairSync } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

import {
  KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS,
  MANIFEST_FILE_NAME,
  MAX_ARTIFACT_BYTES,
  SIGNATURE_FILE_NAME,
  artifactUrlFor,
  buildManifestBytes,
  createKeyPairFromSeed,
  describeKeyPair,
  parseManifestBytes,
  parsePublicKeyText,
  parseTestKeyFingerprints,
  sha256Hex,
  signManifest,
  validateHttpsPublicUrl,
  verifyManifestMaterial,
} from "../manifest-v1.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const UPDATE_DIR = path.resolve(HERE, "..");
const GENERATE = path.join(UPDATE_DIR, "generate.mjs");
const VERIFY = path.join(UPDATE_DIR, "verify.mjs");
const FIXTURE_DIR = path.join(HERE, "fixtures");

/** 创建独立临时目录并在回调结束后清理，测试不触碰仓库或正式目录。 */
function withTempDir(callback) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "runba-update-test-"));
  try {
    return callback(dir);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/** 在临时目录生成 Ed25519 测试密钥文件并返回路径与密钥对象。 */
function createTempKey(dir, name = "signing.pem") {
  const pair = generateKeyPairSync("ed25519");
  const keyPath = path.join(dir, name);
  fs.writeFileSync(keyPath, pair.privateKey.export({ format: "pem", type: "pkcs8" }), "utf8");
  return { keyPath, pair };
}

/** 用给定文件字节创建合成发行制品，只用于临时目录中的生成/验证流程。 */
function createArtifacts(dir, version, files) {
  const artifactsDir = path.join(dir, "artifacts");
  fs.mkdirSync(artifactsDir, { recursive: true });
  for (const [name, content] of Object.entries(files)) {
    fs.writeFileSync(path.join(artifactsDir, name), content);
  }
  return artifactsDir;
}

/** 运行一个 Node CLI 工具并返回状态/stdout/stderr，避免 shell 拼接。 */
function runNode(script, args, env = {}) {
  const result = spawnSync(process.execPath, [script, ...args], {
    encoding: "utf8",
    env: { ...process.env, ...env },
  });
  return { status: result.status, stdout: result.stdout, stderr: result.stderr };
}

/** 按覆盖表组装 CLI 参数并运行生成入口；覆盖值为 null 时移除对应默认参数。 */
function runGenerate(workDir, artifactsDir, overrides = {}, env = {}) {
  const outDir = path.join(workDir, "out");
  const publicKeyOut = path.join(workDir, "public-key.txt");
  const values = new Map([
    ["--artifacts-dir", artifactsDir],
    ["--out", outDir],
    ["--version", "2.0.0"],
    ["--sequence", "1"],
    ["--base-url", "https://updates.runba.dev"],
    ["--private-key", path.join(workDir, "signing.pem")],
    ["--notes-zh", "修复已知问题"],
    ["--notes-en", "Bug fixes"],
    ["--public-key-out", publicKeyOut],
  ]);
  for (const [key, value] of Object.entries(overrides)) {
    if (value === null) values.delete(key);
    else values.set(key, value);
  }
  const args = [];
  for (const [key, value] of values) args.push(key, value);
  const result = runNode(GENERATE, args, env);
  return { ...result, outDir, publicKeyOut };
}

test("CLI 生成签名清单后 verify 入口可复验并可发现制品篡改", () => {
  withTempDir((workDir) => {
    createTempKey(workDir);
    const artifactsDir = createArtifacts(workDir, "2.0.0", {
      "Runba-2.0.0-windows-x64-setup.exe": Buffer.from("windows-installer-bytes"),
      "Runba-2.0.0-windows-arm64-setup.exe": Buffer.from("arm64-installer-bytes"),
      "Runba-2.0.0-macos-arm64.dmg": Buffer.from("macos-dmg-bytes"),
      "Runba-2.0.0-linux-x64.deb": Buffer.from("linux-deb-bytes"),
      "unrelated.txt": Buffer.from("ignored"),
    });
    const generated = runGenerate(workDir, artifactsDir);
    assert.equal(generated.status, 0, generated.stderr);
    const summary = JSON.parse(generated.stdout);
    assert.equal(summary.generated, true);
    assert.equal(summary.version, "2.0.0");
    assert.equal(summary.sequence, 1);
    assert.equal(summary.artifacts.length, 4);
    assert.equal(fs.existsSync(path.join(generated.outDir, MANIFEST_FILE_NAME)), true);
    assert.equal(fs.existsSync(path.join(generated.outDir, SIGNATURE_FILE_NAME)), true);
    assert.equal(fs.existsSync(generated.publicKeyOut), true);

    const manifestText = fs.readFileSync(path.join(generated.outDir, MANIFEST_FILE_NAME), "utf8");
    const manifest = JSON.parse(manifestText);
    assert.equal(manifest.schemaVersion, 1);
    assert.equal(manifest.notes["zh-CN"], "修复已知问题");
    assert.equal(manifest.artifacts["windows-x64"].url, "https://updates.runba.dev/Runba-2.0.0-windows-x64-setup.exe");
    assert.equal(manifest.artifacts["windows-x64"].size, Buffer.byteLength("windows-installer-bytes"));
    assert.equal(manifest.artifacts["windows-x64"].sha256, sha256Hex(Buffer.from("windows-installer-bytes")));

    const verified = runNode(VERIFY, [
      "--manifest-dir", generated.outDir,
      "--public-key", generated.publicKeyOut,
      "--artifacts-dir", artifactsDir,
      "--expected-base-url", "https://updates.runba.dev",
      "--expected-version", "2.0.0",
      "--min-sequence", "1",
    ]);
    assert.equal(verified.status, 0, verified.stderr);
    const verifiedSummary = JSON.parse(verified.stdout);
    assert.equal(verifiedSummary.verified, true);
    assert.equal(verifiedSummary.checkedArtifactFiles.length, 4);

    // 序号门槛高于清单序号必须拒绝，用于发布门禁防回退。
    const rollbackGate = runNode(VERIFY, [
      "--manifest-dir", generated.outDir,
      "--public-key", generated.publicKeyOut,
      "--min-sequence", "2",
    ]);
    assert.notEqual(rollbackGate.status, 0);
    assert.match(rollbackGate.stderr, /回退|低于/u);

    // 篡改实际制品字节：摘要不一致必须拒绝。
    const artifactPath = path.join(artifactsDir, "Runba-2.0.0-linux-x64.deb");
    fs.writeFileSync(artifactPath, Buffer.from("tampered-deb-x!"));
    const tamperedArtifact = runNode(VERIFY, [
      "--manifest-dir", generated.outDir,
      "--public-key", generated.publicKeyOut,
      "--artifacts-dir", artifactsDir,
    ]);
    assert.notEqual(tamperedArtifact.status, 0);
    assert.match(tamperedArtifact.stderr, /SHA-256/u);

    // 篡改清单字节：文件签名失败必须拒绝。
    fs.writeFileSync(artifactPath, Buffer.from("linux-deb-bytes"));
    const manifestPath = path.join(generated.outDir, MANIFEST_FILE_NAME);
    const originalManifest = fs.readFileSync(manifestPath);
    fs.writeFileSync(manifestPath, Buffer.concat([originalManifest, Buffer.from("\n")]));
    const tamperedManifest = runNode(VERIFY, [
      "--manifest-dir", generated.outDir,
      "--public-key", generated.publicKeyOut,
    ]);
    assert.notEqual(tamperedManifest.status, 0);
    assert.match(tamperedManifest.stderr, /清单|签名/u);
    fs.writeFileSync(manifestPath, originalManifest);

    // 错误公钥必须拒绝。
    const otherDir = path.join(workDir, "other-key");
    fs.mkdirSync(otherDir, { recursive: true });
    createTempKey(otherDir, "other.pem");
    const wrongKeyOut = path.join(otherDir, "wrong-public.txt");
    const otherKey = createKeyPairFromSeed(Buffer.alloc(32, 0x42));
    fs.writeFileSync(wrongKeyOut, otherKey.publicKeyText, "utf8");
    const wrongKey = runNode(VERIFY, [
      "--manifest-dir", generated.outDir,
      "--public-key", wrongKeyOut,
    ]);
    assert.notEqual(wrongKey.status, 0);
    assert.match(wrongKey.stderr, /不在预信任|key|公钥|验签/u);
  });
});

test("CLI 生成与 verify 拒绝测试公钥、非法 URL、版本与序号", () => {
  withTempDir((workDir) => {
    createTempKey(workDir);
    const artifactsDir = createArtifacts(workDir, "2.0.0", {
      "Runba-2.0.0-windows-x64-setup.exe": Buffer.from("installer"),
    });
    for (const [label, overrides] of [
      ["http", { "--base-url": "http://updates.runba.dev" }],
      ["test-host", { "--base-url": "https://updates.runba.test" }],
      ["localhost", { "--base-url": "https://localhost" }],
      ["credentials", { "--base-url": "https://user:pass@updates.runba.dev" }],
      ["ipv6-mapped", { "--base-url": "https://[::ffff:127.0.0.1]" }],
      ["ipv6-ula", { "--base-url": "https://[fd12:3456::1]" }],
      ["ipv6-link-local", { "--base-url": "https://[fe80::1]" }],
      ["bad-version", { "--version": "2.0" }],
      ["zero-sequence", { "--sequence": "0" }],
      ["float-sequence", { "--sequence": "1.0" }],
    ]) {
      const result = runGenerate(workDir, artifactsDir, overrides);
      assert.notEqual(result.status, 0, `${label} 应失败`);
    }
    const testKeyPair = createKeyPairFromSeed(Buffer.alloc(32, 16));
    assert.equal(KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS.includes(testKeyPair.fingerprintSha256), true);
    const testKeyPath = path.join(workDir, "test-key.pem");
    fs.writeFileSync(testKeyPath, testKeyPair.privateKey.export({ format: "pem", type: "pkcs8" }), "utf8");
    const outDir = path.join(workDir, "test-key-out");
    const rejected = runNode(GENERATE, [
      "--artifacts-dir", artifactsDir,
      "--out", outDir,
      "--version", "2.0.0",
      "--sequence", "1",
      "--base-url", "https://updates.runba.dev",
      "--private-key", testKeyPath,
    ]);
    assert.notEqual(rejected.status, 0);
    assert.match(rejected.stderr, /测试公钥/u);
    assert.equal(fs.existsSync(path.join(outDir, MANIFEST_FILE_NAME)), false);
  });
});

test("清单结构与签名验证拒绝浮点整数、未知字段、非法 URL 与错误扩展名", () => {
  // 正向路径使用临时生成密钥，不以仓内公开测试种子冒充正式。
  const keyPair = describeKeyPair(generateKeyPairSync("ed25519").privateKey);
  const artifact = Buffer.from("artifact-bytes");
  const valid = {
    "windows-x64": {
      url: "https://updates.runba.dev/Runba-2.0.0-windows-x64-setup.exe",
      size: artifact.length,
      sha256: sha256Hex(artifact),
    },
  };
  const manifestBytes = buildManifestBytes({ version: "2.0.0", sequence: 1, notes: null, artifacts: valid });
  const signed = signManifest(manifestBytes, 1, keyPair.privateKey);
  const verified = verifyManifestMaterial(manifestBytes, signed.signatureText, keyPair.publicKeyText);
  assert.equal(verified.version, "2.0.0");
  assert.equal(verified.sequence, 1);

  const invalidManifests = [
    '{"schemaVersion":1,"sequence":1.0,"version":"2.0.0","artifacts":{}}',
    '{"schemaVersion":1,"sequence":1,"version":"2.0.0","extra":true,"artifacts":{}}',
    `{"schemaVersion":1,"sequence":1,"version":"2.0.0","artifacts":{"windows-x64":{"url":"http://updates.runba.dev/a.exe","size":1,"sha256":"${"a".repeat(64)}"}}}`,
    `{"schemaVersion":1,"sequence":1,"version":"2.0.0","artifacts":{"windows-x64":{"url":"https://updates.runba.dev/a.sh","size":1,"sha256":"${"a".repeat(64)}"}}}`,
    `{"schemaVersion":1,"sequence":1,"version":"2.0.0","artifacts":{"windows-x64":{"url":"https://updates.runba.dev/a.exe","size":1.0,"sha256":"${"a".repeat(64)}"}}}`,
    `{"schemaVersion":1,"sequence":1,"version":"2.0.0","artifacts":{"windows-x64":{"url":"https://updates.runba.dev/a.exe","size":${MAX_ARTIFACT_BYTES + 1},"sha256":"${"a".repeat(64)}"}}}`,
    `{"schemaVersion":1,"sequence":1,"version":"2.0.0","artifacts":{"linux-x64":{"url":"https://updates.runba.dev/a.exe","size":1,"sha256":"${"a".repeat(64)}"}}}`,
    `{"schemaVersion":1,"sequence":1,"version":"2.0.0","artifacts":{"linux-x64":{"url":"https://updates.runba.dev/a.AppImage","size":1,"sha256":"${"a".repeat(64)}"}}}`,
    `{"schemaVersion":1,"sequence":1,"version":"2.0.0","notes":{"fr-FR":"x"},"artifacts":{"windows-x64":{"url":"https://updates.runba.dev/a.exe","size":1,"sha256":"${"a".repeat(64)}"}}}`,
    `{"schemaVersion":1,"sequence":1,"version":"2.0.0","artifacts":{"windows-x64":{"url":"https://updates.runba.dev/a.msi","size":1,"sha256":"${"a".repeat(64)}"}}}`,
    `{"schemaVersion":1,"sequence":1,"version":"2.0.0","artifacts":{"macos-x64":{"url":"https://updates.runba.dev/a.pkg","size":1,"sha256":"${"a".repeat(64)}"}}}`,
  ];
  for (const text of invalidManifests) {
    assert.throws(() => parseManifestBytes(Buffer.from(text, "utf8")), /清单|制品|URL|notes|字段|版本|大小|摘要|扩展名|数量|出现|字面量|目标/u);
  }

  // 相同 trusted comment 与外层签名篡改必须被区分和拒绝。
  const badSignatureLines = signed.signatureText.split("\n");
  const badSignatureBlob = Buffer.from(badSignatureLines[1], "base64");
  badSignatureBlob[badSignatureBlob.length - 1] ^= 0xff;
  badSignatureLines[1] = badSignatureBlob.toString("base64");
  const badSignature = badSignatureLines.join("\n");
  assert.throws(
    () => verifyManifestMaterial(manifestBytes, badSignature, keyPair.publicKeyText),
    /签名/u,
  );
  const badComment = signed.signatureText.replace("sequence=1", "sequence=2");
  assert.throws(
    () => verifyManifestMaterial(manifestBytes, badComment, keyPair.publicKeyText),
    /全局签名|序号/u,
  );
  const leadingZero = signed.signatureText.replace("sequence=1", "sequence=01");
  assert.throws(
    () => verifyManifestMaterial(manifestBytes, leadingZero, keyPair.publicKeyText),
    /全局签名|序号/u,
  );
  const mismatched = signManifest(manifestBytes, 2, keyPair.privateKey);
  assert.throws(
    () => verifyManifestMaterial(manifestBytes, mismatched.signatureText, keyPair.publicKeyText),
    /序号/u,
  );
  // 未知密钥与错误公钥指纹固定值都应被拒绝。
  const other = describeKeyPair(generateKeyPairSync("ed25519").privateKey);
  assert.throws(
    () => verifyManifestMaterial(manifestBytes, signed.signatureText, other.publicKeyText),
    /key id|公钥/u,
  );
  assert.throws(
    () => verifyManifestMaterial(manifestBytes, signed.signatureText, keyPair.publicKeyText, {
      expectedFingerprintSha256: "0".repeat(64),
    }),
    /指纹/u,
  );
});

test("显式 --artifact 可组合不同平台发行目录，verify 支持 RUNBA_UPDATE_* 环境变量", () => {
  withTempDir((workDir) => {
    const { keyPath } = createTempKey(workDir);
    const winDir = path.join(workDir, "dist-windows-x64");
    const linuxDir = path.join(workDir, "dist-linux-arm64");
    fs.mkdirSync(winDir, { recursive: true });
    fs.mkdirSync(linuxDir, { recursive: true });
    const winPath = path.join(winDir, "Runba-2.0.0-windows-x64-setup.exe");
    const linuxPath = path.join(linuxDir, "Runba-2.0.0-linux-arm64.deb");
    fs.writeFileSync(winPath, Buffer.from("windows-explicit"));
    fs.writeFileSync(linuxPath, Buffer.from("linux-explicit"));
    const outDir = path.join(workDir, "out");
    const publicKeyOut = path.join(workDir, "public-key.txt");
    const generated = runNode(
      GENERATE,
      [
        "--out", outDir,
        "--version", "2.0.0",
        "--sequence", "3",
        "--artifact", `windows-x64=${winPath}`,
        "--artifact", `linux-arm64=${linuxPath}`,
        "--public-key-out", publicKeyOut,
      ],
      {
        RUNBA_UPDATE_URL: "https://updates.runba.dev",
        RUNBA_UPDATE_PRIVATE_KEY_PATH: keyPath,
      },
    );
    assert.equal(generated.status, 0, generated.stderr);
    const generatedSummary = JSON.parse(generated.stdout);
    const publicKeyText = fs.readFileSync(publicKeyOut, "utf8");
    const fingerprint = generatedSummary.keyFingerprintSha256;
    const verified = runNode(VERIFY, ["--manifest-dir", outDir, "--expected-version", "2.0.0"], {
      RUNBA_UPDATE_PUBLIC_KEY: publicKeyText,
      RUNBA_UPDATE_PUBLIC_KEY_SHA256: fingerprint,
      RUNBA_UPDATE_URL: "https://updates.runba.dev",
    });
    assert.equal(verified.status, 0, verified.stderr);
    const summary = JSON.parse(verified.stdout);
    assert.equal(summary.sequence, 3);
    assert.equal(summary.keyFingerprintSha256, fingerprint);
    assert.deepEqual(sort(summary.artifacts.map((item) => item.target)), ["linux-arm64", "windows-x64"]);
    assert.equal(verified.stdout.includes("PRIVATE KEY"), false);
    const mismatch = runNode(
      VERIFY,
      ["--manifest-dir", outDir, "--expected-fingerprint", "0".repeat(64)],
      {
        RUNBA_UPDATE_PUBLIC_KEY: publicKeyText,
        RUNBA_UPDATE_URL: "https://updates.runba.dev",
      },
    );
    assert.notEqual(mismatch.status, 0);
    assert.match(mismatch.stderr, /指纹/u);
    // 生成入口在提供独立指纹时同样核对私钥派生公钥，防止用错签名密钥。
    const pinnedGenerate = runNode(
      GENERATE,
      [
        "--out", path.join(workDir, "pinned-out"),
        "--version", "2.0.0",
        "--sequence", "4",
        "--artifact", `windows-x64=${winPath}`,
        "--private-key", keyPath,
      ],
      {
        RUNBA_UPDATE_URL: "https://updates.runba.dev",
        RUNBA_UPDATE_PUBLIC_KEY_SHA256: fingerprint,
      },
    );
    assert.equal(pinnedGenerate.status, 0, pinnedGenerate.stderr);
    const wrongPinGenerate = runNode(
      GENERATE,
      [
        "--out", path.join(workDir, "wrong-pin-out"),
        "--version", "2.0.0",
        "--sequence", "4",
        "--artifact", `windows-x64=${winPath}`,
        "--private-key", keyPath,
      ],
      {
        RUNBA_UPDATE_URL: "https://updates.runba.dev",
        RUNBA_UPDATE_PUBLIC_KEY_SHA256: "0".repeat(64),
      },
    );
    assert.notEqual(wrongPinGenerate.status, 0);
    assert.match(wrongPinGenerate.stderr, /指纹/u);
  });
});

/** 对字符串数组做与区域设置无关的稳定排序。 */
function sort(values) {
  return [...values].sort((left, right) => (left < right ? -1 : left > right ? 1 : 0));
}

test("共享 Rust/Node 夹具可通过验证且公开测试密钥在正式验证中被拒绝", () => {
  const manifest = fs.readFileSync(path.join(FIXTURE_DIR, MANIFEST_FILE_NAME));
  const signature = fs.readFileSync(path.join(FIXTURE_DIR, SIGNATURE_FILE_NAME), "utf8");
  const publicKey = fs.readFileSync(path.join(FIXTURE_DIR, "public-key.txt"), "utf8");
  assert.throws(
    () => verifyManifestMaterial(manifest, signature, publicKey),
    /测试公钥/u,
  );
  const verified = verifyManifestMaterial(manifest, signature, publicKey, { allowTestKey: true });
  assert.equal(verified.version, "2.0.0");
  assert.equal(verified.sequence, 1);
  assert.equal(verified.keyIdHex, "D5BE4E41EF38FB79");
  assert.equal(verified.manifest.artifacts["windows-x64"].fileName, "Runba-2.0.0-windows-x64-setup.exe");
  assert.equal(
    verified.manifest.artifacts["windows-x64"].url,
    artifactUrlFor("https://updates.runba.dev", "Runba-2.0.0-windows-x64-setup.exe"),
  );
  const pinned = verifyManifestMaterial(manifest, signature, publicKey, {
    allowTestKey: true,
    expectedFingerprintSha256: verified.fingerprintSha256.toUpperCase(),
  });
  assert.equal(pinned.fingerprintSha256, verified.fingerprintSha256);
  assert.throws(
    () => verifyManifestMaterial(manifest, signature, publicKey, {
      allowTestKey: true,
      expectedFingerprintSha256: "0".repeat(64),
    }),
    /指纹/u,
  );
});

test("共用测试指纹源覆盖全部公开测试种子，Node 校验拒绝且 IPv6 私网/映射被拒", () => {
  const seedFingerprints = [];
  for (const byte of [1, 2, 4, 11, 12, 16, 21, 31, 0x11, 0x22, 0x24, 0x25, 0x41, 0x42, 0x43]) {
    seedFingerprints.push(createKeyPairFromSeed(Buffer.alloc(32, byte)).fingerprintSha256);
  }
  const vectorSeeds = [
    Buffer.from(Array.from({ length: 32 }, (_, index) => index)),
    Buffer.from(Array.from({ length: 32 }, (_, index) => 0x20 + index)),
    Buffer.from(Array.from({ length: 32 }, (_, index) => 0x40 + index)),
  ];
  for (const seed of vectorSeeds) {
    seedFingerprints.push(createKeyPairFromSeed(seed).fingerprintSha256);
  }
  assert.equal(seedFingerprints.length, 18);
  for (const fingerprint of seedFingerprints) {
    assert.equal(KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS.includes(fingerprint), true, `共用清单缺少 ${fingerprint}`);
  }
  for (const byte of [1, 2, 4, 0x11, 0x22, 0x41, 0x42]) {
    const rawFingerprint = createHash("sha256").update(Buffer.alloc(32, byte)).digest("hex");
    assert.equal(
      KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS.includes(rawFingerprint),
      true,
      `共用清单缺少原始公钥材料指纹 ${rawFingerprint}`,
    );
  }
  assert.equal(
    KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS.includes("7a55c5f467181fb08daf85cba6cbde8c1f78df7eb9d1bf7ad73056f8e82bbb44"),
    true,
  );
  assert.equal(KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS.length >= 26, true);
  for (const byte of [16, 0x42, 0x24]) {
    const key = createKeyPairFromSeed(Buffer.alloc(32, byte));
    assert.throws(() => parsePublicKeyText(key.publicKeyText), /测试公钥/u);
    assert.equal(parsePublicKeyText(key.publicKeyText, { allowTestKey: true }).fingerprintSha256, key.fingerprintSha256);
  }
  assert.deepEqual(
    parseTestKeyFingerprints("# comment\n\n  # indented\n" + `${'a'.repeat(64)}\n`),
    ["a".repeat(64)],
  );
  for (const bad of [
    `${'A'.repeat(64)}\n`,
    `${'a'.repeat(63)}\n`,
    `${'g'.repeat(64)}\n`,
    `${'a'.repeat(64)}\n${'a'.repeat(64)}\n`,
    "# only comments\n",
  ]) {
    assert.throws(() => parseTestKeyFingerprints(bad));
  }
  for (const url of [
    "https://[::1]",
    "https://[::]",
    "https://[::ffff:127.0.0.1]",
    "https://[::ffff:10.0.0.1]",
    "https://[::ffff:192.168.1.1]",
    "https://[::ffff:169.254.1.1]",
    "https://[fe80::1]",
    "https://[fc00::1]",
    "https://[fd12:3456::1]",
    "https://[fec0::1]",
    "https://[ff02::1]",
    "https://[64:ff9b::127.0.0.1]",
    "https://[::ffff:8.8.8.8]",
  ]) {
    assert.throws(() => validateHttpsPublicUrl(url), /IPv6|测试|主机/u, url);
  }
  assert.equal(validateHttpsPublicUrl("https://[2606:4700:4700::1111]/updates"), "https://[2606:4700:4700::1111]/updates");
  // 清单中的制品地址同样拒绝映射 IPv6。
  const invalidMapped = `{"schemaVersion":1,"sequence":1,"version":"2.0.0","artifacts":{"windows-x64":{"url":"https://[::ffff:127.0.0.1]/Runba-2.0.0-windows-x64-setup.exe","size":1,"sha256":"${'a'.repeat(64)}"}}}`;
  assert.throws(() => parseManifestBytes(Buffer.from(invalidMapped, "utf8")), /IPv6|URL|主机/u);
});
