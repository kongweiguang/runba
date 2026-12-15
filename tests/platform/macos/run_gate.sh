#!/bin/bash
# @author kongweiguang
#
# Runba P23m macOS 隔离门禁脚本。
#
# 设计原因与约束：
# - 当前开发机是 Windows，macOS 目标只能在真实 macOS 上重跑；本脚本把“静态/依赖/编译测试”
#   与“真实 Aqua 会话下的隐藏进程启动、IPC、托盘/热键释放”分开，避免把前者的结果当成
#   macOS 实机交互通过。
# - 所有运行数据固定写入 mktemp 临时目录，宿主强制使用唯一 profile、隔离快捷键与
#   --isolated-root（StorageEnvironment::Test），不读写正式 Runba 配置/数据目录；不安装
#   SDK、不提权、不调用系统跟踪，也不触碰其他项目或已有 target/soak 常驻目录。
# - Cargo 默认使用临时 CARGO_TARGET_DIR，避免与并行任务共享仓库 target；若调用方显式
#   提供 CARGO_TARGET_DIR 则沿用，便于复用已有缓存。
# - 仅依赖 macOS 自带 bash 3.2、Rust 1.100.0 与已安装的 Xcode Command Line Tools；
#   缺工具时只报错说明，不自动安装任何组件。

set -u
set -o pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../../.." && pwd)
MODE=""
OFFLINE_FLAG=0
BIN_PATH=""
SHORTCUT="Ctrl+Alt+Shift+F12"
KEEP=0
ALLOW_REAL_UI=0
FAILURES=0
CHECKS=0
WORK=""
BIN=""
HOST_PID=""
PROFILE=""
ISOLATED=""
CLEANED=0
CARGO_FLAGS=(--locked)

# 输出脚本用法；模式必须显式指定，避免误在真实桌面启动可见窗口。
usage() {
    cat <<'USAGE'
用法: tests/platform/macos/run_gate.sh <static|host|interactive|all> [选项]

模式:
  static       静态门禁：工具链/目标依赖树/源码断言/fmt/clippy/workspace 测试/--smoke。
               不启动任何窗口、托盘或全局热键，不触碰正式用户数据。
  host         实机隔离门禁：使用已有 Release 二进制，在唯一临时隔离根与唯一 profile 下
               后台启动（--hidden），通过 IPC 完成显示/隐藏/退出并核对日志与清理。
               必须在已登录的 macOS Aqua 图形会话中运行（会真实创建菜单栏状态项并
               注册测试用 Carbon 热键，退出时必须释放）。
  interactive  实机人工检查：先启动隔离的可见实例与临时 P23 Probe.app 夹具，打印验收
               清单后等待人工确认，再通过 IPC 退出并清理。必须同时传 --allow-real-ui。
  all          依次执行 static 与 host（不包含 interactive）。

选项:
  --bin <path>         host/interactive 使用的 runba 二进制；默认 target/release/runba
  --shortcut <组合键>  实机测试热键；默认 Ctrl+Alt+Shift+F12（须至少一个修饰键与单主键）
  --offline            给 Cargo 增加 --offline（依赖已在本机缓存时使用）
  --keep               保留本次临时目录与日志，便于主控核对证据；默认退出时清理
  --allow-real-ui      允许 interactive 模式启动真实可见窗口
  -h, --help           显示本帮助

退出码: 0 全部通过；1 有检查失败；2 参数或环境前置错误。
USAGE
}

# 统一错误退出；只用于参数/环境前置错误，不用于绕过检查结果统计。
die() {
    printf '[ERROR] %s\n' "$*" >&2
    exit 2
}

# 输出阶段分隔，便于在日志中区分静态、实机和人工步骤。
say() {
    printf '\n== %s ==\n' "$*"
}

# 记录单条检查开始并统计总数。
begin_check() {
    CHECKS=$((CHECKS + 1))
    printf '[check] %s\n' "$1"
}

# 记录通过并输出退出码 0 的简化结论。
pass_check() {
    printf '[PASS]  %s\n' "$1"
}

# 记录失败并累加失败计数；调用方继续执行后续独立检查以便一次看全缺口。
fail_check() {
    FAILURES=$((FAILURES + 1))
    printf '[FAIL]  %s\n' "$1"
}

