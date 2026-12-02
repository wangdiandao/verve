# Changelog

See [versioning and releases](docs/release.md) for the version progression policy, milestone roadmap, and release process.

## Unreleased

### System & Service

- Fixed Windows system proxy activation failing with `InternetSetOptionW(INTERNET_OPTION_PER_CONNECTION_OPTION) failed: ERROR_INVALID_PARAMETER (os error 87)`: removed the unbracketed IPv6 literal `::1` from Windows' default WinINET bypass list (retaining `[::1]`), normalized bare IPv6 bypass entries (e.g., `::1`, `fe80::1`, `fe80::*`, `http://::1`) to bracketed WinINET syntax across takeover and drift detection, and added an invalid-bypass fallback when restoring a disabled pre-takeover proxy state.

## 0.2.0 - 2026-12-02

### Core & Kernel

- Fixed Windows service-mode Mihomo startup failures by stripping the `\\?\` verbatim path prefix from canonicalized binary, working-directory, and config arguments after `verve-service` allowlist validation (preventing Go/Mihomo `ERROR_INVALID_NAME` errors when joining forward-slash paths such as `geoip.metadb`), and captured both child stdout and stderr into the diagnostic ring buffer.
- Fixed stale kernel status desynchronization in `DaemonIpcSupervisor` and `AppCoordinator`: cleared cached running/PID state when `verve-service` reports `NotRunning`, made `stop_supervisor` idempotent on `NotRunning`, polled authoritative remote liveness and output tail during startup readiness and periodic crash watchdog ticks, and adopted already-running service-supervised kernels instead of failing with stale `AlreadyRunning` errors.
- Overhauled kernel lifecycle, watchdog, and network reliability in `verve-core` & `verve-kernel-mihomo`: always recompile `active.yaml` fresh on start/restart; stage configs via `StageRuntime` before Service Mode hot-reloads; perform full restart on `external-controller` / `secret` changes; disable OS system proxy, clear `ProxiesSlice`, reset live `RuntimeSlice::tun_enabled`, and flush OS DNS cache on stop and confirmed watchdog loss; reject `SetSystemProxy(true)` while stopped; enforce Windows TUN privilege gating with Direct → Service auto-promotion; make Service Mode switches, global overrides, and quick rules transactional; offload Service Install/Uninstall off the coordinator loop; add strict timeouts to `ProtocolServiceIpcClient`, reload requests (`DEFAULT_RELOAD_TIMEOUT`), and Telemetry WebSockets (`reconnect_all()` on wake/network change); and wire `OsEvent::SessionEnding` to a 2-second hard-deadline shutdown cleanup.
- Added graceful process shutdown (Windows `CTRL_BREAK_EVENT` / Unix `SIGTERM` grace period before forced kill) and startup identity-verified orphan `mihomo` cleanup across both direct and service supervisors.

### Compiler & Overrides

- Expanded YAML `<<: *anchor` merge keys recursively via `apply_merge()` and enabled `serde_json` `preserve_order` so profiles using anchors and order-sensitive maps (`dns.nameserver-policy`, `hosts`) compile without corruption.
- Hardened `RuntimeInjectionStage` invariants: stripped conflicting legacy listener ports (`port`, `socks-port`, `redir-port`, `tproxy-port`, `bind-address`) when injecting `mixed-port`, injected `profile: { store-selected: true, store-fake-ip: true }`, enforced TUN `auto-detect-interface: true`, `tcp://any:53` default `dns-hijack`, and `dns.enable: true`, and upgraded curated DNS defaults with `respect-rules`, `proxy-server-nameserver`, `fallback-filter`, and Windows NCSI/NTP/LAN `fake-ip-filter` entries.

### System & Service

