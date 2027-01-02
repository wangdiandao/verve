//! Headless `#[gpui::test]` and unit integration coverage for Wave 2 `verve-app` edge-case
//! hardening:
//! 1. Deferred crash-notice acknowledgement (never swallowed by `silent_start`).
//! 2. Unsaved-changes `before_close` guards for routes, proxy groups, profiles, settings,
//!    sheet replacement, tray quit, and starter template overwrite.
//! 3. OverrideWorkbenchSheet remote raw YAML warning, large-doc soft-wrap guard, and external
//!    disk modification detection + reload.
//! 4. Proxies nested leaf resolution, `URLTest`/`Fallback`/`Smart` pinning, built-in proxy
//!    probe suppression, `GLOBAL -> REJECT` danger banner, `!kernel_running` test disable,
//!    hidden-group `focus_group` reveal, and provider pagination.

use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, ElementId, Entity, IntoElement, ParentElement, Render, TestAppContext, div,
};
use gpui_material::MaterialRoot;
use gpui_material::test::TestAppContextExt as _;
use verve_app::bridge::proxy_groups::{GlobalModeSafetyIssue, global_mode_safety_issue};
use verve_app::crash::{find_unreported_crash, write_crash_record};
use verve_app::features::profiles::{OverrideWorkbenchSheet, OverrideWorkbenchTab};
use verve_app::features::proxies::providers_sheet::PROVIDER_NODES_PAGE_SIZE;
use verve_app::features::proxies::{
    ProxyProvidersSheet, is_group_clickable, is_group_fixed, is_group_pinnable,
};
use verve_app::shell::AppDataDir;
use verve_app::{
    AppShell, CommandDispatcher, PendingCrashNotice, RouteId, SideSheetSpec, TelemetrySource,
    TrayController, UiStore, default_main_window_options,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::{ConfigManager, ProfileEntry, ProfileSource};
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyMode, ProxyNode,
    ProxyProviderInfo, ProxyTopology, RuleSnapshot, TelemetryKind, TelemetryStream,
};
use verve_core::sys::{HeadlessTrayBackend, InMemorySystemProxyBackend, TrayAction};
use verve_core::{AppCoordinator, CoordinatorConfig};
use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

static LOCALE_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct HardeningKernel {
    select_calls: Arc<Mutex<Vec<(String, String)>>>,
}

impl ProxyKernel for HardeningKernel {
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

    async fn select_proxy(&self, group: &str, name: &str) -> Result<(), KernelError> {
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

struct DummyDirtySheet {
    dirty: Arc<AtomicBool>,
}

impl Render for DummyDirtySheet {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl IntoElement {
        let _ = &self.dirty;
        div().child("Dirty sheet body")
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
        assert!(Instant::now() < deadline, "timed out waiting for: {label}");
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn element_exists(window: &mut gpui::Window, id: &str) -> bool {
    gpui_base::test_support::find(window, &[], &ElementId::from(id.to_owned())).is_some()
}

#[gpui::test]
fn crash_notice_ack_is_deferred_until_banner_renders_in_window(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    write_crash_record(&cfg_mgr.logs_dir(), 1_796_293_230, "boom\n").expect("crash record");

    // Boot discovery does NOT write runtime/crash-notice.ack (protects silent_start).
    let notice = find_unreported_crash(dir.path()).expect("unreported crash");
    assert!(
        !dir.path().join("runtime").join("crash-notice.ack").exists(),
        "finding crash at boot must not prematurely write crash-notice.ack"
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(HardeningKernel::default()),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-deferred-ack"),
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
        cx.set_global(AppDataDir(dir.path().to_path_buf()));
        cx.set_global(PendingCrashNotice(Some(notice)));
    });

    let telemetry: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let snapshots = Arc::clone(handle.snapshots());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store =
        cx.update(|cx| cx.new(|cx| UiStore::new(snapshots, telemetry, rt.handle().clone(), cx)));

    let opts = cx.read(default_main_window_options);
    let (window, _shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store, commands, window, cx))
    });

    // Once the window actually draws the crash notice banner, crash-notice.ack IS written.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(element_exists(window, "shell-crash-notice-banner"));
    })
    .unwrap();
    assert!(
        dir.path().join("runtime").join("crash-notice.ack").exists(),
        "rendering the crash notice banner must write crash-notice.ack"
    );
    assert!(find_unreported_crash(dir.path()).is_none());

    let _ = cx.update_window(window, |_, window, _| window.remove_window());
    cx.run_until_parked();
    rt.block_on(async { handle.shutdown().await.unwrap() });
}

