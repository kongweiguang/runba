<!-- @author kongweiguang -->

# P25 Windows 原应用图标修复记录

任务：P25icons / P25icons2 返工。依据 P03 v1 与用户明确要求“图标要用应用自己的”，修复 Windows 首页、最近、已固定和搜索中的应用图标显示；不硬编码或下载品牌，不修改冻结文件、CLI、`packaging/preview`、共享文档，不提交。

## 一、根因与复核

初始实机快照 `target/p25search` 共 283 个应用：App Paths 41、桌面 13、开始菜单 177、Store 52。对照本机真实文件与 `.lnk`：

1. **`.ico` 来源被后端丢弃**：`crates/app-index/src/icon.rs` 先按扩展名把 `.ico` 当作原始 `IconMediaType::Ico` 缓存；`crates/desktop/src/launcher/backend.rs` 的 `request_icons` 只接受 `IconMediaType::Png`，其余回落 `file` 占位。旧快照有 26 条图标指向 `.ico`，飞书（`飞书.lnk` 的 `IconLocation` = `C:\Users\24052\AppData\Local\Feishu\icon.ico,0`）就是直接例子。该 ICO 含两个 256×256 PNG 帧（10,131 字节与 4,964 字节）及多个 DIB 小尺寸帧。
2. **大型 PE 被 8 MiB 整文件上限拒绝**：`plan_resolved` 对图标源统一限制 `MAX_ICON_SOURCE_BYTES = 8 MiB`。Figma `Figma.exe` 为 211,266,128 字节、VS Code `Code.exe` 为 238,751,744 字节，远超上限，导致只读资源即可提取的图标直接 `None` 并回落。
3. **PE 旧提取只有 32px**：原实现调用 `ExtractIconExW` 只取系统 large 图标，无法取得 256px 帧，在高 DPI / 46px 栅格下不清晰。
4. **Store 应用没有图标来源**：`crates/app-index/src/windows.rs` 枚举 AppsFolder 时固定 `icon: None`，快照 52 条 Store 条目全部回落通用文件图标。
5. **其他快捷方式目标缺少系统提取**：`.url` 的 `IconFile`/`IconIndex` 未解析，`.bat`/`.chm`/`.msi`/`.txt` 等也没有走 Shell 系统图标。
6. **缓存键未绑定提取算法版本**：旧键 `runba-icon-v1` 会让旧 32px/错误结果在新算法下继续命中，需要升版并在命中时完整校验缓存。
7. **渲染与重复构造**：此前真实 PNG 与原型 46px 瓦片按同一尺寸绘制，且每帧 `custom_png_image` 都克隆并哈希整份 PNG；需要真实图标按 38px 可见尺寸透明居中绘制并缓存 `Image`。

P25icons2 复核补充的确实可达问题：

8. **旧异步结果可回写 + 暂时失败永久占位**：图标请求无代次，条目更新后旧任务仍可覆盖新图标；失败后 `icon_requested` 不删除且无变化的刷新/手动重扫不会再次请求。
9. **共享来源缓存竞争与截断**：多个条目共用同一 EXE/ICO 来源键时并发生成同一缓存，Windows 发布可失败并回落占位；缓存命中只校验前 33 字节，尾部截断仍被当作可用。
10. **HICON 透明/单色丢失**：只转换 `hbmColor`，不使用 `hbmMask`；颜色位图 alpha 全 0 时被强制不透明成黑底；`hbmColor` 为空（单色图标）直接失败。
11. **Store 清单基图提前返回**：清单基础 PNG 存在时跳过同目录更高清 unplated 变体。
12. **GPUI 缓存持有失效图片**：`custom_png_image` 强持有旧 `Arc<Image>` 直到 512 条才清理。
13. **英文长标题第二行被左右裁切**：网格标题只设置 `line_clamp(2)` 而未设置 `text_ellipsis()`；GPUI 在只限制行数时把剩余整行保留为超宽尾行，居中溢出后被容器从左右裁掉。

## 二、修复内容

### 1. app-index 图标来源、提取与缓存

