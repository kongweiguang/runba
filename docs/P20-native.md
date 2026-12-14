<!-- @author kongweiguang -->

# P20 原生后端与桌面接线：受控监听、系统密钥、自动粘贴与文件写回

2026-12-14 · 工作区 [项目入口](../AGENTS.md) · [实施计划](../../docs/实施计划.md) · [实施进度](../../docs/实施进度.md) · [P20 宿主契约](P20.md)

本文件记录 P20k 交付的原生后端与 P20m 完成的桌面正式接线。P20m 已把历史端口注入 `PluginHostConfig`，接通 Windows 文件列表写回，并把隔离根固定为拒绝/隔离端口；实际系统监听仍由 P20h 服务在用户单独授权后驱动。

## 一、交付物与边界

| 路径 | 作用 |
|---|---|
| `history/mod.rs` | 组装生产 `ClipboardHistoryHostConfig` 的入口 `system_history_config()` 与采集上限常量 |
| `history/event_source.rs` | 实现 P20h `ClipboardHistoryEventSource`；会话代次、睡眠过滤、迟到事件丢弃与图片/文本/文件校验 |
| `history/key_service.rs` | 实现 P20h `ClipboardHistoryKeyService`；平台凭据库保存 32 字节密钥与 XChaCha20-Poly1305 AEAD |
| `history/auto_paste.rs` | 实现 P20h `ClipboardAutoPasteBackend`；只向明确前台交互目标发送 Ctrl+V，失败返回错误由 P20h 退回复制 |
| `history/native/` | 主仓 workspace 成员 `runba-clipboard-native`：集中 Windows FFI 与无系统依赖的明确回退；独立成员保证桌面主 crate 继续 `#![forbid(unsafe_code)]` |
| `launcher/native_services/mod.rs` | 增加 `pub(crate) mod history` 与按存储环境选择的 `history_config(environment)`；Test 固定返回全拒绝默认配置 |
| `launcher/native_services/clipboard.rs` | `ClipboardBackend::write_files`：校验历史文件路径并写入 Windows `CF_HDROP`，支持敏感标记；其他平台明确 unsupported |
| `launcher/plugins.rs` | `initialize_services` 按 `paths.environment()` 为 `PluginHostConfig.clipboard_history` 注入端口 |
| `Cargo.toml` / `crates/desktop/Cargo.toml` / `Cargo.lock` | 纳入辅助 crate 与生产依赖（`keyring`、`chacha20poly1305`、`getrandom`、`zeroize`、`runba-clipboard-native`），刷新根锁确保 `--locked` |
| `docs/P20-native.md` | 本说明 |

桌面主 crate 仍为 `#![forbid(unsafe_code)]`，Win32 裸指针、剪贴板内存映射、窗口过程和 `SendInput` 只在独立辅助 crate；辅助 crate 不保存插件 ID、历史正文或日志。

## 二、行为保证与桌面生命周期

