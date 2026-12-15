<!-- @author kongweiguang -->

# P25v 主界面菜单动作接线：复制、粘贴与独立快捷键

日期：2026-12-15 · 执行者：Pi V / P25v、P25v2、P25v3 返工 · 范围：主仓 `code/runba`

关联文档：[实施计划](../../../docs/实施计划.md)、[实施进度](../../../docs/实施进度.md)、[界面设计](../../../docs/界面设计.md)、[使用手册](使用手册.md)、[P21 设置](P21.md)。

## 一、目标与结果

P25v 修复主界面条目菜单和输入区三个空接线点：

| 用户动作 | 修复前 | 修复后 |
|---|---|---|
| `Ctrl+K` → 复制路径 / 复制插件 ID | `PluginIntegration` 默认空实现，无剪贴板写入也无反馈 | 通过 `LivePlugins` 异步调用受控剪贴板后端写入；成功显示回执，失败显示原因与“重试”，重试使用同一目标再次写入 |
| 输入区 `Ctrl+V` | `paste_requested` 空实现，无标签也无反馈 | 仅在用户显式按下后读取文本剪贴板，成功后进入可移除内容标签并给出“撤销”，失败/空剪贴板保留原查询与选区并可重试 |
| `Ctrl+K` → 设置独立快捷键… | `request_shortcut` 空实现，无响应 | 打开现有设置窗口并定位到“快捷键”页，预选目标条目并聚焦独立快捷键输入框；保存继续走 P21 设置服务与平台事务式热键注册，真实 `WM_HOTKEY` 可执行该条目 |

实现遵循现有 `docs/使用手册.md` 的边界：普通搜索不读取剪贴板；插件受控剪贴板权限在 Test 环境仍全部拒绝；操作反馈与恢复动作均可由键盘/鼠标直接使用。

## 二、实现要点

### 1. 主界面复制与粘贴（`plugins.rs`、`integration.rs`）

- 在 `LivePlugins` 实现 `copy_text`、`paste_requested`、`request_shortcut`，`NoPlugins` 和 trait 默认实现仍保持空操作。
- 复制写入沿用 P06 环境绑定的 `ClipboardBackend`（Production 为真实平台适配器，Test 为显式拒绝适配器），通过内部 `runba.launcher` 宿主身份调用，不绕过或放宽插件权限服务栈。写入文本不标记敏感；路径/插件 ID 长度上限 1 MiB。
- 插件命令的“复制插件 ID”在视图状态机内从稳定条目 ID `plugin:<pluginId>:<commandId>` 提取 `<pluginId>`，不再误复制 `pluginId:commandId` 动作键。
- `paste_requested` 只在用户 Ctrl+V 或点击“重试”时读取剪贴板；复制/粘贴由有界单线程工作队列按用户动作顺序串行执行，并用请求序号只保留最新一次显式请求的读取与回填，旧响应或随机延迟不会覆盖新上下文。成功时把“上下文 + 撤销反馈”作为原子更新交给主窗口。
- 粘贴上下文标签只显示 `剪贴板文本/JSON/链接 · N 字符`，不回显正文；反馈标题/说明与错误消息也不包含剪贴板正文。原始内容仅保存在内存上下文，用户在界面显式选择命令后才交给对应插件，不写日志、历史或持久化。
- 剪贴板为空/仅空白、超过 1 MiB 上限、平台占用或 Test 隔离拒绝都有独立、可读的中文反馈；可重试错误附带“重试”动作。
- 系统剪贴板仍是单次文本读写：当前 `ClipboardBackend` 未提供读取文件列表/图片的宿主入口，Ctrl+V 粘贴文件/图片仍不在本任务范围，空剪贴板反馈会提示改为拖入窗口或使用剪贴板历史插件（需后续补平台读端口）。

### 2. 反馈、撤销、IME 与隐私（`launcher-view`）

