#!/usr/bin/env bash
# @author kongweiguang
#
# Runba P24 macOS 发行打包入口（发行接口 v1）。
#
# 设计原因与约束：
# - 只接收已经编译好的 Release runba / runba-script-worker / runba-plugin-host，
#   不在本脚本内调用 Cargo/npm，也不从网络下载代码或资源；CI 与 xtask 负责构建前段。
# - 应用包固定为最小布局：Contents/MacOS 三个可执行文件同目录，满足
#   runba-script-worker 的同目录 sidecar 解析和 SDK 的
#   /Applications/Runba.app/Contents/MacOS/runba-plugin-host 固定路径；Resources 为空，
#   首装不夹带任何 .runba 包、插件清单或预置插件数据。
# - 正式发行必须先显式进入 formal-release，并同时具备 Developer ID Application 身份、
#   公证凭据、公证 Accepted、app/DMG staple 与 Gatekeeper 检查全部通过；任一缺失或失败
#   立即非零退出并清理暂存，绝不静默降级为本地测试或留下正式产物。
# - 未提供任何正式签名/公证配置时只进入 local-test：app 仅 ad-hoc 签名、不公证，
#   产物清单明确标记 formalRelease=false；日志不得称为正式发行通过。
# - 所有中间文件位于 OutDir 下的随机隐藏目录，只有全部检查通过后才移入最终文件名；
#   失败时清理暂存，旧产物不会被误当作本次成功结果。
# - 兼容 macOS 自带 bash 3.2：不使用关联数组、mapfile 或 bash 4+ 语法。
#
# 退出码：0 全部通过并产出；1 构建/校验/签名/公证/门禁失败；2 参数或正式发行配置错误。

set -euo pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
TEMPLATE="$SCRIPT_DIR/Info.plist.in"
APP_NAME="Runba.app"
BUNDLE_ID="dev.runba.app"
MIN_MACOS="11.0"
BIN_NAMES="runba runba-script-worker runba-plugin-host"

BIN_DIR=""
OUT_DIR=""
VERSION=""
ARCH=""
MACHO_ARCH=""
MODE=""
FORMAL_REQUESTED=0
SIGN_IDENTITY=""
NOTARY_PROFILE=""
NOTARY_KEY_PATH=""
NOTARY_KEY_ID=""
NOTARY_ISSUER_ID=""
ENTITLEMENTS=""
DMG_NAME=""
SHA_NAME=""
MANIFEST_NAME=""
DMG_PATH=""
DMG_SHA=""
STAGE=""
APP_DIR=""

# 打印用法、环境变量与退出码；正式参数名同时作为 CI/xtask 的稳定接口文档。
usage() {
	cat <<'USAGE'
用法:
  bash packaging/macos/package.sh <BinDir绝对路径> <OutDir绝对路径> <版本> <arm64|x64>

输入:
  BinDir  已编译 Release 二进制的绝对目录，必须包含普通可执行文件且非符号链接：
          runba、runba-script-worker、runba-plugin-host
  OutDir  绝对输出目录；不存在时在 macOS 上创建，中间文件只写其隐藏暂存目录
  version 纯数字 X.Y.Z（例如 1.0.0），同时写入 Info.plist 与产物文件名
  arch    arm64 或 x64（x64 对应 Mach-O x86_64）

输出（仅全部门禁通过后写出）:
  Runba-<version>-macos-<arch>.dmg
  Runba-<version>-macos-<arch>.dmg.sha256
  Runba-<version>-macos-<arch>.manifest.json

模式与正式发行环境变量:
  默认（未设置任何 RUNBA_MACOS_* 正式配置）为 local-test：只做 ad-hoc 签名，
  不公证，manifest 标记 formalRelease=false，不得称正式发行通过。
  设置以下任一变量即进入 formal-release，缺少必需项时直接失败，不回退本地模式：
    RUNBA_MACOS_RELEASE=1             显式要求正式发行门禁
    RUNBA_MACOS_SIGN_IDENTITY         必填；含 Developer ID Application 的签名身份
    公证凭据二选一：
      RUNBA_MACOS_NOTARY_PROFILE      notarytool 钥匙串 profile 名
      或同时设置 RUNBA_MACOS_NOTARY_KEY_PATH、RUNBA_MACOS_NOTARY_KEY_ID、
      RUNBA_MACOS_NOTARY_ISSUER_ID    App Store Connect API 密钥三件套
    RUNBA_MACOS_ENTITLEMENTS          可选；正式签名用的 entitlements 绝对路径

退出码: 0 成功；1 构建/校验/签名/公证/门禁失败；2 参数或正式发行配置错误。
USAGE
}