- Unified the Windows SCM service name to `verve-service` (`"Verve Privileged Service"`) across `verve-protocol`, `verve-service`, and the NSIS installer (`verve.nsi`) with automatic migration/cleanup of legacy service registrations (`io.verve.verve-service`, `VerveService`), protected binary staging under `%ProgramData%\Verve\service\`, SCM failure recovery, Windows Firewall rule management, persistent rotating service logs (`--log-file`), and stale loopback proxy cleanup on NSIS uninstall.
- Upgraded `verve-protocol` to v2 (`StageRuntime` / `RuntimeStaged`, enriched `HandshakeAck` version/capabilities/policy and `KernelServiceStatus` exit diagnostics) with service-private runtime staging (`%ProgramData%\Verve\service-runtime`, non-executable asset allowlist, symlink/reparse rejection, trusted `current_dir` blocking `wintun.dll` LPE), hardened Windows Named Pipe SDDL (`(A;;0x0012019b;;;AU)`) + `ImpersonateNamedPipeClient` peer checks, resilient accept loops, and bounded `ReadStderrTail`.
- Replaced Windows system proxy management with native WinINET `INTERNET_PER_CONN_OPTION_LISTW` across LAN and RAS/VPN connections (preserving PAC/AutoDetect/bypass drift detection), added `flush_dns_cache()` (`DnsFlushResolverCache`), added a hidden top-level Windows `PowerNetMonitor` HWND for `WM_QUERYENDSESSION`/`WM_ENDSESSION` (`OsEvent::SessionEnding`), and added diagnostic log capture (`--log-file`) for elevated UAC operations.

### UI & Packaging

- Surfaced `RuntimeSlice::last_error` and `service_needs_repair` directly in `AppShell` via a dismissible Material 3 alert banner with actionable **Restart Kernel** / **Repair Service** and quick Settings navigation buttons, plus diagnostic tooltips on the TitleBar health indicator.
- Upgraded Settings (**Network & Takeover** and **Kernel & Overrides**) and **Overview** for full state truthfulness: displayed live `verve-service` version, staging capability, restart count, last kernel exit reason, and actionable **Repair / Reinstall Service** highlights; awaited real `CommandBus` results before clearing `dirty` or showing "Saved" toasts (surfacing inline and snackbar errors on backend rollback); guarded the Overview **System Proxy** toggle when the kernel is stopped; and added in-flight loading/disabled guards across kernel Start/Stop/Restart, Service Check/Install/Uninstall, and Overview quick toggles.
- Embedded `packaging/windows/verve.ico` (resource ID `1`, loaded by GPUI for window/taskbar/Alt+Tab chrome) and PE version metadata into `verve-app.exe` and `verve-service.exe`, and added the Verve brand icon to the client-drawn `TitleBar` and repository READMEs.
- Removed the Light/Dark theme quick toggle button from the top-right `TitleBar` (theme mode remains configurable under **Settings → General & Appearance**).
- Fixed garbled Simplified Chinese component names and descriptions in the Windows NSIS installer by passing `/INPUTCHARSET UTF8` and `/OUTPUTCHARSET UTF8` to `makensis.exe` in `scripts/build-nsis-installer.ps1`.
- Removed the active connection count badge from the **Activity** sidebar navigation item.
- Fixed vertical alignment of the subscription URL input bar on the **Profiles** page so the outlined `TextField` matches the `40px` visual height and vertical centerline of the adjacent clipboard paste and **Import** buttons, and replaced the built-in `clearable(true)` button with a compact `28px` localized clear button so entering text never expands the input height.
- Upgraded `gpui-material` to `0.4.3` (paired with `gpui-base 0.12.0`, `gpui-pre` / `gpui-pre-platform` / `gpui-pre-sum-tree 0.3.15`, and Rust toolchain / MSRV `1.100.0`), removing the obsolete `rustybuzz` dev profile override and unused Cargo manifest dependencies flagged by Rust `1.100.0`.

### Breaking & Migration

- **Privileged service Protocol v2 upgrade**: `verve-protocol` bumped to v2 (`PROTOCOL_VERSION = 2`) with canonical Windows service name `verve-service`. Existing installations with an older v1 service will see an actionable **Repair / Reinstall Service** prompt in Verve (or upgrade automatically when running the NSIS installer).

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.1.0...v0.2.0

## 0.1.0 - 2026-12-02

### Core & Kernel

- Added boot auto-start (`auto_start_on_boot`) and a live kernel crash watchdog that immediately restores OS system proxy on unexpected kernel exits while preserving desired system proxy intent across restarts.
- Added pinned `MetaCubeX/mihomo` (`v1.19.34`) sidecar manifest (`scripts/mihomo-sidecar.json`) with SHA-256-verified cross-platform fetch scripts (`scripts/fetch-mihomo.ps1`, `scripts/fetch-mihomo.sh`), structured `MihomoBinaryResolution` source tracking (`Custom`, `Sidecar`, `SystemPath`, `NotFound`) in `RuntimeSlice`, and strict file validation/auto-detect reset in `set_mihomo_binary_path`.
- Added end-to-end in-app update lifecycle (`verve-core`, `verve-config`, `verve-sys`): automatic startup release checking (`local.auto_check_updates`, `local.skipped_update_version`), Windows NSIS release asset discovery (`Verve-<version>-windows-<arch>-setup.exe`), streaming download with live progress & SHA-256 verification (`UpdateDownloader` / `ReqwestUpdateDownloader`), and detached UAC-safe NSIS installer launch (`WindowsNsisInstaller` / `verve_sys::launch_installer`).
- Added OS-aware default system proxy bypass presets (`use_default_bypass`), periodic System Proxy Guard drift detection & re-apply (`sysproxy_guard_enabled` / `sysproxy_guard_interval_secs`), and optional automatic system proxy disable when enabling TUN (`auto_disable_sysproxy_on_tun`).
- Switched proxy mode changes to fast `PATCH /configs`, made config/settings reloads transactional with automatic `last_known_good.yaml` rollback, added `mixed_port` TCP bindability prechecks, offloaded slow subscription/delay/WebDAV tasks off the coordinator loop under `CancellationToken`, and enforced HTTP response body size caps (`16 MiB` subscriptions, `1 MiB` exit IP / updater).
- Added `clash://` and `clash-verge://` deep-link subscription import (cold start and secondary-instance forwarding), `x-oss-meta-subscription-userinfo` / `profile-update-interval` / `profile-web-page-url` subscription header parsing, and OS CSPRNG external controller secret generation (`rand::rng()`).
- Extended `SyncableConfig` (`verve-config`) with `HotkeysConfig`, opt-in `ExternalControllerConfig` (with strict secret strength and CORS validation), `confirm_on_exit`, `reorder_profiles`, and diagnostic secret redaction helpers (`to_sanitized_toml_string`, `sanitize_yaml_secrets`, `sanitize_url_credentials_and_query`).
- Extended `ProxyGroup` (`verve-kernel` / `verve-kernel-mihomo`) with `fixed: Option<String>`, added `ClosedConnectionInfo`, implemented `ProxyKernel::unfix_proxy` (`DELETE /proxies/:group`) and runtime-updatable controller secrets (`ProxyKernel::set_secret`), and added `StateStore::remove_proxy_selection`.
- Wired 11 new `AppCoordinator` / `CommandBus` commands (`LookupExitIp`, `UpdateExternalControllerSettings`, `UpdateHotkeys`, `ClearClosedConnections`, `BuildDiagnosticPreview`, `ExportDiagnosticBundle`, `ExportLogsText`, `UnfixProxy`, `ReorderProfiles`, `SetConfirmOnExit`, and `TrimIdleMemory`), strictly on-demand egress IP probing (`ExitIpLookup` / `ReqwestExitIpLookup` with zero background polling), sanitized diagnostic preview & atomic `.zip` bundle export (`system-info.json`, redacted `settings.toml` / `local.toml` / `active.yaml`, recent logs tail), and `OsEvent::HotkeyTriggered` dispatch.
- Eliminated high-frequency `ActivitySlice` deep-cloning by wrapping `connections`, `closed_connections` (bounded 200-entry ring buffer), `rules`, `rule_providers`, and `logs` in `Arc` with dedicated sub-field revisions (`connections_rev`, `closed_connections_rev`, `rules_rev`, `logs_rev`); added batched log telemetry flushes, immediate `connections` release on last `Connections` lease drop, idle reconnect parking when stopped, lazy `reqwest::Client` initialization, and deferred expired-log cleanup.

