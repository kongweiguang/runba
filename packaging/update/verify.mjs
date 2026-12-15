// @author kongweiguang
//! P24 主程序更新清单 v1 验证入口（供发布门禁与人工复验）。
//!
//! 用法示例：
//!   node packaging/update/verify.mjs --manifest-dir <dir> \
//!     [--public-key <file>] [--artifacts-dir <dir>] \
//!     [--expected-base-url <https://...>] [--expected-version <x.y.z>] [--min-sequence <n>]
//!
//! 公钥默认从 `RUNBA_UPDATE_PUBLIC_KEY` 读取，独立指纹固定默认从
//! `RUNBA_UPDATE_PUBLIC_KEY_SHA256` 读取，期望基础地址默认从 `RUNBA_UPDATE_URL` 读取；
//! 主机运行时不会读取这些运行时环境变量，只有本离线验证工具使用它们。`--allow-test-key` 仅供
//! 仓库测试夹具复验，正式发布门禁不得传入。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  MANIFEST_FILE_NAME,
  SIGNATURE_FILE_NAME,
  artifactUrlFor,
  normalizeBaseUrl,
  validateSequence,
  verifyArtifactFiles,
  verifyManifestMaterial,
} from "./manifest-v1.mjs";

/** 打印验证入口用法与参数，不输出公钥以外的敏感材料。 */
function usage() {
  process.stdout.write(
    [
      "Usage: node packaging/update/verify.mjs --manifest-dir <dir> [--public-key <file>]",
      "       [--artifacts-dir <dir>] [--expected-base-url <https://...>]",
      "       [--expected-fingerprint <sha256>] [--expected-version <x.y.z>]",
      "       [--min-sequence <n>] [--allow-test-key]",
      "",
      "Environment fallback: RUNBA_UPDATE_PUBLIC_KEY, RUNBA_UPDATE_PUBLIC_KEY_SHA256, RUNBA_UPDATE_URL.",
      "",
    ].join("\n"),
  );
}

/** 解析严格命令行参数；布尔开关与单值参数分开处理，拒绝未知参数和重复值。 */
function parseArgs(argv) {
  const options = {
    manifestDir: "",
    publicKey: "",
    artifactsDir: "",
    expectedBaseUrl: "",
    expectedFingerprint: null,
    expectedVersion: "",
    minSequence: "",
    allowTestKey: false,
  };
  const seen = new Set();
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--help" || arg === "-h") {
      usage();
      process.exit(0);
    }
    if (arg === "--allow-test-key") {
      if (seen.has(arg)) throw new Error("参数重复：--allow-test-key");
      seen.add(arg);
      options.allowTestKey = true;
      continue;
    }
    if (!arg.startsWith("--")) throw new Error(`未知位置参数：${arg}`);
    const eq = arg.indexOf("=");
    const key = eq === -1 ? arg.slice(2) : arg.slice(2, eq);
    let value = eq === -1 ? undefined : arg.slice(eq + 1);
    const mapping = {
      "manifest-dir": "manifestDir",
      "public-key": "publicKey",
      "artifacts-dir": "artifactsDir",
      "expected-base-url": "expectedBaseUrl",
      "expected-fingerprint": "expectedFingerprint",
      "expected-version": "expectedVersion",
      "min-sequence": "minSequence",
    };
    if (!(key in mapping)) throw new Error(`未知参数：--${key}`);
    if (seen.has(key)) throw new Error(`参数重复：--${key}`);
    seen.add(key);
    if (value === undefined) {
      index += 1;
      value = argv[index];
    }
    if (value === undefined) throw new Error(`--${key} 缺少参数值`);
    options[mapping[key]] = value;
  }
  return options;
}

