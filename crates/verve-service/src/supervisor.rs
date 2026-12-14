//! Anti-zombie kernel process supervisor, isolated runtime staging, orphan cleanup,
//! and IPC request dispatcher.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use verve_protocol::{
    IpcRequest, IpcResponse, KernelServiceStatus, MAX_STDERR_TAIL_PAYLOAD_BYTES, PROTOCOL_VERSION,
    ProtocolErrorCode, ServiceCapabilities, check_protocol_version, default_feature_flags,
};

use crate::allowlist::{SecurityPolicy, ValidatedStartArgs};
use crate::path_guard::{sanitize_staged_config_filename, staged_child_path};

/// Default bounded capacity of retained stderr lines.
const STDERR_RING_CAPACITY: usize = 256;

/// Maximum UTF-8 byte length stored per single stderr line before truncation.
const MAX_STDERR_LINE_BYTES: usize = 2048;

/// Maximum config file size allowed during runtime staging (32 MiB).
const MAX_STAGED_CONFIG_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum individual asset file size copied during runtime staging (64 MiB).
const MAX_STAGED_ASSET_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum number of asset files staged per `stage_runtime_assets` call.
const MAX_STAGED_ASSET_FILES: usize = 512;

/// Maximum recursion depth for allowlisted subdirectories during asset staging.
const MAX_STAGED_SUBDIR_DEPTH: usize = 4;

/// Threshold below which asset files are unconditionally overwritten on stage to keep
/// rapid updates deterministic even within 1-second filesystem mtime granularity.
const ALWAYS_COPY_THRESHOLD_BYTES: u64 = 256 * 1024;

/// Brief post-spawn observation window to detect immediate kernel startup crashes and surface
/// captured stderr directly in the `SpawnFailed` response.
const EARLY_EXIT_CHECK_WINDOW: Duration = Duration::from_millis(150);

/// Polling interval for early-exit and graceful-stop waits.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Graceful stop timeout on Unix after sending `SIGTERM` before escalating to `SIGKILL`.
#[cfg(unix)]
const GRACEFUL_STOP_TIMEOUT_UNIX: Duration = Duration::from_secs(3);

/// Graceful stop timeout on Windows after sending `CTRL_BREAK_EVENT` before `TerminateProcess`.
#[cfg(windows)]
const GRACEFUL_STOP_TIMEOUT_WINDOWS: Duration = Duration::from_millis(2500);

/// Filename for the persisted orphan PID record inside the service-private runtime directory.
const ORPHAN_PID_RECORD_FILE: &str = "runtime_pid.json";

/// Protected subdirectory of the runtime directory holding the verified kernel snapshot.
const KERNEL_SNAPSHOT_SUBDIR: &str = "kernel";

/// Monotonic counter keeping fallback temporary runtime directories unique per supervisor instance.
static RUNTIME_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Non-executable asset file extensions permitted in general runtime and provider directories.
const ALLOWED_ASSET_EXTENSIONS: &[&str] = &[
    "mmdb", "metadb", "dat", "yaml", "yml", "txt", "mrs", "list", "json", "crt", "pem", "key",
    "cer", "der",
];

/// Additional static web asset extensions permitted ONLY inside `ui` / `dashboard` directories.
const ALLOWED_UI_ASSET_EXTENSIONS: &[&str] = &[
    "html", "htm", "css", "svg", "png", "jpg", "jpeg", "webp", "ico", "woff", "woff2", "ttf",
    "map", "js", "mjs",
];

/// Executable or library extensions explicitly denied everywhere (defense-in-depth).
const DENIED_EXECUTABLE_EXTENSIONS: &[&str] = &[
    "dll", "exe", "sys", "bat", "cmd", "ps1", "vbs", "scr", "com", "msi", "so", "dylib", "sh",
    "py", "rb", "pl",
];

/// Allowlisted subdirectories staged recursively from caller `work_dir`.
const ALLOWED_ASSET_SUBDIRS: &[&str] = &[
    "providers",
    "ruleset",
    "rulesets",
    "proxy_providers",
    "rule_providers",
    "rules",
    "geo",
    "certs",
    "ui",
    "dashboard",
];

/// Subdirectories where extensionless files (for example `./providers/airport1`) are permitted.
const EXTENSIONLESS_ALLOWED_SUBDIRS: &[&str] = &[
    "providers",
    "ruleset",
    "rulesets",
    "proxy_providers",
    "rule_providers",
    "rules",
];

/// Subdirectories representing static web dashboards where `.html`/`.css`/`.js` assets are allowed.
const UI_ASSET_SUBDIRS: &[&str] = &["ui", "dashboard"];

/// Subdirectories whose contents are strictly user-staged (not written at runtime by Mihomo),
/// so stale files removed from `source_work_dir` can be safely pruned from `service-runtime`.
const PRUNABLE_ASSET_SUBDIRS: &[&str] = &["certs", "ui", "dashboard"];

/// GeoData extensions that Mihomo itself can update in-place inside `service-runtime` (via
/// `POST /configs/geo`); newer service-side copies must not be overwritten by older user copies,
/// and service-downloaded copies must not be pruned.
const GEODATA_EXTENSIONS: &[&str] = &["mmdb", "metadb", "dat"];

/// Filenames skipped during top-level asset copy and pruning so service-managed state is preserved.
const SKIPPED_TOP_LEVEL_FILES: &[&str] = &[
    "cache.db",
    "cache.db-wal",
    "cache.db-shm",
    "ctl.sock",
    ORPHAN_PID_RECORD_FILE,
    "sysproxy_takeover.json",
    "last_known_good.yaml",
];

/// Persisted identity of the supervised kernel child for safe startup orphan cleanup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct OrphanPidRecord {
    /// OS process ID.
    pub pid: u32,
    /// Canonical/spawn-safe executable path of the kernel binary.
    pub exe_path: PathBuf,
    /// Unix epoch timestamp in milliseconds when the kernel was spawned.
    pub started_at_unix_ms: u64,
    /// Windows 64-bit `FILETIME` process creation timestamp (if available).
    pub windows_creation_time: Option<u64>,
}

#[derive(Debug)]
struct StderrRingBuffer {
    capacity: usize,
    lines: VecDeque<String>,
}

impl StderrRingBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            lines: VecDeque::with_capacity(capacity.min(1024)),
        }
    }

    fn push_line(&mut self, line: String) {
        if self.capacity == 0 {
            return;
        }
        let bounded = truncate_utf8_line(line, MAX_STDERR_LINE_BYTES);
        if self.lines.len() >= self.capacity {
            self.lines.pop_front();
        }
        self.lines.push_back(bounded);
    }

    fn tail_bounded(&self, max_lines: usize, max_total_bytes: usize) -> Vec<String> {
        if max_lines == 0 || max_total_bytes == 0 || self.lines.is_empty() {
            return Vec::new();
        }

        let mut selected = Vec::new();
        let mut total_bytes = 0usize;
        for line in self.lines.iter().rev().take(max_lines) {
            // Reserve 8 bytes per line for postcard length varint + vector framing overhead.
            let line_cost = line.len().saturating_add(8);
            if total_bytes.saturating_add(line_cost) > max_total_bytes {
                if selected.is_empty() && max_total_bytes > 16 {
                    let truncated = truncate_utf8_line(line.clone(), max_total_bytes - 16);
                    selected.push(truncated);
                }
                break;
            }
            total_bytes = total_bytes.saturating_add(line_cost);
            selected.push(line.clone());
        }
        selected.reverse();
        selected
    }
}

fn truncate_utf8_line(line: String, max_bytes: usize) -> String {
    if line.len() <= max_bytes {
        return line;
    }
    const SUFFIX: &str = "...[truncated]";
    let budget = max_bytes.saturating_sub(SUFFIX.len());
    let mut end = budget.min(line.len());
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + SUFFIX.len());
    out.push_str(&line[..end]);
    out.push_str(SUFFIX);
    out
}

#[derive(Debug)]
struct SupervisedChild {
    kernel_id: String,
    /// Caller-supplied source binary (re-snapshotted and re-verified on restart).
    bin_path: PathBuf,
    source_work_dir: PathBuf,
    source_config_path: PathBuf,
    staged_config_path: PathBuf,
    ctrl_endpoint: String,
    pid: u32,
    child: Child,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    #[cfg(windows)]
    job: Option<crate::platform::KillOnCloseJob>,
    #[cfg(unix)]
    pgid: Option<i32>,
    #[cfg(unix)]
    socket_acl_task: Option<JoinHandle<()>>,
}

/// Privileged single-kernel process supervisor serving [`IpcRequest`] primitives.
#[derive(Debug)]
pub struct ServiceSupervisor {
    policy: SecurityPolicy,
    runtime_dir: PathBuf,
    cleanup_runtime_dir_on_drop: bool,
    active: Option<SupervisedChild>,
    stderr_ring: Arc<Mutex<StderrRingBuffer>>,
    last_exit_reason: Option<String>,
    restart_count: u32,
    staged_config_path: Option<PathBuf>,
}

