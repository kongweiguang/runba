<!-- @author kongweiguang -->

# P24g Linux 发行打包（AppImage / DEB）

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P23 Linux 验收](P23-linux.md)

P25g4 已使用 P25l5 在 `/var/tmp/runba-p23l2/artifacts/` 交付的新三件（主控记录 P25l5 Linux 92 项通过），只读校验并复制到独立 staging `/var/tmp/runba-p25g4-stage/`，重新打包 `dist/linux-x64/` 的本地未签名 AppImage 与 DEB，并完成隔离验证：真实成品验收 **36/36**、合成夹具流程测试 **26/26**、`.runba` 文件关联静态与隔离负测 **14/14**。全部命令显式 `RUSTUP_AUTO_INSTALL=0`，未编译 Rust、未安装到系统、未写真实用户数据、未访问 `target/soak`、未提交或改共享文档。

## P25a Linux `.runba` MIME 与桌面打开入口（P25gap 1，历史记录）

- `packaging/linux/runba.desktop`：主入口为 `Exec=runba %f`（单个文件路径占位符，桌面环境转成单个绝对 `.runba` 路径作为宿主 `runba <单个绝对.runba路径>` 接口参数），增加 `MimeType=application/x-runba;`；`TryExec=runba` 与 `Toggle` 动作保留，不放宽为 `%F`、`%U` 或 Shell 命令。
- 新增 `packaging/linux/runba.xml`：声明共享 MIME 类型 `application/x-runba`（`*.runba`、`sub-class-of application/zip`、中英文说明）；`package.sh` 将 MIME XML 安装进 AppImage AppDir 与 DEB 的 `/usr/share/mime/packages/runba.xml`，并在 AppImage 解包/DEB 提取校验中核对 desktop 的 `Exec=runba %f`、`MimeType` 与 MIME XML；DEB `Recommends` 增加 `shared-mime-info`。
- DEB `postinst`/`postrm` 增加 `update-mime-database "${root}/usr/share/mime"`（仅当目录存在且工具可用，失败不阻断），始终限定在 `${DPKG_ROOT:-}` 下；卸载仍只由 dpkg 移除包文件，不删除用户 XDG 数据，不覆盖桌面环境用户的默认打开程序选择。
- 新增 `packaging/linux/tests/test-file-association.sh`（静态 + 隔离负测）；P25a 当时未改 `dist/linux-x64`、未安装到系统、未写用户目录。本次 P25g4 已用包含 P25a 的打包脚本重打并验证真实成品。

### P25a 当时实测（保留）

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
bash packaging/linux/tests/test-file-association.sh
RUNBA_P24G_REPORT=/tmp/p25a-linux-report.json bash packaging/linux/tests/run-isolated-tests.sh
```

`test-file-association.sh` 通过 **14/14**；`run-isolated-tests.sh` 通过 **26/26**。P25g4 已重新运行两项，结果见第五节。

## 一、P25l5 输入与本次真实产物

从 `/var/tmp/runba-p23l2/artifacts/` 只读核对该目录自带 `SHA256SUMS` 全部 OK，读取 `manifest.json`（task=P25l5，builtAt=2026-12-15 14:06 +0800，rustc 1.100.0，profile=release，runbaVersion=`runba 1.0.0`）后，仅复制三件普通文件到独立 staging `/var/tmp/runba-p25g4-stage/`；未修改、安装或干预 `/var/tmp/runba-p23l2` 的构建/进程，后续打包和运行只使用 staging 副本：

| 输入 | 大小 | SHA-256 |
|---|---:|---|
| `runba` | 143,566,920 B | `1b8f60714e9fd7698a1d9a9e7a04a2a2b8b34e791eac2b1a11be79730265a9ad` |
| `runba-plugin-host` | 17,910,944 B | `10d9973ab56d3e8d794e4c6c143bf02614923d13ee74cd1ce9a5a95a9abead22` |
| `runba-script-worker` | 2,460,672 B | `80ab4764375ede35858b90b6916b88e144a8ce15f26fec03a301c2eaa520428b` |

实际打包命令（WSL Ubuntu-22.04 x64，`RUSTUP_AUTO_INSTALL=0`）：

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
export RUSTUP_AUTO_INSTALL=0
bash packaging/linux/package.sh /var/tmp/runba-p25g4-stage \
  /mnt/c/kong/personal-projects/runba/code/runba/dist/linux-x64 1.0.0 x64
```