- `ActionFeedback`/`FeedbackKind`/`FeedbackAction` 为纯数据模型；`LauncherController` 保存当前反馈与上次复制/快捷键请求，支持 `RetryCopy`、`RetryPaste`、`UndoPaste`、`RetryShortcut`。反馈浮层固定在窗口底部，不改变内容区高度与网格坐标。
- 成功/信息反馈约 3.2–5 秒自动消退；错误反馈保留到用户重试、关闭、按 Esc 或下一次输入。`Esc` 顺序变为：菜单 → 反馈 → 上下文 → 查询 → 隐藏窗口。
- 新增有界撤销/重做（最多 32 步）：普通键入、退格/删除、输入法提交、查询清空和粘贴上下文均可撤销；`Ctrl/⌘+Z` 撤销，`Ctrl/⌘+Y` 或 `Ctrl/⌘+Shift+Z` 重做。
- 组合快照只在输入法开始组合时记录一次；组合期间 `Ctrl+V`/`Ctrl+Z` 不被启动器消费，预编辑文本仍由系统输入法处理，提交后撤销整段回到组合前状态。
- 敏感上下文保护：粘贴前后历史只保存粘贴前的普通查询；含剪贴板正文的上下文不进入重做栈；移除/清空上下文或替换粘贴时立即释放相关撤销历史；执行/切回普通输入不保留敏感快照。
- `host_ui.rs` 提供会话隔离且固定上限（16 项）的 UI 更新队列：`LivePlugins` 生命周期持有一个会话令牌，退出/恢复结束旧会话并清空队列，旧线程令牌无法再投递；`GpuiLauncherDriver::tick` 只在窗口命令处理前后都可见时应用更新，隐藏/刚重新显示时清空队列并取消待粘贴。
- `LauncherController` 维护 `paste_pending`：重新键入、IME 组合、其他快捷键、菜单动作、上下文切换、撤销与隐藏都会取消它；失败/成功与过期反馈只在仍待粘贴时接受，避免把迟到敏感正文或错误应用到新输入。
- `window.rs` 新增 `wait_for_window_frame` 两帧屏障（标脏后等待上一帧真正 draw 完、下一帧回调到达），供验收在鼠标/键盘交互前确认窗口已渲染最新 hitbox；不靠延长业务超时或删除断言。
- `LauncherView` 新增反馈浮层、动作按钮与关闭按钮，视图侧点击只调用状态机方法，不直接访问系统剪贴板或设置文件。

### 3. 独立快捷键与原设置闭环（`settings-view`、`plugins.rs`）

- `LivePlugins::request_shortcut` 先校验插件命令仍活动、设置服务已就绪，再通过 `settings-view` 的进程级意图队列排入条目 ID（自定义条目的 `user:custom:N` 在设置侧映射回 `custom:N`），随后沿用现有 `HostAction::OpenSettings` 打开设置窗口。
- 设置窗口在 `attach_window` 立即消费请求，并在打开期间每 60ms 检查后续请求；消费前要求当前可见窗口完成一帧渲染，避免已关闭但尚未释放的旧视图抢走新窗口意图。请求即使到达已打开的设置窗口也会切换页面并写入目标字段。
- `SettingsView::apply_shortcut_setup_request` 调用现有 `select_page(Shortcuts)`/`choose_target` 路径，把目标写入既有 `ItemId` 字段并聚焦 `ItemShortcut` 输入框，显示说明提示；已有绑定时提示先移除再添加。保存、回读、回滚、原生热键注册全部复用 P21 既有实现，未引入第二套设置或热键存储。
- `plugins.rs` 的普通 `open_settings` 先清空遗留快捷键定位意图，避免旧请求意外改页；退出/恢复清理队列。
- `settings_host.rs`：P25v3 起设备会话令牌，旧窗口/恢复前排队请求在入队/取队列前被拒绝并唤醒等待方；设置服务仍通过其同步应用/回读与 15 秒超时回滚获得真实宿主结果。

## 三、改动文件

仅修改任务允许范围：

- `crates/desktop/src/launcher/plugins.rs`
- `crates/desktop/src/launcher/integration.rs`
- `crates/desktop/src/launcher/settings_host.rs`（P25v3 起：会话令牌与队列失效）
- `crates/desktop/src/launcher/runtime.rs`、`crates/desktop/src/launcher/backend.rs`（仅在 P22c `result.json` 存在后改设置窗口激活调用点与 `PasteRequested { token }` 转发，保留 P22c 优化）
- `crates/launcher-view/src/{model,controller,view,adapter,window,lib}.rs`、`src/bin/launcher_demo.rs`、新增 `crates/launcher-view/src/host_ui.rs`
- `crates/launcher-view/tests/actions.rs`（新增）、`crates/launcher-view/tests/controller.rs`、`examples/p09_acceptance.rs`（事件令牌兼容）
- `crates/settings-view/src/{view,lib,intent,ports,service}.rs`、新增 `crates/settings-view/src/intent.rs`、`tests/session_lifecycle.rs`（新增）
- `crates/desktop/examples/p21_acceptance.rs`
- `docs/P25-actions.md`（本文件）

