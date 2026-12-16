<!-- @author kongweiguang -->

<div align="center">
  <img src="docs/assets/readme/icon.png" width="72" height="72" alt="Runba icon" />
  <h1>Runba</h1>
  <p><strong>A native desktop launcher for Windows, Linux and macOS. Find apps by name or pinyin and run plugin commands from the same search box.</strong></p>
  <p>
    <a href="#download-and-install">Download</a> ·
    <a href="#quick-start">Quick start</a> ·
    <a href="#what-you-can-do">Features</a> ·
    <a href="#plugins">Plugins</a> ·
    <a href="#architecture">Architecture</a> ·
    <a href="README.zh-CN.md">简体中文</a>
  </p>
</div>

![Runba in dark mode with a search box above recent and pinned apps and plugin commands](docs/assets/readme/home.png)

## Download and install

Choose your installer from [GitHub Releases](https://github.com/kongweiguang/runba/releases/latest). Each installer includes the launcher and its two helper programs. Plugins are optional.

| Platform | Package | Install |
| --- | --- | --- |
| Windows x64 | `Runba-0.1.0-windows-x64-setup.exe` | Run the installer for your user account. |
| Linux x64 | `Runba-0.1.0-linux-x64.deb` | Run `sudo apt install ./Runba-0.1.0-linux-x64.deb` in the download directory. |
| macOS Apple Silicon | `Runba-0.1.0-macos-arm64.dmg` | Drag Runba.app to Applications. |
| macOS Intel | `Runba-0.1.0-macos-x64.dmg` | Drag Runba.app to Applications. |

**Windows and Linux packages are unsigned. macOS builds use ad-hoc signing only and are not notarized.** Compare the installer’s SHA-256 with `SHA256SUMS.txt` on the same release. If macOS blocks the app after you copy it, verify the download and its source before removing quarantine for Runba alone.

```sh
xattr -dr com.apple.quarantine /Applications/Runba.app
```

## Quick start

1. Open Runba and let it index your local applications.
2. Press <kbd>Alt</kbd> + <kbd>Space</kbd> to bring it back. On macOS use <kbd>Option</kbd> + <kbd>Space</kbd>. If another app uses the shortcut, change it in Settings.
3. Type an app name, select a result with the arrow keys and press <kbd>Enter</kbd>. For example, try `wx` if WeChat is listed as 微信.
4. Open the menu in the top right and choose **Plugin Center → Discover**. Review the calculator’s permissions, install it and type `123*456` to preview the result.

## What you can do

- **Launch apps offline.** Search by name, alias, full pinyin or initials. Pin a favorite or assign a shortcut to open it directly. App search works with every plugin disabled.
- **Work with the clipboard.** Paste text, an image or files to find commands that accept that input. Clipboard history is off by default and requires separate permission.
- **Control access.** Review permission changes on update and revoke access in Settings. Each plugin has its own data directory. The launcher keeps command arguments out of search history.

### Plugins

The [official plugins](https://github.com/kongweiguang/runba-plugins) cover calculations, encoding and decoding, random passwords, JSON editing, QR codes and clipboard history. Install them individually through the [signed marketplace](https://github.com/kongweiguang/runba-market). Runba verifies the catalog signature and package digest before installation. Offline, it keeps the last verified catalog and installed plugins available.

To build your own, use the [SDK and CLI](sdk/README.md). Choose a declarative `action`, a JavaScript or TypeScript `script`, or an `nsh` panel written in TSX. Package it as a `.runba` file and open it in Plugin Center to review the source and permissions before installing.

## Architecture

| Component | Responsibility |
| --- | --- |
| [Desktop host](crates/desktop/) | Rust, GPUI and GPUI Kit render the launcher. The local app index and search engine use SQLite-backed storage. |
| [Plugin manager](crates/plugin-manager/) | Checks host compatibility, permissions and package integrity. A failed activation during an update rolls back to the previous version. |
| [Runtime](crates/nsh-runtime/) | NSH renders TSX panels inside GPUI. A separate [script worker](crates/script-runtime/) runs scripts. Plugins request system operations through the host. |
| [Plugin host](crates/plugin-host/) | Provides the installation bridge for isolated CLI tests. |

## Build from source

Install Rust 1.100.0 and your platform’s native build tools. The [release workflow](.github/workflows/release.yml) lists the Linux development packages. Building the desktop binaries requires no external NSH CLI.

```sh
git clone https://github.com/kongweiguang/runba.git
cd runba
cargo build --release --locked -p runba-desktop -p runba-plugin-host -p runba-script-runtime --bins
cargo xtask smoke
```

Start `target/release/runba` (`runba.exe` on Windows). Local builds without marketplace configuration support local plugin imports. For SDK checks, install Node.js 24 and npm 11, run `npm ci --prefix sdk`, then `cargo xtask check`. Building NSH plugins requires the NSH 0.9.0 CLI.

[User manual](docs/使用手册.md) · [Plugin development guide](docs/插件开发指南.md) · [Release checklist](docs/发行清单.md) (Chinese)

## License

This repository has no project license yet. See the [third-party notices](packaging/notices/) for dependency licenses.