- `crates/app-index/src/icon.rs`
  - 缓存版本升至 `runba-icon-v3`，缓存键包含派生方式标签（raw / ico / pe / shell）与源路径、大小、修改时间；旧键缓存自动失效重建。
  - `.ico` 独立解析 ICO 目录，按面积/位深选最大帧：PNG 帧直接复用原始字节，DIB 帧按调色板、32bpp alpha 与 AND 掩码解码为 RGBA PNG；对 32bpp 全零 alpha 的旧图标用 AND 掩码兜底，透明像素清理残留 RGB。
  - Windows PE 图标只读解析 DOS/PE/节表与 RT_GROUP_ICON/RT_ICON 资源树，按需 seek 读取目标图标资源，不整文件加载，取消 8 MiB 对 EXE 的拒绝；支持 `index` 非负序号与负资源号，资源缺失或编码异常时回退 `PrivateExtractIconsW` 和 Shell。
  - 任意其他 Windows 文件通过 `IShellItemImageFactory`（256px/64px，icon-only）与 `SHGetFileInfoW` 获取系统图标；手动 PE/ICO 解析失败时也走这些系统回退。仅当所有来源都无法提供时才返回 `None`，由视图保留内嵌 file 兜底。
  - **HICON 透明/单色修复**：`hicon_to_png` 同时读取 `hbmColor` 与 1bpp `hbmMask`；有彩色位图时合成 AND 掩码透明位，颜色 alpha 全 0 时由掩码决定透明而非强制不透明；`hbmColor` 为空时按单色图标双层掩码（上 AND、下 XOR）输出透明底黑白 RGBA。
  - **缓存完整校验**：`is_valid_png` 逐块检查 PNG 块长度、标准 CRC-32 与 IEND，拒绝尾部截断/损坏；缓存命中读取完整文件校验，不再只读 33 字节头。
  - **并发写入安全**：提取前不再删除缓存；提取后若另一任务已写出完整缓存直接复用；`write_icon_cache` 使用进程内唯一临时文件，发布失败时若目标已是完整缓存直接成功，目标为损坏旧缓存则移除后重试一次。
  - 使用工作区已锁定的 `png = 0.18.1` 压缩输出 RGBA PNG，缓存命中失败自动重建。
- `crates/app-index/src/shortcut.rs`
  - 解析 `.url` 的 `IconFile`/`IconIndex`（支持环境变量、相对 `.url` 目录与大小写不敏感键名），解析失败仍回退 `.url` 本身交给 Shell。
- `crates/app-index/src/windows.rs`
  - 只读枚举 AppModel Packages 注册表 `PackageRootFolder`，由 PackageFullName 推导 PackageFamilyName。
  - 解析 `AppxManifest.xml` 的 Application `Id` 对应 `Executable` 与 `VisualElements.Square44x44Logo`/`Square150x150Logo`/`Logo`；删除基础 PNG 提前返回，始终与同目录变体比较，优先最大目标尺寸且 `unplated` 透明 PNG，缺失 Logo 时回退清单 Executable 的 PE 图标。
  - 全部 52 条 Store 条目均解析到真实图标文件路径，以 `IconSource::File` 存量，不改冻结的 `model.rs`/`index.rs`/`snapshot.rs`/`discovery.rs`。

### 2. desktop 异步传递、代次与重试

- `crates/desktop/src/launcher/backend.rs`
  - `icon_requested` 改为 `HashMap<String, u64>`，每次请求分配单调代次随 `UiMessage::IconLoaded` 回传；`IconLoaded` 先校验当前代次，刷新/更新/重载/重新请求后的旧结果一律丢弃，不能覆盖新图标。
  - 请求完成（成功或失败）即移除在途标记；暂时失败记入 `icon_failed`，不重建页面造成抖动，下一次搜索、手动重扫或周期刷新重新请求。`UiMessage::RetryFailedIcons` 由“无变化的周期刷新”轻量唤醒，只重试失败条目，不重建整页。
  - 手动 `RescanRequested` 即使索引条目无变化也会重建目录/数据并重试失败图标；条目更新/移除时同步清理 `icon_failed` 与旧请求代次。
  - 初始化索引打开旧快照后调用 `prune_icon_cache()` 清理未引用旧缓存，避免无条目变化时永久残留。
  - `spawn_refresh_loop` 在启动时窗口已可见则立即后台做一次增量刷新；图标读取/解码仍在 `spawn_blocking` 中执行，主线程只接收消息并更新数据，不阻塞输入。

### 3. launcher-view 图标与标题渲染

- `crates/launcher-view/src/icons.rs`
  - `custom_png_image` 以 `Weak<[u8]>` + `Arc<Image>` 缓存按字节 Arc 标识复用图片对象；每次调用按 Weak 回收已失效条目，不再等到 512 条才清理，避免旧应用图标解码结果长期驻留。
