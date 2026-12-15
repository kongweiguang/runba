<!-- @author kongweiguang -->

# P26t Windows x64 本机离线试用入口

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [界面设计](../../../docs/界面设计.md)

本页记录 P26t 的极简本机试用入口：把当前 Windows x64 便携测试成品与 P25f3 离线测试市场组装为可双击、可更新、可删除的独立目录，始终以 Test 隔离方式体验六款插件；不预装、不改正式发行物、不注入正式市场信任，也不要求管理员权限。正式市场当前无站点与正式密钥，本入口只使用测试快照中的公开测试公钥。

## 一、交付物与边界

| 路径 | 作用 |
|---|---|
| `packaging/preview/prepare-preview.ps1` | 校验 `dist/windows-x64/SHA256SUMS.txt` 与 `dist/developer/SHA256SUMS`，按清单/白名单安全解包，生成或事务式更新独立试用目录（默认 `dist/preview`） |
| `packaging/preview/Runba-Preview.cmd` | Windows 双击入口；优先 PowerShell 7，缺失时回退 Windows PowerShell 5.1；只转交固定试用入口参数，不传执行策略覆盖参数，按当前 PowerShell 策略运行 |
| `packaging/preview/Runba-Preview.ps1` | 启动前校验载荷摘要与重解析点，固定使用 `--profile runba-preview --isolated-root <目录>\workspace --test-market <目录>\market`；支持 `status` / `quit` / `--hidden` |
| `packaging/preview/README.md` | 面向试用者的启动、退出、更新和测试限制说明，随入口复制到 `dist/preview/README.md` |
| `packaging/preview/test-preview.ps1` | 可复跑的本机验证脚本：私有桌面与 Job 内验证构建、损坏输入、中文空格路径、重复启动、插件中心六包测试市场、退出和更新保留 |
| `dist/preview/` | 本次生成的独立试用目录（`/dist/` 被主仓忽略）：`Runba-Preview.cmd`、`Runba-Preview.ps1`、`README.md`、`preview-manifest.json`、`app/`、`market/`；不包含 `workspace/` |

主要约束与取舍：

- **固定参数、不转发任意参数**：入口只接受默认启动（或 `--hidden`）、`status`、`quit`；不接受覆盖 `--profile`、`--isolated-root`、`--test-market` 的参数，避免误入正式数据或正式市场。`runba-preview` 不属于 `default`/`portable`/`isolated`，满足宿主对 `--test-market` 的独立 profile 约束。
- **Test 环境与离线市场**：`--test-market` 强制 Test 存储与 `LivePlugins::with_market` 本地快照传输；试跑同时在子进程环境里注入无效 `RUNBA_MARKET_URL`/`RUNBA_MARKET_PUBLIC_KEY`，确认入口与宿主不依赖运行时环境变量注入公钥，也不会回落到正式信任。
- **无预装、无正式改动**：`app/` 只包含便携 ZIP 的六项白名单文件；`market/` 只包含测试市场 ZIP 的 12 个文件（六个原始 `.runba` 在 `artifacts/`）。`prepare-preview.ps1` 只读输入产物与校验和，先解到系统临时目录，再发布到输出目录，不重打六包、不调用 Cargo/Node、不改 `dist/windows-x64` 或 `dist/developer`。
- **不覆盖已有用户配置与文件**：输出目录已有内容但没有 `preview-manifest.json` 时直接拒绝；已有合法试用清单时只把清单内的 `app/`、`market/` 与根入口/说明作为受管文件，`workspace/`、额外文件和新旧清单之外的路径不触碰。受管路径出现非旧清单已有文件、目录、重解析点或旧清单含越界路径时，在修改前失败；更新先把旧受管文件移到临时备份，再复制新文件并替换清单，失败按相反顺序回滚，回滚失败时保留备份路径。
- **路径越界防护**：ZIP 解包不调用 `ExtractToDirectory`，逐条拒绝绝对路径、反斜杠、父目录、目录条目、重复条目、Windows 保留设备名和非法字符，并逐文件复核目标仍在目标根内；解包、清单、备份和更新目标均复核包含关系，写入前拒绝符号链接/重解析点。启动时校验 `preview-manifest.json` 中 `app/`、`market/` 全部文件的大小与 SHA-256，递归拒绝 `app/`、`market/`、`workspace/` 中的重解析点；损坏时非零退出且不回落正式数据/市场。P26t2 起清单路径只接受规范小写 `app/`、`market/` 前缀或三个根入口文件名，拒绝 `APP/`、`MARKET/` 大小写变体，并对 9 个必需载荷逐一记录完成实际大小与 SHA-256 校验，不再用校验数量下限判断。
- **执行策略不绕过**：`Runba-Preview.cmd` 只调用 `pwsh.exe`/`powershell.exe` 的 `-NoLogo -NoProfile -File`，不携带任何执行策略覆盖参数，不修改系统/用户执行策略或注册表；默认 `RemoteSigned` 下本地脚本可直接运行。
- **无提权与低侵入**：不写注册表、不创建快捷方式/启动项/服务、不要求管理员权限，不修改系统环境变量；入口只在试用目录的 `workspace/` 下由宿主创建 Test 数据，退出后整个目录可删除。宿主 Test 环境按既有策略拒绝真实系统剪贴板、文件对话框、通知、自动粘贴、真实密钥服务与联网等能力；这不是绕过策略，而是复用既有隔离限制。

