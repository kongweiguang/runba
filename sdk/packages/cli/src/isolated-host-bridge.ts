#!/usr/bin/env node
// @author kongweiguang

//! 测试专用隔离参考宿主桥（不是正式安装器）：实现与真实宿主相同的 NDJSON 预检/确认
//! 协议，但只允许写入系统临时目录下的 `<root>/runba-test/data/plugins`，且仅应通过
//! CLI `--reference-bridge` 在测试中显式选择。正式安装必须使用真实 runba-plugin-host。

import { randomBytes, randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline";
import {
  isHostCompatible,
  permissionPolicy,
} from "@runba/contracts";
import type { Manifest } from "@runba/contracts";
import { CliError, toCliError } from "./errors.js";
import {
  ensureDir,
  isInsideTempRoot,
  isRegularFile,
  parseJsonText,
  readBytes,
  sha256Hex,
  writeFileAtomic,
} from "./fs-utils.js";
import { validatePackageArchive } from "./package.js";
import { readZip } from "./zip.js";
import type { HostBridgeErrorBody, HostBridgeRequest, HostBridgeResponse } from "./types.js";
import { currentPlatformName } from "./sandbox.js";

const HOST_VERSION = "0.1.0";
const OFFICIAL_PLUGIN_IDS = new Set([
  "runba.calculator",
  "runba.code-helper",
  "runba.password",
  "runba.json-editor",
  "runba.qrcode",
  "runba.clipboard",
]);

interface PendingPreflight {
  readonly preflightId: string;
  readonly packagePath: string;
  readonly sha256: string;
  readonly size: number;
  readonly manifest: Manifest;
  readonly requiredApproval: readonly string[];
}

interface InstalledRecord {
  readonly id: string;
  readonly name: string;
  readonly version: string;
  readonly state: "active";
  readonly install_dir: string;
  readonly data_dir: string;
  readonly package_sha256: string;
  readonly package_size: number;
  readonly manifest: Manifest;
  readonly source: {
    readonly kind: string;
    readonly origin: string;
    readonly official: boolean;
    readonly publisher_id: string | null;
    readonly publisher_name: string | null;
  };
  readonly permissions: readonly string[];
  readonly approved_permissions: readonly string[];
  readonly installed_at_unix_ms: number;
  readonly updated_at_unix_ms: number;
  readonly epoch: number;
}

interface RegistryState {
  schemaVersion: 1;
  revision: number;
  epoch_watermarks: Record<string, number>;
  plugins: Record<string, InstalledRecord>;
}

interface BridgeContext {
  readonly root: string;
  readonly pluginsDir: string;
  readonly registryPath: string;
  readonly pending: Map<string, PendingPreflight>;
  registry: RegistryState;
}

/** 读取隔离目录参数并强制校验位于系统临时目录，防止误写正式数据。 */
function parseIsolatedRoot(argv: readonly string[]): string {
  let rootValue: string | undefined;
  const args = argv.filter((arg) => arg !== "plugin-bridge");
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index] ?? "";
    if (arg === "--isolated-root") {
      const next = args[index + 1];
      if (next === undefined || next.startsWith("--")) {
        throw new CliError("invalid-isolated-root", "--isolated-root 缺少绝对路径");
      }
      rootValue = next;
      index += 1;
    } else if (arg.startsWith("--isolated-root=")) {
      rootValue = arg.slice("--isolated-root=".length);
    } else {
      throw new CliError("invalid-argument", `未知参数：${arg}`);
    }
  }
  const raw = rootValue ?? process.env["RUNBA_ISOLATED_ROOT"];
  if (raw === undefined || raw.trim() === "") {
    throw new CliError("invalid-isolated-root", "必须提供 --isolated-root <系统临时目录内的绝对路径>");
  }
  const resolved = resolve(raw);
  if (!isAbsolute(resolved) || !isInsideTempRoot(resolved)) {
    throw new CliError(
      "invalid-isolated-root",
      `隔离根必须位于系统临时目录内：${resolved}`,
    );
  }
  if (existsSync(resolved) && !statSync(resolved).isDirectory()) {
    throw new CliError("invalid-isolated-root", `隔离根不是目录：${resolved}`);
  }
  mkdirSync(resolved, { recursive: true });
  return resolved;
}

/** 构造隔离存储布局：与 P06 `StoragePaths::under_root(Test, root)` 对齐。 */
function createBridgeContext(root: string): BridgeContext {
  const pluginsRoot = join(root, "runba-test", "data", "plugins");
  ensureDir(pluginsRoot);
  const registryPath = join(pluginsRoot, "registry.json");
  return {
    root,
    pluginsDir: pluginsRoot,
    registryPath,
    pending: new Map<string, PendingPreflight>(),
    registry: loadRegistry(registryPath),
  };
}

