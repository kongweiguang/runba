// @author kongweiguang

//! 测试专用最小 ESM→单文件 IIFE 打包器：读取真实编译产物 dist/*.js，
//! 按依赖图转成 CommonJS 包装并拼成 QuickJS 可加载脚本。仅用于验证真实
//! 编译产物和生成无害测试夹具，不参与 SDK 运行时，也不引入第三方 bundler。

import { readFileSync } from "node:fs";
import { posix } from "node:path";
import { join } from "node:path";
import { packageRoot, loadTypeScript } from "./env.mjs";

/** 读取包内编译产物；打包测试只消费 dist，保证验证的是真实发布文件。 */
function readDist(relativePath) {
  return readFileSync(join(packageRoot, "dist", relativePath), "utf8");
}

/** 把单个 ESM 模块转成 CommonJS，保留原模块语义并避免依赖 Node 全局。 */
function toCommonJs(ts, source, fileName) {
  const result = ts.transpileModule(source, {
    fileName,
    compilerOptions: {
      allowJs: true,
      esModuleInterop: true,
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2020,
      sourceMap: false,
      declaration: false,
      isolatedModules: true,
      verbatimModuleSyntax: false,
    },
  });
  return result.outputText;
}

/** 解析 CommonJS require 的本地/包说明符，收集从入口可达的模块。 */
function buildModules(ts, entrySource, virtualId = "__entry__.js") {
  const modules = new Map();
  const deps = new Map();

  const resolveDistSpec = (fromId, spec) => {
    if (spec === "@runba/sdk") return "index.js";
    if (spec === "nsh") {
      throw new Error(`script 产物图中出现禁止的 nsh 依赖（来自 ${fromId}）`);
    }
    if (!spec.startsWith(".")) {
      throw new Error(`测试 bundle 遇到未知外部模块 ${spec}（来自 ${fromId}）`);
    }
    const target = posix.normalize(posix.join(posix.dirname(fromId), spec));
    if (target === "nsh.js") {
      throw new Error(`script 产物图禁止加载 nsh.js（来自 ${fromId}）`);
    }
    return target;
  };

  const visit = (id, source, isVirtual = false) => {
    if (modules.has(id)) return;
    const cjs = toCommonJs(ts, source, isVirtual ? "entry.ts" : id);
    modules.set(id, cjs);
    const depMap = {};
    const requirePattern = /require\((["'])([^"']+)\1\)/g;
    let match = requirePattern.exec(cjs);
    while (match !== null) {
      const spec = match[2];
      if (spec === undefined || spec.startsWith("node:")) {
        throw new Error(`编译产物包含 Node 内建依赖：${spec}（来自 ${id}）`);
      }
      const resolved = resolveDistSpec(id, spec);
      depMap[spec] = resolved;
      if (!isVirtual) {
        visit(resolved, readDist(resolved));
      }
      match = requirePattern.exec(cjs);
    }
    deps.set(id, depMap);
  };

  visit(virtualId, entrySource, true);
  // 虚拟入口的 @runba/sdk 依赖需要在 visit 内递归加载；此处补齐。
  for (const [spec, target] of Object.entries(deps.get(virtualId) ?? {})) {
    if (spec === "@runba/sdk") {
      visit(target, readDist(target));
    }
  }
  return { modules, deps };
}

/**
 * 编译插件 TS 源码并打成单个 IIFE 全局脚本：脚本只暴露自身通过 defineCommand
 * 写入的 globalThis.runbaMain，不依赖 Node/DOM/模块加载器。
 */
export function bundlePluginForQuickJs(entrySource) {
  const ts = loadTypeScript();
  const { modules, deps } = buildModules(ts, entrySource);
  const moduleList = Array.from(modules.keys());
  const lines = [];
  lines.push("(function () {");
  lines.push('"use strict";');
  lines.push("var __defs = Object.create(null);");
  lines.push("var __deps = Object.create(null);");
  lines.push("var __cache = Object.create(null);");
  for (const id of moduleList) {
    const body = modules.get(id);
    const depMap = deps.get(id) ?? {};
    lines.push(`__deps[${JSON.stringify(id)}] = ${JSON.stringify(depMap)};`);
    lines.push(`__defs[${JSON.stringify(id)}] = function (module, exports, require) {`);
    lines.push(body);
    lines.push("};");
  }
  lines.push("function __load(id) {");
  lines.push("  if (__cache[id]) return __cache[id].exports;");
  lines.push("  var module = { exports: {} };");
  lines.push("  __cache[id] = module;");
  lines.push("  var deps = __deps[id];");
  lines.push("  var localRequire = function (spec) {");
  lines.push("    var target = deps[spec];");
  lines.push("    if (!target) throw new Error('module not found: ' + spec);");
  lines.push("    return __load(target);");
  lines.push("  };");
  lines.push("  __defs[id](module, module.exports, localRequire);");
  lines.push("  return module.exports;");
  lines.push("}");
  lines.push("__load(\"__entry__.js\");");
  lines.push("})();");
  const source = lines.join("\n");
  // 额外自检：脚本图里不能携带 nsh 引用或 Node 内建 require。
  if (/require\((["'])nsh\1\)/.test(source)) {
    throw new Error("生成的 QuickJS 测试脚本包含 nsh 引用");
  }
  return { source, modules: moduleList };
}
