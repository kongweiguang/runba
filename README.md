# Runba

跨平台桌面启动器与插件宿主：快捷键唤起、输入几个字母、回车启动，关闭全部外置插件后仍然完整可用。

**仓态快照（P00 初始化，2026-12-14）**：初始化交付时仓内只有本说明、`AGENTS.md` 和 `.gitignore`，没有实现代码、依赖清单、锁文件或提交。真实状态以本仓 Git 记录和工作区为准；下文目录与技术方向都是待建计划。

## 计划结构（待建）

| 路径 | 计划职责 |
|---|---|
| `crates/` | `domain`、`application`、`platform`、`infrastructure`、`plugin-runtime`、`ui`、`desktop`、`xtask` |
| `sdk/` | 协议 Schema、TS 类型、`@runba/ui`、CLI、模板与示例 |
| `tests/` | 契约、集成、真实窗口与发行包分层测试 |

模块边界见[实施计划](../../docs/实施计划.md)第三节；目录落定跟随 P01、P03、P04 验收。

## 技术方向

Rust、GPUI、GPUI Kit、NSH、Tokio、SQLite，Edition 2024；首轮组合见实施计划第三节。依赖版本以 P01 的构建验证结论为准，验证结果记入进度表，不在说明文件里预设。

## 文档

- [工作区入口](../../AGENTS.md)
- [实施计划](../../docs/实施计划.md) · [实施进度](../../docs/实施进度.md)
- [界面设计](../../docs/界面设计.md)，参考图见 [ref/](../../ref/)
- [本仓协作约定与 P00 工具链快照](AGENTS.md)
