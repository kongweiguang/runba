// @author kongweiguang
// 内容组件：虚拟列表/网格、表格、树、图片、Markdown 与文件拖放区。
// 列表/网格复用 NSH 原生 List 的回收与虚拟化；表格复用 nsh/base DataTable 的双向虚拟化与键盘选择。
import {
  computed,
  effect,
  keymap,
  signal,
  Text,
  View,
  Image as NshImage,
  List as NshList,
  type JSX,
  type ListRef,
  type StyleProp,
  type ViewStyle,
} from "nsh";
import {
  DataTable,
  TextView,
  Tree,
  type DataTableClasses,
  type DataTableRef,
  type DataTableSelection,
  type DataTableSort,
  type MarkdownOptions,
  type TextViewClasses,
  type TextViewStyles,
  type TreeEntry,
  type TreeItem,
  type TreeRef,
} from "nsh/base";
import { EmptyState, ErrorState, LoadingState } from "./feedback";
import { Button } from "./primitives";
import {
  nextGridIndex,
  nextListIndex,
  readItemKey,
  type GridNavKey,
  type ListNavKey,
} from "./keyboard";
import { MUTED_TEXT, SURFACE, cn } from "./styles";

/** 列表/网格的错误输入：字符串或带标题/错误码/详情/重试文案的对象。 */
export type ErrorInput = string | ErrorInputObject;

/** 结构化错误信息。 */
export interface ErrorInputObject {
  title?: string;
  message: string;
  code?: string;
  details?: string;
  retryLabel?: string;
}

/**
 * 归一化错误输入。
 * 统一字符串与对象两种写法，供 List/Grid/Table 共用，避免每个组件重复解析错误展示字段。
 */
function normalizeError(error: ErrorInput | null | undefined): ErrorInputObject | null {
  if (error === null || error === undefined) return null;
  if (typeof error === "string") {
    return error.length > 0 ? { message: error } : null;
  }
  return error;
}

/** 列表/网格行渲染状态。 */
export interface ListRenderState {
  selected: boolean;
  index: number;
  key: string;
}

interface CollectionBaseProps<T> {
  items: readonly T[];
  renderItem: (item: T, index: number, state: ListRenderState) => JSX.Element;
  keyExtractor?: (item: T, index: number) => string;
  itemTestID?: (item: T, index: number) => string;
  selectedKey?: string | null;
  defaultSelectedKey?: string | null;
  onSelectedKeyChange?: (key: string | null, item: T | null, index: number) => void;
  onActivate?: (item: T, index: number, key: string) => void;
  /** 默认 true：按下条目同时选中并触发主操作；需要“仅选中”时设为 false。 */
  activateOnPress?: boolean;
  /** 默认 true：启用上下/主页/结束键导航；多列表场景可只保留主列表。 */
  keyboard?: boolean;
  loop?: boolean;
  /** 默认 false；启动器/命令面板设为 true 以默认选中首项。 */
  autoSelect?: boolean;
  estimatedItemSize?: number;
  header?: JSX.Element;
  footer?: JSX.Element;
  empty?: JSX.Element;
  emptyTitle?: string;
  emptyDescription?: string;
  emptyIcon?: string;
  emptyActionLabel?: string;
  onEmptyAction?: () => void;
  loading?: boolean;
  loadingLabel?: string;
  error?: ErrorInput | null;
  onRetry?: () => void;
  retryLabel?: string;
  refreshing?: boolean;
  onRefresh?: () => void;
  onLoadMore?: () => void;
  loadMoreThreshold?: number;
  initialScrollIndex?: number;
  itemClass?: string;
  contentClass?: string;
  class?: string;
  testID?: string;
  accessibilityLabel?: string;
  listRef?: (ref: ListRef) => void;
  scrollbar?: boolean;
  horizontal?: boolean;
}

/** 虚拟列表属性。 */
export interface ListProps<T> extends CollectionBaseProps<T> {}

