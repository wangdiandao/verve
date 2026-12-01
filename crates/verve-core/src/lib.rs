//! Headless core coordinator, sliced snapshot publication, and telemetry hub for Verve.

mod commands;
mod coordinator;
mod diagnostics;
mod error;
mod exit_ip;
mod service_ipc;
mod snapshot;
mod subscription;
mod telemetry;
mod updater;

pub use commands::{
    AppCommand, AppDirectories, BatchDelayResults, BatchRefreshResult, CommandBus,
    OverrideCompileReport, OverrideTarget, ServiceControlAction,
};
pub use coordinator::{
    AppCoordinator, CoordinatorConfig, CoordinatorHandle, MihomoCoordinatorBuilder,
};
pub use diagnostics::{DiagnosticPreview, format_logs_text, sanitize_log_text};
pub use error::CoreError;
pub use exit_ip::{
    DEFAULT_EXIT_IP_ENDPOINTS, ExitIpInfo, ExitIpLookup, ReqwestExitIpLookup, StaticExitIpLookup,
    parse_exit_ip_json,
};
pub use service_ipc::{
    OsServiceControlBackend, ProtocolServiceIpcClient, ServiceControlBackend,
    default_service_ipc_endpoint,
};
pub use snapshot::{
    ActivitySlice, AppSnapshot, DomainDirtyEvent, DomainKind, ProfilesSlice, ProxiesSlice,
    Revision, RuntimeSlice, ServiceStatus, SettingsSlice, SnapshotStore, TelemetrySlice,
};
pub use subscription::{
    FetchOptions, FetchedSubscription, ReqwestSubscriptionFetcher, SubscriptionFetcher,
    SubscriptionUserInfo, generate_profile_id, infer_profile_name, parse_subscription_userinfo,
    validate_profile_yaml,
};
pub use telemetry::{
    DEFAULT_CLOSED_CONNECTIONS_CAPACITY, DEFAULT_LOG_CAPACITY, DEFAULT_TRAFFIC_HISTORY_CAPACITY,
    TelemetryHub, TelemetryLease,
};
pub use updater::{
    DEFAULT_GITHUB_RELEASES_PAGE, DEFAULT_GITHUB_RELEASES_URL, GitHubUpdateChecker,
    StaticUpdateChecker, UpdateCheckResult, UpdateChecker, is_newer_semver,
};
pub use verve_kernel::ClosedConnectionInfo;
pub use {
    verve_compiler as compiler, verve_config as config, verve_kernel as kernel,
    verve_kernel_mihomo as kernel_mihomo, verve_protocol as protocol, verve_sync as sync,
    verve_sys as sys,
};
