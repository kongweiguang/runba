#!/usr/bin/env node
// @author kongweiguang
//! P24n 第三方发行许可清单生成器。
//! 为什么这样做：发行物包含 Rust Release 三件、Linux 修改版 gpui-fast-linux、AppImage runtime、
//! Windows 安装器资源、SDK 与六款官方插件；许可证信息必须从锁定依赖和实际产物推导，不能手工
//! 复制历史摘要或推断主仓项目许可证。脚本只读仓库、已安装工具输出与本地缓存，只写
//! packaging/notices 与 dist/notices，输出不含本机绝对路径或用户目录，不构建应用、不联网。
//! 约束：运行时间为只读清单生成；缺少上游许可原文的条目会进入缺口列表，不伪造版权文本。
import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { inflateRawSync, zstdDecompressSync } from "node:zlib";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, "..", "..");
const PLUGINS_ROOT = path.resolve(REPO_ROOT, "..", "runba-plugins");
const DIST_ROOT = path.join(REPO_ROOT, "dist");
const OUT_ROOT = path.join(DIST_ROOT, "notices");
const UPSTREAM_ROOT = path.join(HERE, "upstream");
const TARGETS = [
  { key: "windows-x64", triple: "x86_64-pc-windows-msvc" },
  { key: "windows-arm64", triple: "aarch64-pc-windows-msvc" },
  { key: "linux-x64", triple: "x86_64-unknown-linux-gnu" },
  { key: "linux-arm64", triple: "aarch64-unknown-linux-gnu" },
  { key: "macos-x64", triple: "x86_64-apple-darwin" },
  { key: "macos-arm64", triple: "aarch64-apple-darwin" },
];
const LICENSE_FILE_PATTERN = /^(licen[cs]e|copying|notice|unlicense)/i;
const FORBIDDEN_OUTPUT_PATTERNS = [
  /(?:^|[\s"'`(\[\/=])[A-Za-z]:[\\/]/u,
  /\/Users\//u,
  /\/home\//u,
  /\/mnt\/c\//u,
  /Users\\/u,
  /24052/u,
  /kongweiguang/u,
  /personal-projects/u,
];
const licenseTexts = new Map();

/** 失败即抛错，避免清单带着缺失输入或不可验证状态写出半成品。 */
function ensure(condition, message) {
  if (!condition) throw new Error(message);
}

/** 统一计算 SHA-256 小写十六进制，供所有摘要和去重键复用。 */
function sha256(data) {
  return crypto.createHash("sha256").update(data).digest("hex");
}

/** 读取文本并去除 BOM、统一 LF；许可证原文只规范换行，不改写条款内容。 */
function normalizeText(text) {
  return String(text)
    .replace(/^\uFEFF/u, "")
    .replace(/\r\n?/gu, "\n");
}

/** 读取 UTF-8 文件，所有文本输入走同一解码规则。 */
function readText(file) {
  return normalizeText(fs.readFileSync(file, "utf8"));
}

/** 读取 JSON 并提供逻辑文件名错误上下文，禁用本机绝对路径输出。 */
function readJson(file) {
  try {
    return JSON.parse(readText(file));
  } catch (error) {
    throw new Error(`读取 JSON 失败 ${path.basename(file)}：${error instanceof Error ? error.message : String(error)}`);
  }
}

/** 计算普通文件大小和摘要；拒绝符号链接或目录，确保清单指向实际普通文件。 */
function fileInfo(file) {
  const stat = fs.lstatSync(file);
  ensure(stat.isFile(), `不是普通文件：${path.basename(file)}`);
  const data = fs.readFileSync(file);
  return { size: data.length, sha256: sha256(data) };
}

/** 读取仓库内相对路径资源并返回可写入清单的摘要信息；不存在时返回 null 由缺口记录。 */
function repoResource(logical) {
  const file = path.join(REPO_ROOT, ...logical.split("/"));
  if (!fs.existsSync(file)) return null;
  return { path: logical, ...fileInfo(file) };
}

/** 递归列出目录中的普通文件，返回 POSIX 相对路径，排序保证输出稳定。 */
function listFiles(root) {
  const result = [];
  /** 递归目录并以固定前缀累积 POSIX 相对路径，避免输出依赖系统分隔符。 */
  const visit = (dir, prefix) => {
    if (!fs.existsSync(dir)) return;
    const entries = fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name));
    for (const entry of entries) {
      const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
      const full = path.join(dir, entry.name);
      if (entry.isSymbolicLink()) throw new Error(`发现符号链接，拒绝生成资源清单：${rel}`);
      if (entry.isDirectory()) visit(full, rel);
      else if (entry.isFile()) result.push(rel);
    }
  };
  visit(root, "");
  return result;
}

/** 从许可证文本中抽取常见版权行，保留原文供人工核对；不补写不存在的版权人。 */
function extractCopyrightLines(text) {
  const lines = [];
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (!line || line.length > 240) continue;
    if (/(?:^|\s)(copyright|©)\b/i.test(line) && /(?:\b(?:19|20)\d{2}\b|\(c\)\s*[A-Za-z]|©\s*[A-Za-z]|Copyright\s*\[)/iu.test(line)) {
      if (!lines.includes(line)) lines.push(line);
    }
    if (lines.length >= 24) break;
  }
  return lines;
}

/**
 * 将许可原文登记进去重表并记录版权行；同一文本只落一个 license-texts 文件，
 * 避免数百个 crate 重复拷贝整篇许可证，同时保留每个组件的文本引用。
 */
function addLicenseText(rawText, label) {
  const text = normalizeText(rawText);
  const digest = sha256(Buffer.from(text, "utf8"));
  let record = licenseTexts.get(digest);
  if (!record) {
    record = {
      id: digest.slice(0, 16),
      sha256: digest,
      text,
      labels: new Set(),
      copyrightLines: extractCopyrightLines(text),
    };
    licenseTexts.set(digest, record);
  }
  record.labels.add(label);
  return { id: record.id, sha256: digest, copyrightLines: record.copyrightLines };
}

/** 读取补充的上游快照文件并登记许可文本，同时核对清单记录的大小与摘要。 */
function addSnapshotText(relativeFile, label) {
  const file = path.join(UPSTREAM_ROOT, ...relativeFile.split("/"));
  ensure(fs.existsSync(file), `缺少上游许可快照：${relativeFile}`);
  const text = normalizeText(fs.readFileSync(file, "utf8"));
  return {
    ...addLicenseText(text, label),
    file: relativeFile,
    size: Buffer.byteLength(text, "utf8"),
  };
}

/** 解析 ZIP 中央目录并按需解压条目；只处理本地发行物的小型 ZIP，支持 stored/deflate。 */
function zipEntries(file) {
  const data = fs.readFileSync(file);
  let eocd = -1;
  for (let i = data.length - 22; i >= Math.max(0, data.length - 65557); i--) {
    if (data.readUInt32LE(i) === 0x06054b50) {
      eocd = i;
      break;
    }
  }
  ensure(eocd >= 0, `ZIP 缺少 EOCD：${path.basename(file)}`);
  const total = data.readUInt16LE(eocd + 10);
  const centralOffset = data.readUInt32LE(eocd + 16);
  const entries = [];
  let offset = centralOffset;
  for (let index = 0; index < total; index++) {
    ensure(data.readUInt32LE(offset) === 0x02014b50, "ZIP 中央目录损坏");
    const flags = data.readUInt16LE(offset + 8);
    const method = data.readUInt16LE(offset + 10);
    const compressedSize = data.readUInt32LE(offset + 20);
    const uncompressedSize = data.readUInt32LE(offset + 24);
    const nameLength = data.readUInt16LE(offset + 28);
    const extraLength = data.readUInt16LE(offset + 30);
    const commentLength = data.readUInt16LE(offset + 32);
    const localOffset = data.readUInt32LE(offset + 42);
    const nameBytes = data.subarray(offset + 46, offset + 46 + nameLength);
    const name = nameBytes.toString(flags & 0x0800 ? "utf8" : "utf8");
    offset += 46 + nameLength + extraLength + commentLength;
    ensure(data.readUInt32LE(localOffset) === 0x04034b50, `ZIP 本地头损坏：${name}`);
    const localName = data.readUInt16LE(localOffset + 26);
    const localExtra = data.readUInt16LE(localOffset + 28);
    const start = localOffset + 30 + localName + localExtra;
    const compressed = data.subarray(start, start + compressedSize);
    let content;
    if (method === 0) content = Buffer.from(compressed);
    else if (method === 8) content = inflateRawSync(compressed);
    else throw new Error(`不支持的 ZIP 压缩方法 ${method}：${name}`);
    ensure(content.length === uncompressedSize, `ZIP 条目大小不符：${name}`);
    entries.push({ name, size: content.length, sha256: sha256(content), data: content });
  }
  return entries;
}

