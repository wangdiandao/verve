//! Crash records: a panic hook writes `logs/crash-<UTC time>.log` (time, version, panic message,
//! location, and backtrace) and the next start offers a one-time "closed unexpectedly" notice.
//!
//! The newest crash record already offered is remembered in `runtime/crash-notice.ack`, outside
//! `logs/`, so the acknowledgement never becomes the "latest log" picked by diagnostics export.

use std::backtrace::Backtrace;
use std::io::Write as _;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use verve_core::sys::{OsSystemProxyBackend, SystemProxyBackend, SystemProxyManager};

/// File-name prefix of crash records inside the logs directory.
pub const CRASH_FILE_PREFIX: &str = "crash-";

/// File-name suffix of crash records inside the logs directory.
pub const CRASH_FILE_SUFFIX: &str = ".log";

/// Acknowledgement file (inside `runtime/`) holding the newest crash record already offered.
const ACK_FILE: &str = "crash-notice.ack";

/// Upper bound of crash records written per process, so a panic loop cannot fill the disk.
const MAX_RECORDS_PER_RUN: u32 = 5;

static RECORDS_WRITTEN: AtomicU32 = AtomicU32::new(0);

/// Unreported crash records found at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashNotice {
    /// Logs directory holding the crash records.
    pub logs_dir: PathBuf,
    /// Newest unreported crash record.
    pub latest: PathBuf,
    /// Number of unreported crash records.
    pub count: usize,
}

/// Installs a panic hook writing a crash record into `logs_dir` and performing best-effort
/// synchronous OS system-proxy restoration before delegating to the previously installed hook
/// (which prints to stderr).
pub fn install_panic_hook(logs_dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if RECORDS_WRITTEN.fetch_add(1, Ordering::Relaxed) < MAX_RECORDS_PER_RUN {
            record_panic(&logs_dir, info);
        }
        previous(info);
    }));
}

fn should_skip_panic_sysproxy_restore() -> bool {
    if cfg!(test) {
        return true;
    }
    std::env::var("VERVE_DRY_RUN_SYSPROXY")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Performs best-effort synchronous OS system-proxy restoration using `backend` when a takeover
/// marker exists in `<data_dir>/runtime`, catching any nested panic so crash reporting never
/// aborts prematurely.
pub fn restore_sysproxy_on_panic_with_backend<B: SystemProxyBackend>(
    data_dir: &Path,
    backend: B,
) -> bool {
    let runtime_dir = data_dir.join("runtime");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let manager = SystemProxyManager::with_backend(runtime_dir, backend);
        manager.heal_if_crashed()
    }));
    match result {
        Ok(Ok(restored)) => restored,
        Ok(Err(err)) => {
            tracing::error!(error = %err, "panic hook failed to restore OS system proxy");
            false
        }
        Err(_) => {
            tracing::error!("panic hook caught nested panic while restoring OS system proxy");
            false
        }
    }
}

fn restore_sysproxy_on_panic(logs_dir: &Path) {
    if should_skip_panic_sysproxy_restore() {
        return;
    }
    let Some(data_dir) = logs_dir.parent() else {
        return;
    };
    let restored = restore_sysproxy_on_panic_with_backend(data_dir, OsSystemProxyBackend);
    if restored {
        tracing::warn!("panic hook restored OS system proxy from takeover marker");
    }
}

fn record_panic(logs_dir: &Path, info: &PanicHookInfo<'_>) {
    let message = info.payload_as_str().unwrap_or("Box<dyn Any>");
    let location = info
        .location()
        .map(ToString::to_string)
        .unwrap_or_else(|| "<unknown>".to_owned());
    let thread = std::thread::current();
    let thread_name = thread.name().unwrap_or("<unnamed>");
    let backtrace = Backtrace::force_capture();
    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let text = format_crash_record(unix_secs, thread_name, &location, message, &backtrace);
    // Write the record first: the process may abort before the async log writer flushes.
    match write_crash_record(logs_dir, unix_secs, &text) {
        Ok(path) => tracing::error!(
            path = %path.display(),
            "panicked at {location}: {message}"
        ),
        Err(err) => tracing::error!(
            error = %err,
            "panicked at {location}: {message} (crash record could not be written)"
        ),
    }
    // Best-effort synchronous OS system-proxy restoration so an unexpected panic never strands
    // the user offline pointing at a dead local proxy port.
    restore_sysproxy_on_panic(logs_dir);
}

