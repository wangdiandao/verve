//! Headless unit + integration tests for Clash Party / Mihomo Party, Sparkle, and Clash for
//! Windows (CFW) migration parsers and end-to-end coordinator apply.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::TcpListener;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use verve_compiler::{CompilerPipeline, QuickJsScriptEngine, SandboxLimits, ScriptEngine};
use verve_config::{ConfigManager, ProfileSource, SyncableConfig};
use verve_core::{
    AppCoordinator, ClientImportNote, ClientImportPart, CoordinatorConfig, CoordinatorHandle,
    CoreError, FetchOptions, FetchedSubscription, ImportClient, OverrideTarget,
    SubscriptionFetcher, read_client_import_plan,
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

fn spawn(data_dir: &Path, session: &str) -> CoordinatorHandle<StoppedKernel> {
    let fake_bin = data_dir.join("fake-mihomo");
    std::fs::write(&fake_bin, b"stub").unwrap();
    AppCoordinator::spawn(
        ConfigManager::open(data_dir).unwrap(),
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(StoppedKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session(session),
            kernel_binary_path: Some(fake_bin),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            subscription_fetcher: Some(Arc::new(StaticFetcher)),
            precheck_mixed_port: false,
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

fn snapshot_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn visit(dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                visit(&path, out);
            } else if entry.file_type().unwrap().is_file() {
                out.insert(path.display().to_string(), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, &mut out);
    out
}

const SAMPLE_PROFILE_YAML: &str = "\
proxies:
  - { name: hk, type: ss, server: 1.2.3.4, port: 443, cipher: aes-128-gcm, password: x }
proxy-groups:
  - { name: Proxy, type: select, proxies: [hk] }
rules:
  - MATCH,Proxy
";

const AGE_ENCRYPTED_TEXT: &str = "\
-----BEGIN AGE ENCRYPTED FILE-----
YWdlLWVuY3J5cHRpb24ub3JnL3YxCi0+IFgyNTUxOSB4eHh4eA==
-----END AGE ENCRYPTED FILE-----
";

// ===========================================================================================
// Clash Party / Mihomo Party tests

fn write_clash_party_fixture(dir: &Path, mixed_port: u16) {
    let profiles_dir = dir.join("profiles");
    let override_dir = dir.join("override");
    let rules_dir = dir.join("rules");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::create_dir_all(&override_dir).unwrap();
    std::fs::create_dir_all(&rules_dir).unwrap();

    std::fs::write(
        dir.join("profile.yaml"),
        r#"current: 19400001
items:
  - id: 19400001
    name: Party Sub A
    type: remote
    url: https://party.example.com/sub-a
    interval: 720
    updated: 1733300000123
    home: https://fallback.example.com
    customHome: https://custom.example.com
    userAgent: clash-party/1.5
    useProxy: true
    updateTimeout: 45
    extra: { upload: 100, download: 200, total: 5000, expire: 1800000000 }
    override: [gYaml1, pYaml1, pYaml2, pJs1]
  - id: cron_sub
    name: Cron Sub
    type: remote
    url: https://party.example.com/sub-cron
    interval: "0 */6 * * *"
  - id: local_ok
    name: Local Party
    type: local
  - id: substore_p
    name: SubStore Profile
    type: remote
    url: /download/collection/my-nodes
    substore: true
  - id: encrypted_p
    name: Secret Profile
    type: local
    ageSecretKey: AGE-SECRET-KEY-1EXAMPLE
  - id: missing_local
    name: Missing Local
    type: local
"#,
    )
    .unwrap();

    std::fs::write(profiles_dir.join("19400001.yaml"), SAMPLE_PROFILE_YAML).unwrap();
    std::fs::write(
        profiles_dir.join("local_ok.yaml"),
        "proxies: []\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();
    std::fs::write(
        profiles_dir.join("substore_p.yaml"),
        "proxies:\n  - { name: ss1, type: direct }\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();
    std::fs::write(profiles_dir.join("encrypted_p.yaml"), AGE_ENCRYPTED_TEXT).unwrap();

    std::fs::write(
        dir.join("override.yaml"),
        r#"items:
  - id: gYaml1
    name: Global Rules 1
    type: local
    ext: yaml
    global: true
  - id: gYaml2
    name: Global Rules 2
    type: local
    ext: yaml
    global: true
  - id: gJs1
    name: Global JS 1
    type: local
    ext: js
    global: true
  - id: gJs2
    name: Global JS 2
    type: local
    ext: js
    global: true
  - id: gEnc
    name: Encrypted Override
    type: local
    ext: yaml
    global: true
  - id: pYaml1
    name: Profile YAML 1
    type: local
    ext: yaml
    global: false
  - id: pYaml2
    name: Profile YAML 2
    type: local
    ext: yaml
    global: false
  - id: pJs1
    name: Profile JS 1
    type: local
    ext: js
    global: false
"#,
    )
    .unwrap();

    std::fs::write(
        override_dir.join("gYaml1.yaml"),
        "+rules:\n  - DOMAIN,first-global.example,DIRECT\n\"!profile\":\n  store-selected: true\nsniffer!:\n  enable: false\n",
    )
    .unwrap();
    std::fs::write(
        override_dir.join("gYaml2.yaml"),
        "+rules:\n  - DOMAIN,second-global.example,PROXY\nrules+:\n  - MATCH,DIRECT\n",
    )
    .unwrap();
    std::fs::write(
        override_dir.join("gJs1.js"),
        "const TAG = 'js1';\nfunction main(config) { config.js1 = TAG; return config; }\n",
    )
    .unwrap();
    std::fs::write(
        override_dir.join("gJs2.js"),
        "const TAG = 'js2';\nfunction main(config) { config.js2 = config.js1 + '+' + TAG; return config; }\n",
    )
    .unwrap();
    std::fs::write(override_dir.join("gEnc.yaml"), AGE_ENCRYPTED_TEXT).unwrap();
    std::fs::write(
        override_dir.join("pYaml1.yaml"),
        "+proxies:\n  - { name: p1, type: direct }\n+proxy-groups:\n  - { name: G1, type: select, proxies: [p1] }\n+fake-ip-filter:\n  - '*.lan'\n",
    )
    .unwrap();
    std::fs::write(
        override_dir.join("pYaml2.yaml"),
        "proxies+:\n  - { name: p2, type: direct }\nproxy-groups+:\n  - { name: G2, type: select, proxies: [p2] }\n",
    )
    .unwrap();
    std::fs::write(
        override_dir.join("pJs1.js"),
        "function main(config) { config['log-level'] = 'debug'; return config; }\n",
    )
    .unwrap();

    // Clash Party per-profile rules patch with leading `<index>,` offsets.
    std::fs::write(
        rules_dir.join("19400001.yaml"),
        "prepend:\n  - 0,DOMAIN,rule-pre.example,DIRECT\n  - 3,DOMAIN,rule-offset.example,PROXY\nappend:\n  - DOMAIN,rule-app.example,DIRECT\ndelete:\n  - MATCH,Proxy\n",
    )
    .unwrap();

    std::fs::write(
        dir.join("mihomo.yaml"),
        format!(
            "mixed-port: {mixed_port}\nallow-lan: true\nipv6: true\nlog-level: warning\nunified-delay: true\ntun:\n  enable: true\n  stack: mips\n  mtu: 9000\n  auto-route: true\n  strict-route: false\n  dns-hijack:\n    - any:53\n  route-exclude-address:\n    - 10.0.0.0/8\ndns:\n  enable: true\n  enhanced-mode: fake-ip\n  nameserver:\n    - https://doh.pub/dns-query\n  nameserver-policy:\n    'geosite:cn': 223.5.5.5\nhosts:\n  nas.lan: 192.168.1.10\n"
        ),
    )
    .unwrap();

    std::fs::write(
        dir.join("config.yaml"),
        r#"appTheme: dark
language: zh-CN
useNameserverPolicy: false
autoCloseConnection: true
delayTestUrl: https://cp.cloudflare.com/generate_204
delayTestTimeout: 2500
showWindowShortcut: CommandOrControl+Shift+P
triggerSysProxyShortcut: Alt+S
triggerTunShortcut: Ctrl+Alt+T
ruleModeShortcut: Alt+R
sysProxy:
  enable: true
  bypass:
    - localhost
    - 127.*
    - 10.*
webdavUrl: https://dav.example.com/party
"#,
    )
    .unwrap();
}

#[tokio::test]
async fn clash_party_plan_and_apply_covers_overrides_rules_age_and_settings() {
    let src = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = busy.local_addr().unwrap().port();
    write_clash_party_fixture(src.path(), busy_port);
    let before = snapshot_tree(src.path());

    let mut handle = spawn(data.path(), "party-plan-apply-test");
    let bus = handle.bus().clone();
    let plan = bus
        .plan_client_import(ImportClient::ClashParty, Some(src.path().to_path_buf()))
        .await
        .expect("plan Clash Party");

    assert_eq!(plan.client, ImportClient::ClashParty);
    assert_eq!(before, snapshot_tree(src.path()), "source dir untouched");
    assert_eq!(plan.available_parts(), ClientImportPart::ALL.to_vec());

    // Profiles: numeric ID coerced, encrypted skipped, missing local skipped, substore -> local
    let names: Vec<&str> = plan.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        ["Party Sub A", "Cron Sub", "Local Party", "SubStore Profile"]
    );

    let sub_a = &plan.profiles[0];
    assert_eq!(sub_a.source_id, "19400001");
    assert!(sub_a.current);
    assert_eq!(
        sub_a.source,
        ProfileSource::Remote {
            url: "https://party.example.com/sub-a".into(),
            update_interval_mins: Some(720),
            use_proxy: true,
            user_agent: Some("clash-party/1.5".into()),
            timeout_secs: Some(45),
            accept_invalid_certs: false,
        }
    );
    assert_eq!(
        sub_a.web_page_url.as_deref(),
        Some("https://custom.example.com"),
        "customHome preferred over home"
    );
    assert_eq!(
        sub_a.updated_at_unix_secs,
        Some(1_733_300_000),
        "Unix ms converted to Unix secs"
    );
    assert_eq!(
        sub_a.usage,
        Some((100, 200, Some(5000), Some(1_800_000_000)))
    );

    // Per-profile Merge YAML combined pYaml1 + pYaml2 + rules/19400001.yaml (and NOT gYaml1!)
    let merge_a = sub_a.merge_yaml.as_deref().expect("merge_yaml");
    assert!(merge_a.contains("prepend-proxies:"), "{merge_a}");
    assert!(merge_a.contains("append-proxies:"), "{merge_a}");
    assert!(merge_a.contains("prepend-proxy-groups:"), "{merge_a}");
    assert!(merge_a.contains("append-proxy-groups:"), "{merge_a}");
    assert!(merge_a.contains("prepend-rules:"), "{merge_a}");
    assert!(
        merge_a.contains("DOMAIN,rule-pre.example,DIRECT"),
        "{merge_a}"
    );
    assert!(
        merge_a.contains("DOMAIN,rule-offset.example,PROXY"),
        "{merge_a}"
    );
    assert!(
        !merge_a.contains("0,DOMAIN") && !merge_a.contains("3,DOMAIN"),
        "leading `<index>,` prefix stripped:\n{merge_a}"
    );
    assert!(merge_a.contains("append-rules:"), "{merge_a}");
    assert!(merge_a.contains("delete-rules:"), "{merge_a}");
    assert!(
        !merge_a.contains("first-global.example"),
        "global override ID in item.override[] is deduplicated"
    );
    assert!(sub_a.script.as_deref().unwrap().contains("log-level"));

    // Cron Sub: remote missing body -> needs refresh, interval unset
    let cron_sub = &plan.profiles[1];
    assert!(cron_sub.yaml.is_none());
    assert_eq!(
        cron_sub.source,
        ProfileSource::Remote {
            url: "https://party.example.com/sub-cron".into(),
            update_interval_mins: None,
            use_proxy: false,
            user_agent: None,
            timeout_secs: None,
            accept_invalid_certs: false,
        }
    );

    // SubStore profile imported as Local
    assert_eq!(plan.profiles[3].source, ProfileSource::Local);

    // Global Merge YAML combined gYaml1 + gYaml2 (`!profile` stripped, `+rules`/`rules+` translated)
    let global_merge = plan.global_merge.as_deref().expect("global_merge");
    assert!(global_merge.contains("prepend-rules:"), "{global_merge}");
    assert!(global_merge.contains("append-rules:"), "{global_merge}");
    let pos_second = global_merge.find("second-global.example").unwrap();
    let pos_first = global_merge.find("first-global.example").unwrap();
    assert!(
        pos_second < pos_first,
        "later prepend stacks before earlier prepend:\n{global_merge}"
    );
    assert!(
        global_merge.contains("store-selected: true"),
        "{global_merge}"
    );
    assert!(global_merge.contains("sniffer:"), "{global_merge}");
    assert!(
        !global_merge.contains("!profile") && !global_merge.contains("sniffer!"),
        "{global_merge}"
    );

    // Global JS chained gJs1 + gJs2 cleanly AND runs inside Verve's QuickJS sandbox!
    let global_js = plan.global_script.as_deref().expect("global_script");
    let eval = QuickJsScriptEngine
        .eval_override(
            global_js,
            serde_json::json!({ "proxies": [] }),
            "Party Sub A",
            SandboxLimits::default(),
        )
        .expect("chained global JS must execute cleanly in QuickJS");
    assert_eq!(eval.config["js1"], "js1");
    assert_eq!(eval.config["js2"], "js1+js2");

    // DNS: controlDns defaults to false in Clash Party, useNameserverPolicy: false strips policy
    let dns = plan.dns.as_ref().expect("dns");
    assert!(!dns.enabled, "Clash Party controlDns defaults to false");
    assert_eq!(dns.mode, "yaml");
    assert!(dns.raw_yaml.contains("nas.lan"));
    assert!(
        !dns.raw_yaml.contains("nameserver-policy"),
        "useNameserverPolicy: false strips nameserver-policy"
    );

    // Network: busy port kept, tun stack `mips` kept at Verve default
    let network = plan.network.as_ref().expect("network");
    let current = handle.snapshot().settings.syncable.clone();
    assert_eq!(network.mixed_port, current.mixed_port);
    assert!(network.allow_lan && network.ipv6);
    assert_eq!(network.system_proxy_bypass, ["localhost", "127.*", "10.*"]);
    assert_eq!(network.tun.stack, current.tun.stack);
    assert_eq!(network.tun.mtu, 9000);
    assert_eq!(network.tun.route_exclude_address, ["10.0.0.0/8"]);

    // Preferences
    let prefs = plan.preferences.as_ref().expect("prefs");
    assert_eq!(prefs.theme_mode.as_deref(), Some("dark"));
    assert_eq!(prefs.locale.as_deref(), Some("zh-CN"));
    let hotkeys = prefs.hotkeys.as_ref().expect("hotkeys");
    assert_eq!(hotkeys.toggle_window.as_deref(), Some("Ctrl+Shift+P"));
    assert_eq!(hotkeys.toggle_system_proxy.as_deref(), Some("Alt+S"));
    assert_eq!(hotkeys.toggle_tun.as_deref(), Some("Ctrl+Alt+T"));
    let kernel = prefs.kernel.as_ref().expect("kernel");
    assert_eq!(kernel.log_level, "warning");
    assert!(kernel.unified_delay && kernel.auto_close_connections);
    assert_eq!(
        kernel.default_delay_test_url,
        verve_config::DEFAULT_DELAY_TEST_URL,
        "known source default https://cp.cloudflare.com/generate_204 preserves Verve default"
    );
    assert_eq!(kernel.default_delay_test_timeout_ms, 2500);

    // Notes verification
    for expected in [
        ClientImportNote::PortKept {
            port: busy_port,
            kept: current.mixed_port,
        },
        ClientImportNote::SwitchesSkipped,
        ClientImportNote::RemoteProfileNeedsRefresh {
            name: "Cron Sub".into(),
        },
        ClientImportNote::LocalProfileSkipped {
            name: "Missing Local".into(),
        },
        ClientImportNote::SequencesConverted {
            name: "Party Sub A".into(),
        },
        ClientImportNote::OverridesCombined {
            target: "Global".into(),
            count: 2,
        },
        ClientImportNote::OverridesCombined {
            target: "Party Sub A".into(),
            count: 3,
        },
        ClientImportNote::UnmappedHotkey("ruleModeShortcut,Alt+R".into()),
        ClientImportNote::SettingsIgnored(vec!["webdavUrl".into()]),
    ] {
        assert!(
            plan.notes.contains(&expected),
            "missing {expected:?} in {:?}",
            plan.notes
        );
    }
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("AGE-encrypted") && detail.contains("Secret Profile")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("AGE-encrypted") && detail.contains("Encrypted Override")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("`!` replacement")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("numeric `<index>,`")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("cron")
    )));

    drop(busy);

    // Apply all parts through the coordinator and verify backup + persisted state.
    let parts: BTreeSet<_> = ClientImportPart::ALL.into_iter().collect();
    let report = bus.apply_client_import(plan, parts).await.expect("apply");
    assert_eq!(report.client, ImportClient::ClashParty);
    assert_eq!(report.failed, Vec::new());
    assert_eq!(report.applied, ClientImportPart::ALL.to_vec());
    assert!(
        report
            .backup_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("import-clash-party-"))
    );

    let settings = handle.snapshot().settings.syncable.clone();
    assert_eq!(settings.profiles.len(), 4);
    assert!(settings.global_merge_enabled && settings.global_script_enabled);
    assert!(!settings.tun_enabled && !settings.system_proxy_enabled);
    assert_eq!(settings.locale, "zh-CN");
    assert_eq!(settings.theme_mode, "dark");

    let saved_global_merge = bus
        .read_override_content(OverrideTarget::GlobalMerge)
        .await
        .unwrap();
    assert!(saved_global_merge.contains("second-global.example"));

    // Re-planning skips all already-imported profiles.
    let again = bus
        .plan_client_import(ImportClient::ClashParty, Some(src.path().to_path_buf()))
        .await
        .expect("replan");
    assert!(again.profiles.is_empty(), "{:?}", again.profiles);

    handle.shutdown().await.unwrap();
}

// ===========================================================================================
// Sparkle tests

#[tokio::test]
async fn sparkle_portable_dir_defaults_control_dns_true_and_warns_js_helpers() {
    let root = tempfile::tempdir().unwrap();
    let portable_data = root.path().join("data");
    std::fs::create_dir_all(portable_data.join("profiles")).unwrap();
    std::fs::create_dir_all(portable_data.join("override")).unwrap();

    std::fs::write(
        portable_data.join("profile.yaml"),
        r#"current: sp1
items:
  - id: sp1
    name: Sparkle Sub
    type: remote
    url: https://sparkle.example.com/sub
    ua: sparkle-client/1.0
    interval: 60
    updated: 1733400000000
    override: [spJs]
  - id: spEnc
    name: Sparkle Encrypted
    type: local
    ageIdentity: AGE-SECRET-KEY-1SPARKLE
"#,
    )
    .unwrap();
    std::fs::write(
        portable_data.join("profiles").join("sp1.yaml"),
        SAMPLE_PROFILE_YAML,
    )
    .unwrap();
    std::fs::write(
        portable_data.join("profiles").join("spEnc.yaml"),
        AGE_ENCRYPTED_TEXT,
    )
    .unwrap();

    std::fs::write(
        portable_data.join("override.yaml"),
        r#"items:
  - id: spJs
    name: Sparkle Helper Script
    type: local
    ext: js
    global: false
"#,
    )
    .unwrap();
    std::fs::write(
        portable_data.join("override").join("spJs.js"),
        "async function main(config) { const raw = await fetch('https://example.com'); const obj = yaml.parse(raw); return config; }\n",
    )
    .unwrap();

    let port = free_port();
    std::fs::write(
        portable_data.join("mihomo.yaml"),
        format!(
            "mixed-port: {port}\nallow-lan: false\nipv6: true\nlog-level: info\ndns:\n  enable: true\n  nameserver:\n    - 223.5.5.5\n"
        ),
    )
    .unwrap();
    std::fs::write(
        portable_data.join("config.yaml"),
        r#"appTheme: light
sysProxy:
  enable: false
  guard: true
  bypass:
    - localhost
    - "*.local"
hosts:
  - domain: sparkle.lan
    value: 192.168.1.99
"#,
    )
    .unwrap();

    let data = tempfile::tempdir().unwrap();
    let mut handle = spawn(data.path(), "sparkle-import-test");
    let bus = handle.bus().clone();

    // Pass portable root (not `data/`) to verify `resolve_data_dir` descends into `data/`.
    let plan = bus
        .plan_client_import(ImportClient::Sparkle, Some(root.path().to_path_buf()))
        .await
        .expect("plan Sparkle");

    assert_eq!(plan.client, ImportClient::Sparkle);
    assert_eq!(plan.source_dir, portable_data);
    assert_eq!(plan.profiles.len(), 1);
    assert_eq!(plan.profiles[0].name, "Sparkle Sub");
    assert_eq!(
        plan.profiles[0].source,
        ProfileSource::Remote {
            url: "https://sparkle.example.com/sub".into(),
            update_interval_mins: Some(60),
            use_proxy: false,
            user_agent: Some("sparkle-client/1.0".into()),
            timeout_secs: None,
            accept_invalid_certs: false,
        }
    );

    let dns = plan.dns.as_ref().expect("dns");
    assert!(dns.enabled, "Sparkle defaults controlDns to true");
    assert!(
        dns.raw_yaml.contains("sparkle.lan"),
        "Sparkle config.yaml hosts converted:\n{}",
        dns.raw_yaml
    );

    let network = plan.network.as_ref().expect("network");
    assert_eq!(network.mixed_port, port);
    assert!(network.sysproxy_guard_enabled);
    assert_eq!(network.system_proxy_bypass, ["localhost", "*.local"]);

    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail }
            if detail.contains("Sparkle JS override") && detail.contains("fetch") && detail.contains("yaml")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("Sparkle Encrypted") && detail.contains("AGE-encrypted")
    )));

    let report = bus
        .apply_client_import(plan, ClientImportPart::ALL.into_iter().collect())
        .await
        .expect("apply Sparkle");
    assert_eq!(report.client, ImportClient::Sparkle);
    assert!(report.failed.is_empty());
    assert!(
        report
            .backup_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("import-sparkle-"))
    );
    assert!(handle.snapshot().settings.syncable.dns.enabled);

    handle.shutdown().await.unwrap();
}