# 通用命令检查：保留完整输出到终端，同时把命令与退出码写入临时日志目录。
run_check() {
    label=$1
    shift
    begin_check "$label"
    printf '        $ %s\n' "$*"
    "$@"
    rc=$?
    if [ "$rc" -eq 0 ]; then
        pass_check "$label"
    else
        fail_check "$label（退出码 $rc）"
    fi
    return 0
}

# 断言日志包含固定文本；用 -F 避免中文或特殊字符被当成正则。
assert_file_contains() {
    file=$1
    needle=$2
    label=$3
    begin_check "$label"
    if [ -f "$file" ] && grep -Fq -- "$needle" "$file"; then
        pass_check "$label"
    else
        fail_check "$label（未在 $file 找到：$needle）"
    fi
}

# 断言日志不包含固定文本，用于确认不会把已知缺口静默伪装成成功。
assert_file_not_contains() {
    file=$1
    needle=$2
    label=$3
    begin_check "$label"
    if [ -f "$file" ] && ! grep -Fq -- "$needle" "$file"; then
        pass_check "$label"
    else
        fail_check "$label（$file 仍包含：$needle）"
    fi
}

# 声明前置命令；缺失时记录失败而不是尝试安装。
require_cmd() {
    name=$1
    begin_check "命令存在：$name"
    if command -v "$name" >/dev/null 2>&1; then
        pass_check "命令存在：$name"
        return 0
    fi
    fail_check "缺少命令：$name（脚本不会自动安装）"
    return 1
}

# 检查 macOS 主机、工具链与编译依赖；明确拒绝非 Darwin 环境，防止在错误平台误读结果。
preflight_macos() {
    say "环境预检"
    begin_check "运行平台为 macOS（Darwin）"
    os_name=$(uname -s 2>/dev/null || true)
    if [ "$os_name" = "Darwin" ]; then
        pass_check "运行平台为 macOS（Darwin）"
    else
        fail_check "当前系统为 ${os_name:-unknown}，本脚本仅用于真实 macOS"
        return 1
    fi

    printf '[info] macOS: %s\n' "$(sw_vers -productVersion 2>/dev/null || echo unknown)"
    printf '[info] 内核: %s\n' "$(uname -r 2>/dev/null || echo unknown)"
    printf '[info] 架构: %s\n' "$(uname -m 2>/dev/null || echo unknown)"

    require_cmd rustc || true
    require_cmd cargo || true
    if command -v rustc >/dev/null 2>&1; then
        rustc_version=$(rustc --version 2>&1 || true)
        printf '[info] %s\n' "$rustc_version"
        begin_check "Rust 工具链为项目锁定的 1.100.0"
        case "$rustc_version" in
            *1.100.0*) pass_check "Rust 工具链为项目锁定的 1.100.0" ;;
            *) fail_check "rustc 不是 1.100.0：$rustc_version" ;;
        esac
    fi
    if command -v cargo >/dev/null 2>&1; then
        printf '[info] %s\n' "$(cargo --version 2>&1 || true)"
    fi

    begin_check "Xcode Command Line Tools 已安装"
    dev_dir=""
    if command -v xcode-select >/dev/null 2>&1; then
        dev_dir=$(xcode-select -p 2>/dev/null || true)
    fi
    if [ -n "$dev_dir" ] && [ -x "$dev_dir/usr/bin/clang" ]; then
        printf '[info] Command Line Tools: %s\n' "$dev_dir"
        pass_check "Xcode Command Line Tools 已安装"
    else
        fail_check "未找到 Xcode Command Line Tools/clang（需要预先安装；脚本不会触发安装）"
    fi
    return 0
}

# 唯一化 cargo tree 输出并去掉重复引用标记 (*)，每个包版本只保留一行便于精确核对。
normalize_tree() {
    input=$1
    output=$2
    awk '{ sub(/ \(\*\)$/, ""); print }' "$input" | LC_ALL=C sort -u > "$output"
}

# 断言目标依赖树中某个包前缀只对应一个精确版本，防止混入第二套 GPUI 或旧版运行时。
assert_unique_package() {
    uniq_file=$1
    package=$2
    expected=$3
    label=$4
    begin_check "$label"
    matches=$(grep -E "^${package} v" "$uniq_file" || true)
    count=$(printf '%s\n' "$matches" | grep -c . || true)
    if [ "$count" = "1" ] && [ "$matches" = "$expected" ]; then
        pass_check "$label"
    else
        fail_check "$label（期望 [$expected]，实际 [$matches]）"
    fi
}

