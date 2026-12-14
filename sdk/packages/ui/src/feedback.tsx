// @author kongweiguang
// 反馈与模态组件：EmptyState/ErrorState/LoadingState、Toast、Dialog 与原生确认框封装。
import {
  computed,
  Overlay,
  signal,
  Text,
  View,
  type Accessor,
  type JSX,
} from "nsh";
import {
  AlertDialog,
  Dialog as BaseDialog,
  Progress,
  Toast as BaseToast,
  ToastStack,
} from "nsh/base";
import { Button, IconButton } from "./primitives";
import { SUCCESS_COLOR, SURFACE, WARNING_COLOR, cn } from "./styles";

/** 加载态属性。 */
export interface LoadingStateProps {
  label?: string;
  compact?: boolean;
  class?: string;
  testID?: string;
}

/**
 * 不确定进度加载态。
 * 使用 nsh/base Progress 的真实不确定进度条而不是静态文案，
 * 让读屏和不同平台后端都得到一致的进度条语义。
 */
export function LoadingState(props: LoadingStateProps) {
  return (
    <View
      testID={props.testID}
      class={cn(
        props.compact === true
          ? "flex-row items-center gap-2"
          : "flex-col items-center justify-center gap-2 p-6",
        props.class,
      )}
    >
      <Progress
        indeterminate
        accessibilityLabel={props.label ?? "加载中"}
        trackClass={
          props.compact === true
            ? "h-1 w-16 overflow-hidden rounded-full bg-muted"
            : "h-1.5 w-48 overflow-hidden rounded-full bg-muted"
        }
        indicatorClass="h-full w-1/2 animate-pulse bg-primary"
      />
      <Text class="text-xs text-muted-foreground">{props.label ?? "加载中…"}</Text>
    </View>
  );
}

/** 空态属性。 */
export interface EmptyStateProps {
  icon?: string;
  title: string;
  description?: string;
  actionLabel?: string;
  onAction?: () => void;
  secondaryLabel?: string;
  onSecondary?: () => void;
  compact?: boolean;
  class?: string;
  testID?: string;
}

/**
 * 空态视图。
 * 空结果与首次使用共用同一组件，但动作入口只由调用方在确有可执行操作时提供，
 * 避免为空数据展示无效按钮。
 */
export function EmptyState(props: EmptyStateProps) {
  return (
    <View
      testID={props.testID}
      class={cn(
        "items-center justify-center gap-2",
        props.compact === true ? "py-4 px-3" : "py-8 px-4",
        props.class,
      )}
    >
      <View class="size-10 items-center justify-center rounded-full bg-muted">
        <Text class="text-base text-muted-foreground">{props.icon ?? "○"}</Text>
      </View>
      <Text class="text-sm font-medium text-foreground">{props.title}</Text>
      <If when={props.description !== undefined}>
        <Text class="text-center text-xs text-muted-foreground">{props.description}</Text>
      </If>
      <If when={props.actionLabel !== undefined || props.secondaryLabel !== undefined}>
        <View class="flex-row items-center gap-2 pt-1">
          <If when={props.secondaryLabel !== undefined && props.onSecondary !== undefined}>
            <Button variant="secondary" size="sm" onPress={props.onSecondary}>
              <Text>{props.secondaryLabel}</Text>
            </Button>
          </If>
          <If when={props.actionLabel !== undefined && props.onAction !== undefined}>
            <Button variant="primary" size="sm" onPress={props.onAction}>
              <Text>{props.actionLabel}</Text>
            </Button>
          </If>
        </View>
      </If>
    </View>
  );
}

/** 错误态属性。 */
export interface ErrorStateProps {
  title?: string;
  message?: string;
  code?: string;
  details?: string;
  retryLabel?: string;
  onRetry?: () => void;
  secondaryLabel?: string;
  onSecondary?: () => void;
  icon?: string;
  compact?: boolean;
  class?: string;
  testID?: string;
}

/**
 * 错误与恢复操作视图。
 * 展示原因、实际错误码与可重试入口；插件面板的重新加载/诊断/禁用通过 secondary 回调接入，
 * 不在组件内部臆造额外恢复动作。
 */
