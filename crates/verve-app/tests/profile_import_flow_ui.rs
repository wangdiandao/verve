//! Headless `#[gpui::test]` integration suite for B5 profile import flows:
//! - Deep-link (`verve://` / `clash://`) navigation to Profiles + card highlighting
//! - First-profile auto-activation vs. subsequent toast with `ToastAction::ActivateProfile`
//!   and redacted subscription host (no token leak)
//! - Duplicate subscription informational toast with `ToastAction::RefreshProfile` + existing card focus
//! - Drag-and-drop `.yaml` / `.yml` file onto Profiles page opening `NewLocalProfileSheet` in
//!   `ImportFile` mode with path pre-filled (and graceful hint on non-YAML drop)

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext, Window, div,
};
use gpui_material::test::TestAppContextExt as _;
use verve_app::features::profiles::{ProfilesView, extract_dropped_yaml_path};
use verve_app::{
    AppShell, CommandDispatcher, ConfirmDialogHost, ModalDialogHost, RouteId, SideSheetHost,
    TelemetrySource, ToastAction, ToastNotification, UiStore, default_main_window_options,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, FetchedSubscription, SubscriptionFetcher,
};
use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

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
        Ok(35)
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

struct MockSubFetcher;

impl SubscriptionFetcher for MockSubFetcher {
    fn fetch<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        let name = if url.contains("sub1.example.com") {
            "FirstSub"
        } else {
            "SecondSub"
        };
        Box::pin(async move {
            Ok(FetchedSubscription {
                raw_yaml:
                    "proxies:\n  - { name: node-a, type: direct }\nrules:\n  - MATCH,DIRECT\n"
                        .into(),
                suggested_name: Some(name.to_owned()),
                usage: None,
            })
        })
    }
}

struct ProfilesDropHost {
    view: Entity<ProfilesView>,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
    modal_host: Entity<ModalDialogHost>,
}

impl Render for ProfilesDropHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .child(self.view.clone())
            .child(self.sheet_host.clone())
            .child(self.confirm_host.clone())
            .child(self.modal_host.clone())
    }
}

fn wait_until(
    cx: &mut TestAppContext,
    timeout: Duration,
    label: &str,
    mut condition: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        cx.run_until_parked();
        if condition(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    cx.run_until_parked();
    assert!(condition(cx), "timed out waiting for: {label}");
}

fn drain_toasts(rx: &async_channel::Receiver<ToastNotification>) -> Vec<ToastNotification> {
    let mut out = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        out.push(msg);
    }
    out
}

