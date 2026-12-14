// @author kongweiguang

//! 文件、哈希与临时目录工具。所有命令只在项目目录或系统临时目录内写入，
//! 这里集中实现路径边界检查与原子写入，避免各模块各自拼路径时越界。

import { createHash } from "node:crypto";
import {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { CliError } from "./errors.js";

/** 计算字节或 UTF-8 文本的 SHA-256 十六进制摘要，供包与构建产物一致性核对。 */
export function sha256Hex(data: Uint8Array | string): string {
  return createHash("sha256").update(data).digest("hex");
}

/** 把 Windows 路径风格统一为协议使用的正斜杠相对路径，避免 ZIP 与报告分歧。 */
export function toPosixPath(value: string): string {
  return value.split(sep).join("/");
}

/** 读取 UTF-8 文本文件；IO 错误转换为带稳定码的 CLI 错误，不泄漏内部堆栈。 */
export function readText(path: string, code = "io"): string {
  try {
    return readFileSync(path, "utf8");
  } catch (error) {
    throw new CliError(code, `无法读取文件 ${path}：${errorMessage(error)}`);
  }
}

/** 读取二进制文件并保留原始错误原因，供包读取与解析共用。 */
export function readBytes(path: string, code = "io"): Buffer {
  try {
    return readFileSync(path);
  } catch (error) {
    throw new CliError(code, `无法读取文件 ${path}：${errorMessage(error)}`);
  }
}

/** 解析 JSON 文本；缺省错误码按包或项目输入场景区分，方便上层分类。 */
export function parseJsonText(text: string, code = "invalid-json", context = "JSON"): unknown {
  try {
    return JSON.parse(text);
  } catch (error) {
    throw new CliError(code, `${context} 不是合法 JSON：${errorMessage(error)}`);
  }
}

/** 把未知异常转成短文本，供错误信封展示且不假设错误一定来自 Node 标准错误类型。 */
export function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

/** 递归创建目录，已存在且为目录时幂等成功。 */
export function ensureDir(path: string): void {
  mkdirSync(path, { recursive: true });
}

/** 判断路径是否存在，不区分文件或目录；仅用于控制流，安全检查仍使用 lstat。 */
export function pathExists(path: string): boolean {
  return existsSync(path);
}

/** 判断路径是否为普通文件，符号链接按链接本身处理而不静默跟随。 */
export function isRegularFile(path: string): boolean {
  try {
    return lstatSync(path).isFile();
  } catch {
    return false;
  }
}

/** 判断路径是否为目录；不存在或权限错误统一返回 false。 */
export function isDirectory(path: string): boolean {
  try {
    return statSync(path).isDirectory();
  } catch {
    return false;
  }
}

/** 原子写入文件：先在同目录写唯一临时文件再改名，避免中断留下半截产物。 */
export function writeFileAtomic(path: string, data: string | Uint8Array): void {
  ensureDir(dirname(path));
  const temp = `${path}.tmp-${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2, 10)}`;
  writeFileSync(temp, data);
  try {
    renameSync(temp, path);
  } catch (error) {
    // Windows 上目标被占用或已存在时 rename 可能失败；清理临时文件后再报原错误。
    try {
      rmSync(temp, { force: true });
    } catch {
      // 忽略清理失败，保留原始写入错误。
    }
    throw error;
  }
}

/** 约束目标必须位于父目录内，防止配置或包路径逃逸到隔离目录之外。 */
export function assertPathInside(parent: string, target: string, code = "path-invalid"): string {
  const parentResolved = resolve(parent);
  const targetResolved = resolve(target);
  const rel = relative(parentResolved, targetResolved);
  if (rel === "" || rel.startsWith("..") || isAbsolute(rel)) {
    throw new CliError(code, `路径 ${target} 不在允许目录 ${parent} 内`);
  }
  return targetResolved;
}

/** 解析可能尚不存在的路径真实位置：向上找到最近存在祖先再拼接余下片段。 */
export function realpathLoose(path: string): string {
  let current = resolve(path);
  const rest: string[] = [];
  while (!existsSync(current)) {
    const parent = dirname(current);
    if (parent === current) break;
    rest.unshift(current.slice(parent.length).replace(/^[\\/]+/u, ""));
    current = parent;
  }
  let real = current;
  try {
    real = realpathSync.native ? realpathSync.native(current) : realpathSync(current);
  } catch {
    real = current;
  }
  return resolve(real, ...rest);
}

/** 判断目录是否位于系统临时目录内；隔离安装只接受此类路径，杜绝误写正式数据目录。 */
export function isInsideTempRoot(candidate: string): boolean {
  if (!isAbsolute(candidate)) return false;
  const tempReal = realpathLoose(tmpdir());
  const candidateReal = realpathLoose(candidate);
  const rel = relative(tempReal, candidateReal);
  if (rel === "" || rel.startsWith("..") || isAbsolute(rel)) return false;
  // Windows 路径大小写不敏感；用规范化大小写再做一次前缀校验。
  if (process.platform === "win32") {
    const lowerTemp = tempReal.toLowerCase();
    const lowerCandidate = candidateReal.toLowerCase();
    const lowerRel = relative(lowerTemp, lowerCandidate);
    return lowerRel !== "" && !lowerRel.startsWith("..") && !isAbsolute(lowerRel);
  }
  return true;
}

/** 在系统临时目录创建随机工作目录，调用方负责在 finally 中清理。 */
export function createTempDir(prefix: string): string {
  return mkdtempSync(join(tmpdir(), `runba-${prefix}-`));
}

/** 清理插件临时目录；只接受系统临时目录内路径，避免误删项目或正式目录。 */
export function removeTempDir(path: string): void {
  if (!isInsideTempRoot(path)) {
    throw new CliError("path-invalid", `拒绝清理非临时目录：${path}`);
  }
  rmSync(path, { recursive: true, force: true });
}

export interface WalkOptions {
  /** 跳过目录名（相对根路径首段或任意段）集合。 */
  readonly skipDirs?: ReadonlySet<string>;
  /** 跳过文件名或相对路径后缀，用于排除生成的 .runba 与锁文件。 */
  readonly skipFile?: (relativePath: string, name: string) => boolean;
  readonly followSymlinks?: boolean;
}

/** 递归列出目录中的普通文件，按相对路径排序，保证打包和报告顺序确定。 */
export function walkFiles(root: string, options: WalkOptions = {}): string[] {
  const skipDirs = options.skipDirs ?? new Set<string>();
  const result: string[] = [];
  const visit = (dir: string, relDir: string): void => {
    let entries: string[];
    try {
      entries = readdirSync(dir);
    } catch (error) {
      throw new CliError("io", `无法列目录 ${dir}：${errorMessage(error)}`);
    }
    for (const name of entries) {
      const rel = relDir === "" ? name : `${relDir}/${name}`;
      if (skipDirs.has(name)) continue;
      const full = join(dir, name);
      const stat = lstatSync(full);
      if (stat.isSymbolicLink()) {
        if (!options.followSymlinks) continue;
        const targetStat = statSync(full);
        if (targetStat.isDirectory()) {
          visit(full, rel);
        } else if (targetStat.isFile()) {
          result.push(rel);
        }
        continue;
      }
      if (stat.isDirectory()) {
        visit(full, rel);
      } else if (stat.isFile()) {
        if (options.skipFile?.(rel, name)) continue;
        result.push(rel);
      }
    }
  };
  visit(root, "");
  return result.sort();
}

/** 解析项目根目录：支持传入目录、plugin.json 或 .runba 文件所在目录。 */
export function resolveProjectRoot(inputPath: string | undefined): string {
  const raw = inputPath === undefined ? process.cwd() : resolve(inputPath);
  if (!existsSync(raw)) {
    throw new CliError("not-found", `路径不存在：${raw}`);
  }
  const stat = statSync(raw);
  const root = stat.isDirectory() ? raw : dirname(raw);
  return resolve(root);
}
