//! Profile registry, non-blocking remote subscription import/refresh, and profile activation.

pub(super) mod preview;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use verve_compiler::CommittedConfig;
use verve_config::{
    ConfigManager, KV_META_SUB_HTTP_PREFIX, MAX_KV_META_VALUE_BYTES, ProfileEntry, ProfileSource,
    ProfileUsage,
};
use verve_kernel::ProxyKernel;
use verve_sys::{SystemProxyBackend, SystemProxyManager};

use crate::commands::{BatchRefreshResult, ProfileCommand};
use crate::coordinator::builder::SharedSystemProxyBackend;
use crate::coordinator::{
    AppCoordinator, InternalEvent, now_unix_secs, parse_proxy_mode, send_reply,
};
use crate::diagnostics::sanitize_log_text;
use crate::direct_bypass::{
    DirectBypass, DirectDnsLookup, discover_direct_bypass, make_kernel_dns_lookup,
};
use crate::error::CoreError;
use crate::http::redact_urls_in_error_text;
use crate::snapshot::ProfileRefreshFailure;
use crate::subscription::{
    FetchDiagnostics, FetchOptions, FetchRoute, FetchRouteAttempt, FetchedSubscriptionDetails,
    ProxyCredentials, SubscriptionFetcher, generate_profile_id, infer_profile_name,
    is_non_network_subscription_error, is_supported_http_url, parse_deep_link_import_url,
    validate_profile_yaml,
};

/// Maximum number of concurrent remote profile fetches during `RefreshAllProfiles`.
const MAX_CONCURRENT_BATCH_REFRESHES: usize = 4;

/// Maximum deterministic stagger/jitter applied to scheduled auto-update due times so multiple
/// profiles with identical intervals do not stampede at once.
const AUTO_UPDATE_MAX_JITTER_SECS: i64 = 30;

/// First retry delay after a failed scheduled subscription refresh.
const REFRESH_RETRY_BASE_SECS: i64 = 5 * 60;

/// Cached HTTP conditional validators persisted in `state.db` `kv_meta` under `sub_http:<id>`.
///
/// Stores a SHA-256 digest of the normalized subscription URL rather than the raw URL so secret
/// subscription tokens are never duplicated into `state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SubHttpCache {
    url_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
}

fn sub_http_meta_key(profile_id: &str) -> String {
    format!("{KV_META_SUB_HTTP_PREFIX}{profile_id}")
}

pub(super) fn url_sha256_hex(url: &str) -> String {
    sha256_hex(url.trim())
}

pub(super) fn sha256_hex(content: &str) -> String {
    let digest = Sha256::digest(content.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn sanitize_fetch_error_for_diagnostics(raw: &str) -> String {
    let url_redacted = redact_urls_in_error_text(raw);
    sanitize_log_text(&url_redacted, &[]).trim().to_owned()
}

/// Combined result and sanitized route-fallback diagnostics produced by an async fetch task.
pub(crate) struct FetchOutcome {
    pub(crate) result: Result<FetchedSubscriptionDetails, CoreError>,
    pub(crate) diagnostics: Option<FetchDiagnostics>,
}

pub(crate) enum RefreshTrigger {
    Scheduled,
    Explicit,
}

impl FetchOutcome {
    pub(super) fn cancelled() -> Self {
        Self {
            result: Err(CoreError::ChannelClosed),
            diagnostics: None,
        }
    }
}

fn auto_update_jitter_secs(profile_id: &str, interval_secs: i64) -> i64 {
    let max_jitter = (interval_secs / 10).clamp(0, AUTO_UPDATE_MAX_JITTER_SECS);
    if max_jitter == 0 {
        return 0;
    }
    let hash = profile_id.bytes().fold(0u64, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(u64::from(b))
    });
    i64::try_from(hash % (max_jitter as u64 + 1)).unwrap_or(0)
}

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

/// Inputs captured on `run_loop` to probe available download routes asynchronously off the loop.
pub(super) struct RouteProbeInputs {
    pub(super) mixed_port: u16,
    pub(super) kernel_running: bool,
    pub(super) tun_active: bool,
    pub(super) kernel_dns: Option<DirectDnsLookup>,
    pub(super) config_manager: ConfigManager,
    pub(super) sysproxy_manager: SystemProxyManager<SharedSystemProxyBackend>,
}

/// Resolves active subscription download routes (`active.yaml` auth, OS proxy query, and TUN
/// physical-interface bypass) inside `spawn_blocking` so `run_loop` never blocks on WinINET,
/// adapter queries, or disk reads.
pub(super) async fn resolve_fetch_routes_async(inputs: RouteProbeInputs) -> FetchRoutes {
    tokio::task::spawn_blocking(move || {
        let kernel = inputs.kernel_running.then(|| {
            let auth = inputs
                .config_manager
                .read_active_yaml()
                .ok()
                .flatten()
                .as_deref()
                .and_then(ProxyCredentials::from_config_yaml);
            (inputs.mixed_port, auth)
        });
        let system = inputs
            .sysproxy_manager
            .backend()
            .get_current()
            .ok()
            .and_then(|os| system_proxy_url(os.enable, &os.host, os.port, inputs.mixed_port));
        let direct_bypass = inputs
            .tun_active
            .then(|| discover_direct_bypass(inputs.kernel_dns))
            .flatten();
        FetchRoutes {
            kernel,
            system,
            direct_bypass,
        }
    })
    .await
    .unwrap_or_default()
}

/// Routes that can carry a subscription download right now.
#[derive(Debug, Clone, Default)]
pub(super) struct FetchRoutes {
    /// Running kernel's mixed port plus the first `authentication` credential, if any.
    pub(super) kernel: Option<(u16, Option<ProxyCredentials>)>,
    /// OS proxy URL (`http://host:port`) when the system proxy is enabled and is not Verve's own.
    pub(super) system: Option<String>,
    /// Physical-interface + real-IP DNS bypass applied to [`FetchRoute::Direct`] while TUN is active.
    pub(super) direct_bypass: Option<DirectBypass>,
}

impl FetchRoutes {
    fn options_for(&self, route: FetchRoute, base: &FetchOptions) -> Option<FetchOptions> {
        let mut options = FetchOptions {
            use_proxy: false,
            proxy_auth: None,
            system_proxy: None,
            direct_bypass: None,
            ..base.clone()
        };
        match route {
            FetchRoute::Direct => options.direct_bypass = self.direct_bypass.clone(),
            FetchRoute::KernelProxy => {
                let (port, auth) = self.kernel.clone()?;
                options.use_proxy = true;
                options.proxy_port = port;
                options.proxy_auth = auth;
            }
            FetchRoute::SystemProxy => options.system_proxy = Some(self.system.clone()?),
        }
        Some(options)
    }
}

/// Last successful [`FetchRoute`] per subscription URL, kept in memory for the session.
pub(super) type RouteMemory = Arc<Mutex<HashMap<String, FetchRoute>>>;

/// Order in which routes are tried: the URL's last successful route, then the profile's
/// preferred route (`use_proxy` selects the kernel proxy), then direct → kernel proxy → system
/// proxy. Duplicates and unavailable routes are dropped.
pub(super) fn route_order(
    remembered: Option<FetchRoute>,
    preferred: FetchRoute,
    routes: &FetchRoutes,
) -> Vec<FetchRoute> {
    let mut order = Vec::with_capacity(FetchRoute::FALLBACK.len());
    for route in remembered
        .into_iter()
        .chain([preferred])
        .chain(FetchRoute::FALLBACK)
    {
        let available = match route {
            FetchRoute::Direct => true,
            FetchRoute::KernelProxy => routes.kernel.is_some(),
            FetchRoute::SystemProxy => routes.system.is_some(),
        };
        if available && !order.contains(&route) {
            order.push(route);
        }
    }
    order
}

/// Fetches `url`, trying each available route in [`route_order`] until one succeeds (mirroring
/// Clash Verge Rev's self-proxy / system-proxy / direct retry) and remembering the route that
/// worked so the next update of the same URL tries it first.
///
/// Errors that a different route cannot fix (`InvalidInput`, shutdown) are returned at once;
/// when several routes fail, their messages are combined into one error.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) async fn fetch_with_route_fallback(
    fetcher: &dyn SubscriptionFetcher,
    url: &str,
    options: &FetchOptions,
    routes: &FetchRoutes,
    memory: &RouteMemory,
) -> Result<FetchedSubscriptionDetails, CoreError> {
    fetch_with_route_fallback_with_diagnostics(fetcher, url, options, routes, memory)
        .await
        .result
}

