#!/usr/bin/env node
// @author kongweiguang
//! P24d 开发者与离线测试发行材料实打包脚本。
//! 为什么这样做：开发套件必须脱离源码仓库和公网独立解包使用，所以脚本只从主仓已构建
//! 分发产物与模板/示例复制白名单文件，打包成确定性 ZIP 后在独立系统临时目录重新解包，
//! 用套件自身 CLI 真实执行三类模板的创建、检查、测试、开发、打包、静态检查与示例验证；
//! 离线市场必须保持原始 .runba 字节与已有测试签名，因此只复制并交叉校验，不重打包、
//! 不写任何用户目录、私钥、注册表或系统设置，也不提交/推送/发布。

import { spawnSync } from "node:child_process";
import { createHash, createPublicKey, verify as verifyCrypto } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { crc32, deflateRawSync, inflateRawSync } from "node:zlib";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, "..", "..");
const SDK_ROOT = path.join(REPO_ROOT, "sdk");
const PLUGINS_ROOT = path.resolve(REPO_ROOT, "..", "runba-plugins");
const PLUGIN_ARTIFACTS = path.join(PLUGINS_ROOT, "dist", "artifacts");
const MARKET_REPORT = path.join(PLUGINS_ROOT, "dist", "reports", "official-market");
const OUT_ROOT = path.join(REPO_ROOT, "dist", "developer");
const PREVIEW_CATALOG = path.join(REPO_ROOT, "dist", "preview", "market", "catalog.json");
const KIT_SOURCE_FILES = path.join(HERE, "kit-files");
const MARKET_SOURCE_FILES = path.join(HERE, "market-files");

const KIT_VERSION = "1.0.0";
const SDK_PACKAGE_VERSION = "1.0.0";
const KIT_NAME = "runba-developer-kit";
const KIT_PREFIX = `${KIT_NAME}-${KIT_VERSION}`;
const MARKET_NAME = "runba-offline-test-market";
const MARKET_PREFIX = `${MARKET_NAME}-${KIT_VERSION}`;
const KIT_ARCHIVE = `${KIT_PREFIX}.zip`;
const MARKET_ARCHIVE = `${MARKET_PREFIX}.zip`;
const MARKET_ARTIFACTS_DIR = "artifacts";

/** 本脚本唯一允许写入的输出文件；别的文件（含用户/其他任务放置的内容）永不删除或覆盖。 */
export const OWNED_OUTPUT_FILES = Object.freeze([
  KIT_ARCHIVE,
  MARKET_ARCHIVE,
  "MANIFEST.json",
  "verification.json",
  "SHA256SUMS",
]);
const OWNED_OUTPUT_SET = new Set(OWNED_OUTPUT_FILES);

const PACKAGE_MANIFEST_PATH = {
  "@runba/contracts": "sdk/package.json",
  "@runba/sdk": "sdk/packages/sdk/package.json",
  "@runba/ui": "sdk/packages/ui/package.json",
  "@runba/cli": "sdk/packages/cli/package.json",
  "create-runba-plugin": "sdk/packages/create-runba-plugin/package.json",
};

const EXPECTED_PLUGIN_IDS = [
  "runba.calculator",
  "runba.clipboard",
  "runba.code-helper",
  "runba.json-editor",
  "runba.password",
  "runba.qrcode",
];

const EXECUTABLE_KIT_FILES = new Set([
  "bin/runba",
  "bin/runba.mjs",
  "bin/create-runba-plugin",
  "bin/create-runba-plugin.mjs",
]);

/** 失败时立即抛错，避免打包流程带着缺失文件或未验证产物继续写出结果。 */
function ensure(condition, message) {
  if (!condition) throw new Error(message);
}

/** 统一计算 SHA-256 小写十六进制，供包摘要、校验和与回读核对共用。 */
function sha256(data) {
  return createHash("sha256").update(data).digest("hex");
}

/** 读取 UTF-8 文本并去掉可选 BOM；文档与清单按严格 UTF-8 处理。 */
function readText(file) {
  const text = fs.readFileSync(file, "utf8");
  return text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
}

/** 读取 JSON 并提供文件路径上下文，避免解析错误难以定位到具体输入。 */
function readJson(file) {
  try {
    return JSON.parse(readText(file));
  } catch (error) {
    throw new Error(`读取 JSON 失败 ${file}：${error instanceof Error ? error.message : String(error)}`);
  }
}

/** 递归创建目录，集中封装避免各处遗漏父目录。 */
function ensureDir(dir) {
  fs.mkdirSync(dir, { recursive: true });
}

/** 以 LF 写出文本并确保结尾换行，保持打包内文档与校验和跨平台一致。 */
function writeTextLf(file, text) {
  ensureDir(path.dirname(file));
  const normalized = String(text).replace(/\r\n/gu, "\n");
  fs.writeFileSync(file, normalized.endsWith("\n") ? normalized : `${normalized}\n`, "utf8");
}

/** 以固定 2 空格缩进写 JSON，便于人工核对交付清单与验证报告。 */
function writeJson(file, value) {
  writeTextLf(file, `${JSON.stringify(value, null, 2)}\n`);
}

/** 按 UTF-16 码元比较路径，保证 ZIP 条目顺序与机器区域设置无关。 */
function comparePaths(left, right) {
  return left < right ? -1 : left > right ? 1 : 0;
}

/** 列出目录下所有普通文件（POSIX 相对路径、排序）；遇到符号链接直接失败避免漏包。 */
function listFiles(root) {
  const result = [];
  const visit = (directory, relativeDirectory) => {
    const entries = fs
      .readdirSync(directory, { withFileTypes: true })
      .sort((left, right) => comparePaths(left.name, right.name));
    for (const entry of entries) {
      const relativePath = relativeDirectory === "" ? entry.name : `${relativeDirectory}/${entry.name}`;
      const fullPath = path.join(directory, entry.name);
      if (entry.isSymbolicLink()) {
        throw new Error(`源目录包含符号链接，无法确定打包边界：${fullPath}`);
      }
      if (entry.isDirectory()) {
        visit(fullPath, relativePath);
      } else if (entry.isFile()) {
        result.push(relativePath);
      } else {
        throw new Error(`源目录包含非常规文件：${fullPath}`);
      }
    }
  };
  visit(root, "");
  return result.sort(comparePaths);
}

/** 收集 ZIP 与清单都使用的文件摘要列表，保持排序稳定便于回读比较。 */
function describeFiles(rootDir) {
  return listFiles(rootDir).map((relativePath) => {
    const data = fs.readFileSync(path.join(rootDir, ...relativePath.split("/")));
    return { path: relativePath, size: data.length, sha256: sha256(data) };
  });
}

/** 按需复制目录树，用回调排除缓存、测试与临时目录；不把被排除目录写进暂存区。 */
function copyTree(source, destination, shouldSkip = () => false) {
  ensureDir(destination);
  const entries = fs
    .readdirSync(source, { withFileTypes: true })
    .sort((left, right) => comparePaths(left.name, right.name));
  for (const entry of entries) {
    const from = path.join(source, entry.name);
    const to = path.join(destination, entry.name);
    if (shouldSkip(entry.name, entry, from)) continue;
    if (entry.isSymbolicLink()) {
      throw new Error(`复制时发现符号链接，拒绝打包：${from}`);
    }
    if (entry.isDirectory()) {
      copyTree(from, to, shouldSkip);
    } else if (entry.isFile()) {
      ensureDir(path.dirname(to));
      fs.copyFileSync(from, to);
    }
  }
}

/** 复制单个文件并创建父目录；调用方负责确认源文件存在。 */
function copyFile(source, destination) {
  ensureDir(path.dirname(destination));
  fs.copyFileSync(source, destination);
}

/**
 * 清洗从 SDK 复制的 Markdown：去掉源码仓库绝对路径与本机临时 nsh 路径，避免把
 * 用户环境带进离线套件。套件内只允许相对路径或通用占位符。
 */
