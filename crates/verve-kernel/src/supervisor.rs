//! Static process supervision strategies (`Direct` and `Service`) for proxy kernels.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use crate::KernelError;

/// Default maximum number of stderr lines retained in memory per supervised kernel.
const DEFAULT_STDERR_CAPACITY: usize = 256;

/// PID tracking file written in `work_dir` for [`DirectProcessSupervisor`] orphan cleanup.
pub const DIRECT_PID_FILE_NAME: &str = "verve-mihomo-direct.pid";

/// Maximum duration to wait for graceful termination on Unix before escalating to `SIGKILL`.
#[cfg(unix)]
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum duration to wait for graceful termination on Windows after sending `CTRL_BREAK_EVENT`
/// before escalating to `TerminateProcess`.
#[cfg(windows)]
const WINDOWS_GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_millis(2500);

/// Bounded drain timeout for stdout/stderr reader tasks after child termination or unexpected exit.
const TASK_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// Windows process creation flag suppressing console window flashes on child spawn.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Windows process creation flag placing the child in its own console process group so
/// `GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid)` can signal it gracefully.
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Bounded ring buffer of trailing stderr lines.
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

#[cfg(windows)]
mod windows_job {
    use std::os::windows::io::RawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    /// RAII handle to a Windows Job Object configured with `KILL_ON_JOB_CLOSE`.
    #[derive(Debug)]
    pub(super) struct KillOnCloseJob(HANDLE);

    // SAFETY: Windows Job Object handles are kernel objects safe to send/drop across threads.
    unsafe impl Send for KillOnCloseJob {}
    unsafe impl Sync for KillOnCloseJob {}

    impl KillOnCloseJob {
        pub(super) fn attach(process_handle: RawHandle) -> Result<Self, std::io::Error> {
            // SAFETY: null security attributes and unnamed job object are valid for CreateJobObjectW.
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }

            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            // SAFETY: `info` is properly initialized and sized for JobObjectExtendedLimitInformation.
            let set_ok = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                        .expect("job info size fits in u32"),
                )
            };
            if set_ok == 0 {
                let err = std::io::Error::last_os_error();
                unsafe { CloseHandle(job) };
                return Err(err);
            }

            // SAFETY: `job` is valid and `process_handle` comes from a live child process.
            let assign_ok = unsafe { AssignProcessToJobObject(job, process_handle as HANDLE) };
            if assign_ok == 0 {
                let err = std::io::Error::last_os_error();
                unsafe { CloseHandle(job) };
                return Err(err);
            }

            Ok(Self(job))
        }
    }

    impl Drop for KillOnCloseJob {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned Job Object handle created by `CreateJobObjectW`.
                unsafe { CloseHandle(self.0) };
            }
        }
    }
}

#[cfg(windows)]
mod windows_console {
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_GEN_FAILURE, GetLastError};
    use windows_sys::Win32::System::Console::{
        AttachConsole, CTRL_BREAK_EVENT, FreeConsole, GenerateConsoleCtrlEvent,
        SetConsoleCtrlHandler,
    };

    static CONSOLE_CTRL_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    unsafe extern "system" fn ignore_ctrl_break_handler(_ctrl_type: u32) -> i32 {
        1
    }

    /// Attempts to deliver a graceful `CTRL_BREAK_EVENT` to a child process group on Windows.
    ///
    /// When the caller has no attached console (for example a `windows_subsystem = "windows"` GUI
    /// process), temporarily attaches to the child's hidden `CREATE_NO_WINDOW` console via
    /// `AttachConsole(pid)` under a process-wide mutex, suppresses self-delivery, sends
    /// `CTRL_BREAK_EVENT` to process group `pid`, and detaches via `FreeConsole()`.
    ///
    /// Returns `true` only if Win32 reported that the control event was delivered.
    pub(super) fn request_graceful_stop(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }

        let lock = CONSOLE_CTRL_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());

        let mut attached = false;
        for attempt in 0..3 {
            // SAFETY: Protected by `CONSOLE_CTRL_LOCK`. `AttachConsole` only succeeds when the
            // current process has no console; if it fails with `ERROR_ACCESS_DENIED`, the caller
            // already owns an interactive console which we MUST NOT detach via `FreeConsole()`.
            if unsafe { AttachConsole(pid) != 0 } {
                attached = true;
                break;
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_ACCESS_DENIED {
                break;
            }
            if err == ERROR_GEN_FAILURE && attempt < 2 {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            break;
        }

        if attached {
            // SAFETY: Suppress CTRL_C / CTRL_BREAK handling in our own process while attached to
            // the child console, then detach before returning.
            unsafe {
                let _ = SetConsoleCtrlHandler(None, 1);
                let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_break_handler), 1);
            }
            let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0 };
            unsafe {
                let _ = FreeConsole();
                let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_break_handler), 0);
                let _ = SetConsoleCtrlHandler(None, 0);
            }
            return sent;
        }

        // Fallback when running interactively with an existing console (succeeds only when the
        // child shares the caller's console).
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_break_handler), 1);
        }
        let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0 };
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_break_handler), 0);
        }
        sent
    }
}

/// Process supervisor strategy selected via static enum dispatch.
#[derive(Debug)]
pub enum KernelSupervisor {
    /// Spawns and supervises the kernel directly as an unprivileged child process.
    Direct(DirectProcessSupervisor),
    /// Delegates privileged kernel supervision over local IPC to `verve-service`.
    Service(DaemonIpcSupervisor),
}

impl KernelSupervisor {
    /// Starts the kernel process with the given binary, working directory, and config path.
    pub async fn start(
        &mut self,
        bin_path: &Path,
        work_dir: &Path,
        config_path: &Path,
    ) -> Result<u32, KernelError> {
        match self {
            Self::Direct(sup) => sup.start(bin_path, work_dir, config_path).await,
            Self::Service(sup) => sup.start(bin_path, work_dir, config_path).await,
        }
    }

    /// Stops the currently running kernel process, if any.
    pub async fn stop(&mut self) -> Result<(), KernelError> {
        match self {
            Self::Direct(sup) => sup.stop().await,
            Self::Service(sup) => sup.stop().await,
        }
    }

    /// Returns the OS process ID if the kernel is currently running.
    pub fn pid(&self) -> Option<u32> {
        match self {
            Self::Direct(sup) => sup.pid(),
            Self::Service(sup) => sup.pid(),
        }
    }

    /// Returns `true` if a supervised kernel process is still alive.
    pub fn is_running(&self) -> bool {
        match self {
            Self::Direct(sup) => sup.is_running(),
            Self::Service(sup) => sup.is_running(),
        }
    }

    /// Returns up to `max_lines` trailing stderr lines ordered oldest-to-newest.
    pub fn stderr_tail(&self, max_lines: usize) -> Vec<String> {
        match self {
            Self::Direct(sup) => sup.stderr_tail(max_lines),
            Self::Service(sup) => sup.stderr_tail(max_lines),
        }
    }

    /// Queries authoritative liveness from the underlying OS child handle or remote service
    /// daemon, updating cached status for [`Self::Service`] supervisors and draining any
    /// buffered stderr output if a [`Self::Direct`] child exited unexpectedly.
    pub async fn refresh_running(&mut self) -> Result<bool, KernelError> {
        match self {
            Self::Direct(sup) => {
                let running = sup.is_running();
                if !running {
                    sup.drain_output().await;
                }
                Ok(running)
            }
            Self::Service(sup) => sup.refresh_status().await.map(|status| status.running),
        }
    }

    /// Returns the active remote control endpoint reported by [`Self::Service`], if any.
    pub fn ctrl_endpoint(&self) -> Option<&str> {
        match self {
            Self::Direct(_) => None,
            Self::Service(sup) => sup.ctrl_endpoint(),
        }
    }

