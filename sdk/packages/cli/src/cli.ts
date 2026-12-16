#!/usr/bin/env node
// @author kongweiguang

//! Runba 插件开发 CLI 入口：解析子命令与选项，调用构建/测试/打包/检查/开发热重载
//! 与经宿主桥的隔离安装，并统一文本或 JSON 输出和退出码。

import { realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { CONTEXT_KIND_VALUES } from "@runba/contracts";
import type { ContextKind } from "@runba/contracts";
import { buildProject, checkProject, verifyBuiltArtifacts } from "./build.js";
import { runDev } from "./dev.js";
import type { DevEvent } from "./dev.js";
import { CliError, toCliError } from "./errors.js";
import { installPackage } from "./install.js";
import { inspectDirectory, inspectPackage, isRunbaFile, packProject } from "./package.js";
import { readProject } from "./project.js";
import { runProjectTests } from "./test-runner.js";
import type {
  CheckReport,
  InspectReport,
  PackReport,
} from "./types.js";

const CLI_VERSION = "0.1.0";

const USAGE = `Runba 插件开发 CLI ${CLI_VERSION}

用法：
  runba check [目录] [--json] [--nsh-bin <路径>]
      用 v1 契约验证 plugin.json，并在内存/临时目录完成真实构建与加载探测，不写项目 dist。
  runba build [目录] [--json] [--nsh-bin <路径>]
      构建入口到 dist：script 打包自包含全局 JS，nsh 调用真实 nsh build 复制 JS。
  runba test [目录] [--json] [--nsh-bin <路径>] [--grant <权限>]... [--deny <权限>]...
             [--skip-user-tests] [--timeout <毫秒>]
      构建、运行契约冒烟（权限模拟）并执行 test/ 或 tests/ 下的 Node 测试。
  runba pack [目录] [--json] [--out <文件>] [-o <文件>] [--nsh-bin <路径>]
      构建并生成兼容 P11 的 .runba ZIP（默认 dist/<id>-<version>.runba），不包含源码/测试/字节码。
  runba inspect <包或目录> [--json]
      静态检查 .runba 包或源项目：清单、权限、布局、入口与摘要，不执行包内代码。
  runba install <包或目录> [--json] [--isolated-root <临时目录绝对路径>]
                [--host-bridge <runba-plugin-host 路径>] [--yes|-y]
      只通过真实 runba-plugin-host 的宿主统一预检/确认安装到系统临时隔离根；
      CLI 自身不写真实插件目录。默认定位真实宿主桥：--host-bridge /
      RUNBA_HOST_BRIDGE、当前仓库 target/debug|release 构建产物、随安装发行的
      可信固定路径；缺失时明确报错并给出构建/指定方式。
      正式使用（正式注册表、命令启用、持久数据）请用桌面 Runba 插件中心的本地
      导入或市场安装；隔离安装只用于开发/验收试验，不会出现在插件中心。
      --reference-bridge 仅用于测试显式选择静态参考桥，禁止作为正式安装路径。
  runba dev [目录] [--json] [--command <命令ID>] [--input <文本>] [--context <种类>]
            [--grant <权限>]... [--deny <权限>]... [--interval <毫秒>]
            [--once] [--max-reloads <次数>] [--timeout <毫秒>] [--nsh-bin <路径>]
            [--dialog-confirm]
      轮询目录实现热重载；script/nsh instant 在权限模拟沙箱中运行并打印脱敏 host-call 日志，
      NSH view 只重新构建真实 JS 并提示由宿主渲染。

全局选项：
  runba --version | -V        输出版本
  runba --help | -h           显示帮助

权限模拟规则：
  dev 默认只授予安装时机权限；--grant 可显式放开清单中已声明的运行时权限（如 clipboard.read），
  --deny 可撤销任意已声明权限；未在 plugin.json 声明的权限不能通过模拟越权。
  test 冒烟默认授予清单全部权限，仍可用 --grant/--deny 覆盖并受命令级 permissions 收窄。

退出码：0 成功；1 构建/检查/测试/安装失败；2 参数或确认前置错误。`;

interface OutputSink {
  readonly write: (chunk: string) => void;
}

function stdoutSink(): OutputSink {
  return { write: (chunk) => process.stdout.write(chunk) };
}

function stderrSink(): OutputSink {
  return { write: (chunk) => process.stderr.write(chunk) };
}

interface ParsedArgs {
  readonly positionals: string[];
  readonly values: Map<string, string[]>;
  readonly flags: Set<string>;
}

/** 通用参数解析器：支持 --key=value、重复选项与布尔开关，未知参数报用法错误。 */
function parseArgs(
  args: readonly string[],
  valueOptions: ReadonlySet<string>,
  flagOptions: ReadonlySet<string>,
): ParsedArgs {
  const positionals: string[] = [];
  const values = new Map<string, string[]>();
  const flags = new Set<string>();
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index] ?? "";
    if (arg === "--") {
      for (const rest of args.slice(index + 1)) positionals.push(rest);
      break;
    }
    if (!arg.startsWith("-") || arg === "-") {
      positionals.push(arg);
      continue;
    }
    const equalIndex = arg.indexOf("=");
    const name = equalIndex >= 0 ? arg.slice(0, equalIndex) : arg;
    const inlineValue = equalIndex >= 0 ? arg.slice(equalIndex + 1) : undefined;
    if (flagOptions.has(name)) {
      if (inlineValue !== undefined) {
        throw new CliError("invalid-option", `选项 ${name} 不接受值`, { exitCode: 2 });
      }
      flags.add(name);
      continue;
    }
    if (!valueOptions.has(name)) {
      throw new CliError("invalid-option", `未知选项：${arg}`, { exitCode: 2 });
    }
    if (inlineValue !== undefined) {
      if (inlineValue === "") {
        throw new CliError("invalid-option", `选项 ${name} 不能为空`, { exitCode: 2 });
      }
      const list = values.get(name) ?? [];
      list.push(inlineValue);
      values.set(name, list);
      continue;
    }
    const next = args[index + 1];
    if (next === undefined || next.startsWith("--")) {
      throw new CliError("invalid-option", `选项 ${name} 缺少值`, { exitCode: 2 });
    }
    index += 1;
    const list = values.get(name) ?? [];
    list.push(next);
    values.set(name, list);
  }
  return { positionals, values, flags };
}

