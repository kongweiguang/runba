// @author kongweiguang
//! P24 主程序更新清单 v1 的发布侧生成与验证库。
//!
//! 设计原因与约束：
//! - 签名沿用 P03m 的 Minisign 兼容纯 Ed25519（`Ed`）四行布局，公钥与 key id 派生规则与
//!   插件市场一致，但 trusted comment 固定为 `runba-update manifest sequence=<n>`，避免签名
//!   在“市场目录”和“主程序更新清单”两个协议间复用。
//! - 清单只允许公网 HTTPS 地址、严格已知字段、规范整数与当前平台允许的安装包扩展名；生产
//!   公钥拒绝共用 `packaging/test-key-fingerprints.txt` 中的公开测试密钥。正式私钥只能由
//!   受保护的发布环境提供，绝不写入仓库或日志。
//! - 本库不访问网络、不修改系统；生成与验证只操作调用方传入的本地文件与临时目录。

import { createHash, createPrivateKey, createPublicKey, sign as signCrypto, verify as verifyCrypto } from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import path from "node:path";

export const MANIFEST_FILE_NAME = "update-manifest.json";
export const SIGNATURE_FILE_NAME = "update-manifest.json.minisig";
export const TRUSTED_COMMENT_PREFIX = "runba-update manifest sequence=";
export const UNTRUSTED_COMMENT_PREFIX = "untrusted comment: ";
export const TRUSTED_COMMENT_LINE_PREFIX = "trusted comment: ";
export const MAX_SEQUENCE = 9007199254740991;
export const MAX_MANIFEST_BYTES = 256 * 1024;
export const MAX_SIGNATURE_BYTES = 16 * 1024;
export const MAX_ARTIFACT_BYTES = 512 * 1024 * 1024;
export const MAX_NOTES_CHARS = 2000;
export const MAX_URL_CHARS = 2048;
export const PUBLIC_KEY_BLOB_BYTES = 42;
export const SIGNATURE_BLOB_BYTES = 74;

const SPKI_ED25519_PREFIX = Buffer.from("302a300506032b6570032100", "hex");
const PKCS8_ED25519_PREFIX = Buffer.from("302e020100300506032b657004220420", "hex");
const MAX_COMMENT_BYTES = 512;

/** 解析共用公开测试指纹清单：每行一个小写 SHA-256，`#` 注释与空行忽略，拒绝非法或重复行。 */
export function parseTestKeyFingerprints(text, source = "packaging/test-key-fingerprints.txt") {
  ensure(typeof text === "string", `${source} 必须是 UTF-8 文本`);
  const fingerprints = [];
  const lines = text.replace(/\r\n/gu, "\n").split("\n");
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index].trim();
    if (line === "" || line.startsWith("#")) continue;
    ensure(/^[0-9a-f]{64}$/u.test(line), `${source} 第 ${index + 1} 行必须是 64 位小写 SHA-256`);
    ensure(!fingerprints.includes(line), `${source} 第 ${index + 1} 行重复：${line}`);
    fingerprints.push(line);
  }
  ensure(fingerprints.length > 0, `${source} 不能为空`);
  return fingerprints;
}

/** 从仓库共用文件加载公开测试公钥指纹；正式发布与验证默认拒绝这些公钥。 */
const SHARED_TEST_KEY_FINGERPRINTS_URL = new URL("../test-key-fingerprints.txt", import.meta.url);
export const KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS = Object.freeze(
  parseTestKeyFingerprints(
    fs.readFileSync(SHARED_TEST_KEY_FINGERPRINTS_URL, "utf8"),
    "packaging/test-key-fingerprints.txt",
  ),
);

/** 校验并规范化独立公钥指纹固定值：64 位十六进制，大小写规范为小写后比较。 */
export function normalizeFingerprintHex(value, label = "公钥指纹") {
  ensure(typeof value === "string" && /^[0-9a-fA-F]{64}$/u.test(value), `${label} 必须是 64 位十六进制 SHA-256 指纹`);
  return value.toLowerCase();
}

