//! Headless tests for importing FlClash, Clash Mi, and GUI.for.Clash data directories and
//! backup `.zip` archives, including full coordinator apply and backup verification.

use std::collections::BTreeSet;
use std::future::Future;
use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::Connection;
use serde_yaml_ng::Value as YamlValue;
use tempfile::NamedTempFile;
use verve_compiler::CompilerPipeline;
use verve_config::{ConfigManager, ProfileSource};
use verve_core::{
    AppCoordinator, ClientImportNote, ClientImportPart, CoordinatorConfig, CoordinatorHandle,
    CoreError, FetchOptions, FetchedSubscription, ImportClient, SubscriptionFetcher,
};
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
use verve_sys::InMemorySystemProxyBackend;
use zip::write::SimpleFileOptions;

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

fn write_zip(entries: &[(&str, &[u8])]) -> NamedTempFile {
    let mut tmp = NamedTempFile::new().unwrap();
    {
        let mut zip = zip::ZipWriter::new(tmp.as_file_mut());
        let opts = SimpleFileOptions::default();
        for (name, data) in entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }
    tmp
}

const SAMPLE_PROFILE_YAML: &str = "proxies:\n  - { name: hk, type: ss, server: 1.2.3.4, port: 443, cipher: aes-128-gcm, password: x }\nproxy-groups:\n  - { name: Proxy, type: select, proxies: [hk] }\nrules:\n  - MATCH,Proxy\n";

// ===========================================================================================
// FlClash tests (v0 JSON, v1 SQLite, backup.zip)

#[tokio::test]
async fn flclash_v0_shared_preferences_plans_and_applies_via_coordinator() {
    let src = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let port = free_port();

    std::fs::create_dir_all(src.path().join("profiles")).unwrap();
    std::fs::write(
        src.path().join("profiles").join("p1.yaml"),
        SAMPLE_PROFILE_YAML,
    )
    .unwrap();
    std::fs::write(
        src.path().join("profiles").join("p_local.yaml"),
        "proxies: []\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();
    std::fs::write(
        src.path().join("profiles").join("p_age.yaml"),
        "-----BEGIN AGE ENCRYPTED FILE-----\nYWJj\n-----END AGE ENCRYPTED FILE-----\n",
    )
    .unwrap();

    let inner_config = serde_json::json!({
        "currentProfileId": "p1",
        "overrideDns": true,
        "rules": [
            "DOMAIN,global-v0.example,DIRECT"
        ],
        "scriptProps": {
            "scripts": [
                {
                    "id": "s1",
                    "label": "Custom Script",
                    "content": "function main(config) { config['mode'] = 'rule'; return config; }"
                }
            ]
        },
        "profiles": [
            {
                "id": "p1",
                "label": "FlClash Remote",
                "url": "https://sub.flclash.example/a",
                "lastUpdateDate": "2025-01-01T00:00:00Z",
                "autoUpdate": true,
                "autoUpdateDuration": 86_400_000_000u64,
                "subscriptionInfo": {
                    "upload": 100,
                    "download": 200,
                    "total": 1000,
                    "expire": 1_800_000_000
                },
                "overwrite": {
                    "type": "script",
                    "scriptOverwrite": { "scriptId": "s1" },
                    "standardOverwrite": {
                        "addedRules": [
                            { "id": "r1", "value": "DOMAIN,keep.example,PROXY" },
                            { "id": "r2", "value": "DOMAIN,disabled.example,REJECT" }
                        ],
                        "disabledRuleIds": ["r2"]
                    }
                }
            },
            {
                "id": "p_local",
                "label": "FlClash Local",
                "url": ""
            },
            {
                "id": "p_custom",
                "type": "custom",
                "label": "FlClash Custom"
            },
            {
                "id": "p_age",
                "label": "FlClash Encrypted",
                "url": "https://sub.flclash.example/age"
            }
        ],
        "patchClashConfig": {
            "mixed-port": port,
            "allow-lan": true,
            "ipv6": true,
            "log-level": "debug",
            "unified-delay": true,
            "tun": {
                "enable": true,
                "stack": "mips",
                "mtu": 9000,
                "auto-route": true
            },
            "dns": {
                "enable": true,
                "enhanced-mode": "fakeIp",
                "nameserver": ["https://doh.pub/dns-query"]
            }
        },
        "appSetting": {
            "locale": "zh_CN",
            "autoLaunch": true,
            "closeConnections": true,
            "testUrl": "https://cp.cloudflare.com/generate_204",
            "delayTestTimeout": 3500
        },
        "networkProps": {
            "systemProxy": true,
            "bypassDomain": ["localhost", "127.0.0.1"]
        },
        "themeProps": {
            "themeMode": "dark",
            "primaryColor": 0xFF18_67C0u32
        },
        "hotKeyActions": [
            { "action": "view", "key": 0x0007_0019, "modifiers": ["control", "shift"] },
            { "action": "proxy", "key": 0x0007_001E, "modifiers": ["alt"] },
            { "action": "tun", "key": 0x0007_003A, "modifiers": ["control", "alt"] },
            { "action": "start", "key": 0x0007_0004, "modifiers": ["control"] },
            { "action": "mode", "key": null, "modifiers": [] }
        ]
    });

    let shared_prefs = serde_json::json!({
        "flutter.version": 0,
        "flutter.config": serde_json::to_string(&inner_config).unwrap()
    });
    std::fs::write(
        src.path().join("shared_preferences.json"),
        serde_json::to_string_pretty(&shared_prefs).unwrap(),
    )
    .unwrap();

    let mut handle = spawn(data.path(), "flclash-v0-test");
    let plan = handle
        .bus()
        .plan_client_import(ImportClient::FlClash, Some(src.path().to_path_buf()))
        .await
        .expect("plan flclash v0");

    assert_eq!(plan.client, ImportClient::FlClash);
    assert_eq!(plan.available_parts(), ClientImportPart::ALL.to_vec());

    let names: Vec<&str> = plan.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["FlClash Remote", "FlClash Local"]);

    let p1 = &plan.profiles[0];
    assert!(p1.current);
    assert_eq!(
        p1.source,
        ProfileSource::Remote {
            url: "https://sub.flclash.example/a".into(),
            update_interval_mins: Some(1440),
            use_proxy: false,
            user_agent: None,
            timeout_secs: None,
            accept_invalid_certs: false,
        }
    );
    assert_eq!(p1.updated_at_unix_secs, Some(1_735_689_600));
    assert_eq!(p1.usage, Some((100, 200, Some(1000), Some(1_800_000_000))));
    assert!(p1.script.as_deref().unwrap().contains("config['mode']"));
    let p1_merge = p1.merge_yaml.as_deref().expect("converted v0 rules");
    assert!(p1_merge.contains("keep.example"));
    assert!(!p1_merge.contains("disabled.example"));

    let global_merge = plan.global_merge.as_deref().expect("global rules merge");
    assert!(global_merge.contains("global-v0.example"));

    let dns = plan.dns.as_ref().expect("dns");
    assert!(dns.enabled);
    assert!(
        dns.raw_yaml.contains("enhanced-mode: fake-ip"),
        "fakeIp normalized to fake-ip:\n{}",
        dns.raw_yaml
    );

    let net = plan.network.as_ref().expect("network");
    assert_eq!(net.mixed_port, port);
    assert!(net.allow_lan && net.ipv6);
    assert_eq!(net.system_proxy_bypass, ["localhost", "127.0.0.1"]);
    assert_eq!(net.tun.stack, "mips", "mips stack is imported natively");
    assert_eq!(net.tun.mtu, 9000);

    let prefs = plan.preferences.as_ref().expect("preferences");
    assert_eq!(prefs.theme_mode.as_deref(), Some("dark"));
    assert_eq!(prefs.locale.as_deref(), Some("zh-CN"));
    assert_eq!(prefs.theme_seed_color, Some(0xFF18_67C0));
    let hk = prefs.hotkeys.as_ref().expect("hotkeys");
    assert!(hk.enabled);
    assert_eq!(hk.toggle_window.as_deref(), Some("Ctrl+Shift+V"));
    assert_eq!(hk.toggle_system_proxy.as_deref(), Some("Alt+1"));
    assert_eq!(hk.toggle_tun.as_deref(), Some("Ctrl+Alt+F1"));
    let kernel = prefs.kernel.as_ref().expect("kernel");
    assert_eq!(kernel.log_level, "debug");
    assert!(kernel.unified_delay && kernel.auto_close_connections);
    assert_eq!(kernel.default_delay_test_timeout_ms, 3500);

    assert!(plan.notes.contains(&ClientImportNote::SwitchesSkipped));
    assert!(
        !plan.notes.iter().any(|n| matches!(
            n,
            ClientImportNote::PartialMapping { detail } if detail.contains("mips")
        )),
        "mips stack is natively supported and should not warn"
    );
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::FlClashCompositionSkipped{profile:None,references} if references.is_empty()
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("AGE-encrypted")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::UnmappedHotkey(desc) if desc.contains("start")
    )));

    // Apply via coordinator and verify persisted state & backup.
    let report = handle
        .bus()
        .apply_client_import(plan, BTreeSet::from(ClientImportPart::ALL))
        .await
        .expect("apply flclash v0");
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.applied, ClientImportPart::ALL);
    assert!(report.backup_dir.is_dir());
    assert_eq!(
        report.imported_profiles,
        ["FlClash Remote", "FlClash Local"]
    );

    let snap = handle.snapshot();
    assert_eq!(snap.settings.syncable.mixed_port, port);
    assert_eq!(snap.settings.syncable.locale, "zh-CN");
    assert_eq!(snap.settings.syncable.theme_seed_color, Some(0xFF18_67C0));
    assert!(snap.settings.syncable.dns.enabled);
    let global_override =
        std::fs::read_to_string(data.path().join("overrides").join("global.merge.yaml")).unwrap();
    assert!(global_override.contains("global-v0.example"));

    handle.shutdown().await.unwrap();
}

