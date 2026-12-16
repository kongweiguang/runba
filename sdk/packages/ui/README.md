<!-- @author kongweiguang -->
# @runba/ui

Runba 插件公开 UI 组件库，版本 **0.1.0**。面向 **NSH 0.9.0 TSX 运行时**，使用真实 `View` / `Text` / `List` / `Image` 与 `nsh/base` 行为组件实现，不使用 DOM、HTML、WebView 或占位假控件。

- 运行时代码只依赖 NSH 提供的 `nsh` 与 `nsh/base` 模块，不引入第三方 npm 依赖。
- 源码以 TSX 形式发布，直接由插件的 `nsh build` 编译；同时 `npm run build` 生成 `dist/*.d.ts` 供 TypeScript 检查。
- 组件不读取系统剪贴板、不联网、不申请权限；复制、文件、网络等敏感能力由插件经 `@runba/sdk` / `host.call("runba.host", ...)` 显式调用，再把回调交给 UI。

> CLI 同时开发中：`runba` 模板可直接把 `@runba/ui` 写入插件依赖并从 `@runba/ui` 导入；本地开发可用 `nsh.json` 的 `resolve.alias` 指向本包源码，或把本包作为 npm 依赖安装到插件工程。

## 快速开始

```tsx
// App.tsx
import { mount } from "nsh";
import {
  CopyField,
  Form,
  Page,
  ToastHost,
  applyRunbaTheme,
  createToastController,
} from "@runba/ui";

applyRunbaTheme();

function App() {
  const toasts = createToastController();
  // 真实插件把 text 交给 @runba/sdk 的 clipboard.writeText；示例只演示成功后的反馈。
  const copy = async (_text: string) => {
    toasts.success("已复制");
  };
  return (
    <Page title="JSON 编辑器" subtitle="格式化、压缩与校验">
      <Form onSubmit={() => toasts.info("已格式化")} submitLabel="格式化">
        <CopyField label="结果" value={'{"a":1}'} onCopy={copy} />
      </Form>
      <ToastHost controller={toasts} />
    </Page>
  );
}
mount(App);
```

### 主题配置

`@runba/ui` 只使用 shadcn 标准主题令牌（`background`、`foreground`、`card`、`primary`、`muted`、`border`、`ring` 等），因此宿主切换亮暗外观时组件自动跟随。

1. **推荐**：把包内 `theme.json` 的内容写入插件 `nsh.json` 的 `"theme"` 字段（石墨深色 `#1B1C20` / 暖白浅色 `#FAFAFB` / 主色 `#526DFF`）。
2. 独立页面或示例可在启动时调用 `applyRunbaTheme()`；它调用 NSH `setTheme`，返回清理函数恢复内置主题。宿主下发的 `set_theme_json` 覆盖仍优先于插件主题。
3. 不要在组件中硬编码亮暗判断；需要读取主题值时使用 NSH 的 `token()`（由宿主和 `nsh.json` 决定），本库内部只对“命中高亮暖橙 `#E8A55C`”和成功/警告固定语义色使用固定值，因为默认主题没有对应令牌。

## 组件总览

计划第五节要求的全部组件均已导出：

