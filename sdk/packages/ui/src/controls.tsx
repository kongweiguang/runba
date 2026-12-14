// @author kongweiguang
// 输入与选择控件：包装 NSH 原生 Input、nsh/base Editor/Select/Checkbox/Switch/Slider/ToggleGroup/Tabs，
// 只补充 Runba 外观、受控/非受控兼容、焦点内键盘行为和字段错误展示，不重造原生输入逻辑。
import {
  computed,
  effect,
  keymap,
  signal,
  Text,
  View,
  type AutoCapitalize,
  type AutoComplete,
  type InputRef,
  type JSX,
  type KeyboardType,
  type ReturnKeyType,
  type SubmitBehavior,
  type TextContentType,
  type TextStyle,
} from "nsh";
import {
  Checkbox,
  Editor,
  Input,
  Select,
  Slider,
  Switch,
  Tab,
  Tabs as BaseTabs,
  Toggle,
  ToggleGroup,
  type EditorDiagnostic,
  type EditorSearch,
  type EditorSelection,
  type SelectItem,
} from "nsh/base";
import { FormField } from "./layout";
import { IconButton } from "./primitives";
import { FIELD_SHELL, LABEL_TEXT, MUTED_TEXT, cn } from "./styles";

/** 内部字段外壳：有标签时复用 FormField，无标签时只渲染错误/提示。 */
interface FieldChromeProps {
  label?: string;
  hint?: string;
  error?: string;
  required?: boolean;
  optional?: boolean;
  children?: JSX.Element;
  class?: string;
  testID?: string;
}

/**
 * 统一字段标签/错误外壳。
 * 有标签时复用公开 FormField，无标签时保持相同间距和 alert 错误提示，
 * 避免 TextField 与 FormField 嵌套使用时出现双重标签。
 */
function FieldChrome(props: FieldChromeProps) {
  return (
    <If
      when={props.label !== undefined}
      else={
        <View testID={props.testID} class={cn("flex-col gap-1.5", props.class)}>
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
      }
    >
      <FormField
        testID={props.testID}
        label={props.label ?? ""}
        hint={props.hint}
        error={props.error}
        required={props.required}
        optional={props.optional}
        class={props.class}
      >
        {props.children}
      </FormField>
    </If>
  );
}

/** 文本输入属性。 */
export interface TextFieldProps {
  label?: string;
  hint?: string;
  error?: string;
  required?: boolean;
  optional?: boolean;
  value?: string;
  defaultValue?: string;
  placeholder?: string;
  onChange?: (value: string) => void;
  onSubmit?: (value: string) => void;
  onClear?: () => void;
  onFocus?: () => void;
  onBlur?: () => void;
  onPaste?: (event: import("nsh").PasteEvent) => void;
  masked?: boolean;
  revealable?: boolean;
  readonly?: boolean;
  disabled?: boolean;
  clearable?: boolean;
  maxLength?: number;
  autoFocus?: boolean;
  selectTextOnFocus?: boolean;
  keyboardType?: KeyboardType;
  returnKeyType?: ReturnKeyType;
  submitBehavior?: SubmitBehavior;
  autoCapitalize?: AutoCapitalize;
  autoCorrect?: boolean;
  autoComplete?: AutoComplete | TextContentType;
  monospace?: boolean;
  leading?: JSX.Element;
  trailing?: JSX.Element;
  prefix?: string;
  suffix?: string;
  accessibilityLabel?: string;
  inputRef?: InputRef | ((node: InputRef) => void);
  testID?: string;
  inputTestID?: string;
  class?: string;
  inputClass?: string;
  style?: TextStyle;
}

/**
 * 单行文本输入。
 * 同时兼容受控 `value` 与非受控 `defaultValue`，并透传原生 IME 组合/粘贴/键盘行为；
 * 掩码字段的显示切换只改变 Input 的 masked 属性，不改变真实 value。
 */
