# Model catalog sync

The launcher owns `catalog-sync/` beside the Relay configuration. The desktop starts it with `-local-model`. The launcher checks once after startup and about once per hour. **Settings → Model catalog → Check now** uses the management-only loopback route `POST /relay/catalog-sync`. Concurrent requests share a run and receive the same run record.

Relay starts with embedded definitions on a new installation. The first download sets the baseline. Relay reads `models.json`, `codex_client_models.json` and `devin_models.json` from the upstream GitHub repository, then tries the router-for.me mirror if needed. It rejects invalid files and losses above 20% of a section. Directories use mode 0700 and files use 0600.

Relay backs up the active files before a swap and asks the core to reload them. It checks new model IDs only for providers with active accounts. A test request can use provider quota. A failed model stays on hold until its entry or the linked core changes. Relay restores the backup and tries the other changes once. It retries temporary errors on the next check. After an interruption, Relay restores any unfinished swap before loading catalogs.

## State

The launcher replaces `catalog-sync/state.json` atomically. Readers ignore versions other than 2. The launcher computes the active SHA-256 digests again on each run.

| Field | Meaning |
| --- | --- |
| `core` | Linked CLIProxyAPI version, latest stable release and last release check. Relay checks GitHub at most once every six hours during sync. |
| `files` | Each filename maps to its active and confirmed SHA-256 digests, source URL and fetch time. Each `.confirmed` file holds the last accepted copy. |
| `last_run` | Start and finish times, outcome, message, added and removed IDs by section, and test results. |
| `pending` | Models that need another test after a temporary provider error. |
| `held` | Model IDs with section, reason, detail, hold time, entry digest and core version at the time of the hold. |
| `unknown_sections` | Upstream sections the launcher does not recognize. Only sections with an active provider account request an upgrade. |
| `core_upgrade` | `null` or an object with `reason`, `model_ids`, `sections`, `current`, `target` and `since`. An empty target means no newer stable version is known. |

## Host schedule

Run `scripts/core-upgrade --check` in the host checkout. It prints one line.

| Output | Schedule action |
| --- | --- |
| `NO_UPGRADE_NEEDED` | Stop. |
| `UPGRADE_WAITING_FOR_RELEASE` | Check again on the next schedule. |
| `UPGRADE_AVAILABLE <current> <target>` | Run `scripts/core-upgrade --apply` on the host. |

Use a dedicated clean checkout with a tracking branch. The script locks the checkout and refuses major upgrades. It fast-forwards, updates Go modules, tests, builds and verifies the signed app. It backs up `~/Applications/Relay.app` and waits up to ten minutes for an idle interval on ports 18318 through 18320.

After restart the script checks the linked version and model list on the configured loopback port. It sends one live `claude-haiku-5-5` request with the key from `~/.local/share/private-proxy/client/api-key`. It requests a sync and verifies that holds and the upgrade signal cleared. Success commits and pushes the module changes. Failure restores the app if replaced and resets the checkout to its original commit.
