#!/usr/bin/env bash
# @author kongweiguang
# P25linuxUX Linux 隔离验收（release）：覆盖序号 2 的六款 1.0.1 官方包离线市场、
# X11 与 Weston 交互、.runba 打开请求及无 seat 回归；证据通过隔离截图和进程状态获取，
# 不启用协议调试或系统追踪，不读写真实桌面/剪贴板/密钥/配置，不触碰 target/soak。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=cache_guard.sh
. "$SCRIPT_DIR/cache_guard.sh"
REPO="${P23_REPO:-$(cd "$SCRIPT_DIR/../../.." && pwd)}"
TARGET_DIR="${P23_TARGET_DIR:-/var/tmp/runba-p23l2/target}"
CARGO_HOME_TMP="${P23_CARGO_HOME:-/var/tmp/runba-p23l2/cargo-home}"
ASSET_DIR="${P23_ASSET_DIR:-/var/tmp/runba-p23l2/userland}"
BIN_DIR="${P23_INSTALLED_DIR:-$TARGET_DIR/release}"
EVIDENCE_DIR="${P23_EVIDENCE_DIR:-$REPO/target/p25linuxUX/gui}"
KEEP_WORK="${P23_KEEP_WORK:-0}"
export RUSTUP_AUTO_INSTALL=0 RUSTUP_TOOLCHAIN=1.100.0 CARGO_NET_OFFLINE=true P23_OFFLINE_ONLY=1
PLUGIN_REPO="${P23_PLUGIN_REPO:-$REPO/../runba-plugins}"
CALCULATOR_PLUGIN_JSON="$PLUGIN_REPO/plugins/calculator/plugin.json"
CALCULATOR_VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["version"])' "$CALCULATOR_PLUGIN_JSON")"
CALCULATOR_PACKAGE="$PLUGIN_REPO/dist/artifacts/runba.calculator-$CALCULATOR_VERSION.runba"
OFFICIAL_MARKET_ZIP="${P25_MARKET_ZIP:-$REPO/dist/developer/runba-offline-test-market-1.0.0.zip}"
CLI_JS="$REPO/sdk/packages/cli/dist/cli.js"
NODE_BIN="node"
if [ -x /root/.nvm/versions/node/v24.18.0/bin/node ]; then
  NODE_BIN="/root/.nvm/versions/node/v24.18.0/bin/node"
fi

# 默认共享缓存与用户态资产先校验归属并加锁；P23_LOCK_HELD 与 fd 9 供子脚本继承，
# 并行验收拿不到锁时立即失败，不会误删或覆盖另一运行的 target/CARGO_HOME。
p23_require_dedicated_path "$TARGET_DIR" "target" || exit 1
p23_require_dedicated_path "$CARGO_HOME_TMP" "CARGO_HOME" || exit 1
p23_require_dedicated_path "$ASSET_DIR" "ASSET_DIR" || exit 1
case "$TARGET_DIR|$CARGO_HOME_TMP|$ASSET_DIR" in
  *"$P23_SHARED_ROOT_DEFAULT"*) p23_acquire_shared_lock "$P23_SHARED_ROOT_DEFAULT" || exit 1 ;;
esac

# 已安装验收必须在本次 dpkg 私有根取三件，禁止缺件时悄悄回退到构建输出。
if [ -n "${P23_INSTALLED_DIR:-}" ]; then
  case "$(realpath -e "$BIN_DIR")" in
    "$P23_SHARED_ROOT_DEFAULT"/p25ux-*/dpkg-root/usr/lib/runba) ;;
    *) echo '已安装三件必须来自本次隔离 dpkg 根' >&2; exit 1 ;;
  esac
  [ "${P23_REBUILD:-0}" != 1 ] || { echo '已安装模式不允许重建' >&2; exit 1; }
  for bin in runba runba-plugin-host runba-script-worker; do
    test -x "$BIN_DIR/$bin" && cmp -s "$BIN_DIR/$bin" "$TARGET_DIR/release/$bin" || exit 1
  done
fi
WORK="$(mktemp -d "$P23_SHARED_ROOT_DEFAULT/p25gui-XXXXXX")"
SUCCESS=0
XVFB_PID=""
OPENBOX_PID=""
APP_PID=""
WAYLAND_APP_PID=""
PRIOR_PID=""
WESTON_PID=""
WORKER_PID=""
RESTART_PID=""
PROFILE=""
ISO=""

# 统一输出带任务前缀的进度日志，便于验收报告引用。
log() {
  printf '[P25linuxUX] %s\n' "$*"
}

# 仅按 /proc 状态判断指定 PID 是否仍在运行；僵尸进程视为已退出，避免 kill -0
# 对未回收僵尸恒为真导致清理等待超时。
pid_alive() {
  local pid="$1" state
  [ -r "/proc/$pid/status" ] || return 1
  state="$(awk '/^State:/{print $2}' "/proc/$pid/status" 2>/dev/null || true)"
  [ -n "$state" ] && [ "$state" != "Z" ]
}

# 在给定秒数内等待本脚本创建的 PID 退出（只读 /proc，不扫描或影响其他进程）。
wait_pid_bounded() {
  local pid="$1" timeout_s="${2:-10}" steps i=0
  steps=$((timeout_s * 20))
  while pid_alive "$pid"; do
    [ "$i" -ge "$steps" ] && return 124
    sleep 0.05
    i=$((i + 1))
  done
  return 0
}

# 只终结本脚本记录并启动的 PID：先 TERM 等待有界时间，仍存活才对同一 PID 发 KILL；
# 不再按命令行路径扫描 ps 杀进程，避免并发任务或其他用户进程被误杀。
terminate_owned_pid() {
  local pid="$1"
  [ -n "$pid" ] || return 0
  if pid_alive "$pid"; then
    kill "$pid" 2>/dev/null || true
    if ! wait_pid_bounded "$pid" 3; then
      kill -KILL "$pid" 2>/dev/null || true
      wait_pid_bounded "$pid" 2 >/dev/null 2>&1 || true
    fi
  fi
  wait "$pid" 2>/dev/null || true
}

# 退出时只回收本脚本记录的后台 PID 并清理隔离临时目录；保留 release target/三件和用户态资产。
cleanup() {
  set +e
  terminate_owned_pid "$APP_PID"; APP_PID=""
  terminate_owned_pid "$RESTART_PID"; RESTART_PID=""
  if [ -n "$WORKER_PID" ] && tr '\0' ' ' <"/proc/$WORKER_PID/cmdline" 2>/dev/null | grep -Fq "$WORKER_BIN"; then
    terminate_owned_pid "$WORKER_PID"
  fi
  WORKER_PID=""
  terminate_owned_pid "$WAYLAND_APP_PID"; WAYLAND_APP_PID=""
  terminate_owned_pid "$PRIOR_PID"; PRIOR_PID=""
  terminate_owned_pid "$WESTON_PID"; WESTON_PID=""
  terminate_owned_pid "$OPENBOX_PID"; OPENBOX_PID=""
  terminate_owned_pid "$XVFB_PID"; XVFB_PID=""
  if [ "$SUCCESS" -eq 1 ] && [ "$KEEP_WORK" != "1" ]; then
    case "$WORK" in
      "$P23_SHARED_ROOT_DEFAULT"/p25gui-*) rm -rf -- "$WORK" ;;
      *) printf '[P25linuxUX] 拒绝清理非预期工作目录：%s\n' "$WORK" >&2 ;;
    esac
  else
    printf '[P25linuxUX] 工作目录保留：%s\n' "$WORK"
  fi
}
trap cleanup EXIT

# ---------- 构建与资产（复用同一离线 target/CARGO_HOME，不重复编译无改动 crate） ----------
if [ "${P23_REBUILD:-0}" = "1" ] || [ ! -x "$BIN_DIR/runba" ] || \
   [ ! -x "$BIN_DIR/runba-plugin-host" ] || [ ! -x "$BIN_DIR/runba-script-worker" ]; then
  log "构建 Linux release 三件（离线 locked、Rust 1.100.0）"
  if [ ! -d "$CARGO_HOME_TMP/registry" ]; then
    bash "$SCRIPT_DIR/prepare_offline_cargo_home.sh" "$CARGO_HOME_TMP"
  fi
  P23_CARGO_HOME="$CARGO_HOME_TMP" P23_TARGET_DIR="$TARGET_DIR" bash "$SCRIPT_DIR/build_linux.sh"
else
  log "复用 release 三件：$BIN_DIR"
fi
RUNBA_BIN="$BIN_DIR/runba"
HOST_BIN="$BIN_DIR/runba-plugin-host"
WORKER_BIN="$BIN_DIR/runba-script-worker"
SEED_BIN="$TARGET_DIR/release/runba-p23-seed-market"
for bin in "$RUNBA_BIN" "$HOST_BIN" "$WORKER_BIN"; do
  [ -x "$bin" ] || { echo "缺少 release 可执行文件：$bin" >&2; exit 1; }
done
if [ "${P23_REBUILD:-0}" = "1" ] || [ ! -x "$SEED_BIN" ]; then
  log "构建 release 签名市场安装辅助程序"
  P23_CARGO_HOME="$CARGO_HOME_TMP" P23_TARGET_DIR="$TARGET_DIR" bash "$SCRIPT_DIR/build_seed_market.sh"
fi
[ -x "$SEED_BIN" ] || { echo "缺少签名市场辅助程序：$SEED_BIN" >&2; exit 1; }
if [ ! -f "$CLI_JS" ]; then echo "缺少已构建插件 CLI：$CLI_JS" >&2; exit 1; fi
if [ ! -f "$CALCULATOR_PACKAGE" ]; then echo "缺少官方计算稿纸插件包：$CALCULATOR_PACKAGE" >&2; exit 1; fi

mkdir -p "$WORK/home" "$WORK/runtime" "$WORK/config" "$WORK/data" "$WORK/cache" "$WORK/state" \
  "$WORK/logs" "$WORK/shots" "$WORK/screenshots"
chmod 700 "$WORK/runtime"
export HOME="$WORK/home"
export XDG_RUNTIME_DIR="$WORK/runtime"
export XDG_CONFIG_HOME="$WORK/config"
export XDG_DATA_HOME="$WORK/data"
export XDG_CACHE_HOME="$WORK/cache"
export XDG_STATE_HOME="$WORK/state"
export LANG="C.UTF-8"
export LC_ALL="C.UTF-8"
export RUSTUP_AUTO_INSTALL="0"
export TMPDIR="$WORK" PYTHONDONTWRITEBYTECODE=1
unset DISPLAY DBUS_SESSION_BUS_ADDRESS XAUTHORITY WAYLAND_DISPLAY WAYLAND_DEBUG || true

# 用户态临时准备可验证来源的字体与 Weston；失败只记录缺口，不安装系统软件。
USERLAND_OK=1
if ! bash "$SCRIPT_DIR/prepare_userland_assets.sh" >"$WORK/logs/userland.log" 2>&1; then
  USERLAND_OK=0
  log "用户态字体/Weston 资产准备失败，详见工作日志"
fi
FONT_DIR="$ASSET_DIR/fonts/usr/share/fonts/opentype/noto"
WESTON_ROOT="$ASSET_DIR/weston-root"
WESTON_BIN="$WESTON_ROOT/usr/bin/weston"
WESTON_INFO="$WESTON_ROOT/usr/bin/weston-info"
WESTON_SHOOTER="$WESTON_ROOT/usr/bin/weston-screenshooter"
WESTON_SHIM="$ASSET_DIR/weston-module-shim.so"
if [ -f "$ASSET_DIR/summary.json" ]; then
  cp "$ASSET_DIR/summary.json" "$WORK/logs/userland-summary.json"
fi

# 记录产品与资产摘要。
git_head="$(git -C "$REPO" rev-parse --short HEAD 2>/dev/null || echo unknown)"
git_dirty_count="$(git -C "$REPO" status --porcelain 2>/dev/null | wc -l | tr -d ' ')"
runba_sha="$(sha256sum "$RUNBA_BIN" | awk '{print $1}')"
host_sha="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
worker_sha="$(sha256sum "$WORKER_BIN" | awk '{print $1}')"
seed_sha="$(sha256sum "$SEED_BIN" | awk '{print $1}')"
plugin_sha="$(sha256sum "$CALCULATOR_PACKAGE" | awk '{print $1}')"
node_version="$("$NODE_BIN" --version 2>/dev/null || echo unknown)"
rustc_version="$(RUSTUP_AUTO_INSTALL=0 /root/.rustup/toolchains/1.100.0-x86_64-unknown-linux-gnu/bin/rustc --version 2>/dev/null || echo unknown)"
log "HEAD=$git_head dirty=$git_dirty_count rustc=$rustc_version runba=$runba_sha node=$node_version"

# 隔离 smoke（无窗口）作为 release 三件首项检查。
smoke_json="$WORK/logs/smoke.json"
smoke_err="$WORK/logs/smoke.err"
set +e
env -u DISPLAY -u WAYLAND_DISPLAY HOME="$WORK/smoke-home" XDG_CONFIG_HOME="$WORK/smoke-config" \
  XDG_DATA_HOME="$WORK/smoke-data" XDG_CACHE_HOME="$WORK/smoke-cache" \
  XDG_STATE_HOME="$WORK/smoke-state" XDG_RUNTIME_DIR="$WORK/runtime" \
  "$RUNBA_BIN" --smoke >"$smoke_json" 2>"$smoke_err"
smoke_code=$?
set -e
smoke_detail="$(python3 - "$smoke_json" "$smoke_code" <<'PY'
import json,sys
code=sys.argv[2]
try:
    data=json.load(open(sys.argv[1],encoding='utf-8'))
    checks=data.get('checks',[])
    passed=sum(1 for c in checks if c.get('passed'))
    removed=data.get('shutdown',{}).get('workspaceRemoved')
    print(f"exit={code} status={data.get('status')} checks={passed}/{len(checks)} workspaceRemoved={removed}")
except Exception as exc:
    print(f"exit={code} parse_error={exc}")
PY
)"
SMOKE_FILE="$WORK/smoke-result.txt"
printf '%s' "$smoke_detail" >"$SMOKE_FILE"

# ---------- 隔离 Xvfb + Openbox 通用环境 ----------
DISPLAY_NUM=""
for candidate in $(seq 90 189); do
  if [ ! -e "/tmp/.X${candidate}-lock" ] && [ ! -e "/tmp/.X11-unix/X$candidate" ]; then DISPLAY_NUM="$candidate"; break; fi
done
if [ -z "$DISPLAY_NUM" ]; then echo "找不到空闲隔离 X 显示号" >&2; exit 1; fi
export DISPLAY=":$DISPLAY_NUM"
export XDG_SESSION_TYPE="x11"
Xvfb "$DISPLAY" -screen 0 1280x800x24 -nolisten tcp -ac >"$WORK/logs/xvfb.log" 2>&1 &
XVFB_PID=$!
ready=0
for _ in $(seq 1 50); do
  pid_alive "$XVFB_PID" || break
  if [ -f "/tmp/.X${DISPLAY_NUM}-lock" ] && [ "$(tr -d '[:space:]' <"/tmp/.X${DISPLAY_NUM}-lock")" = "$XVFB_PID" ] && xdpyinfo -display "$DISPLAY" >/dev/null 2>&1; then ready=1; break; fi
  sleep 0.1
done
[ "$ready" -eq 1 ] || { echo "Xvfb 启动失败" >&2; cat "$WORK/logs/xvfb.log" >&2; exit 1; }
# 仅窗口管理器读取预装主题，避免把系统应用目录暴露给隔离的 Runba。
XDG_DATA_DIRS=/usr/share openbox >"$WORK/logs/openbox.log" 2>&1 &
OPENBOX_PID=$!
wm_ready=0
for _ in $(seq 1 40); do
  if xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 'window id #'; then wm_ready=1; break; fi
  sleep 0.1
done
[ "$wm_ready" -eq 1 ] || { echo "Openbox 启动失败" >&2; cat "$WORK/logs/openbox.log" >&2; exit 1; }
log "Xvfb $DISPLAY + Openbox 就绪"