- **默认关闭、授权后才监听**：`ClipboardHistoryHostConfig` 默认全部安全拒绝；`history_config(StorageEnvironment::Test)` 固定返回默认拒绝配置，不启动监听、不访问凭据库、不查询前台窗口。只有 `Development`/`Production` 注入惰性生产适配器；构造不创建窗口/线程、不读剪贴板、不访问系统密钥、不发送输入。P20h 只有在当前活请求携带有效 `clipboard.watch` 且用户调用 `configure({enabled:true})` 建立单独授权后才调用事件源 `start`。
- **停用、撤权与暂停**：P20h `configure({enabled:false})`、插件停止/禁用/卸载/撤权（`HostServiceStack::revoke_plugin`）与 `pause` 调用事件源 `stop`。适配器先递增代次、清除接收端，再同步停止平台线程并 `join`，迟到事件按代次丢弃；`resume` 重新核验活请求授权后才重启。停止失败由 P20h 保留 `sourceStopPending` 并拒绝新授权/残留事件。
- **正常退出与恢复重启**：`LivePlugins::shutdown`/`release_for_restore` 通过 `PluginHostEngine::shutdown()` 先 `begin_shutdown()`（避免停止回调清空已授权持久化配置）再停止事件源；P20h 退出流程不删除历史文件。正常重启或数据库恢复后重新 `initialize_services`，按同一环境重新注入配置，P20h 从加密文件加载已授权配置，插件再次以有效授权调用 `status` 后才恢复监听。桌面测试与验收示例全部使用 `StorageEnvironment::Test`，因此固定走拒绝端口。
- **睡眠与唤醒**：Windows 隐藏顶层窗口接收 `WM_POWERBROADCAST`，挂起时上报 `Suspend` 并暂停读取剪贴板，恢复时上报 `Resume` 且不主动读取当前剪贴板；P20h 复核状态与授权后恢复采集。
- **敏感格式与来源排除**：读取正文前先枚举格式；识别到排除格式时返回 `sensitive=true` 且 `content=None`，不把密码管理器内容读入宿主内存。来源应用名取前台窗口进程映像文件名（不含窗口标题），`excludedApps` 由 P20h 按统一归一化规则匹配。
- **内容上限**：文本、文件、图片超限整体跳过，不截断正文、不返回残缺文件列表或坏图。
- **自动粘贴回退**：只有存在明确、可见、启用的其他进程前台窗口且不是桌面壳/锁屏类窗口时才报告可用并发送一次 Ctrl+V；发送前再次核对前台目标未变化。没有目标、目标切换或 `SendInput` 未完整发送时返回错误，P20h 先复制成功并返回 `mode="copied"`、`fallback=true`。
- **文件复制写回**：历史文件条目的 `copy`/`paste` 先校验非空、最多 100 项、路径为绝对路径、UTF-8、长度上限内且当前存在；Windows 打开剪贴板、清空后以 `CF_HDROP` 写回宽字符文件列表，敏感时补排除格式，失败清空避免未标记残留；错误不回显真实路径。其他平台明确返回 `unsupported`，不假装成功。
- **不泄漏内容**：错误消息和状态提示不包含历史正文、文件真实路径或密钥；正常采集路径不写剪贴板正文日志。

## 三、Windows 正式实现

### 1. 事件源

1. `start` 在用户授权后启动独立线程，注册唯一窗口类并创建不可见、未 `ShowWindow` 的顶层 `WS_POPUP` 窗口（不是收不到系统电源广播的 `HWND_MESSAGE`）。
2. 注册 `AddClipboardFormatListener`，等待注册完成后 `start` 才返回成功；`stop` 投递专用退出消息并同步 `join`，线程退出时依次 `RemoveClipboardFormatListener`、`DestroyWindow`、`UnregisterClassW`。
3. `WM_CLIPBOARDUPDATE` 到达时打开剪贴板（有限重试）读取一次快照，不轮询、不定时读取；`WM_POWERBROADCAST` 只处理挂起/恢复，睡眠期间忽略更新。
4. 读取优先级：文件列表（`CF_HDROP`）→ Unicode 文本（`CF_UNICODETEXT`）→ 图片（注册格式 `PNG`/`image/png`，否则 `CF_BITMAP` 经 GDI 转 RGBA，否则常见 24/32 位 `CF_DIB`/`CF_DIBV5` 解析）。
5. 来源进程由 `GetForegroundWindow` → `GetWindowThreadProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` → `QueryFullProcessImageNameW` 取得，只保留进程文件名。

### 2. 系统密钥与认证加密

- `keyring = "=4.2.0"` 默认 `v1` 平台存储：Windows Credential Manager（服务 `Runba.ClipboardHistory`、账号 `history-key-v1`）、macOS Keychain、Linux Secret Service。构造不访问凭据库；`status()` 探测已有密钥或缺失状态，不主动写新凭据；首次 `seal` 缺少密钥时生成并保存成功后才缓存。
- AEAD 使用 `XChaCha20-Poly1305`（`chacha20poly1305 = "=0.11.0"` 启用 `zeroize`），每次加密独立 24 字节随机 nonce（`getrandom = "=0.3.4"`），输出 `[1 字节版本=1][24 字节 nonce][密文+16 字节 tag]`，AAD 原样参与认证；缓存密钥、临时副本和加密器由 `zeroize = "=1.9.2"` 清理。
- 凭据库不可用、密钥格式错误、写入/随机源失败或解密失败时返回稳定错误，P20h 只保留会话并保留原密文，绝不写明文历史文件。

