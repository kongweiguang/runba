<!-- @author kongweiguang -->

# P17 宿主服务组合（Pi I / P17h）

2026-12-14 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P14 宿主引擎](P14-host.md) · [P12 运行时](P12.md) · [P13 运行时](P13.md) · [契约 v1](契约v1.md)

本文记录 `crates/plugin-host` 中 P17h 宿主服务的公开 API、桌面接线、P12/P13 一致授权规则与边界。**本轮只写 `crates/plugin-host/src/`、该 crate 的 `Cargo.toml`/`tests/` 与本文件**；不改 examples、根 `Cargo.toml`/`Cargo.lock`、SDK 或其他 crate，不提交、推送、发布。

## 一、交付边界

- 一套 `HostServiceStack` 同时实现 P12 `HostCallHandler` 与 P13 `HostServices`，接入 `PluginHostEngine`；保留 P14 已有 `open_isolated*`、`open_with_storage_paths`、`preflight`、`confirm`、`route_command`、`execute_command`、`manager()`、`script_runtime()`、`nsh_runtime()` 等 API。
- 授权、存储、设置、资源句柄、网络授权、日志、系统随机数、剪贴板与界面交互只在这一处实现；P12 与 P13 都经同一实现做实时授权与数据隔离，不维护第二份权限缓存。
- 默认只落隔离数据：存储/设置位于 P11 插件独立数据目录 `runtime-host/{storage,settings}.json`；系统剪贴板、文件选择器、对话框、通知、通知式界面动作与跨插件命令调用只定义受控后端接口，默认返回 `unsupported`。测试注入隔离内存/临时目录后端，不触碰用户剪贴板、文件或真实桌面。
- **P20 边界**：本轮不实现系统剪贴板监听、历史分页/去重/收藏/加密持久化或剪贴板事件投递。`clipboard.subscribe`/`clipboard.unsubscribe` 在 P12 处理器中只维护受控订阅台账并校验 `clipboard.watch`；P13 由运行时维护订阅台账。P20 负责实际监听与历史服务；它可在桌面组合根注入遵循 `ClipboardBackend` 的系统实现，或后续在宿主适配层复用同一受控通道接入事件源。本 crate 不启动系统监听线程。
- 资源句柄使用操作系统 CSPRNG 生成不可预测 UUID；只暴露 v1 `ResourceHandle` 展示字段与不透明 ID，不向插件返回路径。句柄绑定插件、授权代次、读写方向，停止/禁用/撤权/卸载时清理。

## 二、桌面接线 API（先给出稳定入口）

```rust
use std::sync::Arc;
use runba_plugin_host::{
    HostServiceBindings, PluginHostConfig, PluginHostEngine,
};

// 1. 组合根注入受控系统适配器；默认未注入的能力返回 unsupported，不会触碰用户数据。
let bindings = HostServiceBindings::default()
    .with_clipboard(Arc::new(MyClipboardBackend::new()))
    .with_resources(Arc::new(MyResourcePicker::new()))
    .with_interaction(Arc::new(MyInteractionBackend::new()))
    .with_network(Arc::new(MyNetworkTransport::new())); // 默认已是 UreqNetworkTransport

// 2. 复用现有显式存储路径入口打开引擎；新增 `*_with_bindings` 变体接收后端。
let engine = PluginHostEngine::open_with_storage_paths_and_bindings(
    paths,
    PluginHostConfig::default(),
    bindings,
)?;

// 3. 桌面命令执行无需再传入 HostCallHandler：使用引擎内同一套服务组合。
let outcome = engine.execute_command_with_services(&request, &cancel)?;
let routed = engine.route_command_with_services(&request, &cancel)?;

// 4. 需要自定义系统适配器时也可单独构造同一组合；引擎默认使用同一实例。
let stack = engine.host_service_stack();
```

公开类型与契约：

