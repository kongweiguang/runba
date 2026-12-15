<!-- @author kongweiguang -->

# P24g Linux 发行打包（AppImage / DEB）

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P23 Linux 验收](P23-linux.md)

P24g3 在 P24g2 基线实包基础上修复独立审查 P24r 第 6/7/8 项：整组产物发布中途失败回滚与中断事务恢复、AppImage 工具链严格摘要校验（禁用 PATH/环境变量旁路并每次全新解包）、隔离环境升级部分写入/维护脚本失败及重试恢复验证。产物仍来自 P23l2 保留 staging 快照，**这是基线包，P23l2 最终版确认后仍须重打并重跑验收**。当前验收：合成夹具流程测试 **26/26**，真实基线包验收 **34/34**。

## P25a Linux `.runba` MIME 与桌面打开入口（P25gap 1）

### 变更与接口

- `packaging/linux/runba.desktop`：主入口改为 `Exec=runba %f`（单个文件路径占位符，桌面环境转成单个绝对 `.runba` 路径作为宿主 `runba <单个绝对.runba路径>` 接口参数），增加 `MimeType=application/x-runba;`；`TryExec=runba` 与 `Toggle` 动作保留，不放宽为 `%F`、`%U` 或 Shell 命令。
- 新增 `packaging/linux/runba.xml`：声明共享 MIME 类型 `application/x-runba`（`*.runba`、`sub-class-of application/zip`、中英文说明）；`package.sh` 将 MIME XML 安装进 AppImage AppDir 与 DEB 的 `/usr/share/mime/packages/runba.xml`，并在 AppImage 解包/DEB 提取校验中核对 desktop 的 `Exec=runba %f`、`MimeType` 与 MIME XML；DEB `Recommends` 增加 `shared-mime-info`。
- DEB `postinst`/`postrm` 增加 `update-mime-database "${root}/usr/share/mime"`（仅当目录存在且工具可用，失败不阻断），始终限定在 `${DPKG_ROOT:-}` 下；卸载仍只由 dpkg 移除包文件，不删除用户 XDG 数据，不覆盖桌面环境用户的默认打开程序选择。
- 新增 `packaging/linux/tests/test-file-association.sh`（静态 + 隔离负测）；未改 `dist/linux-x64`、未安装到系统、未写用户目录。

### 实测与限制

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
bash packaging/linux/tests/test-file-association.sh
RUNBA_P24G_REPORT=/tmp/p25a-linux-report.json bash packaging/linux/tests/run-isolated-tests.sh
```

- `test-file-association.sh`：**14/14 通过**（desktop/MIME/package/postinst/postrm 契约、shell 语法、在临时目录真实运行 `update-mime-database` 生成隔离 `mime.cache`、11 个负向变异拒绝：缺 MimeType、`%F`、`%*`、缺 glob、错 MIME 类型、缺 AppDir/DEB MIME 安装、缺 postinst MIME 刷新、postrm 绕过 DPKG_ROOT、缺 shared-mime-info、缺 Exec 自检）。
- 既有 `run-isolated-tests.sh` 在改动后复跑 **26/26 通过**（含 AppImage/DEB 解包布局、desktop-file-validate、隔离 postinst/postrm、无系统安装）；临时报告/工作目录清理，未写 `dist`。
- **未真实验证**：按派工未运行真实 apt/dpkg 安装、未改系统 MIME 缓存或桌面菜单；真实 GNOME/KDE/xdg-open 双击 `.runba`、用户默认程序选择保持、桌面缓存刷新工具真实系统行为留 P25 干净环境；`runba <单个绝对.runba路径>` 的宿主 CLI 参数解析与已有实例跨进程转交由另人负责。

## 一、基线输入与真实产物

只从 `/var/tmp/runba-p23l2/target/release/` 只读检查三件普通文件并复制到独立 staging `/var/tmp/runba-p24g2-stage/`；未修改 P23l2 目录或二进制，未干预其构建进程；P24g3 全程只使用 staging 快照，不再访问 P23l2 目录：

| 输入 | 大小 | SHA-256 |
|---|---:|---|
| `runba` | 140,010,768 B | `579e086f728b7bb83066ced071b02e7cd499aa40f35f9daa5d74b7f2e610936a` |
| `runba-plugin-host` | 17,904,056 B | `19239c2aa2bdbcf054293e06908a0cd9b80cd0dad34cfdb220e9c98e82f37ab5` |
| `runba-script-worker` | 2,460,632 B | `c296fcecb8e586737be46cbbb2da81056c6982fa8c6d303ef1ce4456c9fe47ed` |

打包快照固定于上述三件摘要（复制时间 2026-12-15 02:30 +0800）。上一轮收尾只读复核曾观察到 P23l2 并行重建更新源路径的 `runba`/`runba-plugin-host`（`5b6b6fb1…`/`da876656…`）；本批 `dist/linux-x64` 与验收报告仍严格绑定 staging 快照，不包含源路径后续改动，最终必须按主控确认版重打。

实际打包命令（WSL Ubuntu-22.04 x64，`RUSTUP_AUTO_INSTALL=0`，不编译 Rust）：

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
export RUSTUP_AUTO_INSTALL=0
bash packaging/linux/package.sh /var/tmp/runba-p24g2-stage \
  /mnt/c/kong/personal-projects/runba/code/runba/dist/linux-x64 1.0.0 x64
```

