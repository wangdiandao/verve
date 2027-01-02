//! Headless `#[gpui::test]` integration suite for `ProxiesView` (`0.0.3`):
//! multi-group rendering with zero element ID collisions, bilingual localization,
//! collapse/expand, per-group sort modes, global search filtering, locate-selected,
//! empty states, and real `verve-core` command integration.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
    Window, div,
};
use verve_app::features::proxies::{ProxiesView, ProxySortMode, visible_groups_for_mode};
use verve_app::{
    AppShell, CommandDispatcher, SideSheetHost, TelemetrySource, UiStore,
    default_main_window_options,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyMode, ProxyNode,
    ProxyProviderInfo, ProxyTopology, RuleSnapshot, TelemetryKind, TelemetryStream,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{AppCoordinator, CoordinatorConfig, OverrideTarget};
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, apply_theme, build_material_theme, init_ui_kit,
};

static LOCALE_TEST_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Clone)]
struct MultiGroupTestKernel {
    selected: Arc<Mutex<BTreeMap<String, String>>>,
    tested_nodes: Arc<Mutex<Vec<String>>>,
    providers: Arc<Mutex<Vec<ProxyProviderInfo>>>,
    updated_providers: Arc<Mutex<Vec<(ProviderKind, String)>>>,
    health_checked_providers: Arc<Mutex<Vec<(String, String)>>>,
}