    /// Stages compiled runtime configuration and assets into the service-private runtime directory.
    ///
    /// Returns `Ok(None)` for [`Self::Direct`] or when the remote service client does not support
    /// in-place runtime staging.
    pub async fn stage_runtime(
        &self,
        config_path: &Path,
        work_dir: &Path,
    ) -> Result<Option<StagedRuntimePaths>, KernelError> {
        match self {
            Self::Direct(_) => Ok(None),
            Self::Service(sup) => sup.stage_runtime(config_path, work_dir).await,
        }
    }

    /// Requests an in-place remote restart on [`Self::Service`], updating cached PID state.
    pub async fn restart_remote(&mut self, config_path: Option<&Path>) -> Result<u32, KernelError> {
        match self {
            Self::Direct(_) => Err(KernelError::ServiceUnavailable),
            Self::Service(sup) => sup.restart(config_path).await,
        }
    }

    /// Fetches up to `max_lines` trailing output lines from the supervised process, draining
    /// any pending crash output for [`Self::Direct`] and querying the remote daemon for
    /// [`Self::Service`] (falling back to cached lines on IPC error).
    pub async fn refresh_stderr_tail(&self, max_lines: usize) -> Vec<String> {
        match self {
            Self::Direct(sup) => {
                if !sup.is_running() {
                    sup.drain_output().await;
                }
                sup.stderr_tail(max_lines)
            }
            Self::Service(sup) => sup
                .fetch_stderr_tail(max_lines)
                .await
                .unwrap_or_else(|_| sup.stderr_tail(max_lines)),
        }
    }
}

#[derive(Debug, Default)]
struct DirectRuntimeState {
    child: Option<Child>,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    draining_tasks: Vec<JoinHandle<()>>,
    pid_file: Option<PathBuf>,
    #[cfg(windows)]
    job: Option<windows_job::KillOnCloseJob>,
    #[cfg(unix)]
    pgid: Option<i32>,
}

#[derive(Debug)]
struct DirectProcessInner {
    runtime: Mutex<DirectRuntimeState>,
    stderr_ring: Arc<Mutex<StderrRingBuffer>>,
}

/// Direct unprivileged child-process supervisor with bounded stderr capture, graceful stop,
/// unexpected-exit cleanup, and PID-tracked anti-orphan recovery.
#[derive(Debug)]
pub struct DirectProcessSupervisor {
    inner: Box<DirectProcessInner>,
}

impl Default for DirectProcessSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectProcessSupervisor {
    /// Creates a new direct process supervisor with the default stderr ring buffer capacity.
    pub fn new() -> Self {
        Self::with_stderr_capacity(DEFAULT_STDERR_CAPACITY)
    }

    /// Creates a new direct process supervisor retaining at most `stderr_capacity` stderr lines.
    pub fn with_stderr_capacity(stderr_capacity: usize) -> Self {
        Self {
            inner: Box::new(DirectProcessInner {
                runtime: Mutex::new(DirectRuntimeState::default()),
                stderr_ring: Arc::new(Mutex::new(StderrRingBuffer::new(stderr_capacity))),
            }),
        }
    }

    /// Cleans up a stale orphaned process recorded in `work_dir/verve-mihomo-direct.pid`
    /// from an earlier hard crash, after verifying the running process executable matches
    /// the recorded binary path.
    ///
    /// Returns `Ok(Some(pid))` if a stale matching orphan was terminated, or `Ok(None)` if
    /// no PID file existed, the process already exited, or the PID was recycled by another binary.
    pub async fn cleanup_stale_orphan(work_dir: &Path) -> Result<Option<u32>, KernelError> {
        let pid_path = work_dir.join(DIRECT_PID_FILE_NAME);
        if !pid_path.exists() {
            return Ok(None);
        }

        let work_dir_owned = work_dir.to_path_buf();
        tokio::task::spawn_blocking(move || cleanup_stale_orphan_blocking(&work_dir_owned))
            .await
            .map_err(|err| {
                KernelError::Io(std::io::Error::other(format!(
                    "orphan cleanup worker failed: {err}"
                )))
            })?
    }

    /// Spawns `bin_path` with standard kernel flags (`-d <work_dir> -f <config_path>`).
    pub async fn start(
        &mut self,
        bin_path: &Path,
        work_dir: &Path,
        config_path: &Path,
    ) -> Result<u32, KernelError> {
        let args = [
            OsStr::new("-d"),
            work_dir.as_os_str(),
            OsStr::new("-f"),
            config_path.as_os_str(),
        ];
        self.start_with_args(bin_path, work_dir, args).await
    }

    /// Spawns `bin_path` in `work_dir` with explicit command-line arguments.
    pub async fn start_with_args<I, S>(
        &mut self,
        bin_path: &Path,
        work_dir: &Path,
        args: I,
    ) -> Result<u32, KernelError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        if let Some(pid) = self.pid() {
            return Err(KernelError::AlreadyRunning { pid });
        }

