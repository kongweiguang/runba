#!/usr/bin/env bash
# @author kongweiguang
# P25g4 Linux 实包验收：对 dist 中真实 P25l5 产物 AppImage/DEB 分别解包，隔离
# 运行 --smoke，核对动态依赖、runtime 内嵌摘要、P25a .runba MIME/desktop 单文件入口、
# 首装零插件、校验和/整组发布回滚失败保护，以及隔离 dpkg 的解包中断、postinst
# configure 失败与重试恢复、卸载数据保留。只在独立 /tmp 目录运行 Xvfb/Openbox 与
# 隔离 dpkg 根，不安装到真实系统、不触碰真实用户目录/桌面/凭据/target/soak，不编译 Rust。
# 用法：
#   bash packaging/linux/tests/verify-release.sh <DistDir绝对路径> <version> <x64> [<BinDir绝对路径>]
set -euo pipefail
umask 022
export RUSTUP_AUTO_INSTALL=0

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
PACKAGE_SH="$REPO_ROOT/packaging/linux/package.sh"
PUBLISH_SH="$REPO_ROOT/packaging/linux/publish-release.sh"
TOOL_CACHE="${RUNBA_LINUX_TOOL_CACHE:-/var/tmp/runba-p24g-tools}"
export RUNBA_LINUX_TOOL_CACHE="$TOOL_CACHE"
REPORT_FILE="${RUNBA_P24G2_REPORT:-}"
KEEP_WORK="${RUNBA_P24G2_KEEP_WORK:-0}"
WORK=""
CHECKS_FILE=""
SUCCESS=0
APP_PID=""
XVFB_PID=""
OPENBOX_PID=""
DISPLAY=""
DPKG_ROOT=""
DPKG_SHIM_DIR=""
DPKG_SHIM_LOG=""
FRESH_DEB_ENV=""
FRESH_DEB_BIN=""
APPIMAGE_FILE=""
DEB_FILE=""
APPIMAGE_SHA=""
DEB_SHA=""
DIST_DIR=""
BIN_DIR=""
VERSION=""
ARCH=""
DPKG_VERSION=""

# 统一日志前缀，便于把整个实包验收输出直接保存为主控复核证据。
log() {
  printf '[p24g2-verify] %s\n' "$*"
}

# 记录通过项并同步打印，报告只从本次实际执行的 checks.tsv 汇总。
pass() {
  local id="$1"
  shift
  local detail="$*"
  detail="${detail//$'\t'/ }"
  detail="${detail//$'\n'/ }"
  printf '%s\tPASS\t%s\n' "$id" "$detail" >>"$CHECKS_FILE"
  log "PASS $id $detail"
}

# 记录失败并退出，失败时保留工作目录供定位；成功路径必须删除全部临时内容。
fail() {
  local id="$1"
  shift
  local detail="$*"
  detail="${detail//$'\t'/ }"
  detail="${detail//$'\n'/ }"
  printf '%s\tFAIL\t%s\n' "$id" "$detail" >>"$CHECKS_FILE"
  printf '[p24g2-verify] FAIL %s %s\n' "$id" "$detail" >&2
  exit 1
}

# 打印用法并以 2 退出，区分参数错误与验收失败。
usage_error() {
  printf '[p24g2-verify] 用法错误：%s\n' "$*" >&2
  printf '用法：bash packaging/linux/tests/verify-release.sh <DistDir绝对路径> <version> x64 [<BinDir绝对路径>]\n' >&2
  exit 2
}

# 退出时只回收本脚本启动的 App/Xvfb/Openbox PID 并清理自有临时目录；成功默认删除，
# 失败或显式 KEEP 时保留并打印路径，不触碰任何其他进程或目录。
cleanup() {
  local rc=$?
  set +e
  if [ -n "${APP_PID:-}" ] && kill -0 "$APP_PID" 2>/dev/null; then
    kill "$APP_PID" 2>/dev/null
    wait "$APP_PID" 2>/dev/null
  fi
  if [ -n "${OPENBOX_PID:-}" ] && kill -0 "$OPENBOX_PID" 2>/dev/null; then
    kill "$OPENBOX_PID" 2>/dev/null
    wait "$OPENBOX_PID" 2>/dev/null
  fi
  if [ -n "${XVFB_PID:-}" ] && kill -0 "$XVFB_PID" 2>/dev/null; then
    kill "$XVFB_PID" 2>/dev/null
    wait "$XVFB_PID" 2>/dev/null
  fi
  if [ "$SUCCESS" -eq 1 ] && [ "$KEEP_WORK" != "1" ] && [ -n "$WORK" ] && [ -d "$WORK" ]; then
    rm -rf -- "$WORK"
  elif [ -n "$WORK" ] && [ -d "$WORK" ]; then
    printf '[p24g2-verify] 工作目录保留：%s\n' "$WORK" >&2
  fi
  exit "$rc"
}
trap cleanup EXIT

# 校验位置参数和运行所需主机工具；本验收只实测 x64，缺少 Xvfb/Openbox 或 dpkg 时
# 明确失败而不是跳过关键场景或回退到真实系统。
parse_and_check() {
  if [ "$#" -lt 3 ] || [ "$#" -gt 4 ]; then
    usage_error "需要 DistDir、version、x64 与可选 BinDir"
  fi
  DIST_DIR="${1%/}"
  VERSION="$2"
  ARCH="$3"
  BIN_DIR="${4:+${4%/}}"
  case "$DIST_DIR" in
    /*) ;;
    *) usage_error "DistDir 必须是绝对路径：$1" ;;
  esac
  [ -n "$DIST_DIR" ] || usage_error "DistDir 不能是根目录"
  [ "$ARCH" = "x64" ] || usage_error "本脚本当前只在 x64 主机上验证 x64 包：$ARCH"
  [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z][0-9A-Za-z.-]*)?$ ]] || usage_error "版本号格式不合法：$VERSION"
  if [ -n "$BIN_DIR" ]; then
    case "$BIN_DIR" in
      /*) ;;
      *) usage_error "BinDir 必须是绝对路径：$4" ;;
    esac
    [ -d "$BIN_DIR" ] || usage_error "BinDir 不存在：$BIN_DIR"
  fi
  local tool
  for tool in bash readelf ldd dpkg dpkg-deb dpkg-query sha256sum desktop-file-validate timeout awk sed grep find du cmp install mktemp touch stat readlink head python3 tar ar Xvfb openbox xdpyinfo xprop; do
    command -v "$tool" >/dev/null 2>&1 || fail required_tools "缺少工具 $tool"
  done
  APPIMAGE_FILE="$DIST_DIR/Runba-${VERSION}-linux-${ARCH}.AppImage"
  DEB_FILE="$DIST_DIR/Runba-${VERSION}-linux-${ARCH}.deb"
}

# 建立独立临时目录、日志/证据子目录和隔离 HOME/XDG 环境，所有测试写入都限制在
# WORK 内；同时导出 RUSTUP_AUTO_INSTALL=0 表明本测试不涉及 Rust 编译。
setup_work() {
  WORK="$(mktemp -d /tmp/runba-p24g2-verify-XXXXXX)"
  CHECKS_FILE="$WORK/checks.tsv"
  : >"$CHECKS_FILE"
  mkdir -p "$WORK/logs" "$WORK/evidence" "$WORK/env/home" "$WORK/env/config" \
    "$WORK/env/data" "$WORK/env/cache" "$WORK/env/state" "$WORK/env/runtime" "$WORK/env/tmp"
  chmod 700 "$WORK/env/runtime"
  export HOME="$WORK/env/home"
  export XDG_CONFIG_HOME="$WORK/env/config"
  export XDG_DATA_HOME="$WORK/env/data"
  export XDG_CACHE_HOME="$WORK/env/cache"
  export XDG_STATE_HOME="$WORK/env/state"
  export XDG_RUNTIME_DIR="$WORK/env/runtime"
  export TMPDIR="$WORK/env/tmp"
  log "work=$WORK dist=$DIST_DIR version=$VERSION arch=$ARCH bin_dir=${BIN_DIR:-unset}"
}

# 核对交付目录恰好包含五个约定文件、校验文件全部通过，并记录产物摘要；若提供
# BinDir，则记录三件输入摘要供后续与两种包内载荷逐字节比较。
check_artifacts() {
  local app_name deb_name expected actual
  app_name="Runba-${VERSION}-linux-${ARCH}.AppImage"
  deb_name="Runba-${VERSION}-linux-${ARCH}.deb"
  [ -d "$DIST_DIR" ] || fail artifacts_layout "DistDir 不存在：$DIST_DIR"
  expected="$(printf '%s\n' "$app_name" "${app_name}.sha256" "$deb_name" "${deb_name}.sha256" SHA256SUMS | sort)"
  actual="$(find "$DIST_DIR" -mindepth 1 -maxdepth 1 -printf '%f\n' | sort)"
  [ "$actual" = "$expected" ] || fail artifacts_layout "DistDir 文件集合不符：$actual"
  (
    cd "$DIST_DIR"
    sha256sum -c SHA256SUMS >/dev/null
    sha256sum -c "${app_name}.sha256" >/dev/null
    sha256sum -c "${deb_name}.sha256" >/dev/null
  ) || fail artifacts_sha256 "sha256sum -c 校验失败"
  [ -x "$APPIMAGE_FILE" ] || fail artifacts_layout "AppImage 不可执行：$APPIMAGE_FILE"
  APPIMAGE_SHA="$(sha256sum "$APPIMAGE_FILE" | awk '{print $1}')"
  DEB_SHA="$(sha256sum "$DEB_FILE" | awk '{print $1}')"
  printf '%s\t%s\t%s\n' "$app_name" "$APPIMAGE_SHA" "$(stat -c %s "$APPIMAGE_FILE")" >"$WORK/evidence/artifacts.tsv"
  printf '%s\t%s\t%s\n' "$deb_name" "$DEB_SHA" "$(stat -c %s "$DEB_FILE")" >>"$WORK/evidence/artifacts.tsv"
  pass artifacts_sha256 "DistDir 5 文件集合正确，sha256sum -c 全部通过：AppImage=$APPIMAGE_SHA ($(stat -c %s "$APPIMAGE_FILE")B) DEB=$DEB_SHA ($(stat -c %s "$DEB_FILE")B)"
  if [ -n "$BIN_DIR" ]; then
    : >"$WORK/evidence/baseline.tsv"
    local name hash
    for name in runba runba-plugin-host runba-script-worker; do
      [ -f "$BIN_DIR/$name" ] || fail baseline_binaries "BinDir 缺少 $name"
      hash="$(sha256sum "$BIN_DIR/$name" | awk '{print $1}')"
      printf '%s\t%s\t%s\n' "$name" "$hash" "$(stat -c %s "$BIN_DIR/$name")" >>"$WORK/evidence/baseline.tsv"
    done
    pass baseline_binaries "只读输入三件摘要已记录：$(cut -f1,2 "$WORK/evidence/baseline.tsv" | tr '\n' ' ')"
  fi
}

# 核对失败保护：校验文件能识别被追加字节的篡改副本；打包脚本在输入无效时不会
# 覆盖已有 OutDir 文件，也不会留下隐藏暂存目录。篡改副本仅在 WORK 内临时存在。
check_failure_guards() {
  local tamper="$WORK/tamper"
  mkdir -p "$tamper"
  cp -- "$APPIMAGE_FILE" "$tamper/$(basename "$APPIMAGE_FILE")"
  cp -- "$DIST_DIR/$(basename "$APPIMAGE_FILE").sha256" "$tamper/"
  cp -- "$DEB_FILE" "$tamper/$(basename "$DEB_FILE")"
  cp -- "$DIST_DIR/$(basename "$DEB_FILE").sha256" "$tamper/"
  printf 'TAMPERED' >>"$tamper/$(basename "$APPIMAGE_FILE")"
  printf 'TAMPERED' >>"$tamper/$(basename "$DEB_FILE")"
  set +e
  (cd "$tamper" && sha256sum -c "$(basename "$APPIMAGE_FILE").sha256") >"$WORK/logs/tamper-appimage.log" 2>&1
  local rc_app=$?
  (cd "$tamper" && sha256sum -c "$(basename "$DEB_FILE").sha256") >"$WORK/logs/tamper-deb.log" 2>&1
  local rc_deb=$?
  set -e
  [ "$rc_app" -ne 0 ] && [ "$rc_deb" -ne 0 ] || fail checksum_tamper "篡改后的包未被 sha256sum -c 拒绝（rc=$rc_app/$rc_deb）"
  pass checksum_tamper "AppImage 与 DEB 篡改副本均被 sha256sum -c 拒绝（rc=$rc_app/$rc_deb）"

  local guard_out="$WORK/guard-out"
  local guard_bin="$WORK/guard-bin"
  mkdir -p "$guard_out" "$guard_bin"
  printf 'old-appimage\n' >"$guard_out/$(basename "$APPIMAGE_FILE")"
  printf 'old-deb\n' >"$guard_out/$(basename "$DEB_FILE")"
  printf 'old-sums\n' >"$guard_out/SHA256SUMS"
  local old_hashes new_hashes
  old_hashes="$(cd "$guard_out" && sha256sum * | sort)"
  printf '#!/bin/sh\nexit 0\n' >"$guard_bin/runba"
  printf '#!/bin/sh\nexit 0\n' >"$guard_bin/runba-plugin-host"
  printf '#!/bin/sh\nexit 0\n' >"$guard_bin/runba-script-worker"
  chmod 0755 "$guard_bin/runba" "$guard_bin/runba-plugin-host" "$guard_bin/runba-script-worker"
  set +e
  bash "$PACKAGE_SH" "$guard_bin" "$guard_out" "$VERSION" "$ARCH" >"$WORK/logs/package-guard.log" 2>&1
  local guard_rc=$?
  set -e
  [ "$guard_rc" -ne 0 ] || fail package_guard "坏输入打包意外返回 0"
  new_hashes="$(cd "$guard_out" && sha256sum * | sort)"
  [ "$old_hashes" = "$new_hashes" ] || fail package_guard "打包失败后修改了已有 OutDir 文件"
  [ "$(find "$guard_out" -maxdepth 1 \( -name '.runba-p24g-out-*' -o -name '.runba-p24g-txn-*' \) -print -quit)" = "" ] || fail package_guard "打包失败后残留暂存/事务目录"
  pass package_guard "无效输入打包返回 $guard_rc，失败时已有 OutDir 文件字节不变且无隐藏暂存/事务目录"
}

# 用真实 dist 五件作为新暂存组，向已有旧哨兵 OutDir 发布；通过测试 PATH 的 mv
# 包装器在替换到 .deb 时注入失败，断言发布器恢复旧五件、无新旧混合与隐藏事务残留。
check_publish_rollback() {
  local out="$WORK/publish-rollback-out"
  local app_name deb_name name old_hashes new_hashes shim_dir real_mv rc
  app_name="Runba-${VERSION}-linux-${ARCH}.AppImage"
  deb_name="Runba-${VERSION}-linux-${ARCH}.deb"
  mkdir -p "$out"
  for name in "$app_name" "${app_name}.sha256" "$deb_name" "${deb_name}.sha256" SHA256SUMS; do
    printf 'OLD-%s\n' "$name" >"$out/$name"
  done
  old_hashes="$(cd "$out" && sha256sum * | LC_ALL=C sort)"
  real_mv="$(command -v mv)"
  shim_dir="$WORK/publish-mv-shim"
  mkdir -p "$shim_dir"
  cat >"$shim_dir/mv" <<EOF
#!/usr/bin/env bash
for arg in "\$@"; do
  case "\$arg" in
    */.runba-p24g-txn-*/new/$deb_name)
      printf 'injected mv failure: %s\n' "\$arg" >&2
      exit 1
      ;;
  esac
