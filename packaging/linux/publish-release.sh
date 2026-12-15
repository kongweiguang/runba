#!/usr/bin/env bash
# @author kongweiguang
# P24g Linux 发行产物整组发布器：先在 OutDir 内构造完整事务目录并备份旧集（正式三件或本地测试五件），再
# 逐项原子替换；任一步失败按清单逆序恢复旧集合并删除事务目录，避免新旧混合产物。
# P26gh3 正式安装版只允许 DEB/.deb.sha256/SHA256SUMS，本地测试保留含 AppImage 的五件。
# 启动时先恢复上次异常中断遗留的未提交事务；固定文件名目录无法提供跨文件系统
# 级原子快照，因此不承诺 SIGKILL/断电时 OutDir 在恢复前立即一致，文档如实说明。
set -euo pipefail
umask 022

STAGE_DIR=""
OUT_DIR=""
TXN_DIR=""
APP_NAME=""
DEB_NAME=""
STAGE_FILES=()
HAS_APPIMAGE=0

# 统一前缀日志，便于 package.sh 把整组发布过程写入构建证据。
log() {
  printf '[linux-publish] %s\n' "$*"
}

# 输出错误并以 1 退出；事务回滚由调用路径或 EXIT trap 负责，避免静默失败。
die() {
  printf '[linux-publish] 错误：%s\n' "$*" >&2
  exit 1
}

# 打印参数用法并以 2 退出，区分调用错误与发布失败。
usage_error() {
  printf '[linux-publish] 用法错误：%s\n' "$*" >&2
  printf '用法：bash packaging/linux/publish-release.sh <StageDir绝对路径> <OutDir绝对路径>\n' >&2
  exit 2
}

