<!-- @author kongweiguang -->

# P24u/P24u2/P24u3/P24u4 主程序手动检查更新、隔离暂存与安全升级交接

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [界面设计](../../../docs/界面设计.md) · [P24 发行入口](P24-release.md)

P24u 首轮接入手动检查更新与隔离暂存；P24u2 增加独立指纹固定与共用 `packaging/test-key-fingerprints.txt`；P24u3 增加已安装版退出后交接与便携版手动引导；**P24u4 续派只写 `crates/desktop/src/launcher/{plugins,update}/`、`crates/desktop/src/cli.rs` 与本文件**，根治内部 helper 从命令行接受任意路径/摘要并先退出指定 profile 的问题。全程未修改 `runtime.rs`、`backend.rs`、共享文档、平台打包脚本、`Cargo.toml`/`Cargo.lock` 或 `target/soak`；未启动真实桌面/安装器、未访问网络、未提权、未接触生产密钥/证书或用户数据，未提交、推送或发布。

## 一、运行期行为

真实品牌菜单 `CheckUpdates` 经 `LauncherEvent::CheckUpdates -> PluginIntegration::check_updates()` 路由到 `LivePlugins`，在共享 Tokio 阻塞池执行；主线程只做单飞登记与返回。

| 状态 | 用户可见反馈（zh / en） | 后续动作 |
|---|---|---|
| 未配置更新源 / 配置无效 | 明确未配置或配置无效，并按安装形态给出手动升级方法：已安装版退出 Runba 后运行平台安装包；便携版使用便携 ZIP、保留 `data/` 与 `Runba.portable`，不要运行 `setup.exe` | 仅确认；不访问网络、不写状态 |
| 离线 / 失败 | 离线或分类失败提示，按钮“重试 / 取消”，手动升级指引遵循安装形态 | 重试重新检查验签；取消结束 |
| 已是最新版本 | 显示当前版本已最新（便携版标注“便携版”） | 仅确认 |
| 发现可用更新（已安装版） | 新版本、当前版本、发布说明、包大小；按钮“下载并暂存 / 稍后” | 确认后限长下载并校验 |
| 已暂存（已安装版） | 明确说明点击“退出并打开安装程序”后先请求本实例有序退出，确认退出后才在 helper 中复核并打开安装程序；不强杀、不后台静默安装；按钮“退出并打开安装程序 / 打开所在文件夹 / 稍后” | 关闭/稍后不执行；用户明确同意且再次通过完整性校验后，父进程通过匿名 stdin 管道传递可信参数、拉起仅带内部模式标志的 helper，并**自己**请求当前实例有序退出；返回 `HandoffRequested`，不假报安装器已打开 |
| 交接校验失败 | 提示“安装包路径、来源或完整性校验失败，已阻断打开”，**不显示存疑文件路径、不提供打开文件夹**；按钮只有“重新检查下载 / 取消” | 删除存疑暂存，只允许重新拉取签名清单并重新检查下载；不打开/不引导运行被换包的文件 |
| 交接 helper 启动失败（暂存此前已校验） | 明确说明未强杀、未安装；按钮“打开所在文件夹 / 重新检查下载 / 关闭” | 仅打开已验证暂存文件夹，或重新检查下载；不声称完成 |
| helper 退后校验/打开失败 | 原生阻断提示：不显示存疑路径、不打开文件夹、不引导运行，只说明重新启动 Runba 重新检查并下载，或从可信渠道手动升级 | helper 失败退出，不打开任何安装包 |
| 发现可用更新（便携版） | 仅显示便携版手动 ZIP 指引：下载对应版本 Windows 便携 ZIP，完全退出 Runba 后替换程序文件，保留 `data/` 与 `Runba.portable`；禁止运行安装版 `setup.exe` | 不下载/不暂存安装版 setup、不调用交接；返回 `PortableManualGuide` |
| 当前平台无匹配制品 | 明确无当前平台/架构制品，按安装形态给出手动方法 | 仅确认 |

