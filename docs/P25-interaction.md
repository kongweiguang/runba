<!-- @author kongweiguang -->

# P25j 交互桥：脚本窗口动作、NSH/脚本命令调用与主线程调度

2026-12-15 · P25j/P25j2/P25j3 · 基线 `d339787` / 契约 `P03v1` · 依据 `P25rx` 第 5B 项、`P25rx2` 第 1、6 项与 `P25rx4` 第 3 项。

本文记录 P25j 接通脚本 `window.hide`/`window.detach` 与 NSH、脚本 `command.invoke` 的实现、权限和生命周期闭环、P25j2 对声明动作自调用授权冲突与面板重建丢调用链的修复、P25j3 对关闭面板误删其他存活面板祖先链的修复、验证证据及限制。P25p 的 NSH `PanelAction`、分离窗口与 P25c4/P25c5 的粘贴交接队列均保留，未改变公开 v1 协议或 SDK 类型。

## 一、实现范围与文件

| 文件 | 变更 |
|---|---|
| `crates/desktop/src/launcher/native_services/interaction.rs` | 新增 P25j 有界交互调度队列、来源绑定/调用链/取消令牌、受理与完成分离、超时与取消；`NativeInteraction` 窗口/命令回调改走队列，未注入队列时仍明确拒绝 |
| `crates/desktop/src/launcher/native_services/mod.rs` | `bindings_with_dispatch` 按环境构造绑定：Test 保持 OS 能力全部拒绝（仅开放进程内窗口/命令队列），Development/Production 装配真实系统适配器 |
| `crates/desktop/src/launcher/plugins.rs` | `LivePlugins` 持有并注入共享队列；来源实例/epoch/权限复核、目标命令校验与后台执行、脚本/声明动作来源跟踪、取消与关闭收尾；保留 P25c4 粘贴队列接线 |
| `crates/desktop/src/launcher/panel.rs` | 面板保存从 `command.invoke` 继承的调用链，重试/重建期间不清除，最终停止时清理 |
| `crates/desktop/src/launcher/runtime.rs` | 主线程非阻塞排空交互请求；脚本窗口动作按来源插件真实窗口执行；`command.invoke` 路由到后台目标脚本或主线程打开真实 NSH 面板；面板分离完成回执、撤权/停用/退出取消；P25j2 在重试/独立面板强制重建前取回旧链、移除旧实例键并绑定新实例 |
| `crates/desktop/src/launcher/native_services/interaction.rs` | 交互队列、来源绑定/调用链/取消；P25j2 增加实例链快照/取回移除 API，支撑重试重建迁移 |
| `crates/desktop/src/launcher/native_services/interaction_tests.rs` | 单独交互回归：队列状态机、超时/取消/循环防护、声明动作自调用真实插件权限/递归/深度/失效、实例链迁移、真实脚本与 NSH 插件来源/权限/目标执行/撤权 |
| `crates/desktop/tests/p25_interaction_desktop.rs` | Windows 私有桌面真实 `LauncherRuntime` 验收：真实 GPUI 窗口隐藏、脚本目标、NSH 目标面板、声明动作自调用探针、面板错误重试与强制分离重建后的祖先冲突与退出回收 |
| `docs/P25-interaction.md` | 本说明 |

## 二、线程模型与“受理 / 完成”语义

- **后台线程**（脚本宿主调用线程 / NSH HostChannel 线程）只调用 `NativeInteraction`，把请求写入队列并在自己的线程上有界等待最终回执；**GPUI 主线程不被等待**。
- **GPUI 主线程**在 `LauncherRuntime::tick` 中调用非阻塞的 `take_requests`，校验来源与目标后调用 `InteractionRequest::accept` 标记“受理”，随即返回；窗口动作立即落地，目标脚本命令投递到共享阻塞池，目标 NSH 面板进入现有待打开面板路径。只有真实操作或目标命令/面板完成（或明确失败）后才调用 `AcceptedInteraction::complete` 回传“完成”。
- 统计明确区分 `accepted` 与 `completed`（另有 `rejected`/`cancelled`/`timed_out`）；仅入队或仅受理不会让调用方认为已完成。回归测试在 `accept` 后断言后台线程仍在等待，`complete` 后才返回成功。
- 等待有界：默认 8 秒（`DEFAULT_INTERACTION_TIMEOUT`），队列最多 16 个待处理请求、同一来源实例最多 4 个未完成请求；超时或取消会标记取消并唤醒等待线程，主线程之后即使再取到该请求也不会执行副作用。
- 主线程从不反向等待后台命令完成；`command.invoke` 的脚本目标在 `spawn_blocking` 执行，完成回调只唤醒原等待线程，不占 GPUI 主线程。

