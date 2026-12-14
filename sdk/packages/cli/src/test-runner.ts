// @author kongweiguang

//! `runba test`：先真实构建并运行契约冒烟，再执行项目 test/ 下的 Node 测试。
//! 冒烟只使用内存宿主的权限模拟和隔离 VM，不读真实剪贴板/文件/网络；NSH 视图只做
//! 真实 nsh build 与静态检查，不伪造 GPUI 渲染结果。

import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { buildProject, verifyBuiltArtifacts } from "./build.js";
import { CliError } from "./errors.js";
import { isDirectory, readText, toPosixPath, walkFiles } from "./fs-utils.js";
import { commandSimulatedGrants, simulatePermissions } from "./permissions.js";
import { commandPermissions } from "./project.js";
import {
  createRequest,
  createSandboxState,
  preferredContextKind,
  runScriptCommand,
  sampleContext,
} from "./sandbox.js";
import type { BuildArtifact, ProjectInfo, TestReport } from "./types.js";

export interface TestOptions {
  readonly nshBin?: string;
  readonly grant?: readonly string[];
  readonly deny?: readonly string[];
  readonly skipUserTests?: boolean;
  readonly timeoutMs?: number;
}

export interface ProjectTestRun {
  readonly report: TestReport;
  readonly userTestOutput: string;
}

interface SmokeCheck {
  readonly name: string;
  readonly ok: boolean;
  readonly detail?: string;
}

/** 为验证脚本命令构造可重复的请求；使用统一模拟权限并允许调用方覆盖超时。 */
function smokeRequest(
  project: ProjectInfo,
  commandIndex: number,
  timeoutMs?: number,
): ReturnType<typeof createRequest> {
  const manifest = project.manifest;
  const command = manifest.commands[commandIndex];
  if (command === undefined) {
    throw new CliError("internal", `命令索引越界：${commandIndex}`);
  }
  return createRequest(
    manifest,
    command,
    sampleContext(preferredContextKind(command)),
    timeoutMs === undefined ? {} : { timeoutMs },
  );
}

/** 对脚本命令跑一次模拟执行并验证回执；不输出脚本输入正文或敏感数据。 */
async function smokeScriptCommand(
  project: ProjectInfo,
  code: string,
  commandIndex: number,
  state: ReturnType<typeof createSandboxState>,
  grants: readonly string[],
  timeoutMs: number,
): Promise<SmokeCheck> {
  const command = project.manifest.commands[commandIndex];
  if (command === undefined) {
    return { name: `command:${commandIndex}`, ok: false, detail: "命令不存在" };
  }
  const request = smokeRequest(project, commandIndex, timeoutMs);
  try {
    const result = await runScriptCommand({
      code,
      manifest: project.manifest,
      command,
      request,
      grants,
      state,
      timeoutMs,
    });
    if (result.response.status !== "ok") {
      const detail =
        result.response.status === "error"
          ? `${result.response.error.code}: ${result.response.error.message}`
          : `cancelled/${result.response.cancelReason}`;
      return { name: `command:${command.id}`, ok: false, detail };
    }
    const output = result.response.output;
    const detail = `output=${output.kind}; hostCalls=${result.hostCalls.length}`;
    return { name: `command:${command.id}`, ok: true, detail };
  } catch (error) {
    return {
      name: `command:${command.id}`,
      ok: false,
      detail: error instanceof Error ? error.message : String(error),
    };
  }
}

/** 发现项目 test/ 与 tests/ 下的 Node 测试文件，按路径排序保持执行顺序稳定。 */
function discoverUserTests(root: string): string[] {
  const collected: string[] = [];
  for (const dirName of ["test", "tests"]) {
    const directory = join(root, dirName);
    if (!isDirectory(directory)) continue;
    for (const relativePath of walkFiles(directory, {
      skipDirs: new Set(["node_modules", "fixtures", "fixtures-output"]),
    })) {
      if (/\.test\.(?:mjs|js|cjs)$/u.test(relativePath)) {
        collected.push(`${dirName}/${relativePath}`);
      }
    }
  }
  return [...new Set(collected)].sort();
}

/** 执行用户测试并返回输出；非零退出或超时直接转为可诊断的 CLI 错误。 */
function executeUserTests(project: ProjectInfo, files: readonly string[]): string {
  const result = spawnSync(process.execPath, ["--test", ...files], {
    cwd: project.root,
    encoding: "utf8",
    windowsHide: true,
    env: {
      ...process.env,
      RUNBA_PROJECT_ROOT: project.root,
      RUNBA_DIST_DIR: join(project.root, "dist"),
      RUNBA_PLUGIN_ID: project.manifest.id,
      RUNBA_PLUGIN_VERSION: project.manifest.version,
      RUNBA_PLUGIN_RUNTIME: project.manifest.runtime,
    },
  });
  const output = `${result.stdout ?? ""}${result.stderr ?? ""}`.trim();
  if (result.error !== undefined) {
    throw new CliError("tests-failed", `无法启动用户测试：${result.error.message}`);
  }
  if (result.status !== 0) {
    const tail = output.split(/\r?\n/u).slice(-24).join("\n");
    throw new CliError(
      "tests-failed",
      `项目测试失败（退出码 ${result.status ?? "unknown"}）：${tail.split(/\r?\n/u).slice(-1)[0] ?? ""}`,
      { details: tail.split(/\r?\n/u) },
    );
  }
  return output;
}

