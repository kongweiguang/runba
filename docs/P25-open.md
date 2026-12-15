<!-- @author kongweiguang -->

# P25o 打开本地 `.runba` 插件包

2026-12-15 · 执行者：Pi O / P25o · 范围：主仓 `code/runba` · 基线：`c2c3d1c`（含 P25a 三平台文档入口、P03 v1、P22d、P25v4）

关联文档：[实施计划](../../../docs/实施计划.md)、[实施进度](../../../docs/实施进度.md)、[界面设计](../../../docs/界面设计.md)、[P25 Unix 记录](P25-unix.md)。

## 一、目标与结果

P25a 已在 Windows、macOS、Linux 注册 `.runba` 单文件打开入口，但宿主侧尚未接通：

| 用户动作 | 修复前 | 修复后 |
|---|---|---|
| 双击/“打开方式”传 `runba <绝对 .runba 路径>` | 作为未知参数退出；无宿主路径解析 | 单个绝对路径进入现有插件中心本地导入预检，显示权限确认弹层；确认前不写入插件 |
| 首次启动带包路径 | 无入口 | 冷启动校验路径并带入运行时，后台就绪后打开插件中心预检 |
| 已有实例接收打开请求 | 无 `open-file` 请求 | Windows/Unix 单实例 IPC 新增 `open-file`，可靠转交并支持路径含空格/中文 |
| 已打开确认时再来第二请求 | 无保护约定 | 不覆盖当前确认弹层（沿用插件中心 modal/控制器保护），取消确认后同一路径可重试 |
| 非法文件打开请求 | 无校验 | 拒绝相对路径、`..` 穿越、控制字符、超长、错误后缀、目录、失效文件、符号链接/重解析点及批量/滥用请求 |
| 隔离实例打开包 | 可能误连默认 profile/生产 IPC | 与 `start` 共用 profile/便携/隔离根解析；隔离根默认 `isolated` profile，测试使用唯一 profile，不混淆生产 IPC 与数据 |
| Unix `runba status` / `runba rebind` | CLI 固定输出“暂不支持”退出 2 | 接通 Unix IPC `status`/`rebind`，输出同一 `SessionStatus` JSON 或可读错误 |
| macOS Finder 已运行/冷启动文件事件 | 只假设 `argv[1]` | 注册 `kAEOpenDocuments` (`odoc`) Apple Event 处理器，解析 file URL/alias，暂存冷启动事件并在已有实例转发；忽略 Finder `-psn_` 兼容参数 |

本任务不直接调用安装确认，不修改插件中心、市场、插件管理器或安装事务：所有打开请求只进入既有 `PluginCenterBackend::prepare_local_import` → 权限确认弹层；用户未点击确认前不会写入任何插件版本。P25a 的文件关联脚本/`Info.plist`/`.desktop` 入口保持原样。

## 二、接口与实现

### 1. 共享路径校验与 IPC 编码（`crates/platform/src/open_file.rs`、`session.rs`）

- 新增 `validate_open_file_path_text`（词法：绝对路径、≤4096 字节、无控制字符/换行、无 `..`、单文件名、`.runba` 大小写不敏感）与 `validate_open_file_path`（复核存在、普通文件、拒绝符号链接/Windows 重解析点）。
- 常量：`MAX_OPEN_FILE_PATH_BYTES = 4096`、`MAX_SESSION_REQUEST_BYTES = 16 KiB`、`MAX_PENDING_OPEN_FILES = 16`。
- `SessionRequest::OpenFile(PathBuf)` 通过 `SessionRequest::open_file(path)` 构造；行协议编码为 `open-file <路径 UTF-8 十六进制>`。十六进制编码避免空格、中文、反斜杠/引号破坏单行协议，也不经过 Shell；接收端 `parse_line` 重新解码并执行词法校验，畸形/截断/超长/非十六进制一律拒绝。
- Windows 命名管道单行上限从 4096 提升到 `MAX_SESSION_REQUEST_BYTES`，读写缓冲同步提升；Unix 套接字请求上限从 64 字节提升到 `MAX_SESSION_REQUEST_BYTES`，响应上限提升到 16 KiB 以容纳 `status` JSON。
- 原有 `ping/status/show/hide/toggle/quit/rebind` 文本协议与 P03 v1 语义兼容；新增/错误响应在 Unix 使用单行 `SessionResponse` JSON（与 Windows 同形）。

### 2. Windows 平台（`crates/platform/src/windows/{ipc,runtime}.rs`）

