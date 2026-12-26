import contextlib
import http.client
import json
import os
import secrets
import socket
import subprocess
import tempfile
import time
from pathlib import Path
from urllib.parse import urlencode

binary = Path(__file__).resolve().parent / "cpa-launcher"
client, management, environment = (secrets.token_hex(32) for _ in range(3))


def request(port, path, key=None, origin=None, method="GET", data=None, extra=None):
    headers = {"Content-Type": "application/json"}
    if key:
        headers["Authorization"] = "Bearer " + key
    if origin:
        headers["Origin"] = origin
    headers.update(extra or {})
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request(method, path, json.dumps(data) if data else None, headers)
        res = conn.getresponse()
        return res.status, res.headers, res.read()
    finally:
        conn.close()


def listeners(process):
    result = subprocess.check_output(
        ["lsof", "-nP", "-a", "-p", str(process.pid), "-iTCP", "-sTCP:LISTEN"],
        text=True,
    )
    return {line.split()[-2] for line in result.splitlines()[1:]}


@contextlib.contextmanager
def fixture(keys, desktop=False):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        config = root / "config.yaml"
        (root / "auth").mkdir(mode=0o700)
        account = root / "auth" / "fixture.json"
        account.write_text(
            json.dumps({"type": "fixture", "priority": 2, "disabled": True})
        )
        account.chmod(0o644)
        settings = {
            "config-version": 8,
            "server": {"port": port},
            "access": {"api-keys": keys},
            "management": {"secret-key": management},
            "oauth": {"auth-dir": str(root / "auth")},
        }
        config.write_text(json.dumps(settings))
        config.chmod(0o600)
        env = {
            "RELAY_CATALOG_SYNC": "off",
            "PATH": os.environ["PATH"],
            "HOME": tmp,
            "TMPDIR": tmp,
            "MANAGEMENT_PASSWORD": environment,
        }
        with (root / "out").open("w") as log:
            p = subprocess.Popen(
                [binary, "-config", config, "-local-model"]
                + (["-exit-on-stdin-close"] if desktop else []),
                stdin=subprocess.PIPE if desktop else None,
                cwd=root,
                env=env,
                stdout=log,
                stderr=log,
            )
            try:
                for _ in range(100):
                    assert p.poll() is None, "launcher stopped"
                    try:
                        assert request(port, "/v1/models")[0] == 401
                        break
                    except ConnectionRefusedError:
                        time.sleep(0.1)
                else:
                    raise TimeoutError()
                yield root, p, port, settings
            finally:
                p.terminate()
                try:
                    p.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()
            assert p.returncode == 0, "SIGTERM did not cleanly stop the launcher"
            assert not list(root.glob("cpa-launcher-*")), (
                "runtime directory left after exit"
            )


with fixture([client], desktop=True) as (_, process, port, _):
    assert request(port, "/v1/models", client)[0] == 200
    process.stdin.close()
    assert process.wait(timeout=10) == 0
    print("PASS desktop pipe closure stops launcher")


with fixture([]) as (_, _, port, _):
    assert request(port, "/v1/models", client)[0] == 401
    print("PASS empty keys reject anonymous and arbitrary credentials")

