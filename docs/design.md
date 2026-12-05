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
| **Maintenance**: Local encrypted backup/restore + WebDAV sync & history | **P1** | Powered by `verve-sync` (syncable domain only). |
| **Maintenance**: Import from Clash Verge Rev (profiles, Merge/Script, DNS, network, appearance/hotkeys) | **P1** | Read-only scan of CVR's data folder into selectable parts with notes; Verve's data is backed up before applying, and each part succeeds or fails on its own. |
| **Maintenance**: Open config/log dirs, sanitized diagnostics export, About section (app name, icon, GitHub repo, version, auto-check toggle, in-app update download/install, reset defaults) | **P1** | Grouped cleanly under Maintenance with a bottom About card; startup auto-check and manual check open a CHANGELOG Update Dialog with auto-check checkbox, Skip This Version, Remind Me Later, and Download/Install Update. |
| **Misc**: Auto-close connections on switch, auto log retention, default latency URL/timeout | **P1** | Folded into Kernel/Maintenance; eliminates catch-all "Misc" bucket. |
| Multi-core switcher (Mihomo / Alpha binary manager) | **Drop** | Bundle one vetted Mihomo build; power users may override path in `local.toml`. |
| Windows UWP loopback tool launcher | **Drop** | Obsolete Win10 workaround superseded by TUN mode. |
| Traffic tunnels manager (`TunnelsManager`) | **Drop** | Niche feature better expressed directly in Merge YAML. |
| Network interfaces viewer modal (`NetworkInterfaces`) | **Drop** | Included in diagnostic bundle instead of standalone UI. |
| 8-color manual HEX override + custom global font (`ThemeAdvanced`) | **Drop** | M3 dynamic seed schemes preserve contrast and visual harmony automatically. |
| Startup arbitrary shell script (`startup-script`) | **Drop** | High security risk outside proxy client scope. |
| Periodic background auto-delay polling (`auto_delay_detection`) | **Drop** | Creates needless traffic noise and risk of node rate-limiting. |

<a id="part-2-streamlined-product-and-ui-design"></a>

## Part 2: Streamlined product and UI design

### 1. Design principles

- **Native Material 3 Expressive**: Strictly use `gpui-material` semantic color roles (`SurfaceContainer*`, `PrimaryContainer`, `OutlineVariant`), typography scales, and shapes—never imitate Web/MUI drop shadows or ad-hoc colors.
- **Hierarchy & progressive disclosure over modal sprawl**:
  - Simple switches/selects → **inline on-page controls** (instant apply) using hairline `SwitchGroup` rows and `InlineFieldRow`, collapsing secondary forms (DNS, Global Hotkeys, System Proxy Guard interval) when disabled;
  - Details, structured forms, code editing → **slide-over `SideSheet`** layered strictly below the 40px `TitleBar`;
  - Destructive confirmations → **lightweight modal `Dialog`**;
  - **Never stack modals on top of modals.**
- **Live-data only & zero explanatory copy**: Every widget binds directly to a real `AppSnapshot` slice and `AppCommand` from `verve-core`, with concise scannable labels and borderless empty states.

### 2. Streamlined information architecture (8 pages → 5 pages)

```mermaid
flowchart LR
    Shell["Verve Window (40px TitleBar + 196px Collapsible NavigationRail)"]
    Shell --> P1["1. Overview"]
    Shell --> P2["2. Proxies"]
    Shell --> P3["3. Profiles"]
    Shell --> P4["4. Activity (Connections / Rules / Logs)"]
    Shell --> P5["5. Settings (Network / Kernel / General / Maintenance)"]
```

- **Navigation items (5)**: Overview, Proxies, Profiles, Activity, Settings.
- **Sidebar footer**: Compact live throughput (Down/Up) + 40px sparkline + kernel RAM (collapses cleanly to icon-only `NavigationRail` mode).
- **Titlebar controls**: Leading `ControlSize::Small` sidebar collapse toggle and brand icon; trailing Kernel Health indicator (hover shows kernel version and supervision mode).
- **Resident system tray**: Dynamic **Profiles** and **Primary Outbound** (with cached latencies; tracks the first visible Selector group in profile order under Rule mode, switches to `GLOBAL` under Global mode, and hides under Direct mode) submenus alongside proxy mode, System Proxy, TUN, a **More** submenu (Close All Connections, Copy Terminal Proxy Command, Restart Kernel, Update Current / All Profiles, Open Data / Logs Folder), and Quit. The tray icon reflects Idle / System Proxy / TUN / kernel error, and while the kernel runs the tooltip shows the current up/down speed (refreshed at most every 2 seconds).

