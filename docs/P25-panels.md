<!-- @author kongweiguang -->

# P25p 主窗口体验与面板接线

日期：2026-12-15 · 执行者：Pi D / P25p、P25p2 · 范围：主仓 `code/runba`

关联文档：[实施计划](../../../docs/实施计划.md)、[实施进度](../../../docs/实施进度.md)、[界面设计](../../../docs/界面设计.md)、[P25 打开队列](P25-open.md)、[P25 主界面动作](P25-actions.md)。

## 一、目标与结果

在 d339787 / P03 v1 基线上实现 P25rx 第 4、5A、12 项，只改宿主窗口、面板与 NSH `PanelAction` 消费；脚本 `command.invoke` 与 `NativeInteraction` 仍归其他任务。

| 目标 | 结果 |
|---|---|
| 主窗口失焦自动隐藏与可持久固定 | 视图只在 active→inactive 真实转折发 `WindowFocusLost`；未固定且无抑制时隐藏，可用 `runba toggle` 重开并保留查询/选中/焦点。固定态写入 `launcher.state.v1` 的 `windowPinned`，兼容旧状态默认不固定，重启后由视图与菜单回读 |
| 菜单/对话框/子窗口抑制误隐藏 | 菜单、内联别名编辑器、分离确认弹层、固定主窗口、固定面板由视图抑制；独立面板/插件中心/设置窗口、待打开子窗口、恢复事务与固定态由 runtime 二次抑制 |
| 顶栏简洁双语图标 | 嵌入面板顶栏保留返回按钮原坐标，新增独立打开/固定/关闭线性图标与悬停双语提示；独立窗口顶栏保留固定/关闭图标；错误页按钮同样双语 |
| 分离可缩放且不丢已输入数据 | 安全条件下把同一 `PanelHost`/AppView 实体移到独立 `WindowKind::Normal` 可缩放窗口，实测同一实例、同一 AppView 与输入内容保留；真实调整窗口尺寸成功 |
| 不能安全转移要有提示和选择 | IME 组合中、错误/停止态或无法原位转移时先显示确认弹层，取消保留原面板，确认才按当前描述符在新窗口重建；弹层期间失焦不隐藏父窗口，Esc 优先取消弹层 |
| 独立窗口回收 | 关闭按钮、系统关闭、禁用插件、设置服务撤权、退出应用都会停止 AppView/NSH 实例并移除 HostChannel；旧令牌回调只得到拒绝并计入 stale rejection |
| 面板失败恢复 | `PanelHost` 保存阶段化错误、连续失败计数与安全模式阈值；错误页提供重试、重新加载、诊断和禁用，禁用走共享阻塞池，不阻塞 GPUI 主线程 |
| 接通现有 NSH hide/detach | 每 tick 消费 `NshRuntime::take_panel_actions`：嵌入 `Hide` 隐藏启动器并保留面板实例，`Detach` 进入同一分离流程；独立窗口 `Hide` 最小化窗口；`Stop`/`Reclaim` 同步错误页并丢弃 AppView |
| 网格布局与权限边界 | 顶栏高度仍 48，分组/列数/首页与搜索网格未改；所有入口仍经现有 P03/P11/P13 服务栈与窗口权限，不新增协议或放宽授权 |

## 二、实现要点

### 1. `crates/launcher-view`

- `model.rs`：`LauncherEvent` 增加 `WindowFocusLost`、`WindowPinChanged { pinned }`、`PanelDetachRequested`、`PanelPinChanged { pinned }`、`PanelDetachChoice { proceed }`；`BrandMenuAction` 增加 `ToggleWindowPin`；`PanelState` 增加 `pinned` 与 `detach_prompt`。
- `controller.rs`：控制器保存主窗口固定态、提供 `window_pinned()/set_window_pinned()/overlay_open()`；品牌菜单在检查更新与隐藏窗口之间加入“固定窗口/取消固定窗口”（英文 `Pin window/Unpin window`），点击即时更新并发出 `WindowPinChanged`；`overlay_open` 覆盖品牌菜单、条目菜单与内联别名编辑。
- `view.rs`：
  - `attach_window` 记录初始激活态，在激活回调中只对 active→inactive 发一次失焦事件；固定主窗口/面板、菜单/别名编辑或分离弹层打开时抑制。
  - 顶栏新增 `runba-panel-detach`、`runba-panel-pin`、`runba-panel-close`，返回按钮仍在 `(24,24)`；固定态使用强调底色，悬停显示“返回 / Back、独立打开 / Open in window、固定 / Pin（取消固定 / Unpin）、关闭 / Close”。
  - 分离确认弹层固定卡片与按钮几何，`panel_detach_prompt_button_center` 与绘制共用同一几何；根捕获阶段 Esc 先取消弹层，不误关面板。
  - 主窗口/面板固定态由 `ViewUpdate::WindowPinned` 与 `set_panel_pinned` 同步权威状态，不触碰查询、选中、展开或滚动状态。
- `icons.rs` 复用既有 `external`/`pin`/`close`/`back` 图标，不增加依赖或资产。

### 2. `desktop/src/launcher/{state,backend,panel,runtime}.rs`