/** 虚拟网格属性。 */
export interface GridProps<T> extends CollectionBaseProps<T> {
  /** 每行列数，默认 4；由 NSH 原生 List 的 numColumns 完成布局。 */
  columns?: number;
  /** 行列间距，默认 8。 */
  gap?: number;
}

/**
 * 共享的列表/网格实现。
 * 用同一套选择、按键、空态与错误恢复逻辑，减少 List 与 Grid 行为漂移；
 * `renderItem` 在响应式插入表达式中调用，NSH 的回收单元换数据或选中态变化时会重新求值。
 */
function renderCollection<T>(
  props: CollectionBaseProps<T>,
  layout: "list" | "grid",
  gridColumns: number | undefined,
  gridGap: number | undefined,
): JSX.Element {
  const internalKey = signal<string | null>(props.defaultSelectedKey ?? null);
  const selectedKey = computed(() =>
    props.selectedKey !== undefined ? props.selectedKey : internalKey(),
  );
  const columns = computed(() =>
    layout === "grid" ? Math.max(1, Math.floor(gridColumns ?? 4)) : 1,
  );
  const errorInfo = computed(() => normalizeError(props.error));
  let listNode: ListRef | undefined;

  /** 找到当前选中键在当前数据中的索引；数据替换或删除后返回 -1，防止误激活其他条目。 */
  const selectedIndexOf = (list: readonly T[]): number => {
    const key = selectedKey();
    if (key === null) return -1;
    for (let index = 0; index < list.length; index += 1) {
      const item = list[index];
      if (item !== undefined && readItemKey(item, index, props.keyExtractor) === key) {
        return index;
      }
    }
    return -1;
  };

  /** 提交选择：更新内部键、通知调用方并把条目滚入视口；不存在索引时不做任何事。 */
  const commitSelection = (list: readonly T[], index: number) => {
    if (index < 0 || index >= list.length) return;
    const item = list[index];
    if (item === undefined) return;
    const key = readItemKey(item, index, props.keyExtractor);
    if (props.selectedKey === undefined) internalKey.set(key);
    props.onSelectedKeyChange?.(key, item, index);
    listNode?.scrollToIndex({ index, animated: false });
  };

  // 自动选中仅在当前键找不到时触发；受控模式下仍调用回调让父级同步。
  effect(() => {
    if (props.autoSelect !== true) return;
    const list = props.items;
    if (list.length === 0) return;
    if (selectedIndexOf(list) >= 0) return;
    commitSelection(list, 0);
  });

  // 数据刷新导致选中键消失时清空选择并回报，防止回车误启动其他条目。
  effect(() => {
    const key = selectedKey();
    if (key === null) return;
    const list = props.items;
    if (selectedIndexOf(list) >= 0) return;
    if (props.selectedKey === undefined) internalKey.set(null);
    props.onSelectedKeyChange?.(null, null, -1);
  });

  // 键盘导航绑定跟随挂载/卸载自动清理；编辑输入框时 when:"notEditing" 把方向键和回车留给原生输入。
  effect(() => {
    if (props.keyboard === false) return;
    if (props.items.length === 0) return;
    const cols = columns();
    const isGrid = layout === "grid" && cols > 1;
    /** 处理一次方向键或 Home/End 并提交选择。 */
    const move = (key: GridNavKey) => {
      const list = props.items;
      if (list.length === 0) return;
      const current = selectedIndexOf(list);
      const next =
        isGrid
          ? nextGridIndex(current, list.length, cols, key, props.loop === true)
          : nextListIndex(
              current,
              list.length,
              key === "left" || key === "right" ? "down" : (key as ListNavKey),
              props.loop === true,
            );
      if (next !== current) commitSelection(list, next);
    };
    const bindings: Record<string, () => void> = {
      up: () => move("up"),
      down: () => move("down"),
      home: () => move("home"),
      end: () => move("end"),
      enter: () => {
        const list = props.items;
        const index = selectedIndexOf(list);
        if (index < 0) return;
        const item = list[index];
        if (item !== undefined) {
          props.onActivate?.(item, index, readItemKey(item, index, props.keyExtractor));
        }
      },
    };
    if (isGrid) {
      bindings.left = () => move("left");
      bindings.right = () => move("right");
    }
    return keymap.bind(bindings, { when: "notEditing" });
  });

  return (
    <View testID={props.testID} class={cn("flex-1 flex-col", props.class)}>
      <If
        when={errorInfo() !== null}
        else={
          <If
            when={props.loading === true && props.items.length === 0}
            else={
              <If
                when={props.items.length === 0}
                else={
                  <NshList
                    testID={props.testID ? `${props.testID}-list` : undefined}
                    each={props.items}
                    keyExtractor={(item, index) => readItemKey(item, index, props.keyExtractor)}
                    style={{ flex: 1 }}
                    estimatedItemSize={
                      props.estimatedItemSize ?? (layout === "grid" ? 104 : 56)
                    }
                    numColumns={columns()}
                    contentStyle={{ gap: layout === "grid" ? gridGap ?? 8 : 0 }}
                    header={props.header}
                    footer={props.footer}
                    initialScrollIndex={props.initialScrollIndex}
                    refreshing={props.refreshing}
                    onRefresh={props.onRefresh}
                    onLoadMore={props.onLoadMore}
                    loadMoreThreshold={props.loadMoreThreshold}
                    horizontal={props.horizontal}
                    scrollbar={props.scrollbar}
                    accessibilityLabel={props.accessibilityLabel}
                    ref={(node) => {
                      listNode = node;
                      props.listRef?.(node);
                    }}
                  >
                    {(item, index) => {
                      const key = computed(() => readItemKey(item(), index(), props.keyExtractor));
                      const selected = computed(() => key() === selectedKey());
                      return (
                        <View
                          testID={props.itemTestID ? props.itemTestID(item(), index()) : undefined}
                          accessibilityState={{ selected: selected() }}
                          class={cn(
                            "w-full rounded-(--radius)",
                            layout === "grid" ? "items-stretch" : "",
                            selected() ? "bg-accent" : "bg-transparent",
                            "hover:bg-accent/60",
                            props.itemClass,
                          )}
                          onPress={() => {
                            const current = item();
                            const currentIndex = index();
                            const currentKey = readItemKey(
                              current,
                              currentIndex,
                              props.keyExtractor,
                            );
                            if (props.selectedKey === undefined) internalKey.set(currentKey);
                            props.onSelectedKeyChange?.(currentKey, current, currentIndex);
                            if (props.activateOnPress !== false) {
                              props.onActivate?.(current, currentIndex, currentKey);
                            }
                          }}
                        >
                          {props.renderItem(item(), index(), {
                            selected: selected(),
                            index: index(),
                            key: key(),
                          })}
                        </View>
                      );
                    }}
                  </NshList>
                }
              >
                <If
                  when={props.empty !== undefined}
                  else={
                    <EmptyState
                      class="flex-1"
                      icon={props.emptyIcon}
                      title={props.emptyTitle ?? "暂无内容"}
                      description={props.emptyDescription}
                      actionLabel={props.emptyActionLabel}
                      onAction={props.onEmptyAction}
                    />
                  }
                >
                  <View class="flex-1">{props.empty}</View>
                </If>
              </If>
            }
          >
            <LoadingState
              class="flex-1"
              label={props.loadingLabel ?? "加载中…"}
              testID={props.testID ? `${props.testID}-loading` : undefined}
            />
          </If>
        }
      >
        <ErrorState
          class="flex-1"
          title={errorInfo()?.title}
          message={errorInfo()?.message}
          code={errorInfo()?.code}
          details={errorInfo()?.details}
          retryLabel={errorInfo()?.retryLabel ?? props.retryLabel}
          onRetry={props.onRetry}
        />
      </If>
    </View>
  );
}

