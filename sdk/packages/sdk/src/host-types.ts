// @author kongweiguang

//! 宿主方法强类型映射：覆盖 host-methods.json 的 34 个方法，
//! 与 @runba/contracts 的 HostMethod 联合类型保持编译期一致；运行时测试再核对目录。

import type {
  CommandId,
  Context,
  HostMethod,
  Locale,
  MimeType,
  Permission,
  Platform,
  PluginId,
  ResourceHandle,
  Semver,
  Sha256,
  Uuid,
} from "./contracts.js";

export type EmptyArgs = Record<string, never>;

/** 剪贴板历史服务允许的 12 个操作，与 host-methods.json 和官方插件保持一致。 */
export type ClipboardHistoryOp =
  | "status"
  | "configure"
  | "list"
  | "favorite"
  | "pin"
  | "copy"
  | "paste"
  | "merge"
  | "remove"
  | "clear"
  | "pause"
  | "resume";

/** 固定操作顺序，供权限预检、测试和诊断核对协议覆盖面。 */
export const CLIPBOARD_HISTORY_OPS: readonly ClipboardHistoryOp[] = [
  "status",
  "configure",
  "list",
  "favorite",
  "pin",
  "copy",
  "paste",
  "merge",
  "remove",
  "clear",
  "pause",
  "resume",
];

export type ClipboardHistoryPayload = Readonly<Record<string, unknown>>;

/** 公开 SDK 的调用形状：payload 省略时按空对象发送，内部序列化为有界 JSON。 */
export interface ClipboardHistoryRequest {
  readonly op: ClipboardHistoryOp;
  readonly payload?: ClipboardHistoryPayload;
}

export type ClipboardHistoryResult = Readonly<Record<string, unknown>>;

export interface HostCallOptions {
  /** NSH host.call 等待毫秒；传 0 表示等待宿主回执。脚本侧由宿主超时控制。 */
  readonly timeoutMs?: number;
}

export interface HostMethodDefinitions {
  "app.info": { args: EmptyArgs; result: { version: Semver; platform: Platform } };
  "app.openUrl": { args: { url: string }; result: { opened: boolean } };
  "platform.info": { args: EmptyArgs; result: { platform: Platform; arch: string; locales: Locale[] } };
  "context.current": { args: EmptyArgs; result: { context: Context } };
  "command.invoke": { args: { pluginId: PluginId; commandId: CommandId }; result: EmptyArgs };
  "clipboard.readText": { args: EmptyArgs; result: { text: string | null } };
  "clipboard.writeText": { args: { text: string; sensitive?: boolean }; result: EmptyArgs };
  "clipboard.writeImage": { args: { handleId: Uuid; sensitive?: boolean }; result: EmptyArgs };
  "clipboard.writePng": { args: { base64: string; sensitive?: boolean }; result: EmptyArgs };
  "clipboard.subscribe": { args: EmptyArgs; result: { subscriptionId: Uuid } };
  "clipboard.unsubscribe": { args: { subscriptionId: Uuid }; result: EmptyArgs };
  "clipboard.history": { args: { op: ClipboardHistoryOp; payload: string }; result: { result: string } };
  "storage.get": { args: { key: string }; result: { value: string | null } };
  "storage.set": { args: { key: string; value: string }; result: EmptyArgs };
  "storage.delete": { args: { key: string }; result: EmptyArgs };
  "storage.list": { args: { prefix?: string }; result: { keys: string[] } };
  "files.pick": { args: { extensions?: string[] }; result: { handles: ResourceHandle[] } };
  "files.save": { args: { suggestedName: string; mime?: string }; result: { handle: ResourceHandle } };
  "files.readText": {
    args: { handleId: Uuid; maxBytes?: number };
    result: { text: string; truncated: boolean; size: number };
  };
  "files.readBytes": {
    args: { handleId: Uuid; offset?: number; maxBytes?: number };
    result: { base64: string; truncated: boolean; size: number };
  };
  "files.writeText": {
    args: { handleId: Uuid; text: string; append?: boolean };
    result: { written: number; sha256: Sha256 };
  };
  "files.writeBytes": {
    args: { handleId: Uuid; base64: string; append?: boolean };
    result: { written: number; sha256: Sha256 };
  };
  "network.fetch": {
    args: { url: string; method?: "GET" | "HEAD" };
    result: { status: number; mime: MimeType; text: string; truncated: boolean };
  };
  "random.bytes": { args: { length: number }; result: { base64: string; length: number } };
  "settings.get": { args: { key: string }; result: { value: string | null } };
  "settings.set": { args: { key: string; value: string }; result: EmptyArgs };
  "window.hide": { args: EmptyArgs; result: EmptyArgs };
  "window.detach": { args: EmptyArgs; result: EmptyArgs };
  "theme.current": { args: EmptyArgs; result: { dark: boolean } };
  "theme.subscribe": { args: EmptyArgs; result: { subscriptionId: Uuid } };
  "theme.unsubscribe": { args: { subscriptionId: Uuid }; result: EmptyArgs };
  "dialog.confirm": {
    args: { title: string; message: string; confirmLabel?: string; cancelLabel?: string };
    result: { confirmed: boolean };
  };
  "notification.show": { args: { title: string; body: string }; result: EmptyArgs };
  "logger.log": {
    args: { level: "debug" | "info" | "warn" | "error"; message: string };
    result: EmptyArgs;
  };
}

