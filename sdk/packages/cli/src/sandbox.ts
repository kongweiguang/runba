// @author kongweiguang

//! 受限脚本的本地开发/测试沙箱：用 Node vm 加载自包含 JS，提供与 P12 相同形状的
//! `globalThis.runbaHost.call` Promise 桥并按权限白名单模拟宿主方法。这里只用于
//! CLI 开发与契约冒烟，不连接真实剪贴板、文件选择器、网络或系统通知。

import { randomBytes, randomUUID } from "node:crypto";
import vm from "node:vm";
import {
  hostMethodPolicy,
  isPluginId,
  validateExchange,
  validateHostCallForRequest,
  validateHostCallResultForRequest,
  validateRequest,
} from "./contracts.js";
import type {
  Context,
  ContextKind,
  HostCall,
  HostCallResult,
  Manifest,
  ManifestCommand,
  Output,
  Permission,
  Request,
  Response,
} from "./contracts.js";
import { CliError } from "./errors.js";

export interface HostCallLogEntry {
  readonly seq: number;
  readonly method: string;
  readonly ok: boolean;
  readonly code?: string;
}

export interface SimulatedClipboard {
  text: string | null;
  sensitive: boolean;
}

/** 沙箱跨请求保留的模拟宿主状态：只存在内存，进程结束即消失。 */
export interface SandboxState {
  readonly storage: Map<string, string>;
  readonly settings: Map<string, string>;
  readonly clipboard: SimulatedClipboard;
  readonly logs: { level: string; message: string }[];
  readonly hostCalls: HostCallLogEntry[];
  readonly subscriptions: Set<string>;
  readonly notifications: { title: string; body: string }[];
  readonly actions: string[];
}

/** 构造一份空白内存宿主状态，避免测试或开发模式读写任何真实目录。 */
export function createSandboxState(): SandboxState {
  return {
    storage: new Map<string, string>(),
    settings: new Map<string, string>(),
    clipboard: { text: null, sensitive: false },
    logs: [],
    hostCalls: [],
    subscriptions: new Set<string>(),
    notifications: [],
    actions: [],
  };
}

/** 返回当前平台名，与契约平台枚举和模拟宿主报告保持一致。 */
export function currentPlatformName(): "windows" | "macos" | "linux" {
  if (process.platform === "win32") return "windows";
  if (process.platform === "darwin") return "macos";
  return "linux";
}

/** 生成合法的 v1 Request；每次调用使用独立 UUID，测试与开发都不会复用旧请求。 */
export function createRequest(
  manifest: Manifest,
  command: ManifestCommand,
  context: Context,
  options: { timeoutMs?: number } = {},
): Request {
  const request: Request = {
    schemaVersion: 1,
    type: "request",
    requestId: randomUUID(),
    instanceId: randomUUID(),
    generation: 1,
    pluginId: manifest.id,
    commandId: command.id,
    context,
    locale: "zh-Hans",
    ...(options.timeoutMs === undefined ? {} : { timeoutMs: options.timeoutMs }),
  };
  const validated = validateRequest(request);
  if (!validated.ok) {
    throw new CliError(
      "invalid-request",
      `内部构造的请求未通过契约校验：${validated.issues[0]?.message ?? "未知原因"}`,
    );
  }
  return validated.value;
}

/** 构造合法资源句柄，让 image/file/files 上下文也能用于本地冒烟。 */
function sampleHandle(kind: "file" | "image", index = 0) {
  return {
    id: `00000000-0000-4000-8000-${String(100 + index).padStart(12, "0")}`,
    kind,
    name: kind === "image" ? `sample-${index}.png` : `sample-${index}.txt`,
    mime: kind === "image" ? "image/png" : "text/plain",
    size: 128,
    origin: "file-picker" as const,
  };
}

/** 为指定上下文种类生成合法示例值，供 test/dev 的命令冒烟调用。 */
export function sampleContext(kind: ContextKind, input?: string): Context {
  switch (kind) {
    case "empty":
      return { kind: "empty" };
    case "text":
      return { kind: "text", text: input ?? "Runba 插件" };
    case "json":
      return { kind: "json", text: input ?? "{\"hello\":\"runba\",\"count\":2}" };
    case "number":
      return { kind: "number", text: input ?? "42" };
    case "date":
      return { kind: "date", text: input ?? "2026-12-14" };
    case "expression":
      return { kind: "expression", text: input ?? "1+2*3" };
    case "color":
      return { kind: "color", text: input ?? "#336699" };
    case "url":
      return { kind: "url", url: input ?? "https://example.com/" };
    case "image":
      return { kind: "image", handle: sampleHandle("image") };
    case "file":
      return { kind: "file", handle: sampleHandle("file") };
    case "files":
      return { kind: "files", handles: [sampleHandle("file", 1), sampleHandle("file", 2)] };
  }
}

