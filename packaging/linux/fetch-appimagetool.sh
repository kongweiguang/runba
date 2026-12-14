#!/usr/bin/env bash
# @author kongweiguang
# P24g Linux 打包工具校验器：固定 GitHub Release 地址与 SHA-256 校验 appimagetool
# 镜像和 type2-runtime；可选第三参数把已校验镜像每次全新解包到独立临时目录，避免
# 复用可能被替换的 AppRun。不读取 PATH 中的同名工具、不接受工具路径覆盖环境变量、
# 不安装系统软件、不写入系统目录、不升权；仅缓存缺失时才联网。
set -euo pipefail

# 打印用法到 stderr，区分参数错误与校验失败。
usage() {
  printf '用法：bash packaging/linux/fetch-appimagetool.sh <缓存目录绝对路径> <x64|arm64> [<全新解包目录绝对路径>]\n' >&2
}

# 固定官方仓库发布资产地址与摘要，防止同源资产更新或传输替换后静默执行；
# 更换版本时必须同步更新 appimagetool 与 type2-runtime 的 URL 和 SHA-256 并记录来源。
resolve_tool_spec() {
  local target_arch="$1"
  case "$target_arch" in
    x64)
      APPIMAGE_ARCH="x86_64"
      HOST_ARCH="x86_64"
      APPIMAGETOOL_SHA256="e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03"
      RUNTIME_SHA256="617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46"
      ;;
    arm64)
      APPIMAGE_ARCH="aarch64"
      HOST_ARCH="aarch64"
      APPIMAGETOOL_SHA256="d6a061996de690434996c2a523eafedd0a23780aaf02d69ce364537e71607e94"
      RUNTIME_SHA256="9a72a744d221576c9347ec074243acc5c3c7568896b12714e0e82e9f0bf47900"
      ;;
    *)
      printf '不支持的架构：%s（只允许 x64 或 arm64）\n' "$target_arch" >&2
      exit 2
      ;;
  esac
  TOOL_URL="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${APPIMAGE_ARCH}.AppImage"
  RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-${APPIMAGE_ARCH}"
}

# 校验紧凑缓存文件摘要或在缺失时下载到同目录 .part 临时文件，校验通过后原子改名；
# 摘要不符时拒绝复用且不覆盖原文件，防止损坏或被替换的工具继续参与构建。
ensure_verified_download() {
  local path="$1"
  local url="$2"
  local expected="$3"
  local label="$4"
  local part_path="${path}.part.$$"
  if [ -L "$path" ]; then
    printf '%s 缓存文件不能是符号链接：%s\n' "$label" "$path" >&2
    exit 1
  fi
  if [ -f "$path" ]; then
    local existing
    existing="$(sha256sum "$path" | awk '{print $1}')"
    if [ "$existing" != "$expected" ]; then
      printf '%s 缓存摘要不符：%s（期望 %s，实际 %s），拒绝复用\n' \
        "$label" "$path" "$expected" "$existing" >&2
      exit 1
    fi
    return 0
  fi
  if ! command -v curl >/dev/null 2>&1; then
    printf '缺少 curl，无法下载 %s；缓存完整时不需要联网\n' "$label" >&2
    exit 1
  fi
  printf '[fetch-appimagetool] 下载 %s\n' "$url"
  if ! curl -fsSL --retry 2 --connect-timeout 15 --max-time 180 "$url" -o "$part_path"; then
    rm -f "$part_path"
    printf '下载 %s 失败；可检查网络，或预置与固定摘要一致的缓存文件后重试\n' "$label" >&2
    exit 1
  fi
  local actual
  actual="$(sha256sum "$part_path" | awk '{print $1}')"
  if [ "$actual" != "$expected" ]; then
    rm -f "$part_path"
    printf '%s 下载摘要不符：期望 %s，实际 %s\n' "$label" "$expected" "$actual" >&2
    exit 1
  fi
  chmod 700 "$part_path"
  mv -f -- "$part_path" "$path"
}

