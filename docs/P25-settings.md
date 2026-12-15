<!-- @author kongweiguang -->

# P25v6 设置与别名并发收敛

本文件记录 P25rx2 第 2 项根因修复、开发者模式只读调试详情，以及第 3 项只读复核结论。

## 一、P25rx2 第 2 项：旧别名快照覆盖设置页新值

### 根因确认

- `LauncherBackend::persist_state_with_settings_aliases` 把主窗口别名整组快照交给持久化任务；设置页 `upsert_alias` / `remove_alias` 在另一线程持操作锁提交新值。
- `SettingsService::persist_launcher_state` 此前用 `merge_aliases_into_settings` **整组替换** `custom.aliases`；旧快照等锁期间设置页已提交新值，放行后旧值覆盖新值。
- 写线程合并命令时还会把较早命令的 `settings_aliases: Some(old)` 保留到较新的普通状态命令上，进一步把旧快照带过设置页权威更新。
- 仅做字段级三方合并仍不足以覆盖“设置页并发删除后，旧快照以基准为空新增同条目”的边界，因此同时引入设置页别名修订号。

### 修复

- `crates/settings-view/src/service.rs`
  - 新增 `AliasSync { base, desired, observed_revision }` 与 `SettingsService::persist_launcher_state_with_alias_sync`；旧 `persist_launcher_state` 保留兼容，从存储的启动器状态推断基准，并以修订号 0 保守保护设置页已修改条目。
  - `SettingsLifecycle` 新增 `alias_revisions`：设置事务成功提交前推进全局版本并记录被改动条目的最近版本；`mutate_section` 与 `apply_full_state` 覆盖设置页别名新增、删除、整组交换、导入与恢复默认。
  - 字段级三方合并：只应用当前值仍等于 `base` 且条目在 `observed_revision` 之后未被设置页改动的变更；设置页并发新值/删除保留，不同条目的主窗口编辑仍合并。合并后同步把启动器状态 JSON 的 `aliases` 对齐到最新设置快照（含 `user:` 自定义条目前缀映射）。
  - 写入仍在操作锁内先写 `settings.v1` 再写 `launcher.state.v1` 并回读；任一失败恢复两键旧原文并返回回滚状态。
- `crates/desktop/src/launcher/backend.rs`
  - `PersistCommand` 携带 `AliasSync` 与 `invalidate_alias_sync`；`set_alias` 捕获编辑前基准、期望快照及设置页别名修订号。
  - 新增 `coalesce_persist_command`：设置页权威状态（`apply_settings_aliases`）清除更早主窗口旧快照；连续主窗口编辑保留最早基准、最新期望与最大观察版本；较新普通状态只推进终态与历史代次。
  - `apply_settings_aliases` 无论本地值是否已一致都排入权威持久化命令，确保清掉队列中待写的旧快照。
  - 隔离回退路径的 `sync_settings_aliases` 复用同一三方合并规则，不再整组替换。

### 覆盖场景

- **阻塞交错**：`upsert_alias("app:x", "settings-new")` 持锁阻塞在宿主回读；旧快照（观察版本 0，尝试把 `app:x` 写为旧值并同时新增 `app:y`）排队。放行后 `app:x` 保持 `settings-new`，`app:y` 合并写入，两者在重新打开服务后仍一致。
- **旧整组入口**：`persist_launcher_state(..., Some(old_aliases))` 不再覆盖设置页新值，并把启动器状态对齐新值。
- **删除**：主窗口正常删除基准匹配条目会同步删除 `settings.v1` 与启动器状态；设置页并发删除期间旧观察版本的添加快照被修订号拦截，不会复活已删除条目。
- **不相关保存/写入合并**：主题保存与主窗口别名写入共用操作锁且字段合并；设置页别名事务阻塞时主窗口不同条目的别名仍能合并。
- **重启**：并发合并后的 `settings.v1` 与 `launcher.state.v1` 在新建服务读取时保持一致。
- **失败回滚**：设置页别名事务宿主应用失败恢复旧设置与宿主状态；启动器持久化遇到重复别名校验失败或损坏 `settings.v1` 时整笔拒绝，设置与启动器状态保持写入前原文。

## 二、开发者模式只读调试详情

- `crates/settings-view/src/service.rs`：`PluginPermissionView` 增加 `runtime` 与只读 `commands: Vec<PluginCommandDebug>`；`list_plugins_inner` 从真实 P11 `get_plugin` 清单读取已声明命令，记录命令 ID、标题、稳定键、模式、接受的上下文与命令权限范围（未单独声明时继承清单权限）。读取失败不阻断权限管理。
- `crates/settings-view/src/view.rs`：插件页仅在开发者模式开启时，在每个插件卡片权限行下方追加只读调试区块，显示运行时、当前生效权限范围及声明命令列表；区块放在权限行之后，不改变已有权限按钮的页面坐标。没有任何授权/撤销/回写按钮。
- `crates/settings-view/src/i18n.rs`：新增中英双语固定文案（调试详情只读、运行时、当前生效权限、已声明命令、空命令、上下文、权限范围），并更新开发者模式说明。
- 权限记录未被修改：`grant_permission` / `revoke_permission` 的 P11 授权与 epoch 逻辑不变；`p21_service` 继续断言开启开发者模式前后 `authorization` epoch 与权限不变。

