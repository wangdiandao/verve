# Product design and feature audit

English | [中文](design.zh.md)

This specification serves two purposes:

1. **Complete feature audit** of the earlier Clash Verge Rev–style prototype (8 pages, 35+ modals, ~100 settings), classifying every capability into **P0 core**, **P1 daily high-value**, **P2 optional power-user**, or **Drop legacy baggage**.
2. **Ground-up native design** for Verve built directly around GPUI + `gpui-material` (Material 3 Expressive).

<a id="part-1-complete-feature-audit-and-triage"></a>

## Part 1: Complete feature audit and triage

Priority tiers:

- **P0 (Core must-have)**: Minimum end-to-end daily proxy client loop.
- **P1 (Daily high-value)**: High-frequency workflows completing the everyday experience.
- **P2 (Optional power-user)**: Useful advanced capabilities kept out of the primary visual path.
- **Drop (Legacy baggage)**: Inherited Web-client sprawl, high-maintenance/low-value scrapers, or patterns conflicting with native GPUI architecture—**explicitly excluded**.

### 1. Global shell and OS integration

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Title bar & collapsible sidebar navigation | **P0** | Adaptive `NavigationDrawer` / `NavigationRail`. |
| Sidebar live telemetry pod (throughput + mini sparkline + RAM) | **P1** | Compact footer card; drop click-to-toggle filled/outline style gimmick. |
| Light / Dark / System appearance & dynamic accent color | **P0** | Driven by `gpui-material` seed schemes. |
| Resident system tray & release GPU resources on window close | **P0** | Closing main window destroys the GPUI window; tray menu exposes Mode / SysProxy / TUN / Quit. |
| Single instance, auto-launch, silent start | **P1** | Built into `verve-sys` and General settings. |
| Bilingual UI (`zh-CN` / `en-US`) | **P0** | Managed via `rust-i18n` across desktop UI and tray menu with instant switching and no inline `if zh {} else {}` branching. |
| Global hotkeys (System Proxy / TUN / Mode / Toggle Window) | **P2** | Restricted to 4–5 core actions; drop obscure actions like reactivate profile. |
| Exit confirmation dialog | **P2** | Optional on tray quit; window close defaults to minimize-to-tray. |
| Sidebar icon modes (monochrome / colorful / hidden) | **Drop** | Breaks M3 visual hierarchy; use consistent M3 icon styling. |
| 4-corner snackbar notification placement | **Drop** | Fixed bottom-right Snackbar; errors raised while the window is closed (for example tray actions) are kept in a bounded ring buffer and the latest few are replayed, de-duplicated, when the window reopens. |
| Lightweight mode toggle + idle timer + confirm modal | **Drop** | **Legacy WebView workaround**; native GPUI window teardown frees rendering resources automatically. |
| Global settings full-text search modal (`SettingsSearch`) | **Drop** | Streamlined 4-category settings require no dedicated search index. |
| Custom 3-state tray icon image uploader / inline tray proxy group mode | **Drop** | Ship crisp built-in state tray icons derived from the app icon (Idle / SysProxy / TUN / kernel error). |
| Force native system titlebar toggle | **Drop** | Follow each OS's best-practice chrome automatically. |
| Hover-jump navigator delay tuning | **Drop** | Micro-configuration noise. |

### 2. Overview (formerly `Home`)

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Proxy mode selector (`Rule` / `Global` / `Direct`) | **P0** | Primary control card on Overview. |
| System Proxy & TUN toggles + service status indicator | **P0** | Unified "Network Takeover" card showing active mode clearly. |
| Active profile summary (name, quota, expiry, refresh, quick switch) | **P0** | Inline dropdown switcher; removes separate "Switch Profile" modal. |
| Primary proxy group & active exit node quick switch | **P0** | One-click node switch and test directly from Overview. |
| Live traffic chart & session upload/download/RAM metrics | **P1** | Single clean chart card (`1m` / `5m` window). |
| One-click copy shell proxy env (`PowerShell` / `Bash` / `Zsh` / `Fish` / `CMD`) | **P1** | High-frequency developer utility placed directly in quick actions. |
| Exit public IP & geolocation lookup (manual on-demand) | **P2** | Manual trigger only; drop background polling and raw lat/lon fields. |
| 9-card customizable visibility modal (`HomeSettings`) | **Drop** | Fixed, high-signal layout removes dashboard builder bloat. |
| Website latency test card (CRUD + reorder + custom SVG modal) | **Drop** | Redundant with proxy delay testing and high UI complexity. |
| Separate Clash Info card + System Info card | **Drop** | Condensed into a single compact footer status strip (kernel version / uptime). |
| Static manual/help modal (`ManualInfo`) | **Drop** | Replaced by concise inline hints and documentation links. |