# 统一错误出口；exit 1 让调用方/CI 无法把失败当成功继续发布。
die() {
	printf '[ERROR] %s\n' "$*" >&2
	exit 1
}

# 参数或配置契约错误单独用退出码 2，便于 CI 区分用法问题与构建/门禁失败。
usage_error() {
	printf '[ERROR] %s\n' "$*" >&2
	printf '运行 `bash packaging/macos/package.sh` 查看接口说明。\n' >&2
	exit 2
}

# 退出清理只删除本脚本在 OutDir 下创建的随机暂存目录，不触碰旧产物或用户数据。
cleanup() {
	status=$?
	trap - EXIT INT TERM HUP
	if [ -n "${STAGE:-}" ] && [ -n "${OUT_DIR:-}" ]; then
		case "$STAGE" in
			"$OUT_DIR"/.runba-package.*)
				rm -rf "$STAGE" 2>/dev/null || true
				;;
		esac
	fi
	exit "$status"
}
trap cleanup EXIT INT TERM HUP

# 输出阶段信息，便于在 CI 日志中定位失败发生在参数、架构、依赖、签名还是公证阶段。
log() {
	printf '[p24m] %s\n' "$*"
}

# 校验版本只含数字点和 X.Y.Z 三段，避免 plist/文件名被空格、路径或控制字符污染。
validate_version() {
	case "$VERSION" in
		''|*[!0-9.]*)
			usage_error "版本必须是纯数字 X.Y.Z（例如 1.0.0），当前：$VERSION"
			;;
	esac
	if ! printf '%s\n' "$VERSION" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+'; then
		usage_error "版本必须是纯数字 X.Y.Z（例如 1.0.0），当前：$VERSION"
	fi
}

# 把接口架构名映射到 Mach-O 架构名；只接受 arm64 与 x64，避免 arm64e/通用二进制误标。
validate_arch() {
	case "$ARCH" in
		arm64)
			MACHO_ARCH="arm64"
			;;
		x64)
			MACHO_ARCH="x86_64"
			;;
		*)
			usage_error "架构只接受 arm64 或 x64，当前：$ARCH"
			;;
	esac
}

