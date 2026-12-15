#!/usr/bin/env bash
# @author kongweiguang
# P24g Linux 发行打包 v1：接收已编译 Release 三件二进制目录，核对架构、动态依赖、
# 版本与 sidecar 布局；local-test 生成 AppImage、DEB 与校验文件，formal-release 仅生成
# DEB、.deb.sha256 与 SHA256SUMS（P26gh3 正式发行仅安装版）。构建过程只在调用者给定的
# OutDir 和自身临时目录写入，不编译 Rust、不安装系统依赖、不写入用户数据、不启动或终止
# Runba 会话。用法：
#   bash packaging/linux/package.sh <BinDir绝对路径> <OutDir绝对路径> <version> <x64|arm64> [local-test|formal-release]
set -euo pipefail
umask 022

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ASSETS_DIR="$SCRIPT_DIR"
ICON_SIZES=(16 32 48 64 128 256 512)
REQUIRED_BINS=(runba runba-plugin-host runba-script-worker)
FIXED_EPOCH="${SOURCE_DATE_EPOCH:-1704067200}"
WORK=""
MODE=""

# 统一前缀日志，方便主控把打包输出直接归档为证据；不把敏感值或用户路径写入日志。
log() {
  printf '[linux-package] %s\n' "$*"
}

# 打印带原因的错误并退出；使用 stderr 保持 stdout 只包含可归档的进度与摘要。
die() {
  printf '[linux-package] 错误：%s\n' "$*" >&2
  exit 1
}

# 用法错误单独返回 2，与 package 执行失败（1）区分，避免测试把参数错误当打包失败。
usage_error() {
  printf '[linux-package] 用法错误：%s\n' "$*" >&2
  printf '用法：bash packaging/linux/package.sh <BinDir绝对路径> <OutDir绝对路径> <version> <x64|arm64> [local-test|formal-release]\n' >&2
  exit 2
}

# 退出时只清理本进程创建的临时目录与未发布暂存目录，不触碰调用者 OutDir 中
# 其他文件、他人构建、target/soak 或任何用户目录。
cleanup() {
  local rc=$?
  if [ -n "${WORK:-}" ] && [ -d "$WORK" ]; then
    rm -rf -- "$WORK"
  fi
  exit "$rc"
}
trap cleanup EXIT

# 校验必需的系统打包工具；缺 dpkg-shlibdeps 时拒绝猜测 DEB 依赖而不是生成不可用包；
# 不自动安装任何系统软件。
check_required_tools() {
  local tool
  for tool in readelf ldd sha256sum dpkg-deb dpkg-shlibdeps desktop-file-validate timeout awk sed grep find du cmp install mktemp touch stat readlink ln mv cp rm mkdir chmod cat sort tr od; do
    command -v "$tool" >/dev/null 2>&1 || die "缺少打包工具 $tool；本脚本不安装系统依赖"
  done
  local help_text
  help_text="$(dpkg-deb --help 2>&1 || true)"
  grep -Fq -- '--root-owner-group' <<<"$help_text" || die "当前 dpkg-deb 不支持 --root-owner-group，无法在非 root 下生成 root 归属 DEB"
  if [ "$MODE" = "local-test" ]; then
    bash -n "$SCRIPT_DIR/fetch-appimagetool.sh" || die "fetch-appimagetool.sh 语法检查失败"
  fi
  bash -n "$SCRIPT_DIR/publish-release.sh" || die "publish-release.sh 语法检查失败"
  sh -n "$SCRIPT_DIR/deb/postinst" || die "deb/postinst 语法检查失败"
  sh -n "$SCRIPT_DIR/deb/postrm" || die "deb/postrm 语法检查失败"
}

