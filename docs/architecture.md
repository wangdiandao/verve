# System architecture

English | [中文](architecture.zh.md)

Verve is a native desktop proxy client built with **Rust** and **GPUI (`gpui-material`)** on a cross-platform architecture. It currently targets **Windows** and the **Mihomo** kernel (preserving cross-platform architectural abstractions for future macOS and Linux support), natively supporting both declarative **YAML Merge** and sandboxed **JavaScript** configuration overrides.

This architecture eliminates legacy client baggage to prioritize **strong modularity, low coupling, independent rewritability, safe incremental updates, and clean extensibility**. Any individual UI view, kernel adapter, compiler stage, or sync backend can be replaced or evolved without cascading changes across the rest of the system.

<a id="core-architectural-principles"></a>

## 1. Core architectural principles

1. **Headless backend core**: All proxy orchestration, configuration compilation, telemetry aggregation, and OS integration live in UI-agnostic crates (`verve-core` and below). The UI layer is strictly a read-only projection and command dispatcher that can be rewritten partially or completely without disturbing backend logic.
2. **Feature-sliced UI**: No global god-view, god-state, or monolithic modal enum. Each functional view is an isolated feature module owning its local GPUI `Entity`, input states, scroll handles, and scoped side-sheet/confirmation overlays, subscribing only to the snapshot slice it renders.
3. **Compile-time unidirectional DAG**: Cargo Workspace boundaries enforce acyclic dependencies and prevent cross-layer leaks.
4. **Single-writer CQRS + sliced snapshot projection**: All state mutations serialize through `AppCoordinator`. Readers perform lock-free access on structurally shared snapshots partitioned by domain `Revision`, ensuring high-frequency telemetry never triggers unrelated view repaints.
5. **Explicit extension points**: Kernel protocols, configuration compiler stages, backup backends, and UI routes decouple through explicit traits or declarative registries (Open-Closed Principle).
6. **Window-decoupled residency & bounded resources**: Closing the main window releases all GPUI window and GPU resources immediately (natively replacing legacy "lightweight mode" hacks). Telemetry streams bind to RAII leases; logs, connections, and traffic series use fixed-capacity ring buffers.
7. **Least privilege & isolation**: The GUI runs as a standard unprivileged user. Privileged network operations (such as TUN) delegate kernel spawning over authenticated local IPC to a zero-business-logic supervisor (`verve-service`).

<a id="system-topology-and-trust-boundaries"></a>

## 2. System topology and trust boundaries

The system separates into **three process trust domains** and **two execution domains inside the main process**, communicating exclusively over strongly typed contracts:

```mermaid
flowchart TD
    subgraph UserProc["Trust Domain A: verve-app Main Process (Unprivileged User)"]
        subgraph UILoop["Execution Domain 1: GPUI Main Thread (Native Rendering / Event Loop)"]
            Shell["AppShell (Window Chrome / Navigation / SideSheet / Toast)"]
            subgraph FeatureModules["Independent UI Feature Modules (Vertical Slices)"]
                ModOverview["feature::overview"]
                ModProxies["feature::proxies"]
                ModProfiles["feature::profiles"]
                ModActivity["feature::activity (Conn/Rules/Logs)"]
                ModSettings["feature::settings"]
            end
            UIKit["verve-ui-kit (M3 Theme / Shared Primitives / Charts)"]
            Ed["verve-editor (Native YAML/JS Editor)"]
            Store["UiStore (Per-Domain Revision Slice Projection)"]
            Tray["TrayController (Top-Level Resident, Decoupled from Window)"]

            Shell --> FeatureModules
            FeatureModules --> UIKit
            ModProfiles --> Ed
            ModSettings --> Ed
            FeatureModules --> Store
        end

        subgraph Bridge["Zero-Serialization In-Process Bridge"]
            CmdBus["CommandBus (mpsc::Sender<AppCommand>)"]
            SnapStore["SnapshotStore (ArcSwap<AppSnapshot> + DomainDirtyEvent)"]
            LeaseMgr["TelemetryLease (RAII On-Demand Stream Lease)"]
        end

        subgraph TokioCore["Execution Domain 2: Tokio Background Async Runtime"]
            Coord["AppCoordinator (Single-Writer State Machine)"]
            Compiler["ConfigCompiler (Pluggable Stage Pipeline)"]
            Tel["TelemetryHub (Single-Connection Multiplexer + RingBuffers)"]
            Sync["SyncService (BackupBackend Abstraction)"]
            Sys["SystemAdapter (Proxy / AutoLaunch / Hotkey / OsEvent)"]
            Sup["KernelSupervisor (Direct | ServiceIpc)"]

            Coord --> Compiler
            Coord --> Sys
            Coord --> Sup
            Coord --> Tel
            Coord --> Sync
        end

        FeatureModules -- "dispatch(AppCommand)" --> CmdBus
        Tray -- "dispatch(AppCommand)" --> CmdBus
        FeatureModules -- "hold TelemetryLease" --> LeaseMgr
        LeaseMgr --> Tel
        CmdBus --> Coord
        Coord -- "publish domain slice" --> SnapStore
        Tel -- "coalesced publish" --> SnapStore
        SnapStore --> Store
    end

    subgraph PrivProc["Trust Domain B: verve-service (SYSTEM / root, On-Demand)"]
        IpcSrv["Authenticated Local IPC Server (Named Pipe / UDS)"]
        ProcMgr["Minimal Process Supervisor (Allowlist + Anti-Zombie)"]
        IpcSrv --> ProcMgr
    end

    subgraph KernelProc["Trust Domain C: Proxy Kernel Subprocess (Mihomo)"]
        CoreBin["mihomo"]
        CtrlSock["Control Socket (Named Pipe / UDS)"]
        CoreBin --- CtrlSock
    end

    Sup <-- "verve-protocol (Versioned Authenticated IPC)" --> IpcSrv
    Sup -- "Direct Mode" --> CoreBin
    ProcMgr -- "Service / TUN Mode" --> CoreBin
    Coord <-- "HTTP over Pipe / UDS" --> CtrlSock
    Tel <-- "WS over Pipe / UDS" --> CtrlSock
```

<a id="workspace-module-layout-and-dependency-dag"></a>

## 3. Workspace module layout and dependency DAG

A multi-crate Cargo Workspace enforces a strict compile-time DAG and isolates backup/sync from core orchestration:

```mermaid
flowchart BT
    proto["verve-protocol"]
    cfg["verve-config"]
    kernel["verve-kernel"]
    sys["verve-sys"]
    mihomo["verve-kernel-mihomo"]
    compiler["verve-compiler"]
    sync["verve-sync"]
    core["verve-core"]
    svc["verve-service"]
    uikit["verve-ui-kit"]
    editor["verve-editor"]
    app["verve-app"]

    mihomo --> kernel
    compiler --> cfg
    compiler --> kernel
    sync --> cfg
    core --> cfg
    core --> kernel
    core --> mihomo
    core --> compiler
    core --> sys
    core --> proto
    core --> sync
    svc --> proto
    editor --> uikit
    app --> core
    app --> uikit
    app --> editor
```

### Crate responsibilities and boundaries

| Crate | Kind | Core Responsibility | Dependency & Decoupling Boundary |
| --- | --- | --- | --- |
| `verve-protocol` | lib | Versioned IPC request/response frames and error codes between `verve-app` and `verve-service`. | Minimal dependencies (`serde` / `postcard` only); single contract `PROTOCOL_VERSION = 1` negotiated by strict equality (see `crates/verve-protocol/CONTRACT_V1.md`). |
| `verve-config` | lib | Dual-domain configuration (`SyncableConfig` / `LocalMachineConfig`), schema versioning & migrations, SQLite WAL metadata (`state.db`), atomic persistence. | Zero dependency on kernel protocols, networking, or UI. |
| `verve-kernel` | lib | Proxy domain types (nodes, groups, providers, rules, connections, telemetry) and `ProxyKernel` / `KernelSupervisor` abstractions. | Contains no kernel-specific (e.g., Mihomo) wire schemas or transport details. |
| `verve-kernel-mihomo` | lib | Mihomo adapter: Pipe/UDS HTTP+WS client, in-place `PATCH /configs`, preflight config check (`mihomo -t`, with a bounded result cache keyed by config bytes, binary, and geo databases), GeoData updates. | Sole module aware of Mihomo raw API schemas; exposes only `verve-kernel` types. |
| `verve-compiler` | lib | Immutable layered config compilation: pluggable `CompilerStage`, YAML Merge engine, `ScriptEngine` trait, and QuickJS sandbox. | Pure transformation and validation; no global state or network I/O. |
| `verve-sys` | lib | OS native adapters (Windows-first, preserving cross-platform abstractions for future macOS / Linux): system proxy (pre-takeover snapshot & self-heal), auto-launch, tray backend, global hotkeys, power/network observers, single instance. | Normalizes platform differences into unified `OsEvent` and command handles. |
| `verve-sync` | lib | Backup and synchronization: `BackupBackend` trait, local encrypted archive (ZIP + Argon2 + AES-GCM), and WebDAV backend. | Operates solely on `verve-config` syncable domain; extensible to S3/Git/cloud backends. |
| `verve-core` | lib | Core orchestration: `AppCoordinator`, `TelemetryHub`, subscription fetch & scheduling, domain-sliced `AppSnapshot` publisher. | **Strictly forbids** any GPUI crate dependency; 100% headless-testable. |
| `verve-service` | bin | Minimal privileged daemon: owner-only peer credential auth, kernel path & SHA-256 allowlist verification on a protected kernel snapshot, anti-zombie process supervision. | Depends only on `verve-protocol` and OS primitives; **forbids** config parsing, JS engines, or business logic. |
| `verve-ui-kit` | lib | Thin Material 3 design system layer over `gpui-material`: theme tokens, shared composites, virtual list helpers, Canvas traffic chart. | Shields views from upstream `gpui-material` churn; holds **no** domain state. |
| `verve-editor` | lib | Native code editor extracted cleanly from `gpui-base` primitives (Rope, Tree-sitter YAML/JS highlighting, find/replace, diagnostics, static completions) with M3 palette bridge. | Does not pull full `gpui-component`; connects directly to `verve-compiler` diagnostics. |
| `verve-app` | bin | Desktop composition root & feature-sliced UI: Tokio <-> GPUI bridge, window/tray lifecycle, `AppShell`, and `features/*`. | Feature modules **must not** import each other's internals; communicate strictly via `AppCommand` / `UiStore` / `ShellHandle`. |

<a id="feature-sliced-ui-architecture"></a>

## 4. Feature-sliced UI architecture (`verve-app`)

To prevent monolithic pages, god-state structs, and global modal enums, `verve-app` enforces a strict **Shell + Feature Slices** layout:

