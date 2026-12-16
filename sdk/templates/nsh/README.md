<!-- @author kongweiguang -->

# __PLUGIN_NAME__

`nsh` 运行时最小模板：`App.tsx` 通过 `@runba/sdk/nsh` 调用受控宿主方法，界面组件来自 `@runba/ui`，由真实 `nsh build` 生成 `dist/main.js` 纯 JS。

## 源码要点

- `nsh.json` 的 `capabilities.host` 只允许 `runba.host`，不启用 NSH 原生剪贴板/文件/网络能力。
- `App.tsx` 使用 `createSDK({ permissions: ["storage", "clipboard.write"] })`，所有宿主调用都走 v1 `runba.host` 信封。
- `runba build/pack/test` 调用真实 `nsh build`，只保留 JS 入口，忽略并排除 `bundle.nshc`、`.map`、`app.json` 等非包文件。

## 本地开发

在仓库中先构建并链接本地 CLI，并构建真实宿主安装桥（本机无需联网发布）：

```powershell
cd C:\kong\personal-projects\runba\code\runba
cargo build -p runba-plugin-host
cd sdk\packages\cli
npm run build
npm link
# 如果 nsh 0.9.0 CLI 未在 PATH 中，设置 RUNBA_NSH_BIN 指向可执行文件
$env:RUNBA_NSH_BIN = "C:\path\to\nsh.exe"
```

回到插件目录后运行：

```powershell
runba check
runba test
runba dev --command panel    # 重新构建 NSH JS；视图渲染由宿主 NSH 面板验收
runba pack
runba inspect dist/__PLUGIN_ID__-0.1.0.runba
# 隔离安装试验（先构建真实 runba-plugin-host；只写系统临时根）
runba install dist/__PLUGIN_ID__-0.1.0.runba --isolated-root $env:TEMP\runba-trial --yes
```

`runba install` 是临时隔离根中的安装试验，不会出现在真实启动器或插件中心；正式使用请在桌面 Runba 插件中心“本地导入”生成的 `.runba`。真实宿主桥缺失时 CLI 会报 `host-bridge-unavailable`，不会默认使用静态参考桥。

## 说明

`runba dev` 对 `view` 命令只验证真实 `nsh build` 产物与热重载，不在终端假装渲染 GPUI；真实界面与剪贴板写入需由宿主 NSH 面板加载后验收。
