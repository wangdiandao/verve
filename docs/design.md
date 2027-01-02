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
| Resident system tray & release GPU resources on window close | **P0** | Closing main window destroys the GPUI window; tray menu exposes Mode / SysProxy / TUN / Quit. Go to uses the main route registry and marks the current page until the window closes. |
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

All five pages share gutters that adapt to width and density. Overview, Profiles, and Settings use a 920 px maximum width. Proxies and Activity use 1080 px. Runtime alerts align with the current page. Narrow windows prioritize category names and primary actions, wrapping filters and metrics as groups. Short windows reserve space for headers, data, and bottom actions. Sheet actions can wrap. Overview groups transfer rates, the chart, totals and time controls in one panel. The status row omits unavailable readings.

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Proxy mode selector (`Rule` / `Global` / `Direct`) | **P0** | Primary control card on Overview. |
| System Proxy & TUN toggles + service status indicator | **P0** | Unified "Network Takeover" card showing active mode clearly. |
| Active profile summary (name, quota, expiry, refresh, quick switch) | **P0** | Inline dropdown switcher; removes separate "Switch Profile" modal. |
| Primary proxy group & active exit node quick switch | **P0** | One-click node switch and test directly from Overview. |
| Live traffic chart & session upload/download/RAM metrics | **P1** | Single clean chart card (`1m` / `5m` window). |
| One-click copy shell proxy env (`PowerShell` / `Bash` / `Zsh` / `Fish` / `CMD`) | **P1** | High-frequency developer utility placed directly in quick actions. |
| Exit public IP & geolocation lookup (on-demand + visible stale refresh) | **P2** | On-demand only (zero background polling; drop raw lat/lon fields); shared in `RuntimeSlice::exit_ip` across navigation, marked stale on routing changes, and re-probed once after a 1.5 s debounce only when Overview is mounted, the window is visible, and a prior result exists. |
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
| Group details | **P1** | The group header opens a live sheet with strategy, kernel selection, pin, resolved leaf and its last recorded latency and time. The sheet follows live selections and `dialer-proxy` references in order, marking unselected groups, missing targets, cycles and the 32-hop limit. This shows configuration dependencies, not an observed connection. The current probe target shows only the HTTP(S) origin, separately from past results. The sheet shows the connection policy for manual switches. With a resolved chain and a running kernel, enter an HTTP(S) address and press Enter or Test to probe it once through the selected node. Results show the node, origin, time and latency or failure separately from the default test. Cancel, closing the sheet or changing the chain discards the request and its result. |
| Proxy Providers inspection, health check & refresh | **P1** | Hosted in a slide-over drawer rather than stacked modals. |
| Clear fixed node on auto-select groups | **P2** | Compact action in group header menu. |
| Multi-hop routes | **P2** | In the visual editor, search static nodes and arrange 2 to 8 hops from entry through relays to exit. Rules and groups can select a named chain. Node details show live routes including read-only dynamic provider nodes. |
| Left/right toolbar placement toggle, group icon toggle, right-side jump rail | **Drop** | Excessive layout customization; keep one clean responsive layout. |

### 4. Profiles

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Top URL bar one-click remote subscription import | **P0** | With no profiles, Import subscription on Overview or Ctrl+3 opens Profiles with the URL field focused. Enter submits the URL. Escape in the empty field returns to Overview. Subscription quota and expiry headers are parsed automatically. Overview puts profile actions first when no profile is active. Palette commands focus the URL field or open the local profile sheet. After confirmed first activation, the notification links to Overview. In direct mode, a privileged service repair notice leaves the start action available when TUN is off. |
| Create local profile / import local YAML file | **P0** | Unified "New / Import" side sheet. |
| Profile cards: activate, quota progress, expiry, updated time, refresh, delete | **P0** | Clear active indication and lightweight delete confirmation. |
| Update all subscriptions & scheduled auto-update interval | **P1** | Background scheduler; failed updates preserve active config with clear diagnostics. |
| Edit profile metadata (name, URL, interval, proxy-update toggle, UA/timeout) | **P1** | Side sheet with common fields visible and advanced HTTP options collapsed. |
| Native code editing (Raw YAML / Profile Merge & Script / Global Merge & Script) | **P1** | Powered by `verve-editor` (YAML/JS highlighting, Mihomo completions, inline preflight diagnostics). |
| Read-only runtime config (`active.yaml`) preview & open in external editor | **P1** | Essential for inspecting merged output. |
| Script console log viewer | **P1** | Embedded bottom panel inside the script editor sheet—no separate global modal. |
| Merge / Script **Test run** with per-key change summary | **P1** | Runs an unsaved draft against the configuration just before that override (`ProfileCommand::TrialOverride`); nothing is saved. |
| Copy subscription URL & reorder profiles | **P2** | Lightweight card overflow actions. |
| Visual profile editing | **P1** | Switch between forms and YAML on the raw profile tab. Nodes, groups, rules and both provider kinds share one draft with creation, editing, deletion, list ordering, reference checks and undo. Return to YAML to validate and save. |
| Batch multi-select & batch delete modal | **Drop** | Personal setups typically hold 1–5 profiles; single-card delete suffices. |
| Subscription QR codes | **P2** | Choose a local image and confirm the decoded origin before importing. Remote profile details require confirmation before displaying a code. Closing the sheet releases it. |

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

#### Connection routing and scoped disconnect

Connection details show the rule, rule source and proxy chain reported for that connection. Only an explicit rule-set match identifies a source. Historical sources without evidence appear as “Unknown”. After submitting a connection rule, the sheet compares the original rule and chain to a new connection to the same destination. Users can close only the original connection or undo the insertion or reactivation. Profile changes and stale kernel revisions suspend attribution. “View same destination” returns to live connections and uses `host:` to match the displayed destination exactly across protocols (sniffed host, original host, then destination IP) so users can compare new connections.