# 路径必须为绝对路径，且不接受根目录；bash 3.2 下 case 匹配比 realpath 更可移植。
require_absolute_path() {
	value=$1
	label=$2
	case "$value" in
		''|/*) ;;
		*)
			usage_error "$label 必须是绝对路径，当前：$value"
			;;
	esac
	[ -n "$value" ] || usage_error "$label 不能为空"
	if [ "$value" = "/" ]; then
		usage_error "$label 不能是根目录 /"
	fi
}

# 输入二进制必须是普通可执行文件且非符号链接；避免打包到链接目标或未编译占位文件。
require_input_binary() {
	name=$1
	path="$BIN_DIR/$name"
	if [ -L "$path" ]; then
		die "输入二进制不能是符号链接：$path"
	fi
	if [ ! -e "$path" ]; then
		die "缺少 Release 二进制：$path"
	fi
	if [ ! -f "$path" ]; then
		die "输入路径不是普通文件：$path"
	fi
	if [ ! -x "$path" ]; then
		die "输入二进制不可执行（需要 chmod +x）：$path"
	fi
}

# 在接触 macOS 工具前校验参数与输入，使非 macOS 环境和 CI 配置错误尽早失败且不写盘。
validate_inputs() {
	require_absolute_path "$BIN_DIR" "BinDir"
	require_absolute_path "$OUT_DIR" "OutDir"
	validate_version
	validate_arch
	if [ ! -d "$BIN_DIR" ]; then
		die "BinDir 不存在或不是目录：$BIN_DIR"
	fi
	for name in $BIN_NAMES; do
		require_input_binary "$name"
	done
	DMG_NAME="Runba-$VERSION-macos-$ARCH.dmg"
	SHA_NAME="$DMG_NAME.sha256"
	MANIFEST_NAME="Runba-$VERSION-macos-$ARCH.manifest.json"
}

# 解析正式发行门禁：任何正式变量出现就必须完整配置；缺失即失败，绝不回退 local-test。
parse_formal_config() {
	case "${RUNBA_MACOS_RELEASE:-}" in
		''|0) ;;
		1) ;;
		*)
			usage_error "RUNBA_MACOS_RELEASE 只接受 0 或 1，当前：${RUNBA_MACOS_RELEASE:-}"
			;;
	esac
	notary_any=0
	if [ -n "${RUNBA_MACOS_NOTARY_PROFILE:-}" ] || [ -n "${RUNBA_MACOS_NOTARY_KEY_PATH:-}" ] || [ -n "${RUNBA_MACOS_NOTARY_KEY_ID:-}" ] || [ -n "${RUNBA_MACOS_NOTARY_ISSUER_ID:-}" ]; then
		notary_any=1
	fi
	if [ "${RUNBA_MACOS_RELEASE:-}" = "1" ] || [ -n "${RUNBA_MACOS_SIGN_IDENTITY:-}" ] || [ "$notary_any" -eq 1 ] || [ -n "${RUNBA_MACOS_ENTITLEMENTS:-}" ]; then
		FORMAL_REQUESTED=1
	else
		FORMAL_REQUESTED=0
	fi
	if [ "$FORMAL_REQUESTED" -eq 0 ]; then
		MODE="local-test"
		return 0
	fi
	MODE="formal-release"
	SIGN_IDENTITY="${RUNBA_MACOS_SIGN_IDENTITY:-}"
	if [ -z "$SIGN_IDENTITY" ]; then
		usage_error "正式发行缺少 RUNBA_MACOS_SIGN_IDENTITY（必须是 Developer ID Application 证书身份）"
	fi
	case "$SIGN_IDENTITY" in
		*"Developer ID Application"*) ;;
		*)
			usage_error "RUNBA_MACOS_SIGN_IDENTITY 必须包含 Developer ID Application；不接受 ad-hoc 或 Apple Development"
			;;
	esac
	NOTARY_PROFILE="${RUNBA_MACOS_NOTARY_PROFILE:-}"
	NOTARY_KEY_PATH="${RUNBA_MACOS_NOTARY_KEY_PATH:-}"
	NOTARY_KEY_ID="${RUNBA_MACOS_NOTARY_KEY_ID:-}"
	NOTARY_ISSUER_ID="${RUNBA_MACOS_NOTARY_ISSUER_ID:-}"
	if [ -n "$NOTARY_PROFILE" ]; then
		if [ -n "$NOTARY_KEY_PATH" ] || [ -n "$NOTARY_KEY_ID" ] || [ -n "$NOTARY_ISSUER_ID" ]; then
			usage_error "RUNBA_MACOS_NOTARY_PROFILE 与 RUNBA_MACOS_NOTARY_KEY_PATH/KEY_ID/ISSUER_ID 只能二选一"
		fi
	else
		if [ -z "$NOTARY_KEY_PATH" ] && [ -z "$NOTARY_KEY_ID" ] && [ -z "$NOTARY_ISSUER_ID" ]; then
			usage_error "正式发行缺少公证凭据：设置 RUNBA_MACOS_NOTARY_PROFILE，或同时设置 RUNBA_MACOS_NOTARY_KEY_PATH、RUNBA_MACOS_NOTARY_KEY_ID、RUNBA_MACOS_NOTARY_ISSUER_ID"
		fi
		missing=""
		if [ -z "$NOTARY_KEY_PATH" ]; then missing="$missing RUNBA_MACOS_NOTARY_KEY_PATH"; fi
		if [ -z "$NOTARY_KEY_ID" ]; then missing="$missing RUNBA_MACOS_NOTARY_KEY_ID"; fi
		if [ -z "$NOTARY_ISSUER_ID" ]; then missing="$missing RUNBA_MACOS_NOTARY_ISSUER_ID"; fi
		if [ -n "$missing" ]; then
			usage_error "公证 API 凭据不完整，缺少:$missing"
		fi
		if [ ! -f "$NOTARY_KEY_PATH" ]; then
			die "RUNBA_MACOS_NOTARY_KEY_PATH 指向的 API 密钥文件不存在：$NOTARY_KEY_PATH"
		fi
	fi
	ENTITLEMENTS="${RUNBA_MACOS_ENTITLEMENTS:-}"
	if [ -n "$ENTITLEMENTS" ]; then
		case "$ENTITLEMENTS" in
			/*) ;;
			*)
				usage_error "RUNBA_MACOS_ENTITLEMENTS 必须是绝对路径，当前：$ENTITLEMENTS"
				;;
		esac
		if [ ! -f "$ENTITLEMENTS" ]; then
			die "RUNBA_MACOS_ENTITLEMENTS 指向的文件不存在：$ENTITLEMENTS"
		fi
	fi
}

# 非 Darwin 环境必须明确拒绝，防止在 Windows/WSL/Linux 上用桩工具或文本文件伪造 DMG。
require_darwin() {
	os_name=$(uname -s 2>/dev/null || true)
	if [ "$os_name" != "Darwin" ]; then
		die "macOS 发行包必须在 Darwin 实机构建（当前 uname -s=${os_name:-unknown}）；不会在非 macOS 生成伪 DMG"
	fi
}

# 检查单个命令存在；缺工具只报错说明，不自动安装 Xcode CLT 或提权操作系统。
require_tool() {
	if ! command -v "$1" >/dev/null 2>&1; then
		die "缺少 macOS 工具 $1；请安装 Xcode Command Line Tools（脚本不自动安装或提权）"
	fi
}

# 按模式检查所需工具；local-test 不需要 ditto/xcrun/spctl，但仍需真实 macOS 二进制与 DMG 工具。
require_tools() {
	for tool in lipo otool plutil codesign hdiutil ditto awk sed grep find sort cmp cp chmod mkdir mktemp mv rm ln wc tr head; do
		require_tool "$tool"
	done
	if [ "$MODE" = "formal-release" ]; then
		for tool in xcrun spctl; do
			require_tool "$tool"
		done
	fi
	if ! command -v shasum >/dev/null 2>&1 && ! command -v sha256sum >/dev/null 2>&1; then
		die "缺少 SHA-256 工具（shasum 或 sha256sum）"
	fi
}

# 计算文件 SHA-256，兼容 macOS 的 shasum 与测试/Linux 的 sha256sum。
sha256_file() {
	if command -v shasum >/dev/null 2>&1; then
		shasum -a 256 "$1" | awk '{print $1}'
	else
		sha256sum "$1" | awk '{print $1}'
	fi
}

# 跨 macOS BSD wc 与 GNU wc 输出文件字节数，供 manifest 记录实际产物大小。
file_size() {
	wc -c < "$1" | tr -d '[:space:]'
}

# 规整 lipo 输出为单行单词序列，便于精确拒绝多架构或额外空格噪声。
normalize_words() {
	printf '%s' "$1" | tr -d '\r' | awk '{$1=$1; print}'
}

# 逐个检查三个 Mach-O 必须精确等于请求的单一架构；通用二进制与错架构都不允许冒充。
check_architecture() {
	for name in $BIN_NAMES; do
		path="$BIN_DIR/$name"
		if ! raw=$(lipo -archs "$path" 2>/dev/null); then
			die "无法读取 Mach-O 架构：$path"
		fi
		got=$(normalize_words "$raw")
		if [ "$got" != "$MACHO_ARCH" ]; then
			die "架构不匹配：$name 需要 $MACHO_ARCH（接口架构 $ARCH），实际为 ${got:-未知}；拒绝通用二进制或错误架构"
		fi
	done
}

# 读取 Info.plist 原始值；用于校验模板替换后关键键真实落盘且可被 macOS 解析。
plist_read() {
	plutil -extract "$2" raw -o - "$1" 2>/dev/null
}

# 比对 plist 单键期望值；差异立即失败，避免版本号或执行文件名与包内实际不一致。
check_plist_value() {
	if ! value=$(plist_read "$1" "$2"); then
		die "Info.plist 缺少键 $2：$1"
	fi
	if [ "$value" != "$3" ]; then
		die "Info.plist 键 $2 期望 $3，实际 ${value:-空}"
	fi
}

# 校验 Info.plist 语法与本应用必需字段；LSUIElement 与高分辨率标记对应菜单栏代理形态。
verify_plist() {
	plist="$APP_DIR/Contents/Info.plist"
	if ! plutil -lint "$plist" >/dev/null; then
		die "Info.plist 语法校验失败：$plist"
	fi
	check_plist_value "$plist" CFBundleExecutable "runba"
	check_plist_value "$plist" CFBundleIdentifier "$BUNDLE_ID"
	check_plist_value "$plist" CFBundleShortVersionString "$VERSION"
	check_plist_value "$plist" CFBundleVersion "$VERSION"
	check_plist_value "$plist" LSMinimumSystemVersion "$MIN_MACOS"
	check_plist_value "$plist" LSUIElement "true"
	check_plist_value "$plist" NSHighResolutionCapable "true"
}

# 校验应用包恰好是最小文件集合且 Resources 为空；这是首装零插件和资源自包含的硬门禁。
verify_app_layout() {
	resources="$APP_DIR/Contents/Resources"
	if [ ! -d "$resources" ]; then
		die "应用包缺少 Contents/Resources：$APP_DIR"
	fi
	if [ -n "$(ls -A "$resources")" ]; then
		die "Contents/Resources 必须为空：当前发行不携带外部资源或预置插件，发现 $(ls -A "$resources" | tr '\n' ' ')"
	fi
	symlinks=$(find "$APP_DIR" -type l -print)
	if [ -n "$symlinks" ]; then
		die "应用包内不允许符号链接：$symlinks"
	fi
	actual_files=$(cd "$APP_DIR" && find . -type f -print | sed 's|^\./||' | LC_ALL=C sort)
	expected_files=$(printf '%s\n' 'Contents/Info.plist' 'Contents/MacOS/runba' 'Contents/MacOS/runba-plugin-host' 'Contents/MacOS/runba-script-worker' 'Contents/PkgInfo' | LC_ALL=C sort)
	if [ "$actual_files" != "$expected_files" ]; then
		die "应用包文件集合不符合最小布局：实际=[$actual_files] 期望=[$expected_files]"
	fi
	bundled=$(find "$APP_DIR" \( -name '*.runba' -o -name 'plugin.json' \) -print)
	if [ -n "$bundled" ]; then
		die "应用包不得内置插件包或插件清单：$bundled"
	fi
	for name in $BIN_NAMES; do
		if [ ! -x "$APP_DIR/Contents/MacOS/$name" ]; then
			die "应用包内二进制不可执行：Contents/MacOS/$name"
		fi
	done
}

# 在 OutDir 下建立随机暂存目录并组装 Runba.app；失败时由 EXIT trap 清理，不污染最终产物名。
assemble_app() {
	if [ -e "$OUT_DIR" ] && [ ! -d "$OUT_DIR" ]; then
		die "OutDir 已存在但不是目录：$OUT_DIR"
	fi
	if ! mkdir -p "$OUT_DIR"; then
		die "无法创建 OutDir：$OUT_DIR"
	fi
	if [ ! -f "$TEMPLATE" ]; then
		die "缺少 Info.plist 模板：$TEMPLATE"
	fi
	STAGE=$(mktemp -d "$OUT_DIR/.runba-package.XXXXXX")
	APP_DIR="$STAGE/$APP_NAME"
	mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
	chmod 0755 "$APP_DIR" "$APP_DIR/Contents" "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
	sed -e "s/@VERSION@/$VERSION/g" -e "s/@MIN_MACOS@/$MIN_MACOS/g" "$TEMPLATE" > "$APP_DIR/Contents/Info.plist"
	if grep -Eq '@[A-Z_]+@' "$APP_DIR/Contents/Info.plist"; then
		die "Info.plist 模板仍有未替换占位符"
	fi
	chmod 0644 "$APP_DIR/Contents/Info.plist"
	printf 'APPL????' > "$APP_DIR/Contents/PkgInfo"
	chmod 0644 "$APP_DIR/Contents/PkgInfo"
	for name in $BIN_NAMES; do
		src="$BIN_DIR/$name"
		dest="$APP_DIR/Contents/MacOS/$name"
		cp "$src" "$dest"
		chmod 0755 "$dest"
		if ! cmp -s "$src" "$dest"; then
			die "复制后二进制字节不一致：$name"
		fi
	done
	verify_plist
	verify_app_layout
}

# 检查三个二进制的动态依赖只来自系统路径或包内 @executable_path/@loader_path；
# 拒绝 Homebrew、/usr/local、@rpath 或包外相对路径，防止开发机可运行而干净 Mac 失败。
check_bundle_dependencies() {
	for name in $BIN_NAMES; do
		binary="$APP_DIR/Contents/MacOS/$name"
		if ! raw=$(otool -L "$binary" 2>/dev/null); then
			die "无法读取动态依赖：$binary"
		fi
		deps=$(printf '%s\n' "$raw" | sed -e '1d' -e 's/^[[:space:]]*//' -e 's/ (compatibility version.*$//' -e '/^$/d')
		if [ -z "$deps" ]; then
			die "otool -L 未返回任何动态依赖：$binary"
		fi
		while IFS= read -r dep; do
			[ -n "$dep" ] || continue
			case "$dep" in
				/System/Library/*|/Library/Apple/System/Library/*|/usr/lib/*)
					;;
				@executable_path/*|@loader_path/*)
					case "$dep" in
						*".."*)
							die "拒绝包含 .. 的相对动态依赖：$name -> $dep"
							;;
					esac
					rel=${dep#@executable_path/}
					rel=${rel#@loader_path/}
					if [ ! -f "$APP_DIR/Contents/MacOS/$rel" ]; then
						die "相对动态依赖不在应用包内：$name -> $dep"
					fi
					;;
				*)
					die "拒绝非系统动态依赖：$name -> $dep（不得依赖 Homebrew、/usr/local 或 @rpath）"
					;;
			esac
		done <<< "$deps"
	done
}

# 本地测试只用 ad-hoc 签名并立即校验；不调用公证也不宣称具备 Gatekeeper 发行资格。
sign_adhoc() {
	for name in runba-script-worker runba-plugin-host runba; do
		codesign --force --sign - "$APP_DIR/Contents/MacOS/$name" >/dev/null || die "ad-hoc 签名失败：$name"
	done
	codesign --force --sign - "$APP_DIR" >/dev/null || die "ad-hoc 签名失败：$APP_NAME"
	if ! codesign --verify --deep --strict --verbose=2 "$APP_DIR" >/dev/null 2>&1; then
		die "ad-hoc 签名校验失败：$APP_NAME"
	fi
}

# 正式签名统一启用 hardened runtime 与可信时间戳，并按需带 entitlements；逐层签嵌套可执行。
code_sign_developer_id() {
	target=$1
	if [ -n "$ENTITLEMENTS" ]; then
		codesign --force --options runtime --timestamp --entitlements "$ENTITLEMENTS" --sign "$SIGN_IDENTITY" "$target" >/dev/null
	else
		codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$target" >/dev/null
	fi
}

# 先签同目录 sidecar 再签应用包，避免外层签名覆盖内层改动导致 deep 校验失败。
sign_developer_id() {
	for name in runba-script-worker runba-plugin-host runba; do
		if ! code_sign_developer_id "$APP_DIR/Contents/MacOS/$name"; then
			die "Developer ID 签名失败：$name"
		fi
	done
	if ! code_sign_developer_id "$APP_DIR"; then
		die "Developer ID 签名失败：$APP_NAME"
	fi
}

# 核对签名确实来自 Developer ID Application、带 TeamIdentifier 与 hardened runtime，
# 且不是 adhoc；仅返回 codesign --verify 0 不足以证明可正式发行。
verify_developer_id_signature() {
	target=$1
	if ! codesign --verify --deep --strict --verbose=2 "$target" >/dev/null 2>&1; then
		die "签名校验失败：$target"
	fi
	if ! details=$(codesign -dv --verbose=4 "$target" 2>&1); then
		die "无法读取签名信息：$target"
	fi
	if ! printf '%s\n' "$details" | grep -q 'Authority=Developer ID Application'; then
		die "签名证书不是 Developer ID Application：$target"
	fi
	if printf '%s\n' "$details" | grep -q 'Signature=adhoc'; then
		die "拒绝 ad-hoc 签名充当正式发行：$target"
	fi
	if ! printf '%s\n' "$details" | grep -Eq 'TeamIdentifier=[A-Z0-9]+'; then
		die "签名缺少 TeamIdentifier：$target"
	fi
	if ! printf '%s\n' "$details" | grep -Eq 'flags=.*runtime'; then
		die "签名缺少 hardened runtime（--options runtime）：$target"
	fi
}

# 打包 app ZIP 供 notarytool 首先公证应用本体，使后续 DMG 内应用可被 staple 离线校验。
zip_app_for_notary() {
	ditto -c -k --keepParent "$APP_DIR" "$STAGE/Runba.app.zip" || die "创建公证 ZIP 失败"
	if [ ! -f "$STAGE/Runba.app.zip" ]; then
		die "ditto 未产出公证 ZIP：$STAGE/Runba.app.zip"
	fi
}

# 提交单个产物等待公证结果；同时检查退出码与 JSON status == Accepted，避免只看命令成功。
notarize_submission() {
	artifact=$1
	label=$2
	out_json="$STAGE/notary-$label.json"
	err_log="$STAGE/notary-$label.err"
	if [ -n "$NOTARY_PROFILE" ]; then
		if ! xcrun notarytool submit "$artifact" --keychain-profile "$NOTARY_PROFILE" --wait --output-format json >"$out_json" 2>"$err_log"; then
			cat "$err_log" >&2 || true
			die "公证提交失败（$label）；未继续后续步骤，未生成正式产物"
		fi
	else
		if ! xcrun notarytool submit "$artifact" --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID" --wait --output-format json >"$out_json" 2>"$err_log"; then
			cat "$err_log" >&2 || true
			die "公证提交失败（$label）；未继续后续步骤，未生成正式产物"
		fi
	fi
	status_value=$(sed -n 's/.*"status"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$out_json" | head -n 1)
	if [ "$status_value" != "Accepted" ]; then
		cat "$err_log" >&2 || true
		die "公证未通过（$label，status=${status_value:-unknown}）；不得作为正式发行，未输出最终产物"
	fi
}

# 对公证通过的 app 或 DMG 执行 staple 并回读票据，确保离线 Gatekeeper 可用。
staple_artifact() {
	target=$1
	label=$2
	xcrun stapler staple "$target" || die "公证票据 staple 失败：$label"
	xcrun stapler validate "$target" || die "公证票据 staple 校验失败：$label"
}

# 生成含 Runba.app 与 /Applications 拖放链接的压缩 DMG，并在本地执行 hdiutil verify。
create_dmg() {
	dmg_root="$STAGE/dmg-root"
	mkdir -p "$dmg_root"
	ditto "$APP_DIR" "$dmg_root/$APP_NAME" || die "复制应用到 DMG 暂存目录失败"
	if ! codesign --verify --deep --strict --verbose=2 "$dmg_root/$APP_NAME" >/dev/null 2>&1; then
		die "DMG 暂存目录内应用签名校验失败"
	fi
	if [ "$MODE" = "formal-release" ] && ! xcrun stapler validate "$dmg_root/$APP_NAME" >/dev/null; then
		die "DMG 暂存目录内应用公证票据校验失败"
	fi
	ln -s /Applications "$dmg_root/Applications" || die "创建 Applications 拖放链接失败"
	DMG_PATH="$STAGE/$DMG_NAME"
	hdiutil create -volname "Runba $VERSION $ARCH" -srcfolder "$dmg_root" -ov -format UDZO "$DMG_PATH" >/dev/null || die "创建 DMG 失败（hdiutil）"
	if [ ! -f "$DMG_PATH" ]; then
		die "hdiutil 未产出 DMG：$DMG_PATH"
	fi
	if ! hdiutil verify "$DMG_PATH" >/dev/null; then
		die "DMG 完整性校验失败（hdiutil verify）"
	fi
}

# 正式发行最终门禁：复核 app/DMG 签名、staple 票据、Gatekeeper spctl 与 DMG 完整性，
# 任一失败都中止且不提升暂存文件为最终产物。
verify_formal_release() {
	for name in runba-script-worker runba-plugin-host runba; do
		verify_developer_id_signature "$APP_DIR/Contents/MacOS/$name"
	done
	verify_developer_id_signature "$APP_DIR"
	if ! xcrun stapler validate "$APP_DIR" >/dev/null; then
		die "Runba.app 公证票据校验失败"
	fi
	if ! spctl_out=$(spctl --assess --type execute --verbose=4 "$APP_DIR" 2>&1); then
		printf '%s\n' "$spctl_out" >&2
		die "Gatekeeper 拒绝 Runba.app（spctl execute）；不得作为正式发行"
	fi
	if ! codesign --verify --verbose=2 "$DMG_PATH" >/dev/null 2>&1; then
		die "DMG 签名校验失败"
	fi
	if ! dmg_details=$(codesign -dv --verbose=4 "$DMG_PATH" 2>&1); then
		die "无法读取 DMG 签名信息"
	fi
	if ! printf '%s\n' "$dmg_details" | grep -q 'Authority=Developer ID Application'; then
		die "DMG 签名证书不是 Developer ID Application"
	fi
	if printf '%s\n' "$dmg_details" | grep -q 'Signature=adhoc'; then
		die "拒绝 ad-hoc 签名 DMG 充当正式发行"
	fi
	if ! xcrun stapler validate "$DMG_PATH" >/dev/null; then
		die "DMG 公证票据校验失败"
	fi
	if ! hdiutil verify "$DMG_PATH" >/dev/null; then
		die "DMG 最终完整性校验失败"
	fi
	if ! spctl_out=$(spctl --assess --type open --context context:primary-signature --verbose=4 "$DMG_PATH" 2>&1); then
		printf '%s\n' "$spctl_out" >&2
		die "Gatekeeper 拒绝 DMG（spctl open）；不得作为正式发行"
	fi
}

# 写入校验文件与 JSON 清单；记录最终签名后二进制与 DMG 的摘要、大小和真实模式标记。
write_release_metadata() {
	DMG_SHA=$(sha256_file "$DMG_PATH")
	printf '%s  %s\n' "$DMG_SHA" "$DMG_NAME" > "$STAGE/$SHA_NAME"
	if command -v shasum >/dev/null 2>&1; then
		(cd "$STAGE" && shasum -a 256 -c "$SHA_NAME" >/dev/null) || die "校验文件回读失败"
	else
		(cd "$STAGE" && sha256sum -c "$SHA_NAME" >/dev/null) || die "校验文件回读失败"
	fi
	runba_sha=$(sha256_file "$APP_DIR/Contents/MacOS/runba")
	runba_bytes=$(file_size "$APP_DIR/Contents/MacOS/runba")
	worker_sha=$(sha256_file "$APP_DIR/Contents/MacOS/runba-script-worker")
	worker_bytes=$(file_size "$APP_DIR/Contents/MacOS/runba-script-worker")
	host_sha=$(sha256_file "$APP_DIR/Contents/MacOS/runba-plugin-host")
	host_bytes=$(file_size "$APP_DIR/Contents/MacOS/runba-plugin-host")
	dmg_bytes=$(file_size "$DMG_PATH")
	formal_json="false"
	signing_json="adhoc"
	notary_json="not-run"
	if [ "$MODE" = "formal-release" ]; then
		formal_json="true"
		signing_json="developer-id"
		notary_json="accepted-stapled"
	fi
	cat > "$STAGE/$MANIFEST_NAME" <<EOF
{
  "format": "runba-macos-package-v1",
  "version": "$VERSION",
  "arch": "$ARCH",
  "machoArch": "$MACHO_ARCH",
  "bundleId": "$BUNDLE_ID",
  "minimumMacOS": "$MIN_MACOS",
  "mode": "$MODE",
  "formalRelease": $formal_json,
  "signing": "$signing_json",
  "notarization": "$notary_json",
  "dmg": {
    "file": "$DMG_NAME",
    "bytes": $dmg_bytes,
    "sha256": "$DMG_SHA"
  },
  "checksumFile": "$SHA_NAME",
  "binaries": [
    {
      "path": "Contents/MacOS/runba",
      "role": "desktop",
      "bytes": $runba_bytes,
      "sha256": "$runba_sha"
    },
    {
      "path": "Contents/MacOS/runba-script-worker",
      "role": "script-worker-sidecar",
      "bytes": $worker_bytes,
      "sha256": "$worker_sha"
    },
    {
      "path": "Contents/MacOS/runba-plugin-host",
      "role": "plugin-host-cli-bridge",
      "bytes": $host_bytes,
      "sha256": "$host_sha"
    }
  ]
}
EOF
}

# 仅在全部门禁通过后按固定文件名移入 OutDir；同卷 mv 原子替换单个文件。
promote_outputs() {
	if [ ! -w "$OUT_DIR" ]; then
		die "OutDir 不可写：$OUT_DIR"
	fi
	mv -f "$STAGE/$DMG_NAME" "$OUT_DIR/$DMG_NAME" || die "写入最终 DMG 失败"
	mv -f "$STAGE/$SHA_NAME" "$OUT_DIR/$SHA_NAME" || die "写入校验文件失败"
	mv -f "$STAGE/$MANIFEST_NAME" "$OUT_DIR/$MANIFEST_NAME" || die "写入发行清单失败"
	DMG_PATH="$OUT_DIR/$DMG_NAME"
}

# 末尾汇总明确区分 local-test 与 formal-release；本地模式固定输出不得称正式发行通过的警告。
print_summary() {
	printf '\n[p24m] 打包完成\n'
	printf '  输出目录: %s\n' "$OUT_DIR"
	printf '  DMG: %s\n' "$OUT_DIR/$DMG_NAME"
	printf '  SHA-256: %s\n' "$DMG_SHA"
	printf '  校验文件: %s\n' "$OUT_DIR/$SHA_NAME"
	printf '  清单: %s\n' "$OUT_DIR/$MANIFEST_NAME"
	printf '  版本/架构: %s / %s (%s)\n' "$VERSION" "$ARCH" "$MACHO_ARCH"
	if [ "$MODE" = "formal-release" ]; then
		printf '  模式: formal-release（Developer ID 签名、公证、staple 与 Gatekeeper 门禁通过）\n'
	else
		printf '  模式: local-test（仅 ad-hoc 签名、未公证；不得称正式发行通过）\n'
	fi
}

# 顶层编排：先校验参数/模式，再要求 Darwin 与工具，最后按模式执行最少必要的门禁。
main() {
	if [ "$#" -ne 4 ]; then
		usage >&2
		usage_error "需要 4 个参数：<BinDir绝对路径> <OutDir绝对路径> <版本> <arm64|x64>"
	fi
	BIN_DIR=$1
	OUT_DIR=$2
	VERSION=$3
	ARCH=$4
	validate_inputs
	parse_formal_config
	require_darwin
	require_tools
	log "开始检查输入二进制架构：$BIN_DIR -> $MACHO_ARCH"
	check_architecture
	log "组装 $APP_NAME（$MODE）"
	assemble_app
	log "检查动态依赖与首装零插件布局"
	check_bundle_dependencies
	if [ "$MODE" = "formal-release" ]; then
		log "正式发行：Developer ID 签名与公证门禁"
		sign_developer_id
		zip_app_for_notary
		notarize_submission "$STAGE/Runba.app.zip" "app"
		staple_artifact "$APP_DIR" "$APP_NAME"
		create_dmg
		if ! codesign --force --timestamp --sign "$SIGN_IDENTITY" "$DMG_PATH" >/dev/null; then
			die "Developer ID 签名 DMG 失败"
		fi
		notarize_submission "$DMG_PATH" "dmg"
		staple_artifact "$DMG_PATH" "$DMG_NAME"
		verify_formal_release
	else
		log "本地测试模式：只做 ad-hoc 签名，不签名发布、不公证"
		sign_adhoc
		create_dmg
	fi
	log "生成校验文件与发行清单"
	write_release_metadata
	promote_outputs
	print_summary
}

main "$@"
