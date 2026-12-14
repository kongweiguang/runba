// @author kongweiguang

//! `runba install`：只通过宿主安装桥执行统一预检与确认，CLI 自身不写插件注册表或
//! 真实数据目录。输入为 `.runba` 或项目目录（先在系统临时目录生成包），预检后展示
//! 真实权限与差异，用户明确确认后把完整 required_approval 传回宿主确认。

import { existsSync, mkdtempSync, statSync } from "node:fs";
import { createInterface } from "node:readline";
import { tmpdir } from "node:os";
import { isAbsolute, join, relative, resolve } from "node:path";
import { CliError, isCliError } from "./errors.js";
import {
  assertPathInside,
  createTempDir,
  isInsideTempRoot,
  isRegularFile,
  realpathLoose,
  removeTempDir,
} from "./fs-utils.js";
import {
  assertInstallReceipt,
  assertPreflightReport,
  HostBridgeSession,
  resolveHostBridge,
  validateIsolatedRoot,
} from "./host-bridge.js";
import { isRunbaFile, packProject } from "./package.js";
import { readProject } from "./project.js";
import type {
  InstallReceiptView,
  InstallReport,
  PreflightReportView,
} from "./types.js";

export interface InstallOptions {
  readonly target: string;
  readonly isolatedRoot?: string;
  readonly hostBridge?: string;
  /** 仅测试显式启用随 CLI 分发的静态参考桥；默认安装路径只允许真实 runba-plugin-host。 */
  readonly referenceBridge?: boolean;
  readonly yes?: boolean;
  /** 文本输出回调；JSON 模式由调用方决定不打印，安装核心只返回结构化报告。 */
  readonly log?: (line: string) => void;
}

interface PreparedPackage {
  readonly packagePath: string;
  readonly cleanupDir?: string;
}

/** 把目录输入打包到系统临时目录，或直接使用已有 `.runba` 文件；绝不写宿主数据目录。 */
function prepareInstallPackage(target: string): PreparedPackage {
  const resolved = resolve(target);
  if (!existsSync(resolved)) {
    throw new CliError("not-found", `安装目标不存在：${resolved}`);
  }
  if (isRegularFile(resolved)) {
    if (!isRunbaFile(resolved)) {
      throw new CliError("invalid-package", `安装目标必须是 .runba 文件或插件项目目录：${resolved}`);
    }
    return { packagePath: resolved };
  }
  if (!statSync(resolved).isDirectory()) {
    throw new CliError("invalid-package", `安装目标不是文件或目录：${resolved}`);
  }
  const project = readProject(resolved);
  const tempRoot = createTempDir("install-package");
  try {
    const output = join(tempRoot, `${project.manifest.id}-${project.manifest.version}.runba`);
    const packed = packProject(project, { output });
    return { packagePath: packed.file, cleanupDir: tempRoot };
  } catch (error) {
    try {
      removeTempDir(tempRoot);
    } catch {
      // 打包失败清理临时目录失败不覆盖打包主错误。
    }
    throw error;
  }
}

/** 解析隔离根：显式参数必须在临时目录内；缺省自动创建临时目录供离线试用。 */
function resolveInstallIsolatedRoot(explicit?: string): { root: string; autoCreated: boolean } {
  if (explicit !== undefined) {
    return { root: validateIsolatedRoot(explicit).root, autoCreated: false };
  }
  const root = mkdtempSync(join(tmpdir(), "runba-cli-install-"));
  if (!isInsideTempRoot(root)) {
    throw new CliError("invalid-isolated-root", `自动隔离根不在系统临时目录内：${root}`);
  }
  return { root, autoCreated: true };
}

/** 在交互式终端询问确认；非 TTY 无法询问时由调用方要求显式 --yes。 */
async function askConfirmation(question: string): Promise<boolean> {
  if (process.stdin.isTTY !== true) {
    throw new CliError(
      "confirmation-required",
      "非交互模式安装需要显式传入 --yes 以确认预览中的全部权限",
      { exitCode: 2 },
    );
  }
  const rl = createInterface({ input: process.stdin, output: process.stdout });
  try {
    const answer = await new Promise<string>((resolvePromise) => {
      rl.question(question, (value) => resolvePromise(value));
    });
    const normalized = answer.trim().toLowerCase();
    return normalized === "y" || normalized === "yes" || normalized === "是";
  } finally {
    rl.close();
  }
}

