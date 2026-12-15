<!-- @author kongweiguang -->

# P23l3 本地补丁：gpui-fast-linux 0.1.22 可选 wl_seat

本目录 `gpui-fast-linux/` 是从本机离线 Cargo 缓存复制的
`gpui-fast-linux 0.1.22`，用于修复 Wayland 合成器不提供 `wl_seat`（如 Weston
headless）时 `connect_initially` 直接 panic 的问题。根 `Cargo.toml` 通过
`[patch.crates-io]` 仅在 Linux 构建中替换该 crate；未修改外部 registry 缓存，
未捕获或吞掉 panic。

许可证与来源：上游 crate `gpui-fast-linux 0.1.22`（crates.io 校验值
`bdf78290e51db6ea03940888af6cca2e1c0075a32637a369d9a43cfd2c486100`，仓库
`https://github.com/longbridge/gpui-fast`）声明 Apache-2.0，vendor 完整保留原
`LICENSE`（10,238 字节 Apache License 2.0 全文）、`README.md`、`Cargo.toml`、`Cargo.toml.orig` 与 `src/`；
发布包本身未包含 Cargo.toml `include` 中列出的 `/NOTICE` 文件，因此没有伪造或声称
保留不存在的 NOTICE。Cargo 缓存标记 `.cargo-ok` 与包内生成的 `Cargo.lock` 未带入
vendor（库路径依赖由根工作区锁控制）。

补丁仅将 `wl_seat` 从必选改为可选：

- `src/linux/wayland/client.rs`：`Globals.seat`、`WaylandClientState.wl_seat`
  改为 `Option<WlSeat>`；无 seat 时不绑定数据设备/主选择、不创建 popup grab，
  activation token 与热插拔路径按有无 seat 分支；不移除其他必需 globals 校验。
- `src/linux/wayland/window.rs`：activation token、窗口移动/缩放/菜单请求在
  无 seat 时跳过对应 seat 请求，窗口创建与渲染路径继续工作。

原始差异见同目录 `../P23l3-gpui-fast-linux-wl_seat.patch`。

上游修复后的移除步骤（需要根清单/锁权限的任务执行，本任务不改锁和清单）：

1. 升级 `gpui-fast` / `gpui-fast-linux` 到已包含可选 `wl_seat` 修复的版本，或确认上游
   补丁已合入并被依赖图选中。
2. 删除根 `Cargo.toml` 的 `[patch.crates-io] gpui-fast-linux = { path = ... }` 与
   `workspace.exclude` 对应的 vendor 条目。
3. 同步更新根 `Cargo.lock` 并把 `tests/platform/linux/vendor/` 下本 crate、补丁与本
   说明一起移除；运行 `cargo metadata --locked --offline` 检查锁一致。
4. 重跑 `bash tests/platform/linux/run_p23_linux.sh`（含 Weston headless 无 seat 场景）
   和 `bash tests/platform/linux/check_linux.sh` 确认行为不回退。