- `PlatformRuntime::start_with_open_file(config, ui, initial_open_file)` 在获取单实例锁前复核首个路径；失效/错误后缀不会留下半启动会话。`start` 保持原签名并委托该入口。
- `PlatformRuntime::take_open_files()` 暴露已校验的待处理路径队列；队列上限 16，重复/超量由严格校验和平台/运行时双重截断。
- `handle_ipc_envelope` 新增 `SessionRequest::OpenFile(path)`：接收端再次调用 `validate_open_file_path`，通过后入队并返回当前 `SessionStatus`；失效、错误后缀、超量返回 `SessionResponse::error`（客户端映射为 `RequestError::Rejected`）。
- `crates/platform/tests/windows_platform.rs` 新增私有桌面双测试：
  - `ipc_open_file_forwards_unicode_path_and_rejects_invalid_paths`：首次带含空格中文路径启动、第二路径经真实命名管道转交、错误后缀/失效路径被拒绝且不污染队列。
  - `start_with_open_file_rejects_stale_path_before_lock`：失效路径在占用互斥量前失败，随后普通启动仍成功。

### 3. Unix 平台与 macOS Finder 事件（`crates/platform/src/unix/`）

- `unix::ipc`：请求/响应上限扩展；对 `open-file`、`status`、`rebind` 返回单行 JSON `SessionResponse`。
- `UnixSession::start_with_open_file(profile, shortcut, options, ui, initial_open_file, product_version)`：
  - 启动前校验 argv 路径；同时消费 macOS `odoc` 暂存队列，去重/限量；
  - 单实例锁已被占用时按“已有实例”转发打开请求（多个暂存事件按顺序转发）；原有无路径 `start`/`toggle`/`quit` 仍转发 `show`/保持语义；
  - 转移失败中仅旧实例尚未创建套接字等竞态可重试，明确拒绝立即返回错误；启动期保持 2 秒窗口与 20ms 轮询；
  - `UnixSession::take_open_files` 把待处理路径交给桌面主循环；`UnixSession::status_snapshot` 返回与 Windows 同字段形状的状态快照，`UnixHostShell::status` 补充真实窗口放置/可见矩形。
- `unix::handle_ipc_request` 新增：
  - `status` → `SessionResponse::ok(status_snapshot)`；
  - `rebind <快捷键>` → 现有 `rebind_shortcut` 事务（失败保留旧键/旧菜单并带备用入口），成功回读状态；客户端/服务端拒绝空值、超 256 字节和控制字符注入；
  - `open-file <hex>` → 解码、再次校验存在性/后缀后入队（同一待处理路径去重，队列上限 16）。
- macOS `native_macos.rs`：在 GUI 主循环前通过 `NSAppleEventManager` 注册 `kAEOpenDocuments` (`aevt/odoc`) 动态 Objective-C 事件处理器，解析 direct object 列表中的 `fileURLValue`/`alias`（必要时 `coerceToDescriptorType:'furl'`）与字符串回退路径；通过原有 `MAC_EVENT_SINK` 唤醒会话队列，冷启动早到事件暂存到进程级待处理队列，随后由 `NativeRuntime`/`UnixSession` 接管。新增 `NativeEvent::OpenFile` 并在 `Session::handle_native_event` 中执行同一路径校验/去重。
- CLI macOS 启动前忽略 `-psn_*` 进程参数；Finder 文件打开不依赖 `argv`。`unix::mod` 导出 `prepare_open_file_events`、`request_open_file`、`request_status`、`request_rebind`。
- 平台测试新增（Linux 可在 WSL 编译执行）：真实 Unix 套接字 `status`/`rebind`/`open-file` 往返、失效/错误后缀拒绝、IPC 行注入拒绝、原生打开事件校验/去重。

### 4. 桌面运行时与 CLI（`crates/desktop/src/launcher/{runtime,unix_platform}.rs`、`cli.rs`）

- `LauncherRuntime` 新增 `start_with_shortcut_priority_and_open_file` 与 `run_gui_session_with_open_file`（同时以既有 `LauncherRuntime` 关联函数暴露，未改 `LauncherStartOptions` 公共结构以避免破坏其他示例）：
  - 启动时在创建宿主前再次校验首个路径；有界 `pending_open_files` 队列（去重、上限 16）；
  - 每 tick 从 `RuntimeHost::take_open_files` 收取平台 IPC/系统事件路径；
  - 仅在后端就绪且插件中心可用、且没有等待中的中心窗口初始化时消费一个路径，调用既有 `request_plugin_center(..., import: Some(path))`，由插件中心执行预检并显示权限确认；不直接调用安装接口；
  - 确认弹层已有内容时，插件中心现有 `import_local_path`/`has_active_modal`/`apply_prepare_success` 保护会拒绝覆盖当前待确认；取消/拒绝后确认状态清空，再次请求即可重新预检；测试覆盖第二请求不覆盖首个确认与取消后重试。
