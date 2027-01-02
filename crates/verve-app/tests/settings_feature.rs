//! Headless `#[gpui::test]` suite for the `0.0.3` Settings feature slice:
//! responsive wide/narrow layouts, bilingual rendering, category switching,
//! inbound/TUN/service commands through `AppCoordinator`, and live Material 3 dynamic seed colors.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Bounds, ElementId, Entity, InputEvent, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Render, Role, ScrollDelta,
    ScrollEvent, SharedString, Styled, TestAppContext, TouchPhase, Window, WindowBounds,
    WindowOptions, div, point, px, size,
};
use verve_app::features::settings::{SettingsCategory, SettingsView, WebDavTestState};
use verve_app::{
    AppQuitHandler, AppShell, AutoUpdatePromptedVersion, CommandDispatcher, ConfirmDialogHost,
    ModalDialogHost, ShellHandle, SideSheetHost, TelemetrySource, UiStore,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::{ConfigManager, TunConfig};
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RemoteKernelStatus, RuleSnapshot,
    ServiceIpcClient, TelemetryKind, TelemetryStream,
};
use verve_core::sync::InMemoryBackupBackend;
use verve_core::sys::{AutoLaunchBackend, InMemoryAutoLaunchBackend, InMemorySystemProxyBackend};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, MihomoBinaryResolution, ServiceControlAction,
    ServiceControlBackend, ServiceStatus, StaticUpdateChecker, UpdateCheckResult,
};
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, SEED_COLOR_PRESETS, build_material_theme, init_ui_kit,
    theme_tokens,
};

static LOCALE_TEST_MUTEX: Mutex<()> = Mutex::new(());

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
        Ok(42)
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

#[derive(Default)]
struct MockServiceControlBackend {
    installs: AtomicUsize,
    uninstalls: AtomicUsize,
}

impl ServiceControlBackend for MockServiceControlBackend {
    fn install_service<'a>(
        &'a self,
        _trusted_dirs: &'a [PathBuf],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn uninstall_service<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        self.uninstalls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

struct MockServiceIpcClient {
    available: AtomicBool,
}

impl MockServiceIpcClient {
    fn new(available: bool) -> Self {
        Self {
            available: AtomicBool::new(available),
        }
    }
}

impl ServiceIpcClient for MockServiceIpcClient {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async { Ok(4242) })
    }

    fn stop_remote<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), KernelError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        let ok = self.available.load(Ordering::SeqCst);
        Box::pin(async move {
            if ok {
                Ok(RemoteKernelStatus {
                    running: true,
                    pid: Some(4242),
                    ctrl_endpoint: None,
                })
            } else {
                Err(KernelError::Protocol("service daemon offline".into()))
            }
        })
    }

    fn read_remote_stderr_tail<'a>(
        &'a self,
        _max_lines: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, KernelError>> + Send + 'a>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct SettingsTestHost {
    settings: Entity<SettingsView>,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
    modal_host: Entity<ModalDialogHost>,
}

impl Render for SettingsTestHost {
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
            "timed out waiting for async settings condition: {label}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn window_options_with_size(width: f32, height: f32, cx: &gpui::App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        ..Default::default()
    }
}

fn click_observed_element(window: &mut Window, id: impl Into<ElementId>, cx: &mut gpui::App) {
    let target_id = id.into();
    let snapshot = gpui_base::test_support::find(window, &[], &target_id).unwrap_or_else(|| {
        let paths = gpui_base::test_support::registered_paths(window);
        panic!("expected observed element `{target_id:?}` in window; registered paths:\n{paths}");
    });
    let position = snapshot.bounds().center();
    window.dispatch_event(
        MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers: Modifiers::none(),
        }
        .to_platform_input(),
        cx,
    );
    window.dispatch_event(
        MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        }
        .to_platform_input(),
        cx,
    );
    window.dispatch_event(
        MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::none(),
            click_count: 1,
        }
        .to_platform_input(),
        cx,
    );
}

