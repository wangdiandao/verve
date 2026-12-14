# FAQ and troubleshooting

English | [中文](faq.zh.md)

<a id="port-in-use"></a>

## "mixed_port 7897 is unavailable or already in use"

Another program is listening on Verve's mixed port, usually another proxy client such as Clash Verge Rev, which also defaults to `7897`. Quit the other client, or choose a different port under **Settings → Network & Takeover → Inbound & System Proxy** and restart the kernel. To find the program using the port:

```powershell
Get-Process -Id (Get-NetTCPConnection -LocalPort 7897 -State Listen).OwningProcess
```

Only one proxy client should control the Windows system proxy at a time; turn the system proxy off in the other client.

<a id="no-internet"></a>

## No internet after Verve crashed or was killed

The Windows proxy settings may still point at Verve. Start Verve again: it restores the proxy settings it saved before taking over (the panic hook also attempts best-effort cleanup when Verve crashes). Alternatively turn off **Use a proxy server** in **Windows Settings → Network & internet → Proxy**. Uninstalling Verve also clears a proxy left pointing at `127.0.0.1` / `[::1]` / `localhost`.

<a id="crash-notice"></a>

## "Verve closed unexpectedly last time"

Verve writes a crash record (`crash-<time>.log`, with the version, the error and a backtrace) to the logs folder when it fails, and shows this notice once on the next start. Select **Export Diagnostics** to open **Settings → Data & Maintenance** and export a diagnostic bundle (which automatically includes the latest crash record when present), then attach it to a [bug report](https://github.com/wangdiandao/verve/issues). The bundle has secrets and subscription URLs removed and can be previewed before export; the crash record is plain text you can read before sharing.

<a id="subscription"></a>

## A subscription fails to import or update

- Open the URL in a browser. If it shows a list of `vmess://` / `ss://` / `trojan://` links (or a long base64 string), it isn't a Clash / Mihomo subscription; ask your provider for the Clash link. Verve requires a YAML profile with `proxies` or `proxy-providers`.
- Some panels pick the format by `User-Agent`. Verve sends a Clash Verge Rev-compatible one by default; if your provider needs something else, set **Custom User-Agent** on the profile.
- A failed update never replaces the working copy. The profile card shows when and why the last update failed.

<a id="tun"></a>

## TUN mode doesn't turn on

TUN needs the privileged service. Open **Settings → Network & Takeover → Privileged Service Mode**:

- **Unavailable**: select **Install Service** and accept the Windows prompt.
- **Needs Repair** (for example after an upgrade or when the service rejects the Mihomo binary): select **Repair / Reinstall Service**.

Security software that blocks new network adapters can also stop TUN; allow Verve's service and Mihomo in it. The service log is `%ProgramData%\Verve\logs\verve-service.log`.

<a id="smartscreen"></a>

## Windows says the installer is unrecognized

Verve isn't code-signed yet, so SmartScreen may warn about new versions. [Verify the checksum](install.md#verify), then select **More info → Run anyway**.

<a id="logs"></a>

## Where are the logs?

- Installer: `%LOCALAPPDATA%\Verve\Verve\data\logs`
- Portable: `Verve\data\logs` next to `verve-app.exe`
- TUN service: `%ProgramData%\Verve\logs\verve-service.log`

**Settings → Data & Maintenance** opens the logs folder and sets how many days logs are kept (7 by default). Live kernel logs are on **Activity → Logs**.

<a id="migration"></a>

## How do I migrate from Clash Verge Rev, Clash Party, FlClash, or other clients?

Open **Settings → Data & Maintenance → Import from Other Clients** and select your previous client from the **Choose Client** dropdown (auto-detected installs show a **Detected** badge). Verve supports 9 clients: Clash Verge Rev, Clash Party / Mihomo Party, Sparkle, Clash Nyanpasu (v1 & v2), original Clash Verge, FlClash (folder or `backup.zip`), Clash for Windows, Clash Mi (folder or `*.backup.zip`), and GUI.for.Clash.

- **Safe and non-destructive**: Scanning is read-only and never touches the source client. Before applying, Verve backs up its own `settings.toml`, `profiles/`, and `overrides/` to `backups/import-<client>-<unix>/`.
- **Why weren't System Proxy, TUN, or some scripts imported?** Active takeover switches (System Proxy, TUN, Auto Launch) are skipped on purpose so Verve does not immediately clash with your previous client. Incompatible scripts (Nyanpasu Lua, CFW JS Mixin/Parsers, GUI.for.Clash `onGenerate`), AGE-encrypted profiles, and CFW's Chromium LevelDB TUN dialog settings cannot be imported directly and are reported in the scan notes. For GUI.for.Clash, `subscribes/*.yaml` only holds proxy nodes, so HTTP subscriptions refresh from their URLs right after import. See [Migrating from another client](guide.md#migration) for the full table of default paths and limitations.

<a id="two-copies"></a>

## Can I run Verve next to another proxy client or a second copy of Verve?

Only one Verve can run in a Windows session: starting it again brings the running window to the front, even across an installed copy and a portable copy. Another proxy client can run at the same time if it uses different ports and only one of them manages the system proxy and TUN.

<a id="update-portable"></a>

## How do I update the portable version?

The portable version tells you about new releases but doesn't install them. Download the new `…-portable.zip`, extract it, and copy your old `Verve\data` folder into the new `Verve` folder.

<a id="uninstall"></a>

## What does uninstalling leave behind?

Your profiles, settings and logs, the service's `%ProgramData%\Verve` folder and, if you enabled it, the autostart entry. See [Uninstall](install.md#uninstall) for the exact locations.