### Compiler & Overrides

- Extended `RuntimeInjectionConfig` and `RuntimeInjectionStage` (`verve-compiler`) to strip `external-controller`, `secret`, and `external-controller-cors` when disabled, and validate and inject all three when the opt-in external TCP controller is enabled.
- Deferred `VerveLanguageProvider` regex compilation (`verve-editor`) to lazy on-demand initialization so cold starts that do not open an editor pay zero regex compilation cost.

### UI & UX

- Overhauled desktop layout and copy density across all five views: replaced Settings' inner sidebar with top horizontal category tabs and progressive disclosure (collapsing DNS, Global Hotkeys, and System Proxy Guard interval when disabled), layered `SideSheetHost` below the `40px` `TitleBar`, restored Light/Dark quick toggle in `TitleBar`, narrowed the collapsible sidebar to `196px`, persisted & restored window dimensions, added clipboard subscription import + hostname-only URL redaction + **Open Homepage** overflow action on Profile cards, and localized `verve-editor` search and diagnostic popovers.
- Added dynamic system tray submenus for one-click **Profiles** switching, **Primary Outbound** node switching (with active checkmarks and cached latencies), and **Restart Kernel**, and fixed tray controller residency so the native tray icon stays alive across window closes.
- Added on-demand Exit IP lookup (IP, country/city, ISP, Proxy/Direct badge, loading/error states, zero auto-polling) to the **Overview** status bar, pinned/fixed indicator + **Unfix** action to automated **Proxies** group headers, and **Copy Subscription URL** + **Move Up / Move Down** profile reordering to **Profiles** cards.
- Added **Active / Closed (`N`)** connection history switching (with read-only closed `ConnectionDetailSheet`, Quick Rule support, and Clear History) and **Export Logs (`.txt`)** / **Open Logs Directory** actions to the **Activity Center**, backed by sub-revision-cached index filtering/sorting and zero-clone row rendering for 10,000+ rules and connections.
- Added collapsed-by-default **Advanced: External TCP Controller** settings (with masked secret + 32-character secret generator and CORS options) under **Kernel & Overrides**, **Kernel Binary** status pill and custom Mihomo path override/auto-detect reset under **Kernel & Overrides**, **Confirm Before Exiting** and **Global Hotkeys** (5 core shortcuts with per-action conflict feedback) under **General & Appearance**, and **Preview Diagnostics** (`DiagnosticPreviewSheet` `SideSheet`) + **Export Diagnostic Bundle (`.zip`)** under **Data & Maintenance**, with 1:1 mirrored `en-US` / `zh-CN` localization.
- Added a unified **About** card at the bottom of **Settings → Data & Maintenance** (merging the previous Updates & Reset card) featuring the Verve brand icon, project name, clickable GitHub repository link, version badge, **Auto-check for updates** switch, **Check for Updates** button, and **Reset Default Settings**, paired with a centered Material 3 **Update Dialog** (`ModalDialogHost` + `UpdateDialogView`) that displays release CHANGELOG notes, an auto-check checkbox, **Skip This Version**, **Remind Me Later**, and **Download Update** / **Install & Restart** progress and handoff.
- Added zero-copy/shared `TrafficChart` & `MiniSparkline` data paths and cached Material theme/status tokens in `verve-ui-kit`, cached `symbol_icon()` SVG bytes, closed `SideSheetHost` on route navigation, filtered `AppShell` Activity repaints to connection-count changes, and scheduled a 300ms debounced `trim_idle_memory()` after window close.

