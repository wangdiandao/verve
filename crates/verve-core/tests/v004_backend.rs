//! Headless integration tests for Verve `0.0.4` backend capabilities:
//! QuickJS overrides, preview compile, quick rules, batch/metadata profile refresh,
//! connection/log/provider commands, and TelemetryHub clean-EOF reconnect + per-connection rates.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use verve_compiler::{CompilerPipeline, QuickJsScriptEngine};
use verve_config::{ConfigManager, ProfileSource};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, FetchOptions, FetchedSubscription,
    OverrideTarget, SnapshotStore, SubscriptionFetcher, SubscriptionUserInfo, TelemetryHub,
};
use verve_kernel::{
    ConfigDiagnostic, ConnectionInfo, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities,
    KernelError, KernelSupervisor, LogEntry, LogLevel, ProviderKind, ProxyGroup, ProxyGroupKind,
    ProxyKernel, ProxyMode, ProxyNode, ProxyProviderInfo, ProxyTopology, RuleEntry,
    RuleProviderInfo, RuleSnapshot, TelemetryEvent, TelemetryKind, TelemetryStream,
};

struct UnboundedReceiverStream<T>(mpsc::UnboundedReceiver<T>);

impl<T> futures_util::Stream for UnboundedReceiverStream<T> {
    type Item = T;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

#[derive(Default)]
struct V004MockState {
    preflight_reject_needle: Option<String>,
    topology: ProxyTopology,
    proxy_providers: Vec<ProxyProviderInfo>,
    rules: RuleSnapshot,
    closed_connections: Vec<Option<String>>,
    updated_providers: Vec<(ProviderKind, String)>,
    health_checked_providers: Vec<(String, String, Duration)>,
    open_telemetry_calls: AtomicUsize,
}

#[derive(Clone)]
struct V004MockKernel {
    state: Arc<Mutex<V004MockState>>,
}

impl Default for V004MockKernel {
    fn default() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "hk-01".into(),
            ProxyNode {
                name: "hk-01".into(),
                protocol: "ss".into(),
                udp: true,
                latest_delay_ms: Some(40),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        let topology = ProxyTopology {
            groups: vec![ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into(), "DIRECT".into()],
                hidden: false,
                test_url: None,
            }],
            nodes,
        };
        let proxy_providers = vec![
            ProxyProviderInfo {
                name: "airport-a".into(),
                vehicle_type: "HTTP".into(),
                proxies: vec!["hk-01".into()],
                updated_at: Some("2026-11-29T00:00:00Z".into()),
                subscription_upload: Some(100),
                subscription_download: Some(200),
                subscription_total: Some(10_000),
                subscription_expire: Some(1_900_000_000),
            },
            ProxyProviderInfo {
                name: "airport-b".into(),
                vehicle_type: "HTTP".into(),
                proxies: vec!["jp-01".into()],
                updated_at: None,
                subscription_upload: None,
                subscription_download: None,
                subscription_total: None,
                subscription_expire: None,
            },
        ];
        let rules = RuleSnapshot {
            rules: vec![RuleEntry {
                kind: "MATCH".into(),
                payload: String::new(),
                proxy: "Proxy".into(),
            }],
            providers: vec![
                RuleProviderInfo {
                    name: "reject".into(),
                    behavior: "domain".into(),
                    vehicle_type: "HTTP".into(),
                    rule_count: 100,
                    updated_at: None,
                },
                RuleProviderInfo {
                    name: "direct".into(),
                    behavior: "domain".into(),
                    vehicle_type: "HTTP".into(),
                    rule_count: 50,
                    updated_at: None,
                },
            ],
        };
        Self {
            state: Arc::new(Mutex::new(V004MockState {
                preflight_reject_needle: Some("invalid-preflight-marker".into()),
                topology,
                proxy_providers,
                rules,
                ..Default::default()
            })),
        }
    }
}

impl ProxyKernel for V004MockKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities {
            supports_tun: true,
            supports_traffic_stream: true,
            supports_memory_stream: true,
            supports_connections_stream: true,
            supports_logs_stream: true,
            supports_delay_test: true,
            supports_providers: true,
        }
    }

    async fn validate_config(&self, path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        let content = std::fs::read_to_string(path).map_err(|err| {
            vec![ConfigDiagnostic {
                line: None,
                column: None,
                message: err.to_string(),
            }]
        })?;
        let needle = self
            .state
            .lock()
            .expect("lock")
            .preflight_reject_needle
            .clone();
        if let Some(needle) = needle
            && content.contains(&needle)
        {
            return Err(vec![ConfigDiagnostic {
                line: Some(4),
                column: Some(2),
                message: format!("preflight rejected `{needle}`"),
            }]);
        }
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        Ok(self.state.lock().expect("lock").topology.clone())
    }

    async fn fetch_proxy_providers(&self) -> Result<Vec<ProxyProviderInfo>, KernelError> {
        Ok(self.state.lock().expect("lock").proxy_providers.clone())
    }

    async fn health_check_proxy_provider(
        &self,
        name: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<(), KernelError> {
        self.state
            .lock()
            .expect("lock")
            .health_checked_providers
            .push((name.to_owned(), url.to_owned(), timeout));
        Ok(())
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
        Ok(25)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(self.state.lock().expect("lock").rules.clone())
    }

    async fn update_provider(&self, kind: ProviderKind, name: &str) -> Result<(), KernelError> {
        self.state
            .lock()
            .expect("lock")
            .updated_providers
            .push((kind, name.to_owned()));
        Ok(())
    }

    async fn close_connection(&self, id: Option<&str>) -> Result<(), KernelError> {
        self.state
            .lock()
            .expect("lock")
            .closed_connections
            .push(id.map(str::to_owned));
        Ok(())
    }

    async fn open_telemetry(&self, kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        let call = self
            .state
            .lock()
            .expect("lock")
            .open_telemetry_calls
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        let (tx, rx) = mpsc::unbounded_channel();

        if kind == TelemetryKind::Connections {
            if call == 1 {
                tokio::spawn(async move {
                    let _ = tx.send(Ok(TelemetryEvent::Connections {
                        upload_total: 1000,
                        download_total: 2000,
                        connections: vec![sample_connection("c1", 1000, 2000)],
                    }));
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let _ = tx.send(Ok(TelemetryEvent::Connections {
                        upload_total: 2000,
                        download_total: 5000,
                        connections: vec![sample_connection("c1", 2000, 5000)],
                    }));
                    // Drop tx cleanly -> simulates clean EOF (e.g., kernel restart).
                });
            } else {
                tokio::spawn(async move {
                    let _ = tx.send(Ok(TelemetryEvent::Connections {
                        upload_total: 3000,
                        download_total: 9000,
                        connections: vec![sample_connection("c2", 3000, 9000)],
                    }));
                    // Hold stream open on subsequent reconnect until dropped.
                    std::future::pending::<()>().await;
                    drop(tx);
                });
            }
        } else {
            drop(tx);
        }

        Ok(Box::pin(UnboundedReceiverStream(rx)))
    }
}

