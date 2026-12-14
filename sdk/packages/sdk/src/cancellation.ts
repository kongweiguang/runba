// @author kongweiguang

//! 本地取消与请求作用域信号。QuickJS 没有定时器/AbortController 标准保证，
//! 因此使用纯 ECMAScript 实现同步通知令牌；宿主仍负责真实超时与杀进程边界。

import type { CancelReason } from "./contracts.js";
import { RunbaCancelledError } from "./errors.js";

export type CancelListener = (reason: CancelReason) => void;

/** 只读取消令牌：供宿主调用与异步步骤在边界处主动检查取消状态。 */
export class CancellationToken {
  private readonly owner: CancellationSource;

  /** 由 CancellationSource 创建；不另造令牌保证取消状态只有一个来源。 */
  /** 只允许由取消源创建，避免插件伪造一个永远不会取消的令牌。 */
  constructor(owner: CancellationSource) {
    this.owner = owner;
  }

  get aborted(): boolean {
    return this.owner.aborted;
  }

  get cancelled(): boolean {
    return this.owner.aborted;
  }

  get reason(): CancelReason | undefined {
    return this.owner.reason;
  }

  /** 已取消时抛出保留原因的标准异常；用于异步步骤之间快速退出。 */
  throwIfCancelled(): void {
    const reason = this.owner.reason;
    if (reason !== undefined) {
      throw new RunbaCancelledError(reason);
    }
  }

  /** 注册取消回调；若已取消立即同步回调一次并返回空清理函数。 */
  onCancel(listener: CancelListener): () => void {
    return this.owner.onCancel(listener);
  }
}

/** 取消源：幂等记录首次原因并通知监听者，后续重复取消不覆盖原因。 */
export class CancellationSource {
  private cancelledFlag = false;
  private cancelReason: CancelReason | undefined;
  private readonly listeners = new Set<CancelListener>();
  readonly token: CancellationToken;

  /** 每个取消源持有唯一令牌；监听集合在取消或释放后不接受新的延迟回调。 */
  constructor() {
    this.token = new CancellationToken(this);
  }

  get aborted(): boolean {
    return this.cancelledFlag;
  }

  get reason(): CancelReason | undefined {
    return this.cancelReason;
  }

  /** 取消并同步通知监听者；监听者异常被隔离，不影响其它清理回调。 */
  cancel(reason: CancelReason = "user"): boolean {
    if (this.cancelledFlag) return false;
    this.cancelledFlag = true;
    this.cancelReason = reason;
    const listeners = Array.from(this.listeners);
    this.listeners.clear();
    for (const listener of listeners) {
      try {
        listener(reason);
      } catch {
        // 取消清理不应因单个监听者失败而中断其它资源释放。
      }
    }
    return true;
  }

  /** 注册取消监听；已取消时立即同步回调，返回的清理函数幂等。 */
  onCancel(listener: CancelListener): () => void {
    if (this.cancelledFlag) {
      const reason = this.cancelReason ?? "user";
      try {
        listener(reason);
      } catch {
        // 同 cancel：隔离监听者异常。
      }
      return () => {};
    }
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** 释放监听集合，不允许再追加回调；不改变已取消状态。 */
  dispose(): void {
    this.listeners.clear();
  }
}

/** 创建取消源。 */
export function createCancellationSource(): CancellationSource {
  return new CancellationSource();
}

/** 包装 Promise：完成前后都检查取消，防止取消后仍把结果交给后续命令逻辑。 */
export async function awaitWithCancellation<T>(
  promise: Promise<T>,
  token: CancellationToken,
): Promise<T> {
  token.throwIfCancelled();
  const value = await promise;
  token.throwIfCancelled();
  return value;
}