# 运行产品时只保留布局探测工具，故意不提供 xprop/xdotool/wmctrl，证明 P23o 原生焦点路径。
TOOLPATH="$WORK/toolpath"
mkdir -p "$TOOLPATH"
for tool in xrandr xdpyinfo xrdb; do
  src="$(command -v "$tool" 2>/dev/null || true)"
  [ -n "$src" ] && ln -sf "$src" "$TOOLPATH/$tool"
done

# ---------- 检查记录函数 ----------
CHECKS_FILE="$WORK/checks.tsv"
: >"$CHECKS_FILE"

# 记录一项检查结果到 TSV，最终转换为机器可读 JSON 报告。
record() {
  local id="$1" status="$2"
  shift 2
  local detail="$*"
  detail="${detail//$'\t'/ }"
  detail="${detail//$'\n'/ }"
  printf '%s\t%s\t%s\n' "$id" "$status" "$detail" >>"$CHECKS_FILE"
}

# 记录通过项并输出摘要。
pass() { record "$1" PASS "${*:2}"; log "PASS $1 ${*:2}"; }

# 记录致命失败并立即停止后续场景，避免产生不可信成功结论。
fail() {
  record "$1" FAIL "${*:2}"
  printf '[P25linuxUX] FAIL %s %s\n' "$1" "${*:2}" >&2
  exit 1
}

# 记录不中断脚本的产品缺陷/缺口：继续收集其余证据，最终报告保留 FAIL 项。
soft_fail() {
  record "$1" FAIL "${*:2}"
  printf '[P25linuxUX] FAIL %s %s\n' "$1" "${*:2}" >&2
}

# 先定义失败记录函数，确保 smoke 异常仍能保留具体证据。
if [[ "$smoke_detail" == 'exit=0 status=ok checks=14/14 workspaceRemoved=True' ]]; then
  pass isolated_smoke "$smoke_detail"
else
  soft_fail isolated_smoke "$smoke_detail"
fi

# 在给定秒数内轮询命令，供窗口显隐与异步执行等待使用。
wait_for() {
  local timeout_s="$1"
  shift
  local deadline=$((SECONDS + timeout_s))
  while [ "$SECONDS" -lt "$deadline" ]; do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 0.15
  done
  return 1
}

# 列出隔离 DISPLAY 上的 Runba 客户端窗口。
runba_windows_cmd() { python3 "$SCRIPT_DIR/x11_driver.py" windows; }

# 判断当前是否存在已映射可见的 Runba 窗口。
has_visible_window() {
  local out id
  out="$(runba_windows_cmd)" || return 1
  [ -n "$out" ] || return 1
  id="$(printf '%s\n' "$out" | head -n1 | awk '{print $1}')"
  python3 "$SCRIPT_DIR/x11_driver.py" details "$id" | grep -q 'state=IsViewable'
}

# 判断当前是否不存在任何 Runba 窗口，用于隐藏断言。
has_no_window() {
  local out
  out="$(runba_windows_cmd)" || return 1
  [ -z "$out" ]
}

# 取首个 Runba 客户端窗口 ID。
first_window_id() { runba_windows_cmd | head -n1 | awk '{print $1}'; }