- `state.rs`：`LauncherPersistedState` 增加 `window_pinned`（serde `windowPinned`，缺失默认 `false`），`sanitized` 保留固定值；新增旧状态兼容与往返单测。
- `backend.rs`：`ViewUpdate::WindowPinned(bool)` 在首页数据刷新与菜单切换时回推；`WindowPinChanged` 更新权威状态并持久化；失焦与面板事件由 runtime 消费，后端不重复处理。
- `panel.rs`：
  - `PanelHost` 保留真实 `NshRuntime`、描述符、请求与 AppView；记录 `PanelFailureStage`、失败次数、停止原因、诊断展开与待处理动作。`open_instance`/AppView 错误进入错误页而非丢空面板；连续致命失败达到 `NshRuntimeConfig::safe_mode_threshold` 进入安全模式。
  - 错误页按钮真实可点击：诊断展开显示插件/版本/命令/实例代次/实例状态与停止原因/失败次数/最近错误，不包含剪贴板或输入正文；重试/重新加载重新解析描述符或读盘；禁用投递 `PanelHostAction::Disable` 由 runtime 异步调用插件中心后端。
  - `stop()` 停止 AppView、`stop_instance` 并 `release_instance`，`Drop` 幂等清除处理器；`tick()` 消费 NSH `PanelAction::Hide/Detach/Stop/Reclaim`。
  - 新增 `DetachedPanelView` 与 `detached_panel_window_options`/`open_detached_panel_window`：原生 `WindowKind::Normal`、可移动/缩放/最小化、最小尺寸 520×360、不透明底；复用同一 `PanelHost` 实体，提供固定/关闭图标与 Esc（IME 组合时放行）。
- `runtime.rs`：
  - 新增 `detached_panel`/`pending_panel_detach`/`panel_disable_in_flight` 状态与 `HostEvent::PanelDisableFinished`，保留 P25o2 对插件中心初始化期间打开请求的排队修复及 P25v5 的退出/副作用顺序。
  - `handle_window_focus_lost`：若窗口存在且 `focus_hide_suppressed()` 为假则调用平台隐藏；抑制条件包含持久固定、面板固定、独立面板/中心/设置窗口、待处理中心/设置/分离、恢复事务与待还原备份。
  - 分离：正常状态且无 IME 组合时隐藏嵌入外壳但保留实体，打开独立窗口后清空 `active_panel`（实体由独立窗口持有）；打开失败把同一实体与原固定态挂回嵌入视图并上报错误。错误/IME 组合态先调用 `view.show_panel_detach_prompt`；确认后重新解析描述符、在独立窗口内新建 `PanelHost` 重新打开，成功后才停止旧嵌入实例；失败保留原面板和错误卡。
  - 嵌入面板：`open_panel_now` 在描述符解析失败或实例打开失败时仍展示可操作错误页；`try_open_pending_panel` 替换旧活动面板前停止旧实例；打开失败按 `Failed` 回执，不记成功历史。
  - 面板生命周期：`process_panel_actions` 处理嵌入/独立面板的重试、重新加载（存活实例读盘重载，停止/安全模式走重新解析+新实例）、禁用（共享阻塞池 `center_backend.disable_plugin`，去重并发）、隐藏与分离；`handle_detached_panel_events` 处理关闭/固定；`prune_closed_windows` 识别系统关闭独立窗口并回收；外观设置同步独立面板视图与宿主主题。
  - 插件生命周期：插件中心 `PluginsChanged/Uninstalled` 后关闭已非 Active 插件的面板；设置服务 `PluginPermissionsChanged` 副作用调用 `close_panels_for_plugin` 覆盖嵌入与独立面板；`shutdown`、备份恢复与恢复事件都先关闭独立面板，确保 NSH 实例、HostChannel 与脚本工作进程收尾。
  - 暴露 `detached_panel_entity()` 与 `with_detached_panel_window()` 供验收在真实独立窗口内读取视口/输入并派发点击，同时不把私有视图类型泄露到公共 API。

### 3. `p17_acceptance.rs`

在不降低既有 P17 断言的前提下，把原 NSH 夹具同时增加 `window` 权限与受控 `window.hide/window.detach` 事件处理器，新增私有桌面真实窗口验收（37 项）：

- 失焦未固定隐藏与 `runba toggle` 恢复，保留查询与焦点；
- 品牌菜单打开、主窗口固定、分离确认弹层抑制失焦隐藏；固定经真实菜单切换并跨重启恢复；
- 独立打开原地转移：同一实例/AppView、输入 `P25保留输入` 保留、真实窗口从 920×620 缩到 860×560、启动器保留可见（子窗口抑制）且关闭按钮回归后旧实例移除；
- IME 组合态分离提示：取消保留嵌入，确认后新实例重开、旧实例移除；
- `window.hide` 隐藏启动器但保留嵌入实例，`window.detach` 走分离且保持实例；
- 撤权通过共享设置服务撤销 `window` 权限，独立窗口停止并回收，随后恢复授权；
- 内存剪贴板模拟显式粘贴出现上下文，阻塞读取后隐藏窗口再释放，验证迟到回调与待粘贴状态销毁；
- 错误页真实点击诊断、重新加载、重试、禁用：验证诊断文本、实例代次变化、插件 Disabled、命令消失、旧实例释放与旧令牌 stale rejection；
- 退出前重新启用插件并保留独立面板，验证 shutdown 关闭回收；重启验证主题/宽度/快捷键与固定态恢复。

