#!/usr/bin/env bash
# @author kongweiguang
# P24g Linux 打包隔离测试：只在独立 /tmp 目录用 C 编译的合成 ELF 夹具验证打包流程、
# 失败门禁、DEB/AppImage 结构、桌面集成、升级保留数据与零插件载荷；不编译 Rust、
# 不读取或打包 P23 预构建二进制、不安装/修改系统、不触碰 target/soak 或真实用户数据。
# 夹具产物仅用于验证脚本，不代表 Runba 成品；真实 Release 打包待主控提供路径。
set -euo pipefail
umask 022
export RUSTUP_AUTO_INSTALL=0

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
PACKAGE_SH="$REPO_ROOT/packaging/linux/package.sh"
FETCH_SH="$REPO_ROOT/packaging/linux/fetch-appimagetool.sh"
PUBLISH_SH="$REPO_ROOT/packaging/linux/publish-release.sh"
ASSETS_DIR="$REPO_ROOT/packaging/linux"
TOOL_CACHE="${RUNBA_LINUX_TOOL_CACHE:-/var/tmp/runba-p24g-tools}"
export RUNBA_LINUX_TOOL_CACHE="$TOOL_CACHE"
REPORT_FILE="${RUNBA_P24G_REPORT:-}"
KEEP_WORK="${RUNBA_P24G_KEEP_WORK:-0}"
WORK=""
SUCCESS=0
CHECKS_FILE=""

# 统一日志前缀与行缓冲输出，便于主控直接保存本次隔离测试证据。
log() {
  printf '[p24g-test] %s\n' "$*"
}

# 写入一条通过记录并输出摘要，避免后续报告只依赖脚本自述“成功”而无逐项证据。
pass() {
  local id="$1"
  shift
  local detail="$*"
  detail="${detail//$'\t'/ }"
  detail="${detail//$'\n'/ }"
  printf '%s\tPASS\t%s\n' "$id" "$detail" >>"$CHECKS_FILE"
  log "PASS $id $detail"
}

# 写入失败记录并退出，保留当前临时目录供排错；失败路径不生成成功报告。
fail() {
  local id="$1"
  shift
  local detail="$*"
  detail="${detail//$'\t'/ }"
  detail="${detail//$'\n'/ }"
  printf '%s\tFAIL\t%s\n' "$id" "$detail" >>"$CHECKS_FILE"
  printf '[p24g-test] FAIL %s %s\n' "$id" "$detail" >&2
  exit 1
}

# 仅清理本测试创建的临时目录；成功时默认删除，失败或显式 KEEP 时打印路径保留证据。
cleanup() {
  local rc=$?
  if [ "$SUCCESS" -eq 1 ] && [ "$KEEP_WORK" != "1" ] && [ -n "$WORK" ] && [ -d "$WORK" ]; then
    rm -rf -- "$WORK"
  elif [ -n "$WORK" ] && [ -d "$WORK" ]; then
    printf '[p24g-test] 工作目录保留：%s\n' "$WORK" >&2
  fi
  exit "$rc"
}
trap cleanup EXIT

# 建立完全隔离的 HOME/XDG/TMPDIR 与日志目录，任何打包或脚本测试都不得接触真实环境。
setup_isolation() {
  WORK="$(mktemp -d "${TMPDIR:-/tmp}/runba-p24g-test-XXXXXX")"
  CHECKS_FILE="$WORK/checks.tsv"
  : >"$CHECKS_FILE"
  mkdir -p "$WORK/env/home" "$WORK/env/config" "$WORK/env/data" "$WORK/env/cache" \
    "$WORK/env/state" "$WORK/env/runtime" "$WORK/env/tmp" "$WORK/logs" \
    "$WORK/fixture" "$WORK/deb-v1-root" "$WORK/deb-v1-control" \
    "$WORK/deb-v2-root" "$WORK/appimage-v1" "$WORK/appimage-v2"
  chmod 700 "$WORK/env/runtime"
  export HOME="$WORK/env/home"
  export XDG_CONFIG_HOME="$WORK/env/config"
  export XDG_DATA_HOME="$WORK/env/data"
  export XDG_CACHE_HOME="$WORK/env/cache"
  export XDG_STATE_HOME="$WORK/env/state"
  export XDG_RUNTIME_DIR="$WORK/env/runtime"
  export TMPDIR="$WORK/env/tmp"
  export LC_ALL=C.UTF-8
  log "work=$WORK tool_cache=$TOOL_CACHE"
}

# 检查打包脚本与资源的基础语法和 desktop 规范，先把脚本自身错误与产物问题分开定位。
check_sources() {
  bash -n "$PACKAGE_SH" || fail source_syntax "package.sh 语法检查失败"
  bash -n "$FETCH_SH" || fail source_syntax "fetch-appimagetool.sh 语法检查失败"
  bash -n "$PUBLISH_SH" || fail source_syntax "publish-release.sh 语法检查失败"
  bash -n "$ASSETS_DIR/AppRun" || fail source_syntax "AppRun 语法检查失败"
  sh -n "$ASSETS_DIR/deb/postinst" || fail source_syntax "postinst 语法检查失败"
  sh -n "$ASSETS_DIR/deb/postrm" || fail source_syntax "postrm 语法检查失败"
  desktop-file-validate "$ASSETS_DIR/runba.desktop" || fail desktop_asset "desktop 资源校验失败"
  pass source_syntax "package/fetch/AppRun/maintainer scripts 语法通过，desktop 资源校验通过"
}

