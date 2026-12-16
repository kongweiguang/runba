<!-- @author kongweiguang -->

# `create-runba-plugin` 0.1.0

`npm create runba-plugin` 脚手架：离线生成 `action`、`script`、`nsh` 三类最小 Runba 插件项目，不联网、不安装依赖、不执行发布。

## 使用

```powershell
# 在仓库内离线试用：先构建本包
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\create-runba-plugin
npm run typecheck
npm run build
node dist\cli.js ..\..\tmp-demo --template script

# 发布后标准用法（npm create 会解析 create-runba-plugin 包名）
npm create runba-plugin my-plugin -- --template script
npm create runba-plugin my-panel -- --template nsh --id dev.example.my-panel
npm create runba-plugin my-links -- --template action --name "快捷链接"
```

参数：

| 选项 | 说明 |
|---|---|
| `-t, --template <action\|script\|nsh>` | 模板；非交互环境必填 |
| `--name <显示名>` | `plugin.json` 的 `name`，默认由目录名生成 |
| `--id <插件ID>` | 反向域名插件 ID，默认 `dev.runba.<目录名>`；必须符合 v1 ID 正则与 3–64 长度 |
| `--description <描述>` | 单行 1–512 字符，默认“使用 Runba 模板创建的插件” |
| `--author <作者>` | 1–64 字符，默认 `Runba Developer` |
| `--force` | 目标目录非空时允许覆盖模板同名文件；**不会删除用户已有其它文件** |
| `--json` | 输出 `{ok:true,command:"create-runba-plugin",...}` 结果 |
| `--list` | 列出三类模板 |
| `--help`, `--version` | 帮助与版本 |

目录名默认转换规则：转为小写连字符 npm 包名与 `dev.runba.<slug>` 插件 ID；非空目标目录未传 `--force` 以退出码 1 拒绝；未知模板或缺少非交互必需参数退出码 2。

## 模板

模板源只在 `sdk/templates/` 维护一份；本包构建时由 `scripts/build.mjs` 复制到 `dist/templates/` 随 `npm pack` 分发。

| 模板 | 内容 |
|---|---|
| `action` | 声明式 `copy-text`/`open-url` 清单、README、测试与图标，无入口代码 |
| `script` | `src/main.ts` 使用 `@runba/sdk` 的 `defineCommand`/`textOutput` 与 `storage`；`dist/main.js` 由 CLI 打包为自包含全局 JS |
| `nsh` | `App.tsx` 使用 `@runba/sdk/nsh` 的 `createSDK` 与 `@runba/ui` 组件；`nsh.json` 仅开放 `runba.host`；由真实 `nsh build` 生成 JS |

生成后的项目脚本（`dev/check/build/test/pack/inspect`）调用本地 `runba` CLI；在仓库内可先在 `sdk/packages/cli` 执行 `npm run build && npm link`，并在主仓执行 `cargo build -p runba-plugin-host` 提供真实宿主安装桥。模板的 `package.json` 声明 `@runba/sdk`/`@runba/ui` 依赖；仓库内离线构建由 CLI 从 `sdk/packages/{sdk,ui}` 解析，独立环境可用 `npm install` 或设置 `RUNBA_SDK_ROOT`/`RUNBA_UI_ROOT`。

生成项目的 `runba install` 只做系统临时隔离根安装试验：默认定位真实 `runba-plugin-host`，缺失时明确报 `host-bridge-unavailable`，不会默认回落静态参考桥；`--reference-bridge` 仅供自动化测试显式选择。正式使用请在桌面 Runba 插件中心本地导入生成的 `.runba` 或从市场安装，隔离安装不会出现在插件中心/正式注册表。

## 构建与验证

```powershell
cd C:\kong\personal-projects\runba\code\runba\sdk\packages\create-runba-plugin
npm run typecheck
npm run build
npm test             # 4 项：三模板生成、非空保护、非法输入、列表/版本
npm run pack:check   # npm pack 后离线安装 tarball，通过 bin 生成三类模板
```

## 边界

- 只生成源项目，不自动执行 `npm install`、构建、打包、提交或发布。
- 不生成 `.nshc` 字节码；NSH 模板产物只经 `runba` CLI 调用真实 `nsh build` 生成纯 JS。
- 生成项目只包含系统临时目录测试与本地 CLI 使用说明；隔离安装需真实 `runba-plugin-host`，正式使用请通过桌面插件中心本地导入/市场安装，脚手架不写任何真实数据目录。