### 3. 自动粘贴与文件写回

- 自动粘贴目标必须存在、不是桌面壳窗口、不是当前 Runba 进程、可见且启用、窗口类不属于 `Progman`/`WorkerW`/`Shell_TrayWnd`/`Shell_SecondaryTrayWnd`/`LockApp` 等；发送前复核同一目标仍是前台窗口，再发送 Ctrl 按下、V 按下、V 抬起、Ctrl 抬起四条事件并要求完整注入。不调用 `SetForegroundWindow`、不附加输入线程、不提权。
- 文件写入使用 `clipboard-win` 的安全封装在当前打开的剪贴板上清空并写入 `CF_HDROP`；敏感标记在持有剪贴板时追加零值 DWORD 排除格式，失败则清空且返回错误。

## 四、敏感格式与上限

读取前识别的排除格式（名称不区分大小写）：

| 格式 | 处理 |
|---|---|
| `ExcludeClipboardContentFromMonitorProcessing`、`Clipboard Viewer Ignore`、`org.nspasteboard.ConcealedType`、`org.nspasteboard.TransientType`、`application/x-openpgp-passphrase` | 存在即标记敏感并停止读取正文 |
| `CanIncludeInClipboardHistory`、`CanUploadClipboardDataToCloud`、`CanUploadToCloudClipboard` | 读取 4 字节 DWORD；值为 0 或无法确认时标记敏感 |
| `x-kde-passwordManagerHint` | 值包含 `secret`、为空或无法读取时标记敏感 |

该识别覆盖常见系统/跨平台密码管理器提示格式，不能保证覆盖所有第三方程序；正文级密码/私钥/令牌模式识别仍由 P20h 服务负责。

| 内容 | 平台/写回上限 | 行为 |
|---|---|---|
| 文本 | 65,536 字符；UTF-16 读取缓冲约 256 KiB | 空文本跳过；超限整体跳过 |
| 图片 | 16 MiB 压缩字节、单边 8,192 像素、RGBA 解码/转码上限 128 MiB | PNG 完整解码校验；RGBA 由安全层编码 PNG 再查 16 MiB；超限跳过 |
| 文件 | 采集最多 100 项、单个路径最多 32,768 个 UTF-16 单元、元数据总大小上限 1 GiB；写回最多 100 项、路径 UTF-8 最多 32,768 字节且必须存在 | 只读取文件名、宿主内部路径与只读大小；不读取文件正文；超限或失效整体拒绝 |

## 五、macOS 与 Linux 能力和明确回退

- **密钥服务**：同一 `NativeClipboardHistoryKeyService` 通过 `keyring` 在 macOS Keychain / Linux Secret Service 工作；可用时同样使用 XChaCha20-Poly1305 加密，不可用（无会话 D-Bus、凭据库锁定或拒绝访问）时状态明确 `keyServiceAvailable=false`、`persistent=false`、`persistence="session"` 与仅会话提示。
- **事件源与自动粘贴**：正式实现只在 Windows。macOS/Linux 事件源明确返回 `unsupported`，`configure({enabled:true})` 失败并由 P20h 回滚关闭，不轮询剪贴板；自动粘贴 `available=false`，P20h 始终先复制并返回 `fallback=true`。后续需分别使用 macOS 系统通知/受控 NSPasteboard 与辅助功能授权、Linux X11 XFixes/Wayland Portal 能力，不能用全局轮询、Shell 命令、默认提权或外部工具替代。
- **文件写回**：非 Windows 返回 `unsupported`，历史文件条目在补齐对应平台平台端口前无法写回系统剪贴板；文本/图片仍可用。

## 六、桌面接线与依赖（P20m 已落地）

### 1. 清单与锁

- `Cargo.toml` workspace `members` 已加入 `crates/desktop/src/launcher/native_services/history/native`，辅助 crate 作为独立成员保留 `unsafe`，桌面主 crate 保持 `#![forbid(unsafe_code)]`。
- `crates/desktop/Cargo.toml` 已加入：
  - `runba-clipboard-native = { path = "src/launcher/native_services/history/native" }`
  - `chacha20poly1305 = { version = "=0.11.0", features = ["zeroize"] }`
  - `getrandom = "=0.3.4"`
  - `keyring = "=4.2.0"`
  - `zeroize = "=1.9.2"`
