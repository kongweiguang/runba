// @author kongweiguang
//! P24 主程序更新清单 v1 生成入口。
//!
//! 用法示例：
//!   node packaging/update/generate.mjs --artifacts-dir <dir> --out <dir> \
//!     --version 1.1.0 --sequence 2 --base-url https://updates.runba.dev \
//!     --private-key <受保护的 PKCS#8/32字节种子文件> [--notes-zh ...] [--notes-en ...]
//!
//! 约束：不访问网络、不调用 Cargo、不修改系统；只写 `--out` 下的固定两个文件与可选公钥
//! 输出。正式私钥仅由受保护环境提供且不进入仓库或以测试公钥冒充正式信任。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS,
  MANIFEST_FILE_NAME,
  MAX_ARTIFACT_BYTES,
  SIGNATURE_FILE_NAME,
  TARGETS,
  artifactFileNameForTarget,
  artifactUrlFor,
  buildManifestBytes,
  listRegularFiles,
  loadKeyPair,
  normalizeBaseUrl,
  normalizeFingerprintHex,
  sha256Hex,
  signManifest,
  validateSequence,
  validateVersion,
  verifyManifestMaterial,
  writeFileAtomic,
} from "./manifest-v1.mjs";

/** 打印用法与参数约束；供发布负责人直接查看，不读取私钥内容。 */
function usage() {
  process.stdout.write(
    [
      "Usage: node packaging/update/generate.mjs --out <dir> --version <x.y.z> --sequence <n> --private-key <file>",
      "       (--artifacts-dir <dir> [--linux-format deb|appimage] | --artifact <target=path> [--artifact ...])",
      "       [--base-url <https://...>] [--public-key-sha256 <sha256>] [--notes-zh <text>] [--notes-en <text>]",
      "       [--public-key-out <file>]",
      "",
      "Environment fallback: RUNBA_UPDATE_URL, RUNBA_UPDATE_PRIVATE_KEY_PATH, RUNBA_UPDATE_PUBLIC_KEY_SHA256.",
      "Targets: windows-x64, windows-arm64, macos-x64, macos-arm64, linux-x64, linux-arm64.",
      "",
    ].join("\n"),
  );
}

/** 解析严格的 `--key value` 参数；拒绝未知参数、缺值与重复单值参数，避免发布脚本拼写错误被忽略。 */
function parseArgs(argv) {
  const options = {
    artifactsDir: "",
    out: "",
    version: "",
    sequence: "",
    baseUrl: "",
    publicKeySha256: "",
    privateKey: "",
    notesZh: undefined,
    notesEn: undefined,
    linuxFormat: "deb",
    artifacts: [],
    publicKeyOut: "",
  };
  const seen = new Set();
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--help" || arg === "-h") {
      usage();
      process.exit(0);
    }
    if (!arg.startsWith("--")) throw new Error(`未知位置参数：${arg}`);
    const eq = arg.indexOf("=");
    const key = eq === -1 ? arg.slice(2) : arg.slice(2, eq);
    let value = eq === -1 ? undefined : arg.slice(eq + 1);
    if (key === "artifact") {
      if (value === undefined) {
        index += 1;
        value = argv[index];
      }
      if (value === undefined || value === "") throw new Error("--artifact 缺少 target=path 参数");
      options.artifacts.push(value);
      continue;
    }
    const mapping = {
      "artifacts-dir": "artifactsDir",
      out: "out",
      version: "version",
      sequence: "sequence",
      "base-url": "baseUrl",
      "public-key-sha256": "publicKeySha256",
      "private-key": "privateKey",
      "notes-zh": "notesZh",
      "notes-en": "notesEn",
      "linux-format": "linuxFormat",
      "public-key-out": "publicKeyOut",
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

/** 转义版本号用于产物文件名匹配，版本只允许 SemVer 安全字符。 */
function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&");
}