# 用系统 gcc 编译合成 C ELF 夹具（明确不是产品二进制），提供 --version 以验证版本门禁；
# 仅写本次临时目录，不调用 cargo/rustc，不读取仓库 target 或 P23 预构建产物。
compile_fixture_set() {
  local out_dir="$1"
  local version="$2"
  mkdir -p "$out_dir"
  local runba_src="$WORK/fixture/runba_fixture.c"
  local sidecar_src="$WORK/fixture/sidecar_fixture.c"
  cat >"$runba_src" <<'EOF'
#include <stdio.h>
#include <string.h>
#ifndef FIXTURE_VERSION
#define FIXTURE_VERSION "1.0.0"
#endif
int main(int argc, char **argv) {
    if (argc == 2 && strcmp(argv[1], "--version") == 0) {
        puts("runba " FIXTURE_VERSION);
        return 0;
    }
    puts("runba synthetic packaging fixture (not product)");
    return 0;
}
EOF
  cat >"$sidecar_src" <<'EOF'
#include <stdio.h>
int main(void) {
    puts("synthetic sidecar fixture (not product)");
    return 0;
}
EOF
  gcc -O2 -Wall -Wextra -Werror -DFIXTURE_VERSION="\"$version\"" \
    -o "$out_dir/runba" "$runba_src"
  gcc -O2 -Wall -Wextra -Werror -o "$out_dir/runba-plugin-host" "$sidecar_src"
  gcc -O2 -Wall -Wextra -Werror -o "$out_dir/runba-script-worker" "$sidecar_src"
  chmod 0755 "$out_dir/runba" "$out_dir/runba-plugin-host" "$out_dir/runba-script-worker"
}

# 生成动态库缺失的反例夹具：把 runba 链接到一个随后不存在的 rpath 库，用真实 ldd
# 触发未解析依赖失败路径，验证打包脚本不会放过坏动态依赖。
compile_bad_dependency_fixture() {
  local out_dir="$1"
  mkdir -p "$out_dir"
  cat >"$WORK/fixture/fixture_missing.c" <<'EOF'
int fixture_missing(void) { return 42; }
EOF
  gcc -shared -fPIC -Wall -Wextra -Werror -o "$WORK/fixture/libfixturemissing.so" "$WORK/fixture/fixture_missing.c"
  cat >"$WORK/fixture/runba_bad_deps.c" <<'EOF'
#include <stdio.h>
#include <string.h>
extern int fixture_missing(void);
int main(int argc, char **argv) {
    if (argc == 2 && strcmp(argv[1], "--version") == 0) {
        puts("runba 1.0.0");
        return 0;
    }
    printf("%d\n", fixture_missing());
    return 0;
}
EOF
  gcc -O2 -Wall -Wextra -Werror -o "$out_dir/runba" "$WORK/fixture/runba_bad_deps.c" \
    -L"$WORK/fixture" -lfixturemissing -Wl,-rpath,"$WORK/fixture/absent-rpath"
  cp "$WORK/fixture/v100/runba-plugin-host" "$out_dir/runba-plugin-host"
  cp "$WORK/fixture/v100/runba-script-worker" "$out_dir/runba-script-worker"
}

# 检查工具缓存中的 AppImage 镜像与 type2-runtime 摘要匹配固定可信值，并用获取
# 脚本每次全新解包到测试临时目录；不再检查或复用任何持久化解包目录。
check_tool_cache() {
  local image="$TOOL_CACHE/appimagetool-x86_64.AppImage"
  local runtime="$TOOL_CACHE/type2-runtime-x86_64"
  if [ ! -f "$image" ] || [ ! -f "$runtime" ]; then
    log "工具缓存不完整，按固定摘要获取到 $TOOL_CACHE"
  fi
  local extract="$WORK/tool-extract-check"
  rm -rf -- "$extract"
  bash "$FETCH_SH" "$TOOL_CACHE" x64 "$extract" >"$WORK/logs/tool-fetch.log" 2>&1 || {
    cat "$WORK/logs/tool-fetch.log" >&2
    fail tool_cache "无法校验/全新解包 appimagetool 与 runtime"
  }
  local img="$extract/AppRun"
  [ -x "$img" ] || fail tool_cache "缺少全新解包的 AppRun：$img"
  [ -f "$image" ] || fail tool_cache "缺少 appimagetool 镜像：$image"
  [ -f "$runtime" ] || fail tool_cache "缺少 type2-runtime：$runtime"
  local image_sha runtime_sha apprun_ver
  image_sha="$(sha256sum "$image" | awk '{print $1}')"
  runtime_sha="$(sha256sum "$runtime" | awk '{print $1}')"
  [ "$image_sha" = "e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03" ] || \
    fail tool_cache "appimagetool 摘要不符：$image_sha"
  [ "$runtime_sha" = "617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46" ] || \
    fail tool_cache "type2-runtime 摘要不符：$runtime_sha"
  apprun_ver="$("$img" --version 2>&1 | head -n 1)" || fail tool_cache "全新解包 AppRun 无法运行"
  grep -Fq 'appimagetool' <<<"$apprun_ver" || fail tool_cache "解包 AppRun 版本输出异常：$apprun_ver"
  pass tool_cache "固定摘要缓存镜像 sha256=$image_sha、runtime sha256=$runtime_sha，全新解包 AppRun 可运行：$apprun_ver"
}