```text
crates/verve-app/src/
├── main.rs                  # Entrypoint: Windows GUI subsystem, delegates to bootstrap
├── bootstrap.rs             # Crash-record panic hook, single-instance + deep-link forwarding, PowerNetMonitor, Tokio + GPUI wiring
├── crash.rs                 # Panic hook writing logs/crash-*.log and one-time detection of unreported crash records
├── bridge/
│   ├── store.rs             # UiStore: domain Arc<*Slice> + Revision subscriptions
│   ├── commands.rs          # CommandDispatcher async wrappers & ring-buffered Toast/Error routing
│   ├── proxy_groups.rs      # Mode-aware proxy group visibility shared by Proxies, Overview and tray
│   └── telemetry_lease.rs   # RAII TelemetryLease guard (auto-unsubscribe on Entity Drop)
├── shell/
│   ├── window.rs            # Root window view (40px TitleBar + 196px NavRail + Outlet + geometry persistence)
│   ├── nav.rs               # Declarative RouteDescriptor registry & cached symbol icons
│   ├── sheet_host.rs        # SideSheetHost (layered below TitleBar), ConfirmDialogHost & ModalDialogHost
│   ├── crash_notice.rs      # One-time "closed unexpectedly" banner (open logs / export diagnostics)
│   ├── update_dialog.rs     # In-app Update Dialog (CHANGELOG viewer, skip/remind/download progress & NSIS handoff)
│   ├── os_open.rs           # Safe OS file/URL opener delegating to verve-sys
│   └── tray.rs              # Resident TrayController with dynamic Profiles/Outbound submenus
└── features/                # Self-contained vertical slices with zero cross-imports
    ├── profile_metrics.rs   # Shared pure quota & expiry formatting helpers
    ├── overview/            # mod, status_bar, network_card, profile_card, traffic_card, terminal_proxy
    ├── proxies/             # mod, model, group_card, providers_sheet
    ├── profiles/            # mod, card, detail_sheet, import_sheet, meta_sheet, editor_sheet/
    ├── activity/            # Unified troubleshooting center (Connections / Rules / Logs)
    │   ├── connections/     # mod, model, row, detail_sheet, quick_rule_sheet
    │   ├── rules.rs         # Virtualized rule search + Rule Providers sheet
    │   └── logs.rs          # Live monospace log stream + filter/pause/copy/export
    └── settings/            # Top horizontal 4-category tabs + progressive-disclosure forms
        ├── validators.rs    # Pure form validation, projection & CSPRNG secret re-export
        ├── network.rs       # Inbound port, bypass presets, Proxy Guard, TUN, Service mode
        ├── kernel.rs        # Log level, unified delay, DNS override, GeoData, External TCP Controller
        ├── general.rs       # Theme, accent seed, locale, auto-launch, silent start, hotkeys, exit confirm
        ├── maintenance.rs   # Local backup/WebDAV sheets, safety snapshots & Undo Restore, client import dropdown, log retention, dirs, diagnostics, About (updates & reset)
        ├── safety_snapshots_sheet.rs # Scoped 480px side sheet listing automatic pre-restore-* and import-* safety snapshots
        └── client_import_sheet.rs # Multi-client migration: scan folder/zip, pick parts, back up, apply
```

### UI decoupling guardrails

1. **Sliced snapshot projection**: `AppSnapshot` splits into independent `Arc` subtrees with per-domain monotonic `Revision` counters:
   - `runtime: Arc<RuntimeSlice>` (proxy mode, system proxy/TUN status, kernel status, active profile summary)
   - `telemetry: Arc<TelemetrySlice>` (live up/down throughput, history ring buffer, memory usage)
   - `proxies: Arc<ProxiesSlice>` (proxy groups, node delays, Proxy Providers)
   - `profiles: Arc<ProfilesSlice>` (profiles list, refresh states, global override metadata)
   - `activity: Arc<ActivitySlice>` (filtered/sorted connection slice, rules, Rule Providers + live per-provider/batch update progress, log ring buffer)
   - `settings: Arc<SettingsSlice>` (`SyncableConfig` + `LocalMachineConfig` projection)

   High-frequency pushes (`telemetry`, `activity`) repaint only views subscribed to those slices.

2. **Private local state**: Every `TextFieldState`, dropdown, search query, expand/collapse map, editor state, and form draft lives privately inside its owning feature `Entity`, automatically cleaned up when unmounted. When lightweight filter preferences should survive route switches (for example Activity Rules and Logs filters), each feature owns a private pure-data GPUI `Global` inside its own module—never a shared shell `UiSessionState`, and never holding an `Entity` or `TelemetryLease` so stream leases still drop to zero on unmount.
3. **Hosted overlays (no `ActiveModal` enum)**: `AppShell` exposes two generic slots—`SideSheetHost` (details, forms, code editor) and `ConfirmDialogHost` (destructive confirmations). Features submit self-contained views via `ShellHandle::open_sheet(...)` without modifying any central enum.
4. **RAII `TelemetryLease`**: Mounting a live view acquires a lease for its stream (`Traffic`, `Memory`, `Connections`, `Logs`); unmounting or closing the main window drops the lease and immediately stops the background WebSocket stream when refcount reaches zero.

5. **Subscription QR codes**: `profiles::qr_codec` reads a user-selected local PNG or JPEG in memory (up to 8 MiB and 4096 pixels per side). It accepts one QR code containing up to 2048 bytes of an HTTP(S) subscription URL or a supported `install-config` deep link. The preview shows only the target scheme, host and non-default port. After confirmation, the existing import command receives the original payload. Sharing encodes an HTTP(S) subscription as a module matrix. The renderer adds a white border at least four modules wide. Errors omit filenames and subscription contents.

<a id="core-backend-subsystems"></a>

## 5. Core backend subsystems

### 5.1 Single-writer state & dual-domain persistence (`verve-core` & `verve-config`)

