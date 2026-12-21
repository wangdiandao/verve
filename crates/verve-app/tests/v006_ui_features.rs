//! Headless `#[gpui::test]` integration suite covering all `0.0.6` UI features and
//! Windows performance optimizations in `verve-app`:
//! - Overview on-demand Exit IP check (success + error + zero auto-polling)
//! - Proxies pinned/fixed auto-group badge + Unfix/Reset dispatch
//! - Profiles Copy Subscription URL + Move Up / Move Down reorder bounds & dispatch
//! - Activity Active/Closed connections toggle, read-only detail sheet, clear history,
//!   Logs `.txt` export, and 10,000-row Connections / Rules / Logs filter/sort cache hits
//! - Settings collapsed-by-default External TCP Controller + secret generator,
//!   Global Hotkeys apply/clear, Confirm on Exit dialog in `TrayController`,
//!   and Sanitized Diagnostic Preview Sheet + `.zip` bundle export
//! - Shell navigation closing `SideSheetHost`

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled,
    TestAppContext, Window, div,
};
use gpui_material::MaterialRoot;
use verve_app::features::activity::{
    ActivityTab, ActivityView, ConnectionSortColumn, ConnectionsViewMode, LogLevelFilter,
};
use verve_app::features::overview::{
    OverviewView, format_exit_ip_compact, format_exit_ip_details, format_exit_ip_summary,
};
use verve_app::features::profiles::{ProfilesView, reorder_profile_ids};
use verve_app::features::proxies::{ProxiesView, is_group_fixed};
use verve_app::features::settings::{
    DiagnosticSection, SettingsCategory, SettingsView, generate_controller_secret,
};
use verve_app::{
    AppShell, CommandDispatcher, ConfirmDialogHost, RouteId, ShellHandle, SideSheetHost,
    SideSheetSpec, TrayController, UiStore, default_main_window_options,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ConnectionInfo, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities,
    KernelError, KernelSupervisor, LogEntry, LogLevel, ProviderKind, ProxyGroup, ProxyGroupKind,
    ProxyKernel, ProxyNode, ProxyTopology, RuleEntry, RuleSnapshot, TelemetryKind, TelemetryStream,
};
use verve_core::sys::{HeadlessTrayBackend, InMemorySystemProxyBackend, TrayAction};
use verve_core::{
    AppCoordinator, ClosedConnectionInfo, CoordinatorConfig, CoreError, ExitIpInfo, ExitIpLookup,
    StaticExitIpLookup,
};
use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

static LOCALE_TEST_MUTEX: Mutex<()> = Mutex::new(());

struct SharedHeadlessTray(Arc<Mutex<HeadlessTrayBackend>>);

impl verve_core::sys::TrayBackend for SharedHeadlessTray {
    fn update_state(
        &mut self,
        state: &verve_core::sys::TrayMenuState,
    ) -> Result<(), verve_core::sys::SysError> {
        self.0.lock().unwrap().update_state(state)
    }
}

/// Lightweight host mounting any feature view alongside a real `SideSheetHost` & `ConfirmDialogHost`.
struct FeatureTestHost<V: Render + 'static> {
    body: Entity<V>,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
}

impl<V: Render + 'static> Render for FeatureTestHost<V> {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.body.clone())
            .child(self.sheet_host.clone())
            .child(self.confirm_host.clone())
    }
}

fn open_feature_host<V: Render + 'static>(
    cx: &mut TestAppContext,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    build: impl FnOnce(ShellHandle, &mut Window, &mut Context<V>) -> V + 'static,
) -> (Entity<V>, Entity<SideSheetHost>, AnyWindowHandle) {
    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(store, commands, window, cx));
        let sheet_host = shell.read(cx).sheet_host().clone();
        let confirm_host = shell.read(cx).confirm_host().clone();
        let shell_handle = shell.read(cx).shell_handle().clone();
        let body = cx.new(|cx| build(shell_handle, window, cx));
        cx.new(|_| FeatureTestHost {
            body,
            sheet_host,
            confirm_host,
        })
    });

    let (view, sheet_host) = cx.read(|cx| {
        let h = host.read(cx);
        (h.body.clone(), h.sheet_host.clone())
    });
    (view, sheet_host, window)
}

#[derive(Clone, Default)]
struct V006MockKernel {
    fixed_auto: Arc<Mutex<Option<String>>>,
    unfix_calls: Arc<Mutex<Vec<String>>>,
}