/// Formats the crash record body.
#[must_use]
pub fn format_crash_record(
    unix_secs: u64,
    thread: &str,
    location: &str,
    message: &str,
    backtrace: &dyn std::fmt::Display,
) -> String {
    format!(
        "Verve {version} ({os} {arch})\ntime: {time}\nthread '{thread}' panicked at {location}:\n{message}\n\nbacktrace:\n{backtrace}\n\n",
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        time = format_utc(unix_secs, "-", " ", ":", " UTC"),
    )
}

/// Appends `text` to the crash record for `unix_secs` (panics in the same second share a file).
pub fn write_crash_record(logs_dir: &Path, unix_secs: u64, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(logs_dir)?;
    let path = logs_dir.join(crash_file_name(unix_secs));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(path)
}

/// Returns the crash record file name for `unix_secs` (`crash-YYYYMMDD-HHMMSS.log`, UTC).
#[must_use]
pub fn crash_file_name(unix_secs: u64) -> String {
    format!(
        "{CRASH_FILE_PREFIX}{}{CRASH_FILE_SUFFIX}",
        format_utc(unix_secs, "", "-", "", "")
    )
}

fn is_crash_file_name(name: &str) -> bool {
    name.starts_with(CRASH_FILE_PREFIX) && name.ends_with(CRASH_FILE_SUFFIX)
}

/// Lists crash records in `logs_dir`, newest first (names sort chronologically).
#[must_use]
pub fn crash_records(logs_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return Vec::new();
    };
    let mut records: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_crash_file_name)
        })
        .collect();
    records.sort_unstable_by(|a, b| b.cmp(a));
    records
}

/// Returns crash records newer than the acknowledged one in `data_dir` without writing the
/// acknowledgement file yet.
///
/// Call [`acknowledge_crash_notice`] once the notice is actually presented to the user (or
/// explicitly dismissed) so silent tray startups never swallow crash notices unseen.
#[must_use]
pub fn find_unreported_crash(data_dir: &Path) -> Option<CrashNotice> {
    let logs_dir = data_dir.join("logs");
    let ack_path = data_dir.join("runtime").join(ACK_FILE);
    let acknowledged = std::fs::read_to_string(&ack_path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let unreported: Vec<PathBuf> = crash_records(&logs_dir)
        .into_iter()
        .filter(|path| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            acknowledged.as_deref().is_none_or(|ack| name > ack)
        })
        .collect();
    let latest = unreported.first()?.clone();
    tracing::warn!(
        count = unreported.len(),
        latest = %latest.display(),
        "Verve closed unexpectedly during a previous run"
    );
    Some(CrashNotice {
        logs_dir,
        latest,
        count: unreported.len(),
    })
}

/// Persists `runtime/crash-notice.ack` for `notice` so the same crash records are not offered
/// again on subsequent launches.
pub fn acknowledge_crash_notice(data_dir: &Path, notice: &CrashNotice) -> std::io::Result<()> {
    let Some(latest_name) = notice.latest.file_name().map(|n| n.to_string_lossy()) else {
        return Ok(());
    };
    let ack_path = data_dir.join("runtime").join(ACK_FILE);
    if let Some(parent) = ack_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&ack_path, latest_name.as_bytes())
}

/// Returns crash records newer than the acknowledged one in `data_dir` and acknowledges them, so
/// the notice is offered once per crash.
pub fn take_unreported_crash(data_dir: &Path) -> Option<CrashNotice> {
    let notice = find_unreported_crash(data_dir)?;
    if let Err(err) = acknowledge_crash_notice(data_dir, &notice) {
        tracing::warn!(error = %err, "failed to acknowledge crash record");
    }
    Some(notice)
}

/// Formats a UTC timestamp as `YYYY{d}MM{d}DD{sep}hh{t}mm{t}ss{suffix}`.
fn format_utc(unix_secs: u64, d: &str, sep: &str, t: &str, suffix: &str) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{d}{month:02}{d}{day:02}{sep}{:02}{t}{:02}{t}{:02}{suffix}",
        secs_of_day / 3600,
        (secs_of_day / 60) % 60,
        secs_of_day % 60
    )
}

