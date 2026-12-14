// @author kongweiguang

//! 将 script 插件的 TypeScript/ESM 源码打包为自包含的全局脚本。
//! 运行时不提供模块加载器，所以这里只支持静态 import/export，把本地模块与
//! @runba/sdk 等纯 JS/TS 依赖内联进 IIFE，并拒绝 Node 内建模块、nsh 与外部运行时依赖。

import { existsSync, statSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { stripTypeScriptTypes } from "node:module";
import { CliError } from "./errors.js";
import { isRegularFile, readText, toPosixPath } from "./fs-utils.js";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_PACKAGES_DIR = resolve(HERE, "..", "..");
const REPO_SDK_DIR = resolve(REPO_PACKAGES_DIR, "..");

const NODE_BUILTINS = new Set([
  "assert",
  "async_hooks",
  "buffer",
  "child_process",
  "cluster",
  "console",
  "constants",
  "crypto",
  "dgram",
  "diagnostics_channel",
  "dns",
  "domain",
  "events",
  "fs",
  "http",
  "http2",
  "https",
  "inspector",
  "module",
  "net",
  "os",
  "path",
  "perf_hooks",
  "process",
  "punycode",
  "querystring",
  "readline",
  "repl",
  "stream",
  "string_decoder",
  "sys",
  "timers",
  "tls",
  "trace_events",
  "tty",
  "url",
  "util",
  "v8",
  "vm",
  "wasi",
  "worker_threads",
  "zlib",
]);

export interface ScriptBundleResult {
  readonly code: string;
  readonly modules: readonly string[];
}

interface ModuleRecord {
  readonly id: string;
  readonly path: string;
  code: string;
}

interface ResolvedModule {
  readonly path: string;
  readonly id: string;
}

/** 解析静态导入路径：只允许项目内相对文件、已安装包与仓库内 @runba 包。 */
class BundleResolver {
  readonly root: string;
  readonly packages = new Map<string, string>();

  /** 构造解析器并固定项目根，避免不同入口产生不同模块 ID。 */
  constructor(root: string) {
    this.root = resolve(root);
  }

  /** 将模块绝对路径映射为包内或项目相对的稳定 ID，便于错误定位与循环引用缓存。 */
  moduleId(path: string): string {
    const resolved = resolve(path);
    for (const [packageDir, packageName] of this.packages) {
      const rel = relative(packageDir, resolved);
      if (rel !== "" && !rel.startsWith("..") && !isAbsolute(rel)) {
        return `pkg:${packageName}/${toPosixPath(rel)}`;
      }
    }
    const rootRel = relative(this.root, resolved);
    if (rootRel === "" || (!rootRel.startsWith("..") && !isAbsolute(rootRel))) {
      return toPosixPath(rootRel);
    }
    return toPosixPath(resolved).replace(/^[A-Za-z]:/u, (drive) => drive.toLowerCase());
  }

  /** 定位 bare specifier 的包目录：项目 node_modules 优先，其次环境变量与仓库包。 */
  findPackageDir(packageName: string): string | undefined {
    const searchRoots: string[] = [];
    let cursor = this.root;
    for (let depth = 0; depth < 6; depth += 1) {
      searchRoots.push(join(cursor, "node_modules", packageName));
      const parent = dirname(cursor);
      if (parent === cursor) break;
      cursor = parent;
    }
    if (packageName === "@runba/sdk" && process.env["RUNBA_SDK_ROOT"] !== undefined) {
      searchRoots.unshift(resolve(process.env["RUNBA_SDK_ROOT"]));
    }
    if (packageName === "@runba/ui" && process.env["RUNBA_UI_ROOT"] !== undefined) {
      searchRoots.unshift(resolve(process.env["RUNBA_UI_ROOT"]));
    }
    if (packageName === "@runba/contracts" && process.env["RUNBA_CONTRACTS_ROOT"] !== undefined) {
      searchRoots.unshift(resolve(process.env["RUNBA_CONTRACTS_ROOT"]));
    }
    if (packageName === "@runba/sdk") searchRoots.push(join(REPO_PACKAGES_DIR, "sdk"));
    if (packageName === "@runba/ui") searchRoots.push(join(REPO_PACKAGES_DIR, "ui"));
    if (packageName === "@runba/contracts") searchRoots.push(REPO_SDK_DIR);
    for (const candidate of searchRoots) {
      if (existsSync(join(candidate, "package.json"))) {
        const resolved = resolve(candidate);
        this.packages.set(resolved, packageName);
        return resolved;
      }
    }
    return undefined;
  }

  /** 按 package.json exports/main 解析包内入口，并在 dist 尚未构建时回退到仓库 src。 */
  resolvePackageEntry(packageDir: string, packageName: string, subpath: string): string {
    const packageJson = JSON.parse(readText(join(packageDir, "package.json"), "invalid-package")) as {
      exports?: unknown;
      main?: unknown;
      module?: unknown;
    };
    const key = subpath === "" ? "." : `./${subpath}`;
    let target: string | undefined;
    const pickCondition = (value: unknown): string | undefined => {
      if (typeof value === "string") return value;
      if (typeof value === "object" && value !== null && !Array.isArray(value)) {
        const record = value as Record<string, unknown>;
        for (const condition of ["import", "default", "node", "require"]) {
          const picked = pickCondition(record[condition]);
          if (picked !== undefined) return picked;
        }
      }
      return undefined;
    };
    if (typeof packageJson.exports === "string") {
      if (key === ".") target = packageJson.exports;
    } else if (typeof packageJson.exports === "object" && packageJson.exports !== null) {
      const exportsRecord = packageJson.exports as Record<string, unknown>;
      if (Object.hasOwn(exportsRecord, key)) {
        target = pickCondition(exportsRecord[key]);
      } else if (!Object.keys(exportsRecord).some((entry) => entry.startsWith("."))) {
        if (key === ".") target = pickCondition(exportsRecord);
      }
    }
    if (target === undefined) {
      if (subpath !== "") {
        target = `./${subpath}`;
      } else if (typeof packageJson.module === "string") {
        target = packageJson.module;
      } else if (typeof packageJson.main === "string") {
        target = packageJson.main;
      } else {
        target = "./index.js";
      }
    }
    const direct = resolve(packageDir, target);
    if (isRegularFile(direct)) return direct;
    const normalized = target.replace(/^\.\//u, "");
    if (normalized.endsWith(".js")) {
      const distIndex = normalized.lastIndexOf("dist/");
      const candidates: string[] = [];
      if (distIndex >= 0) {
        candidates.push(
          join(packageDir, `${normalized.slice(0, distIndex)}src/${normalized.slice(distIndex + 5, -3)}.ts`),
        );
      }
      candidates.push(join(packageDir, `${normalized.slice(0, -3)}.ts`));
      for (const candidate of candidates) {
        if (isRegularFile(candidate)) return candidate;
      }
    }
    throw new CliError(
      "unresolved-import",
      `无法解析包 ${packageName}${subpath === "" ? "" : `/${subpath}`} 的入口 ${target}`,
    );
  }

  /** 解析一个 import 说明符到绝对文件路径与稳定模块 ID。 */
  resolve(specifier: string, importerPath: string): ResolvedModule {
    if (specifier.startsWith("node:") || NODE_BUILTINS.has(specifier.split("/")[0] ?? "")) {
      throw new CliError(
        "forbidden-import",
        `script 插件不能导入 Node 内建模块 ${specifier}；请改用受控宿主方法`,
      );
    }
    if (specifier === "nsh" || specifier.startsWith("nsh/")) {
      throw new CliError(
        "forbidden-import",
        "script 插件不能导入 nsh；界面插件请使用 nsh 运行时并放在 App.tsx",
      );
    }
    if (specifier.startsWith(".") || specifier.startsWith("/")) {
      if (specifier.startsWith("/")) {
        throw new CliError("forbidden-import", `不允许绝对路径导入 ${specifier}`);
      }
      const base = resolve(dirname(importerPath), specifier);
      const candidates = [
        base,
        `${base}.ts`,
        `${base}.mjs`,
        `${base}.js`,
        `${base}.cjs`,
        `${base}.json`,
        join(base, "index.ts"),
        join(base, "index.mjs"),
        join(base, "index.js"),
        join(base, "index.json"),
      ];
      const found = candidates.find((candidate) => isRegularFile(candidate));
      if (found === undefined) {
        throw new CliError(
          "unresolved-import",
          `无法解析导入 ${specifier}（来自 ${toPosixPath(relative(this.root, importerPath))}）`,
        );
      }
      const rootRel = relative(this.root, found);
      if (rootRel.startsWith("..") || isAbsolute(rootRel)) {
        for (const [packageDir, packageName] of this.packages) {
          const rel = relative(packageDir, found);
          if (!rel.startsWith("..") && !isAbsolute(rel)) {
            return { path: found, id: `pkg:${packageName}/${toPosixPath(rel)}` };
          }
        }
        // 项目相对导入逃出项目根时拒绝，避免把任意本机文件打进插件包。
        throw new CliError(
          "forbidden-import",
          `相对导入 ${specifier} 越出插件项目目录，拒绝打包外部文件`,
        );
      }
      return { path: found, id: toPosixPath(rootRel) };
    }
    const parts = specifier.split("/");
    const packageName = specifier.startsWith("@") ? `${parts[0]}/${parts[1] ?? ""}` : (parts[0] ?? "");
    const subpath = specifier.startsWith("@") ? parts.slice(2).join("/") : parts.slice(1).join("/");
    const packageDir = this.findPackageDir(packageName);
    if (packageDir === undefined) {
      throw new CliError(
        "unresolved-import",
        `无法解析依赖 ${specifier}；请安装依赖或设置对应的 RUNBA_*_ROOT，script 包必须自包含`,
      );
    }
    const entry = this.resolvePackageEntry(packageDir, packageName, subpath);
    const rel = relative(packageDir, entry);
    return { path: entry, id: `pkg:${packageName}/${toPosixPath(rel)}` };
  }
}

interface StatementRewrite {
  readonly replacement: string;
  readonly dependencies: { readonly specifier: string }[];
}

/** 把注释、字符串与模板字面量替换为空格但保留换行，供顶层语句扫描定位。 */
function maskNonCode(source: string): string {
  const out = source.split("");
  const blank = (index: number): void => {
    const ch = source[index];
    if (ch !== "\n" && ch !== "\r") out[index] = " ";
  };
  let index = 0;
  while (index < source.length) {
    const ch = source[index];
    const next = source[index + 1];
    if (ch === "/" && next === "/") {
      blank(index);
      blank(index + 1);
      index += 2;
      while (index < source.length && source[index] !== "\n") {
        blank(index);
        index += 1;
      }
      continue;
    }
    if (ch === "/" && next === "*") {
      blank(index);
      blank(index + 1);
      index += 2;
      while (index < source.length) {
        if (source[index] === "*" && source[index + 1] === "/") {
          blank(index);
          blank(index + 1);
          index += 2;
          break;
        }
        blank(index);
        index += 1;
      }
      continue;
    }
    if (ch === "\"" || ch === "'") {
      const quote = ch;
      blank(index);
      index += 1;
      while (index < source.length) {
        const current = source[index];
        blank(index);
        index += 1;
        if (current === "\\") {
          if (index < source.length) {
            blank(index);
            index += 1;
          }
          continue;
        }
        if (current === quote) break;
      }
      continue;
    }
    if (ch === "`") {
      blank(index);
      index += 1;
      while (index < source.length) {
        const current = source[index];
        blank(index);
        index += 1;
        if (current === "\\") {
          if (index < source.length) {
            blank(index);
            index += 1;
          }
          continue;
        }
        if (current === "`") break;
      }
      continue;
    }
    index += 1;
  }
  return out.join("");
}

/** 从语句起点扫描到分号或声明结束，扫描时基于掩码文本避免字符串内括号干扰。 */
function findStatementEnd(masked: string, start: number, kind: "import" | "export"): number {
  const afterKeyword = masked.slice(start).replace(/^(?:import|export)\s+/u, "");
  const declaration = /^(?:async\s+)?function\b/u.test(afterKeyword) || /^class\b/u.test(afterKeyword);
  let depth = 0;
  let sawBrace = false;
  let sawFrom = !afterKeyword.startsWith("{") && !afterKeyword.startsWith("*");
  for (let index = start; index < masked.length; index += 1) {
    const ch = masked[index];
    if (ch === "{") {
      depth += 1;
      sawBrace = true;
    } else if (ch === "(" || ch === "[") {
      depth += 1;
    } else if (ch === "}" || ch === ")" || ch === "]") {
      depth -= 1;
      if (declaration && ch === "}" && depth === 0 && sawBrace) {
        const immediateNext = masked[index + 1] ?? "";
        return immediateNext === ";" ? index + 2 : index + 1;
      }
      if (!declaration && ch === "}" && depth === 0) {
        const slice = masked.slice(index + 1);
        if (/^\s*from\b/u.test(slice)) sawFrom = true;
      }
    } else if (ch === ";" && depth === 0) {
      return index + 1;
    } else if ((ch === "\n" || ch === "\r") && depth === 0) {
      const before = masked.slice(start, index);
      if (kind === "export") {
        if (/\b(?:const|let|var)\b/u.test(before)) return index;
      } else if (sawFrom && (before.includes("from") || !before.includes("{"))) {
        return index;
      }
    } else if (ch !== undefined && /[A-Za-z]/u.test(ch) && depth === 0) {
      if (masked.startsWith("from", index) && !/[A-Za-z0-9_$]/u.test(masked[index - 1] ?? "")) {
        sawFrom = true;
      }
    }
  }
  return masked.length;
}

/** 解析 import 子句，生成依赖 require 与局部绑定；遇到命名空间/别名保持 ESM 语义。 */
function rewriteImportStatement(statement: string, resolveSpecifier: (specifier: string) => string): StatementRewrite {
  const trimmed = statement.trim().replace(/;$/u, "").trim();
  const sideEffect = /^import\s*["']([^"']+)["']$/u.exec(trimmed);
  if (sideEffect !== null) {
    const specifier = sideEffect[1] ?? "";
    return {
      replacement: `${resolveSpecifier(specifier)};`,
      dependencies: [{ specifier }],
    };
  }
  const match = /^import\s+([\s\S]+?)\s+from\s+["']([^"']+)["']$/u.exec(trimmed);
  if (match === null) {
    throw new CliError("unsupported-syntax", `无法识别的 import 语句：${trimmed.slice(0, 120)}`);
  }
  const clause = match[1]?.trim() ?? "";
  const specifier = match[2] ?? "";
  const requireExpr = resolveSpecifier(specifier);
  const lines: string[] = [`var __mod = ${requireExpr};`];
  let rest = clause;
  let defaultName: string | undefined;
  if (rest.startsWith("*")) {
    const ns = /^\*\s+as\s+([A-Za-z_$][\w$]*)$/u.exec(rest);
    if (ns === null) {
      throw new CliError("unsupported-syntax", `无法识别的命名空间导入：${clause}`);
    }
    lines.push(`var ${ns[1]} = __mod;`);
    return { replacement: lines.join(" "), dependencies: [{ specifier }] };
  }
  if (!rest.startsWith("{")) {
    const comma = rest.indexOf(",");
    if (comma >= 0) {
      defaultName = rest.slice(0, comma).trim();
      rest = rest.slice(comma + 1).trim();
    } else {
      defaultName = rest.trim();
      rest = "";
    }
    if (!/^[A-Za-z_$][\w$]*$/u.test(defaultName ?? "")) {
      throw new CliError("unsupported-syntax", `无法识别的默认导入：${clause}`);
    }
  }
  if (defaultName !== undefined) {
    lines.push(`var ${defaultName} = __default(__mod);`);
  }
  if (rest !== "") {
    if (rest.startsWith("*")) {
      const ns = /^\*\s+as\s+([A-Za-z_$][\w$]*)$/u.exec(rest);
      if (ns === null) {
        throw new CliError("unsupported-syntax", `无法识别的命名空间导入：${clause}`);
      }
      lines.push(`var ${ns[1]} = __mod;`);
    } else {
      if (!rest.startsWith("{") || !rest.endsWith("}")) {
        throw new CliError("unsupported-syntax", `无法识别的具名导入：${clause}`);
      }
      const specifiers = rest
        .slice(1, -1)
        .split(",")
        .map((part) => part.trim())
        .filter((part) => part !== "");
      const bindings: string[] = [];
      for (const item of specifiers) {
        const pieces = item.split(/\s+as\s+/u);
        const imported = pieces[0]?.trim() ?? "";
        const local = (pieces[1] ?? imported).trim();
        if (!/^[A-Za-z_$][\w$]*$/u.test(imported) || !/^[A-Za-z_$][\w$]*$/u.test(local)) {
          throw new CliError("unsupported-syntax", `无法识别的导入项：${item}`);
        }
        bindings.push(imported === local ? imported : `${imported}: ${local}`);
      }
      if (bindings.length > 0) {
        lines.push(`var { ${bindings.join(", ")} } = __mod;`);
      }
    }
  }
  return { replacement: lines.join(" "), dependencies: [{ specifier }] };
}

/** 解析 export 列表/重导出，兼容本地别名与 export * from。 */
function rewriteExportStatement(statement: string, resolveSpecifier: (specifier: string) => string): StatementRewrite {
  const trimmed = statement.trim().replace(/;$/u, "").trim();
  if (trimmed.startsWith("export default")) {
    throw new CliError("internal", "export default 应在扫描阶段直接改写");
  }
  const starAs = /^export\s+\*\s+as\s+([A-Za-z_$][\w$]*)\s+from\s+["']([^"']+)["']$/u.exec(trimmed);
  if (starAs !== null) {
    const local = starAs[1] ?? "";
    const specifier = starAs[2] ?? "";
    return {
      replacement: `exports.${local} = ${resolveSpecifier(specifier)};`,
      dependencies: [{ specifier }],
    };
  }
  const star = /^export\s+\*\s+from\s+["']([^"']+)["']$/u.exec(trimmed);
  if (star !== null) {
    const specifier = star[1] ?? "";
    const requireExpr = resolveSpecifier(specifier);
    return {
      replacement:
        `var __reStar = ${requireExpr}; ` +
        `Object.keys(__reStar).forEach(function (key) { if (key !== "default" && key !== "__esModule") exports[key] = __reStar[key]; });`,
      dependencies: [{ specifier }],
    };
  }
  const list = /^export\s*\{([\s\S]*)\}\s*(?:from\s+["']([^"']+)["'])?$/u.exec(trimmed);
  if (list !== null) {
    const rawItems = list[1] ?? "";
    const specifier = list[2];
    const items = rawItems
      .split(",")
      .map((part) => part.trim())
      .filter((part) => part !== "");
    const lines: string[] = [];
    if (specifier !== undefined) {
      lines.push(`var __reList = ${resolveSpecifier(specifier)};`);
    }
    for (const item of items) {
      const pieces = item.split(/\s+as\s+/u);
      const local = (pieces[0] ?? "").trim();
      const exported = (pieces[1] ?? local).trim();
      if (!/^[A-Za-z_$][\w$]*$/u.test(local) || !/^[A-Za-z_$][\w$]*$/u.test(exported)) {
        throw new CliError("unsupported-syntax", `无法识别的导出项：${item}`);
      }
      if (specifier !== undefined) {
        lines.push(`exports.${exported} = __reList.${local};`);
      } else {
        lines.push(`exports.${exported} = ${local};`);
      }
    }
    return {
      replacement: lines.join(" "),
      dependencies: specifier === undefined ? [] : [{ specifier }],
    };
  }
  if (/^export\s+(?:async\s+)?function\b/u.test(trimmed) || /^export\s+class\b/u.test(trimmed)) {
    const fn = /\b(?:async\s+)?function\s+([A-Za-z_$][\w$]*)/u.exec(trimmed);
    const cls = /\bclass\s+([A-Za-z_$][\w$]*)/u.exec(trimmed);
    const name = fn?.[1] ?? cls?.[1];
    if (name === undefined) {
      throw new CliError("unsupported-syntax", `导出的函数或类缺少名称：${trimmed.slice(0, 80)}`);
    }
    const body = trimmed.replace(/^export\s+/u, "");
    return {
      replacement: `${body}\nexports.${name} = ${name};`,
      dependencies: [],
    };
  }
  if (/^export\s+(?:const|let|var)\b/u.test(trimmed)) {
    const body = trimmed.replace(/^export\s+/u, "");
    const names = collectDeclaredNames(body);
    if (names.length === 0) {
      throw new CliError("unsupported-syntax", `无法解析导出变量：${trimmed.slice(0, 80)}`);
    }
    return {
      replacement: `${body}\n${names.map((name) => `exports.${name} = ${name};`).join(" ")}`,
      dependencies: [],
    };
  }
  throw new CliError("unsupported-syntax", `无法识别的 export 语句：${trimmed.slice(0, 120)}`);
}

/** 提取简单变量声明的顶层名称；解构导出属于未支持语法，明确报错优于静默漏导出。 */
function collectDeclaredNames(statement: string): string[] {
  const match = /^(?:const|let|var)\s+([\s\S]+)$/u.exec(statement);
  if (match === null) return [];
  const body = match[1] ?? "";
  if (body.trimStart().startsWith("{") || body.trimStart().startsWith("[")) {
    throw new CliError("unsupported-syntax", "暂不支持解构形式的 export 声明，请先声明再 export { ... }");
  }
  const names: string[] = [];
  let depth = 0;
  let segment = "";
  let quote: string | undefined;
  const flush = (): void => {
    const name = /^([A-Za-z_$][\w$]*)/u.exec(segment.trim())?.[1];
    if (name !== undefined) names.push(name);
    segment = "";
  };
  for (let index = 0; index < body.length; index += 1) {
    const ch = body[index];
    if (quote !== undefined) {
      segment += ch;
      if (ch === "\\") {
        segment += body[index + 1] ?? "";
        index += 1;
      } else if (ch === quote) {
        quote = undefined;
      }
      continue;
    }
    if (ch === "\"" || ch === "'" || ch === "`") {
      quote = ch;
      segment += ch;
      continue;
    }
    if (ch === "{" || ch === "(" || ch === "[") depth += 1;
    if (ch === "}" || ch === ")" || ch === "]") depth -= 1;
    if (ch === "," && depth === 0) {
      flush();
      continue;
    }
    if (ch === ";" && depth === 0) break;
    segment += ch;
  }
  flush();
  return names;
}

/** 把已剥离类型的 ESM 模块改写为 CommonJS 风格函数体，并立即解析其静态依赖。 */
function transformModule(
  source: string,
  filePath: string,
  resolveSpecifier: (specifier: string) => string,
): string {
  const masked = maskNonCode(source);
  const chunks: string[] = [];
  let cursor = 0;
  let index = 0;
  while (index < masked.length) {
    const ch = masked[index];
    const previousChar = index === 0 ? "\n" : (masked[index - 1] ?? "\n");
    const lineStart = previousChar === "\n" || previousChar === "\r";
    const boundary =
      lineStart || previousChar === ";" || previousChar === "}" || /\s/u.test(previousChar);
    if (
      boundary &&
      masked.startsWith("export default", index) &&
      !/[A-Za-z0-9_$]/u.test(masked[index - 1] ?? "")
    ) {
      chunks.push(source.slice(cursor, index));
      chunks.push("exports.default =");
      index += "export default".length;
      cursor = index;
      continue;
    }
    const isImport = masked.startsWith("import", index) && /^import\b/u.test(masked.slice(index));
    const isExport = masked.startsWith("export", index) && /^export\b/u.test(masked.slice(index));
    if (
      boundary &&
      previousChar !== "." &&
      !/[A-Za-z0-9_$]/u.test(masked[index - 1] ?? "") &&
      (isImport || isExport)
    ) {
      const kind = isImport ? "import" : "export";
      const end = findStatementEnd(masked, index, kind);
      const statement = source.slice(index, end);
      const stripped = statement
        .replace(/^\s*import\s+/u, "import ")
        .replace(/^\s*export\s+/u, "export ");
      if (kind === "import" && /^import\s*\(/u.test(stripped)) {
        throw new CliError(
          "unsupported-syntax",
          `script 入口不支持动态 import（${toPosixPath(relative(process.cwd(), filePath))}）`,
        );
      }
      chunks.push(source.slice(cursor, index));
      const rewritten = kind === "import" ? rewriteImportStatement(statement, resolveSpecifier) : rewriteExportStatement(statement, resolveSpecifier);
      chunks.push(rewritten.replacement);
      index = end;
      cursor = end;
      continue;
    }
    index += 1;
  }
  chunks.push(source.slice(cursor));
  return chunks.join("");
}

/**
 * 为类型剥离生成稳定的相对 sourceURL：只使用项目内相对模块 ID 或包 ID，绝不写入
 * 盘符与绝对目录。这样 dev 调试的堆栈仍能指向源文件，同时避免打包产物泄露用户
 * 目录、临时根路径，并保证同一源码在不同绝对路径下构建出相同字节。
 */
function sourceUrlForModule(root: string, filePath: string, moduleId: string): string {
  if (moduleId.startsWith("pkg:")) return moduleId;
  if (!moduleId.startsWith("/") && !/^[A-Za-z]:\//u.test(moduleId)) return moduleId;
  const rel = toPosixPath(relative(root, filePath));
  if (rel !== "" && !isAbsolute(rel) && !/^[A-Za-z]:\//u.test(rel) && !rel.startsWith("../")) {
    return rel;
  }
  const basename = toPosixPath(filePath).split("/").pop() ?? "module.ts";
  return `external/${basename}`;
}

/**
 * 剥离 TypeScript 类型标注；只支持可被 Node 24 stripTypeScriptTypes 转换的语法。
 * sourceUrl 使用稳定模块 ID 而非绝对路径，保持调试可定位又不泄露主机路径。
 */
function stripTypes(source: string, filePath: string, sourceUrl: string): string {
  if (!filePath.endsWith(".ts") && !filePath.endsWith(".mts")) return source;
  try {
    return stripTypeScriptTypes(source, { mode: "transform", sourceUrl });
  } catch (error) {
    throw new CliError(
      "invalid-typescript",
      `TypeScript 转换失败 ${toPosixPath(relative(process.cwd(), filePath))}：${error instanceof Error ? error.message : String(error)}`,
    );
  }
}

/** 静态检查不支持的特性，提前给出比运行时错误更明确的 CLI 诊断。 */
function assertSupportedSyntax(source: string, filePath: string): void {
  if (/^\s*#!.*$/mu.test(source)) {
    throw new CliError("unsupported-syntax", `script 源码不允许 shebang：${filePath}`);
  }
  if (/\bimport\s*\(/u.test(source)) {
    throw new CliError("unsupported-syntax", `script 源码不支持动态 import()：${filePath}`);
  }
}

export interface ScriptBundleOptions {
  readonly root: string;
  readonly entryPath: string;
}

/** 从入口递归打包所有本地/包内模块为单个 IIFE 全局脚本，入口需最终安装 runbaMain。 */
export function bundleScript(options: ScriptBundleOptions): ScriptBundleResult {
  const resolver = new BundleResolver(options.root);
  const entryPath = resolve(options.entryPath);
  const records = new Map<string, ModuleRecord>();
  const queue: string[] = [];
  const registeredPaths = new Set<string>();

  const register = (resolved: ResolvedModule): string => {
    if (records.has(resolved.id)) return resolved.id;
    records.set(resolved.id, { id: resolved.id, path: resolved.path, code: "" });
    if (!registeredPaths.has(resolved.path)) {
      registeredPaths.add(resolved.path);
      queue.push(resolved.path);
    }
    return resolved.id;
  };

  const entryId = register({
    path: entryPath,
    id: resolver.moduleId(entryPath),
  });

  while (queue.length > 0) {
    const filePath = queue.shift() as string;
    if (!isRegularFile(filePath)) {
      throw new CliError("missing-entry-source", `模块不存在：${filePath}`);
    }
    if (filePath.endsWith(".tsx")) {
      throw new CliError(
        "forbidden-import",
        `script 插件不能导入 TSX 模块 ${toPosixPath(relative(options.root, filePath))}；界面请使用 nsh 模板`,
      );
    }
    const raw = readText(filePath, "invalid-source");
    if (filePath.endsWith(".json")) {
      const parsed = JSON.parse(raw) as unknown;
      const id = resolver.moduleId(filePath);
      const record = records.get(id);
      if (record !== undefined) {
        record.code = `module.exports = ${JSON.stringify(parsed)};`;
      }
      continue;
    }
    assertSupportedSyntax(raw, filePath);
    const id = resolver.moduleId(filePath);
    const js = stripTypes(raw, filePath, sourceUrlForModule(options.root, filePath, id));
    const code = transformModule(js, filePath, (specifier) => {
      const resolved = resolver.resolve(specifier, filePath);
      const resolvedId = register(resolved);
      return `__require(${JSON.stringify(resolvedId)})`;
    });
    const record = records.get(id);
    if (record === undefined) {
      throw new CliError("internal", `模块注册丢失：${id}`);
    }
    record.code = code;
  }

  const moduleEntries = [...records.values()]
    .sort((left, right) => (left.id < right.id ? -1 : left.id > right.id ? 1 : 0))
    .map(
      (record) =>
        `${JSON.stringify(record.id)}: function (module, exports, __require) {\n` +
        `Object.defineProperty(exports, "__esModule", { value: true });\n` +
        `${record.code}\n}`,
    );
  const code =
    `(function () {\n` +
    `"use strict";\n` +
    `var __modules = {\n${moduleEntries.join(",\n")}\n};\n` +
    `var __cache = {};\n` +
    `function __require(id) {\n` +
    `  if (Object.prototype.hasOwnProperty.call(__cache, id)) return __cache[id].exports;\n` +
    `  var factory = __modules[id];\n` +
    `  if (typeof factory !== "function") throw new Error("Cannot find bundled module " + id);\n` +
    `  var module = { exports: {} };\n` +
    `  __cache[id] = module;\n` +
    `  factory(module, module.exports, __require);\n` +
    `  return module.exports;\n` +
    `}\n` +
    `function __default(module) {\n` +
    `  return module && module.__esModule ? module.default : module;\n` +
    `}\n` +
    `var __entry = __require(${JSON.stringify(entryId)});\n` +
    `if (typeof globalThis.runbaMain !== "function") {\n` +
    `  var __candidate = __entry && (__entry.default || __entry.runbaMain || __entry.handler);\n` +
    `  if (typeof __candidate === "function") globalThis.runbaMain = __candidate;\n` +
    `  else if (__candidate && typeof __candidate.runbaMain === "function") globalThis.runbaMain = __candidate.runbaMain;\n` +
    `}\n` +
    `})();\n`;
  return {
    code,
    modules: [...records.keys()].sort(),
  };
}

/** 检查打包结果不含顶层 ESM 语法或遗留模块加载调用，避免 QuickJS 加载失败。 */
export function assertSelfContainedScript(code: string): void {
  const trimmed = code.trimStart();
  if (/^(?:import|export)\b/mu.test(trimmed)) {
    throw new CliError("bundle-invalid", "打包结果仍含顶层 import/export，未形成自包含脚本");
  }
  if (code.includes("\u0000") || code.startsWith("\u001c")) {
    throw new CliError("bundle-invalid", "打包结果包含二进制或 QuickJS 字节码标记");
  }
  if (!code.includes("globalThis.runbaMain")) {
    throw new CliError("missing-runba-main", "打包结果未安装 globalThis.runbaMain，请导出命令或调用 defineCommand");
  }
}

/** 判断路径是否位于项目目录内，供错误信息裁剪与测试断言复用。 */
export function isInsideRoot(root: string, path: string): boolean {
  const rel = relative(resolve(root), resolve(path));
  return rel !== "" && !rel.startsWith("..") && !isAbsolute(rel);
}

/** 为 NSH 构建查找项目可用的 @runba 包目录，复用 script 打包器的搜索顺序。 */
export function locateRunbaPackageDir(packageName: string, projectRoot: string): string | undefined {
  const resolver = new BundleResolver(projectRoot);
  return resolver.findPackageDir(packageName);
}

/** 探测一个路径是否为普通文件，供脚本入口判断源码候选。 */
export function fileExists(path: string): boolean {
  try {
    return statSync(path).isFile();
  } catch {
    return false;
  }
}
