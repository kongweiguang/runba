<!-- @author kongweiguang -->

# P23 Linux 跨平台适配验收（WSL Ubuntu-22.04 / Xvfb / Weston）

2026-12-16 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [界面设计](../../../docs/界面设计.md)

## P25linuxUX3 · Linux x64 安装版复验

本轮使用主仓 `7901ed6` 上含 P25match7、P25match8 和 P25t6 的实际工作树。WSL Ubuntu 22.04 x86_64、Rust 1.100.0、离线 `--locked --offline`。总脚本退出 0，**图形 99/99、DEB 23/23**。`dist/linux-x64/` 已更新为本地未签名安装版，未发布。后文各轮的哈希和通过数仅对应各自的历史候选。

### 复跑与证据

```bash
P25_LINUX_TASK=P25linuxUX3 RUSTUP_AUTO_INSTALL=0 CARGO_NET_OFFLINE=true bash tests/platform/linux/run_linux_ux.sh
(cd dist/linux-x64 && sha256sum -c SHA256SUMS.txt)
```

第一条命令独占既有 WSL 缓存，在新目录构建和验收，保留原始打包脚本生成的 `.deb.sha256` 和 `SHA256SUMS`，不会自动更新 `dist`。第二条命令校验本轮另行生成的交接文件。GUI 与 DEB 报告从 `P25_LINUX_TASK` 读取任务号，避免把后续复验标成 UX2。

证据根为 `target/p25linuxUX/p25ux-7UFMwj/`，下方路径均相对此目录。`execution/run.exit`、`execution/preflight.exit`、`execution/verify.exit`、`execution/readback.exit` 均为 0。

- `source.before`、`source.built`、`p25ux-WvV0k5/source.after`、`source.final` 逐字节一致。364 项输入清单 SHA-256 为 `1119f4e17f686ab0f5531fae013d16d3932514c49187d6905fc7f2bbab81fa63`。从 Cargo `.d` 文件核对宿主、安装桥、脚本工作进程各自引用的 262、86、60 个仓内输入，详见 `cargo-inputs.json`。`compiled.sha256` 单列 `integration.rs`、`plugins.rs`、`backend.rs`、`state.rs` 和 `controller.rs`，均出现在 `runba.d` 且实测摘要一致。
- `p25ux-WvV0k5/gui/report.json` 记录从隔离 `dpkg` 安装目录启动的 99 项检查和 60 张截图。全部截图已逐一核对大小和 SHA-256。`p25ux-WvV0k5/panels.png` 对照两种图形环境的六款面板和 Wayland 返回状态。X11 热键首次唤醒、IPC 和再次热键唤醒分别为 567、220、248 ms，均低于脚本原 800 ms 阈值。另测焦点恢复、连续重启、`.runba` 路径转发、排队、取消和重试。Weston 嵌套及 headless 无 `wl_seat` 均通过，Runba 未设置 `DISPLAY`，通过合成器截图核对渲染。
- `market.json` 与报告中的 `officialMarket` 核对测试快照序号 2、六款 `1.0.1` 包及离线保留。测试市场 ZIP SHA-256 为 `098a079979b08de0f08f9e4bdf2e71fe7861b8a57fb1c42686e578fb4bf26601`。六包与插件仓 `dist/artifacts/` 逐字节一致，由 X11 插件中心安装后保持 `active`、`market-test`、`official=false`。X11 和原生 Wayland 都实际打开面板并用 Esc 返回。截图中 `worksheet` 和 `jsonfmt` 搜索词被带入插件并出现输入错误提示。剪贴板历史显示未授权，未读取真实剪贴板。面板开合通过不代表所有插件操作都已验证。
- `p25ux-WvV0k5/deb.json` 记录 23 项检查。安装包为 `1.0.0`，隔离首启零预装，`--smoke` 14/14。测试使用独立 `dpkg --root` 和数据库，空库下忽略系统依赖记录，桌面缓存刷新由隔离替身接收。派生测试包只用于升级与故障注入。正常升级到 `1.0.1`，截断解包被拒后旧版本仍完整，`1.0.2` 配置中断留下 `half-configured`，同版本修正包重装恢复，再拒绝截断的 `1.0.3`，最后 purge 成功。三次预期故障的原始退出码均为 1。9 个隔离数据文件在各阶段的摘要相同，系统 dpkg 与缓存检查点未变。

### 成品和回读

`bin.sha256`、`unpacked.sha256`、`p25ux-WvV0k5/payload-deb.tsv`、GUI 和 DEB 报告中的三件摘要全部一致。另用 `dpkg-deb -x` 独立解包并逐件 `cmp`。汇总见 `verified.json`，最终目录校验见 `dist-readback.txt`。旧版五文件含 AppImage 保存在 `prior-linux-x64/`，原始摘要在 `execution/prior.sha256`。

| 文件 | 字节 | SHA-256 |
|---|---:|---|
| `runba` | 143659328 | `bfc8de29dc4bd83be9f6b01f6a566a1928b97c6c265db36f81adef2149705b58` |
| `runba-plugin-host` | 17910944 | `10d9973ab56d3e8d794e4c6c143bf02614923d13ee74cd1ce9a5a95a9abead22` |
| `runba-script-worker` | 2460672 | `80ab4764375ede35858b90b6916b88e144a8ce15f26fec03a301c2eaa520428b` |
| `Runba-1.0.0-linux-x64.deb` | 40950060 | `a8593c89c2bedadc9f50fd994b1e7925e0eee8b74a332960c9815924054f6a35` |
| `Runba-1.0.0-linux-x64-manifest.json` | 1504 | `c920ee0fcc270581be8e71ab7ce386c2b0aa4076b16154f55e6bd98f33ceb7b5` |
| `SHA256SUMS.txt` | 194 | `eac4a7c389e0e1e8c591f0d7a202e13cbfb5b95c60d97669328fbcfd5bbe6751` |

`dist/linux-x64/` 只含表中最后三项。交接 manifest 标注 `signed=false`、`distribution=local-test`，`SHA256SUMS.txt` 列出 DEB 和 manifest。回读时两项均为 `OK`，重新计算的完整清单与文件逐字节一致。此命名按本次交接要求生成，仓库 Linux 打包脚本与 `xtask` 默认仍使用 `.deb.sha256` 和 `SHA256SUMS`。

### 历史异常与剩余限制

- UX2 曾因测试进程缺少 sbin 路径、Openbox 未找到主题、旧版固定 600 高假设而失败。新版 1280×800 工作区下实际面板为 800×528，按居中上沿和 12 px 底部余量核验，Esc 后还需恢复查询态尺寸。历史一次首次热键唤起 3556 ms 超阈值，后续未复现，不能由单次通过推断长期延迟。旧候选曾发生源码漂移或被暂停，保留在其他 `target/p25linuxUX/` 子目录。
- 本轮 `build.log` 有 `runba-app-index` 的 9 条 Linux 警告，涉及 `icon.rs`、`launch.rs` 与 `windows_settings.rs` 的未使用项。未改 Rust、未复跑 Linux 严格 Clippy 和全量库测试。
- 未验证 ARM64 实机、原生 GNOME/KDE 与 Portal 授权、Fcitx5/IBus、真实多屏与 GPU、托盘、文件管理器双击、真实剪贴板和密钥环、真实系统安装及跨发行版依赖解析。正式签名、更新源、macOS 与 24 小时长测不在本轮范围。

---

## P25l5 续修记录（最新 P25f3 六包 + Linux 真实 `.runba` 打开请求）

2026-12-15 · 执行者 Pi L / P25l5 · 写范围仅限 `tests/platform/linux`、`docs/P23-linux.md` 与既有隔离目录；未改主仓源码、锁文件或清单，未提交推送发布，未触碰 `target/soak`。基线提交 `308ec7c`（`aadc11c` 已修正 Unix `take_open_files` 归属；P25o4 主控记录严格 clippy 与 449 项 libtest 通过，本轮只改测试/文档，未重跑 `check_linux.sh`）。

### 1. 实际命令与构建