impl ServiceSupervisor {
    /// Creates a new supervisor enforcing `policy` with a temporary runtime directory for tests.
    #[cfg(test)]
    pub fn new(policy: SecurityPolicy) -> Self {
        Self::with_runtime_dir(policy, None)
    }

    /// Creates a new supervisor enforcing `policy` and staging kernel runtime files into
    /// `runtime_dir` (or the platform default protected runtime directory when `None`).
    pub fn with_runtime_dir(policy: SecurityPolicy, runtime_dir: Option<PathBuf>) -> Self {
        let (resolved_dir, cleanup_on_drop) = match runtime_dir {
            Some(dir) => (dir, false),
            None => default_or_fallback_runtime_dir(),
        };

        Self {
            policy,
            runtime_dir: resolved_dir,
            cleanup_runtime_dir_on_drop: cleanup_on_drop,
            active: None,
            stderr_ring: Arc::new(Mutex::new(StderrRingBuffer::new(STDERR_RING_CAPACITY))),
            last_exit_reason: None,
            restart_count: 0,
            staged_config_path: None,
        }
    }

    /// Returns the service-private runtime directory used for staged configs and kernel assets.
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    /// Returns the owner account (Windows SID / Unix uid) recorded at install time, if any.
    pub fn owner(&self) -> Option<&str> {
        self.policy.owner.as_deref()
    }

    /// Checks for a persisted `runtime_pid.json` left by a crashed service instance, verifies
    /// process identity (PID + executable path + creation time), terminates any confirmed
    /// orphaned kernel process, and removes the stale PID record.
    pub fn cleanup_orphaned_kernel(&mut self) {
        let record_path = self.orphan_pid_record_path();
        let Ok(raw) = std::fs::read(&record_path) else {
            return;
        };
        match serde_json::from_slice::<OrphanPidRecord>(&raw) {
            Ok(record) => {
                let exe_str = record.exe_path.to_string_lossy();
                if crate::platform::terminate_verified_orphan(
                    record.pid,
                    &exe_str,
                    record.windows_creation_time,
                ) {
                    tracing::warn!(
                        pid = record.pid,
                        exe = %record.exe_path.display(),
                        "terminated orphaned kernel process from previous service session"
                    );
                } else {
                    tracing::debug!(
                        pid = record.pid,
                        exe = %record.exe_path.display(),
                        "stale orphan PID record no longer matched a live kernel process"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    path = %record_path.display(),
                    error = %err,
                    "ignoring corrupt orphan PID record"
                );
            }
        }
        let _ = std::fs::remove_file(&record_path);
    }

    /// Handles a single decoded [`IpcRequest`] and produces an [`IpcResponse`].
    pub async fn handle_request(&mut self, request: IpcRequest) -> IpcResponse {
        match request {
            IpcRequest::Handshake { client_proto_ver } => {
                self.handle_handshake(client_proto_ver).await
            }
            IpcRequest::StartKernel {
                kernel_id,
                bin_path,
                config_path,
                work_dir,
                ctrl_endpoint,
            } => {
                self.handle_start(
                    &kernel_id,
                    &bin_path,
                    &work_dir,
                    &config_path,
                    &ctrl_endpoint,
                )
                .await
            }
            IpcRequest::StopKernel => self.handle_stop().await,
            IpcRequest::RestartKernel { config_path } => {
                self.handle_restart(config_path.as_deref()).await
            }
            IpcRequest::QueryStatus => self.handle_query_status().await,
            IpcRequest::ReadStderrTail { max_lines } => self.handle_read_stderr(max_lines),
            IpcRequest::StageRuntime {
                config_path,
                work_dir,
            } => self.handle_stage_runtime(&config_path, &work_dir),
        }
    }

    /// Gracefully stops any running supervised child process during daemon shutdown.
    pub async fn shutdown(&mut self) {
        if let Some(child) = self.active.take() {
            stop_child(child).await;
        }
        self.remove_orphan_pid_record();
    }

    fn orphan_pid_record_path(&self) -> PathBuf {
        self.runtime_dir.join(ORPHAN_PID_RECORD_FILE)
    }

    fn write_orphan_pid_record(&self, pid: u32, bin_path: &Path) {
        let windows_creation_time = crate::platform::current_process_creation_time(pid);

        let started_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);

        let record = OrphanPidRecord {
            pid,
            exe_path: to_spawn_path(bin_path),
            started_at_unix_ms,
            windows_creation_time,
        };
        if let Ok(bytes) = serde_json::to_vec(&record) {
            let path = self.orphan_pid_record_path();
            if let Err(err) = std::fs::write(&path, bytes) {
                tracing::debug!(
                    path = %path.display(),
                    error = %err,
                    "failed to persist orphan PID record"
                );
            }
        }
    }

    fn remove_orphan_pid_record(&self) {
        let _ = std::fs::remove_file(self.orphan_pid_record_path());
    }

    async fn reap_if_exited(&mut self) {
        let exit_outcome = match self.active.as_mut() {
            Some(entry) => match entry.child.try_wait() {
                Ok(Some(status)) => Some(Ok(status)),
                Ok(None) => None,
                Err(err) => Some(Err(err)),
            },
            None => None,
        };

        if let Some(outcome) = exit_outcome
            && let Some(mut entry) = self.active.take()
        {
            #[cfg(windows)]
            {
                entry.job = None;
            }
            #[cfg(unix)]
            if let Some(task) = entry.socket_acl_task.take() {
                task.abort();
            }
            drain_output_tasks(
                entry.stdout_task.take(),
                entry.stderr_task.take(),
                Duration::from_millis(250),
            )
            .await;
            self.remove_orphan_pid_record();

            let tail = self
                .stderr_ring
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tail_bounded(3, 1024);
            let reason = match outcome {
                Ok(status) => format_exit_reason(status, &tail),
                Err(err) => format!("failed to poll kernel exit status: {err}"),
            };
            tracing::warn!(pid = entry.pid, reason = %reason, "supervised kernel exited");
            self.last_exit_reason = Some(reason);
        }
    }

    async fn running_pid(&mut self) -> Option<u32> {
        self.reap_if_exited().await;
        self.active.as_ref().map(|entry| entry.pid)
    }

    async fn handle_handshake(&mut self, client_proto_ver: u16) -> IpcResponse {
        if let Err(err) = check_protocol_version(client_proto_ver) {
            return IpcResponse::Error {
                code: ProtocolErrorCode::UnsupportedVersion,
                message: format!(
                    "{err}; reinstall or repair the Verve service so the app and service versions match"
                ),
            };
        }

        let running_pid = self.running_pid().await;
        IpcResponse::HandshakeAck {
            server_proto_ver: PROTOCOL_VERSION,
            capabilities: ServiceCapabilities::all(),
            running_pid,
            service_version: env!("CARGO_PKG_VERSION").to_owned(),
            feature_flags: default_feature_flags(),
            policy: self.policy.summary(Some(&self.runtime_dir)),
        }
    }

    fn handle_stage_runtime(&mut self, config_path: &Path, work_dir: &Path) -> IpcResponse {
        let (canon_config, canon_work_dir) =
            match self.policy.validate_stage_inputs(config_path, work_dir) {
                Ok(paths) => paths,
                Err(err) => {
                    return IpcResponse::Error {
                        code: err.code,
                        message: err.message,
                    };
                }
            };

        match stage_runtime_assets(&self.runtime_dir, &canon_config, &canon_work_dir) {
            Ok((staged_config, staged_work_dir)) => {
                self.staged_config_path = Some(staged_config.clone());
                IpcResponse::RuntimeStaged {
                    config_path: staged_config,
                    work_dir: staged_work_dir,
                }
            }
            Err(message) => IpcResponse::Error {
                code: ProtocolErrorCode::Internal,
                message,
            },
        }
    }

    async fn handle_start(
        &mut self,
        kernel_id: &str,
        bin_path: &str,
        work_dir: &str,
        config_path: &str,
        ctrl_endpoint: &str,
    ) -> IpcResponse {
        if let Some(pid) = self.running_pid().await {
            return IpcResponse::Error {
                code: ProtocolErrorCode::AlreadyRunning,
                message: format!("kernel process is already running (pid {pid})"),
            };
        }

        let validated = match self.policy.validate_start(
            kernel_id,
            bin_path,
            work_dir,
            config_path,
            ctrl_endpoint,
        ) {
            Ok(args) => args,
            Err(err) => {
                return IpcResponse::Error {
                    code: err.code,
                    message: err.message,
                };
            }
        };

        let exec_path = match self.snapshot_kernel(&validated.bin_path) {
            Ok(path) => path,
            Err(resp) => return resp,
        };

        match self.spawn_validated(validated, exec_path).await {
            Ok((pid, endpoint)) => {
                self.last_exit_reason = None;
                IpcResponse::KernelStarted {
                    pid,
                    ctrl_endpoint: endpoint,
                }
            }
            Err(message) => IpcResponse::Error {
                code: ProtocolErrorCode::SpawnFailed,
                message,
            },
        }
    }

