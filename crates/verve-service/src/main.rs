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

struct RotatingLogFile {
    path: PathBuf,
    file: Option<File>,
    written_bytes: u64,
    max_bytes: u64,
}

impl RotatingLogFile {
    fn open(path: PathBuf, max_bytes: u64) -> io::Result<Self> {
        let file = open_rotating_log_file_with_limit(&path, max_bytes)?;
        let written_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            file: Some(file),
            written_bytes,
            max_bytes,
        })
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        if self.written_bytes > 0
            && self.written_bytes.saturating_add(buf.len() as u64) > self.max_bytes
        {
            self.rotate();
        }
        if let Some(file) = self.file.as_mut() {
            file.write_all(buf)?;
            self.written_bytes = self.written_bytes.saturating_add(buf.len() as u64);
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        Ok(())
    }

    fn rotate(&mut self) {
        // Flush and close the active handle before renaming so Windows permits rotation.
        if let Some(mut file) = self.file.take() {
            let _ = file.flush();
        }
        self.written_bytes = 0;

        if rotate_log_file_path(&self.path).is_err() {
            // Reopen the existing file if rotation was refused or failed.
            if let Ok(file) = open_log_file_handle(&self.path) {
                self.written_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
                self.file = Some(file);
            }
            return;
        }

        if let Ok(file) = open_log_file_handle(&self.path) {
            self.written_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
            self.file = Some(file);
        }
    }
}

#[derive(Clone)]
struct DualLogMakeWriter {
    file: Option<Arc<Mutex<RotatingLogFile>>>,
}

struct DualLogWriter {
    file: Option<Arc<Mutex<RotatingLogFile>>>,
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
        if let Some(file_arc) = &self.file {
            let mut file = file_arc
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = file.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        if let Some(file_arc) = &self.file {
            let mut file = file_arc
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = file.flush();
        }
        Ok(())
    }
}

fn backup_log_path(path: &Path) -> PathBuf {
    let mut backup = path.as_os_str().to_os_string();
    backup.push(".1");
    PathBuf::from(backup)
}

fn rotate_log_file_path(path: &Path) -> io::Result<()> {
    if platform::is_reparse_or_symlink(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to rotate symlink/reparse log '{}'",
                path.display()
            ),
        ));
    }
    let backup = backup_log_path(path);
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
    std::fs::rename(path, &backup)?;
    Ok(())
}

fn open_log_file_handle(path: &Path) -> io::Result<File> {
    if platform::is_reparse_or_symlink(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to write log to symlink/reparse path '{}'",
                path.display()
            ),
        ));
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

#[cfg(all(test, windows))]
pub(crate) fn open_rotating_log_file(path: &Path) -> io::Result<File> {
    open_rotating_log_file_with_limit(path, MAX_LOG_FILE_BYTES)
}

fn open_rotating_log_file_with_limit(path: &Path, max_bytes: u64) -> io::Result<File> {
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
        if meta.len() >= max_bytes {
            match rotate_log_file_path(path) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => return Err(err),
                Err(_) => {}
            }
        }
    }

    open_log_file_handle(path)
}

fn init_logging(
    explicit_log_file: Option<&Path>,
) -> (Option<PathBuf>, Option<Arc<Mutex<RotatingLogFile>>>) {
    let preferred = explicit_log_file
        .map(Path::to_path_buf)
        .unwrap_or_else(platform::default_service_log_path);

    let (opened_file, active_path) =
        match RotatingLogFile::open(preferred.clone(), MAX_LOG_FILE_BYTES) {
            Ok(file) => (Some(Arc::new(Mutex::new(file))), Some(preferred)),
            Err(_) => {
                let fallback = std::env::temp_dir().join("verve-service.log");
                match RotatingLogFile::open(fallback.clone(), MAX_LOG_FILE_BYTES) {
                    Ok(file) => (Some(Arc::new(Mutex::new(file))), Some(fallback)),
                    Err(_) => (None, None),
                }
            }
        };

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(DualLogMakeWriter {
            file: opened_file.clone(),
        })
        .try_init();

    (active_path, opened_file)
}

fn format_panic_record(info: &std::panic::PanicHookInfo<'_>) -> (String, String, String) {
    let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    };
    let location = info
        .location()
        .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
        .unwrap_or_else(|| "<unknown>".to_owned());
    let thread_name = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_owned();
    (thread_name, location, payload)
}

fn install_panic_hook(log_file: Option<Arc<Mutex<RotatingLogFile>>>) {
    std::panic::set_hook(Box::new(move |info| {
        let (thread_name, location, payload) = format_panic_record(info);
        tracing::error!(
            thread = %thread_name,
            location = %location,
            payload = %payload,
            "verve-service panicked"
        );
        let line = format!("PANIC thread={thread_name} location={location} payload={payload}\n");
        let _ = io::stderr().write_all(line.as_bytes());
        let _ = io::stderr().flush();
        if let Some(ref file_arc) = log_file
            && let Ok(mut file) = file_arc.try_lock()
        {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }));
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

    let (log_path, log_file) = init_logging(cmd.log_file());
    install_panic_hook(log_file);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_log_rotation_rolls_over_to_dot_1_when_size_limit_is_exceeded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("verve-service.log");
        let backup_path = backup_log_path(&log_path);

        let rotating = Arc::new(Mutex::new(
            RotatingLogFile::open(log_path.clone(), 64).expect("open rotating log"),
        ));
        let mut writer = DualLogWriter {
            file: Some(Arc::clone(&rotating)),
        };

        let first = b"line-1: 0123456789abcdefghijklmnopqrstuvwxyz\n"; // 45 bytes
        let second = b"line-2: 0123456789abcdefghijklmnopqrstuvwxyz\n"; // +45 = 90 > 64 -> rotates
        let third = b"line-3: short\n"; // 45 + 14 = 59 <= 64 -> stays in active log

        writer.write_all(first).expect("write first");
        writer.flush().expect("flush first");
        assert!(!backup_path.exists());

        writer.write_all(second).expect("write second");
        writer.write_all(third).expect("write third");
        writer.flush().expect("flush after rotation");

        let backup_contents = std::fs::read_to_string(&backup_path).expect("read .1 backup");
        let active_contents = std::fs::read_to_string(&log_path).expect("read active log");
        assert_eq!(backup_contents, String::from_utf8_lossy(first));
        assert_eq!(
            active_contents,
            format!(
                "{}{}",
                String::from_utf8_lossy(second),
                String::from_utf8_lossy(third)
            )
        );

        // Trigger a second rotation to confirm single-generation `.1` replacement works cleanly.
        let fourth = b"line-4: 0123456789abcdefghijklmnopqrstuvwxyz\n";
        writer.write_all(fourth).expect("write fourth");
        writer.flush().expect("flush second rotation");

        let backup2 = std::fs::read_to_string(&backup_path).expect("read replaced .1 backup");
        let active2 = std::fs::read_to_string(&log_path).expect("read new active log");
        assert_eq!(backup2, active_contents);
        assert_eq!(active2, String::from_utf8_lossy(fourth));
    }
}
