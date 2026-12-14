<!-- @author kongweiguang -->

# P17k 桌面原生系统服务适配器

2026-12-14 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P17 宿主服务](P17-services.md) · [P17 端到端验收](P17-e2e.md) · [契约 v1](契约v1.md)

本文记录 `crates/desktop/src/launcher/native_services/` 的真实系统 `HostServiceBindings` 适配器、隔离模式边界、桌面接线与依赖接线清单。**首轮只新增该模块目录和本文件**，未修改父模块、根/子仓清单或锁文件，未提交、推送、发布；`crates/desktop` 的正式编译与接线已由后续 P21c 任务按第二节完成，见第八节。

## 一、交付物与公开入口

| 路径 | 作用 |
|---|---|
| `crates/desktop/src/launcher/native_services/mod.rs` | 公开 `bindings(environment)`、隔离拒绝绑定、上下文/URL 防御性复核与单元测试 |
| `crates/desktop/src/launcher/native_services/clipboard.rs` | 单次剪贴板读写、敏感标记、图片格式/大小/解码限制与测试替身 |
| `crates/desktop/src/launcher/native_services/resources.rs` | 系统文件选择/保存对话框、扩展名与建议文件名校验 |
| `crates/desktop/src/launcher/native_services/interaction.rs` | 确认对话框、系统通知、用户主动打开 HTTPS 地址 |
| `docs/P17-native.md` | 本文：接线、依赖、隔离边界、验证证据与未覆盖范围 |

桌面唯一入口：

```rust
use runba_infrastructure::StorageEnvironment;
use runba_plugin_host::HostServiceBindings;

pub fn bindings(environment: StorageEnvironment) -> HostServiceBindings
```

- `StorageEnvironment::Test`（对应 `runba --isolated-root` 与自动化验收）返回**显式拒绝绑定**：剪贴板、文件选择/保存、确认/通知/窗口/跨插件调用全部为 `Unsupported*`，网络为 `DeniedNetworkTransport`，统一返回 `unsupported`，不触碰真实系统、桌面或网络。
- `StorageEnvironment::Production` 与 `Development` 返回真实系统适配器：`arboard` 剪贴板、`rfd` 文件/确认对话框、`notify-rust` 通知、`open` 主动打开 HTTPS；网络沿用 P17h 默认 `UreqNetworkTransport`（仅 HTTPS、禁重定向、超时与字节上限）。
- 构造绑定本身不进行任何系统 I/O：不在构造时打开剪贴板、弹窗、发通知、注册监听或启动线程。

## 二、桌面接线（P21c 已完成，原始步骤保留作回查）

1. 在 `crates/desktop/src/launcher/mod.rs` 增加模块声明（保持私有即可，`plugins.rs` 通过 `super::native_services` 访问）：

```rust
mod native_services;
```

2. 在 `crates/desktop/src/launcher/plugins.rs::initialize_services` 中，于移动 `paths` 之前构造绑定，并替换当前 `HostServiceBindings::default()`：

```rust
let bindings = super::native_services::bindings(paths.environment());
let engine = PluginHostEngine::open_with_storage_paths_and_bindings(paths, config, bindings)
    .map_err(|error| {
        format!(
            "无法打开插件宿主引擎（{}）：{}",
            error.code(),
            error.message()
        )
    })?;
```

注意：`paths.environment()` 必须在 `paths` 被作为第一个参数移动前求值，避免借用已移动值；替换后 `plugins.rs` 顶部的 `HostServiceBindings` 导入若不再使用需同步清理（不能留未使用导入告警）。`bindings(Test)` 会覆盖 P17h 默认网络为拒绝型网络，隔离 GUI 验收不会访问真实网络。

3. 桌面已有 `build.rs` 嵌入 Common Controls v6 清单（`resources/windows/runba.rc` / `runba.manifest.xml`）。`rfd` 启用 `common-controls-v6` 后链接 `TaskDialogIndirect`，必须依赖该清单；本轮隔离临时工程已复写同一清单验证，正式接线不得移除桌面清单嵌入。

## 三、依赖接线清单

本轮未改 `crates/desktop/Cargo.toml`、根 `Cargo.toml` 或 `Cargo.lock`。下一步接线须在 `crates/desktop/Cargo.toml` 的 `[dependencies]` 增加以下已在本机缓存并可离线解析的精确版本：