### System & Service

- Hardened OS security and privilege boundaries: blocked local privilege escalation in `verve-service` by rejecting kernel binaries in unprivileged user-writable directories unless `--allow-sha256` pinned, added native OS privilege elevation (`ShellExecuteExW("runas")` / `osascript` / `pkexec`) for service install/uninstall, replaced `cmd /C start` with native `ShellExecuteW` / `open` / `xdg-open` launchers, unified canonical `APP_ID` and default data directory resolution, and implemented Windows `PowerNetMonitor` (`WM_POWERBROADCAST` + `NotifyIpInterfaceChange`) feeding wake/network-change recovery.
- Implemented Windows global hotkeys (`GlobalHotkeyManager`, `HotkeyAction`, `HotkeySpec`, `HotkeySyncReport` backed by a lazy Win32 `RegisterHotKey` worker thread), sanitized local network interface snapshots (`collect_network_interfaces` via Win32 `GetAdaptersAddresses`), and Windows working-set trimming (`trim_process_working_set` via `SetProcessWorkingSetSize`) in `verve-sys`.
- Optimized `verve-app` cold start and tray residency: moved `SingleInstanceGuard` acquisition before multi-thread Tokio runtime creation, cached tray icon/state updates in `verve-sys`, wired `HotkeyAction::ToggleWindow`, and added `ConfirmDialogHost` exit confirmation when `confirm_on_exit` is enabled.
- Locked Windows desktop packaging to **NSIS 3.x** (`packaging/windows/nsis/verve.nsi`, `packaging/windows/verve.ico`, `scripts/build-nsis-installer.ps1`, `.github/workflows/release-windows.yml`) bundling `verve-app.exe`, `verve-service.exe`, and the SHA-256-verified Mihomo sidecar into `$PROGRAMFILES64\Verve` with `clash://` / `clash-verge://` registration, bilingual setup UI, silent upgrade support, and `SHA256SUMS.txt` manifests.

### Breaking & Migration

