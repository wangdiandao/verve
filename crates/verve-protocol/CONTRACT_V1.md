# `verve-protocol` IPC Contract (`v1`)

This document defines the local IPC wire contract between `verve-app` (`verve-core`) and the privileged `verve-service`. It is the single source of truth for protocol version `1`. Verve has no earlier compatible protocol: previous pre-release builds spoke incompatible versions and must reinstall the service.

## 1. Constants & framing

| Constant | Value | Meaning |
| :--- | :--- | :--- |
| `PROTOCOL_VERSION` | `1` (`u16`) | The only supported wire version |
| `FRAME_HEADER_LEN` | `4` (`usize`) | Little-endian `u32` payload length prefix |
| `MAX_FRAME_SIZE` (`MAX_FRAME_LEN`) | `65536` (`64 KiB`) | Maximum `postcard` payload bytes |
| `MAX_STDERR_TAIL_PAYLOAD_BYTES` | `49152` (`48 KiB`) | Maximum stderr tail payload budget |
| `WINDOWS_SERVICE_NAME` | `"verve-service"` | Windows SCM service name |
| `WINDOWS_DEFAULT_SERVICE_ENDPOINT` | `\\.\pipe\verve-service` | Windows Named Pipe |
| `MACOS_DEFAULT_SERVICE_ENDPOINT` | `/var/run/verve/verve-service.sock` | macOS Unix socket |
| `LINUX_DEFAULT_SERVICE_ENDPOINT` | `/run/verve/verve-service.sock` | Linux Unix socket |

Wire layout:

```text
[ payload_len: u32 LE (4 bytes) ][ payload: postcard(message) (payload_len bytes) ]
```

Decoders reject oversized frames (`FrameTooLarge`), short reads (`TruncatedFrame`), and bytes after the frame or left unconsumed inside the payload (`TrailingBytes`). `postcard` encodes enums by zero-based variant order and structs by field order, so **variant and field order are part of the contract**.

## 2. Handshake & version negotiation

1. The client MUST send `IpcRequest::Handshake { client_proto_ver: PROTOCOL_VERSION }` first on every connection. Mutating requests (`StartKernel`, `StopKernel`, `RestartKernel`, `StageRuntime`) sent before a successful handshake are rejected with `InvalidArgument`.
2. Negotiation is strict equality. Any other `client_proto_ver` gets `IpcResponse::Error { code: UnsupportedVersion, .. }` and the server closes the connection. The client also rejects a `HandshakeAck` whose `server_proto_ver` is not `PROTOCOL_VERSION`.
3. **Stability anchor:** every future protocol version MUST keep `IpcRequest::Handshake` (discriminant `0`, `{ client_proto_ver: u16 }`) and `IpcResponse::Error` (discriminant `5`, `{ code, message }`) byte-identical, and `ProtocolErrorCode::UnsupportedVersion` at discriminant `0`. A mismatched app/service pair then always produces a clean `UnsupportedVersion` instead of codec corruption. Golden byte tests in `verve-protocol` lock this.

## 3. Enum discriminants

### `IpcRequest` (`0..=6`)

| Index | Variant | Fields |
| :---: | :--- | :--- |
| `0` | `Handshake` | `{ client_proto_ver: u16 }` |
| `1` | `StartKernel` | `{ kernel_id, bin_path, config_path, work_dir, ctrl_endpoint }` (all `String`) |
| `2` | `StopKernel` | *(unit)* |
| `3` | `RestartKernel` | `{ config_path: Option<String> }` |
| `4` | `QueryStatus` | *(unit)* |
| `5` | `ReadStderrTail` | `{ max_lines: u16 }` |
| `6` | `StageRuntime` | `{ config_path: PathBuf, work_dir: PathBuf }` |

### `IpcResponse` (`0..=6`)

| Index | Variant | Fields |
| :---: | :--- | :--- |
| `0` | `HandshakeAck` | `{ server_proto_ver: u16, capabilities: ServiceCapabilities, running_pid: Option<u32>, service_version: String, feature_flags: Vec<String>, policy: ServicePolicySummary }` |
| `1` | `KernelStarted` | `{ pid: u32, ctrl_endpoint: String }` |
| `2` | `Stopped` | *(unit)* |
| `3` | `Status` | `KernelServiceStatus { running, pid, kernel_id, ctrl_endpoint, last_exit_reason, restart_count, staged_config_path }` |
| `4` | `StderrTail` | `{ lines: Vec<String> }` |
| `5` | `Error` | `{ code: ProtocolErrorCode, message: String }` |
| `6` | `RuntimeStaged` | `{ config_path: PathBuf, work_dir: PathBuf }` |

