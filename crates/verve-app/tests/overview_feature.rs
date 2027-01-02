//! Headless `#[gpui::test]` integration suite for the 0.0.3 Overview dashboard feature slice.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Bounds, ElementId, Entity, Modifiers, TestAppContext, VisualTestContext,
    WindowBounds, WindowOptions, px, size,
};
use gpui_material::window_chrome::title_bar_window_options_with_height;
use verve_app::features::overview::{
    ProfileExpiryStatus, TerminalShell, compute_quota_summary, format_kernel_uptime,
    format_terminal_proxy_command, resolve_profile_expiry, select_primary_proxy_group,
    uses_two_column_layout,
};
use verve_app::{AppShell, CommandDispatcher, RouteId, TelemetrySource, UiStore};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::{ConfigManager, ProfileEntry, ProfileSource, ProfileUsage};
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, MemorySample, ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel,
    ProxyMode, ProxyNode, ProxyTopology, RuleEntry, RuleSnapshot, TelemetryEvent, TelemetryKind,
    TelemetryStream, TrafficSample,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, FetchedSubscription, ServiceStatus,
    SubscriptionFetcher, SubscriptionUserInfo,
};
use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

static LOCALE_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct OverviewTestKernel;

impl ProxyKernel for OverviewTestKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities {
            supports_traffic_stream: true,
            supports_memory_stream: true,
            supports_connections_stream: true,
            supports_logs_stream: true,
            ..Default::default()
        }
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
        nodes.insert(
            "jp-02".into(),
            ProxyNode {
                name: "jp-02".into(),
                protocol: "trojan".into(),
                udp: true,
                latest_delay_ms: Some(74),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        Ok(ProxyTopology {
            groups: vec![ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into(), "jp-02".into(), "DIRECT".into()],
                hidden: false,
                test_url: None,
            }],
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
            let sample = futures_util::stream::once(async {
                Ok(TelemetryEvent::Traffic(TrafficSample {
                    up_bps: 4_096,
                    down_bps: 32_768,
                }))
            });
            return Ok(Box::pin(futures_util::StreamExt::chain(
                sample,
                futures_util::stream::pending(),
            )));
        }
        if kind == TelemetryKind::Memory {
            // Simulate Mihomo's warm-up `0`-byte first frame, a live reading, and a subsequent
            // `0`-byte reconnect frame that must not overwrite the live value.
            let samples = futures_util::stream::iter([
                Ok(TelemetryEvent::Memory(MemorySample { inuse_bytes: 0 })),
                Ok(TelemetryEvent::Memory(MemorySample {
                    inuse_bytes: 42 * 1024 * 1024,
                })),
                Ok(TelemetryEvent::Memory(MemorySample { inuse_bytes: 0 })),
            ]);
            return Ok(Box::pin(futures_util::StreamExt::chain(
                samples,
                futures_util::stream::pending(),
            )));
        }
        Ok(Box::pin(futures_util::stream::pending()))
    }
}

fn sized_window_options(width: f32, height: f32, cx: &gpui::App) -> WindowOptions {
    let base = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        window_min_size: Some(size(px(760.0), px(520.0))),
        ..Default::default()
    };
    title_bar_window_options_with_height(base, px(40.0))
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
            "timed out waiting for condition: {label}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn seed_rich_overview_snapshot(snapshots: &verve_core::SnapshotStore) {
    snapshots.publish_profiles(|profiles| {
        profiles.profiles = vec![
            ProfileEntry {
                id: "remote-main".into(),
                name: "Global Remote Sub".into(),
                source: ProfileSource::Remote {
                    url: "https://example.com/sub.yaml".into(),
                    update_interval_mins: Some(60),
                    use_proxy: false,
                    user_agent: None,
                    timeout_secs: None,
                    accept_invalid_certs: false,
                },
                file_name: "remote-main.yaml".into(),
                merge_file_name: None,
                script_file_name: None,
            },
            ProfileEntry {
                id: "local-backup".into(),
                name: "Local Backup".into(),
                source: ProfileSource::Local,
                file_name: "local-backup.yaml".into(),
                merge_file_name: None,
                script_file_name: None,
            },
        ];
        profiles.active_profile_id = Some("remote-main".into());
        profiles.usages.insert(
            "remote-main".into(),
            ProfileUsage {
                profile_id: "remote-main".into(),
                upload_bytes: 12 * 1024 * 1024 * 1024,
                download_bytes: 48 * 1024 * 1024 * 1024,
                total_bytes: Some(100 * 1024 * 1024 * 1024),
                expire_unix_secs: Some(1_893_456_000), // 2030-01-01
                updated_at_unix_secs: 1_795_680_000,
            },
        );
    });

    snapshots.publish_proxies(|proxies| {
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
        nodes.insert(
            "jp-02".into(),
            ProxyNode {
                name: "jp-02".into(),
                protocol: "trojan".into(),
                udp: true,
                latest_delay_ms: Some(74),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        nodes.insert(
            "us-03".into(),
            ProxyNode {
                name: "us-03".into(),
                protocol: "ss".into(),
                udp: false,
                latest_delay_ms: Some(210),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        proxies.groups = vec![
            ProxyGroup {
                name: "HiddenAuto".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into()],
                hidden: true,
                test_url: None,
            },
            ProxyGroup {
                name: "AutoBest".into(),
                kind: ProxyGroupKind::UrlTest,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into(), "jp-02".into()],
                hidden: false,
                test_url: None,
            },
            ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into(), "jp-02".into(), "us-03".into()],
                hidden: false,
                test_url: None,
            },
        ];
        proxies.nodes = nodes;
    });

    snapshots.publish_telemetry(|telemetry| {
        telemetry.download_bps = 1_572_864;
        telemetry.upload_bps = 262_144;
        telemetry.total_download_bytes = 524_288_000;
        telemetry.total_upload_bytes = 104_857_600;
        telemetry.memory_bytes = 48 * 1024 * 1024;
        telemetry.traffic_history.push_back(TrafficSample {
            up_bps: 65_536,
            down_bps: 524_288,
        });
        telemetry.traffic_history.push_back(TrafficSample {
            up_bps: 262_144,
            down_bps: 1_572_864,
        });
    });

    snapshots.publish_runtime(|runtime| {
        runtime.proxy_mode = ProxyMode::Rule;
        runtime.kernel_running = true;
        runtime.kernel_pid = Some(4242);
        runtime.kernel_version = Some("mihomo v1.19.0".into());
        runtime.kernel_started_at_unix_secs = Some(1_795_680_000);
        runtime.active_profile_id = Some("remote-main".into());
        runtime.active_profile_name = Some("Global Remote Sub".into());
        runtime.mixed_port = 7897;
        runtime.system_proxy_enabled = true;
        runtime.tun_enabled = true;
        runtime.service_status = ServiceStatus::Available {
            running_pid: Some(4242),
        };
    });

    snapshots.publish_settings(|settings| {
        settings.local.service_mode_enabled = true;
    });
}

