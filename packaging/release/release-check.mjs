#!/usr/bin/env node
// @author kongweiguang
//! P24 发行前检查工具：校验正式市场/更新站点公钥配置，回读六目标产物校验和与清单，
//! 校验受控外部签名证据与 P24u 签名更新清单，并生成不含私钥的本地认证报告。
//!
//! 设计约束：
//! - 正式模式不接受仅凭 manifest 布尔字段作为认证证据：Windows 需要受控执行器生成的
//!   Authenticode 独立证据（真实状态/哈希/签名者/时间戳），macOS 需要挂载 DMG 复核后的
//!   codesign/公证票据/Gatekeeper/AppIcon.icns 证据，Linux 需要受控执行器用更新私钥签名的
//!   P24u 更新清单覆盖 Linux 制品摘要；公钥/签名校验使用 Node crypto，不访问网络、不读取
//!   私钥内容、不执行推送或发布。
//! - 默认测试模式拒绝任何正式配置/签名交接变量；正式模式要求独立授权、P24k2 三项市场
//!   配置（含独立公钥指纹）与 P24u 三项更新配置（含 RUNBA_UPDATE_PUBLIC_KEY_SHA256）。

import crypto from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

import {
  KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS,
  MANIFEST_FILE_NAME as UPDATE_MANIFEST_FILE_NAME,
  SIGNATURE_FILE_NAME as UPDATE_SIGNATURE_FILE_NAME,
  artifactUrlFor,
  normalizeBaseUrl as normalizeUpdateBaseUrl,
  normalizeFingerprintHex,
  parseManifestBytes,
  parseTrustedSequence,
  verifyManifestMaterial,
} from "../update/manifest-v1.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, "..", "..");
const DESKTOP_MANIFEST = path.join(REPO_ROOT, "crates", "desktop", "Cargo.toml");
const UPDATE_GENERATE_SCRIPT = path.resolve(REPO_ROOT, "packaging", "update", "generate.mjs");
const PLATFORMS = ["windows", "linux", "macos"];
const ARCHES = ["x64", "arm64"];

/** 手动 GitHub Releases 草稿交接的固定文件名；草稿默认关闭，仅显式 workflow 输入触发。 */
const RELEASE_DRAFT_MANIFEST_FILE = "release-draft.json";
const RELEASE_DRAFT_CHECKSUMS_FILE = "SHA256SUMS.txt";
const RELEASE_DRAFT_NOTES_FILE = "release-notes.md";
const RELEASE_ATTESTATION_FILE = "release-attestation.json";
const RELEASE_DRAFT_KIND = "github-release-draft-handoff";

/** 与 P24u2 共用 `packaging/test-key-fingerprints.txt` 的公开测试材料指纹集合；正式模式全部拒绝。 */
const KNOWN_TEST_KEY_FINGERPRINT_SET = new Set(KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS);

/** 正式环境变量清单；默认测试预检遇到任一项都拒绝，防止测试 workflow 误吸收正式凭据。 */
const FORMAL_ENV_KEYS = [
  "RUNBA_FORMAL_RELEASE_AUTHORIZATION",
  "RUNBA_MARKET_URL",
  "RUNBA_MARKET_PUBLIC_KEY",
  "RUNBA_MARKET_PUBLIC_KEY_SHA256",
  "RUNBA_UPDATE_URL",
  "RUNBA_UPDATE_PUBLIC_KEY",
  "RUNBA_UPDATE_PUBLIC_KEY_SHA256",
  "RUNBA_UPDATE_PRIVATE_KEY_PATH",
  "RUNBA_UPDATE_SEQUENCE",
  "RUNBA_WINDOWS_SIGN_SUBJECT",
  "RUNBA_WINDOWS_SIGN_THUMBPRINT",
  "RUNBA_WINDOWS_TIMESTAMP_URL",
  "RUNBA_WINDOWS_SIGN_TOOL",
  "RUNBA_WINDOWS_SIGN_MACHINE_STORE",
  "RUNBA_MACOS_RELEASE",
  "RUNBA_MACOS_SIGN_IDENTITY",
  "RUNBA_MACOS_NOTARY_PROFILE",
  "RUNBA_MACOS_NOTARY_KEY_PATH",
  "RUNBA_MACOS_NOTARY_KEY_ID",
  "RUNBA_MACOS_NOTARY_ISSUER_ID",
  "RUNBA_MACOS_ENTITLEMENTS",
];

/** 条件不满足立即抛错，调用方统一映射为非零退出与可读原因。 */
function ensure(condition, message) {
  if (!condition) throw new Error(message);
}

/** 计算内存字节的 SHA-256 小写十六进制，用于公钥指纹与合成测试夹具。 */
function sha256Hex(data) {
  return crypto.createHash("sha256").update(data).digest("hex");
}

/** 分块读取文件计算 SHA-256，避免一次把大安装包读入内存，用于校验和/证据回读。 */
function sha256File(file) {
  const fd = fs.openSync(file, "r");
  const hash = crypto.createHash("sha256");
  const buffer = Buffer.allocUnsafe(1024 * 1024);
  try {
    for (;;) {
      const read = fs.readSync(fd, buffer, 0, buffer.length, null);
      if (read === 0) break;
      hash.update(buffer.subarray(0, read));
    }
  } finally {
    fs.closeSync(fd);
  }
  return hash.digest("hex");
}

/** 读取 UTF-8 文本并去掉可选 BOM，保持文档与清单解析一致。 */
function readText(file) {
  const text = fs.readFileSync(file, "utf8");
  return text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
}

/** 读取 JSON 并补充文件路径上下文，避免清单损坏时只剩底层语法错误。 */
function readJson(file) {
  try {
    return JSON.parse(readText(file));
  } catch (error) {
    throw new Error(`读取 JSON 失败 ${file}：${error instanceof Error ? error.message : String(error)}`);
  }
}

/** 确认路径是非空普通文件且不是符号链接，避免校验回读跟随链接越界。 */
function requireRegularFile(file, label, allowEmpty = false) {
  let stat;
  try {
    stat = fs.lstatSync(file);
  } catch (error) {
    throw new Error(`${label} 缺失：${file}（${error instanceof Error ? error.message : String(error)}）`);
  }
  ensure(!stat.isSymbolicLink(), `${label} 不能是符号链接：${file}`);
  ensure(stat.isFile(), `${label} 不是普通文件：${file}`);
  if (!allowEmpty) ensure(stat.size > 0, `${label} 为空文件：${file}`);
  return stat;
}

/** 从桌面 crate 清单提取 [package] version，拒绝 workspace 继承与非双引号值。 */
function parseDesktopVersion(text) {
  let inPackage = false;
  let found = "";
  for (const rawLine of text.split(/\r?\n/u)) {
    const line = rawLine.split("#", 1)[0].trim();
    if (line === "") continue;
    if (line.startsWith("[") && line.endsWith("]")) {
      inPackage = line === "[package]";
      continue;
    }
    if (!inPackage) continue;
    const equals = line.indexOf("=");
    if (equals < 0) continue;
    const key = line.slice(0, equals).trim();
    if (key !== "version") continue;
    const raw = line.slice(equals + 1).trim();
    ensure(!raw.includes("workspace"), "crates/desktop/Cargo.toml 的 version 不能继承 workspace");
    ensure(raw.startsWith('"') && raw.endsWith('"') && raw.length >= 2, "crates/desktop/Cargo.toml 的 version 必须是双引号字符串");
    ensure(found === "", "crates/desktop/Cargo.toml 重复声明 version");
    found = raw.slice(1, -1);
  }
  ensure(found !== "", "crates/desktop/Cargo.toml 缺少 [package] version");
  validateVersion(found);
  return found;
}

/** 校验纯数字 X.Y.Z 版本并限制每段 0..=65535，与 Windows/macOS/Linux 打包接口共同子集一致。 */
function validateVersion(version) {
  ensure(typeof version === "string" && version.length > 0, "版本号不能为空");
  const parts = version.split(".");
  ensure(parts.length === 3, `发行版本必须是纯数字 X.Y.Z，当前：${version}`);
  for (const part of parts) {
    ensure(/^(?:0|[1-9][0-9]*)$/u.test(part), `发行版本段非法或有前导零：${version}`);
    ensure(Number(part) <= 65535, `发行版本段必须在 0..=65535：${version}`);
  }
}

/** 读取工程版本，供 workflow 与校验脚本避免手写版本号漂移。 */
function projectVersion() {
  return parseDesktopVersion(readText(DESKTOP_MANIFEST));
}

/** 规范 Base64 解码并重编码核对，拒绝宽松字符、错误补位与非零尾比特。 */
function decodeBase64Strict(input, label) {
  ensure(typeof input === "string" && input.length > 0, `${label} 为空`);
  ensure(/^[A-Za-z0-9+/]*={0,2}$/u.test(input), `${label} 不是规范 Base64`);
  ensure(input.length % 4 === 0, `${label} 长度不是 4 的倍数`);
  const bytes = Buffer.from(input, "base64");
  ensure(bytes.toString("base64") === input, `${label} 含非规范补位或编码`);
  return bytes;
}

/** 解析两行 .pub 或单行 Base64 Minisign 公钥，核对 42 字节布局与派生 key id，拒绝测试公钥。 */
function parseMinisignPublicKey(text, variable) {
  const trimmed = String(text).trim();
  ensure(trimmed !== "" && trimmed.length <= 4096, `${variable} 必须是非空且不超过 4096 字节的 Minisign 公钥文本`);
  ensure(!trimmed.includes("\0") && !trimmed.startsWith("\uFEFF"), `${variable} 含 NUL 或 BOM`);
  const lines = trimmed.replace(/\r\n/gu, "\n").split("\n");
  let encoded;
  if (lines.length === 1) {
    encoded = lines[0];
  } else if (lines.length === 2) {
    ensure(lines[0].startsWith("untrusted comment: "), `${variable} 公钥首行缺少 untrusted comment 前缀`);
    const comment = lines[0].slice("untrusted comment: ".length);
    ensure(comment.length > 0 && /^[\x20-\x7e]+$/u.test(comment), `${variable} untrusted comment 只能包含可打印 ASCII`);
    encoded = lines[1];
  } else {
    ensure(false, `${variable} 必须是单行 Base64 或两行 .pub 文本`);
  }
  const blob = decodeBase64Strict(encoded, variable);
  ensure(blob.length === 42, `${variable} 公钥块必须是 42 字节，实际 ${blob.length} 字节`);
  ensure(blob.subarray(0, 2).toString("ascii") === "Ed", `${variable} 公钥算法标签必须是 Ed`);
  const declaredKeyId = blob.subarray(2, 10);
  const publicKey = blob.subarray(10, 42);
  const digest = crypto.createHash("sha256").update(publicKey).digest();
  ensure(declaredKeyId.equals(digest.subarray(0, 8)), `${variable} 公钥块 key id 与公钥摘要不一致`);
  const fingerprint = digest.toString("hex");
  ensure(!KNOWN_TEST_KEY_FINGERPRINT_SET.has(fingerprint), `${variable} 是仓库公开测试材料（packaging/test-key-fingerprints.txt），正式构建拒绝使用测试密钥`);
  return {
    fingerprint,
    keyId: Buffer.from(declaredKeyId).reverse().toString("hex").toUpperCase(),
  };
}

/** 判断 IPv4 四段字节是否属于回环、私有、链路本地、CGNAT、文档/基准/保留或组播范围。 */
function isForbiddenIpv4(parts) {
  const [a, b] = parts;
  return (
    a === 0 ||
    a === 10 ||
    (a === 100 && b >= 64 && b <= 127) ||
    a === 127 ||
    (a === 169 && b === 254) ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 0) ||
    (a === 192 && b === 168) ||
    (a === 198 && (b === 18 || b === 19)) ||
    (a === 198 && b === 51) ||
    (a === 203 && b === 0) ||
    a >= 224
  );
}

/** 解析 IPv6 主机名为 8 个 16 位分组；输入是 URL 规范化后的十六进制文本。 */
function parseIpv6Hextets(text) {
  const input = text.toLowerCase();
  const halves = input.split("::");
  if (halves.length > 2) return null;
  const parseSide = (side) => {
    if (side === "") return [];
    const groups = side.split(":");
    const parsed = [];
    for (const group of groups) {
      if (!/^[0-9a-f]{1,4}$/u.test(group)) return null;
      parsed.push(Number.parseInt(group, 16));
    }
    return parsed;
  };
  if (halves.length === 2) {
    const left = parseSide(halves[0]);
    const right = parseSide(halves[1]);
    if (left === null || right === null) return null;
    const missing = 8 - left.length - right.length;
    if (missing < 1) return null;
    return [...left, ...Array(missing).fill(0), ...right];
  }
  const full = parseSide(input);
  return full !== null && full.length === 8 ? full : null;
}