export function TextField(props: TextFieldProps) {
  const inner = signal(props.defaultValue ?? "");
  const revealed = signal(false);
  const currentValue = computed(() => (props.value !== undefined ? props.value : inner()));

  /** 同步本地值与调用方回调；受控场景仍以 props.value 为准。 */
  const handleChange = (value: string) => {
    inner.set(value);
    props.onChange?.(value);
  };

  /** 清空输入并通知调用方，保持取消/清除外部状态一致。 */
  const clear = () => {
    inner.set("");
    props.onChange?.("");
    props.onClear?.();
  };

  /** 仅在掩码字段且未点击显示时隐藏输入；读取 revealed 信号以响应切换按钮。 */
  const isMasked = () => props.masked === true && !revealed();
  return (
    <FieldChrome
      testID={props.testID}
      label={props.label}
      hint={props.hint}
      error={props.error}
      required={props.required}
      optional={props.optional}
      class={props.class}
    >
      <View
        class={cn(
          FIELD_SHELL,
          "flex-row items-center gap-2",
          props.error ? "border-destructive" : "",
          props.disabled === true ? "opacity-50" : "",
        )}
      >
        <If when={props.leading !== undefined}>{props.leading}</If>
        <If when={props.prefix !== undefined}>
          <Text class="text-sm text-muted-foreground">{props.prefix}</Text>
        </If>
        <Input
          ref={props.inputRef}
          testID={props.inputTestID}
          value={currentValue()}
          placeholder={props.placeholder}
          masked={isMasked()}
          readonly={props.disabled === true || props.readonly === true}
          maxLength={props.maxLength}
          autoFocus={props.autoFocus}
          selectTextOnFocus={props.selectTextOnFocus}
          keyboardType={props.keyboardType}
          returnKeyType={props.returnKeyType}
          submitBehavior={props.submitBehavior ?? "submit"}
          autoCapitalize={props.autoCapitalize}
          autoCorrect={props.autoCorrect}
          autoComplete={props.autoComplete}
          accessibilityLabel={props.accessibilityLabel ?? props.label}
          onChange={({ value }) => handleChange(value)}
          onSubmit={({ text }) => props.onSubmit?.(text)}
          onPaste={props.onPaste}
          onFocus={props.onFocus}
          onBlur={props.onBlur}
          class={cn(
            "flex-1 min-w-0 bg-transparent text-sm text-foreground placeholder:text-muted-foreground",
            props.monospace ? "font-mono" : "",
            props.inputClass,
          )}
          style={props.style}
        />
        <If when={props.suffix !== undefined}>
          <Text class="text-sm text-muted-foreground">{props.suffix}</Text>
        </If>
        <If when={props.masked === true && props.revealable === true}>
          <IconButton
            testID={props.inputTestID ? `${props.inputTestID}-reveal` : undefined}
            icon={revealed() ? "◉" : "◌"}
            label={revealed() ? "隐藏内容" : "显示内容"}
            size="sm"
            variant="ghost"
            onPress={() => revealed.set(!revealed())}
          />
        </If>
        <If when={props.clearable === true && currentValue().length > 0 && props.disabled !== true}>
          <IconButton
            testID={props.inputTestID ? `${props.inputTestID}-clear` : undefined}
            icon="×"
            label="清除输入"
            size="sm"
            variant="ghost"
            onPress={clear}
          />
        </If>
        {props.trailing}
      </View>
    </FieldChrome>
  );
}

/** 多行文本输入属性。 */
export interface TextAreaProps {
  label?: string;
  hint?: string;
  error?: string;
  required?: boolean;
  optional?: boolean;
  value?: string;
  defaultValue?: string;
  placeholder?: string;
  onChange?: (value: string) => void;
  onSubmit?: (value: string) => void;
  readonly?: boolean;
  disabled?: boolean;
  maxLength?: number;
  rows?: number;
  height?: number;
  minHeight?: number;
  maxHeight?: number;
  autoResize?: boolean;
  autoFocus?: boolean;
  monospace?: boolean;
  submitBehavior?: SubmitBehavior;
  accessibilityLabel?: string;
  inputRef?: InputRef | ((node: InputRef) => void);
  testID?: string;
  inputTestID?: string;
  class?: string;
  inputClass?: string;
  style?: TextStyle;
}

/**
 * 多行文本输入。
 * 默认随内容自动增高并限制在 maxHeight 内滚动，避免 JSON/密文等长内容撑破面板；
 * 使用原生 Input 的 multiline 与内容尺寸事件，不借助 DOM 计算高度。
 */
