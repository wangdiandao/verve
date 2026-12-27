//! Device-local network selection. Only the coordinator commits profile changes.
use super::{AppCoordinator, InternalEvent, now_unix_secs};
use crate::CoreError;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use verve_config::{StateStore, SyncableConfig};
use verve_kernel::ProxyKernel;
use verve_sys::{
    LocalNetworkId, NetworkIdentity, NetworkIdentityBackend, NetworkInterfaceKind,
    OsNetworkIdentityBackend,
};

const KEY: &str = "device:network_bindings_v1";
type Targets = BTreeMap<String, String>;

fn key(id: LocalNetworkId) -> String {
    format!("{:032x}", id.as_u128())
}
fn invalid() -> CoreError {
    CoreError::InvalidInput("Cannot read local network bindings".into())
}

/// A device-local observation. The network identifier stays opaque to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkBindingReview {
    identity: NetworkIdentity,
    target: Option<String>,
}
impl NetworkBindingReview {
    /// Interface type when a unique network can be identified.
    pub fn kind(&self) -> Option<NetworkInterfaceKind> {
        match self.identity {
            NetworkIdentity::Connected { kind, .. } => Some(kind),
            _ => None,
        }
    }
    /// Profile currently assigned to the observed network.
    pub fn profile_id(&self) -> Option<&str> {
        self.target.as_deref()
    }
}

#[derive(Default)]
pub(super) struct Bindings {
    targets: Targets,
    unreadable: bool,
    epoch: u64,
    observation: Option<tokio::task::JoinHandle<()>>,
    manual: Option<LocalNetworkId>,
    automatic: Option<Automatic>,
}
struct Automatic {
    selected: String,
    previous: Option<String>,
}

impl Bindings {
    pub(super) fn load(store: &StateStore, config: &SyncableConfig) -> Self {
        let parsed = store
            .get_kv_meta(KEY)
            .map_err(CoreError::from)
            .and_then(|row| match row {
                None => Ok(Targets::new()),
                Some((json, _)) => serde_json::from_str::<Targets>(&json).map_err(|_| invalid()),
            });
        let parsed = parsed.and_then(|targets| {
            if targets.iter().all(|(k, v)| {
                !v.is_empty()
                    && u128::from_str_radix(k, 16)
                        .ok()
                        .and_then(LocalNetworkId::from_u128)
                        .is_some_and(|id| key(id) == *k)
            }) {
                Ok(targets)
            } else {
                Err(invalid())
            }
        });
        let Ok(targets) = parsed else {
            tracing::warn!("local network bindings unavailable");
            return Self {
                unreadable: true,
                ..Self::default()
            };
        };
        let mut state = Self {
            targets,
            ..Self::default()
        };
        if state.reconcile(store, config).is_err() {
            tracing::warn!("could not prune obsolete network bindings");
        }
        state
    }
    pub(super) fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(task) = self.observation.take() {
            task.abort();
        }
    }
    pub(super) fn reconcile(
        &mut self,
        store: &StateStore,
        config: &SyncableConfig,
    ) -> Result<(), CoreError> {
        self.invalidate();
        let count = self.targets.len();
        self.targets
            .retain(|_, target| config.profiles.iter().any(|p| p.id == *target));
        if count != self.targets.len() {
            Self::save(store, &self.targets)?;
        }
        Ok(())
    }
    fn save(store: &StateStore, targets: &Targets) -> Result<(), CoreError> {
        if targets.is_empty() {
            store.delete_kv_meta(KEY)?;
        } else {
            store.set_kv_meta(
                KEY,
                &serde_json::to_string(targets).map_err(|_| invalid())?,
                now_unix_secs(),
            )?;
        }
        Ok(())
    }
    fn review(&self, identity: NetworkIdentity) -> NetworkBindingReview {
        let target = match identity {
            NetworkIdentity::Connected { id, .. } => self.targets.get(&key(id)).cloned(),
            _ => None,
        };
        NetworkBindingReview { identity, target }
    }
    fn manual(&mut self) {
        self.invalidate();
        self.automatic = None;
        self.manual = None;
    }
    fn plan(
        &mut self,
        id: LocalNetworkId,
        active: Option<&str>,
    ) -> Option<(String, Option<Automatic>)> {
        if self.manual == Some(id) {
            return None;
        }
        self.manual = None;
        if self
            .automatic
            .as_ref()
            .is_some_and(|a| Some(a.selected.as_str()) != active)
        {
            self.automatic = None;
        }
        if let Some(target) = self.targets.get(&key(id)) {
            if Some(target.as_str()) == active {
                return None;
            }
            let previous = match &self.automatic {
                Some(a) => a.previous.clone(),
                None => active.map(str::to_owned),
            };
            Some((
                target.clone(),
                Some(Automatic {
                    selected: target.clone(),
                    previous,
                }),
            ))
        } else {
            let previous = self.automatic.as_ref()?.previous.clone()?;
            Some((previous, None))
        }
    }
}

async fn read(backend: Arc<dyn NetworkIdentityBackend>) -> NetworkIdentity {
    match tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || backend.current_network()),
    )
    .await
    {
        Ok(Ok(identity)) => identity,
        _ => NetworkIdentity::Unavailable,
    }
}

