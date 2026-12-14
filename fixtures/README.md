<!-- @author kongweiguang -->

# P01 外置 TSX 夹具

这里是宿主之外维护的插件源，不是宿主的一部分。宿主只读取编译后的 `bundle.js`，不会把 TSX 或 JS 编进 Rust 二进制。

| 路径 | 用途 |
|---|---|
| `tsx-plugin/App.tsx` | v1：基础外壳、主题读取、剪贴板、超时、hold、中文输入 |
| `tsx-plugin/App.v2.tsx` | v2：同样能力，`variant=v2`，提交值加 `v2:` 前缀，证明换包后行为确实变化 |
| `tsx-plugin/dist/v1/bundle.js`、`dist/v2/bundle.js` | 宿主实际从磁盘加载的 JS 源码 |
| `broken/bundle.js` | 故意语法错误，用于坏包回退 |

## 生成

需要 NSH 0.9.0 CLI（本机临时安装在 `%TEMP%`，不写入仓库或系统配置）：

```powershell
nsh build fixtures/tsx-plugin/App.tsx -o fixtures/tsx-plugin/dist/v1
nsh build fixtures/tsx-plugin/App.v2.tsx -o fixtures/tsx-plugin/dist/v2
```

生成器还会写出 `.nshc`、source map、`app.json`、`capabilities.json` 和 `.nsh/`；仓库只保留宿主会用到的 `bundle.js`，其余由根 `.gitignore` 排除。`nsh.json` 的 `capabilities` 是声明集（含 `clipboard: true` 和 `not.granted`），Rust 侧的 `granted` 会收窄掉 `not.granted` 并关闭剪贴板；不要给它加回 `host: ["*"]`。

改动 TSX 后必须重新生成两份 `bundle.js` 并一起提交；自测读取的是磁盘文件，不会在运行时编译 TSX。

夹具路径可以用环境变量 `RUNBA_P01_FIXTURES` 指向另一份根目录；否则按当前目录的 `fixtures`、再由 crate 目录回退。
