<!-- @author kongweiguang -->

# P24m macOS 发行打包与门禁

2026-12-15 · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P23 macOS 准备与修复](P23-macos.md) · [主仓入口](../README.md)

本文件记录 P24 主仓 macOS 发行接口 v1、应用包布局、正式签名/公证门禁、资源与 sidecar 核查、首装零插件与升级/卸载路径，以及本机实际执行过的静态与隔离负测。任务基线为 P23o 桌面源已合入当前工作树，P24m2 处理 P24r 第 6 项：最终产物成组提升与失败回滚、非预期目标拒绝、无关文件保留，以及由仓库既有 `packaging/linux/icons/runba-*.png` 只读派生应用图标；P24m3 处理 P24r2 第 6 项：回滚改为扫描私有备份目录固定目标名，消除备份 `mv` 完成后尚未内存记账的信号时序窗口，cleanup 期间忽略后续可捕获信号，补充 TERM 注入负测，并同步 `cargo xtask package` 已实现的实际入口。当前执行机是 Windows 11 x64，没有 macOS 实机、未安装 macOS Rust 目标、未执行 Cargo 编译或真实打包。**本轮没有生成真实 `.app`/DMG，没有执行真实签名、公证或实机启动；任何 macOS 发行仍须在真实 Darwin 环境重跑并留下证据。**

## P25a macOS `.runba` UTI 与文档类型（P25gap 1）

### 变更与接口

- `packaging/macos/Info.plist.in` 增加 `.runba` 文档关联：
  - `CFBundleDocumentTypes`：`CFBundleTypeRole=Viewer`、`LSHandlerRank=Alternate`（只进入“打开方式”候选，不覆盖用户已有默认程序）、`CFBundleTypeExtensions=[runba]`、`CFBundleTypeMIMETypes=[application/x-runba]`、`LSItemContentTypes=[dev.runba.package]`；
  - `UTExportedTypeDeclarations`：`UTTypeIdentifier=dev.runba.package`、`UTTypeDescription=Runba Plugin Package`、`UTTypeConformsTo=[public.data, public.archive]`、`UTTypeTagSpecification` 的 `public.filename-extension=[runba]` 与 `public.mime-type=[application/x-runba]`。
  - LaunchServices 打开 `.runba` 时把单个绝对文件路径作为 `argv[1]` 传给 `runba`，对应统一宿主接口 `runba <单个绝对.runba路径>`；已有实例跨进程转交由另人负责。
- `packaging/macos/package.sh` 定义 `DOCUMENT_UTI=dev.runba.package`，`verify_plist` 通过 `plutil -extract` 新增校验 `Viewer`、`Alternate`、扩展名/UTI/ConformsTo，并检查模板含 `public.filename-extension`/`public.mime-type` 键；更新 `packaging/macos/tests/negative_tests.sh` 的 `plutil` 桩返回对应新键。
- 新增 `packaging/macos/tests/test-file-association.sh`（静态 + 隔离负测）；未写 `dist`、未运行真实 macOS 打包/签名/公证。

### 实测与限制

```bash
cd /mnt/c/kong/personal-projects/runba/code/runba
bash packaging/macos/tests/test-file-association.sh
bash packaging/macos/tests/negative_tests.sh
```

- `test-file-association.sh`：**11/11 通过**（WSL Ubuntu/Python plistlib 解析模板与 package.sh 契约、`bash -n`、9 个负向变异拒绝：`LSHandlerRank=Default`、扩展名 `*`、缺 `CFBundleDocumentTypes`、错 UTI、缺 `public.filename-extension`、错 MIME、缺 `Alternate`/UTI plutil 校验、错 `DOCUMENT_UTI`）。
- 既有 `negative_tests.sh` 在 `plutil` 桩更新后复跑 **57/57 通过**；均为 WSL 静态/桩测试，不代表真实 macOS 工具或 LaunchServices 实测。
- **未真实验证**：无 Darwin 主机，未运行真实 `plutil -extract` 数组 keypath、Finder 双击/“打开方式”展示、LaunchServices 默认处理选择保持、`locate`/UTI 注册缓存刷新或签名/公证后的文档类型行为；需在 P25 真实 Mac 上验证。

## 一、发行接口 v1

### 命令与输入

```bash
bash packaging/macos/package.sh <BinDir绝对路径> <OutDir绝对路径> <版本> <arm64|x64>
```

- `BinDir`：已编译 Release 二进制所在绝对目录，必须包含三个普通可执行文件且不能是符号链接：`runba`、`runba-script-worker`、`runba-plugin-host`（无 `.exe` 后缀）。脚本不调用 Cargo/npm，不下载源码或资源。
- `OutDir`：绝对输出目录；不存在时在 macOS 上创建。中间文件只写 `OutDir/.runba-package.XXXXXX` 隐藏暂存目录，退出时清理。
- `<版本>`：只接受纯数字 `X.Y.Z`（例如 `1.0.0`），同时写入 `Info.plist` 的 `CFBundleShortVersionString` / `CFBundleVersion` 与产物文件名。
- `<arm64|x64>`：`arm64` 要求 Mach-O 为 `arm64`；`x64` 要求 Mach-O 为 `x86_64`。三个二进制必须各自精确等于请求的单一架构，错架构、通用二进制（`arm64 x86_64`）和 `arm64e` 都被拒绝。