/** 读取单值选项；重复指定同一单值选项时报错，避免后值静默覆盖。 */
function singleValue(parsed: ParsedArgs, name: string): string | undefined {
  const list = parsed.values.get(name);
  if (list === undefined) return undefined;
  if (list.length > 1) {
    throw new CliError("invalid-option", `选项 ${name} 重复指定`, { exitCode: 2 });
  }
  return list[0];
}

/** 读取可重复选项并展开逗号分隔权限列表，保持重复授权稳定去重。 */
function repeatedValues(parsed: ParsedArgs, name: string): string[] {
  const list = parsed.values.get(name) ?? [];
  const result: string[] = [];
  for (const value of list) {
    for (const part of value.split(",")) {
      const trimmed = part.trim();
      if (trimmed !== "" && !result.includes(trimmed)) result.push(trimmed);
    }
  }
  return result;
}

/** 读取正整数选项并限制在合理范围，避免负数或 NaN 传入等待/超时逻辑。 */
function positiveInt(parsed: ParsedArgs, name: string, fallback?: number): number | undefined {
  const raw = singleValue(parsed, name);
  if (raw === undefined) return fallback;
  if (!/^[1-9][0-9]*$/u.test(raw)) {
    throw new CliError("invalid-option", `选项 ${name} 必须是正整数`, { exitCode: 2 });
  }
  const value = Number(raw);
  if (!Number.isSafeInteger(value)) {
    throw new CliError("invalid-option", `选项 ${name} 超出安全整数范围`, { exitCode: 2 });
  }
  return value;
}

