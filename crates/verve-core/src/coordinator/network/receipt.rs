//! Persist advisory installation details for service drift diagnostics.

use serde::{Deserialize, Serialize};
use verve_config::{KV_META_SERVICE_RECEIPT_KEY, MAX_KV_META_VALUE_BYTES};
use verve_kernel::ProxyKernel;

use crate::coordinator::{AppCoordinator, now_unix_secs};

/// Advisory installation receipt persisted in `state.db` `kv_meta` under `"service:receipt"`.
///
/// Strictly a UI/diagnostic hint used by `verve-core` to classify same-path binary digest changes
/// (`ServiceDriftReason::KernelDigestChanged`) before kernel start. `verve-service` never reads or
/// trusts this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServiceReceipt {
    pub(in crate::coordinator) service_version: String,
    #[serde(default)]
    pub(super) kernel_path: Option<String>,
    #[serde(default)]
    pub(super) kernel_sha256: Option<String>,
    #[serde(default)]
    pub(super) trusted_dirs: Vec<String>,
}

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Loads the advisory service installation receipt from `state.db` `kv_meta`, if present.
    pub(in crate::coordinator) fn load_service_receipt(&self) -> Option<ServiceReceipt> {
        let (raw, _) = self
            .state_store
            .get_kv_meta(KV_META_SERVICE_RECEIPT_KEY)
            .ok()??;
        serde_json::from_str::<ServiceReceipt>(&raw).ok()
    }

    /// Persists the advisory service installation receipt in `state.db` `kv_meta` (bounded to 4 KiB).
    pub(in crate::coordinator) fn save_service_receipt(&self, receipt: &ServiceReceipt) {
        let Ok(raw) = serde_json::to_string(receipt) else {
            return;
        };
        if raw.len() > MAX_KV_META_VALUE_BYTES {
            tracing::warn!(
                bytes = raw.len(),
                "skipping service:receipt persistence because payload exceeds kv_meta 4 KiB limit"
            );
            return;
        }
        if let Err(err) =
            self.state_store
                .set_kv_meta(KV_META_SERVICE_RECEIPT_KEY, &raw, now_unix_secs())
        {
            tracing::warn!(error = %err, "failed to persist advisory service:receipt in kv_meta");
        }
    }

    /// Removes the advisory service installation receipt from `state.db` `kv_meta`.
    pub(in crate::coordinator) fn clear_service_receipt(&self) {
        if let Err(err) = self.state_store.delete_kv_meta(KV_META_SERVICE_RECEIPT_KEY) {
            tracing::warn!(error = %err, "failed to clear service:receipt from kv_meta");
        }
    }
}