在真实 macOS 上由前段构建后调用：

```bash
cargo build --release --locked \
  -p runba-desktop -p runba-plugin-host -p runba-script-runtime --bins
bash packaging/macos/package.sh \
  "$PWD/target/release" "$PWD/dist/macos-arm64" 1.0.0 arm64
# Intel 目标把架构参数与输出目录换成 x64
bash packaging/macos/package.sh \
  "$PWD/target/release" "$PWD/dist/macos-x64" 1.0.0 x64
```

### 输出文件（全部门禁通过后才写出）

| 文件 | 说明 |
|---|---|
| `Runba-1.0.0-macos-arm64.dmg` | 压缩 UDZO DMG，内含 `Runba.app` 与 `/Applications` 拖放符号链接；x64 同理为 `Runba-1.0.0-macos-x64.dmg` |
| `Runba-1.0.0-macos-arm64.dmg.sha256` | 标准 `shasum -a 256 -c` 格式：`<64位sha256>  <DMG文件名>` |
| `Runba-1.0.0-macos-arm64.manifest.json` | 机器可读清单：`format=runba-macos-package-v1`、版本、接口架构与 Mach-O 架构、`bundleId`、`minimumMacOS`、真实 `mode`/`formalRelease`/`signing`/`notarization`、DMG 与三个最终二进制的字节数和 SHA-256 |

退出码：`0` 全部通过并写出文件；`2` 参数或正式发行配置错误（未创建输出目录）；`1` 非 Darwin 宿主、缺工具、图标/架构/依赖/结构校验、签名、公证、staple、Gatekeeper 或构建失败。发布前会拒绝目标位置上的目录、符号链接或特殊文件；发布中任一 rename/回读失败或可捕获信号会逆序恢复旧版三件套并清理暂存，不改动无关文件；回滚无法完成时保留暂存与旧版备份并报错。脚本失败时不会把旧文件改写成“本次成功”，也不会打印正式通过。

### 本地测试模式与正式发行模式

**默认未设置任何 `RUNBA_MACOS_*` 正式配置时为 `local-test`**：只对包内三个二进制和 `Runba.app` 做 ad-hoc 签名（`codesign --sign -`）并校验；不向 Apple 公证、不执行 `spctl` 正式验收；manifest 固定写入：

```json
"mode": "local-test",
"formalRelease": false,
"signing": "adhoc",
"notarization": "not-run"
```

日志与汇总明确打印“仅 ad-hoc 签名、未公证；不得称正式发行通过”。该产物只用于本地流程与结构验证；拿到其他 Mac 上会因未公证被 Gatekeeper 拦截，不能通过移除 quarantine 等方式当作可分发版本。

**设置任一正式变量即进入 `formal-release`**；任一必需项缺失直接失败，绝不静默回退 `local-test`：

| 环境变量 | 要求 |
|---|---|
| `RUNBA_MACOS_RELEASE` | 可选，只接受 `0` 或 `1`；`1` 可显式要求正式门禁，但单独设置仍因缺证书/公证配置失败 |
| `RUNBA_MACOS_SIGN_IDENTITY` | 正式发行必填；必须包含 `Developer ID Application`（接受证书身份全名）；拒绝 `-`、`Apple Development` 等 |
| `RUNBA_MACOS_NOTARY_PROFILE` | 公证凭据二选一之一：`xcrun notarytool` 的钥匙串 profile 名 |
| `RUNBA_MACOS_NOTARY_KEY_PATH`、`RUNBA_MACOS_NOTARY_KEY_ID`、`RUNBA_MACOS_NOTARY_ISSUER_ID` | 公证凭据二选一之二：App Store Connect API `.p8` 密钥路径、Key ID、Issuer ID；三个必须同时提供，不能与 profile 混用 |
| `RUNBA_MACOS_ENTITLEMENTS` | 可选；正式签名时传给 `codesign --entitlements`，必须是存在的绝对文件路径；当前仓库未提供 entitlements 文件，默认不启用任何额外授权 |

`formal-release` 顺序：逐层签名（`runba-script-worker`、`runba-plugin-host`、`runba`，再 `Runba.app`，均 `--options runtime --timestamp --sign`）→ 打包 app ZIP → `notarytool submit --wait --output-format json` 并核对 `status == Accepted` → `stapler staple/validate` app → 生成含 app 与 `/Applications` 链接的 DMG，并复核复制进 DMG 暂存目录的 app 签名与公证票据 → 用同一 Developer ID 身份签名 DMG → 再次公证 DMG 并核对 `Accepted` → staple/validate DMG → 复核三个二进制与 app 的 `codesign --verify --deep --strict`、证书 `Authority=Developer ID Application`、`TeamIdentifier`、hardened runtime、非 adhoc → `hdiutil verify` → `spctl --assess --type execute`（app）与 `spctl --assess --type open --context context:primary-signature`（DMG）通过。只有全部通过，manifest 才写 `formalRelease: true`、`signing: developer-id`、`notarization: accepted-stapled`，才把三个文件移入 `OutDir`。