/**
 * 虚拟列表。
 * 基于 NSH 原生 List 回收行，只挂载视口附近单元；选中按稳定键值保存，
 * 空态/加载/错误恢复与键盘激活统一处理，数据刷新后不会误启动已消失条目。
 */
export function List<T>(props: ListProps<T>): JSX.Element {
  return renderCollection(props, "list", 1, 0);
}

/** 虚拟列表的显式别名，便于按“虚拟列表”语义导入；与 List 同一实现。 */
export function VirtualList<T>(props: ListProps<T>): JSX.Element {
  return List(props);
}

/**
 * 虚拟网格。
 * 复用 NSH List 的 numColumns 做跨列虚拟化，并用二维方向键保持列位置；
 * 行单元由调用方绘制，外层只负责选中底色、点击与无障碍选中状态。
 */
export function Grid<T>(props: GridProps<T>): JSX.Element {
  return renderCollection(props, "grid", props.columns, props.gap);
}

/** 表格列定义。 */
export interface TableColumn<T> {
  key: string;
  title: string;
  width?: number;
  minWidth?: number;
  maxWidth?: number;
  align?: "start" | "center" | "end";
  grow?: number;
  sortable?: boolean;
  /** 自定义单元格；返回真实 NSH 元素（Badge/Button/Text 等）。 */
  render?: (row: T, index: number) => JSX.Element;
  /** 提供给复制/导出/默认文本的纯文本；未提供时按字段名从行对象读取。 */
  text?: (row: T, index: number) => string;
  cellClass?: string;
  headerClass?: string;
}

