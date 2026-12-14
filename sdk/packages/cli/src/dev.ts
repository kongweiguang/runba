// @author kongweiguang

//! `runba dev`：轮询项目目录实现跨平台目录热重载，每次重建后运行权限模拟的
//! 命令冒烟并记录脱敏宿主调用日志。这里不依赖文件系统事件或系统跟踪，轮询间隔
//! 可控，构建失败保留上一次成功信息并在下次修改后重试。

import { lstatSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { buildProject, verifyBuiltArtifacts } from "./build.js";
import { CliError, toCliError } from "./errors.js";
import { readText } from "./fs-utils.js";
import { commandSimulatedGrants, describePermissionLine, simulatePermissions } from "./permissions.js";
import { readProject } from "./project.js";
import {
  createRequest,
  createSandboxState,
  preferredContextKind,
  runScriptCommand,
  sampleContext,
} from "./sandbox.js";
import type { ContextKind, ManifestCommand, Output } from "./contracts.js";
import type { BuildArtifact, PermissionSimulation, ProjectInfo } from "./types.js";

export type DevEvent =
  | {
      readonly type: "permissions";
      readonly simulation: PermissionSimulation;
      readonly commandGrants: readonly { readonly commandId: string; readonly grants: readonly string[] }[];
      readonly lines: readonly string[];
    }
  | {
      readonly type: "reload";
      readonly generation: number;
      readonly ok: boolean;
      readonly changed: readonly string[];
      readonly artifacts: readonly BuildArtifact[];
      readonly checks: readonly string[];
      readonly warnings: readonly string[];
      readonly error?: { readonly code: string; readonly message: string };
    }
  | {
      readonly type: "watch";
      readonly intervalMs: number;
      readonly projectRoot: string;
    }
  | {
      readonly type: "command";
      readonly generation: number;
      readonly commandId: string;
      readonly runtime: string;
      readonly status: "ok" | "built" | "error" | "cancelled";
      readonly detail: string;
      readonly output?: unknown;
    }
  | {
      readonly type: "host-call";
      readonly generation: number;
      readonly method: string;
      readonly ok: boolean;
      readonly code?: string;
    }
  | {
      readonly type: "script-log";
      readonly generation: number;
      readonly level: string;
      readonly message: string;
    };

export interface DevOptions {
  readonly dir?: string;
  readonly commandId?: string;
  readonly input?: string;
  readonly contextKind?: ContextKind;
  readonly grant?: readonly string[];
  readonly deny?: readonly string[];
  readonly intervalMs?: number;
  readonly once?: boolean;
  readonly maxReloads?: number;
  readonly timeoutMs?: number;
  readonly nshBin?: string;
  readonly dialogConfirm?: boolean;
  readonly signal?: AbortSignal;
  readonly onEvent?: (event: DevEvent) => void;
}

interface SourceSnapshot {
  readonly files: Map<string, string>;
}

/** 采集项目源文件指纹，排除构建产物与依赖目录；变化检测只用 mtime+size，开销低。 */
function snapshotProject(root: string): SourceSnapshot {
  const files = new Map<string, string>();
  const ignoreDirs = new Set([
    "node_modules",
    "dist",
    ".git",
    ".nsh",
    ".runba",
    ".runba-dev",
    "target",
    "test",
    "tests",
  ]);
  const visit = (directory: string, relDir: string): void => {
    let entries: string[];
    try {
      entries = readdirSync(directory);
    } catch {
      return;
    }
    for (const name of entries) {
      if (ignoreDirs.has(name)) continue;
      if (name.endsWith(".runba")) continue;
      const full = join(directory, name);
      const rel = relDir === "" ? name : `${relDir}/${name}`;
      let stat;
      try {
        stat = lstatSync(full);
      } catch {
        continue;
      }
      if (stat.isDirectory()) {
        visit(full, rel);
      } else if (stat.isFile()) {
        files.set(rel, `${stat.mtimeMs}:${stat.size}`);
      }
    }
  };
  visit(root, "");
  return { files };
}

/** 比较两次源码快照，返回新增/删除/修改的相对路径，供 reload 日志展示。 */
function changedFiles(previous: SourceSnapshot, next: SourceSnapshot): string[] {
  const changed: string[] = [];
  for (const [path, fingerprint] of next.files) {
    if (previous.files.get(path) !== fingerprint) changed.push(path);
  }
  for (const path of previous.files.keys()) {
    if (!next.files.has(path)) changed.push(path);
  }
  return changed.sort();
}

/** 解析命令选用的上下文；显式 --input 与 --context 优先，否则按命令 accepts 取首项。 */
function contextForDev(
  command: ManifestCommand,
  input: string | undefined,
  kind: ContextKind | undefined,
): { kind: ContextKind; context: ReturnType<typeof sampleContext> } {
  const selected: ContextKind =
    kind !== undefined
      ? kind
      : input !== undefined
        ? command.accepts.includes("text")
          ? "text"
          : preferredContextKind(command)
        : preferredContextKind(command);
  if (!command.accepts.includes(selected)) {
    throw new CliError(
      "unsupported-context",
      `命令 ${command.id} 不接受上下文 ${selected}（允许：${command.accepts.join(", ")}）`,
    );
  }
  return { kind: selected, context: sampleContext(selected, input) };
}

/** 对开发输出做最小脱敏：敏感文本只报告长度，避免日志复制密码或剪贴板正文。 */
function redactOutput(output: Output): unknown {
  if (output.kind === "none") return { kind: "none" };
  if (output.kind === "text") {
    if (output.sensitive === true) {
      return { kind: "text", sensitive: true, chars: [...output.text].length, text: "[敏感结果已隐藏]" };
    }
    return { kind: "text", text: output.text, ...(output.sensitive === false ? { sensitive: false } : {}) };
  }
  return {
    kind: "items",
    count: output.items.length,
    items: output.items.map((item) => {
      const view: Record<string, unknown> = {
        title: item.sensitive === true ? "[敏感行]" : item.title,
        actions: item.actions?.length ?? 0,
      };
      if (item.sensitive === false) view["sensitive"] = false;
      if (item.sensitive === true) view["sensitive"] = true;
      if (item.subtitle !== undefined && item.sensitive !== true) view["subtitle"] = item.subtitle;
      return view;
    }),
  };
}

interface CycleResult {
  readonly report: ProjectInfo;
  readonly artifacts: readonly BuildArtifact[];
  readonly simulation: PermissionSimulation;
  readonly commandGrants: readonly { readonly commandId: string; readonly grants: readonly string[] }[];
}

interface CycleContext {
  readonly root: string;
  readonly options: DevOptions;
  readonly state: ReturnType<typeof createSandboxState>;
  readonly emit: (event: DevEvent) => void;
  generation: number;
}

/** 执行一次构建与可选命令冒烟；构建或命令失败抛 CliError，由轮询循环决定是否继续。 */
async function runCycle(
  context: CycleContext,
  changed: readonly string[],
): Promise<CycleResult> {
  const project = readProject(context.root);
  const built = buildProject(project, {
    write: true,
    ...(context.options.nshBin === undefined ? {} : { nshBin: context.options.nshBin }),
  });
  verifyBuiltArtifacts(project, built);
  const simulation = simulatePermissions(project.manifest, {
    ...(context.options.grant === undefined ? {} : { grant: context.options.grant }),
    ...(context.options.deny === undefined ? {} : { deny: context.options.deny }),
    defaultGrantAll: false,
  });
  const commandGrants = project.manifest.commands.map((command) => ({
    commandId: command.id,
    grants: commandSimulatedGrants(project.manifest, command, simulation),
  }));
  context.generation += 1;
  context.emit({
    type: "reload",
    generation: context.generation,
    ok: true,
    changed,
    artifacts: built.artifacts,
    checks: built.checks,
    warnings: built.warnings,
  });
  if (context.options.commandId !== undefined) {
    await runDevCommand(context, project, built.artifacts, simulation, commandGrants);
  }
  return {
    report: project,
    artifacts: built.artifacts,
    simulation,
    commandGrants,
  };
}

/** 在单次重载后执行指定命令：script/nsh instant 走 VM 沙箱，action 展示声明动作，NSH view 仅报告构建完成。 */
async function runDevCommand(
  context: CycleContext,
  project: ProjectInfo,
  artifacts: readonly BuildArtifact[],
  simulation: PermissionSimulation,
  commandGrants: readonly { readonly commandId: string; readonly grants: readonly string[] }[],
): Promise<void> {
  const commandId = context.options.commandId as string;
  const command = project.manifest.commands.find((item) => item.id === commandId);
  if (command === undefined) {
    throw new CliError(
      "unknown-command",
      `找不到命令 ${commandId}；可用命令：${project.manifest.commands.map((item) => item.id).join(", ")}`,
    );
  }
  if (project.manifest.runtime === "action") {
    context.emit({
      type: "command",
      generation: context.generation,
      commandId,
      runtime: "action",
      status: "ok",
      detail: `声明式动作 ${command.actions?.length ?? 0} 个`,
      output: command.actions ?? [],
    });
    return;
  }
  const isNshView = project.manifest.runtime === "nsh" && command.mode === "view";
  if (isNshView) {
    const artifact = artifacts.find((item) => item.role === "entry");
    context.emit({
      type: "command",
      generation: context.generation,
      commandId,
      runtime: "nsh",
      status: "built",
      detail:
        artifact === undefined
          ? "NSH 入口未构建"
          : `已重新构建 NSH 入口 ${artifact.output}（${artifact.bytes} 字节）；视图渲染由宿主 NSH 面板完成`,
    });
    return;
  }
  const role = project.manifest.runtime === "nsh" && command.mode === "instant" ? "instantEntry" : "entry";
  const artifact = artifacts.find((item) => item.role === role);
  if (artifact === undefined) {
    throw new CliError("missing-artifact", `找不到 ${role} 构建产物`);
  }
  const code = readText(join(project.root, ...artifact.output.split("/")), "invalid-artifact");
  const { context: requestContext } = contextForDev(
    command,
    context.options.input,
    context.options.contextKind,
  );
  const request = createRequest(project.manifest, command, requestContext, {
    ...(context.options.timeoutMs === undefined ? {} : { timeoutMs: context.options.timeoutMs }),
  });
  const grants =
    commandGrants.find((item) => item.commandId === commandId)?.grants ??
    commandSimulatedGrants(project.manifest, command, simulation);
  const hostStart = context.state.hostCalls.length;
  const logStart = context.state.logs.length;
  const result = await runScriptCommand({
    code,
    manifest: project.manifest,
    command,
    request,
    grants,
    state: context.state,
    ...(context.options.timeoutMs === undefined ? {} : { timeoutMs: context.options.timeoutMs }),
    ...(context.options.dialogConfirm === undefined ? {} : { dialogConfirm: context.options.dialogConfirm }),
  });
  for (const entry of context.state.hostCalls.slice(hostStart)) {
    context.emit({
      type: "host-call",
      generation: context.generation,
      method: entry.method,
      ok: entry.ok,
      ...(entry.code === undefined ? {} : { code: entry.code }),
    });
  }
  for (const entry of context.state.logs.slice(logStart)) {
    context.emit({
      type: "script-log",
      generation: context.generation,
      level: entry.level,
      message: entry.message,
    });
  }
  if (result.response.status === "ok") {
    context.emit({
      type: "command",
      generation: context.generation,
      commandId,
      runtime: project.manifest.runtime,
      status: "ok",
      detail: "命令返回 ok",
      output: redactOutput(result.response.output),
    });
    return;
  }
  if (result.response.status === "error") {
    context.emit({
      type: "command",
      generation: context.generation,
      commandId,
      runtime: project.manifest.runtime,
      status: "error",
      detail: `${result.response.error.code}: ${result.response.error.message}`,
    });
    throw new CliError(
      result.response.error.code,
      `命令 ${commandId} 执行失败：${result.response.error.message}`,
    );
  }
  context.emit({
    type: "command",
    generation: context.generation,
    commandId,
    runtime: project.manifest.runtime,
    status: "cancelled",
    detail: `执行被取消：${result.response.cancelReason}`,
  });
  throw new CliError("cancelled", `命令 ${commandId} 被取消：${result.response.cancelReason}`);
}

/** 可中断的等待：按固定间隔轮询源码变化，收到取消信号后立即返回 false。 */
function sleep(ms: number, signal?: AbortSignal): Promise<boolean> {
  return new Promise((resolvePromise) => {
    if (signal?.aborted === true) {
      resolvePromise(false);
      return;
    }
    const cleanup = (): void => signal?.removeEventListener("abort", onAbort);
    const onAbort = (): void => {
      clearTimeout(timer);
      cleanup();
      resolvePromise(false);
    };
    const timer = setTimeout(() => {
      cleanup();
      resolvePromise(true);
    }, ms);
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

/** 启动开发会话：先完成一次构建/冒烟，再轮询目录并在变化后热重载。 */
export async function runDev(options: DevOptions = {}): Promise<{ readonly generations: number }> {
  const root = readProject(options.dir).root;
  const emit = (event: DevEvent): void => {
    options.onEvent?.(event);
  };
  if (options.intervalMs !== undefined && (!Number.isFinite(options.intervalMs) || options.intervalMs < 50)) {
    throw new CliError("invalid-option", "--interval 必须是不小于 50 的毫秒数", { exitCode: 2 });
  }
  if (
    options.maxReloads !== undefined &&
    (!Number.isInteger(options.maxReloads) || options.maxReloads < 1)
  ) {
    throw new CliError("invalid-option", "--max-reloads 必须是正整数", { exitCode: 2 });
  }
  const intervalMs = options.intervalMs ?? 300;
  const context: CycleContext = {
    root,
    options,
    state: createSandboxState(),
    emit,
    generation: 0,
  };
  let previous = snapshotProject(root);
  let successfulBuilds = 0;
  let lastPermissionsKey = "";

  /** 仅在权限模拟实际变化时输出一次，避免每次热重载重复刷屏。 */
  const emitPermissions = (
    project: ProjectInfo,
    simulation: PermissionSimulation,
    commandGrants: readonly { readonly commandId: string; readonly grants: readonly string[] }[],
  ): void => {
    const key = JSON.stringify({
      effective: simulation.effective,
      denied: simulation.denied,
      commandGrants,
    });
    if (key === lastPermissionsKey) return;
    lastPermissionsKey = key;
    emit({
      type: "permissions",
      simulation,
      commandGrants,
      lines: project.manifest.permissions.map((permission) => describePermissionLine(permission)),
    });
  };

  const initialProject = readProject(root);
  const initialSimulation = simulatePermissions(initialProject.manifest, {
    ...(options.grant === undefined ? {} : { grant: options.grant }),
    ...(options.deny === undefined ? {} : { deny: options.deny }),
    defaultGrantAll: false,
  });
  emitPermissions(
    initialProject,
    initialSimulation,
    initialProject.manifest.commands.map((command) => ({
      commandId: command.id,
      grants: commandSimulatedGrants(initialProject.manifest, command, initialSimulation),
    })),
  );

  while (true) {
    const changed = changedFiles(previous, snapshotProject(root));
    previous = snapshotProject(root);
    const generationBefore = context.generation;
    try {
      const result = await runCycle(context, changed);
      successfulBuilds += 1;
      emitPermissions(result.report, result.simulation, result.commandGrants);
    } catch (error) {
      const cliError = toCliError(error);
      // 构建阶段失败才补发 reload 失败；命令阶段失败已由 command 事件记录，避免重复报同一次重载失败。
      if (context.generation === generationBefore) {
        emit({
          type: "reload",
          generation: context.generation,
          ok: false,
          changed,
          artifacts: [],
          checks: [],
          warnings: [],
          error: { code: cliError.code, message: cliError.message },
        });
      }
      if (options.once === true) {
        throw cliError;
      }
    }
    if (options.once === true) {
      return { generations: successfulBuilds };
    }
    if (options.maxReloads !== undefined && successfulBuilds >= options.maxReloads) {
      return { generations: successfulBuilds };
    }
    emit({ type: "watch", intervalMs, projectRoot: root });
    let nextChange = false;
    while (!nextChange) {
      if ((await sleep(intervalMs, options.signal)) === false) {
        return { generations: successfulBuilds };
      }
      const snapshot = snapshotProject(root);
      if (changedFiles(previous, snapshot).length > 0) {
        nextChange = true;
      }
    }
  }
}