During search, protocol filtering or pause, the active list offers “Disconnect matching” and confirms the count. Results distinguish closed, gone, failed and skipped after a kernel change. The unfiltered live list retains “Close All”.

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

### 8. Service endpoint checks

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| Service endpoint checks | **P2** | Check several public hosts on demand over the system route or a group’s resolved node. Show hosts, route, time and evidence. Service access remains undetermined. No history is retained. |

### 9. Settings (formerly 36 rows + 20+ modals)

| Audited Feature | Tier | Rationale & Handling |
| --- | :---: | --- |
| **Network**: System proxy (fixed or external PAC) + Bypass list + Proxy guard | **P0** | Inline/sheet controls; **drop** PAC script editor and embedded PAC HTTP server. |
| **Network**: TUN mode (`Stack`: `mips` / `mixed` / `system` / `gvisor`, `Auto Route`, `Strict Route`, `Disable System Proxy on TUN`, `DNS Hijack`, `MTU`, exclude CIDRs) | **P0** | Curated high-signal fields with low-latency defaults (`mips` stack, `strict-route: false`, `auto_disable_sysproxy_on_tun: true`, `mtu: 1500`) and a warning banner with one-click disable when both TUN and System Proxy are active. |
| **Network**: Privileged service install/uninstall/status (Linux `setcap` helper) | **P0** | Clear status tile and single-step elevation flow. |
| **Network**: `mixed-port`, `allow-lan`, `IPv6` | **P0** | Single mixed port covers 99% of setups; **drop** 8-field legacy HTTP/SOCKS/Redir/TProxy port matrix. |
| **Kernel**: Unified delay, TCP concurrent (`tcp-concurrent`), domain sniffing (`sniffer`: `auto` / `on` / `off`), process matching (`find-process-mode`: `strict` / `always` / `off`), auto-close connections, default latency probe URL/timeout (`http://cp.cloudflare.com/generate_204`, `10000 ms`, with a **Reset to Default** action), log level, GeoData update (works even while stopped) + GeoData auto-update schedule (`0` / `3` / `7` [default] / `14` / `30` days), runtime config preview, restart | **P1** | Direct controls in Kernel category (`tcp-concurrent` and `auto_close_connections` default to `true`, with zero-reload `PATCH /configs` for `tcp-concurrent`; domain sniffing defaults to `auto` as a top-level kernel `ChoiceTile` instead of hiding inside DNS override; `find-process-mode` defaults to `strict`; GeoData auto-update sits as a single-row `ChoiceTile` in the Runtime card with live progress linked to the top-bar kernel button and a pending-restart banner if Windows `mmap` locks defer replacement). |
| **Kernel**: DNS override (Fake-IP/Redir-Host, `respect-rules`, core nameservers, Fallback, Hosts + raw YAML mode) | **P1** | Compact curated form (merge semantics preserving profile DNS policies/tuning, with an informational banner when active profile defines provider DNS policies) + raw YAML toggle; **drop** 20+ fragmented inputs. |
| **Kernel**: External TCP controller (address / secret / CORS) | **P2** | Off by default inside Advanced. Remote panels can stage an exact origin and copy saved connection details separately. Panel URLs never include the controller secret. |
| **Maintenance**: Local encrypted backup/restore + WebDAV sync & history + Reset default settings | **P1** | Powered by `verve-sync` (syncable domain only); Reset Default Settings (with destructive confirmation) sits at the end of the Data & Maintenance section. |
| **Maintenance**: Import from other Clash/Mihomo clients (Clash Verge Rev, Clash Party / Mihomo Party, Sparkle, Clash Nyanpasu v1 & v2, Clash Verge, FlClash, Clash for Windows, Clash Mi, GUI.for.Clash) | **P1** | Client dropdown in Maintenance (marking auto-detected installs) opens a read-only scanner for data folders (plus `.zip` backups for FlClash / Clash Mi) into selectable parts with compatibility notes (including `tcp-concurrent` without overwriting Verve's default when absent, and preserving Verve's default latency probe URL/timeout instead of importing untouched source-client defaults); Verve backs up its own data before applying, and each part succeeds or fails on its own. |
| **Maintenance**: Open config/log dirs, sanitized diagnostics export, About section (app name, icon, version, update status, auto-check toggle, in-app update download/install, GitHub repo) | **P1** | Grouped cleanly under Maintenance with a minimalist bottom About card (brand/version/update row, automatic update check switch, and a dedicated GitHub repository row; omits persistent "Skipped" badges and clears stale `skipped_update_version` values after upgrading); startup auto-check and manual check open a CHANGELOG Update Dialog with auto-check checkbox, Skip This Version, Remind Me Later, real-time download speed & ETA readouts, localized categorized error banners (with collapsible raw error details), and Download/Install Update. |
| **Misc**: Auto-close connections on switch, auto log retention, default latency URL/timeout | **P1** | Folded into Kernel/Maintenance; eliminates catch-all "Misc" bucket. |
| Multi-core switcher (Mihomo / Alpha binary manager) | **Drop** | Bundle one vetted Mihomo build; power users may override path in `local.toml`. |
| Windows UWP diagnostics | **P2** | Search apps in Network & Takeover, inspect local proxy and loopback state, confirm a single change, verify it and allow reversal. |
| Traffic tunnels manager (`TunnelsManager`) | **Drop** | Niche feature better expressed directly in Merge YAML. |
| Network interfaces viewer modal (`NetworkInterfaces`) | **Drop** | Included in diagnostic bundle instead of standalone UI. |
| 8-color manual HEX override + custom global font (`ThemeAdvanced`) | **Drop** | M3 dynamic seed schemes preserve contrast and visual harmony automatically. |
| Startup arbitrary shell script (`startup-script`) | **Drop** | High security risk outside proxy client scope. |
| Periodic background auto-delay polling (`auto_delay_detection`) | **Drop** | Creates needless traffic noise and risk of node rate-limiting. |