#[test]
fn flclash_custom_sources_follow_group_order_and_stay_separate() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("database.sqlite");
    let yaml = dir.path().join("profiles/1.yaml");
    std::fs::create_dir(dir.path().join("profiles")).unwrap();
    std::fs::write(&yaml, SAMPLE_PROFILE_YAML).unwrap();
    std::fs::write(dir.path().join("profiles/2.yaml"), "invalid: [").unwrap();
    std::fs::write(dir.path().join("profiles/5.yaml"), "invalid: [").unwrap();
    Connection::open(&db).unwrap().execute_batch(
        r#"CREATE TABLE profiles (id INTEGER PRIMARY KEY, type TEXT, label TEXT, url TEXT, "order" TEXT);
           INSERT INTO profiles VALUES
              (1, 'url', 'Cached', 'https://one.example/?token=secret', 'b'),
              (2, 'url', '', 'https://two.example/sub', 'a'),
              (3, 'file', 'Same', NULL, NULL),
              (4, 'file', 'Same', NULL, NULL),
              (5, 'file', NULL, NULL, NULL),
              (17, 'custom', 'Combined', NULL, NULL),
              (18, 'custom', 'Empty', NULL, NULL);
           CREATE TABLE proxy_groups (id INTEGER PRIMARY KEY, profile_id INTEGER, "use" TEXT, "order" TEXT);
           INSERT INTO proxy_groups VALUES
              (10, 17, '["Same","5","https://private.example/token=secret"]', 'b'),
              (11, 17, '["two.example","Cached"]', 'a'),
              (12, 17, 'invalid-secret', NULL),
              (13, 18, '[]', NULL);
           CREATE TABLE rules (id INTEGER PRIMARY KEY, profile_id INTEGER, rule_action TEXT, content TEXT, rule_target TEXT, "order" TEXT);
           INSERT INTO rules VALUES
              (1, 1, 'DOMAIN', 'last.example', 'DIRECT', NULL),
              (2, 1, 'DOMAIN', 'second.example', 'DIRECT', 'b'),
              (3, 1, 'DOMAIN_SUFFIX', 'first.example', 'DIRECT', 'a'),
              (4, 17, 'DOMAIN', 'custom.example', 'DIRECT', 'a');"#,
    ).unwrap();
    let before = std::fs::read(&db).unwrap();
    let plan = verve_core::read_client_import_plan(
        ImportClient::FlClash,
        dir.path(),
        &Default::default(),
        &|_| true,
        &|_| None,
    )
    .unwrap();
    assert_eq!(std::fs::read(db).unwrap(), before);
    assert_eq!(std::fs::read_to_string(yaml).unwrap(), SAMPLE_PROFILE_YAML);
    assert_eq!(
        plan.profiles
            .iter()
            .map(|p| p.source_id.as_str())
            .collect::<Vec<_>>(),
        ["2", "1"]
    );
    assert!(plan.profiles[0].yaml.is_none());
    let rules = plan.profiles[1].merge_yaml.as_deref().unwrap();
    assert!(rules.contains("DOMAIN-SUFFIX,first.example,DIRECT"));
    assert!(rules.find("first.example").unwrap() < rules.find("second.example").unwrap());
    assert!(rules.find("second.example").unwrap() < rules.find("last.example").unwrap());
    assert!(!rules.contains("custom.example"));
    assert!(plan.global_merge.is_none());
    use verve_core::{FlClashReference as R, FlClashSource as S};
    let entry = |group, position, source| R::Entry {
        group,
        position,
        source,
    };
    let notes = plan
        .notes
        .iter()
        .filter_map(|note| match note {
            ClientImportNote::FlClashCompositionSkipped {
                profile,
                references,
            } => Some((*profile, references.clone())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        notes,
        [
            (
                Some(17),
                vec![
                    entry(11, 1, S::NeedsRefresh(2)),
                    entry(11, 2, S::Standalone(1)),
                    entry(10, 1, S::Ambiguous),
                    entry(10, 2, S::Excluded(5)),
                    entry(10, 3, S::Missing),
                    R::UnreadableGroup(12),
                ]
            ),
            (Some(18), vec![R::Empty]),
        ]
    );
    let encoded = serde_json::to_string(&plan.notes).unwrap();
    assert!(!encoded.contains("secret"));
    assert_eq!(
        serde_json::from_str::<Vec<ClientImportNote>>(&encoded).unwrap(),
        plan.notes
    );
    assert!(!format!("{:?}", plan.notes).contains("secret"));
    let selected = BTreeSet::from([plan
        .profiles
        .iter()
        .position(|p| p.source_id == "1")
        .unwrap()]);
    let mut plan = plan;
    let global = ClientImportNote::SequencesConverted {
        name: "Global".into(),
    };
    plan.global_merge = Some("rules: []".into());
    plan.notes.push(global.clone());
    let projected = plan.selected_profile_notes(&selected);
    assert!(projected.contains(&global));
    let expected = ClientImportNote::FlClashCompositionSkipped {
        profile: Some(17),
        references: vec![
            entry(11, 1, S::Excluded(2)),
            entry(11, 2, S::Standalone(1)),
            entry(10, 1, S::Ambiguous),
            entry(10, 2, S::Excluded(5)),
            entry(10, 3, S::Missing),
            R::UnreadableGroup(12),
        ],
    };
    assert!(projected.contains(&expected));
    assert_eq!(
        plan.selected_profile_notes(&(0..plan.profiles.len()).collect()),
        plan.notes
    );
    assert_eq!(plan.select_profiles(&selected).notes, projected);
}

#[test]
fn flclash_custom_source_report_bounds_untrusted_lists() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("profiles")).unwrap();
    let db = Connection::open(dir.path().join("database.sqlite")).unwrap();
    db.execute_batch(
        r#"CREATE TABLE profiles (id INTEGER PRIMARY KEY, type TEXT);
           INSERT INTO profiles VALUES (1, 'custom');
           CREATE TABLE proxy_groups (id INTEGER PRIMARY KEY, profile_id INTEGER, "use" TEXT);
           INSERT INTO proxy_groups VALUES (1, 1, CAST(zeroblob(1048577) AS TEXT));"#,
    )
    .unwrap();
    db.execute(
        "INSERT INTO proxy_groups VALUES (2, 1, ?1)",
        [serde_json::to_string(&vec!["unknown"; 100]).unwrap()],
    )
    .unwrap();
    drop(db);
    let plan = verve_core::read_client_import_plan(
        ImportClient::FlClash,
        dir.path(),
        &Default::default(),
        &|_| true,
        &|_| None,
    )
    .unwrap();
    assert!(plan.profiles.is_empty());
    use verve_core::{FlClashReference as R, FlClashSource as S};
    let details = plan
        .notes
        .iter()
        .find_map(|note| match note {
            ClientImportNote::FlClashCompositionSkipped {
                profile: Some(1),
                references,
            } => Some(references),
            _ => None,
        })
        .unwrap();
    assert_eq!(details.len(), 65);
    assert_eq!(details[0], R::UnreadableGroup(1));
    for (position, detail) in details[1..64].iter().enumerate() {
        assert_eq!(
            *detail,
            R::Entry {
                group: 2,
                position: position + 1,
                source: S::Missing
            }
        );
    }
    assert_eq!(details[64], R::Truncated);
}

