#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

if (( $# > 1 )); then
  echo "用法：scripts/check_tui_linux.sh [测试过滤器]" >&2
  exit 64
fi
TEST_FILTER="${1:-tui::}"

if ! command -v docker >/dev/null 2>&1; then
  echo "错误：未找到 docker，无法运行 Linux 无 TTY 复验。" >&2
  exit 127
fi

if ! docker info >/dev/null 2>&1; then
  echo "错误：Docker 守护进程不可用，请先启动 Docker。" >&2
  exit 1
fi

CARGO_CACHE="$ROOT_DIR/.agent/test-tmp/docker-cargo"
TARGET_CACHE="$ROOT_DIR/.agent/test-tmp/docker-target"
mkdir -p "$CARGO_CACHE" "$TARGET_CACHE"

# 不分配 TTY；源码只读，依赖和编译产物写入独立缓存。
docker run --rm \
  --user "$(id -u):$(id -g)" \
  --volume "$ROOT_DIR:/src:ro" \
  --volume "$CARGO_CACHE:/cargo" \
  --volume "$TARGET_CACHE:/target" \
  --workdir /src \
  --env CARGO_HOME=/cargo \
  --env CARGO_TARGET_DIR=/target \
  rust:bookworm \
  cargo test --locked --lib "$TEST_FILTER" -- --test-threads=2
