#!/usr/bin/env bash
# @author kongweiguang
# 离线 release 构建 P23 Linux 签名市场安装辅助程序；使用锁定 Rust 1.100.0 与同一
# /var/tmp 可增量 target/CARGO_HOME，独立 Cargo 工作区及锁文件仅位于 tests/platform/linux。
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
if [ ! -d "$CARGO_HOME/registry" ]; then
  bash "$SCRIPT_DIR/prepare_offline_cargo_home.sh" "$CARGO_HOME"
fi
# 独立验收辅助锁文件必须参与 --locked 校验，禁止离线构建时静默改写 seed_market/Cargo.lock。
cargo build --manifest-path "$SCRIPT_DIR/seed_market/Cargo.toml" \
  --bin runba-p23-seed-market --release --offline --locked
BIN="$CARGO_TARGET_DIR/release/runba-p23-seed-market"
test -x "$BIN"
echo "seed-market sha256=$(sha256sum "$BIN" | awk '{print $1}') size=$(stat -c %s "$BIN")"