done
exec '$real_mv' "\$@"
EOF
  chmod 0755 "$shim_dir/mv"
  set +e
  PATH="$shim_dir:$PATH" bash "$PUBLISH_SH" "$DIST_DIR" "$out" >"$WORK/logs/publish-rollback.log" 2>&1
  rc=$?
  set -e
  [ "$rc" -ne 0 ] || fail publish_rollback "注入中途替换失败的发布意外返回 0"
  grep -Fq '替换目标失败' "$WORK/logs/publish-rollback.log" || fail publish_rollback "日志缺少替换失败原因"
  grep -Fq '已回滚' "$WORK/logs/publish-rollback.log" || fail publish_rollback "日志缺少回滚确认"
  new_hashes="$(cd "$out" && sha256sum * | LC_ALL=C sort)"
  [ "$old_hashes" = "$new_hashes" ] || fail publish_rollback "发布中途失败后旧五件被改变或出现混合产物"
  [ "$(find "$out" -maxdepth 1 -name '.runba-p24g-txn-*' -print -quit)" = "" ] || fail publish_rollback "回滚后残留隐藏事务目录"
  pass publish_rollback "真实产物组中途替换失败后整组回滚，旧五件逐字节恢复且无隐藏事务目录残留"
}

# 解包 DEB 到独立根并校验元数据、三件同目录布局、/usr/bin/runba 相对软链、
# desktop/图标与零插件载荷；不改动系统包数据库。
extract_and_check_deb() {
  local root="$WORK/deb-root"
  local control="$WORK/deb-control"
  mkdir -p "$root" "$control"
  [ "$(dpkg-deb -f "$DEB_FILE" Package)" = "runba" ] || fail deb_metadata "Package 字段不正确"
  [ "$(dpkg-deb -f "$DEB_FILE" Version)" = "$VERSION" ] || fail deb_metadata "Version 字段不正确"
  [ "$(dpkg-deb -f "$DEB_FILE" Architecture)" = "amd64" ] || fail deb_metadata "Architecture 字段不正确"
  local depends recommends
  depends="$(dpkg-deb -f "$DEB_FILE" Depends)"
  recommends="$(dpkg-deb -f "$DEB_FILE" Recommends)"
  local dep
  for dep in 'libc6 (>= ' 'libgcc-s1 (>= ' 'libxcb1 (>= ' 'libxkbcommon-x11-0 (>= ' 'libxkbcommon0 (>= '; do
    grep -Fq "$dep" <<<"$depends" || fail deb_metadata "Depends 缺少 $dep：$depends"
  done
  grep -Fq 'shared-mime-info' <<<"$recommends" || fail deb_metadata "Recommends 缺少 shared-mime-info：$recommends"
  printf 'Package=runba\nVersion=%s\nArchitecture=amd64\nDepends=%s\nRecommends=%s\n' "$VERSION" "$depends" "$recommends" >"$WORK/evidence/deb-meta.txt"
  dpkg-deb -x "$DEB_FILE" "$root" || fail deb_extract "dpkg-deb -x 失败"
  dpkg-deb -e "$DEB_FILE" "$control" || fail deb_extract "dpkg-deb -e 失败"
  local name
  for name in runba runba-plugin-host runba-script-worker; do
    [ -f "$root/usr/lib/runba/$name" ] && [ -x "$root/usr/lib/runba/$name" ] || fail deb_layout "缺少可执行 /usr/lib/runba/$name"
  done
  [ -L "$root/usr/bin/runba" ] || fail deb_layout "/usr/bin/runba 不是软链"
  [ "$(readlink "$root/usr/bin/runba")" = "../lib/runba/runba" ] || fail deb_layout "/usr/bin/runba 软链目标异常"
  [ -f "$root/usr/share/applications/runba.desktop" ] && [ ! -L "$root/usr/share/applications/runba.desktop" ] || fail deb_layout "desktop 资源异常"
  desktop-file-validate "$root/usr/share/applications/runba.desktop" || fail deb_layout "desktop 文件校验失败"
  local size
  for size in 16 32 48 64 128 256 512; do
    local icon="$root/usr/share/icons/hicolor/${size}x${size}/apps/runba.png"
    [ -s "$icon" ] || fail deb_layout "缺少 ${size}x${size} 图标"
    python3 - "$icon" "$size" <<'PY' || fail deb_layout "图标尺寸不符：$icon"
import struct, sys
p, want = sys.argv[1], int(sys.argv[2])
data = open(p, 'rb').read(24)
assert data[:8] == b'\x89PNG\r\n\x1a\n' and data[12:16] == b'IHDR'
w, h = struct.unpack('>II', data[16:24])
assert (w, h) == (want, want), (w, h)
PY
  done
  [ -x "$control/postinst" ] && [ -x "$control/postrm" ] || fail deb_layout "maintainer scripts 缺失或不可执行"
  local plugin_hit
  plugin_hit="$(find "$root" \( -name '*.runba' -o \( -type d -name 'plugins' \) \) -print -quit)"
  [ -z "$plugin_hit" ] || fail deb_payload "DEB 含插件载荷：$plugin_hit"
  validate_file_association_assets "$root/usr/share/applications/runba.desktop" "$root/usr/share/mime/packages/runba.xml" || \
    fail deb_file_association "DEB desktop/MIME 关联资源校验失败"
  grep -Fq 'update-mime-database "${root}/usr/share/mime"' "$control/postinst" || fail deb_file_association "DEB postinst 缺少 DPKG_ROOT 下 MIME 刷新"
  grep -Fq 'update-mime-database "${root}/usr/share/mime"' "$control/postrm" || fail deb_file_association "DEB postrm 缺少 DPKG_ROOT 下 MIME 刷新"
  if grep -Eq 'update-mime-database[[:space:]]+/usr/share/mime' "$control/postinst" "$control/postrm"; then
    fail deb_file_association "DEB maintainer scripts 存在绕过 DPKG_ROOT 的 MIME 刷新"
  fi
  pass deb_metadata "DEB 元数据/软链/desktop/7 尺寸图标通过；Depends='$depends'，Recommends 含 shared-mime-info"
  pass deb_no_plugins "DEB 解包载荷不含 .runba 或 plugins 目录"
  pass deb_file_association "DEB desktop Exec=runba %f、MimeType=application/x-runba、runba.xml 与维护脚本 DPKG_ROOT MIME 刷新通过"
}

