<!-- @author kongweiguang -->

# __PLUGIN_NAME__

`script` 运行时最小模板：TypeScript 源码由 `runba build` 打包为自包含全局脚本 `dist/main.js`，在 QuickJS 工作进程中运行；不依赖 Node/DOM/模块加载器，也不包含 `.nshc` 字节码。

## 源码要点

- `src/main.ts` 使用 `@runba/sdk` 的 `defineCommand` 与 `textOutput`。
- `plugin.json` 声明 `runtime: "script"`、`entry: "dist/main.js"`、命令 `count` 与 `storage` 权限。
- 命令只通过 `ctx.host.storage` 读写隔离存储，不直接访问文件或剪贴板。

## 本地开发

在开发套件根目录把 `bin` 加入 `PATH`（或使用 `node <解包目录>/bin/runba.mjs`）。套件 CLI 会自动解析 `@runba/sdk`，无需联网或执行 `npm install`。回到本插件目录后运行：

```powershell
runba check
runba test
runba dev --command count --input "你好 Runba" --once
runba dev --command count --input "秘密" --deny storage --once   # 权限模拟拒绝路径
runba pack
runba inspect dist/__PLUGIN_ID__-0.1.0.runba
```

`runba install` 的隔离安装试验需要外部真实 `runba-plugin-host`（本套件不包含宿主桥）；正式使用请在桌面 Runba 插件中心“本地导入”生成的 `.runba`。