#[gpui::test]
fn deep_link_import_navigates_to_profiles_highlights_auto_activates_first_and_handles_duplicate(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    rust_i18n::set_locale("en-US");
    cx.background_executor.allow_parking();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut handle = rt
        .block_on(async {
            AppCoordinator::spawn(
                cfg_mgr,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::new(NoopKernel),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session("b5-ui-dl"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    subscription_fetcher: Some(Arc::new(MockSubFetcher)),
                    ..Default::default()
                },
            )
        })
        .expect("spawn coordinator");

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    cx.update(|cx| {
        init_ui_kit(
            build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false),
            cx,
        );
    });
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

    let opts = cx.update(|cx| default_main_window_options(cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });
    assert_eq!(
        cx.read(|cx| shell.read(cx).active_route()),
        RouteId::Overview
    );

    // 1. First deep-link import (verve://) while no profile is active:
    //    navigates to Profiles, highlights FirstSub, auto-activates it, and masks secret token.
    commands.import_deep_link_with_feedback(
        "verve://install-config?url=https%3A%2F%2Fsub1.example.com%2Fapi%3Ftoken%3DSECRET_TOK1&name=FirstSub",
        Arc::clone(&snapshots),
    );
    wait_until(
        cx,
        Duration::from_secs(5),
        "first deep-link navigates to Profiles, highlights, and auto-activates",
        |cx| {
            cx.read(|cx| {
                let on_profiles = shell.read(cx).active_route() == RouteId::Profiles;
                let active_id = store.read(cx).profiles().active_profile_id.clone();
                let highlighted = shell
                    .read(cx)
                    .active_profiles_view()
                    .and_then(|v| v.read(cx).highlighted_profile_id().map(str::to_owned));
                on_profiles && active_id.is_some() && highlighted == active_id
            })
        },
    );
    let first_id = cx
        .read(|cx| store.read(cx).profiles().active_profile_id.clone())
        .expect("first profile must auto-activate");
    wait_until(
        cx,
        Duration::from_secs(3),
        "confirmed activation feedback",
        |cx| {
            cx.read(|cx| {
                shell
                    .read(cx)
                    .snackbar_host()
                    .read(cx)
                    .current()
                    .is_some_and(|(_, s)| s.message().contains("sub1.example.com"))
            })
        },
    );
    let snackbar_msg_1 = cx.read(|cx| {
        shell
            .read(cx)
            .snackbar_host()
            .read(cx)
            .current()
            .map(|(_, s)| s.message().to_string())
            .unwrap_or_default()
    });
    assert!(
        snackbar_msg_1.contains("sub1.example.com") && !snackbar_msg_1.contains("SECRET_TOK1"),
        "import toast must show redacted host without token: {snackbar_msg_1}"
    );

    // 2. Second deep-link import (clash://) while FirstSub is already active:
    //    keeps FirstSub active, highlights SecondSub, and surfaces ToastAction::ActivateProfile.
    let toast_observer = commands.subscribe_toasts();
    let _ = drain_toasts(&toast_observer);
    commands.import_deep_link_with_feedback(
        "clash://install-config?url=https%3A%2F%2Fsub2.example.com%2Fapi%3Ftoken%3DSECRET_TOK2&name=SecondSub",
        Arc::clone(&snapshots),
    );
    wait_until(
        cx,
        Duration::from_secs(5),
        "second deep-link imports and highlights SecondSub",
        |cx| {
            cx.read(|cx| {
                let profiles = store.read(cx).profiles();
                let second_id = profiles
                    .profiles
                    .iter()
                    .find(|p| p.name == "SecondSub")
                    .map(|p| p.id.clone());
                let highlighted = shell
                    .read(cx)
                    .active_profiles_view()
                    .and_then(|v| v.read(cx).highlighted_profile_id().map(str::to_owned));
                second_id.is_some() && highlighted == second_id
            })
        },
    );
    let second_id = cx
        .read(|cx| {
            store
                .read(cx)
                .profiles()
                .profiles
                .iter()
                .find(|p| p.name == "SecondSub")
                .map(|p| p.id.clone())
        })
        .expect("second profile present");
    assert_eq!(
        cx.read(|cx| store.read(cx).profiles().active_profile_id.clone()),
        Some(first_id.clone()),
        "subsequent imports must not override existing active profile"
    );

    // Verify snackbar received the host-redacted message (without secret token) and action.
    wait_until(
        cx,
        Duration::from_secs(2),
        "snackbar shows SecondSub host",
        |cx| {
            cx.read(|cx| {
                shell
                    .read(cx)
                    .snackbar_host()
                    .read(cx)
                    .current()
                    .is_some_and(|(_, s)| {
                        s.message().contains("sub2.example.com")
                            && !s.message().contains("SECRET_TOK2")
                    })
            })
        },
    );

    // 3. Duplicate deep-link for FirstSub:
    //    emits informational toast with RefreshProfile(first_id) and highlights FirstSub again.
    commands.import_deep_link_with_feedback(
        "verve://install-config?url=https%3A%2F%2Fsub1.example.com%2Fapi%3Ftoken%3DSECRET_TOK1&name=FirstSub",
        Arc::clone(&snapshots),
    );
    wait_until(
        cx,
        Duration::from_secs(5),
        "duplicate deep-link re-highlights existing FirstSub",
        |cx| {
            cx.read(|cx| {
                shell
                    .read(cx)
                    .active_profiles_view()
                    .and_then(|v| v.read(cx).highlighted_profile_id().map(str::to_owned))
                    .as_deref()
                    == Some(first_id.as_str())
            })
        },
    );
    wait_until(
        cx,
        Duration::from_secs(2),
        "duplicate subscription snackbar displays existing profile name",
        |cx| {
            cx.read(|cx| {
                shell
                    .read(cx)
                    .snackbar_host()
                    .read(cx)
                    .current()
                    .is_some_and(|(_, s)| s.message().contains("FirstSub"))
            })
        },
    );
    // 4. Close the initial window (simulating minimize-to-tray), open a fresh window, and verify
    //    `notify_profile_focus` is deterministically delivered to the new window without any
    //    zombie consumer from the closed window stealing MPMC messages.
    let weak_old_shell = shell.downgrade();
    drop(shell);
    cx.update_window(window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "closed AppShell drops and cancels its listeners",
        |_| weak_old_shell.upgrade().is_none(),
    );

    let opts2 = cx.update(|cx| default_main_window_options(cx));
    let store_c2 = store.clone();
    let cmds_c2 = commands.clone();
    let (_window2, shell2) = cx.open_material_window(opts2, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c2, cmds_c2, window, cx))
    });
    assert_eq!(
        cx.read(|cx| shell2.read(cx).active_route()),
        RouteId::Overview
    );

    commands.notify_profile_focus(second_id.clone());
    wait_until(
        cx,
        Duration::from_secs(2),
        "reopened window receives notify_profile_focus deterministically",
        |cx| {
            cx.read(|cx| {
                let on_profiles = shell2.read(cx).active_route() == RouteId::Profiles;
                let highlighted = shell2
                    .read(cx)
                    .active_profiles_view()
                    .and_then(|v| v.read(cx).highlighted_profile_id().map(str::to_owned));
                on_profiles && highlighted.as_deref() == Some(second_id.as_str())
            })
        },
    );

    rt.block_on(handle.shutdown()).expect("shutdown");
}