fn sample_connection(id: &str, upload_bytes: u64, download_bytes: u64) -> ConnectionInfo {
    ConnectionInfo {
        id: id.into(),
        host: "example.com".into(),
        destination_ip: Some("93.184.216.34".into()),
        destination_port: Some(443),
        source_ip: "127.0.0.1".into(),
        source_port: "54321".into(),
        process: "curl".into(),
        process_path: "/usr/bin/curl".into(),
        sniff_host: "example.com".into(),
        network: "tcp".into(),
        conn_type: "HTTP".into(),
        rule: "DOMAIN".into(),
        rule_payload: "example.com".into(),
        chains: vec!["Proxy".into(), "hk-01".into()],
        upload_bytes,
        download_bytes,
        upload_bps: 0,
        download_bps: 0,
        start_unix_ms: 1_700_000_000_000,
    }
}

#[derive(Default)]
struct RecordingSubscriptionFetcher {
    responses: Mutex<BTreeMap<String, Result<FetchedSubscription, String>>>,
    recorded_calls: Mutex<Vec<(String, FetchOptions)>>,
}

impl SubscriptionFetcher for RecordingSubscriptionFetcher {
    fn fetch<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let defaults = FetchOptions::default();
            self.fetch_with_options(url, &defaults).await
        })
    }

    fn fetch_with_options<'a>(
        &'a self,
        url: &'a str,
        options: &'a FetchOptions,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        let url_owned = url.to_owned();
        let opts_owned = options.clone();
        Box::pin(async move {
            self.recorded_calls
                .lock()
                .expect("lock")
                .push((url_owned.clone(), opts_owned));
            let map = self.responses.lock().expect("lock");
            match map.get(&url_owned) {
                Some(Ok(resp)) => Ok(resp.clone()),
                Some(Err(msg)) => Err(CoreError::Subscription(msg.clone())),
                None => Err(CoreError::Subscription(format!("unmocked URL {url_owned}"))),
            }
        })
    }
}

fn minimal_profile_yaml(domain: &str) -> String {
    format!(
        "proxies:\n  - name: hk-01\n    type: ss\n    server: 198.51.100.1\n    port: 8388\n    cipher: aes-128-gcm\n    password: pass\nrules:\n  - DOMAIN,{domain},DIRECT\n  - MATCH,DIRECT\n"
    )
}

