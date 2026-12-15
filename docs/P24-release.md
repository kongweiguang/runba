<!-- @author kongweiguang -->

# P24x 发行入口、六目标 CI 与受控正式签名交接（P24x2/P24x3 改进）

2026-12-15 · [主仓入口](../README.md) · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P24 Windows](P24-windows.md) · [P24 Linux](P24-linux.md) · [P24 macOS](P24-macos.md) · [P24 市场](P24-market.md) · [P24 开发者材料](P24-developer.md)

P26gh3 补充：正式发行仅安装版（Windows `setup.exe`、Linux DEB、macOS DMG），本地测试打包仍保留便携 ZIP 与 AppImage；详见第十节。

P26gh4 补充：正式 workflow 的受控签名/公证/更新清单签名 job 已改用 self-hosted 受控 runner；更新清单与内部交接格式与发布侧统一为 Windows `.exe`、macOS `.dmg`、Linux `.deb`，详见第十一节。

本轮在同一会话改进 P24x（P24x2 修订 runner/签名交接，P24x3 接入 P24u2 共用测试指纹与三项更新信任、按 P24w3 签名封存对齐并清零 xtask 严格 clippy），只写 `crates/xtask/`、`packaging/release/`、`.github/workflows/` 与本文件；**未改** `Cargo.toml`、`Cargo.lock`、`packaging/{windows,linux,macos}/`、`packaging/update/`、`packaging/developer/`、`packaging/test-key-fingerprints.txt`、桌面源码或共享文档。按任务边界只运行了 xtask 单元/严格 clippy（独立 `rustc --test` 与 Windows/Linux clippy）、脚本语法检查、YAML 解析和系统临时目录内的合成夹具负测/临时测试密钥；**没有实打、没有重编 Release、没有运行真实 CI/签名/公证、没有访问用户凭据或真实私钥、没有推送/提交/发布、没有操作其他仓或触碰 `target/soak`**。真实发行打包、受控签名执行器和 CI 实跑仍由主控最终重跑验收。

## 一、按官方当前文档核对并更新六个原生 runner

本轮只读核对 GitHub 官方文档 <https://docs.github.com/en/actions/reference/runners/github-hosted-runners>（Standard runners 表，当前页面列出 `windows-2025`、`windows-11-arm`、`ubuntu-22.04`、`ubuntu-22.04-arm`、`macos-15-intel`、`macos-15` 等支持标签；`macos-13`/`macos-14` 已不在当前表中）：

| 目标 | runner | 说明 |
|---|---|---|
| `windows-x64` | `windows-2025` | 官方标准 Windows x64 镜像；镜像已含 Inno Setup 6，工作流仍做存在性预检和缺失时 `choco` 回退 |
| `windows-arm64` | `windows-11-arm` | 官方标准 Windows arm64 官方标签（原生 arm64，不交叉编译） |
| `linux-x64` | `ubuntu-22.04` | 保留 Ubuntu 22.04 以维持现有 Release 的 glibc 2.35 ABI 基线；仍是官方支持标签 |
| `linux-arm64` | `ubuntu-22.04-arm` | 官方原生 arm64 标签，与 x64 同一 Ubuntu 基线 |
| `macos-x64` | `macos-15-intel` | 替换已过时的 `macos-13`；官方 Intel 标签 |
| `macos-arm64` | `macos-15` | 替换已过时的 `macos-14`；官方 Apple Silicon 标签 |

两份工作流矩阵与文档一致；正式工作流原有四个 job 及 P26gh2 新增的可选手动草稿 job 均绑定受保护 `formal-release` 环境。runner 标签随 GitHub 托管镜像生命周期变化时由主控按官方文档更新，不用交叉编译替代原生 runner。

P26gh4 后：下表 `package-test.yml` 的 GitHub 托管 runner 测试矩阵保持不变；正式 `formal-release.yml` 的 `package-formal` 六目标与 `update-sign` 已改用受控 self-hosted runner（标签与预置要求见第十一节），不再依赖托管 runner 上不存在的证书/钥匙串/更新私钥文件。

### 工具安装与前置检查（避免长构建后才卡住）

- **Linux**：在 `cargo xtask package` 前安装并预检：
  - 构建依赖：`build-essential`、`pkg-config`、`clang`、`libclang-dev`、`libxkbcommon-dev`、`libxkbcommon-x11-dev`、`libxcb1-dev`、`libxcb-xkb-dev`、`libxcb-render0-dev`、`libxcb-shape0-dev`、`libxcb-xfixes0-dev`、`libxcb-randr0-dev`、`libxcb-shm0-dev`、`libxcb-util0-dev`、`libx11-dev`、`libx11-xcb-dev`、`libwayland-dev`、`libgl1-mesa-dev`、`libegl1-mesa-dev`、`libfontconfig1-dev`、`libfreetype-dev`、`libasound2-dev`、`libzstd-dev`（含 P23/WSL 构建与打包验证所需系统库/工具）；
  - 打包与 P24g3/WSL 验证所需工具：`binutils`、`dpkg-dev`、`desktop-file-utils`、`file`、`python3`、`xvfb`、`openbox`、`x11-utils`、`x11-xserver-utils`、`curl`、`ca-certificates`；
  - 逐项检查 `readelf ldd sha256sum dpkg-deb dpkg-shlibdeps desktop-file-validate timeout ...`、`dpkg-deb --help` 支持 `--root-owner-group`、`desktop-file-validate packaging/linux/runba.desktop`、七个 `packaging/linux/icons/runba-*.png` 非空；正式工作流只预检 DEB 所需工具，不获取 appimagetool。仅 `package-test`/本地测试保留并用固定摘要 `fetch-appimagetool.sh` 校验/下载 `/var/tmp/runba-p24g-tools`。
