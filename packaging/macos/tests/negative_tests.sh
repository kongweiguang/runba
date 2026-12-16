#!/usr/bin/env bash
# @author kongweiguang
#
# P24m macOS 打包脚本的隔离静态/负向测试。
#
# 设计原因与约束：
# - 本机不是 macOS，本脚本只在小临时目录里验证参数校验、正式发行门禁、错架构/坏依赖拒绝
#   与失败清理；绝不运行 Cargo/npm、访问网络、读取密钥或用户数据、修改系统配置。
# - 部分用例把临时伪造的 uname/lipo/otool/plutil/codesign/xcrun 等放入子进程 PATH，仅用于
#   触发脚本的拒绝分支；这不是 macOS 实机测试，也不能证明真实签名/公证/DMG 可用。
# - 所有临时夹具与输出位于 mktemp 根下，退出时清理；不触碰仓库 target/soak、正式产物或真实数据。

set -u
set -o pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
PACKAGE_SH="$SCRIPT_DIR/../package.sh"
ICON_SOURCE_DIR="$SCRIPT_DIR/../../linux/icons"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/runba-p24m-neg.XXXXXX")
PASS=0
FAIL=0
CASE_NO=0

# 退出清理：只删除本测试脚本创建的临时根，失败时保留失败输出在终端已打印的内容。
cleanup() {
	status=$?
	trap - EXIT INT TERM HUP
	rm -rf "$WORK"
	exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

unset RUNBA_MACOS_RELEASE RUNBA_MACOS_SIGN_IDENTITY RUNBA_MACOS_NOTARY_PROFILE
unset RUNBA_MACOS_NOTARY_KEY_PATH RUNBA_MACOS_NOTARY_KEY_ID RUNBA_MACOS_NOTARY_ISSUER_ID
unset RUNBA_MACOS_ENTITLEMENTS

if [ ! -f "$PACKAGE_SH" ]; then
	printf '[FAIL] 找不到打包脚本：%s\n' "$PACKAGE_SH" >&2
	exit 2
fi

# 记录通过用例并累加计数，便于末尾给出明确通过数。
record_pass() {
	PASS=$((PASS + 1))
	printf '[PASS] %s\n' "$1"
}

# 记录失败用例并打印已捕获输出末尾，避免把失败隐藏成仅退出码非零。
record_fail() {
	FAIL=$((FAIL + 1))
	printf '[FAIL] %s\n' "$1"
	if [ -n "${CASE_OUT:-}" ] && [ -f "$CASE_OUT" ]; then
		sed -n '1,20p' "$CASE_OUT" | sed 's/^/       stdout: /'
	fi
	if [ -n "${CASE_ERR:-}" ] && [ -f "$CASE_ERR" ]; then
		sed -n '1,20p' "$CASE_ERR" | sed 's/^/       stderr: /'
	fi
}

# 断言目录不存在或为空；用于确认失败没有留下 DMG、校验、清单或隐藏暂存目录。
assert_out_clean() {
	dir=$1
	label=$2
	if [ -d "$dir" ]; then
		leftovers=$(find "$dir" ! -path "$dir" -print | sed -n '1,5p')
		if [ -n "$leftovers" ]; then
			CASE_OUT=""
			CASE_ERR=""
			record_fail "$label（OutDir 残留：$leftovers）"
			return 1
		fi
	fi
	return 0
}

# 运行打包命令并断言退出码与错误文本；所有外部命令只在本临时夹具和 PATH 下执行。
check_failure() {
	label=$1
	expected_code=$2
	expected_text=$3
	shift 3
	CASE_NO=$((CASE_NO + 1))
	CASE_OUT="$WORK/stdout-$CASE_NO"
	CASE_ERR="$WORK/stderr-$CASE_NO"
	"$@" >"$CASE_OUT" 2>"$CASE_ERR"
	code=$?
	if [ "$code" -ne "$expected_code" ]; then
		record_fail "$label（期望退出码 $expected_code，实际 $code）"
		return 1
	fi
	if [ -n "$expected_text" ]; then
		if ! grep -Fq "$expected_text" "$CASE_OUT" "$CASE_ERR"; then
			record_fail "$label（缺少预期文本：$expected_text）"
			return 1
		fi
	fi
	record_pass "$label"
	return 0
}

# 构造三个普通可执行占位二进制；测试只验证脚本前置校验与工具门禁，不执行这些文件。
make_fixture_bin() {
	dir=$1
	mkdir -p "$dir"
	for name in runba runba-script-worker runba-plugin-host; do
		printf 'fake-release-%s\n' "$name" > "$dir/$name"
		chmod 0755 "$dir/$name"
	done
}

# 计算单文件摘要，供图标源只读断言与产物组快照比较使用。
file_sha() {
	if command -v shasum >/dev/null 2>&1; then
		shasum -a 256 "$1" | awk '{print $1}'
	else
		sha256sum "$1" | awk '{print $1}'
	fi
}

# 递归生成目录内容摘要快照（相对路径+类型/内容摘要），用于断言失败回滚与无关文件原样保留。
dir_snapshot() {
	root=$1
	(
		cd "$root" || exit 1
		find . -type d -print | LC_ALL=C sort | while IFS= read -r entry; do
			[ "$entry" = "." ] && continue
			printf 'D %s\n' "$entry"
		done
		find . -type f -print | LC_ALL=C sort | while IFS= read -r entry; do
			printf 'F %s %s\n' "$entry" "$(file_sha "$root/${entry#./}")"
		done
		find . -type l -print | LC_ALL=C sort | while IFS= read -r entry; do
			printf 'L %s\n' "$entry"
		done
	)
}

# 比较目录快照与基准完全一致；不一致时记录失败并给出差异首行。
assert_snapshot_equal() {
	dir=$1
	expected_snapshot=$2
	label=$3
	actual_snapshot=$(dir_snapshot "$dir")
	if [ "$actual_snapshot" = "$expected_snapshot" ]; then
		record_pass "$label"
		return 0
	fi
	CASE_OUT=""
	CASE_ERR=""
	record_fail "$label（目录内容发生变化）"
	printf '%s\n' "$actual_snapshot" > "$WORK/actual-snapshot-$CASE_NO.txt"
	printf '%s\n' "$expected_snapshot" > "$WORK/expected-snapshot-$CASE_NO.txt"
	diff -u "$WORK/expected-snapshot-$CASE_NO.txt" "$WORK/actual-snapshot-$CASE_NO.txt" | sed -n '1,20p' | sed 's/^/       diff: /'
	return 1
}

# 运行预期成功的桩流程；仅用于验证成组发布/备份清理逻辑，不代表真实 DMG 产物。
run_success() {
	label=$1
	shift
	CASE_NO=$((CASE_NO + 1))
	CASE_OUT="$WORK/stdout-$CASE_NO"
	CASE_ERR="$WORK/stderr-$CASE_NO"
	"$@" >"$CASE_OUT" 2>"$CASE_ERR"
	code=$?
	if [ "$code" -ne 0 ]; then
		record_fail "$label（期望退出 0，实际 $code）"
		return 1
	fi
	return 0
}

BIN_OK="$WORK/bin-ok"
make_fixture_bin "$BIN_OK"
DMG_NAME="Runba-0.1.0-macos-arm64.dmg"
SHA_NAME="$DMG_NAME.sha256"
MANIFEST_NAME="Runba-0.1.0-macos-arm64.manifest.json"
if [ ! -d "$ICON_SOURCE_DIR" ]; then
	printf '[FAIL] 找不到只读图标源目录：%s\n' "$ICON_SOURCE_DIR" >&2
	exit 2
fi
ICON_HASH_BEFORE=""
for size in 16 32 48 64 128 256 512; do
	icon_path="$ICON_SOURCE_DIR/runba-$size.png"
	if [ ! -f "$icon_path" ]; then
		printf '[FAIL] 缺少图标源：%s\n' "$icon_path" >&2
		exit 2
	fi
	ICON_HASH_BEFORE="$ICON_HASH_BEFORE $(file_sha "$icon_path")"
done

# 1. 参数数量/路径/版本/架构契约错误均返回 2，且不创建 OutDir。
check_failure "无参数返回用法错误" 2 "需要 4 个参数" bash "$PACKAGE_SH"
check_failure "3 个参数返回用法错误" 2 "需要 4 个参数" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-c2" 0.1.0
check_failure "5 个参数返回用法错误" 2 "需要 4 个参数" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-c2" 0.1.0 arm64 extra
assert_out_clean "$WORK/out-c2" "参数错误不创建输出目录"

check_failure "相对 BinDir 被拒绝" 2 "BinDir 必须是绝对路径" bash "$PACKAGE_SH" "relative/bin" "$WORK/out-c3" 0.1.0 arm64
check_failure "相对 OutDir 被拒绝" 2 "OutDir 必须是绝对路径" bash "$PACKAGE_SH" "$BIN_OK" "relative/out" 0.1.0 arm64
check_failure "根目录 OutDir 被拒绝" 2 "OutDir 不能是根目录" bash "$PACKAGE_SH" "$BIN_OK" "/" 0.1.0 arm64
assert_out_clean "$WORK/out-c3" "路径错误不创建输出目录"

check_failure "版本 1.0 被拒绝" 2 "版本必须是纯数字 X.Y.Z" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-ver1" 1.0 arm64
check_failure "带后缀版本被拒绝" 2 "版本必须是纯数字 X.Y.Z" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-ver2" 0.1.0-rc1 arm64
check_failure "v 前缀版本被拒绝" 2 "版本必须是纯数字 X.Y.Z" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-ver3" v0.1.0 arm64
assert_out_clean "$WORK/out-ver1" "版本错误不创建输出目录"

check_failure "amd64 架构名被拒绝" 2 "架构只接受 arm64 或 x64" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-arch1" 0.1.0 amd64
check_failure "x86_64 接口名被拒绝" 2 "架构只接受 arm64 或 x64" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-arch2" 0.1.0 x86_64
check_failure "arm64e 架构名被拒绝" 2 "架构只接受 arm64 或 x64" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-arch3" 0.1.0 arm64e
assert_out_clean "$WORK/out-arch1" "架构错误不创建输出目录"

# 2. 输入目录/二进制缺失、符号链接、不可执行均在 macOS 检查之前失败。
check_failure "缺少 BinDir 被拒绝" 1 "BinDir 不存在或不是目录" bash "$PACKAGE_SH" "$WORK/no-such-bin" "$WORK/out-nobin" 0.1.0 arm64
assert_out_clean "$WORK/out-nobin" "缺少 BinDir 不创建输出目录"

BIN_MISSING="$WORK/bin-missing"
make_fixture_bin "$BIN_MISSING"
rm -f "$BIN_MISSING/runba-script-worker"
check_failure "缺少 runba-script-worker 被拒绝" 1 "缺少 Release 二进制" bash "$PACKAGE_SH" "$BIN_MISSING" "$WORK/out-missing" 0.1.0 arm64
assert_out_clean "$WORK/out-missing" "缺少二进制不创建输出目录"

BIN_SYMLINK="$WORK/bin-symlink"
make_fixture_bin "$BIN_SYMLINK"
rm -f "$BIN_SYMLINK/runba"
ln -s "$BIN_OK/runba" "$BIN_SYMLINK/runba"
check_failure "符号链接二进制被拒绝" 1 "输入二进制不能是符号链接" bash "$PACKAGE_SH" "$BIN_SYMLINK" "$WORK/out-link" 0.1.0 arm64
assert_out_clean "$WORK/out-link" "符号链接不创建输出目录"

BIN_NOEXEC="$WORK/bin-noexec"
make_fixture_bin "$BIN_NOEXEC"
chmod 0644 "$BIN_NOEXEC/runba-plugin-host"
check_failure "不可执行二进制被拒绝" 1 "输入二进制不可执行" bash "$PACKAGE_SH" "$BIN_NOEXEC" "$WORK/out-noexec" 0.1.0 arm64
assert_out_clean "$WORK/out-noexec" "不可执行二进制不创建输出目录"

# 2b. 图标源严格检查：缺少仓库只读图标源时拒绝，且不创建 OutDir。
NO_ICON_ROOT="$WORK/no-icons"
mkdir -p "$NO_ICON_ROOT/packaging/macos"
cp "$PACKAGE_SH" "$NO_ICON_ROOT/packaging/macos/package.sh"
cp "$SCRIPT_DIR/../Info.plist.in" "$NO_ICON_ROOT/packaging/macos/Info.plist.in"
check_failure "缺少只读图标源被拒绝" 1 "缺少图标源" \
	bash "$NO_ICON_ROOT/packaging/macos/package.sh" "$BIN_OK" "$WORK/out-noicon" 0.1.0 arm64
assert_out_clean "$WORK/out-noicon" "缺少图标源不创建输出目录"

# 2c. 非预期目标预检：三个最终文件名位置若是目录/符号链接，在改动任何文件前拒绝。
OUT_BAD_DIR="$WORK/out-bad-dir"
mkdir -p "$OUT_BAD_DIR/Runba-0.1.0-macos-arm64.dmg"
printf 'unrelated-dir\n' > "$OUT_BAD_DIR/keep.txt"
SNAP_BAD_DIR=$(dir_snapshot "$OUT_BAD_DIR")
check_failure "OutDir 目标为目录时拒绝非预期目标" 1 "拒绝非预期目标" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_BAD_DIR" 0.1.0 arm64
assert_snapshot_equal "$OUT_BAD_DIR" "$SNAP_BAD_DIR" "拒绝目录目标且未改动无关内容"

OUT_BAD_LINK="$WORK/out-bad-link"
mkdir -p "$OUT_BAD_LINK"
printf 'symlink-sentinel\n' > "$WORK/link-target.txt"
ln -s "$WORK/link-target.txt" "$OUT_BAD_LINK/Runba-0.1.0-macos-arm64.dmg.sha256"
printf 'unrelated-link\n' > "$OUT_BAD_LINK/keep.txt"
check_failure "OutDir 目标为符号链接时拒绝非预期目标" 1 "拒绝非预期目标" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_BAD_LINK" 0.1.0 arm64
if [ -L "$OUT_BAD_LINK/Runba-0.1.0-macos-arm64.dmg.sha256" ] && [ "$(cat "$OUT_BAD_LINK/keep.txt")" = "unrelated-link" ] && [ "$(cat "$WORK/link-target.txt")" = "symlink-sentinel" ]; then
	record_pass "拒绝符号链接目标且未改动链接/无关文件"
else
	CASE_OUT=""
	CASE_ERR=""
	record_fail "符号链接目标被改写或无关文件变化"
fi

# 3. 正式发行门禁配置不完整时统一 exit 2，绝不因为无密钥而降级为 local-test。
check_failure "仅 RUNBA_MACOS_RELEASE=1 被拒绝" 2 "缺少 RUNBA_MACOS_SIGN_IDENTITY" \
	env RUNBA_MACOS_RELEASE=1 bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal1" 0.1.0 arm64
check_failure "Apple Development 身份被拒绝" 2 "必须包含 Developer ID Application" \
	env RUNBA_MACOS_SIGN_IDENTITY="Apple Development: Test (TEAM123456)" RUNBA_MACOS_NOTARY_PROFILE="fake-profile" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal2" 0.1.0 arm64
check_failure "有 Developer ID 身份但缺公证凭据被拒绝" 2 "缺少公证凭据" \
	env RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal3" 0.1.0 arm64
check_failure "有公证 profile 但缺签名身份被拒绝" 2 "缺少 RUNBA_MACOS_SIGN_IDENTITY" \
	env RUNBA_MACOS_NOTARY_PROFILE="fake-profile" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal4" 0.1.0 arm64
check_failure "公证 API 凭据缺少 issuer 被拒绝" 2 "RUNBA_MACOS_NOTARY_ISSUER_ID" \
	env RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	RUNBA_MACOS_NOTARY_KEY_PATH="$WORK/not-read.p8" RUNBA_MACOS_NOTARY_KEY_ID="FAKEKEYID" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal5" 0.1.0 arm64
if [ -e "$WORK/not-read.p8" ]; then
	record_fail "缺失 API 密钥文件不应被创建或读取"
else
	record_pass "缺失 API 密钥文件未被创建或读取"
fi
check_failure "公证 profile 与 API 密钥混用被拒绝" 2 "只能二选一" \
	env RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	RUNBA_MACOS_NOTARY_PROFILE="fake-profile" RUNBA_MACOS_NOTARY_KEY_PATH="$WORK/not-read.p8" \
	RUNBA_MACOS_NOTARY_KEY_ID="FAKEKEYID" RUNBA_MACOS_NOTARY_ISSUER_ID="FAKEISSUER" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal6" 0.1.0 arm64
check_failure "相对 entitlements 路径被拒绝" 2 "RUNBA_MACOS_ENTITLEMENTS 必须是绝对路径" \
	env RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	RUNBA_MACOS_NOTARY_PROFILE="fake-profile" RUNBA_MACOS_ENTITLEMENTS="relative.plist" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal7" 0.1.0 arm64
assert_out_clean "$WORK/out-formal1" "正式配置错误不创建输出目录"

# 4. 非 macOS 宿主（当前 Windows/WSL）必须拒绝生成伪 DMG，且不创建 OutDir。
HOST_OS=$(uname -s 2>/dev/null || printf 'unknown')
if [ "$HOST_OS" != "Darwin" ]; then
	check_failure "非 Darwin 宿主拒绝打包" 1 "必须在 Darwin 实机构建" \
		bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-nondarwin" 0.1.0 arm64
	assert_out_clean "$WORK/out-nondarwin" "非 Darwin 不创建输出目录"
else
	check_failure "真实 Darwin 对占位二进制拒绝 lipo" 1 "无法读取 Mach-O 架构" \
		bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-fakebin" 0.1.0 arm64
	assert_out_clean "$WORK/out-fakebin" "占位二进制不产出文件"
fi

# 5. 临时桩工具只用于触发拒绝分支；以下均为隔离负测，不代表 macOS 实机/真实 DMG 通过。
SHIMS="$WORK/shims"
mkdir -p "$SHIMS"
cat > "$SHIMS/uname" <<'SHIM'
#!/usr/bin/env bash
printf 'Darwin\n'
SHIM
cat > "$SHIMS/lipo" <<'SHIM'
#!/usr/bin/env bash
path=""
for arg in "$@"; do path=$arg; done
name=${path##*/}
if [ -n "${FAKE_LIPO_BAD_NAME:-}" ] && [ "$name" = "$FAKE_LIPO_BAD_NAME" ] && [ -n "${FAKE_LIPO_BAD_ARCH:-}" ]; then
	printf '%s\n' "$FAKE_LIPO_BAD_ARCH"
else
	printf '%s\n' "${FAKE_LIPO_ARCH:-arm64}"
fi
SHIM
cat > "$SHIMS/otool" <<'SHIM'
#!/usr/bin/env bash
path=""
for arg in "$@"; do path=$arg; done
printf '%s:\n' "$path"
if [ -n "${FAKE_OTOOL_BAD_DEP:-}" ]; then
	printf '\t%s (compatibility version 1.0.0, current version 1.0.0)\n' "$FAKE_OTOOL_BAD_DEP"
else
	printf '\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1.0.0)\n'
fi
SHIM
cat > "$SHIMS/plutil" <<'SHIM'
#!/usr/bin/env bash
if [ "${1:-}" = "-lint" ]; then
	printf 'OK\n'
	exit 0
fi
if [ "${1:-}" = "-extract" ]; then
	key=${2:-}
	case "$key" in
		CFBundleExecutable) printf 'runba\n' ;;
		CFBundleIconFile) printf 'AppIcon\n' ;;
		CFBundleIdentifier) printf 'dev.runba.app\n' ;;
		CFBundleShortVersionString|CFBundleVersion) printf '%s\n' "${FAKE_PLIST_VERSION:-0.1.0}" ;;
		LSMinimumSystemVersion) printf '11.0\n' ;;
		LSUIElement|NSHighResolutionCapable) printf 'true\n' ;;
		CFBundleDocumentTypes.0.CFBundleTypeRole) printf 'Viewer\n' ;;
		CFBundleDocumentTypes.0.LSHandlerRank) printf 'Alternate\n' ;;
		CFBundleDocumentTypes.0.CFBundleTypeExtensions.0) printf 'runba\n' ;;
		CFBundleDocumentTypes.0.LSItemContentTypes.0) printf 'dev.runba.package\n' ;;
		UTExportedTypeDeclarations.0.UTTypeIdentifier) printf 'dev.runba.package\n' ;;
		UTExportedTypeDeclarations.0.UTTypeConformsTo.0) printf 'public.data\n' ;;
		UTExportedTypeDeclarations.0.UTTypeConformsTo.1) printf 'public.archive\n' ;;
		*) exit 1 ;;
	esac
	exit 0
