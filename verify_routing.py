"""Verify local authentication and quota failover without provider accounts."""

import argparse
import http.server
import json
import os
import secrets
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

urllib.request.install_opener(
    urllib.request.build_opener(urllib.request.ProxyHandler({}))
)

parser = argparse.ArgumentParser()
parser.add_argument("binary", type=Path)
args = parser.parse_args()
calls = []
health_calls = []


class Upstream(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        health_calls.append(self.path)
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"data": []}')

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        account = self.headers.get("Authorization", "").removeprefix("Bearer ")
        calls.append(account)
        if account == "fixture-high":
            self.send_response(429)
            self.send_header("Content-Type", "application/json")
            self.send_header("Retry-After", "60")
            self.end_headers()
            self.wfile.write(
                b'{"error":{"message":"quota exhausted","type":"insufficient_quota"}}'
            )
            return
        self.send_response(200)
        self.send_header(
            "Content-Type",
            "text/event-stream" if body.get("stream") else "application/json",
        )
        self.end_headers()
        if body.get("stream"):
            chunks = [
                {
                    "id": "fixture",
                    "object": "chat.completion.chunk",
                    "model": "fixture-model",
                    "choices": [
                        {
                            "index": 0,
                            "delta": {"role": "assistant", "content": "local fixture"},
                            "finish_reason": None,
                        }
                    ],
                },
                {
                    "id": "fixture",
                    "object": "chat.completion.chunk",
                    "model": "fixture-model",
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                },
            ]
            for chunk in chunks:
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.write(b"data: [DONE]\n\n")
        else:
            self.wfile.write(
                json.dumps(
                    {
                        "id": "fixture",
                        "object": "chat.completion",
                        "created": 1,
                        "model": "fixture-model",
                        "choices": [
                            {
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": "local fixture",
                                },
                                "finish_reason": "stop",
                            }
                        ],
                        "usage": {
                            "prompt_tokens": 1,
                            "completion_tokens": 1,
                            "total_tokens": 2,
                        },
                    }
                ).encode()
            )


upstream = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
threading.Thread(target=upstream.serve_forever, daemon=True).start()
with socket.socket() as probe:
    probe.bind(("127.0.0.1", 0))
    port = probe.getsockname()[1]
client_key, management_key = secrets.token_hex(32), secrets.token_hex(32)