| API | 作用与约束 |
|---|---|
| `HostServiceStack::new(manager, bindings)` / `new_with_metadata(...)` | 组合 P11 `PluginManager`、隔离存储/日志/句柄状态与受控后端；同时实现 `HostCallHandler` 与 `HostServices` |
| `HostServiceStack::{logs, clear_logs, theme_dark, set_theme_dark, revoke_plugin, resource_handle_count}` | 诊断/测试与生命周期清理入口；日志只含插件显式 `logger.log` 的裁剪单行文本 |
| `PluginHostEngine::open_isolated_with_bindings` / `open_with_storage_paths_and_bindings` | 保留原入口；新变体注入 `HostServiceBindings`，默认 P12/P13 共用同一 `HostServiceStack` |
| `PluginHostEngine::{host_service_stack, execute_command_with_services, route_command_with_services, set_theme_dark}` | 桌面直接调用；原 `execute_command`/`route_command(..., &dyn HostCallHandler, ...)` 保持兼容 |
| `PluginHostEngine::execute_declared_actions(plugin_id, actions)` | 签名与桌面/P17e 调用兼容；服务端只接受本引擎成功命令返回并登记的原始动作副本，绑定插件版本与授权 epoch、按内容精确匹配且一次性消费。停止/更新/卸载/撤权、篡改动作或重复复用旧输出均返回 `permission-denied` |
| `PluginHostConfig::host_services` | 保留为 P14 既有 NSH 注入覆盖；`default()` 使用占位标记，引擎自动替换为同一 `HostServiceStack`。非默认自定义值仍按原语义只注入 P13 NSH |
| `HostServiceBindings` + `ClipboardBackend` / `ResourceBackend` / `InteractionBackend` / `NetworkTransport` | 受控系统能力接口；默认 `Unsupported*`，`network` 默认 `UreqNetworkTransport`（仅 HTTPS、禁重定向、超时与字节上限） |
| `HostAccessContext` | 后端收到的只读调用上下文：插件 ID/版本、命令、请求/实例/代次、隔离数据目录、当前亮暗态；不包含任何用户正文。P12 的 `generation` 等于授权 epoch，P13 的 `generation` 是 NSH 实例代次（授权 epoch 由 P13 实例令牌与准入闸门核验） |
| `HostServiceResult<T>` / `HostServiceError` | 复用 P13 稳定错误类型（`ErrorCode` 封闭集合），错误消息单行且不含参数内容 |

## 三、P12 与 P13 一致的服务分派

`HostServiceStack` 的两条入口都先构造同一 `AccessContext`，再做以下实时核验：

1. `PluginManager::authorization(plugin_id)` 必须为当前 `Active` 快照，`effective=true`、版本与描述符一致；P12 路径额外要求 `epoch == 请求 generation`（P13 的请求 generation 是实例代次，授权 epoch 由 P13 实例令牌、逐次快照比对与准入闸门校验，服务层继续按当前快照与实时权限复核）；
2. 插件数据目录必须等于 P11 `plugin_data_dir(plugin_id)`，`storage_namespace`/`settings_namespace` 与 P11 约定一致；所有存储只写该目录下 `runtime-host/`；
3. 方法所需权限同时满足：P11 当前 `effective_granted`（含安装批准、运行时首次授权、排除已撤销）、命令级 `permissions` 收窄、P12 冻结 `grants`（仅 P12 路径），以及方法执行前再次回读 `PluginManager::has_permission`/`has_network_permission`；
4. `revoke_permission` 先持久化撤销并推进 epoch，再经 P11 生命周期回调停止 P12/P13 实例；服务层对旧代次/停用插件一律拒绝，并清理该插件的资源句柄与订阅。禁用、更新、卸载同样触发清理；
5. 权限差异仍以 P11 `PreflightReport.permission_diff` 为唯一来源（新增/移除/不变/曾撤销）；首次使用权限（`clipboard.read`、`clipboard.watch`、`files.open`、`files.save`）必须经 `PluginManager::grant_permission` 写入 `runtime_granted` 后才生效。

命令级收窄示例：插件清单授予 `storage` 与 `clipboard.write`，但某命令 `permissions: ["storage"]`，该命令调用剪贴板会在到达后端前返回 `permission-denied`。

## 四、v1 能力与六插件支持

