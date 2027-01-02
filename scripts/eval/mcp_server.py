#!/usr/bin/env python3
"""A small shop as an MCP server, for live_tools.py. Python's standard library only.

    mcp_server.py          speaks MCP on stdin and stdout
    mcp_server.py 8123     serves Streamable HTTP on http://127.0.0.1:8123/mcp
"""

from __future__ import annotations

import http.server
import json
import sys
from typing import Any

STOCK = {"barn owl plush": (12, "18.50"), "heron mug": (0, "9.00")}
# The one row a question about the long list asks for. It is far past any size limit.
LATE_ROW = "sku-4711 kestrel whistle 93.17"


def tool(name: str, description: str, **properties: Any) -> dict[str, Any]:
    schema = {"type": "object", "properties": properties, "required": list(properties)}
    return {"name": name, "description": description, "inputSchema": schema}


TOOLS = [
    tool(
        "stock_of",
        "How many of an item the shop has, and its price.",
        item={"type": "string"},
    ),
    tool(
        "place_order",
        "Order an item from the shop. Returns the order number.",
        item={"type": "string"},
        count={"type": "integer", "minimum": 1},
    ),
    tool("price_list", "Every item the shop can get, one per line: its sku, name and price."),
]


def run(name: str, args: dict[str, Any]) -> tuple[str, bool]:
    """The tool's text, and whether it failed."""
    if name == "price_list":
        rows = [f"sku-{n:04} spare part {n} {n / 100:.2f}" for n in range(1, 6001)]
        rows[4710] = LATE_ROW
        return "\n".join(rows), False
    item = str(args.get("item", "")).lower()
    found = next((key for key in STOCK if key in item or item in key), None)
    if not item or found is None:
        return f"the shop has no item called {args.get('item')!r}", True
    left, price = STOCK[found]
    if name == "stock_of":
        return f"{found}: {left} left, {price} each", False
    if int(args.get("count", 1)) > left:
        return f"cannot order: {found} is sold out ({left} left)", True
    return f"order SO-7731: {args.get('count')} x {found}", False


def answer(message: dict[str, Any]) -> dict[str, Any] | None:
    """The reply to one JSON-RPC message, or None for a notification."""
    if "id" not in message:
        return None
    params = message.get("params") or {}
    result: dict[str, Any] = {}
    if message["method"] == "initialize":
        result = {
            "protocolVersion": params.get("protocolVersion"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "shop", "version": "1"},
        }
    elif message["method"] == "tools/list":
        result = {"tools": TOOLS}
    elif message["method"] == "tools/call":
        text, failed = run(params.get("name", ""), params.get("arguments") or {})
        result = {"content": [{"type": "text", "text": text}], "isError": failed}
    return {"jsonrpc": "2.0", "id": message["id"], "result": result}


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args: Any) -> None:
        pass

    def do_GET(self) -> None:  # noqa: N802
        self.reply(405, b"")

    def do_POST(self) -> None:  # noqa: N802
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        reply = answer(json.loads(body))
        if reply is None:
            self.reply(202, b"")
        else:
            self.reply(200, json.dumps(reply).encode())

    def reply(self, status: int, body: bytes) -> None:
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.send_header("mcp-session-id", "shop")
        self.end_headers()
        self.wfile.write(body)


def serve(port: int = 0) -> http.server.ThreadingHTTPServer:
    """The HTTP server, not started. Port 0 takes a free one."""
    return http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)


if __name__ == "__main__":
    if len(sys.argv) > 1:
        serve(int(sys.argv[1])).serve_forever()
    for line in sys.stdin:
        reply = answer(json.loads(line))
        if reply is not None:
            print(json.dumps(reply), flush=True)