type RequiredKeys<T> = {
  [K in keyof T]-?: Record<string, never> extends Pick<T, K> ? never : K;
}[keyof T];

export type HasRequiredHostArgs<M extends HostMethod> = [RequiredKeys<HostMethodDefinitions[M]["args"]>] extends [never]
  ? false
  : true;

export type HostMethodArgs<M extends HostMethod> = HostMethodDefinitions[M]["args"];
export type HostMethodResult<M extends HostMethod> = HostMethodDefinitions[M]["result"];

export type HostMethodCallParameters<M extends HostMethod> = HasRequiredHostArgs<M> extends true
  ? [args: HostMethodArgs<M>, options?: HostCallOptions]
  : [argsOrOptions?: HostMethodArgs<M> | HostCallOptions, options?: HostCallOptions];

/** 编译期确认方法映射与契约 HostMethod 完全一致，避免新增目录方法时漏类型。 */
export type HostMethodDefinitionsCoverage =
  [keyof HostMethodDefinitions] extends [HostMethod]
    ? [HostMethod] extends [keyof HostMethodDefinitions]
      ? true
      : never
    : never;

export type ResourceInput = ResourceHandle | Uuid;
export type LoggerLevel = "debug" | "info" | "warn" | "error";

export interface FilesReadBytesResult {
  readonly bytes: Uint8Array;
  readonly base64: string;
  readonly truncated: boolean;
  readonly size: number;
}

export interface HostCallTimeoutOptions extends HostCallOptions {
  readonly timeoutMs?: number;
}

export interface ClipboardWriteOptions extends HostCallOptions {
  readonly sensitive?: boolean;
}

export interface StorageListOptions extends HostCallOptions {
  readonly prefix?: string;
}

export interface FilesPickOptions extends HostCallOptions {
  readonly extensions?: string[];
}

export interface FilesSaveOptions extends HostCallOptions {
  readonly mime?: string;
}

export interface FilesReadTextOptions extends HostCallOptions {
  readonly maxBytes?: number;
}

export interface FilesReadBytesOptions extends HostCallOptions {
  readonly offset?: number;
  readonly maxBytes?: number;
}

export interface FilesWriteOptions extends HostCallOptions {
  readonly append?: boolean;
}

export interface NetworkFetchOptions extends HostCallOptions {
  readonly method?: "GET" | "HEAD";
}

export interface DialogConfirmInput {
  readonly title: string;
  readonly message: string;
  readonly confirmLabel?: string;
  readonly cancelLabel?: string;
}

export interface NotificationShowInput {
  readonly title: string;
  readonly body: string;
}