# 在固定 1x 的 Xvfb 上读工作区及查询窗口，按产品居中后的可用高度计算上限。
# 记录打开前的几何信息，避免把同样高度的搜索结果或 Esc 后仍打开的面板算作通过。
measure_panel_bounds() {
  local work_y work_height size pos state
  read -r work_y work_height < <(xprop -root _NET_WORKAREA | awk -F '[, ]+' '{print $4, $6}')
  [[ $work_y =~ ^[0-9]+$ && $work_height =~ ^[0-9]+$ ]] || return 1
  read -r panel_window size pos state < <(python3 "$SCRIPT_DIR/x11_driver.py" details "$offline_win")
  [[ $state = state=IsViewable && $size = 800x* && $pos =~ ^[0-9]+,[0-9]+$ ]] || return 1
  panel_search_size="$size"
  panel_pos="$pos"
  panel_expected=$((work_y + work_height - ${pos#*,} - 12))
  if [ "$panel_expected" -gt 600 ]; then panel_expected=600; fi
  [ "$panel_expected" -gt "${size#*x}" ]
}

# 面板必须仍在原窗口、宽度和上沿不变，并恰好占满允许的面板高度。
has_open_panel_window() {
  [ "$(python3 "$SCRIPT_DIR/x11_driver.py" details "$panel_window")" = \
    "$panel_window 800x$panel_expected $panel_pos state=IsViewable" ]
}

# 等待 GPUI 异步完成面板布局，避免把初次查询高度当成最终高度。
wait_panel_window_open() { wait_for 12 has_open_panel_window; }

# Esc 后必须回到同一窗口的原查询尺寸，不能沿用旧版小于 580 就算关闭的判断。
has_closed_panel_window() {
  [ "$(python3 "$SCRIPT_DIR/x11_driver.py" details "$panel_window")" = \
    "$panel_window $panel_search_size $panel_pos state=IsViewable" ]
}

# 等待 Esc 关闭插件面板后启动器高度恢复。
wait_panel_window_closed() { wait_for 10 has_closed_panel_window; }

# 等待 Runba 窗口变为可见。
wait_app_window() { wait_for 12 has_visible_window; }

# 等待 Runba 窗口从根窗口树消失。
wait_no_window() { wait_for 6 has_no_window; }

# 截取当前隔离显示到工作目录，供像素差异与证据归档使用。
take_shot() {
  local name="$1"
  sleep 0.35
  scrot "$WORK/shots/$name.png" >/dev/null 2>&1
  [ -s "$WORK/shots/$name.png" ]
}

# 比较前后截图并输出 JSON 差异。
png_diff_json() { python3 "$SCRIPT_DIR/png_diff.py" "$WORK/shots/$1.png" "$WORK/shots/$2.png"; }

# 判断截图变化是否超过噪声阈值（至少 200 像素）。
diff_has_change() {
  local json
  json="$(png_diff_json "$1" "$2")"
  python3 - "$json" <<'PY'
import json,sys
d=json.loads(sys.argv[1])
ok=d.get("comparable") and d.get("changedPixels",0) >= 200
sys.exit(0 if ok else 1)
PY
}

# 判断截图变化是否达到面板开合的大面积变化阈值。
diff_large_change() {
  local json
  json="$(png_diff_json "$1" "$2")"
  python3 - "$json" <<'PY'
import json,sys
d=json.loads(sys.argv[1])
ok=d.get("comparable") and d.get("changedPixels",0) > 100000
sys.exit(0 if ok else 1)
PY
}

# 判断截图变化像素是否达到较小阈值，用于确认弹层角标/排队回执等小面积 UI 变化。
diff_min_change() {
  local json threshold="${3:-20}"
  json="$(png_diff_json "$1" "$2")"
  python3 - "$json" "$threshold" <<'PY'
import json,sys
d=json.loads(sys.argv[1])
threshold=int(sys.argv[2])
ok=d.get('comparable') and d.get('changedPixels',0) >= threshold
sys.exit(0 if ok else 1)
PY
}

# 在隔离根与独立 profile 下后台启动真实 runba 进程；可选限制 PATH 验证原生焦点不依赖外部工具。
start_isolated_app() {
  local profile="$1" iso="$2" shortcut="$3" logfile="$4" path_override="${5:-}"
  PROFILE="$profile"
  ISO="$iso"
  mkdir -p "$iso"
  if [ -n "$path_override" ]; then
    env PATH="$path_override" "$RUNBA_BIN" start --hidden --isolated-root "$iso" --profile "$profile" --shortcut "$shortcut" \
      >"$logfile" 2>&1 &
  else
    "$RUNBA_BIN" start --hidden --isolated-root "$iso" --profile "$profile" --shortcut "$shortcut" \
      >"$logfile" 2>&1 &
  fi
  APP_PID=$!
  log "启动隔离 runba pid=$APP_PID profile=$profile iso=$iso"
}

# 等待平台会话写入 XGrabKey 注册日志。
wait_hotkey_logged() { wait_for 12 grep -q '原生全局快捷键已注册' "$1"; }

# 按标题查找插件中心独立窗口；失败返回空字符串供轮询函数判断。
plugin_center_window_id() {
  python3 "$SCRIPT_DIR/x11_driver.py" find-title "Runba 插件中心" 2>/dev/null || true
}

# 判断插件中心窗口当前是否已映射可见。
has_plugin_center_window() { [ -n "$(plugin_center_window_id)" ]; }

# 等待插件中心独立窗口出现；用于验证真实品牌菜单入口链路。
wait_plugin_center_window() { wait_for 12 has_plugin_center_window; }

# 判断插件中心窗口当前不存在，用于 Esc 返回启动器后的关闭确认。
has_no_plugin_center_window() { [ -z "$(plugin_center_window_id)" ]; }

# 点击启动器右上角品牌按钮并用键盘选择菜单项：0=插件中心，1=设置，2=检查更新。
open_brand_menu_action() {
  local win="$1" index="$2" i=0
  python3 "$SCRIPT_DIR/x11_driver.py" click "$win" 765 35
  sleep 0.25
  while [ "$i" -lt "$index" ]; do
    combo_raw Down
    sleep 0.08
    i=$((i + 1))
  done
  combo_raw Return
  sleep 0.3
}

# 启动带显式 --test-market 的隔离真实会话；快照与隔离根已在调用方校验分离。
start_market_app() {
  local profile="$1" iso="$2" shortcut="$3" logfile="$4" market="$5"
  PROFILE="$profile"
  ISO="$iso"
  mkdir -p "$iso"
  "$RUNBA_BIN" start --hidden --isolated-root "$iso" --profile "$profile" \
    --shortcut "$shortcut" --test-market "$market" >"$logfile" 2>&1 &
  APP_PID=$!
  log "启动隔离 runba --test-market pid=$APP_PID profile=$profile iso=$iso"
}

# 按解包时核验过的版本轮询，避免把旧版 active 记录当成本次安装成功。
market_plugin_active() {
  python3 - "$1" "$2" "$WORK/logs/market-info.json" <<'PY'
import json, sys
iso, plugin_id, info = sys.argv[1:4]
version = json.load(open(info, encoding="utf-8"))["packages"][plugin_id]["version"]
try:
    registry = json.load(open(f"{iso}/runba-test/data/plugins/registry.json", encoding="utf-8"))
    record = registry.get("plugins", {}).get(plugin_id)
    ok = bool(record and record.get("version") == version and record.get("state") == "active")
except Exception:
    ok = False
sys.exit(0 if ok else 1)
PY
}

# 等待隔离插件中心下载目录出现非空临时包；只在命令替换中查询，避免 pipefail SIGPIPE。
wait_market_download_temp() {
  local downloads="$1/runba-test/cache/plugin-center/downloads"
  local deadline=$((SECONDS + 10))
  while [ "$SECONDS" -lt "$deadline" ]; do
    if [ -n "$(find "$downloads" -maxdepth 1 -type f -size +0c -print -quit 2>/dev/null)" ]; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}

# 通过真实 CLI IPC 请求显示/隐藏。
toggle_app() { "$RUNBA_BIN" toggle --profile "$1"; }

# 只发送不改变焦点的 XTest 键入与组合键；所有界面场景都依赖产品自身取得或
# 恢复 X11 输入焦点，不使用测试夹具 SetInputFocus 替代产品行为。
type_raw() { python3 "$SCRIPT_DIR/x11_driver.py" type-raw "$1"; }
combo_raw() { python3 "$SCRIPT_DIR/x11_driver.py" combo "$1"; }

# 毫秒时间戳，用于测量隐藏态 IPC/热键唤起到窗口可见的延迟。
now_ms() { date +%s%3N; }

# 以 20ms 轮询等待窗口可见；仅用于延迟计时，超时由调用方记录失败。
wait_app_window_fast() { wait_for_fast 4 has_visible_window; }

# 快速轮询命令，每 20ms 检查一次，避免 150ms 轮询掩盖唤醒延迟结论。
wait_for_fast() {
  local timeout_s="$1"
  shift
  local deadline=$((SECONDS + timeout_s))
  while [ "$SECONDS" -lt "$deadline" ]; do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 0.02
  done
  return 1
}

# 判断活动窗口与 X 输入焦点是否等于给定窗口 ID。
active_is() {
  local want
  want="$(printf '%s' "$1" | tr 'A-Z' 'a-z')"
  [ "$(python3 "$SCRIPT_DIR/x11_driver.py" active 2>/dev/null | tr 'A-Z' 'a-z')" = "$want" ]
}

# 获取 X 输入焦点 ID（小写）。
input_focus() { python3 "$SCRIPT_DIR/x11_driver.py" input-focus 2>/dev/null | tr 'A-Z' 'a-z'; }

# 创建隔离前置普通窗口并等待 Openbox 将它设为活动/输入焦点，用于验证焦点捕获与恢复。
prepare_prior_window() {
  local prior_file="$WORK/prior-window.id"
  python3 "$SCRIPT_DIR/x11_driver.py" hold-window "Runba P23 Prior" >"$prior_file" 2>"$WORK/logs/prior-window.err" &
  PRIOR_PID=$!
  for _ in $(seq 1 30); do [ -s "$prior_file" ] && break; sleep 0.1; done
  PRIOR_ID="$(head -n1 "$prior_file" | tr 'A-Z' 'a-z')"
  [ -n "$PRIOR_ID" ] || return 1
  if ! active_is "$PRIOR_ID" || [ "$(input_focus)" != "$PRIOR_ID" ]; then
    python3 "$SCRIPT_DIR/x11_driver.py" click "$PRIOR_ID" 160 100 >/dev/null 2>&1 || true
  fi
  wait_for 5 active_is "$PRIOR_ID"
  [ "$(input_focus)" = "$PRIOR_ID" ]
}

# 启动隔离 Weston（x11 后端，输出到隔离 Xvfb；runba 不设置 DISPLAY，仅走 WAYLAND_DISPLAY）。
start_weston_x11() {
  local runtime="$1" socket="$2" logfile="$3"
  mkdir -p "$runtime"
  chmod 700 "$runtime"
  env DISPLAY="$DISPLAY" XDG_RUNTIME_DIR="$runtime" WAYLAND_DISPLAY="$socket" \
    LD_LIBRARY_PATH="$WESTON_ROOT/usr/lib/x86_64-linux-gnu:$WESTON_ROOT/usr/lib/x86_64-linux-gnu/weston" \
    LD_PRELOAD="$WESTON_SHIM" P23_WESTON_MODULES="$WESTON_ROOT/usr/lib/x86_64-linux-gnu/libweston-9" \
    P23_WESTON_SHELL="$WESTON_ROOT/usr/lib/x86_64-linux-gnu/weston" \
    P23_WESTON_LIBDIR="$WESTON_ROOT/usr/lib/x86_64-linux-gnu" \
    "$WESTON_BIN" --backend=x11-backend.so --shell=desktop-shell.so --socket="$socket" \
    --width=1024 --height=768 --use-pixman --no-config --idle-time=0 --debug \
    --log="$logfile" >"$logfile.out" 2>"$logfile.err" &
  WESTON_PID=$!
  for _ in $(seq 1 60); do [ -S "$runtime/$socket" ] && return 0; sleep 0.1; done
  return 1
}

# 从本任务独立 Weston 合成器截屏，独立目录避免误用上一帧或访问其他桌面。
capture_weston_screen() {
  local runtime="$1" socket="$2" name="$3" capture_dir="$WORK/wl-captures/$3" png
  mkdir -p "$capture_dir"
  (cd "$capture_dir" && env -u DISPLAY XDG_RUNTIME_DIR="$runtime" WAYLAND_DISPLAY="$socket" \
    LD_LIBRARY_PATH="$WESTON_ROOT/usr/lib/x86_64-linux-gnu:$WESTON_ROOT/usr/lib/x86_64-linux-gnu/weston" \
    timeout 6 "$WESTON_SHOOTER" >"$WORK/logs/$name-shot.out" 2>"$WORK/logs/$name-shot.err") || return 1
  png="$(find "$capture_dir" -maxdepth 1 -type f -name 'wayland-screenshot-*.png' -print -quit)"
  [ -n "$png" ] && cp "$png" "$WORK/shots/$name.png" && [ -s "$WORK/shots/$name.png" ]
}

# 启动隔离 Weston headless 以验证无 wl_seat 时不崩溃。
start_weston_headless() {
  local runtime="$1" socket="$2" logfile="$3"
  mkdir -p "$runtime"
  chmod 700 "$runtime"
  env -u DISPLAY XDG_RUNTIME_DIR="$runtime" WAYLAND_DISPLAY="$socket" \
    LD_LIBRARY_PATH="$WESTON_ROOT/usr/lib/x86_64-linux-gnu:$WESTON_ROOT/usr/lib/x86_64-linux-gnu/weston" \
    LD_PRELOAD="$WESTON_SHIM" P23_WESTON_MODULES="$WESTON_ROOT/usr/lib/x86_64-linux-gnu/libweston-9" \
    P23_WESTON_SHELL="$WESTON_ROOT/usr/lib/x86_64-linux-gnu/weston" \
    P23_WESTON_LIBDIR="$WESTON_ROOT/usr/lib/x86_64-linux-gnu" \
    "$WESTON_BIN" --backend=headless-backend.so --shell=desktop-shell.so --socket="$socket" \
    --width=1024 --height=768 --use-pixman --no-config --idle-time=0 --debug \
    --log="$logfile" >"$logfile.out" 2>"$logfile.err" &
  WESTON_PID=$!
  for _ in $(seq 1 60); do [ -S "$runtime/$socket" ] && return 0; sleep 0.1; done
  return 1
}

# 用隔离显示运行一次仅含 fixture 的首页并截图，供 CJK 字体验证比对。
run_home_screenshot() {
  local profile="$1" iso="$2" logfile="$3" shot="$4"
  start_isolated_app "$profile" "$iso" "Ctrl+Alt+Space" "$logfile"
  wait_hotkey_logged "$logfile" || return 1
  sleep 1.2
  toggle_app "$profile" || return 1
  wait_app_window || return 1
  sleep 1.5
  take_shot "$shot"
}

# 生成最小合法本地 .runba 测试包；只写隔离临时目录，清单字段与 P25o 验收包一致，
# 路径含空格和中文用于覆盖 Unix IPC 十六进制编码与真实预检弹层入口。
prepare_local_open_package() {
  local dest="$1" plugin_id="$2" plugin_name="$3"
  python3 - "$dest" "$plugin_id" "$plugin_name" <<'PY'
import json, os, sys, zipfile
from pathlib import Path
dest, plugin_id, plugin_name = sys.argv[1:4]
out = Path(dest)
out.parent.mkdir(parents=True, exist_ok=True)
manifest = {
    "schemaVersion": 1,
    "id": plugin_id,
    "name": plugin_name,
    "version": "1.0.0",
    "description": "P25l5 Linux 真实打开请求验收",
    "author": "Runba Test",
    "license": "MIT",
    "apiVersion": 1,
    "minHostVersion": "1.0.0",
    "platforms": ["windows", "macos", "linux"],
    "runtime": "script",
    "entry": "dist/main.js",
    "commands": [{
        "id": "run",
        "title": "P25l 运行",
        "keywords": ["p25l"],
        "accepts": ["empty"],
        "mode": "action",
    }],
    "permissions": [],
}
with zipfile.ZipFile(out, "w", compression=zipfile.ZIP_DEFLATED) as archive:
    archive.writestr("plugin.json", json.dumps(manifest, ensure_ascii=False, indent=2).encode("utf-8"))
    archive.writestr(
        "dist/main.js",
        b'globalThis.runbaMain = async function () { return { kind: "text", items: [] }; };',
    )
PY
}

# 停止当前 X11 隔离实例并等待退出，用于多个独立场景之间清理。
stop_isolated_app() {
  local profile="$1" logfile="$2"
  "$RUNBA_BIN" quit --profile "$profile" >/dev/null 2>&1 || true
  if [ -n "$APP_PID" ]; then
    if ! wait_pid_bounded "$APP_PID" 10; then
      log "停止隔离实例超时，回收自建 PID $APP_PID"
      terminate_owned_pid "$APP_PID"
      APP_PID=""
      return 1
    fi
    wait "$APP_PID" 2>/dev/null || true
    APP_PID=""
  fi
  grep -q '会话已有序退出' "$logfile" 2>/dev/null
}

# ---------- 场景 A：Xvfb/Openbox 真实焦点、键入、应用发现、IPC 与 Esc ----------
log "场景 A：焦点捕获/恢复、原始键入、应用发现、IPC 与启动器 Esc"
ISO="$WORK/iso-x11"
mkdir -p "$ISO/apps"
cat >"$WORK/fixture-app" <<EOF
#!/bin/sh
printf 'runba-p23-fixture-ran\narg1=%s\n' "\$1" >> "$WORK/fixture-marker.txt"
EOF
chmod +x "$WORK/fixture-app"
cat >"$ISO/apps/runba-p23-fixture.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Runba P23 Fixture
Name[zh_CN]=Runba 隔离夹具
Comment=Isolated P23 Linux fixture
Exec="$WORK/fixture-app" fixture-arg %U
Icon=utilities-terminal
Terminal=false
Categories=Utility;
EOF
if prepare_prior_window; then
  pass x11_prior_window_active "隔离前置窗口 $PRIOR_ID 为 Openbox 活动窗口且持有 X 输入焦点"
else
  fail x11_prior_window_active "无法建立活动前置窗口（active=$(python3 "$SCRIPT_DIR/x11_driver.py" active) focus=$(input_focus)）"
fi

start_isolated_app "p23l-x11" "$ISO" "Ctrl+Alt+Space" "$WORK/logs/x11-app.log" "$TOOLPATH"
wait_hotkey_logged "$WORK/logs/x11-app.log" || fail x11_hotkey_registration "启动日志未出现原生全局快捷键已注册"
pass x11_hotkey_registration "XGrabKey 注册日志已写入（PATH 无 xprop/xdotool/wmctrl）"
if [ -n "$(runba_windows_cmd)" ]; then fail x11_hidden_start "隐藏启动后出现非预期窗口"; fi
pass x11_hidden_start "--hidden 启动后无可见窗口"

sleep 0.8
hotkey_show_start="$(now_ms)"
combo_raw ctrl+alt+space
if wait_app_window_fast; then
  hotkey_show_ms=$(( $(now_ms) - hotkey_show_start ))
  pass x11_hotkey_toggle_show "XTest Ctrl+Alt+Space 唤醒可见窗口，隐藏态到可见 ${hotkey_show_ms}ms"
  if [ "$hotkey_show_ms" -le 800 ]; then
    pass x11_hotkey_wake_latency "隐藏态热键唤起到窗口可见 ${hotkey_show_ms}ms（阈值 800ms）"
  else
    soft_fail x11_hotkey_wake_latency "隐藏态热键唤起延迟 ${hotkey_show_ms}ms 超过 800ms"
  fi
else
  soft_fail x11_hotkey_wake_latency "隐藏态热键唤起 4 秒内未出现窗口"
  fail x11_hotkey_toggle_show "XTest 全局快捷键未显示窗口"
fi
sleep 1.5
win_id="$(first_window_id)"
win_details="$(python3 "$SCRIPT_DIR/x11_driver.py" details "$win_id")"
active_id="$(python3 "$SCRIPT_DIR/x11_driver.py" active)"
pass x11_window_details "$win_details active=$active_id focus=$(input_focus)"
geometry_ok="$(python3 - "$win_details" <<'PY'
import re,sys
m=re.search(r'\s(\d+)x(\d+)\s',sys.argv[1])
w,h=map(int,m.groups())
print('ok' if w==800 and 120<=h<=800 else 'bad')
PY
)"
[ "$geometry_ok" = "ok" ] || fail x11_window_geometry "非预期窗口尺寸：$win_details"
pass x11_window_geometry "800 宽真实 X11 窗口 $win_details"
take_shot x11-home || fail x11_home_shot "首页截图失败"

# 真实焦点验收：显示后不手工 SetInputFocus，直接发送 XTest 键入；记录产品是否自己取得焦点。
type_raw "p23"
sleep 0.8
take_shot x11-raw-focus || fail x11_raw_focus_shot "焦点测试截图失败"
raw_focus_state="active=$(python3 "$SCRIPT_DIR/x11_driver.py" active) input_focus=$(input_focus) prior=$PRIOR_ID"
if diff_has_change x11-home x11-raw-focus; then
  pass x11_show_acquires_input_focus "显示后原始 XTest 键入直接进入启动器：$(png_diff_json x11-home x11-raw-focus) $raw_focus_state"
else
  soft_fail x11_show_acquires_input_focus "显示后启动器未取得 X11 输入焦点，原始键入未到达窗口：$(png_diff_json x11-home x11-raw-focus) $raw_focus_state（产品缺陷，见 docs/P23-linux.md）"
fi
# 继续不手工聚焦窗口，验证连续编辑、启动与 IPC 重开都由产品自身保持焦点。
combo_raw "ctrl+a"
combo_raw BackSpace
sleep 0.5
type_raw "p23"
sleep 0.9
take_shot x11-search || fail x11_search_shot "搜索截图失败"
if diff_has_change x11-home x11-search; then
  pass x11_search_render "$(png_diff_json x11-home x11-search)"
else
  fail x11_search_render "键入 p23 后画面无足够变化：$(png_diff_json x11-home x11-search)"
fi
pass x11_search_window "$(python3 "$SCRIPT_DIR/x11_driver.py" details "$win_id")"

combo_raw Return
marker_ok=0
for _ in $(seq 1 50); do
  if [ -f "$WORK/fixture-marker.txt" ] && grep -q 'arg1=fixture-arg' "$WORK/fixture-marker.txt"; then marker_ok=1; break; fi
  sleep 0.1
done
[ "$marker_ok" -eq 1 ] || fail x11_discovery_launch "未观察到隔离夹具记录，窗口日志：$(tail -n 5 "$WORK/logs/x11-app.log" 2>/dev/null)"
pass x11_discovery_launch "索引发现 .desktop 并启动隔离夹具：$(tr '\n' ';' <"$WORK/fixture-marker.txt")"
if wait_no_window; then
  pass x11_hide_for_launch "启动成功后启动器窗口隐藏"
else
  fail x11_hide_for_launch "启动成功后窗口未隐藏"
fi
kill -0 "$APP_PID" 2>/dev/null || fail x11_process_alive "启动应用后宿主提前退出"

# IPC 重新打开保留查询；随后用 Esc 清空查询并检查原始键入仍到达启动器输入框。
toggle_app "p23l-x11" || fail x11_ipc_show "IPC toggle 显示失败"
wait_app_window || fail x11_ipc_show_window "IPC toggle 后未见窗口"
reopen_id="$(first_window_id)"
sleep 0.7
take_shot x11-reopen || fail x11_reopen_shot "重开截图失败"
if diff_has_change x11-home x11-reopen; then
  pass x11_reopen_restores "重开后保留查询界面 $(png_diff_json x11-home x11-reopen)"
else
  fail x11_reopen_restores "重开后画面与首页无差异"
fi
pass x11_reopen_window "$(python3 "$SCRIPT_DIR/x11_driver.py" details "$reopen_id")"

combo_raw Escape
sleep 0.8
take_shot x11-esc-clear || fail x11_esc_clear_shot "Esc 清空截图失败"
if diff_has_change x11-search x11-esc-clear; then
  pass x11_launcher_esc_clears "启动器 Esc 清空当前查询：$(png_diff_json x11-search x11-esc-clear)"
else
  fail x11_launcher_esc_clears "启动器 Esc 后画面无变化：$(png_diff_json x11-search x11-esc-clear)"
fi
# 不手工聚焦，验证 Esc 清空后 GPUI 输入焦点仍在启动器并接收原始键入。
type_raw "p23"
sleep 0.9
take_shot x11-esc-retype || fail x11_esc_retype_shot "Esc 后重新键入截图失败"
if diff_has_change x11-esc-clear x11-esc-retype; then
  pass x11_launcher_esc_then_raw_type "Esc 清空后原始键入直接进入输入框：$(png_diff_json x11-esc-clear x11-esc-retype)"
else
  fail x11_launcher_esc_then_raw_type "Esc 清空后原始键入未进入输入框：$(png_diff_json x11-esc-clear x11-esc-retype)"
fi

# 隐藏后验证 P23o 原生焦点恢复（不依赖 PATH 中缺失的 xprop/xdotool/wmctrl）。
toggle_app "p23l-x11" || fail x11_ipc_hide "IPC toggle 隐藏失败"
if wait_no_window; then
  pass x11_ipc_hide "IPC toggle 后窗口隐藏"
else
  fail x11_ipc_hide "IPC toggle 后窗口仍存在"
fi
if active_is "$PRIOR_ID" && [ "$(input_focus)" = "$PRIOR_ID" ]; then
  pass x11_focus_restored "隐藏后 Openbox 活动窗口与输入焦点均为前置窗口 $PRIOR_ID"
else
  fail x11_focus_restored "隐藏后焦点未恢复到前置窗口：active=$(python3 "$SCRIPT_DIR/x11_driver.py" active) focus=$(input_focus) prior=$PRIOR_ID"
fi
if grep -qE '捕获前台焦点降级|恢复焦点降级|xdotool|wmctrl|x11rb：' "$WORK/logs/x11-app.log"; then
  fail x11_native_focus_no_fallback "焦点路径出现降级或外部工具回退：$(grep -E '焦点降级|xdotool|wmctrl|x11rb：' "$WORK/logs/x11-app.log" | tr '\n' ' ')"
else
  pass x11_native_focus_no_fallback "PATH 无 xprop/xdotool/wmctrl 时日志无焦点降级，x11rb 原生捕获/恢复生效"
fi

# 第二实例转发 show，原 PID 不变。
forward_log="$WORK/logs/x11-forward.log"
sleep 0.6
ipc_show_start="$(now_ms)"
set +e
timeout 15 "$RUNBA_BIN" start --hidden --isolated-root "$ISO" --profile "p23l-x11" >"$forward_log" 2>&1
forward_code=$?
set -e
[ "$forward_code" -eq 0 ] || fail x11_single_instance_forward "第二实例退出码 $forward_code：$(cat "$forward_log")"
grep -q '已转发显示请求' "$forward_log" || fail x11_single_instance_forward "未输出转发提示：$(cat "$forward_log")"
if wait_app_window_fast; then
  ipc_show_ms=$(( $(now_ms) - ipc_show_start ))
else
  fail x11_single_instance_forward "转发 show 后窗口未显示"
fi
kill -0 "$APP_PID" 2>/dev/null || fail x11_single_instance_forward "转发后原实例消失"
pass x11_single_instance_forward "第二实例转发 show，原 pid=$APP_PID 存活且窗口可见"
if [ "$ipc_show_ms" -le 800 ]; then
  pass x11_ipc_wake_latency "隐藏态 IPC show 转发唤起到窗口可见 ${ipc_show_ms}ms（阈值 800ms）"
else
  soft_fail x11_ipc_wake_latency "隐藏态 IPC show 转发唤起延迟 ${ipc_show_ms}ms 超过 800ms"
fi

# 再次用全局快捷键验证隐藏/显示，并测量隐藏态热键再次唤起延迟。
sleep 0.7
combo_raw ctrl+alt+space
wait_no_window || fail x11_hotkey_hide "全局快捷键未隐藏窗口"
sleep 0.7
hotkey_warm_start="$(now_ms)"
combo_raw ctrl+alt+space
if wait_app_window_fast; then
  hotkey_warm_ms=$(( $(now_ms) - hotkey_warm_start ))
else
  fail x11_hotkey_show_again "全局快捷键未重新显示窗口"
fi
pass x11_hotkey_cycle "同一全局快捷键完成显示→隐藏→再次显示，再次唤起 ${hotkey_warm_ms}ms"
if [ "$hotkey_warm_ms" -le 800 ]; then
  pass x11_hotkey_warm_latency "隐藏态热键再次唤起 ${hotkey_warm_ms}ms（阈值 800ms）"
else
  soft_fail x11_hotkey_warm_latency "隐藏态热键再次唤起 ${hotkey_warm_ms}ms 超过 800ms"
fi

toggle_app "p23l-x11" >/dev/null 2>&1 || true
wait_no_window >/dev/null 2>&1 || true
"$RUNBA_BIN" quit --profile "p23l-x11" || fail x11_quit "IPC quit 失败"
if ! wait_pid_bounded "$APP_PID" 10; then
  fail x11_quit "IPC quit 后 10 秒内进程未退出"
fi
set +e
wait "$APP_PID"
quit_code=$?
set -e
APP_PID=""
[ "$quit_code" -eq 0 ] || fail x11_quit_code "退出码 $quit_code"
grep -q '会话已有序退出' "$WORK/logs/x11-app.log" || fail x11_quit "缺少有序退出摘要"
grep -q '平台=linux' "$WORK/logs/x11-app.log" || fail x11_quit "退出摘要平台不是 linux"
grep -q '清理=true' "$WORK/logs/x11-app.log" || fail x11_quit "退出清理未通过：$(tail -n 4 "$WORK/logs/x11-app.log")"
if find "$XDG_RUNTIME_DIR" -name session.sock -print -quit | grep -q .; then
  fail x11_socket_cleanup "退出后仍残留 session.sock"
fi
pass x11_quit "IPC quit 退出码 0，有序退出且清理=true，无残留 session.sock"
terminate_owned_pid "$PRIOR_PID"
PRIOR_PID=""

# quit 返回后不额外等待即发起下一次 start，连续 5 轮验证退出清理与锁/套接字释放
# 不会让紧随其后的重启转发失败或抢锁失败；每轮旧进程在下一轮启动命令发出后核验收尾。
log "场景 A2：quit 后连续 5 次立即重启"
restart_prev_pid=""
restart_prev_log=""
restart_cycles=5
for cycle in $(seq 1 "$restart_cycles"); do
  cycle_log="$WORK/logs/restart-$cycle.log"
  # 上一轮 quit 返回后不再等待进程退出，直接启动新进程；新进程 PID 进入 APP_PID，
  # 上一轮 PID 暂存在 RESTART_PID，确保清理路径同时只回收这两个自建 PID。
  start_isolated_app "p23l-x11" "$ISO" "Ctrl+Alt+Space" "$cycle_log"
  new_pid="$APP_PID"
  if [ -n "$restart_prev_pid" ]; then
    if ! wait_pid_bounded "$restart_prev_pid" 10; then
      fail x11_quit_restart_cycles "第 $((cycle - 1)) 轮退出超过 10 秒，pid=$restart_prev_pid"
    fi
    set +e
    wait "$restart_prev_pid"
    prev_code=$?
    set -e
    [ "$prev_code" -eq 0 ] || fail x11_quit_restart_cycles "第 $((cycle - 1)) 轮退出码 $prev_code"
    grep -q '会话已有序退出' "$restart_prev_log" || fail x11_quit_restart_cycles "第 $((cycle - 1)) 轮缺少有序退出摘要"
    grep -q '清理=true' "$restart_prev_log" || fail x11_quit_restart_cycles "第 $((cycle - 1)) 轮清理未通过"
    restart_prev_pid=""
    RESTART_PID=""
  fi
  wait_hotkey_logged "$cycle_log" || fail x11_quit_restart_cycles "第 $cycle 轮立即 start 未完成快捷键注册：$(tail -n 5 "$cycle_log" 2>/dev/null)"
  pid_alive "$new_pid" || fail x11_quit_restart_cycles "第 $cycle 轮立即 start 进程提前退出：$(cat "$cycle_log" 2>/dev/null)"
  "$RUNBA_BIN" quit --profile "p23l-x11" || fail x11_quit_restart_cycles "第 $cycle 轮 IPC quit 失败"
  APP_PID=""
  RESTART_PID="$new_pid"
  restart_prev_pid="$new_pid"
  restart_prev_log="$cycle_log"
done
if ! wait_pid_bounded "$restart_prev_pid" 10; then
  fail x11_quit_restart_cycles "最后一轮退出超过 10 秒，pid=$restart_prev_pid"
fi
set +e
wait "$restart_prev_pid"
last_restart_code=$?
set -e
[ "$last_restart_code" -eq 0 ] || fail x11_quit_restart_cycles "最后一轮退出码 $last_restart_code"
grep -q '会话已有序退出' "$restart_prev_log" || fail x11_quit_restart_cycles "最后一轮缺少有序退出摘要"
grep -q '清理=true' "$restart_prev_log" || fail x11_quit_restart_cycles "最后一轮清理未通过"
restart_prev_pid=""
RESTART_PID=""
if find "$XDG_RUNTIME_DIR" -name session.sock -print -quit | grep -q .; then
  fail x11_quit_restart_cycles "最后一轮退出后仍残留 session.sock"
fi
pass x11_quit_restart_cycles "连续 ${restart_cycles} 次 quit 返回后立即 start 均成功完成隐藏启动、快捷键注册与有序退出，无抢锁/套接字失败"

# 场景 A 保留宿主默认字体基线，其后加载用户态 CJK 资源，字体缓存限定在本次临时根。
if [ "$USERLAND_OK" -eq 1 ] && [ -f "$FONT_DIR/NotoSansCJK-Regular.ttc" ]; then
  mkdir -p "$WORK/fontcache"
  cat >"$WORK/fonts.conf" <<EOF
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>$FONT_DIR</dir>
  <dir>/usr/share/fonts</dir>
  <cachedir>$WORK/fontcache</cachedir>
</fontconfig>
EOF
  export FONTCONFIG_FILE="$WORK/fonts.conf" FONTCONFIG_PATH="$WORK"
fi

# ---------- 场景 B：同一官方插件包安装与宿主执行（release） ----------
log "场景 B：同一官方插件包（计算稿纸）隔离安装、即时结果与 NSH 面板 Esc/键入"
ISO_PLUGIN="$WORK/iso-plugin"
mkdir -p "$ISO_PLUGIN"
cp "$CALCULATOR_PACKAGE" "$WORK/calculator.runba"
local_json="$WORK/local-install.json"
local_log="$WORK/logs/local-install.err.log"
set +e
"$NODE_BIN" "$CLI_JS" install "$WORK/calculator.runba" --json \
  --isolated-root "$ISO_PLUGIN" --host-bridge "$HOST_BIN" --yes \
  >"$local_json" 2>"$local_log"
local_code=$?
set -e
if [ "$local_code" -eq 0 ]; then fail plugin_local_takeover_rejected "本地来源竞成功安装了官方保留 ID"; fi
if ! grep -q 'official-id-takeover' "$local_json" "$local_log"; then
  fail plugin_local_takeover_rejected "本地安装拒绝原因不是 official-id-takeover：$(tail -n 3 "$local_log" 2>/dev/null)"
fi
pass plugin_local_takeover_rejected "本地来源安装原版官方包被 official-id-takeover 拒绝（退出码 $local_code）"

# seed 的 URL 传输按 packages/ 查找同包。只在独立副本映射已签名快照，
# 保留官方 ID 接管保护与验签过程，不生成签名、不使用任何私人密钥。
python3 "$SCRIPT_DIR/market_snapshot.py" extract "$OFFICIAL_MARKET_ZIP" "$WORK/seed" \
  "$WORK/logs/seed-info.json" >"$WORK/logs/seed-extract.json" || fail plugin_market_snapshot "序号 2 快照预检失败"
market_dir="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["root"])' "$WORK/logs/seed-info.json")"
mkdir "$market_dir/packages"
cp "$market_dir/artifacts/runba.calculator-$CALCULATOR_VERSION.runba" "$market_dir/packages/"
install_json="$WORK/install.json"
install_log="$WORK/logs/seed-market.err.log"
"$SEED_BIN" --market-dir "$market_dir" --isolated-root "$ISO_PLUGIN" \
  --worker-bin "$WORKER_BIN" --plugin-id "runba.calculator" --version "$CALCULATOR_VERSION" \
  >"$install_json" 2>"$install_log" || \
  fail plugin_install "签名市场隔离安装失败：$(tail -n 3 "$install_log" 2>/dev/null)"
python3 - "$install_json" "$plugin_sha" "$ISO_PLUGIN" "$CALCULATOR_VERSION" <<'PY' || fail plugin_install "安装回执校验失败"
import json,sys
path,expected_sha,iso,version=sys.argv[1:5]
report=json.load(open(path,encoding='utf-8'))
assert report['ok'] is True
pre=report['preflight']; rec=report['receipt']
assert pre['id']=='runba.calculator' and pre['version']==version
assert pre['packageSha256']==expected_sha, (pre['packageSha256'], expected_sha)
assert 'linux' in pre['platforms']
assert pre['official'] is True and pre['publisherId']=='runba'
assert pre['sourceKind']=='market', pre['sourceKind']
assert rec['pluginId']=='runba.calculator' and rec['version']==version
assert rec['state']=='active', rec['state']
assert rec['healthChecked'] is True
assert rec['official'] is True
assert rec['sourceKind']=='market', rec['sourceKind']
assert rec['installDir'].startswith(iso) and rec['dataDir'].startswith(iso)
assert report['market']['sequence']==2
print('install_ok', pre['id'], pre['version'], pre['packageSha256'])
PY
pass plugin_install "序号 2 测试快照经隔离 seed 传输及 P16 预检/P11 事务安装原版 runba.calculator $CALCULATOR_VERSION（sha256=$plugin_sha，official=true，health_checked=true）"

start_isolated_app "p23l-plugin" "$ISO_PLUGIN" "Ctrl+Alt+Space" "$WORK/logs/plugin-app.log"
wait_hotkey_logged "$WORK/logs/plugin-app.log" || fail plugin_hotkey "插件场景快捷键未注册"
sleep 1.5
toggle_app "p23l-plugin" || fail plugin_show "插件场景 IPC 显示失败"
wait_app_window || fail plugin_show_window "插件场景窗口未出现"
plugin_win="$(first_window_id)"
sleep 1.5
take_shot plugin-home || fail plugin_home_shot "插件场景首页截图失败"

type_raw "12*34"
sleep 1.5
worker_info="$(ps --ppid "$APP_PID" -o pid=,args= 2>/dev/null | awk -v b="$WORKER_BIN" 'index($0,b)>0 {print $0; exit}')"
[ -n "$worker_info" ] || fail plugin_worker "即时计算未启动 runba-script-worker 子进程：$(ps --ppid "$APP_PID" -o pid=,args= 2>/dev/null)"
WORKER_PID="$(printf '%s\n' "$worker_info" | awk '{print $1}')"
pass plugin_worker "release 脚本工作进程已启动：$worker_info"
take_shot plugin-instant || fail plugin_instant_shot "即时计算截图失败"
if diff_has_change plugin-home plugin-instant; then
  pass plugin_instant_render "$(png_diff_json plugin-home plugin-instant)"
else
  fail plugin_instant_render "输入表达式后画面无变化：$(png_diff_json plugin-home plugin-instant)"
fi
pass plugin_instant_window "$(python3 "$SCRIPT_DIR/x11_driver.py" details "$plugin_win")"

combo_raw Return
sleep 2.0
if has_visible_window; then
  pass plugin_instant_panel_visible "回车执行即时结果后进入 NSH 面板且窗口保持可见"
else
  fail plugin_instant_panel_visible "回车后窗口消失，未观察到 NSH 面板"
fi
take_shot plugin-panel || fail plugin_panel_shot "即时结果打开 NSH 面板截图失败"
if diff_has_change plugin-instant plugin-panel; then
  pass plugin_instant_opens_panel "$(png_diff_json plugin-instant plugin-panel)"
else
  fail plugin_instant_opens_panel "打开面板后画面与即时结果无差异"
fi
pass plugin_panel_window "$(python3 "$SCRIPT_DIR/x11_driver.py" details "$plugin_win")"

# 真实键盘 Esc：在 NSH AppView 聚焦时由宿主捕获并返回启动器，随后原始键入必须生效。
combo_raw Escape
sleep 1.2
take_shot plugin-panel-escape || fail plugin_panel_escape_shot "Esc 后截图失败"
escape_diff="$(png_diff_json plugin-panel plugin-panel-escape)"
if diff_large_change plugin-panel plugin-panel-escape; then
  pass plugin_panel_escape_back "Esc 关闭 NSH 面板并返回启动器：$escape_diff details=$(python3 "$SCRIPT_DIR/x11_driver.py" details "$plugin_win")"
else
  soft_fail plugin_panel_escape_back "Esc 未关闭 NSH 面板：$escape_diff"
fi
# 不调用 focus 辅助，连续发送原始 XTest 组合键和字符，验证 Esc 返回后输入焦点已恢复。
combo_raw "ctrl+a"
combo_raw BackSpace
sleep 0.5
type_raw "worksheet"
sleep 1.2
take_shot plugin-worksheet || fail plugin_worksheet_shot "Esc 后原始键入截图失败"
if diff_has_change plugin-panel-escape plugin-worksheet; then
  pass plugin_escape_then_raw_type "Esc 返回后原始键入直接进入启动器：$(png_diff_json plugin-panel-escape plugin-worksheet)"
else
  soft_fail plugin_escape_then_raw_type "Esc 返回后原始键入未进入启动器：$(png_diff_json plugin-panel-escape plugin-worksheet)"
fi
pass plugin_worksheet_window "$(python3 "$SCRIPT_DIR/x11_driver.py" details "$plugin_win")"

combo_raw Return
sleep 2.0
if has_visible_window; then
  pass plugin_nsh_panel_visible "从搜索结果打开 NSH 视图命令后窗口保持可见"
else
  fail plugin_nsh_panel_visible "打开 NSH 视图命令后窗口消失"
fi
take_shot plugin-panel-command || fail plugin_panel_command_shot "视图命令 NSH 面板截图失败"
if diff_has_change plugin-worksheet plugin-panel-command; then
  pass plugin_nsh_panel_render "$(png_diff_json plugin-worksheet plugin-panel-command)"
else
  fail plugin_nsh_panel_render "打开面板后画面与搜索无差异"
fi
python3 "$SCRIPT_DIR/x11_driver.py" click "$plugin_win" 24 24
sleep 1.2
take_shot plugin-panel-command-back || fail plugin_panel_command_back_shot "视图命令返回截图失败"
if diff_large_change plugin-panel-command plugin-panel-command-back; then
  pass plugin_nsh_panel_command_back "鼠标点击返回关闭视图命令面板：$(png_diff_json plugin-panel-command plugin-panel-command-back)"
else
  fail plugin_nsh_panel_command_back "点击返回后画面无变化"
fi
combo_raw "x"
sleep 0.6
take_shot plugin-panel-command-type || fail plugin_panel_command_type_shot "鼠标返回后键入截图失败"
if diff_has_change plugin-panel-command-back plugin-panel-command-type; then
  pass plugin_mouse_back_then_raw_type "鼠标返回后原始键入到达启动器：$(png_diff_json plugin-panel-command-back plugin-panel-command-type)"
else
  soft_fail plugin_mouse_back_then_raw_type "鼠标返回后原始键入未到达启动器：$(png_diff_json plugin-panel-command-back plugin-panel-command-type)"
fi

"$RUNBA_BIN" quit --profile "p23l-plugin" || fail plugin_quit "插件场景 quit 失败"
if ! wait_pid_bounded "$APP_PID" 10; then
  fail plugin_quit "插件场景 quit 后 10 秒内进程未退出"
fi
set +e
wait "$APP_PID"
plugin_quit_code=$?
set -e
APP_PID=""
[ "$plugin_quit_code" -eq 0 ] || fail plugin_quit_code "插件场景退出码 $plugin_quit_code"
grep -q '会话已有序退出' "$WORK/logs/plugin-app.log" || fail plugin_quit "插件场景缺少有序退出摘要"
grep -q '平台=linux' "$WORK/logs/plugin-app.log" || fail plugin_quit "插件场景退出平台非 linux"
grep -q '清理=true' "$WORK/logs/plugin-app.log" || fail plugin_quit "插件场景清理未通过：$(tail -n 4 "$WORK/logs/plugin-app.log")"
sleep 0.5
if [ -n "$WORKER_PID" ] && pid_alive "$WORKER_PID" && tr '\0' ' ' <"/proc/$WORKER_PID/cmdline" 2>/dev/null | grep -Fq "$WORKER_BIN"; then
  fail plugin_worker_cleanup "退出后仍残留本场景 runba-script-worker pid=$WORKER_PID"
fi
WORKER_PID=""
pass plugin_quit "插件场景有序退出、清理=true、无残留脚本工作进程"

# ---------- 场景 E：P25l 六款原版官方包离线测试市场（显式 --test-market） ----------
log "场景 E：P25l 六款原版官方包离线测试市场（解包快照 + 插件中心安装/离线保留）"
if [ ! -f "$OFFICIAL_MARKET_ZIP" ]; then
  fail official_market_zip "缺少离线测试市场 ZIP：$OFFICIAL_MARKET_ZIP"
fi
market_zip_sha="$(sha256sum "$OFFICIAL_MARKET_ZIP" | awk '{print $1}')"
printf '%s' "$market_zip_sha" >"$WORK/logs/market-zip-sha.txt"
python3 "$SCRIPT_DIR/market_snapshot.py" verify-artifacts "$OFFICIAL_MARKET_ZIP" "$PLUGIN_REPO/dist/artifacts" \
  >"$WORK/logs/market-artifacts.json" 2>"$WORK/logs/market-artifacts.err" || \
  fail official_market_current_packages "离线测试市场 ZIP 与插件仓最新 dist/artifacts 六包不一致：$(tail -n 3 "$WORK/logs/market-artifacts.err" 2>/dev/null)"
pass official_market_current_packages "序号 2 离线测试市场内嵌六个 1.0.1 包与插件仓 dist/artifacts 逐字节一致：$(tr '\n' ' ' <"$WORK/logs/market-artifacts.json")"
MARKET_UNPACK="$WORK/market-unpacked"
ISO_MARKET="$WORK/iso-official-market"
mkdir -p "$MARKET_UNPACK" "$ISO_MARKET"
python3 "$SCRIPT_DIR/market_snapshot.py" extract "$OFFICIAL_MARKET_ZIP" "$MARKET_UNPACK" \
  "$WORK/logs/market-info.json" >"$WORK/logs/market-extract.json" 2>"$WORK/logs/market-extract.err" || \
  fail official_market_unpack "解包/校验离线测试市场失败：$(tail -n 3 "$WORK/logs/market-extract.err" 2>/dev/null)"
MARKET_ROOT="$(python3 - "$WORK/logs/market-info.json" <<'PY'
import json, sys
print(json.load(open(sys.argv[1], encoding='utf-8'))['root'])
PY
)"
[ -d "$MARKET_ROOT" ] || fail official_market_unpack "解包后快照根不存在"
MARKET_CATALOG_SHA="$(python3 - "$WORK/logs/market-info.json" <<'PY'
import json, sys
print(json.load(open(sys.argv[1], encoding='utf-8'))['catalogSha256'])
PY
)"
MARKET_KEY_ID="$(python3 - "$WORK/logs/market-info.json" <<'PY'
import json, sys
print(json.load(open(sys.argv[1], encoding='utf-8'))['keyIdHex'])
PY
)"
MARKET_SNAPSHOT_DIGEST="$(python3 - "$WORK/logs/market-info.json" <<'PY'
import json, sys
print(json.load(open(sys.argv[1], encoding='utf-8'))['digest'])
PY
)"
MARKET_PLUGIN_IDS="$(python3 - "$WORK/logs/market-info.json" <<'PY'
import json, sys
print(','.join(json.load(open(sys.argv[1], encoding='utf-8'))['pluginOrder']))
PY
)"
mapfile -t market_plugin_ids < <(python3 - "$WORK/logs/market-info.json" <<'PY'
import json, sys
for plugin_id in json.load(open(sys.argv[1], encoding='utf-8'))['pluginOrder']:
    print(plugin_id)
PY
)
[ "${#market_plugin_ids[@]}" -eq 6 ] || fail official_market_unpack "快照插件数量不是六款"
pass official_market_snapshot_verified "离线测试市场 ZIP sha256=$market_zip_sha 安全解包，P24k6 artifacts/ 布局、目录签名、六原 ID 与包摘要通过：sequence=2 keyId=$MARKET_KEY_ID catalog=$MARKET_CATALOG_SHA digest=$MARKET_SNAPSHOT_DIGEST plugins=$MARKET_PLUGIN_IDS"

