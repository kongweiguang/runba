// @author kongweiguang

//! SDK 装配：把桥、权限门、生命周期、取消令牌、上下文与事件中心绑定为一个
//! 不可混淆的实例；脚本命令每次请求创建独立 SDK，NSH 面板按实例创建一次。

import type { CancelReason, HostMethod, Permission } from "./contracts.js";
import { createCancellationSource } from "./cancellation.js";
import type { CancellationSource, CancellationToken } from "./cancellation.js";
import { createContextReader } from "./context.js";
import type { ContextReader } from "./context.js";
import { createEventHub } from "./events.js";
import type { ClipboardListener, EventHub, ThemeListener } from "./events.js";
import { RunbaError } from "./errors.js";
import { HostClient } from "./host.js";
import type { HostBridge, RequestBinding } from "./host.js";
import type { HostApi, HostMethodCallParameters, HostMethodResult } from "./host-types.js";
import { createLifecycle } from "./lifecycle.js";
import type { LifecycleController, LifecycleState } from "./lifecycle.js";
import { createPermissionGate } from "./permissions.js";
import type { PermissionGate } from "./permissions.js";

export interface SDKOptions {
  /** 清单声明的权限；提供后 SDK 在调用宿主前做本地权限早检。 */
  readonly permissions?: readonly Permission[];
  /** 宿主实际授予权限快照；提供时与清单取交集，避免本地放宽。 */
  readonly granted?: readonly Permission[];
  /** 当前命令的 permissions 收窄列表。 */
  readonly commandPermissions?: readonly Permission[];
  /** 可选外部生命周期控制器；不传则创建独立实例并在 dispose 时停止。 */
  readonly lifecycle?: LifecycleController;
  /** 可选外部取消源；不传则创建独立实例。 */
  readonly cancellation?: CancellationSource;
  /** 显式请求关联；脚本 defineCommand 自动传入，NSH 从 host.params 读取。 */
  readonly request?: RequestBinding;
}

export interface RunbaSDK {
  readonly runtime: HostBridge["kind"];
  readonly host: HostApi;
  /** 与 host.app 等价的一级命名空间，供 sdk.app.openUrl(...) 直接调用。 */
  readonly app: HostApi["app"];
  /** 与 host.clipboard 等价的一级命名空间，供 sdk.clipboard.history(...) / writePng(...) 直接调用。 */
  readonly clipboard: HostApi["clipboard"];
  readonly request: Readonly<RequestBinding> | undefined;
  readonly context: ContextReader;
  readonly permissions: PermissionGate;
  readonly lifecycle: LifecycleController;
  readonly events: EventHub;
  readonly signal: CancellationToken;
  readonly disposed: boolean;
  readonly state: LifecycleState;
  call<M extends HostMethod>(
    method: M,
    ...params: HostMethodCallParameters<M>
  ): Promise<HostMethodResult<M>>;
  canCall(method: HostMethod | string, args?: Readonly<Record<string, unknown>>): boolean;
  requirePermission(permission: string): void;
  cancel(reason?: CancelReason): boolean;
  dispose(reason?: string): void;
  subscribeTheme(listener: ThemeListener): Promise<() => Promise<void>>;
  subscribeClipboard(listener: ClipboardListener): Promise<() => Promise<void>>;
}

