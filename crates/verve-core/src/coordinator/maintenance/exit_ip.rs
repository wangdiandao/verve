//! Exit IP lookup, coalesced replies and route changes.

use std::sync::Arc;

use tokio::sync::oneshot;
use verve_kernel::{ProxyKernel, ProxyMode};

use crate::coordinator::{AppCoordinator, InternalEvent, parse_proxy_mode, send_reply};
use crate::error::CoreError;
use crate::exit_ip::{ExitIpInfo, ExitIpRoute};

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Marks any cached egress IP result on [`crate::RuntimeSlice`] as stale and advances the
    /// lookup epoch so any in-flight lookup started before this routing change also lands stale.
    pub(in crate::coordinator) fn mark_exit_ip_stale(&mut self) {
        self.exit_ip_epoch = self.exit_ip_epoch.wrapping_add(1);
        let needs_publish = self
            .snapshots
            .snapshot()
            .runtime
            .exit_ip
            .as_ref()
            .is_some_and(|state| !state.stale);
        if needs_publish {
            self.snapshots.publish_runtime(|runtime| {
                if let Some(state) = runtime.exit_ip.as_mut() {
                    state.stale = true;
                }
            });
        }
    }

    pub(super) fn handle_lookup_exit_ip(
        &mut self,
        reply: Option<oneshot::Sender<Result<ExitIpInfo, CoreError>>>,
    ) {
        if self.exit_ip_in_flight {
            if let Some(tx) = reply {
                self.exit_ip_waiters.push(tx);
            }
            return;
        }

        self.exit_ip_in_flight = true;
        if let Some(tx) = reply {
            self.exit_ip_waiters.push(tx);
        }

        let rt = self.snapshots.snapshot().runtime.clone();
        let (proxy_port, proxy_auth, route) = if self.supervisor.is_running()
            && parse_proxy_mode(&self.syncable.proxy_mode) != ProxyMode::Direct
        {
            let auth = self.running_kernel_proxy().and_then(|(_, auth)| auth);
            let route = if rt.system_proxy_enabled || rt.tun_enabled {
                ExitIpRoute::Proxy
            } else {
                ExitIpRoute::PortOnly
            };
            (Some(self.syncable.mixed_port), auth, route)
        } else {
            (None, None, ExitIpRoute::Direct)
        };

        self.snapshots.publish_runtime(|runtime| {
            runtime.exit_ip_loading = true;
            runtime.exit_ip_error = None;
        });

        let epoch = self.exit_ip_epoch;
        let lookup = Arc::clone(&self.exit_ip_lookup);
        let cancel = self.shutdown_token.child_token();
        let internal_tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let res = lookup
                .lookup_with_options(proxy_port, proxy_auth, cancel)
                .await
                .map(|mut info| {
                    info.via_proxy = proxy_port.is_some();
                    info.route = route;
                    info
                });
            let _ = internal_tx.send(InternalEvent::ExitIpLookupCompleted { epoch, result: res });
        });
    }

    pub(in crate::coordinator) fn finish_lookup_exit_ip(
        &mut self,
        epoch: u64,
        result: Result<ExitIpInfo, CoreError>,
    ) {
        self.exit_ip_in_flight = false;
        let stale = epoch != self.exit_ip_epoch;

        let err_detail = result.as_ref().err().map(|err| match err {
            CoreError::ExitIp(msg) => msg.clone(),
            other => other.to_string(),
        });

        match &result {
            Ok(info) => {
                let state = crate::snapshot::ExitIpState {
                    info: info.clone(),
                    stale,
                };
                self.snapshots.publish_runtime(|runtime| {
                    runtime.exit_ip = Some(state);
                    runtime.exit_ip_loading = false;
                    runtime.exit_ip_error = None;
                });
            }
            Err(_) => {
                let detail = err_detail.clone().unwrap_or_default();
                self.snapshots.publish_runtime(|runtime| {
                    runtime.exit_ip_loading = false;
                    runtime.exit_ip_error = Some(detail);
                });
            }
        }

        let waiters = std::mem::take(&mut self.exit_ip_waiters);
        for waiter in waiters {
            let reply_val = match &result {
                Ok(info) => Ok(info.clone()),
                Err(_) => Err(CoreError::ExitIp(err_detail.clone().unwrap_or_default())),
            };
            send_reply("lookup_exit_ip", Some(waiter), reply_val);
        }
    }
}
