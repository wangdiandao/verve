//! Linux Unix Domain Socket single-instance activation listener and notifier (UID-scoped path,
//! restrictive pre-bind `umask(0o077)`, and startup-race retries).

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::instance::{format_activation_payload, read_and_dispatch_activation, sanitize_slug};
use crate::{OsEventBus, SysError};

struct UmaskGuard(libc::mode_t);

impl UmaskGuard {
    fn restrict() -> Self {
        // SAFETY: `umask` is always safe to call and returns the previous process umask.
        let prev = unsafe { libc::umask(0o077) };
        Self(prev)
    }
}

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        // SAFETY: Restoring the previous process umask saved in `restrict()`.
        unsafe {
            libc::umask(self.0);
        }
    }
}

pub(crate) fn platform_lock_id(app_id: &str) -> String {
    app_id.to_owned()
}

pub(crate) fn default_activation_endpoint(app_id: &str) -> String {
    let slug = sanitize_slug(app_id);
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        let dir = PathBuf::from(runtime_dir);
        if dir.is_dir() {
            return dir
                .join(format!("verve-activate-{slug}.sock"))
                .to_string_lossy()
                .into_owned();
        }
    }
    // SAFETY: `geteuid()` is always safe to call.
    let uid = unsafe { libc::geteuid() };
    std::env::temp_dir()
        .join(format!("verve-activate-{slug}-{uid}.sock"))
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn start_listener(
    endpoint: String,
    bus: OsEventBus,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<JoinHandle<()>, SysError> {
    let path = std::path::Path::new(&endpoint);
    if let Some(parent) = path.parent()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(SysError::Io(err)),
    }

    let listener = {
        let _umask = UmaskGuard::restrict();
        UnixListener::bind(path)?
    };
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
    let mut attempts = 0u8;
    let mut stream = loop {
        match UnixStream::connect(endpoint).await {
            Ok(stream) => break stream,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) && attempts < 20 =>
            {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => return Err(SysError::Io(err)),
        }
    };
    let _ = stream.write_all(payload.as_bytes()).await;
    let _ = stream.flush().await;
    Ok(())
}
