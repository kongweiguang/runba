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

## 四、限制与未覆盖

1. **macOS Finder 事件未实机编译/验证**：当前主机为 Windows，无 macOS 目标标准库/SDK；`native_macos.rs` 新增的 `NSAppleEventManager`/`odoc` 动态处理器与 `fileURLValue`/alias 转换仅通过 rustfmt 语法解析与源码审查，**不能声称 macOS 编译、链接或 Finder 双击实测通过**。需要在真实 macOS 上验证 `CFBundleDocumentTypes` + LaunchServices 冷启动/已运行/多文件事件、NSAppleEventManager 处理器签名与内存管理、alias 强制转换（`typeAlias`→`typeFileURL`）以及 `-psn_*` 忽略行为。
2. **Unix 桌面接线未在 Linux/macOS 完整编译**：Linux 端 `runba-platform` 已通过 WSL 编译和 67 项单测；`crates/desktop` 的 Unix cfg 分支（`run_start_unix`、`unix_platform::start_platform`、CLI `status`/`rebind` Unix 分支）因未做桌面大型构建，仅做源码/接口/rustfmt 核对，需在 Linux/macOS 完整桌面构建中验证。`native_macos` 分支未编译。
3. **不存在的 macOS/Unix 实机交互**：未验证真实 Wayland/X11 桌面、托盘/快捷键、Finder、文件管理器打开方式与真实生产安装包；本任务仅接入已有预检/确认链路，不替代 P23/P25 实机验收。
4. **不执行真实安装确认**：验收只到确认弹层/取消，从未点击确认安装，也没有验证确认后的安装/升级/回滚（沿用 P11/P16/P25 既有验收；本任务禁止直接安装）。
5. **工作树并发边界**：未修改 `launcher-view`、`backend.rs`、`plugins.rs`、资源/剪贴板、根清单或 `Cargo.lock`；其他代理的并行改动保留。`cargo clippy -p runba-desktop --all-targets` 曾因并行 `p10_acceptance.rs` 的既有警告失败，并非本轮文件引入；已用 `--lib --example p25_open_acceptance --no-deps` 验证本轮代码无警告。
6. **未提交/未发布**：按派工未提交、推送或发布；未触碰 `target/soak` 或长测进程；临时 WSL 目标 `/tmp/runba-p25o-target` 仅用于离线平台测试，不进入仓库。

## 五、改动文件

- `crates/platform/src/open_file.rs`（新增）
- `crates/platform/src/lib.rs`、`session.rs`
- `crates/platform/src/windows/{ipc,runtime}.rs`、`crates/platform/tests/windows_platform.rs`
- `crates/platform/src/unix/{ipc,mod,native,native_linux,native_macos,session}.rs`
- `crates/desktop/src/cli.rs`
- `crates/desktop/src/launcher/{runtime,unix_platform}.rs`
- `crates/desktop/tests/cli.rs`
- `crates/desktop/examples/p25_open_acceptance.rs`（新增）
- `docs/P25-open.md`（本文件）
