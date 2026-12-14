use std::io::Write;
use std::path::Path;
#[cfg(windows)]
use std::time::Duration;

use crate::ConfigError;

#[cfg(windows)]
const WINDOWS_RETRY_BACKOFF_MS: [u64; 5] = [10, 20, 40, 80, 160];

#[cfg(windows)]
fn is_retryable_windows_io_error(err: &std::io::Error) -> bool {
    // ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33)
    matches!(err.raw_os_error(), Some(5 | 32 | 33))
        || err.kind() == std::io::ErrorKind::PermissionDenied
}

/// Best-effort parent directory fsync on Unix so atomic renames survive power loss.
#[cfg(unix)]
fn fsync_parent_dir(path: &Path) {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

/// Renames `from` to `to`, retrying transient Windows sharing/access violations caused by
/// antivirus or file indexers, and syncing the parent directory on Unix.
pub(crate) fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let mut last_err = None;
        for (attempt, delay_ms) in std::iter::once(0u64)
            .chain(WINDOWS_RETRY_BACKOFF_MS)
            .enumerate()
        {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            match std::fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(err) if is_retryable_windows_io_error(&err) => {
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_err.expect("at least one rename attempt"))
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to)?;
        fsync_parent_dir(to);
        Ok(())
    }
}

/// Persists `temp` to `path`, retrying transient Windows sharing/access violations and
/// syncing the parent directory on Unix.
pub(crate) fn persist_temp_with_retry(
    temp: tempfile::NamedTempFile,
    path: &Path,
) -> Result<(), ConfigError> {
    #[cfg(windows)]
    {
        let mut temp = temp;
        let mut last_err = None;
        for (attempt, delay_ms) in std::iter::once(0u64)
            .chain(WINDOWS_RETRY_BACKOFF_MS)
            .enumerate()
        {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            match temp.persist(path) {
                Ok(_) => return Ok(()),
                Err(err) if is_retryable_windows_io_error(&err.error) => {
                    temp = err.file;
                    last_err = Some(err.error);
                }
                Err(err) => {
                    return Err(ConfigError::Persist {
                        path: path.to_path_buf(),
                        source: err.error,
                    });
                }
            }
        }
        Err(ConfigError::Persist {
            path: path.to_path_buf(),
            source: last_err.expect("at least one persist attempt"),
        })
    }
    #[cfg(not(windows))]
    {
        temp.persist(path).map_err(|err| ConfigError::Persist {
            path: path.to_path_buf(),
            source: err.error,
        })?;
        fsync_parent_dir(path);
        Ok(())
    }
}

/// Atomically writes `bytes` to `path` using a same-directory temporary file,
/// `sync_all`, and atomic rename replacement (with Windows sharing-violation retries
/// and Unix parent-directory fsync).
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;

    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    persist_temp_with_retry(temp, path)
}

/// Atomically writes UTF-8 `content` to `path`.
pub fn atomic_write_str(path: &Path, content: &str) -> Result<(), ConfigError> {
    atomic_write_bytes(path, content.as_bytes())
}