/** 表格属性。 */
export interface TableProps<T> {
  rows: readonly T[];
  columns: readonly TableColumn<T>[];
  rowKey?: (row: T, index: number) => string;
  selectedKey?: string | null;
  defaultSelectedKey?: string | null;
  onSelectedKeyChange?: (key: string | null, row: T | null, index: number) => void;
  onActivate?: (row: T, index: number, key: string) => void;
  activateOnPress?: boolean;
  loading?: boolean;
  loadingLabel?: string;
  error?: ErrorInput | null;
  onRetry?: () => void;
  retryLabel?: string;
  empty?: JSX.Element;
  emptyTitle?: string;
  emptyDescription?: string;
  emptyActionLabel?: string;
  onEmptyAction?: () => void;
  sort?: DataTableSort | null;
  onSortChange?: (sort: DataTableSort | null) => void;
  onLoadMore?: () => void;
  loadMoreThreshold?: number;
  hasMore?: boolean;
  height?: number;
  maxHeight?: number;
  dense?: boolean;
  striped?: boolean;
  resizableColumns?: boolean;
  movableColumns?: boolean;
  rowHeader?: boolean;
  tableRef?: (ref: DataTableRef) => void;
  testID?: string;
  class?: string;
  accessibilityLabel?: string;
}

/**
 * 从行对象提取某列文本。
 * 优先使用字符串/数字/布尔字段；对象与数组回退到 JSON 字符串且捕获异常，
 * 保证 DataTable 的排序/复制/导出文本列稳定且不会因单条坏数据中断渲染。
 */
function extractCellText<T>(row: T, key: string): string {
  if (row === null || typeof row !== "object") return "";
  const value = (row as Record<string, unknown>)[key];
  if (value === null || value === undefined) return "";
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  try {
    return JSON.stringify(value) ?? "";
  } catch {
    return "";
  }
}

/**
 * 数据表格。
 * 直接复用 nsh/base DataTable 的双向虚拟化、行选择、键盘导航与排序回调，
 * 外层补充受控键值选择、空/加载/错误重试与 Runba 主题类名；
 * 传给 DataTable 的 data 是各列文本的投影，原始行保留在 renderCell/回调中供自定义渲染使用。
 */