# 从 dist AppImage 自解包到独立目录，校验 AppRun、desktop、根/各尺寸图标、
# 三件二进制同目录与无插件载荷；不挂载 FUSE、不写入系统。
extract_and_check_appimage() {
  local extract_dir="$WORK/appimage-extract"
  mkdir -p "$extract_dir"
  (cd "$extract_dir" && timeout 120 "$APPIMAGE_FILE" --appimage-extract) >"$WORK/logs/appimage-extract.log" 2>&1 || fail appimage_extract "AppImage --appimage-extract 失败"
  local root="$extract_dir/squashfs-root"
  [ -x "$root/AppRun" ] || fail appimage_layout "缺少可执行 AppRun"
  [ -f "$root/runba.desktop" ] || fail appimage_layout "缺少根 desktop"
  desktop-file-validate "$root/runba.desktop" || fail appimage_layout "根 desktop 校验失败"
  [ -L "$root/.DirIcon" ] && [ "$(readlink "$root/.DirIcon")" = "runba.png" ] || fail appimage_layout ".DirIcon 链接异常"
  [ -s "$root/runba.png" ] || fail appimage_layout "缺少根图标"
  local size
  for size in 16 32 48 64 128 256 512; do
    local icon="$root/usr/share/icons/hicolor/${size}x${size}/apps/runba.png"
    [ -s "$icon" ] || fail appimage_layout "AppImage 缺少 ${size}x${size} 图标"
    python3 - "$icon" "$size" <<'PY' || fail appimage_layout "AppImage 图标尺寸不符：$icon"
import struct, sys
p, want = sys.argv[1], int(sys.argv[2])
data = open(p, 'rb').read(24)
assert data[:8] == b'\x89PNG\r\n\x1a\n' and data[12:16] == b'IHDR'
w, h = struct.unpack('>II', data[16:24])
assert (w, h) == (want, want), (w, h)
PY
  done
  local name
  for name in runba runba-plugin-host runba-script-worker; do
    [ -f "$root/usr/bin/$name" ] && [ -x "$root/usr/bin/$name" ] || fail appimage_layout "AppImage 缺少 /usr/bin/$name"
  done
  local plugin_hit
  plugin_hit="$(find "$root" \( -name '*.runba' -o \( -type d -name 'plugins' \) \) -print -quit)"
  [ -z "$plugin_hit" ] || fail appimage_payload "AppImage 含插件载荷：$plugin_hit"
  validate_file_association_assets "$root/runba.desktop" "$root/usr/share/mime/packages/runba.xml" || \
    fail appimage_file_association "AppImage desktop/MIME 关联资源校验失败"
  pass appimage_file_association "AppImage desktop Exec=runba %f、MimeType=application/x-runba 与 runba.xml 关联资源通过"
  local runtime="$TOOL_CACHE/type2-runtime-x86_64"
  [ -f "$runtime" ] || fail appimage_runtime "缺少固定摘要 type2-runtime 缓存：$runtime"
  local runtime_sha runtime_size
  runtime_sha="$(sha256sum "$runtime" | awk '{print $1}')"
  [ "$runtime_sha" = "617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46" ] || \
    fail appimage_runtime "type2-runtime 缓存摘要不符：$runtime_sha"
  local section_info digest_off_hex digest_size_hex digest_off digest_size digest_field
  section_info="$(readelf -S -W "$runtime" 2>/dev/null)" || fail appimage_runtime "无法读取 runtime 节表"
  digest_off_hex="$(awk '$2 == ".digest_md5" {print $5; exit}' <<<"$section_info")"
  digest_size_hex="$(awk '$2 == ".digest_md5" {print $6; exit}' <<<"$section_info")"
  [[ "$digest_off_hex" =~ ^[0-9a-fA-F]+$ ]] && [[ "$digest_size_hex" =~ ^[0-9a-fA-F]+$ ]] || \
    fail appimage_runtime "无法解析 runtime .digest_md5 节"
  digest_off=$((16#$digest_off_hex))
  digest_size=$((16#$digest_size_hex))
  [ "$digest_size" -eq 16 ] || fail appimage_runtime "runtime .digest_md5 大小不是 16"
  digest_field="$(python3 - "$runtime" "$APPIMAGE_FILE" "$digest_off" "$digest_size" <<'PY'
import sys
runtime_path, app_path, off, size = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
rt = open(runtime_path, 'rb').read()
app = open(app_path, 'rb').read()
assert len(rt) <= len(app), 'AppImage smaller than runtime'
assert rt[:off] == app[:off], 'runtime prefix before .digest_md5 differs'
assert rt[off + size:] == app[off + size:len(rt)], 'runtime tail after .digest_md5 differs'
print(app[off:off + size].hex())
PY
)" || fail appimage_runtime "AppImage 内嵌 runtime（除 .digest_md5 外）与固定摘要 type2-runtime 不一致"
  pass appimage_layout "AppImage 自解包 AppRun/desktop/根图标/7 尺寸图标/三件同目录布局通过"
  pass appimage_no_plugins "AppImage 解包载荷不含 .runba 或 plugins 目录"
  pass appimage_runtime "AppImage runtime 除 appimagetool 写入的 16 字节 .digest_md5=$digest_field 外与固定摘要 type2-runtime 逐字节一致（runtime sha256=$runtime_sha size=$(stat -c %s "$runtime")）"
}

# 校验 desktop 的单文件 %f 入口（拒绝多文件/Shell 占位符）与共享 MIME XML 的
# application/x-runba、*.runba glob 和 zip 子类声明；供 DEB/AppImage 实包复用。
validate_file_association_assets() {
  local desktop="$1"
  local xml="$2"
  [ -f "$desktop" ] && [ -f "$xml" ] || return 1
  grep -Fq 'Exec=runba %f' "$desktop" || return 1
  grep -Fq 'MimeType=application/x-runba;' "$desktop" || return 1
  if grep -Eq '^Exec=.*(%F|%U|%D|%N|%\*|sh -c|bash -c)' "$desktop"; then
    return 1
  fi
  if grep -Eq '^MimeType=.*application/x-runba.*application/x-runba' "$desktop"; then
    return 1
  fi
  python3 - "$xml" <<'PY'
import sys, xml.etree.ElementTree as ET
root = ET.parse(sys.argv[1]).getroot()
ns = '{http://www.freedesktop.org/standards/shared-mime-info}'
assert root.tag == ns + 'mime-info'
types = root.findall(ns + 'mime-type')
assert len(types) == 1 and types[0].attrib.get('type') == 'application/x-runba'
m = types[0]
assert any(g.attrib.get('pattern') == '*.runba' for g in m.findall(ns + 'glob'))
assert any(c.attrib.get('type') == 'application/zip' for c in m.findall(ns + 'sub-class-of'))
PY
}

# 对给定解包根目录的三件真实二进制逐一核对 ELF64 x86-64、ldd 无缺失、关键动态
# 库存在、记录库清单与摘要；若提供 BinDir，逐字节比较输入与包内副本一致。
verify_payload_binaries() {
  local id="$1"
  local root="$2"
  local bin_rel="$3"
  local out="$WORK/evidence/payload-$id.tsv"
  : >"$out"
  local name bin header ldd_output ldd_rc libs sha source_sha expected
  for name in runba runba-plugin-host runba-script-worker; do
    bin="$root/$bin_rel/$name"
    [ -f "$bin" ] && [ ! -L "$bin" ] && [ -x "$bin" ] || fail "deps_$id" "包内二进制异常：$bin"
    header="$(readelf -h "$bin" 2>/dev/null)" || fail "deps_$id" "无法读取 ELF 头：$bin"
    grep -Eq 'Class:[[:space:]]+ELF64' <<<"$header" || fail "deps_$id" "$name 非 ELF64"
    grep -Eq 'Machine:[[:space:]]+Advanced Micro Devices X86-64$' <<<"$header" || fail "deps_$id" "$name 架构不符"
    set +e
    ldd_output="$(LC_ALL=C ldd "$bin" 2>&1)"
    ldd_rc=$?
    set -e
    [ "$ldd_rc" -eq 0 ] || fail "deps_$id" "$name ldd 退出码 $ldd_rc"
    if grep -q 'not found' <<<"$ldd_output" || grep -q 'not a dynamic executable' <<<"$ldd_output"; then
      printf '%s\n' "$ldd_output" >&2
      fail "deps_$id" "$name 存在未解析动态库"
    fi
    case "$name" in
      runba) expected="libc.so.6 libgcc_s.so.1 libm.so.6 libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb.so.1 libxcb-xkb.so.1" ;;
      runba-plugin-host) expected="libc.so.6 libgcc_s.so.1" ;;
      runba-script-worker) expected="libc.so.6 libgcc_s.so.1 libm.so.6" ;;
    esac
    local lib
    for lib in $expected; do
      grep -Fq "$lib => /" <<<"$ldd_output" || fail "deps_$id" "$name 缺少依赖 $lib"
    done
    libs="$(printf '%s\n' "$ldd_output" | awk '/=> \// {print $1}' | sort -u | tr '\n' ',' | sed 's/,$//')"
    sha="$(sha256sum "$bin" | awk '{print $1}')"
    if [ -n "$BIN_DIR" ]; then
      source_sha="$(sha256sum "$BIN_DIR/$name" | awk '{print $1}')"
      [ "$sha" = "$source_sha" ] || fail "deps_$id" "$name 与输入 BinDir 不一致（包内 $sha，输入 $source_sha）"
    fi
    printf '%s\t%s\t%s\n' "$name" "$sha" "$libs" >>"$out"
  done
  pass "deps_$id" "三件 ELF64/ldd 无缺失且关键依赖齐全（libc/libgcc/libm/xkbcommon/xcb），载荷摘要与$( [ -n "$BIN_DIR" ] && echo '输入 BinDir ' )记录一致"
}

# 断言 DEB 与 AppImage 解包出的三件二进制摘要完全相同，防止两包来自不同构建输入。
check_payload_cross_match() {
  local name sha_deb sha_app
  for name in runba runba-plugin-host runba-script-worker; do
    sha_deb="$(awk -F '\t' -v n="$name" '$1==n {print $2}' "$WORK/evidence/payload-deb.tsv")"
    sha_app="$(awk -F '\t' -v n="$name" '$1==n {print $2}' "$WORK/evidence/payload-appimage.tsv")"
    [ -n "$sha_deb" ] && [ "$sha_deb" = "$sha_app" ] || fail payload_cross_match "$name 在 DEB 与 AppImage 中摘要不一致"
  done
  pass payload_cross_match "DEB 与 AppImage 内 runba/runba-plugin-host/runba-script-worker 逐字节一致"
}