- **Windows**：预检 Inno Setup 6 `ISCC.exe`（官方路径/PATH，缺失才 `choco install innosetup`，安装后复检；正式 job 额外预检受控执行器签名工具与公开证书指纹/证书存储，缺失在构建前一并失败）。正式模式 `package.ps1 -ReleaseMode formal-release` 只生成 `setup.exe`、清单与 `SHA256SUMS.txt`；仅 local-test 生成含 0 字节 `Runba.portable` 的便携 ZIP（不提供 `Runba.cmd`）。
- **macOS**：预检 `xcode-select -p`、`lipo`/`otool`/`plutil`/`codesign`/`hdiutil`/`ditto`/`sips`/`iconutil`/`shasum` 等工具与 `packaging/linux/icons/runba-*.png` 图标源非空，确保 `packaging/macos/package.sh` 在构建前就具备图标派生（`sips`/`iconutil` → `AppIcon.icns`）、架构检查与 DMG 打包条件；图标源由主仓 checkout 原样提供，不在 macOS 目录复制第二份。

## 二、`cargo xtask package` 发行入口 v1（P24x2）

```text
cargo xtask package [--formal-release] [--build-only] [--prebuilt <目录>] [--verify-prebuilt <目录>]
```

- 默认本地/CI 测试模式；检测到任何正式环境变量（含 `RUNBA_FORMAL_RELEASE_AUTHORIZATION`、P24k2 `RUNBA_MARKET_*` 三项、P24u `RUNBA_UPDATE_*`、`RUNBA_UPDATE_PRIVATE_KEY_PATH`、Windows 签名/时间戳、macOS 正式变量）时退出 2 拒绝，防止测试包夹带正式站点公钥或签名配置。
- 受控三件构建固定为 `cargo build --release --locked --target-dir <repo>/target -p runba-desktop -p runba-plugin-host -p runba-script-runtime --bins`，移除 `CARGO_BUILD_TARGET`；一次构建同源产出 `runba`、`runba-script-worker`、`runba-plugin-host`，校验同目录、非符号链接、PE32+/ELF64/单架构 Mach-O 与目标架构、主程序 `runba --version` 严格匹配 `crates/desktop/Cargo.toml` 的纯数字 `X.Y.Z` 版本。正式构建期环境按原样传给 Cargo（供 P24k2 市场与 P24u 更新 `option_env!` 读取），不写入或打印私钥。
- `--build-only`：只完成受控三件构建与架构/版本核对，不调用平台打包脚本；用于 Windows 受控执行器“先签三件 exe、再打包”的交接。
- `--prebuilt <目录>`：跳过 Cargo，核对同目录预构建三件后调用平台打包（Windows 正式模式把它打进 setup 安装包，不再打便携 ZIP；local-test 仍含便携 ZIP）；`--verify-prebuilt <目录>` 只核对不打包；均拒绝 `target/soak`/`target/debug`。
- 平台接口仍为 `packaging/windows/package.ps1`（`pwsh -NoProfile -File` 命名参数，正式模式 `-ReleaseMode formal-release`）、`packaging/linux/package.sh` 与 `packaging/macos/package.sh`（`bash` 位置参数，Linux 正式模式第五个参数为 `formal-release`），输出 `dist/{windows,linux,macos}-{x64,arm64}`。正式模式回读固定安装版产物与校验文件（Windows `setup.exe`/清单/`SHA256SUMS.txt`，Linux DEB/`.deb.sha256`/`SHA256SUMS`，macOS DMG/`.dmg.sha256`/清单），并拒绝残留 portable ZIP、AppImage 或单独 app ZIP；local-test 仍回读便携 ZIP 与 Linux 两份 `.sha256`，递归拒绝 `.runba`/`plugins`。
- 正式模式 `--formal-release`：
  - 统一要求独立授权 `RUNBA_FORMAL_RELEASE_AUTHORIZATION`、P24k2 三项 `RUNBA_MARKET_URL` + `RUNBA_MARKET_PUBLIC_KEY` + `RUNBA_MARKET_PUBLIC_KEY_SHA256`（HTTPS 公网域名/地址、无凭据/查询/片段、Minisign 42 字节公钥与派生 key id、指纹逐字一致、拒绝 `packaging/test-key-fingerprints.txt` 中全部公开测试材料）和 P24u 三项 `RUNBA_UPDATE_URL` + `RUNBA_UPDATE_PUBLIC_KEY` + `RUNBA_UPDATE_PUBLIC_KEY_SHA256`（更新公钥指纹固定为原始 32 字节 Ed25519 公钥的 SHA-256，格式错误或不匹配失败关闭）；公网主机校验与 P24u2 同口径：拒绝单标签域名、测试/保留域、CGNAT/文档/基准/保留 IPv4、IPv6 回环/ULA/链路本地/站点本地/组播，以及 IPv4 映射/兼容（含公网映射如 `::ffff:8.8.8.8`）、NAT64 `64:ff9b::/96`、6to4 内嵌私网等形态。
  - Windows 额外要求 `RUNBA_WINDOWS_SIGN_SUBJECT`、`RUNBA_WINDOWS_SIGN_THUMBPRINT`（40–64 位偶数十六进制）和 `RUNBA_WINDOWS_TIMESTAMP_URL`；只做预检与构建/打包，签名由受控执行器完成。
  - macOS 额外要求 `RUNBA_MACOS_RELEASE=1`、Developer ID Application 身份与公证 profile 或 API 三件套之一（只检查公开配置与密钥文件路径存在，不读内容）。
  - Linux 正式预检不再无条件返回平台缺口：只构建/打包安装版 DEB 与校验文件（不要求或生成 AppImage）；Linux 的可验证签名分发由后续受控更新清单签名交接与 `release-check.mjs` 验签闭环完成。
- 独立 `--build-only` 仍要求正式预检配置；平台/架构不在六目标或缺少对应平台打包脚本时明确非零并说明未执行。`cargo xtask --help` / `package --help` 同步更新。

## 三、可执行正式签名交接（仅在受控执行器可用，不引入私钥）

### 1. Windows：三件先签 → 打包 → 安装器再签 → 重算校验 → 门禁封存 → 独立证据

新增 `packaging/release/windows-sign.ps1`、`windows-refresh-hashes.ps1`、`windows-evidence.ps1`，由正式工作流 Windows 受控执行器按序执行：