对 app 与 DMG 各做一次公证是为了让用户拖出的 app 与 DMG 自身都能离线 staple 验证；代价是正式发布需要两次公证等待与 Apple 网络访问。脚本不打印也不读取密钥内容；使用 API 密钥时只检查路径存在并把参数传给 `notarytool`。

### 成组发布、旧版恢复与非预期目标

最终三个文件（DMG、`.dmg.sha256`、`.manifest.json`）只在全部构建与门禁通过后成组提升到 `OutDir`：

1. 暂存目录中先生成并回读校验完整产物集；进入提升前再次预检 `OutDir`：只检查这三个固定目标名，若其中任一项是符号链接、目录或非普通文件，立即以“拒绝非预期目标”失败，不移动或删除任何既有文件。`OutDir` 中其他名称的文件与子目录一律视为无关文件，既不校验也不清理，保留原样。
2. 为旧版本建立私有备份目录（`STAGE/previous`），把已存在的旧三件套普通文件先移入备份；随后确认三个目标位置全部空出。发布每个新文件前再次确认目标未被意外占用。
3. 按固定顺序提升三件套；全部移入后执行组回读：三个目标均为普通文件（非符号链接）、DMG SHA-256 等于本次摘要、`.dmg.sha256` 用 `shasum -a 256 -c`（或 `sha256sum -c`）通过、manifest 中的 DMG 文件名与 SHA-256 一致。全部通过才标记发布完成并让暂存备份随暂存目录清理。
4. 任一备份/提升/回读失败或 `die` 退出都会触发回滚：删除本次已提升的目标普通文件，再扫描私有备份目录中存在的固定目标名并按逆序（manifest → `.dmg.sha256` → DMG）恢复到原目标名。回滚不依赖“`mv` 返回后才写入的内存备份列表”，因此即使 TERM/INT/HUP 在旧文件 `mv` 已完成但脚本尚未来得及记账时到达，也能通过扫描备份目录恢复该文件；备份目录中的非预期残留或无法恢复的目标会使回滚失败并保留备份。cleanup 开始回滚时还会忽略后续 INT/TERM/HUP，避免二次信号打断恢复。回滚成功打印“已恢复旧版产物组”并保持原失败退出码；回滚不完整时保留整个暂存与备份目录并打印路径，绝不静默清理旧文件。

边界说明：固定文件名下三个独立文件无法用单个 POSIX rename 变成内核级原子提交，因此采用同卷备份、逐项 rename、回读校验与回滚实现“整组成功或恢复旧版”；注入中途命令失败、备份/提升窗口 TERM 与恢复期二次 TERM 已由隔离负测覆盖。SIGKILL/断电若恰好发生在 rename 窗口内无法执行进程内回滚，旧文件仍位于未清理的隐藏暂存目录，不能宣称该场景自动恢复。

## 二、应用包布局与资源/sidecar 核查

`package.sh` 在暂存目录组装如下精确最小布局并执行硬校验：

```text
Runba.app/                         # 以下为签名前由脚本校验的最小布局
└── Contents/
    ├── Info.plist                 # 由 Info.plist.in 替换版本/最低系统版本
    ├── PkgInfo                    # APPL????
    ├── MacOS/
    │   ├── runba                  # 桌面组合根
    │   ├── runba-script-worker    # 脚本工作进程 sidecar
    │   └── runba-plugin-host      # CLI 安装桥可执行文件
    └── Resources/
        └── AppIcon.icns           # 仅有的外部资源；由仓库只读 PNG 派生
```

签名后 `codesign` 会在 `Contents/` 下增加 `_CodeSignature/CodeResources`，这是正常签名封存内容；脚本的精确文件/目录白名单在签名前执行，用来保证组装阶段没有夹带资源或插件。

`Info.plist` 关键字段：`CFBundleIdentifier = dev.runba.app`、`CFBundleExecutable = runba`、`CFBundleIconFile = AppIcon`、`CFBundleShortVersionString = CFBundleVersion = 版本`、`LSUIElement = true`（菜单栏代理形态，不占 Dock）、`NSHighResolutionCapable = true`、`NSPrincipalClass = NSApplication`、`LSMinimumSystemVersion = 11.0`。当前不声明摄像头/麦克风/定位/Apple Events/Accessibility 等隐私用途键，因为现有功能未使用这些受 TCC 保护的 API；若后续功能引入，需同步补 `UsageDescription` 并重新验收。

脚本在暂存目录内强制检查：

