// @author kongweiguang
// 基础视觉与交互原语：全部基于 NSH View/Text 与 nsh/base Button，保持行为与无障碍语义由原生组件负责。
import {
  computed,
  Text,
  View,
  type JSX,
  type StyleProp,
  type TextStyle,
  type ViewStyle,
} from "nsh";
import { Button as BaseButton, type ButtonProps as BaseButtonProps } from "nsh/base";
import {
  BADGE_TONES,
  BUTTON_SIZES,
  BUTTON_VARIANTS,
  FOCUS_RING,
  HIGHLIGHT_COLOR,
  MUTED_TEXT,
  SURFACE,
  TITLE_TEXT,
  cn,
} from "./styles";

/** 按钮视觉变体；不改变 nsh/base Button 的按压与键盘行为。 */
export type ButtonVariant = "primary" | "secondary" | "outline" | "ghost" | "danger";
/** 按钮尺寸；`icon` 仅用于方形图标按钮。 */
export type ButtonSize = "sm" | "md" | "lg" | "icon";

/** Runba 按钮属性：在原生 Button 行为之上只增加样式变体与忙碌禁用保护。 */
export interface ButtonProps extends Omit<BaseButtonProps, "class" | "style" | "children"> {
  variant?: ButtonVariant;
  size?: ButtonSize;
  /** 忙碌时显示提示并阻止重复点击，避免插件异步动作被连续触发。 */
  loading?: boolean;
  /** 让按钮在纵向容器里占满可用宽度。 */
  block?: boolean;
  label?: string;
  children?: JSX.Element;
  class?: string;
  style?: StyleProp<ViewStyle>;
}

/**
 * 计算按钮类名。
 * 独立成纯函数并在 JSX 中以表达式调用，让 NSH 编译器把它包成响应式绑定，
 * 同时保持类名字面量完整以便 `nsh build` 静态扫描。
 */
function resolveButtonClass(props: ButtonProps): string {
  const size = props.size ?? "md";
  const variant = props.variant ?? "primary";
  return cn(
    "flex-row items-center justify-center rounded-(--radius) font-medium",
    props.block ? "w-full" : "",
    BUTTON_SIZES[size],
    BUTTON_VARIANTS[variant],
    FOCUS_RING,
    "disabled:opacity-50",
    props.class,
  );
}

/**
 * 统一按钮封装。
 * 复用 `nsh/base` 的 Button 以保留焦点、键盘激活、selected/busy 语义和读屏角色；
 * `loading` 额外置 disabled，原因是原生 busy 仍允许按压，工具插件往往需要防重复提交。
 */
export function Button(props: ButtonProps) {
  return (
    <BaseButton
      testID={props.testID}
      disabled={props.loading === true ? true : props.disabled}
      selected={props.selected}
      busy={props.loading === true ? true : props.busy}
      expanded={props.expanded}
      hasPopup={props.hasPopup}
      accessibilityLabel={props.accessibilityLabel}
      accessibilityHint={props.accessibilityHint}
      role={props.role}
      hitSlop={props.hitSlop}
      focusable={props.focusable}
      onPress={props.onPress}
      onPressDown={props.onPressDown}
      onPressUp={props.onPressUp}
      class={resolveButtonClass(props)}
      style={props.style}
      selectedStyle={props.selectedStyle}
      disabledStyle={props.disabledStyle}
    >
      <If when={props.loading === true}>
        <Text class={props.size === "sm" ? "text-[10px] animate-pulse" : "text-xs animate-pulse"}>
          …
        </Text>
      </If>
      {props.children ?? (props.label !== undefined ? <Text>{props.label}</Text> : null)}
    </BaseButton>
  );
}

/** 图标按钮属性：强制提供读屏名称，避免工具条图标按钮对辅助技术不可见。 */
export interface IconButtonProps extends Omit<ButtonProps, "children" | "label" | "size"> {
  icon: string;
  label: string;
  size?: "sm" | "md" | "lg";
}

/**
 * 方形图标按钮。
 * 复用 Button 并强制使用 accessibilityLabel，原因是没有文字子节点的图标必须向读屏说明动作。
 */
export function IconButton(props: IconButtonProps) {
  return (
    <Button
      {...props}
      size="icon"
      accessibilityLabel={props.label}
      class={cn(
        props.size === "sm" ? "size-6" : props.size === "lg" ? "size-10" : "size-8",
        props.class,
      )}
    >
      <Text class={props.size === "sm" ? "text-xs" : props.size === "lg" ? "text-lg" : "text-sm"}>
        {props.icon}
      </Text>
    </Button>
  );
}

/** 徽标语气。 */
export type BadgeTone = "neutral" | "primary" | "success" | "warning" | "danger";

/** 徽标属性。 */
export interface BadgeProps {
  label?: string;
  children?: JSX.Element;
  tone?: BadgeTone;
  class?: string;
  testID?: string;
}

/**
 * 状态徽标。
 * 用 View+Text 而不是浏览器 span，保证在主窗口、终端和 Web 后端都由 NSH 绘制；
 * 语气映射到完整类名字面量，避免运行时拼接类名导致构建器漏扫。
 */
