//! Headless core coordinator, sliced snapshot publication, and telemetry hub for Verve.

mod commands;
mod coordinator;
mod cvr_import;
mod diagnostics;
mod dynamic_kernel;
mod error;
mod exit_ip;
mod geo;
mod service_ipc;
mod snapshot;
mod subscription;
mod telemetry;
mod updater;

pub use commands::{
    ActivityCommand, AppCommand, AppDirectories, BatchDelayResults, BatchRefreshResult, CommandBus,
    KernelCommand, MaintenanceCommand, OverrideCompileReport, OverrideTarget, ProfileCommand,
    ProxyCommand, ServiceControlAction, SettingsCommand,
};
pub use coordinator::{
    AppCoordinator, CoordinatorConfig, CoordinatorHandle, MihomoCoordinatorBuilder,
    resolve_default_mihomo_kernel,
};
pub use cvr_import::{
    CVR_DATA_DIR_NAME, CvrImportNote, CvrImportPart, CvrImportPlan, CvrImportReport, CvrKernelPlan,
    CvrNetworkPlan, CvrPreferencesPlan, CvrProfilePlan, MISSING_REMOTE_PLACEHOLDER_YAML,
    default_cvr_data_dir, looks_like_cvr_dir, read_cvr_import_plan,
};
pub use diagnostics::{DiagnosticPreview, format_logs_text, sanitize_log_text};
pub use dynamic_kernel::DynamicMihomoKernel;
pub use error::CoreError;
pub use exit_ip::{
    DEFAULT_EXIT_IP_ENDPOINTS, ExitIpInfo, ExitIpLookup, ReqwestExitIpLookup, StaticExitIpLookup,
    parse_exit_ip_json,
};
pub use geo::{
    ALL_GEO_FILES, BUNDLED_GEO_DATA_DIR_NAME, DEFAULT_GEO_DATA_SOURCES, GEO_ASN_MMDB,
    GEO_COUNTRY_MMDB, GEO_GEOIP_DAT, GEO_GEOSITE_DAT, GeoDataDownloader, GeoDataState, GeoFile,
    MAX_GEO_FILE_BYTES, all_geo_files_present, default_bundled_geo_data_dir, geo_file_present,
    missing_geo_files, parse_sha256sum, required_geo_files, seed_missing_geo_files,
};
pub use service_ipc::{
    DEFAULT_IPC_CONNECT_TIMEOUT, DEFAULT_IPC_FAST_READ_TIMEOUT, DEFAULT_IPC_MUTATION_READ_TIMEOUT,
    DEFAULT_IPC_WRITE_TIMEOUT, OsServiceControlBackend, ProtocolServiceIpcClient,
    ServiceControlBackend, ServiceErrorKind, default_service_ipc_endpoint,
};
pub use snapshot::{
    ActivitySlice, AppSnapshot, DomainDirtyEvent, DomainKind, KernelRecoveryState,
    ProfileRefreshFailure, ProfilesSlice, ProxiesSlice, Revision, RuntimeSlice, ServiceStatus,
    SettingsSlice, SnapshotStore, TelemetrySlice,
};
pub use subscription::{
    DEFAULT_SUBSCRIPTION_USER_AGENT, DeepLinkImportRequest, FetchOptions, FetchRoute,
    FetchedSubscription, FetchedSubscriptionDetails, MAX_SUBSCRIPTION_BODY_BYTES, NonProfileBody,
    ProxyCredentials, ReqwestSubscriptionFetcher, SubscriptionFetcher, SubscriptionUserInfo,
    detect_non_profile_body, generate_profile_id, infer_profile_name, parse_deep_link_import_url,
    parse_profile_update_interval_mins, parse_profile_web_page_url, parse_subscription_userinfo,
    validate_profile_yaml, validate_remote_profile_yaml,
};
pub use telemetry::{
    DEFAULT_CLOSED_CONNECTIONS_CAPACITY, DEFAULT_LOG_CAPACITY, DEFAULT_TRAFFIC_HISTORY_CAPACITY,
    TelemetryHub, TelemetryLease,
};
pub use updater::{
    DEFAULT_GITHUB_RELEASES_PAGE, DEFAULT_GITHUB_RELEASES_URL, DEFAULT_GITHUB_REPO_URL,
    GitHubReleaseAsset, GitHubUpdateChecker, MAX_INSTALLER_DOWNLOAD_BYTES,
    RecordingUpdateInstaller, ReqwestUpdateDownloader, StaticUpdateChecker, StaticUpdateDownloader,
    UpdateAsset, UpdateCheckResult, UpdateChecker, UpdateDownloadProgressFn, UpdateDownloader,
    UpdateInstaller, UpdateProgress, UpdateRuntimeState, UpdateStage, WindowsNsisInstaller,
    is_newer_semver, normalize_version_tag, parse_sha256_manifest, select_windows_nsis_asset,
};
pub use verve_kernel::{ClosedConnectionInfo, DnsAnswer, DnsQueryResult};
pub use verve_kernel_mihomo::{MihomoBinaryResolution, resolve_mihomo_binary};
pub use {
    verve_compiler as compiler, verve_config as config, verve_kernel as kernel,
    verve_kernel_mihomo as kernel_mihomo, verve_protocol as protocol, verve_sync as sync,
    verve_sys as sys,
};
