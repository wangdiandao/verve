# `verve-protocol` v1 IPC Contract / v1 本地 IPC 稳定契约

This document defines the frozen `v1` wire protocol shared between `verve-app` (`verve-core`) and `verve-service`.

本文档定义 `verve-app`（`verve-core`）与 `verve-service` 之间已冻结的 `v1` 本地 IPC 通信契约。

## 1. Constants & Framing / 版本常量与帧格式

| Constant | Value | Meaning / 说明 |
| :--- | :--- | :--- |
| `PROTOCOL_VERSION_V1` (`PROTOCOL_VERSION`) | `1` (`u16`) | Frozen v1 wire version / 冻结的 v1 协议版本 |
| `MIN_SUPPORTED_PROTOCOL_VERSION` | `1` (`u16`) | Minimum accepted version / 最低支持版本 |
| `MAX_SUPPORTED_PROTOCOL_VERSION` | `1` (`u16`) | Maximum accepted version / 最高支持版本 |
| `FRAME_HEADER_LEN` | `4` (`usize`) | Little-endian `u32` payload length prefix / 4 字节小端长度头 |
| `MAX_FRAME_SIZE` (`MAX_FRAME_LEN`) | `65536` (`64 KiB`) | Max `postcard` payload bytes / 单帧最大载荷字节数 |
| `MAX_WIRE_FRAME_SIZE` | `65540` | Max total wire frame bytes / 单帧含头最大总字节数 |

Wire layout / 线缆帧布局：

```text
[ payload_len: u32 LE (4 bytes) ][ payload: postcard(message) (payload_len bytes) ]
```

- `payload_len > MAX_FRAME_SIZE` MUST fail with `ProtocolError::FrameTooLarge` (mapped to `ProtocolErrorCode::InvalidArgument` on the wire).
- Incomplete header or payload MUST fail with `ProtocolError::TruncatedFrame`.
- Trailing bytes after a frame or unconsumed trailing bytes inside `payload_len` MUST fail with `ProtocolError::TrailingBytes`.
- Corrupt `postcard` payloads (empty payload, unknown enum discriminant, invalid UTF-8, invalid boolean, truncated varint) MUST fail with `ProtocolError::Codec`.

## 2. Handshake & Version Negotiation / 握手与版本协商

1. Clients send `IpcRequest::Handshake { client_proto_ver }` first.
2. `verve-service` validates `client_proto_ver` via `negotiate_version(client_proto_ver)`:
   - Supported (`MIN_SUPPORTED_PROTOCOL_VERSION..=MAX_SUPPORTED_PROTOCOL_VERSION`): replies `IpcResponse::HandshakeAck { server_proto_ver, capabilities, running_pid }`.
   - Unsupported (e.g., `0`, `2`, `u16::MAX`): replies `IpcResponse::Error { code: ProtocolErrorCode::UnsupportedVersion, message }` and terminates the unnegotiated connection.

## 3. Frozen v1 Enum Discriminants / 冻结的 v1 枚举判别值

`postcard` encodes enum variants by zero-based declaration index (varint) and struct fields in declaration order.

### `IpcRequest` (`0..=5`)

| Index | Variant | Fields / 字段 |
| :---: | :--- | :--- |
| `0` | `Handshake` | `{ client_proto_ver: u16 }` |
| `1` | `StartKernel` | `{ kernel_id: String, bin_path: String, config_path: String, work_dir: String, ctrl_endpoint: String }` |
| `2` | `StopKernel` | *(unit)* |
| `3` | `RestartKernel` | `{ config_path: Option<String> }` |
| `4` | `QueryStatus` | *(unit)* |
| `5` | `ReadStderrTail` | `{ max_lines: u16 }` |

### `IpcResponse` (`0..=5`)

| Index | Variant | Fields / 字段 |
| :---: | :--- | :--- |
| `0` | `HandshakeAck` | `{ server_proto_ver: u16, capabilities: ServiceCapabilities, running_pid: Option<u32> }` |
| `1` | `KernelStarted` | `{ pid: u32, ctrl_endpoint: String }` |
| `2` | `Stopped` | *(unit)* |
| `3` | `Status` | `KernelServiceStatus` |
| `4` | `StderrTail` | `{ lines: Vec<String> }` |
| `5` | `Error` | `{ code: ProtocolErrorCode, message: String }` |

### Struct Field Order / 结构体字段顺序

- `ServiceCapabilities`: `(supports_tun: bool, supports_restart: bool, supports_stderr_tail: bool)`
- `KernelServiceStatus`: `(running: bool, pid: Option<u32>, kernel_id: Option<String>, ctrl_endpoint: Option<String>)`

### `ProtocolErrorCode` (`0..=7`)

| Index | Variant | Stable Name | Meaning / 说明 |
| :---: | :--- | :--- | :--- |
| `0` | `UnsupportedVersion` | `unsupported_version` | Incompatible client/server protocol version / 协议版本不兼容 |
| `1` | `Unauthorized` | `unauthorized` | OS peer credential or ACL check failed / 对端凭据鉴权失败 |
| `2` | `InvalidArgument` | `invalid_argument` | Malformed frame or invalid request argument / 帧格式或参数非法 |
| `3` | `UntrustedBinary` | `untrusted_binary` | Binary outside trusted dirs or SHA-256 mismatch / 内核路径或哈希不受信任 |
| `4` | `AlreadyRunning` | `already_running` | Supervised kernel process already active / 内核已在运行 |
| `5` | `NotRunning` | `not_running` | No supervised kernel process is active / 当前无运行中内核 |
| `6` | `SpawnFailed` | `spawn_failed` | OS process spawn or supervision failed / 内核拉起失败 |
| `7` | `Internal` | `internal` | Unexpected internal service error / 服务内部错误 |

## 4. Compatibility Guarantee / 兼容性保证

- Within `v1`, existing variant indices, field orders, field types, and framing rules are **immutable** and locked by golden byte fixtures in `crates/verve-protocol/src/lib.rs`.
- Any breaking wire change requires introducing `PROTOCOL_VERSION_V2` (`2`) and explicit negotiation during `Handshake`.