export function ErrorState(props: ErrorStateProps) {
  return (
    <View
      testID={props.testID}
      role="alert"
      class={cn(
        "items-center justify-center gap-2",
        props.compact === true ? "p-4" : "p-6",
        props.class,
      )}
    >
      <View class="size-10 items-center justify-center rounded-full bg-destructive/10">
        <Text class="text-base text-destructive">{props.icon ?? "!"}</Text>
      </View>
      <Text class="text-sm font-medium text-foreground">{props.title ?? "操作未完成"}</Text>
      <If when={props.message !== undefined}>
        <Text class="text-center text-xs text-muted-foreground">
          {props.message ?? "请稍后重试。"}
        </Text>
      </If>
      <If when={props.code !== undefined || props.details !== undefined}>
        <View
          selectable
          class="w-full rounded-[6px] border border-destructive/30 bg-destructive/10 px-3 py-2 gap-1"
        >
          <If when={props.code !== undefined}>
            <Text class="font-mono text-[11px] text-destructive">{props.code}</Text>
          </If>
          <If when={props.details !== undefined}>
            <Text class="font-mono text-[11px] text-foreground">{props.details}</Text>
          </If>
        </View>
      </If>
      <If when={props.onRetry !== undefined || (props.secondaryLabel !== undefined && props.onSecondary !== undefined)}>
        <View class="flex-row items-center gap-2 pt-1">
          <If when={props.secondaryLabel !== undefined && props.onSecondary !== undefined}>
            <Button variant="secondary" size="sm" onPress={props.onSecondary}>
              <Text>{props.secondaryLabel}</Text>
            </Button>
          </If>
          <If when={props.onRetry !== undefined}>
            <Button variant="primary" size="sm" onPress={props.onRetry}>
              <Text>{props.retryLabel ?? "重试"}</Text>
            </Button>
          </If>
        </View>
      </If>
    </View>
  );
}

/** Toast 语气。 */
export type ToastTone = "info" | "success" | "warning" | "danger";

/** 单条 Toast 选项。 */
export interface ToastOptions {
  title: string;
  description?: string;
  tone?: ToastTone;
  /** 毫秒；默认 2400，0 或非有限值表示不自动消失。 */
  duration?: number;
  actionLabel?: string;
  onAction?: () => void;
}

/** Toast 队列中的条目。 */
export interface ToastItem extends ToastOptions {
  id: string;
}

/** Toast 控制器：由 createToastController 创建，用信号保存队列。 */
export interface ToastController {
  items: Accessor<readonly ToastItem[]>;
  count: Accessor<number>;
  show(options: ToastOptions): string;
  info(title: string, description?: string): string;
  success(title: string, description?: string): string;
  warning(title: string, description?: string): string;
  danger(title: string, description?: string): string;
  dismiss(id: string): void;
  clear(): void;
}

let toastSeed = 0;

/**
 * 创建 Toast 控制器。
 * 用信号数组而不是命令式宿主通知，原因是 Toast 必须留在插件面板内并随实例销毁；
 * 自动消失计时器在 dismiss/clear 时同步清理，防止卸载后的迟到计时器写入。
 */
export function createToastController(): ToastController {
  const list = signal<readonly ToastItem[]>([]);
  const timers = new Map<string, number>();
  /** 对外暴露只读访问器，避免调用方绕过计时器直接改写队列。 */
  const items: Accessor<readonly ToastItem[]> = () => list();
  /** 派生当前提示数量，供角标/测试读取。 */
  const count = computed(() => list().length);

  /** 按 id 移除条目并清理对应自动消失计时器。 */
  const dismiss = (id: string) => {
    const timer = timers.get(id);
    if (timer !== undefined) {
      clearTimeout(timer);
      timers.delete(id);
    }
    list.update((current) => current.filter((item) => item.id !== id));
  };

  /** 压入新提示并按 duration 安排消失；0/无限表示需要用户手动关闭。 */
  const show = (options: ToastOptions): string => {
    toastSeed += 1;
    const id = `runba-toast-${toastSeed}`;
    const entry: ToastItem = { ...options, id };
    list.update((current) => [...current, entry]);
    const duration = options.duration === undefined ? 2400 : options.duration;
    if (Number.isFinite(duration) && duration > 0) {
      const timer = setTimeout(() => {
        timers.delete(id);
        dismiss(id);
      }, duration);
      timers.set(id, timer);
    }
    return id;
  };

  /** 清空全部提示与计时器，供页面退出或测试隔离使用。 */
  const clear = () => {
    for (const timer of timers.values()) clearTimeout(timer);
    timers.clear();
    list.set([]);
  };

  /** 信息语气快捷入口；统一走 show 以复用计时器与去重逻辑。 */
  const info = (title: string, description?: string) =>
    show({ title, description, tone: "info" });
  /** 成功语气快捷入口。 */
  const success = (title: string, description?: string) =>
    show({ title, description, tone: "success" });
  /** 警告语气快捷入口。 */
  const warning = (title: string, description?: string) =>
    show({ title, description, tone: "warning" });
  /** 危险语气快捷入口。 */
  const danger = (title: string, description?: string) =>
    show({ title, description, tone: "danger" });

  return {
    items,
    count,
    show,
    info,
    success,
    warning,
    danger,
    dismiss,
    clear,
  };
}