/** 仅允许一个位置参数（目录/目标）；多余参数按用法错误拒绝。 */
function onePositional(parsed: ParsedArgs, command: string, optional = true): string | undefined {
  if (parsed.positionals.length > 1) {
    throw new CliError("invalid-option", `${command} 只接受一个目标路径`, { exitCode: 2 });
  }
  const value = parsed.positionals[0];
  if (value === undefined && !optional) {
    throw new CliError("invalid-option", `${command} 需要目标路径`, { exitCode: 2 });
  }
  return value;
}

/** 解析上下文种类选项，拒绝契约枚举外的值而不等到运行时才报错。 */
function parseContextKind(value: string | undefined): ContextKind | undefined {
  if (value === undefined) return undefined;
  if (!(CONTEXT_KIND_VALUES as readonly string[]).includes(value)) {
    throw new CliError(
      "invalid-option",
      `未知上下文种类 ${value}；允许：${CONTEXT_KIND_VALUES.join(", ")}`,
      { exitCode: 2 },
    );
  }
  return value as ContextKind;
}

/** 写出 JSON 报告并保持单行输出，便于脚本解析。 */
function writeJson(sink: OutputSink, value: unknown): void {
  sink.write(`${JSON.stringify(value, null, 2)}\n`);
}

async function runCheck(args: readonly string[]): Promise<number> {
  const parsed = parseArgs(args, new Set(["--nsh-bin"]), new Set(["--json"]));
  const dir = onePositional(parsed, "check");
  const json = parsed.flags.has("--json");
  const project = readProject(dir);
  const report: CheckReport = checkProject(project, {
    write: false,
    ...(singleValue(parsed, "--nsh-bin") === undefined
      ? {}
      : { nshBin: singleValue(parsed, "--nsh-bin") as string }),
  });
  if (json) {
    writeJson(stdoutSink(), report);
  } else {
    const out = stdoutSink();
    out.write(`check 通过：${report.plugin.name} ${report.plugin.version} (${report.plugin.runtime})\n`);
    for (const artifact of report.artifacts) {
      out.write(
        `  产物 ${artifact.role}: ${artifact.source} -> ${artifact.output}（${artifact.bytes} 字节，sha256 ${artifact.sha256}）\n`,
      );
    }
    out.write(`  检查项：${report.checks.join(", ")}\n`);
    for (const warning of report.warnings) out.write(`  警告：${warning}\n`);
  }
  return 0;
}

async function runBuild(args: readonly string[]): Promise<number> {
  const parsed = parseArgs(args, new Set(["--nsh-bin"]), new Set(["--json"]));
  const dir = onePositional(parsed, "build");
  const json = parsed.flags.has("--json");
  const project = readProject(dir);
  const nshBin = singleValue(parsed, "--nsh-bin");
  const built = buildProject(project, {
    write: true,
    ...(nshBin === undefined ? {} : { nshBin }),
  });
  verifyBuiltArtifacts(project, built);
  const report = {
    ok: true as const,
    command: "build" as const,
    plugin: {
      id: project.manifest.id,
      name: project.manifest.name,
      version: project.manifest.version,
      runtime: project.manifest.runtime,
    },
    artifacts: built.artifacts,
    checks: built.checks,
    warnings: built.warnings,
  };
  if (json) {
    writeJson(stdoutSink(), report);
  } else {
    const out = stdoutSink();
    out.write(`build 完成：${project.manifest.id}@${project.manifest.version}\n`);
    for (const artifact of built.artifacts) {
      out.write(`  ${artifact.output}（${artifact.bytes} 字节，sha256 ${artifact.sha256}）\n`);
    }
    for (const warning of built.warnings) out.write(`  警告：${warning}\n`);
  }
  return 0;
}

