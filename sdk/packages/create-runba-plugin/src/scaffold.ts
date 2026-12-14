// @author kongweiguang

//! 脚手架核心：读取随包分发的 sdk/templates 三类模板，替换清单与标记后写入目标目录。
//! 目标是用户项目目录，因此只在显式 --force 时覆盖已有模板文件，绝不删除用户其它文件。

import {
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export type TemplateName = "action" | "script" | "nsh";

export interface TemplateInfo {
  readonly name: TemplateName;
  readonly title: string;
  readonly description: string;
  readonly runtime: TemplateName;
}

export const TEMPLATES: readonly TemplateInfo[] = [
  {
    name: "action",
    title: "声明式动作",
    description: "不执行代码，由宿主执行复制文本/打开链接等受控动作",
    runtime: "action",
  },
  {
    name: "script",
    title: "自包含脚本",
    description: "TypeScript + @runba/sdk，构建为 QuickJS 可加载的全局 JS",
    runtime: "script",
  },
  {
    name: "nsh",
    title: "NSH 界面",
    description: "TSX + @runba/sdk/nsh + @runba/ui，真实 nsh build 生成 JS 界面",
    runtime: "nsh",
  },
];

export interface ScaffoldOptions {
  readonly target: string;
  readonly template: string;
  readonly name?: string;
  readonly id?: string;
  readonly description?: string;
  readonly author?: string;
  readonly force?: boolean;
  /** 测试可注入模板目录；默认为 dist/templates。 */
  readonly templatesRoot?: string;
}

export interface ScaffoldResult {
  readonly root: string;
  readonly template: TemplateName;
  readonly pluginId: string;
  readonly projectName: string;
  readonly displayName: string;
  readonly files: readonly string[];
}

const PLUGIN_ID_RE = /^[a-z0-9]+(?:-[a-z0-9]+)*(?:\.[a-z0-9]+(?:-[a-z0-9]+)*)+$/u;

/** 把目录名转为 npm 包名/插件后缀使用的 kebab-case，保留 ASCII 字母数字。 */
export function slugify(input: string): string {
  const normalized = input
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/gu, "-")
    .replace(/^-+|-+$/gu, "")
    .replace(/-{2,}/gu, "-");
  return normalized === "" ? "runba-plugin" : normalized;
}

/** 把项目名转为适合展示的名字，只做轻量分词，不改变用户显式传入的 --name。 */
export function displayNameFrom(input: string): string {
  const base = basename(resolve(input));
  if (base === "." || base === "") return "Runba Plugin";
  const words = base
    .replace(/[_\s]+/gu, "-")
    .split("-")
    .filter((word) => word !== "");
  if (words.length === 0) return "Runba Plugin";
  return words
    .map((word) => (word.length === 0 ? word : `${word[0]?.toUpperCase() ?? ""}${word.slice(1)}`))
    .join(" ");
}

/** 校验插件 ID 是否符合 v1 反向域名规则与长度限制，避免生成后预检才失败。 */
export function validatePluginId(id: string): void {
  if (id.length < 3 || id.length > 64 || !PLUGIN_ID_RE.test(id)) {
    throw new Error(
      `插件 ID 非法：${id}。需为 3–64 字符的小写反向域名（如 dev.example.my-plugin），每段以字母数字开头结尾`,
    );
  }
}

/** 校验清单文本字段：首尾无空白、无控制字符且长度在契约范围内。 */
export function validateTextField(
  label: string,
  value: string,
  minLength: number,
  maxLength: number,
): void {
  if (value.trim() !== value || value.length < minLength || value.length > maxLength) {
    throw new Error(`${label} 需为 ${minLength}–${maxLength} 字符且首尾无空白`);
  }
  for (const ch of value) {
    const code = ch.codePointAt(0) ?? 0;
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      throw new Error(`${label} 不能包含控制字符或换行`);
    }
  }
}

/** 解析模板名并给出可用列表，未知模板按用法错误处理。 */
export function parseTemplate(value: string): TemplateName {
  if (value === "action" || value === "script" || value === "nsh") return value;
  throw new Error(
    `未知模板 ${value}；可用模板：${TEMPLATES.map((item) => item.name).join(", ")}`,
  );
}

/** 读取模板目录中的全部普通文件，按相对路径排序并拒绝符号链接。 */
function listTemplateFiles(root: string): string[] {
  const result: string[] = [];
  const visit = (directory: string, relDir: string): void => {
    for (const entry of readdirSync(directory)) {
      if (entry === "node_modules" || entry === "dist" || entry === ".runba" || entry.endsWith(".runba")) {
        continue;
      }
      const full = join(directory, entry);
      const rel = relDir === "" ? entry : `${relDir}/${entry}`;
      const stat = lstatSync(full);
      if (stat.isSymbolicLink()) continue;
      if (stat.isDirectory()) visit(full, rel);
      else if (stat.isFile()) result.push(rel);
    }
  };
  visit(root, "");
  return result.sort();
}