| 能力 | P12/P13 共用实现 | 默认/注入边界 | 六插件对应 |
|---|---|---|---|
| 授权上下文与元数据 | `ensure_live` + `authorize`；`app.info`/`platform.info`/`context.current`/`theme.*` | `context.current` 仍由 P12/P13 运行时内部返回冻结上下文 | calculator / code-helper / password |
| 隔离存储与设置 | `runtime-host/storage.json`、`settings.json`；键校验、前缀排序、原子替换、损坏拒绝覆盖 | 无系统路径；值不写日志 | calculator 历史、code-helper、json-editor、qrcode、clipboard 设置 |
| 受控资源读写与选择 | `files.pick/save/readText/readBytes/writeText/writeBytes`；句柄存 `id/kind/name/mime/size/sha`，路径不暴露；上限 1 MiB 文本 / 4 MiB 字节读取、16 MiB 图片写剪贴板；方向、归属、代次核验；`files.pick` 批量签发先校验全部项目后一次性登记，失败不残留部分句柄；`files.readText` 仅在截断点落在合法多字节字符中间时回退到字符边界，文件本身含非法 UTF-8 字节一律拒绝 | 选择/保存位置必须由注入 `ResourceBackend` 完成，默认 `unsupported`；读写仅发生在后端签发路径 | json-editor 导入导出、qrcode 图片读取/PNG 保存、clipboard 文件项 |
| 日志隐私 | 只保存插件显式 `logger.log`：单行清洗、1024 字符上限、256 条环形缓冲；不自动记录参数、剪贴板、随机数、文件/网络正文或存储值；错误消息单行且不回显值 | P13 运行时的 `logger.log` 仍由 P13 自带缓冲处理；`HostServiceStack` 暴露自己的缓冲供 P12 与测试检查 | 全部插件；password 不写默认历史/日志/存储 |
| CSPRNG | `getrandom` 读取操作系统安全随机源，1–1024 字节，返回标准 Base64；不播种、不落盘、不写日志；句柄/订阅 ID 也用 OS 随机 UUID | 无确定性替代；失败返回 `unavailable` | password 生成；资源句柄/订阅 ID |
| 受控网络 | `network.fetch` 仅 HTTPS、无凭据/显式端口/本地私有 host；按当前生效 `network:<host>`/通配授权核验；GET/HEAD；响应字节上限 1 MiB + `truncated`；错误不回显 URL/响应正文 | 默认 `UreqNetworkTransport`（禁重定向、证书校验）；测试注入 `NetworkTransport` | code-helper 在线转换可选、qrcode 不自动打开 URL、扩展能力 |
| 系统剪贴板 | `ClipboardBackend::{read_text, write_text, write_image}`；`clipboard.writeImage` 只能传宿主签发的 `kind=image` 句柄，≤16 MiB；`sensitive` 原样传递 | 默认 `UnsupportedClipboardBackend`，不触碰系统剪贴板；桌面注入平台实现 | calculator 复制、code-helper、password（敏感标记）、qrcode 图片复制、clipboard 历史 |
| 交互回调 | `InteractionBackend::{confirm, notify, window_action, invoke_command, open_url}`；对应 `dialog.confirm`、`notification.show`、`window.hide/detach`、`command.invoke`；`command.invoke` 还核验目标插件有效 | 默认 `UnsupportedInteractionBackend`；测试注入记录器；不回显对话框正文/通知正文 | json-editor/qrcode 确认与通知、clipboard 提示、跨插件调用 |
| 剪贴板监听/历史 | 仅维护 `clipboard.subscribe/unsubscribe` 订阅台账与 `clipboard.watch` 权限 | **P20 负责监听与历史**；本轮不启动监听、不存储历史、不向插件推事件 | clipboard 历史待 P20 |

## 五、主机与错误语义