<a id="part-2-streamlined-product-and-ui-design"></a>

## Part 2: Streamlined product and UI design (Editorial Sanctuary)

### 1. Design principles

- **Native Material 3 Expressive (Editorial Sanctuary)**:
  - **Expressive spring motion (`MotionScheme::Expressive`)**: Enables `gpui-material`'s expressive spring physics throughout—Spatial springs with natural overshoot for position, size, corner radius, and shape morphs (Fast / Default / Slow), paired with critically damped Effects springs for color, opacity, and tonal elevation. Top-level destinations use fade-through transitions, peer tabs use shared-axis transitions, and expandable rows or detail drawers use container-transform transitions; all disclosure sections use native `gpui_material::Collapsible` for smooth two-way expand/collapse transitions, async action buttons standardize on `Button::loading` (`ButtonLoadingStyle::Expressive`), and `ConfirmDialog` / `ModalDialog` preserve clean spring exit animations matching `SideSheet`. OS Reduce Motion preferences automatically fall back to Effects fades alongside strict `0fps` idle hygiene.
  - **Tonal surface ladder over nested 1px border boxes**: Replaces bordered card grids with `gpui-material`'s full M3 tonal plane stepping (`Surface` base window canvas, `SurfaceContainerLowest` recessed log/code/data wells, `SurfaceContainerLow` resting segmented rows, `SurfaceContainer` default modules, `SurfaceContainerHigh` floating pill nav track, search pills, and floating `SideSheet`s, `SurfaceContainerHighest` borderless elevated floating overlays at `Elevation::Level3` and high-contrast pills) driven by `DynamicVariant::Expressive` (`Spec2025`) dynamic seed color schemes, eliminating nested `1px` border boxes and dock outlines.
  - **Segmented containment rhythm & interactive shape morphing**: Grouped lists follow M3 Expressive **Segmented Containment** (`ListSection` with `ListVariant::Segmented`, `24dp` outer corners, `4dp` inner touching corners on `SurfaceContainerLow`) with full-row clickability and keyboard roving focus, spring-morphing corners on hover, selection, or expansion (`18–22dp` or pill) while shifting active items to `PrimaryContainer`. Interactive buttons, `Connected ButtonGroup` controls, and hero toggle pills morph corner geometry on state change; `gpui-material-symbols` variable-axis icons switch from outlined to filled (`.filled(true)`) on active states.
  - **Emphasized typography contrast & readability floor**: Uses `gpui-material` `TypeRole` scales (`Display` / `Headline` / `Title` / `Body` / `Label`) with tabular numerals to contrast primary live telemetry against secondary controls, enforcing a strict minimum readable font size of `>= 12px` everywhere.
- **Strict Material 3 Content Design — zero-instruction-text policy**:
  - **Ban light-gray explanatory micro-copy & inline manuals**: Never place dim explanatory sentences or usage prose beneath headers, toggles, or section cards. Single-line UI copy stays scannable, verb-first, sentence case, and free of trailing periods.
  - **Guide via visual affordance & progressive disclosure**: Communicate state through tonal container shifts, filled vs. outlined icon weight, live tabular metrics, and semantic pills; expose icon labels, diagnostics, and advanced definitions on demand via hover plain/rich tooltips, `Collapsible` panels, or floating `SideSheet`s.
  - **Clear feedback hierarchy, never stacked modals**:
    - Simple switches, choices & numeric controls → **inline segmented rows** (`ListSection` + `SwitchTile`, `ChoiceTile`, `NumberInput`, `SliderTile`, `ColorPicker`) whose secondary sub-forms collapse smoothly via `gpui_material::Collapsible` (System Proxy Guard interval, DNS override form, Global Hotkeys recorder, External TCP controller);
    - Compile diagnostics, skipped-override notices & store warnings → **native `Banner`**;
    - Transient confirmations & peripheral errors → **Snackbar** (with optional single action verb; errors raised while the window is closed stay in a bounded ring buffer and replay de-duplicated on reopen);
    - Detail inspection, structured forms, code editing, and provider lists → **floating rounded modal `SideSheet`** (`SheetPlacement::Floating`);
    - Destructive confirmations & lightweight prompts (delete profile, reset defaults, close all connections) → **modal `ConfirmDialog` / `ModalDialog`** preserving clean exit animations;
    - Borderless empty states (`EmptyView`) pair a non-interactive expressive Material polygon (`SoftBurst`) tonal icon container and a brief neutral state tagline with a distinct action button.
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

- **Top Expressive Navigation Bar & Command Palette (zero left sidebar)**: Replaces the collapsible left `NavigationRail` and sidebar traffic pod, freeing **100% horizontal canvas width** for a centered, generous-margin editorial flow that adapts cleanly to narrow viewports while preserving `Ctrl+1`..`Ctrl+5` keyboard navigation and adding native **`gpui_material::CommandPalette` (`Ctrl+K`)** for keyboard-first navigation, mode switching, System Proxy / TUN toggles, terminal proxy quick-copy, kernel restart, and theme toggle:
  - Open the command palette with Ctrl+K or the search icon beside the settings categories. Settings appear first on this page. Search by English or Chinese field names or aliases. Press Enter to bring the matching control into view and focus it. When system proxy guard or DNS overrides are off, their dependent fields lead to the corresponding switch. Navigation preserves settings drafts and respects the sheet close confirmation.
  - *Leading brand slot*: Clean Verve brand emblem (collapses the brand label on narrow viewports).
  - *Centered floating pill destination switcher*: Five-destination switcher (`Overview`, `Proxies`, `Profiles`, `Activity`, `Settings`) on `SurfaceContainerHigh` with a spring-animated `PrimaryContainer` active pill indicator and filled active `gpui-material-symbols` icons.
  - *Trailing compact Kernel `SplitButton` pill & native window controls*: The primary segment shows a live status dot—switching to a compact `MorphLoader` while starting, restarting, or downloading GeoData—and a concise kernel status label (e.g., `Running` / `内核运行中`, without repeating the mixed port; hover tooltip surfaces kernel version, supervision mode, GeoData download progress, or previous-revision fallback; clicking restarts/controls the kernel); the trailing rotating chevron opens a quick menu (Start/Stop/Restart Kernel, Check Exit IP, Copy Terminal Proxy, Light/Dark quick toggle) next to native `TitleBar` window controls.