- **P24u3 内部 helper 缺陷的根治**：
  - 命令行只接受唯一内部模式标志 `--internal-update-handoff`，**不再接受任何 `--installer`/`--profile`/`--size`/`--sha256`/路径/摘要参数**；多参数或交互式终端 stdin 直接拒绝退出 2。
  - 可信参数（`version`、`filename`、`size`、`sha256`）仅由父进程在用户明确同意并通过自身完整性校验后，通过 `Stdio::piped()` 创建的**私有匿名 stdin 管道**按版本化协议传递；父进程**不关闭写端**，直到本进程真正退出（`mem::forget(stdin)` 保持句柄至进程终止）。
  - helper **不再持有 profile、不再调用任何 quit/退出控制**；退出请求由父进程自己通过 `runba_platform::run_session("quit", profile)` 发出。父进程退出失败时向管道写入 `abort` 并等待 helper 退出，不会在父进程仍运行时打开安装器。
  - helper 先等待匿名管道 EOF（即父进程有序退出/进程结束，带 30 秒上限，收到任何中止字节立即失败）；随后才按**自身**从 Production 存储路径推导的受控暂存根解析 `<staging>/<version>/<filename>`，逐段拒绝符号链接/Windows 重解析点、用 canonical 路径确认文件与版本目录都位于受控暂存根内，再核对当前平台允许的扩展名、普通文件类型、大小与 SHA-256；全部通过后才 `open::that_detached`。
  - 任一校验失败都阻断打开：不暴露可疑路径、不打开所在文件夹、不提示运行暂存文件；只提示重新启动 Runba 重新检查并下载，或从可信渠道手动升级。父进程侧校验失败则删除存疑暂存并只提供“重新检查下载 / 取消”。
- **便携版不变**：CLI 便携 Production 分支仍向 `LivePlugins` 传 `portable=true`；便携更新只走保留 `data/` 的 ZIP 手动引导，绝不下载/打开安装版 setup 或调用交接；`SystemInstallerLauncher` 在便携形态防御性返回校验阻断错误。
- **测试模式不弹桌面**：`UpdateRuntime::initialize` 仅 Production 创建真实对话框/网络；Test/Development 不创建协调器；所有退出/交接/校验测试使用临时目录、模拟 UI/端口/管道，不触碰真实进程或桌面。

## 二、编译期信任配置（P24u2 保持）

宿主使用 `option_env!("RUNBA_UPDATE_URL")`、`option_env!("RUNBA_UPDATE_PUBLIC_KEY")` 与 `option_env!("RUNBA_UPDATE_PUBLIC_KEY_SHA256")` 编译期嵌入；三项全空为未配置，不读取同名运行时环境变量、目录响应、缓存或随包公钥。校验在 `UpdateSource::from_build_values`，口径同 market：

- 三项同时配置或同时留空；部分配置、非公网 HTTPS、测试/保留/本地/IPv4/IPv6 私有与映射地址、凭据/查询/片段、格式错误、公开测试公钥、指纹不匹配均失败关闭。
- `RUNBA_UPDATE_PUBLIC_KEY_SHA256` 为 `SHA-256(原始 32 字节公钥)` 64 位十六进制（大小写规范为小写后比较）。
- 共用 `packaging/test-key-fingerprints.txt`（每行一个小写 SHA-256，`#` 注释）集中登记 26 条公开测试材料；Rust 内嵌解析、Node 读取同文件，生产配置/生成/验证默认拒绝。正向单测使用无私钥格式夹具/临时密钥，不再以公开测试种子冒充正式。
- 传输复用插件中心 `HttpTransport`（ureq 3 + rustls），生产 Agent `https_only(true)`、`max_redirects(0)`（3xx 失败关闭），连接 5 秒、整体 10 分钟、空闲读 30 秒。
- **范围外待主控同步**：`plugin-center` 市场构建配置、`xtask package.rs` 与 `packaging/release/release-check.mjs` 尚未同步第三项更新指纹变量与共用指纹文件。

## 三、签名清单 v1、防回滚与暂存完整性

保持 P24u2 清单 v1 与暂存规则：

```text
update-manifest.json          清单原始字节（无 BOM，最大 256 KiB）
update-manifest.json.minisig  四行 Minisign 兼容签名（最大 16 KiB）
trusted comment: runba-update manifest sequence=<n>
```

- 清单只允许公网 HTTPS 制品 URL、六个目标键、规范 SemVer、安全文件名与平台限定扩展名；大小上限 512 MiB；下载受传输 `max_bytes`、清单声明大小与累计计数限制，结束后核对字节数/SHA-256。
- 状态：`<data_dir>/update/state.json` 记录 `lastSequence`/`lastManifestSha256`；回退/同序冲突/损坏状态失败关闭。
- 暂存：`<cache_dir>/update/staging/<version>/<fileName>`；复用前、落盘回读、用户同意打开前均校验普通非链接文件/大小/SHA-256；失败/取消清理 `.part-*`。
- **P24u4 交接复核**：父进程在启动 helper 前独立校验实际暂存路径在受控版本目录内、文件名/类型/大小/摘要匹配；helper 在父进程退出后基于受控暂存根重新解析并复核普通文件、无链接/重解析点、canonical 包含关系、平台扩展名类型、大小与 SHA-256；不一致即阻断且不提供打开路径/文件夹。

