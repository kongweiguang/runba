<!-- @author kongweiguang -->

# P25match 真实匹配动作记录（含 P25match2 返工）

## 范围与边界

对照 uTools 输入后核心交互与最新 wx 要求：

- **上组「搜索结果」**：按名称、别名、拼音直接命中的对象和命令（应用、插件命令、自定义入口），沿用 P08 契约命中与高亮，由视图按稳定 ID 去重。
- **下组「匹配结果」**：独立于名称命中，按当前查询和活动插件清单 `accepts` 实时计算能处理该输入的已安装命令；末尾始终追加真实的宿主内置动作 **「插件中心搜一搜」**。即使没有安装任何插件，普通文本也有这个主动入口。

本轮（P25match2）写入范围（未修改 `view.rs`、`search`、`adapter` 或共享文档，保留 P25icons2 与他人未提交改动）：

- `crates/launcher-view/src/{controller,model}.rs`
- 测试/验收入口：`crates/launcher-view/tests/{p25match_actions,p25match_keys,controller}.rs`、`examples/p09_acceptance.rs` 中旧方向键断言更新
- `crates/desktop/src/launcher/{backend,state,integration}.rs`（`plugins.rs`/`runtime.rs` 沿用上一轮并保留）
- 本文件。

## 行为与实现

### 1. 四方向键始终二维导航（有结果时）

- `LauncherController::handle_key`：当未修饰（无 Ctrl/Alt/Shift/Platform）的 `up/down/left/right` 且当前 `build_groups()` 非空时，四方向一律调用 `move_selection` 做二维网格导航，**不移动输入光标**；即使光标在末尾或中间、左右方向也由结果网格优先。无结果/等待/空态时仍保留左右移动文本光标。
- 输入框焦点与光标位置保持不变；视图 `on_key_down` 收到消费后只停止传播，不改变焦点，继续键入会按当前光标位置插入并触发 `QueryChanged`/搜索更新。
- 保留例外：
  - Shift+左右仍扩展文本选区（`handle_arrow` 原逻辑）；Home/End 仍只移动光标；Ctrl/Alt 组合沿用原语义；固定项 Alt/Ctrl+Shift 方向键重排保留在更早分支。
  - 输入法组合期间方向键交还 IME（返回未消费）。
  - 品牌菜单/操作菜单/内联别名编辑器打开时方向键只服务菜单或别名输入；插件面板编辑由视图在进入 controller 前提前返回，不受影响。
  - 鼠标悬停/点击/右键逻辑不变。
- `p09_acceptance.rs` 与旧 `tests/controller.rs` 用例已按新决定更新，并新增真实私有桌面键分发验收 `p25match_keys.rs`。

### 2. 临时内置入口不可持久化 + 脏状态恢复清理

- `model::plugin_center_search_action()` 使用稳定 ID `builtin:plugin-center-search`；新增 `is_ephemeral_match_action_id` 统一判断。
- 控制器：
  - 操作菜单对临时入口保持 7 项布局但禁用 **固定到首页 / 设置别名 / 设置独立快捷键**；`activate_item_action`、`open_alias_editor`、`submit_alias_editor`、`toggle_pinned_item`、`toggle_pinned_selected`、Ctrl+D 均直接拒绝，不产生 `PinChanged`/`SetAlias`/`ShortcutRequested` 事件。
  - 载入宿主脏数据时 `normalize_local_pinned` 过滤已固定/最近中的临时入口与对应别名，保留正常条目。
- 后端：
  - `PinChanged` 收到临时入口事件时忽略并回推权威数据，不写入 `catalog` 或 `pinned_ids`；`set_alias`/`replace_aliases_checked`/`set_pinned` 拒绝临时入口；`ShortcutRequested` 不转发；设置页别名同步过滤临时 ID。
  - `state::LauncherPersistedState::sanitized()` 清理旧脏状态中的临时入口 fixed/recent/history/alias；`record_launch`、`apply_to_engine` 等防御性忽略。
  - 启动初始化（在读取启动器状态与初始化 SettingsService 之前）新增 `purge_ephemeral_persisted_state`：清理 `launcher.state.v1` 的脏条目，并清理 `settings.v1` 中临时入口的 `custom.aliases` 与 `shortcut.item_shortcuts` 后回写，保证旧版本脏数据恢复、重启和设置页都干净。

### 3. 即时命令与下组关系（编码助手 SGVsbG8= 失败修复）

- 根因：`SearchFinished` 先回填下组动作并把首个下组动作自动选中；随后 `InstantFinished` 带来即时结果行，`set_search_outcome` 的迟到保持逻辑仍保留已存在的下组选中键，导致截图选中「打开计算稿纸」而非「即时结果」，回车执行了错误条目。
- 修复：`set_search_outcome` 检测到新的/变化的 `instant` 且 `!user_navigated` 时，将 `instant:instant` 提升为首选；用户已主动导航（方向键/鼠标/下组选择）后迟到即时结果不得抢走选中。同一即时结果重复回填不重复抢选。
- 下组仍排除 `mode=instant` 命令（由即时结果行承担），继续按活动插件 `accepts` 元数据匹配；`start_execute`/`ExecuteInstant` 只执行用户选中的条目。即时计算仍只走既有 `start_instant` 受控通道（仅清单 `instant` 且 `accepts` 适配的命令接收输入），匹配计算本身不向普通插件广播或传文本。
- 后端新增隔离测试确认：`SGVsbG8=` 查询只走受控即时通道，下组普通动作未执行；只有收到 `ExecuteInstant` 才调用 `execute_instant` 并记录对应历史，不误走普通动作或插件中心入口。

