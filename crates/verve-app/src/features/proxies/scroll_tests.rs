//! Headless `#[gpui::test]` coverage for Proxies scroll-spy synchronization and
//! horizontal group chip strip scroll UX.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Entity, InputEvent, Modifiers, ScrollDelta, ScrollEvent, ScrollSource,
    TestAppContext, TouchPhase, point, px,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyMode, ProxyNode,
    ProxyProviderInfo, ProxyTopology, RuleSnapshot, TelemetryKind, TelemetryStream,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{AppCoordinator, CoordinatorConfig};
use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

use crate::bridge::{CommandDispatcher, TelemetrySource, UiStore};
use crate::shell::{AppShell, default_main_window_options};

use super::{FLOATING_DOCK_CLEARANCE_PX, ProxiesView, ScrollSpyLock, strip_scroll_affordance};

#[derive(Clone, Default)]
struct NoopScrollTestKernel;

impl ProxyKernel for NoopScrollTestKernel {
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
        Ok(ProxyTopology::default())
    }

    async fn fetch_proxy_providers(&self) -> Result<Vec<ProxyProviderInfo>, KernelError> {
        Ok(Vec::new())
    }

    async fn health_check_proxy_provider(
        &self,
        _name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<(), KernelError> {
        Ok(())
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

fn build_many_groups_topology(group_specs: &[(&str, usize)]) -> ProxyTopology {
    let mut nodes = BTreeMap::new();
    let mut groups = Vec::with_capacity(group_specs.len());
    for (g_ix, &(name, member_count)) in group_specs.iter().enumerate() {
        let mut all = Vec::with_capacity(member_count);
        for m_ix in 0..member_count {
            let node_name = format!("node-{g_ix:02}-{m_ix:02}");
            nodes.insert(
                node_name.clone(),
                ProxyNode {
                    name: node_name.clone(),
                    protocol: "vless".into(),
                    udp: m_ix % 2 == 0,
                    latest_delay_ms: Some(30 + (m_ix as u16) * 5),
                    delay_state: Default::default(),
                    delay_tested_at_unix_secs: None,
                    dialer_proxy: None,
                    alive: true,
                },
            );
            all.push(node_name);
        }
        groups.push(ProxyGroup {
            name: name.to_owned(),
            kind: ProxyGroupKind::Select,
            now: all.first().cloned(),
            fixed: None,
            all,
            hidden: false,
            test_url: None,
        });
    }
    ProxyTopology { groups, nodes }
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

struct ProxiesHarness {
    _dir: tempfile::TempDir,
    rt: tokio::runtime::Runtime,
    handle: verve_core::CoordinatorHandle<NoopScrollTestKernel>,
    window: gpui::AnyWindowHandle,
    view: Entity<ProxiesView>,
}

impl ProxiesHarness {
    fn open(cx: &mut TestAppContext, session: &str, group_specs: &[(&str, usize)]) -> Self {
        cx.background_executor.allow_parking();
        let dir = tempfile::tempdir().expect("tempdir");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
        let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());
        let kernel = Arc::new(NoopScrollTestKernel);

        let handle = rt.block_on(async {
            AppCoordinator::spawn(
                cfg_mgr,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::clone(&kernel),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session(session),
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
        let store: Entity<UiStore> = cx.update(|cx| {
            cx.new(|cx| UiStore::new(snapshots.clone(), telemetry_source, rt.handle().clone(), cx))
        });

        let topo = build_many_groups_topology(group_specs);
        let expected_groups = topo.groups.len();
        snapshots.publish_runtime(|rt_slice| {
            rt_slice.kernel_running = true;
            rt_slice.proxy_mode = ProxyMode::Rule;
        });
        snapshots.publish_proxies(|p| {
            p.groups = topo.groups;
            p.nodes = topo.nodes;
        });
        wait_until(
            cx,
            Duration::from_secs(2),
            "UiStore receives test proxy topology",
            |cx| {
                cx.read(|cx| {
                    store.read(cx).runtime().kernel_running
                        && store.read(cx).proxies().groups.len() == expected_groups
                })
            },
        );

        use gpui_material::test::TestAppContextExt as _;

        let opts = cx.read(default_main_window_options);
        let store_c = store.clone();
        let cmds_c = commands.clone();
        let (window, view) = cx.open_material_window(opts, move |window, cx| {
            let shell_entity =
                cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
            let shell = shell_entity.read(cx).shell_handle().clone();
            cx.new(|cx| ProxiesView::new(store_c, cmds_c, shell, cx))
        });
        let window: gpui::AnyWindowHandle = window;
        Self {
            _dir: dir,
            rt,
            handle,
            window,
            view,
        }
    }

    fn draw(&self, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("window.draw must succeed");
        cx.run_until_parked();
    }

    fn shutdown(mut self) {
        self.rt.block_on(async {
            let _ = self.handle.shutdown().await;
        });
    }
}

#[gpui::test]
fn scroll_spy_tracks_scroll_position_bottom_and_click_jump_lock(cx: &mut TestAppContext) {
    let specs = [
        ("Group-01-HongKong", 9),
        ("Group-02-Japan", 9),
        ("Group-03-Singapore", 9),
        ("Group-04-Taiwan", 9),
        ("Group-05-UnitedStates", 9),
        ("Group-06-Europe", 6),
        ("Group-07-Tail", 2),
    ];
    let harness = ProxiesHarness::open(cx, "proxies-scroll-spy-test", &specs);
    harness.draw(cx);

    // 1. Initial frame resolves to the first visible group at the top.
    let (initial_active, builds_before, group3_y, max_scroll_y) = cx.read(|cx| {
        let v = harness.view.read(cx);
        let row_ix = v.list_layout().row_of("Group-03-Singapore", None).unwrap();
        let g3_y = v.list_layout().row_offset_y(row_ix).unwrap();
        let viewport_h = f32::from(v.list_scroll.bounds().size.height);
        let max_y = v
            .list_layout()
            .max_scroll_y(viewport_h, FLOATING_DOCK_CLEARANCE_PX);
        (
            v.active_group().map(str::to_owned),
            v.layout_build_count(),
            g3_y,
            max_y,
        )
    });
    assert_eq!(initial_active.as_deref(), Some("Group-01-HongKong"));
    assert!(
        max_scroll_y > group3_y,
        "list must be tall enough to scroll"
    );

    // 2. Programmatically moving the scroll handle (equivalent to scrollbar drag) updates
    //    active_group to Group-03-Singapore without rebuilding the cached row layout!
    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |v, cx| {
            v.list_scroll.set_offset(point(px(0.0), px(-group3_y)));
            cx.notify();
        });
    })
    .unwrap();
    harness.draw(cx);

    cx.read(|cx| {
        let v = harness.view.read(cx);
        assert_eq!(v.active_group(), Some("Group-03-Singapore"));
        assert_eq!(
            v.layout_build_count(),
            builds_before,
            "scrolling must never rebuild ProxyListLayout"
        );
    });

    // 3. Scrolling all the way to the bottom highlights the short tail group ("Group-07-Tail").
    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |v, cx| {
            v.list_scroll.set_offset(point(px(0.0), px(-max_scroll_y)));
            cx.notify();
        });
    })
    .unwrap();
    harness.draw(cx);

    cx.read(|cx| {
        assert_eq!(harness.view.read(cx).active_group(), Some("Group-07-Tail"));
    });

    // 4. Clicking a Chip near the bottom ("Group-06-Europe") locks scroll-spy so it does NOT
    //    snap back to "Group-07-Tail" (bottom) or an earlier group on subsequent frames!
    cx.update_window(harness.window, |_, window, cx| {
        assert!(
            harness
                .view
                .update(cx, |v, cx| v.focus_group("Group-06-Europe", window, cx))
        );
    })
    .unwrap();
    harness.draw(cx);
    // Second frame simulating a non-scroll re-render (e.g., delay update or hover).
    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |_, cx| cx.notify());
    })
    .unwrap();
    harness.draw(cx);

    cx.read(|cx| {
        let v = harness.view.read(cx);
        assert_eq!(v.active_group(), Some("Group-06-Europe"));
        assert!(
            matches!(v.scroll_spy_lock.get(), ScrollSpyLock::LockedAt(_)),
            "scroll-spy should settle into LockedAt after focus_group"
        );
    });

    // 5. Clicking a Chip in the upper half ("Group-02-Japan") aligns its header to the top.
    cx.update_window(harness.window, |_, window, cx| {
        assert!(
            harness
                .view
                .update(cx, |v, cx| v.focus_group("Group-02-Japan", window, cx))
        );
    })
    .unwrap();
    harness.draw(cx);

    let (group2_y, actual_offset_y) = cx.read(|cx| {
        let v = harness.view.read(cx);
        let row_ix = v.list_layout().row_of("Group-02-Japan", None).unwrap();
        let g2_y = v.list_layout().row_offset_y(row_ix).unwrap();
        (g2_y, f32::from(v.list_scroll.offset().y))
    });
    assert!(
        (actual_offset_y + group2_y).abs() < 2.0,
        "focus_group must align the group header flush with the viewport top (expected -{}, got {})",
        group2_y,
        actual_offset_y
    );

    // 6. Real vertical mouse wheel scroll over proxies-list unlocks scroll-spy and updates group.
    let list_center = cx.read(|cx| harness.view.read(cx).list_scroll.bounds().center());
    cx.update_window(harness.window, |_, window, cx| {
        window.dispatch_event(
            ScrollEvent {
                position: list_center,
                delta: ScrollDelta::Pixels(point(px(0.0), px(-480.0))),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    harness.draw(cx);

    cx.read(|cx| {
        let v = harness.view.read(cx);
        assert_eq!(v.scroll_spy_lock.get(), ScrollSpyLock::Unlocked);
        assert_ne!(
            v.active_group(),
            Some("Group-02-Japan"),
            "manual wheel scroll should unlock scroll-spy and advance active group"
        );
    });

    // 7. locate_selected_node also locks onto the located group without snapping back.
    cx.update_window(harness.window, |_, window, cx| {
        let located = harness.view.update(cx, |v, cx| {
            v.locate_selected_node("Group-04-Taiwan", window, cx)
        });
        assert!(located.is_some());
    })
    .unwrap();
    harness.draw(cx);
    harness.draw(cx);

    cx.read(|cx| {
        assert_eq!(
            harness.view.read(cx).active_group(),
            Some("Group-04-Taiwan")
        );
    });

    harness.shutdown();
}

#[gpui::test]
fn horizontal_group_strip_scrolls_with_vertical_wheel_chevrons_and_active_sync(
    cx: &mut TestAppContext,
) {
    let specs = [
        ("Group-01-HongKong-Primary", 6),
        ("Group-02-Japan-Tokyo-Ultra", 6),
        ("Group-03-Singapore-Direct", 6),
        ("Group-04-Taiwan-Taipei", 6),
        ("Group-05-UnitedStates-West", 6),
        ("Group-06-UnitedStates-East", 6),
        ("Group-07-Europe-Frankfurt", 6),
        ("Group-08-Europe-London", 6),
        ("Group-09-Streaming-Netflix", 6),
        ("Group-10-Streaming-YouTube", 6),
        ("Group-11-Gaming-LowLatency", 6),
        ("Group-12-Fallback-Final", 2),
    ];
    let harness = ProxiesHarness::open(cx, "proxies-chip-strip-test", &specs);
    harness.draw(cx);
    // Second draw lets strip_measure_canvas's deferred notify render the right chevron button.
    harness.draw(cx);

    let (max_x, initial_affordance, strip_center) = cx.read(|cx| {
        let v = harness.view.read(cx);
        let handle = &v.group_strip_scroll;
        (
            f32::from(handle.max_offset().x),
            strip_scroll_affordance(handle),
            handle.bounds().center(),
        )
    });
    assert!(
        max_x > 100.0,
        "12 long group chips must overflow horizontally (max_offset.x = {max_x})"
    );
    assert!(!initial_affordance.can_scroll_left);
    assert!(initial_affordance.can_scroll_right);

    // 1. Vertical mouse wheel over proxies-group-strip scrolls it horizontally!
    cx.update_window(harness.window, |_, window, cx| {
        window.dispatch_event(
            ScrollEvent {
                position: strip_center,
                delta: ScrollDelta::Lines(point(0.0, -4.0)),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    harness.draw(cx);

    let after_wheel_x = cx.read(|cx| {
        let v = harness.view.read(cx);
        let aff = strip_scroll_affordance(&v.group_strip_scroll);
        assert!(
            aff.can_scroll_left,
            "after scrolling right with vertical wheel, left chevron affordance must become active"
        );
        f32::from(v.group_strip_scroll.offset().x)
    });
    assert!(
        after_wheel_x < -10.0,
        "vertical wheel over chip strip must scroll horizontally (got offset.x = {after_wheel_x})"
    );

    // 2. Chevron step right & step left adjust horizontal scroll offset cleanly.
    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |v, cx| v.step_group_strip(1, cx));
    })
    .unwrap();
    harness.draw(cx);

    let after_step_right_x =
        cx.read(|cx| f32::from(harness.view.read(cx).group_strip_scroll.offset().x));
    assert!(
        after_step_right_x < after_wheel_x,
        "stepping right must move offset.x further negative ({after_step_right_x} < {after_wheel_x})"
    );

    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |v, cx| v.step_group_strip(-1, cx));
    })
    .unwrap();
    harness.draw(cx);

    let after_step_left_x =
        cx.read(|cx| f32::from(harness.view.read(cx).group_strip_scroll.offset().x));
    assert!(
        after_step_left_x > after_step_right_x,
        "stepping left must move offset.x back toward 0 ({after_step_left_x} > {after_step_right_x})"
    );

    // 3. Scrolling the proxy list to the bottom triggers scroll-spy -> active group becomes
    //    Group-12-Fallback-Final -> horizontal chip strip auto-scrolls to bring the last chip in view!
    let list_max_y = cx.read(|cx| {
        let v = harness.view.read(cx);
        let vh = f32::from(v.list_scroll.bounds().size.height);
        v.list_layout().max_scroll_y(vh, FLOATING_DOCK_CLEARANCE_PX)
    });
    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |v, cx| {
            v.list_scroll.set_offset(point(px(0.0), px(-list_max_y)));
            cx.notify();
        });
    })
    .unwrap();
    harness.draw(cx);
    harness.draw(cx);

    cx.read(|cx| {
        let v = harness.view.read(cx);
        assert_eq!(v.active_group(), Some("Group-12-Fallback-Final"));
        let strip_x = f32::from(v.group_strip_scroll.offset().x);
        let strip_max = f32::from(v.group_strip_scroll.max_offset().x);
        assert!(
            (-strip_x - strip_max).abs() < 2.0,
            "chip strip must auto-scroll right to reveal the last group chip (offset.x = {strip_x}, max_x = {strip_max})"
        );
    });

    // 4. Focusing the first group auto-scrolls the chip strip back to the left edge.
    cx.update_window(harness.window, |_, window, cx| {
        assert!(harness.view.update(cx, |v, cx| {
            v.focus_group("Group-01-HongKong-Primary", window, cx)
        }));
    })
    .unwrap();
    harness.draw(cx);
    harness.draw(cx);

    cx.read(|cx| {
        let v = harness.view.read(cx);
        assert_eq!(v.active_group(), Some("Group-01-HongKong-Primary"));
        let strip_x = f32::from(v.group_strip_scroll.offset().x);
        assert!(
            strip_x.abs() < 2.0,
            "chip strip must auto-scroll back left to reveal the first group chip (offset.x = {strip_x})"
        );
    });

    harness.shutdown();
}