#[tokio::test]
async fn flclash_v1_sqlite_backup_zip_reads_tables_scripts_and_dns_override_keys() {
    let db_tmp = NamedTempFile::new().unwrap();
    {
        let conn = Connection::open(db_tmp.path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE profiles (
                id INTEGER PRIMARY KEY,
                type TEXT,
                label TEXT,
                url TEXT,
                age_secret_key TEXT,
                last_update_date INTEGER,
                script_id INTEGER,
                auto_update_duration_millis INTEGER,
                subscription_info TEXT,
                auto_update INTEGER,
                \"order\" INTEGER
            );
            CREATE TABLE scripts (
                id INTEGER PRIMARY KEY,
                label TEXT,
                url TEXT
            );
            CREATE TABLE rules (
                id INTEGER PRIMARY KEY,
                profile_id INTEGER,
                rule_action TEXT,
                content TEXT,
                rule_target TEXT,
                rule_provider TEXT,
                no_resolve INTEGER,
                \"order\" INTEGER
            );
            CREATE TABLE disabled_rules (
                profile_id INTEGER,
                rule_id INTEGER
            );",
        )
        .unwrap();

        conn.execute(
            "INSERT INTO scripts (id, label) VALUES (10, 'JS Script')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profiles (id, type, label, url, age_secret_key, last_update_date, script_id, auto_update_duration_millis, subscription_info, auto_update, \"order\")
             VALUES (1, 'url', 'V1 Remote', 'https://sub.v1.example/sub', NULL, 1735689600, 10, 3600000, '{\"upload\":5,\"download\":15,\"total\":500,\"expire\":1800000000}', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profiles (id, type, label, url, age_secret_key, auto_update, \"order\")
             VALUES (2, 'custom', 'V1 Custom', NULL, NULL, 0, 2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profiles (id, type, label, url, age_secret_key, auto_update, \"order\")
             VALUES (3, 'file', 'V1 Secret', NULL, 'AGE-SECRET-KEY-1XXX', 0, 3)",
            [],
        )
        .unwrap();

        // Global rule (profile_id IS NULL) + disabled global rule + per-profile rule with no-resolve
        conn.execute(
            "INSERT INTO rules (id, profile_id, rule_action, content, rule_target, no_resolve, \"order\")
             VALUES (100, NULL, 'DOMAIN-SUFFIX', 'v1global.example', 'DIRECT', 0, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rules (id, profile_id, rule_action, content, rule_target, no_resolve, \"order\")
             VALUES (101, NULL, 'DOMAIN', 'disabled-global.example', 'REJECT', 0, 2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO disabled_rules (profile_id, rule_id) VALUES (NULL, 101)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rules (id, profile_id, rule_action, content, rule_target, no_resolve, \"order\")
             VALUES (200, 1, 'IP-CIDR', '10.0.0.0/8', 'DIRECT', 1, 1)",
            [],
        )
        .unwrap();
    }
    let db_bytes = std::fs::read(db_tmp.path()).unwrap();

    let port = free_port();
    let config_json = serde_json::json!({
        "version": 1,
        "currentProfileId": 1,
        "patchClashConfig": {
            "mixed-port": port,
            "allow-lan": false,
            "ipv6": false,
            "log-level": "warning",
            "test-url": "https://www.gstatic.com/generate_204",
            "dns-override-keys": ["nameserver", "enhanced-mode"],
            "dns": {
                "enable": true,
                "enhanced-mode": "redirHost",
                "nameserver": ["223.5.5.5"]
            },
            "tun": {
                "enable": false,
                "stack": "gvisor",
                "mtu": 1500
            }
        },
        "appSettingProps": {
            "locale": "en",
            "delayTestTimeout": 4000
        },
        "themeProps": {
            "themeMode": "light"
        }
    });
    let config_bytes = serde_json::to_vec(&config_json).unwrap();
    let script_bytes = b"function main(config) { config['ipv6'] = false; return config; }\n";

    let zip_file = write_zip(&[
        ("config.json", &config_bytes),
        ("database.sqlite", &db_bytes),
        ("profiles/1.yaml", SAMPLE_PROFILE_YAML.as_bytes()),
        ("scripts/10.js", script_bytes),
    ]);

    assert!(ImportClient::FlClash.looks_like_source(zip_file.path()));

    let data = tempfile::tempdir().unwrap();
    let mut handle = spawn(data.path(), "flclash-v1-zip-test");
    let plan = handle
        .bus()
        .plan_client_import(ImportClient::FlClash, Some(zip_file.path().to_path_buf()))
        .await
        .expect("plan flclash v1 zip");

    assert_eq!(plan.profiles.len(), 1);
    let p = &plan.profiles[0];
    assert_eq!(p.name, "V1 Remote");
    assert!(plan.notes.iter().any(
        |note| matches!(note,ClientImportNote::FlClashCompositionSkipped{profile:Some(2),references}
        if references==&[verve_core::FlClashReference::UnreadableMetadata])
    ));
    assert!(p.current);
    assert_eq!(
        p.source,
        ProfileSource::Remote {
            url: "https://sub.v1.example/sub".into(),
            update_interval_mins: Some(60),
            use_proxy: false,
            user_agent: None,
            timeout_secs: None,
            accept_invalid_certs: false,
        }
    );
    assert_eq!(p.usage, Some((5, 15, Some(500), Some(1_800_000_000))));
    assert!(p.script.as_deref().unwrap().contains("config['ipv6']"));
    assert!(
        p.merge_yaml
            .as_deref()
            .unwrap()
            .contains("IP-CIDR,10.0.0.0/8,DIRECT,no-resolve")
    );

    let global_merge = plan.global_merge.as_deref().expect("v1 global merge");
    assert!(global_merge.contains("DOMAIN-SUFFIX,v1global.example,DIRECT"));
    assert!(!global_merge.contains("disabled-global.example"));

    let dns = plan.dns.as_ref().expect("v1 dns");
    assert!(dns.enabled);
    assert!(dns.raw_yaml.contains("enhanced-mode: redir-host"));

    assert_eq!(plan.network.as_ref().unwrap().tun.stack, "gvisor");

    let report = handle
        .bus()
        .apply_client_import(plan, BTreeSet::from(ClientImportPart::ALL))
        .await
        .expect("apply flclash v1 zip");
    assert!(report.failed.is_empty());
    assert_eq!(report.imported_profiles, ["V1 Remote"]);

    handle.shutdown().await.unwrap();
}

// ===========================================================================================
// Clash Mi tests (directory + .backup.zip)

fn clash_mi_fixture_files(port: u16, dns_overwrite: bool) -> Vec<(&'static str, Vec<u8>)> {
    let profiles_json = serde_json::json!({
        "current_id": "1001.yaml",
        "profiles": [
            {
                "id": "1001.yaml",
                "remark": "Mi Remote",
                "url": "https://sub.clashmi.example/a",
                "user_agent": "",
                "update_interval": 3600,
                "update_interval_by_profile": 7200,
                "update_interval_prefer_by_profile": true,
                "update": "2025-02-03 04:05:06.789",
                "upload": 11,
                "download": 22,
                "total": 333,
                "expire": "2026-01-01",
                "patch": "patch_js.js"
            },
            {
                "id": "1002.yaml",
                "remark": "Mi Local",
                "url": "",
                "patch": "profile_patch_buildin_overwrite"
            },
            {
                "id": "1003.yaml",
                "remark": "Mi AGE Encrypted",
                "url": "https://sub.clashmi.example/age"
            }
        ]
    });

    let patchs_json = serde_json::json!({
        "current_id": "global.yaml",
        "profile_patchs": [
            { "id": "global.yaml", "remark": "Global Patch", "type": "yaml" },
            { "id": "patch_js.js", "remark": "JS Patch", "type": "js" }
        ]
    });

    let core_json = serde_json::json!({
        "mixed-port": port,
        "allow-lan": true,
        "ipv6": true,
        "log-level": "info",
        "unified-delay": true,
        "tun": {
            "overwrite": true,
            "enable": true,
            "stack": "mixed",
            "mtu": 1400,
            "auto-route": true
        },
        "dns": {
            "overwrite": dns_overwrite,
            "enable": true,
            "enhanced-mode": "fake-ip",
            "overwrite-nameserver-policy": true,
            "nameserver": ["https://doh.pub/dns-query"],
            "fallback-filter": {
                "geoip": true,
                "domageositein": ["gfw"]
            }
        },
        "extension": {
            "tun": { "http_proxy": { "enable": true } }
        }
    });

    let setting_json = serde_json::json!({
        "language_tag": "zh-CN",
        "ui": { "theme": "dark" },
        "delay_test_url": "https://cp.cloudflare.com/generate_204",
        "delay_test_url_timeout": 4500,
        "system_proxy_bypass_domain": ["localhost", "192.168.*"],
        "auto_set_system_proxy": true,
        "user_agent": "clash-mi/1.0"
    });

    vec![
        (
            "profiles.json",
            serde_json::to_vec_pretty(&profiles_json).unwrap(),
        ),
        (
            "profile_patchs.json",
            serde_json::to_vec_pretty(&patchs_json).unwrap(),
        ),
        (
            "service_core_setting.json",
            serde_json::to_vec_pretty(&core_json).unwrap(),
        ),
        (
            "setting.json",
            serde_json::to_vec_pretty(&setting_json).unwrap(),
        ),
        (
            "profiles/1001.yaml",
            SAMPLE_PROFILE_YAML.as_bytes().to_vec(),
        ),
        (
            "profiles/1002.yaml",
            b"proxies: []\nrules:\n  - MATCH,DIRECT\n".to_vec(),
        ),
        (
            "profiles/1003.yaml",
            b"-----BEGIN AGE ENCRYPTED FILE-----\nciphertext\n-----END AGE ENCRYPTED FILE-----\n"
                .to_vec(),
        ),
        (
            "profilePatchs/global.yaml",
            b"profile:\n  store-selected: true\n#url:https://example.com/patch.yaml\n".to_vec(),
        ),
        (
            "profilePatchs/patch_js.js",
            b"function main(config) { config['allow-lan'] = true; return config; }\n".to_vec(),
        ),
    ]
}

#[tokio::test]
async fn clash_mi_directory_and_backup_zip_plan_and_apply() {
    let port = free_port();
    let files = clash_mi_fixture_files(port, true);

    // Write into nested `clashmi/` subfolder to verify resolve_data_dir too.
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("clashmi");
    for (rel, bytes) in &files {
        let full = nested.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, bytes).unwrap();
    }

    let zip_entries: Vec<(&str, &[u8])> = files.iter().map(|(k, v)| (*k, v.as_slice())).collect();
    let zip_file = write_zip(&zip_entries);
    assert!(ImportClient::ClashMi.looks_like_source(dir.path()));
    assert!(ImportClient::ClashMi.looks_like_source(zip_file.path()));

    let data = tempfile::tempdir().unwrap();
    let mut handle = spawn(data.path(), "clash-mi-test");

    let dir_plan = handle
        .bus()
        .plan_client_import(ImportClient::ClashMi, Some(dir.path().to_path_buf()))
        .await
        .expect("plan clash mi dir");
    let zip_plan = handle
        .bus()
        .plan_client_import(ImportClient::ClashMi, Some(zip_file.path().to_path_buf()))
        .await
        .expect("plan clash mi zip");

    // Directory and zip should produce identical profiles, overrides, DNS, network, and prefs.
    assert_eq!(dir_plan.profiles, zip_plan.profiles);
    assert_eq!(dir_plan.global_merge, zip_plan.global_merge);
    assert_eq!(dir_plan.global_script, zip_plan.global_script);
    assert_eq!(dir_plan.dns, zip_plan.dns);
    assert_eq!(dir_plan.network, zip_plan.network);
    assert_eq!(dir_plan.preferences, zip_plan.preferences);

    let names: Vec<&str> = zip_plan.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Mi Remote", "Mi Local"]);

    let remote = &zip_plan.profiles[0];
    assert!(remote.current);
    assert_eq!(
        remote.source,
        ProfileSource::Remote {
            url: "https://sub.clashmi.example/a".into(),
            update_interval_mins: Some(120), // 7200s -> 120 mins (prefer_by_profile = true)
            use_proxy: false,
            user_agent: Some("clash-mi/1.0".into()),
            timeout_secs: None,
            accept_invalid_certs: false,
        }
    );
    assert_eq!(remote.updated_at_unix_secs, Some(1_738_555_506));
    assert_eq!(remote.usage, Some((11, 22, Some(333), Some(1_767_225_600))));
    assert!(remote.script.as_deref().unwrap().contains("allow-lan"));
    assert!(remote.merge_yaml.is_none());

    let local = &zip_plan.profiles[1];
    assert!(local.merge_yaml.is_none() && local.script.is_none());

    let global_merge = zip_plan.global_merge.as_deref().expect("global yaml patch");
    assert!(global_merge.contains("store-selected: true"));
    assert!(!global_merge.contains("#url:"));

    // Verify DNS `domageositein` typo fixed to `geosite` and Clash Mi internal flags stripped.
    let dns = zip_plan.dns.as_ref().expect("clash mi dns");
    assert!(dns.enabled);
    assert!(dns.raw_yaml.contains("geosite"));
    assert!(!dns.raw_yaml.contains("domageositein"));
    assert!(!dns.raw_yaml.contains("overwrite:"));
    assert!(!dns.raw_yaml.contains("overwrite-nameserver-policy"));

    let net = zip_plan.network.as_ref().expect("network");
    assert_eq!(net.mixed_port, port);
    assert_eq!(net.tun.stack, "mixed");
    assert_eq!(net.tun.mtu, 1400);
    assert_eq!(net.system_proxy_bypass, ["localhost", "192.168.*"]);

    let prefs = zip_plan.preferences.as_ref().expect("preferences");
    assert_eq!(prefs.theme_mode.as_deref(), Some("dark"));
    assert_eq!(prefs.locale.as_deref(), Some("zh-CN"));
    assert_eq!(
        prefs.kernel.as_ref().unwrap().default_delay_test_timeout_ms,
        4500
    );

    assert!(zip_plan.notes.contains(&ClientImportNote::SwitchesSkipped));
    assert!(zip_plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("AGE-encrypted")
    )));

    // Apply via coordinator.
    let report = handle
        .bus()
        .apply_client_import(zip_plan, BTreeSet::from(ClientImportPart::ALL))
        .await
        .expect("apply clash mi zip");
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported_profiles, ["Mi Remote", "Mi Local"]);

    // Verify `dns.overwrite == false` skips DNS import completely.
    let no_dns_dir = tempfile::tempdir().unwrap();
    for (rel, bytes) in clash_mi_fixture_files(port, false) {
        let full = no_dns_dir.path().join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, bytes).unwrap();
    }
    let no_dns_plan = handle
        .bus()
        .plan_client_import(ImportClient::ClashMi, Some(no_dns_dir.path().to_path_buf()))
        .await
        .expect("plan clash mi without dns overwrite");
    assert!(no_dns_plan.dns.is_none());

    handle.shutdown().await.unwrap();
}

// ===========================================================================================
// GUI.for.Clash tests

#[tokio::test]
async fn gui_for_clash_maps_user_subscribes_profiles_dns_mixin_and_rejects_ongenerate() {
    let src = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let port = free_port();

    std::fs::create_dir_all(src.path().join("mihomo")).unwrap();
    std::fs::write(
        src.path().join("user.yaml"),
        r#"lang: zh
theme: auto
color: custom
primaryColor: "rgb(24, 103, 192)"
proxyBypassList: "localhost;127.*;10.*"
autoSetSystemProxy: true
userAgent: "GFC/1.9"
kernel:
  profile: prof_active
  autoClose: true
  testUrl: "https://cp.cloudflare.com/generate_204"
  testTimeout: 3200
"#,
    )
    .unwrap();

    std::fs::write(
        src.path().join("subscribes.yaml"),
        r#"- id: sub_http
  name: GFC Airport
  type: Http
  url: https://sub.gfc.example/sub
  website: https://panel.gfc.example
  upload: 50
  download: 150
  total: 5000
  expire: 1800000000000
  updateTime: 1735689600000
  header:
    request:
      User-Agent: "CustomSubUA/2.0"
- id: sub_file
  name: Local Node List
  type: File
  url: C:\nodes.yaml
"#,
    )
    .unwrap();

    std::fs::write(
        src.path().join("profiles.yaml"),
        format!(
            r#"- id: prof_other
  name: Unused Profile
  generalConfig:
    mixed-port: 12345
- id: prof_active
  name: Active GFC Profile
  generalConfig:
    mixed-port: {port}
    allow-lan: true
    ipv6: true
    log-level: warning
  advancedConfig:
    unified-delay: true
  tunConfig:
    enable: true
    stack: gVisor
    mtu: 9000
    auto-route: true
    strict-route: true
  dnsConfig:
    enable: true
    listen: ""
    enhanced-mode: fake-ip
    default-nameserver: []
    nameserver:
      - https://doh.pub/dns-query
    nameserver-policy:
      "+.internal.example": "10.0.0.1, 10.0.0.2"
    hosts:
      router.lan: "192.168.1.1"
  proxyGroupsConfig:
    - id: g1
      name: Proxy
      type: select
  rulesConfig:
    - id: r0
      type: InsertionPoint
    - id: r1
      type: DOMAIN
      payload: example.com
      proxy: g1
  mixinConfig:
    priority: mixin
    format: yaml
    config: |
      profile:
        store-selected: true
  scriptConfig:
    code: |
      const onGenerate = async (config) => {{
        config.mode = 'global';
        return config;
      }}
"#
        ),
    )
    .unwrap();

    std::fs::write(
        src.path().join("mihomo").join("config.yaml"),
        "proxies: []\nproxy-providers:\n  p1:\n    type: file\n    path: ../subscribes/sub_file.yaml\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();

    std::fs::write(
        src.path().join("rulesets.yaml"),
        "- id: rs1\n  name: Custom Ruleset\n",
    )
    .unwrap();
    std::fs::write(
        src.path().join("plugins.yaml"),
        "- id: pl1\n  name: Custom Plugin\n",
    )
    .unwrap();

    let mut handle = spawn(data.path(), "gfc-test");
    let plan = handle
        .bus()
        .plan_client_import(ImportClient::GuiForClash, Some(src.path().to_path_buf()))
        .await
        .expect("plan gui.for.clash");

    assert_eq!(plan.client, ImportClient::GuiForClash);
    assert_eq!(plan.profiles.len(), 2);

    let remote = &plan.profiles[0];
    assert_eq!(remote.name, "GFC Airport");
    assert!(remote.current);
    assert!(
        remote.yaml.is_none(),
        "Http sub must refresh from URL because subscribes/<id>.yaml has no groups/rules"
    );
    assert_eq!(
        remote.source,
        ProfileSource::Remote {
            url: "https://sub.gfc.example/sub".into(),
            update_interval_mins: None,
            use_proxy: false,
            user_agent: Some("CustomSubUA/2.0".into()),
            timeout_secs: None,
            accept_invalid_certs: false,
        }
    );
    assert_eq!(
        remote.web_page_url.as_deref(),
        Some("https://panel.gfc.example")
    );
    assert_eq!(remote.updated_at_unix_secs, Some(1_735_689_600));
    assert_eq!(
        remote.usage,
        Some((50, 150, Some(5000), Some(1_800_000_000)))
    );

    let compiled_local = &plan.profiles[1];
    assert_eq!(compiled_local.name, "Active GFC Profile");
    assert_eq!(compiled_local.source, ProfileSource::Local);
    assert!(
        compiled_local
            .yaml
            .as_deref()
            .unwrap()
            .contains("../subscribes/")
    );

    assert!(
        plan.global_merge
            .as_deref()
            .unwrap()
            .contains("store-selected: true")
    );
    assert!(plan.global_script.is_none());

    // DNS: stripped hosts, omitted empty listen & default-nameserver, split nameserver-policy into YAML list.
    let dns = plan.dns.as_ref().expect("gfc dns");
    assert!(dns.enabled);
    let dns_doc: YamlValue = serde_yaml_ng::from_str(&dns.raw_yaml).unwrap();
    let dns_map = dns_doc.get("dns").unwrap().as_mapping().unwrap();
    assert!(dns_map.get("hosts").is_none());
    assert!(dns_map.get("listen").is_none());
    assert!(dns_map.get("default-nameserver").is_none());
    let policy_vals: Vec<&str> = dns_map
        .get("nameserver-policy")
        .unwrap()
        .as_mapping()
        .unwrap()
        .get("+.internal.example")
        .unwrap()
        .as_sequence()
        .unwrap()
        .iter()
        .filter_map(YamlValue::as_str)
        .collect();
    assert_eq!(policy_vals, ["10.0.0.1", "10.0.0.2"]);

    let net = plan.network.as_ref().expect("network");
    assert_eq!(net.mixed_port, port);
    assert!(net.allow_lan && net.ipv6);
    assert_eq!(net.system_proxy_bypass, ["localhost", "127.*", "10.*"]);
    assert_eq!(net.tun.stack, "gvisor");
    assert_eq!(net.tun.mtu, 9000);

    let prefs = plan.preferences.as_ref().expect("preferences");
    assert_eq!(prefs.theme_mode.as_deref(), Some("system"));
    assert_eq!(prefs.locale.as_deref(), Some("zh-CN"));
    assert_eq!(prefs.theme_seed_color, Some(0xFF18_67C0));
    let kernel = prefs.kernel.as_ref().expect("kernel");
    assert_eq!(kernel.log_level, "warning");
    assert!(kernel.unified_delay && kernel.auto_close_connections);
    assert_eq!(kernel.default_delay_test_timeout_ms, 3200);

    assert!(plan.notes.contains(&ClientImportNote::SwitchesSkipped));
    assert!(
        plan.notes
            .contains(&ClientImportNote::RemoteProfileNeedsRefresh {
                name: "GFC Airport".into(),
            })
    );
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::IncompatibleScript { name, reason }
            if name == "Active GFC Profile" && reason.contains("onGenerate")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("../subscribes/")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("rulesets.yaml")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("plugins.yaml")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("GUI-composed")
    )));

    // Apply via coordinator and verify refresh queue + backup.
    let report = handle
        .bus()
        .apply_client_import(plan, BTreeSet::from(ClientImportPart::ALL))
        .await
        .expect("apply gui.for.clash");
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.applied, ClientImportPart::ALL);
    assert_eq!(report.refreshing_profile_ids.len(), 1);
    assert!(report.backup_dir.is_dir());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn gui_for_clash_warns_on_unsupported_stack_and_gui_mixin_priority_and_ignores_default_script()
 {
    let src = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(
        src.path().join("profiles.yaml"),
        r#"- id: p1
  name: Reverse Mixin Profile
  tunConfig:
    enable: false
    stack: Lwip
  mixinConfig:
    priority: gui
    format: yaml
    config: |
      mode: rule
  scriptConfig:
    code: |
      // default no-op template
      const onGenerate = async (config) => {
        return config
      }
"#,
    )
    .unwrap();

    let mut handle = spawn(data.path(), "gfc-edge-test");
    let current_stack = handle.snapshot().settings.syncable.tun.stack.clone();
    let plan = handle
        .bus()
        .plan_client_import(ImportClient::GuiForClash, Some(src.path().to_path_buf()))
        .await
        .expect("plan gui.for.clash edge");

    assert!(plan.global_merge.is_none());
    assert_eq!(plan.network.as_ref().unwrap().tun.stack, current_stack);
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("Lwip")
    )));
    assert!(plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail } if detail.contains("priority: gui")
    )));
    assert!(
        !plan
            .notes
            .iter()
            .any(|n| matches!(n, ClientImportNote::IncompatibleScript { .. })),
        "default no-op onGenerate template should be silently ignored"
    );

    handle.shutdown().await.unwrap();
}