async function runTest(args: readonly string[]): Promise<number> {
  const parsed = parseArgs(
    args,
    new Set(["--nsh-bin", "--grant", "--deny", "--timeout"]),
    new Set(["--json", "--skip-user-tests"]),
  );
  const dir = onePositional(parsed, "test");
  const json = parsed.flags.has("--json");
  const project = readProject(dir);
  const nshBin = singleValue(parsed, "--nsh-bin");
  const timeoutMs = positiveInt(parsed, "--timeout");
  const grant = repeatedValues(parsed, "--grant");
  const deny = repeatedValues(parsed, "--deny");
  const run = await runProjectTests(project, {
    ...(nshBin === undefined ? {} : { nshBin }),
    ...(timeoutMs === undefined ? {} : { timeoutMs }),
    ...(grant.length === 0 ? {} : { grant }),
    ...(deny.length === 0 ? {} : { deny }),
    ...(parsed.flags.has("--skip-user-tests") ? { skipUserTests: true } : {}),
  });
  if (json) {
    writeJson(stdoutSink(), run.report);
  } else {
    const out = stdoutSink();
    out.write(`test 通过：${run.report.plugin.id}@${run.report.plugin.version} (${run.report.plugin.runtime})\n`);
    for (const check of run.report.checks) {
      out.write(`  ${check.ok ? "✓" : "✗"} ${check.name}${check.detail === undefined ? "" : `：${check.detail}`}\n`);
    }
    if (run.report.userTests.files.length > 0) {
      out.write(`  用户测试：${run.report.userTests.files.join(", ")}\n`);
    } else {
      out.write("  用户测试：未发现 test/*.test.mjs 或 tests/*.test.mjs\n");
    }
    if (run.userTestOutput !== "") {
      out.write(`${run.userTestOutput}\n`);
    }
  }
  return 0;
}

async function runPack(args: readonly string[]): Promise<number> {
  const parsed = parseArgs(args, new Set(["--nsh-bin", "--out", "-o"]), new Set(["--json"]));
  const dir = onePositional(parsed, "pack");
  const json = parsed.flags.has("--json");
  const outOption = singleValue(parsed, "--out") ?? singleValue(parsed, "-o");
  if (singleValue(parsed, "--out") !== undefined && singleValue(parsed, "-o") !== undefined) {
    throw new CliError("invalid-option", "不能同时指定 --out 与 -o", { exitCode: 2 });
  }
  const project = readProject(dir);
  const nshBin = singleValue(parsed, "--nsh-bin");
  const report: PackReport = packProject(project, {
    ...(outOption === undefined ? {} : { output: outOption }),
    ...(nshBin === undefined ? {} : { nshBin }),
  });
  if (json) {
    writeJson(stdoutSink(), report);
  } else {
    const out = stdoutSink();
    out.write(`pack 完成：${report.file}\n`);
    out.write(`  大小 ${report.size} 字节，sha256 ${report.sha256}\n`);
    out.write(`  条目 ${report.entries.length} 个：${report.entries.map((entry) => entry.path).join(", ")}\n`);
  }
  return 0;
}

async function runInspect(args: readonly string[]): Promise<number> {
  const parsed = parseArgs(args, new Set(), new Set(["--json"]));
  const target = onePositional(parsed, "inspect", false) as string;
  const json = parsed.flags.has("--json");
  let report: InspectReport;
  if (isRunbaFile(target)) {
    report = inspectPackage(target);
  } else {
    report = inspectDirectory(target);
  }
  if (json) {
    writeJson(stdoutSink(), report);
  } else {
    const out = stdoutSink();
    const manifest = report.manifest;
    out.write(`检查：${report.kind === "package" ? report.file : report.root}\n`);
    out.write(`  插件：${manifest.name} ${manifest.version} (${manifest.runtime}) id=${manifest.id}\n`);
    out.write(`  权限：${manifest.permissions.join(", ") || "无"}\n`);
    out.write(`  命令：${manifest.commands.map((command) => `${command.id}(${command.mode})`).join(", ")}\n`);
    if (report.kind === "package") {
      out.write(`  包体：${report.size} 字节，解压 ${report.totalUnpacked} 字节，sha256 ${report.sha256}\n`);
      out.write(`  文件：${report.files.map((file) => file.path).join(", ")}\n`);
    } else {
      out.write(`  源文件：${report.sourceFiles.length} 个；dist：${report.distFiles.join(", ") || "无"}\n`);
    }
    for (const warning of report.warnings) out.write(`  警告：${warning}\n`);
  }
  return 0;
}