1. `plutil -lint` 通过，并回读 `CFBundleExecutable`、`CFBundleIdentifier`、`CFBundleIconFile`、两个版本键、`LSMinimumSystemVersion`、`LSUIElement`、`NSHighResolutionCapable` 与期望一致。
2. 图标源只读引用 `packaging/linux/icons/runba-{16,32,48,64,128,256,512}.png`：在接触 Darwin 工具前拒绝缺失、符号链接、不可读或空文件；在 Darwin 上再用 `sips` 核对每个源的实际像素宽高等于文件名尺寸。脚本只 `cp` 到暂存 `AppIcon.iconset`，不写回源目录。标准 iconset 映射为 16、32（16@2x/32）、64（32@2x）、128、256（128@2x/256）、512（256@2x/512）；`icon_512x512@2x.png`（1024px）由暂存的 512 源副本经 `sips -z 1024 1024` 放大派生（仓库没有原始 1024px 资产，属已知清晰度限制）。`iconutil -c icns` 生成 `Contents/Resources/AppIcon.icns` 后，校验其为非空普通文件且文件头为 `icns`。
3. 三个二进制在源目录与包内均为普通可执行文件、非符号链接；`lipo -archs` 精确匹配请求架构；复制后 `cmp` 逐字节一致。
4. `Runba.app` 的普通文件集合恰好为上述 6 个文件（`Info.plist`、`PkgInfo`、三个 Mach-O、`Resources/AppIcon.icns`），目录集合恰好为 `Contents`、`Contents/MacOS`、`Contents/Resources`；无符号链接、无其他资源、无 `.runba`/`plugin.json`。
5. 对包内三个二进制执行 `otool -L`：只允许 `/System/Library/`、`/Library/Apple/System/Library/`、`/usr/lib/` 系统依赖，或指向包内实际存在文件的 `@executable_path/`、`@loader_path/`；拒绝 Homebrew `/opt/homebrew`、`/usr/local`、`@rpath` 和带 `..` 的相对依赖。

与源码静态核对结论（本轮未编译、未链接，仅读源码）：

- **脚本工作进程**：`crates/script-runtime/src/runtime.rs` 的 `resolve_worker_program` 在未显式配置 `worker_program` 时，从当前可执行文件同目录及最多两级上级查找 `runba-script-worker`；放进 `Contents/MacOS` 与 `runba` 同目录即满足。工作进程以 `env_clear()` 启动，不依赖外部环境变量；实际启动与健康检查仍需真实 Mac 验收。
- **CLI 宿主安装桥**：桌面主程序把 `runba-plugin-host` 作为库链接，不启动独立桥进程；但 `sdk/packages/cli/src/host-bridge.ts` 的已安装固定候选中包含 `/Applications/Runba.app/Contents/MacOS/runba-plugin-host` 与 `Contents/Resources/runba-plugin-host`。本包把可执行文件放在 `Contents/MacOS`，满足第一个候选且与桌面二进制同目录；不复制第二份到 `Resources`，避免包体翻倍和签名对象歧义。若装入 `~/Applications`，CLI 需显式 `--host-bridge` 或 `RUNBA_HOST_BRIDGE`；正式独立 CLI 发行不在本包范围。
- **外部资源**：`crates/launcher-view/src/icons.rs` 通过 `include_bytes!` 把启动器界面图标与空态插画编入二进制；未发现桌面启动路径需要外置字体、模板或插件资源。包内唯一外置资源是 `Resources/AppIcon.icns`，由仓库原创 `packaging/linux/icons/runba-*.png` 只读派生（不修改 Linux 包源文件）；脚本拒绝白名单之外的任何文件/目录，未来若新增外置资源必须同步更新布局白名单与校验。原 `.icns` 派生与 Finder/Dock 实际显示仍需真实 Mac 验证。
- **最低系统版本**：11.0 是 Apple Silicon 的起始版本并覆盖 Intel Big Sur；本机无法检查实际 `LC_BUILD_VERSION minos`，真实 Mac 必须用 `otool -l` 核对三个二进制不高于 11.0，若工具链抬高了最低版本则调整模板并重验。

## 三、首装零插件、升级与卸载路径

### 首装零插件

- **包层面**：应用包不包含任何 `.runba`、`plugin.json` 或预置插件目录；`Resources` 仅包含应用图标 `AppIcon.icns`。脚本对精确文件/目录集合做硬门禁，任何额外资源或预置插件都会使打包失败。
- **运行层面**：桌面组合根 `crates/desktop/src/launcher/plugins.rs` 的 `LivePlugins` 按存储打开 `PluginHostEngine`，未发现内置六款插件的自动安装或种子数据；插件管理器在 `data/plugins/` 下以 `registry.json` 为权威状态，缺失视为空注册表（`crates/plugin-manager/src/registry.rs`）。市场在 1.0 未配置正式站点/公钥（P16 记录），首装不会自动拉取插件。因此全新数据目录首装为 0 插件，六款官方工具均从市场或本地导入获得。
- **真实 Mac 待验**：本轮没有运行图形界面，P25 需在一次性 macOS 用户/虚拟机中确认首启首页无六款插件命令、插件中心已安装为 0、`~/Library/Application Support/Runba/data/plugins` 无插件记录，再做市场/本地导入。