#[test]
fn flclash_clash_mi_and_gfc_import_tcp_concurrent_and_normalize_delay_defaults() {
    use verve_config::{DEFAULT_DELAY_TEST_TIMEOUT_MS, DEFAULT_DELAY_TEST_URL, SyncableConfig};
    use verve_core::read_client_import_plan;

    let current = SyncableConfig::default();

    // 1. FlClash: `patchClashConfig["tcp-concurrent"] = false`, built-in `testUrl` + `5000ms` kept default.
    let fl_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        fl_dir.path().join("config.json"),
        r#"{
  "patchClashConfig": {
    "tcp-concurrent": false,
    "test-url": "https://cp.cloudflare.com/generate_204"
  },
  "appSettingProps": {
    "delayTestTimeout": 5000
  }
}"#,
    )
    .unwrap();
    let fl_plan = read_client_import_plan(
        ImportClient::FlClash,
        fl_dir.path(),
        &current,
        &|_| true,
        &|_| None,
    )
    .expect("plan FlClash tcp-concurrent");
    let fl_kernel = fl_plan
        .preferences
        .as_ref()
        .and_then(|p| p.kernel.as_ref())
        .expect("FlClash kernel plan");
    assert_eq!(fl_kernel.tcp_concurrent, Some(false));
    assert_eq!(fl_kernel.default_delay_test_url, DEFAULT_DELAY_TEST_URL);
    assert_eq!(
        fl_kernel.default_delay_test_timeout_ms,
        DEFAULT_DELAY_TEST_TIMEOUT_MS
    );

    // 2. Clash Mi: `service_core_setting.json["tcp-concurrent"] = false`, custom URL + timeout imported.
    let mi_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        mi_dir.path().join("service_core_setting.json"),
        r#"{ "tcp-concurrent": false }"#,
    )
    .unwrap();
    std::fs::write(
        mi_dir.path().join("setting.json"),
        r#"{
  "delay_test_url": "https://mi.probe.test/204",
  "delay_test_url_timeout": 3800
}"#,
    )
    .unwrap();
    let mi_plan = read_client_import_plan(
        ImportClient::ClashMi,
        mi_dir.path(),
        &current,
        &|_| true,
        &|_| None,
    )
    .expect("plan Clash Mi tcp-concurrent");
    let mi_kernel = mi_plan
        .preferences
        .as_ref()
        .and_then(|p| p.kernel.as_ref())
        .expect("Clash Mi kernel plan");
    assert_eq!(mi_kernel.tcp_concurrent, Some(false));
    assert_eq!(
        mi_kernel.default_delay_test_url,
        "https://mi.probe.test/204"
    );
    assert_eq!(mi_kernel.default_delay_test_timeout_ms, 3800);

    // 3. GUI.for.Clash: `advancedConfig["tcp-concurrent"] = false`, built-in `gstatic` + `5000ms` kept default.
    let gfc_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        gfc_dir.path().join("user.yaml"),
        "kernel:\n  profile: p1\n  testUrl: https://www.gstatic.com/generate_204\n  testTimeout: 5000\n",
    )
    .unwrap();
    std::fs::write(
        gfc_dir.path().join("profiles.yaml"),
        "- id: p1\n  name: GFC\n  advancedConfig:\n    tcp-concurrent: false\n",
    )
    .unwrap();
    let gfc_plan = read_client_import_plan(
        ImportClient::GuiForClash,
        gfc_dir.path(),
        &current,
        &|_| true,
        &|_| None,
    )
    .expect("plan GFC tcp-concurrent");
    let gfc_kernel = gfc_plan
        .preferences
        .as_ref()
        .and_then(|p| p.kernel.as_ref())
        .expect("GFC kernel plan");
    assert_eq!(gfc_kernel.tcp_concurrent, Some(false));
    assert_eq!(gfc_kernel.default_delay_test_url, DEFAULT_DELAY_TEST_URL);
    assert_eq!(
        gfc_kernel.default_delay_test_timeout_ms,
        DEFAULT_DELAY_TEST_TIMEOUT_MS
    );
}