MARKET_PROFILE="p25l-market"
start_market_app "$MARKET_PROFILE" "$ISO_MARKET" "Ctrl+Alt+Space" "$WORK/logs/market-app.log" "$MARKET_ROOT"
wait_hotkey_logged "$WORK/logs/market-app.log" || fail official_market_hotkey "测试市场场景快捷键未注册"
if [ -n "$(runba_windows_cmd)" ]; then fail official_market_hidden_start "--hidden 启动后出现非预期窗口"; fi
empty_ok=0
for _ in $(seq 1 80); do
  if python3 "$SCRIPT_DIR/market_snapshot.py" check-empty "$ISO_MARKET" \
    >"$WORK/logs/market-empty.json" 2>"$WORK/logs/market-empty.err"; then
    empty_ok=1
    break
  fi
  sleep 0.1
done
[ "$empty_ok" -eq 1 ] || fail official_market_fresh_layout "测试市场首次启动隔离布局/零插件校验失败：$(cat "$WORK/logs/market-empty.err" 2>/dev/null)"
pass official_market_fresh_layout "--test-market 隐藏启动后六插件零预装、Test SQLite 与隔离目录就绪：$(tr '\n' ' ' <"$WORK/logs/market-empty.json")"

toggle_app "$MARKET_PROFILE" || fail official_market_show "测试市场场景 IPC 显示失败"
wait_app_window || fail official_market_show_window "测试市场场景窗口未出现"
market_win="$(first_window_id)"
sleep 1.2

