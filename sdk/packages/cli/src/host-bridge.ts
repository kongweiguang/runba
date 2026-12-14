// @author kongweiguang

//! 宿主安装桥客户端：CLI 只通过长生命周期子进程的 NDJSON 协议执行 preflight 与
//! confirm，从而让 P11 内存中的预检令牌保持有效；CLI 自身绝不直接写宿主插件目录。
//! 默认只定位真实 runba-plugin-host（显式参数/环境变量、仓库构建产物、随安装发行
//! 的固定路径）；隔离参考桥只能通过 --reference-bridge 显式用于测试。

import { spawn } from "node:child_process";
import { existsSync, mkdirSync, statSync } from "node:fs";
import { createInterface } from "node:readline";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { CliError } from "./errors.js";
import { errorMessage, isInsideTempRoot, realpathLoose } from "./fs-utils.js";
import type {
  HostBridgeRequest,
  HostBridgeResponse,
  InstallReceiptView,
  PreflightReportView,
} from "./types.js";

export interface HostBridgeLaunch {
  readonly command: string;
  readonly args: readonly string[];
  readonly label: string;
  readonly kind: "explicit" | "repo-build" | "installed" | "reference";
}

export interface HostBridgeResolveOptions {
  /** 仅测试使用：显式选择随 CLI 分发的静态隔离参考桥，不得作为默认安装路径。 */
  readonly reference?: boolean;
  readonly env?: NodeJS.ProcessEnv;
  /** 测试可注入宿主桥所在目录；默认 dist 真实目录。 */
  readonly cliDir?: string;
  /** 测试可注入仓库根；null 表示禁用仓库构建产物搜索。 */
  readonly repoRoot?: string | null;
  readonly platform?: NodeJS.Platform;
}

export interface HostBridgeCandidate {
  readonly path: string;
  readonly source: "installed" | "repo-build";
}

export interface BridgeRootValidation {
  readonly root: string;
}

/** 校验隔离根：必须绝对、位于系统临时目录内、非根目录本身且不是普通文件。 */
export function validateIsolatedRoot(input: string): BridgeRootValidation {
  if (!isAbsolute(input)) {
    throw new CliError("invalid-isolated-root", "隔离根必须是绝对路径", { exitCode: 2 });
  }
  const resolved = resolve(input);
  if (!isInsideTempRoot(resolved)) {
    throw new CliError(
      "invalid-isolated-root",
      `隔离根必须位于系统临时目录内，拒绝写入真实或非临时目录：${resolved}`,
      { exitCode: 2 },
    );
  }
  if (existsSync(resolved) && !statSync(resolved).isDirectory()) {
    throw new CliError("invalid-isolated-root", `隔离根路径不是目录：${resolved}`);
  }
  mkdirSync(resolved, { recursive: true });
  const real = realpathLoose(resolved);
  if (!isInsideTempRoot(real)) {
    throw new CliError("invalid-isolated-root", `隔离根真实路径不在临时目录内：${real}`);
  }
  return { root: resolved };
}

/** 返回当前平台宿主桥可执行文件名候选；Windows 同时兼容带 .exe 与无后缀。 */
function hostBinaryNames(platform: NodeJS.Platform): string[] {
  return platform === "win32"
    ? ["runba-plugin-host.exe", "runba-plugin-host"]
    : ["runba-plugin-host"];
}

/** 推导当前 CLI 是否位于主仓内；仅当祖先存在 Cargo.toml 时才视为仓库构建环境。 */
function detectRepoRoot(cliDir: string): string | null {
  let cursor = resolve(cliDir);
  for (let depth = 0; depth < 8; depth += 1) {
    if (existsSync(join(cursor, "Cargo.toml"))) return cursor;
    const parent = dirname(cursor);
    if (parent === cursor) break;
    cursor = parent;
  }
  return null;
}

