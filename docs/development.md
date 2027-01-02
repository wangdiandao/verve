# Development guide

English | [中文](development.zh.md)

<a id="contribution-workflow-and-branch-naming"></a>

## Contribution workflow and branch naming

- See [Contributing](../CONTRIBUTING.md) for issue guidelines, scope compliance, and PR review rules.
- Always branch from the latest `main` using lowercase kebab-case `<type>/<short-topic>` (for example `feat/config-compiler`, `fix/tun-dns-hijack`, `docs/architecture-update`), and reference the tracking issue in the PR description.
- Allowed prefixes: `feat/`, `fix/`, `docs/`, `test/`, `refactor/`, `ci/`, `chore/`, `release/`.

<a id="workspace-and-module-organization"></a>

## Workspace and module organization

Verve enforces a unidirectional Cargo Workspace DAG documented in [System architecture](architecture.md#workspace-module-layout-and-dependency-dag):

- **Headless core & adapters (`crates/verve-{protocol,config,kernel,kernel-mihomo,compiler,sys,sync,core}`)** contain all domain logic, persistence, compilation, IPC, and OS integration with zero GPUI dependencies. `verve-core` decomposes orchestration into `src/coordinator/` and `src/commands/` domain modules; `verve-sys` isolates OS implementations under `src/platform/{windows,macos,linux}/`.
- **Privileged supervisor (`crates/verve-service`)** depends only on `verve-protocol` and OS primitives (structured under `src/platform/{windows,macos,linux}.rs`)—never pull configuration parsers, JS engines, or business logic into it.
- **UI foundation (`crates/verve-ui-kit`, `crates/verve-editor`)** wrap `gpui-material` tokens/primitives and the native YAML/JS editor without owning domain state.
- **Desktop app (`crates/verve-app`)** uses a strict **Shell + Feature Slices** layout (`shell/` + `features/{overview,proxies,profiles,activity,settings}/`). Workspace DAG invariants and zero cross-feature imports are enforced automatically by `crates/verve-core/tests/workspace_dag.rs`, and `[workspace.lints.rustdoc]` (`broken_intra_doc_links = "deny"`) is inherited across all 12 workspace crates.

Run `cargo test --locked -p verve-core --test workspace_dag` to check the locked Cargo graph with all features enabled, including build and test dependencies. In `features/`, import shared helpers explicitly. The test parses Rust paths and grouped imports, rejects references to sibling slices and blanket imports or aliases of the crate root or feature namespace, and fails on missing or unreadable slice sources.

<a id="coding-conventions"></a>

## Coding conventions

- **Consult docs first**: Locate active specifications from [Documentation index](index.md). Update matching English (`*.md`) and Chinese (`*.zh.md`) docs in the same PR when architecture, contracts, or user-visible behavior change.
- **Respect crate and slice boundaries**:
  - `verve-core` and lower crates must remain 100% headless.
  - Each UI feature module owns its own GPUI `Entity`, `TextFieldState`, `ScrollHandle`, and scoped `SideSheet` / confirmation views. Never add cross-page mutable fields to the root window struct or introduce a monolithic modal enum.
  - High-frequency telemetry streams must be bound to RAII `TelemetryLease` guards owned by the subscribing feature entity.
- **No mock-only UI sprawl**: Every control rendered in `verve-app` must bind to a real `AppCommand` and real `AppSnapshot` slice defined in `verve-core`.
- **Atomic persistence**: All disk writes for configuration and compiled profiles must go through same-directory `tempfile -> sync_all -> atomic rename`.
- **Schema stability (do not bump schema versions unnecessarily)**: Keep `CURRENT_SYNCABLE_SCHEMA_VERSION`, `CURRENT_LOCAL_SCHEMA_VERSION`, and `CURRENT_STATE_DB_SCHEMA_VERSION` at `1` unless an existing field changes semantics incompatibly or existing on-disk data must be rewritten. Add new capabilities via `#[serde(default)]` optional TOML fields (without `deny_unknown_fields`), idempotent `CREATE TABLE IF NOT EXISTS` tables applied in both the baseline step and `ensure_additive_tables()` on open, or namespaced keys in `state.db`'s `kv_meta` table (max 4 KiB per value). Never `ALTER` existing SQLite tables. Note that downgrading to an older release that re-saves `settings.toml` or `local.toml` will drop unknown newer fields.
- **Idiomatic Rust**: Prefer narrow module visibility (`pub(super)` / `pub(crate)`), explicit domain error enums (`thiserror`) at library boundaries, and static dispatch / closed enums over unnecessary trait objects.

<a id="testing-conventions"></a>

## Testing conventions

Select the lowest effective test tier for the behavior being verified:

| Tier | Mechanism & Location | Coverage |
| --- | --- | --- |
| Pure unit tests | Standard `#[test]` inside `crates/` | Dual-domain config serialization/migration, YAML Merge & QuickJS sandbox limits, `verve-protocol` frame round-trips, ring buffers, and pure formatters. |
| Headless integration tests | `crates/verve-core/tests/` | End-to-end `AppCoordinator` command handling, `CompilerPipeline` preflight + rollback, `TelemetryHub` lease ref-counting, and mock `ProxyKernel` / `BackupBackend` orchestration without a GUI window. |
| Headless UI tests | `#[gpui::test]` using `gpui_material::test` | Feature slice rendering, `UiStore` selective slice refresh, side-sheet lifecycle, keyboard focus, and `verve-editor` diagnostics/completions. |
| Desktop smoke & OS integration | Manual / platform runner verification | Native tray behavior (`tray-icon` / `ksni`), window close/reopen GPU release, system proxy snapshot/restore self-heal, privileged `verve-service` TUN handoff, and system IME input. |

Testing guidelines:

- Prefer plain `#[test]` whenever GPUI `App` / `Window` is not required.
- Keep `en-US.yml` and `zh-CN.yml` in sync. Use unique YAML keys, nonblank strings and matching `%{name}` variables in both catalogs. The native tray substitutes `{count}` directly in `tray.omitted_items`. Run `cargo test --locked -p verve-app --test locale_contracts` to check both files.
- Use fake/in-memory implementations of `ProxyKernel`, `ScriptEngine`, and `BackupBackend` to test failure recovery, cancellation, and rollback deterministically.
- Keep tests high-signal and clean up obsolete fixtures whenever behavior changes.

### Large proxy groups

Measure a 10,000-node proxy group in a GPUI test window with `$env:VERVE_PROXY_SAMPLES=100; cargo test --locked -p verve-app --test proxies_feature proxies_large_group -- --nocapture`. The offline fixture measures search changes, latency ordering and an unchanged redraw separately from the view operation through completion of `window.draw`. Timings exclude OS input delivery and display presentation. Compare medians and p95 with the same Cargo profile and load.

### Windows client resource baselines

Run the release builds of Verve, FlClash, Clash Verge Rev, and Clash Party individually on the same machine with the same local profiles and actions. Record the hardware, power mode, kernel version, and enabled features. Measure an open window, an idle tray, and history enabled separately, with the same warm-up period. Find the desktop root and any separate service PID in the Details tab of Task Manager. Substitute the values for the current run in PowerShell 7.

```powershell
./scripts/measure-client.ps1 -Client 'Verve' -Version '0.8.0' -Kernel 'Mihomo 1.19.35' -Scenario 'tray' -ClientId 1234 -ServiceId 5678 -Intervals 900 |
    Export-Csv "$env:TEMP/verve-tray.csv" -NoTypeInformation -NoClobber
```

Omit `-ServiceId` when there is no separate service. The script only reads Windows process counters. It samples once per second for 30 intervals by default. Adjust the period with `-IntervalMs`. Each interval reports the client and service trees separately. An explicit service subtree counts only toward the service. Sum rows with the same `Sample` to obtain the combined footprint. Summed working sets may double-count shared pages. CPU percent is normalized to the machine's logical processor count and actual elapsed time. When membership changes, memory and handle snapshots remain available, CPU is blank, and `MembershipChanged` is set to avoid counting lifetime CPU as an interval delta. Processes that start and exit between samples are invisible. A root exit or root PID reuse aborts the run.

`ElapsedMs` measures time since the first snapshot. Time operations separately from the action to a predefined endpoint such as an interactive window, a ready kernel, or a successful request. Report valid sample counts, median and p95 per scenario, separating cold and warm runs.

### Large profile compilation

Run `cargo test --locked -p verve-compiler --test golden measure_profiles -- --ignored --nocapture` to time strict compilation and report mode with recoverable overrides separately. The offline workloads use 100, 1,000 and 10,000 nodes with ten rules per node. Each size includes a warm-up. Set `VERVE_SAMPLE_COUNT` to choose timed repetitions (default 3). Compare medians and p95 values for matching build profiles. Set `VERVE_EXPORT_PROFILES` to a new directory to export both input and rendered YAML for byte-by-byte comparisons across revisions.

<a id="upstream-contributions"></a>

## Upstream contributions

- When encountering defects in `gpui-material`, `gpui-base`, GPUI, or Mihomo, isolate a minimal reproduction against the pinned upstream version first.
- Follow the upstream repository's contribution and licensing rules, keeping patches minimal and focused.
- Link upstream issues or PRs in a local Verve tracking issue and record the removal condition for any temporary adapter.

<a id="development-environment"></a>

## Development environment

Install [Rustup](https://rustup.rs/) matching the workspace toolchain pinned in `rust-toolchain.toml`.

> **Windows** is currently the only supported development and desktop target; macOS and Linux support is planned. CI additionally runs Clippy for the headless crates (`verve-{protocol,config,compiler,kernel,kernel-mihomo,sys,sync,core}` and `verve-service`) on Ubuntu and macOS so their non-Windows code paths keep compiling.

| Platform | Status | Prerequisites |
| --- | --- | --- |
| Windows 11 x64 | Supported | Visual Studio Build Tools ("Desktop development with C++" workload: MSVC x64 + Windows SDK). |
| macOS (Apple Silicon / x64) | Planned | Xcode Command Line Tools. |
| Linux (Ubuntu 24.04 x64) | Planned | Standard Rust/C build essentials, Wayland/X11 development headers required by GPUI, and `dbus` / `libcap` tooling for tray/TUN checks. |

For concurrent Git worktrees use PowerShell 7 and run `./scripts/cargo-worktree.ps1 test --locked --workspace` from each checkout. Use the same wrapper for build, Clippy and Rustdoc. It pins `CARGO_TARGET_DIR` and `CARGO_BUILD_BUILD_DIR` to the checkout’s ignored `target/` for the command, overriding shared shell settings. Each worktree reuses its own incremental artifacts and binaries. Cargo still shares registry and Git downloads. After processes exit, remove only the retiring worktree’s `target/`. Use a fresh worktree for each task.

When invoking the script directly, quote the argument separator so PowerShell passes it to Cargo, for example `./scripts/cargo-worktree.ps1 clippy --locked --workspace '--' -D warnings`. An external invocation also preserves a bare separator, as in `pwsh -NoProfile -File scripts/cargo-worktree.ps1 test --locked --workspace -- --include-ignored`.

<a id="safe-local-testing"></a>

### Isolating local tests and runs

- Set `VERVE_DRY_RUN_SYSPROXY=1` when running tests or a debug client so the system proxy and autostart use in-memory backends instead of changing the machine's real settings.
- Run debug clients with `--data-dir <temp dir>` (or `VERVE_DATA_DIR`) instead of your everyday data directory.
- Debug builds (`debug_assertions`, e.g. `cargo run -p verve-app`) are kept apart from an installed release: their default data directory is `%LOCALAPPDATA%\Verve\Verve-dev\data`, the single-instance lock and activation pipe use `io.github.wangdiandao.verve.dev`, and Mihomo's control pipe is `\\.\pipe\verve-mihomo-dev`. The `verve-service` Windows service with its `\\.\pipe\verve-service` pipe and the `Verve` autostart entry exist once per machine (or user), so don't install or repair the service, or toggle autostart without `VERVE_DRY_RUN_SYSPROXY=1`, from a debug build on a machine that has Verve installed.
- An empty `.portable` file next to `verve-app.exe` switches any build to portable mode (data in `<exe dir>\data`); `--data-dir` and `VERVE_DATA_DIR` still take precedence.
- Don't experiment with WinINET writes on a development machine: calling `InternetSetOptionW` with an unknown connection name writes the LAN settings. Verify system proxy behaviour through `InMemorySystemProxyBackend`.
- Never call `listen()` (including `std::net::TcpListener::bind` or `tokio::net::TcpListener::bind`) on wildcard or LAN addresses (`0.0.0.0`, `[::]`) in Windows port availability probes or tests: Windows Defender Firewall prompts on `listen()` for non-loopback targets, causing repeated prompts for both `verve-app.exe` and rebuilt test binaries. Use `probe_tcp_port_bindable` (bind-only `socket2` TCP probe with `only_v6(true)` for IPv6, paired with the passive `GetExtendedTcpTable` check on Windows) for port prechecks, and bind loopback (`127.0.0.1` / `[::1]`) in tests.

<a id="mihomo-sidecar"></a>

## Pinned Mihomo sidecar

Verve pins official `MetaCubeX/mihomo` release assets (`amd64-v2` builds for `x86_64` targets and `arm64` builds for `aarch64` targets) and SHA-256 checksums in [`scripts/mihomo-sidecar.json`](../scripts/mihomo-sidecar.json). Fetch and verify the sibling sidecar into `target/debug` before local desktop runs:

```powershell
# Windows (PowerShell)
./scripts/fetch-mihomo.ps1
# Custom output directory or verification-only check
./scripts/fetch-mihomo.ps1 -OutDir target/release
./scripts/fetch-mihomo.ps1 -VerifyOnly
```

```sh
# macOS / Linux
./scripts/fetch-mihomo.sh
```

Both scripts strictly verify the downloaded archive's SHA-256 digest against `scripts/mihomo-sidecar.json` before extraction, install atomically, and check `mihomo -v`. Release packaging invokes the same script with the release output directory so `mihomo.exe` / `mihomo` ships alongside `verve-app` as a sibling sidecar. At runtime, binary resolution prioritizes: (1) explicit `local.mihomo_binary_path` (configurable in **Settings > Kernel & Overrides**), (2) `VERVE_MIHOMO_BIN`, (3) the sibling sidecar next to the executable, and (4) `PATH` / platform standard install paths.

To check for or apply a newer upstream Mihomo release:

```sh
# Check whether a newer MetaCubeX/mihomo release is available
python scripts/update-mihomo.py --check
# Download all pinned platform assets, verify SHA-256 digests, and update
# scripts/mihomo-sidecar.json, assets/THIRD-PARTY-LICENSES.txt, and CHANGELOG.md
python scripts/update-mihomo.py
```

The scheduled GitHub Actions workflow [`.github/workflows/mihomo-update.yml`](../.github/workflows/mihomo-update.yml) runs `scripts/update-mihomo.py` daily (and via `workflow_dispatch`) to open or update a pull request whenever a newer stable Mihomo release is published. Repository Settings -> Actions -> General must allow GitHub Actions to create pull requests for the workflow to open PRs with `GITHUB_TOKEN`.

<a id="windows-nsis-build"></a>

## Windows NSIS installer build

Windows installer builds are locked to **NSIS 3.x** ([`packaging/windows/nsis/verve.nsi`](../packaging/windows/nsis/verve.nsi)):

```powershell
# Build release binaries, stage pinned Mihomo sidecar, compile the NSIS installer, pack the portable zip,
# and emit SHA-256 manifests
./scripts/build-nsis-installer.ps1

# Stage and verify payload inputs without requiring makensis locally
cargo build --locked -p verve-app -p verve-core -p verve-service
./scripts/tests/windows-maintenance.ps1
./scripts/build-nsis-installer.ps1 -SkipBuild -ReleaseDir target/debug -StageOnly
```

`verve.nsi` performs two-phase `.new` / `.old` transactional upgrades across all shipped binaries and bundled GeoData databases (rolling back every `.old` file in reverse order, restoring a previously running `verve-service`, and relaunching the previous `verve-app.exe` via `LaunchVerveAsUser` on mid-upgrade failure), and upgrades an already-registered non-disabled `verve-service` after commit via `--install --trusted-dir "$INSTDIR"` (when previously running) or `--install --no-start --trusted-dir "$INSTDIR"` (when previously stopped).

<a id="supply-chain-checks"></a>

## Supply chain and license notices

- [`deny.toml`](../deny.toml) is enforced by `cargo deny --locked check` in CI (a pinned cargo-deny release verified by SHA-256): RustSec advisories and yanked crates fail the build, `openssl-sys` / `native-tls` are banned (TLS goes through rustls), only crates.io is an allowed source, and every license must be on the GPL-3.0-or-later compatible allowlist. Fix findings by updating the dependency; when that is impossible, add an `ignore` / exception entry with a written reason. The standalone `fuzz/` workspace has its own `Cargo.lock` and is checked with `cargo deny --locked --manifest-path fuzz/Cargo.toml check advisories bans sources`; it is never distributed, so the license allowlist and the notices below do not cover it.
- zbus 5 requires at least 5.19.2 and is restricted to AccessKit, AT-SPI and ashpd in the Linux GPUI graph. The minimum versions for zbus 6 and zvariant are 6.10.0 and 5.15.2. CI excludes zbus 5 from Windows, macOS and headless Linux dependency trees.
- [`assets/THIRD-PARTY-LICENSES.txt`](../assets/THIRD-PARTY-LICENSES.txt) lists every crate linked into the shipped Windows binaries (`verve-app`, `verve-service`) with its license texts, plus the bundled Mihomo executable. The installer and the portable zip ship it next to `LICENSE`. Regenerate it whenever `Cargo.lock` changes; CI fails when it is stale:

```powershell
python scripts/third-party-licenses.py          # regenerate
python scripts/third-party-licenses.py --check  # verify (CI)
```

  Crates whose packages carry no license text get the SPDX standard text from [`scripts/licenses/`](../scripts/licenses/); the script names the missing file when a new one is needed.

<a id="local-checks"></a>

## Local checks

Windows CI skips Rust checks only for a nonempty pull request diff limited to Markdown under `docs/`, the standard root documentation and license, or GitHub issue and PR templates. Both paths of a rename count. Assets, crate-local Markdown, unknown paths, pushes, and manual runs require the full Rust checks. A failed PR diff stops the job. Run `pwsh -File scripts/tests/ci-changes.ps1` to verify the decision locally.

Before opening or updating a PR, run the checks matching your change scope:

```powershell
git diff --check origin/main
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
$env:RUSTDOCFLAGS = '-D warnings'; cargo doc --locked --workspace --no-deps --all-features
cargo test --locked --workspace --all-features
# When dependencies change
cargo deny --locked check
python scripts/third-party-licenses.py --check
```

Targeted headless checks during backend iteration:

```powershell
cargo test --locked -p verve-config -p verve-compiler -p verve-core
```

<a id="fuzzing"></a>

## Fuzzing

`fuzz/` is a standalone [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) workspace (it is not a member of the main workspace and has its own `Cargo.lock`) covering the privileged-service trust boundary:

| Target | What it fuzzes | Invariants |
| --- | --- | --- |
| `ipc_frame` | `verve-protocol` frame header/payload decoding of `IpcRequest` and `IpcResponse` | Never panics or over-allocates; every decoded message survives encode → decode unchanged. |
| `runtime_staging` | `verve-service` staging name and controller endpoint guards (`crates/verve-service/src/path_guard.rs`, compiled into the target via `#[path]`) | Accepted names are a single segment directly inside the runtime directory; the staged config name is always a safe `.yaml`/`.yml`; accepted endpoints stay in the `verve-mihomo-*` namespace. |
| `backup_archive` | `verve-sync` decrypted backup ZIP parsing (`verve_sync::fuzzing`, behind the `fuzzing` feature) | Never panics and respects the size limits; accepted `profiles/` / `overrides/` names cannot leave their directory. |

`path_guard.rs` must stay `std`-only so the fuzz target can include it. Run a target locally with a nightly toolchain and cargo-fuzz `0.13.2`:

```sh
cargo install cargo-fuzz --version 0.13.2 --locked
cd fuzz
cargo +nightly fuzz run ipc_frame -- -max_total_time=60
cargo +nightly fuzz run runtime_staging -- -max_total_time=60
cargo +nightly fuzz run backup_archive -- -max_total_time=60 -dict=backup_archive.dict
```

On Windows, AddressSanitizer needs `clang_rt.asan_dynamic-x86_64.dll` from the MSVC toolset (`VC\Tools\MSVC\<version>\bin\Hostx64\x64`) on `PATH`. The `Fuzz` workflow (`.github/workflows/fuzz.yml`) runs every target for 20 minutes each week on Linux with a cached corpus, runs a 60-second smoke on pull requests that touch the fuzzed code, and uploads crash inputs as artifacts. Reproduce a crash with `cargo +nightly fuzz run <target> <artifact>`. Remove `fuzz/target`, `fuzz/corpus` and `fuzz/artifacts` (all ignored) when you are done.
