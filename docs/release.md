# Versioning and releases

English | [中文](release.zh.md)

<a id="version-policy"></a>

## Version policy

All crates in the workspace share the semantic version from the root `[workspace.package]`.

1. **`0.y.z` (before `1.0.0`)**
   - Bump `minor` (`y`, resetting `z`): new features, core capability expansion, or breaking changes to the configuration schema / `verve-protocol` IPC.
   - Bump `patch` (`z`): backward-compatible fixes, platform corrections, dependency security updates, and UX refinements.
   - Mixed releases use the highest applicable level; every breaking change must document migration steps in [CHANGELOG.md](../CHANGELOG.md).
2. **`1.0.0` and later**: strictly follow [SemVer 2.0.0](https://semver.org/).
   - `major`: incompatible changes to the configuration schema, `verve-protocol` IPC, or public extension contracts.
   - `minor`: backward-compatible features and public deprecations.
   - `patch`: backward-compatible fixes and security patches.

The `verve-protocol` IPC version (`PROTOCOL_VERSION`) is independent of the application version and only increments on incompatible changes to the client–service contract.

<a id="changelog"></a>

## Changelog

Record user-visible changes under `Unreleased` in [CHANGELOG.md](../CHANGELOG.md) as PRs merge—new features, observable fixes, security or performance improvements, platform requirements, and configuration/IPC migrations. Exclude pure documentation, CI-only, or internal-only refactorings that have no user-visible impact. Group entries by area (`Core & Kernel`, `Compiler & Overrides`, `UI & UX`, `System & Service`, `Sync & Backup`, `Breaking & Migration`).

When cutting a release:

1. Reconcile `Unreleased` against the commit range since the previous tag.
2. Move entries under `## X.Y.Z - YYYY-MM-DD`, preserving an empty `## Unreleased` section at the top.
3. When publishing a GitHub Release, include contributor credits and a `Full Changelog` GitHub compare link at the end of the version section.

<a id="windows-nsis-packaging"></a>

## Windows installer packaging (locked to NSIS)

Windows installer distribution is locked to **NSIS 3.x (MUI2)**—no parallel WiX/MSI installer pipeline is maintained:

- **Installer script & icon**: [`packaging/windows/nsis/verve.nsi`](../packaging/windows/nsis/verve.nsi) and multi-size icon [`packaging/windows/verve.ico`](../packaging/windows/verve.ico).
- **Bundled payload**: `verve-app.exe`, `verve-service.exe`, the pinned SHA-256-verified `mihomo.exe` sidecar fetched via [`scripts/fetch-mihomo.ps1`](../scripts/fetch-mihomo.ps1), `verve.ico`, and `LICENSE`, installed into `$PROGRAMFILES64\Verve` (satisfying `verve-service`'s trusted read-only directory allowlist).
- **Installer capabilities**: Bilingual Simplified Chinese / English wizard, `clash://` & `clash-verge://` URI handler registration, Start Menu & optional Desktop shortcuts, Add/Remove Programs metadata, graceful process & service stop/restart across upgrades, and `/S` silent upgrades. The in-app updater runs the verified installer with `/S /VERVE_LAUNCH=1`, which upgrades in place and relaunches Verve through Explorer so the client starts with the signed-in user's normal token rather than the installer's administrator token (the finish-page launch option works the same way).
- **In-app updates**: Verve checks GitHub Releases at startup and every 12 hours while resident (unless disabled or an update is already downloading or waiting to install), compares versions by SemVer precedence, refuses installers without a SHA-256 checksum, and deletes leftover installers in `runtime/updates` at startup.
- **Build script & artifact naming**: [`scripts/build-nsis-installer.ps1`](../scripts/build-nsis-installer.ps1) produces `Verve-<version>-windows-<arch>-setup.exe` (default `x64`), a matching `.sha256` file, and `SHA256SUMS.txt` matching the in-app updater's asset discovery and SHA-256 verification contract; CI release automation lives in [`.github/workflows/release-windows.yml`](../.github/workflows/release-windows.yml).

<a id="prepare-and-publish"></a>

## Prepare and publish

1. **Release PR**: Bump `[workspace.package].version` (and internal crate version pins), update `Cargo.lock`, finalize `CHANGELOG.md`, and verify version references in documentation.
2. **Automated checks & smoke verification**: Ensure all Windows CI checks are green on `main` (headless `verve-core` tests, `verve-compiler` sandbox tests, `gpui_material::test` UI tests, Clippy, Rustdoc) and run Windows desktop smoke verification (tray residency, window close/reopen, profile compilation, node switch, system proxy/TUN recovery).
3. **Tagging & Windows NSIS distribution**: Pushing an annotated `vX.Y.Z` tag on `main` runs [`.github/workflows/release-windows.yml`](../.github/workflows/release-windows.yml), which:
   - verifies that the tag matches `[workspace.package].version` and that `CHANGELOG.md` has a non-empty `## X.Y.Z` section (otherwise it refuses to publish);
   - builds the installer with `scripts/build-nsis-installer.ps1` and uploads it as a workflow artifact;
   - publishes `Verve-X.Y.Z-windows-x64-setup.exe`, its `.sha256` file and `SHA256SUMS.txt` to the GitHub Release, using that `CHANGELOG.md` section as release notes. Versions with a `-` suffix (for example `0.2.0-rc.1`) are published as pre-releases; others are marked Latest.

   A manual run (`workflow_dispatch`) only builds and uploads the installer artifact without creating a release, which is useful for verifying packaging before a release. Code signing and macOS/Linux distribution are not available yet.
