<!-- @author kongweiguang -->

# P25m Unix 设置适配（Linux / macOS）

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P23 macOS 记录](P23-macos.md)

任务依据：`P25gap` 第 7 项“非 Windows 系统集成与快捷键设置持久但不生效”。允许写入范围仅为 `crates/platform/src/system.rs`、`crates/platform/src/unix/`（保留既有 P23 代码）、`crates/desktop/src/launcher/unix_platform.rs` 与本文；未改根/平台清单、锁文件或其他文件，未提交、推送或发布，未操作真实桌面、用户配置或授权，未触碰 `target/soak`。

## 一、变更摘要

### 1. 主题与减弱动效（`crates/platform/src/system.rs`）

- Linux：
  - 显式覆盖环境变量 `RUNBA_THEME=dark|light`、`RUNBA_REDUCED_MOTION=1|0|true|false`（用于隔离测试或无桌面会话；不修改系统）。
  - 读取 `GTK_THEME`（名称含 `dark` 判深色，显式非 dark 判亮色）。
  - 读取 `$XDG_CONFIG_HOME` 或 `$HOME/.config` 下的 `gtk-4.0/settings.ini`、`gtk-3.0/settings.ini`（`gtk-theme-name`、`gtk-application-prefer-dark-theme`、`gtk-enable-animations`）与 `kdeglobals`（`[General] ColorScheme`、`[Colors:Window] BackgroundNormal` 亮度、`[KDE] AnimationDurationFactor<=0`）。
  - 仅当上述本机文件/环境未给出结论、当前不是 KDE 且生产探测允许时才调用只读 `gsettings get`（250ms 上限）读取 `org.gnome.desktop.interface` 的 `color-scheme`/`gtk-theme`/`enable-animations`；超时、缺失或失败回退亮色/允许动效。不写任何系统设置。
  - 提供内部 `Probe` 注入结构（fake HOME/XDG 与环境映射、关闭外部命令），单元测试不读取真实 HOME。
- macOS：
  - 同样支持 `RUNBA_THEME`/`RUNBA_REDUCED_MOTION` 显式覆盖。
  - 主线程通过 `NSApplication::sharedApplication` 的 `effectiveAppearance` + `name` 读取有效外观名称是否含 `Dark`；`NSWorkspace` 的 `accessibilityDisplayShouldReduceMotion` 读取减弱动效。因当前 `objc2-app-kit` 特性集未启用 `NSAppearance`/`NSAccessibility` 模块，使用 `objc2::msg_send!` 调用这两个只读属性；非主线程安全回退亮色/允许动效，不启动子进程。
- 公开签名保持不变：`system_prefers_dark() -> bool`、`system_reduced_motion() -> bool`。读取失败仍保守回退亮色/允许动效；不宣称可热监听系统外观变更（运行时在启动/设置应用时读取）。

### 2. Linux / macOS 开机自启（`crates/platform/src/system.rs`）

- 公开签名保持不变：`is_start_on_boot() -> Result<bool, String>`、`set_start_on_boot(&Path, bool) -> Result<bool, String>`。
- Linux：写 `$XDG_CONFIG_HOME/autostart/runba.desktop`（默认 `~/.config/autostart/runba.desktop`），内容包含 `[Desktop Entry]`、`Type=Application`、`Name=Runba`、按 Desktop Entry 规范引号/转义的 `Exec="<绝对路径>" start --hidden`、`Hidden=false`、`X-GNOME-Autostart-enabled=true` 与稳定标记 `X-Runba-Autostart=true`。
- macOS：写 `~/Library/LaunchAgents/dev.runba.launcher.plist`，`Label=dev.runba.launcher`、`ProgramArguments=[<绝对路径>, start, --hidden]`、`RunAtLoad=true`，XML 转义路径并保留 `Runba managed autostart / X-Runba-Autostart=true` 注释标记。
- 事务与安全：
  - 写入前校验绝对路径；相对路径在接触文件前拒绝。
  - 同目录创建 0600 临时文件（`create_new`）、`write_all`、`sync_all` 后原子 `rename` 覆盖；失败清理临时文件并保留旧文件。
  - 写入/删除后重新读取真实状态；回读不一致时恢复写前字节（或删除新建文件）并返回错误。
  - 只覆盖/删除带 Runba 管理标记的同名文件；外来同名文件拒绝覆盖和删除并保留原内容。
  - 目录创建只对新建目录使用 0700；已有目录权限不收紧。权限/布局失败返回包含路径与手动创建/删除说明的错误（“权限受限说明可选替代”）。
- 实现含内部 `StartupPaths` 注入（测试显式 fake HOME），Linux 测试仅在 `std::env::temp_dir()` 下创建临时根并在结束时清理，未触碰真实用户目录。

### 3. 全局快捷键动态改绑与独立条目热键

