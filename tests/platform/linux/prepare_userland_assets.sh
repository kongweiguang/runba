#!/usr/bin/env bash
# @author kongweiguang
# P23l2 用户态临时准备可验证来源的 CJK 字体与 Weston headless 资产：
# 按 Ubuntu 22.04 仓库元数据固定版本与 SHA-256，必要时仅 apt-get download .deb 到
# /var/tmp/runba-p23l2/userland，并 dpkg-deb -x 解包到同一临时目录；编译仅重映射
# Weston 模块/辅助程序路径的 LD_PRELOAD shim。不执行 apt install、不改 /usr、/etc
# 或用户配置，不连接真实桌面。
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=cache_guard.sh
. "$SCRIPT_DIR/cache_guard.sh"
ASSET="${P23_ASSET_DIR:-/var/tmp/runba-p23l2/userland}"
p23_require_dedicated_path "$ASSET" "ASSET_DIR" || exit 1
case "$ASSET" in
  /var/tmp/runba-p23l2/*) p23_acquire_shared_lock "$P23_SHARED_ROOT_DEFAULT" || exit 1 ;;
esac
DEBS="$ASSET/debs"
WESTON_DEBS="$ASSET/weston-debs"
FONTS="$ASSET/fonts"
WESTON_ROOT="$ASSET/weston-root"
SHIM="$ASSET/weston-module-shim.so"
mkdir -p "$DEBS" "$WESTON_DEBS"

# 固定版本与摘要来自本机已缓存的 Ubuntu jammy 仓库元数据；不一致即失败，防止替换。
FONT_NAME="fonts-noto-cjk_20220127+repack1-1_all.deb"
FONT_SHA="e804b3474a79bd70d5f03f590e2d06dbc5ce17f48be7cfaf6c48086471edd5be"
declare -A WESTON_PKGS=(
  ["weston"]="9.0.0-4ubuntu1:f6abfdd55c0bdb62097e14cea2d4834ba4546f28210a68aa31c8cd9bab4e6969"
  ["libweston-9-0"]="9.0.0-4ubuntu1:a54f399cb3b9f28314945875e40072eeb766a1fe0022659b66e88de43fa9c012"
  ["libinput10"]="1.20.0-1ubuntu0.4:1159d6abc72227717fecac0c783cc95a6ac95d9c2b9eb0015c17b86f377060e4"
  ["libmtdev1"]="1.1.6-1build4:39c6a23f9ee6734029395dcb239af89589efea15e611174c785ce6c8841406cb"
  ["libwacom9"]="2.2.0-1:8d2b65dacab053530e7e205d476870adb34137247ed6f8f8182502a5fe879d8e"
  ["libwacom-common"]="2.2.0-1:a54bf57ec81a2dc9ba624a99aa49dc7a933834411e902ed66f1cc2b4713394bd"
  ["libxcb-composite0"]="1.14-3ubuntu3:4bd7c8631ff166a43e476e31c04da8cb84e587f1d6e6d4562f86cb1cef43f51c"
  ["libegl1-mesa"]="23.0.4-0ubuntu1~22.04.1:4e17553704733e448d560f213e2200bdd0db0ba4c2ea0b5f2014355dfbb43cc0"
  ["libfreerdp2-2"]="2.6.1+dfsg1-3ubuntu2.11:a2f3031b89d1e353b5e69a8dfff0a467924912bdb5de1e1ce79395160ca541a4"
  ["libwinpr2-2"]="2.6.1+dfsg1-3ubuntu2.11:6375cc536107ec7b76c0802a310099ef4b25f03b6847a66422787b8e6db53fa8"
  ["libinput-bin"]="1.20.0-1ubuntu0.4:c85828ba08b90f4b85fd317378d6551497ed06f287b1f5e55fe44571fc2b8bcd"
)

# 下载并校验单个 .deb；离线验收禁止下载，缺失资产时明确失败，不擅自访问仓库。
ensure_deb() {
  local dir="$1" pkg="$2" version="$3" expected="$4" target_name="$5"
  local file="$dir/$target_name"
  if [ ! -f "$file" ]; then
    local found
    found="$(ls -1 "$dir"/${pkg}_*.deb 2>/dev/null | head -1 || true)"
    if [ -n "$found" ]; then
      file="$found"
    else
      if [ "${P23_OFFLINE_ONLY:-0}" = "1" ]; then
        echo "离线验收缺少缓存资产：$pkg" >&2
        return 1
      fi
      (cd "$dir" && timeout 180 apt-get download "${pkg}=${version}" >/dev/null 2>"$dir/${pkg}.err") || return 1
      found="$(ls -1 "$dir"/${pkg}_*.deb 2>/dev/null | head -1 || true)"
      [ -n "$found" ] || return 1
      file="$found"
    fi
  fi
  local actual
  actual="$(sha256sum "$file" | awk '{print $1}')"
  if [ "$actual" != "$expected" ]; then
    echo "sha256 mismatch for $pkg: $actual != $expected" >&2
    return 1
  fi
  echo "$file"
}

# 校验字体包并解包到临时目录；只提供 TTC 字体给 Fontconfig 临时配置使用。
FONT_FILE="$(ensure_deb "$DEBS" "fonts-noto-cjk" "1:20220127+repack1-1" "$FONT_SHA" "$FONT_NAME")"
if [ ! -f "$FONTS/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc" ] || [ "${P23_REBUILD_ASSETS:-0}" = "1" ]; then
  p23_require_dedicated_path "$FONTS" "解包字体目录" || exit 1
  rm -rf -- "$FONTS"
  mkdir -p "$FONTS"
  dpkg-deb -x "$FONT_FILE" "$FONTS"
fi
FONT_DIR="$FONTS/usr/share/fonts/opentype/noto"

# 校验并解包 Weston 与缺失运行库；已安装的系统库不替换，仅解包到用户态临时根。
if [ ! -x "$WESTON_ROOT/usr/bin/weston" ] || [ "${P23_REBUILD_ASSETS:-0}" = "1" ]; then
  p23_require_dedicated_path "$WESTON_ROOT" "Weston 解包目录" || exit 1
  rm -rf -- "$WESTON_ROOT"
  mkdir -p "$WESTON_ROOT"
fi
WESTON_HASHES=()
for pkg in "${!WESTON_PKGS[@]}"; do
  spec="${WESTON_PKGS[$pkg]}"
  version="${spec%%:*}"
  expected="${spec#*:}"
  deb="$(ensure_deb "$WESTON_DEBS" "$pkg" "$version" "$expected" "${pkg}_${version//:/%3a}_amd64.deb")"
  if [ ! -f "$WESTON_ROOT/.extracted-$pkg" ] || [ "${P23_REBUILD_ASSETS:-0}" = "1" ]; then
    dpkg-deb -x "$deb" "$WESTON_ROOT"
    touch "$WESTON_ROOT/.extracted-$pkg"
  fi
  WESTON_HASHES+=("$pkg=$expected")
done

# 编译用户态路径重映射 shim；只改变 Weston 从临时解包目录加载模块/辅助程序。
if [ ! -f "$SHIM" ] || [ "$SCRIPT_DIR/weston_module_shim.c" -nt "$SHIM" ] || [ "${P23_REBUILD_ASSETS:-0}" = "1" ]; then
  gcc -shared -fPIC -O2 -o "$SHIM" "$SCRIPT_DIR/weston_module_shim.c" -ldl
fi
WESTON_VERSION="$(LD_LIBRARY_PATH="$WESTON_ROOT/usr/lib/x86_64-linux-gnu:$WESTON_ROOT/usr/lib/x86_64-linux-gnu/weston" "$WESTON_ROOT/usr/bin/weston" --version 2>&1 | head -1 || true)"
SHIM_SHA="$(sha256sum "$SHIM" | awk '{print $1}')"
python3 - "$ASSET/summary.json" "$FONT_FILE" "$FONT_SHA" "$FONT_DIR" "$WESTON_ROOT" "$WESTON_VERSION" "$SHIM" "$SHIM_SHA" "${WESTON_HASHES[@]}" <<'PY'
import json, sys
out, font_file, font_sha, font_dir, weston_root, weston_version, shim, shim_sha, *hashes = sys.argv[1:]
summary = {
    "font": {"file": font_file, "sha256": font_sha, "dir": font_dir},
    "weston": {"root": weston_root, "version": weston_version, "packages": sorted(hashes)},
    "shim": {"path": shim, "sha256": shim_sha},
}
with open(out, "w", encoding="utf-8") as handle:
    json.dump(summary, handle, ensure_ascii=False, indent=2)
print(json.dumps({"fontSha256": font_sha, "westonVersion": weston_version, "shimSha256": shim_sha}, ensure_ascii=False))
PY
