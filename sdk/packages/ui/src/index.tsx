// @author kongweiguang
// @runba/ui 根入口：集中导出真实 NSH 0.9 TSX 组件、主题与键盘纯函数。
export { runbaTheme, applyRunbaTheme } from "./theme";

export {
  Button,
  IconButton,
  Badge,
  Card,
  Kbd,
  HighlightText,
} from "./primitives";
export type {
  ButtonVariant,
  ButtonSize,
  ButtonProps,
  IconButtonProps,
  BadgeTone,
  BadgeProps,
  CardProps,
  KbdProps,
  TextRange,
  HighlightTextProps,
} from "./primitives";

export { CopyButton, CopyField } from "./tools";
export type { CopyButtonProps, CopyFieldProps } from "./tools";

export { Page, FormField, Detail, Form, ActionPanel } from "./layout";
export type {
  PageProps,
  FormFieldProps,
  DetailItem,
  DetailProps,
  FormProps,
  ActionItem,
  ActionPanelProps,
} from "./layout";

export {
  TextField,
  TextArea,
  SearchBar,
  CodeEditor,
  SegmentedControl,
  Tabs,
  SelectField,
  CheckboxField,
  SwitchField,
  SliderField,
} from "./controls";
export type {
  TextFieldProps,
  TextAreaProps,
  SearchBarProps,
  CodeEditorProps,
  SegmentItem,
  SegmentedControlProps,
  TabItem,
  TabsProps,
  SelectFieldProps,
  CheckboxFieldProps,
  SwitchFieldProps,
  SliderFieldProps,
} from "./controls";

export {
  EmptyState,
  ErrorState,
  LoadingState,
  Toast,
  ToastHost,
  createToastController,
  Dialog,
  confirmDialog,
} from "./feedback";
export type {
  LoadingStateProps,
  EmptyStateProps,
  ErrorStateProps,
  ToastTone,
  ToastOptions,
  ToastItem,
  ToastController,
  ToastProps,
  ToastHostProps,
  DialogProps,
  ConfirmDialogOptions,
} from "./feedback";

export {
  List,
  VirtualList,
  Grid,
  Table,
  TreeView,
  Image,
  Markdown,
  DropZone,
} from "./content";
export type {
  ErrorInput,
  ErrorInputObject,
  ListRenderState,
  ListProps,
  GridProps,
  TableColumn,
  TableProps,
  TreeViewProps,
  ImageProps,
  MarkdownProps,
  DroppedPayload,
  DropZoneProps,
} from "./content";

export { nextListIndex, nextGridIndex, readItemKey } from "./keyboard";
export type { ListNavKey, GridNavKey } from "./keyboard";

export type { TreeItem, TreeEntry } from "nsh/base";