fn custom_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("profiles")).unwrap();
    for i in [1, 2] {
        std::fs::write(
            dir.path().join(format!("profiles/{i}.yaml")),
            format!("proxies: [{{name: N{i}, type: direct}}]\nrules: ['MATCH,DIRECT']"),
        )
        .unwrap();
    }
    Connection::open(dir.path().join("database.sqlite")).unwrap().execute_batch(r#"CREATE TABLE profiles (id INTEGER PRIMARY KEY, type TEXT, label TEXT, url TEXT, "order" TEXT, match_target TEXT);
INSERT INTO profiles VALUES (1,'file','Home',NULL,'a',NULL),(2,'file','Work',NULL,'b',NULL),(17,'custom','Combined',NULL,'c','Route');
CREATE TABLE proxy_groups (id INTEGER PRIMARY KEY, profile_id INTEGER, name TEXT, type TEXT, proxies TEXT, "use" TEXT, definition TEXT, "order" TEXT);
INSERT INTO proxy_groups VALUES (11,17,'Route','select','["DIRECT"]','["Work","Home"]','{}','a');
CREATE TABLE rules (id INTEGER PRIMARY KEY, profile_id INTEGER, rule_action TEXT, content TEXT, rule_target TEXT, "order" TEXT);
INSERT INTO rules VALUES (41,17,'DOMAIN','block.example','REJECT','b'),(42,17,'DOMAIN_SUFFIX','home.test','DIRECT','a');"#).unwrap();
    dir
}