# 验证工具链校验无旁路：伪造 PATH appimagetool 与旧持久化解包目录均不得被执行；
# 环境变量覆盖工具路径必须被拒绝；被篡改的缓存镜像必须因摘要不符而被拒绝。
check_tool_bypass_protection() {
  local fake_path="$WORK/fake-path"
  local fake_cache="$WORK/cache-with-fake-extract"
  local fake_env_out="$WORK/fixture-out-fake-env"
  local fake_log="$WORK/logs/tool-no-bypass.log"
  local marker_path="$WORK/fake-path-ran"
  local marker_extract="$WORK/fake-extract-ran"
  mkdir -p "$fake_path" "$fake_cache/appimagetool-x86_64-squashfs-root"
  cat >"$fake_path/appimagetool" <<EOF
#!/bin/sh
echo fake-path > '$marker_path'
exit 97
EOF
  chmod 0755 "$fake_path/appimagetool"
  cp -- "$TOOL_CACHE/appimagetool-x86_64.AppImage" "$fake_cache/appimagetool-x86_64.AppImage"
  cp -- "$TOOL_CACHE/type2-runtime-x86_64" "$fake_cache/type2-runtime-x86_64"
  cat >"$fake_cache/appimagetool-x86_64-squashfs-root/AppRun" <<EOF
#!/bin/sh
echo stale-extract > '$marker_extract'
exit 98
EOF
  chmod 0755 "$fake_cache/appimagetool-x86_64-squashfs-root/AppRun"
  set +e
  PATH="$fake_path:$PATH" RUNBA_LINUX_TOOL_CACHE="$fake_cache" \
    bash "$PACKAGE_SH" "$WORK/fixture/v100" "$fake_env_out" 1.0.0 x64 >"$fake_log" 2>&1
  local rc=$?
  set -e
  [ "$rc" -eq 0 ] || { tail -n 60 "$fake_log" >&2; fail tool_no_bypass "使用伪造 PATH/旧提取目录时打包失败"; }
  [ ! -e "$marker_path" ] || fail tool_no_bypass "执行了 PATH 中的伪造 appimagetool"
  [ ! -e "$marker_extract" ] || fail tool_no_bypass "复用了旧的持久化解包目录"
  pass tool_no_bypass "PATH 伪造 appimagetool 与旧缓存提取目录均未被执行，固定摘要镜像全新解包完成打包"

  local override_out="$WORK/fixture-out-override"
  local override_log="$WORK/logs/tool-override-rejected.log"
  set +e
  RUNBA_APPIMAGETOOL=/bin/true bash "$PACKAGE_SH" "$WORK/fixture/v100" "$override_out" 1.0.0 x64 >"$override_log" 2>&1
  rc=$?
  set -e
  [ "$rc" -ne 0 ] || fail tool_override "环境变量覆盖工具路径未被拒绝"
  grep -Fq '禁止通过 RUNBA_APPIMAGETOOL' "$override_log" || fail tool_override "拒绝原因缺失"
  [ ! -e "$override_out" ] || [ -z "$(find "$override_out" -mindepth 1 -print -quit)" ] || fail tool_override "被拒绝后仍产生输出"
  pass tool_override "RUNBA_APPIMAGETOOL 覆盖被明确拒绝且未产生输出"

  local tampered_cache="$WORK/cache-tampered"
  local tampered_out="$WORK/fixture-out-tampered"
  local tampered_log="$WORK/logs/tool-tampered.log"
  mkdir -p "$tampered_cache"
  cp -- "$TOOL_CACHE/appimagetool-x86_64.AppImage" "$tampered_cache/appimagetool-x86_64.AppImage"
  printf 'TAMPER' >>"$tampered_cache/appimagetool-x86_64.AppImage"
  cp -- "$TOOL_CACHE/type2-runtime-x86_64" "$tampered_cache/type2-runtime-x86_64"
  set +e
  RUNBA_LINUX_TOOL_CACHE="$tampered_cache" bash "$PACKAGE_SH" "$WORK/fixture/v100" "$tampered_out" 1.0.0 x64 >"$tampered_log" 2>&1
  rc=$?
  set -e
  [ "$rc" -ne 0 ] || fail tool_tampered "被篡改缓存镜像未被拒绝"
  grep -Fq 'appimagetool 缓存摘要不符' "$tampered_log" || fail tool_tampered "拒绝原因不是摘要不符"
  [ ! -e "$tampered_out" ] || [ -z "$(find "$tampered_out" -mindepth 1 -print -quit)" ] || fail tool_tampered "拒绝后仍产生输出"
  pass tool_tampered "被篡改 appimagetool 缓存镜像因摘要不符被拒绝且未产生输出"
}

# 验证整组发布中途替换失败会逆序恢复旧五件并清理事务目录，不留下新旧混合产物；
# 通过在测试 PATH 放 mv 包装器对第三个目标 .deb 的真实替换调用注入失败，不改发布脚本逻辑。
check_publish_rollback() {
  local id="publish_rollback"
  local out_dir="$WORK/fixture-out-rollback"
  local app_name="Runba-1.0.0-linux-x64.AppImage"
  local deb_name="Runba-1.0.0-linux-x64.deb"
  local logfile="$WORK/logs/$id.log"
  mkdir -p "$out_dir"
  local name
  for name in "$app_name" "${app_name}.sha256" "$deb_name" "${deb_name}.sha256" SHA256SUMS; do
    printf 'OLD-%s\n' "$name" >"$out_dir/$name"
  done
  local old_hashes new_hashes
  old_hashes="$(cd "$out_dir" && sha256sum * | LC_ALL=C sort)"
  local shim_dir="$WORK/mv-shim"
  local real_mv
  real_mv="$(command -v mv)"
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
  PATH="$shim_dir:$PATH" bash "$PACKAGE_SH" "$WORK/fixture/v100" "$out_dir" 1.0.0 x64 >"$logfile" 2>&1
  local rc=$?
  set -e
  [ "$rc" -ne 0 ] || fail "$id" "注入 mv 替换失败的打包却返回 0"
  grep -Fq '替换目标失败' "$logfile" || { tail -n 50 "$logfile" >&2; fail "$id" "日志缺少替换失败原因"; }
  grep -Fq '已回滚' "$logfile" || { tail -n 50 "$logfile" >&2; fail "$id" "日志缺少回滚确认"; }
  new_hashes="$(cd "$out_dir" && sha256sum * | LC_ALL=C sort)"
  [ "$old_hashes" = "$new_hashes" ] || fail "$id" "中途失败后旧五件被改变或出现混合产物"
  local leftover
  leftover="$(find "$out_dir" -maxdepth 1 \( -name '.runba-p24g-txn-*' -o -name '.runba-p24g-out-*' \) -print -quit)"
  [ -z "$leftover" ] || fail "$id" "回滚后残留隐藏事务/暂存目录：$leftover"
  pass "$id" "替换第三个目标失败后整组回滚成功：旧五件逐字节恢复且无隐藏事务目录残留"
}