# 在全新隔离环境中运行真实二进制 --smoke，并用 Python 严格核对 JSON 的 14 项检查、
# 清理摘要与临时目录回收；任何 stderr、非零退出或项缺失都判定失败，不把空报告当通过。
run_smoke_check() {
  local id="$1"
  local binary="$2"
  local extra_env="${3:-}"
  local env_root="$WORK/smoke-$id"
  mkdir -p "$env_root/home" "$env_root/config" "$env_root/data" "$env_root/cache" "$env_root/state" "$env_root/runtime" "$env_root/tmp"
  chmod 700 "$env_root/runtime"
  local json="$WORK/evidence/smoke-$id.json"
  local err="$WORK/logs/smoke-$id.err"
  local meta="$WORK/evidence/smoke-$id.meta"
  set +e
  if [ "$extra_env" = "direct-appimage" ]; then
    env -i PATH="$PATH" HOME="$env_root/home" XDG_CONFIG_HOME="$env_root/config" \
      XDG_DATA_HOME="$env_root/data" XDG_CACHE_HOME="$env_root/cache" \
      XDG_STATE_HOME="$env_root/state" XDG_RUNTIME_DIR="$env_root/runtime" \
      TMPDIR="$env_root/tmp" APPIMAGE_EXTRACT_AND_RUN=1 LC_ALL=C \
      timeout 90 "$binary" --smoke >"$json" 2>"$err"
  else
    env -i PATH="$PATH" HOME="$env_root/home" XDG_CONFIG_HOME="$env_root/config" \
      XDG_DATA_HOME="$env_root/data" XDG_CACHE_HOME="$env_root/cache" \
      XDG_STATE_HOME="$env_root/state" XDG_RUNTIME_DIR="$env_root/runtime" \
      TMPDIR="$env_root/tmp" LC_ALL=C \
      timeout 60 "$binary" --smoke >"$json" 2>"$err"
  fi
  local rc=$?
  set -e
  printf 'rc=%s\nstderr_bytes=%s\n' "$rc" "$(stat -c %s "$err")" >"$meta"
  local direct_cleanup_count=0
  if [ "$extra_env" = "direct-appimage" ]; then
    local unexpected
    unexpected="$(find "$env_root/tmp" -mindepth 1 -maxdepth 1 ! \( -type d -name 'appimage_extracted_*' \) -print -quit)"
    [ -z "$unexpected" ] || fail "smoke_$id" "AppImage extract-and-run 在隔离 TMPDIR 留下未知文件：$unexpected"
    direct_cleanup_count="$(find "$env_root/tmp" -mindepth 1 -maxdepth 1 -type d -name 'appimage_extracted_*' | wc -l | tr -d ' ')"
    find "$env_root/tmp" -mindepth 1 -maxdepth 1 -type d -name 'appimage_extracted_*' -exec rm -rf -- {} +
    printf 'runtime_extract_dirs_removed=%s\n' "$direct_cleanup_count" >>"$meta"
  fi
  [ "$rc" -eq 0 ] || { cat "$err" >&2; fail "smoke_$id" "--smoke 退出码 $rc"; }
  [ "$(stat -c %s "$err")" -eq 0 ] || { cat "$err" >&2; fail "smoke_$id" "--smoke 输出非空 stderr"; }
  python3 - "$json" "$VERSION" "$ARCH" <<'PY' || fail "smoke_$id" "--smoke JSON 校验失败"
import json, sys
path, version, arch = sys.argv[1:4]
d = json.load(open(path, encoding='utf-8'))
assert d.get('status') == 'ok', d.get('status')
assert d.get('product') == 'runba'
assert d.get('version') == version, d.get('version')
assert d.get('mode') == 'headless-smoke'
assert d.get('dataScope') == 'isolated-temp'
assert d.get('platform') == {'os': 'linux', 'arch': 'x86_64' if arch == 'x64' else 'aarch64', 'family': 'unix'}
checks = d.get('checks', [])
assert len(checks) == 14, len(checks)
assert all(c.get('passed') is True for c in checks), [c for c in checks if not c.get('passed')]
names = [c.get('name') for c in checks]
for required in ['startup','isolated-workspace-probe','isolated-workspace-root','task-success','task-error-propagation','task-timeout','task-cancel','task-stale-generation','plugin-callback-before-shutdown','shutdown-cleanup','workspace-removed','plugin-callback-rejected-after-shutdown','submit-rejected-after-shutdown','repeat-shutdown']:
    assert required in names, required
s = d.get('shutdown', {})
assert s.get('workspaceRemoved') is True
assert s.get('callbackRejectedAfterShutdown') is True
assert s.get('submitRejectedAfterShutdown') is True
assert s.get('alreadyStoppedOnRepeat') is True
assert s.get('repeatCleanup') == []
assert 'plugin-runtime' in s.get('firstCleanup', []) and 'isolated-workspace' in s.get('firstCleanup', [])
PY
  local leftover
  leftover="$(find "$env_root/tmp" -mindepth 1 -print -quit)"
  [ -z "$leftover" ] || fail "smoke_$id" "--smoke 在隔离 TMPDIR 残留文件：$leftover"
  local user_left
  user_left="$(find "$env_root/home" "$env_root/config" "$env_root/data" "$env_root/cache" "$env_root/state" -mindepth 1 -print -quit)"
  [ -z "$user_left" ] || fail "smoke_$id" "--smoke 写入隔离 HOME/XDG：$user_left"
  local extra_detail=""
  if [ "$extra_env" = "direct-appimage" ]; then
    extra_detail="；AppImage 运行时提取目录（$direct_cleanup_count 个）均位于隔离 TMPDIR 并已清理"
  fi
  pass "smoke_$id" "隔离 --smoke 退出 0/stderr 空，14/14 检查通过且 workspaceRemoved=true，隔离目录无残留$extra_detail"
}

# 启动仅本脚本可访问的虚拟 X11 显示与 Openbox，供真实隔离首装/启动验证使用；
# 仅使用自有 PID 与独立 HOME/XDG，不连接用户真实桌面或显示号。
start_virtual_display() {
  local wm_env="$WORK/wm-env"
  mkdir -p "$wm_env/home" "$wm_env/config" "$wm_env/cache" "$wm_env/state" "$wm_env/runtime" "$wm_env/tmp"
  chmod 700 "$wm_env/runtime"
  local candidate
  DISPLAY=""
  for candidate in $(seq 100 199); do
    if [ ! -e "/tmp/.X${candidate}-lock" ]; then
      DISPLAY=":$candidate"
      break
    fi
  done
  [ -n "$DISPLAY" ] || fail virtual_display "找不到空闲隔离 X 显示号"
  env -i PATH="$PATH" HOME="$wm_env/home" TMPDIR="$wm_env/tmp" LC_ALL=C \
    Xvfb "$DISPLAY" -screen 0 1280x800x24 -nolisten tcp -ac >"$WORK/logs/xvfb.log" 2>&1 &
  XVFB_PID=$!
  local ready=0
  for _ in $(seq 1 50); do
    if xdpyinfo -display "$DISPLAY" >/dev/null 2>&1; then ready=1; break; fi
    sleep 0.1
  done
  [ "$ready" -eq 1 ] || { cat "$WORK/logs/xvfb.log" >&2; fail virtual_display "Xvfb 启动失败"; }
  env -i PATH="$PATH" HOME="$wm_env/home" XDG_CONFIG_HOME="$wm_env/config" \
    XDG_CACHE_HOME="$wm_env/cache" XDG_STATE_HOME="$wm_env/state" \
    XDG_RUNTIME_DIR="$wm_env/runtime" TMPDIR="$wm_env/tmp" DISPLAY="$DISPLAY" LC_ALL=C \
    openbox >"$WORK/logs/openbox.log" 2>&1 &
  OPENBOX_PID=$!
  local wm_ready=0
  for _ in $(seq 1 40); do
    if DISPLAY="$DISPLAY" xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id #'; then wm_ready=1; break; fi
    sleep 0.1
  done
  [ "$wm_ready" -eq 1 ] || { cat "$WORK/logs/openbox.log" >&2; fail virtual_display "Openbox 启动失败"; }
  pass virtual_display "隔离 Xvfb $DISPLAY + Openbox 就绪（独立 HOME/XDG，仅自有 PID）"
}

# 停止本脚本启动的虚拟显示与窗口管理器；只按记录的 PID 终止并等待回收。
stop_virtual_display() {
  if [ -n "${OPENBOX_PID:-}" ] && kill -0 "$OPENBOX_PID" 2>/dev/null; then
    kill "$OPENBOX_PID" 2>/dev/null || true
    wait "$OPENBOX_PID" 2>/dev/null || true
  fi
  OPENBOX_PID=""
  if [ -n "${XVFB_PID:-}" ] && kill -0 "$XVFB_PID" 2>/dev/null; then
    kill "$XVFB_PID" 2>/dev/null || true
    wait "$XVFB_PID" 2>/dev/null || true
  fi
  XVFB_PID=""
  if [ -n "${DISPLAY:-}" ]; then
    pass virtual_display_stopped "已回收自有 Openbox/Xvfb（$DISPLAY）"
  fi
  DISPLAY=""
}

