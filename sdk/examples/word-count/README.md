<!-- @author kongweiguang -->

# 文本统计示例（script）

演示 `@runba/sdk` 的 `defineCommand`、`itemsOutput`、`copyTextAction`、隔离存储与命令级权限收窄：

- 清单声明 `storage` 与 `clipboard.write`；
- 命令 `summarize` 的 `permissions` 只保留 `storage`，剪贴板写入仅作为结果动作由宿主执行；
- `runba build/check/test/pack` 不依赖 Node 运行时，构建产物是自包含全局 JS。

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\cli
npm run build
npm link
cd ..\..\examples\word-count
runba check
runba test
runba dev --command summarize --input "Runba 文本 示例"
runba pack
runba inspect dist/example.runba.word-count-0.1.0.runba
# 隔离安装试验（需先构建真实 runba-plugin-host；只写系统临时根）
runba install dist/example.runba.word-count-0.1.0.runba --isolated-root $env:TEMP\runba-trial --yes
```

隔离安装不会进入桌面插件中心或正式数据目录；正式使用请在插件中心“本地导入”该包。