export function Badge(props: BadgeProps) {
  return (
    <View
      testID={props.testID}
      class={cn(
        "self-start rounded-full px-2 py-0.5",
        BADGE_TONES[props.tone ?? "neutral"],
        props.class,
      )}
    >
      {props.children ?? <Text class="text-[11px] font-medium">{props.label ?? ""}</Text>}
    </View>
  );
}

/** 卡片容器属性。 */
export interface CardProps {
  title?: string;
  description?: string;
  actions?: JSX.Element;
  children?: JSX.Element;
  padding?: "none" | "sm" | "md";
  class?: string;
  testID?: string;
}

/**
 * 通用表面卡片。
 * 统一圆角、边框与内边距，避免各插件重复拼样式；内容保持调用方提供的真实 NSH 子树。
 */
export function Card(props: CardProps) {
  return (
    <View
      testID={props.testID}
      class={cn(
        SURFACE,
        props.padding === "none" ? "" : props.padding === "sm" ? "p-3" : "p-4",
        props.title !== undefined ||
          props.description !== undefined ||
          props.actions !== undefined
          ? "gap-3"
          : "",
        props.class,
      )}
    >
      <If
        when={
          props.title !== undefined ||
          props.description !== undefined ||
          props.actions !== undefined
        }
      >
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
      {props.children}
    </View>
  );
}

/** 快捷键提示属性。 */
export interface KbdProps {
  label?: string;
  children?: JSX.Element;
  class?: string;
  testID?: string;
}

/**
 * 快捷键/键帽提示。
 * 用边框与等宽字体呈现按键，仅供视觉提示，不注册按键本身，避免与真实 keymap 冲突。
 */
export function Kbd(props: KbdProps) {
  return (
    <View
      testID={props.testID}
      class={cn(
        "rounded-[5px] border border-border bg-muted px-1.5 py-0.5 items-center justify-center",
        props.class,
      )}
    >
      {props.children ?? (
        <Text class="text-[10px] font-mono text-muted-foreground">{props.label ?? ""}</Text>
      )}
    </View>
  );
}

/** 命中高亮区间：UTF-16 偏移，与 NSH 文本选择和宿主命中位置口径一致。 */
export interface TextRange {
  start: number;
  end: number;
}

/** 高亮文本属性。 */
export interface HighlightTextProps {
  text: string;
  ranges?: readonly TextRange[];
  numberOfLines?: number;
  class?: string;
  style?: StyleProp<TextStyle>;
  testID?: string;
}

interface TextSegment {
  text: string;
  highlight: boolean;
}

/**
 * 把命中区间切成有序片段。
 * 先裁剪、排序并合并重叠区间，避免宿主返回乱序或重叠命中时重复切分；
 * 越界区间会被忽略，保证来自搜索结果的不可信偏移不会切坏文本。
 */
function splitHighlightSegments(text: string, ranges: readonly TextRange[] | undefined): TextSegment[] {
  if (!ranges || ranges.length === 0 || text.length === 0) {
    return [{ text, highlight: false }];
  }
  const normalized: TextRange[] = [];
  for (const range of ranges) {
    const start = Math.max(0, Math.min(text.length, Math.floor(range.start)));
    const end = Math.max(0, Math.min(text.length, Math.floor(range.end)));
    if (end > start) normalized.push({ start, end });
  }
  if (normalized.length === 0) return [{ text, highlight: false }];
  normalized.sort((a, b) => a.start - b.start || a.end - b.end);
  const merged: TextRange[] = [];
  for (const next of normalized) {
    const last = merged[merged.length - 1];
    if (last && next.start <= last.end) {
      last.end = Math.max(last.end, next.end);
    } else {
      merged.push({ ...next });
    }
  }
  const segments: TextSegment[] = [];
  let cursor = 0;
  for (const range of merged) {
    if (range.start > cursor) {
      segments.push({ text: text.slice(cursor, range.start), highlight: false });
    }
    segments.push({ text: text.slice(range.start, range.end), highlight: true });
    cursor = range.end;
  }
  if (cursor < text.length) segments.push({ text: text.slice(cursor), highlight: false });
  return segments;
}

/**
 * 命中高亮文本。
 * 用嵌套 Text 而不是拼接颜色标记，既保持整段可选择复制，又让暖橙只落在真实命中的原字符上。
 */
export function HighlightText(props: HighlightTextProps) {
  const segments = computed(() =>
    splitHighlightSegments(props.text, props.ranges ? props.ranges : undefined),
  );
  return (
    <Text
      testID={props.testID}
      style={
        props.numberOfLines !== undefined
          ? [props.style, { numberOfLines: props.numberOfLines }]
          : props.style
      }
      class={props.class}
    >
      <Each of={segments()} key="index">
        {(segment) =>
          segment().highlight ? (
            <Text style={{ color: HIGHLIGHT_COLOR }}>{segment().text}</Text>
          ) : (
            <Text>{segment().text}</Text>
          )
        }
      </Each>
    </Text>
  );
}
