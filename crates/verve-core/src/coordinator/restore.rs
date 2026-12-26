//! Single-use backup previews. Network requests and compilation run outside the coordinator loop.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use verve_compiler::{CompileContext, CompilerPipeline, InboundPolicy};
use verve_config::{ConfigManager, StateStore};
use verve_kernel::{ControlEndpoint, ProxyKernel};
use verve_sync::{PreparedRestore, RestoreChanges, SyncError};

use super::{
    AppCoordinator, InternalEvent, maintenance::resolve_backup_passphrase,
    overrides::runtime_for_config,
};
use crate::CoreError;

/// Encrypted archive location selected in the backup UI.
#[derive(Debug)]
pub enum RestoreSource {
    /// A local encrypted archive.
    Local(PathBuf),
    /// Snapshot ID in the configured WebDAV backend.
    WebDav(String),
}

/// A validated archive and a guard against intervening edits. Only the comparison is public.
pub struct RestorePreview {
    prepared: Box<PreparedRestore>,
    compiler: Arc<CompilerPipeline>,
    settings_revision: u64,
    profiles_revision: u64,
    policies: Vec<InboundPolicy>,
    created: Instant,
}

impl std::fmt::Debug for RestorePreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestorePreview").finish_non_exhaustive()
    }
}

impl RestorePreview {
    /// Changes that confirmation will apply to the current configuration.
    pub fn changes(&self) -> &RestoreChanges {
        self.prepared.changes()
    }
}

fn compile_profiles(
    archive: &PreparedRestore,
    store: &StateStore,
    compiler: &CompilerPipeline,
    endpoint: ControlEndpoint,
    interface_name: Option<String>,
) -> Result<Vec<InboundPolicy>, CoreError> {
    let config = archive.settings();
    let runtime = runtime_for_config(config, endpoint, interface_name);
    let read = |name: Option<&str>| -> Result<Option<String>, SyncError> {
        name.map(|file| archive.override_text(file))
            .transpose()
            .map(|text| text.flatten().map(str::to_owned))
    };
    let mut context = CompileContext {
        inbound_policy: Default::default(),
        profile_name: String::new(),
        profile_merge_yaml: None,
        profile_script: None,
        global_merge_yaml: read(
            config
                .global_merge_enabled
                .then_some(ConfigManager::GLOBAL_MERGE_FILE),
        )?,
        global_script: read(
            config
                .global_script_enabled
                .then_some(ConfigManager::GLOBAL_SCRIPT_FILE),
        )?,
        quick_rules: Vec::new(),
        runtime,
    };
    let mut policies = Vec::with_capacity(config.profiles.len());
    for profile in &config.profiles {
        context.inbound_policy = super::inbounds::policy_for_profile(store, profile)?;
        policies.push(context.inbound_policy.clone());
        context.quick_rules = config.rule_library.resolve(config, &profile.id);
        context.profile_name.clone_from(&profile.name);
        context.profile_merge_yaml = read(profile.merge_file_name.as_deref())?;
        context.profile_script = read(profile.script_file_name.as_deref())?;
        let sources = super::composition::Sources::load(config, &profile.id, |name| {
            Ok(archive.profile(name)?.to_owned())
        })?;
        let yaml = sources.render(&profile.id, archive.profile(&profile.file_name)?)?;
        compiler.compile_to_yaml(&yaml, &context)?;
    }
    Ok(policies)
}

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) fn spawn_backup_preview(
        &mut self,
        source: RestoreSource,
        passphrase: Option<String>,
        reply: oneshot::Sender<Result<RestorePreview, CoreError>>,
    ) {
        if self.webdav_backup_in_flight || self.webdav_restore_in_flight {
            let _ = reply.send(Err(CoreError::InvalidInput(
                "a backup or restore is already in progress".into(),
            )));
            return;
        }
        let remote = match source {
            RestoreSource::Local(_) => None,
            RestoreSource::WebDav(_) => match self.resolve_backup_backend() {
                Ok(backend) => Some(backend),
                Err(err) => {
                    let _ = reply.send(Err(err));
                    return;
                }
            },
        };
        let saved = if remote.is_some() {
            self.local.webdav.backup_passphrase.as_str()
        } else {
            ""
        };
        let passphrase = match resolve_backup_passphrase(passphrase.as_deref(), saved) {
            Ok(value) => value,
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };
        let manager = self.config_manager.clone();
        let compiler = Arc::clone(&self.compiler);
        let snapshot = self.snapshots.snapshot();
        let settings_revision = snapshot.settings.revision;
        let profiles_revision = snapshot.profiles.revision;
        let endpoint = self.config.control_endpoint.clone();
        let interface_name = self.local.tun_interface_name.clone();
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        self.webdav_restore_in_flight = true;
        tokio::spawn(async move {
            let prepare = async {
                let bytes = match (&source, remote) {
                    (RestoreSource::WebDav(id), Some(backend)) => {
                        Some(backend.pull_snapshot_boxed(id).await?)
                    }
                    _ => None,
                };
                tokio::task::spawn_blocking(move || {
                    let prepared = match (source, bytes) {
                        (RestoreSource::Local(path), _) => {
                            PreparedRestore::from_file(&manager, &path, &passphrase)?
                        }
                        (RestoreSource::WebDav(_), Some(data)) => {
                            PreparedRestore::from_bytes(&manager, &data, &passphrase)?
                        }
                        _ => return Err(CoreError::ChannelClosed),
                    };
                    let policies = compile_profiles(
                        &prepared,
                        &manager.open_state_store()?,
                        &compiler,
                        endpoint,
                        interface_name,
                    )?;
                    Ok(RestorePreview {
                        prepared: Box::new(prepared),
                        policies,
                        compiler,
                        settings_revision,
                        profiles_revision,
                        created: Instant::now(),
                    })
                })
                .await
                .map_err(|_| CoreError::ChannelClosed)?
            };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                result = prepare => result,
            };
            let _ = tx.send(InternalEvent::BackupPreviewReady { result, reply });
        });
    }

    pub(super) async fn apply_backup_preview(
        &mut self,
        preview: RestorePreview,
    ) -> Result<(), CoreError> {
        let snapshot = self.snapshots.snapshot();
        if self.webdav_restore_in_flight
            || self.webdav_backup_in_flight
            || !self.in_flight_profile_refreshes.is_empty()
            || !Arc::ptr_eq(&preview.compiler, &self.compiler)
            || preview.created.elapsed() > Duration::from_secs(600)
            || preview.settings_revision != snapshot.settings.revision
            || preview.profiles_revision != snapshot.profiles.revision
        {
            return Err(SyncError::StaleRestore.into());
        }
        for (profile, policy) in preview
            .prepared
            .settings()
            .profiles
            .iter()
            .zip(&preview.policies)
        {
            if self.inbound_policy(profile)? != *policy {
                return Err(SyncError::StaleRestore.into());
            }
        }
        let manager = self.config_manager.clone();
        let (restored, safety) =
            tokio::task::spawn_blocking(move || preview.prepared.commit(&manager))
                .await
                .map_err(|_| CoreError::ChannelClosed)??;
        let undo_id = safety.id.clone();
        self.snapshots
            .publish_runtime(|runtime| runtime.latest_undo_restore_snapshot = Some(safety));
        if let Err(err) = self.apply_restored_syncable(restored).await {
            self.handle_restore_local_safety_snapshot(undo_id).await?;
            return Err(err);
        }
        Ok(())
    }
}
