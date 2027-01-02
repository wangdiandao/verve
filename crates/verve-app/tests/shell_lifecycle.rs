//! Headless `#[gpui::test]` integration suite for `AppShell`, `UiStore`,
//! scoped `SideSheetHost` / `ConfirmDialogHost`, `UiTelemetryLease`, and `TrayController` residency.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Entity, IntoElement, ParentElement, Render, TestAppContext, WeakEntity, div,
};
use gpui_material::MaterialRoot;
use verve_app::{
    AppShell, CommandDispatcher, ConfirmDialogSpec, RouteId, SideSheetSpec, TelemetrySource,
    TrayController, UiStore, default_main_window_options,
};

static LOCALE_TEST_MUTEX: Mutex<()> = Mutex::new(());

struct SharedHeadlessTray(Arc<Mutex<HeadlessTrayBackend>>);

impl verve_core::sys::TrayBackend for SharedHeadlessTray {
    fn update_state(
        &mut self,
        state: &verve_core::sys::TrayMenuState,
    ) -> Result<(), verve_core::sys::SysError> {
        self.0.lock().unwrap().update_state(state)
    }

    fn update_dynamic_menu(
        &mut self,
        menu: &verve_core::sys::TrayDynamicMenu,
    ) -> Result<(), verve_core::sys::SysError> {
        self.0.lock().unwrap().update_dynamic_menu(menu)
    }

    fn update_tooltip_detail(&mut self, detail: &str) -> Result<(), verve_core::sys::SysError> {
        self.0.lock().unwrap().update_tooltip_detail(detail)
    }
}
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyNode,
    ProxyTopology, RuleEntry, RuleSnapshot, TelemetryEvent, TelemetryKind, TelemetryStream,
    TrafficSample,
};
use verve_core::sys::{
    HeadlessTrayBackend, InMemorySystemProxyBackend, TrayAction, TrayRichAction,
};
use verve_core::{AppCoordinator, CoordinatorConfig};
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, apply_theme, build_material_theme, init_ui_kit, theme_tokens,
};

#[derive(Clone)]
struct TestKernel {
    stream_open: Arc<AtomicBool>,
    selected_node: Arc<Mutex<String>>,
    select_calls: Arc<Mutex<Vec<(String, String)>>>,
}