# 断言依赖树包含精确包版本，用于核对 macOS 平台适配依赖确实进入目标树。
assert_tree_contains() {
    uniq_file=$1
    expected=$2
    label=$3
    begin_check "$label"
    if grep -Fqx -- "$expected" "$uniq_file"; then
        pass_check "$label"
    else
        fail_check "$label（依赖树缺少 $expected）"
    fi
}

# 断言依赖树不含仅 Linux/Windows 的适配包，避免目标依赖被错误拉入或条件 cfg 漂移。
assert_tree_absent() {
    uniq_file=$1
    pattern=$2
    label=$3
    begin_check "$label"
    if grep -Eq "$pattern" "$uniq_file"; then
        fail_check "$label（发现了不应出现的目标依赖：$(grep -E "$pattern" "$uniq_file" | tr '\n' ' ')）"
    else
        pass_check "$label"
    fi
}

# 检查指定 macOS 目标的完整依赖树；两种架构分别核对，覆盖 Apple Silicon 与 Intel。
check_target_tree() {
    target=$1
    tree_file="$WORK/tree-$target.txt"
    uniq_file="$WORK/tree-$target.uniq.txt"
    begin_check "解析 macOS 目标依赖树：$target"
    if cargo tree "${CARGO_FLAGS[@]}" --workspace --target "$target" --prefix none >"$tree_file" 2>"$WORK/tree-$target.err"; then
        normalize_tree "$tree_file" "$uniq_file"
        pass_check "解析 macOS 目标依赖树：$target"
    else
        fail_check "解析 macOS 目标依赖树失败：$target（见 $WORK/tree-$target.err）"
        return 0
    fi

    assert_unique_package "$uniq_file" "gpui-kit" "gpui-kit v0.13.0" "$target 仅一套 gpui-kit 0.13.0"
    assert_unique_package "$uniq_file" "gpui-fast" "gpui-fast v0.1.22" "$target 仅一套 gpui-fast 0.1.22"
    assert_unique_package "$uniq_file" "nsh-platform-gpui" "nsh-platform-gpui v0.9.0" "$target 仅一套 nsh-platform-gpui 0.9.0"
    assert_tree_contains "$uniq_file" "tray-icon v0.26.1" "$target 包含 tray-icon 0.26.1"
    assert_tree_contains "$uniq_file" "objc2-app-kit v0.3.2" "$target 包含 objc2-app-kit 0.3.2"
    assert_tree_contains "$uniq_file" "objc2-foundation v0.3.2" "$target 包含 objc2-foundation 0.3.2"
    assert_tree_contains "$uniq_file" "apple-native-keyring-store v1.0.3" "$target 包含 apple-native-keyring-store 1.0.3"
    assert_tree_absent "$uniq_file" '^(x11rb|ksni|ashpd) v' "$target 不包含 Linux 适配包"

    # accesskit_macos 仍携带 objc2 0.5/0.2 系列；记录为已知重复版本供主控评估，不把它冒充通过条件。
    objc2_versions=$(grep -E '^objc2 v|^objc2-app-kit v|^objc2-foundation v' "$uniq_file" | tr '\n' ';' || true)
    printf '[info] %s 的 objc2 系版本：%s\n' "$target" "$objc2_versions"
}

