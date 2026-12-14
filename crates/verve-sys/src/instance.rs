//! Single-instance lock guard, primary-instance activation signaling, and `clash://` deep-link forwarding.

use std::path::PathBuf;
use std::time::Duration;

use single_instance::SingleInstance;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::{OsEvent, OsEventBus, SysError};

/// Maximum byte length accepted from a secondary instance activation message.
const MAX_ACTIVATION_MESSAGE_BYTES: usize = 4096;

/// Read timeout when parsing an incoming activation line from a secondary instance.
const ACTIVATION_READ_TIMEOUT: Duration = Duration::from_millis(250);

/// Cross-platform single-instance mutex/lock guard.
pub struct SingleInstanceGuard {
    _inner: SingleInstance,
}

impl std::fmt::Debug for SingleInstanceGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SingleInstanceGuard")
            .finish_non_exhaustive()
    }
}

impl SingleInstanceGuard {
    /// Attempts to acquire the exclusive instance lock for `app_id`.
    ///
    /// Returns `Ok(Some(guard))` when this process is the primary instance, or
    /// `Ok(None)` when another instance already holds the lock.
    pub fn try_acquire(app_id: &str) -> Result<Option<Self>, SysError> {
        let lock_id = crate::platform::instance::platform_lock_id(app_id);
        let instance = SingleInstance::new(&lock_id)
            .map_err(|err| SysError::SingleInstance(err.to_string()))?;
        if instance.is_single() {
            Ok(Some(Self { _inner: instance }))
        } else {
            Ok(None)
        }
    }
}

pub(crate) fn sanitize_slug(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "verve".to_owned()
    } else {
        sanitized
    }
}

/// Returns the default local activation endpoint path for `app_id`.
pub fn default_activation_endpoint(app_id: &str) -> String {
    crate::platform::instance::default_activation_endpoint(app_id)
}

/// Supported deep-link URI schemes forwarded from secondary launches.
const DEEP_LINK_SCHEMES: &[&str] = &[
    "clash://",
    "clash-verge://",
    "mihomo://",
    "clashmeta://",
    "verve://",
];

/// Extracts the first supported deep-link URL (`clash://`, `clash-verge://`, `mihomo://`,
/// `clashmeta://`, or `verve://`) from CLI arguments, if present.
pub fn extract_deep_link_from_args<I, S>(args: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().skip(1).find_map(|arg| {
        let trimmed = arg.as_ref().trim();
        let lower = trimmed.to_ascii_lowercase();
        if DEEP_LINK_SCHEMES
            .iter()
            .any(|scheme| lower.starts_with(scheme))
            && !trimmed.chars().any(char::is_control)
        {
            Some(trimmed.to_owned())
        } else {
            None
        }
    })
}

pub(crate) fn format_activation_payload(deep_link_url: Option<&str>) -> String {
    match deep_link_url
        .map(str::trim)
        .filter(|u| !u.is_empty() && !u.chars().any(char::is_control))
    {
        Some(url) => format!("ACTIVATE {url}\n"),
        None => "ACTIVATE\n".to_owned(),
    }
}

fn parse_activation_line(raw: &str) -> Option<String> {
    let first_line = raw.lines().next()?.trim();
    let rest = first_line.strip_prefix("ACTIVATE")?.trim();
    if rest.is_empty() || rest.chars().any(char::is_control) {
        None
    } else {
        Some(rest.to_owned())
    }
}