/** 生成随安装发行的可信固定路径候选；不扫描 PATH 或任意用户目录，减少误用风险。 */
function installedFixedCandidates(
  cliDir: string,
  platform: NodeJS.Platform,
  env: NodeJS.ProcessEnv,
): string[] {
  const names = hostBinaryNames(platform);
  const roots: string[] = [cliDir, join(cliDir, "..", "bin")];
  if (platform === "win32") {
    const programFiles = env["ProgramFiles"];
    if (programFiles !== undefined && programFiles !== "") {
      roots.push(join(programFiles, "Runba"));
    }
    const localAppData = env["LOCALAPPDATA"];
    if (localAppData !== undefined && localAppData !== "") {
      roots.push(join(localAppData, "Programs", "Runba"));
    }
  } else if (platform === "darwin") {
    roots.push(
      "/Applications/Runba.app/Contents/MacOS",
      "/Applications/Runba.app/Contents/Resources",
    );
  } else {
    roots.push("/usr/libexec/runba", "/usr/lib/runba", "/opt/runba");
  }
  const candidates: string[] = [];
  for (const root of roots) {
    for (const name of names) {
      const candidate = resolve(root, name);
      if (!candidates.includes(candidate)) candidates.push(candidate);
    }
  }
  return candidates;
}

/** 列出真实宿主桥候选项：仓库当前构建产物优先，其次随安装固定路径；不扫描 PATH。 */
export function hostBridgeCandidates(options: HostBridgeResolveOptions = {}): HostBridgeCandidate[] {
  const platform = options.platform ?? process.platform;
  const env = options.env ?? process.env;
  const cliDir = options.cliDir ?? dirname(fileURLToPath(import.meta.url));
  const candidates: HostBridgeCandidate[] = [];
  const repoRoot =
    options.repoRoot === undefined ? detectRepoRoot(cliDir) : options.repoRoot;
  if (repoRoot !== null) {
    const cargoTargetDir = env["CARGO_TARGET_DIR"];
    const targetRoots: string[] = [];
    if (cargoTargetDir !== undefined && cargoTargetDir.trim() !== "") {
      targetRoots.push(resolve(cargoTargetDir));
    }
    targetRoots.push(join(repoRoot, "target"));
    for (const targetRoot of targetRoots) {
      for (const profile of ["debug", "release"]) {
        for (const name of hostBinaryNames(platform)) {
          const candidate = resolve(targetRoot, profile, name);
          if (!candidates.some((item) => item.path === candidate)) {
            candidates.push({ path: candidate, source: "repo-build" });
          }
        }
      }
    }
  }
  for (const path of installedFixedCandidates(cliDir, platform, env)) {
    if (!candidates.some((item) => item.path === path)) {
      candidates.push({ path, source: "installed" });
    }
  }
  return candidates;
}

/** 把真实宿主桥文件路径转为子进程启动参数；JS 路径用当前 Node 启动，便于测试桥。 */
function launchForExecutable(path: string, kind: HostBridgeLaunch["kind"]): HostBridgeLaunch {
  if (!existsSync(path) || !statSync(path).isFile()) {
    throw new CliError(
      "host-bridge-unavailable",
      `指定的宿主安装桥不存在或不是普通文件：${path}\n请先构建真实宿主桥（cargo build -p runba-plugin-host），或通过 --host-bridge / RUNBA_HOST_BRIDGE 指定 runba-plugin-host 可执行文件。`,
    );
  }
  if (/\.(?:mjs|cjs|js)$/iu.test(path)) {
    return {
      command: process.execPath,
      args: [path, "plugin-bridge"],
      label: path,
      kind,
    };
  }
  return {
    command: path,
    args: ["plugin-bridge"],
    label: path,
    kind,
  };
}

/** 解析真实宿主安装桥：显式参数/环境变量优先，其次随安装固定路径与仓库构建产物。 */
export function resolveHostBridge(
  explicit?: string,
  options: HostBridgeResolveOptions = {},
): HostBridgeLaunch {
  const env = options.env ?? process.env;
  if (options.reference === true) {
    if (explicit !== undefined && explicit.trim() !== "") {
      throw new CliError(
        "invalid-option",
        "--reference-bridge 只能单独用于测试，不能与 --host-bridge 同时指定",
        { exitCode: 2 },
      );
    }
    const cliDir = options.cliDir ?? dirname(fileURLToPath(import.meta.url));
    const referenceScript = join(cliDir, "isolated-host-bridge.js");
    if (!existsSync(referenceScript)) {
      throw new CliError(
        "host-bridge-unavailable",
        `随 CLI 分发的测试参考桥缺失：${referenceScript}`,
      );
    }
    return {
      command: process.execPath,
      args: [referenceScript, "plugin-bridge"],
      label: "isolated-reference-bridge (test-only)",
      kind: "reference",
    };
  }
  const configured = explicit ?? env["RUNBA_HOST_BRIDGE"];
  if (configured !== undefined && configured.trim() !== "") {
    return launchForExecutable(resolve(configured), "explicit");
  }
  const candidates = hostBridgeCandidates(options);
  for (const candidate of candidates) {
    if (existsSync(candidate.path) && statSync(candidate.path).isFile()) {
      return launchForExecutable(candidate.path, candidate.source);
    }
  }
  throw new CliError(
    "host-bridge-unavailable",
    "未找到真实宿主安装桥 runba-plugin-host。\n" +
      "请先构建：cargo build -p runba-plugin-host\n" +
      "或显式指定：runba install <包> --host-bridge <runba-plugin-host 路径> --isolated-root <临时目录> --yes\n" +
      "也可设置环境变量 RUNBA_HOST_BRIDGE；正式桌面环境应从随安装发行的固定路径定位。",
    {
      details: [
        ...candidates.slice(0, 8).map((candidate) => `已检查：${candidate.path}`),
        "测试专用静态参考桥只能通过 --reference-bridge 显式选择，不会作为默认安装路径。",
      ],
    },
  );
}

