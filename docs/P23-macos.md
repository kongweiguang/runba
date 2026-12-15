<!-- @author kongweiguang -->

# P23m/P23n/P23o/P23p/P23q macOS 平台验收准备与局部修复

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P05 Unix 适配](P05-unix.md)

任务基线：P18–P21 已验收提交 `a43d255`，P22 工作树为可用候选；当前执行机为 Windows 11 x64，没有 macOS 实机。P23m 新增 `tests/platform/macos/run_gate.sh`；P23n 在原会话只修改 `crates/platform/src/unix/` 与本文；P23o 修复 P23n 在 `desktop.rs` 把 macOS 专用函数 cfg 掉后 Linux 共享 match 的 4 个编译错误，并用已有 `x11rb` 补 X11 `_NET_ACTIVE_WINDOW` 原生焦点捕获/恢复（外部命令仅作回退）。**P23p（返工）只修复 P23r 问题 1/3**：把 IPC、原生快捷键、托盘/菜单和 Wayland Portal 事件接入 `WakeHandle`，IPC 与 X11 共用的 fd 监视线程用 POSIX `poll(2)` 阻塞并在主线程排空后 rearm（不忙等、退出 `join` 回收）；`quit` 等待会话套接字和单实例锁真正释放，`start` 在旧实例退出窗口内有界重试，支持退出后立即重启。未写根清单、`crates/platform/Cargo.toml` 或锁文件（当前工作树中 Pi A 已整合 `objc2` 与 AppKit 特性，本轮未触碰），未提交、推送、发布或转派，未触碰 `target/soak` 长测与其他项目，未处理 P23r 问题 2。**没有任何 macOS 编译、链接或实机运行结论**；Linux 仅在 WSL 临时工程完成平台 crate 编译/单测（P23p 50/50，P23q 53/53），完整主仓 Linux/桌面重建另派。

**P23q（续派）核验 P23r2 第 1/2 项**：第 1 项将 IPC fd 监视扩展为动态集合，已接受但延迟写入的连接、分片请求与待写回执均由 `poll(2)` 直接唤醒，不再依赖 1 秒兜底且在 deadline 检查前先尝试非阻塞读写；新增真实 `run_blocking` 生产等待回归（延迟分片、半包超时、quit 退出，无手动 poll）。第 2 项核对锁定 `ashpd 0.13.13` 源码确认 `request.response()` 仅同步取出已由 `Proxy::request` 准备好的结果，不等待用户确认；用户确认等待发生在已被 `select(..., shutdown)` 包裹的 `bind_shortcuts` future 内，因此不按该错误前提修改 `native_linux.rs`，仅记录实际残余风险（错误/取消分支的未包裹 `session.close().await` 可能阻塞 `shutdown` 的 `join`）交主控/P23l3 判断。本轮只改 `crates/platform/src/unix/{wake,session}.rs` 与本文，`ipc.rs` 与 `native_linux.rs` 未改。

## 一、交付物

| 路径 | 用途 |
|---|---|
| `tests/platform/macos/run_gate.sh` | 供真实 macOS 重跑的隔离门禁脚本（bash 3.2 兼容）：`static` / `host` / `interactive` / `all`，区分静态检查、Aqua 实机隐藏生命周期与人工交互清单 |
| `crates/platform/src/unix/{native_macos,desktop,shortcut,session,ipc,paths}.rs` | P23n 修复：菜单导入、过时 API、GPUI 嵌入事件泵、macOS 原生探测/焦点、非阻塞 IPC、启动探测与 UID 获取；P23p 在 `paths.rs` 新增非侵入式锁释放检查、在 `session.rs` 接入唤醒/退出清理 |
| `crates/platform/src/unix/wake.rs` | P23p 新增：`WakeHandle` 可替换唤醒槽与 `FdWatcher` POSIX `poll(2)` 监视线程（控制套接字 rearm/stop，停止时 join 回收） |
| `crates/platform/src/unix/{native,native_linux,native_macos}.rs` | P23p 修改：`NativeSender` 统一事件入队+唤醒；Linux X11 fd 监视与托盘/Portal 唤醒、Portal 线程可取消并 join；macOS 菜单/托盘全局 `set_event_handler` 与 Carbon 热键统一转发到全局 sink 后唤醒 |
| `crates/desktop/src/launcher/unix_platform.rs` | P23p 修改：`RuntimeHost::set_wake_notifier` 转发到 `UnixSession::set_wake_notifier`，让 GPUI 主循环的 `Notify` 立即被 IPC/原生事件唤醒 |
| `docs/P23-macos.md` | 静态证据、P23n/P23o/P23p/P23q 修复、依赖整合状态、仍存实机缺口与主控反馈 |
| `crates/platform/src/unix/wake.rs`（P23q 扩展） | `WatchTarget` 可读/可写方向与 `FdWatcher` 动态目标更新（控制行 `u <count> <fd>:<mask>`，`q` 停止），线程同时 `poll(2)` 控制通道与监听/客户端/X11 fd；目标就绪只唤醒一次并等主线程 update/rearm，停止时 join |
| `crates/platform/src/unix/session.rs`（P23q 修改） | `refresh_ipc_watcher` 每次 poll 后把监听套接字与全部待处理连接（读请求监视可读、写回执监视可写）同步给 `FdWatcher`；deadline 检查移到一次非阻塞读写之后；shutdown/Drop 停线程后清空待处理连接；新增生产 `run_blocking` 分片/超时/退出回归 |

## 二、实际执行命令与证据

环境：Windows 11 专业版 10.0.26300.0，PowerShell 7.7.0，`rustc 1.100.0 (0ef1bc386 2026-11-09)`，`cargo 1.100.0 (3acc79c0c 2026-11-05)`。P23m/P23n/P23o 阶段只做局部格式/源码/API 对照，P23p/P23q 追加 WSL 临时工程平台 crate 编译与单测（见下表）；未全局 fmt、未构建完整主仓、未安装 macOS 目标或 SDK、未运行重型编译或长测。

