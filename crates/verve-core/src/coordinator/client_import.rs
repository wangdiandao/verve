//! Applies a [`ClientImportPlan`] part by part after backing up Verve's data.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use verve_config::{ConfigManager, ProfileEntry, ProfileSource, ProfileUsage};
use verve_kernel::ProxyKernel;
use verve_sync::{LocalSafetySnapshotKind, create_local_safety_snapshot};

use crate::client_import::{
    ClientImportNote, ClientImportPart, ClientImportPlan, ClientImportReport, ClientNetworkPlan,
    ClientPreferencesPlan, ImportClient, MISSING_REMOTE_PLACEHOLDER_YAML, read_client_import_plan,
};
use crate::coordinator::lifecycle::probe_tcp_port_bindable;
use crate::coordinator::{AppCoordinator, now_unix_secs};
use crate::error::CoreError;
use crate::subscription::generate_profile_id;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Reads `dir` (or `client`'s default data directory) into a read-only import plan.
    pub(super) async fn handle_plan_client_import(
        &mut self,
        client: ImportClient,
        dir: Option<PathBuf>,
    ) -> Result<ClientImportPlan, CoreError> {
        let source = dir.or_else(|| client.default_data_dir()).ok_or_else(|| {
            CoreError::InvalidInput(format!(
                "{} data directory not found",
                client.display_name()
            ))
        })?;
        let current = self.syncable.clone();
        let runtime = self.build_runtime_injection_config();
        let manager = self.config_manager.clone();
        // Our own running kernel holds the current mixed port; it stays usable after import.
        let own_port = current.mixed_port;
        tokio::task::spawn_blocking(move || {
            let port_free = |port: u16| {
                port > 0
                    && (port == own_port
                        || probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
                            .is_ok())
            };
            let existing_yaml =
                |entry: &ProfileEntry| manager.read_profile_yaml(&entry.file_name).ok();
            let mut plan =
                read_client_import_plan(client, &source, &current, &port_free, &existing_yaml)?;
            let global = if current.global_merge_enabled {
                super::overrides::read_optional_override(
                    &manager,
                    ConfigManager::GLOBAL_MERGE_FILE,
                )?
            } else {
                None
            };
            plan.review_routing(
                runtime,
                current.effective_quick_rules(None),
                global,
                current.global_script_enabled,
            );
            Ok(plan)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)?
    }

    /// Backs up Verve's data, then applies the selected parts of `plan` independently.
    pub(super) async fn handle_apply_client_import(
        &mut self,
        plan: ClientImportPlan,
        parts: BTreeSet<ClientImportPart>,
    ) -> Result<ClientImportReport, CoreError> {
        let client = plan.client;
        let manager = self.config_manager.clone();
        let backup_dir = tokio::task::spawn_blocking(move || backup_verve_data(&manager, client))
            .await
            .map_err(|_| CoreError::ChannelClosed)??;

        let mut report = ClientImportReport::new(client, backup_dir, plan.notes.clone());
        for part in ClientImportPart::ALL {
            if !parts.contains(&part) || !plan.has_part(part) {
                continue;
            }
            let result = match part {
                ClientImportPart::Profiles => self.import_client_profiles(&plan, &mut report).await,
                ClientImportPart::GlobalOverrides => {
                    self.import_client_global_overrides(&plan).await
                }
                ClientImportPart::Dns => match plan.dns.clone() {
                    Some(dns) => self.handle_update_dns_settings(dns).await,
                    None => Ok(()),
                },
                ClientImportPart::Network => match &plan.network {
                    Some(network) => self.import_client_network(network).await,
                    None => Ok(()),
                },
                ClientImportPart::Preferences => match &plan.preferences {
                    Some(prefs) => self.import_client_preferences(prefs).await,
                    None => Ok(()),
                },
            };
            match result {
                Ok(()) => report.applied.push(part),
                Err(err) => {
                    tracing::warn!(
                        client = client.id(),
                        ?part,
                        error = %err,
                        "client import part failed"
                    );
                    report.failed.push((part, err.to_string()));
                }
            }
        }
        Ok(report)
    }

    async fn import_client_profiles(
        &mut self,
        plan: &ClientImportPlan,
        report: &mut ClientImportReport,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        let mut written: Vec<(bool, String)> = Vec::new();
        let mut usages = Vec::new();
        let mut needs_refresh = Vec::new();
        let mut imported_ids = std::collections::HashMap::new();
        let mut current_id = None;
        let now = now_unix_secs();

        let result = (|| -> Result<(), CoreError> {
            for profile in &plan.profiles {
                let existing: Vec<&str> =
                    candidate.profiles.iter().map(|p| p.id.as_str()).collect();
                let id = generate_profile_id(&profile.name, &existing);
                imported_ids.insert(profile.source_id.as_str(), id.clone());
                let file_name = format!("{id}.yaml");
                let yaml = profile
                    .yaml
                    .as_deref()
                    .unwrap_or(MISSING_REMOTE_PLACEHOLDER_YAML);
                self.config_manager.write_profile_yaml(&file_name, yaml)?;
                written.push((true, file_name.clone()));

                let merge_file_name = match &profile.merge_yaml {
                    Some(merge) => {
                        let name = format!("{id}.merge.yaml");
                        self.config_manager.write_override_file(&name, merge)?;
                        written.push((false, name.clone()));
                        Some(name)
                    }
                    None => None,
                };
                let script_file_name = match &profile.script {
                    Some(script) => {
                        let name = format!("{id}.script.js");
                        self.config_manager.write_override_file(&name, script)?;
                        written.push((false, name.clone()));
                        Some(name)
                    }
                    None => None,
                };

                candidate.profiles.push(ProfileEntry {
                    id: id.clone(),
                    name: profile.name.clone(),
                    source: profile.source.clone(),
                    file_name,
                    merge_file_name,
                    script_file_name,
                });
                if profile.web_page_url.is_some() {
                    candidate.set_profile_web_page_url(&id, profile.web_page_url.clone());
                }
                if matches!(profile.source, ProfileSource::Remote { .. }) {
                    if profile.yaml.is_none() {
                        needs_refresh.push(id.clone());
                    } else {
                        let (upload, download, total, expire) = profile.usage.unwrap_or_default();
                        usages.push(ProfileUsage {
                            profile_id: id.clone(),
                            upload_bytes: upload,
                            download_bytes: download,
                            total_bytes: total,
                            expire_unix_secs: expire,
                            updated_at_unix_secs: profile.updated_at_unix_secs.unwrap_or(now),
                        });
                    }
                }
                if profile.current {
                    current_id = Some(id.clone());
                }
                report.imported_profiles.push(profile.name.clone());
            }
            for composition in plan.compositions.iter().filter(|c| c.selected) {
                let invalid = || {
                    CoreError::InvalidInput(format!(
                        "invalid FlClash composition {}",
                        composition.id
                    ))
                };
                if plan.client != crate::ImportClient::FlClash
                    || composition.bindings.is_empty()
                    || !composition.verify(&plan.profiles)
                {
                    return Err(invalid());
                }
                let mut bindings = composition.bindings.clone();
                for source in &mut bindings {
                    source.profile_id = imported_ids
                        .get(source.profile_id.as_str())
                        .cloned()
                        .ok_or_else(invalid)?;
                }
                let existing: Vec<_> = candidate.profiles.iter().map(|p| p.id.as_str()).collect();
                let id = generate_profile_id(&composition.name, &existing);
                let file_name = format!("{id}.yaml");
                self.config_manager
                    .write_profile_yaml(&file_name, &composition.yaml)?;
                written.push((true, file_name.clone()));
                candidate.profiles.push(ProfileEntry {
                    id: id.clone(),
                    name: composition.name.clone(),
                    source: ProfileSource::Local,
                    file_name,
                    merge_file_name: None,
                    script_file_name: None,
                });
                candidate.profile_node_sources.insert(id, bindings);
                report.imported_profiles.push(composition.name.clone());
            }
            candidate.normalize_and_validate()?;
            self.config_manager.save_syncable(&candidate)?;
            Ok(())
        })();

        if let Err(err) = result {
            for (is_profile, name) in written {
                let path = if is_profile {
                    self.config_manager.profile_file_path(&name)
                } else {
                    self.config_manager.override_file_path(&name)
                };
                if let Ok(path) = path {
                    let _ = std::fs::remove_file(path);
                }
            }
            report.imported_profiles.clear();
            return Err(err);
        }

        report.notes.retain(|note| !plan.replaces_skip_note(note));
        self.syncable = candidate;
        for usage in &usages {
            if let Err(err) = self.state_store.upsert_profile_usage(usage) {
                tracing::warn!(error = %err, "failed to record imported profile usage");
            }
        }
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            for usage in usages {
                profiles.usages.insert(usage.profile_id.clone(), usage);
            }
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        for id in &needs_refresh {
            self.spawn_refresh_profile(id.clone(), None, super::profiles::RefreshTrigger::Explicit);
        }
        report.refreshing_profile_ids = needs_refresh;

        // Follow the source client's active profile only when Verve has none yet.
        if self.syncable.active_profile_id.is_none()
            && let Some(id) = current_id
            && let Err(err) = self.handle_activate_profile(&id).await
        {
            report
                .notes
                .push(ClientImportNote::ActivateFailed(err.to_string()));
        }
        Ok(())
    }

    async fn import_client_global_overrides(
        &mut self,
        plan: &ClientImportPlan,
    ) -> Result<(), CoreError> {
        let files = [
            (
                ConfigManager::GLOBAL_MERGE_FILE,
                plan.global_merge.as_deref(),
            ),
            (
                ConfigManager::GLOBAL_SCRIPT_FILE,
                plan.global_script.as_deref(),
            ),
        ];
        let mut previous = Vec::new();
        for (file, content) in files {
            let Some(content) = content else { continue };
            previous.push((file, self.config_manager.read_override_file(file).ok()));
            self.config_manager.write_override_file(file, content)?;
        }
        // CFW Mixin's enabled switch lives in Chromium LevelDB and uses shallow replacement, so
        // keep Global Merge disabled after import until the user reviews and enables it.
        let auto_enable_merge = plan.client != ImportClient::ClashForWindows;
        let result = self
            .handle_set_global_overrides_enabled(
                plan.global_merge.as_ref().map(|_| auto_enable_merge),
                plan.global_script.as_ref().map(|_| true),
            )
            .await;
        if result.is_err() {
            // The enable flags were rolled back; restore the previous files too.
            for (file, content) in previous {
                match content {
                    Some(text) => {
                        let _ = self.config_manager.write_override_file(file, &text);
                    }
                    None => {
                        let _ = self.config_manager.remove_override_file(file);
                    }
                }
            }
        }
        result
    }

    async fn import_client_network(
        &mut self,
        network: &ClientNetworkPlan,
    ) -> Result<(), CoreError> {
        self.handle_update_network_settings(
            network.mixed_port,
            network.allow_lan,
            network.ipv6,
            network.system_proxy_bypass.clone(),
        )
        .await?;
        self.handle_update_sysproxy_policy(
            Some(network.use_default_bypass),
            Some(network.sysproxy_guard_enabled),
            Some(network.sysproxy_guard_interval_secs),
            None,
        )
        .await?;
        let interface = self.local.tun_interface_name.clone();
        self.handle_update_tun_settings(network.tun.clone(), interface)
            .await
    }

    async fn import_client_preferences(
        &mut self,
        prefs: &ClientPreferencesPlan,
    ) -> Result<(), CoreError> {
        if let Some(mode) = &prefs.theme_mode {
            self.handle_set_theme_mode(mode.clone())?;
        }
        if let Some(locale) = &prefs.locale {
            self.handle_set_locale(locale.clone())?;
        }
        if let Some(seed) = prefs.theme_seed_color {
            self.handle_set_theme_seed_color(Some(seed))?;
        }
        if let Some(kernel) = &prefs.kernel {
            self.handle_update_kernel_settings(
                kernel.log_level.clone(),
                kernel.unified_delay,
                kernel.auto_close_connections,
                kernel.default_delay_test_url.clone(),
                kernel.default_delay_test_timeout_ms,
            )
            .await?;
            if let Some(tcp_concurrent) = kernel.tcp_concurrent {
                self.handle_set_tcp_concurrent(tcp_concurrent).await?;
            }
            if let Some(sniffer_mode) = kernel.sniffer_mode {
                self.handle_set_sniffer_mode(sniffer_mode).await?;
            }
            if let Some(ref find_process_mode) = kernel.find_process_mode {
                self.handle_set_find_process_mode(find_process_mode.clone())
                    .await?;
            }
        }
        if let Some(hotkeys) = &prefs.hotkeys {
            let sync = self.handle_update_hotkeys(hotkeys.clone())?;
            if !sync.is_ok() {
                tracing::warn!(errors = ?sync.errors, "some imported hotkeys could not be registered");
            }
        }
        Ok(())
    }
}

/// Copies `settings.toml`, `profiles/`, and `overrides/` into a new
/// `backups/import-<client.id()>-<unix-secs>/` safety snapshot directory (pruning older
/// `import-*` snapshots beyond `KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND`) and returns its path.
fn backup_verve_data(manager: &ConfigManager, client: ImportClient) -> Result<PathBuf, CoreError> {
    let snapshot =
        create_local_safety_snapshot(manager, LocalSafetySnapshotKind::Import, Some(client.id()))?;
    Ok(manager.backups_dir().join(snapshot.id))
}