/** 读取隔离注册表；损坏时拒绝覆盖并保留原件，行为与 P11 的损坏保护一致。 */
function loadRegistry(path: string): RegistryState {
  if (!existsSync(path)) {
    return { schemaVersion: 1, revision: 0, epoch_watermarks: {}, plugins: {} };
  }
  const parsed = parseJsonText(readFileSync(path, "utf8"), "state-corrupt", "registry.json") as Partial<RegistryState>;
  if (
    typeof parsed !== "object" ||
    parsed === null ||
    parsed.schemaVersion !== 1 ||
    typeof parsed.revision !== "number" ||
    typeof parsed.plugins !== "object" ||
    parsed.plugins === null ||
    typeof parsed.epoch_watermarks !== "object" ||
    parsed.epoch_watermarks === null
  ) {
    throw new CliError("state-corrupt", "隔离注册表损坏，保留原件并拒绝写入");
  }
  return parsed as RegistryState;
}

/** 原子保存注册表，记录 revision 与授权代次水位。 */
function saveRegistry(context: BridgeContext): void {
  writeFileAtomic(context.registryPath, `${JSON.stringify(context.registry, null, 2)}\n`);
}

/** 生成权限展示明细，字段与 P11 PermissionDetail 保持一致。 */
function permissionDetails(manifest: Manifest) {
  return manifest.permissions.map((permission) => {
    const index = permission.indexOf(":");
    const base = index < 0 ? permission : permission.slice(0, index);
    const argument = index < 0 ? null : permission.slice(index + 1);
    const policy = permissionPolicy(base);
    if (policy === undefined) {
      throw new CliError("invalid-permission", `未知权限：${permission}`);
    }
    return {
      permission,
      base,
      argument,
      grant: policy.grant,
      mediation: policy.mediation,
      description: policy.description,
    };
  });
}

/** 校验平台与宿主兼容性，并在本地来源时提前拒绝官方保留 ID 接管。 */
function validatePackageCompatibility(manifest: Manifest): void {
  if (!manifest.platforms.includes(currentPlatformName())) {
    throw new CliError(
      "platform-unsupported",
      `插件不支持当前平台 ${currentPlatformName()}（声明：${manifest.platforms.join(", ")}）`,
    );
  }
  if (isHostCompatible(manifest.minHostVersion, HOST_VERSION) !== true) {
    throw new CliError(
      "host-incompatible",
      `插件要求宿主 ${manifest.minHostVersion}，当前隔离参考宿主为 ${HOST_VERSION}`,
    );
  }
  if (OFFICIAL_PLUGIN_IDS.has(manifest.id)) {
    throw new CliError(
      "official-id-takeover",
      `本地来源不能占用官方保留插件 ID：${manifest.id}`,
    );
  }
}

/** 预检本地 `.runba` 包并生成 P11 形状的 PreflightReport，不写入任何安装目录。 */
function handlePreflight(context: BridgeContext, request: HostBridgeRequest) {
  if (typeof request.packagePath !== "string" || request.packagePath.trim() === "") {
    throw new CliError("invalid-argument", "preflight 需要 packagePath");
  }
  const packagePath = resolve(request.packagePath);
  if (!isRegularFile(packagePath)) {
    throw new CliError("not-found", `找不到插件包：${packagePath}`);
  }
  const bytes = readBytes(packagePath, "io");
  const archive = readZip(bytes);
  const validated = validatePackageArchive(archive);
  const manifest = validated.manifest;
  validatePackageCompatibility(manifest);
  const sha256 = sha256Hex(bytes);
  const preflightId = randomUUID();
  const existing = context.registry.plugins[manifest.id];
  const oldPermissions = existing?.manifest.permissions ?? [];
  const newPermissions = manifest.permissions;
  const added = newPermissions.filter((permission) => !oldPermissions.includes(permission));
  const removed = oldPermissions.filter((permission) => !newPermissions.includes(permission));
  const unchanged = newPermissions.filter((permission) => oldPermissions.includes(permission));
  context.pending.set(preflightId, {
    preflightId,
    packagePath,
    sha256,
    size: bytes.length,
    manifest,
    requiredApproval: [...newPermissions],
  });
  return {
    preflight_id: preflightId,
    manifest,
    package: {
      sha256,
      size: bytes.length,
      file_count: archive.entries.filter((entry) => !entry.isDir).length,
      unpacked_size: archive.totalUnpacked,
    },
    source: {
      kind: "local",
      origin: packagePath.split(/[\\/]/u).pop() ?? packagePath,
      official: false,
      publisher_id: null,
      publisher_name: null,
    },
    permissions: permissionDetails(manifest),
    permission_diff: {
      added,
      removed,
      unchanged,
      previously_revoked: [],
    },
    existing: existing === undefined
      ? null
      : {
          version: existing.version,
          state: existing.state,
          source_kind: existing.source.kind,
          official: existing.source.official,
        },
    required_approval: [...newPermissions],
    warnings: [
      "本地来源，未匹配可信目录。",
      "测试专用隔离参考宿主桥：仅静态校验并写入系统临时目录；未执行 P12/P13 运行时健康检查，不代表真实宿主安装。",
    ],
    created_at_unix_ms: Date.now(),
  };
}