# 用真实二进制在隔离 XDG 生产路径下隐藏启动再 quit，核对有序退出与插件注册表
# 为空，证明首装零插件；环境目录可后续复用于升级/卸载数据保留测试。
fresh_start_zero_plugins() {
  local id="$1"
  local binary="$2"
  local env_root="$3"
  local profile="p24g2-$id"
  mkdir -p "$env_root/home" "$env_root/config" "$env_root/data" "$env_root/cache" \
    "$env_root/state" "$env_root/runtime" "$env_root/tmp" "$env_root/share"
  chmod 700 "$env_root/runtime"
  local log="$WORK/logs/fresh-$id.log"
  local quit_log="$WORK/logs/fresh-$id.quit.log"
  local app_env=(
    PATH="$PATH" HOME="$env_root/home"
    XDG_CONFIG_HOME="$env_root/config" XDG_DATA_HOME="$env_root/data"
    XDG_CACHE_HOME="$env_root/cache" XDG_STATE_HOME="$env_root/state"
    XDG_RUNTIME_DIR="$env_root/runtime" XDG_DATA_DIRS="$env_root/share"
    TMPDIR="$env_root/tmp" DISPLAY="$DISPLAY" XDG_SESSION_TYPE=x11 LC_ALL=C.UTF-8
  )
  env -i "${app_env[@]}" "$binary" start --hidden --profile "$profile" --shortcut Ctrl+Alt+Space >"$log" 2>&1 &
  APP_PID=$!
  local registered=0
  for _ in $(seq 1 120); do
    if grep -q '原生全局快捷键已注册' "$log" 2>/dev/null; then registered=1; break; fi
    kill -0 "$APP_PID" 2>/dev/null || break
    sleep 0.15
  done
  [ "$registered" -eq 1 ] || { tail -n 40 "$log" >&2; fail "fresh_start_$id" "启动未登记快捷键或进程提前退出"; }
  sleep 1
  env -i "${app_env[@]}" "$binary" quit --profile "$profile" >"$quit_log" 2>&1 || fail "fresh_start_$id" "quit 命令失败"
  local app_rc=0 waited=0
  for _ in $(seq 1 80); do
    if ! kill -0 "$APP_PID" 2>/dev/null; then break; fi
    sleep 0.15
    waited=$((waited + 1))
  done
  if [ "$waited" -ge 80 ] && kill -0 "$APP_PID" 2>/dev/null; then
    fail "fresh_start_$id" "quit 后应用进程未退出"
  fi
  set +e
  wait "$APP_PID"
  app_rc=$?
  set -e
  APP_PID=""
  [ "$app_rc" -eq 0 ] || { tail -n 40 "$log" >&2; fail "fresh_start_$id" "应用退出码 $app_rc"; }
  grep -q '会话已有序退出' "$log" || { tail -n 40 "$log" >&2; fail "fresh_start_$id" "缺少有序退出摘要"; }
  grep -q '平台=linux' "$log" || fail "fresh_start_$id" "退出摘要平台不是 linux"
  grep -q '清理=true' "$log" || { tail -n 40 "$log" >&2; fail "fresh_start_$id" "退出摘要清理=false"; }
  local plugin_dir="$env_root/data/runba/plugins"
  [ -d "$plugin_dir" ] || fail "fresh_start_$id" "首装未创建隔离插件根目录：$plugin_dir"
  local entries
  entries="$(find "$plugin_dir" -mindepth 1 -print -quit)"
  [ -z "$entries" ] || fail "fresh_start_$id" "首装插件目录非空：$entries"
  local runba_hit
  runba_hit="$(find "$env_root" -name '*.runba' -print -quit)"
  [ -z "$runba_hit" ] || fail "fresh_start_$id" "首装隔离目录出现插件包：$runba_hit"
  local db="$env_root/data/runba/runba.sqlite3"
  [ -f "$db" ] || fail "fresh_start_$id" "首装未创建隔离数据库：$db"
  local ns_out
  ns_out="$(python3 - "$db" <<'PY'
import sqlite3, sys
con = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
rows = con.execute("select distinct namespace from settings order by namespace").fetchall()
namespaces = [r[0] for r in rows]
bad = [n for n in namespaces if n.startswith("plugin:") or n.startswith("plugin-settings:")]
print("namespaces=" + (",".join(namespaces) if namespaces else "none"))
if bad:
    raise SystemExit("plugin namespaces present: " + ",".join(bad))
PY
)" || fail "fresh_start_$id" "隔离数据库含插件命名空间"
  local log_tail
  log_tail="$(tail -n 1 "$log")"
  {
    printf 'env=%s\n' "$env_root"
    printf 'binary=%s\n' "$binary"
    printf 'profile=%s\n' "$profile"
    printf 'log_exit=%s\n' "$log_tail"
    printf 'plugin_dir_entries=0\n'
    printf 'plugin_packages=0\n'
    printf 'db_namespaces=%s\n' "$ns_out"
  } >"$WORK/evidence/fresh-$id.txt"
  pass "fresh_zero_plugins_$id" "真实隔离生产启动/quit 有序退出（清理=true），plugins 目录为空、无 .runba、DB 无 plugin 命名空间（$ns_out）"
}

# 记录系统 dpkg/缓存文件与指标，用于事后证明隔离 dpkg 测试没有写入真实系统；
# 只读 stat 与 sha256，不读取用户目录或其他进程数据。
snapshot_system_touchpoints() {
  local out="$1"
  : >"$out"
  local path
  for path in /var/lib/dpkg/status /var/log/dpkg.log /usr/share/applications/mimeinfo.cache /usr/share/icons/hicolor/icon-theme.cache /usr/share/mime/mime.cache; do
    if [ -e "$path" ]; then
      printf '%s|present|%s|%s|%s\n' "$path" "$(stat -c '%Y' "$path")" "$(stat -c '%s' "$path")" "$(sha256sum "$path" | awk '{print $1}')" >>"$out"
    else
      printf '%s|absent\n' "$path" >>"$out"
    fi
  done
}

# 初始化离线隔离 dpkg 数据库根和更新/状态目录；用 PATH 前置的假桌面缓存工具
# 吸收 postinst/postrm 调用，确保即使脚本路径出错也不会改写系统缓存。
setup_isolated_dpkg() {
  DPKG_ROOT="$WORK/dpkg-root"
  mkdir -p "$DPKG_ROOT/var/lib/dpkg/info" "$DPKG_ROOT/var/lib/dpkg/updates" \
    "$DPKG_ROOT/var/lib/dpkg/triggers" "$DPKG_ROOT/var/log" "$DPKG_ROOT/usr" \
    "$WORK/dpkg-home" "$WORK/dpkg-tmp"
  : >"$DPKG_ROOT/var/lib/dpkg/status"
  DPKG_SHIM_DIR="$WORK/dpkg-shim"
  DPKG_SHIM_LOG="$WORK/evidence/dpkg-shim.log"
  mkdir -p "$DPKG_SHIM_DIR"
  : >"$DPKG_SHIM_LOG"
  local tool
  for tool in update-desktop-database gtk-update-icon-cache update-mime-database; do
    cat >"$DPKG_SHIM_DIR/$tool" <<EOF
#!/bin/sh
{ printf '%s' '$tool'; for arg in "\$@"; do printf ' %s' "\$arg"; done; printf '\\n'; } >> '$DPKG_SHIM_LOG'
exit 0
EOF
    chmod 0755 "$DPKG_SHIM_DIR/$tool"
  done
  snapshot_system_touchpoints "$WORK/evidence/system-before.txt"
  if dpkg-query --admindir=/var/lib/dpkg -W runba >/dev/null 2>&1; then
    fail real_system_not_installed "真实系统 dpkg 数据库已存在 runba，拒绝继续隔离验收"
  fi
  printf 'real_system_runba=not-installed-before\n' >"$WORK/evidence/real-system-before.txt"
  pass dpkg_setup "隔离 dpkg 根=$DPKG_ROOT 初始化完成；系统 dpkg 未安装 runba，缓存工具 PATH shim 已就绪"
}

# 在隔离 root/admindir 下调用 dpkg，强制 non-chroot 维护脚本以让脚本看到 DPKG_ROOT，
# 强制依赖忽略仅因隔离数据库不含系统 libc 记录，禁用签名检查；真实系统数据库不参与。
run_dpkg() {
  local id="$1"
  shift
  local logfile="$WORK/logs/dpkg-$id.log"
  set +e
  env -i PATH="$DPKG_SHIM_DIR:$PATH" HOME="$WORK/dpkg-home" TMPDIR="$WORK/dpkg-tmp" LC_ALL=C.UTF-8 \
    dpkg --root="$DPKG_ROOT" --admindir="$DPKG_ROOT/var/lib/dpkg" \
      --instdir="$DPKG_ROOT" --log="$DPKG_ROOT/var/log/dpkg.log" \
      --force-script-chrootless --force-depends --no-debsig "$@" >"$logfile" 2>&1
  local rc=$?
  set -e
  printf '%s\n' "$rc" >"$WORK/evidence/dpkg-$id.rc"
  return "$rc"
}

# 读取隔离 dpkg 数据库中 runba 的状态与版本，返回“状态|版本”；未安装时返回非零。
query_isolated_dpkg() {
  dpkg-query --root="$DPKG_ROOT" --admindir="$DPKG_ROOT/var/lib/dpkg" \
    -W -f='${Status}|${Version}' runba 2>/dev/null
}

# 计算隔离用户 XDG 目录下所有文件的相对路径与 SHA-256（按路径排序），用于证明
# 升级、失败安装和卸载前后配置/数据库/插件/日志/缓存字节完全不变。
hash_user_data_tree() {
  local root="$1"
  local out="$2"
  (
    cd "$root"
    find config data cache state -type f -print0 2>/dev/null | sort -z | xargs -0 -r sha256sum
  ) >"$out"
  local count
  count="$(wc -l <"$out" | tr -d ' ')"
  [ "$count" -gt 0 ] || fail user_data_hash "隔离用户数据树为空：$root"
  printf 'files=%s\n' "$count" >"${out}.count"
}

# 由正式 0.1.0 DEB 在临时目录派生仅用于升级/故障注入的指定版本测试包；只修改
# control 版本并增加测试标记文件，mode=fail-postinst 时替换 configure 脚本注入失败；
# 普通模式保留原维护脚本，所有派生包只存在 WORK，绝不写回 dist。
build_test_version_deb() {
  local version="$1"
  local out_deb="$2"
  local mode="${3:-good}"
  local src="$WORK/test-pkg-$version-$mode"
  rm -rf -- "$src"
  mkdir -p "$src"
  dpkg-deb -R "$DEB_FILE" "$src" || fail "dpkg_upgrade_$version" "无法为升级测试解包 DEB 到 $src"
  python3 - "$src/DEBIAN/control" "$version" <<'PY' || fail "dpkg_upgrade_$version" "无法修改测试包版本为 $version"
import re, sys
path, version = sys.argv[1:3]
text = open(path, encoding='utf-8').read()
new, count = re.subn(r'(?m)^Version: .*$', f'Version: {version}', text)
assert count == 1, count
open(path, 'w', encoding='utf-8').write(new)
PY
  mkdir -p "$src/usr/lib/runba"
  printf 'upgrade-test-marker-%s\n' "$version" >"$src/usr/lib/runba/upgrade-test-marker-$version"
  if [ "$mode" = "fail-postinst" ]; then
    cat >"$src/DEBIAN/postinst" <<EOF
#!/bin/sh
set -e
case "\$1" in
  configure)
    printf 'injected postinst configure failure for $version\n' >> '$WORK/evidence/dpkg-fault-postinst.log'
    exit 1
    ;;
esac
exit 0
EOF
    chmod 0755 "$src/DEBIAN/postinst"
  fi
  dpkg-deb --root-owner-group --build "$src" "$out_deb" >"$WORK/logs/dpkg-build-test-$version-$mode.log" 2>&1 || \
    fail "dpkg_upgrade_$version" "测试包 $version ($mode) 构建失败"
}