# 更新入口隔离安全：Test/Development 不构建原生对话框与网络协调器，只验证菜单可达且不崩溃。
open_brand_menu_action "$market_win" 2
sleep 0.8
if pid_alive "$APP_PID" && has_visible_window; then
  pass official_market_update_entry_isolated_safe "品牌菜单『检查更新』在 Test 隔离模式不崩溃、不弹真实系统弹框、不访问网络且窗口保持可见；Production 原生更新对话框待真机验证"
else
  soft_fail official_market_update_entry_isolated_safe "品牌菜单检查更新入口导致进程或窗口异常：$(tail -n 6 "$WORK/logs/market-app.log" 2>/dev/null)"
fi

# 通过真实品牌菜单打开独立插件中心窗口。
open_brand_menu_action "$market_win" 0
wait_plugin_center_window || fail official_market_center_opens "插件中心窗口未打开：$(tail -n 8 "$WORK/logs/market-app.log" 2>/dev/null)"
center_id="$(plugin_center_window_id)"
center_details="$(python3 "$SCRIPT_DIR/x11_driver.py" details "$center_id")"
take_shot official-market-center || fail official_market_center_shot "插件中心窗口截图失败"
pass official_market_center_opens "品牌菜单打开独立插件中心窗口：$center_details"

cache_state="$ISO_MARKET/runba-test/cache/plugin-center/state.json"
for _ in $(seq 1 120); do
  if [ -f "$cache_state" ] && grep -q 'cacheGeneration' "$cache_state"; then break; fi
  sleep 0.1
done
python3 "$SCRIPT_DIR/market_snapshot.py" check-cache "$ISO_MARKET" "$MARKET_ROOT" \
  >"$WORK/logs/market-cache.json" 2>"$WORK/logs/market-cache.err" || \
  fail official_market_cache "插件中心 P24k6 缓存校验失败：$(tail -n 3 "$WORK/logs/market-cache.err" 2>/dev/null)"
pass official_market_cache_verified "插件中心自动刷新离线快照并通过 P24k6 缓存代数校验：$(tr '\n' ' ' <"$WORK/logs/market-cache.json")"

# 在真实插件中心 UI 中逐款选择列表行、点击安装并确认预检弹层；断点断言注册表。
install_index=0
for plugin_id in "${market_plugin_ids[@]}"; do
  row_y=$((197 + 60 * install_index))
  python3 "$SCRIPT_DIR/x11_driver.py" click "$center_id" 364 "$row_y"
  sleep 0.45
  python3 "$SCRIPT_DIR/x11_driver.py" click "$center_id" 611 227
  if ! wait_market_download_temp "$ISO_MARKET"; then
    fail official_market_install "点击安装 $plugin_id 后未观察到隔离下载临时包：$(tail -n 8 "$WORK/logs/market-app.log" 2>/dev/null)"
  fi
  sleep 0.85
  if [ "$install_index" -eq 0 ]; then
    take_shot official-market-confirm || fail official_market_confirm_shot "安装确认弹层截图失败"
  fi
  python3 "$SCRIPT_DIR/x11_driver.py" click "$center_id" 821 624
  plugin_ok=0
  if wait_for 6 market_plugin_active "$ISO_MARKET" "$plugin_id"; then plugin_ok=1; fi
  if [ "$plugin_ok" -ne 1 ]; then
    python3 "$SCRIPT_DIR/x11_driver.py" click "$center_id" 821 624
    if wait_for 8 market_plugin_active "$ISO_MARKET" "$plugin_id"; then plugin_ok=1; fi
  fi
  [ "$plugin_ok" -eq 1 ] || fail official_market_install "插件中心安装 $plugin_id 超时；registry=$(head -c 400 "$ISO_MARKET/runba-test/data/plugins/registry.json" 2>/dev/null)"
  sleep 0.35
  log "插件中心安装 $plugin_id 完成（$((install_index + 1))/${#market_plugin_ids[@]}）"
  install_index=$((install_index + 1))
done
sleep 0.6
scrot "$WORK/shots/official-market-installed.png" >/dev/null 2>&1 || fail official_market_installed_shot "安装完成截图失败"

python3 "$SCRIPT_DIR/market_snapshot.py" check-install "$ISO_MARKET" "$MARKET_ROOT" \
  >"$WORK/logs/market-install.json" 2>"$WORK/logs/market-install.err" || \
  fail official_market_install_verify "六款安装注册表校验失败：$(cat "$WORK/logs/market-install.err" 2>/dev/null)"
pass official_market_install_six "真实插件中心窗口经显式 --test-market 安装六款原 ID 包全部 active 且版本与目录一致：$(tr '\n' ' ' <"$WORK/logs/market-install.json")"
python3 "$SCRIPT_DIR/market_snapshot.py" check-cache "$ISO_MARKET" "$MARKET_ROOT" \
  >"$WORK/logs/market-cache-after-install.json" 2>"$WORK/logs/market-cache-after-install.err" || \
  fail official_market_cache_after_install "安装后 P24k6 缓存代数校验失败：$(cat "$WORK/logs/market-cache-after-install.err" 2>/dev/null)"
pass official_market_cache_after_install "安装后插件中心根 state/cacheGeneration 与 generations/<代> 三件仍完整一致：$(tr '\n' ' ' <"$WORK/logs/market-cache-after-install.json")"
python3 "$SCRIPT_DIR/market_snapshot.py" digest "$MARKET_ROOT" >"$WORK/logs/market-digest-after.json" || \
  fail official_market_snapshot_readonly "计算安装后快照摘要失败"
market_digest_after="$(python3 - "$WORK/logs/market-digest-after.json" <<'PY'
import json, sys
print(json.load(open(sys.argv[1], encoding='utf-8'))['digest'])
PY
)"
[ "$market_digest_after" = "$MARKET_SNAPSHOT_DIGEST" ] || \
  fail official_market_snapshot_readonly "安装期间测试市场快照被修改：before=$MARKET_SNAPSHOT_DIGEST after=$market_digest_after"
pass official_market_snapshot_readonly "六款安装前后测试市场快照整目录摘要保持一致：$MARKET_SNAPSHOT_DIGEST"

combo_raw Escape
if wait_for 8 has_no_plugin_center_window && wait_app_window; then
  pass official_market_center_back "Esc 关闭插件中心并返回启动器：$(python3 "$SCRIPT_DIR/x11_driver.py" details "$(first_window_id)")"
else
  soft_fail official_market_center_back "Esc 未关闭插件中心或未恢复启动器窗口"
fi

"$RUNBA_BIN" quit --profile "$MARKET_PROFILE" || fail official_market_quit "测试市场场景 IPC quit 失败"
if ! wait_pid_bounded "$APP_PID" 10; then fail official_market_quit "测试市场场景 quit 后 10 秒内未退出"; fi
set +e
wait "$APP_PID"
market_quit_code=$?
set -e
APP_PID=""
[ "$market_quit_code" -eq 0 ] || fail official_market_quit "测试市场场景退出码 $market_quit_code"
grep -q '会话已有序退出' "$WORK/logs/market-app.log" || fail official_market_quit "缺少有序退出摘要"
grep -q '平台=linux' "$WORK/logs/market-app.log" || fail official_market_quit "退出摘要平台不是 linux"
grep -q '清理=true' "$WORK/logs/market-app.log" || fail official_market_quit "退出清理未通过：$(tail -n 4 "$WORK/logs/market-app.log")"
pass official_market_quit "测试市场场景有序退出码 0、清理=true"

# 离线保留：不传 --test-market 重启同一隔离根，六包注册表/来源仍保留，且已装命令可执行。
start_isolated_app "$MARKET_PROFILE" "$ISO_MARKET" "Ctrl+Alt+Space" "$WORK/logs/market-offline-app.log"
wait_hotkey_logged "$WORK/logs/market-offline-app.log" || fail official_market_offline_restart "离线重启快捷键未注册"
sleep 1.0
python3 "$SCRIPT_DIR/market_snapshot.py" check-install "$ISO_MARKET" "$MARKET_ROOT" \
  >"$WORK/logs/market-offline-install.json" 2>"$WORK/logs/market-offline-install.err" || \
  fail official_market_offline_restart "不带 --test-market 重启后安装注册表丢失：$(cat "$WORK/logs/market-offline-install.err" 2>/dev/null)"
pass official_market_offline_retained "不带 --test-market 重启后六款仍 active 且持久化来源保持 market-test/official=false：$(tr '\n' ' ' <"$WORK/logs/market-offline-install.json")"

toggle_app "$MARKET_PROFILE" || fail official_market_offline_show "离线重启 IPC 显示失败"
wait_app_window || fail official_market_offline_show "离线重启窗口未出现"
offline_win="$(first_window_id)"
sleep 1.2
take_shot official-market-offline-home || fail official_market_offline_home_shot "离线重启首页截图失败"
type_raw "0.1 + 0.2"
sleep 1.5
take_shot official-market-offline-instant || fail official_market_offline_instant_shot "离线重启即时结果截图失败"
if diff_has_change official-market-offline-home official-market-offline-instant; then
  pass official_market_offline_plugin_usable "离线重启后已安装计算稿纸即时结果仍渲染：$(png_diff_json official-market-offline-home official-market-offline-instant)"
else
  soft_fail official_market_offline_plugin_usable "离线重启后键入 0.1 + 0.2 画面无变化：$(png_diff_json official-market-offline-home official-market-offline-instant)"
fi