## 二、输入产物与校验和（实测）

2026-12-15 本机 Windows 11 x64、PowerShell 7.7.0、Node v24.18.0。`prepare-preview.ps1` 实际按以下两份当前校验和验证通过后才解包（验证前后源文件未变）：

`dist/windows-x64/SHA256SUMS.txt`：

- `fb3848fe243b791f568778df3aa70dd464dcbe09963c47832e550a0baade2371` `Runba-1.0.0-windows-x64-setup.exe`
- `5635746cb556d9195bbb84b598e542cba81539144545f3acf699a2d791652ccd` `Runba-1.0.0-windows-x64-portable.zip`

便携 ZIP 六项白名单与内部 `SHA256SUMS.txt` 复核通过：`runba.exe` `c84b94150f302c072d35ff299766d0aa65fb9362847cdaa8fb18a8ed4fdf6292`、`runba-script-worker.exe` `7dd13a33391346df647494d386b0e01f913d39dc4680223110527f05ddca3c90`、`runba-plugin-host.exe` `a18a0ed00de45f0326a61845c51bf7679bf8624d95b87f6996d24d04a341e6a7`，三件 PE machine 均为 `0x8664`；`Runba.portable` 为零字节普通文件。

`dist/developer/SHA256SUMS`：

- `3a89eac47ef7bc5ec386b245d87f58a916c077ba263face70bd3e3de9c2173f9` `MANIFEST.json`
- `9d1b9f2ab88ffa1559c2c69e561360574c9708504fdee2137d668cdc5140c66c` `runba-developer-kit-1.0.0.zip`
- `5575b28827211bd3d97cfc1eca3c3f74de79c6168e8e30648f74bbd0c341947e` `runba-offline-test-market-1.0.0.zip`
- `936665f0164acd2feec14519ee6cd2371c076c237d0a88f236753cd1a5786553` `verification.json`