## 实测证据

环境：Windows 11，PowerShell 7.x，Rust `1.100.0`，全部 `--locked --offline`；隔离临时目录/内存替身；私有桌面仅使用新建 `RunbaP25Match-*` 并运行完自动关闭；未触碰用户真实桌面、系统剪贴板、用户数据、系统设置、追踪或 `dist`。

| 命令 | 结果 |
|---|---|
| `cargo test --locked --offline -p runba-launcher-view --lib --tests` | 全部通过（lib 23、actions 12、controller 21、grid 6、p25_glass 1、context 2、p25match_actions 7、p25match_keys 1） |
| `cargo test --locked --offline -p runba-launcher-view --test p25match_keys -- --nocapture` | 1 passed + 1 ignored 子入口：真实私有桌面 GPUI 窗口经 `dispatch_keystroke` 验证方向键/光标/焦点续输/Enter 即时结果 |
| `cargo run --locked --offline -p runba-launcher-view --example p09_acceptance -- --report target/p25match2-p09.json` | PASS 52/52，含 `plain_arrows_navigate_results_and_preserve_caret`、`typing_after_arrow_navigation_updates_query` |
| `cargo test --locked --offline -p runba-desktop --lib launcher::backend::tests` | 22 passed（含新增脏状态清理、即时/下组隔离、既有匹配/禁用/迟到等） |
| `cargo test --locked --offline -p runba-desktop --lib launcher::state::tests` | 7 passed（临时入口清理与拒绝） |
| `cargo test --locked --offline -p runba-desktop --lib launcher::integration::tests` | 2 passed（`SGVsbG8=` 文本与 `0.1 + 0.2` 表达式 accepts 校验） |
| `cargo test --locked --offline -p runba-desktop --lib launcher::plugins::action_tests::real_installed_plugin_exposes_metadata_and_adapts_selected_text` | 1 passed（真实 `.runba` 包安装/禁用/选中上下文） |
| `cargo clippy --locked --offline -p runba-desktop --lib --tests --no-deps -- -D warnings` | 通过 |
| `cargo clippy --locked --offline -p runba-launcher-view --lib --tests --no-deps -- -D warnings` | 通过 |
| `rustfmt --edition 2024 --check`（本次改动文件） | 通过 |

新增/更新回归重点：

1. `plain_arrows_navigate_without_moving_caret_and_preserve_editing_exceptions`：光标末尾/中间左右上下均导航且光标不变；Home/End、Shift 选区、Ctrl 组合、IME 组合、菜单、内联别名编辑器各自行为保留；方向键后续输入更新查询。
2. `late_instant_result_is_promoted_only_without_user_navigation`：下组先到、即时结果后到时未导航则提升并回车发 `ExecuteInstant`；用户已选下组动作后迟到即时结果不抢选，回车执行普通动作。
3. `p25match_keys.rs`：真实私有桌面窗口内 `dispatch_keystroke` 验证 `k`/`xk` 输入、末尾与中间光标四方向导航、Home/Shift/End、焦点续输，以及 `SGVsbG8=` 下组+迟到即时结果按 Enter 发 `ExecuteInstant`，再到 `wx` 跨组二维移动；未使用真实用户桌面。
4. `temporary_center_action_rejects_persistence_actions_and_cleans_dirty_data`：菜单固定/别名/快捷键禁用，Ctrl+D 与别名编辑拒绝，脏固定/最近/别名在控制器载入即清理。
5. `dirty_ephemeral_state_is_cleaned_on_startup_and_direct_events_are_rejected`：预置脏 `launcher.state.v1` 与 `settings.v1`（别名+独立快捷键），启动后内存、磁盘与设置快照均只保留正常条目；伪造 Pin/SetAlias/Shortcut 事件不污染目录或持久化。
6. `instant_result_and_lower_actions_stay_separate_until_selected`：即时通道、普通动作通道、插件中心入口隔离；即时执行后才记录历史。
7. `p09_acceptance` 将旧“方向键先移动光标”断言改为未修饰方向键始终导航并保留光标/焦点，新增续输检查。

## 未覆盖与并行边界

- 未触碰 `dist`、正式安装包和真实系统设置，因此未重跑 `tests/release/windows/run.ps1` 的整机成品流程（其中编码助手 `07-plugin-code-helper-instant.png` 对应场景）；本轮用真实私有桌面 GPUI 键分发、后端即时/下组隔离和真实 P11 插件包元数据回归覆盖同类路径，需主控在最终成品包上复跑编码助手 `SGVsbG8=` 回车与截图。
- 未编辑 `view.rs`：方向键、焦点与光标行为在控制器内完成，视图既有 `on_key_down` 已转发未修饰方向键且不改变焦点；插件面板编辑由视图提前返回的既有守卫保留。
- P25rank 搜索排序/去重、P25glass 外观/拖动状态、P25center 居中仍归各自任务；本轮未改其文件。既有 P25 成品脚本中“零插件无匹配结果组”的旧预期仍需主控更新。
