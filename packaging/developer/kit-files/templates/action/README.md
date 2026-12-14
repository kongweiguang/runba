<!-- @author kongweiguang -->

# __PLUGIN_NAME__

`action` 运行时最小模板：不执行代码，只由宿主执行清单声明的受控动作（`copy-text` 或 `open-url`）。

## 命令

- `copy`：复制问候语到剪贴板（`copy-text`）。
- `open`：用系统浏览器打开 Runba 官网（`open-url`）。

## 本地开发

在开发套件根目录把 `bin` 加入 `PATH`（或使用 `node <解包目录>/bin/runba.mjs`），回到本插件目录后运行：

```powershell
runba check
runba test
runba dev --command copy --once
runba pack
runba inspect dist/__PLUGIN_ID__-1.0.0.runba
```

`runba install` 的隔离安装试验需要外部真实 `runba-plugin-host`（本套件不包含宿主桥）；正式使用请在桌面 Runba 插件中心“本地导入”生成的 `.runba`。

`action` 运行时不申请任何宿主权限，也不含 `entry` 或 `dist` 产物。需要代码逻辑时请改用 `script` 或 `nsh` 模板。