- `RuntimeHost` 新增默认空实现 `take_open_files`；Windows `PlatformRuntime` 与 Unix `UnixHostShell` 分别接线。
- CLI：
  - 新增 `CliCommand::OpenFile`：`runba <单个绝对 .runba 路径> [start 选项]`；解析期词法校验失败退出 2 并附用法；运行期失效文件/目录/链接校验失败报告三段错误退出 1；文件存在性校验在便携/隔离探测及平台初始化前完成；
  - 与 `start` 共用 `resolve_start_context`：`--isolated-root` 优先并默认 `isolated` profile，便携默认 `portable`，安装版默认 `default`；`--test-market` 仍要求隔离根与独立非默认 profile，隔离路径绝不回落到默认/生产 IPC；
  - Windows 先零等待探测既有实例并转发 `SessionRequest::OpenFile`（输出“已转交打开插件包请求”）；冷启动走 `run_gui_session_with_open_file`；锁竞争失败时在 1800ms 内重试转发同类型请求；
  - Unix（非 macOS）先轻量转发 `request_open_file`，无实例再冷启动；macOS 统一在会话锁内合并 argv 与 Finder 暂存事件后转发/启动；成功输出同类提示；
  - Unix `status` 调用 `unix::request_status` 输出 `SessionStatus` JSON，`rebind` 调用 `unix::request_rebind` 校验并输出状态；不再固定退出 2；`rebind` 参数增加单行/长度校验，避免 IPC 行注入。
- 新增私有桌面验收示例 `crates/desktop/examples/p25_open_acceptance.rs`：
  - 冷启动携带含中文/空格目录与文件的 `.runba` 路径，真实 `LauncherRuntime` 进入权限确认，已安装列表保持空；
  - 真实 `runba.exe <第二个包> --isolated-root <temp> --profile <唯一> ...` 经命名管道转交已有实例，确认仍为第一个包；
  - 取消确认后无安装，重试同一路径重新进入确认；
  - 真实 CLI 相对路径/错误后缀/失效/多路径/超长路径全部非零退出且不改变确认与安装状态；
  - 真实 CLI `status` 输出隔离 profile；真实 CLI 冷启动另起子进程打开插件中心窗口并可 `quit` 干净退出；
  - 全部使用 `RunbaP25O-*` 私有桌面与临时隔离目录，结束时清理。

## 三、实测证据

环境：Windows 11 x64、PowerShell 7、Rust/Cargo 1.100.0；WSL Ubuntu 22.04（`RUSTUP_TOOLCHAIN=1.100.0`，`CARGO_NET_OFFLINE=true`，`CARGO_HOME=/mnt/c/Users/24052/.cargo`，临时 `CARGO_TARGET_DIR=/tmp/runba-p25o-target`）。未运行 Release 全量构建、系统安装/注册表修改、真实剪贴板或 production 数据操作；未提交、推送、发布。

