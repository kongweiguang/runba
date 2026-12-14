<!-- @author kongweiguang -->

# __PLUGIN_NAME__

`script` 运行时最小模板：TypeScript 源码由 `runba build` 打包成自包含全局脚本 `dist/main.js`，在 P12 QuickJS 工作进程中运行；不依赖 Node/DOM/模块加载器，也不包含 `.nshc` 字节码。

## 源码要点

- `src/main.ts` 使用 `@runba/sdk` 的 `defineCommand` 与 `textOutput`。
- `plugin.json` 声明 `runtime: "script"`、`entry: "dist/main.js"`、命令 `count` 与 `storage` 权限。
- 命令只通过 `ctx.host.storage` 读写隔离存储，不直接访问文件或剪贴板。

## 本地开发

在仓库中先构建并链接本地 CLI，并构建真实宿主安装桥（本机无需联网发布）：

```powershell
cd C:\kong\personal-projects\runba\code\runba
cargo build -p runba-plugin-host
cd sdk\packages\cli
npm run build
npm link
```

回到插件目录后运行：

```powershell
runba check
runba test
runba dev --command count --input "你好 Runba"
runba dev --command count --input "秘密" --deny storage   # 权限模拟拒绝
runba pack
runba inspect dist/__PLUGIN_ID__-1.0.0.runba
# 隔离安装试验（先在主仓构建真实 runba-plugin-host；只写系统临时根）
runba install dist/__PLUGIN_ID__-1.0.0.runba --isolated-root $env:TEMP\runba-trial --yes
```

`runba install` 是临时隔离根中的安装试验，不会出现在真实启动器或插件中心；正式使用请在桌面 Runba 插件中心“本地导入”生成的 `.runba`。真实宿主桥缺失时 CLI 会报 `host-bridge-unavailable`，不会默认使用静态参考桥。
