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

RUNBOOK_ID="$(python3 -c 'import json,re,sys
runbook_id = json.load(open(sys.argv[1]))["id"]
if not re.fullmatch(r"[A-Za-z0-9_.-]+", runbook_id):
    raise SystemExit("Runbook ID 包含非法字符")
print(runbook_id)' "$RUNBOOK")"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/genome-service-acceptance.XXXXXX")"
RECORD_ROOT="${GENOME_ACCEPTANCE_DIR:-$GENOME_HOME/acceptance}"
mkdir -p "$RECORD_ROOT"
chmod 700 "$RECORD_ROOT"
RECORD_DIR="$(mktemp -d "$RECORD_ROOT/$(date -u +%Y%m%dT%H%M%SZ)-${RUNBOOK_ID}.XXXXXX")"
chmod 700 "$RECORD_DIR"
GENOME_VERSION="$("$GENOME" --version)"
CLIENT_PID=""
cleanup() {
  local exit_code=$?
  trap - EXIT
  if [[ -n "$CLIENT_PID" ]] && kill -0 "$CLIENT_PID" 2>/dev/null; then
    kill "$CLIENT_PID" 2>/dev/null || true
  fi
  python3 - "$RECORD_DIR" "$WORK" "$exit_code" "$RUNBOOK_ID" "$GENOME_VERSION" <<'PY' || true
import json
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path

record = Path(sys.argv[1])
work = Path(sys.argv[2])
exit_code = int(sys.argv[3])
runbook_id = sys.argv[4]
version = sys.argv[5]
for name in ("doctor-initial.json", "doctor-final.json", "runbook.log"):
    source = work / name
    if source.is_file():
        shutil.copyfile(source, record / name)
summary = {
    "schema_version": 1,
    "status": "succeeded" if exit_code == 0 else "failed",
    "exit_code": exit_code,
    "runbook_id": runbook_id,
    "genome_version": version,
    "created_at": datetime.now(timezone.utc).isoformat(),
}
runbook_log = record / "runbook.log"
if runbook_log.is_file():
    text = runbook_log.read_text(errors="replace")
    start = text.find("{\n")
    if start >= 0:
        try:
            result = json.JSONDecoder().raw_decode(text[start:])[0]
            summary["runbook"] = {
                "status": result.get("status"),
                "manifest_hash": result.get("manifest_hash"),
                "verification": result.get("verification"),
            }
            for step in result.get("steps", []):
                for key in ("stdout_log", "stderr_log"):
                    source = Path(step.get(key, ""))
                    if source.is_file():
                        suffix = key.removesuffix("_log")
                        shutil.copyfile(source, record / f"{step['id']}.{suffix}.log")
        except (ValueError, KeyError, TypeError):
            summary["runbook_parse_error"] = True
final_doctor = record / "doctor-final.json"
if final_doctor.is_file():
    try:
        summary["doctor_healthy"] = json.loads(final_doctor.read_text()).get("healthy")
    except (ValueError, AttributeError):
        summary["doctor_parse_error"] = True
(record / "acceptance.json").write_text(
    json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
for path in record.iterdir():
    if path.is_file():
        path.chmod(0o600)
PY
  rm -rf "$WORK"
  echo "验收证据已保存：$RECORD_DIR"
  exit "$exit_code"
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
"$GENOME" doctor --require-service --json > "$WORK/doctor-final.json"
cat "$WORK/doctor-final.json"
