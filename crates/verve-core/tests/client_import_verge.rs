//! Headless tests for importing Clash Verge family data directories: read-only plan, backup,
//! independent parts, and the mapping of profiles, overrides, DNS, network, and preferences.
//!
//! Each source directory is a hand-written fixture created in a temporary directory.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::TcpListener;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use verve_compiler::CompilerPipeline;
use verve_config::{ConfigManager, ProfileSource};
use verve_core::{
    AppCoordinator, ClientImportNote, ClientImportPart, CoordinatorConfig, CoordinatorHandle,
    CoreError, FetchOptions, FetchedSubscription, ImportClient, OverrideTarget,
    SubscriptionFetcher,
};
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
use verve_sys::InMemorySystemProxyBackend;

#[derive(Default)]
struct StoppedKernel;

impl ProxyKernel for StoppedKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    fn set_secret(&self, _secret: Option<String>) {}

    fn set_endpoint(&self, _endpoint: ControlEndpoint) {}

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        Ok(None)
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

    async fn select_proxy(&self, _group: &str, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn test_delay(
        &self,
        _name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        Ok(1)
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

/// Serves a fixed profile for every URL so refreshes never touch the network.
struct StaticFetcher;

impl SubscriptionFetcher for StaticFetcher {
    fn fetch<'a>(
        &'a self,
        _url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        Box::pin(async {
            Ok(FetchedSubscription {
                raw_yaml: "proxies:\n  - { name: refreshed, type: direct }\n".into(),
                suggested_name: None,
                usage: None,
            })
        })
    }

    fn fetch_with_options<'a>(
        &'a self,
        url: &'a str,
        _options: &'a FetchOptions,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        self.fetch(url)
    }
}

const REMOTE_A_URL: &str = "https://sub.example.com/api/v1/client/subscribe?token=abc";

const PROFILES_YAML: &str = r#"current: RremoteA0001
items:
  - uid: RremoteA0001
    type: remote
    name: Airport A
    file: RremoteA0001.yaml
    url: https://sub.example.com/api/v1/client/subscribe?token=abc
    home: https://panel.example.com/user
    updated: 1733300000
    extra: { upload: 10, download: 20, total: 1000, expire: 1800000000 }
    option:
      user_agent: clash-verge/v2.0.0
      self_proxy: true
      update_interval: 1440
      timeout_seconds: 30
      merge: mMergeA00001
      script: sScriptA0001
      rules: rRulesA00001
      groups: gGroupsA0001
  - uid: RmissingB001
    type: remote
    name: Airport B
    file: RmissingB001.yaml
    url: https://sub.example.org/b
  - uid: LlocalC00001
    type: local
    name: Local C
    file: LlocalC00001.yaml
    option: { merge: mTemplate001, script: sTemplate001 }
  - uid: LgoneD000001
    type: local
    name: Local D
    file: LgoneD000001.yaml
  - uid: LescapeE0001
    type: local
    name: Escape E
    file: ../../outside.yaml
  - { uid: mMergeA00001, type: merge, name: Merge A, file: mMergeA00001.yaml }
  - { uid: sScriptA0001, type: script, name: Script A, file: sScriptA0001.js }
  - { uid: rRulesA00001, type: rules, name: Rules A, file: rRulesA00001.yaml }
  - { uid: gGroupsA0001, type: groups, name: Groups A, file: gGroupsA0001.yaml }
  - { uid: mTemplate001, type: merge, name: Merge C, file: mTemplate001.yaml }
  - { uid: sTemplate001, type: script, name: Script C, file: sTemplate001.js }
  - { uid: Merge, type: merge, name: Global Merge, file: Merge.yaml }
  - { uid: Script, type: script, name: Global Script, file: Script.js }
"#;

const SCRIPT_TEMPLATE: &str = "// Define main function (script entry)\n\nfunction main(config, profileName) {\n  return config;\n}\n";

/// Writes a CVR data directory fixture; `mixed_port` goes into `verge.yaml`.
fn write_cvr_fixture(dir: &Path, mixed_port: u16) {
    let profiles = dir.join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(dir.join("profiles.yaml"), PROFILES_YAML).unwrap();
    let files: [(&str, &str); 10] = [
        (
            "RremoteA0001.yaml",
            "proxies:\n  - { name: hk, type: ss, server: 1.2.3.4, port: 443, cipher: aes-128-gcm, password: x }\nproxy-groups:\n  - { name: Proxy, type: select, proxies: [hk] }\nrules:\n  - MATCH,Proxy\n",
        ),
        (
            "LlocalC00001.yaml",
            "proxies: []\nrules:\n  - MATCH,DIRECT\n",
        ),
        (
            "mMergeA00001.yaml",
            "prepend-rules:\n  - DOMAIN,merge.example,DIRECT\n",
        ),
        (
            "sScriptA0001.js",
            "function main(config, profileName) {\n  config['log-level'] = 'info';\n  return config;\n}\n",
        ),
        (
            "rRulesA00001.yaml",
            "prepend:\n  - DOMAIN,seq.example,DIRECT\nappend: []\ndelete: []\n",
        ),
        (
            "gGroupsA0001.yaml",
            "prepend: []\nappend: []\ndelete:\n  - Unwanted\n",
        ),
        (
            "mTemplate001.yaml",
            "# Profile Enhancement Merge Template\n",
        ),
        ("sTemplate001.js", SCRIPT_TEMPLATE),
        ("Merge.yaml", "profile:\n  store-selected: true\n"),
        ("Script.js", SCRIPT_TEMPLATE),
    ];
    for (name, content) in files {
        std::fs::write(profiles.join(name), content).unwrap();
    }
    std::fs::write(
        dir.join("verge.yaml"),
        format!(
            r##"language: en
theme_mode: dark
theme_setting:
  primary_color: "#1867C0"
verge_mixed_port: {mixed_port}
enable_system_proxy: true
enable_tun_mode: false
system_proxy_bypass: "localhost;127.*,10.*"
use_default_bypass: false
enable_proxy_guard: true
proxy_guard_duration: 2
enable_global_hotkey: true
hotkeys:
  - open_or_close_dashboard,CmdOrControl+Shift+V
  - clash_mode_rule,Alt+R
  - toggle_tun_mode,Ctrl+Alt+T
enable_dns_settings: true
default_latency_test: https://cp.cloudflare.com/generate_204
default_latency_timeout: 100
auto_close_connection: true
enable_builtin_enhanced: true
proxy_auto_config: false
pac_file_content: "function FindProxyForURL(url, host) {{ return \"DIRECT\"; }}"
webdav_url: https://dav.example.com/
"##
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("config.yaml"),
        "mixed-port: 1\nallow-lan: true\nipv6: true\nlog-level: warning\nunified-delay: true\ntun:\n  enable: true\n  stack: gVisor\n  mtu: 9000\n  auto-route: true\n  strict-route: false\n  dns-hijack: [any:53]\n  route-exclude-address: [192.168.0.0/16]\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("dns_config.yaml"),
        "dns:\n  enable: true\n  enhanced-mode: fake-ip\n  nameserver:\n    - https://doh.pub/dns-query\nhosts:\n  router.lan: 192.168.1.1\n",
    )
    .unwrap();
}

fn spawn(data_dir: &Path, precheck_port: bool) -> CoordinatorHandle<StoppedKernel> {
    let fake_bin = data_dir.join("fake-mihomo");
    std::fs::write(&fake_bin, b"stub").unwrap();
    AppCoordinator::spawn(
        ConfigManager::open(data_dir).unwrap(),
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(StoppedKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("client-import-verge-test"),
            kernel_binary_path: Some(fake_bin),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            subscription_fetcher: Some(Arc::new(StaticFetcher)),
            precheck_mixed_port: precheck_port,
            ..Default::default()
        },
    )
    .expect("spawn coordinator")
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn snapshot_of_cvr_dir(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    for sub in [dir.to_path_buf(), dir.join("profiles")] {
        for entry in std::fs::read_dir(&sub).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                files.insert(
                    entry.path().display().to_string(),
                    std::fs::read(entry.path()).unwrap(),
                );
            }
        }
    }
    files
}

