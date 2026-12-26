# Relay

Relay is a macOS app for running a local AI proxy. Link Claude and Codex accounts, view weekly usage, and choose which account handles requests first.

The desktop app uses Rust and [GPUI](https://www.gpui.rs/). A separate Go process runs the [CLIProxyAPI SDK](https://github.com/router-for-me/CLIProxyAPI). Relay is an independent project.

## Build on macOS

Install Xcode Command Line Tools, stable Rust with Cargo, and Go 1.27.5. Run these commands from the repository root.

```sh
make desktop
open dist/Relay.app
```

The build signs the app locally. This preview has no notarized installer. The app starts with the proxy stopped.

## Connect a client

1. Open **Settings** with Command-comma. Select **Start proxy**.
2. In **Accounts**, select **Add Claude** or **Add Codex**. Complete sign-in in your browser.
3. In **Settings**, select **Copy URL** and set your client's base URL. The default is `http://127.0.0.1:18327/v1`. Select **Copy client key** and paste the key into your client's secret settings.
4. Select a model in your client. For the available IDs, use the authenticated `GET /v1/models` endpoint.

When you close or hide the window, Relay leaves the Dock and the proxy keeps running. Click the menu bar icon to restore the window and Dock icon. To stop the proxy and quit, press Command-Q in Relay or right-click the menu bar icon and select **Quit Relay**.

## Manage accounts and models

Use Command-1 through Command-3 for **Overview**, **Accounts**, and **Live routing**. The sidebar shows whether the proxy runs. In **Settings**, choose **System**, **Light**, or **Dark**. System follows macOS by default.

In **Accounts**, select **All**, **Claude**, **Codex**, **API key**, **Disabled**, **Cooldown**, or **Issues**. Each count includes one card per sign-in or API group. **Claude** includes Claude API groups. **Codex** includes only Codex sign-ins. **Cooldown** includes active timers for a whole account, a key, or a single model. An amber dot beside **Accounts** means an account needs attention or has an active cooldown. Select **Issues** to see these accounts. Click the card to expand or collapse it.

Use the switch on a collapsed account to enable or disable it. OAuth changes apply immediately. An API provider switch affects every key in that group.

To change an API provider or its models, select **Stop proxy** in Settings. This disconnects clients. Relay never stops them for an edit.

Relay skips health checks for Claude keys that exclude all models with `*`. If every key excludes all models, the group shows **Disabled**. A key inherits the group rules unless it supplies its own list, including an empty list. For a single key with a legacy `*` rule, the switch tells you when enabling removes `*`. Other exclusions stay in place. Relay leaves group-wide rules and multi-key exclusions unchanged.

- In **Accounts**, select **Add API provider** for Claude or an OpenAI-compatible endpoint. Expand a provider to copy a key or change its settings.
- Expand an account and select **Models**. For a Claude or Codex sign-in, a switch changes access immediately for that sign-in only. Each switch includes all aliases for that model.
- For Claude API keys, use the switch under the selected key. All keys in an OpenAI-compatible group share one model list. Start the proxy once to discover default models.
- **Enable all** and **Disable all** change every listed model for that sign-in, key or group in one save. If any model cannot change, nothing changes.

Restart the proxy to apply API changes. In **Settings**, select **Open demo** to try the controls with simulated traffic and cooldowns. The demo keeps changes in memory, spends no credits, and opens no port. Closing the demo discards its changes. You can also run `open -n dist/Relay.app --args --demo`.

## Account priority

Automatic priority is on by default. Relay checks usage every 15 minutes while the proxy runs. You can also select **Refresh**.

For each provider, Relay puts accounts with the earliest weekly reset first and exhausted accounts last. If usage data is incomplete, Relay keeps the current order for that provider.

**Accounts** lists OAuth sign-ins by provider, with the highest applied priority first and disabled sign-ins last. API groups follow in configuration order.

Turn off **Automatic priority** and expand a sign-in to edit values with **+** and **−**. Higher values take precedence. Session affinity can keep an existing session on its current account.

## Usage, request health, and resets

**Settings** shows the linked CLIProxyAPI SDK version from the launcher's Go build information. **Check for updates** queries the GitHub release API on demand. **Model catalog** shows the latest hourly check, new models and held models. Select **Check now** to run a check. See [Model catalog sync](docs/catalog-sync.md) for the automatic release check and host upgrade schedule.

On **Overview**, **Last used** shows the account for the last completed request. **Likely next** uses current priority to predict the next account. Model support, cooldowns, and session affinity can change the route. Expand a sign-in in **Accounts** for the weekly forecast and reset time. Estimates assume the current window's average rate continues. Missing reset clocks, elapsed resets, and insufficient data stay unknown. Account headers show the remaining weekly and five-hour quotas and the time to reset. Claude cards also show Opus and Fable limits when reported. Missing or expired windows show no balance. API cards have no provider quota.

The local T3 hub can read Claude and Codex quota and Codex reset availability. Relay limits the compatibility route to those three provider lookups. Redeem a credit from Relay.

**Live routing** connects clients, models, and accounts for the last 60 seconds. Each column shows up to four nodes. Extra routes share the **Other** node. The launcher recognizes a fixed list of client families, falls back to the API endpoint, and shows Unknown when it cannot match a request. These labels do not identify devices. **Pause** freezes this view only. **Resume** shows the current window. Recent attempts appear below the map.

Each account header shows an hour of activity in two-minute intervals. Green means all observed attempts succeeded. Red means at least one failed. Gray means no sample. The percentage includes all observed attempts across the group's keys. Expand a group for individual key details.

Requests, reported total tokens, and success rate cover a labeled process window, up to the last hour and 4096 attempts across the launcher. Retries count as separate attempts. The local history refreshes every five seconds without quota calls. It resets when the launcher stops. Relay does not retain prompts, headers, client keys, response bodies, or error bodies in this history. In-flight requests are not shown.

A local cooldown delays retries for one model or all models on one account. **Accounts** and **Live routing** show the scope and time left. A missing or stale snapshot cannot confirm that a timer is active. Expand the account and confirm **Clear local cooldown** to clear all local timers for that account or key. Relay can retry immediately. Provider limits still apply. This action spends no credit. Check for remaining timers after the next poll.

Expand an account to edit its label or priority, relink, delete, or check it. Delete requires the exact displayed account file name. Relink opens the provider sign-in flow. Use the same provider account. **Check all accounts** checks enabled OAuth accounts and API keys, shows progress and individual results, and counts disabled entries. Checks run one at a time with request timeouts. Duplicate runs are blocked. This action sends no generation requests and does not change priorities or redeem resets. API checks use the configured endpoint's models route. Redirects and remote private-network destinations are blocked. An explicitly configured loopback endpoint is allowed.

Quota checks also look for provider-issued reset credits. Codex uses its rate-limit-reset-credit API. Claude uses reported `cedar_ember` grants. Billing balances are never counted as reset credits. Redemption requires confirmation of the displayed account and specific credit. Relay checks fresh identity and availability, uses a stable retry identifier, and clears only that account's proxy cooldown after a confirmed reset. Claude redemption requires that sign-in's SDK organization identity. When data is unavailable, the app shows unknown. The Usage page button opens the official Claude Usage page directly. Verify the browser account before using a reset there.

Turn a model back on with the same switch, even after a restart. Relay preserves aliases and existing exclusion rules. Conflicting provider rules can prevent edits. API changes require the current configuration revision and an exclusive lock.

## Local data

For an existing installation, see [Move accounts to Relay](docs/launcher.md#move-accounts-to-relay). Relay stores configuration and credentials in `~/Library/Application Support/Relay`. It does not import accounts from other apps. Keep the directory private. Clipboard history can retain copied keys.

Keep port 18327 on loopback. The launcher also accepts management traffic on this port. Never forward the raw port to other devices.

See the [standalone launcher guide](docs/launcher.md), [contribution guide](CONTRIBUTING.md), and [security policy](SECURITY.md).

## License

Relay uses the [MIT license](LICENSE). CLIProxyAPI has its own [MIT license](docs/CLIProxyAPI-LICENSE).