- `HostServiceStack` 的存储路径固定复用 P13 `runtime-host/storage.json` 与 `settings.json`，已有 P14/P13 验收路径不变；JSON 损坏时返回 `internal` 且不静默覆盖。存储/设置写入按 v1 `text` 上限（≤1 MiB 字符）；`storage.get`/`settings.get` 结果受 v1 `string` 上限（≤8192 字符），超过时返回 `resource-limit` 而不是截断用户数据；`storage.list` 超过 64 项同样返回 `resource-limit`，插件应使用前缀过滤。
- 禁止的 URL、超限、错误句柄、错误方向、未知键、未授权方法均返回 v1 `ErrorCode`（`invalid-request`、`permission-denied`、`not-found`、`resource-limit`、`unsupported`、`unavailable`、`timeout`、`internal`）。
- 危险能力（Shell、任意路径、动态库、提权、系统跟踪、跨插件内存）不在接口中；`command.invoke` 只能经显式授权和注入回调，不能绕过权限。
- 系统剪贴板、文件选择、对话框/通知/窗口动作全部通过注入后端；默认实现永不触碰正式用户数据。测试只使用系统临时目录与内存后端。

## 六、验证证据与未覆盖项

环境：Windows 11 x64、PowerShell 7（`pwsh 7.7`）、Rust/Cargo 1.100.0、真实 `runba-script-worker`（`target/debug/runba-script-worker.exe`）。本轮新增依赖仅复用锁文件已有版本：`base64 0.22.1`、`sha2 0.11.3`、`url 2.5.9`、`getrandom 0.3.4`、`ureq 3.5.2`；根 `Cargo.lock` 由 Pi A 同步（本轮未修改根清单、根锁、examples 或已暂存 SDK）。

实际执行证据：

- `cargo test --locked -p runba-plugin-host -- --nocapture`（设置 `CARGO_TARGET_DIR` 为仓库 `target` 以便测试定位真实 worker）通过：**21 项全部通过、0 failed、0 skipped**，其中库内 1 项、`tests/bridge_protocol.rs` 2 项、`tests/host_engine.rs` 6 项、`tests/host_services.rs` 12 项；新增测试真实执行 P12 QuickJS 工作进程命令与 P13 NSH 会话 `route_command_with_services` + `dispatch_host_call`，未以 mock 替换运行时。
- `cargo clippy --locked -p runba-plugin-host --lib --tests -- -D warnings` 通过；本 crate 的库与测试 0 警告。示例 `examples/p17_plugin_host_acceptance.rs` 属于并行 P17e 写入范围，本任务未修改也未纳入该 clippy 范围。
- `rustup run 1.100.0 rustfmt --edition 2024 --check` 对本次新增/修改的全部 `src/*.rs`、`tests/host_services.rs` 通过。
- `docs/P17-services.md` 已与桌面接线同步：Pi A 的 `crates/desktop` 已调用 `open_with_storage_paths_and_bindings(..., HostServiceBindings::default())`、`route_command_with_services` 与 `execute_declared_actions`；默认绑定下系统剪贴板/选择器/对话框/通知/窗口动作返回 `unsupported`，待桌面组合根显式注入平台后端。

新增 `tests/host_services.rs` 覆盖（每项只使用系统临时目录与内存后端）：