- **Single-writer CQRS (`AppCoordinator`)**: Organized into domain modules under `verve-core/src/coordinator/{mod,builder,lifecycle,recovery,apply,geodata,profiles,overrides,proxies,network,maintenance,hotkeys,client_import}.rs` and `verve-core/src/commands/{mod,profiles,kernel,proxies,activity,settings,maintenance}.rs`. All writes from UI, tray, hotkeys, schedulers, and OS events enter a bounded `mpsc` queue as `AppCommand`. Config compilation, transactional kernel reload (with `StageRuntime` staging in Service Mode and `last_known_good.yaml` rollback), and network takeover execute serially; slow I/O tasks (subscription fetch with local-proxy retry, batch latency tests, WebDAV sync, service install/uninstall, and update checks) spawn concurrently under `CancellationToken` off the coordinator loop and merge results back via internal completion events.
- **Fresh compilation, boot auto-start, cold-boot resilience & crash watchdog**: `MihomoCoordinatorBuilder::spawn_or_idle()` starts with a live-updatable `DynamicMihomoKernel`, probes `verve-service` asynchronously over timeout-bounded protocol IPC, always recompiles `active.yaml` fresh before starting/restarting the kernel, adopts and reconciles already-running service-supervised kernels, and performs a full kernel restart whenever `external-controller` / `secret` changes. During cold boot in Service Mode, if the initial pipe connection returns `NotFound` while unprivileged Windows SCM inspection (`query_windows_service_state`) reports `StartPending` or an `AutoStart` service still `Stopped` within 120 s of system uptime (`GetTickCount64`), `AppCoordinator::run_loop` arms a non-blocking `boot_service_retry` backoff schedule (`500ms, 1s, 2s, 2s, 3s, 3s, 4s`, bounded at 25 s) while holding `KernelTransitionState::Starting` so the tray does not flash a false red error before the service binds its pipe; timeouts or `NotInstalled` / `Disabled` states immediately surface `CoreError::ServiceUnavailable`. A unified `initial_bootstrap_settled` gate (`tokio::sync::watch<bool>`, settled once initial boot/geo/service retries complete or after a 30 s safety fallback) coordinates staggered startup background tasks—deferring automatic update checks until settlement (with an additional 15 s stagger under `--autostart`) and avoiding login I/O storms—while a failed offline cold boot arms a one-shot retry on the first `OsEvent::NetworkChanged`. Stopping the kernel or losing liveness in the periodic crash watchdog (after 3 consecutive IPC failures + fallback API probe) immediately disables OS system proxy, clears `ProxiesSlice`, resets live `RuntimeSlice::tun_enabled`, flushes OS DNS cache when TUN was active, and publishes actionable diagnostics to `RuntimeSlice::last_error` / `service_needs_repair` without clobbering desired `syncable.system_proxy_enabled` intent.
- **Crash recovery & service maintenance guard**: After an unexpected kernel loss the coordinator restarts the kernel automatically after 1 s, 2 s, and 4 s (`CoordinatorConfig::crash_restart_base_delay`), publishing `RuntimeSlice::kernel_recovery = Restarting { attempt, max_attempts, retry_at_unix_secs, reason }`; more than 3 crashes within 60 s (failed restart attempts count as crashes, configuration/binary errors give up immediately) publish `GaveUp` and stop retrying. While the kernel is down the OS proxy stays restored; the persisted intent re-applies it once the restarted kernel is ready. A manual start/stop/restart cancels a pending restart and resets the crash count; applying a configuration change resets the count. While the privileged service is being installed, repaired, or uninstalled, the watchdog ignores the expected service/kernel drop (no crash, no system proxy teardown); when the operation completes, a kernel that was running is started again (directly after an uninstall), and only a failed restart is treated as a crash. `ServiceControlAction::InstallAndEnableTun` arms `ServiceMaintenance::enable_tun_on_success` so a single elevated install/repair atomically promotes Service Mode and enables TUN once the service is healthy, leaving both settings untouched if installation fails or UAC is cancelled.
- **Cheapest config apply**: When a running kernel receives a recompiled `active.yaml`, the coordinator diffs it against the previous `active.yaml`. Identical configs are not re-sent; if only keys Mihomo accepts in `PATCH /configs` changed (`port`, `socks-port`, `mixed-port`, `redir-port`, `tproxy-port`, `mode`, `log-level`, `allow-lan`, `bind-address`, `ipv6`, `tcp-concurrent`, `interface-name`, and whitelisted `tun` sub-keys without removals), they are patched in place, keeping rules, selections, and connections; anything else, or a failed/unsupported PATCH, falls back to the transactional reload with `last_known_good.yaml` rollback. `active.yaml` is committed either way.
- **Bundled, first-start & unified GeoData updater (`verve-core/src/geo.rs`, `coordinator/geodata.rs`)**: Release installers and portable archives bundle verified default geo databases (`Country.mmdb`, `GeoIP.dat`, `GeoSite.dat`, `ASN.mmdb`) in `geodata/` next to `verve-app.exe`. At coordinator startup and again before any user-initiated start, bootstrap, or restart, missing databases are seeded atomically from that bundled directory into the runtime directory (format-checked, never overwriting existing user/updated files), so offline first starts work without touching the network. Both first-start downloads and ongoing updates (`KernelCommand::UpdateGeoData` and scheduled background checks) share `GeoDataDownloader` under a single `geo_download_in_flight` guard: it tries `KernelProxy -> SystemProxy -> Direct(DirectBypass)` across the GitHub `MetaCubeX/meta-rules-dat` release and jsDelivr mirror, downloads the `<1 KiB` `.sha256sum` first to skip unchanged files without re-downloading large databases, verifies SHA-256 and MaxMind/v2ray format (`check_format`, 128 MiB cap), and writes atomically even while the kernel is stopped. When `detect_custom_geox_urls(&compiled_yaml)` detects non-default `geox-url` entries, Verve respects and downloads from those custom URLs through the same 3-route downloader (falling back to Mihomo's `POST /configs/geo` only if a running kernel's custom URL fails, never overwriting user custom sources with `meta-rules-dat`). If Windows `mmap` file locks prevent atomic replacement while Mihomo is running, the new database is staged as `<name>.pending` (`GeoDataState::PendingRestart`) and applied atomically before the next start/restart via `apply_pending_geo_updates()`—background scheduled checks never auto-restart the kernel or interrupt connections. Scheduled interval checks (`SyncableConfig::geo_auto_update_interval_days`, default `7`, options `0 / 3 / 7 / 14 / 30`) persist `geo:last_checked` and `geo:last_result` in `state.db` `kv_meta` (keeping `v1` frozen), stagger 3 s after `initial_bootstrap_settled`, and are gated by `CoordinatorConfig::allow_online_geo_download` (`false` in `CoordinatorConfig::default()` for zero network access in headless tests; `true` in `MihomoCoordinatorBuilder`).
- **Runtime switches reflect reality, not intent**: `RuntimeSlice::system_proxy_enabled` and `RuntimeSlice::tun_enabled` are read back from the host and the kernel, while `SyncableConfig` keeps the user's intent. While the kernel runs, the coordinator reads the OS proxy back every 5 s, on wake/network-change events, and after every enable/disable/apply attempt (success or failure), independent of the System Proxy Guard; the guard only decides whether drift is re-applied on its own interval. If the OS proxy is changed externally while the guard is off, Verve relinquishes its takeover marker so stopping the kernel never overwrites the newer settings. If another application changes the OS proxy more than 5 times within 60 s, the guard pauses instead of fighting it (`RuntimeSlice::sysproxy_guard_paused`, shown under the System Proxy switch) until the user toggles System Proxy or the guard setting. Restoring the pre-takeover proxy (stop, crash, shutdown, disable) only writes the original back while the OS proxy still points at Verve's takeover endpoint; otherwise just the marker is dropped. TUN is confirmed via Mihomo `GET /configs` (`tun.enable`, reset by Mihomo when device creation fails): after kernel start, clean restart, or an in-place TUN `PATCH /configs`, the coordinator probes once immediately and, if the adapter is still coming up (for example during a Windows cold boot while PnP starts Wintun), enters a non-blocking 20 s grace window polled every 250 ms on `run_loop` (without stalling OS system proxy takeover or coordinator commands, while suppressing premature errors on periodic read-backs and `network_changed` events until the window expires); if the device is still down when the grace window expires or disappears later on read-back, the switch stays OFF and `last_error` carries an actionable message (privileged service / administrator required, or adapter conflict) that is preserved across unrelated system proxy toggles. An explicit TUN enable request waits inline up to 10 s when device creation is asynchronous, returning `CoreError::TunUnavailable`, reverting the TUN intent, and skipping "auto-disable system proxy on TUN" on failure. Custom bypass entries the OS proxy cannot express are published in `RuntimeSlice::sysproxy_bypass_dropped` and shown as a warning instead of disappearing silently. A post-mutation proxy topology refresh failure (after reload, select, unfix, provider update) is logged as a warning and never rolls back settings the kernel already applied.
- **Transactional network, TUN & service controls**: `SetSystemProxy(true)` is rejected when the kernel is stopped (`KernelError::NotRunning`); Windows TUN activation enforces `(service_mode_enabled && service_ready)` or process elevation (auto-promoting Direct → Service when the service is ready, or returning typed `CoreError::TunUnavailable(TunUnavailableReason::{ServiceNotInstalled, ServiceNeedsRepair})` so the UI can launch the one-click `InstallAndEnableTun` confirmation flow) and flushes OS DNS cache on toggle; Service Mode switches verify service reachability/compatibility before mutating state and roll back to Direct mode on failure; changing the custom Mihomo binary path (`handle_set_mihomo_binary_path`) immediately triggers a fresh `verve-service` probe; portable installs moved to a host without `verve-service` expose `RecoveryAction::SwitchToDirectMode` on `RuntimeFault` so users can fall back to Direct Mode in one click; global override and quick-rule mutations compile/preflight/reload before persisting `settings.toml`; `OsEvent::SessionEnding` triggers a hard-deadline (`2s`) shutdown cleanup.
- **Multi-client migration (`verve-core/src/client_import/` + `coordinator/client_import.rs`)**: A generalized, read-only planner (`read_client_import_plan`) with shared `SourceReader` (filesystem directories, Zip-Slip-checked `.zip` backup archives, and read-only SQLite extraction for FlClash v0.9.x+) and isolated per-client parsers (`verge.rs`, `party.rs`, `cfw.rs`, `flclash.rs`, `clash_mi.rs`, `gui_for_clash.rs`) covering 9 clients (`ImportClient`): Clash Verge Rev, Clash Party / Mihomo Party, Sparkle, Clash Nyanpasu (v1 & v2), original Clash Verge, FlClash (directory & `backup.zip`), Clash for Windows, Clash Mi (directory & `*.backup.zip`), and GUI.for.Clash. `detect_installed_clients()` lazily probes canonical and portable/relocated paths (including Nyanpasu `storage-location.yaml` and `HKCU\Software\Clash Nyanpasu\AppDir`) for the Settings client selector dropdown. `MaintenanceCommand::PlanClientImport` produces a `ClientImportPlan` with five independent `ClientImportPart`s (`Profiles`, `GlobalOverrides`, `Dns`, `Network`, `Preferences`) and structured `ClientImportNote`s (skipping duplicates, untouched templates, AGE-encrypted files, and unsafe paths; keeping Verve's mixed port when the source port is occupied; never importing System Proxy/TUN/auto-launch switches; mapping `tcp-concurrent` optionally so missing values preserve Verve's default `true`, and filtering known source-client built-in latency probe defaults like `gstatic` / `cp.cloudflare` HTTPS / `5000 ms` via `normalize_delay_test` so only user-customized probe URLs and timeouts override Verve's `http://cp.cloudflare.com/generate_204` / `10000 ms` defaults; flagging incompatible scripts, combined overrides, and partial mappings). `MaintenanceCommand::ApplyClientImport` is completely client-agnostic: it first backs up Verve's `settings.toml`, `profiles/`, and `overrides/` into a managed `backups/import-<client>-<unix>/` safety snapshot (pruning older `import-*` snapshots beyond `KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND = 5`), then applies each selected part independently through the regular handlers and refreshes remote profiles that lacked a complete local YAML copy.
- **Remote subscription fetch & scheduling**: Requests use `rustls` with both WebPKI and OS native root CAs (`rustls-tls-native-roots`, plus optional per-profile `accept_invalid_certs`), accept `gzip`/`brotli`/`deflate` compression, and send a Clash Verge Rev-compatible default `User-Agent` (`clash-verge/v<cvr> mihomo Verve/<ver>`, overridable per profile) so airport panels return Mihomo YAML. Conditional HTTP caching persists `ETag` and `Last-Modified` validators per profile in `state.db` `kv_meta` under `sub_http:<profile_id>` (keeping `state.db` strictly at schema `v1`, invalidated when the profile URL changes or the profile is deleted, and bypassed when the local YAML file is missing on disk): subsequent refreshes send `If-None-Match` / `If-Modified-Since`, and HTTP `304 Not Modified` preserves the local YAML while updating `subscription-userinfo` / timestamps. Redirect chains (up to 10 hops) preserve `subscription-userinfo`, valid `profile-title` (`base64:`, `%XX`, RFC 2047, or raw UTF-8), valid `content-disposition` (RFC 5987 `filename*`, never clobbered by empty downstream headers), `profile-update-interval`, and `profile-web-page-url`; profile name inference falls back in order `profile-title` → `content-disposition` → original subscription URL → final redirect URL so CDN/OSS redirect hashes do not become profile names. Non-UTF-8 (UTF-16/Latin-1/Windows GBK) or Base64-wrapped Clash YAML bodies are decoded cleanly. A remote profile must be a YAML mapping with `proxies` or `proxy-providers`, while share-link lists (reporting the detected node count) and HTML pages are rejected with an actionable error instead of being converted. Each download tries up to three routes until one succeeds: the URL's last successful route (remembered in memory for the session and cleared when the profile URL or fetch settings are edited), then the profile's preferred route (`use_proxy` selects the kernel proxy), then direct (`.no_proxy()`; while TUN is active, reuses `verve-core/src/direct_bypass.rs` to bind the primary physical adapter's source IP and resolve real non-Fake-IP addresses through `/dns/query`, skipping loopback hosts) → kernel proxy (`127.0.0.1:<mixed-port>`, only while the kernel runs, sending the first `authentication` entry of the running config as proxy `Basic` credentials) → OS system proxy (only when enabled and not pointing at Verve's own port). Direct WebDAV sync applies the same TUN physical-interface bypass when `use_proxy` is disabled, and all outbound HTTP clients surface sanitized `Error::source()` chains (with HTTP `407 Proxy Authentication Required` fallback in shared proxy fallback requests and per-batch OS proxy clients in GeoData downloads). Errors a different route cannot fix are returned at once; when every route fails, their messages are combined. Each fetch records a sanitized in-memory `FetchDiagnostics` summary (final route, total duration, `304` status, redirect hop count, and URL-redacted per-route attempt chain) in `ProfilesSlice::last_fetch_diagnostics` (and `DiagnosticPreview` / `system-info.json`, never persisted to `settings.toml`). Failed refreshes are recorded in `ProfilesSlice::refresh_failures` (message, time, consecutive count, and sanitized diagnostics; in-memory, cleared on success, fetch-settings edit, or deletion), `RefreshAllProfiles` runs with bounded concurrency (`4`), initial due auto-updates wait for `initial_bootstrap_settled` plus a 3-second stagger, and the scheduler retries with exponential backoff (5, 10, 20, ... minutes, capped at the profile interval, reset on wake/network change) instead of every tick.
- **Shared TUN direct-bypass (`verve-core/src/direct_bypass.rs`)**: Physical-interface source-IP binding (`verve_sys::discover_physical_outbound_addrs()` with IPv4/IPv6 dual-stack fallback) paired with real (non-Fake-IP) DNS resolution through Mihomo's `/dns/query` lives in an internal shared module reused by subscription fetches, update checks/downloads, and future outbound downloaders whenever TUN is active (skipping loopback hosts).
- During download, verification, installation readiness and installation, the updater snapshot keeps the selected release, notes, asset and trigger together. A fresh check returns its result to the caller and updates only the check time in the snapshot. Checking again after cancellation can select a newer release.
- Before installer handoff, a worker compares the file against the SHA-256 verified during download. Windows keeps a read handle denying writes and deletion through installer launch. Missing files, changed contents and cancellation leave the kernel and system proxy running. A replacement download invalidates the previous verification. Service maintenance defers handoff and allows retry.
- **Update integrity, download resilience & install rollback**: In-app updates download an installer only when a SHA-256 is available from the GitHub asset `digest` or a sibling `.sha256` / `SHA256SUMS.txt`; assets without either are refused before download, and a digest mismatch discards the `.part` file. Update checks and downloads route through kernel proxy → OS proxy → TUN-aware `DirectBypass` / direct fallback. Streaming downloads enforce a 30 s per-chunk idle timeout and retry across routes with HTTP `Range: bytes=<n>-` resume (`206 Partial Content` continues the existing `.part` file and incremental SHA-256 hasher; `200 OK` truncates the file and resets the hasher from byte 0). Portable mode retains release metadata and the release page while the coordinator filters out installer assets. Installed builds keep the installer ready for retry during service maintenance. Before launching NSIS, `finish_install_verification` records the kernel state and system proxy preference and stops Mihomo. A stop failure blocks installation. If stopping or launching fails, the coordinator attempts to adopt the still-running kernel or restart it and restore the prior proxy preference. Sanitized diagnostics (`DiagnosticPreview` / `system-info.json`) include the installation mode (`installed` / `portable`) alongside the current updater stage and URL-redacted failure detail.
- **Scheduled WebDAV sync, local fingerprinting & automatic snapshot retention**: Scheduled WebDAV backups persist their sync state in `state.db`'s `kv_meta` table under `webdav:last_sync` and `webdav:fingerprint` (keeping `v1` schemas and `ARCHIVE_FORMAT_VERSION = 1` frozen, with zero extra runtime JSON files). Before uploading, auto-sync computes a deterministic local SHA-256 fingerprint (`verve_sync::syncable_fingerprint`) across the syncable domain (`settings.toml`, `profiles/`, `overrides/`, never uploaded to the remote server) and skips uploading when unchanged, refreshing only the check timestamp so restarts never trigger redundant uploads; manual backups always upload. Failures enter bounded exponential backoff (`min(interval, 5min * 2^(n-1))`) and project in-memory status (`RuntimeSlice::webdav_sync_status`, including outcome, timestamps, consecutive failures, next retry time, and URL-redacted error) to Settings. Automatic snapshots carry a `-auto` ID suffix (`verve-backup-<ts>-<hash>-auto`, backward-compatible with v1 ID/timestamp parsing) and are pruned best-effort after each auto-upload to a fixed cap of `KEEP_AUTO_SNAPSHOTS = 10` without ever deleting manual snapshots; `WebDavBackend` classifies HTTP `507 Insufficient Storage` as `SyncError::InsufficientStorage`.
- **Local safety snapshots & one-click Undo Restore (`verve-sync/src/safety_snapshot.rs`)**: Both local encrypted archive restores (`MaintenanceCommand::RestoreLocalBackup`) and remote WebDAV restores (`MaintenanceCommand::WebDavRestoreSnapshot`) first decrypt and validate the incoming archive, then automatically capture a plain-directory safety snapshot of the syncable domain (`settings.toml`, `profiles/`, `overrides/`) under `backups/pre-restore-<unix>[-<n>]/` before mutating disk, projecting the latest snapshot onto `RuntimeSlice::latest_undo_restore_snapshot` (hydrated from `backups/` at startup). Retention is unified across `pre-restore-*` and `import-*` snapshots (`KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND = 5` newest per category), strictly matching managed snapshot naming patterns so manual `.verve-backup` files and user directories in `backups/` are never deleted. `MaintenanceCommand::ListLocalSafetySnapshots` and `MaintenanceCommand::RestoreLocalSafetySnapshot` expose browsing and one-click Undo Restore via `restore_plain_snapshot_dir` (reusing `apply_restore_files_and_commit` without generating recursive `pre-restore-*` snapshots, then re-applying config/kernel/system-proxy state and clearing `latest_undo_restore_snapshot`).
- **On-demand exit IP racing & shared runtime state**: `ReqwestExitIpLookup` probes its endpoints with a staggered race (`1.2s` between endpoints via `FuturesUnordered`, returning on the first success and capped at an `8s` total budget instead of serial 24 s worst-case waits). `ExitIpInfo::route` distinguishes `Proxy` (kernel running with System Proxy or TUN active), `PortOnly` (kernel running via `mixed_port` while both System Proxy and TUN are off), and `Direct`. Results live in memory on `RuntimeSlice::exit_ip` (`ExitIpState { info, stale }`) with single-flight coordinator dedup; routing changes (node selection, proxy mode, System Proxy/TUN toggles, kernel start/stop/restart, profile activation) mark `stale = true`, and Overview triggers at most one 1.5 s debounced re-probe only when mounted, visible, and a prior result exists.
- **Dual-domain storage (`verve-config`)**:
  - **Syncable domain (`SyncableConfig`, `settings.toml`)**: Proxy policy (including default bypass presets, System Proxy Guard, and TUN/sysproxy coexistence), DNS override settings, subscription/override sources and homepages, appearance/language/hotkeys. Backups and WebDAV sync operate exclusively on this domain.
  - **Local machine domain (`LocalMachineConfig`, `local.toml`)**: Persisted window geometry, per-machine UI density preference (`ui_density`: `compact` / `standard` / `comfortable`), preferred terminal proxy shell (`terminal_shell`: `powershell` / `bash` / `zsh` / `fish` / `nushell` / `cmd`, shared across Overview, Titlebar, Command Palette, and Tray; all 6 shell formats include `no_proxy=localhost,127.0.0.1,::1`), local kernel path, service mode preference, TUN interface binding, auto-launch & silent-start state, and WebDAV credentials/passphrase (transparently encrypted on Windows via DPAPI `CryptProtectData` with a `dpapi:` prefix while seamlessly reading legacy plaintext).
  - **Runtime metadata (`state.db`, SQLite WAL)**: Subscription quota/expiry history, per-profile node selections, cached latency metadata, and bounded namespaced key-value metadata (`kv_meta`, single value `<= 4 KiB`, e.g. `geo:*`, `sub_http:<profile_id>`, `webdav:*`, `service:receipt`).
  - **Schema v1 stability policy**: Do not increment `schema_version` (`settings.toml`, `local.toml`) or `PRAGMA user_version` (`state.db`) unless an existing field undergoes a breaking semantic change or existing on-disk data must be rewritten. Prefer `#[serde(default)]` optional fields for TOML (without `deny_unknown_fields`), idempotent `CREATE TABLE IF NOT EXISTS` additive tables (initialized in both the baseline step and `ensure_additive_tables()` on open without writing new `schema_migrations` rows), or namespaced keys in `kv_meta`; `ALTER TABLE` on existing SQLite tables is forbidden. Note on downgrades: if an older Verve version loads and re-saves `settings.toml` or `local.toml`, any unknown newer fields will be dropped on rewrite.
  - All config files carry `schema_version` for deterministic forward migrations and write via same-directory `tempfile -> sync_all -> atomic rename`. Canonical App ID (`APP_ID`) and default data directory (`ConfigManager::default_data_dir()`) are owned in `verve-config`: a `.portable` marker next to the executable selects `<exe dir>/data`, otherwise the platform data directory is used, with a separate `Verve-dev` directory and `DEV_APP_ID` single-instance identity for debug builds (`instance_app_id()`), so development clients never touch an installed release's data or activate its window. `--data-dir` / `VERVE_DATA_DIR` override all of them. The `verve-config` v1 forward-migration pipeline rejects unknown future versions with `ConfigError::UnsupportedSchemaVersion`, writes atomic pre-migration `.v<old>.bak` backups before upgrading `settings.toml` / `local.toml`, and tracks `state.db` schema evolution via SQLite `PRAGMA user_version` migrations.
  - **Startup recovery**: Every save of `settings.toml` / `local.toml` first copies the previous file to `<file>.bak` (only while it still parses). At startup (`ConfigManager::load_{syncable,local}_or_recover`) a file that fails to parse or validate is moved to `<file>.broken-<unix-seconds>` and replaced by the newest readable backup (`<file>.bak`, then `<file>.v<N>.bak` by descending `N`) or defaults; a file whose `schema_version` is newer than supported is left untouched, decoded as the supported version where possible, and its domain becomes read-only for the session (saves are skipped, changes stay in memory). Similarly, `ConfigManager::open_state_store_or_recover` detects SQLite corruption (`SQLITE_CORRUPT`/`SQLITE_NOTADB` or `PRAGMA quick_check(1)` failure), quarantines `state.db` (+ `-wal`/`-shm`) to `.broken-<unix-seconds>`, and rebuilds a fresh metadata database. All recovery events publish a `StoreNotice` in `SettingsSlice::store_notices`, shown as a banner on the Settings page, instead of failing startup.

### 5.2 Pluggable immutable compiler pipeline (`verve-compiler`)

All subscription files are read-only inputs. Runtime configs synthesize through a pure, stage-composable `CompilerPipeline`:

```mermaid
flowchart LR
    Raw["Raw Profile (Read-Only, << *anchor Expanded)"] --> S1["Stage 1: Global Merge (YAML + prepend/append/delete)"]
    S1 --> S2["Stage 2: Global Script (QuickJS Sandbox)"]
    S2 --> S3["Stage 3: Profile Merge"]
    S3 --> S4["Stage 4: Profile Script"]
    S4 --> S5["Stage 5: Quick Rules Layer (Add Rule from Connection)"]
    S5 --> S6["Stage 6: Authoritative Runtime Injection (Pipe / Port / Profile / TUN / DNS)"]
    S6 --> S7["Stage 7: Normalize (dangling refs, empty groups, LAN bind)"]
    S7 --> PF["Preflight: Kernel Check (mihomo -t -f tmp)"]
    PF -- "Pass" --> Commit["Atomic Switch active.yaml + Keep last_known_good.yaml"]
    PF -- "Fail" --> Keep["Keep Active Config Online + Return CompileDiagnostic"]
```

- **Override order (Clash Verge Rev parity)**: Global Merge → Global Script → Profile Merge → Profile Script, the order Clash Verge Rev's `clash-verge-config-render` applies (`render()` iterates `(global_merge, global_script)` before `(merge_item, script_item)`). Verve `0.1.0` and earlier ran profile overrides first; with the current order a profile override sees (and can adjust) the global overrides' result, and when both prepend rules the profile's rules end up first. Overrides that touch the same keys may need to be reviewed after upgrading.
- **Failing overrides are skipped, not fatal**: `CompilerPipeline::compile_report` restores the document to its state before an override stage (`CompilerStage::is_override`) that fails, records the diagnostic in `CompileReport::skipped` plus an error-level `StageLog`, and keeps running, so the profile still starts with the remaining overrides. Parse errors of the profile itself and runtime-injection errors remain fatal. `compile_to_yaml` stays strict. In the override editor, a failure of the override being saved, validated, or toggled on is still an error (the running config is kept); other skipped overrides are returned as `OverrideCompileReport::warnings`. Background compiles publish skipped overrides in `ProfilesSlice::last_compile_skipped` (warning banner on the Profiles page).
- **Ignored changes to app-controlled fields**: Before and after each override stage the pipeline reads the exact fields `RuntimeInjectionStage` will overwrite (`mixed-port` and legacy listener ports, `allow-lan`, non-loopback `bind-address` when `allow-lan` is off, `ipv6`, `unified-delay`, `tcp-concurrent`, `find-process-mode`, `mode`, `log-level`, `external-controller*`, `secret`, `profile.store-*`, `tun.enable`; `tun.*` while TUN is on; `sniffer.enable` when `sniffer_mode` is `on` or `off`, left unlocked under default `auto` so profile/override `sniffer` blocks take full precedence; in curated DNS Form mode only the curated `dns.*` keys actually overwritten by the form and the specific `hosts.<key>` entries configured in `dns.hosts` so deep-merged fields such as `dns.prefer-h3`, `dns.cache-algorithm`, and unrelated `hosts.*` entries are never falsely flagged; in raw DNS YAML mode `dns.*` except `proxy-server-nameserver` / `nameserver-policy`, plus `hosts.*` only when the raw YAML defines `hosts:`; and while TUN is on without DNS override, `dns.enable`, `dns.ipv6`, plus non-`redir-host` `dns.enhanced-mode`). Each ignored edit is emitted both as a backward-compatible `StageLog::warning` and as a structured `IgnoredFieldChange { stage, path, owner, attempted, effective, line }` (`AuthorityOwner`: `network` / `kernel` / `dns` / `tun` / `external_controller` / `core_invariant`, with best-effort 1-based YAML/JS source line lookup), propagated across `CompileReport`, `StageTrial`, `OverrideCompileReport`, and `ProfilesSlice::ignored_changes`. Under `sniffer_mode = "auto"` (default), `RuntimeInjectionStage` fills a safe default `sniffer` block (with `force-dns-mapping: true`, `parse-pure-ip: true`, HTTP/TLS/QUIC rules, and `DEFAULT_SNIFFER_SKIP_DOMAINS`) only when the document has no `sniffer` mapping before Stage 6.
- Normalization follows static `proxies[].dialer-proxy` chains after overrides. A self-reference or cycle reports the loop and stops the commit before preflight, preserving the active configuration and its last known good backup. Static traversal stops at a policy group because its selection depends on runtime state.
- **Normalization (`NormalizeStage`)**: After runtime injection, breaks multi-hop `proxy-groups` cycles (3-color DFS), normalizes legacy scalar string `alpn` fields on `type: hysteria` proxies into single-element arrays (`[alpn]`), removes `proxy-groups[].proxies` members that name missing proxies/groups (or the group itself) and `use` entries that name missing `proxy-providers`, cleans dangling `dialer-proxy`/`sub-rules` references, validates `RULE-SET` against `rule-providers`, gives a group with no `proxies`, no `use`, and no `include-all*` a single `DIRECT` member, drops rules whose policy names a missing proxy or group (rewriting `MATCH,<missing>` to `MATCH,DIRECT`), and replaces a loopback `bind-address` with `*` when `allow-lan` is on. Every fix is a warning `StageLog`, so a script that deletes a node or a legacy subscription no longer fails `mihomo -t`.
- **Trial run**: `CompilerPipeline::trial_stage` runs the pipeline up to an override (earlier failing overrides skipped), applies that override to a copy of the configuration as it stands at that point, and returns a `StageTrial` (console logs, structured `ignored_changes` and warning logs, error, and per-top-level-key `KeyChange`s carrying `authority_impact` [`none` / `partial` / `full`] and `ignored_paths` alongside list/map item counts). `ProfileCommand::TrialOverride` / `CommandBus::trial_override` expose it for unsaved drafts without writing anything; the override editor projects ignored changes as non-blocking inline `Warning` squigglies and shows per-key authority pills in the **Test run** panel.
- **Golden tests**: `crates/verve-compiler/tests/golden/<case>/` holds `profile.yaml`, optional `{global,profile}.{merge.yaml,script.js}` and `case.yaml` runtime tweaks, and the expected `expected.yaml` / `expected-logs.json`; `VERVE_GOLDEN_BLESS=1 cargo test -p verve-compiler --test golden` rewrites the expectations.

- **YAML anchor expansion & order preservation**: `serde_yaml_ng::Value::apply_merge()` recursively expands `<<: *anchor` merge keys prior to JSON conversion, and `serde_json`'s `preserve_order` feature preserves insertion order for order-sensitive maps such as `dns.nameserver-policy` and `hosts`.
- **Declarative Merge**: Deep mapping merge plus sequence patches for `rules`, `proxies`, and `proxy-groups`, written either as flat keys (`prepend-rules`, `append-rules`, `delete-rules`, and likewise `-proxies` / `-proxy-groups`; the original `prepend-*` / `append-*` keys keep working) or as a nested mapping whose only keys are `prepend` / `append` / `delete` (`rules: { delete: [...], prepend: [...] }`, the Clash Verge Rev sequence-file shape). Patches apply after the deep merge in the order delete → prepend → append. `delete` matches rules by text with comma-separated segments trimmed, and proxies / groups by name (a name string or an entry with `name`); deleting a proxy or group also removes it from every `proxy-groups[].proxies` list. Unmatched or malformed `delete` entries produce warnings.
- **Quick Rules layer**: Rules created from the Connections view persist in a dedicated declarative layer rather than mutating raw subscription YAML, surviving subscription refreshes cleanly.
- Quick rules in settings and backups retain their order. The original `quick_rules` string list contains enabled global rules only. Optional `additional_quick_rules` entries retain the position, text, profile ID and enabled state of scoped or paused rules. Older versions can read the global list and discard additional entries on save. Compilation and preview select enabled rules for the target profile before global rules and skip duplicates. Deleting a profile removes its rules. Adding an existing disabled rule restores it at its original position.
- After a connection rule is saved, the verification sheet leases connection telemetry. Exclude baseline IDs and starts at or before submission. Compare active and closed records by destination, port, transport and available process identity. Attribute unique predicates and actual policies only within the same profile, compiled snapshot, kernel session and routing mode. Undo restores prior activation by stable ID.
- `x-verve-chains` stores up to 64 named routes in the raw profile. Each `name` identifies an outbound and `hops` lists 2 to 8 distinct static nodes from entry to exit. Normalization copies post-override nodes, naming the exit after the route and internal hops by route name and position. Automatic groups exclude internal copies and routes unless explicitly selected. Default GLOBAL exposes the original members and route exits. Missing, ambiguous, already chained or nested sources fail compilation. Runtime YAML omits the extension key.
- Visual editing works on the raw profile draft. `verve-config` checks names, references and cycles and rewrites recognized references on rename. Only changed top-level sections are serialized again. Their formatting and comments may change. Reject a replacement unless parsing it reproduces the expected structure. The workbench owns validation, persistence, rollback, subscription refresh warnings and confirmation for external changes.
- Quick rule previews deduplicate profile rules, global rules and enabled fragments in order. The profile snapshot shares committed `active.yaml` rules in memory. When the profile ID and original injected prefix match, strip that prefix and number the remaining normalized, post-override rules including duplicates after the proposed prefix. Stop at the first catch-all. Without a matching snapshot, compare only quick rules and fragments. Nested AND, OR and NOT require full containment for shadowing. Partial branch overlap is distinct. Parsing is bounded to 8 KiB, 12 levels and 64 nodes per expression. Expand inline RULE-SET payloads (domain, ipcidr and classical) as unions within the same limits. Incomplete or unsupported sets retain their reference. Unsupported conditions use exact text only. On commit and explicit rule refresh, read file and cached HTTP providers under the local runtime directory (YAML payload or text). Resolve omitted HTTP paths using Mihomo's URL cache key. Limit reads to 64 files, 256 KiB per file and 2 MiB total. Index up to 65,536 members per file or cache and 131,072 per load. When indexing is unavailable, compare a single predicate against up to 4096 members individually. Decode MRS v1 domain tries and IP ranges with a 4 MiB decompressed limit per file. Build merged range indexes for domains and networks on load for top-level comparisons between sets. Skip links, outside paths, bundles and incomplete sets. No network access or historical connection inference.
- Each quick rule keeps a stable ID and an optional single-line note of up to 120 Unicode characters. Legacy IDs derive from scope and normalized text. New entries receive random IDs. Enabled globals use `quick_rule_metadata` keyed by a normalized rule digest. Scoped and disabled entries store both fields inline. Reordering, toggling and backup restore preserve identity. Older clients discard metadata on save. Edits by ID fail for deleted entries. Notes stay out of compilation, reloads and diagnostic exports.
- **Sandboxed JS override (`ScriptEngine`)**: Compatible with `function main(config, profileName)`, `async function main(...)` (the returned Promise is settled by draining the QuickJS job queue; rejected or never-settling promises fail with a diagnostic instead of replacing the config with `{}`), and CommonJS-style `module.exports = fn` / `module.exports.main` / `exports.main` (surfacing a migration hint when a legacy Clash for Windows `module.exports.parse` is detected). Executed via `rquickjs` inside `spawn_blocking` using a fresh short-lived `Runtime/Context` with strict memory limits (`64 MiB` default), timeout interrupts, zero-copy output serialization with Rust-side single-pass lone UTF-16 surrogate repair, bounded `console.{log,info,warn,error,debug,dir,table,assert,group,groupCollapsed,groupEnd,time,timeEnd}` capture (`256 KiB` cap), Web polyfills (`atob`/`btoa`, `URL`/`URL.canParse`/`URLSearchParams`, `TextEncoder`/`TextDecoder`, `structuredClone`, monotonic `performance.now()`), and zero filesystem/network/timer capabilities (keeping `typeof fetch === 'undefined'` while enriching `ReferenceError` diagnostics for blocked globals).
- **Authoritative control-plane, TUN & DNS invariants (`RuntimeInjectionStage`)**: Strips conflicting legacy listener ports (`port`, `socks-port`, `redir-port`, `tproxy-port`, and conflicting `bind-address`) when injecting `mixed-port` and `allow-lan`; injects `profile: { store-selected: true, store-fake-ip: true }` so Fake-IP mappings survive reloads; enforces TUN `auto-detect-interface: true`, `tcp://any:53` default `dns-hijack`, and `dns.enable: true` whenever TUN is active, falling back to low-latency IP-based DoT (`tls://223.5.5.5:853`) + `https://doh.pub/dns-query`, `system` bootstrap DNS, `use-hosts: true`, `use-system-hosts: true`, and `ipv6-timeout: 100` (when IPv6 is enabled); and merges curated DNS overrides into the profile's existing `dns:` mapping (preserving `prefer-h3`, `cache-algorithm`, `proxy-server-nameserver`, `nameserver-policy`, etc.) with `respect-rules: false` and an empty `fallback` list by default while still injecting `fallback-filter` (when fallback is configured) and Windows NCSI/NTP/LAN `fake-ip-filter`.
- **Structured diagnostics**: Failures return `CompileDiagnostic { stage, line, col, message }` plus script console output for inline highlighting in `verve-editor`, while keeping the previous active configuration online. `StageLog` carries a `level` (`info` / `warning` / `error`) so the editor console can highlight repairs, ignored changes, and skipped overrides.

#### Composing selected nodes

Before the override pipeline, `verve-compiler` can build a candidate from one base document and an ordered selection of nodes from other raw profiles. Only selected nodes and self-contained inline proxy providers cross the source boundary. The base owns group membership, rules, DNS and listeners. The optional `providers` array on each source maps original names to aliases and existing destination groups via `use`. Each provider requires a nonempty inline payload and at least one group. Preflight rejects selections that omit a group which automatically includes all providers. External files, downloads, provider options and dependent dialers are rejected. Provider origins are tracked separately. A source's optional `all_nodes` binding exposes its entire raw `proxies` array as a named inline provider. The name is fixed when bound. Each compile rebuilds the payload from the same cached snapshot used for individual nodes. Missing, empty or ambiguous payloads fail preflight. Changes to the source's own groups, scripts and provider definitions do not extend this list. Each selection names the source ID, original node, optional stable alias and existing destination groups. A node can also be selected solely as a dialer. Imported dialers resolve within their own selection or to built-in outbounds. The compiler rewrites their references to final names and returns a mapping to source IDs and original names. It rejects missing or ambiguous references, duplicate sources, name collisions and dialer cycles before returning any candidate. Source scripts are never executed by composition.

#### Profile source bindings

The optional `profile_node_sources` settings map binds a base profile ID to an ordered list of node selections. A binding uses cached raw YAML, not another composition. Referenced profiles cannot be deleted and compositions cannot be nested. Preview captures the base, selected sources and compilation settings. Confirmation rechecks them before applying the prepared result. Removing all bindings returns to the raw base. Source refresh and history restore preflight dependent profiles and reload the active dependent before committing. Archive review uses archived source files. The base retains its own device inbound policy. Older clients discard bindings on save.

#### Shared rule fragments

The optional `rule_library` field in settings.toml stores named fragments by stable ID. Each profile has an ordered list of independently enabled references. Profile quick rules precede global quick rules, enabled fragments and base rules, in that order. The first three layers keep the first occurrence of each rule. Catch-all rules and duplicate or dangling references are rejected. Deleting a profile removes its references and leaves the library available to others. Older clients drop this extension on save.

Preview compiles and preflights every profile whose effective rules change. Confirmation checks the library, active profile and compilation inputs again. Failed application or persistence restores the original configuration. Archive review respects the archived reference order.

### 5.3 Kernel transport & on-demand telemetry (`verve-kernel-mihomo` & `TelemetryHub`)

- **Local pipe control plane by default**: Communicates with Mihomo via `external-controller-pipe` (Windows Named Pipe) or `external-controller-unix` (Unix Domain Socket) with decoupled reload timeouts (`DEFAULT_RELOAD_TIMEOUT`) and transient retry/backoff, eliminating local TCP port collisions and unauthenticated exposure. TCP listening is strictly opt-in with a high-entropy secret.
- **Unified `TelemetryHub`**: Maintains a single multiplexed connection set to the kernel with WebSocket idle/ping read timeouts and `reconnect_all()` wake/network recovery, activates `Traffic`, `Memory`, `Connections`, and `Logs` streams strictly by `TelemetryLease` reference count, and performs throughput diffing, bounded ring buffering, per-process/per-domain incremental traffic aggregation (`ConnectionAggregator` inside `verve-core/src/connection_stats.rs`, capped at `512` process / `1024` domain buckets with inactive-LRU eviction, zero extra WebSocket connections or leases, projected to `ActivitySlice::connection_stats` / `connection_stats_rev`, resettable via `ActivityCommand::ResetConnectionStats`, and immediately cleared alongside `prev_conns` when the last `Connections` lease drops), filtering, and sorting off the UI thread. The `Logs` stream subscribes at the configured `log_level` (`/logs?level=<level>`, pushed via `ProxyKernel::set_log_level` and reconnected through `TelemetryHub::reconnect(Logs)` when the setting changes) rather than always at `debug`, and unparsable telemetry frames are skipped without tearing down the stream.
- **One-off target probes**. `CommandBus::probe_target` checks one user-selected HTTP(S) URL through a current leaf node. Each coordinator accepts one probe at a time within the shared latency concurrency limit. A single attempt, bounded by the requested timeout and the standard 30-second latency limit, reports the node, target origin, timestamp and latency or status. Dropping the caller or invalidating the probe generation cancels the request. A change in kernel generation, active profile or selected dialer route invalidates the result. The command leaves the Verve delay cache and probe snapshot untouched. Later refreshes still read the node history maintained by Mihomo.
- **System route diagnostics**. `CommandBus::diagnose_target` uses the OS resolver and TCP route without an explicit HTTP proxy. TUN may still apply. A single explicit HEAD request reports lookup, TCP, optional TLS (WebPKI roots) and HTTP response header timings under one deadline of at most 30 seconds. IP literals skip lookup. Responses include the status code even for redirects and errors. No redirects are followed or bodies collected. The command works with a stopped kernel, shares the one-off probe slot, and discards cancelled results. Only the origin and stage results return to the caller. No history or background checks.
- **Streaming latency tests & node metadata**: Node, group, and all-groups latency tests run off the coordinator loop with up to 12 probes in flight, staggered lightly across the opening wave (25 ms per slot) during batch runs to avoid local link/NAT spikes, and retry once after a short backoff on timeout errors. A group is tested with its own `testUrl` (the Mihomo group `url` option, exposed as `ProxyGroup::test_url`; Mihomo's built-in default `https://www.gstatic.com/generate_204` counts as unset, as it does for Mihomo's own dashboards) and otherwise with the default test URL from settings (`http://cp.cloudflare.com/generate_204` with a `10000 ms` timeout by default, matching Clash Verge Rev). Automatic groups (`URLTest`, `Fallback`, `Smart`) use Mihomo's native `GET /group/{group}/delay` endpoint on both single-group and all-groups tests so Mihomo immediately re-evaluates automatic selections; remaining uncovered leaf nodes are each probed once using the URL of the first group that contains them. Probe outcomes distinguish four structured states (`ProxyDelayState::{Untested, Measured, Timeout, Error}`) alongside `delay_tested_at_unix_secs` (preserving `latest_delay_ms` for compatibility); `state.db` (`v1`, no table alteration) persists only valid `Measured` delays and timestamps (`0` remains the cleared sentinel read back as `Untested` after restart, and older cached timestamps read via `get_delay_cache_entries()` never overwrite newer kernel probes), while `Timeout` and `Error` remain strictly in memory in `ProxiesSlice`. Read-only `dialer-proxy` relay metadata on `ProxyNode` is parsed from Mihomo's `GET /proxies` (`dialer-proxy` / `dialerProxy`) and backfilled from the compiled `active.yaml` (`proxies[].dialer-proxy` and `proxy-providers.*.override.dialer-proxy`) without extra kernel requests. Results reach the coordinator as they complete, coalesced every 250 ms, and are published in `ProxiesSlice::nodes`, while `ProxiesSlice::delay_testing` lists the nodes with a probe in flight. Clearing the proxies slice (kernel stop, crash, profile deletion) discards in-flight batches and session failure states, so their failures never overwrite cached latencies. When a batch ends, the topology is fetched again so automatic groups show the node they picked.

#### On-demand usage totals

`TelemetryHub::subscribe_usage()` admits one recorder holding a shared `Connections` lease. By default, a bounded queue holds up to 256 frames containing only timestamps, kernel generations, cumulative byte counters and stream breaks. Producers never wait for the recorder to drain the queue. Dropping the subscription releases the queue and lease.

The recorder calls `take_ready()` every minute to collect batches split at 60 seconds and UTC hour boundaries. Calling `finish()` returns the final partial batch. Clearing history calls `reset()` to replace the queue and discard the partial batch, baseline and pending gaps. The first frame establishes a baseline. Subsequent deltas belong to the hour of the later sample. Stream interruptions, kernel generation changes, counter or clock regressions and queue overruns mark gaps and reset the affected baseline. A counter that drops to zero resumes from the next positive reading while the other direction continues. Intervals longer than 60 seconds mark a gap and retain measurable same-generation deltas. Totals and gap counts are independent of the Activity page’s session statistics.

#### Opt-in usage attribution

`UsageSubscription::set_details` enables process and domain names independently. Both default to off. Each dimension uses the existing connection stream and totals batches, with up to 64 distinct names per frame and batch. Excess, missing and invalid names go into Other. Process labels accept file names and domain labels accept ASCII DNS names, up to 253 UTF-8 bytes. The queue excludes paths, URLs, IP addresses and connection IDs. Each dimension describes the same traffic independently. Short-lived connections can leave part of the kernel totals unattributed.

Use `flush_detailed()` before changing collection preferences to retrieve the partial batch. A change preserves the totals baseline, discards pending attribution and counts only totals on the next frame. Clearing history replaces the queue and all baselines while preserving the selected dimensions. Generation changes, stream breaks, clock regression and queue loss establish new baselines. Attribution counts only consecutive observations and connections known to have opened within the sample interval. If connection increments exceed a kernel increment, that direction remains unattributed for the sample.

#### Scoped connection disconnects

A kernel generation advances on start, stop or process identity changes. Connection frames and paused copies retain their generation. Confirmation freezes matching IDs and start times. The Mihomo client preserves UUID hyphens in the request path. Escaped hyphens can produce HTTP 204 while the connection remains open. Core rechecks live identities and issues at most four concurrent per-ID requests in a single batch, never a global close. A generation change stops new requests. The coordinator removes only successful, identical connections in the same generation. Route details come from the observed connection instead of inferring historical sources from the current rule list.

#### Local usage history

`ConfigManager::open_usage_store` explicitly opens `usage.db` at the data root. Normal configuration startup leaves this database untouched. Backups, sync and diagnostics exclude it. A single background writer submits aggregated byte deltas and gap counts, grouped by the UTC observation time. The store accepts no connection details. Each batch carries the current clear token, a session ID, a kernel generation and a sequence number. A single SQLite transaction deduplicates the batch and updates both hourly and daily totals. Clearing replaces the token and removes aggregates and receipts together, so queued writes from before the clear cannot repopulate history.

The store keeps 168 UTC hours and 90 UTC days including the current buckets. Receipts expire with their daily totals. Opening and writing advance the retention cutoffs monotonically. Queries select bucket starts in a half-open Unix time range. The caller supplies the clock, converts timestamps for display and reports recording gaps. The database file is capped at 100 MiB. A failed write rolls back the entire batch.

#### Process and domain aggregates

Usage database v2 adds an optional breakdown table. Opening v1 upgrades it transactionally, preserving totals, receipts and the clear token. Older readers reject v2 to keep their clear operation from leaving labels behind. Upgraded history starts with empty breakdowns. The totals-only API continues to work.

Each authorized batch may include process basenames and ASCII DNS names, each limited to 253 UTF-8 bytes. The store rejects paths, URLs, IP addresses and control characters without logging the supplied label. Per dimension and UTC bucket, the first 64 distinct names keep their own counters. Missing labels and excess names share an Other row. Process and domain totals overlap and are queried separately. They never contribute to the kernel counters. A single transaction deduplicates the batch and writes all applicable buckets. Breakdown rows expire and clear with their parent totals, within the same 100 MiB database limit.

#### Usage recording

Recording defaults to off. Enabling starts with totals only. Process names and domains require separate opt-ins while recording. Each scope is stored only on this device and resumes on restart. Pausing revokes both opt-ins and preserves history. Only explicit detail queries return labels, even while paused. Each dimension measures observed connection deltas independently and may differ from kernel totals. Queries and exports of totals omit labels.

A dedicated writer owns a connections lease and commits local byte totals and gaps every minute and on query, pause or shutdown. The first sample establishes a baseline. Failed writes retain up to 120 batches with stable sequence numbers for retry. Overflow contributes a gap. Pausing releases the lease and keeps history. Clearing rotates the store token and resets the sampling baseline. Queries without an existing database return empty when recording is off.

### 5.4 Privileged supervisor & authenticated IPC (`verve-service` & `verve-protocol`)

`verve-service` is strictly a minimal, zero-business-logic process supervisor:

```mermaid
sequenceDiagram
    participant App as verve-app (Unprivileged User)
    participant Svc as verve-service (SYSTEM / root)
    participant Core as mihomo Kernel Process

    App->>Svc: Connect Named Pipe / UDS
    Note over App: Verify pipe server is the SCM-registered service
    Note over Svc: Pipe DACL: SYSTEM, Administrators, owner SID only<br/>Verify peer token (ImpersonateNamedPipeClient / SO_PEERCRED)
    App->>Svc: Handshake { client_proto_ver: 1 }
    Svc-->>App: HandshakeAck { server_proto_ver, service_version, capabilities, policy, running_pid }
    App->>Svc: StageRuntime { config_path, work_dir } (on hot reload)
    Svc-->>App: RuntimeStaged { config_path, work_dir }
    App->>Svc: StartKernel { kernel_id, config_path, work_dir, ctrl_pipe }
    Note over Svc: 1. Verify trusted dir & reject symlinks<br/>2. Copy binary into protected kernel dir, hash the copy, check SHA-256 pins<br/>3. Stage config + allowlisted assets into service-private runtime dir<br/>4. Bind OS parent-child anti-zombie lifecycle & clean orphan PIDs
    Svc->>Core: spawn(runtime_dir/kernel/mihomo, -d runtime_dir, -f staged_config, -ext-ctl-pipe ctrl_pipe) with a scrubbed environment
    Svc-->>App: KernelStarted { pid, ctrl_pipe }
    App-->>Core: Direct business control & telemetry via Mihomo Control Pipe
```

- **Windows SCM registration & transactional NSIS upgrades**: The Windows SCM service name is `verve-service` (`"Verve Privileged Service"`) in `verve-protocol`, `verve-service`, and the NSIS installer (`verve.nsi`). Native `windows-service` `--install` / `--uninstall` stages the daemon binary into protected `%ProgramData%\Verve\service\verve-service.exe`, records the owner SID (`--owner`; an installer-driven reinstall without `--owner` keeps the previously registered owner), configures `AutoStart` with an `nsi` (Network Store Interface) service dependency + SCM failure recovery (`5s/10s/30s`), manages the Windows Firewall inbound rule for the protected kernel snapshot, reports `ServiceState::Running` only after the Named Pipe bind succeeds, accepts `SERVICE_CONTROL_PRESHUTDOWN` with a `20s` preshutdown timeout so the kernel is stopped (Wintun routes and DNS restored) before the OS shuts down, retries service creation while a just-uninstalled registration is still `ERROR_SERVICE_MARKED_FOR_DELETE`, and writes persistent rotating logs (`%ProgramData%\Verve\logs\verve-service.log` / `--log-file`). `--install` also accepts an optional `--no-start` flag (rejected by all other modes) that updates the staged binary and OS service configuration without starting the service (preserving an existing non-disabled start type such as `OnDemand` on Windows). The elevated install always runs the `verve-service` executable next to `verve-app`; `PATH` is never searched. During upgrades, `verve.nsi` uses a two-phase `.new` / `.old` file transaction (staging every binary and GeoData payload to `.new` before swapping existing files to `.old` and renaming `.new` into place, cleaning `.old` only after the entire file set commits): any mid-upgrade write/rename failure rolls back all `.old` files in reverse order, removes staged `.new` files, restarts the previous service if it was running, and relaunches the restored previous `verve-app.exe` via `LaunchVerveAsUser` so the user is never left offline; on success, an installed non-disabled service is upgraded via `--install --trusted-dir "$INSTDIR"` when previously running or `--install --no-start --trusted-dir "$INSTDIR"` when previously stopped (never force-starting a stopped or disabled service).
- **Single protocol version & service-private runtime isolation**: `verve-protocol` has one contract, `PROTOCOL_VERSION = 1`, negotiated by strict equality (`crates/verve-protocol/CONTRACT_V1.md`). `Handshake` / `Error` keep frozen discriminants so that any future mismatch fails cleanly with `UnsupportedVersion`. `StageRuntime` → `RuntimeStaged` supports hot reload. `HandshakeAck` carries `service_version`, `feature_flags`, and `ServicePolicySummary`. `KernelServiceStatus` carries `last_exit_reason`, `restart_count`, and `staged_config_path`. `verve-service` copies only `active.yaml` and allowlisted non-executable assets (`.mmdb`, `.metadb`, `.dat`, `.yaml`, `.yml`, `.txt`, `.mrs`, `.list`, `.json`, `.crt`, `.pem`, plus `providers/` and `ruleset/`) into protected `%ProgramData%\Verve\service-runtime` (`/var/lib/verve/runtime` on Unix), blocking symlinks/reparse points and executable drops (`.dll`/`.exe`/`.sys`). Every staged name must be a single safe path segment (no separators, `:` streams, `.`/`..`, trailing dots/spaces, or DOS device names such as `CON`/`NUL`), so a staged file can only land directly inside its destination directory.
- **Scrubbed kernel environment & pinned controller endpoints**: The kernel starts from an empty environment plus a fixed allowlist: on Windows `SystemRoot`, `SystemDrive`, `windir`, `ProgramData`, `ALLUSERSPROFILE`, `ComSpec`, `PATHEXT`, a `PATH` of `System32`/the Windows directory/`System32\Wbem`, and `TEMP`/`TMP` inside `<runtime_dir>\tmp`; on Unix a fixed system `PATH` and `TMPDIR`. Variables Mihomo treats as overrides (`SAFE_PATHS`, `CLASH_*`, proxy variables) are therefore never inherited, and file access from the staged YAML stays confined to the runtime directory. Controller endpoints are pinned by command-line flags, which win over the staged YAML for the whole process lifetime: Windows passes `-ext-ctl-pipe <ctrl_pipe>` plus `-ext-ctl-unix <runtime_dir>\ctl.sock` (Mihomo also binds `external-controller-unix` on Windows and unlinks that path without a `SAFE_PATHS` check), and Unix passes `-ext-ctl-unix <ctrl_socket>`. The service only accepts controller endpoints in the Verve kernel namespace: `\\.\pipe\verve-mihomo-<slug>` on Windows, and on Unix an absolute `verve-mihomo-<slug>.sock` path without `.`/`..` whose existing entry, if any, must be a socket.
- **Protected kernel snapshot (no check-then-use race)**: The service never executes the caller-supplied `bin_path`. After the path checks (trusted directory, not a symlink/reparse point, and SHA-256 pinning required for user-writable locations), it copies the binary into `<runtime_dir>/kernel/mihomo[.exe]`, which only SYSTEM/root and Administrators can write. It hashes exactly the bytes written and compares that digest with the pins. Only this verified copy is spawned, with `current_dir` in the protected kernel directory, so neither a swapped source file nor a planted `wintun.dll` can run as SYSTEM. A restart snapshots and verifies before stopping, so a rejected binary keeps the current kernel online.
- **Owner-only Named Pipe SDDL, peer auth & resilient IPC loop**: The service pipe DACL is `D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0012019b;;;<owner>)`. There is no Authenticated Users ACE, and the owner's mask omits `FILE_CREATE_PIPE_INSTANCE`, so the owner cannot squat the pipe. `ImpersonateNamedPipeClient` + `OpenThreadToken` then admit only SYSTEM, the owner, the service's own account, or tokens with an enabled Administrators group, and reject AppContainer tokens. Without a recorded owner the service admits only SYSTEM and administrators. Mihomo's controller pipe receives the same owner-only `LISTEN_NAMEDPIPE_SDDL`. The client checks that the pipe server is the SCM-registered `verve-service` process (or runs as the client's own user), so it never talks to a squatted pipe. Unix sockets are `0600`, chowned to the owner uid, and gated by `SO_PEERCRED` / `LOCAL_PEERCRED`. The accept loop survives transient errors with bounded backoff, requires `Handshake` before mutating commands, enforces per-connection timeouts, and bounds `ReadStderrTail` payloads (`<= 48 KiB`).
- **Graceful stop, anti-zombie & orphan cleanup**: Both direct and service supervisors attempt graceful shutdown before forced termination (Windows `CTRL_BREAK_EVENT` `2.5s` → `TerminateProcess` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; Unix `SIGTERM` `3s` → `SIGKILL` + `setpgid`, `umask 077`, and on Linux `PR_SET_PDEATHSIG` with a parent re-check) so Mihomo cleanly tears down Wintun adapters and DNS state, while startup identity-verified PID tracking (`runtime_pid.json`) cleans orphaned `mihomo` processes from prior crashes.
- **Upgrade-safe binary trust, advisory install receipt & Linux daemonless option**: Both `verve-core` and `verve-service` evaluate the exact same Windows protected install directory whitelist (`%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramW6432%`, `%ProgramData%\Verve`). Binaries inside these non-user-writable OS install directories are trusted via `--trusted-dir` without `--allow-sha256` pinning and are re-copied on every start, so app and Mihomo upgrades take effect without touching the service. Any binary outside that whitelist (including custom drives such as `D:\Apps\Verve` and portable copies) is treated as user-writable on both sides and must be pinned with `--allow-sha256`; the app pins only the resolved Mihomo binary's directory and never trusts the whole config root. On successful service installation, `verve-core` records a bounded advisory JSON receipt (`service_version`, `kernel_path`, `kernel_sha256`, `trusted_dirs`) in `state.db` `kv_meta` under key `"service:receipt"` (cleared on uninstall; strictly a UI/diagnostic hint never read or trusted by `verve-service`), enabling proactive classification into 5 typed `ServiceDriftReason` variants (`VersionMismatch`, `BinaryOutsideTrustedDirs`, `UnpinnedUserWritableBinary`, `KernelDigestChanged`, `OwnerSidMismatch`) before kernel start. On Linux, `verve_sys::check_tun_capability` probes `cap_net_admin,cap_net_bind_service+ep` (`getcap`) to support TUN without a background privileged service.