/** 确认安装：复核摘要与完整权限批准列表，旁路解包到隔离版本目录并原子更新注册表。 */
function handleConfirm(context: BridgeContext, request: HostBridgeRequest) {
  if (typeof request.preflightId !== "string") {
    throw new CliError("invalid-argument", "confirm 需要 preflightId");
  }
  const pending = context.pending.get(request.preflightId);
  if (pending === undefined) {
    throw new CliError("preflight-not-found", "预检令牌不存在或已失效，请重新预检");
  }
  if (!Array.isArray(request.approvedPermissions)) {
    throw new CliError("invalid-argument", "confirm 需要 approvedPermissions 完整数组");
  }
  let bytes: Buffer;
  try {
    bytes = readBytes(pending.packagePath, "io");
  } catch {
    context.pending.delete(pending.preflightId);
    throw new CliError("preflight-stale", "预检后包文件不可读取，请重新预检");
  }
  if (bytes.length !== pending.size || sha256Hex(bytes) !== pending.sha256) {
    context.pending.delete(pending.preflightId);
    throw new CliError("preflight-stale", "预检后包文件发生变化，请重新预检");
  }
  let validated: ReturnType<typeof validatePackageArchive>;
  try {
    validated = validatePackageArchive(readZip(bytes));
  } catch (error) {
    context.pending.delete(pending.preflightId);
    throw new CliError("preflight-stale", `预检后包内容不再合法：${toCliError(error).message}`);
  }
  if (
    validated.manifest.id !== pending.manifest.id ||
    validated.manifest.version !== pending.manifest.version
  ) {
    context.pending.delete(pending.preflightId);
    throw new CliError("preflight-stale", "预检后包清单发生变化，请重新预检");
  }
  validatePackageCompatibility(validated.manifest);
  const approved = request.approvedPermissions;
  const required = pending.requiredApproval;
  const approvedUnique = new Set(approved);
  const exactApproval =
    approved.length === approvedUnique.size &&
    approved.length === required.length &&
    approved.every((permission) => required.includes(permission));
  if (!exactApproval) {
    throw new CliError(
      "permissions-not-approved",
      "确认权限必须与清单权限集合完全一致，不能多、少或重复",
    );
  }
  const manifest = validated.manifest;
  const txn = randomBytes(4).toString("hex");
  const pluginRoot = join(context.pluginsDir, manifest.id);
  const versionsRoot = join(pluginRoot, "versions");
  const versionDir = join(versionsRoot, `${manifest.version}-${pending.sha256.slice(0, 12)}-${txn}`);
  const dataDir = join(pluginRoot, "data");
  const previous = context.registry.plugins[manifest.id];
  ensureDir(versionsRoot);
  ensureDir(dataDir);
  ensureDir(versionDir);
  try {
    const archive = readZip(bytes);
    for (const entry of archive.entries) {
      if (entry.isDir) continue;
      const target = join(versionDir, ...entry.path.split("/"));
      const rel = relative(versionDir, target);
      if (rel.startsWith("..") || isAbsolute(rel)) {
        throw new CliError("package-path-invalid", `拒绝越界条目 ${entry.path}`);
      }
      ensureDir(dirname(target));
      writeFileSync(target, entry.data, { flag: "wx" });
    }
    const now = Date.now();
    const watermarks = context.registry.epoch_watermarks;
    const previousEpoch = previous?.epoch ?? 0;
    const epoch = Math.max(watermarks[manifest.id] ?? 0, previousEpoch) + 1;
    const record: InstalledRecord = {
      id: manifest.id,
      name: manifest.name,
      version: manifest.version,
      state: "active",
      install_dir: versionDir,
      data_dir: dataDir,
      package_sha256: pending.sha256,
      package_size: pending.size,
      manifest,
      source: {
        kind: "local",
        origin: pending.packagePath.split(/[\\/]/u).pop() ?? pending.packagePath,
        official: false,
        publisher_id: null,
        publisher_name: null,
      },
      permissions: [...manifest.permissions],
      approved_permissions: [...approved],
      installed_at_unix_ms: previous?.installed_at_unix_ms ?? now,
      updated_at_unix_ms: now,
      epoch,
    };
    const nextRegistry: RegistryState = {
      schemaVersion: 1,
      revision: context.registry.revision + 1,
      epoch_watermarks: { ...watermarks, [manifest.id]: epoch },
      plugins: { ...context.registry.plugins, [manifest.id]: record },
    };
    context.registry = nextRegistry;
    saveRegistry(context);
    context.pending.delete(pending.preflightId);
    if (previous !== undefined && previous.install_dir !== versionDir) {
      const oldRelative = relative(versionsRoot, previous.install_dir);
      if (!oldRelative.startsWith("..") && !isAbsolute(oldRelative)) {
        try {
          rmSync(previous.install_dir, { recursive: true, force: true });
        } catch {
          // 旧版本清理失败不影响已提交的新版本，可由后续 GC 再处理。
        }
      }
    }
    const effectiveGranted = approved.filter((permission) => {
      const base = permission.split(":")[0] ?? permission;
      return permissionPolicy(base)?.grant === "install";
    });
    return {
      plugin_id: manifest.id,
      version: manifest.version,
      previous_version: previous?.version ?? null,
      state: "active",
      install_dir: versionDir,
      data_dir: dataDir,
      source: record.source,
      authorization: {
        declared: [...manifest.permissions],
        install_approved: [...approved],
        runtime_granted: [],
        revoked: [],
        effective_granted: effectiveGranted,
        effective: true,
        epoch,
      },
      health_checked: false,
      committed_at_unix_ms: now,
    };
  } catch (error) {
    try {
      if (existsSync(versionDir)) rmSync(versionDir, { recursive: true, force: true });
    } catch {
      // 清理失败不覆盖主错误，目录位于隔离临时根内。
    }
    if (error instanceof CliError) throw error;
    throw new CliError("io", `隔离安装写入失败：${toCliError(error).message}`);
  }
}

