# Changelog

See [versioning and releases](docs/release.md) for the version policy and release process.

## Unreleased

### Added

- Jump to any main page from the Windows tray, with a marker for the active page and the same unsaved changes prompts as in the main window.

- Import an external Sub-Store subscription, collection or existing download link as a refreshable Mihomo profile.

- Choose high contrast on this device and restore the default theme, density, contrast and accent together.

- Check GitHub, YouTube, Netflix and ChatGPT endpoints over the system route or a proxy group’s current node, with per-host evidence and a timestamp.

- Highlight duplicate global hotkeys before saving and keep a shortcut on one action with a single click.

- Import a subscription from a local QR image after reviewing its origin, or show a remote subscription as a QR code after confirmation.

- Reduce temporary allocations during profile compilation and reuse outbound names when checking groups and rules.

- Inspect Windows UWP loopback permissions and the local proxy listener, then grant or revoke an exemption for a single app.

- Start from a subscription or local profile on Overview or in the command palette. First activation links back to Overview after activation succeeds.

- Speed up proxy search, latency sorting and repeated redraws in large proxy groups.

- Import local YAML Merge files and compatible JavaScript plugins into override drafts, or export the current draft to a new file.

- Select a machine-local external PAC URL on Windows and switch between PAC and fixed proxy with guard and crash recovery.

- Reduce memory and CPU use for active connection statistics and avoid redundant empty table updates.

- Check Mihomo compatibility with an isolated configuration and live controller requests before applying a custom binary.

- Open trusted remote panels from controller settings, stage exact CORS origins and copy connection details separately.

- Build named multi-hop routes from static nodes, reorder hops and select the routes in groups or rules without changing source nodes.

- Protect other Windows installations and proxy settings during upgrades, uninstall and crash recovery. Defer network recovery until wake.

- Edit nodes, groups, rules and both provider types in the raw profile workbench with reference checks and undo.

- Verify new connections after saving a quick rule, inspect the matched route, close the original connection or undo the edit.

- Import cached Nyanpasu v2 composition snapshots and preserve nested FlClash select groups and additional routing rules.

- Compare indexed domain and IP sets including MRS and resolve conflicts from the quick rule preview.
- Include local and cached HTTP rule sets in quick rule previews without downloading them.
- Detect conflicts, shadowing and partial overlap inside inline rule sets.
- Compare quick rules with committed base YAML and distinguish nested logical conflicts, shadowing and partial overlap.
- Preview quick rule priority, duplicates, conflicting policies and shadowing before adding a rule manually or from a connection.
- Edit notes directly on saved quick rules in Activity.
- Preserve quick rule IDs and notes across reordering, disabling and backup restore.

- Open Network check from Settings to run, cancel and retry system route diagnostics.
- Diagnose HTTP(S) targets through the system network route with per-stage timings in the core API.
- Inspect live selections and dialer chains in proxy group details.
- Run and cancel one-off tests in group details and review latency, node, origin and test time together.

- View local traffic history and control recording from the Activity connections dock.

- Check a custom HTTP(S) target through one proxy node without changing the default test URL.
- Record local hourly and daily traffic totals on request, with pause and clear controls.
- Preview and export hourly or daily traffic totals and recording gaps as CSV.
- Manage process and domain recording separately in Activity and browse observed traffic by hour or day.

- Manage the local backup schedule and open the latest recovery point from Settings.

- Schedule local encrypted backups on Windows with automatic retries and device-only credentials.

- Protect profile deletions and editor saves with verified recovery points when local backups are enabled.

- Group changes to settings, profiles and overrides into an earlier check when local backups are enabled.

- Bind profiles to Windows networks on this device, preserving manual selections on the current network.

- Choose or remove the current network’s profile from the Profiles dock.

- Compare cached profiles with their declarative import results, including group references and rule order.

- Start a first subscription import from Overview or Ctrl+3 with the URL field focused.

- Import eligible FlClash custom profiles with ordered rules and live source bindings after explicit selection.

- Search settings in English or Chinese with Ctrl+K and jump directly to a control using the keyboard.

- Bind all nodes from a cached profile to a group and follow additions and removals on refresh.
- Add inline proxy providers from cached profiles to selected groups with an optional alias.
- Select nodes from other cached profiles, edit aliases and preview destination groups from the profile card.
- Bind selected nodes from cached profiles to a base configuration, with preview and dependency checks before applying changes.

- Opt in to process and domain usage separately while recording on this device. Pausing resets both choices.

- Preview local and WebDAV backup changes before restoring. Verve checks archived profiles and rejects stale confirmations before replacing files.
- Scope quick rules to a profile or all profiles, pause individual rules and reorder them within each scope.
- Reuse named rule fragments across profiles with independent priority and activation. Preview changes across affected profiles before applying.
- Preview subscription updates from a remote profile’s menu and review changes to selections, nodes, groups, rules and DNS before applying.
- Restore previous subscription versions from local history. A successful restore pauses scheduled updates until the next successful manual refresh. Interrupted file replacements recover on startup.
- Inspect a proxy group’s active route, pin, latest node test, probe origin and connection switching policy from its header.
- Compare requested and observed System Proxy and TUN states in diagnostics, including service drift and recovery status.

### Changed

- Align desktop pages, alerts and toolbars, and keep filters, table headers and sheet actions usable in smaller windows.

- Reduce desktop worker threads on many-core machines, defer visual initialization on silent startup and skip unchanged tray menus.

- Manage reusable fragments and review affected profiles from the Rules toolbar.

- Select individual profiles for migration and review the corresponding FlClash source statuses before importing.
- Filtered and paused connection lists now disconnect only the confirmed rows. Connection details show reported rule-set provenance and can search for new connections to the same destination.
- Group FlClash composition sources by profile and show localized status labels in the import preview and report.
- Remote subscriptions now require device approval for additional listeners and tunnels. Review them in profile details. On upgrade, the active profile retains inbounds matching the last local runtime configuration. Other remote inbounds remain disabled until approved. Older versions load the unmodified source without checking this grant.

### Fixed

- Clear the previous-configuration warning when the kernel stops during a service or TUN transition.

- Stop startup recovery if damaged settings or database files cannot be preserved. SQLite lock and I/O errors no longer trigger a rebuild. Saving also protects newer settings installed after startup.

- Ask before discarding unsaved settings when leaving the page, including edits in other categories.

- Pause scheduled updates before replacing a subscription with new or changed unapproved listeners or tunnels.
- Reject static proxy dialer loops before replacing the active configuration.
- Read FlClash SQLite profiles and rules with text sort keys, restore hyphenated rule names and identify the source dependencies of custom profiles during import.
- Resume interrupted local safety snapshot restores on startup and protect the pending snapshot from rotation.
- Disconnecting a connection now preserves the hyphens in its Mihomo ID so the kernel closes the requested connection.
- Recheck the downloaded installer before stopping the kernel or changing the system proxy.
- Keep the displayed version and release notes paired with the installer during background update checks.
- Defer installation during service maintenance. If Mihomo fails to stop, Verve cancels installation and attempts to restore the running kernel and system proxy.

## 0.8.0 - 2026-12-21

### Core & Kernel

- Added typed `CoreError::DuplicateSubscription { profile_id, name }` for duplicate remote subscription URL imports in `verve-core`, enabling callers to surface structured duplicate feedback, highlight the existing profile, and offer a one-click refresh instead of a generic `InvalidInput` error.
- Unified GeoData updates (`KernelCommand::UpdateGeoData`) and scheduled checks onto `GeoDataDownloader` (keeping all `v1` schemas and `verve-protocol` v1 frozen):
  - Reused shared TUN-aware `DirectBypass` alongside `KernelProxy -> SystemProxy -> Direct` fallback and GitHub `meta-rules-dat` + jsDelivr dual-source retries, added `<1 KiB` `.sha256sum` incremental skip (avoiding redundant large database downloads when local SHA-256 already matches), respected custom `geox-url` entries (falling back to Mihomo `POST /configs/geo` only when a running custom URL fails), and enabled GeoData updates even while the kernel is stopped.
  - Added safe Windows `mmap` file-lock handling: locked databases stage to `<name>.pending` (`GeoDataState::PendingRestart`) and apply atomically via `apply_pending_geo_updates()` before the next kernel start/restart; background scheduled updates never auto-restart the kernel or interrupt active connections.
  - Added `SyncableConfig::geo_auto_update_interval_days` (default `7` days; options `Off`, `3`, `7`, `14`, `30`) persisted via `settings.toml` v1, with schedule state in `state.db` `kv_meta` (`geo:last_checked`, `geo:last_result`), staggered 3 s after `initial_bootstrap_settled`, and gated by `CoordinatorConfig::allow_online_geo_download` (`false` in headless defaults). **Note**: GeoData now checks for updates every 7 days by default (fetching only `<1 KiB` `.sha256sum` files unless databases changed); set **GeoData Auto-Update** to **Off** under Settings → Kernel to disable periodic checks.