impl V006MockKernel {
    fn with_fixed_auto(node: &str) -> Self {
        Self {
            fixed_auto: Arc::new(Mutex::new(Some(node.to_owned()))),
            unfix_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ProxyKernel for V006MockKernel {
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
        let fixed = self.fixed_auto.lock().unwrap().clone();
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "hk-01".into(),
            ProxyNode {
                name: "hk-01".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(42),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        nodes.insert(
            "jp-01".into(),
            ProxyNode {
                name: "jp-01".into(),
                protocol: "trojan".into(),
                udp: true,
                latest_delay_ms: Some(68),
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
                    all: vec!["hk-01".into(), "jp-01".into()],
                    hidden: false,
                    test_url: None,
                },
                ProxyGroup {
                    name: "Auto".into(),
                    kind: ProxyGroupKind::UrlTest,
                    now: fixed.clone().or_else(|| Some("jp-01".into())),
                    fixed,
                    all: vec!["hk-01".into(), "jp-01".into()],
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

    async fn unfix_proxy(&self, group: &str) -> Result<(), KernelError> {
        self.unfix_calls.lock().unwrap().push(group.to_owned());
        if group == "Auto" {
            *self.fixed_auto.lock().unwrap() = None;
        }
        Ok(())
    }

    async fn test_delay(
        &self,
        _name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        Ok(42)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(RuleSnapshot::default())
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

struct CountingExitIpLookup {
    calls: Arc<AtomicUsize>,
    fail_next: Arc<AtomicBool>,
}

impl ExitIpLookup for CountingExitIpLookup {
    fn lookup<'a>(
        &'a self,
        proxy_port: Option<u16>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ExitIpInfo, CoreError>> + Send + 'a>,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let should_fail = self.fail_next.load(Ordering::SeqCst);
        Box::pin(async move {
            if should_fail {
                return Err(CoreError::ExitIp("network timeout".into()));
            }
            Ok(ExitIpInfo {
                ip: "203.0.113.42".into(),
                country: Some("Japan".into()),
                region: Some("Tokyo".into()),
                city: Some("Tokyo".into()),
                isp: Some("Cloudflare".into()),
                asn: Some("AS13335".into()),
                via_proxy: proxy_port.is_some(),
                route: if proxy_port.is_some() {
                    verve_core::ExitIpRoute::Proxy
                } else {
                    verve_core::ExitIpRoute::Direct
                },
                checked_at_unix_secs: 1_760_000_000,
            })
        })
    }
}

struct DummySheetBody;

impl Render for DummySheetBody {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().child("Sheet body")
    }
}

fn wait_until(
    cx: &mut TestAppContext,
    timeout: Duration,
    label: &str,
    mut predicate: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        cx.run_until_parked();
        if predicate(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for condition: {label}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn init_test_theme(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let theme = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(theme, cx);
        cx.set_reduce_motion(true);
    });
}

#[gpui::test]
fn overview_exit_ip_is_strictly_on_demand_and_handles_success_and_error(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();
    init_test_theme(cx);

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("cfg");
    let calls = Arc::new(AtomicUsize::new(0));
    let fail_next = Arc::new(AtomicBool::new(false));
    let lookup = Arc::new(CountingExitIpLookup {
        calls: Arc::clone(&calls),
        fail_next: Arc::clone(&fail_next),
    });

    let mut handle = rt
        .block_on(async {
            AppCoordinator::spawn(
                cfg_mgr,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::new(V006MockKernel::default()),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session("v006-exit-ip"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    exit_ip_lookup: Some(lookup),
                    ..Default::default()
                },
            )
        })
        .expect("spawn coordinator");

    let store = cx.new(|cx| {
        UiStore::new(
            Arc::clone(handle.snapshots()),
            Arc::new(handle.telemetry().clone()),
            rt.handle().clone(),
            cx,
        )
    });
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (view, _sheet, window) = open_feature_host(
        cx,
        store.clone(),
        commands.clone(),
        move |shell_handle, _, cx| OverviewView::new(store_c, cmds_c, shell_handle, cx),
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();

    // Strictly zero background polling on mount/render.
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(cx.read(|cx| view.read(cx).exit_ip().is_none()));

    // Trigger manual on-demand lookup -> success
    cx.update_window(window, |_, window, cx| {
        assert!(view.update(cx, |v, cx| v.refresh_exit_ip(window, cx)));
        assert!(view.read(cx).is_exit_ip_loading());
        // Duplicate call while loading is suppressed
        assert!(!view.update(cx, |v, cx| v.refresh_exit_ip(window, cx)));
    })
    .unwrap();

    wait_until(cx, Duration::from_secs(3), "exit ip populated", |cx| {
        cx.read(|cx| view.read(cx).exit_ip().is_some() && !view.read(cx).is_exit_ip_loading())
    });

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let info = cx.read(|cx| view.read(cx).exit_ip().cloned().unwrap());
    assert_eq!(info.ip, "203.0.113.42");
    assert_eq!(
        format_exit_ip_summary(&info),
        "203.0.113.42 (Japan · Tokyo · Cloudflare)"
    );
    assert_eq!(
        format_exit_ip_compact(&info),
        "203.0.113.42 · Japan · Tokyo"
    );
    assert_eq!(
        format_exit_ip_details(&info).as_deref(),
        Some("Japan · Tokyo · Cloudflare · AS13335")
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();

    // Error handling path
    fail_next.store(true, Ordering::SeqCst);
    cx.update_window(window, |_, window, cx| {
        assert!(view.update(cx, |v, cx| v.refresh_exit_ip(window, cx)));
    })
    .unwrap();

    wait_until(cx, Duration::from_secs(3), "exit ip error set", |cx| {
        cx.read(|cx| view.read(cx).exit_ip_error().is_some() && !view.read(cx).is_exit_ip_loading())
    });

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();

    rt.block_on(async { handle.shutdown().await.unwrap() });
}

#[gpui::test]
fn overview_exit_ip_preserves_single_row_status_bar_for_long_results(cx: &mut TestAppContext) {
    use gpui::ElementId;
    use gpui_material::test::TestAppContextExt as _;

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    cx.background_executor.allow_parking();
    init_test_theme(cx);

    let scenarios = [
        (
            "zh-CN",
            1080.0_f32,
            ExitIpInfo {
                ip: "103.151.173.219".into(),
                country: Some("Japan".into()),
                region: Some("Tokyo".into()),
                city: Some("Tokyo".into()),
                isp: Some("IKUUU NETWORK LTD".into()),
                asn: Some("AS13335".into()),
                via_proxy: true,
                route: verve_core::ExitIpRoute::Proxy,
                checked_at_unix_secs: 1_760_000_000,
            },
        ),
        (
            "en-US",
            1080.0_f32,
            ExitIpInfo {
                ip: "2400:cb00:2048:1::6814:155".into(),
                country: Some("United States".into()),
                region: Some("California".into()),
                city: Some("San Francisco".into()),
                isp: Some("Cloudflare Enterprise Transit Network Corporation".into()),
                asn: Some("AS13335".into()),
                via_proxy: true,
                route: verve_core::ExitIpRoute::Proxy,
                checked_at_unix_secs: 1_760_000_000,
            },
        ),
        (
            "en-US",
            760.0_f32,
            ExitIpInfo {
                ip: "2400:cb00:2048:1::6814:155".into(),
                country: Some("United States".into()),
                region: Some("California".into()),
                city: Some("San Francisco".into()),
                isp: Some("Cloudflare Enterprise Transit Network Corporation".into()),
                asn: Some("AS13335".into()),
                via_proxy: false,
                route: verve_core::ExitIpRoute::Direct,
                checked_at_unix_secs: 1_760_000_000,
            },
        ),
    ];

    for (idx, (locale, width_px, info)) in scenarios.into_iter().enumerate() {
        verve_app::i18n::apply_locale(locale);

        let dir = tempfile::tempdir().expect("tempdir");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio");
        let cfg_mgr = ConfigManager::open(dir.path()).expect("cfg");
        let mut handle = rt
            .block_on(async {
                AppCoordinator::spawn(
                    cfg_mgr,
                    CompilerPipeline::default(),
                    KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                    Arc::new(V006MockKernel::default()),
                    CoordinatorConfig {
                        control_endpoint: ControlEndpoint::default_for_session(&format!(
                            "v006-exit-ip-layout-{idx}"
                        )),
                        system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                        exit_ip_lookup: Some(Arc::new(StaticExitIpLookup::new(info))),
                        ..Default::default()
                    },
                )
            })
            .expect("spawn coordinator");

        let store = cx.new(|cx| {
            UiStore::new(
                Arc::clone(handle.snapshots()),
                Arc::new(handle.telemetry().clone()),
                rt.handle().clone(),
                cx,
            )
        });
        let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

        let opts = cx.read(|cx| {
            let mut opts = default_main_window_options(cx);
            opts.window_bounds = Some(gpui::WindowBounds::Windowed(gpui::Bounds::centered(
                None,
                gpui::size(gpui::px(width_px), gpui::px(720.0)),
                cx,
            )));
            opts
        });

        let store_c = store.clone();
        let cmds_c = commands.clone();
        let (window, host) = cx.open_material_window(opts, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store, commands, window, cx));
            let sheet_host = shell.read(cx).sheet_host().clone();
            let confirm_host = shell.read(cx).confirm_host().clone();
            let shell_handle = shell.read(cx).shell_handle().clone();
            let body = cx.new(|cx| OverviewView::new(store_c, cmds_c, shell_handle, cx));
            cx.new(|_| FeatureTestHost {
                body,
                sheet_host,
                confirm_host,
            })
        });
        let view = cx.read(|cx| host.read(cx).body.clone());

        let measure_bar = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                let _ = window.draw(cx);
                let _ = window.draw(cx);
                let bar = gpui_base::test_support::find(
                    window,
                    &[],
                    &ElementId::from("overview-status-bar"),
                )
                .expect("overview-status-bar bounds");
                let leading = gpui_base::test_support::find(
                    window,
                    &[],
                    &ElementId::from("overview-status-leading"),
                )
                .expect("overview-status-leading bounds");
                let exit_ip = gpui_base::test_support::find(
                    window,
                    &[],
                    &ElementId::from("overview-exit-ip-section"),
                )
                .expect("overview-exit-ip-section bounds");
                (bar.bounds(), leading.bounds(), exit_ip.bounds())
            })
            .unwrap()
        };

        let (bar_before, leading_before, exit_before) = measure_bar(cx);

        cx.update_window(window, |_, window, cx| {
            assert!(view.update(cx, |v, cx| v.refresh_exit_ip(window, cx)));
        })
        .unwrap();

        wait_until(cx, Duration::from_secs(3), "exit ip populated", |cx| {
            cx.read(|cx| view.read(cx).exit_ip().is_some() && !view.read(cx).is_exit_ip_loading())
        });

        let (bar_after, leading_after, exit_after) = measure_bar(cx);

        assert!(
            (f32::from(bar_after.size.height) - f32::from(bar_before.size.height)).abs() <= 1.0,
            "scenario {idx} ({locale} @ {width_px}px): status bar height shifted from {:?} to {:?}",
            bar_before.size.height,
            bar_after.size.height
        );
        assert!(
            (f32::from(leading_after.size.height) - f32::from(leading_before.size.height)).abs()
                <= 1.0,
            "scenario {idx} ({locale} @ {width_px}px): leading status group wrapped from {:?} to {:?}",
            leading_before.size.height,
            leading_after.size.height
        );
        assert!(
            (f32::from(exit_after.origin.y) - f32::from(exit_before.origin.y)).abs() <= 1.0,
            "scenario {idx} ({locale} @ {width_px}px): exit IP chip moved vertically from {:?} to {:?}",
            exit_before.origin.y,
            exit_after.origin.y
        );
        assert!(
            exit_after.origin.x >= leading_after.right(),
            "scenario {idx} ({locale} @ {width_px}px): exit IP chip overlapped leading status ({:?} vs {:?})",
            exit_after.origin.x,
            leading_after.right()
        );
        assert!(
            exit_after.right() <= bar_after.right() + gpui::px(1.0),
            "scenario {idx} ({locale} @ {width_px}px): exit IP chip overflowed status bar ({:?} > {:?})",
            exit_after.right(),
            bar_after.right()
        );

        rt.block_on(async { handle.shutdown().await.unwrap() });
    }
}

#[gpui::test]
fn proxies_unfix_and_profiles_copy_url_and_reorder(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();
    init_test_theme(cx);

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("cfg");
    let kernel = Arc::new(V006MockKernel::with_fixed_auto("hk-01"));

    let mut handle = rt
        .block_on(async {
            AppCoordinator::spawn(
                cfg_mgr,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::clone(&kernel),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session("v006-proxies-profiles"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    ..Default::default()
                },
            )
        })
        .expect("spawn coordinator");

    let snapshots = Arc::clone(handle.snapshots());
    rt.block_on(async {
        handle
            .bus()
            .import_local_profile("p1", "Alpha", "rules:\n  - MATCH,DIRECT\n", None)
            .await
            .unwrap();
        handle
            .bus()
            .import_local_profile("p2", "Beta", "rules:\n  - MATCH,DIRECT\n", None)
            .await
            .unwrap();
        handle.bus().refresh_proxies().await.unwrap();
    });

    // Inject a remote URL on p1 in snapshot for copy_profile_url check
    let mut synced_profiles = snapshots.snapshot().profiles.profiles.clone();
    synced_profiles[0].source = verve_core::config::ProfileSource::Remote {
        url: "https://example.com/sub.yaml?token=abc".into(),
        update_interval_mins: None,
        use_proxy: false,
        user_agent: None,
        timeout_secs: None,
        accept_invalid_certs: false,
    };
    snapshots.publish_profiles(|p| {
        p.profiles = synced_profiles;
    });

    let store = cx.new(|cx| {
        UiStore::new(
            Arc::clone(&snapshots),
            Arc::new(handle.telemetry().clone()),
            rt.handle().clone(),
            cx,
        )
    });
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    // 1. ProxiesView pinned auto group + Unfix
    let auto_group = cx.read(|cx| {
        store
            .read(cx)
            .proxies()
            .groups
            .iter()
            .find(|g| g.name == "Auto")
            .cloned()
            .unwrap()
    });
    assert!(is_group_fixed(&auto_group));
    let select_group = cx.read(|cx| {
        store
            .read(cx)
            .proxies()
            .groups
            .iter()
            .find(|g| g.name == "Proxy")
            .cloned()
            .unwrap()
    });
    assert!(!is_group_fixed(&select_group));

    let store_p = store.clone();
    let cmds_p = commands.clone();
    let (_proxies_view, _p_sheet, proxies_window) = open_feature_host(
        cx,
        store.clone(),
        commands.clone(),
        move |shell_handle, _, cx| ProxiesView::new(store_p, cmds_p, shell_handle, cx),
    );

    cx.update_window(proxies_window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();

    commands.unfix_proxy("Auto");
    wait_until(
        cx,
        Duration::from_secs(3),
        "Auto group unfixed in ProxiesSlice",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .proxies()
                    .groups
                    .iter()
                    .find(|g| g.name == "Auto")
                    .is_some_and(|g| g.fixed.is_none())
            })
        },
    );
    assert_eq!(kernel.unfix_calls.lock().unwrap().as_slice(), &["Auto"]);