### 3. Proxies

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Mode switch bar (`Rule` / `Global` / `Direct`) | **P0** | Synced with Overview; clear empty view in `Direct` mode. |
| Collapsible proxy groups (`Selector` / `URLTest` / `Fallback`) & node selection | **P0** | Responsive auto-column node card grid (no manual 1–5 column setting). |
| Single-node & group delay testing with color-coded badges | **P0** | Supports unified delay, a group's own test URL (`url`) with the settings default as fallback, and results that appear node by node as tests finish. |
| Inline group tools: filter, sort (Default / Delay / Name), locate active node | **P1** | Clean single toolbar; default case-insensitive fuzzy search (drop `Aa`/`ab`/`.*` pills). |
| Node protocol & UDP badges | **P1** | Show core protocol + UDP badge; drop XUDP/TFO/MPTCP/SMUX visual noise. |
| Proxy Providers inspection, health check & refresh | **P1** | Hosted in a slide-over drawer rather than stacked modals. |
| Clear fixed node on auto-select groups | **P2** | Compact action in group header menu. |
| Visual proxy chaining mode (`Chain Mode` + confirm/warning modals) | **Drop** | Niche high-complexity UI; advanced users declare `dialer-proxy` in Merge/Script. |
| Left/right toolbar placement toggle, group icon toggle, right-side jump rail | **Drop** | Excessive layout customization; keep one clean responsive layout. |

### 4. Profiles

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Top URL bar one-click remote subscription import | **P0** | Paste URL to import; parses subscription quota/expiry headers automatically. |
| Create local profile / import local YAML file | **P0** | Unified "New / Import" side sheet. |
| Profile cards: activate, quota progress, expiry, updated time, refresh, delete | **P0** | Clear active indication and lightweight delete confirmation. |
| Update all subscriptions & scheduled auto-update interval | **P1** | Background scheduler; failed updates preserve active config with clear diagnostics. |
| Edit profile metadata (name, URL, interval, proxy-update toggle, UA/timeout) | **P1** | Side sheet with common fields visible and advanced HTTP options collapsed. |
| Native code editing (Raw YAML / Profile Merge & Script / Global Merge & Script) | **P1** | Powered by `verve-editor` (YAML/JS highlighting, Mihomo completions, inline preflight diagnostics). |
| Read-only runtime config (`active.yaml`) preview & open in external editor | **P1** | Essential for inspecting merged output. |
| Script console log viewer | **P1** | Embedded bottom panel inside the script editor sheet—no separate global modal. |
| Merge / Script **Test run** with per-key change summary | **P1** | Runs an unsaved draft against the configuration just before that override (`ProfileCommand::TrialOverride`); nothing is saved. |
| Copy subscription URL & reorder profiles | **P2** | Lightweight card overflow actions. |
| Visual Rules / Proxies / Proxy Groups form editors (3 massive AST builders) | **Drop** | **Major legacy bloat**; replaced cleanly by `verve-editor`, Merge/Script, and Connections' one-click Add Rule. |
| Batch multi-select & batch delete modal | **Drop** | Personal setups typically hold 1–5 profiles; single-card delete suffices. |
| Subscription QR code share modal (`ProfileQr`) | **Drop** | Low desktop utility and risks leaking credentialed subscription URLs. |