原有面板焦点/IME/隐藏重显检查保留；探针失焦前通过真实面板顶栏点击固定按钮，并等待 `panel_pinned()` 为真，避免自动隐藏改变既有焦点回归场景；其余断言未删减。

## 三、验证证据

| 命令 / 环境 | 结果 |
|---|---|
| `cargo test -p runba-launcher-view --lib --tests --offline --locked` | lib **15/15**、`actions` **11/11**、`controller` **21/21**、`grid_manage` **6/6** 通过；新增品牌菜单固定/取消固定、`overlay_open` 断言 |
| `cargo test -p runba-desktop --lib --offline --locked` | **138/138** 通过（含新增旧状态 `windowPinned` 兼容往返回归） |
| `cargo check -p runba-desktop --all-targets --offline --locked` | 通过，0 警告 |
| `cargo build -p runba-desktop --offline --locked --bin runba --example p17_acceptance --example p10_acceptance` | 通过 |
| `.\target\debug\examples\p17_acceptance.exe --report target\p25p-p17.json` | 私有桌面 **PASS 37/37**；报告见 `target/p25p-p17.json` |
| `.\target\debug\examples\p10_acceptance.exe --report target\p25p-p10.json` | 私有桌面 **PASS 30/30**，网格首页、内联别名、固定重排、设置同步与重启回归未受顶栏/固定事件影响 |
| `rustfmt --edition 2024 --check --config skip_children=true`（本轮文件） | 通过 |

边界：所有窗口与剪贴板测试只在 `RunbaP17-*` / `RunbaP10-*` 私有桌面和隔离临时根运行，使用内存剪贴板替身；未操作真实用户前台/剪贴板、未提权、未做全局跟踪或改系统、未触碰 `target/soak`、未提交/推送/发布、未修改 `plugins.rs`。P25o2 的插件中心打开队列与 runtime 修复、P25v5 的设置事务/退出顺序保持在工作树中。

## 四、剩余跨模块事项

- **系统原生对话框抑制**：应用内菜单/别名编辑/分离确认弹层/子窗口/固定态已抑制失焦隐藏；`NativeInteraction::confirm` 与 `NativeResources::pick_files/save_file` 等系统 `rfd` 对话框由插件引擎线程同步弹出，当前写入范围不含 `native_services/*` 与 `plugins.rs`，尚未接入共享模态计数。建议后续在这两处同步调用外包一层有界 modal guard（或由插件服务栈暴露活动对话框计数），runtime 失焦判断读取该计数；真实系统文件对话框/确认框的失焦负测留 P23。
- **独立面板 `window.hide` 语义**：嵌入面板隐藏通过平台隐藏启动器并保留实例（与既有 toggle 重显一致）；独立窗口收到 `window.hide` 目前最小化窗口而非移回启动器，是否改为回嵌/托盘可后续产品决定。
- **平台差异**：同一 AppView 实体跨窗口转移已在 Windows 私有桌面实测输入、焦点、IME 组合提示和真实缩放；macOS/Linux X11/Wayland 的窗口管理器、IME 与跨窗口焦点行为未在本机验证，需 P23 实机复核；若某平台不支持安全转移，现有 `can_transfer_in_place` 与提示选择路径可继续兜底。
- **脚本侧窗口动作**：按派工范围，脚本 `window.hide/detach` 经 `NativeInteraction` 的跨插件/主线程调度以及 `command.invoke` 未在本任务修改，仍待对应任务接线。

## 五、P25p2 复审修复（2026-12-15）

按 `P25rx2/final.txt` 第 3、4 项修复；只修改 `desktop/src/launcher/{runtime,panel}.rs`、`desktop/examples/p17_acceptance.rs` 与本文件，未改 `plugins.rs`、`backend.rs`、`settings-view/src/service.rs` 等他人文件，未改共享文档，未提交/推送/发布。

### 1. 授予权限不再关闭面板或撤销资源（第 3 项）

- 根因：`apply_plugin_permissions_changed` 对 `SettingsHostEffect::PluginPermissionsChanged` 不区分 grant/revoke，任何权限变更都调用 `revoke_explicit_resources_for`、`cancel_paste_handoff_on_revoke` 并关闭该插件的嵌入/独立面板。P11 grant 同样递增 epoch 并投递同一事件，因此新增运行时权限也会损失面板状态与显式句柄。
- 修复：新增 `permission_change_revokes` 判定——只有插件已失效、变更权限进入 `snapshot.revoked`、或变更权限不再处于 `effective_granted` 时才走撤权收口；grant 仅刷新插件命令/权限状态（`reload_plugin_commands`），保留当前嵌入/独立面板、显式资源表、交互调用链与待完成粘贴交接。
- 安全边界：未修改 `nsh-runtime`/`plugin-host`/资源表的 epoch 校验，grant 产生的 epoch 变化仍由现有服务栈逐次核验；真实撤权仍停止实例、撤销显式资源、取消交互/交接并关闭嵌入与独立面板。
- 回归：P17 夹具新增 `file` 上下文命令与 `clipboard.read` 运行时权限；真实文件上下文打开 NSH 面板并持有 1 个显式资源句柄，经由真实 `SettingsService::grant_permission(NSH_ID, "clipboard.read")` 后同 tick 验证面板仍打开、实例不变、资源计数保持 1；随后 `revoke_permission` 验证面板关闭、资源归零、旧 NSH 实例已移除（检查 `grant_permission_keeps_panel_and_handles_revoke_closes`）。

