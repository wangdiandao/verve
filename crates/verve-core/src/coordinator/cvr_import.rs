//! Applies a Clash Verge Rev [`CvrImportPlan`] part by part after backing up Verve's data.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use verve_config::{ConfigManager, ProfileEntry, ProfileSource, ProfileUsage};
use verve_kernel::ProxyKernel;

use crate::coordinator::{AppCoordinator, now_unix_secs};
use crate::cvr_import::{
    CvrImportNote, CvrImportPart, CvrImportPlan, CvrImportReport, CvrNetworkPlan,
    CvrPreferencesPlan, MISSING_REMOTE_PLACEHOLDER_YAML, default_cvr_data_dir,
    read_cvr_import_plan,
};
use crate::error::CoreError;
use crate::subscription::generate_profile_id;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Reads `dir` (or CVR's default data directory) into a read-only import plan.
    pub(super) async fn handle_plan_cvr_import(
        &mut self,
        dir: Option<PathBuf>,
    ) -> Result<CvrImportPlan, CoreError> {
        let dir = dir.or_else(default_cvr_data_dir).ok_or_else(|| {
            CoreError::InvalidInput("Clash Verge Rev data directory not found".into())
        })?;
        let current = self.syncable.clone();
        let manager = self.config_manager.clone();
        // Our own running kernel holds the current mixed port; it stays usable after import.
        let own_port = current.mixed_port;
        tokio::task::spawn_blocking(move || {
            let port_free = |port: u16| {
                port == own_port
                    || ["127.0.0.1", "0.0.0.0"]
                        .into_iter()
                        .all(|host| std::net::TcpListener::bind((host, port)).is_ok())
            };
            let existing_yaml =
                |entry: &ProfileEntry| manager.read_profile_yaml(&entry.file_name).ok();
            read_cvr_import_plan(&dir, &current, &port_free, &existing_yaml)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)?
    }

    /// Backs up Verve's data, then applies the selected parts of `plan` independently.
    pub(super) async fn handle_apply_cvr_import(
        &mut self,
        plan: CvrImportPlan,
        parts: BTreeSet<CvrImportPart>,
    ) -> Result<CvrImportReport, CoreError> {
        let manager = self.config_manager.clone();
        let backup_dir = tokio::task::spawn_blocking(move || backup_verve_data(&manager))
            .await
            .map_err(|_| CoreError::ChannelClosed)??;

        let mut report = CvrImportReport {
            backup_dir,
            notes: plan.notes.clone(),
            ..CvrImportReport::default()
        };
        for part in CvrImportPart::ALL {
            if !parts.contains(&part) || !plan.has_part(part) {
                continue;
            }
            let result = match part {
                CvrImportPart::Profiles => self.import_cvr_profiles(&plan, &mut report).await,
                CvrImportPart::GlobalOverrides => self.import_cvr_global_overrides(&plan).await,
                CvrImportPart::Dns => match plan.dns.clone() {
                    Some(dns) => self.handle_update_dns_settings(dns).await,
                    None => Ok(()),
                },
                CvrImportPart::Network => match &plan.network {
                    Some(network) => self.import_cvr_network(network).await,
                    None => Ok(()),
                },
                CvrImportPart::Preferences => match &plan.preferences {
                    Some(prefs) => self.import_cvr_preferences(prefs).await,
                    None => Ok(()),
                },
            };
            match result {
                Ok(()) => report.applied.push(part),
                Err(err) => {
                    tracing::warn!(?part, error = %err, "Clash Verge Rev import part failed");
                    report.failed.push((part, err.to_string()));
                }
            }
        }
        Ok(report)
    }

    async fn import_cvr_profiles(
        &mut self,
        plan: &CvrImportPlan,
        report: &mut CvrImportReport,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        let mut written: Vec<(bool, String)> = Vec::new();
        let mut usages = Vec::new();
        let mut needs_refresh = Vec::new();
        let mut current_id = None;
        let now = now_unix_secs();

        let result = (|| -> Result<(), CoreError> {
            for profile in &plan.profiles {
                let existing: Vec<&str> =
                    candidate.profiles.iter().map(|p| p.id.as_str()).collect();
                let id = generate_profile_id(&profile.name, &existing);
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
            self.spawn_refresh_profile(id.clone(), None);
        }
        report.refreshing_profile_ids = needs_refresh;

        // Follow CVR's current profile only when Verve has none yet.
        if self.syncable.active_profile_id.is_none()
            && let Some(id) = current_id
            && let Err(err) = self.handle_activate_profile(&id).await
        {
            report
                .notes
                .push(CvrImportNote::ActivateFailed(err.to_string()));
        }
        Ok(())
    }

    async fn import_cvr_global_overrides(&mut self, plan: &CvrImportPlan) -> Result<(), CoreError> {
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
        let result = self
            .handle_set_global_overrides_enabled(
                plan.global_merge.as_ref().map(|_| true),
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

    async fn import_cvr_network(&mut self, network: &CvrNetworkPlan) -> Result<(), CoreError> {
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

    async fn import_cvr_preferences(
        &mut self,
        prefs: &CvrPreferencesPlan,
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
/// `backups/cvr-import-<unix-secs>/` directory and returns its path.
fn backup_verve_data(manager: &ConfigManager) -> Result<PathBuf, CoreError> {
    backup_into(manager).map_err(|err| CoreError::Config(err.into()))
}

fn backup_into(manager: &ConfigManager) -> std::io::Result<PathBuf> {
    let backups = manager.backups_dir();
    let mut dir = backups.join(format!("cvr-import-{}", now_unix_secs()));
    let mut suffix = 1;
    while dir.exists() {
        dir = backups.join(format!("cvr-import-{}-{suffix}", now_unix_secs()));
        suffix += 1;
    }
    std::fs::create_dir_all(&dir)?;
    let settings = manager.settings_path();
    if settings.is_file() {
        std::fs::copy(&settings, dir.join("settings.toml"))?;
    }
    copy_dir_files(&manager.profiles_dir(), &dir.join("profiles"))?;
    copy_dir_files(&manager.overrides_dir(), &dir.join("overrides"))?;
    Ok(dir)
}

/// Copies the regular files directly inside `from` into `to` (created on demand).
fn copy_dir_files(from: &Path, to: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(from) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    std::fs::create_dir_all(to)?;
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name()))?;
        }
    }
    Ok(())
}