### 5. Connections

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Live active connections table (host, chains, rule, process, speed, traffic, age) | **P1** | Single virtualized compact table (drop dual list/table views). |
| Keyword search, protocol filter (`All` / `TCP` / `UDP`), column header sorting | **P1** | Computed off-thread in `TelemetryHub`. |
| Pause/resume snapshot, close single connection, close all connections | **P1** | Essential after node switches or inspecting long-lived sockets. |
| Connection detail side sheet (full chain, src/dst, process path, sniff host) | **P1** | Slide-over drawer keeping table context visible. |
| Right-click "Add Rule from Connection" (domain / process / IP → policy) | **P1** | Writes into `verve-compiler`'s Quick Rules stage so rules survive subscription updates. |
| Closed connections history tab | **P2** | Fixed 200-item ring buffer for short-lived requests. |
| 12-column drag-width / reorder / visibility configurator (`ConnColumns`) | **Drop** | Responsive default columns hide secondary fields automatically on narrow viewports. |

### 6. Rules

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Virtualized rules list (type, payload, target policy) + search + click-to-copy | **P1** | Merged into the Activity center tab. |
| Rule Providers list with single & batch update | **P1** | Collapsible header bar or side sheet inside Rules tab. |

### 7. Logs

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Real-time kernel log stream + level filter (`Debug` / `Info` / `Warning` / `Error`) | **P1** | Merged into the Activity center tab with monospace rendering. |
| Filter search, pause/resume, clear, click-to-copy line | **P1** | Drop reverse-order toggle and separate log detail modal. |
| Export logs / open logs directory | **P2** | One-click open directory or plain-text export; drop JSONL modal. |

### 8. Streaming Unlock Checker (formerly `Unlock`)

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Built-in 13-service media/AI unlock scraper, history, and detail modal | **Drop** | **High-maintenance baggage**: third-party anti-bot endpoints break constantly, yield false positives, and sit outside core proxy responsibilities. |

### 9. Settings (formerly 36 rows + 20+ modals)

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| **Network**: System proxy + Bypass list + Proxy guard | **P0** | Inline/sheet controls; **drop** PAC script editor and embedded PAC HTTP server. |
| **Network**: TUN mode (`Stack`, `Auto Route`, `Strict Route`, `DNS Hijack`, `MTU`, exclude CIDRs) | **P0** | Curated high-signal fields with safe defaults. |
| **Network**: Privileged service install/uninstall/status (Linux `setcap` helper) | **P0** | Clear status tile and single-step elevation flow. |
| **Network**: `mixed-port`, `allow-lan`, `IPv6` | **P0** | Single mixed port covers 99% of setups; **drop** 8-field legacy HTTP/SOCKS/Redir/TProxy port matrix. |
| **Kernel**: Unified delay, log level, GeoData update, runtime config preview, restart | **P1** | Direct controls in Kernel category. |
| **Kernel**: DNS override (Fake-IP/Redir-Host, core nameservers, Fallback, Hosts + raw YAML mode) | **P1** | Compact curated form + raw YAML toggle; **drop** 20+ fragmented inputs. |
| **Kernel**: External TCP controller (address / secret / CORS) | **P2** | Off by default (Pipe/UDS used natively); placed inside collapsed Advanced section. |
| **Maintenance**: Local encrypted backup/restore + WebDAV sync & history + Reset default settings | **P1** | Powered by `verve-sync` (syncable domain only); Reset Default Settings (with destructive confirmation) sits at the end of the Data & Maintenance section. |
| **Maintenance**: Import from other Clash/Mihomo clients (Clash Verge Rev, Clash Party / Mihomo Party, Sparkle, Clash Nyanpasu v1 & v2, Clash Verge, FlClash, Clash for Windows, Clash Mi, GUI.for.Clash) | **P1** | Client dropdown in Maintenance (marking auto-detected installs) opens a read-only scanner for data folders (plus `.zip` backups for FlClash / Clash Mi) into selectable parts with compatibility notes; Verve backs up its own data before applying, and each part succeeds or fails on its own. |
| **Maintenance**: Open config/log dirs, sanitized diagnostics export, About section (app name, icon, version, update status, auto-check toggle, in-app update download/install, GitHub repo) | **P1** | Grouped cleanly under Maintenance with a minimalist bottom About card (brand/version/update row, automatic update check switch, and a dedicated GitHub repository row; omits persistent "Skipped" badges and clears stale `skipped_update_version` values after upgrading); startup auto-check and manual check open a CHANGELOG Update Dialog with auto-check checkbox, Skip This Version, Remind Me Later, and Download/Install Update. |
| **Misc**: Auto-close connections on switch, auto log retention, default latency URL/timeout | **P1** | Folded into Kernel/Maintenance; eliminates catch-all "Misc" bucket. |
| Multi-core switcher (Mihomo / Alpha binary manager) | **Drop** | Bundle one vetted Mihomo build; power users may override path in `local.toml`. |
| Windows UWP loopback tool launcher | **Drop** | Obsolete Win10 workaround superseded by TUN mode. |
| Traffic tunnels manager (`TunnelsManager`) | **Drop** | Niche feature better expressed directly in Merge YAML. |
| Network interfaces viewer modal (`NetworkInterfaces`) | **Drop** | Included in diagnostic bundle instead of standalone UI. |
| 8-color manual HEX override + custom global font (`ThemeAdvanced`) | **Drop** | M3 dynamic seed schemes preserve contrast and visual harmony automatically. |
| Startup arbitrary shell script (`startup-script`) | **Drop** | High security risk outside proxy client scope. |
| Periodic background auto-delay polling (`auto_delay_detection`) | **Drop** | Creates needless traffic noise and risk of node rate-limiting. |

