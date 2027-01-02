# Installing Verve

English | [中文](install.zh.md)

Verve runs on Windows 10 and 11 (x64). Every [GitHub Release](https://github.com/wangdiandao/verve/releases/latest) offers two packages with the same program files and the same verified Mihomo kernel:

| Package | File | Best for |
| --- | --- | --- |
| Installer | `Verve-<version>-windows-x64-setup.exe` | Everyday use: Start Menu entry, `clash://` links, in-app updates. |
| Portable zip | `Verve-<version>-windows-x64-portable.zip` | Running from a folder or USB drive without installing anything. |

<a id="verify"></a>

## Verify the download

Each release publishes a `.sha256` file per package and a `SHA256SUMS.txt` that lists both. In PowerShell:

```powershell
Get-FileHash .\Verve-0.1.0-windows-x64-setup.exe -Algorithm SHA256
```

Compare the printed hash with the line for that file in `SHA256SUMS.txt` (case does not matter). Don't run a file whose hash differs; download it again from the release page.

<a id="smartscreen"></a>

## Windows SmartScreen

Verve builds are not code-signed yet, so Microsoft Defender SmartScreen may show "Windows protected your PC" for a newly released version. After verifying the checksum, select **More info → Run anyway**. Browsers may show a similar "not commonly downloaded" warning for the same reason.

<a id="installer"></a>

## Installer

Run the setup file and confirm the administrator prompt. The installer:

- installs into `C:\Program Files\Verve` by default (a per-machine install, which the TUN service requires);
- offers Simplified Chinese and English, and an optional desktop shortcut;
- registers the `clash://` and `clash-verge://` link handlers so "Import to Clash" buttons open Verve;
- closes a running Verve (and stops the Verve service while it replaces files) when upgrading in place.

Your profiles and settings are stored per user in `%LOCALAPPDATA%\Verve\Verve\data`, not in the program folder.

### Silent install

The installer accepts the standard NSIS switches:

```powershell
# Silent install into the default folder
.\Verve-0.1.0-windows-x64-setup.exe /S
# Silent install into another folder (/D must be last and unquoted)
.\Verve-0.1.0-windows-x64-setup.exe /S /D=D:\Apps\Verve
# Silent install, then start Verve as the signed-in user
.\Verve-0.1.0-windows-x64-setup.exe /S /VERVE_LAUNCH=1
```

Silent installs still show the administrator prompt unless they are started from an elevated shell.

### Updates

Verve checks GitHub Releases at startup and every 12 hours (turn off **Automatically check for updates** in **Settings → Data & Maintenance** to stop this). When you choose to install an update, Verve downloads the new installer, refuses it unless its SHA-256 checksum matches, then upgrades silently and starts again.

<a id="uninstall"></a>

### Uninstall

Use **Settings → Apps → Installed apps → Verve → Uninstall**, or run `C:\Program Files\Verve\Uninstall.exe` (`/S` for a silent uninstall). The uninstaller stops Verve, removes the Verve service and its firewall rule, restores the system proxy using the takeover record, and deletes the program files, shortcuts and link handlers.

Exit other copies of Verve before upgrading or uninstalling. If a portable copy registered the service, remove it from that copy first. Setup only stops the client in the target directory. For a takeover record in the current user’s default data directory, recovery checks fixed proxy or PAC ownership separately for LAN and VPN connections and preserves later changes to other proxies. If using a custom data directory or elevating with a different account, quit Verve from the original account first.

It keeps your data so a reinstall picks up where you left off. Delete these by hand for a complete removal:

| Location | Contents |
| --- | --- |
| `%LOCALAPPDATA%\Verve\Verve\data` | Profiles, overrides, settings, logs, backups |
| `%ProgramData%\Verve` | Service logs and runtime files (only if the TUN service was installed) |
| `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` → `Verve` | Autostart entry (uninstall removes standard launch commands for this installation only) |

<a id="portable"></a>

## Portable zip

1. Extract the zip anywhere you can write to, for example `D:\Tools`. It contains a `Verve` folder.
2. Run `Verve\verve-app.exe`.

The empty `.portable` file in that folder switches Verve to portable mode: all profiles, settings and logs live in `Verve\data` next to the program. Copy the whole folder to move or back up your setup; delete it to remove Verve.

Differences from the installer:

- `clash://` links are not registered, so import subscriptions by pasting the URL.
- In-app updates only tell you about a new version and open the release page. To upgrade, extract the new zip and copy your old `Verve\data` folder into it.
- The TUN service can be installed from a portable copy, but it then runs the files from that folder. Uninstall the service (**Settings → Network & Takeover → Privileged Service Mode**) before moving or deleting the folder.
- An installed Verve and a portable copy cannot run at the same time: starting the second one only brings the running one to the front. Quit one before starting the other.

## Next steps

- [User guide](guide.md): import a profile and start using the proxy.
- [FAQ and troubleshooting](faq.md).