### 5.5 Network takeover, self-healing & OS integration (`verve-sys`)

- **Tri-platform module structure (`verve-sys/src/platform/{windows,macos,linux}/`)**: Platform implementations for `tray`, `hotkey`, `instance`, `netinfo`, `power_net`, `shell_open`, and `elevation` isolate OS-specific FFI behind OS-agnostic traits and `PlatformCapabilities::current()`.
- UWP diagnostics run on demand in a worker. They query Windows network isolation and live proxy state and check the fixed local listener. Revalidate the selected container SID, permission and proxy conditions before changing one entry with the system copy of `CheckNetIsolation.exe`. Read back the result and keep the inventory in memory only.
- On Windows the optional machine-local `system_proxy_pac_url` in `local.toml` selects an external HTTP(S) script. Omit it for fixed proxy mode. Sync and diagnostics omit the address. PAC takeover disables manual proxy and auto-detection. The guard checks LAN and active dial-up connections. Switching preserves the initial snapshot. Disable, exit and crash recovery restore settings still owned by Verve.
- **Native WinINET `PerConnectionOption` + RAS proxy & DNS flush**: On Windows, system proxy takeover uses native WinINET `InternetQueryOptionW` / `InternetSetOptionW` (`INTERNET_PER_CONN_OPTION_LISTW`) across both default LAN and active RAS/dial-up/VPN connections, broadcasting `INTERNET_OPTION_SETTINGS_CHANGED` + `INTERNET_OPTION_REFRESH` while preserving pre-takeover PAC/AutoDetect/proxy snapshots, crash-recovery markers, OS default bypass presets (`use_default_bypass`) with platform bypass normalization (on Windows: bracketing bare IPv6, expanding IPv4 CIDR into exact octet wildcards such as `192.168.*`, allocating the 2000 UTF-16 code unit `ProxyOverride` budget in two tiers—249-unit core defaults covering RFC1918, `169.254.*`, and `*.local`/`*.lan`/`*.internal`/`*.home.arpa`/`*.localdomain`, followed by user custom entries, then 604-unit extended `100.64.0.0/10` CGNAT defaults yielding as a whole when custom entries need the space, and reserving `<local>` last; totals 853/2000 units by default without `[fe80::*]`, and dropping entries WinINET cannot express or fit with a warning surfaced via `RuntimeSlice::sysproxy_bypass_dropped` so one bad entry no longer fails the whole list with os error 87), transactional takeover (one complete write per connection, rolled back to the pre-takeover state without a stale marker on failure), periodic drift detection (`sysproxy_guard_enabled` checking proxy, bypass, and PAC/AutoDetect drift), and `flush_dns_cache()` (`DnsFlushResolverCache`) on TUN/stop transitions.
- **Power, network, `SessionEnding` & elevation diagnostics**: `PowerNetMonitor` runs a hidden top-level Windows message window (`HWND`) listening for `WM_POWERBROADCAST`, `NotifyIpInterfaceChange`, and `WM_QUERYENDSESSION`/`WM_ENDSESSION`, emitting `OsEvent::{WakeUp, NetworkChanged, SessionEnding}` so Verve restores WinINET proxy cleanly before OS shutdown/logoff. Network-change callbacks ignore loopback, Wintun/VPN tunnels, and virtual auxiliary adapters (Hyper-V, WSL, Docker, VMware, VirtualBox, Bluetooth, etc.) and compare the primary physical outbound fingerprint (active physical adapter LUID, IPv4/gateway, and IPv6 `/64` prefix/gateway) after an 800 ms trailing debounce, emitting `OsEvent::NetworkChanged` only when the physical outbound route actually changes or recovers from offline; the coordinator applies a 5 s cooldown for `network_changed`, preserves Mihomo's Fake-IP pool across wake/network transitions instead of flushing it automatically, and limits OS-wide DNS cache flushes to system wake, TUN toggles, and kernel stops. `SingleInstanceGuard` + `ActivationListener` (per-user, per-session activation pipe `verve-activate-<slug>-<SID>-s<session>` matching the session-local mutex) forward
 `clash://` and `clash-verge://` deep-link URLs to the primary instance; UAC elevation captures diagnostic output via `--log-file` so install/uninstall failures surface concrete details to the UI.
