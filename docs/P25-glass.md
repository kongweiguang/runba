<!-- @author kongweiguang -->

# P25glass 启动器窗口观感与拖动

[实施计划](../../../docs/实施计划.md) · [实施进度](../../../docs/实施进度.md) · [界面设计](../../../docs/界面设计.md)

2026-12-15 · Windows 11 私有桌面实测与代码说明。对应 P03 契约 v1 与 P25icons2 原生图标改动，未修改 `adapter.rs`、`controller.rs`、`model.rs`、共享文档或 `dist/`。

## 问题与根因

对照用户提供的当前 Runba 与 uTools `wx` 截图，旧窗口的表面问题来自三处叠加：

1. **根视图与系统圆角不一致**：根元素用 16 逻辑像素圆角并裁剪自身，窗口仍是系统矩形透明窗口；圆角外留出的透明缺口直接露出未受窗口阴影覆盖的桌面，形成亮角，DWM 顶部边框又在缺口处留下黑条。
2. **没有启用真实背景模糊**：`WindowOptions.window_background` 固定为 `Transparent`，GPUI Fast 只设置普通透明，不设置系统亚克力；根背景又是完全不透明的 `win_top/win_bottom`，无法透出背后的桌面。
3. **半透明边缘使用低 alpha 白色描边**：圆角处透明边缘与白色半透明描边叠加，在浅色桌面上产生高亮弧线；同时分组副标题、过高的分组头与 66px 顶栏把标题/输入/网格拉得松散。

GPUI Fast 0.1.22 在 Windows 上的实际行为经依赖源码核对：

- `WindowBackgroundAppearance::Blurred` 在 Windows 11 22H2（build 22621+）通过 `DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW` 启用系统亚克力，旧版回退到 `SetWindowCompositionAttribute` 亚克力；`Transparent` 只走普通透明。
- `Window::set_client_corner_radii` 在 Windows 后端是空操作，`Window::start_window_move` 在 Windows 后端也是空操作。
- 窗口使用 `WS_EX_NOREDIRECTIONBITMAP` + DirectComposition 的预乘 alpha 交换链；因此不能调低整个窗口 alpha，只能用半透明根背景配合系统模糊，文字与图标保持不透明。

## 实现

### 1. 平台外观：`crates/launcher-view/src/platform_glass.rs`（新增）

- 通过只读查询组合 `SurfacePlan`：DWM 合成是否启用、Windows build（`RtlGetVersion`）、系统“透明效果”注册表值 `EnableTransparency`、高对比度状态。不写注册表、不改系统配置。
- `Glass`：设置 DWM 圆角偏好 `DWMWCP_ROUND`（`DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND`）、去掉 DWM 边框颜色（`DWMWA_BORDER_COLOR = DWMWA_COLOR_NONE`）、按 Runba 主题同步 `DWMWA_USE_IMMERSIVE_DARK_MODE`，再调用 GPUI `set_background_appearance(Blurred)`。Windows 11 标准圆角为 8 逻辑像素，在 150% 缩放下约 12 物理像素。
- `Solid`：系统关闭透明效果、开启高对比度、关闭 DWM 合成或 build < 22000 时降级；调用 `set_background_appearance(Transparent)`，根视图改用完全不透明的原主题色板与不透明描边，保留圆角裁切，不显示半透明残影。
- 每次附着/重建窗口、切换主题或重新激活时重新读取策略，保证系统设置变化后下一次绘制即切换色板。
- macOS 使用 GPUI 的 `Blurred`（`NSVisualEffectView`）；其余平台无法可靠判定合成器模糊，使用实色圆角降级。
- 为在 `#![forbid(unsafe_code)]` 的 crate 中调用 Win32 DWM/窗口 API，`lib.rs` 改为 `#![deny(unsafe_code)]` 并仅对 `platform_glass` 模块允许 `unsafe`；没有新增 Cargo 依赖，也没有改动 `Cargo.toml`/`Cargo.lock`。

### 2. 主题色板与窗口外观：`theme.rs`、`window.rs`