        // Clean up any finished reader tasks from a prior unexpected exit and terminate any
        // stale direct orphan left behind in `work_dir` by a previous hard crash.
        self.drain_output().await;
        match Self::cleanup_stale_orphan(work_dir).await {
            Ok(Some(stale_pid)) => {
                tracing::info!(
                    stale_pid,
                    work_dir = %work_dir.display(),
                    "terminated stale orphaned kernel process before respawn"
                );
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    work_dir = %work_dir.display(),
                    error = %err,
                    "stale orphan cleanup encountered an error; continuing startup"
                );
            }
        }

        self.inner
            .stderr_ring
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .lines
            .clear();

        let mut cmd = Command::new(bin_path);
        cmd.args(args)
            .current_dir(work_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        }

        #[cfg(target_os = "linux")]
        {
            // SAFETY: `setpgid` and `prctl(PR_SET_PDEATHSIG, SIGTERM)` are async-signal-safe
            // and prevent orphaned child/descendant processes if Verve exits unexpectedly.
            unsafe {
                cmd.pre_exec(|| {
                    let _ = libc::setpgid(0, 0);
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        #[cfg(all(unix, not(target_os = "linux")))]
        {
            // SAFETY: `setpgid(0, 0)` is async-signal-safe and isolates the child into its own
            // process group so `stop`/`Drop` can terminate the entire subtree cleanly on macOS.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setpgid(0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        let mut child = cmd.spawn().map_err(KernelError::ProcessSpawn)?;
        let pid = child.id().ok_or_else(|| {
            KernelError::ProcessSpawn(std::io::Error::other("spawned child process has no PID"))
        })?;

        #[cfg(windows)]
        let (job, recorded_bin, start_time) = {
            let handle = child.raw_handle();
            let job = handle.and_then(|h| match windows_job::KillOnCloseJob::attach(h) {
                Ok(job) => Some(job),
                Err(err) => {
                    tracing::warn!(
                        pid,
                        error = %err,
                        "failed to attach child process to Windows kill-on-close job object"
                    );
                    None
                }
            });
            let resolved = handle
                .and_then(|h| query_process_image_path(h as windows_sys::Win32::Foundation::HANDLE))
                .unwrap_or_else(|| bin_path.to_path_buf());
            let start_time = handle.and_then(|h| {
                query_process_creation_time(h as windows_sys::Win32::Foundation::HANDLE)
            });
            (job, resolved, start_time)
        };

        #[cfg(unix)]
        let (pgid, recorded_bin, start_time) = {
            let resolved =
                std::fs::canonicalize(bin_path).unwrap_or_else(|_| bin_path.to_path_buf());
            let start_time = query_unix_process_start_time(pid);
            (i32::try_from(pid).ok(), resolved, start_time)
        };

        let pid_file = write_pid_file(work_dir, pid, &recorded_bin, start_time);

        let stdout_task = child.stdout.take().map(|stdout| {
            let ring = Arc::clone(&self.inner.stderr_ring);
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
            let ring = Arc::clone(&self.inner.stderr_ring);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    ring.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push_line(line);
                }
            })
        });

        {
            let mut state = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
            state.child = Some(child);
            state.stdout_task = stdout_task;
            state.stderr_task = stderr_task;
            state.pid_file = pid_file;
            #[cfg(windows)]
            {
                state.job = job;
            }
            #[cfg(unix)]
            {
                state.pgid = pgid;
            }
        }

        Ok(pid)
    }

    /// Gracefully stops the supervised child process (waiting briefly before forced termination)
    /// and drains its stdout/stderr reader tasks so crash/shutdown logs are preserved.
    pub async fn stop(&mut self) -> Result<(), KernelError> {
        let maybe_child;
        let pid_file;
        let mut tasks_to_drain;
        #[cfg(windows)]
        let job;
        #[cfg(unix)]
        let pgid;
        {
            let mut state = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
            tasks_to_drain = std::mem::take(&mut state.draining_tasks);
            if let Some(t) = state.stdout_task.take() {
                tasks_to_drain.push(t);
            }
            if let Some(t) = state.stderr_task.take() {
                tasks_to_drain.push(t);
            }
            maybe_child = state.child.take();
            pid_file = state.pid_file.take();
            #[cfg(windows)]
            {
                job = state.job.take();
            }
            #[cfg(unix)]
            {
                pgid = state.pgid.take();
            }
        }

        let mut stop_err: Option<KernelError> = None;

        if let Some(mut child) = maybe_child {
            match child.try_wait() {
                Ok(Some(_)) => {}
                Ok(None) => {
                    #[cfg(unix)]
                    {
                        if let Some(pgid) = pgid {
                            // SAFETY: Signaling `-pgid` sends graceful SIGTERM to the isolated group.
                            unsafe {
                                let _ = libc::kill(-pgid, libc::SIGTERM);
                            }
                        } else if let Some(pid) = child.id()
                            && let Ok(raw_pid) = i32::try_from(pid)
                        {
                            unsafe {
                                let _ = libc::kill(raw_pid, libc::SIGTERM);
                            }
                        }

                        match tokio::time::timeout(GRACEFUL_STOP_TIMEOUT, child.wait()).await {
                            Ok(Ok(_)) => {}
                            Ok(Err(err)) => stop_err = Some(KernelError::Io(err)),
                            Err(_) => {
                                tracing::warn!(
                                    "child process did not exit within {}s after SIGTERM; escalating to SIGKILL",
                                    GRACEFUL_STOP_TIMEOUT.as_secs()
                                );
                                if let Some(pgid) = pgid {
                                    unsafe {
                                        let _ = libc::kill(-pgid, libc::SIGKILL);
                                    }
                                }
                                if let Err(err) = child.kill().await
                                    && err.kind() != std::io::ErrorKind::InvalidInput
                                {
                                    stop_err = Some(KernelError::Io(err));
                                }
                                if stop_err.is_none()
                                    && let Err(err) = child.wait().await
                                {
                                    stop_err = Some(KernelError::Io(err));
                                }
                            }
                        }
                    }

                    #[cfg(windows)]
                    {
                        let graceful_sent = match child.id() {
                            Some(pid) => tokio::task::spawn_blocking(move || {
                                windows_console::request_graceful_stop(pid)
                            })
                            .await
                            .unwrap_or(false),
                            None => false,
                        };

                        let mut exited_gracefully = false;
                        if graceful_sent {
                            match tokio::time::timeout(WINDOWS_GRACEFUL_STOP_TIMEOUT, child.wait())
                                .await
                            {
                                Ok(Ok(_)) => {
                                    exited_gracefully = true;
                                }
                                Ok(Err(err)) => {
                                    stop_err = Some(KernelError::Io(err));
                                    exited_gracefully = true;
                                }
                                Err(_) => {
                                    tracing::warn!(
                                        timeout_ms = WINDOWS_GRACEFUL_STOP_TIMEOUT.as_millis(),
                                        "child process did not exit after CTRL_BREAK_EVENT; escalating to TerminateProcess"
                                    );
                                }
                            }
                        }

                        if !exited_gracefully {
                            if let Err(err) = child.kill().await
                                && err.kind() != std::io::ErrorKind::InvalidInput
                            {
                                stop_err = Some(KernelError::Io(err));
                            }
                            if stop_err.is_none()
                                && let Err(err) = child.wait().await
                            {
                                stop_err = Some(KernelError::Io(err));
                            }
                        }
                    }
                }
                Err(err) => {
                    stop_err = Some(KernelError::Io(err));
                }
            }
        }

        #[cfg(windows)]
        {
            // Closing the kill-on-close Job Object before awaiting stderr EOF terminates any
            // descendant processes that may have inherited the stdout/stderr pipe handles.
            drop(job);
        }

        if let Some(path) = pid_file {
            let _ = std::fs::remove_file(path);
        }

        drain_task_list(&mut tasks_to_drain).await;

        if let Some(err) = stop_err {
            return Err(err);
        }
        Ok(())
    }

    /// Returns the OS process ID if the child process is still alive.
    ///
    /// If the child has exited unexpectedly, immediately reaps the handle, releases the
    /// Windows `KillOnCloseJob` / PID file, and stages the stdout/stderr reader tasks for
    /// bounded draining via [`Self::drain_output`] so crash diagnostics are preserved.
    pub fn pid(&self) -> Option<u32> {
        let mut state = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
        let exited = {
            let child = state.child.as_mut()?;
            matches!(child.try_wait(), Ok(Some(_)) | Err(_))
        };
        if exited {
            reap_exited_state(&mut state);
            return None;
        }
        state.child.as_ref().and_then(Child::id)
    }

    /// Returns `true` if the child process is still alive.
    pub fn is_running(&self) -> bool {
        self.pid().is_some()
    }

    /// Awaits any stdout/stderr reader tasks staged after an unexpected child exit with a
    /// bounded timeout so buffered crash output flushes cleanly into [`Self::stderr_tail`].
    pub async fn drain_output(&self) {
        let mut tasks = {
            let mut state = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
            if state.child.is_none() {
                if let Some(t) = state.stdout_task.take() {
                    state.draining_tasks.push(t);
                }
                if let Some(t) = state.stderr_task.take() {
                    state.draining_tasks.push(t);
                }
            }
            std::mem::take(&mut state.draining_tasks)
        };
        drain_task_list(&mut tasks).await;
    }

    /// Returns up to `max_lines` trailing stderr lines ordered oldest-to-newest.
    pub fn stderr_tail(&self, max_lines: usize) -> Vec<String> {
        self.inner
            .stderr_ring
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .tail(max_lines)
    }
}

fn reap_exited_state(state: &mut DirectRuntimeState) {
    state.child = None;
    #[cfg(windows)]
    {
        // Drop KillOnCloseJob immediately on unexpected exit so we don't leak job handles
        // or keep descendant processes alive.
        state.job = None;
    }
    #[cfg(unix)]
    {
        state.pgid = None;
    }
    if let Some(path) = state.pid_file.take() {
        let _ = std::fs::remove_file(path);
    }
    if let Some(task) = state.stdout_task.take() {
        state.draining_tasks.push(task);
    }
    if let Some(task) = state.stderr_task.take() {
        state.draining_tasks.push(task);
    }
}

