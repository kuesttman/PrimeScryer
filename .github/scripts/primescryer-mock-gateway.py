#!/usr/bin/env python3
"""Fake metadata gateway for the image smoke test.

Usage: primescryer-mock-gateway.py <bind-address> <port> <request-log>

Appends "<METHOD> <path?query>" for every request to <request-log>, so the
smoke test can confirm that the configured endpoint, query key included,
reached the gateway. Every answer is a GraphQL error whose message and
extensions echo the full request target, the way a gateway or proxy that
reflects the request URI would, so the smoke test can also confirm that
Scryer keeps the key out of its logs and out of what it returns to clients.
"""

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def main() -> None:
    bind, port, log_path = sys.argv[1], int(sys.argv[2]), sys.argv[3]

    class Handler(BaseHTTPRequestHandler):
        def _answer(self) -> None:
            length = int(self.headers.get("content-length") or 0)
            if length > 0:
                self.rfile.read(length)
            with open(log_path, "a", encoding="utf-8") as log:
                log.write(f"{self.command} {self.path}\n")
            echo = f"{self.command} {self.path}"
            body = json.dumps(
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
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        do_GET = _answer
        do_POST = _answer

        def log_message(self, format: str, *args: object) -> None:
            pass

    ThreadingHTTPServer((bind, port), Handler).serve_forever()


if __name__ == "__main__":
    main()