- 圆角统一为 8 逻辑像素（150% 下 12 物理像素），根元素 `.rounded(8)` 与 DWM 圆角同形，修复圆角外黑条与亮角。
- 新增 `glass_top/glass_bottom` 半透明深/浅色板和完全不透明的 `glass_border/solid_border`；描边一律使用不透明混合色，避免边缘泛白。前景文字、图标颜色保持 alpha = 1，不调整窗口整体 alpha。
- 深色玻璃底：`#1C1D22` 75% → `#15161B` 78%；浅色玻璃底：白色 75% → `#F3F5F9` 79%。在明/暗背景上的合成帧见下方截图；深色叠加在浅色底上约 `#505256`，与参考图右半玻璃区接近。
- 浅色主题同步设置 `DWMWA_USE_IMMERSIVE_DARK_MODE = 0`，深色为 1；DWM 系统亚克力染色与 Runba 主题保持一致。
- `launcher_window_options` 的初始背景由平台策略给出（玻璃用 `Blurred`、降级用 `Transparent`），避免首帧闪白；开启 `is_movable` 与 `app_owns_titlebar_drag` 以配合自有拖动和 macOS/Linux 原生移动。
- 静态桌面常规窗口使用系统 DWM PopUp 阴影（沿用窗口既有阴影行为，不开新的阴影层）；PrintWindow 只包含窗口内合成，不包含窗口外阴影。

### 3. 间距、标题与选中态：`layout.rs`（新增）、`theme.rs`、`view.rs`

- 去掉分组头右侧的冗余副标题（只改绘制；控制器仍返回副标题字段，既有验收断言与语义保留）。
- 收紧布局：顶栏 66→60，分组头 32→24，分组间距 14，网格单元 92→88，底部内距 16；网格单元上下内距 5/5，左右 4，标题圆角 12→10。顶栏输入区高 44、品牌按钮 38，品牌按钮中心仍为 (width-35, 35)，与既有验收坐标兼容。
- **搜索输入与网格对齐**：左右内距由 20 收到 16（800/680 宽下八列/六列单元格恰好 96/108px）；搜索输入正文起点、分组标题起点与网格首格左沿统一落在 `CONTENT_PAD_X = 16`，不再给分组头额外加 2px 水平偏移。
- 选中态使用更克制的圆角底与细边（深色 13%/11% 白，浅色 12%/9% 墨色），悬停保持更轻的底色；原生应用图标、透明比例、46px 图标盒与两行长标题截断逻辑（P25icons2）保持不变。
- 占位、次要文字与命中色在不透明前景路径下略微提亮，保证玻璃背景上的可读性。

### 4. P25glass3 返工：面板拖动与低干扰界面

- 主控 `P25wx-r/final.txt` 第 1 项根因：`build_panel_root` 未注册 `build_window_drag_listeners`，且 `show_panel`/`hide_panel`/`request_panel_back` 与面板 Esc 返回未清理 `window_drag`；面板标题栏按下后没有全局 mouseup 监听，返回主窗口后在搜索正文拖动会沿用旧面板抓取坐标导致窗口跳动。
- 修复：面板根节点同样注册全局移动/抬起监听；面板标题区域铺满 48px 顶栏高度作为拖动命中；`show_panel`、`hide_panel`、`request_panel_back` 和面板 Esc 返回/取消弹层均清理 `window_drag`，切页/返回不再残留候选状态。
- 按 Apple 简洁清爽低干扰清理界面说明小字：
  - 移除首次启动长说明条（`FIRST_NOTE_HEIGHT = 0`，控制器字段保留兼容）。
  - 空态移除说明段与 Esc 小字提示，只保留插画、简洁标题与主次操作按钮；空态高度 286→204，标题精简。
  - 上下文标签移除类型小字（如“文本/文件/图片”），只保留图标、内容标签与移除按钮。
  - 内联别名编辑正常态不再显示“回车保存 · Esc 取消 · 留空清除”与“原别名…”常驻小字，仅在真实校验错误时显示一行错误；占位改为“输入别名…”。
  - 动作反馈浮层移除重复的说明副行，只保留标题、操作与关闭；启动失败卡片的原因提高到正文次要色与 12px 字号；即时结果移除“即时结果”小标签。
  - 内嵌面板标题栏只显示标题，移除重复插件名/功能说明副标题行；顶栏按钮提示改为简洁中文（返回、独立打开、固定/取消固定、关闭），分离确认弹层去掉双语斜杠小字，标题与按钮改为简洁中文。
  - 面板顶栏去掉独立卡片底色，与内容区共用表面仅保留细分隔线。

