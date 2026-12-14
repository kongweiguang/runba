# @author kongweiguang

# Runba

跨平台桌面启动器与插件宿主：快捷键唤起、输入几个字母、回车启动，关闭全部外置插件后仍然完整可用。

**仓态**：P00 已验收（主仓 `f057818`），P01 已按 P01c 修正证据链，**待主控从冻结提交复跑验收**；当前工作树尚未提交。当前只有 P01 原型 `crates/p01-prototype`，用于验证 GPUI + GPUI Kit + NSH 嵌入、外置 TSX/JS 包和隔离权限；`domain`、`application`、`platform`、`infrastructure`、`plugin-runtime`、`ui`、`desktop`、`xtask` 等骨架仍按 P03/P04 计划建立。

## P01 验证结果

- 工具链：项目级 **Rust 1.100.0**。计划中的 1.98.1 无法编译 GPUI Kit 0.13.0 的传递依赖 `gpui-pre-macros 0.3.16`（使用当时未稳定的 `trim_prefix_suffix`），实测 1.100.0 可编译；完整证据见 [P01 技术验证](docs/P01-技术验证.md)。
- 依赖基线：`gpui-kit 0.13.0`（关闭默认特性，显式启用 `gpui-fast`）、`gpui-fast 0.1.22`、`nsh-platform-gpui 0.9.0`；实际构建只解析出一套 `gpui-fast`，没有混入第二套 GPUI 类型。
- 原型从磁盘加载同一夹具目录的两版 TSX 编译出的 v1/v2 JS 源码包，真实走通 AppView、实例级 HostChannel、主题、中文文本输入、焦点恢复、逐名 host 拒绝、超时、热替换、迟到回调拒绝、坏包回退和反复释放。
- 剪贴板允许/拒绝全部在 Headless 的 `MemoryClipboard` 隔离通道验证，声明来自 `nsh.json`、授予由宿主收窄；不读取或写入真实系统剪贴板。
- 报告写入失败返回非零，避免把旧报告当成本次成功；迟到回调用活实例阳性对照、旧 `HostSender` 关闭和 token/marker 观察窗口验证。

## 运行

```powershell
# 静态门禁
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# 真实 GPUI 自测：窗口在屏幕外、不抢焦点；结果写到 target/p01-report.json
cargo run -p runba-p01-prototype -- --self-test --report target/p01-report.json

# 人工验证真实输入法：这是唯一会显示窗口的模式
cargo run -p runba-p01-prototype -- --interactive
```

夹具源码在 `fixtures/tsx-plugin`，由 NSH 0.9.0 CLI 预编译；宿主只加载 `dist/v1/bundle.js`、`dist/v2/bundle.js`，不把 JS 编进二进制。仓库已提交这两份 JS，日常复跑不需要安装 `nsh`；只有修改 TSX 后才按下述命令重建。

```powershell
nsh build fixtures/tsx-plugin/App.tsx -o fixtures/tsx-plugin/dist/v1
nsh build fixtures/tsx-plugin/App.v2.tsx -o fixtures/tsx-plugin/dist/v2
```

`fixtures/broken/bundle.js` 故意保留语法错误，用于坏包回退验证。

## 目录

| 路径 | 职责 |
|---|---|
| `crates/p01-prototype/` | P01 原型、真实 GPUI 自测和隔离剪贴板测试 |
| `fixtures/` | 外置 TSX 源码、两版 JS 包和坏包样本 |
| `docs/P01-技术验证.md` | 实测版本、证据、失败根因、许可与未验证边界 |
| `docs/P01-依赖许可.md` | 直接依赖和关键传递依赖许可清单 |

模块边界见[实施计划](../../docs/实施计划.md)第三节；目录落定跟随 P03/P04 验收。

## 文档

- [工作区入口](../../AGENTS.md)
- [实施计划](../../docs/实施计划.md) · [实施进度](../../docs/实施进度.md)
- [界面设计](../../docs/界面设计.md)，参考图见 [ref/](../../ref/)
- [本仓协作约定与工具链](AGENTS.md)