# 静态门禁：离线/在线统一使用锁文件，Cargo 输出放到临时 target，避免共享 target 与长测冲突。
run_static_gate() {
    preflight_macos || return 0
    require_cmd shasum || true

    if [ "$OFFLINE_FLAG" = "1" ]; then
        CARGO_FLAGS+=(--offline)
    fi
    if [ -z "${CARGO_TARGET_DIR:-}" ]; then
        CARGO_TARGET_DIR="$WORK/cargo-target"
        export CARGO_TARGET_DIR
    fi
    printf '[info] CARGO_TARGET_DIR=%s\n' "$CARGO_TARGET_DIR"

    say "Cargo 元数据与双架构目标依赖树"
    begin_check "cargo metadata --locked --no-deps"
    printf '        $ cargo metadata %s --no-deps --format-version 1 > metadata.json\n' "${CARGO_FLAGS[*]}"
    cargo metadata "${CARGO_FLAGS[@]}" --no-deps --format-version 1 >"$WORK/metadata.json" 2>"$WORK/metadata.err"
    meta_rc=$?
    if [ "$meta_rc" -eq 0 ] && [ -s "$WORK/metadata.json" ]; then
        pass_check "cargo metadata --locked --no-deps"
        printf '[info] metadata.json 字节数：%s\n' "$(wc -c < "$WORK/metadata.json" | tr -d ' ')"
    else
        fail_check "cargo metadata --locked --no-deps（退出码 $meta_rc；见 metadata.err）"
    fi
    check_target_tree "aarch64-apple-darwin"
    check_target_tree "x86_64-apple-darwin"

    say "格式化、严格 clippy 与 workspace 测试"
    run_check "cargo fmt --all -- --check" cargo fmt --all -- --check
    run_check "cargo clippy --workspace --all-targets --locked -- -D warnings" \
        cargo clippy "${CARGO_FLAGS[@]}" --workspace --all-targets -- -D warnings
    run_check "cargo test --workspace --locked" cargo test "${CARGO_FLAGS[@]}" --workspace

    say "隔离冒烟（无窗口/无真实系统能力）"
    run_check "构建 runba 调试二进制" cargo build "${CARGO_FLAGS[@]}" -p runba-desktop --bin runba
    smoke_bin="$CARGO_TARGET_DIR/debug/runba"
    if [ ! -x "$smoke_bin" ]; then
        fail_check "找不到冒烟二进制：$smoke_bin"
        return 0
    fi
    run_check "runba --version" "$smoke_bin" --version
    begin_check "runba --smoke"
    "$smoke_bin" --smoke >"$WORK/smoke.json" 2>"$WORK/smoke.err"
    rc=$?
    if [ "$rc" -eq 0 ] && grep -Fq '"status": "ok"' "$WORK/smoke.json" && ! grep -Fq '"passed": false' "$WORK/smoke.json"; then
        pass_check "runba --smoke"
    else
        fail_check "runba --smoke（退出码 $rc；见 $WORK/smoke.err 与 smoke.json）"
    fi
    return 0
}

# 复制待测二进制到临时目录并固定 SHA-256，避免运行中二进制被并行构建覆盖。
prepare_binary() {
    if [ -z "$BIN_PATH" ]; then
        BIN_PATH="$REPO_ROOT/target/release/runba"
    fi
    if [ ! -f "$BIN_PATH" ]; then
        fail_check "待测二进制不存在：$BIN_PATH（请先构建 Release 或传 --bin）"
        return 1
    fi
    if [ ! -x "$BIN_PATH" ]; then
        fail_check "待测二进制不可执行：$BIN_PATH"
        return 1
    fi
    mkdir -p "$WORK/bin"
    BIN="$WORK/bin/runba"
    cp "$BIN_PATH" "$BIN" || {
        fail_check "复制待测二进制失败：$BIN_PATH"
        return 1
    }
    chmod 0755 "$BIN" || true
    begin_check "待测二进制为 Mach-O 且匹配当前架构"
    file_info=$(file "$BIN" 2>/dev/null || true)
    host_arch=$(uname -m 2>/dev/null || echo unknown)
    expected_arch="$host_arch"
    if [ "$host_arch" = "arm64" ]; then
        expected_arch="arm64"
    fi
    printf '[info] 二进制：%s\n' "$file_info"
    if [ "$host_arch" = "arm64" ] || [ "$host_arch" = "x86_64" ]; then
        if printf '%s\n' "$file_info" | grep -Fq "Mach-O" && printf '%s\n' "$file_info" | grep -Fq "$expected_arch"; then
            pass_check "待测二进制为 Mach-O 且匹配当前架构"
        else
            fail_check "待测二进制格式/架构异常：$file_info（期望 Mach-O $expected_arch）"
        fi
    else
        fail_check "无法识别当前 macOS 架构：$host_arch"
    fi
    if command -v shasum >/dev/null 2>&1; then
        printf '[info] 待测二进制 SHA-256：%s\n' "$(shasum -a 256 "$BIN" | awk '{print $1}')"
    fi
    return 0
}