```toml
arboard = "=3.7.0"
image = { version = "=0.25.10", default-features = false, features = ["png", "jpeg", "bmp", "gif", "webp"] }
notify-rust = "=4.19.0"
open = "=5.4.5"
rfd = { version = "=0.18.0", features = ["common-controls-v6"] }
```

Windows 目标需要在 `[target.'cfg(windows)'.dependencies]`（不是现有 `dev-dependencies` 段）增加：

```toml
clipboard-win = { version = "=5.5.0", features = ["std"] }
```

既有 `[dev-dependencies]` 里的 `image = { version = "0.25", default-features = false, features = ["png"] }` 与新增普通依赖版本兼容、feature 会合并；可保留或删除该重复条目（示例/测试仍能使用普通依赖的 `image`）。`rfd` 默认启用 `xdg-portal` 与 `wayland`（Linux 文件对话框需要）；Windows 只编译其 Windows 后端，`common-controls-v6` 依赖现有 `windows-sys 0.61.2`，不新增 windows-sys 版本。不要启用 `open` 的 `insecure` 特性（会恢复 `cmd /c start`）。

隔离验证工程实测，根锁在接线后需要补充的**新包精确版本**（其余 `notify-rust 4.19.0`、`open 5.4.5`、`image 0.25.10`、`windows-sys 0.61.2`、`wayland-*`、`pollster 0.4` 等已在根锁）：

| 新包 | 版本 | 来源用途 |
|---|---|---|
| `arboard` | `3.7.0` | 剪贴板文本/图片读写与平台敏感排除扩展 |
| `clipboard-win` | `5.5.0` | Windows 敏感图片/文本排除格式的安全写入封装 |
| `error-code` | `3.4.0` | `clipboard-win` 依赖 |
| `pollster` | `1.0.3` | `rfd` 的 `xdg-portal` 依赖（根锁已有 `0.4.0/0.2.5`，版本不同需并存） |
| `rfd` | `0.18.0` | 系统文件选择/保存与确认对话框 |

同步锁文件时（由有清单/锁权限的接线任务执行，不属 P17k）：

```powershell
cargo +1.100.0 check --manifest-path crates\desktop\Cargo.toml --offline
cargo +1.100.0 test --locked -p runba-desktop --offline
# 若根锁已有其他并行改动，仅在确认未夹带无关升级后提交；也可由 cargo metadata --offline 触发最小增量。
```

本轮没有改变工作区既有依赖版本；`cargo +1.100.0` 为项目锁定工具链（默认 `rustc` 亦为 1.100.0）。

## 四、能力、授权与隐私边界

权限不在此模块重复实现：所有调用先由 P17h `HostServiceStack` 实时核验插件授权快照、命令级 `permissions` 收窄、P11 `effective_granted` 与资源句柄归属/代次；适配器只额外检查 `HostAccessContext` 的 `plugin_id`/`command_id`/`request_id` 非空（空壳直接 `permission-denied`），并对输入做防御性复核。普通搜索不调用插件宿主服务，因此不读剪贴板；适配器自身不订阅事件、不启动监听线程、不轮询、不缓存正文或路径、不写日志。