## 四、代码接口与接入点

| 文件 | 变更 |
|---|---|
| `crates/desktop/src/launcher/update/service.rs` | 新增 `HandoffError::{Verification,Unavailable}`；`InstallerLauncher::handoff_installed -> Result<(), HandoffError>`；校验失败阻断对话框只允许“重新检查下载/取消”且删除存疑暂存、不含路径/文件夹；仅 helper 启动不可用时保留已校验包的手动文件夹/重试降级；便携专用指导与双语保持 |
| `crates/desktop/src/launcher/update/runtime.rs` | `SystemInstallerLauncher` 新增受控 `staging_root` 与父进程预校验 `validate_handoff_target`；通过匿名 stdin 管道写可信参数、仅传单个内部标志启动 helper；**父进程自己**请求 `run_session("quit", profile)`，保持管道写端至进程退出；退出请求失败写 `abort` 并放弃；不再从命令行传路径/摘要/profile |
| `crates/desktop/src/cli.rs` | 内部 helper 仅接受唯一标志且拒绝终端直调；协议编码/读取（`runba-update-handoff-v1`，无 profile/绝对路径）；`verify_staged_installer_handoff` 仅按受控暂存根解析并校验来源/目录/类型/大小/摘要；`wait_for_parent_exit_with_timeout` 等 EOF/拒绝中止/超时；`complete_update_handoff_child` 严格按“等待父退出 → 复核 → 打开”执行；失败提示阻断且不显示路径/不打开文件夹；保留便携接线与测试 |
| `crates/desktop/src/launcher/plugins.rs` | 保持 P24u3 的 `configure_update_runtime(profile, portable)` 与初始化传递 |
| `docs/P24-update.md` | 本文件 |
| P24u/P24u2 既有文件 | `manifest.rs`、`packaging/update/*`、`packaging/test-key-fingerprints.txt`、已锁依赖与文件保持 |

关键接口：

```rust
enum HandoffError {
    Verification(String), // 路径/来源/类型/大小/摘要失败：阻断；删除存疑暂存；仅允许重新检查下载
    Unavailable(String),  // helper/退出协调启动失败（暂存已校验）：手动文件夹或重新检查下载
}

trait InstallerLauncher: Send + Sync {
    fn installation_mode(&self) -> InstallationMode;
    fn handoff_installed(&self, path: &Path, artifact: &Artifact) -> Result<(), HandoffError>;
    fn open_folder(&self, path: &Path) -> Result<(), String>;
}

// cli.rs（内部 helper 协议与隔离校验）
pub(crate) const UPDATE_HANDOFF_FLAG: &str = "--internal-update-handoff";
pub(crate) struct UpdateHandoffRequest { version, filename, size, sha256 }
pub(crate) fn encode_update_handoff_request(&UpdateHandoffRequest) -> String;
fn read_update_handoff_request(reader: &mut impl Read) -> Result<UpdateHandoffRequest, String>;
pub(crate) fn verify_staged_installer_handoff(staging_root: &Path,
    request: &UpdateHandoffRequest) -> Result<PathBuf, String>;
fn complete_update_handoff_child(request, staging_root, wait_parent, launch)
    -> Result<PathBuf, String>;
```

**主控知悉项**：范围外市场/发行检查同步与品牌菜单“可用更新”提示点接线仍未做；本轮无需 `runtime.rs`/`backend.rs` 接口点，未修改二者。

## 五、发行工具衔接（保持 P24u2）

`packaging/update/` 生成/验证入口、`manifest-v1.mjs`、`packaging/test-key-fingerprints.txt` 保持 P24u2 已验收实现；清单 v1 未变；支持 `RUNBA_UPDATE_URL`、`RUNBA_UPDATE_PUBLIC_KEY`、`RUNBA_UPDATE_PUBLIC_KEY_SHA256`、`RUNBA_UPDATE_PRIVATE_KEY_PATH` 与 `--artifact target=path`；`verify.mjs --allow-test-key` 仅用于夹具。

## 六、实际验证与证据

环境：Windows 11 x64、PowerShell 7、Rust 1.100.0；全部 Cargo 命令 `--offline --locked`，未清理缓存、未重编 Release、未写 `target/soak`、未访问真实桌面/网络；所有网络/密钥/目录/管道/退出/打开动作均为临时夹具或模拟端口。

```powershell
rustfmt --edition 2024 --check crates/desktop/src/launcher/plugins.rs `
  crates/desktop/src/launcher/update/mod.rs crates/desktop/src/launcher/update/manifest.rs `
  crates/desktop/src/launcher/update/service.rs crates/desktop/src/launcher/update/runtime.rs `
  crates/desktop/src/cli.rs