离线市场 12 个文件逐一与 `MANIFEST.json` 的路径/大小/SHA-256 核对一致；`test-market.json` 为 `testOnly: true`、`official: false`，key id 为公开测试密钥 `D5BE4E41EF38FB79`，`catalog.json` 摘要 `f9d913b798367739b3db7a1f9cfbd2dce5fd2ef341d95bda19a2c7a9f2f21488`、签名摘要 `557f14de9b0f1441c71086fc5dddfd9001552870e70890215aa6e0f978a307c3` 与 `verification.json` 一致。`public-key.txt` 是两行 Ed25519 Minisign 公钥，原始 32 字节公钥 SHA-256 指纹 `79fb38ef414ebed57f2f3a5ba81799ed7a357623cdb1e363a724a4bb9d92bfc4` 位于 `packaging/test-key-fingerprints.txt` 公开测试密钥清单；未包含任何私钥/种子文件或 `PRIVATE KEY` 标记。测试目录中的下载 URL 全部为保留测试域 `https://cdn.runba.test/...`。

最终生成 `dist/preview/`：

- 受管文件 21 个：`app/` 6 个、`market/` 12 个、根入口/说明 3 个；`preview-manifest.json` 记录全部大小与摘要，`testOnly=true`、`official=false`、`formalTrust=false`。
- `preview-manifest.json` SHA-256：`2cec5e81ec8285da579de2b8740e49627e300b356d44473ea384dde23b3c5f18`。
- `Runba-Preview.cmd`、`Runba-Preview.ps1`、`README.md` 已按 P26t2 更新并同步到 `dist/preview/`；清单载荷文件共 21 个，摘要复核无坏项。
- 生成后无 `workspace/`，无预装插件，无 `.runba` 位于 `app/`。

## 三、本机验证与实测结果

环境：Windows 11 x64、PowerShell 7.7.0（`pwsh`），运行在自建私有桌面与 `KILL_ON_JOB_CLOSE` 独立 Job 内；子进程的 `APPDATA`、`LOCALAPPDATA`、`USERPROFILE`、`TEMP`、`TMP` 指向本次临时沙箱，`RUNBA_MARKET_URL`/`RUNBA_MARKET_PUBLIC_KEY` 设为无效占位值。未触碰真实桌面、系统剪贴板、注册表、系统跟踪、用户正式数据、`target/soak`，未联网、未编译宿主、未提交/推送/发布。

执行策略验证说明：本机 `LocalMachine` 执行策略原本为 `RemoteSigned`（`MachinePolicy`/`UserPolicy`/`CurrentUser` 为 `Undefined`）。测试运行环境继承了上层进程的默认策略，因此仅在本次命令的进程环境临时设置 `PSExecutionPolicyPreference=RemoteSigned` 后运行下方命令（该变量只影响本次子进程，未调用任何执行策略设置命令，未修改系统/用户策略或系统设置）；试用入口 `.cmd` 及所有脚本/命令中已不含执行策略覆盖参数。

复跑命令：

```powershell
# 仅在当前进程环境复现默认 RemoteSigned，不持久化、不改系统设置
$env:PSExecutionPolicyPreference = 'RemoteSigned'
pwsh -NoProfile -File .\packaging\preview\test-preview.ps1 -Report "$env:TEMP\p26t2-preview-report.json"
pwsh -NoProfile -File .\packaging\preview\prepare-preview.ps1
```

`test-preview.ps1` 实测 **25/25 PASS**，退出码 0（其私有桌面创建/关闭前后当前桌面均为 `Default`，未调用 `SwitchDesktop`/`SetThreadDesktop`；验证结束临时目录与自有进程/Job 均已清理）：

1. **含空格中文路径构建**：在系统临时目录 `Runba 预览 测试 <pid>-<随机>\输出 目录 试用 副本` 构建成功，退出码 0，受管文件 21 个，市场六包与测试公钥标记通过，构建后不创建 `workspace/`。
2. **已有用户文件目录保护**：对已有 `我的文件.txt` 的目录执行生成，退出码 1，文件内容保持 `KEEP-ME`，不生成 `app/` 或 `preview-manifest.json`。
3. **损坏输入与路径越界拒绝**：
   - Windows/Developer `SHA256SUMS` 摘要不匹配均退出 1，不创建输出目录；
   - 便携 ZIP 与测试市场 ZIP 加入 `../escape-*.txt` 越界条目后，均在解包阶段拒绝，退出 1，未在输出目录/临时根外产生逃逸文件；
   - 修改 `market/catalog.json` 或破坏 `preview-manifest.json` 后入口启动前拒绝，退出 1，不创建 `workspace/`；
   - **P26t2 必需载荷回归**：将 9 个必需条目路径前缀改为大写 `APP/`、`MARKET/`（其余 9 个载荷保持小写），并同时损坏 `market/catalog.json`；入口在启动 `runba.exe` 前即以非零退出（实测 `exit=1`、`exited=True`），不创建 `workspace/`；恢复原清单与目录后后续流程正常。规范化路径拒绝大小写变体与必需载荷逐一校验共同阻断旧实现的跳过路径。
