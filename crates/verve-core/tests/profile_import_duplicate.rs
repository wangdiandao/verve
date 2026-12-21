//! Headless core tests for B5: typed `CoreError::DuplicateSubscription { profile_id, name }`
//! across direct URL and `clash://` / `verve://` deep-link imports while keeping all persistence
//! schemas locked at `v1`.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use verve_core::compiler::CompilerPipeline;
use verve_core::config::{
    CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_STATE_DB_SCHEMA_VERSION, CURRENT_SYNCABLE_SCHEMA_VERSION,
    ConfigManager,
};
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, FetchedSubscription, SubscriptionFetcher,
};

#[derive(Clone, Default)]
struct NoopKernel;

impl ProxyKernel for NoopKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        Ok(ProxyTopology {
            groups: Vec::new(),
            nodes: BTreeMap::new(),
        })
    }

    async fn select_proxy(&self, _group: &str, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn test_delay(
        &self,
        _name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        Ok(30)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(RuleSnapshot {
            rules: Vec::new(),
            providers: Vec::new(),
        })
    }

    async fn update_provider(&self, _kind: ProviderKind, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn close_connection(&self, _id: Option<&str>) -> Result<(), KernelError> {
        Ok(())
    }

    async fn open_telemetry(&self, _kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        Ok(Box::pin(futures_util::stream::pending()))
    }
}

struct StaticFetcher;

impl SubscriptionFetcher for StaticFetcher {
    fn fetch<'a>(
        &'a self,
        _url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(FetchedSubscription {
                raw_yaml: "proxies:\n  - { name: hk-01, type: direct }\nrules:\n  - MATCH,DIRECT\n"
                    .into(),
                suggested_name: Some("AirportSub".into()),
                usage: None,
            })
        })
    }
}

#[tokio::test]
async fn duplicate_remote_subscription_returns_typed_error_for_url_and_deep_link() {
    assert_eq!(CURRENT_SYNCABLE_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_LOCAL_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_STATE_DB_SCHEMA_VERSION, 1);

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("b5-dup-sub"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            subscription_fetcher: Some(Arc::new(StaticFetcher)),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let url = "https://panel.example.com/api/v1/subscribe?token=SECRET_TOKEN_123";
    let entry = handle
        .bus()
        .import_remote_profile(url, Some("MyAirport".into()))
        .await
        .expect("first import should succeed");

    // 1. Direct duplicate URL returns CoreError::DuplicateSubscription with exact ID & name.
    let dup_direct = handle
        .bus()
        .import_remote_profile(url, Some("IgnoredName".into()))
        .await
        .expect_err("duplicate URL must fail with typed error");
    match dup_direct {
        CoreError::DuplicateSubscription { profile_id, name } => {
            assert_eq!(profile_id, entry.id);
            assert_eq!(name, "MyAirport");
        }
        other => panic!("expected DuplicateSubscription, got: {other:?}"),
    }

    // 2. Duplicate via verve:// and clash:// deep links also returns DuplicateSubscription.
    for scheme in ["verve", "clash"] {
        let deep_link = format!(
            "{scheme}://install-config?url=https%3A%2F%2Fpanel.example.com%2Fapi%2Fv1%2Fsubscribe%3Ftoken%3DSECRET_TOKEN_123&name=Other"
        );
        let dup_dl = handle
            .bus()
            .import_deep_link(deep_link)
            .await
            .expect_err("duplicate deep link must fail with typed error");
        match dup_dl {
            CoreError::DuplicateSubscription { profile_id, name } => {
                assert_eq!(profile_id, entry.id);
                assert_eq!(name, "MyAirport");
            }
            other => panic!("expected DuplicateSubscription for {scheme}://, got: {other:?}"),
        }
    }

    handle.shutdown().await.expect("shutdown");
}