    // 2. ProfilesView Copy URL + Reorder
    assert_eq!(
        reorder_profile_ids(&["a".into(), "b".into(), "c".into()], 0, -1),
        None
    );
    assert_eq!(
        reorder_profile_ids(&["a".into(), "b".into(), "c".into()], 2, 1),
        None
    );
    assert_eq!(
        reorder_profile_ids(&["a".into(), "b".into(), "c".into()], 0, 1),
        Some(vec!["b".into(), "a".into(), "c".into()])
    );

    let store_pr = store.clone();
    let cmds_pr = commands.clone();
    let (profiles_view, _pr_sheet, profiles_window) = open_feature_host(
        cx,
        store.clone(),
        commands.clone(),
        move |shell_handle, _, cx| ProfilesView::new(store_pr, cmds_pr, shell_handle, cx),
    );

    cx.update_window(profiles_window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(profiles_view.update(cx, |v, cx| v.copy_profile_url("p1", cx)));
        assert!(!profiles_view.update(cx, |v, cx| v.copy_profile_url("p2", cx)));
        assert!(!profiles_view.read(cx).move_profile(0, -1, cx));
        assert!(!profiles_view.read(cx).move_profile(1, 1, cx));
        assert!(profiles_view.read(cx).move_profile(0, 1, cx));
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "profiles reordered to [p2, p1]",
        |cx| {
            cx.read(|cx| {
                let ids: Vec<&str> = store
                    .read(cx)
                    .profiles()
                    .profiles
                    .iter()
                    .map(|p| p.id.as_str())
                    .collect();
                ids == vec!["p2", "p1"]
            })
        },
    );