### 升级路径

本包是拖放式 `.app`，不使用 `pkg` 安装、LaunchAgent/LaunchDaemon、系统扩展或特权 helper：

1. 通过菜单栏“退出 Runba”或 `Runba.app/Contents/MacOS/runba quit`（默认 profile）有序退出；确认没有残留 `runba`/`runba-script-worker`。
2. 用新版 `Runba.app` 整体替换 `/Applications/Runba.app`（或用 `~/Applications/Runba.app`）；用户数据完全位于应用包外，不会随替换丢失：
   - `~/Library/Application Support/Runba/config`
   - `~/Library/Application Support/Runba/data`（`runba.sqlite3`、`backups/`、`migrations/`、`quarantine/`、`recovery/`、`index/`、`plugins/` 与插件数据）
   - `~/Library/Caches/Runba`（可重建图标等缓存）
   - `~/Library/Logs/Runba`
3. 首次启动新版打开同一数据目录；SQLite Schema 升级沿用 P06：已有用户数据先在线备份到 `data/backups/`，中断可幂等重试；遇到较新版本数据库保留原件并进入可见恢复流程。替换 app 本身不执行迁移、不删除数据；旧版 app 可保留作回退，但降级遇到较新 Schema 时仍受 P06 保护。
4. `runba-plugin-host` 与 `runba-script-worker` 随 app 一起替换，保证与主程序同批次；升级不改写用户插件数据目录。

真实 Mac 上需由 P25 验证：退出后替换、配置/历史/六插件与数据保留、版本号更新、首次启动不丢焦点/不重新预置插件、旧 app 回退与备份恢复。

### 卸载路径

- 退出 Runba，删除 `/Applications/Runba.app`（或 `~/Applications/Runba.app`）即可移除程序；包不注册系统级组件，`start_on_boot` 在 macOS 仍是 P21/P23 记录的功能缺口，当前不会写入登录项。
- 默认卸载保留用户数据；如用户明确要求彻底清除，需要自行删除以下目录（这是数据删除操作，发行包脚本不会自动执行）：
  - `~/Library/Application Support/Runba`（同时包含 `config` 与 `data`）
  - `~/Library/Caches/Runba`
  - `~/Library/Logs/Runba`
- 若用户启用过剪贴板历史加密，钥匙串可能保存服务 `Runba.ClipboardHistory`、账号 `history-key-v1` 的密钥（只在 P20 剪贴板历史启用并创建时存在）；删除 app 不会删除它，彻底清除数据时应在“钥匙串访问”中按服务名检查并仅删除该项。不要为此读取或导出其他钥匙串条目。
- AppKit/菜单栏自动保存可能在 `~/Library/Preferences/dev.runba.app.plist` 或 `~/Library/Saved Application State/dev.runba.app.savedState` 留下应用偏好/状态；彻底清理用户痕迹时可一并检查，但这不是程序必需数据。

## 四、本轮实际执行的静态验证与隔离负测

环境：Windows 11 x64 + PowerShell 7.7.0，WSL Ubuntu 22.04 `bash 5.1.16`（**不是 macOS bash 3.2**）。未执行 Cargo 编译、npm、网络、提权、系统修改、全局追踪，未访问密钥或用户数据，未触碰仓库 `target/soak` 及其进程。WSL 每次启动有 localhost 代理配置提示，不影响命令结果。

| 命令（均在主仓 `C:\kong\personal-projects\runba\code\runba` 下） | 实际结果 |
|---|---|
| `wsl.exe -e bash -lc 'cd /mnt/c/kong/personal-projects/runba/code/runba && bash -n packaging/macos/package.sh && bash -n packaging/macos/tests/negative_tests.sh && echo bash-syntax-ok'` | 输出 `bash-syntax-ok`，退出 0；`shellcheck` 未安装，未执行 shellcheck |
| `wsl.exe -e bash /mnt/c/kong/personal-projects/runba/code/runba/packaging/macos/tests/negative_tests.sh` | **57 项通过，0 项失败**，退出 0；临时目录自动清理 |
| PowerShell `[xml](Get-Content -Raw packaging\macos\Info.plist.in)` 与 Python `plistlib.load` 读取模板 | XML 合法；模板可按 plist 解析，含 `CFBundleExecutable`、`CFBundleIconFile`、`CFBundleIdentifier`、`CFBundleShortVersionString`、`CFBundleVersion`、`LSMinimumSystemVersion`、`LSUIElement`、`NSHighResolutionCapable` 等键（占位符替换前） |
| Python 解析 `packaging/linux/icons/runba-*.png` PNG IHDR | 16/32/48/64/128/256/512 七个源文件均为对应正方形尺寸、PNG 签名合法；本次只读未改源 |
| 文件字节检查（Python 读取三个包内脚本/模板） | `package.sh` 1027 行、`Info.plist.in` 36 行、`tests/negative_tests.sh` 738 行；均为 LF、0 个 CRLF、无 UTF-8 BOM |
| `git status --short -- packaging/macos/package.sh packaging/macos/Info.plist.in packaging/macos/tests/negative_tests.sh docs/P24-macos.md` | 仅本任务四个允许路径被修改；未提交、未暂存 |

