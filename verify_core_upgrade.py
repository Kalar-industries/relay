"""Exercise the host script with a temporary HOME, simulated tools and a loopback proxy."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


TOOLS = """#!/bin/bash
set -eu
echo "${0##*/} $*" >> "$LOG"
case "${0##*/} $1" in
    'git rev-parse') echo lock ;;
    'git diff') exit 1 ;;
    'git push') [[ -z ${PUSH_FAIL:-} ]] ;;
    'go get') touch "$HOME/updated" ;;
    'go list') if [[ -f $HOME/updated ]]; then echo v8.1.38; else echo v8.1.23; fi ;;
    'go test')
        if [[ -n ${DRIFT:-} && $* == *TestCatalogCoreSections* ]]; then
            echo '    catalog_sections_test.go:1: LAUNCHER_UPDATE_NEEDED future'
            exit 1
        fi ;;
    'launchctl print')
        [[ -z ${UNLOADED:-} ]] || exit 1
        echo "    pid = 100"
        echo "    path = $HOME/Library/LaunchAgents/com.kalar-industries.relay.plist" ;;
    'launchctl bootout') touch "$HOME/stopped" ;;
    'launchctl bootstrap')
        [[ -f "$HOME/stopped" && $3 == "$HOME/Library/LaunchAgents/com.kalar-industries.relay.plist" ]]
        [[ $(cat "$HOME/Applications/Relay.app/marker") == old ]]
        [[ $(cat "$HOME/Library/Application Support/Relay/catalog-sync/models.json") == old ]]
        rm "$HOME/stopped" ;;
    'mv '*)
        if [[ $1 == */catalog-sync || $2 == */catalog-sync ]]; then
            [[ -f "$HOME/stopped" ]] || exit 3
        fi
        /bin/mv "$@" ;;
    'ps '*)
        echo "100 1 /Applications/Relay.app/Contents/MacOS/relay"
        echo "101 100 /Applications/Relay.app/Contents/MacOS/cpa-launcher"
        echo "102 1 gateway"
        echo "103 1 client" ;;
    'lsof '*)
        echo "p100"
        echo "n127.0.0.1:50001->127.0.0.1:$PORT"
        echo "p101"
        echo "n127.0.0.1:$PORT->127.0.0.1:50001"
        case $(grep -c '^lsof ' "$LOG") in
            1)
                echo "n127.0.0.1:$PORT->127.0.0.1:50002"
                echo "p103"
                echo "n127.0.0.1:50002->127.0.0.1:$PORT" ;;
            2)
                echo "p102"
                echo "n127.0.0.1:18318->127.0.0.1:50003" ;;
            3) ;;
            *) exit 2 ;;
        esac ;;
    'sleep '*) ;;
    'ditto '*) cp -R "$1" "$2" ;;
