// @author kongweiguang
// 共享样式字面量与拼接助手；所有类名都写成完整字面量，便于 `nsh build` 静态扫描生成样式。

/**
 * 拼接类名片段，过滤空值。
 * 不引入外部 clsx 依赖是为了让插件在 QuickJS 运行时零额外依赖，
 * 同时保持所有类名仍可在源码中被 NSH 构建器发现。
 */
export function cn(...parts: Array<string | false | null | undefined>): string {
  let out = "";
  for (const part of parts) {
    if (!part) continue;
    out = out.length === 0 ? part : `${out} ${part}`;
  }
  return out;
}

/** 卡片与面板共用的表面类：细边框、圆角、卡片底色。 */
export const SURFACE = "rounded-(--radius) border border-border bg-card";
/** 键盘焦点环：交互控件统一的可见焦点样式。 */
export const FOCUS_RING = "focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-0";
/** 次级说明文字。 */
export const MUTED_TEXT = "text-muted-foreground";
/** 表单控件的边框与底色。 */
export const FIELD_SHELL =
  "rounded-(--radius) border border-input bg-background px-3 py-2 focus-within:ring-2 focus-within:ring-ring";
/** 标准小号正文。 */
export const BODY_TEXT = "text-sm text-foreground";
/** 标题文字。 */
export const TITLE_TEXT = "text-base font-semibold text-foreground";
/** 小号标签文字。 */
export const LABEL_TEXT = "text-xs font-medium text-muted-foreground";

/** 按钮变体到类名的映射；使用完整字面量而非拼接，防止构建器漏扫动态类名。 */
export const BUTTON_VARIANTS = {
  primary: "bg-primary text-primary-foreground hover:bg-primary/90 active:bg-primary/80",
  secondary: "bg-secondary text-secondary-foreground hover:bg-secondary/80 active:bg-secondary/70",
  outline: "border border-border bg-background text-foreground hover:bg-accent active:bg-accent/80",
  ghost: "bg-transparent text-foreground hover:bg-accent active:bg-accent/80",
  danger: "bg-destructive text-primary-foreground hover:bg-destructive/90 active:bg-destructive/80",
} as const;

/** 按钮尺寸到类名的映射。 */
export const BUTTON_SIZES = {
  sm: "px-2 py-1 text-xs gap-1",
  md: "px-3 py-1.5 text-sm gap-1.5",
  lg: "px-4 py-2 text-base gap-2",
  icon: "size-8 items-center justify-center p-0",
} as const;

/** 语义色调到徽标类名的映射。 */
export const BADGE_TONES = {
  neutral: "bg-muted text-muted-foreground",
  primary: "bg-primary/10 text-primary",
  success: "bg-[#2F9E66]/15 text-[#2F9E66]",
  warning: "bg-[#E8A55C]/20 text-[#B9762A]",
  danger: "bg-destructive/10 text-destructive",
} as const;

/** 状态点或边框使用的固定强调色：暖橙只用于命中或提醒，不随主题改变语义。 */
export const HIGHLIGHT_COLOR = "#E8A55C";
/** 成功语义色；NSH 默认主题没有 success 令牌，因此用固定值避免自定义令牌类告警。 */
export const SUCCESS_COLOR = "#2F9E66";
/** 警告语义色。 */
export const WARNING_COLOR = "#B9762A";
