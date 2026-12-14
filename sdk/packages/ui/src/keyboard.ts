// @author kongweiguang
// 键盘导航与列表键值的纯函数，供 List/Grid/Table 复用，也便于插件测试和组合自定义控件。

/** 一维列表与表格支持的方向键。 */
export type ListNavKey = "up" | "down" | "home" | "end";
/** 二维网格支持的方向键。 */
export type GridNavKey = ListNavKey | "left" | "right";

/**
 * 计算一维列表的下一选中索引。
 * 不自动回绕是为了避免长列表在边界处突然跳转导致误操作；
 * 需要回绕的调用方显式传 `loop=true`，`Home/End` 始终定位首尾。
 */
export function nextListIndex(
  current: number,
  count: number,
  key: ListNavKey,
  loop = false,
): number {
  if (count <= 0) return -1;
  if (key === "home") return 0;
  if (key === "end") return count - 1;
  if (current < 0 || current >= count) {
    return key === "up" ? count - 1 : 0;
  }
  if (key === "up") {
    if (current > 0) return current - 1;
    return loop ? count - 1 : current;
  }
  if (current < count - 1) return current + 1;
  return loop ? 0 : current;
}

/**
 * 计算二维网格的下一选中索引。
 * 上下移动保持所在列，末行不足时落到最后一个有效格，符合启动器网格“跨组尽量保持列”的约定；
 * 左右在行边界默认不跨行（避免方向键横跳），回绕仅在 `loop=true` 且处于整行边界时生效。
 */
export function nextGridIndex(
  current: number,
  count: number,
  columns: number,
  key: GridNavKey,
  loop = false,
): number {
  if (count <= 0) return -1;
  const cols = Math.max(1, Math.floor(columns));
  if (key === "home") return 0;
  if (key === "end") return count - 1;
  let index = current;
  if (index < 0 || index >= count) {
    if (key === "up" || key === "left") {
      index = count - 1;
    } else {
      index = 0;
    }
    if (key === "up" || key === "down" || key === "left" || key === "right") return index;
    return index;
  }
  const row = Math.floor(index / cols);
  const col = index % cols;
  const lastRow = Math.floor((count - 1) / cols);
  switch (key) {
    case "left": {
      if (col > 0) return index - 1;
      return loop ? count - 1 : index;
    }
    case "right": {
      if (col < cols - 1 && index + 1 < count) return index + 1;
      return loop ? 0 : index;
    }
    case "up": {
      if (row <= 0) return loop ? count - 1 : index;
      const target = (row - 1) * cols + col;
      return target < count ? target : count - 1;
    }
    case "down": {
      if (row >= lastRow) return loop ? 0 : index;
      const target = (row + 1) * cols + col;
      return target < count ? target : count - 1;
    }
    default:
      return index;
  }
}

/**
 * 把任意键值读成稳定字符串。
 * 行组件在回收时会换数据，优先使用 `keyExtractor`，其次对象的 `id`/`key`，
 * 最后退回索引，保证未显式提供提取器时也有确定键值（仅索引键在重排时不稳定）。
 */
export function readItemKey<T>(
  item: T,
  index: number,
  keyExtractor?: (item: T, index: number) => string,
): string {
  if (keyExtractor) {
    try {
      return String(keyExtractor(item, index));
    } catch {
      return String(index);
    }
  }
  if (item !== null && typeof item === "object") {
    const record = item as { id?: unknown; key?: unknown };
    if (typeof record.id === "string" || typeof record.id === "number") return String(record.id);
    if (typeof record.key === "string" || typeof record.key === "number") return String(record.key);
  }
  return String(index);
}