更新后的发布事务脚本重新实打 `dist/linux-x64/`，因其输入与固定时间戳一致，产物 SHA-256 与 P24g2 相同；`dist/linux-x64/` 恰好 5 个文件，`sha256sum -c` 全部通过：

| 产物 | 大小 | SHA-256 |
|---|---:|---|
| `Runba-1.0.0-linux-x64.AppImage` | 49,531,384 B | `c85b89392d41fd9081adb9f71ae2ba7bfd6a718a84e260e6062887f2a9acea6a` |
| `Runba-1.0.0-linux-x64.deb` | 40,316,882 B | `d76d5b456ff552eaa7620886bffe0412c1523f8be545c80c30c7cf0362ced9bd` |
| `Runba-1.0.0-linux-x64.AppImage.sha256` | 单文件校验 | 对应 AppImage hash |
| `Runba-1.0.0-linux-x64.deb.sha256` | 单文件校验 | 对应 DEB hash |
| `SHA256SUMS` | 合并校验 | 两行成品校验 |

完整构建过程日志见 [real-x64-build.log](../packaging/linux/tests/evidence/real-x64-build.log)。DEB `Installed-Size: 156632` KiB；`Depends: libc6 (>= 2.35), libgcc-s1 (>= 4.2), libxcb1 (>= 1.12), libxkbcommon-x11-0 (>= 0.5.0), libxkbcommon0 (>= 0.5.0)`；`Recommends: libgl1, libegl1, libwayland-client0, libx11-6, xdg-utils, fonts-noto-cjk`；`Suggests: xdotool, wmctrl`。

## 二、输入校验、工具严格校验与包布局

`package.sh` 仍核对三件 ELF64 架构/动态依赖/同目录 sidecar/`runba --version`，要求主机架构与目标一致，DEB 由 `dpkg-shlibdeps` 计算 `Depends`，版本格式与 `OutDir` 参数错误返回 2。

### AppImage 工具链（修复 P24r 7）