- `crates/launcher-view/src/view.rs`
  - 宿主提供的真实应用 PNG 在 46px 网格占位内按 `ICON_VISIBLE = 38px`、`ObjectFit::Contain` 居中绘制；保留透明和比例，不额外包裹自定义底色/圆角裁切；即时结果行使用 38px 容器。
  - **标题修复**：抽出的 `cell_title_element` 同时设置 `line_clamp(2/1)`、`text_ellipsis()`、`w_full().min_w(0)` 与居中样式；第一行保持开头字符，第二行按容器宽度截断并追加省略号，两行不越界，`StyledText` 的 `TextRun` 高亮范围保留。

### 4. 依赖与锁文件

- `crates/app-index/Cargo.toml` 保留 `png = "=0.18.1"` 与 windows-sys `Win32_Storage_FileSystem`。
- `Cargo.lock` 仅包含 `runba-app-index` 的 `png` 依赖边；没有新增未锁定包。

## 三、验证命令与实测证据

### 自动化测试（最终轮）

在 `C:\kong\personal-projects\runba\code\runba` 执行：

```powershell
cargo test --offline --locked -p runba-app-index --lib
# 49 passed; 0 failed; 2 ignored（忽略项为真实来源只读探测）
cargo test --offline --locked -p runba-app-index --lib windows::tests::windows_real_store_icons_probe -- --ignored --nocapture
# store_total=52 store_icon_resolved=52; ok
cargo test --offline --locked -p runba-launcher-view --lib
# 17 passed
cargo test --offline --locked -p runba-desktop --lib
# 192 passed
cargo clippy --offline --locked -p runba-app-index -p runba-launcher-view --all-targets -- -D warnings
cargo clippy --offline --locked -p runba-desktop --lib -- -D warnings
cargo fmt --all -- --check
```

新增/覆盖回归：
- 尾部截断 PNG 缓存（删除 IEND）被完整校验识别并重建。
- 8 线程共享来源并发加载全部成功且只生成一份完整缓存。
- HICON 颜色位图全零 alpha + 1bpp AND 掩码合成透明结果；单色双层掩码输出透明/黑/白；真实 HICON 构造句柄路径；Shell 关联 `.txt` 图标保留透明像素。
- Store 基础 PNG 与高清 unplated 变体同时存在时仍选高清；仅基图时回退基图。
- 编码长期标题第一行从 `O` 开始、两行各不超过 85px 宽、第二行带省略号且保留命中高亮 run；别名标题单行省略。
- 图标首次失败后通过 `RetryFailedIcons` 与手动无变化重扫均重试成功；无匹配代次的迟到 `IconLoaded` 不得覆盖当前图标；ICO 快捷方式异步进入目录与搜索结果；`.url` IconFile 解析。

### Release 构建

```powershell
cargo build --release --locked --offline -p runba-desktop --bin runba
```

构建成功；独立试用副本 `target/p25icons/preview/app/runba.exe` 为 89,139,712 字节，SHA-256 `310042f93545121a5789aa28134f911e59bebe20c3166272eb563a2c15fa8c31`。未修改 `dist/`、正式安装版或用户 workspace。

### 独立真机试用

仅在 `target/p25icons/preview` 复制试用副本（独立 profile `p25icons`、独立 workspace）并使用私有桌面 `RunbaIconsProbe-*`，从 `target/p25icons/probe-icons.ps1` 启动真实 `Runba-Preview.cmd`：

```powershell
pwsh -NoProfile -File target\p25icons\probe-icons.ps1
```

结果见 `target/p25icons/evidence/probe-icons.json`，`ok=true`：