// ===========================================================================================
// Clash for Windows (CFW) tests

fn write_cfw_fixture(dir: &Path, port: u16) {
    let profiles_dir = dir.join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();

    std::fs::write(
        dir.join("config.yml"),
        format!("port: {port}\nallow-lan: true\nipv6: true\nlog-level: debug\n"),
    )
    .unwrap();

    std::fs::write(
        profiles_dir.join("list.yml"),
        r#"index: 0
files:
  - time: 1700000000000.yml
    name: CFW Airport A
    url: https://cfw.example.com/sub-a
    interval: 24
    cron: "0 0 * * *"
    headers: "User-Agent: CFW-Custom-UA\nX-Extra-Token: secret"
    homeWeb: https://panel.cfw.example.com
    subInfo: { upload: 50, download: 75, total: 2000, expire: 1850000000 }
    selected:
      - { name: Proxy, now: hk }
    mode: rule
  - time: 1700000001000.yml
    name: CFW Local B
    url: ""
  - time: 1700000002000.yml
    name: CFW Missing Remote
    url: https://cfw.example.org/missing
"#,
    )
    .unwrap();

    std::fs::write(profiles_dir.join("1700000000000.yml"), SAMPLE_PROFILE_YAML).unwrap();
    std::fs::write(
        profiles_dir.join("1700000000000.yml.base.yml"),
        SAMPLE_PROFILE_YAML,
    )
    .unwrap();
    std::fs::write(
        profiles_dir.join("1700000000000.yml.change.yml"),
        "mode: rule\n",
    )
    .unwrap();
    std::fs::write(
        profiles_dir.join("1700000001000.yml"),
        "proxies: []\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();

    std::fs::write(
        dir.join("extra-parser.yaml"),
        "append-rules:\n  - DOMAIN,from-file-parser.example,DIRECT\n",
    )
    .unwrap();

    std::fs::write(
        dir.join("cfw-settings.yaml"),
        r#"theme: 1
language: 0
latencyUrl: https://cp.cloudflare.com/generate_204
latencyTimeout: "2500"
updateProfileThroughClashProxy: true
shortcutShowHideDashboard: CommandOrControl+Shift+C
shortcutSystemProxy: Alt+Shift+P
shortcutTun: Ctrl+Alt+U
shortcutMixin: Alt+M
bypassText: |
  bypass:
    - localhost
    - 127.*
    - "*.internal"
mixinType: 0
mixinText: |
  mixin:
    unified-delay: true
    dns:
      enable: true
      enhanced-mode: fake-ip
      nameserver:
        - https://dns.alidns.com/dns-query
    profile:
      store-selected: true
mixinCode: |
  // default untouched template should not spuriously warn when mixinType: 0
  module.exports.parse = ({ content, name, url }, { yaml, axios, notify }) => {
    return content
  }
profileParsersText: |
  parsers:
    - url: https://cfw.example.com/sub-a
      yaml:
        prepend-rules:
          - DOMAIN,url-match.example,DIRECT
        mix-proxy-providers:
          p1:
            type: http
            url: https://provider.example/p1.yaml
        mix-rule-providers:
          r1:
            type: http
            behavior: domain
            url: https://provider.example/r1.yaml
        mix-object:
          tcp-concurrent: true
        commands:
          - proxy-groups.0.proxies+[]proxyNames|HK
        key-orders:
          - proxies
          - rules
    - reg: "^https://cfw\\.example\\.com/.*"
      yaml:
        prepend-rules:
          - DOMAIN,reg-match.example,PROXY
      file: extra-parser.yaml
    - url: https://cfw.example.com/sub-a
      code: |
        module.exports.parse = (raw, { yaml }) => raw;
    - reg: "^https://cfw\\.example\\.org/.*"
      file: custom.js
    - url: https://cfw.example.org/missing
      remote:
        url: https://cdn.example.com/parser.js
"#,
    )
    .unwrap();
}

#[tokio::test]
async fn cfw_plan_and_apply_handles_yaml_mixin_parsers_diff3_and_leveldb_tun_note() {
    let src = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let port = free_port();
    write_cfw_fixture(src.path(), port);
    let before = snapshot_tree(src.path());

    let mut handle = spawn(data.path(), "cfw-plan-apply-test");
    let bus = handle.bus().clone();
    let plan = bus
        .plan_client_import(
            ImportClient::ClashForWindows,
            Some(src.path().to_path_buf()),
        )
        .await
        .expect("plan CFW");

    assert_eq!(plan.client, ImportClient::ClashForWindows);
    assert_eq!(before, snapshot_tree(src.path()), "CFW files untouched");
    assert_eq!(plan.available_parts(), ClientImportPart::ALL.to_vec());

    // Profiles
    let names: Vec<&str> = plan.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        ["CFW Airport A", "CFW Local B", "CFW Missing Remote"]
    );

    let sub_a = &plan.profiles[0];
    assert!(sub_a.current);
    assert_eq!(
        sub_a.source,
        ProfileSource::Remote {
            url: "https://cfw.example.com/sub-a".into(),
            update_interval_mins: Some(1440), // 24 hours * 60
            use_proxy: true,
            user_agent: Some("CFW-Custom-UA".into()),
            timeout_secs: None,
            accept_invalid_certs: false,
        }
    );
    assert_eq!(
        sub_a.web_page_url.as_deref(),
        Some("https://panel.cfw.example.com")
    );
    assert_eq!(sub_a.usage, Some((50, 75, Some(2000), Some(1_850_000_000))));

    // Combined YAML parsers (url match + reg match + file extra-parser.yaml = 3 blocks)
    let merge_a = sub_a.merge_yaml.as_deref().expect("CFW parser merge_yaml");
    assert!(
        merge_a.contains("DOMAIN,url-match.example,DIRECT"),
        "{merge_a}"
    );
    assert!(
        merge_a.contains("DOMAIN,reg-match.example,PROXY"),
        "{merge_a}"
    );
    assert!(
        merge_a.contains("DOMAIN,from-file-parser.example,DIRECT"),
        "{merge_a}"
    );
    assert!(merge_a.contains("proxy-providers:"), "{merge_a}");
    assert!(merge_a.contains("rule-providers:"), "{merge_a}");
    assert!(merge_a.contains("tcp-concurrent: true"), "{merge_a}");

    // Global Mixin unwrapped (`mixin:` wrapper stripped)
    let global_merge = plan.global_merge.as_deref().expect("global_merge");
    assert!(
        global_merge.contains("store-selected: true"),
        "{global_merge}"
    );
    assert!(
        !global_merge.starts_with("mixin:"),
        "root `mixin:` wrapper must be stripped:\n{global_merge}"
    );

    // DNS extracted from `mixinText` fallback
    let dns = plan.dns.as_ref().expect("dns from mixinText");
    assert!(dns.enabled);
    assert!(dns.raw_yaml.contains("dns.alidns.com"));

    // Network
    let network = plan.network.as_ref().expect("network");
    assert_eq!(network.mixed_port, port);
    assert!(network.allow_lan && network.ipv6);
    assert_eq!(
        network.system_proxy_bypass,
        ["localhost", "127.*", "*.internal"]
    );

    // Preferences
    let prefs = plan.preferences.as_ref().expect("prefs");
    assert_eq!(prefs.theme_mode.as_deref(), Some("dark"));
    assert_eq!(prefs.locale.as_deref(), Some("zh-CN"));
    let hotkeys = prefs.hotkeys.as_ref().expect("hotkeys");
    assert_eq!(hotkeys.toggle_window.as_deref(), Some("Ctrl+Shift+C"));
    assert_eq!(hotkeys.toggle_system_proxy.as_deref(), Some("Alt+Shift+P"));
    assert_eq!(hotkeys.toggle_tun.as_deref(), Some("Ctrl+Alt+U"));
    let kernel = prefs.kernel.as_ref().expect("kernel");
    assert_eq!(kernel.log_level, "debug");
    assert!(kernel.unified_delay);
    assert_eq!(kernel.default_delay_test_timeout_ms, 2500);

    // Notes: diff3, LevelDB TUN, shallow vs deep merge, commands/key-orders, 3 JS parser rejections
    assert!(plan.notes.contains(&ClientImportNote::OverridesCombined {
        target: "CFW Airport A".into(),
        count: 3,
    }));
    assert!(plan.notes.contains(&ClientImportNote::UnmappedHotkey(
        "shortcutMixin,Alt+M".into()
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("diff3")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("LevelDB") && detail.contains("TUN")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("shallow top-level replacement")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("`commands`")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("`key-orders`")
    )));
    let incompatible_scripts: Vec<_> = plan
        .notes
        .iter()
        .filter(|n| matches!(n, ClientImportNote::IncompatibleScript { .. }))
        .collect();
    assert_eq!(
        incompatible_scripts.len(),
        3,
        "code, .js file, and remote parsers rejected (default mixinCode untouched): {incompatible_scripts:?}"
    );

    // Coordinator apply + verify backup & state
    let report = bus
        .apply_client_import(plan, ClientImportPart::ALL.into_iter().collect())
        .await
        .expect("apply CFW");
    assert_eq!(report.client, ImportClient::ClashForWindows);
    assert!(report.failed.is_empty());
    assert!(
        report
            .backup_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("import-clash-for-windows-"))
    );

    let settings = handle.snapshot().settings.syncable.clone();
    assert_eq!(settings.profiles.len(), 3);
    assert_eq!(settings.mixed_port, port);
    assert!(!settings.global_merge_enabled && !settings.global_script_enabled);
    let saved_global_merge = bus
        .read_override_content(OverrideTarget::GlobalMerge)
        .await
        .unwrap();
    assert!(saved_global_merge.contains("store-selected: true"));
    assert!(settings.dns.enabled);
    assert_eq!(settings.locale, "zh-CN");
    assert_eq!(settings.theme_mode, "dark");

    handle.shutdown().await.unwrap();
}

