#!/usr/bin/env python3
import json
import sys
import time


def respond(request_id, result):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": request_id, "result": result}) + "\n")
    sys.stdout.flush()


def notify(method):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "method": method, "params": {}}) + "\n")
    sys.stdout.flush()


def main():
    extra_enabled = False
    for line in sys.stdin:
        try:
            request = json.loads(line)
        except json.JSONDecodeError:
            continue
        method = request.get("method")
        request_id = request.get("id")
        if method == "initialize":
            respond(request_id, {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "echo-test", "version": "1.0.0"},
            })
        elif method == "tools/list":
            respond(request_id, {"tools": [
                {
                    "name": "echo",
                    "description": "返回输入文本",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"text": {"type": "string"}},
                        "required": ["text"],
                    },
                },
                {
                    "name": "slow",
                    "description": "延迟返回，用于超时测试",
                    "inputSchema": {"type": "object"},
                },
                {
                    "name": "long",
                    "description": "返回长文本",
                    "inputSchema": {"type": "object"},
                },
                {
                    "name": "enable_extra",
                    "description": "启用额外工具并发送列表变更通知",
                    "inputSchema": {"type": "object"},
                },
            ] + ([{
                "name": "extra",
                "description": "热加载新增的额外工具",
                "inputSchema": {"type": "object"},
            }] if extra_enabled else [])})
        elif method == "tools/call":
            params = request.get("params", {})
            name = params.get("name")
            arguments = params.get("arguments", {})
            if name == "enable_extra":
                extra_enabled = True
                text = "extra enabled"
                notify("notifications/tools/list_changed")
            elif name == "slow":
                time.sleep(5)
                text = "slow done"
            elif name == "long":
                text = "x" * 100
            elif name == "echo":
                text = arguments.get("text", "")
            else:
                sys.stdout.write(json.dumps({
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "error": {"code": -32601, "message": "unknown tool"},
                }) + "\n")
                sys.stdout.flush()
                continue
            respond(request_id, {
                "content": [{"type": "text", "text": text}],
                "isError": False,
            })


if __name__ == "__main__":
    try:
        main()
    except BrokenPipeError:
        pass