pub(crate) async fn read_and_dispatch_activation<S>(mut stream: S, bus: &OsEventBus)
where
    S: AsyncRead + Unpin,
{
    let mut buf = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    let _ = tokio::time::timeout(ACTIVATION_READ_TIMEOUT, async {
        while buf.len() < MAX_ACTIVATION_MESSAGE_BYTES {
            match stream.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    let take = n.min(MAX_ACTIVATION_MESSAGE_BYTES - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                    if buf.contains(&b'\n') {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    })
    .await;

    bus.emit(OsEvent::ActivatePrimaryInstance);
    if let Ok(text) = std::str::from_utf8(&buf)
        && let Some(url) = parse_activation_line(text)
    {
        bus.emit_deep_link(url);
    }
}

/// Lightweight local IPC listener that emits [`OsEvent::ActivatePrimaryInstance`]
/// (and forwards any attached deep-link URL via [`OsEventBus::emit_deep_link`])
/// whenever a secondary instance connects.
#[derive(Debug)]
pub struct ActivationListener {
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
    #[cfg(unix)]
    socket_path: PathBuf,
    #[cfg(not(unix))]
    _endpoint: PathBuf,
}

impl ActivationListener {
    /// Binds a local activation listener at `endpoint` and forwards activations into `bus`.
    pub async fn start(endpoint: impl Into<String>, bus: OsEventBus) -> Result<Self, SysError> {
        let endpoint = endpoint.into();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = crate::platform::instance::start_listener(endpoint.clone(), bus, shutdown_rx)?;

        Ok(Self {
            shutdown_tx,
            task: Some(task),
            #[cfg(unix)]
            socket_path: PathBuf::from(endpoint),
            #[cfg(not(unix))]
            _endpoint: PathBuf::from(endpoint),
        })
    }

    /// Gracefully stops the activation listener and cleans up any local socket file.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for ActivationListener {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Signals an already-running primary instance listening on `endpoint` to activate its window.
pub async fn notify_primary_instance(endpoint: &str) -> Result<(), SysError> {
    notify_primary_instance_with_url(endpoint, None).await
}

/// Signals an already-running primary instance listening on `endpoint` to activate its window
/// and optionally forward a deep-link URL (such as `clash://install-config?...`).
pub async fn notify_primary_instance_with_url(
    endpoint: &str,
    deep_link_url: Option<&str>,
) -> Result<(), SysError> {
    crate::platform::instance::notify_primary_instance(endpoint, deep_link_url).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_deep_link_from_args_finds_clash_schemes_only() {
        assert_eq!(
            extract_deep_link_from_args([
                "verve.exe",
                "--silent",
                "clash://install-config?url=https%3A%2F%2Fexample.com%2Fsub.yaml&name=Demo",
            ]),
            Some(
                "clash://install-config?url=https%3A%2F%2Fexample.com%2Fsub.yaml&name=Demo".into()
            )
        );
        assert_eq!(
            extract_deep_link_from_args(["verve", "CLASH-VERGE://install-config?url=foo"]),
            Some("CLASH-VERGE://install-config?url=foo".into())
        );
        assert_eq!(
            extract_deep_link_from_args(["verve", "mihomo://install-config?url=foo"]),
            Some("mihomo://install-config?url=foo".into())
        );
        assert_eq!(
            extract_deep_link_from_args(["verve", "clashmeta://install-config?url=foo"]),
            Some("clashmeta://install-config?url=foo".into())
        );
        assert_eq!(
            extract_deep_link_from_args(["verve", "verve://install-config?url=foo"]),
            Some("verve://install-config?url=foo".into())
        );
        assert_eq!(
            extract_deep_link_from_args(["verve", "https://example.com"]),
            None
        );
    }

    #[test]
    fn single_instance_guard_rejects_second_acquire_and_releases_on_drop() {
        let unique = format!(
            "verve-test-instance-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );

        let first = SingleInstanceGuard::try_acquire(&unique)
            .expect("first acquire should not error")
            .expect("first acquire must succeed");
        let second =
            SingleInstanceGuard::try_acquire(&unique).expect("second acquire should not error");
        assert!(second.is_none(), "second acquire must be rejected");

        drop(first);

        let third = SingleInstanceGuard::try_acquire(&unique)
            .expect("re-acquire after drop should not error")
            .expect("re-acquire after drop must succeed");
        drop(third);
    }

    #[tokio::test]
    async fn activation_listener_emits_activate_and_forwards_deep_link_without_pipe_gap() {
        let unique = format!(
            "verve-test-activate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let endpoint = default_activation_endpoint(&unique);
        let bus = OsEventBus::default();
        let mut rx = bus.subscribe();
        let mut dl_rx = bus.subscribe_deep_links();

        let listener = ActivationListener::start(endpoint.clone(), bus)
            .await
            .expect("activation listener should start");

        // 1. Plain activation without URL.
        notify_primary_instance(&endpoint)
            .await
            .expect("notifying primary instance should succeed");
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("event should arrive before timeout")
            .expect("event channel should stay open");
        assert_eq!(ev, OsEvent::ActivatePrimaryInstance);

        // 2. Immediate second activation with deep-link URL (verifies gap-free pipe rotation).
        let deep_link = "clash://install-config?url=https%3A%2F%2Fexample.com%2Fsub.yaml";
        notify_primary_instance_with_url(&endpoint, Some(deep_link))
            .await
            .expect("deep-link notification should succeed immediately");
        let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("second activation event should arrive")
            .expect("channel stays open");
        assert_eq!(ev2, OsEvent::ActivatePrimaryInstance);

        let received_url = tokio::time::timeout(Duration::from_secs(2), dl_rx.recv())
            .await
            .expect("deep-link URL should arrive")
            .expect("deep-link channel stays open");
        assert_eq!(received_url, deep_link);

        listener.shutdown().await;
    }
}