#[test]
fn cfw_js_mixin_custom_profile_path_and_yaml_tun_behave_correctly() {
    let root = tempfile::tempdir().unwrap();
    let custom_profiles = tempfile::tempdir().unwrap();

    std::fs::write(
        custom_profiles.path().join("list.yml"),
        "index: 0\nfiles:\n  - time: local.yml\n    name: Custom Dir Profile\n    url: \"\"\n",
    )
    .unwrap();
    std::fs::write(
        custom_profiles.path().join("local.yml"),
        "proxies: []\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();

    let port = free_port();
    std::fs::write(
        root.path().join("config.yaml"),
        format!("mixed-port: {port}\ntun:\n  enable: true\n  stack: system\n  mtu: 1500\n"),
    )
    .unwrap();
    std::fs::write(
        root.path().join("cfw-settings.yaml"),
        format!(
            "systemTheme: true\nlanguage: 1\nprofilePath: {:?}\nmixinType: 1\nmixinCode: |\n  module.exports.parse = ({{ content }}) => {{ content.mode = 'global'; return content; }};\n",
            custom_profiles.path().to_string_lossy()
        ),
    )
    .unwrap();

    let current = SyncableConfig::default();
    let plan = read_client_import_plan(
        ImportClient::ClashForWindows,
        root.path(),
        &current,
        &|_| true,
        &|_| None,
    )
    .expect("plan CFW with JS Mixin and custom profilePath");

    assert_eq!(plan.profiles.len(), 1);
    assert_eq!(plan.profiles[0].name, "Custom Dir Profile");
    assert!(plan.global_merge.is_none());
    assert!(plan.global_script.is_none());
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::IncompatibleScript { name, .. } if name.contains("Global Mixin")
    )));
    // TUN was present in config.yaml -> no LevelDB TUN note, and TUN stack applied.
    assert!(!plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("LevelDB")
    )));
    assert!(plan.notes.contains(&ClientImportNote::SwitchesSkipped));
    assert_eq!(plan.network.as_ref().unwrap().tun.stack, "system");
    assert_eq!(plan.network.as_ref().unwrap().tun.mtu, 1500);
    assert_eq!(
        plan.preferences.as_ref().unwrap().theme_mode.as_deref(),
        Some("system")
    );
    assert_eq!(
        plan.preferences.as_ref().unwrap().locale.as_deref(),
        Some("en-US")
    );
}