| 组件 | 作用 | 关键能力 |
|---|---|---|
| `Page` | 插件页面外壳 | 标题、副标题、返回、头部操作区、滚动/固定内容区、页脚、安全区、加载/状态 |
| `List` | 虚拟列表 | 原生 NSH `List` 回收、键盘上下/Home/End、稳定键值、空/加载/错误重试、下拉刷新、按需滚入视口 |
| `Grid` | 虚拟网格 | 基于原生 `List` 的 `numColumns` 虚拟化、二维方向键（保持列、末行就近）、跨组选择 |
| `Detail` | 键值详情 | 多行标签/值、等宽值、可复制项（由插件提供复制回调）、空态 |
| `Form` | 表单容器 | 标题/说明、字段区、提交/重置操作、忙碌与错误/状态提示 |
| `ActionPanel` | 操作面板 | 主/次/危险/幽灵操作、禁用与忙碌态、快捷键提示、纵向/横向排列 |
| `SearchBar` | 搜索输入 | 清除按钮、焦点内方向键导航回调、加载指示、提交 |
| `TextField` | 单行输入 | 标签/提示/错误、前后缀/插槽、清除、掩码与显示切换、复制/粘贴/组合输入透传 |
| `TextArea` | 多行输入 | 标签/提示/错误、自动增高并限制最大高度、字数上限、只读 |
| `CodeEditor` | 代码编辑器 | 基于 `nsh/base` 的 `Editor`：语法高亮、行号、折叠、诊断、搜索、只读/软换行 |
| `Image` | 图片展示 | 加载/失败/重试、`objectFit`、圆角、宽高比、替代文本 |
| `Markdown` | Markdown 文档 | 基于 `nsh/base` 的 `TextView`：选择复制、链接回报、代码块、流式/空内容回退 |
| `Table` | 虚拟化数据表格 | 基于 `nsh/base` `DataTable` 的双向虚拟化、列宽/对齐/自定义渲染、行选择与键盘导航、空/加载/错误重试 |
| `Toast` / `ToastHost` | 轻提示 | `createToastController()` 管理队列、自动消失、语气图标、操作按钮、底层 `ToastStack` |
| `Dialog` | 模态对话框 | 基于 `nsh/base` 的 `Dialog`：标题/说明/页脚、Esc/遮罩关闭、焦点回归由原生处理 |
| `EmptyState` | 空态 | 图标、标题、说明、主/次操作 |
| `ErrorState` | 错误与重试 | 标题/原因/错误码/详情、重试/次要操作（重新加载、禁用等由调用方提供） |

工具插件常用补充组件：

| 组件 | 用途 |
|---|---|
| `Button` / `IconButton` | 统一变体与尺寸的真实按钮，保留原生按压/键盘/禁用/选中语义 |
| `Badge` / `Card` / `Kbd` | 状态标签、表面容器、快捷键提示 |
| `FormField` | 字段标签、必填、提示与错误包装，供任意输入控件使用 |
| `SegmentedControl` | 基于 `ToggleGroup`/`Toggle` 的分段选择（模式、字符集等） |
| `Tabs` | 基于 `Tabs`/`Tab` 的页签与键盘方向键切换 |
| `SelectField` / `CheckboxField` / `SwitchField` / `SliderField` | 基于 `nsh/base` 的表单控件包装（密码长度、易混淆字符、排除项等） |
| `TreeView` | 基于 `nsh/base` `Tree` 的虚拟树，适合 JSON 树/文件夹层级 |
| `DropZone` | 真实文件拖放区（`onFileDrop`），回调交给插件处理文件读取/句柄授权 |
| `CopyButton` / `CopyField` | 带成功/失败反馈的复制按钮与只读结果展示，复制动作由插件注入真实回调 |
| `HighlightText` | 命中区间暖橙色高亮，供搜索/匹配结果复用 |
| `LoadingState` | 真实 `Progress` 的不确定加载态 |
| `confirmDialog()` | 基于 `AlertDialog.show` 的原生确认对话框 Promise 封装 |

## 键盘、焦点与虚拟列表

- `List` 与 `Grid` 默认注册 `keymap` 方向键导航（`when: "notEditing"`）：上下/Home/End 移动选择，`Grid` 支持左右二维移动，`Enter` 触发 `onActivate`。输入框获得焦点时不会抢方向键与回车的编辑行为。
- 搜索框场景把 `SearchBar.onNavigate` 接到自己的选择状态即可在输入焦点内用上下方向键移动结果；`SearchBar` 仅在获得焦点且提供 `onNavigate` 时临时绑定按键，避免全局抢占。
- 选择按稳定键值保存（默认读取对象的 `id` / `key`，否则用索引）；列表数据替换后不会把旧选中项误激活为其他条目，选中项消失时 `Enter` 不执行动作。
- 行单元由 NSH 原生 `List` 回收，不要在 `renderItem` 内创建持久信号；每个条目的临时状态放进数据对象或按 ID 保存在外层 `signal` 中。
- `Dialog` / `ToastStack` / `List` 的焦点与键盘由 NSH 原生组件负责；`nsh/base` 的 `Dialog` 会在关闭时把焦点还给触发控件，`ToastStack` 支持 `Esc` 取消。
- `List` / `Grid` 的虚拟化直接来自 NSH 原生 `List`（`estimatedItemSize`、`keyExtractor`、`onLoadMore`、`refreshing`/`onRefresh`），长列表只挂载视口附近与测过的行；`Table` 直接复用 `nsh/base` `DataTable` 的双向虚拟化与键盘选择，`TreeView` 复用 `Tree` 的折叠虚拟化。

