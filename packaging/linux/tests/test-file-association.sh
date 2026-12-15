#!/usr/bin/env bash
# @author kongweiguang
# P25a Linux .runba 文件关联静态与隔离负测。
# 只读取 packaging/linux 资源与脚本，并在临时目录验证 MIME XML/update-mime-database；
# 不构建包、不安装到系统、不写用户目录、不触碰 dist 或 target/soak。

set -u
set -o pipefail

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
ASSETS="$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)"
DESKTOP="$ASSETS/runba.desktop"
MIME_XML="$ASSETS/runba.xml"
PACKAGE_SH="$ASSETS/package.sh"
POSTINST="$ASSETS/deb/postinst"
POSTRM="$ASSETS/deb/postrm"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/runba-p25a-linux-XXXXXX")"
PASS=0
FAIL=0

# 清理本次临时目录并返回累计失败状态；不改动仓库或系统。
cleanup() {
  rc=$?
  rm -rf -- "$WORK"
  exit "$rc"
}
trap cleanup EXIT

# 记录单项用例结果，便于末尾汇总与主控复核。
record() {
  ok=$1
  name=$2
  detail=$3
  if [ "$ok" = "1" ]; then
    PASS=$((PASS + 1))
    printf '[PASS] %s - %s\n' "$name" "$detail"
  else
    FAIL=$((FAIL + 1))
    printf '[FAIL] %s - %s\n' "$name" "$detail"
  fi
}

# 校验桌面/MIME 定义与打包脚本契约；返回非零表示存在违规，供实际文件与负测复用。
validate_assets() {
  local desktop=$1 xml=$2 pkg=$3 postinst=$4 postrm=$5 errors=0
  grep -Fqx 'Exec=runba %f' "$desktop" || { printf 'desktop 缺少 Exec=runba %%f\n' >&2; errors=1; }
  grep -Fqx 'MimeType=application/x-runba;' "$desktop" || { printf 'desktop 缺少 MimeType=application/x-runba;\n' >&2; errors=1; }
  grep -Fqx 'TryExec=runba' "$desktop" || { printf 'desktop 缺少 TryExec=runba\n' >&2; errors=1; }
  grep -Fqx 'Exec=runba toggle' "$desktop" || { printf 'Toggle 动作不应带文件占位符\n' >&2; errors=1; }
  if grep -Eq '^Exec=.*(%F|%U|%D|%N|%\*|sh -c|bash -c)' "$desktop"; then
    printf 'desktop 含不允许的多文件/Shell 占位符\n' >&2
    errors=1
  fi
  if grep -Eq '^MimeType=.*application/x-runba.*application/x-runba' "$desktop"; then
    printf 'desktop MimeType 重复\n' >&2
    errors=1
  fi
  desktop_file_validate_rc=0
  if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$desktop" >/dev/null 2>&1 || desktop_file_validate_rc=1
  fi
  [ "$desktop_file_validate_rc" = "0" ] || { printf 'desktop-file-validate 失败\n' >&2; errors=1; }
  python3 - "$xml" <<'PY' || errors=1
import sys, xml.etree.ElementTree as ET
p = sys.argv[1]
root = ET.parse(p).getroot()
ns = '{http://www.freedesktop.org/standards/shared-mime-info}'
if root.tag != ns + 'mime-info':
    raise SystemExit('MIME 根节点/命名空间不符')
types = root.findall(ns + 'mime-type')
if len(types) != 1 or types[0].attrib.get('type') != 'application/x-runba':
    raise SystemExit('MIME 类型必须恰好为 application/x-runba')
m = types[0]
globs = [g.attrib.get('pattern') for g in m.findall(ns + 'glob')]
if '*.runba' not in globs:
    raise SystemExit('MIME 缺少 *.runba glob')
if not any(c.attrib.get('type') == 'application/zip' for c in m.findall(ns + 'sub-class-of')):
    raise SystemExit('MIME 缺少 sub-class-of application/zip')
if not any(g.attrib.get('pattern') == '*' for g in m.findall(ns + 'glob')):
    pass
PY
  grep -Fq 'Exec=runba %f' "$pkg" || { printf 'package.sh 缺少 %f 自检\n' >&2; errors=1; }
  grep -Fq 'install -m 0644 "$ASSETS_DIR/runba.xml" "$APP_DIR/usr/share/mime/packages/runba.xml"' "$pkg" || { printf 'AppDir 未安装 runba.xml\n' >&2; errors=1; }
  grep -Fq 'install -m 0644 "$ASSETS_DIR/runba.xml" "$root/usr/share/mime/packages/runba.xml"' "$pkg" || { printf 'DEB 根未安装 runba.xml\n' >&2; errors=1; }
  grep -Fq 'application/x-runba' "$pkg" || { printf 'package.sh 缺少 MIME 类型校验\n' >&2; errors=1; }
  grep -Fq 'shared-mime-info' "$pkg" || { printf 'DEB Recommends 缺少 shared-mime-info\n' >&2; errors=1; }
  grep -Fq 'grep -Fq '\''Exec=runba %f'\'' "$root/runba.desktop"' "$pkg" || { printf 'AppImage 缺少 desktop Exec 自检\n' >&2; errors=1; }
  grep -Fq 'update-mime-database "${root}/usr/share/mime"' "$postinst" || { printf 'postinst 未在 DPKG_ROOT 下刷新 MIME 缓存\n' >&2; errors=1; }
  grep -Fq 'update-mime-database "${root}/usr/share/mime"' "$postrm" || { printf 'postrm 未在 DPKG_ROOT 下刷新 MIME 缓存\n' >&2; errors=1; }
  if grep -Eq 'update-mime-database[[:space:]]+/usr/share/mime' "$postinst" "$postrm"; then
    printf 'maintainer scripts 含绕过 DPKG_ROOT 的 MIME 缓存刷新\n' >&2
    errors=1
  fi
  return "$errors"
}

