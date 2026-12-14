// @author kongweiguang

//! 与 Rust 侧一一对应的协议语义规则。正则常量来自生成文件，避免与 schema 漂移。

import {
  APP_ID_PATTERN,
  COMMAND_ID_PATTERN,
  LOCALE_PATTERN,
  MIME_TYPE_PATTERN,
  PLUGIN_ID_PATTERN,
  SHA256_PATTERN,
  UUID_PATTERN,
} from "./generated/types.ts";
import type { Action, CommandId, Permission, PluginId } from "./generated/types.ts";

export type PathKind = "entry" | "icon" | "asset";
export type UrlUse = "context" | "action" | "download" | "catalog-page";
export type ActionScope = "host" | "manifest" | "plugin";

const PLUGIN_ID_RE = new RegExp(PLUGIN_ID_PATTERN, "u");
const COMMAND_ID_RE = new RegExp(COMMAND_ID_PATTERN, "u");
const STORAGE_KEY_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/u;
const NUMBER_RE = /^-?(?:0|[1-9][0-9]{0,17})(?:\.[0-9]{1,18})?(?:[eE][+-]?[0-9]{1,3})?$/u;
const COLOR_RE = /^#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?$/u;
const DATE_TIME_RE = /^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})Z$/u;
const CONTEXT_DATE_RE =
  /^([0-9]{4})-([0-9]{2})-([0-9]{2})(?:T([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.[0-9]{1,9})?Z)?$/u;
const MIME_TYPE_RE = new RegExp(MIME_TYPE_PATTERN, "u");
const LOCALE_RE = new RegExp(LOCALE_PATTERN, "u");
const APP_ID_RE = new RegExp(APP_ID_PATTERN, "u");
const UUID_RE = new RegExp(UUID_PATTERN, "u");
const SHA256_RE = new RegExp(SHA256_PATTERN, "u");
const BASE64_RE = /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/u;

export function formatStableKey(plugin: PluginId, command: CommandId): string {
  return `${plugin}:${command}`;
}

export function parseStableKey(value: string): { pluginId: PluginId; commandId: CommandId } | undefined {
  const index = value.indexOf(":");
  if (index < 0) return undefined;
  const plugin = value.slice(0, index);
  const command = value.slice(index + 1);
  if (!isPluginId(plugin) || !isCommandId(command)) return undefined;
  return { pluginId: plugin, commandId: command };
}

export function isPluginId(value: string): boolean {
  return PLUGIN_ID_RE.test(value);
}

export function isCommandId(value: string): boolean {
  return COMMAND_ID_RE.test(value);
}

export function isAppId(value: string): boolean {
  return APP_ID_RE.test(value);
}

export function isStorageKey(value: string): boolean {
  return STORAGE_KEY_RE.test(value) && !value.includes("..") && !value.endsWith(".");
}

export function isNumberLiteral(value: string): boolean {
  return NUMBER_RE.test(value);
}

export function isColorLiteral(value: string): boolean {
  return COLOR_RE.test(value);
}

export function isMimeType(value: string): boolean {
  return MIME_TYPE_RE.test(value);
}

export function isLocale(value: string): boolean {
  return LOCALE_RE.test(value);
}

export function isUuid(value: string): boolean {
  return UUID_RE.test(value);
}

export function isSha256(value: string): boolean {
  return SHA256_RE.test(value);
}

export function isBase64(value: string): boolean {
  return value.length <= 8_388_608 && BASE64_RE.test(value);
}

export function base64DecodedLength(value: string): number | undefined {
  if (!isBase64(value)) return undefined;
  let padding = 0;
  for (let index = value.length - 1; index >= 0 && value[index] === "="; index -= 1) padding += 1;
  return (value.length / 4) * 3 - padding;
}

/** 宿主侧受信任动作的绝对路径；拒绝 UNC、控制字符与 `.`/`..` 段。 */
export function checkAbsolutePath(value: string): string | undefined {
  if (value.length === 0 || charLength(value) > 4096) return "path length is out of range";
  if (hasControl(value, false)) return "path contains control characters";
  const windowsAbsolute = value.length >= 3 && /[A-Za-z]/u.test(value[0] ?? "") && value[1] === ":" && (value[2] === "\\" || value[2] === "/");
  const posixAbsolute = value.startsWith("/");
  if (!windowsAbsolute && !posixAbsolute) return "path must be absolute";
  if (value.startsWith("//") || value.startsWith("\\\\")) return "UNC paths are not allowed";
  const body = (windowsAbsolute ? value.slice(3) : value.slice(1)).replace(/[/\\]+$/u, "");
  if (body.length === 0) return undefined;
  for (const segment of body.split(/[/\\]/u)) {
    if (segment.length === 0) return "path contains an empty segment";
    if (segment === "." || segment === "..") return "path contains a traversal segment";
  }
  return undefined;
}

export function charLength(value: string): number {
  return [...value].length;
}

export function hasControl(value: string, allowNewlineTab: boolean): boolean {
  for (const character of value) {
    const code = character.codePointAt(0) ?? 0;
    const control = code <= 0x1f || (code >= 0x7f && code <= 0x9f);
    if (control && !(allowNewlineTab && (character === "\n" || character === "\t"))) {
      return true;
    }
  }
  return false;
}

export function isTrimmed(value: string): boolean {
  return value.trim() === value;
}

/** 包内相对路径；与 Rust 侧共享同一组拒绝规则。返回原因字符串或 undefined。 */
export function checkRelativePath(value: string, kind: PathKind): string | undefined {
  if (charLength(value) > 200) return "path is longer than 200 characters";
  if (value.startsWith("/") || value.endsWith("/")) {
    return "path must be relative and must not end with a slash";
  }
  if (value.includes("\\") || value.includes(":")) {
    return "path must use forward slashes and cannot contain a drive or stream";
  }
  if (hasControl(value, false)) return "path contains control characters";
  for (const segment of value.split("/")) {
    if (segment.length === 0) return "path contains an empty segment";
    if (segment === "." || segment === "..") return "path contains a traversal segment";
    if (segment.startsWith(" ") || segment.endsWith(" ")) {
      return "path segment starts or ends with a space";
    }
    if (segment.endsWith(".")) return "path segment ends with a dot";
    if (isWindowsReserved(segment)) return "path uses a reserved Windows device name";
  }
  if (kind === "entry") {
    if (!value.startsWith("dist/")) return "entry must live under dist/";
    if (!value.endsWith(".js")) return "entry must be a JavaScript file";
    if (value.endsWith(".map") || value.endsWith(".nshc")) {
      return "entry cannot be a source map or QuickJS bytecode";
    }
  }
  if (kind === "icon" && !value.endsWith(".png") && !value.endsWith(".webp")) {
    return "icon must be a PNG or WebP image";
  }
  return undefined;
}

function isWindowsReserved(segment: string): boolean {
  const stem = (segment.split(".")[0] ?? "").toUpperCase();
  return (
    stem === "CON" ||
    stem === "PRN" ||
    stem === "AUX" ||
    stem === "NUL" ||
    /^COM[1-9]$/u.test(stem) ||
    /^LPT[1-9]$/u.test(stem)
  );
}

export function permissionParts(value: string): { base: string; argument?: string } {
  const index = value.indexOf(":");
  if (index < 0) return { base: value };
  return { base: value.slice(0, index), argument: value.slice(index + 1) };
}

export function grantAllows(
  grant: string,
  requiredBase: string,
  requiredArgument?: string,
): boolean {
  const { base, argument } = permissionParts(grant);
  if (base !== requiredBase) return false;
  if (requiredArgument === undefined) return argument === undefined;
  if (base === "network") {
    return argument !== undefined && domainMatches(argument, requiredArgument);
  }
  return argument === requiredArgument;
}

export function domainMatches(grant: string, target: string): boolean {
  if (grant.startsWith("*.")) {
    const suffix = grant.slice(2);
    return target.length > suffix.length + 1 && target.endsWith(suffix) &&
      target.charAt(target.length - suffix.length - 1) === ".";
  }
  return grant === target;
}

export function checkNetworkHost(value: string, allowWildcard: boolean): string | undefined {
  if (value.length === 0 || charLength(value) > 253) return "host length is out of range";
  if (value !== value.toLowerCase()) return "host must be lowercase";
  let host = value;
  if (allowWildcard && value.startsWith("*.")) {
    host = value.slice(2);
    if (host.includes("*")) return "wildcard is only allowed as a leading *.";
  } else if (value.includes("*")) {
    return "wildcard is not allowed here";
  }
  if (host.startsWith(".") || host.endsWith(".") || host.includes("..")) {
    return "host has an empty label";
  }
  if (host.includes("/") || host.includes(":") || host.includes("@") || host.includes("?")) {
    return "host must not contain scheme, port, path or credentials";
  }
  const labels = host.split(".");
  if (labels.length < 2) return "host needs at least two labels";
  for (const label of labels) {
    if (label.length === 0 || label.length > 63) return "host label length is out of range";
    const first = label.codePointAt(0) ?? 0;
    const last = label.codePointAt(label.length - 1) ?? 0;
    if (!isAsciiAlphanumeric(first) || !isAsciiAlphanumeric(last)) {
      return "host label must start and end with an ASCII letter or digit";
    }
    for (const character of label) {
      const code = character.codePointAt(0) ?? 0;
      if (!isAsciiAlphanumeric(code) && character !== "-") {
        return "host label contains an invalid character";
      }
    }
  }
  const topLevel = labels[labels.length - 1] ?? "";
  if (topLevel.length < 2 || !/[a-z]/u.test(topLevel)) {
    return "host top-level label must not be numeric";
  }
  if (
    host === "localhost" ||
    host.endsWith(".localhost") ||
    host.endsWith(".local") ||
    host.endsWith(".internal") ||
    host.endsWith(".localdomain") ||
    host.endsWith(".home.arpa")
  ) {
    return "local or private host names are not allowed";
  }
  return undefined;
}

function isAsciiAlphanumeric(code: number): boolean {
  return (code >= 0x30 && code <= 0x39) || (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a);
}

export function checkUrl(value: string, usage: UrlUse): string | undefined {
  const max = usage === "download" ? 2048 : 8192;
  if (charLength(value) > max) return "url is longer than allowed";
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return "url cannot be parsed";
  }
  const scheme = url.protocol.slice(0, -1);
  if (usage === "context") {
    if (scheme !== "http" && scheme !== "https") return "url scheme must be http or https";
  } else if (scheme !== "https") {
    return "url scheme must be https";
  }
  if (url.username.length > 0 || url.password.length > 0) {
    return "url must not embed credentials";
  }
  if (hasExplicitPort(value)) return "url must not use an explicit port";
  if (url.port.length > 0) return "url must not use an explicit port";
  if (url.hostname.length === 0) return "url must have a host";
  if (usage !== "context") {
    const reason = checkNetworkHost(url.hostname, false);
    if (reason) return reason;
  }
  if (usage === "download") {
    if (url.hash.length > 0) return "download url must not use a fragment";
    if (!url.pathname.endsWith(".runba")) return "download url path must end with .runba";
  }
  return undefined;
}

