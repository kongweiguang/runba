// @author kongweiguang

//! 命令定义：把 script ABI 的 v1 Request/Output 包装成类型化上下文，
//! 自动绑定 P12 全局 runbaHost 与 runbaMain，并统一错误归一及请求结束清理。

import type {
  CommandId,
  Context,
  ContextKind,
  Locale,
  Output,
  OutputItem,
  Permission,
  PluginId,
  Request,
  ResourceHandle,
  Uuid,
} from "./contracts.js";
import type { CancellationToken } from "./cancellation.js";
import { createContextReader, assertContextAccepted } from "./context.js";
import type { ContextReader } from "./context.js";
import { RunbaError, toRunbaError } from "./errors.js";
import type { EventHub } from "./events.js";
import { createScriptBridge, createRequestBinding, runtimeGlobals } from "./host.js";
import type { HostApi } from "./host-types.js";
import type { LifecycleController } from "./lifecycle.js";
import type { PermissionGate } from "./permissions.js";
import { createSDKWithBridge } from "./sdk-core.js";
import type { RunbaSDK } from "./sdk-core.js";
import {
  copyTextAction,
  invokeCommandAction,
  itemsOutput,
  noneOutput,
  openUrlAction,
  outputItem,
  textOutput,
} from "./sensitive.js";
import type { TextOutputOptions } from "./sensitive.js";
import { cloneJson, deepFreeze, isRecord } from "./utils.js";

export interface CommandOutputHelpers {
  text(text: string, options?: TextOutputOptions): Output;
  items(items: readonly OutputItem[]): Output;
  none(): Output;
  item: typeof outputItem;
  copyText: typeof copyTextAction;
  openUrl: typeof openUrlAction;
  invokeCommand: typeof invokeCommandAction;
}

export type CommandRunHandler<TOut extends Output = Output> = (
  ctx: CommandContext,
  request: Readonly<Request>,
) => TOut | Promise<TOut>;

export interface CommandDefinitionOptions<TOut extends Output = Output> {
  readonly id?: CommandId;
  readonly accepts?: readonly ContextKind[];
  readonly permissions?: readonly Permission[];
  readonly commandPermissions?: readonly Permission[];
  readonly granted?: readonly Permission[];
  readonly autoRegister?: boolean;
  readonly run: CommandRunHandler<TOut>;
}

export interface CommandContext {
  readonly sdk: RunbaSDK;
  readonly request: Readonly<Request>;
  readonly requestId: Uuid;
  readonly instanceId: Uuid;
  readonly generation: number;
  readonly pluginId: PluginId;
  readonly commandId: CommandId;
  readonly locale: Locale | undefined;
  readonly timeoutMs: number | undefined;
  readonly context: Context;
  readonly contextReader: ContextReader;
  readonly host: HostApi;
  readonly permissions: PermissionGate;
  readonly lifecycle: LifecycleController;
  readonly signal: CancellationToken;
  readonly events: EventHub;
  readonly output: CommandOutputHelpers;
  readonly kind: ContextKind;
  text(): string | undefined;
  json<T = unknown>(): T;
  requireContext<K extends ContextKind>(kind: K): Extract<Context, { kind: K }>;
  handle(): ResourceHandle;
  handles(): ResourceHandle[];
  accepts(kinds: readonly ContextKind[]): boolean;
}

export interface DefinedCommand<TOut extends Output = Output> {
  (request: Request): Promise<TOut>;
  readonly id: CommandId | undefined;
  readonly accepts: readonly ContextKind[];
  readonly permissions: readonly Permission[];
  readonly handler: CommandRunHandler<TOut>;
}

/** 显式把命令写到全局 runbaMain；P12 工作进程加载后会确认该全局是函数。 */
export function installScriptMain<TOut extends Output>(
  command: DefinedCommand<TOut>,
): DefinedCommand<TOut> {
  runtimeGlobals().runbaMain = command;
  return command;
}

/** 最小输出形状检查：深度字段仍由 P12/P13 宿主按契约校验，这里先拦截 undefined/错 kind。 */
function isOutputShape(value: unknown): value is Output {
  if (!isRecord(value)) return false;
  if (value["kind"] === "none") return true;
  if (value["kind"] === "text") return typeof value["text"] === "string";
  if (value["kind"] === "items") return Array.isArray(value["items"]);
  return false;
}