1. `cargo xtask package --formal-release --build-only` 构建三件 Release。
2. `windows-sign.ps1` 对三件 exe 调用受控执行器提供的 `signtool.exe` 兼容工具（`RUNBA_WINDOWS_SIGN_TOOL` 或 PATH/Windows Kits；仅用公开证书指纹 `/sha1 <thumbprint>` 选择受控证书存储/HSM 中的证书，显式 `/tr <RUNBA_WINDOWS_TIMESTAMP_URL>`、`/fd SHA256`、`/td SHA256`，可选 `/sm` 对应受控机存储）；脚本要求 `RUNBA_FORMAL_RELEASE_AUTHORIZATION`，不接收 PFX/密码/私钥内容或路径，签名后重新 `Get-AuthenticodeSignature` 校验 `Valid`、签名者主题/指纹与时间戳。
3. `cargo xtask package --formal-release --prebuilt target/release` 用已签三件生成正式安装版 `setup.exe`、清单与只列 setup 的 `SHA256SUMS.txt`（正式模式不生成便携 ZIP；manifest 记录已签三件哈希）。
4. `windows-sign.ps1` 对 `Runba-<版本>-windows-<架构>-setup.exe` 再签。
5. `windows-refresh-hashes.ps1` 只重算签名后 setup 的大小/SHA-256 写回清单与 `SHA256SUMS.txt`（正式安装版清单不含 `portableZip` 时只写 setup 单项并拒绝目录残留便携 ZIP；local-test 清单仍刷新 setup+便携 ZIP 两项。不改任何二进制；P24w3 `signing-gate.ps1` 同时接受未刷新签名前哈希与已刷新签名后哈希两种合法过渡）。
6. `packaging/windows/signing-gate.ps1 -ArtifactsDir <dist> -PayloadDir target/release -ExpectedSubject <主题> -ExpectedThumbprint <指纹> -SealAfterExternalSigning`（P24w3）：独立复核 setup + 三件载荷 Authenticode `Valid`、时间戳、签名者主题/指纹与载荷/清单哈希；正式清单不含 `portableZip` 时只核对单行 `SHA256SUMS.txt` 并拒绝残留便携 ZIP，随后事务式封存签名后 setup 哈希与签名字段到 manifest/`SHA256SUMS.txt`；local-test 清单保留 `portableZip` 时仍核对 ZIP 深层六条目/内部校验和/内容与载荷一致。默认正式校验只接受已封存状态并幂等复核，`signing.testFixture=true` 的隔离模拟清单不得进入正式发行。
7. `windows-evidence.ps1` 再读实际文件生成 `windows-authenticode.json` 独立证据：重新调用 `Get-AuthenticodeSignature` 核对 setup 与三件载荷的真实 `status=Valid`、签名者主题/指纹、时间戳主题/指纹；核对只列 setup 的 `SHA256SUMS.txt`、manifest setup 哈希/大小与三件载荷哈希，拒绝含 `portableZip` 的清单或目录残留便携 ZIP、`.runba`/插件载荷及 `signing.testFixture=true`；证据声明 `installerOnly=true` 并包含文件摘要与签名元数据，不写绝对用户路径。
8. `release-check.mjs artifacts --platform windows --mode formal --windows-evidence <JSON>` 要求独立证据文件存在且与当前 setup/manifest/签名者配置逐项匹配（正式产物目录不得含便携 ZIP 或 portableZip 清单字段）；**仅有 manifest `signing.performed/verified=true` 或 `authenticodeStatus=Valid` 布尔字段会被拒绝**。

受控执行器前提：Windows runner 必须由发布负责人在受保护环境/受控机器上预置证书（证书存储/HSM）与 `signtool.exe` 兼容工具及显式时间戳 URL；仓库/工作流不包含私钥、PFX、密码或证书文件，不导入证书。GitHub 托管 runner 未预置这些材料时会在构建前预检失败关闭，需使用受控自托管执行器/合规签名服务；本轮未执行真实签名。

### 2. macOS：正式签名/公证 + 挂载 DMG 独立证据

- `packaging/macos/package.sh` 仍由 macOS 维护者维护；正式模式设置 `RUNBA_MACOS_RELEASE=1` 等环境后真实执行 Developer ID 签名、两次公证（app 与 DMG）、staple、`codesign`/`spctl`/`hdiutil verify`，失败不产出正式文件。正式输出仍只有 DMG、`.dmg.sha256` 与 manifest；公证用 `Runba.app.zip` 仅存在于隐藏暂存目录，不作为独立 app 压缩包发布。
- 新增 `packaging/release/macos-evidence.mjs`（仅 Darwin 可运行，非 macOS 直接失败不伪造）：只读挂载 DMG 到系统临时挂载点，校验 DMG/.dmg.sha256/manifest 哈希与大小；`plutil -lint` 并核对 `CFBundleShortVersionString=<版本>`、`CFBundleIconFile=AppIcon`；检查 `Contents/Resources` 仅 `AppIcon.icns` 且非空、文件头 `icns`、`Contents/MacOS` 恰好三件无插件/符号链接；执行 `codesign --verify --deep --strict`（app 与三件二进制）、解析 `codesign -dv --verbose=4` 的 Developer ID Application 权威、`TeamIdentifier`、`CDHash`、app hardened runtime；执行 `xcrun stapler validate`（app 与 DMG）、`spctl --assess`（app execute 与 DMG open）；把实际观测值、DMG/manifest/图标提取信息写入 `macos-notarization.json`，并在 finally 卸载 DMG、清理临时挂载点。
- `release-check.mjs artifacts --platform macos --mode formal --macos-evidence <JSON>` 校验证据与当前 DMG/manifest 哈希、权威、TeamIdentifier、CDHash、AppIcon.icns、三件二进制、stapler/spctl 结果一致；**仅有 manifest `formalRelease=true` 等布尔/字符串标记会被拒绝**。工作流 checkout 已包含 `packaging/linux/icons/runba-*.png`，并在构建前预检 `sips`/`iconutil` 等工具与图标源。

### 3. Linux：外部签名更新清单校验与可验证签名分发（不再无条件失败）

