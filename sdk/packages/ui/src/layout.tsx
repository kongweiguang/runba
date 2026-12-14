// @author kongweiguang
// 页面、详情、表单与操作面板：覆盖计划第五节要求的布局组件，全部由 NSH View/Scroll 与 nsh/base 行为组件组合。
import { computed, Scroll, Text, View, type JSX } from "nsh";
import { Button, IconButton, Kbd } from "./primitives";
import { CopyButton } from "./tools";
import { FOCUS_RING, MUTED_TEXT, SURFACE, TITLE_TEXT, cn } from "./styles";

/** 页面外壳属性。 */
export interface PageProps {
  title?: string;
  subtitle?: string;
  eyebrow?: string;
  onBack?: () => void;
  backLabel?: string;
  headerActions?: JSX.Element;
  footer?: JSX.Element;
  children?: JSX.Element;
  /** 默认滚动正文；含虚拟列表或自管滚动区域时设为 false。 */
  scroll?: boolean;
  /** 正文内边距，默认 true；列表页面通常设为 false 让列表贴边。 */
  padded?: boolean;
  /** 在顶部叠加安全区 env 内边距；桌面嵌入默认关闭，移动/独立页面可开启。 */
  safeArea?: boolean;
  status?: string;
  busy?: boolean;
  /** 可选的正文最大宽度，避免宽屏下表单/详情被拉得过散。 */
  contentMaxWidth?: number;
  class?: string;
  contentClass?: string;
  testID?: string;
}

/**
 * 插件页面骨架。
 * 顶部固定标题与返回入口，正文默认进入真实 `Scroll`，保证内容超出工作区时只滚动正文区；
 * 需要原生虚拟列表时调用方传 `scroll={false}`，避免 List 陷入自身滚动容器失去视口高度。
 */
export function Page(props: PageProps) {
  return (
    <View
      testID={props.testID}
      class={cn(
        "flex-1 flex-col bg-background",
        props.safeArea ? "pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]" : "",
        props.class,
      )}
    >
      <If
        when={
          props.title !== undefined ||
          props.subtitle !== undefined ||
          props.eyebrow !== undefined ||
          props.onBack !== undefined ||
          props.headerActions !== undefined ||
          props.status !== undefined ||
          props.busy === true
        }
      >
        <View class="flex-row items-center gap-3 border-b border-border px-4 py-3">
          <If when={props.onBack !== undefined}>
            <IconButton
              icon="←"
              label={props.backLabel ?? "返回"}
              variant="ghost"
              size="sm"
              onPress={props.onBack}
            />
          </If>
          <View class="flex-1 gap-0.5">
            <If when={props.eyebrow !== undefined}>
              <Text class="text-[11px] font-medium text-muted-foreground">{props.eyebrow}</Text>
            </If>
            <If when={props.title !== undefined}>
              <Text class={TITLE_TEXT} style={{ numberOfLines: 1 }}>
                {props.title}
              </Text>
            </If>
            <If when={props.subtitle !== undefined}>
              <Text class={cn("text-xs", MUTED_TEXT)} style={{ numberOfLines: 2 }}>
                {props.subtitle}
              </Text>
            </If>
          </View>
          <If when={props.busy === true}>
            <Text class="text-xs text-muted-foreground animate-pulse">处理中…</Text>
          </If>
          <If when={props.status !== undefined}>
            <Text class="text-xs text-muted-foreground">{props.status}</Text>
          </If>
          {props.headerActions}
        </View>
      </If>
      <If
        when={props.scroll !== false}
        else={
          <View
            class={cn(
              "flex-1 overflow-hidden flex-col",
              props.padded ? "p-4 gap-4" : "",
              props.contentClass,
            )}
            style={
              props.contentMaxWidth !== undefined
                ? { width: "100%", maxWidth: props.contentMaxWidth, alignSelf: "center" }
                : undefined
            }
          >
            {props.children}
          </View>
        }
      >
        <Scroll
          class="flex-1"
          contentClass={cn(
            "grow",
            props.padded ? "p-4 gap-4" : "",
            props.contentMaxWidth !== undefined ? "items-stretch" : "",
          )}
        >
          <View
            class={cn(
              "flex-col",
              props.padded ? "" : "flex-1",
              props.contentMaxWidth !== undefined ? "w-full" : "flex-1",
            )}
            style={
              props.contentMaxWidth !== undefined
                ? { width: "100%", maxWidth: props.contentMaxWidth, alignSelf: "center" }
                : undefined
            }
          >
            {props.children}
          </View>
        </Scroll>
      </If>
      <If when={props.footer !== undefined}>
        <View class="border-t border-border px-4 py-3">{props.footer}</View>
      </If>
    </View>
  );
}

/** 表单字段包装属性。 */
export interface FormFieldProps {
  label: string;
  hint?: string;
  error?: string;
  required?: boolean;
  optional?: boolean;
  children?: JSX.Element;
  class?: string;
  testID?: string;
}

/**
 * 字段包装：标签、必填/可选标记、帮助与错误文案。
 * 错误出现时替代帮助文案并以 alert 角色暴露，避免读屏用户错过校验失败原因。
 */