/** 自动发现当前版本对应的发行安装包：Windows setup.exe、macOS dmg、Linux deb/AppImage。 */
function discoverArtifacts(artifactsDir, version, linuxFormat) {
  if (!fs.existsSync(artifactsDir) || !fs.statSync(artifactsDir).isDirectory()) {
    throw new Error(`制品目录不存在或不是目录：${artifactsDir}`);
  }
  const versionText = escapeRegExp(version);
  const patterns = [
    ["windows", new RegExp(`^Runba-${versionText}-windows-(x64|arm64)-setup\\.exe$`, "u")],
    ["macos", new RegExp(`^Runba-${versionText}-macos-(x64|arm64)\\.dmg$`, "u")],
    [
      "linux",
      linuxFormat === "appimage"
        ? new RegExp(`^Runba-${versionText}-linux-(x64|arm64)\\.AppImage$`, "u")
        : new RegExp(`^Runba-${versionText}-linux-(x64|arm64)\\.deb$`, "u"),
    ],
  ];
  const matched = new Map();
  for (const fileName of listRegularFiles(artifactsDir)) {
    for (const [os, pattern] of patterns) {
      const match = pattern.exec(fileName);
      if (!match) continue;
      const target = `${os}-${match[1]}`;
      if (matched.has(target)) {
        throw new Error(`目标 ${target} 匹配到多个制品：${matched.get(target)} / ${fileName}`);
      }
      matched.set(target, path.join(artifactsDir, fileName));
    }
  }
  if (matched.size === 0) {
    throw new Error(`制品目录中没有找到 Runba-${version} 的发行安装包`);
  }
  return matched;
}

/** 解析显式 `target=path`，拒绝符号链接与非常规文件，返回目标到路径的映射。 */
function collectExplicitArtifacts(entries) {
  const matched = new Map();
  for (const entry of entries) {
    const separator = entry.indexOf("=");
    if (separator <= 0 || separator === entry.length - 1) {
      throw new Error(`--artifact 必须是 target=path，实际：${entry}`);
    }
    const target = entry.slice(0, separator);
    const filePath = path.resolve(entry.slice(separator + 1));
    if (!(target in TARGETS)) {
      throw new Error(`--artifact 未知目标平台：${target}`);
    }
    if (matched.has(target)) throw new Error(`--artifact 重复目标：${target}`);
    let metadata;
    try {
      metadata = fs.lstatSync(filePath);
    } catch {
      throw new Error(`制品文件不存在：${filePath}`);
    }
    if (!metadata.isFile() || metadata.isSymbolicLink()) {
      throw new Error(`制品必须是普通文件且不是符号链接：${filePath}`);
    }
    matched.set(target, filePath);
  }
  return matched;
}

/** 读取每个目标制品并生成 URL/大小/摘要；全程只读输入文件，不修改发行产物。 */
function describeArtifacts(matched, baseUrl) {
  const artifacts = {};
  const summary = [];
  for (const target of [...matched.keys()].sort()) {
    const filePath = matched.get(target);
    const fileName = path.basename(filePath);
    const url = artifactUrlFor(baseUrl, fileName);
    artifactFileNameForTarget(target, url);
    const data = fs.readFileSync(filePath);
    if (data.length < 1 || data.length > MAX_ARTIFACT_BYTES) {
      throw new Error(`制品 ${fileName} 大小超出 1-${MAX_ARTIFACT_BYTES} 字节范围`);
    }
    const sha256 = sha256Hex(data);
    artifacts[target] = { url, size: data.length, sha256 };
    summary.push({ target, fileName, size: data.length, sha256, url });
  }
  return { artifacts, summary };
}