    rt.block_on(async { handle.shutdown().await.unwrap() });
}

#[gpui::test]
fn activity_closed_connections_logs_export_and_10k_row_cache_hits(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();
    init_test_theme(cx);

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("cfg");

    let mut handle = rt
        .block_on(async {
            AppCoordinator::spawn(
                cfg_mgr,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::new(V006MockKernel::default()),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session("v006-activity-10k"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    ..Default::default()
                },
            )
        })
        .expect("spawn coordinator");

    let snapshots = Arc::clone(handle.snapshots());
    let connections_10k: Vec<ConnectionInfo> = (0..10_000usize)
        .map(|i| ConnectionInfo {
            id: format!("conn-{i:05}"),
            host: format!("host-{i}.example.com"),
            sniff_host: String::new(),
            destination_ip: Some("1.1.1.1".into()),
            destination_port: Some(443),
            source_ip: "127.0.0.1".into(),
            source_port: format!("{}", 20_000 + (i % 40_000)),
            process: if i % 2 == 0 {
                "chrome.exe".into()
            } else {
                "curl.exe".into()
            },
            process_path: String::new(),
            network: if i % 5 == 0 {
                "udp".into()
            } else {
                "tcp".into()
            },
            conn_type: "HTTPS".into(),
            rule: "DOMAIN-SUFFIX".into(),
            rule_payload: "example.com".into(),
            chains: vec!["Proxy".into(), "hk-01".into()],
            upload_bytes: (i as u64) * 10,
            download_bytes: (i as u64) * 100,
            upload_bps: (i % 500) as u64,
            download_bps: (i % 1000) as u64,
            start_unix_ms: 1_760_000_000_000 + (i as u64),
        })
        .collect();

    let closed_sample = ClosedConnectionInfo {
        info: ConnectionInfo {
            id: "closed-1".into(),
            host: "closed.github.com".into(),
            sniff_host: String::new(),
            destination_ip: Some("140.82.121.4".into()),
            destination_port: Some(443),
            source_ip: "127.0.0.1".into(),
            source_port: "50123".into(),
            process: "git.exe".into(),
            process_path: String::new(),
            network: "tcp".into(),
            conn_type: "HTTPS".into(),
            rule: "DOMAIN-SUFFIX".into(),
            rule_payload: "github.com".into(),
            chains: vec!["Proxy".into()],
            upload_bytes: 512,
            download_bytes: 4096,
            upload_bps: 0,
            download_bps: 0,
            start_unix_ms: 1_760_000_000_000,
        },
        closed_unix_ms: 1_760_000_015_000,
    };

    let rules_10k: Vec<RuleEntry> = (0..10_000usize)
        .map(|i| RuleEntry {
            kind: "DOMAIN-SUFFIX".into(),
            payload: format!("service-{i}.example.org"),
            proxy: if i % 2 == 0 {
                "Proxy".into()
            } else {
                "DIRECT".into()
            },
        })
        .collect();

    let logs_1k: VecDeque<LogEntry> = (0..1_000usize)
        .map(|i| LogEntry {
            level: if i % 10 == 0 {
                LogLevel::Error
            } else {
                LogLevel::Info
            },
            payload: format!("kernel event #{i} for host-{i}.example.com"),
            timestamp_unix_ms: 1_760_000_000_000 + (i as u64) * 10,
        })
        .collect();

    snapshots.publish_activity(|a| {
        a.connections = Arc::new(connections_10k);
        a.closed_connections = Arc::new(VecDeque::from([closed_sample.clone()]));
        a.rules = Arc::new(rules_10k);
        a.logs = Arc::new(logs_1k);
    });

    let store = cx.new(|cx| {
        UiStore::new(
            Arc::clone(&snapshots),
            Arc::new(handle.telemetry().clone()),
            rt.handle().clone(),
            cx,
        )
    });
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    let store_a = store.clone();
    let cmds_a = commands.clone();
    let (view, _sheet, window) = open_feature_host(
        cx,
        store.clone(),
        commands.clone(),
        move |shell_handle, _, cx| ActivityView::new(store_a, cmds_a, shell_handle, cx),
    );

    // 1. 10k Connections repeated renders hit cache (rebuilds == 1 across 3 draws)
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        let _ = window.draw(cx);
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).connections_cache_rebuilds(), 1);
        view.update(cx, |v, cx| {
            v.toggle_connection_sort(ConnectionSortColumn::Host, cx)
        });
        let _ = window.draw(cx);
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).connections_cache_rebuilds(), 2);
    })
    .unwrap();

    // 2. Closed connections toggle, read-only detail sheet, clear history
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.set_connections_view_mode(ConnectionsViewMode::Closed, cx)
        });
        assert_eq!(
            view.read(cx).connections_view_mode(),
            ConnectionsViewMode::Closed
        );
        assert_eq!(view.read(cx).visible_closed_connections(cx).len(), 1);
        let _ = window.draw(cx);

        let detail = view.update(cx, |v, cx| {
            v.open_closed_connection_detail(closed_sample.clone(), window, cx)
        });
        assert!(detail.read(cx).is_read_only());
        assert_eq!(detail.read(cx).closed_unix_ms(), Some(1_760_000_015_000));
        let _ = window.draw(cx);

        view.read(cx).clear_closed_connections();
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "closed connections cleared",
        |cx| cx.read(|cx| store.read(cx).activity().closed_connections.is_empty()),
    );

    // 3. 10k Rules zero-alloc fast path when query empty + cache hit when searching
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.switch_tab(ActivityTab::Rules, cx));
        let _ = window.draw(cx);
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).rules_cache_rebuilds(), 0);

        view.update(cx, |v, cx| v.set_rules_query("service-999", window, cx));
        let _ = window.draw(cx);
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).rules_cache_rebuilds(), 1);
    })
    .unwrap();

    // 4. 1k Logs zero-alloc unfiltered fast path + cache hit when filtered + Export (.txt)
    let export_path = dir.path().join("exported-logs.txt");
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.switch_tab(ActivityTab::Logs, cx));
        let _ = window.draw(cx);
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).logs_cache_rebuilds(), 0);

        view.update(cx, |v, cx| {
            v.set_log_level_filter(LogLevelFilter::Error, cx)
        });
        let _ = window.draw(cx);
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).logs_cache_rebuilds(), 1);

        view.update(cx, |v, cx| {
            v.export_logs_text_to(export_path.clone(), window, cx)
        });
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "exported logs file exists",
        |_| export_path.exists(),
    );
    let exported = std::fs::read_to_string(&export_path).expect("read exported logs");
    assert!(exported.contains("[ERROR] kernel event #0"));
    assert!(
        !exported.contains("[INFO] kernel event #1"),
        "WYSIWYG export under LogLevelFilter::Error must exclude lower-severity INFO lines"
    );

    let all_export_path = dir.path().join("exported-logs-all.txt");
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.set_log_level_filter(LogLevelFilter::All, cx);
            v.export_logs_text_to(all_export_path.clone(), window, cx);
        });
    })
    .unwrap();
    wait_until(
        cx,
        Duration::from_secs(3),
        "unfiltered exported logs file exists",
        |_| all_export_path.exists(),
    );
    let exported_all =
        std::fs::read_to_string(&all_export_path).expect("read unfiltered exported logs");
    assert!(exported_all.contains("[ERROR] kernel event #0"));
    assert!(exported_all.contains("[INFO] kernel event #1"));

    rt.block_on(async { handle.shutdown().await.unwrap() });
}

