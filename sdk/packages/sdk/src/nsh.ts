// @author kongweiguang

//! `@runba/sdk/nsh`：NSH AppView 插件入口。这里唯一从 `nsh` 引入 `host`，
//! 把 `host.params` 与 `host.call("runba.host", HostCall)` 封装为 v1 关联信封，
//! 并复用根入口的权限、生命周期、上下文、取消、错误与事件分发逻辑。

import { host } from "nsh";
import { isUuid, validateEventForInstance } from "./contracts.js";
import type {
  Context,
  Event,
  HostMethod,
  Locale,
  Uuid,
} from "./contracts.js";
import { RunbaError, RunbaHostError, isErrorCode } from "./errors.js";
import { mapHostRejection } from "./host.js";
import type { HostBridge, RequestBinding } from "./host.js";
import type { HostCallOptions } from "./host-types.js";
import { createSDKWithBridge } from "./sdk-core.js";
import type { RunbaSDK, SDKOptions } from "./sdk-core.js";
import { cloneJson, deepFreeze, isRecord } from "./utils.js";

export * from "./public.js";

export type NshSDKOptions = Omit<SDKOptions, "request">;

const MAX_SAFE_GENERATION = 9007199254740991;

/** 用可用的系统随机源生成 callId；无 crypto 时用计数器降低纯 Math.random 碰撞风险。 */
function createCallId(counter: number): Uuid {
  const bytes = new Uint8Array(16);
  const scope = globalThis as unknown as {
    crypto?: { getRandomValues?: (array: Uint8Array) => Uint8Array };
  };
  let filled = false;
  try {
    const cryptoSource = scope.crypto;
    if (cryptoSource !== undefined && typeof cryptoSource.getRandomValues === "function") {
      cryptoSource.getRandomValues(bytes);
      filled = true;
    }
  } catch {
    filled = false;
  }
  if (!filled) {
    for (let index = 0; index < bytes.length; index += 1) {
      bytes[index] = Math.floor(Math.random() * 256);
    }
    // 在缺少安全随机源时把单调计数器写入后 4 字节，避免同一毫秒内重复。
    bytes[12] = counter & 0xff;
    bytes[13] = (counter >>> 8) & 0xff;
    bytes[14] = (counter >>> 16) & 0xff;
    bytes[15] = (counter >>> 24) & 0xff;
  }
  const b6 = bytes[6] ?? 0;
  const b8 = bytes[8] ?? 0;
  bytes[6] = (b6 & 0x0f) | 0x40;
  bytes[8] = (b8 & 0x3f) | 0x80;
  let hex = "";
  for (let index = 0; index < bytes.length; index += 1) {
    hex += (bytes[index] ?? 0).toString(16).padStart(2, "0");
  }
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

/** 从 NSH host.params 读取并冻结关联/上下文；缺失或非法时拒绝创建，避免伪造实例身份。 */
function readNshBinding(): RequestBinding {
  const params = host.params;
  if (!isRecord(params)) {
    throw new RunbaError("invalid-request", "NSH host.params 必须是对象");
  }
  const requestId = params["requestId"];
  const instanceId = params["instanceId"];
  const generation = params["generation"];
  if (typeof requestId !== "string" || !isUuid(requestId) || typeof instanceId !== "string" || !isUuid(instanceId)) {
    throw new RunbaError("invalid-request", "NSH host.params 缺少合法请求/实例 UUID");
  }
  if (
    typeof generation !== "number" ||
    !Number.isInteger(generation) ||
    generation < 1 ||
    generation > MAX_SAFE_GENERATION
  ) {
    throw new RunbaError("invalid-request", "NSH host.params 缺少合法 generation");
  }
  const copied = cloneJson(params);
  const pluginId = copied["pluginId"];
  const commandId = copied["commandId"];
  const locale = copied["locale"];
  const timeoutMs = copied["timeoutMs"];
  const contextValue = copied["context"] ?? { kind: "empty" };
  if (!isRecord(contextValue) || typeof contextValue["kind"] !== "string") {
    throw new RunbaError("invalid-request", "NSH host.params.context 不符合 Context");
  }
  const binding: RequestBinding = {
    requestId,
    instanceId,
    generation,
    context: contextValue as unknown as Context,
    ...(typeof pluginId === "string" ? { pluginId } : {}),
    ...(typeof commandId === "string" ? { commandId } : {}),
    ...(typeof locale === "string" ? { locale: locale as Locale } : {}),
    ...(typeof timeoutMs === "number" ? { timeoutMs } : {}),
  };
  return deepFreeze(binding);
}

/** 构造 NSH 桥：每次调用生成唯一 callId，严格核对回执关联后再解包/转换错误。 */
function createNshBridge(): HostBridge {
  const binding = readNshBinding();
  let callCounter = 0;
  return {
    kind: "nsh",
    request: binding,
    async call(method: HostMethod, args: Record<string, unknown>, options: HostCallOptions | undefined) {
      callCounter += 1;
      const callId = createCallId(callCounter);
      const envelope = {
        schemaVersion: 1,
        type: "host-call",
        callId,
        requestId: binding.requestId,
        instanceId: binding.instanceId,
        generation: binding.generation,
        method,
        args,
      };
      let raw: unknown;
      try {
        raw =
          options?.timeoutMs !== undefined
            ? await host.call("runba.host", envelope, { timeout: options.timeoutMs })
            : await host.call("runba.host", envelope);
      } catch (error) {
        throw mapHostRejection(error, method);
      }
      if (!isRecord(raw)) {
        throw new RunbaHostError("internal", "宿主回执必须是对象", { method });
      }
      if (raw["schemaVersion"] !== 1 || raw["type"] !== "host-call-result") {
        throw new RunbaHostError("internal", "宿主回执信封格式非法", { method });
      }
      if (
        raw["callId"] !== callId ||
        raw["requestId"] !== binding.requestId ||
        raw["instanceId"] !== binding.instanceId ||
        raw["generation"] !== binding.generation
      ) {
        throw new RunbaHostError("internal", "宿主回执关联字段与调用不一致", { method });
      }
      const status = raw["status"];
      if (status === "error") {
        const errorValue = raw["error"];
        if (!isRecord(errorValue)) {
          throw new RunbaHostError("internal", "宿主错误回执缺少 error 对象", { method });
        }
        const rawCode = errorValue["code"];
        const code = isErrorCode(rawCode) ? rawCode : "internal";
        const message = errorValue["message"];
        const retryable = errorValue["retryable"];
        throw new RunbaHostError(code, typeof message === "string" ? message : "宿主调用失败", {
          method,
          ...(typeof retryable === "boolean" ? { retryable } : {}),
        });
      }
      if (status !== "ok") {
        throw new RunbaHostError("internal", "宿主回执 status 非法", { method });
      }
      const result = raw["result"];
      if (!isRecord(result)) {
        throw new RunbaHostError("internal", "宿主成功回执缺少 result 对象", { method });
      }
      return result;
    },
    subscribe(listener: (event: Event) => void) {
      const handler = (payload: unknown): void => {
        if (!isRecord(payload)) return;
        const event = payload as unknown as Event;
        const checked = validateEventForInstance(event, binding.instanceId, binding.generation);
        if (!checked.ok) return;
        listener(checked.value);
      };
      const onResult = host.on("runba.event", handler);
      return () => {
        if (typeof onResult === "function") {
          try {
            onResult();
          } catch {
            // 宿主卸载后清理处理器可能已失效，这里忽略即可。
          }
          return;
        }
        if (typeof host.off === "function") {
          try {
            host.off("runba.event", handler);
          } catch {
            // 同上，忽略退订失败。
          }
        }
      };
    },
  };
}

/**
 * 创建绑定 NSH host 的 SDK。关联字段在创建时从 host.params 冻结读取；
 * 所有调用只走 host.call("runba.host", ...)，事件只通过 runba.event 接收。
 */
export function createSDK(options: NshSDKOptions = {}): RunbaSDK {
  const bridge = createNshBridge();
  return createSDKWithBridge(bridge, options);
}
