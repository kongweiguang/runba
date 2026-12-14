<!-- @author kongweiguang -->

# Runba 协议 v1 简明参考

本文件是离线开发套件内的速查说明，不替代唯一来源：完整结构见 `sdk/schema/v1/runba.schema.json`，权限与宿主方法目录见 `sdk/data/v1/permissions.json`、`sdk/data/v1/host-methods.json`，生成类型与校验器见 `@runba/contracts` 与 `sdk/dist/`。协议冻结版本为 `schemaVersion: 1` / `apiVersion: 1`，不要在 v1 内扩展未知字段。

## 清单 `plugin.json`

`.runba` 包根部为 `plugin.json`，可包含 `icon.png`/`icon.webp`、`dist/*.js`、`assets/`、`locales/`、`README.md`。插件 ID 为 3–64 字符小写反向域名；版本与宿主下限为严格 SemVer；`entry` 必须在 `dist/` 下且为 `.js`，不接受 `.map` 或 `.nshc`。

| 运行时 | 入口/命令 | 说明 |
|---|---|---|
| `action` | 无入口；命令 `mode: "action"`，声明 1–4 个 `open-url`/`copy-text` 动作 | 不执行代码，权限必须为空 |
| `script` | `entry` 必需；命令 `mode: "instant"` 或 `"action"` | 打包为自包含全局 JS，由 QuickJS 工作进程加载 `globalThis.runbaMain` |
| `nsh` | `entry` 必需；`instantEntry` 可选且必须与 `entry` 不同；命令 `mode: "view"` 或 `"instant"` | 界面走 NSH AppView，instant 命令走隔离脚本；存在 instant 命令时必须声明 `instantEntry` |

字段要点：`name`/`author` 1–64 字符；`description` 1–512 单行；`platforms` 为 `windows`/`macos`/`linux` 的非空唯一子集；`commands` 1–64 项，命令 ID 小写连字符且插件内唯一；`accepts` 为非空唯一上下文种类，非 instant 可含 `empty`，instant 不得含；命令级 `permissions` 只能收窄清单权限，省略时继承。路径拒绝绝对路径、`..`、反斜杠、冒号、保留设备名与超长（上限 200）。

## 权限

权限目录（`sdk/data/v1/permissions.json`）列出确认时机与执行位置。常用权限：

- `storage`（安装确认，插件隔离数据）、`settings`（插件设置命名空间）
- `clipboard.read`（首次使用，仅焦点时读当前文本）、`clipboard.write`（安装确认，纯文本/受控图片）、`clipboard.watch`（首次使用，必须同时声明 `clipboard.read`）
- `files.open` / `files.save`（用户逐次选择，通过受控句柄读写）
- `network:api.example.com` / `network:*.example.com`（安装确认，仅 HTTPS，禁止本地/私有地址）
- `command.invoke:<目标插件ID>`（安装确认，禁止指向自身）、`window`、`dialog`、`notification`、`random`

`shell`、`exec`、`process`、`native`、`admin`、`root`、`filesystem` 等危险入口与未知权限会被拒绝。插件只能通过受控方法访问能力，不能提供路径、Shell、原生库或提权入口。`clipboard.watch` 的变更事件只是最小通知，不承诺完整历史。

## 上下文与结果

上下文 `Context` 是带 `kind` 的封闭联合：`empty`、`text`、`json`、`number`、`date`、`expression`、`color`、`url`、`image`、`file`、`files`。资源 `ResourceHandle` 只暴露 ID、种类、展示文件名、MIME、大小、可选 SHA-256 与来源，没有文件路径；文件读写只能通过 `files.readText`/`readBytes`/`writeText`/`writeBytes` 的句柄调用。

搜索结果 `ResultSet` 的条目有稳定 ID（如 `plugin:<pluginId>:<commandId>`）、标题、来源、匹配范围与宿主/插件动作；命令输出 `Output` 的 `kind` 为 `none`/`text`/`items`，`items` 每行可带 `sensitive` 标记与受控动作。`sensitive` 内容不得写入日志、历史或诊断。

动作限于 `open-url`（HTTPS）、`copy-text`、`invoke-command`（插件只能指向自己的命令）；`open-path`/`reveal-path`/`launch-app`（含结构化参数）只允许宿主结果使用。

## 请求、响应与取消

请求字段包含 `requestId`、`instanceId`、`generation`、`pluginId`、`commandId`、`context`、可选 `timeoutMs`/`locale`。响应状态为 `ok`/`error`/`cancelled`，必须与请求的请求 ID、实例 ID、代次一致；`cancel` 原因有 `user`/`timeout`/`superseded`/`shutdown`。宿主用实例代次丢弃迟到回调；单文档校验不能替代运行时存活检查。错误响应含稳定 `code`、单行说明与可选 `retryable`。

## 宿主方法

插件通过唯一受控信封 `HostCall` / `HostCallResult` 调用宿主，方法集合与参数/结果字段见 `sdk/data/v1/host-methods.json`。常用分组：`app.info`、`platform.info`、`context.current`、`theme.current/subscribe/unsubscribe`、`window.hide/detach`、`logger.log`；`storage.get/set/delete/list`、`settings.get/set`；`clipboard.readText/writeText/writeImage/subscribe/unsubscribe/history`；`files.pick/save/readText/readBytes/writeText/writeBytes`；`network.fetch`（仅宿主按授权域名执行 GET/HEAD）；`random.bytes`；`dialog.confirm`；`notification.show`；`command.invoke`。每次调用都带 `requestId` 并与当前请求实例/代次绑定；未授权、未知方法、参数越界分别返回稳定错误码。

## SDK 与 UI

- `@runba/sdk`：`defineCommand`、`createSDK`、类型化 `host` 调用、上下文读取、权限门、取消令牌、敏感值、错误归一、生命周期与事件。`script` 与 NSH `instantEntry` 只用根入口；`nsh` 视图使用 `@runba/sdk/nsh`。
- `@runba/ui`：面向 NSH 0.9 的 TSX 组件库，覆盖 `Page`、`List`、`Grid`、`Detail`、`Form`、`ActionPanel`、`SearchBar`、`TextField`、`TextArea`、`CodeEditor`、`Image`、`Markdown`、`Table`、`Toast`、`Dialog`、`EmptyState`、`ErrorState` 等；不依赖 DOM 或第三方运行时依赖。
- `script` 插件构建后必须是单个自包含全局脚本：不能含顶层 `import/export`、Node 内建模块、`nsh`、DOM、`fetch`/定时器或 `.nshc` 字节码。
- `nsh` 构建必须由真实 `nsh 0.9.0 build` 完成，`nsh.json` 的 `capabilities.host` 只能为 `["runba.host"]`，包内只保留纯 JS 入口，不包含 `.nshc`、`.map`、`app.json`。

完整 API 说明见 `sdk/packages/sdk/README.md`、`sdk/packages/ui/README.md`、`sdk/packages/cli/README.md`；协议校验以 `@runba/contracts` 的 `validate*` 函数为准。