# 其余五款插件在离线重启（不带 --test-market）后通过原始键入搜索视图命令并回车打开真实
# 内嵌 NSH 面板，截图验证渲染，Esc 关闭回启动器；每款独立记录以覆盖真实面板与离线可用。
combo_raw "ctrl+a"
combo_raw BackSpace
sleep 0.4
panel_plugins=("clipboard:clipboard" "code-helper:batch" "json-editor:jsonfmt" "password:password" "qrcode:qrcode")
for panel_spec in "${panel_plugins[@]}"; do
  panel_short="${panel_spec%%:*}"
  panel_query="${panel_spec#*:}"
  panel_check_id="official_market_offline_panel_${panel_short//-/_}"
  type_raw "$panel_query"
  sleep 1.2
  take_shot "official-market-panel-${panel_short}-search" || fail "$panel_check_id" "$panel_short 面板前搜索截图失败"
  measure_panel_bounds || fail "$panel_check_id" "工作区或查询窗口几何信息不符"
  combo_raw Return
  if wait_panel_window_open; then
    sleep 1.2
    take_shot "official-market-panel-${panel_short}" || fail "$panel_check_id" "$panel_short 面板截图失败"
    panel_details="$(python3 "$SCRIPT_DIR/x11_driver.py" details "$(first_window_id)")"
    panel_diff="$(png_diff_json "official-market-panel-${panel_short}-search" "official-market-panel-${panel_short}")"
    if diff_large_change "official-market-panel-${panel_short}-search" "official-market-panel-${panel_short}"; then
      combo_raw Escape
      if wait_panel_window_closed; then
        combo_raw "ctrl+a"
        combo_raw BackSpace
        sleep 0.35
        pass "$panel_check_id" "离线重启后 $panel_short 视图命令 '$panel_query' 打开真实 NSH 面板并由 Esc 返回启动器：open_diff=$panel_diff panel=$panel_details"
      else
        soft_fail "$panel_check_id" "$panel_short 面板 Esc 关闭后窗口高度未恢复：$panel_details"
        combo_raw Escape
        sleep 0.4
        if ! has_visible_window; then toggle_app "$MARKET_PROFILE" >/dev/null 2>&1 || true; wait_app_window || true; fi
        combo_raw "ctrl+a"
        combo_raw BackSpace
        sleep 0.3
      fi
    else
      soft_fail "$panel_check_id" "$panel_short 面板打开后画面无足够变化：$panel_diff details=$panel_details"
      combo_raw Escape
      wait_panel_window_closed || true
      combo_raw "ctrl+a"
      combo_raw BackSpace
      sleep 0.3
    fi
  else
    soft_fail "$panel_check_id" "离线重启后 $panel_short 查询 '$panel_query' 未打开预期高度为 $panel_expected 的 NSH 面板：$(python3 "$SCRIPT_DIR/x11_driver.py" details "$(first_window_id)" 2>/dev/null)"
    combo_raw Escape
    sleep 0.4
    if ! has_visible_window; then toggle_app "$MARKET_PROFILE" >/dev/null 2>&1 || true; wait_app_window || true; fi
    combo_raw "ctrl+a"
    combo_raw BackSpace
    sleep 0.3
  fi
done

open_brand_menu_action "$offline_win" 0
if wait_plugin_center_window; then
  offline_center="$(plugin_center_window_id)"
  sleep 1.2
  take_shot official-market-offline-center || true
  pass official_market_offline_center_access "离线重启不带 --test-market 时插件中心窗口仍可访问：$(python3 "$SCRIPT_DIR/x11_driver.py" details "$offline_center")"
  combo_raw Escape
  wait_for 6 has_no_plugin_center_window || true
  wait_app_window || true
else
  soft_fail official_market_offline_center_access "离线重启不带 --test-market 时插件中心未打开：$(tail -n 6 "$WORK/logs/market-offline-app.log" 2>/dev/null)"
fi

"$RUNBA_BIN" quit --profile "$MARKET_PROFILE" || fail official_market_offline_quit "离线重启场景 quit 失败"
if ! wait_pid_bounded "$APP_PID" 10; then fail official_market_offline_quit "离线重启场景 quit 后 10 秒内未退出"; fi
set +e
wait "$APP_PID"
offline_quit_code=$?
set -e
APP_PID=""
[ "$offline_quit_code" -eq 0 ] || fail official_market_offline_quit "离线重启场景退出码 $offline_quit_code"
grep -q '会话已有序退出' "$WORK/logs/market-offline-app.log" || fail official_market_offline_quit "离线重启缺少有序退出摘要"
grep -q '清理=true' "$WORK/logs/market-offline-app.log" || fail official_market_offline_quit "离线重启清理未通过"
pass official_market_offline_quit "离线重启场景有序退出码 0、清理=true"

# ---------- 场景 F：P25l5 Linux 真实 .runba 文件打开请求（X11 已有实例/冷启动） ----------
log "场景 F：Linux 真实 .runba 文件打开请求（X11 转发/冷启动/确认/排队/取消重试）"
OPEN_DIR="$WORK/opened packages"
OPEN_ALPHA="$OPEN_DIR/插件 包 Alpha.runba"
OPEN_BETA="$OPEN_DIR/插件 包 Beta.runba"
prepare_local_open_package "$OPEN_ALPHA" "dev.runba.p25l.alpha" "P25l 打开测试甲" || \
  fail open_file_fixture "生成 Alpha 本地 .runba 测试包失败"
prepare_local_open_package "$OPEN_BETA" "dev.runba.p25l.beta" "P25l 打开测试乙" || \
  fail open_file_fixture "生成 Beta 本地 .runba 测试包失败"
open_alpha_sha="$(sha256sum "$OPEN_ALPHA" | awk '{print $1}')"
open_beta_sha="$(sha256sum "$OPEN_BETA" | awk '{print $1}')"
pass open_file_fixture "生成最小合法本地 .runba 测试包（路径含空格/中文）：alpha=$open_alpha_sha beta=$open_beta_sha"

ISO_OPEN="$WORK/iso-open"
OPEN_PROFILE="p25l-open"
start_isolated_app "$OPEN_PROFILE" "$ISO_OPEN" "Ctrl+Alt+Space" "$WORK/logs/open-file-app.log"
wait_hotkey_logged "$WORK/logs/open-file-app.log" || fail open_file_hotkey "打开请求场景快捷键未注册"
if [ -n "$(runba_windows_cmd)" ]; then fail open_file_hidden_start "--hidden 启动后出现非预期窗口"; fi
pass open_file_hidden_start "打开请求场景 --hidden 启动后无可见窗口"

set +e
timeout 15 "$RUNBA_BIN" "$OPEN_ALPHA" --isolated-root "$ISO_OPEN" --profile "$OPEN_PROFILE" \
  >"$WORK/logs/open-file-forward.log" 2>&1
open_forward_code=$?
set -e
[ "$open_forward_code" -eq 0 ] || fail open_file_forward "已有实例真实 CLI 打开请求失败：$(tail -n 3 "$WORK/logs/open-file-forward.log" 2>/dev/null)"
grep -q '已在运行.*已转交打开插件包请求' "$WORK/logs/open-file-forward.log" || \
  fail open_file_forward "CLI 未输出转交提示：$(cat "$WORK/logs/open-file-forward.log")"
pass open_file_forward "真实 CLI 以含空格/中文绝对路径请求已有实例打开 .runba：退出码 0，输出已转交打开插件包请求"

wait_plugin_center_window || fail open_file_center_open "打开请求后插件中心窗口未出现：$(tail -n 8 "$WORK/logs/open-file-app.log" 2>/dev/null)"
open_center_id="$(plugin_center_window_id)"
sleep 2.4
take_shot open-file-confirm || fail open_file_confirm_shot "打开请求确认弹层截图失败"
python3 "$SCRIPT_DIR/market_snapshot.py" check-empty "$ISO_OPEN" \
  >"$WORK/logs/open-file-empty-before.json" 2>"$WORK/logs/open-file-empty-before.err" || \
  fail open_file_preconfirm_no_install "确认前隔离根布局/零安装校验失败：$(cat "$WORK/logs/open-file-empty-before.err" 2>/dev/null)"
pass open_file_center_confirmation "已有实例转发后自动打开独立插件中心窗口 $open_center_id 并进入本地包预检确认弹层，确认前零插件写入：$(tr '\n' ' ' <"$WORK/logs/open-file-empty-before.json")"

set +e
timeout 15 "$RUNBA_BIN" "$OPEN_BETA" --isolated-root "$ISO_OPEN" --profile "$OPEN_PROFILE" \
  >"$WORK/logs/open-file-forward-second.log" 2>&1
open_second_code=$?
set -e
[ "$open_second_code" -eq 0 ] || fail open_file_second_queued "确认弹层期间第二请求转发失败：$(tail -n 3 "$WORK/logs/open-file-forward-second.log" 2>/dev/null)"
grep -q '已在运行.*已转交打开插件包请求' "$WORK/logs/open-file-forward-second.log" || \
  fail open_file_second_queued "第二请求缺少转交提示：$(cat "$WORK/logs/open-file-forward-second.log")"
sleep 0.7
take_shot open-file-queued || fail open_file_second_queued "排队回执截图失败"
queued_diff="$(png_diff_json open-file-confirm open-file-queued)"
if diff_min_change open-file-confirm open-file-queued 20; then
  pass open_file_second_queued "确认弹层期间第二请求经真实 CLI 转交成功、界面出现排队回执（顶栏待打开计数）且未覆盖当前确认：$queued_diff"
else
  soft_fail open_file_second_queued "确认弹层期间第二请求后界面变化不足（可能未显示待打开计数/回执）：$queued_diff"
fi
python3 "$SCRIPT_DIR/market_snapshot.py" check-empty "$ISO_OPEN" \
  >"$WORK/logs/open-file-empty-queued.json" 2>"$WORK/logs/open-file-empty-queued.err" || \
  fail open_file_second_no_install "第二请求到达后隔离根零写入校验失败：$(cat "$WORK/logs/open-file-empty-queued.err" 2>/dev/null)"
pass open_file_second_no_install "第二打开请求排队期间仍零插件写入，未覆盖/自动确认：$(tr '\n' ' ' <"$WORK/logs/open-file-empty-queued.json")"

# 非法后缀与符号链接由共享路径校验在进入 IPC/安装链前拒绝；不改变当前确认弹层与零安装状态。
invalid_txt="$OPEN_DIR/不是插件.txt"
printf 'not a runba package\n' >"$invalid_txt"
set +e
timeout 10 "$RUNBA_BIN" "$invalid_txt" --isolated-root "$ISO_OPEN" --profile "$OPEN_PROFILE" \
  >"$WORK/logs/open-file-invalid-suffix.log" 2>&1
open_invalid_code=$?
set -e
[ "$open_invalid_code" -ne 0 ] || fail open_file_invalid_rejected "错误后缀打开请求未被拒绝"
grep -q '只支持打开 \.runba 插件包文件' "$WORK/logs/open-file-invalid-suffix.log" || \
  fail open_file_invalid_rejected "错误后缀拒绝原因不符：$(cat "$WORK/logs/open-file-invalid-suffix.log")"
ln -s "$OPEN_ALPHA" "$OPEN_DIR/链接 插件.runba"
set +e
timeout 10 "$RUNBA_BIN" "$OPEN_DIR/链接 插件.runba" --isolated-root "$ISO_OPEN" --profile "$OPEN_PROFILE" \
  >"$WORK/logs/open-file-symlink.log" 2>&1
open_symlink_code=$?
set -e
[ "$open_symlink_code" -ne 0 ] || fail open_file_invalid_rejected "符号链接打开请求未被拒绝"
grep -q '符号链接' "$WORK/logs/open-file-symlink.log" || \
  fail open_file_invalid_rejected "符号链接拒绝原因不符：$(cat "$WORK/logs/open-file-symlink.log")"
pass open_file_invalid_rejected "真实 CLI 错误后缀与符号链接 .runba 打开请求均被拒绝（退出码 $open_invalid_code/$open_symlink_code），未进入安装链路"

# Esc 取消当前确认后自动预检队列中的第二包；仅进入确认，不安装任何插件。
combo_raw Escape
sleep 2.4
take_shot open-file-second-confirm || fail open_file_cancel_advances "取消后第二包确认截图失败"
has_plugin_center_window || fail open_file_cancel_advances "取消后插件中心窗口意外关闭"
second_confirm_diff="$(png_diff_json open-file-confirm open-file-second-confirm)"
if diff_min_change open-file-confirm open-file-second-confirm 20; then
  pass open_file_cancel_advances "Esc 取消当前确认未安装并自动推进队列中的 Beta 预检确认：$second_confirm_diff"
else
  soft_fail open_file_cancel_advances "取消并推进第二包确认后界面变化不足：$second_confirm_diff"
fi
python3 "$SCRIPT_DIR/market_snapshot.py" check-empty "$ISO_OPEN" \
  >"$WORK/logs/open-file-empty-cancel.json" 2>"$WORK/logs/open-file-empty-cancel.err" || \
  fail open_file_cancel_no_install "取消确认后隔离根零写入校验失败：$(cat "$WORK/logs/open-file-empty-cancel.err" 2>/dev/null)"
pass open_file_cancel_no_install "取消 Alpha 后未写入任何插件且 Beta 仅进入待确认，不自动安装：$(tr '\n' ' ' <"$WORK/logs/open-file-empty-cancel.json")"

# 取消第二包后，同一 Alpha 路径再次经真实 CLI 请求必须可重试重新进入确认。
combo_raw Escape
sleep 1.0
set +e
timeout 15 "$RUNBA_BIN" "$OPEN_ALPHA" --isolated-root "$ISO_OPEN" --profile "$OPEN_PROFILE" \
  >"$WORK/logs/open-file-forward-retry.log" 2>&1
open_retry_code=$?
set -e
[ "$open_retry_code" -eq 0 ] || fail open_file_cancel_retry "取消后重试打开同路径失败：$(tail -n 3 "$WORK/logs/open-file-forward-retry.log" 2>/dev/null)"
grep -q '已在运行.*已转交打开插件包请求' "$WORK/logs/open-file-forward-retry.log" || \
  fail open_file_cancel_retry "重试请求缺少转交提示：$(cat "$WORK/logs/open-file-forward-retry.log")"
sleep 2.4
take_shot open-file-retry-confirm || fail open_file_cancel_retry "取消后重试确认截图失败"
retry_diff="$(png_diff_json open-file-second-confirm open-file-retry-confirm)"
if diff_min_change open-file-second-confirm open-file-retry-confirm 20; then
  pass open_file_cancel_retry "取消后同一路径再次由真实 CLI 请求重新进入确认弹层且不自动安装：$retry_diff"
else
  soft_fail open_file_cancel_retry "取消后重试同路径界面变化不足：$retry_diff"
fi
python3 "$SCRIPT_DIR/market_snapshot.py" check-empty "$ISO_OPEN" \
  >"$WORK/logs/open-file-empty-retry.json" 2>"$WORK/logs/open-file-empty-retry.err" || \
  fail open_file_cancel_retry "重试确认后隔离根零写入校验失败：$(cat "$WORK/logs/open-file-empty-retry.err" 2>/dev/null)"

"$RUNBA_BIN" quit --profile "$OPEN_PROFILE" || fail open_file_quit "打开请求场景 IPC quit 失败"
if ! wait_pid_bounded "$APP_PID" 10; then fail open_file_quit "打开请求场景 quit 后 10 秒内未退出"; fi
set +e
wait "$APP_PID"
open_quit_code=$?
set -e
APP_PID=""
[ "$open_quit_code" -eq 0 ] || fail open_file_quit "打开请求场景退出码 $open_quit_code"
grep -q '会话已有序退出' "$WORK/logs/open-file-app.log" || fail open_file_quit "缺少有序退出摘要"
grep -q '清理=true' "$WORK/logs/open-file-app.log" || fail open_file_quit "退出清理未通过"
pass open_file_quit "打开请求场景有序退出码 0、清理=true，无残留插件写入"

# 冷启动：新隔离根直接以绝对 .runba 路径启动，不依赖已有实例与 IPC 转发。
ISO_OPEN_COLD="$WORK/iso-open-cold"
OPEN_COLD_PROFILE="p25l-open-cold"
mkdir -p "$ISO_OPEN_COLD"
PROFILE="$OPEN_COLD_PROFILE"
ISO="$ISO_OPEN_COLD"
"$RUNBA_BIN" "$OPEN_ALPHA" --hidden --isolated-root "$ISO_OPEN_COLD" --profile "$OPEN_COLD_PROFILE" --shortcut Ctrl+Alt+Space \
  >"$WORK/logs/open-file-cold.log" 2>&1 &
APP_PID=$!
wait_plugin_center_window || fail open_file_cold_start "冷启动携带 .runba 路径后插件中心窗口未出现：$(tail -n 8 "$WORK/logs/open-file-cold.log" 2>/dev/null)"
cold_center_id="$(plugin_center_window_id)"
sleep 2.4
take_shot open-file-cold-confirm || fail open_file_cold_start "冷启动打开请求确认弹层截图失败"
python3 "$SCRIPT_DIR/market_snapshot.py" check-empty "$ISO_OPEN_COLD" \
  >"$WORK/logs/open-file-empty-cold.json" 2>"$WORK/logs/open-file-empty-cold.err" || \
  fail open_file_cold_start "冷启动确认前零写入校验失败：$(cat "$WORK/logs/open-file-empty-cold.err" 2>/dev/null)"