## 三、P25rx2 第 3 项只读复核结论（未改代码）

按派工要求只报告、不改事件接口且不触碰 `runtime.rs` / 其他文件：

- 当前 `SettingsService::grant_permission` 成功后同样入队 `SettingsHostEffect::PluginPermissionsChanged`。
- `LauncherRuntime::apply_plugin_permissions_changed` 不区分授予或撤销，收到事件后无条件调用 `revoke_explicit_resources_for` 并关闭同插件嵌入/独立面板；因此“授予新运行时权限”会误撤销显式资源句柄并丢失正在使用的面板状态。
- 修复需要后续由运行时/事件接口归属任务拆分事件来源或携带旧/新有效权限差异，仅对权限收窄/撤销清理资源与面板；本轮未修改 `SettingsHostEffect`、`SettingsHostPort` 事件形状或 `runtime.rs`。

## 四、验证证据

- `cargo test -p runba-settings-view --offline --locked`：lib 17/17、input 5/5、`p21_service` 18/18、`session_lifecycle` 9/9 通过。
- `cargo test -p runba-desktop --lib --offline --locked launcher::backend::tests`：10/10 通过（含新增命令合并失效/连续编辑回归、P25g 别名同步与重启回归、索引重载回归）。
- `cargo run -p runba-desktop --example p10_acceptance --offline --locked -- --report target/p25v6-p10-check.json`：私有桌面 30/30 通过（别名冲突恢复、拖拽/键盘重排、设置同步与重启保持）。
- `cargo run -p runba-settings-view --example p21_settings_view_acceptance --offline --locked -- --report target/p25v6-settings-view.json`：私有桌面 32/32 通过（含开发者模式开启、插件权限按钮坐标与调试数据断言）。
- `cargo check -p runba-settings-view --all-targets --offline --locked`、`cargo check -p runba-desktop --lib --example p21_acceptance --offline --locked`：通过。
- `cargo clippy -p runba-settings-view --all-targets --offline --locked -- -D warnings`：通过。
- 格式化：本轮修改文件 `rustfmt --edition 2024 --check --config skip_children=true` 通过。

未覆盖/限制：

- 本任务未改真实系统剪贴板、真实输入法、系统设置、用户数据或 `target/soak`，未提交、推送或发布。
- 私有桌面 `p21_acceptance`（LivePlugins 全链路）在本轮复跑时 `thread 'main' has overflowed its stack` 且未生成报告；并行任务 P25c5 正在修改 `runtime.rs`/`plugins.rs`（11:15–11:20 有写入），同一构建下不透插件接线的 `p10_acceptance` 与纯设置页 `p21_settings_view_acceptance` 均通过，故该项由主控在并行改动合入稳定后重跑确认；本轮没有修改 `runtime.rs` 或其他范围外文件。
- 开发者模式实际截图布局未由本轮重新生成；`p21_settings_view_acceptance` 已在不改变权限行坐标的前提下通过，调试区块位于权限行下方。
- 设置页别名修订号保存在当前服务生命周期内存中；进程重启后从持久化快照重新开始，跨进程只依赖已落盘的一致快照。
- 桌面库严格 clippy（`--lib --example p21_acceptance`）受并行任务 `panel.rs` 的 `too_many_arguments` 告警阻断，非本轮改动；`settings-view` 全目标严格 clippy 通过。

## 五、P25v8：别名交错合并与失败回退

对应 P25rx3 第 2、3 项，仅修改 `desktop/src/launcher/backend.rs`、`settings-view/src/service.rs`、相关测试与本文件，未改 `runtime.rs` 或 `p21_acceptance.rs`。

### 修复