/** 主入口：校验参数、构造并签名清单、回读验签与制品摘要，最后原子写出固定文件。 */
function main() {
  const options = parseArgs(process.argv.slice(2));
  if (!options.out) throw new Error("缺少 --out");
  if (!options.version) throw new Error("缺少 --version");
  if (!options.sequence) throw new Error("缺少 --sequence");
  const privateKeyPath = options.privateKey || process.env.RUNBA_UPDATE_PRIVATE_KEY_PATH || "";
  if (!privateKeyPath) throw new Error("缺少 --private-key（或 RUNBA_UPDATE_PRIVATE_KEY_PATH）");
  const baseUrlRaw = options.baseUrl || process.env.RUNBA_UPDATE_URL || "";
  if (!baseUrlRaw) throw new Error("缺少 --base-url（或 RUNBA_UPDATE_URL）");
  const baseUrl = normalizeBaseUrl(baseUrlRaw.trim());
  const version = validateVersion(options.version);
  if (!/^(0|[1-9]\d*)$/u.test(options.sequence)) throw new Error("--sequence 必须是规范正整数");
  const sequence = validateSequence(Number(options.sequence), "--sequence");
  if (!["deb", "appimage"].includes(options.linuxFormat)) {
    throw new Error("--linux-format 只支持 deb 或 appimage");
  }
  if (options.artifacts.length > 0 && options.artifactsDir) {
    throw new Error("--artifacts-dir 与 --artifact 只能二选一");
  }
  if (options.artifacts.length === 0 && !options.artifactsDir) {
    throw new Error("必须提供 --artifacts-dir 或至少一个 --artifact");
  }
  const matched = options.artifacts.length > 0
    ? collectExplicitArtifacts(options.artifacts)
    : discoverArtifacts(path.resolve(options.artifactsDir), version, options.linuxFormat);
  const keyPair = loadKeyPair(path.resolve(privateKeyPath));
  if (KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS.includes(keyPair.fingerprintSha256)) {
    throw new Error("私钥对应仓库公开测试公钥，拒绝生成正式更新清单");
  }
  const expectedFingerprintRaw = options.publicKeySha256 || process.env.RUNBA_UPDATE_PUBLIC_KEY_SHA256 || "";
  if (expectedFingerprintRaw.trim() !== "") {
    const expected = normalizeFingerprintHex(expectedFingerprintRaw.trim(), "期望公钥指纹");
    if (keyPair.fingerprintSha256 !== expected) {
      throw new Error(`公钥指纹与 RUNBA_UPDATE_PUBLIC_KEY_SHA256 不一致：期望 ${expected}，实际 ${keyPair.fingerprintSha256}`);
    }
  }
  const notes = {};
  if (options.notesZh !== undefined) notes["zh-CN"] = options.notesZh.trim();
  if (options.notesEn !== undefined) notes["en-US"] = options.notesEn.trim();
  if (Object.keys(notes).length > 0) {
    for (const value of Object.values(notes)) {
      if (value === "") throw new Error("发布说明不得为空白");
    }
  }
  const { artifacts, summary } = describeArtifacts(matched, baseUrl);
  const manifestBytes = buildManifestBytes({
    version,
    sequence,
    notes: Object.keys(notes).length > 0 ? notes : null,
    artifacts,
  });
  const signed = signManifest(manifestBytes, sequence, keyPair.privateKey);
  const verified = verifyManifestMaterial(manifestBytes, signed.signatureText, keyPair.publicKeyText);
  // 生成后立即用同一验证入口复核所有输入摘要，防止生成阶段与验证阶段口径漂移。
  for (const item of summary) {
    const data = fs.readFileSync(matched.get(item.target));
    if (data.length !== item.size || sha256Hex(data) !== item.sha256) {
      throw new Error(`生成后回读制品摘要不一致：${item.fileName}`);
    }
  }
  const outDir = path.resolve(options.out);
  fs.mkdirSync(outDir, { recursive: true });
  const manifestPath = path.join(outDir, MANIFEST_FILE_NAME);
  const signaturePath = path.join(outDir, SIGNATURE_FILE_NAME);
  writeFileAtomic(manifestPath, manifestBytes);
  writeFileAtomic(signaturePath, Buffer.from(signed.signatureText, "utf8"));
  if (options.publicKeyOut) {
    writeFileAtomic(path.resolve(options.publicKeyOut), Buffer.from(keyPair.publicKeyText, "utf8"));
  }
  process.stdout.write(
    `${JSON.stringify(
      {
        generated: true,
        version: verified.version,
        sequence: verified.sequence,
        keyIdHex: verified.keyIdHex,
        keyFingerprintSha256: verified.fingerprintSha256,
        manifestSha256: verified.manifestSha256,
        signatureBytes: verified.signatureBytes,
        manifestPath,
        signaturePath,
        publicKeyOut: options.publicKeyOut ? path.resolve(options.publicKeyOut) : null,
        artifacts: summary,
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
    process.stderr.write(`generate.mjs: ${error instanceof Error ? error.message : String(error)}\n`);
    process.exit(1);
  }
}