/// Same as [`fetch_with_route_fallback`], returning sanitized [`FetchDiagnostics`] alongside the
/// fetch outcome for both successes and failures.
pub(super) async fn fetch_with_route_fallback_with_diagnostics(
    fetcher: &dyn SubscriptionFetcher,
    url: &str,
    options: &FetchOptions,
    routes: &FetchRoutes,
    memory: &RouteMemory,
) -> FetchOutcome {
    let retryable = |err: &CoreError| {
        !matches!(
            err,
            CoreError::InvalidInput(_)
                | CoreError::DuplicateSubscription { .. }
                | CoreError::ChannelClosed
        ) && !is_non_network_subscription_error(err)
    };
    let remembered = memory.lock().ok().and_then(|map| map.get(url).copied());
    let order = route_order(remembered, options.route(), routes);

    let total_started = Instant::now();
    let mut attempts: Vec<FetchRouteAttempt> = Vec::with_capacity(order.len());
    let mut failures: Vec<(FetchRoute, CoreError)> = Vec::new();
    for route in order {
        let Some(route_options) = routes.options_for(route, options) else {
            continue;
        };
        let attempt_started = Instant::now();
        match fetcher
            .fetch_detailed_with_options(url, &route_options)
            .await
        {
            Ok(details) => {
                let attempt_ms =
                    u64::try_from(attempt_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let total_ms =
                    u64::try_from(total_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                attempts.push(FetchRouteAttempt {
                    route,
                    duration_ms: attempt_ms,
                    succeeded: true,
                    error: None,
                });
                if let Ok(mut map) = memory.lock() {
                    map.insert(url.to_owned(), route);
                }
                if !failures.is_empty() {
                    tracing::info!(host = %log_host(url), %route, "subscription fetched after route fallback");
                }
                let diagnostics = FetchDiagnostics {
                    used_route: Some(route),
                    total_duration_ms: total_ms,
                    not_modified: details.not_modified,
                    redirect_hops: details.redirect_hops,
                    fetched_at_unix_secs: now_unix_secs(),
                    attempts,
                };
                return FetchOutcome {
                    result: Ok(details),
                    diagnostics: Some(diagnostics),
                };
            }
            Err(err) if retryable(&err) => {
                let attempt_ms =
                    u64::try_from(attempt_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let sanitized_err = sanitize_fetch_error_for_diagnostics(&err.to_string());
                tracing::warn!(host = %log_host(url), %route, error = %sanitized_err, "subscription fetch failed; trying next route");
                attempts.push(FetchRouteAttempt {
                    route,
                    duration_ms: attempt_ms,
                    succeeded: false,
                    error: Some(sanitized_err),
                });
                failures.push((route, err));
            }
            Err(err) => {
                let attempt_ms =
                    u64::try_from(attempt_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let total_ms =
                    u64::try_from(total_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let sanitized_err = sanitize_fetch_error_for_diagnostics(&err.to_string());
                attempts.push(FetchRouteAttempt {
                    route,
                    duration_ms: attempt_ms,
                    succeeded: false,
                    error: Some(sanitized_err),
                });
                let diagnostics = FetchDiagnostics {
                    used_route: None,
                    total_duration_ms: total_ms,
                    not_modified: false,
                    redirect_hops: 0,
                    fetched_at_unix_secs: now_unix_secs(),
                    attempts,
                };
                return FetchOutcome {
                    result: Err(err),
                    diagnostics: Some(diagnostics),
                };
            }
        }
    }

    let total_ms = u64::try_from(total_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let diagnostics = FetchDiagnostics {
        used_route: None,
        total_duration_ms: total_ms,
        not_modified: false,
        redirect_hops: 0,
        fetched_at_unix_secs: now_unix_secs(),
        attempts,
    };
    let result = match failures.len() {
        0 => Err(CoreError::Subscription(
            "no network route is available for the subscription".into(),
        )),
        1 => Err(failures.remove(0).1),
        _ => Err(CoreError::Subscription(
            failures
                .iter()
                .map(|(route, err)| format!("{route}: {err}"))
                .collect::<Vec<_>>()
                .join("; "),
        )),
    };
    FetchOutcome {
        result,
        diagnostics: Some(diagnostics),
    }
}

/// OS proxy URL for subscription downloads, or `None` when the OS proxy is off, incomplete, or
/// points at Verve's own loopback mixed port (already covered by [`FetchRoute::KernelProxy`]).
pub(super) fn system_proxy_url(
    enabled: bool,
    host: &str,
    port: u16,
    mixed_port: u16,
) -> Option<String> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if !enabled || port == 0 || host.is_empty() {
        return None;
    }
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if loopback && port == mixed_port {
        return None;
    }
    if host.contains(':') {
        Some(format!("http://[{host}]:{port}"))
    } else {
        Some(format!("http://{host}:{port}"))
    }
}

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn dispatch_profile_command(&mut self, command: ProfileCommand) {
        match command {
            ProfileCommand::PreviewRuleLibrary { library, reply } => {
                let _ = reply.send(self.preview_rule_library(library).await);
            }
            ProfileCommand::ApplyRuleLibrary { preview, reply } => {
                let _ = reply.send(self.apply_rule_library(*preview).await);
            }
            ProfileCommand::PreviewComposition { id, sources, reply } => {
                let _ = reply.send(self.preview_composition(id, sources).await);
            }
            ProfileCommand::ApplyComposition { preview, reply } => {
                let _ = reply.send(self.apply_composition(*preview).await);
            }
            ProfileCommand::PreviewRefresh { profile_id, reply } => {
                self.preview_subscription(profile_id, reply)
            }
            ProfileCommand::ApplyRefresh { preview, reply } => {
                let result = self.apply_subscription(*preview).await;
                send_reply("apply_refresh", Some(reply), result);
            }
            ProfileCommand::ReviewInbounds { profile_id, reply } => {
                let result = self.review_inbounds(&profile_id).await;
                send_reply("review_inbounds", Some(reply), result);
            }
            ProfileCommand::SetInboundGrant {
                review,
                allow,
                reply,
            } => {
                let result = self.set_inbound_grant(&review, allow).await;
                send_reply("set_inbound_grant", Some(reply), result);
            }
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
                self.spawn_refresh_profile(profile_id, reply, RefreshTrigger::Explicit);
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
                accept_invalid_certs,
                reply,
            } => {
                let res = self
                    .handle_update_profile_meta(
                        &profile_id,
                        name,
                        url,
                        update_interval_mins,
                        use_proxy,
                        user_agent,
                        timeout_secs,
                        accept_invalid_certs,
                    )
                    .await;
                send_reply("update_profile_meta", reply, res);
            }
            ProfileCommand::SubscriptionHistory { profile_id, reply } => {
                let _ = reply.send(self.list_subscription_history(&profile_id));
            }
            ProfileCommand::RestoreSubscriptionRevision {
                profile_id,
                revision,
                reply,
            } => {
                let result = self
                    .restore_subscription_revision(&profile_id, revision)
                    .await;
                let _ = reply.send(result);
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
                self.protect_edit(super::local_backup::Edit::Save(target, content, reply))
                    .await;
            }
            ProfileCommand::PreviewCompile {
                profile_id,
                draft,
                reply,
            } => {
                let res = self.handle_preview_compile(profile_id, draft).await;
                send_reply("preview_compile", reply, res);
            }
            ProfileCommand::TrialOverride {
                target,
                content,
                reply,
            } => {
                let res = self.handle_trial_override(target, content).await;
                send_reply("trial_override", reply, res);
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
            ProfileCommand::ChangeQuickRule { id, change, reply } => {
                let result = self.handle_change_quick_rule(&id, change).await;
                send_reply("change_quick_rule", reply, result);
            }
            ProfileCommand::EditQuickRule {
                profile_id,
                rule,
                action,
                reply,
            } => {
                let res = self.handle_edit_quick_rule(profile_id, rule, action).await;
                send_reply("edit_quick_rule", reply, res);
            }
            ProfileCommand::DeleteProfile { profile_id, reply } => {
                self.protect_edit(super::local_backup::Edit::Delete(profile_id, reply))
                    .await;
            }
            ProfileCommand::ReorderProfiles { ordered_ids, reply } => {
                let res = self.handle_reorder_profiles(ordered_ids);
                send_reply("reorder_profiles", reply, res);
            }
            ProfileCommand::ReviewNetwork { reply } => {
                let res = self.review_network().await;
                send_reply("review_network", reply, res);
            }
            ProfileCommand::BindNetwork {
                review,
                profile_id,
                reply,
            } => {
                let res = self.bind_network(review, profile_id).await;
                send_reply("bind_network", reply, res);
            }
            ProfileCommand::ActivateProfile { profile_id, reply } => {
                let res = self.handle_activate_profile(&profile_id).await;
                if res.is_ok() {
                    self.manual_network_selection().await;
                }
                send_reply("activate_profile", reply, res);
            }
        }
    }
    /// Clears offline refresh failure backoffs after OS wake or network recovery and promptly
    /// schedules any remote profiles whose auto-update interval is now due.
    pub(super) fn on_network_recovered_profile_updates(&mut self) {
        if !self
            .snapshots
            .snapshot()
            .profiles
            .refresh_failures
            .is_empty()
        {
            self.snapshots.publish_profiles(|profiles| {
                profiles.refresh_failures.clear();
            });
        }
        self.schedule_due_profile_updates();
    }

    /// Schedules non-blocking refreshes for all remote profiles whose auto-update interval is due.
    pub(super) fn schedule_due_profile_updates(&mut self) {
        let now = now_unix_secs();
        let snapshot = self.snapshots.snapshot();
        let profiles = &snapshot.profiles;
        let failures = &profiles.refresh_failures;

        let due_ids: Vec<String> = self
            .syncable
            .profiles
            .iter()
            .filter(|profile| {
                !profiles.refreshing_profile_ids.contains(&profile.id)
                    && !profiles.paused_subscription_ids.contains(&profile.id)
            })
            .filter_map(|profile| match profile.source {
                ProfileSource::Remote {
                    update_interval_mins: Some(mins),
                    ..
                } if mins > 0 => {
                    let interval_secs = i64::from(mins).saturating_mul(60);
                    let jitter = auto_update_jitter_secs(&profile.id, interval_secs);
                    // A recorded failure means the last attempt is newer than the last success:
                    // wait out the exponential backoff instead of re-fetching every tick.
                    let is_due = if let Some(failure) = failures.get(&profile.id) {
                        now.saturating_sub(failure.failed_at_unix_secs)
                            >= refresh_retry_delay_secs(failure.consecutive_failures, interval_secs)
                                .saturating_add(jitter)
                    } else {
                        let last_updated = self
                            .state_store
                            .get_profile_usage(&profile.id)
                            .ok()
                            .flatten()
                            .map(|u| u.updated_at_unix_secs);
                        match last_updated {
                            Some(ts) => {
                                now.saturating_sub(ts) >= interval_secs.saturating_add(jitter)
                            }
                            None => true,
                        }
                    };
                    is_due.then(|| profile.id.clone())
                }
                _ => None,
            })
            .collect();

        for profile_id in due_ids {
            self.spawn_refresh_profile(profile_id, None, RefreshTrigger::Scheduled);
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

        self.state_store.clear_subscription_history(&id)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.paused_subscription_ids.remove(&id);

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
        if let Some(existing) = self.find_duplicate_remote_url(&trimmed_url) {
            send_reply(
                "import_remote_profile",
                reply,
                Err(CoreError::DuplicateSubscription {
                    profile_id: existing.id.clone(),
                    name: existing.name.clone(),
                }),
            );
            return;
        }

        let fetcher = Arc::clone(&self.subscription_fetcher);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        let route_probe = self.capture_route_probe_inputs();
        let memory = Arc::clone(&self.fetch_route_memory);

        tokio::spawn(async move {
            // Direct first; retried via the running kernel and then the OS proxy so
            // GFW-blocked subscription URLs still import cleanly.
            let direct_options = FetchOptions::default();
            let outcome = tokio::select! {
                biased;
                _ = cancel.cancelled() => FetchOutcome::cancelled(),
                res = async {
                    let routes = resolve_fetch_routes_async(route_probe).await;
                    fetch_with_route_fallback_with_diagnostics(
                        fetcher.as_ref(),
                        &trimmed_url,
                        &direct_options,
                        &routes,
                        &memory,
                    )
                    .await
                } => res,
            };

            let _ = tx.send(InternalEvent::ImportRemote {
                url: trimmed_url,
                name,
                outcome,
                reply,
            });
        });
    }

    fn find_duplicate_remote_url(&self, url: &str) -> Option<&ProfileEntry> {
        let normalized = url.trim();
        self.syncable.profiles.iter().find(|entry| {
            matches!(&entry.source, ProfileSource::Remote { url: existing, .. } if existing.trim() == normalized)
        })
    }

    pub(super) fn commit_imported_remote_profile(
        &mut self,
        trimmed_url: String,
        name: Option<String>,
        outcome: FetchOutcome,
    ) -> Result<ProfileEntry, CoreError> {
        if let Some(existing) = self.find_duplicate_remote_url(&trimmed_url) {
            return Err(CoreError::DuplicateSubscription {
                profile_id: existing.id.clone(),
                name: existing.name.clone(),
            });
        }
        let FetchOutcome {
            result: fetched,
            diagnostics,
        } = outcome;
        let details = fetched?;
        if details.not_modified {
            return Err(CoreError::Subscription(
                "subscription server returned HTTP 304 Not Modified without a profile body".into(),
            ));
        }
        let etag = details.etag.clone();
        let last_modified = details.last_modified.clone();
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
                accept_invalid_certs: false,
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

        if let ProfileSource::Remote { ref url, .. } = entry.source {
            self.save_sub_http_cache(
                &id,
                url,
                etag.as_deref(),
                last_modified.as_deref(),
                false,
                now,
            );
        }

        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles
                .usages
                .insert(usage_record.profile_id.clone(), usage_record);
            if let Some(diag) = diagnostics {
                profiles.last_fetch_diagnostics.insert(id.clone(), diag);
            }
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(entry)
    }

    /// Spawns a single remote profile refresh off `run_loop` with single-flight protection.
    pub(super) fn spawn_refresh_profile(
        &mut self,
        profile_id: String,
        reply: Option<oneshot::Sender<Result<ProfileEntry, CoreError>>>,
        trigger: RefreshTrigger,
    ) {
        if self.in_flight_profile_refreshes.contains_key(&profile_id) {
            send_reply(
                "refresh_profile",
                reply,
                Err(CoreError::InvalidInput(format!(
                    "profile `{profile_id}` is already refreshing"
                ))),
            );
            return;
        }
        let (url, fetch_options) = match self.prepare_remote_fetch_options(&profile_id) {
            Ok(pair) => pair,
            Err(err) => {
                send_reply("refresh_profile", reply, Err(err));
                return;
            }
        };

        let generation = self.next_profile_refresh_gen;
        self.next_profile_refresh_gen = self.next_profile_refresh_gen.wrapping_add(1).max(1);
        self.in_flight_profile_refreshes
            .insert(profile_id.clone(), generation);

        self.snapshots.publish_profiles(|profiles| {
            profiles.refreshing_profile_ids.insert(profile_id.clone());
        });

        let fetcher = Arc::clone(&self.subscription_fetcher);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        let route_probe = self.capture_route_probe_inputs();
        let memory = Arc::clone(&self.fetch_route_memory);

        tokio::spawn(async move {
            let outcome = tokio::select! {
                biased;
                _ = cancel.cancelled() => FetchOutcome::cancelled(),
                res = async {
                    let routes = resolve_fetch_routes_async(route_probe).await;
                    fetch_with_route_fallback_with_diagnostics(
                        fetcher.as_ref(),
                        &url,
                        &fetch_options,
                        &routes,
                        &memory,
                    )
                    .await
                } => res,
            };
            let _ = tx.send(InternalEvent::RefreshProfile {
                trigger,
                profile_id,
                generation,
                requested_url: url,
                outcome,
                reply,
            });
        });
    }

    fn capture_route_probe_inputs(&self) -> RouteProbeInputs {
        let snapshot = self.snapshots.snapshot();
        let runtime = &snapshot.runtime;
        let kernel_running = self.supervisor.is_running();
        let tun_active = kernel_running
            && (runtime.tun_enabled || (self.syncable.tun_enabled && runtime.tun_verifying));
        let kernel_dns = tun_active.then(|| make_kernel_dns_lookup(Arc::clone(&self.kernel)));
        RouteProbeInputs {
            mixed_port: self.syncable.mixed_port,
            kernel_running,
            tun_active,
            kernel_dns,
            config_manager: self.config_manager.clone(),
            sysproxy_manager: self.sysproxy_manager.clone(),
        }
    }

    fn load_sub_http_validators(
        &self,
        profile_id: &str,
        url: &str,
        file_name: &str,
    ) -> (Option<String>, Option<String>) {
        let has_local_yaml = self
            .config_manager
            .profile_path(file_name)
            .is_ok_and(|path| path.is_file());
        if !has_local_yaml {
            return (None, None);
        }
        let key = sub_http_meta_key(profile_id);
        let Ok(Some((raw, _))) = self.state_store.get_kv_meta(&key) else {
            return (None, None);
        };
        let Ok(cache) = serde_json::from_str::<SubHttpCache>(&raw) else {
            return (None, None);
        };
        if cache.url_sha256 != url_sha256_hex(url) {
            return (None, None);
        }
        (cache.etag, cache.last_modified)
    }

    fn save_sub_http_cache(
        &self,
        profile_id: &str,
        url: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
        not_modified: bool,
        now: i64,
    ) {
        let key = sub_http_meta_key(profile_id);
        let expected_hash = url_sha256_hex(url);
        let next_etag = etag
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        let next_last_modified = last_modified
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);

        let (final_etag, final_last_modified) = if not_modified {
            let existing = self
                .state_store
                .get_kv_meta(&key)
                .ok()
                .flatten()
                .and_then(|(raw, _)| serde_json::from_str::<SubHttpCache>(&raw).ok())
                .filter(|cache| cache.url_sha256 == expected_hash);
            (
                next_etag.or_else(|| existing.as_ref().and_then(|c| c.etag.clone())),
                next_last_modified.or_else(|| existing.and_then(|c| c.last_modified)),
            )
        } else {
            (next_etag, next_last_modified)
        };

        if final_etag.is_none() && final_last_modified.is_none() {
            if !not_modified && let Err(err) = self.state_store.delete_kv_meta(&key) {
                tracing::warn!(profile_id, error = %err, "failed to clear stale sub_http kv_meta");
            }
            return;
        }

        let payload = SubHttpCache {
            url_sha256: expected_hash,
            etag: final_etag,
            last_modified: final_last_modified,
        };
        match serde_json::to_string(&payload) {
            Ok(json) if json.len() <= MAX_KV_META_VALUE_BYTES => {
                if let Err(err) = self.state_store.set_kv_meta(&key, &json, now) {
                    tracing::warn!(profile_id, error = %err, "failed to persist sub_http kv_meta");
                }
            }
            Ok(json) => {
                tracing::warn!(
                    profile_id,
                    bytes = json.len(),
                    limit = MAX_KV_META_VALUE_BYTES,
                    "skipping oversized sub_http kv_meta payload"
                );
            }
            Err(err) => {
                tracing::warn!(profile_id, error = %err, "failed to serialize sub_http kv_meta");
            }
        }
    }

    fn build_remote_fetch_options(&self, profile: &ProfileEntry) -> Option<(String, FetchOptions)> {
        match &profile.source {
            ProfileSource::Remote {
                url,
                use_proxy,
                user_agent,
                timeout_secs,
                accept_invalid_certs,
                ..
            } => {
                let (if_none_match, if_modified_since) =
                    self.load_sub_http_validators(&profile.id, url, &profile.file_name);
                let mut opts = FetchOptions {
                    use_proxy: *use_proxy,
                    proxy_port: self.syncable.mixed_port,
                    user_agent: user_agent.clone(),
                    accept_invalid_certs: *accept_invalid_certs,
                    if_none_match,
                    if_modified_since,
                    ..FetchOptions::default()
                };
                if let Some(secs) = timeout_secs {
                    opts.timeout = Duration::from_secs(*secs);
                }
                Some((url.clone(), opts))
            }
            ProfileSource::Local => None,
        }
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

        self.build_remote_fetch_options(profile).ok_or_else(|| {
            CoreError::InvalidInput(format!(
                "profile `{profile_id}` is a local profile and has no remote subscription URL"
            ))
        })
    }

    /// Commits a refreshed remote profile transactionally: validates YAML and compiles/reloads
    /// (if active & running) while preserving the previous `profiles/<id>.yaml` on disk on error.
    ///
    /// Drops stale results if the profile was deleted or its remote URL changed while the refresh
    /// was in flight.
    pub(super) async fn commit_refreshed_profile(
        &mut self,
        profile_id: &str,
        generation: u64,
        requested_url: &str,
        mut outcome: FetchOutcome,
        trigger: RefreshTrigger,
    ) -> Result<ProfileEntry, CoreError> {
        let is_current = self
            .in_flight_profile_refreshes
            .get(profile_id)
            .is_some_and(|&current| current == generation);
        if is_current {
            self.in_flight_profile_refreshes.remove(profile_id);
        }

        let current_url_matches = self
            .syncable
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .is_some_and(|p| {
                matches!(&p.source, ProfileSource::Remote { url, .. } if url.trim() == requested_url.trim())
            });
        if !is_current || !current_url_matches {
            tracing::info!(
                profile_id,
                generation,
                "dropping stale in-flight profile refresh result because profile URL changed or refresh was superseded"
            );
            if is_current {
                self.snapshots.publish_profiles(|profiles| {
                    profiles.refreshing_profile_ids.remove(profile_id);
                });
            }
            return Err(CoreError::InvalidInput(format!(
                "profile `{profile_id}` changed while refresh was in flight"
            )));
        }

        if matches!(trigger, RefreshTrigger::Scheduled)
            && let Ok(details) = &outcome.result
            && !details.not_modified
        {
            match self.pause_for_inbound_review(profile_id, &details.subscription.raw_yaml) {
                Ok(Some(profile)) => {
                    self.snapshots.publish_profiles(|profiles| {
                        profiles.refreshing_profile_ids.remove(profile_id);
                        profiles.refresh_failures.remove(profile_id);
                        profiles
                            .paused_subscription_ids
                            .insert(profile_id.to_owned());
                    });
                    return Ok(profile);
                }
                Ok(None) => {}
                Err(error) => outcome.result = Err(error),
            }
        }
        self.finish_refresh(profile_id, requested_url, outcome, None)
            .await
    }

    async fn finish_refresh(
        &mut self,
        profile_id: &str,
        requested_url: &str,
        outcome: FetchOutcome,
        prepared: Option<verve_compiler::CompileReport>,
    ) -> Result<ProfileEntry, CoreError> {
        let FetchOutcome {
            result: fetched,
            diagnostics,
        } = outcome;
        let result = self
            .commit_refreshed_profile_inner(profile_id, requested_url, fetched, prepared)
            .await;

        let now = now_unix_secs();
        let profile_exists = self.syncable.profiles.iter().any(|p| p.id == profile_id);
        self.snapshots.publish_profiles(|profiles| {
            profiles.refreshing_profile_ids.remove(profile_id);
            match &result {
                Ok(_) => {
                    profiles.refresh_failures.remove(profile_id);
                    if let Some(diag) = diagnostics {
                        profiles
                            .last_fetch_diagnostics
                            .insert(profile_id.to_owned(), diag);
                    }
                }
                // Shutdown cancellation is not a subscription failure.
                Err(CoreError::ChannelClosed) => {}
                Err(_) if !profile_exists => {
                    profiles.refresh_failures.remove(profile_id);
                    profiles.last_fetch_diagnostics.remove(profile_id);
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
                    if let Some(ref diag) = diagnostics {
                        profiles
                            .last_fetch_diagnostics
                            .insert(profile_id.to_owned(), diag.clone());
                    }
                    profiles.refresh_failures.insert(
                        profile_id.to_owned(),
                        ProfileRefreshFailure {
                            message: err.to_string(),
                            failed_at_unix_secs: now,
                            consecutive_failures,
                            diagnostics,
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
        requested_url: &str,
        fetched: Result<FetchedSubscriptionDetails, CoreError>,
        prepared: Option<verve_compiler::CompileReport>,
    ) -> Result<ProfileEntry, CoreError> {
        let details = fetched?;
        let not_modified = details.not_modified;
        let etag = details.etag.clone();
        let last_modified = details.last_modified.clone();
        let fetched = details.subscription;
        if !not_modified {
            validate_profile_yaml(&fetched.raw_yaml)?;
        }

        let profile = self
            .syncable
            .profiles
            .iter()
            .find(|entry| entry.id == profile_id)
            .cloned()
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;

        let is_active = self.syncable.active_profile_id.as_deref() == Some(profile_id);
        if not_modified {
            self.state_store
                .finish_subscription_write(profile_id, None, false)?;
        } else {
            self.replace_subscription_source(&profile, &fetched.raw_yaml, false, prepared)
                .await?;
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
        self.save_sub_http_cache(
            &profile.id,
            requested_url,
            etag.as_deref(),
            last_modified.as_deref(),
            not_modified,
            now,
        );

        let updated_entry = self
            .syncable
            .profiles
            .iter()
            .find(|entry| entry.id == profile_id)
            .cloned()
            .unwrap_or(profile);

        self.snapshots.publish_profiles(|profiles| {
            profiles.paused_subscription_ids.remove(profile_id);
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

    /// Spawns a non-blocking batch refresh of all remote profiles not already refreshing.
    pub(super) fn spawn_refresh_all_profiles(
        &mut self,
        reply: Option<oneshot::Sender<Result<BatchRefreshResult, CoreError>>>,
    ) {
        let mut targets: Vec<(String, u64, String, FetchOptions)> = Vec::new();
        for entry in &self.syncable.profiles {
            if self.in_flight_profile_refreshes.contains_key(&entry.id) {
                continue;
            }
            if let Some((url, opts)) = self.build_remote_fetch_options(entry) {
                let generation = self.next_profile_refresh_gen;
                self.next_profile_refresh_gen =
                    self.next_profile_refresh_gen.wrapping_add(1).max(1);
                self.in_flight_profile_refreshes
                    .insert(entry.id.clone(), generation);
                targets.push((entry.id.clone(), generation, url, opts));
            }
        }

        if targets.is_empty() {
            send_reply(
                "refresh_all_profiles",
                reply,
                Ok(BatchRefreshResult::default()),
            );
            return;
        }

        self.snapshots.publish_profiles(|profiles| {
            for (id, _, _, _) in &targets {
                profiles.refreshing_profile_ids.insert(id.clone());
            }
        });

        let fetcher = Arc::clone(&self.subscription_fetcher);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        let route_probe = self.capture_route_probe_inputs();
        let memory = Arc::clone(&self.fetch_route_memory);

        tokio::spawn(async move {
            let routes = Arc::new(resolve_fetch_routes_async(route_probe).await);
            let results: Vec<_> = stream::iter(targets)
                .map(|(id, generation, url, opts)| {
                    let fetcher = Arc::clone(&fetcher);
                    let cancel = cancel.clone();
                    let routes = Arc::clone(&routes);
                    let memory = Arc::clone(&memory);
                    async move {
                        let outcome = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => FetchOutcome::cancelled(),
                            fetched = fetch_with_route_fallback_with_diagnostics(
                                fetcher.as_ref(),
                                &url,
                                &opts,
                                &routes,
                                &memory,
                            ) => fetched,
                        };
                        (id, generation, url, outcome)
                    }
                })
                .buffered(MAX_CONCURRENT_BATCH_REFRESHES)
                .collect()
                .await;
            let _ = tx.send(InternalEvent::BatchRefresh { results, reply });
        });
    }

    pub(super) async fn commit_batch_refreshed_profiles(
        &mut self,
        results: Vec<(String, u64, String, FetchOutcome)>,
    ) -> BatchRefreshResult {
        let mut summary = BatchRefreshResult::default();
        for (id, generation, requested_url, outcome) in results {
            match self
                .commit_refreshed_profile(
                    &id,
                    generation,
                    &requested_url,
                    outcome,
                    RefreshTrigger::Explicit,
                )
                .await
            {
                Ok(_) => summary.updated.push(id),
                Err(err) => summary.failed.push((id, err.to_string())),
            }
        }
        summary
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_update_profile_meta(
        &mut self,
        profile_id: &str,
        name: String,
        url: Option<String>,
        update_interval_mins: Option<u32>,
        use_proxy: bool,
        user_agent: Option<String>,
        timeout_secs: Option<u64>,
        accept_invalid_certs: bool,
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
        let mut url_changed = false;
        let mut certs_changed = false;
        let mut invalidated_urls: Vec<String> = Vec::new();
        if let ProfileSource::Remote {
            url: cur_url,
            update_interval_mins: cur_interval,
            use_proxy: cur_use_proxy,
            user_agent: cur_ua,
            timeout_secs: cur_timeout,
            accept_invalid_certs: cur_accept_invalid_certs,
        } = &mut entry.source
        {
            invalidated_urls.push(cur_url.clone());
            if let Some(new_url) = url {
                let trimmed = new_url.trim();
                if !is_supported_http_url(trimmed) {
                    return Err(CoreError::InvalidInput(
                        "subscription URL must start with http:// or https://".into(),
                    ));
                }
                if cur_url.trim() != trimmed {
                    url_changed = true;
                }
                *cur_url = trimmed.to_owned();
                if !invalidated_urls.iter().any(|u| u == cur_url) {
                    invalidated_urls.push(cur_url.clone());
                }
            }
            *cur_interval = update_interval_mins.filter(|&mins| mins > 0);
            *cur_use_proxy = use_proxy;
            *cur_ua = user_agent
                .map(|ua| ua.trim().to_owned())
                .filter(|ua| !ua.is_empty());
            *cur_timeout = timeout_secs;
            if *cur_accept_invalid_certs != accept_invalid_certs {
                certs_changed = true;
            }
            *cur_accept_invalid_certs = accept_invalid_certs;
        }

        candidate.normalize_and_validate()?;
        self.config_manager.save_syncable(&candidate)?;
        if url_changed && let Err(error) = self.clear_inbound_grant(profile_id).await {
            self.config_manager.save_syncable(&self.syncable)?;
            return Err(error);
        }
        self.syncable = candidate;

        // If the remote URL or TLS certificate verification policy changed while a refresh was in
        // flight, invalidate the old generation so its stale response will be dropped when it arrives.
        let invalidate_in_flight = url_changed || certs_changed;
        if invalidate_in_flight {
            self.in_flight_profile_refreshes.remove(profile_id);
        }

        if url_changed
            && let ProfileSource::Remote { url, .. } = &self.find_profile(profile_id)?.source
        {
            self.state_store
                .change_subscription_source(profile_id, &url_sha256_hex(url))?;
        }

        // Editing fetch settings (URL, use_proxy, UA, timeout, accept_invalid_certs) invalidates
        // both the failure backoff and any remembered route so the newly chosen settings are
        // honored at once.
        if !invalidated_urls.is_empty()
            && let Ok(mut memory) = self.fetch_route_memory.lock()
        {
            for invalidated in &invalidated_urls {
                memory.remove(invalidated);
            }
        }
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles.refresh_failures.remove(profile_id);
            if url_changed {
                profiles.paused_subscription_ids.remove(profile_id);
                profiles.last_fetch_diagnostics.remove(profile_id);
            }
            if invalidate_in_flight {
                profiles.refreshing_profile_ids.remove(profile_id);
            }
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

        if self.syncable.dependents_of(profile_id).next().is_some() {
            return Err(CoreError::InvalidInput(
                "Profile is used by a composition".into(),
            ));
        }
        let was_active = self.syncable.active_profile_id.as_deref() == Some(profile_id);
        if was_active && self.supervisor.is_running() {
            self.handle_stop_kernel().await?;
        }

        let entry = self.syncable.profiles.remove(index);
        self.syncable
            .quick_rules
            .retain(|entry| entry.profile_id.as_deref() != Some(profile_id));
        self.syncable.profile_node_sources.remove(profile_id);
        self.syncable.rule_library.profiles.remove(profile_id);
        self.syncable.set_profile_web_page_url(profile_id, None);
        if was_active {
            self.syncable.active_profile_id = None;
            let active_yaml = self.config_manager.runtime_dir().join("active.yaml");
            let _ = std::fs::remove_file(active_yaml);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.config_manager.remove_profile_files(&entry)?;
        self.state_store.remove_profile_metadata(profile_id)?;
        self.bindings.reconcile(&self.state_store, &self.syncable)?;

        self.in_flight_profile_refreshes.remove(profile_id);
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles.paused_subscription_ids.remove(profile_id);
            profiles.usages.remove(profile_id);
            profiles.refreshing_profile_ids.remove(profile_id);
            profiles.refresh_failures.remove(profile_id);
            profiles.last_fetch_diagnostics.remove(profile_id);
            profiles.active_profile_id = self.syncable.active_profile_id.clone();
            if was_active {
                profiles.compiled_rules = None;
                profiles.last_compile_diagnostic = None;
                profiles.last_compile_diagnostics.clear();
                profiles.last_compile_skipped.clear();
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
                runtime.active_profile_has_dns_policy = false;
            });
        }

        Ok(())
    }

    pub(super) async fn handle_activate_profile(
        &mut self,
        profile_id: &str,
    ) -> Result<CommittedConfig, CoreError> {
        // Ensure any GeoIP / GeoSite / ASN databases newly required by the target profile are
        // seeded or downloaded BEFORE `mihomo -t` preflight runs, even while the kernel is running.
        self.ensure_geo_files_for_profile(profile_id).await;

        let (profile, committed) = match self.compile_and_commit_profile(profile_id).await {
            Ok(res) => res,
            Err(err) => {
                if self.supervisor.is_running() {
                    self.set_running_previous_revision(err.to_string());
                }
                return Err(err);
            }
        };

        let profile_changed = self.syncable.active_profile_id.as_deref() != Some(&profile.id);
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
        let running = self.supervisor.is_running();
        let active_has_dns_policy = super::overrides::detect_active_profile_dns_policy(
            &self.config_manager,
            &self.syncable,
        );
        self.snapshots.publish_runtime(|runtime| {
            runtime.active_profile_id = Some(profile.id.clone());
            runtime.active_profile_name = Some(profile.name.clone());
            runtime.active_profile_has_dns_policy = active_has_dns_policy;
            runtime.mixed_port = self.syncable.mixed_port;
            runtime.proxy_mode = parse_proxy_mode(&self.syncable.proxy_mode);
            runtime.system_proxy_enabled = self.sysproxy_applied;
            if !running {
                runtime.tun_enabled = false;
            }
            runtime.clear_kernel_fault();
        });
        self.mark_exit_ip_stale();

        if running {
            if profile_changed && self.syncable.auto_close_connections {
                if let Err(err) = self.kernel.close_connection(None).await {
                    tracing::warn!(
                        profile_id = %profile.id,
                        error = %err,
                        "auto_close_connections after profile switch failed"
                    );
                } else {
                    self.snapshots.publish_activity(|activity| {
                        activity.connections = Arc::new(Vec::new());
                    });
                }
            }
            self.apply_saved_selections(&profile.id).await;
            if let Err(err) = self.refresh_proxies_internal().await {
                tracing::warn!(
                    profile_id = %profile.id,
                    error = %err,
                    "post-activation proxy topology refresh failed transiently; keeping activated profile"
                );
            }
            self.verify_live_tun_state_readback().await;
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

    /// Records the route and proxy settings of each call and fails the configured routes.
    struct RouteRecordingFetcher {
        calls: Mutex<Vec<FetchOptions>>,
        failing: Vec<FetchRoute>,
    }

    impl RouteRecordingFetcher {
        fn new(failing: &[FetchRoute]) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                failing: failing.to_vec(),
            }
        }

        fn routes(&self) -> Vec<FetchRoute> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(FetchOptions::route)
                .collect()
        }

        fn calls(&self) -> Vec<FetchOptions> {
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
                self.calls.lock().unwrap().push(options.clone());
                if self.failing.contains(&options.route()) {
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

    const URL: &str = "https://sub.example";

    fn proxied_options() -> FetchOptions {
        FetchOptions {
            use_proxy: true,
            proxy_port: 7897,
            ..FetchOptions::default()
        }
    }

    fn kernel_only(port: u16) -> FetchRoutes {
        FetchRoutes {
            kernel: Some((port, None)),
            system: None,
            direct_bypass: None,
        }
    }

    fn credentials() -> ProxyCredentials {
        ProxyCredentials {
            username: "verve".into(),
            password: "s3cret".into(),
        }
    }

    fn all_routes() -> FetchRoutes {
        FetchRoutes {
            kernel: Some((7899, Some(credentials()))),
            system: Some("http://10.0.0.2:8080".into()),
            direct_bypass: Some(DirectBypass::new("10.18.172.140".parse().unwrap())),
        }
    }

    async fn fetch(
        fetcher: &RouteRecordingFetcher,
        options: &FetchOptions,
        routes: &FetchRoutes,
        memory: &RouteMemory,
    ) -> Result<FetchedSubscriptionDetails, CoreError> {
        fetch_with_route_fallback(fetcher, URL, options, routes, memory).await
    }

    #[tokio::test]
    async fn use_proxy_without_running_kernel_fetches_directly() {
        let fetcher = RouteRecordingFetcher::new(&[FetchRoute::KernelProxy]);
        let memory = RouteMemory::default();
        fetch(
            &fetcher,
            &proxied_options(),
            &FetchRoutes::default(),
            &memory,
        )
        .await
        .expect("direct fallback succeeds");
        assert_eq!(fetcher.routes(), vec![FetchRoute::Direct]);
    }

    #[tokio::test]
    async fn failed_proxied_fetch_falls_back_to_direct() {
        let fetcher = RouteRecordingFetcher::new(&[FetchRoute::KernelProxy]);
        let memory = RouteMemory::default();
        fetch(&fetcher, &proxied_options(), &kernel_only(7899), &memory)
            .await
            .expect("direct fallback succeeds");
        assert_eq!(
            fetcher.routes(),
            vec![FetchRoute::KernelProxy, FetchRoute::Direct]
        );
        assert_eq!(fetcher.calls()[0].proxy_port, 7899);
    }

    #[tokio::test]
    async fn failed_direct_fetch_retries_via_running_proxy_only() {
        let fetcher = RouteRecordingFetcher::new(&[FetchRoute::Direct]);
        let memory = RouteMemory::default();
        fetch(
            &fetcher,
            &FetchOptions::default(),
            &kernel_only(7899),
            &memory,
        )
        .await
        .expect("proxy retry succeeds");
        assert_eq!(
            fetcher.routes(),
            vec![FetchRoute::Direct, FetchRoute::KernelProxy]
        );

        let stopped = RouteRecordingFetcher::new(&[FetchRoute::Direct]);
        fetch(
            &stopped,
            &FetchOptions::default(),
            &FetchRoutes::default(),
            &RouteMemory::default(),
        )
        .await
        .expect_err("no proxy retry while kernel is stopped");
        assert_eq!(stopped.calls().len(), 1);
    }

    #[tokio::test]
    async fn system_proxy_is_the_third_route_and_errors_are_combined() {
        let fetcher = RouteRecordingFetcher::new(&[FetchRoute::Direct, FetchRoute::KernelProxy]);
        let memory = RouteMemory::default();
        fetch(&fetcher, &FetchOptions::default(), &all_routes(), &memory)
            .await
            .expect("system proxy succeeds");
        assert_eq!(
            fetcher.routes(),
            vec![
                FetchRoute::Direct,
                FetchRoute::KernelProxy,
                FetchRoute::SystemProxy
            ]
        );
        let calls = fetcher.calls();
        assert!(
            calls[0].direct_bypass.is_some(),
            "direct route receives the TUN physical-interface bypass"
        );
        assert!(
            calls[1].direct_bypass.is_none(),
            "kernel proxy route never binds a physical outbound bypass address"
        );
        assert_eq!(
            calls[1].proxy_auth.as_ref().map(|a| a.username.as_str()),
            Some("verve"),
            "kernel proxy requests carry the first authentication credential"
        );
        assert!(
            calls[2].direct_bypass.is_none(),
            "system proxy route never binds a physical outbound bypass address"
        );
        assert_eq!(
            calls[2].system_proxy.as_deref(),
            Some("http://10.0.0.2:8080")
        );
        assert!(
            calls[2].proxy_auth.is_none(),
            "credentials never leak to the OS proxy"
        );

        let failing = RouteRecordingFetcher::new(&FetchRoute::FALLBACK);
        let err = fetch(
            &failing,
            &FetchOptions::default(),
            &all_routes(),
            &RouteMemory::default(),
        )
        .await
        .expect_err("every route fails");
        let message = err.to_string();
        for label in ["direct:", "kernel proxy:", "system proxy:"] {
            assert!(message.contains(label), "{message}");
        }
    }

    #[tokio::test]
    async fn last_successful_route_is_tried_first_next_time() {
        let memory = RouteMemory::default();
        let first = RouteRecordingFetcher::new(&[FetchRoute::Direct]);
        fetch(&first, &FetchOptions::default(), &all_routes(), &memory)
            .await
            .expect("kernel proxy succeeds");
        assert_eq!(
            memory.lock().unwrap().get(URL).copied(),
            Some(FetchRoute::KernelProxy)
        );

        let second = RouteRecordingFetcher::new(&[]);
        fetch(&second, &FetchOptions::default(), &all_routes(), &memory)
            .await
            .expect("remembered route succeeds");
        assert_eq!(second.routes(), vec![FetchRoute::KernelProxy]);

        // A remembered route that is no longer available is skipped.
        let third = RouteRecordingFetcher::new(&[]);
        fetch(
            &third,
            &FetchOptions::default(),
            &FetchRoutes::default(),
            &memory,
        )
        .await
        .expect("direct succeeds");
        assert_eq!(third.routes(), vec![FetchRoute::Direct]);
    }

    #[test]
    fn route_order_puts_remembered_then_preferred_first_without_duplicates() {
        let routes = all_routes();
        assert_eq!(
            route_order(
                Some(FetchRoute::SystemProxy),
                FetchRoute::KernelProxy,
                &routes
            ),
            vec![
                FetchRoute::SystemProxy,
                FetchRoute::KernelProxy,
                FetchRoute::Direct
            ]
        );
        assert_eq!(
            route_order(None, FetchRoute::Direct, &FetchRoutes::default()),
            vec![FetchRoute::Direct]
        );
    }

    #[test]
    fn system_proxy_url_skips_disabled_and_own_port() {
        assert_eq!(system_proxy_url(false, "10.0.0.2", 8080, 7897), None);
        assert_eq!(system_proxy_url(true, "", 8080, 7897), None);
        assert_eq!(system_proxy_url(true, "127.0.0.1", 7897, 7897), None);
        assert_eq!(system_proxy_url(true, "localhost", 7897, 7897), None);
        assert_eq!(
            system_proxy_url(true, "127.0.0.1", 7890, 7897).as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            system_proxy_url(true, "::1", 7890, 7897).as_deref(),
            Some("http://[::1]:7890")
        );
    }

    /// Accepts one connection on a loopback port, records the request head, and answers with a
    /// minimal Clash profile, acting as an HTTP forward proxy for absolute-URI requests.
    async fn fake_proxy() -> (u16, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.expect("read request");
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            let body = "proxies: []\nrules: []\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes())
                .await
                .expect("write response");
            sock.shutdown().await.ok();
            String::from_utf8_lossy(&req).into_owned()
        });
        (port, task)
    }

    /// A loopback port with nothing listening, so direct connections are refused immediately.
    fn closed_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    }

    #[tokio::test]
    async fn reqwest_fetch_falls_back_to_system_proxy_and_remembers_it() {
        let (proxy_port, proxy) = fake_proxy().await;
        let url = format!("http://127.0.0.1:{}/sub?token=x", closed_port());
        let routes = FetchRoutes {
            kernel: None,
            system: Some(format!("http://127.0.0.1:{proxy_port}")),
            direct_bypass: None,
        };
        let memory = RouteMemory::default();
        let fetcher = crate::subscription::ReqwestSubscriptionFetcher::new();
        let details =
            fetch_with_route_fallback(&fetcher, &url, &FetchOptions::default(), &routes, &memory)
                .await
                .expect("system proxy route succeeds");
        let request = proxy.await.expect("proxy task");

        assert!(details.subscription.raw_yaml.starts_with("proxies:"));
        assert!(
            request.starts_with(&format!("GET {url} ")),
            "the OS proxy receives the absolute-URI request: {request}"
        );
        assert!(!request.to_ascii_lowercase().contains("proxy-authorization"));
        assert_eq!(
            memory.lock().unwrap().get(&url).copied(),
            Some(FetchRoute::SystemProxy)
        );
    }

    #[tokio::test]
    async fn reqwest_kernel_proxy_route_sends_basic_proxy_auth() {
        let (proxy_port, proxy) = fake_proxy().await;
        let url = format!("http://127.0.0.1:{}/sub", closed_port());
        let options = FetchOptions {
            use_proxy: true,
            ..FetchOptions::default()
        };
        let routes = FetchRoutes {
            kernel: Some((proxy_port, Some(credentials()))),
            system: None,
            direct_bypass: None,
        };
        let fetcher = crate::subscription::ReqwestSubscriptionFetcher::new();
        fetch_with_route_fallback(&fetcher, &url, &options, &routes, &RouteMemory::default())
            .await
            .expect("kernel proxy route succeeds");
        let request = proxy.await.expect("proxy task").to_ascii_lowercase();
        // base64("verve:s3cret") = "dmVydmU6czNjcmV0"
        assert!(
            request.contains("proxy-authorization: basic dmvydmu6cznjcmv0"),
            "{request}"
        );
    }

    #[test]
    fn proxy_credentials_come_from_the_first_authentication_entry() {
        let yaml = "mixed-port: 7897\nauthentication:\n  - \"verve:s3cret\"\n  - other:pw\n";
        assert_eq!(
            ProxyCredentials::from_config_yaml(yaml),
            Some(credentials())
        );
        assert_eq!(
            ProxyCredentials::from_config_yaml("mixed-port: 7897\n"),
            None
        );
        assert_eq!(
            ProxyCredentials::from_config_yaml("authentication: [\"nocolon\"]\n"),
            None
        );
        assert!(!format!("{:?}", credentials()).contains("s3cret"));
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
