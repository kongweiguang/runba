#!/usr/bin/env bash
# @author kongweiguang
# P25a macOS .runba 文档类型静态与隔离负测。
# 只读取 packaging/macos/Info.plist.in 与 package.sh，在临时目录用 Python plistlib 校勘；
# 不运行打包/签名/公证、不触碰系统配置、桌面、dist 或 target/soak。

set -u
set -o pipefail

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
MACOS_DIR="$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)"
PLIST="$MACOS_DIR/Info.plist.in"
PACKAGE_SH="$MACOS_DIR/package.sh"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/runba-p25a-macos-XXXXXX")"
PASS=0
FAIL=0

# 清理本次临时目录并返回结果状态。
cleanup() {
  rc=$?
  rm -rf -- "$WORK"
  exit "$rc"
}
trap cleanup EXIT

# 记录单项静态/负测结果。
record() {
  if [ "$1" = "1" ]; then
    PASS=$((PASS + 1))
    printf '[PASS] %s - %s\n' "$2" "$3"
  else
    FAIL=$((FAIL + 1))
    printf '[FAIL] %s - %s\n' "$2" "$3"
  fi
}

# 用 Python plistlib 校验 .runba UTI/文档类型和非覆盖默认程序契约；供实际模板与变异副本复用。
validate_plist() {
  local plist=$1
  python3 - "$plist" <<'PY'
import plistlib, sys
path = sys.argv[1]
with open(path, 'rb') as f:
    doc = plistlib.load(f)
if doc.get('CFBundleIdentifier') != 'dev.runba.app':
    raise SystemExit('bundle id 不符')
if doc.get('CFBundleExecutable') != 'runba':
    raise SystemExit('CFBundleExecutable 不符')
docs = doc.get('CFBundleDocumentTypes')
if not isinstance(docs, list) or len(docs) != 1:
    raise SystemExit('CFBundleDocumentTypes 必须恰好一项')
d = docs[0]
if d.get('CFBundleTypeRole') != 'Viewer':
    raise SystemExit('CFBundleTypeRole 必须为 Viewer')
if d.get('LSHandlerRank') != 'Alternate':
    raise SystemExit('LSHandlerRank 必须为 Alternate（不覆盖用户已有默认程序）')
if d.get('LSItemContentTypes') != ['dev.runba.package']:
    raise SystemExit('LSItemContentTypes 必须为 dev.runba.package')
if d.get('CFBundleTypeExtensions') != ['runba']:
    raise SystemExit('CFBundleTypeExtensions 必须为 runba')
if d.get('CFBundleTypeMIMETypes') != ['application/x-runba']:
    raise SystemExit('CFBundleTypeMIMETypes 必须为 application/x-runba')
if any('*' in str(v) or '%' in str(v) for v in d.get('CFBundleTypeExtensions', [])):
    raise SystemExit('扩展名不得含通配符/占位符')
uts = doc.get('UTExportedTypeDeclarations')
if not isinstance(uts, list) or len(uts) != 1:
    raise SystemExit('UTExportedTypeDeclarations 必须恰好一项')
u = uts[0]
if u.get('UTTypeIdentifier') != 'dev.runba.package':
    raise SystemExit('UTI 标识必须为 dev.runba.package')
if 'public.data' not in u.get('UTTypeConformsTo', []) or 'public.archive' not in u.get('UTTypeConformsTo', []):
    raise SystemExit('UTI 必须 conforms to public.data/public.archive')
tags = u.get('UTTypeTagSpecification', {})
if tags.get('public.filename-extension') != ['runba']:
    raise SystemExit('UTI 缺少 public.filename-extension=runba')
if tags.get('public.mime-type') != ['application/x-runba']:
    raise SystemExit('UTI 缺少 public.mime-type=application/x-runba')
PY
}

# 校验 package.sh 保留关联声明与 plutil 校验；避免只改模板而打包流程遗漏核验。
validate_package() {
  local pkg=$1 errors=0
  grep -Fq 'DOCUMENT_UTI="dev.runba.package"' "$pkg" || { printf '缺少 DOCUMENT_UTI 定义\n' >&2; errors=1; }
  grep -Fq 'CFBundleDocumentTypes.0.CFBundleTypeRole "Viewer"' "$pkg" || { printf '缺少 Viewer plutil 校验\n' >&2; errors=1; }
  grep -Fq 'CFBundleDocumentTypes.0.LSHandlerRank "Alternate"' "$pkg" || { printf '缺少 Alternate plutil 校验\n' >&2; errors=1; }
  grep -Fq 'CFBundleDocumentTypes.0.LSItemContentTypes.0 "$DOCUMENT_UTI"' "$pkg" || { printf '缺少文档 UTI plutil 校验\n' >&2; errors=1; }
  grep -Fq 'UTExportedTypeDeclarations.0.UTTypeIdentifier "$DOCUMENT_UTI"' "$pkg" || { printf '缺少导出 UTI plutil 校验\n' >&2; errors=1; }
  grep -Fq '<key>public.filename-extension</key>' "$pkg" || { printf '缺少 UTI 扩展名标签检查\n' >&2; errors=1; }
  return "$errors"
}

if validate_plist "$PLIST" >/dev/null 2>"$WORK/err.txt" && validate_package "$PACKAGE_SH" >/dev/null 2>>"$WORK/err.txt"; then
  record 1 actual_plist_and_package "Info.plist UTI/文档类型与 package.sh 校验契约通过（Viewer/Alternate/runba）"