- Added headless per-process and per-domain session traffic aggregation (`ConnectionAggregator`, `TrafficBucket`, `ConnectionStatsSnapshot` in `verve-core/src/connection_stats.rs`) inside `TelemetryHub` reusing the existing `TelemetryKind::Connections` lease with zero extra WebSocket connections: incrementally accumulates upload/download bytes across short-lived and active connections (case-insensitive Windows process folding, `sniff_host -> host -> destination_ip` domain priority), enforces hard bounds (`512` process / `1024` domain buckets with inactive-LRU eviction), publishes to `ActivitySlice::{connection_stats, connection_stats_rev}`, clears immediately when the last `Connections` lease drops, and adds `ActivityCommand::ResetConnectionStats`.
- Improved multi-client migration kernel parity across all supported Clash/Mihomo clients: added optional `ClientKernelPlan::tcp_concurrent` (preserving Verve's default `true` when absent) mapped from Clash Verge Rev, original Clash Verge, Clash Nyanpasu (v1/v2), Clash Party / Sparkle, FlClash, Clash for Windows, Clash Mi, and GUI.for.Clash and applied via `handle_set_tcp_concurrent`; added `normalize_delay_test` so known untouched source-client latency probe defaults (`gstatic`, `cp.cloudflare` HTTPS, `5000 ms`, etc.) preserve Verve's `http://cp.cloudflare.com/generate_204` / `10000 ms` defaults while custom probe URLs and timeouts still import cleanly; and verified Clash Party / Sparkle `autoCloseConnection` mapping while stopping `controlSniff` from being reported as ignored now that `sniffer_mode` is imported.
- Improved privileged service usability and TUN activation closure: persisted a bounded advisory `service:receipt` in `state.db` `kv_meta` (keeping all schemas at `v1`, never read or trusted by `verve-service`), added 5 typed `ServiceDriftReason` variants (`VersionMismatch`, `BinaryOutsideTrustedDirs`, `UnpinnedUserWritableBinary`, `KernelDigestChanged`, `OwnerSidMismatch`) on `RuntimeSlice` / `RuntimeFaultCode::ServiceNeedsRepair` for proactive drift diagnosis, triggered an immediate service re-probe after `handle_set_mihomo_binary_path`, extended `TunUnavailableReason` with `ServiceNotInstalled` and `ServiceNeedsRepair`, added `ServiceControlAction::InstallAndEnableTun` + `ServiceMaintenance::enable_tun_on_success` for atomic install/repair-and-enable-TUN with clean UAC-cancel rollback, and surfaced `RecoveryAction::SwitchToDirectMode` when a portable install launches on a host without `verve-service`.
- Completed remote subscription conditional caching, redirect name preservation, cold-boot gating, and sanitized fetch diagnostics: persisted `ETag` and `Last-Modified` validators in `state.db` `kv_meta` under `sub_http:<profile_id>` (keeping `state.db` locked at schema `v1`, invalidating on URL edits and profile deletion, and bypassing conditional headers when the local YAML file is missing), attached `If-None-Match` / `If-Modified-Since` so HTTP `304 Not Modified` preserves local YAML while refreshing usage/timestamps, fixed 302 redirect name inference to preserve valid `profile-title` / `content-disposition` across hops and fall back to the original subscription URL before the final CDN redirect URL, staggered initial due profile auto-updates 3 seconds after `initial_bootstrap_settled`, recorded in-memory sanitized `FetchDiagnostics` (`ProfilesSlice::last_fetch_diagnostics`, `ProfileRefreshFailure::diagnostics`, and `DiagnosticPreview` / `system-info.json`), and reported detected node counts with an `append_clash_flag_param` helper for V2Ray share-link responses.
- Added three-state domain sniffing (`SyncableConfig::sniffer_mode`: `auto` [default] / `on` / `off`, keeping `schema_version = 1` and mirroring `dns.sniffer_enabled` on save for downgrade compatibility) and first-class `find-process-mode` (`strict` [default] / `always` / `off`, protected in `ALWAYS_PROTECTED` and mapped during multi-client migration import):
  - Under the new `auto` default, `RuntimeInjectionStage` fills a safe default `sniffer` block (with `force-dns-mapping: true`, `parse-pure-ip: true`, HTTP/TLS/QUIC rules, and `DEFAULT_SNIFFER_SKIP_DOMAINS` exempting Mijia/Apple Push/Oray/Sunlogin) only when neither the subscription nor overrides define `sniffer`, leaving `sniffer.enable` unlocked for overrides. **Note**: enabling `force-dns-mapping: true` by default on profiles without a `sniffer` block may alter routing for IP-based rules; switch **Domain Sniffing** to **Off** in one click under Settings → Kernel to disable it.
  - Wired `KernelCommand::{SetSnifferMode, SetFindProcessMode}` (`ApplyPlan::Reload`) and imported `find-process-mode` and `sniffer` settings from Clash Verge Rev, Clash Party / Sparkle, FlClash, Clash for Windows, Clash Mi, and GUI.for.Clash.
- Upgraded `UpdateAllProviders` (`verve-core`) from serial execution to bounded concurrency (max 4), returning a structured `ProviderBatchUpdateReport` (`updated` + per-provider `failed` list) and publishing in-memory `ActivitySlice::rule_provider_updates` and `rule_provider_batch` progress; extended `ActivityCommand::ExportLogsText` with optional `{ min_level, query }` filters for WYSIWYG filtered and sanitized plain-text log export.
- Hardened in-app update download resilience and installer launch rollback: added a 30-second per-chunk idle timeout, multi-route fallback retries (kernel proxy → OS proxy → TUN-aware physical-interface `DirectBypass` / direct), and HTTP `Range` resume (`206 Partial Content` continues the existing `.part` file and incremental SHA-256 hasher; `200 OK` resets and restarts cleanly), extracted shared `DirectBypass` internals for reuse across subscriptions and the updater, automatically restored the proxy kernel and OS system proxy when `launch_installer` fails (for example when UAC elevation is cancelled), and recorded installation mode (`installed` / `portable`) and redacted updater diagnostics in `DiagnosticPreview` / `system-info.json`.
- Eliminated spurious Windows Defender Firewall prompts during TCP port prechecks (`precheck_mixed_port_available`, `precheck_mixed_port_ipv6_only`, `precheck_external_controller_available`), client-import port scanning (`handle_plan_client_import`), and integration tests: replaced `TcpListener::bind` (which calls `listen()` on `0.0.0.0` / `[::]`) with a bind-only `probe_tcp_port_bindable` helper using `socket2` (`SO_REUSEADDR` on Unix, `only_v6(true)` for IPv6, loopback overlap probing for wildcard targets, and passive `GetExtendedTcpTable` listener detection on Windows) so active listeners and Windows excluded port ranges are detected without entering the `LISTEN` state, and updated `client_import_verge` tests to bind loopback instead of `0.0.0.0`.
- Upgraded on-demand exit IP lookup (`ReqwestExitIpLookup`) from serial probing to staggered endpoint racing (1.2 s stagger, first success wins, 8 s total budget), added `ExitIpInfo::route` (`Proxy` / `PortOnly` / `Direct`) to distinguish port-only kernel probes when System Proxy and TUN are both off, and hoisted in-memory exit IP state onto `RuntimeSlice::exit_ip` (`ExitIpState { info, stale }`) with automatic stale invalidation on node selection, mode switch, System Proxy/TUN toggles, kernel lifecycle changes, and profile activation.
- Added structured four-state proxy latency tracking (`ProxyDelayState::{Untested, Measured, Timeout, Error}`), `delay_tested_at_unix_secs`, and read-only `dialer_proxy` metadata on `ProxyNode` (keeping `latest_delay_ms` backward-compatible and `state.db` at `v1`): Mihomo topology parsing now extracts `history[].time` and `dialer-proxy` / `dialerProxy`, `AppCoordinator` backfills `dialer-proxy` from compiled `active.yaml` (`proxies` and `proxy-providers.*.override`), guards delay cache overlays against overwriting newer probes using `StateStore::get_delay_cache_entries()`, and preserves in-memory `Timeout` / `Error` states while persisting only valid `Measured` delays.
- Hardened Windows cold-boot startup orchestration in `AppCoordinator::run_loop`: added a non-blocking `boot_service_retry` backoff window (up to 25 s) when `verve-service` is still starting (`StartPending` or `AutoStart` `Stopped` within 120 s of system uptime) while keeping `KernelTransitionState::Starting` instead of flashing a false red error, introduced a unified `initial_bootstrap_settled` gate (bootstrap settlement or 30 s safety cap) that staggers startup automatic update checks (with an extra 15 s delay under `--autostart`), and added a one-shot `OsEvent::NetworkChanged` bootstrap retry when an offline cold start fails.
- Wired per-profile `accept_invalid_certs` end-to-end through `ProfileCommand::UpdateProfileMeta` and `CommandBus::update_profile_meta` (persisting in `settings.toml` v1, clearing cached `fetch_route_memory` and stale in-flight refreshes when changed), exported `MIN_SUBSCRIPTION_TIMEOUT_SECS` / `MAX_SUBSCRIPTION_TIMEOUT_SECS` (`1..=300`) from `verve-config`, and mapped Clash Verge Rev's `option.danger_accept_invalid_certs` during client import with a localized `ClientImportNote::AcceptInvalidCertsEnabled` security reminder.
- Upgraded pinned `x86_64` bundled Mihomo sidecar binaries (`windows-x86_64`, `macos-x86_64`, `linux-x86_64`) in `scripts/mihomo-sidecar.json` from `amd64-compatible` (`GOAMD64=v1`) to `amd64-v2` (`v1.19.35`) with verified SHA-256 digests, enabling SSE4.2/POPCNT/AES-NI acceleration matching Clash Verge Rev.
- Added automated Connection Quality Self-Check evaluation (`ConnectionQualityCheck` / `ConnectionQualityCheckId` / `ConnectionQualitySeverity`) to `DiagnosticPreview` and `system-info.json` inside exported diagnostic bundles, inspecting dual TUN + System Proxy takeover, TUN stack/`strict-route`, `auto_close_connections`, `tcp_concurrent`, and heavy DNS `respect-rules` + `fallback` combinations.
- Aligned default latency probe settings with Clash Verge Rev (`DEFAULT_DELAY_TEST_URL = "http://cp.cloudflare.com/generate_204"` and `DEFAULT_DELAY_TEST_TIMEOUT_MS = 10_000`) and updated all-groups latency testing (`DelayScope::AllGroups`) to also invoke Mihomo's `GET /group/{group}/delay` on automatic groups (`URLTest`, `Fallback`, `Smart`) so automatic group selections refresh immediately on Test All.
- Added first-class Mihomo `tcp-concurrent` support (`SyncableConfig::tcp_concurrent`, defaulting to `true`, injected by `RuntimeInjectionStage`, and hot-patched via `PATCH /configs` without kernel reloads) and updated `auto_close_connections` default to `true` (matching Clash Verge Rev while preserving group-scoped connection closing).
- Added full support for Mihomo's `mips` TUN network stack (`verve-config`, `verve-compiler`, multi-client migration import, `verve-editor` completions, Overview badge, and Settings) and aligned safe defaults (`tun.stack = "mips"`, `tun.strict_route = false`, `auto_disable_sysproxy_on_tun = true`) to match Mihomo/Clash Verge Rev and prevent accidental TUN + System Proxy double-proxying.
- Preserved Mihomo's Fake-IP mappings across OS wake and network-change recovery (removing automatic `flush_fakeip_cache` on `WakeUp` / `NetworkChanged` while keeping manual flush intact), restricted OS-wide DNS resolver flushes to wake / TUN toggle / kernel stop, and added a 5-second cooldown for `network_changed` recovery bursts.

### System & Service

- Hardened Windows NSIS installer upgrades into a two-phase `.new` / `.old` transaction with full rollback and added `--no-start` to `verve-service --install`:
  - `verve-service --install --no-start` updates the staged service binary and OS service configuration without starting the service (preserving an existing non-disabled Windows start type such as `OnDemand` and rejecting `--no-start` on all non-install modes), keeping `verve-protocol` v1 and all security checks unchanged.
  - `packaging/windows/nsis/verve.nsi` stages every core binary and bundled GeoData database to `.new` before moving existing files to `.old` and swapping `.new` into place, cleaning `.old` files only after the entire file set commits; any mid-upgrade write or rename failure rolls back all `.old` files in reverse order, removes `.new` files, restarts a previously running `verve-service`, and relaunches the restored previous `verve-app.exe` via `LaunchVerveAsUser`; on success, registered non-disabled services are upgraded via `--install --trusted-dir "$INSTDIR"` (previously running) or `--install --no-start --trusted-dir "$INSTDIR"` (previously stopped) so stale service binaries are never left behind and stopped/disabled services are never force-started.
- Unified the Windows protected install directory whitelist (`%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramW6432%`, `%ProgramData%\Verve`) between `verve-service` (`is_unprivileged_user_writable_path`) and `verve-core` (`is_non_user_writable_install_dir`), tightening `verve-service` from a path blacklist to the exact whitelist inverse so custom drives (e.g. `D:\Apps\Verve`) and portable directories consistently require `--allow-sha256` pinning on both sides without false repair alarms.
- Upgraded the system tray menu across Windows, macOS, and Linux (`ksni`) to support multiple visible `Select` proxy groups with adaptive quotas (`MAX_TRAY_GROUPS = 16`, `<= 400` total dynamic items, active node never truncated, and accurate `omitted_nodes` / `omitted_groups` / `omitted_profiles` indicators): Rule mode keeps a single top-level submenu for 1 group and nests 2+ groups under a single **Proxy Nodes** submenu, Global mode keeps a single-hop `GLOBAL` submenu, Direct mode hides outbound groups, and **Copy Terminal Proxy Command** and **Restart Kernel** are promoted to the top level above **More**.
- Improved system tray click reliability and responsiveness: suppressed delay-only tray menu rebuilds while batch delay testing is active (flushing once on completion, or with a 1.5 s trailing-edge throttle otherwise), raised `RETAINED_MENU_GENERATIONS` from `4` to `16` so clicks on open menus are never dropped during background updates, coalesced same-frame Win32 `WM_APP_UPDATE` state and dynamic menu updates into a single menu rebuild (`apply_batch`), added a 350 ms left-click double-click debounce (clamped to `<= 400 ms` via Windows `GetDoubleClickTime`), added explicit `TrayAction::HideWindow` for the **Hide Verve** menu item, and updated `TrayAction::ToggleWindow` to activate occluded windows instead of hiding them.
- Improved Windows login auto-launch and tray cold-boot resilience: kept unprivileged `HKCU\...\Run` + `StartupApproved\Run` (never elevated Task Scheduler tasks), appended `--autostart` to registered auto-launch commands, checked executable/argument drift during startup reconciliation, respected `AutoLaunchBackend::is_disabled_by_os()` in `handle_set_silent_start` so toggling silent start never overwrites Task Manager disables, declared an `nsi` (Network Store Interface) dependency for `verve-service` in SCM, added 5 bounded transient retries (~5.75 s) to Windows `NativeTray` creation while Explorer initializes, and added an anti-ghost-process fallback (`TrayBackend::is_native()`) that opens the main window if `silent_start` falls back to `HeadlessTrayBackend`.
- Expanded default OS system proxy bypass lists across Windows, macOS, and Linux to include `100.64.0.0/10` (CGNAT/Tailscale), `169.254.0.0/16` (link-local), and common LAN suffixes (`*.lan`, `*.internal`, `*.home.arpa`, `*.localdomain`) without adding wildcard IPv6 (`[fe80::*]`), introduced a two-tier Windows WinINET `ProxyOverride` budget (249-unit core defaults → user custom entries → 604-unit extended `100.64.0.0/10` defaults yielding as a whole when space is tight → reserved `<local>`, totaling 853/2000 UTF-16 code units by default so long custom lists are never truncated by defaults), and fixed `dropped_custom_bypass` ignoring `use_default_bypass` so combined bypass overflows are accurately surfaced in `RuntimeSlice::sysproxy_bypass_dropped`.
- Aligned global hotkey key tables across `verve-config`, `verve-sys`, and `verve-app`'s interactive recorder to support `F1`–`F24` and `Plus` (including trailing `Ctrl++` syntax), and added `HotkeyConflictWarning::InAppShortcut` to flag collisions with Verve's in-app shortcuts (`Ctrl+1`..`Ctrl+5`, `Ctrl+B`, `Ctrl+K`, `Ctrl+F`).
- Hardened Windows System Proxy Guard drift detection: enumerated only active RAS/VPN connections via `RasEnumConnectionsW` (while still restoring any previously captured disconnected RAS entries on disable), logged the exact drifted field in `SystemProxyState::drift_reason`, and skipped guard checks whenever system proxy intent is off.
- Prevented false Windows `OsEvent::NetworkChanged` storms that dropped active connections: filtered loopback, virtual tunnel, and auxiliary virtual adapters (Hyper-V, WSL, Docker, VMware, VirtualBox, Bluetooth, Teredo/ISATAP) in `NotifyIpInterfaceChange` and gated emission after the 800 ms debounce on actual primary physical outbound route changes (adapter LUID, IPv4/gateway, and IPv6 `/64` prefix/gateway).

### Compiler & Overrides

- Fixed three authority-protection drifts in `verve-compiler/src/authority.rs` so ignored-change checks match `RuntimeInjectionStage`: curated DNS Form mode now protects only the curated `dns.*` keys actually overwritten and the specific `hosts.<key>` entries configured in `dns.hosts` (eliminating false positives on deep-merged `dns.prefer-h3`, `dns.cache-algorithm`, and unrelated `hosts.*` entries), raw DNS YAML mode protects `hosts.*` only when the raw YAML defines `hosts:`, and missing protections for non-loopback `bind-address` (when `allow-lan: false`) and non-`redir-host` `dns.enhanced-mode` (when TUN is enabled without DNS override) are now reported.
- Added structured `AuthorityOwner`, `IgnoredFieldChange` (with best-effort YAML/JS 1-based line lookup and redacted effective values), and `KeyChange::{authority_impact, ignored_paths}` (`AuthorityImpact::{None, Partial, Full}`) across `verve-compiler` and `verve-core` (`CompileReport`, `StageTrial`, `OverrideCompileReport`, `ProfilesSlice::ignored_changes`) while retaining `StageLog::warning` compatibility.
- Surfaced app-controlled override conflicts directly in the Override Workbench and `verve-editor`: annotated always-app-controlled completion entries with `[app-controlled]` and added static completions for passthrough Mihomo keys (`global-client-fingerprint`, `keep-alive-idle`, `keep-alive-interval`, `disable-keep-alive` alongside `geodata-mode`), projected ignored changes as non-blocking inline `Warning` squigglies and clickable Diagnostics rows on Save / Validate / Test run, showed **App-controlled** / **Partially controlled** badges with owner/effective-value tooltips in the Test run diff list, and surfaced a counted toast when saved overrides touch app-controlled fields.
- Eliminated JS-side full-tree deep copying during QuickJS script serialization (replacing `sanitizeTree` with direct `JSON.stringify` plus a Rust-side single-pass lone UTF-16 surrogate escape sanitizer) and raised `SandboxLimits::default().memory_limit_bytes` from `32 MiB` to `64 MiB`, preventing OOM failures on large 20,000+ rule subscriptions; also improved script compatibility with `module.exports` / `exports.main` entry points (with a migration hint for legacy Clash for Windows `module.exports.parse`), `console.{dir,table,assert,group,groupCollapsed,groupEnd,time,timeEnd}`, monotonic `performance.now()`, `URL.canParse`, strict UTF-8 continuation-byte validation in `TextDecoder.prototype.decode`, and clearer `ReferenceError` diagnostics for unavailable sandbox APIs (`fetch`, `require`, `setTimeout`, `XMLHttpRequest`) while preserving `typeof fetch === 'undefined'`.
- Normalized legacy scalar string `alpn` fields on `type: hysteria` proxies into single-element arrays (`[alpn]`) during `NormalizeStage` with a warning `StageLog`, preventing subscription preflight failures on older Hysteria configs.
- Upgraded TUN DNS fallback and curated DNS overrides for lower resolution latency and safer profile compatibility:
  - Switched fallback nameservers to IP-based DoT (`tls://223.5.5.5:853`) + `https://doh.pub/dns-query` and bootstrap `default-nameserver` to `["system", "223.5.5.5", "119.29.29.29"]`, and populated `use-hosts: true`, `use-system-hosts: true`, and `ipv6-timeout: 100` (when IPv6 is enabled) if absent.
  - Added explicit `DnsConfig::respect_rules` (default `false`), changed default curated `fallback` to empty (avoiding forced proxy-RTT lookups unless opted in), and changed curated form mode in `RuntimeInjectionStage::apply_dns_override` from full replacement to deep merging into the profile's existing `dns` mapping so provider-supplied `prefer-h3`, `cache-algorithm`, `proxy-server-nameserver`, `proxy-server-nameserver-policy`, and `nameserver-policy` entries are preserved.

### Sync & Backup

- Added automatic local safety snapshots (`backups/pre-restore-*`), unified retention (`KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND = 5` per kind), and one-click Undo Restore (keeping all persistence schemas and `ARCHIVE_FORMAT_VERSION` at `1`):
  - Both local encrypted archive restores (`MaintenanceCommand::RestoreLocalBackup`) and remote WebDAV restores (`MaintenanceCommand::WebDavRestoreSnapshot`) now decrypt and validate the incoming archive first, then automatically capture a plain-directory safety snapshot (`backups/pre-restore-<unix>[-<n>]/`) before mutating disk and project it onto `RuntimeSlice::latest_undo_restore_snapshot` (hydrated from `backups/` at startup). Wrong passphrases or invalid archives never create stray snapshots.
  - Unified automatic safety snapshot retention across `pre-restore-*` and multi-client migration `import-*` snapshots in `verve-sync/src/safety_snapshot.rs`, keeping the 5 newest snapshots per category while strictly preserving manual `.verve-backup` files and user directories in `backups/`.
  - Added `MaintenanceCommand::{ListLocalSafetySnapshots, RestoreLocalSafetySnapshot}` backed by `restore_plain_snapshot_dir` (reusing transactional `apply_restore_files_and_commit` without generating recursive `pre-restore-*` snapshots, then re-applying config/kernel/system-proxy state and clearing `latest_undo_restore_snapshot`).
- Fixed redundant WebDAV uploads on every startup and added scheduled sync fingerprinting, failure backoff, automatic snapshot retention, and HTTP `507` classification (keeping all persistence schemas and `ARCHIVE_FORMAT_VERSION` at `1`):
  - Persisted WebDAV sync schedule state and local syncable-domain SHA-256 fingerprint in `state.db` `kv_meta` (`webdav:last_sync`, `webdav:fingerprint`, never uploaded to the remote server); scheduled auto-sync skips uploading when unchanged and only refreshes the check timestamp, while manual backups always upload.
  - Replaced silent full-interval failure waits with bounded exponential backoff (`min(interval, 5min * 2^(n-1))`) and projected in-memory sync status (`RuntimeSlice::webdav_sync_status`) to the WebDAV row and configuration `SideSheet`.
  - Appended a `-auto` suffix to automatic WebDAV snapshot IDs (`verve-backup-<ts>-<hash>-auto`) and added best-effort retention pruning (`KEEP_AUTO_SNAPSHOTS = 10`) that only prunes excess `-auto` snapshots and never deletes manual backups.
  - Added explicit `SyncError::InsufficientStorage` (HTTP `507`) in `verve-sync` and localized WebDAV error categories (storage full, auth/permission, timeout, TLS) in `verve-app`, plus an `Auto` pill badge for `-auto` snapshots in the WebDAV Snapshot History `SideSheet`.

### UI & UX

- Persisted the preferred terminal proxy shell in `local.toml` (`terminal_shell`, keeping `schema_version = 1`) via `SettingsCommand::SetTerminalShell` so Overview, Titlebar menu, Command Palette, and System Tray all share the same shell preference; updated all 6 shell command formats (`PowerShell`, `Bash`, `Zsh`, `Fish`, `Nushell`, `CMD`) to export `no_proxy=localhost,127.0.0.1,::1`; and polished the Overview inline outbound quick-switch panel to pin the active node first without duplication when a group has more than 24 nodes and the selected node lies past index 24, plus added a bottom one-click **Test Group** action button.
- Streamlined end-to-end profile import flows (`verve://` / `clash://` deep links, URL bar, local sheets, and drag-and-drop): added optional in-memory `ToastAction::{ActivateProfile, RefreshProfile}` snackbar actions, automatic navigation to **Profiles** with temporary card highlighting via `ShellHandle::navigate_to_profile`, host-redacted import success toasts with one-click **Activate** (auto-activating immediately when no profile is active yet), informational duplicate-subscription toasts with one-click **Update** and existing-card focus, and drag-and-drop `.yaml`/`.yml` import onto the Profiles page opening `NewLocalProfileSheet` in `ImportFile` mode with the path pre-filled.
- Added a **Local Safety Snapshots** row to Settings → Maintenance with a one-click **Undo Restore** action (also surfaced inline inside the Local Backup and WebDAV Snapshot History `SideSheet`s whenever a `pre-restore-*` snapshot is ready) and a scoped `480px` **Local Safety Snapshots** `SideSheet` for browsing and restoring automatic `pre-restore-*` and `import-*` safety snapshots.
- Added a single-row **GeoData Auto-Update** `ChoiceTile` (`Off` / `Every 3 days` / `Every 7 days` / `Every 14 days` / `Every 30 days`) to Settings → Kernel, enabled the **Update GeoData** button even when the kernel is stopped (linked to the top-bar progress indicator), and added an inline **Restart to Apply** banner when Windows file locks defer GeoData replacement to `.pending`.
- Added **By Process** and **By Domain** aggregated traffic views inside Activity → Connections (4-mode toggle: Active / Processes / Domains / Closed, zero extra navigation items or telemetry leases) with 48px virtualized rows, `3px` proportional share bars, responsive `<960px` column hiding, sortable columns, `Ctrl+F` search, click/icon drill-down into matching connections, one-click `QuickRuleSheet::from_candidates` rule creation, and dock Pause/Resume + Reset Statistics.
- Wired a one-click TUN confirmation flow in Overview and Command Palette (opening a concise `ConfirmDialog` when enabling TUN returns `ServiceNotInstalled` or `ServiceNeedsRepair` to install/repair `verve-service` and enable TUN in one flow), displayed precise localized guidance for all 5 `ServiceDriftReason` variants in Settings → Network and the top runtime alert banner, and wired the one-click **Switch to Direct Mode** recovery action for portable installs running without `verve-service`.
- Enhanced Profiles subscription diagnostics and feedback: added a compact read-only **Last Fetch** route/duration/`304` row with a hover fallback-chain tooltip in the Profile Details `SideSheet`, displayed a distinct "already up to date (304)" toast when manual refresh hits HTTP `304 Not Modified`, and offered a one-shot **Retry with `&flag=clash`** button inline under the URL import bar when an import fails with a share-link response and the original URL lacks `flag=`/`target=`.
- Moved **Domain Sniffing** out of the collapsed DNS Override card into Settings → Kernel as a single-row three-state `ChoiceTile` (`Auto` / `On` / `Off`), alongside a new **Process Matching** (`Strict` / `Always` / `Off`) `ChoiceTile`.
- Polished Activity Rules and Logs tabs: added shared `format_relative_time` and RFC3339 parsing in `verve-ui-kit` to display relative Rule Provider update times with full timestamp tooltips, added a **Locate Rule Provider** button on `RULE-SET` rows to open and highlight the target provider, surfaced live `completed/total` batch progress, per-provider failure pills, and summary toasts in `RuleProvidersSheet`, upgraded Logs severity filtering to `>=` threshold matching while disabling levels below the kernel's configured `log_level`, added automatic scroll-away soft-pause with a clickable **"N new logs"** return-to-top pill, wired WYSIWYG filtered log export, and preserved Rules/Logs filter state across route navigation via feature-local pure-data GPUI globals without retaining telemetry leases.
- Improved the in-app Update Dialog with localized categorized error banners (network, checksum, disk, UAC cancelled, unsupported asset) plus a collapsed-by-default technical details disclosure, and live download speed and estimated remaining time (ETA) readouts during installer downloads.
- Improved Overview Exit IP UX and top-bar controls: shared `RuntimeSlice::exit_ip` persists across page navigation with a single 1.5 s debounced stale re-probe only while Overview is mounted, visible, and already has a prior result; clicking a populated Exit IP chip copies the full IP (with a toast) while a trailing refresh icon triggers a fresh probe; lookup failures stay inline without duplicate error toasts; long IPv6 addresses use middle ellipsis with explicit IPv4/IPv6 labels in the rich tooltip; and added **Check Exit IP** to the top-bar Kernel `SplitButton` menu.
- Surfaced startup and config-restore global hotkey registration failures in-memory via `SettingsSlice::hotkey_registration_errors` (no schema version bump): Settings → General now renders per-action error pills directly on failing hotkey rows, displays in-app shortcut conflict warning pills alongside Windows-reserved and IME conflict warnings, and triggers a one-time startup toast on first window open when any global hotkey failed to register.
- Enhanced the Proxies page with four-state `LatencyBadge` rendering (`Untested` / `Measured` / `Timeout` / `Error`) plus render-time staleness dimming (`> 30m`, `0fps` idle) and relative-time tooltips, read-only `dialer-proxy` relay pills on node cards, scoped `Ctrl/Cmd+F` search focus, and a compact filter chip strip (`Reachable`, `UDP`, dynamic Top 6 protocols, and match-count pill) that narrows the top group strip to matching groups and preserves active filters on group chip jumps while locking layout order during active delay batches.
- Added an **Ignore TLS Certificate Verification** switch (off by default, with a warning tooltip) inside the collapsible Advanced section of the Profile Metadata `SideSheet`, and displayed a warning pill in the Profile Details `SideSheet` whenever a remote profile has TLS certificate verification disabled.
- Added a **Connection Quality Self-Check** section inside Settings → Maintenance → Sanitized Diagnostic Preview showing pass/attention status pills and actionable hints for each connection tuning check.
- Added a **Reset to Default** action beside Apply in the Settings → Kernel latency probe form to restore the default test URL (`http://cp.cloudflare.com/generate_204`) and timeout (`10000` ms) in one click, and updated latency placeholders accordingly.
- Added a **Respect Routing Rules (`respect-rules`)** switch to the Settings → Kernel curated DNS override form, updated DNS placeholders to the new low-latency defaults, and added an informational banner when the active profile defines provider DNS policies while DNS override is enabled.
- Added a **TCP Concurrent** (`tcp-concurrent`) toggle to Settings → Kernel behavior card.
- Added `Mips` to the Settings → Network TUN stack selector (`Mips` / `Mixed` / `System` / `gVisor`), updated the MTU placeholder to `1500`, and added a warning banner with a one-click **Disable System Proxy** action in TUN settings whenever both TUN and System Proxy are active simultaneously.

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.7.0...v0.8.0

## 0.7.0 - 2026-12-15

### Core & Kernel

- Fixed direct subscription refreshes and direct WebDAV requests being hijacked by an active TUN default route / Fake-IP DNS (causing origin panels that reject proxy exit IPs to close the connection): added `verve_sys::discover_physical_outbound_addrs()` (Windows `GetAdaptersAddresses` gateway-bearing non-TUN adapter selection), bound direct outbound sockets to the physical interface's source IP with IPv4/IPv6 dual-stack fallback while resolving real non-Fake-IP addresses through Mihomo's `/dns/query` (skipping loopback hosts), invalidated cached `fetch_route_memory` entries when editing a profile's URL or fetch settings, replaced the boot-time frozen GeoData OS-proxy client with a fresh per-batch client, fell back on `HTTP 407 Proxy Authentication Required` in `verve-core/src/http.rs`, and surfaced full URL-sanitized `Error::source()` chains across subscription, updater, GeoData, exit-IP, and WebDAV requests.
- Introduced a structured `RuntimeFault` / `RuntimeFaultCode` / `RecoveryAction` projection (`RuntimeSlice::active_fault`, `RuntimeSlice::is_cleanly_stopped`), moved `ServiceErrorKind` into `verve-kernel` via `KernelError::ServiceIpc` (eliminating string-parsing round-trips for real service IPC errors), split `CoreError::{PortInUse, ServiceUnavailable}` out of `InvalidInput`, prevented automatic crash-recovery retries on permanent port/service errors, and added localized error/fault formatting for the new structured variants.
- Isolated runtime faults into orthogonal `kernel_fault`, `tun_fault`, and `sysproxy_fault` slots so unrelated toggles or profile activations no longer clobber each other; cleared stale faults on clean kernel stops; guarded async service status probes with a monotonic epoch (`service_probe_epoch`); returned `CoreError::ServiceUnavailable` when post-install readiness polling still sees an unavailable or incompatible service; shared `CLIENT_STOP_EXIT_REASON` + typed `KernelExitKind` across `verve-protocol`, `verve-service`, and `verve-core`; routed main window geometry persistence through `SettingsCommand::SetWindowGeometry` (removing direct `ConfigManager` disk writes from `verve-app`); eliminated intent-as-truth TUN leaks across profile activation, config restore (also restarting the kernel when `external_controller` changes), and failed TUN probes; unified active override saves onto `apply_committed_and_refresh_active`; and replaced raw `cfg!(windows)` TUN elevation checks with `PlatformCapabilities::requires_elevated_direct_tun()`.
- Published authoritative backend transition/busy states on `RuntimeSlice` (`kernel_transition`, `service_busy`, `tun_verifying`, `webdav_backing_up`), added single-flight guards for profile refreshes, service install/uninstall, WebDAV backups, and update checks (preserving `Downloading`/`ReadyToInstall` stages), coalesced queued deferred starts behind first-start GeoData downloads, cancelled obsolete latency probe tasks immediately on `DelayTests::discard_all()`, guarded `TelemetryHub` snapshot publication against cancelled leases, offloaded blocking provider/GeoData/WebDAV/route-probe I/O off the coordinator loop, extracted a shared outbound HTTP client (`verve-core/src/http.rs`) across updater/geo/exit-IP, bounded `CoordinatorHandle::shutdown` with a 5s deadline, and deferred `service_mode_enabled = false` in `ServiceControlAction::Uninstall` until OS uninstallation succeeds.
- Automatically start the proxy kernel and clear stale startup errors after a successful privileged service install/repair when Service Mode is enabled with an active profile and startup had been blocked by an unavailable or broken service.
- Fixed a startup race where the background `verve-service` metadata probe could overwrite a freshly started kernel's `service_status` PID and re-inject a stale `service_last_exit_reason` (such as `stopped by client request`), cleared `service_last_exit_reason` whenever the kernel enters a healthy running state, logged failed manual start/restart attempts, and reset live throughput/memory readouts to zero when the kernel stops.
- Hardened secret handling and backup sync safety: redacted credentials and secrets in `Debug` output for `WebDavConfig`, `ExternalControllerConfig`, `WebDavEndpoint`, `WebDavBackend`, `MihomoKernelConfig`, and `MihomoKernel`; scrubbed embedded URL credentials and query parameters from WebDAV errors; capped WebDAV `PROPFIND` (8 MiB) and archive download (64 MiB) responses; and guarded `restore_encrypted_archive` against overwriting read-only syncable configs while rolling back `profiles/` and `overrides/` on mid-restore failures.
- Expanded diagnostic log sanitization to redact `Basic` authorization headers alongside `Bearer` tokens and URL credentials, and included a sanitized tail of `verve-service.log` in diagnostic previews and exported diagnostic `.zip` bundles when available.
- Hardened kernel lifecycle, wake/network recovery, subscriptions, and diagnostics across edge cases:
  - Added `ProxyGroupKind::Smart` and `LogLevel::Silent` support, nullable Mihomo Go JSON deserialization, group-level delay testing (`GET /group/{group}/delay`) with a global concurrency cap (12), cycle-safe recursive delay target resolution, built-in node delay skipping, `SelectProxy` pinning for `URLTest`/`Fallback`/`Smart`, group-scoped `auto_close_connections`, and `telemetry.rs` sleep-jump throughput guards.
  - Hardened kernel start/reload & power recovery: bounded topology readiness wait after control-plane startup, Service Mode `active.yaml` re-staging on `PATCH /configs` / mode switch, IPv6 and `allow_lan`/`external_controller` port prechecks, GeoData checks while running (plus direct/proxy download fallback), Modern Standby / suspend-resume debounce with stale connection cleanup, DNS/Fake-IP cache flush, non-tamper proxy reconciliation, bounded TUN wake recovery, and proactive `service_needs_repair` detection when `verve-service` policy drifts.
  - Hardened HTTP subscriptions, updater, and client migration: enabled `rustls-tls-native-roots`, `gzip`/`brotli`/`deflate`, and `system-proxy` (with explicit `.no_proxy()` on all direct paths), per-profile `accept_invalid_certs`, redirect metadata header preservation, Base64-wrapped Clash YAML and non-UTF-8 (UTF-16/Latin-1/GBK) decoding, HTTP `304`, RFC 2047/`%XX` `profile-title`, `mihomo://`/`clashmeta://`/`verve://` deep links, bounded-concurrency `RefreshAllProfiles`, graceful kernel stop + sysproxy restore before NSIS update launch, and improved FlClash/CVR/Clash Party/CFW migration edge cases.
  - Added automatic SQLite `state.db` corruption detection and `.broken-<ts>` quarantine recovery on startup, transparent Windows DPAPI protection (`dpapi:`) for `local.toml` WebDAV password and backup passphrase, expanded log/URL/JSON secret sanitization, and guaranteed inclusion of the latest `crash-*.log` in exported diagnostic bundles.

### Compiler & Overrides

- Hardened YAML compilation, QuickJS sandboxing, and normalization: tolerated duplicate YAML keys (last-wins) with expansion/depth budgets, added pure-JS polyfills (`atob`/`btoa`, `URL`/`URLSearchParams`, `TextEncoder`/`TextDecoder`, `structuredClone`) and bounded script console logs, inserted `append-rules` before trailing `MATCH`/`FINAL`, auto-protected `skip-auth-prefixes` for loopback and stripped unused `external-controller-*` fields, added `dns.sniffer_enabled` and `tun.{exclude_interface,include_interface,auto_detect_interface}` injection, guarded `fake-ip-filter-mode: whitelist`, and added multi-hop `proxy-groups` cycle breaking plus `RULE-SET`/`dialer-proxy`/`sub-rules` cleanup.

### Sync & Backup

- Hardened WebDAV & encrypted archive sync: switched WebDAV `PROPFIND` parsing to namespace-aware XML (`DAV:`, 2xx `propstat`, entity/CDATA decoding), preserved URL query strings, added `423`/`429`/`503` retry and orphan `.verve-backup` cleanup, added `WebDavConfig::use_proxy` routing and single-flight restore with post-restore kernel/CORS/profile reconciliation, and added ZIP duplicate-entry rejection, 64 MiB restore file cap, and full rollback on prune failure.

### System & Service

- Added runtime size-based log rotation (`verve-service.log` → `verve-service.log.1`) and an early panic hook to `verve-service` so long-running daemon logs stay bounded and unexpected service panics leave diagnostics on disk.
- Hardened OS integration, privileged service, and Windows NSIS installer:
  - Added Windows Modern Standby (`RegisterSuspendResumeNotification`), trailing-edge network debounce with Wintun self-churn filtering, non-blocking `WM_QUERYENDSESSION`/`WM_ENDSESSION` shutdown handoff, WinINET `ProxyOverride` 2000-UTF-16-char truncation with per-connection RAS/VPN snapshot/restore, Windows `StartupApproved\Run` reconciliation (respecting Task Manager disables) and dev/release auto-launch separation, extended hotkey keys + conflict detection, hardened Same-User Medium-IL activation IPC, dynamic tray submenu caps + `TaskbarCreated` re-apply + macOS template icons, and Linux KDE Plasma 5/6 + GNOME PAC system proxy support.
  - Hardened `verve-service` runtime staging (extensionless provider/ruleset files, mtime preservation, stale user-asset pruning, AV retry backoff), Windows `CTRL_BREAK_EVENT` graceful kernel stop + PID start-time verification, Unix root control-socket ownership handoff + staged install config preservation, and scoped NSIS `mihomo.exe` termination and protocol-handler cleanup.

### UI & UX

- Upgraded `gpui-material` to `0.7.0`, `gpui-base` to `1.0.0`, and migrated from `gpui-pre` snapshots to the official standalone `gpui 0.3.0` (`gpui_platform 0.3.0`, `gpui_sum_tree 0.3.0`):
  - Removed Verve's temporary `ModeButtonGroup` elevation-flattening and foreground-crossfade workaround now that `gpui-material 0.7.0` natively guards drop shadows on transparent containers, suppresses unset segment/overflow elevations and mid-flight stationary hover state layers, aligns active feedback geometry to the sliding capsule, and smoothly crossfades segment foreground ink.
  - Migrated `TrayController`, `WindowOpener`, and UI test harnesses onto `gpui::AnyWindowHandle` (dropping `gpui_base::Root` from tray/window-handle signatures), updated `project_base_theme` imports to `gpui_material::foundation`, and mounted an interactive `gpui_material::Scrollbar` on `verve-editor`'s completion popup.
- Hardened desktop UI across all views: display-bounds window clamping and geometry persistence on tray hide/quit, panic-hook best-effort system proxy cleanup, deferred `crash-notice.ack` until rendered/dismissed, Windows fatal startup `MessageBoxW`, cycle-safe proxy group leaf resolution + `Smart` badge + `GLOBAL -> DIRECT`/`REJECT` banners + hidden-groups toggle + paginated providers, unsaved-change confirmation across all 5 navigation/close paths + zero-clone editor dirty tracking + debounced large-document search + external disk edit reload, IPv6 `IP-CIDR6`/`PROCESS-PATH`/auto-`no-resolve` quick rules + multi-term AND connection search, and Settings controls for `LogLevel::Silent`, DNS sniffer, TUN include/exclude interfaces, WebDAV proxy routing, and hotkey conflict warnings.
- Unified shell alert banners, title-bar/Overview health indicators, tray error states, and Overview stopped-kernel gating onto the structured `RuntimeSlice::active_fault` / `is_cleanly_stopped` projections and authoritative backend busy states (`kernel_transition`, `service_busy`, `tun_verifying`, `webdav_backing_up`); added structural fault-based banner dismissal, `Role::Status` semantics on the Overview stopped-kernel banner, warning logs on failed async coordinator calls, and shared `verve-config` validation bounds (`MIN_TUN_MTU`, guard interval, delay timeout) across Settings inputs.
- Localized `verve-editor` YAML/JavaScript completion descriptions for Chinese locales, refreshed all Settings input placeholders live on locale changes, decoupled `shell` from `features::overview` by moving `terminal_proxy` to `bridge`, shared `ShellHandle::confirm_discard_unsaved_sheet_with` across unsaved-sheet guards, and fixed Maintenance's dirty-bar saving indicator (`webdav_saving`) so WebDAV backup uploads no longer lock the form save state.
- Surfaced actionable service-recovery messaging and a one-click **Repair Service** action in the top runtime alert banner when Service Mode is enabled and `verve-service` is unreachable (`os error 2`), instead of displaying raw OS I/O errors with a futile **Restart Kernel** button; added in-flight loading and toast feedback to top-bar kernel split-button start/stop/restart actions.
- Added a clear **Proxy kernel is stopped** banner with a direct **Start Kernel** button on Overview when an active profile is cleanly stopped, disabled the Overview TUN switch with a localized tooltip while the kernel is stopped (matching System Proxy), suppressed benign `stopped by client request` warning banners in Settings, and added a dismiss button to the **Last Kernel Exit Reason** warning banner in both Kernel and Network settings.

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.6.1...v0.7.0

## 0.6.1 - 2026-12-14

### System & Service

- Hardened Windows NSIS installer upgrades (`packaging/windows/nsis/verve.nsi`):
  - Read the existing 64-bit `HKLM\Software\Verve\InstallDir` inside `.onInit` after `SetRegView 64` (unless `/D=` is explicitly passed), fixing a 32-bit `InstallDirRegKey` (`WOW6432Node`) mismatch that caused custom-directory upgrades (such as `D:\Program Files\Verve`) to fall back to `C:\Program Files\Verve`.
  - Replaced direct in-place overwrites of `verve-app.exe`, `verve-service.exe`, and `mihomo.exe` with atomic `.new`/`.old` extraction and rollback, waited up to 4 seconds for `verve-app.exe` to complete graceful shutdown before falling back to `taskkill /F` (without `/T`) + loopback system proxy cleanup, restored a previously running `verve-service` on write failure, surfaced an error dialog for failed in-app `/S /VERVE_LAUNCH=1` updates instead of leaving a truncated 0-byte executable, and removed stale `HKCU\...\Run\Verve` auto-launch entries on uninstall.
- Fixed Windows `verve-service --install` during installer-driven upgrades: when neither `--owner` nor the existing SCM command line specifies an owner, `install_windows_service` now falls back to the UAC-elevated installing user's SID (excluding `LocalSystem` / `BUILTIN\Administrators`) so non-elevated `verve-app.exe` is not locked out with `Access is denied (os error 5)`; installer upgrades also preserve existing external custom `--trusted-dir` entries and automatically refresh `--allow-sha256` against the newly extracted sibling `mihomo.exe` for user-writable or previously pinned installs.
- Re-synchronized the OS login auto-launch target path on startup when `local.auto_launch` is enabled so reinstalling Verve to a different directory (e.g., `C:\Program Files\Verve` → `D:\Program Files\Verve`) never leaves a stale startup path.
- Classified `PermissionDenied` (`os error 5`) I/O errors on the `verve-service` IPC pipe as `ServiceErrorKind::Unauthorized` (`service_needs_repair = true`), surfacing localized repair guidance and a one-click **Repair Service** action in the top alert banner and **Settings → Network & Takeover**.

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.6.0...v0.6.1

## 0.6.0 - 2026-12-13

### Core & Kernel

- Updated bundled Mihomo kernel from `v1.19.34` to `v1.19.35`.
- Fixed false-positive TUN device creation errors (`DeviceCreationFailed`) right after a Windows cold boot when PnP takes longer than 5 seconds to bring up the Wintun adapter: kernel start, clean restart, and in-place TUN `PATCH /configs` now use a non-blocking 20-second startup verification grace window polled every 250 ms on the coordinator loop (never stalling OS system proxy takeover or coordinator commands, while suppressing premature errors from periodic read-backs and `network_changed` events until the grace window expires), explicit TUN toggles wait up to 10 seconds when creating the adapter asynchronously, and enabling/disabling OS System Proxy no longer clears an active TUN-unavailable diagnostic.

### UI & UX

- Upgraded `gpui-material` to `0.6.0` and optimized Verve's Material 3 Expressive controls and accessibility:
  - Replaced `ModeButtonGroup`'s shrink-wrap container workaround (`segmented_group`) with native `ButtonGroupWidth::FitContent` and enabled `ButtonGroup::sliding_indicator(true)` for continuous spring-animated active capsule transitions across all connected segmented switchers.
  - Synchronized `gpui-material`'s built-in `MaterialStrings` with Verve's active `zh-CN` / `en-US` locale at startup and on language switches, localizing `ColorPicker` (including its new interactive 2D HSV color area canvas), `NumberInput` steppers, `TextField` password/clear controls, `CommandPalette`, `SearchBar`, `Menu`, and overlay labels.
  - Configured `CommandPalette` with `scrim_top_inset` (keeping the 56 px client-drawn title bar and window caption buttons interactive above the scrim) and localized `clear_label` (benefiting from upstream's single clear/close header fix).
  - Simplified `SearchBar::inline` clear button labeling in Activity and Proxies onto native `SearchBar::clear_label`, removed the obsolete `EditorialSplitButton` `test_support` wrapper now that `SplitButton` exposes native group identity, upgraded mutually exclusive dropdown menus (Overview profile switcher, terminal proxy shell selector, and Proxy group sort menu) to `MenuItem::radio` with `Menu::accessible_label` across app menus, and benefited from upstream's unclipped rounded corners and drop shadows on scrollable `Menu` overlays.
  - Added OS high-contrast detection and sync (`system_contrast` / `sync_system_contrast` / `ContrastLevel`) to Verve's dynamic theme builder (`build_material_theme_with_options`) and deduplicated `verve-ui-kit` color interpolation and activation-key helpers onto `gpui_material::foundation::{mix_color, is_activation_key}`.
- Fixed **Follow System** (`system`) theme mode not updating when the operating system switches between Light and Dark appearance while Verve is running or resident in the system tray: `AppShell` now subscribes to GPUI `observe_window_appearance` updates, `open_window` re-syncs the active theme against the current OS appearance before reopening a window from silent start or the tray, and settings theme helpers resolve against the active window's live appearance while preserving custom seed colors and machine-local UI density.

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.5.2...v0.6.0

## 0.5.2 - 2026-12-11

### Core & Kernel

- Fixed an update-download re-entrancy race where a cancelled installer download finishing after a newer download had started could clear the newer download's cancellation token, reset `UpdateStage` back to `Available` (stalling progress updates), overwrite progress with stale byte counts, or collide on a shared `.part` staging filename.
- Fixed remote subscription import and refresh failing with `coordinator command channel closed` when the server returns a non-ASCII (e.g., Chinese) `Content-Disposition` filename or URL path segment without a `.yaml`/`.yml` extension: `strip_yaml_extension` now matches ASCII suffixes on raw bytes before slicing, preventing mid-codepoint UTF-8 slicing panics. Fixed the same class of non-ASCII UTF-8 byte-slicing panics across YAML/JS editor auto-completion (`verve-editor`), Clash Mi / FlClash migration timestamp parsing, Mihomo RFC 3339 timestamp parsing, update dialog ISO date formatting, and WebDAV snapshot checksum prefixes, and logged `JoinError` / remote-import failures in the desktop UI.
- Fixed false-positive `mixed_port ... unavailable or already in use (os error 10013 / WSAEACCES)` failures when quickly reopening Verve or restarting/switching ports in Windows Service Mode: `precheck_mixed_port_available` now inspects the live IPv4/IPv6 Windows TCP table (`GetExtendedTcpTable`) on service-mode `WSAEACCES` errors so lingering `SYSTEM`-owned `TIME_WAIT` / `FIN_WAIT_2` connections from the just-stopped kernel no longer block startup, while active `LISTEN` conflicts and Windows excluded port ranges continue to be rejected.

### UI & UX

- **Localized user-facing domain errors (`zh-CN` / `en-US`)**: added a centralized `verve-app` error localizer (`localize_core_error`, `localize_runtime_error_message`) and structured `TunUnavailableReason` classification in `verve-core`, translating actionable user-facing errors (missing active profile, missing Mihomo binary, TUN privilege/adapter failures, kernel stopped/already running/timeout/service unavailable, wrong backup passphrase, and outer summaries for subscription, compile, DNS, WebDAV, and OS shell errors) across snackbars, side sheets, inline form errors, and top-bar runtime alerts while preserving raw technical details for logs and troubleshooting.
- **Natural rolling traffic throughput numbers**: replaced the rapid 74 ms `Effects/Fast` scalar counting and abrupt unit-boundary snaps on the Overview hero download/upload readouts with `RollingThroughput` — featuring OpenType `tnum` uniform tabular digit cells, directional per-digit vertical rolling transitions with subtle right-to-left stagger, smooth width and cross-unit (`B/s` ↔ `KB/s` ↔ `MB/s`) glides, an anchored download minimum width so the adjacent upload readout no longer shifts horizontally, and `0fps` idle/unfocused/reduced-motion settling.
- Upgraded `gpui-material` to `0.5.3`, adopting upstream device-pixel-snapped `ButtonGroup` overflow/bounded resize probing and fractional-DPI (`125%` / `150%` / `175%`) single-line `Text` fit checks: removed the temporary downstream `ModeButtonGroup` slot-width cache workaround and unified single-line truncated labels across Proxy Providers, Proxy Groups/Nodes, Activity Rules, Quick Rules sheets, and the Update Dialog onto native `Text::truncate_to_container()`.
- Added a machine-local **Interface Density** (`Compact` / `Standard` / `Comfortable`) selector under **Settings → General → Appearance**, persisted in `local.toml` (`ui_density`) and applied immediately across both `gpui-material` controls (`MaterialTheme::density`) and `verve-ui-kit` container spacing (`PageCanvas`, `SegmentedRow`, `HeroTogglePill`, and `SheetBody`).
- Clarified the Overview kernel supervision status pill labels (`Direct Mode` / `Direct (Service Ready)` → `User Mode` / `Service Ready`, `直连模式` / `直连（服务就绪）` → `普通模式` / `服务就绪`) so they no longer collide with the Direct proxy routing mode.
- Hid the redundant **Service Version** pill in **Settings → Network & Takeover** when the installed `verve-service` matches the current app version, surfacing it (and displaying both versions in the repair banner) only on version mismatch.

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.5.1...v0.5.2

## 0.5.1 - 2026-12-09

### UI & UX

- **Continuous constant-velocity traffic chart scrolling**: replaced the `0.82s` ease-out per-tick slide in the Overview `TrafficChart` with a phase-locked continuous conveyor-belt scroll (adaptive sample-period estimation, subtle jitter cushion, and seamless head-point retention), eliminating the start-stop lurching on 1 Hz traffic updates while preserving smooth Y-axis scaling and `0fps` idle/unfocused/reduced-motion settling.
- Replaced the leading code (`<>`) glyph on the **Settings → Data & Maintenance → About** GitHub repository link with a monochrome theme-tinted GitHub mark icon.
- Format UI timestamps (`format_unix_datetime`, `format_unix_date`, and `format_unix_time_hms_ms` — including subscription last-updated/failure times, expiration dates, WebDAV backup timestamps, and Activity log/connection times) in the system local time zone instead of UTC.
- Fixed the Overview top status bar wrapping the service status pill onto a second line after detecting a long Exit IP result: the Exit IP chip now renders a compact single-row summary (`IP · location · route`) with responsive ellipsis truncation (keeping the proxy/direct route suffix intact) and moves full location, ISP, and ASN details into a rich hover tooltip.

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.5.0...v0.5.1

## 0.5.0 - 2026-12-09

### Core & Kernel

- **Multi-client migration**: replaced Clash Verge Rev–only import with a generalized read-only migration engine supporting 9 Clash / Mihomo clients — Clash Verge Rev, Clash Party / Mihomo Party, Sparkle, Clash Nyanpasu (v1 & v2), original Clash Verge, FlClash (v0.8.x JSON, v0.9.x+ SQLite, and `backup.zip`), Clash for Windows, Clash Mi (directory and `*.backup.zip`), and GUI.for.Clash — with automatic client detection, per-part application, compatibility notes, and automatic pre-import backups to `backups/import-<client>-<unix>/`.
- Enabled Mihomo `unified-delay` by default for new configurations (`SyncableConfig::default().unified_delay = true`) so measured latencies match Clash Verge Rev, Clash Party, and FlClash out of the box.
- Lowered batch latency test concurrency from 32 to 12, added light launch staggering (25 ms per slot) across the opening wave, and added one automatic retry on timeout errors to reduce queue inflation and transient false timeouts on congested links.

### UI & UX

- **Settings multi-client import dropdown**: updated **Settings → Data & Maintenance** from Clash Verge Rev–only import to **Import from Other Clients** with a right-hand **Choose Client** dropdown (marking auto-detected installations with a **Detected** badge) that opens a generalized migration side sheet supporting folder selection plus `.zip` backup archive selection for FlClash and Clash Mi.
- Fixed the Overview memory pill always displaying `0 B` by acquiring a scoped `TelemetryKind::Memory` lease alongside `Traffic` in `OverviewView`, ignoring Mihomo's initial `0`-byte `/memory` warm-up frame, and showing `--` while the kernel is stopped or awaiting its first reading.
- **Proxies scroll-spy & group strip**: the horizontal group chip strip now tracks the group currently scrolled into view, auto-scrolls the active chip into view, supports vertical mouse-wheel scrolling and subtle left/right overflow chevron buttons, aligns clicked groups to the top of the viewport without scroll-spy snap-back, and removes per-row reveal jitter when scrolling virtualized node grids.
- **Material 3 scrollbars & pinned sheets**: upgraded the GPUI UI stack to `gpui-material 0.5.2` (`gpui-base 0.13.0`, `gpui-pre 0.3.16`) and mounted native interactive Material 3 `Scrollbar` overlays (hover expansion, drag/track jump, automatic RTL placement, Expressive motion with reduced-motion and hidden/off-screen 0fps guards) across Overview, Proxies, Profiles, Activity (Connections, Rules, Logs), Settings, and modal sheets/dialogs, with scrollable bodies and pinned headers/footers on long sheets (`Proxy Providers`, `Rule Providers`, `Quick Rules`, `Connection Details`, `Diagnostics`, `DNS Query`).
- **Top-right health pill & shell polish**: removed the `:port` suffix from the top-right kernel status pill (keeping `:port` in Overview) so default-width English windows display the full status label instead of collapsing to a dot, disabled accidental clicks while starting with explicit restart/start tooltips, and added hover tooltips to compact navigation tabs and icon-only buttons across the app.
- **Overview hero & smoothed traffic chart**: smoothed the Overview `TrafficChart` with monotone cubic splines, calm Y-axis easing, and seamless right-edge live gliding, replaced the toggling ellipsis on System Proxy / TUN hero pills with a morphing loader, removed the duplicate latency badge, and made the full Primary Outbound row clickable.
- **Active-profile-only quota wave & 0fps idle hygiene**: wavy quota progress bars now animate only for the active profile (remaining static on inactive cards), and continuous animations pause automatically when reduced motion is enabled or the window is hidden/unfocused, alongside cached chart paths and lower hot-path allocations during live telemetry and list scrolling.
- **Profiles, Activity & Settings UX fixes**: redacted subscription URL tokens in **Profile Details** (with a Copy URL button and `Manual` interval display), preserved remote-import URL input on fetch failure, added unsaved-changes confirmation guards when switching Override Workbench tabs or closing Local Profile / Profile Metadata / WebDAV sheets, prevented unrelated refresh ticks from clearing provider update spinners early, disabled duplicate Test All / Update All / Cancel-while-verifying clicks, fixed narrow-window truncation and column/dock overflow in Proxies and Connections/Logs, and showed **Clear filters** in Connections when only a protocol filter is active.
- **Priority-aware snackbar notifications**: rapid informational toasts now immediately replace the active info snackbar with a refreshed 2.5 s timeout instead of stacking in a FIFO queue, while active error snackbars retain a 5 s timeout and remain protected (coalescing at most the single latest info toast behind them until dismissed).
- **Minimalist Settings → About section & stale skipped-version cleanup**: removed the persistent `Skipped vX.Y.Z` badge from the About card and automatically clear stale `skipped_update_version` values once Verve has upgraded to or past that version; separated the GitHub repository link into its own aligned segmented row, refined the update status pill and primary CTA hierarchy, and moved **Reset Default Settings** to the end of **Data & Maintenance**.
- **Command palette & expressive shell polish**: added native `CommandPalette` (`Ctrl+K`) for keyboard-first navigation, mode switching, System Proxy / TUN toggles, terminal proxy quick-copy, kernel restart, and theme toggle; upgraded `FloatingActionDock` to borderless tonal elevation (`Elevation::Level3`) with scroll-driven auto-hide/reveal (`ToolbarScrollBehavior`) on Proxies, Profiles, and Activity; added a compact `MorphLoader` to the top-bar kernel `SplitButton` while starting/restarting/downloading GeoData, preserved clean exit animations on `ConfirmDialog` and `ModalDialog`, upgraded `EmptyView` to expressive `SoftBurst` polygon icon containers, and standardized disclosure sections and async action buttons on native `Collapsible` and `Button::loading` (`ButtonLoadingStyle::Expressive`).
- **Overview layout & smooth throughput**: removed the redundant bottom `FloatingActionDock` to give the **Wavy Activity Horizon** extra vertical breathing room (`~108px`), moved the terminal proxy quick-copy `SplitButton` inline alongside the controls/header strip, simplified top metadata (kernel version, `:port`, uptime, RAM) into a clean `·`-separated line showcasing `SoftBurstEmblem` as the live kernel emblem (keeping tonal pills for interactive Exit IP and service status), and added short smooth throughput number interpolation guarded by reduced motion and window inactivity.
- **Proxies, Profiles & Activity refinements**: made clicking `LatencyBadge` directly trigger single-node latency probes (removing per-card speed icon buttons) with smooth tonal color transitions and streaming fade-in, streamlined the Proxies floating dock to global actions, and added `Collapsible` + `SearchBar::inline` search plus smooth scrolling with edge fades on the group strip; adopted native `Banner` notices in Profiles, removed the redundant `Active` pill on the active row, moved metadata editing into the `⋯` overflow menu, and wrapped advanced metadata and workbench output panels in `Collapsible`; replaced Activity's cramped in-dock search input with a `Ctrl+F` collapsible full-width `SearchBar::inline` while moving protocol, active/closed, and log-level filters into the top metrics strip, and enabled `SelectableText` in Connection Details and Logs.
- **Native Settings controls & contextual dirty-save bar**: adopted native `ListSection` (`ListVariant::Segmented`) with `SwitchTile` and `ChoiceTile` for full-row clickability and keyboard roving focus, replaced custom HEX swatch rows with native `ColorPicker`, upgraded numeric fields (`mixed_port`, proxy guard interval, `MTU`, delay timeout, WebDAV interval) to `NumberInput` / `SliderTile`, wrapped progressive subsections in `Collapsible`, introduced a contextual bottom floating **Discard / Save & Apply** bar that springs up only when unsaved edits are pending, enabled `SelectableText` in Diagnostics Preview, and featured `SoftBurstEmblem` in **About**.

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.4.0...v0.5.0

## 0.4.0 - 2026-12-08

### Core & Kernel

- Clash Verge Rev import no longer reports CVR's default `enable_builtin_enhanced: true` or an inactive `pac_file_content` (when `proxy_auto_config` is off) as ignored settings.

### UI & UX

- Redesigned the desktop interface around the **Editorial Sanctuary** Material 3 Expressive design system: replaced the collapsible left sidebar with a centered top floating pill navigation bar and compact Kernel `SplitButton` pill, freeing full horizontal canvas width, paired with a contextual bottom floating action dock (`ToolbarPlacement::Floating`) that adapts per page and floating modal `SideSheet` drawers.
- Replaced nested bordered cards with M3 tonal surface hierarchy (`SurfaceContainerLowest`..`Highest`) and segmented containment lists (`24dp` outer / `4dp` inner corners), enabling `MotionScheme::Expressive` spring animations, shape-morphing hero toggles for System Proxy and TUN, connected button groups, a full-width wavy activity horizon, animated wavy quota progress bars, 7-shape morphing loading indicators, filled active Material Symbols, and strict zero-explanatory-copy typography (`>= 12px`).

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.3.0...v0.4.0

## 0.3.0 - 2026-12-07

### Core & Kernel

- Windows installers and portable builds now bundle default GeoIP, GeoSite, and ASN databases (`geodata/Country.mmdb`, `GeoIP.dat`, `GeoSite.dat`, `ASN.mmdb`) and seed any missing runtime files from them automatically (never overwriting existing files), so first-time offline starts work without downloading from GitHub or jsDelivr.
- Latency tests show each node's result as soon as it arrives instead of after the whole group finishes, and run up to 32 tests at a time instead of 8.
- A proxy group is tested with the test URL set in its config (`url`); groups without one use the default test URL from settings.

### UI & UX

- Nodes being tested show a pending latency badge (including in the Proxy Providers sheet), and a group sorted by latency keeps its order until its test finishes.
- Added a DNS Query & Cache Flush side sheet under **Settings → Kernel & Overrides → DNS Override** to resolve `A`/`AAAA`/`CNAME`/`TXT`/`MX`/`HTTPS` records through the running kernel and flush FakeIP or DNS caches.
- **Activity → Rules** now includes a **Quick Rules** management sheet (view, manually add, and delete saved quick rules), target-policy filter chips, and one-click jump to matching proxy groups.
- Added UX safety guards: a Global-mode-on-`DIRECT` warning banner (with one-click **Choose Proxy** and **Switch to Rule Mode** actions) in Overview and Proxies, a previous-revision fallback banner in Overview and the TitleBar health tooltip when a live reload fails, and an unsaved-changes confirmation guard when closing the Override Workbench or DNS YAML editor.
- In-app keyboard shortcuts navigate between routes (`Ctrl+1`..`Ctrl+5`) and toggle the navigation rail (`Ctrl+B`) without interfering with text inputs or the override editor.
- Global Hotkeys settings now use an interactive keystroke recorder (`Record` / `Esc` to cancel / `Clear`) instead of raw text entry.
- Terminal proxy command quick-copy now supports Nushell and can toggle between loopback (`127.0.0.1`) and the detected LAN IP when Allow LAN is enabled.
- Profile cards expose the read-only Profile Details sheet from the `⋯` overflow menu.

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.2.0...v0.3.0

## 0.2.0 - 2026-12-05

### Core & Kernel

- The kernel restarts automatically after an unexpected exit (after 1 s, 2 s and 4 s; it gives up after more than 3 crashes within 60 s). The title bar shows `Restarting (n/3)`, and the system proxy is re-applied once the kernel is back.
- Most settings changes (ports, mode, log level, LAN access, IPv6, TUN options) are applied in place via `PATCH /configs` instead of a full reload, keeping rules, selections and open connections; other changes still use the transactional reload with rollback. `mihomo -t` results are cached.
- Missing GeoIP/GeoSite databases are downloaded before the first kernel start (MetaCubeX/meta-rules-dat with a jsDelivr fallback, SHA-256 verified), with progress shown in the title bar.
- Installing, repairing or uninstalling the privileged service no longer counts as a kernel crash; a kernel that was running is started again afterwards.
- Subscription downloads try the route that last worked for that URL first and fall back across direct, the kernel proxy and the OS system proxy; requests through the kernel send its first `authentication` credential.

### Compiler & Overrides

- Merge patches support `delete` for rules, proxies and proxy groups (`delete-*` keys or Clash Verge Rev's nested `{prepend, append, delete}` form); deleting a node or group also removes it from group member lists.
- A final normalize step removes group members and rules that point to missing nodes, groups or providers, adds `DIRECT` to groups left empty, and fixes a loopback `bind-address` when LAN access is on, with a warning for each fix.
- A failing Merge or Script is skipped with an error tied to that override instead of stopping the whole profile; overrides that try to change settings controlled by Verve get an "ignored change" warning.
- The override editor has a **Test run** button that shows, per top-level key, what the draft changes without saving it.

### UI & UX

- Import profiles, overrides, DNS, network settings, hotkeys and appearance from Clash Verge Rev under **Settings → Data & Maintenance**, with a per-part choice and an automatic backup first.
- The proxies page renders only visible rows, so large subscriptions stay fast; latency results only repaint their badges.
- After an unexpected crash, Verve shows a one-time notice on the next start with shortcuts to export a diagnostic bundle or open the logs folder (crash details are written to `logs/crash-*.log`).
- The tray has a **More** submenu (close all connections, copy terminal proxy command, restart kernel, update current/all profiles, open data or logs folder), state icons for idle / system proxy / TUN / error, and a live ↑/↓ speed tooltip.
- The System Proxy guard pauses after another program changes the system proxy more than 5 times within a minute and says so under the switch; turning System Proxy off only restores the original settings if the system proxy still points at Verve.

### System & Service

- A portable build (`Verve-<version>-windows-x64-portable.zip`) is published alongside the installer: a `.portable` file next to `verve-app.exe` keeps all data in its `data` folder, and the in-app updater never runs the installer for it.
- The installer and portable zip include third-party license notices; release binaries are built with thin LTO and stripped debug info.
- The privileged service starts Mihomo with a minimal environment and pins its control endpoints, so a staged config cannot make the SYSTEM kernel bind or remove arbitrary paths.
- The service stops the kernel cleanly at Windows shutdown (pre-shutdown notification) and retries installation while Windows still has the old service marked for deletion.
- A corrupt `settings.toml` / `local.toml` is moved aside and the newest backup is used; a settings file from a newer Verve opens read-only instead of preventing startup.

### Breaking & Migration

- **Override order now matches Clash Verge Rev**: global Merge and Script run before the profile's own Merge and Script (0.1.0 ran the profile first). If a profile override relied on running before the global one, move that change into the global override or adjust the profile override.

### Contributors

- [@wangdiandao](https://github.com/wangdiandao)

**Full Changelog**: https://github.com/wangdiandao/verve/compare/v0.1.0...v0.2.0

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
