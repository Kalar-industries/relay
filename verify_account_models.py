"""Exercise real SDK model registration and credential persistence offline."""

import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

binary = Path(sys.argv[1]).resolve()
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
client, admin = secrets.token_hex(32), secrets.token_hex(32)
with socket.socket() as probe:
    probe.bind(("127.0.0.1", 0))
    port = probe.getsockname()[1]


def request(path, body=None, key=admin, method=None):
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}",
        data=json.dumps(body).encode() if body else None,
        headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"},
        method=method,
    )
    try:
        with opener.open(req, timeout=5) as response:
            return response.status, json.load(response)
    except urllib.error.HTTPError as error:
        return error.code, None


def accounts():
    return {a["name"]: a for a in request("/relay/requests")[1]["accounts"]}


def change(account, model, enabled):
    return dict(action="model", auth_index=account["auth_index"],
                identity=account["identity"], model=model, enabled=enabled)


with tempfile.TemporaryDirectory(prefix="relay-models-") as temp:
    root = Path(temp)
    auth = root / "auth"
    auth.mkdir(mode=0o700)
    config = root / "config.json"
    target = "claude-sonnet-4-6"
    aliases = ["quick", "fast"]
    rules = ["*haiku*"]
    config.write_text(json.dumps({
        "config-version": 8, "server": {"host": "127.0.0.1", "port": port},
        "access": {"api-keys": [client]}, "management": {"secret-key": admin},
        "oauth": {"auth-dir": str(auth), "excluded-models": {"claude": rules},
                  "model-alias": {"claude": [{"name": target, "alias": a} for a in aliases]}},
    }))
    config.chmod(0o600)
    for name in ("a", "b", "disabled"):
        path = auth / f"{name}.json"
        path.write_text(json.dumps({"type": "claude", "prefix": name,
                                    "priority": 13, "disabled": name == "disabled"}))
        path.chmod(0o600)
    sibling = (auth / "b.json").read_bytes()
    account = auth / "a.json"
    original_config = config.read_bytes()
    for restart in (False, True):
        process = subprocess.Popen(
            [str(binary), "-config", str(config), "-local-model"],
            cwd=root, stdout=subprocess.DEVNULL,
            env={"PATH": os.environ["PATH"], "HOME": temp, "TMPDIR": temp,
                 "RELAY_CATALOG_SYNC": "off"},
        )
        try:
            for _ in range(100):
                assert process.poll() is None
                try:
                    registered = accounts()
                    if len(registered) == 3 and registered["b.json"]["models"]:
                        break
                except urllib.error.URLError:
                    pass
                time.sleep(0.1)
            current = accounts()
            a = current["a.json"]
            assert all("b/" + alias in current["b.json"]["models"] for alias in aliases), current
            assert {"id": target, "enabled": not restart} in a["model_access"], a
            body = change(a, target, restart)
            for invalid in [dict(body, identity="stale"), dict(body, model="quick"),
                            dict(body, model="*"), dict(body, model="a/fast"),
                            dict(body, model="unknown-model"), dict(body, excluded_models=[]),
                            change(current["disabled.json"], target, False)]:
                assert request("/relay/account", invalid)[0] in (400, 409)
            assert request("/relay/account", body, client)[0] == 401
            assert request("/v0/management/auth-files/fields",
                           {"name": "a.json", "excluded_models": ["*"]}, method="PATCH")[0] == 400
            assert request("/relay/account", body)[0] == 200
            after = accounts()["a.json"]
            assert {"id": target, "enabled": restart} in after["model_access"], after
            assert all(("a/" + alias in after["models"]) == restart for alias in aliases), after
            assert all("haiku" not in model for model in after["models"])
            assert current["b.json"] == accounts()["b.json"]
            assert (auth / "b.json").read_bytes() == sibling
            saved = json.loads(account.read_bytes())
            assert saved["priority"] == 13 and saved["prefix"] == "a"
            assert (saved.get("excluded_models") or []) == ([] if restart else rules + [target]), saved
            assert config.read_bytes() == original_config
        finally:
            process.terminate()
            process.wait(timeout=10)
    print("PASS OAuth aliases, prefixes, inherited exclusions, stale requests, sibling and restart")