- `cargo xtask package --formal-release` 在 Linux 只构建/打包正式安装版 DEB、`.deb.sha256` 与 `SHA256SUMS`（不要求、不生成 AppImage 或其校验文件；旧本地测试产物若残留会失败关闭）。local-test 仍生成 AppImage+DEB 五件，排除 `plugins`/`.runba`。
- 正式 Linux 分发通过 P24u 更新清单契约获得可验证签名：新增强制交接子命令 `release-check.mjs update-sign` 仅在受控执行器运行，要求独立授权、P24k2 市场三项、P24u 更新三项（`RUNBA_UPDATE_URL`、`RUNBA_UPDATE_PUBLIC_KEY`、`RUNBA_UPDATE_PUBLIC_KEY_SHA256`）以及 `RUNBA_UPDATE_PRIVATE_KEY_PATH`（受控执行器预置私钥的**路径**；脚本只检查路径是普通非符号链接文件，不读取/打印私钥内容，不把路径传给日志）；它按六个目标发现正式主制品（Windows setup.exe、macOS DMG、Linux DEB），调用 `packaging/update/generate.mjs` 生成 `update-manifest.json` 与 `update-manifest.json.minisig`（P24u 的 `runba-update manifest sequence=<n>` 四行 Minisign 兼容 Ed25519 双签名、序号与六目标扩展名/公网 HTTPS 约束，生成期核对 `RUNBA_UPDATE_PUBLIC_KEY_SHA256`），随后立即用 `RUNBA_UPDATE_PUBLIC_KEY`、`RUNBA_UPDATE_PUBLIC_KEY_SHA256`、`RUNBA_UPDATE_URL`、版本、序号与制品摘要重新验签/核对，失败不产出可用交接。
- `release-check.mjs update-verify` 独立用公钥与 `RUNBA_UPDATE_PUBLIC_KEY_SHA256` 复核签名更新清单（`verifyManifestMaterial` 固定指纹，拒绝共享清单中全部公开测试材料、篡改、URL 与受保护基础地址不一致、版本/序号回退、制品摘要/大小不符），可同时核对平坦制品目录。
- `release-check.mjs artifacts --platform linux --mode formal --update-manifest-dir <目录>` 不再无条件失败：它回读 DEB、`.deb.sha256` 与 `SHA256SUMS`，并用 `packaging/update/manifest-v1.mjs` 的真实 Ed25519 验签核对更新清单中 `linux-<arch>` 的 URL/文件名/大小/SHA-256 与当前 DEB 一致，同时拒绝目录出现 AppImage 或 `.AppImage.sha256`；更新清单与生成器只接受 Linux `.deb` 扩展名。缺签名清单、签名错误、URL 错误、摘要/大小不符或测试公钥一律失败。工作流正式包阶段 Linux 仅构建/打包上传，随后 `update-sign` job 在受控执行器生成签名清单，`attest` job 再对六个目标统一复核 Linux 分发。
- 认证与打包步骤不包含私钥内容、不联网发布或上传 Release；仅在第九节显式选择的手动草稿交接中才用内置 `GITHUB_TOKEN` 创建不公开草稿。更新清单/产物的正式站点上传仍需发布负责人在独立授权后人工完成，`RUNBA_UPDATE_PRIVATE_KEY_PATH` 必须在受控执行器上预置（受控 runner 必须预置该文件，否则失败关闭；正式 workflow 的 `update-sign` 已使用受控 self-hosted runner）。

## 四、P24u 更新清单 / P24k2 三项市场配置与正式/本地测试分离

- **P24k2 市场三项**：正式构建与 `preflight --mode formal` 要求 `RUNBA_MARKET_URL`、`RUNBA_MARKET_PUBLIC_KEY`、`RUNBA_MARKET_PUBLIC_KEY_SHA256` 同时存在；校验 HTTPS 公网地址、Minisign 42 字节公钥与派生 key id、SHA-256 指纹逐字匹配并拒绝 `packaging/test-key-fingerprints.txt` 中全部 26 条公开测试材料。任一缺失/部分/非法即失败。
- **P24u2 更新三项**：`RUNBA_UPDATE_URL`、`RUNBA_UPDATE_PUBLIC_KEY`、`RUNBA_UPDATE_PUBLIC_KEY_SHA256` 必须同时存在；地址公网 HTTPS、公钥合法且非公开测试材料、`RUNBA_UPDATE_PUBLIC_KEY_SHA256` 为原始 32 字节 Ed25519 公钥的 64 位 SHA-256 且与公钥派生值一致。正式构建通过 `cargo xtask package` 原样传入编译期环境（供桌面 `UpdateSource::from_build()` 的三个 `option_env!` 消费），`update-sign`/`update-verify`/`attest` 按 `packaging/update/manifest-v1.mjs` 同一契约验证清单签名、独立指纹、序号、版本、URL、平台扩展名与制品摘要；xtask 与 release-check 直接共用 `packaging/test-key-fingerprints.txt`（release-check 经 `manifest-v1.mjs` 导出加载），不再保留硬编码 8 指纹副本。主程序更新消费、构建期常量/重跑与更新签名生成由 P24u 收尾，本任务未修改其文件。
- **正式/测试隔离**：
  - `package-test.yml` 仅测试模式、不映射任何 secrets/正式变量；`cargo xtask package` 默认模式与 `release-check.mjs preflight --mode test` 遇到任一正式变量（含更新私钥路径、Windows 时间戳/签名变量、macOS 正式变量）都会拒绝；产物回读以 `--mode test` 严格校验未签名/adhoc/local-test 标记，不能混用正式证据。
  - 正式工作流仅 `workflow_dispatch` 且 `confirm_formal_release == true` 运行，绑定受保护 `formal-release` 环境（管理员须配置 required reviewers/分支限制），`preflight`、`package-formal`、`update-sign`、`attest` 全部权限 `contents: read`；`RUNBA_FORMAL_RELEASE_AUTHORIZATION` 与正式市场/更新配置只从该环境注入，仓库没有内置任何真实或编造的站点、公钥或私钥。`attest` 输出本地认证报告 artifact，默认流程没有推送/发布/上传 Release job；末尾可选手动草稿 job 默认关闭且只创建未公开 draft，见第九节。正式 `package-formal` 与 `update-sign` 在受控 self-hosted runner 执行，见第十一节。
