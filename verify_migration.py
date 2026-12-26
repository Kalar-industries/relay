"""Verify migration and the four gateway routes with synthetic data only."""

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
binary = str(args.binary.resolve())
provider_key = "sk-ant-fixture-" + secrets.token_hex(16)
old_client, old_admin = secrets.token_hex(32), secrets.token_hex(32)
calls = []

MESSAGE = {
    "id": "msg_fixture",
    "type": "message",
    "role": "assistant",
    "model": "claude-fixture-1",
    "content": [{"type": "text", "text": "local fixture"}],
    "stop_reason": "end_turn",
    "stop_sequence": None,
    "usage": {"input_tokens": 1, "output_tokens": 2},
}
EVENTS = [
    (
        "message_start",
        {
            "type": "message_start",
            "message": {**MESSAGE, "content": [], "stop_reason": None},
        },
    ),
    (
        "content_block_start",
        {
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "text", "text": ""},
        },
    ),
    (
        "content_block_delta",
        {
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "text_delta", "text": "local fixture"},
        },
    ),
    ("content_block_stop", {"type": "content_block_stop", "index": 0}),
    (
        "message_delta",
        {
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": None},
            "usage": {"output_tokens": 2},
        },
    ),
    ("message_stop", {"type": "message_stop"}),
]


class Claude(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def reply(self, status, body, kind="application/json"):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        path = self.path.split("?")[0]
        key = self.headers.get("X-Api-Key") or self.headers.get(
            "Authorization", ""
        ).removeprefix("Bearer ")
        calls.append((path, key, body.get("model")))
        if key != provider_key:
            return self.reply(401, b'{"type":"error"}')
        if path == "/v1/messages/count_tokens":
            return self.reply(200, b'{"input_tokens":7}')
        if path != "/v1/messages":
            return self.reply(404, b"{}")
        if not body.get("stream"):
            return self.reply(200, json.dumps(MESSAGE).encode())
        stream = "".join(
            f"event: {name}\ndata: {json.dumps(data)}\n\n" for name, data in EVENTS
        ).encode()
        self.reply(200, stream, "text/event-stream")


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def private_dir(path):
    path.mkdir(mode=0o700)
    return path


def private_json(path, document):
    path.write_text(json.dumps(document))
    path.chmod(0o600)


def tool(config, *flags):
    result = subprocess.run(
        [binary, "-config", str(config), *flags],
        capture_output=True,
        text=True,
        timeout=60,
        env=environment,
    )
    output = result.stdout + result.stderr
    for secret in (old_client, old_admin, provider_key, *relay_keys(config)):
        assert secret not in output, "maintenance output leaked a key"
    for private in ("claude-fixture-account", "codex-fixture-account", str(root)):
        assert private not in output, "maintenance output leaked a private name"
    return result.returncode, output


def relay_keys(config):
    document = json.loads(config.read_text())
    return [*document["access"]["api-keys"], document["management"]["secret-key"]]


def request(port, path, key=None, payload=None, stream=False):
    headers = {"Content-Type": "application/json"}
    if path.startswith("/v1/messages"):
        headers["Anthropic-Version"] = "2023-06-01"
    if key:
        headers["Authorization"] = f"Bearer {key}"
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}",
        data=json.dumps(payload).encode() if payload is not None else None,
        headers=headers,
    )
    try:
        with urllib.request.urlopen(req, timeout=20) as response:
            kind = response.headers.get("Content-Type", "")
            assert not stream or kind.startswith("text/event-stream"), kind
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def launch(config, port):
    log = (root / "core.log").open("a")
    process = subprocess.Popen(
        [binary, "-config", str(config), "-local-model"],
        cwd=root,
        stdout=log,
        stderr=log,
        env=environment,
    )
    for _ in range(150):
        assert process.poll() is None, "launcher exited during startup"
        try:
            if request(port, "/v1/models")[0] == 401:
                return process, log
        except urllib.error.URLError:
            pass
        time.sleep(0.1)
    raise AssertionError("launcher did not start")


def stop(process, log):
    process.terminate()
    try:
        process.wait(timeout=10)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()
    log.close()
    assert process.returncode == 0, "launcher did not stop cleanly"


upstream = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Claude)
threading.Thread(target=upstream.serve_forever, daemon=True).start()