export function TextArea(props: TextAreaProps) {
  const inner = signal(props.defaultValue ?? "");
  const baseHeight = (props.rows ?? 5) * 22 + 18;
  const minHeight = props.minHeight ?? baseHeight;
  const height = signal(props.height ?? baseHeight);
  const currentValue = computed(() => (props.value !== undefined ? props.value : inner()));

  /** 同步文本与外部状态。 */
  const handleChange = (value: string) => {
    inner.set(value);
    props.onChange?.(value);
  };

  /** 按内容高度更新高度并夹在最小值与最大值之间，防止无限增长。 */
  const handleContentSize = (size: { height: number }) => {
    const maxHeight = props.maxHeight ?? 280;
    const next = Math.max(minHeight, Math.min(maxHeight, Math.ceil(size.height) + 16));
    height.set(next);
  };

  return (
    <FieldChrome
      testID={props.testID}
      label={props.label}
      hint={props.hint}
      error={props.error}
      required={props.required}
      optional={props.optional}
      class={props.class}
    >
      <View
        class={cn(
          FIELD_SHELL,
          "flex-col",
          props.error ? "border-destructive" : "",
          props.disabled === true ? "opacity-50" : "",
        )}
      >
        <Input
          ref={props.inputRef}
          testID={props.inputTestID}
          value={currentValue()}
          placeholder={props.placeholder}
          multiline
          readonly={props.disabled === true || props.readonly === true}
          maxLength={props.maxLength}
          autoFocus={props.autoFocus}
          submitBehavior={props.submitBehavior ?? "newline"}
          accessibilityLabel={props.accessibilityLabel ?? props.label}
          onChange={({ value }) => handleChange(value)}
          onSubmit={({ text }) => props.onSubmit?.(text)}
          onContentSizeChange={({ size }) => {
            if (props.autoResize !== false) handleContentSize(size);
          }}
          class={cn(
            "w-full bg-transparent text-sm text-foreground placeholder:text-muted-foreground",
            props.monospace ? "font-mono text-xs" : "",
            props.inputClass,
          )}
          style={[
            {
              minHeight,
              height: props.autoResize === false ? props.height ?? baseHeight : height(),
            },
            props.style,
          ]}
        />
      </View>
    </FieldChrome>
  );
}

/** 搜索栏属性。 */
export interface SearchBarProps {
  value?: string;
  defaultValue?: string;
  placeholder?: string;
  onChange?: (value: string) => void;
  onSubmit?: (value: string) => void;
  onClear?: () => void;
  /** 输入框持有焦点时响应上下方向键；由调用方接到 List/Grid 选择逻辑。 */
  onNavigate?: (direction: "previous" | "next") => void;
  loading?: boolean;
  disabled?: boolean;
  autoFocus?: boolean;
  leading?: JSX.Element;
  trailing?: JSX.Element;
  testID?: string;
  inputTestID?: string;
  class?: string;
  accessibilityLabel?: string;
}

/**
 * 搜索输入栏。
 * 仅在自身聚焦且提供 onNavigate 时临时绑定上下键（when:"always" 允许在原生输入内抢先处理），
 * 离开焦点立即清理绑定，避免吞掉其他输入框的方向键或影响表单光标移动。
 */
export function SearchBar(props: SearchBarProps) {
  const inner = signal(props.defaultValue ?? "");
  const focused = signal(false);
  const currentValue = computed(() => (props.value !== undefined ? props.value : inner()));

  effect(() => {
    if (!focused()) return;
    if (props.onNavigate === undefined) return;
    return keymap.bind(
      {
        down: () => props.onNavigate?.("next"),
        up: () => props.onNavigate?.("previous"),
      },
      { when: "always" },
    );
  });

  /** 同步搜索文本与外部回调。 */
  const handleChange = (value: string) => {
    inner.set(value);
    props.onChange?.(value);
  };

  /** 清空搜索框并通知外部清理查询与选中状态。 */
  const clear = () => {
    inner.set("");
    props.onChange?.("");
    props.onClear?.();
  };

  return (
    <View
      testID={props.testID}
      class={cn(
        FIELD_SHELL,
        "flex-row items-center gap-2 px-3 py-2",
        props.disabled === true ? "opacity-50" : "",
        props.class,
      )}
    >
      <If when={props.leading !== undefined} else={<Text class="text-sm text-muted-foreground">⌕</Text>}>
        {props.leading}
      </If>
      <Input
        testID={props.inputTestID}
        value={currentValue()}
        placeholder={props.placeholder ?? "搜索…"}
        autoFocus={props.autoFocus}
        readonly={props.disabled === true}
        autoCapitalize="none"
        autoCorrect={false}
        returnKeyType="search"
        submitBehavior="submit"
        accessibilityLabel={props.accessibilityLabel ?? props.placeholder ?? "搜索"}
        onChange={({ value }) => handleChange(value)}
        onSubmit={({ text }) => props.onSubmit?.(text)}
        onFocus={() => focused.set(true)}
        onBlur={() => focused.set(false)}
        class="flex-1 min-w-0 bg-transparent text-sm text-foreground placeholder:text-muted-foreground"
      />
      <If when={props.loading === true}>
        <Text class="text-xs text-muted-foreground animate-pulse">…</Text>
      </If>
      <If when={currentValue().length > 0 && props.disabled !== true}>
        <IconButton
          testID={props.inputTestID ? `${props.inputTestID}-clear` : undefined}
          icon="×"
          label="清除搜索"
          size="sm"
          variant="ghost"
          onPress={clear}
        />
      </If>
      {props.trailing}
    </View>
  );
}

