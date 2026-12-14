// @author kongweiguang

//! 宿主桥与类型化 HostClient：脚本入口只调用 globalThis.runbaHost.call，
//! NSH 入口在 nsh.ts 中构造独立 bridge；本模块不导入 nsh，保持 script 根入口纯净。

import {
  hostMethodPolicy,
  isUuid,
} from "./contracts.js";
import type {
  CommandId,
  Context,
  Event,
  HostMethod,
  Locale,
  PluginId,
  Request,
  Uuid,
} from "./contracts.js";
import {
  RunbaError,
  RunbaHostError,
  isErrorCode,
  isRunbaError,
} from "./errors.js";
import type { CancellationToken } from "./cancellation.js";
import type { LifecycleController } from "./lifecycle.js";
import { hostFromHttpsUrl } from "./permissions.js";
import type { PermissionGate } from "./permissions.js";
import { bytesToBase64, base64ToBytes, requireImageHandle, resourceId } from "./resources.js";
import { CLIPBOARD_HISTORY_OPS } from "./host-types.js";
import type {
  ClipboardHistoryOp,
  ClipboardHistoryRequest,
  ClipboardWriteOptions,
  DialogConfirmInput,
  FilesPickOptions,
  FilesReadBytesOptions,
  FilesReadBytesResult,
  FilesReadTextOptions,
  FilesSaveOptions,
  FilesWriteOptions,
  HostApi,
  HostCallOptions,
  HostMethodCallParameters,
  HostMethodResult,
  LoggerLevel,
  NetworkFetchOptions,
  NotificationShowInput,
  ResourceInput,
  StorageListOptions,
} from "./host-types.js";
import { cloneJson, deepFreeze, isRecord } from "./utils.js";

const MAX_SAFE_GENERATION = 9007199254740991;
const MAX_CLIPBOARD_HISTORY_PAYLOAD_CHARS = 65_536;
const MAX_PNG_BASE64_CHARS = 8 * 1024 * 1024;
const MAX_PNG_BYTES = 6 * 1024 * 1024;
const MAX_PNG_SIDE = 8_192;
const MAX_PNG_PIXELS = 16_000_000;
const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/** 校验 app.openUrl 的 HTTPS 地址基本形状；完整 host/端口规则仍由宿主播次核验，
 * 这里只提前拦截非字符串、空白/控制字符、非 HTTPS、凭据与显式端口。 */
function normalizeOpenUrl(url: string): string {
  if (typeof url !== "string" || url.length === 0 || url.length > 8192) {
    throw new RunbaError("invalid-request", "打开链接需要 1–8192 字符的 HTTPS 地址");
  }
  for (let index = 0; index < url.length; index += 1) {
    const code = url.charCodeAt(index);
    if (code <= 0x20 || code === 0x7f) {
      throw new RunbaError("invalid-request", "打开链接地址不能包含空白或控制字符");
    }
  }
  if (!/^https:\/\//iu.test(url) || hostFromHttpsUrl(url) === undefined) {
    throw new RunbaError("invalid-request", "打开链接只允许无凭据、无显式端口的 HTTPS 地址");
  }
  return url;
}

/** 校验 clipboard.writePng 的 Base64/体积/PNG 签名与 IHDR 尺寸；宿主还会做完整
 * 块结构、CRC 与尺寸复核，此处只拦截明显坏数据并保持与宿主上限一致。 */
