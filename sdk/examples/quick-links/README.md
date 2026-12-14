<!-- @author kongweiguang -->

# 快捷链接示例（action）

声明式 `action` 插件示例：不需要脚本入口或构建产物，仅由宿主执行 `copy-text` 与 `open-url`。

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\cli
npm run build
npm link
cd ..\..\examples\quick-links
runba check
runba test
runba dev --command copy
runba pack
runba inspect dist/example.runba.quick-links-1.0.0.runba
# 隔离安装试验（需先构建真实 runba-plugin-host；只写系统临时根）
runba install dist/example.runba.quick-links-1.0.0.runba --isolated-root $env:TEMP\runba-trial --yes
```

隔离安装不会进入桌面插件中心或正式数据目录；正式使用请在插件中心“本地导入”该包。
