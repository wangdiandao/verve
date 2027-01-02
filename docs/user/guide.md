# Verve user guide

English | [中文](guide.zh.md)

This guide covers the everyday workflow. See [Installing Verve](install.md) to get Verve onto your PC and the [FAQ](faq.md) when something doesn't work.

<a id="first-run"></a>

## First run

1. Start Verve from the Start Menu (or `verve-app.exe` in the portable folder).
2. On **Overview**, choose **Import subscription** or **New / Import Local**. You can also search for either action with Ctrl+K. Press Enter in the URL field to submit or Escape in an empty field to return to Overview.
3. Verve tries to activate the first validated profile. On success, open Overview from the notification. If activation fails, correct the profile and retry in Profiles or choose a different profile on Overview. If the kernel is stopped, choose **Start Kernel**.
4. On **Overview**, turn on **System Proxy** so browsers and most apps use Verve, or **TUN Mode** to capture all traffic.
5. Choose nodes on **Proxies** and switch between **Rule**, **Global** and **Direct** mode as needed.

Closing the window keeps Verve running in the system tray with a light background core. Right-click the tray icon and choose **Go to** to open Overview, Proxies, Profiles, Activity or Settings. A marker identifies the current page. Navigation reuses the existing window and respects unsaved changes prompts. Use the tray menu to reopen the window, switch the system proxy, TUN, mode, profile or outbound node, or to quit Verve.

<a id="profiles"></a>

## Profiles and subscription formats

Verve runs Clash / Mihomo configuration files (YAML). You can add them in three ways:

- **Subscription URL**: paste an `http://` / `https://` URL into the import bar on **Profiles** (or use **Import from clipboard**). Verve downloads it with a Clash Verge Rev-compatible `User-Agent`, so subscription panels return their Clash/Mihomo format; you can set a custom `User-Agent` per profile.
- **`clash://install-config?url=…` links**: the installer registers `clash://` and `clash-verge://`, so "Import to Clash" buttons on provider websites open Verve and import the subscription.
- **Local files**: **New / Import Local** creates a profile from pasted YAML or imports a `.yaml` / `.yml` file.

A downloaded subscription must be a YAML document with a `proxies` or `proxy-providers` section. Plain share-link lists (`vmess://`, `ss://`, `trojan://` …, also when base64-encoded) and HTML pages are rejected with an explanation; ask your provider for the Clash / Mihomo subscription link instead.

Remote profiles show traffic usage and expiry when the provider sends a `subscription-userinfo` header, and update on the interval the provider suggests (or the one you set). **Update All** refreshes every remote profile; a failed refresh keeps the previous copy and shows the error on the profile card.

### Subscription version history

Open **Profiles → More actions → Version history** on a subscription, choose a saved version and confirm **Restore**. Verve recompiles it with current overrides, device approvals and network settings. After restoration the previous version enters history. Scheduled updates pause until the next successful manual refresh.

Previous source files stay on this device in `state.db`. Verve retains up to five versions per subscription and 100 MiB of source content across all subscriptions, evicting the oldest first. Changing a subscription URL or deleting the profile clears its history. Backups exclude version history.

<a id="system-proxy-and-tun"></a>

### Sub-Store

In **Profiles → Sub-Store**, select **Subscription** or **Collection** and enter the external Sub-Store backend URL and name. The URL can include a private path prefix and token parameters. Verve builds a download URL for ClashMeta output. To use an existing Mihomo-compatible URL unchanged, select **Download link**.

Verify the site in the preview and select **Import** to contact it. Refresh the profile like any other remote subscription. Keep the external service available for updates. Copying or sharing the link includes the full private path and token.

### Subscription QR codes

In **Profiles**, select **Import from QR code** in the subscription bar. Choose a local PNG or JPEG with one code, up to 8 MiB and 4096 pixels per side. The code can contain an HTTP(S) subscription URL or a supported subscription deep link up to 2048 bytes. Verve reads the image locally and contacts the subscription provider only after you check the origin and select **Import**.

In remote profile details, select **Share QR code** and confirm to display it. The code contains the full subscription URL and may include access credentials. Show it only to a trusted recipient and close the sheet when done.

## System proxy and TUN

In **Settings → Network & takeover → System proxy mode**, select Fixed or PAC. For PAC, enter a trusted HTTP(S) script URL and apply. Windows uses the script to route requests. The bypass list applies to fixed mode only. Changes take effect immediately while system proxy is on and are saved locally for the next takeover while off.

