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
    let _taken = TcpListener::bind(("0.0.0.0", port)).unwrap();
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