#[tokio::test]
async fn flclash_composition_import_remaps_sources_and_rejects_partial_writes() {
    let src = custom_fixture();
    let db = src.path().join("database.sqlite");
    let original = std::fs::read(&db).unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut handle = spawn(data.path(), "custom-convert");
    let bus = handle.bus();
    let mut plan = bus
        .plan_client_import(ImportClient::FlClash, Some(src.path().to_owned()))
        .await
        .unwrap();
    assert_eq!(plan.compositions.len(), 1);
    assert!(
        matches!(plan.routing_review(0,false),Some(verve_core::RoutingReview::Ready{nodes,..}) if nodes.before==1&&nodes.after==1)
    );
    assert!(!plan.compositions[0].selected);
    assert_eq!(
        plan.compositions[0].sources().collect::<Vec<_>>(),
        ["2", "1"]
    );
    plan.compositions[0].selected = true;
    let subset = plan.clone().select_profiles(&BTreeSet::from([0]));
    assert!(!subset.compositions[0].selected);
    let mut stale = plan.clone();
    stale.profiles.pop();
    let parts = BTreeSet::from([ClientImportPart::Profiles]);
    let failed = bus.apply_client_import(stale, parts.clone()).await.unwrap();
    assert_eq!(failed.failed.len(), 1);
    assert!(failed.imported_profiles.is_empty());
    assert!(handle.snapshot().settings.syncable.profiles.is_empty());
    assert!(!data.path().join("profiles/home.yaml").exists());
    let report = bus.apply_client_import(plan, parts).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported_profiles, ["Home", "Work", "Combined"]);
    assert!(!report.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::FlClashCompositionSkipped {
            profile: Some(17),
            ..
        }
    )));
    let cfg = ConfigManager::open(data.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    let links = &cfg.profile_node_sources["combined"];
    assert_eq!(links[0].profile_id, "work");
    assert_eq!(links[1].profile_id, "home");
    bus.activate_profile("combined").await.unwrap();
    let runtime = || std::fs::read_to_string(data.path().join("runtime/active.yaml")).unwrap();
    let doc: YamlValue = serde_yaml_ng::from_str(&runtime()).unwrap();
    assert_eq!(
        doc["proxy-groups"][0]["use"],
        serde_yaml_ng::to_value(["Work", "Home"]).unwrap()
    );
    assert_eq!(
        doc["rules"],
        serde_yaml_ng::to_value([
            "DOMAIN-SUFFIX,home.test,DIRECT",
            "DOMAIN,block.example,REJECT",
            "MATCH,Route"
        ])
        .unwrap()
    );
    assert!(runtime().contains("N2"));
    let target = || verve_core::OverrideTarget::ProfileRaw("work".into());
    bus.save_override_content(
        target(),
        "proxies: [{name: Replacement, type: direct}]\nrules: ['MATCH,DIRECT']",
    )
    .await
    .unwrap();
    assert!(runtime().contains("Replacement"));
    assert!(!runtime().contains("N2"));
    assert!(
        bus.save_override_content(target(), "proxies: []\nrules: ['MATCH,DIRECT']")
            .await
            .is_err()
    );
    assert!(runtime().contains("Replacement"));
    assert!(
        bus.read_override_content(target())
            .await
            .unwrap()
            .contains("Replacement")
    );
    assert_eq!(original, std::fs::read(&db).unwrap());
    handle.shutdown().await.unwrap();
}