impl Default for MultiGroupTestKernel {
    fn default() -> Self {
        let mut selected = BTreeMap::new();
        selected.insert("Proxy".into(), "hk-01".into());
        selected.insert("Auto".into(), "jp-01".into());
        selected.insert("Streaming".into(), "us-01".into());
        Self {
            selected: Arc::new(Mutex::new(selected)),
            tested_nodes: Arc::new(Mutex::new(Vec::new())),
            providers: Arc::new(Mutex::new(Vec::new())),
            updated_providers: Arc::new(Mutex::new(Vec::new())),
            health_checked_providers: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl MultiGroupTestKernel {
    fn build_topology(&self) -> ProxyTopology {
        let selected = self.selected.lock().unwrap();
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
                protocol: "Shadowsocks".into(),
                udp: true,
                latest_delay_ms: Some(26),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        nodes.insert(
            "us-01".into(),
            ProxyNode {
                name: "us-01".into(),
                protocol: "trojan".into(),
                udp: false,
                latest_delay_ms: Some(185),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        nodes.insert(
            "sg-untested".into(),
            ProxyNode {
                name: "sg-untested".into(),
                protocol: "vmess".into(),
                udp: false,
                latest_delay_ms: None,
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );

        ProxyTopology {
            groups: vec![
                ProxyGroup {
                    name: "Proxy".into(),
                    kind: ProxyGroupKind::Select,
                    now: selected.get("Proxy").cloned(),
                    fixed: None,
                    all: vec![
                        "hk-01".into(),
                        "jp-01".into(),
                        "us-01".into(),
                        "sg-untested".into(),
                        "DIRECT".into(),
                    ],
                    hidden: false,
                    test_url: None,
                },
                ProxyGroup {
                    name: "Auto".into(),
                    kind: ProxyGroupKind::UrlTest,
                    now: selected.get("Auto").cloned(),
                    fixed: None,
                    all: vec!["hk-01".into(), "jp-01".into(), "us-01".into()],
                    hidden: false,
                    test_url: None,
                },
                ProxyGroup {
                    name: "Streaming".into(),
                    kind: ProxyGroupKind::Fallback,
                    now: selected.get("Streaming").cloned(),
                    fixed: None,
                    all: vec!["us-01".into(), "hk-01".into()],
                    hidden: false,
                    test_url: None,
                },
                ProxyGroup {
                    name: "HiddenInternal".into(),
                    kind: ProxyGroupKind::Select,
                    now: Some("DIRECT".into()),
                    fixed: None,
                    all: vec!["DIRECT".into()],
                    hidden: true,
                    test_url: None,
                },
                ProxyGroup {
                    name: "GLOBAL".into(),
                    kind: ProxyGroupKind::Select,
                    now: Some("Proxy".into()),
                    fixed: None,
                    all: vec![
                        "Proxy".into(),
                        "Auto".into(),
                        "Streaming".into(),
                        "hk-01".into(),
                        "DIRECT".into(),
                    ],
                    hidden: false,
                    test_url: None,
                },
            ],
            nodes,
        }
    }
}

impl ProxyKernel for MultiGroupTestKernel {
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
        Ok(self.build_topology())
    }

    async fn fetch_proxy_providers(&self) -> Result<Vec<ProxyProviderInfo>, KernelError> {
        Ok(self.providers.lock().unwrap().clone())
    }

    async fn health_check_proxy_provider(
        &self,
        name: &str,
        url: &str,
        _timeout: Duration,
    ) -> Result<(), KernelError> {
        self.health_checked_providers
            .lock()
            .unwrap()
            .push((name.to_owned(), url.to_owned()));
        Ok(())
    }

    async fn select_proxy(&self, group: &str, name: &str) -> Result<(), KernelError> {
        self.selected
            .lock()
            .unwrap()
            .insert(group.to_owned(), name.to_owned());
        Ok(())
    }

    async fn test_delay(
        &self,
        name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        self.tested_nodes.lock().unwrap().push(name.to_owned());
        let delay = match name {
            "jp-01" => 24,
            "hk-01" => 39,
            "us-01" => 172,
            _ => 95,
        };
        Ok(delay)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(RuleSnapshot::default())
    }

    async fn update_provider(&self, kind: ProviderKind, name: &str) -> Result<(), KernelError> {
        self.updated_providers
            .lock()
            .unwrap()
            .push((kind, name.to_owned()));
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

#[gpui::test]
fn proxies_view_renders_multi_group_grid_search_sort_collapse_locate_and_bilingual(
    cx: &mut TestAppContext,
) {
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
    let kernel = Arc::new(MultiGroupTestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-proxies"),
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
    let toast_rx = commands.subscribe_toasts();

    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, view) = cx.open_material_window(opts, move |window, cx| {
        let shell_entity = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell = shell_entity.read(cx).shell_handle().clone();
        cx.new(|cx| ProxiesView::new(store_c, cmds_c, shell, cx))
    });

    // 1. Render initial empty state (kernel stopped) cleanly.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("stopped empty state draw must succeed");

    // 1b. Render kernel-running empty state (no groups loaded yet) cleanly.
    snapshots.publish_runtime(|rt_slice| {
        rt_slice.kernel_running = true;
        rt_slice.proxy_mode = ProxyMode::Rule;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore reflects kernel running",
        |cx| cx.read(|cx| store.read(cx).runtime().kernel_running),
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("running empty state draw must succeed");

    // 2. Populate multi-group topology (with overlapping node names across 3 visible groups + 1 hidden + GLOBAL)
    //    and verify zero GPUI element ID collisions!
    let topo = kernel.build_topology();
    snapshots.publish_proxies(|p| {
        p.groups = topo.groups;
        p.nodes = topo.nodes;
    });

    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives multi-group proxies",
        |cx| cx.read(|cx| store.read(cx).proxies().groups.len() == 5),
    );

    // Draw in zh-CN Light mode.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("zh-CN multi-group draw must succeed with zero ID collisions");

    // 3. Switch to en-US and Dark mode, draw again.
    verve_app::i18n::apply_locale("en-US");
    cx.update(|cx| {
        let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
        apply_theme(dark, cx);
    });
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("en-US dark multi-group draw must succeed");

    // 4. Test per-group collapse & expand.
    cx.update_window(window, |_, window, cx| {
        assert!(!view.read(cx).is_group_collapsed("Proxy"));
        view.update(cx, |v, cx| v.toggle_group_collapsed("Proxy", cx));
        assert!(view.read(cx).is_group_collapsed("Proxy"));
        assert!(!view.read(cx).is_group_collapsed("Auto"));
        let _ = window.draw(cx);

        view.update(cx, |v, cx| v.toggle_group_collapsed("Proxy", cx));
        assert!(!view.read(cx).is_group_collapsed("Proxy"));
        let _ = window.draw(cx);
    })
    .expect("collapse/expand draw must succeed");

    // 5. Test per-group sort modes (Default -> Latency -> Name -> Default).
    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            view.read(cx).group_sort_mode("Proxy"),
            ProxySortMode::Default
        );
        view.update(cx, |v, cx| v.cycle_group_sort_mode("Proxy", cx));
        assert_eq!(
            view.read(cx).group_sort_mode("Proxy"),
            ProxySortMode::Latency
        );
        let _ = window.draw(cx);

        view.update(cx, |v, cx| v.cycle_group_sort_mode("Proxy", cx));
        assert_eq!(view.read(cx).group_sort_mode("Proxy"), ProxySortMode::Name);
        let _ = window.draw(cx);

        view.update(cx, |v, cx| {
            v.set_group_sort_mode("Proxy", ProxySortMode::Default, cx)
        });
        assert_eq!(
            view.read(cx).group_sort_mode("Proxy"),
            ProxySortMode::Default
        );
        let _ = window.draw(cx);
    })
    .expect("sort mode transitions must draw cleanly");

    // 6. Test toggleable pill search bar + global search filtering (partial match + zero-match empty state + clear search).
    cx.update_window(window, |_, window, cx| {
        assert!(!view.read(cx).is_search_open());
        view.update(cx, |v, cx| v.toggle_search_open(window, cx));
        assert!(view.read(cx).is_search_open());
        let _ = window.draw(cx);

        view.update(cx, |v, cx| v.set_search_query("trojan", window, cx));
        assert_eq!(view.read(cx).search_query(), "trojan");
        let _ = window.draw(cx);

        // Zero matching nodes -> renders search empty state.
        view.update(cx, |v, cx| {
            v.set_search_query("zzz-no-such-node", window, cx)
        });
        let _ = window.draw(cx);

        view.update(cx, |v, cx| v.toggle_search_open(window, cx));
        assert!(!view.read(cx).is_search_open());
        assert!(view.read(cx).search_query().is_empty());
        let _ = window.draw(cx);
    })
    .expect("search filtering & empty state must draw cleanly");

    // 6b. Test group-chip jump (`focus_group`), dock-level sort-all, and simultaneous MorphLoader
    //     rendering across overlapping nodes in multiple groups (zero GPUI element ID collisions).
    cx.update_window(window, |_, window, cx| {
        assert!(view.update(cx, |v, cx| v.focus_group("Streaming", window, cx)));
        assert_eq!(view.read(cx).highlighted_group(), Some("Streaming"));
        view.update(cx, |v, cx| {
            v.set_all_visible_sort_mode(ProxySortMode::Latency, cx)
        });
        assert_eq!(
            view.read(cx).group_sort_mode("Streaming"),
            ProxySortMode::Latency
        );
        let _ = window.draw(cx);

        view.update(cx, |v, cx| {
            v.set_all_visible_sort_mode(ProxySortMode::Default, cx)
        });
        let _ = window.draw(cx);
    })
    .expect("group chip focus and dock sort-all must draw cleanly");

    snapshots.publish_proxies(|p| {
        p.delay_testing.insert("hk-01".to_owned());
        if let Some(auto_group) = p.groups.iter_mut().find(|g| g.name == "Auto") {
            auto_group.fixed = Some("hk-01".to_owned());
        }
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore reflects delay_testing on overlapping node hk-01",
        |cx| cx.read(|cx| store.read(cx).proxies().delay_testing.contains("hk-01")),
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("active MorphLoader and pinned badge across multi-group tiles must draw cleanly");
    snapshots.publish_proxies(|p| {
        p.delay_testing.remove("hk-01");
        if let Some(auto_group) = p.groups.iter_mut().find(|g| g.name == "Auto") {
            auto_group.fixed = None;
        }
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore clears delay_testing on hk-01",
        |cx| cx.read(|cx| !store.read(cx).proxies().delay_testing.contains("hk-01")),
    );

    // 7. Test locate-selected: collapses group + hides selected node via search, then locates it.
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.toggle_group_collapsed("Proxy", cx);
            v.set_search_query("trojan", window, cx);
        });
        assert!(view.read(cx).is_group_collapsed("Proxy"));
        assert_eq!(view.read(cx).search_query(), "trojan");

        let located = view.update(cx, |v, cx| v.locate_selected_node("Proxy", window, cx));
        assert_eq!(located.as_deref(), Some("hk-01"));
        assert!(!view.read(cx).is_group_collapsed("Proxy"));
        assert!(
            view.read(cx).search_query().is_empty(),
            "locate must clear a search filter that hides the active node"
        );
        assert_eq!(view.read(cx).highlighted_target(), Some(("Proxy", "hk-01")));
        let _ = window.draw(cx);
    })
    .expect("locate selected node must expand, clear hiding filter, highlight, and draw");

    let toast = toast_rx
        .try_recv()
        .expect("locate_selected_node must emit an info toast");
    assert!(!toast.is_error);
    assert!(toast.message.contains("hk-01"));

    // 8. Test real coordinator command: refresh_proxies + test_all_groups_delay + select_proxy.
    commands.select_proxy("Proxy", "jp-01");
    wait_until(
        cx,
        Duration::from_secs(2),
        "select_proxy updates Proxy group active node",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .proxies()
                    .groups
                    .iter()
                    .find(|g| g.name == "Proxy")
                    .and_then(|g| g.now.as_deref())
                    == Some("jp-01")
            })
        },
    );

    commands.test_all_groups_delay(
        "http://www.gstatic.com/generate_204",
        Duration::from_secs(5),
    );
    wait_until(
        cx,
        Duration::from_secs(2),
        "test_all_groups_delay probes leaf nodes",
        |_| !kernel.tested_nodes.lock().unwrap().is_empty(),
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("post-command redraw must succeed");

    // 8b. The list is virtualized over cached rows: a latency-only update patches badges without
    //     rebuilding the layout, while a structural input (sort) rebuilds it.
    let (rows_before, builds_before) = cx.read(|cx| {
        let v = view.read(cx);
        (v.list_layout().rows.clone(), v.layout_build_count())
    });
    assert!(
        rows_before.iter().any(|row| matches!(
            row,
            verve_app::features::proxies::ProxyListRow::Nodes { .. }
        )),
        "groups are flattened into node rows"
    );
    let revision_before = cx.read(|cx| store.read(cx).proxies().revision);
    snapshots.publish_proxies(|p| {
        if let Some(node) = p.nodes.get_mut("us-01") {
            node.latest_delay_ms = Some(7);
        }
    });
    wait_until(cx, Duration::from_secs(2), "delay-only update", |cx| {
        cx.read(|cx| store.read(cx).proxies().revision != revision_before)
    });
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).layout_build_count(), builds_before);
        assert_eq!(view.read(cx).list_layout().rows, rows_before);
        view.update(cx, |v, cx| {
            v.set_group_sort_mode("Proxy", ProxySortMode::Latency, cx)
        });
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).layout_build_count(), builds_before + 1);
        view.update(cx, |v, cx| {
            v.set_group_sort_mode("Proxy", ProxySortMode::Default, cx)
        });
        let _ = window.draw(cx);
    })
    .expect("virtualized list redraw must succeed");

    // 9. Test Global mode (focuses GLOBAL) and Rule mode (hides GLOBAL, preserves profile order).
    let snap = snapshots.snapshot();
    let rule_visible: Vec<&str> = visible_groups_for_mode(&snap.proxies.groups, ProxyMode::Rule)
        .into_iter()
        .map(|g| g.name.as_str())
        .collect();
    assert_eq!(rule_visible, vec!["Proxy", "Auto", "Streaming"]);
    let global_visible: Vec<&str> =
        visible_groups_for_mode(&snap.proxies.groups, ProxyMode::Global)
            .into_iter()
            .map(|g| g.name.as_str())
            .collect();
    assert_eq!(global_visible, vec!["GLOBAL"]);

    snapshots.publish_runtime(|rt_slice| {
        rt_slice.proxy_mode = ProxyMode::Global;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore reflects Global mode",
        |cx| cx.read(|cx| store.read(cx).runtime().proxy_mode == ProxyMode::Global),
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("Global mode view must draw cleanly");

    // 10. Test Direct mode empty state.
    snapshots.publish_runtime(|rt_slice| {
        rt_slice.proxy_mode = ProxyMode::Direct;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore reflects Direct mode",
        |cx| cx.read(|cx| store.read(cx).runtime().proxy_mode == ProxyMode::Direct),
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("Direct mode empty state must draw cleanly");

    // 11. Test clickable LatencyBadge probe (stops click propagation so node is NOT selected),
    //     streamlined FloatingActionDock actions, smooth Collapsible + SearchBar::inline motion,
    //     and Effects/Fast card tonal crossfade with reduce_motion = false settling to 0fps.
    snapshots.publish_runtime(|rt_slice| {
        rt_slice.proxy_mode = ProxyMode::Rule;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore returns to Rule mode and prior delay test batch settles",
        |cx| {
            cx.read(|cx| {
                store.read(cx).runtime().proxy_mode == ProxyMode::Rule
                    && store.read(cx).proxies().delay_testing.is_empty()
            })
        },
    );
    cx.update(|cx| cx.set_reduce_motion(false));
    kernel.tested_nodes.lock().unwrap().clear();

    use gpui::{ElementId, Role};
    use gpui_material::test::{TestQueryExt as _, TestWindowExt as _};

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let elements = window.elements();
        let has_id = |needle: &'static str| {
            let target = ElementId::Name(needle.into());
            elements.iter().any(|el| el.path().contains(&target))
        };

        // Streamlined FloatingActionDock: keeps global Search, Test All, Refresh, Providers
        // and omits per-group Sort & Locate (which live on each group header).
        assert!(has_id("proxies-dock-search"));
        assert!(has_id("proxies-test-all"));
        assert!(has_id("proxies-refresh"));
        assert!(has_id("proxies-providers"));
        assert!(!has_id("proxies-dock-sort"));
        assert!(!has_id("proxies-dock-locate"));

        // Click the LatencyBadge on the first unselected node ("hk-01", slot 0-0 since Proxy.now == "jp-01").
        window.click("proxy-probe-0-0", cx);
    })
    .expect("clickable LatencyBadge probe dispatch must succeed");

    wait_until(
        cx,
        Duration::from_secs(2),
        "clicking LatencyBadge triggers single-node test_delay without selecting node",
        |_| {
            kernel
                .tested_nodes
                .lock()
                .unwrap()
                .iter()
                .any(|n| n == "hk-01")
        },
    );
    // Verify click propagation was stopped: Proxy active selection remains "jp-01".
    let proxy_selected_after_badge_click = cx.read(|cx| {
        store
            .read(cx)
            .proxies()
            .groups
            .iter()
            .find(|g| g.name == "Proxy")
            .and_then(|g| g.now.clone())
    });
    assert_eq!(
        proxy_selected_after_badge_click.as_deref(),
        Some("jp-01"),
        "clicking LatencyBadge must probe without selecting the parent node card"
    );

    // Smooth open & close of native Collapsible + SearchBar::inline + card tonal crossfade.
    // Ensure search starts closed (step 7's set_search_query left search_open = true).
    cx.update_window(window, |_, window, cx| {
        if view.read(cx).is_search_open() {
            view.update(cx, |v, cx| v.toggle_search_open(window, cx));
        }
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    for _ in 0..60 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        let pending = cx
            .update_window(window, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        if pending == 0 {
            break;
        }
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }

    cx.update_window(window, |_, window, cx| {
        assert!(!view.read(cx).is_search_open());
        view.update(cx, |v, cx| v.toggle_search_open(window, cx));
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            !window.find_all_by_role(Role::Search).is_empty(),
            "SearchBar::inline must render Role::Search when opened"
        );
    })
    .expect("opening SearchBar::inline must draw cleanly");

    for _ in 0..60 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        let pending = cx
            .update_window(window, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        if pending == 0 {
            break;
        }
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }

    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.toggle_search_open(window, cx));
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .expect("closing SearchBar::inline must animate cleanly");

    let mut close_frames = 0usize;
    for _ in 0..60 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        let pending = cx
            .update_window(window, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        if pending == 0 {
            break;
        }
        close_frames += 1;
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }

    cx.update_window(window, |_, window, cx| {
        let found = window.find_all_by_role(Role::Search);
        let next_pending = window.simulate_next_frame(cx);
        assert!(
            found.is_empty(),
            "SearchBar::inline must unmount after closing Collapsible settles (open={}, close_frames={}, next_pending={}, found={:?})",
            view.read(cx).is_search_open(),
            close_frames,
            next_pending,
            found.iter().map(|e| e.path()).collect::<Vec<_>>(),
        );
        assert_eq!(
            next_pending,
            0,
            "ProxiesView must settle to 0fps idle with no pending animation frames"
        );
    })
    .unwrap();

    // Restore default locale and shut down cleanly.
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

struct ProxiesWithSheetHost {
    view: Entity<ProxiesView>,
    sheet_host: Entity<SideSheetHost>,
}

impl Render for ProxiesWithSheetHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(self.view.clone())
            .child(self.sheet_host.clone())
    }
}