### 2. 强制重建分离失败保留原嵌入面板与输入（第 4 项）

- 根因：`ForceFresh` 分支在独立窗口打开后忽略 `PanelHost::open` 返回值，并无条件 `active_panel.take()`、停止旧实例与 `hide_embedded_panel_view`，新实例读取入口失败时原输入被销毁；同时临时独立窗口关闭留下的 `WindowFocusLost` 还会让未固定启动器误隐藏。
- 修复：`PanelHost::open` 结果被真实检查（窗口更新失败亦视为失败）；成功时才迁移 P25j2 祖先链并停止旧实例、隐藏嵌入视图；任何失败（描述符/入口读取/新实例创建/窗口更新失败或独立窗口创建失败）都停止失败的新宿主、移除临时独窗，使用同一旧 `PanelHost` 重新绑定嵌入视图（保留 AppView、实例与全部输入），清除临时窗口产生的 `WindowFocusLost` 事件并重新显示/聚焦启动器，最后上报 `host:panel` 错误卡。旧实例的调用链仅在成功迁移后移除，失败路径保持原链不变。
- 故障注入回归：真实输入 `强制分离保留输入` 并置 IME 组合态触发 `ForceFresh` 提示，临时移走已安装入口文件（`main.js` → `main.js.p25p2-bak`）后确认分离；等待可见错误卡 `强制独立打开失败`，恢复入口文件并验证旧实例、旧 AppView、`is_open`、输入仍含保留文本、无残留独立窗口，随后从顶栏返回清理（检查 `panel_force_detach_failure_preserves_original_panel_and_input`）。

### 3. `panel.rs` `clippy::too_many_arguments` 清理

- 新增 `PanelUnavailable` 参数结构承载描述符不可用时的运行时、插件/命令 ID、启动参数、外观与错误消息；`PanelHost::mark_unavailable(&mut self, PanelUnavailable, cx)` 参数数量降为 2 个业务参数，未添加任何 `#[allow]` 或放宽 lint。

### 4. P25p2 实测证据

| 命令 / 环境 | 结果 |
|---|---|
| `cargo clippy -p runba-desktop --lib --example p17_acceptance --no-deps --offline --locked -- -D warnings` | 通过，0 警告；不再需要 P25o3 记录的 `-A clippy::too-many-arguments` 豁免 |
| `cargo test -p runba-desktop --lib --offline --locked` | **181/181** 通过 |
| `cargo test -p runba-desktop --test p25_interaction_desktop --offline --locked -- --nocapture` | 私有桌面 **1 passed / 1 ignored**，复核 P25j2 祖先链与强制重建/重试后的循环防护保持 |
| `cargo build -p runba-desktop --offline --locked --bin runba --example p17_acceptance` + `target\debug\examples\p17_acceptance.exe --report target\p25p2-p17.json` | 私有桌面 **PASS 39/39**；含上文 grant/revoke 与强制分离失败注入两项新增检查，原 37 项全部保留 |
| `rustfmt --edition 2024 --check --config skip_children=true`（本轮修改文件） | 通过 |
| `git diff --check`（本轮修改文件） | 通过（仅仓库既有 LF/CRLF 提示） |

未覆盖：macOS/Linux 实机窗口与系统对话框、脚本侧跨插件窗口动作/`command.invoke`、系统模态与更新提示（下一轮另派）。所有新增窗口测试仅运行于 `RunbaP17-*` / 私有桌面隔离临时根，使用隔离文件与内存剪贴板替身，未触碰真实桌面前台、系统剪贴板、用户数据、系统跟踪或 `target/soak`。

## 六、P25p3 原生模态、更新提示与调用链回收（2026-12-15）

按 P25p3 派工完成；写入范围限定在 `desktop/src/launcher/{runtime,plugins,integration,backend}.rs`、`native_services`、`update` 原生模态相关文件、`launcher-view`、配套验收与本文件，未改共享文档，未提交/推送/发布。

### 1. 原生 `rfd` 模态保护

- 新增 `native_services/modal.rs`：以进程内原子计数 + RAII `NativeModalGuard` 记录活动原生模态；支持嵌套，取消、错误提前返回与 panic 展开均自动归还计数，不下溢、不泄漏。
- 接入点：
  - `NativeInteraction::confirm` 在调用底层确认适配器前登记模态；
  - `NativeResources::pick_files` / `save_file` 在调用真实或隔离文件对话框前后登记/归还模态；
  - `update::runtime::RfdUpdateUi::ask` 通过 `with_update_modal` 包裹 `rfd::MessageDialog::show()`，覆盖更新确认、失败重试、暂存目录与便携版手动引导等所有更新对话框。
- `runtime.rs` 两处抑制：事件订阅在产生 `WindowFocusLost` 时即检查原生模态并丢弃该事件，避免后台 rfd 已关闭、事件迟到时误隐藏；`focus_hide_suppressed()` 二次读取活动模态计数，与固定态、菜单、子窗口、恢复事务共同构成抑制条件。
- 验收证据：`modal_guard_counts_nested_and_recovers_after_panic` 覆盖嵌套与 panic；`interaction.rs`/`resources.rs` 替身单测断言确认/选择/保存对话框显示期间计数为 1，取消与异常返回后归零；`update_modal_helper_releases_count_on_return_and_panic` 覆盖更新对话框正常返回与 panic；P17 私有桌面以真实失焦探针注入活动模态，验证期间不隐藏、结束后计数恢复且普通失焦隐藏重新生效。

