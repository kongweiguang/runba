<!-- @author kongweiguang -->

# 文本统计示例（script）

演示 `@runba/sdk` 的 `defineCommand`、`itemsOutput`、`copyTextAction`、隔离存储与命令级权限收窄：

- 清单声明 `storage` 与 `clipboard.write`；
- 命令 `summarize` 的 `permissions` 只保留 `storage`，剪贴板写入仅作为结果动作由宿主执行；
- `runba build/check/test/pack` 不依赖 Node 运行时，构建产物是自包含全局 JS。

先把套件 `bin` 加入 `PATH`（或使用 `node <解包目录>/bin/runba.mjs`），然后在本目录运行：

```powershell
runba check
runba test
runba dev --command summarize --input "Runba 文本 示例" --once
runba pack
runba inspect dist/example.runba.word-count-1.0.0.runba
```

隔离安装试验需外部真实 `runba-plugin-host`；正式使用请在 Runba 插件中心“本地导入”该包。
