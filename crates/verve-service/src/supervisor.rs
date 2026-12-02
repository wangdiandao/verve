//! Anti-zombie kernel process supervisor and IPC request dispatcher.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use verve_protocol::{
    IpcRequest, IpcResponse, KernelServiceStatus, MAX_SUPPORTED_PROTOCOL_VERSION,
    MIN_SUPPORTED_PROTOCOL_VERSION, ProtocolErrorCode, ServiceCapabilities, negotiate_version,
};

use crate::allowlist::{SecurityPolicy, ValidatedStartArgs};

/// Default bounded capacity of retained stderr lines.
const STDERR_RING_CAPACITY: usize = 256;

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
        if self.lines.len() >= self.capacity {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }

    fn tail(&self, max_lines: usize) -> Vec<String> {
        if max_lines == 0 || self.lines.is_empty() {
            return Vec::new();
        }
        let skip = self.lines.len().saturating_sub(max_lines);
        self.lines.iter().skip(skip).cloned().collect()
    }
}

#[derive(Debug)]
struct SupervisedChild {
    kernel_id: String,
    bin_path: PathBuf,
    work_dir: PathBuf,
    config_path: PathBuf,
    ctrl_endpoint: String,
    pid: u32,
    child: Child,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    #[cfg(windows)]
    job: Option<crate::platform::KillOnCloseJob>,
    #[cfg(unix)]
    pgid: Option<i32>,
}

/// Privileged single-kernel process supervisor serving [`IpcRequest`] primitives.
#[derive(Debug)]
pub struct ServiceSupervisor {
    policy: SecurityPolicy,
    active: Option<SupervisedChild>,
    stderr_ring: Arc<Mutex<StderrRingBuffer>>,
}

impl ServiceSupervisor {
    /// Creates a new supervisor enforcing `policy`.
    pub fn new(policy: SecurityPolicy) -> Self {
        Self {
            policy,
            active: None,
            stderr_ring: Arc::new(Mutex::new(StderrRingBuffer::new(STDERR_RING_CAPACITY))),
        }
    }

    /// Handles a single decoded [`IpcRequest`] and produces an [`IpcResponse`].
    pub async fn handle_request(&mut self, request: IpcRequest) -> IpcResponse {
        match request {
            IpcRequest::Handshake { client_proto_ver } => self.handle_handshake(client_proto_ver),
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
            IpcRequest::QueryStatus => self.handle_query_status(),
            IpcRequest::ReadStderrTail { max_lines } => self.handle_read_stderr(max_lines),
        }
    }

    /// Gracefully stops any running supervised child process during daemon shutdown.
    pub async fn shutdown(&mut self) {
        if let Some(child) = self.active.take() {
            stop_child(child).await;
        }
    }

    fn reap_if_exited(&mut self) {
        let exited = match self.active.as_mut() {
            Some(entry) => matches!(entry.child.try_wait(), Ok(Some(_)) | Err(_)),
            None => false,
        };
        if exited && let Some(mut entry) = self.active.take() {
            #[cfg(windows)]
            {
                entry.job = None;
            }
            // Detach rather than abort output readers so trailing error lines buffered in the
            // pipe still drain into `stderr_ring` until EOF.
            let _ = entry.stdout_task.take();
            let _ = entry.stderr_task.take();
        }
    }

    fn running_pid(&mut self) -> Option<u32> {
        self.reap_if_exited();
        self.active.as_ref().map(|entry| entry.pid)
    }