# 检查是否处于 Aqua 图形会话；SSH/无 WindowServer 会话无法验证菜单栏与 Carbon 热键。
require_aqua_session() {
    begin_check "处于 Aqua 图形会话"
    if ! command -v launchctl >/dev/null 2>&1; then
        fail_check "缺少 launchctl，无法确认图形会话"
        return 1
    fi
    manager=$(launchctl managername 2>/dev/null || true)
    printf '[info] launchctl managername=%s\n' "${manager:-unknown}"
    if [ "$manager" = "Aqua" ]; then
        pass_check "处于 Aqua 图形会话"
        return 0
    fi
    fail_check "需要已登录的 Aqua 图形会话（当前：${manager:-unknown}）；请在本机桌面终端运行"
    return 1
}

# 清理本次脚本创建的资源；只操作自己启动的 PID 与 WORK 目录，不枚举或终止其他 Runba 进程。
cleanup() {
    if [ "$CLEANED" = "1" ]; then
        return 0
    fi
    CLEANED=1
    if [ -n "$HOST_PID" ] && kill -0 "$HOST_PID" 2>/dev/null; then
        if [ -n "$BIN" ] && [ -n "$PROFILE" ]; then
            "$BIN" quit --profile "$PROFILE" >/dev/null 2>&1 || true
        fi
        i=0
        while [ "$i" -lt 40 ] && kill -0 "$HOST_PID" 2>/dev/null; do
            sleep 0.25
            i=$((i + 1))
        done
        if kill -0 "$HOST_PID" 2>/dev/null; then
            kill -TERM "$HOST_PID" 2>/dev/null || true
            sleep 0.5
            if kill -0 "$HOST_PID" 2>/dev/null; then
                kill -KILL "$HOST_PID" 2>/dev/null || true
            fi
        fi
        wait "$HOST_PID" 2>/dev/null || true
        HOST_PID=""
    fi
    if [ -n "$WORK" ]; then
        if [ "$KEEP" = "1" ]; then
            printf '[info] 已保留本次临时证据目录：%s\n' "$WORK"
        else
            rm -rf "$WORK"
        fi
    fi
}

# EXIT trap 保留原始退出码；Trap 只清理本次创建的进程和临时目录。
on_exit() {
    exit_code=$?
    trap - EXIT INT TERM
    cleanup
    exit "$exit_code"
}

# 轮询等待后台宿主可受理 IPC；每次失败都检查宿主是否已经提前退出，避免空等。
wait_for_host_ready() {
    ready=0
    attempt=1
    while [ "$attempt" -le 120 ]; do
        if ! kill -0 "$HOST_PID" 2>/dev/null; then
            break
        fi
        if "$BIN" toggle --profile "$PROFILE" >"$WORK/ready-toggle.out" 2>"$WORK/ready-toggle.err"; then
            ready=1
            break
        fi
        sleep 0.25
        attempt=$((attempt + 1))
    done
    printf '%s\n' "$ready"
}

# 发送一次 IPC toggle/quit 并统计失败；用于实机生命周期检查。
run_ipc_expect_ok() {
    label=$1
    shift
    begin_check "$label"
    "$@" >"$WORK/ipc.out" 2>"$WORK/ipc.err"
    rc=$?
    if [ "$rc" -eq 0 ]; then
        pass_check "$label"
    else
        fail_check "$label（退出码 $rc；stderr：$(tr '\n' ' ' < "$WORK/ipc.err" 2>/dev/null | cut -c1-300)）"
    fi
}

