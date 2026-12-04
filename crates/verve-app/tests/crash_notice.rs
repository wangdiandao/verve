//! Headless `#[gpui::test]` coverage for the one-time "Verve closed unexpectedly" crash notice.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext, ElementId, Entity, TestAppContext};
use gpui_material::MaterialRoot;
use verve_app::crash::{take_unreported_crash, write_crash_record};
use verve_app::{
    AppShell, CommandDispatcher, PendingCrashNotice, TelemetrySource, UiStore,
    default_main_window_options, pending_crash_notice,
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

#[derive(Clone, Default)]
struct IdleKernel;

impl ProxyKernel for IdleKernel {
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
        Ok(30)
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

fn banner_rendered(window: &mut gpui::Window, id: &'static str) -> bool {
    gpui_base::test_support::find(window, &[], &ElementId::from(id)).is_some()
}

#[gpui::test]
fn crash_notice_banner_is_offered_once_and_dismissable(cx: &mut TestAppContext) {
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    write_crash_record(&cfg_mgr.logs_dir(), 1_796_293_230, "boom\n").expect("crash record");
    let notice = take_unreported_crash(dir.path()).expect("unreported crash");
    assert!(
        take_unreported_crash(dir.path()).is_none(),
        "crash records are acknowledged when first offered"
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
            Arc::new(IdleKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("crash-notice-test"),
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
        cx.set_global(PendingCrashNotice(Some(notice)));
    });

    let telemetry: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let snapshots = Arc::clone(handle.snapshots());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store =
        cx.update(|cx| cx.new(|cx| UiStore::new(snapshots, telemetry, rt.handle().clone(), cx)));

    let shell_ref: Rc<RefCell<Option<Entity<AppShell>>>> = Rc::new(RefCell::new(None));
    let shell_cap = Rc::clone(&shell_ref);
    let window = cx
        .update(|cx| {
            let opts = default_main_window_options(cx);
            MaterialRoot::open_window(opts, cx, move |window, cx| {
                let shell = cx.new(|cx| AppShell::new(store, commands, window, cx));
                *shell_cap.borrow_mut() = Some(shell.clone());
                shell
            })
        })
        .expect("open AppShell");
    let shell = shell_ref.borrow().clone().expect("shell");

    cx.update_window(window.into(), |_, window, cx| {
        let _ = window.draw(cx);
        assert!(banner_rendered(window, "shell-crash-notice-banner"));
        assert!(banner_rendered(window, "shell-crash-open-logs"));
        assert!(banner_rendered(window, "shell-crash-export-diagnostics"));
    })
    .unwrap();

    cx.update_window(window.into(), |_, window, cx| {
        verve_app::dismiss_crash_notice(cx);
        shell.update(cx, |_, cx| cx.notify());
        let _ = window.draw(cx);
        assert!(pending_crash_notice(cx).is_none());
        assert!(!banner_rendered(window, "shell-crash-notice-banner"));
    })
    .unwrap();

    rt.block_on(async { handle.shutdown().await.unwrap() });
}