| 能力 | 真实实现 | 输入/隐私约束 | 失败与未支持边界 |
|---|---|---|---|
| 剪贴板文本 | `arboard` 单次 `get_text`/`set_text` | 读取仅在已授权显式 `clipboard.readText` 时单次执行；空/非文本返回 `None`；不监听、不存历史（P20 边界） | 占用返回 `unavailable` 且 `retryable`；不支持返回 `unsupported`；错误不含正文 |
| 剪贴板文本敏感标记 | Windows `SetExtWindows` 排除 + 后置 `clipboard-win` 格式；macOS `SetExtApple`；Linux `SetExtLinux` | `sensitive=true` 原样透传，不写日志/历史；Windows 同时写 `ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory`、`CanUploadClipboardDataToCloud`、`CanUploadToCloudClipboard` 零值格式 | Windows 标记失败时清空刚写内容并返回 `unavailable`；第三方剪贴板管理器是否遵守由平台决定 |
| 剪贴板图片 | `arboard::ImageData`（RGBA8） | 只接受已授权图片句柄；PNG/JPEG/BMP/GIF/WebP，≤16 MiB、边长≤8192、解码分配≤128 MiB；拒绝 SVG 与 MIME/内容不一致 | 超限 `resource-limit`，损坏/不一致 `invalid-request`，格式不支持 `unsupported`；Windows 图片写入后同样补写敏感排除格式 |
| 文件选择 | `rfd::FileDialog::pick_files` | 扩展名筛选白名单对齐契约（≤16 项、≤16 字符 ASCII 字母数字、无前导点）；取消返回空句柄列表；路径由 P17h 校验并签发句柄，插件收不到路径 | 对话框失败/不可用返回 `unavailable`，错误不含路径或文件名 |
| 文件保存 | `rfd::FileDialog::save_file` | `suggestedName` 必须是纯展示文件名（无路径分隔符/控制字符/Windows 保留字符），按名称扩展名或 MIME 添加默认过滤；取消或未选返回 `unavailable` | 取消语义为稳定错误“已取消保存选择”，不伪造保存路径；路径校验/句柄签发仍由 P17h 完成 |
| 确认对话框 | `rfd::MessageDialog` 自定义确认/取消按钮 | 自定义标签为空或空白回退“确定/取消”；标签相同无法区分时按未确认处理（保守）；需要桌面清单 v6 支持 Windows 自定义按钮 | 失败返回 `unavailable`，不把标题/正文回显到错误 |
| 系统通知 | `notify-rust` 单次短时通知（`appname=Runba`，5 秒） | 不持久化、不带点击回调、不写日志；失败不泄露标题/正文 | 无通知服务等返回 `unavailable` |
| 打开 HTTPS | `open::that_detached` | 先用 P03 契约 `validate_action` 复核：仅公网 HTTPS、禁止凭据/显式端口/本地私有域名；仅在用户主动声明动作/显式命令时调用；不使用 `insecure` 的 cmd/shell 路径 | 非法 URL `invalid-request`；启动失败 `unavailable`，错误不回显 URL |
| 跨插件 `command.invoke` / P12 `window.hide`/`window.detach` | 明确返回 `unsupported` | 需要桌面主线程/运行时调度，适配器不直接操作 GPUI 窗口或递归执行插件；待桌面组合根按 P12/P13 接线 | 不伪装成功；P13 自身窗口动作仍由 P13 运行时内部处理 |
| 网络 | 非隔离沿用 P17h `UreqNetworkTransport` | 权限与 HTTPS/大小限制由 P17h 负责 | 隔离模式一律 `unsupported`，不触网 |

敏感标记语义：P17h 将 `sensitive` 原样传给平台层，本模块只按各平台标准格式写入；Windows 上 `arboard 3.7.0` 的图片写入未附加排除格式，因此图片路径在写入后额外用 `clipboard-win` 安全 API 补写格式并校验，失败时尝试清空以免残留未标记敏感内容。Linux 未启用 `arboard` 的 `wayland-data-control` 特性，Wayland 下若无 XWayland/X11 剪贴板会返回不可用；由 P23 实机决定是否补 Portal/Wayland 后端。

### 与 P20 的边界

本模块**只做单次受控读写**，不注册 `WM_CLIPBOARDUPDATE`/`wl-paste --watch` 等监听，不维护 `clipboard.changed` 事件源、去重、历史、收藏、保留期或加密持久化，也不在普通搜索/启动阶段读取剪贴板。P20 的受控剪贴板监听与历史服务应在桌面组合根单独实现，复用 P17h 的 `clipboard.watch` 授权与事件投递规则，不把本适配器的单次写入/读取当作监听。

## 五、隔离模式与测试边界

- `bindings(StorageEnvironment::Test)` 不构造 `NativeClipboard`/`NativeResources`/`NativeInteraction`，全部返回 `Unsupported*` 与 `DeniedNetworkTransport`；`runba --isolated-root` 使用 `StorageEnvironment::Test`，因此隔离 GUI 验收不会访问真实剪贴板、系统对话框、通知、浏览器或外网。
- 新增 16 个单元测试全部使用内存替身（`ClipboardOps`/`ResourceUi`/`InteractionOps`）与内存生成的小 PNG，只验证校验、敏感标记透传、解码结果、取消/错误映射、隔离拒绝与 URL 契约，**未调用**真实 `arboard`/`rfd`/`notify-rust`/`open`/`clipboard-win` 系统路径，未弹窗、未访问真实剪贴板、未修改系统设置、未使用系统跟踪。
- 隔离临时工程曾位于系统临时目录（`%TEMP%\runba-p17k-native-verify`，自带独立 `Cargo.toml`/`Cargo.lock`），通过 `#[path]` 引入本模块；为验证 `rfd` 的 `common-controls-v6` Windows 清单链接，临时工程复制了桌面 `resources/windows/runba.rc` 与 `runba.manifest.xml` 并嵌入同名清单。该工程不属于仓库、不写根清单/根锁，验证完成后已清理；其离线解析出的锁新增包已记录在第三节。