impl Default for TestKernel {
    fn default() -> Self {
        Self {
            stream_open: Arc::new(AtomicBool::new(false)),
            selected_node: Arc::new(Mutex::new("hk-01".into())),
            select_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ProxyKernel for TestKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities {
            supports_traffic_stream: true,
            supports_memory_stream: true,
            supports_connections_stream: true,
            supports_logs_stream: true,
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
        let current = self.selected_node.lock().unwrap().clone();
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "hk-01".into(),
            ProxyNode {
                name: "hk-01".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(38),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        nodes.insert(
            "jp-02".into(),
            ProxyNode {
                name: "jp-02".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(64),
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
                    now: Some(current),
                    fixed: None,
                    all: vec!["hk-01".into(), "jp-02".into(), "DIRECT".into()],
                    hidden: false,
                    test_url: None,
                },
                ProxyGroup {
                    name: "GLOBAL".into(),
                    kind: ProxyGroupKind::Select,
                    now: Some("Proxy".into()),
                    fixed: None,
                    all: vec!["Proxy".into(), "hk-01".into(), "DIRECT".into()],
                    hidden: false,
                    test_url: None,
                },
            ],
            nodes,
        })
    }

    async fn select_proxy(&self, group: &str, name: &str) -> Result<(), KernelError> {
        *self.selected_node.lock().unwrap() = name.to_owned();
        self.select_calls
            .lock()
            .unwrap()
            .push((group.to_owned(), name.to_owned()));
        Ok(())
    }

    async fn test_delay(
        &self,
        _name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        Ok(38)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(RuleSnapshot {
            rules: vec![RuleEntry {
                kind: "MATCH".into(),
                payload: String::new(),
                proxy: "Proxy".into(),
            }],
            providers: Vec::new(),
        })
    }

    async fn update_provider(&self, _kind: ProviderKind, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn close_connection(&self, _id: Option<&str>) -> Result<(), KernelError> {
        Ok(())
    }

    async fn open_telemetry(&self, kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        if kind == TelemetryKind::Traffic {
            self.stream_open.store(true, Ordering::SeqCst);
            let sample = futures_util::stream::once(async {
                Ok(TelemetryEvent::Traffic(TrafficSample {
                    up_bps: 1_024,
                    down_bps: 8_192,
                }))
            });
            return Ok(Box::pin(futures_util::StreamExt::chain(
                sample,
                futures_util::stream::pending(),
            )));
        }
        Ok(Box::pin(futures_util::stream::pending()))
    }
}

struct DummySheetBody;

impl Render for DummySheetBody {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl IntoElement {
        div().child("Scoped sheet content")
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
            "timed out waiting for async UI/coordinator condition: {label}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn shell_navigates_all_routes_toggles_theme_and_opens_hosts(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();
    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(TestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-nav"),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    rt.block_on(async {
        handle
            .bus()
            .import_local_profile(
                "demo",
                "Demo Profile",
                "mixed-port: 7890\nrules:\n  - MATCH,DIRECT\n",
                None,
            )
            .await
            .unwrap();
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });
    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    // Verify all 5 routes render cleanly without panicking.
    for route in RouteId::ALL {
        cx.update_window(window, |_, window, cx| {
            shell.update(cx, |s, cx| s.navigate(route, window, cx));
            let _ = window.draw(cx);
        })
        .expect("route draw must succeed");
        assert_eq!(cx.read(|cx| shell.read(cx).active_route()), route);
    }

    // Verify Concept C top navigation bar, compact-nav toggle, and zero-sidebar chrome.
    cx.update(|cx| cx.set_reduce_motion(false));
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| s.toggle_compact_nav(cx));
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &gpui::ElementId::from("verve-top-nav"))
                .is_some(),
            "Concept C top navigation bar must be mounted"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &gpui::ElementId::from("verve-primary-nav"))
                .is_some(),
            "Centered pill destination switcher must be mounted"
        );
    })
    .unwrap();
    assert!(cx.read(|cx| shell.read(cx).is_compact_nav()));

    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| s.toggle_compact_nav(cx));
        let _ = window.draw(cx);
    })
    .unwrap();
    assert!(!cx.read(|cx| shell.read(cx).is_compact_nav()));

    // Toggle Light -> Dark theme and verify surface tokens flip.
    let light_surface = cx.read(|cx| theme_tokens(cx).surface);
    cx.update(|cx| {
        let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
        apply_theme(dark, cx);
    });
    cx.run_until_parked();
    let dark_surface = cx.read(|cx| theme_tokens(cx).surface);
    assert_ne!(light_surface, dark_surface);
    assert!(cx.read(|cx| theme_tokens(cx).is_dark));

    // Open and close SideSheetHost & ConfirmDialogHost via ShellHandle.
    let confirmed = Rc::new(AtomicBool::new(false));
    let confirmed_c = Rc::clone(&confirmed);

    cx.update_window(window, |_, window, cx| {
        let handle = shell.read(cx).shell_handle().clone();
        let body = cx.new(|_| DummySheetBody);
        handle.open_sheet(SideSheetSpec::new("Inspect", body.into()), window, cx);
        let _ = window.draw(cx);
        assert!(shell.read(cx).sheet_host().read(cx).is_open(cx));
        handle.close_sheet(window, cx);
        assert!(!shell.read(cx).sheet_host().read(cx).is_open(cx));

        handle.open_confirm(
            ConfirmDialogSpec::new("Confirm", "Proceed?", "Yes", move |_, _| {
                confirmed_c.store(true, Ordering::SeqCst);
            })
            .destructive(true),
            window,
            cx,
        );
        let _ = window.draw(cx);
        assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));
        handle.close_confirm(window, cx);
        assert!(!shell.read(cx).confirm_host().read(cx).is_open(cx));
    })
    .unwrap();

    assert!(!confirmed.load(Ordering::SeqCst));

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
fn window_close_drops_telemetry_leases_and_tray_reopens_with_live_state(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();
    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(TestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-tray"),
                system_proxy_backend: Some(sysproxy_backend.clone()),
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
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    let (tray_backend, tray_rx) = HeadlessTrayBackend::new();
    let backend_handle = Arc::new(Mutex::new(tray_backend));

    let last_shell: Rc<RefCell<Option<WeakEntity<AppShell>>>> = Rc::new(RefCell::new(None));
    let last_shell_c = Rc::clone(&last_shell);

    let open_store = store.clone();
    let open_cmds = commands.clone();
    let open_window = Rc::new(move |cx: &mut gpui::App| {
        let opts = default_main_window_options(cx);
        let store_c = open_store.clone();
        let cmds_c = open_cmds.clone();
        let cap = Rc::clone(&last_shell_c);
        MaterialRoot::open_window(opts, cx, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx));
            *cap.borrow_mut() = Some(shell.downgrade());
            shell
        })
    });

    let tray = cx.update(|cx| {
        cx.new(|cx| {
            TrayController::new(
                Box::new(SharedHeadlessTray(Arc::clone(&backend_handle))),
                tray_rx,
                store.clone(),
                commands.clone(),
                open_window,
                Some(Rc::new(|_| {})),
                cx,
            )
        })
    });

    // Open initial AppShell on Overview: Traffic stream must be active (OverviewView = 1 lease).
    let (foreground, open_task) = cx.update(|cx| {
        (
            cx.foreground_executor().clone(),
            tray.update(cx, |ctrl, cx| ctrl.show_or_focus_window(cx)),
        )
    });
    let win1 = foreground.block_test(open_task).expect("open first window");

    cx.update_window(win1, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(telemetry_hub.ref_count(TelemetryKind::Traffic), 1);
    assert_eq!(telemetry_hub.ref_count(TelemetryKind::Memory), 1);
    assert!(cx.read(|cx| tray.read(cx).menu_state().window_visible));

    // Close the window: AppShell + OverviewView must drop, releasing all TelemetryLeases (`ref_count == 0`),
    // while AppCoordinator and TrayController remain alive!
    cx.update_window(win1, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "window close drops leases",
        |cx| {
            telemetry_hub.ref_count(TelemetryKind::Traffic) == 0
                && telemetry_hub.ref_count(TelemetryKind::Memory) == 0
                && !cx.read(|cx| tray.read(cx).menu_state().window_visible)
        },
    );

    assert!(
        last_shell.borrow().as_ref().unwrap().upgrade().is_none(),
        "AppShell entity must be dropped when window closes"
    );

    // Emit TrayAction::SetProxyMode("global") while no window is open.
    backend_handle
        .lock()
        .unwrap()
        .emit_action(TrayAction::SetProxyMode("global".into()))
        .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "set proxy mode reflected in UiStore",
        |cx| {
            cx.read(|cx| {
                store.read(cx).runtime().proxy_mode == verve_core::kernel::ProxyMode::Global
            })
        },
    );
    assert_eq!(
        cx.read(|cx| tray.read(cx).menu_state().proxy_mode.clone()),
        "global"
    );

    // Emit TrayAction::ToggleSystemProxy while kernel is stopped: must be rejected (no proxy blackhole).
    let err_rx = commands.subscribe_errors();
    backend_handle
        .lock()
        .unwrap()
        .emit_action(TrayAction::ToggleSystemProxy)
        .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "enabling system proxy while stopped reports error",
        |_| !err_rx.is_empty(),
    );
    assert!(!sysproxy_backend.snapshot().enable);
    assert!(!cx.read(|cx| store.read(cx).runtime().system_proxy_enabled));

    // Emit TrayAction::ShowWindow: a brand-new AppShell window opens reflecting `proxy_mode == Global`.
    backend_handle
        .lock()
        .unwrap()
        .emit_action(TrayAction::ShowWindow)
        .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "tray ShowWindow reopens window",
        |cx| {
            cx.read(|cx| tray.read(cx).menu_state().window_visible)
                && cx.read(|cx| tray.read(cx).active_window().is_some())
        },
    );

    let win2 = cx
        .read(|cx| tray.read(cx).active_window())
        .expect("reopened window must exist");
    cx.update_window(win2, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reopened_shell = last_shell
        .borrow()
        .as_ref()
        .and_then(|w| w.upgrade())
        .expect("reopened AppShell must be alive");
    assert_eq!(
        cx.read(|cx| reopened_shell
            .read(cx)
            .store()
            .read(cx)
            .runtime()
            .proxy_mode),
        verve_core::kernel::ProxyMode::Global
    );
    drop(reopened_shell);
    assert_eq!(telemetry_hub.ref_count(TelemetryKind::Traffic), 1);
    assert_eq!(telemetry_hub.ref_count(TelemetryKind::Memory), 1);

    // Cleanly close and shut down coordinator.
    cx.update_window(win2, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "final window close drops leases",
        |_| {
            telemetry_hub.ref_count(TelemetryKind::Traffic) == 0
                && telemetry_hub.ref_count(TelemetryKind::Memory) == 0
        },
    );

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn bilingual_locale_switching_updates_ui_tray_and_persists(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(TestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-i18n"),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    rt.block_on(async {
        handle
            .bus()
            .import_local_profile(
                "demo",
                "Demo Profile",
                "mixed-port: 7890\nrules:\n  - MATCH,DIRECT\n",
                None,
            )
            .await
            .unwrap();
    });

    cx.update(|cx| {
        let initial_locale = handle.snapshot().settings.syncable.locale.clone();
        verve_app::i18n::apply_locale(&initial_locale);
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    let (tray_backend, tray_rx) = HeadlessTrayBackend::new();
    let backend_handle = Arc::new(Mutex::new(tray_backend));

    let open_store = store.clone();
    let open_cmds = commands.clone();
    let shell_ref: Rc<RefCell<Option<Entity<AppShell>>>> = Rc::new(RefCell::new(None));
    let shell_cap = Rc::clone(&shell_ref);
    let open_window = Rc::new(move |cx: &mut gpui::App| {
        let opts = default_main_window_options(cx);
        let store_c = open_store.clone();
        let cmds_c = open_cmds.clone();
        let cap = Rc::clone(&shell_cap);
        MaterialRoot::open_window(opts, cx, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx));
            *cap.borrow_mut() = Some(shell.clone());
            shell
        })
    });

    let tray = cx.update(|cx| {
        cx.new(|cx| {
            TrayController::new(
                Box::new(SharedHeadlessTray(Arc::clone(&backend_handle))),
                tray_rx,
                store.clone(),
                commands.clone(),
                open_window,
                Some(Rc::new(|_| {})),
                cx,
            )
        })
    });

    let (foreground, open_task) = cx.update(|cx| {
        (
            cx.foreground_executor().clone(),
            tray.update(cx, |ctrl, cx| ctrl.show_or_focus_window(cx)),
        )
    });
    let win = foreground.block_test(open_task).expect("open window");
    let shell = shell_ref.borrow().clone().expect("shell captured");

    assert_eq!(
        cx.read(|cx| tray.read(cx).dynamic_menu().pages_label.clone()),
        "前往"
    );
    // 1. Default startup locale is zh-CN.
    assert_eq!(RouteId::Overview.localized_label(), "概览");
    assert_eq!(
        cx.read(|cx| tray.read(cx).menu_state().labels.mode_rule.clone()),
        "模式：规则"
    );
    assert_eq!(
        cx.read(|cx| tray.read(cx).menu_state().labels.quit.clone()),
        "退出"
    );

    for route in RouteId::ALL {
        cx.update_window(win, |_, window, cx| {
            shell.update(cx, |s, cx| s.navigate(route, window, cx));
            let _ = window.draw(cx);
        })
        .expect("zh-CN route draw must succeed");
    }

    // 2. Switch to en-US and verify live store, global locale, tray labels, and all 5 routes.
    commands.set_locale("en-US");
    wait_until(
        cx,
        Duration::from_secs(2),
        "locale switches to en-US",
        |cx| {
            cx.read(|cx| store.read(cx).settings().syncable.locale == "en-US")
                && cx.read(|cx| tray.read(cx).menu_state().labels.mode_rule == "Mode: Rule")
        },
    );

    assert_eq!(RouteId::Overview.localized_label(), "Overview");
    assert_eq!(RouteId::Settings.localized_label(), "Settings");
    assert_eq!(
        cx.read(|cx| tray.read(cx).menu_state().labels.show_window.clone()),
        "Show Verve"
    );
    assert_eq!(
        cx.read(|cx| tray.read(cx).menu_state().labels.quit.clone()),
        "Quit"
    );

    for route in RouteId::ALL {
        cx.update_window(win, |_, window, cx| {
            shell.update(cx, |s, cx| s.navigate(route, window, cx));
            let _ = window.draw(cx);
        })
        .expect("en-US route draw must succeed");
    }

    // 3. Switch back to zh-CN and verify persistence in settings.toml.
    commands.set_locale("zh-CN");
    wait_until(
        cx,
        Duration::from_secs(2),
        "locale switches back to zh-CN",
        |cx| {
            cx.read(|cx| store.read(cx).settings().syncable.locale == "zh-CN")
                && cx.read(|cx| tray.read(cx).menu_state().labels.mode_rule == "模式：规则")
        },
    );
    assert_eq!(RouteId::Overview.localized_label(), "概览");

    cx.update_window(win, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });

    let reloaded = ConfigManager::open(dir.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    assert_eq!(reloaded.locale, "zh-CN");
}