### 3. Page specifications

1. **Overview**: Balanced 2-column responsive dashboard (collapses to 1 column on narrow windows) keeping the Live Traffic chart above the fold at `1080×720`:
   - *Network & Mode Control Card*: `Rule` / `Global` / `Direct` shrink-wrapped segmented control, `System Proxy` & `TUN` switches (with service readiness state; both reflect the live OS proxy / kernel TUN device read back by the core, never just the saved intent, and a TUN device that cannot be created stays OFF with an actionable error), compact 1-row Terminal Proxy copy bar (`Zsh` default on macOS, `PowerShell` on Windows).
   - *Active Profile & Quick Switch Card*: Active profile dropdown switcher, one-click refresh, quota bar & expiry, mode-aware primary proxy group active node & delay (first visible profile-ordered group in Rule mode, `GLOBAL` in Global mode).
   - *Live Traffic Card*: Instant throughput, session totals, smooth Canvas chart (`1m` / `5m`).
   - *Footer Status Strip*: Kernel version, mixed port, uptime, restart/start/stop controls, on-demand exit IP button.
2. **Proxies**:
   - Compact 1-row header: Mode switch + global filter + test all + Proxy Providers sheet button.
   - Collapsible group sections: Preserves subscription `proxy-groups` declaration order (via `GLOBAL.all`) and filters by proxy mode (hides `GLOBAL` in Rule mode, focuses `GLOBAL` in Global mode, shows direct empty state in Direct mode), with strategy badge, current node & delay, compact per-group sort menu/locate/test actions, and responsive auto-column node card grid (name, protocol + UDP tag, color-coded latency). Groups are flattened into header and node rows rendered by a virtual list, so only visible rows are built; the row layout is cached by topology, search, sort, column count, and collapsed groups, and latency updates only repaint badges. Nodes with a test in flight show a pending badge and disable their test buttons, and a group sorted by latency keeps its order until its test finishes.
3. **Profiles**:
   - Sleek 1-row import bar: URL field + clipboard paste import + `Import` (plus `clash://` / `clash-verge://` deep-link support), with `Update All`, `Global Overrides`, and `New / Import Local` in the 1-row header.
   - Responsive 2-column profile cards (`>= 960px`) with hostname-only URL redaction, click-to-activate, quota bar, expiry, relative update time, refresh button, and `⋯` overflow menu (including **Open Homepage** when `profile-web-page-url` is present).
   - Native localized `verve-editor` side sheet with embedded collapsible compiler diagnostics & QuickJS console panel (collapsed by default unless diagnostics/logs are present). Merge and Script tabs add a **Test run** button; its panel lists each changed top-level key (added / removed / changed, list and map item counts), ignored changes to app-controlled fields, and earlier overrides that were skipped. Diagnostics also list other overrides that failed and were skipped (warning chips, not jump targets); console lines are tinted by `StageLog` level.
   - When a background compile skipped failing overrides, a warning banner on the Profiles page lists them (`ProfilesSlice::last_compile_skipped`); the profile keeps running without them.
4. **Activity**:
   - Compact 1-row page header with `SegmentedControl` switching between `Connections`, `Rules`, and `Logs`—only the active tab holds its RAII `TelemetryLease`.
   - *Connections*: 1-row toolbar with inline counts/rates, unified active/closed virtualized table with responsive column hiding (`< 900px`), detail side sheet, quick-rule sheet, borderless empty state.
   - *Rules*: 1-row toolbar, virtualized list, search, copy, Rule Providers drawer.
   - *Logs*: 1-row filter toolbar with inline count pill, level filter, search, pause, clear, export, monospace stream, click-to-copy.
5. **Settings**:
   - Top horizontal category tabs (`SegmentedControl`: `Network`, `Kernel`, `General`, `Maintenance`) above full-width grouped inline forms with progressive disclosure (System Proxy Guard interval, DNS override form, and Global Hotkeys form stay collapsed when disabled). Complex sub-views (DNS raw YAML, Local Backup, WebDAV config & snapshot history, diagnostic preview, Clash Verge Rev import) open in scoped `SideSheet` drawers.
   - Warning banners above every category when `settings.toml` / `local.toml` was restored from a backup (naming the backup and where the unreadable file was moved) or opened read-only because a newer Verve wrote it (`SettingsSlice::store_notices`).