- **可信证据不是布尔标记**：Windows/macOS 正式模式必须提供受控执行器新生成的独立证据（实际工具输出、文件摘要、签名者/时间戳/CDHash/图标信息），Linux 必须提供真实 Ed25519 验签通过的 P24u 更新清单；`release-check.mjs` 负测确认仅把 manifest 布尔/状态字段改为已签会被拒绝，且拒绝 `signing.testFixture=true` 的测试夹具清单。

## 五、`packaging/release/` 脚本与单元/负测

| 文件 | 用途 |
|---|---|
| `release-check.mjs` | Node 24 纯标准库跨平台检查：`version`、`preflight`、`artifacts`（含正式独立证据、Linux P24u 签名清单）、`update-sign`、`update-verify`、`bundle`、`attest`；只读环境/文件，不访问网络、不读取/打印私钥、不发布 |
| `windows-sign.ps1` | 受控执行器外部签名交接（signtool 兼容工具 + 公开证书指纹 + 显式时间戳 URL；不使用 PFX/私钥参数；签名后 Authenticode 自检） |
| `windows-refresh-hashes.ps1` | 仅在安装器外部签名后重算并写回 setup 大小/SHA-256 到清单与 `SHA256SUMS.txt`，配合 `signing-gate.ps1 -SealAfterExternalSigning`；正式清单仅安装版时拒绝残留便携 ZIP，local-test 清单保留双项刷新 |
| `windows-evidence.ps1` | 独立只读 Authenticode 证据（setup/三件载荷真实 Valid、主题/指纹、时间戳、哈希；正式仅安装版声明 `installerOnly=true` 并拒绝 portableZip/残留便携 ZIP/插件） |
| `macos-evidence.mjs` | Darwin 实机只读挂载 DMG 的 codesign/stapler/spctl/Info.plist/AppIcon.icns 独立证据 |
| `test/release-check.test.mjs` | 系统临时目录合成夹具 + 临时测试密钥负测（不读取真实密钥/产物） |

## 六、开发套件与真实第三方许可清单指引

- 开发套件不由 `cargo xtask package` 或平台安装包预装，须单独执行 `node packaging/developer/package.mjs`，产出 `dist/developer/runba-developer-kit-1.0.0.zip`、`runba-offline-test-market-1.0.0.zip`、`MANIFEST.json`、`verification.json`、`SHA256SUMS`；详见 [P24-developer](P24-developer.md)。离线测试市场是公开测试密钥/测试域名的 `official: false` 快照，仅用于隔离测试，不能作为正式市场或预装进主包；发布前另行核对 `dist/developer/SHA256SUMS` 并单独交付。
- [P01-依赖许可](P01-依赖许可.md) 是历史元数据摘要，**不是完整正式许可清单或法律意见**；项目级许可证尚未声明。正式发行前须按实际锁定依赖重新生成并人工核对：`cargo metadata --format-version 1 --locked` 导出各包 `name/version/license/license_file/repository`，按 `cargo tree --locked --target <目标三元组>` 过滤六目标实际构建树；Node/SDK 按实际 `package.json` 与锁文件核对；归档实际 `LICENSE`/`NOTICE` 原文和来源，核对双许可选择、`MPL-2.0`、`LLVM-exception`、未声明许可本地/生成物等义务。示例命令（本轮未执行全量）：

```powershell
cargo metadata --format-version 1 --locked |
  ConvertFrom-Json |
  Select-Object -ExpandProperty packages |
  Select-Object name, version, license, license_file, repository
```

不得凭空填写许可、站点、作者或第三方项目名称；无法确认的依赖/资产列为阻塞，由主控在 P25/P26 完成真实许可审核与项目许可决策后再发布。

## 七、本轮实际验证命令与证据

环境：Windows 11 x64、PowerShell 7、项目 Rust 1.100.0、Node v24.18.0。未联网下载/上传任何产物，仅只读访问官方 GitHub runner 文档核对标签；未运行 Cargo 构建/打包，未访问用户凭据、用户数据、其他仓或 `target/soak`；xtask 单元用独立 `rustc --test` 输出到系统临时目录，`Cargo.lock` 未被本轮命令写入。