export function FormField(props: FormFieldProps) {
  return (
    <View testID={props.testID} class={cn("flex-col gap-1.5", props.class)}>
      <View class="flex-row items-center gap-1.5">
        <Text class="text-xs font-medium text-foreground">{props.label}</Text>
        <If when={props.required === true}>
          <Text class="text-xs text-destructive">*</Text>
        </If>
        <If when={props.optional === true && props.required !== true}>
          <Text class="text-[11px] text-muted-foreground">可选</Text>
        </If>
      </View>
      {props.children}
      <If when={props.error !== undefined && props.error !== ""}>
        <Text role="alert" class="text-xs text-destructive">
          {props.error}
        </Text>
      </If>
      <If when={props.hint !== undefined && (props.error === undefined || props.error === "")}>
        <Text class="text-xs text-muted-foreground">{props.hint}</Text>
      </If>
    </View>
  );
}

/** 详情条目。 */
export interface DetailItem {
  id?: string;
  label: string;
  value?: string;
  /** 值为空时的替代展示，默认“—”。 */
  fallback?: string;
  mono?: boolean;
  copyable?: boolean;
  muted?: boolean;
  testID?: string;
}

/** 详情组件属性。 */
export interface DetailProps {
  title?: string;
  description?: string;
  items?: readonly DetailItem[];
  children?: JSX.Element;
  actions?: JSX.Element;
  /** 复制回调；只有提供它时 copyable 条目才展示复制按钮。 */
  onCopy?: (text: string) => void | Promise<void>;
  dense?: boolean;
  emptyTitle?: string;
  emptyDescription?: string;
  class?: string;
  testID?: string;
}

/**
 * 键值详情面板。
 * 采用上下堆叠而非窄列左右对齐，原因是 JSON 错误、路径与长文本在窄面板里需要完整换行显示；
 * 整体标记 selectable，用户可不经复制按钮直接选择部分文本。
 */
export function Detail(props: DetailProps) {
  const items = computed(() => props.items ?? []);
  return (
    <View testID={props.testID} class={cn(SURFACE, "p-4 gap-3", props.class)}>
      <If when={props.title !== undefined || props.description !== undefined || props.actions !== undefined}>
        <View class="flex-row items-start justify-between gap-3">
          <View class="flex-1 gap-1">
            <If when={props.title !== undefined}>
              <Text class={TITLE_TEXT}>{props.title}</Text>
            </If>
            <If when={props.description !== undefined}>
              <Text class={cn("text-xs", MUTED_TEXT)}>{props.description}</Text>
            </If>
          </View>
          {props.actions}
        </View>
      </If>
      <If when={items().length > 0}>
        <View selectable class="flex-col gap-2">
          <Each of={items()} key="index">
            {(item) => (
              <View testID={item().id ? `detail-${item().id}` : item().testID} class="flex-col gap-0.5">
                <Text class="text-[11px] font-medium text-muted-foreground">{item().label}</Text>
                <View class="flex-row items-start gap-2">
                  <Text
                    class={cn(
                      "flex-1 text-sm text-foreground",
                      item().mono ? "font-mono text-xs" : "",
                      item().muted ? "text-muted-foreground" : "",
                      props.dense ? "text-xs" : "",
                    )}
                  >
                    {item().value !== undefined && item().value !== ""
                      ? item().value
                      : item().fallback ?? "—"}
                  </Text>
                  <If
                    when={
                      item().copyable === true &&
                      props.onCopy !== undefined &&
                      item().value !== undefined &&
                      item().value !== ""
                    }
                  >
                    <If when={props.onCopy !== undefined}>
                      <CopyButton
                        testID={
                          item().id !== undefined
                            ? `detail-${item().id}-copy`
                            : item().testID !== undefined
                              ? `${item().testID}-copy`
                              : undefined
                        }
                        text={item().value ?? ""}
                        onCopy={props.onCopy!}
                        size="sm"
                        variant="ghost"
                        label="复制"
                      />
                    </If>
                  </If>
                </View>
              </View>
            )}
          </Each>
        </View>
      </If>
      <If when={items().length === 0 && props.children === undefined}>
        <View class="items-center justify-center gap-1 py-4">
          <Text class="text-sm text-muted-foreground">{props.emptyTitle ?? "暂无详情"}</Text>
          <If when={props.emptyDescription !== undefined}>
            <Text class="text-xs text-muted-foreground">{props.emptyDescription}</Text>
          </If>
        </View>
      </If>
      {props.children}
    </View>
  );
}

/** 表单容器属性。 */
export interface FormProps {
  title?: string;
  description?: string;
  children?: JSX.Element;
  onSubmit?: () => void;
  submitLabel?: string;
  busy?: boolean;
  submitDisabled?: boolean;
  onReset?: () => void;
  resetLabel?: string;
  error?: string | null;
  status?: string | null;
  actions?: JSX.Element;
  class?: string;
  testID?: string;
}

