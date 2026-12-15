<!-- @author kongweiguang -->

# P24n2 第三方发行许可补齐与通知生成

2026-12-15 · [实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [P24 发行入口](P24-release.md) · [生成通知索引](../dist/notices/README.md)

续派自 P24n（P03 契约 v1、P24x2 发行入口、P26t2 已交回）。本轮优先把锁定 crate 缺失的上游许可原文按对应 commit/版本补齐，并核对上一轮 63 个默认分支快照；**主仓项目许可证仍未声明，本任务不推断项目/资产/SDK/插件许可证，也不提供法律结论**。

## 一、范围与边界

- 仅写主仓 `packaging/notices/`、`dist/notices/` 与本文件；保留其他人的工作，不改 `Cargo.toml`、`Cargo.lock`、根清单、其他仓、共享文档、`target/` 或 `target/soak/`。
- 未编译或打包宿主、未运行桌面/安装器、未改系统配置、未触碰真实剪贴板/凭据/用户数据、未提权、未全局跟踪、未再委派、未提交/推送/发布。
- 采集阶段只读访问官方公开许可证、GitHub raw/API、GitLab raw 与 SPDX/Apache 官方公开许可文本，不带凭据、不登录；`seahash` 的 GitLab 上游直接与 `http://127.0.0.1:10808` 代理均返回 403。快照与来源 URL/SHA-256/commit 写入 `packaging/notices/upstream/manifest.json`；**生成器 `packaging/notices/generate.mjs` 保持离线**，只读本地缓存、快照、仓库与 dist。
- 生成/落盘校验继续拒绝本机绝对路径与用户标识；脚本源文件与本文按仓库约定保留 `@author`。

## 二、本轮许可原文补齐与快照核对（核心结果）

### 1. 输入与范围

- 当前锁定 `Cargo.lock` SHA-256 `b592fba9f9c1e0f52fe7ef1ba430607858b5ccac0e6d07757df21ff2fd637e2f`（相对 P24n 时由并行任务更新；本轮未改锁）。
- `cargo metadata --format-version 1 --locked --offline` 共 1065 个包；三件 Release（`runba-desktop`、`runba-plugin-host`、`runba-script-runtime`）六目标 `normal,build` 并集仍为 761 个第三方条目（760 个 crates.io 条目 + 1 个本地修改 `gpui-fast-linux`）与 19 个工作区本地包。
- 66 个锁定第三方 crate 的 crate 压缩包未附带 LICENSE/COPYING/NOTICE：其中 65 个含 `.cargo_vcs_info.json` 提交号，`mac@0.1.1` 缺失该文件。本轮全部补齐，**当前 Rust 条目缺许可原文数为 0**。
- 快照格式升级为 `manifest.json` schemaVersion 2：每个 crate 一条记录（crate、仓库、锁定 commit、请求 commit、path_in_vcs、验证方式、来源元数据、逐文件 URL/SHA-256/旧默认分支比对结果）；快照文件按 `packaging/notices/upstream/crates/<name>@<version>/<file>` 保存，官方标准全文保存在 `packaging/notices/upstream/licenses/`。上一轮 19 个按仓库分组的快照目录已替换为 66 个按锁定版本标识的条目（runtime/SDK/Inno 快照保持原样）。

### 2. 上游 commit 核验

| 结果类别 | 数量 | 证据 |
|---|---:|---|
| 锁定 crate commit 原文（`exact-commit`） | 62 | `.cargo_vcs_info.json` 的 commit 从仓库 raw 取回许可文件，逐文件记录 URL 与 SHA-256；生成器落盘时再次核对快照 SHA-256 |
| 锁定 commit 原文 + 官方标准全文补充 | 1 | `zune-inflate@0.2.54`：commit `69502ce83fdfecdd0beefd677e2abb3781b29d98` 取回 `LICENSE.md`（含 `Copyright (c) 2022 zune-image developers` 与 MIT/Apache-2.0 引用）及 `LICENSE-ZLIB`；该 commit 未提供 MIT/Apache 全文，补充官方 SPDX MIT 与 Apache 官方全文 |
| 上游默认分支 head fallback | 1 | `pathfinder_geometry@0.5.1`：锁定 commit `a5e98fac00f433fe2ff4b2135383d82491b8bfc5` 在 GitHub API 返回 422（不可达），仓库无 `pathfinder_geometry` 版本 tag；改取同仓默认分支 head `c1baff34ca00e0fa77d9f5ca015dbbdc0b5268c0`（也是锁定 `pathfinder_simd@0.5.7` 的 commit）的 `LICENSE-MIT`/`LICENSE-APACHE`，与旧默认分支快照 SHA-256 一致（`0621878e…` / `a60eea81…`） |
| 上游 tag README 声明 + 官方标准全文 | 1 | `mac@0.1.1`：无 `.cargo_vcs_info.json`；GitHub tag `0.1.1` 指向 commit `66afc663b68a65633ea165c742b5a9c6734581c2`，仓库无 LICENSE 文件，README 末节声明 `MIT/Apache-2.0, like rust itself`；补充官方 SPDX MIT 与 Apache 官方全文，未伪造版权人 |
| 官方标准全文 fallback | 1 | `seahash@4.1.0`：锁定 `.cargo_vcs_info.json` commit `94b632aeac099031c373599313d5b5f0acbbaec0`；GitLab raw 直接与代理均返回 403，crate `Cargo.toml` 声明 `license=MIT`；使用官方 SPDX MIT 全文，仍未取得上游版权通知 |

- 官方标准文本来源与摘要：SPDX `license-list-data` MIT 文本（`https://raw.githubusercontent.com/spdx/license-list-data/main/text/MIT.txt`，SHA-256 `b05785f9f18e6716bab63424b11454513b9943a222595b70411009202fc592b5`，1,078 B）；Apache 官方 `https://www.apache.org/licenses/LICENSE-2.0.txt`（SHA-256 `cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30`，11,358 B）。
- 默认分支快照复核：上一轮有快照的 63 个条目逐文件与锁定 commit 比对，**40 个一致、23 个不一致**。23 个全部是 `madsmtm/objc2` 条目：旧默认分支快照为 `LICENSE.md`（旧哈希 `e489d07e…`），锁定版本中 0.6.5/0.3.2 等使用已变更的 `LICENSE.md`（`7f976f7e…`），较早的 `objc2@0.5.3`、`objc-sys@0.3.5`、`objc2-app-kit@0.2.2`、`objc2-foundation@0.2.2` 使用 `LICENSE.txt`（`e353f37b…`）；这些条目已全部改为对应锁定 commit 原文并记录在 `upstreamSnapshot`。
- 未发现仍有缺失许可文本的 Rust crate；上一轮缺口 `rust-missing-upstream-license-files` 与 `rust-upstream-snapshot-parity` 已关闭/替换为 `rust-upstream-source-fallbacks`（保留 4 条 fallback/补充说明，不掩盖上游 403、无 LICENSE、commit 不可达及标准文本补充）。

### 3. 其他清单更新

- 唯一许可/版权文本由 435 份增至 **439 份**（新增/替换的精确 commit 原文、MIT/Apache 官方全文等）；`components.json` 记录 `upstreamSnapshot`（仓库、commit、请求 commit、验证方式、文件 URL/SHA-256、旧快照比对）和 `upstreamReview`（63 次比对汇总）。
- 六款官方插件当前实际包（与离线测试市场副本逐字节一致）：`calculator` 115,563 B `4720b420…`；`clipboard` 70,983 B `b399a573…`；`code-helper` 150,204 B `2d177541…`；`json-editor` 74,352 B `43570c68…`；`password` 61,333 B `3b7e0538…`；`qrcode` 107,098 B `c59658c7…`。均 `license: MIT` 声明、无包内 LICENSE/NOTICE，仍列缺口。
- 开发套件 ZIP 287 条目（无 `node_modules`），离线测试市场 ZIP 12 条目（`testOnly=true`、`official=false`）；SDK 5 个包无 license 字段、3 个 npm dev 依赖仅锁文件/快照，不随套件分发。
- 包装资源：字体文件仍为 0；Windows `ChineseSimplified.isl` 无许可/来源声明、Inno Setup 精确编译器版本需发版 runner 复核；Linux AppImage type2-runtime 组件版本/arm64 未闭环；macOS 无本地 DMG；本地 `dist` 现有 `developer`、`linux-x64`、`preview`、`windows-x64`，仍缺 `windows-arm64`、`linux-arm64`、`macos-x64`、`macos-arm64`。

## 三、当前交付物

- `packaging/notices/generate.mjs`：离线生成器；新增上游快照逐文件 SHA-256 校验、逐 crate 来源/commit 元数据输出、fallback 缺口动态生成与旧快照复核摘要。
- `packaging/notices/upstream/manifest.json`：schemaVersion 2；66 个 crate 条目、2 个官方标准许可条目、`previousDefaultBranchReview`、原有 runtime/SDK/打包快照。
- `packaging/notices/upstream/crates/`：按 `<name>@<version>` 保存的锁定 commit 许可原文/补充文本（64 个 crate 目录，77 个文件）；`packaging/notices/upstream/licenses/`：MIT.txt、Apache-2.0.txt。
- `dist/notices/README.md`、`NOTICES.md`、`components.json`、`license-texts/`（439 份）、`SHA256SUMS`（442 行）；`NOTICES.md` 1.5 节列出 66 个快照 crate 的仓库/commit/验证方式/文件/旧快照比对。
- 本文件 `docs/P24-notices.md`。

## 四、剩余缺口（9 项，均已写入生成通知）

1. `project-license-declaration-missing`：主仓无根 LICENSE/NOTICE，工作区 crates、SDK package.json、项目资产/语言文件/打包脚本无许可证声明；不得由本清单反推。
2. `rust-upstream-source-fallbacks`：66 个快照 crate 中 62 个 exact-commit，4 个 fallback/补充：`zune-inflate` 官方标准全文补充、`pathfinder_geometry` 锁定 commit 422 不可达采用默认分支 head、`mac` 无 LICENSE 仅 README 声明、`seahash` 上游 403 且缺版权通知；需发版前复核上游可达性与版权声明。
3. `rust-special-license-review`：96 个特殊 SPDX 表达式（MPL-2.0、BSL-1.0、CDLA-Permissive-2.0、Unicode-3.0、GPL 选项、Zlib/BSD/LLVM-exception 等）需人工核对，不作法律结论。
4. `vendor-gpui-fast-linux-modification`：修改版 `gpui-fast-linux@0.1.22` 的修改声明/源提供与上游 NOTICE 缺失状态。
5. `appimage-runtime-version-and-components`：type2-runtime 内嵌 musl/libfuse/squashfuse/libzstd/zlib 精确版本、源码获取方式、musl 快照取自镜像与 arm64 未实测。
6. `windows-inno-language-font-provenance`：`ChineseSimplified.isl` 来源/许可、Inno Setup 精确编译器版本、系统字体栅格化与项目图标资产许可。
7. `plugins-offline-kit-license-gaps`：六插件 MIT 声明无 LICENSE/NOTICE、图标/代码来源无独立记录；SDK/模板图标无许可字段；离线市场仅测试快照。
8. `sdk-npm-dev-dependencies-scope`：3 个 npm dev 依赖不在套件 ZIP，仅锁文件/快照；若另发源码/构建环境需补通知。
9. `actual-dist-targets-and-notices`：4 个目标 dist 缺失，现有打包脚本未把通知随包分发；最终重打、签名/公证与 P25 验收待完成。

## 五、发版核对项

- [ ] 确定并声明主仓项目、SDK、打包脚本与项目资产许可证。
- [ ] 复核 Rust 上游许可补齐：62 个锁定 commit 原文与 4 个 fallback/补充条目（尤其 seahash 403、mac 无 LICENSE、pathfinder_geometry commit 不可达、zune 标准全文补充）；保留 manifest 的来源、URL、commit 与 SHA-256。
- [ ] 人工核对 96 个特殊 SPDX 表达式/通知保留/源码提供义务。
- [ ] 核对 gpui-fast-linux 修改分发声明与 NOTICE 缺失，固定 AppImage runtime 组件版本并验证 arm64。
- [ ] 固定 Inno Setup 精确版本/许可、核对简体中文消息来源/授权、版权与网址保留及字体栅格化范围。
- [ ] 决定插件/SDK/模板图标是否随包附带许可/版权文本并补齐来源；确认开发套件不含 npm dev 依赖。
- [ ] 完成最终六目标构建后重跑生成器、核对全部 dist/校验和、把通知随包或发行附件交付，完成签名/公证与 P25。

## 六、实测命令与结果

环境：Windows 11 x64、PowerShell 7、Node v24.18.0、项目 Rust 1.100.0；仅 `cargo metadata/tree --locked --offline`，未编译。

| 命令 | 结果 |
|---|---|
| `node --check packaging/notices/generate.mjs` | 退出 0 |
| `node packaging/notices/generate.mjs` | 退出 0；`rust=761, firstParty=19, plugins=6, sdkPackages=5, licenseTexts=439, gaps=9, distDirs=developer,linux-x64,preview,windows-x64` |
| 连续 3 次重复运行并对 `dist/notices/SHA256SUMS` 取 SHA-256 | 3 次一致：`ccc615f456ff09994c4be89794eaebead6945c43f6dcf3793209c084bf59b8f0` |
| 逐行复核 `dist/notices/SHA256SUMS` | 442 行，0 不匹配；`components.json` 1,374,580 B、`NOTICES.md` 385,010 B、`README.md` 12,367 B、439 个 `license-texts/*.txt` |
| 生成器快照完整性 | 66 个快照 crate 文件 SHA-256 与 `upstream/manifest.json` 逐文件核对通过；0 个缺失许可文件 |
| 落盘泄漏扫描 | `dist/notices` 与 `upstream/manifest.json` 扫描本机盘符路径、用户目录、用户标识等模式：0 命中 |
| `git status --short -- packaging/notices dist/notices docs/P24-notices.md` | 仅 `?? docs/P24-notices.md`、`?? packaging/notices/`；`dist/notices/` 被 `.gitignore` 的 `/dist/` 忽略；未暂存/提交/推送 |

关键摘要：`Cargo.lock` `b592fba9f9c1e0f52fe7ef1ba430607858b5ccac0e6d07757df21ff2fd637e2f`；`packaging/notices/upstream/manifest.json` `f0aa621ba16f1bb5a1a240a57915317fda5822a9ac419f2b0ede22f03bee0550`；旧默认分支快照复核 63 个（40 一致、23 个 objc2 条目更新为锁定 commit）。如并行任务再次改动锁文件或 dist，需由主控重跑生成器并更新本文摘要。

## 七、未覆盖与阻塞

- 未替用户决定任何项目/资产/SDK/插件许可证；未做法律结论；项目级 LICENSE 与 SDK/插件随附文本仍由主控/法务处理。
- `seahash@4.1.0` 上游 GitLab 403，未取得上游 LICENSE 原文与版权通知；`mac@0.1.1` 上游仓库无 LICENSE 文件；`pathfinder_geometry@0.5.1` 锁定 commit 上游不可达；`zune-inflate@0.2.54` commit 缺 MIT/Apache 全文——四项均以可查官方来源快照/标准文本补齐并明确标注 fallback，需发版前复核。
- 未运行真实打包、六目标构建、签名/公证、安装器或桌面；本地 dist 仍缺四个目标目录，现有通知尚未嵌入发行包。
- 未重新验证 AppImage runtime 组件精确版本/arm64、Inno Setup 精确编译器版本、字体栅格化/图标资产授权、插件/SDK 许可文本随包方式；这些继续保留为缺口与发版核对项。