4. **私有桌面隐藏启动**：入口以 `--hidden` 启动 `runba-preview`，状态为 `running=true`、`profile=runba-preview`、`version=1.0.0`、`visible=false`、`shortcut.state=active`；隔离目录创建 `workspace/runba-test/{config,data,cache,logs}`、`workspace/apps` 与 `runba.sqlite3`，不存在 `workspace/runba-production`、`app/data` 或沙箱 `Runba` 目录；插件注册表为 0 个插件；运行未改写 `app/`、`market/` 载荷。
5. **重复启动/双击语义**：再次调用入口 `--hidden` 通过单实例 IPC 转发显示并退出 0，原宿主 PID 不变（实测 `visible=true`），私有桌面出现真实 `Runba` 窗口（`1200×555` 物理像素）。
6. **插件中心与测试市场**：打开插件中心后缓存写出 `cacheGeneration=seq-1-f9d913b79836-<pid>-1`，缓存目录含六款插件 `runba.calculator`、`runba.clipboard`、`runba.code-helper`、`runba.json-editor`、`runba.password`、`runba.qrcode`，缓存 `catalog.json` 摘要与随附 `market/catalog.json` 一致；此时插件注册表仍为 0 个（不预装）。
7. **入口有序退出**：`Runba-Preview.cmd quit` 退出 0，后台入口进程退出 0，随后 `status` 返回非 0；自有 Job 活动 PID 清零、句柄全部关闭。
8. **更新保留**：篡改受管 `market/README.md` 后在含用户数据的同一目录重跑准备脚本，退出 0；受管文件恢复到清单摘要，而 `workspace/runba-test/data` 哨兵、`config` 哨兵、`runba.sqlite3`、插件中心缓存 `state.json` 摘要，以及根目录 `我的额外说明.txt`、`app/user-extra.txt`、`market/user-extra.txt` 全部保持不变。
9. **更新后重复使用**：同一目录再次隐藏启动成功（新 PID），原有 `workspace` 数据、SQLite 与插件中心缓存仍在，注册表仍 0 个插件；`quit` 再次有序退出 0。
10. **未受管文件冲突拒绝**：把旧清单去掉 `README.md` 并放置自定义 `README.md` 后重跑准备脚本，退出 1；自定义 README、清单文件和 `workspace` 哨兵均未被覆盖。
11. **密钥与正式信任检查**：生成目录/测试市场只含公开测试公钥指纹且位于公开测试指纹清单；未发现私钥文件扩展名或 PEM 私钥标记；目录 URL 全部为 `cdn.runba.test`；`test-market.json`、预览清单与来源验证报告均标记仅测试、非正式。

## 四、已知限制与未覆盖

