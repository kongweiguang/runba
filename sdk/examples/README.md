<!-- @author kongweiguang -->

# Runba 插件示例

三个示例分别对应三种运行时与模板，都可在本机离线用 `runba` CLI 完成 check/test/dev/pack/inspect 与隔离安装试验：

| 目录 | 运行时 | 演示重点 |
|---|---|---|
| [`quick-links/`](quick-links/README.md) | `action` | 声明式 `copy-text` / `open-url`，无代码入口 |
| [`word-count/`](word-count/README.md) | `script` | `defineCommand`、`itemsOutput`、隔离存储、命令级权限收窄、自包含 JS |
| [`note-panel/`](note-panel/README.md) | `nsh` | `@runba/sdk/nsh`、`@runba/ui`、真实 `nsh build` 纯 JS 产物 |

## 本地准备

仓库内首次试用先构建 CLI 并提供 `runba` 命令：

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\cli
npm run build
npm link
```

隔离安装试验需要先构建真实宿主安装桥 `runba-plugin-host`（涉及脚本/NSH 健康检查时同时构建 `runba-script-runtime` 提供 `runba-script-worker`）：

```powershell
cd C:\kong\personal-projects\runba\code\runba
cargo build -p runba-plugin-host
```

如果 `nsh` 0.9.0 CLI 不在 `PATH`，为 `nsh`/`note-panel` 设置：

```powershell
$env:RUNBA_NSH_BIN = "C:\path\to\nsh.exe"
```

在仓库内，CLI 会自动从 `sdk/packages/sdk` 与 `sdk/packages/ui` 解析 `@runba/sdk`、`@runba/ui` 并映射进临时 NSH 构建目录，无需联网安装 npm 依赖；生成的独立项目可设置 `RUNBA_SDK_ROOT` / `RUNBA_UI_ROOT` 或正常 `npm install`。

## 安装边界

`runba install <包或目录> --isolated-root <系统临时目录> --yes` 只通过真实 `runba-plugin-host`（默认定位仓库构建产物、`--host-bridge` / `RUNBA_HOST_BRIDGE` 或随安装发行的固定路径）在临时隔离根中做预检/确认/健康检查试验，**不会写入正式 Runba 数据目录，也不会让插件出现在桌面插件中心或启动器搜索**。真实桥缺失时 CLI 明确报错，不会默认用静态参考桥制造成功；`--reference-bridge` 仅用于自动化测试显式选择。正式使用请在桌面 Runba **插件中心**“本地导入”`.runba` 或从市场安装；隔离安装与插件中心正式导入的区别见 [SDK 文档的宿主安装接线契约](../README.md#宿主安装接线契约)。
