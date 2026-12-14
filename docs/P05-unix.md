<!-- @author kongweiguang -->

# P05 Unix 平台适配（macOS / Linux X11 / Wayland）

2026-12-14 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [界面设计](../../../docs/界面设计.md)

本文记录 P05v 对 P05u 的返工：保留已验收的 Unix 单实例/IPC，新增 macOS 与 X11 的真实系统热键和托盘/菜单，Wayland 尝试 `GlobalShortcuts` Portal 注册并保留手动绑定降级，所有原生事件统一进入现有 `SessionUi` 会话循环。Windows 与根协调仍由 Pi A 的 P05a 负责；本任务没有修改根清单、`Cargo.lock`、`crates/platform/src/lib.rs`、桌面 CLI 或其他共享文件。

## 一、本次返工结论

| 能力 | macOS | Linux X11 | Linux Wayland | 事件接线 |
|---|---|---|---|---|
| 单实例 + 按用户/profile 隔离 IPC | 实际实现（Unix 套接字 + 文件锁） | 实际实现 | 实际实现 | 客户端 → 会话循环 |
| 原生全局唤起注册 | **实际实现**：Carbon `RegisterEventHotKey` | **实际实现**：`x11rb` `XGrabKey` | **尝试实际注册**：`ashpd` `GlobalShortcuts` Portal | 回调/事件 → `NativeEvent::Toggle` |
| 冲突检测与释放 | 注册返回 `eventHotKeyExistsErr` → 冲突；退出 `UnregisterEventHotKey` + 移除处理器 | 抓键返回 `BadAccess` → 冲突；退出逐项 `UngrabKey` + flush | Portal 拒绝/取消/会话关闭 → 降级；退出发送取消并关闭 Portal session | 冲突写入 `ShortcutStatus.conflict`，保留菜单/`runba toggle` |
| 系统托盘/菜单 | **实际实现**：`tray-icon` + AppKit `NSStatusItem` + muda 菜单 | **实际实现（标准 SNI）**：`ksni` StatusNotifierItem，无 GTK/libappindicator 依赖 | 同 X11（SNI over D-Bus） | 菜单/左键 → `NativeEvent::{Toggle,Quit}` |
| 屏幕定位/焦点 | 沿用 JXA/AppKit 探测与焦点恢复 | 沿用 xrandr/xdpyinfo 与 xprop/xdotool | 几何/焦点受限时明确降级 | `SessionUi::show/hide` 不变 |

托盘差异说明：Linux 使用 freedesktop StatusNotifierItem（SNI）；桌面需提供 `org.kde.StatusNotifierWatcher`（KDE、Xfce 常见，GNOME 需 AppIndicator 扩展）。没有 watcher 时不伪造成功，`TrayReport::Unavailable` 会写入状态并按“快捷键/`runba toggle` 仍可用”继续运行。macOS 状态项必须在主线程创建；非主线程调用会明确降级，而不是悄悄失败。

## 二、原生事件如何进入现有会话循环

新增 `native.rs` 统一两类投递：

```text
Carbon 回调 / X11 KeyPress / SNI 菜单 / Portal Activated
        └─ mpsc / 直接 poll ─→ NativeRuntime::poll()
                                  └─ Session::handle_native_event()
                                      ├─ Toggle → Session::toggle() → SessionUi::show/hide
                                      ├─ Quit   → 退出 → Session::shutdown_ui()
                                      └─ 注册结果 → ShortcutStatus / 托盘菜单刷新
```

- `NativeRuntime` 在会话启动时创建原生资源，会话每个轮询 tick 调用 `poll()`；返回的 `NativeEvent` 由 `Session::handle_native_event` 处理，不另建第二套显隐状态。
- 原生 `Toggle` 与 IPC `toggle` 走同一个 `Session::toggle()`：显示前捕获焦点、计算位置、调用 `SessionUi::show`；隐藏时调用 `SessionUi::hide` 并恢复焦点；每次状态变化都同时更新 `SessionUi::update_menu` 与原生托盘菜单。
- 原生 `Quit` 与 IPC `quit` 走同一退出清理：隐藏窗口、恢复焦点、`SessionUi::quit`、释放热键/托盘/Portal、删除套接字并释放文件锁。
- 注册结果会写回 `ShortcutStatus`：成功时 `native_registration = true`、`native_shortcut = Some(...)` 并从说明中移除“尚未注册”旧文案；冲突时写入 `conflict` 与改键候选；Wayland Portal 异步失败时写入 `portal` 与手动绑定说明。菜单状态行会相应显示“已注册”或冲突原因。
- 托盘菜单动作只通过 channel/回调投递，不直接调用 UI；D-Bus/Carbon/AppKit 回调线程不执行阻塞工作。

## 三、公开入口与 P09 接线

公开 API 保持 P05u 的 `run_session(command, profile, shortcut) -> Result<(), String>`，并保留：