- 缓存仅接受普通非符号链接文件：`<cache>/appimagetool-x86_64.AppImage`（SHA-256 `e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03`）与 `<cache>/type2-runtime-x86_64`（SHA-256 `617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46`）；摘要不符或符号链接直接拒绝，缺失时才从固定官方地址下载并校验。
- **禁止 PATH 同名工具**；`RUNBA_APPIMAGETOOL` / `RUNBA_APPIMAGE_RUNTIME` 覆盖环境变量被明确拒绝（返回 1 且不产生输出）。
- 不再复用任何持久化 `appimagetool-*-squashfs-root/AppRun`：`fetch-appimagetool.sh` 每次把已校验镜像全新解包到本次 `WORK/appimagetool-tool`（目标存在即拒绝），`package.sh` 再次核对镜像/runtime 摘要、记录实际 `AppRun` SHA-256 与版本后执行。
- 构建后校验最终 AppImage 的 runtime 区域：除 appimagetool 按规范写入的 16 字节 ELF `.digest_md5` 字段外，其余字节必须与固定摘要 `type2-runtime` 完全一致；本次 x64 实测 `.digest_md5` 位于偏移 `932096`，值 `7e845cac1f05a7f5bb1f55165850ac2e`，并拒绝构建日志出现 `Downloading runtime file`。旧持久化解包目录已从 `/var/tmp/runba-p24g-tools/` 清理，缓存仅保留已校验镜像与 runtime。
- 工具来源：appimagetool `https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage`（continuous build 370，git 11d54c9，2026-11-06）；type2-runtime `https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64`（continuous，2026-10-19）。arm64 同样固定了官方摘要（`d6a06199…` / `9a72a744…`），未下载、未实测。

### 包布局与桌面集成

- DEB：`/usr/lib/runba/{runba,runba-plugin-host,runba-script-worker}` 同目录；`/usr/bin/runba -> ../lib/runba/runba`；`/usr/share/applications/runba.desktop`（P25a 起主入口 `Exec=runba %f`、`MimeType=application/x-runba;`、`Toggle` 动作 `Exec=runba toggle`、`Icon=runba`、`StartupWMClass=runba`、中英文名称/说明/关键词）；`/usr/share/mime/packages/runba.xml` 声明 `.runba` MIME；7 档 hicolor 图标；`postinst`/`postrm` 只在 `${DPKG_ROOT:-}` 下刷新桌面/MIME/图标缓存，工具缺失或失败不阻断，不杀进程、不触碰用户数据。
- AppImage：根含 `AppRun`、`runba.desktop`、512×512 `runba.png`、`.DirIcon -> runba.png`，`usr/bin` 三件同目录，另含 `/usr/share` 桌面/MIME 资源；`AppRun` 优先用 `APPDIR`，否则按自身目录定位 `usr/bin/runba` 并原样转交参数。
- Linux 用户数据沿用 P06 XDG 路径：配置 `$XDG_CONFIG_HOME/runba`、数据 `$XDG_DATA_HOME/runba`、缓存 `$XDG_CACHE_HOME/runba`、日志 `$XDG_STATE_HOME/runba/logs`。包升级只写 `/usr`，即使 `purge` 也保留用户/插件数据，由用户显式清理。
- P25a 已声明 `.runba` MIME（`application/x-runba`）与 desktop `%f` 打开入口；仍未内置登录自启动、未生成 AppStream/copyright（仓库未声明项目许可证）；`Maintainer` 为 `.invalid` 占位；Linux 包未签名。

## 三、整组发布事务与回滚（修复 P24r 6）

`package.sh` 不再逐项 `mv` 五件成品，而是在 `WORK` 生成并自校验完整五件暂存目录后调用 `packaging/linux/publish-release.sh <StageDir> <OutDir>`：

1. 校验暂存目录恰好 5 个普通文件（AppImage、DEB、两个 `.sha256`、`SHA256SUMS`）且自带校验通过，拒绝符号链接、隐藏文件、路径穿越或缺失文件。
2. 启动时扫描 `OutDir/.runba-p24g-txn-*`：有 `COMMITTED` 只清理；有清单按清单旧摘要恢复旧文件/删除原先不存在的新增目标；无清单说明尚未改动目标，直接清理。
3. 在 `OutDir` 内创建事务目录，复制新五件并逐字节核对，备份旧五件并记录 `name / existed / 旧 SHA-256` 清单；预检目标槽位只允许普通文件，目录/符号链接提前拒绝。
4. 用 `mv -fT` 逐项原子替换，任一步失败按清单逆序恢复旧五件并逐项校验旧 SHA-256，确认恢复成功才删除事务目录；发布后 `sha256sum -c` 失败同样回滚。
5. 全部成功写 `COMMITTED` 后才删除备份/事务目录；INT/TERM 经 trap 触发回滚；`package.sh` 退出 trap 清理 `WORK` 暂存。

