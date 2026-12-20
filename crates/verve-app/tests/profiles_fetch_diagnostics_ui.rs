//! Headless `#[gpui::test]` integration suite for B4 Profiles UX:
//! - `ProfileDetailSheet` compact **Last Fetch** route + duration + `304 Not Modified` pill
//! - Manual refresh `304 Not Modified` up-to-date toast
//! - One-shot **Retry with `&flag=clash`** action on V2Ray share-link import failure

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, ElementId, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
    Window, div,
};
use gpui_material::test::TestAppContextExt as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use verve_app::features::profiles::ProfilesView;
use verve_app::{
    AppShell, CommandDispatcher, ConfirmDialogHost, ModalDialogHost, SideSheetHost,
    TelemetrySource, ToastNotification, UiStore, default_main_window_options,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{AppCoordinator, CoordinatorConfig};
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
        Ok(40)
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

struct ProfilesTestHost {
    view: Entity<ProfilesView>,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
    modal_host: Entity<ModalDialogHost>,
}

impl Render for ProfilesTestHost {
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

async fn read_request_line_and_headers(stream: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    loop {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[gpui::test]
fn profile_detail_sheet_renders_fetch_route_and_304_badge_and_manual_304_toast(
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

    let addr = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            // Request 1: import -> 200 OK with ETag.
            if let Ok((mut s1, _)) = listener.accept().await {
                let _ = read_request_line_and_headers(&mut s1).await;
                let body =
                    "proxies:\n  - { name: ui-node, type: direct }\nrules:\n  - MATCH,DIRECT\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\n\
                     ETag: \"ui-v1\"\r\n\
                     Content-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s1.write_all(resp.as_bytes()).await;
            }
            // Request 2: manual refresh -> 304 Not Modified.
            if let Ok((mut s2, _)) = listener.accept().await {
                let req = read_request_line_and_headers(&mut s2).await;
                assert!(
                    req.to_ascii_lowercase()
                        .contains("if-none-match: \"ui-v1\""),
                    "manual refresh should carry If-None-Match: {req}"
                );
                let resp = "HTTP/1.1 304 Not Modified\r\n\
                     ETag: \"ui-v1\"\r\n\
                     Connection: close\r\n\r\n";
                let _ = s2.write_all(resp.as_bytes()).await;
            }
        });
        addr
    });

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
                    control_endpoint: ControlEndpoint::default_for_session("b4-ui-304"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    ..Default::default()
                },
            )
        })
        .expect("spawn coordinator");

    let entry = rt
        .block_on(
            handle
                .bus()
                .import_remote_profile(format!("http://{addr}/sub.yaml"), Some("UiSub".into())),
        )
        .expect("import profile");

    let snapshots = handle.snapshots();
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
                Arc::clone(snapshots),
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
        cx.new(|_| ProfilesTestHost {
            view,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });
    let profiles_view = cx.read(|cx| host.read(cx).view.clone());

    let _ = drain_toasts(&toast_rx);

    // Trigger manual refresh -> server replies 304 Not Modified.
    let profile_id = entry.id.clone();
    cx.update_window(window, |_, window, cx| {
        assert!(profiles_view.update(cx, |view, cx| {
            view.refresh_profile(profile_id.clone(), "UiSub", window, cx)
        }));
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(5),
        "304 refresh completes and publishes not_modified diagnostics",
        |cx| {
            cx.read(|cx| {
                !profiles_view
                    .read(cx)
                    .is_profile_refreshing(&profile_id, cx)
                    && store
                        .read(cx)
                        .profiles()
                        .last_fetch_diagnostics
                        .get(&profile_id)
                        .is_some_and(|d| d.not_modified)
            })
        },
    );

    let toasts = drain_toasts(&toast_rx);
    assert!(
        toasts
            .iter()
            .any(|t| !t.is_error && t.message.contains("304")),
        "manual 304 refresh should emit a distinct 304 up-to-date toast: {toasts:?}"
    );

    // Open ProfileDetailSheet and assert the compact Last Fetch row renders route + 304 badge.
    cx.update_window(window, |_, window, cx| {
        assert!(profiles_view.update(cx, |view, cx| {
            view.open_profile_detail(&profile_id, window, cx)
        }));
        let _ = window.draw(cx);
        let node = gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("profile-detail-fetch-diag"),
        )
        .expect("profile-detail-fetch-diag row should render in ProfileDetailSheet");
        let label = node.label().unwrap_or_default();
        assert!(
            label.contains("Direct") && label.contains("304 Not Modified"),
            "expected Direct route and 304 badge in Last Fetch row, got: {label}"
        );
    })
    .unwrap();

    rt.block_on(handle.shutdown()).expect("shutdown");
}

#[gpui::test]
fn profiles_view_offers_one_shot_clash_flag_retry_on_share_link_error(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    rust_i18n::set_locale("en-US");
    cx.background_executor.allow_parking();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let addr = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let req = read_request_line_and_headers(&mut s).await;
                let first_line = req.lines().next().unwrap_or("");
                if first_line.contains("flag=clash") {
                    let body =
                        "proxies:\n  - { name: clash-node, type: direct }\nrules:\n  - MATCH,DIRECT\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                } else {
                    let body =
                        "ss://YWVzLTEyOC1nY206cGFzcw@1.1.1.1:443#A\ntrojan://pw@2.2.2.2:443#B\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            }
        });
        addr
    });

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
                    control_endpoint: ControlEndpoint::default_for_session("b4-ui-flag-clash"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    ..Default::default()
                },
            )
        })
        .expect("spawn coordinator");

    let snapshots = handle.snapshots();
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
                Arc::clone(snapshots),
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
        cx.new(|_| ProfilesTestHost {
            view,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });
    let profiles_view = cx.read(|cx| host.read(cx).view.clone());

    // Submit bare URL without flag=clash -> fails with share-link error and offers one-shot retry.
    let base_url = format!("http://{addr}/api/subscribe?token=abc");
    cx.update_window(window, |_, window, cx| {
        profiles_view.update(cx, |view, cx| {
            view.set_remote_url_input(&base_url, window, cx);
            assert!(view.submit_remote_url(window, cx));
        });
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(5),
        "share-link import failure surfaces retry_url",
        |cx| {
            cx.read(|cx| {
                let view = profiles_view.read(cx);
                !view.is_importing_url() && view.share_link_retry_url().is_some()
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        let view = profiles_view.read(cx);
        let err_msg = view.url_error().expect("inline error should be set");
        assert!(
            err_msg.contains("2 node(s)"),
            "expected detected node count in inline error: {err_msg}"
        );
        assert_eq!(
            view.share_link_retry_url(),
            Some(format!("{base_url}&flag=clash").as_str())
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("profiles-retry-clash-flag-btn")
            )
            .is_some(),
            "Retry with &flag=clash button should render inline"
        );
    })
    .unwrap();

    // Trigger one-shot retry with &flag=clash -> imports cleanly and clears error + retry state.
    cx.update_window(window, |_, window, cx| {
        assert!(profiles_view.update(cx, |view, cx| { view.retry_with_clash_flag(window, cx) }));
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(5),
        "retry with &flag=clash imports profile",
        |cx| {
            cx.read(|cx| {
                !profiles_view.read(cx).is_importing_url()
                    && store.read(cx).profiles().profiles.len() == 1
            })
        },
    );

    cx.read(|cx| {
        let view = profiles_view.read(cx);
        assert!(view.url_error().is_none());
        assert!(view.share_link_retry_url().is_none());
    });

    rt.block_on(handle.shutdown()).expect("shutdown");
}
