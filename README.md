# @author kongweiguang

# Runba

跨平台桌面启动器与插件宿主：快捷键唤起、输入几个字母、回车启动，关闭全部外置插件后仍然完整可用。

**仓态**：P00、P01、P02、P03 已验收（P01 `1faed69`、P03 `e6e2fe8`）。P04 核心骨架由 P04a 实施、工程命令由 P04x 实施，**待主控独立复跑验收**；不提前实现 P05/P06/P09。当前工作区包含 P01 原型、P03 协议契约、P04 七个产品 crate（`domain`、`application`、`platform`、`infrastructure`、`plugin-runtime`、`ui`、`desktop`）及纯 std `xtask`。

## P04 核心工程骨架

- 模块边界与依赖方向见 [核心工程骨架（P04）](docs/架构.md)：领域层只含生命周期与代次纯逻辑；应用层定义执行器、计时器、平台和插件运行时端口并编排任务取消/超时/过期；`desktop` 是唯一组合根，创建并关闭共享 Tokio 运行时。
- 产品包 `runba-desktop` 产出二进制 `runba`，支持 `--version`、`--smoke`、`--help` 和无参数启动退出；Windows 复用 P01 已验证的 Common Controls v6 宿主清单。
- `--smoke` 不显示窗口，使用系统临时目录下的一次性隔离目录，真实验证启动、共享 Tokio 任务、故障/取消/超时/过期代次、删除隔离目录、插件旧回调拒绝与重复退出幂等。任何检查失败返回非零退出码。
- 已运行的全量门禁和真实证据见主控验收记录；P05、P06、P09、P11–P13 的后续入口在架构文档中列出，当前没有提前实现平台能力、正式存储、GPUI 窗口或插件执行。

## P03 协议 v1

- 唯一结构来源是 `sdk/schema/v1/runba.schema.json`；权限与宿主方法目录在 `sdk/data/v1/`。生成器 `sdk/scripts/generate.mjs` 确定性生成 Rust 与 TypeScript 类型，并把同一份 schema 嵌入两侧校验器。
- 冻结范围：应用/搜索结果、命令请求/成功/错误/取消、上下文与资源句柄、`action`/`script`/`nsh` 清单（含 nsh instantEntry 与命令级权限收窄）、权限粒度与来源约束、请求绑定的 SDK 宿主调用、主题/剪贴板最小事件、市场 catalog v1（含 yanked 与清单交叉一致性）。
- 278 条共享正反例（78 有效、200 无效）由 Rust 与 TypeScript 测试共同读取；无效样例声明期望错误码。生成物有摘要和逐字节漂移检查。
- 对接与变更策略见[契约 v1](docs/契约v1.md)，SDK 使用说明见 [sdk/README.md](sdk/README.md)。本版不实现运行时、安装事务、签名和真实市场。

## P01 验证结果

- 工具链：项目级 **Rust 1.100.0**。计划中的 1.98.1 无法编译 GPUI Kit 0.13.0 的传递依赖 `gpui-pre-macros 0.3.16`（使用当时未稳定的 `trim_prefix_suffix`），实测 1.100.0 可编译；完整证据见 [P01 技术验证](docs/P01-技术验证.md)。
- 依赖基线：`gpui-kit 0.13.0`（关闭默认特性，显式启用 `gpui-fast`）、`gpui-fast 0.1.22`、`nsh-platform-gpui 0.9.0`；实际构建只解析出一套 `gpui-fast`，没有混入第二套 GPUI 类型。
- 原型从磁盘加载同一夹具目录的两版 TSX 编译出的 v1/v2 JS 源码包，真实走通 AppView、实例级 HostChannel、主题、中文文本输入、焦点恢复、逐名 host 拒绝、超时、热替换、迟到回调拒绝、坏包回退和反复释放。
- 剪贴板允许/拒绝全部在 Headless 的 `MemoryClipboard` 隔离通道验证，声明来自 `nsh.json`、授予由宿主收窄；不读取或写入真实系统剪贴板。
- 报告写入失败返回非零，避免把旧报告当成本次成功；迟到回调用活实例阳性对照、旧 `HostSender` 关闭和 token/marker 观察窗口验证。

## 运行

```powershell
# P04 产品二进制：版本、无窗口隔离冒烟、默认启动退出
cargo run --locked -p runba-desktop --bin runba -- --version
cargo run --locked -p runba-desktop --bin runba -- --smoke
cargo run --locked -p runba-desktop --bin runba --

# 工程入口（P04x；smoke 转交上面的 --smoke）
cargo xtask check
cargo xtask smoke

# 静态门禁
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# SDK：生成漂移、类型检查、样例/单元测试和构建
cd sdk
npm ci
npm run check
npm run typecheck
npm test
npm run build

# 真实 GPUI 自测：窗口在屏幕外、不抢焦点；结果写到 target/p01-report.json
cd ..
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
| `crates/contracts/` | P03 协议 v1：生成类型、schema 解释器、语义校验和共享样例测试 |
| `crates/domain/` | P04 领域纯逻辑：生命周期阶段与代次规则 |
| `crates/application/` | P04 应用层：端口定义、任务取消/超时、过期过滤与退出清理编排 |
| `crates/platform/` | P04 平台适配入口：当前目标平台信息探测 |
| `crates/infrastructure/` | P04 基础设施适配：共享 Tokio 执行器、计时器与隔离工作目录 |
| `crates/plugin-runtime/` | P04 插件运行时生命周期与实例代次守卫 |
| `crates/ui/` | P04 界面呈现边界：错误原因、实际状态与恢复操作 |
| `crates/desktop/` | P04 唯一组合根与 `runba` 二进制（`runba-desktop`） |
| `crates/xtask/` | P04x 纯 std 工程命令入口 |
| `sdk/` | JSON Schema/数据目录、Rust+TS 生成器、TypeScript 契约与测试 |
| `fixtures/` | P01 外置 TSX 源码、两版 JS 包和坏包样本 |
| `docs/P01-技术验证.md` | P01 实测版本、证据、失败根因、许可与未验证边界 |
| `docs/P01-依赖许可.md` | P01 直接依赖和关键传递依赖许可清单 |
| `docs/契约v1.md` | P03 协议边界、字段规则、错误码和变更策略 |
| `docs/架构.md` | P04 模块边界、共享执行器、任务/退出语义和后续入口 |

模块边界同时见[实施计划](../../docs/实施计划.md)第三节与[架构说明](docs/架构.md)；P04 仍待主控独立复跑验收。

## 文档

- [工作区入口](../../AGENTS.md)
- [实施计划](../../docs/实施计划.md) · [实施进度](../../docs/实施进度.md)
- [P03 契约 v1](docs/契约v1.md) · [SDK](sdk/README.md)
- [P04 核心工程骨架](docs/架构.md)
- [界面设计](../../docs/界面设计.md)，参考图见 [ref/](../../ref/)
- [本仓协作约定与工具链](AGENTS.md)