- **Fixed proxy** points the Windows proxy settings at Verve's mixed port (`7897` by default). Most browsers and apps follow it. Verve restores your previous proxy settings when you turn it off, quit, or sign out, and again on the next start if Verve was closed unexpectedly.
- **TUN Mode** creates a virtual network adapter that captures all traffic, including apps that ignore the system proxy. Creating the adapter needs administrator rights, which Verve gets from a small background service instead of running itself as administrator:
  1. Open **Settings → Network & Takeover → Privileged Service Mode** and select **Install Service** (Windows asks for permission once).
  2. Turn on **TUN Mode** on **Overview**.

  If Verve later reports that the service needs repair (for example after an upgrade), use **Repair / Reinstall Service** in the same place. **Uninstall Service** removes it again.

<a id="overrides"></a>

### Windows UWP apps

In **Settings → Network & Takeover → UWP apps**, search by app or package name. If browsers work but one app cannot reach the fixed local proxy, check the listener and that app’s loopback permission. Adding an exemption requires a fixed proxy pointing to a running Verve listener. Compare package names for apps with identical names. For a trusted app that needs local access, select **Allow loopback**, confirm the Windows prompt and reopen the app to test. Use **Revoke exemption** in the same view to undo it. The permission persists and includes other local services.

TUN handles routing and PAC selects a proxy by script. Neither setting establishes whether a particular app needs loopback. Check actual requests to determine whether the app uses the proxy.

### Service endpoint checks

Use **Settings → Data & Maintenance → Diagnostics → Network check** for the system route or open a proxy group’s details in **Proxies** for its current node.

Choose GitHub, YouTube, Netflix or ChatGPT, review the listed hosts and select **Test**. The system route shows HTTP status, stage timings or the failed stage and may traverse TUN. HTTP 405 means the endpoint did not accept a HEAD request. A node test shows the latency reported by the kernel for each host. These responses cannot establish account access, regional availability or playback. Switching targets or closing the sheet cancels the check and clears the results.

## Overrides

Overrides change a profile without editing the downloaded file, so they survive subscription updates. Each profile, and the global scope (**Profiles → Global Overrides**), can have a YAML Merge file and a JavaScript script. Edit them in the built-in editor, which offers highlighting and completion and shows compile diagnostics when you save; the kernel only reloads a configuration that compiled and validated.

### Exchanging override files

Choose **Import override file** on the Merge or Script tab of a profile or global workbench. Use UTF-8 files up to 1 MiB. Merge accepts `.yaml` and `.yml`, and Script accepts compatible `.js` plugins providing `function main(config)`. Import replaces only the current draft and asks before discarding unsaved edits. Review the contents before validating, running a trial or saving. Verve’s script authorization and sandbox rules still apply.

Choose **Export override draft** to save a new file including unsaved changes. Review it for private information before sharing.

<a id="activity"></a>

## Activity

**Activity** shows live connections, the active rules and the kernel log. From a connection you can create a rule for its domain or IP in one step.

<a id="settings"></a>

## Settings

- **Network & Takeover**: mixed port, LAN access, IPv6, system proxy bypass list, TUN options and the privileged service.
- **Kernel & Overrides**: the Mihomo binary, log level and delay tests, DNS, GeoData and the external controller.
- **General & Appearance**: theme, language, **Auto Launch** at sign-in, **Silent Start** (start in the tray), global hotkeys.
  Under **General & Appearance**, choose a theme, density, contrast and accent color. **High contrast** increases separation between text, controls and backgrounds. Density and contrast stay on this device. **Reset appearance** restores system theme and contrast, standard density and the default accent while keeping language and hotkeys.