P25v2 前 `settings_host.rs` 与 `runtime.rs`/`backend.rs` 均未改；P25v3 在 P22c `result.json` 出现后按授权修改了 `settings_host.rs`、`runtime.rs`（仅已有设置窗口激活调用点/签名）与 `backend.rs`（仅 `PasteRequested { token }` 转发），保留 P22c 原有优化。P25v4 继续仅在上述允许范围内修改：`settings-view/src/{service,lib}.rs`、`settings-view/tests/session_lifecycle.rs`、`desktop/src/launcher/{backend,runtime}.rs` 和本文件。P25v5 仅在授权范围内修改：`settings-view/src/service.rs`、`settings-view/tests/session_lifecycle.rs`、`desktop/src/launcher/{backend,runtime,plugins}.rs`、`desktop/examples/p21_acceptance.rs` 和本文件；未改 `settings-view/src/view.rs`，未改清单/锁文件、共享文档、用户数据、注册表或系统设置；未触碰 `target/soak`；未提交、推送或发布。

## 四、验证证据

### P25v5 复审与别名事务收敛（2026-12-15）

按 P25r4 第 1/2/3/5 项与 P25g 别名并发风险修复：

1. **关闭设置窗口后副作用唤醒主循环**：`SettingsLifecycle` 保存共享唤醒回调，`SettingsService::set_wake_notifier` 由 `LivePlugins` 在启动/恢复重建服务时注入；`push_host_effect` 入队后在锁外调用回调。清窗后历史清除/撤权提交仍立即唤醒 `LauncherRuntime` 的 `Notify`，不再延迟到 300 秒兜底；回调无锁调用避免重入死锁。
2. **退出时历史清除不被旧快照覆盖**：`SettingsService` 新增 `persist_launcher_state`，在共享操作锁内统一写 `app/launcher.state.v1` 与 `app/settings.v1` 别名，并维护已提交历史清除代次；旧代次启动器快照只剥离 `recentIds`/`history` 而保留别名/固定项，写后回读，失败恢复旧原文。`LauncherBackend` 的持久化任务携带代次，真实桌面组合根统一走设置服务事务（无插件隔离测试保留直接写入回退）。`LauncherRuntime::shutdown` 先关闭窗口/宿主通道，在阻塞池等待设置 worker/事务收尾，消费全部已提交副作用（历史清除/撤权）后再 `flush_persistence`，确保退出不会恢复已清除历史或丢撤权后的宿主同步；等待期间不占 GPUI 主线程、不跨队列持有操作锁。
3. **启动/恢复异步目录重载不被过滤保存取消**：`LauncherBackend` 记录在途重载最新候选搜索；`handle_settings_requests` 对同目录过滤保存调用 `apply_search_filters_keeping_matching_reload`，保留匹配目录的重载并更新过滤规则；`finish_index_reload` 从槽位取回最新候选配置后应用。目录不匹配的超时回滚/新请求仍使旧重载失效，保留 P25v4 过期结果拦截。
4. **撤权已持久化但停止实例失败仍同步宿主**：`SettingsService::revoke_permission` 在 P11 返回 `StopFailed` 后仍回读授权快照；若撤销已落盘则投递 `PluginPermissionsChanged` 副作用并保留原错误返回，使关窗/退出后显式资源、插件命令与活动面板仍收敛到已撤销状态。
5. **别名持久化与设置事务统一**：P25g 的主窗口别名写入不再由后端直接读改写 `settings.v1`；`persist_launcher_state` 在同一操作锁内按最新设置快照合并 `custom.aliases` 并校验写回，保留并发保存的主题/搜索等其他分组，消除互相覆盖。

P25v5 验证证据：

