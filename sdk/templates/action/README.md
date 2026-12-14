<!-- @author kongweiguang -->

# __PLUGIN_NAME__

`action` 运行时最小模板：不执行任何代码，只由宿主执行清单声明的受控动作（复制文本或打开 HTTPS 链接）。

## 命令

- `copy`：复制问候语到剪贴板（`copy-text`）。
- `open`：用系统浏览器打开 Runba 官网（`open-url`）。

## 本地开发

在仓库中先构建并链接本地 CLI，并构建真实宿主安装桥：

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
runba dev --command copy
runba pack
runba inspect dist/__PLUGIN_ID__-1.0.0.runba
# 隔离安装试验（先在主仓构建真实 runba-plugin-host；只写系统临时根）
runba install dist/__PLUGIN_ID__-1.0.0.runba --isolated-root $env:TEMP\runba-trial --yes
```

`runba install` 是临时隔离根中的安装试验，不会出现在真实启动器或插件中心；正式使用请在桌面 Runba 插件中心“本地导入”生成的 `.runba`。真实宿主桥缺失时 CLI 会报 `host-bridge-unavailable`，不会默认使用静态参考桥。

`action` 运行时不申请任何宿主权限，也不含 `entry` 或 `dist` 产物。需要代码逻辑时请改用 `script` 或 `nsh` 模板。