cargo clippy --offline --locked -p runba-desktop --lib --tests -- -D warnings
cargo test --offline --locked -p runba-desktop --lib launcher::update
cargo test --offline --locked -p runba-desktop --lib cli::tests
node --test packaging/update/tests/update.test.mjs
```

| 验证 | 结果 |
|---|---|
| `rustfmt --check`（允许范围内 Rust 文件） | 通过 |
| `cargo clippy --offline --locked -p runba-desktop --lib --tests -- -D warnings` | 通过，0 警告 |
| `cargo test --offline --locked -p runba-desktop --lib launcher::update` | **37 passed / 0 failed** |
| `cargo test --offline --locked -p runba-desktop --lib cli::tests` | **17 passed / 0 failed** |
| `node --test packaging/update/tests/update.test.mjs`（P24u2 回归） | **6 passed / 0 failed** |

P24u4 新增/加强覆盖：
- **去命令行入口**：`run_update_handoff_command` 带任何额外参数（如 `--installer C:\evil.exe`）或交互式终端 stdin 都拒绝；协议只接受 `version/filename/size/sha256` 六行握手，拒绝错误魔数、缺结束、前导零大小、大写摘要、版本/文件名穿越、非法扩展名、额外字段。
- **退出顺序与阻断**：`complete_update_handoff_child` 单测证明先 `wait_parent` 后复核/打开；等待失败（中止/超时/读错）不调用复核/打开；摘要不符阻断且不调用打开；父进程退出失败写 `abort` 路径由代码处理，helper 不持有 profile 或退出能力。
- **来源/类型/大小/摘要复核**：`verify_staged_installer_handoff` 仅按受控暂存根+版本目录名+文件名解析；临时目录单测覆盖合法普通文件、大小不符、摘要不符、父目录穿越/绝对路径版本、文件名穿越、非法扩展名、同名目录目标；生产父进程 `validate_handoff_target` 单测覆盖目录外路径、错误文件名、大小/摘要不符与便携模式拒绝。
- **校验失败不引导打开存疑文件**：模拟端口注入 `HandoffError::Verification` 时引擎删除暂存、对话框只含“重新检查下载 / 取消”、无“打开所在文件夹”/无路径引导、`folders` 为空、重新检查会重拉签名清单且未确认前不重复下载。
- **保留回归**：便携版手动 ZIP/保留 `data/`/禁止 `setup.exe` 中英文、未配置/离线便携指引；保密/完整性/防回滚/重定向/IPv6/共用指纹/Node 工具全部保持。

## 七、限制与缺口

- **未做真实父/子进程与安装器实机验证**：未实际拉起 helper 子进程验证匿名管道 EOF/中止/超时、本进程 IPC 自请求退出与 Windows 安装器 `TargetLocked`；这些路径由临时目录、模拟端口与协议解析单测覆盖，真实交接留 P25。
- **内部模式仍与主程序同二进制**：helper 只能通过 stdin 匿名管道传递参数、拒绝命令行参数与终端直入，并受限于 Production 受控暂存目录/类型/摘要；但未做同用户恶意进程对管道协议的对抗性身份认证（同一用户本就可直接运行安装包），也不能阻止外部主动伪造管道调用尝试打开自己放入 Runba 暂存的匹配文件；此边界已通过无路径/无 profile/无退出控制与校验失败阻断收窄。
- **父进程退出依赖现有 IPC**：父进程调用 `runba_platform::run_session("quit", profile, ...)` 依赖现有单实例/IPC 正常工作；失败时写 `abort` 并显示“未强杀/未安装”的手动回退；Unix 上 `quit` 等待语义与 Windows 不同，跨平台真实退出未实测。
- **helper 失败提示未实点**：`report_handoff_child_failure` 的 `rfd` 提示（不含路径/文件夹）未在真实桌面点击验证；父进程侧 `HandoffError::Unavailable` 提示保留“打开所在文件夹”仅针对此前已校验文件且非校验失败。
- **便携手动升级**：仍只提供保留 `data/` 与 `Runba.portable` 的 ZIP 手动指引，不自动下载/替换，保持清单 v1。
- **无生产更新源/公钥/指纹**：默认构建显示未配置说明，未连接真实站点或伪造环境。
- **范围外待同步**：市场/发行检查第三项指纹变量与共用指纹文件、品牌菜单“可用更新”提示点（需 `backend.rs`/`runtime.rs`）；真实网络/TLS/3xx 响应、真实安装包升级回滚未实测。