# 构造数据流在首个 tar 成员后截断的测试 DEB：control 保持正常脚本，data.tar.gz 首个
# 成员内嵌 partial-marker 后接不完整 tar 头，用于验证 dpkg 解包阶段失败时旧版本仍保持完整。
build_partial_unpack_deb() {
  local version="$1"
  local out_deb="$2"
  local src="$WORK/partial-pkg-$version"
  local ctrl_dir="$WORK/partial-control-$version"
  local ar_dir="$WORK/partial-ar-$version"
  local ctrl_tar="$WORK/partial-control-$version.tar.gz"
  local data_tar="$WORK/partial-data-$version.tar.gz"
  rm -rf -- "$src" "$ctrl_dir" "$ar_dir"
  mkdir -p "$src" "$ctrl_dir" "$ar_dir"
  dpkg-deb -R "$DEB_FILE" "$src" || fail "dpkg_partial_unpack_$version" "无法为部分写入测试解包 DEB"
  python3 - "$src/DEBIAN/control" "$version" <<'PY' || fail "dpkg_partial_unpack_$version" "无法修改部分写入测试包版本"
import re, sys
path, version = sys.argv[1:3]
text = open(path, encoding='utf-8').read()
new, count = re.subn(r'(?m)^Version: .*$', f'Version: {version}', text)
assert count == 1, count
open(path, 'w', encoding='utf-8').write(new)
PY
  cp -a "$src/DEBIAN/." "$ctrl_dir/"
  tar -C "$ctrl_dir" -czf "$ctrl_tar" . || fail "dpkg_partial_unpack_$version" "无法构建 control.tar.gz"
  python3 - "$data_tar" "$version" <<'PY' || fail "dpkg_partial_unpack_$version" "无法构建截断 data.tar.gz"
import gzip, io, sys, tarfile
out, version = sys.argv[1:3]
marker_path = f'./usr/lib/runba/partial-marker-{version}'
buf = io.BytesIO()
with tarfile.open(fileobj=buf, mode='w', format=tarfile.GNU_FORMAT) as tf:
    data = f'partial-marker-{version}\n'.encode()
    first = tarfile.TarInfo(marker_path)
    first.size = len(data); first.mode = 0o644; first.mtime = 0
    tf.addfile(first, io.BytesIO(data))
    second_data = b'X' * 100000
    second = tarfile.TarInfo('./usr/lib/runba/partial-second')
    second.size = len(second_data); second.mode = 0o644; second.mtime = 0
    tf.addfile(second, io.BytesIO(second_data))
raw = buf.getvalue()
# 首个成员为 512 字节头 + 512 字节数据；保留后一个 tar 头的 100 字节前缀以制造部分读取失败。
truncated = raw[:1124]
with gzip.open(out, 'wb') as gz:
    gz.write(truncated)
PY
  printf '2.0\n' >"$ar_dir/debian-binary"
  cp "$ctrl_tar" "$ar_dir/control.tar.gz"
  cp "$data_tar" "$ar_dir/data.tar.gz"
  (cd "$ar_dir" && ar rcs "$out_deb" debian-binary control.tar.gz data.tar.gz) || \
    fail "dpkg_partial_unpack_$version" "ar 构建部分写入测试包失败"
  dpkg-deb -I "$out_deb" >/dev/null || fail "dpkg_partial_unpack_$version" "部分写入测试包元数据无法读取"
}

# 安装真实 0.1.0 DEB 到隔离 dpkg 根，核对数据库版本、安装布局、真实隔离 --smoke
# 与首装零插件；保留 fresh-deb 隔离 XDG 目录作为后续升级/卸载数据树。
install_isolated_deb() {
  if ! run_dpkg install-0.1.0 -i "$DEB_FILE"; then
    cat "$WORK/logs/dpkg-install-0.1.0.log" >&2
    fail dpkg_install "隔离 dpkg 安装 0.1.0 失败"
  fi
  DPKG_VERSION="$(query_isolated_dpkg)"
  [ "$DPKG_VERSION" = "install ok installed|$VERSION" ] || fail dpkg_install "安装后状态异常：$DPKG_VERSION"
  [ -L "$DPKG_ROOT/usr/bin/runba" ] && [ "$(readlink "$DPKG_ROOT/usr/bin/runba")" = "../lib/runba/runba" ] || \
    fail dpkg_install "隔离安装后 /usr/bin/runba 软链异常"
  local name
  if [ -n "$BIN_DIR" ]; then
    for name in runba runba-plugin-host runba-script-worker; do
      cmp -s "$BIN_DIR/$name" "$DPKG_ROOT/usr/lib/runba/$name" || fail dpkg_install "安装后 $name 与输入不一致"
    done
  fi
  [ -f "$DPKG_ROOT/usr/share/applications/runba.desktop" ] || fail dpkg_install "隔离安装缺少 desktop"
  pass dpkg_install "隔离 dpkg -i 安装真实 0.1.0 DEB 成功，状态=$DPKG_VERSION，软链与三件安装布局正常"
  run_smoke_check dpkg-installed "$DPKG_ROOT/usr/bin/runba"
  FRESH_DEB_ENV="$WORK/fresh-deb"
  FRESH_DEB_BIN="$DPKG_ROOT/usr/bin/runba"
  fresh_start_zero_plugins deb-installed "$FRESH_DEB_BIN" "$FRESH_DEB_ENV"
  mkdir -p "$FRESH_DEB_ENV/config/runba" \
    "$FRESH_DEB_ENV/data/runba/plugins/runba.calculator/versions/0.1.0" \
    "$FRESH_DEB_ENV/state/runba/logs"
  printf '{"fixture":"user-setting"}\n' >"$FRESH_DEB_ENV/config/runba/user-setting.json"
  printf '{"fixture":"plugin-data"}\n' >"$FRESH_DEB_ENV/data/runba/plugins/runba.calculator/versions/0.1.0/plugin.json"
  printf 'fixture-user-log\n' >"$FRESH_DEB_ENV/state/runba/logs/user.log"
  hash_user_data_tree "$FRESH_DEB_ENV" "$WORK/evidence/user-data-before.txt"
  pass user_data_seeded "隔离用户数据树已建立并记录 $(cat "$WORK/evidence/user-data-before.txt.count") 个文件摘要（含真实首装 DB/索引与插件哨兵）"
}