# 记录夹具三件 ELF 架构与摘要，证明测试输入来自本次合成构建而非仓库产物。
record_fixture() {
  local dir="$1"
  local label="$2"
  local name
  local detail=""
  for name in runba runba-plugin-host runba-script-worker; do
    [ -x "$dir/$name" ] || fail "fixture_$label" "夹具缺少 $name"
    readelf -h "$dir/$name" | grep -Eq 'Machine:[[:space:]]+Advanced Micro Devices X86-64' || \
      fail "fixture_$label" "$name 夹具架构异常"
    detail="$detail $name=$(sha256sum "$dir/$name" | awk '{print $1}')"
  done
  pass "fixture_$label" "合成 C ELF 夹具 x86-64：$detail"
}

# 运行一次预期成功的打包，保存日志并断言返回码、最终摘要与不留打包临时目录。
run_package_ok() {
  local id="$1"
  local bin_dir="$2"
  local out_dir="$3"
  local version="$4"
  local arch="$5"
  local logfile="$WORK/logs/$id.log"
  if ! bash "$PACKAGE_SH" "$bin_dir" "$out_dir" "$version" "$arch" >"$logfile" 2>&1; then
    tail -n 80 "$logfile" >&2
    fail "$id" "打包命令非零退出，日志 $logfile"
  fi
  grep -q '^\[linux-package\] PASS ' "$logfile" || fail "$id" "打包日志缺少 PASS 摘要"
  local leftover
  leftover="$(find "$WORK/env/tmp" -maxdepth 1 -name 'runba-p24g-package-*' -print -quit)"
  [ -z "$leftover" ] || fail "$id" "打包临时目录未清理：$leftover"
  pass "$id" "Exit 0，日志 $logfile，打包临时目录已清理"
}

# 运行一次预期失败的打包，断言非零退出、日志包含指定原因且 OutDir 未留下任何成品文件；
# 用于证明错误架构、缺 sidecar、坏依赖与版本不符会在发布前被拦截。
run_package_fail() {
  local id="$1"
  local bin_dir="$2"
  local out_dir="$3"
  local version="$4"
  local arch="$5"
  local pattern="$6"
  local logfile="$WORK/logs/$id.log"
  set +e
  bash "$PACKAGE_SH" "$bin_dir" "$out_dir" "$version" "$arch" >"$logfile" 2>&1
  local rc=$?
  set -e
  [ "$rc" -ne 0 ] || fail "$id" "预期失败但退出码为 0"
  grep -Fq "$pattern" "$logfile" || {
    tail -n 40 "$logfile" >&2
    fail "$id" "失败原因未包含期望文本：$pattern"
  }
  if [ -e "$out_dir" ] && [ -n "$(find "$out_dir" -mindepth 1 -maxdepth 1 -print -quit)" ]; then
    fail "$id" "失败后 OutDir 残留文件：$(find "$out_dir" -mindepth 1 -maxdepth 1 -printf '%f ')"
  fi
  pass "$id" "按预期拒绝（rc=$rc，原因含 '$pattern'），未发布任何成品"
}

# 验证五个预期交付文件名与全部校验文件；使用最终目录重新计算 sha256 防止只信日志。
check_artifacts_and_checksums() {
  local id="$1"
  local out_dir="$2"
  local version="$3"
  local arch="$4"
  local app_name="Runba-${version}-linux-${arch}.AppImage"
  local deb_name="Runba-${version}-linux-${arch}.deb"
  local expected app_sha deb_sha
  expected="$(printf '%s\n' "$app_name" "${app_name}.sha256" "$deb_name" "${deb_name}.sha256" SHA256SUMS | sort)"
  local actual
  actual="$(find "$out_dir" -mindepth 1 -maxdepth 1 -printf '%f\n' | sort)"
  [ "$actual" = "$expected" ] || fail "$id" "OutDir 文件集合不符：$actual"
  (
    cd "$out_dir"
    sha256sum -c SHA256SUMS >/dev/null
    sha256sum -c "${app_name}.sha256" >/dev/null
    sha256sum -c "${deb_name}.sha256" >/dev/null
  ) || fail "$id" "sha256sum -c 校验失败"
  app_sha="$(sha256sum "$out_dir/$app_name" | awk '{print $1}')"
  deb_sha="$(sha256sum "$out_dir/$deb_name" | awk '{print $1}')"
  grep -Fq "$app_name" "$out_dir/SHA256SUMS" || fail "$id" "SHA256SUMS 缺少 AppImage 行"
  grep -Fq "$deb_name" "$out_dir/SHA256SUMS" || fail "$id" "SHA256SUMS 缺少 DEB 行"
  printf '%s\n%s\n' "$app_sha" "$deb_sha" >"$WORK/logs/$id.hashes"
  pass "$id" "5 个文件齐全且 sha256sum -c 通过：AppImage=$app_sha DEB=$deb_sha"
}

# 读取 PNG IHDR 尺寸做图标资源验证，只依赖 Python 标准库，避免用文件名代替真实尺寸。
check_png_size() {
  local path="$1"
  local expected_w="$2"
  local expected_h="$3"
  python3 - "$path" "$expected_w" "$expected_h" <<'PY'
import struct, sys
path, ew, eh = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
with open(path, 'rb') as f:
    data = f.read(24)
if data[:8] != b'\x89PNG\r\n\x1a\n' or data[12:16] != b'IHDR':
    raise SystemExit(f'not a PNG: {path}')
w, h = struct.unpack('>II', data[16:24])
if (w, h) != (ew, eh):
    raise SystemExit(f'PNG size mismatch {path}: {w}x{h} != {ew}x{eh}')
PY
}