| 命令 | 实际结果 |
|---|---|
| `rustc +1.100.0 --version`、`cargo +1.100.0 --version` | 输出 1.100.0 版本 |
| `cargo metadata --locked --offline --no-deps --format-version 1`（P23m） | 退出 0，解析出 21 个 workspace 包 |
| `cargo tree --locked --offline --workspace --target aarch64-apple-darwin --prefix none`（P23m） | 退出 0；`gpui-kit 0.13.0`、`gpui-fast 0.1.22`、`nsh-platform-gpui 0.9.0`、`tray-icon 0.26.1`、`objc2-app-kit 0.3.2`、`objc2-foundation 0.3.2`、`mac-notification-sys 0.6.16`、`apple-native-keyring-store 1.0.3`、`security-framework 3.7.0`；无 `x11rb`/`ksni`/`ashpd` |
| `cargo tree --locked --offline --workspace --target x86_64-apple-darwin --prefix none`（P23m） | 退出 0；关键包与 Apple Silicon 一致，无 Linux 专属适配包 |
| `cargo tree ... --target aarch64-apple-darwin -i x11rb`、`--target x86_64-apple-darwin -i ksni`（P23m） | 输出 “nothing to print.”，目标树未拉入 Linux 依赖 |
| `rustc +1.100.0 --print target-libdir --target aarch64-apple-darwin` / `x86_64-apple-darwin`（P23m） | 目录 `Test-Path` 均为 `False`：未安装 macOS 目标标准库，未交叉编译 |
| `rustfmt +1.100.0 --edition 2024` 仅对本次修改的 6 个 `crates/platform/src/unix/*.rs` 格式化，随后 `rustfmt ... --check` 同一文件集 | 退出 0；未执行全仓 `cargo fmt` |
| `git diff --check -- crates/platform/src/unix` | 退出 0（仅提示 Git 换行转换；无空白错误） |
| `rg` 静态核对修改后源码 | `native_macos.rs` 已无根路径 `tray_icon::menu::{Accelerator`、无 `objc2_foundation` 的 `MainThreadMarker`、无 `ReceiveNextEvent(0, ...)`；`desktop.rs` 已无 `osascript`、`MACOS_LAYOUT_SCRIPT`、`MACOS_FOCUS_SCRIPT` 及 macOS 分支的 `run_tool("open"`；`session.rs` 启动仍调用离线 `shortcut::status_from_spec` |
| 对照本机 Cargo registry 源码（未联网） | `tray-icon 0.26.1` 的 `menu` 为 `pub use muda::*`，`muda 0.21.2` 只在 `pub mod accelerator` 暴露 `Accelerator`；`objc2 0.6.5` 导出 `MainThreadMarker`，`objc2-foundation 0.3.2` 的同名重导出标 `deprecated`；`objc2-app-kit 0.3.2` 的 `NSScreen::{screens,frame,visibleFrame,localizedName}`、`NSScreen::backingScaleFactor`（需 `objc2-core-foundation` 特性）、`NSWorkspace::{sharedWorkspace,frontmostApplication,runningApplications}`（需 `NSWorkspace` 特性）、`NSEvent::mouseLocation`、`NSRunningApplication::activateWithOptions` 及 `NSApplicationActivationOptions::ActivateAllWindows` 签名均已核对 |
| `wsl -e bash -n /mnt/c/.../tests/platform/macos/run_gate.sh` 与 `--help`（P23m，本轮脚本未改） | 退出 0；只验证 bash 语法与帮助文本，不是 macOS 运行验证 |
| `git status --short` | 修改集中在 `crates/platform/src/unix/`、`crates/desktop/src/launcher/unix_platform.rs`（P23p）与 `docs/P23-macos.md`；`tests/platform/macos/run_gate.sh` 为 P23m 新增；未修改根清单或锁；`crates/platform/Cargo.toml` 的改动属于并行 Pi A 任务，本轮未触碰 |
| WSL Ubuntu 22.04 临时工作区：复制 `crates/{platform,application,domain}` + 临时 `Cargo.toml`、临时 CARGO_HOME 只读符号链接 `/root/.cargo` 与 `/mnt/c/Users/24052/.cargo`（并复制 Windows 索引）、临时 target；`RUSTUP_TOOLCHAIN=stable` 使用既有 `rustc/cargo 1.100.1` | `cargo check --offline -p runba-platform --lib --tests` 退出 0（126 包，13.34s）；`cargo test --offline -p runba-platform --lib` **44 passed / 0 failed**（含 P23n 新增离线状态、慢 IPC 与 X11 窗口号测试）；临时目录 `/tmp/runba-p23o-platform-check` 已清理，未写仓库 target/锁、未改 `/root/.cargo`、未触碰其他任务/长测 |
| 环境备注（P23o） | 首次 WSL 版本查询未固定工具链时，rustup 曾因仓库 `rust-toolchain.toml` 自动将 `1.100.0` 补装到 WSL 用户 `/root/.rustup`；后续验证显式固定 `RUSTUP_TOOLCHAIN=stable`、`RUSTUP_AUTO_INSTALL=0` 并使用临时 CARGO_HOME/target。未改仓库清单、锁、`/root/.cargo` 或 WSL 系统软件/服务 |
| P23p 源码/格式检查 | 对本次修改的 `crates/platform/src/unix/*.rs`（含新增 `wake.rs`）与 `crates/desktop/src/launcher/unix_platform.rs` 执行 `rustup run 1.100.0 rustfmt --edition 2024 --check ...`，退出 0；`git diff --check -- crates/platform/src/unix crates/desktop/src/launcher/unix_platform.rs docs/P23-macos.md` 退出 0（只有仓库既有 LF/CRLF 提示，无空白错误）。未执行全仓 fmt |
| P23p 本地 registry API 核对 | 对照 `tray-icon 0.26.1` `TrayIconEvent::set_event_handler<F: Fn(TrayIconEvent)+Send+Sync+'static>(Option<F>)` 与 `muda 0.21.2` `MenuEvent::set_event_handler<F: Fn(MenuEvent)+Send+Sync+'static>(Option<F>)` 源码；两者均用 `OnceLock/OnceCell::set`，首次安装后闭包长期有效。`native_macos.rs` 的全局回调每次从 `MAC_EVENT_SINK` 读取当前会话 `NativeSender`，重启会话无需重装 handler |
| P23p WSL 临时工程编译与单测 | WSL Ubuntu 22.04，`RUSTUP_AUTO_INSTALL=0 RUSTUP_TOOLCHAIN=1.100.0`（实测 `rustc/cargo 1.100.0`），`CARGO_NET_OFFLINE=true CARGO_HOME=/mnt/c/Users/24052/.cargo`；临时工程 `/tmp/runba-p23p-work` 复制 `crates/{platform,application,domain}` 并生成只含这三包的临时 `Cargo.toml`，目标目录 `$ROOT/target`。`cargo check --offline -p runba-platform --lib --tests` 退出 0 且无警告（首次锁定 126 包）；`cargo test --offline -p runba-platform --lib -- --test-threads=1` **50 passed / 0 failed**（0.45s），随后默认并行再重复 5 次均 **50 passed / 0 failed**（0.14–0.16s）。新增回归：`unix::wake::tests::{fd_watcher_wakes_waits_for_rearm_and_stops,fd_watcher_stops_idle_poll_blocking_thread}`、`unix::native::tests::native_sender_delivers_event_and_wakes`、`unix::session::tests::{ipc_watcher_wakes_notifier_and_shutdown_allows_restart,quit_waits_for_cleanup_and_immediate_restart_succeeds,start_retries_lock_after_previous_holder_releases}`；临时目录与脚本已清理，未写仓库 target/锁、未触碰其他任务/长测 |
| P23p 未运行的检查 | 未编译 `crates/desktop`（需 GPUI/整套桌面依赖，按约束不新建大型构建），`unix_platform.rs` 只做源码/接口签名与 rustfmt 检查；未运行真实 macOS 或 Linux X11/Wayland 桌面；未验证 `native_macos.rs` 的 macOS cfg 编译分支；共享计划/进度文档未由本轮修改 |
| P23q 源码/格式检查 | 对本轮修改的 `crates/platform/src/unix/{wake,ipc,session}.rs` 执行 `rustup run 1.100.0 rustfmt --edition 2024 --check ...`，退出 0；`git diff --check -- crates/platform/src/unix/wake.rs crates/platform/src/unix/ipc.rs crates/platform/src/unix/session.rs docs/P23-macos.md` 退出 0（仅既有 LF/CRLF 提示，无空白错误）。未改动 `native_linux.rs` 与 `ipc.rs` |
| P23q 锁定 `ashpd 0.13.13` 源码核对 | 本地 registry 源码（未联网）：`proxy.rs:206-224` `Proxy::request` 用 `try_join!(request.prepare_response(), call_method(...))`，等 Response 信号后才返回 `Request`；`desktop/request.rs:245-264` `prepare_response` await `Response` 信号并存入 `Mutex<Option<Result<T, Error>>>`；`request.rs:266-270` `response(&self)` 为同步 `self.2.lock().unwrap().take().unwrap()`，只取已完成结果不等待；`desktop/global_shortcuts.rs:287-301` `bind_shortcuts` 返回 `proxy.request(...).await`。因此“`request.response()` 等待用户确认阻塞 Portal 线程”前提不成立，无需改 `native_linux.rs` |
| P23q WSL 临时工程编译与单测 | WSL Ubuntu 22.04，`RUSTUP_AUTO_INSTALL=0 RUSTUP_TOOLCHAIN=1.100.0`，`CARGO_NET_OFFLINE=true CARGO_HOME=/mnt/c/Users/24052/.cargo`；独立临时工程 `/tmp/runba-p23q-work` 复制 `crates/{platform,application,domain}` + 临时 `Cargo.toml` 与 `$ROOT/target`。`cargo check --offline -p runba-platform --lib --tests` 退出 0 无警告（3.13s，增量）；`cargo test --offline -p runba-platform --lib -- --test-threads=1` **53 passed / 0 failed**（1.82s）；`cargo test ... production_wait` 连续 3 次均 **2 passed / 0 failed**（各 1.11s）。新增：`unix::wake::tests::fd_watcher_tracks_updated_targets`、`unix::session::tests::production_wait_handles_delayed_fragmented_ipc_and_quit`、`production_wait_times_out_idle_fragmented_client_without_blocking_session`。临时目录/脚本已清理；未触碰 `/var/tmp/runba-p23l2` 或 `target/soak` |
| P23q 未运行项 | 未编译 `crates/desktop`/GPUI；未运行真实 Wayland Portal 确认对话框或真实 X11 桌面；未验证错误/取消分支下 `session.close().await` 的 D-Bus 卡顿；未修改 `native_linux.rs`（属 P23l3，按任务要求先报告）|

