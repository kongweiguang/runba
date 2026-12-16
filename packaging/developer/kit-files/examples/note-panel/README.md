<!-- @author kongweiguang -->

# 便签面板示例（nsh）

使用 `@runba/sdk/nsh` 的 `createSDK` 与 `@runba/ui` 的 `Page/TextField/Button/ToastHost` 展示最小界面；所有敏感能力通过唯一 `runba.host` 通道调用，构建由真实 `nsh build` 完成，只保留 JS 入口。

先把套件 `bin` 加入 `PATH`（或使用 `node <解包目录>/bin/runba.mjs`），并准备真实 `nsh 0.9.0` CLI：

```powershell
$env:RUNBA_NSH_BIN = "C:\path\to\nsh.exe"   # 或把 nsh 0.9.0 放入 PATH
cd <解包目录>\sdk\examples\note-panel
runba check
runba test
runba dev --command panel --once
runba pack
runba inspect dist/example.runba.note-panel-0.1.0.runba
```

`runba dev` 会重新构建 NSH JS 并提示视图渲染由宿主 NSH 面板完成；终端不会伪造界面。隔离安装试验需外部真实 `runba-plugin-host`，正式使用请在桌面插件中心本地导入。