**真实保证与限制**：同一次调用内任一替换/校验失败会恢复发布前旧五件（不会留下本次新旧混合）；上次异常的未提交事务会在下一次调用 `publish-release.sh`/`package.sh` 开始时先恢复旧五件再发布。但固定文件名目录没有跨 5 个文件的单一原子文件系统快照：若进程在替换循环中被 SIGKILL 或断电，`OutDir` 在下次恢复前可能短暂缺失/混合；恢复依据事务目录清单，不能承诺零窗口的强制终止原子性。需要更强保证应在外部使用卷快照或版本化目录符号切换，本脚本不超出固定文件名契约作虚假承诺。

## 四、隔离 dpkg 实测、真实保证与限制（修复 P24r 8）

全程只用 `/tmp` 内独立 `--root/--admindir/--instdir/--log` 与 `--force-script-chrootless --force-depends --no-debsig`；PATH 前置假 `update-desktop-database`/`gtk-update-icon-cache` 只记录参数并校验全部绝对路径位于临时 `DPKG_ROOT`。真实系统 `/var/lib/dpkg/status`、`/var/log/dpkg.log`、mimeinfo/icon cache 的 mtime/size/SHA-256 前后完全一致，真实系统 dpkg 数据库始终没有 runba，从未安装到真实系统。

实测生命周期（所有 1.0.1/1.0.2/1.0.3 均为从真实 1.0.0 DEB 在临时目录派生的测试包，只改 control 版本并加测试标记；1.0.2 另含故障注入，绝不写回 dist）：

| 步骤 | 实测结果 |
|---|---|
| 隔离安装真实 1.0.0 | `dpkg -i` rc=0，状态 `install ok installed|1.0.0`，软链与三件布局正常，隔离 `--smoke` 14/14 |
| 正常升级测试 1.0.1 | rc=0，状态 `install ok installed|1.0.1`，9 个用户数据文件摘要不变，隔离 `--smoke` 14/14 |
| 解包阶段中途故障注入 | 临时构造 1.0.2 DEB：data.tar.gz 首个 tar 成员 `partial-marker-1.0.2` 后只保留 100 字节不完整下一头；`dpkg -i` rc=1（`corrupted filesystem tarfile ... partially read tar header`），状态仍为 `install ok installed|1.0.1`，旧 1.0.1 标记、三件二进制保持不变，`partial-marker-1.0.2` 未落盘，用户数据摘要不变 |
| postinst configure 中途失败注入 | 临时 1.0.2 DEB 正常解包写入新 `upgrade-test-marker-1.0.2` 后，postinst `configure` 记录注入失败并 exit 1；`dpkg -i` rc=1，状态 `install ok half-configured|1.0.2`，三件二进制可执行且隔离 `--smoke` 14/14，用户数据摘要不变；dpkg **未**回滚已解包的新文件 |
| 重试恢复 | 重新安装同版本 1.0.2、维护脚本修正后的测试包：rc=0，状态恢复 `install ok installed|1.0.2`，1.0.2 标记存在，用户数据摘要不变 |
| 解包前截断包拒绝 | 1.0.3 测试包截断 2048 字节安装 rc=1，已装 1.0.2 状态/标记/用户数据稳定 |
| purge 卸载 | rc=0，`/usr/bin/runba`、`/usr/lib/runba/*`、desktop、两个测试标记移除，状态条目清除；9 个用户/插件数据文件摘要与插件哨兵仍不变 |