    fn handle_handshake(&mut self, client_proto_ver: u16) -> IpcResponse {
        let server_proto_ver = match negotiate_version(client_proto_ver) {
            Ok(version) => version,
            Err(err) => {
                return IpcResponse::Error {
                    code: ProtocolErrorCode::UnsupportedVersion,
                    message: format!(
                        "{err} (supported protocol versions: {MIN_SUPPORTED_PROTOCOL_VERSION}..={MAX_SUPPORTED_PROTOCOL_VERSION})"
                    ),
                };
            }
        };

        IpcResponse::HandshakeAck {
            server_proto_ver,
            capabilities: ServiceCapabilities::v1_all(),
            running_pid: self.running_pid(),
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
        if let Some(pid) = self.running_pid() {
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

        match self.spawn_validated(validated) {
            Ok((pid, endpoint)) => IpcResponse::KernelStarted {
                pid,
                ctrl_endpoint: endpoint,
            },
            Err(message) => IpcResponse::Error {
                code: ProtocolErrorCode::SpawnFailed,
                message,
            },
        }
    }

    async fn handle_stop(&mut self) -> IpcResponse {
        self.reap_if_exited();
        let Some(entry) = self.active.take() else {
            return IpcResponse::Error {
                code: ProtocolErrorCode::NotRunning,
                message: "no supervised kernel process is running".into(),
            };
        };

        stop_child(entry).await;
        IpcResponse::Stopped
    }

    async fn handle_restart(&mut self, next_config_path: Option<&str>) -> IpcResponse {
        self.reap_if_exited();
        let Some(current) = self.active.as_ref() else {
            return IpcResponse::Error {
                code: ProtocolErrorCode::NotRunning,
                message: "no supervised kernel process is running".into(),
            };
        };

        let kernel_id = current.kernel_id.clone();
        let bin_path = current.bin_path.clone();
        let work_dir = current.work_dir.clone();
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
            None => current.config_path.clone(),
        };

        // Re-validate before stopping so an invalid restart request keeps the active kernel online.
        let validated = match self.policy.validate_start(
            &kernel_id,
            &bin_path.to_string_lossy(),
            &work_dir.to_string_lossy(),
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

        if let Some(entry) = self.active.take() {
            stop_child(entry).await;
        }

        match self.spawn_validated(validated) {
            Ok((pid, endpoint)) => IpcResponse::KernelStarted {
                pid,
                ctrl_endpoint: endpoint,
            },
            Err(message) => IpcResponse::Error {
                code: ProtocolErrorCode::SpawnFailed,
                message,
            },
        }
    }

    fn handle_query_status(&mut self) -> IpcResponse {
        self.reap_if_exited();
        match &self.active {
            Some(entry) => IpcResponse::Status(KernelServiceStatus {
                running: true,
                pid: Some(entry.pid),
                kernel_id: Some(entry.kernel_id.clone()),
                ctrl_endpoint: Some(entry.ctrl_endpoint.clone()),
            }),
            None => IpcResponse::Status(KernelServiceStatus::default()),
        }
    }

    fn handle_read_stderr(&self, max_lines: u16) -> IpcResponse {
        let lines = self
            .stderr_ring
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .tail(max_lines as usize);
        IpcResponse::StderrTail { lines }
    }

    fn spawn_validated(&mut self, args: ValidatedStartArgs) -> Result<(u32, String), String> {
        self.stderr_ring
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .lines
            .clear();

        let mut cmd = build_kernel_command(&args.bin_path, &args.work_dir, &args.config_path);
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

        let stdout_task = child.stdout.take().map(|stdout| {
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

        let stderr_task = child.stderr.take().map(|stderr| {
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

        let endpoint = args.ctrl_endpoint.clone();
        self.active = Some(SupervisedChild {
            kernel_id: args.kernel_id,
            bin_path: args.bin_path,
            work_dir: args.work_dir,
            config_path: args.config_path,
            ctrl_endpoint: args.ctrl_endpoint,
            pid,
            child,
            stdout_task,
            stderr_task,
            #[cfg(windows)]
            job,
            #[cfg(unix)]
            pgid,
        });

        Ok((pid, endpoint))
    }
}

impl Drop for ServiceSupervisor {
    fn drop(&mut self) {
        if let Some(mut entry) = self.active.take() {
            #[cfg(unix)]
            if let Some(pgid) = entry.pgid.take() {
                crate::platform::terminate_process_group(pgid, libc::SIGKILL);
            }
            let _ = entry.child.start_kill();
            if let Some(task) = entry.stdout_task.take() {
                task.abort();
            }
            if let Some(task) = entry.stderr_task.take() {
                task.abort();
            }
        }
    }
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

fn build_kernel_command(bin_path: &Path, work_dir: &Path, config_path: &Path) -> Command {
    let bin_path = to_spawn_path(bin_path);
    let work_dir = to_spawn_path(work_dir);
    let config_path = to_spawn_path(config_path);

    let mut cmd = Command::new(&bin_path);
    // Fixed argument template: `<bin_path> -d <work_dir> -f <config_path>`
    cmd.arg("-d")
        .arg(&work_dir)
        .arg("-f")
        .arg(&config_path)
        .current_dir(&work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    crate::platform::configure_kernel_command(&mut cmd);
    cmd
}

async fn stop_child(mut entry: SupervisedChild) {
    if matches!(entry.child.try_wait(), Ok(None)) {
        #[cfg(unix)]
        if let Some(pgid) = entry.pgid.take() {
            crate::platform::terminate_process_group(pgid, libc::SIGTERM);
        }
        let _ = entry.child.kill().await;
        let _ = entry.child.wait().await;
    }
    #[cfg(windows)]
    {
        // Drop Job Object before awaiting stdout/stderr EOF so inherited pipe handles are closed.
        entry.job = None;
    }
    for task_slot in [entry.stdout_task.take(), entry.stderr_task.take()] {
        if let Some(mut task) = task_slot
            && tokio::time::timeout(std::time::Duration::from_millis(250), &mut task)
                .await
                .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use verve_protocol::PROTOCOL_VERSION_V1;

    use super::*;

    #[tokio::test]
    async fn handshake_negotiates_v1_and_rejects_incompatible_versions() {
        let mut sup = ServiceSupervisor::new(SecurityPolicy::default());

        let ack = sup
            .handle_request(IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION_V1,
            })
            .await;
        assert_eq!(
            ack,
            IpcResponse::HandshakeAck {
                server_proto_ver: PROTOCOL_VERSION_V1,
                capabilities: ServiceCapabilities::v1_all(),
                running_pid: None,
            }
        );

        for unsupported in [0u16, PROTOCOL_VERSION_V1 + 1, u16::MAX] {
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
                    } if message.contains(&unsupported.to_string()) && message.contains("1..=1")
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
    fn stderr_ring_buffer_bounds_capacity_and_tail_counts() {
        let mut ring = StderrRingBuffer::new(3);
        assert!(ring.tail(5).is_empty());

        for idx in 1..=5 {
            ring.push_line(format!("line-{idx}"));
        }
        assert!(ring.tail(0).is_empty());
        assert_eq!(ring.tail(2), vec!["line-4", "line-5"]);
        assert_eq!(ring.tail(10), vec!["line-3", "line-4", "line-5"]);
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