## 六、本轮实测

环境：Windows 11 x64、PowerShell 7（`pwsh`）、Rust/Cargo `+1.100.0`、离线模式（`--offline`，使用本机 cargo 缓存）。

实际执行命令与结果：

```powershell
# 1) 隔离临时工程编译、单元测试（16 项全部通过）
$env:CARGO_TARGET_DIR = 'C:\kong\personal-projects\runba\code\runba\target'
cargo +1.100.0 test --manifest-path "$env:TEMP\runba-p17k-native-verify\Cargo.toml" --offline -- --nocapture
# 结果：16 passed; 0 failed; 0 ignored（lib 测试）；doc-tests 0

# 2) 严格 clippy（含 lib 与测试目标）
cargo +1.100.0 clippy --manifest-path "$env:TEMP\runba-p17k-native-verify\Cargo.toml" --offline --all-targets -- -D warnings
# 结果：0 warning / exit 0

# 3) 非测试库目标检查
cargo +1.100.0 check --manifest-path "$env:TEMP\runba-p17k-native-verify\Cargo.toml" --offline --lib
# 结果：通过

# 4) 新模块格式化检查（项目 1.100.0，显式列出四个文件）
rustup run 1.100.0 rustfmt --edition 2024 --check `
  crates/desktop/src/launcher/native_services/mod.rs `
  crates/desktop/src/launcher/native_services/clipboard.rs `
  crates/desktop/src/launcher/native_services/resources.rs `
  crates/desktop/src/launcher/native_services/interaction.rs
# 结果：exit 0
```

覆盖的验证点：

1. 隔离绑定对读/写文本、写图片、文件选择、保存、确认、通知、窗口动作、跨插件调用、打开 URL、网络请求全部返回 `unsupported`，且无系统副作用。
2. 剪贴板文本读写透传 `sensitive` 标记与底层错误；图片 PNG 解码为 2×1 RGBA8 并透传敏感标记；拒绝 SVG、损坏字节、MIME 与内容不一致、>16 MiB 图片且不调用底层写入。
3. 文件选择透传规范化扩展名、取消返回空列表、非法扩展名在弹窗前拒绝；保存对话框校验纯文件名、取消返回 `unavailable`、默认扩展名按名称/MIME 推导。
4. 确认/通知请求透传、失败不回显正文；确认结果映射覆盖自定义标签、默认标签与同文按钮保守处理；打开 URL 在契约复核后透传，非法协议/凭据/端口/本地地址/文件 URL 在启动器前拒绝。
5. 无效上下文在进入底层前返回 `permission-denied`；未接线的窗口动作与跨插件命令明确 `unsupported`。
6. 依赖在临时工程 `--offline` 下成功解析并编译（新锁包见第三节），临时工程锁文件未写回主仓。

未覆盖范围（诚实边界）：

- **未编译 `runba-desktop` 产品目标**：受本轮写入范围限制，未修改 `launcher/mod.rs` 与 `crates/desktop/Cargo.toml`，下一任务按第二节接线后需实际构建桌面目标并复跑其测试。
- **未执行真实系统交互**：按任务要求测试不触碰真实剪贴板/桌面/系统，因此真实系统剪贴板读写、敏感格式实际生效、文件/保存对话框、确认框、系统通知与默认浏览器打开均只完成代码路径与编译验证，未在本轮实机操作；留待接线后的隔离人工验收及 P23/P25 真机验收。特别地，Windows 系统剪贴板历史/云同步是否遵守排除格式、Linux 桌面通知服务/文件对话框后端（xdg-desktop-portal/zenity）、macOS 通知权限与主线程行为需要在对应实机验证。
- **Linux Wayland 剪贴板未启用**：`arboard` 未开启 `wayland-data-control`，纯 Wayland 无 XWayland 时剪贴板操作可能返回不可用；X11 路径随 `arboard` 交叉编译未在本机实跑（本机仅有 Windows 目标）。
- **P20 监听/历史未实现**：本模块不提供持续监听、剪贴板历史、事件流与排除应用规则。
- **P12 窗口动作与跨插件命令未实现**：适配器明确拒绝，避免越权操作主线程窗口或形成不受控递归；由桌面组合根后续接入主线程队列/引擎调度。