    async fn handle_stop(&mut self) -> IpcResponse {
        self.reap_if_exited().await;
        let Some(entry) = self.active.take() else {
            return IpcResponse::Error {
                code: ProtocolErrorCode::NotRunning,
                message: "no supervised kernel process is running".into(),
            };
        };

        stop_child(entry).await;
        self.remove_orphan_pid_record();
        self.last_exit_reason = Some(verve_protocol::CLIENT_STOP_EXIT_REASON.into());
        IpcResponse::Stopped
    }

    async fn handle_restart(&mut self, next_config_path: Option<&str>) -> IpcResponse {
        self.reap_if_exited().await;
        let Some(current) = self.active.as_ref() else {
            return IpcResponse::Error {
                code: ProtocolErrorCode::NotRunning,
                message: "no supervised kernel process is running".into(),
            };
        };

        let kernel_id = current.kernel_id.clone();
        let bin_path = current.bin_path.clone();
        let source_work_dir = current.source_work_dir.clone();
        let ctrl_endpoint = current.ctrl_endpoint.clone();
        let target_config = match next_config_path {
            Some(path) => match self.policy.validate_config_path(path) {
                Ok(validated) => validated,
                Err(err) => {
                    return IpcResponse::Error {
                        code: err.code,
                        message: err.message,
                    };
                }
            },
            None => current.source_config_path.clone(),
        };

        // Re-validate before stopping so an invalid restart request keeps the active kernel online.
        let validated = match self.policy.validate_start(
            &kernel_id,
            &bin_path.to_string_lossy(),
            &source_work_dir.to_string_lossy(),
            &target_config.to_string_lossy(),
            &ctrl_endpoint,
        ) {
            Ok(args) => args,
            Err(err) => {
                return IpcResponse::Error {
                    code: err.code,
                    message: err.message,
                };
            }
        };

        // Snapshot (copy + verify) before stopping so an unapproved binary keeps the active kernel
        // online. Replacing the running image is safe: the old file is displaced, not truncated.
        let exec_path = match self.snapshot_kernel(&validated.bin_path) {
            Ok(path) => path,
            Err(resp) => return resp,
        };

        if let Some(entry) = self.active.take() {
            stop_child(entry).await;
            self.remove_orphan_pid_record();
        }

        match self.spawn_validated(validated, exec_path).await {
            Ok((pid, endpoint)) => {
                self.restart_count = self.restart_count.saturating_add(1);
                self.last_exit_reason = None;
                IpcResponse::KernelStarted {
                    pid,
                    ctrl_endpoint: endpoint,
                }
            }
            Err(message) => IpcResponse::Error {
                code: ProtocolErrorCode::SpawnFailed,
                message,
            },
        }
    }

    async fn handle_query_status(&mut self) -> IpcResponse {
        self.reap_if_exited().await;
        let staged_config = self
            .active
            .as_ref()
            .map(|entry| entry.staged_config_path.as_path())
            .or(self.staged_config_path.as_deref())
            .map(|p| to_spawn_path(p).to_string_lossy().into_owned());

        match &self.active {
            Some(entry) => IpcResponse::Status(KernelServiceStatus {
                running: true,
                pid: Some(entry.pid),
                kernel_id: Some(entry.kernel_id.clone()),
                ctrl_endpoint: Some(entry.ctrl_endpoint.clone()),
                last_exit_reason: self.last_exit_reason.clone(),
                restart_count: self.restart_count,
                staged_config_path: staged_config,
            }),
            None => IpcResponse::Status(KernelServiceStatus {
                running: false,
                pid: None,
                kernel_id: None,
                ctrl_endpoint: None,
                last_exit_reason: self.last_exit_reason.clone(),
                restart_count: self.restart_count,
                staged_config_path: staged_config,
            }),
        }
    }

    fn handle_read_stderr(&self, max_lines: u16) -> IpcResponse {
        let lines = self
            .stderr_ring
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .tail_bounded(max_lines as usize, MAX_STDERR_TAIL_PAYLOAD_BYTES);
        IpcResponse::StderrTail { lines }
    }

    fn kernel_dir(&self) -> PathBuf {
        self.runtime_dir.join(KERNEL_SNAPSHOT_SUBDIR)
    }

    /// Copies and verifies the source kernel into the protected kernel directory.
    fn snapshot_kernel(&self, source: &Path) -> Result<PathBuf, IpcResponse> {
        self.policy
            .snapshot_kernel(source, &self.kernel_dir())
            .map_err(|err| IpcResponse::Error {
                code: err.code,
                message: err.message,
            })
    }

    async fn spawn_validated(
        &mut self,
        args: ValidatedStartArgs,
        exec_path: PathBuf,
    ) -> Result<(u32, String), String> {
        self.stderr_ring
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .lines
            .clear();

        let (staged_config, staged_work_dir) =
            stage_runtime_assets(&self.runtime_dir, &args.config_path, &args.work_dir)?;
        self.staged_config_path = Some(staged_config.clone());

        #[cfg(windows)]
        {
            if crate::platform::current_process_user_sid()
                .is_ok_and(|sid| sid == crate::platform::LOCAL_SYSTEM_SID)
            {
                crate::platform::ensure_mihomo_firewall_rule(&exec_path);
            }
        }

        let mut cmd = build_kernel_command(
            &exec_path,
            &staged_work_dir,
            &staged_config,
            &args.ctrl_endpoint,
            self.policy.owner.as_deref(),
        );
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("failed to spawn kernel process: {err}"))?;

        let pid = child
            .id()
            .ok_or_else(|| "spawned kernel process has no PID".to_owned())?;

        #[cfg(windows)]
        let job =
            child.raw_handle().and_then(|handle| {
                match crate::platform::KillOnCloseJob::attach(handle) {
                    Ok(job) => Some(job),
                    Err(err) => {
                        tracing::warn!(
                            pid,
                            error = %err,
                            "failed to attach kernel child to Windows kill-on-close Job Object"
                        );
                        None
                    }
                }
            });

        #[cfg(unix)]
        let pgid = i32::try_from(pid).ok();

        let mut stdout_task = child.stdout.take().map(|stdout| {
            let ring = Arc::clone(&self.stderr_ring);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    ring.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push_line(line);
                }
            })
        });

        let mut stderr_task = child.stderr.take().map(|stderr| {
            let ring = Arc::clone(&self.stderr_ring);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    ring.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push_line(line);
                }
            })
        });

        // Observe briefly to catch immediate crashes (e.g. bad config, port bind failure, missing
        // runtime dependency) and drain stdout/stderr so diagnostics are returned directly.
        // On Unix, also grant the recorded `--owner` user `connect(2)` access to Mihomo's
        // `-ext-ctl-unix` socket as soon as the root kernel binds it under `umask(0o077)`.
        #[cfg(unix)]
        let mut unix_socket_acl_applied = false;
        let deadline = Instant::now() + EARLY_EXIT_CHECK_WINDOW;
        loop {
            #[cfg(unix)]
            if !unix_socket_acl_applied {
                match crate::platform::grant_unix_kernel_socket_access(
                    Path::new(&args.ctrl_endpoint),
                    self.policy.owner.as_deref(),
                ) {
                    Ok(true) => unix_socket_acl_applied = true,
                    Ok(false) => {}
                    Err(err) => {
                        tracing::warn!(
                            socket = %args.ctrl_endpoint,
                            error = %err,
                            "failed to set owner permissions on Unix kernel controller socket"
                        );
                    }
                }
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    #[cfg(windows)]
                    drop(job);
                    drain_output_tasks(
                        stdout_task.take(),
                        stderr_task.take(),
                        Duration::from_millis(500),
                    )
                    .await;
                    let tail = self
                        .stderr_ring
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .tail_bounded(8, 2048);
                    let reason = format_exit_reason(status, &tail);
                    self.last_exit_reason = Some(reason.clone());
                    return Err(format!("kernel exited immediately: {reason}"));
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(WAIT_POLL_INTERVAL).await;
                }
                Err(err) => {
                    #[cfg(windows)]
                    drop(job);
                    drain_output_tasks(
                        stdout_task.take(),
                        stderr_task.take(),
                        Duration::from_millis(250),
                    )
                    .await;
                    let reason = format!("failed to poll newly spawned kernel: {err}");
                    self.last_exit_reason = Some(reason.clone());
                    return Err(reason);
                }
            }
        }

        // If Mihomo is still initializing (e.g. loading large GeoIP databases) and has not bound
        // `-ext-ctl-unix` within the 150ms early-exit window, keep polling briefly in the
        // background so `--owner` receives socket ownership as soon as it appears.
        #[cfg(unix)]
        let socket_acl_task = if !unix_socket_acl_applied {
            let sock_path = PathBuf::from(&args.ctrl_endpoint);
            let owner = self.policy.owner.clone();
            Some(tokio::spawn(async move {
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    match crate::platform::grant_unix_kernel_socket_access(
                        &sock_path,
                        owner.as_deref(),
                    ) {
                        Ok(true) => return,
                        Ok(false) => tokio::time::sleep(WAIT_POLL_INTERVAL).await,
                        Err(err) => {
                            tracing::warn!(
                                socket = %sock_path.display(),
                                error = %err,
                                "failed to set owner permissions on Unix kernel controller socket"
                            );
                            return;
                        }
                    }
                }
            }))
        } else {
            None
        };

        self.write_orphan_pid_record(pid, &exec_path);

        let endpoint = args.ctrl_endpoint.clone();
        self.active = Some(SupervisedChild {
            kernel_id: args.kernel_id,
            bin_path: args.bin_path,
            source_work_dir: args.work_dir,
            source_config_path: args.config_path,
            staged_config_path: staged_config,
            ctrl_endpoint: args.ctrl_endpoint,
            pid,
            child,
            stdout_task,
            stderr_task,
            #[cfg(windows)]
            job,
            #[cfg(unix)]
            pgid,
            #[cfg(unix)]
            socket_acl_task,
        });

        Ok((pid, endpoint))
    }
}

