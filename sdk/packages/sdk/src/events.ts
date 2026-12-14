// @author kongweiguang

//! 事件分发中心：只接收宿主已经过实例/代次校验的最小通知；
//! 懒挂接桥订阅，所有监听器按种类过滤并在生命周期停止后全部丢弃。

import { validateEventForInstance } from "./contracts.js";
import type { Event, Uuid } from "./contracts.js";
import { RunbaError } from "./errors.js";
import type { HostBridge } from "./host.js";
import type { LifecycleController } from "./lifecycle.js";
import { isRecord } from "./utils.js";

export type ThemeChangedEvent = Extract<Event, { kind: "theme.changed" }>;
export type ClipboardChangedEvent = Extract<Event, { kind: "clipboard.changed" }>;
export type EventListener = (event: Event) => void;
export type ThemeListener = (event: ThemeChangedEvent) => void;
export type ClipboardListener = (event: ClipboardChangedEvent) => void;

export interface EventHub {
  on(listener: EventListener): () => void;
  on(kind: "theme.changed", listener: ThemeListener): () => void;
  on(kind: "clipboard.changed", listener: ClipboardListener): () => void;
  onTheme(listener: ThemeListener): () => void;
  onClipboard(listener: ClipboardListener): () => void;
  dispose(): void;
}

export interface EventHubOptions {
  readonly bridge: HostBridge;
  readonly lifecycle: LifecycleController;
  readonly instanceId?: Uuid;
  readonly generation?: number;
}

/** 创建事件中心；只对仍存活的实例分发，旧代次事件由桥和此处双重过滤。 */
export function createEventHub(options: EventHubOptions): EventHub {
  const all = new Set<EventListener>();
  const themes = new Set<ThemeListener>();
  const clipboards = new Set<ClipboardListener>();
  let detach: (() => void) | undefined;
  let disposed = false;

  /** 判断是否还有任意事件监听者，用于决定是否保留宿主订阅。 */
  const hasListeners = (): boolean => all.size + themes.size + clipboards.size > 0;

  /** 监听者清空时释放桥订阅，避免长期持有宿主事件通道。 */
  const detachIfIdle = (): void => {
    if (hasListeners() || detach === undefined) return;
    const current = detach;
    detach = undefined;
    try {
      current();
    } catch {
      // 桥退订失败不应影响本地清理状态。
    }
  };

  /** 分发前校验实例/代次并隔离单个监听器异常，保证旧事件不会打扰新实例。 */
  const dispatch = (candidate: unknown): void => {
    if (disposed || options.lifecycle.disposed) return;
    if (!isRecord(candidate)) return;
    let event = candidate as unknown as Event;
    if (options.instanceId !== undefined && options.generation !== undefined) {
      const checked = validateEventForInstance(event, options.instanceId, options.generation);
      if (!checked.ok) return;
      event = checked.value;
    }
    for (const listener of Array.from(all)) {
      try {
        listener(event);
      } catch {
        // 单个插件监听器错误不能中断其它监听器或宿主事件回调。
      }
    }
    if (event.kind === "theme.changed") {
      for (const listener of Array.from(themes)) {
        try {
          listener(event);
        } catch {
          // 同上，事件通知是尽力而为。
        }
      }
    } else if (event.kind === "clipboard.changed") {
      for (const listener of Array.from(clipboards)) {
        try {
          listener(event);
        } catch {
          // 同上。
        }
      }
    }
  };

  /** 首次监听时懒挂接 runba.event，脚本等无事件通道的桥在此明确拒绝。 */
  const ensureAttached = (): void => {
    if (disposed) {
      throw new RunbaError("unavailable", "事件中心已停止");
    }
    options.lifecycle.assertLive("订阅事件");
    if (detach !== undefined) return;
    if (options.bridge.subscribe === undefined) {
      throw new RunbaError("unsupported", "当前运行时没有宿主事件通道");
    }
    detach = options.bridge.subscribe((event) => dispatch(event));
  };

  /** 统一处理订阅挂接、幂等退订与空闲解绑，避免各监听器重复管理桥生命周期。 */
  const add = (listener: () => void, remove: () => void): (() => void) => {
    ensureAttached();
    listener();
    let active = true;
    return () => {
      if (!active) return;
      active = false;
      remove();
      detachIfIdle();
    };
  };

  /** 重载 on：函数参数监听全部事件，字符串参数按种类分流并保持同一退订语义。 */
  const on = ((
    kindOrListener: "theme.changed" | "clipboard.changed" | EventListener,
    maybeListener?: ThemeListener | ClipboardListener,
  ): (() => void) => {
    if (typeof kindOrListener === "function") {
      const listener = kindOrListener;
      return add(
        () => all.add(listener),
        () => all.delete(listener),
      );
    }
    const kind = kindOrListener;
    if (typeof maybeListener !== "function") {
      throw new RunbaError("invalid-request", "事件监听器必须是函数");
    }
    if (kind === "theme.changed") {
      const listener = maybeListener as ThemeListener;
      return add(
        () => themes.add(listener),
        () => themes.delete(listener),
      );
    }
    if (kind === "clipboard.changed") {
      const listener = maybeListener as ClipboardListener;
      return add(
        () => clipboards.add(listener),
        () => clipboards.delete(listener),
      );
    }
    throw new RunbaError("invalid-request", "未知事件种类");
  }) as EventHub["on"];

  /** 销毁全部监听并解绑桥；之后再加监听会被 ensureAttached 拒绝。 */
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    all.clear();
    themes.clear();
    clipboards.clear();
    const current = detach;
    detach = undefined;
    if (current !== undefined) {
      try {
        current();
      } catch {
        // 忽略宿主退订错误。
      }
    }
  };

  return {
    on,
    onTheme(listener) {
      return on("theme.changed", listener);
    },
    onClipboard(listener) {
      return on("clipboard.changed", listener);
    },
    dispose,
  };
}
