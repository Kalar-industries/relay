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
- The SDK can initiate outbound provider and update traffic. The local model flag uses embedded catalogs unless you supply local files. It does not isolate the process from the network.
- User-level file permissions cannot stop other unrestricted programs running as the same macOS user.

## Update and rollback

Pin an SDK release in go.mod. Run `go mod tidy` and review both module files. Run `make release` again. Retain the previous verified binary and compatible configuration separately. To roll back, stop the new process and restart the previous binary with its configuration. Keep current provider credentials. Do not restore an old refresh token.

## Move accounts to Relay

Start Relay once to create its private configuration. Stop the proxy and quit Relay. Use a fresh Relay account directory. Keep the original application available for rollback. Disconnect any jobs that start the old proxy or change account priorities.

Use an absolute path to the old core's YAML configuration. Make sure only your user can read it. Replace the example path before you run these commands.

```sh
launcher="dist/Relay.app/Contents/MacOS/cpa-launcher"
config="$HOME/Library/Application Support/Relay/config.yaml"
old="/absolute/path/to/old/config.yaml"
"$launcher" -config "$config" -migrate-from "$old"
```

This step imports routing, Claude API keys, OAuth model aliases, and model exclusions. Relay retains its own client and management keys. The command reports skipped providers. It leaves OAuth accounts in place.

Stop the old app and its core before you move the accounts. Both account directories must be on the same volume. Do not restart the old app during the move.

```sh
"$launcher" -config "$config" -migrate-from "$old" -import-accounts
```

The launcher moves Claude and Codex JSON files. It leaves other files and usage history in place. Start Relay and check account counts, disabled states, and model availability. Automatic priority can reorder accounts on startup.

For rollback, quit both apps. Run the following command before you restart the old app. It moves **all** Claude and Codex accounts in Relay back to the old directory, including accounts added since migration.

```sh
"$launcher" -config "$config" -return-accounts-to "$old"
```

## Startup and keys

Pass `--start-proxy` to the Relay executable to start the proxy when the app opens. For a custom loopback port, quit Relay and edit `server.port` in its JSON configuration. Keep the file private. The default is 18327.

To rotate the client key, quit Relay and run `"$launcher" -config "$config" -rotate-client-key`. Update each client before you resume traffic.

## Local model catalogs

For local overrides, create a private `catalog-sync` directory next to the configuration file. Supply all three files, `models.json`, `codex_client_models.json`, and `devin_models.json`. Set directory mode 0700 and file mode 0600. Restart Relay after initial setup. Use the management key on loopback to request `POST /v8/management/models/refresh` after updates. Keep this route off remote gateways.