/** 六个发行目标及其允许的安装包扩展名；生产仅安装版：Windows setup.exe（.exe）、
 * macOS DMG（.dmg）、Linux DEB（.deb），与宿主 Rust 更新清单与交接校验保持同一张表。 */
export const TARGETS = Object.freeze({
  "windows-x64": Object.freeze({ os: "windows", ext: [".exe"] }),
  "windows-arm64": Object.freeze({ os: "windows", ext: [".exe"] }),
  "macos-x64": Object.freeze({ os: "macos", ext: [".dmg"] }),
  "macos-arm64": Object.freeze({ os: "macos", ext: [".dmg"] }),
  "linux-x64": Object.freeze({ os: "linux", ext: [".deb"] }),
  "linux-arm64": Object.freeze({ os: "linux", ext: [".deb"] }),
});

/** 校验断言；失败即抛出带上下文的错误，避免发布工具带着半成品继续写出。 */
export function ensure(condition, message) {
  if (!condition) throw new Error(message);
}

/** 计算 SHA-256 小写十六进制，清单、摘要和文件校验共用同一实现。 */
export function sha256Hex(data) {
  return createHash("sha256").update(data).digest("hex");
}

/** 判断 IPv4 四段字节是否属于回环、私有、链路本地、保留、基准测试或组播范围。 */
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

/** 判断主机名是否属于测试、保留、本地或私有网络地址，阻止正式更新指向内网/测试站点。 */
function validatePublicHost(host) {
  const normalized = host.trim().replace(/\.$/u, "").toLowerCase();
  ensure(normalized !== "", "URL 缺少主机名");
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
    throw new Error("URL 不得指向测试、保留或本地主机");
  }
  const bare = normalized.startsWith("[") && normalized.endsWith("]")
    ? normalized.slice(1, -1)
    : normalized;
  const ipVersion = net.isIP(bare);
  if (ipVersion === 4) {
    ensure(!isForbiddenIpv4(bare.split(".").map((part) => Number(part))), "URL 不得指向回环、私有、链路本地或保留 IPv4 地址");
    return;
  }
  if (ipVersion === 6) {
    const hextets = parseIpv6Hextets(bare);
    ensure(hextets !== null && !isForbiddenIpv6(hextets), "URL 不得指向回环、私有、链路本地、映射或保留 IPv6 地址");
    return;
  }
  ensure(normalized.includes(".") && normalized.length <= 253, "URL 主机名必须是公网域名");
  for (const label of normalized.split(".")) {
    ensure(
      label.length >= 1 &&
        label.length <= 63 &&
        /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/u.test(label),
      `URL 主机名格式非法：${host}`,
    );
  }
}

/** 校验公网 HTTPS URL：无凭据、无查询串、无片段、无空白控制字符，返回原文本。 */
export function validateHttpsPublicUrl(raw, label = "URL") {
  ensure(typeof raw === "string" && raw.length >= 1 && raw.length <= MAX_URL_CHARS, `${label} 长度必须在 1-${MAX_URL_CHARS} 字节之间`);
  ensure(raw === raw.trim() && !/[\s\x00-\x1f\x7f]/u.test(raw), `${label} 不得包含空白、控制字符或首尾空白`);
  let parsed;
  try {
    parsed = new URL(raw);
  } catch {
    throw new Error(`${label} 不是合法 URL`);
  }
  ensure(parsed.protocol === "https:", `${label} 必须使用 https 协议`);
  ensure(parsed.username === "" && parsed.password === "", `${label} 不得内嵌用户名或密码`);
  ensure(parsed.search === "" && parsed.hash === "", `${label} 不得包含查询串或片段`);
  ensure(parsed.hostname !== "", `${label} 缺少主机名`);
  validatePublicHost(parsed.hostname);
  return raw;
}

/** 校验基础地址并去掉末尾斜杠，固定入口由基础地址与文件名拼接。 */
export function normalizeBaseUrl(raw) {
  validateHttpsPublicUrl(raw, "更新基础地址");
  return raw.replace(/\/+$/u, "");
}