#[gpui::test]
fn overview_renders_rich_state_across_locales_and_breakpoints_with_lease_lifecycle(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    // Verify pure helpers as part of feature integration coverage.
    assert_eq!(
        format_terminal_proxy_command(TerminalShell::PowerShell, "127.0.0.1", 7897),
        "$env:http_proxy=\"http://127.0.0.1:7897\"; $env:https_proxy=\"http://127.0.0.1:7897\"; $env:all_proxy=\"socks5://127.0.0.1:7897\"; $env:no_proxy=\"localhost,127.0.0.1,::1\""
    );
    assert_eq!(
        format_terminal_proxy_command(TerminalShell::Bash, "127.0.0.1", 7897),
        "export http_proxy=http://127.0.0.1:7897 https_proxy=http://127.0.0.1:7897 all_proxy=socks5://127.0.0.1:7897 no_proxy=localhost,127.0.0.1,::1"
    );
    assert_eq!(
        format_terminal_proxy_command(TerminalShell::Zsh, "127.0.0.1", 7897),
        "export http_proxy=http://127.0.0.1:7897 https_proxy=http://127.0.0.1:7897 all_proxy=socks5://127.0.0.1:7897 no_proxy=localhost,127.0.0.1,::1"
    );
    assert_eq!(
        format_terminal_proxy_command(TerminalShell::Fish, "127.0.0.1", 7897),
        "set -x http_proxy http://127.0.0.1:7897; set -x https_proxy http://127.0.0.1:7897; set -x all_proxy socks5://127.0.0.1:7897; set -x no_proxy localhost,127.0.0.1,::1"
    );
    assert_eq!(
        format_terminal_proxy_command(TerminalShell::Nushell, "127.0.0.1", 7897),
        "$env.http_proxy = \"http://127.0.0.1:7897\"; $env.https_proxy = \"http://127.0.0.1:7897\"; $env.all_proxy = \"socks5://127.0.0.1:7897\"; $env.no_proxy = \"localhost,127.0.0.1,::1\""
    );
    assert_eq!(
        format_terminal_proxy_command(TerminalShell::Cmd, "127.0.0.1", 7897),
        "set http_proxy=http://127.0.0.1:7897 && set https_proxy=http://127.0.0.1:7897 && set all_proxy=socks5://127.0.0.1:7897 && set no_proxy=localhost,127.0.0.1,::1"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(OverviewTestKernel);

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-overview"),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let snapshots = Arc::clone(handle.snapshots());
    seed_rich_overview_snapshot(&snapshots);

    // Sanity-check primary group and quota helpers on seeded snapshot.
    let seeded = snapshots.snapshot();
    assert_eq!(
        select_primary_proxy_group(&seeded.proxies.groups, seeded.runtime.proxy_mode)
            .map(|g| g.name.as_str()),
        Some("Proxy")
    );
    let quota = compute_quota_summary(seeded.profiles.usages.get("remote-main").unwrap());
    assert_eq!(quota.percent, Some(60));
    assert_eq!(
        resolve_profile_expiry(Some(1_893_456_000), 1_795_680_000),
        ProfileExpiryStatus::Valid(verve_ui_kit::format_unix_date(1_893_456_000))
    );
    assert_eq!(
        format_kernel_uptime(true, Some(1_795_680_000), 1_795_683_661),
        "01:01:01"
    );

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let telemetry_hub = handle.telemetry().clone();
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(telemetry_hub.clone());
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

    // 1. Open wide (1080x720) window hosting AppShell on RouteId::Overview.
    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.update(|cx| sized_window_options(1080.0, 720.0, cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (wide_window, wide_shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });
    let wide_shell_weak = wide_shell.downgrade();

    // Draw Overview in zh-CN at wide (1080x720) viewport -> two-column layout.
    cx.update_window(wide_window, |_, window, cx| {
        assert!(uses_two_column_layout(f32::from(
            window.viewport_size().width
        )));
        let _ = window.draw(cx);
    })
    .expect("wide zh-CN draw must succeed");
    cx.run_until_parked();

    // OverviewView holds the single active Traffic + Memory telemetry leases (AppShell holds none).
    assert_eq!(telemetry_hub.ref_count(TelemetryKind::Traffic), 1);
    assert_eq!(telemetry_hub.ref_count(TelemetryKind::Memory), 1);
    wait_until(
        cx,
        Duration::from_secs(2),
        "OverviewView receives non-zero memory telemetry and ignores 0-byte warm-up frames",
        |cx| {
            cx.read(|cx| {
                wide_shell
                    .read(cx)
                    .store()
                    .read(cx)
                    .telemetry()
                    .memory_bytes
            }) == 42 * 1024 * 1024
        },
    );

    // Switch locale to en-US and redraw wide Overview.
    verve_app::i18n::apply_locale("en-US");
    cx.update_window(wide_window, |_, window, cx| {
        wide_shell.update(cx, |_, cx| cx.notify());
        let _ = window.draw(cx);
    })
    .expect("wide en-US draw must succeed");

    // Navigate away from Overview to Profiles: OverviewView drops and releases Traffic & Memory leases!
    cx.update_window(wide_window, |_, window, cx| {
        wide_shell.update(cx, |s, cx| s.navigate(RouteId::Profiles, window, cx));
        let _ = window.draw(cx);
    })
    .expect("navigate away from Overview");
    wait_until(
        cx,
        Duration::from_secs(2),
        "navigating away drops OverviewView Traffic & Memory leases",
        |_| {
            telemetry_hub.ref_count(TelemetryKind::Traffic) == 0
                && telemetry_hub.ref_count(TelemetryKind::Memory) == 0
        },
    );

    // Navigate back to Overview: both leases increment back to 1.
    cx.update_window(wide_window, |_, window, cx| {
        wide_shell.update(cx, |s, cx| s.navigate(RouteId::Overview, window, cx));
        let _ = window.draw(cx);
    })
    .expect("navigate back to Overview");
    wait_until(
        cx,
        Duration::from_secs(2),
        "navigating back re-acquires OverviewView Traffic & Memory leases",
        |_| {
            telemetry_hub.ref_count(TelemetryKind::Traffic) == 1
                && telemetry_hub.ref_count(TelemetryKind::Memory) == 1
        },
    );

    // Release strong handle before closing window so GPUI drops AppShell + OverviewView cleanly.
    drop(wide_shell);
    cx.update_window(wide_window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "closing wide window releases all Traffic & Memory leases",
        |_| {
            telemetry_hub.ref_count(TelemetryKind::Traffic) == 0
                && telemetry_hub.ref_count(TelemetryKind::Memory) == 0
        },
    );
    assert!(
        wide_shell_weak.upgrade().is_none(),
        "wide AppShell entity must be dropped on window close"
    );

    // 2. Open narrow (760x520) window -> single-column stacked layout in both en-US and zh-CN.
    let opts = cx.update(|cx| sized_window_options(760.0, 520.0, cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (narrow_window, narrow_shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });
    let narrow_shell_weak = narrow_shell.downgrade();

    cx.update_window(narrow_window, |_, window, cx| {
        assert!(!uses_two_column_layout(f32::from(
            window.viewport_size().width
        )));
        let _ = window.draw(cx);
    })
    .expect("narrow en-US draw must succeed");

    verve_app::i18n::apply_locale("zh-CN");
    cx.update_window(narrow_window, |_, window, cx| {
        narrow_shell.update(cx, |_, cx| cx.notify());
        let _ = window.draw(cx);
    })
    .expect("narrow zh-CN draw must succeed");

    // Exercise Direct mode, unavailable service status, and expired subscription rendering branches.
    snapshots.publish_runtime(|runtime| {
        runtime.proxy_mode = ProxyMode::Direct;
        runtime.service_status = ServiceStatus::Unavailable {
            reason: Some("daemon stopped".into()),
        };
    });
    snapshots.publish_profiles(|profiles| {
        if let Some(usage) = profiles.usages.get_mut("remote-main") {
            usage.download_bytes = 95 * 1024 * 1024 * 1024;
            usage.expire_unix_secs = Some(1_700_000_000);
        }
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore syncs Direct mode update",
        |cx| cx.read(|cx| store.read(cx).runtime().proxy_mode == ProxyMode::Direct),
    );
    cx.update_window(narrow_window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("narrow Direct + expired quota draw must succeed");

    // Cleanly close narrow window and shut down coordinator.
    drop(narrow_shell);
    cx.update_window(narrow_window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    wait_until(
        cx,
        Duration::from_secs(2),
        "closing narrow window releases all Traffic & Memory leases",
        |_| {
            telemetry_hub.ref_count(TelemetryKind::Traffic) == 0
                && telemetry_hub.ref_count(TelemetryKind::Memory) == 0
        },
    );
    assert!(
        narrow_shell_weak.upgrade().is_none(),
        "narrow AppShell entity must be dropped on window close"
    );

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

struct GatedOverviewFetcher {
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    next_result: Mutex<Option<Result<FetchedSubscription, CoreError>>>,
    refresh_calls: AtomicUsize,
    total_calls: AtomicUsize,
}

impl GatedOverviewFetcher {
    fn new() -> Self {
        Self {
            started: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Notify::new()),
            next_result: Mutex::new(None),
            refresh_calls: AtomicUsize::new(0),
            total_calls: AtomicUsize::new(0),
        }
    }

    fn set_next(&self, res: Result<FetchedSubscription, CoreError>) {
        *self.next_result.lock().unwrap() = Some(res);
    }

    fn refresh_calls(&self) -> usize {
        self.refresh_calls.load(Ordering::SeqCst)
    }
}

impl SubscriptionFetcher for GatedOverviewFetcher {
    fn fetch<'a>(
        &'a self,
        _url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let idx = self.total_calls.fetch_add(1, Ordering::SeqCst);
            if idx > 0 {
                self.refresh_calls.fetch_add(1, Ordering::SeqCst);
                self.started.notify_one();
                self.release.notified().await;
            }
            self.next_result
                .lock()
                .unwrap()
                .take()
                .expect("test must set next_result")
        })
    }
}

#[gpui::test]
fn overview_profile_refresh_shows_spinner_and_blocks_duplicate_clicks(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let fetcher = Arc::new(GatedOverviewFetcher::new());
    fetcher.set_next(Ok(FetchedSubscription {
        raw_yaml: "mixed-port: 7897\nproxies:\n  - { name: hk, type: ss, server: v1.example, port: 443 }\n"
            .into(),
        usage: Some(SubscriptionUserInfo {
            upload_bytes: 100,
            download_bytes: 200,
            total_bytes: Some(1_000),
            expire_unix_secs: None,
        }),
        suggested_name: Some("iKuuu_V2".into()),
    }));

    let mut handle = {
        let _guard = rt.enter();
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(OverviewTestKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("overview-refresh-ui"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                subscription_fetcher: Some(Arc::clone(&fetcher) as Arc<dyn SubscriptionFetcher>),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    };

    let entry = rt.block_on(async {
        let entry = handle
            .bus()
            .import_remote_profile("https://sub.example/ikuuu.yaml", Some("iKuuu_V2".into()))
            .await
            .expect("import remote profile");
        handle
            .bus()
            .activate_profile(&entry.id)
            .await
            .expect("activate remote profile");
        entry
    });

    let snapshots = handle.snapshots();
    let telemetry_hub = handle.telemetry().clone();
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(telemetry_hub.clone());
    let bus = handle.bus().clone();
    let rt_handle = rt.handle().clone();

    cx.update(|cx| {
        let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
        init_ui_kit(dark, cx);
        cx.set_reduce_motion(true);
    });

    let store: Entity<UiStore> = cx.new(|cx| {
        UiStore::new(
            Arc::clone(snapshots),
            telemetry_source,
            rt_handle.clone(),
            cx,
        )
    });
    let commands = CommandDispatcher::new(bus, rt_handle);
    let error_rx = commands.subscribe_errors();

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.update(|cx| sized_window_options(1180.0, 760.0, cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window_handle, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    let refresh_btn_id = ElementId::from("overview-profile-refresh");
    let spinner_id = ElementId::from((refresh_btn_id.clone(), "loading-spinner"));

    let mut visual_cx = VisualTestContext::from_window(window_handle, cx);
    let refresh_center = visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        let btn = gpui_base::test_support::find(window, &[], &refresh_btn_id)
            .expect("overview refresh button must be rendered for remote active profile");
        assert_eq!(btn.label(), Some("刷新订阅"));
        assert!(
            gpui_base::test_support::find(window, &[], &spinner_id).is_none(),
            "spinner must not render while idle"
        );
        btn.bounds().center()
    });

    // 1. Click refresh button: spinner appears immediately and a duplicate click is ignored.
    fetcher.set_next(Ok(FetchedSubscription {
        raw_yaml: "mixed-port: 7897\nproxies:\n  - { name: hk, type: ss, server: v2.example, port: 443 }\n"
            .into(),
        usage: Some(SubscriptionUserInfo {
            upload_bytes: 120,
            download_bytes: 340,
            total_bytes: Some(1_000),
            expire_unix_secs: None,
        }),
        suggested_name: None,
    }));

    visual_cx.simulate_click(refresh_center, Modifiers::default());
    visual_cx.run_until_parked();
    visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        let btn = gpui_base::test_support::find(window, &[], &refresh_btn_id)
            .expect("refresh button stays mounted while loading");
        assert_eq!(btn.label(), Some("正在刷新订阅…"));
        let spinner = gpui_base::test_support::find(window, &[], &spinner_id)
            .expect("animated loading spinner must render while refreshing");
        assert!(spinner.visible(), "loading spinner must be visible");
    });

    // Wait until backend fetch is actively awaiting the gate, then click again.
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), fetcher.started.notified())
            .await
            .expect("first refresh must reach fetcher");
    });
    visual_cx.simulate_click(refresh_center, Modifiers::default());
    visual_cx.run_until_parked();

    // Navigating away and back while in flight preserves loading state via ProfilesSlice.
    visual_cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.navigate(RouteId::Profiles, window, cx));
        let _ = window.draw(cx);
        shell.update(cx, |s, cx| s.navigate(RouteId::Overview, window, cx));
        let _ = window.draw(cx);
        let spinner = gpui_base::test_support::find(window, &[], &spinner_id)
            .expect("returning to Overview while refresh is in flight must still show spinner");
        assert!(spinner.visible());
    });

    // Release first refresh (success): spinner clears and no second fetch ran.
    fetcher.release.notify_one();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual_cx.run_until_parked();
        let done = visual_cx.update(|window, cx| {
            let _ = window.draw(cx);
            gpui_base::test_support::find(window, &[], &spinner_id).is_none()
        });
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for refresh spinner to clear after success"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        fetcher.refresh_calls(),
        1,
        "duplicate click while refreshing must not trigger a second fetch"
    );
    visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        let btn = gpui_base::test_support::find(window, &[], &refresh_btn_id).unwrap();
        assert_eq!(btn.label(), Some("刷新订阅"));
        assert_eq!(
            store.read(cx).profiles().usages[&entry.id].download_bytes,
            340
        );
    });

    // 2. Second click after completion succeeds in re-triggering refresh, and error clears spinner + emits toast.
    fetcher.set_next(Err(CoreError::Subscription(
        "simulated 502 bad gateway".into(),
    )));
    visual_cx.simulate_click(refresh_center, Modifiers::default());
    visual_cx.run_until_parked();
    visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &spinner_id).is_some());
    });
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), fetcher.started.notified())
            .await
            .expect("second refresh must reach fetcher");
    });
    fetcher.release.notify_one();

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual_cx.run_until_parked();
        let done = visual_cx.update(|window, cx| {
            let _ = window.draw(cx);
            gpui_base::test_support::find(window, &[], &spinner_id).is_none()
        });
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for refresh spinner to clear after error"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fetcher.refresh_calls(), 2);
    let err_msg = error_rx
        .try_recv()
        .expect("failed refresh from Overview must emit error notification");
    assert!(err_msg.contains("502"));

    drop(shell);
    visual_cx.update(|window, _| {
        window.remove_window();
    });
    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn overview_editorial_sanctuary_controls_containment_and_terminal_proxy_interactions(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(OverviewTestKernel);

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("overview-editorial-ui"),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let snapshots = Arc::clone(handle.snapshots());
    seed_rich_overview_snapshot(&snapshots);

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

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.update(|cx| sized_window_options(1180.0, 820.0, cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window_handle, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    let mut visual_cx = VisualTestContext::from_window(window_handle, cx);
    let collapsible_trigger_id =
        ElementId::from((ElementId::from("overview-outbound-collapsible"), "trigger"));
    let expand_bounds = visual_cx.update(|window, cx| {
        let _ = window.draw(cx);

        // Sculptural HeroTogglePill switches (wrapped in gpui_base::Switch for AccessKit state).
        let sysproxy =
            gpui_base::test_support::find(window, &[], &ElementId::from("overview-system-proxy"))
                .expect("system proxy HeroTogglePill must render");
        assert_ne!(sysproxy.disabled(), Some(true));
        let tun = gpui_base::test_support::find(window, &[], &ElementId::from("overview-tun-mode"))
            .expect("TUN HeroTogglePill must render");
        assert_ne!(tun.disabled(), Some(true));

        // Connected ModeButtonGroup, SoftBurstEmblem, WavyQuotaBar, inline Terminal Proxy split button,
        // and upgraded LatencyBadge must render, while redundant FloatingActionDock is absent.
        for mode_id in ["rule", "global", "direct"] {
            assert!(
                gpui_base::test_support::find(
                    window,
                    &[],
                    &ElementId::from((ElementId::from("overview-proxy-mode"), mode_id))
                )
                .is_some(),
                "ModeButtonGroup segment '{mode_id}' must render"
            );
        }
        assert!(
            gpui_base::test_support::find(window, &[], &ElementId::from("overview-hero-emblem"))
                .is_some(),
            "SoftBurstEmblem must render in Overview status strip"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("overview-profile-quota-progress")
            )
            .is_some(),
            "WavyQuotaBar must render for quota profile"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("overview-terminal-proxy-split")
            )
            .is_some(),
            "inline Terminal Proxy EditorialSplitButton must render"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("overview-outbound-latency")
            )
            .is_some(),
            "upgraded LatencyBadge must render with stable id"
        );
        for removed_dock_id in [
            "overview-floating-dock",
            "overview-dock-mode",
            "overview-dock-exit-ip",
            "overview-dock-kernel",
        ] {
            assert!(
                gpui_base::test_support::find(window, &[], &ElementId::from(removed_dock_id))
                    .is_none(),
                "redundant FloatingActionDock element '{removed_dock_id}' must not render"
            );
        }

        let opt0_id = ElementId::from((ElementId::from("overview-outbound-opt-0"), "activate"));
        // Active Exit Node inline quick-switch chips stay collapsed until expanded.
        assert!(
            gpui_base::test_support::find(window, &[], &opt0_id).is_none(),
            "inline node quick-switch chips should start collapsed"
        );
        let trigger = gpui_base::test_support::find(window, &[], &collapsible_trigger_id)
            .expect("native editorial_collapsible trigger must render");
        assert_ne!(
            trigger.disabled(),
            Some(true),
            "collapsible trigger must be enabled for selectable proxy group"
        );
        trigger.bounds()
    });
    let expand_center = gpui::point(expand_bounds.left() + px(48.0), expand_bounds.center().y);

    let opt0_id = ElementId::from((ElementId::from("overview-outbound-opt-0"), "activate"));
    let opt1_id = ElementId::from((ElementId::from("overview-outbound-opt-1"), "activate"));

    // Click collapsible row -> inline node chips appear without collapsing immediately.
    visual_cx.simulate_click(expand_center, Modifiers::default());
    visual_cx.run_until_parked();
    visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &opt0_id).is_some(),
            "expanding Active Exit Node collapsible must reveal inline quick-switch node chips"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &opt1_id).is_some(),
            "second node chip must be rendered"
        );
    });

    // Click collapsible row again -> collapses cleanly.
    visual_cx.simulate_click(expand_center, Modifiers::default());
    visual_cx.run_until_parked();
    visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &opt0_id).is_none(),
            "second click on collapsible header must collapse inline node chips"
        );
    });

    // Also exercise smooth throughput number interpolation with motion enabled.
    visual_cx.update(|window, cx| {
        cx.set_reduce_motion(false);
        let _ = window.draw(cx);
    });
    snapshots.publish_telemetry(|telemetry| {
        telemetry.download_bps = 3_145_728;
        telemetry.upload_bps = 524_288;
    });
    visual_cx.run_until_parked();
    visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        let _ = window.draw(cx);
    });

    drop(shell);
    visual_cx.update(|window, _| {
        window.remove_window();
    });
    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn overview_default_1080x720_fits_viewport_without_dock_and_deduplicates_switches(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(OverviewTestKernel);

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("overview-1080x720-layout"),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let snapshots = Arc::clone(handle.snapshots());

    cx.update(|cx| {
        let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
        init_ui_kit(dark, cx);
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

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.update(|cx| sized_window_options(1080.0, 720.0, cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window_handle, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    let mut visual_cx = VisualTestContext::from_window(window_handle, cx);

    let assert_rows_fit_viewport = |window: &mut gpui::Window, phase: &str| {
        let viewport_bottom = window.viewport_size().height;
        let profile_row =
            gpui_base::test_support::find(window, &[], &ElementId::from("overview-profile-row"))
                .unwrap_or_else(|| panic!("[{phase}] overview-profile-row must render"));
        let outbound_row =
            gpui_base::test_support::find(window, &[], &ElementId::from("overview-outbound-row"))
                .unwrap_or_else(|| panic!("[{phase}] overview-outbound-row must render"));
        assert!(
            gpui_base::test_support::find(window, &[], &ElementId::from("overview-floating-dock"))
                .is_none(),
            "[{phase}] FloatingActionDock must not render on Overview"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("overview-terminal-proxy-split")
            )
            .is_some(),
            "[{phase}] inline Terminal Proxy split button must render"
        );

        assert!(
            profile_row.bounds().bottom() <= outbound_row.bounds().top(),
            "[{phase}] profile row ({:?}) must sit above outbound row ({:?})",
            profile_row.bounds(),
            outbound_row.bounds()
        );
        assert!(
            outbound_row.bounds().bottom() <= viewport_bottom,
            "[{phase}] 2nd containment row bottom ({:?}) must fit inside 1080x720 viewport ({:?})",
            outbound_row.bounds().bottom(),
            viewport_bottom
        );
    };

    // 1. Default stopped/empty state at 1080x720.
    visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        assert_rows_fit_viewport(window, "empty-stopped");
        for id in ["overview-import-local", "overview-import-subscription"] {
            let button = gpui_base::test_support::find(window, &[], &ElementId::from(id))
                .expect("first-run import action");
            let toggle = gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("overview-system-proxy"),
            )
            .unwrap();
            assert!(button.bounds().bottom() <= toggle.bounds().top());
        }

        // Verify HeroTogglePill has exactly one Role::Switch per control (no nested twin pill).
        let sysproxy =
            gpui_base::test_support::find(window, &[], &ElementId::from("overview-system-proxy"))
                .expect("overview-system-proxy switch must render");
        assert_eq!(sysproxy.disabled(), Some(true));
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("overview-system-proxy-pill")
            )
            .is_none(),
            "duplicate nested overview-system-proxy-pill must not exist"
        );

        let tun = gpui_base::test_support::find(window, &[], &ElementId::from("overview-tun-mode"))
            .expect("overview-tun-mode switch must render");
        assert_eq!(
            tun.disabled(),
            Some(true),
            "overview-tun-mode switch must be disabled while kernel is stopped"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &ElementId::from("overview-tun-mode-pill"))
                .is_none(),
            "duplicate nested overview-tun-mode-pill must not exist"
        );
    });

    // 2. Populated running state with active remote profile + WavyQuotaBar + active proxy group.
    seed_rich_overview_snapshot(&snapshots);
    visual_cx.run_until_parked();
    visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        assert_rows_fit_viewport(window, "populated-running");
    });

    drop(shell);
    visual_cx.update(|window, _| {
        window.remove_window();
    });
    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn overview_exit_ip_persists_across_navigation_and_renders_stale_state(cx: &mut TestAppContext) {
    use gpui_material::test::TestAppContextExt as _;

    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), true);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("cfg");
    let lookup_info = verve_core::ExitIpInfo {
        ip: "203.0.113.77".into(),
        country: Some("Japan".into()),
        region: Some("Tokyo".into()),
        city: Some("Tokyo".into()),
        isp: Some("ExampleNet".into()),
        asn: Some("AS64512".into()),
        via_proxy: false,
        route: verve_core::ExitIpRoute::Direct,
        checked_at_unix_secs: 1_760_000_000,
    };

    let mut handle = rt
        .block_on(async {
            AppCoordinator::spawn(
                cfg_mgr,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::new(OverviewTestKernel),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session("overview-exit-ip-nav"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    exit_ip_lookup: Some(Arc::new(verve_core::StaticExitIpLookup::new(
                        lookup_info,
                    ))),
                    ..Default::default()
                },
            )
        })
        .expect("spawn coordinator");
    let snapshots = Arc::clone(handle.snapshots());

    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let store = cx.new(|cx| {
        UiStore::new(
            Arc::clone(&snapshots),
            telemetry_source,
            rt.handle().clone(),
            cx,
        )
    });
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    let opts = cx.read(|cx| sized_window_options(1080.0, 720.0, cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window_handle, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });
    let mut visual_cx = VisualTestContext::from_window(window_handle, cx);

    // 1. Trigger Exit IP lookup from the top-bar kernel menu while on Overview.
    visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        assert!(shell.update(cx, |s, cx| s.trigger_topbar_exit_ip_lookup(window, cx)));
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual_cx.run_until_parked();
        if visual_cx.read(|cx| {
            let rt = store.read(cx).runtime();
            rt.exit_ip.is_some() && !rt.exit_ip_loading
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for exit_ip");
        std::thread::sleep(Duration::from_millis(10));
    }

    // 2. Navigate away to Settings, mark exit_ip stale via routing change, and navigate back.
    visual_cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.navigate(RouteId::Settings, window, cx));
        let _ = window.draw(cx);
    });
    rt.block_on(async {
        handle
            .bus()
            .set_proxy_mode(ProxyMode::Global)
            .await
            .expect("switch mode to Global");
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual_cx.run_until_parked();
        if visual_cx.read(|cx| {
            store
                .read(cx)
                .runtime()
                .exit_ip
                .as_ref()
                .is_some_and(|s| s.stale)
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for exit_ip stale"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // 3. Return to Overview: cached IP survives navigation and renders copy + trailing refresh button.
    visual_cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.navigate(RouteId::Overview, window, cx));
        let _ = window.draw(cx);
        let _ = window.draw(cx);
        let copy_slot = gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("overview-exit-ip-copy-slot"),
        );
        assert!(
            copy_slot.is_some(),
            "populated Exit IP chip must persist across route navigation"
        );
        let refresh_btn = gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("overview-exit-ip-refresh"),
        );
        assert!(
            refresh_btn.is_some(),
            "trailing refresh icon button must render beside populated Exit IP chip"
        );
        assert!(
            store
                .read(cx)
                .runtime()
                .exit_ip
                .as_ref()
                .is_some_and(|s| s.info.ip == "203.0.113.77" && s.stale),
            "cached IP and stale flag must survive returning to Overview"
        );
    });

    drop(shell);
    visual_cx.update(|window, _| {
        window.remove_window();
    });
    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn overview_quick_switch_pins_active_node_past_24_has_group_test_and_shares_terminal_shell(
    cx: &mut TestAppContext,
) {
    use gpui_material::test::TestAppContextExt as _;
    use verve_app::features::overview::{MAX_INLINE_QUICK_NODES, select_inline_quick_nodes};

    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), true);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    #[derive(Clone, Default)]
    struct RecordingDelayKernel {
        tested_nodes: Arc<Mutex<Vec<String>>>,
    }

    impl ProxyKernel for RecordingDelayKernel {
        fn capabilities(&self) -> KernelCapabilities {
            OverviewTestKernel.capabilities()
        }

        async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
            OverviewTestKernel.fetch_version().await
        }

        async fn validate_config(&self, path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
            OverviewTestKernel.validate_config(path).await
        }

        async fn reload_config(&self, path: &Path) -> Result<(), KernelError> {
            OverviewTestKernel.reload_config(path).await
        }

        async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
            OverviewTestKernel.fetch_proxies().await
        }

        async fn select_proxy(&self, group: &str, name: &str) -> Result<(), KernelError> {
            OverviewTestKernel.select_proxy(group, name).await
        }

        async fn test_delay(
            &self,
            name: &str,
            _url: &str,
            _timeout: Duration,
        ) -> Result<u16, KernelError> {
            self.tested_nodes.lock().unwrap().push(name.to_owned());
            Ok(42)
        }

        async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
            OverviewTestKernel.fetch_rules().await
        }

        async fn update_provider(&self, kind: ProviderKind, name: &str) -> Result<(), KernelError> {
            OverviewTestKernel.update_provider(kind, name).await
        }

        async fn close_connection(&self, id: Option<&str>) -> Result<(), KernelError> {
            OverviewTestKernel.close_connection(id).await
        }

        async fn open_telemetry(
            &self,
            kind: TelemetryKind,
        ) -> Result<TelemetryStream, KernelError> {
            OverviewTestKernel.open_telemetry(kind).await
        }
    }

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
    let kernel = Arc::new(RecordingDelayKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session(
                    "gpui-test-overview-quick-switch-shell",
                ),
                system_proxy_backend: Some(sysproxy_backend),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let snapshots = Arc::clone(handle.snapshots());
    seed_rich_overview_snapshot(&snapshots);

    // Seed a 30-node Select group where the active node is at index 27 (> 24).
    let members: Vec<String> = (0..30).map(|i| format!("node-{i:02}")).collect();
    snapshots.publish_proxies(|proxies| {
        let mut nodes = BTreeMap::new();
        for (i, name) in members.iter().enumerate() {
            nodes.insert(
                name.clone(),
                ProxyNode {
                    name: name.clone(),
                    protocol: "vless".into(),
                    udp: true,
                    latest_delay_ms: Some(20 + i as u16),
                    delay_state: Default::default(),
                    delay_tested_at_unix_secs: None,
                    dialer_proxy: None,
                    alive: true,
                },
            );
        }
        proxies.groups = vec![ProxyGroup {
            name: "Proxy".into(),
            kind: ProxyGroupKind::Select,
            now: Some("node-27".into()),
            fixed: None,
            all: members.clone(),
            hidden: false,
            test_url: None,
        }];
        proxies.nodes = nodes;
    });

    let pinned = select_inline_quick_nodes(&members, Some("node-27"), MAX_INLINE_QUICK_NODES);
    assert_eq!(pinned.len(), MAX_INLINE_QUICK_NODES);
    assert_eq!(pinned[0], "node-27");
    assert_eq!(pinned.iter().filter(|&&n| n == "node-27").count(), 1);

    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let store = cx.new(|cx| {
        UiStore::new(
            Arc::clone(&snapshots),
            telemetry_source,
            rt.handle().clone(),
            cx,
        )
    });
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    let opts = cx.read(|cx| sized_window_options(1200.0, 1200.0, cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window_handle, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });
    let mut visual_cx = VisualTestContext::from_window(window_handle, cx);
    visual_cx.run_until_parked();

    // 1. Expand the Active Exit Node inline quick-switch collapsible and verify:
    //    - 24 chips render (`opt-0`..`opt-23`, no `opt-24`), with `opt-0` selected (pinned `node-27`),
    //    - `overview-outbound-test-group` and `overview-outbound-more` render in the bottom footer.
    let collapsible_trigger_id =
        ElementId::from((ElementId::from("overview-outbound-collapsible"), "trigger"));
    let expand_bounds = visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        gpui_base::test_support::find(window, &[], &collapsible_trigger_id)
            .expect("collapsible trigger must render")
            .bounds()
    });
    let expand_center = gpui::point(expand_bounds.left() + px(48.0), expand_bounds.center().y);
    visual_cx.simulate_click(expand_center, Modifiers::default());
    visual_cx.run_until_parked();

    let test_group_bounds = visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        let opt0 = gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from((ElementId::from("overview-outbound-opt-0"), "activate")),
        )
        .expect("pinned active node chip opt-0 must render");
        assert_eq!(
            opt0.checked(),
            Some(true),
            "pinned active node (node-27) must be selected at opt-0"
        );
        let opt23 = gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from((ElementId::from("overview-outbound-opt-23"), "activate")),
        )
        .expect("24th chip opt-23 must render");
        assert_ne!(opt23.checked(), Some(true));
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from((ElementId::from("overview-outbound-opt-24"), "activate")),
            )
            .is_none(),
            "inline quick-switch must cap at 24 chips"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &ElementId::from("overview-outbound-more"),)
                .is_some(),
            "All Proxies overflow button must render when group has >24 nodes"
        );
        let test_group_btn = gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("overview-outbound-test-group"),
        )
        .expect("Test Group button must render inside expanded quick-switch footer");
        assert_ne!(test_group_btn.disabled(), Some(true));
        test_group_btn.bounds()
    });

    // Clicking Test Group dispatches TestGroupDelay through the coordinator to the kernel.
    visual_cx.simulate_click(test_group_bounds.center(), Modifiers::default());
    visual_cx.run_until_parked();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if !kernel.tested_nodes.lock().unwrap().is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "clicking overview-outbound-test-group must trigger kernel test_delay calls"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // 2. Select Fish in Overview's terminal proxy split button dropdown -> persists to `local.toml`
    //    and is immediately shared with Overview copy and Titlebar Kernel menu copy.
    let overview_split_bounds = visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("overview-terminal-proxy-split"),
        )
        .expect("overview terminal proxy split button must render")
        .bounds()
    });
    let overview_menu_click = gpui::point(
        overview_split_bounds.right() - px(14.0),
        overview_split_bounds.center().y,
    );
    visual_cx.simulate_click(overview_menu_click, Modifiers::default());
    visual_cx.run_until_parked();

    let fish_item_bounds = visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("overview-terminal-shell-fish"),
        )
        .expect("overview-terminal-shell-fish menu item must render")
        .bounds()
    });
    visual_cx.simulate_click(fish_item_bounds.center(), Modifiers::default());
    visual_cx.run_until_parked();

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual_cx.run_until_parked();
        if visual_cx
            .read(|cx| store.read(cx).settings().local.terminal_shell.as_deref() == Some("fish"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for persisted local.terminal_shell == fish"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let persisted_local = ConfigManager::open(dir.path())
        .unwrap()
        .load_local()
        .unwrap();
    assert_eq!(persisted_local.terminal_shell.as_deref(), Some("fish"));
    assert_eq!(persisted_local.schema_version, 1);

    // Clicking Titlebar Kernel menu -> Copy Terminal Proxy uses the shared Fish shell with no_proxy.
    let kernel_split_bounds = visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        gpui_base::test_support::find(window, &[], &ElementId::from("verve-kernel-split-btn"))
            .expect("titlebar kernel split button must render")
            .bounds()
    });
    let kernel_menu_click = gpui::point(
        kernel_split_bounds.right() - px(14.0),
        kernel_split_bounds.center().y,
    );
    visual_cx.simulate_click(kernel_menu_click, Modifiers::default());
    visual_cx.run_until_parked();

    let copy_item_bounds = visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        gpui_base::test_support::find(window, &[], &ElementId::from("kernel-menu-copy-proxy"))
            .expect("kernel-menu-copy-proxy menu item must render")
            .bounds()
    });
    visual_cx.simulate_click(copy_item_bounds.center(), Modifiers::default());
    visual_cx.run_until_parked();

    let copied = visual_cx
        .read(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
        .expect("titlebar copy must write clipboard");
    assert_eq!(
        copied,
        format_terminal_proxy_command(TerminalShell::Fish, "127.0.0.1", 7897)
    );
    assert!(copied.contains("set -x no_proxy localhost,127.0.0.1,::1"));

    // Updating `local.terminal_shell` externally to Zsh syncs back into Overview's copy button.
    rt.block_on(async {
        handle
            .bus()
            .set_terminal_shell(Some("zsh".into()))
            .await
            .expect("set terminal_shell zsh");
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual_cx.run_until_parked();
        if visual_cx
            .read(|cx| store.read(cx).settings().local.terminal_shell.as_deref() == Some("zsh"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for UiStore local.terminal_shell == zsh"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let overview_copy_bounds = visual_cx.update(|window, cx| {
        let _ = window.draw(cx);
        gpui_base::test_support::find(
            window,
            &[],
            &ElementId::from("overview-terminal-proxy-split"),
        )
        .expect("overview terminal proxy split button must render")
        .bounds()
    });
    let overview_copy_click = gpui::point(
        overview_copy_bounds.left() + px(24.0),
        overview_copy_bounds.center().y,
    );
    visual_cx.simulate_click(overview_copy_click, Modifiers::default());
    visual_cx.run_until_parked();
    let overview_copied = visual_cx
        .read(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
        .expect("overview copy must write clipboard");
    assert_eq!(
        overview_copied,
        format_terminal_proxy_command(TerminalShell::Zsh, "127.0.0.1", 7897)
    );
    assert!(overview_copied.contains("no_proxy=localhost,127.0.0.1,::1"));

    drop(shell);
    visual_cx.update(|window, _| {
        window.remove_window();
    });
    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}