- **Windows-only `0.1.0` delivery scope**: Scoped `0.1.0` deliverables, packaging, and release verification to **Windows** (`x86_64-pc-windows-msvc` / `aarch64-pc-windows-msvc`) while preserving cross-platform architectural boundaries for post-`0.1.0` macOS and Linux support.
- **Frozen `verve-protocol` v1 IPC contract**: Formalized and froze the v1 length-prefixed `postcard` IPC wire format (`PROTOCOL_VERSION_V1 = 1`, `MIN_SUPPORTED_PROTOCOL_VERSION = 1`, `MAX_SUPPORTED_PROTOCOL_VERSION = 1`, enum discriminants, field ordering, and `UnsupportedVersion` negotiation) in [`crates/verve-protocol/CONTRACT_V1.md`](crates/verve-protocol/CONTRACT_V1.md) with wire-level golden vector tests.
- **`verve-config` v1 forward migration guarantees**: Added deterministic forward migration guards for `settings.toml`, `local.toml`, and SQLite `state.db` (`PRAGMA user_version`), rejecting unknown future versions with `ConfigError::UnsupportedSchemaVersion` and creating atomic pre-migration `.v<old>.bak` backups before rewriting upgraded configs.

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.0.5...v0.1.0

## 0.0.5 - 2026-12-01

### Core & Kernel

- Tracked in-flight remote profile refreshes in `ProfilesSlice::refreshing_profile_ids` via an RAII guard in `AppCoordinator::handle_refresh_profile`, keeping refresh state synchronized across views and error/cancellation paths.
- Extended `SyncableConfig` (`verve-config`) with `DnsConfig` (curated form + raw YAML dual-mode), `unified_delay`, `auto_close_connections`, `default_delay_test_timeout_ms`, and `log_retention_days`, extended `LocalMachineConfig` with `silent_start` and machine-local `WebDavConfig`, and added `ConfigManager::{logs_dir, backups_dir, cleanup_expired_logs}`.
- Added `ProxyKernel::update_geodata` implemented in `MihomoKernel` (`POST /configs/geo`) and wired 17 new `AppCoordinator` / `CommandBus` commands (`UpdateKernelSettings`, `UpdateDnsSettings`, `UpdateGeoData`, `SetSilentStart`, `SetLogRetentionDays`, `CleanupLogsNow`, `ExportLocalBackup`, `RestoreLocalBackup`, `UpdateWebDavSettings`, `TestWebDavConnection`, `WebDavBackupNow`, `WebDavListSnapshots`, `WebDavRestoreSnapshot`, `WebDavDeleteSnapshot`, `GetAppDirectories`, `CheckForUpdates`, and `ResetDefaultSettings`), automatic connection closing on proxy switch, scheduled log cleanup & WebDAV auto-sync, and a pluggable `GitHubUpdateChecker`.

### Compiler & Overrides

- Extended `RuntimeInjectionConfig` and `RuntimeInjectionStage` (`verve-compiler`) to inject `unified-delay` and dual-mode DNS overrides (synthesizing Mihomo `dns` + `hosts` in curated form mode or parsing/validating raw YAML with line/column diagnostics in YAML mode).

### Sync & Backup

- Implemented the `verve-sync` backup and synchronization subsystem: syncable-domain-only (`settings.toml`, `profiles/`, `overrides/`) encrypted archive packing and atomic restoration using ZIP Deflate + Argon2id + AES-256-GCM (with AAD header authentication, path-traversal/zip-bomb guards, and strict preservation of machine-local `local.toml`), alongside `LocalDirectoryBackend`, RFC 4918 `WebDavBackend` (`test_connection`, `MKCOL`, `PROPFIND`, `PUT`, `GET`, `DELETE`), and `InMemoryBackupBackend`.

### UI & UX

- Optimized `verve-editor` for 10,000+ line Mihomo subscription YAMLs: defaulted code editors to horizontal scrolling (`soft_wrap(false)`) with a workbench word-wrap toggle (`IconToggleButton`), disabled per-frame full-document OS accessibility value cloning above `32 KiB`, replaced YAML/large-file `SyntaxContext` full reparsing with O(single-line) scanning, cached `MaterialHighlightTheme` and `QueryCursor` + viewport style spans, and added a zero-AST viewport-only `FastYamlHighlighter` with top-level indent folding for large YAML documents (`> 1,500` lines or `> 96 KiB`).
- Added inline animated loading spinners and click suppression (`.loading(true)`) to the Overview active profile refresh button and Profiles refresh/Update All buttons so in-flight subscription refreshes clearly indicate progress and ignore duplicate clicks.
- Aligned the Override Workbench side sheet layout flush with the `Sheet` header, placed the read-only badge and action buttons on a single aligned toolbar row, and constrained `ButtonGroup` containers with `flex_1().min_w_0()` so tab and output panel headers never wrap awkwardly.
- Completed all 4 **Settings** categories (`Network & Takeover`, `Kernel & Overrides`, `General & Appearance`, `Data & Maintenance`) with full `zh-CN` / `en-US` localization: added Kernel log level, unified delay, auto-close connections on switch, default delay probe URL/timeout, dual-mode DNS override (curated form + 680px native `verve-editor` `DnsYamlEditorSheet`), GeoData update, read-only `ActiveRuntimePreviewSheet`, silent tray startup (`--silent` / `local.silent_start`), daily rotated file logging via `tracing-appender`, local encrypted backup/restore, WebDAV sync + 480px `WebDavHistorySheet`, automatic log retention & cleanup, OS directory quick-open buttons, GitHub Releases update checks, and confirmed Reset Default Settings.