- `run_session_with_options` / `run_session_with_ui` / `run_session_with_ui_options`
- `SessionUi { show, hide, update_menu, quit, manages_focus }`
- `SessionOptions { show_on_start }`
- `shortcut_status`、`compute_window_placement`、`capture_focus`/`restore_focus`
- `ShortcutStatus` 新增公开字段：`native_shortcut: Option<String>`、`tray_available: bool`、`tray_reason: Option<String>`

P09 约定：

1. **线程边界**：macOS 的 `NSStatusItem` 与 Carbon 热键处理器必须在主线程初始化。CLI 入口在主线程调用 `run_session` 满足该约束；P09 若在主线程运行 GPUI，应把平台会话放在拥有 AppKit 主循环的线程，或在非主线程启动时接受明确的“主线程不可用”降级。Linux 没有此限制。
2. **代理不阻塞**：`SessionUi::show/hide/update_menu/quit` 在平台会话线程调用，代理只向 GPUI 前台发送消息后立即返回；真实窗口渲染完成不以回调返回为证据。
3. **定位映射**：`WindowPlacement` 的坐标继续是平台窗口坐标系；转换为共享 `placement::WindowPlacement` 时，`rect` 用 `x/y/width/height`，`monitor` 用 `MonitorInfo` 完整矩形，`work_area` 用 `work_*`，`dpi = (scale * 96.0).round()`；`monitor = None` 时交给 GPUI/合成器居中，不能伪造屏幕。
4. **菜单模型**：`update_menu` 收到 `MenuEntry`，其中 `action = Some(MenuAction::Toggle/Quit)` 的项对应会话动作，`action = None` 是只读状态行。原生托盘已经由平台创建并消费同一模型；P09 若额外绘制菜单，应复用 `menu_entries` 并调 `run_session("toggle"/"quit")` 保持单一状态源。
5. **焦点**：`manages_focus = true` 时平台在显示前捕获、隐藏/退出后恢复焦点；P09 自已管理焦点时可返回 `false`。Wayland 下捕获会明确降级为不可用。
6. **隐藏启动**：`SessionOptions { show_on_start: false }` 供登录自启使用；当前桌面 CLI 的 Unix 分支尚未转发 `--hidden`（根协调维护），后续可由 Pi A 接入该入口，本任务未改 CLI。

## 四、依赖清单需求（由 Pi A 集成）

**本任务没有修改 `Cargo.toml` 或 `Cargo.lock`。** 以下依赖使用工作区中已存在的传递版本或缓存版本；Linux 侧已在 WSL 无网络临时工程实际编译，macOS 侧仅做 API/源码审阅与格式检查，需在 macOS 实机编译验证。Pi A 需在 `crates/platform/Cargo.toml` 增加以下直接依赖并同步锁文件：

```toml
[target.'cfg(target_os = "linux")'.dependencies]
x11rb = "=0.13.2"
ksni = { version = "=0.3.6", default-features = false, features = ["blocking", "async-io"] }
ashpd = { version = "=0.13.13", default-features = false, features = ["async-io", "global_shortcuts"] }
async-io = "=2.6.0"
futures.workspace = true

[target.'cfg(target_os = "macos")'.dependencies]
tray-icon = { version = "=0.26.1", default-features = false }
objc2-app-kit = { version = "=0.3.2", default-features = false, features = [
    "std",
    "NSApplication",
    "NSResponder",
    "NSEvent",
    "NSRunningApplication",
] }
objc2-foundation = { version = "=0.3.2", default-features = false, features = [
    "std",
    "NSDate",
    "NSRunLoop",
    "NSObjCRuntime",
    "NSString",
    "NSThread",
] }
```

说明：

- `x11rb 0.13.2`、`ashpd 0.13.13`、`zbus 5.19.0`、`objc2-app-kit 0.3.2`、`objc2-foundation 0.3.2` 已在当前工作区 `Cargo.lock` 中作为 GPUI 传递依赖存在；增加直接边仍需更新锁的包依赖列表。
- `ksni = 0.3.6` 与 `tray-icon = 0.26.1` 是新的直接包（Linux SNI / macOS AppKit 封装），会引入其各自传递依赖（如 `muda`、`crossbeam-channel`、`png` 等）。两者均已选择成熟、维护中的目标专用实现；没有选择 GTK/libappindicator，避免要求用户另装运行环境。
- Linux 关闭 ksni 默认 tokio，改用 `async-io + blocking`，并让 ashpd 使用 `async-io` 后端；没有新增 tokio 运行时。
- 若 Pi A 决定先不集成 macOS 依赖，`native_macos.rs` 只在 `cfg(target_os = "macos")` 编译，Windows 工作区不受影响；Unix/macOS 目标会在补依赖前无法编译，这是本任务明确的交接条件。

## 五、验证命令与结果

### 已运行