# 核对 AppImage：运行时偏移、可执行 ELF、解包后三件二进制同目录且逐字节等于夹具、
# desktop/图标/AppRun 有效、无插件载荷，并真实运行 AppRun 与 extract-and-run 版本检查。
check_appimage() {
  local id="$1"
  local out_dir="$2"
  local bin_dir="$3"
  local version="$4"
  local arch="$5"
  local app_name="Runba-${version}-linux-${arch}.AppImage"
  local app="$out_dir/$app_name"
  [ -x "$app" ] || fail "$id" "AppImage 不可执行"
  readelf -h "$app" | grep -Eq 'Class:[[:space:]]+ELF64' || fail "$id" "AppImage 不是 ELF64"
  local offset
  offset="$("$app" --appimage-offset 2>/dev/null)"
  [[ "$offset" =~ ^[0-9]+$ ]] && [ "$offset" -gt 0 ] || fail "$id" "--appimage-offset 异常：$offset"
  local extract_dir="$WORK/extract-$id"
  rm -rf -- "$extract_dir"
  mkdir -p "$extract_dir"
  ( cd "$extract_dir" && timeout 120 "$app" --appimage-extract >/dev/null ) || fail "$id" "AppImage --appimage-extract 失败"
  local root="$extract_dir/squashfs-root"
  local name
  for name in runba runba-plugin-host runba-script-worker; do
    [ -x "$root/usr/bin/$name" ] || fail "$id" "AppImage 缺少 $name"
    cmp -s "$bin_dir/$name" "$root/usr/bin/$name" || fail "$id" "AppImage 内 $name 与输入不一致"
  done
  [ -x "$root/AppRun" ] || fail "$id" "AppImage 缺少可执行 AppRun"
  [ -f "$root/runba.desktop" ] || fail "$id" "AppImage 缺少根 desktop"
  desktop-file-validate "$root/runba.desktop" || fail "$id" "AppImage desktop 校验失败"
  [ -L "$root/.DirIcon" ] && [ "$(readlink "$root/.DirIcon")" = "runba.png" ] || fail "$id" ".DirIcon 链接异常"
  check_png_size "$root/runba.png" 512 512 || fail "$id" "AppImage 根图标尺寸异常"
  local size
  for size in 16 32 48 64 128 256 512; do
    check_png_size "$root/usr/share/icons/hicolor/${size}x${size}/apps/runba.png" "$size" "$size" || \
      fail "$id" "AppImage hicolor ${size} 图标尺寸异常"
  done
  local plugin_hit
  plugin_hit="$(find "$root" \( -name '*.runba' -o \( -type d -name 'plugins' \) \) -print -quit)"
  [ -z "$plugin_hit" ] || fail "$id" "AppImage 含插件载荷：$plugin_hit"
  local run_out
  run_out="$(timeout 20 env -i PATH="$PATH" HOME="$WORK/env/home" XDG_CONFIG_HOME="$WORK/env/config" \
    XDG_DATA_HOME="$WORK/env/data" XDG_CACHE_HOME="$WORK/env/cache" XDG_STATE_HOME="$WORK/env/state" \
    XDG_RUNTIME_DIR="$WORK/env/runtime" LC_ALL=C "$root/AppRun" --version)"
  [ "$run_out" = "runba $version" ] || fail "$id" "AppRun --version 输出异常：$run_out"
  run_out="$(timeout 60 env -i PATH="$PATH" HOME="$WORK/env/home" XDG_CONFIG_HOME="$WORK/env/config" \
    XDG_DATA_HOME="$WORK/env/data" XDG_CACHE_HOME="$WORK/env/cache" XDG_STATE_HOME="$WORK/env/state" \
    XDG_RUNTIME_DIR="$WORK/env/runtime" TMPDIR="$WORK/env/tmp" APPIMAGE_EXTRACT_AND_RUN=1 \
    LC_ALL=C "$app" --version)"
  [ "$run_out" = "runba $version" ] || fail "$id" "AppImage extract-and-run 输出异常：$run_out"
  pass "$id" "AppImage offset=$offset，解包布局/图标/desktop/零插件通过，AppRun 与 extract-and-run 输出 'runba $version'"
}

# 核对 DEB 元数据、解包布局、/usr/bin/runba 相对软链、三件 sidecar 同目录、desktop
# 与各尺寸图标、无插件载荷，并运行解包后的软链入口验证版本。
check_deb() {
  local id="$1"
  local out_dir="$2"
  local bin_dir="$3"
  local version="$4"
  local arch="$5"
  local deb_name="Runba-${version}-linux-${arch}.deb"
  local deb="$out_dir/$deb_name"
  local deb_arch="amd64"
  [ "$arch" = "arm64" ] && deb_arch="arm64"
  [ "$(dpkg-deb -f "$deb" Package)" = "runba" ] || fail "$id" "DEB Package 不正确"
  [ "$(dpkg-deb -f "$deb" Version)" = "$version" ] || fail "$id" "DEB Version 不正确"
  [ "$(dpkg-deb -f "$deb" Architecture)" = "$deb_arch" ] || fail "$id" "DEB Architecture 不正确"
  local depends
  depends="$(dpkg-deb -f "$deb" Depends)"
  grep -Fq 'libc6' <<<"$depends" || fail "$id" "DEB Depends 未包含 libc6：$depends"
  local root="$WORK/deb-v1-root"
  local control="$WORK/deb-v1-control"
  rm -rf -- "$root" "$control"
  mkdir -p "$root" "$control"
  dpkg-deb -x "$deb" "$root"
  dpkg-deb -e "$deb" "$control"
  local name
  for name in runba runba-plugin-host runba-script-worker; do
    [ -x "$root/usr/lib/runba/$name" ] || fail "$id" "DEB 缺少 usr/lib/runba/$name"
    cmp -s "$bin_dir/$name" "$root/usr/lib/runba/$name" || fail "$id" "DEB 内 $name 与输入不一致"
  done
  [ -L "$root/usr/bin/runba" ] || fail "$id" "/usr/bin/runba 不是软链"
  [ "$(readlink "$root/usr/bin/runba")" = "../lib/runba/runba" ] || fail "$id" "/usr/bin/runba 软链目标异常"
  if [ -L "$root/usr/share/applications/runba.desktop" ]; then
    fail "$id" "desktop 文件不应是符号链接"
  fi
  desktop-file-validate "$root/usr/share/applications/runba.desktop" || fail "$id" "DEB desktop 校验失败"
  local size
  for size in 16 32 48 64 128 256 512; do
    check_png_size "$root/usr/share/icons/hicolor/${size}x${size}/apps/runba.png" "$size" "$size" || \
      fail "$id" "DEB hicolor ${size} 图标尺寸异常"
  done
  local plugin_hit
  plugin_hit="$(find "$root" \( -name '*.runba' -o \( -type d -name 'plugins' \) \) -print -quit)"
  [ -z "$plugin_hit" ] || fail "$id" "DEB 含插件载荷：$plugin_hit"
  local run_out
  run_out="$(timeout 20 env -i PATH="$PATH" HOME="$WORK/env/home" XDG_CONFIG_HOME="$WORK/env/config" \
    XDG_DATA_HOME="$WORK/env/data" XDG_CACHE_HOME="$WORK/env/cache" XDG_STATE_HOME="$WORK/env/state" \
    XDG_RUNTIME_DIR="$WORK/env/runtime" LC_ALL=C "$root/usr/bin/runba" --version)"
  [ "$run_out" = "runba $version" ] || fail "$id" "DEB 软链入口 --version 异常：$run_out"
  pass "$id" "DEB 元数据 Arch=$deb_arch Depends='$depends'，三件同目录、软链、desktop/图标/零插件与版本检查通过"
}

