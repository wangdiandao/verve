<p align="center">
  <img src="assets/verve-icon.png" alt="Verve" width="88" height="88" />
</p>

<h1 align="center">Verve</h1>

<p align="center">
  English | <a href="README.zh.md">中文</a>
</p>

Verve is a native desktop proxy client built with **Rust** and **GPUI (`gpui-material`)** on a cross-platform architecture, currently focused on **Windows** through `0.1.0` (with macOS and Linux planned post-`0.1.0`). It targets the **Mihomo** kernel first with decoupled abstractions, native **YAML Merge** and sandboxed **JavaScript** configuration overrides, and a clean Material 3 Expressive interface.

> **Status:** **`0.2.0`** released (Windows reliability overhaul & Privileged Service Protocol v2): unifies `verve-service` with service-private runtime staging, upgrades system proxy takeover to native WinINET with DNS flush and session-ending cleanup, hardens compiler YAML anchor/DNS/TUN invariants, delivers truthful error & service-repair UI, and ships a locked Windows **NSIS** installer (`Verve-0.2.0-windows-x64-setup.exe`) with pinned Mihomo sidecar and full in-app updater; macOS/Linux targets and installer code signing remain planned. See [Versioning and releases](docs/release.md) for the full versioned roadmap.

## Design goals

- **Native and window-decoupled.** GPU-rendered via GPUI; closing the main window releases all window and rendering resources while the headless core and system tray remain resident.
- **Modular and decoupled.** Strict compile-time Cargo Workspace DAG, headless backend core (`verve-core`), feature-sliced UI modules (`verve-app`), and explicit extension traits (`ProxyKernel`, `CompilerStage`, `ScriptEngine`, `BackupBackend`).
- **Streamlined daily UX.** Five focused views (`Overview`, `Proxies`, `Profiles`, `Activity`, `Settings`) following Material 3 inline controls and slide-over side sheets—no legacy modal sprawl.
- **Least privilege and safety.** The GUI runs unprivileged; TUN mode delegates kernel spawning via authenticated local IPC to a minimal privileged supervisor (`verve-service`). Configuration compilation runs in an immutable preflight pipeline with atomic rollback.

## Versioned roadmap overview

Development proceeds strictly by semantic milestones rather than abstract phases:

| Target Version | Scope |
| --- | --- |
| `0.0.1` | Workspace skeleton and headless kernel loop (`verve-config`, `verve-kernel`, `verve-kernel-mihomo`, `verve-compiler` Merge + preflight, `verve-core`). |
| `0.0.2` | Native UI kit (`verve-ui-kit`), OS integration (`verve-sys`), privileged supervisor (`verve-service`), and `verve-app` shell + tray + `UiStore` bridge + `rust-i18n` bilingual localization (`zh-CN` / `en-US`). |
| **`0.0.3`** | **First daily-usable milestone (P0 core):** Overview, Proxies, Profiles, essential Network & Appearance Settings, system proxy, and TUN mode. |
| `0.0.4` | Native `verve-editor` (YAML/JS + diagnostics), QuickJS override sandbox, Activity center (Connections + one-click Add Rule, Rules, Logs), and Proxy/Rule Providers. |
| `0.0.5` | `verve-sync` (local encrypted archive & WebDAV), DNS override dual-mode, GeoData updates, and full Settings coverage. |
| `0.0.6` | Global hotkeys, on-demand exit IP lookup, external TCP controller (opt-in), closed connection history, sanitized diagnostics export, and Windows performance & polish (cold start, closed-window memory release, 10k+ rules/connections virtual lists). |
| **`0.1.0`** | **First stable-contract milestone (Windows-only):** Lock `verve-config` forward migration guarantees and freeze the `verve-protocol` v1 IPC contract on Windows (macOS/Linux targets, installer signing, and automated release publishing deferred post-`0.1.0`). |
| **`0.2.0`** | **End-to-end reliability overhaul & Privileged Service v2:** Upgrade `verve-protocol` to v2, unify `verve-service` with runtime staging and legacy migration, switch Windows system proxy to native WinINET, harden compiler YAML/DNS/TUN invariants, and enforce full UI state truthfulness. |

## Project documentation

- [Documentation index](docs/index.md)
- [System architecture](docs/architecture.md)
- [Product design and feature audit](docs/design.md)
- [Development guide](docs/development.md)
- [Versioning and releases](docs/release.md)
- [Contributing](CONTRIBUTING.md)
- [Changelog](CHANGELOG.md)

## License

Verve is planned under **GPL-3.0-or-later**.
