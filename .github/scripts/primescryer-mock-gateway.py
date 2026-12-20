#!/usr/bin/env python3
"""Fake metadata gateway for the image smoke test.

Usage: primescryer-mock-gateway.py <bind-address> <port> <request-log>

The key Scryer should send comes from the MOCK_GATEWAY_KEY environment
variable, never from the command line. For every request the fake gateway
appends one JSON line to <request-log> with the method, the path, how many
"key" query parameters arrived, whether exactly one arrived with the expected
value, and the GraphQL operation names it saw. The key itself is never
written to the log.

Every answer is a GraphQL error whose message and extensions echo the full
request target, the way a gateway or proxy that reflects the request URI
would, so the smoke test can also confirm that Scryer keeps the key out of
its logs and out of what it returns to clients.
"""

import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit


def operation_names(query: dict, body: bytes) -> list:
    names = list(query.get("operationName", []))
    if body:
        try:
            payload = json.loads(body)
        except ValueError:
            payload = None
        items = payload if isinstance(payload, list) else [payload]
        for item in items:
            if isinstance(item, dict) and isinstance(item.get("operationName"), str):
                names.append(item["operationName"])
    return names


def main() -> None:
    bind, port, log_path = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    expected_key = os.environ.get("MOCK_GATEWAY_KEY", "")

    class Handler(BaseHTTPRequestHandler):
        def _answer(self) -> None:
            length = int(self.headers.get("content-length") or 0)
            body = self.rfile.read(length) if length > 0 else b""
            target = urlsplit(self.path)
            query = parse_qs(target.query, keep_blank_values=True)
            keys = query.get("key", [])
            record = {
                "method": self.command,
                "path": target.path,
                "key_count": len(keys),
                "key_ok": bool(expected_key) and keys == [expected_key],
                "operations": operation_names(query, body),
            }
            with open(log_path, "a", encoding="utf-8") as log:
                log.write(json.dumps(record) + "\n")
            echo = f"{self.command} {self.path}"
            answer = json.dumps(
                {
                    "errors": [
                        {
                            "message": f"mock gateway refused {echo}",
                            "extensions": {"code": "MOCK_GATEWAY", "request": echo},
                        }
                    ]
                }
            ).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(answer)))
            self.end_headers()
            self.wfile.write(answer)

        do_GET = _answer
        do_POST = _answer

        def log_message(self, format: str, *args: object) -> None:
            pass

    ThreadingHTTPServer((bind, port), Handler).serve_forever()


if __name__ == "__main__":
    main()