impl<K: ProxyKernel> AppCoordinator<K> {
    fn identity_reader(&self) -> Arc<dyn NetworkIdentityBackend> {
        self.config
            .network_identity_backend
            .clone()
            .unwrap_or_else(|| Arc::new(OsNetworkIdentityBackend))
    }
    pub(super) async fn review_network(&mut self) -> Result<NetworkBindingReview, CoreError> {
        if self.bindings.unreadable {
            return Err(invalid());
        }
        let identity = read(self.identity_reader()).await;
        Ok(self.bindings.review(identity))
    }
    pub(super) async fn bind_network(
        &mut self,
        review: NetworkBindingReview,
        profile_id: Option<String>,
    ) -> Result<NetworkBindingReview, CoreError> {
        let NetworkIdentity::Connected { id, .. } = review.identity else {
            return Err(CoreError::PreviewExpired);
        };
        if self.system_suspended || self.review_network().await? != review {
            return Err(CoreError::PreviewExpired);
        }
        let mut next = self.bindings.targets.clone();
        if let Some(target) = profile_id {
            if !self.syncable.profiles.iter().any(|p| p.id == target) {
                return Err(CoreError::ProfileNotFound(target));
            }
            next.insert(key(id), target);
        } else {
            next.remove(&key(id));
        }
        Bindings::save(&self.state_store, &next)?;
        self.bindings.targets = next;
        self.bindings.invalidate();
        self.bindings.manual = None;
        if !self.bindings.targets.contains_key(&key(id)) {
            self.bindings.automatic = None;
        }
        self.observe_network();
        Ok(self.bindings.review(review.identity))
    }
    pub(super) async fn manual_network_selection(&mut self) {
        self.bindings.manual();
        if !self.bindings.targets.is_empty()
            && let NetworkIdentity::Connected { id, .. } = read(self.identity_reader()).await
        {
            self.bindings.manual = Some(id);
        }
    }
    pub(super) fn observe_network(&mut self) {
        if self.system_suspended || self.bindings.targets.is_empty() {
            return;
        }
        self.bindings.invalidate();
        let epoch = self.bindings.epoch;
        let active = self.syncable.active_profile_id.clone();
        let tx = self.internal_tx.clone();
        let backend = self.identity_reader();
        self.bindings.observation = Some(tokio::spawn(async move {
            let first = read(backend.clone()).await;
            if let NetworkIdentity::Connected { id, .. } = first {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if read(backend).await == first {
                    let _ = tx.send(InternalEvent::NetworkObserved(epoch, active, id));
                }
            }
        }));
    }
    pub(super) async fn apply_network(
        &mut self,
        epoch: u64,
        active: Option<String>,
        id: LocalNetworkId,
    ) {
        if epoch != self.bindings.epoch
            || active != self.syncable.active_profile_id
            || self.system_suspended
        {
            return;
        }
        let Some((target, next)) = self.bindings.plan(id, active.as_deref()) else {
            return;
        };
        if !self.syncable.profiles.iter().any(|p| p.id == target) {
            self.bindings.automatic = None;
            return;
        }
        if self.handle_activate_profile(&target).await.is_ok() {
            self.bindings.automatic = next;
        } else {
            tracing::warn!("automatic network profile activation failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: u128) -> LocalNetworkId {
        LocalNetworkId::from_u128(value).unwrap()
    }

    #[test]
    fn multiple_bound_networks_preserve_original_even_on_return() {
        let mut b = Bindings::default();
        b.targets.insert(key(id(1)), "a".into());
        b.targets.insert(key(id(2)), "b".into());
        let mut active = "original".to_owned();
        for (network, expected) in [(1, "a"), (2, "b"), (1, "a"), (3, "original")] {
            let (target, next) = b.plan(id(network), Some(&active)).unwrap();
            assert_eq!(target, expected);
            active = target;
            b.automatic = next;
        }
        assert!(b.automatic.is_none());
    }
    #[test]
    fn manual_selection_cancels_pending_return_and_expires_on_other_network() {
        let mut b = Bindings::default();
        b.targets.insert(key(id(1)), "a".into());
        b.automatic = b.plan(id(1), Some("original")).unwrap().1;
        let epoch = b.epoch;
        b.manual();
        b.manual = Some(id(1));
        assert_ne!(b.epoch, epoch);
        assert!(b.plan(id(1), Some("chosen")).is_none());
        assert!(b.plan(id(2), Some("chosen")).is_none());
        assert_eq!(b.plan(id(1), Some("chosen")).unwrap().0, "a");
    }
    #[test]
    fn failed_switch_or_external_change_does_not_restore_wrong_profile() {
        let mut b = Bindings::default();
        b.targets.insert(key(id(1)), "a".into());
        b.targets.insert(key(id(2)), "b".into());
        b.automatic = b.plan(id(1), Some("original")).unwrap().1;
        assert_eq!(b.plan(id(2), Some("a")).unwrap().0, "b");
        assert_eq!(b.plan(id(3), Some("a")).unwrap().0, "original");
        assert!(b.plan(id(3), Some("changed")).is_none());
    }
    #[test]
    fn malformed_local_state_is_preserved_and_not_activated() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::open(&dir.path().join("state.db")).unwrap();
        for value in ["bad", r#"{"invalid":"target"}"#] {
            store.set_kv_meta(KEY, value, 1).unwrap();
            let b = Bindings::load(&store, &SyncableConfig::default());
            assert!(b.unreadable);
            assert!(b.targets.is_empty());
            assert_eq!(store.get_kv_meta(KEY).unwrap().unwrap().0, value);
        }
    }
}
