<!-- @author kongweiguang -->

# P25center：真实内容尺寸居中与唤起定位

任务范围：`crates/platform/src/placement.rs` 及有关定位代码、`crates/launcher-view/src/adapter.rs`、独立测试与本文。未修改 `crates/launcher-view/src/view.rs` 与 `crates/launcher-view/src/window.rs`（原生拖动与外观由 P25glass 负责），未提交代码，也未改共享文档。

## 行为与实现

### 1. 纯几何：按实际宽高在屏幕工作区双向居中

`crates/platform/src/placement.rs`：

- 新增 `dpi_scale`，统一 96 DPI 基准与异常 DPI 兜底（0 或低于 96 按 96）。
- 新增 `center_rect_in_work_area`：先按工作区夹紧宽高，再用 i64 计算水平、垂直居中坐标，兼容小屏、高缩放与负坐标副屏。
- `compute_placement` 改为按传入逻辑宽高缩放后在当前屏幕工作区**水平、垂直双向居中**，不再使用旧的 8% 上缘偏移。
- 新增 `align_placement_to_visible_rect`：平台状态快照对外报告真实可见矩形，同时保留显示器、工作区与 DPI 上下文。
- 新增/更新单测覆盖：主屏双向居中、不同真实内容高度得到不同垂直中心（不按占位高度）、负坐标 150% 副屏、缩到工作区内的夹紧、异常 DPI、状态快照对齐。

`crates/platform/src/unix/desktop.rs` 的 `place_window` 同步改为双向居中（并更新对应单测），Windows `placement_for_cursor` / `placement_for_point` 复用统一 `compute_placement`。

### 2. 适配器：平台占位放置只作为屏幕上下文

`crates/launcher-view/src/adapter.rs`：

- `prepare_centered_placement`：拿到平台 `WindowPlacement` 后只使用其 `monitor` / `work_area` / `dpi`；先按工作区上限约束视图最大高度并读取视图**当前真实布局宽高**（`desired_window_width` / `desired_window_height`），再调用 `compute_placement` 双向居中。平台传入的占位 `rect` 高度不参与最终垂直居中。
- 宽度约束：`fit_view_width` 在窄工作区临时收紧视图逻辑宽度，并记住宿主原宽（区分宿主修改与适配器临时收紧），隐藏后换宽屏唤起可恢复。
- `UiCommand::Show`：每次唤起都按当前工作区与真实内容尺寸重新居中；即使窗口仍可见（如 IPC 重发 show）也先移除旧窗口再按最新尺寸创建。隐藏后重新 show 会重新读取实际尺寸并居中。
- `UiCommand::Relocate`：工作区/显示变化时关闭旧窗口、以新工作区重新计算真实尺寸居中位置并 `focus=false` 重建，不抢焦点。
- `sync_visible_rect`：每个 tick 从 GPUI `window.bounds()` 读取真实坐标与尺寸并回写桥；不再写回旧的请求坐标。窗口被原生拖动后保留实际位置，并按**真实当前上沿**计算工作区底边可用高度，输入导致内容变高时只收紧最大高度并滚动内容，保持上沿与拖后位置，底部不越过工作区。
- 多屏/DPI：新增 `open_view_window_on_placement`，复用 `window.rs` 的 `launcher_window_options` 获取 P25glass 维护的外观/拖动选项，并显式设置 `display_id`（按物理显示器矩形匹配 GPUI display，失败时按目标中心归属匹配，兼容 X11 单 X screen）。避免 GPUI 默认把新窗口落到主显示器导致负坐标副屏失效。
- 保持上沿：输入/内容变化只触发视图原有 `window.resize`（Windows GPUI 使用 `SWP_NOMOVE`），适配器不在输入时重算居中。

### 3. 平台状态快照

Windows `PlatformRuntime::status` 与 Unix `UnixHostShell::status` 使用 `align_placement_to_visible_rect`，让 `SessionStatus.lastPlacement.rect` 与真实 `visibleRect` 一致，避免继续报告占位高度的旧矩形。

## 验证证据

环境：Windows 11，项目 Rust 1.100.0，`pwsh`；真实私有桌面由独立验收入口自行 `CreateDesktopW` 并在子进程运行，不切换用户桌面、不读写剪贴板、不改系统设置、不访问用户数据或 `dist`。

### 独立真实私有桌面验收

命令：

```powershell
cargo run --locked --offline -p runba-launcher-view --example p25_center_acceptance
```

结果：**6/6 通过**，报告写入 `target/p25-center.json`。子进程桌面名 `RunbaP25center-98224`（每次运行不同），实际窗口通过 Win32 `GetWindowRect` 查询，工作区与 DPI 通过 `GetMonitorInfoW` / `GetDpiForMonitor` 查询：

