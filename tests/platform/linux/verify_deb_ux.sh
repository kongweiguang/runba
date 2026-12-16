#!/usr/bin/env bash
# @author kongweiguang
# 复用发行验收的 DEB 检查与真实 dpkg 故障注入，避免为安装版伪造 AppImage。
# 参数是本次独立构建的目录名，其中 bin/ 为三件副本，deb/ 为本地未签名安装包。
set -euo pipefail
cd "$(dirname "$0")/../../.."
repo="$PWD"
linux_tests="$repo/tests/platform/linux"
. "$linux_tests/cache_guard.sh"
p23_acquire_shared_lock
[[ ${1:-} =~ ^p25ux-[[:alnum:]]{6}$ ]] || { echo '需要 p25ux-XXXXXX 隔离构建编号' >&2; exit 2; }
candidate="$P23_SHARED_ROOT_DEFAULT/$1"
[ "$(realpath -e "$candidate")" = "$candidate" ] || exit 1
# dpkg 依赖 sbin 中现装的 ldconfig 和 start-stop-daemon，PATH 只在子进程生效。
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin RUSTUP_AUTO_INSTALL=0 CARGO_NET_OFFLINE=true PYTHONDONTWRITEBYTECODE=1
unset DISPLAY WAYLAND_DISPLAY WAYLAND_DEBUG DBUS_SESSION_BUS_ADDRESS XAUTHORITY
# 现有 verify-release 的 main 强制检查两种包。仅载入其定义，若入口改变则停止，
# 防止无意执行该入口或使用它的历史报告（含 AppImage 及旧版任务声明）。
verifier="$repo/packaging/linux/tests/verify-release.sh"
[ "$(tail -n 1 "$verifier")" = 'main "$@"' ] || { echo '需复核发行验收入口' >&2; exit 1; }
# shellcheck disable=SC1090
source <(head -n -1 "$verifier")
WORK="$(mktemp -d "$P23_SHARED_ROOT_DEFAULT/p25ux-XXXXXX")"
out="$repo/target/p25linuxUX/$1/${WORK##*/}"
mkdir -p "$out" "$WORK/evidence" "$WORK/logs" "$WORK/home" "$WORK/tmp" "$WORK/runtime"
chmod 700 "$WORK/runtime"
export HOME="$WORK/home" TMPDIR="$WORK/tmp" XDG_RUNTIME_DIR="$WORK/runtime" XDG_CONFIG_HOME="$WORK/config" \
  XDG_DATA_HOME="$WORK/data" XDG_CACHE_HOME="$WORK/cache" XDG_STATE_HOME="$WORK/state" XDG_DATA_DIRS="$WORK/share"
CHECKS_FILE="$WORK/checks.tsv"
: >"$CHECKS_FILE"
parse_and_check "$candidate/deb" 0.1.0 x64 "$candidate/bin"
name="${DEB_FILE##*/}"
[ "$(find "$DIST_DIR" -mindepth 1 -maxdepth 1 | wc -l)" -eq 3 ]
[ -f "$DEB_FILE" ] && [ ! -L "$DEB_FILE" ] || exit 1
(cd "$DIST_DIR" && sha256sum "$name" | cmp - SHA256SUMS && cmp SHA256SUMS "$name.sha256" && sha256sum -c SHA256SUMS)
pass deb_only "x64 安装版三文件一致，$(sha256sum "$DEB_FILE" | cut -d' ' -f1)"
extract_and_check_deb
verify_payload_binaries deb "$WORK/deb-root" usr/lib/runba
run_smoke_check deb "$WORK/deb-root/usr/bin/runba"
start_virtual_display
setup_isolated_dpkg
install_isolated_deb
stop_virtual_display
# GUI 使用同一份已安装程序与不同 Test 数据根，避免更改升级/卸载数据哨兵；
# 即使 GUI 失败，也收集本次 DEB 数据保留及故障恢复的独立实测结果。
gui_rc=0
P23_INSTALLED_DIR="$DPKG_ROOT/usr/lib/runba" P23_REPO="$repo" P23_EVIDENCE_DIR="$out/gui" \
  bash "$linux_tests/run_p23_linux.sh" >"$WORK/logs/gui.log" 2>&1 || gui_rc=$?
grep -E 'FAIL |检查完成|工作目录保留|场景 [A-F]' "$WORK/logs/gui.log" || true
if [ "$gui_rc" -ne 0 ]; then tail -n 6 "$WORK/logs/gui.log" >&2; fi
run_dpkg_lifecycle
purge_and_verify_isolated_deb
audit_isolated_dpkg
# 只归档本次实测字段。隔离目录前缀在日志、报告、运行证据中均以占位符代替。
python3 - "$WORK" "$out" "$DEB_FILE" "$gui_rc" "$repo" <<'PY'
import hashlib, json, os, re, sys
from pathlib import Path
work, out, deb = map(Path, sys.argv[1:4])
evidence = work / 'evidence'

# 故障注入和恢复的真实退出码及状态须分开保留，便于识别中途失败后错误的成功声明。
def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

# 仅写相对位置，不把本机目录、构建缓存或随机用户路径带入可交接证据。
def scrub(value):
    value = value.replace(str(work), '<work>').replace(sys.argv[5], '<repo>')
    return re.sub(r'/var/tmp/runba-p23l2/[^/\s]+', '<isolated>', value)

checks = [dict(zip(('id','status','detail'), scrub(line).split('\t', 2))) for line in (work/'checks.tsv').read_text().splitlines()]
report = {
    # 与 GUI 报告共用本轮任务号，防止跨轮归档时混入旧标识。
    'task': os.environ.get('P25_LINUX_TASK', 'P25linuxUX'), 'unsigned': True, 'arch': 'amd64', 'name': deb.name,
    'sha256': digest(deb), 'bytes': deb.stat().st_size, 'guiExitCode': int(sys.argv[4]),
    'checks': checks, 'passed': sum(c['status']=='PASS' for c in checks), 'failed': sum(c['status']=='FAIL' for c in checks),
    'binaries': {line.split('\t')[0]: line.split('\t')[1] for line in (evidence/'payload-deb.tsv').read_text().splitlines()},
    'dpkgExitCodes': {p.stem: int(p.read_text()) for p in sorted(evidence.glob('dpkg-*.rc'))},
    'isolatedData': {p.stem: digest(p) for p in sorted(evidence.glob('user-data-*.txt'))},
    'systemTouchpointsUnchanged': digest(evidence/'system-before.txt') == digest(evidence/'system-after.txt'),
    'scope': 'private dpkg root, force-depends, desktop cache shims, derived upgrade/failure packages',
}
(out/'deb.json').write_text(json.dumps(report, ensure_ascii=False, indent=2)+'\n')
for name in ('deb-meta.txt', 'dpkg-audit.txt', 'dpkg-fault-state.txt', 'dpkg-recovery-state.txt', 'dpkg-partial-state.txt', 'payload-deb.tsv'):
    (out/name).write_text(scrub((evidence/name).read_text()))
print('DEB',report['passed'],'passed',report['failed'],'failed', 'GUI exit',report['guiExitCode'])
PY
bash "$linux_tests/ux_source_hash.sh" >"$out/source.after"
echo "evidence=target/p25linuxUX/$1/${WORK##*/}"
cmp "$out/../source.built" "$out/source.after" || { echo '构建后源码已变化，请重新增量验证' >&2; exit 1; }
[ "$gui_rc" -eq 0 ] || exit "$gui_rc"
SUCCESS=1
