<!-- @author kongweiguang -->

# Runba 宿主安装桥与可复用宿主引擎（P14h）

2026-12-14 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P11 插件包及管理](P11.md) · [P12 脚本运行时](P12.md) · [P13 NSH 运行时](P13.md) · [SDK 开发入口](../sdk/README.md)

本文记录在主仓新增 `crates/plugin-host/`（库 `runba-plugin-host`、二进制 `runba-plugin-host`）落地的 P14 宿主安装桥与桌面可复用宿主引擎。前置为已验收的 P11–P13（`c900671`）与 SDK 的宿主桥契约。**本轮只写 `crates/plugin-host/` 与本文件**；根 `Cargo.toml` / `Cargo.lock` 由 Pi A 集成，未修改其他 crate、SDK、设计资源或参考项目，未提交、推送、发布、联网、提权或转派。

## 一、交付物与状态

```text
crates/plugin-host/
├─ Cargo.toml                         库 runba-plugin-host + 二进制 runba-plugin-host
├─ src/lib.rs                         公开导出与边界说明
├─ src/error.rs                       PluginHostError 与单行清洗
├─ src/isolated.rs                    系统临时隔离根校验与排他文件锁 IsolatedRoot/IsolationLock
├─ src/engine.rs                      PluginHostEngine、组合生命周期、命令路由、清理
├─ src/bridge.rs                      plugin-bridge NDJSON 协议与 serve_bridge
├─ src/bin/runba-plugin-host.rs       CLI 宿主桥进程入口
├─ tests/common/mod.rs                临时根、真实 ZIP 夹具、宿主桥子进程与 worker 定位
├─ tests/host_engine.rs               隔离根/锁、预检确认、失败回滚、P12/P13 路由与换代
├─ tests/bridge_protocol.rs           真实二进制 NDJSON、错误、关闭清理与并发写互斥
└─ tools/isolated_verify.ps1          根清单未接入时的临时工作区 --locked 验证脚本
```

**不重复造管理器**：`PluginHostEngine` 直接持有一个真实 P11 `PluginManager`、一个 P12 `ScriptRuntime` 和一个 P13 `NshRuntime`。预检、令牌、确认复核、权限差异与记录、旁路解包、原子切换、首次激活健康确认、失败回滚、授权代次水位、禁用/卸载/数据保留全部走 `runba-plugin-manager`；本 crate 不读写 `registry.json`、不自行解包 `.runba`、不实现第二份权限或安装规则。

## 二、隔离根与并发写入拒绝

`src/isolated.rs` 对宿主桥入口执行严格校验：

