//! Headless `#[gpui::test]` integration suite for Verve `0.0.4` Activity Center:
//! strict RAII `UiTelemetryLease` lifecycle across tabs and view drop,
//! virtualized Connections table (filter/sort/pause/close/detail/quick-rule),
//! virtualized Rules list + `RuleProvidersSheet`, virtualized Logs stream
//! (level/search/pause/clear/copy), and bilingual Light/Dark rendering.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
    Window, div,
};
use verve_app::features::activity::{
    ActivityTab, ActivityView, ConnectionSortColumn, ConnectionsViewMode, LogLevelFilter,
    ProtocolFilter, QuickRulesManageSheet, SortDirection, StatsSortColumn,
    collect_rule_target_buckets,
};
use verve_app::{
    AppShell, CommandDispatcher, ConfirmDialogHost, RouteId, SideSheetHost, TelemetrySource,
    UiStore, default_main_window_options,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ConnectionInfo, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities,
    KernelError, KernelSupervisor, LogEntry, LogLevel, ProviderKind, ProxyGroup, ProxyGroupKind,
    ProxyKernel, ProxyMode, ProxyNode, ProxyTopology, RuleEntry, RuleProviderInfo, RuleSnapshot,
    TelemetryKind, TelemetryStream,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{
    AppCoordinator, ClosedConnectionInfo, ConnectionStatsSnapshot, CoordinatorConfig, TrafficBucket,
};
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, apply_theme, build_material_theme, init_ui_kit,
};

static LOCALE_TEST_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct ActivityTestKernel {
    closed_connections: Arc<Mutex<Vec<Option<String>>>>,
    updated_providers: Arc<Mutex<Vec<(ProviderKind, String)>>>,
    rules_snapshot: Arc<Mutex<RuleSnapshot>>,
    fetch_rules_calls: Arc<Mutex<usize>>,
}

impl ProxyKernel for ActivityTestKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities {
            supports_connections_stream: true,
            supports_logs_stream: true,
            supports_providers: true,
            ..Default::default()
        }
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "hk-01".into(),
            ProxyNode {
                name: "hk-01".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(36),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        Ok(ProxyTopology {
            groups: vec![
                ProxyGroup {
                    name: "Proxy".into(),
                    kind: ProxyGroupKind::Select,
                    now: Some("hk-01".into()),
                    fixed: None,
                    all: vec!["hk-01".into(), "DIRECT".into()],
                    hidden: false,
                    test_url: None,
                },
                ProxyGroup {
                    name: "Streaming".into(),
                    kind: ProxyGroupKind::Select,
                    now: Some("hk-01".into()),
                    fixed: None,
                    all: vec!["hk-01".into()],
                    hidden: false,
                    test_url: None,
                },
            ],
            nodes,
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
        Ok(36)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        *self.fetch_rules_calls.lock().unwrap() += 1;
        Ok(self.rules_snapshot.lock().unwrap().clone())
    }

    async fn update_provider(&self, kind: ProviderKind, name: &str) -> Result<(), KernelError> {
        self.updated_providers
            .lock()
            .unwrap()
            .push((kind, name.to_owned()));
        Ok(())
    }

    async fn close_connection(&self, id: Option<&str>) -> Result<(), KernelError> {
        self.closed_connections
            .lock()
            .unwrap()
            .push(id.map(str::to_owned));
        Ok(())
    }

    async fn open_telemetry(&self, _kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        Ok(Box::pin(futures_util::stream::pending()))
    }
}

struct ActivityWithHosts {
    view: Option<Entity<ActivityView>>,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
}

impl Render for ActivityWithHosts {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div().size_full();
        if let Some(view) = &self.view {
            root = root.child(view.clone());
        }
        root.child(self.sheet_host.clone())
            .child(self.confirm_host.clone())
    }
}

