//! CLI argument parsing, OS service installation/uninstallation, and Windows service entrypoint.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use thiserror::Error;
use tokio::sync::Mutex;

use crate::allowlist::SecurityPolicy;
use crate::ipc::{IpcError, ShutdownSignal, run_ipc_server};
use crate::supervisor::ServiceSupervisor;

#[cfg(not(windows))]
use std::str::FromStr;

#[cfg(not(windows))]
use service_manager::{
    RestartPolicy, ServiceInstallCtx, ServiceLabel, ServiceManager, ServiceStartCtx,
    ServiceStopCtx, ServiceUninstallCtx,
};

/// Canonical launchd/systemd service label on Unix platforms.
#[cfg(not(windows))]
const SERVICE_LABEL: &str = "io.verve.verve-service";

/// Errors returned by `verve-service` CLI and OS service setup.
#[derive(Debug, Error)]
pub enum CliError {
    /// Invalid or missing CLI argument.
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    /// Service manager registration error.
    #[error("service manager error: {0}")]
    ServiceManager(#[from] std::io::Error),
    /// IPC server runtime error.
    #[error("IPC server error: {0}")]
    Ipc(#[from] IpcError),
    /// Windows SCM dispatch or installation error.
    #[cfg(windows)]
    #[error("Windows service error: {0}")]
    WindowsService(#[from] windows_service::Error),
}

/// Parsed CLI command for `verve-service`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceCommand {
    /// Print CLI usage and exit.
    Help,
    /// Run the foreground/daemon IPC supervisor loop.
    Daemon {
        /// Local Named Pipe or Unix Domain Socket endpoint.
        ipc_endpoint: String,
        /// Trusted directories allowed to host kernel binaries.
        trusted_dirs: Vec<PathBuf>,
        /// Optional SHA-256 hex allowlist.
        allowed_sha256_hex: Vec<String>,
        /// Optional override for the service-private runtime staging directory.
        runtime_dir: Option<PathBuf>,
        /// Owner account (Windows SID / Unix uid) allowed to use the service besides admins.
        owner: Option<String>,
        /// Optional persistent diagnostic log file path.
        log_file: Option<PathBuf>,
    },
    /// Install or idempotently upgrade `verve-service` in the native OS service manager.
    Install {
        /// Optional IPC endpoint passed to the installed service.
        ipc_endpoint: Option<String>,
        /// Trusted directories passed to the installed service.
        trusted_dirs: Vec<PathBuf>,
        /// Optional SHA-256 hex allowlist passed to the installed service.
        allowed_sha256_hex: Vec<String>,
        /// Optional override for the service-private runtime staging directory.
        runtime_dir: Option<PathBuf>,
        /// Owner account (Windows SID / Unix uid) allowed to use the service besides admins.
        owner: Option<String>,
        /// Optional persistent diagnostic log file path.
        log_file: Option<PathBuf>,
    },
    /// Uninstall `verve-service` from the native OS service manager.
    Uninstall {
        /// Optional persistent diagnostic log file path.
        log_file: Option<PathBuf>,
    },
    /// Run under the Windows Service Control Manager (SCM).
    #[cfg(windows)]
    WindowsService {
        /// Local Named Pipe endpoint.
        ipc_endpoint: String,
        /// Trusted directories allowed to host kernel binaries.
        trusted_dirs: Vec<PathBuf>,
        /// Optional SHA-256 hex allowlist.
        allowed_sha256_hex: Vec<String>,
        /// Optional override for the service-private runtime staging directory.
        runtime_dir: Option<PathBuf>,
        /// Owner account (Windows SID / Unix uid) allowed to use the service besides admins.
        owner: Option<String>,
        /// Optional persistent diagnostic log file path.
        log_file: Option<PathBuf>,
    },
}

impl ServiceCommand {
    /// Returns the explicit `--log-file` path passed on the command line, if any.
    pub fn log_file(&self) -> Option<&Path> {
        match self {
            Self::Help => None,
            Self::Daemon { log_file, .. }
            | Self::Install { log_file, .. }
            | Self::Uninstall { log_file } => log_file.as_deref(),
            #[cfg(windows)]
            Self::WindowsService { log_file, .. } => log_file.as_deref(),
        }
    }
}

/// Parses CLI arguments into a [`ServiceCommand`].
pub fn parse_args<I>(args: I) -> Result<ServiceCommand, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut iter = args.into_iter().skip(1);
    let mut mode: Option<&'static str> = None;
    let mut ipc_endpoint: Option<String> = None;
    let mut trusted_dirs: Vec<PathBuf> = Vec::new();
    let mut allowed_sha256_hex: Vec<String> = Vec::new();
    let mut runtime_dir: Option<PathBuf> = None;
    let mut owner: Option<String> = None;
    let mut log_file: Option<PathBuf> = None;

    while let Some(arg) = iter.next() {
        let s = arg.to_string_lossy();
        match s.as_ref() {
            "-h" | "--help" => return Ok(ServiceCommand::Help),
            "--daemon" => set_mode(&mut mode, "daemon")?,
            "--install" => set_mode(&mut mode, "install")?,
            "--uninstall" => set_mode(&mut mode, "uninstall")?,
            "--windows-service" => set_mode(&mut mode, "windows-service")?,
            "--ipc-endpoint" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::InvalidArgs("--ipc-endpoint requires a value".into())
                })?;
                ipc_endpoint = Some(val.to_string_lossy().into_owned());
            }
            "--trusted-dir" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::InvalidArgs("--trusted-dir requires a value".into())
                })?;
                trusted_dirs.push(PathBuf::from(val));
            }
            "--allow-sha256" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::InvalidArgs("--allow-sha256 requires a value".into())
                })?;
                allowed_sha256_hex.push(val.to_string_lossy().into_owned());
            }
            "--runtime-dir" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::InvalidArgs("--runtime-dir requires a value".into())
                })?;
                runtime_dir = Some(PathBuf::from(val));
            }
            "--owner" => {
                let val = iter
                    .next()
                    .ok_or_else(|| CliError::InvalidArgs("--owner requires a value".into()))?;
                owner = Some(validate_owner(&val.to_string_lossy())?);
            }
            "--log-file" => {
                let val = iter
                    .next()
                    .ok_or_else(|| CliError::InvalidArgs("--log-file requires a value".into()))?;
                log_file = Some(PathBuf::from(val));
            }
            other => {
                return Err(CliError::InvalidArgs(format!(
                    "unrecognized argument '{other}'"
                )));
            }
        }
    }

    match mode {
        Some("daemon") => {
            let endpoint = ipc_endpoint.unwrap_or_else(default_service_endpoint);
            Ok(ServiceCommand::Daemon {
                ipc_endpoint: endpoint,
                trusted_dirs,
                allowed_sha256_hex,
                runtime_dir,
                owner,
                log_file,
            })
        }
        Some("install") => Ok(ServiceCommand::Install {
            ipc_endpoint,
            trusted_dirs,
            allowed_sha256_hex,
            runtime_dir,
            owner,
            log_file,
        }),
        Some("uninstall") => Ok(ServiceCommand::Uninstall { log_file }),
        #[cfg(windows)]
        Some("windows-service") => Ok(ServiceCommand::WindowsService {
            ipc_endpoint: ipc_endpoint.unwrap_or_else(default_service_endpoint),
            trusted_dirs,
            allowed_sha256_hex,
            runtime_dir,
            owner,
            log_file,
        }),
        #[cfg(not(windows))]
        Some("windows-service") => Err(CliError::InvalidArgs(
            "--windows-service is only supported on Windows".into(),
        )),
        Some(other) => Err(CliError::InvalidArgs(format!("unknown mode '{other}'"))),
        None => Err(CliError::InvalidArgs(
            "expected one of --daemon, --install, --uninstall, or --windows-service".into(),
        )),
    }
}

