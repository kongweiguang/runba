// @author kongweiguang

//! 仅用于让本包在缺少 nsh 类型包时完成类型检查；运行时 nsh 子入口
//! 从真实 nsh 模块导入 host，本声明不进入公开类型导出。

declare module "nsh" {
  export interface NshHostCallOptions {
    readonly timeout?: number;
  }

  export interface NshHost {
    readonly params: Record<string, unknown>;
    call(name: string, payload?: unknown, options?: NshHostCallOptions): Promise<unknown>;
    on(name: string, listener: (payload: unknown) => void): (() => void) | void;
    off?(name: string, listener: (payload: unknown) => void): void;
  }

  export const host: NshHost;
}
