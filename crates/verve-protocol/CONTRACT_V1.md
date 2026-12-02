# `verve-protocol` IPC Contract (`v1` -> `v2`)

This document defines the versioned local IPC wire contract shared between `verve-app` (`verve-core`) and `verve-service`.

## 1. Constants & Framing

| Constant | Value | Meaning |
| :--- | :--- | :--- |
| `PROTOCOL_VERSION_V1` | `1` (`u16`) | Legacy v1 wire version (rejected with `UnsupportedVersion` by v2 peers) |
| `PROTOCOL_VERSION_V2` (`PROTOCOL_VERSION`) | `2` (`u16`) | Current v2 wire version |
| `FRAME_HEADER_LEN` | `4` (`usize`) | Little-endian `u32` payload length prefix |
| `MAX_FRAME_SIZE` (`MAX_FRAME_LEN`) | `65536` (`64 KiB`) | Max `postcard` payload bytes |
| `MAX_STDERR_TAIL_PAYLOAD_BYTES` | `49152` (`48 KiB`) | Max stderr tail payload budget |
| `WINDOWS_SERVICE_NAME` | `"verve-service"` | Canonical Windows SCM service name |

Wire layout:

```text
[ payload_len: u32 LE (4 bytes) ][ payload: postcard(message) (payload_len bytes) ]
```

## 2. Handshake & Version Negotiation

1. Clients MUST send `IpcRequest::Handshake { client_proto_ver }` first on every connection before issuing mutating commands (`StartKernel`, `StopKernel`, `RestartKernel`, `StageRuntime`).
2. `IpcRequest::Handshake` (discriminant `0`) and `IpcResponse::Error` (discriminant `5`) keep identical wire bytes across `v1` and `v2`, ensuring clean `UnsupportedVersion` diagnostics if an older `verve-service` is still installed.

## 3. Enum Discriminants (`v2`)

### `IpcRequest` (`0..=6`)

| Index | Variant | Fields |
| :---: | :--- | :--- |
| `0` | `Handshake` | `{ client_proto_ver: u16 }` |
| `1` | `StartKernel` | `{ kernel_id, bin_path, config_path, work_dir, ctrl_endpoint }` |
| `2` | `StopKernel` | *(unit)* |
| `3` | `RestartKernel` | `{ config_path: Option<String> }` |
| `4` | `QueryStatus` | *(unit)* |
| `5` | `ReadStderrTail` | `{ max_lines: u16 }` |
| `6` | `StageRuntime` | `{ config_path: PathBuf, work_dir: PathBuf }` |

### `IpcResponse` (`0..=6`)

| Index | Variant | Fields |
| :---: | :--- | :--- |
| `0` | `HandshakeAck` | `{ server_proto_ver, capabilities, running_pid, service_version, feature_flags, policy }` |
| `1` | `KernelStarted` | `{ pid: u32, ctrl_endpoint: String }` |
| `2` | `Stopped` | *(unit)* |
| `3` | `Status` | `KernelServiceStatus` (`running`, `pid`, `kernel_id`, `ctrl_endpoint`, `last_exit_reason`, `restart_count`, `staged_config_path`) |
| `4` | `StderrTail` | `{ lines: Vec<String> }` |
| `5` | `Error` | `{ code: ProtocolErrorCode, message: String }` |
| `6` | `RuntimeStaged` | `{ config_path: PathBuf, work_dir: PathBuf }` |