/** 判断 IPv6 分组是否属于回环、ULA、链路本地、站点本地、组播或 IPv4 映射/转换形态。 */
function isForbiddenIpv6(hextets) {
  const isZero = (start, end) => hextets.slice(start, end).every((value) => value === 0);
  if (isZero(0, 8)) return true;
  if (isZero(0, 7) && hextets[7] === 1) return true;
  if ((hextets[0] & 0xfe00) === 0xfc00) return true;
  if ((hextets[0] & 0xffc0) === 0xfe80) return true;
  if ((hextets[0] & 0xffc0) === 0xfec0) return true;
  if ((hextets[0] & 0xff00) === 0xff00) return true;
  if (isZero(0, 5) && hextets[5] === 0xffff) return true;
  if (isZero(0, 6)) return true;
  if (hextets[0] === 0x0064 && hextets[1] === 0xff9b && isZero(2, 6)) return true;
  if (hextets[0] === 0x2002) {
    const embedded = [
      (hextets[1] >> 8) & 0xff,
      hextets[1] & 0xff,
      (hextets[2] >> 8) & 0xff,
      hextets[2] & 0xff,
    ];
    if (isForbiddenIpv4(embedded)) return true;
  }
  return false;
}

/** 校验公网主机与 P24u 更新契约同一口径：拒绝测试域、单标签主机、私网/映射/转换/保留 IP 与非法标签。 */
function validatePublicHost(host, variable) {
  const normalized = String(host).trim().replace(/\.$/u, "").toLowerCase();
  ensure(normalized !== "", `${variable} 缺少主机名`);
  if (
    normalized === "localhost" ||
    normalized.endsWith(".localhost") ||
    normalized.endsWith(".test") ||
    normalized.endsWith(".invalid") ||
    normalized.endsWith(".example") ||
    normalized.endsWith(".example.com") ||
    normalized.endsWith(".example.net") ||
    normalized.endsWith(".example.org")
  ) {
    throw new Error(`${variable} 不得指向测试、保留或本地主机`);
  }
  const bare = normalized.startsWith("[") && normalized.endsWith("]") ? normalized.slice(1, -1) : normalized;
  const ipVersion = net.isIP(bare);
  if (ipVersion === 4) {
    ensure(!isForbiddenIpv4(bare.split(".").map((part) => Number(part))), `${variable} 不得指向回环、私有、链路本地或保留 IPv4 地址`);
    return;
  }
  if (ipVersion === 6) {
    const hextets = parseIpv6Hextets(bare);
    ensure(hextets !== null && !isForbiddenIpv6(hextets), `${variable} 不得指向回环、私有、链路本地、映射或保留 IPv6 地址`);
    return;
  }
  ensure(normalized.includes(".") && normalized.length <= 253, `${variable} 主机名必须是公网域名`);
  for (const label of normalized.split(".")) {
    ensure(
      label.length >= 1 &&
        label.length <= 63 &&
        /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/u.test(label),
      `${variable} 主机名格式非法：${host}`,
    );
  }
}

/** 校验正式市场/更新站点 HTTPS 基础地址，拒绝凭据、查询串、片段、测试域与私有/保留地址。 */
function validatePublicHttpsUrl(variable, value) {
  const trimmed = String(value).trim();
  ensure(trimmed.length > 0 && [...trimmed].length <= 2048, `${variable} 长度必须在 1..=2048 字符`);
  ensure(!/[\u0000-\u0020\u007f]/u.test(trimmed), `${variable} 不得包含控制字符或内部空白`);
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(`${variable} 不是合法 URL`);
  }
  ensure(parsed.protocol === "https:", `${variable} 必须使用 https 协议`);
  ensure(parsed.username === "" && parsed.password === "", `${variable} 不得内嵌用户名或密码`);
  ensure(parsed.search === "" && parsed.hash === "", `${variable} 不得包含查询串或片段`);
  validatePublicHost(parsed.hostname, variable);
  return parsed.hostname;
}

/** 读取并 trim 环境变量；纯空白视为未设置，避免把空字符串误判为已配置。 */
function envValue(env, name) {
  const value = env[name];
  if (typeof value !== "string") return "";
  return value.trim();
}

/** 校验正式构建期配置：授权标记、P24k2 市场三项（含独立指纹）与 P24u 更新三项（含独立指纹）必须完整合法。 */
function validateFormalConfig(env) {
  ensure(envValue(env, "RUNBA_FORMAL_RELEASE_AUTHORIZATION") !== "", "缺少 RUNBA_FORMAL_RELEASE_AUTHORIZATION；正式发行必须由受保护环境和独立显式授权提供");
  const marketUrl = envValue(env, "RUNBA_MARKET_URL");
  const marketKey = envValue(env, "RUNBA_MARKET_PUBLIC_KEY");
  const marketFingerprint = envValue(env, "RUNBA_MARKET_PUBLIC_KEY_SHA256");
  const marketPresent = [marketUrl, marketKey, marketFingerprint].filter((item) => item !== "").length;
  ensure(marketPresent === 3, "RUNBA_MARKET_URL、RUNBA_MARKET_PUBLIC_KEY 与 RUNBA_MARKET_PUBLIC_KEY_SHA256 必须同时配置或同时留空");
  validatePublicHttpsUrl("RUNBA_MARKET_URL", marketUrl);
  const marketKeyInfo = parseMinisignPublicKey(marketKey, "RUNBA_MARKET_PUBLIC_KEY");
  ensure(/^[0-9a-fA-F]{64}$/u.test(marketFingerprint), "RUNBA_MARKET_PUBLIC_KEY_SHA256 必须是 64 位十六进制 SHA-256 指纹");
  ensure(marketFingerprint.toLowerCase() === marketKeyInfo.fingerprint, "RUNBA_MARKET_PUBLIC_KEY_SHA256 与内置公钥指纹不一致");
  const updateUrl = envValue(env, "RUNBA_UPDATE_URL");
  const updateKey = envValue(env, "RUNBA_UPDATE_PUBLIC_KEY");
  const updateFingerprint = envValue(env, "RUNBA_UPDATE_PUBLIC_KEY_SHA256");
  const updatePresent = [updateUrl, updateKey, updateFingerprint].filter((item) => item !== "").length;
  ensure(updatePresent === 3, "RUNBA_UPDATE_URL、RUNBA_UPDATE_PUBLIC_KEY 与 RUNBA_UPDATE_PUBLIC_KEY_SHA256 必须同时配置或同时留空");
  validatePublicHttpsUrl("RUNBA_UPDATE_URL", updateUrl);
  const updateKeyInfo = parseMinisignPublicKey(updateKey, "RUNBA_UPDATE_PUBLIC_KEY");
  ensure(/^[0-9a-fA-F]{64}$/u.test(updateFingerprint), "RUNBA_UPDATE_PUBLIC_KEY_SHA256 必须是 64 位十六进制 SHA-256 指纹");
  ensure(updateFingerprint.toLowerCase() === updateKeyInfo.fingerprint, "RUNBA_UPDATE_PUBLIC_KEY_SHA256 与内置公钥指纹不一致");
  return {
    mode: "formal",
    market: { keyId: marketKeyInfo.keyId, fingerprint: marketKeyInfo.fingerprint },
    update: { keyId: updateKeyInfo.keyId, fingerprint: updateKeyInfo.fingerprint },
  };
}

/** 测试模式禁止携带任何正式环境变量；正式模式才允许调用完整配置校验。 */
function validatePreflight(env, mode) {
  ensure(mode === "test" || mode === "formal", "preflight --mode 只接受 test 或 formal");
  if (mode === "test") {
    const present = FORMAL_ENV_KEYS.find((name) => envValue(env, name) !== "");
    ensure(present === undefined, `检测到正式发行环境变量 ${present}；默认仅本地/CI测试，必须显式进入受保护的正式发行流程`);
    return { mode: "test", formalConfig: "unconfigured" };
  }
  return validateFormalConfig(env);
}

/** 返回发行接口 v1 每个平台/架构的固定产物文件名集合；正式仅安装版，测试保留便携/AppImage。 */
function expectedFilesFor(platform, arch, version, mode = "test") {
  ensure(mode === "test" || mode === "formal", `expectedFilesFor 模式非法：${mode}`);
  if (platform === "windows") {
    const files = [
      `Runba-${version}-${platform}-${arch}-setup.exe`,
      `Runba-${version}-${platform}-${arch}-manifest.json`,
      "SHA256SUMS.txt",
    ];
    if (mode === "test") files.splice(1, 0, `Runba-${version}-${platform}-${arch}-portable.zip`);
    return files;
  }
  if (platform === "linux") {
    if (mode === "formal") {
      return [
        `Runba-${version}-${platform}-${arch}.deb`,
        `Runba-${version}-${platform}-${arch}.deb.sha256`,
        "SHA256SUMS",
      ];
    }
    return [
      `Runba-${version}-${platform}-${arch}.AppImage`,
      `Runba-${version}-${platform}-${arch}.deb`,
      `Runba-${version}-${platform}-${arch}.AppImage.sha256`,
      `Runba-${version}-${platform}-${arch}.deb.sha256`,
      "SHA256SUMS",
    ];
  }
  if (platform === "macos") {
    return [
      `Runba-${version}-${platform}-${arch}.dmg`,
      `Runba-${version}-${platform}-${arch}.dmg.sha256`,
      `Runba-${version}-${platform}-${arch}.manifest.json`,
    ];
  }
  throw new Error(`不支持的平台：${platform}`);
}

/** 解析标准 SHA-256 校验文件并回读实际文件，拒绝重复条目、穿越路径、符号链接与摘要不符。 */
function verifyChecksumFile(dir, checksumName) {
  const checksumPath = path.join(dir, checksumName);
  requireRegularFile(checksumPath, `校验文件 ${checksumName}`);
  const entries = new Map();
  const lines = readText(checksumPath).split(/\r?\n/u);
  let count = 0;
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index].trim();
    if (line === "") continue;
    const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/u.exec(line);
    ensure(match !== null, `校验文件 ${checksumName} 第 ${index + 1} 行格式非法`);
    const expected = match[1].toLowerCase();
    const name = match[2].trim();
    ensure(
      name !== "" &&
        !name.includes("/") &&
        !name.includes("\\") &&
        !name.includes(":") &&
        name !== "." &&
        name !== ".." &&
        !name.startsWith(".."),
      `校验文件 ${checksumName} 第 ${index + 1} 行必须是输出目录内单个文件名：${name}`,
    );
    ensure(!entries.has(name), `校验文件 ${checksumName} 重复列出 ${name}`);
    requireRegularFile(path.join(dir, name), `校验目标 ${name}`);
    const actual = sha256File(path.join(dir, name));
    ensure(actual === expected, `校验和不匹配：${name} 期望 ${expected}，实际 ${actual}`);
    entries.set(name, { sha256: actual, size: fs.statSync(path.join(dir, name)).size });
    count += 1;
  }
  ensure(count > 0, `校验文件 ${checksumName} 为空`);
  return entries;
}

/** 递归检查目录不含 .runba 文件或 plugins 目录；不跟随符号链接，防止测试/开发插件误入发行包。 */
function assertNoPluginPayload(rootDir, label) {
  const visit = (directory) => {
    for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
      const fullPath = path.join(directory, entry.name);
      const stat = fs.lstatSync(fullPath);
      ensure(!stat.isSymbolicLink(), `${label} 含符号链接：${fullPath}`);
      if (stat.isDirectory()) {
        ensure(entry.name.toLowerCase() !== "plugins", `${label} 不应包含 plugins 目录：${fullPath}`);
        visit(fullPath);
      } else {
        ensure(!entry.name.toLowerCase().endsWith(".runba"), `${label} 不应包含 .runba 插件包：${fullPath}`);
      }
    }
  };
  visit(rootDir);
}