| 命令 | 结果 |
|---|---|
| `cargo test -p runba-platform --lib --offline --locked`（Windows） | **25 passed / 0 failed**（含新增路径词法/IPC 编解码回归） |
| `cargo test -p runba-platform --offline --locked --test windows_platform open_file -- --test-threads=1` | **2 passed / 0 failed**（私有桌面真实命名管道 + 首次启动失效拒绝） |
| `cargo test -p runba-desktop --lib --offline --locked cli::tests` | **19 passed / 0 failed**（新增 open-file 参数/失效路径回归） |
| `cargo test -p runba-desktop --offline --locked --test cli` | **14 passed / 0 failed**（新增真实二进制非法打开参数回归） |
| WSL `cargo test --offline --locked -p runba-platform --lib -- --test-threads=1` | **67 passed / 0 failed**（Linux 侧新增 `status`/`rebind`/`open-file` 套接字与 Finder 事件队列回归） |
| `cargo clippy -p runba-platform --all-targets --offline --locked -- -D warnings`（Windows） | 通过，0 警告 |
| WSL `cargo clippy --offline --locked -p runba-platform --lib --tests -- -D warnings` | 通过，0 警告 |
| `cargo clippy -p runba-desktop --lib --example p25_open_acceptance --no-deps --offline --locked -- -D warnings` | 通过，0 警告（仅校验本轮涉及包/示例；`--all-targets` 仍受并行 `p10_acceptance.rs` 既有警告影响，未修改该文件） |
| `rustfmt --edition 2024 --check <本轮改动文件>` | 通过 |
| `git diff --check -- <本轮改动文件>` | 通过（仅仓库既有 LF/CRLF 提示，无空白错误） |
| `cargo build -p runba-desktop --offline --locked --bin runba --example p25_open_acceptance`，随后 `.\target\debug\examples\p25_open_acceptance.exe --report target\p25-open-acceptance.json` | **PASS（9/9 checks）**；报告 `target/p25-open-acceptance.json`。证据详情：冷启动进入 `dev.runba.p25.alpha` 确认且 `installed=[]`；已有实例真实 CLI 输出“已转交打开插件包请求”且确认仍为 alpha；取消后确认/安装均空；重试再次确认 alpha；非法路径退出码 `relative=2, suffix=2, missing=1, multi=2, long=2` 且确认/安装不变；CLI `status` 返回 `running=true/profile=p25o-open-*`；真实 CLI 冷启动 `window=true quit_exit=0 host_exit=0`；退出清理 `ipc_stopped/mutex_released/hotkey_unregistered=true`。 |

### 验收场景对应关系

1. **只预检/确认，不直接安装**：冷启动、已有实例转发、取消、重试四个检查均断言 `installed=[]`；新增运行路径只调用 `request_plugin_center` → `import_local_path`，不调用 `confirm_install`。
2. **首次和已有实例可靠转交**：冷启动直接进入确认；真实 CLI 针对已有实例命名管道转交，含中文/空格的包路径与目录原样到达；macOS 额外覆盖 `odoc` 事件入口（静态实现）及 `argv` 合并转发。
3. **确认不能被二次请求覆盖，拒绝后可重试**：已有确认时第二包请求保留首个确认；取消确认不安装；再次请求同一路径重新出现确认。
4. **拒绝越界/滥用/过长/失效/错误后缀**：共享校验 + CLI/接收端双重校验；测试覆盖相对、`..`、控制字符、超长、错误后缀、目录、缺失文件、多路径、符号链接/重解析点（单元级）及数量上限。
5. **隔离数据与生产 IPC 不混淆**：CLI open 与 start 共用 `resolve_start_context`，隔离根默认 `isolated`，测试使用唯一 profile + 临时根；真实 CLI 验收的 `status` 与安装状态都在隔离 profile 内，未连接生产命名管道/未触碰正式目录。
6. **Unix `rebind`/`status` CLI 接线**：Unix IPC 与 CLI 分支均已接通；Linux 平台真实 Unix 套接字单元测试通过；Windows 上验证 Windows `status` 输出与通用 CLI 解析。

## 四、P25o2 续派：忙碌态打开队列与逐个确认

### 1. 根因与修复

