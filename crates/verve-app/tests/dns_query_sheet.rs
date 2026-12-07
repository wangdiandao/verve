//! Headless `#[gpui::test]` integration suite for [`DnsQuerySheet`]:
//! DNS query form validation, RR type selection, structured answer rendering, in-flight busy
//! guard, FakeIP / DNS cache flush with snackbar feedback, and opening from `Settings -> Kernel`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Bounds, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext, Window,
    WindowBounds, WindowOptions, div, px, size,
};
use gpui_material::MaterialRoot;
use tokio::sync::Notify;
use verve_app::features::settings::{DnsQuerySheet, SettingsCategory, SettingsView};
use verve_app::{
    AppShell, CommandDispatcher, ConfirmDialogHost, ModalDialogHost, ShellHandle, SideSheetHost,
    TelemetrySource, UiStore,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, DnsAnswer, DnsQueryResult,
    KernelCapabilities, KernelError, KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology,
    RuleSnapshot, TelemetryKind, TelemetryStream,
};
use verve_core::{AppCoordinator, CoordinatorConfig};
use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

#[derive(Default)]
struct DnsTestKernelState {
    queries: Mutex<Vec<(String, String)>>,
    fakeip_flushes: AtomicUsize,
    dns_flushes: AtomicUsize,
    fail_flushes: AtomicBool,
    gate: Mutex<Option<Arc<Notify>>>,
}

#[derive(Clone, Default)]
struct DnsTestKernel {
    state: Arc<DnsTestKernelState>,
}

impl ProxyKernel for DnsTestKernel {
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
        Ok(25)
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

    async fn query_dns(
        &self,
        name: &str,
        record_type: &str,
    ) -> Result<DnsQueryResult, KernelError> {
        let gate = self.state.gate.lock().unwrap().clone();
        if let Some(notify) = gate {
            notify.notified().await;
        }
        self.state
            .queries
            .lock()
            .unwrap()
            .push((name.to_owned(), record_type.to_owned()));
        Ok(DnsQueryResult {
            status: 0,
            answers: vec![DnsAnswer {
                name: format!("{name}."),
                record_type: if record_type == "AAAA" { 28 } else { 1 },
                ttl: 300,
                data: if record_type == "AAAA" {
                    "2606:2800:220:1:248:1893:25c8:1946".into()
                } else {
                    "93.184.216.34".into()
                },
            }],
            comment: Some("mock-doh".into()),
        })
    }

    async fn flush_fakeip_cache(&self) -> Result<(), KernelError> {
        self.state.fakeip_flushes.fetch_add(1, Ordering::SeqCst);
        if self.state.fail_flushes.load(Ordering::SeqCst) {
            return Err(KernelError::Protocol("fakeip flush failed".into()));
        }
        Ok(())
    }

    async fn flush_dns_cache(&self) -> Result<(), KernelError> {
        self.state.dns_flushes.fetch_add(1, Ordering::SeqCst);
        if self.state.fail_flushes.load(Ordering::SeqCst) {
            return Err(KernelError::Protocol("dns flush failed".into()));
        }
        Ok(())
    }
}

struct SettingsSheetHost {
    settings: Entity<SettingsView>,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
    modal_host: Entity<ModalDialogHost>,
}

impl Render for SettingsSheetHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .relative()
            .child(self.settings.clone())
            .child(self.sheet_host.clone())
            .child(self.confirm_host.clone())
            .child(self.modal_host.clone())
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
            "timed out waiting for async DNS sheet condition: {label}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn window_options(cx: &gpui::App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(960.0), px(720.0)),
            cx,
        ))),
        ..Default::default()
    }
}