impl Drop for ServiceSupervisor {
    fn drop(&mut self) {
        if let Some(mut entry) = self.active.take() {
            #[cfg(unix)]
            {
                if let Some(task) = entry.socket_acl_task.take() {
                    task.abort();
                }
                if let Some(pgid) = entry.pgid.take() {
                    crate::platform::terminate_process_group(pgid, libc::SIGKILL);
                }
            }
            let _ = entry.child.start_kill();
            if let Some(task) = entry.stdout_task.take() {
                task.abort();
            }
            if let Some(task) = entry.stderr_task.take() {
                task.abort();
            }
        }
        self.remove_orphan_pid_record();
        if self.cleanup_runtime_dir_on_drop {
            let _ = std::fs::remove_dir_all(&self.runtime_dir);
        }
    }
}

fn unique_fallback_runtime_dir() -> PathBuf {
    let seq = RUNTIME_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "verve-service-runtime-{}-{seq}",
        std::process::id()
    ))
}

fn default_or_fallback_runtime_dir() -> (PathBuf, bool) {
    #[cfg(test)]
    {
        (unique_fallback_runtime_dir(), true)
    }
    #[cfg(not(test))]
    {
        let preferred = crate::platform::default_service_runtime_dir();
        match crate::platform::ensure_protected_dir(&preferred) {
            Ok(()) => (preferred, false),
            Err(err) => {
                tracing::warn!(
                    path = %preferred.display(),
                    error = %err,
                    "cannot create protected runtime directory; falling back to per-process temp runtime dir"
                );
                (unique_fallback_runtime_dir(), true)
            }
        }
    }
}

fn format_exit_reason(status: std::process::ExitStatus, tail: &[String]) -> String {
    let summary = match status.code() {
        Some(code) => format!("exit code {code}"),
        None => format!("terminated ({status})"),
    };
    if tail.is_empty() {
        summary
    } else {
        format!("{summary} | {}", tail.join(" ; "))
    }
}

/// Stages `source_config` and allowlisted non-executable runtime assets from `source_work_dir`
/// into the service-private `runtime_dir`.
///
/// Strictly rejects symlinks / reparse points, never copies executable or DLL files
/// (`.dll`, `.exe`, `.sys`, etc.), and preserves `cache.db` inside `runtime_dir`.
pub(crate) fn stage_runtime_assets(
    runtime_dir: &Path,
    source_config: &Path,
    source_work_dir: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    crate::platform::ensure_protected_dir(runtime_dir).map_err(|err| {
        format!(
            "failed to prepare service runtime directory '{}': {err}",
            runtime_dir.display()
        )
    })?;

    #[cfg(windows)]
    crate::platform::sweep_displaced_binaries(runtime_dir);

    if crate::platform::is_reparse_or_symlink(source_config) {
        return Err(format!(
            "refusing to stage symlink/reparse config '{}'",
            source_config.display()
        ));
    }
    if crate::platform::is_reparse_or_symlink(source_work_dir) {
        return Err(format!(
            "refusing to stage symlink/reparse work_dir '{}'",
            source_work_dir.display()
        ));
    }

    let cfg_meta = std::fs::metadata(source_config).map_err(|err| {
        format!(
            "failed to stat config file '{}': {err}",
            source_config.display()
        )
    })?;
    if !cfg_meta.is_file() {
        return Err(format!(
            "config path '{}' is not a regular file",
            source_config.display()
        ));
    }
    if cfg_meta.len() > MAX_STAGED_CONFIG_BYTES {
        return Err(format!(
            "config file '{}' exceeds maximum staged size of {} bytes",
            source_config.display(),
            MAX_STAGED_CONFIG_BYTES
        ));
    }

    let config_filename = sanitize_staged_config_filename(source_config);
    let staged_config = runtime_dir.join(&config_filename);
    atomic_copy_file(source_config, &staged_config).map_err(|err| {
        format!(
            "failed to stage config '{}' into '{}': {err}",
            source_config.display(),
            staged_config.display()
        )
    })?;

    let mut copied_files = 0usize;
    stage_top_level_assets(
        source_work_dir,
        runtime_dir,
        source_config,
        &mut copied_files,
    )?;

    Ok((to_spawn_path(&staged_config), to_spawn_path(runtime_dir)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssetScope {
    TopLevel,
    ProviderOrRuleset,
    GeneralSubdir,
    UiSubdir,
}

impl AssetScope {
    fn for_top_level_subdir(lower_name: &str) -> Self {
        if UI_ASSET_SUBDIRS.contains(&lower_name) {
            Self::UiSubdir
        } else if EXTENSIONLESS_ALLOWED_SUBDIRS.contains(&lower_name) {
            Self::ProviderOrRuleset
        } else {
            Self::GeneralSubdir
        }
    }

    fn preserve_newer_service_copy(self, path: &Path) -> bool {
        if matches!(self, Self::ProviderOrRuleset) {
            return true;
        }
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| GEODATA_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
    }
}

fn is_allowed_asset_file(path: &Path, scope: AssetScope) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        // Allow extensionless provider/ruleset files (e.g. `./providers/airport1`) inside
        // whitelisted provider/ruleset directories, excluding hidden dotfiles.
        if scope == AssetScope::ProviderOrRuleset {
            return path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| !name.is_empty() && !name.starts_with('.'));
        }
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    if DENIED_EXECUTABLE_EXTENSIONS.contains(&lower.as_str()) {
        return false;
    }
    if ALLOWED_ASSET_EXTENSIONS.contains(&lower.as_str()) {
        return true;
    }
    scope == AssetScope::UiSubdir && ALLOWED_UI_ASSET_EXTENSIONS.contains(&lower.as_str())
}

fn is_skipped_top_level_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SKIPPED_TOP_LEVEL_FILES.contains(&lower.as_str())
}