/// Validates an `--owner` value: a string SID on Windows, a numeric uid on Unix.
fn validate_owner(raw: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    #[cfg(windows)]
    let valid = crate::platform::is_valid_sid_string(trimmed);
    #[cfg(not(windows))]
    let valid = trimmed.parse::<u32>().is_ok();
    if valid {
        Ok(trimmed.to_owned())
    } else {
        Err(CliError::InvalidArgs(format!(
            "invalid --owner value '{trimmed}' (expected a Windows SID or Unix uid)"
        )))
    }
}

fn set_mode(slot: &mut Option<&'static str>, next: &'static str) -> Result<(), CliError> {
    if let Some(prev) = *slot {
        return Err(CliError::InvalidArgs(format!(
            "conflicting mode flags '--{prev}' and '--{next}'"
        )));
    }
    *slot = Some(next);
    Ok(())
}

/// Returns the default platform IPC endpoint for `verve-service`.
pub fn default_service_endpoint() -> String {
    verve_protocol::default_service_endpoint()
}

/// Prints CLI usage instructions.
pub fn print_usage() {
    println!(
        "verve-service - minimal privileged kernel supervisor\n\n\
         USAGE:\n  \
           verve-service --daemon [--ipc-endpoint <PIPE_OR_SOCK>] [--trusted-dir <DIR> ...] [--allow-sha256 <HEX> ...] [--runtime-dir <DIR>] [--owner <SID_OR_UID>] [--log-file <PATH>]\n  \
           verve-service --install [--ipc-endpoint <PIPE_OR_SOCK>] [--trusted-dir <DIR> ...] [--allow-sha256 <HEX> ...] [--runtime-dir <DIR>] [--owner <SID_OR_UID>] [--log-file <PATH>]\n  \
           verve-service --uninstall [--log-file <PATH>]\n  \
           verve-service --windows-service [--ipc-endpoint <PIPE>] [--trusted-dir <DIR> ...] [--allow-sha256 <HEX> ...] [--runtime-dir <DIR>] [--owner <SID>] [--log-file <PATH>]"
    );
}

