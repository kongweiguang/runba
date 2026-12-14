// @author kongweiguang
// 工具插件常用的小组件：复制按钮与只读结果展示。复制能力由插件通过 SDK/宿主回调注入，本包不直接触碰系统剪贴板。
import { cleanup, signal, Text, View, type StyleProp, type ViewStyle } from "nsh";
import { Input } from "nsh/base";
import { Button, type ButtonSize, type ButtonVariant } from "./primitives";
import { FIELD_SHELL, LABEL_TEXT, cn } from "./styles";

/** 复制按钮属性。 */
export interface CopyButtonProps {
  /** 待复制文本；为空时按钮禁用，避免把空内容写入剪贴板。 */
  text: string;
  /** 真实复制动作，由插件调用 @runba/sdk 的 host.call("runba.host", ... clipboard.writeText)。 */
  onCopy: (text: string) => void | Promise<void>;
  label?: string;
  copiedLabel?: string;
  errorLabel?: string;
  busyLabel?: string;
  variant?: ButtonVariant;
  size?: ButtonSize;
  disabled?: boolean;
  testID?: string;
  class?: string;
  style?: StyleProp<ViewStyle>;
}

/**
 * 带成功/失败反馈的复制按钮。
 * 不直接调用 NSH 原生 Clipboard，因为宿主运行时默认拒绝原生剪贴板能力，
 * 真实复制必须走受控 HostChannel；组件只负责状态反馈与防重复触发。
 */
export function CopyButton(props: CopyButtonProps) {
  const status = signal<"idle" | "busy" | "copied" | "error">("idle");
  let timer: number | undefined;

  /** 清理反馈计时器，避免组件卸载后迟到回调写已释放状态。 */
  const clearTimer = () => {
    if (timer !== undefined) {
      clearTimeout(timer);
      timer = undefined;
    }
  };
  cleanup(clearTimer);

  /** 执行复制并切换到对应的短暂反馈；异步异常被折成 error 态，不向 UI 抛未处理拒绝。 */
  const run = async () => {
    if (status() === "busy" || !props.text) return;
    clearTimer();
    status.set("busy");
    try {
      await props.onCopy(props.text);
      status.set("copied");
    } catch {
      status.set("error");
    }
    clearTimer();
    timer = setTimeout(() => {
      timer = undefined;
      status.set("idle");
    }, 1600);
  };

  return (
    <Button
      testID={props.testID}
      variant={props.variant ?? "secondary"}
      size={props.size ?? "md"}
      disabled={props.disabled || !props.text}
      loading={status() === "busy"}
      onPress={() => {
        void run();
      }}
      class={props.class}
      style={props.style}
      accessibilityLabel={props.label ?? "复制"}
    >
      <Text>
        {status() === "busy"
          ? props.busyLabel ?? "复制中…"
          : status() === "copied"
            ? props.copiedLabel ?? "已复制"
            : status() === "error"
              ? props.errorLabel ?? "复制失败"
              : props.label ?? "复制"}
      </Text>
    </Button>
  );
}

/** 只读结果展示属性。 */
export interface CopyFieldProps {
  value: string;
  onCopy?: (text: string) => void | Promise<void>;
  label?: string;
  hint?: string;
  placeholder?: string;
  mono?: boolean;
  multiline?: boolean;
  minHeight?: number;
  copyable?: boolean;
  copyLabel?: string;
  testID?: string;
  inputTestID?: string;
  class?: string;
}

/**
 * 只读结果字段：真实 NSH Input 只读文本 + 可选复制按钮。
 * 用只读原生 Input 而不是静态 Text，原因是用户可以原生选中/复制部分内容，
 * 长文本也能滚动或换行；`onCopy` 仍由插件注入以遵守权限边界。
 */
export function CopyField(props: CopyFieldProps) {
  return (
    <View testID={props.testID} class={cn("flex-col gap-1.5", props.class)}>
      <If when={props.label !== undefined}>
        <Text class={LABEL_TEXT}>{props.label}</Text>
      </If>
      <View class="flex-row items-start gap-2">
        <View class={cn(FIELD_SHELL, "flex-1")}>
          <Input
            testID={props.inputTestID}
            value={props.value}
            readonly
            multiline={props.multiline}
            placeholder={props.placeholder}
            submitBehavior={props.multiline ? "newline" : "submit"}
            class={cn(
              "w-full text-sm text-foreground",
              props.mono ? "font-mono" : "",
            )}
            style={{
              minHeight: props.minHeight ?? (props.multiline ? 96 : 22),
            }}
          />
        </View>
        <If when={props.copyable !== false && props.onCopy !== undefined}>
          <If when={props.onCopy !== undefined}>
            <CopyButton
              testID={props.testID ? `${props.testID}-copy` : undefined}
              text={props.value}
              onCopy={props.onCopy!}
              label={props.copyLabel ?? "复制"}
              variant="secondary"
            />
          </If>
        </If>
      </View>
      <If when={props.hint !== undefined}>
        <Text class="text-xs text-muted-foreground">{props.hint}</Text>
      </If>
    </View>
  );
}