#[gpui::test]
fn proxies_providers_sheet_renders_empty_populated_quota_and_dispatches_commands(
    cx: &mut TestAppContext,
) {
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
    let kernel = Arc::new(MultiGroupTestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-test-providers-sheet"),
                system_proxy_backend: Some(sysproxy_backend),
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
    let toast_rx = commands.subscribe_toasts();

    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
    });

    let view_ref: Rc<RefCell<Option<Entity<ProxiesView>>>> = Rc::new(RefCell::new(None));
    let host_ref: Rc<RefCell<Option<Entity<SideSheetHost>>>> = Rc::new(RefCell::new(None));
    let view_cap = Rc::clone(&view_ref);
    let host_cap = Rc::clone(&host_ref);

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let shell_entity = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell = shell_entity.read(cx).shell_handle().clone();
        let sheet_host = shell_entity.read(cx).sheet_host().clone();
        let view = cx.new(|cx| ProxiesView::new(store_c, cmds_c, shell, cx));
        cx.new(|_| ProxiesWithSheetHost { view, sheet_host })
    });
    let _ = (&view_cap, &host_cap);
    *view_cap.borrow_mut() = Some(cx.read(|cx| host.read(cx).view.clone()));
    *host_cap.borrow_mut() = Some(cx.read(|cx| host.read(cx).sheet_host.clone()));

    let view = view_ref.borrow().clone().expect("ProxiesView captured");
    let sheet_host = host_ref.borrow().clone().expect("SideSheetHost captured");

    // 1. Open providers sheet while providers list is empty & kernel stopped -> draws empty state in zh-CN & en-US.
    let sheet = cx
        .update_window(window, |_, window, cx| {
            let sheet = view.update(cx, |v, cx| v.open_providers_sheet(window, cx));
            assert!(sheet_host.read(cx).is_open(cx));
            let _ = window.draw(cx);
            sheet
        })
        .expect("empty providers sheet zh-CN draw must succeed");

    verve_app::i18n::apply_locale("en-US");
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("empty providers sheet en-US draw must succeed");

    // 2. Populate kernel providers (one with subscription quota & expiry, one File provider without quota)
    //    and mark kernel running; re-open sheet so `open_providers_sheet` triggers `refresh_proxy_providers`.
    *kernel.providers.lock().unwrap() = vec![
        ProxyProviderInfo {
            name: "airport-main".into(),
            vehicle_type: "HTTP".into(),
            proxies: vec!["hk-01".into(), "jp-01".into(), "unknown-edge".into()],
            updated_at: Some("2026-11-29T10:30:00Z".into()),
            subscription_upload: Some(2 * 1024 * 1024 * 1024),
            subscription_download: Some(18 * 1024 * 1024 * 1024),
            subscription_total: Some(100 * 1024 * 1024 * 1024),
            subscription_expire: Some(1_830_297_600),
        },
        ProxyProviderInfo {
            name: "local-backup".into(),
            vehicle_type: "File".into(),
            proxies: vec!["us-01".into()],
            updated_at: None,
            subscription_upload: None,
            subscription_download: None,
            subscription_total: None,
            subscription_expire: None,
        },
    ];

    let topo = kernel.build_topology();
    snapshots.publish_proxies(|p| {
        p.groups = topo.groups;
        p.nodes = topo.nodes;
    });
    snapshots.publish_runtime(|rt_slice| {
        rt_slice.kernel_running = true;
        rt_slice.proxy_mode = ProxyMode::Rule;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore reflects running kernel and topology",
        |cx| {
            cx.read(|cx| {
                store.read(cx).runtime().kernel_running
                    && !store.read(cx).proxies().nodes.is_empty()
            })
        },
    );

    // The group inspector reads live topology and never triggers a test on open.
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.open_group_details("Auto", window, cx));
        assert!(sheet_host.read(cx).is_open(cx));
        let _ = window.draw(cx);
        assert!(gpui_base::test_support::find(window, &[], &"probe-target".into()).is_some());
        assert!(gpui_base::test_support::find(window, &[], &"service-GitHub".into()).is_some());
        assert!(gpui_base::test_support::find(window, &[], &"service-run".into()).is_none());
    })
    .expect("draw automatic group details");
    snapshots.publish_proxies(|p| {
        let group = p.groups.iter_mut().find(|g| g.name == "Auto").unwrap();
        group.fixed = Some("hk-01".into());
        group.now = Some("hk-01".into());
        group.test_url = Some("https://user:pass@probe.example.org/private?token=hidden".into());
        p.nodes.get_mut("hk-01").unwrap().dialer_proxy = Some("jp-01".into());
        p.nodes.get_mut("jp-01").unwrap().dialer_proxy = Some("Auto".into());
        p.nodes.get_mut("hk-01").unwrap().delay_tested_at_unix_secs = Some(1_700_000_000);
    });
    wait_until(cx, Duration::from_secs(2), "pinned group updated", |cx| {
        cx.read(|cx| {
            store
                .read(cx)
                .proxies()
                .groups
                .iter()
                .any(|g| g.name == "Auto" && g.fixed.as_deref() == Some("hk-01"))
        })
    });
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &("chain-relay", 1usize).into()).is_some()
        );
        assert!(
            gpui_base::test_support::find(window, &[], &("chain-cycle", 2usize).into()).is_some()
        );
        assert!(gpui_base::test_support::find(window, &[], &"probe-target".into()).is_none());
        view.update(cx, |v, cx| v.open_group_details("removed", window, cx));
        let _ = window.draw(cx);
    })
    .expect("draw pinned and missing groups");
    assert!(kernel.tested_nodes.lock().unwrap().is_empty());

    let sheet = cx
        .update_window(window, |_, window, cx| {
            let next_sheet = view.update(cx, |v, cx| v.open_providers_sheet(window, cx));
            let _ = window.draw(cx);
            drop(sheet);
            next_sheet
        })
        .expect("re-opening providers sheet must succeed");

    wait_until(
        cx,
        Duration::from_secs(2),
        "open_providers_sheet refreshes proxy providers from kernel",
        |cx| cx.read(|cx| store.read(cx).proxies().providers.len() == 2),
    );

    // 3. Draw populated providers sheet across en-US / zh-CN and Light / Dark themes,
    //    and toggle node list expansion to exercise LatencyBadge resolution (known + unknown).
    for (locale, mode) in [
        ("en-US", AppearanceMode::Light),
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
        cx.update_window(window, |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("populated providers sheet collapsed draw must succeed");
    }

    cx.update_window(window, |_, window, cx| {
        assert!(!sheet.read(cx).is_provider_expanded("airport-main"));
        sheet.update(cx, |s, cx| s.toggle_provider_expanded("airport-main", cx));
        assert!(sheet.read(cx).is_provider_expanded("airport-main"));
        let _ = window.draw(cx);
    })
    .expect("expand provider node list draw must succeed");

    // 3b. Mark a provider node as currently delay-testing and verify ProxyProvidersSheet draws cleanly
    // with the MorphLoader indicator on both the provider header and expanded node row.
    snapshots.publish_proxies(|p| {
        p.delay_testing.insert("hk-01".to_owned());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore reflects delay_testing for provider node hk-01",
        |cx| cx.read(|cx| store.read(cx).proxies().delay_testing.contains("hk-01")),
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("provider sheet with active delay_testing MorphLoader must draw cleanly");

    snapshots.publish_proxies(|p| {
        p.delay_testing.remove("hk-01");
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore clears delay_testing for provider node hk-01",
        |cx| cx.read(|cx| !store.read(cx).proxies().delay_testing.contains("hk-01")),
    );
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| s.toggle_provider_expanded("airport-main", cx));
        assert!(!sheet.read(cx).is_provider_expanded("airport-main"));
        let _ = window.draw(cx);
    })
    .expect("collapse provider node list draw must succeed");

    // 4. Dispatch health check, single-provider update, and update-all commands.
    cx.update(|cx| {
        let s = sheet.read(cx);
        s.health_check_provider("airport-main", cx);
        s.update_provider("airport-main");
        s.update_all_providers();
    });

    wait_until(
        cx,
        Duration::from_secs(2),
        "health check and provider update commands reach kernel",
        |_| {
            !kernel.health_checked_providers.lock().unwrap().is_empty()
                && kernel.updated_providers.lock().unwrap().len() >= 3
        },
    );

    let health_calls = kernel.health_checked_providers.lock().unwrap().clone();
    assert_eq!(health_calls[0].0, "airport-main");
    assert!(health_calls[0].1.starts_with("http"));

    let update_calls = kernel.updated_providers.lock().unwrap().clone();
    assert!(update_calls.contains(&(ProviderKind::Proxy, "airport-main".into())));
    assert!(update_calls.contains(&(ProviderKind::Proxy, "local-backup".into())));

    let mut toasts = Vec::new();
    while let Ok(t) = toast_rx.try_recv() {
        toasts.push(t);
    }
    assert!(
        toasts.len() >= 3 && toasts.iter().all(|t| !t.is_error),
        "expected info toasts for health check, single update, and update all; got {toasts:?}"
    );

    // 5. Verify CommandDispatcher::notify_error and Tokio request-response helpers from GPUI async task.
    commands.notify_error("bridge error toast");
    let err_toast = toast_rx.try_recv().expect("error toast must be delivered");
    assert!(err_toast.is_error);
    assert_eq!(err_toast.message, "bridge error toast");

    let resolved_path: Rc<RefCell<Option<std::path::PathBuf>>> = Rc::new(RefCell::new(None));
    let resolved_cap = Rc::clone(&resolved_path);
    let cmds_async = commands.clone();
    cx.update_window(window, |_, window, cx| {
        window
            .spawn(cx, async move |_| {
                let path = cmds_async
                    .resolve_override_file_path(OverrideTarget::GlobalMerge)
                    .await
                    .expect("resolve_override_file_path on Tokio must succeed");
                let content = cmds_async
                    .read_override_content(OverrideTarget::GlobalMerge)
                    .await
                    .expect("read_override_content on Tokio must succeed");
                assert!(content.is_empty());
                *resolved_cap.borrow_mut() = Some(path);
            })
            .detach();
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "GPUI window.spawn awaits Tokio request-response helpers",
        |_| resolved_path.borrow().is_some(),
    );

    // Restore default locale and shut down cleanly.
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
fn proxies_view_quick_filters_ctrl_f_delay_states_and_dialer_proxy(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    use verve_app::features::proxies::OpenProxiesSearch;
    use verve_core::kernel::ProxyDelayState;

    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = Arc::new(MultiGroupTestKernel::default());
    let mut handle = rt.block_on(async {
        let cfg = ConfigManager::open(dir.path()).expect("open config manager");
        AppCoordinator::spawn(
            cfg,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("b2-proxies-ui"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    snapshots.publish_runtime(|r| {
        r.kernel_running = true;
        r.proxy_mode = ProxyMode::Rule;
    });
    snapshots.publish_proxies(|p| {
        p.groups = vec![
            ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-relay".into()),
                fixed: None,
                all: vec![
                    "hk-relay".into(),
                    "jp-timeout".into(),
                    "sg-error".into(),
                    "us-untested".into(),
                ],
                hidden: false,
                test_url: None,
            },
            ProxyGroup {
                name: "Streaming".into(),
                kind: ProxyGroupKind::Select,
                now: Some("us-untested".into()),
                fixed: None,
                all: vec!["us-untested".into()],
                hidden: false,
                test_url: None,
            },
        ];
        p.nodes.insert(
            "hk-relay".into(),
            ProxyNode {
                name: "hk-relay".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(42),
                delay_state: ProxyDelayState::Measured { delay_ms: 42 },
                delay_tested_at_unix_secs: Some(1_000),
                dialer_proxy: Some("Entry-CN".into()),
                alive: true,
            },
        );
        p.nodes.insert(
            "jp-timeout".into(),
            ProxyNode {
                name: "jp-timeout".into(),
                protocol: "trojan".into(),
                udp: false,
                latest_delay_ms: None,
                delay_state: ProxyDelayState::Timeout,
                delay_tested_at_unix_secs: Some(1_700_000_000),
                dialer_proxy: None,
                alive: true,
            },
        );
        p.nodes.insert(
            "sg-error".into(),
            ProxyNode {
                name: "sg-error".into(),
                protocol: "ss".into(),
                udp: true,
                latest_delay_ms: None,
                delay_state: ProxyDelayState::Error,
                delay_tested_at_unix_secs: Some(1_700_000_000),
                dialer_proxy: None,
                alive: true,
            },
        );
        p.nodes.insert(
            "us-untested".into(),
            ProxyNode {
                name: "us-untested".into(),
                protocol: "vmess".into(),
                udp: false,
                latest_delay_ms: None,
                delay_state: ProxyDelayState::Untested,
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
    });

    cx.update(|cx| {
        let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
        init_ui_kit(dark, cx);
        cx.set_reduce_motion(true);
    });
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore loaded B2 proxies topology",
        |cx| cx.read(|cx| store.read(cx).proxies().groups.len() == 2),
    );

    use gpui_material::test::TestAppContextExt as _;
    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, view) = cx.open_material_window(opts, move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell_handle = shell.read(cx).shell_handle().clone();
        cx.new(|cx| ProxiesView::new(store_c, cmds_c, shell_handle, cx))
    });

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &"proxy-dialer-0-0".into()).is_some(),
            "hk-relay node card must render read-only dialer-proxy pill"
        );
        assert!(!view.read(cx).is_search_open());
        let focus_handle = view.read(cx).focus_handle().clone();
        focus_handle.focus(window, cx);
        let _ = window.draw(cx);
    })
    .unwrap();

    // Real scoped Ctrl+F keystroke opens & focuses collapsible search cleanly.
    {
        let mut vcx = gpui::VisualTestContext::from_window(window, cx);
        vcx.simulate_keystrokes("ctrl-f");
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            assert!(
                view.read(cx).is_search_open(),
                "Ctrl+F must open Proxies search bar"
            );
            assert!(
                gpui_base::test_support::find(
                    window,
                    &[],
                    &gpui::ElementId::from((
                        gpui::ElementId::from("proxies-filter-reachable"),
                        "activate",
                    )),
                )
                .is_some(),
                "Reachable quick-filter chip must render when search bar is open"
            );
            assert!(
                gpui_base::test_support::find(
                    window,
                    &[],
                    &gpui::ElementId::from((
                        gpui::ElementId::from("proxies-filter-udp"),
                        "activate",
                    )),
                )
                .is_some(),
                "UDP quick-filter chip must render when search bar is open"
            );
            assert!(
                gpui_base::test_support::find(
                    window,
                    &[],
                    &gpui::ElementId::from((
                        gpui::ElementId::from("proxies-filter-proto-0"),
                        "activate",
                    )),
                )
                .is_some(),
                "Dynamic protocol filter chips must render when >= 2 protocols exist"
            );
            let _ = OpenProxiesSearch;
        });
    }

    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.set_filter_reachable(true, cx);
            v.set_filter_udp(true, cx);
            v.set_search_query("entry-cn", window, cx);
        });
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).list_layout().groups.len(), 1);
        assert_eq!(view.read(cx).list_layout().groups[0].name, "Proxy");
        assert_eq!(
            view.read(cx).list_layout().groups[0].members,
            vec!["hk-relay"]
        );
        assert!(
            gpui_base::test_support::find(window, &[], &"proxies-filter-match-count".into())
                .is_some(),
            "Match-count pill must render while filters are active"
        );
        assert!(view.update(cx, |v, cx| v.focus_group("Proxy", window, cx)));
        assert!(view.read(cx).filter_reachable());
        assert!(view.read(cx).filter_udp());
        assert_eq!(view.read(cx).search_query(), "entry-cn");
    })
    .unwrap();

    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.set_filter_udp(false, cx);
            v.set_search_query("", window, cx);
            v.set_filter_reachable(true, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();
    snapshots.publish_proxies(|p| {
        p.delay_testing.insert("us-untested".into());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore marks us-untested in delay_testing",
        |cx| {
            cx.read(|cx| {
                store
                    .read(cx)
                    .proxies()
                    .delay_testing
                    .contains("us-untested")
            })
        },
    );
    let builds_while_testing = cx
        .update_window(window, |_, window, cx| {
            let _ = window.draw(cx);
            view.read(cx).layout_build_count()
        })
        .unwrap();
    snapshots.publish_proxies(|p| {
        if let Some(n) = p.nodes.get_mut("us-untested") {
            n.set_delay_state(
                ProxyDelayState::Measured { delay_ms: 88 },
                Some(1_700_000_001),
            );
        }
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives mid-batch delay for us-untested",
        |cx| {
            cx.read(|cx| store.read(cx).proxies().nodes["us-untested"].latest_delay_ms == Some(88))
        },
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(
            view.read(cx).layout_build_count(),
            builds_while_testing,
            "layout must stay locked while delay_testing is active under filter_reachable"
        );
    })
    .unwrap();

    snapshots.publish_proxies(|p| {
        p.delay_testing.clear();
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore clears delay_testing",
        |cx| cx.read(|cx| store.read(cx).proxies().delay_testing.is_empty()),
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(view.read(cx).layout_build_count(), builds_while_testing + 1);
        assert_eq!(view.read(cx).list_layout().groups.len(), 2);
    })
    .unwrap();

    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.set_filter_reachable(false, cx);
            v.set_filter_protocol(Some("trojan".into()), cx);
        });
        assert_eq!(view.read(cx).filter_protocol(), Some("trojan"));
        let located = view.update(cx, |v, cx| v.locate_selected_node("Proxy", window, cx));
        assert_eq!(located.as_deref(), Some("hk-relay"));
        assert_eq!(view.read(cx).filter_protocol(), None);
        let _ = window.draw(cx);
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn proxies_large_group_search_sort_redraw(cx: &mut TestAppContext) {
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
    let kernel = Arc::new(MultiGroupTestKernel::default());

    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("gpui-large-proxies"),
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

    snapshots.publish_runtime(|r| {
        r.kernel_running = true;
        r.proxy_mode = ProxyMode::Rule;
    });
    snapshots.publish_proxies(|p| {
        let mut topology = kernel.build_topology();
        let mut group = topology.groups.remove(0);
        group.all.clear();
        group.now = None;
        let template = topology.nodes.remove("hk-01").unwrap();
        for i in 0..10_000 {
            let name = format!("Node-{:04}", i * 7919 % 10000);
            group.all.push(name.clone());
            p.nodes.insert(
                name.clone(),
                ProxyNode {
                    name,
                    protocol: if i % 2 == 0 { "SS" } else { "VMess" }.into(),
                    latest_delay_ms: Some((i * 37 % 1000 + 1) as u16),
                    ..template.clone()
                },
            );
        }
        p.groups = vec![group];
    });
    let store: Entity<UiStore> = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, view) = cx.open_material_window(opts, move |window, cx| {
        let shell_entity = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell = shell_entity.read(cx).shell_handle().clone();
        cx.new(|cx| ProxiesView::new(store_c, cmds_c, shell, cx))
    });

    let count = std::env::var("VERVE_PROXY_SAMPLES")
        .map(|n| n.parse::<usize>().unwrap())
        .unwrap_or(1);
    assert!(count > 0);
    let mut samples = [vec![], vec![], vec![]];
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| v.open_and_focus_search(window, cx));
        let _ = window.draw(cx);
        for pass in 0..=count {
            let started = Instant::now();
            view.update(cx, |v, cx| {
                v.set_search_query(
                    if pass % 2 == 0 {
                        "node 123"
                    } else {
                        "node 987"
                    },
                    window,
                    cx,
                )
            });
            let _ = window.draw(cx);
            let search = started.elapsed();
            let results = &view.read(cx).list_layout().groups[0].members;
            assert!(
                results.len() < 100
                    && results.contains(
                        &if pass % 2 == 0 {
                            "Node-0123"
                        } else {
                            "Node-0987"
                        }
                        .to_owned()
                    )
            );
            view.update(cx, |v, cx| v.clear_search(window, cx));
            let _ = window.draw(cx);
            let started = Instant::now();
            view.update(cx, |v, cx| {
                v.set_group_sort_mode("Proxy", ProxySortMode::Latency, cx)
            });
            let _ = window.draw(cx);
            let sort = started.elapsed();
            assert_eq!(view.read(cx).list_layout().groups[0].members.len(), 10000);
            assert_eq!(
                view.read(cx).list_layout().groups[0].members[0],
                "Node-0000"
            );
            let builds = view.read(cx).layout_build_count();
            let started = Instant::now();
            let _ = window.draw(cx);
            let redraw = started.elapsed();
            assert_eq!(builds, view.read(cx).layout_build_count());
            if pass > 0 {
                for (series, elapsed) in samples.iter_mut().zip([search, sort, redraw]) {
                    series.push(elapsed.as_micros());
                }
            }
            view.update(cx, |v, cx| {
                v.set_group_sort_mode("Proxy", ProxySortMode::Default, cx)
            });
            let _ = window.draw(cx);
        }
        window.remove_window();
    })
    .unwrap();
    for (action, mut series) in ["search", "latency", "redraw"].into_iter().zip(samples) {
        series.sort_unstable();
        println!(
            "proxy {action} n={count} p50={}us p95={}us",
            series[(count - 1) / 2],
            series[(count * 95).div_ceil(100) - 1]
        );
    }
    cx.run_until_parked();
    rt.block_on(handle.shutdown()).unwrap();
}