#[gpui::test]
fn settings_ext_ctrl_hotkeys_diagnostics_and_tray_confirm_on_exit(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();
    init_test_theme(cx);

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("cfg");

    let handle = rt
        .block_on(async {
            AppCoordinator::spawn(
                cfg_mgr,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::new(V006MockKernel::default()),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session("v006-settings"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    exit_ip_lookup: Some(Arc::new(StaticExitIpLookup::new(ExitIpInfo {
                        ip: "198.51.100.1".into(),
                        country: None,
                        region: None,
                        city: None,
                        isp: None,
                        asn: None,
                        via_proxy: false,
                        route: verve_core::ExitIpRoute::Direct,
                        checked_at_unix_secs: 0,
                    }))),
                    ..Default::default()
                },
            )
        })
        .expect("spawn coordinator");

    let store = cx.new(|cx| {
        UiStore::new(
            Arc::clone(handle.snapshots()),
            Arc::new(handle.telemetry().clone()),
            rt.handle().clone(),
            cx,
        )
    });
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    let store_s = store.clone();
    let cmds_s = commands.clone();
    let (settings_view, _sheet_host, window) = open_feature_host(
        cx,
        store.clone(),
        commands.clone(),
        move |shell_handle, _, cx| SettingsView::new(store_s, cmds_s, shell_handle, cx),
    );

    // 1. External TCP Controller collapsed by default, validates weak secret, generates strong secret, applies
    let generated = generate_controller_secret();
    assert_eq!(generated.len(), 32);

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Kernel, cx));
        assert!(!settings_view.read(cx).is_external_controller_expanded());
        let _ = window.draw(cx);

        settings_view.update(cx, |v, cx| v.toggle_external_controller_expanded(cx));
        assert!(settings_view.read(cx).is_external_controller_expanded());
        let _ = window.draw(cx);

        // Weak secret rejected
        settings_view.update(cx, |v, cx| {
            v.set_external_controller_inputs(
                true,
                "127.0.0.1:9090",
                "1234",
                "https://yacd.metacubex.one",
                true,
                window,
                cx,
            );
            assert!(!v.apply_external_controller_form(window, cx));
            assert!(v.external_controller_error().is_some());
        });

        // Generate strong secret & apply
        settings_view.update(cx, |v, cx| {
            let secret = v.generate_external_controller_secret(window, cx);
            assert!(secret.len() >= 16);
            assert!(v.apply_external_controller_form(window, cx));
        });
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "external controller enabled persisted",
        |cx| {
            cx.read(|cx| {
                let ec = &store.read(cx).settings().syncable.external_controller;
                ec.enabled && ec.listen_addr == "127.0.0.1:9090" && ec.secret.len() == 32
            })
        },
    );

    // 2. General: Hotkeys validation + apply (disabled to avoid grabbing real OS hotkeys) + clear
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::General, cx));
        let _ = window.draw(cx);

        // Live hotkey recorder: start -> Escape cancels -> start -> capture Ctrl+Shift+V -> clear
        settings_view.update(cx, |v, cx| {
            use verve_core::sys::HotkeyAction;
            v.start_hotkey_recording(HotkeyAction::ToggleWindow, window, cx);
            assert_eq!(
                v.recording_hotkey_action(),
                Some(HotkeyAction::ToggleWindow)
            );
            let esc = gpui::Keystroke::parse("escape").unwrap();
            assert!(v.record_hotkey_keystroke(&esc, cx));
            assert_eq!(v.recording_hotkey_action(), None);
            assert_eq!(v.hotkey_draft(HotkeyAction::ToggleWindow), "");

            v.start_hotkey_recording(HotkeyAction::ToggleWindow, window, cx);
            let combo = gpui::Keystroke::parse("ctrl-shift-v").unwrap();
            assert!(v.record_hotkey_keystroke(&combo, cx));
            assert_eq!(v.recording_hotkey_action(), None);
            assert_eq!(v.hotkey_draft(HotkeyAction::ToggleWindow), "Ctrl+Shift+V");

            v.clear_hotkey_draft(HotkeyAction::ToggleWindow, cx);
            assert_eq!(v.hotkey_draft(HotkeyAction::ToggleWindow), "");
        });

        // Duplicate shortcuts rejected before hitting backend
        settings_view.update(cx, |v, cx| {
            v.set_hotkey_inputs("Ctrl+Alt+V", "Ctrl+Alt+V", "", "", "", window, cx);
            assert!(!v.apply_hotkeys_with_enabled(false, window, cx));
            assert!(v.hotkeys_form_error().is_some());
        });

        // Distinct shortcuts accepted and persisted
        settings_view.update(cx, |v, cx| {
            v.set_hotkey_inputs("Ctrl+Alt+V", "Ctrl+Alt+P", "", "", "", window, cx);
            assert!(v.apply_hotkeys_with_enabled(false, window, cx));
        });
    })
    .unwrap();

    wait_until(cx, Duration::from_secs(3), "hotkeys persisted", |cx| {
        cx.read(|cx| {
            let hk = &store.read(cx).settings().syncable.hotkeys;
            hk.toggle_window.as_deref() == Some("Ctrl+Alt+V")
                && hk.toggle_system_proxy.as_deref() == Some("Ctrl+Alt+P")
        })
    });

    // Clear hotkeys
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.clear_hotkeys(window, cx));
    })
    .unwrap();

    wait_until(cx, Duration::from_secs(3), "hotkeys cleared", |cx| {
        cx.read(|cx| {
            store
                .read(cx)
                .settings()
                .syncable
                .hotkeys
                .toggle_window
                .is_none()
        })
    });

    // 3. Maintenance: DiagnosticPreviewSheet + .zip bundle export
    let diag_zip = dir.path().join("verve-diag-test.zip");
    let diag_sheet = cx
        .update_window(window, |_, window, cx| {
            settings_view.update(cx, |v, cx| {
                v.select_category(SettingsCategory::Maintenance, cx)
            });
            let _ = window.draw(cx);

            settings_view.update(cx, |v, cx| {
                v.export_diagnostic_bundle_to(diag_zip.clone(), window, cx);
                v.open_diagnostic_preview_sheet(window, cx)
            })
        })
        .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "diagnostic preview loaded and zip exported",
        |cx| cx.read(|cx| diag_sheet.read(cx).preview().is_some()) && diag_zip.exists(),
    );

    // Verify secret is redacted in preview and connection quality checks are populated!
    let preview = cx.read(|cx| diag_sheet.read(cx).preview().cloned().unwrap());
    assert!(preview.redacted_settings_toml.contains("<REDACTED>"));
    assert!(!preview.summary_text.is_empty());
    assert_eq!(preview.connection_quality_checks.len(), 5);

    // Render every section tab inside DiagnosticPreviewSheet cleanly
    for sec in [
        DiagnosticSection::Summary,
        DiagnosticSection::Settings,
        DiagnosticSection::Local,
        DiagnosticSection::ActiveYaml,
        DiagnosticSection::RecentLogs,
    ] {
        cx.update_window(window, |_, window, cx| {
            diag_sheet.update(cx, |s, cx| s.set_section(sec, cx));
            let _ = window.draw(cx);
        })
        .unwrap();
    }

    cx.update_window(window, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();

    // 4. AppShell::navigate closes SideSheetHost + TrayController Confirm on Exit
    commands.set_confirm_on_exit(true);
    wait_until(cx, Duration::from_secs(3), "confirm_on_exit = true", |cx| {
        cx.read(|cx| store.read(cx).settings().syncable.confirm_on_exit)
    });

    let quit_called = Rc::new(AtomicBool::new(false));
    let quit_flag = Rc::clone(&quit_called);
    let (tray_tx, tray_rx) = tokio::sync::mpsc::unbounded_channel();
    let tray_backend = Arc::new(Mutex::new(HeadlessTrayBackend::with_sender(tray_tx)));
    let opened_shell: Rc<RefCell<Option<Entity<AppShell>>>> = Rc::new(RefCell::new(None));
    let opened_shell_cb = Rc::clone(&opened_shell);
    let open_store = store.clone();
    let open_commands = commands.clone();

    let tray = cx.new(|cx| {
        TrayController::new(
            Box::new(SharedHeadlessTray(Arc::clone(&tray_backend))),
            tray_rx,
            store.clone(),
            commands.clone(),
            Rc::new(move |cx| {
                let opts = default_main_window_options(cx);
                let s = open_store.clone();
                let c = open_commands.clone();
                let slot = Rc::clone(&opened_shell_cb);
                MaterialRoot::open_window(opts, cx, move |window, cx| {
                    let shell = cx.new(|cx| AppShell::new(s, c, window, cx));
                    *slot.borrow_mut() = Some(shell.clone());
                    shell
                })
            }),
            Some(Rc::new(move |_| {
                quit_flag.store(true, Ordering::SeqCst);
            })),
            cx,
        )
    });

    // Trigger TrayAction::Quit while confirm_on_exit == true
    cx.update(|cx| {
        tray.update(cx, |ctrl, cx| ctrl.handle_action(TrayAction::Quit, cx));
    });
    cx.run_until_parked();

    assert!(
        !quit_called.load(Ordering::SeqCst),
        "must NOT quit immediately when confirm_on_exit is true"
    );
    let shell_for_confirm = opened_shell
        .borrow()
        .clone()
        .expect("TrayAction::Quit must show window with AppShell");
    assert!(
        cx.read(|cx| shell_for_confirm
            .read(cx)
            .confirm_host()
            .read(cx)
            .is_open(cx)),
        "ConfirmDialogHost must open for quit confirmation"
    );

    // Also verify AppShell::navigate closes an open SideSheetHost
    let main_win = cx
        .read(|cx| tray.read(cx).active_window())
        .expect("active window");
    cx.update_window(main_win, |_, window, cx| {
        let body = cx.new(|_| DummySheetBody);
        let sh = shell_for_confirm.read(cx).shell_handle().clone();
        sh.open_sheet(SideSheetSpec::new("Test", body.into()), window, cx);
        assert!(shell_for_confirm.read(cx).sheet_host().read(cx).is_open(cx));
        shell_for_confirm.update(cx, |s, cx| s.navigate(RouteId::Proxies, window, cx));
        assert!(!shell_for_confirm.read(cx).sheet_host().read(cx).is_open(cx));
    })
    .unwrap();

    // Now disable confirm_on_exit and trigger TrayAction::Quit -> quits immediately!
    commands.set_confirm_on_exit(false);
    wait_until(
        cx,
        Duration::from_secs(3),
        "confirm_on_exit = false",
        |cx| cx.read(|cx| !store.read(cx).settings().syncable.confirm_on_exit),
    );
    cx.update(|cx| {
        tray.update(cx, |ctrl, cx| ctrl.handle_action(TrayAction::Quit, cx));
    });
    wait_until(cx, Duration::from_secs(3), "on_quit invoked", |_| {
        quit_called.load(Ordering::SeqCst)
    });
}