- 在 WSL Ubuntu-22.04 隔离环境（`RUSTUP_AUTO_INSTALL=0`、Rust 1.100.0、`CARGO_NET_OFFLINE=true`、`--locked --offline`，复用隔离共享根（`<p23-temp>`）的增量 target 与离线 Cargo 缓存）执行：
  - `P23_REBUILD=1 bash tests/platform/linux/run_p23_linux.sh` → **退出码 0，92 PASS / 0 FAIL**，报告 `tests/platform/linux/evidence/report.json`（task=P25l5，33 张截图，已递归替换为相对语义路径，泄露扫描无命中）。
  - `bash tests/platform/linux/preserve_release_artifacts.sh` 后 `sha256sum -c SHA256SUMS` → 三项 OK，`artifacts/manifest.json` 标记 task=P25l5；三件与 `target/release/` 哈希逐字节一致。
- Release 重编：`build_linux.sh` 增量编译 **29.25s**，`runba` 143,566,920 B；`build_seed_market.sh` 离线 locked 重编 **42.89s**，seed 辅助 18,884,824 B。

| 产物 | 大小（字节） | SHA-256 |
|---|---|---|
| `runba` | 143,566,920 | `1b8f60714e9fd7698a1d9a9e7a04a2a2b8b34e791eac2b1a11be79730265a9ad` |
| `runba-plugin-host` | 17,910,944 | `10d9973ab56d3e8d794e4c6c143bf02614923d13ee74cd1ce9a5a95a9abead22` |
| `runba-script-worker` | 2,460,672 | `80ab4764375ede35858b90b6916b88e144a8ce15f26fec03a301c2eaa520428b` |

验收辅助 `runba-p23-seed-market`：18,884,824 B，`bb4f2f063588f9bbb123ec2ae2a74ee86302b408c5718da662cfec06fab7ab2d`（不属发布三件，未写入 artifacts 三件清单）。

### 2. 最新 P25f3 六包与离线测试市场确认

- `market_snapshot.py` 新增 `verify-artifacts`：校验 `dist/developer/runba-offline-test-market-1.0.0.zip`（SHA-256 `5575b28827211bd3d97cfc1eca3c3f74de79c6168e8e30648f74bbd0c341947e`）内嵌六包与插件仓最新 `dist/artifacts/` 六包逐字节一致，全部通过。
- 六包摘要：calculator 115,563 B `4720b420...`；clipboard 70,983 B `b399a573...`；code-helper 150,204 B `2d177541...`；json-editor 74,352 B `43570c68...`；password 61,333 B `3b7e0538...`；qrcode 107,098 B `c59658c7...`。
- 测试市场快照：`keyId=D5BE4E41EF38FB79`，`catalog=f9d913b798367739b3db7a1f9cfbd2dce5fd2ef341d95bda19a2c7a9f2f21488`，快照整目录 digest=`c499e9c1a26bf2a461fbab4e5a868527dff65df8ea8f8592f50eff51c85bcfb7`，真实安装后 `cacheGeneration=seq-1-f9d913b79836-3749-1`；六款均 active 1.0.0、`source.kind=market-test`、`official=false`，安装前后快照摘要不变，不带 `--test-market` 离线重启仍保留并可用。
- 计算稿纸离线即时结果变化 267,855 像素；其余五款离线重启后真实面板变化 479,679 / 479,660 / 479,688 / 479,662 / 477,730 像素，均由原始 Esc 关闭。

### 3. Linux 真实 `.runba` 文件打开请求（场景 F + Wayland）

- 场景 F 用最小合法本地 `.runba` 包（Alpha 633 B `b1c1dda4...`、Beta 634 B `9d90bdd2...`，路径含空格与中文）验证：
  - **已有实例转发**：`--hidden` 启动隔离实例后执行真实 `runba <绝对路径> --isolated-root ... --profile ...`，退出码 0 并输出“Runba 已在运行，已转交打开插件包请求。”；自动打开独立插件中心窗口 `0x200001` 并显示本地包权限确认弹层，确认前零插件写入。
  - **确认期间第二请求**：再次用真实 CLI 转交 Beta，退出码 0；顶栏“待打开”计数变化 154 像素，当前确认未被覆盖，注册表仍为空。
  - **非法请求拒绝**：真实 CLI 错误后缀退出码 2，符号链接 `.runba` 退出码 1，均未进入安装链路。
  - **取消与重试**：原始 Esc 取消 Alpha 后自动预检队列中的 Beta（弹层标题变化 545 像素），零插件写入；Esc 取消 Beta 后再次用真实 CLI 请求同一 Alpha 路径重新进入确认（545 像素），仍零写入。
  - **冷启动**：`runba <绝对路径> --hidden --isolated-root ... --profile ...` 直接冷启动，插件中心独立窗口 `0x200001` 自动出现并进入确认弹层，确认前零安装，IPC quit 退出码 0 且 `清理=true`。
- **原生 Wayland（场景 D1）**：在 Weston x11 后端、`DISPLAY` 清空会话中通过 Unix IPC 转发同一真实 `.runba` 打开请求，退出码 0；Wayland 协议日志 `xdg_toplevel` 引用 15→24，Weston screenshooter 截图相对打开前变化 753,527 像素（95.8%），截图可见插件中心“确认安装 · P25l 打开测试甲 1.0.0 / 本地来源”确认弹层，隔离根零插件写入；退出码 0 且 `清理=true`。Weston headless 无 `wl_seat` 回归 6 项继续通过。
- 新增证据截图：`open-file-confirm`、`open-file-queued`、`open-file-second-confirm`、`open-file-retry-confirm`、`open-file-cold-confirm`、`wayland-open-file`；报告新增 `openFile` 摘要与 `officialMarket.artifactsVerified`。

### 4. 保留、边界与未覆盖

- 保留隔离共享根（`<p23-temp>`）下的 `target`、`cargo-home`、`userland` 和更新后的 `artifacts`（三件 + `SHA256SUMS` + `manifest.json`，task=P25l5），供后续 Linux 打包复用。
- 本轮未重跑 `check_linux.sh` 的严格 clippy 与全量 libtest（基线 P25o4 已通过；本轮未改 Rust 源码）；未点击确认安装本地打开包，只验证 P25o 契约的预检确认/排队/取消/重试与零写入。
- 既有缺口未变：真实 GNOME/KDE Wayland Portal/GlobalShortcuts、Fcitx5/IBus、真实剪贴板/密钥环/多屏/GPU/托盘，Production 更新原生对话框与真实更新源仍未验；Windows/macOS 本轮未编译验证。

---

## P25l4 阻塞记录（跨模块编译错误，未完成最终验收）

2026-12-15 13:52 按派工执行最终验收命令，均在任何产品测试/新产物生成前被 Linux 编译错误阻断：

- `P23_STRICT_CLIPPY=1 bash tests/platform/linux/check_linux.sh` → 退出码 101；
- `P23_REBUILD=1 bash tests/platform/linux/run_p23_linux.sh` → 退出码 101（`build_linux.sh` 的 `cargo build --locked --offline --release` 阶段）。

确凿定位：

```text
error[E0407]: method `take_open_files` is not a member of trait `HostShell`
  --> crates/desktop/src/launcher/unix_platform.rs:209:5
   |
209 |     fn take_open_files(&mut self) -> Vec<PathBuf> {
210 |         self.session.take_open_files()
211 |     }
   |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ not a member of trait `HostShell`
```

根因与修正点（本轮写权限仅含 `tests/platform/linux`、`docs/P23-linux.md` 与既有隔离构建目录，未修改主仓源码）：

- `crates/desktop/src/launcher/runtime.rs:116-119` 将 `take_open_files` 定义在 `RuntimeHost` trait（默认返回空），`runtime.rs:149-152` 在 `#[cfg(windows)] impl RuntimeHost for PlatformRuntime` 中实现，`runtime.rs:1067` 通过 `self.platform.take_open_files()` 调用；
- `crates/desktop/src/launcher/unix_platform.rs:148` 是 `impl HostShell for UnixHostShell`，但方法 `take_open_files` 被放在该 impl 的 `209-211` 行；`HostShell` trait（`backend.rs:443-465`）没有此方法，而 `impl RuntimeHost for UnixHostShell` 从 `unix_platform.rs:214` 才开始；
- 应将 Unix 的 `fn take_open_files` 从 `impl HostShell for UnixHostShell` 移入 `impl RuntimeHost for UnixHostShell`（与 Windows 的 RuntimeHost 实现一致），不应把方法加到 `HostShell` trait，因为主循环调用的是 `RuntimeHost`。