/** 把预检报告格式化为人可读文本，明确展示真实权限与本地来源警告。 */
export function formatPreflightText(report: PreflightReportView): string[] {
  const lines: string[] = [];
  lines.push(`预检通过：${report.manifest.name} ${report.manifest.version} (${report.manifest.runtime})`);
  lines.push(`插件 ID：${report.manifest.id}`);
  lines.push(`来源：${report.source.kind} / ${report.source.origin}${report.source.official ? "（官方）" : "（本地来源）"}`);
  lines.push(`包摘要：${report.package.sha256}（${report.package.size} 字节，${report.package.file_count} 个文件）`);
  if (report.existing !== null && report.existing !== undefined) {
    lines.push(
      `已安装：${report.existing.version}（${report.existing.state}${report.existing.source_kind === undefined ? "" : `/${report.existing.source_kind}`}） → 将更新为 ${report.manifest.version}`,
    );
  }
  lines.push(`权限（${report.permissions.length}）：${report.required_approval.slice().sort().join(", ") || "无"}`);
  for (const detail of report.permissions) {
    lines.push(`  - ${detail.permission} [${detail.grant}/${detail.mediation}] ${detail.description}`);
  }
  const diff = report.permission_diff;
  lines.push(
    `权限差异：新增 [${diff.added.join(", ") || "无"}]；移除 [${diff.removed.join(", ") || "无"}]；保留 [${diff.unchanged.join(", ") || "无"}]；曾撤销 [${diff.previously_revoked.join(", ") || "无"}]`,
  );
  for (const warning of report.warnings) {
    lines.push(`警告：${warning}`);
  }
  return lines;
}

/** 把安装回执格式化为文本，报告实际宿主返回的版本、状态与隔离路径。 */
export function formatReceiptText(receipt: InstallReceiptView): string[] {
  return [
    `安装完成：${receipt.plugin_id} ${receipt.version}（状态 ${receipt.state}）`,
    `安装目录：${receipt.install_dir}`,
    `数据目录：${receipt.data_dir}`,
    `健康检查：${receipt.health_checked ? "宿主运行时健康检查通过" : "未执行运行时健康检查（测试参考桥或宿主未启用健康检查）"}`,
  ];
}

/** 清理 Windows `\\?\` 扩展路径前缀，仅用于校验与展示，不改变主机实际路径语义。 */
function normalizeReceiptPath(path: string): string {
  if (!/^\\\\\?\\/u.test(path)) return path;
  if (/^\\\\\?\\UNC\\/u.test(path)) return `\\\\${path.slice(8)}`;
  return path.slice(4);
}

/** 判断相对路径是否位于根目录内；Windows 上大小写不敏感，避免宿主规范化盘符后误判。 */
function isRelativeInside(rel: string): boolean {
  return rel !== "" && !rel.startsWith("..") && !isAbsolute(rel);
}

/** 验证宿主返回的路径都位于本次隔离根内，避免 CLI 误把外部路径当隔离结果展示。 */
function assertReceiptInsideRoot(root: string, receipt: InstallReceiptView): void {
  const rootReal = realpathLoose(root);
  for (const [label, rawPath] of [
    ["install_dir", receipt.install_dir],
    ["data_dir", receipt.data_dir],
  ] as const) {
    const path = normalizeReceiptPath(rawPath);
    if (!isAbsolute(path)) {
      throw new CliError("host-bridge-protocol", `宿主回执 ${label} 不是绝对路径：${path}`);
    }
    const pathReal = realpathLoose(path);
    const directInside = isRelativeInside(relative(root, path));
    const realInside = isRelativeInside(relative(rootReal, pathReal));
    if (!directInside && !realInside) {
      throw new CliError(
        "host-bridge-protocol",
        `宿主回执 ${label} 不在隔离根内：${path}（隔离根 ${root}）`,
      );
    }
    if (!isInsideTempRoot(pathReal)) {
      throw new CliError("host-bridge-protocol", `宿主回执 ${label} 不在系统临时目录内：${path}`);
    }
    // 保留 assertPathInside 作为防御性校验，确保相对路径计算不被异常前缀绕过。
    try {
      assertPathInside(rootReal, pathReal, "host-bridge-protocol");
    } catch {
      if (!directInside) {
        throw new CliError("host-bridge-protocol", `宿主回执路径越出隔离根：${path}`);
      }
    }
  }
}

