// @author kongweiguang
// Runba 公开 UI 的主题预设与运行时应用入口；仅使用 NSH 主题令牌，不依赖 DOM 或全局样式表。
import { setTheme, type Theme } from "nsh";

/**
 * Runba 石墨深色 / 暖白浅色主题，对应《界面设计》的色彩基线。
 * 只覆盖 shadcn 标准令牌，原因是插件 `nsh.json` 默认只生成这些令牌的声明，
 * 避免组件依赖消费方未声明的自定义类名而触发 `nsh build` 未知类告警。
 */
export const runbaTheme: Theme = {
  cssVars: {
    theme: {
      radius: "10px",
    },
    light: {
      background: "#FAFAFB",
      foreground: "#1B1C20",
      card: "#FFFFFF",
      "card-foreground": "#1B1C20",
      popover: "#FFFFFF",
      "popover-foreground": "#1B1C20",
      primary: "#526DFF",
      "primary-foreground": "#FFFFFF",
      secondary: "#F0F1F5",
      "secondary-foreground": "#1B1C20",
      muted: "#F2F3F6",
      "muted-foreground": "#6B6E78",
      accent: "#ECEEF4",
      "accent-foreground": "#1B1C20",
      destructive: "#D93B45",
      border: "#E3E5EB",
      input: "#D6D9E2",
      ring: "#526DFF",
      "chart-1": "#526DFF",
      "chart-2": "#E8A55C",
      "chart-3": "#3E8E7E",
      "chart-4": "#9B6BCF",
      "chart-5": "#C85A72",
      sidebar: "#F4F5F8",
      "sidebar-foreground": "#1B1C20",
      "sidebar-primary": "#526DFF",
      "sidebar-primary-foreground": "#FFFFFF",
      "sidebar-accent": "#EAECF2",
      "sidebar-accent-foreground": "#1B1C20",
      "sidebar-border": "#E3E5EB",
      "sidebar-ring": "#526DFF",
    },
    dark: {
      background: "#1B1C20",
      foreground: "#F5F6F8",
      card: "#25272D",
      "card-foreground": "#F5F6F8",
      popover: "#2A2C33",
      "popover-foreground": "#F5F6F8",
      primary: "#526DFF",
      "primary-foreground": "#FFFFFF",
      secondary: "#2F3138",
      "secondary-foreground": "#F5F6F8",
      muted: "#2B2D33",
      "muted-foreground": "#A6A9B3",
      accent: "#30323A",
      "accent-foreground": "#F5F6F8",
      destructive: "#F0646D",
      border: "#3A3D46",
      input: "#3F424C",
      ring: "#8C9DFF",
      "chart-1": "#7D92FF",
      "chart-2": "#E8A55C",
      "chart-3": "#57B3A0",
      "chart-4": "#B58AE6",
      "chart-5": "#E07A90",
      sidebar: "#202227",
      "sidebar-foreground": "#F5F6F8",
      "sidebar-primary": "#526DFF",
      "sidebar-primary-foreground": "#FFFFFF",
      "sidebar-accent": "#2E3038",
      "sidebar-accent-foreground": "#F5F6F8",
      "sidebar-border": "#3A3D46",
      "sidebar-ring": "#8C9DFF",
    },
  },
};

// 记录当前由本模块应用的主题，清理时只在仍是同一次应用时恢复内置主题，避免误清掉后来者的覆盖。
let appliedTheme: Theme | null = null;

/**
 * 在独立页面或示例中应用 Runba 主题；宿主下发主题覆盖时仍以宿主为准。
 * 返回清理函数而不是自动恢复，原因是插件应在启动阶段显式决定主题生命周期，
 * 避免组件挂载顺序不同导致主题被意外重置为内置默认值。
 */
export function applyRunbaTheme(theme: Theme | null = runbaTheme): () => void {
  appliedTheme = theme;
  setTheme(theme);
  return () => {
    if (appliedTheme === theme) {
      appliedTheme = null;
      setTheme(null);
    }
  };
}