- `cargo test -p runba-settings-view --offline --locked`：lib **17/17**、`input` **5/5**、`p21_service` **18/18**、`session_lifecycle` **6/6** 通过（新增 `history_clear_wake_and_generation_reject_stale_launcher_state`、`alias_persistence_and_settings_transaction_serialize_without_lost_update`、`revoke_stop_failure_still_emits_permission_effect_after_session_close`）。
- `cargo test -p runba-desktop --lib --offline --locked`：**123/123** 通过（新增 `matching_pending_index_reload_keeps_directory_load_and_updates_filters`；保留 P25v4 取消/失效回归与 P25g 别名同步回归）。
- `cargo clippy -p runba-settings-view -p runba-desktop --all-targets --offline --locked -- -D warnings`：通过，0 警告。
- `cargo run -p runba-desktop --example p21_acceptance --offline --locked -- --report target/p25v5-run-c.json`：私有桌面 **PASS（46/46 checks）**；新增 `history_clear_updates_persisted_and_launcher_state` 与 `alias_persist_and_settings_update_merge_in_live_host`，并保留 P25o/g/c2 双击、拖动、文件/多文件/图片显式粘贴与恢复重建全部断言。
- `cargo run -p runba-desktop --example p10_acceptance --offline --locked -- --report target/p25v5-p10.json`：私有桌面 **PASS（30/30 checks）**，复核 P25g 原场景内联别名冲突恢复、拖拽/键盘/管理栏重排、设置同步与重启恢复。
- `rustfmt --edition 2024 --check --config skip_children=true`（本轮改动/新增文件）：通过。
- 仍仅使用隔离临时目录、内存宿主端口与私有桌面，未触碰真实剪贴板、真实输入、用户数据、系统设置、凭据或 `target/soak`；未改清单/锁文件，未提交、推送或发布。

### P25v4 三项复审修复（2026-12-15）

按 P25r2 只读复审三项修复：

1. **索引重载代次与回复生命周期**：`LauncherBackend` 为每次 `reload_index_for_search` 分配单调 `index_reload_generation` 代号，`active_index_reply` 槽位统一保管设置回复发送端；`cancel_work` 与同步 `apply_search_filters` 在同一把锁内递增代号并丢弃发送端。`UiMessage::IndexReloadFinished` 只携带代号与 `expects_reply`，`LauncherRuntime::finish_index_reload` 仅在代号仍当前且能从槽位取回回复发送端后，先发送设置回读并确认成功，才应用新索引与写回 `applied_settings.search`。设置超时后 receiver 已丢弃时发送失败保持旧索引；备份恢复、退出或新搜索请求后的旧消息直接丢弃，不再覆盖当前配置。
2. **退出不等待设置线程 15 秒超时**：取消索引重载立即丢弃 `active_index_reply` 中的发送端，设置 worker 的宿主等待通道收到断开后快速回滚；退出顺序仍先 `backend.cancel_work()`、`host.close()` 再等待设置生命周期，`LivePlugins::shutdown` 不再卡到 `HOST_REPLY_TIMEOUT`。新增后端回归覆盖取消与同步过滤两条路径，均在 1 秒内有界断言回复通道断开且旧代号失效。
3. **关闭窗口不丢历史清除/权限撤销后续处理**：`SettingsService` 增加跨会话共享的成功事务副作用队列 `SettingsHostEffect`（历史清除回执、权限授权/撤销结果），在对应持久化、回读成功后入队；`close_for_restore_and_wait` 清空旧队列。`LauncherRuntime` 每帧通过 `handle_settings_service_effects` 在主线程幂等应用副作用（清除后端内存历史、撤销显式资源、刷新插件命令并关闭对应面板）；`SettingsView` 事件不再作为唯一投递路径，关闭设置窗口后 worker 晚到结果被视图丢弃也不会与宿主脱节。
4. **验证证据**（P25v4）：
   - `cargo test -p runba-settings-view --offline --locked --test session_lifecycle --test p21_service --lib`：lib **17/17**、`p21_service` **18/18**、`session_lifecycle` **3/3**（新增 `committed_effects_survive_closed_view_session_and_clear_before_restore`：旧会话关闭后历史清除与权限撤销副作用仍在共享队列，恢复关闭前清空）。
   - `cargo test -p runba-desktop --lib --offline --locked settings_host`：**1/1**；`cargo test -p runba-desktop --lib --offline --locked cancel_and_immediate_search_apply_wake_and_invalidate_index_reload`：**1/1**（取消/同步过滤立即断开回复通道并使旧重载代号失效）。
   - `cargo clippy -p runba-settings-view --all-targets --offline --locked -- -D warnings`：通过；`cargo clippy -p runba-desktop --all-targets --offline --locked -- -D warnings`：通过，0 警告。
   - `cargo run -p runba-desktop --example p21_acceptance --offline --locked -- --report target/p25v4-run-a.json`：私有桌面 **PASS（40/40 checks）**，保持原业务断言与超时，退出清理、恢复重建、设置窗口关闭重开路径均通过。
   - `rustfmt --edition 2024 --check --config skip_children=true`（本轮修改/新增文件）：通过。