function normalizePngBase64(base64: string): string {
  if (typeof base64 !== "string" || base64.length === 0) {
    throw new RunbaError("invalid-request", "PNG Base64 必须是非空字符串");
  }
  if (base64.length > MAX_PNG_BASE64_CHARS) {
    throw new RunbaError("resource-limit", "PNG Base64 超过 v1 上限");
  }
  const bytes = base64ToBytes(base64);
  if (bytes.length > MAX_PNG_BYTES) {
    throw new RunbaError("resource-limit", "PNG 超过 6 MiB 体积上限");
  }
  if (bytes.length < 33) {
    throw new RunbaError("invalid-request", "PNG 数据过短或损坏");
  }
  for (let index = 0; index < PNG_SIGNATURE.length; index += 1) {
    if (bytes[index] !== PNG_SIGNATURE[index]) {
      throw new RunbaError("invalid-request", "数据不是合法 PNG");
    }
  }
  if (
    bytes[8] !== 0 ||
    bytes[9] !== 0 ||
    bytes[10] !== 0 ||
    bytes[11] !== 13 ||
    bytes[12] !== 0x49 ||
    bytes[13] !== 0x48 ||
    bytes[14] !== 0x44 ||
    bytes[15] !== 0x52
  ) {
    throw new RunbaError("invalid-request", "PNG 首块必须是合法 IHDR");
  }
  const width =
    (((bytes[16] ?? 0) << 24) |
      ((bytes[17] ?? 0) << 16) |
      ((bytes[18] ?? 0) << 8) |
      (bytes[19] ?? 0)) >>>
    0;
  const height =
    (((bytes[20] ?? 0) << 24) |
      ((bytes[21] ?? 0) << 16) |
      ((bytes[22] ?? 0) << 8) |
      (bytes[23] ?? 0)) >>>
    0;
  if (width <= 0 || height <= 0) {
    throw new RunbaError("invalid-request", "PNG 宽高必须大于 0");
  }
  if (width > MAX_PNG_SIDE || height > MAX_PNG_SIDE || width * height > MAX_PNG_PIXELS) {
    throw new RunbaError("resource-limit", "PNG 尺寸或像素数量超过上限");
  }
  return base64;
}

/** 按 Unicode 字符计数，与 Rust 契约的 chars().count() 上限保持同口径。 */
function clipboardHistoryCharCount(value: string): number {
  let count = 0;
  for (const _character of value) count += 1;
  return count;
}

/** 序列化并校验剪贴板历史请求；坏 op/非对象负载或超长 JSON 在本地拒绝，
 * 避免把无效参数送到宿主或把剪贴板正文带入错误消息。 */
function serializeClipboardHistoryRequest(request: ClipboardHistoryRequest): {
  op: ClipboardHistoryOp;
  payload: string;
} {
  if (!isRecord(request)) {
    throw new RunbaError("invalid-request", "剪贴板历史请求必须是对象");
  }
  const op = request.op;
  if (typeof op !== "string" || !(CLIPBOARD_HISTORY_OPS as readonly string[]).includes(op)) {
    throw new RunbaError("invalid-request", "未知的剪贴板历史操作");
  }
  const payloadValue = request.payload === undefined ? {} : request.payload;
  if (!isRecord(payloadValue)) {
    throw new RunbaError("invalid-request", "剪贴板历史 payload 必须是对象");
  }
  let payload: string;
  try {
    payload = JSON.stringify(payloadValue);
  } catch {
    throw new RunbaError("invalid-request", "剪贴板历史 payload 无法序列化");
  }
  if (typeof payload !== "string" || payload === "undefined") {
    throw new RunbaError("invalid-request", "剪贴板历史 payload 必须是 JSON 对象");
  }
  if (clipboardHistoryCharCount(payload) > MAX_CLIPBOARD_HISTORY_PAYLOAD_CHARS) {
    throw new RunbaError("invalid-request", "剪贴板历史 payload 超过 65536 字符上限");
  }
  return { op: op as ClipboardHistoryOp, payload };
}

/** 解析宿主回执中的有界 JSON 字符串；结果必须是对象，失败按协议错误上报。 */
function parseClipboardHistoryResult<T>(encoded: unknown): T {
  if (typeof encoded !== "string") {
    throw new RunbaHostError("internal", "剪贴板历史回执缺少 JSON 字符串", {
      method: "clipboard.history",
    });
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(encoded) as unknown;
  } catch {
    throw new RunbaHostError("internal", "剪贴板历史回执不是合法 JSON", {
      method: "clipboard.history",
    });
  }
  if (!isRecord(parsed)) {
    throw new RunbaHostError("internal", "剪贴板历史回执必须是 JSON 对象", {
      method: "clipboard.history",
    });
  }
  return parsed as T;
}