- 本次真实屏幕：monitor `{0,0,3840,2160}`，work `{0,0,3840,2088}`，DPI `144`（150%）。
- 首次唤起：平台占位 placement 矩形 `{1320,624,1200,840}`；真实窗口外框 `{1309,740,1222,608}`，中心 `(1920,1044)` 与工作区中心 `(1920,1044)` 一致；真实高度 608 与占位高度 840 不同、顶部 740 与占位 624 不同，证明按实际内容高度居中而非占位高度。GPUI 内部 `visibleRect` 为 `{1320,740,1200,597}`（可见内容矩形，隐藏边框偏移由实际外框居中核对）。
- 内容变高：展开最近使用与已固定后外框 `{1309,740,1222,971}`，上沿 `y=740` 与 `x=1309` 保持不变，高度增长且未溢出。
- 拖动后输入：系统 `SetWindowPos` 将私有窗口移动到 `(1357,776)`；输入 `k` 并更新结果后外框 `{1357,776,1222,608}`，上沿与拖后坐标保持，仅高度随实际内容变化。
- 隐藏再唤起：隐藏后 `driver.window()` 为空且 `is_visible=false`；重新 show 后外框 `{1309,740,1222,608}` 重新按当前实际高度居中（旧拖后位置 `(1357,776)` 不再保留）。
- 工作区变化 Relocate：模拟工作区高度缩小到 `{0,0,3840,1928}` 后外框 `{1309,660,1222,608}`，中心 `(1920,964)` 与新工作区中心一致。
- 溢出收紧：首页收起外框高 608，自然展开高 971 且原本居中；把窗口拖到 `y=1375` 后展开，外框变为 `{1309,1375,1222,706}`，上沿 `1375` 保持，底边 `2081 <= 2088`，高度被限制在收起高度 608 与自然展开高度 971 之间。

### 自动化与回归

| 命令 | 结果 |
|---|---|
| `cargo test --locked --offline -p runba-platform --lib placement -- --nocapture` | 9 passed（placement 全部单测，含新居中/负坐标/DPI/尺寸/状态对齐） |
| `cargo test --locked --offline -p runba-platform --lib` | 28 passed |
| `cargo test --locked --offline -p runba-launcher-view --lib` | 23 passed（含 adapter 3 项） |
| `cargo test --locked --offline -p runba-platform --test windows_platform runtime_registers_hotkey_toggles_and_cleans_up -- --nocapture` | 1 passed |
| `cargo check --locked --offline -p runba-desktop --lib` | 通过 |
| `cargo clippy --locked --offline -p runba-platform --all-targets -- -D warnings` | 通过 |
| `cargo run --locked --offline -p runba-launcher-view --example p09_acceptance -- --report target/p25-center-p09-regression.json` | 该轮 42/51；本次修改的 `adapter_bridge_show_hide_reopen_restores_view_state` 已通过（居中/重开居中检查通过）。其余失败集中在 P25glass 并行进行中的布局高度（如 398 与旧断言 440）等视图侧改动，非本次定位范围。 |

说明：`crates/launcher-view/examples/p09_acceptance.rs` 中原适配器检查已更新为按工作区中心验证实际可见矩形居中（允许 GPUI 无边框窗口隐藏边框带来的少量像素偏移，旧的上缘策略偏差远大于此容差）。

## 限制与跨边界

- 真实私有桌面验收只在当前单台物理显示器（3840×2160，150%）执行；“多屏负坐标/混合 DPI/极小工作区”的几何由 `placement.rs` 单测覆盖，目标显示器 `display_id` 匹配逻辑已接入但未在真实多显示器硬件上实测。
- 原生鼠标拖动与外观仍由 P25glass 在 `view.rs` / `window.rs` 实现；本次未改这两个文件，仅在 `adapter.rs` 复用公共 `launcher_window_options` 并补 `display_id`。若 P25glass 后续调整该函数签名或外观选项，适配器打开路径需同步适配（跨边界点）。
- 视图自身存在最小逻辑宽度 320、最小逻辑高度 200 约束；若工作区小于该最小尺寸，适配器/纯几何只能把目标矩形夹紧到工作区，无法把视图内容强行缩到最小约束以下。
- 当前私有桌面验收用 `SetWindowPos` 模拟“拖动后坐标”来验证真实窗口坐标与适配器行为，未在验收中执行真实鼠标拖动；真实拖动交互由 P25glass 的交互验收覆盖。
- 若窗口在可见状态下被拖到另一台不同 DPI 显示器，适配器按最近一次平台 `placement` 的 `work_area/dpi` 维护溢出上限，直到下一次唤起或平台 Relocate 重新计算；跨屏拖动后的工作区切换未在本次真机多屏验证。
- 为独立 Windows 私有桌面测试查询真实窗口矩形/工作区/DPI 并模拟原生移动，`crates/launcher-view/Cargo.toml` 的 Windows dev-dependencies 增加了 `raw-window-handle` 与 `windows-sys` 的窗口管理/高 DPI 特性；未改正式依赖。
