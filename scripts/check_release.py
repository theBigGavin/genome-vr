#!/usr/bin/env python3
"""构建 release，并检查已知测试专用符号没有混入二进制。"""

from pathlib import Path
import subprocess
import sys

BINARY = Path("target/release/genome-vr")
FORBIDDEN_SYMBOLS = [
    "slice_gate_",
    "approved_go_project_commands",
    "real_failure_resumes",
    "FallibleProvider",
    "MockProvider",
    "test_evidence_requires",
]


def main() -> int:
    subprocess.run(["cargo", "build", "--release"], check=True)
    if not BINARY.is_file():
        print(f"发布二进制不存在：{BINARY}", file=sys.stderr)
        return 1

    data = BINARY.read_bytes()
    leaked = [symbol for symbol in FORBIDDEN_SYMBOLS if symbol.encode() in data]
    if leaked:
        print("发布二进制包含测试专用符号：", file=sys.stderr)
        for symbol in leaked:
            print(f"- {symbol}", file=sys.stderr)
        print("请检查测试辅助代码是否缺少 #[cfg(test)] 隔离。", file=sys.stderr)
        return 1

    print(f"发布二进制测试隔离检查通过：{BINARY}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
