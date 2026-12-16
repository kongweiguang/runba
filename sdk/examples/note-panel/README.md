<!-- @author kongweiguang -->

# 便签面板示例（nsh）

使用 `@runba/sdk/nsh` 的 `createSDK` 与 `@runba/ui` 的 `Page/TextField/Button/ToastHost` 展示最小界面；所有敏感能力通过唯一 `runba.host` 通道调用，构建由真实 `nsh build` 完成，只保留 JS 入口。

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\cli
npm run build
npm link
$env:RUNBA_NSH_BIN = "C:\path\to\nsh.exe"   # 或把 nsh 0.9.0 放入 PATH
cd ..\..\examples\note-panel
runba check
runba test
runba dev --command panel
runba pack
runba inspect dist/example.runba.note-panel-0.1.0.runba
```

`runba dev` 会重新构建 NSH JS 并提示视图渲染由宿主 NSH 面板完成；终端不会伪造 GPUI 界面。真实安装请通过宿主预检确认；隔离安装试验需先构建真实 `runba-plugin-host` 后执行 `runba install dist/example.runba.note-panel-0.1.0.runba --isolated-root $env:TEMP\runba-trial --yes`（只写系统临时隔离根，不会出现在插件中心；正式使用请在桌面插件中心本地导入）。
