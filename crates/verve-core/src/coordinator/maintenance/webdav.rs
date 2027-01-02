//! WebDAV transport setup, connection tests and remote snapshot management.

mod schedule;
mod transfer;

pub(in crate::coordinator) use schedule::{
    WEBDAV_FAILURE_BACKOFF_BASE_SECS, WebDavSyncScheduleState, load_webdav_sync_state,
    webdav_failure_backoff_secs,
};
pub(in crate::coordinator) use transfer::WebDavBackupOutcome;

use std::sync::Arc;

use tokio::sync::oneshot;
use verve_config::WebDavConfig;
use verve_kernel::ProxyKernel;
use verve_sync::{BackupMeta, DynBackupBackend, WebDavBackend, WebDavDirectBypass, WebDavEndpoint};

use crate::coordinator::{AppCoordinator, send_reply};
use crate::direct_bypass::DirectDnsLookup;
use crate::error::CoreError;
use crate::subscription::ProxyCredentials;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) fn spawn_test_webdav_connection(
        &self,
        mut webdav: WebDavConfig,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        if let Err(err) = webdav.normalize_and_validate() {
            send_reply("test_webdav_connection", reply, Err(err.into()));
            return;
        }
        let custom_backend = self.backup_backend.clone();
        let kernel_proxy = self.running_kernel_proxy();
        let direct_bypass_inputs = self.capture_webdav_direct_bypass_inputs(&webdav);
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let work = async move {
                if let Some(custom) = custom_backend {
                    let _ = custom.list_snapshots_boxed().await?;
                    return Ok(());
                }
                let direct_bypass = resolve_webdav_direct_bypass_async(direct_bypass_inputs).await;
                let backend = build_webdav_backend(&webdav, kernel_proxy.as_ref(), direct_bypass)?;
                backend.test_connection().await?;
                Ok(())
            };
            let res = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = work => res,
            };
            send_reply("test_webdav_connection", reply, res);
        });
    }

    pub(super) fn spawn_webdav_list_snapshots(
        &self,
        reply: Option<oneshot::Sender<Result<Vec<BackupMeta>, CoreError>>>,
    ) {
        let backend = match self.resolve_backup_backend() {
            Ok(backend) => backend,
            Err(err) => {
                send_reply("webdav_list_snapshots", reply, Err(err));
                return;
            }
        };
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let res = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = backend.list_snapshots_boxed() => res.map_err(CoreError::from),
            };
            send_reply("webdav_list_snapshots", reply, res);
        });
    }

    pub(super) fn spawn_webdav_delete_snapshot(
        &self,
        id: String,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        let backend = match self.resolve_backup_backend() {
            Ok(backend) => backend,
            Err(err) => {
                send_reply("webdav_delete_snapshot", reply, Err(err));
                return;
            }
        };
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let res = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = backend.delete_snapshot_boxed(&id) => res.map_err(CoreError::from),
            };
            send_reply("webdav_delete_snapshot", reply, res);
        });
    }

    fn capture_webdav_direct_bypass_inputs(&self, cfg: &WebDavConfig) -> Option<DirectDnsLookup> {
        if cfg.use_proxy {
            return None;
        }
        self.capture_tun_direct_dns_lookup()
    }

    pub(in crate::coordinator) fn resolve_backup_backend(
        &self,
    ) -> Result<Arc<dyn DynBackupBackend>, CoreError> {
        if let Some(ref custom) = self.backup_backend {
            return Ok(Arc::clone(custom));
        }
        let kernel_proxy = self.running_kernel_proxy();
        let direct_bypass = self
            .capture_webdav_direct_bypass_inputs(&self.local.webdav)
            .and_then(resolve_webdav_direct_bypass);
        let backend =
            build_webdav_backend(&self.local.webdav, kernel_proxy.as_ref(), direct_bypass)?;
        Ok(Arc::new(backend))
    }
}

async fn resolve_webdav_direct_bypass_async(
    dns_lookup: Option<DirectDnsLookup>,
) -> Option<WebDavDirectBypass> {
    let dns_lookup = dns_lookup?;
    tokio::task::spawn_blocking(move || resolve_webdav_direct_bypass(dns_lookup))
        .await
        .ok()
        .flatten()
}

fn resolve_webdav_direct_bypass(dns_lookup: DirectDnsLookup) -> Option<WebDavDirectBypass> {
    verve_sys::discover_physical_outbound_addrs()
        .preferred()
        .map(|local_addr| WebDavDirectBypass {
            local_addr,
            dns_lookup: Some(dns_lookup),
        })
}

fn build_webdav_backend(
    cfg: &WebDavConfig,
    kernel_proxy: Option<&(String, Option<ProxyCredentials>)>,
    direct_bypass: Option<WebDavDirectBypass>,
) -> Result<WebDavBackend, CoreError> {
    if cfg.url.trim().is_empty() {
        return Err(CoreError::InvalidInput(
            "WebDAV server URL must be configured first".into(),
        ));
    }
    let proxy_url = if cfg.use_proxy {
        kernel_proxy.map(|(url, auth)| format_proxy_url_with_auth(url, auth.as_ref()))
    } else {
        None
    };
    let endpoint = WebDavEndpoint::new(
        cfg.url.clone(),
        cfg.username.clone(),
        cfg.password.clone(),
        cfg.remote_dir.clone(),
    )
    .with_proxy_url(proxy_url);
    Ok(WebDavBackend::new_with_direct_bypass(
        endpoint,
        direct_bypass,
    )?)
}

fn format_proxy_url_with_auth(proxy_url: &str, auth: Option<&ProxyCredentials>) -> String {
    let Some(creds) = auth else {
        return proxy_url.to_owned();
    };
    let Some((scheme, rest)) = proxy_url.split_once("://") else {
        return proxy_url.to_owned();
    };
    let user =
        percent_encoding::utf8_percent_encode(&creds.username, percent_encoding::NON_ALPHANUMERIC);
    let pass =
        percent_encoding::utf8_percent_encode(&creds.password, percent_encoding::NON_ALPHANUMERIC);
    format!("{scheme}://{user}:{pass}@{rest}")
}