<a id="part-2-streamlined-product-and-ui-design"></a>

## Part 2: Streamlined product and UI design (Editorial Sanctuary)

### 1. Design principles

- **Native Material 3 Expressive (Editorial Sanctuary)**:
  - **Expressive spring motion (`MotionScheme::Expressive`)**: Enables `gpui-material`'s expressive spring physics throughout—Spatial springs with natural overshoot for position, size, corner radius, and shape morphs (Fast / Default / Slow), paired with critically damped Effects springs for color, opacity, and tonal elevation. Top-level destinations use fade-through transitions, peer tabs use shared-axis transitions, and expandable rows or detail drawers use container-transform transitions; OS Reduce Motion preferences automatically fall back to Effects fades.
  - **Tonal surface ladder over nested 1px border boxes**: Replaces bordered card grids with `gpui-material`'s full M3 tonal plane stepping (`Surface` base window canvas, `SurfaceContainerLowest` recessed log/code/data wells, `SurfaceContainerLow` resting segmented rows, `SurfaceContainer` default modules, `SurfaceContainerHigh` floating pill nav track, search pills, and floating `SideSheet`s, `SurfaceContainerHighest` bottom floating action dock and high-contrast pills) driven by `DynamicVariant::Expressive` (`Spec2025`) dynamic seed color schemes.
  - **Segmented containment rhythm & interactive shape morphing**: Grouped lists follow M3 Expressive **Segmented Containment** (`24dp` outer corners, `4dp` inner touching corners on `SurfaceContainerLow`), spring-morphing corners on hover, selection, or expansion (`18–22dp` or pill) while shifting active items to `PrimaryContainer`. Interactive buttons, `Connected ButtonGroup` controls, and hero toggle pills morph corner geometry on state change; `gpui-material-symbols` variable-axis icons switch from outlined to filled (`.filled(true)`) on active states.
  - **Emphasized typography contrast & readability floor**: Uses `gpui-material` `TypeRole` scales (`Display` / `Headline` / `Title` / `Body` / `Label`) with tabular numerals to contrast primary live telemetry against secondary controls, enforcing a strict minimum readable font size of `>= 12px` everywhere.
