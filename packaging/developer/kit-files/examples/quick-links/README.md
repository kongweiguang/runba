<!-- @author kongweiguang -->

# 快捷链接示例（action）

声明式 `action` 插件示例：不需要脚本入口或构建产物，仅由宿主执行 `copy-text` 与 `open-url`。先把套件 `bin` 加入 `PATH`（或使用 `node <解包目录>/bin/runba.mjs`），然后在本目录运行：

```powershell
runba check
runba test
runba dev --command copy --once
runba pack
runba inspect dist/example.runba.quick-links-1.0.0.runba
```

隔离安装试验需外部真实 `runba-plugin-host`（`runba install ... --isolated-root <系统临时目录> --yes`）；正式使用请在 Runba 插件中心“本地导入”该包。