环境：Windows 11 宿主 PowerShell 7；WSL 已有 Ubuntu 22.04，仅在独立临时目录 `/tmp/runba-p05v-unix`、`/tmp/runba-p05v-x11` 和 `/tmp/runba-cargo-home` 操作。临时工程用仓库缓存的 crates 源码离线解析（不联网、不改仓库锁），使用 WSL 现有 stable `1.100.1` 编译；显式设置 `XDG_SESSION_TYPE` / `DISPLAY` / `WAYLAND_DISPLAY` / `DBUS_SESSION_BUS_ADDRESS` 控制会话类型。

```powershell
# Windows 宿主格式检查（项目工具链）
rustfmt +1.100.0 --edition 2024 --check (Get-ChildItem crates/platform/src/unix -Filter *.rs).FullName

# WSL 临时工程（linux target 依赖）：
# cargo clippy --offline --all-targets -- -D warnings
# cargo test --offline --lib -- --test-threads=1

# WSL 真实 X11 行为：仅启动临时 Xvfb，不连接用户桌面；DBUS 指向不存在的临时 bus
xvfb-run -a -s '-screen 0 1280x800x24' env \
  XDG_RUNTIME_DIR=/tmp/runba-p05v-x11 \
  XDG_SESSION_TYPE=x11 DBUS_SESSION_BUS_ADDRESS=unix:path=/tmp/runba-p05v-no-bus \
  cargo test --offline --test x11_native -- --nocapture --test-threads=1
```

结果：

- `rustfmt --check` 通过。
- WSL 隔离工程 `cargo clippy --offline --all-targets -- -D warnings` 通过，无警告。
- WSL 单元测试 **24/24 通过**，新增覆盖：ARGB 图标、X11 keysym/ModMask、Portal trigger 格式、原生事件到 `SessionUi` 的 Toggle/状态回写、冲突候选和菜单“已注册”文案。
- **真实 X11 集成测试 1/1 通过**（Xvfb 虚拟显示 + XTest 注入，不占用真实桌面）：
  - 首次 start 注册 X11 快捷键，初始显示并经 `SessionUi::show` 投递；
  - XTest 按 `Alt+Space`，会话收到真实 `KeyPress` 并 `hide`，再次按键恢复 `show`；
  - 第二个 profile 抢同组合得到 `BadAccess` 并显示冲突，未破坏第一个实例；
  - 两个实例退出后，同 profile 重新启动可再次注册，证明 `UngrabKey` 与连接关闭生效；
  - 无 StatusNotifierWatcher 时托盘明确报不可用，热键仍工作。
- **Wayland 失败降级测试 1/1 通过**：在 `XDG_SESSION_TYPE=wayland`、DBUS 指向不存在路径时，Portal 后台线程返回可读失败，会话仍能初始显示并正常 quit，说明失败路径不会阻塞事件循环；真实 Portal 成功路径仍未验证。
- 既有单实例/IPC 测试及公开 `run_session` 冒烟保持通过（start/toggle/quit、重复 start 转发、幂等 quit、套接字清理、路径/权限）。

### 未运行/未验证

- **真实 macOS**：Carbon `RegisterEventHotKey` 冲突码与释放、AppKit 状态项、muda 菜单动作、`NSApplication.nextEventMatchingMask`/Carbon `ReceiveNextEvent` 泵、焦点恢复均未在 macOS 实机编译或运行；`native_macos.rs` 仅在 Windows 上通过 rustfmt 语法检查。
- **真实 Wayland Portal**：没有 Wayland 合成器/`xdg-desktop-portal` 环境，`CreateSession`/`BindShortcuts` 用户确认、`Activated` 投递、会话关闭与手动绑定降级未实机验证；Portal preferred trigger 写法按 XDG shortcuts 约定实现，需实机核对桌面接受度。
- **真实 SNI 托盘**：Xvfb 下没有 `org.kde.StatusNotifierWatcher`，只验证了不可用路径；KDE/GNOME AppIndicator/Xfce 的真实图标、菜单点击、动态菜单刷新未验证。
- **真实 X11 桌面**：多屏、Xft/DPI、CapsLock/NumLock 组合、键盘布局差异、真实焦点恢复未验证；Xvfb 只验证标准 XTest/键盘映射路径。
- 完整主仓 Linux 编译需等 Pi A 合并上面的目标依赖并更新锁；本任务不做清单/锁修改，也没有在 Windows 编译 `cfg(unix)` 分支。
- 未执行系统配置写入、提权、系统跟踪、实际桌面占用、提交或发布。

## 六、文件与边界

本任务只修改：

- `crates/platform/src/unix/`（`mod.rs`、`native.rs`、`native_linux.rs`、`native_macos.rs` 及既有模块）
- `docs/P05-unix.md`

工作区中其他执行者并行产生的清单、CLI、Windows、P06 与共享文档改动未触碰。下一轮主控验收应先由 Pi A 合并依赖清单/锁，再在 macOS、真实 X11 和 Wayland 上分别复跑原生入口，不以本文件中的 Xvfb 结果替代实机验收。