## 三、依赖树核对结论（P23m 保持）

Apple Silicon（`aarch64-apple-darwin`）与 Intel（`x86_64-apple-darwin`）目标树均能由现有 `Cargo.lock` 离线解析，版本结构一致：

- 单套 GPUI Fast 应用类型：`gpui-fast 0.1.22` 只有一个版本；`gpui-fast-apple` / `gpui-fast-macos` / `gpui-fast-platform` / `gpui-fast-macros` / `gpui-fast-scheduler` 均为同一 `0.1.22`，`gpui-kit` 为 `0.13.0`，`nsh-platform-gpui` 为 `0.9.0`。
- 平台专用直接依赖进入目标树：`tray-icon 0.26.1`、`objc2-app-kit 0.3.2`、`objc2-foundation 0.3.2`。
- 桌面实际依赖进入目标树：`mac-notification-sys 0.6.16`（`notify-rust 4.19.0`，`cc` 编译 Objective-C）、`apple-native-keyring-store 1.0.3`、`security-framework 3.7.0`。
- 目标树不含 `x11rb`、`ksni`、`ashpd`；`windows-sys 0.61.2` 仅经 `normpath`/`embed-resource` 等跨目标构建依赖出现。
- 观察项（非阻塞）：`accesskit_macos 0.26.3` 携带 `objc2 0.5.3` / `objc2-app-kit 0.2.2` / `objc2-foundation 0.2.2`，主树使用 `objc2 0.6.5` / `0.3.2` 系列；两套 Objective-C 绑定并存，需实机核对链接和运行期行为。

## 四、P23n/P23o/P23p/P23q 已落地修复与依据

### 1. 已修改源码

| 项目 | 修改文件与说明 |
|---|---|
| 菜单错误导入 M1 | `native_macos.rs` 改为 `use tray_icon::menu::accelerator::Accelerator;`，与 `muda 0.21.2` 实际暴露路径一致；`None::<Accelerator>` 保留 |
| 过时 API M2 | `native_macos.rs`、`desktop.rs` 改为 `use objc2::MainThreadMarker;`；`objc2-foundation` 不再导入被弃用的重导出。`restore_macos_focus` 使用非弃用的 `NSApplicationActivationOptions::ActivateAllWindows`（避免 `IgnoringOtherApps` 在 macOS 14 的弃用告警），并给 FFI `EventTypeSpec` 增加 `#[allow(dead_code)]` 防止只写不读字段触发严格 lint |
| 嵌入 GPUI 二次泵抢键 R1 | `MacNative::poll` 仅在非嵌入独立会话（`pump_appkit == true`）才调用 Carbon/AppKit 泵；`embed_in_gpui=true` 时不再调用 `ReceiveNextEvent` 或 `nextEventMatchingMask`，只读取托盘/菜单 channel 事件，由 GPUI 的 NSApplication 主循环派发 Carbon 热键事件（P23p 进一步改为 `set_event_handler` 全局 sink + `NativeSender` 唤醒，`poll` channel 仅兜底）。`empty()` 也不泵事件。独立会话的 Carbon 泵改为向 `ReceiveNextEvent(1, &event_type, ...)` 只请求 `EVENT_CLASS_KEYBOARD / EVENT_HOTKEY_PRESSED`，避免全量取走鼠标/键盘/IME 事件 |
| 主线程阻塞系统探测 R2 | `desktop.rs` 的 macOS 屏幕/工作区/光标、前台焦点捕获、焦点恢复全部改为进程内 AppKit API：`NSScreen::{screens,frame,visibleFrame,localizedName,backingScaleFactor}`、`NSEvent::mouseLocation`、`NSWorkspace::{sharedWorkspace,frontmostApplication,runningApplications}`、`NSRunningApplication::{bundleIdentifier,localizedName,activateWithOptions}`；移除 `osascript` JXA 脚本及 `open -b/-a` 子进程。坐标继续转换为左上原点并保留多屏/工作区/缩放/降级语义；旧行式解析器仅在 `#[cfg(test)]` 保留回归。`shortcut.rs` 增加 `status_from_spec_inner(..., probe_external)`：会话启动路径 `status_from_spec` 不执行 `defaults`/`gsettings`/`gdbus` 外部探测（真实冲突由 Carbon/X11 原生注册结果与 Wayland Portal 后台线程回写），公开 `shortcut_status` 仍保留显式只读探测，并新增离线状态测试。`paths.rs` 的 `current_uid` 改为 libc `geteuid`，不再在主线程启动 `id -u`；Linux 仍优先读 `/proc/self/status` |
| 主线程阻塞 IPC | `session.rs`/`ipc.rs` 用非阻塞状态机替代主线程阻塞 `read_request`/`write_line`：监听接受后把连接设为 nonblocking，主线程分片读取/解码/写回；最多 32 条待处理连接、单连接 1 秒期限，慢连接只被丢弃不会阻塞会话；quit 响应完全写出后才设置 `quit_requested`，保证客户端先收到 `ok` 再清理套接字。新增 `slow_ipc_clients_do_not_block_poll_or_toggle` 回归（4 个只连接不发送的客户端在场时 poll <500ms 且 toggle 完成） |