本轮结果：最新 P25p8 代码的严格 clippy、libtest、release 重建、Xvfb/Weston GUI、最新六包测试市场验收均未执行；保留的 release 三件与 staging 仍为上一轮 P25l 产物（未被本次失败覆盖）。

---

## P25l2 续修记录（严格 clippy 清零 + 其余五款插件离线面板）

本轮仅改 `crates/search/tests/app_index.rs`、`crates/plugin-manager/src/files.rs`（Linux 诊断）、`tests/platform/linux` 与 `docs/P23-linux.md`；按派工未重建 P25l 已构建的 Linux 原生二进制（target/release 与 artifacts staging 仍为 P25l 哈希 `55df...` / `c39c...` / `c296...`），未做大重编/全量 libtest，未改系统/用户配置、未提权、未全局跟踪、未再派工、未提交推送发布、未触碰 `target/soak`。

### 1. 变更与诊断修复

- `crates/search/tests/app_index.rs`：将仅被 `#[cfg(windows)] mod windows_apps` 使用的 `IndexPlatform`、`ActionKind`/`IconKind`/`MatchField`/`ResultKind`/`ResultSource`、`assert_match`/`assert_valid_outcome` 移入该模块；外层仅保留跨平台测试实际使用的 `AppIndex`/`IndexConfig`、隔离存储、`SearchEngine` 与 `builtin_command`。Windows 模块测试逻辑与断言不变。
- `crates/plugin-manager/src/files.rs`：`is_link_or_reparse` 在非 Windows 直接返回 `metadata.file_type().is_symlink()`；Windows 分支保留 `metadata.file_type().is_symlink() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0`，原有符号链接与 junction/重解析点拒绝语义不倒退。
- `tests/platform/linux/run_p23_linux.sh`：场景 E 离线重启（不带 `--test-market`）后，增加其余五款插件的真实面板打开/关闭回归：原始键入视图命令关键词（`clipboard`/`batch`/`jsonfmt`/`password`/`qrcode`）→ 回车进入约 600 高内嵌 NSH 面板 → 截图与搜索态做像素差异 → 原始 `Escape` 关闭回启动器并校验窗口高度；报告任务更新为 P25l2，截图归档增至 27 张。

### 2. 命令与实测结果

- **Linux 严格 clippy（完整 workspace、所有 target、无 allow）**：
  - `cargo clippy --locked --offline --release --workspace --all-targets -- -D warnings` → **退出码 0，16.12s**；P25l 遗留的 `crates/search/tests/app_index.rs` 与 `crates/plugin-manager/src/files.rs` 诊断全部消除。
- **局部测试**：
  - `cargo test --locked --offline --release -p runba-search --test app_index` → **1 passed / 0 failed**。
  - `cargo test --locked --offline --release -p runba-plugin-manager` → **33 passed / 0 failed**（lib 13、p11_install 5、p11_lifecycle 12、p11_market 3）+ doc-tests 0。
- **Xvfb/Openbox + Weston GUI（复用 P25l 已构建三件，未重编）**：
  - `bash tests/platform/linux/run_p23_linux.sh` → **退出码 0，76 passed / 0 failed**，27 张截图，报告 `tests/platform/linux/evidence/report.json`（task=P25l2，无本机绝对路径泄露）。
  - 其余五款插件在**不带 `--test-market` 离线重启后**全部真实打开并 Esc 关闭：
    - `runba.clipboard`：查询 `clipboard` 打开 800×600 面板，搜索→面板变化 479,679 像素；
    - `runba.code-helper`：查询 `batch` 打开 800×600 面板，变化 479,660 像素；
    - `runba.json-editor`：查询 `jsonfmt` 打开 800×600 面板，变化 479,688 像素；
    - `runba.password`：查询 `password` 打开 800×600 面板，变化 479,662 像素；
    - `runba.qrcode`：查询 `qrcode` 打开 800×600 面板，变化 477,730 像素；
    - 五款均由原始 `Escape` 关闭并确认窗口高度恢复至 <580；原六款测试市场安装、P24k6 缓存/来源枚举、calculator 即时结果与离线保留等 71 项保持通过。

### 3. 保留与缺口

- Release 三件未重编；共享隔离 target/release 与 artifacts staging 仍为 P25l 哈希（`runba` `55df6f47...`、`runba-plugin-host` `c39cadd7...`、`runba-script-worker` `c296fcec...`），保留增量缓存。
- Windows 重解析点功能：Windows 分支检查原样保留，但受“Windows 正在重构建、最终整树重编等主控再派”约束，本轮未做 Windows 编译或实机验证；Linux 侧仅验证 symlink 逻辑不告警且插件管理 33 项测试通过。
- 未重跑完整 workspace libtest（本轮按任务只跑局部测试与严格 clippy）；真实 GNOME/KDE Wayland Portal、IME、真实剪贴板/密钥环、Production 更新入口原生对话框仍为既有缺口。

---

## P25l 续修记录（Linux 全量复验 + 六款原版离线测试市场集成）

本轮只写 `tests/platform/linux`、`docs/P23-linux.md` 与 WSL 隔离缓存；未改 host/测试之外源码、锁或清单，未改系统/用户配置、未提权、未全局跟踪、未再派工、未提交推送发布、未触碰 `target/soak`。复用 `/var/tmp/runba-p23l2` 保留的 Rust 1.100.0、离线 Cargo 缓存、用户态字体/Weston 资产与增量 target。

### 1. 新增/变更的验收工具

- 新增 `tests/platform/linux/market_snapshot.py`（`@author` + 中文函数注释）：安全解包官方六包离线测试市场 ZIP（拒绝路径穿越/非普通文件），校验 P24k6 `artifacts/` 布局、六款原 ID、目录/签名摘要、`expected.json`/`test-market.json`，计算快照整目录摘要；并校验插件中心 `state.json` 的 `cacheGeneration` / `generations/<代>` 三件完整一致，以及安装注册表中六款均 `active 1.0.0`、`source.kind="market-test"`、`source.official=false`、`publisher_id=runba`、包摘要/大小与目录一致、无 `runba-production` 写入。
- `tests/platform/linux/x11_driver.py`：新增 `all_titled_windows`/`find_window_by_title` 与 `find-title <text>` 命令，支持插件中心独立普通窗口按标题定位（兼容原窗口列表与 XTest 操作）。
- `tests/platform/linux/run_p23_linux.sh`：任务前缀/报告任务更新为 P25l；新增**场景 E**完整集成：解包 `dist/developer/runba-offline-test-market-1.0.0.zip` 到临时目录 → 用现有 release 二进制 `start --hidden --isolated-root ... --profile ... --test-market <临时快照>` → 核对零插件/Test 布局 → 品牌菜单『检查更新』隔离安全 → 打开真实插件中心窗口 → 核对 P24k6 缓存代数 → 在同一插件中心 UI 逐行点击并确认安装六款原版官方包 → 验证六款注册表来源/摘要与安装目录 → 验证安装前后快照摘要不变 → 退出并不带 `--test-market` 离线重启，验证六款保留、来源仍 `market-test`、计算稿纸即时结果渲染、插件中心仍可访问 → 有序退出。
- `tests/platform/linux/preserve_release_artifacts.sh`：任务标记更新为 P25l；新增 6 张场景 E 截图（`official-market-center`、`official-market-confirm`、`official-market-installed`、`official-market-offline-home`、`official-market-offline-instant`、`official-market-offline-center`），报告 `report.json` 增补 `officialMarket` 快照/缓存/安装/离线摘要与场景 E 检查。

### 2. 构建、严格 clippy 与 libtest 实测

- Release 重建（最新并行 P25v3 工作树，`RUSTUP_AUTO_INSTALL=0`、`--locked --offline`、Rust 1.100.0）：`bash tests/platform/linux/build_linux.sh` 退出 0，增量 **21.19s**：
  - `runba` 140,838,688 B SHA-256 `55df6f471daf2e073428bab949822afa6dde549c589d56865e8079c1df7aaf74`
  - `runba-plugin-host` 17,907,256 B SHA-256 `c39cadd750d507fa9be0436ea924bd0d14720cc76e7c87ca3cd0cae84c438218`
  - `runba-script-worker` 2,460,632 B SHA-256 `c296fcecb8e586737be46cbbb2da81056c6982fa8c6d303ef1ce4456c9fe47ed`
  - 已同步到保留 WSL `artifacts/` staging（`manifest.json` task=P25l；`SHA256SUMS` `sha256sum -c` 三项 OK），保留增量 target/cargo-home/userland。