/** 构建项目、执行契约冒烟与用户测试；任一检查失败抛出稳定错误码而非静默跳过。 */
export async function runProjectTests(
  project: ProjectInfo,
  options: TestOptions = {},
): Promise<ProjectTestRun> {
  const built = buildProject(project, {
    write: true,
    ...(options.nshBin === undefined ? {} : { nshBin: options.nshBin }),
  });
  verifyBuiltArtifacts(project, built);
  const checks: SmokeCheck[] = [
    { name: "manifest", ok: true, detail: `${project.manifest.runtime} v${project.manifest.version}` },
  ];
  const manifest = project.manifest;
  const timeoutMs = options.timeoutMs ?? 5000;
  const simulation = simulatePermissions(manifest, {
    ...(options.grant === undefined ? {} : { grant: options.grant }),
    ...(options.deny === undefined ? {} : { deny: options.deny }),
    defaultGrantAll: true,
  });
  const state = createSandboxState();
  const artifactByRole = new Map<BuildArtifact["role"], BuildArtifact>();
  for (const artifact of built.artifacts) {
    artifactByRole.set(artifact.role, artifact);
  }
  if (manifest.runtime === "action") {
    for (const command of manifest.commands) {
      const count = command.actions?.length ?? 0;
      checks.push({
        name: `command:${command.id}`,
        ok: count >= 1,
        detail: `声明式动作 ${count} 个`,
      });
    }
  } else if (manifest.runtime === "script") {
    const artifact = artifactByRole.get("entry");
    if (artifact === undefined) {
      throw new CliError("missing-artifact", "script 构建未产生 entry 产物");
    }
    const code = readText(join(project.root, ...artifact.output.split("/")), "io");
    for (let index = 0; index < manifest.commands.length; index += 1) {
      const command = manifest.commands[index];
      if (command === undefined) continue;
      const grants = commandSimulatedGrants(manifest, command, simulation);
      checks.push(
        await smokeScriptCommand(project, code, index, state, grants, timeoutMs),
      );
    }
  } else {
    const viewCommands = manifest.commands.filter((command) => command.mode === "view");
    for (const command of viewCommands) {
      const entryArtifact = artifactByRole.get("entry");
      const entryExists =
        entryArtifact !== undefined &&
        readText(join(project.root, ...entryArtifact.output.split("/")), "io").length > 0;
      checks.push({
        name: `command:${command.id}`,
        ok: entryExists,
        detail: entryExists
          ? "真实 nsh build 产物存在；视图渲染由宿主 NSH 面板验收"
          : "缺少 NSH 构建产物",
      });
    }
    const instantArtifact = artifactByRole.get("instantEntry");
    if (instantArtifact !== undefined) {
      const code = readText(join(project.root, ...instantArtifact.output.split("/")), "io");
      for (let index = 0; index < manifest.commands.length; index += 1) {
        const command = manifest.commands[index];
        if (command === undefined || command.mode !== "instant") continue;
        const grants = commandSimulatedGrants(manifest, command, simulation);
        checks.push(
          await smokeScriptCommand(project, code, index, state, grants, timeoutMs),
        );
      }
    }
  }
  const failed = checks.filter((check) => !check.ok);
  if (failed.length > 0) {
    throw new CliError(
      "tests-failed",
      `契约冒烟失败：${failed.map((check) => `${check.name}${check.detail ? ` (${check.detail})` : ""}`).join("; ")}`,
      {
        details: failed.map(
          (check) => `${check.name}${check.detail === undefined ? "" : `: ${check.detail}`}`,
        ),
      },
    );
  }
  let userFiles: string[] = [];
  let userTestOutput = "";
  if (options.skipUserTests !== true) {
    userFiles = discoverUserTests(project.root);
    if (userFiles.length > 0) {
      userTestOutput = executeUserTests(project, userFiles);
    }
  }
  const mainArtifact = artifactByRole.get("entry");
  const report: TestReport = {
    ok: true,
    command: "test",
    plugin: {
      id: manifest.id,
      version: manifest.version,
      runtime: manifest.runtime,
    },
    checks,
    userTests: {
      files: userFiles,
      executed: userFiles.length > 0,
    },
    ...(userTestOutput === "" ? {} : { userTestOutput }),
    artifact: {
      ...(mainArtifact === undefined ? {} : { path: mainArtifact.output, sha256: mainArtifact.sha256 }),
    },
  };
  return { report, userTestOutput };
}

/** 返回用户测试的简短展示路径，确保 CLI 文本模式可列出执行的测试文件。 */
export function userTestSummary(files: readonly string[]): string {
  return files.map((file) => toPosixPath(file)).join(", ");
}

/** 检查项目是否声明了可执行的命令，空命令已被契约校验拒绝，这里仅作冗余防护。 */
export function assertCommandsPresent(project: ProjectInfo): void {
  if (project.manifest.commands.length === 0) {
    throw new CliError("manifest-invalid", "插件至少需要一个命令");
  }
}

/** 读取命令级权限用于文档/报告展示，保持与 manifest 一致。 */
export function describeCommandPermissions(project: ProjectInfo): string[] {
  return project.manifest.commands.flatMap((command) => [
    `${command.id}: ${commandPermissions(project.manifest, command).join(", ") || "无"}`,
  ]);
}
