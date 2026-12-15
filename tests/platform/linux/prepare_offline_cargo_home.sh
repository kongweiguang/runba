#!/usr/bin/env bash
# @author kongweiguang
# 为 WSL 离线 Linux 构建组装临时 CARGO_HOME：索引复制 Windows 既有缓存，
# 源码与 .crate 用符号链接合并两处只读缓存，补齐 P22 锁文件新增的 265 个 crate，
# 不联网、不改 /root/.cargo 或 Windows 用户缓存，也不改仓库 Cargo.lock。
# 为什么不用 vendor 目录：当前 cargo 全局缓存的 registry/src 没有 .cargo-checksum.json，
# 逐 crate 复制/生成校验清单既慢又扩大磁盘占用；符号链接复用既有源码最小且可清理。
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=cache_guard.sh
. "$SCRIPT_DIR/cache_guard.sh"
if [ "$#" -ge 1 ]; then
  TARGET_HOME="$1"
else
  # 默认每次创建新的唯一临时目录，避免两个并发复跑共享固定 CARGO_HOME。
  TARGET_HOME="$(mktemp -d /tmp/runba-p23-cargo-home-XXXXXX)"
fi
WSL_HOME="${WSL_CARGO_HOME:-/root/.cargo}"
WIN_HOME="${WIN_CARGO_HOME:-/mnt/c/Users/24052/.cargo}"

# 只允许清理专用 P23 临时 CARGO_HOME；共享根 /var/tmp/runba-p23l2 本身或 target
# 等其它目录传入时立即拒绝，防止 rm -rf 越界删除保留的构建缓存。
p23_require_dedicated_path "$TARGET_HOME" "CARGO_HOME"
REAL_TARGET="$(realpath -m -- "$TARGET_HOME")"
case "$REAL_TARGET" in
  /var/tmp/runba-p23l2/cargo-home) ;;
  /var/tmp/runba-p23l2/*)
    echo "拒绝清理共享根内非 cargo-home 目录：$REAL_TARGET" >&2
    exit 1
    ;;
  /tmp/runba-p23*|/var/tmp/runba-p23*) ;;
  *)
    echo "拒绝清理非专用 CARGO_HOME：$REAL_TARGET" >&2
    exit 1
    ;;
esac
LOCK_FILE="${REAL_TARGET%/}.lock"
exec 9>"$LOCK_FILE"
if ! flock -n 9; then
  echo "CARGO_HOME 正在被另一个进程准备：$TARGET_HOME" >&2
  exit 1
fi

rm -rf -- "$REAL_TARGET"
mkdir -p "$REAL_TARGET/registry/src" "$REAL_TARGET/registry/cache"

# 稀疏索引只读取锁定元数据；从 Windows 缓存复制包含 serde 1.0.230 的完整索引，
# 避免符号链接被 cargo 意外写入用户目录。
cp -a "$WIN_HOME/registry/index" "$TARGET_HOME/registry/index"

python3 - "$WSL_HOME" "$WIN_HOME" "$TARGET_HOME" <<'PY'
import os, sys
wsl_home, win_home, target_home = sys.argv[1:4]
for kind in ('src', 'cache'):
    roots = [
        os.path.join(wsl_home, 'registry', kind),
        os.path.join(win_home, 'registry', kind),
    ]
    links = 0
    buckets = set()
    for root in roots:
        if not os.path.isdir(root):
            continue
        buckets.update(os.listdir(root))
    for bucket in sorted(buckets):
        dst_dir = os.path.join(target_home, 'registry', kind, bucket)
        os.makedirs(dst_dir, exist_ok=True)
        for root in roots:
            src_dir = os.path.join(root, bucket)
            if not os.path.isdir(src_dir):
                continue
            for name in os.listdir(src_dir):
                src = os.path.join(src_dir, name)
                dst = os.path.join(dst_dir, name)
                if os.path.lexists(dst):
                    continue
                os.symlink(src, dst)
                links += 1
    print(f"linked_{kind}={links}")
PY
echo "cargo_home=$TARGET_HOME"