- **Contextual Bottom Floating Action Dock (`ToolbarPlacement::Floating`) & dirty-save bar**: A centered borderless pill toolbar using tonal elevation (`Elevation::Level3`, removing the outer `1px` border) anchored above the bottom edge of the canvas, supporting scroll-driven auto-hide/reveal (`ToolbarScrollBehavior`) on scrollable data pages (`Proxies`, `Profiles`, `Activity`):
  - Overview: omits the bottom floating dock (mode switch, Exit IP, terminal proxy copy, and kernel controls live directly on the canvas and top bar, giving the Wavy Activity Horizon extra vertical breathing room);
  - Proxies (auto-hides on scroll): streamlined to global actions—Search toggle, Test All, and Proxy Providers sheet;
  - Profiles (auto-hides on scroll): Paste URL, Global Overrides workbench, Update All;
  - Activity (auto-hides on scroll): Search toggle (`Ctrl+F`), Pause/Resume stream, plus tab-specific action (Connections: Close All / Rules: Refresh Rules / Logs: Export Logs);
  - Settings: contextual bottom floating **dirty-save bar** (**Discard** / **Save & Apply**) that springs up only when form changes are unsaved. Switching categories retains drafts. Leaving Settings with unsaved changes in any category requires confirmation, including navigation through the command palette, tray or shortcuts. The dialog names the affected categories. Cancelling keeps the current page and drafts.
- **Floating modal `SideSheet`, interactive overlay scrollbars & global overlays**: Secondary drawers use `SheetPlacement::Floating` rounded modal sheets with `Default Spatial` spring slide-in and soft scrim backdrop (never stacked modals), and `ConfirmDialog` / `ModalDialog` preserve matching exit animations. Scrollable pages and sheets mount zero-layout-width native `gpui-material` Material 3 interactive scrollbars (`gpui_material::Scrollbar`: auto-hide on idle, reveal on scroll, hover width expansion, drag/track jump, automatic RTL placement, and reduced-motion/hidden-window 0fps guards). Preserves global crash notice banners, runtime alert banners (service repair with exact `ServiceDriftReason` guidance / portable one-click Switch to Direct Mode / kernel restart / open settings), `CommandPalette`, changelog `UpdateDialog`, and `SnackbarHost`.
- **Resident system tray**: Closing the main window destroys the GPUI window and releases GPU resources while the kernel and tray remain active. The tray provides dynamic **Profiles** and mode-aware **Outbound / Proxy Nodes** submenus (with cached latencies; tracks all visible `Select` groups in subscription order under Rule mode—keeping a single top-level submenu when 1 group exists and grouping 2+ groups inside a single top-level **Proxy Nodes** submenu to prevent root-menu bloat, falling back to the first visible group if no `Select` group exists—switches to `GLOBAL` under Global mode, and hides under Direct mode, enforcing a `<= 400` total dynamic item quota with adaptive per-group node caps, active-node preservation, and accurate omitted-item counts), alongside proxy mode, System Proxy, TUN, promoted top-level **Copy Terminal Proxy Command** and **Restart Kernel** actions, a **More** submenu (Close All Connections, Update Current / All Profiles, Open Data / Logs Folder), and Quit. Delay-only menu rebuilds are suppressed during batch delay testing (flushing once on completion, with a 1.5 s trailing-edge throttle otherwise), native Win32/macOS trays retain 16 menu generations and coalesce same-frame updates, left-clicks use a 350 ms double-click debounce (clamped to `<= 400 ms` from `GetDoubleClickTime` on Windows) and activate occluded windows instead of hiding them, the tray icon reflects Idle / System Proxy / TUN / kernel error, and while the kernel runs the tooltip shows the current up/down speed (refreshed at most every 2 seconds).

### 3. Page specifications