/** 代码编辑器属性。 */
export interface CodeEditorProps {
  label?: string;
  hint?: string;
  error?: string;
  required?: boolean;
  optional?: boolean;
  value?: string;
  defaultValue?: string;
  onChange?: (value: string) => void;
  language?: string;
  placeholder?: string;
  readOnly?: boolean;
  autoFocus?: boolean;
  lineNumbers?: boolean;
  softWrap?: boolean;
  fontSize?: number;
  diagnostics?: readonly EditorDiagnostic[];
  search?: EditorSearch | null;
  minRows?: number | null;
  maxRows?: number | null;
  height?: number;
  accessibilityLabel?: string;
  testID?: string;
  editorTestID?: string;
  class?: string;
  onFocus?: () => void;
  onBlur?: () => void;
  onSelectionChange?: (selections: readonly EditorSelection[]) => void;
  onLineNumberPress?: (line: number) => void;
}

/**
 * 代码编辑器。
 * 直接封装 `nsh/base` 的 Editor（语法高亮、折叠、诊断、虚拟行渲染与查找都是真实能力），
 * 不退回多行 Input，确保 JSON 编辑器能显示行列诊断与跳转。
 */
export function CodeEditor(props: CodeEditorProps) {
  return (
    <FieldChrome
      testID={props.testID}
      label={props.label}
      hint={props.hint}
      error={props.error}
      required={props.required}
      optional={props.optional}
      class={props.class}
    >
      <View
        class={cn(
          "overflow-hidden rounded-(--radius) border border-border bg-card",
          props.error ? "border-destructive" : "",
        )}
      >
        <Editor
          testID={props.editorTestID}
          value={props.value}
          defaultValue={props.defaultValue}
          language={props.language}
          placeholder={props.placeholder}
          readOnly={props.readOnly}
          autoFocus={props.autoFocus}
          lineNumbers={props.lineNumbers}
          softWrap={props.softWrap}
          fontSize={props.fontSize}
          minRows={props.minRows}
          maxRows={props.maxRows}
          diagnostics={props.diagnostics ? [...props.diagnostics] : undefined}
          search={props.search}
          accessibilityLabel={props.accessibilityLabel ?? props.label}
          onChange={({ value }) => props.onChange?.(value)}
          onFocus={props.onFocus}
          onBlur={props.onBlur}
          onSelectionChange={({ selections }) =>
            props.onSelectionChange?.(selections as readonly EditorSelection[])
          }
          onLineNumberPress={({ line }) => props.onLineNumberPress?.(line)}
          style={{ height: props.height ?? 320 }}
          class="w-full"
        />
      </View>
    </FieldChrome>
  );
}

/** 分段选择项。 */
export interface SegmentItem {
  value: string;
  label: string;
  disabled?: boolean;
  icon?: string;
  testID?: string;
}

/** 分段选择器属性。 */
export interface SegmentedControlProps {
  items: readonly SegmentItem[];
  value: string;
  onChange: (value: string) => void;
  disabled?: boolean;
  size?: "sm" | "md";
  accessibilityLabel?: string;
  class?: string;
  testID?: string;
}