`dist/linux-x64/` 恰好 5 个文件，`sha256sum -c` 全部通过；本地未签名：

| 产物 | 大小 | SHA-256 |
|---|---:|---|
| `Runba-1.0.0-linux-x64.AppImage` | 50,612,728 B | `22b8f81cdfac19d92465049892ed5fbb03450f8fc358048587625fe3f4149d97` |
| `Runba-1.0.0-linux-x64.deb` | 40,892,418 B | `20871af1cdbfcde71fcdf98a64bbd2cbe50d34f9ccce1f243bcd5dd26f8a75f7` |
| `Runba-1.0.0-linux-x64.AppImage.sha256` | 单文件校验 | 对应 AppImage hash |
| `Runba-1.0.0-linux-x64.deb.sha256` | 单文件校验 | 对应 DEB hash |
| `SHA256SUMS` | 合并校验 | 两行成品校验 |

构建日志见 [real-x64-build.log](../packaging/linux/tests/evidence/real-x64-build.log)。AppImage 内嵌 runtime 的 `.digest_md5` 为 `b9d01b2f7e3b941e54bf9fec3b3b08d4`，其余 runtime 字节与固定摘要 `type2-runtime`（size=944632，SHA-256 `617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46`）逐字节一致。DEB `Installed-Size: 160116` KiB；`Depends: libc6 (>= 2.35), libgcc-s1 (>= 4.2), libxcb1 (>= 1.12), libxkbcommon-x11-0 (>= 0.5.0), libxkbcommon0 (>= 0.5.0)`；`Recommends: libgl1, libegl1, libwayland-client0, libx11-6, xdg-utils, shared-mime-info, fonts-noto-cjk`；`Suggests: xdotool, wmctrl`。

## 二、输入校验、严格工具链与包集成

- `package.sh` 校验三件普通可执行 ELF64 x86-64/目标架构、动态链接解释器、`ldd` 无缺失、同目录 sidecar、`runba --version` 严格等于 `runba 1.0.0`；`dpkg-shlibdeps` 计算 DEB `Depends`；参数错误返回 2，其余失败返回 1。
- AppImage 工具严格无旁路：只接受固定 SHA-256 的普通非符号链接缓存镜像与 type2-runtime（`/var/tmp/runba-p24g-tools/`，仅保留 `appimagetool-x86_64.AppImage` 与 `type2-runtime-x86_64`）；禁用 PATH `appimagetool`，明确拒绝 `RUNBA_APPIMAGETOOL`/`RUNBA_APPIMAGE_RUNTIME` 覆盖；每次在 `WORK` 全新解包并再次核对镜像/runtime 摘要；构建后核对 AppImage runtime 前缀（除 16 字节 `.digest_md5` 外逐字节一致）并拒绝自下载 runtime。工具来源仍为官方 `AppImage/appimagetool` continuous build 370（`e8c1169c…`）与 `AppImage/type2-runtime` continuous（`617aa773…`）。
- `.runba` 文件关联（P25a）：AppImage/DEB 均含 `runba.desktop`（`Exec=runba %f`、`MimeType=application/x-runba;`、`Toggle` 动作仍 `Exec=runba toggle`）与 `/usr/share/mime/packages/runba.xml`（`application/x-runba`、`*.runba`、zip 子类）；DEB `postinst`/`postrm` 仅在 `${DPKG_ROOT:-}` 下调用 `update-mime-database`，且只在目录存在、工具可用时执行并忽略失败；不会改真实系统缓存或用户默认打开程序。
- 包布局保持：DEB 三件在 `/usr/lib/runba`，`/usr/bin/runba -> ../lib/runba/runba`，desktop 在 `/usr/share/applications`，MIME 定义在 `/usr/share/mime/packages`，7 档 hicolor 图标；AppImage 根含 `AppRun`、desktop、512 图标、`.DirIcon`，`usr/bin` 三件同目录，`usr/share` 含 desktop/MIME/图标。`AppRun` 优先使用 `APPDIR`，否则按自身目录定位 `usr/bin/runba` 并原样转交参数。
- Linux 用户数据沿用 P06 XDG 路径（配置/数据/缓存/状态日志在 `$XDG_*_HOME/runba`）；包只写 `/usr`，`purge` 也保留用户/插件数据。
- 仍未内置登录自启动、未生成 AppStream/copyright（仓库未声明项目许可证），`Maintainer` 为 `.invalid` 占位，Linux 包未签名。