# 实机隔离门禁：后台启动保持隐藏，经 IPC 完成显示、隐藏和退出，并核对托盘/热键日志与清理。
run_host_gate() {
    preflight_macos || return 0
    require_cmd file || true
    require_aqua_session || return 0
    prepare_binary || return 0

    if [ -z "$PROFILE" ]; then
        PROFILE="p23m-$(date +%s)-$$"
    fi
    ISOLATED="$WORK/isolated-root"
    mkdir -p "$ISOLATED"
    printf '[info] profile=%s shortcut=%s isolated=%s\n' "$PROFILE" "$SHORTCUT" "$ISOLATED"

    say "实机后台启动与 IPC 生命周期"
    "$BIN" start --hidden --profile "$PROFILE" --shortcut "$SHORTCUT" --isolated-root "$ISOLATED" \
        >"$WORK/host.out" 2>"$WORK/host.err" &
    HOST_PID=$!

    ready=$(wait_for_host_ready)
    if [ "$ready" != "1" ]; then
        fail_check "后台宿主未在 30 秒内就绪或提前退出（见 host.err/host.out）"
        if [ -f "$WORK/host.err" ]; then
            printf '[info] host.err 前 25 行：\n' >&2
            head -n 25 "$WORK/host.err" >&2 || true
        fi
        if ! kill -0 "$HOST_PID" 2>/dev/null; then
            wait "$HOST_PID" 2>/dev/null || true
            HOST_PID=""
        fi
        return 0
    fi
    pass_check "后台宿主可受理 IPC（首次 toggle 显示）"
    sleep 0.5

    run_ipc_expect_ok "IPC toggle 隐藏窗口" "$BIN" toggle --profile "$PROFILE"
    run_ipc_expect_ok "IPC toggle 再次显示窗口" "$BIN" toggle --profile "$PROFILE"
    sleep 0.3
    run_ipc_expect_ok "IPC quit 请求退出" "$BIN" quit --profile "$PROFILE"

    wait_count=0
    while [ "$wait_count" -lt 60 ] && kill -0 "$HOST_PID" 2>/dev/null; do
        sleep 0.25
        wait_count=$((wait_count + 1))
    done
    host_exit=99
    if kill -0 "$HOST_PID" 2>/dev/null; then
        fail_check "宿主未在 quit 后 15 秒内退出"
        kill -TERM "$HOST_PID" 2>/dev/null || true
        sleep 0.5
        kill -KILL "$HOST_PID" 2>/dev/null || true
        wait "$HOST_PID" 2>/dev/null || true
        HOST_PID=""
    else
        wait "$HOST_PID"
        host_exit=$?
        HOST_PID=""
        begin_check "宿主退出码为 0"
        if [ "$host_exit" -eq 0 ]; then
            pass_check "宿主退出码为 0"
        else
            fail_check "宿主退出码为 $host_exit"
        fi
    fi

    assert_file_contains "$WORK/host.out" "有序退出" "退出日志包含有序退出"
    assert_file_contains "$WORK/host.out" "清理=true" "退出日志标记清理=true"
    assert_file_contains "$WORK/host.err" "原生全局快捷键已注册" "Carbon 全局热键实际注册成功"
    assert_file_contains "$WORK/host.err" "macOS 菜单栏状态项已创建" "macOS 菜单栏状态项实际创建成功"

    begin_check "隔离根曾真实写入且位于临时目录"
    if [ -d "$ISOLATED" ] && [ -d "$ISOLATED/runba-test" ]; then
        resolved_isolated=$(CDPATH= cd -- "$ISOLATED" && pwd -P)
        case "$resolved_isolated" in
            "$WORK"/*) pass_check "隔离根曾真实写入且位于临时目录" ;;
            *) fail_check "隔离根解析到非预期路径：$resolved_isolated" ;;
        esac
    else
        fail_check "隔离根下未出现 runba-test 目录：$ISOLATED"
    fi

    begin_check "退出后 socket 已清理（toggle 报无实例）"
    "$BIN" toggle --profile "$PROFILE" >"$WORK/post-toggle.out" 2>"$WORK/post-toggle.err"
    post_rc=$?
    if [ "$post_rc" -ne 0 ] && grep -Fq "没有运行中的 Runba 会话" "$WORK/post-toggle.err"; then
        pass_check "退出后 socket 已清理（toggle 报无实例）"
    else
        fail_check "退出后 toggle 仍成功或错误文案不符（退出码 $post_rc）"
    fi
    run_check "退出后 quit 幂等成功" "$BIN" quit --profile "$PROFILE"
    return 0
}

# 生成隔离的 P23 Probe.app 夹具；不启动它，只用于人工检查应用发现/图标/启动/focus。
create_probe_app() {
    probe_dir="$ISOLATED/apps/P23Probe.app"
    marker="$WORK/probe-marker"
    mkdir -p "$probe_dir/Contents/MacOS" "$probe_dir/Contents/Resources"
    marker_c=$(printf '%s' "$marker" | sed 's/\\/\\\\/g; s/"/\\"/g')
    cat >"$WORK/probe.c" <<EOF
#include <stdio.h>
int main(void) {
    FILE *file = fopen("$marker_c", "w");
    if (file) {
        fputs("launched", file);
        fclose(file);
    }
    return 0;
}
EOF
    begin_check "构建隔离 P23 Probe.app 夹具"
    if clang -O0 -o "$probe_dir/Contents/MacOS/P23Probe" "$WORK/probe.c" >"$WORK/fixture-build.out" 2>"$WORK/fixture-build.err"; then
        chmod 0755 "$probe_dir/Contents/MacOS/P23Probe" || true
        cat >"$probe_dir/Contents/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>CFBundleDisplayName</key><string>P23 Probe</string>
  <key>CFBundleName</key><string>P23 Probe</string>
  <key>CFBundleIdentifier</key><string>dev.runba.p23.probe</string>
  <key>CFBundleExecutable</key><string>P23Probe</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
</dict>
</plist>
EOF
        # 复用仓库已验收的原创 PNG 图标作为夹具图标，避免依赖额外图像工具或占位图。
        fixture_icon="$REPO_ROOT/crates/launcher-view/assets/icons/calculator.png"
        if [ -f "$fixture_icon" ]; then
            cp "$fixture_icon" "$probe_dir/Contents/Resources/AppIcon.png" || true
        else
            printf '[warn] 未找到夹具 PNG 图标：%s\n' "$fixture_icon" >&2
        fi
        pass_check "构建隔离 P23 Probe.app 夹具"
    else
        fail_check "构建隔离 P23 Probe.app 失败（见 fixture-build.err）"
    fi
}

# 交互式实机检查：只启动孤立实例与临时夹具，人工确认后一律通过 IPC 退出并清理。
run_interactive_gate() {
    if [ "$ALLOW_REAL_UI" != "1" ]; then
        die "interactive 模式会打开真实可见窗口，必须显式传 --allow-real-ui"
    fi
    if [ ! -t 0 ]; then
        die "interactive 模式需要交互终端（stdin 不是 TTY）"
    fi
    preflight_macos || return 0
    require_aqua_session || return 0
    prepare_binary || return 0
    if [ -z "$PROFILE" ]; then
        PROFILE="p23m-ui-$(date +%s)-$$"
    fi
    ISOLATED="$WORK/isolated-root"
    mkdir -p "$ISOLATED"
    create_probe_app

    say "启动可见隔离实例"
    "$BIN" start --profile "$PROFILE" --shortcut "$SHORTCUT" --isolated-root "$ISOLATED" \
        >"$WORK/host.out" 2>"$WORK/host.err" &
    HOST_PID=$!
    ready=0
    i=0
    while [ "$i" -lt 120 ]; do
        if ! kill -0 "$HOST_PID" 2>/dev/null; then
            break
        fi
        if [ -f "$WORK/host.err" ] && grep -Fq "macOS 菜单栏状态项已创建" "$WORK/host.err"; then
            ready=1
            break
        fi
        sleep 0.25
        i=$((i + 1))
    done
    if [ "$ready" != "1" ]; then
        fail_check "可见实例未在 30 秒内就绪或提前退出（见 host.err）"
        if [ -f "$WORK/host.err" ]; then
            head -n 25 "$WORK/host.err" >&2 || true
        fi
        if ! kill -0 "$HOST_PID" 2>/dev/null; then
            wait "$HOST_PID" 2>/dev/null || true
            HOST_PID=""
        fi
        return 0
    fi
    pass_check "可见隔离实例已启动"

    cat <<EOF

请在当前真实桌面上人工检查以下 P23 macOS 场景（只使用本次隔离实例与临时 P23 Probe.app）：
  1. 菜单栏出现 Runba 状态图标；左键可切换启动器显隐，右键菜单有“显示/隐藏 Runba”、快捷键状态行和“退出 Runba”。
  2. 使用测试快捷键 $SHORTCUT（或你通过 --shortcut 指定的组合）可从其他应用唤起/隐藏；菜单栏图标与窗口状态一致。
  3. 启动器输入框搜索“P23 Probe”（或“probe”），结果显示 P23 Probe 且有独立图标，不全是占位图标。
  4. 回车启动 P23 Probe：窗口隐藏，临时文件 $WORK/probe-marker 出现且内容为 launched；随后确认焦点恢复到启动前应用。
  5. 使用系统拼音输入中文（如 zhongwen）确认候选窗位置、组合/提交、Esc/回车不误触发启动器动作。
  6. 若有多显示器/缩放，移动光标后重新唤起，确认窗口落在光标所在屏幕且工作区可见。
  7. 记录已知缺口：设置页改全局快捷键/开机启动、剪贴板历史监听、真实 .icns 图标是否出现异常。

注意：本脚本不会读取真实剪贴板、不会打开设置或市场，也不会安装/修改系统配置。
EOF
    printf '完成上述人工检查且未发现新的阻塞？输入 y 继续退出，其他输入视为人工检查未通过: '
    IFS= read -r answer || answer=""
    if [ "$answer" = "y" ] || [ "$answer" = "Y" ]; then
        begin_check "人工检查清单确认"
        pass_check "人工检查清单确认（操作者确认）"
    else
        fail_check "人工检查清单未确认（操作者回答：${answer:-空}）"
    fi

    run_ipc_expect_ok "人工检查后 IPC quit" "$BIN" quit --profile "$PROFILE"
    i=0
    while [ "$i" -lt 60 ] && kill -0 "$HOST_PID" 2>/dev/null; do
        sleep 0.25
        i=$((i + 1))
    done
    host_exit=99
    if kill -0 "$HOST_PID" 2>/dev/null; then
        fail_check "人工检查实例未在 quit 后退出"
        kill -TERM "$HOST_PID" 2>/dev/null || true
        sleep 0.5
        kill -KILL "$HOST_PID" 2>/dev/null || true
        wait "$HOST_PID" 2>/dev/null || true
        HOST_PID=""
    else
        wait "$HOST_PID"
        host_exit=$?
        HOST_PID=""
        begin_check "人工检查实例退出码为 0"
        if [ "$host_exit" -eq 0 ]; then
            pass_check "人工检查实例退出码为 0"
        else
            fail_check "人工检查实例退出码为 $host_exit"
        fi
    fi
    assert_file_contains "$WORK/host.out" "有序退出" "人工检查实例日志包含有序退出"
    assert_file_contains "$WORK/host.out" "清理=true" "人工检查实例日志标记清理=true"
    return 0
}

# 汇总检查结果并给出确定退出码；失败数大于 0 一律非零，不把部分通过写成通过。
finish_gate() {
    say "汇总"
    printf '检查项：%s，失败：%s\n' "$CHECKS" "$FAILURES"
    if [ "$FAILURES" -eq 0 ]; then
        printf '[PASS] macOS 门禁完成\n'
        exit 0
    fi
    printf '[FAIL] macOS 门禁存在 %s 项失败\n' "$FAILURES"
    exit 1
}

# 解析命令行并校验模式与选项；所有选项先于执行任何副作用解析。
parse_args() {
    while [ "$#" -gt 0 ]; do
        case "$1" in
            static|host|interactive|all)
                if [ -n "$MODE" ]; then
                    die "只能指定一个模式（已有 $MODE，又收到 $1）"
                fi
                MODE=$1
                shift
                ;;
            --offline)
                OFFLINE_FLAG=1
                shift
                ;;
            --keep)
                KEEP=1
                shift
                ;;
            --allow-real-ui)
                ALLOW_REAL_UI=1
                shift
                ;;
            --bin)
                shift
                [ "$#" -gt 0 ] || die "--bin 需要路径"
                BIN_PATH=$1
                shift
                ;;
            --bin=*)
                BIN_PATH=${1#*=}
                shift
                ;;
            --shortcut)
                shift
                [ "$#" -gt 0 ] || die "--shortcut 需要快捷键"
                SHORTCUT=$1
                shift
                ;;
            --shortcut=*)
                SHORTCUT=${1#*=}
                shift
                ;;
            -h|--help)
                usage
                exit 0
                ;;
            *)
                die "未知参数：$1"
                ;;
        esac
    done
    if [ -z "$MODE" ]; then
        usage
        exit 2
    fi
    if [ -z "$SHORTCUT" ]; then
        die "--shortcut 不能为空"
    fi
}

# 主入口：创建唯一临时工作目录，注册退出清理，再按模式分派；服务端 IPC 错误不在此处吞掉。
main() {
    parse_args "$@"
    WORK=$(mktemp -d "${TMPDIR:-/tmp}/runba-p23m.XXXXXX") || die "无法创建临时工作目录"
    WORK=$(CDPATH= cd -- "$WORK" && pwd)
    trap on_exit EXIT INT TERM
    cd "$REPO_ROOT" || die "无法进入主仓根目录：$REPO_ROOT"

    case "$MODE" in
        static)
            run_static_gate
            ;;
        host)
            run_host_gate
            ;;
        interactive)
            run_interactive_gate
            ;;
        all)
            run_static_gate
            run_host_gate
            ;;
        *)
            die "未知模式：$MODE"
            ;;
    esac
    finish_gate
}

main "$@"