interface PendingRequest {
  readonly resolve: (response: HostBridgeResponse) => void;
  readonly reject: (error: Error) => void;
  readonly timer: NodeJS.Timeout;
}

/** 持有一个宿主桥子进程，按请求 id 关联 NDJSON 响应并在退出时拒绝未完成调用。 */
export class HostBridgeSession {
  readonly launch: HostBridgeLaunch;
  readonly isolatedRoot: string;
  private readonly child;
  private readonly pending = new Map<string, PendingRequest>();
  private readonly stderrChunks: string[] = [];
  private nextId = 1;
  private closed = false;
  private exitInfo: { code: number | null; signal: NodeJS.Signals | null } | undefined;

  /** 启动宿主桥并传入隔离根；子进程只使用 stdio，不打开窗口或继承终端输入。 */
  constructor(launch: HostBridgeLaunch, isolatedRoot: string) {
    this.launch = launch;
    this.isolatedRoot = isolatedRoot;
    this.child = spawn(
      launch.command,
      [...launch.args, "--isolated-root", isolatedRoot],
      {
        stdio: ["pipe", "pipe", "pipe"],
        windowsHide: true,
        env: { ...process.env, RUNBA_ISOLATED_ROOT: isolatedRoot },
      },
    );
    const lines = createInterface({ input: this.child.stdout });
    lines.on("line", (line) => this.handleLine(line));
    this.child.stderr.setEncoding("utf8");
    this.child.stderr.on("data", (chunk: string) => {
      this.stderrChunks.push(chunk);
      if (this.stderrChunks.length > 20) this.stderrChunks.shift();
    });
    this.child.on("error", (error) => {
      this.failAll(new CliError("host-bridge-unavailable", `无法启动宿主桥：${error.message}`));
    });
    this.child.on("exit", (code, signal) => {
      this.exitInfo = { code, signal };
      const tail = this.stderrTail();
      this.failAll(
        new CliError(
          "host-bridge-exited",
          `宿主桥提前退出（code=${code ?? "null"} signal=${signal ?? "null"}）${tail === "" ? "" : `：${tail}`}`,
        ),
      );
    });
  }

  /** 收集最近 stderr 行用于错误提示，但限制长度避免把大段日志带入 CLI 输出。 */
  private stderrTail(): string {
    return this.stderrChunks.join("").trim().split(/\r?\n/u).slice(-3).join(" ");
  }

  /** 解析一行桥响应并按 id 唤醒等待者；坏 JSON 直接拒绝所有等待者。 */
  private handleLine(line: string): void {
    const trimmed = line.trim();
    if (trimmed === "") return;
    let parsed: HostBridgeResponse;
    try {
      parsed = JSON.parse(trimmed) as HostBridgeResponse;
    } catch (error) {
      this.failAll(new CliError("host-bridge-protocol", `宿主桥输出不是合法 JSON：${errorMessage(error)}`));
      return;
    }
    if (typeof parsed !== "object" || parsed === null || typeof (parsed as { id?: unknown }).id !== "string") {
      this.failAll(new CliError("host-bridge-protocol", "宿主桥响应缺少 id"));
      return;
    }
    const pending = this.pending.get(parsed.id);
    if (pending === undefined) return;
    clearTimeout(pending.timer);
    this.pending.delete(parsed.id);
    pending.resolve(parsed);
  }