/// Converts days since 1970-01-01 into a proleptic Gregorian `(year, month, day)`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-03 10:20:30 UTC
    const SAMPLE_SECS: u64 = 1_796_293_230;

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(crash_file_name(0), "crash-19700101-000000.log");
        assert_eq!(crash_file_name(SAMPLE_SECS), "crash-20261203-102030.log");
        assert_eq!(
            format_utc(951_782_400, "-", " ", ":", " UTC"),
            "2000-02-29 00:00:00 UTC"
        );
    }

    #[test]
    fn formats_crash_record_body() {
        let text = format_crash_record(
            SAMPLE_SECS,
            "main",
            "src/main.rs:1:2",
            "boom",
            &"   0: main",
        );
        assert!(text.starts_with(&format!("Verve {} (", env!("CARGO_PKG_VERSION"))));
        assert!(text.contains("time: 2026-12-03 10:20:30 UTC\n"), "{text}");
        assert!(
            text.contains(
                "thread 'main' panicked at src/main.rs:1:2:\nboom\n\nbacktrace:\n   0: main\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn records_append_within_the_same_second() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = write_crash_record(dir.path(), SAMPLE_SECS, "first\n").expect("write");
        let second = write_crash_record(dir.path(), SAMPLE_SECS, "second\n").expect("write");
        assert_eq!(first, second);
        assert_eq!(
            std::fs::read_to_string(&first).expect("read"),
            "first\nsecond\n"
        );
    }

    #[test]
    fn offers_each_crash_once() {
        let data = tempfile::tempdir().expect("tempdir");
        let logs = data.path().join("logs");
        std::fs::create_dir_all(&logs).expect("logs dir");
        for name in [
            "crash-20261201-100000.log",
            "crash-20261202-100000.log",
            "verve.log.2026-12-02",
            "crash-notes.txt",
        ] {
            std::fs::write(logs.join(name), "").expect("write");
        }
        assert_eq!(crash_records(&logs).len(), 2);

        let notice = take_unreported_crash(data.path()).expect("unreported crash");
        assert_eq!(notice.count, 2);
        assert_eq!(notice.latest, logs.join("crash-20261202-100000.log"));
        assert_eq!(notice.logs_dir, logs);
        assert_eq!(take_unreported_crash(data.path()), None);

        std::fs::write(logs.join("crash-20261203-100000.log"), "").expect("write");
        let notice = take_unreported_crash(data.path()).expect("new crash");
        assert_eq!(notice.count, 1);
        assert_eq!(notice.latest, logs.join("crash-20261203-100000.log"));
    }

    #[test]
    fn no_logs_directory_means_no_notice() {
        let data = tempfile::tempdir().expect("tempdir");
        assert_eq!(take_unreported_crash(data.path()), None);
        assert!(!data.path().join("runtime").join(ACK_FILE).exists());
    }

    #[test]
    fn find_unreported_crash_defers_ack_until_acknowledged() {
        let data = tempfile::tempdir().expect("tempdir");
        let logs = data.path().join("logs");
        std::fs::create_dir_all(&logs).expect("logs dir");
        std::fs::write(logs.join("crash-20261205-100000.log"), "panic\n").expect("write");

        // Simulates silent_start launch: reading unreported crashes must NOT write .ack yet.
        let first = find_unreported_crash(data.path()).expect("unreported crash");
        assert!(!data.path().join("runtime").join(ACK_FILE).exists());
        let second = find_unreported_crash(data.path()).expect("still unreported");
        assert_eq!(first, second);

        // Once shown or dismissed, acknowledge writes .ack and suppresses future notices.
        acknowledge_crash_notice(data.path(), &first).expect("acknowledge");
        assert!(data.path().join("runtime").join(ACK_FILE).exists());
        assert_eq!(find_unreported_crash(data.path()), None);
    }

    #[test]
    fn restore_sysproxy_on_panic_heals_live_takeover_marker() {
        use verve_core::sys::{InMemorySystemProxyBackend, SystemProxySnapshot};

        let data = tempfile::tempdir().expect("tempdir");
        let runtime_dir = data.path().join("runtime");
        let original = SystemProxySnapshot {
            enable: false,
            host: String::new(),
            port: 0,
            bypass: String::new(),
        };
        let backend = InMemorySystemProxyBackend::new(original.clone());
        let mgr = SystemProxyManager::with_backend(&runtime_dir, backend.clone());
        mgr.enable("127.0.0.1", 7897, &["localhost".into()])
            .expect("enable takeover");
        assert!(backend.snapshot().enable);

        let restored = restore_sysproxy_on_panic_with_backend(data.path(), backend.clone());
        assert!(restored);
        assert_eq!(backend.snapshot(), original);
        assert!(!mgr.marker_path().exists());
    }
}