# 在隔离 dpkg 中执行正常升级、postinst configure 中途失败注入、同版本修正包重试
# 恢复、解包前截断包拒绝与数据摘要比较；如实记录 dpkg 不解包回滚的边界。
run_dpkg_lifecycle() {
  local upgrade_deb="$WORK/test-Runba-0.1.1-linux-x64.deb"
  build_test_version_deb 0.1.1 "$upgrade_deb" good
  if ! run_dpkg upgrade-0.1.1 -i "$upgrade_deb"; then
    cat "$WORK/logs/dpkg-upgrade-0.1.1.log" >&2
    fail dpkg_upgrade "隔离 dpkg 升级 0.1.1 失败"
  fi
  DPKG_VERSION="$(query_isolated_dpkg)"
  [ "$DPKG_VERSION" = "install ok installed|0.1.1" ] || fail dpkg_upgrade "升级后状态异常：$DPKG_VERSION"
  [ -f "$DPKG_ROOT/usr/lib/runba/upgrade-test-marker-0.1.1" ] || fail dpkg_upgrade "升级测试标记文件未安装"
  hash_user_data_tree "$FRESH_DEB_ENV" "$WORK/evidence/user-data-after-upgrade.txt"
  cmp -s "$WORK/evidence/user-data-before.txt" "$WORK/evidence/user-data-after-upgrade.txt" || \
    fail dpkg_upgrade "升级后用户数据树发生变化"
  pass dpkg_upgrade "隔离 dpkg 0.1.0→0.1.1 升级成功，状态=$DPKG_VERSION，$(cat "$WORK/evidence/user-data-before.txt.count") 个用户数据文件摘要不变"
  run_smoke_check dpkg-upgraded "$DPKG_ROOT/usr/bin/runba"

  # 解包阶段中途失败：截断 data.tar.gz 在首个 tar 成员后损坏，dpkg 必须拒绝并保持旧
  # 0.1.1 状态、三件二进制、标记与用户数据完整；随后修正包仍可继续升级。
  local partial_deb="$WORK/test-Runba-0.1.2-linux-x64-partial-unpack.deb"
  build_partial_unpack_deb 0.1.2 "$partial_deb"
  if run_dpkg partial-unpack-0.1.2 -i "$partial_deb"; then
    fail dpkg_partial_unpack_failure "截断数据流 0.1.2 测试包意外安装成功"
  fi
  DPKG_VERSION="$(query_isolated_dpkg)"
  [ "$DPKG_VERSION" = "install ok installed|0.1.1" ] || fail dpkg_partial_unpack_failure "解包中断后旧版本状态被破坏：$DPKG_VERSION"
  [ -f "$DPKG_ROOT/usr/lib/runba/upgrade-test-marker-0.1.1" ] || fail dpkg_partial_unpack_failure "解包中断后旧 0.1.1 标记丢失"
  [ ! -e "$DPKG_ROOT/usr/lib/runba/partial-marker-0.1.2" ] || fail dpkg_partial_unpack_failure "截断包部分文件已落盘，旧版本不再完整"
  local name
  if [ -n "$BIN_DIR" ]; then
    for name in runba runba-plugin-host runba-script-worker; do
      cmp -s "$BIN_DIR/$name" "$DPKG_ROOT/usr/lib/runba/$name" || fail dpkg_partial_unpack_failure "解包中断后旧 $name 被改动"
    done
  fi
  hash_user_data_tree "$FRESH_DEB_ENV" "$WORK/evidence/user-data-after-partial-unpack.txt"
  cmp -s "$WORK/evidence/user-data-before.txt" "$WORK/evidence/user-data-after-partial-unpack.txt" || \
    fail dpkg_partial_unpack_failure "解包中断后用户数据变化"
  {
    printf 'exit_code=%s\n' "$(cat "$WORK/evidence/dpkg-partial-unpack-0.1.2.rc")"
    printf 'status=%s\n' "$DPKG_VERSION"
    printf 'old_binaries_intact=1\n'
    printf 'partial_marker_absent=1\n'
  } >"$WORK/evidence/dpkg-partial-state.txt"
  pass dpkg_partial_unpack_failure "截断数据流在解包阶段被拒（rc=$(cat "$WORK/evidence/dpkg-partial-unpack-0.1.2.rc")），旧 0.1.1 状态、三件二进制、标记与用户数据完整保留"

  # 中途失败注入：0.1.2 包已解包写入新文件后，postinst configure 故意失败；dpkg 真实
  # 行为是留在 half-configured 且不回滚已解包文件，本测试记录该限制并验证用户数据安全和重试恢复。
  rm -f "$WORK/evidence/dpkg-fault-postinst.log"
  local fault_deb="$WORK/test-Runba-0.1.2-linux-x64-fail-postinst.deb"
  build_test_version_deb 0.1.2 "$fault_deb" fail-postinst
  if run_dpkg fault-upgrade -i "$fault_deb"; then
    fail dpkg_mid_upgrade_failure "注入 postinst configure 失败的 0.1.2 测试包意外成功"
  fi
  [ -f "$WORK/evidence/dpkg-fault-postinst.log" ] || fail dpkg_mid_upgrade_failure "故障注入 postinst 未被执行"
  grep -Fq 'injected postinst configure failure for 0.1.2' "$WORK/evidence/dpkg-fault-postinst.log" || \
    fail dpkg_mid_upgrade_failure "故障注入日志内容异常"
  local status_after_fault
  if ! status_after_fault="$(query_isolated_dpkg)"; then
    fail dpkg_mid_upgrade_failure "postinst 失败后无法查询隔离 dpkg 状态"
  fi
  case "$status_after_fault" in
    *half-configured*'|0.1.2') ;;
    *) fail dpkg_mid_upgrade_failure "失败后 dpkg 状态不是 half-configured|0.1.2：$status_after_fault" ;;
  esac
  [ -f "$DPKG_ROOT/usr/lib/runba/upgrade-test-marker-0.1.2" ] || \
    fail dpkg_mid_upgrade_failure "postinst 失败前没有写入 0.1.2 新文件，未覆盖中途失败场景"
  local name
  if [ -n "$BIN_DIR" ]; then
    for name in runba runba-plugin-host runba-script-worker; do
      cmp -s "$BIN_DIR/$name" "$DPKG_ROOT/usr/lib/runba/$name" || \
        fail dpkg_mid_upgrade_failure "失败后已写入的 $name 与测试基线不一致"
    done
  fi
  hash_user_data_tree "$FRESH_DEB_ENV" "$WORK/evidence/user-data-after-fault.txt"
  cmp -s "$WORK/evidence/user-data-before.txt" "$WORK/evidence/user-data-after-fault.txt" || \
    fail dpkg_mid_upgrade_failure "postinst 中途失败后用户数据变化"
  {
    printf 'exit_code=%s\n' "$(cat "$WORK/evidence/dpkg-fault-upgrade.rc")"
    printf 'status=%s\n' "$status_after_fault"
    printf 'new_marker_present=1\n'
    printf 'dpkg_automatic_rollback=0\n'
  } >"$WORK/evidence/dpkg-fault-state.txt"
  run_smoke_check dpkg-failed-configure "$DPKG_ROOT/usr/bin/runba"
  pass dpkg_mid_upgrade_failure "postinst configure 注入失败被执行（rc=$(cat "$WORK/evidence/dpkg-fault-upgrade.rc")，状态=$status_after_fault），新文件已解包写入但用户数据树摘要不变；dpkg 不自动回滚已解包文件"

  # 恢复：重新安装同版本、维护脚本修正后的 0.1.2 包，dpkg 正常 configure 并清掉半配置状态。
  local recovered_deb="$WORK/test-Runba-0.1.2-linux-x64-recovered.deb"
  build_test_version_deb 0.1.2 "$recovered_deb" good
  if ! run_dpkg retry-upgrade-0.1.2 -i "$recovered_deb"; then
    cat "$WORK/logs/dpkg-retry-upgrade-0.1.2.log" >&2
    fail dpkg_upgrade_recovery "修正后的同版本 0.1.2 重试安装失败"
  fi
  DPKG_VERSION="$(query_isolated_dpkg)"
  [ "$DPKG_VERSION" = "install ok installed|0.1.2" ] || fail dpkg_upgrade_recovery "重试恢复后状态异常：$DPKG_VERSION"
  [ -f "$DPKG_ROOT/usr/lib/runba/upgrade-test-marker-0.1.2" ] || fail dpkg_upgrade_recovery "重试恢复后缺少 0.1.2 标记"
  hash_user_data_tree "$FRESH_DEB_ENV" "$WORK/evidence/user-data-after-recovery.txt"
  cmp -s "$WORK/evidence/user-data-before.txt" "$WORK/evidence/user-data-after-recovery.txt" || \
    fail dpkg_upgrade_recovery "重试恢复后用户数据变化"
  {
    printf 'retry_exit_code=%s\n' "$(cat "$WORK/evidence/dpkg-retry-upgrade-0.1.2.rc")"
    printf 'status_after_retry=%s\n' "$DPKG_VERSION"
  } >"$WORK/evidence/dpkg-recovery-state.txt"
  pass dpkg_upgrade_recovery "同版本修正 0.1.2 重试安装成功（rc=$(cat "$WORK/evidence/dpkg-retry-upgrade-0.1.2.rc")，状态=$DPKG_VERSION），用户数据不变"

  local fail_deb="$WORK/test-Runba-0.1.3-linux-x64.deb"
  build_test_version_deb 0.1.3 "$fail_deb" good
  head -c 2048 "$fail_deb" >"$WORK/bad-0.1.3.deb"
  if run_dpkg failed-upgrade -i "$WORK/bad-0.1.3.deb"; then
    fail dpkg_failed_upgrade "截断的 0.1.3 包意外安装成功"
  fi
  DPKG_VERSION="$(query_isolated_dpkg)"
  [ "$DPKG_VERSION" = "install ok installed|0.1.2" ] || fail dpkg_failed_upgrade "截断包失败后状态被破坏：$DPKG_VERSION"
  [ -f "$DPKG_ROOT/usr/lib/runba/upgrade-test-marker-0.1.2" ] || fail dpkg_failed_upgrade "截断包失败后 0.1.2 标记丢失"
  hash_user_data_tree "$FRESH_DEB_ENV" "$WORK/evidence/user-data-after-failure.txt"
  cmp -s "$WORK/evidence/user-data-before.txt" "$WORK/evidence/user-data-after-failure.txt" || \
    fail dpkg_failed_upgrade "截断包失败后用户数据变化"
  pass dpkg_failed_upgrade "截断 0.1.3 DEB 在解包前被隔离 dpkg 拒绝（rc=$(cat "$WORK/evidence/dpkg-failed-upgrade.rc")），已装 0.1.2 与数据保持稳定"
}

# 实际执行 purge 并核对文件移除、数据库注销与数据保留；单独函数方便日志和 rc 记录。
purge_and_verify_isolated_deb() {
  if ! run_dpkg purge -P runba; then
    cat "$WORK/logs/dpkg-purge.log" >&2
    fail dpkg_purge "隔离 dpkg purge 失败"
  fi
  if query_isolated_dpkg >/dev/null 2>&1; then
    fail dpkg_purge "purge 后仍能查询到 runba 状态"
  fi
  [ ! -e "$DPKG_ROOT/usr/bin/runba" ] && [ ! -e "$DPKG_ROOT/usr/lib/runba/runba" ] || fail dpkg_purge "purge 后二进制或软链仍存在"
  [ ! -e "$DPKG_ROOT/usr/share/applications/runba.desktop" ] || fail dpkg_purge "purge 后 desktop 文件仍存在"
  [ ! -e "$DPKG_ROOT/usr/lib/runba/upgrade-test-marker-0.1.1" ] || fail dpkg_purge "purge 后 0.1.1 升级标记仍存在"
  [ ! -e "$DPKG_ROOT/usr/lib/runba/upgrade-test-marker-0.1.2" ] || fail dpkg_purge "purge 后 0.1.2 升级标记仍存在"
  if grep -q '^Package: runba$' "$DPKG_ROOT/var/lib/dpkg/status"; then
    fail dpkg_purge "purge 后隔离 dpkg status 仍有 runba 条目"
  fi
  hash_user_data_tree "$FRESH_DEB_ENV" "$WORK/evidence/user-data-after-purge.txt"
  cmp -s "$WORK/evidence/user-data-before.txt" "$WORK/evidence/user-data-after-purge.txt" || \
    fail dpkg_purge "purge 后用户数据树发生变化"
  [ -f "$FRESH_DEB_ENV/data/runba/plugins/runba.calculator/versions/0.1.0/plugin.json" ] || \
    fail dpkg_purge "purge 后插件数据哨兵丢失"
  pass dpkg_purge "隔离 dpkg purge 成功（rc=$(cat "$WORK/evidence/dpkg-purge.rc")），包文件删除，$(cat "$WORK/evidence/user-data-before.txt.count") 个用户/插件数据文件摘要不变"
}

# 审计隔离 dpkg 调用的 PATH shim 参数只落在临时 root 内、真实系统 dpkg 与缓存
# 触摸点摘要未变，证明维护脚本没有越界写入真实系统。
audit_isolated_dpkg() {
  local audit_py
  audit_py="$(python3 - "$DPKG_SHIM_LOG" "$DPKG_ROOT" <<'PY'
import sys
log_path, root = sys.argv[1:3]
lines = [l.rstrip('\n') for l in open(log_path, encoding='utf-8') if l.strip()]
tools = {}
for line in lines:
    parts = line.split()
    if not parts:
        continue
    tools[parts[0]] = tools.get(parts[0], 0) + 1
    for arg in parts[1:]:
        if arg.startswith('/') and not arg.startswith(root + '/'):
            raise SystemExit(f'cache tool touched outside root: {line}')
assert tools.get('update-desktop-database', 0) >= 3, tools
assert tools.get('gtk-update-icon-cache', 0) >= 3, tools
assert tools.get('update-mime-database', 0) >= 3, tools
print('lines=' + str(len(lines)))
print('update-desktop-database=' + str(tools.get('update-desktop-database', 0)))
print('gtk-update-icon-cache=' + str(tools.get('gtk-update-icon-cache', 0)))
print('update-mime-database=' + str(tools.get('update-mime-database', 0)))
PY
)" || fail dpkg_script_audit "维护脚本刷新路径越出隔离 root 或调用次数不足"
  {
    cat "$DPKG_SHIM_LOG"
  } >"$WORK/evidence/dpkg-shim-audit.txt"
  snapshot_system_touchpoints "$WORK/evidence/system-after.txt"
  cmp -s "$WORK/evidence/system-before.txt" "$WORK/evidence/system-after.txt" || \
    fail dpkg_system_unchanged "隔离 dpkg 验收改动了真实系统 dpkg/缓存触摸点"
  if dpkg-query --admindir=/var/lib/dpkg -W runba >/dev/null 2>&1; then
    fail dpkg_system_unchanged "真实系统 dpkg 数据库出现 runba"
  fi
  printf 'real_system_runba=not-installed-after\n' >"$WORK/evidence/real-system-after.txt"
  {
    printf '%s\n' "$audit_py"
    printf 'shimLines=%s\n' "$(grep -c . "$DPKG_SHIM_LOG")"
  } >"$WORK/evidence/dpkg-audit.txt"
  pass dpkg_script_audit "维护脚本缓存调用全部指向隔离 DPKG_ROOT（$(echo "$audit_py" | tr '\n' ' ')）"
  pass dpkg_system_unchanged "真实系统 dpkg/缓存触摸点摘要前后一致，系统 dpkg 仍无 runba"
}

