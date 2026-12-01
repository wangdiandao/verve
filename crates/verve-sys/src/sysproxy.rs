//! System proxy takeover, OS-aware default bypass presets, atomic snapshot persistence,
//! and resilient crash self-healing.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::SysError;

/// File name of the atomic takeover marker stored inside the runtime directory.
const TAKEOVER_MARKER_FILE: &str = "sysproxy_takeover.json";

/// Returns the battle-tested default OS system proxy bypass list for the current platform.
///
/// - **Windows**: WinINET wildcard list (`localhost`, `127.*`, `10.*`, `172.16.*`–`172.31.*`,
///   `192.168.*`, `::1`, `<local>`).
/// - **macOS**: CIDR + local domain list (`127.0.0.1`, `192.168.0.0/16`, `10.0.0.0/8`,
///   `172.16.0.0/12`, `100.64.0.0/10`, `localhost`, `*.local`, `::1`, `<local>`).
/// - **Linux**: CIDR + local domain list (`localhost`, `127.0.0.1`, `10.0.0.0/8`,
///   `172.16.0.0/12`, `192.168.0.0/16`, `::1`, `*.local`).
pub fn default_sysproxy_bypass() -> Vec<String> {
    crate::platform::default_sysproxy_bypass()
}

/// Builds the effective system proxy bypass list by optionally merging
/// [`default_sysproxy_bypass`] with `custom` entries while trimming whitespace and deduplicating
/// case-insensitively in order.
pub fn effective_sysproxy_bypass(custom: &[String], use_default_bypass: bool) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    if use_default_bypass {
        for entry in default_sysproxy_bypass() {
            let trimmed = entry.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
                out.push(trimmed.to_owned());
            }
        }
    }

    for entry in custom {
        let trimmed = entry.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_owned());
        }
    }

    out
}

/// Serializable snapshot of host OS proxy configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemProxySnapshot {
    /// Whether the OS system proxy is enabled.
    pub enable: bool,
    /// Proxy hostname or IP address.
    pub host: String,
    /// Proxy listening port.
    pub port: u16,
    /// Comma- or semicolon-separated proxy bypass list.
    pub bypass: String,
}

/// Persisted crash-recovery marker written before applying proxy takeover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverMarker {
    /// Original host proxy configuration captured before takeover.
    pub original: SystemProxySnapshot,
    /// Proxy host applied during takeover.
    pub takeover_host: String,
    /// Proxy port applied during takeover.
    pub takeover_port: u16,
}

/// Platform abstraction for reading and applying OS system proxy settings.
pub trait SystemProxyBackend: Send + Sync {
    /// Reads the current host OS proxy configuration.
    fn get_current(&self) -> Result<SystemProxySnapshot, SysError>;

    /// Applies `snapshot` to the host OS proxy configuration.
    fn apply(&self, snapshot: &SystemProxySnapshot) -> Result<(), SysError>;
}

/// Production [`SystemProxyBackend`] backed by the `sysproxy` crate.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsSystemProxyBackend;

impl SystemProxyBackend for OsSystemProxyBackend {
    fn get_current(&self) -> Result<SystemProxySnapshot, SysError> {
        let current = sysproxy::Sysproxy::get_system_proxy()
            .map_err(|err| SysError::Proxy(err.to_string()))?;
        Ok(SystemProxySnapshot {
            enable: current.enable,
            host: current.host,
            port: current.port,
            bypass: current.bypass,
        })
    }

    fn apply(&self, snapshot: &SystemProxySnapshot) -> Result<(), SysError> {
        let target = sysproxy::Sysproxy {
            enable: snapshot.enable,
            host: snapshot.host.clone(),
            port: snapshot.port,
            bypass: snapshot.bypass.clone(),
        };
        target
            .set_system_proxy()
            .map_err(|err| SysError::Proxy(err.to_string()))
    }
}