#[gpui::test]
fn dns_query_sheet_resolves_records_guards_in_flight_and_flushes_caches(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let kernel = Arc::new(DnsTestKernel::default());
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("dns-sheet-test"),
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

    // 1. Verify Settings -> Kernel can open the DNS Query side sheet cleanly.
    let settings_cap: Rc<RefCell<Option<Entity<SettingsView>>>> = Rc::new(RefCell::new(None));
    let sheet_host_cap: Rc<RefCell<Option<Entity<SideSheetHost>>>> = Rc::new(RefCell::new(None));
    let settings_cap_c = Rc::clone(&settings_cap);
    let sheet_host_cap_c = Rc::clone(&sheet_host_cap);
    let store_c = store.clone();
    let cmds_c = commands.clone();

    let settings_window = cx
        .update(|cx| {
            let opts = window_options(cx);
            MaterialRoot::open_window(opts, cx, move |window, cx| {
                let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
                let shell_handle: ShellHandle = shell.read(cx).shell_handle().clone();
                let sheet_host = shell.read(cx).sheet_host().clone();
                let confirm_host = shell.read(cx).confirm_host().clone();
                let modal_host = shell.read(cx).modal_host().clone();
                let settings = cx.new(|cx| {
                    SettingsView::with_category(
                        store_c.clone(),
                        cmds_c.clone(),
                        shell_handle,
                        SettingsCategory::Kernel,
                        cx,
                    )
                });
                *settings_cap_c.borrow_mut() = Some(settings.clone());
                *sheet_host_cap_c.borrow_mut() = Some(sheet_host.clone());
                cx.new(|_| SettingsSheetHost {
                    settings,
                    sheet_host,
                    confirm_host,
                    modal_host,
                })
            })
        })
        .expect("open settings window");

    let settings = settings_cap.borrow().clone().expect("settings view");
    let sheet_host = sheet_host_cap.borrow().clone().expect("sheet host");
    cx.update_window(settings_window.into(), |_, window, cx| {
        settings.update(cx, |this, cx| {
            this.open_dns_query_sheet(window, cx);
        });
    })
    .expect("open dns query sheet");
    cx.run_until_parked();
    assert!(
        cx.update(|cx| sheet_host.read(cx).is_open(cx)),
        "opening DNS query sheet from Settings -> Kernel must open the side sheet host"
    );

    // 2. Mount DnsQuerySheet directly to drive domain validation, busy guard, query, and cache flushes.
    let sheet_cap: Rc<RefCell<Option<Entity<DnsQuerySheet>>>> = Rc::new(RefCell::new(None));
    let sheet_cap_c = Rc::clone(&sheet_cap);
    let cmds_c = commands.clone();
    let sheet_window = cx
        .update(|cx| {
            let opts = window_options(cx);
            MaterialRoot::open_window(opts, cx, move |window, cx| {
                let sheet = cx.new(|cx| DnsQuerySheet::new(cmds_c.clone(), window, cx));
                *sheet_cap_c.borrow_mut() = Some(sheet.clone());
                sheet
            })
        })
        .expect("open dns sheet window");
    let sheet = sheet_cap.borrow().clone().expect("dns query sheet");

    // Empty domain sets inline validation error without hitting kernel.
    cx.update_window(sheet_window.into(), |_, window, cx| {
        sheet.update(cx, |this, cx| {
            this.query_now(window, cx);
        });
    })
    .expect("submit blank domain");
    assert!(cx.update(|cx| sheet.read(cx).error_message().is_some()));
    assert!(kernel.state.queries.lock().unwrap().is_empty());

    // Set domain + AAAA record type and gate completion to verify in-flight busy guard.
    let gate = Arc::new(Notify::new());
    *kernel.state.gate.lock().unwrap() = Some(Arc::clone(&gate));
    cx.update_window(sheet_window.into(), |_, window, cx| {
        sheet.update(cx, |this, cx| {
            this.set_domain("example.com", window, cx);
            this.set_record_type("AAAA", cx);
            this.query_now(window, cx);
            // Second concurrent invocation must be ignored while in flight.
            this.query_now(window, cx);
        });
    })
    .expect("trigger gated query");
    assert!(cx.update(|cx| sheet.read(cx).is_querying()));

    gate.notify_waiters();
    *kernel.state.gate.lock().unwrap() = None;

    wait_until(cx, Duration::from_secs(3), "DNS query completes", |cx| {
        cx.update(|cx| !sheet.read(cx).is_querying() && sheet.read(cx).result().is_some())
    });

    cx.update(|cx| {
        let view = sheet.read(cx);
        let result = view.result().expect("DNS result populated");
        assert_eq!(result.status, 0);
        assert_eq!(result.answers.len(), 1);
        assert_eq!(result.answers[0].record_type, 28);
        assert_eq!(result.answers[0].data, "2606:2800:220:1:248:1893:25c8:1946");
        assert_eq!(view.error_message(), None);
    });
    assert_eq!(
        kernel.state.queries.lock().unwrap().clone(),
        vec![("example.com".to_string(), "AAAA".to_string())]
    );

    // Flush FakeIP & DNS caches -> info toasts pushed.
    let toast_rx = commands.subscribe_toasts();
    while toast_rx.try_recv().is_ok() {}
    cx.update_window(sheet_window.into(), |_, window, cx| {
        sheet.update(cx, |this, cx| {
            this.flush_fakeip_cache(window, cx);
            this.flush_dns_cache(window, cx);
        });
    })
    .expect("flush caches");

    wait_until(cx, Duration::from_secs(3), "cache flushes finish", |cx| {
        cx.update(|cx| !sheet.read(cx).is_flushing_fakeip() && !sheet.read(cx).is_flushing_dns())
    });
    assert_eq!(kernel.state.fakeip_flushes.load(Ordering::SeqCst), 1);
    assert_eq!(kernel.state.dns_flushes.load(Ordering::SeqCst), 1);
    let mut toasts = Vec::new();
    while let Ok(toast) = toast_rx.try_recv() {
        toasts.push(toast);
    }
    assert_eq!(toasts.len(), 2);
    assert!(toasts.iter().all(|t| !t.is_error));

    // Error path pushes error toast.
    kernel.state.fail_flushes.store(true, Ordering::SeqCst);
    cx.update_window(sheet_window.into(), |_, window, cx| {
        sheet.update(cx, |this, cx| {
            this.flush_dns_cache(window, cx);
        });
    })
    .expect("flush dns cache failure");
    wait_until(cx, Duration::from_secs(3), "failed flush finishes", |cx| {
        cx.update(|cx| !sheet.read(cx).is_flushing_dns())
    });
    let mut err_toasts = Vec::new();
    while let Ok(toast) = toast_rx.try_recv() {
        err_toasts.push(toast);
    }
    assert_eq!(err_toasts.len(), 1);
    assert!(err_toasts[0].is_error);

    rt.block_on(async {
        handle.shutdown().await.expect("shutdown coordinator");
    });
    cx.run_until_parked();
}
