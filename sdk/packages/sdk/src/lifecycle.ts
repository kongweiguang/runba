// @author kongweiguang

//! 生命周期状态机：active ↔ hidden → stopped。停止后关闭准入并通知清理，
//! 供 SDK 丢弃迟到结果、清理事件与拒绝旧回调，边界不依赖宿主 GC 时机。

import { RunbaError } from "./errors.js";

export type LifecycleState = "active" | "hidden" | "stopped";

export interface LifecycleSnapshot {
  readonly state: LifecycleState;
  readonly reason: string | undefined;
  readonly disposed: boolean;
}

export interface LifecycleControllerOptions {
  readonly state?: "active" | "hidden";
  readonly reason?: string;
}

/** 生命周期控制器；幂等停止并同步回调清理监听者。 */
export class LifecycleController {
  private currentState: LifecycleState;
  private stopReason: string | undefined;
  private readonly stopListeners = new Set<(reason: string | undefined) => void>();

  /** 初始状态可为 active 或 hidden；停止后只能通过停止回调做一次性清理。 */
  constructor(options: LifecycleControllerOptions = {}) {
    this.currentState = options.state ?? "active";
    if (options.reason !== undefined) {
      this.stopReason = options.reason;
    }
  }

  get state(): LifecycleState {
    return this.currentState;
  }

  get disposed(): boolean {
    return this.currentState === "stopped";
  }

  get stopped(): boolean {
    return this.currentState === "stopped";
  }

  get hidden(): boolean {
    return this.currentState === "hidden";
  }

  get active(): boolean {
    return this.currentState === "active";
  }

  get reason(): string | undefined {
    return this.stopReason;
  }

  /** 隐藏只切换可见状态，保留实例与订阅；已停止或已隐藏时返回 false。 */
  hide(): boolean {
    if (this.currentState !== "active") return false;
    this.currentState = "hidden";
    return true;
  }

  /** 重新显示被隐藏实例；已停止时拒绝复活。 */
  show(): boolean {
    if (this.currentState !== "hidden") return false;
    this.currentState = "active";
    return true;
  }

  /** 永久停止实例；首次停止同步通知监听者，重复调用幂等且返回 false。 */
  stop(reason?: string): boolean {
    if (this.currentState === "stopped") return false;
    this.currentState = "stopped";
    if (reason !== undefined) this.stopReason = reason;
    const listeners = Array.from(this.stopListeners);
    this.stopListeners.clear();
    for (const listener of listeners) {
      try {
        listener(this.stopReason);
      } catch {
        // 单个清理回调失败不能阻止其它订阅/资源清理。
      }
    }
    return true;
  }

  /** 停止的别名；供 SDK.dispose 复用同一状态机。 */
  dispose(reason = "disposed"): boolean {
    return this.stop(reason);
  }

  /** 在宿主调用或事件订阅前确认实例仍可用于工作；hidden 仍允许受控调用。 */
  assertLive(operation = "宿主调用"): void {
    if (this.currentState === "stopped") {
      const suffix = this.stopReason === undefined ? "" : `（${this.stopReason}）`;
      throw new RunbaError("unavailable", `SDK 已停止，无法执行${operation}${suffix}`);
    }
  }

  /** 注册停止回调；已停止时立即同步回调一次，返回幂等清理函数。 */
  onStop(listener: (reason: string | undefined) => void): () => void {
    if (this.currentState === "stopped") {
      try {
        listener(this.stopReason);
      } catch {
        // 隔离监听者异常。
      }
      return () => {};
    }
    this.stopListeners.add(listener);
    return () => {
      this.stopListeners.delete(listener);
    };
  }

  snapshot(): LifecycleSnapshot {
    return {
      state: this.currentState,
      reason: this.stopReason,
      disposed: this.currentState === "stopped",
    };
  }
}

/** 创建 lifecycle 控制器。 */
export function createLifecycle(options: LifecycleControllerOptions = {}): LifecycleController {
  return new LifecycleController(options);
}