### 2. 主菜单更新检查状态与反馈

- `launcher-view` 新增 `UpdateCheckState`（`Initial`/`Checking`/`UpToDate`/`Available`/`Unavailable`/`Failed`），`Controller` 默认 `Initial`：未检查不再显示“最新”或提示点；仅 `Available`（已验签清单确认新版本）显示提示点；`Checking` 显示“检查中…”且禁用重复点击。
- 更新终态经 `HostUiUpdate::UpdateCheck { state, feedback }` 回到启动器主视图；`update/runtime.rs::present_update_outcome` 只在可信更新结果（确认有更新后的暂存/稍后/打开目录/交接/便携引导）置 `Available`，`UpToDate` 清点显示“最新”，`Unconfigured`/`UnsupportedPlatform` 置 `Unavailable`，`Failed` 清旧点并给错误反馈，`Cancelled` 不覆盖界面。
- `LivePlugins::check_updates` 先压入 `Checking` 清空旧点，再经 `UpdateRuntime::check` 在后台完成任务后按 HostUi 会话投递结果；Test/Development 无协调器时结构上不建网络/不弹桌面，直接返回 `Unavailable` 并展示“当前环境未启用在线更新服务（开发或测试环境不联网）”警告反馈；无运行时句柄也给“更新服务尚未就绪”反馈。
- 隐藏/重显示时会清空未消费的宿主 UI 队列，因此适配器同步把停留在 `Checking` 的菜单态归为 `Initial`，避免重显示后永久禁用“检查更新”；数据库备份恢复重建宿主时也会清空旧的更新检查状态，回到 `Initial`。
- 验收证据：P17 私有桌面检查未检查初始无“最新”/无点、`Available` 显示点、通过真实品牌菜单触发检查后在 Test 边界进入 `Unavailable`、旧点清空且反馈标题为“更新检查不可用”，并验证 `UpToDate`/`Failed` 文案与点状态互斥。

### 3. P25j3 `revoke_instance_chains_for_plugin` 接线

- 区分两类生命周期：
  - 单面板关闭（嵌入或独立窗口）：`LivePlugins::cancel_interactions_for_plugin` → `InteractionDispatchQueue::cancel_for_plugin`，只移除末尾属于该插件的自身面板链，保留其他存活面板以它为祖先的链；P25j2 的 B→A 递归冲突防护不降级。
  - 真正插件失效：新增 `LivePlugins::revoke_interactions_for_plugin`，同时取消请求并调用 `revoke_instance_chains_for_plugin` 移除包含该插件的全部链。禁用在 `HostEvent::PanelDisableFinished Ok`、`PluginCenterEvent::PluginsChanged`（管理器判定非 Active）、`PluginCenterEvent::Uninstalled` 与 `close_unavailable_plugin_panels` 接入；权限收窄经 `revoke_explicit_resources_for` 接入（P25p2 已保证新增授权不走该路径）；`prune_resources_from_manager` 对管理器列出且非 Active 的插件同步清理链。
- 移除 `revoke_instance_chains_for_plugin` 的临时 `#[allow(dead_code)]`，由生产路径真实使用。
- 验收证据：队列单测覆盖单面板关闭保留活面板祖先链、显式清理全量回收；新增 `live_plugin_revocation_wires_chain_cleanup_without_affecting_panel_close` 验证 `LivePlugins` 三个入口接线不误删无关链；P17 私有桌面新增单面板关闭保留其他活面板链、禁用插件回收包含该插件的链且保留无关链两项检查；既有 `p25_interaction_desktop` 双面板祖先冲突回归仍通过。

### 4. P25p3 实测证据

| 命令 / 环境 | 结果 |
|---|---|
| `cargo test -p runba-launcher-view --lib --tests --offline --locked` | lib **15/15**、`actions` **12/12**、`controller` **21/21**、`grid_manage` **6/6**、`p25c6_context_origin` **2/2**；新增初始/检查中/可用/不可用/失败菜单状态与点击禁用断言 |
| `cargo test -p runba-desktop --lib --offline --locked -- --test-threads=1` | **185/185** 通过（含原生模态、更新终态映射、调用链接线单测） |
| `cargo test -p runba-desktop --test p25_interaction_desktop private_desktop_script_and_nsh_command_invoke --offline --locked` | 私有桌面 **1 passed / 1 ignored**，P25j2 祖先链与关闭单面板保留链保持 |
| `cargo clippy -p runba-desktop --lib --example p17_acceptance --tests --offline --locked --no-deps -- -D warnings` | 通过，0 警告 |
| `cargo clippy -p runba-launcher-view --all-targets --offline --locked --no-deps -- -D warnings` | 通过，0 警告 |
| `cargo build -p runba-desktop --bin runba --offline --locked` + `p17_acceptance --report target/p25p3-p17.json` | 私有桌面 **PASS 43/43**（原 39 项全部保留，新增 4 项：更新菜单/反馈、原生模态、单面板保留链、禁用回收链）；报告 `target/p25p3-p17.json` |
| `p10_acceptance --report target/p25p3-p10.json` | 私有桌面 **PASS 30/30**，主界面网格/别名/固定重排/设置/重启回归未受影响 |
| `rustfmt --edition 2024 --check --config skip_children=true`（本轮文件）、`git diff --check` | 通过（仅仓库既有 LF/CRLF 提示） |