/// In-memory [`SystemProxyBackend`] for deterministic unit and integration testing.
///
/// Using this backend guarantees tests never mutate the developer or CI runner's host OS proxy.
#[derive(Debug, Clone, Default)]
pub struct InMemorySystemProxyBackend {
    state: Arc<Mutex<SystemProxySnapshot>>,
}

impl InMemorySystemProxyBackend {
    /// Creates an in-memory backend seeded with `initial` proxy state.
    pub fn new(initial: SystemProxySnapshot) -> Self {
        Self {
            state: Arc::new(Mutex::new(initial)),
        }
    }

    /// Returns a cloned copy of the current in-memory proxy snapshot.
    pub fn snapshot(&self) -> SystemProxySnapshot {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl SystemProxyBackend for InMemorySystemProxyBackend {
    fn get_current(&self) -> Result<SystemProxySnapshot, SysError> {
        Ok(self.snapshot())
    }

    fn apply(&self, snapshot: &SystemProxySnapshot) -> Result<(), SysError> {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) = snapshot.clone();
        Ok(())
    }
}

/// Manages system proxy takeover and crash self-healing via an atomic disk marker.
#[derive(Debug, Clone)]
pub struct SystemProxyManager<B: SystemProxyBackend = OsSystemProxyBackend> {
    backend: B,
    marker_path: PathBuf,
}

impl<B: SystemProxyBackend + Default> SystemProxyManager<B> {
    /// Creates a manager using `B::default()` and storing its marker in `runtime_dir`.
    pub fn new(runtime_dir: impl AsRef<Path>) -> Self {
        Self::with_backend(runtime_dir, B::default())
    }
}

impl<B: SystemProxyBackend> SystemProxyManager<B> {
    /// Creates a manager backed by `backend` and storing its marker in `runtime_dir`.
    pub fn with_backend(runtime_dir: impl AsRef<Path>, backend: B) -> Self {
        Self {
            backend,
            marker_path: runtime_dir.as_ref().join(TAKEOVER_MARKER_FILE),
        }
    }

    /// Returns the path to the crash-recovery takeover marker file.
    pub fn marker_path(&self) -> &Path {
        &self.marker_path
    }

    /// Returns a reference to the underlying proxy backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Enables system proxy takeover for `host:port` with `bypass` entries.
    ///
    /// Reads the current system proxy and atomically writes the takeover marker file
    /// *before* applying the new proxy configuration. If `backend.apply()` fails, any newly
    /// created marker is cleaned up (or the previous marker is restored) so no stale marker
    /// remains on disk. Corrupted marker JSON is recovered gracefully instead of permanently
    /// blocking future enable/disable operations.
    pub fn enable(&self, host: &str, port: u16, bypass: &[String]) -> Result<(), SysError> {
        let previous_marker = self.read_marker_lenient()?;
        let marker = match previous_marker.as_ref() {
            Some(existing) => TakeoverMarker {
                original: existing.original.clone(),
                takeover_host: host.to_owned(),
                takeover_port: port,
            },
            None => TakeoverMarker {
                original: self.backend.get_current()?,
                takeover_host: host.to_owned(),
                takeover_port: port,
            },
        };

        self.write_marker_atomic(&marker)?;

        let bypass_joined = join_bypass_list(bypass);
        let desired = SystemProxySnapshot {
            enable: true,
            host: host.to_owned(),
            port,
            bypass: bypass_joined,
        };
        if let Err(err) = self.backend.apply(&desired) {
            match previous_marker.as_ref() {
                Some(prev) => {
                    let _ = self.write_marker_atomic(prev);
                }
                None => {
                    let _ = remove_file_if_exists(&self.marker_path);
                }
            }
            return Err(err);
        }
        Ok(())
    }

    /// Restores the pre-takeover system proxy snapshot and removes the marker file.
    ///
    /// If the crash marker JSON on disk is corrupted, removes the corrupted marker and
    /// succeeds cleanly instead of permanently bricking system proxy control.
    pub fn disable(&self) -> Result<(), SysError> {
        let Some(marker) = self.read_marker_lenient()? else {
            return Ok(());
        };

        self.backend.apply(&marker.original)?;
        remove_file_if_exists(&self.marker_path)?;
        Ok(())
    }