export function Table<T>(props: TableProps<T>): JSX.Element {
  const internalKey = signal<string | null>(props.defaultSelectedKey ?? null);
  const selectedKey = computed(() =>
    props.selectedKey !== undefined ? props.selectedKey : internalKey(),
  );
  const errorInfo = computed(() => normalizeError(props.error));

  /** 找到当前选中行索引；键值消失时返回 -1 以避免按索引误操作其他行。 */
  const selectedIndexOf = (): number => {
    const key = selectedKey();
    if (key === null) return -1;
    const rows = props.rows;
    for (let index = 0; index < rows.length; index += 1) {
      const row = rows[index];
      if (row !== undefined && readItemKey(row, index, props.rowKey) === key) return index;
    }
    return -1;
  };

  const tableColumns = computed(() =>
    props.columns.map((column) => ({
      key: column.key,
      title: column.title,
      width: column.width ?? 120,
      minWidth: column.minWidth,
      maxWidth: column.maxWidth,
      align: column.align ?? "start",
      grow: column.grow,
      sortable: column.sortable === true,
      cellClass: column.cellClass,
      headerClass: column.headerClass,
    })),
  );

  const tableData = computed(() =>
    props.rows.map((row, index) => {
      const record: Record<string, string> = {};
      for (const column of props.columns) {
        record[column.key] = column.text
          ? column.text(row, index)
          : extractCellText(row, column.key);
      }
      return record;
    }),
  );

  const selection = computed<DataTableSelection | null>(() => {
    const index = selectedIndexOf();
    return index >= 0 ? { row: index } : null;
  });

  const tableClasses: DataTableClasses = {
    root: "rounded-(--radius) border border-border bg-card overflow-hidden",
    header: "border-b border-border bg-muted/50",
    headerCell: "px-3 text-xs font-medium text-muted-foreground",
    cell: "px-3 text-sm text-foreground",
    row: "border-b border-border",
    rowOdd: "bg-muted/20",
    rowHover: "bg-accent/50",
    rowSelected: "bg-accent",
    empty: "p-4",
  };

  return (
    <View
      testID={props.testID}
      class={cn("flex-1 flex-col", props.class)}
      style={props.height !== undefined ? { height: props.height } : undefined}
    >
      <If
        when={errorInfo() !== null}
        else={
          <If
            when={props.loading === true && props.rows.length === 0}
            else={
              <If
                when={props.rows.length === 0}
                else={
                  <View
                    class="flex-1"
                    style={props.maxHeight !== undefined ? { maxHeight: props.maxHeight } : undefined}
                  >
                    <DataTable
                      ref={props.tableRef}
                      columns={tableColumns()}
                      data={tableData()}
                      rowHeight={props.dense === true ? 28 : 36}
                      fontSize={props.dense === true ? 12 : 14}
                      rowSelectable
                      columnSelectable={false}
                      cellSelectable={false}
                      resizableColumns={props.resizableColumns === true}
                      movableColumns={props.movableColumns === true}
                      rowHeader={props.rowHeader === true}
                      stripe={props.striped === true}
                      sort={props.sort}
                      selection={selection()}
                      loading={props.loading === true}
                      loadingView={
                        <LoadingState compact label={props.loadingLabel ?? "加载中…"} />
                      }
                      hasMore={props.hasMore === true}
                      onLoadMore={props.onLoadMore}
                      loadMoreThreshold={props.loadMoreThreshold}
                      accessibilityLabel={props.accessibilityLabel}
                      classes={tableClasses}
                      onSortChange={(event) => props.onSortChange?.(event.sort)}
                      onSelectionChange={(event) => {
                        const rowIndex = event.selection?.row ?? null;
                        if (rowIndex === null || rowIndex === undefined) {
                          if (props.selectedKey === undefined) internalKey.set(null);
                          props.onSelectedKeyChange?.(null, null, -1);
                          return;
                        }
                        const row = props.rows[rowIndex];
                        if (row === undefined) return;
                        const key = readItemKey(row, rowIndex, props.rowKey);
                        if (props.selectedKey === undefined) internalKey.set(key);
                        props.onSelectedKeyChange?.(key, row, rowIndex);
                      }}
                      onRowPress={(event) => {
                        if (props.activateOnPress === false) return;
                        const row = props.rows[event.row];
                        if (row === undefined) return;
                        const key = readItemKey(row, event.row, props.rowKey);
                        props.onActivate?.(row, event.row, key);
                      }}
                      onRowActivate={(event) => {
                        const row = props.rows[event.row];
                        if (row === undefined) return;
                        const key = readItemKey(row, event.row, props.rowKey);
                        props.onActivate?.(row, event.row, key);
                      }}
                      renderCell={(cell) => {
                        const column = props.columns[cell.column];
                        const row = props.rows[cell.row];
                        if (column?.render && row !== undefined) {
                          return column.render(row, cell.row);
                        }
                        return <Text class="text-sm text-foreground">{cell.text}</Text>;
                      }}
                      class="flex-1"
                    />
                  </View>
                }
              >
                <If
                  when={props.empty !== undefined}
                  else={
                    <EmptyState
                      class="flex-1"
                      title={props.emptyTitle ?? "暂无数据"}
                      description={props.emptyDescription}
                      actionLabel={props.emptyActionLabel}
                      onAction={props.onEmptyAction}
                    />
                  }
                >
                  <View class="flex-1">{props.empty}</View>
                </If>
              </If>
            }
          >
            <LoadingState
              class="flex-1"
              label={props.loadingLabel ?? "加载中…"}
              testID={props.testID ? `${props.testID}-loading` : undefined}
            />
          </If>
        }
      >
        <ErrorState
          class="flex-1"
          title={errorInfo()?.title}
          message={errorInfo()?.message}
          code={errorInfo()?.code}
          details={errorInfo()?.details}
          retryLabel={errorInfo()?.retryLabel ?? props.retryLabel}
          onRetry={props.onRetry}
        />
      </If>
    </View>
  );
}

