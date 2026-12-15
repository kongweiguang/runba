#!/usr/bin/env bash
# @author kongweiguang
# P23l3 共享缓存与临时路径守卫：复用 /var/tmp/runba-p23l2 前核验任务归属标记并加
# flock 独占锁，避免并行验收互相覆盖 target/CARGO_HOME 或删除对方缓存；所有可删除
# 路径必须落在专用临时前缀内，防止异常环境变量指向系统目录或共享根。
P23_SHARED_ROOT_DEFAULT="/var/tmp/runba-p23l2"
P23_SHARED_OWNER="runba-p23l3-linux"

# 校验路径处于专用 P23 临时前缀内且不是危险根目录；只做路径检查，不创建或删除。
p23_require_dedicated_path() {
  local path="$1" label="${2:-路径}"
  if [ -z "$path" ]; then
    echo "$label 不能为空" >&2
    return 1
  fi
  if [ -L "$path" ]; then
    echo "$label 不得是符号链接：$path" >&2
    return 1
  fi
  case "$path" in
    /tmp/runba-p23*|/var/tmp/runba-p23*) ;;
    *)
      echo "$label 必须位于专用临时前缀 /tmp/runba-p23* 或 /var/tmp/runba-p23*：$path" >&2
      return 1
      ;;
  esac
  case "/$path/" in
    */../*|*/./*)
      echo "$label 不得包含 .. 或 . 路径段：$path" >&2
      return 1
      ;;
  esac
  local real
  real="$(realpath -m -- "$path")" || return 1
  case "$real" in
    /tmp/runba-p23*|/var/tmp/runba-p23*) ;;
    *)
      echo "$label 规范化后不在专用临时前缀内：$real" >&2
      return 1
      ;;
  esac
  if [ "$real" = "/tmp" ] || [ "$real" = "/var/tmp" ] || [ "$real" = "/" ] || [ "$real" = "$HOME" ]; then
    echo "$label 指向禁止清理的根目录：$real" >&2
    return 1
  fi
  return 0
}

# 校验共享根归属标记并在本 shell 的 fd 9 上持非阻塞独占锁；子脚本从父进程继承
# P23_LOCK_HELD 与 fd 9 时只复核锁仍有效，不重复打开锁文件造成自锁。
p23_acquire_shared_lock() {
  local root="${1:-$P23_SHARED_ROOT_DEFAULT}"
  p23_require_dedicated_path "$root" "共享缓存根" || return 1
  if [ ! -f "$root/OWNER" ]; then
    if [ -d "$root" ] && [ -n "$(ls -A "$root" 2>/dev/null)" ]; then
      echo "共享缓存缺少归属标记 $root/OWNER，拒绝复用：$root" >&2
      return 1
    fi
    mkdir -p "$root" || return 1
    printf '%s\n' "$P23_SHARED_OWNER" >"$root/OWNER" || return 1
  fi
  if [ "$(cat "$root/OWNER" 2>/dev/null)" != "$P23_SHARED_OWNER" ]; then
    echo "共享缓存归属不匹配（期望 $P23_SHARED_OWNER）：$root" >&2
    return 1
  fi
  if [ "${P23_LOCK_HELD:-0}" = "1" ]; then
    if ! flock -n 9 2>/dev/null; then
      echo "共享缓存锁未被当前进程组持有，拒绝复用：$root" >&2
      return 1
    fi
  else
    exec 9>"$root/.p23.lock" || return 1
    if ! flock -n 9; then
      echo "共享缓存已被另一个 P23 Linux 验收进程占用：$root" >&2
      return 1
    fi
  fi
  export P23_LOCK_HELD=1
  return 0
}