1. 路径必须非空、绝对、不含 `..`，且不能是符号链接或普通文件；隔离根必须是系统临时目录（`std::env::temp_dir()`）严格下级目录，临时目录根本身拒绝。
2. 校验最近存在祖先的 canonical 真实路径仍位于系统临时目录内后再创建缺失层级，创建后再次 canonicalize 确认真实路径在临时目录内，最后返回调用方传入的普通绝对路径（不返回 Windows `\\?\` 前缀，保证 CLI 与桌面回执路径词缀校验一致）。
3. 通过 `StoragePaths::under_root(StorageEnvironment::Test, root)` 构造 `<root>/runba-test/{config,data,cache,logs}`，禁止触碰正式用户目录。
4. 打开引擎时在 `<root>/.runba-plugin-host.lock`（桌面显式存储入口在 `<data_dir>/.runba-plugin-host.lock`）用 `std::fs::File::try_lock` 非阻塞取得排他文件锁；第二个进程或同进程第二引擎立即返回 `isolated-root-busy`，不排队等待、不覆盖注册表。锁随文件句柄释放，崩溃后不会永久阻塞；锁文件保留稳定 inode，避免删除/重建间的竞态。
5. 同一引擎内 `preflight` / `confirm` / `stop_plugin` 共用非阻塞安装锁，重叠写入立即返回 `concurrent-write`；NDJSON 循环本身也按 stdin 顺序串行处理请求。

`tests/host_engine.rs` 与 `tests/bridge_protocol.rs` 覆盖相对路径、非临时路径、临时目录根本身、普通文件占位、含 `..` 路径、已有引擎时第二实例/第二桥进程拒绝、释放后重新打开、EOF 关闭释放锁。

## 三、宿主引擎与 P12/P13 生命周期组合

### 3.1 打开顺序与接线

`PluginHostEngine` 打开流程（`open_isolated` / `open_isolated_with_config` / `open_with_storage_paths`）：

1. 取得根目录排他锁与 `StoragePaths`（隔离入口固定 `Test` 环境；桌面显式存储入口接受调用方 `StoragePaths`）。
2. 构造 P12 `ScriptRuntime`；`worker_program` 优先显式配置，其次环境变量 `RUNBA_SCRIPT_WORKER`，否则在宿主可执行文件祖先目录定位 `runba-script-worker` sidecar（找不到时交 P12 按自身路径规则报错）。不修改 P12 的进程隔离、权限或 IPC 实现。
3. 构造 P13 `NshLifecycle`（先不挂运行时）与内部 `CompositeLifecycle { script, nsh }`，将组合生命周期注入 `PluginManager::open(paths, manager_config, composite)`。`manager.host_version` 会同步到 NSH 配置，避免 P11/P13 版本判断分歧。
4. 构造 P13 `NshRuntime::new(Arc::new(manager.clone()), host_services, nsh_config)`：授权端口直接使用同一个 P11 `PluginManager`（`AuthorizationOracle` 实现），每次 `host.call` 读取最新快照与 epoch，不缓存权限。默认 `host_services` 为 P13 `LocalHostServices`（仅隔离 storage/settings，其余敏感能力 unsupported）；桌面可注入自己的 `HostServices`。
5. `nsh_lifecycle.attach(nsh.clone())` 后返回引擎。

### 3.2 组合分派规则

| 回调 | 行为 |
|---|---|
| `check_health(RuntimeDescriptor)` | `action` / `script`：只调用 P12（action 校验清单、script 真实启动 QuickJS 工作进程加载入口并确认 `runbaMain`、失败撤销代次）；`nsh`：先调用 P13 `NshLifecycle::check_health` 做描述符/入口 JS 静态校验，再调用 P12；有 instant 命令时探测真实 `instantEntry`，仅 view 命令时只登记授权代次。任一侧失败即返回 `LifecycleError`，由 P11 进入 `ActivationFailed` 停止与回滚。 |
| `stop_instance(id, reason)` | 两侧都执行 `ScriptRuntime::stop_instance` 与 `NshLifecycle::stop_instance`（最终 `NshRuntime::stop_plugin`）；即使一侧失败也继续停止另一侧，最后合并单行原因返回。P11 在禁用、更新、卸载、撤权、失败、手动停止与退出时都会触发，旧代次由 P12 撤销表与 P13 实例闸门拒绝。 |
| `commands_changed(commands)` | 转发给 P12/P13 当前空实现，保留生命周期端口语义。 |

### 3.3 命令路由、授权代次与执行

`PluginHostEngine::route_command` 每次调用都从 P11 重新 `resolve_plugin_runtime` 获取当前 Active 描述符，因此 `generation` 始终绑定最新 `authorization.epoch`：

| 运行时 / 命令模式 | 路由目标 | 说明 |
|---|---|---|
| `action`（action 模式） | P12 `ScriptRuntime::execute` | 返回合法 v1 `Response`（`output.kind=none`）与 `declared_actions`；不启动工作进程、不自动打开 URL 或写剪贴板。 |
| `script`（instant/action） | P12 `ScriptRuntime::execute` | 使用 `entry_path` 真实 QuickJS 工作进程；调用方提供 `HostCallHandler`（默认示例 `DenyHostCalls`）。 |
| `nsh` + `instant` | P12 `ScriptRuntime::execute` | 使用 `instant_entry_path`，不加载 view 入口；view 命令交给 P13。 |
| `nsh` + `view` | P13 `NshRuntime::open_instance` | 创建实例级 `HostChannel` 会话（`host.params` 含 request/instance/generation 与冻结上下文），返回 `NshSession`；授权查询使用同一 P11 管理器当前快照与 epoch。 |

`build_v1_request` 固定 `generation = descriptor.authorization.epoch`，调用方不能覆盖跨代次；`requestId` / `instanceId` 未提供时由进程内 UUID 形状生成器生成，并经 `validate_request` 校验。旧描述符在 P11 停止/回滚/禁用/卸载重装换代后，P12 返回 `stale-generation`，P13 拒绝旧实例回调与旧代次 `open_instance`。

桌面直接复用点：`manager()` 暴露完整 P11 管理/权限/市场安装接口；`script_runtime()` / `nsh_runtime()` 暴露 P12/P13 原生接口；`lifecycle()` 返回注入 P11 的组合端口；`open_with_storage_paths(paths, config)` 让插件中心正式安装/开发/便携目录走同一个引擎与组合生命周期，而不是另造安装器。CLI 宿主桥永远只走 `open_isolated*`，不会经过正式路径入口。

### 3.4 退出清理

`PluginHostEngine::shutdown()` 是幂等且缓存的（Drop 兜底）：

- 调用 `PluginManager::stop_all(StopReason::HostShutdown)`，通过组合生命周期停止全部活动/失败插件的 P12 工作进程与 P13 实例；
- 再次调用 `NshRuntime::stop_all(HostShutdown)` 与 `ScriptRuntime::shutdown()` 清理可能残留的子进程；
- 返回 `HostCleanupReport { stopped, failures }`；不删除隔离根内已安装插件目录（留给 CLI/调用方按回执检查与清理），锁文件保留稳定 inode，文件句柄释放后解锁。

## 四、宿主桥 NDJSON 契约（`plugin-bridge`）

启动方式与 `sdk/README.md` 一致：

```text
runba-plugin-host.exe plugin-bridge --isolated-root <系统临时目录绝对路径>
```

也支持 `--isolated-root=<root>` 或未传参数时读取 `RUNBA_ISOLATED_ROOT`（仅作为参数回退；仍必须通过临时目录校验）。**stdout 只输出协议行**，诊断与启动错误只写 stderr；启动参数/隔离根/锁失败退出码 `2`，协议读写失败退出码 `1`，正常 `shutdown` 或 stdin EOF 清理后退出码 `0`。

请求（每行一个 JSON，按 `id` 关联响应）：

```json
{"id":"1","action":"preflight","packagePath":"C:\\...\\pkg.runba"}
{"id":"2","action":"confirm","preflightId":"<preflight_id>","approvedPermissions":["storage","clipboard.write"]}
{"id":"3","action":"shutdown"}
```

成功响应 `{"id":"...","ok":true,"result":...}`：
- `preflight.result`：P11 `PreflightReport` 的 serde JSON（`preflight_id`、`manifest`、`package`、`source`、`permissions`、`permission_diff`、`existing`、`required_approval`、`warnings`、`created_at_unix_ms`）；
- `confirm.result`：P11 `InstallReceipt` 的 serde JSON（含 `health_checked`，真实运行时组合健康检查通过为 `true`）；
- `shutdown.result`：`{"stopped":true}`。

失败响应 `{"id":"...","ok":false,"error":{"code":"...","message":"...","plugin_id"?: "...","restored_version"?: "..."}}`：
- P11 错误直接使用 `ManagerError::code()` 与清洗后的 `ManagerError::message()`，并附加可选 `plugin_id`、`restored_version`（例如更新健康失败回滚时返回 `activation-failed` + 旧版本号，预检后包变化返回 `preflight-stale`，权限不完全一致返回 `permissions-not-approved`，令牌失效返回 `preflight-not-found`）；
- 协议错误使用 `invalid-json`（坏 JSON/坏 UTF-8）、`invalid-request`（缺 id/action 或非对象）、`invalid-argument`（缺字段/类型错误）、`invalid-action`（未知动作）、`invalid-isolated-root`、`isolated-root-busy`、`concurrent-write`、`io`、`internal`。

`confirm` 使用 P11 `confirm_install_cancellable`（每次请求新建 `CancelToken`；协议暂无独立 cancel 动作），确认权限列表原样交给 P11 校验，不默认补全、不去重、不允许少传/多传。`confirm` 是同一引擎/管理器实例内的真实 P11 流程：复核包摘要/来源/注册表状态 → 旁路安装 → 停止旧实例 → 数据备份 → 原子切换 → 组合运行时首次健康 → 成功提交或失败回滚并清理。`shutdown` 或 EOF 都会在进程退出前调用引擎清理并停止运行时子进程；不会删除已安装插件数据。

## 五、接线命令与实测证据

环境：Windows 11 专业版 x64、PowerShell 7.7.0、Rust/Cargo 1.100.0（仓库 `rust-toolchain.toml`）、Node v24.18.0、`runba-script-worker`（P12 构建产物）、NSH 0.9.0 CLI（仅本机临时目录已有 `...\Temp\nsh-0.9.0\nsh\bin\nsh.exe`，未安装到系统或联网）。所有隔离数据只落在 `%TEMP%` 下并在验证后清理/保留在临时根；未触碰正式用户配置、注册表、真实剪贴板或网络。

### 5.1 本模块 `--locked` 验证

主控尚未把 `crates/plugin-host` 写入根清单时，使用 crate 内脚本在 `%TEMP%\runba-p14h-isolated\ws` 复制本 crate 与本地依赖、复制根 `Cargo.lock` 后只更新临时锁（**不修改主仓清单/锁**），之后全部命令带 `--offline --locked`：

```powershell
cd C:\kong\personal-projects\runba\code\runba
pwsh -NoProfile -File crates\plugin-host\tools\isolated_verify.ps1 -Mode all
```

实测结果（退出码 0）：
- `cargo check --offline --locked -p runba-plugin-host --all-targets` 通过；
- `cargo clippy --offline --locked -p runba-plugin-host --all-targets -- -D warnings` 通过，本 crate 0 警告；
- `cargo test --offline --locked -p runba-plugin-host -- --nocapture` **9 项全部通过**（0 failed）：库内并发安装锁回归 1 项、`tests/bridge_protocol.rs` 2 项、`tests/host_engine.rs` 6 项；
- `cargo build --offline --locked -p runba-plugin-host --bin runba-plugin-host` 产出 `target/debug/runba-plugin-host.exe`；
- 本 crate 全部 `*.rs` 经 `rustup run 1.100.0 rustfmt --edition 2024` 格式化；未运行根工作区全量测试（按要求只验证本模块）。
- 根清单/锁集成后由主控可直接在根工作区执行对应 `--locked` 命令；本任务未修改根清单与根锁（临时锁更新只在 `%TEMP%` 工作区）。

覆盖摘要：
- **隔离与锁**：拒绝相对路径、非临时路径、临时目录根、普通文件路径、`..`；两个引擎同根第二个返回 `isolated-root-busy`；释放后可重开；桌面显式 `StoragePaths` 入口同样持锁。
- **预检确认**：真实 NSH 包预检字段、权限差异、完整权限列表拒绝少/多/重复、正确确认回执 `health_checked=true` 且 `install_dir`/`data_dir` 在隔离根内、令牌一次性、包被替换后 `preflight-stale`、关闭重开后记录持久化为 Active。
- **真实失败回滚**：P12 真实工作进程健康失败时 `confirm` 返回 `activation-failed` + `plugin_id` + `restored_version=1.0.0`，管理器保留旧版本 Active、旧描述符永久 `stale-generation`、新代次继续执行；全新坏包保留 Failed 修复记录且无残留 worker；健康探测进程回收。
- **路由与代次**：action 返回声明动作且不启动 worker；nsh view 创建 P13 会话并可用隔离 storage（写入插件数据目录 `runtime-host/storage.json`）；nsh instant 走 instantEntry 由 P12 执行且 view 仍走 P13；`stop_plugin(Manual)` 推进 epoch，旧 NSH 会话回调返回 `unavailable`，旧描述符/旧会话被拒绝，新 epoch 可重新执行；`open_nsh_view` 对 instant 命令返回 `unsupported-command-mode`。
- **真实二进制协议**：坏 JSON/缺字段/权限拒绝/正确确认/未知动作/shutdown 的 NDJSON 响应；非法根与缺失根退出 2 且 stderr 含 `invalid-isolated-root`；第二个桥进程并发同根退出 2 且 stderr 含 `isolated-root-busy`；EOF 退出后锁释放；退出清理无失败。

### 5.2 真实 CLI + 模板实际包安装验证

使用 Pi C 构建的仓库 CLI（`sdk/packages/cli/dist/cli.js`）与脚手架 `sdk/packages/create-runba-plugin/dist/cli.js` 在系统临时目录生成三类模板工程，打包 `.runba` 后通过 `--host-bridge target/debug/runba-plugin-host.exe` 调用真实宿主桥：

```powershell
$env:RUNBA_NSH_BIN = "$env:TEMP\nsh-0.9.0\nsh\bin\nsh.exe"
node sdk\packages\create-runba-plugin\dist\cli.js "$env:TEMP\runba-p14h-cli\script-demo" --template script --id dev.runba.p14.script --name "P14 Script" --json
node sdk\packages\cli\dist\cli.js pack "$env:TEMP\runba-p14h-cli\script-demo" --json
node sdk\packages\cli\dist\cli.js install "$env:TEMP\runba-p14h-cli\script-demo\dist\dev.runba.p14.script-1.0.0.runba" --host-bridge target\debug\runba-plugin-host.exe --isolated-root "$env:TEMP\runba-p14h-cli\iso-script-final" --yes --json