fi
exit 0
SHIM
cat > "$SHIMS/codesign" <<'SHIM'
#!/usr/bin/env bash
for arg in "$@"; do
	if [ "$arg" = "-dv" ]; then
		printf 'Authority=Developer ID Application: Fake Test (TEAM123456)\n'
		printf 'TeamIdentifier=TEAM123456\n'
		printf 'CodeDirectory v=20500 flags=0x10000(runtime) hashes=1+3 location=embedded\n'
		exit 0
	fi
done
exit 0
SHIM
cat > "$SHIMS/ditto" <<'SHIM'
#!/usr/bin/env bash
zip_mode=0
for arg in "$@"; do
	if [ "$arg" = "-c" ]; then zip_mode=1; fi
done
if [ "$zip_mode" = "1" ]; then
	out=""
	for arg in "$@"; do out=$arg; done
	printf 'fake-notary-zip\n' > "$out"
	exit 0
fi
prev=""
last=""
for arg in "$@"; do
	prev=$last
	last=$arg
done
cp -R "$prev" "$last"
SHIM
cat > "$SHIMS/sips" <<'SHIM'
#!/usr/bin/env bash
if [ "${1:-}" = "-g" ]; then
	path=""
	for arg in "$@"; do path=$arg; done
	base=${path##*/}
	size=$(printf '%s' "$base" | sed -n 's/^runba-\([0-9][0-9]*\)\.png$/\1/p')
	if [ -z "$size" ]; then
		printf 'fake sips unknown icon: %s\n' "$path" >&2
		exit 1
	fi
	width=$size
	if [ -n "${FAKE_SIPS_WRONG_DIM:-}" ] && [ "$size" = "512" ]; then
		width=511
	fi
	printf '%s\n' "$path"
	printf '  pixelWidth: %s\n' "$width"
	printf '  pixelHeight: %s\n' "$size"
	exit 0
fi
if [ "${1:-}" = "-z" ]; then
	if [ "$#" -lt 6 ] || [ "${5:-}" != "--out" ]; then
		printf 'fake sips unexpected args\n' >&2
		exit 1
	fi
	cp "$4" "$6"
	exit 0
fi
printf 'fake sips unsupported args\n' >&2
exit 1
SHIM
cat > "$SHIMS/iconutil" <<'SHIM'
#!/usr/bin/env bash
out=""
prev=""
for arg in "$@"; do
	if [ "$prev" = "-o" ]; then out=$arg; fi
	if [ "$arg" = "-o" ]; then prev="-o"; else prev=""; fi
done
if [ -z "$out" ]; then
	printf 'fake iconutil missing -o\n' >&2
	exit 1
fi
if [ -n "${FAKE_ICONUTIL_BAD:-}" ]; then
	printf 'bad!' > "$out"
	exit 0
fi
printf 'icns' > "$out"
printf 'fake-icns-payload\n' >> "$out"
if [ -n "${FAKE_ICONUTIL_EXTRA:-}" ]; then
	printf 'unexpected\n' > "$(dirname "$out")/unexpected.txt"
fi
exit 0
SHIM
cat > "$SHIMS/mv" <<'SHIM'
#!/usr/bin/env bash
prev=""
last=""
for arg in "$@"; do
	prev=$last
	last=$arg
done
real_mv=""
if [ -x /usr/bin/mv ]; then
	real_mv=/usr/bin/mv
elif [ -x /bin/mv ]; then
	real_mv=/bin/mv
else
	printf 'real mv unavailable\n' >&2
	exit 127
fi
if [ -n "${FAKE_MV_FAIL_BASENAME:-}" ] && [ "$(basename "$last")" = "$FAKE_MV_FAIL_BASENAME" ] && [ "$(dirname "$last")" = "${FAKE_MV_OUT_DIR:-}" ]; then
	if [ -n "${FAKE_MV_MARKER:-}" ] && [ ! -e "$FAKE_MV_MARKER" ]; then
		: > "$FAKE_MV_MARKER"
		printf 'fake mv failure\n' >&2
		exit 1
	fi
fi
first_signal=0
if [ -n "${FAKE_MV_SIGNAL:-}" ] && [ -n "${FAKE_MV_SIGNAL_MARKER:-}" ] && [ ! -e "$FAKE_MV_SIGNAL_MARKER" ] && [ "$(basename "$last")" = "${FAKE_MV_SIGNAL_BASENAME:-}" ]; then
	phase_match=0
	case "${FAKE_MV_SIGNAL_PHASE:-}" in
		backup)
			if [ "$(basename "$(dirname "$last")")" = "previous" ]; then phase_match=1; fi
			;;
		install)
			if [ "$(dirname "$last")" = "${FAKE_MV_OUT_DIR:-}" ]; then
				case "$(basename "$(dirname "$prev")")" in .runba-package.*) phase_match=1 ;; esac
			fi
			;;
	esac
	if [ "$phase_match" = "1" ]; then first_signal=1; fi
