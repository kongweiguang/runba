#!/usr/bin/env bash
# @author kongweiguang
# 在 P23 私有 Weston 的 X11 后端投递真实按键。Runba 自身没有 DISPLAY，
# 所有帧均由同一私有合成器截取，避免把 X11 启动器或旧截图计入原生 Wayland。

# 同一根在 X11 完成真实市场安装后再离线交给 Wayland，逐个核对查询、打开和 Esc 返回。
# 截图差异只能判定面板切换，具体插件身份还需回看每一张面板截图。
run_wayland_market() {
  local profile=p25ux-wl log_file="$WORK/logs/wayland-market.log" spec short query shot
  local -a wl_env=(env -u DISPLAY XDG_RUNTIME_DIR="$WL_RUNTIME" XDG_SESSION_TYPE=wayland
    WAYLAND_DISPLAY="$WL_SOCKET" "${wl_font_env[@]}")
  "${wl_env[@]}" "$RUNBA_BIN" start --hidden --isolated-root "$ISO_MARKET" --profile "$profile" \
    --shortcut Alt+Space >"$log_file" 2>&1 &
  WAYLAND_APP_PID=$!
  wait_for 12 "${wl_env[@]}" "$RUNBA_BIN" status --profile "$profile" || fail wayland_market_start "离线实例未就绪"
  "${wl_env[@]}" "$RUNBA_BIN" toggle --profile "$profile" || fail wayland_market_start "离线实例唤醒失败"
  sleep 1.5
  capture_weston_screen "$WL_RUNTIME" "$WL_SOCKET" wayland-market-home || fail wayland_market_home "首页截图缺失"
  python3 "$SCRIPT_DIR/market_snapshot.py" check-install "$ISO_MARKET" "$MARKET_ROOT" >"$WORK/logs/wayland-install.json" || \
    fail wayland_market_retained "原生 Wayland 离线启动后六款状态或来源不符"
  pass wayland_market_retained "未传 --test-market，序号 2 六款 1.0.1 保持 active 和 market-test 来源"
  for spec in calculator:worksheet "${panel_plugins[@]}"; do
    short="${spec%%:*}"
    query="${spec#*:}"
    shot="wayland-market-$short"
    combo_raw ctrl+a
    combo_raw BackSpace
    type_raw "$query"
    sleep 1.2
    capture_weston_screen "$WL_RUNTIME" "$WL_SOCKET" "$shot-search" || fail "$shot" "搜索截图缺失"
    combo_raw Return
    sleep 1.5
    capture_weston_screen "$WL_RUNTIME" "$WL_SOCKET" "$shot-panel" || fail "$shot" "面板截图缺失"
    combo_raw Escape
    sleep 0.9
    capture_weston_screen "$WL_RUNTIME" "$WL_SOCKET" "$shot-back" || fail "$shot" "返回截图缺失"
    if pid_alive "$WAYLAND_APP_PID" && diff_large_change "$shot-search" "$shot-panel" && \
       diff_large_change "$shot-panel" "$shot-back"; then
      pass "$shot" "查询 $query，回车打开和 Esc 返回均有大面积变化，打开差异 $(png_diff_json "$shot-search" "$shot-panel")"
    else
      soft_fail "$shot" "未确认打开和返回，打开差异 $(png_diff_json "$shot-search" "$shot-panel")，返回差异 $(png_diff_json "$shot-panel" "$shot-back")"
    fi
  done
  "${wl_env[@]}" "$RUNBA_BIN" quit --profile "$profile" || fail wayland_market_quit "quit 失败"
  wait_pid_bounded "$WAYLAND_APP_PID" 10 && wait "$WAYLAND_APP_PID" || fail wayland_market_quit "未在 10 秒内正常退出"
  WAYLAND_APP_PID=""
  grep -q '会话已有序退出.*清理=true' "$log_file" && ! grep -q 'panicked' "$log_file" || fail wayland_market_quit "异常退出"
  pass wayland_market_quit "原生 Wayland 六包离线进程退出 0 且清理完成"
}