## 三、权限、来源实例、epoch 与目标校验

权限初检完全由 `HostServiceStack` 完成，队列不复制、不绕过授权规则；主线程执行前只做实时二次防护，防止等待期间生命周期变化：

1. **来源上下文**：插件当前 Active，`snapshot.effective`，`plugin_version == context.plugin_version`，描述符版本/epoch 与最新快照一致；来源命令仍在清单中，命令级 `permissions` 收窄与实时 `manager.has_permission` 都包含本次所需权限（`window` 或 `command.invoke:<目标>`）；数据目录与 P11 记录一致。
   - **P25j2 声明动作自调用**：仅当来源绑定为 `DeclaredAction` 且目标插件等于来源插件、目标命令不同于原始动作命令时，跳过“生效授权必须包含 `command.invoke:<自身>`”这一条权限字符串检查（契约禁止清单声明该自身权限，主服务栈按原始动作批次单独授权）；Active/版本/epoch/来源绑定、同命令递归拒绝、最大深度、目标命令存在与空上下文校验全部保留。跨插件目标、普通宿主 `command.invoke`、脚本/NSH 来源自身调用继续要求对应 `command.invoke:<目标>` 权限，绝不放宽。
2. **来源绑定**（`InteractionSourceBinding`）：
   - 脚本宿主调用：桌面包装处理器 `TrackedHostCalls` 为每次同步 `host.call` 登记活动来源令牌（插件/版本/命令/请求/实例/代次），`NativeInteraction` 在 TLS 标记中携带令牌；主线程核对令牌仍活动且字段完全匹配。包装器同时登记当前请求的取消令牌，查询取消/超时在等待期间也会立即取消排队项。
   - 声明式动作自调用：`execute_declared_actions` 期间以 TLS 标记原始插件/版本/命令/epoch；仅自身插件目标走单独策略，允许调用不同命令，拒绝同命令自递归，并继续计入最大深度。
   - NSH 实例：要求描述符运行时为 `nsh`，`NshRuntime::instance_token` 的插件/实例/请求/代次/授权 epoch 与上下文和最新快照完全一致，实例状态仍为 `Active`/`Hidden`，且冻结请求的命令与上下文一致。
3. **epoch/停止撤权**：脚本与声明式动作要求 `context.generation == snapshot.epoch`；NSH 要求 `token.epoch == snapshot.epoch`。禁用、更新、卸载、撤权、关闭面板或退出时调用 `cancel_for_plugin`/`cancel_all`/队列 `reopen` 与引擎停止顺序收敛；主线程二次校验失败会直接回绝等待中的请求，不会迟到执行目标。
4. **真实目标**：`validate_invoked_command` 重新解析目标 Active 描述符与命令存在性，并拒绝缺失目标/命令（`not-found`）。当前契约 `command.invoke` 没有上下文参数，目标统一以空上下文受理；目标命令必须在清单中接受 `empty`，否则返回 `invalid-request`，不会误发给只处理文本/文件的命令。
5. **循环调用与递归防护**：
   - 每次调用携带线程本地调用链（脚本执行包装器安装并恢复）；无链时读取 `command.invoke` 打开的 NSH 实例绑定链，最后回退到来源插件自身。
   - 普通 `command.invoke` 禁止指向自身（主服务栈已拒绝，队列再次防御）；目标插件已出现在调用链时返回 `conflict`；深度达到 4 层返回 `resource-limit`。
   - 声明式动作自调用单独允许“指向自身但命令不同”，仍压入插件并计入深度；同命令自递归立即拒绝。
   - `command.invoke` 打开的 NSH 面板创建成功后把调用链绑定到新实例 ID，面板后续宿主调用延续同一防护；面板关闭/释放/撤权/退出时清理。
   - **P25j2 面板重建继承**：`PanelHost` 保存继承链；重试前从旧实例键取回并移除旧链，重试失败保留在面板上等待下次重试，成功后绑定新实例 ID；错误态强制分离重建同样从旧面板快照取链、绑定新独立窗口实例并移除旧键。旧实例 ID 不再滞留链记录，新实例继续对祖先插件返回 `conflict`。
   - **P25j3 关闭单面板不误删祖先链**：`cancel_for_plugin` 只移除末尾等于被关闭插件 ID 的链（被关闭面板自身实例），保留其他仍存活面板以该插件为祖先的链；关闭 A 独立面板后，仍存活的 B 嵌入面板继续保留 `[..., A, B]`，B 调用 A 仍返回 `conflict`。取消等待请求行为不变。另提供 `revoke_instance_chains_for_plugin` 供禁用/卸载/撤权生命周期全量清理包含该插件的链；`runtime/plugins` 不在 P25j3 可写范围，需由主控接线到真正撤权/禁用/卸载路径（见限制）。