- **统一别名协调器**：`LauncherBackend` 新增主线程与写线程共享的 `AliasRuntimeState`，由 `baseline`（最近设置页/已确认权威别名）、`pending`（按顺序的主窗口未确认编辑）和自定义条目 ID 映射组成；`materialized()` 始终等于基线叠加待确认编辑。
- **设置页 Custom apply 不再覆盖主窗编辑**：`apply_settings_aliases` 更新基线后调用 `apply_settings_baseline`，保留未被新设置修订覆盖的待确认主窗编辑并叠加到基线；已给 `SettingsService` 增加 `alias_changed_after` 供后端丢弃设置页已覆盖的旧编辑。内存、搜索引擎与视图统一经 `set_internal_aliases` 更新。
- **写线程按最新协调器生成快照**：持久化任务每次写前重新读取 `baseline + pending` 的别名与字段合并快照，不再直接采用命令入队时的旧快照或丢弃待确认主窗编辑；成功时把已确认编辑提交到基线，失败时只移除最早失败的待确认编辑并返回 `AliasPersistFinished`。
- **失败回退与最新无关编辑保留**：已失败编辑从内存、搜索引擎与最后视图数据中回退；后续编辑保留在协调器队列并由主线程重新入队重试。`PersistFinished` 错误卡继续保留，但只反映已回退后的权威状态，不把只在内存中的无效别名留在搜索/界面。
- **确定性测试**：测试专用 `PersistTestGate`（`cfg(test)`）阻塞写线程制造固定交错，`test_fail_next_persist` 注入一次性写入失败：
  - `settings_alias_apply_preserves_pending_unrelated_main_edit`：验证设置页候选与主窗另一条编辑同时保留在内存、搜索、`settings.v1`、`launcher.state.v1`。
  - `alias_persist_failure_rolls_back_memory_search_ui_and_keeps_latest_edit`：失败回退旧别名，同时保留并成功落盘后续无关编辑。
  - `corrupt_settings_rolls_back_main_alias_and_keeps_corrupt_raw`：真实损坏 `settings.v1` 时回退内存/搜索/视图并保留损坏原文与错误卡。

### 验证

- `cargo test -p runba-desktop --lib --offline --locked launcher::backend::tests`：**13/13** 通过。
- `cargo test -p runba-settings-view --offline --locked`：lib **17/17**、input **5/5**、`p21_service` **18/18**、`session_lifecycle` **9/9** 通过。
- `cargo clippy -p runba-settings-view --all-targets --offline --locked -- -D warnings`：通过。
- 本轮文件 `rustfmt --edition 2024 --check --config skip_children=true`：通过。

### 限制

- 协调器基线与待确认编辑保存在进程内共享状态；跨进程仍依赖已成功落盘的 `settings.v1` 与 `launcher.state.v1`。
- 桌面库严格 clippy 仍受并行任务 `panel.rs` 的 `too_many_arguments` 告警阻断，非本轮改动；未触碰 `target/soak`、真实数据或系统能力，未提交/推送/发布。

## 六、P25v9：按服务回读确认别名，修复跳过合并却提交基线

对应 P25rx4 第 2 项。

### 根因确认

- 写线程在等待设置操作锁前已固定 `AliasSync { base, desired, observed_revision }`；若期间设置页已提交同条目新值且宿主 apply 尚未回调，服务端 `merge_alias_sync_into_settings` 会在 `current != base` 时跳过该条目，但旧接口仍返回 `Ok(())`。
- 旧写线程仅凭 `Ok` 调用 `commit_attempted`，把未实际写入 `settings.v1` 的主窗值提交到运行时基线，导致内存/搜索显示主窗值而磁盘及重启保持设置页值。

### 修复

- `SettingsService` 新增 `persist_launcher_state_with_alias_sync_confirmed`：三层写入并回读 `settings.v1` 后，返回真实 `custom.aliases` 回读值；兼容入口 `persist_launcher_state_with_alias_sync` 维持旧签名。
- `LauncherBackend` 写线程在 `Ok` 后按服务回读别名校准基线并只移除本轮 attempted 编辑（`confirm_readback`），不再用 `attempted` 的本地目标值直接覆盖基线；服务跳过冲突编辑或并发设置覆盖后，内存/搜索/界面随后收敛到磁盘权威值。
- 隔离回退路径 `sync_settings_aliases` 同样返回真实回读别名，保证无共享设置服务的测试路径行为一致。
- 新增强制交错回归 `skipped_alias_merge_uses_service_readback_baseline_across_restart`：真实 `LivePlugins` + `SettingsService` 持锁阻塞宿主 apply，主窗口对同条目提交编辑并让写线程先固定旧基线快照；放行设置事务后验证内存、搜索、`settings.v1`、`launcher.state.v1` 与重启后的别名均为设置页权威值。

### 验证

- `cargo test -p runba-desktop --lib --offline --locked launcher::backend::tests`：**14/14** 通过（含 `skipped_alias_merge_uses_service_readback_baseline_across_restart` 强制交错回归）。
- `cargo test -p runba-settings-view --offline --locked --lib --test p21_service --test session_lifecycle`：lib 17/17、`p21_service` 18/18、`session_lifecycle` 9/9 通过。
- `cargo clippy -p runba-settings-view --all-targets --offline --locked -- -D warnings`：通过。
- `cargo clippy -p runba-desktop --lib --offline --locked -- -D warnings`：通过。
- 本轮文件 `rustfmt --edition 2024 --check --config skip_children=true`：通过。

### 限制

- 写线程仍在服务操作锁前固定快照，但最终以 `settings.v1` 实际回读校准基线与界面，服务端跳过的编辑不会再被当成已持久化。
- 未运行真实桌面、真实剪贴板/用户数据或 `target/soak`，未提交/推送/发布。
