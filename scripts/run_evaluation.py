#!/usr/bin/env python3
"""运行 Genome 双速评测，归档日志、WorkStore 指标和机器可读结果。"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent.parent

OFFLINE = [
    ("full-tests", ["cargo", "test", "--locked", "--", "--test-threads=4"]),
    ("clippy", ["cargo", "clippy", "--locked", "--all-targets", "--", "-D", "warnings"]),
    ("release-check", ["python3", "scripts/check_release.py"]),
    ("diff-check", ["git", "diff", "--check"]),
]

REAL = [
    ("provider-tools", "model_provider_compat", "tool_call_round_trip_is_accepted_by_configured_provider"),
    ("provider-efficiency", "model_provider_compat", "request_efficiency_is_persisted_from_the_real_provider"),
    ("rust-repair", "real_vertical_slice", "repairs_a_failing_project_and_persists_real_test_evidence"),
    ("rust-recovery", "real_vertical_slice", "real_failure_resumes_same_slice_after_restart"),
    ("node-repair", "real_vertical_slice", "real_node_slice_generates_npm_test_evidence"),
    ("go-repair", "real_vertical_slice", "real_go_slice_generates_go_test_evidence"),
    ("python-holdout", "real_holdout", "repairs_a_python_project_without_prior_tuning"),
    ("context-long-history", "real_context_compiler", "real_long_history_uses_compact_references_without_losing_markers"),
    ("model-routing", "real_model_routing", "real_named_profile_routes_all_roles_and_preserves_usage"),
]


def command_output(command: list[str]) -> str:
    try:
        process = subprocess.run(command, cwd=ROOT, text=True, capture_output=True, check=False)
    except FileNotFoundError:
        return "unavailable"
    return process.stdout.strip() or process.stderr.strip()


def database_metrics(path: Path) -> dict:
    if not path.is_file():
        return {"database_archived": False}
    connection = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    connection.row_factory = sqlite3.Row
    try:
        row = connection.execute(
            """SELECT COUNT(*) AS requests,
                      COALESCE(SUM(CASE WHEN attempts > 1 THEN attempts - 1 ELSE 0 END), 0) AS retries,
                      COALESCE(SUM(CASE WHEN error_kind IS NOT NULL THEN 1 ELSE 0 END), 0) AS failed_requests,
                      COALESCE(SUM(prompt_tokens), 0) AS prompt_tokens,
                      COALESCE(SUM(completion_tokens), 0) AS completion_tokens,
                      COALESCE(SUM(total_tokens), 0) AS total_tokens,
                      COALESCE(SUM(elapsed_ms), 0) AS model_elapsed_ms,
                      COUNT(cached_input_tokens) AS cache_observed_requests,
                      COALESCE(SUM(cached_input_tokens), 0) AS cached_input_tokens,
                      COALESCE(SUM(CASE WHEN cached_input_tokens IS NOT NULL
                           THEN MAX(prompt_tokens - cached_input_tokens, 0) ELSE 0 END), 0) AS uncached_input_tokens
               FROM model_request_ledger"""
        ).fetchone()
        result = {"database_archived": True, **dict(row)}
        for key, sql in {
            "accepted_work_items": "SELECT COUNT(*) FROM work_items WHERE kind = 'vertical_slice' AND status = 'succeeded'",
            "failed_work_items": "SELECT COUNT(*) FROM work_items WHERE kind = 'vertical_slice' AND status = 'failed'",
            "interventions": "SELECT COUNT(*) FROM work_items WHERE kind = 'vertical_slice' AND status = 'needs_intervention'",
            "evidence": "SELECT COUNT(*) FROM evidence",
            "test_success_evidence": "SELECT COUNT(*) FROM evidence WHERE kind = 'test_success'",
            "execution_reports": "SELECT COUNT(*) FROM execution_reports",
            "lane_messages": "SELECT COUNT(*) FROM lane_messages",
            "discussions": "SELECT COUNT(*) FROM discussions",
        }.items():
            result[key] = connection.execute(sql).fetchone()[0]
        result["usage_coverage"] = (
            "recorded"
            if result["requests"] > 0
            else "missing"
            if result["execution_reports"] > 0
            or result["lane_messages"] > 0
            or result["discussions"] > 0
            else "no_model_execution"
        )
        result["roles"] = {
            row[0]: row[1]
            for row in connection.execute(
                "SELECT role, COUNT(*) FROM model_request_ledger GROUP BY role ORDER BY role"
            )
        }
        result["stages"] = {
            row[0]: row[1]
            for row in connection.execute(
                "SELECT stage, COUNT(*) FROM model_request_ledger GROUP BY stage ORDER BY stage"
            )
        }
        result["models"] = sorted(
            row[0] for row in connection.execute("SELECT DISTINCT model FROM model_request_ledger")
        )
        result["profiles"] = {
            row[0]: row[1]
            for row in connection.execute(
                "SELECT profile, COALESCE(SUM(total_tokens), 0) FROM model_request_ledger GROUP BY profile ORDER BY profile"
            )
        }
        result["unique_prefix_hashes"] = connection.execute(
            "SELECT COUNT(DISTINCT prefix_hash) FROM model_request_ledger WHERE prefix_hash <> ''"
        ).fetchone()[0]
        return result
    finally:
        connection.close()


def run_command(name: str, command: list[str], output: Path, env: dict[str, str]) -> dict:
    log = output / "logs" / f"{name}.log"
    started = time.monotonic()
    with log.open("w", encoding="utf-8") as stream:
        process = subprocess.run(command, cwd=ROOT, env=env, stdout=stream, stderr=subprocess.STDOUT)
    result = {
        "id": name,
        "command": command,
        "exit_code": process.returncode,
        "passed": process.returncode == 0,
        "wall_ms": round((time.monotonic() - started) * 1000),
        "log": str(log.relative_to(output)),
    }
    print(f"{'通过' if result['passed'] else '失败'} {name} · {result['wall_ms'] / 1000:.2f}s", flush=True)
    return result


def render_summary(data: dict) -> str:
    lines = [
        "# Genome 评测原始汇总",
        "",
        f"- 版本：{data['release']}",
        f"- 源码：{data['source_revision']}",
        f"- 时间：{data['started_at']}",
        f"- 每场景轮数：{data['repeat']}",
        "",
        "| 场景 | 轮次 | 结果 | 墙钟秒 | 请求 | 总 Token | 重试 | 失败请求 | 缓存覆盖 | 通过工作单 |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for result in data["results"]:
        metrics = result.get("metrics", {})
        missing = metrics.get("usage_coverage") == "missing"
        requests = "缺失" if missing else metrics.get("requests", "—")
        tokens = "缺失" if missing else metrics.get("total_tokens", "—")
        retries = "缺失" if missing else metrics.get("retries", "—")
        failures = "缺失" if missing else metrics.get("failed_requests", "—")
        cache = "缺失" if missing else metrics.get("cache_observed_requests", "—")
        lines.append(
            f"| {result['scenario']} | {result['iteration']} | {'通过' if result['passed'] else '失败'} "
            f"| {result['wall_ms'] / 1000:.2f} | {requests} "
            f"| {tokens} | {retries} | {failures} | {cache} "
            f"| {metrics.get('accepted_work_items', '—')} |"
        )
    lines.extend([
        "",
        "此表是运行事实，不是跨 Harness 或非劣效结论。完整字段见 results.json，逐场景输出见 logs/。",
        "",
    ])
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", choices=["offline", "real", "all"], default="offline")
    parser.add_argument("--release", default="v0.11.4")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--repeat", type=int, default=1, help="每个场景独立重复运行的轮数，必须大于等于 1")
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("--repeat 必须大于等于 1")
    timestamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    output = args.output or ROOT / ".agent" / "evaluation" / f"{args.release}-{timestamp}"
    output = output.resolve()
    (output / "logs").mkdir(parents=True, exist_ok=True)
    (output / "evidence").mkdir(exist_ok=True)

    env = os.environ.copy()
    # 尊重调用方显式准备的测试环境（如隔离 pytest venv），系统路径仅作后备。
    env["PATH"] = f"{env.get('PATH', '')}:/opt/homebrew/bin:/usr/local/bin"
    os.environ["PATH"] = env["PATH"]
    # 使用短的独立路径：长输出目录叠加 Socket 后缀会超过 macOS SUN_LEN。
    env["TMPDIR"] = str(ROOT / ".agent" / "t" / f"{timestamp}-{os.getpid()}")
    Path(env["TMPDIR"]).mkdir(parents=True, exist_ok=True)
    data = {
        "schema_version": 2,
        "release": args.release,
        "repeat": args.repeat,
        "source_revision": command_output(["git", "rev-parse", "HEAD"]),
        "worktree_dirty": bool(command_output(["git", "status", "--porcelain"])),
        "started_at": timestamp,
        "binary_version": command_output(["target/release/genome-vr", "--version"]),
        "rustc": command_output(["rustc", "--version"]),
        "go": command_output(["go", "version"]),
        "node": command_output(["node", "--version"]),
        "results": [],
    }

    for iteration in range(1, args.repeat + 1):
        round_evidence = output / "evidence" / f"r{iteration}"
        round_evidence.mkdir(parents=True, exist_ok=True)
        round_env = env.copy()
        round_env["GENOME_EVAL_DIR"] = str(round_evidence)
        if args.suite in {"offline", "all"}:
            for name, command in OFFLINE:
                result = run_command(f"offline-{name}-r{iteration}", command, output, round_env)
                result.update({"scenario": name, "iteration": iteration})
                data["results"].append(result)
        if args.suite in {"real", "all"}:
            for name, target, test in REAL:
                command = [
                    "cargo", "test", "--locked", "--test", target, test,
                    "--", "--ignored", "--nocapture", "--test-threads=1",
                ]
                result = run_command(f"real-{name}-r{iteration}", command, output, round_env)
                result.update({"scenario": name, "iteration": iteration})
                result["metrics"] = database_metrics(round_evidence / test / "work.db")
                data["results"].append(result)

    data["all_passed"] = all(result["passed"] for result in data["results"])
    (output / "results.json").write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n")
    (output / "summary.md").write_text(render_summary(data))
    print(f"评测证据：{output}")
    return 0 if data["all_passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
