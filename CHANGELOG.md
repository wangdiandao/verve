# Changelog

See [versioning and releases](docs/release.md) for the version progression policy, milestone roadmap, and release process.

## Unreleased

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
