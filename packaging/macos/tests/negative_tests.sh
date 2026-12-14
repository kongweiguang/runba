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
trap cleanup EXIT INT TERM HUP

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

BIN_OK="$WORK/bin-ok"
make_fixture_bin "$BIN_OK"

# 1. 参数数量/路径/版本/架构契约错误均返回 2，且不创建 OutDir。
check_failure "无参数返回用法错误" 2 "需要 4 个参数" bash "$PACKAGE_SH"
check_failure "3 个参数返回用法错误" 2 "需要 4 个参数" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-c2" 1.0.0
check_failure "5 个参数返回用法错误" 2 "需要 4 个参数" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-c2" 1.0.0 arm64 extra
assert_out_clean "$WORK/out-c2" "参数错误不创建输出目录"

check_failure "相对 BinDir 被拒绝" 2 "BinDir 必须是绝对路径" bash "$PACKAGE_SH" "relative/bin" "$WORK/out-c3" 1.0.0 arm64
check_failure "相对 OutDir 被拒绝" 2 "OutDir 必须是绝对路径" bash "$PACKAGE_SH" "$BIN_OK" "relative/out" 1.0.0 arm64
check_failure "根目录 OutDir 被拒绝" 2 "OutDir 不能是根目录" bash "$PACKAGE_SH" "$BIN_OK" "/" 1.0.0 arm64
assert_out_clean "$WORK/out-c3" "路径错误不创建输出目录"

check_failure "版本 1.0 被拒绝" 2 "版本必须是纯数字 X.Y.Z" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-ver1" 1.0 arm64
check_failure "带后缀版本被拒绝" 2 "版本必须是纯数字 X.Y.Z" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-ver2" 1.0.0-rc1 arm64
check_failure "v 前缀版本被拒绝" 2 "版本必须是纯数字 X.Y.Z" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-ver3" v1.0.0 arm64
assert_out_clean "$WORK/out-ver1" "版本错误不创建输出目录"

check_failure "amd64 架构名被拒绝" 2 "架构只接受 arm64 或 x64" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-arch1" 1.0.0 amd64
check_failure "x86_64 接口名被拒绝" 2 "架构只接受 arm64 或 x64" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-arch2" 1.0.0 x86_64
check_failure "arm64e 架构名被拒绝" 2 "架构只接受 arm64 或 x64" bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-arch3" 1.0.0 arm64e
assert_out_clean "$WORK/out-arch1" "架构错误不创建输出目录"

# 2. 输入目录/二进制缺失、符号链接、不可执行均在 macOS 检查之前失败。
check_failure "缺少 BinDir 被拒绝" 1 "BinDir 不存在或不是目录" bash "$PACKAGE_SH" "$WORK/no-such-bin" "$WORK/out-nobin" 1.0.0 arm64
assert_out_clean "$WORK/out-nobin" "缺少 BinDir 不创建输出目录"

BIN_MISSING="$WORK/bin-missing"
make_fixture_bin "$BIN_MISSING"
rm -f "$BIN_MISSING/runba-script-worker"
check_failure "缺少 runba-script-worker 被拒绝" 1 "缺少 Release 二进制" bash "$PACKAGE_SH" "$BIN_MISSING" "$WORK/out-missing" 1.0.0 arm64
assert_out_clean "$WORK/out-missing" "缺少二进制不创建输出目录"

BIN_SYMLINK="$WORK/bin-symlink"
make_fixture_bin "$BIN_SYMLINK"
rm -f "$BIN_SYMLINK/runba"
ln -s "$BIN_OK/runba" "$BIN_SYMLINK/runba"
check_failure "符号链接二进制被拒绝" 1 "输入二进制不能是符号链接" bash "$PACKAGE_SH" "$BIN_SYMLINK" "$WORK/out-link" 1.0.0 arm64
assert_out_clean "$WORK/out-link" "符号链接不创建输出目录"

BIN_NOEXEC="$WORK/bin-noexec"
make_fixture_bin "$BIN_NOEXEC"
chmod 0644 "$BIN_NOEXEC/runba-plugin-host"
check_failure "不可执行二进制被拒绝" 1 "输入二进制不可执行" bash "$PACKAGE_SH" "$BIN_NOEXEC" "$WORK/out-noexec" 1.0.0 arm64
assert_out_clean "$WORK/out-noexec" "不可执行二进制不创建输出目录"

# 3. 正式发行门禁配置不完整时统一 exit 2，绝不因为无密钥而降级为 local-test。
check_failure "仅 RUNBA_MACOS_RELEASE=1 被拒绝" 2 "缺少 RUNBA_MACOS_SIGN_IDENTITY" \
	env RUNBA_MACOS_RELEASE=1 bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal1" 1.0.0 arm64
check_failure "Apple Development 身份被拒绝" 2 "必须包含 Developer ID Application" \
	env RUNBA_MACOS_SIGN_IDENTITY="Apple Development: Test (TEAM123456)" RUNBA_MACOS_NOTARY_PROFILE="fake-profile" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal2" 1.0.0 arm64
check_failure "有 Developer ID 身份但缺公证凭据被拒绝" 2 "缺少公证凭据" \
	env RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal3" 1.0.0 arm64
check_failure "有公证 profile 但缺签名身份被拒绝" 2 "缺少 RUNBA_MACOS_SIGN_IDENTITY" \
	env RUNBA_MACOS_NOTARY_PROFILE="fake-profile" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal4" 1.0.0 arm64
