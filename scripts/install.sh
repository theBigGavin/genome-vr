#!/usr/bin/env bash
set -euo pipefail

# 可选环境：GENOME_VERSION、GENOME_HOME、GENOME_PREFIX、GENOME_API_KEY、
# GENOME_ARCHIVE、GENOME_CHECKSUMS、GENOME_NO_SERVICE=1。
REPOSITORY="${GENOME_REPOSITORY:-theBigGavin/genome-vr}"
VERSION="${GENOME_VERSION:-latest}"
GENOME_HOME="${GENOME_HOME:-$HOME/Library/Application Support/Genome}"
GENOME_PREFIX="${GENOME_PREFIX:-$HOME/.local}"
export GENOME_HOME GENOME_PREFIX

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) PLATFORM="darwin-arm64"; HOMEBREW_BIN="/opt/homebrew/bin" ;;
  Darwin-x86_64) PLATFORM="darwin-x86_64"; HOMEBREW_BIN="/usr/local/bin" ;;
  *) echo "仅支持 macOS Apple Silicon 与 Intel。" >&2; exit 1 ;;
esac

download() {
  curl --http1.1 --retry 3 --retry-delay 2 --retry-all-errors -fsSL "$@"
}

PATH_PROFILES=()
configure_path() {
  if [[ "${GENOME_NO_PATH:-0}" == "1" ]]; then
    return
  fi
  local profiles
  case "$(basename "${SHELL:-}")" in
    zsh) profiles=("$HOME/.zshenv" "$HOME/.zprofile" "$HOME/.zshrc") ;;
    bash) profiles=("$HOME/.bash_profile" "$HOME/.bashrc") ;;
    *) profiles=("$HOME/.profile") ;;
  esac
  local profile
  for profile in "${profiles[@]}"; do
    if [[ ! -f "$profile" ]] || ! grep -Fq ">>> Genome PATH >>>" "$profile"; then
      {
        printf '\n# >>> Genome PATH >>>\n'
        printf 'export PATH=%q:%q:"$PATH"\n' "$GENOME_PREFIX/bin" "$HOMEBREW_BIN"
        printf '# <<< Genome PATH <<<\n'
      } >> "$profile"
    fi
    PATH_PROFILES+=("$profile")
  done
}

WORK="$(mktemp -d "${TMPDIR:-/tmp}/genome-install.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

if [[ -n "${GENOME_ARCHIVE:-}" ]]; then
  ARCHIVE="$GENOME_ARCHIVE"
  CHECKSUMS="${GENOME_CHECKSUMS:?本地安装需要 GENOME_CHECKSUMS}"
else
  if [[ "$VERSION" == "latest" ]]; then
    API="https://api.github.com/repos/$REPOSITORY/releases/latest"
  else
    API="https://api.github.com/repos/$REPOSITORY/releases/tags/$VERSION"
  fi
  RELEASE_JSON="$WORK/release.json"
  download "$API" -o "$RELEASE_JSON"
  ASSET="genome-${VERSION}-${PLATFORM}.tar.gz"
  if [[ "$VERSION" == "latest" ]]; then
    ASSET="$(python3 - "$RELEASE_JSON" "$PLATFORM" <<'PY'
import json, sys
release = json.load(open(sys.argv[1]))
for asset in release["assets"]:
    if asset["name"].startswith("genome-") and asset["name"].endswith(f'-{sys.argv[2]}.tar.gz'):
        print(asset["name"])
        break
PY
)"
  fi
  ARCHIVE_URL="$(python3 - "$RELEASE_JSON" "$ASSET" <<'PY'
import json, sys
release = json.load(open(sys.argv[1]))
for asset in release["assets"]:
    if asset["name"] == sys.argv[2]:
        print(asset["browser_download_url"])
        break
PY
)"
  CHECKSUM_URL="$(python3 - "$RELEASE_JSON" <<'PY'
import json, sys
release = json.load(open(sys.argv[1]))
for asset in release["assets"]:
    if asset["name"] == "SHA256SUMS":
        print(asset["browser_download_url"])
        break
PY
)"
  if [[ -z "$ARCHIVE_URL" || -z "$CHECKSUM_URL" ]]; then
    echo "Release 缺少当前平台安装包或 SHA256SUMS。" >&2
    exit 1
  fi
  ARCHIVE="$WORK/$ASSET"
  CHECKSUMS="$WORK/SHA256SUMS"
  download "$ARCHIVE_URL" -o "$ARCHIVE"
  download "$CHECKSUM_URL" -o "$CHECKSUMS"
fi

EXPECTED="$(awk -v name="$(basename "$ARCHIVE")" '$2 == name || $2 == "*" name {print $1}' "$CHECKSUMS")"
ACTUAL="$(shasum -a 256 "$ARCHIVE" | awk '{print $1}')"
if [[ -z "$EXPECTED" || "$EXPECTED" != "$ACTUAL" ]]; then
  echo "安装包 SHA256 校验失败。" >&2
  exit 1
fi

mkdir -p "$WORK/package"
tar -xzf "$ARCHIVE" -C "$WORK/package"
test -x "$WORK/package/bin/genome-vr"
test -x "$WORK/package/bin/genomed"
test -f "$WORK/package/config/config.base.toml"
test -f "$WORK/package/config/config.advance.toml"

mkdir -p "$GENOME_PREFIX/bin" "$GENOME_HOME/config"
install -m 0755 "$WORK/package/bin/genome-vr" "$GENOME_PREFIX/bin/genome-vr"
install -m 0755 "$WORK/package/bin/genomed" "$GENOME_PREFIX/bin/genomed"
ln -sf "genome-vr" "$GENOME_PREFIX/bin/genome"
configure_path
install -m 0644 "$WORK/package/config/config.base.toml" "$GENOME_HOME/config/config.base.toml"
install -m 0644 "$WORK/package/config/config.advance.toml" "$GENOME_HOME/config/config.advance.toml"
if [[ -d "$WORK/package/skills" ]]; then
  mkdir -p "$GENOME_HOME/skills"
  cp -R "$WORK/package/skills/" "$GENOME_HOME/skills/"
fi

LEGACY_CONFIG="$GENOME_HOME/config.extends.toml"
LOCAL_CONFIG="$GENOME_HOME/config/config.extends.toml"
if [[ -f "$LEGACY_CONFIG" && ! -f "$LOCAL_CONFIG" ]]; then
  mv "$LEGACY_CONFIG" "$LOCAL_CONFIG"
fi

if [[ ! -f "$LOCAL_CONFIG" ]]; then
  if [[ -z "${GENOME_API_KEY:-}" ]]; then
    read -r -s -p "请输入模型 API Key（输入不会回显）：" GENOME_API_KEY
    echo
  fi
  export GENOME_API_KEY
  "$GENOME_PREFIX/bin/genome-vr" config init
fi

"$GENOME_PREFIX/bin/genome-vr" doctor --fix
if [[ "${GENOME_NO_SERVICE:-0}" != "1" ]]; then
  "$GENOME_PREFIX/bin/genome-vr" service install
  "$GENOME_PREFIX/bin/genome-vr" doctor --require-service
fi

cat <<EOF
安装完成。
可执行文件：$GENOME_PREFIX/bin/genome
数据目录：$GENOME_HOME
EOF
if (( ${#PATH_PROFILES[@]} > 0 )); then
  printf 'PATH 已写入：%s\n' "${PATH_PROFILES[@]}"
  echo "当前终端请执行：source \"${PATH_PROFILES[0]}\"；新终端会直接生效。"
else
  echo "未修改 shell 配置，请将 $GENOME_PREFIX/bin 加入 PATH。"
fi