/** 校验清单版本为规范 SemVer 文本；宿主侧再用 semver crate 做最终比较。 */
export function validateVersion(version) {
  ensure(typeof version === "string" && version.length <= 128, "version 必须是非空 SemVer 字符串");
  const pattern = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/u;
  ensure(pattern.test(version), `version 不是规范 SemVer：${version}`);
  return version;
}

/** 校验清单/签名序号为 1..=2^53-1 的安全整数。 */
export function validateSequence(value, label = "sequence") {
  ensure(Number.isSafeInteger(value) && value >= 1 && value <= MAX_SEQUENCE, `${label} 必须是 1-${MAX_SEQUENCE} 的安全整数`);
  return value;
}

/** 校验制品文件名单路径组件安全字符与长度，拒绝盘符、分隔符与 `..`。 */
export function isSafeArtifactFileName(name) {
  return (
    typeof name === "string" &&
    name.length >= 1 &&
    name.length <= 128 &&
    !name.includes("..") &&
    /^[A-Za-z0-9][A-Za-z0-9._-]*$/u.test(name)
  );
}

/** 解析并校验某目标平台的制品 URL，返回安全文件名；扩展名必须匹配平台安装包类型。 */
export function artifactFileNameForTarget(targetId, rawUrl) {
  const target = TARGETS[targetId];
  ensure(target !== undefined, `未知目标平台：${targetId}`);
  validateHttpsPublicUrl(rawUrl, `制品 ${targetId} URL`);
  const parsed = new URL(rawUrl);
  const segments = parsed.pathname.split("/").filter((segment) => segment !== "");
  ensure(segments.length >= 1, `制品 ${targetId} URL 缺少文件名`);
  const fileName = segments[segments.length - 1];
  ensure(isSafeArtifactFileName(fileName), `制品 ${targetId} 文件名不安全：${fileName}`);
  const lower = fileName.toLowerCase();
  ensure(target.ext.some((extension) => lower.endsWith(extension)), `制品 ${targetId} 扩展名不被允许：${fileName}`);
  return fileName;
}

/** 按基础地址与安全文件名生成固定制品 URL；文件名不允许百分号编码或路径分隔符。 */
export function artifactUrlFor(baseUrl, fileName) {
  ensure(isSafeArtifactFileName(fileName), `制品文件名不安全：${fileName}`);
  return `${normalizeBaseUrl(baseUrl)}/${fileName}`;
}

/** 校验发布说明对象：只允许 zh-CN/en-US 两个键，长度与字符集受限。 */
export function normalizeNotes(notes) {
  if (notes === undefined || notes === null) return null;
  ensure(typeof notes === "object" && !Array.isArray(notes), "notes 必须是对象");
  const keys = Object.keys(notes);
  ensure(keys.length > 0 && keys.every((key) => key === "zh-CN" || key === "en-US"), "notes 只允许 zh-CN 与 en-US");
  const normalized = {};
  for (const key of ["zh-CN", "en-US"]) {
    if (!(key in notes)) continue;
    const value = notes[key];
    ensure(typeof value === "string", `notes.${key} 必须是字符串`);
    ensure([...value].length <= MAX_NOTES_CHARS, `notes.${key} 超过 ${MAX_NOTES_CHARS} 字符上限`);
    ensure(!/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f\r]/u.test(value), `notes.${key} 包含非法控制字符`);
    ensure(value.trim() !== "", `notes.${key} 不得为空白`);
    normalized[key] = value;
  }
  ensure(Object.keys(normalized).length > 0, "notes 不得为空对象");
  return normalized;
}

/** 在原始 JSON 文本中确认整数关键字段没有浮点/字符串等非规范写法，避免 JSON.parse 丢失写法差异。 */
function assertCanonicalIntegerLiteral(text, field, expected, occurrences = 1) {
  const matches = [...text.matchAll(new RegExp(`"${field}"\\s*:\\s*([^,\\s}]+)`, "gu"))];
  ensure(matches.length === occurrences, `清单中 "${field}" 必须恰好出现 ${occurrences} 次，实际 ${matches.length} 次`);
  for (const match of matches) {
    ensure(/^[1-9][0-9]*$/u.test(match[1]), `清单中 "${field}" 必须是规范正整数字面量`);
    if (expected !== undefined) {
      ensure(match[1] === String(expected), `清单中 "${field}" 字面量与解析值不一致`);
    }
  }
}