# 1. 实际资源与打包脚本静态检查。
if validate_assets "$DESKTOP" "$MIME_XML" "$PACKAGE_SH" "$POSTINST" "$POSTRM"; then
  record 1 actual_assets "desktop MimeType/Exec=runba %f、runba.xml 与 package/postinst/postrm 契约通过"
else
  record 0 actual_assets "实际资源或脚本契约失败"
fi

# 2. 语法检查与 MIME XML 在隔离目录中的 update-mime-database 实测。
syntax_ok=1
bash -n "$PACKAGE_SH" || syntax_ok=0
bash -n "$ASSETS/AppRun" || syntax_ok=0
sh -n "$POSTINST" || syntax_ok=0
sh -n "$POSTRM" || syntax_ok=0
if [ "$syntax_ok" = "1" ]; then
  record 1 syntax "package/AppRun/postinst/postrm shell 语法通过"
else
  record 0 syntax "shell 语法检查失败"
fi

if command -v update-mime-database >/dev/null 2>&1; then
  mkdir -p "$WORK/mime/packages"
  cp "$MIME_XML" "$WORK/mime/packages/runba.xml"
  if update-mime-database "$WORK/mime" >/dev/null 2>&1 && [ -s "$WORK/mime/mime.cache" ]; then
    record 1 isolated_mime_cache "隔离目录 update-mime-database 生成 mime.cache 成功（未写系统目录）"
  else
    record 0 isolated_mime_cache "隔离目录 update-mime-database 失败"
  fi
else
  record 1 isolated_mime_cache "当前环境无 update-mime-database，跳过隔离缓存刷新"
fi

# 3. 负向变异：只修改临时副本，校验器必须拒绝每种违规配置。
run_negative() {
  local name=$1 expected=$2
  shift 2
  local dir="$WORK/$name"
  mkdir -p "$dir/deb"
  cp "$DESKTOP" "$dir/runba.desktop"
  cp "$MIME_XML" "$dir/runba.xml"
  cp "$PACKAGE_SH" "$dir/package.sh"
  cp "$POSTINST" "$dir/deb/postinst"
  cp "$POSTRM" "$dir/deb/postrm"
  "$@" "$dir"
  err="$dir/err.txt"
  if validate_assets "$dir/runba.desktop" "$dir/runba.xml" "$dir/package.sh" "$dir/deb/postinst" "$dir/deb/postrm" >/dev/null 2>"$err"; then
    record 0 "$name" "变异未被拒绝"
  else
    if grep -Fq "$expected" "$err"; then
      record 1 "$name" "已拒绝：$expected"
    else
      record 0 "$name" "已拒绝但不是预期原因（期望 $expected，实际 $(tr '\n' ' ' <"$err")）"
    fi
  fi
}

