// @author kongweiguang

//! `.runba` ZIP 读写与严格扫描。实现不依赖第三方 zip 库，保持 CLI 离线自包含；
//! 读取路径按 P11 的包布局、大小、CRC、重复条目和路径规则预检，打包路径使用
//! 固定时间戳和确定性排序，便于本地复现摘要。

import { deflateRawSync, inflateRawSync } from "node:zlib";
import { CliError } from "./errors.js";
import { sha256Hex } from "./fs-utils.js";

export interface PackageLimits {
  readonly maxPackageBytes: number;
  readonly maxFileBytes: number;
  readonly maxUnpackedBytes: number;
  readonly maxManifestBytes: number;
  readonly maxEntries: number;
  readonly maxPathLength: number;
}

/** 默认限额对齐 P11 预检默认值，CLI inspect/pack 不自行放宽包边界。 */
export const DEFAULT_PACKAGE_LIMITS: PackageLimits = {
  maxPackageBytes: 64 * 1024 * 1024,
  maxFileBytes: 32 * 1024 * 1024,
  maxUnpackedBytes: 128 * 1024 * 1024,
  maxManifestBytes: 256 * 1024,
  maxEntries: 1024,
  maxPathLength: 200,
};

/** 与 P11 一致的禁止扩展名：拒绝字节码、source map 与原生/脚本可执行内容。 */
const FORBIDDEN_EXTENSIONS = [
  "nshc",
  "map",
  "exe",
  "dll",
  "so",
  "dylib",
  "node",
  "com",
  "bat",
  "cmd",
  "ps1",
  "sh",
  "msi",
  "scr",
  "cpl",
  "jar",
] as const;

/** 预先构造 CRC32 查表，避免每次打包/解包重复计算多项式。 */
const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let index = 0; index < 256; index += 1) {
    let value = index;
    for (let bit = 0; bit < 8; bit += 1) {
      value = (value & 1) !== 0 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
    }
    table[index] = value >>> 0;
  }
  return table;
})();

/** 按 UTF-16 码元比较路径，避免 locale 依赖导致不同机器报告顺序漂移。 */
export function comparePackagePaths(left: string, right: string): number {
  return left < right ? -1 : left > right ? 1 : 0;
}