async function runInstall(args: readonly string[]): Promise<number> {
  const parsed = parseArgs(
    args,
    new Set(["--isolated-root", "--host-bridge"]),
    new Set(["--json", "--yes", "-y", "--reference-bridge"]),
  );
  const target = onePositional(parsed, "install", false) as string;
  const json = parsed.flags.has("--json");
  const report = await installPackage({
    target,
    ...(singleValue(parsed, "--isolated-root") === undefined
      ? {}
      : { isolatedRoot: singleValue(parsed, "--isolated-root") as string }),
    ...(singleValue(parsed, "--host-bridge") === undefined
      ? {}
      : { hostBridge: singleValue(parsed, "--host-bridge") as string }),
    ...(parsed.flags.has("--reference-bridge") ? { referenceBridge: true } : {}),
    yes: parsed.flags.has("--yes") || parsed.flags.has("-y"),
    log: json ? (line) => stderrSink().write(`${line}\n`) : (line) => stdoutSink().write(`${line}\n`),
  });
  if (json) writeJson(stdoutSink(), report);
  else stdoutSink().write(`隔离根：${report.isolatedRoot}（宿主桥：${report.hostBridge}，来源：${report.hostBridgeKind}）\n`);
  return 0;
}

/** 将 dev 事件渲染为文本或 NDJSON；敏感结果在 dev.ts 已脱敏，这里只负责格式化。 */
function renderDevEvent(event: DevEvent, json: boolean): void {
  if (json) {
    stdoutSink().write(`${JSON.stringify(event)}\n`);
    return;
  }
  const out = stdoutSink();
  const err = stderrSink();
  switch (event.type) {
    case "permissions": {
      out.write(
        `[dev] 权限模拟：已授予 [${event.simulation.effective.join(", ") || "无"}]；未授予 [${event.simulation.denied.join(", ") || "无"}]\n`,
      );
      for (const line of event.lines) out.write(`  - ${line}\n`);
      for (const item of event.commandGrants) {
        out.write(`  - 命令 ${item.commandId} 模拟授权：[${item.grants.join(", ") || "无"}]\n`);
      }
      break;
    }
    case "reload": {
      if (event.ok) {
        const changed = event.changed.length === 0 ? "初始构建" : `变更 ${event.changed.join(", ")}`;
        out.write(`[dev] reload #${event.generation} 成功（${changed}）\n`);
        for (const artifact of event.artifacts) {
          out.write(`  - ${artifact.output}（${artifact.bytes} 字节，sha256 ${artifact.sha256}）\n`);
        }
        for (const warning of event.warnings) out.write(`  - 警告：${warning}\n`);
      } else {
        err.write(
          `[dev] reload #${event.generation} 失败 [${event.error?.code ?? "error"}]：${event.error?.message ?? "未知错误"}\n`,
        );
      }
      break;
    }
    case "watch":
      out.write(`[dev] 正在监听 ${event.projectRoot}（轮询 ${event.intervalMs} ms，Ctrl+C 退出）\n`);
      break;
    case "command": {
      const target = event.status === "error" || event.status === "cancelled" ? err : out;
      target.write(`[dev] 命令 ${event.commandId} [${event.status}]：${event.detail}\n`);
      if (event.output !== undefined) {
        target.write(`  ${JSON.stringify(event.output)}\n`);
      }
      break;
    }
    case "host-call":
      out.write(
        `[host] #${event.generation} ${event.method} -> ${event.ok ? "ok" : `error(${event.code ?? "unknown"})`}\n`,
      );
      break;
    case "script-log":
      out.write(`[plugin:${event.level}] ${event.message}\n`);
      break;
  }
}