export interface HostApi {
  call<M extends HostMethod>(
    method: M,
    ...params: HostMethodCallParameters<M>
  ): Promise<HostMethodResult<M>>;
  readonly app: {
    info(): Promise<{ version: Semver; platform: Platform }>;
    /** 请求宿主确认后打开 HTTPS 链接；用户取消返回 false，不会自动打开。 */
    openUrl(url: string, options?: HostCallOptions): Promise<boolean>;
  };
  readonly platform: {
    info(): Promise<{ platform: Platform; arch: string; locales: Locale[] }>;
  };
  readonly context: {
    current(): Promise<Context>;
  };
  readonly command: {
    invoke(pluginId: PluginId, commandId: CommandId, options?: HostCallOptions): Promise<void>;
  };
  readonly clipboard: {
    readText(options?: HostCallOptions): Promise<string | null>;
    writeText(text: string, options?: ClipboardWriteOptions): Promise<void>;
    writeImage(handle: ResourceInput, options?: ClipboardWriteOptions): Promise<void>;
    /** 直接复制插件生成的 PNG Base64；宿主校验体积/像素/PNG 数据后走 clipboard.write。 */
    writePng(base64: string, options?: ClipboardWriteOptions): Promise<void>;
    subscribe(options?: HostCallOptions): Promise<Uuid>;
    unsubscribe(subscriptionId: Uuid, options?: HostCallOptions): Promise<void>;
    /** 受控历史服务：需要 clipboard.watch 与宿主单独授权，返回解析后的结果对象。 */
    history<T = ClipboardHistoryResult>(
      request: ClipboardHistoryRequest,
      options?: HostCallOptions,
    ): Promise<T>;
  };
  readonly storage: {
    get(key: string, options?: HostCallOptions): Promise<string | null>;
    set(key: string, value: string, options?: HostCallOptions): Promise<void>;
    delete(key: string, options?: HostCallOptions): Promise<void>;
    list(prefixOrOptions?: string | StorageListOptions): Promise<string[]>;
  };
  readonly files: {
    pick(options?: FilesPickOptions): Promise<ResourceHandle[]>;
    save(suggestedName: string, options?: FilesSaveOptions): Promise<ResourceHandle>;
    readText(
      handle: ResourceInput,
      options?: FilesReadTextOptions,
    ): Promise<{ text: string; truncated: boolean; size: number }>;
    readBytes(handle: ResourceInput, options?: FilesReadBytesOptions): Promise<FilesReadBytesResult>;
    writeText(
      handle: ResourceInput,
      text: string,
      options?: FilesWriteOptions,
    ): Promise<{ written: number; sha256: Sha256 }>;
    writeBytes(
      handle: ResourceInput,
      data: string | Uint8Array,
      options?: FilesWriteOptions,
    ): Promise<{ written: number; sha256: Sha256 }>;
  };
  readonly network: {
    fetch(
      url: string,
      options?: NetworkFetchOptions,
    ): Promise<{ status: number; mime: MimeType; text: string; truncated: boolean }>;
  };
  readonly random: {
    bytes(length: number, options?: HostCallOptions): Promise<Uint8Array>;
    bytesBase64(length: number, options?: HostCallOptions): Promise<string>;
  };
  readonly settings: {
    get(key: string, options?: HostCallOptions): Promise<string | null>;
    set(key: string, value: string, options?: HostCallOptions): Promise<void>;
  };
  readonly window: {
    hide(options?: HostCallOptions): Promise<void>;
    detach(options?: HostCallOptions): Promise<void>;
  };
  readonly theme: {
    current(options?: HostCallOptions): Promise<boolean>;
    subscribe(options?: HostCallOptions): Promise<Uuid>;
    unsubscribe(subscriptionId: Uuid, options?: HostCallOptions): Promise<void>;
  };
  readonly dialog: {
    confirm(input: DialogConfirmInput, options?: HostCallOptions): Promise<boolean>;
  };
  readonly notification: {
    show(input: NotificationShowInput, options?: HostCallOptions): Promise<void>;
  };
  readonly logger: {
    log(level: LoggerLevel, message: string, options?: HostCallOptions): Promise<void>;
    debug(message: string, options?: HostCallOptions): Promise<void>;
    info(message: string, options?: HostCallOptions): Promise<void>;
    warn(message: string, options?: HostCallOptions): Promise<void>;
    error(message: string, options?: HostCallOptions): Promise<void>;
  };
}

/** 供工具与插件复写类型时引用；运行时目录仍以 @runba/contracts 为准。 */
export type HostPermissionName = Permission;