/** 核对预检报告自身一致性：required_approval 必须等于清单权限集合，避免漏批准。 */
function validatePreflightConsistency(report: PreflightReportView): void {
  const manifestPermissions = [...report.manifest.permissions].sort();
  const required = [...report.required_approval].sort();
  if (
    manifestPermissions.length !== required.length ||
    manifestPermissions.some((permission, index) => permission !== required[index])
  ) {
    throw new CliError(
      "host-bridge-protocol",
      "宿主预检报告的 required_approval 与清单 permissions 不一致，拒绝继续确认",
    );
  }
}

/** 完整安装流程：准备包 → 宿主预检 → 展示权限 → 明确确认 → 宿主确认安装。 */
export async function installPackage(options: InstallOptions): Promise<InstallReport> {
  const log = options.log ?? (() => undefined);
  const isolated = resolveInstallIsolatedRoot(options.isolatedRoot);
  let prepared: PreparedPackage | undefined;
  let session: HostBridgeSession | undefined;
  try {
    prepared = prepareInstallPackage(options.target);
    const launch = resolveHostBridge(options.hostBridge, {
      ...(options.referenceBridge === true ? { reference: true } : {}),
    });
    if (launch.kind === "reference") {
      log("注意：正在使用测试专用静态参考桥，仅用于隔离测试，不代表真实宿主安装或运行时健康检查。");
    }
    session = new HostBridgeSession(launch, isolated.root);
    const preflightRaw = await session.request("preflight", {
      packagePath: prepared.packagePath,
    });
    const preflight = assertPreflightReport(preflightRaw);
    validatePreflightConsistency(preflight);
    for (const line of formatPreflightText(preflight)) log(line);
    let confirmed = options.yes === true;
    if (!confirmed) {
      confirmed = await askConfirmation("确认安装并批准上述全部权限？[y/N] ");
      if (!confirmed) {
        throw new CliError("cancelled", "用户取消安装，未写入任何插件数据");
      }
    }
    const receiptRaw = await session.request("confirm", {
      preflightId: preflight.preflight_id,
      approvedPermissions: [...preflight.required_approval],
    });
    const receipt = assertInstallReceipt(receiptRaw);
    if (receipt.plugin_id !== preflight.manifest.id || receipt.version !== preflight.manifest.version) {
      throw new CliError(
        "host-bridge-protocol",
        `宿主回执插件 ${receipt.plugin_id}@${receipt.version} 与预检 ${preflight.manifest.id}@${preflight.manifest.version} 不一致`,
      );
    }
    assertReceiptInsideRoot(isolated.root, receipt);
    const normalizedReceipt: InstallReceiptView = {
      ...receipt,
      install_dir: normalizeReceiptPath(receipt.install_dir),
      data_dir: normalizeReceiptPath(receipt.data_dir),
    };
    for (const line of formatReceiptText(normalizedReceipt)) log(line);
    log("说明：这是系统临时隔离根中的安装试验，不会写入正式 Runba 数据目录，也不会出现在桌面插件中心。");
    log("如需正式使用，请在桌面 Runba 插件中心导入该 .runba 或从市场安装，由插件中心完成正式预检确认与持久启用。");
    if (isolated.autoCreated) {
      log(`提示：本次使用自动创建的临时隔离根，可用 --isolated-root 指定固定临时目录以便检查。`);
    }
    return {
      ok: true,
      command: "install",
      isolatedRoot: isolated.root,
      hostBridge: launch.label,
      hostBridgeKind: launch.kind,
      preflight,
      receipt: normalizedReceipt,
    };
  } catch (error) {
    if (isCliError(error)) throw error;
    throw new CliError("install-failed", error instanceof Error ? error.message : String(error));
  } finally {
    if (session !== undefined) {
      await session.close().catch(() => undefined);
    }
    if (prepared?.cleanupDir !== undefined) {
      try {
        removeTempDir(prepared.cleanupDir);
      } catch {
        // 临时目录清理失败不覆盖安装结果；目录位于系统临时区。
      }
    }
  }
}