/** Toast 组件属性（单条展示，ToastHost 也使用它）。 */
export interface ToastProps {
  title: string;
  description?: string;
  tone?: ToastTone;
  actionLabel?: string;
  onAction?: () => void;
  onDismiss?: () => void;
  testID?: string;
  class?: string;
}

/**
 * 单条 Toast。
 * 复用 nsh/base Toast 的 alert 语义与滑动关闭手势，只在其上绘制 Runba 外观；
 * 关闭按钮始终可见，保证键盘/读屏用户不依赖滑动也能关闭。
 */
export function Toast(props: ToastProps) {
  const glyph =
    props.tone === "success"
      ? "✓"
      : props.tone === "warning"
        ? "!"
        : props.tone === "danger"
          ? "×"
          : "i";
  const toneColor =
    props.tone === "success"
      ? SUCCESS_COLOR
      : props.tone === "warning"
        ? WARNING_COLOR
        : props.tone === "danger"
          ? "#D93B45"
          : "#526DFF";
  return (
    <BaseToast
      testID={props.testID}
      transitionStatus="present"
      onDismissRequest={props.onDismiss}
      class={cn(
        "rounded-(--radius) border border-border bg-popover p-3",
        props.class,
      )}
    >
      <View class="flex-row items-start gap-2">
        <View class="size-5 items-center justify-center rounded-full bg-muted">
          <Text class="text-[11px] font-semibold" style={{ color: toneColor }}>
            {glyph}
          </Text>
        </View>
        <View class="flex-1 gap-0.5">
          <Text class="text-sm font-medium text-foreground">{props.title}</Text>
          <If when={props.description !== undefined}>
            <Text class="text-xs text-muted-foreground">{props.description}</Text>
          </If>
          <If when={props.actionLabel !== undefined && props.onAction !== undefined}>
            <Button
              size="sm"
              variant="ghost"
              class="self-start"
              onPress={() => {
                props.onAction?.();
                props.onDismiss?.();
              }}
            >
              <Text>{props.actionLabel}</Text>
            </Button>
          </If>
        </View>
        <If when={props.onDismiss !== undefined}>
          <IconButton
            testID={props.testID ? `${props.testID}-close` : undefined}
            icon="×"
            label="关闭提示"
            size="sm"
            variant="ghost"
            onPress={props.onDismiss}
          />
        </If>
      </View>
    </BaseToast>
  );
}

/** ToastHost 属性。 */
export interface ToastHostProps {
  controller: ToastController;
  placement?: "bottomRight" | "bottomLeft" | "topRight" | "topLeft" | "bottomCenter" | "topCenter";
  limit?: number;
  width?: number;
  testID?: string;
}

/**
 * Toast 宿主：把控制器中的提示放进原生 ToastStack 与 Overlay。
 * ToastStack 负责堆叠与 Escape 取消，Overlay 负责脱离页面布局浮在最上层；
 * 限制同时展示条数可避免连续错误把整块面板遮住。
 */