### 5. 空白拖动与输入/按钮隔离：`layout.rs`、`view.rs`、`platform_glass.rs`

- 根视图最底层放置透明拖动底板；输入框、品牌/清除按钮、网格单元、分组动作、固定管理按钮、通知按钮、空态按钮、上下文移除和浮层遮罩使用 `block_mouse_except_scroll` 阻断下层拖动命中，同时保留滚轮滚动到根滚动监听（P09 滚轮回归通过）。
- 输入栏在按下时按当前查询排版宽度判断：空查询整栏可作为拖动空白；有正文时只放开正文右侧空白并避开清除按钮，点击/拖动正文仍进入光标定位与文本选择。测试验证点击正文后光标位置发生变化且窗口不移动。
- 拖动状态机在全局鼠标移动/抬起监听中运行：位移超过 3 逻辑像素才进入拖动，按抓取客户区坐标施加位移；Windows 用 `SetWindowPos` 只移动外矩形（保留不可见缩放边框偏移，连续多步拖动不漂移、不抢焦点），macOS/Linux 仍调用 `Window::start_window_move` 交给合成器。
- 面板模式在标题块按下时也支持窗口移动；内嵌插件内容不放置全窗拖动底板，避免与插件交互冲突。

## 实测

环境：Windows 11 专业版 10.0.26300 x86_64，150% 缩放，PowerShell 7.7（临时 C# 截图探针因 System.Drawing 兼容性回退 Windows PowerShell 5.1，仅用于读取私有桌面窗口截图，不参与产品构建）。

### 独立私有桌面验收 `crates/launcher-view/tests/p25_glass.rs`

命令：

```powershell
cargo test -p runba-launcher-view --test p25_glass --locked --offline
```

结果：`1 passed; 0 failed; 1 ignored`（父测试在唯一 `RunbaP25Glass-*` 私有桌面启动子进程；未切换桌面、未修改系统配置、未使用剪贴板或正式数据）。

子进程实际断言与观测：

- 当前桌面名以 `RunbaP25Glass-` 开头；运行在真实 GPUI/D3D 窗口，窗口标题 `Runba`，DPI 150%。
- DWM 属性：`DWMWA_WINDOW_CORNER_PREFERENCE = 2 (DWMWCP_ROUND)`、`DWMWA_SYSTEMBACKDROP_TYPE = 3 (DWMSBT_TRANSIENTWINDOW)`、`DWMWA_USE_IMMERSIVE_DARK_MODE` 深色为 1、浅色切换后为 0；系统透明策略检测为 `glass / dwm-system-backdrop`。
- 私有桌面真实窗口 `render_to_image` 帧：深/浅主题左上角 `alpha = 0`（圆角外透明），玻璃背景中心 `0 < alpha < 255`（半透明），边框/前景不透明；切换浅色后白色玻璃与深色文字正常。
- 真实拖动（向窗口投递 `WM_LBUTTONDOWN/WM_MOUSEMOVE/WM_LBUTTONUP`）：空输入栏按下连续移动两步，窗口矩形按预期累计位移平移；顶栏留白按下移动同样平移。
- 输入正文按下移动：窗口矩形保持不变，且点击后 `text_caret` 发生更新；品牌按钮按下移动：窗口矩形保持不变。
- 品牌菜单：真实点击品牌按钮打开，读取菜单帧保存 `menu-dark.png`，再真实点击首项确认菜单命中并关闭。
- 内嵌面板：显示带重复副标题的测试面板并保存 `panel-dark.png`；面板标题栏真实拖动按位移平移窗口。在标题栏按下不抬起后模拟返回主窗口，再在搜索正文按下拖动窗口不移动；再次打开并在标题栏按下不抬起后切换到另一面板，旧候选同样不移动窗口。
- `PrintWindow(PW_RENDERFULLCONTENT)` 捕获真实 DWM 合成窗口：深色/浅色画面四周为系统亚克力染色，黑色顶条与亮角消失；根元素 8px 圆角与 DWM 圆角边界一致，单一细描边可见。
- 截图（`target/p25-glass/`，由测试生成，属于忽略的构建产物）：
  - `dark-home.png`、`dark-on-light.png`、`dark-on-dark.png`
  - `dark-search-wx.png`、`dark-search-wx-on-light.png`
  - `light-search-wx.png`、`light-on-light.png`、`light-on-dark.png`
  - `desktop-dark-home.png`、`desktop-light-search.png`、`desktop-after-drag.png`
  - `menu-dark.png`、`panel-dark.png`（P25glass3 新增：真实品牌菜单与单标题内嵌面板）

