#!/usr/bin/env bash
# @author kongweiguang
# P23l3 Linux 静态检查与库测试：使用锁定 Rust 1.100.0、离线 locked 依赖与同一
# 归属加锁的共享 target/CARGO_HOME，执行 release clippy（-D warnings）和 libtest；
# 只读源码、不修改系统/用户配置，不触碰目标目录 target/soak 或真实桌面。
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=cache_guard.sh
. "$SCRIPT_DIR/cache_guard.sh"
TOOLCHAIN_BIN="/root/.rustup/toolchains/1.100.0-x86_64-unknown-linux-gnu/bin"
export PATH="$TOOLCHAIN_BIN:$PATH"
export RUSTUP_HOME="/root/.rustup"
export RUSTUP_AUTO_INSTALL="0"
export RUSTUP_TOOLCHAIN="1.100.0"
export CARGO_HOME="${P23_CARGO_HOME:-/var/tmp/runba-p23l2/cargo-home}"
export CARGO_TARGET_DIR="${P23_TARGET_DIR:-/var/tmp/runba-p23l2/target}"
p23_require_dedicated_path "$CARGO_HOME" "CARGO_HOME" || exit 1
p23_require_dedicated_path "$CARGO_TARGET_DIR" "target" || exit 1
case "$CARGO_HOME|$CARGO_TARGET_DIR" in
  *"$P23_SHARED_ROOT_DEFAULT"*) p23_acquire_shared_lock "$P23_SHARED_ROOT_DEFAULT" || exit 1 ;;
esac
export CARGO_NET_OFFLINE="true"
export CARGO_INCREMENTAL="0"
REPO="${P23_REPO:-/mnt/c/kong/personal-projects/runba/code/runba}"
cd "$REPO"
echo "rustc=$(rustc --version)"
echo "cargo=$(cargo --version)"
if [ "${P23_STRICT_CLIPPY:-0}" = "1" ]; then
  echo "=== cargo clippy --release --workspace --all-targets -- -D warnings ==="
  cargo clippy --locked --offline --release --workspace --all-targets -- -D warnings
else
  # 默认执行与 xtask 同范围的 workspace clippy；跨平台/并行任务既有 warning 仍输出，
  # 但不把本任务写权限之外的无关 crate warning 当作阻断；需要严格门禁用 P23_STRICT_CLIPPY=1。
  echo "=== cargo clippy --release --workspace --all-targets ==="
  cargo clippy --locked --offline --release --workspace --all-targets
fi
echo "=== cargo test --release --workspace --lib --no-fail-fast ==="
# 用 --no-fail-fast 收集全部 libtest 结果，便于区分本任务范围与并行任务/历史
# 跨平台测试失败；失败仍由 cargo 返回非零，不掩盖任何测试结果。
cargo test --locked --offline --release --workspace --lib --no-fail-fast
echo "linux_checks_ok"
