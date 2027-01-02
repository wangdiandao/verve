//! Headless core coordinator, sliced snapshot publication, and telemetry hub for Verve.

mod client_import;
mod commands;
pub mod service_probe;
mod system_probe;
#[cfg(windows)]
pub mod uwp;
pub use system_probe::{ProbeStage, StageResult, SystemProbeReport};
mod connection_stats;
mod coordinator;
mod diagnostics;
mod direct_bypass;
mod dynamic_kernel;
mod error;
mod exit_ip;
mod geo;
mod http;
pub mod kernel_compatibility;
/// Verification against newly observed kernel connections.
pub mod route_verification;
mod service_ipc;
mod snapshot;
mod subscription;
mod telemetry;
pub mod terminal_proxy;
mod updater;
mod usage;

pub use client_import::{
    ClientImportNote, ClientImportPart, ClientImportPlan, ClientImportReport, ClientKernelPlan,
    ClientNetworkPlan, ClientPreferencesPlan, ClientProfilePlan, FlClashComposition,
    FlClashReference, FlClashSource, ImportClient, MISSING_REMOTE_PLACEHOLDER_YAML, RoutingCount,
    RoutingReview, RoutingVariants, detect_installed_clients, read_client_import_plan,
};
pub use commands::{
    ActivityCommand, AppCommand, AppDirectories, BatchDelayResults, BatchRefreshResult, CommandBus,
    ConnectionSelection, DisconnectReport, KernelCommand, MaintenanceCommand,
    OverrideCompileReport, OverrideTarget, ProbeTarget, ProfileCommand, ProviderBatchUpdateReport,
    ProxyCommand, QuickRuleAction, QuickRuleChange, ServiceControlAction, SettingsCommand,
    TargetProbeOutcome, TargetProbeReport,
};
pub use connection_stats::{
    ConnectionAggregator, ConnectionStatsSnapshot, MAX_DOMAIN_BUCKETS, MAX_PROCESS_BUCKETS,
    TrafficBucket, UNKNOWN_PROCESS_KEY,
};
pub use coordinator::{
    AppCoordinator, BootServiceScmProbe, CompositionPreview, CoordinatorConfig, CoordinatorHandle,
    DEFAULT_SHUTDOWN_TIMEOUT, FragmentPreview, InboundReview, LocalBackupAction,
    LocalBackupFailure, LocalBackupStatus, MihomoCoordinatorBuilder, NamedChanges,
    NetworkBindingReview, RestorePreview, RestoreSource, SubscriptionChanges, SubscriptionPreview,
    UsageHistory, UsageScope, resolve_default_mihomo_kernel,
};
pub use diagnostics::{
    ConnectionQualityCheck, ConnectionQualityCheckId, ConnectionQualitySeverity, DiagnosticPreview,
    TakeoverDiagnostics, evaluate_connection_quality_checks, format_filtered_logs_text,
    format_logs_text, log_entry_matches_filter, log_level_rank, sanitize_log_text,
};
pub use dynamic_kernel::DynamicMihomoKernel;
pub use error::{CoreError, TUN_UNAVAILABLE_PREFIX, TunUnavailableReason};
pub use exit_ip::{
    DEFAULT_EXIT_IP_ENDPOINTS, ExitIpInfo, ExitIpLookup, ExitIpRoute, ReqwestExitIpLookup,
    StaticExitIpLookup, parse_exit_ip_json,
};
pub use geo::{
    ALL_GEO_FILES, BUNDLED_GEO_DATA_DIR_NAME, CustomGeoxUrls, DEFAULT_GEO_DATA_SOURCES,
    GEO_ASN_MMDB, GEO_COUNTRY_MMDB, GEO_GEOIP_DAT, GEO_GEOSITE_DAT, GeoDataDownloader,
    GeoDataState, GeoDataUpdateSummary, GeoFile, GeoWriteOutcome, MAX_GEO_FILE_BYTES,
    all_geo_files_present, apply_pending_geo_updates, count_pending_geo_files,
    default_bundled_geo_data_dir, detect_custom_geox_urls, geo_file_present,
    is_file_locked_io_error, missing_geo_files, parse_sha256sum, pending_geo_path,
    required_geo_files, seed_missing_geo_files, select_geo_update_files, write_geo_file_or_pending,
};
pub use http::delay_probe_origin;
pub use service_ipc::{
    DEFAULT_IPC_CONNECT_TIMEOUT, DEFAULT_IPC_FAST_READ_TIMEOUT, DEFAULT_IPC_MUTATION_READ_TIMEOUT,
    DEFAULT_IPC_WRITE_TIMEOUT, OsServiceControlBackend, ProtocolServiceIpcClient,
    ServiceControlBackend, ServiceErrorKind, default_service_ipc_endpoint,
    service_error_kind_from_protocol_code,
};
pub use snapshot::{
    ActivitySlice, AppSnapshot, DomainDirtyEvent, DomainKind, ExitIpState, KernelExitKind,
    KernelRecoveryState, KernelTransitionState, ProbeRoute, ProfileRefreshFailure, ProfilesSlice,
    ProxiesSlice, RecoveryAction, Revision, RuleProviderBatchProgress, RuleProviderUpdateState,
    RuntimeFault, RuntimeFaultCode, RuntimeSlice, ServiceBusyAction, ServiceDriftReason,
    ServiceStatus, SettingsSlice, SnapshotStore, TelemetrySlice, WebDavSyncOutcome,
    WebDavSyncStatus,
};
pub use subscription::{
    DEFAULT_SUBSCRIPTION_USER_AGENT, DeepLinkImportRequest, DirectBypass, DirectDnsLookup,
    FetchDiagnostics, FetchOptions, FetchRoute, FetchRouteAttempt, FetchedSubscription,
    FetchedSubscriptionDetails, MAX_SUBSCRIPTION_BODY_BYTES, NonProfileBody, ProxyCredentials,
    ReqwestSubscriptionFetcher, SubscriptionFetcher, SubscriptionUserInfo, append_clash_flag_param,
    count_share_links, detect_non_profile_body, generate_profile_id, infer_profile_name,
    is_share_links_subscription_error, parse_deep_link_import_url,
    parse_profile_update_interval_mins, parse_profile_web_page_url, parse_subscription_userinfo,
    validate_profile_yaml, validate_remote_profile_yaml,
};
pub use telemetry::{
    DEFAULT_CLOSED_CONNECTIONS_CAPACITY, DEFAULT_LOG_CAPACITY, DEFAULT_TRAFFIC_HISTORY_CAPACITY,
    TelemetryHub, TelemetryLease,
};
pub use terminal_proxy::{
    DEFAULT_NO_PROXY, LOOPBACK_PROXY_HOST, TerminalShell, detect_primary_lan_ipv4,
    format_terminal_proxy_command, resolve_terminal_proxy_host, select_primary_lan_ipv4,
};
pub use updater::{
    DEFAULT_GITHUB_RELEASES_PAGE, DEFAULT_GITHUB_RELEASES_URL, DEFAULT_GITHUB_REPO_URL,
    GitHubReleaseAsset, GitHubUpdateChecker, InstallerReceipt, MAX_INSTALLER_DOWNLOAD_BYTES,
    RecordingUpdateInstaller, ReqwestUpdateDownloader, StaticUpdateChecker, StaticUpdateDownloader,
    UpdateAsset, UpdateCheckResult, UpdateChecker, UpdateDownloadProgressFn, UpdateDownloader,
    UpdateInstaller, UpdateProgress, UpdateRuntimeState, UpdateStage, WindowsNsisInstaller,
    is_newer_semver, normalize_version_tag, parse_sha256_manifest, select_windows_nsis_asset,
};
pub use usage::{DetailedUsageDelta, UsageAttribution, UsageDelta, UsageSubscription};
pub use verve_kernel::{ClosedConnectionInfo, DnsAnswer, DnsQueryResult};
pub use verve_kernel_mihomo::{MihomoBinaryResolution, resolve_mihomo_binary};
pub use {
    verve_compiler as compiler, verve_config as config, verve_kernel as kernel,
    verve_kernel_mihomo as kernel_mihomo, verve_protocol as protocol, verve_sync as sync,
    verve_sys as sys,
};