async fn drain_task_list(tasks: &mut Vec<JoinHandle<()>>) {
    for mut task in tasks.drain(..) {
        if tokio::time::timeout(TASK_DRAIN_TIMEOUT, &mut task)
            .await
            .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DirectPidRecord {
    pid: u32,
    bin: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_time: Option<String>,
}

fn write_pid_file(
    work_dir: &Path,
    pid: u32,
    bin_path: &Path,
    start_time: Option<String>,
) -> Option<PathBuf> {
    let pid_path = work_dir.join(DIRECT_PID_FILE_NAME);
    let record = DirectPidRecord {
        pid,
        bin: bin_path.to_path_buf(),
        start_time,
    };
    let content = match serde_json::to_string(&record) {
        Ok(json) => json,
        Err(err) => {
            tracing::warn!(
                path = %pid_path.display(),
                error = %err,
                "failed to serialize direct supervisor PID file"
            );
            return None;
        }
    };
    match std::fs::write(&pid_path, content) {
        Ok(()) => Some(pid_path),
        Err(err) => {
            tracing::warn!(
                path = %pid_path.display(),
                error = %err,
                "failed to write direct supervisor PID file"
            );
            None
        }
    }
}

fn parse_pid_file(contents: &str) -> Option<DirectPidRecord> {
    let trimmed_all = contents.trim();
    if trimmed_all.starts_with('{')
        && let Ok(record) = serde_json::from_str::<DirectPidRecord>(trimmed_all)
    {
        if record.bin.as_os_str().is_empty() {
            return None;
        }
        return Some(record);
    }

    let mut pid = None;
    let mut bin = None;
    let mut start_time = None;
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(raw_pid) = trimmed.strip_prefix("pid=") {
            pid = raw_pid.trim().parse::<u32>().ok();
        } else if let Some(raw_bin) = trimmed.strip_prefix("bin=") {
            let path = raw_bin.trim();
            if !path.is_empty() {
                bin = Some(PathBuf::from(path));
            }
        } else if let Some(raw_start) = trimmed.strip_prefix("start_time=") {
            let value = raw_start.trim();
            if !value.is_empty() {
                start_time = Some(value.to_owned());
            }
        }
    }
    Some(DirectPidRecord {
        pid: pid?,
        bin: bin?,
        start_time,
    })
}

/// Strips Linux's `" (deleted)"` suffix appended to `/proc/<pid>/exe` when an executable
/// has been unlinked or replaced on disk while a process is still running.
fn strip_deleted_exe_suffix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_suffix(" (deleted)") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

fn executable_matches(running_exe: &Path, recorded_bin: &Path) -> bool {
    let running_normalized = strip_deleted_exe_suffix(running_exe);
    let running_exe = running_normalized.as_path();

    if let (Ok(a), Ok(b)) = (
        std::fs::canonicalize(running_exe),
        std::fs::canonicalize(recorded_bin),
    ) && a == b
    {
        return true;
    }

    #[cfg(windows)]
    {
        let running_str = running_exe.to_string_lossy();
        let recorded_str = recorded_bin.to_string_lossy();
        if running_str.eq_ignore_ascii_case(&recorded_str) {
            return true;
        }
        // Handle bare command names such as `"cmd"` or `"mihomo"` when recorded before resolution.
        if recorded_bin.components().count() == 1 {
            let rec_name = recorded_bin
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or_default();
            let rec_stem = recorded_bin
                .file_stem()
                .and_then(OsStr::to_str)
                .unwrap_or_default();
            let run_name = running_exe
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or_default();
            let run_stem = running_exe
                .file_stem()
                .and_then(OsStr::to_str)
                .unwrap_or_default();
            return (!rec_name.is_empty() && run_name.eq_ignore_ascii_case(rec_name))
                || (!rec_stem.is_empty() && run_stem.eq_ignore_ascii_case(rec_stem));
        }
        false
    }

    #[cfg(not(windows))]
    {
        if running_exe == recorded_bin {
            return true;
        }
        if recorded_bin.components().count() == 1 || running_exe.components().count() == 1 {
            return running_exe.file_name().is_some()
                && running_exe.file_name() == recorded_bin.file_name();
        }
        false
    }
}

#[cfg(windows)]
fn query_process_creation_time(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;

    let mut creation: FILETIME = unsafe { std::mem::zeroed() };
    let mut exit: FILETIME = unsafe { std::mem::zeroed() };
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` is a valid process handle and all FILETIME output pointers are valid.
    let ok = unsafe {
        GetProcessTimes(
            handle,
            &raw mut creation,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    let ticks = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    (ticks > 0).then(|| ticks.to_string())
}

/// Extracts field 22 (`starttime` in clock ticks since boot) from a Linux `/proc/<pid>/stat` line.
///
/// Anchors on the final `')'` so process names containing spaces or nested parentheses parse
/// reliably.
#[cfg(any(target_os = "linux", test))]
fn parse_linux_proc_stat_starttime(stat: &str) -> Option<String> {
    let rparen = stat.rfind(')')?;
    let rest = stat.get(rparen + 1..)?;
    // Field 3 (`state`) is index 0 after `')'`, so field 22 (`starttime`) is index 19.
    let token = rest.split_whitespace().nth(19)?;
    (!token.is_empty() && token.bytes().all(|b| b.is_ascii_digit())).then(|| token.to_owned())
}

#[cfg(target_os = "linux")]
fn query_unix_process_start_time(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_linux_proc_stat_starttime(&stat)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn query_unix_process_start_time(pid: u32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .env("LC_ALL", "C")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let normalized = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!normalized.is_empty()).then_some(normalized)
}

#[cfg(windows)]
fn query_process_image_path(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    let mut buf = vec![0u16; 1024];
    let mut size = u32::try_from(buf.len()).ok()?;
    // SAFETY: `buf` is valid for `size` UTF-16 code units.
    let ok = unsafe {
        windows_sys::Win32::System::Threading::QueryFullProcessImageNameW(
            handle,
            0,
            buf.as_mut_ptr(),
            &mut size,
        )
    };
    if ok == 0 || size == 0 {
        return None;
    }
    buf.truncate(size as usize);
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buf)))
}

fn cleanup_stale_orphan_blocking(work_dir: &Path) -> Result<Option<u32>, KernelError> {
    let pid_path = work_dir.join(DIRECT_PID_FILE_NAME);
    let contents = match std::fs::read_to_string(&pid_path) {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(KernelError::Io(err)),
    };

    let Some(record) = parse_pid_file(&contents) else {
        let _ = std::fs::remove_file(&pid_path);
        return Ok(None);
    };

    if record.pid == 0 || record.pid == std::process::id() {
        let _ = std::fs::remove_file(&pid_path);
        return Ok(None);
    }

    let terminated =
        terminate_verified_orphan(record.pid, &record.bin, record.start_time.as_deref());
    let _ = std::fs::remove_file(&pid_path);
    Ok(terminated.then_some(record.pid))
}

#[cfg(windows)]
fn terminate_verified_orphan(
    pid: u32,
    recorded_bin: &Path,
    recorded_start_time: Option<&str>,
) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
        WaitForSingleObject,
    };

    // SAFETY: `OpenProcess` with standard access flags on `pid` returns NULL if the process
    // does not exist or access is denied.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return false;
    }

    if let Some(expected_start) = recorded_start_time {
        let actual_start = query_process_creation_time(handle);
        if actual_start.as_deref() != Some(expected_start) {
            tracing::warn!(
                pid,
                actual = ?actual_start,
                expected = expected_start,
                "skipping stale PID cleanup because process creation time does not match"
            );
            unsafe { CloseHandle(handle) };
            return false;
        }
    }

    let Some(running_exe) = query_process_image_path(handle) else {
        unsafe { CloseHandle(handle) };
        return false;
    };

    if !executable_matches(&running_exe, recorded_bin) {
        tracing::warn!(
            pid,
            running = %running_exe.display(),
            expected = %recorded_bin.display(),
            "skipping stale PID cleanup because PID belongs to a different executable"
        );
        unsafe { CloseHandle(handle) };
        return false;
    }

    // SAFETY: Verified `handle` refers to the expected orphaned kernel binary.
    let ok = unsafe { TerminateProcess(handle, 1) };
    if ok != 0 {
        unsafe {
            let _ = WaitForSingleObject(handle, 2000);
        }
    }
    unsafe { CloseHandle(handle) };
    ok != 0
}

#[cfg(target_os = "macos")]
fn query_macos_proc_pidpath(pid: u32) -> Option<PathBuf> {
    const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
    unsafe extern "C" {
        fn proc_pidpath(
            pid: libc::c_int,
            buffer: *mut libc::c_void,
            buffersize: u32,
        ) -> libc::c_int;
    }
    let raw_pid = libc::c_int::try_from(pid).ok()?;
    let mut buf = vec![0u8; PROC_PIDPATHINFO_MAXSIZE];
    // SAFETY: `buf` is a valid writable buffer of `PROC_PIDPATHINFO_MAXSIZE` bytes.
    let len = unsafe {
        proc_pidpath(
            raw_pid,
            buf.as_mut_ptr().cast::<libc::c_void>(),
            u32::try_from(buf.len()).ok()?,
        )
    };
    if len <= 0 {
        return None;
    }
    let len = usize::try_from(len).ok()?.min(buf.len());
    let path_str = std::str::from_utf8(&buf[..len])
        .ok()?
        .trim_end_matches('\0');
    (!path_str.is_empty()).then(|| PathBuf::from(path_str))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn query_ps_process_comm(pid: u32) -> Option<PathBuf> {
    let output = std::process::Command::new("ps")
        .env("LC_ALL", "C")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let comm = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!comm.is_empty()).then(|| PathBuf::from(comm))
}

#[cfg(unix)]
fn query_unix_process_exe(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|p| strip_deleted_exe_suffix(&p))
    }

    #[cfg(target_os = "macos")]
    {
        query_macos_proc_pidpath(pid).or_else(|| query_ps_process_comm(pid))
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        query_ps_process_comm(pid)
    }
}

#[cfg(unix)]
fn terminate_verified_orphan(
    pid: u32,
    recorded_bin: &Path,
    recorded_start_time: Option<&str>,
) -> bool {
    let Ok(raw_pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: `kill(pid, 0)` probes process existence without sending a signal.
    if unsafe { libc::kill(raw_pid, 0) } != 0 {
        return false;
    }

    if let Some(expected_start) = recorded_start_time {
        let actual_start = query_unix_process_start_time(pid);
        if actual_start.as_deref() != Some(expected_start) {
            tracing::warn!(
                pid,
                actual = ?actual_start,
                expected = expected_start,
                "skipping stale PID cleanup because process creation time does not match"
            );
            return false;
        }
    }

    let Some(running_exe) = query_unix_process_exe(pid) else {
        return false;
    };

    if !executable_matches(&running_exe, recorded_bin) {
        tracing::warn!(
            pid,
            running = %running_exe.display(),
            expected = %recorded_bin.display(),
            "skipping stale PID cleanup because PID belongs to a different executable"
        );
        return false;
    }

    // SAFETY: Verified `raw_pid` matches the expected orphaned kernel binary.
    if unsafe { libc::kill(raw_pid, libc::SIGTERM) } != 0 {
        return false;
    }
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(50));
        if unsafe { libc::kill(raw_pid, 0) } != 0 {
            return true;
        }
    }
    unsafe {
        let _ = libc::kill(raw_pid, libc::SIGKILL);
    }
    true
}

impl Drop for DirectProcessSupervisor {
    fn drop(&mut self) {
        let mut state = self.inner.runtime.lock().unwrap_or_else(|p| p.into_inner());
        #[cfg(unix)]
        if let Some(pgid) = state.pgid.take() {
            // SAFETY: Terminate isolated child process group on supervisor drop.
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
            }
        }
        if let Some(mut child) = state.child.take() {
            let _ = child.start_kill();
        }
        #[cfg(windows)]
        {
            state.job = None;
        }
        if let Some(path) = state.pid_file.take() {
            let _ = std::fs::remove_file(path);
        }
        if let Some(task) = state.stdout_task.take() {
            task.abort();
        }
        if let Some(task) = state.stderr_task.take() {
            task.abort();
        }
        for task in state.draining_tasks.drain(..) {
            task.abort();
        }
    }
}

/// Kernel process status snapshot reported by a remote [`ServiceIpcClient`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RemoteKernelStatus {
    /// Whether a supervised kernel process is currently alive.
    pub running: bool,
    /// Operating system process ID when `running` is `true`.
    pub pid: Option<u32>,
    /// Active control endpoint bound by the supervised kernel, if any.
    pub ctrl_endpoint: Option<String>,
}

/// Service-private runtime paths returned by [`ServiceIpcClient::stage_runtime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedRuntimePaths {
    /// Staged configuration file path inside the service-private runtime directory.
    pub config_path: PathBuf,
    /// Service-private runtime working directory passed to the kernel via `-d`.
    pub work_dir: PathBuf,
}

/// Summary of the binary allowlist and runtime isolation policy advertised by `verve-service`.
///
/// Defined in `verve-kernel` as a plain domain type so `verve-kernel` remains independent of
/// `verve-protocol`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RemoteServicePolicy {
    /// Configured trusted binary directories enforced by the remote daemon.
    #[serde(default)]
    pub trusted_dirs: Vec<PathBuf>,
    /// Number of explicitly pinned SHA-256 digests (`0` means non-user-writable trusted dirs are
    /// allowed without pinning).
    #[serde(default)]
    pub pinned_sha256_count: u32,
    /// Optional explicit SHA-256 allowlist hex digests if reported by the daemon.
    #[serde(default)]
    pub allow_sha256: Vec<String>,
    /// Isolated service-private runtime directory used when spawning the kernel, if reported.
    #[serde(default)]
    pub runtime_dir: Option<PathBuf>,
}

/// Enriched v2 remote service handshake and kernel supervision metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RemoteServiceInfo {
    /// Core running/PID/endpoint status of the supervised kernel.
    pub status: RemoteKernelStatus,
    /// Negotiated wire protocol version reported by the daemon, if known.
    pub protocol_version: Option<u16>,
    /// Semantic version string reported by `verve-service`, if available.
    pub service_version: Option<String>,
    /// Whether the remote daemon advertises in-place runtime staging support.
    pub supports_stage_runtime: bool,
    /// Whether the remote daemon advertises graceful shutdown support.
    pub supports_graceful_stop: bool,
    /// Feature capability tokens advertised during handshake.
    pub feature_flags: Vec<String>,
    /// Diagnostic reason captured from the most recent unexpected exit or stop, if any.
    pub last_exit_reason: Option<String>,
    /// Number of restarts performed since daemon startup.
    pub restart_count: u32,
    /// Path to the currently staged configuration file inside the service-private runtime dir.
    pub staged_config_path: Option<String>,
    /// Active binary allowlist and runtime isolation policy advertised during handshake, if known.
    pub policy: Option<RemoteServicePolicy>,
}