/** 选择命令可接受的首个上下文；优先 empty/text/json，避免无意义地触发复杂资源句柄。 */
export function preferredContextKind(command: ManifestCommand): ContextKind {
  const order: ContextKind[] = [
    "empty",
    "text",
    "json",
    "number",
    "expression",
    "date",
    "color",
    "url",
    "file",
    "files",
    "image",
  ];
  return order.find((kind) => command.accepts.includes(kind)) ?? (command.accepts[0] as ContextKind);
}

/** 把未知错误折叠为 v1 单行错误消息，限制长度且不把换行写入回执。 */
export function sanitizeScriptError(error: unknown): { code: string; message: string; retryable?: boolean } {
  const source = error as { code?: unknown; message?: unknown; retryable?: unknown };
  const validCodes = [
    "invalid-request",
    "invalid-context",
    "unsupported-context",
    "permission-denied",
    "not-found",
    "conflict",
    "timeout",
    "resource-limit",
    "unsupported",
    "unavailable",
    "internal",
  ];
  const code =
    typeof source?.code === "string" && validCodes.includes(source.code) ? source.code : "internal";
  const raw =
    error instanceof Error
      ? error.message
      : typeof source?.message === "string"
        ? source.message
        : String(error);
  const message =
    raw.replace(/[\r\n\t]+/gu, " ").trim().slice(0, 512) || "script execution failed";
  const body: { code: string; message: string; retryable?: boolean } = { code, message };
  if (typeof source?.retryable === "boolean") body.retryable = source.retryable;
  return body;
}

interface BridgeContext {
  readonly request: Request | undefined;
  readonly grants: readonly Permission[];
  readonly state: SandboxState;
  readonly dialogConfirm: boolean;
  readonly createVmError: (message: string, code: string, retryable?: boolean) => Error;
}

/** 把 host-call 校验问题映射为 v1 ErrorCode，P12 宿主端口使用同一组稳定错误码。 */
function codeForValidationIssues(issues: readonly { code: string }[]): string {
  if (issues.some((item) => item.code === "permission-denied")) return "permission-denied";
  if (issues.some((item) => item.code === "unknown-method")) return "unsupported";
  if (issues.some((item) => item.code === "invalid-context")) return "invalid-context";
  if (issues.some((item) => item.code === "invalid-argument" || item.code === "invalid-field" || item.code === "unknown-field" || item.code === "missing-field")) {
    return "invalid-request";
  }
  return "invalid-request";
}

/** 执行一次受控宿主方法模拟：先过 v1 校验与权限，再分派到内存替身。 */
function callSimulatedHost(
  method: string,
  args: Record<string, unknown>,
  bridge: BridgeContext,
): HostCallResult {
  const request = bridge.request;
  if (request === undefined) {
    return errorResult(
      {
        schemaVersion: 1,
        type: "host-call",
        callId: randomUUID(),
        requestId: "00000000-0000-4000-8000-000000000000",
        instanceId: "00000000-0000-4000-8000-000000000000",
        generation: 1,
        method: method as HostCall["method"],
        args,
      },
      "unavailable",
      "入口加载阶段不允许调用宿主",
    );
  }
  const call: HostCall = {
    schemaVersion: 1,
    type: "host-call",
    callId: randomUUID(),
    requestId: request.requestId,
    instanceId: request.instanceId,
    generation: request.generation,
    method: method as HostCall["method"],
    args,
  };
  const validated = validateHostCallForRequest(call, request, bridge.grants);
  if (!validated.ok) {
    const code = codeForValidationIssues(validated.issues);
    const message =
      code === "permission-denied"
        ? `缺少方法 ${method} 所需权限或权限未在模拟中授予`
        : validated.issues[0]?.message ?? "宿主调用参数非法";
    return errorResult(call, code, message);
  }
  const policy = hostMethodPolicy(call.method);
  if (policy === undefined) {
    return errorResult(call, "unsupported", `未知宿主方法：${method}`);
  }
  try {
    const result = dispatchSimulatedMethod(call, bridge);
    return {
      schemaVersion: 1,
      type: "host-call-result",
      status: "ok",
      callId: call.callId,
      requestId: call.requestId,
      instanceId: call.instanceId,
      generation: call.generation,
      result,
    };
  } catch (error) {
    const failure = sanitizeScriptError(error);
    return errorResult(call, failure.code, failure.message, failure.retryable);
  }
}