## 0.0.4 - 2026-11-29

### Core & Kernel

- Decoupled `mihomo -t` configuration preflight timeout (`DEFAULT_PREFLIGHT_TIMEOUT`, 60s) from the 5s IPC `request_timeout` in `MihomoKernelConfig` and `MihomoCoordinatorBuilder`, and clarified timeout diagnostics so first-time GeoIP/GeoSite database or remote provider downloads do not prematurely fail profile activation.
- Extended `ProfileSource::Remote` (`verve-config`) with per-profile fetch options (`use_proxy`, `user_agent`, `timeout_secs`), added `ConfigManager` global override and `active.yaml` helpers, and persisted `updated_at_unix_secs` in SQLite even when remote subscriptions omit `subscription-userinfo` headers.
- Extended `ConnectionInfo` (`source_ip`, `source_port`, `process`, `process_path`, `sniff_host`, instantaneous `upload_bps` / `download_bps`) and `ProxyProviderInfo` (optional subscription quota/expiry), added `ProxyKernel::{fetch_proxy_providers, health_check_proxy_provider}` implemented on `MihomoKernel`, and switched kernel log streaming to `/logs?level=debug` so all four log levels can be filtered live.
- Fixed `TelemetryHub` clean-EOF reconnect while RAII `TelemetryLease` holders remain active, computed per-connection instantaneous transfer rates, added 60-second periodic auto-update scheduling for remote profiles, and added 15 `AppCoordinator` / `CommandBus` commands (`RefreshAllProfiles`, `UpdateProfileMeta`, `ReadOverrideContent`, `SaveOverrideContent`, `PreviewCompile`, `SetGlobalOverridesEnabled`, `ResolveOverrideFilePath`, `AddQuickRule`, `RemoveQuickRule`, `CloseConnection`, `ClearLogs`, `UpdateProvider`, `UpdateAllProviders`, `RefreshProxyProviders`, and `HealthCheckProxyProvider`).

### Compiler & Overrides

- Implemented the sandboxed `QuickJsScriptEngine` (`verve-compiler`, powered by `rquickjs`) executing `function main(config, profileName)` inside short-lived isolated runtimes with enforced memory/stack limits, wall-clock timeout interruption, bounded `console.{log,info,warn,error,debug}` capture, and line/column diagnostic extraction.
- Added `CompilerPipeline::compile_report` preserving pre-error console logs and multi-diagnostic output across dry-run and commit paths, added `normalize_quick_rule` / `insert_quick_rule_dedup`, stripped leading UTF-8 BOMs during YAML parsing, and wired `QuickJsScriptEngine` as the default script engine (including the idle bootstrap fallback when Mihomo is not yet installed).

### UI & UX

- Implemented **`verve-editor`** — a native Material Design 3 YAML/JavaScript code editor modeled directly on `gpui-component`'s `Editor` over `gpui-base` (without depending on `gpui-component`), featuring Rope editing, incremental Tree-sitter YAML/JS syntax highlighting and structural folding, M3-harmonized Light/Dark syntax palettes, baseline-aligned line-number gutter with fold chevrons, M3 search/replace bar, static Mihomo YAML/JS completions (`MihomoCompletionProvider`), and inline diagnostic squiggles, hover popovers, and jump-to-line navigation.
- Upgraded the **Profiles** view (`verve-app`) with the 720px native `verve-editor` Override Workbench side sheet (raw YAML, per-profile and global Merge & JS Script with inline enable switches, read-only `active.yaml` preview, Save & Apply / dry-run Validate, starter templates, external OS editor launch, and embedded Diagnostics & Script Console panel), profile metadata editor side sheet (including collapsed-by-default advanced `User-Agent`/timeout settings), and batch **Update All** refresh.
- Implemented the **Activity Center** (`verve-app`) with strict on-demand RAII `TelemetryLease` streaming (zero background idle streams on tab switch or navigation away): virtualized **Connections** table with search, `All`/`TCP`/`UDP` filter, sortable columns, pause/resume, single & batch close, 440px `ConnectionDetailSheet`, and right-click/action 420px `QuickRuleSheet`; virtualized **Rules** list with search, copy, and 460px `RuleProvidersSheet`; and virtualized monospace **Logs** stream with level filtering, search, pause, clear, and click-to-copy.
- Added the **Proxy Providers** side sheet (`460px`) in the **Proxies** view with vehicle/quota metadata, expandable node latency lists, per-provider Health Check & Update, and Update All.
- Updated `SideSheetHost` to pass `.max_width(width)` alongside `.extent(width)` with a distinct close-panel accessibility label (`shell.close_sheet`), and added `format_unix_time_hms_ms` and `format_elapsed_compact` helpers to `verve-ui-kit`.
- Removed explanatory card subtitles, switch/input supporting helper subtexts, empty-state explanatory descriptions, and the static service privilege guidance banner across all desktop views (`Overview`, `Proxies`, `Profiles`, `Activity`, `Settings`) while keeping live status telemetry, validation errors, and destructive confirmation prompts.

