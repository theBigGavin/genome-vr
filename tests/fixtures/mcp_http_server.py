#!/usr/bin/env python3
import argparse
import json
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class McpHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, _format, *_args):
        pass

    def send_json(self, payload, session=True):
        body = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        if session:
            self.send_header("Mcp-Session-Id", "echo-http-session")
        self.end_headers()
        self.wfile.write(body)

    def authorized(self):
        token = getattr(self.server, "token", None)
        return token is None or self.headers.get("Authorization") == f"Bearer {token}"

    def do_POST(self):
        if not self.authorized():
            self.send_error(401)
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
            request = json.loads(self.rfile.read(length))
        except (ValueError, json.JSONDecodeError):
            self.send_error(400)
            return
        method = request.get("method")
        request_id = request.get("id")
        if method == "initialize":
            self.send_json({
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "echo-http", "version": "1.0.0"},
                },
            })
        elif method == "tools/list":
            self.send_json({
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {"tools": [{
                    "name": "echo",
                    "description": "通过 HTTP 返回输入文本",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"text": {"type": "string"}},
                        "required": ["text"],
                    },
                }]},
            })
        elif method == "tools/call":
            params = request.get("params", {})
            arguments = params.get("arguments", {})
            self.send_json({
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "content": [{"type": "text", "text": arguments.get("text", "")}],
                    "isError": False,
                },
            })
        else:
            self.send_response(202)
            self.send_header("Content-Length", "0")
            self.end_headers()

    def do_GET(self):
        if not self.authorized():
            self.send_error(401)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "keep-alive")
        self.end_headers()
        try:
            while True:
                self.wfile.write(b": keepalive\n\n")
                self.wfile.flush()
                time.sleep(1)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_DELETE(self):
        if not self.authorized():
            self.send_error(401)
            return
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.end_headers()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--token")
    args = parser.parse_args()
    server = ThreadingHTTPServer(("127.0.0.1", args.port), McpHandler)
    server.token = args.token
    server.daemon_threads = True
    server.serve_forever()


if __name__ == "__main__":
    main()