- **Strict Material 3 Content Design — zero-instruction-text policy**:
  - **Ban light-gray explanatory micro-copy & inline manuals**: Never place dim explanatory sentences or usage prose beneath headers, toggles, or section cards. Single-line UI copy stays scannable, verb-first, sentence case, and free of trailing periods.
  - **Guide via visual affordance & progressive disclosure**: Communicate state through tonal container shifts, filled vs. outlined icon weight, live tabular metrics, and semantic pills; expose icon labels, diagnostics, and advanced definitions on demand via hover plain/rich tooltips, inline expandable rows, or floating `SideSheet`s.
  - **Clear feedback hierarchy, never stacked modals**:
    - Simple switches & choices → **inline segmented rows** (`SwitchTile`, `ChoiceTile`, inline field rows) that collapse secondary sub-forms when disabled (System Proxy Guard interval, DNS override form, Global Hotkeys recorder, External TCP controller);
    - Transient confirmations & peripheral errors → **Snackbar** (with optional single action verb; errors raised while the window is closed stay in a bounded ring buffer and replay de-duplicated on reopen);
    - Detail inspection, structured forms, code editing, and provider lists → **floating rounded modal `SideSheet`** (`SheetPlacement::Floating`);
    - Destructive confirmations (delete profile, reset defaults, close all connections) → **lightweight modal `Dialog`**;
    - Borderless empty states pair a non-interactive tonal icon and a brief neutral state tagline with a distinct action button.
- **Live-data only & real state binding**: Every widget binds directly to `verve-core`'s `AppSnapshot` slices (`RuntimeSlice`, `TelemetrySlice`, `ProxiesSlice`, `ProfilesSlice`, `ActivitySlice`, `SettingsSlice`) and `AppCommand`, acquiring RAII `TelemetryLease` streams strictly for the active view and tab.

### 2. Streamlined information architecture and shell (8 pages → 5 pages)

```mermaid
flowchart LR
    Shell["Verve Window (Top Expressive Nav Bar + Bottom Floating Action Dock)"]
    Shell --> P1["1. Overview"]
    Shell --> P2["2. Proxies"]
    Shell --> P3["3. Profiles"]
    Shell --> P4["4. Activity (Connections / Rules / Logs)"]
    Shell --> P5["5. Settings (Network / Kernel / General / Maintenance)"]
```

- **Top Expressive Navigation Bar (zero left sidebar)**: Replaces the collapsible left `NavigationRail` and sidebar traffic pod, freeing **100% horizontal canvas width** for a centered, generous-margin editorial flow that adapts cleanly to narrow viewports while preserving `Ctrl+1`..`Ctrl+5` keyboard navigation:
  - *Leading brand slot*: Clean Verve brand emblem (collapses the brand label on narrow viewports).
  - *Centered floating pill destination switcher*: Five-destination switcher (`Overview`, `Proxies`, `Profiles`, `Activity`, `Settings`) on `SurfaceContainerHigh` with a spring-animated `PrimaryContainer` active pill indicator and filled active `gpui-material-symbols` icons.
  - *Trailing compact Kernel `SplitButton` pill & native window controls*: The primary segment shows a live status dot and concise kernel status label (e.g., `Running` / `内核运行中`, without repeating the mixed port; hover tooltip surfaces kernel version, supervision mode, GeoData download progress, or previous-revision fallback; clicking restarts/controls the kernel); the trailing rotating chevron opens a quick menu (Start/Stop/Restart Kernel, Exit IP probe, Light/Dark quick toggle, Copy Terminal Proxy) next to native `TitleBar` window controls.
- **Contextual Bottom Floating Action Dock (`ToolbarPlacement::Floating`)**: A centered floating pill toolbar on `SurfaceContainerHighest` anchored above the bottom edge of the canvas that container-transforms its actions per active page (and sub-tab) without crowding page headers:
  - Overview: Cycle routing mode, Copy Terminal Proxy, Probe Exit IP;
  - Proxies: Toggle node search, Test All, Toggle sort (Default / Latency), Proxy Providers sheet;
  - Profiles: Paste URL, Global Overrides workbench, Update All;
  - Activity: Toggle filter search, Pause/Resume stream, plus tab-specific action (Connections: Close All / Rules: Refresh Rules / Logs: Export Logs);
  - Settings: Open Config/Data Folder, Export Sanitized Diagnostics, Check Updates.