/** 读取 ZIP 中央目录条目（名、未压缩大小）并校验路径安全，用于核对 Windows 便携包。 */
function readZipEntries(file) {
  const buffer = fs.readFileSync(file);
  let eocd = -1;
  const minimum = Math.max(0, buffer.length - 22 - 0xffff);
  for (let offset = buffer.length - 22; offset >= minimum; offset -= 1) {
    if (buffer.readUInt32LE(offset) === 0x06054b50) {
      eocd = offset;
      break;
    }
  }
  ensure(eocd >= 0, `便携 ZIP 缺少 EOCD：${file}`);
  const totalEntries = buffer.readUInt16LE(eocd + 10);
  const centralSize = buffer.readUInt32LE(eocd + 12);
  const centralOffset = buffer.readUInt32LE(eocd + 16);
  ensure(centralOffset + centralSize <= buffer.length, "便携 ZIP 中央目录越界");
  const entries = [];
  let cursor = centralOffset;
  for (let index = 0; index < totalEntries; index += 1) {
    ensure(cursor + 46 <= buffer.length && buffer.readUInt32LE(cursor) === 0x02014b50, "便携 ZIP 中央目录损坏");
    const uncompressedSize = buffer.readUInt32LE(cursor + 24);
    const nameLength = buffer.readUInt16LE(cursor + 28);
    const extraLength = buffer.readUInt16LE(cursor + 30);
    const commentLength = buffer.readUInt16LE(cursor + 32);
    ensure(cursor + 46 + nameLength <= buffer.length, "便携 ZIP 条目名越界");
    const name = buffer.subarray(cursor + 46, cursor + 46 + nameLength).toString("utf8");
    ensure(
      name !== "" && !name.startsWith("/") && !name.includes("\\") && !name.includes(":") && !name.includes("\0"),
      `便携 ZIP 条目路径非法：${name}`,
    );
    ensure(!name.split("/").some((segment) => segment === "." || segment === ".."), `便携 ZIP 条目含非法路径段：${name}`);
    ensure(name.toLowerCase() !== "plugins" && !name.toLowerCase().startsWith("plugins/") && !name.toLowerCase().endsWith(".runba"), `便携 ZIP 不应包含插件载荷：${name}`);
    entries.push({ name, uncompressedSize });
    cursor += 46 + nameLength + extraLength + commentLength;
  }
  return entries;
}

/** 规范化证书指纹为无分隔大写十六进制，避免空格/冒号格式差异造成误判。 */
function normalizeThumbprint(raw) {
  return String(raw ?? "").replace(/[^0-9A-Fa-f]/gu, "").toUpperCase();
}

/** 验证 P24u 更新清单目录：签名/公钥/URL/版本与目标集合均由真实 crypto 验证，不接受测试密钥。 */
function verifySignedUpdateManifest({ manifestDir, env, expectedVersion, requiredTargets = [] }) {
  ensure(typeof manifestDir === "string" && manifestDir !== "", "缺少更新清单目录");
  const resolvedDir = path.resolve(manifestDir);
  let dirStat;
  try {
    dirStat = fs.lstatSync(resolvedDir);
  } catch {
    throw new Error(`更新清单目录不存在：${resolvedDir}`);
  }
  ensure(!dirStat.isSymbolicLink() && dirStat.isDirectory(), `更新清单目录不是普通目录：${resolvedDir}`);
  const manifestPath = path.join(resolvedDir, UPDATE_MANIFEST_FILE_NAME);
  const signaturePath = path.join(resolvedDir, UPDATE_SIGNATURE_FILE_NAME);
  requireRegularFile(manifestPath, "更新清单");
  requireRegularFile(signaturePath, "更新清单签名");
  const publicKeyText = envValue(env, "RUNBA_UPDATE_PUBLIC_KEY");
  ensure(publicKeyText !== "", "校验更新清单需要 RUNBA_UPDATE_PUBLIC_KEY");
  const updateFingerprint = envValue(env, "RUNBA_UPDATE_PUBLIC_KEY_SHA256");
  ensure(updateFingerprint !== "", "校验更新清单需要 RUNBA_UPDATE_PUBLIC_KEY_SHA256");
  const normalizedFingerprint = normalizeFingerprintHex(updateFingerprint, "RUNBA_UPDATE_PUBLIC_KEY_SHA256");
  const rawUpdateUrl = envValue(env, "RUNBA_UPDATE_URL");
  ensure(rawUpdateUrl !== "", "校验更新清单需要 RUNBA_UPDATE_URL");
  validatePublicHttpsUrl("RUNBA_UPDATE_URL", rawUpdateUrl);
  const baseUrl = normalizeUpdateBaseUrl(rawUpdateUrl);
  const manifestBytes = fs.readFileSync(manifestPath);
  const signatureText = readText(signaturePath);
  const verified = verifyManifestMaterial(manifestBytes, signatureText, publicKeyText, {
    allowTestKey: false,
    expectedFingerprintSha256: normalizedFingerprint,
  });
  ensure(verified.version === expectedVersion, `更新清单版本不一致：期望 ${expectedVersion}，实际 ${verified.version}`);
  for (const [targetId, artifact] of Object.entries(verified.manifest.artifacts)) {
    const expectedUrl = artifactUrlFor(baseUrl, artifact.fileName);
    ensure(artifact.url === expectedUrl, `更新清单制品 ${targetId} URL 与受保护基础地址不一致`);
  }
  for (const targetId of requiredTargets) {
    ensure(Object.hasOwn(verified.manifest.artifacts, targetId), `更新清单缺少目标 ${targetId}`);
  }
  return {
    manifest: verified.manifest,
    manifestSha256: verified.manifestSha256,
    signatureBytes: verified.signatureBytes,
    keyIdHex: verified.keyIdHex,
    fingerprintSha256: verified.fingerprintSha256,
    trustedComment: verified.trustedComment,
    sequence: verified.sequence,
    version: verified.version,
    manifestFileName: UPDATE_MANIFEST_FILE_NAME,
    signatureFileName: UPDATE_SIGNATURE_FILE_NAME,
    baseUrl,
  };
}

/** 核对签名更新清单中的某个目标制品与目录内实际文件名称/大小/SHA-256 一致。 */
function assertUpdateManifestCoversArtifact(updateInfo, targetId, dir, allowedNames) {
  const artifact = updateInfo.manifest.artifacts[targetId];
  ensure(artifact !== undefined, `更新清单缺少目标 ${targetId}`);
  ensure(allowedNames.includes(artifact.fileName), `更新清单 ${targetId} 文件名不在允许集合：${artifact.fileName}`);
  const filePath = path.join(dir, artifact.fileName);
  const stat = requireRegularFile(filePath, `更新清单制品 ${targetId}`);
  ensure(stat.size === artifact.size, `更新清单 ${targetId} 大小与实际文件不一致`);
  const actualSha = sha256File(filePath);
  ensure(actualSha === artifact.sha256, `更新清单 ${targetId} SHA-256 与实际文件不一致`);
  return {
    target: targetId,
    fileName: artifact.fileName,
    size: artifact.size,
    sha256: artifact.sha256,
    url: artifact.url,
  };
}

/** 校验 Windows 正式独立证据 JSON，要求哈希/签名者/时间戳与安装版清单一致；正式包不含便携 ZIP。 */
function verifyWindowsEvidence({ evidencePath, dir, version, arch, setupName, manifestName, manifest, setupSha, manifestSha, env }) {
  requireRegularFile(evidencePath, "Windows Authenticode 证据");
  const evidence = readJson(evidencePath);
  ensure(evidence !== null && typeof evidence === "object" && !Array.isArray(evidence), "Windows 证据根必须是对象");
  ensure(evidence.schemaVersion === 1, "Windows 证据 schemaVersion 必须为 1");
  ensure(evidence.tool === "packaging/release/windows-evidence.ps1", "Windows 证据工具标识不符");
  ensure(evidence.version === version && evidence.arch === arch, "Windows 证据版本/架构不符");
  ensure(evidence.manifest?.name === manifestName && evidence.manifest?.sha256 === manifestSha, "Windows 证据清单哈希或文件名不匹配");
  ensure(evidence.installerOnly === true, "Windows 正式证据必须声明 installerOnly=true（正式包仅安装版）");
  ensure(evidence.portableZip === undefined, "Windows 正式证据不得包含便携 ZIP");
  const expectedSubject = envValue(env, "RUNBA_WINDOWS_SIGN_SUBJECT");
  const expectedThumb = normalizeThumbprint(envValue(env, "RUNBA_WINDOWS_SIGN_THUMBPRINT"));
  ensure(expectedSubject !== "" && expectedThumb !== "", "Windows 正式证据校验需要 RUNBA_WINDOWS_SIGN_SUBJECT 与 RUNBA_WINDOWS_SIGN_THUMBPRINT");
  const checkSignatureRecord = (record, label) => {
    ensure(record?.status === "Valid", `${label} Authenticode 证据状态不是 Valid`);
    ensure(record?.signerSubject === expectedSubject, `${label} 证据签名者主题与受保护配置不一致`);
    ensure(normalizeThumbprint(record?.signerThumbprint) === expectedThumb, `${label} 证据签名者指纹与受保护配置不一致`);
    ensure(record?.timestampPresent === true, `${label} 证据缺少可信时间戳`);
    ensure(typeof record?.timestampSubject === "string" && record.timestampSubject.length > 0, `${label} 证据缺少时间戳主题`);
    ensure(/^[0-9A-F]{40,64}$/u.test(normalizeThumbprint(record?.timestampThumbprint)), `${label} 证据缺少时间戳指纹`);
  };
  ensure(evidence.setup?.name === setupName && evidence.setup?.sha256 === setupSha, "Windows 证据 setup 文件名/哈希不一致");
  ensure(Number(evidence.setup?.size) === fs.statSync(path.join(dir, setupName)).size, "Windows 证据 setup 大小不一致");
  checkSignatureRecord(evidence.setup, "setup");
  const expectedBinaryNames = ["runba.exe", "runba-script-worker.exe", "runba-plugin-host.exe"];
  const binaries = Array.isArray(evidence.binaries) ? evidence.binaries : [];
  ensure(binaries.length === 3 && expectedBinaryNames.every((name) => binaries.some((item) => item.name === name)), "Windows 证据二进制集合必须恰好三件");
  for (const name of expectedBinaryNames) {
    const item = binaries.find((entry) => entry.name === name);
    const manifestBinary = manifest.binaries.find((entry) => entry.name === name);
    ensure(manifestBinary !== undefined, `Windows 清单缺少 ${name}`);
    ensure(item.size === Number(manifestBinary.size) && item.sha256 === manifestBinary.sha256, `Windows 证据 ${name} 大小/哈希与清单不一致`);
    checkSignatureRecord(item, name);
  }
  ensure(manifest.signing?.verifiedBy === "packaging/windows/signing-gate.ps1", "Windows 清单未标记 signing-gate 封存");
  ensure(manifest.signing?.testFixture !== true, "Windows 正式模式拒绝签名测试夹具封存的清单");
  ensure(manifest.signing?.signerSubject === expectedSubject, "Windows 清单签名者主题与证据配置不一致");
  ensure(normalizeThumbprint(manifest.signing?.signerThumbprint) === expectedThumb, "Windows 清单签名者指纹与证据配置不一致");
  ensure(manifest.signing?.timestampPresent === true, "Windows 清单缺少时间戳标记");
  return {
    evidenceFile: path.basename(evidencePath),
    evidenceSha256: sha256File(evidencePath),
    manifestSha256: manifestSha,
    setupSha256: setupSha,
    signerSubject: expectedSubject,
    signerThumbprint: expectedThumb,
    timestampSubject: evidence.setup.timestampSubject,
    timestampThumbprint: normalizeThumbprint(evidence.setup.timestampThumbprint),
    installerOnly: true,
    mode: "authenticode-external-evidence",
    performed: true,
    verified: true,
  };
}