/** 解析并严格校验清单字节；先做原始整数字面量与 JSON 结构检查，再逐项验证制品契约。 */
export function parseManifestBytes(bytes) {
  ensure(Buffer.isBuffer(bytes) || bytes instanceof Uint8Array, "清单必须是字节缓冲");
  const buffer = Buffer.isBuffer(bytes) ? bytes : Buffer.from(bytes);
  ensure(buffer.length >= 1 && buffer.length <= MAX_MANIFEST_BYTES, `清单长度必须在 1-${MAX_MANIFEST_BYTES} 字节之间`);
  ensure(!(buffer.length >= 3 && buffer[0] === 0xef && buffer[1] === 0xbb && buffer[2] === 0xbf), "清单不得包含 BOM");
  let text;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(buffer);
  } catch {
    throw new Error("清单不是合法 UTF-8");
  }
  let raw;
  try {
    raw = JSON.parse(text);
  } catch (error) {
    throw new Error(`清单不是合法 JSON：${error instanceof Error ? error.message : String(error)}`);
  }
  ensure(raw !== null && typeof raw === "object" && !Array.isArray(raw), "清单根必须是 JSON 对象");
  const allowedKeys = new Set(["schemaVersion", "sequence", "version", "notes", "artifacts"]);
  for (const key of Object.keys(raw)) {
    ensure(allowedKeys.has(key), `清单包含未知字段：${key}`);
  }
  ensure(raw.schemaVersion === 1, `不支持的清单 schemaVersion：${String(raw.schemaVersion)}`);
  assertCanonicalIntegerLiteral(text, "schemaVersion", 1);
  validateSequence(raw.sequence);
  assertCanonicalIntegerLiteral(text, "sequence", raw.sequence);
  validateVersion(raw.version);
  const notes = Object.prototype.hasOwnProperty.call(raw, "notes") ? normalizeNotes(raw.notes) : null;
  ensure(raw.artifacts !== null && typeof raw.artifacts === "object" && !Array.isArray(raw.artifacts), "清单 artifacts 必须是对象");
  const targetIds = Object.keys(raw.artifacts);
  ensure(targetIds.length >= 1 && targetIds.length <= 16, "清单 artifacts 数量必须在 1-16 之间");
  assertCanonicalIntegerLiteral(text, "size", undefined, targetIds.length);
  const artifacts = {};
  for (const targetId of targetIds.sort()) {
    const artifact = raw.artifacts[targetId];
    ensure(artifact !== null && typeof artifact === "object" && !Array.isArray(artifact), `制品 ${targetId} 必须是对象`);
    const keys = Object.keys(artifact).sort();
    ensure(JSON.stringify(keys) === JSON.stringify(["sha256", "size", "url"]), `制品 ${targetId} 字段必须恰好为 url/size/sha256`);
    const fileName = artifactFileNameForTarget(targetId, artifact.url);
    ensure(Number.isSafeInteger(artifact.size) && artifact.size >= 1 && artifact.size <= MAX_ARTIFACT_BYTES, `制品 ${targetId} 大小必须在 1-${MAX_ARTIFACT_BYTES} 字节之间`);
    ensure(typeof artifact.sha256 === "string" && /^[0-9a-f]{64}$/u.test(artifact.sha256), `制品 ${targetId} sha256 必须是 64 位小写十六进制`);
    artifacts[targetId] = {
      url: artifact.url,
      fileName,
      size: artifact.size,
      sha256: artifact.sha256,
    };
  }
  return {
    schemaVersion: 1,
    sequence: raw.sequence,
    version: raw.version,
    notes,
    artifacts,
  };
}