#[tokio::test]
async fn overrides_save_preview_rollback_and_global_toggles() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config manager");
    let runtime_dir = config_manager.runtime_dir();
    let kernel = Arc::new(V004MockKernel::default());

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v004-overrides"),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    handle
        .bus()
        .import_local_profile("p1", "Work", minimal_profile_yaml("base.example"), None)
        .await
        .expect("import p1");
    handle
        .bus()
        .activate_profile("p1")
        .await
        .expect("activate p1");

    // 1. Reading missing merge/script returns empty string; ActiveRuntimeYaml returns compiled YAML.
    assert_eq!(
        handle
            .bus()
            .read_override_content(OverrideTarget::ProfileMerge("p1".into()))
            .await
            .unwrap(),
        ""
    );
    assert!(
        handle
            .bus()
            .read_override_content(OverrideTarget::ActiveRuntimeYaml)
            .await
            .unwrap()
            .contains("base.example")
    );

    // ActiveRuntimeYaml is read-only.
    let ro_err = handle
        .bus()
        .save_override_content(OverrideTarget::ActiveRuntimeYaml, "mixed-port: 1")
        .await
        .expect_err("saving ActiveRuntimeYaml must fail");
    assert!(matches!(ro_err, CoreError::InvalidInput(_)));

    // 2. Save ProfileMerge auto-assigns `p1.merge.yaml` and recompiles `active.yaml`.
    let merge_report = handle
        .bus()
        .save_override_content(
            OverrideTarget::ProfileMerge("p1".into()),
            "prepend-rules:\n  - DOMAIN,merged.example,DIRECT\n",
        )
        .await
        .expect("save profile merge");
    assert!(merge_report.valid);
    assert!(merge_report.diagnostics.is_empty());
    let active_after_merge = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(active_after_merge.contains("merged.example"));
    assert_eq!(
        handle.snapshot().profiles.profiles[0]
            .merge_file_name
            .as_deref(),
        Some("p1.merge.yaml")
    );

    // 3. Save ProfileScript auto-assigns `p1.script.js`, runs QuickJS, captures logs, updates active.yaml.
    let script_report = handle
        .bus()
        .save_override_content(
            OverrideTarget::ProfileScript("p1".into()),
            r#"
            function main(config, name) {
                console.log("script-ok", name);
                config.rules.unshift("DOMAIN,scripted.example,DIRECT");
                return config;
            }
            "#,
        )
        .await
        .expect("save profile script");
    assert!(script_report.valid);
    assert!(
        script_report
            .logs
            .iter()
            .any(|l| l.stage == "profile-script" && l.message.contains("script-ok Work"))
    );
    let active_after_script = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(active_after_script.contains("scripted.example"));

    // 4. PreviewCompile runs purely in memory without mutating disk or active.yaml.
    let preview_ok = handle
        .bus()
        .preview_compile(
            Some("p1".into()),
            Some((
                OverrideTarget::ProfileScript("p1".into()),
                r#"
                function main(config, name) {
                    console.log("preview-only", name);
                    config.rules.unshift("DOMAIN,preview-draft.example,DIRECT");
                    return config;
                }
                "#
                .into(),
            )),
        )
        .await
        .expect("preview compile ok");
    assert!(preview_ok.valid);
    assert!(
        preview_ok
            .compiled_yaml
            .as_deref()
            .unwrap()
            .contains("preview-draft.example")
    );
    assert!(
        preview_ok
            .logs
            .iter()
            .any(|l| l.message.contains("preview-only Work"))
    );
    // Disk active.yaml and p1.script.js remain untouched!
    assert_eq!(
        std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap(),
        active_after_script
    );
    assert!(
        handle
            .bus()
            .read_override_content(OverrideTarget::ProfileScript("p1".into()))
            .await
            .unwrap()
            .contains("scripted.example")
    );

    // 5. Save failing ProfileScript preserves console logs before crash and keeps active.yaml untouched!
    let bad_script_report = handle
        .bus()
        .save_override_content(
            OverrideTarget::ProfileScript("p1".into()),
            r#"
            function main(config, name) {
                console.log("before-boom", name);
                throw new Error("kaboom");
            }
            "#,
        )
        .await
        .expect("failing script save returns report");
    assert!(!bad_script_report.valid);
    assert!(bad_script_report.compiled_yaml.is_none());
    assert_eq!(bad_script_report.diagnostics.len(), 1);
    assert!(bad_script_report.diagnostics[0].message.contains("kaboom"));
    assert!(
        bad_script_report
            .logs
            .iter()
            .any(|l| l.message.contains("before-boom Work"))
    );
    assert_eq!(
        std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap(),
        active_after_script
    );
    assert_eq!(handle.snapshot().profiles.last_compile_diagnostics.len(), 1);

    // Restore valid profile script so global overrides can be tested cleanly.
    let restored = handle
        .bus()
        .save_override_content(
            OverrideTarget::ProfileScript("p1".into()),
            "function main(c) { return c; }",
        )
        .await
        .unwrap();
    assert!(restored.valid);

    // 6. GlobalMerge & GlobalScript + SetGlobalOverridesEnabled + ResolveOverrideFilePath.
    let global_merge_path = handle
        .bus()
        .resolve_override_file_path(OverrideTarget::GlobalMerge)
        .await
        .unwrap();
    assert!(global_merge_path.exists());
    assert_eq!(
        global_merge_path.file_name().unwrap(),
        ConfigManager::GLOBAL_MERGE_FILE
    );

    handle
        .bus()
        .save_override_content(
            OverrideTarget::GlobalMerge,
            "prepend-rules:\n  - DOMAIN,global-merged.example,DIRECT\n",
        )
        .await
        .unwrap();
    handle
        .bus()
        .save_override_content(
            OverrideTarget::GlobalScript,
            r#"
            function main(config) {
                config.rules.unshift("DOMAIN,global-scripted.example,DIRECT");
                return config;
            }
            "#,
        )
        .await
        .unwrap();

    // Global overrides are disabled by default, so active.yaml does not include them yet.
    let before_enable = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(!before_enable.contains("global-merged.example"));
    assert!(!before_enable.contains("global-scripted.example"));

    handle
        .bus()
        .set_global_overrides_enabled(Some(true), Some(true))
        .await
        .expect("enable global overrides");
    let after_enable = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(after_enable.contains("global-merged.example"));
    assert!(after_enable.contains("global-scripted.example"));
    assert!(handle.snapshot().profiles.global_merge_enabled);
    assert!(handle.snapshot().profiles.global_script_enabled);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn composition_preview_checks_cache_and_protects_source_dependencies() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config manager");
    let runtime_dir = config_manager.runtime_dir();
    let kernel = Arc::new(V004MockKernel::default());

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v004-composition"),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    use verve_compiler::composition::{NodeSelection, NodeSource};
    let bus = handle.bus();
    let with_pool = |host: &str| {
        format!(
            "{}\nproxy-providers: {{pool: {{type: inline, payload: [{{name: Local, type: direct}}]}}}}\n",
            minimal_profile_yaml(host)
        )
    };
    let base =
        "proxy-groups: [{name: Work, type: select, proxies: [DIRECT]}]\nrules: ['MATCH,Work']";
    bus.import_local_profile("base", "Base", base, None)
        .await
        .unwrap();
    bus.import_local_profile("other", "Other", with_pool("other.example"), None)
        .await
        .unwrap();
    bus.activate_profile("base").await.unwrap();
    let binding = NodeSource {
        profile_id: "other".into(),
        all_nodes: None,
        providers: vec![NodeSelection {
            name: "pool".into(),
            alias: Some("shared-pool".into()),
            groups: vec!["Work".into()],
        }],
        nodes: vec![NodeSelection {
            name: "hk-01".into(),
            alias: Some("Imported".into()),
            groups: vec!["Work".into()],
        }],
    };
    assert_eq!(bus.node_inventory("base").await.unwrap().groups, ["Work"]);
    assert_eq!(bus.node_inventory("other").await.unwrap().nodes, ["hk-01"]);
    let review = bus
        .preview_composition("base", vec![binding.clone()])
        .await
        .unwrap();
    assert_eq!(review.origins()["Imported"].profile_id, "other");
    assert_eq!(review.provider_origins()["shared-pool"].profile_id, "other");
    let active = || std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(!active().contains("Imported"));
    let file = handle
        .snapshot()
        .settings
        .syncable
        .profiles
        .iter()
        .find(|p| p.id == "other")
        .unwrap()
        .file_name
        .clone();
    let source = dir.path().join("profiles").join(file);
    std::fs::write(&source, with_pool("changed.example")).unwrap();
    assert!(matches!(
        bus.apply_composition(review).await,
        Err(CoreError::PreviewExpired)
    ));
    let review = bus
        .preview_composition("base", vec![binding.clone()])
        .await
        .unwrap();
    bus.apply_composition(review).await.unwrap();
    assert!(active().contains("Imported"));
    assert!(active().contains("shared-pool"));
    assert!(!active().contains("changed.example"));
    assert!(bus.delete_profile("other").await.is_err());
    let mut nested = binding;
    nested.profile_id = "base".into();
    assert!(
        bus.preview_composition("other", vec![nested])
            .await
            .is_err()
    );
    let reload = ConfigManager::open(dir.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    assert_eq!(
        reload.profile_node_sources["base"][0].providers[0].name,
        "pool"
    );
    bus.apply_composition(bus.preview_composition("base", vec![]).await.unwrap())
        .await
        .unwrap();
    assert!(!active().contains("Imported"));
    bus.delete_profile("other").await.unwrap();
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn quick_rules_add_dedup_remove_and_compile_injection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config manager");
    let settings_path = config_manager.settings_path();
    let runtime_dir = config_manager.runtime_dir();
    let kernel = Arc::new(V004MockKernel::default());

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v004-quick-rules"),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    handle
        .bus()
        .import_local_profile("p1", "Base", minimal_profile_yaml("base.example"), None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();

    // Invalid rule rejected.
    assert!(matches!(
        handle.bus().add_quick_rule("INVALID_ONLY_ONE_PART").await,
        Err(CoreError::InvalidInput(_))
    ));

    // Add valid rule, then case-insensitive duplicate.
    handle
        .bus()
        .add_quick_rule("  domain-suffix , example.org , DIRECT ")
        .await
        .unwrap();
    handle
        .bus()
        .add_quick_rule("DOMAIN-SUFFIX,EXAMPLE.ORG,direct")
        .await
        .unwrap();

    let snap = handle.snapshot();
    assert_eq!(
        snap.profiles.quick_rules,
        vec!["DOMAIN-SUFFIX,example.org,DIRECT"]
    );
    assert_eq!(
        snap.settings.syncable.effective_quick_rules(None),
        vec!["DOMAIN-SUFFIX,example.org,DIRECT"]
    );
    let active_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(active_yaml.contains("DOMAIN-SUFFIX,example.org,DIRECT"));

    let preview = snap
        .settings
        .syncable
        .preview_with_compiled_rules(
            None,
            "DOMAIN,base.example,REJECT",
            snap.profiles.compiled_rules.as_deref(),
        )
        .unwrap();
    assert!(preview.base_checked);
    assert_eq!(preview.findings[0].position, Some(3));
    assert_eq!(
        preview.findings[0].relation,
        verve_config::rule_preview::Relation::Conflict
    );

    // Remove rule case-insensitively.
    handle
        .bus()
        .remove_quick_rule("domain-suffix,example.org,direct")
        .await
        .unwrap();
    assert!(handle.snapshot().profiles.quick_rules.is_empty());
    let active_yaml_after = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(!active_yaml_after.contains("DOMAIN-SUFFIX,example.org,DIRECT"));

    use verve_core::QuickRuleAction::*;
    let bus = handle.bus();
    let local = Some("p1".to_owned());
    let first = "DOMAIN,first.example,REJECT";
    let second = "DOMAIN,second.example,DIRECT";
    let global = "DOMAIN,global.example,DIRECT";
    bus.edit_quick_rule(local.clone(), first.into(), Add)
        .await
        .unwrap();
    bus.add_quick_rule(global).await.unwrap();
    bus.edit_quick_rule(local.clone(), second.into(), Add)
        .await
        .unwrap();
    use verve_core::QuickRuleChange::{Action, Note};
    let first_id = handle
        .snapshot()
        .settings
        .syncable
        .quick_rules
        .iter()
        .find(|entry| entry.rule == first)
        .unwrap()
        .id
        .clone();
    bus.change_quick_rule(first_id.clone(), Note("  private note  ".into()))
        .await
        .unwrap();
    bus.change_quick_rule(first_id.clone(), Action(MoveUp))
        .await
        .unwrap();
    let yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(!yaml.contains("private note"));
    assert!(yaml.find(first).unwrap() < yaml.find(second).unwrap());
    assert!(yaml.find(second).unwrap() < yaml.find(global).unwrap());
    bus.edit_quick_rule(local.clone(), first.into(), SetEnabled(false))
        .await
        .unwrap();
    assert_eq!(
        handle
            .snapshot()
            .settings
            .syncable
            .effective_quick_rules(Some("p1")),
        [second, global]
    );

    assert!(
        bus.edit_quick_rule(local.clone(), "MATCH,DIRECT".into(), Add)
            .await
            .is_err()
    );
    bus.edit_quick_rule(local.clone(), first.into(), Add)
        .await
        .unwrap();
    assert_eq!(
        handle
            .snapshot()
            .settings
            .syncable
            .effective_quick_rules(Some("p1")),
        [first, second, global]
    );
    bus.edit_quick_rule(local.clone(), first.into(), MoveDown)
        .await
        .unwrap();
    assert_eq!(
        handle
            .snapshot()
            .settings
            .syncable
            .effective_quick_rules(Some("p1")),
        [second, first, global]
    );
    bus.edit_quick_rule(local.clone(), first.into(), SetEnabled(false))
        .await
        .unwrap();

    let backup = settings_path.with_extension("original");
    std::fs::rename(&settings_path, &backup).unwrap();
    std::fs::create_dir(&settings_path).unwrap();
    assert!(
        bus.change_quick_rule(first_id.clone(), Note("discard".into()))
            .await
            .is_err()
    );
    let snapshot = handle.snapshot();
    let paused = snapshot
        .settings
        .syncable
        .quick_rules
        .iter()
        .find(|entry| entry.id == first_id)
        .unwrap();
    assert!(!paused.enabled);
    assert_eq!(paused.note, "private note");
    assert!(
        bus.edit_quick_rule(local.clone(), second.into(), Remove)
            .await
            .is_err()
    );
    std::fs::remove_dir(&settings_path).unwrap();
    std::fs::rename(backup, &settings_path).unwrap();
    assert!(
        std::fs::read_to_string(runtime_dir.join("active.yaml"))
            .unwrap()
            .contains(second)
    );
    assert_eq!(
        handle
            .snapshot()
            .settings
            .syncable
            .effective_quick_rules(Some("p1")),
        [second, global]
    );

    let mut other = minimal_profile_yaml("other.example")
        .replace("MATCH,DIRECT", "RULE-SET,sites,REJECT\n  - MATCH,DIRECT");
    other.push_str("rule-providers:\n  sites: {type: inline, behavior: domain, payload: [docs.example.org, other.net]}\n");
    other = other.replace(
        "  - MATCH,DIRECT",
        "  - RULE-SET,local,REJECT\n  - MATCH,DIRECT",
    );
    other.push_str("  local: {type: file, behavior: domain, format: text, path: ./sites.txt}\n");
    let sites = runtime_dir.join("sites.txt");
    std::fs::write(&sites, "first.local.test").unwrap();
    bus.import_local_profile("p2", "Other", other, None)
        .await
        .unwrap();
    bus.activate_profile("p2").await.unwrap();
    let yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(yaml.contains(global) && !yaml.contains(second) && !yaml.contains(first));
    let switched = handle.snapshot();
    let active = switched.profiles.compiled_rules.as_deref().unwrap();
    assert_eq!(active.profile_id, "p2");
    let preview = switched
        .settings
        .syncable
        .preview_with_compiled_rules(None, "DOMAIN-SUFFIX,example.org,DIRECT", Some(active))
        .unwrap();
    assert_eq!(preview.findings[0].rule, "RULE-SET,sites,REJECT");
    let local_hits = || {
        let snap = handle.snapshot();
        snap.settings
            .syncable
            .preview_with_compiled_rules(
                None,
                "DOMAIN-SUFFIX,local.test,DIRECT",
                snap.profiles.compiled_rules.as_deref(),
            )
            .unwrap()
            .findings
    };
    assert_eq!(
        local_hits()[0].relation,
        verve_config::rule_preview::Relation::Shadows
    );
    std::fs::write(&sites, "first.local.test\nother.org").unwrap();
    bus.refresh_rules().await.unwrap();
    assert_eq!(
        local_hits()[0].relation,
        verve_config::rule_preview::Relation::Partial
    );
    std::fs::remove_file(&sites).unwrap();
    bus.refresh_rules().await.unwrap();
    assert!(local_hits().is_empty());
    assert_eq!(
        preview.findings[0].relation,
        verve_config::rule_preview::Relation::Partial
    );
    assert!(
        active
            .rules
            .iter()
            .any(|line| line == "DOMAIN,other.example,DIRECT")
    );
    assert_eq!(
        snap.profiles.compiled_rules.as_deref().unwrap().profile_id,
        "p1"
    );
    bus.delete_profile("p1").await.unwrap();
    assert_eq!(handle.snapshot().settings.syncable.quick_rules.len(), 1);
    assert!(bus.edit_quick_rule(local, first.into(), Add).await.is_err());
    let old = handle.snapshot().settings.syncable.quick_rules[0]
        .id
        .clone();
    bus.change_quick_rule(old.clone(), Action(Remove))
        .await
        .unwrap();
    bus.add_quick_rule(global).await.unwrap();
    assert!(
        bus.change_quick_rule(old.clone(), Note("stale".into()))
            .await
            .is_err()
    );
    assert!(bus.change_quick_rule(old, Action(Remove)).await.is_err());
    assert!(
        handle.snapshot().settings.syncable.quick_rules[0]
            .note
            .is_empty()
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn update_profile_meta_and_refresh_all_profiles_forward_options_and_record_timestamps() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config manager");
    let kernel = Arc::new(V004MockKernel::default());
    let fetcher = Arc::new(RecordingSubscriptionFetcher::default());

    {
        let mut map = fetcher.responses.lock().unwrap();
        map.insert(
            "https://sub.example.com/a.yaml".into(),
            Ok(FetchedSubscription {
                raw_yaml: minimal_profile_yaml("a-v1.example"),
                suggested_name: Some("Sub A".into()),
                usage: Some(SubscriptionUserInfo {
                    upload_bytes: 111,
                    download_bytes: 222,
                    total_bytes: Some(9999),
                    expire_unix_secs: Some(1_900_000_000),
                }),
            }),
        );
        map.insert(
            "https://sub.example.com/b.yaml".into(),
            Ok(FetchedSubscription {
                raw_yaml: minimal_profile_yaml("b-v1.example"),
                suggested_name: Some("Sub B".into()),
                usage: None, // No subscription-userinfo header!
            }),
        );
    }

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v004-meta"),
            subscription_fetcher: Some(Arc::clone(&fetcher) as Arc<dyn SubscriptionFetcher>),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let sub_a = handle
        .bus()
        .import_remote_profile("https://sub.example.com/a.yaml", None)
        .await
        .unwrap();
    let sub_b = handle
        .bus()
        .import_remote_profile("https://sub.example.com/b.yaml", None)
        .await
        .unwrap();

    // Even without `subscription-userinfo`, `updated_at_unix_secs` is recorded in StateStore/usages!
    assert!(
        handle.snapshot().profiles.usages[&sub_b.id].updated_at_unix_secs > 0,
        "remote import without userinfo must still record updated_at_unix_secs"
    );

    // Reject invalid timeout_secs (0 / 301).
    assert!(
        handle
            .bus()
            .update_profile_meta(
                &sub_a.id,
                "Sub A",
                None,
                Some(30),
                false,
                None,
                Some(0),
                false,
            )
            .await
            .is_err()
    );
    assert!(
        handle
            .bus()
            .update_profile_meta(
                &sub_a.id,
                "Sub A",
                None,
                Some(30),
                false,
                None,
                Some(301),
                false,
            )
            .await
            .is_err()
    );

    // Update Sub A metadata with custom proxy, UA, timeout, accept_invalid_certs, and URL.
    handle
        .bus()
        .update_profile_meta(
            &sub_a.id,
            "Sub A Renamed",
            Some("https://sub.example.com/a-v2.yaml".into()),
            Some(60),
            true,
            Some("CustomAgent/2.0".into()),
            Some(45),
            true,
        )
        .await
        .unwrap();

    let updated_entry = handle
        .snapshot()
        .profiles
        .profiles
        .iter()
        .find(|p| p.id == sub_a.id)
        .unwrap()
        .clone();
    assert_eq!(updated_entry.name, "Sub A Renamed");
    assert!(matches!(
        updated_entry.source,
        ProfileSource::Remote {
            ref url,
            update_interval_mins: Some(60),
            use_proxy: true,
            user_agent: Some(ref ua),
            timeout_secs: Some(45),
            accept_invalid_certs: true,
        } if url == "https://sub.example.com/a-v2.yaml" && ua == "CustomAgent/2.0"
    ));

    // Configure refresh responses: a-v2 succeeds without userinfo (should preserve 111/222 bytes),
    // while b fails -> RefreshAllProfiles reports partial success cleanly.
    {
        let mut map = fetcher.responses.lock().unwrap();
        map.insert(
            "https://sub.example.com/a-v2.yaml".into(),
            Ok(FetchedSubscription {
                raw_yaml: minimal_profile_yaml("a-v2.example"),
                suggested_name: None,
                usage: None,
            }),
        );
        map.insert(
            "https://sub.example.com/b.yaml".into(),
            Err("HTTP 503".into()),
        );
    }
    fetcher.recorded_calls.lock().unwrap().clear();

    let batch = handle.bus().refresh_all_profiles().await.unwrap();
    assert_eq!(batch.updated, vec![sub_a.id.clone()]);
    assert_eq!(batch.failed.len(), 1);
    assert_eq!(batch.failed[0].0, sub_b.id);
    assert!(batch.failed[0].1.contains("HTTP 503"));

    // Previous usage bytes for Sub A were preserved when refresh returned no userinfo header.
    let sub_a_usage = &handle.snapshot().profiles.usages[&sub_a.id];
    assert_eq!(sub_a_usage.upload_bytes, 111);
    assert_eq!(sub_a_usage.download_bytes, 222);
    assert_eq!(sub_a_usage.total_bytes, Some(9999));

    // Verify FetchOptions forwarded to SubscriptionFetcher for Sub A (including accept_invalid_certs).
    {
        let calls = fetcher.recorded_calls.lock().unwrap();
        let (_, opts_a) = calls
            .iter()
            .find(|(u, _)| u == "https://sub.example.com/a-v2.yaml")
            .expect("a-v2 fetch recorded");
        // The kernel is stopped, so the dead local proxy port is skipped and `use_proxy`
        // profiles fall back to a direct fetch; the custom UA, timeout, and TLS flag are still forwarded.
        assert!(!opts_a.use_proxy);
        assert_eq!(opts_a.proxy_port, 7897);
        assert_eq!(opts_a.user_agent.as_deref(), Some("CustomAgent/2.0"));
        assert_eq!(opts_a.timeout, Duration::from_secs(45));
        assert!(opts_a.accept_invalid_certs);
    }

    // Verify accept_invalid_certs persisted on disk in settings.toml, and stays strictly false for Sub B.
    let reloaded = ConfigManager::open(dir.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    assert!(matches!(
        reloaded
            .profiles
            .iter()
            .find(|p| p.id == sub_a.id)
            .unwrap()
            .source,
        ProfileSource::Remote {
            accept_invalid_certs: true,
            ..
        }
    ));
    assert!(matches!(
        reloaded
            .profiles
            .iter()
            .find(|p| p.id == sub_b.id)
            .unwrap()
            .source,
        ProfileSource::Remote {
            accept_invalid_certs: false,
            ..
        }
    ));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn connections_logs_and_provider_commands_work_end_to_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config manager");
    let kernel = Arc::new(V004MockKernel::default());

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v004-ops"),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Seed connections and logs into snapshot, then test CloseConnection & ClearLogs.
    handle.snapshots().publish_activity(|activity| {
        activity.connections = Arc::new(vec![
            sample_connection("c1", 10, 20),
            sample_connection("c2", 30, 40),
        ]);
        Arc::make_mut(&mut activity.logs).push_back(LogEntry {
            level: LogLevel::Debug,
            payload: "debug-entry".into(),
            timestamp_unix_ms: 1,
        });
    });

    handle
        .bus()
        .close_connection(Some("c1".into()))
        .await
        .unwrap();
    assert_eq!(handle.snapshot().activity.connections.len(), 1);
    assert_eq!(handle.snapshot().activity.connections[0].id, "c2");

    handle.bus().close_connection(None).await.unwrap();
    assert!(handle.snapshot().activity.connections.is_empty());
    assert_eq!(
        kernel.state.lock().unwrap().closed_connections,
        vec![Some("c1".into()), None]
    );

    let rev_before = handle.snapshot().activity.revision;
    handle.bus().clear_logs().await.unwrap();
    assert!(handle.snapshot().activity.logs.is_empty());
    assert!(handle.snapshot().activity.revision > rev_before);

    // RefreshProxies populates ProxiesSlice::providers too, as does RefreshProxyProviders.
    handle.bus().refresh_proxies().await.unwrap();
    assert_eq!(handle.snapshot().proxies.providers.len(), 2);

    let providers = handle.bus().refresh_proxy_providers().await.unwrap();
    assert_eq!(providers.len(), 2);
    assert_eq!(providers[0].name, "airport-a");
    assert_eq!(providers[0].subscription_total, Some(10_000));

    // Update single provider & update all providers.
    handle
        .bus()
        .update_provider(ProviderKind::Rule, "reject")
        .await
        .unwrap();
    handle
        .bus()
        .update_all_providers(ProviderKind::Proxy)
        .await
        .unwrap();
    handle
        .bus()
        .update_all_providers(ProviderKind::Rule)
        .await
        .unwrap();

    let updated = kernel.state.lock().unwrap().updated_providers.clone();
    assert_eq!(
        updated,
        vec![
            (ProviderKind::Rule, "reject".into()),
            (ProviderKind::Proxy, "airport-a".into()),
            (ProviderKind::Proxy, "airport-b".into()),
            (ProviderKind::Rule, "reject".into()),
            (ProviderKind::Rule, "direct".into()),
        ]
    );

    // HealthCheckProxyProvider.
    handle
        .bus()
        .health_check_proxy_provider(
            "airport-a",
            "http://www.gstatic.com/generate_204",
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    let checks = kernel
        .state
        .lock()
        .unwrap()
        .health_checked_providers
        .clone();
    assert_eq!(
        checks,
        vec![(
            "airport-a".into(),
            "http://www.gstatic.com/generate_204".into(),
            Duration::from_secs(3),
        )]
    );

    // Also verify default ProxyMode / RuntimeSlice stays intact.
    assert_eq!(handle.snapshot().runtime.proxy_mode, ProxyMode::Rule);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn telemetry_hub_reconnects_after_clean_eof_and_computes_connection_rates() {
    let snapshots = Arc::new(SnapshotStore::default());
    let kernel = Arc::new(V004MockKernel::default());
    let hub = TelemetryHub::new(Arc::clone(&kernel), Arc::clone(&snapshots));

    let lease = hub.acquire(TelemetryKind::Connections);

    // Wait for second frame on first stream -> upload_bps & download_bps computed from byte deltas.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let snap = snapshots.snapshot();
            if let Some(c1) = snap.activity.connections.iter().find(|c| c.id == "c1")
                && c1.upload_bps > 0
                && c1.download_bps > 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("per-connection upload_bps and download_bps must be calculated");

    // Wait for clean EOF reconnect -> second stream delivers connection `c2`.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let snap = snapshots.snapshot();
            if snap.activity.connections.iter().any(|c| c.id == "c2") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("TelemetryHub must reconnect after clean EOF while leased");

    assert!(
        kernel
            .state
            .lock()
            .unwrap()
            .open_telemetry_calls
            .load(Ordering::SeqCst)
            >= 2
    );

    drop(lease);
    hub.shutdown().await;
}

#[tokio::test]
async fn failing_overrides_are_skipped_and_scripts_can_be_trial_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config manager");
    let runtime_dir = config_manager.runtime_dir();
    let kernel = Arc::new(V004MockKernel::default());

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v004-resilience"),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let profile = "proxies:\n  - { name: hk-01, type: ss, server: 198.51.100.1, port: 8388, cipher: aes-128-gcm, password: pass }\n  - { name: jp-01, type: ss, server: 198.51.100.2, port: 8388, cipher: aes-128-gcm, password: pass }\nproxy-groups:\n  - { name: Proxy, type: select, proxies: [hk-01, jp-01] }\n  - { name: HK, type: select, proxies: [hk-01] }\nrules:\n  - DOMAIN,hk.example,hk-01\n  - MATCH,Proxy\n";
    handle
        .bus()
        .import_local_profile("p1", "Work", profile, None)
        .await
        .expect("import p1");
    handle.bus().activate_profile("p1").await.expect("activate");

    // A script that deletes a node still referenced by groups and rules compiles: the
    // dangling references are repaired and reported.
    let report = handle
        .bus()
        .save_override_content(
            OverrideTarget::ProfileScript("p1".into()),
            "function main(c) { c.proxies = c.proxies.filter(p => p.name !== 'hk-01'); c.mode = 'global'; return c; }",
        )
        .await
        .expect("save script");
    assert!(report.valid, "{:?}", report.diagnostics);
    let active = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(!active.contains("hk-01"));
    assert!(report.logs.iter().any(|l| l.stage == "normalize"
        && l.level == verve_compiler::StageLogLevel::Warning
        && l.message.contains("proxy group `HK` has no members")));
    assert!(report.logs.iter().any(|l| l.stage == "profile-script"
        && l.message == "ignored change to `mode`: controlled by app settings"));

    // A broken global script is skipped when another override is saved: the profile still
    // compiles and the failure is reported as a warning.
    handle
        .bus()
        .save_override_content(
            OverrideTarget::GlobalScript,
            "function main(c) { throw new Error('global-broken'); }",
        )
        .await
        .expect("save global script");
    let err = handle
        .bus()
        .set_global_overrides_enabled(None, Some(true))
        .await
        .expect_err("enabling a failing global script is rejected");
    assert!(matches!(err, CoreError::Compile(_)));

    let config_manager = ConfigManager::open(dir.path()).unwrap();
    let mut syncable = config_manager.load_syncable().unwrap();
    syncable.global_script_enabled = true;
    config_manager.save_syncable(&syncable).unwrap();
    handle.shutdown().await.unwrap();

    let mut handle = AppCoordinator::spawn(
        ConfigManager::open(dir.path()).unwrap(),
        CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v004-resilience-2"),
            ..Default::default()
        },
    )
    .expect("respawn coordinator");
    handle
        .bus()
        .activate_profile("p1")
        .await
        .expect("activation survives a broken global script");
    let skipped = handle.snapshot().profiles.last_compile_skipped.clone();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].stage, "global-script");

    let merge_report = handle
        .bus()
        .save_override_content(
            OverrideTarget::ProfileMerge("p1".into()),
            "prepend-rules:\n  - DOMAIN,merged.example,DIRECT\n",
        )
        .await
        .expect("save merge");
    assert!(merge_report.valid);
    assert_eq!(merge_report.warnings.len(), 1);
    assert_eq!(merge_report.warnings[0].stage, "global-script");

    // Trial run of a script draft against the config just before the profile script.
    let trial = handle
        .bus()
        .trial_override(
            OverrideTarget::ProfileScript("p1".into()),
            "function main(c) { console.log('trial'); c.rules.unshift('DOMAIN,t.example,DIRECT'); delete c['proxy-groups']; c.extra = 1; return c; }",
        )
        .await
        .expect("trial");
    assert_eq!(trial.stage, "profile-script");
    assert!(trial.error.is_none());
    assert_eq!(trial.skipped_before.len(), 1);
    assert!(trial.logs.iter().any(|l| l.message == "trial"));
    let keys: Vec<(&str, verve_compiler::KeyChangeKind)> = trial
        .changes
        .iter()
        .map(|c| (c.key.as_str(), c.kind))
        .collect();
    assert_eq!(
        keys,
        [
            ("rules", verve_compiler::KeyChangeKind::Changed),
            ("extra", verve_compiler::KeyChangeKind::Added),
            ("proxy-groups", verve_compiler::KeyChangeKind::Removed),
        ]
    );
    assert_eq!(
        trial.changes[0].delta,
        Some(verve_compiler::ItemDelta {
            added: 1,
            removed: 0,
            changed: 0
        })
    );

    let failing = handle
        .bus()
        .trial_override(
            OverrideTarget::ProfileScript("p1".into()),
            "function main(c) { throw new Error('trial-boom'); }",
        )
        .await
        .expect("trial returns a report");
    assert!(failing.error.unwrap().message.contains("trial-boom"));
    assert!(failing.changes.is_empty());

    assert!(matches!(
        handle
            .bus()
            .trial_override(OverrideTarget::ProfileRaw("p1".into()), "x: 1")
            .await,
        Err(CoreError::InvalidInput(_))
    ));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_recovers_corrupt_settings_and_opens_newer_schema_read_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut good = manager.load_syncable().unwrap();
    good.mixed_port = 7101;
    manager.save_syncable(&good).unwrap();
    good.mixed_port = 7102;
    manager.save_syncable(&good).unwrap();
    std::fs::write(manager.settings_path(), "mixed_port = = broken").unwrap();
    std::fs::write(
        manager.local_path(),
        format!(
            "schema_version = {}\n",
            verve_config::CURRENT_LOCAL_SCHEMA_VERSION + 1
        ),
    )
    .unwrap();

    let mut handle = AppCoordinator::spawn(
        ConfigManager::open(dir.path()).unwrap(),
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(V004MockKernel::default()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v004-store-recovery"),
            ..Default::default()
        },
    )
    .expect("startup must not fail on bad settings files");

    let settings = handle.snapshot().settings.clone();
    assert_eq!(settings.syncable.mixed_port, 7101);
    let files: Vec<&str> = settings
        .store_notices
        .iter()
        .map(|n| n.file.as_str())
        .collect();
    assert_eq!(files, ["settings.toml", "local.toml"]);
    assert!(matches!(
        settings.store_notices[0].kind,
        verve_config::StoreNoticeKind::Recovered {
            backup: Some(_),
            ..
        }
    ));
    assert!(matches!(
        settings.store_notices[1].kind,
        verve_config::StoreNoticeKind::NewerSchema { .. }
    ));

    handle.shutdown().await.unwrap();
    // The newer local.toml was never overwritten.
    assert_eq!(
        std::fs::read_to_string(dir.path().join("local.toml")).unwrap(),
        format!(
            "schema_version = {}\n",
            verve_config::CURRENT_LOCAL_SCHEMA_VERSION + 1
        )
    );
}
#[tokio::test]
async fn rule_library_preflights_affected_profiles_and_preserves_priority() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config manager");
    let runtime_dir = config_manager.runtime_dir();
    let kernel = Arc::new(V004MockKernel::default());

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v004-fragments"),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    use verve_config::rule_library::{FragmentRef, RuleFragment, RuleLibrary};
    let bus = handle.bus();
    for id in ["one", "two"] {
        bus.import_local_profile(id, id, minimal_profile_yaml("base.example"), None)
            .await
            .unwrap();
    }
    bus.activate_profile("one").await.unwrap();
    let quick = "DOMAIN,quick.example,DIRECT";
    bus.add_quick_rule(quick).await.unwrap();
    let mut library = RuleLibrary::default();
    for key in ["a", "b"] {
        library.fragments.insert(
            key.into(),
            RuleFragment {
                name: key.into(),
                rules: vec![format!("DOMAIN,{key}.example,DIRECT"), quick.into()],
            },
        );
    }
    let link = |id: &str, enabled: bool| FragmentRef {
        id: id.into(),
        enabled,
    };
    library
        .profiles
        .insert("one".into(), vec![link("b", true), link("a", true)]);
    library
        .profiles
        .insert("two".into(), vec![link("a", false), link("b", true)]);
    let review = bus.preview_rule_library(library.clone()).await.unwrap();
    assert_eq!(review.affected().collect::<Vec<_>>(), ["one", "two"]);
    let active = || std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(!active().contains("b.example"));
    let stale = bus.preview_rule_library(library.clone()).await.unwrap();
    bus.apply_rule_library(review).await.unwrap();
    assert!(matches!(
        bus.apply_rule_library(stale).await,
        Err(CoreError::PreviewExpired)
    ));
    let yaml = active();
    assert_eq!(yaml.matches(quick).count(), 1);
    let pos = |s: &str| yaml.find(s).unwrap();
    assert!(
        pos(quick) < pos("b.example")
            && pos("b.example") < pos("a.example")
            && pos("a.example") < pos("base.example")
    );
    assert_eq!(
        ConfigManager::open(dir.path())
            .unwrap()
            .load_syncable()
            .unwrap()
            .rule_library,
        library
    );
    bus.activate_profile("two").await.unwrap();
    assert!(!active().contains("a.example") && active().contains("b.example"));
    let mut invalid = library.clone();
    invalid.fragments.remove("a");
    assert!(bus.preview_rule_library(invalid).await.is_err());
    let mut invalid = library.clone();
    invalid
        .profiles
        .get_mut("two")
        .unwrap()
        .push(link("a", true));
    assert!(bus.preview_rule_library(invalid).await.is_err());
    library.fragments.get_mut("a").unwrap().rules = vec!["MATCH,REJECT".into()];
    assert!(bus.preview_rule_library(library.clone()).await.is_err());
    library.fragments.get_mut("a").unwrap().rules = vec!["DOMAIN,new.example,DIRECT".into()];
    let update = bus.preview_rule_library(library).await.unwrap();
    assert_eq!(update.affected().collect::<Vec<_>>(), ["one"]);
    bus.activate_profile("one").await.unwrap();
    assert!(matches!(
        bus.apply_rule_library(update).await,
        Err(CoreError::PreviewExpired)
    ));
    bus.delete_profile("two").await.unwrap();
    assert!(
        !handle
            .snapshot()
            .settings
            .syncable
            .rule_library
            .profiles
            .contains_key("two")
    );
    handle.shutdown().await.unwrap();
}