- **Window-decoupled rich tray & unprivileged login auto-launch**: `tray-icon` on Windows/macOS (hidden message-only HWND on Windows for deadlock-free drops, with 5 bounded cold-boot retries over ~5.75 s while Explorer's taskbar notification area initializes; main-thread `NSStatusItem` on macOS) and pure D-Bus `ksni` on Linux (zero GTK dependency), supporting dynamic **Profiles** and **Primary Outbound** submenus plus **Restart Kernel**. `TrayBackend::is_native()` distinguishes real OS icons from `HeadlessTrayBackend`; when `silent_start` is requested but no native tray is available, `verve-app` opens the main window instead of running as an unreachable ghost process. Login auto-launch strictly uses unprivileged `HKCU\...\Run` (never elevated Task Scheduler tasks) with `--autostart` (plus `--silent` when silent start is enabled), verifies target executable/argument drift during startup reconciliation, and respects Windows Task Manager `StartupApproved\Run` disables on both boot reconciliation and `silent_start` toggles.

#### Local network identity

The blocking, read-only `NetworkIdentityBackend` query in `verve-sys` runs on a worker thread. On Windows it reuses the network monitor’s primary physical route selection and matches the adapter GUID to connected networks in Network List Manager. A single unambiguous route and one nonzero network ID yield a device-local ID and interface kind. No route means offline. Equal-metric routes or different IPv4 and IPv6 adapters are ambiguous. Failed lookups report an unavailable identity. The result omits SSIDs, network names, IP addresses and MAC addresses. Network IDs are local binding keys and are redacted in debug output.

### Takeover diagnostic snapshot

The coordinator captures persisted intent and the runtime slice together. Preview and system-info.json share the same requested values, readbacks, TUN verification status and service version. Diagnostics include typed fault codes, service drift and the suggested recovery action without raw service or kernel error details.

### Subscription revisions and interrupted writes

`verve-config` uses additive tables in `state.db` v1 for device-local revisions, source digests and scheduled update holds. Before replacing a source file it journals the previous contents and candidate digest. Pending records stay out of history. After file replacement and any required kernel apply succeed, the coordinator confirms the revision, rotates history and invalidates old HTTP validators in one SQLite transaction. Identical content and HTTP 304 do not add revisions. A restore uses the current compiler and kernel validation, then pauses scheduled updates until a manual refresh succeeds.

Startup checks the source and candidate digest before restoring an interrupted write and invalidating validators. External edits are preserved. Kernel startup or adoption recompiles the active configuration. The UI receives only revision IDs, archival times, sizes and hold state. Original contents and pending records stay out of backups, diagnostics and logs.

<a id="core-extension-contracts"></a>

### 5.6 Archive restore preflight and commit

Local and WebDAV archives share a single-use restore candidate. A worker decrypts, validates, migrates and compiles the archived profiles. Core binds the prepared files to the current syncable domain fingerprint. The UI reads only a summary. Before commit the single writer checks the fingerprint, configuration revisions and device inbound grants used during compilation and rejects stale previews. Confirmation uses the reviewed bytes, creates a local safety snapshot and reuses the rollback-aware restore path. Passphrases, archive contents and device credentials stay out of UI snapshots. Confirmation expires after ten minutes. During disk writes, `backups/restore.pending` identifies the pre-restore snapshot. Startup restores that snapshot before loading settings if the marker remains.

Manual safety snapshot restores, including undo and pre-import restores, use the same marker after validation. It records the target ID and fingerprints of settings, profiles and overrides. Retention preserves the referenced snapshot. After an interruption, startup rechecks the fingerprints before completing the restore. A mismatch or failed retry leaves the marker for recovery. On a write error the writer rolls back and compares settings, profiles and overrides with their original bytes. A verified rollback clears the new marker. An incomplete rollback retains it for startup recovery.

#### Automatic local encrypted archives

The single writer invokes this operation explicitly on a worker. Archives in `backups/automatic/` contain only syncable settings, referenced profiles and overrides. Manual export cannot write into this managed directory. A local index records encrypted file metadata in insertion order and retains the ten most recent backups. Before skipping unchanged content, the worker checks the latest ciphertext digest, decrypts with the current passphrase, runs restore validation and compares syncable fingerprints. Each new archive passes the same validation and is written atomically before indexing and rotation. A passphrase mismatch stops the operation. Rotation skips unregistered manual backups, modified files and links. Clock rollback and same-second writes preserve insertion order.

#### Local backup schedule

Local backups default to off on Windows. Enabling verifies the passphrase and completes a backup before committing the schedule. Intervals range from 1 to 43,200 minutes. The device state database holds the current user’s DPAPI-protected passphrase and run status. Disabling drops the credential and keeps existing archives. Startup and periodic checks run due jobs, mutually exclusive with WebDAV backup and restore. Failures back off exponentially from one minute up to the interval. Manual retries bypass the delay. With a local schedule enabled, the coordinator marks a check due 30 seconds after observing the first settings, profile or override write. The next maintenance tick at or after the deadline starts the job when idle. Further edits share that deadline. The device database retains the earlier deadline across restarts. A process-local write counter shared by configuration manager clones preserves edits during a backup for the next check. Local settings do not advance the counter. Scheduled checks still cover external changes. Background checks respect failure backoff. With scheduling enabled, explicit profile deletion and editor saves first request a verified encrypted checkpoint using the same worker. The coordinator keeps handling other messages. It commits the edit only if the checkpoint succeeded, the syncable write counter is unchanged and the caller is still waiting. Concurrent backup or restore work rejects the edit. A checkpoint request acts as a manual retry. Status includes the latest recovery timestamp, archive path and failure category.

### Import routing changes

The coordinator builds the import comparison on the scan worker. It runs the existing compiler with the current runtime settings and global quick rules, the converted profile Merge and either the current or the selected incoming global Merge. Scripts are excluded from both runs. Only counts and change flags return to the view. It compares the cached source YAML with the declarative result, without running the source client or fetching providers.

### FlClash composition import

After cache validation and deduplication, the SQLite planner resolves selection groups by profile ID. Conversion requires complete sources, reproducible order and known rule targets. Each optional composition binds whole node lists by source ID. On confirmation the importer remaps those IDs to newly imported profiles and verifies composition against the cached inputs. The base YAML, sources and bindings share the existing profile save and failure cleanup. Imported compositions start inactive.

### Device-local network bindings

The coordinator stores explicit Windows network ID to profile mappings in the local state database. A binding requires a fresh match with the reviewed network. No background queries run without bindings. Startup, resume and network changes trigger background checks. Two consecutive observations must agree before activation. New events, suspend and manual activation invalidate old observations. Offline, ambiguous and failed queries leave the current profile unchanged.

Manual activation takes priority on the current network. Leaving an automatic selection restores the previous profile only if it still exists and the automatic selection remains active. Transitions between bound networks preserve the first return profile. Deleting a target clears its bindings. Automatic activation uses the normal preflight and reload path.

## 6. Core extension contracts

```rust
// crates/verve-kernel: kernel protocol abstraction (initial impl: verve-kernel-mihomo)
pub trait ProxyKernel: Send + Sync + 'static {
    fn capabilities(&self) -> KernelCapabilities;
    fn validate_config(&self, path: &Path) -> impl Future<Output = Result<(), Vec<ConfigDiagnostic>>> + Send;
    fn reload_config(&self, path: &Path) -> impl Future<Output = Result<(), KernelError>> + Send;
    fn fetch_proxies(&self) -> impl Future<Output = Result<ProxyTopology, KernelError>> + Send;
    fn select_proxy(&self, group: &str, name: &str) -> impl Future<Output = Result<(), KernelError>> + Send;
    fn test_delay(&self, name: &str, url: &str, timeout: Duration) -> impl Future<Output = Result<u16, KernelError>> + Send;
    fn fetch_rules(&self) -> impl Future<Output = Result<RuleSnapshot, KernelError>> + Send;
    fn update_provider(&self, kind: ProviderKind, name: &str) -> impl Future<Output = Result<(), KernelError>> + Send;
    fn close_connection(&self, id: Option<&str>) -> impl Future<Output = Result<(), KernelError>> + Send;
    fn open_telemetry(&self, kind: TelemetryKind) -> impl Future<Output = Result<TelemetryStream, KernelError>> + Send;
}

// crates/verve-kernel: static process supervision dispatch (zero vtable overhead)
pub enum KernelSupervisor {
    Direct(DirectProcessSupervisor),
    Service(DaemonIpcSupervisor),
}

// crates/verve-compiler: composable compilation stage
pub trait CompilerStage: Send + Sync {
    fn name(&self) -> &'static str;
    /// Merge / Script stages: skipped on failure, checked for ignored changes.
    fn is_override(&self) -> bool { false }
    fn apply(&self, ctx: &CompileContext, doc: &mut serde_json::Value) -> Result<Vec<StageLog>, CompileDiagnostic>;
}

// crates/verve-compiler: sandboxed script override engine
pub trait ScriptEngine: Send + Sync + 'static {
    fn eval_override(
        &self,
        script: &str,
        config: serde_json::Value,
        profile_name: &str,
        limits: SandboxLimits,
    ) -> Result<ScriptOutput, CompileDiagnostic>;
}

// crates/verve-sync: pluggable backup/sync backend (Local Archive / WebDAV / future S3)
pub trait BackupBackend: Send + Sync + 'static {
    fn list_snapshots(&self) -> impl Future<Output = Result<Vec<BackupMeta>, SyncError>> + Send;
    fn push_snapshot(&self, archive: &[u8], meta: &BackupMeta) -> impl Future<Output = Result<(), SyncError>> + Send;
    fn pull_snapshot(&self, id: &str) -> impl Future<Output = Result<Vec<u8>, SyncError>> + Send;
    fn delete_snapshot(&self, id: &str) -> impl Future<Output = Result<(), SyncError>> + Send;
}
```

<a id="ecosystem-reuse"></a>

## 7. Open-source ecosystem reuse

| Capability Domain | Mature Crates Reused | Thin In-House Layer |
| --- | --- | --- |
| **UI & Material 3** | `gpui` + `gpui-base` + `gpui-material` | `verve-ui-kit` theme tokens, shared composites, Canvas traffic chart |
| **Native code editor** | Extracted `gpui-base` editor primitives + `ropey` + `tree-sitter` (YAML / JS) | `verve-editor`: M3 palette bridge, Mihomo completions, inline compiler diagnostics |
| **Async & sliced sharing** | `tokio` + `tokio-util` (`CancellationToken`) + `async-channel` + `arc-swap` | Per-domain `Revision` projection & RAII `TelemetryLease` |
| **Local IPC & kernel pipe** | `tokio` (Named Pipe / UDS) + `hyper` + `hyper-util` + `tokio-tungstenite` + `postcard` | Peer credential auth, IPC framing, Pipe/UDS transport adapter |
| **Privileged service** | `service-manager` + `windows-service` | Minimal `verve-service` supervision loop, allowlist & anti-zombie guards |
| **System proxy & OS** | `tray-icon` / `ksni`, `auto-launch`, `single-instance`, `windows-sys` / `libc` (`sysproxy` on non-Windows) | Native WinINET `PerConnectionOption` + RAS proxy & DNS flush, takeover snapshot/self-heal, OS shell/elevation diagnostics, Win32 hotkeys & power/net/`SessionEnding` listeners, unified `TrayBackend`, normalized `OsEvent` |
| **Config & storage** | `serde_yaml_ng` + `toml` + `rusqlite` (bundled WAL) + `tempfile` + `directories` | Dual-domain schema, version migrations, atomic writes |
| **JS override sandbox** | `rquickjs` (QuickJS-NG) | `ScriptEngine` memory/timeout sandbox & console capture |
| **Fetch & encrypted sync** | `reqwest` (HTTP / WebDAV) + `quick-xml` + `argon2` + `aes-gcm` + `zip` | `BackupBackend` implementations & encrypted syncable archive |
| **Observability & i18n** | `tracing` + `tracing-subscriber` + `tracing-appender` + `rust-i18n` | Sanitized diagnostics export & log rotation/cleanup |

### Subscription preview transaction

Core reuses subscription routing and conditional requests and compiles candidates off the UI thread. Preview leaves files, validators and runtime state unchanged. The view receives a summary and an opaque single-use candidate. Raw data stays out of snapshots. Apply checks source, base file, compilation inputs, active profile and selections before reusing the downloaded and compiled bytes. A running profile follows normal kernel validation, incremental apply and rollback.

### Extra inbounds from a subscription

After parsing a remote source and before applying global overrides, the compiler compares the canonical digest of its `listeners` and `tunnels` with the device grant in the compile context. A missing or mismatched grant removes both source fields and records an `inbound-policy` warning. The downloaded file, proxies and unrelated settings remain intact. Preview, trial runs, activation, scheduled updates and startup use the same check. Local files and user overrides retain their existing behavior.

Before a scheduled replacement, compare the candidate inbound scope with the cached source. New or changed declarations without a matching grant pause scheduling for that profile and URL across restarts. Discard the candidate and retain the file, HTTP validators and running configuration. Unchanged, removed or approved scopes proceed. A successful manual refresh resumes scheduling without granting permissions.
Device-only `state.db` metadata in `kv_meta` associates a profile ID with URL and inbound digests. Backups and sync omit grants. Editing a URL or deleting a profile clears its grant. The first upgrade carries forward only the active remote profile’s inbound scope that matches the previous local `active.yaml`. Saving a grant rechecks the source and scope. If either changed, review it again. Running profiles apply immediately and restore the previous grant on failure.