## 工具插件组合建议

- **计算稿纸**：`Page` + `SearchBar`/`TextArea`（多行表达式）+ `CopyField`（结果）+ `List`（历史）+ `ActionPanel`（复制/清空）。
- **编码小助手**：`Page` + `SegmentedControl`（输入/输出模式）+ `Tabs`（编码类型）+ `TextArea` + `CopyButton` + `List`（批量错误行）。
- **随机密码**：`Page` + `SliderField`（长度）+ `SwitchField`/`CheckboxField`（字符集、排除易混淆）+ `TextField masked revealable` + `CopyButton`（不写入历史）。
- **JSON 编辑器**：`Page` + `ActionPanel`（格式化/压缩/校验/导入/导出）+ `CodeEditor`（诊断定位）+ `TreeView`（树形折叠）+ `ErrorState` + `DropZone`。
- **二维码工具**：`Page` + `TextField` + `SliderField`（尺寸）+ `ColorPicker` 由插件用 `nsh/base` 组合 + `Image`（预览）+ `Grid`/`List`（批量结果）+ `DropZone`。
- **剪贴板历史**：`Page` + `SearchBar` + `Tabs`（全部/文本/图片/文件/收藏）+ `List`（虚拟列表、置顶/收藏标记）+ `Detail`/`Image`（预览）+ `ActionPanel`。

## 导出清单

```ts
// 主题
runbaTheme, applyRunbaTheme

// 基础
Button, IconButton, Badge, Card, Kbd, HighlightText
// 布局
Page, Detail, Form, FormField, ActionPanel
// 输入与选择
TextField, TextArea, SearchBar, CodeEditor, SegmentedControl, Tabs,
SelectField, CheckboxField, SwitchField, SliderField
// 内容
List, VirtualList, Grid, Table, TreeView, Image, Markdown, DropZone
// 反馈
EmptyState, ErrorState, LoadingState, Toast, ToastHost,
createToastController, Dialog, confirmDialog
// 工具
CopyButton, CopyField
// 键盘/键值工具
nextListIndex, nextGridIndex, readItemKey
```

所有导出都从 `@runba/ui` 根入口获取；同时提供 `@runba/ui/theme.json`（主题 JSON，不能作为 JS import）和包本身 `package.json`。

## 示例与本地验证

`examples/gallery/App.tsx` 覆盖主要组件与主题、焦点、虚拟列表、错误重试、Toast/Dialog；`examples/consumer/App.tsx` 通过真实包入口导入，用于验证打包后的消费。

```powershell
# 本机 NSH 0.9.0 CLI 不在 PATH 时通过 NSH_BIN 指定
$env:NSH_BIN = 'C:\Users\24052\AppData\Local\Temp\nsh-0.9.0\nsh\bin\nsh.exe'
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\ui
npm run typecheck   # 用已安装 NSH 0.9 CLI 离线生成声明到 .tmp/nsh-types 后做严格类型检查
npm test            # 通过 `nsh test` 运行真实 headless TSX 交互测试
npm run build       # tsc 声明输出 + `nsh build` 编译示例与真实包消费工程
npm run pack        # 生成 npm tarball，核对文件清单，解包后做 NSH 构建与 tsc 消费者类型检查
npm run verify      # 依次执行上述四项
```

开发约定：

- 仓库不提交整套生成的 NSH 声明。`npm run typecheck`、`build`、`pack` 会调用已安装的 NSH 0.9.0 CLI，通过 `nsh init --template ts` 在忽略目录 `.tmp/nsh-types/` 离线生成声明，供本地 TypeScript 5.9 与解包消费者检查使用；消费者工程仍使用自己的 `.nsh/types`。
- `nsh build`/`nsh test` 使用真实 NSH 编译器；类型检查使用 TypeScript 5.9（NSH 0.9 的 `nsh check` 需要联网下载 TS 7，离线环境不可用）。
- 所有手写源码与文档带 `@author kongweiguang` 署名，函数带中文原因注释。
- 未覆盖范围：本包不实现宿主主题下发、剪贴板/文件/网络权限调用、插件业务逻辑与视觉截图验收；这些由宿主、`@runba/sdk`、插件任务和主控验收负责。
