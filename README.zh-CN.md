<!-- @author kongweiguang -->

<div align="center">
  <img src="docs/assets/readme/icon.png" width="72" height="72" alt="Runba 图标" />
  <h1>Runba</h1>
  <p><strong>适用于 Windows、Linux 和 macOS 的原生桌面启动器。用名称或拼音找应用，在同一个搜索框里运行插件命令。</strong></p>
  <p>
    <a href="#下载与安装">下载</a> ·
    <a href="#快速上手">快速上手</a> ·
    <a href="#常用功能">功能</a> ·
    <a href="#插件">插件</a> ·
    <a href="#架构">架构</a> ·
    <a href="README.md">English</a>
  </p>
</div>

![Runba 深色首页，搜索框下方依次是最近使用和已固定的应用与插件命令](docs/assets/readme/home.png)

## 下载与安装

从 [GitHub Releases](https://github.com/kongweiguang/runba/releases/latest) 下载适合你电脑的安装包。安装包包含主程序和两个辅助程序，插件按需安装。

| 平台 | 安装包 | 安装方法 |
| --- | --- | --- |
| Windows x64 | `Runba-0.1.0-windows-x64-setup.exe` | 运行安装程序，安装到当前用户目录。 |
| Linux x64 | `Runba-0.1.0-linux-x64.deb` | 在下载目录运行 `sudo apt install ./Runba-0.1.0-linux-x64.deb`。 |
| macOS Apple Silicon | `Runba-0.1.0-macos-arm64.dmg` | 将 Runba.app 拖到“应用程序”。 |
| macOS Intel | `Runba-0.1.0-macos-x64.dmg` | 将 Runba.app 拖到“应用程序”。 |

**Windows 和 Linux 安装包未签名。macOS 仅使用 ad-hoc 签名，未公证。** 请将安装包的 SHA-256 与同一发布页的 `SHA256SUMS.txt` 对照。如果 macOS 仍阻止打开应用，请先确认来源可信且摘要一致，再仅对 Runba 解除隔离。

```sh
xattr -dr com.apple.quarantine /Applications/Runba.app
```

## 快速上手

1. 打开 Runba，等待本机应用索引完成。
2. 按 <kbd>Alt</kbd> + <kbd>Space</kbd> 唤起窗口，macOS 使用 <kbd>Option</kbd> + <kbd>Space</kbd>。如有冲突，可在设置中更换快捷键。
3. 输入应用名称，按方向键选择，回车打开。例如，微信的中文条目可以用 `wx` 搜到。
4. 在右上角菜单打开「插件中心 → 发现」，查看权限并安装计算稿纸。在搜索框输入 `123*456` 即可预览结果。

## 常用功能

- **离线启动应用**　支持名称、别名、全拼和拼音首字母搜索。常用项目可以固定到首页或绑定独立快捷键。关闭所有插件后仍能搜索、启动应用。
- **处理粘贴内容**　粘贴文字、图片或文件后，搜索框会匹配能处理这些内容的命令。剪贴板历史默认关闭，启用前需单独授权。
- **管理权限和数据**　更新前可查看权限变化，在设置中撤销授权。各插件独立保存数据，启动器的搜索历史不记录命令参数正文。

### 插件

六款[官方插件](https://github.com/kongweiguang/runba-plugins)包括计算稿纸、编码小助手、随机密码、JSON 编辑器、二维码工具和剪贴板历史。在[签名市场](https://github.com/kongweiguang/runba-market)逐个安装时，Runba 会核验目录签名和插件包摘要。断网后仍可查看上次验证通过的目录，使用已安装的插件。

用 [SDK 和 CLI](sdk/README.md) 开发外置插件时，可以选择声明式 `action`、JavaScript 或 TypeScript `script`，以及用 TSX 编写的 `nsh` 面板。将插件打包为 `.runba` 文件，在插件中心打开，核对来源和权限后即可安装。

## 架构

| 组件 | 职责 |
| --- | --- |
| [桌面宿主](crates/desktop/) | 使用 Rust、GPUI 和 GPUI Kit 渲染启动器，通过本地应用索引和 SQLite 存储支持搜索。 |
| [插件管理器](crates/plugin-manager/) | 检查宿主兼容性、权限和包完整性。更新激活失败时回滚到旧版本。 |
| [运行时](crates/nsh-runtime/) | NSH 在 GPUI 内渲染 TSX 面板，脚本由独立的[工作进程](crates/script-runtime/)执行。插件通过宿主请求系统能力。 |
| [插件宿主](crates/plugin-host/) | 为 CLI 隔离安装测试提供宿主桥。 |

## 从源码构建

准备 Rust 1.100.0 和平台原生构建工具。Linux 所需开发包见[发版工作流](.github/workflows/release.yml)。编译桌面程序无需外部 NSH CLI。

```sh
git clone https://github.com/kongweiguang/runba.git
cd runba
cargo build --release --locked -p runba-desktop -p runba-plugin-host -p runba-script-runtime --bins
cargo xtask smoke
```

运行 `target/release/runba`，Windows 下运行 `runba.exe`。未配置市场的本地构建支持本地导入插件。检查 SDK 需准备 Node.js 24 和 npm 11，依次运行 `npm ci --prefix sdk` 和 `cargo xtask check`。构建 NSH 插件另需 NSH 0.9.0 CLI。

[使用手册](docs/使用手册.md) · [插件开发指南](docs/插件开发指南.md) · [发行清单](docs/发行清单.md)

## 许可证

本项目采用 [MIT 许可证](LICENSE)。依赖组件的许可信息见[第三方许可材料](packaging/notices/)。