export function urlHost(value: string): string | undefined {
  try {
    return new URL(value).hostname;
  } catch {
    return undefined;
  }
}

/** 浏览器 URL 会把默认端口规范化为空；直接检查 authority 以拒绝所有显式端口。 */
function hasExplicitPort(value: string): boolean {
  const scheme = value.indexOf("://");
  if (scheme < 0) return false;
  const rest = value.slice(scheme + 3);
  const end = rest.search(/[/?#]/u);
  const authority = end < 0 ? rest : rest.slice(0, end);
  if (authority.startsWith("[")) {
    const close = authority.indexOf("]");
    return close >= 0 && authority.slice(close + 1).startsWith(":");
  }
  return authority.includes(":");
}

export function isValidDateTime(value: string): boolean {
  const match = DATE_TIME_RE.exec(value);
  if (!match) return false;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = Number(match[6]);
  return (
    year > 0 &&
    month >= 1 &&
    month <= 12 &&
    day >= 1 &&
    day <= daysInMonth(year, month) &&
    hour < 24 &&
    minute < 60 &&
    second < 60
  );
}

export function isValidContextDate(value: string): boolean {
  const match = CONTEXT_DATE_RE.exec(value);
  if (!match) return false;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  if (year === 0 || month < 1 || month > 12 || day < 1 || day > daysInMonth(year, month)) {
    return false;
  }
  if (match[4] === undefined) return true;
  return Number(match[4]) < 24 && Number(match[5]) < 60 && Number(match[6]) < 60;
}

function daysInMonth(year: number, month: number): number {
  switch (month) {
    case 1:
    case 3:
    case 5:
    case 7:
    case 8:
    case 10:
    case 12:
      return 31;
    case 4:
    case 6:
    case 9:
    case 11:
      return 30;
    case 2:
      return year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0) ? 29 : 28;
    default:
      return 0;
  }
}

export interface Version {
  readonly major: number;
  readonly minor: number;
  readonly patch: number;
  readonly prerelease: readonly (number | string)[];
}

export function parseSemver(value: string): Version | undefined {
  if (value.includes("+")) return undefined;
  const dash = value.indexOf("-");
  const core = dash >= 0 ? value.slice(0, dash) : value;
  const prerelease = dash >= 0 ? value.slice(dash + 1) : undefined;
  const parts = core.split(".");
  if (parts.length !== 3) return undefined;
  const [major, minor, patch] = parts.map(parseNumericIdentifier);
  if (major === undefined || minor === undefined || patch === undefined) return undefined;
  const identifiers: (number | string)[] = [];
  if (prerelease !== undefined) {
    for (const identifier of prerelease.split(".")) {
      if (identifier.length === 0) return undefined;
      if (/^[0-9]+$/u.test(identifier)) {
        const numeric = parseNumericIdentifier(identifier);
        if (numeric === undefined) return undefined;
        identifiers.push(numeric);
      } else {
        if (!/^[0-9A-Za-z-]+$/u.test(identifier)) return undefined;
        identifiers.push(identifier);
      }
    }
  }
  return { major, minor, patch, prerelease: identifiers };
}

function parseNumericIdentifier(value: string | undefined): number | undefined {
  if (value === undefined || !/^[0-9]+$/u.test(value)) return undefined;
  if (value.length > 1 && value.startsWith("0")) return undefined;
  const number = Number(value);
  return Number.isSafeInteger(number) ? number : undefined;
}

export function compareSemver(left: string, right: string): number | undefined {
  const leftVersion = parseSemver(left);
  const rightVersion = parseSemver(right);
  if (!leftVersion || !rightVersion) return undefined;
  return compareVersion(leftVersion, rightVersion);
}

export function compareVersion(left: Version, right: Version): number {
  if (left.major !== right.major) return left.major < right.major ? -1 : 1;
  if (left.minor !== right.minor) return left.minor < right.minor ? -1 : 1;
  if (left.patch !== right.patch) return left.patch < right.patch ? -1 : 1;
  const leftPre = left.prerelease;
  const rightPre = right.prerelease;
  if (leftPre.length === 0 && rightPre.length === 0) return 0;
  if (leftPre.length === 0) return 1;
  if (rightPre.length === 0) return -1;
  const length = Math.min(leftPre.length, rightPre.length);
  for (let index = 0; index < length; index += 1) {
    const leftItem = leftPre[index];
    const rightItem = rightPre[index];
    if (leftItem === undefined || rightItem === undefined) break;
    if (typeof leftItem === "number" && typeof rightItem === "number") {
      if (leftItem !== rightItem) return leftItem < rightItem ? -1 : 1;
    } else if (typeof leftItem === "number") {
      return -1;
    } else if (typeof rightItem === "number") {
      return 1;
    } else if (leftItem !== rightItem) {
      return leftItem < rightItem ? -1 : 1;
    }
  }
  if (leftPre.length === rightPre.length) return 0;
  return leftPre.length < rightPre.length ? -1 : 1;
}

export function isHostCompatible(minHostVersion: string, hostVersion: string): boolean | undefined {
  const ordering = compareSemver(hostVersion, minHostVersion);
  return ordering === undefined ? undefined : ordering >= 0;
}

export function actionKey(action: Action): string {
  switch (action.kind) {
    case "open-url":
      return `open-url:${action.url}`;
    case "copy-text":
      return `copy-text:${action.text}`;
    case "launch-app":
      return `launch-app:${action.appId}:${(action.arguments ?? []).join("\u001f")}`;
    case "reveal-app":
      return `reveal-app:${action.appId}`;
    case "open-path":
      return `open-path:${action.path}`;
    case "reveal-path":
      return `reveal-path:${action.path}`;
    case "invoke-command":
      return `invoke-command:${action.pluginId}:${action.commandId}`;
  }
}

export function actionAllowed(scope: ActionScope, kind: Action["kind"]): boolean {
  if (scope === "host") return true;
  if (scope === "manifest") return kind === "open-url" || kind === "copy-text";
  return kind === "open-url" || kind === "copy-text" || kind === "invoke-command";
}

const DANGEROUS_PERMISSIONS = new Set([
  "shell",
  "exec",
  "spawn",
  "process",
  "native",
  "ffi",
  "admin",
  "root",
  "system",
  "filesystem",
  "registry",
  "powershell",
  "cmd",
  "bash",
  "python",
  "node",
  "eval",
  "os",
  "run",
  "launch",
]);

export function isDangerousPermission(base: string): boolean {
  const first = base.split(".")[0] ?? base;
  return DANGEROUS_PERMISSIONS.has(base) || DANGEROUS_PERMISSIONS.has(first);
}

export function permissionValue(permission: Permission): string {
  return permission;
}