- **Floating modal `SideSheet`, interactive overlay scrollbars & global overlays**: Secondary drawers use `SheetPlacement::Floating` rounded modal sheets with `Default Spatial` spring slide-in and soft scrim backdrop (never stacked modals). Scrollable pages and sheets mount zero-layout-width native `gpui-material 0.5.2` Material 3 interactive scrollbars (`gpui_material::Scrollbar`: auto-hide on idle, reveal on scroll, hover width expansion, drag/track jump, automatic RTL placement, and reduced-motion/hidden-window 0fps guards). Preserves global crash notice banners, runtime alert banners (service repair / kernel restart / open settings), lightweight `ConfirmDialog`, changelog `UpdateDialog`, and `SnackbarHost`.
- **Resident system tray**: Closing the main window destroys the GPUI window and releases GPU resources while the kernel and tray remain active. The tray provides dynamic **Profiles** and **Primary Outbound** (with cached latencies; tracks the first visible Selector group in profile order under Rule mode, switches to `GLOBAL` under Global mode, and hides under Direct mode) submenus alongside proxy mode, System Proxy, TUN, a **More** submenu (Close All Connections, Copy Terminal Proxy Command, Restart Kernel, Update Current / All Profiles, Open Data / Logs Folder), and Quit. The tray icon reflects Idle / System Proxy / TUN / kernel error, and while the kernel runs the tooltip shows the current up/down speed (refreshed at most every 2 seconds).

### 3. Page specifications

1. **Overview**: Centered single-column editorial flow keeping the typographic hero, full-width wavy traffic horizon, and primary takeover toggles above the fold at `1080×720`:
   - *Conditional safety banners*: Preserves the previous-revision fallback banner (`running_previous_revision`) and the Global-mode-on-`DIRECT` warning banner (with one-click **Choose Proxy** and **Switch to Rule Mode**).
   - *Typographic hero & full-width Wavy Activity Horizon*: Top status row starts cleanly with compact status pills (kernel version, `:mixed_port`, uptime, service readiness) paired with an on-demand Exit IP chip (morphing 7-shape `LoadingIndicator` while probing; displays IP, region, ISP, and proxy/direct tag). Directly on `Surface`, giant emphasized `Display` tabular live throughput (`MB/s ↓` / `MB/s ↑`), active node latency pill, and kernel RAM pill sit above a full-width, borderless DPR-crisp **Wavy Activity Horizon** GPU Canvas (dual smooth download/upload curves rendered with soft spike smoothing and Fritsch-Carlson monotone cubic splines for zero baseline overshoot, smooth Y-axis scale easing, right-edge sample glide, and `0fps` idle settle; includes soft tonal gradient fill, session upload/download totals, and `1m` / `5m` window chips; holds `TelemetryKind::Traffic` lease).
   - *Shape-morphing takeover pills & mode group*: Side-by-side sculptural oversized **`HeroTogglePill`** controls for `System Proxy` and `TUN` that morph between full pills (off) and `20px` rounded rectangles (`PrimaryContainer`, filled icon, live status pill) when active; both reflect the real OS proxy / kernel TUN device state read back by `verve-core` (never just saved intent; guard-paused states or TUN startup failures surface via status pills and actionable errors rather than explanatory subtext). Below them, a centered **`Connected ButtonGroup`** (`Rule` / `Global` / `Direct`) provides spring corner-radius morphing. Terminal proxy quick-copy (`PowerShell` / `Bash` / `Zsh` / `Fish` / `CMD` / `Nushell`, with loopback vs. detected LAN IP toggle when `Allow LAN` is enabled) is directly reachable from the bottom Floating Action Dock and Kernel quick menu.
   - *2-row segmented containment summary (`24dp` outer / `4dp` inner)*:
     - Row 1 (Active Profile): Active profile switcher, source badge, used/total quota & expiry, one-click refresh (morphing `LoadingIndicator` in flight), and a `WavyQuotaBar` (`ProgressShape::Wavy`) with calm continuous wave motion enabled for the active profile (pausing automatically when unfocused or under reduced motion).
     - Row 2 (Mode-aware Primary Outbound): Displays the primary proxy group's active exit node, protocol tag, latency pill, and single-node probe button (tracks the first visible profile-ordered group in Rule mode, switches to `GLOBAL` in Global mode, and shows a concise Direct row with quick switch back to Rule mode in Direct mode); clicking the row smoothly expands an inline node quick-switch chip panel.