边界与未覆盖：未在真实用户桌面点击系统 `rfd` 对话框（采用隔离替身验证守卫区间与取消/异常归还，私有桌面以真实失焦探针验证 runtime 抑制）；生产更新流程未发起真实网络检查或实际安装交接，只验证可信终态映射、Test/Development 不建协调器及真实菜单边界；未做系统托盘/全局跟踪/提权，未改用户数据/剪贴板/`target/soak`；macOS/Linux 原生对话框与焦点行为仍待 P23 实机复核。所有窗口验收运行在 `RunbaP17-*` / `RunbaP10-*` 私有桌面与隔离临时根。

## 七、P25p4 新增授权后的 NSH 实例续接（2026-12-15）

### 1. 根因与设计取舍

- 根因：`PluginManager::grant_permission` 必须推进公开授权 `epoch`；NSH `process_host_call` 原先把实例令牌 `epoch` 与当前快照 `epoch` 做相等比较，因此真正新增授权后，存活面板下一次 `host.call` 就被当作代次变化停止并进入错误页。P25p2 的回归只检查了 grant 同一轮面板与显式资源计数，没有发起后续调用。
- 未采用的方案：
  - 不取消 `grant_permission` 的 epoch 递增，不缺省 epoch 校验；
  - 不以“当前权限集合是旧集合超集”推断代次连续，因为撤销后重新授予、禁用重启、版本切换或重装时权限集合可能重新相同或成为超集，旧令牌会复活；
  - 不放宽脚本/描述符/资源侧既有 `epoch` 语义与逐次权限核验。
- 采用的最小安全方案：为每个插件的 `StoredAuthorization` 新增持久化 `binding_epoch`（旧注册表缺失时载入补齐为当前 `epoch`）：
  - 真正新增权限（grant 不恢复已撤销权限）：只推进公开 `epoch`，`binding_epoch` 保持不变；
  - 撤销权限、撤销后重新授予（存在 `revoked` 记录）、禁用、启用/修复（激活预览代次）、手动停止、停止全部、升级/版本切换、回滚、卸载重装：同时推进 `epoch` 与 `binding_epoch`；
  - `PluginManager::authorization_with_binding` 从同一份注册表记录一次读取返回 `(AuthorizationSnapshot, binding_epoch)`，避免分别读取快照与绑定代次拼出不一致状态；公开 `epoch` 仍严格递增并供脚本描述符、脚本请求、声明动作与资源表按原规则核验。
- NSH 运行时令牌保留公开 `epoch` 用于打开时描述符核对与报告，同时绑定新的 `binding_epoch`：
  - `open_instance` 通过 `AuthorizationOracle::snapshot_with_binding` 一次取得快照与绑定代次，仍严格拒绝旧 epoch 描述符；
  - 每次 `host.call` 仍实时读取当前快照与绑定代次，核对 `effective`、插件版本、`binding_epoch`、`snapshot.epoch >= token.epoch`，并继续按当前快照与命令级 `permissions` 收窄求交、逐方法实时回调 `has_permission/has_network_permission`；任一失效条件仍走 `AuthorizationChanged` 停止并拒绝旧令牌；
  - `validate_interaction_request` 对 NSH 来源令牌核对 `binding_epoch`（同时检查 `token.epoch <= snapshot.epoch`），非 NSH 脚本/声明动作来源继续严格核对 `epoch`。
- 显式资源表：授权是纯新增权限时不调用 `revoke_explicit_resources_for`，面板实体、AppView 输入和显式资源表计数保持；真实撤销仍调用资源撤销并关闭/回收面板。

### 2. 验证证据

| 命令 / 环境 | 结果 |
|---|---|
| `cargo test -p runba-plugin-manager --offline --locked` | 全部通过（新增 `binding_epoch_tracks_invalidation_not_permission_set_superset`：覆盖纯 grant 保持绑定、撤销/撤销后重授/禁用/启用/升级/停止/卸载重装推进绑定、旧注册表缺失字段迁移与纯授权保持） |
| `cargo test -p runba-nsh-runtime --lib --test runtime_core --offline --locked` | lib **2/2**、`runtime_core` **16/16**；新增纯 grant 后同一实例 `storage.get/set` 与 `clipboard.readText` 真实 host.call 成功、命令级权限上限继续拒绝、撤销重授（含撤销窗口内打开的实例）、禁用启用、版本切换、卸载重装旧令牌均不复活 |
| `cargo test -p runba-plugin-host --offline --locked --lib --tests` | 全部通过，既有 `nsh_services_enforce_command_narrowing_revoke_and_regrant` 继续断言撤销后重授使旧会话失效 |
| `cargo test -p runba-nsh-runtime --test real_window --offline --locked` | 私有桌面 **1 passed / 1 ignored**，真实 NSH AppView 与撤权旧回调回归通过 |
| `cargo test -p runba-desktop --lib --offline --locked -- --test-threads=1` | **185/185** 通过 |
| `cargo test -p runba-desktop --test p25_interaction_desktop private_desktop_script_and_nsh_command_invoke --offline --locked` | 私有桌面 **1 passed / 1 ignored**，P25j2 祖先链回归保持 |
| `p17_acceptance --report target/p25p4-p17.json` | 私有桌面 **PASS 43/43**；授权回归扩展：授权前 `p25p4.calls` 返回 `permission-denied`，授权后同一实例再次真实 `host.call` 到达隔离服务返回 `unsupported`（权限门已通过）、`storage.get` 成功、同一 AppView 与草稿输入保留、显式资源计数保持、授权后 `window.hide` 交互队列路径成功，随后撤权仍关闭并回收 |
| `p10_acceptance --report target/p25p4-p10.json` | 私有桌面 **PASS 30/30** |
| `cargo clippy -p runba-plugin-manager -p runba-nsh-runtime --all-targets --offline --locked --no-deps -- -D warnings` 与 `cargo clippy -p runba-desktop --lib --example p17_acceptance --tests --offline --locked --no-deps -- -D warnings` | 均通过，0 警告 |
| `rustfmt --edition 2024 --check --config skip_children=true`（本轮文件）、`git diff --check` | 通过（仅仓库既有 LF/CRLF 提示） |

