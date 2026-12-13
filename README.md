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

## Local data

For an existing installation, see [Move accounts to Relay](docs/launcher.md#move-accounts-to-relay). Relay stores configuration and credentials in `~/Library/Application Support/Relay`. It does not import accounts from other apps. Keep the directory private. Clipboard history can retain copied keys.

Keep port 18327 on loopback. The launcher also accepts management traffic on this port. Never forward the raw port to other devices.

See the [standalone launcher guide](docs/launcher.md), [contribution guide](CONTRIBUTING.md), and [security policy](SECURITY.md).

## License

Relay uses the [MIT license](LICENSE). CLIProxyAPI has its own [MIT license](docs/CLIProxyAPI-LICENSE).
