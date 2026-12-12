# Standalone launcher

Run `make release` from the project root. This target runs the launcher tests, repeats integration tests under the Go race detector, and scans the source and binary with govulncheck. It writes the launcher and a checksum to `dist/`.

## Run an isolated instance

Use a fresh data directory. Never share an OAuth directory between processes. A second process can invalidate rotating refresh tokens. Keep real accounts out of this smoke test.

```sh
umask 077
export CPA_DEMO="$(mktemp -d)"
python3 - <<'PY'
import json, os, secrets
from pathlib import Path
root = Path(os.environ["CPA_DEMO"]).resolve()
(root / "auth").mkdir(mode=0o700)
config = {
    "config-version": 8,
    "server": {"host": "127.0.0.1", "port": 18327},
    "access": {"api-keys": [secrets.token_hex(32)]},
    "management": {"secret-key": secrets.token_hex(32)},
    "oauth": {"auth-dir": str(root / "auth")},
    "routing": {"strategy": "fill-first", "session-affinity": True},
}
with (root / "config.yaml").open("x") as f:
    json.dump(config, f)
PY
./dist/cpa-launcher -config "$CPA_DEMO/config.yaml" -local-model
```

An unauthenticated GET to `http://127.0.0.1:18327/v1/models` must return 401. Use Ctrl-C to stop. Keep the config private. The example has no provider accounts.

## Operating limits

- Config changes require a restart. Each HTTP request checks the original file. A change or read failure blocks new HTTP requests until restart. Stop the service before rotating keys. Restart with the replacement file. Existing streams may remain active until shutdown.
- Use a regular config file owned by the service user with mode 0600. Use an absolute path for the 0700 credential directory. The launcher locks that directory against a second launcher. Other programs can ignore this advisory lock.
- The SDK also accepts its management-key-protected RESP protocol on the loopback port. The HTTP policy does not control RESP. Never forward the raw port. Use a separate HTTP gateway if you need remote access.
- The launcher suppresses SDK logrus output because the SDK logs OAuth state in status URLs. Treat stdout and stderr as private. Startup failures go to stderr.
- Use a separate random management secret. The account priority job needs local management access. The launcher exposes the required routes, including the privileged API call endpoint. Never distribute the management secret to clients. The desktop app runs the priority job. The standalone launcher does not schedule it.
- Use the management API to start Claude or Codex sign-in. The callback listener accepts only the expected local path and state. The tests exercise cancellation. Verify a successful login, token refresh, and a real streamed response with a dedicated test account before migration.
- The SDK can initiate outbound provider and update traffic. The local model flag selects embedded catalogs. It does not isolate the process from the network.
- User-level file permissions cannot stop other unrestricted programs running as the same macOS user.

## Update and rollback

Pin an SDK release in go.mod. Run `go mod tidy` and review both module files. Run `make release` again. Retain the previous verified binary and compatible configuration separately. To roll back, stop the new process and restart the previous binary with its configuration. Keep current provider credentials. Do not restore an old refresh token.