/** 从直接函数或选项对象提取统一配置，兼容两种 defineCommand 调用形式。 */
function normalizeDefinition<TOut extends Output>(
  input: CommandRunHandler<TOut> | CommandDefinitionOptions<TOut>,
): {
  handler: CommandRunHandler<TOut>;
  id: CommandId | undefined;
  accepts: readonly ContextKind[];
  permissions: readonly Permission[] | undefined;
  commandPermissions: readonly Permission[] | undefined;
  granted: readonly Permission[] | undefined;
  autoRegister: boolean;
} {
  if (typeof input === "function") {
    return {
      handler: input,
      id: undefined,
      accepts: [],
      permissions: undefined,
      commandPermissions: undefined,
      granted: undefined,
      autoRegister: true,
    };
  }
  if (!isRecord(input) || typeof input.run !== "function") {
    throw new RunbaError("invalid-request", "defineCommand 需要处理函数或带 run 的选项");
  }
  return {
    handler: input.run,
    id: input.id,
    accepts: input.accepts === undefined ? [] : Array.from(input.accepts),
    permissions: input.permissions === undefined ? undefined : Array.from(input.permissions),
    commandPermissions:
      input.commandPermissions === undefined ? undefined : Array.from(input.commandPermissions),
    granted: input.granted === undefined ? undefined : Array.from(input.granted),
    autoRegister: input.autoRegister !== false,
  };
}

/**
 * 声明一个 script 命令。`defineCommand` 返回可直接作为 runbaMain 的函数：
 * - 检测到 P12 的 globalThis.runbaHost 时自动安装 runbaMain（可 autoRegister:false 关闭）；
 * - 每次调用复制并冻结请求，创建独立 SDK/取消令牌/权限门，结束后统一销毁；
 * - 处理器抛出的值归一为 RunbaError，供工作进程保留稳定 code 与 retryable。
 */
export function defineCommand<TOut extends Output = Output>(
  handler: CommandRunHandler<TOut>,
): DefinedCommand<TOut>;
export function defineCommand<TOut extends Output = Output>(
  options: CommandDefinitionOptions<TOut>,
): DefinedCommand<TOut>;
export function defineCommand<TOut extends Output = Output>(
  input: CommandRunHandler<TOut> | CommandDefinitionOptions<TOut>,
): DefinedCommand<TOut> {
  const definition = normalizeDefinition(input);

  /** 单次请求作用域：复制冻结请求、创建独立 SDK 并在结束（含异常）后释放。 */
  const invoke = async (request: Request): Promise<TOut> => {
    const frozenRequest = deepFreeze(cloneJson(request)) as Readonly<Request>;
    const binding = createRequestBinding(frozenRequest as Request);
    const sdk = createSDKWithBridge(createScriptBridge(binding), {
      request: binding,
      ...(definition.permissions !== undefined
        ? { permissions: definition.permissions }
        : {}),
      ...(definition.commandPermissions !== undefined
        ? { commandPermissions: definition.commandPermissions }
        : {}),
      ...(definition.granted !== undefined ? { granted: definition.granted } : {}),
    });
    const reader = createContextReader(frozenRequest.context);
    const output: CommandOutputHelpers = Object.freeze({
      text: textOutput,
      items: itemsOutput,
      none: noneOutput,
      item: outputItem,
      copyText: copyTextAction,
      openUrl: openUrlAction,
      invokeCommand: invokeCommandAction,
    });
    try {
      if (definition.accepts.length > 0) {
        assertContextAccepted(definition.accepts, frozenRequest.context);
      }
      const ctx: CommandContext = Object.freeze({
        sdk,
        request: frozenRequest,
        requestId: frozenRequest.requestId,
        instanceId: frozenRequest.instanceId,
        generation: frozenRequest.generation,
        pluginId: frozenRequest.pluginId,
        commandId: frozenRequest.commandId,
        locale: frozenRequest.locale,
        timeoutMs: frozenRequest.timeoutMs,
        context: reader.raw,
        contextReader: reader,
        host: sdk.host,
        permissions: sdk.permissions,
        lifecycle: sdk.lifecycle,
        signal: sdk.signal,
        events: sdk.events,
        output,
        kind: reader.kind,
        text: () => reader.text(),
        json: <T = unknown>() => reader.json<T>(),
        requireContext: <K extends ContextKind>(kind: K) => reader.require(kind),
        handle: () => reader.handle(),
        handles: () => reader.handles(),
        accepts: (kinds: readonly ContextKind[]) => reader.accepts(kinds),
      });
      const result = await definition.handler(ctx, frozenRequest);
      if (!isOutputShape(result)) {
        throw new RunbaError("invalid-request", "命令必须返回 v1 Output");
      }
      return result as TOut;
    } catch (error) {
      throw toRunbaError(error, "internal");
    } finally {
      sdk.dispose("request-complete");
    }
  };

  const command = ((request: Request) => invoke(request)) as DefinedCommand<TOut>;
  Object.assign(command, {
    id: definition.id,
    accepts: Object.freeze(Array.from(definition.accepts)),
    permissions: Object.freeze(Array.from(definition.permissions ?? [])),
    handler: definition.handler,
  });
  if (definition.autoRegister && typeof runtimeGlobals().runbaHost?.call === "function") {
    installScriptMain(command);
  }
  return command;
}