## 三、整组发布事务与回滚

`package.sh` 先在 `WORK` 生成完整五件暂存集合并自校验，再调用 `packaging/linux/publish-release.sh`：

1. 校验暂存目录恰好五件普通文件且校验和通过，拒绝符号链接/隐藏文件/路径穿越/多余文件。
2. 启动时先恢复 `OutDir/.runba-p24g-txn-*` 遗留未提交事务（存在清单则恢复旧集合并按旧 SHA-256 校验；`COMMITTED` 只清理；无清单只删暂存目录）。
3. 创建事务目录，复制新五件、备份旧五件并记录清单；预检目标槽位，只接受普通文件。
4. `mv -fT` 逐项替换；任一替换失败或发布后 `sha256sum -c` 失败，按清单逆序恢复旧五件并验证旧哈希，全部恢复成功才删除事务目录。
5. 全部成功后写 `COMMITTED`、清理备份/事务目录；INT/TERM trap 触发回滚。

**限制**：同一次调用内可保证失败回滚；上次异常中断的未提交事务由下一次调用恢复。但固定文件名目录没有跨 5 文件的单一原子文件系统快照，SIGKILL/断电在下次恢复前可能短暂缺失/混合；需要更强保证应依赖卷快照或版本化目录符号切换，本脚本不超出固定文件名契约作虚假承诺。

## 四、隔离 dpkg、升级故障与数据保留

全程隔离在 `/tmp` 临时根：`dpkg --root/--admindir/--instdir/--log ... --force-script-chrootless --force-depends --no-debsig`；PATH 前置假 `update-desktop-database`、`gtk-update-icon-cache`、`update-mime-database` 只记录参数并校验全部绝对路径位于临时 `DPKG_ROOT`。真实系统 `/var/lib/dpkg/status`、`/var/log/dpkg.log`、`/usr/share/applications/mimeinfo.cache`、`/usr/share/icons/hicolor/icon-theme.cache`、`/usr/share/mime/mime.cache` 的 mtime/size/SHA-256 前后完全一致；真实系统 dpkg 数据库始终无 runba。所有 1.0.1/1.0.2/1.0.3 测试包均在临时目录由真实 1.0.0 DEB 派生（只改 control 版本并加标记，1.0.2 另含失败注入），绝不写回 dist：

| 步骤 | 实测结果 |
|---|---|
| 隔离安装真实 1.0.0 | rc=0，状态 `install ok installed|1.0.0`，软链/desktop/MIME XML 布局正常，隔离 `--smoke` 14/14 |
| 正常升级测试 1.0.1 | rc=0，状态 `install ok installed|1.0.1`，9 个用户数据文件摘要不变，隔离 `--smoke` 14/14 |
| 解包阶段中途失败 | 1.0.2 测试包 `data.tar.gz` 首个 tar 成员后截断；`dpkg -i` rc=1（部分 tar 头读取失败），状态仍 `install ok installed|1.0.1`，旧 1.0.1 标记、三件二进制保持不变，partial marker 未落盘，用户数据不变 |
| postinst configure 失败 | 1.0.2 测试包已解包写入新 1.0.2 标记后，postinst configure 注入失败 exit 1；rc=1，状态 `install ok half-configured|1.0.2`，二进制可执行且隔离 `--smoke` 14/14，用户数据不变；dpkg 未自动回滚已解包文件 |
| 重试恢复 | 安装同版本 1.0.2、维护脚本修正测试包：rc=0，状态恢复 `install ok installed|1.0.2`，1.0.2 标记存在，用户数据不变 |
| 解包前截断包拒绝 | 1.0.3 测试包截断 2048 字节安装 rc=1，已装 1.0.2 状态/标记/用户数据稳定 |
| purge 卸载 | rc=0，`/usr/bin/runba`、`/usr/lib/runba/*`、desktop、MIME XML、测试标记移除，dpkg 状态清除；9 个用户/插件数据文件摘要与插件哨兵不变 |