with fixture([client]) as (root, process, port, settings):
    assert request(port, "/v1/models", extra={"X-Api-Key": client})[0] == 200
    assert request(port, "/v1/models", client, extra={"X-Api-Key": client})[0] in (
        400,
        401,
    )
    for path in ("/v1/responses", "/v1/messages", "/v1/messages/count_tokens"):
        assert request(port, path, method="POST")[0] == 401
    assert request(port, "/v1/responses")[0] == 401
    assert request(port, "/v0/management/auth-files", client)[0] == 401
    assert request(port, "/v0/management/config.yaml", management, method="PUT")[0] in (
        403,
        404,
        405,
    )
    print("PASS client headers, route authentication, management isolation")
    base = {f"127.0.0.1:{port}"}
    assert listeners(process) == base
    assert (root / "auth").stat().st_mode & 0o777 == 0o700
    assert request(port, "/management.html")[0] == 404
    assert request(port, "/v0/management/config", environment)[0] == 401
    assert request(port, "/v0/management/config", management)[0] == 200
    assert request(port, "/v1/models", client)[0] == 200
    print(
        "PASS loopback, private auth directory, dashboard off, environment password ignored"
    )
    account = root / "auth" / "fixture.json"
    status, _, _ = request(
        port,
        "/v0/management/auth-files/fields",
        management,
        method="PATCH",
        data={"name": "fixture.json", "priority": 7},
    )
    assert status == 200, status
    assert json.loads(account.read_text())["priority"] == 7
    assert account.stat().st_mode & 0o777 == 0o600
    print("PASS priority update rewrites synthetic credential owner-only")
    for origin in (
        "https://untrusted.example",
        "null",
        "http://127.0.0.1.evil.example",
        "http://user@localhost",
    ):
        status, headers, _ = request(port, "/v1/models", client, origin)
        assert status == 403 and "Access-Control-Allow-Origin" not in headers
    for method, expected in [("OPTIONS", 204), ("GET", 200)]:
        origin = "http://127.0.0.1:1420"
        status, headers, _ = request(port, "/v1/models", client, origin, method)
        assert status == expected and headers.get_all(
            "Access-Control-Allow-Origin"
        ) == [origin], (status, headers)
        if method == "OPTIONS":
            for header in ["authorization", "x-client-request-id"]:
                assert header in headers["Access-Control-Allow-Headers"].lower()
    print("PASS foreign origins, desktop preflight and actual response")
    marker = secrets.token_hex(24)
    status, _, _ = request(
        port,
        "/v1/chat/completions",
        client,
        method="POST",
        data={
            "model": "fixture-unknown",
            "messages": [{"role": "user", "content": marker}],
        },
    )
    assert status >= 400
    time.sleep(0.4)
    assert not list(root.rglob("error-*.log"))
    assert not any(
        marker.encode() in f.read_bytes() for f in root.rglob("*") if f.is_file()
    )
    print("PASS failed prompt absent from files", status)
    for provider, callback, route, url_part in [
        ("anthropic", 54545, "/callback", "code_challenge="),
        ("codex", 1455, "/auth/callback", "code_challenge="),
        ("antigravity", 51121, "/oauth-callback", "https://accounts.google.com/o/oauth2/v2/auth?"),
    ]:
        path = f"/v0/management/{provider}-auth-url?is_webui=true"
        status, response_headers, body = request(port, path, management)
        assert status == 200, (provider, status)
        state = json.loads(body)["state"]
        assert state and url_part in json.loads(body)["url"]
        assert "no-store" in response_headers.get("Cache-Control", "")
        assert listeners(process) == base | {f"127.0.0.1:{callback}"}
        assert request(callback, route + "?state=wrong&error=access_denied")[0] == 400
        assert (
            request(port, "/v0/management/oauth-callback", management, method="POST")[0]
            == 404
        )
        status = request(
            callback,
            route + "?" + urlencode({"state": state, "error": "access_denied"}),
        )[0]
        assert status == 200, (provider, status)
        for attempt in range(30):
            status, _, result = request(
                port,
                "/v0/management/get-auth-status?" + urlencode({"state": state}),
                management,
            )
            if status == 200 and json.loads(result).get("status") == "error":
                break
            time.sleep(0.1)
        else:
            raise AssertionError("core did not record cancelled OAuth request")
        assert listeners(process) == base
        print(
            "PASS",
            provider,
            "loopback, state check, synthetic cancellation, listener closed",
        )
    output = (root / "out").read_bytes()
    for label, secret in {
        "client": client,
        "management": management,
        "env": environment,
        "state": state,
    }.items():
        assert secret.encode() not in output, f"sensitive {label} field in log"
    activity = json.loads(request(port, "/relay/requests", management)[2])
    selected = next(a for a in activity["accounts"] if a["name"] == "fixture.json")
    identity = {"auth_index": selected["auth_index"], "identity": selected["identity"]}
    assert request(port, "/relay/account", management, method="POST", data={**identity, "identity": "stale", "action": "delete", "confirm": "fixture.json"})[0] == 409
    assert account.exists()
    assert request(port, "/relay/account", management, method="POST", data={**identity, "action": "label", "label": "Fixture label"})[0] == 200
    assert json.loads(account.read_text())["label"] == "Fixture label"
    assert request(port, "/relay/account", management, method="POST", data={**identity, "action": "enabled", "disabled": False})[0] == 200
    assert json.loads(account.read_text())["disabled"] is False
    assert request(port, "/relay/account", management, method="POST", data={**identity, "action": "delete", "confirm": "wrong.json"})[0] == 400
    assert account.exists()
    assert request(port, "/relay/account", management, method="POST", data={**identity, "action": "delete", "confirm": "fixture.json"})[0] == 200
    assert not account.exists()
    print("PASS account identity checks, label, enable and confirmed single-account delete")
    settings["access"]["api-keys"] = []
    (root / "config.yaml").write_text(json.dumps(settings))
    for delay in (0, 2):
        time.sleep(delay)
        for key in (None, client, management):
            assert request(port, "/v1/models", key)[0] == 401
    print(
        "PASS config change denies new requests immediately and after watcher interval"
    )