fi
if ! "$real_mv" "$@"; then
	exit $?
fi
if [ "$first_signal" = "1" ]; then
	: > "$FAKE_MV_SIGNAL_MARKER"
	kill "-${FAKE_MV_SIGNAL}" "$PPID" 2>/dev/null || true
	exit 0
fi
if [ -n "${FAKE_MV_SECOND_SIGNAL:-}" ] && [ -n "${FAKE_MV_SECOND_SIGNAL_MARKER:-}" ] && [ ! -e "$FAKE_MV_SECOND_SIGNAL_MARKER" ] && [ "$(basename "$(dirname "$prev")")" = "previous" ] && [ "$(dirname "$last")" = "${FAKE_MV_OUT_DIR:-}" ]; then
	: > "$FAKE_MV_SECOND_SIGNAL_MARKER"
	kill "-${FAKE_MV_SECOND_SIGNAL}" "$PPID" 2>/dev/null || true
fi
exit 0
SHIM
cat > "$SHIMS/hdiutil" <<'SHIM'
#!/usr/bin/env bash
if [ "${1:-}" = "create" ]; then
	out=""
	for arg in "$@"; do out=$arg; done
	printf 'fake-dmg\n' > "$out"
	exit 0
fi
if [ "${1:-}" = "verify" ] && [ -n "${FAKE_HDIUTIL_VERIFY_FAIL:-}" ]; then
	printf 'fake hdiutil verify failure\n' >&2
	exit 1