| 命令 | 结果 |
|---|---|
| `rustfmt --edition 2024 --check crates/xtask/src/main.rs crates/xtask/src/package.rs` | 退出 0 |
| `cargo clippy --locked --offline -p xtask --all-targets -- -D warnings`（Windows 11 x64） | 退出 0；已消除 P23l5 报告的 4 项 xtask clippy（`manual_is_multiple_of`×2、`chunks_exact_to_as_chunks`×2） |
| 独立 WSL/tmp 最小 Cargo.toml 复制 xtask 源与共享指纹文件后 `cargo clippy --offline --all-targets -- -D warnings`（Linux，无仓库 target/lock 写入，临时目录已清理） | 退出 0，Windows 与 Linux 适配通过 |
| 独立 `rustc --edition=2024 --test crates/xtask/src/main.rs -o <temp>` 后 `--test-threads=1`（`CARGO_MANIFEST_DIR=crates/xtask`） | 退出 0，**27 passed / 0 failed**（含新增共享测试指纹拒绝/更新指纹固定/IPv6 映射私网拒绝/原 P24x 测试） |
| `node --check packaging/release/release-check.mjs`、`macos-evidence.mjs`、`test/release-check.test.mjs` | 均退出 0 |
| `node --test packaging/release/test/release-check.test.mjs` | 退出 0，**8/8 通过**（系统临时目录合成夹具与临时测试密钥；覆盖 P24k2 三项配置/P24u 三项更新配置与指纹固定/测试隔离、共用测试材料拒绝、IPv4/IPv6 私网与映射地址拒绝、Linux P24u 签名更新清单正反例与篡改、Windows `Runba.portable` 空标记/ZIP/无 `Runba.cmd`/正式独立证据、macOS 正式证据/图标/篡改、`update-sign`/`update-verify` 指纹校验、六目标 `attest` 正反例、bundle） |
| PowerShell 7 语法解析 `packaging/release/windows-sign.ps1`、`windows-evidence.ps1`、`windows-refresh-hashes.ps1`、`packaging/windows/package.ps1`、`signing-gate.ps1` | 均 `syntax-ok` |
| `pwsh -NoProfile -File packaging/windows/test-signing-gate.ps1`（P24w3 隔离夹具） | **15/15 通过，exit 0**；含 `positive_p24x2_refresh_then_seal` 验证现有 refresh 步骤与 P24w3 封存兼容，临时目录清理，不接触真实密钥/证书 |
| `node --test packaging/update/tests/update.test.mjs`（P24u2 契约回归，只读运行） | **6/6 通过**；确认共用 `packaging/test-key-fingerprints.txt` 与更新清单契约未被本轮改动破坏 |
| 隔离负测：无授权运行 `windows-sign.ps1`；缺失目录运行 `windows-refresh-hashes.ps1`、`windows-evidence.ps1`；Windows 上运行 `macos-evidence.mjs` | 均退出 1 并在接触签名工具/系统前给出明确原因，临时目录清理 |
| Python `yaml.safe_load` 解析两份 workflow 并核对矩阵/环境/发布 token | 均通过；测试/正式矩阵各 6 项且完全一致（`windows-2025`、`windows-11-arm`、`ubuntu-22.04`、`ubuntu-22.04-arm`、`macos-15-intel`、`macos-15`）；正式 4 个 job 均绑定 `formal-release`；全部权限 `contents: read`；无 `git push`/`gh release`/`npm publish`/`twine upload`/`cargo publish` 等发布命令（P24x2 当时状态；P26gh2 可选手动草稿 job 见第九节） |
| WSL `bash -n` 检查 `packaging/linux/package.sh`、`fetch-appimagetool.sh`、`publish-release.sh`、`packaging/macos/package.sh`、`packaging/macos/tests/negative_tests.sh` | 均 `bash-syntax-ok`（仅语法，未执行；WSL localhost 代理提示不影响退出 0） |
| `git diff --check -- crates/xtask packaging/release .github/workflows docs/P24-release.md`、`git status --short -- ...` | 退出 0；仅允许路径变更；本轮未重编 Release、未运行写锁构建或写入 `Cargo.lock`（仅运行 `--locked --offline` 的 xtask clippy/单元）；最终读取 `Cargo.lock` SHA-256 为 `765C1428FCCEA9A72FA439D555D77EA1117A4AA22658CBD6FEA6BB85C2BAB4CC`（工作树受并行任务影响，非本轮命令写入）；无临时测试目录残留 |

## 八、真实限度与阻塞

1. **未实打/未重构建/未运行 CI**：以上仅 xtask 单元、脚本语法、YAML 解析与合成夹具/临时测试密钥负测；没有运行 Windows/Linux/macOS 真实打包、受控签名/公证或 GitHub Actions。主控最终重跑需在干净环境确认，不能用本轮单元/负测替代真实发行验收。
2. **受控执行器未配置/未验证**：
   - Windows 正式交接需要受控 runner 预置代码签名证书（证书存储/HSM）与 signtool 兼容工具、显式时间戳服务 URL；本轮未运行 `windows-sign.ps1`/`windows-refresh-hashes.ps1`/`windows-evidence.ps1` 的真实签名路径，仅语法与缺失前置负测；受控 self-hosted runner 必须预置这些证书/工具/时间戳；未预置时在构建前失败关闭，正式工作流不再使用缺少这些材料的 GitHub 托管 runner。真实签名、时间戳、signing-gate 封存顺序与正式仅安装版证据仍需主控在受控环境实跑；local-test 便携 ZIP 仍由既有隔离夹具覆盖。
   - macOS 正式 `package.sh` 的 Developer ID/公证、`macos-evidence.mjs` 的挂载/工具输出/AppIcon.icns 检查未在 Darwin 实机执行；只做了 Node 语法与 Windows 非 Darwin 失败守卫负测。runner 需预置证书/钥匙串 profile 或 API 密钥文件路径；`macos-15-intel`/`macos-15` 的 Xcode 工具与 app 签名仍待实机验证。
   - Linux `update-sign` 依赖受控执行器预置 `RUNBA_UPDATE_PRIVATE_KEY_PATH`（仓库只有路径变量，无私钥）与 P24u 的 `packaging/update/generate.mjs`；本轮只在系统临时目录用临时测试密钥验证生成/验签/篡改路径，未生成真实正式更新清单、未接触正式私钥、未上传更新站点；受控 self-hosted runner 必须预置该私钥文件路径，否则 fail closed；正式工作流 `update-sign` 已改到受控 runner。P24u 文件（`packaging/update/*`、桌面更新模块）当前在工作树中为并行任务产物，主控提交/最终集成前需保持与水合约定一致。
3. **正式配置未提供**：仓库没有正式市场/更新站点 URL、公钥或指纹；未编造任何站点、许可或密钥。正式 workflow 在受保护 `formal-release` 环境配置正确变量/秘密前无法通过预检，这属于有意失败关闭。
4. **runner/工具未实跑**：官方 runner 标签可能随文档更新；`windows-11-arm` 上 Inno Setup 6/choco、`ubuntu-22.04-arm` 上 apt 包（正式只构建 DEB，不再下载 AppImage 工具；`package-test` 的 arm64 AppImage 工具下载仍属测试路径）、macOS runner 签名凭据、受控 Windows 证书存储、`update-sign` 受控 runner 均未实际运行；P26gh4 的受控 self-hosted runner 标签、预置证书/公证/私钥文件与工作流也未配置或实际执行。Linux 保持 Ubuntu 22.04 以匹配 glibc 2.35 基线；若官方退役该标签需同步调整基线并重打验证。
5. **范围外同步缺口**：`crates/plugin-center/src/production_config.rs`（及 `build.rs` 传给它的校验）仍保留旧硬编码 8 指纹与较宽的 IPv6 检查，不在本轮允许写入范围；正式发行流水线由 xtask `--formal-release` 与 `release-check.mjs preflight/artifacts/attest` 先按共用清单和严格私网/映射规则失败关闭，但单独 `cargo build`/编译插件中心的生产信任仍需主控安排同步到 `packaging/test-key-fingerprints.txt`、三项市场配置与 P24u2 严格 URL 口径。
6. **预构建模式/证据边界**：`--prebuilt`/`--verify-prebuilt` 仍只证明同目录三件格式/架构与主程序版本，不能证明来自同一次编译；默认受控构建才由单次 Cargo 调用保证同源。Windows/macOS 独立证据与 Linux 更新清单签名提供了比 manifest 布尔字段更强的可审计绑定，但真实密码学/工具验证仍需在对应平台执行 `windows-sign.ps1`/`signing-gate.ps1`/`macos-evidence.mjs`/`update-sign` 后由主控验收。
7. **开发套件与许可**：本轮未重打 `dist/developer`，未生成完整第三方许可原文归档，也未替项目声明许可证；发布前按第六节单独执行并人工审核。