隔离负测覆盖（`packaging/macos/tests/negative_tests.sh`）：

- 参数契约（退出 2，不创建 OutDir）：0/3/5 个参数、相对 BinDir/OutDir、根目录 OutDir、非法版本 `1.0` / `1.0.0-rc1` / `v1.0.0`、非法架构 `amd64` / `x86_64` / `arm64e`。
- 输入预检（退出 1，不创建 OutDir）：缺 BinDir、缺 `runba-script-worker`、符号链接二进制、不可执行二进制、缺少只读图标源。
- 非预期目标预检：OutDir 目标名为目录或符号链接时以“拒绝非预期目标”失败；目录/符号链接及无关文件快照保持原样。
- 正式发行门禁（退出 2，不回退本地模式）：仅 `RUNBA_MACOS_RELEASE=1`、Apple Development 身份、有 Developer ID 缺公证、有公证 profile 缺身份、API 凭据缺 issuer、profile 与 API 密钥混用、相对 entitlements 路径；并确认未创建/读取测试用 `.p8` 文件。
- Darwin 门禁：当前非 Darwin 宿主运行合法输入被拒绝且不创建 OutDir。
- 临时 PATH 桩工具负测（**不代表真实 macOS 工具、签名、公证或 DMG 通过**）：arm64 任务中 sidecar 返回 `x86_64` 被拒、通用二进制被拒、Homebrew 动态依赖与 `@rpath` 依赖被拒、公证返回 `status=Invalid`（即使进程退出 0）被拒且不覆盖 OutDir 中既有同名旧文件、不留下校验/清单/隐藏暂存目录、公证命令非零退出被拒、Gatekeeper `spctl` 拒绝 app 时正式流程失败且暂存被清理不产出正式文件。
- 图标与资源桩负测：图标源像素尺寸不符被拒、`AppIcon.icns` 文件头非 `icns` 被拒、Resources 出现额外文件导致最小布局校验失败；测试前后计算仓库 `packaging/linux/icons/runba-*.png` 摘要一致，证明源文件只读未改写。
- 成组发布与信号桩测试（输出为临时桩 DMG/文件，**不是真实 `.app`/DMG 或签名证据**）：本地模式成功替换旧三件套并保留无关文件/子目录；通过临时 `mv` shim 分别在校验文件、manifest 提升时注入中途失败，断言旧三件套与无关文件按内容快照完全恢复、回滚日志出现且无隐藏暂存残留；无旧产物时注入失败会清除已提升半成品并保留无关文件；在备份 `mv` 真实完成后、脚本内存记账前向临时脚本进程注入 TERM，断言备份目录扫描能恢复旧版且退出码为 143；在提升 `mv` 真实完成后注入 TERM，断言新文件被移除、旧三件套与无关文件恢复；恢复期间再注入第二次 TERM，断言不中断回滚且二次信号确实已送达。所有信号均通过临时 shim 向本测试自建的 package.sh 子进程发送，不操作其他进程。

P25a 已追加 `packaging/macos/tests/test-file-association.sh`（静态解析模板/package.sh 与 9 项负向变异，11/11 通过）；`negative_tests.sh` 的 `plutil` 桩同步补充文档类型/UTI 键后 57/57 通过。两者仍为 WSL 静态/桩验证，未执行真实 macOS 上的 bash 3.2 运行、任何 `lipo`/`otool`/`plutil`/`sips`/`iconutil`/`dd`/`codesign`/`ditto`/`hdiutil`/`xcrun`/`spctl` 真实调用、真实 Mach-O 与 PNG 尺寸/icns 生成、真实 `.app`/DMG 组装与挂载、成组发布在真实 macOS 文件系统上的 rename 故障/INT/HUP 注入、Developer ID 签名与公证、Gatekeeper 验收、应用启动与升级/卸载。

## 五、真实 macOS 待验步骤与缺口

以下命令均未在本机执行，留给真实 Mac / P25；必须使用隔离的临时目录或一次性系统账户，不读取正式用户数据。

