//! Headless `#[gpui::test]` integration suite for the 3 UX safety guards:
//! 1. Global mode on `DIRECT` warning banner in Overview and Proxies.
//! 2. Previous-revision / reload-refusal warning banner in Overview and TitleBar health tooltip.
//! 3. Unsaved-changes close guard via `ConfirmDialogHost` for `OverrideWorkbenchSheet` and
//!    `DnsYamlEditorSheet`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AppContext, Entity, TestAppContext, WeakEntity, px};
use gpui_material::MaterialRoot;
use verve_app::bridge::proxy_groups::is_global_mode_on_direct;
use verve_app::features::profiles::{OverrideWorkbenchSheet, OverrideWorkbenchTab};
use verve_app::features::settings::DnsYamlEditorSheet;
use verve_app::shell::window::resolve_health_tooltip;
use verve_app::{
    AppShell, CommandDispatcher, RouteId, SideSheetSpec, TelemetrySource, UiStore,
    default_main_window_options,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyMode, ProxyNode,
    ProxyTopology, RuleSnapshot, TelemetryKind, TelemetryStream,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{AppCoordinator, CoordinatorConfig, RuntimeSlice};
use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

static LOCALE_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct SafetyGuardTestKernel;

impl ProxyKernel for SafetyGuardTestKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        Ok(Some("mihomo v1.19.0".into()))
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
        assert!(Instant::now() < deadline, "timed out waiting for: {label}");
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[test]
fn global_direct_detector_and_health_tooltip_helpers() {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap();
    verve_app::i18n::apply_locale("en-US");

    let global_direct = vec![ProxyGroup {
        name: "GLOBAL".into(),
        kind: ProxyGroupKind::Select,
        now: Some("direct".into()),
        fixed: None,
        all: vec!["DIRECT".into(), "hk-01".into()],
        hidden: false,
        test_url: None,
    }];
    assert!(is_global_mode_on_direct(ProxyMode::Global, &global_direct));
    assert!(!is_global_mode_on_direct(ProxyMode::Rule, &global_direct));
    assert!(!is_global_mode_on_direct(ProxyMode::Direct, &global_direct));

    let global_proxy = vec![ProxyGroup {
        name: "GLOBAL".into(),
        kind: ProxyGroupKind::Select,
        now: Some("hk-01".into()),
        fixed: None,
        all: vec!["DIRECT".into(), "hk-01".into()],
        hidden: false,
        test_url: None,
    }];
    assert!(!is_global_mode_on_direct(ProxyMode::Global, &global_proxy));

    let mut runtime = RuntimeSlice {
        kernel_running: true,
        kernel_version: Some("mihomo v1.19.0".into()),
        ..RuntimeSlice::default()
    };
    assert_eq!(
        resolve_health_tooltip(&runtime).as_deref(),
        Some("mihomo v1.19.0")
    );

    runtime.running_previous_revision = Some("invalid DNS nameserver".into());
    let tip = resolve_health_tooltip(&runtime).expect("tooltip with previous revision");
    assert!(
        tip.contains("previous valid configuration") && tip.contains("invalid DNS nameserver"),
        "unexpected tooltip: {tip}"
    );
}

#[gpui::test]
fn global_direct_and_previous_revision_banners_render_in_overview_and_proxies(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap();
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(SafetyGuardTestKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-safety-banners"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let snapshots = Arc::clone(handle.snapshots());
    snapshots.publish_runtime(|runtime| {
        runtime.kernel_running = true;
        runtime.kernel_pid = Some(1234);
        runtime.proxy_mode = ProxyMode::Global;
        runtime.running_previous_revision = Some("bad rule syntax".into());
    });
    snapshots.publish_proxies(|proxies| {
        proxies.nodes.insert(
            "hk-01".into(),
            ProxyNode {
                name: "hk-01".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(32),
                alive: true,
            },
        );
        proxies.groups = vec![ProxyGroup {
            name: "GLOBAL".into(),
            kind: ProxyGroupKind::Select,
            now: Some("DIRECT".into()),
            fixed: None,
            all: vec!["DIRECT".into(), "hk-01".into()],
            hidden: false,
            test_url: None,
        }];
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| {
            UiStore::new(
                Arc::clone(&snapshots),
                telemetry_source,
                rt.handle().clone(),
                cx,
            )
        })
    });

    let shell_ref: Rc<RefCell<Option<WeakEntity<AppShell>>>> = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&shell_ref);
    let window = cx
        .update(|cx| {
            let opts = default_main_window_options(cx);
            let store_c = store.clone();
            let cmds_c = commands.clone();
            MaterialRoot::open_window(opts, cx, move |window, cx| {
                let shell = cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx));
                *capture.borrow_mut() = Some(shell.downgrade());
                shell
            })
        })
        .expect("open AppShell window");
    let shell = shell_ref
        .borrow()
        .as_ref()
        .and_then(WeakEntity::upgrade)
        .expect("shell");

    // Overview renders both Global-on-DIRECT and Previous-Revision banners in en-US and zh-CN.
    cx.update_window(window.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("draw Overview with safety banners (en-US)");

    verve_app::i18n::apply_locale("zh-CN");
    cx.update_window(window.into(), |_, window, cx| {
        shell.update(cx, |_, cx| cx.notify());
        let _ = window.draw(cx);
    })
    .expect("draw Overview with safety banners (zh-CN)");

    // Navigate to Proxies and render Global-on-DIRECT banner there as well.
    cx.update_window(window.into(), |_, window, cx| {
        shell.update(cx, |s, cx| s.navigate(RouteId::Proxies, window, cx));
        let _ = window.draw(cx);
    })
    .expect("draw Proxies with Global-on-DIRECT banner");

    // Switching to Rule mode and clearing running_previous_revision clears both guards cleanly.
    snapshots.publish_runtime(|runtime| {
        runtime.proxy_mode = ProxyMode::Rule;
        runtime.running_previous_revision = None;
    });
    cx.update_window(window.into(), |_, window, cx| {
        shell.update(cx, |s, cx| s.navigate(RouteId::Overview, window, cx));
        let _ = window.draw(cx);
    })
    .expect("draw Overview after clearing guards");

    drop(shell);
    drop(store);
    let _ = cx.update_window(window.into(), |_, window, _| {
        window.remove_window();
    });
    cx.run_until_parked();
    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn unsaved_changes_close_guard_intercepts_dirty_override_and_dns_sheets(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap();
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(SafetyGuardTestKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-dirty-close"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let profile = rt.block_on(async {
        let entry = handle
            .bus()
            .import_local_profile(
                "local-test",
                "Local",
                "mixed-port: 7897\nproxies: []\nrules:\n  - MATCH,DIRECT\n",
                None,
            )
            .await
            .expect("import local profile");
        handle.bus().activate_profile(&entry.id).await.unwrap();
        entry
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
        cx.new(|cx| {
            UiStore::new(
                Arc::clone(&snapshots),
                telemetry_source,
                rt.handle().clone(),
                cx,
            )
        })
    });

    let shell_ref: Rc<RefCell<Option<WeakEntity<AppShell>>>> = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&shell_ref);
    let window = cx
        .update(|cx| {
            let opts = default_main_window_options(cx);
            let store_c = store.clone();
            let cmds_c = commands.clone();
            MaterialRoot::open_window(opts, cx, move |window, cx| {
                let shell = cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx));
                *capture.borrow_mut() = Some(shell.downgrade());
                shell
            })
        })
        .expect("open AppShell window");
    let shell = shell_ref
        .borrow()
        .as_ref()
        .and_then(WeakEntity::upgrade)
        .expect("shell");

    // 1. DnsYamlEditorSheet: clean closes immediately; dirty intercepts with ConfirmDialogHost.
    let dns_sheet = cx
        .update_window(window.into(), |_, window, cx| {
            let shell_handle = shell.read(cx).shell_handle().clone();
            let sheet =
                cx.new(|cx| DnsYamlEditorSheet::new(store.clone(), commands.clone(), window, cx));
            let weak = sheet.downgrade();
            let guard_shell = shell_handle.clone();
            shell_handle.open_sheet(
                SideSheetSpec::new("DNS YAML", sheet.clone().into())
                    .width(px(680.0))
                    .before_close(move |window, cx| {
                        if !weak.read_with(cx, |s, cx| s.is_dirty(cx)).unwrap_or(false) {
                            return true;
                        }
                        guard_shell.confirm_discard_unsaved_sheet(window, cx);
                        false
                    }),
                window,
                cx,
            );
            assert!(!sheet.read(cx).is_dirty(cx));
            assert!(shell_handle.request_close_sheet(window, cx));
            assert!(!shell.read(cx).sheet_host().read(cx).is_open(cx));
            assert!(!shell.read(cx).confirm_host().read(cx).is_open(cx));

            // Re-open, dirty the buffer, then attempt guarded close -> must intercept.
            let sheet =
                cx.new(|cx| DnsYamlEditorSheet::new(store.clone(), commands.clone(), window, cx));
            let weak = sheet.downgrade();
            let guard_shell = shell_handle.clone();
            shell_handle.open_sheet(
                SideSheetSpec::new("DNS YAML", sheet.clone().into())
                    .width(px(680.0))
                    .before_close(move |window, cx| {
                        if !weak.read_with(cx, |s, cx| s.is_dirty(cx)).unwrap_or(false) {
                            return true;
                        }
                        guard_shell.confirm_discard_unsaved_sheet(window, cx);
                        false
                    }),
                window,
                cx,
            );
            sheet.update(cx, |s, cx| {
                s.set_content("enable: true\nenhanced-mode: fake-ip\n".into(), window, cx);
            });
            assert!(sheet.read(cx).is_dirty(cx));
            assert!(!shell_handle.request_close_sheet(window, cx));
            assert!(shell.read(cx).sheet_host().read(cx).is_open(cx));
            assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));

            // Dismissing via confirm action (close_sheet) closes the sheet cleanly.
            shell_handle.close_confirm(window, cx);
            shell_handle.close_sheet(window, cx);
            assert!(!shell.read(cx).sheet_host().read(cx).is_open(cx));
            sheet
        })
        .expect("DNS YAML dirty close guard");
    drop(dns_sheet);

    // 2. OverrideWorkbenchSheet: dirty intercepts close; saving clears dirty so close succeeds.
    let override_sheet = cx
        .update_window(window.into(), |_, window, cx| {
            let shell_handle = shell.read(cx).shell_handle().clone();
            let sheet = cx.new(|cx| {
                OverrideWorkbenchSheet::for_profile(
                    profile.id.clone(),
                    profile.name.clone(),
                    OverrideWorkbenchTab::Merge,
                    store.clone(),
                    commands.clone(),
                    window,
                    cx,
                )
            });
            let weak = sheet.downgrade();
            let guard_shell = shell_handle.clone();
            shell_handle.open_sheet(
                SideSheetSpec::new("Overrides", sheet.clone().into())
                    .width(px(720.0))
                    .before_close(move |window, cx| {
                        if !weak.read_with(cx, |s, cx| s.is_dirty(cx)).unwrap_or(false) {
                            return true;
                        }
                        guard_shell.confirm_discard_unsaved_sheet(window, cx);
                        false
                    }),
                window,
                cx,
            );
            sheet
        })
        .expect("open OverrideWorkbenchSheet");

    wait_until(
        cx,
        Duration::from_secs(3),
        "override sheet finishes loading",
        |cx| !cx.read_entity(&override_sheet, |s, _| s.is_loading()),
    );

    cx.update_window(window.into(), |_, window, cx| {
        let shell_handle = shell.read(cx).shell_handle().clone();
        assert!(!override_sheet.read(cx).is_dirty(cx));

        override_sheet.update(cx, |s, cx| {
            s.set_editor_text(
                "prepend-rules:\n  - DOMAIN-SUFFIX,example.com,DIRECT\n",
                window,
                cx,
            );
        });
        assert!(override_sheet.read(cx).is_dirty(cx));

        // Guarded close must be intercepted and open ConfirmDialogHost.
        assert!(!shell_handle.request_close_sheet(window, cx));
        assert!(shell.read(cx).sheet_host().read(cx).is_open(cx));
        assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));

        // Cancel confirmation, then Save & Apply.
        shell_handle.close_confirm(window, cx);
        override_sheet.update(cx, |s, cx| s.save_and_apply(window, cx));
    })
    .expect("dirty override close guard + save");

    wait_until(cx, Duration::from_secs(3), "override save finishes", |cx| {
        !cx.read_entity(&override_sheet, |s, _| s.is_busy())
    });

    cx.update_window(window.into(), |_, window, cx| {
        let shell_handle = shell.read(cx).shell_handle().clone();
        assert!(!override_sheet.read(cx).is_dirty(cx));
        assert!(shell_handle.request_close_sheet(window, cx));
        assert!(!shell.read(cx).sheet_host().read(cx).is_open(cx));
        assert!(!shell.read(cx).confirm_host().read(cx).is_open(cx));
    })
    .expect("clean override closes immediately after save");

    drop(override_sheet);
    drop(shell);
    drop(store);
    let _ = cx.update_window(window.into(), |_, window, _| {
        window.remove_window();
    });
    cx.run_until_parked();
    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}
