<!-- @author kongweiguang -->

# P25g 真实网格交互闭环：固定项管理与内联别名

2026-12-15 · 依赖 P03 v1 契约、`P25gap` 第 8/11 项与主仓 `c2c3d1c` 基线。

## 核实结论

在 `c2c3d1c` 上核对 `%TEMP%/runba-01a2733c/P25gap/final.txt`：

| 项目 | 原状 | 本次交付 |
|---|---|---|
| 第 8 项 已固定项网格拖排序与“全部”管理缺失 | `launcher-view` 只有外部文件拖入和固定末尾追加；`state.rs` 仅有 `pinned_ids` 追加/移除；“全部”只切换 `expanded_pinned` | 固定格内部拖动重排、键盘重排、“全部”管理栏（排序/别名/快捷键/取消固定），稳定 ID 合并持久化并保留隐藏项 |
| 第 11 项 `Ctrl+K` 菜单缺少设置别名 | 菜单六项无别名动作；别名只能经设置页/后端 `set_alias` | 菜单新增“设置别名…”；启动器内联编辑器就地完成、冲突可恢复、同时写入启动器状态与 P21 设置快照 |

## 实现改动

允许范围内文件：

- `crates/launcher-view/src/model.rs`：新增共享别名归一化与校验（`normalize_alias_input`、`MAX_ALIAS_BYTES`）、`LauncherData.aliases`、`ItemMenuAction::SetAlias`、`LauncherEvent::{SetAlias, ReorderPinned}`。
- `crates/launcher-view/src/controller.rs`：固定项拖动/键盘重排、“全部”管理栏几何与动作、内联别名编辑器状态机、别名命中高亮、菜单与快捷键路由；内联编辑使用独立 `TextField`，不占用主查询缓冲和粘贴令牌。
- `crates/launcher-view/src/view.rs`：固定格内部拖拽与落点高亮、紧凑管理栏、“全部”态点击仅选中、标题下方别名小字与命中染色、360×112 内联别名浮层（含冲突错误与保存/取消）。
- `crates/launcher-view/src/icons.rs`：补充别名动作的 `tag` 线性图标。
- `crates/desktop/src/launcher/state.rs`：别名与设置页同规则校验/冲突保护，原子整组替换支持设置页别名互换，`reorder_pinned_visible` 按稳定 ID 重排并保留隐藏固定项，带别名映射输出 `LauncherData`。
- `crates/desktop/src/launcher/backend.rs`：处理 `SetAlias`/`ReorderPinned`；别名落盘串行同步 `app/launcher.state.v1` 与 `app/settings.v1` 的 `custom.aliases`（保留真实条目的字段并校验回读）；设置页别名应用改为整组替换，避免互换时临时冲突。
- `crates/desktop/examples/p10_acceptance.rs`：私有桌面验收改为真实网格交互场景并保留原有启动/搜索/失败/退出验收；新增固定管理、拖动、键盘重排、内联别名冲突恢复、设置快照校验和重启恢复。
- `crates/launcher-view/tests/grid_manage.rs`：新增 6 项纯状态机回归；`controller.rs`/`actions.rs`/`p09_acceptance.rs` 更新七项菜单场景与断言，未降低原有断言强度。

## 交互与状态规则

### 固定区域排序

- 固定组展开或收起时，固定格均支持鼠标按住拖动到另一固定格：按稳定 ID 移动并发出 `ReorderPinned { ordered_ids }`。
- 键盘：选中固定项后 `Alt+←/→/↑/↓`，以及 `Ctrl/⌘+Shift+←/→/↑/↓`。收起态只允许在当前可见行（列数上限）内移动；展开“全部”后按列数跨行移动。
- 视图本地按稳定 ID 去重并收敛至 24 项；后端 `reorder_pinned_visible` 只重排 `ordered_ids` 占用的槽位，未知/重复 ID 整批拒绝，目录中暂时隐藏的固定 ID 原位保留且不丢失。
- 重排后选中键、当前查询、焦点与待粘贴令牌保持不变。

### “全部”管理视图

- 已固定组即使未满一行也保留右侧“全部”入口，展开后管理栏始终可用，不要求先固定到溢出。
- 管理栏仅针对当前选中固定项：`↑ ↓ ← →`、`别名`、`快捷键`、`取消固定`（以及原“收起”）。按钮使用固定宽度和控制器共享几何，紧凑放在分组头内。
- “全部”展开态点击固定格只选中不启动，回车仍执行当前项，避免管理时误启动应用。
- “快捷键”沿用既有 `ShortcutRequested`/`PluginIntegration::request_shortcut` 接线点，由设置窗口预选条目，不在启动器内重复设置界面。

### `Ctrl+K` 内联别名