1. `script_services_cover_v1_capabilities_and_privacy`：真实 P12 脚本依次调用全部 v1 方法；校验上下文/版本、隔离 `storage.json`/`settings.json`、删除、剪贴板文本与图片敏感标记、CSPRNG 输出差异、资源句柄无路径泄漏、文本 UTF-8 截断（`你好世界` maxBytes=4 → `你`）、字节偏移 Base64、写入追加与已知 SHA-256、网络 GET/HEAD、确认/通知/窗口/跨插件回调、显式日志清洗及敏感值不进入日志。
2. `nsh_services_enforce_command_narrowing_revoke_and_regrant`：真实 P13 会话调用存储/设置/剪贴板/文件句柄/网络/随机数/确认/通知；命令级收窄拒绝剪贴板与选文件且后端不增调用；`revoke_permission` 立即停止实例、清理资源句柄并拒绝旧回调；推进 epoch 后需显式 `grant_permission`，旧会话拒绝、新会话恢复。
3. `permission_diff_reports_added_removed_unchanged_and_revoked`：经 P11 预检验证 `added/removed/unchanged/previously_revoked` 与完整 `required_approval`。
4. `resource_handles_enforce_ownership_direction_limits_and_revocation`：跨插件句柄拒绝、读写方向拒绝、文本/字节有界读取、保存追加、Base64 写入、扩展名筛选、停止后句柄清理与旧句柄 `not-found`。
5. `network_csprng_and_default_bindings_enforce_policy`：未授权/HTTP/显式端口/凭据/localhost/IP 在传输前拒绝；响应 1 MiB 截断与 MIME 归一化；HEAD；随机数 1–1024 边界与两次结果不同；默认绑定对剪贴板/选择/对话框返回 `unsupported`、无权限网络拒绝且不触网、不产生自动日志。
6. `script_command_narrowing_and_runtime_permission_grant`：P12 命令级收窄拒绝未声明方法；`files.open` 未 `grant_permission` 前拒绝且不调用选择后端，授权后放行。
7. `log_privacy_and_corrupt_storage_fail_safely`：超长/控制字符日志被裁剪为单行 1024 字符；损坏 `storage.json` 返回 `internal`、不回显内容或路径、保留原件。
8. `declared_actions_use_injected_backends_only`：`copy-text`（敏感）与 `open-url` 声明式动作只经注入后端；默认引擎返回 `unsupported`。
9. `desktop_bindings_entry_preserves_existing_engine_api`：显式存储路径 + 绑定入口、`host_service_stack`/主题同步、旧 `HostServices` 注入与引擎关闭清理。
10. `declared_actions_require_live_original_outcome_and_single_use`（P17i）：原始动作首次可执行；重复复用旧输出、篡改动作内容、`stop_plugin` 推进 epoch 后、更新插件 v1→v2 后的旧结果均返回 `permission-denied` 且注入后端调用数不增；更新后当前原始动作按新版本/新 epoch 执行成功。
11. `files_pick_batch_failure_rolls_back_all_handles`（P17i）：返回“合法 .txt + 被扩展名筛掉的 .png”重复两次以及“合法 .txt + 不存在 .txt”，分别返回 `invalid-request`/`not-found`，`resource_handle_count()` 始终为 0；随后单文件成功签发计数为 1。
12. `files_read_text_utf8_boundary_and_invalid_bytes`（P17i）：`你好` 以 `maxBytes=4` 截断返回 `你`、`truncated=true`、`size=6`，完整读取返回 `你好`；`b"abc\xFFx"` 在 `maxBytes=4` 截断与完整读取时均返回 `invalid-request`，不再吞掉非法尾部字节。

未覆盖 / 诚实边界：

- **未执行真实系统能力**：系统剪贴板、文件选择器、对话框、通知、窗口控制与跨插件真实调度均通过注入后端验证协议与敏感标记；默认后端不做任何系统调用。桌面进程注入平台实现后还需按 P23/P25 做实机验收。
- **未访问真实外网**：默认 `UreqNetworkTransport` 只完成编译与配置检查（HTTPS-only、禁重定向、超时/上限），网络回归使用脚本化 `NetworkTransport`；真实公网证书、代理/断网与重定向拒绝路径留 P24/P25 实测。
- **P20 监听/历史未实现**：不启动系统剪贴板监听线程、不持久化历史、不发送 `clipboard.changed` 事件；只提供 `ClipboardBackend` 受控接口与 P12/P13 订阅/权限骨架。
- **P13 窗口与主题订阅**由 P13 运行时内部处理；P17h 只保证 P12 同名宿主调用与共享主题状态通过 `PluginHostEngine::set_theme_dark` 同步。
- **P13 NSH 真实 GPUI 面板渲染**不在本模块测试范围；本模块通过真实 P13 会话通道与 `HostServices` 实现验证授权、撤权与回调，不以编译成功代替运行时验收。
- **存储实现为轻量隔离 JSON**：保留 P13 `runtime-host/{storage,settings}.json` 路径和原子替换，不含 SQLite 迁移/加密/配额；P06 正式存储能力和 P21 设置映射由对应模块负责。
- **跨平台**：只在 Windows 11 x64 运行；macOS/Linux 的文件锁、路径与 HTTPS 行为未在本轮复测。