pass open_file_cold_start "真实 CLI 冷启动携带绝对 .runba 路径自动打开独立插件中心窗口 $cold_center_id 并进入确认弹层，确认前零安装：$(tr '\n' ' ' <"$WORK/logs/open-file-empty-cold.json")"

"$RUNBA_BIN" quit --profile "$OPEN_COLD_PROFILE" || fail open_file_cold_quit "冷启动打开请求场景 quit 失败"
if ! wait_pid_bounded "$APP_PID" 10; then fail open_file_cold_quit "冷启动打开请求场景 quit 后 10 秒内未退出"; fi
set +e
wait "$APP_PID"
cold_quit_code=$?
set -e
APP_PID=""
[ "$cold_quit_code" -eq 0 ] || fail open_file_cold_quit "冷启动打开请求场景退出码 $cold_quit_code"
grep -q '会话已有序退出' "$WORK/logs/open-file-cold.log" || fail open_file_cold_quit "冷启动场景缺少有序退出摘要"
grep -q '清理=true' "$WORK/logs/open-file-cold.log" || fail open_file_cold_quit "冷启动场景退出清理未通过"
pass open_file_cold_quit "冷启动打开请求场景有序退出码 0、清理=true"

python3 - "$WORK/logs/open-file-summary.json" "$OPEN_ALPHA" "$OPEN_BETA" \
  "$open_forward_code" "$open_second_code" "$open_invalid_code" "$open_symlink_code" \
  "$open_retry_code" "$open_quit_code" "$cold_quit_code" <<'PY'
import hashlib, json, os, sys
out, alpha_path, beta_path = sys.argv[1:4]
codes = [int(value) for value in sys.argv[4:]]

# 只保留文件名、大小和摘要，便于对照确认弹层而不泄露运行目录。
def package_info(path):
    data = open(path, 'rb').read()
    return {'fileName': os.path.basename(path), 'size': len(data), 'sha256': hashlib.sha256(data).hexdigest()}

with open(out, 'w', encoding='utf-8') as handle:
    json.dump({
        'alpha': package_info(alpha_path),
        'beta': package_info(beta_path),
        'cliExitCodes': {
            'forward': codes[0],
            'secondQueued': codes[1],
            'invalidSuffix': codes[2],
            'symlink': codes[3],
            'retry': codes[4],
        },
        'x11QuitExitCode': codes[5],
        'coldQuitExitCode': codes[6],
        'confirmationWithoutInstall': True,
        'pathUsesSpacesAndUnicode': True,
    }, handle, ensure_ascii=False, indent=2)
PY

# ---------- 场景 C：用户态临时解包的 CJK 字体渲染 ----------
log "场景 C：用户态临时 Noto Sans CJK 字体渲染"
if [ "$USERLAND_OK" -eq 1 ] && [ -f "$FONT_DIR/NotoSansCJK-Regular.ttc" ]; then
  fc-list :lang=zh >"$WORK/logs/zh-fonts.txt" 2>&1 || true
  zh_font_count="$(wc -l <"$WORK/logs/zh-fonts.txt" | tr -d ' ')"
  if [ "$zh_font_count" -gt 0 ]; then
    pass cjk_font_configured "Fontconfig 临时配置发现 $zh_font_count 个中文字体条目：$(head -n 1 "$WORK/logs/zh-fonts.txt")"
  else
    soft_fail cjk_font_configured "Fontconfig 未发现临时 CJK 字体"
  fi
  ISO_FONT="$WORK/iso-font"
  mkdir -p "$ISO_FONT/apps"
  cp "$WORK/iso-x11/apps/runba-p23-fixture.desktop" "$ISO_FONT/apps/runba-p23-fixture.desktop"
  if run_home_screenshot "p23l-font" "$ISO_FONT" "$WORK/logs/font-app.log" "cjk-home"; then
    if diff_has_change x11-home cjk-home; then
      pass cjk_font_render "CJK 字体启用后首页画面相对无字体基线变化：$(png_diff_json x11-home cjk-home)"
    else
      soft_fail cjk_font_render "CJK 字体配置后页面画面无变化：$(png_diff_json x11-home cjk-home)"
    fi
    pass cjk_home_window "$(python3 "$SCRIPT_DIR/x11_driver.py" details "$(first_window_id)")"
    stop_isolated_app "p23l-font" "$WORK/logs/font-app.log" || true
  else
    soft_fail cjk_font_render "CJK 字体场景启动/截图失败：$(tail -n 4 "$WORK/logs/font-app.log" 2>/dev/null)"
    APP_PID=""
  fi
  unset FONTCONFIG_FILE FONTCONFIG_PATH || true
else
  soft_fail cjk_font_render "用户态字体资产不可用（详见 logs/userland.log）"
fi

# ---------- 场景 D1：原生 Wayland（Weston x11 后端 + Runba 仅 WAYLAND_DISPLAY） ----------
log "场景 D1：原生 Wayland（Weston 合成器 + DISPLAY 清空的 Runba）"
if [ "$USERLAND_OK" -eq 1 ] && [ -x "$WESTON_BIN" ] && [ -x "$WESTON_SHOOTER" ]; then
  WL_RUNTIME="$WORK/wl-runtime"
  WL_SOCKET="p23wayland"
  WL_ISO="$WORK/iso-wayland"
  mkdir -p "$WL_ISO/apps"
  cp "$WORK/iso-x11/apps/runba-p23-fixture.desktop" "$WL_ISO/apps/runba-p23-fixture.desktop"
  if start_weston_x11 "$WL_RUNTIME" "$WL_SOCKET" "$WORK/logs/weston-x11.log"; then
    pass wayland_weston_started "用户态解包 Weston 9.0.0 x11 后端在隔离 Xvfb 启动并监听 $WL_SOCKET"
    sleep 1
    env XDG_RUNTIME_DIR="$WL_RUNTIME" WAYLAND_DISPLAY="$WL_SOCKET" \
      LD_LIBRARY_PATH="$WESTON_ROOT/usr/lib/x86_64-linux-gnu:$WESTON_ROOT/usr/lib/x86_64-linux-gnu/weston" \
      timeout 5 "$WESTON_INFO" >"$WORK/logs/wayland-info.txt" 2>"$WORK/logs/wayland-info.err" || true
    if grep -q "interface: 'wl_seat'" "$WORK/logs/wayland-info.txt" && \
       grep -q "interface: 'xdg_wm_base'" "$WORK/logs/wayland-info.txt"; then
      pass wayland_globals "Weston 公布 wl_seat 与 xdg_wm_base"
    else
      fail wayland_globals "Weston 缺少 wl_seat 或 xdg_wm_base：$(head -n 5 "$WORK/logs/wayland-info.txt" | tr '\n' ' ')"
    fi
    capture_weston_screen "$WL_RUNTIME" "$WL_SOCKET" wayland-before || \
      soft_fail wayland_baseline_screenshot "无法截取仅有 Weston 桌面的隔离基线"
    wl_font_env=()
    if [ -f "$WORK/fonts.conf" ]; then
      wl_font_env=(FONTCONFIG_FILE="$WORK/fonts.conf" FONTCONFIG_PATH="/etc/fonts")
    fi
    env -u DISPLAY HOME="$WORK/home" XDG_CONFIG_HOME="$WORK/config" XDG_DATA_HOME="$WORK/data" \
      XDG_CACHE_HOME="$WORK/cache" XDG_STATE_HOME="$WORK/state" XDG_RUNTIME_DIR="$WL_RUNTIME" \
      XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY="$WL_SOCKET" "${wl_font_env[@]}" \
      "$RUNBA_BIN" start --hidden --isolated-root "$WL_ISO" --profile p23l-wayland --shortcut Alt+Space \
      >"$WORK/logs/wayland-app.log" 2>&1 &
    WAYLAND_APP_PID=$!
    wl_toggled=0
    for _ in $(seq 1 60); do
      if env -u DISPLAY HOME="$WORK/home" XDG_RUNTIME_DIR="$WL_RUNTIME" \
        XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY="$WL_SOCKET" \
        "$RUNBA_BIN" toggle --profile p23l-wayland >/dev/null 2>&1; then wl_toggled=1; break; fi
      kill -0 "$WAYLAND_APP_PID" 2>/dev/null || break
      sleep 0.2
    done
    if [ "$wl_toggled" -eq 1 ] && kill -0 "$WAYLAND_APP_PID" 2>/dev/null; then
      pass wayland_ipc_show "原生 Wayland 会话 IPC toggle 成功且进程存活"
    else
      soft_fail wayland_ipc_show "原生 Wayland toggle 失败：$(tail -n 8 "$WORK/logs/wayland-app.log" 2>/dev/null)"
    fi
    sleep 1.5
    env -u DISPLAY HOME="$WORK/home" XDG_RUNTIME_DIR="$WL_RUNTIME" XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY="$WL_SOCKET" \
      "$RUNBA_BIN" toggle --profile p23l-wayland >/dev/null 2>&1 || true
    sleep 0.7
    env -u DISPLAY HOME="$WORK/home" XDG_RUNTIME_DIR="$WL_RUNTIME" XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY="$WL_SOCKET" \
      "$RUNBA_BIN" toggle --profile p23l-wayland >/dev/null 2>&1 || true
    sleep 1.2
    if capture_weston_screen "$WL_RUNTIME" "$WL_SOCKET" wayland-weston && \
       [ -f "$WORK/shots/wayland-before.png" ] && diff_min_change wayland-before wayland-weston 10000; then
      pass wayland_render_screenshot "DISPLAY 未设置，Weston 独立截图与空桌面相比出现 Runba 窗口：$(png_diff_json wayland-before wayland-weston)"
    else
      soft_fail wayland_render_screenshot "Weston 窗口截图缺失或与空桌面变化不足：$(tail -n 3 "$WORK/logs/wayland-weston-shot.err" 2>/dev/null)"
    fi
    # 在原生 Wayland 会话中经 Unix IPC 转发真实 .runba 打开请求；截图与零写入
    # 共同证明可见结果，进程环境禁止 DISPLAY 回退，也不启用协议追踪。
    wl_open_log="$WORK/logs/wayland-open-forward.log"
    set +e
    env -u DISPLAY HOME="$WORK/home" XDG_CONFIG_HOME="$WORK/config" XDG_DATA_HOME="$WORK/data" \
      XDG_CACHE_HOME="$WORK/cache" XDG_STATE_HOME="$WORK/state" XDG_RUNTIME_DIR="$WL_RUNTIME" \
      XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY="$WL_SOCKET" \
      timeout 15 "$RUNBA_BIN" "$OPEN_ALPHA" --isolated-root "$WL_ISO" --profile p23l-wayland \
      >"$wl_open_log" 2>&1
    wl_open_code=$?
    set -e
    if [ "$wl_open_code" -eq 0 ] && grep -q '已转交打开插件包请求' "$wl_open_log"; then
      pass wayland_open_file_forward "原生 Wayland 会话经 Unix IPC 转交含空格/中文的真实 .runba 打开请求：退出码 0"
    else
      soft_fail wayland_open_file_forward "原生 Wayland 打开请求转发失败：code=$wl_open_code log=$(tail -n 3 "$wl_open_log" 2>/dev/null | tr '\n' ' ')"
    fi
    sleep 2.4
    wl_open_diff='{}'
    if capture_weston_screen "$WL_RUNTIME" "$WL_SOCKET" wayland-open-file && \
       [ -f "$WORK/shots/wayland-weston.png" ]; then
      wl_open_diff="$(png_diff_json wayland-weston wayland-open-file || echo '{}')"
    fi
    if [ "$wl_open_code" -eq 0 ] && pid_alive "$WAYLAND_APP_PID" && \
       ! grep -q 'panicked' "$WORK/logs/wayland-app.log" && \
       [ -f "$WORK/shots/wayland-open-file.png" ] && \
       [ -f "$WORK/shots/wayland-weston.png" ] && \
       diff_min_change wayland-weston wayland-open-file 10000; then
      if python3 "$SCRIPT_DIR/market_snapshot.py" check-empty "$WL_ISO" \
        >"$WORK/logs/wayland-open-empty.json" 2>"$WORK/logs/wayland-open-empty.err"; then
        pass wayland_open_file_center "原生 Wayland 转发打开后界面发生大面积变化，确认前隔离根零插件写入：diff=$wl_open_diff empty=$(tr '\n' ' ' <"$WORK/logs/wayland-open-empty.json")"
      else
        soft_fail wayland_open_file_center "原生 Wayland 打开请求后隔离根校验失败：$(cat "$WORK/logs/wayland-open-empty.err" 2>/dev/null)"
      fi
    else
      soft_fail wayland_open_file_center "原生 Wayland 打开请求后截图变化不足或进程异常：code=$wl_open_code diff=$wl_open_diff"
    fi
    python3 - "$WORK/logs/wayland-open-file.json" "$wl_open_code" "$wl_open_diff" <<'PY'
import json, sys
out, code, diff = sys.argv[1:4]
try:
    parsed_diff = json.loads(diff)
except Exception:
    parsed_diff = {}
with open(out, 'w', encoding='utf-8') as handle:
    json.dump({
        'forwardExitCode': int(code),
        'screenshotDiff': parsed_diff,
        'nativeWaylandOpenRequest': True,
        'protocolTracing': False,
    }, handle, ensure_ascii=False, indent=2)
PY
    env -u DISPLAY HOME="$WORK/home" XDG_RUNTIME_DIR="$WL_RUNTIME" XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY="$WL_SOCKET" \
      "$RUNBA_BIN" quit --profile p23l-wayland >/dev/null 2>&1 || true
    if wait_pid_bounded "$WAYLAND_APP_PID" 10; then
      set +e
      wait "$WAYLAND_APP_PID"
      wl_quit_code=$?
      set -e
      WAYLAND_APP_PID=""
      if [ "$wl_quit_code" -eq 0 ] && grep -q '会话已有序退出' "$WORK/logs/wayland-app.log" && grep -q '清理=true' "$WORK/logs/wayland-app.log"; then
        pass wayland_quit "原生 Wayland 会话有序退出且清理=true"
      else
        soft_fail wayland_quit "原生 Wayland 退出摘要缺失或退出码非 0：$(tail -n 5 "$WORK/logs/wayland-app.log" 2>/dev/null)"
      fi
    else
      soft_fail wayland_quit "原生 Wayland 退出 10 秒内未完成"
      terminate_owned_pid "$WAYLAND_APP_PID"
      WAYLAND_APP_PID=""
    fi
    # 在同一私有合成器上复用已装六包的隔离根，打开文件的零安装检查保持独立。
    . "$SCRIPT_DIR/wayland_market.sh"
    run_wayland_market
  else
    soft_fail wayland_weston_started "用户态 Weston x11 后端启动失败：$(tail -n 5 "$WORK/logs/weston-x11.log" 2>/dev/null)"
  fi
  terminate_owned_pid "$WESTON_PID"
  WESTON_PID=""
else
  soft_fail wayland_weston_started "用户态 Weston 资产生成失败（详见 logs/userland.log）"
fi