### P25v3 四项复审修复（2026-12-15）

按 P25r 只读复审四项逐项修复：

1. **粘贴请求令牌端到端（覆盖旧结果已入队 + 新请求已发出）**：`LauncherEvent::PasteRequested { token }` 由 `LauncherController` 单调递增生成并保存 `pending_paste_token`；经 `backend.rs` → `PluginIntegration::paste_requested(token)` → `LivePlugins` → `HostUiUpdate::PasteSucceeded/PasteFailed { token }` 原样回传。控制器只接受与当前待粘贴令牌完全匹配的结果；新 Ctrl+V/重试生成新令牌，旧结果即使已经在 `host_ui` 队列中排队也会整组丢弃，不再以 `paste_pending: bool` 误接受旧响应。重新键入、IME、快捷键、隐藏和恢复仍立即取消待粘贴令牌。p21 新增 `queued_old_paste_result_rejected_after_new_request_token`：旧读取响应先入队但主循环未 tick，随后直接派发新 Ctrl+V，验证 old_token≠new_token、旧内容不应用、只接受最新读取结果。
2. **设置共享服务生命周期（关闭重开与恢复不并发覆写/跨恢复写入）**：`SettingsService` 所有克隆共享 `Arc<SettingsLifecycle>`；所有读/写/权限/备份/导出/导入事务进入同一操作锁串行执行，旧事务完成/回滚后新视图才能开始。每个 `SettingsView` 通过 `fork_session()` 建立独立实例会话（独立 `HostSessionId`），关闭/返回/恢复/`Drop` 时取出并关闭本窗口会话并释放视图持有句柄；排队未开始的旧 worker 收到 `settings-session` 取消，已运行事务在锁内完成或回滚，不会与新视图交错。`SettingsHostPort` 新增会话级入口；`DesktopSettingsHost` 排队条目携带会话令牌，`close_session`/`discard_pending`/`close` 丢弃对应排队请求并唤醒等待方（`SettingsHostRequest` 字段保持兼容，未改 runtime 解构）。worker 线程通过 `SettingsWorkerLease` 登记；`LivePlugins::release_for_restore` / `shutdown` 在后台线程调用 `close_for_restore_and_wait()`：置 closing、失效全部会话与宿主队列、等待 active_ops 与 active_workers 归零后再释放引擎/存储并恢复数据库，不阻塞 GPUI 主线程、不以 20ms 猜测代替、无宿主/操作锁死锁。`SettingsView::request_restore_backup` 在 `busy` 时明确拒绝并显示 Warning，不发射恢复事件。新增 `session_lifecycle` 两项阻塞宿主回归与 `settings_host` 队列会话回归，p21 新增 `restore_backup_rejected_while_settings_busy` 并保留完整恢复后重启验证。
3. **设置已存在时激活目标面板**：`SettingsView` 新增 `activate_from_host` 消费快捷键/置前意图并激活聚焦窗口；`request_shortcut`/`open_settings` 同时投递置前意图。P22c `result.json` 出现并获准写 `runtime.rs`/`backend.rs` 后，`LauncherRuntime::request_settings_window` 在已有设置窗口时隐藏启动器并激活聚焦现有窗口（`pending_settings` 时隐藏启动器并保留意图队列等待新窗口兑现），不再直接返回导致点击无响应。p21 新增 `existing_settings_window_is_activated_and_routes_shortcut_request` 验证窗口 active、快捷键页与目标条目。
4. **严格 clippy**：P22c 结果文件存在后仅修改授权检查点，保留 P22c 隐藏暂停刷新/GPU 释放/长兜底等优化；`runtime.rs` 原有 `let_underscore_future` 已由 P22c 改为 `drop(...)`，本轮全目标严格 clippy 通过。
5. **更新提示点**：核对 P25r 补充与现有更新检查/菜单路径，未发现属于本轮四项范围内需修改的“更新提示点”；未改更新提示逻辑，若主控指向其它具体提示点请再明确。