## 0.0.3 - 2026-11-26

### Core & Kernel

- Added `TunConfig` (`stack`, `auto_route`, `strict_route`, `dns_hijack`, `mtu`, `route_exclude_address`), `theme_seed_color`, and `default_delay_test_url` to `SyncableConfig` with backwards-compatible TOML deserialization, validation, and safe `ConfigManager::remove_profile_files`.
- Added `ProxyKernel::fetch_version` (implemented in `MihomoKernel`) and tracked `kernel_version`, `kernel_started_at_unix_secs`, and `ServiceStatus` in `RuntimeSlice`.
- Implemented remote subscription fetching and validation (`SubscriptionFetcher` / `ReqwestSubscriptionFetcher`, `subscription-userinfo` / `profile-title` / `content-disposition` parsing) alongside 12 new `AppCoordinator` / `CommandBus` commands (`ImportRemoteProfile`, `RefreshProfile` with rollback on fetch/YAML error, `DeleteProfile`, `RestartKernel`, concurrent `TestGroupDelay` / `TestAllGroupsDelay`, `UpdateNetworkSettings`, `UpdateTunSettings`, `SetThemeSeedColor`, `SetAutoLaunch`, `SetServiceMode`, and `ServiceAction`).

### Compiler & Overrides

- Extended `RuntimeInjectionConfig` with `TunInjectionConfig` so `RuntimeInjectionStage` injects full TUN parameters (`stack`, `auto-route`, `strict-route`, `mtu`, `dns-hijack`, `route-exclude-address`, and `device`) when TUN mode is enabled.

### UI & UX

- Implemented the **Overview** dashboard (`verve-app`) with responsive two-column master controls (routing mode, system proxy, and privileged TUN), active profile quota/expiry summary and quick outbound node switcher, copyable terminal proxy command bar (`PowerShell`, `Bash`, `Zsh`, `Fish`, `CMD`), live GPU Canvas traffic chart, and kernel version/uptime/restart status bar.
- Implemented the **Proxies** view (`verve-app`) with routing mode selector, global node search, collapsible proxy groups, per-group sorting (`Default`, `Latency`, `Name`), active-node locate, single & batch latency probing, and an adaptive multi-column node grid.
- Implemented the **Profiles** view (`verve-app`) with remote subscription URL import, scoped local YAML creation/file import side sheet, profile cards displaying quota progress and expiration status, one-click activation, subscription refresh, detail inspection side sheet, and guarded delete confirmation.
- Implemented the **Settings** view (`verve-app`) with responsive `Network` and `General` category forms covering `mixed-port`, Allow LAN, IPv6, system proxy bypass rules, TUN core parameters (`stack`, `mtu`, `auto-route`, `strict-route`, `dns-hijack`, `route-exclude-address`), privileged service mode & actions, theme mode & dynamic Material 3 accent seed colors (presets + custom hex), live language switching, and OS login auto-launch.
- Replaced raw click containers for the Settings left category rail and dynamic accent seed color swatches with accessible Material 3 `NavigationRail` / `NavigationItems` and `ChipGroup` controls so all Settings navigation and theme preset controls support keyboard focus and native OS accessibility trees.
- Added UTC date/datetime formatters (`format_unix_date`, `format_unix_datetime`), 7 Material 3 Expressive `SEED_COLOR_PRESETS`, and hex seed color parsing/formatting helpers to `verve-ui-kit`.
- Wired `CommandDispatcher` async wrappers for all new P0 commands, dual error/info `ToastNotification` snackbar routing, dynamic `theme_seed_color` application, `ProtocolServiceIpcClient` bootstrap wiring, and shared `common.*` bilingual locale keys in `verve-app`.
- Refined the `AppShell` navigation chrome: removed the redundant `NavigationRail` headline text, switched collapsed rail destinations to icon-only mode with larger 24dp icons, and removed the theme toggle button from the `TitleBar` (theme switching remains in `Settings`).
- Upgraded `gpui-material` to `0.4.1` (bringing Material ripple/state-layer feedback, pill-expand & color-interpolated active indicators, and native `NavigationRail::footer` support) and moved the `AppShell` sidebar telemetry pod into `NavigationRail::footer`.
- Unified the `AppShell` sidebar onto a single `NavigationRail` driven by `NavigationRailState` (`RailMode::Expanded` ↔ `RailMode::Collapsed`), enabling smooth sidebar width transitions and animated active-indicator crossfades across all navigation destinations.
- Added `rust-i18n` bilingual (`zh-CN` / `en-US`) localization across the `verve-app` shell, all 5 feature views (`Overview`, `Proxies`, `Profiles`, `Activity`, `Settings`), and OS system tray menus (`TrayMenuLabels`), with live zero-restart language switching and canonical `locale` persistence in `settings.toml`.