本次隔离用户数据树快照 SHA-256 在正常升级、解包中断、configure 失败、重试恢复、截断拒绝、purge 前后均为 `9c304ed84007bddc8f8763b96aaccb2f9e10a41c7cc0ea6794c554e59f66b07e`（包含隔离首装运行时生成的时间戳/缓存文件，不同次独立首装初值可能不同，但同一次运行各阶段必须完全一致）。隔离 dpkg 的 13 次维护脚本缓存工具调用全部位于临时 root：update-desktop-database 5、gtk-update-icon-cache 5、update-mime-database 3。

**包管理器真实保证与限制**：dpkg 会校验包归档并记录状态；本次实测截断 data.tar.gz 在解包阶段被拒且旧 1.0.1 完整保留。但 dpkg 在 configure 前已解包写入新文件，`postinst configure` 失败会停在 `half-configured` 且**不会自动回滚已解包文件**；用户数据安全来自包只写 `/usr`、维护脚本不触碰 XDG 数据，恢复需重装修正后的同/更高版本（已实测成功）或显式重装旧包/移除。测试版本共享同一组编译二进制，只用 control/标记区分，不据此宣称 dpkg 会恢复内容不同的旧二进制。隔离 dpkg 使用 `--force-depends --force-script-chrootless`，不等价于真实 apt 依赖解析、触发器或系统事务；真实系统安装/升级/卸载留 P25 干净可回滚环境。

## 五、测试命令与本次实测

### 5.1 `.runba` 文件关联静态与隔离负测

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
bash packaging/linux/tests/test-file-association.sh
```

结果 **14/14 通过**：desktop/MIME/package/postinst/postrm 契约、shell 语法、隔离目录真实 `update-mime-database` 生成 `mime.cache`、11 个负向变异拒绝（缺 MimeType、`%F`、`%*`、缺 glob、错 MIME 类型、缺 AppDir/DEB MIME 安装、缺 postinst MIME 刷新、postrm 绕过 DPKG_ROOT、缺 shared-mime-info、缺 Exec 自检）。

### 5.2 合成夹具流程测试

```bash
export RUSTUP_AUTO_INSTALL=0
RUNBA_P24G_REPORT=packaging/linux/tests/evidence/report.json \
  bash packaging/linux/tests/run-isolated-tests.sh
```

结果 **26/26 通过**，见 [report.json](../packaging/linux/tests/evidence/report.json)，明确 `fixtureOnly: true`、`realReleasePackaged: false`、`rustCompiled: false`；覆盖严格工具校验无旁路、篡改缓存拒绝、整组发布中途回滚与中断恢复、两种包结构、维护脚本隔离、升级数据保留与失败门禁。夹具产物在测试结束后删除，不进入 `dist`。

### 5.3 P25l5 真实成品验收

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
export RUSTUP_AUTO_INSTALL=0
RUNBA_P24G2_REPORT=/mnt/c/kong/personal-projects/runba/code/runba/packaging/linux/tests/evidence/real-x64-report.json \
  bash packaging/linux/tests/verify-release.sh \
  /mnt/c/kong/personal-projects/runba/code/runba/dist/linux-x64 1.0.0 x64 \
  /var/tmp/runba-p25g4-stage
```

