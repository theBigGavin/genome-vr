#!/usr/bin/env bash
set -euo pipefail

# 对当前 macOS 安装执行 launchd、审批 broker 和服务 Runbook 实机验收。
# 仅批准参数指定的 Runbook ID，不批准其他待审批请求。
if [[ "$#" -ne 1 ]]; then
  echo "用法：$0 <runbook.json>" >&2
  exit 64
fi

RUNBOOK="$1"
if [[ ! -f "$RUNBOOK" ]]; then
  echo "Runbook 不存在：$RUNBOOK" >&2
  exit 66
fi

GENOME="${GENOME_BIN:-$HOME/.local/bin/genome}"
GENOME_HOME="${GENOME_HOME:-$HOME/Library/Application Support/Genome}"
SOCKET="$GENOME_HOME/run/genomed.sock"
if [[ ! -x "$GENOME" ]]; then
  echo "Genome 不可执行：$GENOME" >&2
  exit 69
fi

RUNBOOK_ID="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["id"])' "$RUNBOOK")"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/genome-service-acceptance.XXXXXX")"
CLIENT_PID=""
cleanup() {
  if [[ -n "$CLIENT_PID" ]] && kill -0 "$CLIENT_PID" 2>/dev/null; then
    kill "$CLIENT_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

"$GENOME" service install
READY=0
for _ in {1..30}; do
  if [[ -S "$SOCKET" ]] && "$GENOME" doctor --require-service --json > "$WORK/doctor-initial.json" 2>&1; then
    READY=1
    break
  fi
  sleep 1
done
if [[ "$READY" != "1" ]]; then
  echo "服务健康检查在 30 秒内未通过：$SOCKET" >&2
  [[ ! -f "$WORK/doctor-initial.json" ]] || cat "$WORK/doctor-initial.json" >&2
  exit 70
fi
cat "$WORK/doctor-initial.json"

"$GENOME" runbook "$RUNBOOK" > "$WORK/runbook.log" 2>&1 &
CLIENT_PID="$!"
APPROVAL_ID=""
for _ in {1..60}; do
  if ! kill -0 "$CLIENT_PID" 2>/dev/null; then
    break
  fi
  APPROVAL_ID="$("$GENOME" approvals | python3 -c 'import json,sys
wanted = sys.argv[1]
for item in json.load(sys.stdin):
    if wanted in item.get("detail", ""):
        print(item["id"])
        break' "$RUNBOOK_ID")"
  [[ -n "$APPROVAL_ID" ]] && break
  sleep 1
done

if [[ -z "$APPROVAL_ID" ]] && kill -0 "$CLIENT_PID" 2>/dev/null; then
  echo "指定 Runbook 在 60 秒内未产生审批请求：$RUNBOOK_ID" >&2
  exit 72
fi
if [[ -n "$APPROVAL_ID" ]]; then
  "$GENOME" approve "$APPROVAL_ID" yes
fi
if ! wait "$CLIENT_PID"; then
  cat "$WORK/runbook.log" >&2
  exit 71
fi
CLIENT_PID=""
cat "$WORK/runbook.log"
"$GENOME" doctor --require-service --json
