<!-- @author kongweiguang -->

# Runba

跨平台桌面启动器与插件宿主：快捷键唤起、输入几个字母、回车启动；关闭全部外置插件后，应用索引、搜索和设置仍可独立使用。

## 当前状态

- 版本 **1.0**，插件协议与 API 为 **v1**。主窗口、应用索引与搜索、插件包管理、`action`/`script`/`nsh` 运行时、SDK、CLI、设置、剪贴板历史、六款官方插件以及 Windows/Linux/macOS 构建与验收脚本已落地。
- **2026-12-16 本地交付**包含 Windows x64 安装包、Windows 离线试用目录和 Linux x64 DEB，均为未签名测试构建。正式发行仅提供 Windows `setup.exe`、Linux `.deb` 和 macOS `.dmg`。签名、公证和 GitHub Releases 手动草稿流程已准备，正式凭据待配置，发布须另获授权。[发行清单与校验和](docs/发行清单.md)
- **正式市场站点、市场公钥和在线更新源均未配置**：插件中心显示“正式市场未配置 · 仅本地导入”，六款官方工具当前不能从正式市场安装；原版 `runba.*` 本地包也会被保留 ID 保护拒绝。隔离测试市场必须同时显式指定 `--isolated-root`、独立 `--profile` 与 `--test-market`，仅使用 Test 环境，不能当作正式市场。
- 主仓 `check`、`smoke`、`acceptance`、`package` 均通过。Windows x64 安装版 26/26、试用搜索 12/12、`wx` 与二维码 33/33。Linux x64 在 WSL Ubuntu 22.04 的隔离 X11/Wayland 环境通过 99/99，DEB 通过 23/23。[本地验收记录](docs/发行清单.md#五本地验收记录)

## 本地离线试用入口（Windows x64）

已有试用目录时，双击 **`dist\preview\Runba-Preview.cmd`**，按 `Ctrl+Alt+Shift+F10` 唤起。六款工具可从「插件中心 → 发现」按需安装。试用无需管理员权限，也无需配置正式市场。

需要生成或更新副本时，先退出试用实例。准备脚本使用 `dist\windows-x64\` 中的便携测试 ZIP 和 `dist\developer\` 中的离线测试快照，在同一目录更新时保留 `workspace\` 和额外文件。

```powershell
# 在仓库根目录生成或更新试用目录（默认 dist/preview；已有副本可加 -OutDir <目录>）
pwsh -NoProfile -File .\packaging\preview\prepare-preview.ps1

# 启动、查看状态、退出或隐藏启动（路径相对仓库根；进入试用目录后直接运行 .\Runba-Preview.cmd 亦可）
dist\preview\Runba-Preview.cmd
dist\preview\Runba-Preview.cmd status
dist\preview\Runba-Preview.cmd quit
dist\preview\Runba-Preview.cmd --hidden
```

试用入口固定使用 `--profile runba-preview`、隔离根 `workspace/`、`--include-system-apps` 和随附的 `market/` 测试市场。它只读扫描本机标准应用来源，允许手动启动应用。索引、图标缓存、设置和插件数据保存在 `workspace/runba-test/`。旧空索引会自动重建。Test 环境禁用真实系统剪贴板、文件选择器、通知、自动粘贴、密钥和联网。[试用目录说明](packaging/preview/README.md)

- **搜索与选择**　窗口按工作区居中，可从输入栏空白处拖动。输入名称、拼音或首字母，单按方向键切换结果，按回车执行。手动选中的目标消失后，回车无动作，再按方向键可重新选择。[键盘与窗口操作](docs/使用手册.md#唤起搜索内容与键盘)
- **匹配与隐私**　普通文本按命令能力或精确关键词匹配，点击「插件中心搜一搜」才带入关键词。普通文本和完整网址不会自动触发即时命令。启用搜索历史后，插件和自定义动作只记录最近使用和全局频次，参数正文不进入启动器历史或搜索学习。[隐私设置](docs/使用手册.md#权限隐私与插件互调)
- **插件更新**　随附测试快照序号为 `2`，六款插件均为 `1.0.1`。旧版试用用户保留 `workspace/`，更新副本并重启后，可在「插件中心 → 可更新」逐个确认升级。[更新已有试用插件](docs/使用手册.md#更新已有试用插件)

## 文档

- [使用手册](docs/使用手册.md)：安装、本地离线试用、默认键与故障回退、搜索与内容粘贴、别名/固定/独立快捷键、文件打开、插件面板、权限隐私、六款工具与测试市场、离线、备份恢复、升级与卸载。
- [插件开发指南](docs/插件开发指南.md)：三类可运行示例、脚手架、Skill、CLI、命令权限与跨插件调用、窗口动作、隔离安装、打包与升级、签名测试市场。
- [发行清单](docs/发行清单.md) 汇总本地安装包与 SHA-256、组件版本、验收证据、正式发行条件和实机缺口。
- [插件与应用契约 v1](docs/契约v1.md) · [SDK 开发入口](sdk/README.md) · [CLI 文档](sdk/packages/cli/README.md)
- [核心架构与模块边界](docs/架构.md) · [P01 技术验证（历史记录）](docs/P01-技术验证.md)
- [实施计划](../../docs/实施计划.md) · [实施进度](../../docs/实施进度.md) · [界面设计](../../docs/界面设计.md)
- 发行与验证细节：[Windows 发行](docs/P24-windows.md) · [Linux 发行](docs/P24-linux.md) · [macOS 打包](docs/P24-macos.md) · [发行入口与签名交接](docs/P24-release.md) · [开发者与离线测试材料](docs/P24-developer.md) · [市场信任与隔离快照](docs/P24-market.md) · [更新清单与升级交接](docs/P24-update.md) · [Windows 成品隔离验收](docs/P25-windows.md) · [原应用图标修复](docs/P25-icons.md)

## 仓库结构

| 路径 | 职责 |
|---|---|
| `crates/desktop/` | 唯一桌面组合根与 `runba` 二进制；CLI、平台会话、设置/插件/剪贴板/交互接线 |
| `crates/launcher-view/`、`crates/ui/` | GPUI 启动器主窗口、网格/菜单/IME 交互、别名/固定管理和错误展示边界 |
| `crates/app-index/`、`crates/search/` | 三端应用发现、图标缓存、索引与本地搜索排序 |
| `crates/domain/`、`crates/application/` | 领域生命周期/代次规则、端口编排、取消/超时与退出清理 |
| `crates/platform/`、`crates/infrastructure/` | Windows/macOS/Linux 系统适配、文件打开与快捷键；目录隔离、SQLite 存储、备份恢复、脱敏日志 |
| `crates/contracts/`、`crates/market-signature/` | v1 生成类型/校验器、市场 Ed25519 签名与快照验证 |
| `crates/plugin-manager/`、`crates/plugin-host/`、`crates/plugin-runtime/` | `.runba` 预检/事务安装/回滚/权限、宿主引擎与生命周期 |
| `crates/script-runtime/`、`crates/nsh-runtime/` | QuickJS 脚本工作进程与 NSH TSX 嵌入实例、隔离实例通道 |
| `crates/plugin-center/`、`crates/settings-view/` | 插件中心窗口、签名目录缓存/隔离快照；设置窗口与事务回读 |
| `crates/xtask/` | 纯 Rust 工程入口：`check`、`smoke`、`acceptance`、`bench`、`package` |
| `sdk/` | JSON Schema、权限/宿主方法目录、SDK/UI/CLI/脚手架、模板、示例与开发 Skill |
| `packaging/` | Windows/Linux/macOS 打包、正式签名门禁、许可清单、开发者离线套件与更新清单工具 |
| `tests/` | 平台隔离验收、发行脚本自测与成品验收入口 |
| `fixtures/` | 早期外置 TSX 源码、两版 JS 包和坏包历史样本 |
| `docs/` | 使用手册、开发指南、契约、技术验证与各阶段验收说明 |
| `dist/` | 本地打包输出（被忽略，不随普通提交入库） |

同工作区兄弟仓库：[官方插件仓](../runba-plugins/README.md)（六款插件源码与独立发包评估）、[市场仓](../runba-market/README.md)（静态签名市场登记/发布流水线）。

## 工具链

- 项目级 **Rust 1.100.0**（`rust-toolchain.toml`）；依赖锁定 `gpui-kit 0.13.0`、`gpui-fast 0.1.22`、`nsh-platform-gpui 0.9.0`，Windows 构建使用 Common Controls v6 清单。P01 技术验证记录见 [`docs/P01-技术验证.md`](docs/P01-技术验证.md)；当前产品入口是主程序，不再是原型示例。
- **Node.js 24+ / npm 11**：构建和运行 SDK、CLI、脚手架与插件打包；`nsh` 运行时的构建需要外部 **nsh 0.9.0** CLI（`RUNBA_NSH_BIN`、`--nsh-bin` 或 `PATH`），仓库不捆绑该编译器。
- Python 3 仅部分 Windows 成品验收工具读取隔离 SQLite 时需要；开发普通宿主或插件不需要。

## 构建与运行

在 `code/runba` 目录执行（Windows PowerShell 7）：

```powershell
# 构建桌面宿主、脚本 worker 与宿主安装桥
cargo build --locked -p runba-desktop -p runba-plugin-host -p runba-script-runtime --bins

# 版本、无窗口隔离冒烟、帮助
cargo run --locked -p runba-desktop --bin runba -- --version
cargo run --locked -p runba-desktop --bin runba -- --smoke
cargo run --locked -p runba-desktop --bin runba -- --help
```

`--smoke` 不显示窗口，使用系统临时目录下的隔离工作区验证启动、取消/超时/过期代次、退出清理与临时目录删除，结束后不保留正式数据。无参数 `runba` 等价于桌面 `start`；它需要桌面环境，使用 `--isolated-root`/`--test-market` 时请按[使用手册](docs/使用手册.md)或 CLI `--help` 的隔离规则运行。主程序还支持 `runba <单个绝对 .runba 路径>` 打开本地包预检（不直接安装），以及 `toggle`/`quit`/`status`/`rebind` 控制命令。

构建 SDK 与 CLI（离线方式，不执行 npm 发布）：

```powershell
cd sdk
npm ci
npm run verify

cd packages\sdk
npm run build
cd ..\ui
npm run build
cd ..\cli
npm run build
npm test
cd ..\create-runba-plugin
npm run build
npm test
```

需要离线分发的开发材料时，在仓库根执行 `node packaging\developer\package.mjs`，会在 `dist\developer\` 生成 `runba-developer-kit-1.0.0.zip`、`runba-offline-test-market-1.0.0.zip`、`MANIFEST.json`、`verification.json` 与 `SHA256SUMS`。归档名中的 `1.0.0` 是开发套件版本。以归档内 `catalog.json` 的 `sequence` 和插件版本确认所用快照。离线测试市场用于隔离验签、安装和更新测试。

## 验证与打包入口

```powershell
cargo xtask --help
cargo xtask check          # fmt、严格 clippy、workspace locked test、SDK verify
cargo xtask smoke          # 透传 runba --smoke
cargo xtask acceptance     # Windows 私有桌面验收序列；非 Windows 明确报告平台缺口
cargo xtask bench          # 跨平台搜索基线与 Windows Release 桌面基准；非 Windows 报缺口
cargo xtask package        # 默认本地测试打包（见发行入口文档）

# 单项工程门禁
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

- `cargo xtask package` 默认使用本地测试模式，遇到正式发行环境变量会拒绝继续。正式打包需要受保护的配置、平台签名或公证及独立验签。GitHub 草稿默认关闭。[发行入口](docs/P24-release.md)
- 开发、测试、正式目录严格分离：测试/验收只使用系统临时目录、仓库内被忽略目录或私有桌面；不得读写真实用户配置、正式插件目录、真实剪贴板/凭据或操作真实桌面。新增或修改的 Rust/TS 函数按协作约定写中文函数级注释并保留 `@author kongweiguang`。

## 已知范围

本轮只交付本地产物。完整范围见[使用手册「平台差异与已知限制」](docs/使用手册.md#7-平台差异与已知限制)。

- **Windows**　x64 在私有桌面验证了安装、原生图标、应用搜索、插件安装与离线恢复。ARM64 构建与运行、真实托盘、微软拼音、物理多屏混合 DPI、睡眠唤醒、资源管理器关联和交互式安装卸载仍待实机验证。真实剪贴板、凭据存储和第三方前台自动粘贴也未实测。
- **Linux**　x64 使用 Xvfb/Openbox、Weston 和独立 `dpkg` 根目录验收。ARM64 构建与运行、真实 GNOME/KDE、Portal 授权、Fcitx5/IBus、物理多屏、托盘、文件关联、真实剪贴板和密钥环仍待验证。Wayland 对剪贴板历史和快捷键改绑有限制。[Linux 验收记录](docs/P23-linux.md)
- **macOS**　Apple Silicon 和 Intel 实机构建、运行与系统拼音等交互暂缓。现有记录仅覆盖脚本、静态检查和隔离负测。
- **性能与发行**　保留已提前停止的采样，24 小时长测和进一步压缩内存暂缓。正式发布前还需配置正式市场与更新源、签名及公证凭据，按实际分发内容核对并随包提供第三方许可。