#[gpui::test]
fn dirty_sheet_before_close_guards_navigate_replace_and_tray_quit(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(HardeningKernel::default()),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-before-close-paths"),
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
    let telemetry: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store =
        cx.update(|cx| cx.new(|cx| UiStore::new(snapshots, telemetry, rt.handle().clone(), cx)));

    let quit_called = Rc::new(AtomicBool::new(false));
    let quit_called_c = Rc::clone(&quit_called);
    let (tray_tx, tray_rx) = tokio::sync::mpsc::unbounded_channel();
    let tray_backend = Box::new(HeadlessTrayBackend::with_sender(tray_tx));
    let open_store = store.clone();
    let open_cmds = commands.clone();
    let open_window = Rc::new(move |cx: &mut gpui::App| {
        let opts = default_main_window_options(cx);
        let store = open_store.clone();
        let commands = open_cmds.clone();
        MaterialRoot::open_window(opts, cx, move |window, cx| {
            cx.new(|cx| AppShell::new(store, commands, window, cx))
        })
    });
    let tray = cx.update(|cx| {
        cx.new(|cx| {
            TrayController::new(
                tray_backend,
                tray_rx,
                store.clone(),
                commands.clone(),
                open_window,
                Some(Rc::new(move |_| {
                    quit_called_c.store(true, Ordering::SeqCst);
                })),
                cx,
            )
        })
    });

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });
    cx.update(|cx| {
        tray.update(cx, |ctrl, cx| ctrl.attach_window(window, cx));
    });

    let dirty = Arc::new(AtomicBool::new(true));

    // A draft survives category switches and cancelled navigation, even when hidden.
    cx.update_window(window, |_, window, cx| {
        use verve_app::features::settings::SettingsCategory;
        shell.update(cx, |s, cx| {
            s.navigate_to_settings_category(SettingsCategory::Network, window, cx)
        });
        let settings = shell.read(cx).active_settings_view().unwrap();
        settings.update(cx, |v, cx| v.set_mixed_port_draft("8123", window, cx));
        shell.update(cx, |s, cx| {
            s.navigate_to_settings_category(SettingsCategory::Kernel, window, cx)
        });
        assert!(!settings.read(cx).has_active_dirty_changes());
        assert!(!shell.read(cx).confirm_host().read(cx).is_open(cx));
        shell.update(cx, |s, cx| s.navigate_to_profile("p1", window, cx));
        assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));
        assert_eq!(shell.read(cx).active_route(), RouteId::Settings);
        shell
            .read(cx)
            .shell_handle()
            .clone()
            .close_confirm(window, cx);
        shell.update(cx, |s, cx| {
            s.navigate_to_settings_category(SettingsCategory::Network, window, cx)
        });
        assert!(settings.read(cx).has_active_dirty_changes());
        settings.update(cx, |v, cx| v.discard_active_dirty_changes(window, cx));
        shell.update(cx, |s, cx| s.navigate(RouteId::Overview, window, cx));
        assert_eq!(shell.read(cx).active_route(), RouteId::Overview);
    })
    .unwrap();
    cx.run_until_parked();

    // Open a dirty sheet with a standard before_close guard.
    cx.update_window(window, |_, window, cx| {
        let sh = shell.read(cx).shell_handle().clone();
        let body = cx.new(|_| DummyDirtySheet {
            dirty: Arc::clone(&dirty),
        });
        let guard_dirty = Arc::clone(&dirty);
        let guard_sh = sh.clone();
        sh.open_sheet(
            SideSheetSpec::new("Dirty Editor", body.into()).before_close(move |window, cx| {
                if !guard_dirty.load(Ordering::SeqCst) {
                    return true;
                }
                guard_sh.confirm_discard_unsaved_sheet(window, cx);
                false
            }),
            window,
            cx,
        );
        assert!(shell.read(cx).sheet_host().read(cx).is_open(cx));

        // 1. AppShell::navigate must be intercepted while dirty.
        shell.update(cx, |s, cx| s.navigate(RouteId::Proxies, window, cx));
        assert_eq!(shell.read(cx).active_route(), RouteId::Overview);
        assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));

        // Cancelling the confirm dialog keeps us on Overview with sheet open.
        sh.close_confirm(window, cx);
        assert!(shell.read(cx).sheet_host().read(cx).is_open(cx));

        // 2. AppShell::navigate_to_proxy_group must be intercepted while dirty.
        shell.update(cx, |s, cx| {
            s.navigate_to_proxy_group("Proxy", window, cx);
        });
        assert_eq!(shell.read(cx).active_route(), RouteId::Overview);
        assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));
        sh.close_confirm(window, cx);

        // Deep links and settings shortcuts must consult the same guard before mounting.
        shell.update(cx, |s, cx| s.navigate_to_profile("profile-id", window, cx));
        assert_eq!(shell.read(cx).active_route(), RouteId::Overview);
        assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));
        assert!(shell.read(cx).active_profiles_view().is_none());
        sh.close_confirm(window, cx);

        shell.update(cx, |s, cx| {
            s.navigate_to_settings_category(
                verve_app::features::settings::SettingsCategory::Kernel,
                window,
                cx,
            );
        });
        assert_eq!(shell.read(cx).active_route(), RouteId::Overview);
        assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));
        assert!(shell.read(cx).active_settings_view().is_none());
        sh.close_confirm(window, cx);

        // 3. SideSheetHost::open replacing an already-open dirty sheet must be intercepted.
        let replacement = cx.new(|_| DummyDirtySheet {
            dirty: Arc::new(AtomicBool::new(false)),
        });
        sh.open_sheet(
            SideSheetSpec::new("Replacement", replacement.into()),
            window,
            cx,
        );
        assert!(shell.read(cx).confirm_host().read(cx).is_open(cx));
        sh.close_confirm(window, cx);
    })
    .unwrap();
    cx.run_until_parked();

    // 4. TrayController::perform_quit must be intercepted when a dirty sheet is open.
    cx.update(|cx| {
        tray.update(cx, |ctrl, cx| ctrl.handle_action(TrayAction::Quit, cx));
    });
    cx.run_until_parked();
    assert!(
        !quit_called.load(Ordering::SeqCst),
        "tray quit must not exit while a dirty sheet intercepts before_close"
    );
    assert!(cx.read(|cx| shell.read(cx).confirm_host().read(cx).is_open(cx)));

    // Confirming discard (closing the sheet) completes the deferred quit cleanly.
    cx.update_window(window, |_, window, cx| {
        let sh = shell.read(cx).shell_handle().clone();
        sh.close_sheet(window, cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "deferred tray quit finishes",
        |_| quit_called.load(Ordering::SeqCst),
    );
    drop(handle);
}

#[gpui::test]
fn workbench_guards_template_large_doc_wrap_remote_warning_and_external_mtime(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(HardeningKernel::default()),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-workbench-hardening"),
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
                "local-wb",
                "Local Workbench",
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
        verve_editor::init(cx);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(Arc::clone(&snapshots), telemetry, rt.handle().clone(), cx))
    });

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    let sheet: Entity<OverrideWorkbenchSheet> = cx
        .update_window(window, |_, window, cx| {
            let sh = shell.read(cx).shell_handle().clone();
            let s = cx.new(|cx| {
                OverrideWorkbenchSheet::for_profile(
                    profile.id.clone(),
                    profile.name.clone(),
                    OverrideWorkbenchTab::Merge,
                    store.clone(),
                    commands.clone(),
                    window,
                    cx,
                )
                .with_shell(sh.clone())
            });
            sh.open_sheet(
                SideSheetSpec::new("Workbench", s.clone().into()),
                window,
                cx,
            );
            s
        })
        .unwrap();

    wait_until(cx, Duration::from_secs(3), "merge tab loads", |cx| {
        !cx.read_entity(&sheet, |s, _| s.is_loading())
    });

    // 5. apply_starter_template prompts when buffer is dirty instead of silently overwriting.
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.set_editor_text(
                "prepend-rules:\n  - DOMAIN,custom.test,DIRECT\n",
                window,
                cx,
            );
        });
        assert!(sheet.read(cx).is_dirty(cx));
        let _ = window.draw(cx);
        assert!(
            element_exists(window, "workbench-dirty-badge"),
            "dirty indicator badge must render in toolbar"
        );

        sheet.update(cx, |s, cx| s.apply_starter_template(window, cx));
        assert!(
            shell.read(cx).confirm_host().read(cx).is_open(cx),
            "applying template over dirty buffer must open confirmation dialog"
        );
        assert!(sheet.read(cx).editor_text(cx).contains("custom.test"));
        let sh = shell.read(cx).shell_handle().clone();
        sh.close_confirm(window, cx);
    })
    .unwrap();

    // Large document disables soft_wrap cleanly.
    let large_yaml = "  - DOMAIN-SUFFIX,example.com,DIRECT\n".repeat(3_000);
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.set_editor_text(large_yaml.clone(), window, cx);
            assert!(s.is_large_document(cx));
            s.toggle_soft_wrap(window, cx);
            assert!(
                !s.is_soft_wrap(),
                "soft wrap must stay disabled on large docs"
            );
        });
    })
    .unwrap();

    // External disk modification detection on RawYaml tab.
    let raw_sheet = cx
        .update_window(window, |_, window, cx| {
            let sh = shell.read(cx).shell_handle().clone();
            sh.close_sheet(window, cx);
            let s = cx.new(|cx| {
                OverrideWorkbenchSheet::for_profile(
                    profile.id.clone(),
                    profile.name.clone(),
                    OverrideWorkbenchTab::RawYaml,
                    store.clone(),
                    commands.clone(),
                    window,
                    cx,
                )
                .with_shell(sh.clone())
            });
            sh.open_sheet(SideSheetSpec::new("Raw", s.clone().into()), window, cx);
            s
        })
        .unwrap();

    wait_until(cx, Duration::from_secs(3), "raw tab loads", |cx| {
        !cx.read_entity(&raw_sheet, |s, _| s.is_loading())
    });

    // Externally touch the file on disk with a newer mtime.
    let raw_path = rt.block_on(async {
        handle
            .bus()
            .resolve_override_file_path(verve_core::OverrideTarget::ProfileRaw(profile.id.clone()))
            .await
            .unwrap()
    });
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(
        &raw_path,
        "mixed-port: 7897\n# edited externally\nproxies: []\nrules:\n  - MATCH,DIRECT\n",
    )
    .expect("external edit");

    cx.update_window(window, |_, window, cx| {
        assert!(raw_sheet.read(cx).has_external_disk_modification());
        raw_sheet.update(cx, |s, cx| s.save_and_apply(window, cx));
        assert!(
            shell.read(cx).confirm_host().read(cx).is_open(cx),
            "saving over externally modified file must ask confirmation"
        );
        let sh = shell.read(cx).shell_handle().clone();
        sh.close_confirm(window, cx);
        raw_sheet.update(cx, |s, cx| s.reload_from_disk(window, cx));
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "reload from disk finishes",
        |cx| !cx.read_entity(&raw_sheet, |s, _| s.is_loading()),
    );
    assert!(
        cx.read_entity(&raw_sheet, |s, cx| s.editor_text(cx))
            .contains("# edited externally")
    );

    // Remote profile RawYaml banner check.
    snapshots.publish_profiles(|p| {
        p.profiles.push(ProfileEntry {
            id: "remote-1".into(),
            name: "Remote Sub".into(),
            file_name: "remote-1.yaml".into(),
            source: ProfileSource::Remote {
                url: "https://example.com/sub.yaml".into(),
                update_interval_mins: None,
                use_proxy: false,
                user_agent: None,
                timeout_secs: None,
                accept_invalid_certs: false,
            },
            merge_file_name: None,
            script_file_name: None,
        });
    });
    wait_until(
        cx,
        Duration::from_secs(3),
        "UiStore syncs remote-1 profile",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .profiles()
                    .profiles
                    .iter()
                    .any(|p| p.id == "remote-1")
            })
        },
    );
    cx.update_window(window, |_, window, cx| {
        let remote_sheet = cx.new(|cx| {
            OverrideWorkbenchSheet::for_profile(
                "remote-1".into(),
                "Remote Sub".into(),
                OverrideWorkbenchTab::RawYaml,
                store.clone(),
                commands.clone(),
                window,
                cx,
            )
        });
        assert!(remote_sheet.read(cx).is_remote_raw_yaml(cx));
    })
    .unwrap();

    let _ = cx.update_window(window, |_, window, _| window.remove_window());
    cx.run_until_parked();
    rt.block_on(async { handle.shutdown().await.unwrap() });
}