#### 共享规范与数据流

- `crates/platform/src/unix/shortcut.rs`：
  - `ShortcutSpec` 增加 `Clone` 与 `shared_label()`，输出设置模型使用的 `Ctrl/Alt/Shift/Win` 顺序规范写法。
  - `ShortcutStatus` 增加 `shared_requested_label() -> String` 与 `shared_active_label() -> Option<String>`；把 macOS `Option/Command`、Linux `Super` 显示名映射回共享设置规范名，避免 P21 设置回读不一致。
- `crates/platform/src/unix/native.rs`：
  - `NativeEvent` 新增 `ItemTrigger(String)`；原生热键触发条目事件时直接入队并唤醒主循环。
  - `NativeRuntime` 新增 `rebind(&ShortcutSpec) -> Result<(), String>`、`set_item_shortcuts(&[(String, ShortcutSpec)]) -> Result<(), String>`、`item_shortcuts() -> Vec<(String, String)>`，按目标平台转发；不支持的 Unix 目标空集合成功、非空集合明确返回替代说明。
- `crates/platform/src/unix/session.rs`：
  - `Session` 保存成功生效的 `item_shortcuts` 共享规范快照、待取 `item_triggers` 队列与 `pending_open_files` 预留队列。
  - `Session::rebind_shortcut`：先解析并检查与当前独立快捷键冲突，再调用 native；任一步失败都保持旧 `ShortcutStatus`、原生绑定与菜单不变，错误文本包含旧快捷键、备用入口（托盘菜单、`runba toggle`、`runba quit`）与候选建议。
  - `Session::set_item_shortcuts`：最多 64 条；校验条目 ID（非空、≤256 字节、首尾无空白、无控制字符、唯一）、快捷键解析/保留组合、条目间重复与全局键冲突；全部校验后交给 native 事务注册；native 失败不改旧 `item_shortcuts`。
  - 新增 `UnixSession` 公开接口：
    - `shared_shortcut_labels() -> (String, Option<String>)`
    - `rebind_shortcut(&str) -> Result<(), String>`
    - `set_item_shortcuts(&[(String, String)]) -> Result<(), String>`
    - `item_shortcuts() -> Vec<(String, String)>`
    - `take_item_triggers() -> Vec<String>`
    - `queue_open_file(PathBuf)` / `take_open_files() -> Vec<PathBuf>`（预留后续 open-file 转发）
  - `handle_native_event` 将 `ItemTrigger(id)` 放入队列，由桌面主线程在下一 tick 通过 `take_item_triggers` 取出执行现有条目链路。
  - 保持 P03 v1 IPC 行协议不变：`toggle` / `show` / `hide` / `ping` / `quit` 的解析、回执文本和 `quit` 等待清理/立即重启语义均未改；`handle_ipc_request` 注释标明后续 open-file 转发应新增独立分支入队，不改变现有响应格式。`pending_open_files` 目前仅为预留队列，不改变现有 IPC。
- `crates/desktop/src/launcher/unix_platform.rs`：
  - `UnixHostShell::status()` 使用共享规范标签填写 `HotkeyStatus.requested/active`，冲突时补充 `conflict_suggestions`；从而让 P21 设置保存、回读比较与重启恢复在 Linux/macOS 使用同一 Canonical 文本。
  - 实现 `HostShell::rebind`、`HostShell::set_item_shortcuts`、`HostShell::take_item_triggers`，分别转发到 `UnixSession`；后端无需新增平台分支即可执行条目热键触发。

#### Linux X11（实际事务实现 + Xvfb 回归）

- `X11Hotkey` 从单全局键扩展为管理器：持有同一条 `x11rb` 连接与 `root`，分别保存 `Option<X11Binding>` 全局键与 `Vec<X11Binding>` 独立键；每个绑定记录动作、`ShortcutSpec`、keycode、基础修饰位、Lock/M2 抓取变体、按下状态与去抖时间。
- 初始连接与抓键分离：初始 `XGrabKey` 冲突/不可用时仍保留连接和唤醒线程（`LinuxNative` 持有管理器），后续 `rebind` 可重新抢占；连接本身不可用才返回不可用报告。
- 改绑：检查独立键冲突；先完整抓取新全局键，成功后反注册旧全局键；任一步失败回滚新键并保留旧键。
- 独立键：先校验重复/全局冲突；先注册全部新条目键，全部成功后反注册旧集合；注册失败清理新抓取并保留旧集合；旧释放异常时尽力恢复旧集合并返回错误。错误均带托盘/系统快捷键/`runba toggle` 替代说明。
- 事件轮询按 keycode 与有效修饰位（忽略 Lock/M2）匹配具体绑定，沿用 250ms/500ms 自动重复去抖；全局触发 `Toggle`，条目触发 `ItemTrigger(item_id)`。
- Wayland：Portal `GlobalShortcuts` 的运行时改绑/独立键需要新的用户确认和会话生命周期，无法在同步 `HostShell` 调用中保证事务回滚；因此 `rebind_shortcut` 与非空 `set_item_shortcuts` 明确返回受限错误，保留旧绑定，并提示托盘菜单、`runba toggle`、系统快捷键设置手动绑定或重启 `--shortcut` 作为替代。空集合允许清除为无操作。