### 3. 未覆盖与跨模块边界

- 原 P25p4 未修改 `crates/desktop/src/launcher/resources.rs`；P25p5 已按后续授权修改资源路径并以绑定连续性解决旧句柄问题，见下节。
- P17 测试环境剪贴板绑定为隔离拒绝后端，因此 `clipboard.readText` 授权后返回 `unsupported`，用于证明请求穿过 NSH 权限门到达宿主服务，不代表真实系统剪贴板读取；未触碰真实桌面、系统剪贴板、用户数据、系统追踪或 `target/soak`，未提交/推送/发布，未改共享文档。

## 八、P25p5 旧日志、显式资源与 NshPanel 重开返工（2026-12-15）

按 P25rx6 三项阻断逐项修复；只改需要的 nsh-runtime、plugin-manager、desktop launcher（resources/plugins）与 P17/P21 配套测试、plugin-host 服务回归和本文件，未改共享文档，未提交/推送/发布。

### 1. 旧事务日志正确恢复

- 根因：`load_journal` 仅反序列化并直接 `InstallJournal::validate`，旧版本日志的 `previous_registry` 缺少 `binding_epoch`（以及旧 `attempted_epoch`/水位字段）时在加载校验即失败，恢复逻辑不执行。
- 修复：`load_journal` 在 `validate` 前沿用 `Registry::normalize_epoch_watermarks` 为旧 `previous_registry` 补齐绑定代次与水位，再统一校验；缺字段的 `attempted_epoch` 仍由 `attempted_epoch_of` 推导，恢复 Switched/RollingBack/失败态时继续用 `invalidate_at` 提升绑定代次。
- 回归：`crash_tests::legacy_journal_without_binding_recovers_every_phase` 将真实崩溃产生的事务日志改写为旧格式（移除 `attempted_epoch`、`epoch_watermarks`、每条记录 `binding_epoch`），逐阶段覆盖 Prepared（JournalPrepared）、VersionInstalled、DataBackedUp、Switched（RegistrySwitch/HealthChecked）、RollingBack（RollingBackJournal）、Committed（CommittedJournal）与全新安装 Switched；断言打开成功、恢复报告和版本/数据正确、恢复后绑定代次不低于恢复 epoch，失效恢复路径绑定代次严格提升。

### 2. 显式文件/图片句柄跨纯新增授权

- 根因：桌面显式资源记录只存签发时公开 `epoch`，NSH 文件读取/图片写入与二次鉴权都用当前 `epoch` 精确相等比较；纯新增授权使 epoch 递增后，绑定未变的存活面板旧句柄仍被 `resources.rs` 拒绝。
- 修复：
  - `ExplicitResource` 同时保存签发时公开 `epoch` 与实例 `binding_epoch`；`plugins.rs::context_for_command` 通过 `PluginManager::authorization_with_binding` 取得当前绑定并调用新的 `issue_launcher_context_with_binding`（测试兼容入口保留按 epoch 填充绑定）。
  - NSH 显式文件/图片路径（`DesktopHostServices::read_explicit_files` 与 `clipboard_write_explicit_image`）用 `lookup_binding` 和 `ResourceAccess::Continuity { binding_epoch, minimum_epoch }` 校验：绑定代次相等且公开 epoch 不倒退；权限仍逐项查实时快照、命令级 permissions 收窄与 `has_permission`。
  - 脚本路径 `DesktopHostCalls::call_explicit` 保持 `ResourceAccess::ExactEpoch` 严格校验；撤销、撤销后重授、禁用重启、升级/重装通过资源表撤销/版本清理及绑定代次不匹配拒绝旧句柄。