/** 分派允许的模拟方法；敏感方法只记录无内容的状态，避免日志泄露正文。 */
function dispatchSimulatedMethod(
  call: HostCall,
  bridge: BridgeContext,
): Record<string, unknown> {
  const args = call.args;
  switch (call.method) {
    case "app.info":
      return { version: "1.0.0", platform: currentPlatformName() };
    case "platform.info":
      return {
        platform: currentPlatformName(),
        arch: process.arch === "arm64" ? "aarch64" : "x86_64",
        locales: ["zh-Hans", "en"],
      };
    case "context.current":
      return { context: JSON.parse(JSON.stringify(bridge.request?.context ?? { kind: "empty" })) as unknown };
    case "theme.current":
      return { dark: false };
    case "theme.subscribe": {
      const id = randomUUID();
      bridge.state.subscriptions.add(id);
      return { subscriptionId: id };
    }
    case "theme.unsubscribe": {
      const id = String(args["subscriptionId"] ?? "");
      if (!bridge.state.subscriptions.delete(id)) {
        throw new CliError("not-found", "主题订阅不存在");
      }
      return {};
    }
    case "storage.get": {
      const value = bridge.state.storage.get(String(args["key"] ?? "")) ?? null;
      return { value };
    }
    case "storage.set":
      bridge.state.storage.set(String(args["key"] ?? ""), String(args["value"] ?? ""));
      return {};
    case "storage.delete":
      bridge.state.storage.delete(String(args["key"] ?? ""));
      return {};
    case "storage.list": {
      const prefix = args["prefix"];
      const keys = [...bridge.state.storage.keys()]
        .filter((key) => (typeof prefix === "string" ? key.startsWith(prefix) : true))
        .sort();
      return { keys };
    }
    case "settings.get":
      return { value: bridge.state.settings.get(String(args["key"] ?? "")) ?? null };
    case "settings.set":
      bridge.state.settings.set(String(args["key"] ?? ""), String(args["value"] ?? ""));
      return {};
    case "logger.log": {
      bridge.state.logs.push({
        level: String(args["level"] ?? "info"),
        message: String(args["message"] ?? ""),
      });
      return {};
    }
    case "random.bytes": {
      const length = Number(args["length"] ?? 0);
      const bytes = randomBytes(length);
      return { base64: bytes.toString("base64"), length };
    }
    case "clipboard.readText":
      return { text: bridge.state.clipboard.text };
    case "clipboard.writeText":
      bridge.state.clipboard.text = String(args["text"] ?? "");
      bridge.state.clipboard.sensitive = args["sensitive"] === true;
      return {};
    case "clipboard.subscribe": {
      const id = randomUUID();
      bridge.state.subscriptions.add(id);
      return { subscriptionId: id };
    }
    case "clipboard.unsubscribe": {
      const id = String(args["subscriptionId"] ?? "");
      if (!bridge.state.subscriptions.delete(id)) {
        throw new CliError("not-found", "剪贴板订阅不存在");
      }
      return {};
    }
    case "dialog.confirm":
      return { confirmed: bridge.dialogConfirm };
    case "notification.show":
      bridge.state.notifications.push({
        title: String(args["title"] ?? ""),
        body: String(args["body"] ?? ""),
      });
      return {};
    case "window.hide":
      bridge.state.actions.push("window.hide");
      return {};
    case "window.detach":
      bridge.state.actions.push("window.detach");
      return {};
    case "files.pick":
    case "files.save":
    case "files.readText":
    case "files.readBytes":
    case "files.writeText":
    case "files.writeBytes":
    case "clipboard.writeImage":
    case "command.invoke":
    case "network.fetch":
      throw new CliError("unsupported", `开发/测试模拟不提供方法 ${call.method}`);
    default:
      throw new CliError("unsupported", `开发/测试模拟不提供方法 ${call.method}`);
  }
}