P25v3 新增验证证据：

- `cargo test -p runba-settings-view --offline --locked --test session_lifecycle`：**2/2**（跨克隆串行、关闭会话拒绝排队写入、恢复关闭取消宿主等待/回滚且不泄漏旧会话）。
- `cargo test -p runba-settings-view --offline --locked --test p21_service`：**18/18**。
- `cargo test -p runba-desktop --lib --offline --locked settings_host`：**1/1**（会话关闭/discard 拒绝旧排队请求并唤醒等待线程）。
- p21 私有桌面 40/40（`target/p25v3-run-e.json`）：包含原 39 项与新增 `restore_backup_rejected_while_settings_busy`、`queued_old_paste_result_rejected_after_new_request_token`、`existing_settings_window_is_activated_and_routes_shortcut_request` 等。
- `cargo clippy -p runba-launcher-view -p runba-settings-view -p runba-desktop --all-targets --offline --locked -- -D warnings`：通过，0 警告。
- `rustfmt --edition 2024 --check`（本轮改动/新增文件）：通过。
- 真实系统边界未变：仍只用注入内存剪贴板/宿主端口与私有桌面，未触碰真实剪贴板、用户数据、系统设置、注册表或 `target/soak`。

### P25v2 根因与稳定性返工

**`close-plugin-center` 超时实际根因**：不是业务超时不足，而是 GPUI 鼠标事件 `dispatch_event` 使用**上一帧已绘制 `rendered_frame` 的 hitbox**；确认安装成功后确认弹层已从状态清除，但其全屏 occlude 遮罩仍留在上一帧 hitbox 中。p21 验收在 `wait_for` 看到状态清除后立即派发顶栏返回按钮点击，点击被旧遮罩吞掉，窗口因此一直不关闭。复现诊断显示失败时 `center_window=true launcher_window=false visible=false` 且插件中心状态无 job/confirmation/clear/recovery；无任何业务状态阻塞。

修复不是提高 10 秒超时或减少断言，而是：

- 新增 `launcher_view::wait_for_window_frame` 两帧渲染屏障；p21 在打开插件中心/设置窗口、关闭按钮点击前、关闭后启动器重新显示、IPC 重新唤起后均等待真实帧完成，确保 hitbox 与最新状态一致。
- 增加回归检查 `plugin_center_closes_after_modal_dismiss_render_and_launcher_ready`，断言插件中心关闭、启动器窗口存在且可见、帧屏障已通过。
- `host_ui` 改为有界会话队列与原子 `PasteSucceeded` / `PasteFailed` / `Feedback` 更新；`plugins.rs` 用有界（16 任务）单线程剪贴板工作队列串行执行复制/粘贴，最新请求序号在写入/读取前后各核对一次；驱动在隐藏或刚显示时清空队列并取消待粘贴；控制器在任何新输入/IME/快捷键/隐藏/上下文变化时取消 `paste_pending`。
- 回归补充：
  - `host_ui` 单测：会话切换/结束拒绝旧令牌、容量 16 溢出丢最旧保留最新。
  - `plugins.rs` 单测：`release_for_restore` 结束会话、清掉已排队反馈、结束后复制不再投递。
  - `launcher-view` 单测：无待粘贴时迟到成功/失败被拒绝、第二次更旧响应不覆盖新上下文、键入/IME/其他快捷键/Alt+Space 都取消待粘贴并丢弃迟到响应/错误。
  - p21 私有桌面新增：隐藏期间迟到粘贴不应用（`hidden_window_discards_late_paste_context_and_feedback`）、读取期间继续键入不覆盖新输入（`paste_response_after_retyping_does_not_replace_input`）、两次粘贴首次被阻塞时只应用最新文本（`out_of_order_paste_only_applies_latest_response`）。

### 自动化窄测

