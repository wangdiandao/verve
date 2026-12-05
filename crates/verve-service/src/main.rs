//! Minimal privileged IPC supervisor daemon for Verve.

mod allowlist;
mod ipc;
mod os_service;
mod path_guard;
mod platform;
mod supervisor;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

/// Maximum log file size before single-generation rotation (`verve-service.log.1`).
const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Clone)]
struct DualLogMakeWriter {
    file: Option<Arc<Mutex<File>>>,
}

struct DualLogWriter {
    file: Option<Arc<Mutex<File>>>,
}

impl<'a> MakeWriter<'a> for DualLogMakeWriter {
    type Writer = DualLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        DualLogWriter {
            file: self.file.clone(),
        }
    }
}

impl Write for DualLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = io::stderr().write_all(buf);
        if let Some(file_arc) = &self.file
            && let Ok(mut file) = file_arc.lock()
        {
            let _ = file.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        if let Some(file_arc) = &self.file
            && let Ok(mut file) = file_arc.lock()
        {
            let _ = file.flush();
        }
        Ok(())
    }
}

pub(crate) fn open_rotating_log_file(path: &Path) -> io::Result<File> {
    if platform::is_reparse_or_symlink(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to write log to symlink/reparse path '{}'",
                path.display()
            ),
        ));
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        if platform::is_reparse_or_symlink(parent) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to create log inside symlink/reparse directory '{}'",
                    parent.display()
                ),
            ));
        }
        #[cfg(windows)]
        {
            if platform::is_under_program_data_verve(parent) {
                platform::ensure_protected_dir(parent)?;
            } else {
                std::fs::create_dir_all(parent)?;
            }
        }
        #[cfg(not(windows))]
        {
            std::fs::create_dir_all(parent)?;
        }
    }

    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || platform::is_reparse_or_symlink(path) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to rotate symlink/reparse log '{}'",
                    path.display()
                ),
            ));
        }
        if meta.len() >= MAX_LOG_FILE_BYTES {
            let backup = PathBuf::from(format!("{}.1", path.display()));
            if platform::is_reparse_or_symlink(&backup) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing to overwrite symlink/reparse backup log '{}'",
                        backup.display()
                    ),
                ));
            }
            let _ = std::fs::remove_file(&backup);
            let _ = std::fs::rename(path, &backup);
        }
    }

    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;

    // Post-open verification on Windows (no O_NOFOLLOW equivalent) to close TOCTOU window.
    if platform::is_reparse_or_symlink(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "log path '{}' became a symlink/reparse point",
                path.display()
            ),
        ));
    }
    Ok(file)
}

fn init_logging(explicit_log_file: Option<&Path>) -> Option<PathBuf> {
    let preferred = explicit_log_file
        .map(Path::to_path_buf)
        .unwrap_or_else(platform::default_service_log_path);

    let (opened_file, active_path) = match open_rotating_log_file(&preferred) {
        Ok(file) => (Some(Arc::new(Mutex::new(file))), Some(preferred)),
        Err(_) => {
            let fallback = std::env::temp_dir().join("verve-service.log");
            match open_rotating_log_file(&fallback) {
                Ok(file) => (Some(Arc::new(Mutex::new(file))), Some(fallback)),
                Err(_) => (None, None),
            }
        }
    };

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(DualLogMakeWriter { file: opened_file })
        .try_init();

    active_path
}

fn main() {
    let cmd = match os_service::parse_args(std::env::args_os()) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("error: {err}");
            os_service::print_usage();
            std::process::exit(2);
        }
    };

    if matches!(cmd, os_service::ServiceCommand::Help) {
        os_service::print_usage();
        return;
    }

    let log_path = init_logging(cmd.log_file());
    if let Some(path) = &log_path {
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            log_file = %path.display(),
            "verve-service starting"
        );
    }

    if let Err(err) = os_service::execute_command(cmd) {
        tracing::error!(error = %err, "verve-service failed");
        eprintln!("verve-service failed: {err}");
        std::process::exit(1);
    }
}