# 在隔离根内运行 DEB maintainer scripts（通过 DPKG_ROOT 限定写入范围），核对不创建
# 用户目录文件且 postinst/postrm 退出 0；不把脚本指向真实系统根。
check_maintainer_scripts() {
  local id="$1"
  local root="$WORK/deb-v1-root"
  local control="$WORK/deb-v1-control"
  local fresh_home="$WORK/maintainer-home"
  rm -rf -- "$fresh_home"
  mkdir -p "$fresh_home"
  local before_count after_count
  before_count="$(find "$fresh_home" -mindepth 1 | wc -l | tr -d ' ')"
  if ! env -i PATH="$PATH" HOME="$fresh_home" DPKG_ROOT="$root" LC_ALL=C.UTF-8 \
      sh "$control/postinst" configure >"$WORK/logs/postinst.log" 2>&1; then
    cat "$WORK/logs/postinst.log" >&2
    fail "$id" "postinst configure 失败"
  fi
  if ! env -i PATH="$PATH" HOME="$fresh_home" DPKG_ROOT="$root" LC_ALL=C.UTF-8 \
      sh "$control/postrm" remove >"$WORK/logs/postrm.log" 2>&1; then
    cat "$WORK/logs/postrm.log" >&2
    fail "$id" "postrm remove 失败"
  fi
  after_count="$(find "$fresh_home" -mindepth 1 | wc -l | tr -d ' ')"
  [ "$before_count" = "0" ] && [ "$after_count" = "0" ] || \
    fail "$id" "maintainer scripts 在隔离 HOME 创建了文件：$after_count"
  [ -f "$root/usr/share/applications/runba.desktop" ] || fail "$id" "postinst 后 desktop 丢失"
  pass "$id" "postinst configure / postrm remove 在 DPKG_ROOT=$root 下退出 0，隔离 HOME 无文件写入"
}

# 生成并核对升级场景：先安装 v1 的 DEB 载荷并准备隔离用户数据（配置、数据库、日志、
# 已装插件数据哨兵），再覆盖解包 v2 DEB 并重跑 postinst，验证二进制更新而用户数据字节不变。
check_upgrade_preserves_data() {
  local id="$1"
  local v1_out="$2"
  local v2_out="$3"
  local root="$WORK/deb-v1-root"
  local control="$WORK/deb-v1-control"
  local up_root="$WORK/upgrade-env"
  local up_config="$up_root/config"
  local up_data="$up_root/data"
  local up_state="$up_root/state"
  local up_cache="$up_root/cache"
  rm -rf -- "$up_root"
  mkdir -p "$up_config/runba" "$up_data/runba/data" "$up_data/runba/plugins/runba.calculator/1.0.0" \
    "$up_state/runba/logs" "$up_cache/runba"
  printf 'fixture-config-v1\n' >"$up_config/runba/config.json"
  printf 'fixture-db-v1\n' >"$up_data/runba/data/runba.sqlite3"
  printf 'fixture-plugin-v1\n' >"$up_data/runba/plugins/runba.calculator/1.0.0/plugin.json"
  printf 'fixture-log-v1\n' >"$up_state/runba/logs/runba.log"
  local data_files=(
    "$up_config/runba/config.json"
    "$up_data/runba/data/runba.sqlite3"
    "$up_data/runba/plugins/runba.calculator/1.0.0/plugin.json"
    "$up_state/runba/logs/runba.log"
  )
  sha256sum "${data_files[@]}" | sed "s#${WORK}##g" >"$WORK/logs/upgrade-before.sha256"
  local deb2="$v2_out/Runba-1.0.1-linux-x64.deb"
  dpkg-deb -x "$deb2" "$root" || fail "$id" "v2 DEB 覆盖解包失败"
  rm -rf -- "$control"
  mkdir -p "$control"
  dpkg-deb -e "$deb2" "$control"
  env -i PATH="$PATH" HOME="$WORK/env/home" DPKG_ROOT="$root" LC_ALL=C.UTF-8 \
    sh "$control/postinst" configure >"$WORK/logs/upgrade-postinst.log" 2>&1 || {
      cat "$WORK/logs/upgrade-postinst.log" >&2
      fail "$id" "升级 postinst 失败"
    }
  local run_out
  run_out="$(timeout 20 env -i PATH="$PATH" HOME="$WORK/env/home" XDG_CONFIG_HOME="$up_config" \
    XDG_DATA_HOME="$up_data" XDG_CACHE_HOME="$up_cache" XDG_STATE_HOME="$up_state" \
    XDG_RUNTIME_DIR="$WORK/env/runtime" LC_ALL=C "$root/usr/bin/runba" --version)"
  [ "$run_out" = "runba 1.0.1" ] || fail "$id" "升级后入口版本异常：$run_out"
  sha256sum "${data_files[@]}" | sed "s#${WORK}##g" >"$WORK/logs/upgrade-after.sha256"
  cmp -s "$WORK/logs/upgrade-before.sha256" "$WORK/logs/upgrade-after.sha256" || \
    fail "$id" "升级后用户数据发生变化"
  [ -f "$up_data/runba/plugins/runba.calculator/1.0.0/plugin.json" ] || \
    fail "$id" "升级后插件数据丢失"
  pass "$id" "v1→v2 覆盖解包后 /usr/bin/runba 报告 1.0.1，4 个用户/插件数据哨兵 SHA-256 不变"
}

