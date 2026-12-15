<!-- @author kongweiguang -->

# P24h 主仓双击便携、隔离测试市场与可执行资源

2026-12-15 · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [主仓入口](../README.md) · [P24w Windows 发行](P24-windows.md) · [P24k 市场配置与隔离快照](P24-market.md) · [P03 契约 v1](契约v1.md)

本文件记录 P24h 初版及 P24h2 返工的主仓 CLI、便携模式、隔离测试市场接线与 Windows 可执行资源。P24h2 仅写入 `crates/desktop/src/cli.rs`、`crates/desktop/tests/cli.rs` 与本文件；未改 `packaging/windows/` 包装脚本、根清单、`Cargo.lock`、共享文档或其他仓库，未提交、推送、发布或派工，未重编 Release，未触碰用户桌面、剪贴板、凭据、注册表和正式目录，也未触碰 `target/soak`。

## 一、Windows 便携启动接口（供包装脚本修改方接线）

### 1. 触发标记、数据根与重解析点限制

- 在 `runba.exe` 同级目录放置名为 `Runba.portable` 的**无内容普通文件**即可启用便携模式。直接双击 `runba.exe`（无参数）或命令启动（`start` 或省略 `start` 的选项）都走同一检测。
- 标记必须是普通文件且大小为 0：符号链接、Windows 重解析点（含目录联接）、目录和非空文件都直接报错退出 1，**不会静默回落到用户正式目录**；`current_exe()` 无法定位时同样明确失败。
- **便携目录及子目录不得经重解析点跳转**：校验从程序目录本身开始，递归检查已存在的便携目录及子目录（含 `data`、`data/runba-production` 及其配置/数据/缓存/日志与更深子目录）不存在符号链接、Windows 目录联接（junction）或其他 `FILE_ATTRIBUTE_REPARSE_POINT` 对象；创建存储目录后会再次复核四个存储目录的 canonical 真实路径仍位于 `<exe_dir>/data` 内。发现连接点即报出具体路径并退出 1，拒绝在任何联接目标（如正式 `%APPDATA%\Runba`）创建目录或探针文件。
- 便携模式未指定 `--isolated-root` 时，使用 `StoragePaths::under_root(StorageEnvironment::Production, <exe_dir>/data)`，即：

```text
<exe_dir>/data/runba-production/config
<exe_dir>/data/runba-production/data
<exe_dir>/data/runba-production/cache
<exe_dir>/data/runba-production/logs
```

- 便携分支**不读取或修改** `APPDATA`、`LOCALAPPDATA`、`USERPROFILE` 等环境变量，不调用 `StoragePaths::for_environment(Production)`，不创建 `%APPDATA%\Runba`、`%LOCALAPPDATA%\Runba` 或 `runba-test` 目录。
- 索引仍使用 `IndexConfig::default()` 的真实系统来源（刷新周期 15 秒），插件与系统服务仍使用 `StorageEnvironment::Production` 的真实权限绑定，不因为便携模式降级为测试权限或自定义空索引。
- 启动前通过 `StoragePaths::ensure_created` 和四个目录的实际写入探针验证权限；目录被文件占用、只读或权限不足时，在平台初始化前返回退出码 1，stderr 以统一“原因 / 实际状态 / 恢复操作”输出目录、错误种类与恢复建议。
- **标记丢失保护**：若 `Runba.portable` 缺失但程序目录同级已存在便携数据（当前布局 `data/runba-production`，或旧包装布局 `data/Roaming/Runba`、`data/Local/Runba`），所有启动与 IPC 控制命令都失败关闭并输出可恢复提示，不会静默改用安装版正式目录或 `default` profile。恢复方法：继续便携版时在程序目录重新创建无内容的普通空文件 `Runba.portable` 后重试；改用安装版时先备份并移走同级便携数据目录再启动。程序不会自动创建标记或删除数据。
- 显式 `--isolated-root` **完全优先**于便携标记、便携数据缺失提示及其目录检查：隔离启动跳过便携标记/目录探测，使用 Test 环境与隔离根，不会读写或创建同级便携 `data/`，也不会因损坏标记或缺失标记提示被阻塞。