/** 树视图属性：包装 nsh/base Tree 的虚拟化、展开/折叠、选中与 typeahead。 */
export interface TreeViewProps {
  items: readonly TreeItem[];
  expanded?: readonly string[] | null;
  defaultExpanded?: readonly string[];
  selected?: string | null;
  defaultSelected?: string | null;
  disabled?: boolean;
  reveal?: boolean;
  accessibilityLabel?: string;
  listClass?: string;
  itemClass?: string;
  renderItem?: (entry: TreeEntry) => JSX.Element;
  header?: JSX.Element;
  empty?: JSX.Element;
  class?: string;
  testID?: string;
  onExpandedChange?: (expanded: string[]) => void;
  onSelectedChange?: (selected: string) => void;
  onExpand?: (id: string) => void;
  onCollapse?: (id: string) => void;
  onAction?: (id: string) => void;
  treeRef?: (ref: TreeRef) => void;
}

/**
 * 树视图（JSON 树/层级条目）。
 * 不自行实现树节点，直接使用 nsh/base Tree 的虚拟化、键盘展开/折叠与无障碍层级；
 * 默认渲染器用缩进与折叠符提供可读层级，调用方可传 renderItem 完全自绘行内容。
 */
export function TreeView(props: TreeViewProps): JSX.Element {
  return (
    <Tree
      ref={props.treeRef}
      testID={props.testID}
      items={[...props.items]}
      expanded={props.expanded ? [...props.expanded] : undefined}
      defaultExpanded={props.defaultExpanded ? [...props.defaultExpanded] : undefined}
      selected={props.selected}
      defaultSelected={props.defaultSelected}
      disabled={props.disabled === true}
      reveal={props.reveal === true}
      accessibilityLabel={props.accessibilityLabel}
      class={cn("flex-1", props.class)}
      listClass={cn("gap-0.5", props.listClass)}
      itemClass={cn(
        "group rounded-[6px] py-1 selected:bg-accent focus:bg-accent disabled:opacity-50",
        props.itemClass,
      )}
      header={props.header}
      empty={
        props.empty ?? (
          <EmptyState compact title="暂无条目" description="没有可显示的层级数据" />
        )
      }
      renderItem={
        props.renderItem ??
        ((entry) => (
          <View
            class="flex-row items-center gap-1"
            style={{ paddingLeft: entry.depth * 14 + 6, paddingRight: 8 }}
          >
            <Text class="w-3 text-xs text-muted-foreground">
              {entry.folder ? "▸" : " "}
            </Text>
            <Text class="flex-1 text-sm text-foreground" style={{ numberOfLines: 1 }}>
              {entry.label}
            </Text>
          </View>
        ))
      }
      onExpandedChange={(event) => props.onExpandedChange?.(event.expanded)}
      onSelectedChange={(event) => props.onSelectedChange?.(event.selected)}
      onExpand={(event) => props.onExpand?.(event.id)}
      onCollapse={(event) => props.onCollapse?.(event.id)}
      onAction={(event) => props.onAction?.(event.id)}
    />
  );
}