- **完整严格 clippy**：`cargo clippy --locked --offline --release --workspace --all-targets -- -D warnings` **退出码 101**；剩余诊断全部在本任务授权范围外，未修改产品源码：
  1. `crates/search/tests/app_index.rs:8,9,12`：Linux 目标下 `unused_imports`——顶层导入 `IndexPlatform`、`ActionKind`、`IconKind`、`MatchField`、`ResultKind`、`ResultSource`、`assert_match`、`assert_valid_outcome` 仅被 `#[cfg(windows)] mod windows_apps` 使用，导入未加 cfg 门控；
  2. `crates/plugin-manager/src/files.rs:205`：`clippy::needless_bool`——`is_link_or_reparse` 在非 Windows 下 `if metadata.file_type().is_symlink() { true } ... false` 可简化为直接返回 symlink 判断（同时保留 Windows 重解析点分支）。
- **完整 libtest**：`cargo test --locked --offline --release --workspace --lib --no-fail-fast` **退出码 0，335 passed / 0 failed / 0 ignored（20 个 lib 目标）**。
- **Xvfb/Openbox + Weston GUI**：`bash tests/platform/linux/run_p23_linux.sh` **退出码 0，71 passed / 0 failed**，22 张截图，报告 `tests/platform/linux/evidence/report.json`（无无关绝对路径）。

### 3. 场景 E 六款离线市场实测证据

- 输入：`dist/developer/runba-offline-test-market-1.0.0.zip` SHA-256 `737472332c8d3147dbd48a81dfc8ee6d2cf5885f2fb3fe3b7f74012df289e901`；解包快照 sequence=1、keyId `D5BE4E41EF38FB79`、catalog SHA-256 `ebdb10f6179c6ea3bb6379719d817f73a457cf5e062e044918e0dc3c4194c8ef`、整目录 digest `29fc63319f30496176823ea717a8d2ebd35bc727228dc20f4a22619947e6f659`（安装前后摘要不变）。
- 六款原 ID 按目录顺序经真实插件中心 UI 安装：`runba.calculator`、`runba.clipboard`、`runba.code-helper`、`runba.json-editor`、`runba.password`、`runba.qrcode`，全部 `active 1.0.0`、`source.kind=market-test`、`source.official=false`、包摘要/大小与快照目录匹配、安装目录存在；隔离根无 `runba-production`。
- P24k6 缓存：根 `runba-test/cache/plugin-center/state.json` 包含 `cacheGeneration=seq-1-ebdb10f6179c-2691-1`、`sourceHost=snapshot.runba.invalid`、`keyIdHex=D5BE4E41EF38FB79`、`lastDigest=ebdb...`，对应 `generations/<代>/` 的 `catalog.json`/`catalog.json.minisig`/`state.json` 三件完整且与根镜像一致；安装后再次校验仍一致。
- 离线保留：有序退出后不带 `--test-market` 重启同一隔离根，六款仍 `active` 且来源枚举保持 `market-test/official=false`；计算稿纸即时结果仍渲染（画面变化 267,855 像素）；插件中心窗口仍可打开；再次有序退出。
- 更新入口诊断：在 Test 隔离模式点击品牌菜单『检查更新』可达、不崩溃、不弹真实系统弹框且不访问网络；但该模式 `UpdateRuntime` 不创建协调器，点击没有可见反馈，为按设计的安全空操作。**生产环境**原生更新对话框、真实更新源检查/下载/安装交接尚未在隔离环境验证（未访问网络、未操作用户桌面），已作为缺口报告主控。

### 4. P25l 缺口

- 严格 workspace clippy 仍因 `crates/search/tests/app_index.rs` 与 `crates/plugin-manager/src/files.rs`（均超出本任务写入范围）失败；需对应负责人修复后重跑严格门禁。
- 真实 GNOME/KDE Wayland Portal/GlobalShortcuts、Fcitx/IBus 输入法、真实剪贴板历史与系统密钥环、真机多屏/GPU/托盘未验；六款包均完成真实插件中心安装与离线注册表保留，但除 calculator 即时结果外未逐一打开其余五款面板；未验证 Production 更新入口真实对话框/安装交接。
- 验收包含并行 P25v3/P22c 工作树改动（基线 `5c3c98d`、dirty=84）；保留的 artifacts 与本次重建三件哈希一致，后续并行改动需重跑本脚本并重新 staging。

---

## P23l5 续修记录（app-index/session clippy 清零与 vendor 核查）

本轮仅改 `crates/app-index`、`crates/platform/src/unix/session.rs`、`tests/platform/linux` 与 `docs/P23-linux.md`；xtask 与 plugin-center 属其他任务，仅跑小范围检查并报告诊断，未越权修改。按派工未重编全部 release、未重跑 GUI，仅复用保留的 WSL `/var/tmp/runba-p23l2` 增量 target/cargo-home 做小范围检查；未改锁/清单、系统或用户配置，未提交推送发布，未触碰 `target/soak`。

### 1. 实际变更

- `crates/platform/src/unix/session.rs`：`wait_for_session_release` 中 `if previous_socket.is_none() { if let Some(target) = current { ... } }` 合并为 let-chain，消除 `collapsible_if`；不改变等待旧套接字/锁释放与并发 start 新会话替换语义。
- `crates/app-index/src/model.rs`：仅 `#[cfg(windows)]` 测试 `entry_actions_validate_against_v1_contract` 使用的 `runba_contracts` v1 校验导入加 `#[cfg(windows)]`，消除 Linux `unused_imports`；Windows 测试保留全部导入与对 `ActionKind`/`IconKind`/`ItemId`/`ResultItem`/`ResultKind`/`ResultSource`/`validate_action`/`validate_result_item` 的使用。
- `crates/app-index/src/shortcut.rs`：仅 `#[cfg(windows)]` 测试使用的 `TestEnv` 导入加 `#[cfg(windows)]`；跨平台首项快捷方式解析测试继续使用 `LnkSpec`/`build_lnk`。
- `tests/platform/linux/vendor/README-P23l3.md`：增加 `@author kongweiguang` 标记、上游 `gpui-fast-linux 0.1.22` crates.io 校验值/仓库与完整 Apache-2.0 `LICENSE`（10,238 字节）说明；保留变更说明、原始补丁与上游修复后移除步骤。
- 报告：`tests/platform/linux/evidence/linux-checks.json` 追加 `p23l5` 记录；本文件追加本节。

### 2. 小范围检查与证据

```bash
# 严格 clippy（无任何 allow；仅授权模块）
cargo clippy --locked --offline --release -p runba-app-index -p runba-platform --all-targets -- -D warnings
# 退出码 0（13.63s）

# 小范围 libtest
cargo test --locked --offline --release --lib -p runba-app-index -p runba-platform
# runba-app-index 31/31、runba-platform 55/55 通过，退出码 0
```

- `rustfmt --edition 2024` 检查 3 个修改 Rust 文件退出 0；`git diff --check` 退出 0。
- 保留 P23l4 完整 workspace libtest 308/308 记录于 [evidence/linux-checks.json](../tests/platform/linux/evidence/linux-checks.json)；本轮未重跑完整 workspace/GUI，`/var/tmp/runba-p23l2/artifacts` 仍为 P23l3 release 三件，P24 打包前需增量重建并复核。

### 3. 其他责任人模块诊断（只读检查，未修改）

- **xtask（他人）**：`cargo clippy --locked --offline --release -p xtask --bin xtask -- -D warnings` 退出码 101：
  - `crates/xtask/src/package.rs:820`、`1107`：`manual_is_multiple_of`；
  - `crates/xtask/src/package.rs:827`、`1459`：`chunks_exact_to_as_chunks`。
  - 前轮 `main.rs` 的 `PackageOptions` 缺少 `build_only` 编译错误在当前工作树已由 P24x 修复，本轮检查未再出现。