fi
exit 0
SHIM
cat > "$SHIMS/xcrun" <<'SHIM'
#!/usr/bin/env bash
if [ "${1:-}" = "notarytool" ] && [ "${2:-}" = "submit" ]; then
	if [ -n "${FAKE_NOTARY_FAIL:-}" ]; then
		printf 'fake notary submission failure\n' >&2
		exit 1
	fi
	printf '{"status":"%s","id":"fake-submission","message":"fake only"}\n' "${FAKE_NOTARY_STATUS:-Accepted}"
	exit 0
fi
exit 0
SHIM
cat > "$SHIMS/spctl" <<'SHIM'
#!/usr/bin/env bash
if [ -n "${FAKE_SPCTL_FAIL:-}" ]; then
	printf 'rejected\nsource=Unnotarized\n' >&2
	exit 3
fi
printf 'accepted\nsource=Notarized Developer ID\n'
exit 0
SHIM
chmod 0755 "$SHIMS"/*

# 6. 桩环境负测：错架构、通用二进制、非系统动态依赖、公证 Invalid 与工具失败都不得产出正式文件。
check_failure "桩环境：arm64 任务拒绝 x86_64 sidecar 架构" 1 "架构不匹配" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_LIPO_BAD_NAME=runba-script-worker FAKE_LIPO_BAD_ARCH=x86_64 \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-arch" 0.1.0 arm64
assert_out_clean "$WORK/out-stub-arch" "错架构不创建输出目录"

check_failure "桩环境：拒绝通用二进制冒充单架构" 1 "架构不匹配" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH="arm64 x86_64" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-fat" 0.1.0 arm64
assert_out_clean "$WORK/out-stub-fat" "通用二进制不创建输出目录"

check_failure "桩环境：拒绝 Homebrew 动态依赖" 1 "拒绝非系统动态依赖" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_OTOOL_BAD_DEP=/opt/homebrew/lib/libquickjs.dylib \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-dep" 0.1.0 arm64
assert_out_clean "$WORK/out-stub-dep" "坏依赖失败后清理暂存且不提升产物"

check_failure "桩环境：拒绝 @rpath 动态依赖" 1 "拒绝非系统动态依赖" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_OTOOL_BAD_DEP=@rpath/libmissing.dylib \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-rpath" 0.1.0 arm64
assert_out_clean "$WORK/out-stub-rpath" "@rpath 失败后清理暂存"

OUT_NOTARY="$WORK/out-stub-notary"
mkdir -p "$OUT_NOTARY"
printf 'old-sentinel\n' > "$OUT_NOTARY/Runba-0.1.0-macos-arm64.dmg"
check_failure "桩环境：公证 status=Invalid 必须失败" 1 "公证未通过" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_NOTARY_STATUS="Invalid" \
	RUNBA_MACOS_RELEASE=1 RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	RUNBA_MACOS_NOTARY_PROFILE="fake-profile" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_NOTARY" 0.1.0 arm64
if [ "$(cat "$OUT_NOTARY/Runba-0.1.0-macos-arm64.dmg")" = "old-sentinel" ] && [ "$(find "$OUT_NOTARY" ! -path "$OUT_NOTARY" -print | wc -l | tr -d '[:space:]')" = "1" ]; then
	record_pass "公证失败不覆盖旧文件且不留下校验/清单/暂存目录"
else
	CASE_OUT=""
	CASE_ERR=""
	record_fail "公证失败后输出目录被改写或留下残留"
fi

check_failure "桩环境：公证命令非零退出必须失败" 1 "公证提交失败" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_NOTARY_FAIL=1 \
	RUNBA_MACOS_RELEASE=1 RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM456789)" \
	RUNBA_MACOS_NOTARY_PROFILE="fake-profile" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-notary-fail" 0.1.0 arm64
assert_out_clean "$WORK/out-stub-notary-fail" "公证失败后清理暂存"

check_failure "桩环境：Gatekeeper spctl 拒绝必须失败且不产出正式文件" 1 "Gatekeeper 拒绝 Runba.app" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_SPCTL_FAIL=1 \
	RUNBA_MACOS_RELEASE=1 RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM789012)" \
	RUNBA_MACOS_NOTARY_PROFILE="fake-profile" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-spctl" 0.1.0 arm64
assert_out_clean "$WORK/out-stub-spctl" "Gatekeeper 拒绝后清理暂存且不提升产物"

# 7. 图标派生与资源严格检查（仍为隔离桩工具，不代表真实 iconutil/sips 结果）。
check_failure "桩环境：图标源像素尺寸不符被拒绝" 1 "图标源尺寸不符" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_SIPS_WRONG_DIM=1 \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-icon-dim" 0.1.0 arm64
assert_out_clean "$WORK/out-icon-dim" "图标尺寸不符不创建输出目录"

check_failure "桩环境：AppIcon.icns 文件头异常被拒绝" 1 "AppIcon.icns 文件头无效" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_ICONUTIL_BAD=1 \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-icon-bad" 0.1.0 arm64
assert_out_clean "$WORK/out-icon-bad" "坏 icns 失败后清理暂存"

check_failure "桩环境：Resources 额外文件被拒绝" 1 "应用包文件集合不符合最小布局" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_ICONUTIL_EXTRA=1 \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-icon-extra" 0.1.0 arm64
assert_out_clean "$WORK/out-icon-extra" "Resources 额外文件失败后清理暂存"

# 8. 成组发布：成功替换旧三件套并保留无关文件；每次产物均为桩文件，不是真实 DMG。
OUT_PUBLISH="$WORK/out-publish"
mkdir -p "$OUT_PUBLISH/sub"
printf 'old-dmg\n' > "$OUT_PUBLISH/$DMG_NAME"
printf 'old-sha\n' > "$OUT_PUBLISH/$SHA_NAME"
printf 'old-manifest\n' > "$OUT_PUBLISH/$MANIFEST_NAME"
printf 'keep-root\n' > "$OUT_PUBLISH/keep.txt"
printf 'keep-sub\n' > "$OUT_PUBLISH/sub/keep2.txt"
if run_success "桩环境：成组发布成功" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_PUBLISH" 0.1.0 arm64; then
	pub_ok=1
	if [ "$(cat "$OUT_PUBLISH/$DMG_NAME")" = "fake-dmg" ] && [ "$(cat "$OUT_PUBLISH/keep.txt")" = "keep-root" ] && [ "$(cat "$OUT_PUBLISH/sub/keep2.txt")" = "keep-sub" ]; then :; else pub_ok=0; fi
	if grep -Fq '"mode": "local-test"' "$OUT_PUBLISH/$MANIFEST_NAME" && grep -Fq '"formalRelease": false' "$OUT_PUBLISH/$MANIFEST_NAME"; then :; else pub_ok=0; fi
	if (cd "$OUT_PUBLISH" && if command -v shasum >/dev/null 2>&1; then shasum -a 256 -c "$SHA_NAME" >/dev/null; else sha256sum -c "$SHA_NAME" >/dev/null; fi); then :; else pub_ok=0; fi
	entries=$(ls -A "$OUT_PUBLISH" | LC_ALL=C sort | tr '\n' ' ')
	expected_entries=$(printf '%s\n' "$DMG_NAME" "$MANIFEST_NAME" "$SHA_NAME" keep.txt sub | LC_ALL=C sort | tr '\n' ' ')
	if [ "$entries" = "$expected_entries" ]; then :; else pub_ok=0; fi
	if [ "$pub_ok" = "1" ]; then
		record_pass "桩环境：成组替换三件产物并保留无关文件/目录"
	else
		record_fail "桩环境：成组发布后内容、校验或无关文件不符合预期"
	fi
fi

# 9. 注入发布中途失败：旧三件套逐字节恢复，无关文件保持，暂存清理；仅为桩测试。
make_old_out() {
	dir=$1
	mkdir -p "$dir/notes"
	printf 'old-dmg-content\n' > "$dir/$DMG_NAME"
	printf 'old-sha-content\n' > "$dir/$SHA_NAME"
	printf 'old-manifest-content\n' > "$dir/$MANIFEST_NAME"
	printf 'unrelated-root\n' > "$dir/keep.txt"
	printf 'unrelated-note\n' > "$dir/notes/keep2.txt"
}

OUT_RB_SHA="$WORK/out-rollback-sha"
make_old_out "$OUT_RB_SHA"
SNAP_RB_SHA=$(dir_snapshot "$OUT_RB_SHA")
check_failure "桩环境：发布到校验文件时注入失败并恢复旧版" 1 "写入最终产物失败" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_MV_FAIL_BASENAME="$SHA_NAME" \
	FAKE_MV_OUT_DIR="$OUT_RB_SHA" FAKE_MV_MARKER="$WORK/mv-rb-sha.marker" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_RB_SHA" 0.1.0 arm64
if grep -Fq "已恢复旧版产物组" "$WORK/stderr-$CASE_NO"; then
	record_pass "中途失败输出回滚完成日志"
else
	CASE_OUT=""
	CASE_ERR=""
	record_fail "中途失败缺少回滚完成日志"
fi
assert_snapshot_equal "$OUT_RB_SHA" "$SNAP_RB_SHA" "校验文件注入失败后旧版与无关文件完全恢复"

OUT_RB_MANIFEST="$WORK/out-rollback-manifest"
make_old_out "$OUT_RB_MANIFEST"
SNAP_RB_MANIFEST=$(dir_snapshot "$OUT_RB_MANIFEST")
check_failure "桩环境：发布到清单时注入失败并恢复旧版" 1 "写入最终产物失败" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_MV_FAIL_BASENAME="$MANIFEST_NAME" \
	FAKE_MV_OUT_DIR="$OUT_RB_MANIFEST" FAKE_MV_MARKER="$WORK/mv-rb-manifest.marker" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_RB_MANIFEST" 0.1.0 arm64
assert_snapshot_equal "$OUT_RB_MANIFEST" "$SNAP_RB_MANIFEST" "清单注入失败后旧版与无关文件完全恢复"

OUT_RB_NEW="$WORK/out-rollback-new"
mkdir -p "$OUT_RB_NEW"
printf 'unrelated-only\n' > "$OUT_RB_NEW/keep.txt"
SNAP_RB_NEW=$(dir_snapshot "$OUT_RB_NEW")
check_failure "桩环境：无旧产物时注入失败清理半成品" 1 "写入最终产物失败" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_MV_FAIL_BASENAME="$SHA_NAME" \
	FAKE_MV_OUT_DIR="$OUT_RB_NEW" FAKE_MV_MARKER="$WORK/mv-rb-new.marker" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_RB_NEW" 0.1.0 arm64
assert_snapshot_equal "$OUT_RB_NEW" "$SNAP_RB_NEW" "无旧版回滚清除已提升半成品并保留无关文件"

# 9b. 信号时序窗口：在备份 mv 已完成后、内存记账前注入 TERM；不依赖列表也须恢复旧版。
OUT_SIG_BACKUP="$WORK/out-signal-backup"
make_old_out "$OUT_SIG_BACKUP"
SNAP_SIG_BACKUP=$(dir_snapshot "$OUT_SIG_BACKUP")
check_failure "桩环境：备份 mv 完成瞬间收到 TERM 恢复旧版" 143 "已恢复旧版产物组" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 \
	FAKE_MV_SIGNAL=TERM FAKE_MV_SIGNAL_PHASE=backup FAKE_MV_SIGNAL_BASENAME="$DMG_NAME" \
	FAKE_MV_SIGNAL_MARKER="$WORK/mv-sig-backup.marker" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_SIG_BACKUP" 0.1.0 arm64
assert_snapshot_equal "$OUT_SIG_BACKUP" "$SNAP_SIG_BACKUP" "备份信号窗口恢复旧版与无关文件并清理暂存"

OUT_SIG_INSTALL="$WORK/out-signal-install"
make_old_out "$OUT_SIG_INSTALL"
SNAP_SIG_INSTALL=$(dir_snapshot "$OUT_SIG_INSTALL")
check_failure "桩环境：提升 mv 完成瞬间收到 TERM 恢复旧版" 143 "已恢复旧版产物组" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 \
	FAKE_MV_SIGNAL=TERM FAKE_MV_SIGNAL_PHASE=install FAKE_MV_SIGNAL_BASENAME="$DMG_NAME" \
	FAKE_MV_OUT_DIR="$OUT_SIG_INSTALL" FAKE_MV_SIGNAL_MARKER="$WORK/mv-sig-install.marker" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_SIG_INSTALL" 0.1.0 arm64
assert_snapshot_equal "$OUT_SIG_INSTALL" "$SNAP_SIG_INSTALL" "提升信号窗口移除新文件并恢复旧版与无关文件"

OUT_SIG_RECOVERY="$WORK/out-signal-recovery"
make_old_out "$OUT_SIG_RECOVERY"
SNAP_SIG_RECOVERY=$(dir_snapshot "$OUT_SIG_RECOVERY")
check_failure "桩环境：恢复期间再次收到 TERM 不中断回滚" 143 "已恢复旧版产物组" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 \
	FAKE_MV_SIGNAL=TERM FAKE_MV_SIGNAL_PHASE=backup FAKE_MV_SIGNAL_BASENAME="$DMG_NAME" \
	FAKE_MV_SIGNAL_MARKER="$WORK/mv-sig-recovery.marker" \
	FAKE_MV_SECOND_SIGNAL=TERM FAKE_MV_SECOND_SIGNAL_MARKER="$WORK/mv-sig-recovery-second.marker" \
	FAKE_MV_OUT_DIR="$OUT_SIG_RECOVERY" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_SIG_RECOVERY" 0.1.0 arm64
assert_snapshot_equal "$OUT_SIG_RECOVERY" "$SNAP_SIG_RECOVERY" "恢复期二次信号未打断回滚且旧版与无关文件完整"
if [ -e "$WORK/mv-sig-recovery-second.marker" ]; then
	record_pass "恢复期二次 TERM 已实际注入"
else
	CASE_OUT=""
	CASE_ERR=""
	record_fail "恢复期二次 TERM 未注入"
fi

# 10. 只读图标源在整个测试与打包脚本执行后保持原字节不变。
ICON_HASH_AFTER=""
for size in 16 32 48 64 128 256 512; do
	icon_path="$ICON_SOURCE_DIR/runba-$size.png"
	ICON_HASH_AFTER="$ICON_HASH_AFTER $(file_sha "$icon_path")"
done
if [ "$ICON_HASH_BEFORE" = "$ICON_HASH_AFTER" ]; then
	record_pass "packaging/linux/icons 图标源只读未改写"
else
	CASE_OUT=""
	CASE_ERR=""
	record_fail "图标源被改写"
fi

printf '\n[p24m-tests] 通过 %s 项，失败 %s 项\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
	exit 1
fi
exit 0