/** 解析 ustar/PAX 简单 tar 流，读取 DEB data/control 成员；用于核对实际分发文件清单。 */
function tarEntries(buffer) {
  const entries = [];
  let offset = 0;
  let pendingName = null;
  let pendingPax = {};
  while (offset + 512 <= buffer.length) {
    const header = buffer.subarray(offset, offset + 512);
    if (header.every((byte) => byte === 0)) break;
    const rawName = header.subarray(0, 100).toString("utf8").replace(/\0.*$/u, "");
    const prefix = header.subarray(345, 500).toString("utf8").replace(/\0.*$/u, "");
    let name = prefix ? `${prefix}/${rawName}` : rawName;
    const sizeText = header.subarray(124, 136).toString("ascii").replace(/\0.*$/u, "").trim();
    const size = sizeText ? parseInt(sizeText, 8) : 0;
    const type = String.fromCharCode(header[156] || 48);
    const linkName = header.subarray(157, 257).toString("utf8").replace(/\0.*$/u, "");
    const modeText = header.subarray(100, 108).toString("ascii").replace(/\0.*$/u, "").trim();
    const mode = modeText ? parseInt(modeText, 8) : 0;
    offset += 512;
    const content = buffer.subarray(offset, offset + size);
    offset += Math.ceil(size / 512) * 512;
    if (type === "L") {
      pendingName = content.toString("utf8").replace(/\0.*$/u, "");
      continue;
    }
    if (type === "x" || type === "g") {
      const text = content.toString("utf8");
      for (const line of text.split("\n")) {
        const match = /^(\d+) ([^=]+)=(.*)$/u.exec(line);
        if (match) pendingPax[match[2]] = match[3];
      }
      continue;
    }
    if (pendingName) name = pendingName;
    if (pendingPax.path) name = pendingPax.path;
    pendingName = null;
    pendingPax = {};
    name = name.replace(/^\.\//u, "");
    entries.push({
      name,
      type,
      mode,
      size,
      linkName: type === "2" ? linkName.replace(/^\.\//u, "") : undefined,
      sha256: type === "0" || type === "\0" ? sha256(content) : undefined,
    });
  }
  return entries;
}

/** 从无压缩 tar 流读取指定普通文件内容；仅用于 DEB control 成员，避免把整个包展开进内存。 */
function readTarMember(buffer, acceptedNames) {
  let offset = 0;
  while (offset + 512 <= buffer.length) {
    const header = buffer.subarray(offset, offset + 512);
    if (header.every((byte) => byte === 0)) break;
    const rawName = header.subarray(0, 100).toString("utf8").replace(/\0.*$/u, "");
    const size = parseInt(header.subarray(124, 136).toString("ascii").replace(/\0.*$/u, "").trim() || "0", 8);
    offset += 512;
    const content = buffer.subarray(offset, offset + size);
    offset += Math.ceil(size / 512) * 512;
    const normalized = rawName.replace(/^\.\//u, "");
    if (acceptedNames.includes(normalized)) return content.toString("utf8");
  }
  return null;
}

/** 解析 ar 归档中的 DEB，核对 control 字段与实际 data 文件布局，不执行维护脚本。 */
function debDetails(file) {
  const data = fs.readFileSync(file);
  ensure(data.subarray(0, 8).toString("ascii") === "!<arch>\n", "不是 ar/DEB 归档");
  const members = new Map();
  let offset = 8;
  while (offset + 60 <= data.length) {
    const header = data.subarray(offset, offset + 60);
    offset += 60;
    const name = header.subarray(0, 16).toString("ascii").trim().replace(/\/$/u, "");
    const size = parseInt(header.subarray(48, 58).toString("ascii").trim(), 10);
    const content = data.subarray(offset, offset + size);
    offset += size + (size % 2);
    members.set(name, content);
  }
  ensure(members.has("control.tar.zst") && members.has("data.tar.zst"), "DEB 缺少 zstd 归档");
  const controlArchive = zstdDecompressSync(members.get("control.tar.zst"));
  const controlText = readTarMember(controlArchive, ["control"]) || "";
  const dataArchive = zstdDecompressSync(members.get("data.tar.zst"));
  const dataEntries = tarEntries(dataArchive);
  const payload = dataEntries
    .filter((entry) => entry.name && entry.type !== "5")
    .map((entry) => ({
      path: entry.name,
      type: entry.type === "2" ? "symlink" : "file",
      mode: entry.mode.toString(8),
      size: entry.size,
      sha256: entry.sha256 ?? null,
      linkTarget: entry.linkName ?? null,
    }))
    .sort((a, b) => a.path.localeCompare(b.path));
  const controlFields = {};
  let lastField = null;
  for (const line of controlText.split("\n")) {
    const match = /^([A-Za-z-]+):\s*(.*)$/u.exec(line);
    if (match) {
      lastField = match[1];
      if (!(lastField in controlFields)) controlFields[lastField] = match[2].trim();
    } else if (lastField && /^\s+/u.test(line) && controlFields[lastField]) {
      controlFields[lastField] += ` ${line.trim()}`;
    }
  }
  return { controlFields, payload };
}

/** 解析 Cargo.lock 的 name/version/checksum 三元组，用于 metadata 未带 checksum 时补齐。 */
function parseLockChecksums(text) {
  const result = new Map();
  const blocks = text.split("[[package]]").slice(1);
  for (const block of blocks) {
    const name = /^name = "([^"]+)"/mu.exec(block)?.[1];
    const version = /^version = "([^"]+)"/mu.exec(block)?.[1];
    const checksum = /^checksum = "([0-9a-f]{64})"/mu.exec(block)?.[1];
    if (name && version && checksum) result.set(`${name}@${version}`, checksum);
  }
  return result;
}

/** 在 Cargo 缓存中查找同名原始 crate，用于核对本地 vendor 的实际差异；找不到不报错。 */
function findOriginalCrateDir(name, version) {
  const home = process.env.CARGO_HOME || path.join(process.env.USERPROFILE || "", ".cargo");
  const srcRoot = path.join(home, "registry", "src");
  if (!fs.existsSync(srcRoot)) return null;
  for (const registry of fs.readdirSync(srcRoot)) {
    const candidate = path.join(srcRoot, registry, `${name}-${version}`);
    if (fs.existsSync(candidate)) return candidate;
  }
  return null;
}

/** 比较 vendor 目录与本地缓存原 crate，输出变更文件的逻辑名称；缓存缺失时回退到补丁文件。 */
function vendorChangedFiles(vendorDir, upstreamDir, patchFile) {
  const changed = new Set();
  if (upstreamDir && fs.existsSync(upstreamDir)) {
    const vendorFiles = listFiles(vendorDir).filter((file) => !file.startsWith(".cargo") && file !== "Cargo.lock");
    const upstreamFiles = listFiles(upstreamDir).filter((file) => file !== ".cargo-ok" && file !== "Cargo.lock");
    for (const file of vendorFiles) {
      const left = fs.readFileSync(path.join(vendorDir, ...file.split("/")));
      const rightPath = path.join(upstreamDir, ...file.split("/"));
      if (!fs.existsSync(rightPath) || !left.equals(fs.readFileSync(rightPath))) changed.add(file);
    }
    for (const file of upstreamFiles) {
      if (!fs.existsSync(path.join(vendorDir, ...file.split("/")))) changed.add(file);
    }
  }
  if (!changed.size && fs.existsSync(patchFile)) {
    for (const line of fs.readFileSync(patchFile, "utf8").split("\n")) {
      const match = /^\+\+\+ b\/(.+)$/u.exec(line.trim());
      if (match) changed.add(match[1]);
    }
  }
  return [...changed].sort();
}

