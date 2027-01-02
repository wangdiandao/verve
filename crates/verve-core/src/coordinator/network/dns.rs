//! DNS overrides, queries and cache commands.

use std::sync::Arc;

use tokio::sync::oneshot;
use verve_compiler::CompileDiagnostic;
use verve_config::DnsConfig;
use verve_kernel::{DnsQueryResult, ProxyKernel};

use crate::coordinator::{AppCoordinator, send_reply};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Transactional DNS override settings update.
    pub(in crate::coordinator) async fn handle_update_dns_settings(
        &mut self,
        dns: DnsConfig,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.dns = dns;
        candidate.normalize_and_validate()?;

        if candidate.dns.enabled && candidate.dns.mode == "yaml" {
            let stripped = candidate
                .dns
                .raw_yaml
                .strip_prefix('\u{feff}')
                .unwrap_or(&candidate.dns.raw_yaml);
            let parsed: serde_json::Value = serde_yaml_ng::from_str(stripped).map_err(|err| {
                let loc = err.location();
                CoreError::Compile(CompileDiagnostic {
                    stage: "dns-override".into(),
                    line: loc.as_ref().map(serde_yaml_ng::Location::line),
                    column: loc.as_ref().map(serde_yaml_ng::Location::column),
                    message: format!("invalid DNS override YAML: {err}"),
                })
            })?;
            if !parsed.is_object() {
                return Err(CoreError::Compile(CompileDiagnostic {
                    stage: "dns-override".into(),
                    line: Some(1),
                    column: Some(1),
                    message: "DNS raw YAML override must be a YAML mapping".into(),
                }));
            }
        }

        self.apply_network_candidate(candidate, true).await
    }

    pub(super) fn handle_query_dns(
        &self,
        name: String,
        record_type: String,
        reply: Option<oneshot::Sender<Result<DnsQueryResult, CoreError>>>,
    ) {
        let trimmed_name = name.trim().to_owned();
        if trimmed_name.is_empty() {
            send_reply(
                "query_dns",
                reply,
                Err(CoreError::InvalidInput(
                    "DNS query domain name must not be empty".into(),
                )),
            );
            return;
        }
        let normalized_type = {
            let trimmed = record_type.trim();
            if trimmed.is_empty() {
                "A".to_owned()
            } else {
                trimmed.to_ascii_uppercase()
            }
        };
        let kernel = Arc::clone(&self.kernel);
        tokio::spawn(async move {
            let res = kernel
                .query_dns(&trimmed_name, &normalized_type)
                .await
                .map_err(CoreError::from);
            send_reply("query_dns", reply, res);
        });
    }

    pub(super) fn handle_flush_fakeip_cache(
        &self,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        let kernel = Arc::clone(&self.kernel);
        tokio::spawn(async move {
            let res = kernel.flush_fakeip_cache().await.map_err(CoreError::from);
            send_reply("flush_fakeip_cache", reply, res);
        });
    }

    pub(super) fn handle_flush_dns_cache(
        &self,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        let kernel = Arc::clone(&self.kernel);
        tokio::spawn(async move {
            let res = kernel.flush_dns_cache().await.map_err(CoreError::from);
            send_reply("flush_dns_cache", reply, res);
        });
    }
}