function sanitizeMarkdown(markdown, note) {
  let text = markdown.replace(/\r\n/gu, "\n");
  text = text.replace(/C:\\kong\\personal-projects\\runba\\code\\runba/gu, "<解包目录>");
  text = text.replace(/C:\/kong\/personal-projects\/runba\/code\/runba/gu, "<解包目录>");
  text = text.replace(
    /C:\\Users\\24052\\AppData\\Local\\Temp\\nsh-0\.9\.0\\nsh\\bin\\nsh\.exe/gu,
    "C:\\path\\to\\nsh.exe",
  );
  // 原包 README 的 ../../README.md 指向 SDK 根 README，套件不复制该文件；统一改指套件根 README。
  text = text.replace(/\]\(\.\.\/\.\.\/README\.md((?:#[^)]*)?)\)/gu, (_match, anchor = "") => `](../../../README.md${anchor})`);
  if (note !== undefined) {
    const authorLine = "<!-- @author kongweiguang -->\n";
    const banner = `> 离线套件说明：${note}\n`;
    text = text.startsWith(authorLine)
      ? `${authorLine}\n${banner}\n${text.slice(authorLine.length).replace(/^\n+/u, "")}`
      : `${banner}\n${text}`;
  }
  return text;
}

/** 复制 SDK 包 README 并清洗环境路径，同时追加套件不含构建脚本的说明。 */
function copySanitizedReadme(source, destination) {
  ensure(fs.existsSync(source), `缺少源 README：${source}`);
  const note =
    "本目录是已构建分发产物，不包含源码构建脚本、测试、node_modules 或开发依赖；请优先按套件根目录 README.md 使用随附 CLI 与模板流程。";
  writeTextLf(destination, sanitizeMarkdown(readText(source), note));
}

/**
 * 复制包清单并移除非运行必需的构建脚本与开发依赖：套件只交付可解包使用的构建产物，
 * 保留 name/version/main/exports/bin/files/engines 等消费字段，避免误导执行缺失脚本。
 */
function copyDistributionManifest(source, destination) {
  const manifest = readJson(source);
  delete manifest.scripts;
  delete manifest.devDependencies;
  writeJson(destination, manifest);
  return manifest;
}

/** 在 ZIP 读取与解包前验证条目路径为安全相对 POSIX 路径，拒绝穿越与盘符。 */
function validateZipPath(rawName) {
  ensure(
    rawName.length > 0 &&
      !rawName.startsWith("/") &&
      !rawName.includes("\\") &&
      !rawName.includes(":") &&
      !rawName.includes("\0"),
    `ZIP 条目路径非法：${rawName}`,
  );
  const isDir = rawName.endsWith("/");
  const trimmed = isDir ? rawName.slice(0, -1) : rawName;
  ensure(trimmed.length > 0, `ZIP 条目路径为空：${rawName}`);
  for (const segment of trimmed.split("/")) {
    ensure(segment !== "" && segment !== "." && segment !== "..", `ZIP 条目含非法路径段：${rawName}`);
  }
  return { path: trimmed, isDir };
}

/** 写 16 位小端字段；ZIP 大小在离线套件范围内不会触发 Zip64。 */
function writeUInt16(buffer, offset, value) {
  buffer.writeUInt16LE(value & 0xffff, offset);
}

/** 写 32 位小端无符号字段，偏移与长度均由固定头结构决定。 */
function writeUInt32(buffer, offset, value) {
  buffer.writeUInt32LE(value >>> 0, offset);
}

/**
 * 生成确定性 ZIP：固定 1980-01-01 时间、按码元排序、UTF-8 文件名标记，并对每个条目
 * 选择 Store 或 Deflate；集中目录记录 Unix 权限位，确保解包后 bin 脚本可执行。
 */
function writeZip(entries) {
  ensure(entries.length <= 0xffff, `ZIP 条目数过多：${entries.length}`);
  const localChunks = [];
  const centralChunks = [];
  let offset = 0;
  for (const entry of [...entries].sort((left, right) => comparePaths(left.path, right.path))) {
    const { path: checkedPath } = validateZipPath(entry.path);
    ensure(checkedPath === entry.path, `ZIP 条目含末尾斜杠或冗余段：${entry.path}`);
    const name = Buffer.from(entry.path, "utf8");
    const raw = Buffer.from(entry.data);
    const checksum = crc32(raw) >>> 0;
    const compressed = deflateRawSync(raw, { level: 9 });
    const useDeflate = compressed.length < raw.length;
    const payload = useDeflate ? compressed : raw;
    const method = useDeflate ? 8 : 0;
    const mode = entry.mode ?? 0o644;

    const local = Buffer.alloc(30);
    writeUInt32(local, 0, 0x04034b50);
    writeUInt16(local, 4, 20);
    writeUInt16(local, 6, 0x0800);
    writeUInt16(local, 8, method);
    writeUInt16(local, 10, 0);
    writeUInt16(local, 12, 0x0021);
    writeUInt32(local, 14, checksum);
    writeUInt32(local, 18, payload.length);
    writeUInt32(local, 22, raw.length);
    writeUInt16(local, 26, name.length);
    writeUInt16(local, 28, 0);
    localChunks.push(local, name, payload);

    const central = Buffer.alloc(46);
    writeUInt32(central, 0, 0x02014b50);
    writeUInt16(central, 4, 0x031e);
    writeUInt16(central, 6, 20);
    writeUInt16(central, 8, 0x0800);
    writeUInt16(central, 10, method);
    writeUInt16(central, 12, 0);
    writeUInt16(central, 14, 0x0021);
    writeUInt32(central, 16, checksum);
    writeUInt32(central, 20, payload.length);
    writeUInt32(central, 24, raw.length);
    writeUInt16(central, 28, name.length);
    writeUInt16(central, 30, 0);
    writeUInt16(central, 32, 0);
    writeUInt16(central, 34, 0);
    writeUInt16(central, 36, 0);
    writeUInt32(central, 38, ((0o100000 | (mode & 0o777)) << 16) >>> 0);
    writeUInt32(central, 42, offset);
    centralChunks.push(central, name);

    offset += local.length + name.length + payload.length;
  }
  const centralSize = centralChunks.reduce((sum, chunk) => sum + chunk.length, 0);
  const end = Buffer.alloc(22);
  writeUInt32(end, 0, 0x06054b50);
  writeUInt16(end, 4, 0);
  writeUInt16(end, 6, 0);
  writeUInt16(end, 8, entries.length);
  writeUInt16(end, 10, entries.length);
  writeUInt32(end, 12, centralSize);
  writeUInt32(end, 16, offset);
  writeUInt16(end, 20, 0);
  return Buffer.concat([...localChunks, ...centralChunks, end]);
}

/**
 * 读取 ZIP 中央目录并逐条校验 CRC 与大小，供独立解包验证与读取原始 .runba 内清单；
 * 不支持加密、分卷或 Zip64，足够覆盖套件与插件包并避免引入第三方依赖。
 */
function readZipEntries(input) {
  const buffer = Buffer.isBuffer(input) ? input : Buffer.from(input);
  ensure(buffer.length > 0, "ZIP 为空");
  let eocdOffset = -1;
  for (let offset = buffer.length - 22; offset >= Math.max(0, buffer.length - 22 - 0xffff); offset -= 1) {
    if (buffer.readUInt32LE(offset) === 0x06054b50) {
      eocdOffset = offset;
      break;
    }
  }
  ensure(eocdOffset >= 0, "ZIP EOCD 记录缺失");
  const entriesOnDisk = buffer.readUInt16LE(eocdOffset + 8);
  const totalEntries = buffer.readUInt16LE(eocdOffset + 10);
  const centralSize = buffer.readUInt32LE(eocdOffset + 12);
  const centralOffset = buffer.readUInt32LE(eocdOffset + 16);
  ensure(
    buffer.readUInt16LE(eocdOffset + 4) === 0 && buffer.readUInt16LE(eocdOffset + 6) === 0,
    "不支持分卷 ZIP",
  );
  ensure(entriesOnDisk === totalEntries, "ZIP 条目计数不一致");
  ensure(centralOffset + centralSize <= buffer.length, "ZIP 中央目录越界");
  const seen = new Set();
  const entries = [];
  let cursor = centralOffset;
  let totalBytes = 0;
  for (let index = 0; index < totalEntries; index += 1) {
    ensure(cursor + 46 <= buffer.length && buffer.readUInt32LE(cursor) === 0x02014b50, "ZIP 中央目录损坏");
    const madeBy = buffer.readUInt16LE(cursor + 4);
    const flags = buffer.readUInt16LE(cursor + 8);
    const method = buffer.readUInt16LE(cursor + 10);
    const expectedCrc = buffer.readUInt32LE(cursor + 16);
    const compressedSize = buffer.readUInt32LE(cursor + 20);
    const declaredSize = buffer.readUInt32LE(cursor + 24);
    const nameLength = buffer.readUInt16LE(cursor + 28);
    const extraLength = buffer.readUInt16LE(cursor + 30);
    const commentLength = buffer.readUInt16LE(cursor + 32);
    const externalAttributes = buffer.readUInt32LE(cursor + 38);
    const localOffset = buffer.readUInt32LE(cursor + 42);
    const recordEnd = cursor + 46 + nameLength + extraLength + commentLength;
    ensure(recordEnd <= buffer.length, "ZIP 中央目录条目越界");
    ensure((flags & 0x0001) === 0, "不支持加密 ZIP 条目");
    ensure(method === 0 || method === 8, `不支持的 ZIP 压缩方法：${method}`);
    const rawName = buffer.subarray(cursor + 46, cursor + 46 + nameLength).toString("utf8");
    const { path: entryPath, isDir } = validateZipPath(rawName);
    const lowered = entryPath.toLowerCase();
    ensure(!seen.has(lowered), `ZIP 存在重复条目：${entryPath}`);
    seen.add(lowered);
    ensure(localOffset + 30 <= buffer.length && buffer.readUInt32LE(localOffset) === 0x04034b50, "ZIP 本地头损坏");
    const localNameLength = buffer.readUInt16LE(localOffset + 26);
    const localExtraLength = buffer.readUInt16LE(localOffset + 28);
    const localName = buffer
      .subarray(localOffset + 30, localOffset + 30 + localNameLength)
      .toString("utf8");
    ensure(localName === rawName, `ZIP 本地文件名与中央目录不一致：${entryPath}`);
    const dataStart = localOffset + 30 + localNameLength + localExtraLength;
    const dataEnd = dataStart + compressedSize;
    ensure(dataEnd <= buffer.length, `ZIP 条目数据越界：${entryPath}`);
    const compressed = buffer.subarray(dataStart, dataEnd);
    let data;
    if (isDir) {
      ensure(declaredSize === 0, `ZIP 目录条目不应有内容：${entryPath}`);
      data = Buffer.alloc(0);
    } else if (method === 0) {
      ensure(compressedSize === declaredSize, `ZIP 存储大小不符：${entryPath}`);
      data = Buffer.from(compressed);
    } else {
      data = inflateRawSync(compressed);
    }
    ensure(data.length === declaredSize, `ZIP 解压大小不符：${entryPath}`);
    ensure((crc32(data) >>> 0) === expectedCrc, `ZIP CRC32 校验失败：${entryPath}`);
    const unixMode = (externalAttributes >>> 16) & 0xffff;
    const mode = unixMode & 0o777;
    const fileType = unixMode & 0o170000;
    ensure((madeBy >>> 8) !== 3 || fileType === 0 || fileType === 0o100000 || fileType === 0o040000, `ZIP 条目类型非法：${entryPath}`);
    entries.push({ path: entryPath, isDir, data, size: data.length, mode });
    totalBytes += data.length;
    cursor = recordEnd;
  }
  return { entries, totalBytes };
}

/** 把已验证的 ZIP 解到指定空临时目录，拒绝路径穿越并按 Unix 权限恢复可执行位。 */
function extractZip(buffer, destination) {
  const { entries } = readZipEntries(buffer);
  const root = path.resolve(destination);
  ensureDir(root);
  let files = 0;
  let bytes = 0;
  for (const entry of entries) {
    if (entry.isDir) continue;
    const target = path.resolve(root, ...entry.path.split("/"));
    ensure(target.startsWith(`${root}${path.sep}`), `ZIP 解包路径越界：${entry.path}`);
    ensureDir(path.dirname(target));
    fs.writeFileSync(target, entry.data);
    if (process.platform !== "win32" && (entry.mode & 0o111) !== 0) {
      fs.chmodSync(target, entry.mode & 0o777);
    }
    files += 1;
    bytes += entry.data.length;
  }
  return { files, bytes };
}

/** 把目录内容变成带顶层目录前缀的 ZIP 条目，集中决定普通文件与可执行文件权限。 */
function makeZipEntries(rootDir, prefix, executableFiles) {
  return listFiles(rootDir).map((relativePath) => {
    const data = fs.readFileSync(path.join(rootDir, ...relativePath.split("/")));
    return {
      path: `${prefix}/${relativePath}`,
      data,
      mode: executableFiles.has(relativePath) ? 0o755 : 0o644,
    };
  });
}

/**
 * 检查套件/市场暂存目录不含用户环境路径、私钥、缓存、依赖或禁止扩展名；
 * 文本文件做轻量扫描，二进制图标因含 NUL 跳过。
 */
function assertPayloadClean(rootDir, label, options = {}) {
  const files = listFiles(rootDir);
  const forbiddenDirectories = new Set(["node_modules", ".git", ".tmp", ".nsh", "target", "__pycache__"]);
  const forbiddenExtensions = [".nshc", ".map", ".key", ".pem", ".p12", ".pfx"];
  for (const relativePath of files) {
    const segments = relativePath.split("/");
    for (const segment of segments.slice(0, -1)) {
      ensure(!forbiddenDirectories.has(segment), `${label} 含禁止目录：${relativePath}`);
    }
    const basename = segments[segments.length - 1] ?? "";
    ensure(basename.toLowerCase() !== "package-lock.json", `${label} 含锁文件：${relativePath}`);
    ensure(!/^\.env(?:\.|$)/iu.test(basename), `${label} 含环境文件：${relativePath}`);
    if (options.allowRunba !== true) {
      ensure(!basename.toLowerCase().endsWith(".runba"), `${label} 不应包含插件包：${relativePath}`);
    }
    for (const extension of forbiddenExtensions) {
      ensure(!relativePath.toLowerCase().endsWith(extension), `${label} 含禁止扩展：${relativePath}`);
    }
    const data = fs.readFileSync(path.join(rootDir, ...segments));
    if (data.includes(0)) continue;
    const text = data.toString("utf8");
    const bad = text.match(
      /C:\\Users\\|C:\\kong\\|C:\/Users\/|C:\/kong\/|personal-projects|-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----/iu,
    );
    ensure(bad === null, `${label} 含疑似用户环境或私钥内容：${relativePath}`);
  }
  return files;
}

/** 校验单个 Markdown 文件的本地相对链接，跳过外链与纯锚点，防止套件文档出现失效路径。 */
function assertMarkdownFileLinks(filePath, label) {
  const text = readText(filePath);
  const baseDir = path.dirname(filePath);
  for (const match of text.matchAll(/\[[^\]]*\]\(([^)]+)\)/gu)) {
    const rawTarget = match[1].trim();
    if (rawTarget === "" || /^(?:https?:|mailto:|#)/iu.test(rawTarget)) continue;
    const target = rawTarget.replace(/[?#].*$/u, "");
    if (target === "") continue;
    const resolved = path.resolve(baseDir, ...target.split("/"));
    ensure(fs.existsSync(resolved), `${label} 相对链接失效：${path.basename(filePath)} -> ${rawTarget}`);
  }
}

/** 递归检查目录内所有 Markdown 的本地相对链接，套件组装与解包后各执行一次。 */
function assertMarkdownLinks(rootDir, label) {
  for (const relativePath of listFiles(rootDir)) {
    if (relativePath.toLowerCase().endsWith(".md")) {
      assertMarkdownFileLinks(path.join(rootDir, ...relativePath.split("/")), label);
    }
  }
}

/** 校验并解码规范 Base64，避免非规范补齐位绕过字节级摘要比较。 */
function decodeBase64Strict(text, label) {
  ensure(/^[A-Za-z0-9+/]*={0,2}$/u.test(text), `${label} 不是规范 Base64`);
  const bytes = Buffer.from(text, "base64");
  ensure(bytes.toString("base64") === text, `${label} Base64 补齐位或字符不规范`);
  return bytes;
}

/**
 * 按 P03 签名契约验证四行 minisig 与公钥：校算法标签 Ed、key id 与 SHA-256 派生、
 * 目录原始字节签名和 trusted comment 全局签名，再核对目录序号；不信任未签名字段。
 */
function verifyCatalogSignatureMaterial(catalogBytes, signatureText, publicKeyText) {
  const pubLines = publicKeyText.replace(/\r\n/gu, "\n").replace(/\n$/u, "").split("\n");
  ensure(
    pubLines.length === 2 && pubLines[0].startsWith("untrusted comment: "),
    "public-key.txt 格式非法",
  );
  const pubBlob = decodeBase64Strict(pubLines[1].trim(), "public-key.txt");
  ensure(pubBlob.length === 42 && pubBlob.subarray(0, 2).toString("ascii") === "Ed", "公钥算法或长度非法");
  const keyId = pubBlob.subarray(2, 10);
  const publicKey32 = pubBlob.subarray(10, 42);
  const derivedKeyId = createHash("sha256").update(publicKey32).digest().subarray(0, 8);
  ensure(derivedKeyId.equals(keyId), "公钥 key id 与公钥摘要不一致");

  const sigLines = signatureText.replace(/\r\n/gu, "\n").replace(/\n$/u, "").split("\n");
  ensure(
    sigLines.length === 4 &&
      sigLines[0].startsWith("untrusted comment: ") &&
      sigLines[2].startsWith("trusted comment: "),
    "catalog.json.minisig 必须为四行 minisign 文本格式",
  );
  const sigBlob = decodeBase64Strict(sigLines[1].trim(), "catalog.json.minisig 签名块");
  ensure(sigBlob.length === 74 && sigBlob.subarray(0, 2).toString("ascii") === "Ed", "签名算法或长度非法");
  ensure(sigBlob.subarray(2, 10).equals(keyId), "签名 key id 与公钥不一致");
  const sig64 = Buffer.from(sigBlob.subarray(10, 74));
  const globalSig = decodeBase64Strict(sigLines[3].trim(), "catalog.json.minisig 全局签名");
  ensure(globalSig.length === 64, "全局签名长度非法");
  const trustedText = sigLines[2].slice("trusted comment: ".length);
  ensure(/^[\x20-\x7e]+$/u.test(trustedText), "trusted comment 含非法字符");
  const match = /^runba-market catalog sequence=([1-9][0-9]*)$/u.exec(trustedText);
  ensure(match !== null, "trusted comment 缺少规范 sequence 前缀");
  const sequence = Number(match[1]);
  ensure(Number.isSafeInteger(sequence) && sequence >= 1, "trusted comment 序号超出安全范围");

  const publicKey = createPublicKey({
    key: Buffer.concat([
      Buffer.from("302a300506032b6570032100", "hex"),
      Buffer.from(publicKey32),
    ]),
    format: "der",
    type: "spki",
  });
  ensure(verifyCrypto(null, catalogBytes, publicKey, sig64), "目录原始字节 Ed25519 签名验证失败");
  const globalMessage = Buffer.concat([sig64, Buffer.from(trustedText, "utf8")]);
  ensure(verifyCrypto(null, globalMessage, publicKey, globalSig), "trusted comment 全局签名验证失败");

  let catalog;
  try {
    catalog = JSON.parse(catalogBytes.toString("utf8"));
  } catch {
    throw new Error("catalog.json 不是合法 JSON");
  }
  ensure(catalog !== null && typeof catalog === "object" && !Array.isArray(catalog), "catalog.json 根必须是对象");
  ensure(catalog.schemaVersion === 1 && catalog.sequence === sequence, "目录序号/版本与签名注释不一致");
  const keyIdHex = Buffer.from(keyId).reverse().toString("hex").toUpperCase();
  return {
    catalog,
    sequence,
    keyIdHex,
    catalogSha256: sha256(catalogBytes),
    signatureBytes: Buffer.byteLength(signatureText, "utf8"),
    trustedText,
  };
}

/**
 * 已分发的试用目录可能被客户端缓存：序号必须递增，同序号只允许原始目录字节完全一致。
 * 找不到旧目录视为首次交付；存在但无法读取或解析时失败关闭，避免丢失防回退依据。
 * 候选序号和摘要必须来自已验签的 sourceInfo，不从未校验的输入自行推断。
 */
export function assertPreviewCatalogCompatible(sourceInfo, previewCatalogPath = PREVIEW_CATALOG) {
  ensure(Number.isSafeInteger(sourceInfo.sequence) && sourceInfo.sequence >= 1, "候选测试市场序号非法");
  ensure(/^[0-9a-f]{64}$/u.test(sourceInfo.catalogSha256), "候选测试市场摘要非法");

  let previousBytes;
  try {
    previousBytes = fs.readFileSync(previewCatalogPath);
  } catch (error) {
    if (error.code === "ENOENT") {
      // 悬空链接本身仍然存在，不能将损坏的已分发路径误判为首次交付。
      try {
        fs.lstatSync(previewCatalogPath);
      } catch (statError) {
        if (statError.code === "ENOENT") return;
        throw statError;
      }
    }
    throw new Error(`无法读取已分发的试用目录 ${previewCatalogPath}：${error.message}`);
  }
  let previous;
  try {
    previous = JSON.parse(previousBytes.toString("utf8"));
  } catch {
    throw new Error(`已分发的试用目录不是合法 JSON：${previewCatalogPath}`);
  }
  ensure(
    previous !== null && typeof previous === "object" && !Array.isArray(previous) &&
      previous.schemaVersion === 1 && Number.isSafeInteger(previous.sequence) && previous.sequence >= 1,
    `已分发的试用目录版本或序号非法：${previewCatalogPath}`,
  );
  ensure(
    sourceInfo.sequence >= previous.sequence,
    `测试市场序号 ${sourceInfo.sequence} 低于已分发序号 ${previous.sequence}，拒绝回退`,
  );
  ensure(
    sourceInfo.sequence !== previous.sequence || sourceInfo.catalogSha256 === sha256(previousBytes),
    `测试市场序号 ${sourceInfo.sequence} 与已分发目录相同但摘要不同，请递增序号`,
  );
}

/**
 * 读取原始官方插件产物与已签名测试市场报告并逐项交叉核对：签名、目录顺序/六包集合、
 * 目录下载摘要与大小、实际产物字节摘要、包内 plugin.json 的 ID/版本/运行时/权限/命令。
 * 新旧产物可以共存，按各自源码清单选包，避免旧报告与旧包相互吻合却无法升级。
 */
function verifyMarketSource() {
  const catalogPath = path.join(MARKET_REPORT, "catalog.json");
  const sigPath = path.join(MARKET_REPORT, "catalog.json.minisig");
  const publicKeyPath = path.join(MARKET_REPORT, "public-key.txt");
  const expectedPath = path.join(MARKET_REPORT, "expected.json");
  for (const file of [catalogPath, sigPath, publicKeyPath, expectedPath]) {
    ensure(fs.existsSync(file), `缺少测试市场来源文件：${file}`);
  }
  const catalogBytes = fs.readFileSync(catalogPath);
  const signatureText = readText(sigPath);
  const publicKeyText = readText(publicKeyPath);
  const expected = readJson(expectedPath);
  const checked = verifyCatalogSignatureMaterial(catalogBytes, signatureText, publicKeyText);
  ensure(checked.sequence >= 2, "试用市场已有序号 1 缓存，请重新生成递增的签名快照");
  ensure(expected.schemaVersion === 1, "expected.json schemaVersion 必须为 1");
  ensure(expected.sequence === checked.sequence, "expected.json sequence 与签名目录不一致");
  ensure(expected.catalogSha256 === checked.catalogSha256, "expected.json catalogSha256 不一致");
  ensure(expected.keyIdHex === checked.keyIdHex, "expected.json keyIdHex 不一致");
  ensure(expected.signatureBytes === checked.signatureBytes, "expected.json signatureBytes 不一致");
  ensure(Array.isArray(expected.plugins) && expected.plugins.length === 6, "expected.json 必须列出六款插件");
  ensure(Array.isArray(checked.catalog.plugins), "catalog.json 缺少 plugins 数组");
  const catalogIds = checked.catalog.plugins.map((plugin) => plugin.id).sort(comparePaths);
  const expectedIds = expected.plugins.map((plugin) => plugin.id).sort(comparePaths);
  ensure(
    JSON.stringify(catalogIds) === JSON.stringify([...EXPECTED_PLUGIN_IDS].sort(comparePaths)),
    `测试市场目录插件集合不符：${catalogIds.join(", ")}`,
  );
  ensure(
    JSON.stringify(expectedIds) === JSON.stringify([...EXPECTED_PLUGIN_IDS].sort(comparePaths)),
    `expected.json 插件集合不符：${expectedIds.join(", ")}`,
  );
  ensure(
    JSON.stringify(checked.catalog.plugins.map((plugin) => plugin.id)) ===
      JSON.stringify([...checked.catalog.plugins].map((plugin) => plugin.id).sort(comparePaths)),
    "测试市场目录插件未按 id 升序排列",
  );

  const catalogById = new Map(checked.catalog.plugins.map((plugin) => [plugin.id, plugin]));
  const artifacts = [];
  for (const expectedPlugin of expected.plugins) {
    const catalogPlugin = catalogById.get(expectedPlugin.id);
    ensure(catalogPlugin !== undefined, `目录缺少插件 ${expectedPlugin.id}`);
    const name = expectedPlugin.id.slice("runba.".length);
    const source = readJson(path.join(PLUGINS_ROOT, "plugins", name, "plugin.json"));
    ensure(source.id === expectedPlugin.id && source.version === expectedPlugin.version,
      `${expectedPlugin.id} 源清单与市场报告不一致，请重新打包并生成测试快照`);
    const version = catalogPlugin.versions?.[0];
    ensure(version?.version === source.version && typeof source.version === "string",
      `签名目录最新版本与源清单不一致：${source.id}@${source.version}`);
    ensure(version.runtime === expectedPlugin.runtime, `${expectedPlugin.id} 运行时不一致`);
    const catalogPermissions = [...version.permissions].sort(comparePaths);
    const expectedPermissions = [...expectedPlugin.permissions].sort(comparePaths);
    ensure(
      JSON.stringify(catalogPermissions) === JSON.stringify(expectedPermissions),
      `${expectedPlugin.id} 目录权限与 expected.json 不一致`,
    );
    const artifactName = `${source.id}-${source.version}.runba`;
    validateZipPath(artifactName);
    ensure(!artifactName.includes("/"), "插件版本不能包含路径分隔符");
    ensure(expectedPlugin.artifact === `packages/${artifactName}`, `${expectedPlugin.id} artifact 路径不符`);
    ensure(version.download?.size === expectedPlugin.size, `${expectedPlugin.id} 目录大小不一致`);
    ensure(version.download?.sha256 === expectedPlugin.sha256, `${expectedPlugin.id} 目录摘要不一致`);
    ensure(
      typeof version.download?.url === "string" &&
        version.download.url.startsWith("https://cdn.runba.test/") &&
        version.download.url.endsWith(`/packages/${artifactName}`),
      `${expectedPlugin.id} 下载地址不是预期测试域路径`,
    );
    const sourcePath = path.join(PLUGIN_ARTIFACTS, artifactName);
    ensure(fs.existsSync(sourcePath), `缺少官方插件原始产物：${sourcePath}`);
    const bytes = fs.readFileSync(sourcePath);
    const digest = sha256(bytes);
    ensure(bytes.length === expectedPlugin.size, `${expectedPlugin.id} 实际大小与 expected.json 不一致`);
    ensure(digest === expectedPlugin.sha256, `${expectedPlugin.id} 实际摘要与 expected.json 不一致`);
    ensure(bytes.length === version.download.size && digest === version.download.sha256, `${expectedPlugin.id} 实际摘要与目录不一致`);
    const inner = readZipEntries(bytes);
    const manifestEntry = inner.entries.find((entry) => !entry.isDir && entry.path === "plugin.json");
    ensure(manifestEntry !== undefined, `${expectedPlugin.id} 包内缺少 plugin.json`);
    const manifest = JSON.parse(manifestEntry.data.toString("utf8"));
    ensure(manifest.id === expectedPlugin.id, `${expectedPlugin.id} 包内 ID 不一致`);
    ensure(manifest.version === expectedPlugin.version, `${expectedPlugin.id} 包内版本不一致`);
    ensure(manifest.runtime === expectedPlugin.runtime, `${expectedPlugin.id} 包内运行时不一致`);
    ensure(
      JSON.stringify([...manifest.permissions].sort(comparePaths)) === JSON.stringify(expectedPermissions),
      `${expectedPlugin.id} 包内权限与目录不一致`,
    );
    ensure(
      version.apiVersion === manifest.apiVersion && version.minHostVersion === manifest.minHostVersion,
      `${expectedPlugin.id} 目录 API/宿主下限与清单不一致`,
    );
    const catalogPlatforms = [...version.platforms].sort(comparePaths);
    const manifestPlatforms = [...manifest.platforms].sort(comparePaths);
    ensure(
      (catalogPlatforms.length === 1 && catalogPlatforms[0] === "any") ||
        JSON.stringify(catalogPlatforms) === JSON.stringify(manifestPlatforms),
      `${expectedPlugin.id} 目录平台与清单不一致`,
    );
    if (Array.isArray(expectedPlugin.commands)) {
      for (const expectedCommand of expectedPlugin.commands) {
        const command = manifest.commands.find((item) => item.id === expectedCommand.id);
        ensure(command !== undefined, `${expectedPlugin.id} 缺少命令 ${expectedCommand.id}`);
        ensure(
          command.mode === expectedCommand.mode &&
            JSON.stringify([...command.accepts]) === JSON.stringify([...expectedCommand.accepts]),
          `${expectedPlugin.id} 命令 ${expectedCommand.id} 模式/accepts 不一致`,
        );
      }
    }
    artifacts.push({
      fileName: artifactName,
      bytes,
      sha256: digest,
      manifest,
      expected: expectedPlugin,
      version,
    });
  }
  artifacts.sort((left, right) => comparePaths(left.expected.id, right.expected.id));
  return {
    ...checked,
    expected,
    signatureText,
    expectedJsonBytes: fs.readFileSync(expectedPath),
    artifacts,
  };
}

/** 写入套件内的跨平台 CLI/脚手架启动器；只负责设默认包路径并原样转发参数与退出码。 */
function writeKitLaunchers(kitDir) {
  const binDir = path.join(kitDir, "bin");
  ensureDir(binDir);
  const runbaMjs = `#!/usr/bin/env node
// @author kongweiguang
//! 套件内 runba 启动器：把 SDK/UI/contracts 定位到解包目录，再转发给同包 CLI。
//! 为什么不直接 import CLI：CLI 入口按 realpath 判断主模块，独立子进程能原样传递
//! 参数、标准输入输出和退出码，也避免启动器自身被误认为 CLI 主模块。

import { spawn } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const kitRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** 仅在调用方未显式指定时补齐套件内包路径，保留用户自定义覆盖能力。 */
function withKitEnvironment(env) {
  const next = { ...env };
  if (!next.RUNBA_CONTRACTS_ROOT) next.RUNBA_CONTRACTS_ROOT = path.join(kitRoot, "sdk");
  if (!next.RUNBA_SDK_ROOT) next.RUNBA_SDK_ROOT = path.join(kitRoot, "sdk", "packages", "sdk");
  if (!next.RUNBA_UI_ROOT) next.RUNBA_UI_ROOT = path.join(kitRoot, "sdk", "packages", "ui");
  return next;
}

const cliPath = path.join(kitRoot, "sdk", "packages", "cli", "dist", "cli.js");
const child = spawn(process.execPath, [cliPath, ...process.argv.slice(2)], {
  stdio: "inherit",
  env: withKitEnvironment(process.env),
});
child.on("error", (error) => {
  process.stderr.write(\`无法启动套件 runba CLI：\${error.message}\\n\`);
  process.exitCode = 1;
});
child.on("exit", (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal);
    return;
  }
  process.exitCode = code ?? 1;
});
`;
  const createMjs = `#!/usr/bin/env node
// @author kongweiguang
//! 套件内脚手架启动器：转发到 create-runba-plugin 的已构建 CLI，不修改用户 PATH。

import { spawn } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const kitRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const cliPath = path.join(kitRoot, "sdk", "packages", "create-runba-plugin", "dist", "cli.js");
const child = spawn(process.execPath, [cliPath, ...process.argv.slice(2)], { stdio: "inherit" });
child.on("error", (error) => {
  process.stderr.write(\`无法启动套件脚手架：\${error.message}\\n\`);
  process.exitCode = 1;
});
child.on("exit", (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal);
    return;
  }
  process.exitCode = code ?? 1;
});
`;
  writeTextLf(path.join(binDir, "runba.mjs"), runbaMjs);
  writeTextLf(path.join(binDir, "create-runba-plugin.mjs"), createMjs);
  writeTextLf(path.join(binDir, "runba"), '#!/bin/sh\n# @author kongweiguang\nexec node "$(dirname "$0")/runba.mjs" "$@"\n');
  writeTextLf(
    path.join(binDir, "create-runba-plugin"),
    '#!/bin/sh\n# @author kongweiguang\nexec node "$(dirname "$0")/create-runba-plugin.mjs" "$@"\n',
  );
  fs.writeFileSync(
    path.join(binDir, "runba.cmd"),
    '@echo off\r\nREM @author kongweiguang\r\nnode "%~dp0runba.mjs" %*\r\n',
    "utf8",
  );
  fs.writeFileSync(
    path.join(binDir, "create-runba-plugin.cmd"),
    '@echo off\r\nREM @author kongweiguang\r\nnode "%~dp0create-runba-plugin.mjs" %*\r\n',
    "utf8",
  );
}

/** 套件只收录白名单内容，SDK 各包按工具链版本校验，独立发布的插件不参与此约束。 */
function buildKitStaging(workRoot) {
  const kitDir = path.join(workRoot, KIT_PREFIX);
  ensureDir(kitDir);

  copyFile(path.join(KIT_SOURCE_FILES, "README.md"), path.join(kitDir, "README.md"));
  copyFile(path.join(KIT_SOURCE_FILES, "docs", "protocol-v1.md"), path.join(kitDir, "docs", "protocol-v1.md"));
  copyFile(
    path.join(KIT_SOURCE_FILES, "skills", "runba-plugin-development", "SKILL.md"),
    path.join(kitDir, "sdk", "skills", "runba-plugin-development", "SKILL.md"),
  );

  const contractsManifest = copyDistributionManifest(
    path.join(SDK_ROOT, "package.json"),
    path.join(kitDir, "sdk", "package.json"),
  );
  copyTree(path.join(SDK_ROOT, "dist"), path.join(kitDir, "sdk", "dist"));
  copyTree(path.join(SDK_ROOT, "schema"), path.join(kitDir, "sdk", "schema"));
  copyTree(path.join(SDK_ROOT, "data"), path.join(kitDir, "sdk", "data"));

  const sdkManifest = copyDistributionManifest(
    path.join(SDK_ROOT, "packages", "sdk", "package.json"),
    path.join(kitDir, "sdk", "packages", "sdk", "package.json"),
  );
  copySanitizedReadme(
    path.join(SDK_ROOT, "packages", "sdk", "README.md"),
    path.join(kitDir, "sdk", "packages", "sdk", "README.md"),
  );
  copyTree(path.join(SDK_ROOT, "packages", "sdk", "dist"), path.join(kitDir, "sdk", "packages", "sdk", "dist"));

  const uiManifest = copyDistributionManifest(
    path.join(SDK_ROOT, "packages", "ui", "package.json"),
    path.join(kitDir, "sdk", "packages", "ui", "package.json"),
  );
  copySanitizedReadme(
    path.join(SDK_ROOT, "packages", "ui", "README.md"),
    path.join(kitDir, "sdk", "packages", "ui", "README.md"),
  );
  copyTree(path.join(SDK_ROOT, "packages", "ui", "src"), path.join(kitDir, "sdk", "packages", "ui", "src"));
  copyFile(
    path.join(SDK_ROOT, "packages", "ui", "theme.json"),
    path.join(kitDir, "sdk", "packages", "ui", "theme.json"),
  );
  const uiDist = path.join(SDK_ROOT, "packages", "ui", "dist");
  for (const entry of fs.readdirSync(uiDist, { withFileTypes: true }).sort((a, b) => comparePaths(a.name, b.name))) {
    if (entry.isFile() && entry.name.endsWith(".d.ts")) {
      copyFile(path.join(uiDist, entry.name), path.join(kitDir, "sdk", "packages", "ui", "dist", entry.name));
    }
  }

  const cliManifest = copyDistributionManifest(
    path.join(SDK_ROOT, "packages", "cli", "package.json"),
    path.join(kitDir, "sdk", "packages", "cli", "package.json"),
  );
  copySanitizedReadme(
    path.join(SDK_ROOT, "packages", "cli", "README.md"),
    path.join(kitDir, "sdk", "packages", "cli", "README.md"),
  );
  copyTree(path.join(SDK_ROOT, "packages", "cli", "dist"), path.join(kitDir, "sdk", "packages", "cli", "dist"));

  const createManifest = copyDistributionManifest(
    path.join(SDK_ROOT, "packages", "create-runba-plugin", "package.json"),
    path.join(kitDir, "sdk", "packages", "create-runba-plugin", "package.json"),
  );
  copySanitizedReadme(
    path.join(SDK_ROOT, "packages", "create-runba-plugin", "README.md"),
    path.join(kitDir, "sdk", "packages", "create-runba-plugin", "README.md"),
  );
  copyTree(
    path.join(SDK_ROOT, "packages", "create-runba-plugin", "dist"),
    path.join(kitDir, "sdk", "packages", "create-runba-plugin", "dist"),
  );

  const templateNames = ["action", "script", "nsh"];
  copyTree(path.join(SDK_ROOT, "templates"), path.join(kitDir, "sdk", "templates"));
  for (const templateName of templateNames) {
    const override = path.join(KIT_SOURCE_FILES, "templates", templateName, "README.md");
    copyFile(override, path.join(kitDir, "sdk", "templates", templateName, "README.md"));
    copyFile(
      override,
      path.join(kitDir, "sdk", "packages", "create-runba-plugin", "dist", "templates", templateName, "README.md"),
    );
  }

  const skipExample = (name, entry, fullPath) => {
    if (["node_modules", ".git", ".nsh", ".tmp", "dist", ".runba", ".runba-dev"].includes(name)) return true;
    if (fullPath.endsWith(".runba") || fullPath.endsWith(".nshc") || fullPath.endsWith(".map")) return true;
    if (entry.isFile() && name === "package-lock.json") return true;
    return false;
  };
  copyTree(path.join(SDK_ROOT, "examples"), path.join(kitDir, "sdk", "examples"), skipExample);
  copyFile(path.join(KIT_SOURCE_FILES, "examples", "README.md"), path.join(kitDir, "sdk", "examples", "README.md"));
  for (const exampleName of ["quick-links", "word-count", "note-panel"]) {
    copyFile(
      path.join(KIT_SOURCE_FILES, "examples", exampleName, "README.md"),
      path.join(kitDir, "sdk", "examples", exampleName, "README.md"),
    );
  }

  writeKitLaunchers(kitDir);

  const manifests = {
    "@runba/contracts": contractsManifest,
    "@runba/sdk": sdkManifest,
    "@runba/ui": uiManifest,
    "@runba/cli": cliManifest,
    "create-runba-plugin": createManifest,
  };
  const packages = {};
  for (const [expectedName, manifest] of Object.entries(manifests)) {
    ensure(manifest.name === expectedName, `分发清单名称不符：${manifest.name} != ${expectedName}`);
    ensure(manifest.version === SDK_PACKAGE_VERSION, `${expectedName} 版本必须为 ${SDK_PACKAGE_VERSION}，实际 ${manifest.version}`);
    packages[expectedName] = manifest.version;
  }

  const contractsSchema = readJson(path.join(kitDir, "sdk", "schema", "v1", "runba.schema.json"));
  ensure(contractsSchema !== null && typeof contractsSchema === "object", "协议 schema 读取失败");
  writeJson(path.join(kitDir, "kit.json"), {
    schemaVersion: 1,
    name: KIT_NAME,
    version: KIT_VERSION,
    protocolVersion: 1,
    apiVersion: 1,
    packages,
    templates: templateNames,
    examples: ["quick-links", "word-count", "note-panel"],
    documentation: ["README.md", "docs/protocol-v1.md"],
    skill: "sdk/skills/runba-plugin-development/SKILL.md",
  });

  assertPayloadClean(kitDir, "开发套件");
  assertMarkdownLinks(kitDir, "开发套件文档");
  return { kitDir, packages };
}

/** 组装离线测试市场暂存目录：原样复制签名目录与六包字节，并按 P24k 隔离快照约定放入 artifacts/。 */
function buildMarketStaging(workRoot, sourceInfo) {
  const marketDir = path.join(workRoot, MARKET_PREFIX);
  ensureDir(marketDir);
  copyFile(path.join(MARKET_REPORT, "catalog.json"), path.join(marketDir, "catalog.json"));
  copyFile(path.join(MARKET_REPORT, "catalog.json.minisig"), path.join(marketDir, "catalog.json.minisig"));
  copyFile(path.join(MARKET_REPORT, "public-key.txt"), path.join(marketDir, "public-key.txt"));
  // expected.json 仅把本地 artifact 路径改为离线快照 artifacts/ 布局；摘要/版本/探针等字段原样保留，不参与签名。
  const offlineExpected = {
    ...sourceInfo.expected,
    plugins: sourceInfo.expected.plugins.map((plugin) => ({
      ...plugin,
      artifact: `${MARKET_ARTIFACTS_DIR}/${plugin.id}-${plugin.version}.runba`,
    })),
  };
  writeJson(path.join(marketDir, "expected.json"), offlineExpected);
  copyFile(path.join(MARKET_SOURCE_FILES, "README.md"), path.join(marketDir, "README.md"));
  for (const artifact of sourceInfo.artifacts) {
    const destination = path.join(marketDir, MARKET_ARTIFACTS_DIR, artifact.fileName);
    ensureDir(path.dirname(destination));
    fs.writeFileSync(destination, artifact.bytes);
    ensure(sha256(fs.readFileSync(destination)) === artifact.sha256, `${artifact.fileName} 复制后摘要变化`);
  }
  ensure(!fs.existsSync(path.join(marketDir, "packages")), "离线测试市场不应再生成旧 packages/ 目录");
  writeJson(path.join(marketDir, "test-market.json"), {
    schemaVersion: 1,
    name: MARKET_NAME,
    version: KIT_VERSION,
    testOnly: true,
    official: false,
    warning: "测试专用签名市场快照，不是正式市场；禁止用于正式发布、正式源或预装。",
    layout: { artifactDirectory: MARKET_ARTIFACTS_DIR, catalogDownloadPrefix: "/packages/" },
    sequence: sourceInfo.sequence,
    keyIdHex: sourceInfo.keyIdHex,
    catalogSha256: sourceInfo.catalogSha256,
    signatureSha256: sha256(Buffer.from(sourceInfo.signatureText, "utf8")),
    signatureBytes: sourceInfo.signatureBytes,
    artifacts: sourceInfo.artifacts.map((artifact) => ({
      id: artifact.expected.id,
      version: artifact.expected.version,
      runtime: artifact.expected.runtime,
      artifact: `${MARKET_ARTIFACTS_DIR}/${artifact.fileName}`,
      size: artifact.bytes.length,
      sha256: artifact.sha256,
    })),
  });
  const files = assertPayloadClean(marketDir, "离线测试市场", { allowRunba: true });
  const runbaFiles = files.filter((file) => file.toLowerCase().endsWith(".runba"));
  ensure(runbaFiles.length === 6, `离线测试市场必须恰好六包，实际 ${runbaFiles.length}`);
  for (const file of runbaFiles) {
    ensure(file.startsWith(`${MARKET_ARTIFACTS_DIR}/`), `离线测试市场插件包位置非法：${file}`);
  }
  assertMarkdownLinks(marketDir, "离线测试市场文档");
  return { marketDir };
}

/** 在干净环境中构造验证用子进程执行器；清除仓库/用户 RUNBA_* 与 Node 注入变量。 */
function cleanVerificationEnv(nshInfo) {
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    const upper = key.toUpperCase();
    if (upper.startsWith("RUNBA_") || upper === "NODE_PATH" || upper === "NODE_OPTIONS") {
      delete env[key];
    }
  }
  if (nshInfo !== null) env.RUNBA_NSH_BIN = nshInfo.path;
  return env;
}

/** 执行同步子进程并保留状态与输出，失败诊断由上层按需截取尾部避免噪声。 */
function runProcess(command, args, options = {}) {
  const result = spawnSync(command, args, {
    cwd: options.cwd,
    env: options.env,
    encoding: "utf8",
    windowsHide: true,
    timeout: options.timeout ?? 180000,
    maxBuffer: 64 * 1024 * 1024,
    input: options.input ?? undefined,
  });
  if (result.error) {
    throw new Error(`无法启动 ${command}：${result.error.message}`);
  }
  return {
    status: result.status ?? 1,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
  };
}

/** 截取输出尾部用于错误信息，避免把完整日志或临时绝对路径大量回显到终端。 */
function outputTail(result) {
  return `${result.stdout}\n${result.stderr}`.trim().split(/\r?\n/u).slice(-12).join("\n");
}

/** 运行必须成功的命令；失败时附带命令标签与尾部输出，便于定位模板或 CLI 问题。 */
function expectOk(label, command, args, options = {}) {
  const result = runProcess(command, args, options);
  if (result.status !== 0) {
    throw new Error(`${label} 失败（退出码 ${result.status}）：\n${outputTail(result)}`);
  }
  return result;
}

/** 解析 CLI 的 JSON 输出，同时保留错误上下文便于判断哪个验证步骤输出异常。 */
function parseJsonReport(label, stdout) {
  try {
    return JSON.parse(stdout);
  } catch (error) {
    throw new Error(`${label} 输出不是合法 JSON：${error instanceof Error ? error.message : String(error)}`);
  }
}

/** 解析 dev --json 的 NDJSON 事件流，忽略空行并保持事件顺序用于断言。 */
function parseNdjson(stdout) {
  const events = [];
  for (const line of stdout.split(/\r?\n/u)) {
    if (line.trim() === "") continue;
    try {
      events.push(JSON.parse(line));
    } catch {
      throw new Error(`dev 事件不是合法 JSON：${line.slice(0, 160)}`);
    }
  }
  return events;
}

/** 从 PATH 查找可执行文件；用于自动发现本机已安装的 nsh 0.9，不写回环境。 */
function findOnPath(command) {
  const pathValue = process.env.PATH ?? process.env.Path ?? "";
  const extensions = process.platform === "win32" ? ["", ".exe", ".cmd", ".bat"] : [""];
  for (const directory of pathValue.split(path.delimiter)) {
    if (directory.trim() === "") continue;
    for (const extension of extensions) {
      const candidate = path.join(directory, `${command}${extension}`);
      if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) return candidate;
    }
  }
  return undefined;
}

/** 探测可用 nsh 0.9 CLI；模板中的 nsh 验证依赖真实编译器，找不到时由调用方记录跳过而非伪造。 */
function findNsh() {
  const candidates = [];
  for (const key of ["RUNBA_NSH_BIN", "NSH_BIN"]) {
    const value = process.env[key];
    if (typeof value === "string" && value.trim() !== "") candidates.push(path.resolve(value));
  }
  const localTempNsh = path.join(
    os.tmpdir(),
    "nsh-0.9.0",
    "nsh",
    "bin",
    process.platform === "win32" ? "nsh.exe" : "nsh",
  );
  candidates.push(localTempNsh);
  const fromPath = findOnPath("nsh");
  if (fromPath !== undefined) candidates.push(fromPath);
  const checked = new Set();
  for (const candidate of candidates) {
    if (checked.has(candidate)) continue;
    checked.add(candidate);
    if (!fs.existsSync(candidate) || !fs.statSync(candidate).isFile()) continue;
    let probe;
    try {
      probe = runProcess(candidate, ["--version"], { timeout: 20000 });
    } catch {
      continue;
    }
    const line = `${probe.stdout}\n${probe.stderr}`.trim().split(/\r?\n/u)[0] ?? "";
    if (probe.status === 0 && /^nsh 0\.9(?:\.\d+)?(?:\s|$)/u.test(line)) {
      return { path: candidate, versionLine: line };
    }
  }
  return null;
}

/**
 * 静态验证开发套件可独立消费：直接从解包目录导入 contracts 与 SDK 产物，验证示例清单
 * 与 UI 主题文件；该检查不依赖源码仓库或任何 node_modules。
 */
function verifyKitImports(kitRoot, verifyRoot, env) {
  const probeScript = path.join(verifyRoot, "probe-imports.mjs");
  const body = `import fs from "node:fs";
import { pathToFileURL } from "node:url";

const contracts = await import(pathToFileURL(${JSON.stringify(path.join(kitRoot, "sdk", "dist", "index.js"))}).href);
const sdk = await import(pathToFileURL(${JSON.stringify(path.join(kitRoot, "sdk", "packages", "sdk", "dist", "index.js"))}).href);
const manifest = JSON.parse(fs.readFileSync(${JSON.stringify(path.join(kitRoot, "sdk", "examples", "quick-links", "plugin.json"))}, "utf8"));
const validated = contracts.validateManifest(manifest);
if (!validated.ok) throw new Error("contracts.validateManifest 拒绝示例清单");
if (typeof sdk.defineCommand !== "function" || typeof sdk.createSDK !== "function") {
  throw new Error("@runba/sdk 缺少公开导出");
}
const theme = JSON.parse(fs.readFileSync(${JSON.stringify(path.join(kitRoot, "sdk", "packages", "ui", "theme.json"))}, "utf8"));
if (theme === null || typeof theme !== "object") throw new Error("@runba/ui theme.json 非法");
if (!fs.existsSync(${JSON.stringify(path.join(kitRoot, "sdk", "packages", "ui", "src", "index.tsx"))})) {
  throw new Error("@runba/ui 缺少 TSX 源码入口");
}
console.log(JSON.stringify({ contracts: true, sdk: true, uiTheme: true }));
`;
  writeTextLf(probeScript, body);
  const result = expectOk("套件包导入探测", process.execPath, [probeScript], { cwd: verifyRoot, env });
  return parseJsonReport("套件包导入探测", result.stdout);
}

/**
 * 验证解包后的测试市场：重新独立验签、核对 P24k 隔离快照 artifacts/ 布局、六包字节
 * 摘要与 CLI inspect 报告。外层版本沿用套件，内部序号与原包版本须与签名目录相符。
 */
function verifyMarketDirectory(marketDir, cliPath, env) {
  assertPayloadClean(marketDir, "解包后的离线测试市场", { allowRunba: true });
  assertMarkdownLinks(marketDir, "离线测试市场文档");
  ensure(!fs.existsSync(path.join(marketDir, "packages")), "离线测试市场不应含旧 packages/ 目录");
  const catalogBytes = fs.readFileSync(path.join(marketDir, "catalog.json"));
  const signatureText = readText(path.join(marketDir, "catalog.json.minisig"));
  const publicKeyText = readText(path.join(marketDir, "public-key.txt"));
  const expected = readJson(path.join(marketDir, "expected.json"));
  const metadata = readJson(path.join(marketDir, "test-market.json"));
  const checked = verifyCatalogSignatureMaterial(catalogBytes, signatureText, publicKeyText);
  ensure(metadata.version === KIT_VERSION && expected.sequence === checked.sequence, "离线市场套件版本或快照序号不符");
  ensure(metadata.testOnly === true && metadata.official === false, "离线市场元数据必须标记 testOnly=true/official=false");
  ensure(metadata.sequence === checked.sequence && metadata.catalogSha256 === checked.catalogSha256, "离线市场元数据与签名目录不一致");
  ensure(metadata.signatureSha256 === sha256(Buffer.from(signatureText, "utf8")), "离线市场签名摘要不一致");
  ensure(
    metadata.layout?.artifactDirectory === MARKET_ARTIFACTS_DIR &&
      metadata.layout?.catalogDownloadPrefix === "/packages/",
    "离线市场元数据未声明 P24k artifacts/ 与 /packages/ 映射",
  );
  ensure(expected.catalogSha256 === checked.catalogSha256 && expected.keyIdHex === checked.keyIdHex, "expected.json 与目录签名不一致");
  ensure(Array.isArray(metadata.artifacts) && metadata.artifacts.length === 6, "离线市场元数据必须列出六包 artifacts");
  for (const expectedPlugin of checked.catalog.plugins) {
    const version = expectedPlugin.versions?.[0];
    ensure(version !== undefined, `${expectedPlugin.id} 目录缺少版本`);
    ensure(
      version.download?.url?.endsWith(`/packages/${expectedPlugin.id}-${version.version}.runba`),
      `${expectedPlugin.id} 签名目录 URL 不应被改写为本地路径`,
    );
  }
  const inspected = [];
  for (const expectedPlugin of expected.plugins) {
    const artifactName = `${expectedPlugin.id}-${expectedPlugin.version}.runba`;
    const relativeArtifact = `${MARKET_ARTIFACTS_DIR}/${artifactName}`;
    ensure(expectedPlugin.artifact === relativeArtifact, `${artifactName} expected.json artifact 未指向 artifacts/`);
    const packagePath = path.join(marketDir, MARKET_ARTIFACTS_DIR, artifactName);
    ensure(fs.existsSync(packagePath), `离线市场缺少 ${relativeArtifact}`);
    const before = fs.readFileSync(packagePath);
    const beforeSha = sha256(before);
    ensure(before.length === expectedPlugin.size && beforeSha === expectedPlugin.sha256, `${artifactName} 解包后字节摘要与 expected.json 不一致`);
    const metaItem = metadata.artifacts.find((item) => item.id === expectedPlugin.id);
    ensure(
      metaItem !== undefined &&
        metaItem.version === expectedPlugin.version &&
        metaItem.sha256 === expectedPlugin.sha256 &&
        metaItem.size === expectedPlugin.size &&
        metaItem.artifact === relativeArtifact,
      `${artifactName} 与 test-market.json 不一致`,
    );
    const catalogPlugin = checked.catalog.plugins.find((item) => item.id === expectedPlugin.id);
    const catalogVersion = catalogPlugin?.versions?.find((item) => item.version === expectedPlugin.version);
    ensure(catalogVersion !== undefined, `${artifactName} 签名目录缺少对应版本`);
    ensure(
      catalogVersion.download?.sha256 === expectedPlugin.sha256 &&
        catalogVersion.download?.size === expectedPlugin.size &&
        catalogVersion.download?.url?.endsWith(`/packages/${artifactName}`),
      `${artifactName} 签名目录摘要素要与 artifacts/ 本地包不一致`,
    );
    const inspectRun = expectOk(
      `inspect ${artifactName}`,
      process.execPath,
      [cliPath, "inspect", packagePath, "--json"],
      { cwd: marketDir, env },
    );
    const report = parseJsonReport(`inspect ${artifactName}`, inspectRun.stdout);
    ensure(report.kind === "package", `${artifactName} inspect 未识别为包`);
    ensure(report.sha256 === expectedPlugin.sha256 && report.size === expectedPlugin.size, `${artifactName} inspect 摘要不一致`);
    ensure(report.manifest.id === expectedPlugin.id && report.manifest.version === expectedPlugin.version, `${artifactName} inspect 清单 ID/版本不一致`);
    ensure(report.manifest.runtime === expectedPlugin.runtime, `${artifactName} inspect 运行时不一致`);
    ensure(
      JSON.stringify([...report.permissions].sort(comparePaths)) ===
        JSON.stringify([...expectedPlugin.permissions].sort(comparePaths)),
      `${artifactName} inspect 权限不一致`,
    );
    const afterSha = sha256(fs.readFileSync(packagePath));
    ensure(afterSha === beforeSha, `${artifactName} 在 inspect 前后字节发生变化`);
    inspected.push({
      id: expectedPlugin.id,
      version: expectedPlugin.version,
      runtime: expectedPlugin.runtime,
      file: relativeArtifact,
      size: before.length,
      sha256: beforeSha,
      inspectVerified: true,
      bytesUnchanged: true,
      permissions: [...report.permissions].sort(comparePaths),
    });
  }
  inspected.sort((left, right) => comparePaths(left.id, right.id));
  ensure(inspected.length === 6, "离线市场必须验证六包");
  return {
    testOnly: true,
    official: false,
    p24kSnapshotLayout: true,
    artifactDirectory: MARKET_ARTIFACTS_DIR,
    catalogDownloadPrefix: "/packages/",
    sequence: checked.sequence,
    keyIdHex: checked.keyIdHex,
    catalogSha256: checked.catalogSha256,
    signatureSha256: sha256(Buffer.from(signatureText, "utf8")),
    signatureBytes: checked.signatureBytes,
    signatureVerified: true,
    globalSignatureVerified: true,
    trustedComment: checked.trustedText,
    artifacts: inspected,
  };
}

/** 脚手架应保留模板自身的插件版本，后续打包和回读以新工程清单为准。 */
function verifyTemplate(cliPath, createPath, verifyRoot, env, templateName, templateVersion) {
  const projectId = `dev.p24d.${templateName}`;
  const projectDir = path.join(verifyRoot, "projects", `demo-${templateName}`);
  const createRun = expectOk(
    `create ${templateName}`,
    process.execPath,
    [
      createPath,
      projectDir,
      "--template",
      templateName,
      "--id",
      projectId,
      "--name",
      `P24d ${templateName}`,
      "--json",
    ],
    { cwd: verifyRoot, env },
  );
  const createReport = parseJsonReport(`create ${templateName}`, createRun.stdout);
  ensure(createReport.ok === true && createReport.template === templateName && createReport.pluginId === projectId, `create ${templateName} 结果不符`);
  const manifest = readJson(path.join(projectDir, "plugin.json"));
  ensure(
    manifest.id === projectId &&
      manifest.version === templateVersion &&
      manifest.runtime === templateName,
    `${templateName} 生成清单不符`,
  );
  for (const required of ["plugin.json", "README.md", "icon.png", "test/plugin.test.mjs"]) {
    ensure(fs.existsSync(path.join(projectDir, ...required.split("/"))), `${templateName} 模板缺少 ${required}`);
  }

  const checkRun = expectOk(
    `check ${templateName}`,
    process.execPath,
    [cliPath, "check", projectDir, "--json"],
    { cwd: verifyRoot, env },
  );
  const checkReport = parseJsonReport(`check ${templateName}`, checkRun.stdout);
  ensure(checkReport.ok === true && checkReport.command === "check", `check ${templateName} 报告不符`);
  ensure(checkReport.plugin.id === projectId && checkReport.plugin.runtime === templateName, `check ${templateName} 插件信息不符`);
  ensure(!fs.existsSync(path.join(projectDir, "dist")), `check ${templateName} 不应写项目 dist`);

  const testRun = expectOk(
    `test ${templateName}`,
    process.execPath,
    [cliPath, "test", projectDir, "--json"],
    { cwd: verifyRoot, env, timeout: 240000 },
  );
  const testReport = parseJsonReport(`test ${templateName}`, testRun.stdout);
  ensure(testReport.ok === true && testReport.command === "test", `test ${templateName} 报告不符`);
  ensure(testReport.plugin.id === projectId && testReport.plugin.runtime === templateName, `test ${templateName} 插件信息不符`);
  ensure(
    Array.isArray(testReport.checks) && testReport.checks.length > 0 && testReport.checks.every((check) => check.ok === true),
    `test ${templateName} 契约冒烟未全部通过`,
  );
  ensure(
    testReport.userTests?.executed === true &&
      Array.isArray(testReport.userTests.files) &&
      testReport.userTests.files.length >= 1,
    `test ${templateName} 用户测试未执行`,
  );

  const devArgs = [cliPath, "dev", projectDir, "--once", "--json"];
  if (templateName === "action") devArgs.push("--command", "copy");
  if (templateName === "script") devArgs.push("--command", "count", "--input", "你好 Runba");
  if (templateName === "nsh") devArgs.push("--command", "panel");
  const devRun = expectOk(
    `dev ${templateName}`,
    process.execPath,
    devArgs,
    { cwd: verifyRoot, env, timeout: 240000 },
  );
  const devEvents = parseNdjson(devRun.stdout);
  ensure(devEvents.some((event) => event.type === "reload" && event.ok === true), `dev ${templateName} 未产生成功 reload`);
  const commandId = templateName === "action" ? "copy" : templateName === "script" ? "count" : "panel";
  const expectedStatus = templateName === "nsh" ? "built" : "ok";
  const commandEvent = devEvents.find(
    (event) =>
      event.type === "command" &&
      event.commandId === commandId &&
      event.status === expectedStatus,
  );
  ensure(commandEvent !== undefined, `dev ${templateName} 命令事件状态不符`);

  const packRun = expectOk(
    `pack ${templateName}`,
    process.execPath,
    [cliPath, "pack", projectDir, "--json"],
    { cwd: verifyRoot, env, timeout: 240000 },
  );
  const packReport = parseJsonReport(`pack ${templateName}`, packRun.stdout);
  ensure(packReport.ok === true && packReport.command === "pack", `pack ${templateName} 报告不符`);
  const packagePath = path.resolve(packReport.file);
  const expectedFileName = `${projectId}-${manifest.version}.runba`;
  ensure(path.basename(packagePath) === expectedFileName, `pack ${templateName} 输出文件名不符：${packagePath}`);
  ensure(fs.existsSync(packagePath), `pack ${templateName} 未生成包文件`);
  const packageBytes = fs.readFileSync(packagePath);
  ensure(packReport.size === packageBytes.length && packReport.sha256 === sha256(packageBytes), `pack ${templateName} 摘要/大小与文件不一致`);
  const entryPaths = packReport.entries.map((entry) => entry.path);
  const allowedRoot = new Set(["plugin.json", "README.md", "icon.png", "icon.webp"]);
  for (const entryPath of entryPaths) {
    const allowed =
      allowedRoot.has(entryPath) ||
      (entryPath.startsWith("dist/") && entryPath.endsWith(".js")) ||
      entryPath.startsWith("assets/") ||
      entryPath.startsWith("locales/");
    ensure(allowed, `pack ${templateName} 含非白名单条目 ${entryPath}`);
    ensure(!entryPath.endsWith(".nshc") && !entryPath.endsWith(".map"), `pack ${templateName} 含禁止扩展 ${entryPath}`);
  }
  if (templateName === "action") {
    ensure(!entryPaths.some((entryPath) => entryPath.startsWith("dist/")), "action 包不应包含 dist");
  } else {
    ensure(entryPaths.includes("dist/main.js"), `${templateName} 包缺少 dist/main.js`);
  }

  const inspectRun = expectOk(
    `inspect ${templateName}`,
    process.execPath,
    [cliPath, "inspect", packagePath, "--json"],
    { cwd: verifyRoot, env },
  );
  const inspectReport = parseJsonReport(`inspect ${templateName}`, inspectRun.stdout);
  ensure(inspectReport.kind === "package", `inspect ${templateName} 未识别为包`);
  ensure(inspectReport.sha256 === packReport.sha256 && inspectReport.size === packReport.size, `inspect ${templateName} 摘要不一致`);
  ensure(inspectReport.manifest.id === projectId && inspectReport.manifest.version === manifest.version, `inspect ${templateName} 清单不一致`);
  ensure(inspectReport.manifest.runtime === templateName, `inspect ${templateName} 运行时不一致`);

  let missingHostError = null;
  if (templateName === "script") {
    const isolatedRoot = path.join(verifyRoot, "trial-script");
    const missingHost = path.join(verifyRoot, "missing-host", "runba-plugin-host.exe");
    const installRun = runProcess(
      process.execPath,
      [
        cliPath,
        "install",
        packagePath,
        "--isolated-root",
        isolatedRoot,
        "--host-bridge",
        missingHost,
        "--yes",
        "--json",
      ],
      { cwd: verifyRoot, env },
    );
    ensure(installRun.status !== 0, "缺少真实宿主桥时 install 不应成功");
    const errorLine = installRun.stderr.trim().split(/\r?\n/u).pop() ?? "";
    let errorReport;
    try {
      errorReport = JSON.parse(errorLine);
    } catch {
      throw new Error(`install 缺失宿主桥时未输出 JSON 错误：${errorLine.slice(0, 200)}`);
    }
    ensure(errorReport.ok === false && errorReport.error?.code === "host-bridge-unavailable", `install 缺失宿主桥错误码不符：${errorLine.slice(0, 200)}`);
    missingHostError = errorReport.error.code;
  }

  return {
    name: templateName,
    pluginId: projectId,
    version: manifest.version,
    create: true,
    check: true,
    checkDidNotWriteDist: true,
    test: {
      ok: true,
      checks: testReport.checks.length,
      userTestFiles: [...testReport.userTests.files],
    },
    dev: {
      ok: true,
      status: expectedStatus,
      commandId,
    },
    pack: {
      file: expectedFileName,
      size: packageBytes.length,
      sha256: sha256(packageBytes),
      entries: [...entryPaths],
      allowlistOnly: true,
    },
    inspect: true,
    missingHostBridgeError: missingHostError,
  };
}

/** 验证套件内三个官方示例至少通过真实 check（含 nsh build）且清单 ID 正确。 */
function verifyExamples(kitRoot, cliPath, verifyRoot, env, nshInfo) {
  const examples = [
    { name: "quick-links", id: "example.runba.quick-links" },
    { name: "word-count", id: "example.runba.word-count" },
    { name: "note-panel", id: "example.runba.note-panel" },
  ];
  const results = [];
  for (const example of examples) {
    if (example.name === "note-panel" && nshInfo === null) {
      results.push({ name: example.name, skipped: true, reason: "nsh 0.9 CLI unavailable" });
      continue;
    }
    const exampleDir = path.join(kitRoot, "sdk", "examples", example.name);
    const checkRun = expectOk(
      `example check ${example.name}`,
      process.execPath,
      [cliPath, "check", exampleDir, "--json"],
      { cwd: verifyRoot, env, timeout: 240000 },
    );
    const report = parseJsonReport(`example check ${example.name}`, checkRun.stdout);
    ensure(report.ok === true && report.command === "check", `example ${example.name} check 报告不符`);
    ensure(report.plugin.id === example.id, `example ${example.name} 清单 ID 不符`);
    ensure(!fs.existsSync(path.join(exampleDir, "dist")), `example ${example.name} check 不应写 dist`);
    results.push({ name: example.name, pluginId: example.id, check: true, checkDidNotWriteDist: true });
  }
  return results;
}

/** 启动器和直接调用的 CLI 必须回报同一 SDK 版本，避免插件单独升级影响工具链校验。 */
function verifyLaunchers(kitRoot, verifyRoot, env) {
  const binDir = path.join(kitRoot, "bin");
  const runbaVersion = expectOk(
    "套件 runba 启动器版本",
    process.execPath,
    [path.join(binDir, "runba.mjs"), "--version"],
    { cwd: verifyRoot, env },
  ).stdout.trim();
  ensure(runbaVersion === `runba ${SDK_PACKAGE_VERSION}`, `套件 runba 启动器版本不符：${runbaVersion}`);
  const createVersion = expectOk(
    "套件 create 启动器版本",
    process.execPath,
    [path.join(binDir, "create-runba-plugin.mjs"), "--version"],
    { cwd: verifyRoot, env },
  ).stdout.trim();
  ensure(
    createVersion === `create-runba-plugin ${SDK_PACKAGE_VERSION}`,
    `套件 create 启动器版本不符：${createVersion}`,
  );
  const directVersion = expectOk(
    "套件 CLI 直调版本",
    process.execPath,
    [path.join(kitRoot, "sdk", "packages", "cli", "dist", "cli.js"), "--version"],
    { cwd: verifyRoot, env },
  ).stdout.trim();
  ensure(directVersion === `runba ${SDK_PACKAGE_VERSION}`, `CLI 直调版本不符：${directVersion}`);

  let windowsCmd = false;
  let pathResolution = false;
  if (process.platform === "win32") {
    const cmdPath = path.join(binDir, "runba.cmd");
    const cmdRun = spawnSync(`"${cmdPath}" --version`, {
      cwd: verifyRoot,
      env,
      encoding: "utf8",
      windowsHide: true,
      shell: true,
      timeout: 30000,
    });
    ensure(cmdRun.status === 0 && (cmdRun.stdout ?? "").trim() === `runba ${SDK_PACKAGE_VERSION}`, `Windows runba.cmd 启动失败：${(cmdRun.stdout ?? "") + (cmdRun.stderr ?? "")}`);
    windowsCmd = true;
    const pathEnv = { ...env };
    const previousPath = pathEnv.Path ?? pathEnv.PATH ?? "";
    const combinedPath = `${binDir}${path.delimiter}${previousPath}`;
    delete pathEnv.Path;
    delete pathEnv.PATH;
    pathEnv.Path = combinedPath;
    pathEnv.PATH = combinedPath;
    const pathRun = spawnSync("runba --version", {
      cwd: verifyRoot,
      env: pathEnv,
      encoding: "utf8",
      windowsHide: true,
      shell: true,
      timeout: 30000,
    });
    ensure(pathRun.status === 0 && (pathRun.stdout ?? "").trim() === `runba ${SDK_PACKAGE_VERSION}`, `PATH 解析 runba 失败：${(pathRun.stdout ?? "") + (pathRun.stderr ?? "")}`);
    pathResolution = true;
  }
  return { node: true, directCli: true, windowsCmd, pathResolution };
}

/** 独立回读解包后的 SDK、模板和测试市场，分别核对版本以免不同发布周期相互约束。 */
function verifyExtracted(kitRoot, marketDir, verifyRoot, nshInfo) {
  ensureDir(verifyRoot);
  const env = cleanVerificationEnv(nshInfo);
  assertPayloadClean(kitRoot, "解包后的开发套件");
  assertMarkdownLinks(kitRoot, "解包后的开发套件文档");
  const required = [
    "README.md",
    "kit.json",
    "docs/protocol-v1.md",
    "sdk/package.json",
    "sdk/dist/index.js",
    "sdk/schema/v1/runba.schema.json",
    "sdk/data/v1/permissions.json",
    "sdk/data/v1/host-methods.json",
    "sdk/packages/sdk/package.json",
    "sdk/packages/sdk/dist/index.js",
    "sdk/packages/ui/package.json",
    "sdk/packages/ui/src/index.tsx",
    "sdk/packages/ui/dist/index.d.ts",
    "sdk/packages/ui/theme.json",
    "sdk/packages/cli/package.json",
    "sdk/packages/cli/dist/cli.js",
    "sdk/packages/create-runba-plugin/package.json",
    "sdk/packages/create-runba-plugin/dist/cli.js",
    "sdk/templates/action/plugin.json",
    "sdk/templates/script/plugin.json",
    "sdk/templates/nsh/plugin.json",
    "sdk/examples/quick-links/plugin.json",
    "sdk/examples/word-count/plugin.json",
    "sdk/examples/note-panel/plugin.json",
    "sdk/skills/runba-plugin-development/SKILL.md",
    "bin/runba.mjs",
    "bin/create-runba-plugin.mjs",
  ];
  for (const relativePath of required) {
    ensure(fs.existsSync(path.join(kitRoot, ...relativePath.split("/"))), `解包套件缺少必需文件：${relativePath}`);
  }
  const kitMeta = readJson(path.join(kitRoot, "kit.json"));
  ensure(kitMeta.name === KIT_NAME && kitMeta.version === KIT_VERSION, "解包套件 kit.json 版本不符");
  for (const [packageName, relativeManifest] of Object.entries(PACKAGE_MANIFEST_PATH)) {
    const manifest = readJson(path.join(kitRoot, ...relativeManifest.split("/")));
    ensure(manifest.name === packageName && manifest.version === SDK_PACKAGE_VERSION, `解包包清单不符：${relativeManifest}`);
  }

  const imports = verifyKitImports(kitRoot, verifyRoot, env);
  const launchers = verifyLaunchers(kitRoot, verifyRoot, env);
  const cliPath = path.join(kitRoot, "sdk", "packages", "cli", "dist", "cli.js");
  const createPath = path.join(kitRoot, "bin", "create-runba-plugin.mjs");
  const templateNames = nshInfo === null ? ["action", "script"] : ["action", "script", "nsh"];
  const templates = [];
  for (const templateName of templateNames) {
    const template = readJson(path.join(kitRoot, "sdk", "templates", templateName, "plugin.json"));
    templates.push(verifyTemplate(cliPath, createPath, verifyRoot, env, templateName, template.version));
  }
  const examples = verifyExamples(kitRoot, cliPath, verifyRoot, env, nshInfo);
  const market = verifyMarketDirectory(marketDir, cliPath, env);
  const kitFiles = describeFiles(kitRoot);
  return {
    kit: {
      name: KIT_NAME,
      version: KIT_VERSION,
      protocolVersion: 1,
      apiVersion: 1,
      packages: kitMeta.packages,
      fileCount: kitFiles.length,
      unpackedBytes: kitFiles.reduce((sum, file) => sum + file.size, 0),
      imports,
      launchers,
      templates,
      skippedTemplates: nshInfo === null ? ["nsh"] : [],
      examples,
    },
    market,
  };
}

/** 校验输出目录为真实普通目录（拒绝符号链接/普通文件），不存在时按需创建且不清空既有内容。 */
function assertSafeOutputRoot(outRoot) {
  let stat;
  try {
    stat = fs.lstatSync(outRoot);
  } catch (error) {
    if (error !== null && typeof error === "object" && error.code === "ENOENT") {
      ensureDir(outRoot);
      return;
    }
    throw error;
  }
  ensure(!stat.isSymbolicLink() && stat.isDirectory(), `输出目录必须是真实普通目录，拒绝符号链接或文件：${outRoot}`);
}

/**
 * 仅安全替换本脚本拥有的五个输出文件：先把新内容写入输出目录内临时暂存区，
 * 再逐个备份旧文件并原子改名。成功只覆盖 OWNED_OUTPUT_FILES，其它文件/目录原样保留；
 * 任意一步失败逆序删除新文件并恢复备份，避免半更新或误删上一版与无关文件。
 */
export function replaceGeneratedFiles(outRoot, deliverables, options = {}) {
  assertSafeOutputRoot(outRoot);
  const entries = [];
  const seen = new Set();
  for (const item of deliverables) {
    ensure(
      typeof item.name === "string" &&
        item.name.length > 0 &&
        path.basename(item.name) === item.name &&
        !item.name.includes("..") &&
        !item.name.includes("\\"),
      `输出文件名非法：${String(item.name)}`,
    );
    ensure(OWNED_OUTPUT_SET.has(item.name), `拒绝写入非本脚本生成的输出文件：${item.name}`);
    ensure(!seen.has(item.name), `输出文件重复：${item.name}`);
    seen.add(item.name);
    entries.push({
      name: item.name,
      data: Buffer.isBuffer(item.data) ? item.data : Buffer.from(item.data),
    });
  }
  for (const requiredName of OWNED_OUTPUT_FILES) {
    ensure(seen.has(requiredName), `缺少必需输出文件：${requiredName}`);
  }
  const existed = new Set();
  for (const entry of entries) {
    const target = path.join(outRoot, entry.name);
    let stat;
    try {
      stat = fs.lstatSync(target);
    } catch (error) {
      if (error !== null && typeof error === "object" && error.code === "ENOENT") continue;
      throw error;
    }
    ensure(!stat.isSymbolicLink() && stat.isFile(), `拒绝覆盖非普通文件：${entry.name}`);
    existed.add(entry.name);
  }
  const stageDir = fs.mkdtempSync(path.join(outRoot, ".p24d-stage-"));
  const newDir = path.join(stageDir, "new");
  const backupDir = path.join(stageDir, "backup");
  ensureDir(newDir);
  ensureDir(backupDir);
  const committed = [];
  const backups = new Map();
  try {
    for (const entry of entries) {
      fs.writeFileSync(path.join(newDir, entry.name), entry.data);
    }
    let replaced = 0;
    for (const entry of entries) {
      if (options.failAfterReplacements !== undefined && replaced >= options.failAfterReplacements) {
        throw new Error(`模拟替换中途失败（已替换 ${replaced} 项）`);
      }
      const target = path.join(outRoot, entry.name);
      if (existed.has(entry.name)) {
        const backup = path.join(backupDir, entry.name);
        fs.renameSync(target, backup);
        backups.set(entry.name, backup);
      }
      fs.renameSync(path.join(newDir, entry.name), target);
      committed.push(entry.name);
      replaced += 1;
      if (options.failAfterReplacements !== undefined && replaced >= options.failAfterReplacements) {
        throw new Error(`模拟替换中途失败（已替换 ${replaced} 项）`);
      }
    }
    try {
      fs.rmSync(stageDir, { recursive: true, force: true });
    } catch {
      // 成功替换后的暂存清理失败不应触发回滚；残留目录只含本次新文件/备份副本，不误删其它文件。
    }
    return { replaced, names: entries.map((entry) => entry.name) };
  } catch (error) {
    const rollbackErrors = [];
    for (const name of [...committed].reverse()) {
      try {
        fs.rmSync(path.join(outRoot, name), { force: true });
      } catch (rollbackError) {
        rollbackErrors.push(`移除新 ${name} 失败：${rollbackError instanceof Error ? rollbackError.message : String(rollbackError)}`);
      }
    }
    for (const [name, backup] of [...backups.entries()].reverse()) {
      try {
        fs.renameSync(backup, path.join(outRoot, name));
      } catch (rollbackError) {
        rollbackErrors.push(`恢复旧 ${name} 失败：${rollbackError instanceof Error ? rollbackError.message : String(rollbackError)}`);
      }
    }
    if (rollbackErrors.length === 0) {
      try {
        fs.rmSync(stageDir, { recursive: true, force: true });
      } catch {
        // 回滚已完成，清理残留暂存目录失败不影响上一版与无关文件。
      }
      throw error;
    }
    // 回滚不完整时保留暂存目录及其中尚未恢复的备份，避免二次丢失旧文件，并报告位置便于人工恢复。
    const original = error instanceof Error ? error.message : String(error);
    throw new Error(`输出替换失败且回滚不完整：${original}；${rollbackErrors.join("；")}；暂存目录保留在 ${stageDir}`);
  }
}

/**
 * 完整打包入口：先在独立临时目录完成校验、组装、打包与解包验证，再在内存中生成
 * 报告/清单/校验和并通过 replaceGeneratedFiles 安全替换输出；任一步失败都不触碰
 * 既有输出目录，保留上一版与无关文件。前后各核对试用入口，避免构建期间出现新基线。
 */
export function runPackaging(options = {}) {
  const outRoot = options.outRoot === undefined ? OUT_ROOT : path.resolve(options.outRoot);
  const log = options.quiet === true ? () => {} : (message) => console.log(message);
  const warn = options.quiet === true ? () => {} : (message) => console.warn(message);
  if (options.failBeforeVerify === true) throw new Error("注入失败：验证前停止");
  const nshInfo = options.nshInfo === undefined ? findNsh() : options.nshInfo;
  if (nshInfo === null) {
    warn("警告：未找到 nsh 0.9 CLI（RUNBA_NSH_BIN/NSH_BIN、%TEMP%/nsh-0.9.0 或 PATH），将跳过 nsh 模板与示例运行验证；套件仍会包含 nsh 模板并记录跳过项。");
  }
  const workRoot = fs.mkdtempSync(path.join(os.tmpdir(), "runba-p24d-"));
  try {
    log("[1/6] 校验六款官方包、目录签名与测试市场快照来源...");
    const sourceInfo = verifyMarketSource();
    assertPreviewCatalogCompatible(sourceInfo);

    log("[2/6] 组装开发套件与离线测试市场暂存目录...");
    const kitStaged = buildKitStaging(workRoot);
    const marketStaged = buildMarketStaging(workRoot, sourceInfo);
    const kitEntries = makeZipEntries(kitStaged.kitDir, KIT_PREFIX, EXECUTABLE_KIT_FILES);
    const marketEntries = makeZipEntries(marketStaged.marketDir, MARKET_PREFIX, new Set());
    const kitZip = writeZip(kitEntries);
    const marketZip = writeZip(marketEntries);

    log("[3/6] 在独立临时目录重新解包 ZIP...");
    const unpackRoot = path.join(workRoot, "unpack");
    ensureDir(unpackRoot);
    const kitUnpacked = extractZip(kitZip, unpackRoot);
    const marketUnpacked = extractZip(marketZip, unpackRoot);
    const extractedKit = path.join(unpackRoot, KIT_PREFIX);
    const extractedMarket = path.join(unpackRoot, MARKET_PREFIX);
    ensure(fs.existsSync(extractedKit) && fs.existsSync(extractedMarket), "解包后缺少顶层目录");

    log("[4/6] 使用解包套件 CLI 验证创建/检查/测试/开发/打包/静态检查与示例...");
    const verifyRoot = path.join(workRoot, "verify-work");
    const verification = verifyExtracted(extractedKit, extractedMarket, verifyRoot, nshInfo);
    const mainDocPath = path.join(REPO_ROOT, "docs", "P24-developer.md");
    if (fs.existsSync(mainDocPath)) {
      assertMarkdownFileLinks(mainDocPath, "主仓 P24-developer 文档");
    }

    const marketSummary = {
      ...verification.market,
      archive: {
        file: MARKET_ARCHIVE,
        size: marketZip.length,
        sha256: sha256(marketZip),
      },
    };
    const verificationReport = {
      schemaVersion: 1,
      task: "P24d",
      verified: true,
      nsh: nshInfo === null ? { available: false, skipped: ["nsh"] } : { available: true, version: nshInfo.versionLine },
      kit: {
        ...verification.kit,
        archive: {
          file: KIT_ARCHIVE,
          size: kitZip.length,
          sha256: sha256(kitZip),
          unpackedFiles: kitUnpacked.files,
          unpackedBytes: kitUnpacked.bytes,
          rootDirectory: KIT_PREFIX,
        },
      },
      market: {
        ...marketSummary,
        archive: {
          ...marketSummary.archive,
          unpackedFiles: marketUnpacked.files,
          unpackedBytes: marketUnpacked.bytes,
          rootDirectory: MARKET_PREFIX,
        },
      },
    };
    const verificationJson = Buffer.from(`${JSON.stringify(verificationReport, null, 2)}\n`, "utf8");
    const manifest = {
      schemaVersion: 1,
      task: "P24d",
      product: "Runba",
      version: KIT_VERSION,
      protocolVersion: 1,
      apiVersion: 1,
      kit: {
        name: KIT_NAME,
        version: KIT_VERSION,
        archive: { file: KIT_ARCHIVE, size: kitZip.length, sha256: sha256(kitZip) },
        rootDirectory: KIT_PREFIX,
        packages: kitStaged.packages,
        contents: kitEntries.map((entry) => ({
          path: entry.path,
          size: entry.data.length,
          sha256: sha256(entry.data),
          mode: entry.mode.toString(8),
        })),
      },
      offlineTestMarket: {
        name: MARKET_NAME,
        version: KIT_VERSION,
        testOnly: true,
        official: false,
        artifactDirectory: MARKET_ARTIFACTS_DIR,
        catalogDownloadPrefix: "/packages/",
        sequence: sourceInfo.sequence,
        keyIdHex: sourceInfo.keyIdHex,
        catalogSha256: sourceInfo.catalogSha256,
        signatureSha256: sha256(Buffer.from(sourceInfo.signatureText, "utf8")),
        archive: { file: MARKET_ARCHIVE, size: marketZip.length, sha256: sha256(marketZip) },
        rootDirectory: MARKET_PREFIX,
        contents: marketEntries.map((entry) => ({
          path: entry.path,
          size: entry.data.length,
          sha256: sha256(entry.data),
          mode: entry.mode.toString(8),
        })),
      },
      verification: {
        file: "verification.json",
        size: verificationJson.length,
        sha256: sha256(verificationJson),
      },
      documentation: "docs/P24-developer.md",
    };
    const manifestJson = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, "utf8");
    const payloads = new Map([
      [KIT_ARCHIVE, kitZip],
      [MARKET_ARCHIVE, marketZip],
      ["verification.json", verificationJson],
      ["MANIFEST.json", manifestJson],
    ]);
    const sumNames = [...payloads.keys()].sort(comparePaths);
    const sumsText = `${sumNames.map((name) => `${sha256(payloads.get(name))}  ${name}`).join("\n")}\n`;
    const deliverables = [
      ...sumNames.map((name) => ({ name, data: payloads.get(name) })),
      { name: "SHA256SUMS", data: Buffer.from(sumsText, "utf8") },
    ];
    if (options.failBeforeCommit === true) throw new Error("注入失败：提交前停止");
    assertPreviewCatalogCompatible(sourceInfo);

    log("[5/6] 安全替换交付物（保留上一版失败回滚与无关文件）...");
    replaceGeneratedFiles(outRoot, deliverables, {
      ...(options.failAfterReplacements === undefined ? {} : { failAfterReplacements: options.failAfterReplacements }),
    });

    log("[6/6] 回读交付物校验和与清单...");
    const sumsTextRead = readText(path.join(outRoot, "SHA256SUMS"));
    const listed = new Map();
    for (const line of sumsTextRead.trim().split(/\r?\n/u)) {
      const match = /^([0-9a-f]{64})  (.+)$/u.exec(line);
      ensure(match !== null, `SHA256SUMS 行格式非法：${line}`);
      listed.set(match[2], match[1]);
    }
    ensure(listed.size === sumNames.length, "SHA256SUMS 条目数不符");
    for (const [name, digest] of listed) {
      ensure(sha256(fs.readFileSync(path.join(outRoot, name))) === digest, `SHA256SUMS 回读不一致：${name}`);
    }
    const readManifest = readJson(path.join(outRoot, "MANIFEST.json"));
    ensure(readManifest.kit.archive.sha256 === sha256(fs.readFileSync(path.join(outRoot, KIT_ARCHIVE))), "MANIFEST 套件归档摘要不一致");
    ensure(readManifest.offlineTestMarket.archive.sha256 === sha256(fs.readFileSync(path.join(outRoot, MARKET_ARCHIVE))), "MANIFEST 市场归档摘要不一致");
    ensure(readManifest.offlineTestMarket.testOnly === true && readManifest.offlineTestMarket.official === false, "MANIFEST 必须标明测试非正式");
    ensure(readManifest.offlineTestMarket.artifactDirectory === MARKET_ARTIFACTS_DIR, "MANIFEST 必须声明 artifacts/ 离线快照布局");
    ensure(readManifest.verification.sha256 === sha256(fs.readFileSync(path.join(outRoot, "verification.json"))), "MANIFEST 验证报告摘要不一致");

    log("P24d 打包与独立解包验证通过：");
    log(`  输出目录：${outRoot}`);
    log(`  开发套件：${KIT_ARCHIVE}（${kitZip.length} 字节，${kitEntries.length} 个文件）`);
    log(`  离线测试市场：${MARKET_ARCHIVE}（${marketZip.length} 字节，六包位于 artifacts/，均为测试快照）`);
    log(`  模板验证：${verification.kit.templates.map((item) => item.name).join(", ")}${nshInfo === null ? "（nsh 因缺少编译器跳过）" : ""}`);
    return {
      outRoot,
      kit: { file: KIT_ARCHIVE, size: kitZip.length, sha256: sha256(kitZip) },
      market: { file: MARKET_ARCHIVE, size: marketZip.length, sha256: sha256(marketZip) },
      verification: verificationReport,
    };
  } finally {
    fs.rmSync(workRoot, { recursive: true, force: true });
  }
}

/** CLI 入口：只解析帮助/无参数调用，错误统一输出并以非零码退出；不在导入测试时执行打包。 */
function main() {
  const args = process.argv.slice(2);
  if (args.includes("--help") || args.includes("-h")) {
    console.log("用法：node packaging/developer/package.mjs\n生成 dist/developer 下的开发套件、离线测试市场快照、MANIFEST.json、verification.json 与 SHA256SUMS；仅安全替换本脚本生成的文件。");
    return;
  }
  try {
    ensure(args.length === 0, `不支持的命令行参数：${args.join(" ")}`);
    runPackaging({});
  } catch (error) {
    console.error(`P24d 打包失败：${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  }
}

/** 判断当前模块是否被 node 直接执行；被 node --test 导入时只导出函数与常量供回归测试。 */
function isMainModule() {
  const entry = process.argv[1];
  if (entry === undefined) return false;
  try {
    return fs.realpathSync(entry) === fs.realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return path.resolve(entry) === fileURLToPath(import.meta.url);
  }
}

if (isMainModule()) main();