check_failure "公证 API 凭据缺少 issuer 被拒绝" 2 "RUNBA_MACOS_NOTARY_ISSUER_ID" \
	env RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	RUNBA_MACOS_NOTARY_KEY_PATH="$WORK/not-read.p8" RUNBA_MACOS_NOTARY_KEY_ID="FAKEKEYID" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal5" 1.0.0 arm64
if [ -e "$WORK/not-read.p8" ]; then
	record_fail "缺失 API 密钥文件不应被创建或读取"
else
	record_pass "缺失 API 密钥文件未被创建或读取"
fi
check_failure "公证 profile 与 API 密钥混用被拒绝" 2 "只能二选一" \
	env RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	RUNBA_MACOS_NOTARY_PROFILE="fake-profile" RUNBA_MACOS_NOTARY_KEY_PATH="$WORK/not-read.p8" \
	RUNBA_MACOS_NOTARY_KEY_ID="FAKEKEYID" RUNBA_MACOS_NOTARY_ISSUER_ID="FAKEISSUER" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal6" 1.0.0 arm64
check_failure "相对 entitlements 路径被拒绝" 2 "RUNBA_MACOS_ENTITLEMENTS 必须是绝对路径" \
	env RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	RUNBA_MACOS_NOTARY_PROFILE="fake-profile" RUNBA_MACOS_ENTITLEMENTS="relative.plist" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-formal7" 1.0.0 arm64
assert_out_clean "$WORK/out-formal1" "正式配置错误不创建输出目录"

# 4. 非 macOS 宿主（当前 Windows/WSL）必须拒绝生成伪 DMG，且不创建 OutDir。
HOST_OS=$(uname -s 2>/dev/null || printf 'unknown')
if [ "$HOST_OS" != "Darwin" ]; then
	check_failure "非 Darwin 宿主拒绝打包" 1 "必须在 Darwin 实机构建" \
		bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-nondarwin" 1.0.0 arm64
	assert_out_clean "$WORK/out-nondarwin" "非 Darwin 不创建输出目录"
else
	check_failure "真实 Darwin 对占位二进制拒绝 lipo" 1 "无法读取 Mach-O 架构" \
		bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-fakebin" 1.0.0 arm64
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
		CFBundleIdentifier) printf 'dev.runba.app\n' ;;
		CFBundleShortVersionString|CFBundleVersion) printf '%s\n' "${FAKE_PLIST_VERSION:-1.0.0}" ;;
		LSMinimumSystemVersion) printf '11.0\n' ;;
		LSUIElement|NSHighResolutionCapable) printf 'true\n' ;;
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
out=""
for arg in "$@"; do out=$arg; done
printf 'fake-notary-zip\n' > "$out"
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
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-arch" 1.0.0 arm64
assert_out_clean "$WORK/out-stub-arch" "错架构不创建输出目录"

check_failure "桩环境：拒绝通用二进制冒充单架构" 1 "架构不匹配" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH="arm64 x86_64" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-fat" 1.0.0 arm64
assert_out_clean "$WORK/out-stub-fat" "通用二进制不创建输出目录"

check_failure "桩环境：拒绝 Homebrew 动态依赖" 1 "拒绝非系统动态依赖" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_OTOOL_BAD_DEP=/opt/homebrew/lib/libquickjs.dylib \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-dep" 1.0.0 arm64
assert_out_clean "$WORK/out-stub-dep" "坏依赖失败后清理暂存且不提升产物"

check_failure "桩环境：拒绝 @rpath 动态依赖" 1 "拒绝非系统动态依赖" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_OTOOL_BAD_DEP=@rpath/libmissing.dylib \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-rpath" 1.0.0 arm64
assert_out_clean "$WORK/out-stub-rpath" "@rpath 失败后清理暂存"

OUT_NOTARY="$WORK/out-stub-notary"
mkdir -p "$OUT_NOTARY"
printf 'old-sentinel\n' > "$OUT_NOTARY/Runba-1.0.0-macos-arm64.dmg"
check_failure "桩环境：公证 status=Invalid 必须失败" 1 "公证未通过" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_NOTARY_STATUS="Invalid" \
	RUNBA_MACOS_RELEASE=1 RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM123456)" \
	RUNBA_MACOS_NOTARY_PROFILE="fake-profile" \
	bash "$PACKAGE_SH" "$BIN_OK" "$OUT_NOTARY" 1.0.0 arm64
if [ "$(cat "$OUT_NOTARY/Runba-1.0.0-macos-arm64.dmg")" = "old-sentinel" ] && [ "$(find "$OUT_NOTARY" ! -path "$OUT_NOTARY" -print | wc -l | tr -d '[:space:]')" = "1" ]; then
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
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-notary-fail" 1.0.0 arm64
assert_out_clean "$WORK/out-stub-notary-fail" "公证失败后清理暂存"

check_failure "桩环境：Gatekeeper spctl 拒绝必须失败且不产出正式文件" 1 "Gatekeeper 拒绝 Runba.app" \
	env PATH="$SHIMS:$PATH" FAKE_LIPO_ARCH=arm64 FAKE_SPCTL_FAIL=1 \
	RUNBA_MACOS_RELEASE=1 RUNBA_MACOS_SIGN_IDENTITY="Developer ID Application: Fake Test (TEAM789012)" \
	RUNBA_MACOS_NOTARY_PROFILE="fake-profile" \
	bash "$PACKAGE_SH" "$BIN_OK" "$WORK/out-stub-spctl" 1.0.0 arm64
assert_out_clean "$WORK/out-stub-spctl" "Gatekeeper 拒绝后清理暂存且不提升产物"

printf '\n[p24m-tests] 通过 %s 项，失败 %s 项\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
	exit 1
fi
exit 0