- **Data & Maintenance**: encrypted local backups, WebDAV sync, [migrating from other Clash/Mihomo clients](#migration), log retention, links to the data / logs / runtime folders, diagnostics export, update checks and resetting settings.

### Global hotkeys

In **Settings → General & Appearance**, enable global hotkeys and record a shortcut for an action. Press Esc to cancel recording. When actions share a shortcut, each affected row identifies a conflicting action. Record a different shortcut, clear a binding or select **Keep only here**. Apply once all duplicates are resolved, or discard changes to restore the saved bindings.

Warnings flag shortcuts reserved by Windows, input methods or Verve. If registration fails after applying, the affected action shows the system error.

### Remote panels

Go to **Settings → Kernel & Overrides → External TCP Controller → Remote panel**. Enter a trusted HTTPS panel URL. HTTP is also accepted on loopback. Deployment paths are supported. Omit credentials, query strings and fragments. Select **Add allowed origin**, review the listener, secret and CORS settings, then enable and apply as needed. Adding an origin only changes the draft.

Reopen Remote panel, select a saved origin or enter the full deployment path and open it in your browser. Copy the saved controller address and secret separately into a trusted panel. Wildcard listeners use the corresponding loopback address and port. Copying the secret requires confirmation and clipboard history may retain it. Browser private network policies may also restrict access.

<a id="migration"></a>

### Mihomo compatibility

In **Settings → Kernel & Overrides**, enter the absolute path to a trusted executable or leave it blank to test automatic discovery. Select **Check compatibility**, review the path and confirm execution. Verve uses a temporary configuration and a separate local controller. Configuration validation, controller access, reload and outbound selection must pass. Rules, providers, connections and DNS have individual results. Retry with the bundled kernel if a feature is limited.

Choose **Apply path** after a successful check. The change applies to subsequent configuration validation and the next start. The running process stays in place. Reset to automatic discovery to clear the override. Check again after replacing the file. Service mode still requires a trusted directory and appropriate permissions.

### Restore an encrypted backup

Under **Settings → Data & Maintenance**, choose a local encrypted backup or a WebDAV snapshot, enter the backup passphrase and select Restore. Review additions, replacements and removals before confirming. Device settings stay in place. The previous configuration is available in local safety snapshots. If the configuration changes during review, select Restore again to refresh the preview.

## Migrating from another client

Verve can import profiles, overrides, DNS, network settings, and preferences from 9 Clash / Mihomo clients without modifying the source client's files:

1. Open **Settings → Data & Maintenance → Import from Other Clients** and pick your client from the **Choose Client** dropdown on the right. Clients found at their default path show a **Detected** badge.
2. Check the pre-filled path, use **Choose Folder...** for a custom or portable directory, or use **Choose Zip...** for a `.zip` backup archive (**FlClash** `backup.zip` and **Clash Mi** `*.backup.zip`).
3. Review the detected parts (**Profiles**, **Global Overrides**, **DNS**, **Network**, **Preferences**) and any compatibility notes, then deselect unwanted parts. For multiple profiles, toggle individual names or use the category switch to select or clear all. Click **Back Up & Import** to write the selected profiles and their overrides. Scan again after editing the path.

Before changing anything, Verve automatically backs up your current `settings.toml`, `profiles/`, and `overrides/` into `backups/import-<client>-<unix>/` inside Verve's data folder. Each selected part is applied independently, so a failure in one part never blocks the others.

### Supported clients (Windows defaults)

| Client | Default Windows path | Portable / backup support |
| --- | --- | --- |
| **Clash Verge Rev** | `%APPDATA%\io.github.clash-verge-rev.clash-verge-rev` | Custom folder |
| **Clash Party / Mihomo Party** | `%APPDATA%\mihomo-party` (also checks `%APPDATA%\Clash Party`) | Portable `<dir>\data` |
| **Sparkle** | `%APPDATA%\sparkle` | Portable `<dir>\data` |
| **Clash Nyanpasu** (v1 & v2) | `%APPDATA%\Clash Nyanpasu\config` (also checks `storage-location.yaml`, registry `AppDir`, and legacy `%USERPROFILE%\.config\clash-nyanpasu`) | Portable folder |
| **Clash Verge** (original) | `%USERPROFILE%\.config\clash-verge` | Portable `<dir>\.config\clash-verge` |
| **FlClash** (v0.8.x & v0.9.x+) | `%APPDATA%\com.follow\clash` | `backup.zip` archive |
| **Clash for Windows** | `%USERPROFILE%\.config\clash` | Portable `<dir>\data` |
| **Clash Mi** | `%APPDATA%\clashmi\clashmi` | Portable `<dir>\portable` or `*.backup.zip` |
| **GUI.for.Clash** | `%LOCALAPPDATA%\GUI.for.Clash` | Portable `<dir>\data` |

### What is migrated and known limitations

- **Migrated**: Remote and local profiles (skipping duplicates already in Verve), compatible YAML Merge overrides and `function main(config)` JavaScript scripts (converting client rule/sequence enhancements and combining multiple YAML overrides where needed), DNS override settings, network settings (`mixed-port` if not already in use, `allow-lan`, `ipv6`, system proxy bypass & guard, TUN parameters), and preferences (theme, language, accent color, hotkeys, log level, `unified-delay`, auto-close connections, latency test defaults).
- **Switches are never imported**: System Proxy, TUN, and Auto Launch remain off until you turn them on in Verve.
- **AGE-encrypted profiles**: Profiles or overrides encrypted with AGE (Clash Party, Sparkle, FlClash, Clash Mi) remain encrypted on disk and are skipped with a note.
- **Incompatible scripts**: Clash Nyanpasu **Lua** scripts, Clash for Windows **JS Mixin / Parsers** (`module.exports.parse`), GUI.for.Clash **`onGenerate` / `onSubscribe` scripts** (and plugins), and Sparkle scripts relying on non-standard globals (`fetch`, `yaml`, `Buffer`, `b64d`/`b64e`) cannot run in Verve's sandboxed `function main(config)` runtime and are skipped or flagged.
- **Clash for Windows**: GUI TUN dialog settings and Mixin/TUN toggles live in Chromium LevelDB (`%APPDATA%\clash_win`), not YAML, so TUN and DNS are only imported when present in `config.yaml` or YAML Mixin; CFW parser `commands` / `key-orders` DSL and 3-way diff (`*.base.yml` / `*.change.yml`) auto-merge have no direct Verve equivalent.
- **GUI.for.Clash**: `subscribes/*.yaml` stores proxy nodes only (without `proxy-groups` or `rules`), so HTTP subscriptions are imported as remote profiles and refreshed from their URLs right after import; GUI-composed groups/rules (`proxyGroupsConfig` / `rulesConfig` / `rulesets.yaml`) and `priority: gui` mixins cannot be migrated losslessly.
- **Other client-specific features**: `tun.stack: mips` keeps Verve's current stack (`system` / `gvisor` / `mixed`); FlClash `custom` SQLite-composed profiles and Nyanpasu v2 `composition` profiles have no single standalone YAML; WebDAV credentials, PAC scripts, tray preferences, and client plugins/diversion templates are ignored and listed in the scan notes.

Expand Routing changes in the import preview to compare each selected cached profile with the output of declarative overrides. Nodes, groups, group members and rules show counts and equal-size changes. A badge marks reordered rules, missing caches, skipped Merge stages, compilation errors and excluded scripts. Toggling global overrides switches the comparison.

**Nyanpasu v2 composition snapshots**  Import the base configuration and append cached nodes in order with their prefixes and collision policy. The resulting local profile stays independent of subscription refreshes. The preview reports missing dependencies, scoped transforms, nested compositions and unsupported references.

**FlClash composition sources**  Verve reads SQLite profiles, groups and rules in source order from directories and backups. It converts stored rule names such as `DOMAIN_SUFFIX` to their kernel form (`DOMAIN-SUFFIX`). The scan and import results group skipped `custom` profiles by ID. Each row shows the group ID, reference position, matched source ID when available and its status in the plan. The first 64 details distinguish standalone profiles, sources needing refresh, excluded profiles, missing or ambiguous names and unreadable references. Matching uses the FlClash label, falling back to the subscription host or profile ID for empty labels. The composition, group settings and its rules are not applied to other profiles.

Select groups can reference cached profiles, DIRECT, REJECT and other select groups. Verve validates nested references and cycles and preserves member order. Supported rules cover domains, process names and paths, IPv4 and IPv6 ranges, ports and network types followed by MATCH. Additional group options, scripts, missing sources or incompatible ordering cause the composition to be skipped. Select all required sources, then enable the composition. Edit the resulting whole-list bindings in Node sources.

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

### Extra inbounds in subscriptions

Extra listeners and tunnels requested by a subscription start disabled. Open **Profiles → More → Details**, check the counts and review the source before enabling **Allow extra inbounds**. Permission applies to this subscription and inbound configuration on this device. Review again after switching devices or changing the URL or inbound definitions. Upgrades preserve inbounds matching the active subscription’s last local runtime configuration. You can turn permission off at any time. The source stays intact. Earlier versions load that source under their original rules if you downgrade.
