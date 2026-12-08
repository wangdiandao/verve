<p align="center">
  <img src="assets/verve-icon.png" alt="Verve logo" width="96" height="96" />
</p>

<h1 align="center">Verve</h1>

<p align="center">
  A fast, native desktop client for the <a href="https://github.com/MetaCubeX/mihomo">Mihomo</a> proxy kernel.
</p>

<p align="center">
  English | <a href="README.zh.md">中文</a>
</p>

Verve is a proxy client built with **Rust** and **GPUI**. It manages Mihomo subscriptions, proxy groups, system proxy and TUN mode through a calm Material 3 Expressive interface with dynamic accent theming, and keeps nothing but a light background core and tray icon running once its window is closed.

## Features

- **Profiles**: import subscriptions by URL, `clash://` / `clash-verge://` links or local YAML files; scheduled updates with traffic and expiry info.
- **Proxies**: proxy groups with node search, sorting and single/group latency tests; your selections are remembered.
- **System proxy and TUN**: one-click system proxy takeover with automatic restore on exit or crash; TUN mode through a minimal privileged service, so the app itself never runs as administrator.
- **Overrides**: per-profile and global YAML Merge and sandboxed JavaScript scripts, edited in a built-in editor with highlighting, completion and live diagnostics.
- **Activity**: live connections, rules and logs, with one-click rule creation from a connection.
- **DNS, GeoData and kernel settings**: a simple DNS form or raw YAML, GeoData updates, mixed port, LAN access, IPv6 and more.
- **Backup and sync**: encrypted local archives and WebDAV sync.
- **Everyday comfort**: light/dark themes with dynamic accent colors, tray menu, global hotkeys, autostart, silent start, in-app updates, English and Simplified Chinese.

## Requirements

- Windows 10 or 11 (x64). macOS and Linux are not supported yet.
- The installer bundles a verified Mihomo build; no separate download is needed.

## Installation

1. Download `Verve-<version>-windows-x64-setup.exe` from the [latest release](https://github.com/wangdiandao/verve/releases/latest).
2. Optionally verify it against `SHA256SUMS.txt` from the same release.
3. Run the installer. Verve installs into `Program Files` and registers the `clash://` link handler.

Later versions are offered in the app and installed after checksum verification.

Prefer not to install? Extract `Verve-<version>-windows-x64-portable.zip` instead: the portable copy keeps all data in its own `Verve\data` folder. See [Installing Verve](docs/user/install.md) for checksums, SmartScreen, silent install flags and uninstalling.

## Getting started

1. Open **Profiles**, paste your subscription URL and select **Import**.
2. Activate the profile. The kernel starts automatically.
3. On **Overview**, turn on **System Proxy** for browsers and most apps, or **TUN** to capture all traffic.
4. Pick nodes on **Proxies** and switch between **Rule**, **Global** and **Direct** mode as needed.

### TUN mode

TUN needs administrator rights to create a virtual network adapter. Install the small `verve-service` background service once under **Settings → Network & Takeover** (Windows asks for permission), then turn on **TUN**. Verve itself keeps running as a normal user.

### Troubleshooting

- **"Port is already in use"**: another proxy client (for example Clash Verge Rev) is using the same mixed port. Quit it, or change the port under **Settings → Network & Takeover**.
- **Subscription fails to update**: check the URL in a browser. If the provider returns share links instead of a Clash/Mihomo config, request the Clash subscription format from your provider.
- **No internet after a crash**: start Verve again and it restores the original system proxy automatically, or turn off the proxy in Windows Settings.
- Logs are stored in `%LOCALAPPDATA%\Verve\Verve\data\logs` (`Verve\data\logs` for the portable copy); **Settings → Data & Maintenance** can export a sanitized diagnostics bundle for bug reports.

More answers are in the [user guide](docs/user/guide.md) and the [FAQ](docs/user/faq.md).

## Building from source

Install the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) and Visual Studio Build Tools (Desktop development with C++), then:

```powershell
./scripts/fetch-mihomo.ps1
cargo run -p verve-app
```

See the [development guide](docs/development.md) for checks, tests and packaging.

## Documentation

- [Installing Verve](docs/user/install.md), [user guide](docs/user/guide.md) and [FAQ](docs/user/faq.md)
- [Documentation index](docs/index.md)
- [Changelog](CHANGELOG.md)
- [Contributing](CONTRIBUTING.md)
- [Security policy](SECURITY.md)

## License

Verve is licensed under [GPL-3.0-or-later](LICENSE). Mihomo is a separate project distributed under its own license.