#[test]
fn cfw_resolves_sibling_cfw_settings_and_clash_win_config() {
    let parent = tempfile::tempdir().unwrap();
    let clash_dir = parent.path().join("clash");
    let clash_win = parent.path().join("clash_win");
    std::fs::create_dir_all(clash_dir.join("profiles")).unwrap();
    std::fs::create_dir_all(&clash_win).unwrap();

    std::fs::write(
        clash_dir.join("profiles").join("list.yml"),
        "index: 0\nfiles:\n  - time: 1700000000000.yml\n    name: Sibling Profile\n    url: \"\"\n",
    )
    .unwrap();
    std::fs::write(
        clash_dir.join("profiles").join("1700000000000.yml"),
        SAMPLE_PROFILE_YAML,
    )
    .unwrap();
    std::fs::write(
        parent.path().join("cfw-settings.yaml"),
        "theme: 0\nlanguage: 1\n",
    )
    .unwrap();
    let port = free_port();
    std::fs::write(
        clash_win.join("config.yml"),
        format!("mixed-port: {port}\nallow-lan: true\n"),
    )
    .unwrap();

    let current = SyncableConfig::default();
    let plan = read_client_import_plan(
        ImportClient::ClashForWindows,
        &clash_dir,
        &current,
        &|_| true,
        &|_| None,
    )
    .expect("plan CFW with sibling cfw-settings.yaml and clash_win/config.yml");

    assert_eq!(plan.profiles.len(), 1);
    assert_eq!(plan.network.as_ref().unwrap().mixed_port, port);
    assert!(plan.network.as_ref().unwrap().allow_lan);
    assert_eq!(
        plan.preferences.as_ref().unwrap().theme_mode.as_deref(),
        Some("light")
    );
    assert_eq!(
        plan.preferences.as_ref().unwrap().locale.as_deref(),
        Some("en-US")
    );
}