fn wait_until(
    cx: &mut TestAppContext,
    timeout: Duration,
    label: &str,
    mut pred: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        cx.run_until_parked();
        if pred(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for async condition: {label}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn sample_connections() -> Vec<ConnectionInfo> {
    vec![
        ConnectionInfo {
            id: "conn-1".into(),
            host: "140.82.121.4".into(),
            destination_ip: Some("140.82.121.4".into()),
            destination_port: Some(443),
            source_ip: "127.0.0.1".into(),
            source_port: "51001".into(),
            process: "chrome.exe".into(),
            process_path: r"C:\Program Files\Google\Chrome\Application\chrome.exe".into(),
            sniff_host: "api.github.com".into(),
            network: "tcp".into(),
            conn_type: "HTTP".into(),
            rule: "DOMAIN-SUFFIX".into(),
            rule_payload: "github.com".into(),
            chains: vec!["Proxy".into(), "hk-01".into()],
            upload_bytes: 4_096,
            download_bytes: 120_000,
            upload_bps: 1_024,
            download_bps: 24_576,
            start_unix_ms: 1_730_000_000_000,
        },
        ConnectionInfo {
            id: "conn-2".into(),
            host: "dns.google".into(),
            destination_ip: Some("8.8.8.8".into()),
            destination_port: Some(443),
            source_ip: "127.0.0.1".into(),
            source_port: "51002".into(),
            process: "firefox.exe".into(),
            process_path: String::new(),
            sniff_host: String::new(),
            network: "udp".into(),
            conn_type: "TUN".into(),
            rule: "IP-CIDR".into(),
            rule_payload: "8.8.8.8/32".into(),
            chains: vec!["DIRECT".into()],
            upload_bytes: 512,
            download_bytes: 1_024,
            upload_bps: 128,
            download_bps: 256,
            start_unix_ms: 1_730_000_040_000,
        },
        ConnectionInfo {
            id: "conn-3".into(),
            host: "crates.io".into(),
            destination_ip: Some("2606:4700::1".into()),
            destination_port: Some(443),
            source_ip: "::1".into(),
            source_port: "51003".into(),
            process: "cargo.exe".into(),
            process_path: String::new(),
            sniff_host: String::new(),
            network: "tcp".into(),
            conn_type: "SOCKS5".into(),
            rule: "MATCH".into(),
            rule_payload: String::new(),
            chains: vec!["Streaming".into(), "hk-01".into()],
            upload_bytes: 8_192,
            download_bytes: 980_000,
            upload_bps: 512,
            download_bps: 4_096,
            start_unix_ms: 1_730_000_020_000,
        },
    ]
}

fn sample_rule_snapshot() -> RuleSnapshot {
    RuleSnapshot {
        rules: vec![
            RuleEntry {
                kind: "DOMAIN-SUFFIX".into(),
                payload: "github.com".into(),
                proxy: "Proxy".into(),
            },
            RuleEntry {
                kind: "IP-CIDR".into(),
                payload: "10.0.0.0/8".into(),
                proxy: "DIRECT".into(),
            },
            RuleEntry {
                kind: "MATCH".into(),
                payload: String::new(),
                proxy: "Proxy".into(),
            },
        ],
        providers: vec![
            RuleProviderInfo {
                name: "reject-ads".into(),
                behavior: "domain".into(),
                vehicle_type: "HTTP".into(),
                rule_count: 18_420,
                updated_at: Some("2026-11-29T10:00:00Z".into()),
            },
            RuleProviderInfo {
                name: "cn-cidr".into(),
                behavior: "ipcidr".into(),
                vehicle_type: "File".into(),
                rule_count: 4_200,
                updated_at: None,
            },
        ],
    }
}

fn sample_logs() -> VecDeque<LogEntry> {
    VecDeque::from([
        LogEntry {
            level: LogLevel::Debug,
            payload: "dialing 1.1.1.1:443 via DIRECT".into(),
            timestamp_unix_ms: 1_730_000_001_000,
        },
        LogEntry {
            level: LogLevel::Info,
            payload: "matched DOMAIN-SUFFIX github.com -> Proxy".into(),
            timestamp_unix_ms: 1_730_000_002_000,
        },
        LogEntry {
            level: LogLevel::Warning,
            payload: "UDP NAT table nearing capacity".into(),
            timestamp_unix_ms: 1_730_000_003_000,
        },
        LogEntry {
            level: LogLevel::Error,
            payload: "dial tcp github.com:443 i/o timeout".into(),
            timestamp_unix_ms: 1_730_000_004_000,
        },
    ])
}

#[gpui::test]
fn activity_view_telemetry_lease_lifecycle_and_zero_idle_on_drop(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let kernel = Arc::new(ActivityTestKernel::default());
    *kernel.rules_snapshot.lock().unwrap() = sample_rule_snapshot();

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-activity-lease"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    snapshots.publish_runtime(|r| {
        r.kernel_running = true;
        r.proxy_mode = ProxyMode::Rule;
    });

    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
    });

    // Before mounting ActivityView: zero Connections & Logs telemetry leases.
    cx.read(|cx| {
        let s = store.read(cx);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Connections), 0);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Logs), 0);
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, wrapper) = cx.open_material_window(opts, move |window, cx| {
        let shell_entity = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell = shell_entity.read(cx).shell_handle().clone();
        let sheet_host = shell_entity.read(cx).sheet_host().clone();
        let confirm_host = shell_entity.read(cx).confirm_host().clone();
        let view = cx.new(|cx| ActivityView::new(store_c, cmds_c, shell, cx));
        cx.new(|_| ActivityWithHosts {
            view: Some(view),
            sheet_host,
            confirm_host,
        })
    });
    let view = cx.read(|cx| wrapper.read(cx).view.clone().expect("ActivityView"));

    // 1. Mounts on Connections -> connections == 1, logs == 0.
    cx.read(|cx| {
        assert_eq!(view.read(cx).active_tab(), ActivityTab::Connections);
        let s = store.read(cx);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Connections), 1);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Logs), 0);
    });

    // 2. Switch to Rules -> connections == 0, logs == 0, triggers refresh_rules().
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.switch_tab(ActivityTab::Rules, cx));
        let _ = window.draw(cx);
    })
    .expect("switch to Rules draw");

    cx.read(|cx| {
        assert_eq!(view.read(cx).active_tab(), ActivityTab::Rules);
        let s = store.read(cx);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Connections), 0);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Logs), 0);
    });

    wait_until(
        cx,
        Duration::from_secs(2),
        "switching to Rules triggers refresh_rules",
        |_| *kernel.fetch_rules_calls.lock().unwrap() >= 1,
    );

    // 3. Switch to Logs -> connections == 0, logs == 1.
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.switch_tab(ActivityTab::Logs, cx));
        let _ = window.draw(cx);
    })
    .expect("switch to Logs draw");

    cx.read(|cx| {
        assert_eq!(view.read(cx).active_tab(), ActivityTab::Logs);
        let s = store.read(cx);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Connections), 0);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Logs), 1);
    });

    // 4. Drop ActivityView -> connections == 0, logs == 0.
    drop(view);
    cx.update_window(window, |_, window, cx| {
        wrapper.update(cx, |w, cx| {
            w.view = None;
            cx.notify();
        });
        let _ = window.draw(cx);
    })
    .expect("drop ActivityView draw");
    cx.run_until_parked();

    cx.read(|cx| {
        let s = store.read(cx);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Connections), 0);
        assert_eq!(s.telemetry_ref_count(TelemetryKind::Logs), 0);
    });

    cx.update_window(window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn activity_connections_rules_logs_full_workflow_and_bilingual_themes(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let kernel = Arc::new(ActivityTestKernel::default());
    *kernel.rules_snapshot.lock().unwrap() = sample_rule_snapshot();

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-activity-full"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = commands.subscribe_toasts();

    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, wrapper) = cx.open_material_window(opts, move |window, cx| {
        let shell_entity = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell = shell_entity.read(cx).shell_handle().clone();
        let sheet_host = shell_entity.read(cx).sheet_host().clone();
        let confirm_host = shell_entity.read(cx).confirm_host().clone();
        let view = cx.new(|cx| ActivityView::new(store_c, cmds_c, shell, cx));
        cx.new(|_| ActivityWithHosts {
            view: Some(view),
            sheet_host,
            confirm_host,
        })
    });

    let (view, sheet_host, confirm_host) = cx.read(|cx| {
        let host = wrapper.read(cx);
        (
            host.view.clone().expect("ActivityView captured"),
            host.sheet_host.clone(),
            host.confirm_host.clone(),
        )
    });

    // -------------------------------------------------------------------------
    // 1. Initial empty states across all 3 tabs + empty RuleProvidersSheet
    // -------------------------------------------------------------------------
    for tab in [
        ActivityTab::Connections,
        ActivityTab::Rules,
        ActivityTab::Logs,
    ] {
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |v, cx| v.switch_tab(tab, cx));
            let _ = window.draw(cx);
        })
        .expect("empty tab draw must succeed");
    }

    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.open_usage_history(window, cx));
        assert!(sheet_host.read(cx).is_open(cx));
        let _ = window.draw(cx);
        for id in [
            "usage-totals",
            "usage-processes",
            "usage-domains",
            "usage-preview",
        ] {
            assert!(
                gpui_base::test_support::find(window, &[], &id.into()).is_some(),
                "missing {id}"
            );
        }
        for id in ["usage-record-processes", "usage-record-domains"] {
            assert!(
                gpui_base::test_support::find(window, &[], &id.into()).is_none(),
                "unexpected {id}"
            );
        }
        sheet_host.update(cx, |h, cx| h.close(window, cx));
        let _empty_providers = view.update(cx, |v, cx| v.open_rule_providers_sheet(window, cx));
        assert!(sheet_host.read(cx).is_open(cx));
        let _ = window.draw(cx);
        sheet_host.update(cx, |h, cx| h.close(window, cx));
    })
    .expect("empty RuleProvidersSheet draw must succeed");

    // Populate runtime, proxies (for QuickRuleSheet policy choices), and activity data.
    snapshots.publish_runtime(|r| {
        r.kernel_running = true;
        r.proxy_mode = ProxyMode::Rule;
    });
    snapshots.publish_proxies(|p| {
        p.groups = vec![
            ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into(), "DIRECT".into()],
                hidden: false,
                test_url: None,
            },
            ProxyGroup {
                name: "Streaming".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into()],
                hidden: false,
                test_url: None,
            },
        ];
    });
    let conns = sample_connections();
    let rule_snap = sample_rule_snapshot();
    snapshots.publish_activity(|a| {
        a.connections = Arc::new(conns.clone());
        a.rules = Arc::new(rule_snap.rules.clone());
        a.rule_providers = Arc::new(rule_snap.providers.clone());
        a.logs = Arc::new(sample_logs());
    });

    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore syncs populated activity + proxies",
        |cx| {
            cx.read(|cx| {
                let s = store.read(cx);
                s.activity().connections.len() == 3
                    && s.activity().rules.len() == 3
                    && s.activity().logs.len() == 4
                    && s.proxies().groups.len() == 2
            })
        },
    );

    // -------------------------------------------------------------------------
    // 2. Connections tab: filter, protocol, sort, pause freeze, close, detail & quick rule
    // -------------------------------------------------------------------------
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.switch_tab(ActivityTab::Connections, cx));
        let _ = window.draw(cx);

        // Default sort is Rate descending: conn-1 (25.6KB/s), conn-3 (4.6KB/s), conn-2 (384B/s)
        let visible = view.read(cx).visible_connections(cx);
        assert_eq!(
            visible.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["conn-1", "conn-3", "conn-2"]
        );

        // Toggle Host sort -> Ascending: api.github.com (conn-1), crates.io (conn-3), dns.google (conn-2)
        view.update(cx, |v, cx| {
            v.toggle_connection_sort(ConnectionSortColumn::Host, cx)
        });
        assert_eq!(
            view.read(cx).connection_sort(),
            (ConnectionSortColumn::Host, SortDirection::Ascending)
        );
        let by_host = view.read(cx).visible_connections(cx);
        assert_eq!(
            by_host.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["conn-1", "conn-3", "conn-2"]
        );

        // Toggle Host again -> Descending
        view.update(cx, |v, cx| {
            v.toggle_connection_sort(ConnectionSortColumn::Host, cx)
        });
        assert_eq!(
            view.read(cx).connection_sort(),
            (ConnectionSortColumn::Host, SortDirection::Descending)
        );
        let by_host_desc = view.read(cx).visible_connections(cx);
        assert_eq!(by_host_desc[0].id, "conn-2");

        // Sort by Total descending -> conn-3 (988KB) first
        view.update(cx, |v, cx| {
            v.toggle_connection_sort(ConnectionSortColumn::Total, cx)
        });
        let by_total = view.read(cx).visible_connections(cx);
        assert_eq!(by_total[0].id, "conn-3");

        // Protocol filter UDP -> only conn-2
        view.update(cx, |v, cx| v.set_protocol_filter(ProtocolFilter::Udp, cx));
        let udp_only = view.read(cx).visible_connections(cx);
        assert_eq!(udp_only.len(), 1);
        assert_eq!(udp_only[0].id, "conn-2");
        let _ = window.draw(cx);

        // Search starts collapsed; toggle & Ctrl+F action open/close collapsible SearchBar cleanly
        let search_bar_id = gpui::ElementId::from((
            gpui::ElementId::from("activity-connections-search"),
            "inline-bar",
        ));
        assert!(!view.read(cx).is_search_open());
        assert!(
            gpui_base::test_support::find(window, &[], &search_bar_id).is_none(),
            "Collapsible inline SearchBar must be hidden when search is closed"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &"activity-connections-search-toggle".into()
            )
            .is_some(),
            "Connections dock must expose compact search toggle button"
        );
        view.update(cx, |v, cx| v.toggle_active_search(window, cx));
        assert!(view.read(cx).is_search_open());
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &search_bar_id).is_some(),
            "Collapsible inline SearchBar must render when search is open"
        );

        // Reset protocol to All, filter by keyword "github" -> conn-1
        view.update(cx, |v, cx| {
            v.set_protocol_filter(ProtocolFilter::All, cx);
            v.set_connections_query("github", window, cx);
        });
        assert_eq!(view.read(cx).connections_query(), "github");
        let gh_only = view.read(cx).visible_connections(cx);
        assert_eq!(gh_only.len(), 1);
        assert_eq!(gh_only[0].id, "conn-1");
        let _ = window.draw(cx);

        // Zero-match search renders search empty state
        view.update(cx, |v, cx| {
            v.set_connections_query("no-such-host-xyz", window, cx);
        });
        assert!(view.read(cx).visible_connections(cx).is_empty());
        let _ = window.draw(cx);

        // Closing search via toggle clears query and collapses search bar
        view.update(cx, |v, cx| v.toggle_active_search(window, cx));
        assert!(!view.read(cx).is_search_open());
        assert!(view.read(cx).connections_query().is_empty());
        assert_eq!(view.read(cx).visible_connections(cx).len(), 3);
        let _ = window.draw(cx);

        // Focus ActivityView so we can test the real Ctrl+F keybinding below
        let focus_handle = view.read(cx).focus_handle().clone();
        focus_handle.focus(window, cx);
        let _ = window.draw(cx);
    })
    .expect("connections filter/sort/pause draw must succeed");

    // Real Ctrl+F keystroke opens & focuses collapsible search cleanly
    {
        let mut vcx = gpui::VisualTestContext::from_window(window, cx);
        vcx.simulate_keystrokes("ctrl-f");
        vcx.read(|cx| {
            assert!(
                view.read(cx).is_search_open(),
                "Ctrl+F must open Activity search bar"
            );
        });
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.toggle_active_search(window, cx));
            assert!(!view.read(cx).is_search_open());
            // Re-enable pause freeze for the snapshot-freeze check below
            view.update(cx, |v, cx| v.toggle_connections_pause(cx));
            assert!(view.read(cx).is_connections_paused());
            let _ = window.draw(cx);
        });
    }

    // Mutate snapshot while paused: visible_connections must remain frozen at 3!
    snapshots.publish_activity(|a| {
        Arc::make_mut(&mut a.connections).truncate(1);
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore sees truncated live connections",
        |cx| cx.read(|cx| store.read(cx).activity().connections.len() == 1),
    );
    cx.read(|cx| {
        assert_eq!(
            view.read(cx).visible_connections(cx).len(),
            3,
            "paused snapshot must freeze displayed connections"
        );
    });

    // Target inspection from a frozen row returns to live results, even when the row is gone.
    cx.update_window(window, |_, window, cx| {
        let detail = view.update(cx, |v, cx| {
            v.set_protocol_filter(ProtocolFilter::Udp, cx);
            v.open_connection_detail(conns[1].clone(), window, cx)
        });
        detail.update(cx, |d, cx| d.view_same_target(window, cx));
        assert_eq!(
            view.read(cx).connections_query(),
            format!("host:{}", conns[1].host)
        );
        assert_eq!(view.read(cx).protocol_filter(), ProtocolFilter::All);
        assert!(!view.read(cx).is_connections_paused());
        view.update(cx, |v, cx| v.set_connections_query("", window, cx));
        assert_eq!(view.read(cx).visible_connections(cx).len(), 1);
        let _ = window.draw(cx);
    })
    .expect("resume connections draw");

    snapshots.publish_activity(|a| {
        a.connections = Arc::new(conns.clone());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore restores 3 connections",
        |cx| cx.read(|cx| store.read(cx).activity().connections.len() == 3),
    );

    // Close single connection & Close All confirmation dialog
    cx.update_window(window, |_, window, cx| {
        view.read(cx).close_connection("conn-2");
        view.update(cx, |v, cx| v.confirm_close_all_connections(window, cx));
        assert!(confirm_host.read(cx).is_open(cx));
        let _ = window.draw(cx);
        confirm_host.update(cx, |h, cx| h.close(window, cx));
    })
    .expect("close connection & confirm dialog draw");
    commands.close_connection(None);

    wait_until(
        cx,
        Duration::from_secs(2),
        "single and all close_connection reach kernel",
        |_| {
            let calls = kernel.closed_connections.lock().unwrap();
            calls.contains(&Some("conn-2".into())) && calls.contains(&None)
        },
    );

    // Open ConnectionDetailSheet -> transition to QuickRuleSheet -> submit AddQuickRule
    let quick_sheet = cx
        .update_window(window, |_, window, cx| {
            let detail = view.update(cx, |v, cx| {
                v.open_connection_detail(conns[0].clone(), window, cx)
            });
            assert!(sheet_host.read(cx).is_open(cx));
            let _ = window.draw(cx);
            for selectable_id in [
                "conn-detail-host",
                "conn-detail-sniff-host",
                "conn-detail-source",
                "conn-detail-dest",
                "conn-detail-rule",
                "conn-detail-rule-source",
                "conn-detail-process-path",
            ] {
                assert!(
                    gpui_base::test_support::find(window, &[], &selectable_id.into()).is_some(),
                    "ConnectionDetailSheet must render SelectableText `{selectable_id}`"
                );
            }

            let qr = detail.update(cx, |d, cx| d.open_quick_rule(window, cx));
            assert!(sheet_host.read(cx).is_open(cx));
            assert_eq!(qr.read(cx).candidates().len(), 5);
            assert!(
                qr.read(cx)
                    .candidates()
                    .iter()
                    .any(|c| c.kind == "PROCESS-PATH")
            );
            let options = qr.read(cx).policy_options(cx);
            assert!(options.contains(&"DIRECT".to_owned()));
            assert!(options.contains(&"REJECT".to_owned()));
            assert!(options.contains(&"Proxy".to_owned()));
            assert!(options.contains(&"Streaming".to_owned()));

            qr.update(cx, |s, cx| {
                s.select_candidate(1, cx); // DOMAIN-SUFFIX, github.com
                s.select_policy("Removed group", cx);
                assert!(!s.submit(window, cx));
                s.select_policy("Proxy", cx);
            });
            assert_eq!(
                qr.read(cx).preview_rule().as_deref(),
                Some("DOMAIN-SUFFIX,github.com,Proxy")
            );
            let _ = window.draw(cx);

            assert!(qr.update(cx, |s, cx| s.submit(window, cx)));
            qr
        })
        .expect("detail sheet & quick rule sheet workflow");

    wait_until(
        cx,
        Duration::from_secs(3),
        "AddQuickRule persists the rule and keeps verification open",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .profiles()
                    .quick_rules
                    .contains(&"DOMAIN-SUFFIX,github.com,Proxy".to_owned())
                    && sheet_host.read(cx).is_open(cx)
                    && quick_sheet.read(cx).verification().is_some()
            })
        },
    );

    let quick_rule_toast = toast_rx
        .try_recv()
        .expect("quick rule submission must emit info toast");
    assert!(!quick_rule_toast.is_error);
    assert!(
        quick_rule_toast
            .message
            .contains("DOMAIN-SUFFIX,github.com,Proxy")
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(quick_sheet.read(cx).verification().unwrap().stale());
        assert!(quick_sheet.update(cx, |s, cx| s.undo_submission(window, cx)));
    })
    .expect("undo from verification");
    wait_until(
        cx,
        Duration::from_secs(3),
        "undo restores prior quick rules",
        |cx| {
            cx.read(|cx| {
                !sheet_host.read(cx).is_open(cx) && store.read(cx).profiles().quick_rules.is_empty()
            })
        },
    );
    drop(quick_sheet);

    // Verify ConnectionDetailSheet::close_connection closes both connection and sheet.
    cx.update_window(window, |_, window, cx| {
        let detail = view.update(cx, |v, cx| {
            v.open_connection_detail(conns[2].clone(), window, cx)
        });
        assert!(sheet_host.read(cx).is_open(cx));
        let _ = window.draw(cx);
        detail.update(cx, |d, cx| d.close_connection(window, cx));
        assert!(!sheet_host.read(cx).is_open(cx));
    })
    .expect("ConnectionDetailSheet close_connection draw");

    wait_until(
        cx,
        Duration::from_secs(2),
        "ConnectionDetailSheet close_connection reaches kernel",
        |_| {
            kernel
                .closed_connections
                .lock()
                .unwrap()
                .contains(&Some("conn-3".into()))
        },
    );

    // -------------------------------------------------------------------------
    // 3. Rules tab: search, copy, RuleProvidersSheet update single & all
    // -------------------------------------------------------------------------
    let providers_sheet = cx
        .update_window(window, |_, window, cx| {
            view.update(cx, |v, cx| v.switch_tab(ActivityTab::Rules, cx));
            let _ = window.draw(cx);

            view.update(cx, |v, cx| v.set_rules_query("10.0.0.0", window, cx));
            let filtered = view.read(cx).visible_rules(cx);
            assert_eq!(filtered.len(), 1);
            assert_eq!(filtered[0].0, 2); // preserves 1-based original index
            let _ = window.draw(cx);

            view.update(cx, |v, cx| v.copy_rule(&filtered[0].1, cx));
            assert_eq!(
                cx.read_from_clipboard().and_then(|c| c.text()),
                Some("IP-CIDR,10.0.0.0/8,DIRECT".to_owned())
            );

            // Clear search & open RuleProvidersSheet
            view.update(cx, |v, cx| v.set_rules_query("", window, cx));
            let sheet = view.update(cx, |v, cx| v.open_rule_providers_sheet(window, cx));
            assert!(sheet_host.read(cx).is_open(cx));
            let _ = window.draw(cx);

            sheet.read(cx).update_provider("reject-ads");
            sheet.read(cx).update_all_providers();
            sheet
        })
        .expect("rules search, copy, and providers sheet workflow");
    drop(providers_sheet);

    wait_until(
        cx,
        Duration::from_secs(2),
        "rule provider updates reach kernel",
        |_| {
            let calls = kernel.updated_providers.lock().unwrap();
            calls.contains(&(ProviderKind::Rule, "reject-ads".into()))
                && calls.contains(&(ProviderKind::Rule, "cn-cidr".into()))
        },
    );

    cx.update_window(window, |_, window, cx| {
        sheet_host.update(cx, |h, cx| h.close(window, cx));
    })
    .unwrap();

    // -------------------------------------------------------------------------
    // 4. Logs tab: level filter, search, reverse order, copy, pause & clear
    // -------------------------------------------------------------------------
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.switch_tab(ActivityTab::Logs, cx));
        let _ = window.draw(cx);

        // Reverse chronological order: Error (4000ms) first, Debug (1000ms) last
        let all_logs = view.read(cx).visible_logs(cx);
        assert_eq!(all_logs.len(), 4);
        assert_eq!(all_logs[0].level, LogLevel::Error);
        assert_eq!(all_logs[3].level, LogLevel::Debug);
        assert!(
            gpui_base::test_support::find(window, &[], &("activity-log-payload", 0usize).into())
                .is_some(),
            "Logs rows must render native SelectableText payloads"
        );

        // Copy log line
        view.update(cx, |v, cx| v.copy_log_entry(&all_logs[0], cx));
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()),
            Some("[ERROR] dial tcp github.com:443 i/o timeout".to_owned())
        );

        // Level filter Warning (`>= Warning` includes Error + Warning)
        view.update(cx, |v, cx| {
            v.set_log_level_filter(LogLevelFilter::Warning, cx)
        });
        let warns = view.read(cx).visible_logs(cx);
        assert_eq!(warns.len(), 2);
        assert_eq!(warns[0].level, LogLevel::Error);
        assert_eq!(warns[1].level, LogLevel::Warning);
        let _ = window.draw(cx);

        // Reset level to All, search "github" -> 2 entries (Error + Info)
        view.update(cx, |v, cx| {
            v.set_log_level_filter(LogLevelFilter::All, cx);
            v.set_logs_query("github", window, cx);
        });
        assert_eq!(view.read(cx).visible_logs(cx).len(), 2);
        let _ = window.draw(cx);

        // Clear search and pause
        view.update(cx, |v, cx| {
            v.set_logs_query("", window, cx);
            v.toggle_logs_pause(cx);
        });
        assert!(view.read(cx).is_logs_paused());
    })
    .expect("logs filter, copy, and pause draw");

    // Push a 5th log while paused -> visible_logs must stay at 4
    snapshots.publish_activity(|a| {
        Arc::make_mut(&mut a.logs).push_back(LogEntry {
            level: LogLevel::Info,
            payload: "new log while paused".into(),
            timestamp_unix_ms: 1_730_000_005_000,
        });
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives 5th log entry",
        |cx| cx.read(|cx| store.read(cx).activity().logs.len() == 5),
    );
    cx.read(|cx| {
        assert_eq!(view.read(cx).visible_logs(cx).len(), 4);
    });

    // Clear logs dispatches clear_logs() and clears paused buffer
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.clear_logs(cx));
        assert!(view.read(cx).visible_logs(cx).is_empty());
        let _ = window.draw(cx);
    })
    .expect("clear logs draw");

    wait_until(
        cx,
        Duration::from_secs(2),
        "clear_logs empties ActivitySlice::logs",
        |cx| cx.read(|cx| store.read(cx).activity().logs.is_empty()),
    );

    // -------------------------------------------------------------------------
    // 5. Render all 3 tabs across en-US / zh-CN and Light / Dark themes
    // -------------------------------------------------------------------------
    snapshots.publish_activity(|a| {
        a.connections = Arc::new(conns);
        a.rules = Arc::new(rule_snap.rules);
        a.rule_providers = Arc::new(rule_snap.providers);
        a.logs = Arc::new(sample_logs());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore repopulates activity for theme/locale matrix",
        |cx| cx.read(|cx| !store.read(cx).activity().logs.is_empty()),
    );

    for (locale, mode) in [
        ("en-US", AppearanceMode::Light),
        ("en-US", AppearanceMode::Dark),
        ("zh-CN", AppearanceMode::Light),
        ("zh-CN", AppearanceMode::Dark),
    ] {
        verve_app::i18n::apply_locale(locale);
        cx.update(|cx| {
            let theme = build_material_theme(
                mode,
                Some(DEFAULT_SEED_ARGB),
                matches!(mode, AppearanceMode::Dark),
            );
            apply_theme(theme, cx);
        });
        for tab in [
            ActivityTab::Connections,
            ActivityTab::Rules,
            ActivityTab::Logs,
        ] {
            cx.update_window(window, |_, window, cx| {
                view.update(cx, |v, cx| v.switch_tab(tab, cx));
                let _ = window.draw(cx);
            })
            .expect("bilingual dual-theme draw must succeed");
        }
    }

    // Restore default locale and clean up cleanly.
    verve_app::i18n::apply_locale("zh-CN");
    cx.update_window(window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn rules_quick_rules_manager_target_filter_and_proxy_group_jump(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let kernel = Arc::new(ActivityTestKernel::default());
    *kernel.rules_snapshot.lock().unwrap() = sample_rule_snapshot();

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-rules-ux"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let sheet_commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = sheet_commands.subscribe_toasts();

    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
    });

    let mut rules = sample_rule_snapshot().rules;
    rules.push(RuleEntry {
        kind: "DOMAIN-SUFFIX".into(),
        payload: "netflix.com".into(),
        proxy: "Streaming".into(),
    });
    snapshots.publish_activity(|a| {
        a.rules = Arc::new(rules.clone());
        a.rules_rev += 1;
    });
    snapshots.publish_proxies(|p| {
        p.groups = vec![
            ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into(), "DIRECT".into()],
                hidden: false,
                test_url: None,
            },
            ProxyGroup {
                name: "Streaming".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into()],
                hidden: false,
                test_url: None,
            },
        ];
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives rules and proxy groups",
        |cx| {
            cx.read(|cx| {
                store.read(cx).activity().rules.len() == 4
                    && store.read(cx).proxies().groups.len() == 2
            })
        },
    );

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell_entity) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    // Navigate to Activity -> Rules
    let activity_view = cx
        .update_window(window, |_, window, cx| {
            shell_entity.update(cx, |shell, cx| {
                shell.navigate(RouteId::Activity, window, cx);
            });
            let activity = shell_entity
                .read(cx)
                .active_activity_view()
                .expect("ActivityView must be mounted");
            activity.update(cx, |view, cx| view.switch_tab(ActivityTab::Rules, cx));
            let _ = window.draw(cx);
            activity
        })
        .expect("mount Activity -> Rules");

    // 1. Target-policy filter chips & combined keyword filtering
    let buckets = collect_rule_target_buckets(&rules, 12);
    assert_eq!(buckets.len(), 3);
    assert_eq!(buckets[0], ("Proxy".to_owned(), 2));

    cx.update_window(window, |_, window, cx| {
        assert_eq!(activity_view.read(cx).visible_rules(cx).len(), 4);

        activity_view.update(cx, |v, cx| {
            v.set_rules_target_filter(Some("Proxy".into()), cx)
        });
        assert_eq!(activity_view.read(cx).rules_target_filter(), Some("Proxy"));
        let proxy_rules = activity_view.read(cx).visible_rules(cx);
        assert_eq!(proxy_rules.len(), 2);
        assert!(proxy_rules.iter().all(|(_, r)| r.proxy == "Proxy"));
        let _ = window.draw(cx);

        // Combine target filter with keyword search
        activity_view.update(cx, |v, cx| v.set_rules_query("github", window, cx));
        let narrow = activity_view.read(cx).visible_rules(cx);
        assert_eq!(narrow.len(), 1);
        assert_eq!(narrow[0].1.payload, "github.com");
        let _ = window.draw(cx);

        // Reset both filters
        activity_view.update(cx, |v, cx| {
            v.set_rules_query("", window, cx);
            v.set_rules_target_filter(None, cx);
        });
        assert_eq!(activity_view.read(cx).visible_rules(cx).len(), 4);
        let _ = window.draw(cx);
    })
    .expect("target policy filtering");

    // 2. Quick Rules Management Sheet: view, add (manual + MATCH), and delete
    let manage_sheet = cx
        .update_window(window, |_, window, cx| {
            activity_view.update(cx, |v, cx| v.open_fragments(window, cx));
            assert!(shell_entity.read(cx).sheet_host().read(cx).is_open(cx));
            let _ = window.draw(cx);

            // Verify ActivityView opens QuickRulesManageSheet into ShellHandle's SideSheetHost
            let view_sheet =
                activity_view.update(cx, |v, cx| v.open_quick_rules_manage_sheet(window, cx));
            assert!(shell_entity.read(cx).sheet_host().read(cx).is_open(cx));
            assert!(view_sheet.read(cx).saved_rules(cx).is_empty());
            let _ = window.draw(cx);
            drop(view_sheet);

            // Mount a sheet backed by `sheet_commands` so we can assert exact snackbar toasts
            // without racing AppShell's background snackbar drainer.
            let sheet =
                cx.new(|cx| QuickRulesManageSheet::new(store.clone(), sheet_commands.clone(), cx));
            assert!(sheet.read(cx).saved_rules(cx).is_empty());

            // Empty payload rejected for DOMAIN-SUFFIX
            assert!(!sheet.update(cx, |s, cx| s.add_rule(window, cx)));

            sheet.update(cx, |s, cx| {
                s.select_rule_type("RULE-SET", cx);
                s.set_payload("work", window, cx);
                s.select_policy("DIRECT", cx);
                assert_eq!(s.preview_rule().as_deref(), Ok("RULE-SET,work,DIRECT"));
                s.select_rule_type("OR", cx);
                s.select_policy("Proxy", cx);
                s.set_payload("((DOMAIN,example.org))", window, cx);
                assert!(!s.add_rule(window, cx));
                s.set_payload("((DOMAIN,example.org),(NETWORK,TCP))", window, cx);
                assert_eq!(
                    s.preview_rule().as_deref(),
                    Ok("OR,((DOMAIN,example.org),(NETWORK,TCP)),Proxy")
                );
            });

            // Add manual DOMAIN-SUFFIX rule
            sheet.update(cx, |s, cx| {
                s.select_rule_type("DOMAIN-SUFFIX", cx);
                s.set_payload("example.com", window, cx);
                s.select_policy("Proxy", cx);
            });
            assert_eq!(
                sheet.read(cx).preview_rule().as_deref(),
                Ok("DOMAIN-SUFFIX,example.com,Proxy")
            );
            assert!(sheet.update(cx, |s, cx| s.add_rule(window, cx)));
            // Busy guard prevents duplicate in-flight submission
            assert!(!sheet.update(cx, |s, cx| s.add_rule(window, cx)));
            let _ = window.draw(cx);
            sheet
        })
        .expect("open QuickRulesManageSheet and add rule");

    wait_until(
        cx,
        Duration::from_secs(3),
        "manual quick rule persisted to SettingsSlice",
        |cx| {
            cx.read(|cx| {
                !manage_sheet.read(cx).is_busy()
                    && store
                        .read(cx)
                        .settings()
                        .syncable
                        .effective_quick_rules(None)
                        .contains(&"DOMAIN-SUFFIX,example.com,Proxy".to_owned())
            })
        },
    );

    let note_button = cx
        .update_window(window, |_, window, cx| {
            let _ = window.draw(cx);
            let id = &store.read(cx).settings().syncable.quick_rules[0].id;
            let key = gpui::SharedString::from(format!("quick-rule-note-{id}"));
            gpui_base::test_support::find(window, &[], &key.into())
                .expect("note button")
                .bounds()
                .center()
        })
        .unwrap();
    {
        let mut visual = gpui::VisualTestContext::from_window(window, cx);
        visual.simulate_click(note_button, gpui::Modifiers::default());
        visual.simulate_input("office");
        visual.simulate_keystrokes("enter");
    }
    wait_until(
        cx,
        Duration::from_secs(3),
        "note saved from the visible row",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.quick_rules[0].note == "office"),
    );

    cx.update_window(window, |_, window, cx| {
        assert!(manage_sheet.read(cx).payload().is_empty());
        manage_sheet.update(cx, |s, cx| {
            s.set_payload("EXAMPLE.com", window, cx);
            s.select_policy("Proxy", cx);
            assert!(!s.add_rule(window, cx), "same-scope duplicate");
            s.select_policy("Removed group", cx);
            assert!(!s.add_rule(window, cx), "missing policy");
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    // Drain added toast
    let mut saw_added_toast = false;
    while let Ok(toast) = toast_rx.try_recv() {
        if !toast.is_error && toast.message.contains("DOMAIN-SUFFIX,example.com,Proxy") {
            saw_added_toast = true;
        }
    }
    assert!(saw_added_toast, "adding quick rule must emit info snackbar");

    // MATCH is rejected so quick rules cannot shadow all subsequent rules; IP-CIDR auto-appends `,no-resolve`
    cx.update_window(window, |_, window, cx| {
        assert_eq!(manage_sheet.read(cx).payload(), "EXAMPLE.com");
        manage_sheet.update(cx, |s, cx| {
            s.select_rule_type("MATCH", cx);
            s.select_policy("DIRECT", cx);
        });
        assert!(manage_sheet.read(cx).preview_rule().is_err());
        assert!(!manage_sheet.update(cx, |s, cx| s.add_rule(window, cx)));

        manage_sheet.update(cx, |s, cx| {
            s.select_rule_type("IP-CIDR", cx);
            s.set_payload("1.1.1.1/32", window, cx);
            s.select_policy("DIRECT", cx);
        });
        assert_eq!(
            manage_sheet.read(cx).preview_rule().as_deref(),
            Ok("IP-CIDR,1.1.1.1/32,DIRECT,no-resolve")
        );
        assert!(manage_sheet.update(cx, |s, cx| s.add_rule(window, cx)));
        let _ = window.draw(cx);
    })
    .expect("add IP-CIDR quick rule with no-resolve");

    wait_until(
        cx,
        Duration::from_secs(3),
        "IP-CIDR quick rule persisted",
        |cx| {
            cx.read(|cx| {
                !manage_sheet.read(cx).is_busy() && manage_sheet.read(cx).saved_rules(cx).len() == 2
            })
        },
    );

    let domain = "DOMAIN-SUFFIX,example.com,Proxy";
    for action in [
        verve_core::QuickRuleAction::MoveUp,
        verve_core::QuickRuleAction::SetEnabled(false),
    ] {
        cx.update_window(window, |_, window, cx| {
            assert!(manage_sheet.update(cx, |s, cx| s.edit_rule(
                domain.into(),
                action,
                window,
                cx
            )));
            assert!(!manage_sheet.update(cx, |s, cx| s.remove_rule(domain, window, cx)));
        })
        .expect("edit saved rule");
        wait_until(
            cx,
            Duration::from_secs(3),
            "rule retains its position while paused",
            |cx| {
                cx.read(|cx| {
                    let sheet = manage_sheet.read(cx);
                    let enabled = action == verve_core::QuickRuleAction::MoveUp;
                    !sheet.is_busy()
                        && sheet.saved_rules(cx).first().is_some_and(|r| r == domain)
                        && store
                            .read(cx)
                            .settings()
                            .syncable
                            .quick_rules
                            .first()
                            .is_some_and(|r| {
                                r.rule == domain && r.enabled == enabled && r.note == "office"
                            })
                })
            },
        );
    }

    // Delete DOMAIN-SUFFIX,example.com,Proxy via remove_quick_rule
    cx.update_window(window, |_, window, cx| {
        assert!(manage_sheet.update(cx, |s, cx| {
            s.remove_rule("DOMAIN-SUFFIX,example.com,Proxy", window, cx)
        }));
        // Busy guard blocks concurrent deletion
        assert!(!manage_sheet.update(cx, |s, cx| {
            s.remove_rule("IP-CIDR,1.1.1.1/32,DIRECT,no-resolve", window, cx)
        }));
        let _ = window.draw(cx);
    })
    .expect("delete quick rule");

    wait_until(
        cx,
        Duration::from_secs(3),
        "removed quick rule disappears from SettingsSlice",
        |cx| {
            cx.read(|cx| {
                !manage_sheet.read(cx).is_busy()
                    && store
                        .read(cx)
                        .settings()
                        .syncable
                        .effective_quick_rules(None)
                        == vec!["IP-CIDR,1.1.1.1/32,DIRECT,no-resolve"]
            })
        },
    );

    let mut saw_removed_toast = false;
    while let Ok(toast) = toast_rx.try_recv() {
        if !toast.is_error && toast.message.contains("DOMAIN-SUFFIX,example.com,Proxy") {
            saw_removed_toast = true;
        }
    }
    assert!(
        saw_removed_toast,
        "removing quick rule must emit info snackbar"
    );
    drop(manage_sheet);

    // 3. Jump from a rule target to its matching proxy group
    cx.update_window(window, |_, window, cx| {
        // Non-group built-in target DIRECT does not jump
        assert!(!activity_view.update(cx, |v, cx| v.jump_to_proxy_group("DIRECT", window, cx)));
        assert_eq!(shell_entity.read(cx).active_route(), RouteId::Activity);

        // Existing proxy group "Streaming" jumps to Proxies and highlights the group
        assert!(activity_view.update(cx, |v, cx| v.jump_to_proxy_group("Streaming", window, cx)));
        assert_eq!(shell_entity.read(cx).active_route(), RouteId::Proxies);
        assert!(!shell_entity.read(cx).sheet_host().read(cx).is_open(cx));

        let proxies_view = shell_entity
            .read(cx)
            .active_proxies_view()
            .expect("ProxiesView must be mounted after jump");
        assert_eq!(proxies_view.read(cx).highlighted_group(), Some("Streaming"));
        let _ = window.draw(cx);
    })
    .expect("jump to proxy group");

    verve_app::i18n::apply_locale("zh-CN");
    cx.update_window(window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn activity_b14_rule_providers_locate_progress_logs_threshold_soft_pause_export_and_session(
    cx: &mut TestAppContext,
) {
    use verve_core::{RuleProviderBatchProgress, RuleProviderUpdateState};

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let kernel = Arc::new(ActivityTestKernel::default());
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-activity-b14"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_hub = handle.telemetry().clone();
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(telemetry_hub.clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    snapshots.publish_runtime(|r| {
        r.kernel_running = true;
    });
    snapshots.publish_settings(|s| {
        s.syncable.log_level = "warning".into();
    });
    snapshots.publish_activity(|a| {
        a.rules = Arc::new(vec![
            RuleEntry {
                kind: "RULE-SET".into(),
                payload: "reject".into(),
                proxy: "REJECT".into(),
            },
            RuleEntry {
                kind: "DOMAIN-SUFFIX".into(),
                payload: "github.com".into(),
                proxy: "Proxy".into(),
            },
        ]);
        a.rule_providers = Arc::new(vec![
            RuleProviderInfo {
                name: "reject".into(),
                behavior: "domain".into(),
                vehicle_type: "HTTP".into(),
                rule_count: 15_000,
                updated_at: Some("2026-04-15T12:00:00Z".into()),
            },
            RuleProviderInfo {
                name: "direct".into(),
                behavior: "ipcidr".into(),
                vehicle_type: "HTTP".into(),
                rule_count: 3_200,
                updated_at: Some("2026-04-15T11:30:00+08:00".into()),
            },
        ]);
        a.rule_provider_batch = Some(RuleProviderBatchProgress {
            completed: 1,
            total: 2,
        });
        a.rule_provider_updates
            .insert("reject".into(), RuleProviderUpdateState::Updating);
        a.rule_provider_updates.insert(
            "direct".into(),
            RuleProviderUpdateState::Failed {
                message: "HTTP 502 upstream error".into(),
            },
        );
        let mut seeded_logs = VecDeque::from([
            LogEntry {
                level: LogLevel::Debug,
                payload: "debug github noise".into(),
                timestamp_unix_ms: 1_730_000_001_000,
            },
            LogEntry {
                level: LogLevel::Info,
                payload: "info github Bearer Secret999".into(),
                timestamp_unix_ms: 1_730_000_002_000,
            },
            LogEntry {
                level: LogLevel::Warning,
                payload: "warn github Bearer Secret999".into(),
                timestamp_unix_ms: 1_730_000_003_000,
            },
            LogEntry {
                level: LogLevel::Error,
                payload: "error github timeout".into(),
                timestamp_unix_ms: 1_730_000_004_000,
            },
        ]);
        for i in 0..20_u64 {
            seeded_logs.push_back(LogEntry {
                level: LogLevel::Warning,
                payload: format!("warn github historical entry #{i}"),
                timestamp_unix_ms: 1_730_000_004_100 + i,
            });
        }
        a.logs = Arc::new(seeded_logs);
    });

    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore loads B14 activity state",
        |cx| {
            cx.read(|cx| {
                store.read(cx).activity().rule_providers.len() == 2
                    && store.read(cx).settings().syncable.log_level == "warning"
            })
        },
    );

    use gpui_material::test::TestAppContextExt as _;
    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell_entity) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    // 1. Navigate to Activity -> Rules: verify RULE-SET locate button + RuleProvidersSheet
    //    highlighted row, relative updated_at, batch progress pill, and failure pill.
    let mut located_sheet = None;
    cx.update_window(window, |_, window, cx| {
        shell_entity.update(cx, |s, cx| s.navigate(RouteId::Activity, window, cx));
        let activity_view = shell_entity
            .read(cx)
            .active_activity_view()
            .expect("ActivityView mounted");
        activity_view.update(cx, |v, cx| {
            v.switch_tab(ActivityTab::Rules, cx);
            v.set_rules_target_filter(Some("REJECT".into()), cx);
            v.set_rules_query("reject", window, cx);
        });
        let _ = window.draw(cx);
        let sheet = activity_view
            .update(cx, |v, cx| v.locate_rule_provider("reject", window, cx))
            .expect("known RULE-SET provider must open RuleProvidersSheet");
        assert_eq!(sheet.read(cx).highlighted_provider(), Some("reject"));
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &"rule-provider-highlighted".into())
                .is_some(),
            "located rule provider row must render highlight marker"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &"rule-providers-batch-progress".into())
                .is_some(),
            "batch progress pill must render while rule_provider_batch is active"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &"rule-provider-error-1".into()).is_some(),
            "failed rule provider row must render error pill"
        );
        located_sheet = Some(sheet);
    })
    .expect("rules locate + provider progress draw");
    drop(located_sheet);

    // 2. Switch to Logs: verify >= Warning threshold, scroll-away soft-pause + "N new logs" pill,
    //    jump-to-top resume, and WYSIWYG filtered sanitized export.
    let export_path = dir.path().join("b14-wysiwyg-logs.txt");
    cx.update_window(window, |_, window, cx| {
        let sheet_host = shell_entity.read(cx).sheet_host().clone();
        sheet_host.update(cx, |h, cx| h.close(window, cx));
        let activity_view = shell_entity
            .read(cx)
            .active_activity_view()
            .expect("ActivityView mounted");
        activity_view.update(cx, |v, cx| {
            v.switch_tab(ActivityTab::Logs, cx);
            v.set_log_level_filter(LogLevelFilter::Warning, cx);
            v.set_logs_query("github", window, cx);
        });
        let _ = window.draw(cx);
        assert_eq!(activity_view.read(cx).visible_logs(cx).len(), 22);

        // Engage scroll-away auto soft-pause.
        assert!(activity_view.update(cx, |v, cx| v.sync_logs_scroll_pause(64.0, cx)));
        assert!(activity_view.read(cx).is_logs_paused());
        assert!(activity_view.read(cx).is_logs_auto_paused());
        let _ = window.draw(cx);
    })
    .expect("logs threshold + soft-pause draw");

    // Push 1 matching Warning + 1 non-matching Debug while soft-paused.
    snapshots.publish_activity(|a| {
        let logs = Arc::make_mut(&mut a.logs);
        logs.push_back(LogEntry {
            level: LogLevel::Debug,
            payload: "debug github ignored by warning filter".into(),
            timestamp_unix_ms: 1_730_000_005_000,
        });
        logs.push_back(LogEntry {
            level: LogLevel::Warning,
            payload: "warn github fresh packet".into(),
            timestamp_unix_ms: 1_730_000_006_000,
        });
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives 2 new logs while soft-paused",
        |cx| cx.read(|cx| store.read(cx).activity().logs.len() == 26),
    );

    cx.update_window(window, |_, window, cx| {
        let activity_view = shell_entity
            .read(cx)
            .active_activity_view()
            .expect("ActivityView mounted");
        assert_eq!(activity_view.read(cx).visible_logs(cx).len(), 22);
        assert_eq!(activity_view.read(cx).pending_new_logs_count(cx), 1);
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &"activity-logs-new-banner".into())
                .is_some(),
            "floating 'N new logs' pill must render when new matching logs arrive while paused"
        );

        // Click-to-top resume restores live tailing and hides the banner.
        activity_view.update(cx, |v, cx| v.jump_logs_to_top_and_resume(cx));
        assert!(!activity_view.read(cx).is_logs_paused());
        assert_eq!(activity_view.read(cx).visible_logs(cx).len(), 23);
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &"activity-logs-new-banner".into())
                .is_none(),
            "floating banner must hide once resumed at top"
        );

        // Export WYSIWYG filtered logs.
        activity_view.update(cx, |v, cx| {
            v.export_logs_text_to(export_path.clone(), window, cx);
        });
    })
    .expect("logs new-banner + resume + export draw");

    wait_until(
        cx,
        Duration::from_secs(3),
        "WYSIWYG filtered log export written",
        |_| export_path.exists(),
    );
    let exported = std::fs::read_to_string(&export_path).expect("read exported filtered logs");
    assert_eq!(exported.lines().count(), 23);
    assert!(exported.contains("[WARN] warn github Bearer <REDACTED>"));
    assert!(exported.contains("[ERROR] error github timeout"));
    assert!(exported.contains("[WARN] warn github fresh packet"));
    assert!(!exported.contains("Secret999"));
    assert!(!exported.contains("[DEBUG]"));
    assert!(!exported.contains("[INFO]"));

    // 3. Navigate away from Activity -> TelemetryKind::Logs lease refcount drops to 0!
    //    Navigate back -> feature-local RulesSession / LogsSession preserve filter state cleanly.
    cx.update_window(window, |_, window, cx| {
        assert!(telemetry_hub.ref_count(TelemetryKind::Logs) >= 1);
        shell_entity.update(cx, |s, cx| s.navigate(RouteId::Overview, window, cx));
        let _ = window.draw(cx);
    })
    .expect("navigate away from Activity");
    cx.run_until_parked();
    assert_eq!(
        telemetry_hub.ref_count(TelemetryKind::Logs),
        0,
        "leaving Activity must drop Logs TelemetryLease back to 0"
    );

    cx.update_window(window, |_, window, cx| {
        shell_entity.update(cx, |s, cx| s.navigate(RouteId::Activity, window, cx));
        let remounted = shell_entity
            .read(cx)
            .active_activity_view()
            .expect("ActivityView remounted");
        assert_eq!(remounted.read(cx).rules_target_filter(), Some("REJECT"));
        assert_eq!(remounted.read(cx).rules_query(), "reject");
        assert_eq!(
            remounted.read(cx).log_level_filter(),
            LogLevelFilter::Warning
        );
        assert_eq!(remounted.read(cx).logs_query(), "github");
        assert!(!remounted.read(cx).is_logs_paused());
        let _ = window.draw(cx);
        window.remove_window();
    })
    .expect("remounted Activity preserves feature-local filter state");
    cx.run_until_parked();

    verve_app::i18n::apply_locale("zh-CN");
    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn activity_b3_traffic_stats_four_modes_drill_down_quick_rule_reset_and_lease_cleanup(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let kernel = Arc::new(ActivityTestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-b3-stats"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry = handle.telemetry().clone();
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(telemetry.clone());
    let shell_commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = commands.subscribe_toasts();

    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
    });

    let conns = sample_connections();
    let closed_only = ClosedConnectionInfo {
        info: ConnectionInfo {
            id: "conn-closed-1".into(),
            host: "closed-only.example".into(),
            destination_ip: Some("203.0.113.9".into()),
            destination_port: Some(443),
            source_ip: "127.0.0.1".into(),
            source_port: "52001".into(),
            process: "legacy.exe".into(),
            process_path: String::new(),
            sniff_host: String::new(),
            network: "tcp".into(),
            conn_type: "HTTP".into(),
            rule: "MATCH".into(),
            rule_payload: String::new(),
            chains: vec!["DIRECT".into()],
            upload_bytes: 2_048,
            download_bytes: 8_192,
            upload_bps: 0,
            download_bps: 0,
            start_unix_ms: 1_730_000_001_000,
        },
        closed_unix_ms: 1_730_000_010_000,
    };

    let sample_stats = ConnectionStatsSnapshot {
        by_process: vec![
            TrafficBucket {
                key: "cargo.exe".into(),
                label: "cargo.exe".into(),
                sample_process_path: None,
                sample_dest_ip: None,
                upload_bytes: 8_192,
                download_bytes: 980_000,
                upload_bps: 512,
                download_bps: 4_096,
                active_connections: 1,
                total_connections: 3,
                primary_rule: "MATCH".into(),
                primary_policy: "Streaming".into(),
                last_seen_unix_ms: 1_730_000_050_000,
            },
            TrafficBucket {
                key: "chrome.exe".into(),
                label: "chrome.exe".into(),
                sample_process_path: Some(
                    r"C:\Program Files\Google\Chrome\Application\chrome.exe".into(),
                ),
                sample_dest_ip: None,
                upload_bytes: 4_096,
                download_bytes: 120_000,
                upload_bps: 1_024,
                download_bps: 24_576,
                active_connections: 2,
                total_connections: 5,
                primary_rule: "DOMAIN-SUFFIX (github.com)".into(),
                primary_policy: "Proxy".into(),
                last_seen_unix_ms: 1_730_000_060_000,
            },
            TrafficBucket {
                key: "legacy.exe".into(),
                label: "legacy.exe".into(),
                sample_process_path: None,
                sample_dest_ip: None,
                upload_bytes: 2_048,
                download_bytes: 8_192,
                upload_bps: 0,
                download_bps: 0,
                active_connections: 0,
                total_connections: 1,
                primary_rule: "MATCH".into(),
                primary_policy: "DIRECT".into(),
                last_seen_unix_ms: 1_730_000_010_000,
            },
        ],
        by_domain: vec![
            TrafficBucket {
                key: "crates.io".into(),
                label: "crates.io".into(),
                sample_process_path: None,
                sample_dest_ip: Some("2606:4700::1".into()),
                upload_bytes: 8_192,
                download_bytes: 980_000,
                upload_bps: 512,
                download_bps: 4_096,
                active_connections: 1,
                total_connections: 2,
                primary_rule: "MATCH".into(),
                primary_policy: "Streaming".into(),
                last_seen_unix_ms: 1_730_000_050_000,
            },
            TrafficBucket {
                key: "api.github.com".into(),
                label: "api.github.com".into(),
                sample_process_path: None,
                sample_dest_ip: Some("140.82.121.4".into()),
                upload_bytes: 4_096,
                download_bytes: 120_000,
                upload_bps: 1_024,
                download_bps: 24_576,
                active_connections: 1,
                total_connections: 4,
                primary_rule: "DOMAIN-SUFFIX (github.com)".into(),
                primary_policy: "Proxy".into(),
                last_seen_unix_ms: 1_730_000_060_000,
            },
            TrafficBucket {
                key: "1.1.1.1".into(),
                label: "1.1.1.1".into(),
                sample_process_path: None,
                sample_dest_ip: Some("1.1.1.1".into()),
                upload_bytes: 512,
                download_bytes: 1_024,
                upload_bps: 64,
                download_bps: 128,
                active_connections: 1,
                total_connections: 1,
                primary_rule: "IP-CIDR (1.1.1.1/32)".into(),
                primary_policy: "DIRECT".into(),
                last_seen_unix_ms: 1_730_000_040_000,
            },
            TrafficBucket {
                key: "closed-only.example".into(),
                label: "closed-only.example".into(),
                sample_process_path: None,
                sample_dest_ip: Some("203.0.113.9".into()),
                upload_bytes: 2_048,
                download_bytes: 8_192,
                upload_bps: 0,
                download_bps: 0,
                active_connections: 0,
                total_connections: 1,
                primary_rule: "MATCH".into(),
                primary_policy: "DIRECT".into(),
                last_seen_unix_ms: 1_730_000_010_000,
            },
        ],
        total_upload_bytes: 14_336,
        total_download_bytes: 1_108_192,
        started_at_unix_secs: 1_730_000_000,
    };

    snapshots.publish_activity(|a| {
        a.connections = Arc::new(conns.clone());
        a.closed_connections = Arc::new(VecDeque::from([closed_only.clone()]));
        a.connection_stats = Arc::new(sample_stats.clone());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives B3 connection stats",
        |cx| {
            cx.read(|cx| {
                store.read(cx).activity().connection_stats.by_process.len() == 3
                    && store.read(cx).activity().connection_stats.by_domain.len() == 4
            })
        },
    );

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let shell_cmds_c = shell_commands.clone();
    let cmds_c = commands.clone();
    let (window, wrapper) = cx.open_material_window(opts, move |window, cx| {
        let shell_entity = cx.new(|cx| AppShell::new(store_c.clone(), shell_cmds_c, window, cx));
        let shell = shell_entity.read(cx).shell_handle().clone();
        let sheet_host = shell_entity.read(cx).sheet_host().clone();
        let confirm_host = shell_entity.read(cx).confirm_host().clone();
        let view = cx.new(|cx| ActivityView::new(store_c, cmds_c, shell, cx));
        cx.new(|_| ActivityWithHosts {
            view: Some(view),
            sheet_host,
            confirm_host,
        })
    });
    let (view, sheet_host) = cx.read(|cx| {
        let r = wrapper.read(cx);
        (r.view.clone().expect("ActivityView"), r.sheet_host.clone())
    });

    // 1. Switching across all 4 ConnectionsViewMode variants keeps exactly 1 Connections lease.
    assert_eq!(telemetry.ref_count(TelemetryKind::Connections), 1);
    cx.update_window(window, |_, window, cx| {
        for mode in [
            ConnectionsViewMode::Active,
            ConnectionsViewMode::ByProcess,
            ConnectionsViewMode::ByDomain,
            ConnectionsViewMode::Closed,
            ConnectionsViewMode::ByProcess,
        ] {
            view.update(cx, |v, cx| v.set_connections_view_mode(mode, cx));
            assert_eq!(view.read(cx).connections_view_mode(), mode);
            let _ = window.draw(cx);
            assert_eq!(
                telemetry.ref_count(TelemetryKind::Connections),
                1,
                "switching ConnectionsViewMode must never churn or duplicate the Connections lease"
            );
        }

        // Default stats sort is Total descending: cargo.exe (988KB) > chrome.exe (124KB) > legacy.exe (10KB)
        let buckets = view.read(cx).visible_traffic_buckets(cx);
        assert_eq!(
            buckets.iter().map(|b| b.key.as_str()).collect::<Vec<_>>(),
            vec!["cargo.exe", "chrome.exe", "legacy.exe"]
        );
        assert!(
            gpui_base::test_support::find(window, &[], &("activity-stats-row", 0usize).into())
                .is_some(),
            "ByProcess mode must render virtualized stats rows"
        );

        // Cache hit stability across redundant draws
        let rebuilds_before = view.read(cx).stats_cache_rebuilds();
        let _ = window.draw(cx);
        let _ = window.draw(cx);
        assert_eq!(
            view.read(cx).stats_cache_rebuilds(),
            rebuilds_before,
            "unchanged snapshot/filter/sort must not rebuild StatsFilterCache on redraw"
        );

        // Toggle sort to Rate descending -> chrome.exe (25.6KB/s) first
        view.update(cx, |v, cx| v.toggle_stats_sort(StatsSortColumn::Rate, cx));
        assert_eq!(
            view.read(cx).stats_sort(),
            (StatsSortColumn::Rate, SortDirection::Descending)
        );
        let by_rate = view.read(cx).visible_traffic_buckets(cx);
        assert_eq!(by_rate[0].key, "chrome.exe");

        // Toggle sort to Name ascending -> cargo.exe first
        view.update(cx, |v, cx| v.toggle_stats_sort(StatsSortColumn::Name, cx));
        assert_eq!(
            view.read(cx).stats_sort(),
            (StatsSortColumn::Name, SortDirection::Ascending)
        );
        assert_eq!(
            view.read(cx).visible_traffic_buckets(cx)[0].key,
            "cargo.exe"
        );

        // Search filters process buckets cleanly
        view.update(cx, |v, cx| v.set_connections_query("chrome", window, cx));
        let filtered = view.read(cx).visible_traffic_buckets(cx);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].key, "chrome.exe");
        let _ = window.draw(cx);

        // Clear search & verify pause freezes stats
        view.update(cx, |v, cx| {
            v.set_connections_query("", window, cx);
            v.toggle_connections_pause(cx);
        });
        assert!(view.read(cx).is_connections_paused());
    })
    .expect("B3 stats 4-mode toggle, sort, search, and pause draw");

    // Mutating live stats while paused must keep frozen process buckets visible
    snapshots.publish_activity(|a| {
        a.connection_stats = Arc::new(ConnectionStatsSnapshot::default());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore sees cleared live stats while paused",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .activity()
                    .connection_stats
                    .by_process
                    .is_empty()
            })
        },
    );
    cx.read(|cx| {
        assert_eq!(
            view.read(cx).visible_traffic_buckets(cx).len(),
            3,
            "paused Connections view must freeze aggregated traffic buckets"
        );
    });

    // Restore live stats & resume
    snapshots.publish_activity(|a| {
        a.connection_stats = Arc::new(sample_stats.clone());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore restores live stats",
        |cx| cx.read(|cx| store.read(cx).activity().connection_stats.by_process.len() == 3),
    );
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.toggle_connections_pause(cx));
        assert!(!view.read(cx).is_connections_paused());

        // 2. Drill-down from ByProcess -> Active (clears protocol filter & opens search)
        view.update(cx, |v, cx| {
            v.set_protocol_filter(ProtocolFilter::Udp, cx);
            v.drill_down_to_connections("chrome.exe", window, cx);
        });
        assert_eq!(
            view.read(cx).connections_view_mode(),
            ConnectionsViewMode::Active
        );
        assert_eq!(view.read(cx).protocol_filter(), ProtocolFilter::All);
        assert!(view.read(cx).is_search_open());
        assert_eq!(view.read(cx).connections_query(), "chrome.exe");
        let active_matches = view.read(cx).visible_connections(cx);
        assert_eq!(active_matches.len(), 1);
        assert_eq!(active_matches[0].id, "conn-1");
        let _ = window.draw(cx);

        // Drill-down on a domain that only exists in Closed falls back to Closed mode
        view.update(cx, |v, cx| {
            v.set_connections_view_mode(ConnectionsViewMode::ByDomain, cx);
            v.drill_down_to_connections("closed-only.example", window, cx);
        });
        assert_eq!(
            view.read(cx).connections_view_mode(),
            ConnectionsViewMode::Closed
        );
        assert_eq!(view.read(cx).connections_query(), "closed-only.example");
        let closed_matches = view.read(cx).visible_closed_connections(cx);
        assert_eq!(closed_matches.len(), 1);
        assert_eq!(closed_matches[0].info.id, "conn-closed-1");
        let _ = window.draw(cx);

        // 3. One-click QuickRuleSheet from process, domain, and IP buckets
        let proc_sheet = view.update(cx, |v, cx| {
            v.open_quick_rule_sheet_from_bucket(
                ConnectionsViewMode::ByProcess,
                &sample_stats.by_process[1], // chrome.exe with sample_process_path
                window,
                cx,
            )
        });
        assert!(sheet_host.read(cx).is_open(cx));
        let proc_kinds: Vec<_> = proc_sheet
            .read(cx)
            .candidates()
            .iter()
            .map(|c| c.kind.as_str())
            .collect();
        assert_eq!(proc_kinds, vec!["PROCESS-NAME", "PROCESS-PATH"]);
        let _ = window.draw(cx);

        let domain_sheet = view.update(cx, |v, cx| {
            v.open_quick_rule_sheet_from_bucket(
                ConnectionsViewMode::ByDomain,
                &sample_stats.by_domain[1], // api.github.com
                window,
                cx,
            )
        });
        let domain_kinds: Vec<_> = domain_sheet
            .read(cx)
            .candidates()
            .iter()
            .map(|c| c.kind.as_str())
            .collect();
        assert_eq!(domain_kinds, vec!["DOMAIN", "DOMAIN-SUFFIX", "IP-CIDR"]);
        let _ = window.draw(cx);

        let ip_sheet = view.update(cx, |v, cx| {
            v.open_quick_rule_sheet_from_bucket(
                ConnectionsViewMode::ByDomain,
                &sample_stats.by_domain[2], // 1.1.1.1
                window,
                cx,
            )
        });
        let ip_kinds: Vec<_> = ip_sheet
            .read(cx)
            .candidates()
            .iter()
            .map(|c| c.kind.as_str())
            .collect();
        assert_eq!(ip_kinds, vec!["IP-CIDR"]);
        let _ = window.draw(cx);

        sheet_host.update(cx, |h, cx| h.close(window, cx));
        drop((proc_sheet, domain_sheet, ip_sheet));

        // 4. Reset statistics dispatches ResetConnectionStats + info toast
        view.update(cx, |v, cx| {
            v.set_connections_view_mode(ConnectionsViewMode::ByProcess, cx);
            v.set_connections_query("", window, cx);
            v.reset_connection_stats(cx);
        });
        let _ = window.draw(cx);
    })
    .expect("B3 drill-down, QuickRuleSheet from bucket, and reset draw");

    wait_until(
        cx,
        Duration::from_secs(2),
        "ResetConnectionStats empties ActivitySlice::connection_stats",
        |cx| {
            cx.read(|cx| {
                let stats = &store.read(cx).activity().connection_stats;
                stats.by_process.is_empty() && stats.by_domain.is_empty()
            })
        },
    );
    let reset_toast = toast_rx
        .try_recv()
        .expect("reset_connection_stats must emit info toast");
    assert!(!reset_toast.is_error);

    // 5. Repopulate stats, then switch to Rules tab -> Connections lease drops to 0 and clears stats
    snapshots.publish_activity(|a| {
        a.connection_stats = Arc::new(sample_stats);
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore repopulates stats before tab switch",
        |cx| {
            cx.read(|cx| {
                !store
                    .read(cx)
                    .activity()
                    .connection_stats
                    .by_process
                    .is_empty()
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.switch_tab(ActivityTab::Rules, cx));
        let _ = window.draw(cx);
    })
    .expect("switch to Rules tab draw");

    assert_eq!(
        telemetry.ref_count(TelemetryKind::Connections),
        0,
        "leaving Connections tab must drop the Connections telemetry lease to 0"
    );
    wait_until(
        cx,
        Duration::from_secs(2),
        "dropping last Connections lease immediately clears ActivitySlice::connection_stats",
        |cx| {
            cx.read(|cx| {
                let stats = &store.read(cx).activity().connection_stats;
                stats.by_process.is_empty()
                    && stats.by_domain.is_empty()
                    && stats.total_upload_bytes == 0
                    && stats.total_download_bytes == 0
            })
        },
    );

    verve_app::i18n::apply_locale("zh-CN");
    cx.update_window(window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}
