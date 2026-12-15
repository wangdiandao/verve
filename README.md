<p align="center">
  <img src="assets/verve-icon.png" alt="Verve logo" width="96" height="96" />
</p>

<h1 align="center">Verve</h1>

<p align="center">
  A fast, lightweight native desktop client for the <a href="https://github.com/MetaCubeX/mihomo">Mihomo</a> proxy kernel.
</p>

<p align="center">
  <a href="https://github.com/wangdiandao/verve/releases/latest"><img src="https://img.shields.io/github/v/release/wangdiandao/verve?style=flat-square&label=Release" alt="Latest release" /></a>
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D4?style=flat-square" alt="Windows 10/11 x64" />
  <a href="LICENSE"><img src="https://img.shields.io/github/license/wangdiandao/verve?style=flat-square&label=License" alt="GPL-3.0-or-later" /></a>
</p>

<p align="center">
  English | <a href="README.zh.md">中文</a>
</p>

<p align="center">
  <img src="assets/screenshots/overview.png" alt="Verve Overview showing live throughput, kernel health, and takeover controls" width="92%" />
</p>

Verve is built from the ground up with **Rust** and **GPUI** — no Electron, no embedded browser. It pairs a calm Material 3 Expressive interface with dynamic theming and stays out of your way: close the window and only a lightweight background core and system tray icon remain.

---

## Highlights

- **Overview at a glance**: Live download/upload speed chart, kernel status, routing mode (`Rule` / `Global` / `Direct`), one-click **System Proxy** & **TUN** switches, and a copyable terminal proxy command.
- **Fast proxy switching**: Group tabs, instant node search and sorting, single-node or group latency tests, and persistent node selection across restarts.
- **Effortless profile management**: Import subscriptions by URL, `clash://` / `clash-verge://` deep links, or local YAML files, with scheduled updates plus traffic and expiry display.
- **Safe system takeover**: System Proxy includes drift protection and automatic restoration on exit or crash. **TUN Mode** runs via a minimal privileged helper service (`verve-service`), so the desktop app itself never runs as administrator.
- **Built-in overrides workbench**: Customize per-profile or global **YAML Merge** overlays and sandboxed **JavaScript** scripts with syntax highlighting, auto-completion, live diagnostics, and dry-run validation.
- **Real-time inspection & tuning**: Inspect live connections, search routing rules, view logs, create quick rules from any connection, and configure DNS (form or raw YAML) and GeoData updates.
- **Backup, sync & daily comfort**: Encrypted local backups and WebDAV sync, light/dark themes with dynamic accent colors, tray menu, global hotkeys, autostart, silent startup, in-app verified updates, and English / Simplified Chinese UI.

| Proxy Groups & Latency Tests | Built-in YAML & JS Overrides Editor |
| :---: | :---: |
| ![Verve Proxies screen](assets/screenshots/proxies.png) | ![Verve Global Overrides YAML editor](assets/screenshots/overrides.png) |

---

## Download & Install

> **System requirements**: Windows 10 or 11 (x64). macOS and Linux are not supported yet.
> Every release bundles a checksum-verified Mihomo kernel — no separate download required.

Choose the package that fits you best from the [**Latest Release**](https://github.com/wangdiandao/verve/releases/latest):

| Package | Best for | How to use |
| --- | --- | --- |
| **`Verve-<version>-windows-x64-setup.exe`** *(Recommended)* | Daily use & automatic updates | Run the installer. Installs to `Program Files` and registers `clash://` links. Future updates are offered and verified in-app. |
| **`Verve-<version>-windows-x64-portable.zip`** | USB / no-install / multi-instance | Extract anywhere and run `verve-app.exe`. All data stays inside its own `Verve\data` folder. |

Optional: verify downloads against `SHA256SUMS.txt` attached to the same release. For SmartScreen notes, silent install flags, and uninstalling, see [Installing Verve](docs/user/install.md).

---

## Quick Start

1. **Add a profile**: Open **Profiles**, paste your subscription URL (or import a local YAML file), and click **Import**.
2. **Activate**: Select **Activate** on the imported profile — the Mihomo kernel starts automatically.
3. **Route traffic**: On **Overview**, enable **System Proxy** for browsers and most desktop apps, or turn on **TUN Mode** to capture all system traffic.
4. **Pick nodes & mode**: Choose your preferred nodes under **Proxies**, and switch between **Rule**, **Global**, and **Direct** modes anytime from Overview, Proxies, or the system tray.

### Using TUN Mode

TUN mode requires administrator privileges only to create the virtual network adapter. Go to **Settings → Network & Takeover**, install the lightweight `verve-service` helper once (Windows will prompt for permission), and toggle **TUN Mode** on. Verve's interface stays running as a standard user.

---

## Troubleshooting

<details>
<summary><strong>"Port is already in use"</strong></summary>

Another proxy client (such as Clash Verge Rev) is using the same mixed port. Quit the other client, or change the mixed port under **Settings → Network & Takeover**.

</details>

<details>
<summary><strong>Subscription fails to update</strong></summary>

Open the subscription URL in a browser to verify it is reachable. If your provider returns plain share links instead of a Clash/Mihomo YAML config, request the Clash subscription format from your provider.

</details>

<details>
<summary><strong>No internet access after an unexpected crash</strong></summary>

Reopen Verve and it will automatically restore your original system proxy settings — or manually turn off the proxy toggle in Windows Settings.

</details>

<details>
<summary><strong>Where to find logs & diagnostics</strong></summary>

Logs are stored in `%LOCALAPPDATA%\Verve\Verve\data\logs` (or `Verve\data\logs` for portable installs). When reporting an issue, use **Settings → Data & Maintenance** to export a sanitized diagnostics bundle.

</details>

For deeper walkthroughs and answers, read the [User Guide](docs/user/guide.md) and [FAQ](docs/user/faq.md).

---

## Documentation

- **For users**: [Installing Verve](docs/user/install.md) · [User Guide](docs/user/guide.md) · [FAQ](docs/user/faq.md)
- **For contributors**: [Documentation Index](docs/index.md) · [Development Guide](docs/development.md) · [Contributing](CONTRIBUTING.md)
- **Project**: [Changelog](CHANGELOG.md) · [Security Policy](SECURITY.md)

## Building from Source

Install the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) and Visual Studio Build Tools (*Desktop development with C++*), then run:

```powershell
./scripts/fetch-mihomo.ps1
cargo run -p verve-app
```

See the [Development Guide](docs/development.md) for checks, tests, and packaging details.

## License

Verve is licensed under [GPL-3.0-or-later](LICENSE). Mihomo is an independent project distributed under its own license.
