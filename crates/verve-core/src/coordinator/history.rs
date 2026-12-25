//! Device-local subscription rollback and reconciliation of interrupted source writes.

use std::collections::BTreeSet;
use std::io::ErrorKind;

use verve_config::{
    ConfigError, ConfigManager, ProfileEntry, ProfileSource, StateStore, SubscriptionHistory,
    SyncableConfig,
};
use verve_kernel::ProxyKernel;

use super::profiles::{sha256_hex, url_sha256_hex};
use super::{AppCoordinator, now_unix_secs};
use crate::{CoreError, subscription::validate_profile_yaml};

fn source_hash(profile: &ProfileEntry) -> Result<String, CoreError> {
    match &profile.source {
        ProfileSource::Remote { url, .. } => Ok(url_sha256_hex(url)),
        ProfileSource::Local => Err(CoreError::InvalidInput(
            "History requires a remote profile".into(),
        )),
    }
}

fn current_file(
    manager: &ConfigManager,
    profile: &ProfileEntry,
) -> Result<Option<String>, ConfigError> {
    match manager.read_profile_yaml(&profile.file_name) {
        Ok(yaml) => Ok(Some(yaml)),
        Err(ConfigError::Io(e)) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Only undo our own unconfirmed replacement. An external editor or backup restore
/// may have supplied a newer file while Verve was stopped.
pub(super) fn reconcile(
    manager: &ConfigManager,
    state: &StateStore,
    config: &SyncableConfig,
) -> Result<BTreeSet<String>, CoreError> {
    let mut paused = BTreeSet::new();
    for (id, source) in state.subscription_sources()? {
        let Some(profile) = config
            .profiles
            .iter()
            .find(|entry| entry.id == id && matches!(&entry.source, ProfileSource::Remote { .. }))
        else {
            state.clear_subscription_history(&id)?;
            continue;
        };
        let current = source_hash(profile)?;
        if current != source {
            state.change_subscription_source(&id, &current)?;
            continue;
        }
        if let Some((candidate, previous)) = state.pending_subscription_write(&id)? {
            if current_file(manager, profile)?.is_none_or(|yaml| sha256_hex(&yaml) == candidate) {
                manager.write_profile_yaml(&profile.file_name, &previous)?;
            }
            state.abort_subscription_write(&id, true)?;
        }
        if state.subscription_paused(&id)? {
            paused.insert(id);
        }
    }
    Ok(paused)
}

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) fn list_subscription_history(
        &self,
        id: &str,
    ) -> Result<SubscriptionHistory, CoreError> {
        let source = source_hash(self.find_profile(id)?)?;
        Ok(self.state_store.subscription_history(id, &source)?)
    }

    pub(super) async fn restore_subscription_revision(
        &mut self,
        id: &str,
        revision: i64,
    ) -> Result<(), CoreError> {
        if self.in_flight_profile_refreshes.contains_key(id) {
            return Err(CoreError::InvalidInput(
                "A subscription update is already in progress".into(),
            ));
        }
        let profile = self.find_profile(id)?.clone();
        let raw = self
            .state_store
            .subscription_revision(id, &source_hash(&profile)?, revision)?;
        validate_profile_yaml(&raw)?;
        self.replace_subscription_source(&profile, &raw, true, None)
            .await?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.paused_subscription_ids.insert(id.to_owned());
            profiles.refresh_failures.remove(id);
            profiles.last_fetch_diagnostics.remove(id);
        });
        Ok(())
    }

    /// The coordinator serializes the entire replacement, including explicit restores.
    pub(super) async fn replace_subscription_source(
        &mut self,
        profile: &ProfileEntry,
        raw: &str,
        restored: bool,
        prepared: Option<verve_compiler::CompileReport>,
    ) -> Result<(), CoreError> {
        let id = &profile.id;
        let previous = current_file(&self.config_manager, profile)?;
        let changed = previous.as_deref() != Some(raw);
        let token = match previous.as_deref() {
            Some(old) if changed => Some(self.state_store.begin_subscription_write(
                id,
                &source_hash(profile)?,
                old,
                &sha256_hex(raw),
                now_unix_secs(),
            )?),
            _ => None,
        };
        let live =
            self.syncable.active_profile_id.as_deref() == Some(id) && self.supervisor.is_running();
        let mut applied = None;
        let result = async {
            if changed {
                self.config_manager
                    .write_profile_yaml(&profile.file_name, raw)?;
                self.refresh_dependents(id, &mut applied).await?;
            }
            if live {
                self.apply_refreshed_profile(id, prepared, raw).await?;
                applied = Some(id.clone());
            } else if restored || self.syncable.profile_node_sources.contains_key(id) {
                self.preflight_compile_profile(id).await?;
            }
            self.state_store
                .finish_subscription_write(id, token, restored)?;
            Ok::<(), CoreError>(())
        }
        .await;

        if let Err(error) = result {
            if changed {
                if let Some(old) = previous {
                    self.config_manager
                        .write_profile_yaml(&profile.file_name, &old)?;
                } else {
                    let path = self.config_manager.profile_path(&profile.file_name)?;
                    if path.is_file() {
                        std::fs::remove_file(path).map_err(ConfigError::Io)?;
                    }
                }
                if let Some(target) = applied {
                    self.compile_reload_and_refresh_active(&target, None)
                        .await?;
                }
                if token.is_some() {
                    self.state_store.abort_subscription_write(id, false)?;
                }
            }
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_only_reverts_the_unconfirmed_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(dir.path()).unwrap();
        let db = manager.open_state_store().unwrap();
        let mut config = SyncableConfig::default();
        let url = "https://example.test/profile";
        config.profiles.push(ProfileEntry {
            id: "remote".into(),
            name: "Remote".into(),
            file_name: "remote.yaml".into(),
            merge_file_name: None,
            script_file_name: None,
            source: ProfileSource::Remote {
                url: url.into(),
                update_interval_mins: None,
                use_proxy: false,
                user_agent: None,
                timeout_secs: None,
                accept_invalid_certs: false,
            },
        });
        for (on_disk, expected) in [
            ("candidate", "working"),
            ("external edit", "external edit"),
            ("working", "working"),
        ] {
            db.begin_subscription_write(
                "remote",
                &url_sha256_hex(url),
                "working",
                &sha256_hex("candidate"),
                1,
            )
            .unwrap();
            manager.write_profile_yaml("remote.yaml", on_disk).unwrap();
            reconcile(&manager, &db, &config).unwrap();
            assert_eq!(manager.read_profile_yaml("remote.yaml").unwrap(), expected);
            assert!(db.pending_subscription_write("remote").unwrap().is_none());
            assert!(
                db.subscription_history("remote", &url_sha256_hex(url))
                    .unwrap()
                    .revisions
                    .is_empty()
            );
        }
    }
}