  /** 失败时统一清理所有挂起请求，防止 CLI 在子进程异常后永久等待。 */
  private failAll(error: Error): void {
    for (const [id, pending] of this.pending) {
      clearTimeout(pending.timer);
      this.pending.delete(id);
      pending.reject(error);
    }
    if (this.closed) return;
  }

  /** 发送一条协议请求并等待关联响应；超时按 host-bridge-timeout 拒绝。 */
  async request(
    action: HostBridgeRequest["action"],
    payload: Omit<HostBridgeRequest, "id" | "action"> = {},
  ): Promise<unknown> {
    if (this.closed) {
      throw new CliError("host-bridge-closed", "宿主桥会话已关闭");
    }
    const id = String(this.nextId++);
    const request: HostBridgeRequest = { id, action, ...payload };
    const responsePromise = new Promise<HostBridgeResponse>((resolvePromise, rejectPromise) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rejectPromise(new CliError("host-bridge-timeout", `宿主桥请求 ${action} 超时`));
      }, 60_000);
      timer.unref?.();
      this.pending.set(id, { resolve: resolvePromise, reject: rejectPromise, timer });
    });
    try {
      this.child.stdin.write(`${JSON.stringify(request)}\n`);
    } catch (error) {
      const pending = this.pending.get(id);
      if (pending !== undefined) {
        clearTimeout(pending.timer);
        this.pending.delete(id);
      }
      throw new CliError("host-bridge-io", `写入宿主桥失败：${errorMessage(error)}`);
    }
    const response = await responsePromise;
    if (!response.ok) {
      throw new CliError(response.error.code, response.error.message, {
        details: response.error.retryable === true ? ["retryable"] : [],
      });
    }
    return response.result;
  }

  /** 关闭会话：先结束 stdin 让桥按 EOF 退出，超时后仅终止自己启动的子进程。 */
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    for (const [id, pending] of this.pending) {
      clearTimeout(pending.timer);
      this.pending.delete(id);
      pending.reject(new CliError("host-bridge-closed", "宿主桥会话已关闭"));
    }
    try {
      this.child.stdin.end();
    } catch {
      // 忽略关闭已退出管道时的错误。
    }
    if (this.exitInfo === undefined) {
      await new Promise<void>((resolvePromise) => {
        const timer = setTimeout(() => {
          try {
            this.child.kill();
          } catch {
            // 子进程可能已退出，忽略终止错误。
          }
          resolvePromise();
        }, 800);
        timer.unref?.();
        this.child.once("exit", () => {
          clearTimeout(timer);
          resolvePromise();
        });
      });
    }
  }
}

/** 校验宿主桥预检响应形状，避免界面把缺字段的报告当作真实权限确认。 */
export function assertPreflightReport(value: unknown): PreflightReportView {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new CliError("host-bridge-protocol", "宿主桥预检结果不是对象");
  }
  const record = value as Record<string, unknown>;
  if (
    typeof record["preflight_id"] !== "string" ||
    typeof record["manifest"] !== "object" ||
    record["manifest"] === null ||
    typeof record["package"] !== "object" ||
    record["package"] === null ||
    !Array.isArray(record["permissions"]) ||
    !Array.isArray(record["required_approval"]) ||
    !Array.isArray(record["warnings"])
  ) {
    throw new CliError("host-bridge-protocol", "宿主桥预检报告缺少 preflight_id/manifest/package/permissions/required_approval/warnings");
  }
  return value as PreflightReportView;
}

/** 校验宿主桥安装回执形状，确保 CLI 只报告宿主实际返回的结果。 */
export function assertInstallReceipt(value: unknown): InstallReceiptView {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new CliError("host-bridge-protocol", "宿主桥安装回执不是对象");
  }
  const record = value as Record<string, unknown>;
  if (
    typeof record["plugin_id"] !== "string" ||
    typeof record["version"] !== "string" ||
    typeof record["state"] !== "string" ||
    typeof record["install_dir"] !== "string" ||
    typeof record["data_dir"] !== "string"
  ) {
    throw new CliError("host-bridge-protocol", "宿主桥安装回执缺少 plugin_id/version/state/install_dir/data_dir");
  }
  return value as InstallReceiptView;
}

/** 确认宿主桥进程参数带有隔离根，供调试与测试核对调用契约。 */
export function bridgeCommandLine(launch: HostBridgeLaunch, isolatedRoot: string): string {
  return [launch.command, ...launch.args, "--isolated-root", isolatedRoot].join(" ");
}
