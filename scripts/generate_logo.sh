#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
SOURCE="$ROOT_DIR/assets/genome.png"

if ! command -v chafa >/dev/null 2>&1; then
  echo "需要安装 chafa 才能重新生成欢迎页标志。" >&2
  exit 1
fi

ARGS=(
  -f symbols
  --symbols sextant+dot+quad
  --scale 0.8
  --font-ratio 0.6
  -w 9
  --dither none
  --colors full
  --polite on
)

chafa "${ARGS[@]}" "$SOURCE" > "$ROOT_DIR/assets/genome-hero.ansi"
chafa "${ARGS[@]}" --size 24x9 "$SOURCE" > "$ROOT_DIR/assets/genome-hero-compact.ansi"