    /// Checks for a stale takeover marker left by an unclean exit and restores the original proxy.
    ///
    /// Returns `Ok(true)` if a stale or corrupted marker was found and cleaned up, or `Ok(false)` otherwise.
    pub fn heal_if_crashed(&self) -> Result<bool, SysError> {
        if !self.marker_path.exists() {
            return Ok(false);
        }

        let Some(marker) = self.read_marker_lenient()? else {
            return Ok(true);
        };

        let current = self.backend.get_current()?;
        if current.enable
            && current.host == marker.takeover_host
            && current.port == marker.takeover_port
        {
            self.backend.apply(&marker.original)?;
        }

        remove_file_if_exists(&self.marker_path)?;
        Ok(true)
    }

    /// Reads the takeover marker if present; if JSON is corrupted, logs a warning, removes the
    /// corrupted file, and returns `Ok(None)` so callers recover cleanly.
    fn read_marker_lenient(&self) -> Result<Option<TakeoverMarker>, SysError> {
        let raw = match std::fs::read(&self.marker_path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(SysError::Io(err)),
        };

        match serde_json::from_slice::<TakeoverMarker>(&raw) {
            Ok(marker) => Ok(Some(marker)),
            Err(err) => {
                tracing::warn!(
                    path = %self.marker_path.display(),
                    error = %err,
                    "corrupted sysproxy crash marker detected; removing stale marker to recover"
                );
                remove_file_if_exists(&self.marker_path)?;
                Ok(None)
            }
        }
    }

    fn write_marker_atomic(&self, marker: &TakeoverMarker) -> Result<(), SysError> {
        let parent = self
            .marker_path
            .parent()
            .ok_or_else(|| std::io::Error::other("takeover marker path has no parent"))?;
        std::fs::create_dir_all(parent)?;

        let json = serde_json::to_vec_pretty(marker)?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(&json)?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.marker_path).map_err(|err| err.error)?;
        Ok(())
    }
}

fn join_bypass_list(bypass: &[String]) -> String {
    bypass
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>()
        .join(crate::platform::SYSPROXY_BYPASS_SEPARATOR)
}