#[tokio::test]
async fn party_sparkle_and_cfw_import_tcp_concurrent_auto_close_and_normalize_delay() {
    use verve_config::{DEFAULT_DELAY_TEST_TIMEOUT_MS, DEFAULT_DELAY_TEST_URL, SnifferMode};

    // 1. Clash Party: `tcp-concurrent: false`, `autoCloseConnection: false`, `controlSniff: true`,
    //    source-default `delayTestUrl` (`gstatic`) + `delayTestTimeout: 5000` keep Verve defaults.
    let party_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        party_dir.path().join("mihomo.yaml"),
        "tcp-concurrent: false\nsniffer:\n  enable: false\n",
    )
    .unwrap();
    std::fs::write(
        party_dir.path().join("config.yaml"),
        "autoCloseConnection: false\ncontrolSniff: true\ndelayTestUrl: https://www.gstatic.com/generate_204\ndelayTestTimeout: 5000\n",
    )
    .unwrap();

    let data = tempfile::tempdir().unwrap();
    let mut handle = spawn(data.path(), "party-kernel-parity-test");
    let party_plan = handle
        .bus()
        .plan_client_import(
            ImportClient::ClashParty,
            Some(party_dir.path().to_path_buf()),
        )
        .await
        .expect("plan Clash Party");
    let party_kernel = party_plan
        .preferences
        .as_ref()
        .and_then(|p| p.kernel.as_ref())
        .expect("Clash Party kernel plan");
    assert_eq!(party_kernel.tcp_concurrent, Some(false));
    assert!(!party_kernel.auto_close_connections);
    assert_eq!(party_kernel.sniffer_mode, Some(SnifferMode::Off));
    assert_eq!(party_kernel.default_delay_test_url, DEFAULT_DELAY_TEST_URL);
    assert_eq!(
        party_kernel.default_delay_test_timeout_ms,
        DEFAULT_DELAY_TEST_TIMEOUT_MS
    );
    assert!(
        !party_plan.notes.iter().any(|note| matches!(
            note,
            ClientImportNote::SettingsIgnored(keys) if keys.iter().any(|k| k == "controlSniff")
        )),
        "controlSniff is mapped to sniffer_mode and must not be reported as ignored: {:?}",
        party_plan.notes
    );

    handle
        .bus()
        .apply_client_import(party_plan, BTreeSet::from([ClientImportPart::Preferences]))
        .await
        .expect("apply Clash Party preferences");
    let applied = handle.snapshot().settings.syncable.clone();
    assert!(!applied.tcp_concurrent);
    assert!(!applied.auto_close_connections);
    assert_eq!(applied.sniffer_mode, Some(SnifferMode::Off));
    assert_eq!(applied.default_delay_test_url, DEFAULT_DELAY_TEST_URL);
    assert_eq!(
        applied.default_delay_test_timeout_ms,
        DEFAULT_DELAY_TEST_TIMEOUT_MS
    );
    handle.shutdown().await.unwrap();

    // 2. Sparkle: `tcp-concurrent: true`, `autoCloseConnection: false`, and custom delay URL/timeout.
    let sparkle_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        sparkle_dir.path().join("mihomo.yaml"),
        "tcp-concurrent: true\n",
    )
    .unwrap();
    std::fs::write(
        sparkle_dir.path().join("config.yaml"),
        "autoCloseConnection: false\ndelayTestUrl: https://sparkle.probe.test/204\ndelayTestTimeout: 4200\n",
    )
    .unwrap();

    let current = SyncableConfig::default();
    let sparkle_plan = read_client_import_plan(
        ImportClient::Sparkle,
        sparkle_dir.path(),
        &current,
        &|_| true,
        &|_| None,
    )
    .expect("plan Sparkle");
    let sparkle_kernel = sparkle_plan
        .preferences
        .as_ref()
        .and_then(|p| p.kernel.as_ref())
        .expect("Sparkle kernel plan");
    assert_eq!(sparkle_kernel.tcp_concurrent, Some(true));
    assert!(!sparkle_kernel.auto_close_connections);
    assert_eq!(
        sparkle_kernel.default_delay_test_url,
        "https://sparkle.probe.test/204"
    );
    assert_eq!(sparkle_kernel.default_delay_test_timeout_ms, 4200);

    // 3. CFW: `tcp-concurrent: false` from `mixinText` fallback + built-in `5000 ms` / `gstatic` kept default.
    let cfw_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(cfw_dir.path().join("profiles")).unwrap();
    std::fs::write(
        cfw_dir.path().join("cfw-settings.yaml"),
        "latencyUrl: http://www.gstatic.com/generate_204\nlatencyTimeout: 5000\nmixinType: 0\nmixinText: |\n  mixin:\n    tcp-concurrent: false\n",
    )
    .unwrap();
    let cfw_plan = read_client_import_plan(
        ImportClient::ClashForWindows,
        cfw_dir.path(),
        &current,
        &|_| true,
        &|_| None,
    )
    .expect("plan CFW mixin tcp-concurrent");
    let cfw_kernel = cfw_plan
        .preferences
        .as_ref()
        .and_then(|p| p.kernel.as_ref())
        .expect("CFW kernel plan");
    assert_eq!(cfw_kernel.tcp_concurrent, Some(false));
    assert_eq!(cfw_kernel.default_delay_test_url, DEFAULT_DELAY_TEST_URL);
    assert_eq!(
        cfw_kernel.default_delay_test_timeout_ms,
        DEFAULT_DELAY_TEST_TIMEOUT_MS
    );
}