/** 冻结的请求关联快照；NSH 与 script 都用它构造宿主调用，禁止回写实例代次。 */
export interface RequestBinding {
  readonly requestId: Uuid;
  readonly instanceId: Uuid;
  readonly generation: number;
  readonly pluginId?: PluginId;
  readonly commandId?: CommandId;
  readonly locale?: Locale;
  readonly timeoutMs?: number;
  readonly context?: Context;
}

/** 桥接层只负责传输与回执；权限、生命周期、取消和错误归一在 HostClient 完成。 */
export interface HostBridge {
  readonly kind: "script" | "nsh" | "custom";
  readonly request?: RequestBinding;
  call(
    method: HostMethod,
    args: Record<string, unknown>,
    options: HostCallOptions | undefined,
  ): Promise<Record<string, unknown>>;
  subscribe?(listener: (event: Event) => void): () => void;
}

interface ScriptHostGlobal {
  call(method: string, args?: Record<string, unknown>): Promise<unknown>;
}

interface ScriptGlobals {
  runbaHost?: ScriptHostGlobal;
  runbaMain?: unknown;
}

/** 访问运行时的标准 globalThis，不声明 DOM/Node 类型。 */
export function runtimeGlobals(): ScriptGlobals {
  return globalThis as unknown as ScriptGlobals;
}

/** script 环境是否已注入 P12 的 runbaHost.call。 */
export function hasScriptHost(): boolean {
  const host = runtimeGlobals().runbaHost;
  return host !== undefined && typeof host.call === "function";
}

/** 把 v1 Request 复制为冻结关联；校验字段防止篡改请求/实例代次进入 SDK。 */
export function createRequestBinding(request: Request): RequestBinding {
  if (!isRecord(request)) {
    throw new RunbaError("invalid-request", "命令请求必须是对象");
  }
  const copy = cloneJson(request);
  if (typeof copy.requestId !== "string" || !isUuid(copy.requestId)) {
    throw new RunbaError("invalid-request", "请求 requestId 不是合法小写 UUID");
  }
  if (typeof copy.instanceId !== "string" || !isUuid(copy.instanceId)) {
    throw new RunbaError("invalid-request", "请求 instanceId 不是合法小写 UUID");
  }
  if (
    typeof copy.generation !== "number" ||
    !Number.isInteger(copy.generation) ||
    copy.generation < 1 ||
    copy.generation > MAX_SAFE_GENERATION
  ) {
    throw new RunbaError("invalid-request", "请求 generation 超出安全整数范围");
  }
  if (!isRecord(copy.context) || typeof copy.context.kind !== "string") {
    throw new RunbaError("invalid-request", "请求缺少合法 context");
  }
  if (typeof copy.pluginId !== "string" || typeof copy.commandId !== "string") {
    throw new RunbaError("invalid-request", "请求缺少 pluginId 或 commandId");
  }
  const binding: RequestBinding = {
    requestId: copy.requestId,
    instanceId: copy.instanceId,
    generation: copy.generation,
    pluginId: copy.pluginId,
    commandId: copy.commandId,
    context: copy.context,
    ...(copy.locale !== undefined ? { locale: copy.locale } : {}),
    ...(copy.timeoutMs !== undefined ? { timeoutMs: copy.timeoutMs } : {}),
  };
  return deepFreeze(binding);
}

/** 将脚本/NSH 宿主拒绝归一为 RunbaHostError；未知码落到 unavailable 并保留可重试语义。 */
export function mapHostRejection(error: unknown, method?: HostMethod | string): RunbaHostError {
  if (error instanceof RunbaHostError) {
    return error;
  }
  if (isRunbaError(error)) {
    return new RunbaHostError(error.code, error.message, {
      ...(method !== undefined ? { method } : {}),
      cause: error,
      ...(error.retryable !== undefined ? { retryable: error.retryable } : {}),
    });
  }
  if (isRecord(error)) {
    const rawCode = error["code"];
    const rawMessage = error["message"];
    const rawName = error["name"];
    let code = isErrorCode(rawCode) ? rawCode : undefined;
    if (code === undefined) {
      if (rawCode === "ETIMEDOUT" || rawName === "ETIMEDOUT") {
        code = "timeout";
      } else if (rawCode === "ERR_ACCESS_DENIED") {
        code = "permission-denied";
      } else {
        code = "unavailable";
      }
    }
    const retryable =
      typeof error["retryable"] === "boolean"
        ? error["retryable"]
        : code === "timeout" || code === "unavailable"
          ? true
          : undefined;
    const message =
      typeof rawMessage === "string"
        ? rawMessage
        : method !== undefined
          ? `宿主调用 ${method} 失败`
          : "宿主调用失败";
    return new RunbaHostError(code, message, {
      ...(method !== undefined ? { method } : {}),
      ...(retryable !== undefined ? { retryable } : {}),
      cause: error,
    });
  }
  const code = typeof error === "string" && error.includes("ETIMEDOUT") ? "timeout" : "unavailable";
  return new RunbaHostError(code, typeof error === "string" ? error : "宿主调用失败", {
    ...(method !== undefined ? { method } : {}),
    retryable: true,
    cause: error,
  });
}