fn is_geodata_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| GEODATA_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn stage_top_level_assets(
    source_work_dir: &Path,
    runtime_dir: &Path,
    source_config: &Path,
    copied_files: &mut usize,
) -> Result<(), String> {
    let entries = std::fs::read_dir(source_work_dir).map_err(|err| {
        format!(
            "failed to read source work_dir '{}': {err}",
            source_work_dir.display()
        )
    })?;

    let mut present_top_files: HashSet<String> = HashSet::new();
    let mut present_prunable_subdirs: HashSet<String> = HashSet::new();
    if let Some(cfg_name) = source_config.file_name().and_then(|n| n.to_str()) {
        present_top_files
            .insert(sanitize_staged_config_filename(source_config).to_ascii_lowercase());
        present_top_files.insert(cfg_name.to_ascii_lowercase());
    }

    for entry in entries.flatten() {
        let src_path = entry.path();
        if crate::platform::is_reparse_or_symlink(&src_path) {
            tracing::warn!(
                path = %src_path.display(),
                "skipping symlink/reparse point during runtime asset staging"
            );
            continue;
        }
        let Some(name) = src_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        let Some(dst_path) = staged_child_path(runtime_dir, name) else {
            tracing::warn!(
                path = %src_path.display(),
                "skipping unsafe file name during runtime asset staging"
            );
            continue;
        };

        if file_type.is_dir() {
            let lower = name.to_ascii_lowercase();
            if ALLOWED_ASSET_SUBDIRS.contains(&lower.as_str()) {
                let scope = AssetScope::for_top_level_subdir(&lower);
                let prune_stale = PRUNABLE_ASSET_SUBDIRS.contains(&lower.as_str());
                if prune_stale {
                    present_prunable_subdirs.insert(lower);
                }
                stage_subdir_recursive(&src_path, &dst_path, 1, scope, prune_stale, copied_files)?;
            }
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        if src_path == source_config || is_skipped_top_level_file(name) {
            continue;
        }

        if !is_allowed_asset_file(&src_path, AssetScope::TopLevel) {
            tracing::debug!(
                path = %src_path.display(),
                "skipping non-allowlisted file during runtime asset staging"
            );
            continue;
        }

        present_top_files.insert(name.to_ascii_lowercase());
        stage_single_asset_file(&src_path, &dst_path, AssetScope::TopLevel, copied_files)?;
    }

    prune_stale_top_level_entries(runtime_dir, &present_top_files, &present_prunable_subdirs);

    Ok(())
}

/// Removes stale top-level staged files and prunable subdirectories (`certs`, `ui`, `dashboard`)
/// that no longer exist in `source_work_dir`, while preserving service-managed state (`cache.db`,
/// `kernel/`, `tmp/`, `runtime_pid.json`), active GeoData databases, and Mihomo-managed provider
/// directories.
fn prune_stale_top_level_entries(
    runtime_dir: &Path,
    present_top_files: &HashSet<String>,
    present_prunable_subdirs: &HashSet<String>,
) {
    let Ok(entries) = std::fs::read_dir(runtime_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name.ends_with(".displaced") {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if PRUNABLE_ASSET_SUBDIRS.contains(&lower.as_str())
                && !present_prunable_subdirs.contains(&lower)
            {
                tracing::debug!(path = %path.display(), "pruning removed runtime asset directory");
                let _ = std::fs::remove_dir_all(&path);
            }
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        if is_skipped_top_level_file(name) || is_geodata_file(&path) {
            continue;
        }
        if !present_top_files.contains(&lower) {
            tracing::debug!(path = %path.display(), "pruning stale top-level runtime asset");
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn stage_subdir_recursive(
    src_dir: &Path,
    dst_dir: &Path,
    depth: usize,
    scope: AssetScope,
    prune_stale: bool,
    copied_files: &mut usize,
) -> Result<(), String> {
    if depth > MAX_STAGED_SUBDIR_DEPTH {
        tracing::warn!(
            path = %src_dir.display(),
            depth,
            max_depth = MAX_STAGED_SUBDIR_DEPTH,
            "skipping runtime asset subdirectory exceeding maximum nesting depth"
        );
        return Ok(());
    }
    if crate::platform::is_reparse_or_symlink(src_dir) {
        tracing::warn!(
            path = %src_dir.display(),
            "skipping symlink/reparse directory during runtime asset staging"
        );
        return Ok(());
    }
    std::fs::create_dir_all(dst_dir).map_err(|err| {
        format!(
            "failed to create staged subdirectory '{}': {err}",
            dst_dir.display()
        )
    })?;

    #[cfg(windows)]
    crate::platform::sweep_displaced_binaries(dst_dir);

    let entries = std::fs::read_dir(src_dir).map_err(|err| {
        format!(
            "failed to read source subdirectory '{}': {err}",
            src_dir.display()
        )
    })?;

    let mut present_names: HashSet<String> = HashSet::new();

    for entry in entries.flatten() {
        let src_path = entry.path();
        if crate::platform::is_reparse_or_symlink(&src_path) {
            tracing::warn!(
                path = %src_path.display(),
                "skipping symlink/reparse entry inside runtime asset directory"
            );
            continue;
        }
        let Some(name) = src_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let Some(dst_path) = staged_child_path(dst_dir, name) else {
            tracing::warn!(
                path = %src_path.display(),
                "skipping unsafe file name inside runtime asset directory"
            );
            continue;
        };

        if file_type.is_dir() {
            present_names.insert(name.to_ascii_lowercase());
            stage_subdir_recursive(
                &src_path,
                &dst_path,
                depth + 1,
                scope,
                prune_stale,
                copied_files,
            )?;
        } else if file_type.is_file() {
            if is_allowed_asset_file(&src_path, scope) {
                present_names.insert(name.to_ascii_lowercase());
                stage_single_asset_file(&src_path, &dst_path, scope, copied_files)?;
            } else {
                tracing::debug!(
                    path = %src_path.display(),
                    "skipping non-allowlisted file inside runtime asset subdirectory"
                );
            }
        }
    }

    if prune_stale && let Ok(dst_entries) = std::fs::read_dir(dst_dir) {
        for entry in dst_entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || name.ends_with(".displaced") {
                continue;
            }
            if !present_names.contains(&name.to_ascii_lowercase()) {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }

    Ok(())
}

fn is_locked_file_io_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        err.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(
                err.raw_os_error(),
                Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
            )
    }
    #[cfg(not(windows))]
    {
        err.kind() == std::io::ErrorKind::PermissionDenied
    }
}

fn is_identical_large_asset(
    src_path: &Path,
    src_meta: &std::fs::Metadata,
    dst_path: &Path,
) -> bool {
    if src_meta.len() <= ALWAYS_COPY_THRESHOLD_BYTES {
        return false;
    }
    let Ok(dst_meta) = std::fs::metadata(dst_path) else {
        return false;
    };
    if dst_meta.len() != src_meta.len() {
        return false;
    }
    if dst_meta.modified().ok() == src_meta.modified().ok() {
        return true;
    }
    // Unix `std::fs::copy` does not preserve mtime, and Windows mtime precision can differ;
    // fall back to SHA-256 comparison so unchanged GeoIP/GeoSite files are never rewritten.
    matches!(
        (
            crate::allowlist::compute_sha256_hex(src_path),
            crate::allowlist::compute_sha256_hex(dst_path),
        ),
        (Ok(a), Ok(b)) if a == b
    )
}

/// Returns `true` when `dst_path` already exists with non-empty content and a strictly newer
/// modification timestamp than `src_path`, indicating that Mihomo updated the service-side
/// GeoData or Provider file in-place (e.g. `POST /configs/geo` or remote HTTP provider refresh).
fn is_newer_service_side_asset(src_meta: &std::fs::Metadata, dst_path: &Path) -> bool {
    let Ok(dst_meta) = std::fs::metadata(dst_path) else {
        return false;
    };
    if !dst_meta.is_file() || dst_meta.len() == 0 {
        return false;
    }
    match (dst_meta.modified(), src_meta.modified()) {
        (Ok(dst_mtime), Ok(src_mtime)) => dst_mtime > src_mtime,
        _ => false,
    }
}

fn stage_single_asset_file(
    src_path: &Path,
    dst_path: &Path,
    scope: AssetScope,
    copied_files: &mut usize,
) -> Result<(), String> {
    if *copied_files >= MAX_STAGED_ASSET_FILES {
        tracing::warn!(
            path = %src_path.display(),
            limit = MAX_STAGED_ASSET_FILES,
            "reached maximum staged asset file limit; skipping remaining files"
        );
        return Ok(());
    }
    let Ok(src_meta) = std::fs::metadata(src_path) else {
        return Ok(());
    };
    if !src_meta.is_file() || src_meta.len() > MAX_STAGED_ASSET_BYTES {
        tracing::warn!(
            path = %src_path.display(),
            len = src_meta.len(),
            max_bytes = MAX_STAGED_ASSET_BYTES,
            "skipping oversized or non-regular runtime asset"
        );
        return Ok(());
    }

    // Preserve newer service-side GeoData / Provider files updated in-place by Mihomo so
    // `POST /configs/geo` and HTTP provider refreshes survive subsequent `StageRuntime` calls.
    if scope.preserve_newer_service_copy(src_path)
        && is_newer_service_side_asset(&src_meta, dst_path)
    {
        tracing::info!(
            src = %src_path.display(),
            dst = %dst_path.display(),
            "preserving newer service-side runtime asset over older user-side copy"
        );
        *copied_files += 1;
        return Ok(());
    }

    // For large static databases (GeoIP/GeoSite > 256 KiB), skip copying when unchanged.
    if is_identical_large_asset(src_path, &src_meta, dst_path) {
        *copied_files += 1;
        return Ok(());
    }

    let src_mtime = src_meta.modified().ok();
    match atomic_copy_asset_file(src_path, dst_path, src_mtime) {
        Ok(()) => {
            *copied_files += 1;
            Ok(())
        }
        Err(err) if is_locked_file_io_error(&err) && dst_path.is_file() => {
            // During live `StageRuntime` hot-reload, Mihomo may hold `.metadb`/geo assets
            // memory-mapped on Windows. Log and keep the existing staged file rather than
            // aborting config hot-reload.
            tracing::warn!(
                src = %src_path.display(),
                dst = %dst_path.display(),
                error = %err,
                "skipping locked/in-use runtime asset during live staging"
            );
            *copied_files += 1;
            Ok(())
        }
        Err(err) => Err(format!(
            "failed to copy runtime asset '{}' to '{}': {err}",
            src_path.display(),
            dst_path.display()
        )),
    }
}

fn atomic_copy_asset_file(
    src: &Path,
    dst: &Path,
    preserve_mtime: Option<SystemTime>,
) -> std::io::Result<()> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let seq = RUNTIME_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{seq}",
        dst.file_name().and_then(|n| n.to_str()).unwrap_or("staged"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    if let Err(err) = std::fs::copy(src, &tmp_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    // Preserve `src` modification time so `is_newer_service_side_asset` compares real source
    // mtime against later Mihomo in-place updates rather than copy wall-clock time.
    if let Some(mtime) = preserve_mtime
        && let Ok(file) = std::fs::OpenOptions::new().write(true).open(&tmp_path)
    {
        let _ = file.set_modified(mtime);
    }

    match std::fs::rename(&tmp_path, dst) {
        Ok(()) => Ok(()),
        Err(err) => {
            #[cfg(windows)]
            if is_locked_file_io_error(&err) {
                match crate::platform::replace_file_with_displace(&tmp_path, dst) {
                    Ok(()) => return Ok(()),
                    Err(displace_err) => {
                        let _ = std::fs::remove_file(&tmp_path);
                        return Err(displace_err);
                    }
                }
            }
            let _ = std::fs::remove_file(&tmp_path);
            Err(err)
        }
    }
}

fn atomic_copy_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let seq = RUNTIME_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{seq}",
        dst.file_name().and_then(|n| n.to_str()).unwrap_or("staged"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    if let Err(err) = std::fs::copy(src, &tmp_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp_path, dst) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Converts a canonicalized path into a spawn-safe path for the kernel child process.
///
/// On Windows, `std::fs::canonicalize` returns verbatim `\\?\` paths which disable Win32 slash
/// normalization. Go-based kernels such as Mihomo join `-d <work_dir>` with forward slashes
/// (e.g. `.../geoip.metadb`), causing Windows to reject verbatim paths with `ERROR_INVALID_NAME`.
/// Stripping the `\\?\` prefix after security validation preserves full canonicalization checks
/// while passing standard Win32 paths to the child process.
pub(crate) fn to_spawn_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        const MAX_STANDARD_WIN32_PATH_UTF16: usize = 248;

        let Some(raw) = path.to_str() else {
            return path.to_path_buf();
        };
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            let candidate = format!(r"\\{rest}");
            if candidate.encode_utf16().count() < MAX_STANDARD_WIN32_PATH_UTF16
                && !candidate.ends_with([' ', '.'])
            {
                return PathBuf::from(candidate);
            }
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            let is_drive_path = bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\';
            if is_drive_path
                && rest.encode_utf16().count() < MAX_STANDARD_WIN32_PATH_UTF16
                && !rest.ends_with([' ', '.'])
            {
                return PathBuf::from(rest);
            }
        }
        path.to_path_buf()
    }

    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// File name of the unused Unix controller socket Mihomo is pinned to on Windows.
///
/// Windows supports `AF_UNIX`, and Mihomo honours `external-controller-unix` there too: it
/// unlinks and re-binds that path as the service user without any `SAFE_PATHS` check. Passing an
/// explicit `-ext-ctl-unix` inside the service-private runtime directory overrides any YAML value.
#[cfg(windows)]
const UNUSED_UNIX_CONTROLLER_NAME: &str = "ctl.sock";

/// Service-private subdirectory of the runtime directory used as the kernel's `TEMP` / `TMPDIR`.
const KERNEL_TMP_SUBDIR: &str = "tmp";

/// Returns the kernel's private temporary directory inside `runtime_dir`, creating it with the
/// same protection as the runtime directory. Falls back to `runtime_dir` itself on failure.
fn prepare_kernel_tmp_dir(runtime_dir: &Path) -> PathBuf {
    let tmp = runtime_dir.join(KERNEL_TMP_SUBDIR);
    match crate::platform::ensure_protected_dir(&tmp) {
        Ok(()) => tmp,
        Err(err) => {
            tracing::warn!(
                path = %tmp.display(),
                error = %err,
                "cannot prepare kernel temp directory; using the runtime directory instead"
            );
            runtime_dir.to_path_buf()
        }
    }
}

/// Builds the fixed kernel command line:
/// `<bin> -d <runtime_dir> -f <staged_config> <controller overrides>`.
///
/// The child starts from an empty environment plus a minimal platform allowlist
/// ([`crate::platform::kernel_environment`]), so service-level variables such as `SAFE_PATHS`,
/// `CLASH_*` overrides, proxies, or user `PATH` entries never reach the privileged kernel.
/// Controller endpoints are pinned with command-line flags, which take precedence over the
/// staged YAML for the whole process lifetime (`PUT /configs` does not rebuild controllers).
fn build_kernel_command(
    bin_path: &Path,
    runtime_dir: &Path,
    config_path: &Path,
    ctrl_endpoint: &str,
    owner: Option<&str>,
) -> Command {
    let tmp_dir = to_spawn_path(&prepare_kernel_tmp_dir(runtime_dir));
    let bin_path = to_spawn_path(bin_path);
    let runtime_dir = to_spawn_path(runtime_dir);
    let config_path = to_spawn_path(config_path);
    // `bin_path` is the protected kernel snapshot, so `current_dir` (and therefore the Windows
    // DLL search path) is a SYSTEM-only directory that cannot host side-loaded DLLs.
    let spawn_cwd = bin_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(runtime_dir.as_path());

    let mut cmd = Command::new(&bin_path);
    cmd.arg("-d").arg(&runtime_dir).arg("-f").arg(&config_path);

    #[cfg(windows)]
    {
        // The pipe name was validated by `SecurityPolicy::validate_start`; its DACL comes from
        // `LISTEN_NAMEDPIPE_SDDL` set by `configure_kernel_command`.
        cmd.arg("-ext-ctl-pipe")
            .arg(ctrl_endpoint)
            .arg("-ext-ctl-unix")
            .arg(runtime_dir.join(UNUSED_UNIX_CONTROLLER_NAME));
    }
    #[cfg(not(windows))]
    {
        cmd.arg("-ext-ctl-unix").arg(ctrl_endpoint);
    }

    cmd.current_dir(spawn_cwd)
        .env_clear()
        .envs(crate::platform::kernel_environment(&tmp_dir))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    crate::platform::configure_kernel_command(&mut cmd, owner);

    cmd
}

async fn drain_output_tasks(
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    timeout: Duration,
) {
    for task_slot in [stdout_task, stderr_task] {
        if let Some(mut task) = task_slot
            && tokio::time::timeout(timeout, &mut task).await.is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

async fn wait_for_graceful_exit(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(WAIT_POLL_INTERVAL).await;
            }
            Err(_) => return true,
        }
    }
}

async fn stop_child(mut entry: SupervisedChild) {
    #[cfg(unix)]
    if let Some(task) = entry.socket_acl_task.take() {
        task.abort();
    }
    if matches!(entry.child.try_wait(), Ok(None)) {
        #[cfg(unix)]
        {
            let pgid = entry.pgid.take();
            if let Some(pgid) = pgid {
                crate::platform::terminate_process_group(pgid, libc::SIGTERM);
            }
            if !wait_for_graceful_exit(&mut entry.child, GRACEFUL_STOP_TIMEOUT_UNIX).await {
                if let Some(pgid) = pgid {
                    crate::platform::terminate_process_group(pgid, libc::SIGKILL);
                }
                let _ = entry.child.kill().await;
                let _ = entry.child.wait().await;
            }
        }

        #[cfg(windows)]
        {
            let signaled = crate::platform::request_graceful_stop(entry.pid);
            let exited_gracefully = if signaled {
                wait_for_graceful_exit(&mut entry.child, GRACEFUL_STOP_TIMEOUT_WINDOWS).await
            } else {
                false
            };
            if !exited_gracefully {
                let _ = entry.child.kill().await;
                let _ = entry.child.wait().await;
            }
        }
    }

    #[cfg(windows)]
    {
        // Drop Job Object before awaiting stdout/stderr EOF so inherited pipe handles are closed.
        entry.job = None;
    }

    drain_output_tasks(
        entry.stdout_task.take(),
        entry.stderr_task.take(),
        Duration::from_millis(500),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use verve_protocol::{MAX_FRAME_LEN, PROTOCOL_VERSION, encode_frame};

    use super::*;

    #[tokio::test]
    async fn handshake_accepts_only_the_current_protocol_version() {
        let mut sup = ServiceSupervisor::new(SecurityPolicy::default());

        let ack = sup
            .handle_request(IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION,
            })
            .await;
        match ack {
            IpcResponse::HandshakeAck {
                server_proto_ver,
                capabilities,
                running_pid,
                service_version,
                feature_flags,
                policy,
            } => {
                assert_eq!(server_proto_ver, PROTOCOL_VERSION);
                assert_eq!(capabilities, ServiceCapabilities::all());
                assert!(running_pid.is_none());
                assert_eq!(service_version, env!("CARGO_PKG_VERSION"));
                assert_eq!(feature_flags, default_feature_flags());
                assert!(policy.runtime_dir.is_some());
            }
            other => panic!("expected HandshakeAck, got {other:?}"),
        }

        for unsupported in [0u16, PROTOCOL_VERSION + 1, u16::MAX] {
            let err = sup
                .handle_request(IpcRequest::Handshake {
                    client_proto_ver: unsupported,
                })
                .await;
            assert!(
                matches!(
                    err,
                    IpcResponse::Error {
                        code: ProtocolErrorCode::UnsupportedVersion,
                        ref message,
                    } if message.contains(&unsupported.to_string()) && message.contains("repair")

                ),
                "unexpected response for unsupported version {unsupported}: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn stop_and_restart_when_idle_return_not_running() {
        let mut sup = ServiceSupervisor::new(SecurityPolicy::default());

        assert!(matches!(
            sup.handle_request(IpcRequest::StopKernel).await,
            IpcResponse::Error {
                code: ProtocolErrorCode::NotRunning,
                ..
            }
        ));
        assert!(matches!(
            sup.handle_request(IpcRequest::RestartKernel { config_path: None })
                .await,
            IpcResponse::Error {
                code: ProtocolErrorCode::NotRunning,
                ..
            }
        ));
        assert_eq!(
            sup.handle_request(IpcRequest::QueryStatus).await,
            IpcResponse::Status(KernelServiceStatus::default())
        );
    }

    #[test]
    fn stderr_ring_buffer_bounds_capacity_line_length_and_total_frame_size() {
        let mut ring = StderrRingBuffer::new(3);
        assert!(ring.tail_bounded(5, 4096).is_empty());

        for idx in 1..=5 {
            ring.push_line(format!("line-{idx}"));
        }
        assert!(ring.tail_bounded(0, 4096).is_empty());
        assert_eq!(ring.tail_bounded(2, 4096), vec!["line-4", "line-5"]);
        assert_eq!(
            ring.tail_bounded(10, 4096),
            vec!["line-3", "line-4", "line-5"]
        );

        // Fill ring with huge lines and ensure ReadStderrTail stays well below MAX_FRAME_LEN (64 KiB).
        let mut big_ring = StderrRingBuffer::new(STDERR_RING_CAPACITY);
        for idx in 0..256 {
            big_ring.push_line(format!("err-{idx:03}: {}", "X".repeat(8192)));
        }
        let bounded = big_ring.tail_bounded(u16::MAX as usize, MAX_STDERR_TAIL_PAYLOAD_BYTES);
        assert!(!bounded.is_empty());
        for line in &bounded {
            assert!(line.len() <= MAX_STDERR_LINE_BYTES);
        }
        let encoded = encode_frame(&IpcResponse::StderrTail { lines: bounded })
            .expect("bounded StderrTail must never fail with FrameTooLarge");
        assert!(encoded.len() <= MAX_FRAME_LEN);
    }

    #[test]
    fn stage_runtime_assets_copies_allowed_files_blocks_executables_and_preserves_cache_db() {
        let src_dir = TempDir::new().unwrap();
        let runtime_dir = TempDir::new().unwrap();

        let cfg = src_dir.path().join("active.yaml");
        std::fs::write(&cfg, b"mixed-port: 7897\n").unwrap();
        std::fs::write(src_dir.path().join("geoip.metadb"), b"geoip-data").unwrap();
        std::fs::write(src_dir.path().join("wintun.dll"), b"malicious-dll").unwrap();
        std::fs::write(src_dir.path().join("evil.exe"), b"malicious-exe").unwrap();
        std::fs::write(src_dir.path().join("cache.db"), b"caller-cache").unwrap();
        std::fs::write(src_dir.path().join("sysproxy_takeover.json"), b"{}").unwrap();

        let providers = src_dir.path().join("providers");
        std::fs::create_dir_all(&providers).unwrap();
        std::fs::write(providers.join("sub.yaml"), b"proxies: []\n").unwrap();
        std::fs::write(providers.join("dropper.dll"), b"bad-dll").unwrap();

        // Pre-populate service-owned cache.db to verify it is preserved across staging.
        std::fs::write(runtime_dir.path().join("cache.db"), b"service-owned-cache").unwrap();

        let (staged_cfg, staged_dir) =
            stage_runtime_assets(runtime_dir.path(), &cfg, src_dir.path())
                .expect("staging runtime assets must succeed");

        assert_eq!(
            staged_cfg.file_name().and_then(|n| n.to_str()),
            Some("active.yaml")
        );
        assert_eq!(std::fs::read(&staged_cfg).unwrap(), b"mixed-port: 7897\n");
        assert_eq!(
            std::fs::read(staged_dir.join("geoip.metadb")).unwrap(),
            b"geoip-data"
        );
        assert_eq!(
            std::fs::read(staged_dir.join("providers").join("sub.yaml")).unwrap(),
            b"proxies: []\n"
        );
        // Executables and DLLs must never be staged into the service runtime dir.
        assert!(!staged_dir.join("wintun.dll").exists());
        assert!(!staged_dir.join("evil.exe").exists());
        assert!(!staged_dir.join("providers").join("dropper.dll").exists());
        assert!(!staged_dir.join("sysproxy_takeover.json").exists());
        // Service-owned cache.db must remain intact.
        assert_eq!(
            std::fs::read(staged_dir.join("cache.db")).unwrap(),
            b"service-owned-cache"
        );
    }

    #[test]
    fn stage_runtime_assets_allows_extensionless_providers_certs_ui_and_preserves_newer_service_files()
     {
        let src_dir = TempDir::new().unwrap();
        let runtime_dir = TempDir::new().unwrap();

        let cfg = src_dir.path().join("active.yaml");
        std::fs::write(&cfg, b"mixed-port: 7897\n").unwrap();

        // Extensionless provider file, rules, certs (.key/.cer), and ui (.html/.js).
        let providers = src_dir.path().join("providers");
        let rules = src_dir.path().join("rules");
        let certs = src_dir.path().join("certs");
        let ui = src_dir.path().join("ui");
        for dir in [&providers, &rules, &certs, &ui] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(providers.join("airport1"), b"proxies: []\n").unwrap();
        std::fs::write(providers.join("bad.js"), b"alert(1)").unwrap();
        std::fs::write(rules.join("custom"), b"DOMAIN,example.com\n").unwrap();
        std::fs::write(certs.join("server.key"), b"PRIVATE-KEY").unwrap();
        std::fs::write(certs.join("ca.cer"), b"CERT").unwrap();
        std::fs::write(ui.join("index.html"), b"<html></html>").unwrap();
        std::fs::write(ui.join("app.js"), b"console.log(1)").unwrap();
        std::fs::write(ui.join("dropper.exe"), b"MZ").unwrap();

        // Initial stage.
        let (_, staged_dir) = stage_runtime_assets(runtime_dir.path(), &cfg, src_dir.path())
            .expect("staging extended assets must succeed");
        assert_eq!(
            std::fs::read(staged_dir.join("providers").join("airport1")).unwrap(),
            b"proxies: []\n"
        );
        assert!(
            !staged_dir.join("providers").join("bad.js").exists(),
            ".js must stay blocked outside ui/dashboard"
        );
        assert_eq!(
            std::fs::read(staged_dir.join("rules").join("custom")).unwrap(),
            b"DOMAIN,example.com\n"
        );
        assert_eq!(
            std::fs::read(staged_dir.join("certs").join("server.key")).unwrap(),
            b"PRIVATE-KEY"
        );
        assert_eq!(
            std::fs::read(staged_dir.join("ui").join("app.js")).unwrap(),
            b"console.log(1)"
        );
        assert!(!staged_dir.join("ui").join("dropper.exe").exists());

        // Simulate Mihomo updating `providers/airport1` in-place inside `service-runtime` with a
        // strictly newer timestamp, AND removing `certs/ca.cer` from `source_work_dir`.
        let staged_provider = staged_dir.join("providers").join("airport1");
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(&staged_provider, b"proxies: [newer-from-mihomo]\n").unwrap();
        std::fs::remove_file(certs.join("ca.cer")).unwrap();

        // Also simulate a Mihomo-downloaded provider that doesn't exist in `source_work_dir`.
        let mihomo_only = staged_dir
            .join("providers")
            .join("downloaded_by_mihomo.yaml");
        std::fs::write(&mihomo_only, b"proxies: [remote]\n").unwrap();

        let (_, _) = stage_runtime_assets(runtime_dir.path(), &cfg, src_dir.path())
            .expect("re-stage must succeed");

        assert_eq!(
            std::fs::read(&staged_provider).unwrap(),
            b"proxies: [newer-from-mihomo]\n",
            "newer service-side provider must not be clobbered by older user copy"
        );
        assert!(
            mihomo_only.exists(),
            "Mihomo-downloaded provider in service-runtime must not be pruned"
        );
        assert!(
            !staged_dir.join("certs").join("ca.cer").exists(),
            "removed user cert file must be pruned from service-runtime"
        );
    }

    #[test]
    fn stage_runtime_assets_skips_unchanged_large_asset_by_hash_and_tolerates_locked_metadb() {
        let src_dir = TempDir::new().unwrap();
        let runtime_dir = TempDir::new().unwrap();

        let cfg = src_dir.path().join("active.yaml");
        std::fs::write(&cfg, b"mixed-port: 7897\n").unwrap();

        let large_geo = vec![0x5Au8; (ALWAYS_COPY_THRESHOLD_BYTES as usize) + 4096];
        let src_geo = src_dir.path().join("geoip.metadb");
        std::fs::write(&src_geo, &large_geo).unwrap();

        let (_, staged_dir) = stage_runtime_assets(runtime_dir.path(), &cfg, src_dir.path())
            .expect("initial staging must succeed");
        let dst_geo = staged_dir.join("geoip.metadb");
        assert_eq!(std::fs::read(&dst_geo).unwrap(), large_geo);

        // Identical large asset with same size and content must be detected via hash check even
        // when mtime differs.
        let src_meta = std::fs::metadata(&src_geo).unwrap();
        assert!(is_identical_large_asset(&src_geo, &src_meta, &dst_geo));

        // Simulate a running Windows Mihomo holding an exclusive lock on staged `geoip.metadb`
        // while `active.yaml` and `geoip.metadb` are updated for live `StageRuntime`.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            let _exclusive_lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&dst_geo)
                .expect("opening staged geoip.metadb exclusively must succeed");

            std::fs::write(&cfg, b"mixed-port: 7899\n").unwrap();
            let mut updated_geo = large_geo.clone();
            updated_geo[0] = 0xAA;
            std::fs::write(&src_geo, &updated_geo).unwrap();

            let (restaged_cfg, _) = stage_runtime_assets(runtime_dir.path(), &cfg, src_dir.path())
                .expect("live StageRuntime must tolerate locked geoip.metadb and still stage active.yaml");
            assert_eq!(std::fs::read(&restaged_cfg).unwrap(), b"mixed-port: 7899\n");
        }
    }

    #[test]
    fn orphan_pid_record_round_trips_and_cleanup_removes_stale_file() {
        let runtime_dir = TempDir::new().unwrap();
        let mut sup = ServiceSupervisor::with_runtime_dir(
            SecurityPolicy::default(),
            Some(runtime_dir.path().to_path_buf()),
        );
        let record = OrphanPidRecord {
            pid: 999_999,
            exe_path: PathBuf::from(r"C:\Program Files\Verve\mihomo.exe"),
            started_at_unix_ms: 1_700_000_000_000,
            windows_creation_time: Some(123_456_789),
        };
        let record_path = runtime_dir.path().join(ORPHAN_PID_RECORD_FILE);
        std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(record_path.exists());

        sup.cleanup_orphaned_kernel();
        assert!(
            !record_path.exists(),
            "stale orphan PID record must be removed after cleanup"
        );
        assert_eq!(sup.runtime_dir(), runtime_dir.path());
        assert!(
            !crate::platform::default_service_runtime_dir()
                .as_os_str()
                .is_empty()
        );
        assert!(
            !crate::platform::default_service_log_path()
                .as_os_str()
                .is_empty()
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_kill_on_close_job_terminates_child_on_drop() {
        use std::os::windows::io::AsRawHandle;

        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 30 127.0.0.1 >NUL"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("must spawn sleeping child process on Windows");

        let pid = child.id();
        let job = crate::platform::KillOnCloseJob::attach(child.as_raw_handle())
            .expect("attaching child process to KillOnCloseJob must succeed");

        assert!(
            job.is_kill_on_close_enabled()
                .expect("querying job limit flags must succeed"),
            "JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE must be enabled"
        );
        assert!(
            job.contains_pid(pid)
                .expect("querying job PID list must succeed"),
            "child PID {pid} must be registered in the Job Object"
        );

        // Drop the Job Object handle WITHOUT calling `child.kill()`. Windows must immediately
        // terminate the child process to prevent orphaned/zombie processes.
        drop(job);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let exited = loop {
            if let Some(status) = child.try_wait().expect("try_wait must succeed") {
                break Some(status);
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        };

        assert!(
            exited.is_some(),
            "dropping KillOnCloseJob must cause Windows to terminate child PID {pid}"
        );
    }

    #[test]
    fn kernel_command_uses_scrubbed_environment_and_pinned_controller_flags() {
        let runtime = TempDir::new().unwrap();
        let bin = runtime.path().join("kernel").join("mihomo");
        let cfg = runtime.path().join("active.yaml");
        let endpoint = crate::allowlist::TEST_CTRL_ENDPOINT;
        let cmd = build_kernel_command(&bin, runtime.path(), &cfg, endpoint, None);
        let std_cmd = cmd.as_std();

        let args: Vec<String> = std_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[0], "-d");
        assert_eq!(args[2], "-f");
        #[cfg(windows)]
        {
            assert_eq!(args[4..6], ["-ext-ctl-pipe", endpoint]);
            assert_eq!(args[6], "-ext-ctl-unix");
            assert_eq!(
                PathBuf::from(&args[7]),
                to_spawn_path(runtime.path()).join(UNUSED_UNIX_CONTROLLER_NAME)
            );
            assert_eq!(args.len(), 8);
        }
        #[cfg(not(windows))]
        assert_eq!(args[4..], ["-ext-ctl-unix", endpoint]);

        let envs: std::collections::HashMap<String, String> = std_cmd
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        let tmp = to_spawn_path(&runtime.path().join(KERNEL_TMP_SUBDIR))
            .display()
            .to_string();
        assert!(runtime.path().join(KERNEL_TMP_SUBDIR).is_dir());
        for leaked in [
            "SAFE_PATHS",
            "CLASH_CONFIG_STRING",
            "HTTP_PROXY",
            "USERPROFILE",
            "HOME",
        ] {
            assert!(!envs.contains_key(leaked), "{leaked} must not be forwarded");
        }
        #[cfg(windows)]
        {
            assert_eq!(envs.get("TEMP"), Some(&tmp));
            assert_eq!(envs.get("TMP"), Some(&tmp));
            assert!(envs.contains_key("SystemRoot"));
            assert!(envs.contains_key("LISTEN_NAMEDPIPE_SDDL"));
            let path = envs
                .get("PATH")
                .expect("PATH must be pinned")
                .to_ascii_lowercase();
            assert!(path.contains("system32"), "{path}");
            let root = envs["SystemRoot"].to_ascii_lowercase();
            assert!(
                path.split(';').all(|entry| entry.starts_with(&root)),
                "PATH must only contain system directories: {path}"
            );
        }
        #[cfg(not(windows))]
        {
            assert_eq!(envs.get("TMPDIR"), Some(&tmp));
            assert_eq!(
                envs.get("PATH").map(String::as_str),
                Some(crate::platform::UNIX_KERNEL_PATH)
            );
            assert_eq!(envs.len(), 2);
        }
    }

    #[cfg(windows)]
    #[test]
    fn to_spawn_path_strips_windows_verbatim_prefixes_for_standard_paths() {
        assert_eq!(
            to_spawn_path(Path::new(
                r"\\?\C:\Users\Lenovo\AppData\Local\Verve\runtime"
            )),
            PathBuf::from(r"C:\Users\Lenovo\AppData\Local\Verve\runtime")
        );
        assert_eq!(
            to_spawn_path(Path::new(r"\\?\UNC\fileserver\share\verve\active.yaml")),
            PathBuf::from(r"\\fileserver\share\verve\active.yaml")
        );
        assert_eq!(
            to_spawn_path(Path::new(r"D:\Program Files\Verve\mihomo.exe")),
            PathBuf::from(r"D:\Program Files\Verve\mihomo.exe")
        );

        let long_path = format!(r"\\?\C:\{}", "a".repeat(260));
        assert_eq!(
            to_spawn_path(Path::new(&long_path)),
            PathBuf::from(&long_path),
            "paths exceeding standard Win32 MAX_PATH limit must preserve verbatim prefix"
        );
    }
}