/// Executes the parsed [`ServiceCommand`].
pub fn execute_command(cmd: ServiceCommand) -> Result<(), CliError> {
    match cmd {
        ServiceCommand::Help => {
            print_usage();
            Ok(())
        }
        ServiceCommand::Daemon {
            ipc_endpoint,
            trusted_dirs,
            allowed_sha256_hex,
            runtime_dir,
            owner,
            log_file: _,
        } => run_foreground_daemon(
            &ipc_endpoint,
            SecurityPolicy {
                trusted_dirs,
                allowed_sha256_hex,
                owner,
            },
            runtime_dir,
        ),
        ServiceCommand::Install {
            ipc_endpoint,
            trusted_dirs,
            allowed_sha256_hex,
            runtime_dir,
            owner,
            log_file: _,
        } => install_service(
            ipc_endpoint,
            trusted_dirs,
            allowed_sha256_hex,
            runtime_dir,
            owner,
        ),
        ServiceCommand::Uninstall { log_file: _ } => uninstall_service(),
        #[cfg(windows)]
        ServiceCommand::WindowsService {
            ipc_endpoint,
            trusted_dirs,
            allowed_sha256_hex,
            runtime_dir,
            owner,
            log_file: _,
        } => crate::platform::run_windows_service(
            ipc_endpoint,
            SecurityPolicy {
                trusted_dirs,
                allowed_sha256_hex,
                owner,
            },
            runtime_dir,
        ),
    }
}

fn run_foreground_daemon(
    endpoint: &str,
    policy: SecurityPolicy,
    runtime_dir: Option<PathBuf>,
) -> Result<(), CliError> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    rt.block_on(async move {
        let mut sup = ServiceSupervisor::with_runtime_dir(policy, runtime_dir);
        tracing::info!(
            endpoint,
            runtime_dir = %sup.runtime_dir().display(),
            "starting foreground verve-service IPC daemon"
        );
        sup.cleanup_orphaned_kernel();
        let supervisor = Arc::new(Mutex::new(sup));
        let shutdown = ShutdownSignal::new();

        let signal_shutdown = shutdown.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                tracing::info!("received shutdown signal, stopping verve-service");
                signal_shutdown.trigger();
            }
        });

        let result = run_ipc_server(endpoint, Arc::clone(&supervisor), shutdown).await;
        supervisor.lock().await.shutdown().await;
        result
    })?;

    Ok(())
}

#[cfg(windows)]
fn install_service(
    ipc_endpoint: Option<String>,
    trusted_dirs: Vec<PathBuf>,
    allowed_sha256_hex: Vec<String>,
    runtime_dir: Option<PathBuf>,
    owner: Option<String>,
) -> Result<(), CliError> {
    crate::platform::install_windows_service(
        ipc_endpoint,
        trusted_dirs,
        allowed_sha256_hex,
        runtime_dir,
        owner,
    )
}