1. **Overview**: Centered single-column editorial flow; removing the redundant bottom `FloatingActionDock` gives the typographic hero, expanded full-width wavy traffic horizon (`~108px`), and primary takeover toggles generous vertical breathing room above the fold at `1080×720`:
   - *Conditional safety banners*: Preserves the previous-revision fallback banner (`running_previous_revision`) and the Global-mode-on-`DIRECT` warning banner (with one-click **Choose Proxy** and **Switch to Rule Mode**).
   - *Typographic hero & full-width Wavy Activity Horizon*: Top status row showcases `SoftBurstEmblem` as the live kernel emblem followed by a clean typographic `·`-separated metadata line (kernel version, `:mixed_port`, uptime, RAM), reserving tonal pills strictly for interactive Exit IP (morphing 7-shape `LoadingIndicator` while probing; displays compact IP, location, and proxy/direct tag inline with single-line overflow truncation so the status row never wraps, while a rich hover tooltip surfaces full location, ISP/ASN, and refresh hint) and service status. Directly on `Surface`, giant emphasized `Display` tabular live throughput (`MB/s ↓` / `MB/s ↑`)—rendered with `tnum` uniform tabular digit cells, directional per-digit rolling transitions with smooth width and cross-unit glides, and an anchored minimum download width so the upload readout never jitters horizontally (guarded by `reduce_motion` and window-inactive checks with `0fps` idle settle)—sits alongside the active node latency pill above a full-width, borderless DPR-crisp **Wavy Activity Horizon** GPU Canvas (`~108px` tall; dual smooth download/upload curves rendered with soft spike smoothing and Fritsch-Carlson monotone cubic splines for zero baseline overshoot, smooth Y-axis scale easing, continuous constant-velocity oscilloscope scrolling with adaptive phase catch-up to eliminate per-tick start-stop stutter, and `0fps` idle settle; includes soft tonal gradient fill, session upload/download totals, and `1m` / `5m` window chips; holds `TelemetryKind::Traffic` and `TelemetryKind::Memory` leases).
   - *Shape-morphing takeover pills, mode group & inline terminal proxy copy*: Side-by-side sculptural oversized **`HeroTogglePill`** controls for `System Proxy` and `TUN` that morph between full pills (off) and `20px` rounded rectangles (`PrimaryContainer`, filled icon, live status pill) when active; both reflect the real OS proxy / kernel TUN device state read back by `verve-core` (never just saved intent; guard-paused states or TUN startup failures surface via status pills and actionable errors rather than explanatory subtext, and toggling TUN when `verve-service` is missing or drifted opens a concise `ConfirmDialog` that completes service install/repair + TUN activation in one confirmation + one UAC). Below them, a **`Connected ButtonGroup`** (`Rule` / `Global` / `Direct`) provides spring corner-radius morphing, paired inline alongside the controls/header strip with the **Terminal Proxy quick-copy `SplitButton`** (`PowerShell` / `Bash` / `Zsh` / `Fish` / `CMD` / `Nushell`, exporting `http_proxy`, `https_proxy`, `all_proxy`, and `no_proxy=localhost,127.0.0.1,::1` with loopback vs. detected LAN IP toggle when `Allow LAN` is enabled; selected shell persists in `local.toml` `terminal_shell` and is shared across Overview, Titlebar menu, `CommandPalette`, and System Tray).
   - *2-row segmented containment summary (`24dp` outer / `4dp` inner)*:
     - Row 1 (Active Profile): Active profile switcher, source badge, used/total quota & expiry, one-click refresh (native `Button::loading` expressive state), and a `WavyQuotaBar` (`ProgressShape::Wavy`) with calm continuous wave motion enabled for the active profile (pausing automatically when unfocused or under reduced motion).
     - Row 2 (Mode-aware Primary Outbound): Displays the primary proxy group's active exit node, protocol tag, latency pill, and single-node probe trigger (tracks the first visible profile-ordered group in Rule mode, switches to `GLOBAL` in Global mode, and shows a concise Direct row with quick switch back to Rule mode in Direct mode); clicking the row smoothly expands an inline node quick-switch chip panel via `Collapsible` (showing up to 24 nodes with the active node pinned first without duplication whenever the group has >24 nodes and the selected node falls past index 24, plus a bottom one-click **Test Group** action button alongside **All Proxies**).
2. **Proxies**:
   - *Conditional guards & mode filtering*: Preserves the Global-mode-on-`DIRECT` warning banner; preserves subscription `proxy-groups` declaration order (via `GLOBAL.all`) and filters by proxy mode (hides `GLOBAL` in Rule mode, focuses `GLOBAL` in Global mode, shows a borderless `EmptyView` with a `SoftBurst` icon container and one-click switch to Rule mode in Direct mode).
   - *Group strip & `Collapsible` inline search with quick filter chips*: Horizontal group strip with smooth scrolling and subtle edge fade cues selects proxy groups and tracks scroll position (displaying group name, node count, strategy kind, pinned-node indicator, and unfix action), paired with inline group controls (sort, locate active node, and group latency test button using native `Button::loading` with `ButtonLoadingStyle::Expressive`). Toggling Search from the bottom Floating Action Dock or pressing scoped **`Ctrl/Cmd+F`** smoothly expands a native `Collapsible` container hosting `SearchBar::inline` (default case-insensitive fuzzy search over node names, protocols, `udp`, and `dialer-proxy`) with a single compact row of quick filter chips directly underneath (**Reachable**, **UDP**, dynamic Top 6 protocol chips shown when at least 2 protocols exist, plus a monospace match-count pill when filtering). While search or filter chips are active, the top group strip narrows to matching groups with their matched counts and clicking a group chip jumps directly to that group without clearing active filters.
   - *Segmented containment node stack & four-state click-badge latency probes*: Nodes render in a `24dp` outer / `4dp` inner segmented containment stack (selected node morphs corners and highlights in `PrimaryContainer` with a filled check emblem), displaying node name, core protocol + read-only `dialer-proxy` relay chip (with tooltip, edited in the profile workbench) + UDP pill, and a color-coded tabular **`LatencyBadge`** distinguishing four probe states (`Untested` `--`, `Measured` color-banded ms, `Timeout`, and `Error`) with subtle render-time staleness dimming (`> 30m`, zero background timers, `0fps` idle) and relative-time tooltips. **Clicking `LatencyBadge` directly triggers a single-node latency probe** (removing the redundant per-card speed `IconButton`), with smooth tonal background/badge color transitions and streaming delay fade-in. The underlying flattened virtual list builds only visible rows, caching layout by topology, search, filter chips, sort, column metrics, and collapsed state while repainting only latency badges on updates. In-flight nodes show a pending state and disable duplicate test triggers; groups sorted by latency (ranking `Measured` ascending, then `Untested`, then `Timeout`/`Error`) or filtered by reachability lock their order/membership until the active test batch completes. Group tests use the group's configured `url` (falling back to the settings default) and stream each node's result as soon as it arrives.
   - *Streamlined Floating Action Dock & Proxy Providers sheet*: Bottom borderless floating dock focuses on global actions (Search toggle, Test All, and the floating **Proxy Providers** `SideSheet` showing provider node counts, traffic/expiry with wavy progress bars, health check, pending latency badges, and manual refresh) with scroll-driven auto-hide/reveal (`ToolbarScrollBehavior`).