## 0.0.2 - 2026-11-25

### UI & UX

- Implemented the `verve-ui-kit` Material 3 Expressive design system wrapper with light/dark/system theme tokens, `SectionCard`, `HealthIndicator`, `LatencyBadge`, `MetricTile`, `EmptyState`, and GPU Canvas `TrafficChart` / `MiniSparkline` components.
- Built the `verve-app` desktop composition root featuring `AppShell` (40px client-drawn `TitleBar`, adaptive `NavigationDrawer`/`NavigationRail`, sidebar telemetry pod, and error `Snackbar`), `UiStore` selective domain projections, `CommandDispatcher`, scoped `SideSheetHost` / `ConfirmDialogHost`, and RAII `UiTelemetryLease` streaming across the 5 vertical feature slices (`Overview`, `Proxies`, `Profiles`, `Activity`, `Settings`).

### System & Service

- Implemented `verve-sys` platform adapters for OS system proxy takeover with atomic crash-recovery markers, cross-platform system tray residency (`NativeTray` / `LinuxKsniTray`), single-instance locking with primary-window activation IPC, login auto-launch, and host power/network `OsEventBus` listeners.
- Implemented the minimal privileged `verve-service` IPC daemon (`verve-protocol` v1) with peer-credential checks, trusted binary path/SHA-256 allowlist validation, and anti-orphan kernel supervision, wired to `AppCoordinator` via `ProtocolServiceIpcClient`, `set_system_proxy`, `set_tun_enabled`, and `set_theme_mode`.

## 0.0.1 - 2026-11-25

### Core & Kernel

- Established the 12-crate Cargo workspace with compile-time unidirectional DAG enforcement and zero-GPUI headless core boundaries (`verve-core`, `verve-kernel`, `verve-kernel-mihomo`, `verve-config`, `verve-protocol`).
- Implemented dual-domain configuration persistence (`SyncableConfig` in `settings.toml`, `LocalMachineConfig` in `local.toml`), deterministic schema migration, atomic `tempfile -> sync_all -> rename` writes, and SQLite WAL metadata storage (`state.db`).
- Added the `ProxyKernel` abstraction, static `KernelSupervisor` (`DirectProcessSupervisor` with bounded stderr ring buffer and Windows Job Object kill-on-close), and the `MihomoKernel` adapter over Windows Named Pipes and Unix Domain Sockets with `mihomo -t` preflight diagnostics.
- Implemented the single-writer CQRS `AppCoordinator`, `CommandBus`, lock-free sliced `AppSnapshot` / `SnapshotStore` with per-domain revisions, and reference-counted `TelemetryHub` / RAII `TelemetryLease` streaming.

### Compiler & Overrides

- Implemented `CompilerPipeline` (`verve-compiler`) supporting immutable multi-stage profile compilation: per-profile and global YAML deep Merge (`prepend-*` / `append-*` list directives), `ScriptEngine` stage hooks, `QuickRulesStage`, and authoritative `RuntimeInjectionStage`.
- Added preflight-gated atomic activation (`active.yaml` with `last_known_good.yaml` backup and rollback on validation failure), verified end-to-end against a live Mihomo process.