/** 按固定字段顺序构造确定性清单字节：2 空格缩进、LF 结尾、artifacts 按目标 ID 排序。 */
export function buildManifestBytes({ version, sequence, notes, artifacts }) {
  validateVersion(version);
  validateSequence(sequence);
  const normalizedNotes = notes === undefined || notes === null ? null : normalizeNotes(notes);
  ensure(artifacts !== null && typeof artifacts === "object" && !Array.isArray(artifacts), "artifacts 必须是对象");
  const targetIds = Object.keys(artifacts).sort();
  ensure(targetIds.length >= 1 && targetIds.length <= 16, "artifacts 数量必须在 1-16 之间");
  const outputArtifacts = {};
  for (const targetId of targetIds) {
    ensure(targetId in TARGETS, `未知目标平台：${targetId}`);
    const input = artifacts[targetId];
    const unknownKeys = Object.keys(input).filter((key) => !["url", "fileName", "size", "sha256"].includes(key));
    ensure(unknownKeys.length === 0, `制品 ${targetId} 包含未知字段：${unknownKeys.join(", ")}`);
    const url = input.url ?? artifactUrlFor(input.baseUrl ?? "", input.fileName);
    const fileName = artifactFileNameForTarget(targetId, url);
    ensure(input.fileName === undefined || input.fileName === fileName, `制品 ${targetId} fileName 与 URL 不一致`);
    ensure(Number.isSafeInteger(input.size) && input.size >= 1 && input.size <= MAX_ARTIFACT_BYTES, `制品 ${targetId} 大小越界`);
    ensure(typeof input.sha256 === "string" && /^[0-9a-f]{64}$/u.test(input.sha256), `制品 ${targetId} 摘要非法`);
    outputArtifacts[targetId] = {
      url,
      size: input.size,
      sha256: input.sha256,
    };
  }
  const manifest = {
    schemaVersion: 1,
    sequence,
    version,
    ...(normalizedNotes ? { notes: normalizedNotes } : {}),
    artifacts: outputArtifacts,
  };
  const bytes = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, "utf8");
  parseManifestBytes(bytes);
  return bytes;
}

/** 严格 Base64 解码：要求规范字符集、补位与重新编码逐字一致。 */
function decodeBase64Strict(text, label) {
  ensure(typeof text === "string" && text.length > 0 && text.length % 4 === 0, `${label} 不是规范 Base64`);
  ensure(/^[A-Za-z0-9+/]*={0,2}$/u.test(text), `${label} 含非 Base64 字符`);
  const bytes = Buffer.from(text, "base64");
  ensure(bytes.toString("base64") === text, `${label} Base64 补位或字符不规范`);
  return bytes;
}

/** 从 32 字节种子构造 Ed25519 私钥对象；仅测试或受保护工具输入使用，不打印私钥材料。 */
export function createKeyPairFromSeed(seed) {
  ensure(Buffer.isBuffer(seed) && seed.length === 32, "Ed25519 种子必须是 32 字节");
  const privateKey = createPrivateKey({
    key: Buffer.concat([PKCS8_ED25519_PREFIX, seed]),
    format: "der",
    type: "pkcs8",
  });
  return describeKeyPair(privateKey);
}

/** 从私钥派生公钥文本、key id 与 SHA-256 指纹；公钥块格式与市场签名契约一致。 */
export function describeKeyPair(privateKey) {
  const publicKey = createPublicKey(privateKey);
  const spki = publicKey.export({ format: "der", type: "spki" });
  ensure(spki.length === SPKI_ED25519_PREFIX.length + 32 && spki.subarray(0, SPKI_ED25519_PREFIX.length).equals(SPKI_ED25519_PREFIX), "私钥不是 Ed25519 PKCS#8 密钥");
  const publicBytes = Buffer.from(spki.subarray(SPKI_ED25519_PREFIX.length));
  const digest = sha256Hex(publicBytes);
  const keyId = createHash("sha256").update(publicBytes).digest().subarray(0, 8);
  const blob = Buffer.concat([Buffer.from("Ed", "ascii"), keyId, publicBytes]);
  const publicKeyText = `untrusted comment: Runba update key ${keyIdHex(keyId)}\n${blob.toString("base64")}\n`;
  return {
    privateKey,
    publicKey,
    publicKeyText,
    keyId,
    keyIdHex: keyIdHex(keyId),
    fingerprintSha256: digest,
  };
}