### 2. P23o：Linux 共享平台修复与 X11 原生焦点恢复

- **Linux 4 个 cfg 编译错误修复**：`desktop.rs` 将 `probe_macos_layout`、`capture_macos_focus`、`restore_macos_focus` 改为跨平台包装函数：内部 `#[cfg(target_os = "macos")]` 调用改名后的 `*_macos` AppKit 实现，非 macOS 保留明确返回降级错误的分支，使 Linux 也会编译的 `compute_window_placement_for`、`capture_focus_for`、`restore_focus_for` 共享 match 不再引用被 cfg 掉的符号；`parse_macos_displays`/`parse_macos_rect` 仍仅在 `#[cfg(test)]` 保留纯解析回归。
- **X11 原生 `_NET_ACTIVE_WINDOW` 焦点恢复**：已核实锁定的 `x11rb 0.13.2`（Linux 目标既有依赖）提供 `connect`、`intern_atom`、`get_property`、`ClientMessageEvent::new`、`send_event` 与 `EventMask::{SUBSTRUCTURE_REDIRECT,SUBSTRUCTURE_NOTIFY}`，无需新增依赖或系统命令。`desktop.rs` 新增仅在 `#[cfg(target_os = "linux")]` 编译的 `restore_x11_focus_native(window)`：连接 X11 → 查询 `_NET_ACTIVE_WINDOW`/`_NET_SUPPORTED` atom → 读取根窗口 `_NET_SUPPORTED` 确认窗口管理器支持 → 向根窗口发送 32 位 `ClientMessage`（data 为 `[window, 2(pager), CURRENT_TIME, 0, 0]`，event_mask 为 `SUBSTRUCTURE_REDIRECT|SUBSTRUCTURE_NOTIFY`）→ `check` 与 `flush`；失败才回退原 `xdotool`/`wmctrl`。同时新增 `capture_x11_focus_native()` 用 x11rb 读取根窗口 `_NET_ACTIVE_WINDOW` 属性（值为 0 返回 `Ok(None)`，属性缺失/连接失败返回 `Err`），成功时不启动 `xprop`/`xdotool`，使缺少这些工具的 WSL 环境也能完成捕获与恢复的端到端闭环。`valid_x11_window_id` 改为复用 `x11_window_number` 校验 32 位 Window 范围（拒绝 `0x100000000` 等超界值），非 Linux 目标提供可编译占位。
- **验证边界**：上述 Linux 编译与 44 项平台单元测试在 WSL 临时工程通过；未启动真实桌面或 Xvfb/Openbox，不把编译/单测当作 X11 窗口管理器真实激活成功；完整主仓 Linux 构建、`--smoke` 与 P23 Linux 验收脚本需由主控另派重跑，重点验证 Openbox/GNOME/KDE 下 `_NET_SUPPORTED` 声明与焦点恢复效果。

### 3. P23p：Unix 事件唤醒、线程回收与退出后立即重启（只修复 P23r 问题 1/3）

**问题 1（事件依赖约 1 秒兜底轮询）**：

- `wake.rs`：新增 `WakeHandle`（可安装/替换主循环唤醒回调，安装后立即唤醒一次以处理安装前事件；回调在释放锁后调用）与 `FdWatcher`（后台线程用 `poll(2)` 阻塞监视目标 fd 和控制套接字；fd 就绪只回调一次并等待主线程 `rearm()`，避免 fd 持续可读时忙等；`stop()`/`Drop` 写停止字节并 `join` 回收线程）。控制通道使用非阻塞 UnixStream 对（P23p 为 `a`/`q`；P23q 扩展为动态目标更新行 `u ...`，`q`/EOF 仍为停止）。
- `native.rs`：新增 `NativeSender`（持有 `Sender<NativeEvent>` 与 `WakeHandle`，`send` 先投递事件再唤醒，接收端关闭时无 panic）；`NativeRuntime::start` 接收会话 `WakeHandle` 并传给 Linux/macOS 实现；新增 `rearm_wake_watchers()` 供主线程排空事件后重布防。未知/不支持平台补空实现保持可编译。
- `native_linux.rs`：X11 热键注册成功后用 `connection.stream().as_raw_fd()` 启动 `FdWatcher("runba-x11-wake")`，失败时释放已抓组合；`X11Hotkey::release` 先 `watcher.stop()` 再 ungrab/flush，避免关闭 fd 时线程仍在 `poll`；`LinuxNative::rearm_wake_watchers` 转发到 X11 watcher。StatusNotifierItem 托盘和 Wayland Portal 全部改用 `NativeSender`，托盘点击/菜单激活与 Portal 注册/失败/Toggle 都会入队并唤醒主循环。Portal 线程的所有长等待（`GlobalShortcuts::new`、`create_session`、`bind_shortcuts`、`receive_activated`、`activated.next()`）都用 `shutdown` future `select`；取消分支退出，`PortalThread::shutdown` 发送取消后 `join` 回收线程，不再 800ms 超时后分离。
- `native_macos.rs`：新增全局 `MAC_EVENT_SINK: Mutex<Option<NativeSender>>` 与 `install_mac_event_handlers()`；`MacNative::start` 登记当前会话 sink 并安装一次 `MenuEvent::set_event_handler` / `TrayIconEvent::set_event_handler`，把 `toggle`/`quit` 菜单、左键状态项点击和 Carbon 热键回调统一经 `forward_mac_event` 调用 `NativeSender::send`（先复制 sender 再释放锁，避免回调重入死锁）；`shutdown` 释放热键/状态项后清空属于本会话的 sink，重复调用安全；`rearm_wake_watchers` 在 macOS 无 fd 监视线程为空操作。
- `session.rs` / `unix_platform.rs`：`UnixSession` 在 `NativeRuntime::start` 前创建 `WakeHandle`，启动后对监听套接字 fd 启动 `FdWatcher("runba-ipc-wake")`（线程创建失败只打印降级提示，保留 1 秒兜底）；每次非退出 `poll` 派发后同步 IPC 监视集合（P23p 为 `rearm()`，P23q 扩展为 `update`）和 `NativeRuntime::rearm_wake_watchers()`。新增公开 `UnixSession::set_wake_notifier`，`UnixHostShell` 实现既有 `RuntimeHost::set_wake_notifier` 并转发。`runtime.rs` 已在启动时调用 `platform.set_wake_notifier(wake_hook)` 且 `wait_for_activity` 同时等待 `wake.notified()` 与 1000ms 定时器，因此 IPC/原生事件可以立即结束等待，不再每次固定等 1 秒；定时器仍作兜底，事件循环无忙等。无窗口阻塞路径 `run_blocking` 也从 10ms 固定轮询改为 `Condvar::wait_timeout(1s)`，由同一 `WakeHandle` 唤醒。`shutdown`/`Drop` 先停止并 join IPC watcher，再关闭 UI/原生资源并删除套接字/释放锁。

