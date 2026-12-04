# Changelog

See [versioning and releases](docs/release.md) for the version policy and release process.

## Unreleased

## 0.1.0 - 2026-12-04

First public release of Verve, a native Windows desktop client for the Mihomo proxy kernel.

### Highlights

- Five focused views: **Overview**, **Proxies**, **Profiles**, **Activity** and **Settings**, with a Material 3 interface in English and Simplified Chinese.
- Closing the window releases all rendering resources; the kernel and tray icon keep running in the background.
- Bundled, checksum-verified Mihomo `v1.19.34`; no separate download needed.

### Core & Kernel

- Subscriptions can be imported by URL, `clash://` / `clash-verge://` link or local YAML file, and are refreshed on a schedule. Requests use a Clash Verge Rev-compatible `User-Agent`, traffic and expiry come from `subscription-userinfo`, and failed refreshes back off (5, 10, 20… minutes) instead of retrying every minute.
- Subscriptions that return share links or base64 instead of a Clash/Mihomo config are rejected with a clear message; fetches fall back to a direct connection when the kernel is stopped and to the local proxy when a direct fetch fails.
- The kernel is started, reloaded and stopped transactionally: the runtime config is recompiled on every start, validated with `mihomo -t`, and rolled back to the last working config if a reload fails.
- Rule / Global / Direct switching applies instantly without dropping connections; proxy group selections are remembered per profile.
- Activity streams connections, rules and logs at the configured log level.

### Compiler & Overrides

- Per-profile and global YAML Merge and sandboxed JavaScript overrides, edited in a built-in editor with highlighting, completion and inline diagnostics.
- `async function main` scripts are awaited; a rejected or never-settling promise reports an error instead of replacing the config.
- The runtime config always uses Verve's mixed port and control pipe: conflicting `port` / `socks-port` / `redir-port` / `tproxy-port` listeners from subscriptions are removed, and TUN mode enforces working DNS settings.

### System & Service

- System proxy takeover works on LAN and VPN/dial-up connections. Bypass entries Windows cannot express (CIDR ranges, bare IPv6, invalid ports) are converted or dropped with a warning instead of making Windows reject the whole list, and a failed takeover leaves the original proxy settings untouched. The original settings are restored on exit, on kernel crashes and after an unclean shutdown.
- TUN mode runs through the `verve-service` privileged service, so the app itself never runs as administrator. The service accepts commands only from SYSTEM, administrators and the user who installed it, and runs Mihomo from a protected copy it verified itself.
- In-app updates check GitHub Releases at startup and every 12 hours, refuse installers without a SHA-256 checksum, install silently and reopen Verve as the normal user.
- Global hotkeys, autostart, silent start and single-instance activation.

### UI & UX

- The system proxy and TUN switches show the real state read back from Windows and Mihomo, not just what was requested; if TUN cannot start, the switch stays off and explains why.
- Errors are shown in a banner with recovery actions, and errors raised from the tray while the window is closed are kept until it reopens.
- Profile cards show traffic, expiry and the last refresh failure.
- Proxy groups keep the order defined in the subscription. In Rule mode the Overview quick switch and tray **Primary Outbound** use the first visible group, in Global mode they use `GLOBAL`, and in Direct mode the tray quick switch is hidden, as in Clash Verge Rev.

### Sync & Backup

- Encrypted local backups and WebDAV sync; DNS override via a simple form or raw YAML; GeoData updates; sanitized diagnostic bundle export.

### Breaking & Migration

- Earlier development builds (`0.0.x`–`0.2.0`) have been withdrawn and versioning restarts at `0.1.0`. If you installed one of them, the in-app updater will not offer this release because it compares as older: download the `0.1.0` installer and run it over the existing installation. Profiles and settings in `%LOCALAPPDATA%\Verve` are kept.
- The privileged service protocol was reset to v1. If you installed the service with an earlier build, reinstall it from **Settings → Network & Takeover** (Verve shows a **Repair Service** prompt).

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)
