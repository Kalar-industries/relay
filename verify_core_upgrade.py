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
        if [[ ${RELAY_REQUIRED_SECTIONS:-} == '["future"]' && $* == *TestCatalogCoreSections* ]]; then
            [[ -f $HOME/updated ]] || exit 2
            echo '    catalog_sections_test.go:1: TARGET_DOES_NOT_FIX future'
            exit 1
        fi
        if [[ -n ${DRIFT:-} && $* == *TestCatalogCoreSections* ]]; then
            echo '    catalog_sections_test.go:1: LAUNCHER_UPDATE_NEEDED future'
            exit 1
        fi ;;
    'launchctl print')
        [[ -z ${UNLOADED:-} ]] || exit 1
        [[ -z ${BOOTSTRAP_FAIL:-} || ! -f "$HOME/stopped" ]] || exit 1
        echo "    pid = 100"
        echo "    path = $HOME/Library/LaunchAgents/com.kalar-industries.relay.plist" ;;
    'launchctl bootout') touch "$HOME/stopped" ;;
    'launchctl bootstrap')
        [[ -z ${BOOTSTRAP_FAIL:-} ]] || exit 5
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
        echo "f7"
        echo "n127.0.0.1:50001->127.0.0.1:$PORT"
        echo "p101"
        echo "f9"
        echo "n127.0.0.1:$PORT->127.0.0.1:50001"
        case $(grep -c '^lsof ' "$LOG") in
            1)
                echo "n127.0.0.1:$PORT->127.0.0.1:50002"
                echo "p103"
                echo "n127.0.0.1:50002->127.0.0.1:$PORT" ;;
            2)
                echo "p102"
                echo "n127.0.0.1:18318->127.0.0.1:50003" ;;
            3) echo "n127.0.0.1:$PORT->127.0.0.1:50004" ;;
            4) ;;
            *) exit 2 ;;
        esac ;;
    'sleep '*) ;;
    'ditto '*)
        if [[ -n ${CLEAR_SIGNAL:-} && $1 == */catalog-sync ]]; then
            echo '{"version":2,"core_upgrade":null}' > "$1/state.json"
        fi
        cp -R "$1" "$2" ;;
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
        elif self.path in ("/v1/messages", "/v1/chat/completions", "/v1/responses"):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            self.server.selected = self.path, payload["model"]
            if self.path == "/v1/responses":
                assert payload.get("input") and payload["max_output_tokens"] == 16
                reply = {"object": "response", "output": [{}]}
            else:
                assert payload.get("messages")
                if self.path == "/v1/messages":
                    assert self.headers.get("anthropic-version")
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
                "unknown_sections": self.server.unknown,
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

    server.unknown = []
    server.models = ["gpt-image-1", "gpt-chat", "claude-haiku-demo"]
    server.upgrade = None
    server.held = {"unrelated/id": {"section": "unrelated", "id": "id"}}
    run(ok=False, PUSH_FAIL="1")
    log = calls.read_text()
    assert "git push" in log and log.count("launchctl kickstart") == 2, log
    assert f"-iTCP:{server.server_port}" in log and "18318-18320" in log
    assert log.count("lsof ") == 4 and log.count("sleep 5") == 3 and "-Fpn" in log, log
    assert log.index("launchctl bootout") < log.index("failed-catalog") < log.index("launchctl bootstrap") < log.rindex("launchctl kickstart")
    assert not (home / "stopped").exists()
    print("PASS drain waits for client, gateway and missing peer, ignores Relay keep-alive")
    print("PASS bootout precedes catalog restore, bootstrap follows full rollback")
    assert server.selected == ("/v1/messages", "claude-haiku-demo")
    assert (app / "marker").read_text() == "old"
    assert {p.name: p.read_bytes() for p in catalog.iterdir()} == original
    print("PASS configured port and key, Haiku selection, full rollback on push failure")

    calls.write_text("")
    run(ok=False, PUSH_FAIL="1", BOOTSTRAP_FAIL="1")
    log = calls.read_text()
    assert log.count("launchctl bootstrap") == 5 and "git reset --hard" in log, log
    kept = list(app.parent.glob(".relay-upgrade.*"))
    assert len(kept) == 1 and (kept[0] / "failed.app").is_dir(), kept
    assert (app / "marker").read_text() == "old"
    for leftover in kept:
        shutil.rmtree(leftover)
    (home / "stopped").unlink()
    print("PASS failed reload still resets the checkout and keeps the backup")

    attempts = data / "core-upgrade-attempts.json"
    state = catalog / "state.json"

    def request_upgrade(**changes):
        state.write_text(json.dumps({"version": 2, "core_upgrade": upgrade | changes}))

    request_upgrade(reason="unknown_section", sections=["future"])
    assert "TARGET_DOES_NOT_FIX future" in run(ok=False)
    assert "make desktop" not in calls.read_text() and "kickstart" not in calls.read_text()
    assert run("--check").strip() == "UPGRADE_SKIPPED_FAILED_TARGET"
    assert run().strip() == "UPGRADE_SKIPPED_FAILED_TARGET"
    assert "go get" not in calls.read_text()
    request_upgrade(target="v8.1.39")
    assert run("--check").strip() == "UPGRADE_AVAILABLE v8.1.23 v8.1.39"
    print("PASS unsupported target stops before build, retries only on newer release")

    for held, signal, unknown in [
        ({"other/new": {"section": "other", "id": "new"}}, None, []),
        ({}, upgrade, []),
        ({}, None, ["claude"]),
    ]:
        attempts.unlink()
        request_upgrade(reason="unknown_section" if unknown else "smoke_failed")
        before = state.read_bytes()
        server.held, server.upgrade, server.unknown = held, signal, unknown
        run(ok=False)
        assert "git push" not in calls.read_text()
        assert state.read_bytes() == before
        assert run("--check").strip().startswith("UPGRADE_AVAILABLE")
        run(ok=False)
        assert run("--check").strip() == "UPGRADE_SKIPPED_FAILED_TARGET"
    print("PASS requested ID, persistent signal or unknown section blocks upgrade after a second failure")

    attempts.unlink()
    request_upgrade()
    server.held = {"claude/id": {"section": "claude", "id": "id"}}
    server.upgrade, server.unknown = None, []
    server.models = ["gpt-image-1", "gpt-tts", "gemini-embedding", "gemini-chat", "work/codex-mini"]
    run(ok=False, CLEAR_SIGNAL="1", PUSH_FAIL="1")
    assert "git push" in calls.read_text()
    assert server.selected == ("/v1/responses", "work/codex-mini")
    print("PASS null backup signal and Codex responses request")

    (stale / "original.app").mkdir(parents=True)
    request_upgrade(reason="unknown_section")
    server.models = ["gpt-image-1", "gpt-tts", "gemini-embedding", "gemini-chat"]
    run()
    assert server.selected == ("/v1/chat/completions", "gemini-chat") and "git push" in calls.read_text()
    assert (app / "marker").read_text() == "new"
    assert not list(app.parent.glob(".relay-upgrade.*"))
    assert run("--check").strip() == "NO_UPGRADE_NEEDED"
    print("PASS unrelated hold in requested section allowed, Gemini chat fallback, backup cleanup")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as root, ThreadingHTTPServer(("127.0.0.1", 0), Proxy) as proxy:
        threading.Thread(target=proxy.serve_forever, daemon=True).start()
        try:
            verify(Path(root), proxy)
        finally:
            proxy.shutdown()