#[tokio::test]
async fn profile_selection_omits_remote_refreshes_and_bound_overrides() {
    let cvr = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    write_cvr_fixture(cvr.path(), free_port());
    let mut handle = spawn(data.path(), false);
    let bus = handle.bus();
    let plan = bus
        .plan_client_import(ImportClient::ClashVergeRev, Some(cvr.path().to_path_buf()))
        .await
        .unwrap();
    assert!(plan.profiles[0].merge_yaml.is_some() && plan.profiles[0].script.is_some());
    assert!(plan.profiles[1].yaml.is_none());
    let subset = plan.select_profiles(&BTreeSet::from([2]));
    assert_eq!(subset.profiles.len(), 1);
    assert!(!subset.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::RemoteProfileNeedsRefresh { .. }
            | ClientImportNote::SequencesConverted { .. }
    )));
    let report = bus
        .apply_client_import(subset, BTreeSet::from([ClientImportPart::Profiles]))
        .await
        .unwrap();
    assert!(report.failed.is_empty());
    assert_eq!(report.imported_profiles, ["Local C"]);
    assert!(report.refreshing_profile_ids.is_empty());
    let cfg = &handle.snapshot().settings.syncable;
    assert_eq!(cfg.profiles.len(), 1);
    assert_eq!(cfg.profiles[0].name, "Local C");
    assert_eq!(
        std::fs::read_dir(data.path().join("profiles"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_dir(data.path().join("overrides"))
            .unwrap()
            .count(),
        0
    );
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn plan_maps_cvr_data_read_only_and_keeps_a_busy_port() {
    let cvr = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = busy.local_addr().unwrap().port();
    write_cvr_fixture(cvr.path(), busy_port);
    let before = snapshot_of_cvr_dir(cvr.path());

    let mut handle = spawn(data.path(), false);
    let plan = handle
        .bus()
        .plan_client_import(ImportClient::ClashVergeRev, Some(cvr.path().to_path_buf()))
        .await
        .expect("plan");

    assert_eq!(plan.client, ImportClient::ClashVergeRev);
    assert_eq!(
        before,
        snapshot_of_cvr_dir(cvr.path()),
        "CVR files untouched"
    );
    assert_eq!(plan.available_parts(), ClientImportPart::ALL.to_vec());

    let names: Vec<&str> = plan.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Airport A", "Airport B", "Local C"]);
    use verve_core::RoutingReview;
    assert_eq!(plan.routing_review(1, true), Some(RoutingReview::Missing));
    assert!(
        matches!(plan.routing_review(0,false),Some(RoutingReview::Ready{scripts:true,rules,..}) if rules.after>rules.before)
    );
    assert!(matches!(
        plan.routing_review(2, true),
        Some(RoutingReview::Ready { scripts: false, .. })
    ));
    assert!(!format!("{:?}", plan.reviews).contains("seq.example"));
    let a = &plan.profiles[0];
    assert_eq!(a.source_id, "RremoteA0001");
    assert!(a.current);
    assert_eq!(
        a.source,
        ProfileSource::Remote {
            url: REMOTE_A_URL.into(),
            update_interval_mins: Some(1440),
            use_proxy: true,
            user_agent: Some("clash-verge/v2.0.0".into()),
            timeout_secs: Some(30),
            accept_invalid_certs: false,
        }
    );
    let merge = a.merge_yaml.as_deref().expect("merge with converted rules");
    let seq = merge.find("seq.example").expect("sequence prepended");
    let own = merge.find("merge.example").expect("merge rule kept");
    assert!(seq < own, "sequence items come first:\n{merge}");
    assert!(a.script.as_deref().unwrap().contains("log-level"));
    assert_eq!(a.usage, Some((10, 20, Some(1000), Some(1_800_000_000))));
    assert!(
        plan.profiles[1].yaml.is_none(),
        "missing remote is refreshed"
    );
    let c = &plan.profiles[2];
    assert!(
        c.merge_yaml.is_none() && c.script.is_none(),
        "templates skipped"
    );

    assert!(plan.global_merge.is_some());
    assert!(
        plan.global_script.is_none(),
        "template global script skipped"
    );

    let dns = plan.dns.as_ref().expect("dns");
    assert!(dns.enabled);
    assert_eq!(dns.mode, "yaml");
    assert!(dns.raw_yaml.contains("router.lan"));

    let network = plan.network.as_ref().expect("network");
    let current = handle.snapshot().settings.syncable.clone();
    assert_eq!(network.mixed_port, current.mixed_port, "busy port is kept");
    assert!(network.allow_lan && network.ipv6);
    assert_eq!(network.system_proxy_bypass, ["localhost", "127.*", "10.*"]);
    assert!(!network.use_default_bypass);
    assert_eq!(network.sysproxy_guard_interval_secs, 5);
    assert_eq!(network.tun.stack, "gvisor");
    assert_eq!(network.tun.mtu, 9000);
    assert!(!network.tun.strict_route);
    assert_eq!(network.tun.route_exclude_address, ["192.168.0.0/16"]);

    let prefs = plan.preferences.as_ref().expect("preferences");
    assert_eq!(prefs.theme_mode.as_deref(), Some("dark"));
    assert_eq!(prefs.locale.as_deref(), Some("en-US"));
    assert_eq!(prefs.theme_seed_color, Some(0xFF18_67C0));
    let hotkeys = prefs.hotkeys.as_ref().expect("hotkeys");
    assert!(hotkeys.enabled);
    assert_eq!(hotkeys.toggle_window.as_deref(), Some("Ctrl+Shift+V"));
    assert_eq!(hotkeys.toggle_tun.as_deref(), Some("Ctrl+Alt+T"));
    let kernel = prefs.kernel.as_ref().expect("kernel defaults");
    assert_eq!(kernel.log_level, "warning");
    assert!(kernel.unified_delay && kernel.auto_close_connections);
    assert_eq!(kernel.default_delay_test_timeout_ms, 500);

    for expected in [
        ClientImportNote::PortKept {
            port: busy_port,
            kept: current.mixed_port,
        },
        ClientImportNote::SwitchesSkipped,
        ClientImportNote::RemoteProfileNeedsRefresh {
            name: "Airport B".into(),
        },
        ClientImportNote::LocalProfileSkipped {
            name: "Local D".into(),
        },
        ClientImportNote::SequencesConverted {
            name: "Airport A".into(),
        },
        ClientImportNote::UnmappedHotkey("clash_mode_rule,Alt+R".into()),
        ClientImportNote::SettingsIgnored(vec!["webdav_url".into()]),
    ] {
        assert!(
            plan.notes.contains(&expected),
            "missing {expected:?} in {:?}",
            plan.notes
        );
    }
    assert!(
        plan.notes.iter().any(|note| matches!(
            note,
            ClientImportNote::UnreadableFile { error, .. } if error.contains("unsafe")
        )),
        "path traversal is refused: {:?}",
        plan.notes
    );
    assert!(
        !plan.profiles.iter().any(|p| p.name == "Escape E"),
        "unsafe file name is not imported"
    );
    drop(busy);
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn apply_backs_up_then_imports_every_selected_part() {
    let cvr = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    write_cvr_fixture(cvr.path(), port);

    let mut handle = spawn(data.path(), false);
    let bus = handle.bus().clone();
    bus.save_override_content(OverrideTarget::GlobalMerge, "mode: rule\n")
        .await
        .expect("seed an existing global merge");
    bus.set_theme_mode("light")
        .await
        .expect("seed settings.toml");
    let plan = bus
        .plan_client_import(ImportClient::ClashVergeRev, Some(cvr.path().to_path_buf()))
        .await
        .expect("plan");
    let parts: BTreeSet<_> = ClientImportPart::ALL.into_iter().collect();
    let report = bus.apply_client_import(plan, parts).await.expect("apply");

    assert_eq!(report.client, ImportClient::ClashVergeRev);
    assert_eq!(report.failed, Vec::new());
    assert_eq!(report.applied, ClientImportPart::ALL.to_vec());
    assert!(
        report
            .backup_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with("import-clash-verge-rev-")),
        "backup folder should carry client slug: {}",
        report.backup_dir.display()
    );
    assert_eq!(
        std::fs::read_to_string(
            report
                .backup_dir
                .join("overrides")
                .join("global.merge.yaml")
        )
        .unwrap(),
        "mode: rule\n",
        "backup holds Verve's data from before the import"
    );
    let backed_up_settings =
        std::fs::read_to_string(report.backup_dir.join("settings.toml")).unwrap();
    assert!(
        backed_up_settings.contains("theme_mode = \"light\""),
        "{backed_up_settings}"
    );

    let settings = handle.snapshot().settings.syncable.clone();
    assert_eq!(settings.profiles.len(), 3);
    let a = settings
        .profiles
        .iter()
        .find(|p| p.name == "Airport A")
        .unwrap();
    assert_eq!(settings.active_profile_id.as_deref(), Some(a.id.as_str()));
    assert_eq!(
        settings.profile_web_page_url(&a.id),
        Some("https://panel.example.com/user")
    );
    let merge = bus
        .read_override_content(OverrideTarget::ProfileMerge(a.id.clone()))
        .await
        .unwrap();
    assert!(merge.contains("seq.example"), "{merge}");
    let usage = handle
        .snapshot()
        .profiles
        .usages
        .get(&a.id)
        .cloned()
        .unwrap();
    assert_eq!(usage.updated_at_unix_secs, 1_733_300_000);
    assert_eq!(usage.total_bytes, Some(1000));

    let c = settings
        .profiles
        .iter()
        .find(|p| p.name == "Local C")
        .unwrap();
    assert!(c.merge_file_name.is_none() && c.script_file_name.is_none());

    let b = settings
        .profiles
        .iter()
        .find(|p| p.name == "Airport B")
        .unwrap();
    assert_eq!(report.refreshing_profile_ids, std::slice::from_ref(&b.id));
    let mut refreshed = false;
    for _ in 0..100 {
        let raw = bus
            .read_override_content(OverrideTarget::ProfileRaw(b.id.clone()))
            .await
            .unwrap();
        if raw.contains("refreshed") {
            refreshed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        refreshed,
        "missing remote profile is refreshed from its URL"
    );

    assert!(settings.global_merge_enabled && !settings.global_script_enabled);
    assert!(
        bus.read_override_content(OverrideTarget::GlobalMerge)
            .await
            .unwrap()
            .contains("store-selected")
    );
    assert!(settings.dns.enabled && settings.dns.mode == "yaml");
    assert_eq!(settings.mixed_port, port);
    assert!(settings.allow_lan && settings.ipv6);
    assert_eq!(settings.tun.stack, "gvisor");
    assert!(!settings.tun_enabled, "switches are never imported");
    assert!(!settings.system_proxy_enabled);
    assert_eq!(settings.locale, "en-US");
    assert_eq!(settings.theme_mode, "dark");
    assert_eq!(settings.log_level, "warning");
    assert_eq!(
        settings.hotkeys.toggle_window.as_deref(),
        Some("Ctrl+Shift+V")
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_failing_part_does_not_block_the_others() {
    let cvr = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    write_cvr_fixture(cvr.path(), port);

    let mut handle = spawn(data.path(), true);
    let bus = handle.bus().clone();
    let plan = bus
        .plan_client_import(ImportClient::ClashVergeRev, Some(cvr.path().to_path_buf()))
        .await
        .expect("plan");
    assert_eq!(plan.network.as_ref().unwrap().mixed_port, port);
    let before = handle.snapshot().settings.syncable.clone();

    // The port is taken between planning and applying: the network part fails on its own.
    // Bind loopback rather than 0.0.0.0 so Windows Defender Firewall is never prompted during
    // tests; the bind-only port precheck still rejects the `allow_lan = true` wildcard target.
    let _taken = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let parts: BTreeSet<_> = [ClientImportPart::Network, ClientImportPart::Dns]
        .into_iter()
        .collect();
    let report = bus.apply_client_import(plan, parts).await.expect("apply");

    assert_eq!(report.applied, [ClientImportPart::Dns]);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, ClientImportPart::Network);
    let after = handle.snapshot().settings.syncable.clone();
    assert_eq!(after.mixed_port, before.mixed_port);
    assert!(after.dns.enabled);
    assert!(after.profiles.is_empty(), "unselected parts are untouched");

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn non_cvr_directory_is_rejected_and_reimport_skips_existing_profiles() {
    let empty = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut handle = spawn(data.path(), false);
    let bus = handle.bus().clone();
    let err = bus
        .plan_client_import(
            ImportClient::ClashVergeRev,
            Some(empty.path().to_path_buf()),
        )
        .await
        .expect_err("not a CVR directory");
    assert!(matches!(err, CoreError::InvalidInput(_)), "{err}");

    let cvr = tempfile::tempdir().unwrap();
    write_cvr_fixture(cvr.path(), free_port());
    let plan = bus
        .plan_client_import(ImportClient::ClashVergeRev, Some(cvr.path().to_path_buf()))
        .await
        .unwrap();
    bus.apply_client_import(plan, [ClientImportPart::Profiles].into_iter().collect())
        .await
        .unwrap();
    let again = bus
        .plan_client_import(ImportClient::ClashVergeRev, Some(cvr.path().to_path_buf()))
        .await
        .unwrap();
    // Airport B keeps its URL, Local C has identical content: nothing is imported twice.
    assert!(again.profiles.is_empty(), "{:?}", again.profiles);
    for name in ["Airport A", "Airport B", "Local C"] {
        assert!(
            again
                .notes
                .contains(&ClientImportNote::ProfileAlreadyPresent { name: name.into() })
        );
    }

    handle.shutdown().await.unwrap();
}

// -------------------------------------------------------------------------------------------
// Original Clash Verge (`zzzgydi/clash-verge` v1.3.x)

fn write_clash_verge_fixture(dir: &Path, mixed_port: u16) {
    let profiles = dir.join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        dir.join("profiles.yaml"),
        r#"current: Rsub1
chain:
  - mGlobal1
  - mGlobal2
  - sScript1
  - sScript2
items:
  - uid: Rsub1
    type: remote
    name: Verge Sub
    file: Rsub1.yaml
    url: https://verge.example.com/sub?token=1
    updated: 1730000000
    extra: { upload: 12, download: 34, total: 5000, expire: 1850000000 }
    option:
      user_agent: clash-verge/v1.3.8
      self_proxy: true
      update_interval: 720
  - uid: Rmissing
    type: remote
    name: Verge Missing Remote
    file: Rmissing.yaml
    url: https://verge.example.com/missing
  - uid: Llocal1
    type: local
    name: Verge Local
    file: Llocal1.yaml
  - uid: Lmissing
    type: local
    name: Verge Missing Local
    file: Lmissing.yaml
  - uid: Lescape
    type: local
    name: Verge Escape
    file: ../outside.yaml
  - { uid: mGlobal1, type: merge, name: Merge One, file: mGlobal1.yaml }
  - { uid: mGlobal2, type: merge, name: Merge Two, file: mGlobal2.yaml }
  - { uid: sScript1, type: script, name: Script One, file: sScript1.js }
  - { uid: sScript2, type: script, name: Script Two, file: sScript2.js }
"#,
    )
    .unwrap();

    for (name, content) in [
        (
            "Rsub1.yaml",
            "proxies:\n  - { name: jp, type: ss, server: 2.2.2.2, port: 443, cipher: aes-128-gcm, password: y }\nrules:\n  - MATCH,DIRECT\n",
        ),
        ("Llocal1.yaml", "proxies: []\nrules:\n  - MATCH,DIRECT\n"),
        (
            "mGlobal1.yaml",
            "prepend-rules:\n  - DOMAIN,first.verge,DIRECT\nappend-rules:\n  - DOMAIN,tail1.verge,PROXY\nprofile:\n  store-selected: true\n",
        ),
        (
            "mGlobal2.yaml",
            "prepend-rules:\n  - DOMAIN,second.verge,DIRECT\nappend-rules:\n  - DOMAIN,tail2.verge,PROXY\nprofile:\n  store-fake-ip: true\n",
        ),
        (
            "sScript1.js",
            "function main(config) {\n  config['mode'] = 'rule';\n  return config;\n}\n",
        ),
        (
            "sScript2.js",
            "function main(config) {\n  config['ipv6'] = true;\n  return config;\n}\n",
        ),
    ] {
        std::fs::write(profiles.join(name), content).unwrap();
    }

    std::fs::write(
        dir.join("verge.yaml"),
        r##"language: zh
theme_mode: dark
theme_setting:
  primary_color: "#2288EE"
verge_mixed_port: 1
use_default_bypass: false
default_latency_timeout: 999
enable_global_hotkey: false
enable_system_proxy: true
system_proxy_bypass: "localhost;10.*"
enable_proxy_guard: true
proxy_guard_duration: 15
auto_close_connection: true
default_latency_test: https://cp.cloudflare.com/generate_204
hotkeys:
  - open_dashboard,Ctrl+Shift+D
  - toggle_system_proxy,Alt+P
  - clash_mode_direct,Alt+X
enable_builtin_enhanced: true
enable_clash_fields: false
clash_core: clash
web_ui_list:
  - http://yacd.haishan.me
"##,
    )
    .unwrap();

    std::fs::write(
        dir.join("config.yaml"),
        format!(
            "mixed-port: {mixed_port}\nallow-lan: true\nipv6: true\nlog-level: debug\nunified-delay: true\ntun:\n  enable: true\n  stack: mixed\n  auto-route: false\n  dns-hijack: [any:53]\ndns:\n  enable: true\n  enhanced-mode: fake-ip\n  nameserver:\n    - 223.5.5.5\nhosts:\n  nas.lan: 10.0.0.2\n"
        ),
    )
    .unwrap();
}

#[tokio::test]
async fn clash_verge_plan_and_apply_maps_chains_open_dashboard_and_inline_dns() {
    let src = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    write_clash_verge_fixture(src.path(), port);
    let before = snapshot_of_cvr_dir(src.path());

    let mut handle = spawn(data.path(), false);
    let bus = handle.bus().clone();
    let initial = handle.snapshot().settings.syncable.clone();

    let plan = bus
        .plan_client_import(ImportClient::ClashVerge, Some(src.path().to_path_buf()))
        .await
        .expect("clash verge plan");

    assert_eq!(plan.client, ImportClient::ClashVerge);
    assert_eq!(
        before,
        snapshot_of_cvr_dir(src.path()),
        "Clash Verge files untouched"
    );
    assert_eq!(plan.available_parts(), ClientImportPart::ALL.to_vec());

    // Profiles
    let names: Vec<&str> = plan.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Verge Sub", "Verge Missing Remote", "Verge Local"]);
    let sub = &plan.profiles[0];
    assert!(sub.current);
    assert_eq!(
        sub.source,
        ProfileSource::Remote {
            url: "https://verge.example.com/sub?token=1".into(),
            update_interval_mins: Some(720),
            use_proxy: true,
            user_agent: Some("clash-verge/v1.3.8".into()),
            timeout_secs: None,
            accept_invalid_certs: false,
        }
    );
    assert_eq!(sub.usage, Some((12, 34, Some(5000), Some(1_850_000_000))));
    assert!(plan.profiles[1].yaml.is_none());

    // Multi-merge chain combined in order & multi-script keeps first with warning
    let global_merge = plan.global_merge.as_deref().expect("combined global merge");
    let second_pos = global_merge.find("second.verge").unwrap();
    let first_pos = global_merge.find("first.verge").unwrap();
    assert!(
        second_pos < first_pos,
        "later prepend-rules come first:\n{global_merge}"
    );
    assert!(global_merge.contains("store-selected"));
    assert!(global_merge.contains("store-fake-ip"));
    let global_script = plan.global_script.as_deref().expect("first script");
    assert!(global_script.contains("'rule'"));
    assert!(!global_script.contains("ipv6"));

    // Inline DNS from config.yaml
    let dns = plan.dns.as_ref().expect("inline dns");
    assert!(dns.enabled);
    assert_eq!(dns.mode, "yaml");
    assert!(dns.raw_yaml.contains("223.5.5.5"));
    assert!(dns.raw_yaml.contains("nas.lan"));

    // Network: reads config.yaml mixed-port (ignores verge_mixed_port) & keeps current use_default_bypass
    let net = plan.network.as_ref().expect("network");
    assert_eq!(net.mixed_port, port);
    assert!(net.allow_lan && net.ipv6);
    assert_eq!(net.system_proxy_bypass, ["localhost", "10.*"]);
    assert_eq!(net.use_default_bypass, initial.use_default_bypass);
    assert!(net.sysproxy_guard_enabled);
    assert_eq!(net.sysproxy_guard_interval_secs, 15);
    assert_eq!(net.tun.stack, "mixed");
    assert!(!net.tun.auto_route);

    // Preferences: open_dashboard works without enable_global_hotkey, timeout stays at current
    let prefs = plan.preferences.as_ref().expect("preferences");
    assert_eq!(prefs.locale.as_deref(), Some("zh-CN"));
    assert_eq!(prefs.theme_mode.as_deref(), Some("dark"));
    assert_eq!(prefs.theme_seed_color, Some(0xFF22_88EE));
    let hotkeys = prefs.hotkeys.as_ref().expect("hotkeys");
    assert!(hotkeys.enabled);
    assert_eq!(hotkeys.toggle_window.as_deref(), Some("Ctrl+Shift+D"));
    assert_eq!(hotkeys.toggle_system_proxy.as_deref(), Some("Alt+P"));
    let kernel = prefs.kernel.as_ref().expect("kernel");
    assert_eq!(kernel.log_level, "debug");
    assert!(kernel.unified_delay && kernel.auto_close_connections);
    assert_eq!(
        kernel.default_delay_test_timeout_ms,
        initial.default_delay_test_timeout_ms
    );

    // Notes
    for expected in [
        ClientImportNote::OverridesCombined {
            target: "Global".into(),
            count: 2,
        },
        ClientImportNote::SwitchesSkipped,
        ClientImportNote::RemoteProfileNeedsRefresh {
            name: "Verge Missing Remote".into(),
        },
        ClientImportNote::LocalProfileSkipped {
            name: "Verge Missing Local".into(),
        },
        ClientImportNote::UnmappedHotkey("clash_mode_direct,Alt+X".into()),
        ClientImportNote::SettingsIgnored(vec![
            "clash_core".into(),
            "enable_clash_fields".into(),
            "web_ui_list".into(),
        ]),
    ] {
        assert!(
            plan.notes.contains(&expected),
            "missing {expected:?} in {:?}",
            plan.notes
        );
    }
    assert!(plan.notes.iter().any(|note| matches!(
        note,
        ClientImportNote::PartialMapping { detail }
            if detail.contains("Script One") && detail.contains("Script Two")
    )));
    assert!(plan.notes.iter().any(|note| matches!(
        note,
        ClientImportNote::UnreadableFile { error, .. } if error.contains("unsafe")
    )));

    // Apply all parts through coordinator
    let report = bus
        .apply_client_import(plan, ClientImportPart::ALL.into_iter().collect())
        .await
        .expect("apply clash verge");
    assert_eq!(report.client, ImportClient::ClashVerge);
    assert_eq!(report.failed, Vec::new());
    assert_eq!(report.applied, ClientImportPart::ALL.to_vec());
    assert!(
        report
            .backup_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("import-clash-verge-"))
    );

    let applied = handle.snapshot().settings.syncable.clone();
    assert_eq!(applied.profiles.len(), 3);
    assert_eq!(applied.mixed_port, port);
    assert!(applied.global_merge_enabled && applied.global_script_enabled);
    assert!(applied.dns.enabled && applied.dns.raw_yaml.contains("nas.lan"));
    assert_eq!(
        applied.hotkeys.toggle_window.as_deref(),
        Some("Ctrl+Shift+D")
    );
    assert!(!applied.system_proxy_enabled && !applied.tun_enabled);

    // Re-plan verifies deduplication
    let reimport = bus
        .plan_client_import(ImportClient::ClashVerge, Some(src.path().to_path_buf()))
        .await
        .expect("replan");
    assert!(reimport.profiles.is_empty());
    for name in ["Verge Sub", "Verge Missing Remote", "Verge Local"] {
        assert!(
            reimport
                .notes
                .contains(&ClientImportNote::ProfileAlreadyPresent { name: name.into() })
        );
    }

    handle.shutdown().await.unwrap();
}

// -------------------------------------------------------------------------------------------
// Clash Nyanpasu v1.6.x (`nyanpasu-config.yaml` + `clash-guard-overrides.yaml`)

fn write_nyanpasu_v1_fixture(dir: &Path, mixed_port: u16) {
    let profiles = dir.join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        dir.join("profiles.yaml"),
        r#"current: Rnyan1
chain:
  - mGlobal
  - sGlobalLua
  - sGlobalJs
items:
  - uid: Rnyan1
    type: remote
    name: Nyan Sub
    file: Rnyan1.yaml
    url: https://nyan.example.com/sub
    updated: 1735000000
    extra: { upload: 50, download: 60, total: 9000, expire: 1900000000 }
    option:
      user_agent: clash-nyanpasu/v1.6.1
      self_proxy: true
      update_interval: 360
    chains:
      - mProf1
      - mProf2
      - sProfLua
      - sProfJs
  - uid: Lnyan2
    type: local
    name: Nyan Local
    file: Lnyan2.yaml
  - { uid: mGlobal, type: merge, name: Global Merge, file: mGlobal.yaml }
  - { uid: mProf1, type: merge, name: Prof Merge 1, file: mProf1.yaml }
  - { uid: mProf2, type: merge, name: Prof Merge 2, file: mProf2.yaml }
  - uid: sGlobalLua
    type:
      script: lua
    name: Global Lua
    file: sGlobalLua.lua
  - uid: sGlobalJs
    type:
      script: javascript
    name: Global JS
    file: sGlobalJs.js
  - uid: sProfLua
    type:
      script: lua
    name: Prof Lua
    file: sProfLua.lua
  - uid: sProfJs
    type:
      script: javascript
    name: Prof JS
    file: sProfJs.js
"#,
    )
    .unwrap();

    for (name, content) in [
        (
            "Rnyan1.yaml",
            "proxies:\n  - { name: sg, type: ss, server: 3.3.3.3, port: 443, cipher: aes-128-gcm, password: z }\nrules:\n  - MATCH,DIRECT\n",
        ),
        ("Lnyan2.yaml", "proxies: []\nrules:\n  - MATCH,DIRECT\n"),
        ("mGlobal.yaml", "profile:\n  store-selected: true\n"),
        ("mProf1.yaml", "prepend-rules:\n  - DOMAIN,p1.nyan,DIRECT\n"),
        ("mProf2.yaml", "prepend-rules:\n  - DOMAIN,p2.nyan,DIRECT\n"),
        ("sGlobalLua.lua", "function main(c) return c end\n"),
        (
            "sGlobalJs.js",
            "function main(config) {\n  config['ipv6'] = true;\n  return config;\n}\n",
        ),
        ("sProfLua.lua", "function main(c) return c end\n"),
        (
            "sProfJs.js",
            "function main(config) {\n  config['log-level'] = 'debug';\n  return config;\n}\n",
        ),
    ] {
        std::fs::write(profiles.join(name), content).unwrap();
    }

    std::fs::write(
        dir.join("nyanpasu-config.yaml"),
        format!(
            r##"language: zh
theme_mode: light
theme_setting:
  primary_color: "#FF6699"
verge_mixed_port: {mixed_port}
tun_stack: gvisor
enable_tun_mode: true
system_proxy_bypass: "localhost,127.0.0.1"
enable_proxy_guard: true
proxy_guard_duration: 20
auto_close_connection: true
default_latency_test: https://www.gstatic.com/generate_204
hotkeys:
  - open_or_close_dashboard,Ctrl+Shift+N
  - toggle_tun_mode,Ctrl+Alt+N
  - clash_mode_global,Alt+G
clash_core: clash-rs
enable_random_port: true
"##
        ),
    )
    .unwrap();

    std::fs::write(
        dir.join("clash-guard-overrides.yaml"),
        "mixed-port: 1\nallow-lan: true\nipv6: true\nlog-level: info\nunified-delay: true\ndns:\n  enable: true\n  nameserver:\n    - 1.1.1.1\n",
    )
    .unwrap();
}

#[tokio::test]
async fn nyanpasu_v1_plan_and_apply_handles_chains_lua_warning_and_tun_stack() {
    let src = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    write_nyanpasu_v1_fixture(src.path(), port);
    let before = snapshot_of_cvr_dir(src.path());

    let mut handle = spawn(data.path(), false);
    let bus = handle.bus().clone();
    let plan = bus
        .plan_client_import(ImportClient::ClashNyanpasu, Some(src.path().to_path_buf()))
        .await
        .expect("nyanpasu v1 plan");

    assert_eq!(plan.client, ImportClient::ClashNyanpasu);
    assert_eq!(before, snapshot_of_cvr_dir(src.path()));
    assert_eq!(plan.available_parts(), ClientImportPart::ALL.to_vec());

    // Profiles & per-profile chains
    assert_eq!(plan.profiles.len(), 2);
    let sub = &plan.profiles[0];
    assert_eq!(sub.name, "Nyan Sub");
    assert!(sub.current);
    let prof_merge = sub.merge_yaml.as_deref().expect("combined profile merge");
    assert!(prof_merge.find("p2.nyan").unwrap() < prof_merge.find("p1.nyan").unwrap());
    assert!(sub.script.as_deref().unwrap().contains("debug"));

    // Global chain
    assert!(
        plan.global_merge
            .as_deref()
            .unwrap()
            .contains("store-selected")
    );
    assert!(plan.global_script.as_deref().unwrap().contains("ipv6"));

    // Lua scripts emit IncompatibleScript
    assert!(plan.notes.iter().any(|note| matches!(
        note,
        ClientImportNote::IncompatibleScript { name, reason }
            if name == "Global Lua" && reason.contains("Lua")
    )));
    assert!(plan.notes.iter().any(|note| matches!(
        note,
        ClientImportNote::IncompatibleScript { name, reason }
            if name == "Prof Lua" && reason.contains("Lua")
    )));
    assert!(plan.notes.contains(&ClientImportNote::OverridesCombined {
        target: "Nyan Sub".into(),
        count: 2,
    }));

    // Network & Preferences
    let net = plan.network.as_ref().expect("network");
    assert_eq!(net.mixed_port, port);
    assert_eq!(net.tun.stack, "gvisor");
    assert!(net.allow_lan && net.ipv6);
    assert_eq!(net.system_proxy_bypass, ["localhost", "127.0.0.1"]);
    assert_eq!(net.sysproxy_guard_interval_secs, 20);

    let prefs = plan.preferences.as_ref().expect("prefs");
    assert_eq!(prefs.locale.as_deref(), Some("zh-CN"));
    assert_eq!(prefs.theme_mode.as_deref(), Some("light"));
    assert_eq!(prefs.theme_seed_color, Some(0xFFFF_6699));
    let hotkeys = prefs.hotkeys.as_ref().expect("hotkeys");
    assert!(hotkeys.enabled);
    assert_eq!(hotkeys.toggle_window.as_deref(), Some("Ctrl+Shift+N"));
    assert_eq!(hotkeys.toggle_tun.as_deref(), Some("Ctrl+Alt+N"));
    assert!(plan.notes.contains(&ClientImportNote::UnmappedHotkey(
        "clash_mode_global,Alt+G".into()
    )));
    assert!(plan.notes.contains(&ClientImportNote::SettingsIgnored(vec![
        "clash_core".into(),
        "enable_random_port".into(),
    ])));

    // Coordinator apply & backup slug
    let report = bus
        .apply_client_import(plan, ClientImportPart::ALL.into_iter().collect())
        .await
        .expect("apply nyanpasu v1");
    assert_eq!(report.client, ImportClient::ClashNyanpasu);
    assert_eq!(report.failed, Vec::new());
    assert!(
        report
            .backup_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("import-clash-nyanpasu-"))
    );

    let settings = handle.snapshot().settings.syncable.clone();
    assert_eq!(settings.profiles.len(), 2);
    assert_eq!(settings.tun.stack, "gvisor");
    assert!(settings.global_merge_enabled && settings.global_script_enabled);
    assert!(!settings.tun_enabled);

    // Re-plan skips existing profiles
    let again = bus
        .plan_client_import(ImportClient::ClashNyanpasu, Some(src.path().to_path_buf()))
        .await
        .unwrap();
    assert!(again.profiles.is_empty());

    handle.shutdown().await.unwrap();
}

// -------------------------------------------------------------------------------------------
// Clash Nyanpasu v2.0+ (`application.yaml` + `clash-config.yaml` + modular `profiles.yaml`)

fn write_nyanpasu_v2_fixture(dir: &Path, mixed_port: u16) {
    let profiles = dir.join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        dir.join("profiles.yaml"),
        r#"current: cfgRemote
global_transforms:
  - tOverlay1
  - tOverlay2
  - tLuaGlobal
  - tJsGlobal
items:
  - uid: cfgRemote
    name: Nyan V2 Sub
    desc: Primary subscription
    type: config
    config:
      type: file
      transforms:
        - tProfOverlay
        - tProfJs
      source:
        type: remote
        file: remote.yaml
        updated_at: 1740000000
        url: https://v2.nyan.example.com/sub
        option:
          user_agent: nyanpasu/2.0.1
          self_proxy: true
          update_interval_minutes: 360
        subscription:
          upload: 100
          download: 200
          total: 5000
          expire: 1900000000
  - uid: cfgLocalManaged
    name: Managed Local
    type: config
    config:
      type: file
      source:
        type: local
        binding:
          type: managed
          file: managed.yaml
          updated_at: 1740000100
  - uid: cfgLocalExternal
    name: External Local
    type: config
    config:
      type: file
      source:
        type: local
        binding:
          type: external
          file: external.yaml
          target: "C:\\external\\profile.yaml"
          mode: mirror
  - uid: cfgComposition
    name: Composed Profile
    type: config
    config:
      type: composition
      base: cfgRemote
      extend_proxies_from:
        - cfgLocalManaged
  - uid: tOverlay1
    name: Global Overlay 1
    type: transform
    transform:
      type: overlay
      source:
        type: local
        binding:
          type: managed
          file: overlay1.yaml
  - uid: tOverlay2
    name: Global Overlay 2
    type: transform
    transform:
      type: overlay
      source:
        type: local
        binding:
          type: managed
          file: overlay2.yaml
  - uid: tLuaGlobal
    name: V2 Lua Transform
    type: transform
    transform:
      type: script
      runtime: lua
      source:
        type: local
        binding:
          type: managed
          file: global.lua
  - uid: tJsGlobal
    name: V2 JS Transform
    type: transform
    transform:
      type: script
      runtime: javascript
      source:
        type: local
        binding:
          type: managed
          file: global.js
  - uid: tProfOverlay
    name: Profile Overlay
    type: transform
    transform:
      type: overlay
      source:
        type: local
        binding:
          type: managed
          file: prof_overlay.yaml
  - uid: tProfJs
    name: Profile JS
    type: transform
    transform:
      type: script
      runtime: javascript
      source:
        type: local
        binding:
          type: managed
          file: prof.js
"#,
    )
    .unwrap();

    for (name, content) in [
        (
            "remote.yaml",
            "proxies:\n  - { name: us, type: ss, server: 4.4.4.4, port: 443, cipher: aes-128-gcm, password: w }\nrules:\n  - MATCH,DIRECT\n",
        ),
        (
            "managed.yaml",
            "proxies: []\nrules:\n  - DOMAIN,managed.local,DIRECT\n",
        ),
        (
            "external.yaml",
            "proxies: []\nrules:\n  - DOMAIN,external.local,DIRECT\n",
        ),
        ("overlay1.yaml", "prepend-rules:\n  - DOMAIN,g1.v2,DIRECT\n"),
        ("overlay2.yaml", "prepend-rules:\n  - DOMAIN,g2.v2,DIRECT\n"),
        ("global.lua", "function main(c) return c end\n"),
        (
            "global.js",
            "function main(config) {\n  config['unified-delay'] = true;\n  return config;\n}\n",
        ),
        (
            "prof_overlay.yaml",
            "append-rules:\n  - DOMAIN,prof.v2,PROXY\n",
        ),
        (
            "prof.js",
            "function main(config) {\n  config['mode'] = 'rule';\n  return config;\n}\n",
        ),
    ] {
        std::fs::write(profiles.join(name), content).unwrap();
    }

    std::fs::write(
        dir.join("application.yaml"),
        r#"language: en-US
theme_mode: dark
theme_color: "rgb(24, 103, 192)"
system_proxy_bypass: "localhost;*.local"
enable_proxy_guard: true
proxy_guard_interval: 30
default_latency_test: https://cp.cloudflare.com/generate_204
default_latency_timeout_ms: 3500
hotkeys:
  - open_or_close_dashboard,CmdOrControl+Shift+Y
  - toggle_system_proxy,Alt+S
  - toggle_transparent_proxy,Alt+T
enable_service_mode: true
core: mihomo
"#,
    )
    .unwrap();

    std::fs::write(
        dir.join("clash-config.yaml"),
        format!(
            r#"mixed_port:
  kind: fixed
  start_port: {mixed_port}
enable_tun_mode: true
tun_stack: mips
tun:
  auto-route:
    type: nyanpasu
    value: false
  mtu: 1500
overrides:
  log-level: warning
  allow-lan: true
  ipv6:
    type: nyanpasu
    value: true
  unified-delay:
    type: nyanpasu
    value: true
break_connection:
  on_proxy_change: proxy_group
  on_profile_change: all
dns_control: nyanpasu
dns:
  enhanced-mode: fake-ip
  nameserver:
    - https://doh.pub/dns-query
hosts_control: nyanpasu
hosts:
  v2.lan: 192.168.2.2
"#
        ),
    )
    .unwrap();
}