/** 处理单条 NDJSON 请求，确保错误也按协议返回稳定 code 而不是堆栈。 */
async function handleRequest(context: BridgeContext, request: HostBridgeRequest): Promise<HostBridgeResponse> {
  try {
    if (typeof request !== "object" || request === null || typeof request.id !== "string") {
      throw new CliError("invalid-request", "请求缺少 id");
    }
    if (request.action === "preflight") {
      return { id: request.id, ok: true, result: handlePreflight(context, request) };
    }
    if (request.action === "confirm") {
      return { id: request.id, ok: true, result: handleConfirm(context, request) };
    }
    if (request.action === "shutdown") {
      setImmediate(() => process.exit(0));
      return { id: request.id, ok: true, result: { stopped: true } };
    }
    throw new CliError("invalid-action", `未知桥动作：${String((request as { action?: unknown }).action)}`);
  } catch (error) {
    const cliError = toCliError(error);
    const body: HostBridgeErrorBody = { code: cliError.code, message: cliError.message };
    return { id: typeof request?.id === "string" ? request.id : "0", ok: false, error: body };
  }
}

/** 启动隔离参考桥：从 stdin 读取 NDJSON 行并按顺序响应，EOF 时正常退出。 */
function main(): void {
  let context: BridgeContext;
  try {
    const root = parseIsolatedRoot(process.argv.slice(2));
    context = createBridgeContext(root);
  } catch (error) {
    const cliError = toCliError(error);
    process.stderr.write(`${cliError.code}: ${cliError.message}\n`);
    process.exit(2);
  }
  const rl = createInterface({ input: process.stdin });
  let chain = Promise.resolve();
  rl.on("line", (line) => {
    if (line.trim() === "") return;
    chain = chain.then(async () => {
      let request: HostBridgeRequest;
      try {
        request = JSON.parse(line) as HostBridgeRequest;
      } catch (error) {
        const response: HostBridgeResponse = {
          id: "0",
          ok: false,
          error: { code: "invalid-json", message: `请求不是合法 JSON：${toCliError(error).message}` },
        };
        process.stdout.write(`${JSON.stringify(response)}\n`);
        return;
      }
      const response = await handleRequest(context, request);
      process.stdout.write(`${JSON.stringify(response)}\n`);
    });
  });
  rl.on("close", () => {
    void chain.finally(() => process.exit(0));
  });
}

/** 入口判断兼容符号链接与 npm 安装路径，只有直接执行桥脚本时才启动 NDJSON 服务。 */
function isMainModule(): boolean {
  const entry = process.argv[1];
  if (entry === undefined) return false;
  try {
    return realpathSync(entry) === realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return /isolated-host-bridge\.(?:js|ts)$/u.test(entry);
  }
}

if (isMainModule()) {
  main();
}