**问题 3（quit 不等待清理、立即重启锁竞争）**：

- `session.rs`：`execute("quit")` 改为 `quit_session` → `quit_with_paths`：发送 quit 前记录套接字 `(dev, inode)`，收到回执后有界等待（10s、10ms 间隔）直到旧套接字被删除或 inode 变化（说明新实例已接管），且旧套接字不存在时用 `paths::session_lock_released` 非侵入式 `try_lock` 确认旧锁已释放；不创建/删除锁文件，也不误等新实例的锁。旧会话清理顺序为：停止 IPC watcher → `shutdown_ui()`（隐藏/恢复焦点并通知 UI）→ `native.shutdown()`（释放热键/托盘/Portal）→ 丢弃 listener → 删除套接字 → 释放单实例锁。GPUI 桌面路径中 `UnixHostShell::shutdown_platform` 位于插件/持久化清理之后，因此 quit 会等到平台清理完成，超时后返回明确错误而不把未清理当成功。
- `paths.rs`：新增 `session_lock_released`，只打开已有 `session.lock` 校验所有者/常规文件并 `try_lock`，NotFound 视为已释放；避免客户端检查锁时创建新锁或与重启实例竞争。
- `session.rs`：`start_with_paths` 遇到 `AlreadyRunning` 时先转发 `show`，失败则在 2s 窗口内每 20ms 重试获取锁（兼容旧实例正在关闭但锁尚未释放的瞬间），成功获取后继续绑定套接字；配合 `quit` 等待，退出后立即 `start` 可平稳接管。
- 保持 P03 v1 请求/响应文案、`SessionUi` 与 `RuntimeHost::set_wake_notifier` 接口不变；未改其他 crate 或清单/锁（`crates/desktop/src/launcher/runtime.rs` 未在允许写入范围内，其旧注释“Unix 当前仍由主循环兜底定时轮询”未改，行为已通过 `set_wake_notifier` 接入）。

**回归测试证据**：WSL 临时工程 `cargo check` 退出 0（无警告），`cargo test` **50/50 通过**，其中新增测试覆盖：`WakeHandle`+`FdWatcher` 仅唤醒一次并等待 rearm、空闲阻塞 `poll` 可被 `stop` 立即回收；`NativeSender` 入队且唤醒一次；真实 Unix 套接字客户端连接在不调用 `poll` 时唤醒已安装 notifier，关闭后同路径立即重启成功；`quit` 在会话未清理时持续阻塞且锁仍被持有，释放清理后返回并立即重启成功；旧锁持有者 120ms 后释放时 `start` 有界重试成功。

### 4. P23q：已连接 IPC 唤醒修复与 Portal ashpd 行为核验（P23r2 第 1/2 项）

**第 1 项（已连接但延迟写入的 IPC 无唤醒、deadline 先于读取丢弃）**：

- **根因**：P23p 的 `FdWatcher` 只监视监听套接字 fd；主线程接受连接后若请求尚未到达，连接进入 `pending_clients` 后不再被任何唤醒源监视，下一次主循环由 1 秒兜底定时器唤醒时 `poll_once` 先检查 deadline 并丢弃连接，导致延迟写入/分片客户端收到 EOF 或约 1 秒延迟。
- **`wake.rs`**：`FdWatcher` 扩展为动态监视集合：新增 `WatchTarget::readable/writable`、控制命令 `u <count> <fd>:<mask>...`（换行分隔）与 `q` 停止；监视线程同时 `poll(2)` 控制通道和所有目标 fd，任一目标就绪只回调 `WakeHandle` 一次并阻塞等待主线程排空后 `update`/`rearm`，保持不忙等、`stop` 写 `q` 后 `join` 回收。主线程 `update` 仅在监视集合变化或线程等待 rearm 时发送命令；`rearm` 保留给仅 Linux X11 使用的固定 fd 兼容入口。
- **`session.rs`**：`UnixSession::refresh_ipc_watcher` 在每次非退出 `poll` 后构建监视集合：监听套接字 + 所有 `pending_clients`（等待请求阶段监视可读，回执写入遇到 `WouldBlock` 时监视可写），调用 `watcher.update`；`shutdown`/`Drop` 先停并 join IPC 监视线程，再清空 `pending_clients` 关闭遗留连接，然后才清理 UI/原生资源/套接字/锁。`Session::poll_once` 去掉循环开头“先判 deadline 丢弃”的逻辑：先对所有待处理连接执行一次非阻塞读写，读到分片继续保留连接并刷新监视，完整请求后重置写回执 deadline，只有读写后仍未完成且 `Instant::now() >= deadline` 才丢弃；读到任意字节也标记 processed，避免静默推进。`ipc.rs` 客户端协议与 P03 v1 不变，本轮未改。
- **真实生产等待回归（不手动 poll）**：`production_wait_handles_delayed_fragmented_ipc_and_quit` 启动 `primary_with_paths_options`（内部走真实 `run_blocking` Condvar + `WakeHandle` 等待），客户端连接后延迟 120ms 写 `to`、再延迟 60ms 写 `ggle\n`，断言回执 `ok visible=1` 且末片到响应 <500ms，最后 `quit_with_paths` 等待清理并 join 服务端线程；`production_wait_times_out_idle_fragmented_client_without_blocking_session` 在半包 `pi` 后等待服务端超时 EOF（约 1 秒 deadline），随后 toggle 与 `quit_with_paths` 仍成功。另有 `fd_watcher_tracks_updated_targets` 验证动态新增/移除 fd。旧的 `slow_ipc_clients_do_not_block_poll_or_toggle` 保留，但新回归不依赖测试外部轮询循环。