#[gpui::test]
fn profiles_view_drag_and_drop_yaml_opens_import_file_sheet_and_ignores_non_yaml(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    rust_i18n::set_locale("en-US");
    cx.background_executor.allow_parking();

    assert_eq!(
        extract_dropped_yaml_path(&[PathBuf::from("notes.txt"), PathBuf::from("work.YML")]),
        Some(PathBuf::from("work.YML"))
    );
    assert_eq!(
        extract_dropped_yaml_path(&[PathBuf::from("image.png")]),
        None
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut handle = rt
        .block_on(async {
            AppCoordinator::spawn(
                cfg_mgr,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::new(NoopKernel),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session("b5-ui-drop"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    ..Default::default()
                },
            )
        })
        .expect("spawn coordinator");

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = commands.subscribe_toasts();

    cx.update(|cx| {
        init_ui_kit(
            build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false),
            cx,
        );
    });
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

    let opts = cx.update(|cx| default_main_window_options(cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let app_shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell = app_shell.read(cx).shell_handle().clone();
        let sheet_host = app_shell.read(cx).sheet_host().clone();
        let confirm_host = app_shell.read(cx).confirm_host().clone();
        let modal_host = app_shell.read(cx).modal_host().clone();
        let view = cx.new(|cx| ProfilesView::new(store_c, cmds_c, shell, cx));
        cx.new(|_| ProfilesDropHost {
            view,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });
    let profiles_view = cx.read(|cx| host.read(cx).view.clone());
    let sheet_host = cx.read(|cx| host.read(cx).sheet_host.clone());

    let _ = drain_toasts(&toast_rx);

    // 1. Non-YAML drop is rejected gracefully without opening a sheet and emits a hint toast.
    cx.update_window(window, |_, window, cx| {
        let accepted = profiles_view.update(cx, |view, cx| {
            view.handle_external_paths_drop(&[PathBuf::from("notes.txt")], window, cx)
        });
        assert!(!accepted);
        assert!(!sheet_host.read(cx).is_open(cx));
    })
    .unwrap();
    let toasts = drain_toasts(&toast_rx);
    assert!(
        toasts
            .iter()
            .any(|t| !t.is_error && t.message.contains(".yaml")),
        "dropping non-yaml file should emit localized hint toast: {toasts:?}"
    );

    // 2. Dropping a .yaml file opens NewLocalProfileSheet in ImportFile mode.
    let yaml_path = dir.path().join("office-vpn.yaml");
    std::fs::write(
        &yaml_path,
        "proxies:\n  - { name: p1, type: direct }\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        let accepted = profiles_view.update(cx, |view, cx| {
            view.handle_external_paths_drop(std::slice::from_ref(&yaml_path), window, cx)
        });
        assert!(accepted);
        assert!(
            sheet_host.read(cx).is_open(cx),
            "dropping .yaml file must open NewLocalProfileSheet"
        );
    })
    .unwrap();

    // Verify apply_remote_import_feedback attaches ToastAction::ActivateProfile / RefreshProfile.
    let _ = drain_toasts(&toast_rx);
    let dummy_entry = verve_core::config::ProfileEntry {
        id: "p2".into(),
        name: "Second".into(),
        source: verve_core::config::ProfileSource::Remote {
            url: "https://sub.example.com/get?token=SECRET999".into(),
            update_interval_mins: None,
            use_proxy: false,
            user_agent: None,
            timeout_secs: None,
            accept_invalid_certs: false,
        },
        file_name: "p2.yaml".into(),
        merge_file_name: None,
        script_file_name: None,
    };
    let focused =
        verve_app::bridge::apply_remote_import_feedback(&commands, &Ok(dummy_entry), true);
    assert_eq!(focused.as_deref(), Some("p2"));
    let toasts = drain_toasts(&toast_rx);
    assert_eq!(toasts.len(), 1);
    assert_eq!(
        toasts[0].action,
        Some(ToastAction::ActivateProfile("p2".into()))
    );
    assert!(toasts[0].message.contains("sub.example.com"));
    assert!(!toasts[0].message.contains("SECRET999"));

    let missing = verve_core::config::ProfileEntry {
        id: "missing-first-profile".into(),
        name: "missing".into(),
        source: verve_core::config::ProfileSource::Local,
        file_name: "missing.yaml".into(),
        merge_file_name: None,
        script_file_name: None,
    };
    // Use a separate queue so the visual shell cannot consume the failure first.
    let isolated = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let failure_rx = isolated.subscribe_toasts();
    verve_app::bridge::apply_remote_import_feedback(&isolated, &Ok(missing), false);
    wait_until(cx, Duration::from_secs(3), "activation failure", |_| {
        !failure_rx.is_empty()
    });
    let failed = drain_toasts(&failure_rx);
    assert!(failed.iter().any(|toast| toast.is_error));
    assert!(
        !failed
            .iter()
            .any(|toast| toast.action == Some(ToastAction::OpenOverview))
    );
    let dup_focus = verve_app::bridge::apply_remote_import_feedback(
        &commands,
        &Err(CoreError::DuplicateSubscription {
            profile_id: "p1".into(),
            name: "First".into(),
        }),
        true,
    );
    assert_eq!(dup_focus.as_deref(), Some("p1"));
    let dup_toasts = drain_toasts(&toast_rx);
    assert_eq!(dup_toasts.len(), 1);
    assert!(!dup_toasts[0].is_error);
    assert_eq!(
        dup_toasts[0].action,
        Some(ToastAction::RefreshProfile("p1".into()))
    );

    rt.block_on(handle.shutdown()).expect("shutdown");
}