2. **Proxies**:
   - *Conditional guards & mode filtering*: Preserves the Global-mode-on-`DIRECT` warning banner; preserves subscription `proxy-groups` declaration order (via `GLOBAL.all`) and filters by proxy mode (hides `GLOBAL` in Rule mode, focuses `GLOBAL` in Global mode, shows a borderless empty state with one-click switch to Rule mode in Direct mode).
   - *Group chip selector & collapsible search*: Horizontal `ChipGroup` selects proxy groups (displaying group name, node count, strategy kind, pinned-node indicator, and unfix action), paired with a group latency test button and a 7-shape morphing `LoadingIndicator` while testing. Toggling Search in the bottom Floating Action Dock reveals a pill `SearchBar` (default case-insensitive fuzzy search over node names and protocols).
   - *Segmented containment node stack & virtualized list*: Nodes render in a `24dp` outer / `4dp` inner segmented containment stack (selected node morphs corners and highlights in `PrimaryContainer` with a filled check emblem), displaying node name, core protocol + UDP pill, color-coded tabular latency pill, and single-node test button. The underlying flattened virtual list builds only visible rows, caching layout by topology, search, sort, column metrics, and collapsed state while repainting only latency badges on updates. In-flight nodes show a pending/morphing `LoadingIndicator` state and disable duplicate test triggers; groups sorted by latency preserve their order until the group test completes. Group tests use the group's configured `url` (falling back to the settings default) and stream each node's result as soon as it arrives.
   - *Floating Action Dock & Proxy Providers sheet*: Bottom floating dock provides Search toggle, Test All, Sort toggle (Default / Latency / Name), Locate Active Node, and the floating **Proxy Providers** `SideSheet` (provider node counts, traffic/expiry with wavy progress bars, health check, pending latency badges, and manual refresh).
3. **Profiles**:
   - *Pill import bar & compile banners*: Single-row pill `SearchBar`-styled URL import bar (paste or enter URL + Import, supporting `clash://` / `clash-verge://` deep links). Compile failure and skipped-override warning banners (`ProfilesSlice::last_compile_diagnostic`, `ProfilesSlice::last_compile_skipped`) appear above the list while the active profile keeps running without skipped overrides.
   - *Segmented containment profile stack with inline disclosure*: Profiles render in a `24dp` outer / `4dp` inner segmented containment list (active profile highlighted in `PrimaryContainer` with filled icon), showing hostname-only URL redaction, source pill, `Merge` / `Script` badges, auto-update interval, relative update time, last refresh failure indicator, `ProgressShape::Wavy` quota bar & expiry (calm wave motion enabled only on the active profile card and active detail sheet; inactive profiles stay static at `0fps`), one-click refresh (morphing `LoadingIndicator`), and Override Workbench button. Clicking a row expands inline actions (Activate, Edit Overrides, Metadata `SideSheet`, read-only Profile Details `SideSheet`, Copy URL, Open Homepage when `profile-web-page-url` is present, Open External, Move Up/Down, and Delete with lightweight confirmation).
   - *Floating Action Dock & floating `verve-editor` `SideSheet`*: Bottom floating dock provides Paste URL, New / Import Local (`SideSheet`), Global Overrides (`SideSheet`), and Update All. The localized native `verve-editor` floating `SideSheet` (with unsaved-changes confirmation guard) hosts Raw YAML, Profile Merge/Script, Global Merge/Script, and read-only runtime preview (`active.yaml`). Merge and Script tabs include a **Test run** button (`ProfileCommand::TrialOverride`, morphing `LoadingIndicator` while compiling) whose collapsible bottom diagnostics and QuickJS `StageLog` console panel lists per-key top-level diffs (added / removed / changed, list and map counts), ignored changes to app-controlled fields, and other failed/skipped overrides (warning chips, non-navigable).