- **根因**：运行时先从自身队列弹出路径再调用插件中心 `import_local_path`；视图在安装确认、清除数据确认或任意后台任务进行时直接返回/仅提示，路径已从运行时的 `pending_open_files` 移除，导致打开请求被静默丢弃；CLI 在 IPC 受理后已输出“已转交打开插件包请求”，用户会误以为已排队。
- **插件中心有界 FIFO 队列**（`plugin-center/src/{model,controller,view}.rs`）：
  - `PluginCenterState` 新增 `queued_local_imports: Vec<QueuedLocalImport>` 与 `queued_local_import_count()`；新增 `MAX_QUEUED_LOCAL_IMPORTS = 16`、`QueuedLocalImport`（仅路径与文件名展示名，不读包内容）、`LocalImportQueueOutcome`（`Queued { position }` / `Duplicate { position }` / `Full { limit }`）。
  - `PluginCenterController` 新增 `enqueue_local_import`、`pop_queued_local_import`、`queued_local_import_position`、`clear_queued_local_imports`；同一路径按路径相等去重并保留原位置，超过 16 个明确返回 `Full`。
  - `PluginCenterView` 新增 `active_local_import_path` / `active_local_import_job` 跟踪当前本地预检与待确认包；同一路径正在预检/等待确认时只显示“该插件包正在处理中”回执，不重复排队也不覆盖当前确认。
  - 忙碌判定覆盖：任意后台任务 `job`（刷新、下载/预检、确认安装、修复/管理动作）、安装确认弹层、清除数据确认弹层，以及恢复/修复提示 `recovery`。后台任务进行时视图仍不启动第二个任务；恢复提示按忙碌态等待关闭后继续。
  - 新入队返回明确提示：`已加入打开队列`（含第 N 位与文件名），重复返回 `已在打开队列中`，满额返回 `打开队列已满`（含上限与未加入文件名）；顶栏副标题同时显示 `待打开 N 个`，即使确认弹层遮挡 toast 也能看到未丢失请求。
  - 空闲自动推进：`apply_worker_event` 在每次完成/失败/取消事件后调用 `drain_queued_imports`；取消安装确认、确认安装完成/失败、取消清除数据、关闭恢复提示（`NoticeAction::DismissRecovery`、恢复横幅关闭按钮、toast 关闭按钮）均触发下一排队包预检。`drain_queued_imports` 只启动本地**预检**，确认弹层逐个出现，绝不自动调用 `confirm_install`；同一时间只允许一个未决确认。
  - 预检结果失败时清理当前活动路径并继续后续队列；若 `apply_prepare_success` 因并发弹层返回 false，路径重新入队并给出回执而非丢失。
- **运行时**（`crates/desktop/src/launcher/runtime.rs`）：
  - `request_plugin_center` 在插件中心初始化中（`pending_center=true`）收到带导入路径的动作时，不再直接返回，而是回入有界 `pending_open_files`，待 `CenterReady` 后由下一 tick 交给插件中心排队/预检。
  - 已打开的插件中心仍由视图统一排队、去重、回执与推进；运行时只负责校验并转交，不调用任何安装确认方法。
  - 为保持与并行 P25p 已改的 `backend.rs`/`launcher-view` 工作树可编译，`runtime.rs` 补入既有 `ViewUpdate::WindowPinned` 到 `view.set_window_pinned` 的简单转发；P25p 接手后可按其面板接线扩展。
- **拖放/文件选择**：移除 `drop_paths` 在确认弹层时直接静默返回的逻辑，统一走 `import_local_path` 队列/回执；恢复提示、确认或任务期间拖入 `.runba` 也保留请求。

### 2. 新增/变更接口

| 接口 | 说明 |
|---|---|
| `PluginCenterState::queued_local_imports` / `queued_local_import_count()` | 待打开本地包队列与长度，供回执、顶栏计数和验收核对 |
| `QueuedLocalImport::{from_path, matches_path}`、`MAX_QUEUED_LOCAL_IMPORTS` | 有界队列数据与上限 16 |
| `LocalImportQueueOutcome` | `Queued` / `Duplicate` / `Full` 三种明确入队结果 |
| `PluginCenterController::{enqueue_local_import,pop_queued_local_import,queued_local_import_position,clear_queued_local_imports}` | 纯控制器 FIFO、去重、有界与满额拒绝 |
| `PluginCenterView::import_local_path` | 行为变更：忙碌时入队并回执，空闲时自动逐个预检，确认仍逐个人工触发 |

### 3. 验证证据（P25o2）

环境：Windows 11 x64、Rust/Cargo 1.100.0、离线锁定依赖；私有桌面 `RunbaP25O-*` 与临时隔离根；安装确认仅在该隔离根 Test 环境执行，未触碰真实前台、正式用户数据、系统设置或 `target/soak`。

| 命令 | 结果 |
|---|---|
| `cargo test -p runba-plugin-center --lib --offline --locked` | **16 passed / 0 failed**（新增 `local_import_queue_is_bounded_deduped_and_fifo`） |
| `cargo test -p runba-plugin-center --offline --locked --test input` | **4 passed / 0 failed** |
| `cargo clippy -p runba-plugin-center --lib --tests --offline --locked -- -D warnings` | 通过，0 警告 |
| `cargo build -p runba-desktop --offline --locked --bin runba --example p25_open_acceptance` + `target\debug\examples\p25_open_acceptance.exe --report target\p25-open-acceptance.json` | **PASS（23/23 checks）** |
| `rustfmt --edition 2024 --check`（本轮改动文件）与 `git diff --check` | 通过（仅仓库既有 LF/CRLF 提示） |

私有桌面 23 项覆盖新增场景：