/** 构造形如 v1 的关联完整错误回执，供脚本错误处理与回执校验复用。 */
function errorResult(
  call: HostCall,
  code: string,
  message: string,
  retryable?: boolean,
): HostCallResult {
  return {
    schemaVersion: 1,
    type: "host-call-result",
    status: "error",
    callId: call.callId,
    requestId: call.requestId,
    instanceId: call.instanceId,
    generation: call.generation,
    error: {
      code: code as "unsupported",
      message: message.slice(0, 512),
      ...(retryable === undefined ? {} : { retryable }),
    },
  };
}

/** 构造脚本可捕获的 RunbaHostError 形态异常；用 VM 内 Error 保证 instanceof 成立。 */
function makeVmHostError(
  factory: (message: string, code: string, retryable?: boolean) => Error,
  code: string,
  message: string,
  retryable?: boolean,
): Error {
  const error = factory(message, code, retryable);
  error.name = "RunbaHostError";
  return error;
}

interface ScriptEnvironment {
  readonly sandbox: Record<string, unknown>;
  readonly context: vm.Context;
  readonly state: SandboxState;
  readonly logs: { level: string; message: string }[];
  readonly hostCalls: HostCallLogEntry[];
}

/** 创建隔离 VM 上下文并冻结唯一能力入口 runbaHost，不注入 Node/DOM 全局。 */
function createEnvironment(
  bridgeState: Omit<BridgeContext, "request" | "grants" | "createVmError">,
  request: Request | undefined,
  grants: readonly Permission[],
): ScriptEnvironment {
  const sandbox: Record<string, unknown> = {};
  const context = vm.createContext(sandbox);
  const errorFactory = vm.runInContext(
    "(function (message, code, retryable) { var e = new Error(message); e.code = code; if (retryable !== undefined) e.retryable = retryable; return e; })",
    context,
  ) as (message: string, code: string, retryable?: boolean) => Error;
  const bridge: BridgeContext = {
    request,
    grants,
    state: bridgeState.state,
    dialogConfirm: bridgeState.dialogConfirm,
    createVmError: errorFactory,
  };
  let callSequence = 0;
  const call = (method: unknown, args: unknown): Promise<unknown> => {
    const seq = bridge.state.hostCalls.length + 1;
    const methodName = typeof method === "string" ? method : String(method);
    const methodArgs =
      typeof args === "object" && args !== null && !Array.isArray(args)
        ? (args as Record<string, unknown>)
        : {};
    callSequence += 1;
    if (typeof method !== "string") {
      const result = errorResult(
        {
          schemaVersion: 1,
          type: "host-call",
          callId: randomUUID(),
          requestId: request?.requestId ?? "00000000-0000-4000-8000-000000000000",
          instanceId: request?.instanceId ?? "00000000-0000-4000-8000-000000000000",
          generation: request?.generation ?? 1,
          method: "app.info",
          args: {},
        },
        "invalid-request",
        "宿主方法名必须是字符串",
      );
      bridge.state.hostCalls.push({ seq, method: methodName, ok: false, code: "invalid-request" });
      return Promise.reject(makeVmHostError(errorFactory, "invalid-request", "宿主方法名必须是字符串"));
    }
    const result = callSimulatedHost(method, methodArgs, bridge);
    bridge.state.hostCalls.push({
      seq,
      method: methodName,
      ok: result.status === "ok",
      ...(result.status === "error" ? { code: result.error.code } : {}),
    });
    const policyKnown = hostMethodPolicy(method as HostCall["method"]) !== undefined;
    if (result.status === "ok") {
      if (request !== undefined && policyKnown) {
        const validated = validateHostCallResultForRequest(
          {
            schemaVersion: 1,
            type: "host-call",
            callId: result.callId,
            requestId: result.requestId,
            instanceId: result.instanceId,
            generation: result.generation,
            method: method as HostCall["method"],
            args: methodArgs,
          },
          result,
          request,
        );
        if (!validated.ok) {
          // 模拟器自身返回字段不符合目录时按 internal 拒绝，绝不把坏结果交给脚本。
          return Promise.reject(
            makeVmHostError(
              errorFactory,
              "internal",
              `模拟宿主回执不符合契约：${validated.issues[0]?.message ?? "未知原因"}`,
            ),
          );
        }
      }
      return Promise.resolve(JSON.parse(JSON.stringify(result.result)) as unknown);
    }
    if (request !== undefined && policyKnown) {
      const validated = validateHostCallResultForRequest(
        {
          schemaVersion: 1,
          type: "host-call",
          callId: result.callId,
          requestId: result.requestId,
          instanceId: result.instanceId,
          generation: result.generation,
          method: method as HostCall["method"],
          args: methodArgs,
        },
        result,
        request,
      );
      if (!validated.ok) {
        return Promise.reject(
          makeVmHostError(
            errorFactory,
            "internal",
            `模拟宿主错误回执不符合契约：${validated.issues[0]?.message ?? "未知原因"}`,
          ),
        );
      }
    }
    return Promise.reject(
      makeVmHostError(errorFactory, result.error.code, result.error.message, result.error.retryable),
    );
  };
  const bridgeObject = vm.runInContext(
    "(function (call) { return Object.freeze({ call: call }); })",
    context,
  )(call) as Record<string, unknown>;
  sandbox["__runbaBridge"] = bridgeObject;
  vm.runInContext(
    "Object.defineProperty(globalThis, 'runbaHost', { value: __runbaBridge, writable: false, configurable: false, enumerable: true }); delete globalThis.__runbaBridge;",
    context,
  );
  return {
    sandbox,
    context,
    state: bridge.state,
    logs: bridge.state.logs,
    hostCalls: bridge.state.hostCalls,
  };
}