#[test]
fn flclash_incomplete_or_unsupported_compositions_keep_the_skip_report() {
    for sql in [
        "UPDATE proxy_groups SET type='url-test'",
        "UPDATE proxy_groups SET definition='{\"filter\":\"x\"}'",
        "UPDATE profiles SET match_target='missing' WHERE id=17",
        "UPDATE proxy_groups SET \"use\"='[\"missing\"]'",
        "UPDATE rules SET rule_action='RULE_SET'",
    ] {
        let src = custom_fixture();
        Connection::open(src.path().join("database.sqlite"))
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        let plan = verve_core::read_client_import_plan(
            ImportClient::FlClash,
            src.path(),
            &Default::default(),
            &|_| true,
            &|_| None,
        )
        .unwrap();
        assert!(plan.compositions.is_empty(), "{sql}");
        assert!(plan.notes.iter().any(|n| matches!(
            n,
            ClientImportNote::FlClashCompositionSkipped {
                profile: Some(17),
                ..
            }
        )));
    }
}

#[tokio::test]
async fn flclash_routing_review_switches_global_merge_without_touching_files() {
    use verve_core::RoutingReview;
    let src = custom_fixture();
    let data = tempfile::tempdir().unwrap();
    Connection::open(src.path().join("database.sqlite"))
        .unwrap()
        .execute_batch("INSERT INTO rules VALUES (44,NULL,'DOMAIN','global.test','DIRECT','1')")
        .unwrap();
    let mut handle = spawn(data.path(), "routing-review");
    let plan = handle
        .bus()
        .plan_client_import(ImportClient::FlClash, Some(src.path().to_owned()))
        .await
        .unwrap();
    let Some(RoutingReview::Ready { rules: before, .. }) = plan.routing_review(0, false) else {
        panic!()
    };
    let Some(RoutingReview::Ready { rules: after, .. }) = plan.routing_review(0, true) else {
        panic!()
    };
    assert_eq!((before.before, before.after), (1, 1));
    assert_eq!((after.before, after.after), (1, 2));
    assert!(!data.path().join("profiles/home.yaml").exists());
    let second = plan.routing_review(1, true);
    let selected = plan.select_profiles(&BTreeSet::from([1]));
    assert_eq!(selected.routing_review(0, true), second);
    assert_eq!(selected.routing_review(1, true), None);
    handle.shutdown().await.unwrap();
}

