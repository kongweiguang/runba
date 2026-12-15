#!/usr/bin/env bash
# @author kongweiguang
# 保留 P25l5 构建的 Linux release 三件到独立 artifacts 目录并写入 SHA-256 与构建摘要；
# 只读取/复制 /var/tmp/runba-p23l2/target/release，不修改源码或系统。
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=cache_guard.sh
. "$SCRIPT_DIR/cache_guard.sh"
BASE="${P23_BASE_DIR:-/var/tmp/runba-p23l2}"
p23_require_dedicated_path "$BASE" "保留产物目录" || exit 1
case "$BASE" in
  /var/tmp/runba-p23l2*) p23_acquire_shared_lock "$P23_SHARED_ROOT_DEFAULT" || exit 1 ;;
esac
TARGET="$BASE/target/release"
ART="$BASE/artifacts"
p23_require_dedicated_path "$ART" "artifacts 目录" || exit 1
mkdir -p "$ART"
for name in runba runba-plugin-host runba-script-worker; do
  test -x "$TARGET/$name"
  cp -f "$TARGET/$name" "$ART/$name"
done
cd "$ART"
sha256sum runba runba-plugin-host runba-script-worker > SHA256SUMS
{
  echo '{'
  echo '  "task": "P25l5",'
  echo "  \"builtAt\": \"$(stat -c '%y' "$TARGET/runba")\","
  echo "  \"rustc\": \"$(RUSTUP_AUTO_INSTALL=0 /root/.rustup/toolchains/1.100.0-x86_64-unknown-linux-gnu/bin/rustc --version 2>/dev/null || echo unknown)\","
  echo "  \"profile\": \"release\","
  echo "  \"runbaVersion\": \"$("$ART/runba" --version 2>/dev/null)\","
  echo '  "files": ["runba", "runba-plugin-host", "runba-script-worker"]'
  echo '}'
} > manifest.json
ls -lh "$ART"
cat "$ART/SHA256SUMS"
cat "$ART/manifest.json"
