# Verve user guide

English | [中文](guide.zh.md)

This guide covers the everyday workflow. See [Installing Verve](install.md) to get Verve onto your PC and the [FAQ](faq.md) when something doesn't work.

<a id="first-run"></a>

## First run

1. Start Verve from the Start Menu (or `verve-app.exe` in the portable folder).
2. Open **Profiles**, add a profile (see below) and activate it. The Mihomo kernel starts automatically.
3. On **Overview**, turn on **System Proxy** so browsers and most apps use Verve, or **TUN Mode** to capture all traffic.
4. Choose nodes on **Proxies** and switch between **Rule**, **Global** and **Direct** mode as needed.

Closing the window keeps Verve running in the system tray with a light background core. Use the tray menu to reopen the window, switch the system proxy, TUN, mode, profile or outbound node, or to quit Verve.

<a id="profiles"></a>

## Profiles and subscription formats

Verve runs Clash / Mihomo configuration files (YAML). You can add them in three ways:

- **Subscription URL**: paste an `http://` / `https://` URL into the import bar on **Profiles** (or use **Import from clipboard**). Verve downloads it with a Clash Verge Rev-compatible `User-Agent`, so subscription panels return their Clash/Mihomo format; you can set a custom `User-Agent` per profile.
- **`clash://install-config?url=…` links**: the installer registers `clash://` and `clash-verge://`, so "Import to Clash" buttons on provider websites open Verve and import the subscription.
- **Local files**: **New / Import Local** creates a profile from pasted YAML or imports a `.yaml` / `.yml` file.

A downloaded subscription must be a YAML document with a `proxies` or `proxy-providers` section. Plain share-link lists (`vmess://`, `ss://`, `trojan://` …, also when base64-encoded) and HTML pages are rejected with an explanation; ask your provider for the Clash / Mihomo subscription link instead.

Remote profiles show traffic usage and expiry when the provider sends a `subscription-userinfo` header, and update on the interval the provider suggests (or the one you set). **Update All** refreshes every remote profile; a failed refresh keeps the previous copy and shows the error on the profile card.

<a id="system-proxy-and-tun"></a>

## System proxy and TUN

- **System Proxy** points the Windows proxy settings at Verve's mixed port (`7897` by default). Most browsers and apps follow it. Verve restores your previous proxy settings when you turn it off, quit, or sign out, and again on the next start if Verve was closed unexpectedly.
- **TUN Mode** creates a virtual network adapter that captures all traffic, including apps that ignore the system proxy. Creating the adapter needs administrator rights, which Verve gets from a small background service instead of running itself as administrator:
  1. Open **Settings → Network & Takeover → Privileged Service Mode** and select **Install Service** (Windows asks for permission once).
  2. Turn on **TUN Mode** on **Overview**.

  If Verve later reports that the service needs repair (for example after an upgrade), use **Repair / Reinstall Service** in the same place. **Uninstall Service** removes it again.

<a id="overrides"></a>

## Overrides

Overrides change a profile without editing the downloaded file, so they survive subscription updates. Each profile, and the global scope (**Profiles → Global Overrides**), can have a YAML Merge file and a JavaScript script. Edit them in the built-in editor, which offers highlighting and completion and shows compile diagnostics when you save; the kernel only reloads a configuration that compiled and validated.

<a id="activity"></a>

## Activity

**Activity** shows live connections, the active rules and the kernel log. From a connection you can create a rule for its domain or IP in one step.

<a id="settings"></a>

## Settings

- **Network & Takeover**: mixed port, LAN access, IPv6, system proxy bypass list, TUN options and the privileged service.
- **Kernel & Overrides**: the Mihomo binary, log level and delay tests, DNS, GeoData and the external controller.
- **General & Appearance**: theme, language, **Auto Launch** at sign-in, **Silent Start** (start in the tray), global hotkeys.
- **Data & Maintenance**: encrypted local backups, WebDAV sync, log retention, links to the data / logs / runtime folders, diagnostics export, update checks and resetting settings.

<a id="files-and-logs"></a>

## Where Verve keeps its files

| What | Installer | Portable |
| --- | --- | --- |
| Profiles, overrides, settings | `%LOCALAPPDATA%\Verve\Verve\data` | `Verve\data` |
| Application logs (`verve.log.<date>`, kept for 7 days by default) | `…\data\logs` | `Verve\data\logs` |
| Crash records (`crash-<time>.log`) | `…\data\logs` | `Verve\data\logs` |
| Service log (TUN service) | `%ProgramData%\Verve\logs\verve-service.log` | same |

**Settings → Data & Maintenance** opens these folders and exports a diagnostic bundle (`.zip`) with system and network details, your settings and the recent log tail. Subscription URLs, passwords and secrets are removed from it, and you can preview every section before exporting.

If Verve closed unexpectedly, the next start shows a one-time notice with buttons to open the logs folder and export diagnostics; attach the bundle (and the `crash-*.log` file) when you [report a bug](https://github.com/wangdiandao/verve/issues).
