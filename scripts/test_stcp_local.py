#!/usr/bin/env python3
"""用临时 frps、mini1 STCP 代理和真实 Go visitor 验收 loopback 只读链路。"""

from __future__ import annotations

import datetime as dt
import json
import os
from pathlib import Path
import secrets
import shlex
import socket
import subprocess
import time

ROOT = Path(__file__).resolve().parent.parent
TOOLS = ROOT / ".agent" / "ios-tools"
RUN_ID = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ") + "-" + secrets.token_hex(3)
WORK = ROOT / ".agent" / "stcp" / RUN_ID
REMOTE = f"/Users/mac/.genome-stcp/stcp-{RUN_ID}"


def run(command, **kwargs):
    return subprocess.run(command, check=True, **kwargs)


def free_port() -> int:
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def gateway_token() -> str:
    source = r'''import pathlib,re
text=pathlib.Path.home().joinpath("Library/Application Support/Genome/config/config.extends.toml").read_text()
match=re.search(r"\[gateway\][\s\S]*?auth_token\s*=\s*[\"']([^\"']+)", text)
assert match
print(match.group(1))'''
    return subprocess.check_output(
        ["ssh", "mini1", "python3", "-"], input=source, text=True
    ).strip()


def main() -> None:
    WORK.mkdir(parents=True)
    # 测试只使用两端 loopback；SSH 反向端口只负责测试连通，不属于 App 组网。
    host_ip = "127.0.0.1"
    frps_port = free_port()
    visitor_port = free_port()
    server_name = "genome-mini1-" + RUN_ID
    frps_token = secrets.token_hex(24)
    stcp_secret = secrets.token_hex(24)
    node_token = gateway_token()
    frps_config = WORK / "frps.toml"
    frps_config.write_text(
        f'bindAddr = "{host_ip}"\nbindPort = {frps_port}\n'
        f'auth.token = "{frps_token}"\nlog.to = "frps.log"\nlog.level = "warn"\n'
    )
    frps_log = (WORK / "frps.log").open("w")
    frpc_log = (WORK / "frpc.log").open("w")
    frps = None
    provider = None
    tunnel = None
    try:
        frps = subprocess.Popen(
            [str(TOOLS / "bin" / "frps"), "--config", str(frps_config)],
            cwd=WORK,
            stdout=frps_log,
            stderr=subprocess.STDOUT,
        )
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if frps.poll() is not None:
                raise RuntimeError("frps 提前退出")
            try:
                with socket.create_connection((host_ip, frps_port), timeout=0.5):
                    break
            except OSError:
                time.sleep(0.1)
        else:
            raise RuntimeError("frps 启动超时")

        tunnel = subprocess.Popen(
            ["ssh", "-R", f"{frps_port}:127.0.0.1:{frps_port}", "mini1", "-N"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        time.sleep(0.5)
        run(["ssh", "mini1", f"mkdir -p {shlex.quote(REMOTE)}"], timeout=30)
        run(
            ["scp", str(TOOLS / "bin" / "frpc"), f"mini1:{shlex.quote(REMOTE + '/frpc')}"],
            timeout=180,
        )
        visitor_config = f'''serverAddr = "{host_ip}"
serverPort = {frps_port}
auth.token = "{frps_token}"
loginFailExit = false
log.to = "frpc.log"
log.level = "warn"

[[proxies]]
name = "{server_name}"
type = "stcp"
secretKey = "{stcp_secret}"
localIP = "127.0.0.1"
localPort = 18080

[proxies.transport]
useEncryption = true
useCompression = false
'''
        run(["ssh", "mini1", f"cat > '{REMOTE}/frpc.toml'"], input=visitor_config, text=True, timeout=30)
        provider = subprocess.Popen(
            [
                "ssh", "mini1",
                f"cd '{REMOTE}' && echo $$ > frpc.pid && exec ./frpc --config frpc.toml",
            ],
            stdout=frpc_log,
            stderr=subprocess.STDOUT,
        )
        options = json.dumps({
            "serverAddress": host_ip,
            "serverPort": frps_port,
            "serverName": server_name,
            "secretKey": stcp_secret,
            "authToken": frps_token,
            "bindPort": visitor_port,
        })
        env = os.environ.copy()
        env.update({
            "PATH": f"/opt/homebrew/bin:{TOOLS / 'bin'}:{env.get('PATH', '')}",
            "GOPATH": str(TOOLS / "gopath"),
            "GOPROXY": "https://goproxy.cn,direct",
            "FRP_OPTIONS": options,
            "GENOME_GATEWAY_TOKEN": node_token,
        })
        run(
            ["go", "run", "-tags", "noweb", "./cmd/stcp-probe"],
            cwd=ROOT / "apps" / "genome-ios" / "frp-mobile",
            env=env,
            timeout=180,
        )
        print(f"证据目录：{WORK}")
    finally:
        if provider is not None:
            provider.terminate()
            try:
                provider.wait(timeout=5)
            except subprocess.TimeoutExpired:
                provider.kill()
        subprocess.run(
            ["ssh", "mini1", f"if [ -f '{REMOTE}/frpc.pid' ]; then kill -TERM $(cat '{REMOTE}/frpc.pid') 2>/dev/null || true; fi"],
            timeout=15,
            check=False,
        )
        if frps is not None:
            frps.terminate()
            try:
                frps.wait(timeout=5)
            except subprocess.TimeoutExpired:
                frps.kill()
        if tunnel is not None:
            tunnel.terminate()
            try:
                tunnel.wait(timeout=5)
            except subprocess.TimeoutExpired:
                tunnel.kill()
        frps_log.close()
        frpc_log.close()


if __name__ == "__main__":
    main()