用户数据树（真实隔离首装产生的 SQLite/索引/日志/缓存 + 配置/插件哨兵共 9 文件）在正常升级、解包中断、configure 失败、重试恢复、截断拒绝、purge 前后摘要一致：本次最终运行为 `ce524a0118675c20c35345079eb21139ea08753053c86c049305875aa792b91c`（包含隔离运行时生成的时间戳/缓存文件，不同次独立首装会得到不同初值，但在同一次运行的全部生命周期阶段内必须完全一致）。

**dpkg 真实保证与限制**：

- dpkg 会校验包归档/控制信息并记录状态；本次实测截断/损坏 data.tar.gz 在解包阶段被拒绝，已安装旧版本文件与状态保持完整。这是 dpkg 解包校验/暂存行为的实测结果，不代表可依赖它做通用事务回滚。
- dpkg 在 `configure` 之前已解包写入新文件；`postinst configure` 失败会让包停在 `half-configured`，**不会自动把已替换文件回滚为旧版本**。同一次失败中用户数据仍安全（包只管理 `/usr`，维护脚本不触碰 XDG 数据），二进制仍可运行；恢复方式是重装修正后的同/更高版本（本次实测成功）或显式重装旧包/移除，清理由 dpkg 状态驱动。本次测试各测试版本复用同一组编译二进制，仅用 control 版本和标记区分，不能据此宣称 dpkg 会自动恢复内容不同的旧二进制。
- 隔离数据库使用 `--force-depends --force-script-chrootless`，不等价于 apt 的依赖解析、触发器或真实系统文件系统事务；真实 `dpkg -i`/apt 安装、升级、卸载仍留 P25 干净可回滚环境验收。不承诺超出包管理器能力的自动升级回滚。

## 五、测试与实测证据

### 5.1 合成夹具流程测试

```bash
export RUSTUP_AUTO_INSTALL=0
RUNBA_P24G_REPORT=packaging/linux/tests/evidence/report.json \
  bash packaging/linux/tests/run-isolated-tests.sh
```

结果 **26/26 通过**，见 [report.json](../packaging/linux/tests/evidence/report.json)，标记 `fixtureOnly: true`、`realReleasePackaged: false`、`rustCompiled: false`。新增覆盖：

- `tool_override`：`RUNBA_APPIMAGETOOL` 覆盖被拒绝且无产物。
- `tool_tampered`：被篡改的缓存镜像因 SHA-256 不符被拒绝。
- `tool_no_bypass`：PATH 中伪造 `appimagetool` 与缓存旧持久化解包目录均未执行，仍用固定摘要镜像全新解包完成打包。
- `publish_rollback`：真实替换调用在第三个目标 `.deb` 失败，旧五件逐字节恢复、无隐藏事务目录。
- `publish_recovery`：预置半替换未提交事务、旧备份与清单，本次新发布又中途失败；日志确认先恢复上次中断事务、再回滚新事务，最终旧五件不变、无事务残留。

夹具产物在测试结束后删除，不进入 `dist`。

### 5.2 真实基线包验收

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
export RUSTUP_AUTO_INSTALL=0
RUNBA_P24G2_REPORT=/mnt/c/kong/personal-projects/runba/code/runba/packaging/linux/tests/evidence/real-x64-report.json \
  bash packaging/linux/tests/verify-release.sh \
  /mnt/c/kong/personal-projects/runba/code/runba/dist/linux-x64 1.0.0 x64 \
  /var/tmp/runba-p24g2-stage