# 解析并校验四个必需位置参数与可选第五个模式参数，同时把 x64/arm64 映射到
# ELF、Debian 和 AppImage 架构名；版本格式限定为带三段数字的 SemVer 形式，避免把
# 非法字符写入 DEB 控制文件或文件名。
parse_arguments() {
  if [ "$#" -ne 4 ] && [ "$#" -ne 5 ]; then
    usage_error "需要 4 或 5 个参数，实际 $# 个"
  fi
  BIN_DIR="${1%/}"
  OUT_DIR="${2%/}"
  VERSION="$3"
  ARCH="$4"
  MODE="${5:-local-test}"
  case "$MODE" in
    local-test|formal-release) ;;
    *) usage_error "模式只允许 local-test 或 formal-release：$MODE" ;;
  esac
  case "$BIN_DIR" in
    /*) ;;
    *) usage_error "BinDir 必须是绝对路径：$1" ;;
  esac
  case "$OUT_DIR" in
    /*) ;;
    *) usage_error "OutDir 必须是绝对路径：$2" ;;
  esac
  [ -n "$BIN_DIR" ] || usage_error "BinDir 不能是根目录"
  [ -n "$OUT_DIR" ] || usage_error "OutDir 不能是根目录"
  [ -d "$BIN_DIR" ] || die "BinDir 不存在或不是目录：$BIN_DIR"
  if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z][0-9A-Za-z.-]*)?$ ]]; then
    usage_error "版本号格式不合法：$VERSION（示例 1.0.0）"
  fi
  case "$ARCH" in
    x64)
      ELF_MACHINE="Advanced Micro Devices X86-64"
      APPIMAGE_ARCH="x86_64"
      DEB_ARCH="amd64"
      HOST_ARCH="x86_64"
      APPIMAGETOOL_SHA256="e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03"
      RUNTIME_SHA256="617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46"
      ;;
    arm64)
      ELF_MACHINE="AArch64"
      APPIMAGE_ARCH="aarch64"
      DEB_ARCH="arm64"
      HOST_ARCH="aarch64"
      APPIMAGETOOL_SHA256="d6a061996de690434996c2a523eafedd0a23780aaf02d69ce364537e71607e94"
      RUNTIME_SHA256="9a72a744d221576c9347ec074243acc5c3c7568896b12714e0e82e9f0bf47900"
      ;;
    *)
      usage_error "不支持的架构：$ARCH（只允许 x64 或 arm64）"
      ;;
  esac
  [[ "$FIXED_EPOCH" =~ ^[0-9]+$ ]] || die "SOURCE_DATE_EPOCH 必须是非负整数：$FIXED_EPOCH"
  export SOURCE_DATE_EPOCH="$FIXED_EPOCH"
  APPIMAGE_NAME="Runba-${VERSION}-linux-${ARCH}.AppImage"
  DEB_NAME="Runba-${VERSION}-linux-${ARCH}.deb"
}

# 核对单个二进制的 ELF64 类别、目标机器与动态依赖；拒绝未解析库、非动态 ELF、
# 目录/符号链接或不可执行文件，防止把错误架构或坏 sidecar 封进发行包。
validate_binary() {
  local name="$1"
  local bin="$2"
  [ -f "$bin" ] || die "缺少文件：$bin"
  [ ! -L "$bin" ] || die "拒绝符号链接二进制：$bin"
  [ -x "$bin" ] || die "文件不可执行：$bin"
  local header
  header="$(readelf -h "$bin" 2>/dev/null)" || die "$name 不是 ELF64 或无法读取 ELF 头：$bin"
  grep -Eq 'Class:[[:space:]]+ELF64' <<<"$header" || die "$name 不是 ELF64：$bin"
  grep -Eq "Machine:[[:space:]]+${ELF_MACHINE}\$" <<<"$header" || die "$name 架构不符（期望 ${ELF_MACHINE}）：$bin"
  grep -Eq 'Type:[[:space:]]+(EXEC|DYN)' <<<"$header" || die "$name 不是可执行 ELF：$bin"
  local program_headers
  program_headers="$(readelf -l "$bin" 2>/dev/null)" || die "无法读取 ELF 程序头：$bin"
  grep -q 'INTERP' <<<"$program_headers" || die "$name 缺少动态链接解释器：$bin"
  local ldd_output ldd_rc
  set +e
  ldd_output="$(LC_ALL=C ldd "$bin" 2>&1)"
  ldd_rc=$?
  set -e
  if [ "$ldd_rc" -ne 0 ] || grep -q 'not found' <<<"$ldd_output" || grep -q 'not a dynamic executable' <<<"$ldd_output"; then
    printf '%s\n' "$ldd_output" >&2
    die "$name 动态依赖检查失败（ldd 退出码 $ldd_rc）：$bin"
  fi
  local libs sha
  libs="$(printf '%s\n' "$ldd_output" | awk '/=> \// {print $1}' | sort -u | tr '\n' ',' | sed 's/,$//')"
  sha="$(sha256sum "$bin" | awk '{print $1}')"
  log "binary=$name arch=$ELF_MACHINE sha256=$sha size=$(stat -c %s "$bin") libs=${libs:-none}"
}

# 按固定清单逐项校验三件二进制并计算输入摘要；sidecar 必须与 runba 位于同一
# BinDir，因为安装布局把三件放在同一私用目录，宿主从 current_exe 祖先目录查找 worker。
validate_input_binaries() {
  local name
  for name in "${REQUIRED_BINS[@]}"; do
    [ -e "$BIN_DIR/$name" ] || die "BinDir 缺少必需二进制 $name：$BIN_DIR"
    validate_binary "$name" "$BIN_DIR/$name"
  done
  [ -f "$BIN_DIR/runba-plugin-host" ] || die "缺少 sidecar runba-plugin-host"
  [ -f "$BIN_DIR/runba-script-worker" ] || die "缺少 sidecar runba-script-worker"
  log "sidecar_layout=same-directory names=${REQUIRED_BINS[*]}"
}

# 在隔离临时 HOME 中执行 --version，核对传入的 Release 版本与本包版本一致；
# 版本检查不接触真实用户目录，并通过 env -i 隔离其他运行配置。
check_runba_version() {
  local binary="$1"
  local label="$2"
  local env_root="$WORK/verify-env-$label"
  rm -rf -- "$env_root"
  mkdir -p "$env_root/home" "$env_root/config" "$env_root/data" "$env_root/cache" "$env_root/state"
  mkdir -m 700 "$env_root/runtime"
  local output rc
  set +e
  output="$(timeout 20 env -i \
    PATH="$PATH" \
    HOME="$env_root/home" \
    XDG_CONFIG_HOME="$env_root/config" \
    XDG_DATA_HOME="$env_root/data" \
    XDG_CACHE_HOME="$env_root/cache" \
    XDG_STATE_HOME="$env_root/state" \
    XDG_RUNTIME_DIR="$env_root/runtime" \
    LC_ALL=C \
    "$binary" --version 2>&1)"
  rc=$?
  set -e
  if [ "$rc" -ne 0 ] || [ "$output" != "runba $VERSION" ]; then
    die "$label 版本核对失败：期望 'runba $VERSION'，退出码 $rc，实际 '${output}'"
  fi
  log "version_check=$label output='$output'"
}

# 严格解析 AppImage 工具链：禁止 PATH 同名程序或环境变量覆盖工具路径，只接受
# 固定摘要缓存镜像与 type2-runtime；每次在 WORK 中全新解包 AppRun 并在本脚本再次
# 核对镜像/运行时摘要，防止被替换的解包目录或外部工具进入构建。
resolve_appimagetool() {
  if [ -n "${RUNBA_APPIMAGETOOL:-}" ] || [ -n "${RUNBA_APPIMAGE_RUNTIME:-}" ]; then
    die "禁止通过 RUNBA_APPIMAGETOOL/RUNBA_APPIMAGE_RUNTIME 覆盖工具路径；仅使用固定摘要缓存"
  fi
  local cache="${RUNBA_LINUX_TOOL_CACHE:-/var/tmp/runba-p24g-tools}"
  case "$cache" in
    /*) ;;
    *) die "RUNBA_LINUX_TOOL_CACHE 必须是绝对路径：$cache" ;;
  esac
  local extract_dir="$WORK/appimagetool-tool"
  [ ! -e "$extract_dir" ] || die "内部错误：工具解包目录已存在：$extract_dir"
  log "校验固定摘要工具并全新解包到 $extract_dir（缓存 $cache）"
  if ! bash "$SCRIPT_DIR/fetch-appimagetool.sh" "$cache" "$ARCH" "$extract_dir" >"$WORK/fetch-tool.log" 2>&1; then
    cat "$WORK/fetch-tool.log" >&2
    die "无法校验或准备固定摘要的 appimagetool 与 runtime"
  fi
  cat "$WORK/fetch-tool.log"
  local image="$cache/appimagetool-${APPIMAGE_ARCH}.AppImage"
  local runtime="$cache/type2-runtime-${APPIMAGE_ARCH}"
  local tool="$extract_dir/AppRun"
  [ -f "$tool" ] && [ -x "$tool" ] || die "全新解包的 AppRun 不可执行：$tool"
  [ -f "$image" ] && [ ! -L "$image" ] && [ -f "$runtime" ] && [ ! -L "$runtime" ] || \
    die "固定摘要工具缓存文件缺失或为符号链接"
  local image_sha runtime_sha
  image_sha="$(sha256sum "$image" | awk '{print $1}')"
  runtime_sha="$(sha256sum "$runtime" | awk '{print $1}')"
  [ "$image_sha" = "$APPIMAGETOOL_SHA256" ] || die "appimagetool 镜像摘要不符：$image_sha"
  [ "$runtime_sha" = "$RUNTIME_SHA256" ] || die "type2-runtime 摘要不符：$runtime_sha"
  local version_output
  version_output="$("$tool" --version 2>&1)" || die "appimagetool 无法运行：$tool"
  local tool_sha
  tool_sha="$(sha256sum "$tool" | awk '{print $1}')"
  log "appimagetool_image=$image sha256=$image_sha"
  log "appimagetool_run=$tool sha256=$tool_sha version='${version_output%%$'\n'*}'"
  log "runtime=$runtime sha256=$runtime_sha"
  APPIMAGETOOL="$tool"
  APPIMAGE_RUNTIME="$runtime"
}

# 校验生成 AppImage 的运行时前缀：除 appimagetool 按规范写入的 16 字节
# .digest_md5 字段外，必须与固定摘要 type2-runtime 逐字节一致；只靠日志记录摘要
# 无法证明实际嵌入的运行时，这里按 ELF 节偏移分段比较并记录字段与摘要。
verify_appimage_runtime_prefix() {
  local app="$1"
  local runtime="$2"
  local runtime_size section_info digest_off_hex digest_size_hex digest_off digest_size tail_off tail_len digest_field
  runtime_size="$(stat -c %s "$runtime")"
  section_info="$(readelf -S -W "$runtime" 2>/dev/null)" || die "无法读取 type2-runtime 节表"
  digest_off_hex="$(awk '$2 == ".digest_md5" {print $5; exit}' <<<"$section_info")"
  digest_size_hex="$(awk '$2 == ".digest_md5" {print $6; exit}' <<<"$section_info")"
  [[ "$digest_off_hex" =~ ^[0-9a-fA-F]+$ ]] && [[ "$digest_size_hex" =~ ^[0-9a-fA-F]+$ ]] || \
    die "无法解析 type2-runtime 的 .digest_md5 节偏移/大小"
  digest_off=$((16#$digest_off_hex))
  digest_size=$((16#$digest_size_hex))
  [ "$digest_size" -eq 16 ] || die "type2-runtime .digest_md5 大小不是 16 字节"
  [ "$((digest_off + digest_size))" -le "$runtime_size" ] || die "type2-runtime .digest_md5 超出文件范围"
  [ "$runtime_size" -le "$(stat -c %s "$app")" ] || die "生成的 AppImage 小于 type2-runtime"
  cmp -s -n "$digest_off" "$runtime" "$app" || die "AppImage 运行时前缀（.digest_md5 之前）与校验 runtime 不一致"
  tail_off=$((digest_off + digest_size))
  tail_len=$((runtime_size - tail_off))
  if [ "$tail_len" -gt 0 ]; then
    cmp -s -i "$tail_off:$tail_off" -n "$tail_len" "$runtime" "$app" || \
      die "AppImage 运行时主体（除 .digest_md5 外）与校验 runtime 不一致"
  fi
  digest_field="$(od -An -tx1 -j "$digest_off" -N "$digest_size" "$app" | tr -d ' \n')"
  log "appimage_runtime_prefix=verified_except_digest_md5 runtime_sha256=$(sha256sum "$runtime" | awk '{print $1}') runtime_size=$runtime_size digest_off=$digest_off digest_size=$digest_size digest_field=$digest_field"
}

# 将暂存树所有文件、目录和符号链接时间固定到 SOURCE_DATE_EPOCH，减少重复构建的
# 打包时间戳差异；宿主机元数据仍由 dpkg-deb/AppImage 工具记录各自的格式字段。
set_fixed_mtime() {
  local root="$1"
  find "$root" -exec touch -h -d "@${FIXED_EPOCH}" {} +
}

# 断言包内没有携带任何 .runba 插件包或 plugins 目录，保证首装只含主程序与集成资源，
# 不把开发/测试插件或用户数据误封进发行包。
assert_no_bundled_plugins() {
  local root="$1"
  local hit
  hit="$(find "$root" \( -name '*.runba' -o \( -type d -name 'plugins' \) \) -print -quit)"
  [ -z "$hit" ] || die "包内发现不应携带的插件内容：$hit"
}

# 构建 AppDir：三件二进制与 sidecar 同放 usr/bin，根级放 AppRun、desktop 与 512
# 图标，另按 hicolor 目录结构放入完整尺寸图标，保证 AppImage 桌面集成信息完整。
build_appdir() {
  APP_DIR="$WORK/AppDir"
  rm -rf -- "$APP_DIR"
  mkdir -p "$APP_DIR/usr/bin" "$APP_DIR/usr/share/applications" "$APP_DIR/usr/share/mime/packages"
  local name size
  for name in "${REQUIRED_BINS[@]}"; do
    install -m 0755 "$BIN_DIR/$name" "$APP_DIR/usr/bin/$name"
  done
  install -m 0755 "$ASSETS_DIR/AppRun" "$APP_DIR/AppRun"
  install -m 0644 "$ASSETS_DIR/runba.desktop" "$APP_DIR/runba.desktop"
  install -m 0644 "$ASSETS_DIR/runba.desktop" "$APP_DIR/usr/share/applications/runba.desktop"
  install -m 0644 "$ASSETS_DIR/runba.xml" "$APP_DIR/usr/share/mime/packages/runba.xml"
  for size in "${ICON_SIZES[@]}"; do
    local icon="$ASSETS_DIR/icons/runba-${size}.png"
    [ -s "$icon" ] || die "缺少图标资源：$icon"
    mkdir -p "$APP_DIR/usr/share/icons/hicolor/${size}x${size}/apps"
    install -m 0644 "$icon" "$APP_DIR/usr/share/icons/hicolor/${size}x${size}/apps/runba.png"
  done
  install -m 0644 "$ASSETS_DIR/icons/runba-512.png" "$APP_DIR/runba.png"
  ln -s runba.png "$APP_DIR/.DirIcon"
  assert_no_bundled_plugins "$APP_DIR"
  set_fixed_mtime "$APP_DIR"
}

# 调用 appimagetool 生成 AppImage，并在独立解包目录核对运行实体：检查生成文件为
# 可执行 ELF、压缩包内三件二进制与输入逐字节一致、AppRun 可报告正确版本且无插件。
build_appimage() {
  APPIMAGE_OUT="$WORK/$APPIMAGE_NAME"
  build_appdir
  local build_log="$WORK/appimagetool-build.log"
  if ! (cd "$WORK" && ARCH="$APPIMAGE_ARCH" "$APPIMAGETOOL" --no-appstream --comp zstd --runtime-file "$APPIMAGE_RUNTIME" "$APP_DIR" "$APPIMAGE_OUT") >"$build_log" 2>&1; then
    cat "$build_log" >&2
    die "appimagetool 构建失败"
  fi
  if grep -q 'Downloading runtime file' "$build_log"; then
    cat "$build_log" >&2
    die "appimagetool 试图联网下载 runtime，未使用已校验的本地 runtime"
  fi
  [ -s "$APPIMAGE_OUT" ] || die "AppImage 未生成：$APPIMAGE_OUT"
  [ -x "$APPIMAGE_OUT" ] || chmod 0755 "$APPIMAGE_OUT"
  verify_appimage_runtime_prefix "$APPIMAGE_OUT" "$APPIMAGE_RUNTIME"
  local app_header
  app_header="$(readelf -h "$APPIMAGE_OUT" 2>/dev/null)" || die "生成的 AppImage 不是 ELF：$APPIMAGE_OUT"
  grep -Eq 'Class:[[:space:]]+ELF64' <<<"$app_header" || die "生成的 AppImage 不是 ELF64：$APPIMAGE_OUT"
  local verify_dir="$WORK/appimage-verify"
  rm -rf -- "$verify_dir"
  mkdir -p "$verify_dir"
  if ! (cd "$verify_dir" && timeout 120 "$APPIMAGE_OUT" --appimage-extract) >"$WORK/appimage-extract.log" 2>&1; then
    cat "$WORK/appimage-extract.log" >&2
    die "AppImage 自解包校验失败"
  fi
  local root="$verify_dir/squashfs-root"
  [ -x "$root/AppRun" ] || die "AppImage 解包后缺少可执行 AppRun"
  local name
  for name in "${REQUIRED_BINS[@]}"; do
    [ -f "$root/usr/bin/$name" ] || die "AppImage 缺少 $name"
    cmp -s "$BIN_DIR/$name" "$root/usr/bin/$name" || die "AppImage 内 $name 与输入不一致"
  done
  [ -f "$root/runba.desktop" ] || die "AppImage 缺少根 desktop 文件"
  desktop-file-validate "$root/runba.desktop" || die "AppImage desktop 文件校验失败"
  grep -Fq 'Exec=runba %f' "$root/runba.desktop" || die "AppImage desktop 缺少单文件 %f 打开入口"
  grep -Fq 'MimeType=application/x-runba;' "$root/runba.desktop" || die "AppImage desktop 缺少 .runba MIME 类型"
  [ -f "$root/usr/share/mime/packages/runba.xml" ] || die "AppImage 缺少 MIME 定义 runba.xml"
  grep -Fq 'application/x-runba' "$root/usr/share/mime/packages/runba.xml" || die "AppImage MIME 定义缺少 application/x-runba"
  [ -f "$root/runba.png" ] || die "AppImage 缺少根图标"
  [ -L "$root/.DirIcon" ] && [ "$(readlink "$root/.DirIcon")" = "runba.png" ] || die "AppImage .DirIcon 链接不正确"
  assert_no_bundled_plugins "$root"
  check_runba_version "$root/AppRun" "appimage"
  log "appimage=OK path=$APPIMAGE_OUT sha256=$(sha256sum "$APPIMAGE_OUT" | awk '{print $1}')"
}

# 用构建主机 dpkg-shlibdeps 从三件二进制的实际 NEEDED 库计算 DEB Depends，
# 避免手写库名漏掉 libxcb/libxkbcommon 等依赖；失败时保留工具错误并要求人工处理。
compute_deb_depends() {
  local root="$1"
  local shlib_dir="$WORK/shlibdeps"
  rm -rf -- "$shlib_dir"
  mkdir -p "$shlib_dir/debian"
  {
    printf 'Source: runba\n'
    printf 'Section: utils\n'
    printf 'Priority: optional\n'
    printf 'Maintainer: Runba Maintainers <maintainers@runba.invalid>\n\n'
    printf 'Package: runba\n'
    printf 'Architecture: %s\n' "$DEB_ARCH"
    printf 'Depends: ${shlibs:Depends}\n'
    printf 'Description: Runba\n Runba\n'
  } >"$shlib_dir/debian/control"
  local raw
  if ! raw="$(cd "$shlib_dir" && dpkg-shlibdeps -O \
      "$root/usr/lib/runba/runba" \
      "$root/usr/lib/runba/runba-plugin-host" \
      "$root/usr/lib/runba/runba-script-worker" 2>"$WORK/shlibdeps.err")"; then
    cat "$WORK/shlibdeps.err" >&2
    die "dpkg-shlibdeps 计算 Depends 失败"
  fi
  local depends
  depends="$(printf '%s\n' "$raw" | sed -n 's/^shlibs:Depends=//p' | tail -n 1 | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
  [ -n "$depends" ] || die "dpkg-shlibdeps 未返回 Depends"
  grep -q 'libc6' <<<"$depends" || die "计算出的 Depends 缺少 libc6：$depends"
  DEB_DEPENDS="$depends"
  log "deb_depends=$DEB_DEPENDS"
}

# 构建并核对 DEB：三件二进制安装到 /usr/lib/runba 私有目录，/usr/bin/runba 用
# 相对符号链接指向它，确保 /proc/self/exe 解析后仍能在同目录找到 sidecar；安装
# desktop、全套 hicolor 图标及只刷新系统缓存的 maintainer scripts，不携带插件。
build_deb() {
  DEB_OUT="$WORK/$DEB_NAME"
  local root="$WORK/debroot"
  rm -rf -- "$root"
  mkdir -p "$root/DEBIAN" "$root/usr/bin" "$root/usr/lib/runba" \
    "$root/usr/share/applications" "$root/usr/share/mime/packages"
  local name size
  for name in "${REQUIRED_BINS[@]}"; do
    install -m 0755 "$BIN_DIR/$name" "$root/usr/lib/runba/$name"
  done
  ln -s ../lib/runba/runba "$root/usr/bin/runba"
  install -m 0644 "$ASSETS_DIR/runba.desktop" "$root/usr/share/applications/runba.desktop"
  install -m 0644 "$ASSETS_DIR/runba.xml" "$root/usr/share/mime/packages/runba.xml"
  desktop-file-validate "$root/usr/share/applications/runba.desktop" || die "DEB desktop 文件校验失败"
  grep -Fq 'Exec=runba %f' "$root/usr/share/applications/runba.desktop" || die "DEB desktop 缺少单文件 %f 打开入口"
  for size in "${ICON_SIZES[@]}"; do
    local icon="$ASSETS_DIR/icons/runba-${size}.png"
    mkdir -p "$root/usr/share/icons/hicolor/${size}x${size}/apps"
    install -m 0644 "$icon" "$root/usr/share/icons/hicolor/${size}x${size}/apps/runba.png"
  done
  install -m 0755 "$ASSETS_DIR/deb/postinst" "$root/DEBIAN/postinst"
  install -m 0755 "$ASSETS_DIR/deb/postrm" "$root/DEBIAN/postrm"
  compute_deb_depends "$root"
  local installed_size
  installed_size="$(du -sk "$root/usr" | awk '{print $1}')"
  {
    printf 'Package: runba\n'
    printf 'Version: %s\n' "$VERSION"
    printf 'Section: utils\n'
    printf 'Priority: optional\n'
    printf 'Architecture: %s\n' "$DEB_ARCH"
    printf 'Installed-Size: %s\n' "$installed_size"
    printf 'Depends: %s\n' "$DEB_DEPENDS"
    printf 'Recommends: libgl1, libegl1, libwayland-client0, libx11-6, xdg-utils, shared-mime-info, fonts-noto-cjk\n'
    printf 'Suggests: xdotool, wmctrl\n'
    printf 'Maintainer: Runba Maintainers <maintainers@runba.invalid>\n'
    printf 'Description: Runba desktop launcher and plugin host\n'
    printf ' Runba is a keyboard-driven desktop launcher and plugin host.\n'
    printf ' It includes local application search, transactional plugin management,\n'
    printf ' and the script/NSH plugin runtime with bundled sidecar executables.\n'
  } >"$root/DEBIAN/control"
  assert_no_bundled_plugins "$root"
  set_fixed_mtime "$root"
  if ! dpkg-deb --root-owner-group --build "$root" "$DEB_OUT" >"$WORK/dpkg-deb.log" 2>&1; then
    cat "$WORK/dpkg-deb.log" >&2
    die "dpkg-deb 构建失败"
  fi
  [ -s "$DEB_OUT" ] || die "DEB 未生成：$DEB_OUT"
  [ "$(dpkg-deb -f "$DEB_OUT" Package)" = "runba" ] || die "DEB Package 字段不正确"
  [ "$(dpkg-deb -f "$DEB_OUT" Version)" = "$VERSION" ] || die "DEB Version 字段不正确"
  [ "$(dpkg-deb -f "$DEB_OUT" Architecture)" = "$DEB_ARCH" ] || die "DEB Architecture 字段不正确"
  local depends_field
  depends_field="$(dpkg-deb -f "$DEB_OUT" Depends)"
  [ -n "$depends_field" ] || die "DEB 缺少 Depends 字段"
  [ "$depends_field" = "$DEB_DEPENDS" ] || die "DEB Depends 字段与计算结果不一致"
  local verify_root="$WORK/deb-verify-root"
  local verify_control="$WORK/deb-verify-control"
  rm -rf -- "$verify_root" "$verify_control"
  dpkg-deb -x "$DEB_OUT" "$verify_root"
  dpkg-deb -e "$DEB_OUT" "$verify_control"
  for name in "${REQUIRED_BINS[@]}"; do
    [ -f "$verify_root/usr/lib/runba/$name" ] || die "DEB 缺少 usr/lib/runba/$name"
    cmp -s "$BIN_DIR/$name" "$verify_root/usr/lib/runba/$name" || die "DEB 内 $name 与输入不一致"
  done
  [ -L "$verify_root/usr/bin/runba" ] || die "DEB /usr/bin/runba 不是符号链接"
  [ "$(readlink "$verify_root/usr/bin/runba")" = "../lib/runba/runba" ] || die "DEB /usr/bin/runba 链接目标不正确"
  desktop-file-validate "$verify_root/usr/share/applications/runba.desktop" || die "DEB 提取后 desktop 校验失败"
  grep -Fq 'Exec=runba %f' "$verify_root/usr/share/applications/runba.desktop" || die "DEB 提取后 desktop 缺少单文件 %f 入口"
  [ -f "$verify_root/usr/share/mime/packages/runba.xml" ] || die "DEB 缺少 MIME 定义 runba.xml"
  grep -Fq 'application/x-runba' "$verify_root/usr/share/mime/packages/runba.xml" || die "DEB MIME 定义缺少 application/x-runba"
  [ -x "$verify_control/postinst" ] && [ -x "$verify_control/postrm" ] || die "DEB 缺少可执行 maintainer scripts"
  assert_no_bundled_plugins "$verify_root"
  check_runba_version "$verify_root/usr/bin/runba" "deb"
  log "deb=OK path=$DEB_OUT sha256=$(sha256sum "$DEB_OUT" | awk '{print $1}')"
}

# 正式模式仅把 DEB、.deb.sha256 与单行 SHA256SUMS 三件交给整组发布器；本地测试保留
# 含 AppImage 的五件历史路径。发布器在同一事务内备份、逐项替换并按实际校验文件回读。
publish_artifacts() {
  local stage="$WORK/publish-stage"
  rm -rf -- "$stage"
  mkdir -p "$stage"
  if [ "$MODE" = "formal-release" ]; then
    if [ -d "$OUT_DIR" ]; then
      local stale
      stale="$(find "$OUT_DIR" -maxdepth 1 -type f \( -name '*.AppImage' -o -name '*.AppImage.sha256' \) -print -quit)"
      [ -z "$stale" ] || die "正式发行目录已存在 AppImage 或 AppImage 校验文件：$stale；请清理旧本地测试产物后重试"
    fi
    cp -- "$DEB_OUT" "$stage/$DEB_NAME"
    chmod 0644 "$stage/$DEB_NAME"
    (
      cd "$stage"
      sha256sum "$DEB_NAME" >"${DEB_NAME}.sha256"
      cp "${DEB_NAME}.sha256" SHA256SUMS
      chmod 0644 "${DEB_NAME}.sha256" SHA256SUMS
      sha256sum -c "${DEB_NAME}.sha256" >/dev/null
      sha256sum -c SHA256SUMS >/dev/null
    ) || die "暂存产物自校验失败"
  else
    cp -- "$APPIMAGE_OUT" "$stage/$APPIMAGE_NAME"
    cp -- "$DEB_OUT" "$stage/$DEB_NAME"
    chmod 0755 "$stage/$APPIMAGE_NAME"
    chmod 0644 "$stage/$DEB_NAME"
    (
      cd "$stage"
      sha256sum "$APPIMAGE_NAME" >"${APPIMAGE_NAME}.sha256"
      sha256sum "$DEB_NAME" >"${DEB_NAME}.sha256"
      cat "${APPIMAGE_NAME}.sha256" "${DEB_NAME}.sha256" >SHA256SUMS
      chmod 0644 "${APPIMAGE_NAME}.sha256" "${DEB_NAME}.sha256" SHA256SUMS
      sha256sum -c "${APPIMAGE_NAME}.sha256" >/dev/null
      sha256sum -c "${DEB_NAME}.sha256" >/dev/null
      sha256sum -c SHA256SUMS >/dev/null
    ) || die "暂存产物自校验失败"
  fi
  local publish_log="$WORK/publish.log"
  if ! bash "$SCRIPT_DIR/publish-release.sh" "$stage" "$OUT_DIR" >"$publish_log" 2>&1; then
    cat "$publish_log" >&2
    die "整组发布失败，详见发布日志"
  fi
  cat "$publish_log"
  if [ "$MODE" = "formal-release" ]; then
    if ! (cd "$OUT_DIR" && sha256sum -c "${DEB_NAME}.sha256" SHA256SUMS) >"$WORK/final-checksum.log" 2>&1; then
      cat "$WORK/final-checksum.log" >&2
      die "最终校验文件回读失败"
    fi
    log "out_dir=$OUT_DIR"
    log "artifact=$DEB_NAME sha256=$(sha256sum "$OUT_DIR/$DEB_NAME" | awk '{print $1}') size=$(stat -c %s "$OUT_DIR/$DEB_NAME")"
    log "checksums=SHA256SUMS,${DEB_NAME}.sha256"
    log "mode=formal-release installer_only=true"
  else
    if ! (cd "$OUT_DIR" && sha256sum -c "${APPIMAGE_NAME}.sha256" "${DEB_NAME}.sha256" SHA256SUMS) >"$WORK/final-checksum.log" 2>&1; then
      cat "$WORK/final-checksum.log" >&2
      die "最终校验文件回读失败"
    fi
    log "out_dir=$OUT_DIR"
    log "artifact=$APPIMAGE_NAME sha256=$(sha256sum "$OUT_DIR/$APPIMAGE_NAME" | awk '{print $1}') size=$(stat -c %s "$OUT_DIR/$APPIMAGE_NAME")"
    log "artifact=$DEB_NAME sha256=$(sha256sum "$OUT_DIR/$DEB_NAME" | awk '{print $1}') size=$(stat -c %s "$OUT_DIR/$DEB_NAME")"
    log "checksums=SHA256SUMS,${APPIMAGE_NAME}.sha256,${DEB_NAME}.sha256"
  fi
}

# 主流程按固定顺序校验输入、核对版本与架构、准备工具、构建并验证两种包，最后发布；
# 任一步失败立即退出，不发布部分产物也不修改 OutDir 以外的系统或用户目录。
main() {
  parse_arguments "$@"
  check_required_tools
  WORK="$(mktemp -d "${TMPDIR:-/tmp}/runba-p24g-package-XXXXXX")"
  log "bin_dir=$BIN_DIR out_dir=$OUT_DIR version=$VERSION arch=$ARCH mode=$MODE"
  desktop-file-validate "$ASSETS_DIR/runba.desktop" || die "desktop 资源校验失败"
  grep -Fq 'Exec=runba %f' "$ASSETS_DIR/runba.desktop" || die "desktop 资源缺少单文件 %f 打开入口"
  grep -Fq 'application/x-runba' "$ASSETS_DIR/runba.xml" || die "MIME 定义缺少 application/x-runba"
  if [ "$MODE" = "local-test" ]; then
    bash -n "$SCRIPT_DIR/AppRun" || die "AppRun 语法检查失败"
  fi
  validate_input_binaries
  local host_arch
  host_arch="$(uname -m)"
  if [ "$host_arch" != "$HOST_ARCH" ]; then
    die "当前主机架构 $host_arch 与目标架构 $ARCH（$HOST_ARCH）不一致；包内 --version 验证需在同架构主机执行"
  fi
  check_runba_version "$BIN_DIR/runba" "input"
  if [ "$MODE" = "formal-release" ]; then
    build_deb
    publish_artifacts
    log "PASS version=$VERSION arch=$ARCH mode=formal-release deb=$DEB_NAME"
    return 0
  fi
  resolve_appimagetool
  build_appimage
  build_deb
  publish_artifacts
  log "PASS version=$VERSION arch=$ARCH mode=local-test appimage=$APPIMAGE_NAME deb=$DEB_NAME"
}

main "$@"
