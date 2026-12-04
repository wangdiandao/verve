//! Profile registry, non-blocking remote subscription import/refresh, and profile activation.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;
use verve_compiler::CommittedConfig;
use verve_config::{ProfileEntry, ProfileSource, ProfileUsage};
use verve_kernel::ProxyKernel;

use crate::commands::{BatchRefreshResult, ProfileCommand};
use crate::coordinator::{
    AppCoordinator, InternalEvent, now_unix_secs, parse_proxy_mode, send_reply,
};
use crate::error::CoreError;
use crate::snapshot::ProfileRefreshFailure;
use crate::subscription::{
    FetchOptions, FetchedSubscriptionDetails, SubscriptionFetcher, generate_profile_id,
    infer_profile_name, is_supported_http_url, parse_deep_link_import_url, validate_profile_yaml,
};

/// First retry delay after a failed scheduled subscription refresh.
const REFRESH_RETRY_BASE_SECS: i64 = 5 * 60;

/// Retry delay after `consecutive_failures` failed scheduled refreshes: exponential from
/// [`REFRESH_RETRY_BASE_SECS`] (5, 10, 20, 40 min, ...) capped at the profile's own interval so
/// a failing subscription is never polled more often than every 5 minutes nor less often than
/// its regular schedule.
pub(super) fn refresh_retry_delay_secs(consecutive_failures: u32, interval_secs: i64) -> i64 {
    let exponent = consecutive_failures.saturating_sub(1).min(16);
    REFRESH_RETRY_BASE_SECS
        .saturating_mul(1_i64 << exponent)
        .min(interval_secs.max(REFRESH_RETRY_BASE_SECS))
}

/// Returns only the host of a subscription URL for logging; subscription URLs embed access
/// tokens in their path/query and must not be written to log files.
fn log_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
}