/**
 * 分段选择器。
 * 复用 ToggleGroup/Toggle 的 roving 焦点与方向键移动、aria-pressed 状态，
 * 只让按下切换为 true 时上报值，重复点击当前段不会把值清空。
 */
export function SegmentedControl(props: SegmentedControlProps) {
  return (
    <View class="flex-col">
      <ToggleGroup
        axis="horizontal"
        disabled={props.disabled === true}
        accessibilityLabel={props.accessibilityLabel}
        testID={props.testID}
        class={cn("flex-row gap-1 rounded-(--radius) bg-muted p-1", props.class)}
      >
        <Each of={props.items} key={(item) => item.value}>
          {(item) => (
            <Toggle
              testID={item().testID ?? `segment-${item().value}`}
              pressed={props.value === item().value}
              disabled={props.disabled === true || item().disabled === true}
              onChange={({ pressed }) => {
                if (pressed) props.onChange(item().value);
              }}
              class={cn(
                "group flex-row items-center justify-center gap-1 rounded-[7px] px-3 py-1.5",
                props.size === "sm" ? "text-xs" : "text-sm",
                "aria-pressed:bg-background aria-pressed:font-medium disabled:opacity-50",
              )}
            >
              <If when={item().icon !== undefined}>
                <Text class="text-xs text-muted-foreground group-aria-pressed:text-foreground">
                  {item().icon}
                </Text>
              </If>
              <Text class="text-muted-foreground group-aria-pressed:text-foreground">
                {item().label}
              </Text>
            </Toggle>
          )}
        </Each>
      </ToggleGroup>
    </View>
  );
}

/** 页签项。 */
export interface TabItem {
  value: string;
  label: string;
  badge?: string;
  disabled?: boolean;
  testID?: string;
}

/** 页签属性。 */
export interface TabsProps {
  items: readonly TabItem[];
  value: string;
  onChange: (value: string) => void;
  variant?: "underline" | "pills";
  orientation?: "horizontal" | "vertical";
  accessibilityLabel?: string;
  class?: string;
  testID?: string;
}

/**
 * 页签栏。
 * 复用 nsh/base Tabs 的原生指示条与方向键/Home/End 导航，选中态只由调用方 value 控制；
 * pills 与 underline 的差异只通过类名与指示条样式表达。
 */
export function Tabs(props: TabsProps) {
  const pills = props.variant === "pills";
  return (
    <BaseTabs
      testID={props.testID}
      orientation={props.orientation ?? "horizontal"}
      accessibilityLabel={props.accessibilityLabel}
      indicatorClass={pills ? "inset-y-1 rounded-[7px] bg-background" : "bottom-0 h-[2px] bg-primary"}
      class={cn(
        "flex-row items-center",
        pills
          ? "gap-1 rounded-(--radius) bg-muted p-1"
          : "gap-1 border-b border-border",
        props.class,
      )}
    >
      <Each of={props.items} key={(item) => item.value}>
        {(item) => (
          <Tab
            testID={item().testID ?? `tab-${item().value}`}
            selected={props.value === item().value}
            disabled={item().disabled === true}
            onPress={() => props.onChange(item().value)}
            class={cn(
              "group flex-row items-center gap-1.5",
              pills ? "rounded-[7px] px-3 py-1.5" : "px-3 py-2",
            )}
          >
            <Text
              class={cn(
                "text-sm text-muted-foreground group-selected:text-foreground group-selected:font-medium",
                item().disabled === true ? "opacity-50" : "",
              )}
            >
              {item().label}
            </Text>
            <If when={item().badge !== undefined}>
              <Text class="text-[10px] text-muted-foreground">{item().badge}</Text>
            </If>
          </Tab>
        )}
      </Each>
    </BaseTabs>
  );
}

/** 下拉选择字段属性。 */
export interface SelectFieldProps {
  label?: string;
  hint?: string;
  error?: string;
  required?: boolean;
  optional?: boolean;
  items: readonly SelectItem[];
  value?: string | null;
  defaultValue?: string | null;
  onChange?: (value: string | null) => void;
  placeholder?: string;
  searchable?: boolean;
  disabled?: boolean;
  accessibilityLabel?: string;
  testID?: string;
  class?: string;
}

/**
 * 下拉选择字段。
 * 包装 nsh/base Select 的搜索、键盘选择与弹层定位；
 * 内部统一转为受控值以便自定义 trigger 能实时显示选中标题，同时保留 defaultValue 用法。
 */