## 七、清理与回滚

本模块仅新增文件，删除 `crates/desktop/src/launcher/native_services/` 与 `docs/P17-native.md` 即可回滚，不影响既有父模块、清单和锁。隔离临时工程已清理；未创建正式数据、未改动用户配置、未提交/推送/发布。

## 八、P21c 正式接线与复验（2026-12-14）

P21c 已按第二节与第三节完成桌面接线，没有修改本模块适配器实现：

- `crates/desktop/src/launcher/mod.rs` 声明 `mod native_services;`；`LivePlugins::initialize_services` 在移动 `paths` 前调用 `super::native_services::bindings(paths.environment())`，替换原来的 `HostServiceBindings::default()`，保留唯一 `PluginHostEngine`。
- `crates/desktop/src/cli.rs` 通过 `LivePlugins::for_environment(environment)` 注入组合根：`--isolated-root` 使用 `StorageEnvironment::Test`，正式启动使用 `StorageEnvironment::Production`；隔离模式因此固定得到全部系统能力显式拒绝的绑定。
- `crates/desktop/Cargo.toml` 已加入第三节所列精确版本依赖与 Windows 目标 `clipboard-win`，并加入工作区 `base64`（供受控资源句柄二进制结果编码）；根 `Cargo.lock` 已同步并通过 `cargo metadata --locked --offline --format-version 1`。桌面 `build.rs` 原有的 Common Controls v6 清单嵌入保持不变，`rfd` 链接通过。
- `crates/desktop/src/launcher/resources.rs` 在 P17h 服务栈之上增加显式文件/图片资源句柄包装：只对用户拖入/选择的 `origin_paths` 签发绑定插件、版本与授权代次的句柄；P12 脚本经 `DesktopHostCalls`、P13 NSH 经 `DesktopHostServices` 读取 `files.readText`/`files.readBytes` 与 `clipboard.writeImage`，插件只收到句柄元数据，不接收真实路径；其余方法全部委托 P17h，权限、代次、命令级收窄与撤销仍由 P17h/P11 实时核验。作用域清理会在插件权限变化、禁用/卸载/升级或宿主退出时失效旧句柄。
- CLI 生产端口另有 P21 系统端口（`launcher/system.rs`）：隔离 Test 使用内存端口，Development/Production 才调用平台系统语言/主题/动效与开机启动适配；与 P17k 的 `HostServiceBindings` 一样，构造阶段不进行系统写操作。

复验证据（Windows 11 x64 私有桌面，`--locked --offline`）：

```powershell
cargo clippy --offline -p runba-platform -p runba-launcher-view -p runba-desktop --all-targets --no-deps -- -D warnings
cargo build --locked --offline -p runba-script-runtime --bin runba-script-worker -p runba-desktop --bin runba --example p21_acceptance --example p10_acceptance --example p17_acceptance
cargo run --locked --offline -p runba-desktop --example p21_acceptance -- --report target/p21-acceptance.json
cargo run --locked --offline -p runba-desktop --example p17_acceptance -- --report target/p17-p21c-regression2.json
```

结果：clippy 0 警告；`p21_acceptance` **21/21 通过**（报告 `target/p21-acceptance.json`），其中隔离脚本插件调用 `clipboard.readText` 得到 `unsupported`，确认 Test 环境没有落入真实剪贴板；文件/图片显式句柄读取成功且上下文 JSON 不含真实目录路径。`p17_acceptance` **27/27 通过**，确认原生绑定接线没有破坏安装/执行/回滚/NSH 面板与重启流程。

未覆盖边界不变：真实系统剪贴板/文件对话框/通知/浏览器与 Windows 注册表开机启动只完成生产代码路径和隔离拒绝验证，未在自动化验收中执行真实系统副作用；macOS/Linux 实现仍需 P23/P25 实机验证。P20 的剪贴板监听与历史属于独立任务，不在此模块或本次接线中实现。