# 生成实包验收 JSON 报告，汇总本次 checks、产物/输入摘要、动态库、完整 smoke
# JSON、首装零插件、隔离 dpkg 生命周期与基线声明；明确标记包来自 P23l2 基线且
# 后续必须按最终二进制重打，避免被误当作最终发行验收。
write_report() {
  local report="$1"
  mkdir -p "$(dirname "$report")"
  python3 - "$report" "$CHECKS_FILE" "$WORK" "$REPO_ROOT" "$DIST_DIR" "$VERSION" "$ARCH" <<'PY'
import hashlib, json, os, sys
report, checks_file, work, repo, dist, version, arch = sys.argv[1:8]
def read_lines(path):
    return [l.rstrip('\n') for l in open(path, encoding='utf-8')] if os.path.isfile(path) else []
def read_json(path):
    return json.load(open(path, encoding='utf-8')) if os.path.isfile(path) else None
def file_sha(path):
    return hashlib.sha256(open(path, 'rb').read()).hexdigest() if os.path.isfile(path) else None
def kv_file(path):
    out = {}
    for line in read_lines(path):
        if '=' in line:
            k, v = line.split('=', 1)
            out[k] = v
    return out
checks = []
for line in read_lines(checks_file):
    parts = line.split('\t', 2)
    if len(parts) == 3:
        checks.append({'id': parts[0], 'status': parts[1], 'detail': parts[2]})
artifacts = []
for line in read_lines(os.path.join(work, 'evidence', 'artifacts.tsv')):
    parts = line.split('\t')
    if len(parts) == 3:
        artifacts.append({'name': parts[0], 'sha256': parts[1], 'bytes': int(parts[2])})
baseline = []
for line in read_lines(os.path.join(work, 'evidence', 'baseline.tsv')):
    parts = line.split('\t')
    if len(parts) == 3:
        baseline.append({'name': parts[0], 'sha256': parts[1], 'bytes': int(parts[2])})
deps = {}
for label in ('deb', 'appimage'):
    rows = {}
    for line in read_lines(os.path.join(work, 'evidence', f'payload-{label}.tsv')):
        parts = line.split('\t', 2)
        if len(parts) == 3:
            rows[parts[0]] = {'sha256': parts[1], 'libs': [x for x in parts[2].split(',') if x]}
    deps[label] = rows
smoke = {}
for label in ('deb', 'appimage', 'appimage-direct', 'dpkg-installed', 'dpkg-upgraded', 'dpkg-failed-configure'):
    data = read_json(os.path.join(work, 'evidence', f'smoke-{label}.json'))
    if data is not None:
        meta = kv_file(os.path.join(work, 'evidence', f'smoke-{label}.meta'))
        smoke[label] = {
            'exitCode': int(meta.get('rc', '-1')),
            'stderrBytes': int(meta.get('stderr_bytes', '-1')),
            'status': data.get('status'),
            'mode': data.get('mode'),
            'dataScope': data.get('dataScope'),
            'platform': data.get('platform'),
            'version': data.get('version'),
            'checksPassed': sum(1 for c in data.get('checks', []) if c.get('passed')),
            'checksTotal': len(data.get('checks', [])),
            'checks': [{'name': c.get('name'), 'passed': c.get('passed'), 'detail': c.get('detail')} for c in data.get('checks', [])],
            'shutdown': data.get('shutdown'),
        }
fresh = {label: kv_file(os.path.join(work, 'evidence', f'fresh-{label}.txt')) for label in ('appimage', 'deb-installed')}
dpkg_audit = kv_file(os.path.join(work, 'evidence', 'dpkg-audit.txt'))
shim_lines = read_lines(os.path.join(work, 'evidence', 'dpkg-shim.log'))
evd = lambda name: os.path.join(work, 'evidence', name)
system_before = read_lines(evd('system-before.txt'))
system_after = read_lines(evd('system-after.txt'))
out = {
    'task': 'P25g4 Linux real package verification (P25l5 artifacts, WSL Ubuntu-22.04 x64)',
    'rework': ['P25g4 repack P25l5 artifacts', 'P25a Linux .runba MIME association', 'P24r-6 grouped publish rollback', 'P24r-7 strict tool digest validation', 'P24r-8 mid-upgrade failure and recovery'],
    'baselineWarning': 'Built from P25l5 artifacts snapshot in /var/tmp/runba-p25g4-stage; local unsigned packages; rebuild and reverify if artifacts change.',
    'fixtureOnly': False,
    'realReleasePackaged': True,
    'publishTransaction': 'packaging/linux/publish-release.sh backs up old five files, verifies manifest hashes, rolls back on mid-publish failure, and recovers interrupted uncommitted transactions on next run; SIGKILL/power-loss consistency is only restored on next invocation, not filesystem-atomic.',
    'rustCompiled': False,
    'version': version,
    'arch': arch,
    'distDir': dist,
    'artifacts': artifacts,
    'baselineBinaries': baseline,
    'debMetadata': kv_file(os.path.join(work, 'evidence', 'deb-meta.txt')),
    'dynamicDeps': deps,
    'smoke': smoke,
    'freshInstallZeroPlugins': fresh,
    'dpkgIsolatedLifecycle': {
        'method': 'dpkg --root/--admindir/--instdir in /tmp with --force-script-chrootless --force-depends --no-debsig and PATH shims for desktop/icon cache tools',
        'installVersion': '0.1.0',
        'upgradedVersion': '0.1.1 (test-only derived package with control version and marker; not in dist)',
        'partialUnpackVersion': '0.1.2 (test-only derived package with truncated data.tar.gz after first tar member; not in dist)',
        'midUpgradeFaultVersion': '0.1.2 (test-only derived package with postinst configure injected failure; not in dist)',
        'recoveryVersion': '0.1.2 (test-only corrected same-version package; not in dist)',
        'truncatedVersion': '0.1.3 truncated test-only package',
        'purged': True,
        'exitCodes': {
            'install': int(open(evd('dpkg-install-0.1.0.rc')).read().strip()),
            'upgrade': int(open(evd('dpkg-upgrade-0.1.1.rc')).read().strip()),
            'partialUnpack': int(open(evd('dpkg-partial-unpack-0.1.2.rc')).read().strip()),
            'midUpgradeFault': int(open(evd('dpkg-fault-upgrade.rc')).read().strip()),
            'retryUpgrade': int(open(evd('dpkg-retry-upgrade-0.1.2.rc')).read().strip()),
            'truncatedUpgrade': int(open(evd('dpkg-failed-upgrade.rc')).read().strip()),
            'purge': int(open(evd('dpkg-purge.rc')).read().strip()),
        },
        'partialUnpackFailure': kv_file(evd('dpkg-partial-state.txt')),
        'faultInjection': kv_file(evd('dpkg-fault-state.txt')),
        'recovery': kv_file(evd('dpkg-recovery-state.txt')),
        'dpkgGuarantees': {
            'unpackedFilesAutoRollback': False,
            'note': 'dpkg replaces files during unpack before postinst configure; a configure failure leaves the package half-configured and does not roll back already-unpacked files. The package keeps user XDG data untouched; recovery is retry with a corrected package or explicit reinstall/remove. Do not claim transactional rollback beyond dpkg.',
        },
        'userDataFiles': int(kv_file(evd('user-data-before.txt.count')).get('files', '0')),
        'userDataSnapshotSha256': {
            'before': file_sha(evd('user-data-before.txt')),
            'afterUpgrade': file_sha(evd('user-data-after-upgrade.txt')),
            'afterPartialUnpackReject': file_sha(evd('user-data-after-partial-unpack.txt')),
            'afterMidUpgradeFault': file_sha(evd('user-data-after-fault.txt')),
            'afterRecovery': file_sha(evd('user-data-after-recovery.txt')),
            'afterTruncatedReject': file_sha(evd('user-data-after-failure.txt')),
            'afterPurge': file_sha(evd('user-data-after-purge.txt')),
        },
        'shimAudit': dpkg_audit,
        'shimLogLines': len(shim_lines),
        'systemTouchpointsUnchanged': system_before == system_after,
        'systemBefore': system_before,
        'systemAfter': system_after,
        'systemRunbaBefore': read_lines(evd('real-system-before.txt')),
        'systemRunbaAfter': read_lines(evd('real-system-after.txt')),
    },
    'toolCache': {
        'path': os.environ.get('RUNBA_LINUX_TOOL_CACHE', '/var/tmp/runba-p24g-tools'),
        'freshExtractPerBuild': True,
        'appimagetoolSha256': 'e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03',
        'type2RuntimeSha256': '617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46',
    },
    'checks': checks,
    'passed': sum(1 for c in checks if c['status'] == 'PASS'),
    'failed': sum(1 for c in checks if c['status'] == 'FAIL'),
}
with open(report, 'w', encoding='utf-8') as f:
    json.dump(out, f, ensure_ascii=False, indent=2)
print(f"report={report} passed={out['passed']} failed={out['failed']}")
PY
}

# 主流程：校验产物与失败保护 → 分包解包/动态依赖 → 两包隔离 smoke → 首装零插件
# → 隔离 dpkg 安装/升级/失败注入/purge 数据保留与系统无写入审计 → 写报告并清理。
main() {
  parse_and_check "$@"
  setup_work
  check_artifacts
  check_failure_guards
  check_publish_rollback
  extract_and_check_deb
  extract_and_check_appimage
  verify_payload_binaries deb "$WORK/deb-root" "usr/lib/runba"
  verify_payload_binaries appimage "$WORK/appimage-extract/squashfs-root" "usr/bin"
  check_payload_cross_match
  run_smoke_check deb "$WORK/deb-root/usr/bin/runba"
  run_smoke_check appimage "$WORK/appimage-extract/squashfs-root/AppRun"
  run_smoke_check appimage-direct "$APPIMAGE_FILE" direct-appimage
  start_virtual_display
  fresh_start_zero_plugins appimage "$WORK/appimage-extract/squashfs-root/AppRun" "$WORK/fresh-appimage"
  setup_isolated_dpkg
  install_isolated_deb
  run_dpkg_lifecycle
  purge_and_verify_isolated_deb
  audit_isolated_dpkg
  stop_virtual_display
  if [ -n "$REPORT_FILE" ]; then
    write_report "$REPORT_FILE"
  fi
  SUCCESS=1
  local passed_count failed_count
  passed_count="$(grep -c $'\tPASS\t' "$CHECKS_FILE" || true)"
  failed_count="$(grep -c $'\tFAIL\t' "$CHECKS_FILE" || true)"
  log "完成：通过 $passed_count，失败 $failed_count"
}

main "$@"