/// Fetches `url` honouring `options.use_proxy`, falling back between the local Mihomo proxy and
/// a direct connection (mirroring Clash Verge Rev's self-proxy/direct retry):
///
/// - `use_proxy` while the kernel is not running: fetch directly (the local port is dead).
/// - `use_proxy` and the proxied fetch fails: retry directly.
/// - direct fetch fails while the kernel is running: retry through the local proxy so
///   GFW-blocked subscription URLs still update.
pub(super) async fn fetch_with_route_fallback(
    fetcher: &dyn SubscriptionFetcher,
    url: &str,
    options: &FetchOptions,
    running_proxy_port: Option<u16>,
) -> Result<FetchedSubscriptionDetails, CoreError> {
    let retryable =
        |err: &CoreError| !matches!(err, CoreError::InvalidInput(_) | CoreError::ChannelClosed);

    if options.use_proxy {
        let Some(proxy_port) = running_proxy_port else {
            tracing::info!(
                host = %log_host(url),
                "subscription is set to use the local proxy but the kernel is not running; fetching directly"
            );
            let direct = FetchOptions {
                use_proxy: false,
                ..options.clone()
            };
            return fetcher.fetch_detailed_with_options(url, &direct).await;
        };
        let proxied = FetchOptions {
            proxy_port,
            ..options.clone()
        };
        return match fetcher.fetch_detailed_with_options(url, &proxied).await {
            Err(err) if retryable(&err) => {
                tracing::warn!(
                    host = %log_host(url),
                    proxy_port,
                    error = %err,
                    "subscription fetch via local proxy failed; retrying directly"
                );
                let direct = FetchOptions {
                    use_proxy: false,
                    ..options.clone()
                };
                fetcher.fetch_detailed_with_options(url, &direct).await
            }
            other => other,
        };
    }

    match fetcher.fetch_detailed_with_options(url, options).await {
        Err(err) if retryable(&err) && running_proxy_port.is_some() => {
            let proxy_port = running_proxy_port.unwrap_or(options.proxy_port);
            tracing::info!(
                host = %log_host(url),
                proxy_port,
                direct_error = %err,
                "direct subscription fetch failed while kernel is running; retrying via local proxy"
            );
            let proxied = FetchOptions {
                use_proxy: true,
                proxy_port,
                ..options.clone()
            };
            fetcher.fetch_detailed_with_options(url, &proxied).await
        }
        other => other,
    }
}

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn dispatch_profile_command(&mut self, command: ProfileCommand) {
        match command {
            ProfileCommand::ImportLocalProfile {
                id,
                name,
                raw_yaml,
                merge_yaml,
                reply,
            } => {
                let res = self.handle_import_local_profile(id, name, raw_yaml, merge_yaml);
                send_reply("import_local_profile", reply, res);
            }
            ProfileCommand::ImportRemoteProfile { url, name, reply } => {
                self.spawn_import_remote_profile(url, name, reply);
            }
            ProfileCommand::ImportDeepLink {
                deep_link_url,
                reply,
            } => match parse_deep_link_import_url(&deep_link_url) {
                Ok(parsed) => self.spawn_import_remote_profile(parsed.url, parsed.name, reply),
                Err(err) => send_reply("import_deep_link", reply, Err(err)),
            },
            ProfileCommand::RefreshProfile { profile_id, reply } => {
                self.spawn_refresh_profile(profile_id, reply);
            }
            ProfileCommand::RefreshAllProfiles { reply } => {
                self.spawn_refresh_all_profiles(reply);
            }
            ProfileCommand::UpdateProfileMeta {
                profile_id,
                name,
                url,
                update_interval_mins,
                use_proxy,
                user_agent,
                timeout_secs,
                reply,
            } => {
                let res = self.handle_update_profile_meta(
                    &profile_id,
                    name,
                    url,
                    update_interval_mins,
                    use_proxy,
                    user_agent,
                    timeout_secs,
                );
                send_reply("update_profile_meta", reply, res);
            }
            ProfileCommand::ReadOverrideContent { target, reply } => {
                let res = self.handle_read_override_content(&target);
                send_reply("read_override_content", reply, res);
            }
            ProfileCommand::SaveOverrideContent {
                target,
                content,
                reply,
            } => {
                let res = self.handle_save_override_content(target, content).await;
                send_reply("save_override_content", reply, res);
            }
            ProfileCommand::PreviewCompile {
                profile_id,
                draft,
                reply,
            } => {
                let res = self.handle_preview_compile(profile_id, draft).await;
                send_reply("preview_compile", reply, res);
            }
            ProfileCommand::SetGlobalOverridesEnabled {
                merge_enabled,
                script_enabled,
                reply,
            } => {
                let res = self
                    .handle_set_global_overrides_enabled(merge_enabled, script_enabled)
                    .await;
                send_reply("set_global_overrides_enabled", reply, res);
            }
            ProfileCommand::ResolveOverrideFilePath { target, reply } => {
                let res = self.handle_resolve_override_file_path(&target);
                send_reply("resolve_override_file_path", reply, res);
            }
            ProfileCommand::AddQuickRule { rule, reply } => {
                let res = self.handle_add_quick_rule(rule).await;
                send_reply("add_quick_rule", reply, res);
            }
            ProfileCommand::RemoveQuickRule { rule, reply } => {
                let res = self.handle_remove_quick_rule(rule).await;
                send_reply("remove_quick_rule", reply, res);
            }
            ProfileCommand::DeleteProfile { profile_id, reply } => {
                let res = self.handle_delete_profile(&profile_id).await;
                send_reply("delete_profile", reply, res);
            }
            ProfileCommand::ReorderProfiles { ordered_ids, reply } => {
                let res = self.handle_reorder_profiles(ordered_ids);
                send_reply("reorder_profiles", reply, res);
            }
            ProfileCommand::ActivateProfile { profile_id, reply } => {
                let res = self.handle_activate_profile(&profile_id).await;
                send_reply("activate_profile", reply, res);
            }
        }
    }
    /// Schedules non-blocking refreshes for all remote profiles whose auto-update interval is due.
    pub(super) fn schedule_due_profile_updates(&mut self) {
        let now = now_unix_secs();
        let active_refreshes = self
            .snapshots
            .snapshot()
            .profiles
            .refreshing_profile_ids
            .clone();

        let failures = self.snapshots.snapshot().profiles.refresh_failures.clone();

        let due_ids: Vec<String> = self
            .syncable
            .profiles
            .iter()
            .filter(|profile| !active_refreshes.contains(&profile.id))
            .filter_map(|profile| match profile.source {
                ProfileSource::Remote {
                    update_interval_mins: Some(mins),
                    ..
                } if mins > 0 => {
                    let interval_secs = i64::from(mins).saturating_mul(60);
                    // A recorded failure means the last attempt is newer than the last success:
                    // wait out the exponential backoff instead of re-fetching every tick.
                    let is_due = if let Some(failure) = failures.get(&profile.id) {
                        now.saturating_sub(failure.failed_at_unix_secs)
                            >= refresh_retry_delay_secs(failure.consecutive_failures, interval_secs)
                    } else {
                        let last_updated = self
                            .state_store
                            .get_profile_usage(&profile.id)
                            .ok()
                            .flatten()
                            .map(|u| u.updated_at_unix_secs);
                        match last_updated {
                            Some(ts) => now.saturating_sub(ts) >= interval_secs,
                            None => true,
                        }
                    };
                    is_due.then(|| profile.id.clone())
                }
                _ => None,
            })
            .collect();

        for profile_id in due_ids {
            self.spawn_refresh_profile(profile_id, None);
        }
    }

    pub(super) fn handle_import_local_profile(
        &mut self,
        id: String,
        name: String,
        raw_yaml: String,
        merge_yaml: Option<String>,
    ) -> Result<ProfileEntry, CoreError> {
        let file_name = format!("{id}.yaml");
        let merge_file_name = merge_yaml.as_ref().map(|_| format!("{id}.merge.yaml"));

        let _ = self.config_manager.profile_path(&file_name)?;
        if let Some(ref mf) = merge_file_name {
            let _ = self.config_manager.override_path(mf)?;
        }

        let existing_script = self
            .syncable
            .profiles
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.script_file_name.clone());

        let entry = ProfileEntry {
            id: id.clone(),
            name,
            source: ProfileSource::Local,
            file_name: file_name.clone(),
            merge_file_name: merge_file_name.clone(),
            script_file_name: existing_script,
        };

        let mut candidate_syncable = self.syncable.clone();
        if let Some(slot) = candidate_syncable.profiles.iter_mut().find(|p| p.id == id) {
            *slot = entry.clone();
        } else {
            candidate_syncable.profiles.push(entry.clone());
        }
        candidate_syncable.normalize_and_validate()?;

        self.config_manager
            .write_profile_yaml(&file_name, &raw_yaml)?;
        if let (Some(mf), Some(merge)) = (merge_file_name.as_deref(), merge_yaml.as_deref()) {
            self.config_manager.write_override_file(mf, merge)?;
        }

        self.syncable = candidate_syncable;
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(entry)
    }

    /// Spawns remote subscription fetch off the coordinator actor loop so commands remain responsive.
    pub(super) fn spawn_import_remote_profile(
        &self,
        url: String,
        name: Option<String>,
        reply: Option<oneshot::Sender<Result<ProfileEntry, CoreError>>>,
    ) {
        let trimmed_url = url.trim().to_owned();
        if trimmed_url.is_empty() {
            send_reply(
                "import_remote_profile",
                reply,
                Err(CoreError::InvalidInput(
                    "subscription URL must not be empty".into(),
                )),
            );
            return;
        }

        let fetcher = Arc::clone(&self.subscription_fetcher);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        let fallback_proxy_port = self
            .supervisor
            .is_running()
            .then_some(self.syncable.mixed_port);

        tokio::spawn(async move {
            // Direct first; retried via `http://127.0.0.1:<mixed_port>` when the kernel is
            // running so GFW-blocked subscription URLs still import cleanly.
            let direct_options = FetchOptions::default();
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = fetch_with_route_fallback(
                    fetcher.as_ref(),
                    &trimmed_url,
                    &direct_options,
                    fallback_proxy_port,
                ) => res,
            };

            let _ = tx.send(InternalEvent::ImportRemote {
                url: trimmed_url,
                name,
                result,
                reply,
            });
        });
    }

    pub(super) fn commit_imported_remote_profile(
        &mut self,
        trimmed_url: String,
        name: Option<String>,
        fetched: Result<FetchedSubscriptionDetails, CoreError>,
    ) -> Result<ProfileEntry, CoreError> {
        let details = fetched?;
        let fetched = details.subscription;
        validate_profile_yaml(&fetched.raw_yaml)?;

        let resolved_name = name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .or(fetched.suggested_name)
            .or_else(|| infer_profile_name(&trimmed_url, None, None))
            .unwrap_or_else(|| "Subscription".to_owned());

        let existing_ids: Vec<&str> = self
            .syncable
            .profiles
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        let id = generate_profile_id(&resolved_name, &existing_ids);
        let file_name = format!("{id}.yaml");
        let _ = self.config_manager.profile_path(&file_name)?;

        let entry = ProfileEntry {
            id: id.clone(),
            name: resolved_name,
            source: ProfileSource::Remote {
                url: trimmed_url,
                update_interval_mins: details.update_interval_mins,
                use_proxy: false,
                user_agent: None,
                timeout_secs: None,
            },
            file_name: file_name.clone(),
            merge_file_name: None,
            script_file_name: None,
        };

        let mut candidate_syncable = self.syncable.clone();
        candidate_syncable.profiles.push(entry.clone());
        if details.web_page_url.is_some() {
            candidate_syncable.set_profile_web_page_url(&id, details.web_page_url);
        }
        candidate_syncable.normalize_and_validate()?;

        self.config_manager
            .write_profile_yaml(&file_name, &fetched.raw_yaml)?;

        self.syncable = candidate_syncable;
        self.config_manager.save_syncable(&self.syncable)?;

        let now = now_unix_secs();
        let usage_record = if let Some(usage) = fetched.usage {
            let record = ProfileUsage {
                profile_id: id.clone(),
                upload_bytes: usage.upload_bytes,
                download_bytes: usage.download_bytes,
                total_bytes: usage.total_bytes,
                expire_unix_secs: usage.expire_unix_secs,
                updated_at_unix_secs: now,
            };
            self.state_store.upsert_profile_usage(&record)?;
            record
        } else {
            self.state_store.touch_profile_updated_at(&id, now)?
        };

        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles
                .usages
                .insert(usage_record.profile_id.clone(), usage_record);
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(entry)
    }

    /// Spawns a single remote profile refresh off `run_loop`.
    pub(super) fn spawn_refresh_profile(
        &mut self,
        profile_id: String,
        reply: Option<oneshot::Sender<Result<ProfileEntry, CoreError>>>,
    ) {
        let (url, fetch_options) = match self.prepare_remote_fetch_options(&profile_id) {
            Ok(pair) => pair,
            Err(err) => {
                send_reply("refresh_profile", reply, Err(err));
                return;
            }
        };

        self.snapshots.publish_profiles(|profiles| {
            profiles.refreshing_profile_ids.insert(profile_id.clone());
        });

        let fetcher = Arc::clone(&self.subscription_fetcher);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        let running_proxy_port = self.running_proxy_port();

        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = fetch_with_route_fallback(
                    fetcher.as_ref(),
                    &url,
                    &fetch_options,
                    running_proxy_port,
                ) => res,
            };
            let _ = tx.send(InternalEvent::RefreshProfile {
                profile_id,
                result,
                reply,
            });
        });
    }

    /// Local mixed proxy port when the kernel is running (usable for proxied fetches).
    fn running_proxy_port(&self) -> Option<u16> {
        self.supervisor
            .is_running()
            .then_some(self.syncable.mixed_port)
    }

    fn prepare_remote_fetch_options(
        &self,
        profile_id: &str,
    ) -> Result<(String, FetchOptions), CoreError> {
        let profile = self
            .syncable
            .profiles
            .iter()
            .find(|entry| entry.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;

        match &profile.source {
            ProfileSource::Remote {
                url,
                use_proxy,
                user_agent,
                timeout_secs,
                ..
            } => {
                let mut opts = FetchOptions {
                    use_proxy: *use_proxy,
                    proxy_port: self.syncable.mixed_port,
                    user_agent: user_agent.clone(),
                    ..FetchOptions::default()
                };
                if let Some(secs) = timeout_secs {
                    opts.timeout = Duration::from_secs(*secs);
                }
                Ok((url.clone(), opts))
            }
            ProfileSource::Local => Err(CoreError::InvalidInput(format!(
                "profile `{profile_id}` is a local profile and has no remote subscription URL"
            ))),
        }
    }

    /// Commits a refreshed remote profile transactionally: validates YAML and compiles/reloads
    /// (if active & running) while preserving the previous `profiles/<id>.yaml` on disk on error.
    pub(super) async fn commit_refreshed_profile(
        &mut self,
        profile_id: &str,
        fetched: Result<FetchedSubscriptionDetails, CoreError>,
    ) -> Result<ProfileEntry, CoreError> {
        let result = self
            .commit_refreshed_profile_inner(profile_id, fetched)
            .await;

        let now = now_unix_secs();
        let profile_exists = self.syncable.profiles.iter().any(|p| p.id == profile_id);
        self.snapshots.publish_profiles(|profiles| {
            profiles.refreshing_profile_ids.remove(profile_id);
            match &result {
                Ok(_) => {
                    profiles.refresh_failures.remove(profile_id);
                }
                // Shutdown cancellation is not a subscription failure.
                Err(CoreError::ChannelClosed) => {}
                Err(_) if !profile_exists => {
                    profiles.refresh_failures.remove(profile_id);
                }
                Err(err) => {
                    let consecutive_failures = profiles
                        .refresh_failures
                        .get(profile_id)
                        .map_or(1, |prev| prev.consecutive_failures.saturating_add(1));
                    tracing::warn!(
                        profile_id,
                        consecutive_failures,
                        error = %err,
                        "remote subscription refresh failed"
                    );
                    profiles.refresh_failures.insert(
                        profile_id.to_owned(),
                        ProfileRefreshFailure {
                            message: err.to_string(),
                            failed_at_unix_secs: now,
                            consecutive_failures,
                        },
                    );
                }
            }
        });

        result
    }

    async fn commit_refreshed_profile_inner(
        &mut self,
        profile_id: &str,
        fetched: Result<FetchedSubscriptionDetails, CoreError>,
    ) -> Result<ProfileEntry, CoreError> {
        let details = fetched?;
        let fetched = details.subscription;
        validate_profile_yaml(&fetched.raw_yaml)?;

        let profile = self
            .syncable
            .profiles
            .iter()
            .find(|entry| entry.id == profile_id)
            .cloned()
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;

        // Snapshot existing YAML on disk before writing the candidate so any compile/reload
        // error restores the last working profile atomically.
        let previous_yaml = self
            .config_manager
            .read_profile_yaml(&profile.file_name)
            .ok();
        self.config_manager
            .write_profile_yaml(&profile.file_name, &fetched.raw_yaml)?;

        let is_active = self.syncable.active_profile_id.as_deref() == Some(profile_id);
        if is_active
            && self.supervisor.is_running()
            && let Err(err) = self
                .compile_reload_and_refresh_active(profile_id, None)
                .await
        {
            if let Some(prev) = previous_yaml
                && let Err(restore_err) = self
                    .config_manager
                    .write_profile_yaml(&profile.file_name, &prev)
            {
                tracing::error!(
                    profile_id,
                    error = %restore_err,
                    "failed to restore previous profile YAML after refresh failure"
                );
            }
            return Err(err);
        }

        // Persist updated CVR header metadata if discovered.
        let mut syncable_changed = false;
        if let Some(ref web_url) = details.web_page_url
            && self.syncable.profile_web_page_url(profile_id) != Some(web_url.as_str())
        {
            self.syncable
                .set_profile_web_page_url(profile_id, Some(web_url.clone()));
            syncable_changed = true;
        }
        if let Some(mins) = details.update_interval_mins
            && let Some(entry) = self
                .syncable
                .profiles
                .iter_mut()
                .find(|entry| entry.id == profile_id)
            && let ProfileSource::Remote {
                update_interval_mins,
                ..
            } = &mut entry.source
            && update_interval_mins.is_none()
        {
            *update_interval_mins = Some(mins);
            syncable_changed = true;
        }
        if syncable_changed {
            self.config_manager.save_syncable(&self.syncable)?;
            self.snapshots.publish_settings(|settings| {
                settings.syncable = self.syncable.clone();
            });
        }

        let now = now_unix_secs();
        let usage_record = if let Some(usage) = fetched.usage {
            let record = ProfileUsage {
                profile_id: profile.id.clone(),
                upload_bytes: usage.upload_bytes,
                download_bytes: usage.download_bytes,
                total_bytes: usage.total_bytes,
                expire_unix_secs: usage.expire_unix_secs,
                updated_at_unix_secs: now,
            };
            self.state_store.upsert_profile_usage(&record)?;
            record
        } else {
            self.state_store
                .touch_profile_updated_at(&profile.id, now)?
        };

        let updated_entry = self
            .syncable
            .profiles
            .iter()
            .find(|entry| entry.id == profile_id)
            .cloned()
            .unwrap_or(profile);

        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles
                .usages
                .insert(usage_record.profile_id.clone(), usage_record);
            if is_active {
                profiles.last_compile_diagnostic = None;
                profiles.last_compile_diagnostics.clear();
            }
        });

        Ok(updated_entry)
    }

    /// Spawns a non-blocking batch refresh of all remote profiles.
    pub(super) fn spawn_refresh_all_profiles(
        &mut self,
        reply: Option<oneshot::Sender<Result<BatchRefreshResult, CoreError>>>,
    ) {
        let targets: Vec<(String, String, FetchOptions)> = self
            .syncable
            .profiles
            .iter()
            .filter_map(|entry| match &entry.source {
                ProfileSource::Remote {
                    url,
                    use_proxy,
                    user_agent,
                    timeout_secs,
                    ..
                } => {
                    let mut opts = FetchOptions {
                        use_proxy: *use_proxy,
                        proxy_port: self.syncable.mixed_port,
                        user_agent: user_agent.clone(),
                        ..FetchOptions::default()
                    };
                    if let Some(secs) = timeout_secs {
                        opts.timeout = Duration::from_secs(*secs);
                    }
                    Some((entry.id.clone(), url.clone(), opts))
                }
                ProfileSource::Local => None,
            })
            .collect();

        if targets.is_empty() {
            send_reply(
                "refresh_all_profiles",
                reply,
                Ok(BatchRefreshResult::default()),
            );
            return;
        }

        self.snapshots.publish_profiles(|profiles| {
            for (id, _, _) in &targets {
                profiles.refreshing_profile_ids.insert(id.clone());
            }
        });

        let fetcher = Arc::clone(&self.subscription_fetcher);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        let running_proxy_port = self.running_proxy_port();

        tokio::spawn(async move {
            let mut results = Vec::with_capacity(targets.len());
            for (id, url, opts) in targets {
                let res = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                    fetched = fetch_with_route_fallback(
                        fetcher.as_ref(),
                        &url,
                        &opts,
                        running_proxy_port,
                    ) => fetched,
                };
                results.push((id, res));
            }
            let _ = tx.send(InternalEvent::BatchRefresh { results, reply });
        });
    }

    pub(super) async fn commit_batch_refreshed_profiles(
        &mut self,
        results: Vec<(String, Result<FetchedSubscriptionDetails, CoreError>)>,
    ) -> BatchRefreshResult {
        let mut summary = BatchRefreshResult::default();
        for (id, fetched) in results {
            match self.commit_refreshed_profile(&id, fetched).await {
                Ok(_) => summary.updated.push(id),
                Err(err) => summary.failed.push((id, err.to_string())),
            }
        }
        summary
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_update_profile_meta(
        &mut self,
        profile_id: &str,
        name: String,
        url: Option<String>,
        update_interval_mins: Option<u32>,
        use_proxy: bool,
        user_agent: Option<String>,
        timeout_secs: Option<u64>,
    ) -> Result<(), CoreError> {
        let trimmed_name = name.trim().to_owned();
        if trimmed_name.is_empty() {
            return Err(CoreError::InvalidInput(
                "profile name must not be empty".into(),
            ));
        }

        let mut candidate = self.syncable.clone();
        let entry = candidate
            .profiles
            .iter_mut()
            .find(|p| p.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;

        entry.name = trimmed_name.clone();
        if let ProfileSource::Remote {
            url: cur_url,
            update_interval_mins: cur_interval,
            use_proxy: cur_use_proxy,
            user_agent: cur_ua,
            timeout_secs: cur_timeout,
        } = &mut entry.source
        {
            if let Some(new_url) = url {
                let trimmed = new_url.trim();
                if !is_supported_http_url(trimmed) {
                    return Err(CoreError::InvalidInput(
                        "subscription URL must start with http:// or https://".into(),
                    ));
                }
                *cur_url = trimmed.to_owned();
            }
            *cur_interval = update_interval_mins.filter(|&mins| mins > 0);
            *cur_use_proxy = use_proxy;
            *cur_ua = user_agent
                .map(|ua| ua.trim().to_owned())
                .filter(|ua| !ua.is_empty());
            *cur_timeout = timeout_secs;
        }

        candidate.normalize_and_validate()?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;

        // Editing the fetch settings (URL, proxy, UA, timeout) invalidates the failure backoff so
        // the next scheduler tick retries with the new settings immediately.
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles.refresh_failures.remove(profile_id);
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        if self.syncable.active_profile_id.as_deref() == Some(profile_id) {
            self.snapshots.publish_runtime(|runtime| {
                runtime.active_profile_name = Some(trimmed_name);
            });
        }

        Ok(())
    }

    pub(super) fn handle_reorder_profiles(
        &mut self,
        ordered_ids: Vec<String>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.reorder_profiles(&ordered_ids)?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    pub(super) async fn handle_delete_profile(
        &mut self,
        profile_id: &str,
    ) -> Result<(), CoreError> {
        let index = self
            .syncable
            .profiles
            .iter()
            .position(|entry| entry.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;

        let was_active = self.syncable.active_profile_id.as_deref() == Some(profile_id);
        if was_active && self.supervisor.is_running() {
            self.handle_stop_kernel().await?;
        }

        let entry = self.syncable.profiles.remove(index);
        self.syncable.set_profile_web_page_url(profile_id, None);
        if was_active {
            self.syncable.active_profile_id = None;
            let active_yaml = self.config_manager.runtime_dir().join("active.yaml");
            let _ = std::fs::remove_file(active_yaml);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.config_manager.remove_profile_files(&entry)?;
        self.state_store.remove_profile_metadata(profile_id)?;

        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles.usages.remove(profile_id);
            profiles.refresh_failures.remove(profile_id);
            profiles.active_profile_id = self.syncable.active_profile_id.clone();
            if was_active {
                profiles.last_compile_diagnostic = None;
                profiles.last_compile_diagnostics.clear();
                profiles.last_compile_logs.clear();
            }
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        if was_active {
            self.clear_proxies_slice();
            self.snapshots.publish_runtime(|runtime| {
                runtime.active_profile_id = None;
                runtime.active_profile_name = None;
            });
        }

        Ok(())
    }

    pub(super) async fn handle_activate_profile(
        &mut self,
        profile_id: &str,
    ) -> Result<CommittedConfig, CoreError> {
        let (profile, committed) = self.compile_and_commit_profile(profile_id).await?;

        if self.supervisor.is_running() {
            self.reload_or_rollback_active(&committed).await?;
        }

        self.syncable.active_profile_id = Some(profile.id.clone());
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_profiles(|profiles| {
            profiles.active_profile_id = Some(profile.id.clone());
            profiles.last_compile_diagnostic = None;
            profiles.last_compile_diagnostics.clear();
            profiles.last_compile_logs = committed.logs.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        let live_tun_enabled = self.supervisor.is_running() && self.syncable.tun_enabled;
        self.snapshots.publish_runtime(|runtime| {
            runtime.active_profile_id = Some(profile.id.clone());
            runtime.active_profile_name = Some(profile.name.clone());
            runtime.mixed_port = self.syncable.mixed_port;
            runtime.proxy_mode = parse_proxy_mode(&self.syncable.proxy_mode);
            runtime.system_proxy_enabled = self.sysproxy_applied;
            runtime.tun_enabled = live_tun_enabled;
            runtime.last_error = None;
        });

        if self.supervisor.is_running() {
            self.apply_saved_selections(&profile.id).await;
            if let Err(err) = self.refresh_proxies_internal().await {
                tracing::warn!(
                    profile_id = %profile.id,
                    error = %err,
                    "post-activation proxy topology refresh failed transiently; keeping activated profile"
                );
            }
        }

        Ok(committed)
    }

    pub(super) fn find_profile(&self, profile_id: &str) -> Result<&ProfileEntry, CoreError> {
        self.syncable
            .profiles
            .iter()
            .find(|entry| entry.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;

    use super::*;
    use crate::subscription::FetchedSubscription;

    /// Records the `(use_proxy, proxy_port)` route of each call and fails the configured routes.
    struct RouteRecordingFetcher {
        calls: Mutex<Vec<(bool, u16)>>,
        fail_proxy: bool,
        fail_direct: bool,
    }

    impl RouteRecordingFetcher {
        fn new(fail_proxy: bool, fail_direct: bool) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail_proxy,
                fail_direct,
            }
        }

        fn calls(&self) -> Vec<(bool, u16)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl SubscriptionFetcher for RouteRecordingFetcher {
        fn fetch<'a>(
            &'a self,
            url: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>>
        {
            Box::pin(async move { self.fetch_with_options(url, &FetchOptions::default()).await })
        }

        fn fetch_with_options<'a>(
            &'a self,
            _url: &'a str,
            options: &'a FetchOptions,
        ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>>
        {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push((options.use_proxy, options.proxy_port));
                let fail = if options.use_proxy {
                    self.fail_proxy
                } else {
                    self.fail_direct
                };
                if fail {
                    return Err(CoreError::Subscription("connection refused".into()));
                }
                Ok(FetchedSubscription {
                    raw_yaml: "proxies: []\n".into(),
                    suggested_name: None,
                    usage: None,
                })
            })
        }
    }

    fn proxied_options() -> FetchOptions {
        FetchOptions {
            use_proxy: true,
            proxy_port: 7897,
            ..FetchOptions::default()
        }
    }

    #[tokio::test]
    async fn use_proxy_without_running_kernel_fetches_directly() {
        let fetcher = RouteRecordingFetcher::new(true, false);
        fetch_with_route_fallback(&fetcher, "https://sub.example", &proxied_options(), None)
            .await
            .expect("direct fallback succeeds");
        assert_eq!(fetcher.calls(), vec![(false, 7897)]);
    }

    #[tokio::test]
    async fn failed_proxied_fetch_falls_back_to_direct() {
        let fetcher = RouteRecordingFetcher::new(true, false);
        fetch_with_route_fallback(
            &fetcher,
            "https://sub.example",
            &proxied_options(),
            Some(7899),
        )
        .await
        .expect("direct fallback succeeds");
        assert_eq!(fetcher.calls(), vec![(true, 7899), (false, 7897)]);
    }

    #[tokio::test]
    async fn failed_direct_fetch_retries_via_running_proxy_only() {
        let fetcher = RouteRecordingFetcher::new(false, true);
        fetch_with_route_fallback(
            &fetcher,
            "https://sub.example",
            &FetchOptions::default(),
            Some(7899),
        )
        .await
        .expect("proxy retry succeeds");
        assert_eq!(fetcher.calls(), vec![(false, 7897), (true, 7899)]);

        let stopped = RouteRecordingFetcher::new(false, true);
        fetch_with_route_fallback(
            &stopped,
            "https://sub.example",
            &FetchOptions::default(),
            None,
        )
        .await
        .expect_err("no proxy retry while kernel is stopped");
        assert_eq!(stopped.calls().len(), 1);
    }

    #[test]
    fn log_host_strips_tokens_and_credentials() {
        assert_eq!(
            log_host("https://user:pw@sub.example.com:8443/api/v1/client/subscribe?token=secret"),
            "sub.example.com:8443"
        );
        assert_eq!(
            log_host("https://sub.example.com?token=x"),
            "sub.example.com"
        );
    }

    #[test]
    fn refresh_retry_delay_backs_off_exponentially_and_caps_at_interval() {
        let day = 24 * 60 * 60;
        assert_eq!(refresh_retry_delay_secs(1, day), 300);
        assert_eq!(refresh_retry_delay_secs(2, day), 600);
        assert_eq!(refresh_retry_delay_secs(3, day), 1200);
        assert_eq!(refresh_retry_delay_secs(40, day), day);
        // Never faster than the 5-minute floor, even for very short intervals.
        assert_eq!(refresh_retry_delay_secs(1, 60), 300);
        assert_eq!(refresh_retry_delay_secs(3, 3600), 1200);
        assert_eq!(refresh_retry_delay_secs(9, 3600), 3600);
    }
}