### 2. 默认 profile 与命令控制

- 三种缺省 profile 相互独立：
  - 安装版：`default`
  - 便携版（同目录存在空普通 `Runba.portable`）：`portable`
  - 显式隔离根启动（`--isolated-root` 且未指定 `--profile`）：`isolated`
- 显式 `--profile <名称>` 始终原样保留，包括便携模式与隔离模式。
- 隔离启动默认使用独立 `isolated` profile，绝不命中安装版 `default` 或便携版 `portable` 的单实例互斥量与 IPC 命名空间；即使程序目录存在损坏的便携标记或缺失标记但有便携数据，隔离启动仍按其隔离根与独立 profile 运行。
- **隔离实例控制命令**：`toggle`、`quit`、`status`、`rebind` 不接受 `--isolated-root`；控制默认隔离实例请在同一或任意 `runba.exe` 上显式传 `--profile isolated`，例如：

```powershell
runba.exe start --isolated-root "$env:TEMP\runba-iso" --hidden
runba.exe status --profile isolated
runba.exe toggle --profile isolated
runba.exe quit --profile isolated
```

启动隔离实例时若指定了自定义 `--profile custom`，后续控制命令沿用同一 `--profile custom`。从便携目录执行未带 `--profile` 的控制命令仍操作 `portable`，从安装版目录执行操作 `default`，都不会自动命中 `isolated`。
- `--version`、`--help`、`--smoke` 不依赖便携标记，即使标记异常或目录不可写也可用于诊断。

### 3. 包装脚本（由其他人修改）需要做的事

1. 在便携包解压目录提供零字节普通文件 `Runba.portable`（打包时加入或由启动脚本用 `type nul > "%RUNBA_HOME%\Runba.portable"` 之类无内容方式创建，避免写入 BOM、换行或文本）；不要把标记替换为目录、符号链接或非空文件。
2. 移除旧 `Runba.cmd` 对 `APPDATA` / `LOCALAPPDATA` 的重定向，直接调用 `"%RUNBA_HOME%\runba.exe" %*` 并转交退出码；不需要新增 `--portable-root` 参数，也不要再传测试参数。
3. 更新 `packaging/windows/files/README.txt`、`verify.ps1` 等处的便携数据路径校验：旧 `data\Roaming\Runba` 与 `data\Local\Runba` 只在缺标记恢复提示中作为旧布局识别，当前便携写入路径为 `data\runba-production\{config,data,cache,logs}`；同时按包装约定将 `Runba.portable` 纳入便携 ZIP 条目清单与哈希说明。
4. 旧的 `Runba.cmd` 即便仍设置环境变量，源码在标记存在时也会忽略这些重定向而写入同目录 `data/`；但缺标记且旧布局已有数据时会失败关闭提示恢复。包装脚本和验收脚本仍应同步修改，避免说明与检查过期。

## 二、隔离测试市场 `--test-market`

### 1. 参数与安全约束

```text
runba [start] --profile <独立名称> --isolated-root <绝对路径> --test-market <绝对路径> [--shortcut <快捷键>] [--hidden]
```