/** 在隔离上下文中加载脚本并探测 globalThis.runbaMain，返回加载错误而非进程崩溃。 */
export function probeScriptLoad(
  code: string,
  options: { timeoutMs?: number; manifest?: Manifest } = {},
): { ok: boolean; message?: string } {
  const state = createSandboxState();
  const environment = createEnvironment(
    { state, dialogConfirm: false },
    undefined,
    [],
  );
  try {
    const script = new vm.Script(code, { filename: "runba-plugin-entry.js" });
    script.runInContext(environment.context, { timeout: options.timeoutMs ?? 3000 });
    const mainType = vm.runInContext("typeof globalThis.runbaMain", environment.context) as string;
    if (mainType !== "function") {
      return { ok: false, message: "入口加载后未安装 globalThis.runbaMain 函数" };
    }
    return { ok: true };
  } catch (error) {
    return { ok: false, message: sanitizeScriptError(error).message };
  }
}

export interface RunScriptOptions {
  readonly code: string;
  readonly manifest: Manifest;
  readonly command: ManifestCommand;
  readonly request?: Request;
  readonly grants: readonly string[];
  readonly state?: SandboxState;
  readonly timeoutMs?: number;
  readonly dialogConfirm?: boolean;
  /** 入口顶层加载超时，默认 3000ms；不影响单次调用预算。 */
  readonly loadTimeoutMs?: number;
}

export interface SandboxRunResult {
  readonly response: Response;
  readonly hostCalls: readonly HostCallLogEntry[];
  readonly logs: readonly { level: string; message: string }[];
  readonly state: SandboxState;
}