/** key id 展示序：8 字节小端解释为 u64 再输出 16 位大写十六进制，与市场/宿主一致。 */
function keyIdHex(keyId) {
  return Buffer.from(keyId).reverse().toString("hex").toUpperCase();
}

/** 读取私钥文件：支持 PKCS#8 PEM/DER 与 64 位十六进制原始 32 字节种子；错误消息不回显内容。 */
export function loadKeyPair(keyFile) {
  const raw = fs.readFileSync(keyFile);
  const text = raw.toString("utf8").trim();
  let privateKey;
  if (/^[0-9a-fA-F]{64}$/u.test(text)) {
    privateKey = createPrivateKey({
      key: Buffer.concat([PKCS8_ED25519_PREFIX, Buffer.from(text, "hex")]),
      format: "der",
      type: "pkcs8",
    });
  } else if (text.includes("-----BEGIN")) {
    privateKey = createPrivateKey(text);
  } else {
    privateKey = createPrivateKey({ key: raw, format: "der", type: "pkcs8" });
  }
  return describeKeyPair(privateKey);
}

/** 解析两行 `.pub` 或单行 Base64 公钥文本，返回 32 字节公钥与派生信息；可选拒绝测试公钥。 */
export function parsePublicKeyText(text, { allowTestKey = false } = {}) {
  ensure(typeof text === "string" && text.length >= 1 && text.length <= 4096, "公钥文本长度非法");
  ensure(!text.includes("\u0000") && !text.startsWith("\uFEFF"), "公钥文本含 NUL 或 BOM");
  const normalized = text.replace(/\r\n/gu, "\n").replace(/\n$/u, "");
  const lines = normalized.split("\n");
  let encoded;
  if (lines.length === 1) {
    encoded = lines[0];
  } else if (lines.length === 2) {
    ensure(lines[0].startsWith(UNTRUSTED_COMMENT_PREFIX), "公钥首行缺少 untrusted comment 前缀");
    const comment = lines[0].slice(UNTRUSTED_COMMENT_PREFIX.length);
    ensure(comment.length >= 1 && /^[\x20-\x7e]+$/u.test(comment), "公钥 untrusted comment 只能包含可打印 ASCII");
    encoded = lines[1];
  } else {
    throw new Error("公钥文本必须是单行 Base64 或两行 .pub 文本");
  }
  const blob = decodeBase64Strict(encoded, "公钥块");
  ensure(blob.length === PUBLIC_KEY_BLOB_BYTES, `公钥块必须是 ${PUBLIC_KEY_BLOB_BYTES} 字节`);
  ensure(blob.subarray(0, 2).toString("ascii") === "Ed", "公钥算法标签必须是 Ed");
  const keyId = Buffer.from(blob.subarray(2, 10));
  const publicBytes = Buffer.from(blob.subarray(10, 42));
  const digest = createHash("sha256").update(publicBytes).digest();
  const fingerprintSha256 = digest.toString("hex");
  ensure(digest.subarray(0, 8).equals(keyId), "公钥 key id 与公钥摘要不一致");
  ensure(allowTestKey || !KNOWN_TEST_PUBLIC_KEY_FINGERPRINTS.includes(fingerprintSha256), "公钥是仓库公开的测试公钥，正式验证拒绝使用测试密钥");
  const publicKey = createPublicKey({
    key: Buffer.concat([SPKI_ED25519_PREFIX, publicBytes]),
    format: "der",
    type: "spki",
  });
  return {
    publicKey,
    publicBytes,
    keyId,
    keyIdHex: keyIdHex(keyId),
    fingerprintSha256,
  };
}

/** 解析规范 trusted comment 序号，拒绝前导零、浮点或越界写法。 */
export function parseTrustedSequence(trustedComment) {
  ensure(typeof trustedComment === "string" && trustedComment.length <= MAX_COMMENT_BYTES, "trusted comment 长度非法");
  ensure(/^[\x20-\x7e]+$/u.test(trustedComment), "trusted comment 含非法字符");
  ensure(trustedComment.startsWith(TRUSTED_COMMENT_PREFIX), "trusted comment 缺少更新清单序号前缀");
  const raw = trustedComment.slice(TRUSTED_COMMENT_PREFIX.length);
  ensure(/^[1-9][0-9]{0,15}$/u.test(raw), "trusted comment 序号必须是规范十进制");
  const sequence = Number(raw);
  validateSequence(sequence, "trusted comment 序号");
  ensure(String(sequence) === raw, "trusted comment 序号必须规范");
  return sequence;
}