```

结果 **34/34 通过**，完整逐项、6 份 `--smoke` 的 14 项检查、动态库、AppImage runtime 校验、首装零插件、发布回滚与隔离 dpkg 中断/恢复证据见 [real-x64-report.json](../packaging/linux/tests/evidence/real-x64-report.json)：

| 验证项 | 实测证据 |
|---|---|
| 产物与失败保护 | DistDir 恰好 5 文件，`sha256sum -c` 全通过；篡改副本被拒（rc=1）；无效输入 `package.sh` 返回 1 且旧 OutDir 字节不变、无隐藏暂存/事务目录 |
| 真实发布回滚 | 以 `dist/linux-x64` 为暂存组向旧哨兵 OutDir 发布，PATH 包装器在替换 `.deb` 时注入失败；发布器 `已回滚`，旧五件逐字节恢复，无 `.runba-p24g-txn-*` 残留 |
| 解包与元数据 | DEB/AppImage 布局、desktop、7 尺寸图标、软链、三件同目录、无插件载荷；DEB `Depends` 与真实动态库一致 |
| 动态依赖与一致性 | 三件 ELF64 x86-64，`ldd` 无缺失、关键库齐全；两包三件逐字节相同且等于 staging 输入摘要 |
| AppImage runtime 摘要 | 除 16 字节 `.digest_md5=7e845cac1f05a7f5bb1f55165850ac2e` 外与固定摘要 type2-runtime 逐字节一致（size=944632，sha256=`617aa773…`） |
| 真实隔离 `--smoke` | DEB 解包入口、AppImage 解包 AppRun、AppImage extract-and-run、dpkg 安装后、dpkg 升级后、dpkg configure 失败后共 6 次全部退出 0/stderr 空，14/14 通过、`workspaceRemoved=true` |
| 首装零插件 | AppImage 解包与 dpkg 安装 DEB 各自隔离生产 XDG 隐藏启动/退出有序且清理=true；plugins 目录 0 项、无 `.runba`、DB 命名空间仅 `app` |
| 隔离 dpkg 升级故障与恢复 | 正常 1.0.0→1.0.1；截断 data.tar.gz 中途解包失败保持旧 1.0.1 完整；postinst configure 失败后状态 half-configured、新文件已写入、数据不变；同版本修正包重试恢复 installed 1.0.2；截断 1.0.3 拒绝；purge 文件清理而 9 个用户/插件数据文件摘要一致 |
| 系统无写入审计 | 10 次维护脚本缓存调用全指向隔离 `DPKG_ROOT`；真实系统 dpkg 状态/日志/缓存触摸点摘要前后一致，系统 dpkg 仍无 runba；自有 Xvfb/Openbox 按 PID 回收，测试临时目录成功清理 |

## 六、主控复跑命令与最终重打

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
export RUSTUP_AUTO_INSTALL=0

# 复跑本次基线的合成流程测试与实包验收
RUNBA_P24G_REPORT=/mnt/c/kong/personal-projects/runba/code/runba/packaging/linux/tests/evidence/report.json \
  bash packaging/linux/tests/run-isolated-tests.sh
RUNBA_P24G2_REPORT=/mnt/c/kong/personal-projects/runba/code/runba/packaging/linux/tests/evidence/real-x64-report.json \
  bash packaging/linux/tests/verify-release.sh \
  /mnt/c/kong/personal-projects/runba/code/runba/dist/linux-x64 1.0.0 x64 \
  /var/tmp/runba-p24g2-stage

# P23l2 最终版确定后重打并重验（覆盖 dist/linux-x64 五件）
bash packaging/linux/package.sh <最终BinDir绝对路径> \
  /mnt/c/kong/personal-projects/runba/code/runba/dist/linux-x64 1.0.0 x64
RUNBA_P24G2_REPORT=/mnt/c/kong/personal-projects/runba/code/runba/packaging/linux/tests/evidence/real-x64-report.json \
  bash packaging/linux/tests/verify-release.sh \
  /mnt/c/kong/personal-projects/runba/code/runba/dist/linux-x64 1.0.0 x64 <最终BinDir绝对路径>
```

最终发行前仍需在干净、一次性、可回滚虚拟机/桌面环境复验真实 apt/dpkg 依赖解析、桌面菜单/图标缓存、AppImage 桌面集成与首次可见界面；不得在本 WSL 实装到系统。

## 七、限制与阻塞