#### macOS Carbon（静态实现，待真机编译/验证）

- `CarbonHotkey` 扩展为单处理器多热键管理器：`EventHandlerRef` 安装一次，按唯一 `EventHotKeyId` 注册全局键与独立条目键；全局共享 `MAC_HOTKEY_ROUTES: Mutex<Vec<(u32, MacHotkeyAction)>>` 保存 ID→动作（`Toggle`/`Item(item_id)`），回调校验签名后按路由表转发 `NativeEvent::Toggle` 或 `ItemTrigger`，仍通过既有全局 `MAC_EVENT_SINK`/`NativeSender` 唤醒主循环。
- 初始按键冲突时仍保留管理器和处理器，便于后续改绑；改绑先注册新 ID 再反注册旧 ID，失败保留旧绑定；独立键先注册全部新集合再反注册旧集合，失败回滚新集合并尝试恢复旧绑定；`shutdown`/`Drop` 反注册全部热键并移除处理器。
- 因当前执行机无 macOS 目标标准库与 SDK，本节仅完成源码静态实现与 rustfmt 解析，**未编译、未链接、未实机运行**；真机需验证 Carbon 单处理器接收多热键事件、ID 路由、冲突错误码与 LaunchAgent 实际登录加载。

## 二、接口与兼容性

| 接口 | 变化 | 说明 |
|---|---|---|
| `system_prefers_dark` / `system_reduced_motion` | 签名不变，非 Windows 分支实现 | Linux 配置/只读 gsettings；macOS AppKit 只读属性；失败保守回退 |
| `is_start_on_boot` / `set_start_on_boot` | 签名不变，Unix 分支实现 | XDG Autostart / LaunchAgent；原子写、回读、失败恢复旧值 |
| `UnixSession::{rebind_shortcut,set_item_shortcuts,item_shortcuts,take_item_triggers}` | 新增公开方法 | 事务式快捷键与条目触发队列；P03 v1 `SessionUi`/`SessionStatus` 形状不变 |
| `UnixSession::{shared_shortcut_labels,queue_open_file,take_open_files}` | 新增公开方法 | 共享设置规范回读与后续 open-file 预留队列 |
| `HostShell::{rebind,set_item_shortcuts,take_item_triggers}` | Unix 实现补齐 | 复用既有桌面后端接口，不改 `HostShell` trait |
| `ShortcutStatus::{shared_requested_label,shared_active_label}` | 新增公开方法 | 仅读状态辅助，不改变 IPC/JSON 字段 |
| IPC 行协议 / 请求回执 | 不变 | 仍为 toggle/show/hide/ping/quit 与既有 `ok visible=...`/`err ...`；open-file 未加入解析 |

## 三、实测命令与证据

环境：Windows 11 x64 仅做源码、格式与 API/静态核对；WSL Ubuntu 22.04 使用独立临时工程，`RUSTUP_AUTO_INSTALL=0 RUSTUP_TOOLCHAIN=1.100.0`（既有 `rustc/cargo 1.100.0`），`CARGO_NET_OFFLINE=true CARGO_HOME=/mnt/c/Users/24052/.cargo`，临时工程 `/tmp/runba-p25m-work`（复制 `crates/{platform,application,domain}` 与临时 `Cargo.toml`，临时 `$ROOT/target`）。

| 命令 | 结果 |
|---|---|
| `rustup run 1.100.0 rustfmt --edition 2024 --check crates/platform/src/system.rs crates/platform/src/unix/*.rs crates/desktop/src/launcher/unix_platform.rs` | 退出 0；未执行全仓 fmt |
| `git diff --check -- crates/platform/src/system.rs crates/platform/src/unix crates/desktop/src/launcher/unix_platform.rs` | 退出 0（仅仓库既有 LF/CRLF 提示，无空白错误） |
| WSL 临时工程 `cargo check --offline -p runba-platform --lib --tests` | 退出 0，无警告 |
| WSL 临时工程 `cargo test --offline -p runba-platform --lib -- --test-threads=1` | **63 passed / 0 failed**（1.93s，含新增系统主题/动效/自启、共享标签、快捷键校验/失败保留/open-file 队列回归） |
| `RUNBA_X11_TEST=1 xvfb-run -a cargo test --offline -p runba-platform --lib unix::native_linux::tests::x11_hotkeys_rebind_and_item_shortcuts_are_transactional -- --exact --nocapture` | **1 passed / 0 failed**（独立 Xvfb；未操作真实桌面，未使用用户 DISPLAY） |