/** 校验 Windows 发行包：测试模式保留便携 ZIP；正式模式仅接受安装版 setup、清单与 SHA256SUMS。 */
function verifyWindowsArtifacts(dir, version, arch, mode, env, evidencePath) {
  const setupName = `Runba-${version}-windows-${arch}-setup.exe`;
  const portableName = `Runba-${version}-windows-${arch}-portable.zip`;
  const manifestName = `Runba-${version}-windows-${arch}-manifest.json`;
  const sumsName = "SHA256SUMS.txt";
  const expected = expectedFilesFor("windows", arch, version, mode);
  for (const name of expected) {
    requireRegularFile(path.join(dir, name), `Windows 产物 ${name}`);
  }
  const setupPath = path.join(dir, setupName);
  const manifestPath = path.join(dir, manifestName);
  const portablePath = path.join(dir, portableName);
  const sums = verifyChecksumFile(dir, sumsName);
  const setupSha = sums.get(setupName)?.sha256;
  ensure(setupSha !== undefined, "Windows SHA256SUMS.txt 未列出安装包 setup.exe");
  let portableSha = "";
  if (mode === "test") {
    ensure(sums.size === 2 && sums.has(portableName), "Windows 测试 SHA256SUMS.txt 必须恰好列出安装包与便携包");
    portableSha = sums.get(portableName).sha256;
  } else {
    ensure(sums.size === 1 && sums.has(setupName), "Windows 正式 SHA256SUMS.txt 必须只列出安装包 setup.exe（正式包不含便携 ZIP）");
  }
  const manifestSha = sha256File(manifestPath);
  const manifest = readJson(manifestPath);
  ensure(manifest !== null && typeof manifest === "object" && !Array.isArray(manifest), "Windows 清单根必须是对象");
  ensure(manifest.product === "Runba", "Windows 清单 product 必须为 Runba");
  ensure(manifest.version === version, `Windows 清单版本不一致：${manifest.version}`);
  ensure(manifest.arch === arch, `Windows 清单架构不一致：${manifest.arch}`);
  ensure(manifest.artifacts?.setup?.name === setupName, "Windows 清单 setup 文件名不一致");
  ensure(manifest.artifacts?.setup?.sha256?.toLowerCase?.() === setupSha, "Windows 清单 setup 摘要与回读不一致");
  ensure(Number(manifest.artifacts?.setup?.size) === fs.statSync(setupPath).size, "Windows 清单 setup 大小与文件不一致");
  if (mode === "test") {
    ensure(manifest.artifacts?.portableZip?.name === portableName, "Windows 清单便携包文件名不一致");
    ensure(manifest.artifacts?.portableZip?.sha256?.toLowerCase?.() === portableSha, "Windows 清单便携包摘要与回读不一致");
    ensure(Number(manifest.artifacts?.portableZip?.size) === fs.statSync(portablePath).size, "Windows 清单便携包大小与文件不一致");
  } else {
    ensure(manifest.artifacts?.portableZip === undefined, "Windows 正式清单不得包含 portableZip");
    ensure(!fs.existsSync(portablePath), "Windows 正式产物目录不得包含便携 ZIP");
  }
  const binaries = Array.isArray(manifest.binaries) ? manifest.binaries : [];
  const expectedBinaryNames = ["runba.exe", "runba-script-worker.exe", "runba-plugin-host.exe"];
  ensure(
    binaries.length === 3 && expectedBinaryNames.every((name) => binaries.some((item) => item.name === name)),
    "Windows 清单 binaries 必须恰好列出三件可执行文件",
  );
  if (mode === "test") {
    const requiredZipEntries = [
      "runba.exe",
      "runba-script-worker.exe",
      "runba-plugin-host.exe",
      "Runba.portable",
      "README.txt",
      "SHA256SUMS.txt",
    ];
    const zipEntries = readZipEntries(portablePath);
    const zipNames = zipEntries.map((entry) => entry.name).sort();
    ensure(
      JSON.stringify(zipNames) === JSON.stringify([...requiredZipEntries].sort()),
      `Windows 便携 ZIP 必须恰好包含六条目（含空 Runba.portable、无 Runba.cmd），实际：${zipNames.join(", ")}`,
    );
    const marker = zipEntries.find((entry) => entry.name === "Runba.portable");
    ensure(marker !== undefined && marker.uncompressedSize === 0, "Windows 便携 ZIP 的 Runba.portable 必须是 0 字节普通条目");
    ensure(!zipNames.includes("Runba.cmd"), "Windows 便携 ZIP 不得包含旧 Runba.cmd");
    const manifestEntries = manifest.artifacts?.portableZip?.entries;
    ensure(Array.isArray(manifestEntries) && manifestEntries.length > 0, "Windows 清单缺少便携包条目列表");
    ensure(
      JSON.stringify([...manifestEntries].sort()) === JSON.stringify(zipNames),
      "Windows 便携 ZIP 实际条目与清单不一致",
    );
    ensure(manifest.signing?.performed === false, "Windows 测试模式清单不得声称已签名");
    ensure(manifest.signing?.verified === false, "Windows 测试模式清单不得声称签名已验证");
    ensure(manifest.signing?.setupAuthenticodeStatus === "NotSigned", "Windows 测试模式安装包必须如实标记 NotSigned");
    ensure(manifest.artifacts?.setup?.authenticodeStatus === "NotSigned", "Windows 测试模式清单 setup 签名状态必须为 NotSigned");
    for (const binary of binaries) {
      ensure(binary.authenticodeStatus === "NotSigned", `Windows 测试模式载荷 ${binary.name} 必须如实标记 NotSigned`);
    }
    return {
      signing: {
        performed: false,
        verified: false,
        mode: "unsigned-local-test",
        portableMarkerEmpty: true,
        runbaCmdAbsent: true,
      },
    };
  }
  ensure(manifest.signing?.performed === true && manifest.signing?.verified === true, "Windows 正式模式清单必须由 signing-gate 封存 performed=true/verified=true");
  ensure(manifest.signing?.setupAuthenticodeStatus === "Valid", "Windows 正式模式安装包 Authenticode 状态必须为 Valid");
  ensure(manifest.artifacts?.setup?.authenticodeStatus === "Valid", "Windows 正式模式清单 setup 签名状态必须为 Valid");
  for (const binary of binaries) {
    ensure(binary.authenticodeStatus === "Valid", `Windows 正式模式载荷 ${binary.name} 必须为 Valid`);
  }
  ensure(typeof evidencePath === "string" && evidencePath !== "", "Windows 正式模式需要 --windows-evidence 指向受控执行器生成的真实 Authenticode 证据；仅 manifest 布尔标记不可信");
  return {
    signing: verifyWindowsEvidence({
      evidencePath,
      dir,
      version,
      arch,
      setupName,
      manifestName,
      manifest,
      setupSha,
      manifestSha,
      env,
    }),
  };
}

/** 校验 Linux 发行包：测试模式保留 AppImage+DEB；正式模式仅接受 DEB 与校验文件，并由 P24u 更新清单覆盖。 */
function verifyLinuxArtifacts(dir, version, arch, mode, env, updateManifestDir) {
  const appImageName = `Runba-${version}-linux-${arch}.AppImage`;
  const debName = `Runba-${version}-linux-${arch}.deb`;
  const appShaName = `${appImageName}.sha256`;
  const debShaName = `${debName}.sha256`;
  const sumsName = "SHA256SUMS";
  for (const name of expectedFilesFor("linux", arch, version, mode)) {
    requireRegularFile(path.join(dir, name), `Linux 产物 ${name}`);
  }
  const sums = verifyChecksumFile(dir, sumsName);
  const debSums = verifyChecksumFile(dir, debShaName);
  ensure(debSums.size === 1 && debSums.has(debName), "DEB .sha256 必须只校验 DEB");
  ensure(sums.has(debName), "Linux SHA256SUMS 必须列出 DEB");
  ensure(sums.get(debName).sha256 === debSums.get(debName).sha256, "DEB 两处校验摘要不一致");
  if (mode === "test") {
    const appSums = verifyChecksumFile(dir, appShaName);
    ensure(sums.size === 2 && sums.has(appImageName), "Linux 测试 SHA256SUMS 必须恰好列出 AppImage 与 DEB");
    ensure(appSums.size === 1 && appSums.has(appImageName), "AppImage .sha256 必须只校验 AppImage");
    ensure(sums.get(appImageName).sha256 === appSums.get(appImageName).sha256, "AppImage 两处校验摘要不一致");
    return { signing: { performed: false, verified: false, mode: "unsigned-local-test" } };
  }
  ensure(sums.size === 1 && sums.has(debName), "Linux 正式 SHA256SUMS 必须只列出 DEB（正式包不发布 AppImage）");
  ensure(!fs.existsSync(path.join(dir, appImageName)), "Linux 正式产物目录不得包含 AppImage");
  ensure(!fs.existsSync(path.join(dir, appShaName)), "Linux 正式产物目录不得包含 AppImage 校验文件");
  ensure(typeof updateManifestDir === "string" && updateManifestDir !== "", "Linux 正式分发需要 --update-manifest-dir 指向受控外部签名生成的 P24u 更新清单目录；不再以未签名包或布尔标记冒充正式分发");
  const updateInfo = verifySignedUpdateManifest({
    manifestDir: updateManifestDir,
    env,
    expectedVersion: version,
    requiredTargets: [`linux-${arch}`],
  });
  const artifact = assertUpdateManifestCoversArtifact(
    updateInfo,
    `linux-${arch}`,
    dir,
    [debName],
  );
  return {
    signing: {
      performed: true,
      verified: true,
      mode: "external-signed-update-manifest",
      keyIdHex: updateInfo.keyIdHex,
      fingerprintSha256: updateInfo.fingerprintSha256,
      manifestSha256: updateInfo.manifestSha256,
      signatureBytes: updateInfo.signatureBytes,
      sequence: updateInfo.sequence,
      trustedComment: updateInfo.trustedComment,
      artifact,
    },
  };
}

/** 校验 macOS 正式独立证据 JSON，要求挂载 DMG 实测的签名/公证/Gatekeeper/图标与哈希一致。 */
function verifyMacosEvidence({ evidencePath, dir, version, arch, dmgName, manifestName, dmgSha, manifestSha }) {
  requireRegularFile(evidencePath, "macOS 正式签名/公证证据");
  const evidence = readJson(evidencePath);
  ensure(evidence !== null && typeof evidence === "object" && !Array.isArray(evidence), "macOS 证据根必须是对象");
  ensure(evidence.schemaVersion === 1, "macOS 证据 schemaVersion 必须为 1");
  ensure(evidence.tool === "packaging/release/macos-evidence.mjs", "macOS 证据工具标识不符");
  ensure(evidence.version === version && evidence.arch === arch, "macOS 证据版本/架构不符");
  ensure(evidence.manifest?.name === manifestName && evidence.manifest?.sha256 === manifestSha, "macOS 证据清单哈希/文件名不一致");
  ensure(evidence.dmg?.name === dmgName && evidence.dmg?.sha256 === dmgSha, "macOS 证据 DMG 文件名/哈希不一致");
  ensure(Number(evidence.dmg?.size) === fs.statSync(path.join(dir, dmgName)).size, "macOS 证据 DMG 大小不一致");
  ensure(evidence.dmg?.staplerValidated === true && evidence.dmg?.spctlAccepted === true, "macOS 证据未确认 DMG 公证票据与 Gatekeeper 通过");
  const checkSign = (sign, label) => {
    ensure(typeof sign?.authority === "string" && sign.authority.includes("Developer ID Application"), `${label} 证据缺少 Developer ID Application 权威`);
    ensure(typeof sign?.teamIdentifier === "string" && /^[A-Z0-9]+$/u.test(sign.teamIdentifier), `${label} 证据缺少 TeamIdentifier`);
    ensure(typeof sign?.cdHash === "string" && /^[0-9a-f]{40,64}$/u.test(sign.cdHash), `${label} 证据缺少 CDHash`);
  };
  checkSign(evidence.dmg?.codeSign, "DMG");
  ensure(evidence.app?.codesignValid === true && evidence.app?.hardenedRuntime === true, "macOS 证据未确认 app Developer ID 签名/hardened runtime");
  ensure(evidence.app?.staplerValidated === true && evidence.app?.spctlAccepted === true, "macOS 证据未确认 app 公证票据与 Gatekeeper 通过");
  checkSign(evidence.app, "Runba.app");
  ensure(evidence.app?.infoPlistVersion === version, "macOS 证据 Info.plist 版本不一致");
  ensure(evidence.app?.icon?.path === "Contents/Resources/AppIcon.icns", "macOS 证据图标路径不符");
  ensure(evidence.app?.icon?.magic === "icns" && Number(evidence.app?.icon?.bytes) > 0, "macOS 证据未确认有效 AppIcon.icns");
  const expectedBinaries = ["Contents/MacOS/runba", "Contents/MacOS/runba-plugin-host", "Contents/MacOS/runba-script-worker"];
  const binaries = Array.isArray(evidence.binaries) ? evidence.binaries : [];
  ensure(
    binaries.length === 3 &&
      expectedBinaries.every((item) => binaries.some((entry) => entry.path === item && entry.codesignValid === true)),
    "macOS 证据必须确认 Contents/MacOS 三件签名有效",
  );
  return {
    evidenceFile: path.basename(evidencePath),
    evidenceSha256: sha256File(evidencePath),
    manifestSha256: manifestSha,
    dmgSha256: dmgSha,
    authority: evidence.app.authority,
    teamIdentifier: evidence.app.teamIdentifier,
    cdHash: evidence.app.cdHash,
    icon: { path: evidence.app.icon.path, magic: evidence.app.icon.magic, bytes: Number(evidence.app.icon.bytes) },
    staplerValidated: true,
    spctlAccepted: true,
    mode: "developer-id-notarized-stapled",
    performed: true,
    verified: true,
  };
}