/** 图片组件属性。 */
export interface ImageProps {
  src?: string;
  alt: string;
  width?: number | `${number}%`;
  height?: number | `${number}%`;
  aspectRatio?: number | `${number}/${number}` | `${number} / ${number}`;
  fit?: "contain" | "cover";
  radius?: "none" | "sm" | "md" | "lg" | "full";
  onPress?: () => void;
  onError?: (message: string) => void;
  loadingLabel?: string;
  errorLabel?: string;
  retryLabel?: string;
  testID?: string;
  class?: string;
  style?: StyleProp<ViewStyle>;
}

/**
 * 图片展示。
 * 复用 NSH 原生 Image 的加载与缓存能力，并补齐加载占位、失败提示与重试；
 * 失败时卸载 Image 节点，重试重新挂载即可从 src 重新请求，不伪造本地缓存键。
 */
export function Image(props: ImageProps): JSX.Element {
  const status = signal<"loading" | "loaded" | "error">("loading");
  const radiusClass =
    props.radius === "none"
      ? ""
      : props.radius === "sm"
        ? "rounded-[6px]"
        : props.radius === "lg"
          ? "rounded-[14px]"
          : props.radius === "full"
            ? "rounded-full"
            : "rounded-(--radius)";
  return (
    <View
      testID={props.testID}
      role={props.onPress ? "button" : "image"}
      accessibilityLabel={props.alt}
      onPress={props.onPress}
      class={cn(
        "relative overflow-hidden border border-border bg-muted",
        radiusClass,
        props.class,
      )}
      style={[
        {
          width: props.width,
          height: props.height,
          aspectRatio: props.aspectRatio,
        },
        props.style,
      ]}
    >
      <If when={props.src === undefined}>
        <View class="flex-1 items-center justify-center p-3">
          <Text class="text-center text-xs text-muted-foreground">{props.alt}</Text>
        </View>
      </If>
      <If when={props.src !== undefined && status() !== "error"}>
        <NshImage
          src={props.src}
          accessibilityLabel={props.alt}
          onLoadStart={() => status.set("loading")}
          onLoad={() => status.set("loaded")}
          onError={(event) => {
            status.set("error");
            props.onError?.(event.message);
          }}
          style={{
            width: "100%",
            height: "100%",
            objectFit: props.fit ?? "contain",
          }}
        />
      </If>
      <If when={props.src !== undefined && status() === "loading"}>
        <View
          style={{ position: "absolute", top: 0, left: 0, right: 0, bottom: 0 }}
          class="items-center justify-center bg-muted"
        >
          <Text class="text-xs text-muted-foreground animate-pulse">
            {props.loadingLabel ?? "加载中…"}
          </Text>
        </View>
      </If>
      <If when={props.src !== undefined && status() === "error"}>
        <View class="flex-1 items-center justify-center gap-1 p-3">
          <Text class="text-center text-xs text-destructive">
            {props.errorLabel ?? "图片加载失败"}
          </Text>
          <Text class="text-center text-[11px] text-muted-foreground" style={{ numberOfLines: 2 }}>
            {props.alt}
          </Text>
          <Button
            testID={props.testID ? `${props.testID}-retry` : undefined}
            size="sm"
            variant="secondary"
            onPress={() => {
              status.set("loading");
            }}
          >
            <Text>{props.retryLabel ?? "重试"}</Text>
          </Button>
        </View>
      </If>
    </View>
  );
}