else
  record 0 actual_plist_and_package "实际模板或打包脚本契约失败：$(tr '\n' ' ' <"$WORK/err.txt")"
fi

if bash -n "$PACKAGE_SH"; then
  record 1 package_syntax "package.sh bash 语法检查通过"
else
  record 0 package_syntax "package.sh bash 语法检查失败"
fi

# 负向变异：只修改临时副本，必须被 plist/package 校验拒绝。
run_negative() {
  local name=$1 kind=$2 expected=$3
  shift 3
  local copy="$WORK/$name"
  if [ "$kind" = "plist" ]; then
    cp "$PLIST" "$copy"
  else
    cp "$PACKAGE_SH" "$copy"
  fi
  "$@" "$copy"
  err="$WORK/$name.err"
  if [ "$kind" = "plist" ]; then
    if validate_plist "$copy" >/dev/null 2>"$err"; then
      record 0 "$name" "变异未被拒绝"
    elif grep -Fq "$expected" "$err"; then
      record 1 "$name" "已拒绝：$expected"
    else
      record 0 "$name" "拒绝原因不符（期望 $expected，实际 $(tr '\n' ' ' <"$err")）"
    fi
  else
    if validate_package "$copy" >/dev/null 2>"$err"; then
      record 0 "$name" "变异未被拒绝"
    elif grep -Fq "$expected" "$err"; then
      record 1 "$name" "已拒绝：$expected"
    else
      record 0 "$name" "拒绝原因不符（期望 $expected，实际 $(tr '\n' ' ' <"$err")）"
    fi
  fi
}

# 临时变异：把 LSHandlerRank 改为 Default，验证不会覆盖用户默认程序。
mut_rank_default() { sed -i 's#<string>Alternate</string>#<string>Default</string>#' "$1"; }
# 临时变异：把文档扩展名改为通配符 *，验证只接受 runba。
mut_extension_wildcard() { sed -i '0,/<string>runba<\/string>/s//<string>*<\/string>/' "$1"; }
# 临时变异：删除 CFBundleDocumentTypes，验证文档关联声明必需。
mut_missing_docs() { python3 - "$1" <<'PY'
import plistlib,sys
p=sys.argv[1]
with open(p,'rb') as f: d=plistlib.load(f)
del d['CFBundleDocumentTypes']
with open(p,'wb') as f: plistlib.dump(d,f)
PY
}
# 临时变异：只改 UTTypeIdentifier，验证导出 UTI 标识必须匹配。
mut_wrong_uti() { python3 - "$1" <<'PY'
import plistlib,sys
p=sys.argv[1]
with open(p,'rb') as f: d=plistlib.load(f)
d['UTExportedTypeDeclarations'][0]['UTTypeIdentifier']='dev.runba.wrong'
with open(p,'wb') as f: plistlib.dump(d,f)
PY
}
# 临时变异：删除 UTI 扩展名标签，验证 public.filename-extension 必需。
mut_missing_tag_spec() { python3 - "$1" <<'PY'
import plistlib,sys
p=sys.argv[1]
with open(p,'rb') as f: d=plistlib.load(f)
del d['UTExportedTypeDeclarations'][0]['UTTypeTagSpecification']['public.filename-extension']
with open(p,'wb') as f: plistlib.dump(d,f)
PY
}
# 临时变异：替换 MIME 类型，验证声明必须为 application/x-runba。
mut_bad_mime() { sed -i 's#application/x-runba#application/x-other#' "$1"; }
# 临时变异：移除 package.sh 的 Alternate 检查，验证打包校验防漏。
mut_missing_plist_rank_check() { sed -i '/CFBundleDocumentTypes.0.LSHandlerRank "Alternate"/d' "$1"; }
# 临时变异：移除 package.sh 的文档 UTI 检查，验证打包校验防漏。
mut_missing_uti_check() { sed -i '/CFBundleDocumentTypes.0.LSItemContentTypes.0 "\$DOCUMENT_UTI"/d' "$1"; }
# 临时变异：改错 DOCUMENT_UTI 常量，验证打包脚本会拒绝错误 UTI。
mut_wrong_document_uti() { sed -i 's/DOCUMENT_UTI="dev.runba.package"/DOCUMENT_UTI="wrong.uti"/' "$1"; }

run_negative negative_rank_default plist 'LSHandlerRank 必须为 Alternate' mut_rank_default
run_negative negative_extension_wildcard plist 'CFBundleTypeExtensions 必须为 runba' mut_extension_wildcard
run_negative negative_missing_document_types plist 'CFBundleDocumentTypes 必须恰好一项' mut_missing_docs
run_negative negative_wrong_uti plist 'UTI 标识必须为 dev.runba.package' mut_wrong_uti
run_negative negative_missing_filename_tag plist 'public.filename-extension=runba' mut_missing_tag_spec
run_negative negative_wrong_mime plist 'CFBundleTypeMIMETypes 必须为 application/x-runba' mut_bad_mime
run_negative negative_missing_rank_check package '缺少 Alternate plutil 校验' mut_missing_plist_rank_check
run_negative negative_missing_uti_check package '缺少文档 UTI plutil 校验' mut_missing_uti_check
run_negative negative_wrong_document_uti package '缺少 DOCUMENT_UTI 定义' mut_wrong_document_uti

printf '[file-association-macos] total=%s passed=%s failed=%s verdict=%s\n' "$((PASS + FAIL))" "$PASS" "$FAIL" "$([ "$FAIL" -eq 0 ] && echo pass || echo fail)"
[ "$FAIL" -eq 0 ]