/** 校验 macOS 发行包：回读 DMG 校验和与 manifest，正式模式要求独立证据而非仅布尔字段。 */
function verifyMacosArtifacts(dir, version, arch, mode, evidencePath) {
  const [dmgName, shaName, manifestName] = expectedFilesFor("macos", arch, version, mode);
  const dmgPath = path.join(dir, dmgName);
  const manifestPath = path.join(dir, manifestName);
  requireRegularFile(dmgPath, "macOS DMG");
  requireRegularFile(manifestPath, "macOS 清单");
  requireRegularFile(path.join(dir, shaName), "macOS 校验文件");
  const sums = verifyChecksumFile(dir, shaName);
  ensure(sums.size === 1 && sums.has(dmgName), "macOS .dmg.sha256 必须只校验 DMG");
  const dmgSha = sums.get(dmgName).sha256;
  const manifestSha = sha256File(manifestPath);
  const manifest = readJson(manifestPath);
  ensure(manifest !== null && typeof manifest === "object" && !Array.isArray(manifest), "macOS 清单根必须是对象");
  ensure(manifest.format === "runba-macos-package-v1", "macOS 清单 format 必须为 runba-macos-package-v1");
  ensure(manifest.version === version, `macOS 清单版本不一致：${manifest.version}`);
  ensure(manifest.arch === arch, `macOS 清单架构不一致：${manifest.arch}`);
  ensure(manifest.dmg?.file === dmgName, "macOS 清单 DMG 文件名不一致");
  ensure(String(manifest.dmg?.sha256 ?? "").toLowerCase() === dmgSha, "macOS 清单 DMG 摘要与回读不一致");
  ensure(Number(manifest.dmg?.bytes) === fs.statSync(dmgPath).size, "macOS 清单 DMG 大小与文件不一致");
  if (mode === "formal") {
    for (const entry of fs.readdirSync(dir)) {
      ensure(!entry.toLowerCase().endsWith(".app.zip"), `macOS 正式产物目录不得包含单独 app 压缩包：${entry}`);
    }
  }
  const binaries = Array.isArray(manifest.binaries) ? manifest.binaries : [];
  const expectedPaths = ["Contents/MacOS/runba", "Contents/MacOS/runba-script-worker", "Contents/MacOS/runba-plugin-host"];
  ensure(
    binaries.length === 3 && expectedPaths.every((item) => binaries.some((entry) => entry.path === item)),
    "macOS 清单 binaries 必须恰好列出 Contents/MacOS 三件",
  );
  if (mode === "test") {
    ensure(manifest.mode === "local-test", "macOS 测试模式清单 mode 必须为 local-test");
    ensure(manifest.formalRelease === false, "macOS 测试模式清单 formalRelease 必须为 false");
    ensure(manifest.signing === "adhoc", "macOS 测试模式清单 signing 必须为 adhoc");
    ensure(manifest.notarization === "not-run", "macOS 测试模式清单 notarization 必须为 not-run");
    return { signing: { performed: false, verified: false, mode: "adhoc-local-test" } };
  }
  ensure(manifest.mode === "formal-release", "macOS 正式模式清单 mode 必须为 formal-release");
  ensure(manifest.formalRelease === true, "macOS 正式模式清单 formalRelease 必须为 true");
  ensure(manifest.signing === "developer-id", "macOS 正式模式清单 signing 必须为 developer-id");
  ensure(manifest.notarization === "accepted-stapled", "macOS 正式模式清单 notarization 必须为 accepted-stapled");
  ensure(typeof evidencePath === "string" && evidencePath !== "", "macOS 正式模式需要 --macos-evidence 指向独立挂载复核生成的签名/公证证据；仅 manifest 布尔标记不可信");
  return {
    signing: verifyMacosEvidence({
      evidencePath,
      dir,
      version,
      arch,
      dmgName,
      manifestName,
      dmgSha,
      manifestSha,
    }),
  };
}

/** 汇总目录内固定产物的大小与 SHA-256，写入验证报告供独立复核，不包含环境变量或凭据。 */
function describeArtifactFiles(dir, platform, arch, version, mode) {
  return expectedFilesFor(platform, arch, version, mode).map((name) => {
    const file = path.join(dir, name);
    const stat = requireRegularFile(file, `产物 ${name}`);
    return { name, bytes: stat.size, sha256: sha256File(file) };
  });
}

/** 校验单个平台产物目录并生成报告；正式模式必需对应独立签名/公证/更新清单证据。 */
function verifyArtifacts({ dir, platform, arch, version, mode, env, windowsEvidence, macosEvidence, updateManifestDir }) {
  ensure(PLATFORMS.includes(platform), `不支持的平台：${platform}`);
  ensure(ARCHES.includes(arch), `不支持的架构：${arch}`);
  ensure(mode === "test" || mode === "formal", `artifacts --mode 只接受 test 或 formal，当前：${mode}`);
  validateVersion(version);
  if (mode === "formal") validateFormalConfig(env);
  const resolvedDir = path.resolve(dir);
  const rootStat = fs.lstatSync(resolvedDir);
  ensure(!rootStat.isSymbolicLink() && rootStat.isDirectory(), `产物目录不是普通目录：${resolvedDir}`);
  const expected = expectedFilesFor(platform, arch, version, mode);
  for (const name of expected) {
    requireRegularFile(path.join(resolvedDir, name), `预期产物 ${name}`);
  }
  assertNoPluginPayload(resolvedDir, `${platform}-${arch} 产物目录`);
  let result;
  if (platform === "windows") {
    result = verifyWindowsArtifacts(resolvedDir, version, arch, mode, env, windowsEvidence);
  } else if (platform === "linux") {
    result = verifyLinuxArtifacts(resolvedDir, version, arch, mode, env, updateManifestDir);
  } else {
    result = verifyMacosArtifacts(resolvedDir, version, arch, mode, macosEvidence);
  }
  return {
    schemaVersion: 1,
    tool: "packaging/release/release-check.mjs",
    platform,
    arch,
    version,
    mode,
    checksumReadback: "pass",
    signing: result.signing,
    files: describeArtifactFiles(resolvedDir, platform, arch, version, mode),
    verifiedAtUtc: new Date().toISOString(),
  };
}

/** 整理六个发行目标当前目录内的主安装包路径，供更新清单签名交接使用。 */
function updateArtifactPlan(distRoot, version) {
  const root = path.resolve(distRoot);
  const rootStat = fs.lstatSync(root);
  ensure(!rootStat.isSymbolicLink() && rootStat.isDirectory(), `dist 目录不是普通目录：${root}`);
  const plan = [];
  const targetFile = (platform, arch) => {
    if (platform === "windows") return `Runba-${version}-windows-${arch}-setup.exe`;
    if (platform === "macos") return `Runba-${version}-macos-${arch}.dmg`;
    return `Runba-${version}-linux-${arch}.deb`;
  };
  for (const platform of PLATFORMS) {
    for (const arch of ARCHES) {
      const targetId = `${platform}-${arch}`;
      const fileName = targetFile(platform, arch);
      const filePath = path.join(root, targetId, fileName);
      requireRegularFile(filePath, `更新清单制品 ${targetId}`);
      plan.push({ targetId, fileName, filePath });
    }
  }
  return plan;
}

/** 校验更新清单数字序列为规范正安全整数，避免浮点/前导零/超界写入签名注释。 */
function validateSequenceText(raw, label = "sequence") {
  ensure(typeof raw === "string" && /^[1-9][0-9]*$/u.test(raw), `${label} 必须是规范正整数`);
  const value = Number(raw);
  ensure(Number.isSafeInteger(value) && value >= 1, `${label} 超出安全整数范围`);
  return value;
}

/** 受控更新清单签名交接：只把路径交给 P24u generate，不读取/打印私钥，然后立即用公钥复验。 */
function signUpdateManifest({ dist, out, version, sequence, env, report }) {
  validateVersion(version);
  validateSequenceText(String(sequence));
  validateFormalConfig(env);
  const keyPath = envValue(env, "RUNBA_UPDATE_PRIVATE_KEY_PATH");
  ensure(keyPath !== "", "受控更新清单签名需要 RUNBA_UPDATE_PRIVATE_KEY_PATH 指向受控执行器预置的私钥文件；仓库和 workflow 不包含私钥内容");
  const resolvedKey = path.resolve(keyPath);
  let keyStat;
  try {
    keyStat = fs.lstatSync(resolvedKey);
  } catch {
    throw new Error("RUNBA_UPDATE_PRIVATE_KEY_PATH 指向的私钥文件不存在（只检查路径存在，不读取内容）");
  }
  ensure(!keyStat.isSymbolicLink() && keyStat.isFile(), "RUNBA_UPDATE_PRIVATE_KEY_PATH 必须是普通非符号链接文件");
  const updateUrl = envValue(env, "RUNBA_UPDATE_URL");
  const outDir = path.resolve(out);
  const plan = updateArtifactPlan(dist, version);
  const args = [
    UPDATE_GENERATE_SCRIPT,
    "--out",
    outDir,
    "--version",
    version,
    "--sequence",
    String(sequence),
    "--base-url",
    updateUrl,
    "--private-key",
    resolvedKey,
  ];
  for (const item of plan) {
    args.push("--artifact", `${item.targetId}=${item.filePath}`);
  }
  const result = spawnSync(process.execPath, args, {
    encoding: "utf8",
    timeout: 180000,
    maxBuffer: 16 * 1024 * 1024,
    env,
  });
  if (result.error) {
    throw new Error(`无法启动 P24u 更新清单生成器：${result.error.message}`);
  }
  if (result.status !== 0) {
    const detail = `${result.stdout ?? ""}\n${result.stderr ?? ""}`.trim().split(/\r?\n/u).slice(-8).join("\n");
    throw new Error(`P24u 更新清单生成失败（退出码 ${result.status}）：${detail.split(resolvedKey).join("<RUNBA_UPDATE_PRIVATE_KEY_PATH>")}`);
  }
  const updateInfo = verifySignedUpdateManifest({
    manifestDir: outDir,
    env,
    expectedVersion: version,
    requiredTargets: plan.map((item) => item.targetId),
  });
  const artifacts = plan.map((item) => {
    const covered = assertUpdateManifestCoversArtifact(updateInfo, item.targetId, path.dirname(item.filePath), [item.fileName]);
    return covered;
  });
  const summary = {
    schemaVersion: 1,
    tool: "packaging/release/release-check.mjs",
    mode: "formal",
    version,
    sequence: updateInfo.sequence,
    keyIdHex: updateInfo.keyIdHex,
    fingerprintSha256: updateInfo.fingerprintSha256,
    manifestSha256: updateInfo.manifestSha256,
    signatureBytes: updateInfo.signatureBytes,
    trustedComment: updateInfo.trustedComment,
    manifestFile: UPDATE_MANIFEST_FILE_NAME,
    signatureFile: UPDATE_SIGNATURE_FILE_NAME,
    artifacts,
    verifiedAtUtc: new Date().toISOString(),
  };
  if (report !== undefined && report !== "") writeReport(report, summary);
  return summary;
}

/** 独立验证签名更新清单（可选核对一个平坦制品目录），用于发布前离线复核。 */
function verifyUpdateManifestOnly({ manifestDir, artifactsDir, version, minSequence, env }) {
  validateFormalConfig(env);
  const updateInfo = verifySignedUpdateManifest({
    manifestDir,
    env,
    expectedVersion: version,
  });
  if (minSequence !== undefined) {
    const minimum = validateSequenceText(String(minSequence), "min-sequence");
    ensure(updateInfo.sequence >= minimum, `更新清单序号 ${updateInfo.sequence} 低于最小允许序号 ${minimum}`);
  }
  const checkedArtifacts = [];
  if (artifactsDir !== undefined && artifactsDir !== "") {
    const resolved = path.resolve(artifactsDir);
    for (const [targetId, artifact] of Object.entries(updateInfo.manifest.artifacts).sort()) {
      const filePath = path.join(resolved, artifact.fileName);
      const stat = requireRegularFile(filePath, `更新清单制品 ${targetId}`);
      ensure(stat.size === artifact.size, `更新清单制品 ${targetId} 大小不一致`);
      const actualSha = sha256File(filePath);
      ensure(actualSha === artifact.sha256, `更新清单制品 ${targetId} SHA-256 不一致`);
      checkedArtifacts.push({
        target: targetId,
        fileName: artifact.fileName,
        size: artifact.size,
        sha256: artifact.sha256,
        url: artifact.url,
      });
    }
  }
  return {
    schemaVersion: 1,
    tool: "packaging/release/release-check.mjs",
    verified: true,
    version: updateInfo.version,
    sequence: updateInfo.sequence,
    keyIdHex: updateInfo.keyIdHex,
    fingerprintSha256: updateInfo.fingerprintSha256,
    manifestSha256: updateInfo.manifestSha256,
    signatureBytes: updateInfo.signatureBytes,
    trustedComment: updateInfo.trustedComment,
    artifacts: checkedArtifacts.length > 0
      ? checkedArtifacts
      : Object.entries(updateInfo.manifest.artifacts)
          .sort()
          .map(([target, artifact]) => ({
            target,
            fileName: artifact.fileName,
            size: artifact.size,
            sha256: artifact.sha256,
            url: artifact.url,
          })),
  };
}