/** 判断模板文件按文本替换还是按二进制复制，避免破坏 PNG 图标字节。 */
function isTextTemplate(relativePath: string): boolean {
  return /\.(?:json|md|ts|tsx|mjs|js|cjs|txt|gitignore)$/u.test(relativePath) || basename(relativePath) === ".gitignore";
}

/** 执行占位符替换；只替换模板约定的元数据标记，不触碰用户源码其它内容。 */
function applyTokens(content: string, tokens: Record<string, string>): string {
  let result = content;
  for (const [key, value] of Object.entries(tokens)) {
    result = result.split(key).join(value);
  }
  return result;
}

/** 生成新插件项目：读取三类模板之一、替换元数据并返回写入文件清单。 */
export function scaffoldProject(options: ScaffoldOptions): ScaffoldResult {
  const template = parseTemplate(options.template);
  const root = resolve(options.target);
  if (existsSync(root)) {
    const stat = statSync(root);
    if (!stat.isDirectory()) {
      throw new Error(`目标路径已存在且不是目录：${root}`);
    }
    if (!options.force && readdirSync(root).length > 0) {
      throw new Error(`目标目录非空：${root}；确认覆盖模板文件请加 --force，已有其它文件不会被删除`);
    }
  }
  const projectBase = basename(root) === "" ? "runba-plugin" : basename(root);
  const projectName = slugify(projectBase);
  const displayName = options.name ?? displayNameFrom(projectBase);
  const pluginId = options.id ?? `dev.runba.${slugify(projectBase)}`;
  const description = options.description ?? "使用 Runba 模板创建的插件";
  const author = options.author ?? "Runba Developer";
  validatePluginId(pluginId);
  validateTextField("名称", displayName, 1, 64);
  validateTextField("描述", description, 1, 512);
  validateTextField("作者", author, 1, 64);
  if (projectName.length > 214) {
    throw new Error("项目名过长，无法作为 npm package name");
  }
  const templatesRoot =
    options.templatesRoot ?? join(dirname(fileURLToPath(import.meta.url)), "templates");
  const templateDir = join(templatesRoot, template);
  if (!existsSync(join(templateDir, "plugin.json"))) {
    throw new Error(`模板 ${template} 不存在或缺少 plugin.json：${templateDir}`);
  }
  const sourceFiles = listTemplateFiles(templateDir);
  const tokens: Record<string, string> = {
    __PLUGIN_ID__: pluginId,
    __PLUGIN_NAME__: displayName,
    __PLUGIN_DESCRIPTION__: description,
    __PLUGIN_AUTHOR__: author,
    __PROJECT_NAME__: projectName,
  };
  const written: string[] = [];
  for (const rel of sourceFiles) {
    const sourcePath = join(templateDir, ...rel.split("/"));
    const destination = join(root, ...rel.split("/"));
    const targetDir = dirname(destination);
    mkdirSync(targetDir, { recursive: true });
    if (isTextTemplate(rel)) {
      const content = readFileSync(sourcePath, "utf8");
      writeFileSync(destination, applyTokens(content, tokens), "utf8");
    } else {
      writeFileSync(destination, readFileSync(sourcePath));
    }
    written.push(rel);
  }
  return {
    root,
    template,
    pluginId,
    projectName,
    displayName,
    files: written,
  };
}

/** 汇总脚手架结果供文本输出与 JSON 模式复用。 */
export function formatScaffoldSummary(result: ScaffoldResult): string[] {
  return [
    `已创建 ${result.template} 插件项目：${result.root}`,
    `插件 ID：${result.pluginId}`,
    `显示名称：${result.displayName}`,
    `文件（${result.files.length}）：${result.files.join(", ")}`,
    "下一步：",
    `  cd "${result.root}"`,
    "  runba check",
    "  runba test",
    "  runba dev" + (result.template === "action" ? " --command copy" : result.template === "script" ? ' --command count --input "你好"' : " --command panel"),
    "  runba pack",
    "  runba inspect dist/" + `${result.pluginId}-1.0.0.runba`,
    "  runba install . --isolated-root $env:TEMP\\runba-trial --yes    # 需先构建真实 runba-plugin-host；只写临时隔离根，正式使用请在插件中心本地导入",
    "  提示：本地未发布时，可在仓库的 sdk/packages/cli 执行 npm run build && npm link 提供 runba 命令；隔离安装不是插件中心正式导入。",
  ];
}