**第 2 项（Wayland Portal `request.response()` 是否等待确认阻塞 shutdown）**：

- 核对锁定依赖 `ashpd 0.13.13` 本地源码（未联网）：
  - `src/proxy.rs:206-224`：`Proxy::request` 先 `Request::from_unique_name`，再执行 `futures_util::try_join!(request.prepare_response(), async { self.call_method(...).await })`，两者完成后才 `Ok(request)` 返回；
  - `src/desktop/request.rs:245-264`：`prepare_response` 异步等待 Request 的 `Response` 信号，把 `Result<T, Error>` 写入内部 `Mutex<Option<...>>`；
  - `src/desktop/request.rs:266-270`：`pub fn response(&self) -> Result<T, Error>` 同步执行 `self.2.lock().unwrap().take().unwrap()`，只取出已经完成的结果，不等待 D-Bus 信号；`unwrap` 由 `Proxy::request` 成功路径的前置保证；
  - `src/desktop/global_shortcuts.rs:287-301`：`bind_shortcuts` 直接 `.await` 上述 `Proxy::request`，因此用户确认期间阻塞的是 `bind_shortcuts` future 本身，而 P23p 的 `select(Box::pin(bind), shutdown.clone())` 已能取消该等待。
- **结论**：P23r2 第 2 项“`request.response()` 等待用户确认阻塞 Portal 线程、使 `PortalThread::shutdown()->join()` 永不返回”的因果链在锁定 ashpd 版本下不成立；`request.response()` 返回 `Err` 只表示已收到 Cancelled/Other 响应。本轮不修改 `native_linux.rs`（按派工属于 P23l3，若需修改须先报告主控），仅将结论与残余风险交主控。
- **实际残余风险（供主控/P23l3 判断）**：`PortalThread::shutdown` 当前发取消后无超时 `join()`；`portal_loop` 在错误/取消分支（`bind_shortcuts` Err、`request.response()` Err、`receive_activated` Err、`activated.next()` None）仍执行未与 shutdown `select` 的 `session.close().await`。若 portal 对这些 Close 调用无响应，线程仍可能卡在 D-Bus 调用，从而阻塞 `native.shutdown()` 及后续套接字/单实例锁释放；这与 P23r2 描述的“确认对话框期间 `request.response()` 阻塞”不同但属于真实边界，建议 P23l3 评估将 `session.close()` 纳入可取消/有界等待或为 Portal 清理设置超时。本轮未改 `native_linux.rs`，也未在真实 Wayland/Portal 环境实测该分支。

**验证边界**：新增回归仅在 WSL 临时平台工程运行，无真实桌面/Portal/GPUI；`production_wait_*` 用真实 `run_blocking` 生产等待路径而非手动 `poll`。本轮修改范围仅 `crates/platform/src/unix/{wake,session}.rs` 与本文；`ipc.rs` 未改；未触碰 `/var/tmp/runba-p23l2`、`target/soak`、系统配置、桌面用户数据或其他项目。

### 5. 必要依赖整合状态（Pi A 已整合，本轮未触碰清单/锁）

`crates/platform/src/unix/desktop.rs` 与 `native_macos.rs` 现在直接使用 `objc2::MainThreadMarker`，并调用 `NSScreen`、`NSWorkspace` 与 `backingScaleFactor`；当前工作树中 `crates/platform/Cargo.toml` 已由并行整合任务加入 `objc2 = "=0.6.5"` 直接依赖及 `objc2-app-kit` 的 `NSScreen`、`NSWorkspace`、`objc2-core-foundation` 特性（P23p 核对当前文件确认，未由本轮修改）。以下为已落地的目标形式，仍须真实 macOS 构建验证：

```toml
[target.'cfg(target_os = "macos")'.dependencies]
# 新增直接依赖（或由根 [workspace.dependencies] 提供等价条目）
objc2 = "=0.6.5"

objc2-app-kit = { version = "=0.3.2", default-features = false, features = [
    "std",
    "NSApplication",
    "NSResponder",
    "NSEvent",
    "NSRunningApplication",
    # 以下为本轮新增所需特性：
    "NSScreen",
    "NSWorkspace",
    "objc2-core-foundation",
] }
```

说明：`objc2-app-kit` 的 `NSScreen` 特性会传递启用 `objc2-foundation/{NSArray,NSGeometry,objc2-core-foundation}` 等；为避免特性合并细节漂移，也可在 `objc2-foundation` 直接列出 `"NSArray"`、`"NSGeometry"`、`"objc2-core-foundation"`。`NSApplicationActivationOptions`/`NSRunningApplication` 已由现有 `NSRunningApplication` 特性提供。`objc2-app-kit` 的 `backingScaleFactor` 方法本身受 `#[cfg(feature = "objc2-core-foundation")]` 控制，不能省略该特性。根清单与平台清单由 Pi A 修改，本任务未触碰。

### 6. 不属本轮修复或仍需主控安排的事项

- **M3/M4（其他 Pi 负责）**：`desktop/src/launcher/backend.rs` 非 Windows `write_lnk` panic 的 3 项测试、`desktop/tests/cli.rs` 的 Windows 文案断言；本轮未改这两个文件。
- **R3（已由 P23p 接入，剩余为实机测量与注释同步）**：Unix `RuntimeHost::set_wake_notifier` 已转发到 `UnixSession`，IPC/X11/托盘/Carbon/Portal 事件会立即唤醒 GPUI 主循环；`runtime.rs` 的 1000ms 定时器保留为兜底。`runtime.rs` 中 `RuntimeHost::set_wake_notifier` 的旧注释仍写“Unix 当前仍由主循环兜底定时轮询”，因不在本轮可写范围未改，建议主控后续同步；真实首帧延迟、热键/托盘在 macOS NSApplication 下的派发与 Linux 桌面实测仍待完成。
- **R4/P21 快捷键与设置**：`UnixHostShell::rebind` 仍返回不支持、`set_item_shortcuts` 未实现、Unix CLI `status/rebind` 仍退出 2；macOS `Option+Space` 与设置模型 `Alt+Space` 规范化差异、`Command/Option` 别名录入限制仍在桌面/设置侧，需主控协调。
- **R5 系统能力缺口**：P20 剪贴板历史事件源/自动粘贴/文件写回在非 Windows 仍为 `unsupported`；`platform/src/system.rs` 的 macOS 开机启动、系统亮暗/减弱动效/locale 仍为桩/环境变量回退；`plugin-center`/`settings-view` 全选仍判断 `modifiers.control`；应用 `.icns` 图标仍被桌面后端过滤为占位。均需后续任务补齐，不可记为 macOS 实机通过。
- **真实 macOS 验证缺口**：本轮未编译、未链接、未运行；GPUI 嵌入时 Carbon 热键能否由 NSApplication 循环实际派发、原生 `NSScreen`/`NSWorkspace` 坐标与焦点激活行为、retina/多屏、系统拼音 IME、Dock 工作区、权限提示、`.app`/签名/公证等仍全部待实机验证。
- **应用发现/启动缺口（P07）**：二进制 plist 不解析、`mdfind` 无超时、`open -na` 强制新实例；以及 P24 打包缺失，均未在本轮改变。