/** 校验手动草稿交接的标签严格等于 v<version>，避免版本与标签漂移。 */
function validateDraftTag(tag, version) {
  validateVersion(version);
  ensure(tag === `v${version}`, `release tag 必须严格等于 v${version}，当前：${String(tag)}`);
  return tag;
}

/** 校验来源提交为 40 位小写 Git SHA，确保草稿资产与工作流检出提交绑定。 */
function validateDraftCommit(commit) {
  ensure(typeof commit === "string" && /^[0-9a-f]{40}$/u.test(commit), "commit 必须是 40 位小写 Git SHA");
  return commit;
}

/** 按码点顺序比较资产名，避免不同平台的 localeCompare 导致回读校验不稳定。 */
function compareAssetNames(left, right) {
  return left < right ? -1 : left > right ? 1 : 0;
}

/** 返回正式 bundle 目录内应存在的完整文件集合：固定产物加受控签名/公证独立证据。 */
function expectedBundleFilesFor(platform, arch, version) {
  const files = expectedFilesFor(platform, arch, version, "formal");
  if (platform === "windows") files.push("windows-authenticode.json");
  if (platform === "macos") files.push("macos-notarization.json");
  return files;
}

/** 将各目标目录内的文件展平为 GitHub Release 唯一资产名；冲突的支持文件加目标前缀。 */
function draftAssetNameFor(platform, arch, version, fileName) {
  if (fileName === "SHA256SUMS.txt") return `Runba-${version}-${platform}-${arch}-SHA256SUMS.txt`;
  if (fileName === "SHA256SUMS") return `Runba-${version}-${platform}-${arch}-SHA256SUMS`;
  if (fileName === "windows-authenticode.json") return `Runba-${version}-${platform}-${arch}-authenticode.json`;
  if (fileName === "macos-notarization.json") return `Runba-${version}-${platform}-${arch}-notarization.json`;
  return fileName;
}

/** 校验正式认证报告与实际 bundle/更新清单/证据一致，并整理可上传的扁平草稿资产；不访问网络。 */
function prepareReleaseDraft({ distRoot, updateManifestDir, attestationPath, version, tag, commit, outDir }) {
  validateVersion(version);
  validateDraftTag(tag, version);
  validateDraftCommit(commit);
  const resolvedDist = path.resolve(distRoot);
  const distStat = fs.lstatSync(resolvedDist);
  ensure(!distStat.isSymbolicLink() && distStat.isDirectory(), `dist 目录不是普通目录：${resolvedDist}`);
  const resolvedUpdateDir = path.resolve(updateManifestDir);
  const updateStat = fs.lstatSync(resolvedUpdateDir);
  ensure(!updateStat.isSymbolicLink() && updateStat.isDirectory(), `更新清单目录不是普通目录：${resolvedUpdateDir}`);
  const resolvedAttestation = path.resolve(attestationPath);
  requireRegularFile(resolvedAttestation, "正式认证报告");
  const attestation = readJson(resolvedAttestation);
  ensure(attestation !== null && typeof attestation === "object" && !Array.isArray(attestation), "正式认证报告根必须是对象");
  ensure(attestation.schemaVersion === 1 && attestation.tool === "packaging/release/release-check.mjs", "正式认证报告 schema/tool 不符");
  ensure(attestation.mode === "formal" && attestation.version === version, "正式认证报告模式或版本不一致");
  ensure(attestation.authorization === "present-in-protected-environment", "正式认证报告缺少受保护环境授权标记");
  ensure(/^[0-9A-F]{16}$/u.test(String(attestation.market?.keyId ?? "")), "正式认证报告市场 keyId 非法");
  ensure(/^[0-9a-f]{64}$/u.test(String(attestation.market?.fingerprint ?? "")), "正式认证报告市场公钥指纹非法");
  ensure(/^[0-9A-F]{16}$/u.test(String(attestation.update?.keyId ?? "")), "正式认证报告更新 keyId 非法");
  ensure(/^[0-9a-f]{64}$/u.test(String(attestation.update?.fingerprint ?? "")), "正式认证报告更新公钥指纹非法");

  const manifestPath = path.join(resolvedUpdateDir, UPDATE_MANIFEST_FILE_NAME);
  const signaturePath = path.join(resolvedUpdateDir, UPDATE_SIGNATURE_FILE_NAME);
  requireRegularFile(manifestPath, "更新清单");
  requireRegularFile(signaturePath, "更新清单签名");
  const manifestBytes = fs.readFileSync(manifestPath);
  const manifest = parseManifestBytes(manifestBytes);
  ensure(manifest.version === version, `更新清单版本不一致：期望 ${version}，实际 ${manifest.version}`);
  const signatureText = readText(signaturePath);
  const updateMeta = attestation.updateManifest;
  ensure(updateMeta !== null && typeof updateMeta === "object" && !Array.isArray(updateMeta), "正式认证报告缺少 updateManifest");
  ensure(updateMeta.manifestSha256 === sha256File(manifestPath), "更新清单摘要与正式认证报告不一致");
  ensure(updateMeta.signatureBytes === Buffer.byteLength(signatureText, "utf8"), "更新清单签名大小与正式认证报告不一致");
  ensure(updateMeta.sequence === manifest.sequence, "更新清单序号与正式认证报告不一致");
  ensure(updateMeta.trustedComment === `runba-update manifest sequence=${manifest.sequence}`, "更新清单 trusted comment 与正式认证报告不一致");
  ensure(parseTrustedSequence(updateMeta.trustedComment) === manifest.sequence, "更新清单 trusted comment 序号非法");
  ensure(/^[0-9A-F]{16}$/u.test(String(updateMeta.keyIdHex ?? "")), "正式认证报告更新清单 keyId 非法");
  ensure(/^[0-9a-f]{64}$/u.test(String(updateMeta.fingerprintSha256 ?? "")), "正式认证报告更新清单公钥指纹非法");

  const expectedTargets = PLATFORMS.flatMap((platform) => ARCHES.map((arch) => `${platform}-${arch}`));
  ensure(Array.isArray(attestation.targets) && attestation.targets.length === expectedTargets.length, "正式认证报告必须恰好包含六个目标");
  const targetById = new Map();
  for (const target of attestation.targets) {
    const targetId = `${target?.platform}-${target?.arch}`;
    ensure(expectedTargets.includes(targetId), `正式认证报告包含未知目标：${targetId}`);
    ensure(!targetById.has(targetId), `正式认证报告重复目标：${targetId}`);
    targetById.set(targetId, target);
  }
  ensure(expectedTargets.every((targetId) => targetById.has(targetId)), "正式认证报告缺少目标");
  ensure(
    JSON.stringify(Object.keys(manifest.artifacts).sort(compareAssetNames)) === JSON.stringify([...expectedTargets].sort(compareAssetNames)),
    "更新清单必须恰好覆盖六个目标",
  );

  const staged = [];
  const seenNames = new Set();
  const addAsset = (name, sourcePath, sourceLabel, target) => {
    ensure(!seenNames.has(name), `草稿资产名重复：${name}`);
    const stat = requireRegularFile(sourcePath, `草稿资产 ${name}`);
    seenNames.add(name);
    staged.push({
      name,
      size: stat.size,
      sha256: sha256File(sourcePath),
      source: sourceLabel,
      ...(target === undefined ? {} : { target }),
      absolutePath: path.resolve(sourcePath),
    });
  };

  for (const platform of PLATFORMS) {
    for (const arch of ARCHES) {
      const targetId = `${platform}-${arch}`;
      const dir = path.join(resolvedDist, targetId);
      const dirStat = fs.lstatSync(dir);
      ensure(!dirStat.isSymbolicLink() && dirStat.isDirectory(), `目标产物目录不存在或不是普通目录：${targetId}`);
      assertNoPluginPayload(dir, `${targetId} 正式 bundle`);
      const target = targetById.get(targetId);
      ensure(target.version === version && target.mode === "formal" && target.checksumReadback === "pass", `目标 ${targetId} 认证报告字段不符`);
      ensure(target.signing?.performed === true && target.signing?.verified === true, `目标 ${targetId} 未通过正式签名/公证认证`);
      const expectedSigningMode =
        platform === "windows"
          ? "authenticode-external-evidence"
          : platform === "macos"
            ? "developer-id-notarized-stapled"
            : "external-signed-update-manifest";
      ensure(target.signing?.mode === expectedSigningMode, `目标 ${targetId} 正式签名/公证模式不符`);
      const expectedNames = expectedBundleFilesFor(platform, arch, version);
      const actualNames = fs.readdirSync(dir).sort(compareAssetNames);
      ensure(
        JSON.stringify(actualNames) === JSON.stringify([...expectedNames].sort(compareAssetNames)),
        `目标 ${targetId} bundle 文件集合与预期不一致：${actualNames.join(", ")}`,
      );
      const reportFiles = new Map((Array.isArray(target.files) ? target.files : []).map((item) => [item?.name, item]));
      ensure(reportFiles.size === expectedFilesFor(platform, arch, version, "formal").length, `目标 ${targetId} 认证报告文件列表不完整`);
      for (const fileName of expectedFilesFor(platform, arch, version, "formal")) {
        const actualPath = path.join(dir, fileName);
        const stat = requireRegularFile(actualPath, `${targetId}/${fileName}`);
        const digest = sha256File(actualPath);
        const recorded = reportFiles.get(fileName);
        ensure(recorded !== undefined && recorded.bytes === stat.size && recorded.sha256 === digest, `目标 ${targetId}/${fileName} 与正式认证报告不一致`);
        addAsset(draftAssetNameFor(platform, arch, version, fileName), actualPath, `${targetId}/${fileName}`, targetId);
      }
      if (platform === "windows" || platform === "macos") {
        const evidenceName = platform === "windows" ? "windows-authenticode.json" : "macos-notarization.json";
        const evidencePath = path.join(dir, evidenceName);
        requireRegularFile(evidencePath, `${targetId}/${evidenceName}`);
        ensure(target.signing.evidenceFile === evidenceName, `目标 ${targetId} 证据文件名与认证报告不一致`);
        ensure(target.signing.evidenceSha256 === sha256File(evidencePath), `目标 ${targetId} 证据摘要与认证报告不一致`);
        addAsset(draftAssetNameFor(platform, arch, version, evidenceName), evidencePath, `${targetId}/${evidenceName}`, targetId);
      }
      const manifestArtifact = manifest.artifacts[targetId];
      ensure(manifestArtifact !== undefined, `更新清单缺少目标 ${targetId}`);
      const signed = target.signedDistribution;
      ensure(signed !== null && typeof signed === "object" && signed.target === targetId, `目标 ${targetId} 认证报告缺少 signedDistribution`);
      ensure(
        signed.fileName === manifestArtifact.fileName &&
          signed.size === manifestArtifact.size &&
          signed.sha256 === manifestArtifact.sha256 &&
          signed.url === manifestArtifact.url,
        `目标 ${targetId} 认证报告与更新清单条目不一致`,
      );
      const signedPath = path.join(dir, signed.fileName);
      const signedStat = requireRegularFile(signedPath, `${targetId}/${signed.fileName}`);
      ensure(
        signedStat.size === signed.size && sha256File(signedPath) === signed.sha256,
        `目标 ${targetId} 更新清单主制品与认证报告不一致`,
      );
    }
  }

  addAsset(UPDATE_MANIFEST_FILE_NAME, manifestPath, UPDATE_MANIFEST_FILE_NAME);
  addAsset(UPDATE_SIGNATURE_FILE_NAME, signaturePath, UPDATE_SIGNATURE_FILE_NAME);
  addAsset(RELEASE_ATTESTATION_FILE, resolvedAttestation, RELEASE_ATTESTATION_FILE);
  staged.sort((left, right) => compareAssetNames(left.name, right.name));

  const resolvedOut = path.resolve(outDir);
  ensure(resolvedOut !== path.parse(resolvedOut).root, "草稿输出目录不能是文件系统根目录");
  fs.rmSync(resolvedOut, { recursive: true, force: true });
  const assetsDir = path.join(resolvedOut, "assets");
  fs.mkdirSync(assetsDir, { recursive: true });
  const manifestAssets = staged.map((item) => ({
    name: item.name,
    size: item.size,
    sha256: item.sha256,
    source: item.source,
    ...(item.target === undefined ? {} : { target: item.target }),
  }));
  for (const item of staged) {
    fs.copyFileSync(item.absolutePath, path.join(assetsDir, item.name));
  }
  const draftManifest = {
    schemaVersion: 1,
    tool: "packaging/release/release-check.mjs",
    kind: RELEASE_DRAFT_KIND,
    version,
    tag,
    commit,
    updateManifest: {
      file: UPDATE_MANIFEST_FILE_NAME,
      signatureFile: UPDATE_SIGNATURE_FILE_NAME,
      manifestSha256: updateMeta.manifestSha256,
      signatureBytes: updateMeta.signatureBytes,
      sequence: updateMeta.sequence,
      trustedComment: updateMeta.trustedComment,
      keyIdHex: updateMeta.keyIdHex,
      fingerprintSha256: updateMeta.fingerprintSha256,
    },
    attestation: { file: RELEASE_ATTESTATION_FILE, sha256: sha256File(resolvedAttestation) },
    assets: manifestAssets,
  };
  const draftManifestPath = path.join(assetsDir, RELEASE_DRAFT_MANIFEST_FILE);
  writeReport(draftManifestPath, draftManifest);
  const checksumNames = [...manifestAssets.map((item) => item.name), RELEASE_DRAFT_MANIFEST_FILE].sort(compareAssetNames);
  const checksumText = checksumNames.map((name) => `${sha256File(path.join(assetsDir, name))}  ${name}`).join("\n");
  fs.writeFileSync(path.join(assetsDir, RELEASE_DRAFT_CHECKSUMS_FILE), `${checksumText}\n`, "utf8");
  const notesLines = [
    `# Runba ${tag}`,
    "",
    `- 版本：${version}`,
    `- 提交：${commit}`,
    "- 状态：GitHub Release 草稿（未公开，需人工复核后决定是否发布）",
    `- 正式认证报告：${RELEASE_ATTESTATION_FILE}`,
    `- 更新清单：${UPDATE_MANIFEST_FILE_NAME}（序号 ${updateMeta.sequence}，keyId ${updateMeta.keyIdHex}）`,
    "",
    "## 资产",
    "",
    ...manifestAssets.map((item) => `- ${item.name}（${item.size} 字节，SHA-256 ${item.sha256}）`),
    "",
  ];
  fs.writeFileSync(path.join(resolvedOut, RELEASE_DRAFT_NOTES_FILE), notesLines.join("\n"), "utf8");
  return {
    schemaVersion: 1,
    tool: "packaging/release/release-check.mjs",
    kind: RELEASE_DRAFT_KIND,
    version,
    tag,
    commit,
    assetCount: manifestAssets.length + 2,
    assetsDir,
    notesFile: path.join(resolvedOut, RELEASE_DRAFT_NOTES_FILE),
  };
}