#[gpui::test]
fn settings_renders_categories_bilingual_and_responsive_widths(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    // A corrupt settings.toml and a newer-schema local.toml must not block startup; both are
    // surfaced as store-notice banners above every category.
    std::fs::write(dir.path().join("settings.toml"), "mixed_port = = broken").unwrap();
    std::fs::write(dir.path().join("local.toml"), "schema_version = 999\n").unwrap();

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let auto_launch_backend = Arc::new(InMemoryAutoLaunchBackend::default());
    let service_control = Arc::new(MockServiceControlBackend::default());
    let service_ipc = Arc::new(MockServiceIpcClient::new(true));

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-responsive"),
                system_proxy_backend: Some(sysproxy_backend),
                auto_launch_backend: Some(auto_launch_backend),
                service_control_backend: Some(service_control),
                service_ipc_client: Some(service_ipc),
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

    assert_eq!(handle.snapshot().settings.store_notices.len(), 2);

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    // Cover the minimum desktop window as well as the narrower embedded host.
    for (width, height) in [(1080.0_f32, 720.0_f32), (760.0, 520.0), (720.0, 640.0)] {
        use gpui_material::test::TestAppContextExt as _;

        let store_c = store.clone();
        let cmds_c = commands.clone();

        let opts = cx.update(|cx| window_options_with_size(width, height, cx));
        let (window, host) = cx.open_material_window(opts, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
            let handle: ShellHandle = shell.read(cx).shell_handle().clone();
            let sheet_host = shell.read(cx).sheet_host().clone();
            let confirm_host = shell.read(cx).confirm_host().clone();
            let modal_host = shell.read(cx).modal_host().clone();
            let settings =
                cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), handle, cx));
            cx.new(|_| SettingsTestHost {
                settings,
                sheet_host,
                confirm_host,
                modal_host,
            })
        });

        let settings_view = cx.read(|cx| host.read(cx).settings.clone());

        for locale in ["zh-CN", "en-US"] {
            verve_app::i18n::apply_locale(locale);
            for category in SettingsCategory::ALL {
                cx.update_window(window, |_, window, cx| {
                    settings_view.update(cx, |v, cx| v.select_category(category, cx));
                    let _ = window.draw(cx);
                    if width >= 760.0 {
                        let mut right = px(0.0);
                        for tab in SettingsCategory::ALL {
                            let id = ElementId::from((
                                ElementId::from("settings-category-tabs"),
                                SharedString::from(tab.id_str()),
                            ));
                            let button = gpui_base::test_support::find(window, &[], &id)
                                .unwrap_or_else(|| panic!("{locale} {width}: missing {tab:?}"));
                            let bounds = button.bounds();
                            assert!(
                                bounds.size.width > px(0.0) && bounds.left() >= right,
                                "{locale} {width}: overlapping {tab:?} at {bounds:?}"
                            );
                            right = bounds.right();
                        }
                        let search =
                            gpui_base::test_support::find(window, &[], &"settings-search".into())
                                .expect("settings search button");
                        assert!(
                            search.bounds().left() >= right && search.bounds().right() <= px(width),
                            "{locale} {width}: search {:?} must fit beside the categories ending at {right:?}", search.bounds()
                        );
                    }
                    if category == SettingsCategory::General {
                        for scale in [1.25, 1.5, 1.75, 2.0, 1.0] {
                            window.set_scale_factor(scale);
                            let _ = window.draw(cx);
                            for id in ["settings-contrast", "settings-reset-appearance"] {
                                assert!(
                                    gpui_base::test_support::find(
                                        window,
                                        &[],
                                        &ElementId::from(id)
                                    )
                                    .is_some(),
                                    "{locale}: {id} at {scale}"
                                );
                            }
                        }
                    }
                })
                .expect("settings draw must succeed");
                assert_eq!(
                    cx.read(|cx| settings_view.read(cx).active_category()),
                    category
                );
            }
        }

        cx.update_window(window, |_, window, _| {
            window.remove_window();
        })
        .unwrap();
        cx.run_until_parked();
    }

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn settings_dispatches_network_tun_service_and_dynamic_seed_commands(cx: &mut TestAppContext) {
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
    let auto_launch_backend = Arc::new(InMemoryAutoLaunchBackend::default());
    let service_control = Arc::new(MockServiceControlBackend::default());
    let service_ipc = Arc::new(MockServiceIpcClient::new(true));

    // Keep the service install digest independent of the bundled Mihomo binary.
    let kernel = dir.path().join("mock-kernel.bin");
    std::fs::write(&kernel, b"mock kernel").expect("write kernel fixture");

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                kernel_binary_path: Some(kernel),
                control_endpoint: ControlEndpoint::default_for_session("settings-commands"),
                system_proxy_backend: Some(sysproxy_backend),
                auto_launch_backend: Some(
                    Arc::clone(&auto_launch_backend) as Arc<dyn AutoLaunchBackend>
                ),
                service_control_backend: Some(
                    Arc::clone(&service_control) as Arc<dyn ServiceControlBackend>
                ),
                service_ipc_client: Some(Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>),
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

    let store_c = store.clone();
    let cmds_c = commands.clone();

    let opts = cx.update(|cx| window_options_with_size(1040.0, 760.0, cx));
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell_handle = shell.read(cx).shell_handle().clone();
        let sheet_host = shell.read(cx).sheet_host().clone();
        let confirm_host = shell.read(cx).confirm_host().clone();
        let modal_host = shell.read(cx).modal_host().clone();
        let settings =
            cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), shell_handle, cx));
        cx.new(|_| SettingsTestHost {
            settings,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });

    let (settings_view, confirm_host) = cx.read(|cx| {
        let h = host.read(cx);
        (h.settings.clone(), h.confirm_host.clone())
    });

    // Initial render initializes TextFieldState entities.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();

    // 1. Network form: invalid port shows inline error and does not dispatch.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.set_mixed_port_draft("0", window, cx);
            assert!(!v.apply_network_form(window, cx));
            assert!(v.mixed_port_error().is_some());
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    // Valid port + multiline/comma bypass list dispatches and persists.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.set_mixed_port_draft("10808", window, cx);
            v.set_bypass_draft("localhost, 127.0.0.1\n*.internal.local", window, cx);
            assert!(v.apply_network_form(window, cx));
            assert!(v.mixed_port_error().is_none());
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "network settings updated in store",
        |cx| {
            cx.read(|cx| {
                let s = &store.read(cx).settings().syncable;
                s.mixed_port == 10808
                    && s.system_proxy_bypass == vec!["localhost", "127.0.0.1", "*.internal.local"]
            })
        },
    );

    // Reset bypass clears bypass list back to empty system default.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.reset_bypass(window, cx));
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "bypass list reset to empty",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .settings()
                    .syncable
                    .system_proxy_bypass
                    .is_empty()
            })
        },
    );

    // 2. TUN form: invalid MTU (< 1280) sets inline error; valid fields persist; Safe Defaults restores.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.set_tun_mtu_draft("1200", window, cx);
            assert!(!v.apply_tun_form(window, cx));
            assert!(v.tun_mtu_error().is_some());

            v.set_tun_mtu_draft("1500", window, cx);
            v.set_tun_dns_hijack_draft("any:53, tcp://any:53", window, cx);
            v.set_tun_exclude_routes_draft("192.168.0.0/16, 10.0.0.0/8", window, cx);
            v.set_tun_interface_draft("verve-tun0", window, cx);
            assert!(v.apply_tun_form(window, cx));
            assert!(v.tun_mtu_error().is_none());
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "TUN settings updated in store",
        |cx| {
            cx.read(|cx| {
                let settings = store.read(cx).settings();
                settings.syncable.tun.mtu == 1500
                    && settings.syncable.tun.dns_hijack == vec!["any:53", "tcp://any:53"]
                    && settings.syncable.tun.route_exclude_address
                        == vec!["192.168.0.0/16", "10.0.0.0/8"]
                    && settings.local.tun_interface_name.as_deref() == Some("verve-tun0")
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.apply_tun_safe_defaults(window, cx));
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "TUN safe defaults applied",
        |cx| {
            cx.read(|cx| {
                let settings = store.read(cx).settings();
                settings.syncable.tun == TunConfig::safe_defaults()
                    && settings.local.tun_interface_name.is_none()
            })
        },
    );

    // 3. Service actions: CheckStatus live-updates runtime.service_status; Install invokes backend;
    //    Uninstall opens destructive confirmation dialog through ShellHandle.
    commands.set_service_mode(true);
    commands.service_action(ServiceControlAction::CheckStatus);
    wait_until(
        cx,
        Duration::from_secs(2),
        "service status probed available",
        |cx| {
            cx.read(|cx| {
                store.read(cx).settings().local.service_mode_enabled
                    && store.read(cx).runtime().service_status
                        == ServiceStatus::Available {
                            running_pid: Some(4242),
                        }
            })
        },
    );

    commands.service_action(ServiceControlAction::Install);
    wait_until(
        cx,
        Duration::from_secs(2),
        "service install called backend",
        |_| service_control.installs.load(Ordering::SeqCst) == 1,
    );

    service_ipc.available.store(false, Ordering::SeqCst);
    commands.service_action(ServiceControlAction::CheckStatus);
    wait_until(
        cx,
        Duration::from_secs(2),
        "service status transitions to unavailable",
        |cx| {
            cx.read(|cx| {
                matches!(
                    store.read(cx).runtime().service_status,
                    ServiceStatus::Unavailable { reason: Some(_) }
                )
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        settings_view.update(cx, |v, cx| v.request_service_uninstall(window, cx));
        let _ = window.draw(cx);
        assert!(confirm_host.read(cx).is_open(cx));
    })
    .unwrap();

    // 4. General & Appearance: dynamic seed color updates theme_tokens(cx).primary live & persists!
    let initial_primary = cx.read(|cx| theme_tokens(cx).primary);
    let terracotta = SEED_COLOR_PRESETS
        .iter()
        .find(|p| p.id == "terracotta")
        .expect("terracotta preset");

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.select_category(SettingsCategory::General, cx);
            v.apply_seed_color(Some(terracotta.argb), window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    let terracotta_primary = cx.read(|cx| theme_tokens(cx).primary);
    assert_ne!(
        initial_primary, terracotta_primary,
        "switching seed preset must immediately update theme_tokens(cx).primary"
    );

    wait_until(
        cx,
        Duration::from_secs(2),
        "terracotta seed color persisted",
        |cx| {
            cx.read(|cx| {
                store.read(cx).settings().syncable.theme_seed_color == Some(terracotta.argb)
            })
        },
    );

    // Select custom ARGB seed via native ColorPickerState -> updates theme live & persists; Reset Default restores.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.select_seed_color_in_picker(0xFF4F_5B92, window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    let indigo_primary = cx.read(|cx| theme_tokens(cx).primary);
    assert_ne!(terracotta_primary, indigo_primary);

    wait_until(
        cx,
        Duration::from_secs(2),
        "custom seed color selected via ColorPicker persisted",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.theme_seed_color == Some(0xFF4F_5B92)),
    );

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.apply_seed_color(None, window, cx);
            v.apply_theme_mode(AppearanceMode::Dark, window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    assert!(cx.read(|cx| theme_tokens(cx).is_dark));
    commands.set_auto_launch(true);

    wait_until(
        cx,
        Duration::from_secs(2),
        "seed reset, dark mode, and auto launch persisted",
        |cx| {
            cx.read(|cx| {
                let s = store.read(cx).settings();
                s.syncable.theme_seed_color.is_none()
                    && s.syncable.theme_mode == "dark"
                    && s.local.auto_launch
            }) && auto_launch_backend.is_enabled().unwrap_or(false)
        },
    );

    // Clean shutdown and verify on-disk persistence in settings.toml & local.toml.
    cx.update_window(window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });

    let reloaded_mgr = ConfigManager::open(dir.path()).unwrap();
    let reloaded_syncable = reloaded_mgr.load_syncable().unwrap();
    let reloaded_local = reloaded_mgr.load_local().unwrap();
    assert_eq!(reloaded_syncable.mixed_port, 10808);
    assert!(reloaded_syncable.system_proxy_bypass.is_empty());
    assert_eq!(reloaded_syncable.tun, TunConfig::safe_defaults());
    assert_eq!(reloaded_syncable.theme_mode, "dark");
    assert_eq!(reloaded_syncable.theme_seed_color, None);
    assert!(reloaded_local.service_mode_enabled);
    assert!(reloaded_local.auto_launch);
    assert_eq!(reloaded_local.tun_interface_name, None);
}

#[gpui::test]
fn settings_exposes_accessible_category_nav_and_seed_swatches(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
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
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-a11y"),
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

    let store_c = store.clone();
    let cmds_c = commands.clone();

    let opts = cx.update(|cx| window_options_with_size(1080.0, 720.0, cx));
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell_handle = shell.read(cx).shell_handle().clone();
        let sheet_host = shell.read(cx).sheet_host().clone();
        let confirm_host = shell.read(cx).confirm_host().clone();
        let modal_host = shell.read(cx).modal_host().clone();
        let settings =
            cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), shell_handle, cx));
        cx.new(|_| SettingsTestHost {
            settings,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });

    let settings_view = cx.read(|cx| host.read(cx).settings.clone());

    let tabs_group_id = ElementId::from("settings-category-tabs");
    let tab_id_for =
        |slug: &'static str| ElementId::from((tabs_group_id.clone(), SharedString::from(slug)));
    let network_tab_id = tab_id_for("network");
    let general_tab_id = tab_id_for("general");

    // 1. Centered connected ModeButtonGroup exposes Role::Group + accessible radio/toggle buttons with localized names and checked state.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        let group = gpui_base::test_support::find(window, &[], &tabs_group_id)
            .expect("settings-category-tabs group must be observable");
        assert_eq!(group.role(), Some(Role::Group));
        assert_eq!(group.label(), Some("设置分类"));

        let network_tab = gpui_base::test_support::find(window, &[], &network_tab_id)
            .expect("network category tab must be observable");
        assert_eq!(network_tab.label(), Some("网络与接管"));
        assert_eq!(network_tab.checked(), Some(true));

        let general_tab = gpui_base::test_support::find(window, &[], &general_tab_id)
            .expect("general category tab must be observable");
        assert_eq!(general_tab.label(), Some("常规与外观"));
        assert_eq!(general_tab.checked(), Some(false));

        // Clicking the accessible General tab switches the active category.
        click_observed_element(window, general_tab_id.clone(), cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    assert_eq!(
        cx.read(|cx| settings_view.read(cx).active_category()),
        SettingsCategory::General
    );

    // 2. General category exposes native ColorPicker with Role::Group + Role::RadioGroup presets
    //    built from SEED_COLOR_PRESETS (7 localized swatches + sliders + hex input).
    let picker_id = ElementId::from("settings-seed-color-picker");
    let presets_id = ElementId::from((picker_id.clone(), "presets"));
    let initial_primary = cx.read(|cx| theme_tokens(cx).primary);
    let ocean = SEED_COLOR_PRESETS
        .iter()
        .find(|p| p.id == "ocean")
        .expect("ocean preset");

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);

        let general_tab = gpui_base::test_support::find(window, &[], &general_tab_id)
            .expect("general category tab must remain observable");
        assert_eq!(general_tab.checked(), Some(true));

        let picker = gpui_base::test_support::find(window, &[], &picker_id)
            .expect("settings-seed-color-picker must be observable");
        assert_eq!(picker.role(), Some(Role::Group));
        assert_eq!(picker.label(), Some("动态主题色"));

        let presets_group = gpui_base::test_support::find(window, &[], &presets_id)
            .expect("ColorPicker presets group must be observable");
        assert_eq!(presets_group.role(), Some(Role::RadioGroup));

        for index in 0..SEED_COLOR_PRESETS.len() {
            let swatch_id = ElementId::from((picker_id.clone(), format!("swatch-{index}")));
            assert!(
                gpui_base::test_support::find(window, &[], &swatch_id).is_some(),
                "ColorPicker swatch `{index}` must be observable"
            );
        }

        // Click the Ocean preset swatch inside native ColorPicker and verify live update.
        let ocean_swatch_id = ElementId::from((picker_id.clone(), "swatch-3".to_owned()));
        click_observed_element(window, ocean_swatch_id, cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    assert_ne!(initial_primary, cx.read(|cx| theme_tokens(cx).primary));
    wait_until(
        cx,
        Duration::from_secs(2),
        "ocean seed color persisted via native ColorPicker swatch click",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.theme_seed_color == Some(ocean.argb)),
    );

    // 2b. General category exposes machine-local Interface Density selector (`settings-ui-density`)
    //     that updates `MaterialTheme::density` live and persists to `local.toml`.
    let density_group_id = ElementId::from("settings-ui-density");
    let compact_id = ElementId::from((density_group_id.clone(), SharedString::from("compact")));
    let standard_id = ElementId::from((density_group_id.clone(), SharedString::from("standard")));
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        let group = gpui_base::test_support::find(window, &[], &density_group_id)
            .expect("settings-ui-density group must be observable");
        assert_eq!(group.label(), Some("界面密度"));
        assert_eq!(
            gpui_base::test_support::find(window, &[], &standard_id)
                .expect("standard density option")
                .checked(),
            Some(true)
        );
        click_observed_element(window, compact_id.clone(), cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    assert_eq!(
        cx.read(|cx| gpui_material::material_theme(cx).layout.density),
        gpui_material::theme::Density::Compact
    );
    wait_until(
        cx,
        Duration::from_secs(2),
        "compact ui_density persisted in local.toml",
        |cx| cx.read(|cx| store.read(cx).settings().local.ui_density == "compact"),
    );

    // 3. Switch to en-US and verify localized English accessible labels & updated selection
    //    (including all 4 category segments remaining visible without ButtonGroup overflow trap).
    verve_app::i18n::apply_locale("en-US");
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        let general_tab = gpui_base::test_support::find(window, &[], &general_tab_id)
            .expect("general tab in en-US");
        assert_eq!(general_tab.label(), Some("General & Appearance"));
        assert_eq!(general_tab.checked(), Some(true));
        let maint_tab_en = tab_id_for("maintenance");
        assert!(
            gpui_base::test_support::find(window, &[], &maint_tab_en).is_some(),
            "maintenance tab must stay visible in en-US without ButtonGroup overflow"
        );

        let picker_en = gpui_base::test_support::find(window, &[], &picker_id)
            .expect("settings-seed-color-picker in en-US");
        assert_eq!(picker_en.label(), Some("Dynamic Accent Color"));

        // Click Reset to Default and verify theme seed clears back to None.
        click_observed_element(window, "settings-reset-seed-color", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "seed color reset to default via reset button",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .settings()
                    .syncable
                    .theme_seed_color
                    .is_none()
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        let id = ElementId::from((
            ElementId::from("settings-contrast"),
            SharedString::from("high"),
        ));
        click_observed_element(window, id, cx);
    })
    .unwrap();
    wait_until(cx, Duration::from_secs(2), "high contrast enabled", |cx| {
        cx.read(|cx| store.read(cx).settings().local.high_contrast)
    });
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        click_observed_element(window, "settings-reset-appearance", cx);
    })
    .unwrap();
    wait_until(cx, Duration::from_secs(2), "appearance reset", |cx| {
        cx.read(|cx| {
            let store = store.read(cx);
            let s = store.settings();
            !s.local.high_contrast
                && s.local.ui_density == "standard"
                && s.syncable.theme_seed_color.is_none()
        })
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
fn settings_005_kernel_dns_maintenance_backup_webdav_updates_and_reset(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let export_dir = tempfile::tempdir().expect("export tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let backup_backend = Arc::new(InMemoryBackupBackend::new());
    let updater = Arc::new(StaticUpdateChecker::new(UpdateCheckResult {
        current_version: "0.0.4".into(),
        latest_version: "0.0.5".into(),
        has_update: true,
        release_url: "https://github.com/wangdiandao/verve/releases/tag/v0.0.5".into(),
        release_notes: Some("0.0.5 release".into()),
        published_at: None,
        installer_asset: None,
    }));

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-v005"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
                service_control_backend: Some(Arc::new(MockServiceControlBackend::default())),
                service_ipc_client: Some(Arc::new(MockServiceIpcClient::new(true))),
                backup_backend: Some(backup_backend.clone()),
                update_checker: Some(updater),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        verve_editor::init(cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let store_c = store.clone();
    let cmds_c = commands.clone();

    let opts = cx.update(|cx| window_options_with_size(1100.0, 1180.0, cx));
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell_handle: ShellHandle = shell.read(cx).shell_handle().clone();
        let sheet_host = shell.read(cx).sheet_host().clone();
        let confirm_host = shell.read(cx).confirm_host().clone();
        let modal_host = shell.read(cx).modal_host().clone();
        let settings =
            cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), shell_handle, cx));
        cx.new(|_| SettingsTestHost {
            settings,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });

    let (settings_view, sheet_host, confirm_host) = cx.read(|cx| {
        let h = host.read(cx);
        (
            h.settings.clone(),
            h.sheet_host.clone(),
            h.confirm_host.clone(),
        )
    });

    // 1. Render all 4 categories cleanly and verify Kernel form validation + DNS YAML sheet.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Kernel, cx));
        let _ = window.draw(cx);

        settings_view.update(cx, |v, cx| {
            v.set_delay_timeout_draft("100", window, cx);
            assert!(!v.apply_kernel_form(window, cx));
            assert!(v.delay_timeout_error().is_some());

            v.set_delay_timeout_draft("3500", window, cx);
            assert!(v.apply_kernel_form(window, cx));
            assert!(v.delay_timeout_error().is_none());

            v.apply_dns_safe_defaults(window, cx);
            v.open_dns_yaml_sheet(window, cx);
        });
        let _ = window.draw(cx);
        assert!(sheet_host.read(cx).is_open(cx));
        sheet_host.update(cx, |h, cx| h.close(window, cx));
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "delay timeout 3500 persisted",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .settings()
                    .syncable
                    .default_delay_test_timeout_ms
                    == 3_500
            })
        },
    );

    // 1b. Unchecked candidates cannot be applied. Cancelling the probe leaves settings intact.
    // A previously saved path can always be reset to automatic discovery.
    let missing_bin = export_dir.path().join("missing-mihomo.exe");
    let custom_bin = export_dir.path().join("custom-mihomo.exe");
    std::fs::write(&custom_bin, b"stub-mihomo").expect("write custom stub binary");

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.set_kernel_binary_path_draft(missing_bin.to_string_lossy().into_owned(), window, cx);
            v.apply_kernel_binary_path(window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "missing kernel binary path reports inline error",
        |cx| cx.read(|cx| settings_view.read(cx).kernel_binary_error().is_some()),
    );

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.set_kernel_binary_path_draft(custom_bin.to_string_lossy().into_owned(), window, cx);
            v.apply_kernel_binary_path(window, cx);
        });
        let _ = window.draw(cx);
        assert!(settings_view.read(cx).kernel_binary_error().is_some());
        assert!(store.read(cx).settings().local.mihomo_binary_path.is_none());
        click_observed_element(window, "kernel-check", cx);
        let _ = window.draw(cx);
        assert!(confirm_host.read(cx).is_open(cx));
        confirm_host.update(cx, |h, cx| h.close(window, cx));
        settings_view.update(cx, |v, cx| v.discard_kernel_drafts(window, cx));
    })
    .unwrap();

    assert!(
        handle
            .snapshot()
            .settings
            .local
            .mihomo_binary_path
            .is_none()
    );
    rt.block_on(
        handle
            .bus()
            .set_mihomo_binary_path(Some(custom_bin.clone())),
    )
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "valid custom kernel binary path persisted and reflected in runtime slice",
        |cx| {
            cx.read(|cx| {
                settings_view.read(cx).kernel_binary_error().is_none()
                    && store.read(cx).settings().local.mihomo_binary_path.as_ref()
                        == Some(&custom_bin)
                    && store.read(cx).runtime().kernel_binary
                        == MihomoBinaryResolution::Custom(custom_bin.clone())
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        settings_view.update(cx, |v, cx| v.reset_kernel_binary_path(window, cx));
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "kernel binary path reset back to auto-detect",
        |cx| {
            cx.read(|cx| {
                store.read(cx).settings().local.mihomo_binary_path.is_none()
                    && store.read(cx).runtime().kernel_binary
                        != MihomoBinaryResolution::Custom(custom_bin.clone())
            })
        },
    );

    // 2. General category with silent start + Maintenance category with local backup, WebDAV, updates, reset.
    let backup_file = export_dir.path().join("ui-export.verve-backup");
    let backup_file_str = backup_file.to_string_lossy().into_owned();
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::General, cx));
        let _ = window.draw(cx);

        settings_view.update(cx, |v, cx| {
            v.select_category(SettingsCategory::Maintenance, cx)
        });
        let _ = window.draw(cx);

        settings_view.update(cx, |v, cx| v.open_network_check_sheet(window, cx));
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &"network-run".into()).is_some());
        for id in [
            "service-GitHub",
            "service-YouTube",
            "service-Netflix",
            "service-ChatGPT",
        ] {
            click_observed_element(window, id, cx);
            let _ = window.draw(cx);
            assert!(gpui_base::test_support::find(window, &[], &"service-run".into()).is_some());
            assert!(gpui_base::test_support::find(window, &[], &"network-run".into()).is_none());
        }
        click_observed_element(window, "service-custom", cx);
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &"network-run".into()).is_some());
        sheet_host.update(cx, |h, cx| h.close(window, cx));
        let _ = window.draw(cx);

        settings_view.update(cx, |v, cx| {
            v.open_local_backup_sheet(window, cx);
        });
        let _ = window.draw(cx);
        click_observed_element(window, "backup-schedule", cx);
        let _ = window.draw(cx);
        click_observed_element(window, "backup-files", cx);
        let _ = window.draw(cx);
        sheet_host.update(cx, |h, cx| h.close(window, cx));
        settings_view.update(cx, |v, cx| {
            v.set_local_backup_drafts("ui-vault-pass", backup_file_str.clone(), window, cx);
            assert!(v.export_local_backup(window, cx));

            v.set_webdav_drafts("https://dav.example.com/dav", "cloud-pass", window, cx);
            assert!(v.test_webdav_connection(window, cx));
            assert!(v.backup_webdav_now(window, cx));
            v.check_for_updates(window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(5),
        "local backup file exported, WebDAV tested & backed up, update check completed",
        |cx| {
            backup_file.is_file()
                && backup_backend.len() == 1
                && cx.read(|cx| {
                    let view = settings_view.read(cx);
                    *view.webdav_test_state() == WebDavTestState::Ok
                        && view.update_check_result().is_some_and(|r| r.has_update)
                })
        },
    );

    // 3. Open WebDAV History SideSheet and Reset Default Settings confirmation dialog.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.open_webdav_history_sheet(window, cx));
        let _ = window.draw(cx);
        assert!(sheet_host.read(cx).is_open(cx));
        sheet_host.update(cx, |h, cx| h.close(window, cx));

        settings_view.update(cx, |v, cx| v.request_reset_default_settings(window, cx));
        let _ = window.draw(cx);
        assert!(confirm_host.read(cx).is_open(cx));

        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn about_card_startup_autocheck_dialog_skip_download_and_nsis_install_ui_flow(
    cx: &mut TestAppContext,
) {
    use verve_core::{
        RecordingUpdateInstaller, StaticUpdateDownloader, UpdateAsset, UpdateInstaller, UpdateStage,
    };

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let payload = b"MZ-ui-test-nsis-installer".to_vec();
    let installer = Arc::new(RecordingUpdateInstaller::default());
    let downloader = Arc::new(StaticUpdateDownloader::new(payload.clone()));
    let updater = Arc::new(StaticUpdateChecker::new(UpdateCheckResult {
        current_version: "0.0.5".into(),
        latest_version: "0.1.0".into(),
        has_update: true,
        release_url: "https://github.com/wangdiandao/verve/releases/tag/v0.1.0".into(),
        release_notes: Some(
            "## What's New\n- Locked Windows NSIS installer\n- Added Settings About card & auto-updater"
                .into(),
        ),
        published_at: Some("2026-12-01T10:00:00Z".into()),
        installer_asset: Some(UpdateAsset {
            name: "Verve-0.1.0-windows-x64-setup.exe".into(),
            download_url: "https://github.com/wangdiandao/verve/releases/download/v0.1.0/Verve-0.1.0-windows-x64-setup.exe".into(),
            size_bytes: Some(payload.len() as u64),
            sha256: None,
            checksum_url: None,
        }),
    }));

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-about-updater"),
                auto_check_updates_on_boot: true,
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
                update_checker: Some(updater),
                update_downloader: Some(downloader),
                update_installer: Some(Arc::clone(&installer) as Arc<dyn UpdateInstaller>),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let quit_triggered = Arc::new(AtomicBool::new(false));
    let quit_flag = Arc::clone(&quit_triggered);
    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
        cx.set_global(AutoUpdatePromptedVersion::default());
        cx.set_global(AppQuitHandler(Rc::new(move |_| {
            quit_flag.store(true, Ordering::SeqCst);
        })));
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let store_c = store.clone();
    let cmds_c = commands.clone();

    let opts = cx.update(|cx| window_options_with_size(1100.0, 1180.0, cx));
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx))
    });
    let modal_host = cx.read(|cx| shell.read(cx).modal_host().clone());

    // 1. Startup automatic update check opens the CHANGELOG Update Dialog automatically.
    wait_until(
        cx,
        Duration::from_secs(5),
        "startup auto-check opens Update Dialog",
        |cx| cx.read(|cx| modal_host.read(cx).is_open(cx)),
    );

    // 2. Render Update Dialog in zh-CN & en-US and click Skip This Version.
    for locale in ["zh-CN", "en-US"] {
        verve_app::i18n::apply_locale(locale);
        cx.update_window(window, |_, window, cx| {
            let _ = window.draw(cx);
        })
        .unwrap();
    }
    verve_app::i18n::apply_locale("zh-CN");

    // Toggle auto-check checkbox inside the dialog -> persists false.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        click_observed_element(window, "verve-update-auto-check", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "auto_check_updates toggled off via dialog checkbox",
        |cx| cx.read(|cx| !store.read(cx).settings().local.auto_check_updates),
    );

    // Click Skip This Version -> persists skipped_update_version and closes dialog.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        click_observed_element(window, "verve-update-skip-version", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "skip version persisted and dialog closed",
        |cx| {
            cx.read(|cx| {
                !modal_host.read(cx).is_open(cx)
                    && store
                        .read(cx)
                        .settings()
                        .local
                        .skipped_update_version
                        .as_deref()
                        == Some("0.1.0")
            })
        },
    );

    // 3. Navigate to Settings -> Maintenance, toggle auto-check back on, and manually open Update Dialog.
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| {
            s.navigate(verve_app::RouteId::Settings, window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    // Switch to Maintenance tab and verify About section renders + Check for Updates re-opens dialog.
    let maint_tab_id = ElementId::from((
        ElementId::from("settings-category-tabs"),
        SharedString::from("maintenance"),
    ));
    cx.update_window(window, |_, window, cx| {
        click_observed_element(window, maint_tab_id, cx);
        let _ = window.draw(cx);
        click_observed_element(window, "settings-auto-check-updates", cx);
        let _ = window.draw(cx);
        click_observed_element(window, "settings-check-updates", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(5),
        "manual check from About card re-opens Update Dialog and auto-check switch synced",
        |cx| {
            cx.read(|cx| {
                modal_host.read(cx).is_open(cx)
                    && store.read(cx).settings().local.auto_check_updates
            })
        },
    );

    // 4. Click Download Update -> downloads NSIS installer -> ReadyToInstall -> click Install & Restart.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        click_observed_element(window, "verve-update-download", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(5),
        "installer downloaded and transitioned to ReadyToInstall",
        |cx| {
            cx.read(|cx| {
                matches!(
                    store.read(cx).runtime().update.stage,
                    UpdateStage::ReadyToInstall { .. }
                )
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        click_observed_element(window, "verve-update-install-now", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(5),
        "NSIS installer launched and AppQuitHandler triggered",
        |cx| {
            installer.launched_paths().len() == 1
                && quit_triggered.load(Ordering::SeqCst)
                && cx.read(|cx| store.read(cx).runtime().update.stage == UpdateStage::Installing)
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

/// Writes a minimal hand-made Clash Verge Rev data directory.
fn write_cvr_fixture(dir: &Path) {
    let profiles = dir.join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        dir.join("profiles.yaml"),
        "current: Llocal000001\nitems:\n  - { uid: Llocal000001, type: local, name: CVR Local, file: Llocal000001.yaml }\n  - { uid: Llocal000002, type: local, name: Extra, file: Llocal000002.yaml }\n  - { uid: Merge, type: merge, name: Global Merge, file: Merge.yaml }\n",
    )
    .unwrap();
    std::fs::write(
        profiles.join("Llocal000001.yaml"),
        "proxies: []\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();
    std::fs::write(
        profiles.join("Llocal000002.yaml"),
        "proxies: []\nrules:\n  - MATCH,REJECT\n",
    )
    .unwrap();
    std::fs::write(
        profiles.join("Merge.yaml"),
        "profile:\n  store-selected: true\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("verge.yaml"),
        "theme_mode: dark\nenable_tun_mode: true\n",
    )
    .unwrap();
}

#[gpui::test]
fn client_import_dropdown_and_sheet_scans_selects_parts_and_imports(cx: &mut TestAppContext) {
    use verve_app::features::settings::{ClientImportSheet, client_import_note_text};
    use verve_core::{ClientImportPart, ImportClient};

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let cvr = tempfile::tempdir().expect("cvr tempdir");
    write_cvr_fixture(cvr.path());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            ConfigManager::open(dir.path()).expect("config manager"),
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-client-import"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        verve_editor::init(cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let store_c = store.clone();
    let cmds_c = commands.clone();
    let opts = cx.update(|cx| window_options_with_size(1096.0, 728.0, cx));
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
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
                SettingsCategory::Maintenance,
                cx,
            )
        });
        cx.new(|_| SettingsTestHost {
            settings,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });
    let sheet_host = cx.read(|cx| host.read(cx).sheet_host.clone());

    // The Data & Maintenance card exposes the multi-client dropdown trigger and lists all 9 clients
    // without clipping the 9th item or bottom corners on a standard 1096x728 desktop window.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        let trigger = gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("settings-client-import-trigger"),
        )
        .expect("settings-client-import-trigger must be observable");
        assert_eq!(trigger.label(), Some("Choose Client"));

        let sibling_btn = gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("settings-webdav-open-config"),
        )
        .expect("sibling small tonal button must be observable");
        assert_eq!(
            trigger.bounds().size.height,
            sibling_btn.bounds().size.height,
            "compact menu density must not shrink the trigger button"
        );

        click_observed_element(window, "settings-client-import-trigger", cx);
        let _ = window.draw(cx);

        let menu = gpui_base::test_support::find(window, &[], &ElementId::from("menu"))
            .expect("client import menu container must be observable");
        assert!(
            menu.bounds().size.height <= px(420.0),
            "compact 9-item menu must stay within Menu's 420px cap, got {:?}",
            menu.bounds().size.height
        );
        assert!(
            menu.bounds().bottom() <= px(728.0),
            "open menu must fit inside the 1096x728 window, got {:?}",
            menu.bounds()
        );

        for client in ImportClient::ALL {
            let item_id = ElementId::from(SharedString::from(format!(
                "settings-client-import-{}",
                client.id()
            )));
            let item = gpui_base::test_support::find(window, &[], &item_id)
                .unwrap_or_else(|| panic!("menu item for {} must be observable", client.id()));
            assert_eq!(item.label(), Some(client.display_name()));
            assert!(
                item.bounds().top() >= menu.bounds().top()
                    && item.bounds().bottom() <= menu.bounds().bottom() - px(4.0),
                "menu item `{}` ({:?}) must not clip against menu bounds ({:?})",
                client.id(),
                item.bounds(),
                menu.bounds()
            );
        }

        click_observed_element(window, "settings-client-import-clash-verge-rev", cx);
        let _ = window.draw(cx);
        assert!(sheet_host.read(cx).is_open(cx));
        sheet_host.update(cx, |h, cx| h.close(window, cx));
    })
    .unwrap();

    let sheet_slot: Rc<RefCell<Option<Entity<ClientImportSheet>>>> = Rc::new(RefCell::new(None));
    cx.update_window(window, |_, window, cx| {
        let sheet = cx.new(|cx| {
            ClientImportSheet::new(ImportClient::ClashVergeRev, commands.clone(), window, cx)
        });
        sheet.update(cx, |sheet, cx| {
            assert_eq!(sheet.client(), ImportClient::ClashVergeRev);
            sheet.set_dir(&cvr.path().to_string_lossy(), window, cx);
            sheet.scan(window, cx);
        });
        *sheet_slot.borrow_mut() = Some(sheet);
    })
    .unwrap();
    let sheet = sheet_slot.borrow().clone().expect("sheet");

    wait_until(cx, Duration::from_secs(5), "CVR plan scanned", |cx| {
        cx.read(|cx| sheet.read(cx).plan().is_some())
    });
    cx.read(|cx| {
        let sheet = sheet.read(cx);
        let plan = sheet.plan().unwrap();
        assert_eq!(plan.client, ImportClient::ClashVergeRev);
        assert_eq!(plan.profiles.len(), 2);
        assert_eq!(sheet.selected_profiles().len(), 2);
        assert!(sheet.selected_parts().contains(&ClientImportPart::Profiles));
        assert!(
            plan.notes
                .iter()
                .any(|n| client_import_note_text(n).contains("TUN")),
            "switch note is localized: {:?}",
            plan.notes
        );
    });

    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |sheet, cx| {
            sheet.set_dir("changed", window, cx);
            assert!(sheet.plan().is_none());
            assert!(sheet.selected_parts().is_empty() && sheet.selected_profiles().is_empty());
            sheet.set_dir(&cvr.path().to_string_lossy(), window, cx);
            sheet.scan(window, cx);
            sheet.set_dir("changed-again", window, cx);
            assert!(sheet.plan().is_none());
            sheet.set_dir(&cvr.path().to_string_lossy(), window, cx);
            sheet.scan(window, cx);
        });
    })
    .unwrap();
    wait_until(cx, Duration::from_secs(5), "CVR rescanned", |cx| {
        cx.read(|cx| sheet.read(cx).plan().is_some())
    });

    // Import only the profiles.
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |sheet, cx| {
            for part in ClientImportPart::ALL {
                sheet.set_part_selected(part, part == ClientImportPart::Profiles, cx);
            }
            sheet.set_part_selected(ClientImportPart::Profiles, false, cx);
            assert!(sheet.selected_profiles().is_empty());
            sheet.set_profile_selected(1, true, cx);
            assert!(sheet.selected_parts().contains(&ClientImportPart::Profiles));
            sheet.set_profile_selected(1, false, cx);
            assert!(sheet.selected_parts().is_empty());
            sheet.set_part_selected(ClientImportPart::Profiles, true, cx);
            assert_eq!(sheet.selected_profiles().len(), 2);
            sheet.set_profile_selected(1, false, cx);
            sheet.apply(window, cx);
        });
    })
    .unwrap();
    wait_until(cx, Duration::from_secs(5), "CVR import applied", |cx| {
        cx.read(|cx| sheet.read(cx).report().is_some())
    });
    cx.read(|cx| {
        let report = sheet.read(cx).report().unwrap().clone();
        assert_eq!(report.client, ImportClient::ClashVergeRev);
        assert_eq!(report.applied, [ClientImportPart::Profiles]);
        assert!(report.backup_dir.is_dir());
        let settings = store.read(cx).settings().syncable.clone();
        assert_eq!(settings.profiles.len(), 1);
        assert_eq!(settings.profiles[0].name, "CVR Local");
        assert_eq!(settings.theme_mode, "system", "unselected parts untouched");
        assert!(!settings.global_merge_enabled);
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
fn client_import_sheet_adapts_zip_chooser_and_formats_all_notes(cx: &mut TestAppContext) {
    use verve_app::features::settings::client_import_note_text;
    use verve_core::{ClientImportNote, ImportClient};

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            ConfigManager::open(dir.path()).expect("config manager"),
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-client-import-ui"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        verve_editor::init(cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let store_c = store.clone();
    let cmds_c = commands.clone();
    let opts = cx.update(|cx| window_options_with_size(1100.0, 900.0, cx));
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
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
                SettingsCategory::Maintenance,
                cx,
            )
        });
        cx.new(|_| SettingsTestHost {
            settings,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });
    let (settings_view, sheet_host) = cx.read(|cx| {
        let h = host.read(cx);
        (h.settings.clone(), h.sheet_host.clone())
    });

    let browse_id = ElementId::from("client-import-browse");
    let browse_zip_id = ElementId::from("client-import-browse-zip");

    // 1. FlClash accepts `.zip` backup archives -> both folder and zip chooser buttons render.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            let _ = v.open_client_import_sheet(ImportClient::FlClash, window, cx);
        });
        let _ = window.draw(cx);
        assert!(sheet_host.read(cx).is_open(cx));
        let folder_btn = gpui_base::test_support::find(window, &[], &browse_id)
            .expect("FlClash sheet must show folder chooser button");
        assert_eq!(folder_btn.label(), Some("Choose Folder..."));
        let zip_btn = gpui_base::test_support::find(window, &[], &browse_zip_id)
            .expect("FlClash sheet must show zip chooser button");
        assert_eq!(zip_btn.label(), Some("Choose Zip..."));
        sheet_host.update(cx, |h, cx| h.close(window, cx));
    })
    .unwrap();

    // 2. Clash Party is folder-only -> folder chooser renders and zip chooser is absent.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            let _ = v.open_client_import_sheet(ImportClient::ClashParty, window, cx);
        });
        let _ = window.draw(cx);
        assert!(sheet_host.read(cx).is_open(cx));
        assert!(
            gpui_base::test_support::find(window, &[], &browse_id).is_some(),
            "Clash Party sheet must show folder chooser button"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &browse_zip_id).is_none(),
            "Clash Party sheet must not show zip chooser button"
        );
        sheet_host.update(cx, |h, cx| h.close(window, cx));
    })
    .unwrap();

    // 3. Clash Mi accepts `.zip` backup archives and localizes cleanly in zh-CN.
    verve_app::i18n::apply_locale("zh-CN");
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        let trigger = gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("settings-client-import-trigger"),
        )
        .expect("trigger must be observable in zh-CN");
        assert_eq!(trigger.label(), Some("选择客户端"));

        settings_view.update(cx, |v, cx| {
            let _ = v.open_client_import_sheet(ImportClient::ClashMi, window, cx);
        });
        let _ = window.draw(cx);
        let zip_btn = gpui_base::test_support::find(window, &[], &browse_zip_id)
            .expect("Clash Mi sheet must show zip chooser button");
        assert_eq!(zip_btn.label(), Some("选择备份…"));
        sheet_host.update(cx, |h, cx| h.close(window, cx));
    })
    .unwrap();

    // 4. All 16 ClientImportNote variants format cleanly in both zh-CN and en-US.
    let all_notes = vec![
        ClientImportNote::UnreadableFile {
            file: "verge.yaml".into(),
            error: "permission denied".into(),
        },
        ClientImportNote::Unparsable {
            file: "profiles.yaml".into(),
            error: "invalid yaml".into(),
        },
        ClientImportNote::LocalProfileSkipped {
            name: "Local A".into(),
        },
        ClientImportNote::RemoteProfileNeedsRefresh {
            name: "Remote B".into(),
        },
        ClientImportNote::ProfileAlreadyPresent {
            name: "Existing C".into(),
        },
        ClientImportNote::SequencesConverted {
            name: "Seq D".into(),
        },
        ClientImportNote::PortKept {
            port: 7890,
            kept: 7897,
        },
        ClientImportNote::SwitchesSkipped,
        ClientImportNote::UnknownLanguage("ja".into()),
        ClientImportNote::UnmappedHotkey("Ctrl+Alt+X".into()),
        ClientImportNote::SettingsIgnored(vec!["pac".into(), "tray".into()]),
        ClientImportNote::ActivateFailed("invalid proxy".into()),
        ClientImportNote::IncompatibleScript {
            name: "nyanpasu.lua".into(),
            reason: "Lua scripts are unsupported".into(),
        },
        ClientImportNote::OverridesCombined {
            target: "Global".into(),
            count: 3,
        },
        ClientImportNote::PartialMapping {
            detail: "Composite profile expanded into single YAML".into(),
        },
        ClientImportNote::AcceptInvalidCertsEnabled {
            name: "Self-Signed Sub".into(),
        },
    ];

    for locale in ["zh-CN", "en-US"] {
        verve_app::i18n::apply_locale(locale);
        for note in &all_notes {
            let rendered = client_import_note_text(note);
            assert!(
                !rendered.is_empty() && !rendered.contains("settings.maintenance.client_import."),
                "missing or raw translation key in {locale} for {note:?}: {rendered}"
            );
        }

        let incompatible = client_import_note_text(&ClientImportNote::IncompatibleScript {
            name: "cfw-parser.js".into(),
            reason: "module.exports.parse signature".into(),
        });
        assert!(incompatible.contains("cfw-parser.js"));
        assert!(incompatible.contains("module.exports.parse signature"));

        let combined = client_import_note_text(&ClientImportNote::OverridesCombined {
            target: "Work Profile".into(),
            count: 4,
        });
        assert!(combined.contains("Work Profile"));
        assert!(combined.contains('4'));

        use verve_core::{FlClashReference as R, FlClashSource as S};
        let mut references = vec![
            R::Entry {
                group: 11,
                position: 1,
                source: S::Standalone(2),
            },
            R::Entry {
                group: 11,
                position: 2,
                source: S::NeedsRefresh(4),
            },
        ];
        for source in [S::Excluded(6), S::Ambiguous, S::Missing] {
            references.push(R::Entry {
                group: 12,
                position: references.len() - 1,
                source,
            });
        }
        references.extend([
            R::UnreadableGroup(13),
            R::UnreadableMetadata,
            R::Empty,
            R::Truncated,
        ]);
        let summary = client_import_note_text(&ClientImportNote::FlClashCompositionSkipped {
            profile: Some(17),
            references,
        });
        assert!(!summary.contains("settings.maintenance.client_import."));
        assert_eq!(summary.lines().count(), 10);
        let expected = if locale == "zh-CN" {
            [
                "组合 17 · 已跳过",
                "组 11 · 第 1 项 → 来源 2 · 可单独导入",
                "待刷新",
                "未列入计划",
                "来源重名",
                "来源缺失",
                "无法解析",
                "组合信息",
                "无来源引用",
                "其余引用已省略",
            ]
        } else {
            [
                "composition 17 · Skipped",
                "Group 11 · Item 1 → Source 2 · Standalone",
                "Needs refresh",
                "Not in plan",
                "Ambiguous",
                "Missing",
                "Unreadable",
                "Metadata",
                "No references",
                "More references omitted",
            ]
        };
        for (line, expected) in summary.lines().zip(expected) {
            assert!(line.contains(expected), "{line}");
        }

        let partial = client_import_note_text(&ClientImportNote::PartialMapping {
            detail: "GUI.for.Clash composite ruleset".into(),
        });
        assert!(partial.contains("GUI.for.Clash composite ruleset"));

        let invalid_certs = client_import_note_text(&ClientImportNote::AcceptInvalidCertsEnabled {
            name: "Self-Signed Sub".into(),
        });
        assert!(invalid_certs.contains("Self-Signed Sub"));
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
fn settings_native_number_input_collapsible_dirty_bar_and_maintenance_polish(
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
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-native-polish"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        verve_editor::init(cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let store_c = store.clone();
    let cmds_c = commands.clone();
    let opts = cx.update(|cx| window_options_with_size(1100.0, 1080.0, cx));
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell_handle: ShellHandle = shell.read(cx).shell_handle().clone();
        let sheet_host = shell.read(cx).sheet_host().clone();
        let confirm_host = shell.read(cx).confirm_host().clone();
        let modal_host = shell.read(cx).modal_host().clone();
        let settings =
            cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), shell_handle, cx));
        cx.new(|_| SettingsTestHost {
            settings,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });

    let (settings_view, sheet_host) = cx.read(|cx| {
        let h = host.read(cx);
        (h.settings.clone(), h.sheet_host.clone())
    });

    let dirty_save_id = ElementId::from("settings-dirty-save");
    let dirty_discard_id = ElementId::from("settings-dirty-discard");
    let mixed_port_inc = ElementId::from((ElementId::from("settings-mixed-port"), "increment"));
    let mixed_port_dec = ElementId::from((ElementId::from("settings-mixed-port"), "decrement"));
    let guard_trigger = ElementId::from((
        ElementId::from("settings-sysproxy-guard-collapsible"),
        "trigger",
    ));
    let guard_content = ElementId::from((
        ElementId::from("settings-sysproxy-guard-collapsible"),
        "content",
    ));

    // 1. Network category: clean state has no bottom dirty bar; full-row SwitchTile toggles allow_lan;
    //    NumberInput steppers drive dirty state, Discard reverts & hides dock, Save & Apply persists & hides dock.
    let initial_port = cx.read(|cx| store.read(cx).settings().syncable.mixed_port);
    let initial_allow_lan = cx.read(|cx| store.read(cx).settings().syncable.allow_lan);
    let initial_guard = cx.read(|cx| store.read(cx).settings().syncable.sysproxy_guard_enabled);

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &dirty_save_id).is_none(),
            "dirty bar must not be rendered when Network form is clean"
        );
        assert_eq!(
            gpui_base::test_support::find(window, &[], &guard_content).is_some(),
            initial_guard,
            "sysproxy guard collapsible content must match initial sysproxy_guard_enabled state"
        );

        #[cfg(windows)]
        {
            let pac = ElementId::from((
                ElementId::from("settings-proxy-target"),
                SharedString::from("pac"),
            ));
            click_observed_element(window, pac, cx);
            let _ = window.draw(cx);
            settings_view.update(cx, |view, cx| {
                assert!(view.has_active_dirty_changes());
                for category in [
                    SettingsCategory::Kernel,
                    SettingsCategory::General,
                    SettingsCategory::Maintenance,
                ] {
                    view.select_category(category, cx);
                    assert!(!view.has_active_dirty_changes(), "{category:?}");
                    assert!(!view.is_active_category_saving(), "{category:?}");
                }
                view.select_category(SettingsCategory::Network, cx);
                assert!(view.has_active_dirty_changes());
                assert!(!view.apply_network_form(window, cx));
                view.discard_network_drafts(window, cx);
                assert!(!view.has_active_dirty_changes());
            });
            let _ = window.draw(cx);
        }

        #[cfg(windows)]
        {
            click_observed_element(window, "settings-uwp", cx);
            let _ = window.draw(cx);
            assert!(gpui_base::test_support::find(window, &[], &"uwp-refresh".into()).is_some());
            sheet_host.update(cx, |h, cx| h.close(window, cx));
            let _ = window.draw(cx);
        }

        // Full-row SwitchTile click toggles allow_lan.
        click_observed_element(window, "settings-allow-lan", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "allow_lan toggled via SwitchTile full-row click",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.allow_lan != initial_allow_lan),
    );

    // Step mixed_port up via NumberInput increment -> dirty bar appears -> Discard reverts & hides bar.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        click_observed_element(window, mixed_port_inc.clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &dirty_save_id).is_some(),
            "dirty bar Save button must appear after NumberInput stepper edit"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &dirty_discard_id).is_some(),
            "dirty bar Discard button must appear after NumberInput stepper edit"
        );

        click_observed_element(window, dirty_discard_id.clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &dirty_save_id).is_none(),
            "dirty bar must disappear immediately after Discard"
        );
    })
    .unwrap();
    assert_eq!(
        cx.read(|cx| store.read(cx).settings().syncable.mixed_port),
        initial_port,
        "Discard must leave persisted mixed_port untouched"
    );

    // Step mixed_port +1, +1, -1 -> net +1 -> Save & Apply persists & hides bar.
    for target in [
        mixed_port_inc.clone(),
        mixed_port_inc.clone(),
        mixed_port_dec.clone(),
    ] {
        cx.update_window(window, |_, window, cx| {
            let _ = window.draw(cx);
            click_observed_element(window, target, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &dirty_save_id).is_some());

        click_observed_element(window, dirty_save_id.clone(), cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "mixed_port incremented and persisted via dirty-save dock",
        |cx| {
            cx.read(|cx| {
                store.read(cx).settings().syncable.mixed_port == initial_port + 1
                    && !settings_view.read(cx).has_active_dirty_changes()
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &dirty_save_id).is_none(),
            "dirty bar must hide once Save & Apply completes"
        );
    })
    .unwrap();

    // 2. Native Collapsible two-way toggle on System Proxy Guard & TUN mips stack selector.
    let tun_stack_group_id = ElementId::from("settings-tun-stack");
    let tun_mips_id = ElementId::from((tun_stack_group_id.clone(), SharedString::from("mips")));
    let tun_mixed_id = ElementId::from((tun_stack_group_id.clone(), SharedString::from("mixed")));
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(
            gpui_base::test_support::find(window, &[], &tun_mips_id)
                .expect("mips TUN stack option must be observable")
                .checked(),
            Some(true),
            "mips must be the default selected TUN stack"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-tun-dual-takeover-warning")
            )
            .is_none(),
            "dual-takeover warning must stay hidden when TUN and System Proxy are not both active"
        );
        click_observed_element(window, tun_mixed_id.clone(), cx);
        let _ = window.draw(cx);
    })
    .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "TUN stack updated to mixed via ModeButtonGroup click",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.tun.stack == "mixed"),
    );

    // 2b. Native Collapsible two-way toggle on System Proxy Guard.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        click_observed_element(window, guard_trigger.clone(), cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "sysproxy guard toggled via Collapsible trigger",
        |cx| {
            cx.read(|cx| store.read(cx).settings().syncable.sysproxy_guard_enabled != initial_guard)
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(
            gpui_base::test_support::find(window, &[], &guard_content).is_some(),
            !initial_guard,
            "sysproxy guard collapsible content must toggle after first trigger click"
        );
        click_observed_element(window, guard_trigger.clone(), cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "sysproxy guard restored via second Collapsible trigger click",
        |cx| {
            cx.read(|cx| store.read(cx).settings().syncable.sysproxy_guard_enabled == initial_guard)
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(
            gpui_base::test_support::find(window, &[], &guard_content).is_some(),
            initial_guard,
            "sysproxy guard collapsible content must restore after second trigger click"
        );
    })
    .unwrap();

    // 3. Kernel category: delay timeout NumberInput stepper + dirty-save dock, plus DNS & External Controller Collapsibles.
    let timeout_inc =
        ElementId::from((ElementId::from("settings-delay-test-timeout"), "increment"));
    let dns_trigger = ElementId::from((
        ElementId::from("settings-dns-override-collapsible"),
        "trigger",
    ));
    let dns_content = ElementId::from((
        ElementId::from("settings-dns-override-collapsible"),
        "content",
    ));
    let ext_trigger =
        ElementId::from((ElementId::from("settings-ext-ctrl-collapsible"), "trigger"));
    let ext_content =
        ElementId::from((ElementId::from("settings-ext-ctrl-collapsible"), "content"));

    let initial_timeout = cx.read(|cx| {
        store
            .read(cx)
            .settings()
            .syncable
            .default_delay_test_timeout_ms
    });

    assert!(
        cx.read(|cx| store.read(cx).settings().syncable.tcp_concurrent),
        "tcp_concurrent must default to true"
    );
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Kernel, cx));
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &dirty_save_id).is_none());

        // Full-row SwitchTile click toggles tcp_concurrent via zero-reload command.
        click_observed_element(window, "settings-tcp-concurrent", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "tcp_concurrent toggled off via SwitchTile click",
        |cx| cx.read(|cx| !store.read(cx).settings().syncable.tcp_concurrent),
    );

    cx.update_window(window, |_, window, cx| {
        // Step delay timeout (+100ms) -> dirty bar appears -> Save & Apply persists.
        click_observed_element(window, timeout_inc, cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &dirty_save_id).is_some());
        click_observed_element(window, dirty_save_id.clone(), cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "kernel delay timeout stepped (+100ms) via dirty-save dock",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .settings()
                    .syncable
                    .default_delay_test_timeout_ms
                    == initial_timeout + 100
                    && !settings_view.read(cx).has_active_dirty_changes()
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &dirty_save_id).is_none());

        // Toggle DNS override Collapsible open.
        click_observed_element(window, dns_trigger.clone(), cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "DNS enabled via Collapsible trigger",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.dns.enabled),
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &dns_content).is_some());
        // Collapse DNS override back cleanly (two-way Collapsible check).
        click_observed_element(window, dns_trigger, cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "DNS disabled via second Collapsible trigger click",
        |cx| cx.read(|cx| !store.read(cx).settings().syncable.dns.enabled),
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &dns_content).is_none());

        // Scroll down so External Controller Collapsible is inside the 1080px viewport.
        window.dispatch_event(
            ScrollEvent {
                position: point(px(550.0), px(540.0)),
                delta: ScrollDelta::Pixels(point(px(0.0), px(-360.0))),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        let _ = window.draw(cx);

        // Toggle External Controller Collapsible open then closed.
        assert!(!settings_view.read(cx).is_external_controller_expanded());
        assert!(gpui_base::test_support::find(window, &[], &ext_content).is_none());
        click_observed_element(window, ext_trigger.clone(), cx);
        let _ = window.draw(cx);
        assert!(settings_view.read(cx).is_external_controller_expanded());
        assert!(gpui_base::test_support::find(window, &[], &ext_content).is_some());
        assert!(gpui_base::test_support::find(window, &[], &"controller-panel".into()).is_some());
        settings_view.update(cx, |view, cx| view.open_remote_panel(window, cx));
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &"panel-open".into()).is_some());
        sheet_host.update(cx, |h, cx| h.close(window, cx));
        let _ = window.draw(cx);
        click_observed_element(window, ext_trigger, cx);
        let _ = window.draw(cx);
        assert!(!settings_view.read(cx).is_external_controller_expanded());
        assert!(gpui_base::test_support::find(window, &[], &ext_content).is_none());
    })
    .unwrap();

    // 4. General category: Global Hotkeys Collapsible two-way toggle.
    let hotkeys_trigger =
        ElementId::from((ElementId::from("settings-hotkeys-collapsible"), "trigger"));
    let hotkeys_content =
        ElementId::from((ElementId::from("settings-hotkeys-collapsible"), "content"));

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::General, cx));
        let _ = window.draw(cx);
        // Scroll down so Global Hotkeys Collapsible sits comfortably inside the 1080px viewport.
        window.dispatch_event(
            ScrollEvent {
                position: point(px(550.0), px(540.0)),
                delta: ScrollDelta::Pixels(point(px(0.0), px(-360.0))),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &hotkeys_content).is_none());
        click_observed_element(window, hotkeys_trigger.clone(), cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "global hotkeys enabled via Collapsible trigger",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.hotkeys.enabled),
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &hotkeys_content).is_some());
        click_observed_element(window, hotkeys_trigger, cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "global hotkeys disabled via second Collapsible trigger click",
        |cx| cx.read(|cx| !store.read(cx).settings().syncable.hotkeys.enabled),
    );

    // 5. Maintenance polish: SoftBurstEmblem About logo mark & SelectableText in DiagnosticPreviewSheet.
    let diag_sheet = cx
        .update_window(window, |_, window, cx| {
            settings_view.update(cx, |v, cx| {
                v.select_category(SettingsCategory::Maintenance, cx);
            });
            let _ = window.draw(cx);
            assert!(
                gpui_base::test_support::find(
                    window,
                    &[],
                    &ElementId::from("settings-about-logo-mark")
                )
                .is_some(),
                "About card SoftBurstEmblem + VerveLogoMark must render"
            );

            let sheet =
                settings_view.update(cx, |v, cx| v.open_diagnostic_preview_sheet(window, cx));
            let _ = window.draw(cx);
            assert!(sheet_host.read(cx).is_open(cx));
            sheet
        })
        .unwrap();

    wait_until(
        cx,
        Duration::from_secs(5),
        "diagnostic preview loaded and rendered SelectableText and connection quality self-check",
        |cx| {
            cx.update_window(window, |_, window, cx| {
                let _ = window.draw(cx);
                gpui_base::test_support::find(
                    window,
                    &[],
                    &ElementId::from("diagnostics-preview-summary-text"),
                )
                .is_some_and(|snap| {
                    snap.role() == Some(Role::Label)
                        && snap.value().is_some_and(|v| {
                            v.contains("Connection Quality Self-Check: 4/5 optimal")
                        })
                })
            })
            .unwrap_or(false)
        },
    );

    let preview = cx.read(|cx| diag_sheet.read(cx).preview().cloned().unwrap());
    let current = handle.snapshot();
    assert_eq!(
        preview.takeover.proxy_requested,
        current.settings.syncable.system_proxy_enabled
    );
    assert_eq!(
        preview.takeover.tun_requested,
        current.settings.syncable.tun_enabled
    );
    assert_eq!(
        preview.takeover.proxy_observed,
        current.runtime.system_proxy_enabled
    );
    assert_eq!(preview.takeover.tun_observed, current.runtime.tun_enabled);
    assert_eq!(preview.connection_quality_checks.len(), 5);
    assert!(preview.connection_quality_checks.iter().any(|c| {
        c.id == verve_core::ConnectionQualityCheckId::TcpConcurrentDisabled
            && c.severity == verve_core::ConnectionQualitySeverity::Warning
    }));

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
fn settings_dns_curated_respect_rules_and_profile_policy_notice(cx: &mut TestAppContext) {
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
    let auto_launch_backend = Arc::new(InMemoryAutoLaunchBackend::default());
    let service_control = Arc::new(MockServiceControlBackend::default());
    let service_ipc = Arc::new(MockServiceIpcClient::new(true));

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-dns-pr4"),
                system_proxy_backend: Some(sysproxy_backend),
                auto_launch_backend: Some(auto_launch_backend),
                service_control_backend: Some(service_control),
                service_ipc_client: Some(service_ipc),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    // Import and activate a profile carrying `dns.nameserver-policy`, then enable DNS override.
    let profile_yaml = "mixed-port: 7890\ndns:\n  enable: true\n  nameserver-policy:\n    '+.corp.example': '10.0.0.53'\nproxies: []\n";
    rt.block_on(async {
        let bus = handle.bus();
        let entry = bus
            .import_local_profile("dns-policy", "DNS Policy Profile", profile_yaml, None)
            .await
            .expect("create profile");
        bus.activate_profile(&entry.id)
            .await
            .expect("activate profile");
        let mut dns = handle.snapshot().settings.syncable.dns.clone();
        dns.enabled = true;
        bus.update_dns_settings(dns)
            .await
            .expect("enable dns override");
    });

    assert!(
        handle.snapshot().runtime.active_profile_has_dns_policy,
        "activating a profile with dns.nameserver-policy must set active_profile_has_dns_policy"
    );
    assert!(
        !handle.snapshot().settings.syncable.dns.respect_rules,
        "dns.respect_rules must default to false"
    );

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

    let (window, host) = {
        use gpui_material::test::TestAppContextExt as _;
        let store_c = store.clone();
        let cmds_c = commands.clone();
        let opts = cx.update(|cx| window_options_with_size(1100.0, 1400.0, cx));
        cx.open_material_window(opts, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
            let handle: ShellHandle = shell.read(cx).shell_handle().clone();
            let sheet_host = shell.read(cx).sheet_host().clone();
            let confirm_host = shell.read(cx).confirm_host().clone();
            let modal_host = shell.read(cx).modal_host().clone();
            let settings =
                cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), handle, cx));
            cx.new(|_| SettingsTestHost {
                settings,
                sheet_host,
                confirm_host,
                modal_host,
            })
        })
    };

    let settings_view = cx.read(|cx| host.read(cx).settings.clone());

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Kernel, cx));
        let _ = window.draw(cx);
        window.dispatch_event(
            ScrollEvent {
                position: point(px(550.0), px(540.0)),
                delta: ScrollDelta::Pixels(point(px(0.0), px(-600.0))),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        let _ = window.draw(cx);

        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-dns-profile-policy-notice"),
            )
            .is_some(),
            "profile DNS policy merge notice must render when dns override is enabled"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-dns-respect-rules"),
            )
            .is_some(),
            "DNS respect-rules toggle must render in curated DNS form"
        );

        click_observed_element(window, ElementId::from("settings-dns-respect-rules"), cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "dns.respect_rules toggled on via settings UI",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.dns.respect_rules),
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
fn settings_kernel_reset_delay_defaults_restores_cvr_url_and_timeout(cx: &mut TestAppContext) {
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
    let auto_launch_backend = Arc::new(InMemoryAutoLaunchBackend::default());
    let service_control = Arc::new(MockServiceControlBackend::default());
    let service_ipc = Arc::new(MockServiceIpcClient::new(true));

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-delay-reset"),
                system_proxy_backend: Some(sysproxy_backend),
                auto_launch_backend: Some(auto_launch_backend),
                service_control_backend: Some(service_control),
                service_ipc_client: Some(service_ipc),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    // Customize delay URL & timeout away from defaults first.
    rt.block_on(async {
        let syncable = handle.snapshot().settings.syncable.clone();
        handle
            .bus()
            .update_kernel_settings(
                syncable.log_level,
                syncable.unified_delay,
                syncable.auto_close_connections,
                "https://custom.example.com/generate_204",
                3_200,
            )
            .await
            .expect("set custom delay probe settings");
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

    let (window, host) = {
        use gpui_material::test::TestAppContextExt as _;
        let store_c = store.clone();
        let cmds_c = commands.clone();
        let opts = cx.update(|cx| window_options_with_size(1100.0, 1000.0, cx));
        cx.open_material_window(opts, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
            let handle: ShellHandle = shell.read(cx).shell_handle().clone();
            let sheet_host = shell.read(cx).sheet_host().clone();
            let confirm_host = shell.read(cx).confirm_host().clone();
            let modal_host = shell.read(cx).modal_host().clone();
            let settings =
                cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), handle, cx));
            cx.new(|_| SettingsTestHost {
                settings,
                sheet_host,
                confirm_host,
                modal_host,
            })
        })
    };

    let settings_view = cx.read(|cx| host.read(cx).settings.clone());

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Kernel, cx));
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-delay-defaults-reset"),
            )
            .is_some(),
            "Reset to Default button must render in Kernel behavior & probing card"
        );
        click_observed_element(window, ElementId::from("settings-delay-defaults-reset"), cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "delay URL and timeout reset to CVR-aligned defaults",
        |cx| {
            cx.read(|cx| {
                let s = &store.read(cx).settings().syncable;
                s.default_delay_test_url == "http://cp.cloudflare.com/generate_204"
                    && s.default_delay_test_timeout_ms == 10_000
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
fn update_dialog_renders_localized_error_collapsible_and_download_speed_eta(
    cx: &mut TestAppContext,
) {
    use verve_core::{UpdateAsset, UpdateStage};

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let release = UpdateCheckResult {
        current_version: "0.7.0".into(),
        latest_version: "0.8.0".into(),
        has_update: true,
        release_url: "https://github.com/wangdiandao/verve/releases/tag/v0.8.0".into(),
        release_notes: Some("## 0.8.0\n- Resilient downloader\n- Localized error banner".into()),
        published_at: Some("2026-12-20T10:00:00Z".into()),
        installer_asset: Some(UpdateAsset {
            name: "Verve-0.8.0-windows-x64-setup.exe".into(),
            download_url: "https://github.com/wangdiandao/verve/releases/download/v0.8.0/Verve-0.8.0-windows-x64-setup.exe".into(),
            size_bytes: Some(10 * 1024 * 1024),
            sha256: None,
            checksum_url: None,
        }),
    };

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("update-dialog-polish"),
                auto_check_updates_on_boot: false,
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let snapshots = Arc::clone(handle.snapshots());
    snapshots.publish_runtime(|runtime| {
        runtime.update.latest = Some(release);
        runtime.update.stage = UpdateStage::Downloading {
            downloaded_bytes: 0,
            total_bytes: Some(10 * 1024 * 1024),
        };
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
        cx.set_global(AutoUpdatePromptedVersion::default());
    });

    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| {
            UiStore::new(
                Arc::clone(&snapshots),
                telemetry_source,
                rt.handle().clone(),
                cx,
            )
        })
    });

    use gpui_material::test::TestAppContextExt as _;
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let opts = cx.update(|cx| window_options_with_size(1000.0, 900.0, cx));
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx))
    });
    let shell_handle = cx.read(|cx| shell.read(cx).shell_handle().clone());

    let dialog = cx
        .update_window(window, |_, window, cx| {
            let view = verve_app::open_update_dialog(
                store.clone(),
                commands.clone(),
                shell_handle.clone(),
                window,
                cx,
            );
            let _ = window.draw(cx);
            view
        })
        .unwrap();

    // Wait >250ms and emit a second progress sample so speed + ETA readout mounts.
    std::thread::sleep(Duration::from_millis(260));
    snapshots.publish_runtime(|runtime| {
        runtime.update.stage = UpdateStage::Downloading {
            downloaded_bytes: 2 * 1024 * 1024,
            total_bytes: Some(10 * 1024 * 1024),
        };
    });
    wait_until(
        cx,
        Duration::from_secs(3),
        "download progress sample propagated to UpdateDialogView",
        |cx| cx.read(|cx| dialog.read(cx).download_speed_eta_text().is_some()),
    );

    let speed_eta = cx
        .read(|cx| dialog.read(cx).download_speed_eta_text())
        .expect("speed and ETA readout must populate after progress samples");
    assert!(
        speed_eta.contains("/s"),
        "expected throughput readout: {speed_eta}"
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &ElementId::from("verve-update-progress"),)
                .is_some(),
            "download progress bar must render during Downloading stage"
        );
    })
    .unwrap();

    // Transition to Failed stage with raw English error -> localized banner + collapsed technical details.
    snapshots.publish_runtime(|runtime| {
        runtime.update.stage = UpdateStage::Failed {
            message: "failed to launch NSIS installer: ShellExecuteW failed with code 5".into(),
        };
    });
    wait_until(
        cx,
        Duration::from_secs(3),
        "failed update stage propagated to UiStore",
        |cx| {
            cx.read(|cx| {
                matches!(
                    store.read(cx).runtime().update.stage,
                    UpdateStage::Failed { .. }
                )
            })
        },
    );

    let details_trigger_id =
        ElementId::from((ElementId::from("verve-update-error-details"), "trigger"));
    let details_content_id =
        ElementId::from((ElementId::from("verve-update-error-details"), "content"));

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("verve-update-error-banner"),
            )
            .is_some(),
            "localized error banner must render"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &details_trigger_id).is_some(),
            "technical details collapsible trigger must render"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &details_content_id).is_none(),
            "technical details must be collapsed by default"
        );

        // Expand technical details via native Collapsible trigger.
        click_observed_element(window, details_trigger_id.clone(), cx);
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &details_content_id).is_some(),
            "technical details content must appear after expanding Collapsible"
        );
    })
    .unwrap();

    // Verify en-US rendering also draws cleanly.
    verve_app::i18n::apply_locale("en-US");
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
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
fn kernel_behavior_sniffer_mode_and_find_process_mode_choice_tiles(cx: &mut TestAppContext) {
    use verve_core::config::SnifferMode;

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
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
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-sniffer-fpm"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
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

    let (window, host) = {
        use gpui_material::test::TestAppContextExt as _;
        let store_c = store.clone();
        let cmds_c = commands.clone();
        let opts = cx.update(|cx| window_options_with_size(1100.0, 1080.0, cx));
        cx.open_material_window(opts, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
            let handle: ShellHandle = shell.read(cx).shell_handle().clone();
            let sheet_host = shell.read(cx).sheet_host().clone();
            let confirm_host = shell.read(cx).confirm_host().clone();
            let modal_host = shell.read(cx).modal_host().clone();
            let settings =
                cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), handle, cx));
            cx.new(|_| SettingsTestHost {
                settings,
                sheet_host,
                confirm_host,
                modal_host,
            })
        })
    };

    let settings_view = cx.read(|cx| host.read(cx).settings.clone());

    let sniffer_off_btn = ElementId::from((ElementId::from("settings-sniffer-mode"), "off"));
    let fpm_always_btn = ElementId::from((ElementId::from("settings-find-process-mode"), "always"));

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Kernel, cx));
        let _ = window.draw(cx);

        assert!(
            gpui_base::test_support::find(window, &[], &ElementId::from("settings-sniffer-mode"))
                .is_some(),
            "Domain Sniffing ChoiceTile must render in Kernel behavior card"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-find-process-mode"),
            )
            .is_some(),
            "Find Process Mode ChoiceTile must render in Kernel behavior card"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-dns-sniffer-enabled"),
            )
            .is_none(),
            "Legacy sniffer switch must no longer render inside DNS override"
        );

        // Open Domain Sniffing ChoiceTile menu and choose `off`.
        click_observed_element(window, "settings-sniffer-mode", cx);
        let _ = window.draw(cx);
        click_observed_element(window, sniffer_off_btn, cx);
        let _ = window.draw(cx);

        // Open Find Process Mode ChoiceTile menu and choose `always`.
        click_observed_element(window, "settings-find-process-mode", cx);
        let _ = window.draw(cx);
        click_observed_element(window, fpm_always_btn, cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "sniffer_mode set to Off and find_process_mode set to always",
        |cx| {
            cx.read(|cx| {
                let s = &store.read(cx).settings().syncable;
                s.effective_sniffer_mode() == SnifferMode::Off && s.find_process_mode == "always"
            })
        },
    );

    // Verify en-US rendering also draws cleanly.
    verve_app::i18n::apply_locale("en-US");
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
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
fn webdav_sync_status_projects_banners_and_auto_history_badge(cx: &mut TestAppContext) {
    use std::sync::atomic::AtomicI64;
    use verve_core::WebDavSyncOutcome;
    use verve_core::config::WebDavConfig;
    use verve_core::sync::{ArchiveKdfParams, BackupBackend, BackupMeta, SyncError};

    struct ToggleFailBackend {
        inner: InMemoryBackupBackend,
        fail: AtomicBool,
    }

    impl BackupBackend for ToggleFailBackend {
        async fn list_snapshots(&self) -> Result<Vec<BackupMeta>, SyncError> {
            self.inner.list_snapshots().await
        }

        async fn push_snapshot(&self, archive: &[u8], meta: &BackupMeta) -> Result<(), SyncError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(SyncError::InsufficientStorage(
                    "server storage quota exceeded (HTTP 507)".into(),
                ));
            }
            self.inner.push_snapshot(archive, meta).await
        }

        async fn pull_snapshot(&self, id: &str) -> Result<Vec<u8>, SyncError> {
            self.inner.pull_snapshot(id).await
        }

        async fn delete_snapshot(&self, id: &str) -> Result<(), SyncError> {
            self.inner.delete_snapshot(id).await
        }
    }

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let backend = Arc::new(ToggleFailBackend {
        inner: InMemoryBackupBackend::default(),
        fail: AtomicBool::new(false),
    });
    let clock = Arc::new(AtomicI64::new(1_760_300_000));
    let clock_clone = Arc::clone(&clock);

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-webdav-status"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
                backup_backend: Some(
                    Arc::clone(&backend) as Arc<dyn verve_core::sync::DynBackupBackend>
                ),
                webdav_clock: Some(Arc::new(move || clock_clone.load(Ordering::SeqCst))),
                auto_update_tick_interval_override: Some(Duration::from_millis(20)),
                webdav_kdf_params_override: Some(ArchiveKdfParams::fast_for_tests()),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    rt.block_on(async {
        handle
            .bus()
            .update_webdav_settings(WebDavConfig {
                enabled: true,
                url: "https://dav.example.com/dav".into(),
                username: "alice".into(),
                password: "pw".into(),
                remote_dir: "/verve-backups".into(),
                backup_passphrase: "secret".into(),
                auto_sync_interval_mins: Some(60),
                use_proxy: false,
            })
            .await
            .expect("configure webdav");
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

    let (window, host) = {
        use gpui_material::test::TestAppContextExt as _;
        let store_c = store.clone();
        let cmds_c = commands.clone();
        let opts = cx.update(|cx| window_options_with_size(1100.0, 900.0, cx));
        cx.open_material_window(opts, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
            let handle: ShellHandle = shell.read(cx).shell_handle().clone();
            let sheet_host = shell.read(cx).sheet_host().clone();
            let confirm_host = shell.read(cx).confirm_host().clone();
            let modal_host = shell.read(cx).modal_host().clone();
            let settings =
                cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), handle, cx));
            cx.new(|_| SettingsTestHost {
                settings,
                sheet_host,
                confirm_host,
                modal_host,
            })
        })
    };

    let settings_view = cx.read(|cx| host.read(cx).settings.clone());
    let sheet_host = cx.read(|cx| host.read(cx).sheet_host.clone());
    wait_until(
        cx,
        Duration::from_secs(3),
        "initial WebDAV auto-sync uploaded status",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .runtime()
                    .webdav_sync_status
                    .as_ref()
                    .is_some_and(|st| st.outcome == WebDavSyncOutcome::Uploaded)
            })
        },
    );

    // Open Maintenance -> WebDAV Config Sheet and verify the uploaded status summary banner renders.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.select_category(SettingsCategory::Maintenance, cx);
            v.open_webdav_config_sheet(window, cx);
        });
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-webdav-sync-summary"),
            )
            .is_some(),
            "Uploaded WebDAV sync status banner must render in WebDavConfigSheet"
        );
    })
    .unwrap();

    // Now force HTTP 507 failure, mutate config, and advance clock past interval so auto-sync fails.
    backend.fail.store(true, Ordering::SeqCst);
    rt.block_on(async {
        handle
            .bus()
            .set_theme_seed_color(Some(0xFF22_5588))
            .await
            .expect("mutate");
    });
    clock.store(1_760_303_700, Ordering::SeqCst);

    wait_until(
        cx,
        Duration::from_secs(3),
        "WebDAV auto-sync failure status projected",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .runtime()
                    .webdav_sync_status
                    .as_ref()
                    .is_some_and(|st| {
                        st.outcome == WebDavSyncOutcome::Failed
                            && st.consecutive_failures == 1
                            && st.next_retry_at_unix_secs == Some(1_760_304_000)
                    })
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-webdav-sync-error"),
            )
            .is_some(),
            "Failed WebDAV sync status banner must render in WebDavConfigSheet"
        );
    })
    .unwrap();

    // Verify WebDAV History Sheet renders cleanly in en-US too (containing the `-auto` snapshot).
    verve_app::i18n::apply_locale("en-US");
    cx.update_window(window, |_, window, cx| {
        sheet_host.update(cx, |h, cx| h.close(window, cx));
        settings_view.update(cx, |v, cx| {
            v.open_webdav_history_sheet(window, cx);
        });
        let _ = window.draw(cx);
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
fn settings_hotkeys_surface_startup_errors_in_app_conflicts_and_f24_plus_parity(
    cx: &mut TestAppContext,
) {
    use gpui_material::test::TestAppContextExt as _;
    use verve_core::sys::{
        HotkeyAction, HotkeyRegistrationError, HotkeyRegistrationFailureKind, HotkeySpec,
    };

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut handle = rt.block_on(async {
        let manager = ConfigManager::open(dir.path()).expect("open config");
        let syncable = verve_core::config::SyncableConfig {
            hotkeys: verve_core::config::HotkeysConfig {
                enabled: true,
                toggle_window: Some("Ctrl+F13".into()),
                toggle_tun: Some("Ctrl+K".into()),
                ..Default::default()
            },
            ..verve_core::config::SyncableConfig::default()
        };
        manager.save_syncable(&syncable).expect("save syncable");
        AppCoordinator::spawn(
            manager,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session(
                    "settings-hotkeys-startup-feedback",
                ),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    // Simulate a startup hotkey registration failure published into SettingsSlice before window open.
    handle.snapshots().publish_settings(|settings| {
        settings.hotkey_registration_errors = vec![HotkeyRegistrationError {
            action: HotkeyAction::ToggleWindow,
            spec: HotkeySpec::parse("Ctrl+F13").unwrap(),
            kind: HotkeyRegistrationFailureKind::AlreadyRegistered,
            message: "shortcut already registered by another application".into(),
        }];
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = commands.subscribe_toasts();
    let store =
        cx.update(|cx| cx.new(|cx| UiStore::new(snapshots, telemetry, rt.handle().clone(), cx)));

    let (window, host) = {
        let store_c = store.clone();
        let cmds_c = commands.clone();
        let opts = cx.update(|cx| window_options_with_size(1100.0, 1200.0, cx));
        cx.open_material_window(opts, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
            let handle: ShellHandle = shell.read(cx).shell_handle().clone();
            let sheet_host = shell.read(cx).sheet_host().clone();
            let confirm_host = shell.read(cx).confirm_host().clone();
            let modal_host = shell.read(cx).modal_host().clone();
            let settings =
                cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), handle, cx));
            cx.new(|_| SettingsTestHost {
                settings,
                sheet_host,
                confirm_host,
                modal_host,
            })
        })
    };

    // 1. First window open emits a single one-time toast for startup hotkey failures.
    let toast = toast_rx
        .try_recv()
        .expect("AppShell::new must emit a one-time startup hotkey failure toast");
    assert!(
        toast.message.contains("1 global hotkey(s) failed"),
        "unexpected startup toast message: {}",
        toast.message
    );

    // Opening a second AppShell instance in the same App session must NOT repeat the startup toast.
    let (second_window, _) = {
        let store_c = store.clone();
        let cmds_c = commands.clone();
        let opts = cx.update(|cx| window_options_with_size(1100.0, 900.0, cx));
        cx.open_material_window(opts, move |window, cx| {
            cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx))
        })
    };
    assert!(
        toast_rx.try_recv().is_err(),
        "reopening a window must not emit a duplicate startup hotkey failure toast"
    );
    cx.update_window(second_window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();

    // 2. Settings -> General renders the startup error pill on ToggleWindow AND the InAppShortcut
    //    conflict warning pill on ToggleTun (`Ctrl+K`) immediately on open.
    let settings_view = cx.read(|cx| host.read(cx).settings.clone());
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::General, cx));
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-hotkey-error-toggle-window"),
            )
            .is_some(),
            "startup registration error pill must render on ToggleWindow row"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-hotkey-conflict-toggle-tun"),
            )
            .is_some(),
            "InAppShortcut warning pill must render for Ctrl+K on ToggleTun row"
        );
        assert_eq!(
            settings_view
                .read(cx)
                .hotkey_action_error(HotkeyAction::ToggleWindow),
            Some("shortcut already registered by another application")
        );

        // Cancel keeps the system error. A duplicate draft marks both rows before any save.
        settings_view.update(cx, |v, cx| {
            v.start_hotkey_recording(HotkeyAction::ToggleWindow, window, cx);
            v.cancel_hotkey_recording(cx);
            assert!(v.hotkey_action_error(HotkeyAction::ToggleWindow).is_some());
            v.start_hotkey_recording(HotkeyAction::ToggleSystemProxy, window, cx);
            assert!(v.record_hotkey_keystroke(&gpui::Keystroke::parse("ctrl-k").unwrap(), cx));
        });
        let _ = window.draw(cx);
        for id in [
            "settings-hotkey-duplicate-toggle-system-proxy",
            "settings-hotkey-duplicate-toggle-tun",
        ] {
            assert!(gpui_base::test_support::find(window, &[], &ElementId::from(id)).is_some());
        }
        assert!(!settings_view.update(cx, |v, cx| v.save_active_dirty_changes(window, cx)));
        assert!(
            store
                .read(cx)
                .settings()
                .syncable
                .hotkeys
                .toggle_system_proxy
                .is_none()
        );

        // Three equivalent shortcuts and a second independent duplicate group.
        settings_view.update(cx, |v, cx| {
            v.set_hotkey_inputs(
                "Shift+Ctrl+V",
                "Ctrl+Shift+V",
                "ctrl+shift+v",
                "Ctrl++",
                "Ctrl+Plus",
                window,
                cx,
            );
        });
        let _ = window.draw(cx);
        for id in [
            "settings-hotkey-keep-toggle-system-proxy",
            "settings-hotkey-duplicate-cycle-proxy-mode",
        ] {
            assert!(gpui_base::test_support::find(window, &[], &ElementId::from(id)).is_some());
        }
        settings_view.update(cx, |v, cx| {
            v.keep_only_hotkey(HotkeyAction::ToggleSystemProxy, cx);
            assert_eq!(v.hotkey_draft(HotkeyAction::ToggleWindow), "");
            assert_eq!(v.hotkey_draft(HotkeyAction::ToggleTun), "");
            assert_eq!(
                v.hotkey_draft(HotkeyAction::ToggleSystemProxy),
                "Ctrl+Shift+V"
            );
            assert_eq!(v.hotkey_draft(HotkeyAction::CycleProxyMode), "Ctrl++");
            assert_eq!(v.hotkey_draft(HotkeyAction::RestartKernel), "Ctrl+Plus");
            assert!(!v.apply_hotkeys_form(window, cx));
            v.clear_hotkey_draft(HotkeyAction::RestartKernel, cx);
        });
        let _ = window.draw(cx);
        for id in [
            "settings-hotkey-duplicate-toggle-system-proxy",
            "settings-hotkey-duplicate-cycle-proxy-mode",
        ] {
            assert!(gpui_base::test_support::find(window, &[], &ElementId::from(id)).is_none());
        }
        settings_view.update(cx, |v, cx| {
            v.discard_active_dirty_changes(window, cx);
            assert_eq!(v.hotkey_draft(HotkeyAction::ToggleWindow), "Ctrl+F13");
            assert!(!v.has_active_dirty_changes());
        });

        // 3. Updating hotkeys to `Ctrl+F24` and `Ctrl+Plus` validates and saves cleanly.
        settings_view.update(cx, |v, cx| {
            v.set_hotkey_inputs("Ctrl+F24", "Ctrl+Plus", "", "", "", window, cx);
            assert!(
                v.apply_hotkeys_form(window, cx),
                "F24 and Plus bindings must pass form validation and apply"
            );
        });
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "Ctrl+F24 and Ctrl+Plus hotkeys persisted via coordinator",
        |cx| {
            cx.read(|cx| {
                let hk = &store.read(cx).settings().syncable.hotkeys;
                hk.toggle_window.as_deref() == Some("Ctrl+F24")
                    && hk.toggle_system_proxy.as_deref() == Some("Ctrl+Plus")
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
fn maintenance_restore_undo_snapshot_one_click_and_safety_snapshots_sheet(cx: &mut TestAppContext) {
    use verve_core::sync::{
        ArchiveKdfParams, LocalSafetySnapshotKind, create_encrypted_archive_with_params,
    };

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let data_dir = tempfile::tempdir().unwrap();
    let backup_dir = tempfile::tempdir().unwrap();

    // Seed original user state (port 17777).
    {
        let mgr = ConfigManager::open(data_dir.path()).unwrap();
        let orig = verve_core::config::SyncableConfig {
            mixed_port: 17777,
            ..Default::default()
        };
        mgr.save_syncable(&orig).unwrap();
    }

    // Create a local encrypted backup containing port 18888.
    let backup_path = backup_dir.path().join("restore-source.verve-backup");
    {
        let src_dir = tempfile::tempdir().unwrap();
        let src = ConfigManager::open(src_dir.path()).unwrap();
        let cfg = verve_core::config::SyncableConfig {
            mixed_port: 18888,
            ..Default::default()
        };
        src.save_syncable(&cfg).unwrap();
        let (bytes, _) = create_encrypted_archive_with_params(
            &src,
            "pass-undo",
            ArchiveKdfParams::fast_for_tests(),
        )
        .unwrap();
        std::fs::write(&backup_path, bytes).unwrap();
    }

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            ConfigManager::open(data_dir.path()).unwrap(),
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-undo-restore"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
                ..Default::default()
            },
        )
        .unwrap()
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    let (window, host) = {
        use gpui_material::test::TestAppContextExt as _;
        let store_c = store.clone();
        let cmds_c = commands.clone();
        let opts = cx.update(|cx| window_options_with_size(1100.0, 1080.0, cx));
        cx.open_material_window(opts, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
            let handle: ShellHandle = shell.read(cx).shell_handle().clone();
            let sheet_host = shell.read(cx).sheet_host().clone();
            let confirm_host = shell.read(cx).confirm_host().clone();
            let modal_host = shell.read(cx).modal_host().clone();
            let settings =
                cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), handle, cx));
            cx.new(|_| SettingsTestHost {
                settings,
                sheet_host,
                confirm_host,
                modal_host,
            })
        })
    };

    let settings_view = cx.read(|cx| host.read(cx).settings.clone());

    // Initially, Maintenance renders the Local Safety Snapshots row without an Undo Restore button.
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.select_category(SettingsCategory::Maintenance, cx)
        });
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-safety-snapshots-row"),
            )
            .is_some(),
            "Local Safety Snapshots row must render in Maintenance"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-undo-restore-btn"),
            )
            .is_none(),
            "Undo Restore button must not render before any restore"
        );
    })
    .unwrap();

    // Dismissing an inspected archive must not change local data or create an undo entry.
    for (locale, action) in [
        ("zh-CN", "restore-preview-cancel"),
        ("en-US", "restore-preview-confirm"),
    ] {
        verve_app::i18n::apply_locale(locale);
        cx.update_window(window, |_, window, cx| {
            settings_view.update(cx, |v, cx| {
                v.set_local_backup_drafts(
                    "pass-undo",
                    backup_path.to_string_lossy().into_owned(),
                    window,
                    cx,
                );
                assert!(v.request_restore_local_backup(window, cx));
            });
            let _ = window.draw(cx);
        })
        .unwrap();
        wait_until(cx, Duration::from_secs(5), "backup preview ready", |cx| {
            cx.update_window(window, |_, window, cx| {
                let _ = window.draw(cx);
                gpui_base::test_support::find(
                    window,
                    &[],
                    &ElementId::from("restore-preview-confirm"),
                )
                .is_some_and(|item| item.disabled() != Some(true))
            })
            .unwrap()
        });
        assert_eq!(handle.snapshot().settings.syncable.mixed_port, 17777);
        assert!(
            handle
                .snapshot()
                .runtime
                .latest_undo_restore_snapshot
                .is_none()
        );
        cx.update_window(window, |_, window, cx| {
            click_observed_element(window, action, cx);
            let _ = window.draw(cx);
        })
        .unwrap();
        wait_until(cx, Duration::from_secs(5), "preview dismissed", |cx| {
            cx.read(|cx| !host.read(cx).modal_host.read(cx).is_open(cx))
        });
    }

    wait_until(
        cx,
        Duration::from_secs(3),
        "latest_undo_restore_snapshot projected after local restore",
        |cx| {
            cx.read(|cx| {
                let s = store.read(cx);
                s.settings().syncable.mixed_port == 18888
                    && s.runtime()
                        .latest_undo_restore_snapshot
                        .as_ref()
                        .is_some_and(|snap| snap.kind == LocalSafetySnapshotKind::PreRestore)
            })
        },
    );

    // Clicking the one-click Undo Restore button reverts mixed_port back to 17777 and clears the button.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-undo-restore-btn"),
            )
            .is_some(),
            "Undo Restore button must appear after restore"
        );
        click_observed_element(window, "settings-undo-restore-btn", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "Undo Restore reverts mixed_port to 17777 and clears latest_undo_restore_snapshot",
        |cx| {
            cx.read(|cx| {
                let s = store.read(cx);
                s.settings().syncable.mixed_port == 17777
                    && s.runtime().latest_undo_restore_snapshot.is_none()
            })
        },
    );

    // Open Local Safety Snapshots SideSheet in en-US and verify the pre-restore snapshot renders.
    verve_app::i18n::apply_locale("en-US");
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-undo-restore-btn"),
            )
            .is_none(),
            "Undo Restore button must clear once undone"
        );
        click_observed_element(window, "settings-safety-snapshots-open-sheet", cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "LocalSafetySnapshotsSheet loads snapshot row",
        |cx| {
            cx.update_window(window, |_, window, cx| {
                let _ = window.draw(cx);
                gpui_base::test_support::find(
                    window,
                    &[],
                    &ElementId::from("safety-snapshot-restore-0"),
                )
                .is_some()
            })
            .unwrap()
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
fn kernel_geodata_stopped_button_auto_update_choice_tile_and_pending_banner(
    cx: &mut TestAppContext,
) {
    use verve_core::{GEO_GEOSITE_DAT, pending_geo_path};

    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    // Stage a valid `.pending` GeoData file so `RuntimeSlice::geo_data` starts in `PendingRestart`.
    std::fs::write(
        pending_geo_path(&cfg_mgr.runtime_dir(), &GEO_GEOSITE_DAT),
        b"\x0A\x05hello",
    )
    .unwrap();

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("settings-geodata-ui"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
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

    let (window, host) = {
        use gpui_material::test::TestAppContextExt as _;
        let store_c = store.clone();
        let cmds_c = commands.clone();
        let opts = cx.update(|cx| window_options_with_size(1100.0, 1080.0, cx));
        cx.open_material_window(opts, move |window, cx| {
            let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
            let handle: ShellHandle = shell.read(cx).shell_handle().clone();
            let sheet_host = shell.read(cx).sheet_host().clone();
            let confirm_host = shell.read(cx).confirm_host().clone();
            let modal_host = shell.read(cx).modal_host().clone();
            let settings =
                cx.new(|cx| SettingsView::new(store_c.clone(), cmds_c.clone(), handle, cx));
            cx.new(|_| SettingsTestHost {
                settings,
                sheet_host,
                confirm_host,
                modal_host,
            })
        })
    };

    let settings_view = cx.read(|cx| host.read(cx).settings.clone());
    let geo_off_option =
        ElementId::from((ElementId::from("settings-geo-auto-update-interval"), "0"));

    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Kernel, cx));
        let _ = window.draw(cx);

        // 1. Update GeoData button is enabled even while kernel is stopped.
        let geo_btn =
            gpui_base::test_support::find(window, &[], &ElementId::from("settings-update-geodata"))
                .expect("settings-update-geodata button must render");
        assert_ne!(
            geo_btn.disabled(),
            Some(true),
            "Update GeoData button must remain enabled even when kernel is stopped"
        );

        // 2. Pending restart banner renders when `.pending` GeoData updates are staged.
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-geodata-pending-restart"),
            )
            .is_some(),
            "Pending restart banner must render when staged .pending GeoData updates exist"
        );

        // 3. Scroll down so Runtime & Maintenance sits inside the 1080px viewport,
        // then open GeoData Auto-Update ChoiceTile menu and switch to Off (0 days).
        window.dispatch_event(
            ScrollEvent {
                position: point(px(550.0), px(540.0)),
                delta: ScrollDelta::Pixels(point(px(0.0), px(-1200.0))),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        let _ = window.draw(cx);
        click_observed_element(window, "settings-geo-auto-update-interval", cx);
        let _ = window.draw(cx);
        click_observed_element(window, geo_off_option, cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "geo_auto_update_interval_days persisted as 0",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .settings()
                    .syncable
                    .geo_auto_update_interval_days
                    == 0
            })
        },
    );

    verve_app::i18n::apply_locale("en-US");
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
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
