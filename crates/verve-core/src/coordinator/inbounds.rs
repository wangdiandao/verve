//! Local approval of extra listeners and tunnels on remote profiles.

use super::{AppCoordinator, now_unix_secs, profiles::url_sha256_hex};
use crate::CoreError;
use verve_compiler::{InboundPolicy, InboundScope};
use verve_config::{
    ConfigManager, KV_META_INBOUND_PREFIX, ProfileEntry, ProfileSource, StateStore, SyncableConfig,
};
use verve_kernel::ProxyKernel;

const MIGRATED: &str = "device:inbound_policy_v1";

/// Review token bound to a single profile, subscription and exact set of inbound declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundReview {
    profile_id: String,
    grant: String,
    /// Number of requested listeners.
    pub listeners: usize,
    /// Number of requested tunnels.
    pub tunnels: usize,
    /// Whether this device has approved the current request.
    pub allowed: bool,
}

fn key(id: &str) -> String {
    format!("{KV_META_INBOUND_PREFIX}{id}")
}

fn grant(url: &str, scope: &InboundScope) -> String {
    format!("{}:{}", url_sha256_hex(url), scope.digest)
}

/// A fresh installation has no previous local active configuration. Never derive approval
/// from the downloaded or restored profile alone.
pub(super) fn carry_forward_active_scope(
    manager: &ConfigManager,
    config: &SyncableConfig,
    store: &StateStore,
) -> Result<(), CoreError> {
    if store.get_kv_meta(MIGRATED)?.is_some() {
        return Ok(());
    }
    store.set_kv_meta(MIGRATED, "1", now_unix_secs())?;
    let Some(id) = config.active_profile_id.as_deref() else {
        return Ok(());
    };
    let Some(profile) = config.profiles.iter().find(|p| p.id == id) else {
        return Ok(());
    };
    let ProfileSource::Remote { url, .. } = &profile.source else {
        return Ok(());
    };
    if let Some(active) = manager.read_active_yaml()?
        && let Some(previous) = InboundScope::inspect(&active)?
        && let Some(source) =
            InboundScope::inspect(&manager.read_profile_yaml(&profile.file_name)?)?
        && previous == source
    {
        store.set_kv_meta(&key(id), &grant(url, &source), now_unix_secs())?;
    }
    Ok(())
}

pub(super) fn policy_for_profile(
    store: &StateStore,
    profile: &ProfileEntry,
) -> Result<InboundPolicy, CoreError> {
    let ProfileSource::Remote { url, .. } = &profile.source else {
        return Ok(InboundPolicy::Local);
    };
    let approved = store
        .get_kv_meta(&key(&profile.id))?
        .and_then(|(value, _)| {
            let (source, digest) = value.split_once(':')?;
            (source == url_sha256_hex(url)).then(|| digest.to_owned())
        });
    Ok(InboundPolicy::Remote { approved })
}

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Unchanged declarations can remain deliberately disabled across updates.
    pub(super) fn pause_for_inbound_review(
        &self,
        id: &str,
        raw: &str,
    ) -> Result<Option<ProfileEntry>, CoreError> {
        let Some(scope) = InboundScope::inspect(raw)? else {
            return Ok(None);
        };
        let profile = self
            .syncable
            .profiles
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| CoreError::ProfileNotFound(id.into()))?;
        let ProfileSource::Remote { url, .. } = &profile.source else {
            return Ok(None);
        };
        if matches!(self.inbound_policy(profile)?, InboundPolicy::Remote { approved: Some(digest) } if digest == scope.digest)
        {
            return Ok(None);
        }
        match self.config_manager.read_profile_yaml(&profile.file_name) {
            Ok(previous) if InboundScope::inspect(&previous)?.as_ref() == Some(&scope) => {
                return Ok(None);
            }
            Ok(_) => {}
            Err(verve_config::ConfigError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        self.state_store
            .pause_subscription(id, &url_sha256_hex(url))?;
        Ok(Some(profile.clone()))
    }

    pub(super) fn inbound_policy(
        &self,
        profile: &ProfileEntry,
    ) -> Result<InboundPolicy, CoreError> {
        policy_for_profile(&self.state_store, profile)
    }

    pub(super) async fn review_inbounds(
        &mut self,
        id: &str,
    ) -> Result<Option<InboundReview>, CoreError> {
        let profile = self.find_profile(id)?;
        let ProfileSource::Remote { url, .. } = &profile.source else {
            return Ok(None);
        };
        let url = url.clone();
        let raw = self.config_manager.read_profile_yaml(&profile.file_name)?;
        let Some(scope) = tokio::task::spawn_blocking(move || InboundScope::inspect(&raw))
            .await
            .map_err(|_| CoreError::ChannelClosed)??
        else {
            return Ok(None);
        };
        let grant = grant(&url, &scope);
        let allowed = self
            .state_store
            .get_kv_meta(&key(id))?
            .is_some_and(|(value, _)| value == grant);
        Ok(Some(InboundReview {
            profile_id: id.to_owned(),
            grant,
            listeners: scope.listeners,
            tunnels: scope.tunnels,
            allowed,
        }))
    }

    pub(super) async fn set_inbound_grant(
        &mut self,
        review: &InboundReview,
        allow: bool,
    ) -> Result<InboundReview, CoreError> {
        let id = &review.profile_id;
        if self.review_inbounds(id).await?.as_ref() != Some(review) {
            return Err(CoreError::InboundReviewChanged);
        }
        if review.allowed != allow {
            self.replace_grant(id, allow.then_some(&review.grant))
                .await?;
        }
        Ok(InboundReview {
            allowed: allow,
            ..review.clone()
        })
    }

    pub(super) async fn clear_inbound_grant(&mut self, id: &str) -> Result<(), CoreError> {
        self.replace_grant(id, None).await
    }

    async fn replace_grant(&mut self, id: &str, next: Option<&str>) -> Result<(), CoreError> {
        let key = key(id);
        let previous = self.state_store.get_kv_meta(&key)?;
        if previous.as_ref().map(|(value, _)| value.as_str()) == next {
            return Ok(());
        }
        if let Some(value) = next {
            self.state_store.set_kv_meta(&key, value, now_unix_secs())?;
        } else {
            self.state_store.delete_kv_meta(&key)?;
        }
        if self.syncable.active_profile_id.as_deref() == Some(id)
            && self.supervisor.is_running()
            && let Err(err) = self.compile_reload_and_refresh_active(id, None).await
        {
            if let Some((old, time)) = previous {
                self.state_store.set_kv_meta(&key, &old, time)?;
            } else {
                self.state_store.delete_kv_meta(&key)?;
            }
            return Err(err);
        }
        Ok(())
    }
}
