#!/usr/bin/env bash
# @author kongweiguang
# 对实际工作树的编译输入取摘要，覆盖未提交和新增源码，避免只按 HEAD 判断并行修改。
# 忽略与本次 release 三件无关的 examples、tests 和其他平台的测试产物。
set -euo pipefail
cd "$(dirname "$0")/../../.."
export LC_ALL=C
{
  printf '%s\0' Cargo.toml Cargo.lock rust-toolchain.toml .cargo/config.toml crates/*/Cargo.toml crates/*/build.rs
  printf '%s\0' packaging/test-key-fingerprints.txt crates/launcher-view/fixtures/search-k.json
  find crates/*/src crates/*/resources crates/launcher-view/assets tests/platform/linux/seed_market/src \
    tests/platform/linux/vendor/gpui-fast-linux/src -type f -print0
  printf '%s\0' tests/platform/linux/seed_market/Cargo.{toml,lock} tests/platform/linux/vendor/gpui-fast-linux/Cargo.toml
} | sort -zu | xargs -0 -r sha256sum