- 首次启动：条目 283；Store 52/52 有真实存在的图标文件；飞书来源 `C:\Users\24052\AppData\Local\Feishu\icon.ico`；Figma 来源 `C:\Users\24052\AppData\Local\Figma\app-126.3.12\Figma.exe`。
- 搜索验证：`飞书`、`feishu`、`fs`、`figma`、`计算器`（Store）、`claude`（Store）均显示自身图标。
- 固定/最近：通过真实右键菜单固定飞书与 Figma，回车启动无害 cmd 快捷方式记录最近；重启后 `pinnedIds` 保留 2 项、`recentIds` 1 项，首页「最近使用」「已固定」均显示真实图标。
- 标题实机复核：`05-search-figma.png` 第二项显示 `Openbox` / `Configuratio…`，`10-home-restart.png` 最近项显示 `x64 Native` / `Tools Comm…`；两行居中、无左右裁切、第二行带省略号且 `fig` 命中高亮保留（见 `zoom-05-title-fixed.png`、`zoom-10-title-fixed.png`）。
- 重启幂等：重启后图标缓存 PNG 仍为 120 个（未重复膨胀）；首次启动与重启均 `quitCode=0`、`hostExit=0`。
- 旧数据自动修复：将快照中 52 条 Store 图标来源清空并放入旧缓存垃圾文件（64hex PNG）后重启，25 秒内 52/52 Store 图标自动补齐，旧缓存文件被清理；修正后 Store 搜索与首页截图为新结果。
- 用量（最终轮）：首次启动进程 working set 103.18 MiB、private 95.09 MiB；重启后 95.36 / 91.79 MiB。图标缓存 120 个 PNG、合计 3,391,124 字节（约 3.23 MiB），全部可解码；尺寸分布 109 个 256×256、3 个 128×128、5 个 88×88、1 个 512×512、1 个 284×284、1 个 48×48；抽样 113 个图标角点透明（其余为自身不透明图标）。飞书缓存文件为 10,131 字节，对应 `icon.ico` 的 256×256 PNG 帧。
- 清理：每次会话均通过 `quit` 有序退出；脚本结束确认无残留 `runba*`/worker 进程，私有桌面关闭，未接触真实桌面、系统剪贴板、注册表写入或系统跟踪。

### 截图证据（`target/p25icons/evidence/`）

| 文件 | 场景 |
|---|---|
| `01-home-fresh.png` | 首次启动首页：AMD、Android Studio、Antigravity、Apifox、Apple Music、Apple 设备等真实图标 |
| `02-search-feishu-cn.png` / `03-search-feishu-pinyin.png` / `04-search-feishu-initials.png` | 飞书中文/拼音/首字母搜索，飞书透明 Logo；`fs` 同屏显示 VLC、cmd、PowerShell、FlClash、Store、Chrome 文档等真实图标 |
| `05-search-figma.png` | Figma 真实图标；Openbox 长标题两行完整省略显示，高亮保留 |
| `06-search-store-calculator.png` / `12-...restart.png` / `13-...legacy.png` | Store 计算器真实图标，重启与旧数据升级后一致 |
| `07-search-store-claude.png` | Store Claude 真实图标 |
| `08-home-pinned.png` | 已固定飞书、Figma 真实图标 |
| `09-home-recent-pinned.png` | 最近使用 cmd 图标 + 已固定飞书、Figma 真实图标 |
| `10-home-restart.png` / `14-home-legacy-upgrade.png` | 重启及旧数据升级后的最近/已固定首页；cmd 长标题两行省略显示 |
| `11-search-feishu-restart.png` | 重启后飞书搜索真实图标 |

所有截图均为私有桌面 `PrintWindowFull` 抓取，尺寸 1222 宽（DPI 缩放后），`probe-icons.json` 记录每张 SHA-256、逻辑高度、唯一色数与内容占比。

## 四、未覆盖与边界

- 本次仅在 Windows 11 x64 实机验证；macOS/Linux 未在本机重跑 GUI，不声称已验证。Windows 专属提取实现均 `#[cfg(windows)]`，非 Windows 保持原原始格式路径（缓存版本升级后首次加载会重建缓存）。
- 图标提取仍在共享阻塞池执行，并沿用 `AppIndex` 互斥锁读取条目来源（冻结接口限制，未改 `index.rs`）；主线程不持有该锁、不阻塞输入，但慢 Shell 路径会串行延迟其他图标加载与后台索引刷新，后续可评估独立来源快照或超时。
- Store 图标解析依赖本机 AppModel 注册表与包清单可读；已实测 52/52 解析到自身图标文件。极端损坏/未知格式会回退 Shell 系统图标，再不行才显示内嵌 file 兜底。部分 Store 包内辅助可执行入口（例如 `claude-ssh-proxy` 等 App Paths）显示的是其 EXE 自带的系统默认窗口图标，不是通用文件兜底。
- 开始菜单/桌面直接放置的 `.url` 文件目前仍只通过 `.lnk` 指向后解析其 IconFile；直接扫描 `.url` 需要扩展发现规则，未在本任务范围修改冻结的 `discovery.rs`。
- 未做长时间驻留/内存曲线测试，仅记录首次、重启与旧数据升级会话的瞬时 working set/private 与缓存磁盘用量；未执行提交、推送、打包到 `dist/` 或修改共享进度文档。