1. **六包最终复打**：本次复用 2026-12-15 08:17 的当前 `dist/windows-x64` 便携测试成品与 P25f3 `dist/developer` 离线测试市场快照；按任务说明六包/最终发行仍待最终复打。实测在预览入口下打开了插件中心并缓存了完整六包测试目录，但未在预览入口下逐个安装六款插件并深点每个 NSH 面板内部控件；完整安装、授权与面板验收仍以 P25f3 及最终复打后的 P25 回归为准。复打后先更新 `dist/windows-x64` 与 `dist/developer`，再重跑 `prepare-preview.ps1` 即可按新校验和更新 `dist/preview`（保留试用数据）。
2. **Test 模式系统能力**：真实系统剪贴板、文件选择/保存对话框、通知、打开链接、自动粘贴、系统密钥服务与网络按 Test 策略拒绝；未验证这些能力的真实系统行为，也没有绕过或放宽既有策略。
3. **真实桌面交互**：本次只在私有桌面通过消息投递和入口进程验证窗口/插件中心/退出；未在真实用户桌面用物理鼠标双击、真实全局热键、托盘菜单、Explorer、输入法或系统签名弹窗验收（保持避免触碰真实桌面）。
4. **PowerShell 5.1 回退**：入口 `.cmd` 优先 `pwsh.exe`，仅在缺失时回退 `powershell.exe`；`.ps1` 带 UTF-8 BOM 并按 5.1 语法约束编写，不传执行策略覆盖参数；本次 Windows 11 环境只实测 PowerShell 7.7.0 在进程级 `RemoteSigned` 下的运行，未实际执行 5.1 回退路径，也未修改任何系统执行策略。
5. **平台与正式发行**：仅 Windows x64 本地未签名测试入口，不包含 ARM64、macOS、Linux、正式代码签名、正式市场站点/公钥或正式更新源；正式发布前仍需按 P24/P25/P26 总体验收另行处理。

## 五、P26t2 返工记录（P25rx4 第 4 项）

- **根因**：`Runba-Preview.ps1::Test-PreviewPayload` 检查必需项时用 `$rel.ToLowerInvariant()` 建键，但逐文件大小/SHA-256 校验使用大小写敏感的 `StartsWith('app/')`/`StartsWith('market/')` 过滤，最后只要求 `$checked` 不少于必需项数量；9 个必需条目改为 `APP/`、`MARKET/` 后会被必需项检查放过、被校验循环跳过，剩余 9 条满足数量下限。
- **修复**：清单受管路径必须是三个根入口文件名之一或规范小写 `app/`、`market/` 前缀，直接拒绝大小写变体；所有 `app/`、`market/` 条目均实际执行存在性、重解析点、大小与 SHA-256 校验，并把结果记入已校验键集合；随后按规范化键逐一确认 9 个必需载荷都在该集合中，不再使用数量下限。
- **命令策略**：从 `Runba-Preview.cmd` 的两处 PowerShell 调用移除执行策略覆盖参数，保留 `-NoLogo -NoProfile -File`；`packaging/preview`、`docs/P26-preview.md` 与生成的 `dist/preview` 中不再含该参数；未修改任何系统/用户执行策略。
- **回归**：`packaging/preview/test-preview.ps1` 新增 `uppercase_required_paths_with_corrupt_required_file_blocked_before_launch`，精确复现第 4 项（9 个必需条目大写前缀 + 损坏 `market/catalog.json`），实测退出 1、非超时、未创建 `workspace/`；全套 25/25 PASS，并在进程级 `RemoteSigned` 下通过。
- **隔离与产物**：验证仍仅在私有桌面与独立 Job、系统临时沙箱内进行，无系统追踪、无真实桌面/系统剪贴板/用户数据/`target/soak` 访问；`dist/preview` 已按新模板更新（复制 3 个已变更的受管入口/说明文件，保留 21 个受管载荷），新 `preview-manifest.json` 摘要见第三节。

## 六、改动文件

- `packaging/preview/prepare-preview.ps1`
- `packaging/preview/Runba-Preview.cmd`
- `packaging/preview/Runba-Preview.ps1`
- `packaging/preview/README.md`
- `packaging/preview/test-preview.ps1`
- `docs/P26-preview.md`（本文件）
- 生成物 `dist/preview/`（不纳入提交）

未修改共享文档、其他源码、正式发行物或测试市场源包；未提交、推送或发布。