### `ProtocolErrorCode` (`0..=7`)

| Index | Code | Meaning / client action |
| :---: | :--- | :--- |
| `0` | `UnsupportedVersion` | App and service versions differ: reinstall / repair the service |
| `1` | `Unauthorized` | Peer is not SYSTEM / root, an elevated administrator, or the recorded owner (or the client rejected a foreign pipe server): repair the service as the desktop user |
| `2` | `InvalidArgument` | Bad path, argument, or request ordering |
| `3` | `UntrustedBinary` | Kernel path outside trusted directories, or kernel digest not pinned: re-run service install / repair to approve the binary |
| `4` | `AlreadyRunning` | A supervised kernel is already running |
| `5` | `NotRunning` | No supervised kernel is running |
| `6` | `SpawnFailed` | Spawn failed or the kernel exited immediately (message carries the stderr tail) |
| `7` | `Internal` | Unexpected service error |

### Structs

- `ServiceCapabilities { supports_tun, supports_restart, supports_stderr_tail, supports_stage_runtime, supports_graceful_stop }` (all `bool`). `ServiceCapabilities::all()` is what the current service advertises.
- `ServicePolicySummary { trusted_dirs: Vec<String>, pinned_sha256_count: u32, runtime_dir: Option<String> }`.
- Feature flags (`default_feature_flags()`): `stage-runtime`, `graceful-stop`, `runtime-isolation`, `orphan-cleanup`, `kernel-snapshot`, `owner-only-ipc`.

## 4. Security semantics

These are behavioural guarantees of `verve-service` that clients rely on. The service itself contains no business logic: it validates, copies, and supervises.

1. **Endpoint access.** The service records an owner account at install time (`--owner`: a Windows SID or Unix uid, supplied by the unelevated app). The Windows pipe DACL is `D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0012019b;;;<owner>)`: SYSTEM and Administrators get full control, the owner gets read/write without `FILE_CREATE_PIPE_INSTANCE`, network logons are denied, and no other account has access. After connecting, the server checks the client token and admits only SYSTEM, the owner, the service's own account, or a token with an enabled Administrators group. AppContainer tokens are rejected. Without a recorded owner the service fails closed to SYSTEM and administrators only. Unix sockets are `0600` and owned by the owner uid; peers must be root, the server uid, or the owner uid.
2. **Server verification.** On Windows the client checks that the pipe server process is the one the SCM reports for `verve-service`, or runs as the client's own user, so it does not talk to a squatted pipe.
3. **Kernel binary trust.** `StartKernel.bin_path` must be a regular, non-symlink and non-reparse file inside a configured trusted directory. Files in user-writable locations additionally need a pinned SHA-256 (`--allow-sha256`). The service never executes `bin_path` itself. It copies the file into `<runtime_dir>/kernel/mihomo[.exe]`, which only SYSTEM/root and Administrators can write, and hashes exactly the bytes it writes. When pins exist, the hash of that copy must match a pin. Only the verified copy is spawned, with its working directory in the protected kernel directory. Replacing the source after the check therefore cannot change what runs.
4. **Kernel updates.** For a binary in a protected install directory (no pins), every start and restart re-copies the current file, so kernel updates apply automatically. For a pinned binary, a changed file yields `UntrustedBinary` with an actionable message. The app recovers by re-running the elevated service install, which pins the new digest. A failed restart keeps the running kernel online.
5. **Kernel controller endpoint.** `StartKernel.ctrl_endpoint` must be in the Verve kernel namespace, otherwise the service returns `InvalidArgument`: `\\.\pipe\verve-mihomo-<slug>` on Windows, or on Unix an absolute `verve-mihomo-<slug>.sock` path without `.`/`..` components whose existing entry, if any, is a socket (`<slug>` is `[A-Za-z0-9_-]{1,128}`). The service pins it with `-ext-ctl-pipe` (Windows) or `-ext-ctl-unix` (Unix), so the staged YAML cannot move the controller; on Windows it also pins `-ext-ctl-unix` to `<runtime_dir>\ctl.sock`. On Windows, Mihomo's controller pipe receives `LISTEN_NAMEDPIPE_SDDL = D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0012019b;;;<owner>)`.
6. **Runtime staging.** `StageRuntime` and `StartKernel` copy only the config and allowlisted non-executable assets into the protected runtime directory, rejecting symlinks, reparse points, and names that are not a single safe path segment. The kernel runs with an empty environment plus a fixed system allowlist, with its temporary directory inside the runtime directory.