/** 只读校验回读的草稿资产/元数据与本地暂存及 draft 状态一致，防止上传损坏、额外资产或误公开。 */
function verifyReleaseDraft({ assetsDir, stagedDir, releaseViewPath, version, tag, commit }) {
  validateVersion(version);
  validateDraftTag(tag, version);
  validateDraftCommit(commit);
  const resolvedStaged = path.resolve(stagedDir);
  const stagedStat = fs.lstatSync(resolvedStaged);
  ensure(!stagedStat.isSymbolicLink() && stagedStat.isDirectory(), `暂存草稿资产目录不是普通目录：${resolvedStaged}`);
  const resolvedUploaded = path.resolve(assetsDir);
  const uploadedStat = fs.lstatSync(resolvedUploaded);
  ensure(!uploadedStat.isSymbolicLink() && uploadedStat.isDirectory(), `回读资产目录不是普通目录：${resolvedUploaded}`);
  const stagedFiles = fs.readdirSync(resolvedStaged).sort(compareAssetNames);
  ensure(stagedFiles.includes(RELEASE_DRAFT_MANIFEST_FILE), "暂存草稿缺少 release-draft.json");
  ensure(stagedFiles.includes(RELEASE_DRAFT_CHECKSUMS_FILE), "暂存草稿缺少 SHA256SUMS.txt");
  const draftManifest = readJson(path.join(resolvedStaged, RELEASE_DRAFT_MANIFEST_FILE));
  ensure(draftManifest !== null && typeof draftManifest === "object" && !Array.isArray(draftManifest), "release-draft.json 根必须是对象");
  ensure(draftManifest.schemaVersion === 1 && draftManifest.tool === "packaging/release/release-check.mjs", "release-draft.json schema/tool 不符");
  ensure(draftManifest.kind === RELEASE_DRAFT_KIND, "release-draft.json kind 不符");
  ensure(draftManifest.version === version && draftManifest.tag === tag && draftManifest.commit === commit, "release-draft.json 版本/标签/提交不一致");
  const manifestAssets = Array.isArray(draftManifest.assets) ? draftManifest.assets : [];
  ensure(manifestAssets.length > 0, "release-draft.json 缺少资产列表");
  const expectedAssetNames = [];
  for (const item of manifestAssets) {
    const name = item?.name;
    ensure(
      typeof name === "string" &&
        name.length > 0 &&
        !name.includes("/") &&
        !name.includes("\\") &&
        !name.includes(":") &&
        name !== "." &&
        name !== ".." &&
        !name.startsWith("..") &&
        name !== RELEASE_DRAFT_MANIFEST_FILE &&
        name !== RELEASE_DRAFT_CHECKSUMS_FILE,
      `release-draft.json 资产名非法：${String(name)}`,
    );
    ensure(!expectedAssetNames.includes(name), `release-draft.json 资产重复：${name}`);
    ensure(Number.isSafeInteger(item.size) && item.size > 0, `release-draft.json 资产大小非法：${name}`);
    ensure(typeof item.sha256 === "string" && /^[0-9a-f]{64}$/u.test(item.sha256), `release-draft.json 资产摘要非法：${name}`);
    const stagedPath = path.join(resolvedStaged, name);
    const stat = requireRegularFile(stagedPath, `暂存资产 ${name}`);
    ensure(stat.size === item.size && sha256File(stagedPath) === item.sha256, `暂存资产与 release-draft.json 不一致：${name}`);
    expectedAssetNames.push(name);
  }
  const expectedStagedFiles = [...expectedAssetNames, RELEASE_DRAFT_MANIFEST_FILE, RELEASE_DRAFT_CHECKSUMS_FILE].sort(compareAssetNames);
  ensure(
    JSON.stringify(stagedFiles) === JSON.stringify(expectedStagedFiles),
    `暂存草稿资产集合与元数据不一致：${stagedFiles.join(", ")}`,
  );
  const stagedSums = verifyChecksumFile(resolvedStaged, RELEASE_DRAFT_CHECKSUMS_FILE);
  ensure(
    JSON.stringify([...stagedSums.keys()].sort(compareAssetNames)) ===
      JSON.stringify([...expectedAssetNames, RELEASE_DRAFT_MANIFEST_FILE].sort(compareAssetNames)),
    "暂存草稿 SHA256SUMS.txt 条目与元数据不一致",
  );
  const uploadedFiles = fs.readdirSync(resolvedUploaded).sort(compareAssetNames);
  ensure(JSON.stringify(uploadedFiles) === JSON.stringify(expectedStagedFiles), `回读资产集合与暂存不一致：${uploadedFiles.join(", ")}`);
  for (const name of expectedStagedFiles) {
    const stagedPath = path.join(resolvedStaged, name);
    const uploadedPath = path.join(resolvedUploaded, name);
    const uploadedFileStat = requireRegularFile(uploadedPath, `回读资产 ${name}`);
    ensure(uploadedFileStat.size === fs.statSync(stagedPath).size, `回读资产大小不一致：${name}`);
    ensure(sha256File(uploadedPath) === sha256File(stagedPath), `回读资产内容不一致：${name}`);
  }
  const uploadedSums = verifyChecksumFile(resolvedUploaded, RELEASE_DRAFT_CHECKSUMS_FILE);
  ensure(uploadedSums.size === stagedSums.size, "回读 SHA256SUMS.txt 条目数量不一致");
  const releaseView = readJson(path.resolve(releaseViewPath));
  ensure(releaseView !== null && typeof releaseView === "object" && !Array.isArray(releaseView), "release-view JSON 根必须是对象");
  ensure(releaseView.isDraft === true, "GitHub Release 不是未公开草稿（isDraft 必须为 true），拒绝视为成功");
  ensure(releaseView.tagName === tag, `GitHub Release 标签不一致：期望 ${tag}，实际 ${String(releaseView.tagName)}`);
  const remoteAssets = Array.isArray(releaseView.assets) ? releaseView.assets : [];
  ensure(remoteAssets.length === expectedStagedFiles.length, `GitHub Release 草稿资产数量不一致：期望 ${expectedStagedFiles.length}，实际 ${remoteAssets.length}`);
  const remoteNames = [];
  for (const item of remoteAssets) {
    const name = item?.name;
    ensure(typeof name === "string" && expectedStagedFiles.includes(name), `GitHub Release 草稿包含未知资产：${String(name)}`);
    ensure(!remoteNames.includes(name), `GitHub Release 草稿资产重复：${name}`);
    const expectedSize = fs.statSync(path.join(resolvedStaged, name)).size;
    ensure(Number(item.size) === expectedSize, `GitHub Release 草稿资产大小不一致：${name}`);
    remoteNames.push(name);
  }
  ensure(JSON.stringify(remoteNames.sort(compareAssetNames)) === JSON.stringify(expectedStagedFiles), "GitHub Release 草稿资产列表与暂存不一致");
  return {
    schemaVersion: 1,
    tool: "packaging/release/release-check.mjs",
    verified: true,
    draft: true,
    tag,
    version,
    commit,
    assetCount: expectedStagedFiles.length,
    releaseDraftSha256: sha256File(path.join(resolvedUploaded, RELEASE_DRAFT_MANIFEST_FILE)),
  };
}

/** 原子写出报告 JSON，避免中断留下半写文件；报告只含公开摘要和状态。 */
function writeReport(outFile, value) {
  const resolved = path.resolve(outFile);
  fs.mkdirSync(path.dirname(resolved), { recursive: true });
  const temp = `${resolved}.tmp-${process.pid}`;
  try {
    fs.writeFileSync(temp, `${JSON.stringify(value, null, 2)}\n`, "utf8");
    fs.renameSync(temp, resolved);
  } finally {
    if (fs.existsSync(temp)) fs.rmSync(temp, { force: true });
  }
}

/** 打印用法并返回退出码 2，避免错误调用被当成测试通过。 */
function usage() {
  console.error(`用法：
  node packaging/release/release-check.mjs version
  node packaging/release/release-check.mjs preflight --mode <test|formal>
  node packaging/release/release-check.mjs artifacts --platform <windows|linux|macos> --arch <x64|arm64> --dir <产物目录> [--version X.Y.Z] --mode <test|formal>
      [--windows-evidence <JSON>] [--macos-evidence <JSON>] [--update-manifest-dir <更新清单目录>] [--report <报告JSON>]
  node packaging/release/release-check.mjs update-sign --dist <dist目录> --out <更新清单输出目录> --sequence <n> [--version X.Y.Z] [--report <JSON>]
  node packaging/release/release-check.mjs update-verify --manifest-dir <更新清单目录> [--artifacts-dir <制品目录>] [--version X.Y.Z] [--min-sequence <n>] [--out <JSON>]
  node packaging/release/release-check.mjs bundle --platform <windows|linux|macos> --arch <x64|arm64> --dist <dist目录> [--report <报告JSON>] --out <暂存bundle目录>
  node packaging/release/release-check.mjs attest --dist <dist目录> --update-manifest-dir <更新清单目录> [--version X.Y.Z] --out <正式验证报告JSON>
  node packaging/release/release-check.mjs draft-prepare --dist <dist目录> --update-manifest-dir <更新清单目录> --attestation <正式认证报告JSON> --version X.Y.Z --tag vX.Y.Z --commit <40位提交SHA> --out <草稿输出目录>
  node packaging/release/release-check.mjs draft-verify --assets-dir <回读下载目录> --staged-dir <暂存草稿资产目录> --release-view <gh release view JSON> --version X.Y.Z --tag vX.Y.Z --commit <40位提交SHA>
正式模式需要受保护环境提供 RUNBA_FORMAL_RELEASE_AUTHORIZATION、P24k2 三项市场公钥配置与 P24u 三项更新配置（URL/公钥/独立指纹）；
Windows/macOS 正式模式必须提供受控执行器生成的独立签名/公证证据，Linux 正式分发必须由 P24u 签名更新清单覆盖；
update-sign 仅在受控执行器通过 RUNBA_UPDATE_PRIVATE_KEY_PATH 提供预置私钥文件路径，本工具不读取/打印私钥、不访问网络、不推送或发布；
draft-prepare/draft-verify 只处理本地草稿资产与回读校验，不访问网络；实际创建 GitHub Release 草稿仅由显式选择的 workflow 步骤执行。`);
  return 2;
}

