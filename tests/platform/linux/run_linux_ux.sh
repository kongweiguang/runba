#!/usr/bin/env bash
# @author kongweiguang
# 在 WSL 独占既有离线缓存，直接编译挂载的工作树（包括未提交源文件）。
# 每轮都使用新目录，哈希或验收失败仅保留该轮证据，绝不替换现有 dist 和三件副本。
set -euo pipefail
cd "$(dirname "$0")/../../.."
linux_tests="$PWD/tests/platform/linux"
. "$linux_tests/cache_guard.sh"
p23_acquire_shared_lock
export RUSTUP_AUTO_INSTALL=0 RUSTUP_TOOLCHAIN=1.100.0 CARGO_NET_OFFLINE=true P23_REPO="$PWD"
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin PYTHONDONTWRITEBYTECODE=1
unset DISPLAY WAYLAND_DISPLAY WAYLAND_DEBUG DBUS_SESSION_BUS_ADDRESS XAUTHORITY
base="$P23_SHARED_ROOT_DEFAULT"
[ -d "$base/cargo-home/registry" ] || { echo '缺少既有离线构建缓存' >&2; exit 1; }
work="$(mktemp -d "$base/p25ux-XXXXXX")"
evidence="$PWD/target/p25linuxUX/${work##*/}"
mkdir -p "$evidence" "$work/home" "$work/tmp" "$work/bin" "$work/logs"
export HOME="$work/home" TMPDIR="$work/tmp"
echo "run=${work##*/}"
# 运行记录只保留构建相对路径和隔离目录标识，保留管道中的真实失败码。
record_ux_log() {
  sed -u -e "s|$PWD|<repo>|g" -e "s|$base|<cache>|g" | tee "$evidence/$1.log"
}
python3 "$linux_tests/market_snapshot.py" verify-artifacts dist/developer/runba-offline-test-market-1.0.0.zip \
  ../runba-plugins/dist/artifacts >"$evidence/market.json"
bash "$linux_tests/ux_source_hash.sh" >"$evidence/source.before"
bash "$linux_tests/build_linux.sh" 2>&1 | record_ux_log build
bash "$linux_tests/build_seed_market.sh" 2>&1 | record_ux_log seed
bash "$linux_tests/ux_source_hash.sh" >"$evidence/source.built"
cmp "$evidence/source.before" "$evidence/source.built"
# 用 Cargo 产生的真实依赖清单复核并行开发的主程序源文件，防止误编旧工作副本。
for source in crates/desktop/src/launcher/{integration,plugins,backend,state}.rs crates/launcher-view/src/controller.rs; do
  grep -Fq "$PWD/$source" "$base/target/release/runba.d"
  grep -F "  $source" "$evidence/source.built"
done >"$evidence/compiled.sha256"
sha256sum -c "$evidence/compiled.sha256"
for name in runba runba-plugin-host runba-script-worker; do
  cp -p "$base/target/release/$name" "$work/bin/"
done
(cd "$work/bin" && sha256sum runba runba-plugin-host runba-script-worker) >"$evidence/bin.sha256"
# 此参数只选择已有打包脚本的 DEB 单格式分支，产物留在私有本地目录，未签名。
bash packaging/linux/package.sh "$work/bin" "$work/deb" 1.0.0 x64 formal-release 2>&1 | record_ux_log pack
bash "$linux_tests/verify_deb_ux.sh" "${work##*/}" 2>&1 | record_ux_log verify
