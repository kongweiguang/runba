// @author kongweiguang

//! 包内共用的纯 ECMAScript 小工具，避免依赖 DOM/Node 内建模块。
//! 只使用 QuickJS 提供的标准对象与语法，保证脚本运行时可加载。

/** 判断值是否为非数组普通对象；宿主信封和参数解析都依赖这一判断。 */
export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** 使用调用方自有属性检查而不是 Object.hasOwn，兼容较早的 QuickJS 内建集合。 */
export function hasOwn(record: object, key: string): boolean {
  return Object.prototype.hasOwnProperty.call(record, key);
}

/** JSON 值深拷贝：复制请求/上下文/句柄，避免插件修改影响 SDK 冻结的关联与权限依据。 */
export function cloneJson<T>(value: T): T {
  if (value === null || typeof value !== "object") {
    return value;
  }
  return JSON.parse(JSON.stringify(value)) as T;
}

/** 递归冻结 JSON 结构；用于不可变关联、上下文和绑定，防止回调篡改实例代次。 */
export function deepFreeze<T>(value: T): T {
  if (value === null || typeof value !== "object") {
    return value;
  }
  const seen = new WeakSet<object>();
  const freeze = (node: unknown): void => {
    if (node === null || typeof node !== "object" || seen.has(node)) {
      return;
    }
    seen.add(node);
    if (Array.isArray(node)) {
      for (const item of node) freeze(item);
    } else {
      for (const key of Object.keys(node as Record<string, unknown>)) {
        freeze((node as Record<string, unknown>)[key]);
      }
    }
    Object.freeze(node);
  };
  freeze(value);
  return value;
}
