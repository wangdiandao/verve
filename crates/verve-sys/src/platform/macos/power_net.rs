//! macOS session-ending (`SIGTERM` / `SIGHUP`) monitor feeding [`OsEventBus`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

use crate::{OsEvent, OsEventBus, SysError};

pub(crate) struct PlatformPowerNetMonitor {
    active: Arc<AtomicBool>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl PlatformPowerNetMonitor {
    pub(crate) fn start(bus: OsEventBus) -> Result<Self, SysError> {
        let active = Arc::new(AtomicBool::new(false));
        let active_worker = Arc::clone(&active);
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<bool, SysError>>(1);

        let worker = std::thread::Builder::new()
            .name("verve-power-net-macos".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = init_tx.send(Err(SysError::Io(err)));
                        return;
                    }
                };

                rt.block_on(async move {
                    let sigterm = signal(SignalKind::terminate());
                    let sighup = signal(SignalKind::hangup());
                    let (mut sigterm, mut sighup) = match (sigterm, sighup) {
                        (Ok(t), Ok(h)) => (t, h),
                        (Err(err), _) | (_, Err(err)) => {
                            tracing::warn!(
                                error = %err,
                                "failed to register SIGTERM/SIGHUP handlers on macOS"
                            );
                            let _ = init_tx.send(Ok(false));
                            return;
                        }
                    };

                    active_worker.store(true, Ordering::SeqCst);
                    let _ = init_tx.send(Ok(true));

                    tokio::select! {
                        _ = shutdown_rx => {}
                        _ = sigterm.recv() => {
                            tracing::info!("received SIGTERM; emitting OsEvent::SessionEnding");
                            bus.emit(OsEvent::SessionEnding);
                        }
                        _ = sighup.recv() => {
                            tracing::info!("received SIGHUP; emitting OsEvent::SessionEnding");
                            bus.emit(OsEvent::SessionEnding);
                        }
                    }

                    active_worker.store(false, Ordering::SeqCst);
                });
            })?;

        let started = init_rx.recv().map_err(|_| {
            SysError::Io(std::io::Error::other(
                "macOS power/signal monitor thread exited before initialization",
            ))
        })??;
        if !started {
            active.store(false, Ordering::SeqCst);
        }

        Ok(Self {
            active,
            shutdown_tx: Some(shutdown_tx),
            worker: Some(worker),
        })
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    pub(crate) fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(worker) = self.worker.take()
            && std::thread::current().id() != worker.thread().id()
        {
            let _ = worker.join();
        }
        self.active.store(false, Ordering::SeqCst);
    }
}