- `--test-market` 只允许出现在启动命令（`start` 或省略 `start` 的选项），`toggle`/`quit`/`status`/`rebind` 传该参数返回用法错误退出码 2。
- `--test-market` 与 `--isolated-root` 都要求绝对路径；相对路径、缺值、重复指定在解析期拒绝（退出码 2）。
- `--test-market` **必须同时显式指定 `--isolated-root` 和显式 `--profile`**；profile 不能是 `default`、`portable` 或 `isolated`，确保隔离测试实例与安装版、便携版及默认隔离实例的 IPC 命名空间分离。建议每次 E2E 使用唯一 profile，并在 `toggle`/`quit`/`status` 时传相同 `--profile`。
- 快照根是解包后的离线测试市场根，需包含 `catalog.json`、`catalog.json.minisig`、`public-key.txt` 与 `artifacts/<包>.runba`（例如 `dist/developer/runba-offline-test-market-1.0.0.zip` 解包后的根目录）。
- 隔离根与快照根不得相同或互相嵌套（包含 Windows 大小写无关与已存在祖先规范化检查）；在创建任何隔离目录前拒绝并返回退出码 1，防止缓存或插件数据写入测试快照。`MarketConfig::isolated_snapshot` 还会再次拒绝缓存目录与快照根重叠。

### 2. Test 优先与市场接线

- `--test-market` 存在时强制 `StorageEnvironment::Test`：存储位于 `<isolated-root>/runba-test/{config,data,cache,logs}`，索引只扫描 `<isolated-root>/apps`（500ms 刷新），`LivePlugins` 使用测试拒绝型系统绑定；显式隔离根完全优先于便携标记及便携数据提示，绝不进入 Production 存储或正式用户目录。
- 缓存目录固定为 `<isolated-root>/runba-test/cache/plugin-center`，通过 `MarketConfig::isolated_snapshot(&cache_dir, &snapshot_dir)` 构造真实 `MarketConfig`（完整 Ed25519 验签、序号防回退、包摘要复核与离线本地传输），再以 `LivePlugins::with_market(market)` 注入组合根。
- 快照中的 `public-key.txt` 只进入该 `MarketConfig` 实例的密钥环，不回写 `production_keyring()`，不读取运行时 `RUNBA_MARKET_URL` / `RUNBA_MARKET_PUBLIC_KEY`，也没有任何命令行或环境变量可注入生产公钥。未传 `--test-market` 的安装版/便携版仍走原 `LivePlugins::for_environment(Production)`（内部 `MarketConfig::production` 只使用构建期配置）。
- 参数组合或快照布局非法时在启动平台与 GPUI 窗口前退出 1；错误列出快照布局要求、隔离根分离要求与恢复方向。

### 3. 离线 E2E 使用示例（本轮未启动 GUI）

```powershell
# 1. 解包到与隔离根完全分离的临时目录
Expand-Archive dist/developer/runba-offline-test-market-1.0.0.zip -DestinationPath "$env:TEMP\runba-e2e\market"
# 2. 使用唯一 profile 与独立隔离根启动（隔离 E2E 环境）
runba.exe start --hidden --profile p24h-e2e-1 --shortcut Ctrl+Alt+Shift+F8 `
  --isolated-root "$env:TEMP\runba-e2e\iso" --test-market "$env:TEMP\runba-e2e\market"