## 九、P26gh2 手动 GitHub Releases 草稿交接（默认关闭）

按 P26gh 只读比较，参考相邻 Kerminal 的 GitHub Releases 分工，在 `formal-release.yml` 末尾新增可选的 `release-draft` job；默认保持关闭，不创建 tag、不配置任何新密钥、不实际发布。

### 入口与默认关闭

- 现有 `workflow_dispatch` 新增输入：`create_github_release_draft`（boolean，默认 `false`）、`release_tag`（string，仅显式勾选时要求）。`release-draft` 仅在 `workflow_dispatch`、`confirm_formal_release == true` 且 `create_github_release_draft == true` 时运行，并绑定受保护 `formal-release` 环境；未勾选时不会运行任何 gh 命令或上传步骤。
- job 依赖 `attest`，只在六目标正式签名/公证/更新清单认证通过后执行；`needs: attest` 失败即跳过。job 权限最小化为 `actions: read`、`contents: write`，工作流顶层及其余 job 仍为 `contents: read`；只有创建/回读草稿的 gh 步骤注入内置 `secrets.GITHUB_TOKEN`，不新增或读取签名私钥。
- `release_tag` 必须严格等于 `v<桌面 Cargo.toml 版本>`（当前 `1.0.0` 对应 `v1.0.0`）；workflow 校验 `git rev-parse HEAD == GITHUB_SHA`、标签存在且 `${release_tag}^{commit}` 等于 `GITHUB_SHA`，要求发布前人工先创建并推送该标签，workflow 不创建 tag、分支或提交。

### 资产整理、草稿创建与回读

- `release-check.mjs draft-prepare`：只读校验 `runba-formal-attestation` 的正式模式、授权标记、六目标签名/公证模式与摘要，将认证报告与实际 `staging/dist` 文件、`staging/release-update/update-manifest.json(.minisig)` 逐项核对；任一篡改、缺件或非正式证据失败关闭且不写出目标目录。随后把六目标产物、独立证据、更新清单和认证报告展平为唯一命名的 `release-draft/assets/`，并生成 `SHA256SUMS.txt`、`release-draft.json` 与 `release-notes.md`；不访问网络。
- 发布前先 `gh release view "$RELEASE_TAG"` 检查：一旦该 tag 已有 Release（无论公开还是草稿）立即报错退出，禁止覆盖、替换或向已有 Release 追加上传资产；`gh release create` 固定带 `--verify-tag --draft`，不带 `--prerelease`、`--draft=false` 或 `gh release edit/upload`，因此创建结果只能是未公开草稿。
- 上传后执行 `gh release view --json tagName,isDraft,isPrerelease,assets` 与 `gh release download` 回读到独立目录，再由 `release-check.mjs draft-verify` 核对：`isDraft` 必须为 `true`、`tagName` 一致、GitHub 返回的资产名与大小集合与暂存完全一致、每个回读文件与暂存字节/摘要一致、`SHA256SUMS.txt` 条目完整。失败时 job 失败，已创建对象仍保持草稿、不公开；不自动删除或覆盖。
- 本仓库不自动将草稿改为公开：人工复核安装、升级与证据后再在 GitHub 界面或受控发布流程处理。`release-check.mjs draft-prepare/draft-verify` 均不访问网络、不运行 `gh`、不读取或打印任何密钥。

### 以后正式发布时才配置的内容

- 现在不需要配置任何新 secret、环境、runner、tag、Release 或密钥；本轮也未运行 GitHub Actions、`gh` 或真实发布。
- 真正使用该草稿交接前，需要由发布负责人准备：① 仓库启用 Actions 允许内置 `GITHUB_TOKEN` 具备 `contents: write`（或等价的最小授权策略），不需要自定义 PAT；② 在受保护 `formal-release` 环境按既有流程配置 `RUNBA_FORMAL_RELEASE_AUTHORIZATION`、市场/更新 URL 与公钥/指纹、受控签名/公证所需的 Windows/macOS 凭据或受控 runner、`RUNBA_UPDATE_PRIVATE_KEY_PATH` 等正式参数（详见第三节、第四节与第八节）；③ 人工创建并推送与版本、提交一致的 `vX.Y.Z` tag；④ 人工核对草稿后再公开。

## 十、P26gh3 正式发行仅安装版（Windows setup.exe / Linux DEB / macOS DMG）

按用户最新决定，生产只交付安装版；该限制落在实际打包、回读校验、清单、更新契约、正式工作流与 GitHub 草稿，而不是在下载页过滤。现有本地测试打包路径保持原样，供 preview 与隔离验证使用。