# 验证启动时恢复上次异常中断的未提交事务：伪造半替换 OutDir、旧备份与清单，
# 再让本次新发布在第三个文件失败；日志须先确认恢复旧事务、随后回滚新事务，最终仍为旧五件。
check_publish_recovery() {
  local id="publish_recovery"
  local out_dir="$WORK/fixture-out-recovery"
  local stage_dir="$WORK/fixture-out-v1"
  local app_name="Runba-1.0.0-linux-x64.AppImage"
  local deb_name="Runba-1.0.0-linux-x64.deb"
  local logfile="$WORK/logs/$id.log"
  local name old_hashes final_hashes
  mkdir -p "$out_dir"
  for name in "$app_name" "${app_name}.sha256" "$deb_name" "${deb_name}.sha256" SHA256SUMS; do
    printf 'OLD-%s\n' "$name" >"$out_dir/$name"
  done
  old_hashes="$(cd "$out_dir" && sha256sum * | LC_ALL=C sort)"
  local txn="$out_dir/.runba-p24g-txn-RECOVERTEST"
  mkdir -p "$txn/backup" "$txn/new"
  : >"$txn/manifest"
  for name in "$app_name" "${app_name}.sha256" "$deb_name" "${deb_name}.sha256" SHA256SUMS; do
    cp -p -- "$out_dir/$name" "$txn/backup/$name"
    printf '%s\t1\t%s\n' "$name" "$(sha256sum "$out_dir/$name" | awk '{print $1}')" >>"$txn/manifest"
  done
  printf 'HALF-NEW\n' >"$out_dir/$app_name"
  printf 'HALF-NEW\n' >"$out_dir/${app_name}.sha256"
  printf 'HALF-NEW\n' >"$out_dir/$deb_name"
  local shim_dir="$WORK/mv-shim-recovery"
  local real_mv
  real_mv="$(command -v mv)"
  mkdir -p "$shim_dir"
  cat >"$shim_dir/mv" <<EOF
#!/usr/bin/env bash
for arg in "\$@"; do
  case "\$arg" in
    */.runba-p24g-txn-*/new/$deb_name)
      exit 1
      ;;
  esac
done
exec '$real_mv' "\$@"
EOF
  chmod 0755 "$shim_dir/mv"
  set +e
  PATH="$shim_dir:$PATH" bash "$PUBLISH_SH" "$stage_dir" "$out_dir" >"$logfile" 2>&1
  local rc=$?
  set -e
  [ "$rc" -ne 0 ] || fail "$id" "注入新事务失败时恢复测试意外成功"
  grep -Fq '已恢复上次中断事务' "$logfile" || { tail -n 40 "$logfile" >&2; fail "$id" "未记录上次中断事务恢复"; }
  grep -Fq '已回滚' "$logfile" || { tail -n 40 "$logfile" >&2; fail "$id" "新事务失败后未回滚"; }
  final_hashes="$(cd "$out_dir" && sha256sum * | LC_ALL=C sort)"
  [ "$old_hashes" = "$final_hashes" ] || fail "$id" "恢复旧事务或回滚新事务后旧五件不一致"
  [ "$(find "$out_dir" -maxdepth 1 -name '.runba-p24g-txn-*' -print -quit)" = "" ] || fail "$id" "遗留事务目录未清理"
  pass "$id" "启动先恢复半替换旧事务、随后新发布中途失败再回滚，最终旧五件逐字节不变且无隐藏事务目录"
}