| 命令 | 结果 |
|---|---|
| `cargo test -p runba-launcher-view --offline --locked --lib --test actions` | **14/14 + 11/11 通过**：新增 host_ui 会话/有界队列、过时粘贴拒绝、重新键入/IME/快捷键/隐藏取消待粘贴；原有编辑/IME/撤销/反馈测试通过 |
| `cargo test -p runba-launcher-view --offline --test controller` | **21/21 通过**（插件 ID 期望同步为 `runba.calculator`） |
| `cargo test -p runba-settings-view --lib --offline --locked` | **15/15 通过**（含快捷键意图队列去重/有界） |
| `cargo test -p runba-desktop --lib --offline --locked action_feedback_helpers_keep_privacy_and_actionable_errors` | **1/1 通过**：空复制/缺设置服务反馈、粘贴原子更新/标签隐私、空与超限反馈、恢复结束旧会话清队列 |
| `cargo clippy -p runba-launcher-view -p runba-settings-view --all-targets --offline --locked -- -D warnings` | 通过，0 警告 |
| `rustfmt --edition 2024 --check`（仅本次改动/新增文件） | 通过 |

P25v3 已通过全目标严格 clippy：`cargo clippy -p runba-launcher-view -p runba-settings-view -p runba-desktop --all-targets --offline --locked -- -D warnings`（此前 `runtime.rs:1912` 的 `let_underscore_future` 已由 P22c 修正，本轮同时完成设置窗口激活和令牌转发接线）。

### 私有桌面端到端验收

命令（连续三次，各自独立报告）：

```powershell
cargo run -p runba-desktop --example p21_acceptance --offline -- --report target/p25v2-three-1.json
cargo run -p runba-desktop --example p21_acceptance --offline -- --report target/p25v2-three-2.json
cargo run -p runba-desktop --example p21_acceptance --offline -- --report target/p25v2-three-3.json
```

结果：**三次连续 PASS（37/37 checks）**，报告 `target/p25v2-three-{1,2,3}.json`。此前单次失败复现证据：`target/p25v-main.log` 与本地重跑在 `close-plugin-center` 阶段 `center_window=true ...` 且无弹层状态；修复后使用真实私有桌面帧屏障连续三次通过。本轮新增/改写的检查均通过：

- `plugin_center_closes_after_modal_dismiss_render_and_launcher_ready`：确认安装弹层关闭后等待真实渲染帧，点击返回按钮关闭插件中心，并等待启动器窗口重新显示且完成帧屏障。
- `hidden_window_discards_late_paste_context_and_feedback`：读取被阻塞时隐藏窗口，释放读取后隐藏期间投递的敏感上下文/反馈被驱动清空，重新显示仍保留原查询且无上下文/反馈。
- `paste_response_after_retyping_does_not_replace_input`：读取被阻塞时真实键入字符，释放后迟到粘贴不覆盖新查询、不弹迟到反馈。
- `out_of_order_paste_only_applies_latest_response`：第一次读取被阻塞时再次 Ctrl+V 并更新剪贴板文本，释放后旧敏感响应被丢弃，仅应用最新文本且读取计数按预期两次。

- `clipboard_not_read_before_explicit_paste`：启动、搜索与菜单操作期间模拟剪贴板读取计数为 0。
- `item_menu_copy_path_writes_host_clipboard_and_feedback`：真实查询 + `Ctrl+K` 菜单“复制路径”→ 模拟系统剪贴板收到真实路径 → 主视图成功反馈“路径已复制”；调用身份为 `runba.launcher/copy-text`。
- `item_menu_copy_plugin_id_writes_plugin_id_and_feedback`：菜单“复制插件 ID”写入 `dev.runba.p21.script` 而非 `dev.runba.p21.script:read`。
- `copy_failure_shows_error_without_claiming_success` / `copy_retry_action_writes_clipboard_and_replaces_error`：注入占用错误时显示“无法复制路径”且不写成功记录；点击反馈“重试”再次调用后端并成功替换为成功反馈。
- `ctrl_v_reads_clipboard_on_user_action_and_protects_secret`：只有真实 `Ctrl+V` 使读取计数 +1；文本上下文 `input` 保留全文，但标签为“剪贴板文本 · 43 字符”，标签/反馈均不含密码或令牌片段；上下文匹配到真实已安装插件命令。
- `ctrl_z_undo_restores_query_without_reading_clipboard` / `paste_feedback_undo_action_restores_previous_query`：键盘撤销与反馈条“撤销”按钮都恢复粘贴前查询、清空上下文且不读取剪贴板。
- `paste_failure_keeps_input_selection_and_offers_retry` / `paste_retry_action_reads_clipboard_again_and_pastes`：读取失败保持查询、选区、光标与组合区不变并显示重试；重试再次读取并成功粘贴。
- `paste_empty_explains_alternative_and_keeps_query`：空剪贴板保留查询并提示拖入文件/图片。
- `item_menu_shortcut_opens_settings_with_target_preselected`：启动器条目菜单“设置独立快捷键…”打开现有设置窗口，页面为 Shortcuts、目标字段为 `custom:1`、焦点在 `ItemShortcut`、提示为 Info。
- `independent_shortcut_saved_and_registered` / `independent_shortcut_hotkey_executes_item`：在设置页保存 `Ctrl+Alt+Shift+F4` 后回读成功，向隐藏宿主窗口投递真实 `WM_HOTKEY` 触发该项并执行自定义命令。
- 插件受控 `clipboard.readText` 仍返回 `unsupported`（`file_context_issued_as_handle_without_path` 等原检查通过），确认主界面替身注入没有放宽插件权限或触碰真实剪贴板。