4. **Activity**:
   - *Connected tabs & strict RAII `TelemetryLease`*: Top **`Connected ButtonGroup`** switches between `Connections`, `Rules`, and `Logs` (with live counts) alongside contextual filter `ChipGroup`s—only the active tab holds its RAII `TelemetryLease` (`TelemetryKind::Connections` or `TelemetryKind::Logs`; `Rules` holds no stream lease). A collapsible pill `SearchBar` toggles from the bottom Floating Action Dock.
   - *Connections*: Active vs. Closed (200-item ring) and protocol (`All` / `TCP` / `UDP`) filter chips with inline rate/count stats; virtualized segmented containment list / responsive table (auto-hiding secondary columns on narrow viewports, sorted/filtered off-thread in `TelemetryHub`) showing protocol tonal pill, monospace host, chain, rule, process, tabular speed, and total traffic. Clicking a row opens the floating `ConnectionDetailSheet` (full chain, src/dst, process path, sniff host, one-click **Add Quick Rule** writing into `verve-compiler`'s Quick Rules stage so it survives subscription refreshes, and Close connection); Floating Action Dock exposes Filter, Pause/Resume, and Close All (with confirm).
   - *Rules*: Target-policy filter chips and effective rule count pill; virtualized segmented containment rows (type pill, monospace payload, policy tonal pill) with click-to-copy and one-click jump to matching proxy groups; floating `SideSheet`s for **Quick Rules** management (view, add, delete) and **Rule Providers** (single/batch update); Floating Action Dock exposes Filter, sheet triggers, and Refresh Rules.
   - *Logs*: Severity filter chips (`All` / `Debug` / `Info` / `Warn` / `Error`) and count pill; virtualized reverse-chronological monospace log stream nestled in a recessed `SurfaceContainerLowest` well (`24dp` container radius, `SurfaceContainerLow` rows with level tonal pills and click-to-copy); Floating Action Dock exposes Filter, Pause/Resume, Clear, and Export Logs.
5. **Settings**:
   - *Connected category tabs & store notices*: Centered **`Connected ButtonGroup`** selects `Network`, `Kernel`, `General`, and `Maintenance`. Warning banners (`SettingsSlice::store_notices`) remain above all categories when `settings.toml` / `local.toml` was restored from a backup (naming the backup and moved file path) or opened read-only because a newer Verve wrote it.
   - *Segmented containment forms & progressive disclosure*: Settings group into `24dp` outer / `4dp` inner segmented containment lists (`SwitchTile`, `ChoiceTile`, inline field rows) with zero explanatory micro-copy. Secondary sub-forms collapse cleanly when disabled (System Proxy Guard interval, DNS override curated form, Global Hotkeys interactive keystroke recorder with `Record` / `Esc` / `Clear`, and External TCP controller). Complex workflows open in floating modal `SideSheet`s: DNS raw YAML editor (with unsaved-changes guard), DNS Query & Cache Flush (`A`/`AAAA`/`CNAME`/`TXT`/`MX`/`HTTPS` resolution and FakeIP/DNS cache flush), Active Runtime Preview, Local Encrypted Backup, WebDAV Sync & Snapshot History, Multi-Client Migration Import (launched from a right-hand client selector dropdown in Maintenance showing auto-detected installs, supporting folder browsing plus `.zip` backup selection for FlClash and Clash Mi), and Sanitized Diagnostics Preview.
   - *Bottom Floating Action Dock & About*: Bottom floating dock provides quick access to Open Config/Logs Folder, Export Sanitized Diagnostics, and Check Updates (opening the changelog Update Dialog with auto-check checkbox, Skip This Version, Remind Me Later, and Download/Install Update; Reset Defaults confirmation sits at the end of Data & Maintenance, while a minimalist About card anchors the bottom of Maintenance).