# AppImage 类型 2 支持无 FUSE 的 --appimage-extract；每次从已校验镜像全新解包到
# 调用者给出的不存在目录，杜绝复用旧/被篡改的 AppRun；目标存在时直接拒绝避免误删。
extract_fresh_tool() {
  local image_path="$1"
  local target_dir="$2"
  case "$target_dir" in
    /*) ;;
    *)
      printf '解包目录必须是绝对路径：%s\n' "$target_dir" >&2
      exit 2
      ;;
  esac
  [ -n "$target_dir" ] && [ "$target_dir" != "/" ] || {
    printf '解包目录不能是根目录\n' >&2
    exit 2
  }
  if [ -e "$target_dir" ] || [ -L "$target_dir" ]; then
    printf '全新解包目录已存在，拒绝复用或覆盖：%s\n' "$target_dir" >&2
    exit 1
  fi
  mkdir -p "$(dirname -- "$target_dir")"
  local staging_dir
  staging_dir="$(mktemp -d "$(dirname -- "$target_dir")/.appimagetool-extract-XXXXXX")"
  # 退出时清理未完成的解包暂存目录，保证失败不会留下半解包工具或目标目录。
  cleanup_extract_staging() {
    if [ -n "$staging_dir" ] && [ -d "$staging_dir" ]; then
      rm -rf -- "$staging_dir"
    fi
  }
  trap cleanup_extract_staging EXIT
  (
    cd "$staging_dir"
    "$image_path" --appimage-extract >/dev/null
  )
  if [ ! -x "$staging_dir/squashfs-root/AppRun" ]; then
    printf 'appimagetool 解包后缺少可执行 AppRun：%s\n' "$staging_dir" >&2
    exit 1
  fi
  mv -- "$staging_dir/squashfs-root" "$target_dir"
  rmdir "$staging_dir"
  staging_dir=""
  trap - EXIT
}

# 主流程检查参数、主机架构与可选全新解包目录，只操作缓存与调用者临时目录，输出
# 校验后的镜像/运行时摘要与可选 AppRun 路径及实际摘要，供 package.sh 使用。
main() {
  if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
    usage
    exit 2
  fi
  CACHE_DIR="${1%/}"
  local target_arch="$2"
  local extract_dir=""
  if [ "$#" -eq 3 ]; then
    extract_dir="${3%/}"
  fi
  case "$CACHE_DIR" in
    /*) ;;
    *)
      printf '缓存目录必须是绝对路径：%s\n' "$CACHE_DIR" >&2
      exit 2
      ;;
  esac
  [ -n "$CACHE_DIR" ] || {
    printf '缓存目录不能是根目录\n' >&2
    exit 2
  }
  resolve_tool_spec "$target_arch"
  local host_arch
  host_arch="$(uname -m)"
  if [ "$host_arch" != "$HOST_ARCH" ]; then
    printf '当前主机架构 %s 无法运行 %s 版 appimagetool；请在 %s 主机打包\n' \
      "$host_arch" "$APPIMAGE_ARCH" "$HOST_ARCH" >&2
    exit 1
  fi
  mkdir -p "$CACHE_DIR"
  local image_path="${CACHE_DIR}/appimagetool-${APPIMAGE_ARCH}.AppImage"
  local runtime_path="${CACHE_DIR}/type2-runtime-${APPIMAGE_ARCH}"
  ensure_verified_download "$image_path" "$TOOL_URL" "$APPIMAGETOOL_SHA256" "appimagetool"
  ensure_verified_download "$runtime_path" "$RUNTIME_URL" "$RUNTIME_SHA256" "type2-runtime"
  printf '[fetch-appimagetool] appimagetool_source=%s\n' "$TOOL_URL"
  printf '[fetch-appimagetool] appimagetool_image=%s sha256=%s\n' "$image_path" "$APPIMAGETOOL_SHA256"
  printf '[fetch-appimagetool] runtime_source=%s\n' "$RUNTIME_URL"
  printf '[fetch-appimagetool] runtime=%s sha256=%s\n' "$runtime_path" "$RUNTIME_SHA256"
  if [ -n "$extract_dir" ]; then
    extract_fresh_tool "$image_path" "$extract_dir"
    printf '[fetch-appimagetool] AppRun=%s sha256=%s\n' \
      "$extract_dir/AppRun" "$(sha256sum "$extract_dir/AppRun" | awk '{print $1}')"
  fi
}

main "$@"