async function runDevCli(args: readonly string[]): Promise<number> {
  const parsed = parseArgs(
    args,
    new Set([
      "--command",
      "--input",
      "--context",
      "--grant",
      "--deny",
      "--interval",
      "--max-reloads",
      "--timeout",
      "--nsh-bin",
    ]),
    new Set(["--json", "--once", "--dialog-confirm"]),
  );
  const dir = onePositional(parsed, "dev");
  const json = parsed.flags.has("--json");
  const commandId = singleValue(parsed, "--command");
  const input = singleValue(parsed, "--input");
  const contextKind = parseContextKind(singleValue(parsed, "--context"));
  const grant = repeatedValues(parsed, "--grant");
  const deny = repeatedValues(parsed, "--deny");
  const intervalMs = positiveInt(parsed, "--interval");
  const maxReloads = positiveInt(parsed, "--max-reloads");
  const timeoutMs = positiveInt(parsed, "--timeout");
  const nshBin = singleValue(parsed, "--nsh-bin");
  const controller = new AbortController();
  const onSignal = (): void => controller.abort();
  process.on("SIGINT", onSignal);
  process.on("SIGTERM", onSignal);
  try {
    await runDev({
      ...(dir === undefined ? {} : { dir }),
      ...(commandId === undefined ? {} : { commandId }),
      ...(input === undefined ? {} : { input }),
      ...(contextKind === undefined ? {} : { contextKind }),
      ...(grant.length === 0 ? {} : { grant }),
      ...(deny.length === 0 ? {} : { deny }),
      ...(intervalMs === undefined ? {} : { intervalMs }),
      ...(maxReloads === undefined ? {} : { maxReloads }),
      ...(timeoutMs === undefined ? {} : { timeoutMs }),
      ...(nshBin === undefined ? {} : { nshBin }),
      ...(parsed.flags.has("--once") ? { once: true } : {}),
      ...(parsed.flags.has("--dialog-confirm") ? { dialogConfirm: true } : {}),
      signal: controller.signal,
      onEvent: (event) => renderDevEvent(event, json),
    });
    return 0;
  } finally {
    process.removeListener("SIGINT", onSignal);
    process.removeListener("SIGTERM", onSignal);
  }
}

/** 执行 CLI 主分派并返回退出码；参数错误为 2，运行失败为 1，成功为 0。 */
export async function runCli(argv: readonly string[]): Promise<number> {
  const args = argv.filter((arg) => arg !== "");
  if (args.length === 0) {
    stdoutSink().write(`${USAGE}\n`);
    return 0;
  }
  if (args.length === 1 && (args[0] === "--version" || args[0] === "-V")) {
    stdoutSink().write(`runba ${CLI_VERSION}\n`);
    return 0;
  }
  if (args.length === 1 && (args[0] === "--help" || args[0] === "-h")) {
    stdoutSink().write(`${USAGE}\n`);
    return 0;
  }
  const command = args[0] ?? "";
  const rest = args.slice(1);
  if (rest.includes("--help") || rest.includes("-h")) {
    stdoutSink().write(`${USAGE}\n`);
    return 0;
  }
  try {
    switch (command) {
      case "check":
        return await runCheck(rest);
      case "build":
        return await runBuild(rest);
      case "test":
        return await runTest(rest);
      case "pack":
        return await runPack(rest);
      case "inspect":
        return await runInspect(rest);
      case "install":
        return await runInstall(rest);
      case "dev":
        return await runDevCli(rest);
      default:
        throw new CliError("unknown-command", `未知子命令：${command}`, { exitCode: 2 });
    }
  } catch (error) {
    const cliError = toCliError(error);
    const json = args.includes("--json");
    if (json) {
      process.stderr.write(`${JSON.stringify(cliError.toJSON())}\n`);
    } else {
      process.stderr.write(`runba 错误 [${cliError.code}]：${cliError.message}\n`);
      for (const detail of cliError.details) {
        process.stderr.write(`  ${detail}\n`);
      }
      if (cliError.exitCode === 2 && command !== "unknown") {
        process.stderr.write(`使用 runba --help 查看用法。\n`);
      }
    }
    return cliError.exitCode;
  }
}

/** 模块入口判断：兼容 npm bin 符号链接与直接 node 调用，避免被测试 import 时误运行。 */
function isMainModule(): boolean {
  const entry = process.argv[1];
  if (entry === undefined) return false;
  try {
    return realpathSync(entry) === realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return /[\\/]cli\.js$/u.test(entry);
  }
}

if (isMainModule()) {
  void runCli(process.argv.slice(2)).then((code) => {
    process.exitCode = code;
  });
}