/** 执行脚本命令并把返回值/异常折叠为通过 v1 校验的完整 Response。 */
export async function runScriptCommand(options: RunScriptOptions): Promise<SandboxRunResult> {
  const state = options.state ?? createSandboxState();
  const command = options.command;
  const baseRequest =
    options.request ??
    createRequest(options.manifest, command, sampleContext(preferredContextKind(command)));
  const validatedRequest = validateRequest(baseRequest);
  if (!validatedRequest.ok) {
    throw new CliError(
      "invalid-request",
      `测试请求不符合契约：${validatedRequest.issues[0]?.message ?? "未知原因"}`,
    );
  }
  const request = validatedRequest.value;
  const environment = createEnvironment(
    { state, dialogConfirm: options.dialogConfirm ?? false },
    request,
    options.grants as Permission[],
  );
  const timeoutMs = options.timeoutMs ?? request.timeoutMs ?? 5000;
  let response: Response;
  try {
    const script = new vm.Script(options.code, { filename: "runba-plugin-entry.js" });
    script.runInContext(environment.context, { timeout: options.loadTimeoutMs ?? 3000 });
    const mainType = vm.runInContext("typeof globalThis.runbaMain", environment.context) as string;
    if (mainType !== "function") {
      response = errorResponse(request, "invalid-request", "入口未安装 globalThis.runbaMain 函数");
    } else {
      environment.sandbox["__runbaRequest"] = JSON.parse(JSON.stringify(request)) as unknown;
      let raw: unknown;
      try {
        raw = vm.runInContext("runbaMain(__runbaRequest)", environment.context, {
          timeout: timeoutMs,
        });
        if (raw !== null && typeof raw === "object" && typeof (raw as { then?: unknown }).then === "function") {
          raw = await withTimeout(Promise.resolve(raw as Promise<unknown>), timeoutMs);
        }
      } finally {
        delete environment.sandbox["__runbaRequest"];
      }
      const normalized = normalizeOutput(raw);
      if (!normalized.ok) {
        response = errorResponse(request, "invalid-request", normalized.message);
      } else {
        const candidate: Response = {
          schemaVersion: 1,
          type: "response",
          status: "ok",
          requestId: request.requestId,
          instanceId: request.instanceId,
          generation: request.generation,
          output: normalized.value,
        };
        const exchange = validateExchange(request, candidate);
        if (exchange.ok) {
          response = candidate;
        } else {
          response = errorResponse(
            request,
            "invalid-request",
            `脚本返回的 Output 未通过契约校验：${exchange.issues[0]?.message ?? exchange.issues[0]?.code ?? "未知原因"}`,
          );
        }
      }
    }
  } catch (error) {
    if (error instanceof CliError && error.code === "timeout") {
      response = {
        schemaVersion: 1,
        type: "response",
        status: "cancelled",
        requestId: request.requestId,
        instanceId: request.instanceId,
        generation: request.generation,
        cancelReason: "timeout",
      };
    } else {
      const body = sanitizeScriptError(error);
      response = errorResponse(request, body.code, body.message, body.retryable);
    }
  }
  const checked = validateExchange(request, response);
  if (!checked.ok) {
    // 理论上上面的 errorResponse 已满足契约；若不满足说明内部错误，回退为可校验的 internal。
    response = errorResponse(request, "internal", "脚本执行失败");
  }
  return {
    response,
    hostCalls: environment.hostCalls,
    logs: environment.logs,
    state,
  };
}

/** 归一化脚本返回值：经过 JSON 往返模拟 P12 的 IPC 边界并拒绝不可序列化结果。 */
function normalizeOutput(
  raw: unknown,
): { ok: true; value: Output } | { ok: false; message: string } {
  try {
    const text = JSON.stringify(raw);
    if (text === undefined) {
      return { ok: false, message: "脚本没有返回可序列化的 Output 对象" };
    }
    const parsed = JSON.parse(text) as unknown;
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      return { ok: false, message: "脚本返回值必须是 Output 对象" };
    }
    const kind = (parsed as { kind?: unknown }).kind;
    if (kind !== "none" && kind !== "text" && kind !== "items") {
      return { ok: false, message: "脚本返回值的 kind 必须是 none/text/items" };
    }
    return { ok: true, value: parsed as Output };
  } catch (error) {
    return {
      ok: false,
      message: `脚本返回值无法序列化：${error instanceof Error ? error.message : String(error)}`,
    };
  }
}

/** 构造关联完整的 v1 error Response，保证测试/开发失败也能通过 validateExchange。 */
function errorResponse(
  request: Request,
  code: string,
  message: string,
  retryable?: boolean,
): Response {
  const sanitized = message.replace(/[\r\n\t]+/gu, " ").trim().slice(0, 512) || "script execution failed";
  return {
    schemaVersion: 1,
    type: "response",
    status: "error",
    requestId: request.requestId,
    instanceId: request.instanceId,
    generation: request.generation,
    error: {
      code: code as "internal",
      message: sanitized,
      ...(retryable === undefined ? {} : { retryable }),
    },
  };
}

/** 给异步 Promise 增加有界等待，超时后返回 timeout 分类避免测试进程永久挂起。 */
function withTimeout<T>(promise: Promise<T>, timeoutMs: number): Promise<T> {
  return new Promise<T>((resolvePromise, rejectPromise) => {
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      rejectPromise(new CliError("timeout", `命令执行超过 ${timeoutMs} ms`));
    }, timeoutMs);
    timer.unref?.();
    promise.then(
      (value) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolvePromise(value);
      },
      (error) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        rejectPromise(error);
      },
    );
  });
}

/** 判断插件 ID 是否合法，供开发模式构造请求与隔离宿主校验共用。 */
export function isValidPluginId(value: string): boolean {
  return isPluginId(value);
}
