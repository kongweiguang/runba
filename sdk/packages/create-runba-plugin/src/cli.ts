#!/usr/bin/env node
// @author kongweiguang

//! `npm create runba-plugin` 命令行入口：解析项目名与模板选项，支持交互询问与非交互参数，
//! 生成后打印本地离线验证步骤；不联网、不安装依赖、不执行发布操作。

import { createInterface } from "node:readline/promises";
import { stdin as input, stdout as output } from "node:process";
import { realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  TEMPLATES,
  formatScaffoldSummary,
  parseTemplate,
  scaffoldProject,
} from "./scaffold.js";

const VERSION = "1.0.0";
const HELP = `create-runba-plugin ${VERSION}

用法：
  npm create runba-plugin [项目目录] -- --template <action|script|nsh> [选项]

选项：
  -t, --template <名称>   模板：action（声明式动作）、script（自包含脚本）、nsh（TSX 界面）
  --name <显示名>         清单 name，默认由目录名生成
  --id <插件ID>           反向域名插件 ID，默认 dev.runba.<目录名>
  --description <描述>    清单 description，单行 1–512 字符
  --author <作者>         清单 author，默认 Runba Developer
  --force                 目标目录非空时仍写入模板文件（不删除其它文件）
  --json                  以 JSON 输出创建结果
  -l, --list              列出可用模板
  -h, --help              显示帮助
  -V, --version           显示版本

示例：
  npm create runba-plugin my-tool -- --template script
  npm create runba-plugin my-panel -- --template nsh --id dev.example.my-panel
  npm create runba-plugin my-links -- --template action`;

interface Parsed {
  readonly values: Map<string, string>;
  readonly flags: Set<string>;
  readonly positionals: string[];
}

/** 解析脚手架参数：只接受声明的选项，未知选项按用法错误拒绝。 */
function parse(args: readonly string[]): Parsed {
  const cleaned = [...args];
  if (cleaned[0] === "--") cleaned.shift();
  const valueOptions = new Set(["--template", "-t", "--name", "--id", "--description", "--author"]);
  const flagOptions = new Set(["--force", "--json", "--list", "-l", "--help", "-h", "--version", "-V"]);
  const values = new Map<string, string>();
  const flags = new Set<string>();
  const positionals: string[] = [];
  for (let index = 0; index < cleaned.length; index += 1) {
    const arg = cleaned[index] ?? "";
    if (!arg.startsWith("-") || arg === "-") {
      positionals.push(arg);
      continue;
    }
    const eq = arg.indexOf("=");
    const name = eq >= 0 ? arg.slice(0, eq) : arg;
    const inline = eq >= 0 ? arg.slice(eq + 1) : undefined;
    if (flagOptions.has(name)) {
      if (inline !== undefined) throw new Error(`选项 ${name} 不接受值`);
      flags.add(name);
      continue;
    }
    if (!valueOptions.has(name)) throw new Error(`未知选项：${arg}`);
    if (inline !== undefined) {
      values.set(name, inline);
      continue;
    }
    const next = cleaned[index + 1];
    if (next === undefined || next.startsWith("--")) {
      throw new Error(`选项 ${name} 缺少值`);
    }
    index += 1;
    values.set(name, next);
  }
  return { values, flags, positionals };
}

/** 交互式终端询问计划改动；非交互环境由调用方要求显式参数。 */
async function ask(question: string): Promise<string> {
  const rl = createInterface({ input, output });
  try {
    return (await rl.question(question)).trim();
  } finally {
    rl.close();
  }
}

/** 主流程：读取参数、必要时交互询问、生成项目并按模式输出结果。 */
async function main(): Promise<number> {
  let parsed: Parsed;
  try {
    parsed = parse(process.argv.slice(2));
  } catch (error) {
    process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n${HELP}\n`);
    return 2;
  }
  if (parsed.flags.has("--help") || parsed.flags.has("-h")) {
    process.stdout.write(`${HELP}\n`);
    return 0;
  }
  if (parsed.flags.has("--version") || parsed.flags.has("-V")) {
    process.stdout.write(`create-runba-plugin ${VERSION}\n`);
    return 0;
  }
  if (parsed.flags.has("--list") || parsed.flags.has("-l")) {
    for (const template of TEMPLATES) {
      process.stdout.write(`${template.name}\t${template.title}\t${template.description}\n`);
    }
    return 0;
  }
  let target = parsed.positionals[0];
  if (parsed.positionals.length > 1) {
    process.stderr.write("只接受一个项目目录参数\n");
    return 2;
  }
  if (target === undefined) {
    if (input.isTTY !== true) {
      process.stderr.write("缺少项目目录；非交互模式请运行 npm create runba-plugin <目录> -- --template <action|script|nsh>\n");
      return 2;
    }
    target = (await ask("项目目录（默认 runba-plugin）：")) || "runba-plugin";
  }
  let templateValue = parsed.values.get("--template") ?? parsed.values.get("-t");
  if (templateValue === undefined) {
    if (input.isTTY !== true) {
      process.stderr.write("缺少 --template；可选 action、script、nsh\n");
      return 2;
    }
    const answer = (await ask("模板（action/script/nsh，默认 script）：")) || "script";
    templateValue = answer;
  }
  let template;
  try {
    template = parseTemplate(templateValue);
  } catch (error) {
    process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
    return 2;
  }
  const name = parsed.values.get("--name");
  const id = parsed.values.get("--id");
  const description = parsed.values.get("--description");
  const author = parsed.values.get("--author");
  try {
    const result = scaffoldProject({
      target,
      template,
      ...(name === undefined ? {} : { name }),
      ...(id === undefined ? {} : { id }),
      ...(description === undefined ? {} : { description }),
      ...(author === undefined ? {} : { author }),
      ...(parsed.flags.has("--force") ? { force: true } : {}),
    });
    if (parsed.flags.has("--json")) {
      process.stdout.write(`${JSON.stringify({ ok: true, command: "create-runba-plugin", ...result }, null, 2)}\n`);
    } else {
      for (const line of formatScaffoldSummary(result)) {
        process.stdout.write(`${line}\n`);
      }
    }
    return 0;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    if (parsed.flags.has("--json")) {
      process.stdout.write(`${JSON.stringify({ ok: false, error: { code: "create-failed", message } })}\n`);
    } else {
      process.stderr.write(`create-runba-plugin 错误：${message}\n`);
    }
    return 1;
  }
}

/** 入口判断兼容 npm bin 符号链接，避免生成器被误 import 时执行交互。 */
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
  void main().then((code) => {
    process.exitCode = code;
  });
}