# 3. 用相同 profile 控制该实例
runba.exe status --profile p24h-e2e-1
runba.exe quit --profile p24h-e2e-1
```

本轮按范围只执行窄测 CLI 与隔离单元测试，没有实际启动上述 GUI 进程。

## 三、Windows 可执行图标与版本资源

- 将已生成的 `packaging/windows/runba.ico` 原样复制为 `crates/desktop/resources/windows/runba.ico`（12,532 字节，SHA-256 `0219cceb8b45404b3661bfa2a486a3eb69d08dce564578dc03a374025b32310e`，两端文件哈希一致）。
- `crates/desktop/build.rs` 读取 Cargo 的 `CARGO_PKG_VERSION` 及主/次/修订号，生成 `OUT_DIR/runba_version.gen.rc`，由 `runba.rc` 统一编译清单、图标与 `VERSIONINFO`；同时输出 `rerun-if-changed=resources/windows/runba.ico` 与版本环境变量监听，版本升级不会残留旧资源。
- `runba.rc` 保留 `runba.manifest.xml`（Common Controls v6、`asInvoker`、`PerMonitorV2`）的原有嵌入方式，新增 `1 ICON "runba.ico"` 与生成的版本资源。版本字符串使用完整 `CARGO_PKG_VERSION`（当前 `1.0.0`），数值字段为 `1,0,0,0`，其余字段为 `CompanyName=Runba`、`ProductName=Runba`、`FileDescription=Runba`、`InternalName=runba`、`OriginalFilename=runba.exe`。
- 未重编 Release；只读检查针对先前窄测生成的 Debug 二进制 `target/debug/runba.exe`：`VersionInfo.FileVersion=1.0.0`、`ProductVersion=1.0.0`、`ProductName=Runba`、`OriginalFilename=runba.exe`；PE 内存在 `Microsoft.Windows.Common-Controls`、`requestedExecutionLevel level="asInvoker"` 与 `PerMonitorV2` 清单文本；`ExtractAssociatedIcon` 提取的 32x32 像素与 `packaging/windows/runba.ico` 的 32x32 像素 SHA-256 完全一致（`EDF8958886DB565C79F6931F55862CB037A41EED5BECCEA6B31D69F3642027AC`）。

## 四、改动文件

| 文件 | 改动 |
|---|---|
| `crates/desktop/src/cli.rs` | P24h：便携标记检测与 Production `under_root` 数据根、启动前写入预检、`--test-market` 参数约束/路径重叠检查/`isolated_snapshot` + `with_market` 接线。P24h2：显式隔离根完全优先并采用独立默认 `isolated` profile、便携目录树重解析点递归拒绝与创建后 canonical 包含复核、缺失标记但已有便携数据失败关闭与恢复提示、帮助文案与单元测试 |
| `crates/desktop/tests/cli.rs` | P24h：`--test-market` 参数/非法快照/重叠、Windows 便携标记/profile/环境目录零触碰、阻塞数据根测试。P24h2：显式隔离根忽略损坏标记与缺失标记便携数据、缺失标记失败关闭及恢复、便携目录联接拒绝且不触碰目标、`isolated` profile 参数拒绝与帮助断言 |
| `crates/desktop/build.rs` | 生成并嵌入准确版本资源，监听图标/版本变化，保留清单嵌入 |
| `crates/desktop/resources/windows/runba.rc` | 增加图标与生成版本资源引用，保留清单 |
| `crates/desktop/resources/windows/runba.ico` | 从 `packaging/windows/runba.ico` 原样复制的嵌入图标 |
| `docs/P24-host.md` | 本文件：包装脚本接口、隔离优先与 profile 控制规则、重解析/缺标记恢复、隔离测试市场规则、资源与验证证据、风险与未覆盖 |

## 五、窄测命令与结果

环境：Windows 11 x64、PowerShell 7、项目 Rust 1.100.0。当前工作树 `Cargo.lock` 包含其他任务的 patch 条目且 `--locked` 会要求更新，因此每次 Cargo 窄测均用 `--offline` 并把 `Cargo.lock` 逐字节备份恢复；P24h2 最终 `Cargo.lock` SHA-256 仍为 `765C1428FCCEA9A72FA439D555D77EA1117A4AA22658CBD6FEA6BB85C2BAB4CC`，未改变锁文件内容。

```powershell
rustfmt --edition 2024 --check crates/desktop/src/cli.rs crates/desktop/tests/cli.rs
cargo test --offline -p runba-desktop --test cli
cargo test --offline -p runba-desktop --lib cli::tests
```

P24h2 实测结果：

| 验证 | 结果 |
|---|---|
| `rustfmt --edition 2024 --check crates/desktop/src/cli.rs crates/desktop/tests/cli.rs` | 通过 |
| `cargo test --offline -p runba-desktop --test cli` | **13 项通过，0 失败**（P24h 10 项 + 新增：隔离根忽略损坏标记/缺失标记便携数据、缺失标记失败关闭与恢复、便携目录联接拒绝且目标无写入） |
| `cargo test --offline -p runba-desktop --lib cli::tests` | **13 项通过，0 失败**（P24h 9 项 + 新增：隔离启动上下文覆盖便携与默认 IPC、缺失标记+已有便携数据/旧布局恢复提示、便携目录/数据根/嵌套子目录/便携根本身目录联接拒绝、隔离选项忽略便携上下文） |
| 测试临时目录与联接清理 | 单元与集成测试均在系统临时根构造并清理；测试只使用自建 `TestDir`/`IsolatedWorkspace` 与 `APPDATA`/`LOCALAPPDATA` 哨兵路径，未访问真实用户数据或系统目录 |
| Debug 二进制资源只读检查（P24h 既有） | 版本 `1.0.0`、图标 32x32 像素匹配、Common Controls v6 清单文本存在，均通过；本轮未重编 Release 或重新检查 Release 产物 |

P24h 初版窄测为集成 10 项、单元 9 项通过；P24h2 在其上增加并保持全部通过。当前工作树有其他任务并行修改 `crates/plugin-center/` 等模块，本轮未修改或回退它们，未运行全量/Release 构建或 clippy。

## 六、风险与未覆盖

1. **Release 与现成发行包未重打**：按任务约束未重编 Release；`dist/windows-x64/` 既有便携包/安装包仍是旧二进制（不含 P24h/P24h2 便携逻辑、图标与版本资源），且 `packaging/windows/files/Runba.cmd` 可能仍为旧环境重定向实现。需要包装脚本修改方加入 `Runba.portable`、移除环境重定向、更新 README/verify 的路径断言后，再按发行门禁重编 Release 并复验；P24w 仍存在待重编项。
2. **未执行真实桌面/完整 GUI 启动**：本轮只测 CLI 解析、启动前存储/便携目录/快照预检与隔离单元接线，未实际双击或隐藏启动 GUI 进程；真实托盘/热键/窗口显示、便携首次启动创建 SQLite 与索引、默认隔离 profile 的真实 IPC 唤起/控制、以及 `--test-market` 解包真实六包后的界面安装/立即使用 E2E 需在 P25 或授权桌面测试中复验；本轮未触碰真实桌面、剪贴板、凭据、注册表与正式用户目录。
3. **重解析点检查边界**：启动前递归扫描已存在的便携目录及子目录并校验规范路径包含关系，覆盖预置目录联接与嵌套子目录联接；不防御运行期间（检查后、写入前）的并发替换竞态，也不拦截启动后由外部进程新创建的联接。跨平台代码使用 `symlink_metadata`/符号链接判断，但 Windows 目录联接仅在本机 Windows 临时根实测。
4. **缺标记提示与旧布局**：恢复提示识别新 `data/runba-production` 与旧 `data/Roaming/Runba`、`data/Local/Runba`；不会自动补建 `Runba.portable` 或迁移/删除旧数据，需要用户按提示明确恢复或移走数据。若只是空目录残留也会触发失败关闭，用户可移走空目录或补建空标记。
5. **隔离控制需要显式 profile**：默认隔离实例使用 `isolated` profile，控制命令不带 `--profile` 时仍按安装版/便携版默认解析，不会命中隔离实例；需文档中的 `--profile isolated`（或启动时自定义的同一 profile）。若用户手动把自定义 profile 与另一个正在运行实例取同名，仍可能共用同一 IPC 命名空间；E2E 应使用唯一 profile。
6. **只读路径 ACL 与运行环境**：阻塞文件占用的启动前错误与现有错误文案由测试覆盖；未通过修改 Windows ACL 构造真实只读目录再运行（避免改动系统权限），仅依赖 `OpenOptions` 写探针的标准错误映射。测试只使用隔离临时根和哨兵，未触碰真实用户数据、用户桌面或 `target/soak`。