#[cfg(not(windows))]
fn install_service(
    ipc_endpoint: Option<String>,
    trusted_dirs: Vec<PathBuf>,
    allowed_sha256_hex: Vec<String>,
    runtime_dir: Option<PathBuf>,
    owner: Option<String>,
) -> Result<(), CliError> {
    let manager = <dyn ServiceManager>::native()?;
    let label = ServiceLabel::from_str(SERVICE_LABEL)?;
    let program = std::env::current_exe()?;

    // Stop any running previous installation for idempotent upgrades.
    let _ = manager.stop(ServiceStopCtx {
        label: label.clone(),
    });

    // Intentionally do NOT forward `--log-file` from the installer invocation into the
    // installed systemd/launchd daemon so it uses its root-owned default log path.
    let mut args: Vec<OsString> = vec![OsString::from("--daemon")];
    if let Some(endpoint) = ipc_endpoint {
        args.push(OsString::from("--ipc-endpoint"));
        args.push(OsString::from(endpoint));
    }
    for dir in trusted_dirs {
        args.push(OsString::from("--trusted-dir"));
        args.push(dir.into_os_string());
    }
    for hex in allowed_sha256_hex {
        args.push(OsString::from("--allow-sha256"));
        args.push(OsString::from(hex));
    }
    if let Some(dir) = runtime_dir {
        args.push(OsString::from("--runtime-dir"));
        args.push(dir.into_os_string());
    }
    if let Some(uid) = owner {
        args.push(OsString::from("--owner"));
        args.push(OsString::from(uid));
    }

    manager.install(ServiceInstallCtx {
        label: label.clone(),
        program,
        args,
        contents: None,
        username: None,
        working_directory: None,
        environment: None,
        autostart: true,
        restart_policy: RestartPolicy::default(),
    })?;
    manager.start(ServiceStartCtx { label })?;

    Ok(())
}

#[cfg(windows)]
fn uninstall_service() -> Result<(), CliError> {
    crate::platform::uninstall_windows_service()
}

#[cfg(not(windows))]
fn uninstall_service() -> Result<(), CliError> {
    let manager = <dyn ServiceManager>::native()?;
    let label = ServiceLabel::from_str(SERVICE_LABEL)?;
    if let Err(err) = manager.stop(ServiceStopCtx {
        label: label.clone(),
    }) {
        tracing::debug!(error = %err, "ignoring pre-uninstall service stop error (service may already be stopped)");
    }
    manager.uninstall(ServiceUninstallCtx { label })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_daemon_install_uninstall_flags_and_rejects_conflicting_modes() {
        #[cfg(windows)]
        const OWNER: &str = "S-1-5-21-1000-2000-3000-1001";
        #[cfg(not(windows))]
        const OWNER: &str = "1000";

        let args = [
            "verve-service",
            "--daemon",
            "--ipc-endpoint",
            "/tmp/verve.sock",
            "--trusted-dir",
            "/usr/local/bin",
            "--trusted-dir",
            "/opt/verve",
            "--allow-sha256",
            "abcd1234",
            "--runtime-dir",
            "/var/lib/verve/runtime",
            "--owner",
            OWNER,
            "--log-file",
            "/var/log/verve-service.log",
        ]
        .into_iter()
        .map(OsString::from);

        let cmd = parse_args(args).unwrap();
        assert_eq!(
            cmd,
            ServiceCommand::Daemon {
                ipc_endpoint: "/tmp/verve.sock".into(),
                trusted_dirs: vec![PathBuf::from("/usr/local/bin"), PathBuf::from("/opt/verve")],
                allowed_sha256_hex: vec!["abcd1234".into()],
                runtime_dir: Some(PathBuf::from("/var/lib/verve/runtime")),
                owner: Some(OWNER.into()),
                log_file: Some(PathBuf::from("/var/log/verve-service.log")),
            }
        );
        assert_eq!(
            cmd.log_file(),
            Some(Path::new("/var/log/verve-service.log"))
        );

        let uninstall = parse_args(
            [
                "verve-service",
                "--uninstall",
                "--log-file",
                "C:\\ProgramData\\Verve\\logs\\uninstall.log",
            ]
            .into_iter()
            .map(OsString::from),
        )
        .unwrap();
        assert_eq!(
            uninstall,
            ServiceCommand::Uninstall {
                log_file: Some(PathBuf::from(r"C:\ProgramData\Verve\logs\uninstall.log")),
            }
        );

        let conflict = ["verve-service", "--install", "--uninstall"]
            .into_iter()
            .map(OsString::from);
        assert!(parse_args(conflict).is_err());

        for bad_owner in ["", "Everyone", "S-1-", "S-1-5-21-abc", "1000; rm -rf /"] {
            let args = ["verve-service", "--install", "--owner", bad_owner]
                .into_iter()
                .map(OsString::from);
            assert!(
                parse_args(args).is_err(),
                "owner '{bad_owner}' must be rejected"
            );
        }
    }
}