export function SelectField(props: SelectFieldProps) {
  const inner = signal<string | null>(props.defaultValue ?? null);
  const currentValue = computed(() => (props.value !== undefined ? props.value : inner()));
  const selectedTitle = computed(() => {
    const val = currentValue();
    if (val === null || val === undefined) return null;
    const found = props.items.find((item) => item.value === val);
    return found ? found.title : null;
  });

  /** 同步选择值并回调外部。 */
  const handleChange = (value: string | null) => {
    inner.set(value);
    props.onChange?.(value);
  };

  return (
    <FieldChrome
      testID={props.testID ? `${props.testID}-field` : undefined}
      label={props.label}
      hint={props.hint}
      error={props.error}
      required={props.required}
      optional={props.optional}
      class={props.class}
    >
      <Select
        testID={props.testID ? `${props.testID}-select` : undefined}
        items={[...props.items]}
        value={currentValue()}
        onChange={({ value }) => handleChange(value)}
        placeholder={props.placeholder ?? "请选择"}
        searchable={props.searchable === true}
        searchPlaceholder="搜索选项…"
        disabled={props.disabled === true}
        accessibilityLabel={props.accessibilityLabel ?? props.label}
        placement="bottom"
        align="start"
        offset={4}
        popupClass="rounded-(--radius) border border-border bg-popover p-1"
        listStyle={{ maxHeight: 240 }}
        itemClass="rounded-[6px] px-2 py-1.5 text-sm text-foreground focus:bg-accent selected:bg-accent disabled:opacity-50"
        groupClass="px-2 py-1 text-[11px] font-medium text-muted-foreground"
        searchClass="w-full bg-transparent text-sm text-foreground placeholder:text-muted-foreground"
        empty={
          <View class="p-3 items-center justify-center">
            <Text class="text-xs text-muted-foreground">没有匹配项</Text>
          </View>
        }
        trigger={
          <View
            testID={props.testID}
            class={cn(
              FIELD_SHELL,
              "flex-row items-center justify-between gap-2",
              props.error ? "border-destructive" : "",
              props.disabled === true ? "opacity-50" : "",
            )}
          >
            <Text
              class={cn(
                "flex-1 text-sm",
                selectedTitle() === null ? "text-muted-foreground" : "text-foreground",
              )}
              style={{ numberOfLines: 1 }}
            >
              {selectedTitle() ?? props.placeholder ?? "请选择"}
            </Text>
            <Text class="text-xs text-muted-foreground">▾</Text>
          </View>
        }
      />
    </FieldChrome>
  );
}

/** 复选框字段属性。 */
export interface CheckboxFieldProps {
  label: string;
  description?: string;
  checked?: boolean;
  defaultChecked?: boolean;
  onChange?: (checked: boolean) => void;
  disabled?: boolean;
  invalid?: boolean;
  testID?: string;
  class?: string;
}

/**
 * 复选框字段。
 * 复用 nsh/base Checkbox 的 Space/Return 激活与 checked 语义，外层用真实指示框绘制选中标记；
 * 受控与非受控都走同一个 signal 归一化函数，避免两种用法表现不一致。
 */
export function CheckboxField(props: CheckboxFieldProps) {
  const inner = signal(props.defaultChecked === true);
  const current = computed(() => (props.checked !== undefined ? props.checked : inner()));
  /** 更新内部值与外部回调。 */
  const change = (checked: boolean) => {
    inner.set(checked);
    props.onChange?.(checked);
  };
  return (
    <Checkbox
      testID={props.testID}
      checked={current()}
      disabled={props.disabled === true}
      invalid={props.invalid === true}
      accessibilityLabel={props.label}
      onChange={({ checked }) => change(checked)}
      class={cn(
        "flex-row items-start gap-2",
        props.disabled === true ? "opacity-50" : "",
        props.class,
      )}
      indicatorClass="size-4 mt-0.5 items-center justify-center rounded-[4px] border border-input bg-background checked:border-primary checked:bg-primary"
      indicator={
        <Text class="text-[10px] font-semibold text-primary-foreground">
          {current() ? "✓" : ""}
        </Text>
      }
    >
      <View class="flex-1 gap-0.5">
        <Text class="text-sm text-foreground">{props.label}</Text>
        <If when={props.description !== undefined}>
          <Text class="text-xs text-muted-foreground">{props.description}</Text>
        </If>
      </View>
    </Checkbox>
  );
}