# 临时变异：删除 desktop 的 MimeType 行，验证缺 MIME 声明会被拒绝。
mut_missing_mime() { sed -i '/^MimeType=/d' "$1/runba.desktop"; }
# 临时变异：把 %f 改为多文件占位符 %F，验证不会接受多文件入口。
mut_upper_placeholder() { sed -i 's/^Exec=runba %f$/Exec=runba %F/' "$1/runba.desktop"; }
# 临时变异：把 %f 改为 %*，验证不会接受 Shell 展开占位符。
mut_wildcard_placeholder() { sed -i 's/^Exec=runba %f$/Exec=runba %*/' "$1/runba.desktop"; }
# 临时变异：删除 MIME 的 *.runba glob，验证扩展名声明必需。
mut_missing_xml_glob() { sed -i '/<glob pattern="\*\.runba"\/>/d' "$1/runba.xml"; }
# 临时变异：替换 MIME 类型名，验证必须是 application/x-runba。
mut_wrong_xml_type() { sed -i 's/application\/x-runba/application\/x-other/' "$1/runba.xml"; }
# 临时变异：移除 AppDir 的 MIME XML 安装，验证 AppImage 安装契约。
mut_missing_appdir_install() { sed -i '/install -m 0644 "\$ASSETS_DIR\/runba.xml" "\$APP_DIR\/usr\/share\/mime\/packages\/runba.xml"/d' "$1/package.sh"; }
# 临时变异：移除 DEB 根下 MIME XML 安装，验证包内 MIME 声明必需。
mut_missing_deb_install() { sed -i '/install -m 0644 "\$ASSETS_DIR\/runba.xml" "\$root\/usr\/share\/mime\/packages\/runba.xml"/d' "$1/package.sh"; }
# 临时变异：删除 postinst 的 MIME 刷新调用，验证配置阶段会刷新缓存。
mut_missing_postinst_mime() { sed -i '/update-mime-database/d' "$1/deb/postinst"; }
# 临时变异：让 postrm 刷新真实系统路径，验证必须遵守 DPKG_ROOT。
mut_rootless_postrm_mime() { sed -i 's#update-mime-database "${root}/usr/share/mime"#update-mime-database /usr/share/mime#' "$1/deb/postrm"; }
# 临时变异：移除 shared-mime-info 推荐依赖，验证 MIME 工具依赖声明。
mut_missing_shared_mime() { sed -i 's/, shared-mime-info//' "$1/package.sh"; }
# 临时变异：移除 AppImage desktop Exec 自检，验证打包检验防回退。
mut_remove_pkg_exec_check() { sed -i "/grep -Fq 'Exec=runba %f' \"\$root\/runba.desktop\"/d" "$1/package.sh"; }

run_negative negative_missing_mime 'desktop 缺少 MimeType' mut_missing_mime
run_negative negative_exec_upper_F '不允许的多文件' mut_upper_placeholder
run_negative negative_exec_wildcard '不允许的多文件' mut_wildcard_placeholder
run_negative negative_missing_glob '缺少 *.runba glob' mut_missing_xml_glob
run_negative negative_wrong_mime_type 'MIME 类型必须恰好为 application/x-runba' mut_wrong_xml_type
run_negative negative_missing_appdir_xml 'AppDir 未安装 runba.xml' mut_missing_appdir_install
run_negative negative_missing_deb_xml 'DEB 根未安装 runba.xml' mut_missing_deb_install
run_negative negative_missing_postinst_mime 'postinst 未在 DPKG_ROOT 下刷新 MIME 缓存' mut_missing_postinst_mime
run_negative negative_rootless_postrm_mime '绕过 DPKG_ROOT' mut_rootless_postrm_mime
run_negative negative_missing_shared_mime 'Recommends 缺少 shared-mime-info' mut_missing_shared_mime
run_negative negative_missing_pkg_exec_check 'AppImage 缺少 desktop Exec 自检' mut_remove_pkg_exec_check

printf '[file-association-linux] total=%s passed=%s failed=%s verdict=%s\n' "$((PASS + FAIL))" "$PASS" "$FAIL" "$([ "$FAIL" -eq 0 ] && echo pass || echo fail)"
[ "$FAIL" -eq 0 ]
