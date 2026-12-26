# Model catalog sync

The desktop starts the launcher with `-local-model`. Relay checks at startup and about once per hour. It needs no external catalog job.

**Settings → Model catalog → Check now** sends a management request to `POST /relay/catalog-sync` on loopback. The launcher returns HTTP 202 with `started_at` and `already_running`. Concurrent requests share the same start time. The desktop checks the local state file every five seconds while the proxy runs. Other controls stay available.

## Which updates Relay accepts

Relay fetches `models.json`, `codex_client_models.json`, and `devin_models.json` from the upstream GitHub repository. It tries the router-for.me mirror if necessary. A new installation uses the embedded catalog until Relay has a complete set of valid files.

Relay keeps the active copy of a file if the download fails or the data is invalid. Two conditions can delay a removal.

- A section serves at least five models and loses more than 20% of them.
- A section serves at least one model and becomes empty.

The other files can still update. Relay accepts the removal if it sees the same file digest at least 24 hours after the first rejection. A different digest starts a new interval.

Relay reads `/v1/models` before the swap and after the core reloads the files. On a new installation, the embedded catalog supplies the initial list. Relay tests each newly served ID once, including its namespace. A request can use provider quota. A catalog entry missing from the response can reflect an account plan, runtime hints, or a configured model list. Relay records it in `last_run.served_missing` for information only.

| Test response | Result |
| --- | --- |
| HTTP 2xx | Accept the model. |
| HTTP 429, HTTP 5xx, or timeout | Keep the model and retry the test on the next check. |
| HTTP 401 or 403 | Record `account_error` without a retry. |
| HTTP 400 or 404 | Restore the backup and hold the model in each section that introduced it. |

If the core rejects a catalog, Relay restores the backup and holds the additions in that file. Relay tries the other changes once more. If the refresh response is lost, Relay retries verification on the next check. After a restart, Relay restores any unfinished swap before it loads the catalogs. Relay retries a hold when the entry changes. It retries all holds after a core upgrade or downgrade.

## State and upgrade requests

Relay replaces `catalog-sync/state.json` atomically beside its configuration. The directory mode is 0700. The file mode is 0600. The state format is version 2.

| Field | Meaning |
| --- | --- |
| `core` | Linked CLIProxyAPI version, latest stable release, and last release check. Relay checks GitHub at most once every six hours. |
| `files` | Source, fetch time, active and confirmed SHA-256 digests, and any rejected digest and rejection time. Each `.confirmed` file holds the last accepted copy. |
| `last_run` | Start and finish times, outcome, message, added and removed models, missing entries, and test results. |
| `pending` | Models that need another test after a temporary error. |
| `held` | Entries keyed by `section/id`, with the section, ID, reason, detail, time, entry digest, and core version. |
| `unknown_sections` | Upstream sections the linked core does not recognize. |
| `core_upgrade` | `null` or an object with `reason`, `model_ids`, `sections`, `current`, `target`, and `since`. An empty target means no newer stable release is known. |

Relay requests a core upgrade only for an unknown section with an active provider account, a core rejection, or a failed test that identifies an unknown or unsupported model or provider. A newer release alone does not trigger an upgrade.

## Daily host schedule

**The agent that runs the upgrade must route its own traffic outside Relay.** Its connection can prevent the proxy from draining. A restart can also interrupt the agent.

Use a dedicated clean checkout with a tracking branch and a loaded Relay launchd service. Run `scripts/core-upgrade --check` daily. If the installed app is missing, the script first tries to restore the latest local upgrade backup.

| Output | Schedule action |
| --- | --- |
| `NO_UPGRADE_NEEDED` | Stop. |
| `UPGRADE_WAITING_FOR_RELEASE` | Check again on the next schedule. |
| `UPGRADE_AVAILABLE <current> <target>` | Run `scripts/core-upgrade --apply` on the host. |
| `LAUNCHER_UPDATE_NEEDED <sections>` during apply | Stop. Update the launcher for the linked core's catalog sections before retrying. |

The script locks the checkout, refuses major upgrades, fast-forwards the branch, and updates the Go modules. `TestCatalogCoreSections` compares the launcher's section names with the linked core's JSON tags. A mismatch stops the upgrade before the build, installation, or restart.

After tests and signature verification, the script waits up to ten minutes for connections to close on the configured proxy port and ports 18318 through 18320. It backs up the entire `catalog-sync/` directory and `~/Applications/Relay.app` together.

After restart, the script checks the linked version. It uses `server.port` and the first key in `access.api-keys` from the desktop configuration. It sends a live request to a served Claude Haiku model if available, or the first ID in `/v1/models`. It requests a catalog check and waits for that run to finish.

Success requires a null `core_upgrade` and no remaining hold on any ID or section in the previous request. Unrelated holds can remain. The script then commits and pushes the module changes. If any step fails after the swap, the script restores the previous app, catalogs, and checkout.
