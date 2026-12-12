# Contribute to Relay

Use macOS with the [build tools](README.md#build-on-macos), Python 3.10 or later, and `lsof`. Install the Rust tools with `rustup component add rustfmt clippy`.

## Verify a change

Keep ports 54545 and 1455 free during the OAuth callback tests. Run the checks from the repository root.

```sh
make check
make desktop-check
make desktop-smoke
make desktop
```

The checks use temporary directories and synthetic accounts. They cover launcher access rules, routing, callback cancellation, account priority, and process shutdown. They do not verify live provider sign-in, token refresh, or real provider responses.

For UI changes, run `open dist/Relay.app`. Check the changed controls and confirm that quitting stops the proxy.

## Submit a pull request

Describe the user-visible change and list the checks you ran. Remove account names, credentials, sign-in URLs, and local paths from screenshots and logs. Report security issues [privately](SECURITY.md).