/** 计算 ZIP 使用的无符号 CRC32，打包与读取两侧共享同一实现。 */
export function crc32(data: Uint8Array): number {
  let crc = 0xffffffff;
  for (const byte of data) {
    crc = (CRC_TABLE[(crc ^ byte) & 0xff] ?? 0) ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

export interface ZipInputEntry {
  readonly path: string;
  readonly data: Uint8Array;
}

export interface ZipReadEntry {
  readonly path: string;
  readonly isDir: boolean;
  readonly size: number;
  readonly compressedSize: number;
  readonly crc32: number;
  readonly data: Buffer;
}

export interface ZipArchive {
  readonly entries: readonly ZipReadEntry[];
  readonly totalUnpacked: number;
}

/** 把 UTF-8 文本写入固定长度头部；所有多字节整数按 ZIP 规范小端序写入。 */
function writeUInt16(buffer: Buffer, offset: number, value: number): void {
  buffer.writeUInt16LE(value & 0xffff, offset);
}

/** 写入 32 位小端无符号字段，ZIP 在 64 MiB 包上限内不触发 Zip64。 */
function writeUInt32(buffer: Buffer, offset: number, value: number): void {
  buffer.writeUInt32LE(value >>> 0, offset);
}

/** 生成确定性 ZIP；只接受普通文件并统一使用正斜杠路径，字节在内存中组装。 */
export function writeZip(entries: readonly ZipInputEntry[]): Buffer {
  if (entries.length > 0xffff) {
    throw new CliError("package-limit-exceeded", `ZIP 条目数 ${entries.length} 超过上限 65535`);
  }
  const localChunks: Buffer[] = [];
  const centralChunks: Buffer[] = [];
  let offset = 0;
  for (const entry of [...entries].sort((left, right) => comparePackagePaths(left.path, right.path))) {
    if (entry.path.includes("\\") || entry.path.startsWith("/") || entry.path.includes("..")) {
      throw new CliError("package-path-invalid", `ZIP 条目路径非法：${entry.path}`);
    }
    const name = Buffer.from(entry.path, "utf8");
    const raw = Buffer.from(entry.data);
    const checksum = crc32(raw);
    const compressed = deflateRawSync(raw, { level: 9 });
    const useDeflate = compressed.length < raw.length;
    const payload = useDeflate ? compressed : raw;
    const method = useDeflate ? 8 : 0;
    const local = Buffer.alloc(30);
    writeUInt32(local, 0, 0x04034b50);
    writeUInt16(local, 4, 20);
    writeUInt16(local, 6, 0x0800); // UTF-8 文件名标记
    writeUInt16(local, 8, method);
    writeUInt16(local, 10, 0); // 固定 00:00
    writeUInt16(local, 12, 0x0021); // 固定 1980-01-01，保证可复现打包
    writeUInt32(local, 14, checksum);
    writeUInt32(local, 18, payload.length);
    writeUInt32(local, 22, raw.length);
    writeUInt16(local, 26, name.length);
    writeUInt16(local, 28, 0);
    localChunks.push(local, name, payload);

    const central = Buffer.alloc(46);
    writeUInt32(central, 0, 0x02014b50);
    writeUInt16(central, 4, 0x031e); // Unix 3.0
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
    writeUInt32(central, 38, (0o100644 << 16) >>> 0);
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

/** 读取并严格校验 .runba ZIP；任何非法路径、布局、大小或 CRC 错误都直接拒绝。 */
export function readZip(bytes: Uint8Array, limits: PackageLimits = DEFAULT_PACKAGE_LIMITS): ZipArchive {
  const buffer = Buffer.from(bytes);
  if (buffer.length === 0) {
    throw new CliError("package-invalid", "包文件为空，不是合法 ZIP");
  }
  if (buffer.length > limits.maxPackageBytes) {
    throw new CliError(
      "package-too-large",
      `包体 ${buffer.length} 字节超过上限 ${limits.maxPackageBytes} 字节`,
    );
  }
  let eocdOffset = -1;
  const minimum = Math.max(0, buffer.length - 22 - 0xffff);
  for (let offset = buffer.length - 22; offset >= minimum; offset -= 1) {
    if (offset >= 0 && buffer.readUInt32LE(offset) === 0x06054b50) {
      eocdOffset = offset;
      break;
    }
  }
  if (eocdOffset < 0) {
    throw new CliError("package-invalid", "EOCD 记录缺失，不是合法 ZIP");
  }
  const diskNumber = buffer.readUInt16LE(eocdOffset + 4);
  const centralDisk = buffer.readUInt16LE(eocdOffset + 6);
  const entriesOnDisk = buffer.readUInt16LE(eocdOffset + 8);
  const totalEntries = buffer.readUInt16LE(eocdOffset + 10);
  const centralSize = buffer.readUInt32LE(eocdOffset + 12);
  const centralOffset = buffer.readUInt32LE(eocdOffset + 16);
  if (diskNumber !== 0 || centralDisk !== 0 || entriesOnDisk !== totalEntries) {
    throw new CliError("package-invalid", "不支持分卷 ZIP");
  }
  if (totalEntries > limits.maxEntries) {
    throw new CliError(
      "package-limit-exceeded",
      `ZIP 条目数 ${totalEntries} 超过上限 ${limits.maxEntries}`,
    );
  }
  if (centralOffset + centralSize > buffer.length || centralOffset < 0) {
    throw new CliError("package-invalid", "中央目录越界");
  }

  const entries: ZipReadEntry[] = [];
  const nodes = new Map<string, "file" | "dir">();
  let cursor = centralOffset;
  let totalUnpacked = 0;
  for (let index = 0; index < totalEntries; index += 1) {
    if (cursor + 46 > buffer.length || buffer.readUInt32LE(cursor) !== 0x02014b50) {
      throw new CliError("package-invalid", "中央目录条目损坏");
    }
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
    if (recordEnd > buffer.length) {
      throw new CliError("package-invalid", "中央目录条目越界");
    }
    if ((flags & 0x0001) !== 0) {
      throw new CliError("package-entry-type", "ZIP 条目使用加密，不在受支持格式内");
    }
    if (method !== 0 && method !== 8) {
      throw new CliError("package-entry-type", `条目使用不支持的压缩法 ${method}`);
    }
    const rawName = buffer.subarray(cursor + 46, cursor + 46 + nameLength).toString("utf8");
    const { path, isDir } = validateZipEntryName(rawName, limits.maxPathLength);
    validateUnixMode(madeBy, externalAttributes, isDir, path);
    checkZipLayout(path, isDir, limits);
    recordNode(nodes, path, isDir ? "dir" : "file");
    if (declaredSize > limits.maxFileBytes) {
      throw new CliError(
        "package-limit-exceeded",
        `条目 ${path} 声明大小 ${declaredSize} 超过单文件上限 ${limits.maxFileBytes}`,
      );
    }
    if (path === "plugin.json" && declaredSize > limits.maxManifestBytes) {
      throw new CliError(
        "package-limit-exceeded",
        `plugin.json 超过清单大小上限 ${limits.maxManifestBytes}`,
      );
    }
    if (isDir && declaredSize !== 0) {
      throw new CliError("package-invalid", `目录条目 ${path} 不应携带文件内容`);
    }
    totalUnpacked += isDir ? 0 : declaredSize;
    if (totalUnpacked > limits.maxUnpackedBytes) {
      throw new CliError(
        "package-limit-exceeded",
        `解压总大小超过上限 ${limits.maxUnpackedBytes} 字节`,
      );
    }
    if (localOffset + 30 > buffer.length || buffer.readUInt32LE(localOffset) !== 0x04034b50) {
      throw new CliError("package-invalid", `条目 ${path} 的本地文件头损坏`);
    }
    const localNameLength = buffer.readUInt16LE(localOffset + 26);
    const localExtraLength = buffer.readUInt16LE(localOffset + 28);
    const localName = buffer
      .subarray(localOffset + 30, localOffset + 30 + localNameLength)
      .toString("utf8");
    if (localName !== rawName) {
      throw new CliError("package-invalid", `条目 ${path} 的本地文件名与中央目录不一致`);
    }
    const dataStart = localOffset + 30 + localNameLength + localExtraLength;
    const dataEnd = dataStart + compressedSize;
    if (dataEnd > buffer.length) {
      throw new CliError("package-invalid", `条目 ${path} 的数据越界`);
    }
    const compressed = buffer.subarray(dataStart, dataEnd);
    let data: Buffer;
    if (isDir) {
      data = Buffer.alloc(0);
    } else if (method === 0) {
      if (compressedSize !== declaredSize) {
        throw new CliError("package-invalid", `条目 ${path} 的存储大小与声明不符`);
      }
      data = Buffer.from(compressed);
    } else {
      try {
        data = inflateRawSync(compressed, { maxOutputLength: limits.maxFileBytes });
      } catch (error) {
        throw new CliError(
          "package-invalid",
          `条目 ${path} 解压失败：${error instanceof Error ? error.message : String(error)}`,
        );
      }
    }
    if (data.length !== declaredSize) {
      throw new CliError("package-invalid", `条目 ${path} 实际大小与声明不符`);
    }
    if (crc32(data) !== expectedCrc) {
      throw new CliError("package-invalid", `条目 ${path} CRC32 校验失败`);
    }
    entries.push({
      path,
      isDir,
      size: declaredSize,
      compressedSize,
      crc32: expectedCrc,
      data,
    });
    cursor = recordEnd;
  }
  if (cursor > centralOffset + centralSize) {
    throw new CliError("package-invalid", "中央目录长度与声明不符");
  }
  return { entries, totalUnpacked };
}

/** 校验并标准化 ZIP 条目名，拒绝绝对路径、穿越段、保留设备名和过长时间。 */
export function validateZipEntryName(
  rawName: string,
  maxPathLength = 200,
): { path: string; isDir: boolean } {
  if (rawName.length === 0 || rawName.startsWith("\ufeff")) {
    throw new CliError("package-path-invalid", "ZIP 条目名为空或带 BOM");
  }
  if (
    rawName.startsWith("/") ||
    rawName.includes("\\") ||
    rawName.includes(":") ||
    rawName.includes("\0")
  ) {
    throw new CliError("package-path-invalid", `ZIP 条目路径非法：${rawName}`);
  }
  const isDir = rawName.endsWith("/");
  const trimmed = isDir ? rawName.slice(0, -1) : rawName;
  if (trimmed.length === 0 || trimmed.endsWith("/")) {
    throw new CliError("package-path-invalid", `ZIP 条目路径非法：${rawName}`);
  }
  for (const segment of trimmed.split("/")) {
    if (segment.length === 0 || segment === "." || segment === "..") {
      throw new CliError("package-path-invalid", `ZIP 条目包含非法路径段：${rawName}`);
    }
    if (segment.startsWith(" ") || segment.endsWith(" ") || segment.endsWith(".")) {
      throw new CliError("package-path-invalid", `ZIP 条目路径段首尾非法：${rawName}`);
    }
    if (isWindowsReservedName(segment)) {
      throw new CliError("package-path-invalid", `ZIP 条目使用 Windows 保留设备名：${rawName}`);
    }
  }
  const limit = Math.min(maxPathLength, 200);
  if ([...trimmed].length > limit) {
    throw new CliError("package-path-invalid", `ZIP 条目路径超过长度上限：${rawName}`);
  }
  return { path: trimmed, isDir };
}

/** 检查 Windows 保留设备名，包含带扩展名写法（如 CON.txt）。 */
function isWindowsReservedName(segment: string): boolean {
  const base = segment.split(".")[0]?.toUpperCase() ?? "";
  return (
    base === "CON" ||
    base === "PRN" ||
    base === "AUX" ||
    base === "NUL" ||
    /^COM[1-9]$/u.test(base) ||
    /^LPT[1-9]$/u.test(base)
  );
}

/** 拒绝符号链接、设备、置位 setuid/setgid 等非普通文件条目，保持与 P11 一致。 */
function validateUnixMode(
  madeBy: number,
  externalAttributes: number,
  isDir: boolean,
  path: string,
): void {
  if ((madeBy >>> 8) !== 3 && (madeBy >>> 8) !== 19) return;
  const unixMode = (externalAttributes >>> 16) & 0xffff;
  if (unixMode === 0) return;
  if ((unixMode & 0o6000) !== 0) {
    throw new CliError("package-entry-type", `条目 ${path} 携带特殊权限位，不在受支持格式内`);
  }
  const fileType = unixMode & 0o170000;
  if (fileType === 0o120000) {
    throw new CliError("package-entry-type", `条目 ${path} 是符号链接，不在受支持格式内`);
  }
  if (fileType !== 0 && fileType !== 0o100000 && fileType !== 0o040000) {
    throw new CliError("package-entry-type", `条目 ${path} 不是普通文件或目录`);
  }
  if (isDir && fileType === 0o100000) {
    throw new CliError("package-entry-type", `条目 ${path} 的目录类型与名称不一致`);
  }
  if (!isDir && fileType === 0o040000) {
    throw new CliError("package-entry-type", `条目 ${path} 的文件类型与名称不一致`);
  }
}

/** 校验包内布局：根部仅允许固定元数据文件，子目录仅 dist/assets/locales。 */
export function checkZipLayout(path: string, isDir: boolean, limits: PackageLimits): void {
  if (path === "plugin.json" || path === "README.md" || path === "icon.png" || path === "icon.webp") {
    if (isDir) {
      throw new CliError("package-layout", `包根文件 ${path} 不能是目录`);
    }
    return;
  }
  const [root, ...rest] = path.split("/");
  if (root !== "dist" && root !== "assets" && root !== "locales") {
    throw new CliError("package-layout", `包内不允许顶层路径 ${path}`);
  }
  if (rest.length === 0) {
    if (!isDir) {
      throw new CliError("package-layout", `包内 ${root} 必须是目录`);
    }
    return;
  }
  if (isDir) return;
  const lower = path.toLowerCase();
  for (const extension of FORBIDDEN_EXTENSIONS) {
    if (lower.endsWith(`.${extension}`)) {
      throw new CliError("package-entry-type", `包内条目 ${path} 的类型不被接受（.${extension}）`);
    }
  }
  if (root === "dist" && !path.endsWith(".js")) {
    throw new CliError("package-entry-type", `dist 目录只接受 .js 文件：${path}`);
  }
  if (path.includes("\u0000")) {
    throw new CliError("package-path-invalid", `包内条目 ${path} 含非法字符`);
  }
  if (limits.maxPathLength <= 0) {
    throw new CliError("package-limit-exceeded", "路径长度上限配置非法");
  }
}

/** 登记大小写不敏感路径节点，拒绝重复条目、大小写冲突与文件/目录同名。 */
function recordNode(nodes: Map<string, "file" | "dir">, path: string, kind: "file" | "dir"): void {
  const segments = path.split("/");
  for (let depth = 1; depth < segments.length; depth += 1) {
    const prefix = segments.slice(0, depth).join("/").toLowerCase();
    const existing = nodes.get(prefix);
    if (existing === "file") {
      throw new CliError("package-entry-conflict", "包内存在文件与目录同名冲突");
    }
    if (existing === undefined) nodes.set(prefix, "dir");
  }
  const key = path.toLowerCase();
  const existing = nodes.get(key);
  if (existing === "file") {
    throw new CliError("package-entry-conflict", "包内存在重复条目或大小写冲突");
  }
  if (existing === "dir" && kind === "file") {
    throw new CliError("package-entry-conflict", "包内存在文件与目录同名冲突");
  }
  if (existing === undefined) nodes.set(key, kind);
}

/** 生成包报告使用的文件摘要列表，保持路径排序确定。 */
export function describeZipEntries(
  archive: ZipArchive,
): { path: string; size: number; sha256: string }[] {
  return archive.entries
    .filter((entry) => !entry.isDir)
    .map((entry) => ({ path: entry.path, size: entry.size, sha256: sha256Hex(entry.data) }))
    .sort((left, right) => comparePackagePaths(left.path, right.path));
}