/** 脚本桥：读取冻结/注入的 globalThis.runbaHost；缺少桥时返回 unavailable。 */
export function createScriptBridge(request?: RequestBinding): HostBridge {
  const bridge: HostBridge = {
    kind: "script",
    async call(method, args) {
      const host = runtimeGlobals().runbaHost;
      if (host === undefined || typeof host.call !== "function") {
        throw new RunbaHostError("unavailable", "当前脚本环境没有可用的 runbaHost.call", {
          method,
        });
      }
      let raw: unknown;
      try {
        raw = await host.call(method, args);
      } catch (error) {
        throw mapHostRejection(error, method);
      }
      if (!isRecord(raw)) {
        throw new RunbaHostError("internal", "宿主返回值必须是对象", { method });
      }
      return raw;
    },
  };
  if (request !== undefined) {
    return { ...bridge, request };
  }
  return bridge;
}

/** 解析可选调用选项：只保留合法 timeoutMs，避免把无用字段带进 NSH。 */
function normalizeCallOptions(options: HostCallOptions | undefined): HostCallOptions | undefined {
  if (options === undefined) return undefined;
  if (!isRecord(options)) {
    throw new RunbaError("invalid-request", "宿主调用选项必须是对象");
  }
  const value = options.timeoutMs;
  if (value === undefined) return undefined;
  if (typeof value !== "number" || !Number.isInteger(value) || value < 0) {
    throw new RunbaError("invalid-request", "timeoutMs 必须是非负整数");
  }
  return { timeoutMs: value };
}

/** 解析 call(method, args?, options?) 的两种省略写法，兼容无参方法直接传选项。 */
function resolveCallArguments(
  method: string,
  params: readonly unknown[],
): { args: Record<string, unknown>; options: HostCallOptions | undefined } {
  const first = params[0];
  const second = params[1];
  let argsRaw: unknown;
  let optionsRaw: unknown;
  if (second !== undefined) {
    argsRaw = first;
    optionsRaw = second;
  } else if (first !== undefined) {
    if (!isRecord(first)) {
      throw new RunbaError("invalid-request", "宿主方法参数必须是对象");
    }
    const policy = hostMethodPolicy(method as HostMethod);
    const keys = Object.keys(first);
    const knownArgs = policy === undefined ? [] : Object.keys(policy.args);
    const optionsOnly =
      keys.length > 0 &&
      keys.every((key) => key === "timeoutMs") &&
      !knownArgs.includes("timeoutMs");
    if (optionsOnly) {
      optionsRaw = first;
    } else {
      argsRaw = first;
    }
  }
  if (argsRaw === undefined) {
    argsRaw = {};
  }
  if (!isRecord(argsRaw)) {
    throw new RunbaError("invalid-request", "宿主方法参数必须是对象");
  }
  const options =
    optionsRaw === undefined
      ? undefined
      : normalizeCallOptions(optionsRaw as HostCallOptions);
  return { args: argsRaw, options };
}

export interface HostClientOptions {
  readonly bridge: HostBridge;
  readonly permissionGate: PermissionGate;
  readonly lifecycle: LifecycleController;
  readonly signal: CancellationToken;
}