esac
"""


class Proxy(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        expected = "test-client" if self.path.startswith("/v1/") else "test-admin"
        assert self.headers["Authorization"] == "Bearer " + expected
        status = 200
        if self.path == "/relay/version":
            reply = {"sdk_version": "v8.1.38"}
        elif self.path == "/v1/models":
            reply = {"data": [{"id": model} for model in self.server.models]}
        elif self.path in ("/v1/messages", "/v1/chat/completions"):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            self.server.selected = payload["model"]
            reply = {"type": "message", "choices": [{}]}
        elif self.path == "/relay/catalog-sync":
            status = 202
            reply = {"started_at": "2026-12-26T01:00:00Z", "already_running": True}
            catalog = self.server.catalog
            (catalog / "models.json").write_text("new")
            (catalog / "models.json.confirmed").unlink()
            (catalog / "extra").write_text("new")
            (catalog / "state.json").write_text(json.dumps({
                "version": 2, "core": {"linked": "v8.1.38"},
                "held": self.server.held, "core_upgrade": self.server.upgrade,
                "last_run": {**reply, "outcome": "partially_applied", "finished_at": "2026-12-26T01:00:01Z"},
            }))
        else:
            raise AssertionError(self.path)
        self.send_response(status)
        self.end_headers()
        self.wfile.write(json.dumps(reply).encode())

    do_POST = do_GET


def verify(home, server):
    repo = home / "repo"
    tools = home / "bin"
    data = home / "Library/Application Support/Relay"
    catalog = data / "catalog-sync"
    server.catalog = catalog
    app = home / "Applications/Relay.app"
    calls = home / "calls"
    for path in (repo / "scripts", tools, catalog, app, repo / "dist/Relay.app"):
        path.mkdir(parents=True)
    script = repo / "scripts/core-upgrade"
    shutil.copy(Path(__file__).parent / "scripts/core-upgrade", script)
    (app / "marker").write_text("old")
    (repo / "dist/Relay.app/marker").write_text("new")
    (tools / "python3").symlink_to(sys.executable)
    for name in ("git", "go", "codesign", "launchctl", "nice", "lsof", "ditto", "ps", "sleep", "mv"):
        (tools / name).write_text(TOOLS)
        (tools / name).chmod(0o755)
    (data / "config.yaml").write_text(json.dumps({
        "server": {"port": server.server_port},
        "management": {"secret-key": "test-admin"},
        "access": {"api-keys": ["test-client", "unused"]},
    }))

    def run(mode="--apply", ok=True, **options):
        calls.write_text("")
        env = {"PATH": f"{tools}:/usr/bin:/bin", "HOME": str(home), "LOG": str(calls), "PORT": str(server.server_port)}
        result = subprocess.run([script, mode], env=env | options, text=True,
                                capture_output=True, timeout=15)
        assert (result.returncode == 0) == ok, (result.stdout, result.stderr)
        return result.stdout + result.stderr

    assert run("--check").strip() == "NO_UPGRADE_NEEDED"
    upgrade = {"current": "v8.1.23", "target": "v8.1.38", "model_ids": ["new"], "sections": ["claude"]}
    (catalog / "state.json").write_text(json.dumps({"version": 2, "core_upgrade": upgrade}))
    (catalog / "models.json").write_text("old")
    (catalog / "models.json.confirmed").write_text("confirmed")
    original = {p.name: p.read_bytes() for p in catalog.iterdir()}
    assert run("--check").strip() == "UPGRADE_AVAILABLE v8.1.23 v8.1.38"
    assert "LAUNCHER_UPDATE_NEEDED future" in run(ok=False, DRIFT="1")
    assert "make desktop" not in calls.read_text() and "kickstart" not in calls.read_text()
    print("PASS section drift stops before build and restart")

    stale = app.parent / ".relay-upgrade.stale"
    (stale / "backup.app").mkdir(parents=True)
    (stale / "backup.app/marker").write_text("stale")
    os.utime(stale, (1, 1))
    backup = app.parent / ".relay-upgrade.interrupted"
    backup.mkdir()
    app.rename(backup / "original.app")
    run(ok=False, UNLOADED="1")
    assert (app / "marker").read_text() == "old"
    assert "launchctl print" in calls.read_text() and "kickstart" not in calls.read_text()
    assert not list(app.parent.glob(".relay-upgrade.*"))
    print("PASS newest backup recovery, stale backup cleanup and unloaded service preflight")

    server.models = ["fallback", "claude-haiku-demo"]
    server.upgrade = None
    server.held = {"unrelated/id": {"section": "unrelated", "id": "id"}}
    run(ok=False, PUSH_FAIL="1")
    log = calls.read_text()
    assert "git push" in log and log.count("launchctl kickstart") == 2, log
    assert f"-iTCP:{server.server_port}" in log and "18318-18320" in log
    assert log.count("lsof ") == 3 and log.count("sleep 5") == 2 and "-Fpn" in log, log
    assert log.index("launchctl bootout") < log.index("failed-catalog") < log.index("launchctl bootstrap") < log.rindex("launchctl kickstart")
    assert not (home / "stopped").exists()
    print("PASS drain waits for external client and gateway, ignores Relay keep-alive")
    print("PASS bootout precedes catalog restore, bootstrap follows full rollback")
    assert server.selected == "claude-haiku-demo"
    assert (app / "marker").read_text() == "old"
    assert {p.name: p.read_bytes() for p in catalog.iterdir()} == original
    print("PASS configured port and key, Haiku selection, full rollback on push failure")

    for held, signal in [({"other/new": {"section": "other", "id": "new"}}, None),
                         ({"claude/id": {"section": "claude", "id": "id"}}, None),
                         ({}, upgrade)]:
        server.held, server.upgrade = held, signal
        run(ok=False)
        assert "git push" not in calls.read_text()
        assert {p.name: p.read_bytes() for p in catalog.iterdir()} == original
    (stale / "original.app").mkdir(parents=True)
    server.models = ["fallback"]
    server.held, server.upgrade = {"other/id": {"section": "other", "id": "id"}}, None
    run()
    assert server.selected == "fallback" and "git push" in calls.read_text()
    assert (app / "marker").read_text() == "new"
    assert not list(app.parent.glob(".relay-upgrade.*"))
    assert run("--check").strip() == "NO_UPGRADE_NEEDED"
    print("PASS signal and hold checks, unrelated hold allowed, first model fallback")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as root, ThreadingHTTPServer(("127.0.0.1", 0), Proxy) as proxy:
        threading.Thread(target=proxy.serve_forever, daemon=True).start()
        try:
            verify(Path(root), proxy)
        finally:
            proxy.shutdown()