新增回归覆盖：

- `system::unix::tests::unix_theme_and_motion_honor_overrides_and_configs`、`unix_config_parsers_are_robust_to_variants`：环境覆盖、GTK/KDE 配置、亮色/动效回退，全部使用注入 fake HOME。
- `system::unix::tests::unix_autostart_rendering_and_parsing`：Linux desktop/LaunchAgent 渲染、转义与管理标记；`unix_autostart_roundtrip_uses_fake_home_only`：fake HOME 写/读/相对路径拒绝保留旧值/外来文件拒绝覆盖删除/停用；`unix_autostart_reports_permission_or_layout_alternative`：布局/权限失败返回手动替代提示。
- `unix::shortcut::tests::shared_shortcut_labels_match_settings_model`：macOS Option/Command、Linux Super 归一为设置规范值。
- `unix::session::tests::shortcut_settings_failures_preserve_state_and_support_shared_labels`：改绑/独立键校验失败保持旧状态、共享标签回读、open-file 预留队列；原有 IPC/唤醒/退出回归全部保留通过。
- `unix::native_linux::tests::x11_hotkeys_rebind_and_item_shortcuts_are_transactional`（仅在 `RUNBA_X11_TEST=1` 且隔离 Xvfb 下执行，否则跳过）：初始注册、改绑、独立键注册/替换、外部连接占用冲突时保留旧全局键/旧独立键、替换后旧键释放且新键被占用、重复/全局冲突保留当前集合。

## 四、限制与待验证

1. **macOS 未编译/未实机**：当前无 macOS 目标标准库/SDK。新增 `system.rs` macOS AppKit `msg_send!` 主题/动效、`native_macos.rs` Carbon 多热键管理器与 LaunchAgent plist 写入均需在真实 macOS 上通过 `cargo check`/clippy 与实机验证；特别核对 `effectiveAppearance`/`accessibilityDisplayShouldReduceMotion` 返回类型、Carbon 单事件处理器多热键回调、LaunchAgents 载入/权限与签名包行为。
2. **桌面/GPUI 未在本轮编译**：按派工“勿重编 workspace”，只验证平台 crate 独立工程；`unix_platform.rs` 只做源码与 rustfmt 检查，需主控完整构建后验证 `HostShell` 新方法接线、设置页保存/回读与重启恢复。`runtime.rs`/`backend.rs`/`settings-view` 均未改。
3. **Wayland 限制**：运行时不支持全局键改绑/非空独立键，明确返回错误并保留旧值及替代路径（托盘、`runba toggle`、系统快捷键设置手动绑定、`--shortcut` 重启）；持久化设置在 Wayland 上若需改绑会被设置事务回滚并显示错误，未强行假装成功。启动时 Portal 注册/手动绑定仍是既有 P23 行为。
4. **X11 测试边界**：Xvfb 测试验证真实 X11 抓取/释放/冲突与事务保留，不验证真实键盘事件到 `NativeEvent::ItemTrigger` 的端到端触发（需真实 X11 桌面或 XTEST），也不验证多键盘布局、GNOME/KDE 快捷键占用预检与真实窗口管理器组合；真实桌面交互留待主控/P25 实机重跑。
5. **主题/动效探测边界**：Linux 读取 GTK/KDE 配置与可选只读 gsettings（250ms 上限；不写系统）；GNOME 的 dconf 若无法通过 gsettings 查询则保守回退亮色/允许动效；KDE 颜色方案以名称/背景亮度启发式判断；未监听运行期系统外观变化（仍在启动/应用设置时读取）。macOS 非主线程调用会保守回退。
6. **自启边界**：只在 fake HOME/注入路径验证，未在真实用户 HOME、systemd/XDG 会话或 macOS launchd 中实际登录加载；LaunchAgent 仅生成 plist 文件，不执行 `launchctl bootstrap`（遵守不操作用户系统/不授权约束）。同名外来文件保护与临时文件原子替换已测；磁盘满/权限不足等 OS 级失败以错误+手动替代提示返回。
7. **预留 open-file**：只提供 `queue_open_file`/`take_open_files` 队列与 IPC 注释约定，未实现 `.runba` 文件关联、桌面 CLI 位置参数解析、单实例 open-file 转发事务（属 P25gap 第 1 项/P25a 与桌面后端协作范围）；现有 P03 v1 IPC 行协议完全兼容。
8. **未纳入**：`developer_mode` 仍是仅持久化/回读、无运行时消费者（需桌面/后端跨模块改造，超出本轮允许文件）；剪贴板历史等 P25gap 其他项未触碰。