#[tokio::test]
async fn nyanpasu_v2_plan_and_apply_handles_modular_profiles_transforms_and_clash_config() {
    let src = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    write_nyanpasu_v2_fixture(src.path(), port);
    let before = snapshot_of_cvr_dir(src.path());

    let mut handle = spawn(data.path(), false);
    let bus = handle.bus().clone();
    let default_stack = handle.snapshot().settings.syncable.tun.stack.clone();

    let plan = bus
        .plan_client_import(ImportClient::ClashNyanpasu, Some(src.path().to_path_buf()))
        .await
        .expect("nyanpasu v2 plan");

    assert_eq!(plan.client, ImportClient::ClashNyanpasu);
    assert_eq!(before, snapshot_of_cvr_dir(src.path()));
    assert_eq!(plan.available_parts(), ClientImportPart::ALL.to_vec());

    // Profiles (remote + managed local + external local; composition skipped with PartialMapping)
    let names: Vec<&str> = plan.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Nyan V2 Sub", "Managed Local", "External Local"]);
    let sub = &plan.profiles[0];
    assert!(sub.current);
    assert_eq!(
        sub.source,
        ProfileSource::Remote {
            url: "https://v2.nyan.example.com/sub".into(),
            update_interval_mins: Some(360),
            use_proxy: true,
            user_agent: Some("nyanpasu/2.0.1".into()),
            timeout_secs: None,
            accept_invalid_certs: false,
        }
    );
    assert_eq!(sub.updated_at_unix_secs, Some(1_740_000_000));
    assert_eq!(sub.usage, Some((100, 200, Some(5000), Some(1_900_000_000))));
    assert!(sub.merge_yaml.as_deref().unwrap().contains("prof.v2"));
    assert!(sub.script.as_deref().unwrap().contains("'rule'"));

    // Global transforms combined + Lua warning
    let global_merge = plan.global_merge.as_deref().expect("global merge");
    assert!(global_merge.find("g2.v2").unwrap() < global_merge.find("g1.v2").unwrap());
    assert!(
        plan.global_script
            .as_deref()
            .unwrap()
            .contains("unified-delay")
    );
    assert!(plan.notes.contains(&ClientImportNote::OverridesCombined {
        target: "Global".into(),
        count: 2,
    }));
    assert!(plan.notes.iter().any(|note| matches!(
        note,
        ClientImportNote::IncompatibleScript { name, .. } if name == "V2 Lua Transform"
    )));
    assert!(plan.notes.iter().any(|note| matches!(
        note,
        ClientImportNote::PartialMapping { detail } if detail.contains("Composed Profile")
    )));

    // DNS & Hosts controlled by nyanpasu
    let dns = plan.dns.as_ref().expect("dns");
    assert!(dns.enabled);
    assert!(dns.raw_yaml.contains("doh.pub"));
    assert!(dns.raw_yaml.contains("v2.lan"));

    // Network: fixed port, manageable bools, unsupported `mips` stack kept at default
    let net = plan.network.as_ref().expect("network");
    assert_eq!(net.mixed_port, port);
    assert!(net.allow_lan && net.ipv6);
    assert_eq!(net.system_proxy_bypass, ["localhost", "*.local"]);
    assert!(net.sysproxy_guard_enabled);
    assert_eq!(net.sysproxy_guard_interval_secs, 30);
    assert_eq!(net.tun.stack, default_stack);
    assert!(!net.tun.auto_route);
    assert_eq!(net.tun.mtu, 1500);
    assert!(plan.notes.iter().any(|note| matches!(
        note,
        ClientImportNote::PartialMapping { detail } if detail.contains("mips")
    )));
    assert!(plan.notes.contains(&ClientImportNote::SwitchesSkipped));

    // Preferences: rgb() theme_color, break_connection, default_latency_timeout_ms, hotkeys
    let prefs = plan.preferences.as_ref().expect("prefs");
    assert_eq!(prefs.locale.as_deref(), Some("en-US"));
    assert_eq!(prefs.theme_mode.as_deref(), Some("dark"));
    assert_eq!(prefs.theme_seed_color, Some(0xFF18_67C0));
    let hotkeys = prefs.hotkeys.as_ref().expect("hotkeys");
    assert!(hotkeys.enabled);
    assert_eq!(hotkeys.toggle_window.as_deref(), Some("Ctrl+Shift+Y"));
    assert_eq!(hotkeys.toggle_system_proxy.as_deref(), Some("Alt+S"));
    assert!(plan.notes.contains(&ClientImportNote::UnmappedHotkey(
        "toggle_transparent_proxy,Alt+T".into()
    )));
    let kernel = prefs.kernel.as_ref().expect("kernel");
    assert_eq!(kernel.log_level, "warning");
    assert!(kernel.unified_delay && kernel.auto_close_connections);
    assert_eq!(kernel.default_delay_test_timeout_ms, 3500);
    assert!(plan.notes.contains(&ClientImportNote::SettingsIgnored(vec![
        "enable_service_mode".into(),
    ])));

    // Coordinator apply
    let report = bus
        .apply_client_import(plan, ClientImportPart::ALL.into_iter().collect())
        .await
        .expect("apply nyanpasu v2");
    assert_eq!(report.failed, Vec::new());
    assert_eq!(report.applied, ClientImportPart::ALL.to_vec());

    let applied = handle.snapshot().settings.syncable.clone();
    assert_eq!(applied.profiles.len(), 3);
    assert_eq!(applied.mixed_port, port);
    assert_eq!(applied.theme_seed_color, Some(0xFF18_67C0));
    assert_eq!(applied.default_delay_test_timeout_ms, 3500);
    assert!(applied.dns.enabled && applied.dns.raw_yaml.contains("v2.lan"));

    // Re-plan skips all 3 existing profiles
    let again = bus
        .plan_client_import(ImportClient::ClashNyanpasu, Some(src.path().to_path_buf()))
        .await
        .unwrap();
    assert!(again.profiles.is_empty());
    for name in ["Nyan V2 Sub", "Managed Local", "External Local"] {
        assert!(
            again
                .notes
                .contains(&ClientImportNote::ProfileAlreadyPresent { name: name.into() })
        );
    }

    handle.shutdown().await.unwrap();
}