## 五、真实 macOS 重跑门禁脚本

脚本位于 `tests/platform/macos/run_gate.sh`，bash 3.2 兼容，所有函数带中文注释与 `@author kongweiguang`。本轮脚本未改，仍按以下边界工作：

- **隔离边界**：每次运行使用 `mktemp -d` 临时根；`static` 默认 `CARGO_TARGET_DIR=$WORK/cargo-target`（若调用方显式设置则沿用），不写仓库 `target/`；`host`/`interactive` 只从已有 Release/指定二进制复制副本，使用唯一 `--profile p23m-...`、测试快捷键 `Ctrl+Alt+Shift+F12` 与 `--isolated-root "$WORK/isolated-root"`（`StorageEnvironment::Test`）；退出时只结束自己启动的 PID 并删除临时目录（`--keep` 可保留证据）。不读写真实 Runba 配置，不操作真实剪贴板，不触碰其他 Runba 进程，不安装 SDK、不提权、不做系统跟踪。
- **`static`（静态/编译测试层）**：检查 Darwin、Rust 1.100.0、Xcode CLT；`cargo metadata --locked`；分别解析 `aarch64-apple-darwin` / `x86_64-apple-darwin` 依赖树并断言单套 `gpui-kit 0.13.0`、`gpui-fast 0.1.22`、`nsh-platform-gpui 0.9.0`、`tray-icon 0.26.1`、`objc2-app-kit/foundation 0.3.2`、`apple-native-keyring-store 1.0.3`，无 `x11rb`/`ksni`/`ashpd`；执行 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、`cargo build -p runba-desktop --bin runba`、`runba --version` 与隔离 `--smoke`。**注意**：Pi A 完成第五节依赖整合前，static 的编译步骤预期因缺少 `objc2` 直接边/app-kit 特性失败；M3/M4 修复后测试步骤才可能全绿。P23o 已修复 `desktop.rs` 导致的 Linux 共享编译错误，但完整主仓 Linux 重建/验收需另派。
- **`host`（实机隔离生命周期层）**：要求 Aqua 图形会话；校验待测二进制 Mach-O 与当前架构并打印 SHA-256；后台启动 `--hidden` 隔离实例，轮询 IPC `toggle` 确认就绪（首次显示），再隐藏/显示，`quit` 后等待宿主退出码 0；断言 stdout 含“有序退出”“清理=true”，stderr 含“原生全局快捷键已注册”与“macOS 菜单栏状态项已创建”；断言隔离根位于临时目录且产生 `runba-test`；退出后 `toggle` 报“没有运行中的 Runba 会话”且 `quit` 幂等成功。会在真实菜单栏创建状态项并注册/释放测试热键；`tray-icon` 的 `with_autosave_name("dev.runba.tray")` 可能让 AppKit 记录状态项位置到应用偏好。
- **`interactive`（人工交互层，需 `--allow-real-ui`）**：要求交互 TTY；创建临时 `P23 Probe.app` 夹具（clang 编译隔离可执行文件，使用仓库已有 PNG 图标），启动可见隔离实例并打印人工检查清单：菜单栏图标与左右键菜单、Carbon 热键唤起/隐藏、搜索 P23 Probe 与图标、启动写 marker 与焦点恢复、系统拼音输入法、多显示器/缩放，以及记录已知缺口。确认后 IPC `quit` 清理并核对退出日志；未确认视为未通过。
- **`all`**：依次执行 `static` 与 `host`，不包含 `interactive`。

真实 macOS 上运行方法（由主控或实机执行者执行；本机未执行）：

```bash
cd /path/to/runba/code/runba
chmod +x tests/platform/macos/run_gate.sh

# 1) 静态与编译测试层（可先加 --offline；需先完成 Cargo.toml 依赖整合）
./tests/platform/macos/run_gate.sh static
./tests/platform/macos/run_gate.sh --offline static

# 2) 准备 Release 候选后运行实机隐藏生命周期（需已登录 Aqua 桌面）
cargo build --release --locked -p runba-desktop --bin runba
./tests/platform/macos/run_gate.sh host --bin target/release/runba --keep

# 3) 人工交互验收（显式允许真实可见窗口；需人工在桌面确认）
./tests/platform/macos/run_gate.sh --allow-real-ui interactive \
  --bin target/release/runba --shortcut 'Ctrl+Alt+Shift+F12' --keep

# 4) 或依次执行静态与实机隐藏生命周期
./tests/platform/macos/run_gate.sh all --bin target/release/runba
```

## 六、真实 macOS 尚待验证/缺口清单（不得在 Windows 上代签）