- **plugin-center（他人/P24k4）**：`cargo clippy --locked --offline --release -p runba-plugin-center --lib -- -D warnings` 退出码 101：
  - 当前并行工作树编译错误：`crates/plugin-center/src/view.rs:3094` 的 `match source.kind` 未覆盖 `runba_plugin_manager::SourceKind::MarketTest`（`E0004`）；
  - 此前编译通过时的既有 clippy 告警仍为 `crates/plugin-center/src/view.rs:112` 的 `large_enum_variant`。
- **vendor/路径泄露核查**：`vendor/README-P23l3.md`、补丁文件与 `tests/platform/linux/evidence/` 未发现本机绝对路径或用户名；`vendor/gpui-fast-linux/` 保留上游 `LICENSE` 全文、`README.md`、`Cargo.toml`、`Cargo.toml.orig`、`src/` 与变更补丁，上游原始源码测试里的 `/tmp/...` 为上游自带通用测试字面量（未修改，不是本机路径泄露）。

### 4. P23l5 缺口

- 完整 workspace clippy/完整 libtest 未在本轮重跑：派工要求仅已有 WSL 小范围检查，且 plugin-center 当前处于其他任务并行编辑的编译失败状态；待 xtask/plugin-center 负责人修复后由主控统一重跑 `cargo clippy --workspace --all-targets -- -D warnings` 与全量 libtest。
- release 三件与 GUI 未重建/重跑；保留 P23l4 的 308 库测记录与 P23l3 的 57/57 GUI 证据，最新源码需在打包前增量重建并复跑 `run_p23_linux.sh`。

---

## P23l4 续修记录（四项 Linux libtest、clippy 与 Portal Close 超时）

本轮在 P23l3 57/57 基线上修复四项 Linux libtest、允许范围内 clippy 诊断与 P23q 报告的 Portal 错误分支关闭超时，并补齐回归；未修改根清单/锁、系统、用户配置或外部 registry，未提权、未再派工、未提交推送发布，未触碰 `target/soak`。为避免与 P22c Windows 重编压测同时跑重型 cargo，本轮只做小范围定向测试及完整 workspace libtest/clippy 检查，**未重建 release 三件、未重跑 X11/Wayland GUI 验收**；`/var/tmp/runba-p23l2/artifacts` 仍为 P23l3 产物，P24 打包前需增量重建并重跑 P23l3 场景核对新哈希。

### 1. 实际变更（仅限允许写入范围）

- `crates/app-index/src/discovery.rs`：`virtual_candidates` 按 cfg 区分可变绑定，消除 Linux `unused_mut`；`merge_candidates_dedups_by_real_target_and_arguments` 改用 `IndexPlatform::current()` 验证宿主真实临时文件（去重、优先级、参数与 skipped=1 断言不变）。
- `crates/launcher-view/src/model.rs`：文件上下文测试按宿主平台与 `MAIN_SEPARATOR` 构造路径（Windows 反斜杠、Unix 正斜杠），保留 `Path::file_name` 纯文件名、origin_paths、图片扩展名和集合标签断言。
- `crates/infrastructure/src/paths.rs`：新增 `join_platform_path` 按目标平台转换宿主分隔符，`resolve_default_paths` 的 Windows/macOS/Linux 分支统一使用；`paths_overlap_for`/`normalized_components_for` 按目标平台拆分组件与大小写；新增 `windows_layout_validation_is_host_independent` 验证任意宿主都会拒绝嵌套 Windows 路径。
- `crates/desktop/src/cli.rs`：新增 `validate_portable_data_root`，便携 data 根被文件占用时在启动平台前给出包含路径类型与“检查/移走同名文件”的明确错误；`ensure_storage_dirs_writable` 对底层文件系统错误补充可执行的检查建议。
- `crates/platform/src/unix/wake.rs`：新增 `WakeCallback`/`WakeSlot` 类型别名消除 `type_complexity`，控制行读取改 `while let` 消除 `while_let_loop`。
- `crates/platform/src/unix/native_linux.rs`：Portal 错误/取消分支的 4 处 `session.close().await` 统一改为 `close_portal_session`，与 shutdown 信号及 300ms `async_io::Timer` 竞争；`PortalThread::shutdown` 以 1000ms 有界等待回收，超时 detach 句柄，避免 D-Bus Close 无响应卡住 `native.shutdown` 与会话锁释放。新增 `portal_close_is_bounded_by_timeout_and_shutdown`（验证超时、shutdown 取消和正常 Close 均正确）及 `portal_shutdown_join_is_bounded_when_worker_ignores_cancel` 两个回归。
- `crates/plugin-center/src/production_config.rs`：核对当前工作树第 217 行已使用 `block.as_chunks::<4>()`，无 P24k2 时报告的 clippy 诊断，本轮未改动此文件。
- `tests/platform/linux/vendor/README-P23l3.md`：修正许可证说明——上游发布包只含 `LICENSE` 全文（Apache-2.0，10,238 字节），未包含 `Cargo.toml` include 所列的 `NOTICE`；补充上游修复后移除 `[patch.crates-io]`、`workspace.exclude`、锁同步与 vendor 目录的步骤；保留完整 `LICENSE`、`README.md`、`Cargo.toml(.orig)` 与 `src/`（未改根清单/锁）。

### 2. 小范围与完整测试命令及结果

- 小范围定向：
  - `cargo test --locked --offline --release -p runba-platform --lib`：**55 passed / 0 failed**（含新增 2 项 Portal 回归与 P23q/23p wake/ipc/session 回归）。
  - `cargo test --locked --offline --release --lib -p runba-app-index -p runba-launcher-view -p runba-infrastructure -p runba-plugin-center`：**31/31、13/13、49/49、11/11 全通过**（infrastructure 含新增 Windows 布局回归）。
  - `cargo test --locked --offline --release --lib -p runba-desktop`：**84/84 通过**（便携错误回归修复验证）。
- 完整 libtest：`cargo test --locked --offline --release --workspace --lib --no-fail-fast` → **退出码 0，308 passed / 0 failed / 0 ignored（20 个 lib 目标）**。
- 小范围/变更 crates clippy：
  - `cargo clippy --locked --offline --release --lib -p runba-platform -p runba-app-index -p runba-launcher-view -p runba-infrastructure -p runba-plugin-center -p runba-desktop -- -D warnings -A clippy::collapsible-if -A clippy::large-enum-variant`：**退出码 0**；允许的两个 lint 仅用于绕过范围外文件既有诊断，允许范围内文件无新增警告。
- 完整严格 clippy：`cargo clippy --locked --offline --release --workspace --all-targets -- -D warnings`：**退出码 101，仍未通过**；剩余诊断全部在本任务授权写入范围外/并行任务文件（未越权修改）：
  1. `crates/xtask/src/main.rs:640` 编译错误：`PackageOptions` 缺失 `build_only` 字段（并行 P24x 改动，导致整包 clippy 提前失败）；
  2. `crates/xtask/src/package.rs:820,1107` `manual_is_multiple_of`、`827,1459` `chunks_exact_to_as_chunks`（并行 P24x）；
  3. `crates/platform/src/unix/session.rs:501` `collapsible_if`（P23q 文件；本轮仅允许 wake/native_linux.rs）；
  4. `crates/app-index/src/model.rs:575-576` 测试 cfg 的 `unused_imports`、`crates/app-index/src/shortcut.rs:551` `unused TestEnv`（既有测试警告；本轮仅允许 discovery.rs）；
  5. `crates/plugin-center/src/view.rs:112` `large_enum_variant`（既有/并行文件；本轮仅允许 production_config.rs）。
- 格式：对 6 个修改的 Rust 文件执行 `rustfmt --edition 2024 --check` 退出 0；`git diff --check` 退出 0。
- 报告：`tests/platform/linux/evidence/linux-checks.json` 已更新为 P23l4 结果（无绝对机器路径）；P23l3 的 `evidence/report.json` 保留为上次真实 GUI 证据（未改本轮 release 行为）。

### 3. P23l4 缺口