1. **本机工具与构建**：确认 `xcode-select -p`、`bash --version`（3.2 兼容路径）、Rust 1.100.0 与三个 Release 二进制架构；先运行 `bash packaging/macos/tests/negative_tests.sh` 确认隔离负测在真实 macOS 的 bash/工具路径下仍退出 0（该测试仍为桩测试，不等于真实 DMG）；再执行 `bash packaging/macos/package.sh <abs BinDir> <abs OutDir> 1.0.0 arm64`（无密钥本地测试模式），核对退出 0、manifest `mode=local-test`/`formalRelease=false`、`.sha256` 可用 `shasum -a 256 -c` 校验，且脚本打印“不得称正式发行通过”。x64 在 Intel 机器或对应二进制上重复。
2. **包布局与依赖独立复核**：挂载/复制 DMG 后确认 `Runba.app/Contents/MacOS` 恰好三个可执行文件、`Contents/Resources` 恰好只有 `AppIcon.icns`且 Finder/Dock 显示图标、`Info.plist` 通过 `plutil -lint` 且 `CFBundleIconFile=AppIcon`，`lipo -archs`、`otool -L` 与图标源/icns 检查符合第 2 节；核对 `otool -l` 的 `LC_BUILD_VERSION minos` 不高于 11.0；检查 `codesign --verify --deep --strict --verbose=2 Runba.app` 通过且本地模式仅 adhoc。
3. **sidecar 与零插件实机检查**：从隔离临时副本执行 `Runba.app/Contents/MacOS/runba --version`、`--smoke`（使用系统临时目录，不开窗口）；按 P23 门禁的隔离 profile/`--isolated-root` 启动打包后的 app 再 `quit`，检查临时 `runba-test/data/plugins` 无插件记录且首页/搜索无插件命令；用打包的 `runba-plugin-host plugin-bridge --isolated-root <临时目录>` 发一条 `shutdown` 请求验证桥可执行；用 SDK 模板生成的临时 script 插件经真实宿主桥在隔离根安装，确认实际拉起同目录 `runba-script-worker` 并健康检查通过。不得把本机桩测试当作这些结果。
4. **正式签名与公证**：在配置好 Developer ID Application 证书与 notary 凭据的 Mac 上执行 `RUNBA_MACOS_RELEASE=1` 完整流程；核对两次 `notarytool` 均 `Accepted`、app 与 DMG `stapler validate` 通过、`spctl` 对 app 与 DMG 均通过、manifest `formalRelease=true`。另做负测：故意移除/错用身份或让公证失败，必须非零且不产出/不覆盖正式文件，不能出现 local-test 成功被当正式发行。
5. **成组发布实机故障注入**：在一次性 Mac 的临时 OutDir 放置旧三件套、无关文件与一个目标冲突（目录/符号链接），确认预检拒绝且旧文件和无关文件字节/内容不变；再用故障注入或只读临时卷在提升中途失败，确认旧版三件套恢复、无混合产物；P25 仍需覆盖真实文件系统权限/空间异常。
6. **P25 全链路**：干净 macOS 账户/临时 HOME 首装、拖入 `/Applications`（或 `~/Applications`）、首次启动零插件、市场/本地导入六款包、配置与历史持久化、退出后替换新版 app 升级保留数据、卸载并分别验证保留数据与显式清理（含可选钥匙串项）。

已知缺口/阻塞：

- 无 macOS 实机与 macOS 工具链，无法给出真实 `.app`/DMG、签名、公证、启动或 UI 结果；P24 macOS 只能记“打包脚本、门禁、图标派生与成组发布回滚已实现，静态/隔离负测通过，真实发行待验”。
- 真实 `sips`/`iconutil` 生成 `AppIcon.icns`、1024px 由 512px 源放大后的清晰度、Finder/Dock 图标显示未实测；`LSMinimumSystemVersion=11.0` 与真实二进制 minos 的一致性未测。
- 正式公证需要 Apple 开发者证书、钥匙串 profile 或 App Store Connect API 密钥与网络；本轮未访问这些凭据，也未配置 CI 签名。
- 固定文件名下三件套不能单个系统调用原子提交；SIGKILL/断电在 rename 窗口无法执行进程内回滚（旧文件保留在未清理隐藏暂存目录，需人工恢复）。WSL 桩测试已注入 TERM 覆盖备份完成未记账、提升完成与恢复期二次信号窗口；INT/HUP 与真实 macOS 文件系统上的信号时序仍未实机验证。
- 真实 Mac 的 `runner` 是否使用 bash 3.2、`ditto`/`hdiutil`/`notarytool` 输出格式与 `spctl` 本地化差异未实测；脚本按失败即中止设计，首次实机运行需主控复核输出。
- P23 macOS 实机缺口（菜单栏/热键/拼音/多屏/剪贴板/Keychain 等）仍是前置风险；本包只保证布局与门禁，不替代 P23/P25 交互验收。

## 六、CI 与 xtask 对接摘要

本轮未修改 `.github/`、CI yml、`crates/xtask` 或共享文档；以下同步 `crates/xtask/src/package.rs`（P24x）已实现的实际入口与 macOS 发行接口 v1 的衔接。