with tempfile.TemporaryDirectory(prefix="relay-migration-check-") as temporary:
    root = Path(temporary).resolve()
    environment = {
        "RELAY_CATALOG_SYNC": "off",
        "PATH": os.environ["PATH"],
        "HOME": str(root),
        "TMPDIR": str(root),
        "LANG": "C",
    }
    old_dir, relay_dir = private_dir(root / "old"), private_dir(root / "Relay")
    old_auth, relay_auth = private_dir(old_dir / "oauth"), private_dir(relay_dir / "auth")
    old_port, port = free_port(), free_port()
    old_config, relay_config = old_dir / "config.yaml", relay_dir / "config.yaml"
    private_json(
        old_config,
        {
            "port": old_port,
            "auth-dir": str(old_auth),
            "api-keys": [old_client],
            "remote-management": {"secret-key": old_admin},
            "routing": {
                "strategy": "fill-first",
                "session-affinity": True,
                "session-affinity-ttl": "1h",
            },
            "claude-api-key": [
                {
                    "api-key": provider_key,
                    "base-url": f"http://127.0.0.1:{upstream.server_port}",
                    "models": [
                        {"name": "claude-fixture-1", "alias": "fixture-sonnet"}
                    ],
                }
            ],
        },
    )
    client, admin = secrets.token_hex(32), secrets.token_hex(32)
    private_json(
        relay_config,
        {
            "config-version": 8,
            "server": {"host": "127.0.0.1", "port": port},
            "access": {"api-keys": [client]},
            "management": {"secret-key": admin},
            "oauth": {"auth-dir": str(relay_auth)},
            "routing": {"strategy": "fill-first", "session-affinity": True},
        },
    )
    for name, kind in [
        ("claude-fixture-account.json", "claude"),
        ("codex-fixture-account.json", "codex"),
    ]:
        private_json(
            old_auth / name,
            {"type": kind, "disabled": True, "refresh_token": secrets.token_hex(8)},
        )
    originals = {p.name: p.stat().st_ino for p in old_auth.iterdir()}

    with socket.socket() as squatter:
        squatter.bind(("127.0.0.1", old_port))
        squatter.listen()
        code, output = tool(relay_config, "-migrate-from", str(old_config), "-import-accounts")
        assert code != 0 and "still running" in output, output
    assert {p.name for p in old_auth.iterdir()} == set(originals)
    print("PASS import refused while the old proxy port is open")

    code, output = tool(relay_config, "-migrate-from", str(old_config), "-import-accounts")
    assert code == 0, output
    assert "Moved into Relay 2 account(s)" in output, output
    assert not list(old_auth.iterdir())
    assert {p.name: p.stat().st_ino for p in relay_auth.iterdir()} == originals
    assert all(p.stat().st_mode & 0o777 == 0o600 for p in relay_auth.iterdir())
    migrated = relay_config.read_text()
    assert old_client not in migrated and old_admin not in migrated
    assert relay_keys(relay_config) == [client, admin]
    print("PASS config migrated without old keys; accounts moved, not copied")

    code, output = tool(relay_config, "-return-accounts-to", str(old_config))
    assert code == 0 and "Returned to the old proxy 2 account(s)" in output, output
    assert {p.name: p.stat().st_ino for p in old_auth.iterdir()} == originals
    assert not list(relay_auth.iterdir())
    print("PASS fallback moved the same credential files back")

    process, log = launch(relay_config, port)
    try:
        status, body = request(port, "/v1/models", client)
        assert status == 200 and b"fixture-sonnet" in body, (status, body[:300])
        assert request(port, "/v1/models", old_client)[0] == 401
        print("PASS GET /v1/models lists the migrated Claude API key model")
        message = {
            "model": "fixture-sonnet",
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "fixture"}],
        }
        status, body = request(port, "/v1/messages", client, message)
        assert status == 200 and json.loads(body)["content"][0]["text"] == "local fixture", (
            status,
            body[:300],
        )
        status, body = request(port, "/v1/messages", client, {**message, "stream": True}, True)
        assert status == 200 and b"event: message_stop" in body and b"local fixture" in body, (
            status,
            body[:300],
        )
        print("PASS POST /v1/messages plain and streaming")
        status, body = request(port, "/v1/messages/count_tokens", client, message)
        tokens = json.loads(body).get("input_tokens") if status == 200 else None
        assert isinstance(tokens, int) and tokens > 0, (status, body[:300])
        print("PASS POST /v1/messages/count_tokens")
        responses = {"model": "fixture-sonnet", "input": "fixture", "max_output_tokens": 16}
        status, body = request(port, "/v1/responses", client, responses)
        assert status == 200 and b"local fixture" in body, (status, body[:300])
        status, body = request(port, "/v1/responses", client, {**responses, "stream": True}, True)
        assert status == 200 and b"response.completed" in body and b"local fixture" in body, (
            status,
            body[:300],
        )
        print("PASS POST /v1/responses plain and streaming")
        assert calls and all(
            key == provider_key and model == "claude-fixture-1" for _, key, model in calls
        ), "upstream saw an unexpected key or model"
        assert "/v1/messages" in {path for path, _, _ in calls}
    finally:
        stop(process, log)

    code, output = tool(relay_config, "-rotate-client-key")
    assert code == 0, output
    rotated = relay_keys(relay_config)[0]
    assert rotated != client and len(rotated) == 64
    process, log = launch(relay_config, port)
    try:
        assert request(port, "/v1/models", client)[0] == 401
        assert request(port, "/v1/models", rotated)[0] == 200
    finally:
        stop(process, log)
    print("PASS rotated client key replaces the previous key")
    for secret in (old_client, old_admin, provider_key, client, rotated):
        assert secret.encode() not in (root / "core.log").read_bytes(), "core log leaked a key"
upstream.shutdown()