- 回归：
  - `desktop/src/launcher/resources.rs` 新增真实多层宿主集成测试 `nsh_explicit_file_and_image_handles_continue_across_pure_grant_and_expire`：真实 `PluginHostEngine` + `NshRuntime` + `DesktopHostServices`/`HostServiceStack` + 真实 `PluginManager`；带文件/图片上下文打开 NSH 会话，授权前文件读取 permission-denied；两个纯新增授权（`files.open`/`clipboard.read`）只推进 epoch、绑定不变，同一会话读取原文件句柄得到真实文件内容，原图片句柄写入注入剪贴板后端得到真实 PNG 字节与 sensitive 标记；随后撤销、撤销重授、禁用启用、版本切换均拒绝旧句柄，新绑定签发的句柄可用。
  - `p17_acceptance.rs` 真实私有桌面回归扩展为授权前 `p25p4.calls` 中 `file` 与 `clip` 均为 `permission-denied`；纯新增授权 `clipboard.read` 与 `files.open` 后同一 AppView/实例实际 `files.readText` 原句柄返回 `ok`（内容匹配测试文件）且 `clipboard.readText` 到达隔离服务返回 `unsupported`，输入与资源表保持，撤权后关闭回收。
  - `plugin-host/tests/host_services.rs` 新增 `nsh_pure_grant_keeps_live_panel_and_survives_restart`：真实引擎/服务栈下纯授权后同一 NSH 会话 `clipboard.readText` 成功；退出重启后 `runtime_granted` 保留、退出停止推进绑定、新实例调用成功而重启前旧实例令牌被拒绝。

### 3. `nsh-runtime::NshPanel` 授权后回收/重试/恢复重开

- 根因：`NshPanel` 在纯新增授权后仍持有旧描述符 epoch；隐藏回收后的 `show()`、错误后的 `retry()`/`recover()` 直接用旧描述符调用 `open_instance`，必然被“描述符授权代次已过期”拒绝并进入失败页。
- 修复：`NshRuntime` 新增 `refresh_descriptor_authorization(&mut descriptor, expected_binding_epoch)`：一次读取当前 `(snapshot, binding_epoch)`，仅在插件有效、版本未变、绑定与面板打开时一致、公开 epoch 不倒退时把描述符 `authorization` 刷新到当前权威快照，否则返回 `PermissionDenied` 且不改写描述符；`NshPanel` 保存首次打开/最近重开的 `binding_epoch`，`reopen_fresh_internal` 在 `show` 回收重开、`retry`、`recover` 前调用刷新并使用刷新后的描述符重建实例，失败统一进入原诊断/安全模式路径。撤销重授、禁用重启、版本切换、重装导致的绑定变化不能刷新旧面板，旧令牌不能复活。
- 回归：
  - `runtime_core::refresh_descriptor_authorization_follows_binding_continuity_only` 覆盖纯授权刷新成功并重开、撤销后拒绝且描述符不变、撤销重授/禁用重启/版本切换后旧绑定拒绝。
  - `nsh-runtime/tests/real_window.rs` 真实私有桌面验收（`RunbaP13-*`）新增三个检查：授权后隐藏超时回收再 `show` 成功且描述符/令牌绑定续接；授权后失败页真实点击“重试”恢复到新实例；授权后 note 面板 SafeMode 真实点击“恢复”。原 21 项检查全部保留。

### 4. P25p5 实测证据

| 命令 / 环境 | 结果 |
|---|---|
| `cargo test -p runba-plugin-manager --offline --locked` | 全部通过（新增旧事务日志全阶段恢复测试） |
| `cargo test -p runba-nsh-runtime --lib --test runtime_core --offline --locked` | lib **2/2**、`runtime_core` **17/17** |
| `cargo test -p runba-nsh-runtime --test real_window --offline --locked` | 私有桌面 **1 passed / 1 ignored**；报告 `target/p13-acceptance.json`，含授权后回收/重试/恢复重开检查 |
| `cargo test -p runba-plugin-host --offline --locked --lib --tests` | 全部通过（`host_services` 13/13，含真实引擎授权与重启回归） |
| `cargo test -p runba-desktop --lib --offline --locked -- --test-threads=1` | **186/186** 通过（含真实多层宿主文件/图片句柄集成回归） |
| `p17_acceptance --report target/p25p5-p17.json` | 私有桌面 **PASS 43/43**；授权检查 detail 实测 `post_call={"clip":"unsupported","file":"ok"}`、`resources_kept=1`、`instance_released=true` |
| `p21_acceptance --report target/p25p5-p21.json` | 私有桌面 **PASS 48/48**（文件/多文件/图片句柄真实使用、粘贴与恢复回归保持） |
| `p10_acceptance --report target/p25p5-p10.json` | 私有桌面 **PASS 30/30**（启动、索引、固定/别名、重启回归保持） |
| `cargo clippy -p runba-plugin-manager -p runba-nsh-runtime --all-targets --offline --locked --no-deps -- -D warnings` | 通过，0 警告 |
| `cargo clippy -p runba-desktop --lib --example p17_acceptance --tests --offline --locked --no-deps -- -D warnings` | 通过，0 警告 |
| `cargo clippy -p runba-plugin-host --tests --offline --locked --no-deps -- -D warnings` | 通过，0 警告 |
| `rustfmt --edition 2024 --check --config skip_children=true`（本轮文件）、`git diff --check` | 通过（仅仓库既有 LF/CRLF 提示） |

### 5. 未覆盖与边界

- 所有窗口验收只在 `RunbaP13-*` / `RunbaP17-*` / `RunbaP21C-*` 私有桌面与隔离临时根运行；文件句柄使用隔离临时文件，图片写入使用注入内存剪贴板记录真实字节，不读写系统剪贴板、真实桌面、用户数据或 `target/soak`。
- P17 的 `clipboard.readText` 在隔离环境仍返回 `unsupported`（证明穿过权限门到达隔离服务而非读真实系统剪贴板）；未验证 macOS/Linux 原生行为与真实系统资源对话框，留 P23 实机。
- 未提交、未推送、未发布，未修改共享文档。