/** 生成 Rust Release 三件六目标锁定依赖清单，并关联本地修改 vendor 与许可文本。 */
function cargoInventory(upstream) {
  const metadata = JSON.parse(
    execFileSync("cargo", ["metadata", "--format-version", "1", "--locked", "--offline"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
    }),
  );
  const lockChecksums = parseLockChecksums(readText(path.join(REPO_ROOT, "Cargo.lock")));
  const packages = metadata.packages.map((pkg) => {
    const manifestRel = path.relative(REPO_ROOT, pkg.manifest_path).replace(/\\/gu, "/");
    let kind = "registry";
    if (pkg.source === null) kind = manifestRel.startsWith("tests/platform/linux/vendor/") ? "vendored" : "workspace";
    return { ...pkg, manifestRel, kind };
  });
  const byKey = new Map();
  for (const pkg of packages) {
    const key = `${pkg.name}@${pkg.version}`;
    if (!byKey.has(key)) byKey.set(key, []);
    byKey.get(key).push(pkg);
  }
  const union = new Map();
  const workspace = new Map();
  for (const target of TARGETS) {
    const output = execFileSync(
      "cargo",
      [
        "tree", "--locked", "--offline", "--target", target.triple,
        "-p", "runba-desktop", "-p", "runba-plugin-host", "-p", "runba-script-runtime",
        "-e", "normal,build", "--prefix", "none", "--format", "{p}",
      ],
      { cwd: REPO_ROOT, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 },
    );
    const seen = new Set();
    for (const line of output.split(/\r?\n/u)) {
      const match = /^(.+?) v(\S+)/u.exec(line);
      if (!match) continue;
      const key = `${match[1]}@${match[2]}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const candidates = byKey.get(key) || [];
      const local = candidates.find((pkg) => pkg.kind !== "registry");
      const pkg = local || candidates.find((pkg) => pkg.source?.includes("crates.io"));
      if (!pkg) continue;
      if (pkg.kind === "workspace") {
        if (!workspace.has(key)) workspace.set(key, { name: pkg.name, version: pkg.version, targets: [] });
        workspace.get(key).targets.push(target.key);
        continue;
      }
      if (!union.has(key)) union.set(key, { pkg, targets: [] });
      union.get(key).targets.push(target.key);
    }
  }

  const supplementalMap = new Map();
  for (const entry of upstream.manifest.crates || []) {
    if (entry.crate) {
      supplementalMap.set(entry.crate, entry);
    } else if (Array.isArray(entry.crates)) {
      // 兼容旧版按仓库分组的快照清单；当前 manifest 以锁定 crate 的 commit 为键。
      for (const crate of entry.crates) {
        supplementalMap.set(crate, {
          ...entry,
          crate,
          files: entry.files.map((file) => ({ ...file, file: file.file.startsWith("crates/") ? file.file : `crates/${file.file}` })),
        });
      }
    }
  }
  const vendorPatchRel = "tests/platform/linux/vendor/P23l3-gpui-fast-linux-wl_seat.patch";
  const vendorPatchFile = path.join(REPO_ROOT, ...vendorPatchRel.split("/"));
  const vendorReadme = path.join(REPO_ROOT, "tests", "platform", "linux", "vendor", "README-P23l3.md");
  const vendorUpstreamChecksum = fs.existsSync(vendorReadme)
    ? (/校验值[\s\S]{0,80}?([0-9a-f]{64})/u.exec(readText(vendorReadme))?.[1] ?? null)
    : null;

  const entries = [];
  const firstParty = [...workspace.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([key, item]) => {
    const pkg = byKey.get(key).find((candidate) => candidate.kind === "workspace");
    return {
      name: item.name,
      version: item.version,
      targets: TARGETS.filter((t) => item.targets.includes(t.key)).map((t) => t.key),
      licenseField: pkg?.license ?? null,
      licenseFileField: pkg?.license_file ?? null,
      source: pkg?.manifestRel ?? null,
    };
  });

  for (const [key, item] of [...union.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    const { pkg, targets } = item;
    const licenseFiles = [];
    const textIds = new Set();
    const copyrights = new Set();
    let originSummary = "crate-tarball";
    let snapshotMeta = null;
    if (pkg.kind === "vendored") {
      const vendorDir = path.dirname(pkg.manifest_path);
      for (const name of fs.readdirSync(vendorDir).filter((file) => LICENSE_FILE_PATTERN.test(file)).sort()) {
        const filePath = path.join(vendorDir, name);
        if (!fs.lstatSync(filePath).isFile()) continue;
        const raw = fs.readFileSync(filePath, "utf8");
        const added = addLicenseText(raw, `${key}:${name}`);
        textIds.add(added.id);
        for (const line of added.copyrightLines) copyrights.add(line);
        licenseFiles.push({ name, origin: "vendored", textId: added.id, textSha256: added.sha256 });
      }
      originSummary = "vendored";
    } else {
      const crateDir = path.dirname(pkg.manifest_path);
      for (const name of fs.readdirSync(crateDir).filter((file) => LICENSE_FILE_PATTERN.test(file)).sort()) {
        const filePath = path.join(crateDir, name);
        if (!fs.lstatSync(filePath).isFile()) continue;
        const raw = fs.readFileSync(filePath, "utf8");
        const added = addLicenseText(raw, `${key}:${name}`);
        textIds.add(added.id);
        for (const line of added.copyrightLines) copyrights.add(line);
        licenseFiles.push({ name, origin: "crate-tarball", textId: added.id, textSha256: added.sha256 });
      }
    }
    if (!licenseFiles.length) {
      const snapshot = supplementalMap.get(key);
      if (snapshot) {
        const verifiedFiles = [];
        for (const file of snapshot.files) {
          const relativeFile = file.file.replace(/^upstream\//u, "");
          const absolute = path.join(UPSTREAM_ROOT, ...relativeFile.split("/"));
          ensure(fs.existsSync(absolute), `缺少上游许可快照：${relativeFile}`);
          const snapshotText = normalizeText(fs.readFileSync(absolute, "utf8"));
          const snapshotSha = sha256(Buffer.from(snapshotText, "utf8"));
          ensure(!file.sha256 || snapshotSha === file.sha256, `上游许可快照摘要不符：${key}:${file.name}`);
          const added = addSnapshotText(relativeFile, `${key}:${file.name}`);
          textIds.add(added.id);
          for (const line of added.copyrightLines) copyrights.add(line);
          const origin = file.origin === "official-standard-license-text"
            ? "official-standard-license-text"
            : file.origin === "upstream-default-branch-head"
              ? "upstream-default-branch-head"
              : "upstream-commit-snapshot";
          licenseFiles.push({
            name: file.name,
            origin,
            role: file.origin === "upstream-commit" && file.name.startsWith("LICENSE") ? "upstream-license" : "snapshot-text",
            url: file.url ?? null,
            snapshotFile: relativeFile,
            sha256: snapshotSha,
            textId: added.id,
            textSha256: added.sha256,
            matchesDefaultBranchSnapshot: file.matchesDefaultBranchSnapshot ?? null,
          });
          verifiedFiles.push({
            name: file.name,
            origin: file.origin ?? null,
            url: file.url ?? null,
            snapshotFile: relativeFile,
            sha256: snapshotSha,
            size: Buffer.byteLength(snapshotText, "utf8"),
            matchesDefaultBranchSnapshot: file.matchesDefaultBranchSnapshot ?? null,
          });
        }
        if (licenseFiles.length) {
          snapshotMeta = {
            repository: snapshot.repository || null,
            commit: snapshot.commit || null,
            requestedCommit: snapshot.requestedCommit || null,
            pathInVcs: snapshot.pathInVcs || null,
            verification: snapshot.verification || "upstream-snapshot",
            verifiedOn: snapshot.verifiedOn || null,
            sourceMetadata: snapshot.sourceMetadata || null,
            notes: snapshot.notes || null,
            upstreamReadme: snapshot.upstreamReadme || null,
            upstreamFetchAttempts: snapshot.upstreamFetchAttempts || null,
            files: verifiedFiles,
          };
          originSummary = snapshot.verification === "exact-commit" ? "upstream-commit-snapshot" : "upstream-source-snapshot";
        }
      }
    }
    const entry = {
      name: pkg.name,
      version: pkg.version,
      license: pkg.license ?? null,
      licenseSource: pkg.license_file ? `license-file:${pkg.license_file}` : "Cargo.toml license expression",
      source: pkg.kind === "vendored"
        ? "local patch tests/platform/linux/vendor/gpui-fast-linux (upstream https://github.com/longbridge/gpui-fast)"
        : pkg.source?.includes("crates.io") ? "crates.io registry (locked Cargo.lock)" : String(pkg.source || "unknown"),
      checksum: pkg.checksum || lockChecksums.get(key) || null,
      repository: pkg.repository || snapshotMeta?.repository || null,
      targets: TARGETS.filter((t) => targets.includes(t.key)).map((t) => t.key),
      licenseFiles,
      licenseTextIds: [...textIds].sort(),
      copyrightLines: [...copyrights].sort(),
      licenseTextOrigin: originSummary,
      modified: pkg.kind === "vendored",
    };
    if (snapshotMeta) entry.upstreamSnapshot = snapshotMeta;
    if (pkg.kind === "vendored") {
      const vendorDir = path.dirname(pkg.manifest_path);
      const upstreamDir = findOriginalCrateDir(pkg.name, pkg.version);
      entry.upstreamChecksum = vendorUpstreamChecksum;
      entry.patch = fs.existsSync(vendorPatchFile)
        ? { path: vendorPatchRel, ...fileInfo(vendorPatchFile) }
        : null;
      entry.changedFiles = vendorChangedFiles(vendorDir, upstreamDir, vendorPatchFile);
      entry.modificationNotice = "tests/platform/linux/vendor/README-P23l3.md";
      entry.modificationSummary = "仅将 Wayland wl_seat 由必选改为可选以支持无 seat 合成器；其他平台不编译该 crate。";
    }
    entries.push(entry);
  }
  const expressions = new Map();
  for (const entry of entries) {
    const expr = entry.license || "(missing)";
    expressions.set(expr, (expressions.get(expr) || 0) + 1);
  }
  return {
    scope: "cargo tree --locked --offline -e normal,build，三件 runba-desktop/runba-plugin-host/runba-script-runtime，六目标并集；dev/可选且未启用依赖不在分发树内",
    metadataPackages: metadata.packages.length,
    targets: TARGETS,
    thirdPartyCount: entries.length,
    firstParty,
    entries,
    expressionCounts: [...expressions.entries()].sort((a, b) => b[1] - a[1]).map(([expression, count]) => ({ expression, count })),
    specialReview: entries
      .filter((entry) => /(?:MPL|GPL|LGPL|AGPL|BSL|CDLA|Unicode|CC0|SSPL|OpenSSL|Zlib|LLVM|0BSD|ISC|Unlicense|MIT-0)/iu.test(entry.license || ""))
      .map((entry) => ({ name: entry.name, version: entry.version, license: entry.license })),
  };
}

/** 建立包装程序与运行期实际资源清单，区分项目原创、第三方分发物和仅构建工具。 */
function packagingInventory(upstream, dist, kitEntries, marketEntries) {
  const resources = [];
  /** 为单文件资源补充普通文件摘要；缺失时保留标记供缺口核对。 */
  const add = (item) => {
    if (item.file) {
      const info = repoResource(item.file);
      if (info) item = { ...item, ...info };
      else item = { ...item, missing: true };
    }
    resources.push(item);
  };
  /** 将一组逻辑文件路径批量登记为资源组，保留每个文件的原始摘要。 */
  const addList = (id, files, extra) => add({
    id,
    files: files.map((logical) => {
      const info = repoResource(logical);
      return info ? { name: logical, ...info } : { name: logical, missing: true };
    }),
    ...extra,
  });

  add({
    id: "windows-installer-definition",
    file: "packaging/windows/runba.iss",
    classification: "project",
    role: "Inno Setup 6.7 安装脚本；[Languages] 使用 Default.isl 与 ChineseSimplified.isl；[Files] 仅三件 exe、README、Icon 与模式证明",
    distributedIn: "Runba-*-windows-*-setup.exe（编译进安装器）",
    license: "主仓项目许可未声明；文件头仅 @author",
  });
  addList(
    "windows-app-assets",
    [
      "packaging/windows/runba.ico",
      "crates/desktop/resources/windows/runba.ico",
      "packaging/windows/wizard-large.bmp",
      "packaging/windows/wizard-small.bmp",
    ],
    {
      classification: "project-generated",
      role: "图标与安装向导位图；make-assets.ps1 使用 System.Drawing 离线绘制原始几何，向导图栅格化系统字体文本",
      distributedIn: "setup.exe / 安装后的 Runba.ico / 嵌入 runba.exe 图标",
      evidence: "packaging/windows/make-assets.ps1；crates/desktop/build.rs 与 runba.rc",
      license: "仓库未提供单独资产许可文件；项目级许可未声明",
      fontNote: "make-assets.ps1 引用 Segoe UI、Microsoft YaHei UI 系统字体；未分发字体文件",
    },
  );
  add({
    id: "windows-chinese-language-file",
    file: "packaging/windows/ChineseSimplified.isl",
    classification: "project?（来源与许可未声明）",
    role: "Inno Setup 6.5+ 简体中文消息（296 键完整翻译，随 setup 编译）",
    distributedIn: "setup.exe 中文界面消息",
    evidence: "文件头仅 @author 署名与翻译说明",
    license: "未找到许可证声明或上游翻译来源记录",
  });
  addList(
    "windows-installer-payload-texts",
    ["packaging/windows/files/README.txt", "packaging/windows/files/install-mode-installed.txt"],
    {
      classification: "project",
      role: "安装/便携说明与真实安装模式证明模板",
      distributedIn: "setup.exe 安装的 README.txt / .runba-install-mode；README.txt 同时进入便携 ZIP",
      license: "主仓项目许可未声明",
    },
  );
  addList(
    "windows-build-tools",
    ["packaging/windows/make-assets.ps1", "packaging/windows/package.ps1", "packaging/windows/signing-gate.ps1"],
    {
      classification: "build-tool",
      role: "资源生成、打包与签名门禁脚本",
      distributedIn: "不随发行包分发",
      license: "主仓项目许可未声明",
    },
  );
  addList(
    "desktop-windows-resources",
    [
      "crates/desktop/resources/windows/runba.manifest.xml",
      "crates/desktop/resources/windows/runba.rc",
      "crates/desktop/resources/windows/runba.ico",
    ],
    {
      classification: "project",
      role: "Windows VERSIONINFO/ICON/Common Controls v6 清单嵌入资源",
      distributedIn: "嵌入 runba.exe",
      license: "主仓项目许可未声明",
    },
  );
  const launcherIcons = listFiles(path.join(REPO_ROOT, "crates", "launcher-view", "assets", "icons"));
  add({
    id: "launcher-embedded-icons",
    classification: "project-original（按源码头注释）",
    role: `${launcherIcons.length} 个界面/应用占位 PNG 与空态插画，经 include_bytes! 编入 runba`,
    files: launcherIcons.map((name) => {
      const info = repoResource(`crates/launcher-view/assets/icons/${name}`);
      return { name, ...info };
    }),
    distributedIn: "嵌入 runba（三端二进制）",
    evidence: "crates/launcher-view/src/icons.rs；crates/launcher-view/tools/render_icons.mjs；design/assets/icons.js 声明原创示意",
    license: "未提供单独资产许可；项目级许可未声明",
  });

  add({
    id: "inno-setup",
    classification: "third-party",
    component: "Inno Setup 6",
    version: "6.7（runba.iss 头与 P24-windows 文档；安装的 license.txt 版权 1997-2026 Jordan Russell / 2000-2026 Martijn Laan）",
    role: "安装器引擎与默认英文消息 Default.isl 编译进 setup.exe；编译器与 extra DLL 不单独分发",
    distributedIn: "Runba-*-windows-*-setup.exe（编译产物）",
    license: "Inno Setup License（license.txt 快照）",
    source: "安装的 Inno Setup 6 license.txt；文件版本字段为 0.0.0.0，需在发版 runner 复核精确版本",
    evidence: `默认英文消息 Default.isl sha256=${upstream.manifest.packaging?.find((item) => item.component === "Inno Setup 6")?.defaultIsl?.sha256 ?? "未记录"}（编译器数据文件，未单独分发）`,
    licenseTextIds: upstream.runtimeById?.["inno-setup"]?.textIds ?? upstream.innoTextIds,
  });

  add({
    id: "linux-installer-assets",
    file: "packaging/linux/runba.desktop",
    classification: "project",
    role: "Linux 桌面入口；AppImage 根与 DEB /usr/share/applications 分发",
    distributedIn: "AppImage 与 DEB",
    license: "主仓项目许可未声明",
  });
  addList(
    "linux-launcher-scripts",
    [
      "packaging/linux/AppRun",
      "packaging/linux/deb/postinst",
      "packaging/linux/deb/postrm",
      "packaging/linux/runba.svg",
    ],
    {
      classification: "project",
      role: "AppImage 入口、DEB 维护脚本与原创 SVG 源",
      distributedIn: "AppRun/postinst/postrm 随 Linux 包；runba.svg 不随包分发（package.sh 未安装 svg）",
      license: "主仓项目许可未声明",
      evidence: "packaging/linux/package.sh 安装列表；runba.svg 注释称几何取自 P02 原创品牌标记",
    },
  );
  const linuxIconFiles = [16, 32, 48, 64, 128, 256, 512].map((size) => `packaging/linux/icons/runba-${size}.png`);
  addList("linux-icons", linuxIconFiles, {
    classification: "project-original（按源码头注释）",
    role: "7 档 hicolor PNG 图标；同时作为 macOS AppIcon.icns 只读派生源",
    distributedIn: "AppImage 与 DEB；macOS 由脚本派生 AppIcon.icns（本地无实际 DMG）",
    evidence: "packaging/linux/package.sh；packaging/macos/package.sh；runba.svg 注释",
    license: "未提供单独资产许可；项目级许可未声明",
  });
  addList(
    "linux-build-tools",
    ["packaging/linux/fetch-appimagetool.sh", "packaging/linux/package.sh", "packaging/linux/publish-release.sh"],
    {
      classification: "build-tool",
      role: "AppImage/DEB 打包与固定摘要工具获取脚本；appimagetool 仅构建期使用，不进入最终 AppImage",
      distributedIn: "不随发行包分发（type2-runtime 前缀除外，单独列为运行时组件）",
      license: "主仓项目许可未声明",
      evidence: `appimagetool 固定摘要与 type2-runtime 摘要来自 fetch-appimagetool.sh；见 dist/linux-x64 实际产物`,
    },
  );
  const runtimeEntries = (upstream.manifest.runtime || []).map((entry) => {
    const added = addLicenseText(
      fs.readFileSync(path.join(UPSTREAM_ROOT, ...entry.file.split("/")), "utf8"),
      `runtime:${entry.component}`,
    );
    return {
      component: entry.component,
      version: entry.version,
      license: entry.license,
      source: entry.url || entry.source,
      note: entry.note,
      snapshotFile: `packaging/notices/upstream/${entry.file}`,
      licenseTextIds: [added.id],
      distributedIn: "Linux AppImage x64 的 ELF 运行时前缀（除 .digest_md5 16 字节外与缓存 type2-runtime 一致）；arm64 仅配置固定摘要，未下载实测",
    };
  });
  add({
    id: "appimage-runtime-components",
    classification: "third-party",
    role: "AppImage type2-runtime 静态内置组件",
    components: runtimeEntries,
    distributedIn: "Runba-*-linux-*.AppImage",
    license: "见各组件快照；运行内嵌 notice 引用全部上游许可 URL 与源码获取地址",
    evidence: "runtime 内嵌 Notice 文本（strings 提取）；packaging/linux/fetch-appimagetool.sh 固定 runtime SHA-256；见 docs/P24-linux.md",
  });

  add({
    id: "macos-app-resources",
    classification: "project-generated",
    files: [
      repoResource("packaging/macos/Info.plist.in"),
      repoResource("packaging/macos/package.sh"),
    ].filter(Boolean),
    role: "Runba.app 模板、最小布局与由 Linux 原创 PNG 派生 AppIcon.icns 的脚本；Resources 仅 AppIcon.icns，无外置字体/模板/插件",
    distributedIn: "计划分发于 DMG（本地 dist 无 macOS 实际产物；未生成真实 AppIcon.icns）",
    evidence: "packaging/macos/package.sh 白名单与资源派生逻辑；docs/P24-macos.md",
    license: "主仓项目许可未声明",
  });
  addList(
    "developer-build-scripts",
    ["packaging/developer/package.mjs", "packaging/developer/kit-files/README.md", "packaging/developer/market-files/README.md"],
    {
      classification: "project",
      role: "开发套件与离线测试市场构建脚本/模板说明",
      distributedIn: "package.mjs 不分发；README 说明随对应 ZIP 分发",
      license: "主仓项目许可未声明",
    },
  );
  const kitIcons = kitEntries.filter((entry) => /\.(png|ico|svg)$/iu.test(entry.name));
  add({
    id: "developer-kit-icons",
    classification: "unclear（模板/示例图标来源未声明）",
    role: `${kitIcons.length} 个套件模板/示例图标`,
    files: kitIcons.map((entry) => ({ name: entry.name, size: entry.size, sha256: entry.sha256 })),
    distributedIn: "dist/developer/runba-developer-kit-0.1.0.zip",
    license: "未找到单独图标许可或来源声明",
  });
  const marketEntriesInfo = marketEntries.map((entry) => ({ name: entry.name, size: entry.size, sha256: entry.sha256 }));
  add({
    id: "developer-offline-market-assets",
    classification: "project + official plugin packages",
    role: "离线测试市场 ZIP 内 catalog.json、catalog.json.minisig、public-key.txt（公开测试密钥）、expected.json、README.md、test-market.json 与六包",
    files: marketEntriesInfo,
    distributedIn: "dist/developer/runba-offline-test-market-0.1.0.zip",
    license: "测试签名/目录由项目生成；六包许可见插件章节；主仓项目许可未声明",
  });
  return { resources };
}

/** 生成 SDK 包与开发套件/离线市场清单，记录实际 ZIP 条目而非仅凭源码声明。 */
function sdkInventory(upstream, kitEntries, marketEntries, dist) {
  const lock = readJson(path.join(REPO_ROOT, "sdk", "package-lock.json"));
  const npmDeps = [];
  for (const [key, value] of Object.entries(lock.packages || {})) {
    if (!key) continue;
    const name = key.replace(/^node_modules\//u, "");
    const snapshot = (upstream.manifest.sdk || []).find((item) => item.package === `${name}@${value.version}`);
    const added = snapshot
      ? addSnapshotText(snapshot.file, `sdk-dev:${name}@${value.version}`)
      : null;
    npmDeps.push({
      name,
      version: value.version,
      license: value.license ?? null,
      resolved: value.resolved ?? null,
      integrity: value.integrity ?? null,
      dev: Boolean(value.dev),
      distributedInDeveloperKit: false,
      licenseTextIds: added ? [added.id] : [],
      provenance: snapshot?.note ?? "未找到许可文本快照",
    });
  }
  const packageDefs = [
    ["@runba/contracts", "sdk/package.json", ["sdk/package.json", "sdk/dist/", "sdk/schema/", "sdk/data/"]],
    ["@runba/sdk", "sdk/packages/sdk/package.json", ["sdk/packages/sdk/"]],
    ["@runba/ui", "sdk/packages/ui/package.json", ["sdk/packages/ui/"]],
    ["@runba/cli", "sdk/packages/cli/package.json", ["sdk/packages/cli/"]],
    ["create-runba-plugin", "sdk/packages/create-runba-plugin/package.json", ["sdk/packages/create-runba-plugin/"]],
  ];
  const kitPrefix = "runba-developer-kit-0.1.0/";
  const packages = packageDefs.map(([name, manifestFile, prefixes]) => {
    const pkg = readJson(path.join(REPO_ROOT, ...manifestFile.split("/")));
    const prefixList = prefixes.map((prefix) => `${kitPrefix}${prefix}`);
    const files = kitEntries.filter((entry) => prefixList.some((prefix) => entry.name === prefix || entry.name.startsWith(prefix)));
    return {
      name,
      version: pkg.version,
      licenseField: pkg.license ?? null,
      source: manifestFile,
      filesInDeveloperKit: files.length,
      bytesInDeveloperKit: files.reduce((total, entry) => total + entry.size, 0),
    };
  });
  const kitEntryNames = kitEntries.map((entry) => entry.name);
  const marketMetadataEntry = marketEntries.find((entry) => entry.name.endsWith("/test-market.json"));
  const marketMetadata = marketMetadataEntry ? JSON.parse(marketMetadataEntry.data.toString("utf8")) : null;
  return {
    declaredProjectLicense: null,
    packages,
    npmDevDependencies: npmDeps,
    developerKit: {
      archive: "dist/developer/runba-developer-kit-0.1.0.zip",
      sha256: dist.files.find((f) => f.name === "runba-developer-kit-0.1.0.zip")?.sha256 ?? null,
      entries: kitEntries.length,
      nodeModulesEntries: kitEntryNames.filter((name) => /(^|\/)node_modules(\/|$)/u.test(name)),
      licenseEntries: kitEntryNames.filter((name) => /(^|\/)(licen[cs]e|copying|notice)(\.|$)/iu.test(name)),
      packages,
      templates: ["action", "script", "nsh"],
      examples: ["note-panel", "quick-links", "word-count"],
    },
    offlineTestMarket: {
      archive: "dist/developer/runba-offline-test-market-0.1.0.zip",
      sha256: dist.files.find((f) => f.name === "runba-offline-test-market-0.1.0.zip")?.sha256 ?? null,
      entries: marketEntries.length,
      metadata: marketMetadata
        ? {
            testOnly: marketMetadata.testOnly,
            official: marketMetadata.official,
            artifactDirectory: marketMetadata.artifactDirectory,
            catalogDownloadPrefix: marketMetadata.catalogDownloadPrefix,
            sequence: marketMetadata.sequence,
          }
        : null,
      artifacts: marketEntries
        .filter((entry) => entry.name.endsWith(".runba"))
        .map((entry) => ({ name: entry.name, size: entry.size, sha256: entry.sha256 })),
    },
  };
}

/** 生成六款官方插件包清单：读取真实 .runba 条目与清单字段，并记录外部 NSH 依赖和许可缺口。 */
function pluginsInventory(marketEntries) {
  const artifactsDir = path.join(PLUGINS_ROOT, "dist", "artifacts");
  const pluginDirs = path.join(PLUGINS_ROOT, "plugins");
  const folderById = new Map();
  const packageByFolder = new Map();
  if (fs.existsSync(pluginDirs)) {
    for (const folder of fs.readdirSync(pluginDirs, { withFileTypes: true })) {
      if (!folder.isDirectory()) continue;
      const pluginJsonPath = path.join(pluginDirs, folder.name, "plugin.json");
      const packageJsonPath = path.join(pluginDirs, folder.name, "package.json");
      if (fs.existsSync(pluginJsonPath)) {
        const manifest = readJson(pluginJsonPath);
        folderById.set(manifest.id, folder.name);
      }
      if (fs.existsSync(packageJsonPath)) {
        const pkg = readJson(packageJsonPath);
        packageByFolder.set(folder.name, {
          licenseField: pkg.license ?? null,
          dependencyNames: Object.keys(pkg.dependencies || {}).sort(),
        });
      }
    }
  }
  const artifacts = [];
  if (fs.existsSync(artifactsDir)) {
    for (const name of fs.readdirSync(artifactsDir).filter((file) => file.endsWith(".runba")).sort()) {
      const file = path.join(artifactsDir, name);
      const entries = zipEntries(file);
      const manifestEntry = entries.find((entry) => entry.name === "plugin.json");
      ensure(manifestEntry, `插件包缺少 plugin.json：${name}`);
      const manifest = JSON.parse(manifestEntry.data.toString("utf8"));
      const folder = folderById.get(manifest.id);
      const pkgMeta = folder ? packageByFolder.get(folder) : null;
      const members = entries.map((entry) => ({ name: entry.name, size: entry.size, sha256: entry.sha256 }));
      const licenseFilesInside = entries
        .filter((entry) => /(^|\/)(licen[cs]e|copying|notice)(\.|$)/iu.test(entry.name))
        .map((entry) => entry.name);
      const jsEntries = entries.filter((entry) => entry.name.startsWith("dist/") && entry.name.endsWith(".js"));
      const jsText = jsEntries.map((entry) => entry.data.toString("utf8")).join("\n");
      const externalNshImports = [...new Set([...jsText.matchAll(/from\s+["'](nsh(?::[^"']*|\/[^"']*)?)["']/gu)].map((m) => m[1]))].sort();
      const bundledNonRunba = [...new Set([...jsText.matchAll(/["'](pkg:[^"']+)["']/gu)].map((m) => m[1]))]
        .filter((id) => !id.startsWith("pkg:@runba/"))
        .sort();
      const info = fileInfo(file);
      artifacts.push({
        id: manifest.id,
        name: manifest.name,
        version: manifest.version,
        authorField: manifest.author ?? null,
        manifestLicenseField: manifest.license ?? null,
        runtime: manifest.runtime ?? null,
        schemaVersion: manifest.schemaVersion ?? null,
        apiVersion: manifest.apiVersion ?? null,
        entry: manifest.entry ?? null,
        instantEntry: manifest.instantEntry ?? null,
        sourceLogical: `code/runba-plugins/dist/artifacts/${name}`,
        size: info.size,
        sha256: info.sha256,
        packageJson: pkgMeta
          ? { licenseField: pkgMeta.licenseField, dependencyNames: pkgMeta.dependencyNames }
          : null,
        members,
        licenseFilesInside,
        externalRuntimeImports: externalNshImports,
        bundledNonRunbaModuleIds: bundledNonRunba,
        localLicenseTextIncluded: licenseFilesInside.length > 0,
        offlineMarketMirror: (() => {
          const mirror = marketEntries.find((entry) => entry.name.endsWith(`/${name}`));
          return mirror
            ? { entry: mirror.name, sha256: mirror.sha256, matches: mirror.sha256 === info.sha256 }
            : null;
        })(),
      });
    }
  }
  return { artifacts };
}

/** 汇总实际 dist 目录产物摘要、校验和与大小，并为缺失的发布目标记录证据边界。 */
function distInventory() {
  const dirs = fs.existsSync(DIST_ROOT) ? fs.readdirSync(DIST_ROOT, { withFileTypes: true }).filter((e) => e.isDirectory() && e.name !== "notices").map((e) => e.name).sort() : [];
  const files = [];
  const checksumChecks = [];
  const dirDetails = {};
  for (const dirName of dirs) {
    const dirPath = path.join(DIST_ROOT, dirName);
    const relFiles = listFiles(dirPath);
    const entries = [];
    for (const relative of relFiles) {
      const info = fileInfo(path.join(dirPath, ...relative.split("/")));
      const item = { name: relative, size: info.size, sha256: info.sha256 };
      entries.push(item);
      files.push({ dir: dirName, ...item });
    }
    dirDetails[dirName] = entries;
    for (const sumName of ["SHA256SUMS", "SHA256SUMS.txt"]) {
      if (!entries.some((entry) => entry.name === sumName)) continue;
      const lines = readText(path.join(dirPath, sumName)).split("\n").map((line) => line.trim()).filter(Boolean);
      let checked = 0;
      const mismatches = [];
      for (const line of lines) {
        const match = /^([0-9a-f]{64})\s+\*?(.+)$/u.exec(line);
        if (!match) continue;
        const target = entries.find((entry) => entry.name === match[2]);
        if (!target) {
          mismatches.push(`${match[2]}: missing`);
          continue;
        }
        checked += 1;
        if (target.sha256 !== match[1]) mismatches.push(`${match[2]}: hash mismatch`);
      }
      checksumChecks.push({ dir: dirName, file: sumName, checked, mismatches });
    }
  }
  const details = {};
  const windowsDir = path.join(DIST_ROOT, "windows-x64");
  if (fs.existsSync(windowsDir)) {
    const manifestPath = path.join(windowsDir, "Runba-0.1.0-windows-x64-manifest.json");
    const zipPath = path.join(windowsDir, "Runba-0.1.0-windows-x64-portable.zip");
    details.windows = {
      manifest: fs.existsSync(manifestPath) ? readJson(manifestPath) : null,
      portableEntries: fs.existsSync(zipPath)
        ? zipEntries(zipPath).map((entry) => ({ name: entry.name, size: entry.size, sha256: entry.sha256 }))
        : [],
    };
  }
  const linuxDir = path.join(DIST_ROOT, "linux-x64");
  if (fs.existsSync(linuxDir)) {
    const debPath = path.join(linuxDir, "Runba-0.1.0-linux-x64.deb");
    details.linux = {
      deb: fs.existsSync(debPath) ? debDetails(debPath) : null,
      appImage: fs.existsSync(path.join(linuxDir, "Runba-0.1.0-linux-x64.AppImage"))
        ? { name: "Runba-0.1.0-linux-x64.AppImage", ...fileInfo(path.join(linuxDir, "Runba-0.1.0-linux-x64.AppImage")) }
        : null,
    };
  }
  const developerDir = path.join(DIST_ROOT, "developer");
  let kitEntries = [];
  let marketEntries = [];
  if (fs.existsSync(path.join(developerDir, "runba-developer-kit-0.1.0.zip"))) {
    kitEntries = zipEntries(path.join(developerDir, "runba-developer-kit-0.1.0.zip"));
    marketEntries = fs.existsSync(path.join(developerDir, "runba-offline-test-market-0.1.0.zip"))
      ? zipEntries(path.join(developerDir, "runba-offline-test-market-0.1.0.zip"))
      : [];
  }
  return {
    dirs,
    files,
    checksumChecks,
    details,
    kitEntries,
    marketEntries,
    missingTargets: ["windows-arm64", "linux-arm64", "macos-x64", "macos-arm64"].filter(
      (name) => !dirs.includes(name),
    ),
  };
}

/** 汇总字体/图标/语言包的文件级清点证据，避免把生成时系统字体误记为随包分发文件。 */
function fontsAndIconsInventory(kitEntries) {
  const fontExt = /\.(ttf|otf|woff2?|ttc|pfb|pfa)$/iu;
  const fontFiles = [];
  const roots = [
    ["packaging", path.join(REPO_ROOT, "packaging")],
    ["crates/launcher-view/assets", path.join(REPO_ROOT, "crates", "launcher-view", "assets")],
    ["sdk/templates", path.join(REPO_ROOT, "sdk", "templates")],
    ["sdk/examples", path.join(REPO_ROOT, "sdk", "examples")],
  ];
  if (fs.existsSync(PLUGINS_ROOT)) roots.push(["code/runba-plugins/plugins", path.join(PLUGINS_ROOT, "plugins")]);
  for (const [label, root] of roots) {
    if (!fs.existsSync(root)) continue;
    for (const relative of listFiles(root)) {
      if (fontExt.test(relative)) fontFiles.push(`${label}/${relative}`);
    }
  }
  const distFonts = [];
  if (fs.existsSync(DIST_ROOT)) {
    for (const dir of fs.readdirSync(DIST_ROOT, { withFileTypes: true }).filter((e) => e.isDirectory() && e.name !== "notices")) {
      for (const relative of listFiles(path.join(DIST_ROOT, dir.name))) {
        if (fontExt.test(relative)) distFonts.push(`dist/${dir.name}/${relative}`);
      }
    }
  }
  const fontNames = [];
  /** 观察到的字体名去重登记，只记录引用不作为分发字体文件。 */
  const addFontName = (name) => {
    if (name && /[A-Za-z]/u.test(name) && !fontNames.includes(name)) fontNames.push(name);
  };
  const makeAssets = path.join(REPO_ROOT, "packaging", "windows", "make-assets.ps1");
  if (fs.existsSync(makeAssets)) {
    for (const match of readText(makeAssets).matchAll(/\[System\.Drawing\.Font\]::new\('([^']+)'/gu)) addFontName(match[1]);
  }
  const themeFile = path.join(REPO_ROOT, "crates", "launcher-view", "src", "theme.rs");
  if (fs.existsSync(themeFile)) {
    for (const match of readText(themeFile).matchAll(/"([A-Za-z][A-Za-z0-9 ]+)"/gu)) {
      if (/(?:Segoe|YaHei|Cascadia|Consolas)/u.test(match[1])) addFontName(match[1]);
    }
  }
  return {
    fontFilesInDistributedSources: fontFiles,
    fontFilesInDist: distFonts,
    fontGenerationReferences: {
      files: ["packaging/windows/make-assets.ps1", "crates/launcher-view/src/theme.rs"],
      observedFontNames: fontNames,
      note: "Windows 向导图栅格化 Segoe UI / Microsoft YaHei UI；运行时界面使用系统字体回退链，DEB 仅 Recommends fonts-noto-cjk；未发现随包字体文件。",
    },
    iconsInDeveloperKit: kitEntries.filter((entry) => /\.(png|ico|svg)$/iu.test(entry.name)).map((entry) => entry.name),
    languagePacks: [
      { path: "packaging/windows/ChineseSimplified.isl", type: "Inno Setup 简体中文消息", license: "未声明" },
      { path: "编译器内 Default.isl（英文）", type: "Inno Setup 默认英文消息，编译期由编译器提供", license: "随 Inno Setup License 说明" },
    ],
  };
}

/** 汇总上述清单并生成缺口与发版核对项；所有条目保留证据来源和未覆盖范围，不作法律结论。 */
function buildGaps(context) {
  const { rust, packaging, sdk, plugins, dist, fonts } = context;
  const missingRust = rust.entries.filter((entry) => entry.licenseFiles.length === 0);
  const snapshotRust = rust.entries.filter((entry) => entry.upstreamSnapshot);
  const exactSnapshots = snapshotRust.filter((entry) => entry.upstreamSnapshot.verification === "exact-commit");
  const fallbackSnapshots = snapshotRust.filter((entry) => entry.upstreamSnapshot.verification !== "exact-commit");
  const standardSupplement = snapshotRust.filter((entry) => entry.licenseFiles.some((file) => file.origin === "official-standard-license-text"));
  const review = context?.upstreamReview || { compared: 0, identical: 0, changedOrUnavailable: [] };
  const gaps = [];
  /** 追加缺口条目，统一 status/evidence/releaseAction 结构供 JSON 与 README 复用。 */
  const add = (gap) => gaps.push(gap);
  add({
    id: "project-license-declaration-missing",
    status: "open",
    component: "主仓项目、工作区 crates、SDK、打包脚本与项目资产",
    evidence: "主仓根目录与发行路径未发现 LICENSE/NOTICE；Cargo workspace 本地包 license 字段为空；SDK 五个 package.json 无 license 字段；部分打包资产与简体中文语言文件只有 @author 头；packaging/windows/make-assets.ps1、packaging/linux/runba.svg、crates/launcher-view/src/icons.rs 只有原创注释。",
    releaseAction: "由项目负责人决定并声明项目/资产/SDK/语言文件许可证；不要用本清单反推主仓许可。",
  });
  if (missingRust.length) {
    add({
      id: "rust-missing-upstream-license-files",
      status: "open",
      component: "Rust 锁定依赖",
      evidence: `锁定缓存中 ${missingRust.length} 个 crate 未附带 LICENSE/COPYING/NOTICE 且无可用补充快照：${missingRust.map((entry) => `${entry.name}@${entry.version} [${entry.license || "null"}]`).join("；")}`,
      releaseAction: "从锁定版本对应上游源码补齐许可证与版权原文，确认后再生成最终发行通知。",
    });
  }
  add({
    id: "rust-upstream-source-fallbacks",
    status: "open",
    component: "Rust 锁定 crate 上游许可溯源",
    evidence: `缓存缺失许可文件的 ${snapshotRust.length} 个锁定 crate 现已全部具备许可文本：${exactSnapshots.length} 个按锁定 crate .cargo_vcs_info.json commit 核验（exact-commit）；${fallbackSnapshots.length} 个为 fallback 或补充条目：${fallbackSnapshots.map((entry) => `${entry.name}@${entry.version}（${entry.upstreamSnapshot.verification}；${entry.upstreamSnapshot.notes}）`).join("；")}。其中 ${standardSupplement.length} 个附加官方标准许可全文（${standardSupplement.map((entry) => `${entry.name}@${entry.version}`).join("、")}）。旧默认分支快照比对：${review.compared} 个中 ${review.identical} 个一致、${review.changedOrUnavailable?.length || 0} 个不一致（${(review.changedOrUnavailable || []).map((item) => item.crate).join("、")}），不一致条目已更新为锁定 commit 原文。`,
    releaseAction: "复核 fallback/标准文本补充项：seahash 上游 GitLab 403 且无版权通知、mac 上游无 LICENSE 文件仅有 README 声明、pathfinder_geometry 锁定 commit 在 GitHub 不可达（已用同仓默认分支 head/兄弟 crate 锁定 commit 比对）、zune-inflate 标准 MIT/Apache 全文为官方补充；其余 exact-commit 条目保留 commit/URL/SHA-256，发版前抽样复核上游可达性与版权声明。",
  });
  add({
    id: "rust-special-license-review",
    status: "open",
    component: "Rust 第三方许可表达式",
    evidence: `去重后的许可表达式包含 MPL-2.0（nucleo-matcher、option-ext）、BSL-1.0、CDLA-Permissive-2.0（webpki-roots）、Apache-2.0 OR GPL-2.0-only（self_cell）、Unicode-3.0、Zlib/BSD/Unlicense/CC0/LLVM-exception 等组合；共 ${rust.specialReview.length} 个条目需人工核对。完整列表见 components.json 的 rust.specialReview 与 expressionCounts。`,
    releaseAction: "由发行审核确认双许可选择、通知保留、源代码/许可提供方式及弱 copyleft/专利/数据许可相关义务；本清单只汇总 SPDX 元数据与原文，不作法律结论。",
  });
  add({
    id: "vendor-gpui-fast-linux-modification",
    status: "open",
    component: "Linux 修改版 gpui-fast-linux 0.1.22",
    evidence: `tests/platform/linux/vendor/gpui-fast-linux 为 Apache-2.0 的本地修改副本，仅将 wl_seat 改为可选（差异文件：${context.vendorEntry?.changedFiles?.join("、") || "未记录"}）；上游发布包未含 NOTICE，本地复制了 LICENSE 与 README/补丁；每个修改文件的显著修改声明与源提供方式未在产物中体现。`,
    releaseAction: "确认修改分发符合 Apache-2.0 的修改声明与许可告知要求，保留补丁/源提供入口，并核对 NOTICE 缺失状态；升级上游修复后移除 vendor。",
  });
  add({
    id: "appimage-runtime-version-and-components",
    status: "open",
    component: "Linux AppImage type2-runtime 及内嵌库",
    evidence: "缓存 type2-runtime-x86_64 SHA-256 与固定摘要一致，内嵌字符串含 commit fedfad5 与 runtime/musl/libfuse/squashfuse/libzstd/zlib 许可 URL；这些组件精确版本未在二进制中完整暴露；musl 原文从 GitHub 镜像获取（官方 git.musl-libc.org 访问超时）；x64 之外 arm64 runtime 未下载实测。",
    releaseAction: "按 type2-runtime 构建配方固定各库版本与对应许可原文/源码获取方式；核对 LGPL2/zstd/zlib 等条款及 arm64 运行时的同样义务；当前仅为文本快照，不构成合规结论。",
  });
  add({
    id: "windows-inno-language-font-provenance",
    status: "open",
    component: "Windows 安装器资源",
    evidence: "packaging/windows/ChineseSimplified.isl 头仅 @author 与翻译说明，无许可证/上游翻译来源记录；Inno Setup 6 license.txt 已快照，但安装的 ISCC.exe 版本字段为 0.0.0.0，精确编译器版本/哈希需发版 runner 复核；wizard BMP 使用 Segoe UI/Microsoft YaHei UI 栅格化，未分发字体文件；fonts/icon 资产无单独许可证文件。",
    releaseAction: "确认简体中文消息来源与授权；固定并记录发版 runner 的 Inno Setup 精确版本与许可文件；按 Inno Setup License 核对二进制分发中版权声明/网址保留；确认系统字体栅格化与项目图标资产的发行使用范围。",
  });
  add({
    id: "plugins-offline-kit-license-gaps",
    status: "open",
    component: "六款官方插件、离线测试市场与开发套件",
    evidence: "六个 .runba 的 plugin.json 均声明 license=MIT、author=Runba，但包内没有 LICENSE/NOTICE 文件；qrcode package.json 也声明 MIT，其余本地 package.json 未声明 license；六个包只声明 @runba/sdk 与 @runba/ui 依赖，JS 产物从外部导入 nsh 运行时，未发现非 @runba 的捆绑模块 ID；SDK package.json 无 license 字段，开发套件 ZIP 无 node_modules；模板/示例及插件 PNG 图标无单独来源/许可文件；离线市场为 testOnly=true、official=false 的公开测试密钥快照，不是正式市场。",
    releaseAction: "决定插件/SDK/图标许可文本是否随包或文档交付，补齐来源记录并核对 MIT 声明与 package.json 一致性；如随开发套件分发第三方工具再补对应通知；不要把测试市场当正式市场。",
  });
  add({
    id: "sdk-npm-dev-dependencies-scope",
    status: "open",
    component: "SDK 锁定 npm 依赖",
    evidence: "sdk/package-lock.json 锁定 typescript@5.9.3（Apache-2.0）、@types/node@24.19.5（MIT）、undici-types@7.24.6（MIT）为 dev 依赖，解析地址为 registry.npmmirror.com；开发套件实际 ZIP 不含 node_modules，已附其许可原文快照但未在套件中分发这些开发依赖。",
    releaseAction: "确认发布物不包含这些 dev 依赖；若另发布源码包/构建环境，按对应许可补随附通知。",
  });
  add({
    id: "actual-dist-targets-and-notices",
    status: "open",
    component: "实际发行产物与许可通知随附方式",
    evidence: `当前本地 dist 目录仅有：${dist.dirs.join("、") || "无"}；缺失目标：${dist.missingTargets.join("、") || "无"}。现有打包脚本未把 dist/notices 复制进安装器/归档；Linux x64 为基线快照包、Windows x64 为未签名本地构建，docs/P24-linux.md 与 P24-windows.md 均标明最终版需重打；macOS 仅静态/负测，未生成本地 DMG。`,
    releaseAction: "完成六目标最终构建后重跑本脚本并核对所有实际 dist；决定将第三方通知/许可文本随安装包或发行附件交付的方式并接入发布流程；完成签名/公证与 P25 验收后再发布。",
  });
  return gaps;
}

/** 渲染面向读者的索引 README，概括范围、关键证据、缺口与可复跑命令。 */
function renderReadme({ rust, packaging, sdk, plugins, dist, fonts, gaps, licenseTextRecords, context }) {
  const lines = [];
  lines.push("# Runba 第三方发行许可清单（P24n）", "");
  lines.push("本目录由 `node packaging/notices/generate.mjs` 从锁定依赖、主仓 SDK、六款官方插件与包装程序资源实际清点生成。**本项目未声明项目级许可证；本清单只记录第三方元数据与原文，不构成法律意见，也不推断 Runba 自身许可。**", "");
  lines.push("## 产物", "");
  lines.push("- `NOTICES.md`：按 Rust 三件/六目标、Linux vendor 修改、AppImage runtime、Windows 安装器资源、SDK、六款官方插件、字体/图标/语言包列出证据、许可与缺口。");
  lines.push("- `components.json`：机器可读的锁定名称/版本/许可表达式/来源/校验和/文件摘要/许可文本 ID/缺口与核对项。");
  lines.push("- `license-texts/<id>.txt`：去重后的实际许可证与版权原文；`id` 为文本 SHA-256 前 16 位。");
  lines.push("- `SHA256SUMS`：本目录交付文件的 SHA-256（不含自身）。", "");
  lines.push("## 关键数量与范围", "");
  lines.push(`- Rust：${rust.thirdPartyCount} 个第三方锁定包（六目标 normal+build 并集，含 1 个本地修改 vendor），${rust.firstParty.length} 个工作区本地包单列；metadata 总包数 ${rust.metadataPackages}。`);
  const snapshotEntries = rust.entries.filter((entry) => entry.upstreamSnapshot);
  const exactSnapshots = snapshotEntries.filter((entry) => entry.upstreamSnapshot.verification === "exact-commit");
  const fallbackSnapshots = snapshotEntries.filter((entry) => entry.upstreamSnapshot.verification !== "exact-commit");
  const review = context.upstreamReview || { compared: 0, identical: 0, changedOrUnavailable: [] };
  lines.push(`- Rust 上游许可快照：${snapshotEntries.length} 个缓存缺失许可文件的锁定 crate 均已补齐（${exactSnapshots.length} 个按锁定 crate commit 核验为 exact-commit，${fallbackSnapshots.length} 个 fallback/标准文本补充）；旧默认分支快照复对 ${review.compared} 个：${review.identical} 个一致、${review.changedOrUnavailable?.length || 0} 个已更新为锁定 commit 原文。`);
  lines.push(`- 许可文本：${licenseTextRecords.length} 份唯一去重全文（含按锁定 commit 取得的上游许可原文、官方标准许可补充、AppImage runtime 组件与 Inno Setup License）。`);
  lines.push(`- 插件：${plugins.artifacts.length} 个实际 .runba（${plugins.artifacts.map((item) => `${item.id}@${item.version}`).join("、")}）；均声明 schemaVersion=1、apiVersion=1（P03 v1），每个包含 manifest 的 MIT 声明字段，但包内无 LICENSE/NOTICE 文件。`);
  lines.push(`- SDK：${sdk.packages.length} 个 @runba/create 包无 license 字段；开发套件 ${sdk.developerKit.entries} 个条目，无 node_modules；离线测试市场 ${sdk.offlineTestMarket.entries} 个条目，testOnly=${String(sdk.offlineTestMarket.metadata?.testOnly)}、official=${String(sdk.offlineTestMarket.metadata?.official)}。`);
  lines.push(`- 字体文件：源资源中发现 ${fonts.fontFilesInDistributedSources.length} 个，dist 中发现 ${fonts.fontFilesInDist.length} 个；Windows 向导图仅栅格化系统字体名称。`);
  lines.push(`- 实际 dist：${dist.dirs.join("、") || "无"}；缺失目标：${dist.missingTargets.join("、") || "无"}。`, "");
  lines.push("## 发版前核对项（不替代法律审核）", "");
  const actions = [
    "确定并声明主仓项目、SDK 与项目资产的许可证；勿从第三方清单反推。",
    `复核 Rust 上游许可补齐：${exactSnapshots.length} 个锁定 commit 原文与 ${fallbackSnapshots.length} 个 fallback/标准文本补充项；按缺口明细核对 seahash 上游 403、mac 无 LICENSE 文件、pathfinder_geometry commit 不可达与 zune 标准文本补充。`,
    "人工核对 MPL-2.0、BSL-1.0、CDLA-Permissive-2.0、Unicode-3.0、GPL/弱 copyleft 选项、Zlib/BSD/LLVM-exception 等组合表达式与通知保留要求。",
    "核对 gpui-fast-linux 本地修改的 Apache-2.0 修改声明、补丁/源提供与 NOTICE 缺失状态。",
    "固定 AppImage type2-runtime 及其 musl/libfuse/squashfuse/libzstd/zlib 精确版本与许可原文，并验证 arm64 runtime。",
    "核对 Inno Setup 编译器精确版本与许可快照、简体中文消息来源/授权、二进制分发中的版权与网址保留，以及系统字体栅格化使用范围。",
    "决定六款插件/SDK/模板图标是否随包附带许可证文本，补齐 MIT 声明与来源证据；确认开发套件不含 npm dev 依赖。",
    "在最终六目标构建完成后重跑本脚本；把第三方通知/许可文本随发行包或附件交付，并完成签名/公证/P25 验收。",
  ];
  for (const action of actions) lines.push(`- [ ] ${action}`);
  lines.push("", "## 缺口明细", "");
  for (const gap of gaps) {
    lines.push(`### ${gap.id}（${gap.status}）`, "", `- 范围：${gap.component}`, `- 证据：${gap.evidence}`, `- 发版动作：${gap.releaseAction}`, "");
  }
  lines.push("## 复跑", "", "```powershell", "node packaging/notices/generate.mjs", "```", "", "只读 Cargo 缓存与本地 dist/其他仓，不编译应用、不联网、不修改锁文件、不触碰 target/soak。重新生成后核对 `SHA256SUMS` 与 `components.json` 中缺口状态。", "");
  return `${lines.join("\n")}\n`;
}

/** 渲染完整通知正文：列出所有第三方组件、许可文本引用、证据与缺口/核对项。 */
function renderNotices(context, licenseTextRecords) {
  const { rust, packaging, sdk, plugins, dist, fonts, gaps } = context;
  const lines = [];
  lines.push("# Runba Third-Party Notices (P24n)", "");
  lines.push("本通知由 `packaging/notices/generate.mjs` 从锁定依赖、实际打包资源、开发套件与六款官方插件包生成。它只记录第三方名称、版本、声明许可、来源、证据与原文；**不声明主仓项目许可证，不构成法律意见**。许可证与版权原文位于同目录 `license-texts/`，`components.json` 保留机器可读证据。", "");
  lines.push("## 1. Rust Release 三件（六目标锁定依赖）", "");
  lines.push(`范围：${rust.scope}。第三方条目 ${rust.thirdPartyCount} 个，metadata 总包数 ${rust.metadataPackages}；工作区本地包 ${rust.firstParty.length} 个单列于 1.4。`, "");
  lines.push("### 1.1 许可表达式分布", "", "| 数量 | 表达式 |", "|---:|---|");
  for (const row of rust.expressionCounts) lines.push(`| ${row.count} | ${row.expression} |`);
  lines.push("", "### 1.2 第三方锁定包", "");
  lines.push("| 包 | 版本 | 许可表达式 | 来源 | 目标 | 许可文本 ID | 备注 |", "|---|---|---|---|---|---|---|");
  const targetAbbr = { "windows-x64": "win-x64", "windows-arm64": "win-arm64", "linux-x64": "linux-x64", "linux-arm64": "linux-arm64", "macos-x64": "macos-x64", "macos-arm64": "macos-arm64" };
  for (const entry of rust.entries) {
    const texts = entry.licenseTextIds.length ? entry.licenseTextIds.map((id) => `text:${id}`).join("<br>") : "缺失（见缺口）";
    const notes = [];
    if (entry.modified) notes.push("本地修改 vendor");
    if (entry.upstreamSnapshot) {
      const snap = entry.upstreamSnapshot;
      if (snap.verification === "exact-commit") notes.push(`上游 commit ${String(snap.commit || "").slice(0, 12)} 核验`);
      else notes.push(`上游快照 ${snap.verification}`);
      if (entry.licenseFiles.some((file) => file.origin === "official-standard-license-text")) notes.push("含官方标准许可全文");
      if (entry.licenseFiles.some((file) => file.matchesDefaultBranchSnapshot === false)) notes.push("已更新旧默认分支快照");
    }
    if (!entry.licenseFiles.length) notes.push("无许可原文");
    const source = entry.checksum ? `${entry.source}; sha256=${entry.checksum}` : entry.source;
    lines.push(`| ${entry.name} | ${entry.version} | ${entry.license ?? "未声明"} | ${source} | ${entry.targets.map((t) => targetAbbr[t] || t).join(",")} | ${texts} | ${notes.join("；") || "-"} |`);
  }
  lines.push("", "### 1.3 本地修改的 Linux vendor（第三方修改分发）", "");
  const vendor = rust.entries.find((entry) => entry.modified);
  if (vendor) {
    lines.push(`- 名称/版本：\`${vendor.name}@${vendor.version}\`；上游：${vendor.repository || "https://github.com/longbridge/gpui-fast"}；上游校验值：${vendor.upstreamChecksum || "未记录"}。`);
    lines.push(`- 本地路径：\`tests/platform/linux/vendor/gpui-fast-linux\`；许可：${vendor.license}；许可文本：${vendor.licenseTextIds.map((id) => `text:${id}`).join(", ")}。`);
    lines.push(`- 修改：${vendor.modificationSummary || "见 README-P23l3.md"}；差异文件：${vendor.changedFiles?.join("、") || "未记录"}；补丁：${vendor.patch ? `${vendor.patch.path}（sha256=${vendor.patch.sha256}）` : "未找到"}；说明：${vendor.modificationNotice}。`);
    lines.push("- 上游发布包未包含 Cargo.toml include 中列出的 NOTICE，本地未伪造；修改文件的显著修改声明与源提供方式列为发版核对项。", "");
  } else {
    lines.push("- 未发现修改 vendor。", "");
  }
  lines.push("### 1.4 工作区本地 Rust 包（非第三方，但许可未声明）", "", "| 包 | 版本 | license 字段 | license_file 字段 | 分发目标 |", "|---|---|---|---|---|");
  for (const entry of rust.firstParty) lines.push(`| ${entry.name} | ${entry.version} | ${entry.licenseField ?? "未声明"} | ${entry.licenseFileField ?? "未声明"} | ${entry.targets.join(",")} |`);
  lines.push("", "### 1.5 缓存缺失许可文件的上游快照核对", "");
  const snapshotEntries = rust.entries.filter((entry) => entry.upstreamSnapshot);
  const review = context.upstreamReview || { compared: 0, identical: 0, changedOrUnavailable: [] };
  lines.push(`- 已补齐：${snapshotEntries.length} 个锁定 crate（全部为缓存包未附带 LICENSE/COPYING/NOTICE 的条目）；旧默认分支快照复核 ${review.compared} 个：${review.identical} 个一致，${(review.changedOrUnavailable || []).length} 个不一致（${(review.changedOrUnavailable || []).map((item) => item.crate).join("、")}），不一致项已按锁定 crate .cargo_vcs_info.json commit 更新。`);
  lines.push("- 快照来源与验证：`packaging/notices/upstream/manifest.json` 为每个 crate 记录上游仓库、commit、path_in_vcs、验证方式、文件 URL 与 SHA-256；`components.json` 的 `rust.entries[].upstreamSnapshot` 含逐条回读证据。", "");
  lines.push("| 锁定 crate | 上游仓库 | commit/请求 commit | 验证方式 | 文件 | 旧默认分支快照 |", "|---|---|---|---|---|---|");
  for (const entry of snapshotEntries) {
    const snap = entry.upstreamSnapshot;
    const commit = snap.requestedCommit ? `${String(snap.commit || "").slice(0, 12)}（请求 ${String(snap.requestedCommit).slice(0, 12)} 不可达）` : String(snap.commit || "").slice(0, 12);
    const files = entry.licenseFiles.map((file) => `${file.name}[${file.origin}]`).join("、");
    const match = entry.licenseFiles.some((file) => file.matchesDefaultBranchSnapshot === false) ? "不同/已更新" : entry.licenseFiles.some((file) => file.matchesDefaultBranchSnapshot === true) ? "一致" : "无旧快照";
    lines.push(`| ${entry.name}@${entry.version} | ${String(snap.repository || "").replace(/^https:\/\//u, "")} | ${commit} | ${snap.verification} | ${files} | ${match} |`);
  }
  lines.push("", "## 2. Linux、Windows、macOS 打包资源与编辑媒体", "");
  lines.push("### 2.1 包装程序资源与第三方部分", "", "| 资源 | 分类 | 角色/分发 | 许可/证据 |", "|---|---|---|---|");
  for (const item of packaging.resources) {
    const evidence = [item.license, item.evidence, item.fontNote].filter(Boolean).join("；");
    const files = item.files ? item.files.map((f) => `${f.name}${f.sha256 ? ` (sha256=${f.sha256})` : ""}`).join("；") : "";
    const runtime = item.components ? item.components.map((c) => `${c.component}: ${c.license} [${c.licenseTextIds.map((id) => `text:${id}`).join(",")}]`).join("；") : "";
    lines.push(`| ${item.id}${item.file ? ` (${item.file})` : ""} | ${item.classification || "-"} | ${item.role}；分发：${item.distributedIn}${runtime ? `；组件：${runtime}` : ""}${files ? `；文件：${files}` : ""} | ${evidence || "-"} |`);
  }
  lines.push("", "### 2.2 AppImage runtime 第三方组件", "", "| 组件 | 版本/证据 | 许可 | 来源 | 许可文本 |", "|---|---|---|---|---|");
  for (const item of packaging.resources.find((r) => r.id === "appimage-runtime-components")?.components || []) {
    lines.push(`| ${item.component} | ${item.version}；${item.note} | ${item.license} | ${item.source} | ${item.licenseTextIds.map((id) => `text:${id}`).join(",")} |`);
  }
  lines.push("", "### 2.3 字体、图标、语言包", "");
  lines.push(`- 源/打包资源中字体文件：${fonts.fontFilesInDistributedSources.length} 个；dist 中字体文件：${fonts.fontFilesInDist.length} 个。`);
  lines.push(`- 字体生成引用：${fonts.fontGenerationReferences.note}`);
  lines.push(`- 观察到的字体名称（来自 make-assets.ps1/theme.rs）：${fonts.fontGenerationReferences.observedFontNames.join("、") || "未自动提取"}。`);
  lines.push("- 图标：Windows ICO/向导 BMP、Linux 7 档 PNG 与 SVG 源、桌面嵌入 PNG、开发套件模板/示例图标、六插件 icon.png 均已在上文或插件章节列入；均未找到单独第三方许可文件，来源以仓库注释为证据。");
  lines.push(`- 语言包：${fonts.languagePacks.map((item) => `${item.type}（${item.path}，${item.license}）`).join("；")}。`, "");
  lines.push("## 3. SDK 与开发套件", "");
  lines.push(`- 主仓 SDK 五个包：${sdk.packages.map((p) => `${p.name}@${p.version}（license 字段=${p.licenseField ?? "无"}，套件文件 ${p.filesInDeveloperKit}）`).join("；")}。`);
  lines.push(`- 开发套件 ZIP：${sdk.developerKit.entries} 条目，sha256=${sdk.developerKit.sha256}；node_modules 条目 ${sdk.developerKit.nodeModulesEntries.length}；许可文件条目 ${sdk.developerKit.licenseEntries.length}；不捆绑 nsh CLI/宿主桥/worker。`);
  lines.push(`- 离线测试市场 ZIP：${sdk.offlineTestMarket.entries} 条目，sha256=${sdk.offlineTestMarket.sha256}；testOnly=${String(sdk.offlineTestMarket.metadata?.testOnly)}、official=${String(sdk.offlineTestMarket.metadata?.official)}；包含六个 .runba 的摘要见 components.json。`, "");
  lines.push("### 3.1 SDK npm 锁定开发依赖（不随套件分发）", "", "| 包 | 版本 | 许可 | 解析地址 | 完整性 | 文本 |", "|---|---|---|---|---|---|");
  for (const dep of sdk.npmDevDependencies) {
    lines.push(`| ${dep.name} | ${dep.version} | ${dep.license ?? "未声明"} | ${dep.resolved ?? "-"} | ${dep.integrity ?? "-"} | ${dep.licenseTextIds.map((id) => `text:${id}`).join(",") || "缺失"} |`);
  }
  lines.push("", "## 4. 六款官方插件（当前实际 .runba 包）", "");
  lines.push("| ID | 版本 | manifest 许可字段 | author 字段 | 运行时/入口/协议 | 包摘要 | 包内许可文件 | 外部运行时导入 | 非 @runba 捆绑模块 |", "|---|---|---|---|---|---|---|---|---|");
  for (const item of plugins.artifacts) {
    lines.push(`| ${item.id} | ${item.version} | ${item.manifestLicenseField ?? "未声明"} | ${item.authorField ?? "-"} | ${item.runtime}/${item.entry}${item.instantEntry ? `+${item.instantEntry}` : ""}；apiVersion=${item.apiVersion ?? "?"}/schemaVersion=${item.schemaVersion ?? "?"} | sha256=${item.sha256}; ${item.size}B | ${item.licenseFilesInside.join(",") || "无"} | ${item.externalRuntimeImports.join(",") || "无"} | ${item.bundledNonRunbaModuleIds.join(",") || "未发现"} |`);
  }
  lines.push("", "注释：六包 plugin.json 均声明 `license: MIT` 且 author 为 Runba；这只是清单字段记录，不等同于主仓项目许可决定。包内均无 LICENSE/NOTICE；qrcode package.json 另声明 MIT，其余 package.json 未声明 license；依赖仅 @runba/sdk/@runba/ui，NSH 运行时由宿主提供（见 Rust 依赖 nsh-* 0.9.0 Apache-2.0 条目）。图标/源码归属未提供独立第三方记录，列入缺口。", "");
  lines.push("## 5. 实际 dist 产物与校验证据", "");
  for (const dir of dist.dirs) {
    const entries = dist.files.filter((f) => f.dir === dir);
    lines.push(`### dist/${dir}`, "", "| 文件 | 字节 | SHA-256 |", "|---|---:|---|");
    for (const entry of entries) lines.push(`| ${entry.name} | ${entry.size} | ${entry.sha256} |`);
    const checks = dist.checksumChecks.filter((c) => c.dir === dir);
    for (const check of checks) lines.push(`- 校验检查 ${check.file}：${check.checked} 项，问题 ${check.mismatches.length} 项${check.mismatches.length ? `（${check.mismatches.join("；")}）` : ""}`);
    lines.push("");
  }
  lines.push(`- 缺失的预期目标目录：${dist.missingTargets.join("、") || "无"}。`);
  const winEntries = dist.details.windows?.portableEntries || [];
  if (winEntries.length) lines.push(`- Windows 便携 ZIP 实际条目：${winEntries.map((e) => `${e.name}(${e.size}B,${e.sha256.slice(0, 12)}…)`).join("；")}。`);
  if (dist.details.windows?.manifest?.installerTool) lines.push(`- Windows 清单 installerTool=${dist.details.windows.manifest.installerTool}，签名状态=${dist.details.windows.manifest.signing?.setupAuthenticodeStatus || dist.details.windows.manifest.signing?.performed}。`);
  if (dist.details.linux?.deb) lines.push(`- Linux DEB 控制字段：Package=${dist.details.linux.deb.controlFields.Package}，Version=${dist.details.linux.deb.controlFields.Version}，Depends=${dist.details.linux.deb.controlFields.Depends}；实际 payload ${dist.details.linux.deb.payload.length} 项（完整清单见 components.json）。`);
  if (dist.details.linux?.appImage) lines.push(`- Linux AppImage 实际文件 SHA-256=${dist.details.linux.appImage.sha256}，大小 ${dist.details.linux.appImage.size}；runtime 前缀证据见 docs/P24-linux.md 与 real-x64-report.json。`);
  lines.push("");
  lines.push("## 6. 缺口（开放）", "");
  for (const gap of gaps) lines.push(`### ${gap.id}`, `- 状态：${gap.status}`, `- 范围：${gap.component}`, `- 证据：${gap.evidence}`, `- 发版动作：${gap.releaseAction}`, "");
  lines.push("## 7. 许可与版权文本索引", "");
  lines.push("以下为实际落盘的 `license-texts/<id>.txt`；版权行仅为从原文抽取的提示，完整条款以文件为准。", "");
  for (const record of licenseTextRecords) {
    const labels = [...record.labels].sort();
    lines.push(`### text:${record.id}`, "", `- 文件：license-texts/${record.id}.txt；SHA-256=${record.sha256}；引用：${labels.slice(0, 8).join("；")}${labels.length > 8 ? ` 等 ${labels.length} 处` : ""}`);
    if (record.copyrightLines.length) lines.push(`- 版权行（原文提取）：${record.copyrightLines.map((line) => line.replace(/\|/gu, "\\|")).join(" / ")}`);
    else lines.push("- 版权行：原文未抽取到常见版权行，请直接查看全文。");
    lines.push("");
  }
  return `${lines.join("\n")}\n`;
}

/** 写出通知、JSON、去重许可原文与校验和，并在落盘前拒绝本机路径/用户信息泄漏。 */
function writeOutputs(context, licenseTextRecords) {
  fs.rmSync(OUT_ROOT, { recursive: true, force: true });
  fs.mkdirSync(path.join(OUT_ROOT, "license-texts"), { recursive: true });
  for (const record of licenseTextRecords) {
    const content = record.text.endsWith("\n") ? record.text : `${record.text}\n`;
    fs.writeFileSync(path.join(OUT_ROOT, "license-texts", `${record.id}.txt`), content, "utf8");
  }
  const readme = renderReadme({ ...context, licenseTextRecords, context });
  const notices = renderNotices(context, licenseTextRecords);
  const payload = {
    schemaVersion: 1,
    generatedBy: "packaging/notices/generate.mjs",
    scope: "P24n 第三方发行许可清单；只含第三方元数据、证据、许可/版权原文引用与缺口；不声明主仓项目许可，不构成法律意见",
    inputs: context.inputs,
    upstreamReview: context.upstreamReview,
    rust: {
      scope: context.rust.scope,
      metadataPackages: context.rust.metadataPackages,
      targets: context.rust.targets,
      thirdPartyCount: context.rust.thirdPartyCount,
      expressionCounts: context.rust.expressionCounts,
      specialReview: context.rust.specialReview,
      firstParty: context.rust.firstParty,
      entries: context.rust.entries,
    },
    packaging: context.packaging,
    fonts: context.fonts,
    sdk: context.sdk,
    plugins: context.plugins,
    dist: {
      dirs: context.dist.dirs,
      files: context.dist.files,
      checksumChecks: context.dist.checksumChecks,
      details: context.dist.details,
      missingTargets: context.dist.missingTargets,
    },
    licenseTexts: licenseTextRecords.map((record) => ({
      id: record.id,
      sha256: record.sha256,
      file: `license-texts/${record.id}.txt`,
      labels: [...record.labels].sort(),
      copyrightLines: record.copyrightLines,
    })),
    gaps: context.gaps,
  };
  const json = `${JSON.stringify(payload, null, 2)}\n`;
  fs.writeFileSync(path.join(OUT_ROOT, "README.md"), readme, "utf8");
  fs.writeFileSync(path.join(OUT_ROOT, "NOTICES.md"), notices, "utf8");
  fs.writeFileSync(path.join(OUT_ROOT, "components.json"), json, "utf8");
  for (const [label, text] of [["README.md", readme], ["NOTICES.md", notices], ["components.json", json]]) {
    for (const pattern of FORBIDDEN_OUTPUT_PATTERNS) {
      ensure(!pattern.test(text), `${label} 含禁止的本机路径/用户信息模式：${pattern}`);
    }
  }
  for (const record of licenseTextRecords) {
    for (const pattern of FORBIDDEN_OUTPUT_PATTERNS) {
      ensure(!pattern.test(record.text), `license-texts/${record.id}.txt 含禁止的本机路径/用户信息模式：${pattern}`);
    }
  }
  const names = ["README.md", "NOTICES.md", "components.json", ...licenseTextRecords.map((record) => `license-texts/${record.id}.txt`)].sort();
  const sums = names.map((name) => `${sha256(fs.readFileSync(path.join(OUT_ROOT, ...name.split("/"))))}  ${name}`).join("\n") + "\n";
  fs.writeFileSync(path.join(OUT_ROOT, "SHA256SUMS"), sums, "utf8");
}

/** 主流程：先读取上游快照与 dist，再生成各清单、缺口和最终文件；不写允许范围外路径。 */
function main() {
  const upstream = {
    manifest: readJson(path.join(UPSTREAM_ROOT, "manifest.json")),
    innoTextIds: [],
  };
  // Inno Setup License 是本地安装器工具许可快照，单独登记到文本表。
  const innoEntry = upstream.manifest.packaging?.find((item) => item.component === "Inno Setup 6");
  if (innoEntry) {
    const added = addSnapshotText(innoEntry.file, "packaging:Inno Setup 6 license.txt");
    upstream.innoTextIds = [added.id];
  }
  const dist = distInventory();
  const inputs = {
    files: {
      "Cargo.toml": repoResource("Cargo.toml"),
      "Cargo.lock": repoResource("Cargo.lock"),
      "sdk/package-lock.json": repoResource("sdk/package-lock.json"),
      "packaging/windows/ChineseSimplified.isl": repoResource("packaging/windows/ChineseSimplified.isl"),
      "packaging/linux/fetch-appimagetool.sh": repoResource("packaging/linux/fetch-appimagetool.sh"),
      "packaging/windows/runba.iss": repoResource("packaging/windows/runba.iss"),
      "packaging/notices/upstream/manifest.json": repoResource("packaging/notices/upstream/manifest.json"),
    },
  };
  const rust = cargoInventory(upstream);
  const packaging = packagingInventory(upstream, dist, dist.kitEntries, dist.marketEntries);
  const sdk = sdkInventory(upstream, dist.kitEntries, dist.marketEntries, dist);
  const plugins = pluginsInventory(dist.marketEntries);
  const fonts = fontsAndIconsInventory(dist.kitEntries);
  const vendorEntry = rust.entries.find((entry) => entry.modified) || null;
  const context = { inputs, rust, packaging, sdk, plugins, dist, fonts, vendorEntry, upstreamReview: upstream.manifest.previousDefaultBranchReview || null };
  context.gaps = buildGaps(context);
  const licenseTextRecords = [...licenseTexts.values()].sort((a, b) => a.id.localeCompare(b.id));
  writeOutputs(context, licenseTextRecords);
  console.log(
    `P24n notices generated: rust=${rust.thirdPartyCount}, firstParty=${rust.firstParty.length}, plugins=${plugins.artifacts.length}, sdkPackages=${sdk.packages.length}, licenseTexts=${licenseTextRecords.length}, gaps=${context.gaps.length}, distDirs=${dist.dirs.join(",") || "none"}`,
  );
}

main();