/** 主入口：验签、检查版本/基础地址/序号门槛、核对实际制品文件，并输出结构化摘要。 */
function main() {
  const options = parseArgs(process.argv.slice(2));
  if (!options.manifestDir) throw new Error("缺少 --manifest-dir");
  const manifestDir = path.resolve(options.manifestDir);
  const manifestPath = path.join(manifestDir, MANIFEST_FILE_NAME);
  const signaturePath = path.join(manifestDir, SIGNATURE_FILE_NAME);
  for (const file of [manifestPath, signaturePath]) {
    let metadata;
    try {
      metadata = fs.lstatSync(file);
    } catch {
      throw new Error(`缺少清单文件：${file}`);
    }
    if (!metadata.isFile() || metadata.isSymbolicLink()) {
      throw new Error(`清单路径不是普通文件：${file}`);
    }
  }
  let publicKeyText;
  if (options.publicKey) {
    const publicKeyPath = path.resolve(options.publicKey);
    const metadata = fs.lstatSync(publicKeyPath);
    if (!metadata.isFile() || metadata.isSymbolicLink()) {
      throw new Error(`公钥路径不是普通文件：${publicKeyPath}`);
    }
    publicKeyText = fs.readFileSync(publicKeyPath, "utf8");
  } else {
    publicKeyText = process.env.RUNBA_UPDATE_PUBLIC_KEY ?? "";
  }
  if (publicKeyText.trim() === "") {
    throw new Error("缺少公钥：请传 --public-key <file> 或 RUNBA_UPDATE_PUBLIC_KEY");
  }
  const manifestBytes = fs.readFileSync(manifestPath);
  const signatureText = fs.readFileSync(signaturePath, "utf8");
  if (options.expectedFingerprint !== null && options.expectedFingerprint.trim() === "") {
    throw new Error("--expected-fingerprint 不得为空");
  }
  const expectedFingerprint = options.expectedFingerprint ?? process.env.RUNBA_UPDATE_PUBLIC_KEY_SHA256 ?? "";
  const verifyOptions = { allowTestKey: options.allowTestKey };
  if (options.expectedFingerprint !== null || expectedFingerprint.trim() !== "") {
    verifyOptions.expectedFingerprintSha256 = expectedFingerprint.trim();
  }
  const verified = verifyManifestMaterial(manifestBytes, signatureText, publicKeyText, verifyOptions);
  if (options.expectedVersion && verified.version !== options.expectedVersion) {
    throw new Error(`版本不匹配：期望 ${options.expectedVersion}，实际 ${verified.version}`);
  }
  if (options.minSequence !== "") {
    if (!/^[1-9][0-9]*$/u.test(options.minSequence)) throw new Error("--min-sequence 必须是规范正整数");
    const minSequence = validateSequence(Number(options.minSequence), "--min-sequence");
    if (verified.sequence < minSequence) {
      throw new Error(`清单序号回退：${verified.sequence} 低于最小允许序号 ${minSequence}`);
    }
  }
  const baseUrlRaw = options.expectedBaseUrl || process.env.RUNBA_UPDATE_URL || "";
  if (baseUrlRaw) {
    const baseUrl = normalizeBaseUrl(baseUrlRaw.trim());
    for (const [target, artifact] of Object.entries(verified.manifest.artifacts)) {
      const expectedUrl = artifactUrlFor(baseUrl, artifact.fileName);
      if (artifact.url !== expectedUrl) {
        throw new Error(`制品 ${target} URL 与期望基础地址不一致：${artifact.url}`);
      }
    }
  }
  const artifactResults = options.artifactsDir
    ? verifyArtifactFiles(verified.manifest, path.resolve(options.artifactsDir))
    : [];
  process.stdout.write(
    `${JSON.stringify(
      {
        verified: true,
        version: verified.version,
        sequence: verified.sequence,
        keyIdHex: verified.keyIdHex,
        keyFingerprintSha256: verified.fingerprintSha256,
        manifestSha256: verified.manifestSha256,
        signatureBytes: verified.signatureBytes,
        trustedComment: verified.trustedComment,
        notes: verified.manifest.notes,
        artifacts: Object.entries(verified.manifest.artifacts)
          .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0))
          .map(([target, artifact]) => ({
            target,
            fileName: artifact.fileName,
            size: artifact.size,
            sha256: artifact.sha256,
            url: artifact.url,
          })),
        checkedArtifactFiles: artifactResults,
      },
      null,
      2,
    )}\n`,
  );
}

const invokedDirectly = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (invokedDirectly) {
  try {
    main();
  } catch (error) {
    process.stderr.write(`verify.mjs: ${error instanceof Error ? error.message : String(error)}\n`);
    process.exit(1);
  }
}