#[test]
fn flclash_nested_select_and_extended_rules_require_a_complete_graph() {
    let src = custom_fixture();
    let conn = Connection::open(src.path().join("database.sqlite")).unwrap();
    conn.execute_batch(r#"INSERT INTO proxy_groups VALUES (12,17,'Outer','select','["Route","DIRECT"]','[]','{}','b');
UPDATE profiles SET match_target='Outer' WHERE id=17;
INSERT INTO rules VALUES (43,17,'PROCESS_NAME','app.exe','Outer','c'), (44,17,'IP_CIDR','10.0.0.0/8','Route','d'), (45,17,'DST_PORT','443','Outer','e'), (46,17,'NETWORK','UDP','REJECT','f');"#).unwrap();
    let scan = || {
        verve_core::read_client_import_plan(
            ImportClient::FlClash,
            src.path(),
            &Default::default(),
            &|_| true,
            &|_| None,
        )
        .unwrap()
    };
    let plan = scan();
    assert_eq!(plan.compositions.len(), 1);
    assert_eq!(plan.compositions[0].group_count, 2);
    assert_eq!(plan.compositions[0].rule_count, 7);
    for sql in [
        r#"UPDATE proxy_groups SET proxies='["Outer"]' WHERE id=11"#,
        r#"UPDATE proxy_groups SET proxies='["Missing"]' WHERE id=11"#,
        r#"UPDATE proxy_groups SET proxies='["DIRECT"]' WHERE id=11; UPDATE rules SET content='bad/33' WHERE id=44"#,
    ] {
        conn.execute_batch(sql).unwrap();
        assert!(scan().compositions.is_empty());
    }
}

#[test]
fn flclash_source_order_is_shared_only_when_compatible() {
    let src = custom_fixture();
    let conn = Connection::open(src.path().join("database.sqlite")).unwrap();
    conn.execute_batch(
        r#"UPDATE proxy_groups SET "use"='["Home"]';
INSERT INTO proxy_groups VALUES (12,17,'Other','select','[]','["Work","Home"]','{}','b');"#,
    )
    .unwrap();
    let scan = || {
        verve_core::read_client_import_plan(
            ImportClient::FlClash,
            src.path(),
            &Default::default(),
            &|_| true,
            &|_| None,
        )
        .unwrap()
    };
    assert_eq!(
        scan().compositions[0].sources().collect::<Vec<_>>(),
        ["2", "1"]
    );
    conn.execute_batch(r#"UPDATE proxy_groups SET "use"='["Home","Work"]' WHERE id=11"#)
        .unwrap();
    assert!(scan().compositions.is_empty());
}
