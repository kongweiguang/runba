<!-- @author kongweiguang -->

# __PLUGIN_NAME__

`nsh` 运行时最小模板：`App.tsx` 通过 `@runba/sdk/nsh` 调用受控宿主方法，界面组件来自 `@runba/ui`，由真实 `nsh build` 生成 `dist/main.js` 纯 JS。

## 源码要点

- `nsh.json` 的 `capabilities.host` 只允许 `runba.host`，不启用 NSH 原生剪贴板/文件/网络能力。
- `App.tsx` 使用 `createSDK({ permissions: ["storage", "clipboard.write"] })`，所有宿主调用都走 v1 `runba.host` 信封。
- `runba check/build/test/pack` 调用真实 `nsh build`，只保留 JS 入口，排除 `bundle.nshc`、`.map`、`app.json` 等非包文件。

## 本地开发

在开发套件根目录把 `bin` 加入 `PATH`（或使用 `node <解包目录>/bin/runba.mjs`）。`nsh` 构建需要真实 **nsh 0.9.0** CLI：把它加入 `PATH`，或设置 `RUNBA_NSH_BIN`：

```powershell
$env:RUNBA_NSH_BIN = "C:\path\to\nsh.exe"
```

回到本插件目录后运行：

```powershell
runba check
runba test
runba dev --command panel --once   # 重新构建 NSH JS；视图渲染由宿主面板完成
runba pack
runba inspect dist/__PLUGIN_ID__-0.1.0.runba
```

`runba dev` 对 `view` 命令只验证真实 `nsh build` 产物与热重载，不在终端假装渲染界面；真实界面、焦点、中文输入法与剪贴板写入需在宿主 NSH 面板验收。`runba install` 的隔离安装试验需要外部真实 `runba-plugin-host`；正式使用请在桌面 Runba 插件中心“本地导入”生成的 `.runba`。