/**
 * 表单容器。
 * 只提供布局、提交/重置与可见错误汇总，不替插件做校验；
 * 显式 onSubmit 让表单可由按钮或回车触发，错误原因就地展示并带 alert 语义。
 */
export function Form(props: FormProps) {
  return (
    <View testID={props.testID} class={cn(SURFACE, "p-4 gap-4", props.class)}>
      <If when={props.title !== undefined || props.description !== undefined}>
        <View class="flex-col gap-1">
          <If when={props.title !== undefined}>
            <Text class={TITLE_TEXT}>{props.title}</Text>
          </If>
          <If when={props.description !== undefined}>
            <Text class={cn("text-xs", MUTED_TEXT)}>{props.description}</Text>
          </If>
        </View>
      </If>
      <View class="flex-col gap-3">{props.children}</View>
      <If when={props.error !== undefined && props.error !== null && props.error !== ""}>
        <View class="rounded-[6px] border border-destructive/40 bg-destructive/10 px-3 py-2">
          <Text role="alert" class="text-xs text-destructive">
            {props.error}
          </Text>
        </View>
      </If>
      <If when={props.status !== undefined && props.status !== null && props.status !== ""}>
        <Text class="text-xs text-muted-foreground">{props.status}</Text>
      </If>
      <If
        when={
          props.actions !== undefined ||
          props.onSubmit !== undefined ||
          props.onReset !== undefined
        }
      >
        <If
          when={props.actions !== undefined}
          else={
            <View class="flex-row items-center justify-end gap-2">
              <If when={props.onReset !== undefined}>
                <Button
                  variant="secondary"
                  onPress={props.onReset}
                  disabled={props.busy === true}
                >
                  <Text>{props.resetLabel ?? "重置"}</Text>
                </Button>
              </If>
              <If when={props.onSubmit !== undefined}>
                <Button
                  variant="primary"
                  loading={props.busy === true}
                  disabled={props.submitDisabled === true}
                  onPress={props.onSubmit}
                >
                  <Text>{props.submitLabel ?? "应用"}</Text>
                </Button>
              </If>
            </View>
          }
        >
          {props.actions}
        </If>
      </If>
    </View>
  );
}

/** 操作面板的一项操作。 */
export interface ActionItem {
  id: string;
  label: string;
  kind?: "primary" | "secondary" | "outline" | "ghost" | "danger";
  disabled?: boolean;
  busy?: boolean;
  shortcut?: string;
  icon?: string;
  testID?: string;
  /** 可选的单项回调；与面板级 onAction 同时存在时两者都会收到调用。 */
  onPress?: () => void;
}

/** 操作面板属性。 */
export interface ActionPanelProps {
  title?: string;
  description?: string;
  children?: JSX.Element;
  actions: readonly ActionItem[];
  onAction?: (action: ActionItem) => void;
  busyId?: string | null;
  disabled?: boolean;
  align?: "start" | "center" | "end" | "stretch";
  compact?: boolean;
  class?: string;
  testID?: string;
}

/**
 * 操作面板：标题/说明 + 可选内容 + 一排真实按钮。
 * 用于工具栏、表单底部与工具主操作区；主操作只由一个 primary 按钮突出，
 * 忙碌态按 action id 或单按钮 busy 控制，避免并发执行破坏工具状态。
 */
export function ActionPanel(props: ActionPanelProps) {
  return (
    <View testID={props.testID} class={cn(SURFACE, "p-4 gap-3", props.class)}>
      <If when={props.title !== undefined || props.description !== undefined}>
        <View class="flex-col gap-1">
          <If when={props.title !== undefined}>
            <Text class={TITLE_TEXT}>{props.title}</Text>
          </If>
          <If when={props.description !== undefined}>
            <Text class={cn("text-xs", MUTED_TEXT)}>{props.description}</Text>
          </If>
        </View>
      </If>
      {props.children}
      <View
        class={cn(
          "flex-row flex-wrap items-center gap-2",
          props.align === "center"
            ? "justify-center"
            : props.align === "end"
              ? "justify-end"
              : props.align === "stretch"
                ? "stretch"
                : "justify-start",
          props.compact ? "gap-1.5" : "",
        )}
      >
        <Each of={props.actions} key={(action) => action.id}>
          {(action) => (
            <Button
              testID={action().testID ?? `action-${action().id}`}
              variant={action().kind ?? "secondary"}
              size={props.compact === true ? "sm" : "md"}
              block={props.align === "stretch"}
              disabled={props.disabled === true || action().disabled === true}
              loading={action().busy === true || props.busyId === action().id}
              onPress={() => {
                props.onAction?.(action());
                action().onPress?.();
              }}
              class={FOCUS_RING}
            >
              <View class="flex-row items-center gap-1.5">
                <If when={action().icon !== undefined}>
                  <Text>{action().icon}</Text>
                </If>
                <Text>{action().label}</Text>
                <If when={action().shortcut !== undefined}>
                  <Kbd label={action().shortcut} />
                </If>
              </View>
            </Button>
          )}
        </Each>
      </View>
    </View>
  );
}