- 完整严格 clippy 仍受上述授权范围外/并行任务文件阻断，需主控协调 P24x、P23q 及 app-index/plugin-center 负责人清理后重跑 `check_linux.sh`；本轮不改界面/CLI 行为以绕过诊断。
- Portal 超时回归使用 Futures 超时/取消与阻塞线程夹具，未在真实 Wayland/xdg-desktop-portal 失联环境中制造 Close 无响应；真实 Portal 集成仍待主控在可用桌面环境验证。
- 本轮未重建 release 三件或重跑 57 项 GUI 验收，`/var/tmp/runba-p23l2/artifacts` 仍为 P23l3 版本；在 P24 Linux 打包前应增量构建并复跑 `run_p23_linux.sh`。

---

P23l3 基线记录（以下为上次 57/57 返工验收原文）：

P23l3 返工：在 WSL Ubuntu-22.04 隔离环境用锁定 Rust 1.100.0 重建当前工作树的 Linux **release** 三件，修复 X11 唤起取焦与 Wayland 无 `wl_seat` panic，按 P23r 第 5 项加固验收脚本，并实测真实 Xvfb + Openbox、Weston x11 与 Weston headless 无 seat 路径、NSH 面板 Esc/输入、同一官方插件包、smoke、隐藏态唤醒延迟及连续立即重启。未改系统软件或用户配置，未提权、未做系统跟踪、未连接真实桌面/剪贴板/密钥，未提交推送发布，未触碰 `target/soak`。证据见 [evidence/report.json](../tests/platform/linux/evidence/report.json)、[evidence/linux-checks.json](../tests/platform/linux/evidence/linux-checks.json) 与 `tests/platform/linux/evidence/screenshots/`（16 张截图）。

## 一、实际变更

- **X11 原生取焦（允许范围内产品代码）**
  - `crates/launcher-view/src/window.rs`：新增 `focus_launcher_window` 与 Linux 专用 `focus_x11_window`，通过 `raw-window-handle` 获取原生 XID 后用 `x11rb` 对已映射（IsViewable）窗口置顶并发送原生 `SetInputFocus`（`InputFocus::POINTER_ROOT` + `CURRENT_TIME`）；Wayland/非 Linux 句柄直接返回，不改窗口 `WindowKind::PopUp`/无边框悬浮样式。
  - `crates/launcher-view/src/adapter.rs`：新增 Linux 专用 `ensure_linux_focus`，在新建窗口（`focus=true`）和已存在窗口 `Show` 后先调用既有 `activate_window()`/内部聚焦，再以 8ms 间隔最多重试 25 次原生取焦；映射未完成时重试，Wayland 首次即返回。Windows/macOS 保留原分支代码。
  - `crates/launcher-view/Cargo.toml`：仅 `cfg(target_os = "linux")` 增加 `raw-window-handle = "0.6"`、`x11rb = "=0.13.2"`。
- **Wayland 无 `wl_seat` 根治（本地 vendored 上游补丁，不改外部 registry、不吞 panic）**
  - `tests/platform/linux/vendor/gpui-fast-linux/`：复制离线缓存中的 `gpui-fast-linux 0.1.22`（Apache-2.0，保留 `LICENSE`/`NOTICE`），仅修改 `src/linux/wayland/client.rs` 与 `src/linux/wayland/window.rs`，把 `wl_seat` 从必需全局改为可选：无 seat 时不绑定键盘/指针/数据设备、不创建 popup grab、跳过 seat 相关窗口移动缩放与 activation serial，窗口创建与 SHM 渲染继续；其他必需 globals 校验与 panic 行为未动。补丁见 `tests/platform/linux/vendor/P23l3-gpui-fast-linux-wl_seat.patch` 与 `README-P23l3.md`。
  - 根 `Cargo.toml`：`[patch.crates-io] gpui-fast-linux = { path = "tests/platform/linux/vendor/gpui-fast-linux" }`，并 `workspace.exclude` 该本地 crate。`gpui-fast-linux` 仅 Linux 目标编译，Windows/macOS 不编译该 crate。
  - 根 `Cargo.lock`：只改本地补丁 crate 去掉 registry source/checksum，以及 `runba-launcher-view` 增加 `raw-window-handle`、`x11rb` 边；未做无关依赖升级（首次 `cargo update` 产生的无关版本漂移已恢复，改用最小手工锁文件修正）。
- **P23r 第 5 项脚本修复（都在 `tests/platform/linux/`）**
  - 新增 `cache_guard.sh`：共享目录 `/var/tmp/runba-p23l2` 复用前校验 `OWNER=runba-p23l3-linux` 归属标记并在 fd 9 上持 `flock -n` 独占锁；子脚本继承 `P23_LOCK_HELD`/fd 9 时复核锁；路径必须位于专用 `runba-p23*` 临时前缀且拒绝共享根、系统根目录、`$HOME`、符号链接和 `..`。
  - `run_p23_linux.sh`：删除按 `ps` 命令路径扫描杀进程的越界清理，只回收本脚本记录的 PID/worker，使用 `/proc` 状态和有界等待（TERM 3s，必要时 KILL 同 PID），`quit` 等待最多 10s；每次工作目录使用唯一 `runba-p23l3-XXXXXX` 临时前缀并在清理前验证前缀；不再使用夹具强聚焦（移除 `focus_window`/`type_into_window`/`send_key` 辅助，全部改为原始 XTest 键入/组合键）；新增隐藏态 IPC/热键唤起延迟测量（20ms 轮询、800ms 阈值）、quit 返回后立即 start 连续 5 轮、Weston headless 无 seat 完整回归；证据报告生成时递归替换本次机器绝对路径为 `<work>/<target>/<cargo-home>/<assets>/<repo>/<host-home>` 等占位符，并清理 `zh-fonts.txt`/`userland-summary.json`/`wayland-info.txt`/`wayland-headless-info.txt`。worker 残留检查只检查本场景记录的 worker PID 与 cmdline，不再全表扫描其他进程。
  - `prepare_offline_cargo_home.sh`：默认 `mktemp` 唯一临时 CARGO_HOME；传入路径必须匹配专用前缀，明确拒绝 `/var/tmp/runba-p23l2` 本身及共享根下的 `target` 等非 `cargo-home` 目录；删除前加同前缀 `.lock` 的 `flock -n`。
  - `build_linux.sh`、`build_seed_market.sh`：校验 CARGO_HOME/target 路径；凡使用共享根先取得归属锁。
  - `prepare_userland_assets.sh`、`preserve_release_artifacts.sh`：校验解包/产物路径，涉及共享根时取得归属锁；保留脚本产物清单不再写绝对机器路径，任务标记更新为 P23l3。
  - 新增 `check_linux.sh`：Linux offline locked release 的 workspace clippy 与 `--no-fail-fast` libtest 入口（严格 `-D warnings` 可用 `P23_STRICT_CLIPPY=1`）。
- **文档**：`docs/P23-linux.md` 更新为 P23l3 实测记录；`tests/platform/linux/evidence/*` 更新为本次证据。

## 二、环境、构建与保留产物

| 项 | 实测值 |
|---|---|
| 系统 | WSL2 Ubuntu 22.04.5 LTS，x86_64，用户 root；隔离 Xvfb `1280x800x24` + Openbox；Restricted PATH 仅 xrandr/xdpyinfo/xrdb（故意无 xprop/xdotool/wmctrl） |
| 工具链 | WSL 现装 Rust `1.100.0-x86_64-unknown-linux-gnu`：`rustc 1.100.0 (0ef1bc386 2026-11-09)`、`cargo 1.100.0 (3acc79c0c 2026-11-05)`；全程 `RUSTUP_AUTO_INSTALL=0`、`CARGO_NET_OFFLINE=true`、`--locked --offline` |
| Node | 已有 WSL Node **v24.18.0**（SDK CLI 需要；默认 v20.19.5 不满足 engines） |
| 构建命令 | `env RUSTUP_AUTO_INSTALL=0 bash tests/platform/linux/build_linux.sh` → `cargo build --locked --offline --release -p runba-desktop -p runba-plugin-host -p runba-script-runtime --bins` |
| 构建结果 | 本地 vendored `gpui-fast-linux 0.1.22` 重新编译后，最终 release 增量重编 **19.74s**；`runba --version` → `runba 1.0.0` |
| 构建基线 | 验收运行期间 `gitHead=d72dad1`、`dirty=74`（包含并行 P24/P23q 等未提交改动；本任务仅改允许范围文件） |
| 共享缓存保护 | `/var/tmp/runba-p23l2/OWNER` = `runba-p23l3-linux`；`.p23.lock` 由脚本 flock 独占；并行运行拿不到锁会明确失败而不是互相覆盖；`prepare_offline_cargo_home.sh /var/tmp/runba-p23l2/target` 已实测拒绝且 target 保持完好 |
| 用户态资产 | Ubuntu jammy `.deb` 仅 `apt-get download` 到 `/var/tmp/runba-p23l2/userland` 后 `dpkg-deb -x` 解包，逐包校验 `apt-cache show` SHA-256；未 `apt install`、未写系统目录 |