// -------------------------------------------------------------------------------------------
// Malformed files, portable/nested directory resolution, and legacy v1 fallback

#[tokio::test]
async fn verge_and_nyanpasu_bad_files_and_portable_layouts_are_handled_gracefully() {
    let empty = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut handle = spawn(data.path(), false);
    let bus = handle.bus().clone();

    for client in [ImportClient::ClashVerge, ImportClient::ClashNyanpasu] {
        let err = bus
            .plan_client_import(client, Some(empty.path().to_path_buf()))
            .await
            .expect_err("empty dir rejected");
        assert!(
            matches!(err, CoreError::InvalidInput(_)),
            "{client:?}: {err}"
        );
    }

    // Portable Clash Verge under `.config/clash-verge` with corrupt `verge.yaml` + valid profile
    let portable_verge = tempfile::tempdir().unwrap();
    let nested_verge = portable_verge.path().join(".config").join("clash-verge");
    std::fs::create_dir_all(nested_verge.join("profiles")).unwrap();
    std::fs::write(nested_verge.join("verge.yaml"), "theme_mode: [broken\n").unwrap();
    std::fs::write(
        nested_verge.join("profiles.yaml"),
        "items:\n  - { uid: L1, type: local, name: Good Local, file: L1.yaml }\n",
    )
    .unwrap();
    std::fs::write(
        nested_verge.join("profiles").join("L1.yaml"),
        "proxies: []\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();

    let verge_plan = bus
        .plan_client_import(
            ImportClient::ClashVerge,
            Some(portable_verge.path().to_path_buf()),
        )
        .await
        .expect("portable verge resolves");
    assert_eq!(verge_plan.profiles.len(), 1);
    assert!(verge_plan.notes.iter().any(|note| matches!(
        note,
        ClientImportNote::Unparsable { file, .. } if file == "verge.yaml"
    )));

    // Nested Nyanpasu under `config/` with corrupt `profiles.yaml` + valid `application.yaml`
    let nested_nyan_root = tempfile::tempdir().unwrap();
    let nested_nyan = nested_nyan_root.path().join("config");
    std::fs::create_dir_all(&nested_nyan).unwrap();
    std::fs::write(nested_nyan.join("profiles.yaml"), "items: [unclosed\n").unwrap();
    std::fs::write(
        nested_nyan.join("application.yaml"),
        "language: en\ntheme_mode: dark\n",
    )
    .unwrap();

    let nyan_plan = bus
        .plan_client_import(
            ImportClient::ClashNyanpasu,
            Some(nested_nyan_root.path().to_path_buf()),
        )
        .await
        .expect("nested nyanpasu resolves");
    assert!(nyan_plan.profiles.is_empty());
    assert_eq!(
        nyan_plan
            .preferences
            .as_ref()
            .and_then(|p| p.theme_mode.as_deref()),
        Some("dark")
    );
    assert!(nyan_plan.notes.iter().any(|note| matches!(
        note,
        ClientImportNote::Unparsable { file, .. } if file == "profiles.yaml"
    )));

    // Pre-1.6 Nyanpasu layout (`verge.yaml` + `config.yaml` + `profiles.yaml`)
    let legacy_nyan = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(legacy_nyan.path().join("profiles")).unwrap();
    std::fs::write(
        legacy_nyan.path().join("verge.yaml"),
        "language: en\ntheme_mode: light\nhotkeys:\n  - open_dashboard,Ctrl+Shift+L\n",
    )
    .unwrap();
    std::fs::write(
        legacy_nyan.path().join("config.yaml"),
        "allow-lan: true\nlog-level: info\n",
    )
    .unwrap();
    std::fs::write(
        legacy_nyan.path().join("profiles.yaml"),
        "items:\n  - { uid: Llegacy, type: local, name: Legacy Nyan, file: Llegacy.yaml }\n",
    )
    .unwrap();
    std::fs::write(
        legacy_nyan.path().join("profiles").join("Llegacy.yaml"),
        "proxies: []\nrules:\n  - DOMAIN,legacy.nyan,DIRECT\n",
    )
    .unwrap();

    let legacy_plan = bus
        .plan_client_import(
            ImportClient::ClashNyanpasu,
            Some(legacy_nyan.path().to_path_buf()),
        )
        .await
        .expect("legacy nyanpasu plan");
    assert_eq!(legacy_plan.profiles.len(), 1);
    assert_eq!(
        legacy_plan
            .preferences
            .as_ref()
            .and_then(|p| p.hotkeys.as_ref())
            .and_then(|h| h.toggle_window.as_deref()),
        Some("Ctrl+Shift+L")
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn cvr_import_maps_danger_accept_invalid_certs_with_security_note() {
    let cvr = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let profiles_dir = cvr.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(cvr.path().join("verge.yaml"), "language: zh\n").unwrap();
    std::fs::write(cvr.path().join("config.yaml"), "mixed-port: 7897\n").unwrap();
    std::fs::write(
        cvr.path().join("profiles.yaml"),
        r#"
current: Rselfsigned
items:
  - uid: Rselfsigned
    type: remote
    name: Self-Signed Airport
    file: Rselfsigned.yaml
    url: https://selfsigned.example.test/sub.yaml
    option:
      danger_accept_invalid_certs: true
      timeout_seconds: 20
  - uid: Rstrict
    type: remote
    name: Strict Airport
    file: Rstrict.yaml
    url: https://strict.example.test/sub.yaml
    option:
      danger_accept_invalid_certs: false
"#,
    )
    .unwrap();
    std::fs::write(
        profiles_dir.join("Rselfsigned.yaml"),
        "proxies:\n  - { name: ss1, type: direct }\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();
    std::fs::write(
        profiles_dir.join("Rstrict.yaml"),
        "proxies:\n  - { name: st1, type: direct }\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();

    let mut handle = spawn(data.path(), false);
    let plan = handle
        .bus()
        .plan_client_import(ImportClient::ClashVergeRev, Some(cvr.path().to_path_buf()))
        .await
        .expect("plan CVR danger_accept_invalid_certs");

    assert_eq!(plan.profiles.len(), 2);
    assert!(matches!(
        plan.profiles[0].source,
        ProfileSource::Remote {
            timeout_secs: Some(20),
            accept_invalid_certs: true,
            ..
        }
    ));
    assert!(matches!(
        plan.profiles[1].source,
        ProfileSource::Remote {
            accept_invalid_certs: false,
            ..
        }
    ));
    // Security reminder note emitted ONLY for the profile with danger_accept_invalid_certs: true.
    assert!(
        plan.notes
            .contains(&ClientImportNote::AcceptInvalidCertsEnabled {
                name: "Self-Signed Airport".into(),
            })
    );
    assert!(
        !plan
            .notes
            .contains(&ClientImportNote::AcceptInvalidCertsEnabled {
                name: "Strict Airport".into(),
            })
    );

    // Apply import and verify accept_invalid_certs persists cleanly in settings.toml.
    let report = handle
        .bus()
        .apply_client_import(plan, BTreeSet::from([ClientImportPart::Profiles]))
        .await
        .expect("apply CVR profiles");
    assert_eq!(report.imported_profiles.len(), 2);

    let persisted = ConfigManager::open(data.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    let self_signed = persisted
        .profiles
        .iter()
        .find(|p| p.name == "Self-Signed Airport")
        .expect("imported self-signed profile");
    let strict = persisted
        .profiles
        .iter()
        .find(|p| p.name == "Strict Airport")
        .expect("imported strict profile");
    assert!(matches!(
        self_signed.source,
        ProfileSource::Remote {
            accept_invalid_certs: true,
            ..
        }
    ));
    assert!(matches!(
        strict.source,
        ProfileSource::Remote {
            accept_invalid_certs: false,
            ..
        }
    ));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn cvr_imports_sniffer_mode_and_find_process_mode_and_applies_via_coordinator() {
    use verve_config::SnifferMode;

    let src = tempfile::tempdir().unwrap();
    std::fs::write(
        src.path().join("verge.yaml"),
        "language: en\nauto_close_connection: true\n",
    )
    .unwrap();
    std::fs::write(
        src.path().join("config.yaml"),
        "log-level: warning\nunified-delay: true\nfind-process-mode: always\nsniffer:\n  enable: false\n",
    )
    .unwrap();
    std::fs::write(src.path().join("profiles.yaml"), "items: []\n").unwrap();

    let data = tempfile::tempdir().unwrap();
    let mut handle = spawn(data.path(), false);
    let plan = handle
        .bus()
        .plan_client_import(ImportClient::ClashVergeRev, Some(src.path().to_path_buf()))
        .await
        .expect("plan CVR sniffer + find-process-mode");
    let kernel = plan
        .preferences
        .as_ref()
        .and_then(|prefs| prefs.kernel.as_ref())
        .expect("kernel preferences plan");
    assert_eq!(kernel.sniffer_mode, Some(SnifferMode::Off));
    assert_eq!(kernel.find_process_mode.as_deref(), Some("always"));

    handle
        .bus()
        .apply_client_import(plan, BTreeSet::from([ClientImportPart::Preferences]))
        .await
        .expect("apply CVR preferences");

    let snap = handle.snapshot();
    assert_eq!(snap.settings.syncable.sniffer_mode, Some(SnifferMode::Off));
    assert_eq!(
        snap.settings.syncable.effective_sniffer_mode(),
        SnifferMode::Off
    );
    assert!(!snap.settings.syncable.dns.sniffer_enabled);
    assert_eq!(snap.settings.syncable.find_process_mode, "always");

    // Verify direct commands update and mirror downgrade fields cleanly.
    handle
        .bus()
        .set_sniffer_mode(SnifferMode::On)
        .await
        .expect("set sniffer on");
    handle
        .bus()
        .set_find_process_mode("off")
        .await
        .expect("set find-process-mode off");

    let persisted = ConfigManager::open(data.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    assert_eq!(persisted.sniffer_mode, Some(SnifferMode::On));
    assert!(persisted.dns.sniffer_enabled);
    assert_eq!(persisted.find_process_mode, "off");

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn verge_family_imports_tcp_concurrent_and_preserves_delay_defaults() {
    use verve_config::{DEFAULT_DELAY_TEST_TIMEOUT_MS, DEFAULT_DELAY_TEST_URL};

    // 1. CVR: explicit `tcp-concurrent: false` + custom delay URL/timeout are imported & applied.
    let cvr_custom = tempfile::tempdir().unwrap();
    std::fs::write(
        cvr_custom.path().join("verge.yaml"),
        "default_latency_test: https://probe.example.test/204\ndefault_latency_timeout: 3200\n",
    )
    .unwrap();
    std::fs::write(
        cvr_custom.path().join("config.yaml"),
        "tcp-concurrent: false\n",
    )
    .unwrap();
    std::fs::write(cvr_custom.path().join("profiles.yaml"), "items: []\n").unwrap();

    let data = tempfile::tempdir().unwrap();
    let mut handle = spawn(data.path(), false);
    assert!(
        handle.snapshot().settings.syncable.tcp_concurrent,
        "Verve defaults tcp_concurrent to true"
    );

    let plan = handle
        .bus()
        .plan_client_import(
            ImportClient::ClashVergeRev,
            Some(cvr_custom.path().to_path_buf()),
        )
        .await
        .expect("plan CVR custom tcp-concurrent & delay");
    let kernel = plan
        .preferences
        .as_ref()
        .and_then(|prefs| prefs.kernel.as_ref())
        .expect("kernel plan");
    assert_eq!(kernel.tcp_concurrent, Some(false));
    assert_eq!(
        kernel.default_delay_test_url,
        "https://probe.example.test/204"
    );
    assert_eq!(kernel.default_delay_test_timeout_ms, 3200);

    handle
        .bus()
        .apply_client_import(plan, BTreeSet::from([ClientImportPart::Preferences]))
        .await
        .expect("apply CVR custom preferences");
    let applied = handle.snapshot().settings.syncable.clone();
    assert!(!applied.tcp_concurrent);
    assert_eq!(
        applied.default_delay_test_url,
        "https://probe.example.test/204"
    );
    assert_eq!(applied.default_delay_test_timeout_ms, 3200);
    handle.shutdown().await.unwrap();

    // 2. CVR with omitted `tcp-concurrent` and untouched source delay defaults (`gstatic` + `5000ms`):
    //    preserves Verve's defaults (`tcp_concurrent = true`, `http://cp.cloudflare.com/generate_204`,
    //    `10000 ms`) and does not emit a spurious kernel plan when no other kernel settings exist.
    let cvr_defaults = tempfile::tempdir().unwrap();
    std::fs::write(
        cvr_defaults.path().join("verge.yaml"),
        "default_latency_test: https://www.gstatic.com/generate_204\ndefault_latency_timeout: 5000\n",
    )
    .unwrap();
    std::fs::write(
        cvr_defaults.path().join("config.yaml"),
        "allow-lan: false\n",
    )
    .unwrap();
    std::fs::write(cvr_defaults.path().join("profiles.yaml"), "items: []\n").unwrap();

    let fresh_data = tempfile::tempdir().unwrap();
    let mut fresh = spawn(fresh_data.path(), false);
    let default_plan = fresh
        .bus()
        .plan_client_import(
            ImportClient::ClashVergeRev,
            Some(cvr_defaults.path().to_path_buf()),
        )
        .await
        .expect("plan CVR defaults");
    assert!(
        default_plan
            .preferences
            .as_ref()
            .and_then(|prefs| prefs.kernel.as_ref())
            .is_none(),
        "untouched source delay defaults alone must not create a kernel plan"
    );

    // 3. Original Clash Verge with `tcp-concurrent: false` and source-default delay URL:
    let verge_src = tempfile::tempdir().unwrap();
    std::fs::write(
        verge_src.path().join("verge.yaml"),
        "default_latency_test: https://cp.cloudflare.com/generate_204\n",
    )
    .unwrap();
    std::fs::write(
        verge_src.path().join("config.yaml"),
        "tcp-concurrent: false\n",
    )
    .unwrap();
    std::fs::write(verge_src.path().join("profiles.yaml"), "items: []\n").unwrap();

    let verge_plan = fresh
        .bus()
        .plan_client_import(
            ImportClient::ClashVerge,
            Some(verge_src.path().to_path_buf()),
        )
        .await
        .expect("plan Clash Verge");
    let verge_kernel = verge_plan
        .preferences
        .as_ref()
        .and_then(|prefs| prefs.kernel.as_ref())
        .expect("Clash Verge kernel plan");
    assert_eq!(verge_kernel.tcp_concurrent, Some(false));
    assert_eq!(verge_kernel.default_delay_test_url, DEFAULT_DELAY_TEST_URL);
    assert_eq!(
        verge_kernel.default_delay_test_timeout_ms,
        DEFAULT_DELAY_TEST_TIMEOUT_MS
    );

    // 4. Clash Nyanpasu v2 manageable `tcp-concurrent` + built-in `5000ms` timeout preserved:
    let nyan_src = tempfile::tempdir().unwrap();
    std::fs::write(
        nyan_src.path().join("application.yaml"),
        "default_latency_test: http://www.gstatic.com/generate_204\ndefault_latency_timeout_ms: 5000\n",
    )
    .unwrap();
    std::fs::write(
        nyan_src.path().join("clash-config.yaml"),
        "overrides:\n  tcp-concurrent:\n    type: nyanpasu\n    value: false\n",
    )
    .unwrap();
    std::fs::write(nyan_src.path().join("profiles.yaml"), "items: []\n").unwrap();

    let nyan_plan = fresh
        .bus()
        .plan_client_import(
            ImportClient::ClashNyanpasu,
            Some(nyan_src.path().to_path_buf()),
        )
        .await
        .expect("plan Nyanpasu v2");
    let nyan_kernel = nyan_plan
        .preferences
        .as_ref()
        .and_then(|prefs| prefs.kernel.as_ref())
        .expect("Nyanpasu kernel plan");
    assert_eq!(nyan_kernel.tcp_concurrent, Some(false));
    assert_eq!(nyan_kernel.default_delay_test_url, DEFAULT_DELAY_TEST_URL);
    assert_eq!(
        nyan_kernel.default_delay_test_timeout_ms,
        DEFAULT_DELAY_TEST_TIMEOUT_MS
    );

    fresh.shutdown().await.unwrap();
}

#[tokio::test]
async fn nyanpasu_snapshot_preserves_order_prefix_and_collisions_without_live_dependencies() {
    let src = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    write_nyanpasu_v2_fixture(src.path(), free_port());
    let index = r#"current: combined
items:
  - uid: combined
    name: Combined
    type: config
    config:
      type: composition
      base: base
      extend_proxies_from: [more, {profile: more, prefix: "US "}]
  - uid: base
    type: config
    config: {type: file, source: {type: local, file: base.yaml}}
  - uid: more
    type: config
    config: {type: file, source: {type: local, file: more.yaml}}
  - uid: drop
    type: config
    config: {type: composition, base: base, extend_proxies_from: [more], duplicate_names: drop}
  - uid: nested
    type: config
    config: {type: composition, base: combined, extend_proxies_from: [more]}
  - uid: missing
    type: config
    config: {type: composition, base: base, extend_proxies_from: [absent]}
"#;
    std::fs::write(src.path().join("profiles.yaml"), index).unwrap();
    std::fs::write(src.path().join("profiles/base.yaml"),"proxies: [{name: A, type: direct}, {name: B, type: direct}]\nproxy-groups: [{name: Route, type: select, proxies: [A]}]\nrules: ['MATCH,Route']").unwrap();
    std::fs::write(src.path().join("profiles/more.yaml"),"proxies: [{name: A, type: reject}, {name: B, type: direct}, {name: Route, type: direct}, {name: C, type: direct}]\nrules: ['MATCH,REJECT']").unwrap();
    let before = snapshot_of_cvr_dir(src.path());
    let mut handle = spawn(data.path(), false);
    let bus = handle.bus().clone();
    let plan = bus
        .plan_client_import(ImportClient::ClashNyanpasu, Some(src.path().to_owned()))
        .await
        .unwrap();
    let i = plan
        .profiles
        .iter()
        .position(|p| p.source_id == "combined")
        .unwrap();
    assert!(plan.profiles[i].current);
    assert_eq!(plan.profiles[i].source, ProfileSource::Local);
    let names = |p: &verve_core::ClientProfilePlan| {
        let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(p.yaml.as_ref().unwrap()).unwrap();
        assert_eq!(yaml["rules"][0], "MATCH,Route");
        yaml["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|n| n["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&plan.profiles[i]),
        [
            "A", "B", "A 2", "Route 2", "C", "US A", "US B", "US Route", "US C"
        ]
    );
    assert_eq!(
        names(
            plan.profiles
                .iter()
                .find(|p| p.source_id == "drop")
                .unwrap()
        ),
        ["A", "B", "C"]
    );
    for reason in ["nested composition", "missing source"] {
        assert!(plan.notes.iter().any(
            |n| matches!(n,ClientImportNote::PartialMapping{detail} if detail.contains(reason))
        ));
    }
    let report = bus
        .apply_client_import(
            plan.select_profiles(&BTreeSet::from([i])),
            BTreeSet::from([ClientImportPart::Profiles]),
        )
        .await
        .unwrap();
    assert_eq!(report.imported_profiles, ["Combined"]);
    assert!(report.failed.is_empty());
    let again = bus
        .plan_client_import(ImportClient::ClashNyanpasu, Some(src.path().to_owned()))
        .await
        .unwrap();
    assert!(!again.profiles.iter().any(|p| p.source_id == "combined"));
    assert_eq!(before, snapshot_of_cvr_dir(src.path()));
    handle.shutdown().await.unwrap();
}