- 已有实例在确认打开时经真实 CLI 转交第二包：确认保持首包，第二包进入队列并显示“已加入打开队列”回执；重复 CLI 请求保持队列 1 项并显示“已在打开队列中”；同一活动包重复打开显示“该插件包正在处理中”。
- 取消首个确认自动预检队列中的第二包且不安装；再取消回到空闲；重试首个包重新进入确认。
- 队列中有第二包时确认安装首包：仅首包进入已安装列表，第二包安装确认逐个出现且未被自动确认；取消第二包后仅保留首包。
- 清除数据确认弹层期间收到打开请求：弹层保持，新包排队并回执；取消清除数据后自动进入新包预检确认。
- 后台预检任务进行时第二包排队并回执：任务完成先展示第一包确认且第二包仍在队列；取消第一包确认后第二包确认自动出现。
- 恢复/修复提示存在时打开请求排队并回执；关闭恢复提示后自动进入确认；不触碰已安装首包和待打开包。
- 有界满额：恢复提示忙碌下连续打开 17 个路径，队列固定 16 项，第 17 个显示“打开队列已满”明确回执，不增长、不覆盖已有请求。
- 保留 P25o 既有冷启动、已有实例 Unicode 路径、取消不安装、非法路径拒绝、CLI `status`、真实 CLI 冷启动窗口与清理检查。

### 4. P25o2 已知边界与缺口

- **真实 UI 的修复动作**：本轮以恢复提示与后台预检任务覆盖忙碌态；`ManagementAction::Repair` 与其他后台动作共用 `state.job` 与 `ManagementDone`→`drain_queued_imports` 路径，未在私有桌面另行触发真实失败插件的修复按钮（后端修复事务沿用 P16 既有测试）。
- **关闭插件中心窗口**：队列属于当前 `PluginCenterView` 生命周期；若用户在有待打开队列时主动关闭插件中心窗口，队列随视图销毁，不跨窗口持久化；已显示的回执与拒绝行为均在窗口存续期间有效。
- **队列上限为视图级 16 项 + 运行时/平台待处理上限**：超过单层上限的请求会得到明确满额回执，不做无限堆积。
- **并发工作树**：本轮仅改 `runtime.rs`、`plugin-center` 队列相关源码与测试、`p25_open_acceptance.rs`、`docs/P25-open.md`；当前工作树中 P25p/P25c 等并行改动（`launcher-view`、`backend.rs`、`panel.rs`、历史剪贴板等）保留未动；完整桌面全目标 clippy 可能因并行文件未完成的告警/死代码提示受影响，本轮针对 plugin-center 与本轮示例的严格检查通过。

## 五、P25o3 续派：窗口失败保留重试与恢复代次隔离

### 1. 根因与修复

- **窗口失败/无句柄丢包**：旧实现在 `try_process_pending_open_files` 中先 `pop_front` 再调用 `request_plugin_center`；中心准备事件消费时 `open_center_window` 失败只报错，没有保留 `import`，而共享运行时句柄暂不可用时直接返回，用户已经收到 CLI“已转交”却在无窗口、无队列、仅一次错误卡的情况下丢失请求。
  - 运行时 `pending_open_files` 改为“视图确认接收后才出队”：先校验队首路径，已有插件中心时调用视图 `try_import_local_path` 并检查 `LocalImportDispatchOutcome`；`Started`/`Queued`/`DuplicateActive`/`DuplicateQueued` 才移除，`RejectedFull` 保留队首继续退避等待。
  - 无窗口时仅启动准备并保留队列；共享句柄缺失或 `CenterReady` 对应窗口创建失败时保留队首，按指数退避自动重试：200ms、400ms、800ms、1600ms、随后封顶 2000ms；主循环 `next_wait_timeout` 以重试截止时间截断空闲等待，避免热循环也不长期沉睡。
  - 同一失败周期只报告一次错误卡（`host:plugin-center`/`host:open-file`），文案明确“已保留待打开插件包，将自动重试，也可点击重试”；用户点击错误卡重试时 `RetryLaunch` 由运行时接管，清除旧卡与退避并在当前 tick 立即重试保留路径；成功入队/启动后统一清理错误卡与退避状态。
  - 插件中心视图新增 `try_import_local_path` 返回 `LocalImportDispatchOutcome`（`Started`/`Queued`/`DuplicateActive`/`DuplicateQueued`/`RejectedFull`），`set_notice_if_changed` 避免同一回执重复刷新 toast；`import_local_path` 保持原公开行为并委托新方法。
