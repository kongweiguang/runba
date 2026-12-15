@author kongweiguang

Runba 1.0 — Windows
===================

简体中文
--------
安装版
- 从开始菜单的 Runba 快捷方式或安装目录中的 runba.exe 启动。
- 只安装主程序，不预装插件，也不附带测试数据或测试密钥。
- 运行时只需同目录的 runba.exe、runba-script-worker.exe、runba-plugin-host.exe 与标准 Windows 组件；缺少 VCRUNTIME140.dll 时安装程序会给出微软官方 Visual C++ 2015–2022 Redistributable 下载页面，不会自动下载或打包运行库。
- 安装版数据位于当前用户的 %APPDATA%\Runba（config、data）和 %LOCALAPPDATA%\Runba（cache、logs）。
- 卸载默认保留用户数据。交互卸载时仅在安装模式证明完整且有效时询问是否同时删除；静默卸载只有显式 /CLEARDATA=1 且证明有效才会清除。证明缺失、损坏、冲突或目标路径含重解析点时一律拒绝清除。
- 安装版为当前用户登记 .runba 文件“打开方式”（ProgID、OpenWithProgids、Applications 与 Capabilities），不写 .runba 默认值或 UserChoice，也不覆盖用户已有选择；卸载仅删除 Runba 自己的注册项/空键，不删除其他程序的打开方式或用户选择。
- 安装与卸载为当前用户级别，不需要管理员权限，也不修改系统环境变量。

插件与市场状态
- 当前正式市场站点与公钥尚未配置，插件中心不会从正式市场下载目录或插件；六款官方工具尚不能通过正式市场获取。
- 原版官方保留 ID 的本地插件包会被拒绝导入（official-id-takeover），需等待正式签名市场配置后从受信目录安装。
- 第三方本地包可进入预检与权限确认流程，但受来源、平台兼容性与权限限制；不要求也不预装任何插件。

便携版
- 将空普通文件 Runba.portable 放在 runba.exe 同级目录即可启用便携模式；便携 ZIP 已包含该空文件，请保持其无内容且不要替换为目录、符号链接或重解析点。
- 启动后使用同级 data\runba-production\ 下的 Production 存储（config、data、cache、logs），不修改 APPDATA/LOCALAPPDATA 等环境变量，并保持真实系统索引与 Production 权限绑定。
- 缺少 Runba.portable 时按安装版普通用户目录运行；标记不可写、非空、是目录或重解析点时会在启动平台前明确报错，不会静默回落正式目录。
- 便携版与测试模式不写注册表、安装信息或卸载项；删除整个解压目录即可移除程序与便携数据。

校验与签名
- 解压后可用 SHA256SUMS.txt 校验 runba.exe、runba-script-worker.exe、runba-plugin-host.exe、Runba.portable 与 README.txt。
- 未经过正式签名门禁的构建请视为本地测试产物；正式签名与时间戳由独立门禁验证，不得把未签名构建称为已签名发行版。

English
-------
Installed build
- Start from the Runba Start Menu shortcut or run runba.exe in the installation folder.
- Only the main program is installed. No plugins, test data, or test keys are bundled.
- Runtime files are runba.exe, runba-script-worker.exe, and runba-plugin-host.exe in the same folder, plus standard Windows components. If VCRUNTIME140.dll is missing, Setup points to Microsoft's official Visual C++ 2015-2022 Redistributable page; it never downloads or bundles the runtime automatically.
- Installed user data lives in %APPDATA%\Runba (config, data) and %LOCALAPPDATA%\Runba (cache, logs).
- Uninstall keeps user data by default. Interactive uninstall only asks about deleting data when the installation mode proof is valid; silent uninstall only deletes data with /CLEARDATA=1 and a valid proof. Missing, corrupt, or conflicting proof, or any reparse point in a cleanup path, refuses cleanup.
- The installed build registers .runba as an Open with choice for the current user (ProgID, OpenWithProgids, Applications, and Capabilities). It does not set the .runba default value or UserChoice, does not override the user's existing choice, and uninstall removes only Runba's own registration entries/empty keys without deleting other apps' handlers or user choices.
- Installation and uninstall are per-user, require no administrator rights, and do not change system environment variables.

Plugins and market status
- The formal market site and public key are not configured yet, so the plugin center does not download catalogs or plugins from a production market; the six official tools are not available from a configured market yet.
- Original local packages using official reserved IDs are rejected on import (official-id-takeover) until a signed market is configured and the package comes from a trusted source.
- Third-party local packages can go through preflight and permission confirmation, subject to source, platform compatibility, and permission checks; no plugin is required or preinstalled.

Portable build
- Place an empty ordinary file named Runba.portable next to runba.exe to enable portable mode. The portable ZIP already contains this empty file; keep it empty and never replace it with a directory, symlink, or reparse point.
- It uses Production storage under the sibling data\runba-production\ folder (config, data, cache, logs), does not modify APPDATA/LOCALAPPDATA or other environment variables, and keeps real system indexing and Production permission bindings.
- Without Runba.portable, Runba uses the normal per-user AppData folders as an installed copy. If the marker is unwritable, non-empty, a directory, or a reparse point, startup fails clearly before platform initialization instead of silently falling back to user data.
- The portable build and test mode do not write the registry, install entries, or uninstall entries; delete the extracted folder to remove the program and portable data.

Verification and signing
- Verify runba.exe, runba-script-worker.exe, runba-plugin-host.exe, Runba.portable, and README.txt with SHA256SUMS.txt after extraction.
- Treat builds that have not passed the formal signing gate as local test artifacts. Formal signing and timestamping are verified by a separate gate; never call an unsigned build signed.
