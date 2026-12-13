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

1. Select **Start proxy** or press Command-Shift-P.
2. In **Accounts**, select **Add Claude** or **Add Codex**. Complete sign-in in your browser.
3. Set your client's base URL to `http://127.0.0.1:18327/v1`. Select **Copy client key** and paste the key into your client's secret settings.
4. Open **Models** to find and copy a model ID. Type to filter the list. Press Escape to clear the filter.

Closing the window leaves the proxy running. Use the menu bar icon to reopen Relay. Press Command-Q to stop the proxy and quit.

## Manage accounts and models

Open **Accounts** to see OAuth sign-ins and API providers. Select **Issues** to find accounts that need attention. Expand a provider to copy an individual key or change its settings. The client key on **Overview** connects a client to Relay.

Stop the proxy before you save provider or model changes. This interrupts clients on all connected machines. On **Accounts**, use **Add API provider** for Claude or an OpenAI-compatible endpoint. On **Models**, choose a provider under **Model aliases**. Add the model names and aliases, then select **Save models**. You can also hide models for Claude and Codex sign-ins. Start the proxy to apply your changes.

Select **Open demo** in the sidebar to try the controls with sample data. Press Command-Shift-P in the demo window to stop the simulated proxy before editing. Closing the demo discards its changes. You can also run `open -n dist/Relay.app --args --demo`.

## Account priority

Automatic priority is on by default. Relay checks usage every 15 minutes while the proxy runs. You can also select **Refresh**.

For each provider, Relay puts accounts with the earliest weekly reset first and exhausted accounts last. If usage data is incomplete, Relay keeps the current order for that provider.

Turn off **Automatic priority** to edit values with **+** and **−**. Higher values take precedence. Session affinity can keep an existing session on its current account.

## Usage, request health, and resets

Overview shows the linked CLIProxyAPI version from the launcher's Go build information. **Check for updates** contacts the official GitHub release API only when selected. It reports the installed and latest stable versions or an error. It never installs an update.

Provider summaries separate the last completed request from the predicted next account. The prediction uses current priority; model support, cooldown, and session affinity can change the route. Weekly remaining quota, reset time, and estimated percentage points per day use the reported current window. Estimates assume the current window's average rate continues. Missing reset clocks, elapsed resets, and insufficient data stay unknown. The app also shows the five-hour window when reported.

The local T3 hub can read Claude and Codex quota and Codex reset availability. Relay limits the compatibility route to those three provider lookups. Redeem a credit from Relay.

The request strip shows the latest 24 completed upstream attempts for each OAuth account or API key. Green means success, red means failure, and gray means no sample. Requests, reported total tokens, and success rate cover a labeled process window, up to the last hour and 4096 attempts across the launcher. Retries count as separate attempts. The local history refreshes every five seconds without quota calls. It resets when the launcher stops. Relay does not retain prompts, headers, client keys, response bodies, or error bodies in this history. In-flight requests are not shown.

Expand an account to edit its label or priority, relink, enable, disable, delete, or check it. Delete requires the exact displayed account file name. Relink opens the provider sign-in flow; use the same provider account. **Check all accounts** checks enabled OAuth accounts and API keys, shows progress and individual results, and counts disabled entries. Checks run one at a time with request timeouts. Duplicate runs are blocked. This action sends no generation requests and does not change priorities or redeem resets. API checks use the configured endpoint's models route. Redirects and remote private-network destinations are blocked; an explicitly configured loopback endpoint is allowed.

Quota checks also look for provider-issued reset credits. Codex uses its rate-limit-reset-credit API. Claude uses reported `cedar_ember` grants. Billing balances are never counted as reset credits. Redemption requires confirmation of the displayed account and specific credit. Relay checks fresh identity and availability, uses a stable retry identifier, and clears only that account's proxy cooldown after a confirmed reset. Claude redemption requires that sign-in's SDK organization identity. When data is unavailable, the app shows unknown. The official Claude Usage page opens only after account confirmation; verify the browser account before using a reset there.

Model switches are per provider. Save while stopped, then start to apply. Off hides the model and its aliases; **Off · undo** restores stored alias options. Claude API key overrides get the same exclusions. Existing exclusion patterns remain in effect and can prevent re-enabling a model. Account-specific OAuth model exclusion overrides must be removed before using provider switches. Conflicting saves and starts fail closed. All writes use the existing revision, private-file and exclusive-lock checks. The demo uses memory-only samples for these controls, checks, and resets.

## Local data

For an existing installation, see [Move accounts to Relay](docs/launcher.md#move-accounts-to-relay). Relay stores configuration and credentials in `~/Library/Application Support/Relay`. It does not import accounts from other apps. Keep the directory private. Clipboard history can retain copied keys.

Keep port 18327 on loopback. The launcher also accepts management traffic on this port. Never forward the raw port to other devices.

See the [standalone launcher guide](docs/launcher.md), [contribution guide](CONTRIBUTING.md), and [security policy](SECURITY.md).

## License

Relay uses the [MIT license](LICENSE). CLIProxyAPI has its own [MIT license](docs/CLIProxyAPI-LICENSE).