结果 **36/36 通过**，完整逐项、6 份 `--smoke` 的 14 项检查、动态库、runtime 摘要、文件关联、发布回滚与隔离 dpkg 生命周期证据见 [real-x64-report.json](../packaging/linux/tests/evidence/real-x64-report.json)：

| 验证项 | 实测证据 |
|---|---|
| 产物与失败保护 | DistDir 恰好 5 文件且 `sha256sum -c` 全通过；篡改副本被拒；无效输入 `package.sh` 返回 1 且旧 OutDir 不变、无隐藏暂存/事务目录 |
| 真实发布回滚 | 以真实 dist 为暂存组向旧哨兵 OutDir 发布，PATH mv 包装器在 `.deb` 替换时失败 → 整组回滚，旧五件逐字节恢复，无 `.runba-p24g-txn-*` 残留 |
| DEB 元数据与关联 | 元数据/软链/desktop/7 尺寸图标通过；`Depends` 正确，`Recommends` 含 `shared-mime-info`；`Exec=runba %f`、`MimeType`、`runba.xml`、postinst/postrm DPKG_ROOT MIME 刷新通过；无插件载荷 |
| AppImage 布局与关联 | 自解包 AppRun/desktop/根图标/7 尺寸图标/三件同目录、`Exec=runba %f`/`MimeType`/`runba.xml` 通过；无插件载荷 |
| runtime 摘要 | 除 16 字节 `.digest_md5=b9d01b2f7e3b941e54bf9fec3b3b08d4` 外与固定摘要 type2-runtime 逐字节一致（size=944632，SHA-256 `617aa773…`） |
| 动态依赖与一致性 | DEB/AppImage 三件均 ELF64 x86-64、`ldd` 无缺失、关键库齐全；两包三件逐字节相同且等于 P25l5 staging 输入摘要 |
| 真实隔离 `--smoke` | DEB 解包入口、AppImage 解包 AppRun、AppImage extract-and-run、dpkg 安装后、dpkg 升级后、dpkg configure 失败后共 6 次均退出 0/stderr 空，14/14 通过、`workspaceRemoved=true` |
| 首装零插件 | AppImage 解包与 dpkg 安装 DEB 各自隔离生产 XDG 隐藏启动/退出有序且 `清理=true`；plugins 目录 0 项、无 `.runba`、DB 命名空间仅 `app` |
| 隔离 dpkg 故障与恢复 | 安装 1.0.0→升级 1.0.1→解包中断保持旧 1.0.1→postinst configure 失败 half-configured 且新文件已写/数据不变→同版本修正包重试 installed 1.0.2→截断 1.0.3 拒绝→purge 文件清理且 9 个用户/插件数据文件摘要不变 |
| 系统无写入审计 | 13 次缓存工具调用全部指向隔离 `DPKG_ROOT`；真实系统 dpkg 状态/日志、mimeinfo/icon cache 及 `/usr/share/mime/mime.cache` 触摸点摘要前后一致，真实系统 dpkg 仍无 runba；自有 Xvfb/Openbox 按 PID 回收，成功结束后测试临时目录清理 |

## 六、主控复跑与后续重打

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
export RUSTUP_AUTO_INSTALL=0

bash packaging/linux/tests/test-file-association.sh
RUNBA_P24G_REPORT=/mnt/c/kong/personal-projects/runba/code/runba/packaging/linux/tests/evidence/report.json \
  bash packaging/linux/tests/run-isolated-tests.sh
RUNBA_P24G2_REPORT=/mnt/c/kong/personal-projects/runba/code/runba/packaging/linux/tests/evidence/real-x64-report.json \
  bash packaging/linux/tests/verify-release.sh \
  /mnt/c/kong/personal-projects/runba/code/runba/dist/linux-x64 1.0.0 x64 \
  /var/tmp/runba-p25g4-stage

# 若 P25l5 artifacts 后续更新，重新打包并重跑真实验收：
bash packaging/linux/package.sh <新BinDir绝对路径> \
  /mnt/c/kong/personal-projects/runba/code/runba/dist/linux-x64 1.0.0 x64