### 回归

- `cargo test -p runba-launcher-view --locked --offline --lib --tests`：通过。本 crate 单元测试 23 项，以及 actions 12、controller 21、grid_manage 6、p25_glass 1（另 1 项为子进程 ignored）、p25c6 2、p25match_actions 7 等；无失败。
- `cargo run -p runba-launcher-view --example p09_acceptance --locked --offline -- --report target/p25glass3-p09.json --screenshots target/p25glass3-p09-shots`：`52/52` 通过（P09 实机交互回归报告 `target/p25glass3-p09.json`，20 张截图存于 `target/p25glass3-p09-shots/`；本次未改共享文档）。其中滚轮滚动、菜单点击、键盘导航、上下文粘贴、通知按钮、680 布局与桥接重开均通过。
- `cargo fmt --all -- --check`：通过。
- 严格 clippy：本任务相关目标 `cargo clippy -p runba-launcher-view --lib --bin runba-launcher-demo --test p25_glass --locked --offline -- -D warnings` 通过；全目标 `cargo clippy -p runba-launcher-view --all-targets --locked --offline -- -D warnings` 被其他任务未提交测试文件阻断：`tests/p25match_actions.rs:513`（`field_reassign_with_default`）、`tests/p25match_keys.rs:553`（`PathBuf::pipe` 编译错误），按“勿改其他文件”未触碰。

## 未验证与限制

- 私有桌面不是输入桌面，不能调用 `SwitchDesktop`，也不能用屏幕 `BitBlt` 读取实时桌面像素；因此真实桌面背后窗口内容经过亚克力的模糊采样无法在私有桌面截图中复现。已验证 DWM 系统亚克力属性实际生效、PrintWindow 显示系统亚克力染色及圆角边界，并用预乘 RGBA 帧在明/暗纯色背景上合成截图核对透明与圆角效果。窗口外 DWM 阴影不在 PrintWindow 范围内，沿用系统 PopUp 阴影行为。
- 系统“透明效果”开关/高对比度降级分支通过纯函数单元测试覆盖；为避免修改系统配置未在真机切换开关实测。Windows 10 等无 DWM 圆角系统的降级路径未在真机验证。
- macOS/Linux 的玻璃外观与原生拖动仅做编译路径检查，未在本机实机验收；Linux 因无法判定合成器模糊状态默认降级实色。
- 边框颜色 DWM 属性在 GetWindowAttribute 查询时返回 `E_INVALIDARG`（该属性不支持查询）；设置后通过 PrintWindow 与圆角截图确认黑边消失，未直接读回属性值。
- 面板副标题仍由 `PanelState` 保存并通过 `panel_subtitle()` 返回，保持宿主与验收契约兼容；界面层不再绘制该副标题行。空态标题与动作文案的变化仅影响视图文本，控制器事件与键路由未改。