#[gpui::test]
fn proxies_hardening_hidden_reveal_reject_banner_pinning_and_provider_pagination(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    assert!(is_group_pinnable(&ProxyGroupKind::UrlTest));
    assert!(is_group_pinnable(&ProxyGroupKind::Fallback));
    assert!(is_group_pinnable(&ProxyGroupKind::Smart));
    assert!(is_group_clickable(&ProxyGroupKind::Smart));
    assert!(!is_group_clickable(&ProxyGroupKind::LoadBalance));

    let smart_pinned = ProxyGroup {
        name: "SmartGrp".into(),
        kind: ProxyGroupKind::Smart,
        now: Some("HK-01".into()),
        fixed: Some("HK-01".into()),
        all: vec!["HK-01".into()],
        hidden: false,
        test_url: None,
    };
    assert!(is_group_fixed(&smart_pinned));

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(HardeningKernel::default()),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-proxies-hardening"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let snapshots = Arc::clone(handle.snapshots());
    snapshots.publish_runtime(|r| {
        r.kernel_running = false;
        r.proxy_mode = ProxyMode::Rule;
    });
    snapshots.publish_proxies(|p| {
        p.nodes.insert(
            "HK-01".into(),
            ProxyNode {
                name: "HK-01".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(35),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        p.groups = vec![
            ProxyGroup {
                name: "Main".into(),
                kind: ProxyGroupKind::Select,
                now: Some("Auto".into()),
                fixed: None,
                all: vec!["Auto".into(), "DIRECT".into(), "REJECT".into()],
                hidden: false,
                test_url: None,
            },
            ProxyGroup {
                name: "Auto".into(),
                kind: ProxyGroupKind::Smart,
                now: Some("HK-01".into()),
                fixed: None,
                all: vec!["HK-01".into()],
                hidden: true,
                test_url: None,
            },
            ProxyGroup {
                name: "GLOBAL".into(),
                kind: ProxyGroupKind::Select,
                now: Some("REJECT-DROP".into()),
                fixed: None,
                all: vec!["Main".into(), "REJECT-DROP".into()],
                hidden: false,
                test_url: None,
            },
        ];
        p.providers = vec![ProxyProviderInfo {
            name: "BigProvider".into(),
            vehicle_type: "HTTP".into(),
            updated_at: None,
            proxies: (0..250).map(|i| format!("node-{i}")).collect(),
            subscription_upload: None,
            subscription_download: None,
            subscription_total: None,
            subscription_expire: None,
        }];
    });

    assert_eq!(
        global_mode_safety_issue(ProxyMode::Global, &snapshots.snapshot().proxies.groups),
        Some(GlobalModeSafetyIssue::Reject)
    );

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let telemetry: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(Arc::clone(&snapshots), telemetry, rt.handle().clone(), cx))
    });

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    // Navigate to Proxies and test hidden group reveal + built-in probe suppression.
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| s.navigate(RouteId::Proxies, window, cx));
        let _ = window.draw(cx);
        let proxies_view = shell.read(cx).active_proxies_view().expect("proxies view");
        assert!(!proxies_view.read(cx).show_hidden_groups());

        // Focusing a hidden group in Rule mode auto-reveals hidden groups.
        let focused = proxies_view.update(cx, |v, cx| v.focus_group("Auto", window, cx));
        assert!(focused);
        assert!(proxies_view.read(cx).show_hidden_groups());
        let _ = window.draw(cx);

        // Built-in proxies (DIRECT at member_idx 1, REJECT at member_idx 2) must NOT have probe badges.
        assert!(element_exists(window, "proxy-probe-0-0")); // Auto -> HK-01 (non-builtin)
        assert!(!element_exists(window, "proxy-probe-0-1")); // DIRECT
        assert!(!element_exists(window, "proxy-probe-0-2")); // REJECT

        // Open providers sheet and verify pagination caps initial rendered nodes.
        let prov_sheet: Entity<ProxyProvidersSheet> =
            proxies_view.update(cx, |v, cx| v.open_providers_sheet(window, cx));
        prov_sheet.update(cx, |s, cx| s.toggle_provider_expanded("BigProvider", cx));
        assert_eq!(
            prov_sheet.read(cx).visible_node_limit("BigProvider"),
            PROVIDER_NODES_PAGE_SIZE
        );
        let _ = window.draw(cx);
        assert!(element_exists(window, "proxy-provider-node-0-0"));
        assert!(!element_exists(window, "proxy-provider-node-0-100"));
        assert!(element_exists(window, "proxy-provider-more-0"));
    })
    .unwrap();

    // Switching to Global mode: focusing non-GLOBAL group returns false, and REJECT danger banner renders.
    snapshots.publish_runtime(|r| r.proxy_mode = ProxyMode::Global);
    wait_until(
        cx,
        Duration::from_secs(3),
        "UiStore syncs Global proxy mode",
        |cx| cx.read(|cx| store.read(cx).runtime().proxy_mode == ProxyMode::Global),
    );
    cx.update_window(window, |_, window, cx| {
        let proxies_view = shell.read(cx).active_proxies_view().expect("proxies view");
        assert!(!proxies_view.update(cx, |v, cx| v.focus_group("Main", window, cx)));
        let _ = window.draw(cx);
        assert!(element_exists(window, "proxies-global-direct-banner"));
    })
    .unwrap();

    let _ = cx.update_window(window, |_, window, _| window.remove_window());
    cx.run_until_parked();
    rt.block_on(async { handle.shutdown().await.unwrap() });
}