/** 用给定桥构造 SDK；根入口与 NSH 子入口分别传入自己的桥，通用逻辑只维护一份。 */
export function createSDKWithBridge(bridge: HostBridge, options: SDKOptions = {}): RunbaSDK {
  const lifecycle = options.lifecycle ?? createLifecycle();
  const cancellation = options.cancellation ?? createCancellationSource();
  const permissionGate = createPermissionGate({
    ...(options.permissions !== undefined ? { permissions: options.permissions } : {}),
    ...(options.granted !== undefined ? { granted: options.granted } : {}),
    ...(options.commandPermissions !== undefined
      ? { commandPermissions: options.commandPermissions }
      : {}),
  });
  const request = options.request ?? bridge.request;
  const host = new HostClient({
    bridge,
    permissionGate,
    lifecycle,
    signal: cancellation.token,
  });
  const events = createEventHub({
    bridge,
    lifecycle,
    ...(request?.instanceId !== undefined ? { instanceId: request.instanceId } : {}),
    ...(request?.generation !== undefined ? { generation: request.generation } : {}),
  });
  const context: ContextReader = createContextReader(request?.context ?? { kind: "empty" });

  let cleanupRegistered = false;
  /** 生命周期停止时统一取消令牌并关闭事件，保证迟到的回调无法再次进入监听器。 */
  const registerLifecycleCleanup = (): void => {
    if (cleanupRegistered) return;
    cleanupRegistered = true;
    lifecycle.onStop(() => {
      if (!cancellation.token.aborted) {
        cancellation.cancel("shutdown");
      }
      events.dispose();
    });
  };
  registerLifecycleCleanup();
  if (lifecycle.disposed) {
    events.dispose();
    if (!cancellation.token.aborted) cancellation.cancel("shutdown");
  }

  const call: RunbaSDK["call"] = (method, ...params) => host.call(method, ...params);

  /** 订阅主题事件：先取得订阅 ID，再把事件按订阅 ID 过滤后交给监听器。 */
  const subscribeTheme = async (listener: ThemeListener): Promise<() => Promise<void>> => {
    lifecycle.assertLive("订阅主题");
    if (bridge.subscribe === undefined) {
      throw new RunbaError("unsupported", "当前运行时没有宿主事件通道");
    }
    const { subscriptionId } = await host.call("theme.subscribe");
    let active = true;
    const off = events.on("theme.changed", (event) => {
      if (active && event.subscriptionId === subscriptionId) listener(event);
    });
    return async () => {
      if (!active) return;
      active = false;
      off();
      if (lifecycle.disposed) return;
      try {
        await host.call("theme.unsubscribe", { subscriptionId });
      } catch {
        // 退订尽力而为：实例停止后宿主已清空订阅，不把清理失败抛给 UI 卸载路径。
      }
    };
  };

  /** 订阅剪贴板变更：权限与订阅台账均由宿主核验，这里只负责关联和过滤。 */
  const subscribeClipboard = async (listener: ClipboardListener): Promise<() => Promise<void>> => {
    lifecycle.assertLive("订阅剪贴板");
    if (bridge.subscribe === undefined) {
      throw new RunbaError("unsupported", "当前运行时没有宿主事件通道");
    }
    const { subscriptionId } = await host.call("clipboard.subscribe");
    let active = true;
    const off = events.on("clipboard.changed", (event) => {
      if (active && event.subscriptionId === subscriptionId) listener(event);
    });
    return async () => {
      if (!active) return;
      active = false;
      off();
      if (lifecycle.disposed) return;
      try {
        await host.call("clipboard.unsubscribe", { subscriptionId });
      } catch {
        // 退订失败不让关闭流程卡住；宿主停止实例时会回收订阅。
      }
    };
  };

  const sdk: RunbaSDK = {
    runtime: bridge.kind,
    host,
    app: host.app,
    clipboard: host.clipboard,
    request,
    context,
    permissions: permissionGate,
    lifecycle,
    events,
    signal: cancellation.token,
    get disposed() {
      return lifecycle.disposed;
    },
    get state() {
      return lifecycle.state;
    },
    call,
    canCall(method, args = {}) {
      return permissionGate.canMethod(method, args);
    },
    requirePermission(permission) {
      permissionGate.assertPermission(permission);
    },
    cancel(reason = "user") {
      return cancellation.cancel(reason);
    },
    dispose(reason = "disposed") {
      lifecycle.stop(reason);
    },
    subscribeTheme,
    subscribeClipboard,
  };
  return sdk;
}