/** 开关字段属性。 */
export interface SwitchFieldProps {
  label: string;
  description?: string;
  checked?: boolean;
  defaultChecked?: boolean;
  onChange?: (checked: boolean) => void;
  disabled?: boolean;
  testID?: string;
  class?: string;
}

/**
 * 开关字段。
 * 标签放在开关左侧、说明在下方，便于设置列表扫描；开关本身保留 nsh/base Switch 的 checked 与键盘语义。
 */
export function SwitchField(props: SwitchFieldProps) {
  const inner = signal(props.defaultChecked === true);
  const current = computed(() => (props.checked !== undefined ? props.checked : inner()));
  /** 更新内部值与外部回调。 */
  const change = (checked: boolean) => {
    inner.set(checked);
    props.onChange?.(checked);
  };
  return (
    <View
      testID={props.testID}
      class={cn(
        "flex-row items-center justify-between gap-3",
        props.disabled === true ? "opacity-50" : "",
        props.class,
      )}
    >
      <View class="flex-1 gap-0.5">
        <Text class="text-sm text-foreground">{props.label}</Text>
        <If when={props.description !== undefined}>
          <Text class="text-xs text-muted-foreground">{props.description}</Text>
        </If>
      </View>
      <Switch
        testID={props.testID ? `${props.testID}-switch` : undefined}
        checked={current()}
        disabled={props.disabled === true}
        accessibilityLabel={props.label}
        onChange={({ checked }) => change(checked)}
        class="flex-row items-center"
        trackClass="h-5 w-9 rounded-full bg-muted p-0.5 justify-center checked:bg-primary disabled:opacity-50"
        thumbClass="size-4 rounded-full bg-background checked:translate-x-4"
      />
    </View>
  );
}

/** 滑块字段属性。 */
export interface SliderFieldProps {
  label: string;
  description?: string;
  value?: number;
  defaultValue?: number;
  min?: number;
  max?: number;
  step?: number;
  onChange?: (value: number) => void;
  formatValue?: (value: number) => string;
  disabled?: boolean;
  testID?: string;
  class?: string;
}

/**
 * 滑块字段。
 * 用于密码长度、二维码尺寸等离散数值；把 nsh/base Slider 的双手柄类型收窄成单数值，
 * 并把格式化值显示在标签右侧，减少插件自行拼接标签/滑块布局。
 */
export function SliderField(props: SliderFieldProps) {
  const inner = signal(props.defaultValue ?? props.min ?? 0);
  const current = computed(() => (props.value !== undefined ? props.value : inner()));
  /** 只接受单值变化，更新内部值并回调。 */
  const change = (value: number | [number, number]) => {
    const next = Array.isArray(value) ? value[0] : value;
    inner.set(next);
    props.onChange?.(next);
  };
  return (
    <View testID={props.testID} class={cn("flex-col gap-1.5", props.class)}>
      <View class="flex-row items-center justify-between gap-2">
        <View class="flex-1 gap-0.5">
          <Text class="text-xs font-medium text-foreground">{props.label}</Text>
          <If when={props.description !== undefined}>
            <Text class="text-xs text-muted-foreground">{props.description}</Text>
          </If>
        </View>
        <Text class="text-xs font-mono text-muted-foreground">
          {props.formatValue ? props.formatValue(current()) : String(current())}
        </Text>
      </View>
      <Slider
        testID={props.testID ? `${props.testID}-slider` : undefined}
        value={current()}
        min={props.min}
        max={props.max}
        step={props.step}
        disabled={props.disabled === true}
        accessibilityLabel={props.label}
        onChange={({ value }) => change(value)}
        trackClass="h-6 justify-center"
        indicatorClass="h-1.5 rounded-full bg-muted"
        rangeClass="h-1.5 rounded-full bg-primary"
        thumbClass="size-4 rounded-full border border-border bg-background"
      />
    </View>
  );
}

/** 字段标签样式常量，供本模块内其他包装复用。 */
export const FIELD_LABEL_CLASS = LABEL_TEXT;
/** 字段说明样式常量。 */
export const FIELD_MUTED_CLASS = MUTED_TEXT;