/** 解析简单 `--key value` 参数；拒绝未知项、缺值、重复指定，保证 CI 与本地调用一致。 */
function parseFlags(args, allowed) {
  const values = {};
  let index = 0;
  while (index < args.length) {
    const key = args[index];
    ensure(key.startsWith("--"), `未知参数：${key}`);
    ensure(allowed.includes(key), `不接受的参数：${key}`);
    ensure(!(key in values), `重复参数：${key}`);
    ensure(index + 1 < args.length, `参数 ${key} 缺少值`);
    const value = args[index + 1];
    ensure(!value.startsWith("--"), `参数 ${key} 缺少值（遇到 ${value}）`);
    values[key] = value;
    index += 2;
  }
  return values;
}

/** 主命令分发：version/preflight/artifacts/update-sign/update-verify/bundle/attest/draft-prepare/draft-verify。 */
function main(argv) {
  if (argv.length === 0) return usage();
  if (argv.length === 1 && (argv[0] === "--help" || argv[0] === "-h")) {
    usage();
    return 0;
  }
  const command = argv[0];
  const rest = argv.slice(1);
  if (command === "version") {
    ensure(rest.length === 0, "version 不接受参数");
    console.log(projectVersion());
    return 0;
  }
  if (command === "preflight") {
    const flags = parseFlags(rest, ["--mode"]);
    const mode = flags["--mode"];
    ensure(mode !== undefined, "preflight 需要 --mode <test|formal>");
    const summary = validatePreflight(process.env, mode);
    if (mode === "test") {
      console.log("[release-check] 预检通过：test 模式（正式配置未启用）");
    } else {
      console.log(
        `[release-check] 预检通过：formal 模式（市场公钥 keyId=${summary.market.keyId} 指纹=${summary.market.fingerprint}，更新公钥 keyId=${summary.update.keyId}）`,
      );
    }
    return 0;
  }
  if (command === "artifacts") {
    const flags = parseFlags(rest, [
      "--platform",
      "--arch",
      "--dir",
      "--version",
      "--mode",
      "--report",
      "--windows-evidence",
      "--macos-evidence",
      "--update-manifest-dir",
    ]);
    for (const required of ["--platform", "--arch", "--dir", "--mode"]) {
      ensure(flags[required] !== undefined, `artifacts 需要 ${required}`);
    }
    const version = flags["--version"] ?? projectVersion();
    const report = verifyArtifacts({
      dir: flags["--dir"],
      platform: flags["--platform"],
      arch: flags["--arch"],
      version,
      mode: flags["--mode"],
      env: process.env,
      windowsEvidence: flags["--windows-evidence"],
      macosEvidence: flags["--macos-evidence"],
      updateManifestDir: flags["--update-manifest-dir"],
    });
    if (flags["--report"] !== undefined) writeReport(flags["--report"], report);
    console.log(
      `[release-check] 产物回读通过：platform=${report.platform} arch=${report.arch} version=${report.version} mode=${report.mode} checksum=${report.checksumReadback} signing=${report.signing.mode}`,
    );
    return 0;
  }
  if (command === "update-sign") {
    const flags = parseFlags(rest, ["--dist", "--out", "--sequence", "--version", "--report"]);
    for (const required of ["--dist", "--out", "--sequence"]) {
      ensure(flags[required] !== undefined, `update-sign 需要 ${required}`);
    }
    const version = flags["--version"] ?? projectVersion();
    const summary = signUpdateManifest({
      dist: flags["--dist"],
      out: flags["--out"],
      version,
      sequence: flags["--sequence"],
      env: process.env,
      report: flags["--report"],
    });
    console.log(
      `[release-check] 更新清单外部签名交接完成并已验签：version=${summary.version} sequence=${summary.sequence} keyId=${summary.keyIdHex} manifestSha256=${summary.manifestSha256} artifacts=${summary.artifacts.length}`,
    );
    return 0;
  }
  if (command === "update-verify") {
    const flags = parseFlags(rest, ["--manifest-dir", "--artifacts-dir", "--version", "--min-sequence", "--out"]);
    ensure(flags["--manifest-dir"] !== undefined, "update-verify 需要 --manifest-dir");
    const version = flags["--version"] ?? projectVersion();
    const summary = verifyUpdateManifestOnly({
      manifestDir: flags["--manifest-dir"],
      artifactsDir: flags["--artifacts-dir"],
      version,
      minSequence: flags["--min-sequence"],
      env: process.env,
    });
    if (flags["--out"] !== undefined) writeReport(flags["--out"], summary);
    console.log(JSON.stringify(summary, null, 2));
    return 0;
  }
  if (command === "bundle") {
    const flags = parseFlags(rest, ["--platform", "--arch", "--dist", "--report", "--out"]);
    for (const required of ["--platform", "--arch", "--dist", "--out"]) {
      ensure(flags[required] !== undefined, `bundle 需要 ${required}`);
    }
    ensure(PLATFORMS.includes(flags["--platform"]), `不支持的平台：${flags["--platform"]}`);
    ensure(ARCHES.includes(flags["--arch"]), `不支持的架构：${flags["--arch"]}`);
    const distDir = path.resolve(flags["--dist"]);
    const sourceDir = path.join(distDir, `${flags["--platform"]}-${flags["--arch"]}`);
    const sourceStat = fs.lstatSync(sourceDir);
    ensure(!sourceStat.isSymbolicLink() && sourceStat.isDirectory(), `产物目录不存在或不是普通目录：${sourceDir}`);
    let reportDir = "";
    if (flags["--report"] !== undefined) {
      const reportFile = path.resolve(flags["--report"]);
      requireRegularFile(reportFile, "验证报告");
      reportDir = path.dirname(reportFile);
    }
    const outDir = path.resolve(flags["--out"]);
    fs.rmSync(outDir, { recursive: true, force: true });
    const targetDist = path.join(outDir, "dist", `${flags["--platform"]}-${flags["--arch"]}`);
    fs.mkdirSync(path.dirname(targetDist), { recursive: true });
    fs.cpSync(sourceDir, targetDist, { recursive: true });
    if (reportDir !== "") {
      const targetReportDir = path.join(outDir, "release-reports");
      fs.mkdirSync(targetReportDir, { recursive: true });
      for (const reportName of fs.readdirSync(reportDir)) {
        if (!reportName.endsWith(".json")) continue;
        const sourceReport = path.join(reportDir, reportName);
        const stat = fs.lstatSync(sourceReport);
        if (!stat.isFile() || stat.isSymbolicLink()) continue;
        fs.copyFileSync(sourceReport, path.join(targetReportDir, reportName));
      }
    }
    console.log(`[release-check] 已整理上传暂存目录：${outDir}`);
    return 0;
  }
  if (command === "attest") {
    const flags = parseFlags(rest, ["--dist", "--update-manifest-dir", "--version", "--out"]);
    for (const required of ["--dist", "--update-manifest-dir", "--out"]) {
      ensure(flags[required] !== undefined, `attest 需要 ${required}`);
    }
    const version = flags["--version"] ?? projectVersion();
    validateVersion(version);
    const config = validateFormalConfig(process.env);
    const distRoot = path.resolve(flags["--dist"]);
    const updateInfo = verifySignedUpdateManifest({
      manifestDir: flags["--update-manifest-dir"],
      env: process.env,
      expectedVersion: version,
      requiredTargets: PLATFORMS.flatMap((platform) => ARCHES.map((arch) => `${platform}-${arch}`)),
    });
    const targets = [];
    for (const platform of PLATFORMS) {
      for (const arch of ARCHES) {
        const dir = path.join(distRoot, `${platform}-${arch}`);
        const targetId = `${platform}-${arch}`;
        const windowsEvidence = platform === "windows" ? path.join(dir, "windows-authenticode.json") : undefined;
        const macosEvidence = platform === "macos" ? path.join(dir, "macos-notarization.json") : undefined;
        const report = verifyArtifacts({
          dir,
          platform,
          arch,
          version,
          mode: "formal",
          env: process.env,
          windowsEvidence,
          macosEvidence,
          updateManifestDir: flags["--update-manifest-dir"],
        });
        const primaryAllowed = platform === "windows"
          ? [`Runba-${version}-windows-${arch}-setup.exe`]
          : platform === "macos"
            ? [`Runba-${version}-macos-${arch}.dmg`]
            : [`Runba-${version}-linux-${arch}.deb`];
        report.signedDistribution = assertUpdateManifestCoversArtifact(updateInfo, targetId, dir, primaryAllowed);
        targets.push(report);
      }
    }
    const attestation = {
      schemaVersion: 1,
      tool: "packaging/release/release-check.mjs",
      mode: "formal",
      version,
      authorization: "present-in-protected-environment",
      market: { keyId: config.market.keyId, fingerprint: config.market.fingerprint },
      update: { keyId: config.update.keyId, fingerprint: config.update.fingerprint },
      updateManifest: {
        manifestSha256: updateInfo.manifestSha256,
        signatureBytes: updateInfo.signatureBytes,
        sequence: updateInfo.sequence,
        trustedComment: updateInfo.trustedComment,
        keyIdHex: updateInfo.keyIdHex,
        fingerprintSha256: updateInfo.fingerprintSha256,
      },
      targets,
      verifiedAtUtc: new Date().toISOString(),
    };
    writeReport(flags["--out"], attestation);
    console.log(`[release-check] 正式发行验证报告已写出：${path.resolve(flags["--out"])}（六目标签名/公证/更新清单认证通过，仅本地报告，不执行发布）`);
    return 0;
  }
  if (command === "draft-prepare") {
    const flags = parseFlags(rest, ["--dist", "--update-manifest-dir", "--attestation", "--version", "--tag", "--commit", "--out"]);
    for (const required of ["--dist", "--update-manifest-dir", "--attestation", "--version", "--tag", "--commit", "--out"]) {
      ensure(flags[required] !== undefined, `draft-prepare 需要 ${required}`);
    }
    const summary = prepareReleaseDraft({
      distRoot: flags["--dist"],
      updateManifestDir: flags["--update-manifest-dir"],
      attestationPath: flags["--attestation"],
      version: flags["--version"],
      tag: flags["--tag"],
      commit: flags["--commit"],
      outDir: flags["--out"],
    });
    console.log(
      `[release-check] GitHub Release 草稿资产已暂存并核对：tag=${summary.tag} version=${summary.version} commit=${summary.commit} assets=${summary.assetCount}（未访问网络、未创建或发布 Release）`,
    );
    return 0;
  }
  if (command === "draft-verify") {
    const flags = parseFlags(rest, ["--assets-dir", "--staged-dir", "--release-view", "--version", "--tag", "--commit"]);
    for (const required of ["--assets-dir", "--staged-dir", "--release-view", "--version", "--tag", "--commit"]) {
      ensure(flags[required] !== undefined, `draft-verify 需要 ${required}`);
    }
    const summary = verifyReleaseDraft({
      assetsDir: flags["--assets-dir"],
      stagedDir: flags["--staged-dir"],
      releaseViewPath: flags["--release-view"],
      version: flags["--version"],
      tag: flags["--tag"],
      commit: flags["--commit"],
    });
    console.log(
      `[release-check] GitHub Release 草稿回读校验通过：tag=${summary.tag} version=${summary.version} commit=${summary.commit} draft=${summary.draft} assets=${summary.assetCount}`,
    );
    return 0;
  }
  console.error(`[release-check] 错误：未知子命令 ${command}`);
  return usage();
}

try {
  process.exitCode = main(process.argv.slice(2));
} catch (error) {
  console.error(`[release-check] 错误：${error instanceof Error ? error.message : String(error)}`);
  process.exitCode = 1;
}
