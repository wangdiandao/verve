//! macOS Unix Domain Socket single-instance activation listener and notifier.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::instance::{format_activation_payload, read_and_dispatch_activation, sanitize_slug};
use crate::{OsEventBus, SysError};

pub(crate) fn platform_lock_id(app_id: &str) -> String {
    let path = std::path::Path::new(app_id);
    if path.is_absolute() {
        app_id.to_owned()
    } else {
        std::env::temp_dir()
            .join(format!("{}.lock", sanitize_slug(app_id)))
            .to_string_lossy()
            .into_owned()
    }
}

pub(crate) fn default_activation_endpoint(app_id: &str) -> String {
    let slug = sanitize_slug(app_id);
    std::env::temp_dir()
        .join(format!("verve-activate-{slug}.sock"))
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn start_listener(
    endpoint: String,
    bus: OsEventBus,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<JoinHandle<()>, SysError> {
    let path = std::path::Path::new(&endpoint);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(SysError::Io(err)),
    }

    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;

    Ok(tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                res = listener.accept() => {
                    match res {
                        Ok((stream, _addr)) => {
                            let bus_clone = bus.clone();
                            tokio::spawn(async move {
                                read_and_dispatch_activation(stream, &bus_clone).await;
                            });
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "transient activation unix socket accept error; retrying");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
    }))
}

pub(crate) async fn notify_primary_instance(
    endpoint: &str,
    deep_link_url: Option<&str>,
) -> Result<(), SysError> {
    let payload = format_activation_payload(deep_link_url);
    let mut stream = UnixStream::connect(endpoint).await?;
    let _ = stream.write_all(payload.as_bytes()).await;
    let _ = stream.flush().await;
    Ok(())
}
