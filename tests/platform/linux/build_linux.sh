#!/usr/bin/env bash
# @author kongweiguang
# 在 WSL 使用现有离线依赖缓存按项目锁定 Rust 1.100.0 构建 Linux release 三件：
# runba、runba-plugin-host、runba-script-worker。写入隔离的 /var/tmp 可增量 target，
# 不触碰仓库 target/soak、Windows 产物或用户配置；关闭 rustup 自动安装联网。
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
echo "cargo_home=$CARGO_HOME target_dir=$CARGO_TARGET_DIR profile=release"
if [ "${1:-}" = "--metadata-only" ]; then
  cargo metadata --locked --offline --format-version 1 >/dev/null
  echo "metadata_ok"
  exit 0
fi
cargo build --locked --offline --release \
  -p runba-desktop -p runba-plugin-host -p runba-script-runtime --bins
for name in runba runba-plugin-host runba-script-worker; do
  bin="$CARGO_TARGET_DIR/release/$name"
  test -x "$bin"
  echo "$name sha256=$(sha256sum "$bin" | awk '{print $1}') size=$(stat -c %s "$bin")"
done
