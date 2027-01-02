//! Headless `#[gpui::test]` integration suite for Issue #44 (`0.0.4` Profiles Override Workbench):
//! native `verve-editor` profile & global override sheets, inline diagnostics & jump-to-line,
//! QuickJS script console log capture, read-only `active.yaml` preview, `ProfileMetaSheet`
//! validation & persistence, and batch "Update All" across `zh-CN`/`en-US` and Light/Dark themes.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext, Window, div, px,
};
use verve_app::features::profiles::{
    DEFAULT_LOCAL_YAML_TEMPLATE, OverrideWorkbenchSheet, OverrideWorkbenchTab, ProfileMetaSheet,
    ProfilesView, STARTER_MERGE_YAML_TEMPLATE, WorkbenchPanelTab,
};
use verve_app::{
    AppShell, CommandDispatcher, ConfirmDialogHost, SideSheetHost, SideSheetSpec, TelemetrySource,
    UiStore, default_main_window_options,
};
use verve_core::compiler::{CompilerPipeline, QuickJsScriptEngine};
use verve_core::config::{ConfigManager, ProfileSource};
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, FetchedSubscription, SubscriptionFetcher,
    SubscriptionUserInfo,
};
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, apply_theme, build_material_theme, init_ui_kit,
};

static LOCALE_TEST_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct TestKernel;

impl ProxyKernel for TestKernel {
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
        Ok(28)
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

#[derive(Clone)]
struct CountingMockFetcher {
    responses: Arc<Mutex<BTreeMap<String, Result<FetchedSubscription, String>>>>,
    fetch_count: Arc<AtomicUsize>,
}

impl CountingMockFetcher {
    fn new(
        entries: impl IntoIterator<Item = (String, Result<FetchedSubscription, String>)>,
    ) -> Self {
        Self {
            responses: Arc::new(Mutex::new(entries.into_iter().collect())),
            fetch_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn set_response(&self, url: &str, response: Result<FetchedSubscription, String>) {
        self.responses
            .lock()
            .unwrap()
            .insert(url.to_owned(), response);
    }

    fn count(&self) -> usize {
        self.fetch_count.load(Ordering::SeqCst)
    }
}

impl SubscriptionFetcher for CountingMockFetcher {
    fn fetch<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        self.fetch_count.fetch_add(1, Ordering::SeqCst);
        let key = url.trim().to_owned();
        let responses = Arc::clone(&self.responses);
        Box::pin(async move {
            let guard = responses.lock().unwrap();
            match guard.get(&key) {
                Some(Ok(sub)) => Ok(sub.clone()),
                Some(Err(msg)) => Err(CoreError::Subscription(msg.clone())),
                None => Err(CoreError::Subscription(format!("unknown url: {key}"))),
            }
        })
    }
}

struct WorkbenchHarnessRoot {
    _shell: Entity<AppShell>,
    view: Entity<ProfilesView>,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
}

impl Render for WorkbenchHarnessRoot {
    fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(self.view.clone())
            .child(self.sheet_host.clone())
            .child(self.confirm_host.clone())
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

fn init_app_with_editor(cx: &mut TestAppContext, mode: AppearanceMode) {
    cx.update(|cx| {
        let theme =
            build_material_theme(mode, Some(DEFAULT_SEED_ARGB), mode == AppearanceMode::Dark);
        init_ui_kit(theme, cx);
        verve_editor::init(cx);
        cx.set_reduce_motion(true);
    });
}

#[gpui::test]
fn profile_override_workbench_tabs_diagnostics_console_and_runtime_preview(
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
            CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(TestKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session(
                    "gpui-test-workbench-profile",
                ),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    rt.block_on(async {
        handle
            .bus()
            .import_local_profile(
                "work-prof",
                "Work Profile",
                DEFAULT_LOCAL_YAML_TEMPLATE,
                None,
            )
            .await
            .unwrap();
        handle.bus().activate_profile("work-prof").await.unwrap();
    });

    init_app_with_editor(cx, AppearanceMode::Light);

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let shell_commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = commands.subscribe_toasts();
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let shell_cmds = shell_commands.clone();
    let cmds_c = commands.clone();
    let (window, root) = cx.open_material_window(opts, move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(store_c.clone(), shell_cmds.clone(), window, cx));
        let shell_handle = shell.read(cx).shell_handle().clone();
        let sheet_host = shell.read(cx).sheet_host().clone();
        let confirm_host = shell.read(cx).confirm_host().clone();
        let view = cx.new(|cx| ProfilesView::new(store_c, cmds_c, shell_handle, cx));
        cx.new(|_| WorkbenchHarnessRoot {
            _shell: shell,
            view,
            sheet_host,
            confirm_host,
        })
    });

