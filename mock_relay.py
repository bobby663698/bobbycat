"""
OpenAI-compatible SSE gateway for verifying the real_call chain locally.
Emits a valid plan referencing ids that exist in minimal-project.json (c1/c2, m1).
No real key needed: any Authorization header is accepted.
"""
import json
from http.server import BaseHTTPRequestHandler, HTTPServer

REPLY = json.dumps([
    {
        "id": "cold-open",
        "title": "Cold open on the strongest frame",
        "rationale": "Strongest frame first, then cut.",
        "commands": [
            {"op": "trimClip", "clipId": "c1", "edge": "start", "delta": 0.5}
        ],
    }
], ensure_ascii=False)


class H(BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0))
        self.rfile.read(n)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()
        # Emit the reply in three SSE deltas, as a real gateway would.
        for chunk in [REPLY[:40], REPLY[40:100], REPLY[100:]]:
            data = json.dumps({
                "choices": [{"delta": {"content": chunk}}]
            }, ensure_ascii=False)
            self.wfile.write(f"data: {data}\n\n".encode())
            self.wfile.flush()
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps({
            "data": [{"id": "mock-model"}]
        }).encode())

    def log_message(self, *a):
        pass


if __name__ == "__main__":
    HTTPServer(("127.0.0.1", 8899), H).serve_forever()