- **备份恢复后的迟到窗口准备事件与旧队列**：旧实现只关闭窗口并清零 `pending_center`/`pending_settings`，未清空 `host_events`/`center_events`/`settings_events`/`pending_open_files`，旧代次 `CenterReady`/`SettingsReady` 会在恢复后携带恢复前 `InitialData` 重新打开窗口或覆盖新状态。
  - 所有 `HostEvent::{CenterReady,SettingsReady,PanelDisableFinished}` 携带 `host_event_generation`；恢复开始时递增代次，并清空运行时四个事件队列、`pending_open_files`、退避/错误卡条目状态与旧面板禁用在途标记，关闭所有窗口/面板并清零 pending 标志；恢复后仅接受当前代次事件，旧代次事件直接忽略且不得改写 `pending_center`/`pending_settings`/面板禁用状态。
  - 恢复前的 `RestoreBackupRequested` 仍先关闭插件中心/设置窗口并释放旧视图队列；`release_for_restore` 清空插件宿主动作队列并销毁旧插件中心/设置服务，恢复后由新代次重新初始化。
- **测试注入**（仅 `debug_assertions`）：运行时新增 `inject_open_file_faults_for_test`、队列/错误报告/尝试次数查询、`queue_open_file_for_test`、`close_plugin_center_for_test`、`enqueue_stale_center_ready_for_test`（返回是否真实入队）、`begin_restore_for_test`/`restore_in_progress_for_test`，生产构建不编译。

### 2. 验证证据（P25o3）

环境：Windows 11 x64、Rust/Cargo 1.100.0、离线锁定依赖；私有桌面 `RunbaP25O-*` 与临时隔离根；安装确认仅在隔离 Test 环境逐个人工确认；未触碰真实前台、正式数据、系统剪贴板/跟踪、`target/soak` 或长测进程。

| 命令 | 结果 |
|---|---|
| `cargo test -p runba-plugin-center --lib --offline --locked` | **16 passed / 0 failed** |
| `cargo test -p runba-plugin-center --offline --locked --test input` | **4 passed / 0 failed** |
| `cargo test -p runba-desktop --lib launcher::runtime::tests --offline --locked` | **4 passed / 0 failed**（新增退避指数/上限与旧代次事件拒绝回归） |
| `cargo clippy -p runba-plugin-center --lib --tests --offline --locked -- -D warnings` | 通过，0 警告 |
| `cargo clippy -p runba-desktop --lib --example p25_open_acceptance --no-deps --offline --locked -- -D warnings -A clippy::too-many-arguments` | 本轮代码/示例通过；仅豁免并行 `panel.rs` 既有 `too_many_arguments` 告警（本轮未修改该文件） |
| `cargo build -p runba-desktop --offline --locked --bin runba --example p25_open_acceptance` + `target\debug\examples\p25_open_acceptance.exe --report target\p25-open-acceptance.json` | **PASS（28/28 checks）**；报告 `target/p25-open-acceptance.json` |
| `rustfmt --edition 2024 --check`（本轮文件）与 `git diff --check` | 通过（仅仓库既有 LF/CRLF 提示） |

私有桌面新增 5 项覆盖：

- `missing_runtime_handle_retains_open_path_and_reports_once`：注入一次无句柄故障，路径保留在运行时队列，错误卡仅报告 1 次，累计尝试 1 次、无中心窗口。
- `center_window_failures_backoff_without_repeated_error_card`：再注入连续 2 次插件中心窗口创建失败并排队第二个包，最终真实 GPUI 窗口恢复；累计失败尝试恰为 3 次（无热循环）、错误卡报告仍为 1 次且成功后清除，首包进入确认、次包仍在队列、已安装仅保留既有包。
- `preserved_inflight_paths_after_window_failure_keep_fifo_without_auto_install` / `retried_queue_drains_one_by_one_after_each_cancel`：保留的多个在途路径按 FIFO 逐个进入确认，取消后不自动安装。
- `backup_restore_clears_inflight_open_queue_and_rejects_stale_center_ready`：恢复前运行时队列保留 1 个在途路径；经真实备份恢复后队列清空、无恢复错误；注入旧代次迟到 `CenterReady` 确认已入队但不会重新打开插件中心，队列仍为空。

### 3. 已知边界