/** 类型化宿主客户端：统一检查生命周期/权限/取消，再调用桥并核对迟到结果。 */
export class HostClient implements HostApi {
  private readonly bridge: HostBridge;
  private readonly permissionGate: PermissionGate;
  private readonly lifecycle: LifecycleController;
  private readonly signal: CancellationToken;
  readonly call: HostApi["call"];
  readonly app: HostApi["app"];
  readonly platform: HostApi["platform"];
  readonly context: HostApi["context"];
  readonly command: HostApi["command"];
  readonly clipboard: HostApi["clipboard"];
  readonly storage: HostApi["storage"];
  readonly files: HostApi["files"];
  readonly network: HostApi["network"];
  readonly random: HostApi["random"];
  readonly settings: HostApi["settings"];
  readonly window: HostApi["window"];
  readonly theme: HostApi["theme"];
  readonly dialog: HostApi["dialog"];
  readonly notification: HostApi["notification"];
  readonly logger: HostApi["logger"];

  /** 装配宿主命名空间；所有便捷方法统一经 call 做权限、取消与生命周期检查。 */
  constructor(options: HostClientOptions) {
    this.bridge = options.bridge;
    this.permissionGate = options.permissionGate;
    this.lifecycle = options.lifecycle;
    this.signal = options.signal;
    this.call = async <M extends HostMethod>(
      method: M,
      ...params: HostMethodCallParameters<M>
    ): Promise<HostMethodResult<M>> => {
      const { args, options: callOptions } = resolveCallArguments(method, params as readonly unknown[]);
      this.lifecycle.assertLive("宿主调用");
      const policy = hostMethodPolicy(method);
      if (policy === undefined) {
        throw new RunbaError("unsupported", "未知宿主方法");
      }
      this.permissionGate.assertMethod(method, args);
      this.signal.throwIfCancelled();
      let result: Record<string, unknown>;
      try {
        result = await this.bridge.call(method, args, callOptions);
      } catch (error) {
        if (isRunbaError(error)) throw error;
        throw mapHostRejection(error, method);
      }
      if (this.lifecycle.disposed) {
        throw new RunbaError("unavailable", "SDK 已停止，丢弃迟到宿主结果");
      }
      this.signal.throwIfCancelled();
      return result as HostMethodResult<M>;
    };
    this.app = Object.freeze({
      info: () => this.call("app.info"),
      openUrl: async (url: string, callOptions?: HostCallOptions) => {
        const normalized = normalizeOpenUrl(url);
        return (
          await this.call("app.openUrl", { url: normalized }, normalizeCallOptions(callOptions))
        ).opened;
      },
    });
    this.platform = Object.freeze({
      info: () => this.call("platform.info"),
    });
    this.context = Object.freeze({
      current: async () => (await this.call("context.current")).context,
    });
    this.command = Object.freeze({
      invoke: async (pluginId: PluginId, commandId: CommandId, callOptions?: HostCallOptions) => {
        await this.call("command.invoke", { pluginId, commandId }, normalizeCallOptions(callOptions));
      },
    });
    this.clipboard = Object.freeze({
      readText: async (callOptions?: HostCallOptions) =>
        (await this.call("clipboard.readText", normalizeCallOptions(callOptions))).text,
      writeText: async (text: string, writeOptions?: ClipboardWriteOptions) => {
        const args: { text: string; sensitive?: boolean } = { text };
        if (writeOptions?.sensitive !== undefined) args.sensitive = writeOptions.sensitive;
        await this.call("clipboard.writeText", args, normalizeCallOptions(writeOptions));
      },
      writeImage: async (handle: ResourceInput, writeOptions?: ClipboardWriteOptions) => {
        const handleId = typeof handle === "string" ? resourceId(handle) : requireImageHandle(handle).id;
        const args: { handleId: Uuid; sensitive?: boolean } = { handleId };
        if (writeOptions?.sensitive !== undefined) args.sensitive = writeOptions.sensitive;
        await this.call("clipboard.writeImage", args, normalizeCallOptions(writeOptions));
      },
      writePng: async (base64: string, writeOptions?: ClipboardWriteOptions) => {
        const validated = normalizePngBase64(base64);
        const args: { base64: string; sensitive?: boolean } = { base64: validated };
        if (writeOptions?.sensitive !== undefined) args.sensitive = writeOptions.sensitive;
        await this.call("clipboard.writePng", args, normalizeCallOptions(writeOptions));
      },
      subscribe: async (callOptions?: HostCallOptions) =>
        (await this.call("clipboard.subscribe", normalizeCallOptions(callOptions))).subscriptionId,
      unsubscribe: async (subscriptionId: Uuid, callOptions?: HostCallOptions) => {
        await this.call("clipboard.unsubscribe", { subscriptionId }, normalizeCallOptions(callOptions));
      },
      history: async <T = Record<string, unknown>>(
        request: ClipboardHistoryRequest,
        callOptions?: HostCallOptions,
      ): Promise<T> => {
        const { op, payload } = serializeClipboardHistoryRequest(request);
        const result = await this.call(
          "clipboard.history",
          { op, payload },
          normalizeCallOptions(callOptions),
        );
        return parseClipboardHistoryResult<T>(result.result);
      },
    });
    this.storage = Object.freeze({
      get: async (key: string, callOptions?: HostCallOptions) =>
        (await this.call("storage.get", { key }, normalizeCallOptions(callOptions))).value,
      set: async (key: string, value: string, callOptions?: HostCallOptions) => {
        await this.call("storage.set", { key, value }, normalizeCallOptions(callOptions));
      },
      delete: async (key: string, callOptions?: HostCallOptions) => {
        await this.call("storage.delete", { key }, normalizeCallOptions(callOptions));
      },
      list: async (prefixOrOptions?: string | StorageListOptions) => {
        let prefix: string | undefined;
        let callOptions: HostCallOptions | undefined;
        if (typeof prefixOrOptions === "string") {
          prefix = prefixOrOptions;
        } else if (prefixOrOptions !== undefined) {
          prefix = prefixOrOptions.prefix;
          callOptions = prefixOrOptions;
        }
        const args: { prefix?: string } = {};
        if (prefix !== undefined) args.prefix = prefix;
        return (await this.call("storage.list", args, normalizeCallOptions(callOptions))).keys;
      },
    });
    this.files = Object.freeze({
      pick: async (pickOptions?: FilesPickOptions) => {
        const args: { extensions?: string[] } = {};
        if (pickOptions?.extensions !== undefined) args.extensions = pickOptions.extensions;
        return (await this.call("files.pick", args, normalizeCallOptions(pickOptions))).handles;
      },
      save: async (suggestedName: string, saveOptions?: FilesSaveOptions) => {
        const args: { suggestedName: string; mime?: string } = { suggestedName };
        if (saveOptions?.mime !== undefined) args.mime = saveOptions.mime;
        return (await this.call("files.save", args, normalizeCallOptions(saveOptions))).handle;
      },
      readText: async (handle: ResourceInput, readOptions?: FilesReadTextOptions) => {
        const handleId = resourceId(handle);
        const args: { handleId: Uuid; maxBytes?: number } = { handleId };
        if (readOptions?.maxBytes !== undefined) args.maxBytes = readOptions.maxBytes;
        return await this.call("files.readText", args, normalizeCallOptions(readOptions));
      },
      readBytes: async (
        handle: ResourceInput,
        readOptions?: FilesReadBytesOptions,
      ): Promise<FilesReadBytesResult> => {
        const handleId = resourceId(handle);
        const args: { handleId: Uuid; offset?: number; maxBytes?: number } = { handleId };
        if (readOptions?.offset !== undefined) args.offset = readOptions.offset;
        if (readOptions?.maxBytes !== undefined) args.maxBytes = readOptions.maxBytes;
        const result = await this.call("files.readBytes", args, normalizeCallOptions(readOptions));
        return {
          bytes: base64ToBytes(result.base64),
          base64: result.base64,
          truncated: result.truncated,
          size: result.size,
        };
      },
      writeText: async (
        handle: ResourceInput,
        text: string,
        writeOptions?: FilesWriteOptions,
      ) => {
        const handleId = resourceId(handle);
        const args: { handleId: Uuid; text: string; append?: boolean } = { handleId, text };
        if (writeOptions?.append !== undefined) args.append = writeOptions.append;
        return await this.call("files.writeText", args, normalizeCallOptions(writeOptions));
      },
      writeBytes: async (
        handle: ResourceInput,
        data: string | Uint8Array,
        writeOptions?: FilesWriteOptions,
      ) => {
        const handleId = resourceId(handle);
        const base64 = typeof data === "string" ? data : bytesToBase64(data);
        const args: { handleId: Uuid; base64: string; append?: boolean } = { handleId, base64 };
        if (writeOptions?.append !== undefined) args.append = writeOptions.append;
        return await this.call("files.writeBytes", args, normalizeCallOptions(writeOptions));
      },
    });
    this.network = Object.freeze({
      fetch: async (url: string, fetchOptions?: NetworkFetchOptions) => {
        const args: { url: string; method?: "GET" | "HEAD" } = { url };
        if (fetchOptions?.method !== undefined) args.method = fetchOptions.method;
        return await this.call("network.fetch", args, normalizeCallOptions(fetchOptions));
      },
    });
    this.random = Object.freeze({
      bytesBase64: async (length: number, callOptions?: HostCallOptions) =>
        (await this.call("random.bytes", { length }, normalizeCallOptions(callOptions))).base64,
      bytes: async (length: number, callOptions?: HostCallOptions) => {
        const base64 = (await this.call("random.bytes", { length }, normalizeCallOptions(callOptions))).base64;
        return base64ToBytes(base64);
      },
    });
    this.settings = Object.freeze({
      get: async (key: string, callOptions?: HostCallOptions) =>
        (await this.call("settings.get", { key }, normalizeCallOptions(callOptions))).value,
      set: async (key: string, value: string, callOptions?: HostCallOptions) => {
        await this.call("settings.set", { key, value }, normalizeCallOptions(callOptions));
      },
    });
    this.window = Object.freeze({
      hide: async (callOptions?: HostCallOptions) => {
        await this.call("window.hide", normalizeCallOptions(callOptions));
      },
      detach: async (callOptions?: HostCallOptions) => {
        await this.call("window.detach", normalizeCallOptions(callOptions));
      },
    });
    this.theme = Object.freeze({
      current: async (callOptions?: HostCallOptions) =>
        (await this.call("theme.current", normalizeCallOptions(callOptions))).dark,
      subscribe: async (callOptions?: HostCallOptions) =>
        (await this.call("theme.subscribe", normalizeCallOptions(callOptions))).subscriptionId,
      unsubscribe: async (subscriptionId: Uuid, callOptions?: HostCallOptions) => {
        await this.call("theme.unsubscribe", { subscriptionId }, normalizeCallOptions(callOptions));
      },
    });
    this.dialog = Object.freeze({
      confirm: async (input: DialogConfirmInput, callOptions?: HostCallOptions) => {
        const args: {
          title: string;
          message: string;
          confirmLabel?: string;
          cancelLabel?: string;
        } = { title: input.title, message: input.message };
        if (input.confirmLabel !== undefined) args.confirmLabel = input.confirmLabel;
        if (input.cancelLabel !== undefined) args.cancelLabel = input.cancelLabel;
        return (await this.call("dialog.confirm", args, normalizeCallOptions(callOptions))).confirmed;
      },
    });
    this.notification = Object.freeze({
      show: async (input: NotificationShowInput, callOptions?: HostCallOptions) => {
        await this.call(
          "notification.show",
          { title: input.title, body: input.body },
          normalizeCallOptions(callOptions),
        );
      },
    });
    const log = async (level: LoggerLevel, message: string, callOptions?: HostCallOptions) => {
      await this.call("logger.log", { level, message }, normalizeCallOptions(callOptions));
    };
    this.logger = Object.freeze({
      log,
      debug: (message: string, callOptions?: HostCallOptions) => log("debug", message, callOptions),
      info: (message: string, callOptions?: HostCallOptions) => log("info", message, callOptions),
      warn: (message: string, callOptions?: HostCallOptions) => log("warn", message, callOptions),
      error: (message: string, callOptions?: HostCallOptions) => log("error", message, callOptions),
    });
  }
}