/** 生成四行 Minisign 兼容更新清单签名；文件签名覆盖清单字节，全局签名覆盖签名块与 trusted comment。 */
export function signManifest(manifestBytes, sequence, privateKey) {
  validateSequence(sequence);
  ensure(Buffer.isBuffer(manifestBytes), "manifestBytes 必须是 Buffer");
  const keyPair = describeKeyPair(privateKey);
  const signature64 = signCrypto(null, manifestBytes, privateKey);
  ensure(signature64.length === 64, "Ed25519 签名长度非法");
  const blob = Buffer.concat([Buffer.from("Ed", "ascii"), keyPair.keyId, signature64]);
  const trustedComment = `${TRUSTED_COMMENT_PREFIX}${sequence}`;
  const globalSignature = signCrypto(null, Buffer.concat([signature64, Buffer.from(trustedComment, "utf8")]), privateKey);
  const signatureText =
    "untrusted comment: Runba update manifest signature\n" +
    `${blob.toString("base64")}\n` +
    `trusted comment: ${trustedComment}\n` +
    `${globalSignature.toString("base64")}\n`;
  return {
    signatureText,
    trustedComment,
    keyPair,
  };
}

/** 验证四行签名文件与清单字节，返回公开元数据；顺序为先公钥/签名格式、再双重签名、后解析清单。 */
export function verifyManifestMaterial(manifestBytes, signatureText, publicKeyText, options = {}) {
  const { allowTestKey = false, expectedFingerprintSha256 } = options;
  ensure(Buffer.isBuffer(manifestBytes) || manifestBytes instanceof Uint8Array, "manifestBytes 必须是 Buffer");
  const bytes = Buffer.isBuffer(manifestBytes) ? manifestBytes : Buffer.from(manifestBytes);
  ensure(bytes.length >= 1 && bytes.length <= MAX_MANIFEST_BYTES, `清单长度必须在 1-${MAX_MANIFEST_BYTES} 字节之间`);
  ensure(typeof signatureText === "string" && signatureText.length >= 1 && Buffer.byteLength(signatureText, "utf8") <= MAX_SIGNATURE_BYTES, "签名文件长度非法");
  const key = parsePublicKeyText(publicKeyText, { allowTestKey });
  if (expectedFingerprintSha256 !== undefined && expectedFingerprintSha256 !== null) {
    const expected = normalizeFingerprintHex(expectedFingerprintSha256, "期望公钥指纹");
    ensure(
      key.fingerprintSha256 === expected,
      `公钥指纹与固定值不一致：期望 ${expected}，实际 ${key.fingerprintSha256}`,
    );
  }
  const normalized = signatureText.replace(/\r\n/gu, "\n").replace(/\n$/u, "");
  const lines = normalized.split("\n");
  ensure(
    lines.length === 4 &&
      lines[0].startsWith(UNTRUSTED_COMMENT_PREFIX) &&
      lines[2].startsWith(TRUSTED_COMMENT_LINE_PREFIX),
    "签名文件必须恰好四行 minisign 文本格式",
  );
  const untrustedComment = lines[0].slice(UNTRUSTED_COMMENT_PREFIX.length);
  ensure(untrustedComment.length >= 1 && /^[\x20-\x7e]+$/u.test(untrustedComment), "签名文件 untrusted comment 含非法字符");
  const signatureBlob = decodeBase64Strict(lines[1], "签名块");
  ensure(signatureBlob.length === SIGNATURE_BLOB_BYTES, `签名块必须是 ${SIGNATURE_BLOB_BYTES} 字节`);
  ensure(signatureBlob.subarray(0, 2).toString("ascii") === "Ed", "只接受 Ed 算法标签");
  ensure(signatureBlob.subarray(2, 10).equals(key.keyId), "签名文件 key id 与公钥不一致");
  const signature64 = Buffer.from(signatureBlob.subarray(10, 74));
  const globalSignature = decodeBase64Strict(lines[3], "全局签名");
  ensure(globalSignature.length === 64, "全局签名必须是 64 字节");
  const trustedComment = lines[2].slice(TRUSTED_COMMENT_LINE_PREFIX.length);
  const sequence = parseTrustedSequence(trustedComment);
  let fileValid = false;
  let globalValid = false;
  try {
    fileValid = verifyCrypto(null, bytes, key.publicKey, signature64);
    globalValid = verifyCrypto(
      null,
      Buffer.concat([signature64, Buffer.from(trustedComment, "utf8")]),
      key.publicKey,
      globalSignature,
    );
  } catch {
    fileValid = false;
    globalValid = false;
  }
  ensure(fileValid, "更新清单字节与文件签名不匹配");
  ensure(globalValid, "更新 trusted comment 与全局签名不匹配");
  const manifest = parseManifestBytes(bytes);
  ensure(manifest.sequence === sequence, `trusted comment 序号 ${sequence} 与清单序号 ${manifest.sequence} 不一致`);
  return {
    manifest,
    sequence,
    version: manifest.version,
    keyIdHex: key.keyIdHex,
    fingerprintSha256: key.fingerprintSha256,
    manifestSha256: sha256Hex(bytes),
    signatureBytes: Buffer.byteLength(signatureText, "utf8"),
    trustedComment,
    publicKeyText,
  };
}