说明：并发运行的 P22c 基准/其他平台验收会占用 F6–F12 热键，因此 p21 私有桌面验收使用未占用的 `Ctrl+Alt+Shift+F3`（全局）与 `Ctrl+Alt+Shift+F4`（独立）验证同一注册/触发路径。p21 关键点击与重新打开窗口前使用 `wait_for_window_frame` 两帧屏障，保持原业务超时和原有全部断言，并用上述三项过期剪贴板回归验证隐藏、重新键入与响应乱序边界。

## 五、未覆盖、边界与需主控协调事项

1. **真实系统剪贴板与系统输入法**：本轮自动化只用注入内存替身验证主界面读写、失败与重试；Production 的 `NativeClipboard` 真实读写、真实系统剪贴板监听/图片/文件粘贴及真实微软拼音候选窗未在本任务操作（符合任务“测试绝不触及真实系统”）。Test/隔离环境按产品设计仍拒绝真实剪贴板，反馈会明确说明并提供拖入/手动替代。
2. **Ctrl+V 文件/图片**：现有 `ClipboardBackend` 只暴露 `read_text`，无法在不改 `native_services` 的前提下读取剪贴板文件列表或图片；当前提示用户拖入文件/图片。如产品要求 Ctrl+V 直接识别图片/文件，需要后续扩展受控剪贴板读端口（`native_services/clipboard.rs` 与 `plugin-host` 端口），不在本任务允许写入范围。
3. **运行时可选调用点（P22c 释放后）**：
   - 正常路径无需改 `runtime.rs`/`backend.rs`：事件已调用 `PluginIntegration` 对应方法，`Driver::tick` 已排空 UI 更新队列，设置意图已由设置视图轮询消费。若希望避免进程级队列，可在 P22c 后把 `take_host_ui_updates()` 合并进 `runtime.apply_view_updates`；当前实现不依赖该改动。
   - `LauncherRuntime::request_settings_window` 在设置窗口已存在时直接返回、不置前聚焦；此时 `SettingsView` 仍会响应该意图切换页面，但如果启动器显示在设置窗口上方，用户可能需切回设置窗口。后续可在 `runtime.rs` 的 `HostAction::OpenSettings` 处理中激活/聚焦已存在设置窗口。
4. **使用手册同步**：`docs/使用手册.md` 第 276 行仍写“复制路径/复制插件 ID、设置独立快捷键、Ctrl+V 尚未接线”；该文件属 P26d 写入范围，本任务未修改，验收后需由文档负责人同步更新，并注明文件/图片仍靠拖入、真实剪贴板/IME 的实机边界。
5. **既有 P21 文档快捷键示例**：`docs/P21.md` 记录验收示例使用 F11/F8；本任务 p21 示例改为 F3/F4 以避开并发验收占用，如需文档一致可由主控决定是否在 P21.md 补注。

## 六、阻塞

无功能阻塞。P25v3 已获 P22c `result.json` 后修改授权检查点并解决全部四项；严格 clippy（launcher-view/settings-view/desktop 全目标）与私有桌面验收均通过。