最终 release 三件（保留在 `/var/tmp/runba-p23l2/artifacts/` 与 `/var/tmp/runba-p23l2/target/release/`，`SHA256SUMS` 已用 `sha256sum -c` 实测 OK）：

| 文件 | 大小 | SHA-256 |
|---|---|---|
| `runba` | 140,224,936 | `897c88164a2656aad7e708c4abe11badf400b262eb0bc6fab22dfafc6f709ff3` |
| `runba-plugin-host` | 17,901,464 | `aab77c6de73e547cea3d33accc3dde23e616e5d1ab98b6893decd367ee99a87c` |
| `runba-script-worker` | 2,460,632 | `c296fcecb8e586737be46cbbb2da81056c6982fa8c6d303ef1ce4456c9fe47ed` |

验收辅助（不属三件）：`target/release/runba-p23-seed-market` SHA-256 `6b7bb976e9675fadfd63a43c1188b102ebd876bce938b665a67ce8164067cfa1`（脚本复用既有产物，本轮未改其源码）。`artifacts/manifest.json` 任务标记为 `P23l3`，只列三个相对文件名、无机器绝对路径。

**保留的可增量构建与资产（均未清理，供 P24 Linux 打包）**：

- `/var/tmp/runba-p23l2/artifacts/`：三件、`SHA256SUMS`、`manifest.json`（约 154 MiB，校验通过）
- `/var/tmp/runba-p23l2/target/`：可增量 Cargo target，经本轮 release 构建与 clippy/libtest 检查后约 **7.7 GiB**
- `/var/tmp/runba-p23l2/cargo-home/`：离线临时 CARGO_HOME（约 212 MiB，符号链接复用只读缓存，不写用户缓存）
- `/var/tmp/runba-p23l2/userland/`：字体/Weston 解包与 shim（约 161 MiB）
- 临时工作目录 `runba-p23l3-*` 已按脚本清理；未残留本任务 Xvfb/Openbox/Weston/Runba/worker 进程。

## 三、复跑命令与最终结果

```bash
# 仓库根目录（相对路径），Windows 侧通过 WSL 调用；不再需要手工设置共享路径
bash tests/platform/linux/run_p23_linux.sh
# 强制重建 release 三件（可选）
P23_REBUILD=1 bash tests/platform/linux/run_p23_linux.sh
# Linux clippy + libtest（非严格 clippy 默认；严格模式加 P23_STRICT_CLIPPY=1）
bash tests/platform/linux/check_linux.sh
# 更新 artifacts 并复核
bash tests/platform/linux/preserve_release_artifacts.sh
sha256sum -c SHA256SUMS   # 在 artifacts 目录内
```

最终一次隔离运行（`run_p23_linux.sh`，退出码 0）：**57 PASS / 0 FAIL**，报告 `evidence/report.json`。关键结果：

- **Smoke**：`isolated_smoke` PASS — `exit=0 status=ok checks=14/14 workspaceRemoved=True`，隔离 HOME/XDG/disable 显示，无真实数据写入。
- **场景 A（Xvfb/Openbox，无夹具聚焦）**：
  - 前置普通窗口 `0x200001` 为 Openbox 活动且持有输入焦点；`--hidden` 启动后无窗口，XTest `Ctrl+Alt+Space` 唤起 800×237 窗口 `0x600001`（242,64，IsViewable）。
  - **X11 取焦修复 PASS**：显示后不手工 `XSetInputFocus`，`input_focus=0x600001`（override-redirect 窗口的 EWMH `active=none`，但 X 输入焦点已由产品取得）；原始 XTest 键入 `p23` 直接进入启动器，画面变化 **88,162 像素**；后续搜索、`Ctrl+A`/`Backspace`、启动、IPC 重开、Esc 清空与再次键入全部只用原始 XTest，无任何夹具聚焦调用。
  - `Esc` 清空（1,728 像素变化）后原始键入 `p23` 再次进入搜索态（1,728 像素变化）；`.desktop` 发现启动隔离夹具写入 `arg1=fixture-arg` 后窗口隐藏。
  - 隐藏后 Openbox 活动窗口与 X 输入焦点均恢复到前置窗口 `0x200001`；Restricted PATH 下日志无焦点降级/xdotool/wmctrl 回退。第二实例转发 `show` 原 PID 存活且窗口可见。
  - **隐藏态唤醒延迟**：首次热键唤起到窗口可见 **664ms**；隐藏态第二实例转发 `show`（IPC）到可见 **239ms**；隐藏态热键再次唤起 **255ms**，均低于 800ms 阈值（验证 P23p 事件唤醒生效，未复现约 1 秒定时器延迟）。
  - **quit 后连续立即重启 PASS**：`quit` 返回后不额外等待即连续发起 5 次 `start --hidden`（同 profile/隔离根），每轮均完成快捷键注册、有序退出（退出码 0、`平台=linux`、`清理=true`），无抢锁/套接字转发失败；最后无残留 `session.sock`。
- **场景 B（同一原版官方插件包）**：`runba.calculator-1.0.0.runba` SHA-256 `cb7638c0...db910`；本地来源安装被 `official-id-takeover` 拒绝（退出码 1）；临时签名市场经 P16 预检/P11 事务安装 `state=active/official=true/health_checked=true`；release 宿主原始键入 `12*34` 启动 `runba-script-worker`，即时结果变化 267,873 像素；回车进入 NSH 面板 800×600（479,738 像素变化）；原始 `Escape` 关闭面板返回启动器（479,738 像素），Esc 后原始键入 `worksheet` 直接进入启动器（64,278 像素）；视图命令面板 479,734 像素变化，鼠标点击返回关闭后原始键入 `x` 生效（264,265 像素）；quit 退出 0、`清理=true`、本场景 worker 已退出。
- **场景 C（用户态临时 CJK 字体）**：Fontconfig 临时配置枚举 30 条中文字体（`NotoSerifCJK/NotoSansCJK`），首页截图相对无字体基线变化 **74,319 像素**；未安装系统字体。
- **场景 D1（Weston x11 后端原生 Wayland）**：Runba `env -u DISPLAY` 仅用 `WAYLAND_DISPLAY`，Weston 公布 `wl_seat` 与 `xdg_wm_base`；IPC toggle 成功，协议日志出现 `xdg_toplevel`、800 宽 SHM buffer、attach/commit；Weston screenshooter 捕获 1024×768 非纯色画面（采样色数 **394**）；quit 退出 0、`清理=true`。
- **场景 D2（Weston headless 无 `wl_seat`，本轮修复重点）**：
  - `weston-info` 确认 headless 合成器**未公布 `wl_seat`**（`wayland_headless_no_seat` PASS）；
  - Runba 在无 seat 下启动**未 panic**、进程存活（`wayland_headless_no_panic` PASS），IPC toggle 成功（`wayland_headless_ipc_show` PASS），协议日志创建 `xdg_toplevel` 与 SHM buffer 并 attach/commit（`wayland_headless_native_surface` PASS）；
  - quit 退出 0、`清理=true`（`wayland_headless_quit` PASS）。原 P23l2 的 `Wayland compositor does not provide wl_seat` panic 已消除。

## 四、Linux clippy 与 libtest 实测（诚实记录未通过项）

工具链 `rustc/cargo 1.100.0`，全部 `--locked --offline --release`；原始命令与失败明细见 `tests/platform/linux/evidence/linux-checks.json`（无绝对机器路径）。