# ---------- 场景 D2：Weston headless 无 wl_seat 原生 Wayland 回归 ----------
log "场景 D2：Weston headless（无 wl_seat）原生 Wayland 回归"
if [ "$USERLAND_OK" -eq 1 ] && [ -x "$WESTON_BIN" ]; then
  HL_RUNTIME="$WORK/wl-headless-runtime"
  HL_SOCKET="p23headless"
  HL_ISO="$WORK/iso-wayland-headless"
  mkdir -p "$HL_ISO/apps"
  if start_weston_headless "$HL_RUNTIME" "$HL_SOCKET" "$WORK/logs/weston-headless.log"; then
    pass wayland_headless_started "用户态 Weston 9.0.0 headless 后端启动并监听 $HL_SOCKET"
    sleep 1
    if ! env -u DISPLAY XDG_RUNTIME_DIR="$HL_RUNTIME" WAYLAND_DISPLAY="$HL_SOCKET" \
      LD_LIBRARY_PATH="$WESTON_ROOT/usr/lib/x86_64-linux-gnu:$WESTON_ROOT/usr/lib/x86_64-linux-gnu/weston" \
      timeout 5 "$WESTON_INFO" >"$WORK/logs/wayland-headless-info.txt" 2>"$WORK/logs/wayland-headless-info.err" || \
      ! grep -q "interface: 'xdg_wm_base'" "$WORK/logs/wayland-headless-info.txt"; then
      fail wayland_headless_no_seat "无有效合成器接口清单，无法验证无 seat 路径"
    elif grep -q "interface: 'wl_seat'" "$WORK/logs/wayland-headless-info.txt"; then
      soft_fail wayland_headless_no_seat "Weston headless 意外公布 wl_seat，无法验证无 seat 路径"
    else
      pass wayland_headless_no_seat "Weston headless 未公布 wl_seat，确认进入无 seat 原生 Wayland 路径"
    fi
    capture_weston_screen "$HL_RUNTIME" "$HL_SOCKET" wayland-headless-before || \
      soft_fail wayland_headless_baseline "无法截取 headless Weston 基线"
    wl_font_env=()
    if [ -f "$WORK/fonts.conf" ]; then
      wl_font_env=(FONTCONFIG_FILE="$WORK/fonts.conf" FONTCONFIG_PATH="/etc/fonts")
    fi
    env -u DISPLAY HOME="$WORK/home" XDG_CONFIG_HOME="$WORK/config" XDG_DATA_HOME="$WORK/data" \
      XDG_CACHE_HOME="$WORK/cache" XDG_STATE_HOME="$WORK/state" XDG_RUNTIME_DIR="$HL_RUNTIME" \
      XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY="$HL_SOCKET" "${wl_font_env[@]}" \
      "$RUNBA_BIN" start --hidden --isolated-root "$HL_ISO" --profile p23l-wayland-headless --shortcut Alt+Space \
      >"$WORK/logs/wayland-headless-app.log" 2>&1 &
    WAYLAND_APP_PID=$!
    hl_toggled=0
    for _ in $(seq 1 60); do
      if env -u DISPLAY HOME="$WORK/home" XDG_RUNTIME_DIR="$HL_RUNTIME" XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY="$HL_SOCKET" \
        "$RUNBA_BIN" toggle --profile p23l-wayland-headless >/dev/null 2>&1; then hl_toggled=1; break; fi
      pid_alive "$WAYLAND_APP_PID" || break
      sleep 0.2
    done
    sleep 1.5
    if ! pid_alive "$WAYLAND_APP_PID"; then
      soft_fail wayland_headless_no_panic "无 wl_seat 下 Runba 进程提前退出：$(grep -E 'panicked|错误|error|fatal' "$WORK/logs/wayland-headless-app.log" | tail -n 4 | tr '\n' ' ')"
    elif grep -q 'panicked' "$WORK/logs/wayland-headless-app.log"; then
      soft_fail wayland_headless_no_panic "无 wl_seat 下 Runba 日志出现 panic：$(grep -n 'panicked' "$WORK/logs/wayland-headless-app.log" | tail -n 2 | tr '\n' ' ')"
    else
      pass wayland_headless_no_panic "无 wl_seat 下 Runba 未 panic 且进程存活"
    fi
    if [ "$hl_toggled" -eq 1 ] && pid_alive "$WAYLAND_APP_PID"; then
      pass wayland_headless_ipc_show "无 wl_seat 下 IPC toggle 成功且进程存活"
    else
      soft_fail wayland_headless_ipc_show "无 wl_seat 下 IPC toggle 失败：$(tail -n 6 "$WORK/logs/wayland-headless-app.log" 2>/dev/null | tr '\n' ' ')"
    fi
    if capture_weston_screen "$HL_RUNTIME" "$HL_SOCKET" wayland-headless-visible && \
       [ -f "$WORK/shots/wayland-headless-before.png" ] && \
       diff_min_change wayland-headless-before wayland-headless-visible 10000 && \
       ! grep -q 'panicked' "$WORK/logs/wayland-headless-app.log"; then
      pass wayland_headless_native_surface "无 wl_seat 且 DISPLAY 未设置时，截图确认窗口渲染：$(png_diff_json wayland-headless-before wayland-headless-visible)"
    else
      soft_fail wayland_headless_native_surface "无 wl_seat 时无法通过隔离屏幕截图确认窗口渲染"
    fi
    if pid_alive "$WAYLAND_APP_PID"; then
      env -u DISPLAY HOME="$WORK/home" XDG_RUNTIME_DIR="$HL_RUNTIME" XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY="$HL_SOCKET" \
        "$RUNBA_BIN" quit --profile p23l-wayland-headless >/dev/null 2>&1 || true
      if wait_pid_bounded "$WAYLAND_APP_PID" 10; then
        set +e
        wait "$WAYLAND_APP_PID"
        hl_exit=$?
        set -e
        WAYLAND_APP_PID=""
        if [ "$hl_exit" -eq 0 ] && grep -q '会话已有序退出' "$WORK/logs/wayland-headless-app.log" && grep -q '清理=true' "$WORK/logs/wayland-headless-app.log"; then
          pass wayland_headless_quit "无 wl_seat 原生 Wayland 会话有序退出且清理=true"
        else
          soft_fail wayland_headless_quit "无 wl_seat 原生 Wayland 退出摘要缺失或退出码非 0：$(tail -n 5 "$WORK/logs/wayland-headless-app.log" 2>/dev/null)"
        fi
      else
        soft_fail wayland_headless_quit "无 wl_seat 原生 Wayland 退出 10 秒内未完成"
        terminate_owned_pid "$WAYLAND_APP_PID"
        WAYLAND_APP_PID=""
      fi
    fi
  else
    soft_fail wayland_headless_started "Weston headless 启动失败：$(tail -n 5 "$WORK/logs/weston-headless.log" 2>/dev/null)"
  fi
  terminate_owned_pid "$WESTON_PID"
  WESTON_PID=""
else
  soft_fail wayland_headless_started "用户态 Weston 资产不可用"
fi

# ---------- 证据归档（保留 release 三件、可增量 target 与用户态资产） ----------
mkdir -p "$EVIDENCE_DIR/screenshots"
[ -z "$(find "$EVIDENCE_DIR/screenshots" -mindepth 1 -maxdepth 1 -print -quit)" ] || fail evidence_exists "证据目录已使用，请指定新的 P23_EVIDENCE_DIR"
for shot in x11-home x11-raw-focus x11-search x11-reopen x11-esc-clear x11-esc-retype \
  plugin-home plugin-instant plugin-panel plugin-panel-escape plugin-worksheet \
  plugin-panel-command plugin-panel-command-back plugin-panel-command-type \
  official-market-center official-market-confirm official-market-installed \
  official-market-offline-home official-market-offline-instant official-market-offline-center \
  official-market-panel-clipboard official-market-panel-code-helper \
  official-market-panel-json-editor official-market-panel-password official-market-panel-qrcode \
  official-market-panel-{clipboard,code-helper,json-editor,password,qrcode}-search \
  open-file-confirm open-file-queued open-file-second-confirm open-file-retry-confirm open-file-cold-confirm \
  cjk-home wayland-before wayland-weston wayland-open-file wayland-headless-before wayland-headless-visible \
  wayland-market-home wayland-market-{calculator,clipboard,code-helper,json-editor,password,qrcode}-{search,panel,back}; do
  if [ -f "$WORK/shots/$shot.png" ]; then
    cp "$WORK/shots/$shot.png" "$EVIDENCE_DIR/screenshots/$shot.png"
  fi
done
# 证据文本同样替换隔离绝对目录，避免报告/摘要泄漏无关机器路径。
sed -e "s|$ASSET_DIR|<assets>|g" -e "s|$WORK|<work>|g" \
  "$WORK/logs/zh-fonts.txt" >"$EVIDENCE_DIR/zh-fonts.txt" 2>/dev/null || true
sed -e "s|$WORK|<work>|g" -e "s|$ASSET_DIR|<assets>|g" \
  "$WORK/logs/wayland-info.txt" >"$EVIDENCE_DIR/wayland-info.txt" 2>/dev/null || true
sed -e "s|$WORK|<work>|g" -e "s|$ASSET_DIR|<assets>|g" \
  "$WORK/logs/wayland-headless-info.txt" >"$EVIDENCE_DIR/wayland-headless-info.txt" 2>/dev/null || true
python3 - "$EVIDENCE_DIR/report.json" "$CHECKS_FILE" "$WORK" "$TARGET_DIR" "$CARGO_HOME_TMP" "$ASSET_DIR" \
  "$git_head" "$git_dirty_count" "$runba_sha" "$host_sha" "$worker_sha" "$seed_sha" "$plugin_sha" \
  "$node_version" "$rustc_version" "$SMOKE_FILE" <<'PY'
import hashlib, json, os, re, sys
out, checks_file, work, target, cargo_home, asset, head, dirty, runba_sha, host_sha, worker_sha, seed_sha, plugin_sha, node_version, rustc_version, smoke_file = sys.argv[1:17]
checks=[]
with open(checks_file,encoding='utf-8') as f:
    for line in f:
        parts=line.rstrip('\n').split('\t',2)
        if len(parts)==3:
            checks.append({'id':parts[0],'status':parts[1],'detail':parts[2]})
try:
    smoke=open(smoke_file,encoding='utf-8').read().strip()
except OSError:
    smoke='missing'

shots={}
sdir=os.path.join(os.path.dirname(out),'screenshots')
if os.path.isdir(sdir):
    for name in sorted(os.listdir(sdir)):
        p=os.path.join(sdir,name)
        if os.path.isfile(p):
            data=open(p,'rb').read()
            shots[name]={'bytes':len(data),'sha256':hashlib.sha256(data).hexdigest()}
def tail(path, n=10):
    try:
        lines=open(path,encoding='utf-8',errors='replace').read().splitlines()
        return lines[-n:]
    except OSError:
        return []
def read_json(path):
    try: return json.load(open(path,encoding='utf-8'))
    except Exception: return None

# 验收报告只保留相对语义位置；替换本次隔离目录、主仓/插件仓、构建与用户缓存前缀，
# 防止运行日志或依赖摘要把机器绝对路径带入可提交证据。
replacements = sorted({
    work: '<work>', target: '<target>', cargo_home: '<cargo-home>', asset: '<assets>',
    '/mnt/c/kong/personal-projects/runba/code/runba-plugins': '<plugins-repo>',
    '/mnt/c/kong/personal-projects/runba/code/runba-market': '<market-repo>',
    '/mnt/c/kong/personal-projects/runba/code/runba': '<repo>',
    '/mnt/c/Users/24052': '<host-home>',
    '/root/.nvm': '<node-home>', '/root/.rustup': '<rustup-home>', '/root/.cargo': '<cargo-cache>',
}.items(), key=lambda item: -len(item[0]))
def scrub(value):
    if isinstance(value, str):
        for old, new in replacements:
            if old:
                value = value.replace(old, new)
        value = re.sub(r'/var/tmp/runba-p23[^\s"\'<>]*', '<p23-temp>', value)
        value = re.sub(r'/tmp/runba-p23[^\s"\'<>]*', '<work>', value)
        value = re.sub(r'/root/[^\s"\'<>]+', '<root-path>', value)
        value = re.sub(r'/mnt/[a-z]/[^\s"\'<>]+', '<mounted-path>', value)
        return value
    if isinstance(value, list):
        return [scrub(item) for item in value]
    if isinstance(value, dict):
        return {key: scrub(item) for key, item in value.items()}
    return value

summary = scrub(read_json(os.path.join(work,'logs','userland-summary.json')))
if summary is not None:
    with open(os.path.join(os.path.dirname(out),'userland-summary.json'),'w',encoding='utf-8') as handle:
        json.dump(summary, handle, ensure_ascii=False, indent=2)
market_info = read_json(os.path.join(work,'logs','market-info.json')) or {}
market_artifacts = read_json(os.path.join(work,'logs','market-artifacts.json'))
open_file = scrub({
    'summary': read_json(os.path.join(work,'logs','open-file-summary.json')),
    'wayland': read_json(os.path.join(work,'logs','wayland-open-file.json')),
})
market_public = {
    key: market_info[key]
    for key in ('sequence','pluginOrder','catalogSha256','signatureSha256','fileCount','bytes','digest','packages')
    if key in market_info
}
try:
    market_zip_sha = open(os.path.join(work,'logs','market-zip-sha.txt'), encoding='utf-8').read().strip()
except OSError:
    market_zip_sha = None
official_market = scrub({
    'zipSha256': market_zip_sha,
    'layout': 'P24k6 artifacts/ + /packages/ 映射',
    'artifactsVerified': market_artifacts,
    'snapshot': market_public,
    'cache': read_json(os.path.join(work,'logs','market-cache-after-install.json')),
    'install': read_json(os.path.join(work,'logs','market-install.json')),
    'offlineInstall': read_json(os.path.join(work,'logs','market-offline-install.json')),
})
report={
  # 同一脚本可在不同派工中复用，避免将新工作树的实测报告误标为旧候选。
  'task':os.environ.get('P25_LINUX_TASK', 'P25linuxUX') + ' Linux x64 (sequence 2, six 1.0.1 packages, X11 and Wayland)',
  'gitHead':head,
  'gitDirtyEntries':int(dirty),
  'build':{
    'profile':'release','rustc':rustc_version,
    'origin':'isolated-dpkg' if os.environ.get('P23_INSTALLED_DIR') else 'cargo-release',
    'retainedForPackaging':['runba','runba-plugin-host','runba-script-worker'],
  },
  'binaries':{
    'runba':{'path':'release/runba','sha256':runba_sha},
    'runba-plugin-host':{'path':'release/runba-plugin-host','sha256':host_sha},
    'runba-script-worker':{'path':'release/runba-script-worker','sha256':worker_sha},
    'runba-p23-seed-market':{'path':'release/runba-p23-seed-market','sha256':seed_sha},
  },
  'pluginPackage':{'id':'runba.calculator','version':read_json(os.path.join(work,'logs','seed-info.json'))['packages']['runba.calculator']['version'],'sha256':plugin_sha},
  'officialMarket':official_market,
  'openFile':open_file,
  'environment':{
    'display':os.environ.get('DISPLAY'),'wm':'openbox','node':node_version,
    'wayland':'userland weston 9.0.0 (x11 backend on isolated Xvfb; headless no-seat path verified)',
    'font':'userland extracted fonts-noto-cjk (Ubuntu jammy signed package verified by sha256)',
  },
  'userlandAssets':summary,
  'smoke':smoke,
  'checks':checks,
  'passed':sum(1 for c in checks if c['status']=='PASS'),
  'failed':sum(1 for c in checks if c['status']=='FAIL'),
  'screenshots':shots,
  'appLogTails':{
    'x11':tail(os.path.join(work,'logs','x11-app.log')),
    'plugin':tail(os.path.join(work,'logs','plugin-app.log')),
    'font':tail(os.path.join(work,'logs','font-app.log')),
    'wayland':tail(os.path.join(work,'logs','wayland-app.log')),
    'waylandHeadless':tail(os.path.join(work,'logs','wayland-headless-app.log')),
    'market':tail(os.path.join(work,'logs','market-app.log')),
    'marketOffline':tail(os.path.join(work,'logs','market-offline-app.log')),
    'openFile':tail(os.path.join(work,'logs','open-file-app.log')),
    'openFileCold':tail(os.path.join(work,'logs','open-file-cold.log')),
  },
}
report = scrub(report)
with open(out,'w',encoding='utf-8') as handle:
    json.dump(report, handle, ensure_ascii=False, indent=2)
print(f"report={out} passed={report['passed']} failed={report['failed']}")
PY

SUCCESS=1
pass_count="$(grep -c $'\tPASS\t' "$CHECKS_FILE" || true)"
fail_count="$(grep -c $'\tFAIL\t' "$CHECKS_FILE" || true)"
log "检查完成：通过 $pass_count 项，失败 $fail_count 项"
if [ "$fail_count" -gt 0 ]; then
  exit 1
fi