/// Dyn-compatible IPC client contract for delegating kernel lifecycle to `verve-service`.
///
/// Defined in `verve-kernel` without pulling `verve-protocol` into the lower crate DAG.
pub trait ServiceIpcClient: Send + Sync + 'static {
    /// Requests the remote privileged daemon to validate and spawn the kernel process.
    fn start_remote<'a>(
        &'a self,
        kernel_id: &'a str,
        bin_path: &'a Path,
        work_dir: &'a Path,
        config_path: &'a Path,
        ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>>;

    /// Requests the remote privileged daemon to stop the supervised kernel process.
    fn stop_remote<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), KernelError>> + Send + 'a>>;

    /// Queries the current remote kernel supervision status.
    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>>;

    /// Fetches up to `max_lines` trailing stderr lines from the remote supervised kernel.
    fn read_remote_stderr_tail<'a>(
        &'a self,
        max_lines: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, KernelError>> + Send + 'a>>;

    /// Stages updated config and non-executable assets into the service-private runtime directory
    /// for zero-downtime hot reload via `PUT /configs?force=true`.
    ///
    /// Returns `Ok(None)` by default for clients/mocks that do not implement runtime staging.
    fn stage_runtime<'a>(
        &'a self,
        config_path: &'a Path,
        work_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StagedRuntimePaths>, KernelError>> + Send + 'a>>
    {
        let _ = (config_path, work_dir);
        Box::pin(async { Ok(None) })
    }

    /// Requests the remote privileged daemon to restart the supervised kernel process, optionally
    /// switching to `config_path`, and returns the restarted PID.
    fn restart_remote<'a>(
        &'a self,
        config_path: Option<&'a Path>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        let _ = config_path;
        Box::pin(async {
            Err(KernelError::Protocol(
                "restart_remote is not supported by this service IPC client".into(),
            ))
        })
    }

    /// Queries enriched remote service metadata (protocol/service version, capabilities, exit reason,
    /// restart count, staged config path) alongside kernel status.
    fn query_remote_service_info<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteServiceInfo, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let status = self.query_remote_status().await?;
            Ok(RemoteServiceInfo {
                status,
                ..RemoteServiceInfo::default()
            })
        })
    }
}