fn remove_file_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    struct FailingApplyBackend {
        current: SystemProxySnapshot,
    }

    impl SystemProxyBackend for FailingApplyBackend {
        fn get_current(&self) -> Result<SystemProxySnapshot, SysError> {
            Ok(self.current.clone())
        }

        fn apply(&self, _snapshot: &SystemProxySnapshot) -> Result<(), SysError> {
            Err(SysError::Proxy("simulated OS apply failure".into()))
        }
    }

    #[test]
    fn default_bypass_presets_and_merge_dedup() {
        let defaults = default_sysproxy_bypass();
        assert!(defaults.iter().any(|e| e == "localhost"));
        assert!(defaults.iter().any(|e| e == "::1"));
        #[cfg(windows)]
        {
            assert!(defaults.iter().any(|e| e == "<local>"));
            assert!(defaults.iter().any(|e| e == "192.168.*"));
            assert!(defaults.iter().any(|e| e == "172.16.*"));
            assert!(defaults.iter().any(|e| e == "172.31.*"));
        }

        let merged = effective_sysproxy_bypass(
            &[
                " LOCALHOST ".into(),
                "corp.internal".into(),
                "".into(),
                "CORP.INTERNAL".into(),
            ],
            true,
        );
        assert_eq!(
            merged
                .iter()
                .filter(|e| e.eq_ignore_ascii_case("localhost"))
                .count(),
            1
        );
        assert_eq!(
            merged
                .iter()
                .filter(|e| e.eq_ignore_ascii_case("corp.internal"))
                .count(),
            1
        );

        let custom_only = effective_sysproxy_bypass(&["custom.lan".into()], false);
        assert_eq!(custom_only, vec!["custom.lan"]);
    }

    #[test]
    fn enable_cleans_up_marker_when_backend_apply_fails() {
        let tmp = TempDir::new().unwrap();
        let backend = FailingApplyBackend {
            current: SystemProxySnapshot::default(),
        };
        let manager = SystemProxyManager::with_backend(tmp.path(), backend);

        let err = manager
            .enable("127.0.0.1", 7897, &["localhost".into()])
            .expect_err("failing apply must propagate error");
        assert!(matches!(err, SysError::Proxy(_)));
        assert!(
            !manager.marker_path().exists(),
            "stale crash marker must be removed when apply() fails"
        );
    }

    #[test]
    fn corrupted_crash_marker_recovers_gracefully_across_enable_disable_and_heal() {
        let tmp = TempDir::new().unwrap();
        let backend = InMemorySystemProxyBackend::new(SystemProxySnapshot::default());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());

        // Corrupted marker during heal_if_crashed().
        std::fs::write(manager.marker_path(), b"{not-valid-json").unwrap();
        assert!(manager.heal_if_crashed().unwrap());
        assert!(!manager.marker_path().exists());

        // Corrupted marker during disable().
        std::fs::write(manager.marker_path(), b"<<<corrupt>>>").unwrap();
        manager.disable().unwrap();
        assert!(!manager.marker_path().exists());

        // Corrupted marker during enable().
        std::fs::write(manager.marker_path(), b"broken").unwrap();
        manager
            .enable("127.0.0.1", 7897, &["localhost".into()])
            .unwrap();
        assert!(manager.marker_path().exists());
        assert!(backend.snapshot().enable);
    }

    #[test]
    fn enable_writes_marker_before_apply_and_disable_restores_original() {
        let tmp = TempDir::new().unwrap();
        let initial = SystemProxySnapshot {
            enable: false,
            host: "192.168.1.10".into(),
            port: 8888,
            bypass: "localhost".into(),
        };
        let backend = InMemorySystemProxyBackend::new(initial.clone());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());

        assert!(!manager.marker_path().exists());

        let bypass = vec!["127.0.0.1".into(), "localhost".into()];
        manager
            .enable("127.0.0.1", 7890, &bypass)
            .expect("enable should succeed");

        assert!(manager.marker_path().exists());
        let current = backend.snapshot();
        assert!(current.enable);
        assert_eq!(current.host, "127.0.0.1");
        assert_eq!(current.port, 7890);

        manager.disable().expect("disable should succeed");
        assert!(!manager.marker_path().exists());
        assert_eq!(backend.snapshot(), initial);

        manager
            .disable()
            .expect("idempotent disable should succeed");
    }

    #[test]
    fn heal_if_crashed_restores_proxy_when_takeover_still_active() {
        let tmp = TempDir::new().unwrap();
        let original = SystemProxySnapshot {
            enable: true,
            host: "corp-proxy.internal".into(),
            port: 3128,
            bypass: "*.internal".into(),
        };
        let backend = InMemorySystemProxyBackend::new(original.clone());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());

        assert!(!manager.heal_if_crashed().unwrap());

        manager
            .enable("127.0.0.1", 7897, &["localhost".into()])
            .unwrap();
        assert!(manager.marker_path().exists());

        let restarted = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        assert!(restarted.heal_if_crashed().unwrap());
        assert!(!restarted.marker_path().exists());
        assert_eq!(backend.snapshot(), original);
    }

    #[test]
    fn heal_if_crashed_preserves_user_modified_proxy_and_clears_stale_marker() {
        let tmp = TempDir::new().unwrap();
        let original = SystemProxySnapshot::default();
        let backend = InMemorySystemProxyBackend::new(original);
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());

        manager.enable("127.0.0.1", 7897, &[]).unwrap();

        let manual = SystemProxySnapshot {
            enable: true,
            host: "10.0.0.2".into(),
            port: 9000,
            bypass: String::new(),
        };
        backend.apply(&manual).unwrap();

        let restarted = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        assert!(restarted.heal_if_crashed().unwrap());
        assert!(!restarted.marker_path().exists());
        assert_eq!(backend.snapshot(), manual);
    }
}