- **基线待重打**：当前 `dist/linux-x64` 严格对应 staging 三件快照；P23l2 仍在验证/并行重建，最终发版前必须重打包并重跑两项验收，不能把本批哈希当最终发布哈希。
- **P23l2 边界**：只对 `/var/tmp/runba-p23l2/target/release/` 做过只读检查并复制到 staging，未写入其目录或干预进程，未访问 `target/soak` 内容；staging 保留供复跑。
- **包管理器限制**：隔离 dpkg 使用 `--force-depends --force-script-chrootless` 与 PATH 缓存 shim，不是完整 apt 事务；Apt/dpkg 在 configure 失败后停在 half-configured、不回滚已解包文件，恢复需修正包重试或显式重装旧包/移除；用户数据安全由包只写 `/usr` 与维护脚本边界保证，不承诺超出 dpkg 的自动回滚。测试版本共享同一组二进制，只通过 control/标记区分，未验证内容不同的旧二进制自动恢复。
- **发布事务限制**：同一次调用失败可逆序恢复旧五件；SIGKILL/断电时固定文件名目录在下次恢复前可能短暂不一致，由 `.runba-p24g-txn-*` 清单在下次调用自动恢复；未承诺文件系统级多文件原子快照。
- **未做真实系统安装/真机桌面**：未验证真实 GNOME/KDE 菜单/图标缓存、托盘、IME、多屏、Wayland/Portal、剪贴板/密钥环；AppImage 使用自解包与 extract-and-run（未 FUSE 挂载直接运行），后者运行时提取目录位于隔离 TMPDIR 并在测试内清理。
- **arm64/元数据**：arm64 未下载工具未实测；无项目许可证/copyright/AppStream，`Maintainer` 为 `.invalid` 占位；Linux 包未签名；真实 Release 的 glibc/ABI 基线为 WSL Ubuntu 22.04（glibc 2.35），其他发行版需验证或另建。
- **文件权限**：`/mnt/c` 为 WSL drvfs，`dist/linux-x64` 下文件在 WSL 中显示为 0777；复制到其他 Linux 运行 AppImage 前应确保 `chmod +x`，SHA-256 不受权限位影响。

## 八、交付文件

- `packaging/linux/package.sh`：打包入口、输入/依赖/版本核对、严格工具解析、runtime 前后校验、调用整组发布。
- `packaging/linux/fetch-appimagetool.sh`：固定摘要缓存校验与每次全新解包（无持久化 AppRun 复用、无 PATH/环境变量旁路）。
- `packaging/linux/publish-release.sh`：整组备份/替换/失败逆序回滚与中断事务恢复。
- `packaging/linux/AppRun`、`runba.desktop`、`runba.xml`（P25a MIME）、`runba.svg`、`icons/runba-*.png`、`deb/postinst`、`deb/postrm`。
- `packaging/linux/tests/run-isolated-tests.sh` + `tests/evidence/report.json`：合成夹具流程测试 26/26。
- `packaging/linux/tests/test-file-association.sh`：P25a `.runba` MIME/desktop 静态与隔离负测 14/14。
- `packaging/linux/tests/verify-release.sh` + `tests/evidence/real-x64-report.json` + `tests/evidence/real-x64-build.log`：真实基线包验收 34/34 与最新构建日志。
- `dist/linux-x64/Runba-1.0.0-linux-x64.AppImage`、`.deb`、两个 `.sha256`、`SHA256SUMS`（基线包，待最终重打）。
- `/var/tmp/runba-p24g2-stage/` 保留基线 staging；`/var/tmp/runba-p24g-tools/` 仅保留已校验 appimagetool 镜像与 type2-runtime，构建时按次全新解包；其余测试临时目录成功结束后清理。
- 本文件 `docs/P24-linux.md`。未修改主仓其他源码/清单/锁、P23l2、系统配置/桌面/凭据/他人文件、`target/soak`；未提交、推送或发布。