#[gpui::test]
fn floating_dock_auto_hides_on_downward_scroll_and_reveals_on_upward_scroll(
    cx: &mut TestAppContext,
) {
    let specs = [
        ("Group-01-HongKong", 9),
        ("Group-02-Japan", 9),
        ("Group-03-Singapore", 9),
        ("Group-04-Taiwan", 9),
        ("Group-05-UnitedStates", 9),
    ];
    let harness = ProxiesHarness::open(cx, "proxies-dock-scroll-test", &specs);
    // Initial two draws measure the toolbar footprint so ToolbarScrollState has a non-zero exit limit.
    harness.draw(cx);
    harness.draw(cx);

    cx.read(|cx| {
        assert!(
            harness.view.read(cx).dock_collapsed_fraction(cx) < 0.05,
            "dock must start expanded at the top of the list"
        );
    });

    // Scroll down past the 40px threshold -> dock collapses (snaps immediately under reduce_motion).
    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |v, cx| {
            v.list_scroll.set_offset(point(px(0.0), px(-240.0)));
            cx.notify();
        });
    })
    .unwrap();
    harness.draw(cx);
    harness.draw(cx);

    cx.read(|cx| {
        assert!(
            harness.view.read(cx).dock_collapsed_fraction(cx) > 0.95,
            "scrolling down must hide the FloatingActionDock"
        );
    });

    // Scroll back upward -> dock springs back to expanded.
    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |v, cx| {
            v.list_scroll.set_offset(point(px(0.0), px(-80.0)));
            cx.notify();
        });
    })
    .unwrap();
    harness.draw(cx);
    harness.draw(cx);

    cx.read(|cx| {
        assert!(
            harness.view.read(cx).dock_collapsed_fraction(cx) < 0.05,
            "scrolling up must reveal the FloatingActionDock again"
        );
    });

    harness.shutdown();
}