6. **取消与超时**：
   - 来源脚本取消令牌在等待中被取消时，等待循环每 25ms 检查并以 `unavailable` 唤醒等待者、撤销未受理项；已受理项也会取消目标令牌。
   - 主线程超时后请求不会被取走；已受理但目标未完成时超时返回 `timeout`，目标脚本 `CancelToken` 取消并触发脚本运行时的 10ms 控制轮询回收工作进程。
   - 目标脚本命令内部仍受 P12 15 秒请求上限约束；队列 8 秒超时会先取消外层等待并取消目标令牌，避免无界悬挂。

## 四、目标执行路由

- **窗口动作**（脚本 `window.hide`/`window.detach`）：
  - 按来源 `context.plugin_id` 查找真实面板（嵌入或独立）。NSH 来源额外要求面板 `PanelHost::instance_id()` 与上下文实例一致。
  - `hide`：嵌入面板或无面板的脚本命令隐藏启动器窗口；独立面板仅最小化自己的窗口，不隐藏其他宿主窗口。隐藏结果异步/同步返回后回传完成。
  - `detach`：独立面板已分离时激活窗口并返回成功；嵌入面板要求当前可安全原位转移（无错误/IME 组合），完成真实分离后回传成功，失败保留原面板并回传 `unavailable`；来源插件没有可分离窗口时返回明确 `not-found`，不再返回“未接线” `unsupported`。
- **`command.invoke`**：
  - 目标为 NSH `view` 命令：主线程构造空上下文请求进入现有待打开面板路径（保留 P25p 的面板创建、错误页与分离能力），面板实例创建成功/失败后回传完成；打开失败不会伪装成功。
  - 目标为脚本/action/NSH instant：校验目标后调用 `dispatch_invoked_command`，在共享阻塞池通过 `DesktopHostCalls` 包装执行真实命令；来源跟踪、调用链、声明动作守卫与取消令牌全部沿用；目标返回错误/取消时映射为稳定错误码回传。
- **NSH 窗口动作**：P25p 已通过 `NshRuntime::take_panel_actions` 消费 `Hide`/`Detach`；本任务未改其路径，仅保持其与新的命令调用/关闭回收协同。

## 五、环境隔离与兼容

- `StorageEnvironment::Test` 仍拒绝剪贴板、文件选择、网络、确认框、通知、浏览器和真实系统对话框；只有通过 `bindings_with_dispatch(Test, ...)` 接入进程内窗口/命令队列，且每次调用仍由 `HostServiceStack` 按清单与测试授权逐次核验。无权限插件在测试模式仍返回 `permission-denied`，不会进入队列。
- `bindings(Test)` 默认构造保持与 P17k 相同的全拒绝绑定；未注入队列的 `NativeInteraction` 对窗口/命令仍返回 `unsupported`。
- P25c4 粘贴交接队列字段、初始化和 `shutdown`/`release_for_restore` 收尾保留；P25p 的 NSH PanelAction、失焦抑制、分离窗口与错误页动作保留且通过既有私有桌面验收。

## 六、验证记录

环境：Windows 11 x64，PowerShell 7，Rust 项目工具链 1.100.0，所有测试使用系统临时隔离目录/私有桌面 RunbaP25j-*；未操作真实桌面、真实剪贴板、用户数据、网络或系统配置，未碰 `target/soak` 与相关长测进程。