node sdk\packages\create-runba-plugin\dist\cli.js "$env:TEMP\runba-p14h-cli\nsh-demo" --template nsh --id dev.runba.p14.nsh --name "P14 NSH" --json
node sdk\packages\cli\dist\cli.js pack "$env:TEMP\runba-p14h-cli\nsh-demo" --json
node sdk\packages\cli\dist\cli.js install "$env:TEMP\runba-p14h-cli\nsh-demo\dist\dev.runba.p14.nsh-1.0.0.runba" --host-bridge target\debug\runba-plugin-host.exe --isolated-root "$env:TEMP\runba-p14h-cli\iso-nsh-final" --yes --json
```

实测结果（两次 `install` 退出码均为 0，CLI 自身回执路径嵌套校验通过）：

| 模板 | 插件 | 包 SHA-256 | 权限 | 状态 | `health_checked` |
|---|---|---|---|---|---|
| `script` | `dev.runba.p14.script@1.0.0` | `77b86bf380682b995a7b93c47cf6b55650eb826567b325f54c2d78a267ee6497` | `storage` | `active` | `true` |
| `nsh`（真实 `nsh build` 从 `App.tsx` 生成 JS） | `dev.runba.p14.nsh@1.0.0` | `1471594a79aaaad8ce029d9a3a768b518e87da81c2c8c7c5c5f38998e9b56525` | `clipboard.write, storage` | `active` | `true` |

回执 `install_dir` 与 `data_dir` 均位于对应隔离根 `<root>\runba-test\data\plugins\...` 内；隔离根可见 `registry.json`、版本目录与 `.runba-plugin-host.lock`，CLI 进程退出后无本任务遗留的宿主桥/脚本工作进程。`script` 模板安装的健康探测真实启动 QuickJS 工作进程加载打包后的自包含入口（`defineCommand` 定义 `runbaMain`）；`nsh` 模板安装经过真实 `nsh build` 产出的 89,696 字节 `dist/main.js` 的 P13 静态健康检查。仓库模板本身只读复制到临时目录后再构建，未修改 `sdk/`。

## 六、未验证与已知边界（诚实列明）

- **仅 Windows 11 x64 实测**。macOS/Linux 的临时目录/文件锁语义（`flock` 路径）、构建和宿主二进制行为未运行；macOS/Linux 的 `runba-script-worker` sidecar 布局未验证。
- **NSH 安装期首次健康为 P13 既有语义的静态检查**：P13 `NshLifecycle::check_health` 只校验描述符/授权/入口 JS 可读与非空，不在安装桥中打开 GPUI 窗口、不实际渲染 TSX。真实首开面板的 GPUI/NSH 渲染、错误边界与主题/焦点由 P13/P17 在窗口环境验证；本任务 CLI 安装模板 nsh 包只证明真实 `nsh build` 产物通过 P11 预检/确认/静态首次健康与回执，不代表面板视觉或交互已验收。
- **模板脚本命令未通过桌面 UI 执行**：自动化测试用真实 QuickJS worker 验证了 script 输出的执行、失败回滚与换代；但 `script` 模板生成包中的 `storage` 宿主调用/界面呈现未通过真实插件中心 UI 执行；真实剪贴板、文件选择、网络、通知、密钥均未接入或触碰（默认 `LocalHostServices` 与 `DenyHostCalls` 对这些能力保持拒绝/unsupported）。
- **正式桌面插件中心尚未接入本引擎**：`open_with_storage_paths(paths, config)` 与 `route_command`/`manager()` 提供了复用入口，并在临时 `StoragePaths` 上验证了打开、加锁与关闭；尚未修改 `desktop`/`plugin-center` 调用点，未在正式/开发环境目录或真实插件中心 UI 中验证，正式安装接线留给后续桌面/插件中心任务（P17/P24 等）。
- **`runba-script-worker` 未随本 crate 打包**：宿主二进制按 P12 约定从显式配置/`RUNBA_SCRIPT_WORKER`/宿主可执行文件祖先目录定位 sidecar；本任务验证环境已有 `target/debug/runba-script-worker.exe`。P24 发行打包必须把该 sidecar 与宿主放在同一目录（或由组合根显式配置），否则 script/nsh instant 安装健康会按预期失败并回滚。
- **失败回滚覆盖**：真实宿主桥测试覆盖脚本首次健康失败的更新回滚与全新 Failed 记录；未在桥进程被强杀/断电后重新打开恢复（P11 自身崩溃注入测试已覆盖事务恢复）；未测试磁盘写满、ACL 拒绝与压缩炸弹（由 P11 既有测试覆盖，本任务只经真实 ZIP 与 P11 委托验证）。
- **CLI 依赖环境事实**：`nsh` 模板打包使用本机临时目录已有的 NSH 0.9.0 CLI（未联网获取或安装）；CLI 的 `dist/` 由并行任务构建，本任务未修改它。验证后临时目录未删除（位于 `%TEMP%\runba-p14h-cli` 供复核，可由用户自行清理）。
- **并发写互斥范围**：验证覆盖同隔离根跨两个宿主桥进程与同引擎重叠安装调用；未覆盖网络文件系统或跨机共享目录的锁语义。NDJSON 请求按单进程串行处理。