- 当前项菜单顺序：打开、复制路径/插件 ID、固定/取消固定、设置别名…、设置独立快捷键…、在文件夹中显示、从最近使用中移除。
- 打开后使用独立单行缓冲与输入法组合区；主查询、当前搜索结果、选中项、上下文和待粘贴令牌不变。`Ctrl+V` 在该编辑器内不读取系统剪贴板，也不触发主查询粘贴请求。
- 规则与 P21 设置页一致：去首尾空白后 1–64 字节、不允许任何空白或控制字符、按 ASCII 小写折叠后对全部条目（包括当前不可见的隐藏条目）唯一。
- 冲突/非法输入时留在编辑器显示错误，保留草稿与旧别名，不发事件；`Ctrl+A`/编辑后可重试成功，`Esc` 或关闭按钮取消恢复，空提交清除别名。
- 提交成功乐观更新本地映射并发 `SetAlias`；后端按同一规则二次校验，失败保留旧别名并回推权威数据与可恢复错误卡。
- 持久化写任务把别名映射合并进 `app/settings.v1` 的 `custom.aliases` 并校验回读，同时写 `app/launcher.state.v1`；设置页加载/保存读取同一份快照。自定义条目的 `user:` 前缀在写入设置时还原为设置条目 ID。
- 设置页保存别名或整组互换时，`apply_settings_aliases` 先整组校验再替换状态并清空/重建搜索引擎别名，避免逐项写入的临时冲突；提交后立即重排当前查询，网格标题下别名行使用暖橙标出查询命中。

## 实测证据

环境：Windows 11，PowerShell 7，项目 Rust 1.100.0；仅窄测与私有桌面，未操作真实桌面/数据/剪贴板，未改系统设置。

| 验证 | 命令 | 结果 |
|---|---|---|
| 视图状态机与回归 | `cargo test -p runba-launcher-view --lib --tests --locked` | 53 项通过（15 库 + 11 actions + 21 controller + 6 grid_manage） |
| 持久状态单测 | `cargo test -p runba-desktop --lib launcher::state::tests --locked` | 5 项通过，覆盖隐藏固定项保留、重复拒绝、别名冲突/清理/互换 |
| 后端网格闭环 | `cargo test -p runba-desktop --lib launcher::backend::tests::grid_reorder_alias_conflict_settings_sync_and_restart --locked` | 1 项通过，覆盖真实夹具重排、冲突错误卡、`settings.v1` 同步、重启恢复、设置别名互换 |
| 既有真实后端链路 | `cargo test -p runba-desktop --lib launcher::backend::tests::real_backend_index_search_persist_launch_failure_rescan --locked` | 1 项通过 |
| P09 原生窗口回归 | `cargo run -p runba-launcher-view --example p09_acceptance --locked -- --report target/p25g-p09.json` | 49/49 通过（七项菜单与原有窗口交互） |
| P10 私有桌面验收 | 构建 `p10_acceptance` 与 `runba` 后执行 `target/debug/examples/p10_acceptance.exe --report target/p25g-p10.json` | 30/30 通过，报告 `target/p25g-p10.json` |

`p10_acceptance` 新增/更新的真实窗口检查包括：`ctrl_k_alias_inline_persists`、`alias_search_returns_real_app`（含别名高亮）、`second_pinned_item_alias_inline`、`pinned_all_view_manage_bar_visible`、`alias_conflict_keeps_old_value_and_editor`、`alias_conflict_recovery_persists`、`pinned_drag_reorder_persists`、`pinned_keyboard_reorder_persists`、`pinned_manage_sort_buttons_persist`、`pinned_manage_shortcut_wiring`、`pinned_manage_click_selects_without_execute`、`pinned_manage_unpin_persists`、`settings_alias_synced_with_settings_page`、`restart_restores_pinned_order_and_alias`、`refresh_removal_keeps_existing_selection`；原有真实进程、懒图标、搜索取消、鼠标定位、菜单避让、启动成功/失败、重开与有序退出检查保留。

## 跨模块接线与限制

- 新事件只增加在 `LauncherEvent`，`runtime.rs` 现有事件转发与 `PluginIntegration::request_shortcut` 已可直接消费，无需改动 `runtime/plugins/cli`；本次未修改这些文件。若后续要消除设置窗口与启动器同时写 `settings.v1` 的竞态，建议由 `runtime/plugins` 归属者把启动器别名写入收敛到 `SettingsService` 的共享操作锁/事务接口。
- 设置页事务读回快照按现有 `initial_snapshot`/分组应用处理；本次直接写 `settings.v1` 会保留其余分组并校验回读，但并发打开设置窗口时仍存在极窄的读改写窗口（成功回读后仍可能被另一未共享锁的事务覆盖），需后续跨模块接线彻底串行化。
- 私有桌面验收只验证真实 GPUI 窗口内的鼠标/键盘事件与内存/隔离存储；未使用真实系统剪贴板、真实 IME 候选窗、真实系统拖放或独立设置窗口人工交互。真实 P23 多屏/缩放/输入法与设置窗口预选接线仍需对应平台验收补充。
- 持久化 IO 失败沿用既有“保存启动器状态失败”可恢复错误卡路径；回滚依赖旧快照未成功写入，未声称磁盘故障下的强事务原子性。