export function ToastHost(props: ToastHostProps) {
  const visible = computed(() => {
    const limit = props.limit === undefined ? 3 : Math.max(1, props.limit);
    const list = props.controller.items();
    return list.slice(Math.max(0, list.length - limit));
  });
  const width = computed(() => props.width ?? 340);
  return (
    <Overlay
      testID={props.testID}
      style={{
        position: "absolute",
        left:
          props.placement === "bottomCenter" || props.placement === "topCenter"
            ? 0
            : props.placement === "bottomLeft" || props.placement === "topLeft"
              ? 16
              : undefined,
        right:
          props.placement === "bottomRight" || props.placement === "topRight"
            ? 16
            : props.placement === "bottomCenter" || props.placement === "topCenter"
              ? 0
              : undefined,
        top:
          props.placement === "topRight" ||
          props.placement === "topLeft" ||
          props.placement === "topCenter"
            ? 16
            : undefined,
        bottom:
          props.placement === undefined ||
          props.placement === "bottomRight" ||
          props.placement === "bottomLeft" ||
          props.placement === "bottomCenter"
            ? 16
            : undefined,
        alignItems:
          props.placement === "bottomCenter" || props.placement === "topCenter"
            ? "center"
            : undefined,
      }}
    >
      <View style={{ width: width() }} class="flex-col">
        <ToastStack
          placement={props.placement ?? "bottomRight"}
          class="w-full"
          onCancel={() => {
            const entries = visible();
            const newest = entries[entries.length - 1];
            if (newest) props.controller.dismiss(newest.id);
          }}
        >
          <Each of={visible()} key={(item) => item.id}>
            {(item) => (
              <Toast
                testID={`toast-${item().id}`}
                title={item().title}
                description={item().description}
                tone={item().tone}
                actionLabel={item().actionLabel}
                onAction={item().onAction}
                onDismiss={() => props.controller.dismiss(item().id)}
              />
            )}
          </Each>
        </ToastStack>
      </View>
    </Overlay>
  );
}

/** Dialog 属性。 */
export interface DialogProps {
  open: boolean;
  title?: string;
  description?: string;
  children?: JSX.Element;
  footer?: JSX.Element;
  onClose: () => void;
  dismissible?: boolean;
  width?: number;
  testID?: string;
  class?: string;
}

/**
 * 模态对话框。
 * 复用 nsh/base Dialog 的原生模态层、Escape/遮罩关闭与焦点还原；
 * 只负责 Runba 外观与标题/页脚布局，关闭时统一上报 onClose 让调用方保持 open 受控。
 */
export function Dialog(props: DialogProps) {
  return (
    <BaseDialog
      open={props.open}
      animation="fade"
      role="dialog"
      accessibilityLabel={props.title}
      accessibilityDescription={props.description}
      closeOnEscape={props.dismissible !== false}
      closeOnBackdropPress={props.dismissible !== false}
      onOpenChange={(event) => {
        if (!event.open) props.onClose();
      }}
      backdropClass="bg-black/40"
      class="items-center justify-center p-4"
    >
      <View
        testID={props.testID}
        style={{ width: props.width ?? 440 }}
        class={cn(SURFACE, "bg-popover p-4 gap-3", props.class)}
      >
        <View class="flex-row items-start justify-between gap-3">
          <View class="flex-1 gap-1">
            <If when={props.title !== undefined}>
              <Text class="text-base font-semibold text-foreground">{props.title}</Text>
            </If>
            <If when={props.description !== undefined}>
              <Text class="text-xs text-muted-foreground">{props.description}</Text>
            </If>
          </View>
          <IconButton
            testID={props.testID ? `${props.testID}-close` : undefined}
            icon="×"
            label="关闭对话框"
            size="sm"
            variant="ghost"
            onPress={props.onClose}
          />
        </View>
        {props.children}
        <If when={props.footer !== undefined}>
          <View class="flex-row items-center justify-end gap-2">{props.footer}</View>
        </If>
      </View>
    </BaseDialog>
  );
}

/** 原生确认框选项。 */
export interface ConfirmDialogOptions {
  title: string;
  description?: string;
  confirmLabel?: string;
  cancelLabel?: string;
  destructive?: boolean;
}

/**
 * 基于 nsh/base AlertDialog.show 的确认框。
 * 使用系统原生警报而不是自绘弹窗，适合破坏性操作/权限确认；
 * 返回布尔值而不是抛错，取消或关闭都视为 false，调用方无需处理异常分支。
 */
export async function confirmDialog(options: ConfirmDialogOptions): Promise<boolean> {
  const result = await AlertDialog.show({
    title: options.title,
    description: options.description,
    closeOnEscape: true,
    actions: [
      { id: "cancel", label: options.cancelLabel ?? "取消", role: "cancel" },
      {
        id: "confirm",
        label: options.confirmLabel ?? "确定",
        role: options.destructive === true ? "destructive" : "default",
      },
    ],
  });
  return result.action === "confirm";
}