# 退出时处理未提交事务：已提交则清理事务目录，存在清单则尝试恢复旧集合，
# 清单尚未生成说明尚未改动目标文件，只需删除事务暂存目录。
cleanup() {
  local rc=$?
  set +e
  if [ -n "${TXN_DIR:-}" ] && [ -d "$TXN_DIR" ]; then
    if [ -f "$TXN_DIR/COMMITTED" ]; then
      rm -rf -- "$TXN_DIR"
    elif [ -f "$TXN_DIR/manifest" ]; then
      if rollback_transaction "$TXN_DIR" "$OUT_DIR"; then
        printf '[linux-publish] 异常退出已回滚到发布前旧产物\n' >&2
      else
        printf '[linux-publish] 自动回滚未完成，事务目录保留供恢复：%s\n' "$TXN_DIR" >&2
      fi
    else
      rm -rf -- "$TXN_DIR"
    fi
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# 校验暂存目录是两种合法集合之一：
# - 正式安装版 3 件：Runba-<ver>-linux-<arch>.deb、.deb.sha256、SHA256SUMS（不含 AppImage）；
# - 本地测试 5 件：AppImage、DEB、两者 .sha256 与 SHA256SUMS。
# 同时拒绝非普通文件、隐藏文件、路径穿越、多余文件并回读校验和。
validate_stage() {
  local stage="$1"
  [ -d "$stage" ] || die "StageDir 不存在或不是目录：$stage"
  local bad
  bad="$(find "$stage" -mindepth 1 -maxdepth 1 ! -type f -print -quit)"
  [ -z "$bad" ] || die "StageDir 包含非普通文件：$bad"
  mapfile -t STAGE_FILES < <(find "$stage" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
  local count="${#STAGE_FILES[@]}"
  if [ "$count" -ne 3 ] && [ "$count" -ne 5 ]; then
    die "StageDir 必须恰好包含 3 个正式安装版文件（DEB/.deb.sha256/SHA256SUMS）或 5 个本地测试文件（含 AppImage），实际 $count"
  fi
  local name app_count=0 deb_count=0
  for name in "${STAGE_FILES[@]}"; do
    case "$name" in
      */*|.*|*$'\n'*) die "StageDir 含非法文件名：$name" ;;
    esac
    case "$name" in
      *.AppImage)
        APP_NAME="$name"
        app_count=$((app_count + 1))
        ;;
      *.deb)
        DEB_NAME="$name"
        deb_count=$((deb_count + 1))
        ;;
    esac
  done
  [ "$deb_count" -eq 1 ] || die "StageDir 必须恰好包含一个 .deb，实际 $deb_count"
  local expected actual
  actual="$(printf '%s\n' "${STAGE_FILES[@]}" | LC_ALL=C sort)"
  if [ "$count" -eq 5 ]; then
    [ "$app_count" -eq 1 ] || die "StageDir 必须恰好包含一个 .AppImage，实际 $app_count"
    expected="$(printf '%s\n' "$APP_NAME" "${APP_NAME}.sha256" "$DEB_NAME" "${DEB_NAME}.sha256" SHA256SUMS | LC_ALL=C sort)"
    [ "$expected" = "$actual" ] || die "StageDir 文件集合不是约定的 AppImage/DEB/两个 .sha256/SHA256SUMS"
    HAS_APPIMAGE=1
  else
    [ "$app_count" -eq 0 ] || die "正式 StageDir 不得包含 AppImage，实际 $app_count"
    expected="$(printf '%s\n' "$DEB_NAME" "${DEB_NAME}.sha256" SHA256SUMS | LC_ALL=C sort)"
    [ "$expected" = "$actual" ] || die "正式 StageDir 文件集合不是约定的 DEB/.deb.sha256/SHA256SUMS"
    HAS_APPIMAGE=0
  fi
  local checksum_files=(SHA256SUMS "${DEB_NAME}.sha256")
  if [ "$HAS_APPIMAGE" -eq 1 ]; then
    checksum_files+=("${APP_NAME}.sha256")
  fi
  (
    cd "$stage"
    sha256sum -c "${checksum_files[@]}" >/dev/null
  ) || die "StageDir 自带校验文件回读失败"
}

# 计算文件 SHA-256 并仅输出十六进制摘要，供事务清单、备份和回滚后逐字节校验。
sha256_of() {
  sha256sum "$1" | awk '{print $1}'
}

# 校验 OutDir 中已有目标槽位：只接受普通文件，拒绝目录或符号链接，防止替换
# 越过预期路径或把不完整目录误当旧产物备份；在任何文件改动前完成。
preflight_targets() {
  local out="$1"
  local name target
  for name in "${STAGE_FILES[@]}"; do
    target="$out/$name"
    if [ -e "$target" ] || [ -L "$target" ]; then
      if [ -L "$target" ] || [ ! -f "$target" ]; then
        die "OutDir 目标不是普通文件，拒绝发布：$target"
      fi
    fi
  done
}

# 恢复遗留未提交事务：有清单时按旧摘要和备份恢复每个目标并校验哈希；已提交
# 事务只需清理事务目录；清单不存在说明尚未改动目标，直接删除暂存目录。
recover_interrupted_transactions() {
  local out="$1"
  local txn name existed old_sha target backup actual
  local txns=()
  shopt -s nullglob
  txns=("$out"/.runba-p24g-txn-*)
  shopt -u nullglob
  for txn in "${txns[@]}"; do
    [ -d "$txn" ] || continue
    if [ -f "$txn/COMMITTED" ]; then
      rm -rf -- "$txn"
      log "清理上次已提交残留事务：$(basename "$txn")"
      continue
    fi
    if [ ! -f "$txn/manifest" ]; then
      rm -rf -- "$txn"
      log "清理上次未写入目标的半准备事务：$(basename "$txn")"
      continue
    fi
    while IFS=$'\t' read -r name existed old_sha; do
      [ -n "$name" ] || continue
      case "$name" in
        /*|*/*|.|..|.*|*$'\n'*) die "事务清单含非法文件名：$name" ;;
      esac
      target="$out/$name"
      backup="$txn/backup/$name"
      if [ "$existed" = "1" ]; then
        if [ -f "$backup" ]; then
          [ "$(sha256_of "$backup")" = "$old_sha" ] || die "旧产物备份摘要不符：$backup"
          mv -fT -- "$backup" "$target" || die "恢复旧产物失败：$target"
          [ ! -L "$target" ] && [ -f "$target" ] && [ "$(sha256_of "$target")" = "$old_sha" ] || \
            die "恢复后旧产物摘要不符：$target"
        else
          [ ! -L "$target" ] && [ -f "$target" ] && [ "$(sha256_of "$target")" = "$old_sha" ] || \
            die "事务既有备份缺失且目标不等于旧摘要：$target"
        fi
      else
        if [ -e "$target" ] || [ -L "$target" ]; then
          if [ -d "$target" ] && [ ! -L "$target" ]; then
            die "恢复时发现目标变为目录，拒绝自动清理：$target"
          fi
          rm -f -- "$target" || die "清理未提交新增目标失败：$target"
        fi
      fi
    done <"$txn/manifest"
    rm -rf -- "$txn" || die "清理已恢复事务目录失败：$txn"
    log "已恢复上次中断事务：$(basename "$txn")"
  done
}

# 按事务清单逆序恢复旧五件：旧目标从备份原子替换回去并校验摘要；旧时不存在
# 的目标删除本次新增文件；只有全部恢复成功才删除事务目录，否则保留现场。
rollback_transaction() {
  local txn="$1"
  local out="$2"
  local manifest="$txn/manifest"
  [ -f "$manifest" ] || return 0
  local entries=()
  mapfile -t entries <"$manifest"
  local i line name existed old_sha target backup
  local failed=0
  for ((i = ${#entries[@]} - 1; i >= 0; i--)); do
    line="${entries[$i]}"
    IFS=$'\t' read -r name existed old_sha <<<"$line"
    [ -n "$name" ] || continue
    case "$name" in
      /*|*/*|.|..|.*|*$'\n'*)
        printf '[linux-publish] 回滚发现非法文件名：%s\n' "$name" >&2
        failed=1
        continue
        ;;
    esac
    target="$out/$name"
    backup="$txn/backup/$name"
    if [ "$existed" = "1" ]; then
      if [ -f "$backup" ]; then
        if ! mv -fT -- "$backup" "$target"; then
          printf '[linux-publish] 恢复旧文件失败：%s\n' "$target" >&2
          failed=1
          continue
        fi
      fi
      if [ -L "$target" ] || [ ! -f "$target" ] || [ "$(sha256_of "$target")" != "$old_sha" ]; then
        printf '[linux-publish] 旧文件恢复后摘要不符：%s\n' "$target" >&2
        failed=1
      fi
    else
      if [ -e "$target" ] || [ -L "$target" ]; then
        if [ -d "$target" ] && [ ! -L "$target" ]; then
          printf '[linux-publish] 新增目标位置为目录，拒绝删除：%s\n' "$target" >&2
          failed=1
        elif ! rm -f -- "$target"; then
          printf '[linux-publish] 删除新增文件失败：%s\n' "$target" >&2
          failed=1
        fi
      fi
    fi
  done
  if [ "$failed" -ne 0 ]; then
    return 1
  fi
  rm -rf -- "$txn" || return 1
  return 0
}

# 失败路径显式回滚并保留清晰结果：成功回滚后清空 TXN_DIR 让退出 trap 不再重复；
# 回滚自身失败时保留事务目录并把路径带进错误，供下一次运行自动恢复。
rollback_or_die() {
  local reason="$1"
  if rollback_transaction "$TXN_DIR" "$OUT_DIR"; then
    TXN_DIR=""
    die "$reason；已回滚并恢复发布前旧产物"
  else
    local kept="$TXN_DIR"
    TXN_DIR=""
    die "$reason；回滚未完成，事务目录保留：$kept"
  fi
}

# 主事务：在同一文件系统的 OutDir 中准备完整新副本与旧备份，写清单后逐个原子
# 替换并回读校验；全部成功后写 COMMITTED 再清理备份，任一失败按逆序恢复旧集。
publish_group() {
  local name target old_sha backup_sha
  TXN_DIR="$(mktemp -d "$OUT_DIR/.runba-p24g-txn-XXXXXX")" || die "无法创建发布事务目录"
  mkdir -p "$TXN_DIR/new" "$TXN_DIR/backup"
  for name in "${STAGE_FILES[@]}"; do
    cp -p -- "$STAGE_DIR/$name" "$TXN_DIR/new/$name" || die "复制新产物到事务目录失败：$name"
    cmp -s "$STAGE_DIR/$name" "$TXN_DIR/new/$name" || die "新产物事务副本与暂存不一致：$name"
  done
  : >"$TXN_DIR/manifest.tmp"
  for name in "${STAGE_FILES[@]}"; do
    target="$OUT_DIR/$name"
    if [ -e "$target" ] || [ -L "$target" ]; then
      old_sha="$(sha256_of "$target")"
      cp -p -- "$target" "$TXN_DIR/backup/$name" || die "备份旧产物失败：$name"
      backup_sha="$(sha256_of "$TXN_DIR/backup/$name")"
      [ "$old_sha" = "$backup_sha" ] || die "旧产物备份摘要不符：$name"
      printf '%s\t1\t%s\n' "$name" "$old_sha" >>"$TXN_DIR/manifest.tmp"
    else
      printf '%s\t0\t-\n' "$name" >>"$TXN_DIR/manifest.tmp"
    fi
  done
  mv -fT -- "$TXN_DIR/manifest.tmp" "$TXN_DIR/manifest" || die "写入发布事务清单失败"
  for name in "${STAGE_FILES[@]}"; do
    if ! mv -fT -- "$TXN_DIR/new/$name" "$OUT_DIR/$name"; then
      rollback_or_die "替换目标失败：$name"
    fi
  done
  local checksum_files=(SHA256SUMS "${DEB_NAME}.sha256")
  if [ "$HAS_APPIMAGE" -eq 1 ]; then
    checksum_files+=("${APP_NAME}.sha256")
  fi
  if ! (cd "$OUT_DIR" && sha256sum -c "${checksum_files[@]}") >"$TXN_DIR/verify.log" 2>&1; then
    cat "$TXN_DIR/verify.log" >&2
    rollback_or_die "发布后校验文件回读失败"
  fi
  printf 'committed\n' >"$TXN_DIR/COMMITTED"
  rm -rf -- "$TXN_DIR" || die "删除已提交事务目录失败：$TXN_DIR"
  TXN_DIR=""
  log "published_group files=${STAGE_FILES[*]}"
}

# 主流程检查参数、校验暂存件数（正式三件或本地测试五件）、恢复旧事务、预检目标槽位并执行整组替换；
# 成功时只留下新集合，失败时恢复旧集合并且不留 .runba-p24g-txn-* 目录。
main() {
  if [ "$#" -ne 2 ]; then
    usage_error "需要 StageDir 与 OutDir 两个绝对路径"
  fi
  STAGE_DIR="${1%/}"
  OUT_DIR="${2%/}"
  case "$STAGE_DIR" in
    /*) ;;
    *) usage_error "StageDir 必须是绝对路径：$1" ;;
  esac
  case "$OUT_DIR" in
    /*) ;;
    *) usage_error "OutDir 必须是绝对路径：$2" ;;
  esac
  [ -n "$STAGE_DIR" ] || usage_error "StageDir 不能是根目录"
  [ -n "$OUT_DIR" ] || usage_error "OutDir 不能是根目录"
  validate_stage "$STAGE_DIR"
  if [ "$HAS_APPIMAGE" -eq 0 ] && [ -d "$OUT_DIR" ]; then
    stale="$(find "$OUT_DIR" -maxdepth 1 -type f \( -name '*.AppImage' -o -name '*.AppImage.sha256' \) -print -quit)"
    [ -z "$stale" ] || die "正式发布目标目录存在 AppImage 或 AppImage 校验文件：$stale；拒绝发布正式三件"
  fi
  if [ -e "$OUT_DIR" ] && [ ! -d "$OUT_DIR" ]; then
    die "OutDir 已存在但不是目录：$OUT_DIR"
  fi
  mkdir -p "$OUT_DIR" || die "无法创建 OutDir：$OUT_DIR"
  recover_interrupted_transactions "$OUT_DIR"
  preflight_targets "$OUT_DIR"
  publish_group
}

main "$@"