- **clippy**
  - `cargo clippy --locked --offline --release --workspace --all-targets`：**退出码 0**，通过但仍有既有 warning（`crates/app-index/src/discovery.rs:671-672` 的 `cfg(windows)` 变量在 Linux 为 unused_mut）。本任务未修改范围外源码去消除既有 warning。
  - 严格模式 `-- -D warnings`：**未通过**，全部为范围外/并行任务既有诊断：`crates/plugin-center/src/production_config.rs:217` 的 `clippy::chunks_exact_to_as_chunks`（并行 P24 代码），以及 `crates/platform/src/unix/wake.rs` 的 `collapsible_if`/`type_complexity`/`while_let_loop`（并行 P23p/P23q 文件，本任务未写入）。本任务改动文件完成编译与 clippy 检查，但工作区严格门禁仍待这些范围外负责人修复。
- **libtest**（`cargo test --locked --offline --release --workspace --lib --no-fail-fast`）：**278 passed / 4 failed / 0 ignored**（18 个 lib 目标）。本任务相关目标：`runba-platform` **53/53 通过**（含 P23p/P23q 的 Unix wake/ipc/session/quit 等待与立即重启回归）；`runba-launcher-view` adapter 定向测试 **3/3 通过**（全 crate 12/13，1 个为既有 Windows 路径模型测试）。其余 4 个失败均为范围外既有测试跨平台假设或并行 P24 改动，未修改：
  1. `runba-app-index` `discovery::tests::merge_candidates_dedups_by_real_target_and_arguments`：测试在 Linux 临时目录上用 `IndexPlatform::Windows` 构造 `/tmp/...` 路径，`AppEntry::validate` 按 Windows 绝对路径规则拒绝全部候选（skipped 5 而非 1）。
  2. `runba-launcher-view` `model::tests::contexts_detect_kind_and_keep_file_names_only`：测试输入 Windows 反斜杠路径样例，Unix `Path::file_name` 不把反斜杠当分隔符，断言失败；`model.rs` 不在本任务允许写入范围。
  3. `runba-infrastructure` `paths::tests::windows_default_paths_are_separated_by_environment`：Windows 路径字符串在 Unix `PathBuf` 拼接后得到反斜杠与正斜杠混合分隔符。
  4. `runba-desktop` `cli::tests::portable_storage_errors_are_explicit_before_platform_start`：便携数据目录被阻塞时的 Linux 错误路径文本与断言不一致（`Not a directory (os error 20)`），属并行 P24h 工作树 `cli.rs`。
- 本任务验收结论以真实 release 行为 `run_p23_linux.sh` 57/57 为准；工作区级严格 clippy 与全量 libtest 的上述失败已明确列出，未通过改测试、加忽略或掩盖方式处理。

## 五、实测证据明细

- **报告与截图**：`evidence/report.json` 记录 57 项检查、16 张截图的字节数/SHA-256、`appLogTails`（尾 10 行）与各二进制摘要；所有字段已替换为相对语义路径/占位符，未含无关绝对机器路径。截图覆盖 `x11-home`、`x11-raw-focus`、`x11-search`、`x11-reopen`、`x11-esc-clear`、`x11-esc-retype`、`plugin-home`、`plugin-instant`、`plugin-panel`、`plugin-panel-escape`、`plugin-worksheet`、`plugin-panel-command`、`plugin-panel-command-back`、`plugin-panel-command-type`、`cjk-home`、`wayland-weston`。
- **X11 焦点关键证据**：`x11_show_acquires_input_focus` PASS，`raw_focus_state` 为 `active=none input_focus=0x600001 prior=0x200001`，`x11-home → x11-raw-focus` 差异 `changedPixels=88162 bbox=[242,67,1042,301]`；隐藏恢复 `x11_focus_restored` 为 active/input_focus 均 `0x200001`。
- **唤醒延迟**：`x11_hotkey_wake_latency` 664ms、`x11_ipc_wake_latency` 239ms、`x11_hotkey_warm_latency` 255ms（均 20ms 轮询，阈值 800ms）。
- **Wayland 无 seat**：`wayland-headless-info.txt` 无 `wl_seat` 接口；`report.json` 的 `waylandHeadless` 日志尾含 `xdg_toplevel`/`create_buffer` 且无 `panicked`；`wayland_headless_*` 6 项全 PASS。
- **字体资产摘要**：`evidence/userland-summary.json` 保留 `fonts-noto-cjk`、Weston 9.0.0 与 11 个依赖包的固定 SHA-256 清单（路径替换为 `<assets>`）；`evidence/zh-fonts.txt` 30 条中文字体路径已替换为 `<assets>`。

## 六、发现的问题、边界与未覆盖项

1. **范围外/并行工作树门禁失败**：严格 clippy 的 `production_config.rs`（P24 并行）与 `wake.rs`（P23p/P23q 并行）诊断，以及全量 libtest 4 个既有/并行失败（`app-index`、`launcher-view::model`、`infrastructure::paths`、`desktop::cli`）未在本任务写入范围内修复；需主控协调对应负责人或另派。本任务改动未引入这些失败，且 `runba-platform` 53/53、launcher-view adapter 3/3 通过。
2. **真实 Wayland 桌面/Portal**：Weston 9.0.0 无 xdg-desktop-portal GlobalShortcuts；未验证真实 GNOME/KDE Wayland 的 Portal 快捷键授权成功/失败降级、真实 GPU/多屏缩放、纯 Wayland 焦点与 IME；D1 使用隔离 Xvfb 上的 Weston x11 后端，D2 使用 Weston headless 无 seat，均不能替代真机 Wayland 桌面验收。Wayland 未注入真实键盘/鼠标事件（仅协议 surface/buffer、IPC 与截图证据）。
3. **X11 真机**：Openbox 与真实 GNOME/KDE/多屏/GPU/睡眠唤醒有差异；无 SNI 托盘 watcher 时托盘不可用，托盘菜单未验；真实系统 IME、Fcitx5/IBus 中文组合输入与 Esc 优先级未验。
4. **插件与系统服务**：仅验证原版 `runba.calculator` 同包两条执行路径；其余五款官方包、市场 UI 下载、真实剪贴板历史、系统密钥环、文件对话框未在 Linux 验证；`--isolated-root` Test 环境拒绝真实剪贴板/密钥服务（未触碰真实剪贴板）。
5. **Windows/macOS 未在本轮重建**：根 `[patch.crates-io]` 只替换 Linux 目标依赖的 `gpui-fast-linux`，launcher-view 新依赖与 `ensure_linux_focus` 均按 `cfg(target_os = "linux")` 隔离，非 Linux 分支保留原代码；但本轮只在 Linux/WSL 实际编译运行，Windows/macOS 构建与行为未复跑，需主控在其平台回归。
6. **并行工作树持续变化**：验收时 `gitHead=d72dad1`、dirty=74；保留的 `/var/tmp/runba-p23l2/target`（7.7 GiB）可用于 P24 Linux 增量打包或后续复跑，但其他任务继续修改源码后应增量重建并重跑 `run_p23_linux.sh` 核对新哈希与结论。

## 七、交付文件

- 验收脚本与辅助（`tests/platform/linux/`）：`run_p23_linux.sh`、`build_linux.sh`、`build_seed_market.sh`、`prepare_offline_cargo_home.sh`、`prepare_userland_assets.sh`、`preserve_release_artifacts.sh`、`cache_guard.sh`、`check_linux.sh`、`make_test_market.mjs`、`x11_driver.py`、`png_diff.py`、`weston_module_shim.c`、`seed_market/{Cargo.toml,Cargo.lock,src/main.rs}`、`vendor/gpui-fast-linux/`、`vendor/README-P23l3.md`、`vendor/P23l3-gpui-fast-linux-wl_seat.patch`。
- 证据：`tests/platform/linux/evidence/report.json`、`linux-checks.json`、`userland-summary.json`、`zh-fonts.txt`、`wayland-info.txt`、`wayland-headless-info.txt` 及 `screenshots/` 16 张。
- 产品代码改动：`crates/launcher-view/src/window.rs`、`crates/launcher-view/src/adapter.rs`、`crates/launcher-view/Cargo.toml`、根 `Cargo.toml`、根 `Cargo.lock`；文档 `docs/P23-linux.md`。未修改系统、用户配置、外部 registry、真实桌面/剪贴板/密钥，未提交或推送，`target/soak` 未触碰。