- **正式产物范围**：Windows 正式 `cargo xtask package --formal-release` 通过 `package.ps1 -ReleaseMode formal-release` 只生成 `Runba-<ver>-windows-<arch>-setup.exe`、同一 manifest 与只列 setup 的 `SHA256SUMS.txt`；不再生成或以 `portableZip` 要求便携 ZIP。Linux 正式通过 `package.sh ... formal-release` 只生成 `Runba-<ver>-linux-<arch>.deb`、`.deb.sha256` 与单行 `SHA256SUMS`，跳过 appimagetool 解析/下载与 AppImage/AppRun 构建，并在发布前拒绝目标目录残留旧 AppImage/其校验文件；`publish-release.sh` 同时支持正式三件与本地测试五件，正式三件不会带走 AppImage。macOS 正式继续只输出 `Runba-<ver>-macos-<arch>.dmg`、`.dmg.sha256` 与 manifest；公证所需 `Runba.app.zip` 只在隐藏暂存目录供 notarytool 提交，不进入输出列表、不上传发布。
- **校验与签名配套**：Windows 保留 `SHA256SUMS.txt`、manifest、`windows-authenticode.json`；`windows-refresh-hashes.ps1`、`signing-gate.ps1` 与 `windows-evidence.ps1` 对正式无 `portableZip` 清单按仅安装版验证并拒绝残留便携 ZIP。local-test 清单保留 `portableZip` 时仍沿用原便携 ZIP/六条目校验与隔离测试夹具。Linux 保留 `.deb.sha256`、`SHA256SUMS` 与 P24u 更新签名清单；macOS 保留 `.dmg.sha256`、manifest 与 `macos-notarization.json` 证据。既有 Authenticode/Developer ID/公证/更新清单签名防护未放宽。
- **更新契约**：更新清单 `TARGETS` 的 Linux 扩展名收紧为仅 `.deb`；`packaging/update/generate.mjs` 移除 `--linux-format appimage` 与 AppImage 自动发现，仍按 Windows setup.exe、macOS DMG、Linux DEB 生成签名更新清单。P26gh3 当时未改桌面端解析；P26gh4 已在第十一节同步收紧为仅 `.exe`/`.dmg`/`.deb`。
- **workflow 与草稿**：`formal-release.yml` 不再在正式 Linux 预检下载 appimagetool，Windows/Linux 正式打包按上述安装版模式执行；`release-check.mjs` 的正式模式按平台只接受安装版集合，并显式拒绝 Windows portable ZIP、Linux AppImage/其校验文件、macOS `.app.zip`；`attest` 的 Linux 允许主制品只保留 DEB；`draft-prepare` 只把安装版、校验/清单/证据、更新清单与认证报告放入 GitHub Release 草稿。本地测试工作流 `package-test.yml` 未改，仍保留便携 ZIP 与 AppImage 验证路径。
- **本轮离线验证与缺口**：仅在 Windows 11、PowerShell 7、Node 24 执行脚本语法/解析与系统临时目录合成夹具测试（`node --test packaging/release/test/release-check.test.mjs` 覆盖正式仅安装版接受、残留 portable/AppImage/app ZIP 拒绝、更新清单 DEB 约束与草稿；`test-signing-gate.ps1` 覆盖既有 portable 本地测试夹具与正式仅安装版门禁模拟），未运行真实 Linux/macOS 打包、未重编宿主、未触碰 `dist`、真实数据、凭据或远程；DEB 正式脚本真实执行与 AppImage 测试路径仍由对应平台后续验收。

## 十一、P26gh4 受控 runner 与更新/交接格式统一

按 P26gh-r 复核结论，闭合正式发行受控执行器与更新信任契约两项阻断；本轮仅修改与离线验证，没有真正执行正式 workflow、没有取用凭据或上传/发布。

- **受控 runner 闭环**：`formal-release.yml` 的 `package-formal` 六目标全部改为受控 self-hosted runner，标签固定为 `self-hosted`、`windows|linux|macos`、`x64|arm64` 与 `runba-formal-release`；`update-sign` 改为受控 self-hosted runner，标签为 `self-hosted`、`linux`、`x64`、`runba-formal-update-sign`。受控 runner 需由发布负责人在受保护环境外预置：Windows 证书存储/HSM 中的代码签名证书、`signtool.exe` 或 `RUNBA_WINDOWS_SIGN_TOOL`、时间戳 URL 与 Inno Setup 6；macOS Developer ID 证书/钥匙串签名身份、notarytool profile 或 App Store Connect API 密钥文件路径与 entitlements；Linux 构建/打包依赖及 `update-sign` runner 上的更新私钥文件（`RUNBA_UPDATE_PRIVATE_KEY_PATH` 指向的普通文件）。工作流只传路径、身份与公开/受保护环境配置，不下载、不写入、不物化私钥内容，也没有获取凭据步骤。
- **默认关闭与权限**：`formal-release.yml` 仍仅 `workflow_dispatch` 触发，`confirm_formal_release` 与 `create_github_release_draft` 均为默认 `false`；`preflight`、`package-formal`、`update-sign`、`attest` 与 `release-draft` 都要求显式确认并在受保护 `formal-release` 环境审批后运行。`preflight`、`attest`、`release-draft` 不接触预置证书/私钥文件，继续使用 GitHub 托管 Ubuntu runner；所有 job 权限仍为最小化（仅 `release-draft` 申请 `actions: read`、`contents: write`）。
- **安装版格式统一**：生产只接受 Windows `setup.exe`（`.exe`）、macOS `.dmg`、Linux `.deb`。发布侧 `packaging/update/manifest-v1.mjs` 的 `TARGETS` 收紧为 windows `[.exe]`、macos `[.dmg]`、linux `[.deb]`；`packaging/update/generate.mjs` 仍只自动发现 setup.exe/DMG/DEB，显式 `--artifact` 也受同一扩展名表约束。宿主侧 `crates/desktop/src/launcher/update/manifest.rs` 的 `TargetPlatform::allows_file_name` 与 `crates/desktop/src/cli.rs` 的 `handoff_extension_allowed_for_current_os` 同步收紧为同一张表，拒绝 `.msi`、`.pkg`、`.appimage` 等历史格式；清单解析、Node 发布校验与内部交接均补负测。P25search 的既有 cli.rs 改动由主控先行提交（9267dd3），本轮在其上仅修改安装包后缀校验与对应测试。
- **本轮离线验证与限制**：仅运行针对性离线测试：`node --test packaging/release/test/release-check.test.mjs` 10/10、`node --test packaging/update/tests/update.test.mjs` 6/6、`cargo test --locked --offline -p runba-desktop --lib launcher::update::manifest::tests` 10/10，以及 `installer_`/`update_handoff_protocol_round_trips_and_rejects_cli_or_invalid_fields` 针对性过滤测试通过；`rustfmt --check` 与 YAML 解析通过。没有配置或实际执行受控 self-hosted runner、没有运行 `gh`/真实签名/公证/更新签名/打包/上传/发布，没有读取真实凭据或访问远程，未触碰 `dist`、用户数据、真实桌面/系统剪贴板或 `target/soak`。真实受控 runner 预置与正式 workflow 实跑仍需发布负责人后续在受保护环境验收。