/** Markdown 组件属性。 */
export interface MarkdownProps {
  markdown?: string | null;
  selectable?: boolean;
  links?: "report" | "open";
  onLinkPress?: (url: string) => void;
  options?: MarkdownOptions;
  classes?: TextViewClasses;
  styles?: TextViewStyles;
  emptyText?: string;
  class?: string;
  testID?: string;
  accessibilityLabel?: string;
}

/**
 * Markdown 渲染。
 * 使用 nsh/base TextView 的 CommonMark/GitHub 表格、任务列表与流式增量块能力；
 * 默认 links="report" 只回调不直接打开外链，避免绕过宿主用户确认。
 */
export function Markdown(props: MarkdownProps): JSX.Element {
  return (
    <View testID={props.testID} class={cn("flex-col", props.class)}>
      <If
        when={props.markdown !== undefined && props.markdown !== null && props.markdown !== ""}
        else={
          <Text class={cn("text-xs", MUTED_TEXT)}>{props.emptyText ?? "暂无内容"}</Text>
        }
      >
        <TextView
          markdown={props.markdown ?? ""}
          selectable={props.selectable !== false}
          links={props.links ?? "report"}
          options={props.options}
          classes={props.classes}
          styles={props.styles}
          accessibilityLabel={props.accessibilityLabel}
          onLinkPress={(event) => props.onLinkPress?.(event.url)}
        />
      </If>
    </View>
  );
}

/** 拖放文件载荷：结构对应 NSH onFileDrop 事件，保留 URI/链接/文件句柄三类来源。 */
export interface DroppedPayload {
  uris: string[];
  mimeTypes: string[];
  links: string[];
  files: {
    name: string;
    type: string;
    size: number;
    status: "read" | "tooLarge";
    file: File | null;
  }[];
}

/** 拖放区属性。 */
export interface DropZoneProps {
  onDrop: (payload: DroppedPayload) => void;
  title?: string;
  description?: string;
  actionLabel?: string;
  onAction?: () => void;
  acceptHint?: string;
  disabled?: boolean;
  compact?: boolean;
  testID?: string;
  class?: string;
}

/**
 * 文件拖放区。
 * 使用 NSH 原生 onFileDragEnter/Leave/Drop 事件，不读取或上传文件；
 * 真正读取文件字节/系统文件选择器由插件通过 @runba/sdk 的受控 files.* 能力完成，
 * 因此这里只把平台事件载荷交给调用方，并在需要时提供可点击的选择入口。
 */
export function DropZone(props: DropZoneProps): JSX.Element {
  const over = signal(false);
  return (
    <View
      testID={props.testID}
      class={cn(
        "items-center justify-center gap-1.5 rounded-(--radius) border border-dashed",
        props.compact === true ? "px-3 py-4" : "px-4 py-6",
        over() ? "border-primary bg-primary/10" : "border-border bg-muted/30",
        props.disabled === true ? "opacity-50" : "",
        props.class,
      )}
      onFileDragEnter={() => {
        if (props.disabled !== true) over.set(true);
      }}
      onFileDragLeave={() => over.set(false)}
      onFileDrop={(event) => {
        over.set(false);
        if (props.disabled === true) return;
        props.onDrop(event);
      }}
    >
      <Text class="text-sm font-medium text-foreground">
        {props.title ?? "拖入文件或链接到此处"}
      </Text>
      <If when={props.description !== undefined}>
        <Text class="text-center text-xs text-muted-foreground">{props.description}</Text>
      </If>
      <If when={props.acceptHint !== undefined}>
        <Text class="text-center text-[11px] text-muted-foreground">{props.acceptHint}</Text>
      </If>
      <If when={props.actionLabel !== undefined && props.onAction !== undefined}>
        <Button
          size="sm"
          variant="secondary"
          disabled={props.disabled === true}
          onPress={props.onAction}
        >
          <Text>{props.actionLabel}</Text>
        </Button>
      </If>
    </View>
  );
}

/** 供外部复用的卡片表面类，保持与 Detail/Form 相同的视觉基线。 */
export const CONTENT_SURFACE = SURFACE;