```

本次成品为本地未签名包；正式发行仍需在干净、一次性、可回滚虚拟机/真实桌面环境复验真实 apt/dpkg 依赖与安装、桌面菜单/图标/MIME 缓存、xdg-open 双击 `.runba`、AppImage 桌面集成与首次可见界面，并补齐签名/托管。

## 七、限制与未验范围

- **P25l5 92 项**为主控/前置阶段提供的输入验收依据；本次 P25g4 未重跑那 92 项平台交互脚本，只做只读输入核验、重新打包与本文件记录的 36 项真实成品验收 + 26 项夹具流程 + 14 项文件关联测试。`runba <单个绝对 .runba 路径>` 的宿主 CLI 参数解析、桌面双击默认程序选择保持与已有实例跨进程转交未在本任务实机验证（P25a 已说明归属）。
- **未安装到真实系统**：隔离 dpkg 使用 `--force-depends --force-script-chrootless` 与 PATH 缓存工具 shim，不是完整 apt 依赖解析/触发器/真实系统事务；真实安装/升级/卸载留 P25 干净环境。
- **包管理器限制**：dpkg 在 configure 失败后停在 half-configured、不回滚已解包文件；恢复需修正包重试或显式重装旧包/移除；测试版本共享同一组二进制，只通过 control/标记区分，不承诺自动恢复内容不同的旧二进制。
- **发布事务限制**：同次调用失败会逆序恢复旧五件，上次中断事务在下次调用恢复；SIGKILL/断电在恢复前仍可能短暂不一致，不宣称文件系统级多文件原子快照。
- **未覆盖真机/平台**：arm64 未下载工具未实测；未验证真实 GNOME/KDE 菜单/图标/MIME 缓存刷新、xdg-open 双击、FUSE 挂载运行 AppImage、Wayland/Portal、IME、托盘、多屏、剪贴板/密钥环；AppImage 仅用自解包与 extract-and-run（运行时提取目录在隔离 TMPDIR 内清理）。
- **元数据/签名**：无项目许可证/copyright/AppStream，`Maintainer` 为 `.invalid` 占位；Linux 包未签名；glibc/ABI 基线为 WSL Ubuntu 22.04（2.35），其他发行版需验证或另建；WSL drvfs `/mnt/c` 下文件显示 0777，复制到其他 Linux 运行 AppImage 前应确保 `chmod +x`（SHA-256 不受权限影响）。

## 八、交付文件与边界

- `packaging/linux/package.sh`、`fetch-appimagetool.sh`、`publish-release.sh`、`AppRun`、`runba.desktop`、`runba.xml`、`runba.svg`、`icons/runba-*.png`、`deb/postinst`、`deb/postrm`。
- `packaging/linux/tests/verify-release.sh` + `tests/evidence/real-x64-report.json` + `tests/evidence/real-x64-build.log`：P25g4 真实成品验收 36/36 与最新构建日志。
- `packaging/linux/tests/run-isolated-tests.sh` + `tests/evidence/report.json`：合成夹具流程测试 26/26。
- `packaging/linux/tests/test-file-association.sh`：文件关联静态与隔离负测 14/14。
- `dist/linux-x64/Runba-1.0.0-linux-x64.AppImage`、`.deb`、两个 `.sha256`、`SHA256SUMS`（P25l5 输入、本地未签名）。
- `/var/tmp/runba-p25g4-stage/` 保留 P25l5 输入只读快照；`/var/tmp/runba-p24g-tools/` 仅保留固定摘要 appimagetool 镜像与 type2-runtime，每次构建全新解包；本次测试临时工作目录 `/var/tmp/runba-p25g4-work` 与 `/tmp` 验证目录已清理。
- 本文件 `docs/P24-linux.md`。未修改主仓其他源码/清单/锁、共享文档、系统配置、真实用户数据/桌面/凭据、`target/soak` 或其他仓；未提交、推送或发布。