3. **Profiles**:
   - **Network binding**. Open the current network from the profile dock. Select one profile or remove the binding, then save. A new binding applies automatically. Refresh reads the interface type and binding again. Saving is disabled without a unique network. A change of network or binding during confirmation reloads the selection.
   - *Pill import bar, drag-and-drop YAML, & native `Banner` compile notices*: Single-row pill `SearchBar`-styled URL import bar (paste or enter URL + Import, supporting `clash://` / `clash-verge://` / `verve://` deep links without extra confirmation modals). Dropping a `.yaml` / `.yml` file onto the Profiles page opens the `NewLocalProfileSheet` in **Import File** mode with the file path pre-filled (non-YAML drops emit a localized hint). Successful remote, deep-link, or local imports automatically navigate to **Profiles**, temporarily highlight the new profile row, show a host-redacted toast with a one-click **Activate** action (or auto-activate immediately when no profile is active yet); importing a duplicate subscription URL surfaces an informational toast with a one-click **Update** action and highlights the existing profile row. When an import fails because the server returned a V2Ray share-link list (with detected node count) and the submitted URL does not already carry a `flag` or `target` query parameter, the inline error strip offers a compact one-shot **Retry with `&flag=clash`** action button (no explanatory subtext; never silently rewriting URLs). Compile failure and skipped-override notices (`ProfilesSlice::last_compile_diagnostic`, `ProfilesSlice::last_compile_skipped`) render as native **`Banner`** components above the list while the active profile keeps running without skipped overrides.
   - *Segmented containment profile stack with clean trailing actions*: Profiles render in a `24dp` outer / `4dp` inner segmented containment list where the active profile highlights in `PrimaryContainer` with a filled icon (removing the redundant `Active` pill), showing hostname-only URL redaction, source pill, `Merge` / `Script` badges, auto-update interval, relative update time, last refresh failure indicator, and `ProgressShape::Wavy` quota bar & expiry (calm wave motion enabled only on the active profile card and active detail sheet; inactive profiles stay static at `0fps`). Trailing actions stay clean—one-click refresh (`Button::loading`, emitting a distinct "already up to date (304)" toast on HTTP `304 Not Modified`), Override Workbench button, and a `⋯` overflow menu housing Metadata `SideSheet`, read-only Profile Details `SideSheet` (which includes a single compact **Last Fetch** row showing the final route, total duration, and `304` / failure pill with a hover tooltip detailing the sanitized fallback chain), Copy URL, Open Homepage when `profile-web-page-url` is present, Open External, Move Up/Down, and Delete with lightweight confirmation.
   - *Auto-hiding Floating Action Dock & `verve-editor` `SideSheet`*: Bottom floating dock adopts scroll-driven auto-hide/reveal (`ToolbarScrollBehavior`) for Paste URL, New / Import Local (`SideSheet`), Global Overrides (`SideSheet`), and Update All. Advanced network options in the Metadata `SideSheet` (proxy routing, custom `User-Agent`, `1..=300` s timeout, and an opt-in per-profile **Ignore TLS Certificate Verification** toggle—off by default with a warning tooltip and zero explanatory subtext, surfaced as a warning badge in the read-only Profile Details `SideSheet` only when enabled) and the bottom diagnostics/QuickJS `StageLog` console panel in the localized native `verve-editor` floating `SideSheet` (with unsaved-changes confirmation guard, hosting Raw YAML, Profile Merge/Script, Global Merge/Script, and read-only runtime preview `active.yaml`) both use native `Collapsible` for smooth expand/collapse transitions. Merge and Script tabs include a **Test run** button (`ProfileCommand::TrialOverride`, native `Button::loading`) listing per-key top-level diffs (added / removed / changed, list and map counts) with inline **App-controlled** / **Partially controlled** warning pills (tooltip detailing the owning settings category and effective value), inline non-blocking yellow editor warnings on Save / Validate / Test run (plus `[app-controlled]` annotations and passthrough Mihomo key completions for `geodata-mode`, `global-client-fingerprint`, and `keep-alive-*`), other failed/skipped overrides (warning chips, non-navigable), and severity-colored script output.