/** 核对制品文件是否存在于目录、不是符号链接，且大小与 SHA-256 与清单逐项一致。 */
export function verifyArtifactFiles(manifest, artifactsDir) {
  ensure(typeof artifactsDir === "string" && artifactsDir !== "", "缺少制品目录");
  const results = [];
  for (const targetId of Object.keys(manifest.artifacts).sort()) {
    const artifact = manifest.artifacts[targetId];
    const fileName = artifact.fileName ?? artifactFileNameForTarget(targetId, artifact.url);
    ensure(isSafeArtifactFileName(fileName), `制品 ${targetId} 文件名不安全`);
    const filePath = path.join(artifactsDir, fileName);
    let metadata;
    try {
      metadata = fs.lstatSync(filePath);
    } catch {
      throw new Error(`缺少制品文件 ${fileName}`);
    }
    ensure(metadata.isFile() && !metadata.isSymbolicLink(), `制品不是普通文件：${fileName}`);
    ensure(metadata.size === artifact.size, `制品 ${fileName} 大小不一致：期望 ${artifact.size}，实际 ${metadata.size}`);
    const digest = sha256Hex(fs.readFileSync(filePath));
    ensure(digest === artifact.sha256, `制品 ${fileName} SHA-256 不一致`);
    results.push({ target: targetId, fileName, size: artifact.size, sha256: digest });
  }
  return results;
}

/** 宽松枚举目录内普通文件（仅顶层），用于自动发现发行脚本产物；拒绝符号链接。 */
export function listRegularFiles(directory) {
  const entries = fs.readdirSync(directory, { withFileTypes: true }).sort((left, right) => (left.name < right.name ? -1 : left.name > right.name ? 1 : 0));
  const files = [];
  for (const entry of entries) {
    if (entry.isSymbolicLink()) throw new Error(`目录包含符号链接，拒绝读取：${entry.name}`);
    if (entry.isFile()) files.push(entry.name);
  }
  return files;
}

/** 原子写入文件：先写同目录临时文件再改名，失败清理临时文件，避免留下半份清单/签名。 */
export function writeFileAtomic(target, data) {
  fs.mkdirSync(path.dirname(target), { recursive: true });
  const temp = path.join(
    path.dirname(target),
    `.${path.basename(target)}.tmp-${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2, 10)}`,
  );
  try {
    fs.writeFileSync(temp, data);
    fs.renameSync(temp, target);
  } catch (error) {
    try {
      fs.rmSync(temp, { force: true });
    } catch {
      // 清理失败保留原始错误，避免掩盖写入失败原因。
    }
    throw error;
  }
}