- `Cargo.lock` 已同步更新并包含辅助 crate、`keyring 4.2.0`、`keyring-core 1.1.0`、Windows/macOS/Secret Service 平台存储与 `secret-service 5.2.0` 等整体解析条目；`cargo metadata --locked --offline` 通过。

### 2. 注入点

- `native_services/mod.rs`：
  - `pub(crate) mod history;`
  - `history_config(environment)`：`StorageEnvironment::Test => ClipboardHistoryHostConfig::default()`（事件源、密钥、自动粘贴全部拒绝）；`Development`/`Production => history::system_history_config()`。
  - 单测覆盖 Test 配置：事件源启动返回 `unsupported`、密钥不可用且提示仅会话、自动粘贴不可用；`bindings(Test).clipboard.write_files` 同样返回 `unsupported`。
- `plugins.rs` 的 `initialize_services`：构造 `PluginHostConfig` 后，若 `LivePlugins.environment` 或 `paths.environment()` 任一方为 `Test` 则强制按 Test 注入全拒绝端口，否则按 `paths.environment()` 注入；随后赋给 `config.clipboard_history`。
  `--isolated-root`、CLI 测试、P17/P21 验收和单元测试都使用 `StorageEnvironment::Test` 路径，因此固定注入拒绝端口；只有正常正式启动使用 Production 适配器。`LivePlugins::shutdown`/`release_for_restore` 继续通过 `PluginHostEngine::shutdown()` 走 P20h 的 `begin_shutdown`/停源流程，不清理已授权持久化配置。

## 七、验证结果与边界

环境：Windows 11 / PowerShell 7.7 / Rust 1.100.0 / 离线依赖缓存。只运行本次受影响模块门禁和桌面回归；未改其它模块，未做系统跟踪、提权、真实剪贴板/密钥/前台输入操作。

已执行命令与结果（2026-12-14）：

- `cargo metadata --locked --offline`：通过。
- `cargo check -p runba-desktop --all-targets --locked --offline`：通过。
- `cargo clippy -p runba-desktop --all-targets --locked --offline -- -D warnings`：通过（同时检查 workspace 成员 `runba-clipboard-native`）。
- `cargo test -p runba-clipboard-native --locked --offline`：**7/7** 通过（敏感格式分类、KDE 提示值、PNG 头、24/32 位 DIB 与上限、监听器惰性构造、桌面壳窗口类排除；仅纯函数与无 I/O 构造测试）。
- `cargo test -p runba-desktop --locked --offline`：通过，lib **53/53**、`tests/cli.rs` **6/6**、`tests/windows_process.rs` **2/2**、doc 0；其中覆盖历史密钥/事件源/自动粘贴 **16 项**、`write_files` 校验与隔离拒绝、Test 配置拒绝端口及原有桌面回归。
- 隔离根桌面示例：
  - `cargo run --locked --offline -p runba-desktop --example p17_acceptance -- --report <临时路径>`：**27/27** 通过（含真实子进程默认 Test 组合、插件安装/执行、重启恢复、退出清理；未触达真实剪贴板/密钥）。
  - `cargo run --locked --offline -p runba-desktop --example p21_acceptance -- --report <临时路径>`：**21/21** 通过（含隔离设置/备份恢复后重新初始化、文件/图片上下文 `clipboard` 回执仍为 `unsupported` 的系统隔离断言）。
- 已移除临时报告与验证临时目录；未提交、推送或发布。

未覆盖范围与后续验收：真实 Windows 剪贴板监听、Credential Manager 真实读写、`SendInput` 到第三方窗口、系统睡眠广播和 `CF_HDROP` 真实粘贴按任务约束未在自动化/本次回归中操作，留待 P23/P25 实机验收；macOS/Linux 事件源与自动粘贴仍为明确 unsupported 回退，仅密钥服务按平台凭据库能力工作，跨平台编译与实机行为未在本机验证。
