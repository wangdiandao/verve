//! Windows Named Pipe single-instance activation listener and notifier (gap-free pipe rotation).

use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::instance::{format_activation_payload, read_and_dispatch_activation, sanitize_slug};
use crate::{OsEventBus, SysError};

const ERROR_PIPE_BUSY: i32 = 231;

pub(crate) fn platform_lock_id(app_id: &str) -> String {
    app_id.to_owned()
}

pub(crate) fn default_activation_endpoint(app_id: &str) -> String {
    let slug = sanitize_slug(app_id);
    format!(r"\\.\pipe\verve-activate-{slug}")
}

pub(crate) fn start_listener(
    endpoint: String,
    bus: OsEventBus,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<JoinHandle<()>, SysError> {
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(&endpoint)?;

    Ok(tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                res = server.connect() => {
                    match res {
                        Ok(()) => {
                            let connected = server;
                            // Create the next listening pipe instance BEFORE reading or dropping
                            // `connected` so concurrent launchers never observe ERROR_FILE_NOT_FOUND.
                            match ServerOptions::new()
                                .first_pipe_instance(false)
                                .reject_remote_clients(true)
                                .create(&endpoint)
                            {
                                Ok(next) => server = next,
                                Err(err) => {
                                    tracing::warn!(error = %err, "failed to create next activation named pipe; retrying");
                                    drop(connected);
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                    match ServerOptions::new()
                                        .first_pipe_instance(false)
                                        .reject_remote_clients(true)
                                        .create(&endpoint)
                                    {
                                        Ok(next) => server = next,
                                        Err(retry_err) => {
                                            tracing::error!(error = %retry_err, "activation named pipe recreation failed permanently");
                                            break;
                                        }
                                    }
                                    continue;
                                }
                            }

                            let bus_clone = bus.clone();
                            tokio::spawn(async move {
                                read_and_dispatch_activation(connected, &bus_clone).await;
                            });
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "transient activation named pipe connect error; retrying");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            if let Ok(next) = ServerOptions::new()
                                .first_pipe_instance(false)
                                .reject_remote_clients(true)
                                .create(&endpoint)
                            {
                                server = next;
                            }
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
    let mut client = loop {
        match ClientOptions::new().open(endpoint) {
            Ok(client) => break client,
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < 10 => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => return Err(SysError::Io(err)),
        }
    };
    let _ = client.write_all(payload.as_bytes()).await;
    let _ = client.flush().await;
    Ok(())
}