    let (shell, view) = cx.read(|cx| {
        let r = root.read(cx);
        (r._shell.clone(), r.view.clone())
    });

    // 1. Open workbench via ProfilesView helper and draw in zh-CN & en-US.
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            assert!(v.open_profile_workbench(
                "work-prof",
                OverrideWorkbenchTab::RawYaml,
                window,
                cx,
            ));
        });
        let _ = window.draw(cx);
        assert!(shell.read(cx).sheet_host().read(cx).is_open(cx));
    })
    .unwrap();

    // 2. Mount an inspectable OverrideWorkbenchSheet in SideSheetHost and exercise every tab.
    let sheet_ref: Rc<RefCell<Option<Entity<OverrideWorkbenchSheet>>>> =
        Rc::new(RefCell::new(None));
    let sheet_cap = Rc::clone(&sheet_ref);
    cx.update_window(window, |_, window, cx| {
        let shell_handle = shell.read(cx).shell_handle().clone();
        let sheet = cx.new(|cx| {
            OverrideWorkbenchSheet::for_profile(
                "work-prof".into(),
                "Work Profile".into(),
                OverrideWorkbenchTab::RawYaml,
                store.clone(),
                commands.clone(),
                window,
                cx,
            )
        });
        *sheet_cap.borrow_mut() = Some(sheet.clone());
        shell_handle.open_sheet(
            SideSheetSpec::new("Overrides: Work Profile", sheet.into()).width(px(720.0)),
            window,
            cx,
        );
        let _ = window.draw(cx);
    })
    .unwrap();
    let sheet = sheet_ref.borrow().clone().unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "raw YAML finishes loading into workbench editor",
        |cx| {
            cx.read(|cx| {
                !sheet.read(cx).is_loading()
                    && sheet.read(cx).editor_text(cx).contains("mixed-port")
            })
        },
    );

    {
        let original = cx.read(|cx| sheet.read(cx).editor_text(cx));
        let mut visual = gpui::VisualTestContext::from_window(window, cx);
        let mut click = |id: &'static str| {
            let center = visual.update(|window, cx| {
                let _ = window.draw(cx);
                gpui_base::test_support::find(window, &[], &gpui::ElementId::from(id))
                    .unwrap_or_else(|| panic!("missing {id}"))
                    .bounds()
                    .center()
            });
            visual.simulate_click(center, gpui::Modifiers::default());
            visual.run_until_parked();
        };
        for id in [
            "workbench-visual",
            "rules",
            "visual-add",
            "choice-type-4",
            "visual-apply",
        ] {
            click(id);
        }
        cx.read(|cx| assert!(sheet.read(cx).editor_text(cx).contains("MATCH,DIRECT")));
        click("visual-undo");
        click("visual-back");
        cx.read(|cx| assert_eq!(sheet.read(cx).editor_text(cx), original));

        let source = "proxies:\n- {name: A, type: socks5, server: localhost, port: 1081}\n- {name: B, type: socks5, server: localhost, port: 1082}\n- {name: C, type: socks5, server: localhost, port: 1083}\nx-verve-chains:\n- {name: Path, hops: [A,B]}\n";
        cx.update_window(window, |_, window, cx| {
            sheet.update(cx, |s, cx| s.set_editor_text(source, window, cx));
        })
        .unwrap();
        for id in [
            "workbench-visual",
            "x-verve-chains",
            "visual-edit-0",
            "hop-up-1",
            "hop-add-2",
            "visual-apply",
            "visual-back",
        ] {
            click(id);
        }
        cx.update_window(window, |_, window, cx| {
            sheet.update(cx, |s, cx| {
                use verve_core::config::visual::{Document, Section};
                let draft = Document::parse(&s.editor_text(cx)).unwrap();
                assert_eq!(
                    draft.form(Section::Chains, Some(0)).unwrap()[1].1,
                    "B, A, C"
                );
                s.set_editor_text(original, window, cx);
            });
        })
        .unwrap();
    }

    // 3. Switch to Merge tab, insert starter template, validate valid YAML, then broken YAML.
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.select_tab(OverrideWorkbenchTab::Merge, window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(cx, Duration::from_secs(3), "merge tab loaded", |cx| {
        cx.read(|cx| !sheet.read(cx).is_loading())
    });

    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.apply_starter_template(window, cx);
            assert_eq!(s.editor_text(cx), STARTER_MERGE_YAML_TEMPLATE);
            s.validate_draft(window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "valid merge preview completes",
        |cx| cx.read(|cx| !sheet.read(cx).is_busy()),
    );
    assert!(cx.read(|cx| sheet.read(cx).diagnostics().is_empty()));

    // Validate broken Merge YAML -> inline diagnostic applied + jump_to_diagnostic works.
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.set_editor_text("dns:\n  enable: [broken\n", window, cx);
            s.validate_draft(window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "broken merge YAML reports diagnostic",
        |cx| cx.read(|cx| !sheet.read(cx).is_busy() && !sheet.read(cx).diagnostics().is_empty()),
    );

    cx.update_window(window, |_, window, cx| {
        let diag_count = sheet
            .read(cx)
            .editor_state()
            .read(cx)
            .diagnostics()
            .map(|d| d.len())
            .unwrap_or(0);
        assert!(
            diag_count >= 1,
            "inline editor diagnostics must be populated"
        );
        sheet.update(cx, |s, cx| {
            s.jump_to_diagnostic(0, window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    // 4. Switch to JS Script tab, save a valid script emitting console.log, verify console capture.
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.select_tab(OverrideWorkbenchTab::Script, window, cx);
        });
    })
    .unwrap();
    wait_until(cx, Duration::from_secs(3), "script tab loaded", |cx| {
        cx.read(|cx| !sheet.read(cx).is_loading())
    });

    let valid_js = r#"function main(config, profileName) {
  console.log("workbench-js-ok", profileName);
  return config;
}
"#;
    let exchange = tempfile::tempdir().unwrap();
    let source = exchange.path().join("plugin.js");
    let dest = exchange.path().join("copy.js");
    std::fs::write(&source, valid_js).unwrap();
    let click_file_action = |id: &'static str, cx: &mut TestAppContext| {
        let mut visual = gpui::VisualTestContext::from_window(window, cx);
        let center = visual.update(|window, cx| {
            let _ = window.draw(cx);
            gpui_base::test_support::find(window, &[], &id.into())
                .expect("file action")
                .bounds()
                .center()
        });
        visual.simulate_click(center, gpui::Modifiers::default());
        visual.run_until_parked();
    };
    click_file_action("workbench-import-file", cx);
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|_| Some(vec![source]));
    wait_until(cx, Duration::from_secs(3), "import into draft", |cx| {
        cx.read(|cx| sheet.read(cx).editor_text(cx) == valid_js)
    });
    cx.read(|cx| {
        assert!(sheet.read(cx).is_dirty(cx));
        assert!(sheet.read(cx).console_logs().is_empty());
    });
    click_file_action("workbench-export-file", cx);
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| Some(dest.clone()));
    wait_until(cx, Duration::from_secs(3), "export unsaved draft", |_| {
        std::fs::read_to_string(&dest).is_ok_and(|s| s == valid_js)
    });
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.save_and_apply(window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "saved JS script produces console logs and updates profile entry",
        |cx| {
            cx.read(|cx| {
                !sheet.read(cx).is_busy()
                    && sheet.read(cx).diagnostics().is_empty()
                    && sheet
                        .read(cx)
                        .console_logs()
                        .iter()
                        .any(|l| l.message.contains("workbench-js-ok Work Profile"))
                    && store
                        .read(cx)
                        .profiles()
                        .profiles
                        .iter()
                        .any(|p| p.id == "work-prof" && p.script_file_name.is_some())
            })
        },
    );

    // Open the Test run panel before running a trial to verify the EmptyCanvas state renders cleanly.
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.set_panel_tab(WorkbenchPanelTab::TestRun, cx);
        });
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &"workbench-empty-test-run-btn".into())
                .is_some(),
            "empty trial-run panel must render its EmptyCanvas action button"
        );
    })
    .unwrap();

    // Test run of an unsaved draft: per-key change summary in the Test run panel, nothing saved.
    let trial_js = r#"function main(config) {
  console.log("trial-run");
  config.rules = ["DOMAIN,trial.example,DIRECT"].concat(config.rules || []);
  config["trial-key"] = true;
  return config;
}
"#;
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.set_editor_text(trial_js, window, cx);
            s.run_trial(window, cx);
        });
    })
    .unwrap();
    wait_until(
        cx,
        Duration::from_secs(3),
        "trial run reports key changes",
        |cx| {
            cx.read(|cx| {
                let sheet = sheet.read(cx);
                !sheet.is_busy()
                    && sheet.trial().is_some_and(|trial| {
                        trial.error.is_none()
                            && trial.changes.iter().any(|c| c.key == "trial-key")
                            && trial.changes.iter().any(|c| c.key == "rules")
                    })
            })
        },
    );
    assert_eq!(
        cx.read(|cx| sheet.read(cx).panel_tab()),
        WorkbenchPanelTab::TestRun
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();

    // Save broken JS script -> verify inline diagnostic & Diagnostics panel opens.
    let broken_js = "function main(config) {\n  let broken = ;\n  return config;\n}\n";
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.set_editor_text(broken_js, window, cx);
            s.save_and_apply(window, cx);
        });
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "broken JS script reports syntax diagnostic",
        |cx| cx.read(|cx| !sheet.read(cx).is_busy() && !sheet.read(cx).diagnostics().is_empty()),
    );
    assert_eq!(
        cx.read(|cx| sheet.read(cx).panel_tab()),
        WorkbenchPanelTab::Diagnostics
    );

    // 5. Switch to read-only Active Runtime YAML preview tab, verify loaded & immutable.
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.select_tab(OverrideWorkbenchTab::RuntimePreview, window, cx);
        });
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "active runtime YAML loaded in readonly preview",
        |cx| {
            cx.read(|cx| {
                !sheet.read(cx).is_loading()
                    && sheet.read(cx).editor_text(cx).contains("mixed-port")
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let before = sheet.read(cx).editor_text(cx);
        sheet.update(cx, |s, cx| {
            s.set_editor_text("mutated: true\n", window, cx);
            s.open_search(cx);
            s.copy_content(cx);
            s.set_panel_tab(WorkbenchPanelTab::Console, cx);
            s.clear_console_logs(cx);
            s.toggle_panel(cx);
            s.toggle_panel(cx);
        });
        assert_eq!(sheet.read(cx).editor_text(cx), before);
        assert!(sheet.read(cx).console_logs().is_empty());
        assert!(sheet.read(cx).editor_state().read(cx).search_session().open);
        let _ = window.draw(cx);

        // Verify flush sheet header alignment and single-row read-only toolbar alignment.
        let header = gpui_base::test_support::find(window, &[], &"sheet-header".into())
            .expect("sheet-header observed");
        let body = gpui_base::test_support::find(window, &[], &"override-workbench-sheet".into())
            .expect("override-workbench-sheet observed");
        let badge = gpui_base::test_support::find(window, &[], &"workbench-readonly-badge".into())
            .expect("workbench-readonly-badge observed");
        let wrap_btn =
            gpui_base::test_support::find(window, &[], &"workbench-word-wrap-btn".into())
                .expect("workbench-word-wrap-btn observed");
        let open_btn =
            gpui_base::test_support::find(window, &[], &"workbench-open-external-btn".into())
                .expect("workbench-open-external-btn observed");

        assert!(
            (f32::from(body.bounds().origin.x) - f32::from(header.bounds().origin.x)).abs() <= 1.5,
            "workbench body left edge ({:?}) must align flush with sheet header ({:?})",
            body.bounds().origin.x,
            header.bounds().origin.x
        );
        assert!(
            (f32::from(badge.bounds().origin.x) - f32::from(body.bounds().origin.x)).abs() <= 1.5,
            "readonly badge left edge ({:?}) must align flush with workbench body ({:?})",
            badge.bounds().origin.x,
            body.bounds().origin.x
        );
        assert!(
            (f32::from(badge.bounds().center().y) - f32::from(wrap_btn.bounds().center().y)).abs()
                <= 4.0,
            "readonly badge ({:?}) and word-wrap button ({:?}) must share the same toolbar row",
            badge.bounds().center().y,
            wrap_btn.bounds().center().y
        );
        assert!(
            open_btn.bounds().origin.x > badge.bounds().origin.x
                && (f32::from(open_btn.bounds().center().y) - f32::from(badge.bounds().center().y))
                    .abs()
                    <= 4.0,
            "trailing toolbar icons must sit on the same row to the right of the readonly badge"
        );
    })
    .unwrap();

    // Drain toasts to confirm notifications fired.
    assert!(toast_rx.try_recv().is_ok());

    // 6. Verify Light/Dark themes and zh-CN/en-US locales draw cleanly without panic.
    for (locale, mode) in [
        ("zh-CN", AppearanceMode::Dark),
        ("en-US", AppearanceMode::Light),
    ] {
        verve_app::i18n::apply_locale(locale);
        cx.update(|cx| {
            let theme =
                build_material_theme(mode, Some(DEFAULT_SEED_ARGB), mode == AppearanceMode::Dark);
            apply_theme(theme, cx);
        });
        cx.update_window(window, |_, window, cx| {
            sheet.update(cx, |_, cx| cx.notify());
            view.update(cx, |_, cx| cx.notify());
            let _ = window.draw(cx);
        })
        .expect("workbench draw across locales and themes must succeed");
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
fn global_overrides_meta_sheet_and_update_all_flows(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("zh-CN");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let url_a = "https://sub.example.com/a.yaml";
    let url_b = "https://sub.example.com/b.yaml";
    let fetcher = Arc::new(CountingMockFetcher::new([
        (
            url_a.to_owned(),
            Ok(FetchedSubscription {
                raw_yaml: DEFAULT_LOCAL_YAML_TEMPLATE.to_owned(),
                suggested_name: Some("Sub A".into()),
                usage: Some(SubscriptionUserInfo {
                    upload_bytes: 1024,
                    download_bytes: 2048,
                    total_bytes: Some(10_000_000),
                    expire_unix_secs: Some(2_000_000_000),
                }),
            }),
        ),
        (
            url_b.to_owned(),
            Ok(FetchedSubscription {
                raw_yaml: DEFAULT_LOCAL_YAML_TEMPLATE.to_owned(),
                suggested_name: Some("Sub B".into()),
                usage: None,
            }),
        ),
    ]));

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(TestKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session(
                    "gpui-test-workbench-global-meta",
                ),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                subscription_fetcher: Some(fetcher.clone()),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    let (sub_a_id, sub_b_id, local_id) = rt.block_on(async {
        let a = handle
            .bus()
            .import_remote_profile(url_a, None)
            .await
            .unwrap();
        let b = handle
            .bus()
            .import_remote_profile(url_b, None)
            .await
            .unwrap();
        let local = handle
            .bus()
            .import_local_profile("local-p", "Local P", DEFAULT_LOCAL_YAML_TEMPLATE, None)
            .await
            .unwrap();
        handle.bus().activate_profile(&a.id).await.unwrap();
        (a.id, b.id, local.id)
    });

    init_app_with_editor(cx, AppearanceMode::Dark);

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let shell_commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = commands.subscribe_toasts();
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let shell_cmds = shell_commands.clone();
    let cmds_c = commands.clone();
    let (window, root) = cx.open_material_window(opts, move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(store_c.clone(), shell_cmds.clone(), window, cx));
        let shell_handle = shell.read(cx).shell_handle().clone();
        let sheet_host = shell.read(cx).sheet_host().clone();
        let confirm_host = shell.read(cx).confirm_host().clone();
        let view = cx.new(|cx| ProfilesView::new(store_c, cmds_c, shell_handle, cx));
        cx.new(|_| WorkbenchHarnessRoot {
            _shell: shell,
            view,
            sheet_host,
            confirm_host,
        })
    });

    let (shell, view) = cx.read(|cx| {
        let r = root.read(cx);
        (r._shell.clone(), r.view.clone())
    });

    // 1. Open Global Overrides workbench, toggle global switches, and save global merge & script.
    let global_ref: Rc<RefCell<Option<Entity<OverrideWorkbenchSheet>>>> =
        Rc::new(RefCell::new(None));
    let global_cap = Rc::clone(&global_ref);
    cx.update_window(window, |_, window, cx| {
        let shell_handle = shell.read(cx).shell_handle().clone();
        let sheet = cx.new(|cx| {
            OverrideWorkbenchSheet::global(
                OverrideWorkbenchTab::GlobalMerge,
                store.clone(),
                commands.clone(),
                window,
                cx,
            )
        });
        *global_cap.borrow_mut() = Some(sheet.clone());
        shell_handle.open_sheet(
            SideSheetSpec::new("Global Overrides", sheet.into()).width(px(720.0)),
            window,
            cx,
        );
        let _ = window.draw(cx);
    })
    .unwrap();
    let global_sheet = global_ref.borrow().clone().unwrap();

    wait_until(cx, Duration::from_secs(3), "global merge loaded", |cx| {
        cx.read(|cx| !global_sheet.read(cx).is_loading())
    });

    commands.set_global_overrides_enabled(Some(true), Some(true));
    wait_until(
        cx,
        Duration::from_secs(3),
        "global merge & script flags enabled in UiStore",
        |cx| {
            cx.read(|cx| {
                let p = store.read(cx).profiles();
                p.global_merge_enabled && p.global_script_enabled
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        global_sheet.update(cx, |s, cx| {
            s.set_editor_text(
                "prepend-rules:\n  - DOMAIN,global-rule.example,DIRECT\n",
                window,
                cx,
            );
            s.save_and_apply(window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(cx, Duration::from_secs(3), "global merge saved", |cx| {
        cx.read(|cx| {
            !global_sheet.read(cx).is_busy() && global_sheet.read(cx).diagnostics().is_empty()
        })
    });

    cx.update_window(window, |_, window, cx| {
        global_sheet.update(cx, |s, cx| {
            s.select_tab(OverrideWorkbenchTab::GlobalScript, window, cx);
        });
    })
    .unwrap();
    wait_until(cx, Duration::from_secs(3), "global script loaded", |cx| {
        cx.read(|cx| !global_sheet.read(cx).is_loading())
    });

    cx.update_window(window, |_, window, cx| {
        global_sheet.update(cx, |s, cx| {
            s.set_editor_text(
                "function main(c) { console.log(\"global-script-ran\"); return c; }\n",
                window,
                cx,
            );
            s.save_and_apply(window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "global script saved and logged to console",
        |cx| {
            cx.read(|cx| {
                !global_sheet.read(cx).is_busy()
                    && global_sheet
                        .read(cx)
                        .console_logs()
                        .iter()
                        .any(|l| l.message.contains("global-script-ran"))
            })
        },
    );

    // 2. Open ProfileMetaSheet for remote profile: validate errors, expand Advanced, and persist.
    let meta_ref: Rc<RefCell<Option<Entity<ProfileMetaSheet>>>> = Rc::new(RefCell::new(None));
    let meta_cap = Rc::clone(&meta_ref);
    cx.update_window(window, |_, window, cx| {
        let entry = store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .find(|p| p.id == sub_a_id)
            .cloned()
            .unwrap();
        let shell_handle = shell.read(cx).shell_handle().clone();
        let meta = cx.new(|cx| {
            ProfileMetaSheet::new(entry, commands.clone(), shell_handle.clone(), window, cx)
        });
        *meta_cap.borrow_mut() = Some(meta.clone());
        shell_handle.open_sheet(
            SideSheetSpec::new("Edit Metadata", meta.into()).width(px(440.0)),
            window,
            cx,
        );
        let _ = window.draw(cx);
    })
    .unwrap();
    let meta_sheet = meta_ref.borrow().clone().unwrap();

    cx.update_window(window, |_, window, cx| {
        assert!(
            gpui_base::test_support::find(window, &[], &"profile-meta-advanced".into()).is_some(),
            "Advanced section must render via native Collapsible"
        );
        meta_sheet.update(cx, |m, cx| {
            assert!(
                !m.is_advanced_expanded(),
                "Advanced section must start collapsed"
            );
            assert!(
                !m.accept_invalid_certs(),
                "accept_invalid_certs must default to false"
            );
            assert!(!m.is_dirty(cx), "sheet must start clean");
            m.set_accept_invalid_certs(true, cx);
            assert!(
                m.is_dirty(cx),
                "toggling accept_invalid_certs must mark sheet dirty"
            );
            m.set_accept_invalid_certs(false, cx);
            assert!(
                !m.is_dirty(cx),
                "restoring accept_invalid_certs must return sheet to clean"
            );

            m.set_advanced_expanded(true, cx);
            assert!(m.is_advanced_expanded());
        });
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &"profile-meta-accept-invalid-certs".into())
                .is_some(),
            "Advanced section must render the accept_invalid_certs Switch when expanded"
        );
        meta_sheet.update(cx, |m, cx| {
            // Reject invalid timeout
            m.set_timeout("301", window, cx);
            assert!(!m.submit(window, cx));
            assert!(m.error_message().is_some());

            // Reject invalid URL
            m.set_timeout("45", window, cx);
            m.set_url("ftp://invalid.example", window, cx);
            assert!(!m.submit(window, cx));
            assert!(m.error_message().is_some());

            // Submit valid metadata update including accept_invalid_certs = true
            m.set_name("Sub A Renamed", window, cx);
            m.set_url(url_a, window, cx);
            m.set_interval("120", window, cx);
            m.set_use_proxy(true, cx);
            m.set_user_agent("VerveCustomUA/2.0", window, cx);
            m.set_timeout("45", window, cx);
            m.set_accept_invalid_certs(true, cx);
            assert!(m.submit(window, cx));
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "remote profile metadata persisted and sheet closed",
        |cx| {
            cx.read(|cx| {
                let open = shell.read(cx).sheet_host().read(cx).is_open(cx);
                let updated = store
                    .read(cx)
                    .profiles()
                    .profiles
                    .iter()
                    .find(|p| p.id == sub_a_id)
                    .cloned();
                !open
                    && matches!(
                        updated,
                        Some(p) if p.name == "Sub A Renamed" && matches!(
                            p.source,
                            ProfileSource::Remote {
                                update_interval_mins: Some(120),
                                use_proxy: true,
                                ref user_agent,
                                timeout_secs: Some(45),
                                accept_invalid_certs: true,
                                ..
                            } if user_agent.as_deref() == Some("VerveCustomUA/2.0")
                        )
                    )
            })
        },
    );

    // Verify ProfileDetailSheet surfaces the warning indicator ONLY when accept_invalid_certs is true.
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            assert!(v.open_profile_detail(&sub_a_id, window, cx));
        });
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &"profile-detail-invalid-certs".into())
                .is_some(),
            "ProfileDetailSheet must indicate disabled TLS verification when enabled"
        );
        let handle = shell.read(cx).shell_handle().clone();
        handle.close_sheet(window, cx);
        let _ = window.draw(cx);

        view.update(cx, |v, cx| {
            assert!(v.open_profile_detail(&sub_b_id, window, cx));
        });
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &"profile-detail-invalid-certs".into())
                .is_none(),
            "ProfileDetailSheet must hide the TLS warning row when accept_invalid_certs is false"
        );
        handle.close_sheet(window, cx);
    })
    .unwrap();

    // Verify local profile metadata sheet via ProfilesView helper.
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            assert!(v.open_profile_meta(&local_id, window, cx));
        });
        let _ = window.draw(cx);
        assert!(shell.read(cx).sheet_host().read(cx).is_open(cx));
        let handle = shell.read(cx).shell_handle().clone();
        handle.close_sheet(window, cx);
    })
    .unwrap();

    // 3. Batch "Update All": full success, then partial failure.
    while toast_rx.try_recv().is_ok() {}
    let fetches_before = fetcher.count();
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            assert!(v.refresh_all_remote_profiles(window, cx));
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "Update All completes for both remote profiles",
        |cx| {
            cx.read(|cx| !view.read(cx).is_refreshing_all())
                && fetcher.count() >= fetches_before + 2
        },
    );
    let ok_toast = toast_rx
        .try_recv()
        .expect("Update All success must emit summary toast");
    assert!(!ok_toast.is_error);

    // Now make url_b fail -> Update All emits partial failure error toast.
    fetcher.set_response(url_b, Err("simulated upstream 503".into()));
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |v, cx| {
            assert!(v.refresh_all_remote_profiles(window, cx));
        });
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "Update All partial failure finishes",
        |cx| cx.read(|cx| !view.read(cx).is_refreshing_all()),
    );
    let partial_toast = toast_rx
        .try_recv()
        .expect("Update All partial failure must emit error toast");
    assert!(partial_toast.is_error);

    // Draw updated profile cards (with interval pill + badges) in Light & en-US as well.
    verve_app::i18n::apply_locale("en-US");
    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        apply_theme(light, cx);
    });
    cx.update_window(window, |_, window, cx| {
        view.update(cx, |_, cx| cx.notify());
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
fn workbench_surfaces_authority_inline_warnings_and_trial_badges(cx: &mut TestAppContext) {
    use gpui_base::input::DiagnosticSeverity;
    use verve_core::compiler::{AuthorityImpact, AuthorityOwner};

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
            CompilerPipeline::new(Arc::new(QuickJsScriptEngine)),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(TestKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session(
                    "gpui-test-workbench-authority",
                ),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    rt.block_on(async {
        handle
            .bus()
            .import_local_profile(
                "auth-prof",
                "Authority Profile",
                DEFAULT_LOCAL_YAML_TEMPLATE,
                None,
            )
            .await
            .unwrap();
        handle.bus().activate_profile("auth-prof").await.unwrap();
    });

    init_app_with_editor(cx, AppearanceMode::Light);

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let shell_commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = commands.subscribe_toasts();
    let store = cx.update(|cx| {
        cx.new(|cx| UiStore::new(snapshots, telemetry_source, rt.handle().clone(), cx))
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let shell_cmds = shell_commands.clone();
    let cmds_c = commands.clone();
    let (window, root) = cx.open_material_window(opts, move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(store_c.clone(), shell_cmds.clone(), window, cx));
        let shell_handle = shell.read(cx).shell_handle().clone();
        let sheet_host = shell.read(cx).sheet_host().clone();
        let confirm_host = shell.read(cx).confirm_host().clone();
        let view = cx.new(|cx| ProfilesView::new(store_c, cmds_c, shell_handle, cx));
        cx.new(|_| WorkbenchHarnessRoot {
            _shell: shell,
            view,
            sheet_host,
            confirm_host,
        })
    });

    let shell = cx.read(|cx| root.read(cx)._shell.clone());
    let sheet_ref: Rc<RefCell<Option<Entity<OverrideWorkbenchSheet>>>> =
        Rc::new(RefCell::new(None));
    let sheet_cap = Rc::clone(&sheet_ref);
    cx.update_window(window, |_, window, cx| {
        let shell_handle = shell.read(cx).shell_handle().clone();
        let sheet = cx.new(|cx| {
            OverrideWorkbenchSheet::for_profile(
                "auth-prof".into(),
                "Authority Profile".into(),
                OverrideWorkbenchTab::Merge,
                store.clone(),
                commands.clone(),
                window,
                cx,
            )
            .with_shell(shell_handle.clone())
        });
        *sheet_cap.borrow_mut() = Some(sheet.clone());
        shell_handle.open_sheet(
            SideSheetSpec::new("Authority Workbench", sheet.into()),
            window,
            cx,
        );
    })
    .unwrap();

    let sheet = sheet_ref.borrow().clone().expect("sheet mounted");
    wait_until(cx, Duration::from_secs(2), "merge tab loads", |cx| {
        cx.read(|cx| !sheet.read(cx).is_loading())
    });

    let merge_yaml = "\
prepend-rules:
  - DOMAIN-SUFFIX,example.com,DIRECT
mixed-port: 9999
";
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.set_editor_text(merge_yaml, window, cx);
            s.run_trial(window, cx);
        });
    })
    .unwrap();

    wait_until(cx, Duration::from_secs(2), "trial finishes", |cx| {
        cx.read(|cx| !sheet.read(cx).is_busy() && sheet.read(cx).trial().is_some())
    });

    // 1. Trial reports structured `ignored_changes`, `AuthorityImpact::Full` on `mixed-port`,
    //    `AuthorityImpact::None` on `rules`, and installs a non-blocking Warning diagnostic on line 3.
    cx.read(|cx| {
        let s = sheet.read(cx);
        let trial = s.trial().expect("trial present");
        assert!(trial.error.is_none());
        assert_eq!(trial.ignored_changes.len(), 1);
        assert_eq!(trial.ignored_changes[0].path, "mixed-port");
        assert_eq!(trial.ignored_changes[0].owner, AuthorityOwner::Network);
        assert_eq!(trial.ignored_changes[0].line, Some(3));

        let port_change = trial
            .changes
            .iter()
            .find(|c| c.key == "mixed-port")
            .expect("mixed-port change");
        assert_eq!(port_change.authority_impact, AuthorityImpact::Full);
        let rules_change = trial
            .changes
            .iter()
            .find(|c| c.key == "rules")
            .expect("rules change");
        assert_eq!(rules_change.authority_impact, AuthorityImpact::None);

        let editor = s.editor_state().read(cx);
        let diag_set = editor.diagnostics().expect("diagnostic set");
        assert_eq!(diag_set.len(), 1);
        let entry = diag_set.iter().next().expect("warning entry");
        assert_eq!(entry.severity, DiagnosticSeverity::Warning);
        assert!(entry.message.contains("mixed-port"));
    });

    // Draw Trial panel in both en-US and zh-CN without panic.
    for locale in ["en-US", "zh-CN"] {
        verve_app::i18n::apply_locale(locale);
        cx.update_window(window, |_, window, cx| {
            let _ = window.draw(cx);
        })
        .unwrap();
    }
    verve_app::i18n::apply_locale("en-US");

    // 2. Save & Apply succeeds (non-blocking), surfaces counted toast, publishes to ProfilesSlice,
    //    and jump_to_ignored_change moves cursor to line 3 (0-based row 2).
    while toast_rx.try_recv().is_ok() {}
    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.save_and_apply(window, cx);
        });
    })
    .unwrap();
    wait_until(cx, Duration::from_secs(2), "save completes", |cx| {
        cx.read(|cx| !sheet.read(cx).is_busy() && !sheet.read(cx).is_dirty(cx))
    });

    let save_toast = toast_rx.try_recv().expect("save toast");
    assert!(!save_toast.is_error);
    assert!(
        save_toast.message.contains("1"),
        "expected counted ignored-changes toast, got: {}",
        save_toast.message
    );
    assert_eq!(cx.read(|cx| sheet.read(cx).ignored_changes().len()), 1);
    assert_eq!(
        cx.read(|cx| store.read(cx).profiles().ignored_changes.len()),
        1
    );

    cx.update_window(window, |_, window, cx| {
        sheet.update(cx, |s, cx| {
            s.jump_to_ignored_change(0, window, cx);
        });
        let _ = window.draw(cx);
    })
    .unwrap();
    let cursor_line = cx.read(|cx| {
        sheet
            .read(cx)
            .editor_state()
            .read(cx)
            .cursor_position()
            .line
    });
    assert_eq!(
        cursor_line, 2,
        "cursor should jump to 1-based line 3 (row 2)"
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