4. **Activity**:
   - *Connected tabs, top metrics/filter strip & `Ctrl+F` collapsible search*: Top **`Connected ButtonGroup`** switches between `Connections`, `Rules`, and `Logs` (with live counts)—strictly holding only the active tab's RAII `TelemetryLease` (`TelemetryKind::Connections` or `TelemetryKind::Logs`; `Rules` holds no stream lease). Protocol, Active/Closed, target-policy, and log-level filter chips move into the top metrics strip alongside live stats, replacing the cramped in-dock search input with a dock search toggle (`Ctrl+F`) that reveals a full-width top `Collapsible` + `SearchBar::inline` so the bottom dock stays compact and auto-hides on scroll (`ToolbarScrollBehavior`).
   - *Connections*: 4-mode toggle (`Active` / `By Process` / `By Domain` / `Closed` 200-item ring, reusing the single `TelemetryKind::Connections` lease with zero extra WebSocket streams) and protocol (`All` / `TCP` / `UDP`, hidden in aggregated stats modes) filter chips with inline rate/count stats in the top strip. In Active/Closed modes, a virtualized segmented containment list / responsive table (auto-hiding secondary columns `<960px`, sorted/filtered off-thread) shows protocol tonal pill, monospace host, chain, rule, process, tabular speed, and total traffic; clicking a row opens `ConnectionDetailSheet` (with `SelectableText`, one-click **Add Quick Rule**, and Close connection). In **By Process** / **By Domain** modes, 48px virtualized rows render monospace bucket labels (merging Windows process casing), primary policy tonal pills, active connection counts (hidden `<960px`), live throughput, and cumulative traffic with a compact `3px` proportional share bar (no heavy pie charts), supporting column sorting, `Ctrl+F` search, click/icon drill-down into matching connections, and row quick-rule creation (`QuickRuleSheet::from_candidates`); compact Floating Action Dock adapts between Active (Search, Pause/Resume, Close All with confirm), Stats (Search, Pause/Resume, Reset Statistics), and Closed (Search, Clear History).
   - *Rules*: Target-policy filter chips and effective rule count pill in the top strip (filter state preserved privately across route switches without retaining a `TelemetryLease`); virtualized segmented containment rows (type pill, monospace payload, policy tonal pill) with click-to-copy, one-click jump to matching proxy groups, and a **Locate Rule Provider** action on `RULE-SET` rows that opens and highlights the matching provider; floating `SideSheet`s for **Quick Rules** management (choose global or current profile, add, toggle, move up or down, delete, with the same scope choices in the connection composer). Empty scopes open the composer immediately. Populated scopes show saved rules and an expandable add button. The dock also opens **Rule Providers** (bounded-concurrency batch updates up to 4 with header `completed/total` progress, per-provider failure pills with error tooltips, relative update times with absolute hover tooltips, and summary toast); compact Floating Action Dock exposes Search (`Ctrl+F`), sheet triggers, and Refresh Rules.
   - *Logs*: `>=` threshold severity filter chips (`All` / `Debug` / `Info` / `Warn` / `Error`, automatically disabling levels below the kernel's configured `log_level`) and count pill in the top strip (filter state preserved privately across route switches while `TelemetryLease` drops to zero on unmount); virtualized reverse-chronological monospace log stream nestled in a recessed `SurfaceContainerLowest` well (`24dp` container radius, `SurfaceContainerLow` rows with level tonal pills, **`SelectableText`** enabled for partial text copying, plus row click-to-copy) that automatically soft-pauses when scrolling down away from the top and reveals a clickable **"N new logs"** pill to jump back to top and resume; compact Floating Action Dock exposes Search (`Ctrl+F`), Pause/Resume, Clear, and WYSIWYG filtered sanitized Export Logs.
5. **Settings**:
   - *Connected category tabs & store notices*: Centered **`Connected ButtonGroup`** selects `Network`, `Kernel`, `General`, and `Maintenance`. Native warning banners (`SettingsSlice::store_notices`) remain above all categories when `settings.toml` / `local.toml` was restored from a backup (naming the backup and moved file path) or opened read-only because a newer Verve wrote it.
   - *Native segmented forms, controls & `Collapsible` progressive disclosure*: Settings adopt native **`ListSection` (`ListVariant::Segmented`)** with `SwitchTile` and `ChoiceTile` for full-row clickability and keyboard roving focus with zero explanatory micro-copy. Appearance includes Light/Dark/System mode, a per-machine immediate **Interface density** selector (`Compact` / `Standard` / `Comfortable`, persisted in `local.toml`, driving `gpui-material`'s `Density` and `verve-ui-kit` container spacing), and native **`ColorPicker`** (presets, interactive picker, and HEX); numeric fields (`mixed_port`, proxy guard interval, `MTU`, delay timeout, WebDAV interval) use native **`NumberInput` / `SliderTile`**. Progressive-disclosure subsections collapse and expand smoothly via native **`Collapsible`** (System Proxy Guard interval, DNS override curated form, Global Hotkeys interactive keystroke recorder with `Record` / `Esc` / `Clear` supporting `F1`–`F24` and `Plus`, inline per-action registration error pills for startup/restore/save failures plus a one-time startup error toast on first window open and Windows-reserved / IME / in-app shortcut conflict warnings, and External TCP controller). Complex workflows open in floating modal `SideSheet`s: DNS raw YAML editor (with unsaved-changes guard), DNS Query & Cache Flush (`A`/`AAAA`/`CNAME`/`TXT`/`MX`/`HTTPS` resolution and FakeIP/DNS cache flush), Active Runtime Preview, Local Encrypted Backup (with inline one-click Undo Restore when a `pre-restore-*` safety snapshot is available), WebDAV Sync (displaying live in-memory sync/skip/retry/failure status pills and banners projected from `RuntimeSlice::webdav_sync_status` plus localized HTTP 507 / auth / timeout / TLS error categories) & Snapshot History (badging `-auto` snapshots pruned past 10 while leaving manual snapshots untouched, plus inline one-click Undo Restore), Local Safety Snapshots (`ListSection` row with one-click **Undo Restore** plus a scoped `480px` side sheet listing up to 5 `pre-restore-*` and 5 `import-*` snapshots without touching manual backups), Multi-Client Migration Import (launched from a right-hand client selector dropdown in Maintenance showing auto-detected installs, supporting folder browsing plus `.zip` backup selection for FlClash and Clash Mi), and Sanitized Diagnostics Preview (with a built-in **Connection Quality Self-Check** summarizing dual-takeover, TUN stack/`strict-route`, `auto-close`, `tcp-concurrent`, and heavy DNS fallback status, plus **`SelectableText`** enabled for partial text copying).
   - *Contextual floating dirty-save bar & About*: A contextual bottom floating **dirty-save bar** (**Discard** / **Save & Apply**) springs up only when form changes are unsaved. Maintenance groups Open Config/Logs Folder, Export Sanitized Diagnostics, Check Updates (opening the changelog Update Dialog with auto-check checkbox, Skip This Version, Remind Me Later, and Download/Install Update), and Reset Defaults confirmation at the end of Data & Maintenance, anchored by a minimalist **About** section featuring **`SoftBurstEmblem`** alongside version/update status, automatic update check switch, and dedicated GitHub repository row.

### Selecting profiles for migration

When multiple profiles are available the import sheet shows the selected count and individually selectable names. The category switch selects or clears all profiles. It follows the first selection and the last deselection. FlClash source statuses reflect the selection. Changing the path or rescanning clears the old plan and selection. Only results matching the current path and scan generation are accepted. Submission retains only selected profiles, their overrides and corresponding refresh jobs.

### Import routing changes

Expand Routing changes in the import preview to compare each selected cached profile with the output of declarative overrides. Nodes, groups, group members and rules show counts and equal-size changes. A badge marks reordered rules, missing caches, skipped Merge stages, compilation errors and excluded scripts. Toggling global overrides switches the comparison.

### FlClash import results

The scan and import report use the same grouped rows. A skipped composition has its own heading. Each reference keeps its original position and a localized status label. The view uses numeric identifiers and omits raw references. Eligible compositions show their ID and group and rule counts. Each starts off and requires all its sources to be selected.

### Quick rule conflict preview

Manual and connection-based additions show priority, duplicates, policy conflicts and shadowing for the selected profile. Global additions use the active profile for comparison. An enabled duplicate in the same scope cannot be submitted again. Disabled entries resume in place. An unavailable policy must be reselected. Other conflicts remain actionable for deliberate overrides. The manual composer accepts AND, OR and NOT conditions. The manual composer accepts RULE-SET. The summary prioritizes conflicts. Browse all matches in rule order, three per page. Locate overlapping rules, disable editable quick rules or adopt a conflicting policy from the preview. Inline, local and cached rule sets show the original reference and its priority for both full and partial coverage. Base rules carry the Base YAML label. When the current configuration cannot be verified, the preview shows Overrides only. Partial overlap identifies compound rules where only some branches are covered.

### Quick rule notes

Open Activity → Rules → Quick rules and select the edit button on a rule. Enter a single-line note and press Enter or Save. Saving an empty field clears the note. Cancel or change scope to discard the draft. Notes move with their rules and remain editable while disabled. Failed saves preserve the draft. Reordering, toggling, deleting and editing notes target the rule ID.

### Network check

Open Settings → Data & Maintenance → Diagnostics → Network check. Enter an HTTP(S) URL and press Enter or click Test. The sheet shows DNS, TCP, TLS and HTTP timings in order and distinguishes skipped stages, failures and timeouts. Cancel an active request or edit the URL to clear the results. Closing the sheet drops the input and request. The system route can traverse TUN and works with a stopped kernel.

### Takeover diagnostics

The sanitized diagnostic summary pairs requested and observed states for System Proxy and TUN. Status badges distinguish pending verification, repair, a stopped kernel and a mismatch. Opening diagnostics reads the latest observation without applying network settings.

### Node sources

Open Node sources from the profile card to review bindings. Choose a source, search its nodes and inline providers, select destination groups and optionally set an alias. All nodes follows additions and removals in the source profile. Like inline providers, it requires a group. Groups that include every provider stay selected. Dialer-only nodes need no group. Preview the final names and groups, return to edit or confirm to apply. Confirming the removal of the last binding restores the base profile.

### Usage history

Open usage history from the Activity connections dock. The local background recorder starts disabled. Turning on recording captures totals. While recording, independent switches allow recording process names and domains. Pausing retains history and revokes both permissions. Open Processes or Domains to view observed connection traffic by name within one hour or day. The arrows step between recorded intervals in that category. Unnamed and excess entries appear under Other. Only Totals offers CSV export. Clearing removes totals and both breakdowns.

Hourly and daily views label the start of each UTC bucket in local time and show upload, download and gaps. Refresh reads new totals. Clearing requires confirmation and preserves the recording preference. CSV preview freezes the displayed hourly or daily data and shows each interval in local time with exact upload bytes, download bytes and gap counts. The system save dialog creates a new CSV file with UTC Unix start seconds, period, upload bytes, download bytes and gaps in ascending time order. Canceling leaves files unchanged. Existing files are never overwritten.

### Rule fragments

Open fragments from the Rules dock in Activity. Select a profile to pause, reorder or unlink its references. The editor assigns a named fragment to multiple profiles. Deleting a fragment removes all its references. Preview lists profiles whose effective rules change. Returning to edit retains the draft until confirmation.

### Subscription update preview

Choose **Preview update** from a remote profile’s overflow menu. The sheet lists affected selections first, followed by changes to compiled proxies, groups, rules and DNS. Apply requires a completed preview. Dismissing discards the candidate. Direct, batch and scheduled refreshes keep their existing behavior.

### Subscription inbound review

A remote profile’s details sheet shows the requested inbound counts and an **Allow extra inbounds** switch when the source requests extra inbounds. Review targets the current profile. Disable repeated submissions during apply and show the confirmed state when it completes. The update preview flags extra inbounds pending approval.

### Subscription version history

New or changed unapproved inbounds pause scheduled updates on the profile card. Preview the pending permissions before refreshing manually to resume scheduling.
The remote profile menu opens a version history sheet ordered newest first. Each revision shows its local date, time and size. Confirm the selected timestamp before restoring. A status chip identifies suspended scheduling. The existing profile refresh action resumes updates.

### Local backup controls

The local backup sheet switches between Files and Schedule. Choose an interval and an independent passphrase to start with an immediate backup. Later interval changes can reuse the saved credential. The schedule also offers backup now, retry and disable. Restore opens the file form with the latest archive path filled in. The export action stays disabled for managed automatic archives. Enter the passphrase to review changes.

### Encrypted backup restore preview

Restoring a local backup or a WebDAV snapshot first checks the archive and previews changes. The confirmation groups profiles by addition, replacement and removal, and shows override file changes, the active profile and retained device settings. Cancelling discards the candidate. An incorrect passphrase, a corrupt archive or a compilation failure leaves the current configuration intact.