1. **编译与链接**：当前工作树已由 Pi A 加入 `objc2` 直接依赖与 `NSScreen`/`NSWorkspace`/`objc2-core-foundation` 特性（本轮未触碰清单/锁），仍需在 Apple Silicon 与 Intel 真机执行 `static`；确认严格 clippy 无告警、全部 workspace 测试（含 M3/M4 修复）通过、`--smoke` 全绿；核对两套 `objc2` 版本链接与运行无冲突。Linux 平台 crate 已在 WSL 临时工程用 1.100.0 `cargo check` 通过并跑通 **50 项单测**（含 P23p 新增唤醒/退出重启回归），但未编译桌面/GPUI，完整主仓 Linux 重建与 `docs/P23-linux.md` 脚本重跑仍需主控另派（含 Openbox/GNOME/KDE 下 X11 原生焦点路径及热键 fd 唤醒实测）。
2. **菜单栏/托盘与主循环**：`host` 模式验证 `NSStatusBar` 状态项创建、左键切换、右键菜单各项、退出释放；人工确认菜单动作在主线程分发。重点验证本轮 R1 修复：GPUI 嵌入模式下不再手动泵事件后，Carbon 热键是否由 NSApplication 主循环正常派发，以及键入/鼠标/中文输入法候选窗不再被抢事件。
3. **Carbon 热键与默认组合**：默认 `Option+Space` 在真实系统符号热键与其他启动器占用下的冲突提示、候选、退出释放；验证 `run_gate.sh host` 的 `Ctrl+Alt+Shift+F12` 不冲突。
4. **窗口与定位/焦点/事件延迟**：实机验证本轮新 AppKit 原生探测的左上/左下坐标换算、多显示器/Retina/负坐标/工作区与 Dock 变化、焦点捕获与 `NSRunningApplication` 激活恢复；验证 P23p 的 IPC `toggle`/quit、托盘点击与 Carbon 热键不再等待 1 秒兜底，检查主循环无忙等、空闲 CPU 正常并测量首帧延迟；Linux X11 侧需在隔离 Xvfb/Openbox 或真实 X11 桌面验证 `x11rb` 读取/发送 `_NET_ACTIVE_WINDOW` 的焦点捕获与恢复，确认无 `xdotool`/`wmctrl` 环境也能工作、非 EWMH 窗口管理器回退路径可用；Wayland 需实测 Portal 取消能及时回收线程。
5. **输入法与键盘**：macOS 系统拼音、Command/Ctrl 快捷键（全选、粘贴上下文、隐藏/设置入口）、候选窗锚点与中文查询搜索；核对设置/插件中心 `modifiers.control` 在 macOS 的替换或明确降级。
6. **应用发现/启动/图标**：真实 `/Applications`、`/System/Applications`、`~/Applications` 与 Launch Services/`mdfind` 的条目数量、二进制 plist 应用标题、`.icns` 图标显示、重复启动行为、`open -na` 与 `open -R`；P23 Probe.app 仅覆盖隔离 XML plist + PNG 夹具。
7. **系统能力与权限**：P20 剪贴板历史在 macOS 的明确 `unsupported` 回退与 UI 提示；单次文本/图片复制及敏感 `org.nspasteboard.ConcealedType` 标记；Keychain 密钥服务在未签名/签名包下的行为；通知与确认对话框（`rfd` 主线程调度、`notify-rust` 权限）；P21 开机启动应显示明确未接入错误；系统主题/减弱动效/locale 读取缺失。
8. **P24 打包前置**：`.app`/`Info.plist`（`LSUIElement`、`NSHighResolutionCapable`、用途声明）、签名、公证与 DMG 尚未产出；当前门禁只验证从终端运行的二进制，不代替正式 macOS 安装包验收。

## 七、主控反馈摘要

- **本轮已写源码修复**：P23n 的 M1 `Accelerator` 路径、M2 `objc2::MainThreadMarker` 与弃用激活选项/FFI lint、R1 嵌入 GPUI 不再泵事件且独立泵限定事件类型、R2 macOS 原生 AppKit 探测/焦点恢复与启动状态不启外部探测、IPC 非阻塞状态机与回归测试；P23o 修复 `desktop.rs` macOS 专用函数 cfg 后 Linux 共享 match 的 4 个编译错误，并用 Linux 既有 `x11rb` 增加 `_NET_ACTIVE_WINDOW` 原生焦点捕获/恢复（外部工具仅回退）。P23p 只修复 P23r 问题 1/3：新增 `wake.rs`、`NativeSender`/`WakeHandle` 唤醒接线、Linux X11/IPC fd 监视与 Portal 可取消回收、macOS 菜单/托盘/Carbon 统一 sink 唤醒、`quit` 等待套接字与锁释放及立即重启重试，并补 6 项回归测试。**P23q 仅修复 P23r2 第 1 项并核验第 2 项**：`FdWatcher` 支持动态监视集合，`UnixSession` 在每轮 poll 后把监听套接字、待读请求连接（可读）与待写回执连接（可写）同步给后台 `poll(2)` 线程；deadline 检查后移到先执行一次非阻塞读写之后；shutdown/Drop 停线程后清空待处理连接；新增真实 `run_blocking` 等待模式的分片/超时/quit 回归（生产路径，无手动 poll）。第 2 项确认 ashpd `request.response()` 为同步取已完成结果、不等待确认，不修改 `native_linux.rs`，仅记录错误/取消分支未包裹 `session.close().await` 的残余 shutdown 卡顿风险交主控/P23l3。本轮修改仅 `crates/platform/src/unix/{wake,session}.rs` 与本文，未改 `ipc.rs`、`native_linux.rs`、清单或锁。
- **Linux 验证证据**：WSL Ubuntu-22.04 独立临时工程（`/tmp/runba-p23q-work`，复制 `platform/application/domain`，`CARGO_HOME=/mnt/c/Users/24052/.cargo`，临时 target；`RUSTUP_AUTO_INSTALL=0 RUSTUP_TOOLCHAIN=1.100.0`）离线 `cargo check --offline -p runba-platform --lib --tests` 通过且无警告，`cargo test --offline -p runba-platform --lib -- --test-threads=1` **53/53 通过**（1.82s；`production_wait` 连续 3 次 2/2 通过，各 1.11s）；临时目录/脚本已清理，未跑完整主仓 Linux 重跑、未编译桌面/GPUI、未启动 Xvfb/真实桌面或真实 Wayland Portal。
- **需主控同步/确认**：当前 `crates/platform/Cargo.toml` 已由 Pi A 整合 `objc2 = "=0.6.5"` 与 `NSScreen`/`NSWorkspace`/`objc2-core-foundation` 特性，本轮未触碰；`crates/desktop/src/launcher/runtime.rs` 中 `RuntimeHost::set_wake_notifier` 旧注释仍称 Unix 靠兜底定时轮询，行为已接入但注释未改（不在允许写入范围）；P23q 的 `native_linux.rs` 未改（P23l3 归属，残余 `session.close().await` 风险见第四节）；P23p/P23q 的 macOS 分支未在本机编译，需真实 macOS 构建及实机验证；`quit` 等待上限 10s，若插件关闭超过上限会返回超时错误（不冒充清理完成）。
- **仍待安排/实机**：M3/M4 由另一 Pi 修复；R4/P21 快捷键与设置接线、R5 剪贴板历史/系统主题/开机启动、`.icns` 图标、二进制 plist/`mdfind` 超时/`open -na`/P24 打包与全部 macOS 实机交互未验证；Linux 完整主仓重建、X11 真实焦点恢复与 Xvfb/Openbox 下热键 fd 唤醒待主控另派重跑。Windows 上仅完成局部 rustfmt 检查、`git diff --check`、源码/registry API 对照；Linux 仅完成上述 WSL 临时工程检查；`tests/platform/macos/run_gate.sh` 留待真实 macOS 执行后补报告。
