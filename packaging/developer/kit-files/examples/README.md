<!-- @author kongweiguang -->

# Runba 插件示例

三个示例分别对应三种运行时与模板，都可在开发套件解包目录内离线使用套件 CLI 完成 check/test/dev/pack/inspect：

| 目录 | 运行时 | 演示重点 |
|---|---|---|
| [`quick-links/`](quick-links/README.md) | `action` | 声明式 `copy-text` / `open-url`，无代码入口 |
| [`word-count/`](word-count/README.md) | `script` | `defineCommand`、`itemsOutput`、隔离存储、命令级权限收窄、自包含 JS |
| [`note-panel/`](note-panel/README.md) | `nsh` | `@runba/sdk/nsh`、`@runba/ui`、真实 `nsh build` 纯 JS 产物 |

## 本地准备

在开发套件根目录把 `bin` 加入 `PATH`（或直接使用 `node <解包目录>/bin/runba.mjs`）。CLI 会自动定位套件内的 `@runba/sdk` 与 `@runba/ui`，无需联网安装依赖。`nsh` 示例需要真实 `nsh 0.9.0` CLI：

```powershell
$env:RUNBA_NSH_BIN = "C:\path\to\nsh.exe"   # 或把 nsh 0.9.0 放入 PATH
```

## 安装边界

`runba install <包或目录> --isolated-root <系统临时目录> --yes` 只通过外部真实 `runba-plugin-host` 在临时隔离根中做预检/确认/健康检查试验，不会写入正式 Runba 数据目录，也不会让插件出现在桌面插件中心或启动器搜索。本套件不包含宿主桥，缺失时 CLI 明确报 `host-bridge-unavailable`；`--reference-bridge` 仅用于自动化测试显式选择。正式使用请在桌面 Runba 插件中心“本地导入”`.runba` 或从市场安装。