# 用 Python 标准库汇总逐项检查与工具/产物摘要写入可选 JSON 报告；报告明确标记
# fixtureOnly 与 realReleasePackaged=false，避免被误读为正式发行验收证据。
write_report() {
  local report="$1"
  local app_sha deb_sha v1_app_sha v1_deb_sha
  v1_app_sha="$(sed -n '1p' "$WORK/logs/artifacts_v1.hashes" 2>/dev/null || true)"
  v1_deb_sha="$(sed -n '2p' "$WORK/logs/artifacts_v1.hashes" 2>/dev/null || true)"
  app_sha="$(sed -n '1p' "$WORK/logs/artifacts_v2.hashes" 2>/dev/null || true)"
  deb_sha="$(sed -n '2p' "$WORK/logs/artifacts_v2.hashes" 2>/dev/null || true)"
  mkdir -p "$(dirname "$report")"
  python3 - "$report" "$CHECKS_FILE" "$WORK" "$TOOL_CACHE" "$v1_app_sha" "$v1_deb_sha" "$app_sha" "$deb_sha" <<'PY'
import hashlib, json, os, sys
report, checks_file, work, tool_cache, v1_app, v1_deb, v2_app, v2_deb = sys.argv[1:9]
checks = []
with open(checks_file, encoding='utf-8') as f:
    for line in f:
        parts = line.rstrip('\n').split('\t', 2)
        if len(parts) == 3:
            checks.append({'id': parts[0], 'status': parts[1], 'detail': parts[2]})
def file_info(path):
    if not path or not os.path.isfile(path):
        return None
    data = open(path, 'rb').read()
    return {'path': path, 'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}
tools = {
    'cacheDir': tool_cache,
    'appimagetoolImage': file_info(os.path.join(tool_cache, 'appimagetool-x86_64.AppImage')),
    'freshExtractPerBuild': True,
    'type2Runtime': file_info(os.path.join(tool_cache, 'type2-runtime-x86_64')),
}
out = {
    'task': 'P24g Linux packaging isolated flow test',
    'fixtureOnly': True,
    'realReleasePackaged': False,
    'rustCompiled': False,
    'environment': {'os': 'WSL Ubuntu-22.04', 'arch': os.uname().machine},
    'tools': tools,
    'fixtureArtifacts': {
        'v1_0_0': {'appimageSha256': v1_app, 'debSha256': v1_deb},
        'v1_0_1': {'appimageSha256': v2_app, 'debSha256': v2_deb},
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

# 主流程：编译夹具并依次测试成功路径、两种包结构、脚本隔离、升级数据保留、
# 负向门禁与最终清理；所有断言失败立即停止，不发布任何 dist 产物。
main() {
  setup_isolation
  log "RUSTUP_AUTO_INSTALL=$RUSTUP_AUTO_INSTALL；本测试不调用 cargo/rustc"
  check_sources
  compile_fixture_set "$WORK/fixture/v100" "1.0.0"
  compile_fixture_set "$WORK/fixture/v101" "1.0.1"
  compile_bad_dependency_fixture "$WORK/fixture/bad-deps"
  record_fixture "$WORK/fixture/v100" v100
  check_tool_cache
  check_tool_bypass_protection

  local out_v1="$WORK/fixture-out-v1"
  local out_v2="$WORK/fixture-out-v2"
  run_package_ok package_v1_ok "$WORK/fixture/v100" "$out_v1" 1.0.0 x64
  check_artifacts_and_checksums artifacts_v1 "$out_v1" 1.0.0 x64
  check_appimage appimage_v1 "$out_v1" "$WORK/fixture/v100" 1.0.0 x64
  check_deb deb_v1 "$out_v1" "$WORK/fixture/v100" 1.0.0 x64
  check_maintainer_scripts maintainer_scripts
  local leftover
  leftover="$(find "$out_v1" -maxdepth 1 \( -name '.runba-p24g-out-*' -o -name '.runba-p24g-txn-*' \) -print -quit)"
  [ -z "$leftover" ] || fail publish_cleanup "OutDir 残留暂存/事务目录：$leftover"
  pass publish_cleanup "OutDir 无 .runba-p24g-out-*/.runba-p24g-txn-* 残留，校验文件与成品一一对应"

  run_package_ok package_v2_ok "$WORK/fixture/v101" "$out_v2" 1.0.1 x64
  check_artifacts_and_checksums artifacts_v2 "$out_v2" 1.0.1 x64
  check_appimage appimage_v2 "$out_v2" "$WORK/fixture/v101" 1.0.1 x64
  check_upgrade_preserves_data upgrade_preserve_data "$out_v1" "$out_v2"
  check_publish_rollback
  check_publish_recovery

  mkdir -p "$WORK/fixture/missing-sidecar" "$WORK/fixture/non-elf" \
    "$WORK/fixture/wrong-version"
  cp "$WORK/fixture/v100/runba" "$WORK/fixture/v100/runba-plugin-host" "$WORK/fixture/missing-sidecar/"
  cp "$WORK/fixture/v100/runba" "$WORK/fixture/v100/runba-plugin-host" "$WORK/fixture/non-elf/"
  printf '#!/bin/sh\nexit 0\n' >"$WORK/fixture/non-elf/runba-script-worker"
  chmod 0755 "$WORK/fixture/non-elf/runba-script-worker"
  cp "$WORK/fixture/v100/runba" "$WORK/fixture/v100/runba-plugin-host" "$WORK/fixture/v100/runba-script-worker" \
    "$WORK/fixture/wrong-version/"
  # 该目录 copy 的三件仍报 1.0.0，用 1.0.1 打包应被版本门禁拒绝；避免复制失败影响断言。
  [ -x "$WORK/fixture/wrong-version/runba" ] || fail fixture_wrong_version "夹具构造失败"
  run_package_fail reject_missing_sidecar "$WORK/fixture/missing-sidecar" "$WORK/fixture-out-bad1" 1.0.0 x64 \
    "缺少必需二进制 runba-script-worker"
  run_package_fail reject_non_elf "$WORK/fixture/non-elf" "$WORK/fixture-out-bad2" 1.0.0 x64 \
    "不是 ELF64"
  run_package_fail reject_version_mismatch "$WORK/fixture/wrong-version" "$WORK/fixture-out-bad3" 1.0.1 x64 \
    "版本核对失败"
  run_package_fail reject_missing_lib "$WORK/fixture/bad-deps" "$WORK/fixture-out-bad4" 1.0.0 x64 \
    "动态依赖检查失败"
  run_package_fail reject_wrong_arch "$WORK/fixture/v100" "$WORK/fixture-out-bad5" 1.0.0 arm64 \
    "架构不符"

  local log_rel="$WORK/logs/arg_arch_rejected.log"
  set +e
  bash "$PACKAGE_SH" "$WORK/fixture/v100" "$WORK/fixture-out-bad6" 1.0.0 riscv64 >"$log_rel" 2>&1
  local rc=$?
  set -e
  [ "$rc" -eq 2 ] || fail reject_invalid_arch "非法架构预期 rc=2，实际 $rc"
  grep -Fq '不支持的架构' "$log_rel" || fail reject_invalid_arch "缺少非法架构原因"
  pass reject_invalid_arch "非法架构 riscv64 返回 rc=2，未发布产物"
  log_rel="$WORK/logs/arg_relative_rejected.log"
  set +e
  bash "$PACKAGE_SH" "relative/bin" "$WORK/fixture-out-bad7" 1.0.0 x64 >"$log_rel" 2>&1
  rc=$?
  set -e
  [ "$rc" -eq 2 ] || fail reject_relative_path "相对 BinDir 预期 rc=2，实际 $rc"
  grep -Fq '必须是绝对路径' "$log_rel" || fail reject_relative_path "缺少绝对路径原因"
  pass reject_relative_path "相对 BinDir 返回 rc=2，未发布产物"

  local user_leftover
  user_leftover="$(find "$WORK/env" -mindepth 1 \( -path "$WORK/env/home/*" -o -path "$WORK/env/config/*" -o -path "$WORK/env/data/*" -o -path "$WORK/env/cache/*" -o -path "$WORK/env/state/*" \) -print -quit 2>/dev/null || true)"
  [ -z "$user_leftover" ] || fail isolated_home_untouched "隔离 HOME/XDG 出现意外文件：$user_leftover"
  pass isolated_home_untouched "整个测试期间隔离 HOME/XDG 无意外文件，打包与维护脚本未写用户数据"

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