- 插件中心已打开且视图内部仍有待打开队列时主动关闭中心窗口，视图队列仍随窗口销毁（与 P25o2 边界一致）；运行时已确认入队的路径不再持有副本。
- 恢复代次隔离覆盖运行时准备事件/运行时队列/插件宿主动作；旧窗口实体关闭后由 GPUI 销毁，恢复期间新到达的打开请求按恢复后的新代次正常处理。
- 故障注入接口仅在测试构建编译；未验证 Release 构建下手动窗口创建失败、真实无 Tokio 句柄启动和跨平台 Unix 桌面恢复路径。

## 六、限制与未覆盖

1. **macOS Finder 事件未实机编译/验证**：当前主机为 Windows，无 macOS 目标标准库/SDK；`native_macos.rs` 新增的 `NSAppleEventManager`/`odoc` 动态处理器与 `fileURLValue`/alias 转换仅通过 rustfmt 语法解析与源码审查，**不能声称 macOS 编译、链接或 Finder 双击实测通过**。需要在真实 macOS 上验证 `CFBundleDocumentTypes` + LaunchServices 冷启动/已运行/多文件事件、NSAppleEventManager 处理器签名与内存管理、alias 强制转换（`typeAlias`→`typeFileURL`）以及 `-psn_*` 忽略行为。
2. **Unix 桌面接线未在 Linux/macOS 完整编译**：Linux 端 `runba-platform` 已通过 WSL 编译和 67 项单测；`crates/desktop` 的 Unix cfg 分支（`run_start_unix`、`unix_platform::start_platform`、CLI `status`/`rebind` Unix 分支）因未做桌面大型构建，仅做源码/接口/rustfmt 核对，需在 Linux/macOS 完整桌面构建中验证。`native_macos` 分支未编译。
3. **不存在的 macOS/Unix 实机交互**：未验证真实 Wayland/X11 桌面、托盘/快捷键、Finder、文件管理器打开方式与真实生产安装包；本任务仅接入已有预检/确认链路，不替代 P23/P25 实机验收。
4. **不执行真实安装确认**：验收只到确认弹层/取消，从未点击确认安装，也没有验证确认后的安装/升级/回滚（沿用 P11/P16/P25 既有验收；本任务禁止直接安装）。
5. **工作树并发边界**：未修改 `launcher-view`、`backend.rs`、`plugins.rs`、资源/剪贴板、根清单或 `Cargo.lock`；其他代理的并行改动保留。`cargo clippy -p runba-desktop --all-targets` 曾因并行 `p10_acceptance.rs` 的既有警告失败，并非本轮文件引入；已用 `--lib --example p25_open_acceptance --no-deps` 验证本轮代码无警告。
6. **未提交/未发布**：按派工未提交、推送或发布；未触碰 `target/soak` 或长测进程；临时 WSL 目标 `/tmp/runba-p25o-target` 仅用于离线平台测试，不进入仓库。

## 七、改动文件

P25o 基线改动（`d339787` 已合入）：

- `crates/platform/src/open_file.rs`（新增）
- `crates/platform/src/lib.rs`、`session.rs`
- `crates/platform/src/windows/{ipc,runtime}.rs`、`crates/platform/tests/windows_platform.rs`
- `crates/platform/src/unix/{ipc,mod,native,native_linux,native_macos,session}.rs`
- `crates/desktop/src/cli.rs`
- `crates/desktop/src/launcher/{runtime,unix_platform}.rs`
- `crates/desktop/tests/cli.rs`
- `crates/desktop/examples/p25_open_acceptance.rs`（新增）
- `docs/P25-open.md`（本文件）

P25o2 续派改动：

- `crates/desktop/src/launcher/runtime.rs`（初始化间隙回入打开队列；兼容 `ViewUpdate::WindowPinned` 转发）
- `crates/plugin-center/src/{model,controller,view,lib}.rs`（有界去重 FIFO 打开队列、忙碌态回执与空闲自动推进、逐个确认）
- `crates/desktop/examples/p25_open_acceptance.rs`（私有桌面 23 项验收）
- `docs/P25-open.md`（本文件补充）

P25o3 续派改动：

- `crates/desktop/src/launcher/runtime.rs`（窗口失败/无句柄保留队首与指数退避、错误卡去重与手动重试、恢复代次与队列清理）
- `crates/plugin-center/src/{controller,view,lib}.rs`（`LocalImportDispatchOutcome`、`try_import_local_path` 与通知去重）
- `crates/desktop/examples/p25_open_acceptance.rs`（私有桌面 28 项验收，含故障注入与恢复迟到事件回归）
- `docs/P25-open.md`（本文件补充）