#[gpui::test]
fn group_strip_chevron_scroll_animates_smoothly_cancels_on_manual_scroll_and_settles_idle(
    cx: &mut TestAppContext,
) {
    let _locale_guard = crate::i18n::LOCALE_TEST_LOCK
        .read()
        .expect("acquire locale read lock");
    let specs = [
        ("Group-01-HongKong-Primary", 4),
        ("Group-02-Japan-Tokyo-Ultra", 4),
        ("Group-03-Singapore-Direct", 4),
        ("Group-04-Taiwan-Taipei", 4),
        ("Group-05-UnitedStates-West", 4),
        ("Group-06-UnitedStates-East", 4),
        ("Group-07-Europe-Frankfurt", 4),
        ("Group-08-Europe-London", 4),
        ("Group-09-Streaming-Netflix", 4),
        ("Group-10-Streaming-YouTube", 4),
        ("Group-11-Gaming-LowLatency", 4),
        ("Group-12-Fallback-Final", 2),
    ];
    let harness = ProxiesHarness::open(cx, "proxies-strip-spring-test", &specs);
    harness.draw(cx);
    harness.draw(cx);

    // Enable expressive motion so chevron stepping drives the keyed spring across frames.
    cx.update(|cx| cx.set_reduce_motion(false));

    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |v, cx| v.step_group_strip(1, cx));
    })
    .unwrap();

    // First frame seeds the spring at 0 and schedules animation frames.
    harness.draw(cx);
    assert!(
        cx.read(|cx| harness.view.read(cx).group_strip_anim.is_some()),
        "chevron step with reduce_motion = false must start an animated spring"
    );

    // Advance clock across several frames until the spring settles cleanly to 0fps idle.
    for _ in 0..40 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        let pending = cx
            .update_window(harness.window, |_, window, cx| {
                window.simulate_next_frame(cx)
            })
            .unwrap();
        if pending == 0 {
            break;
        }
        cx.update_window(harness.window, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }

    let settled_x = cx.read(|cx| {
        let v = harness.view.read(cx);
        assert!(
            v.group_strip_anim.is_none(),
            "horizontal strip spring must settle cleanly"
        );
        f32::from(v.group_strip_scroll.offset().x)
    });
    assert!(
        settled_x < -100.0,
        "animated chevron step right must settle at a negative horizontal offset (got {settled_x})"
    );
    cx.update_window(harness.window, |_, window, cx| {
        assert_eq!(
            window.simulate_next_frame(cx),
            0,
            "settled strip must consume 0fps idle frames"
        );
    })
    .unwrap();

    // Start another chevron step left, then interrupt immediately with a manual wheel scroll.
    let strip_center = cx.read(|cx| harness.view.read(cx).group_strip_scroll.bounds().center());
    cx.update_window(harness.window, |_, _, cx| {
        harness.view.update(cx, |v, cx| v.step_group_strip(-1, cx));
    })
    .unwrap();
    harness.draw(cx);
    assert!(cx.read(|cx| harness.view.read(cx).group_strip_anim.is_some()));

    cx.update_window(harness.window, |_, window, cx| {
        window.dispatch_event(
            ScrollEvent {
                position: strip_center,
                delta: ScrollDelta::Lines(point(0.0, -2.0)),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    harness.draw(cx);

    cx.read(|cx| {
        assert!(
            harness.view.read(cx).group_strip_anim.is_none(),
            "manual user scroll must immediately cancel any in-flight chevron spring"
        );
    });

    harness.shutdown();
}