with tempfile.TemporaryDirectory(prefix="private-proxy-check-") as temporary:
    root = Path(temporary)
    config = root / "config.yaml"
    providers = [
        {
            "name": name,
            "priority": priority,
            "base-url": f"http://127.0.0.1:{upstream.server_port}/v1",
            "api-key-entries": [{"api-key": name}],
            "models": [{"name": "fixture-model", "alias": "fixture-model"}],
        }
        for name, priority in [("fixture-high", 100), ("fixture-low", 10)]
    ]
    config.write_text(
        json.dumps(
            {
                "host": "127.0.0.1",
                "port": port,
                "auth-dir": str(root / "oauth"),
                "api-keys": [client_key],
                "remote-management": {
                    "secret-key": management_key,
                    "allow-remote": False,
                    "disable-control-panel": True,
                },
                "routing": {
                    "strategy": "fill-first",
                    "session-affinity": True,
                    "session-affinity-ttl": "1h",
                },
                "request-log": False,
                "openai-compatibility": providers,
            }
        )
    )
    config.chmod(0o600)
    log = (root / "core.log").open("w")
    process = subprocess.Popen(
        [str(args.binary.resolve()), "-config", str(config), "-local-model"],
        cwd=root,
        stdout=log,
        stderr=log,
        env={
            "RELAY_CATALOG_SYNC": "off",
            "PATH": os.environ["PATH"],
            "HOME": str(root),
            "TMPDIR": str(root),
            "LANG": "C",
        },
    )

    def request(path, key=None, payload=None, origin=None):
        headers = {"Content-Type": "application/json"}
        if key:
            headers["Authorization"] = f"Bearer {key}"
        if origin:
            headers["Origin"] = origin
        req = urllib.request.Request(
            f"http://127.0.0.1:{port}{path}",
            data=json.dumps(payload).encode() if payload else None,
            headers=headers,
        )
        try:
            with urllib.request.urlopen(req, timeout=10) as response:
                return response.status, response.read()
        except urllib.error.HTTPError as error:
            return error.code, error.read()

    try:
        for _ in range(100):
            if process.poll() is not None:
                raise AssertionError("Core exited before listening")
            try:
                status, _ = request("/v1/models")
                break
            except urllib.error.URLError:
                time.sleep(0.1)
        else:
            raise AssertionError("Core did not start")
        assert status == 401
        assert request("/v1/models", "wrong-key")[0] == 401
        assert request("/v1/models", management_key)[0] == 401
        assert request("/v1/models", client_key)[0] == 200
        assert (
            request("/v1/models", client_key, origin="https://untrusted.example")[0]
            == 403
        )
        assert request("/v0/management/config", client_key)[0] == 401
        assert request("/v0/management/config", management_key)[0] == 200
        payload = {
            "model": "fixture-model",
            "messages": [{"role": "user", "content": "fixture"}],
        }
        status, body = request("/v1/chat/completions", client_key, {**payload, "max_tokens": 1})
        assert status == 200 and b"local fixture" in body, (status, body)
        assert calls[:2] == ["fixture-high", "fixture-low"], calls
        status, body = request(
            "/v1/chat/completions", client_key, {**payload, "stream": True}
        )
        assert status == 200 and b"[DONE]" in body, (status, body)
        assert calls[-1] == "fixture-low", calls
        for path, data in [
            ("/v1/messages", {**payload, "max_tokens": 1}),
            ("/v1/responses", {"model": "fixture-model", "input": "fixture", "max_output_tokens": 16}),
        ]:
            status, body = request(path, client_key, data)
            assert status == 200 and b"local fixture" in body, (
                path,
                status,
                body[:300],
            )
            print("PASS", path, "returned fixture content")
        for _ in range(30):
            status, body = request("/relay/requests", management_key)
            activity = json.loads(body)
            if len(activity["samples"]) >= 5:
                break
            time.sleep(0.1)
        assert status == 200 and len(activity["samples"]) >= 5, activity
        assert any(sample["failed"] for sample in activity["samples"])
        assert {s["client"] for s in activity["samples"]} == {"Chat Completions", "Messages", "Responses"}
        cooling = [a for a in activity["accounts"] if a["cooldowns"]]
        assert len(cooling) == 1
        blocked = cooling[0]
        assert any(c["scope"] == "model" and c["model_key"] == "fixture-model" for c in blocked["cooldowns"])
        assert any(sample["tokens"] == 2 for sample in activity["samples"])
        indexes = {account["auth_index"] for account in activity["accounts"]}
        assert all(sample["auth_index"] in indexes for sample in activity["samples"])
        assert b"fixture-high" not in body and b"fixture-low" not in body
        clear = {"action": "clear-local", "auth_index": blocked["auth_index"], "identity": blocked["identity"]}
        before = list(calls)
        assert request("/relay/account", client_key, clear)[0] == 401
        assert request("/relay/account", management_key, clear)[0] == 400
        clear["confirm"] = "clear-local:" + blocked["auth_index"]
        assert request("/relay/account", management_key, dict(clear, identity="stale"))[0] == 409
        assert request("/relay/account", management_key, clear)[0] == 200
        assert all(a["cooldowns"] == [] for a in json.loads(request("/relay/requests", management_key)[1])["accounts"])
        assert before == calls and not health_calls
        assert request("/relay/requests", client_key)[0] == 401
        assert request("/v0/management/api-call", management_key, {"url": "http://127.0.0.1"})[0] == 404
        assert json.loads(request("/relay/version", management_key)[1])["sdk_version"].startswith("v8.")
        before = len(calls)
        for account in activity["accounts"]:
            status, body = request("/relay/probe", management_key, {"auth_index": account["auth_index"], "identity": account["identity"]})
            assert status == 200 and json.loads(body)["status_code"] == 200
        assert health_calls and all(path == "/v1/models" for path in health_calls), health_calls
        assert len(calls) == before
        assert request("/relay/probe", management_key, {"auth_index": activity["accounts"][0]["auth_index"], "url": "https://example.com"})[0] == 400
        print("PASS bounded real SDK usage events, API key mapping, version and narrow gate")
        assert not list(root.rglob("error-*.log")), (
            "Disabled request logging wrote an error body"
        )
        print(
            "PASS: auth, separate management key, foreign-origin rejection, priority, 429 failover, cooldown, streaming"
        )
    finally:
        process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        log.close()
        upstream.shutdown()
    assert process.returncode == 0, "launcher did not stop cleanly"
