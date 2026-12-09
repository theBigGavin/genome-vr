#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

VERSION="${1:-}"
if [[ -z "$VERSION" ]]; then
  echo "用法：scripts/package_release.sh <vX.Y.Z>" >&2
  exit 64
fi
if [[ ! "$VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+([-+][A-Za-z0-9.-]+)?$ ]]; then
  echo "版本必须使用 vX.Y.Z 形式：$VERSION" >&2
  exit 64
fi

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) PLATFORM="darwin-arm64" ;;
  Darwin-x86_64) PLATFORM="darwin-x86_64" ;;
  *) echo "暂不支持 $(uname -s)-$(uname -m) 的 macOS Release 包" >&2; exit 1 ;;
esac

cargo build --release --locked --bins

DIST="$ROOT_DIR/dist"
STAGING="$DIST/staging"
ARCHIVE="genome-${VERSION}-${PLATFORM}.tar.gz"
rm -rf "$STAGING"
mkdir -p "$STAGING/bin" "$STAGING/config" "$DIST"
cp target/release/genome-vr target/release/genomed "$STAGING/bin/"
cp config.base.toml config.advance.toml "$STAGING/config/"
cp -R skills "$STAGING/skills"
cp README.md "$STAGING/"

if [[ -n "${CODESIGN_IDENTITY:-}" ]] && command -v codesign >/dev/null 2>&1; then
  codesign --force --options runtime --timestamp --sign "$CODESIGN_IDENTITY" \
    "$STAGING/bin/genome-vr" "$STAGING/bin/genomed"
  codesign --verify --strict "$STAGING/bin/genome-vr" "$STAGING/bin/genomed"
fi

rm -f "$DIST/$ARCHIVE" "$DIST/SHA256SUMS"
tar -czf "$DIST/$ARCHIVE" -C "$STAGING" .
tar -tzf "$DIST/$ARCHIVE" >/dev/null

if command -v shasum >/dev/null 2>&1; then
  (cd "$DIST" && shasum -a 256 "$ARCHIVE" > SHA256SUMS)
else
  (cd "$DIST" && sha256sum "$ARCHIVE" > SHA256SUMS)
fi

echo "Release 包：$DIST/$ARCHIVE"
echo "校验文件：$DIST/SHA256SUMS"