struct DaemonIpcInner {
    client: Option<Arc<dyn ServiceIpcClient>>,
    kernel_id: String,
    ctrl_endpoint: String,
    running: bool,
    pid: Option<u32>,
    cached_stderr: Mutex<Vec<String>>,
}

/// Supervisor that delegates privileged kernel execution over local IPC to `verve-service`.
pub struct DaemonIpcSupervisor {
    inner: Box<DaemonIpcInner>,
}

impl fmt::Debug for DaemonIpcSupervisor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonIpcSupervisor")
            .field("configured", &self.inner.client.is_some())
            .field("kernel_id", &self.inner.kernel_id)
            .field("ctrl_endpoint", &self.inner.ctrl_endpoint)
            .field("running", &self.inner.running)
            .field("pid", &self.inner.pid)
            .finish()
    }
}

impl Default for DaemonIpcSupervisor {
    fn default() -> Self {
        Self::unconfigured()
    }
}

impl DaemonIpcSupervisor {
    /// Creates an unconfigured daemon supervisor whose operations return [`KernelError::ServiceUnavailable`].
    pub fn unconfigured() -> Self {
        Self {
            inner: Box::new(DaemonIpcInner {
                client: None,
                kernel_id: String::from("mihomo"),
                ctrl_endpoint: String::new(),
                running: false,
                pid: None,
                cached_stderr: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Creates a configured daemon IPC supervisor backed by `client`.
    pub fn new(
        client: Arc<dyn ServiceIpcClient>,
        kernel_id: impl Into<String>,
        ctrl_endpoint: impl Into<String>,
    ) -> Self {
        Self {
            inner: Box::new(DaemonIpcInner {
                client: Some(client),
                kernel_id: kernel_id.into(),
                ctrl_endpoint: ctrl_endpoint.into(),
                running: false,
                pid: None,
                cached_stderr: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Returns the logical kernel identifier passed to the remote service.
    pub fn kernel_id(&self) -> &str {
        &self.inner.kernel_id
    }

    /// Returns the control endpoint string configured for this supervisor, if non-empty.
    pub fn ctrl_endpoint(&self) -> Option<&str> {
        (!self.inner.ctrl_endpoint.is_empty()).then_some(self.inner.ctrl_endpoint.as_str())
    }

    /// Updates the control endpoint string used for future remote launches.
    pub fn set_ctrl_endpoint(&mut self, endpoint: impl Into<String>) {
        self.inner.ctrl_endpoint = endpoint.into();
    }

    /// Stages updated config and non-executable assets into the service-private runtime directory.
    pub async fn stage_runtime(
        &self,
        config_path: &Path,
        work_dir: &Path,
    ) -> Result<Option<StagedRuntimePaths>, KernelError> {
        let client = self
            .inner
            .client
            .as_ref()
            .ok_or(KernelError::ServiceUnavailable)?;
        client.stage_runtime(config_path, work_dir).await
    }

    /// Delegates in-place restart of the remote kernel process to `verve-service`.
    pub async fn restart(&mut self, config_path: Option<&Path>) -> Result<u32, KernelError> {
        let client = self
            .inner
            .client
            .as_ref()
            .ok_or(KernelError::ServiceUnavailable)?;
        let pid = client.restart_remote(config_path).await?;
        self.inner.running = true;
        self.inner.pid = Some(pid);
        self.inner
            .cached_stderr
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        Ok(pid)
    }

    /// Refreshes enriched remote service info and updates cached running/PID/endpoint state.
    pub async fn query_service_info(&mut self) -> Result<RemoteServiceInfo, KernelError> {
        let client = self
            .inner
            .client
            .as_ref()
            .ok_or(KernelError::ServiceUnavailable)?;
        let info = client.query_remote_service_info().await?;
        self.inner.running = info.status.running;
        self.inner.pid = if info.status.running {
            info.status.pid
        } else {
            None
        };
        if let Some(endpoint) = &info.status.ctrl_endpoint {
            self.inner.ctrl_endpoint = endpoint.clone();
        }
        Ok(info)
    }

    /// Delegates kernel startup to the remote `verve-service` over IPC.
    pub async fn start(
        &mut self,
        bin_path: &Path,
        work_dir: &Path,
        config_path: &Path,
    ) -> Result<u32, KernelError> {
        let client = self
            .inner
            .client
            .as_ref()
            .ok_or(KernelError::ServiceUnavailable)?;
        let pid = client
            .start_remote(
                &self.inner.kernel_id,
                bin_path,
                work_dir,
                config_path,
                &self.inner.ctrl_endpoint,
            )
            .await?;
        self.inner.running = true;
        self.inner.pid = Some(pid);
        self.inner
            .cached_stderr
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        Ok(pid)
    }

    /// Delegates stopping the remote kernel process to `verve-service`.
    ///
    /// Clears cached running/PID state both on success and when the remote daemon reports
    /// [`KernelError::NotRunning`] (process already exited on its own), preventing stale cached
    /// PIDs from permanently blocking subsequent start/mode-switch operations.
    pub async fn stop(&mut self) -> Result<(), KernelError> {
        let client = self
            .inner
            .client
            .as_ref()
            .ok_or(KernelError::ServiceUnavailable)?;
        match client.stop_remote().await {
            Ok(()) => {
                self.inner.running = false;
                self.inner.pid = None;
                Ok(())
            }
            Err(KernelError::NotRunning) => {
                self.inner.running = false;
                self.inner.pid = None;
                Err(KernelError::NotRunning)
            }
            Err(err) => Err(err),
        }
    }

    /// Refreshes cached running/PID status from the remote daemon.
    pub async fn refresh_status(&mut self) -> Result<RemoteKernelStatus, KernelError> {
        let client = self
            .inner
            .client
            .as_ref()
            .ok_or(KernelError::ServiceUnavailable)?;
        let status = client.query_remote_status().await?;
        self.inner.running = status.running;
        self.inner.pid = if status.running { status.pid } else { None };
        if let Some(endpoint) = &status.ctrl_endpoint {
            self.inner.ctrl_endpoint = endpoint.clone();
        }
        Ok(status)
    }

    /// Fetches up to `max_lines` trailing stderr lines from the remote daemon and updates cache.
    pub async fn fetch_stderr_tail(&self, max_lines: usize) -> Result<Vec<String>, KernelError> {
        let client = self
            .inner
            .client
            .as_ref()
            .ok_or(KernelError::ServiceUnavailable)?;
        let lines = client.read_remote_stderr_tail(max_lines).await?;
        *self
            .inner
            .cached_stderr
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = lines.clone();
        Ok(lines)
    }

    /// Returns the cached OS process ID if the remote kernel is thought to be running.
    pub fn pid(&self) -> Option<u32> {
        self.inner.pid
    }

    /// Returns the cached running state from the last `start`, `stop`, or `refresh_status`.
    pub fn is_running(&self) -> bool {
        self.inner.running
    }

    /// Returns up to `max_lines` cached trailing stderr lines fetched via [`Self::fetch_stderr_tail`].
    pub fn stderr_tail(&self, max_lines: usize) -> Vec<String> {
        if max_lines == 0 {
            return Vec::new();
        }
        let guard = self
            .inner
            .cached_stderr
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let skip = guard.len().saturating_sub(max_lines);
        guard.iter().skip(skip).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_ring_buffer_keeps_bounded_tail() {
        let mut ring = StderrRingBuffer::new(3);
        for idx in 1..=5 {
            ring.push_line(format!("line-{idx}"));
        }

        assert_eq!(ring.tail(10), vec!["line-3", "line-4", "line-5"]);
        assert_eq!(ring.tail(2), vec!["line-4", "line-5"]);
        assert!(ring.tail(0).is_empty());

        let mut zero_cap = StderrRingBuffer::new(0);
        zero_cap.push_line("ignored".into());
        assert!(zero_cap.tail(5).is_empty());
    }

    fn unique_test_work_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "verve-sup-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create test work dir");
        dir
    }

    #[tokio::test]
    async fn direct_supervisor_spawns_captures_stderr_and_stops_cleanly() {
        let work_dir = unique_test_work_dir("stop");
        let mut supervisor = DirectProcessSupervisor::with_stderr_capacity(2);

        #[cfg(windows)]
        let (bin, args): (&str, Vec<&str>) = (
            "cmd",
            vec![
                "/C",
                "echo err-1 1>&2 & echo err-2 1>&2 & echo err-3 1>&2 & ping -n 6 127.0.0.1 >NUL",
            ],
        );

        #[cfg(not(windows))]
        let (bin, args): (&str, Vec<&str>) = (
            "sh",
            vec![
                "-c",
                "echo err-1 >&2; echo err-2 >&2; echo err-3 >&2; sleep 5",
            ],
        );

        let pid = supervisor
            .start_with_args(Path::new(bin), &work_dir, args)
            .await
            .expect("short-lived command should spawn");
        assert!(pid > 0);
        assert!(supervisor.is_running());
        assert_eq!(supervisor.pid(), Some(pid));
        assert!(work_dir.join(DIRECT_PID_FILE_NAME).exists());

        // Wait briefly for the spawned shell to flush stderr lines.
        for _ in 0..40 {
            if supervisor.stderr_tail(2).len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        supervisor.stop().await.expect("stop should succeed");
        assert!(!supervisor.is_running());
        assert_eq!(supervisor.pid(), None);
        assert!(!work_dir.join(DIRECT_PID_FILE_NAME).exists());

        let tail = supervisor
            .stderr_tail(2)
            .into_iter()
            .map(|line| line.trim().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(tail, vec!["err-2", "err-3"]);
        let _ = std::fs::remove_dir_all(&work_dir);
    }

    #[tokio::test]
    async fn direct_supervisor_reaps_unexpected_exit_and_preserves_crash_stderr() {
        let work_dir = unique_test_work_dir("crash");
        let mut supervisor = KernelSupervisor::Direct(DirectProcessSupervisor::new());

        #[cfg(windows)]
        let (bin, args): (&str, Vec<&str>) = (
            "cmd",
            vec!["/C", "echo fatal-crash-reason 1>&2 & exit /b 1"],
        );

        #[cfg(not(windows))]
        let (bin, args): (&str, Vec<&str>) =
            ("sh", vec!["-c", "echo fatal-crash-reason >&2; exit 1"]);

        if let KernelSupervisor::Direct(ref mut direct) = supervisor {
            direct
                .start_with_args(Path::new(bin), &work_dir, args)
                .await
                .expect("fast-failing child should spawn");
        }

        // Wait for the child to exit unexpectedly.
        for _ in 0..40 {
            if !supervisor.refresh_running().await.unwrap() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        assert!(!supervisor.is_running());
        assert!(
            !work_dir.join(DIRECT_PID_FILE_NAME).exists(),
            "PID file must be removed when unexpected exit is reaped"
        );

        let tail = supervisor.refresh_stderr_tail(10).await;
        assert!(
            tail.iter().any(|line| line.contains("fatal-crash-reason")),
            "crash stderr must be preserved after unexpected exit, got: {tail:?}"
        );
        let _ = std::fs::remove_dir_all(&work_dir);
    }

    #[tokio::test]
    async fn cleanup_stale_orphan_terminates_matching_process_and_skips_mismatched_pid() {
        let work_dir = unique_test_work_dir("orphan");

        // 1. Spawn a stray child process and record it in the PID file.
        #[cfg(windows)]
        let (bin, args): (&str, Vec<&str>) = ("cmd", vec!["/C", "ping -n 15 127.0.0.1 >NUL"]);
        #[cfg(not(windows))]
        let (bin, args): (&str, Vec<&str>) = ("sh", vec!["-c", "sleep 15"]);

        let mut stray = Command::new(bin)
            .args(&args)
            .current_dir(&work_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stray child");
        let stray_pid = stray.id().expect("stray pid");

        write_pid_file(&work_dir, stray_pid, Path::new(bin), None).expect("write pid file");
        let killed = DirectProcessSupervisor::cleanup_stale_orphan(&work_dir)
            .await
            .expect("orphan cleanup must succeed");
        assert_eq!(killed, Some(stray_pid));
        assert!(!work_dir.join(DIRECT_PID_FILE_NAME).exists());
        let _ = tokio::time::timeout(Duration::from_secs(2), stray.wait()).await;

        // 2. Write a PID file with our own PID or a mismatched binary name -> must NOT kill.
        write_pid_file(
            &work_dir,
            std::process::id(),
            Path::new("definitely-not-me"),
            None,
        )
        .expect("write self pid file");
        let skipped = DirectProcessSupervisor::cleanup_stale_orphan(&work_dir)
            .await
            .expect("self PID cleanup must be a safe no-op");
        assert_eq!(skipped, None);
        assert!(!work_dir.join(DIRECT_PID_FILE_NAME).exists());

        let _ = std::fs::remove_dir_all(&work_dir);
    }

    #[test]
    fn executable_matches_strips_linux_deleted_exe_suffix() {
        assert_eq!(
            strip_deleted_exe_suffix(Path::new("/usr/local/bin/mihomo (deleted)")),
            PathBuf::from("/usr/local/bin/mihomo")
        );
        assert_eq!(
            strip_deleted_exe_suffix(Path::new("/usr/local/bin/mihomo")),
            PathBuf::from("/usr/local/bin/mihomo")
        );
        assert!(executable_matches(
            Path::new("/usr/local/bin/mihomo (deleted)"),
            Path::new("/usr/local/bin/mihomo")
        ));
        assert!(executable_matches(
            Path::new("/usr/local/bin/mihomo (deleted)"),
            Path::new("mihomo")
        ));
        assert!(!executable_matches(
            Path::new("/usr/bin/python3 (deleted)"),
            Path::new("/usr/local/bin/mihomo")
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_executable_matches_handles_ps_basename_fallback() {
        assert!(executable_matches(
            Path::new("mihomo"),
            Path::new("/Applications/Verve.app/Contents/MacOS/mihomo")
        ));
        assert!(!executable_matches(
            Path::new("python3"),
            Path::new("/Applications/Verve.app/Contents/MacOS/mihomo")
        ));
        assert!(!executable_matches(
            Path::new("/other/bin/mihomo"),
            Path::new("/Applications/Verve.app/Contents/MacOS/mihomo")
        ));
    }

    #[test]
    fn pid_file_parses_json_with_start_time_and_legacy_kv_format() {
        let json = r#"{"pid":4321,"bin":"/usr/local/bin/mihomo","start_time":"987654321"}"#;
        let parsed = parse_pid_file(json).expect("JSON PID record parses");
        assert_eq!(parsed.pid, 4321);
        assert_eq!(parsed.bin, PathBuf::from("/usr/local/bin/mihomo"));
        assert_eq!(parsed.start_time.as_deref(), Some("987654321"));

        let json_no_start = r#"{"pid":4321,"bin":"/usr/local/bin/mihomo"}"#;
        let parsed_no_start =
            parse_pid_file(json_no_start).expect("JSON PID record without start_time parses");
        assert_eq!(parsed_no_start.start_time, None);

        let legacy = "pid=1234\nbin=/opt/mihomo\n";
        let parsed_legacy = parse_pid_file(legacy).expect("legacy key=value PID record parses");
        assert_eq!(parsed_legacy.pid, 1234);
        assert_eq!(parsed_legacy.bin, PathBuf::from("/opt/mihomo"));
        assert_eq!(parsed_legacy.start_time, None);

        assert!(parse_pid_file(r#"{"pid":1,"bin":""}"#).is_none());
    }

    #[test]
    fn parse_linux_proc_stat_starttime_handles_spaces_and_parens_in_comm() {
        let sample = "4242 (mihomo (v1.19) core) S 1 4242 4242 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 8 0 98765432 123456 789";
        assert_eq!(
            parse_linux_proc_stat_starttime(sample).as_deref(),
            Some("98765432")
        );
        assert_eq!(parse_linux_proc_stat_starttime("malformed"), None);
    }

    #[tokio::test]
    async fn cleanup_stale_orphan_skips_when_start_time_mismatches_pid_reuse() {
        let work_dir = unique_test_work_dir("pid-reuse");

        #[cfg(windows)]
        let (bin, args): (&str, Vec<&str>) = ("cmd", vec!["/C", "ping -n 15 127.0.0.1 >NUL"]);
        #[cfg(not(windows))]
        let (bin, args): (&str, Vec<&str>) = ("sh", vec!["-c", "sleep 15"]);

        let mut stray = Command::new(bin)
            .args(&args)
            .current_dir(&work_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stray child");
        let stray_pid = stray.id().expect("stray pid");

        // Record a bogus start_time to simulate PID reuse after an OS reboot/wraparound.
        write_pid_file(
            &work_dir,
            stray_pid,
            Path::new(bin),
            Some("111111111111111".to_owned()),
        )
        .expect("write pid file with mismatched start_time");

        let skipped = DirectProcessSupervisor::cleanup_stale_orphan(&work_dir)
            .await
            .expect("orphan cleanup must succeed without killing mismatched start_time");
        assert_eq!(skipped, None);
        assert!(
            stray.try_wait().expect("try_wait").is_none(),
            "live process with different start_time must NOT be terminated"
        );

        let _ = stray.kill().await;
        let _ = stray.wait().await;
        let _ = std::fs::remove_dir_all(&work_dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_graceful_stop_rejects_zero_pid() {
        assert!(!windows_console::request_graceful_stop(0));
    }

    #[tokio::test]
    async fn daemon_supervisor_unconfigured_returns_service_unavailable() {
        let mut supervisor = KernelSupervisor::Service(DaemonIpcSupervisor::unconfigured());
        assert!(!supervisor.is_running());
        assert_eq!(supervisor.pid(), None);
        assert!(supervisor.stderr_tail(10).is_empty());

        let err = supervisor
            .start(
                Path::new("mihomo"),
                Path::new("."),
                Path::new("config.yaml"),
            )
            .await
            .expect_err("unconfigured service supervisor must report unavailable");
        assert!(matches!(err, KernelError::ServiceUnavailable));

        let stop_err = supervisor
            .stop()
            .await
            .expect_err("unconfigured service supervisor must report unavailable on stop");
        assert!(matches!(stop_err, KernelError::ServiceUnavailable));
    }

    struct MockServiceIpcClient {
        state: Mutex<RemoteKernelStatus>,
        stderr: Mutex<Vec<String>>,
    }

    impl MockServiceIpcClient {
        fn new(stderr_lines: Vec<String>) -> Self {
            Self {
                state: Mutex::new(RemoteKernelStatus::default()),
                stderr: Mutex::new(stderr_lines),
            }
        }
    }

    impl ServiceIpcClient for MockServiceIpcClient {
        fn start_remote<'a>(
            &'a self,
            _kernel_id: &'a str,
            _bin_path: &'a Path,
            _work_dir: &'a Path,
            _config_path: &'a Path,
            ctrl_endpoint: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
            Box::pin(async move {
                let mut guard = self.state.lock().unwrap();
                if guard.running {
                    return Err(KernelError::AlreadyRunning {
                        pid: guard.pid.unwrap_or(0),
                    });
                }
                guard.running = true;
                guard.pid = Some(9527);
                guard.ctrl_endpoint = Some(ctrl_endpoint.to_owned());
                Ok(9527)
            })
        }

        fn stop_remote<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<(), KernelError>> + Send + 'a>> {
            Box::pin(async move {
                let mut guard = self.state.lock().unwrap();
                if !guard.running {
                    return Err(KernelError::NotRunning);
                }
                guard.running = false;
                guard.pid = None;
                Ok(())
            })
        }

        fn query_remote_status<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>>
        {
            Box::pin(async move { Ok(self.state.lock().unwrap().clone()) })
        }

        fn read_remote_stderr_tail<'a>(
            &'a self,
            max_lines: usize,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, KernelError>> + Send + 'a>> {
            Box::pin(async move {
                let guard = self.stderr.lock().unwrap();
                let skip = guard.len().saturating_sub(max_lines);
                Ok(guard.iter().skip(skip).cloned().collect())
            })
        }
    }

    #[tokio::test]
    async fn daemon_supervisor_delegates_lifecycle_and_status_to_ipc_client() {
        let client = Arc::new(MockServiceIpcClient::new(vec![
            "boot".into(),
            "ready".into(),
            "serving".into(),
        ]));
        let mut sup = DaemonIpcSupervisor::new(client.clone(), "mihomo", r"\\.\pipe\verve-test");

        assert!(!sup.is_running());
        assert_eq!(sup.pid(), None);
        assert_eq!(sup.kernel_id(), "mihomo");
        assert_eq!(sup.ctrl_endpoint(), Some(r"\\.\pipe\verve-test"));

        let pid = sup
            .start(
                Path::new("mihomo"),
                Path::new("."),
                Path::new("config.yaml"),
            )
            .await
            .expect("mock remote start should succeed");
        assert_eq!(pid, 9527);
        assert!(sup.is_running());
        assert_eq!(sup.pid(), Some(9527));

        let status = sup
            .refresh_status()
            .await
            .expect("refresh_status should succeed");
        assert_eq!(
            status,
            RemoteKernelStatus {
                running: true,
                pid: Some(9527),
                ctrl_endpoint: Some(r"\\.\pipe\verve-test".into()),
            }
        );

        let tail = sup
            .fetch_stderr_tail(2)
            .await
            .expect("fetch_stderr_tail should succeed");
        assert_eq!(tail, vec!["ready", "serving"]);
        assert_eq!(sup.stderr_tail(1), vec!["serving"]);

        sup.stop().await.expect("mock remote stop should succeed");
        assert!(!sup.is_running());
        assert_eq!(sup.pid(), None);
    }

    #[tokio::test]
    async fn daemon_supervisor_stop_clears_cached_state_on_not_running() {
        let client = Arc::new(MockServiceIpcClient::new(vec!["fatal crash".into()]));
        let mut sup = DaemonIpcSupervisor::new(client.clone(), "mihomo", r"\\.\pipe\verve-test");

        let pid = sup
            .start(
                Path::new("mihomo"),
                Path::new("."),
                Path::new("config.yaml"),
            )
            .await
            .expect("mock remote start should succeed");
        assert_eq!(pid, 9527);
        assert!(sup.is_running());
        assert_eq!(sup.pid(), Some(9527));

        // Simulate the remote kernel process exiting on its own before `stop()` is called.
        {
            let mut state = client.state.lock().unwrap();
            state.running = false;
            state.pid = None;
        }

        let err = sup
            .stop()
            .await
            .expect_err("stopping an already-exited remote kernel must report NotRunning");
        assert!(matches!(err, KernelError::NotRunning));
        assert!(
            !sup.is_running(),
            "DaemonIpcSupervisor must clear cached running flag on NotRunning"
        );
        assert_eq!(
            sup.pid(),
            None,
            "DaemonIpcSupervisor must clear cached PID on NotRunning"
        );
    }
}
