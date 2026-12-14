// @author kongweiguang

//! 资源句柄与 Base64 工具。协议只暴露受控句柄而不暴露文件路径；
//! 文件读写必须经宿主 files.* 方法与句柄 ID 完成。

import { isUuid } from "./contracts.js";
import type { ResourceHandle, ResourceKind, Uuid } from "./contracts.js";
import { RunbaError } from "./errors.js";

const BASE64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/** 校验句柄基础形状；用于在把句柄送进宿主前拦截明显错误对象。 */
export function assertResourceHandle(value: unknown): ResourceHandle {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new RunbaError("invalid-request", "资源句柄必须是对象");
  }
  const handle = value as Partial<ResourceHandle>;
  if (typeof handle.id !== "string" || !isUuid(handle.id)) {
    throw new RunbaError("invalid-request", "资源句柄 ID 不是合法 UUID");
  }
  if (handle.kind !== "file" && handle.kind !== "image") {
    throw new RunbaError("invalid-request", "资源句柄 kind 必须是 file 或 image");
  }
  return value as ResourceHandle;
}

/** 检查并返回指定种类的资源句柄；种类不符不返回伪造句柄。 */
export function requireResourceKind<K extends ResourceKind>(
  handle: ResourceHandle,
  kind: K,
): ResourceHandle & { kind: K } {
  const checked = assertResourceHandle(handle);
  if (checked.kind !== kind) {
    throw new RunbaError("invalid-context", `需要 ${kind} 资源句柄，实际为 ${checked.kind}`);
  }
  return checked as ResourceHandle & { kind: K };
}

/** 要求文件句柄。 */
export function requireFileHandle(handle: ResourceHandle): ResourceHandle & { kind: "file" } {
  return requireResourceKind(handle, "file");
}

/** 要求图片句柄。 */
export function requireImageHandle(handle: ResourceHandle): ResourceHandle & { kind: "image" } {
  return requireResourceKind(handle, "image");
}

/** 接受句柄或 UUID；供 files/clipboard 便捷方法复用并限制只能传受控 ID。 */
export function resourceId(handleOrId: ResourceHandle | Uuid): Uuid {
  if (typeof handleOrId === "string") {
    if (!isUuid(handleOrId)) {
      throw new RunbaError("invalid-request", "资源句柄 ID 不是合法 UUID");
    }
    return handleOrId;
  }
  return assertResourceHandle(handleOrId).id;
}

/** 纯 JS 的 Base64 编码；不依赖 btoa/Buffer，保证 QuickJS 与 NSH 都能使用。 */
export function bytesToBase64(bytes: Uint8Array): string {
  let output = "";
  for (let index = 0; index < bytes.length; index += 3) {
    const first = bytes[index] ?? 0;
    const second = bytes[index + 1];
    const third = bytes[index + 2];
    output += BASE64_ALPHABET.charAt(first >> 2);
    output += BASE64_ALPHABET.charAt(((first & 0x03) << 4) | ((second ?? 0) >> 4));
    output += second === undefined
      ? "="
      : BASE64_ALPHABET.charAt(((second & 0x0f) << 2) | ((third ?? 0) >> 6));
    output += third === undefined ? "=" : BASE64_ALPHABET.charAt(third & 0x3f);
  }
  return output;
}

/** 查找 Base64 字符值；不合法字符返回 -1，由解码入口统一报 invalid-request。 */
function base64Value(character: string): number {
  const code = character.charCodeAt(0);
  if (code >= 65 && code <= 90) return code - 65;
  if (code >= 97 && code <= 122) return code - 97 + 26;
  if (code >= 48 && code <= 57) return code - 48 + 52;
  if (character === "+") return 62;
  if (character === "/") return 63;
  return -1;
}

/** 严格标准 Base64 解码；拒绝非法长度/字符，避免把坏数据写入文件句柄。 */
export function base64ToBytes(base64: string): Uint8Array {
  if (typeof base64 !== "string") {
    throw new RunbaError("invalid-request", "Base64 参数必须是字符串");
  }
  if (base64.length === 0) return new Uint8Array(0);
  if (base64.length % 4 !== 0) {
    throw new RunbaError("invalid-request", "Base64 长度不是 4 的倍数");
  }
  let padding = 0;
  if (base64.endsWith("==")) padding = 2;
  else if (base64.endsWith("=")) padding = 1;
  const outputLength = (base64.length / 4) * 3 - padding;
  const output = new Uint8Array(outputLength);
  let outIndex = 0;
  for (let index = 0; index < base64.length; index += 4) {
    const c0 = base64.charAt(index);
    const c1 = base64.charAt(index + 1);
    const c2 = base64.charAt(index + 2);
    const c3 = base64.charAt(index + 3);
    const isLast = index + 4 === base64.length;
    const v0 = base64Value(c0);
    const v1 = base64Value(c1);
    const v2 = c2 === "=" ? 0 : base64Value(c2);
    const v3 = c3 === "=" ? 0 : base64Value(c3);
    const paddingValid = !isLast
      ? c2 !== "=" && c3 !== "="
      : c2 === "="
        ? c3 === "="
        : true;
    if (v0 < 0 || v1 < 0 || v2 < 0 || v3 < 0 || !paddingValid) {
      throw new RunbaError("invalid-request", "Base64 文本包含非法字符或填充");
    }
    const triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
    if (outIndex < outputLength) output[outIndex++] = (triple >> 16) & 0xff;
    if (outIndex < outputLength) output[outIndex++] = (triple >> 8) & 0xff;
    if (outIndex < outputLength) output[outIndex++] = triple & 0xff;
  }
  return output;
}