- **macOS 脚本直接调用（发行接口 v1）**：仅在 `Darwin` runner 上从主仓根执行 `bash packaging/macos/package.sh "$PWD/target/release" "$PWD/dist/macos-${ARCH}" "${VERSION}" "${ARCH}"`；`ARCH` 为 `arm64` 或 `x64`。`BinDir`/`OutDir` 必须由调用方转成绝对路径；脚本不读 `Cargo.toml`，版本号作为第三参传入（当前示例 `1.0.0`）。macOS runner 必须完整检出 `packaging/linux/icons/runba-*.png`（只读复用，不复制到 macos 目录），否则以“缺少图标源”失败；需要 `sips`、`iconutil` 等 macOS 工具。
- **`cargo xtask package` 已实现入口**（`crates/xtask/src/main.rs` 解析并调用 `crates/xtask/src/package.rs`）：
  - 默认 `cargo xtask package` 为本机原生平台/架构的本地/CI 测试路径：读取 `crates/desktop/Cargo.toml` 的纯数字 `X.Y.Z` 版本（拒绝前导零、预发布后缀、workspace 继承及超范围段），清理 `CARGO_BUILD_TARGET` 后执行 `cargo build --release --locked --target-dir <repo>/target -p runba-desktop -p runba-plugin-host -p runba-script-runtime --bins`，核对同目录三件格式/架构与 `runba --version` 版本，再以绝对 `BinDir`/`OutDir` 调用本平台 `packaging/<platform>/package.*`；macOS 调用即 `bash packaging/macos/package.sh <repo>/target/release <repo>/dist/macos-<x64|arm64> <version> <x64|arm64>`。不支持的 OS/CPU（非 windows/linux/macos × x86_64/aarch64）或缺失打包脚本以平台缺口退出 2，不做交叉编译。
  - 可选参数：`--prebuilt <目录>` 跳过 Cargo 构建，校验目录内三件 Release 后直接交给 `package.sh`；`--verify-prebuilt <目录>` 只核对三件不构建不打包；`--build-only` 只构建并核对，供受控执行器先签名/再以 `--prebuilt` 打包；`--build-only` 与 `--prebuilt`/`--verify-prebuilt` 互斥，未知/重复/缺值参数退出 2。预构建与输出目录解析拒绝指向/包含 `target/soak` 或 `target/debug`。
  - 打包后 xtask 独立回读 `dist/macos-<arch>`：确认三件固定文件（`Runba-<version>-macos-<arch>.dmg`、`.dmg.sha256`、`.manifest.json`）均为非空普通文件、无符号链接，重新计算并核对 `.dmg.sha256`，并检查输出目录无 `.runba`/`plugins` 载荷；失败返回非零。
  - 模式门禁：默认模式检测到任何正式发行环境变量（包括 `RUNBA_MACOS_*`、`RUNBA_FORMAL_RELEASE_AUTHORIZATION`、市场/更新公钥变量）直接退出 2，避免把正式配置混入测试包。`--formal-release` 先校验独立授权、市场/更新公钥成组配置（拒绝公开测试公钥与保留/内网地址），macOS 还必须满足 `RUNBA_MACOS_RELEASE=1`、`RUNBA_MACOS_SIGN_IDENTITY` 含 `Developer ID Application`、`RUNBA_MACOS_NOTARY_PROFILE` 或成组 API 三件套（密钥路径需存在的绝对路径）及可选绝对 entitlements 路径；预检通过后把环境原样传给 `package.sh`，由本脚本实际执行 Developer ID 签名、公证、staple、Gatekeeper 检查与产物回读。xtask 自身不生成签名或公证，也不打印私钥。
  - 环境隔离注意：本脚本的成功/失败发布回滚逻辑对所有模式生效；OutDir 中三个固定目标名若有普通旧文件会被成组替换并备份，失败/信号回滚旧版；目录/符号链接或特殊文件目标被拒绝；其他文件/目录保留。
- **产物上传**：上传 `Runba-<VERSION>-macos-<ARCH>.dmg`、`.dmg.sha256`、`.manifest.json` 三个文件；校验可在任意 macOS/Linux 用 `shasum -a 256 -c`（或 `sha256sum -c`）复核，Windows 可用 `Get-FileHash` 对比 manifest/校验行。
- **模式与密钥**：CI 普通冒烟/PR 打包不传正式变量，得到 manifest `formalRelease=false`、`mode=local-test`，不得当作可发布制品；正式发布 job 必须走 `cargo xtask package --formal-release`（或直接调用本脚本并配置对应环境）。缺少任一项脚本/xtask 返回 2 或 1，不能降级成 local-test；CI 应只在 formal job 成功且 manifest `formalRelease=true` 时继续发布。证书/钥匙串 profile/API 密钥只通过 CI secret/临时钥匙串注入；Apple 公证需要网络，API 密钥文件需在 job 内临时准备并在结束后清理。
- **接口边界**：脚本仍接受四个位置参数并输出上一节列出的三个文件；`cargo xtask package` 固定输出到 `dist/macos-<arch>`，正式模式的完整构建/签名/公证在真实 Mac 与受保护 runner 上尚未执行，不能由本机桩测试代替。