#[gpui::test]
fn rich_tray_syncs_profiles_outbound_submenus_and_handles_actions(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(TestKernel::default());

    let fake_bin = dir.path().join("fake-mihomo.txt");
    std::fs::write(&fake_bin, "not-an-executable").expect("write dummy file");

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-rich-tray"),
                kernel_binary_path: Some(fake_bin),
                startup_timeout: Duration::from_millis(200),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    rt.block_on(async {
        handle.bus().set_locale("en-US").await.unwrap();
        handle
            .bus()
            .import_local_profile(
                "home",
                "Home",
                "mixed-port: 7890\nrules:\n  - MATCH,DIRECT\n",
                None,
            )
            .await
            .unwrap();
        handle
            .bus()
            .import_local_profile(
                "work",
                "Work",
                "mixed-port: 7890\nrules:\n  - MATCH,DIRECT\n",
                None,
            )
            .await
            .unwrap();
        handle.bus().activate_profile("home").await.unwrap();
        handle.bus().refresh_proxies().await.unwrap();
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    let (action_tx, action_rx) = tokio::sync::mpsc::unbounded_channel();
    let (rich_tx, rich_rx) = tokio::sync::mpsc::unbounded_channel();
    let tray_backend = HeadlessTrayBackend::with_rich_sender(action_tx, rich_tx);
    let backend_handle = Arc::new(Mutex::new(tray_backend));

    let open_store = store.clone();
    let open_cmds = commands.clone();
    let open_window = Rc::new(move |cx: &mut gpui::App| {
        let opts = default_main_window_options(cx);
        let store_c = open_store.clone();
        let cmds_c = open_cmds.clone();
        MaterialRoot::open_window(opts, cx, move |window, cx| {
            cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
        })
    });

    let tray = cx.update(|cx| {
        cx.new(|cx| {
            TrayController::new_with_rich_actions(
                Box::new(SharedHeadlessTray(Arc::clone(&backend_handle))),
                action_rx,
                Some(rich_rx),
                store.clone(),
                commands.clone(),
                open_window,
                Some(Rc::new(|_| {})),
                cx,
            )
        })
    });

    // Verify initial dynamic menu captures Profiles, primary Selector group + cached delays, and Restart Kernel.
    let initial_dynamic = backend_handle
        .lock()
        .unwrap()
        .latest_dynamic_menu()
        .cloned()
        .expect("initial dynamic menu should be pushed");
    assert!(
        initial_dynamic.show_copy_terminal_proxy,
        "Copy Terminal Proxy Command is promoted to top level"
    );
    assert!(
        initial_dynamic.show_restart_kernel,
        "Restart Kernel is promoted to top level"
    );
    assert_eq!(initial_dynamic.pages_label, "Go to");
    assert_eq!(initial_dynamic.pages.len(), RouteId::ALL.len());
    assert_eq!(
        initial_dynamic.pages[4],
        ("settings".into(), "Settings".into())
    );
    assert_eq!(initial_dynamic.more_label, "More");
    let more_actions: Vec<TrayRichAction> = initial_dynamic
        .more
        .iter()
        .map(|item| item.action.clone())
        .collect();
    assert_eq!(
        more_actions,
        vec![
            TrayRichAction::CloseAllConnections,
            TrayRichAction::UpdateActiveProfile,
            TrayRichAction::UpdateAllProfiles,
            TrayRichAction::OpenDataDir,
            TrayRichAction::OpenLogsDir,
        ]
    );
    assert!(
        !initial_dynamic.more[0].enabled,
        "closing connections needs a running kernel"
    );
    assert_eq!(initial_dynamic.profiles_label, "Profiles");
    assert_eq!(initial_dynamic.outbound_label, "Outbound");
    assert_eq!(initial_dynamic.proxies_label, "Proxy Nodes");
    assert_eq!(
        initial_dynamic.copy_terminal_proxy_label,
        "Copy Terminal Proxy Command"
    );
    assert_eq!(initial_dynamic.restart_kernel_label, "Restart Kernel");
    assert_eq!(initial_dynamic.profiles.len(), 2);
    assert!(
        initial_dynamic
            .profiles
            .iter()
            .any(|p| p.id == "home" && p.active)
    );
    assert!(
        initial_dynamic
            .profiles
            .iter()
            .any(|p| p.id == "work" && !p.active)
    );

    let group = initial_dynamic
        .primary_group()
        .expect("primary selector group should be present");
    assert_eq!(group.name, "Proxy");
    assert_eq!(group.selected.as_deref(), Some("hk-01"));
    assert_eq!(group.nodes.len(), 3);
    assert_eq!(group.nodes[0].name, "hk-01");
    assert_eq!(group.nodes[0].delay_ms, Some(38));
    assert!(group.nodes[0].active);
    assert_eq!(group.nodes[1].name, "jp-02");
    assert_eq!(group.nodes[1].delay_ms, Some(64));
    assert!(!group.nodes[1].active);

    // 1. Switch outbound node via rich tray action and verify kernel + dynamic menu update.
    backend_handle
        .lock()
        .unwrap()
        .emit_rich_action(TrayRichAction::SelectOutboundNode {
            group: "Proxy".into(),
            node: "jp-02".into(),
        })
        .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "rich tray SelectOutboundNode updates primary group",
        |cx| {
            cx.read(|cx| {
                tray.read(cx)
                    .dynamic_menu()
                    .primary_group()
                    .and_then(|g| g.selected.as_deref())
                    == Some("jp-02")
            })
        },
    );
    assert_eq!(
        kernel.select_calls.lock().unwrap().last(),
        Some(&("Proxy".to_owned(), "jp-02".to_owned()))
    );

    // 2. Switch active profile via rich tray action and verify active checkmark moves to "work".
    backend_handle
        .lock()
        .unwrap()
        .emit_rich_action(TrayRichAction::SelectProfile("work".into()))
        .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "rich tray SelectProfile activates work profile",
        |cx| {
            cx.read(|cx| {
                tray.read(cx)
                    .dynamic_menu()
                    .profiles
                    .iter()
                    .any(|p| p.id == "work" && p.active)
            })
        },
    );

    // 3. Emit RestartKernel rich tray action (dispatches cleanly without panic; reports error toast when no kernel binary).
    let err_rx = commands.subscribe_errors();
    backend_handle
        .lock()
        .unwrap()
        .emit_rich_action(TrayRichAction::RestartKernel)
        .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "rich tray RestartKernel dispatches to coordinator",
        |_| !err_rx.is_empty(),
    );

    // 3b. Copy Terminal Proxy Command respects persisted `local.terminal_shell` and includes `no_proxy`.
    handle.snapshots().publish_settings(|s| {
        s.local.terminal_shell = Some("fish".into());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "tray sees persisted terminal_shell = fish",
        |cx| {
            cx.read(|cx| store.read(cx).settings().local.terminal_shell.as_deref() == Some("fish"))
        },
    );
    backend_handle
        .lock()
        .unwrap()
        .emit_rich_action(TrayRichAction::CopyTerminalProxyCommand)
        .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "terminal proxy command copied with fish no_proxy",
        |cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .is_some_and(|text| {
                    text.contains("set -x http_proxy http://127.0.0.1:")
                        && text.contains("set -x no_proxy localhost,127.0.0.1,::1")
                })
        },
    );

    // 3c. While the kernel runs the tray holds its own traffic lease and shows a throttled
    //     speed line in the tooltip; both go away when the kernel stops.
    handle
        .snapshots()
        .publish_runtime(|r| r.kernel_running = true);
    handle.snapshots().publish_telemetry(|t| {
        t.upload_bps = 2048;
        t.download_bps = 4096;
    });
    wait_until(cx, Duration::from_secs(2), "tray speed tooltip", |cx| {
        cx.read(|cx| {
            let tray = tray.read(cx);
            tray.holds_traffic_lease() && tray.tooltip_detail().contains('↓')
        })
    });
    assert!(
        backend_handle
            .lock()
            .unwrap()
            .tooltip_details()
            .last()
            .is_some_and(|line| line.contains('↑'))
    );
    handle
        .snapshots()
        .publish_runtime(|r| r.kernel_running = false);
    wait_until(
        cx,
        Duration::from_secs(2),
        "tray speed tooltip cleared",
        |cx| {
            cx.read(|cx| {
                let tray = tray.read(cx);
                !tray.holds_traffic_lease() && tray.tooltip_detail().is_empty()
            })
        },
    );

    // 4. Verify basic action emitted via emit_action is handled exactly once (not doubled by rich_rx).
    while err_rx.try_recv().is_ok() {}
    backend_handle
        .lock()
        .unwrap()
        .emit_action(TrayAction::SetProxyMode("global".into()))
        .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "basic action switches proxy mode",
        |cx| {
            cx.read(|cx| {
                store.read(cx).runtime().proxy_mode == verve_core::kernel::ProxyMode::Global
            })
        },
    );
    backend_handle
        .lock()
        .unwrap()
        .emit_action(TrayAction::ToggleSystemProxy)
        .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "stopped kernel rejects ToggleSystemProxy once",
        |_| !err_rx.is_empty(),
    );
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    let mut err_count = 0usize;
    while err_rx.try_recv().is_ok() {
        err_count += 1;
    }
    assert_eq!(
        err_count, 1,
        "basic TrayAction must be dispatched once, not duplicated by rich_rx"
    );

    // 5. Switching proxy mode updates the tray's primary outbound submenu (Global -> GLOBAL, Direct -> None, Rule -> Proxy).
    backend_handle
        .lock()
        .unwrap()
        .emit_action(TrayAction::SetProxyMode("global".into()))
        .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "global mode switches tray primary group to GLOBAL",
        |cx| {
            cx.read(|cx| {
                tray.read(cx)
                    .dynamic_menu()
                    .primary_group()
                    .map(|g| g.name.as_str())
                    == Some("GLOBAL")
            })
        },
    );

    backend_handle
        .lock()
        .unwrap()
        .emit_action(TrayAction::SetProxyMode("direct".into()))
        .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "direct mode hides tray primary outbound submenu",
        |cx| cx.read(|cx| tray.read(cx).dynamic_menu().outbound_groups.is_empty()),
    );

    backend_handle
        .lock()
        .unwrap()
        .emit_action(TrayAction::SetProxyMode("rule".into()))
        .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "rule mode restores first visible selector group in tray",
        |cx| {
            cx.read(|cx| {
                tray.read(cx)
                    .dynamic_menu()
                    .primary_group()
                    .map(|g| g.name.as_str())
                    == Some("Proxy")
            })
        },
    );

    // 6. Delay-testing throttling: latency-only updates while `delay_testing` is active do NOT
    //    rebuild the tray menu; once `delay_testing` finishes, a single flush delivers all results.
    let pushes_before_delay_test = backend_handle.lock().unwrap().dynamic_menu_history().len();
    handle.snapshots().publish_proxies(|p| {
        p.delay_testing.insert("hk-01".into());
        p.delay_testing.insert("jp-02".into());
        if let Some(n) = p.nodes.get_mut("hk-01") {
            n.latest_delay_ms = Some(19);
        }
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore observes delay_testing hk-01",
        |cx| cx.read(|cx| store.read(cx).proxies().delay_testing.contains("hk-01")),
    );
    handle.snapshots().publish_proxies(|p| {
        if let Some(n) = p.nodes.get_mut("jp-02") {
            n.latest_delay_ms = Some(29);
        }
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore observes updated jp-02 delay while testing",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .proxies()
                    .nodes
                    .get("jp-02")
                    .and_then(|n| n.latest_delay_ms)
                    == Some(29)
            })
        },
    );
    assert_eq!(
        backend_handle.lock().unwrap().dynamic_menu_history().len(),
        pushes_before_delay_test,
        "delay-only updates during delay_testing must not trigger tray menu rebuilds"
    );

    // Finish delay test -> single flush with both updated delays.
    handle.snapshots().publish_proxies(|p| {
        p.delay_testing.clear();
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "single tray menu flush on delay_testing completion",
        |cx| {
            cx.read(|cx| {
                tray.read(cx)
                    .dynamic_menu()
                    .primary_group()
                    .is_some_and(|g| {
                        g.nodes
                            .iter()
                            .any(|n| n.name == "hk-01" && n.delay_ms == Some(19))
                            && g.nodes
                                .iter()
                                .any(|n| n.name == "jp-02" && n.delay_ms == Some(29))
                    })
            })
        },
    );
    assert_eq!(
        backend_handle.lock().unwrap().dynamic_menu_history().len(),
        pushes_before_delay_test + 1,
        "ending delay_testing must emit exactly one coalesced tray menu flush"
    );

    // 7. ToggleWindow activates an occluded (visible, inactive) window instead of hiding it,
    //    hides an active window, and HideWindow always hides.
    let (foreground, open_task) = cx.update(|cx| {
        (
            cx.foreground_executor().clone(),
            tray.update(cx, |ctrl, cx| ctrl.show_or_focus_window(cx)),
        )
    });
    let main_win = foreground.block_test(open_task).expect("open main window");
    cx.update_window(main_win, |_, window, _| {
        window.activate_window();
    })
    .unwrap();
    cx.run_until_parked();
    // Open a second window to steal active focus so `main_win` becomes visible-but-occluded.
    let other_task = cx.update(|cx| {
        cx.open_window(gpui::WindowOptions::default(), |_, cx| {
            cx.new(|_| gpui::Empty)
        })
    });
    let other_win = foreground
        .block_test(other_task)
        .expect("open occluding window");
    cx.update_window(other_win.into(), |_, window, _| {
        window.activate_window();
    })
    .unwrap();
    cx.run_until_parked();
    let main_is_active_before = cx
        .update_window(main_win, |_, window, _| window.is_window_active())
        .unwrap();
    assert!(
        !main_is_active_before,
        "main window should be inactive while occluded by another window"
    );

    // ToggleWindow while occluded -> activates main window rather than hiding it!
    tray.update(cx, |ctrl, cx| {
        ctrl.handle_action(TrayAction::ToggleWindow, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| tray.read(cx).active_window()),
        Some(main_win),
        "ToggleWindow on an occluded window must keep it open and focus it"
    );
    assert!(
        cx.update_window(main_win, |_, window, _| window.is_window_active())
            .unwrap(),
        "ToggleWindow on an occluded window must activate it"
    );

    // ToggleWindow while active -> hides main window to tray!
    tray.update(cx, |ctrl, cx| {
        ctrl.handle_action(TrayAction::ToggleWindow, cx)
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "ToggleWindow on an active window hides it",
        |cx| cx.read(|cx| tray.read(cx).active_window().is_none()),
    );

    assert!(cx.read(|cx| tray.read(cx).menu_state().active_page.is_none()));
    tray.update(cx, |ctrl, cx| {
        ctrl.handle_rich_action(TrayRichAction::OpenPage("unknown".into()), cx);
        assert!(ctrl.active_window().is_none());
        ctrl.handle_rich_action(TrayRichAction::OpenPage("profiles".into()), cx);
        ctrl.handle_rich_action(TrayRichAction::OpenPage("settings".into()), cx);
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "latest tray page wins on reopen",
        |cx| cx.read(|cx| tray.read(cx).menu_state().active_page.as_deref() == Some("settings")),
    );
    let reopened = cx.read(|cx| tray.read(cx).active_window().unwrap());
    backend_handle
        .lock()
        .unwrap()
        .emit_rich_action(TrayRichAction::OpenPage("activity".into()))
        .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "tray navigates existing window",
        |cx| cx.read(|cx| tray.read(cx).menu_state().active_page.as_deref() == Some("activity")),
    );
    assert_eq!(cx.read(|cx| tray.read(cx).active_window()), Some(reopened));

    // Occlude again and verify explicit HideWindow still hides unconditionally.
    let (foreground, open_task2) = cx.update(|cx| {
        (
            cx.foreground_executor().clone(),
            tray.update(cx, |ctrl, cx| ctrl.show_or_focus_window(cx)),
        )
    });
    let main_win2 = foreground
        .block_test(open_task2)
        .expect("reopen main window");
    cx.update_window(other_win.into(), |_, window, _| {
        window.activate_window();
    })
    .unwrap();
    cx.run_until_parked();
    tray.update(cx, |ctrl, cx| {
        ctrl.handle_action(TrayAction::HideWindow, cx)
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "HideWindow hides even when main window is inactive",
        |cx| {
            cx.read(|cx| {
                tray.read(cx).active_window().is_none()
                    && !tray.read(cx).menu_state().window_visible
            })
        },
    );
    let _ = main_win2;
    let _ = cx.update_window(other_win.into(), |_, window, _| {
        window.remove_window();
    });
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn app_shell_keyboard_shortcuts_navigate_toggle_sidebar_and_respect_input_context(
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
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(TestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-shortcuts"),
                system_proxy_backend: Some(sysproxy_backend),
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
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    // Initial render focuses AppShell.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(shell.read(cx).active_route(), RouteId::Overview);
        assert!(!shell.read(cx).is_compact_nav());
    })
    .unwrap();

    // Ctrl+1..5 navigate across all 5 routes; Ctrl+B toggles compact top navigation bar mode.
    let mut vcx = gpui::VisualTestContext::from_window(window, cx);
    vcx.simulate_keystrokes("ctrl-2");
    vcx.read(|cx| assert_eq!(shell.read(cx).active_route(), RouteId::Proxies));

    vcx.simulate_keystrokes("ctrl-3");
    vcx.read(|cx| assert_eq!(shell.read(cx).active_route(), RouteId::Profiles));

    // The first subscription field receives focus. Cancelling it restores shell shortcuts.
    vcx.simulate_keystrokes("escape");
    vcx.read(|cx| assert_eq!(shell.read(cx).active_route(), RouteId::Overview));

    vcx.simulate_keystrokes("ctrl-4");
    vcx.read(|cx| assert_eq!(shell.read(cx).active_route(), RouteId::Activity));

    vcx.simulate_keystrokes("ctrl-5");
    vcx.read(|cx| assert_eq!(shell.read(cx).active_route(), RouteId::Settings));

    vcx.simulate_keystrokes("ctrl-1");
    vcx.read(|cx| assert_eq!(shell.read(cx).active_route(), RouteId::Overview));

    vcx.simulate_keystrokes("ctrl-b");
    vcx.read(|cx| assert!(shell.read(cx).is_compact_nav()));

    vcx.simulate_keystrokes("ctrl-b");
    vcx.read(|cx| assert!(!shell.read(cx).is_compact_nav()));

    // Verify that when focus is inside an `Input` key context (such as a TextField or CodeEditor),
    // shell shortcuts do NOT fire.
    struct InputGuardView {
        focus: gpui::FocusHandle,
    }
    impl Render for InputGuardView {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            use gpui::InteractiveElement as _;
            div().track_focus(&self.focus).key_context("Input")
        }
    }

    vcx.update(|window, cx| {
        let guard_view = cx.new(|cx| InputGuardView {
            focus: cx.focus_handle(),
        });
        let guard_focus = guard_view.read(cx).focus.clone();
        let sheet_host = shell.read(cx).sheet_host().clone();
        sheet_host.update(cx, |host, cx| {
            host.open(
                SideSheetSpec::new("Input Guard", guard_view.into()),
                window,
                cx,
            );
        });
        window.focus(&guard_focus, cx);
        let _ = window.draw(cx);
    });

    vcx.simulate_keystrokes("ctrl-2");
    vcx.simulate_keystrokes("ctrl-b");
    vcx.read(|cx| {
        assert_eq!(
            shell.read(cx).active_route(),
            RouteId::Overview,
            "Ctrl+2 must not hijack focus inside Input context"
        );
        assert!(
            !shell.read(cx).is_compact_nav(),
            "Ctrl+B must not hijack focus inside Input context"
        );
    });

    // Clean shutdown.
    vcx.update(|window, _| {
        window.remove_window();
    });
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn top_nav_pill_is_mathematically_centered_with_spring_indicator_and_logo(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(TestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-nav-center"),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(false);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    for locale in ["zh-CN", "en-US"] {
        verve_app::i18n::apply_locale(locale);
        // Draw two frames so nav pill canvas measurements settle.
        for _ in 0..2 {
            cx.update_window(window, |_, window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            })
            .expect("draw succeeds");
            cx.run_until_parked();
        }

        cx.update_window(window, |_, window, _cx| {
            let viewport_width = f32::from(window.viewport_size().width);
            let nav = gpui_base::test_support::find(
                window,
                &[],
                &gpui::ElementId::from("verve-primary-nav"),
            )
            .expect("verve-primary-nav must be observable");
            let bounds = nav.bounds();
            let nav_left = f32::from(bounds.left());
            let nav_right = f32::from(bounds.right());
            let nav_center = (nav_left + nav_right) * 0.5;
            let window_center = viewport_width * 0.5;
            let offset = (nav_center - window_center).abs();
            assert!(
                offset <= 4.0,
                "expected top nav pill centered within 4px for {locale}: nav=[{nav_left:.1}, {nav_right:.1}] center={nav_center:.1} vs window_center={window_center:.1} (diff={offset:.2}px)"
            );

            let brand = gpui_base::test_support::find(
                window,
                &[],
                &gpui::ElementId::from("verve-brand-emblem"),
            )
            .expect("Concept C VerveLogoMark must be mounted");
            let split = gpui_base::test_support::find(
                window,
                &[],
                &gpui::ElementId::from("verve-kernel-split-btn"),
            )
            .expect("Calm EditorialSplitButton must be mounted");
            assert!(
                f32::from(brand.bounds().right()) < nav_left,
                "brand mark must not overlap centered nav pill in {locale}"
            );
            assert!(
                nav_right < f32::from(split.bounds().left()),
                "centered nav pill must not overlap top-right split button in {locale} (nav_right={nav_right:.1}, split_left={:.1})",
                f32::from(split.bounds().left())
            );
            assert!(
                gpui_base::test_support::find(
                    window,
                    &[],
                    &gpui::ElementId::from("verve-nav-active-pill"),
                )
                .is_some(),
                "spring-animated sliding active pill must be mounted after measurement"
            );
        })
        .unwrap();
    }

    // Exercise spring sliding indicator and page fade-through across route transitions with motion enabled.
    let overview_pill_x = cx
        .update_window(window, |_, window, _| {
            f32::from(
                gpui_base::test_support::find(
                    window,
                    &[],
                    &gpui::ElementId::from("verve-nav-active-pill"),
                )
                .expect("overview sliding pill")
                .bounds()
                .left(),
            )
        })
        .unwrap();

    for route in [RouteId::Proxies, RouteId::Settings] {
        cx.update_window(window, |_, window, cx| {
            shell.update(cx, |s, cx| s.navigate(route, window, cx));
            let _ = window.draw(cx);
            let _ = window.draw(cx);
        })
        .expect("spring navigation draw must succeed");
        cx.run_until_parked();
    }

    // Verify sliding pill advances toward Settings tab once reduced motion snaps it settled.
    cx.update(|cx| cx.set_reduce_motion(true));
    let settings_pill_x = cx
        .update_window(window, |_, window, cx| {
            window.refresh();
            let _ = window.draw(cx);
            f32::from(
                gpui_base::test_support::find(
                    window,
                    &[],
                    &gpui::ElementId::from("verve-nav-active-pill"),
                )
                .expect("settings sliding pill")
                .bounds()
                .left(),
            )
        })
        .unwrap();
    assert!(
        settings_pill_x > overview_pill_x + 100.0,
        "sliding active pill must move right from Overview ({overview_pill_x:.1}) to Settings ({settings_pill_x:.1})"
    );

    // Exercise real SideSheetHost enter & exit spring presence with motion enabled, plus
    // immediate settlement under reduce_motion.
    cx.update(|cx| cx.set_reduce_motion(false));
    cx.update_window(window, |_, window, cx| {
        let sheet_body = cx.new(|_| DummySheetBody);
        let handle = shell.read(cx).shell_handle().clone();
        handle.open_sheet(
            SideSheetSpec::new("Spring Presence", sheet_body.into()),
            window,
            cx,
        );
        assert!(shell.read(cx).sheet_host().read(cx).is_open(cx));
        assert!(
            shell.read(cx).sheet_host().read(cx).is_animating(),
            "opening SideSheetHost with motion enabled must start enter spring"
        );
        let _ = window.draw(cx);

        handle.close_sheet(window, cx);
        assert!(
            !shell.read(cx).sheet_host().read(cx).is_open(cx),
            "is_open() must immediately become false on close"
        );
        assert!(
            shell.read(cx).sheet_host().read(cx).is_animating(),
            "closing SideSheetHost with motion enabled must retain closing_spec during exit spring"
        );
        let _ = window.draw(cx);
    })
    .unwrap();

    // Switching reduce_motion on snaps any active exit animation cleanly and drops closing_spec.
    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(window, |_, window, cx| {
        window.refresh();
        let _ = window.draw(cx);
        assert!(
            !shell.read(cx).sheet_host().read(cx).is_animating(),
            "reduce_motion must immediately settle and unmount closing SideSheetHost"
        );
    })
    .unwrap();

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
fn app_shell_snackbar_priority_replacement_and_error_protection(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(TestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-snackbar"),
                system_proxy_backend: Some(sysproxy_backend),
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
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });
    let snackbar_host = cx.read(|cx| shell.read(cx).snackbar_host().clone());
    let toast_observer = commands.subscribe_toasts();

    // 1. Rapid info toasts immediately replace the active info toast with pending_len() == 0.
    commands.notify_info("Settings saved 1");
    commands.notify_info("Settings saved 2");
    commands.notify_info("Settings saved 3");
    wait_until(
        cx,
        Duration::from_secs(2),
        "rapid info toasts collapse to latest active snackbar",
        |cx| {
            toast_observer.is_empty()
                && cx.read(|cx| {
                    let host = snackbar_host.read(cx);
                    host.current().map(|(_, s)| s.message().as_ref()) == Some("Settings saved 3")
                        && host.pending_len() == 0
                })
        },
    );

    // 2. An error toast immediately replaces an active info toast and clears pending entries.
    commands.notify_error("Kernel reload failed");
    wait_until(
        cx,
        Duration::from_secs(2),
        "error toast replaces active info toast",
        |cx| {
            toast_observer.is_empty()
                && cx.read(|cx| {
                    let host = snackbar_host.read(cx);
                    host.current().map(|(_, s)| s.message().as_ref())
                        == Some("Kernel reload failed")
                        && host.pending_len() == 0
                })
        },
    );

    // 3. Multiple info toasts arriving while an error toast is active keep the error visible
    //    and coalesce behind it to pending_len() == 1 (the latest info message).
    commands.notify_info("Queued save A");
    commands.notify_info("Queued save B");
    commands.notify_info("Queued save C");
    wait_until(
        cx,
        Duration::from_secs(2),
        "info toasts behind active error coalesce to single pending entry",
        |cx| {
            toast_observer.is_empty()
                && cx.read(|cx| {
                    let host = snackbar_host.read(cx);
                    host.current().map(|(_, s)| s.message().as_ref())
                        == Some("Kernel reload failed")
                        && host.pending_len() == 1
                })
        },
    );

    // A subsequent error toast replaces the active error and clears any pending info entry.
    commands.notify_error("Service unavailable");
    wait_until(
        cx,
        Duration::from_secs(2),
        "new error toast replaces active error and clears pending queue",
        |cx| {
            toast_observer.is_empty()
                && cx.read(|cx| {
                    let host = snackbar_host.read(cx);
                    host.current().map(|(_, s)| s.message().as_ref()) == Some("Service unavailable")
                        && host.pending_len() == 0
                })
        },
    );

    // Re-queue info toasts behind the active error so we can verify the latest survives dismissal.
    commands.notify_info("After error 1");
    commands.notify_info("After error 2");
    wait_until(
        cx,
        Duration::from_secs(2),
        "latest info toast waits behind active error",
        |cx| {
            toast_observer.is_empty()
                && cx.read(|cx| {
                    let host = snackbar_host.read(cx);
                    host.current().map(|(_, s)| s.message().as_ref()) == Some("Service unavailable")
                        && host.pending_len() == 1
                })
        },
    );

    // 4. Dismissing the active error promotes the coalesced latest info toast, and subsequent
    //    info toasts resume immediate replacement with pending_len() == 0.
    cx.update_window(window, |_, window, cx| {
        snackbar_host.update(cx, |host, cx| {
            host.dismiss(window, cx);
        });
    })
    .unwrap();
    cx.read(|cx| {
        let host = snackbar_host.read(cx);
        assert_eq!(
            host.current().map(|(_, s)| s.message().as_ref()),
            Some("After error 2")
        );
        assert_eq!(host.pending_len(), 0);
    });

    commands.notify_info("Resumed immediate 1");
    commands.notify_info("Resumed immediate 2");
    wait_until(
        cx,
        Duration::from_secs(2),
        "info toasts resume immediate replacement after error dismissal",
        |cx| {
            toast_observer.is_empty()
                && cx.read(|cx| {
                    let host = snackbar_host.read(cx);
                    host.current().map(|(_, s)| s.message().as_ref()) == Some("Resumed immediate 2")
                        && host.pending_len() == 0
                })
        },
    );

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
fn confirm_modal_exit_animations_and_command_palette_lifecycle(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(TestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-palette"),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(false);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    // 1. ConfirmDialogHost and ModalDialogHost retain closing_spec while animating out,
    //    and snap immediately once reduce_motion is enabled.
    cx.update_window(window, |_, window, cx| {
        let shell_handle = shell.read(cx).shell_handle().clone();
        shell_handle.open_confirm(
            ConfirmDialogSpec::new("Confirm Exit", "Are you sure?", "Confirm", |_, _| {}),
            window,
            cx,
        );
        assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));
        assert!(shell.read(cx).confirm_host().read(cx).is_animating());
        let _ = window.draw(cx);

        shell_handle.close_confirm(window, cx);
        assert!(!shell.read(cx).confirm_host().read(cx).is_open(cx));
        assert!(
            shell.read(cx).confirm_host().read(cx).is_animating(),
            "closing ConfirmDialogHost with motion enabled must retain closing_spec during exit presence"
        );
        let _ = window.draw(cx);

        let modal_body = cx.new(|_| DummySheetBody);
        shell_handle.open_modal(
            verve_app::ModalDialogSpec::new("Modal Title", modal_body.into()),
            window,
            cx,
        );
        assert!(shell.read(cx).modal_host().read(cx).is_open(cx));
        assert!(shell.read(cx).modal_host().read(cx).is_animating());
        let _ = window.draw(cx);

        shell_handle.close_modal(window, cx);
        assert!(!shell.read(cx).modal_host().read(cx).is_open(cx));
        assert!(
            shell.read(cx).modal_host().read(cx).is_animating(),
            "closing ModalDialogHost with motion enabled must retain closing_spec during exit presence"
        );
        let _ = window.draw(cx);
    })
    .unwrap();

    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(window, |_, window, cx| {
        window.refresh();
        let _ = window.draw(cx);
        assert!(
            !shell.read(cx).confirm_host().read(cx).is_animating(),
            "reduce_motion must immediately settle closing ConfirmDialogHost"
        );
        assert!(
            !shell.read(cx).modal_host().read(cx).is_animating(),
            "reduce_motion must immediately settle closing ModalDialogHost"
        );
    })
    .unwrap();

    // 2. CommandPalette opens on Ctrl+K, executes real navigation & mode commands, and dismisses
    //    cleanly on Escape restoring focus to the shell.
    let mut vcx = gpui::VisualTestContext::from_window(window, cx);
    vcx.update(|window, cx| {
        let focus = shell.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        let _ = window.draw(cx);
    });

    vcx.simulate_keystrokes("ctrl-k");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
        let palette = shell.read(cx).command_palette().clone();
        assert!(
            palette.read(cx).is_open(cx),
            "Ctrl+K must open the CommandPalette"
        );
        assert!(
            palette.read(cx).input_focus(cx).is_focused(window),
            "CommandPalette search input must receive focus when opened"
        );
    });

    // Escape closes the palette and restores focus back to AppShell.
    vcx.simulate_keystrokes("escape");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
        let palette = shell.read(cx).command_palette().clone();
        assert!(
            !palette.read(cx).is_open(cx),
            "Escape must dismiss the CommandPalette"
        );
        assert!(
            shell.read(cx).focus_handle().is_focused(window),
            "Escape dismissal must restore focus to AppShell"
        );
    });

    // Reopen with Ctrl+K, filter to Proxies, and press Enter to navigate.
    vcx.simulate_keystrokes("ctrl-k");
    vcx.update(|window, cx| {
        let palette = shell.read(cx).command_palette().clone();
        palette.update(cx, |p, cx| p.set_query("Proxies", window, cx));
        let _ = window.draw(cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
        assert_eq!(
            shell.read(cx).active_route(),
            RouteId::Proxies,
            "Executing Go to Proxies in CommandPalette must navigate to Proxies"
        );
        assert!(
            !shell.read(cx).command_palette().read(cx).is_open(cx),
            "Selecting a command must auto-close the CommandPalette"
        );
    });

    // Search by a Chinese field name in the English UI and type directly into the target.
    vcx.simulate_keystrokes("ctrl-k");
    vcx.update(|window, cx| {
        let palette = shell.read(cx).command_palette().clone();
        palette.update(cx, |p, cx| {
            p.set_query("unknown-setting-xyz123", window, cx)
        });
        let _ = window.draw(cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.update(|window, cx| {
        let palette = shell.read(cx).command_palette().clone();
        assert!(palette.read(cx).is_open(cx));
        palette.update(cx, |p, cx| p.set_query("排除网卡", window, cx));
        let _ = window.draw(cx);
    });
    vcx.simulate_keystrokes("enter");
    let settings = vcx.update(|window, cx| {
        let _ = window.draw(cx);
        shell
            .read(cx)
            .active_settings_view()
            .expect("settings route")
    });
    vcx.simulate_input("Ethernet");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
        assert!(settings.read(cx).has_active_dirty_changes());
        let focus = shell.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
    });

    // Jump across categories by alias, preserving the mounted form and its network draft.
    vcx.simulate_keystrokes("ctrl-k");
    vcx.update(|window, cx| {
        let palette = shell.read(cx).command_palette().clone();
        palette.update(cx, |p, cx| p.set_query("api", window, cx));
        let _ = window.draw(cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
        assert!(settings.read(cx).is_external_controller_expanded());
        assert!(!settings.read(cx).has_active_dirty_changes());
        shell.update(cx, |shell, cx| {
            shell.navigate_to_settings_category(
                verve_app::features::settings::SettingsCategory::Network,
                window,
                cx,
            )
        });
        assert!(settings.read(cx).has_active_dirty_changes());
        let focus = shell.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        let _ = window.draw(cx);
    });

    // Execute a real verve-core command (Switch to Direct Mode) via CommandPalette.
    vcx.simulate_keystrokes("ctrl-k");
    vcx.update(|window, cx| {
        let palette = shell.read(cx).command_palette().clone();
        palette.update(cx, |p, cx| p.set_query("Direct Mode", window, cx));
        let _ = window.draw(cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });

    wait_until(
        cx,
        Duration::from_secs(2),
        "CommandPalette mode:direct updates runtime proxy_mode",
        |cx| {
            cx.read(|cx| {
                store.read(cx).runtime().proxy_mode == verve_core::kernel::ProxyMode::Direct
            })
        },
    );

    for (query, local) in [("Import subscription", false), ("New / Import Local", true)] {
        vcx.update(|window, cx| {
            let focus = shell.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("ctrl-k");
        vcx.update(|window, cx| {
            let palette = shell.read(cx).command_palette().clone();
            assert!(palette.read(cx).is_open(cx), "open palette for {query}");
            palette.update(cx, |p, cx| p.set_query(query, window, cx));
            let _ = window.draw(cx);
        });
        vcx.simulate_keystrokes("enter");
        if !local {
            let discard = vcx.update(|window, cx| {
                let _ = window.draw(cx);
                assert_eq!(shell.read(cx).active_route(), RouteId::Settings);
                assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));
                gpui_base::test_support::find(window, &[], &gpui::ElementId::from("confirm"))
                    .expect("discard settings confirmation")
                    .bounds()
                    .center()
            });
            vcx.simulate_click(discard, gpui::Modifiers::default());
            vcx.run_until_parked();
        }
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            assert_eq!(shell.read(cx).active_route(), RouteId::Profiles, "{query}");
            assert_eq!(
                shell.read(cx).sheet_host().read(cx).is_open(cx),
                local,
                "{query}"
            );
        });
        if !local {
            vcx.simulate_keystrokes("escape");
            vcx.update(|_, cx| assert_eq!(shell.read(cx).active_route(), RouteId::Overview));
        }
    }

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
fn app_shell_follows_system_appearance_only_in_system_mode(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(TestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-system-theme"),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let custom_seed = 0xFF9C_413D;
    rt.block_on(async {
        handle.bus().set_theme_mode("system").await.unwrap();
        handle
            .bus()
            .set_theme_seed_color(Some(custom_seed))
            .await
            .unwrap();
        handle.bus().set_ui_density("compact").await.unwrap();
    });

    cx.update(|cx| {
        let light = verve_ui_kit::build_material_theme_with_density(
            AppearanceMode::System,
            Some(custom_seed),
            false,
            verve_ui_kit::UiDensity::Compact,
        );
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    let initial_light_surface = cx.read(|cx| theme_tokens(cx).surface);
    let expected_dark_primary =
        verve_ui_kit::ThemeTokens::from_theme(&verve_ui_kit::build_material_theme_with_density(
            AppearanceMode::Dark,
            Some(custom_seed),
            true,
            verve_ui_kit::UiDensity::Compact,
        ))
        .primary;

    // 1. In "system" mode, OS switching to Dark immediately switches theme while preserving seed & density.
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| {
            s.sync_system_appearance(gpui::WindowAppearance::Dark, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dark_tokens = cx.read(theme_tokens);
    assert!(
        dark_tokens.is_dark,
        "system mode must switch to Dark when OS appearance turns Dark"
    );
    assert_ne!(dark_tokens.surface, initial_light_surface);
    assert_eq!(
        dark_tokens.primary, expected_dark_primary,
        "system theme sync must preserve configured seed color"
    );
    assert_eq!(
        verve_ui_kit::UiDensity::from_material_density(
            cx.read(|cx| gpui_material::material_theme(cx).layout.density)
        ),
        verve_ui_kit::UiDensity::Compact,
        "system theme sync must preserve machine-local UI density"
    );

    // 2. Switching OS back to Light returns the theme to Light.
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| {
            s.sync_system_appearance(gpui::WindowAppearance::Light, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| theme_tokens(cx).is_dark),
        "system mode must return to Light when OS appearance turns Light"
    );

    // 3. Explicit "light" mode ignores OS Dark transitions.
    commands.set_theme_mode("light");
    wait_until(
        cx,
        Duration::from_secs(2),
        "theme_mode persisted as light",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.theme_mode == "light"),
    );

    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| {
            s.sync_system_appearance(gpui::WindowAppearance::Dark, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| theme_tokens(cx).is_dark),
        "explicit Light mode must ignore OS Dark appearance changes"
    );

    // 4. Explicit "dark" mode ignores OS Light transitions.
    commands.set_theme_mode("dark");
    wait_until(
        cx,
        Duration::from_secs(2),
        "theme_mode persisted as dark",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.theme_mode == "dark"),
    );
    assert!(cx.read(|cx| theme_tokens(cx).is_dark));

    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| {
            s.sync_system_appearance(gpui::WindowAppearance::Light, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        cx.read(|cx| theme_tokens(cx).is_dark),
        "explicit Dark mode must ignore OS Light appearance changes"
    );

    // 5. Returning to "system" mode resumes reacting to OS appearance changes.
    commands.set_theme_mode("system");
    wait_until(
        cx,
        Duration::from_secs(2),
        "theme_mode restored to system",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.theme_mode == "system"),
    );
    assert!(!cx.read(|cx| theme_tokens(cx).is_dark));

    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| {
            s.sync_system_appearance(gpui::WindowAppearance::VibrantDark, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        cx.read(|cx| theme_tokens(cx).is_dark),
        "returning to system mode must resume following OS appearance changes"
    );

    cx.update_window(window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}