| 命令 | 结果 |
|---|---|
| `cargo test -p runba-desktop --lib launcher::native_services::interaction_tests --locked --offline -- --nocapture` | 13/13 通过：既有 12 项加 P25j3 关闭单面板保留其他存活祖先链、取消请求不回退、显式撤权全量清链与循环冲突回归 |
| `cargo test -p runba-desktop --lib --locked --offline -- --test-threads=1` | 181/181 通过（含并行任务新增测试与本轮 P25j3 回归） |
| `cargo test -p runba-desktop --test p25_interaction_desktop private_desktop_script_and_nsh_command_invoke --locked --offline` | 私有桌面 1/1 通过：P25j2 场景外新增双面板回归：A 独立面板调起 B 嵌入面板，关闭 A 后 B 仍存活且再次调用祖先 A 返回 conflict，不执行 A；退出后全部 NSH 实例回收 |
| `cargo test -p runba-desktop --test p25c5_paste_handoff_desktop --locked --offline` | 1 passed / 1 ignored：P25c5 粘贴安全交接私有桌面回归通过，P25j2 未回退粘贴队列 |
| `cargo build -p runba-desktop --example p17_acceptance --locked --offline` 后 `target/debug/examples/p17_acceptance.exe --report target/p25j2-p17.json` | 私有桌面 PASS 37/37（P25p/P17 全量窗口、面板、撤权、粘贴回调与退出回归通过） |
| `cargo clippy -p runba-desktop --lib --tests --locked --offline -- -D warnings -A clippy::too_many_arguments` | 通过；仅豁免不属于本任务范围的既有 `panel.rs::mark_unavailable` 参数数量告警（P25c5 已消除 `auto_paste.rs` 测试类型复杂度）。严格全量 clippy 仍会报该既有参数数量问题 |
| `rustfmt --edition 2024 --check --config skip_children=true`（本任务文件） | 通过 |

## 七、限制与待后续事项

- `command.invoke` 当前契约只有目标插件/命令、没有上下文参数，因此目标统一收到空上下文且必须声明接受 `empty`；带文本/文件上下文的跨插件调用需后续协议演进，不在本任务私改契约。
- 声明动作自调用真实脚本产出目前受 P03 清单/脚本运行时边界约束，公开清单不能声明 `command.invoke:<自身>` 权限且脚本结果 `declared_actions` 生成路径不在本轮范围；桌面层已按主服务栈的声明动作批次语义修复授权并补 Test 环境真实插件探针与队列端到端回归，后续若脚本运行时开放动作结果无需再改本处校验。
- 面板调用链仅在通过 `command.invoke` 打开时绑定；用户直接打开的面板没有祖先链，重试保持空链。重试/强制重建迁移覆盖错误页重试与确认强制分离，跨平台窗口/IME 差异仍按 P23/P25 实机范围。
- **P25j3 跨文件缺口**：`runtime/plugins` 本轮不可写；`cancel_for_plugin` 已按“被关闭面板自身链末项等于插件 ID”保留其他存活面板祖先链，但禁用/卸载/撤权路径需后续由主控在 `runtime/plugins` 接入 `revoke_instance_chains_for_plugin(plugin_id)`，才能在插件真正撤权后移除其他面板中已失效祖先的链记录。当前未接入时，撤权 A 仍会走现有取消请求路径并因目标不再 Active/权限拒绝而阻止 B 调用 A，B 的旧祖先链仅在 B 关闭/退出时回收。
- 队列等待上限 8 秒；需要更长耗时或显式用户取消 UI 的目标命令应走各自的进度/取消机制，而不是放大主线程交互等待。
- 纯脚本插件没有自身面板：`window.hide` 隐藏当前启动器窗口，`window.detach` 返回 `not-found`；嵌入式面板真实分离由 NSH PanelAction/面板顶栏路径覆盖，本次只在脚本队列侧保留“有面板才执行”的约束。
- 仅 Windows 私有桌面完成真实 GPUI 窗口验证；macOS/Linux X11/Wayland 的焦点、窗口隐藏/最小化与分离行为需 P23/P25 对应实机复核。
- P25p 已记录的系统原生 `rfd` 对话框失焦抑制、原生文件选择器模态计数仍不在本次写入范围，未补实现。
- `command.invoke` 目标脚本错误文案沿用目标返回消息（无用户正文），不新增持久化日志；诊断仍以宿主脱敏日志为准。
