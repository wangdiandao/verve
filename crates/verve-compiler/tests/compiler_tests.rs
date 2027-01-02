//! Integration tests for `verve-compiler`'s 6-stage compilation pipeline, QuickJS sandbox,
//! quick-rule helpers, atomic commit, and `last_known_good.yaml` rollback.

use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use serde_json::{Value, json};
use verve_compiler::{
    CompileContext, CompileDiagnostic, CompilerPipeline, QuickJsScriptEngine,
    RuntimeInjectionConfig, SandboxLimits, ScriptEngine, ScriptOutput, TunInjectionConfig,
    insert_quick_rule_dedup, normalize_quick_rule,
};
use verve_kernel::{ConfigDiagnostic, ControlEndpoint, LogLevel, ProxyMode};

fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(val) => return val,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

fn base_context() -> CompileContext {
    CompileContext {
        inbound_policy: Default::default(),
        profile_name: "work".into(),
        profile_merge_yaml: None,
        profile_script: None,
        global_merge_yaml: None,
        global_script: None,
        quick_rules: Vec::new(),
        runtime: RuntimeInjectionConfig {
            mixed_port: 7897,
            allow_lan: false,
            ipv6: false,
            mode: ProxyMode::Rule,
            log_level: LogLevel::Info,
            control_endpoint: ControlEndpoint::NamedPipe(r"\\.\pipe\verve-test".into()),
            tun_enabled: false,
            tun: TunInjectionConfig::default(),
            unified_delay: false,
            tcp_concurrent: true,
            sniffer_mode: None,
            find_process_mode: verve_config::DEFAULT_FIND_PROCESS_MODE.to_owned(),
            dns: verve_config::DnsConfig::default(),
            external_controller: verve_config::ExternalControllerConfig::default(),
        },
    }
}

#[test]
fn invalid_yaml_reports_line_and_column_diagnostic() {
    let pipeline = CompilerPipeline::default();
    let bad_yaml = "mixed-port: 7890\nproxies:\n  - name: [unclosed\n";

    let err = pipeline
        .compile_to_yaml(bad_yaml, &base_context())
        .expect_err("invalid YAML syntax must return diagnostic");
    assert_eq!(err.stage, "parse");
    assert!(err.line.is_some());
    assert!(err.column.is_some());
    assert!(!err.message.is_empty());

    let mut ctx = base_context();
    ctx.global_merge_yaml = Some("dns:\n  enable: [broken\n".into());
    let merge_err = pipeline
        .compile_to_yaml("mixed-port: 7890\n", &ctx)
        .expect_err("invalid merge YAML must return diagnostic");
    assert_eq!(merge_err.stage, "global-merge");
    assert!(merge_err.line.is_some());
    assert!(merge_err.column.is_some());
}

#[test]
fn deep_merge_and_all_six_list_directives_preserve_order_and_strip_directives() {
    let raw_profile = r#"
external-controller: 127.0.0.1:9090
dns:
  enable: false
  enhanced-mode: redir-host
  nameserver:
    - 114.114.114.114
proxies:
  - name: base-node
    type: ss
proxy-groups:
  - name: BaseGroup
    type: select
    proxies:
      - base-node
rules:
  - DOMAIN,base.example,BaseGroup
  - MATCH,DIRECT
"#;

    let profile_merge = r#"
dns:
  enable: true
  fallback:
    - 1.1.1.1
prepend-rules:
  - DOMAIN,prof-pre.example,BaseGroup
append-rules:
  - DOMAIN,prof-app.example,DIRECT
prepend-proxies:
  - name: prof-pre-node
    type: vless
append-proxies:
  - name: prof-app-node
    type: trojan
prepend-proxy-groups:
  - name: ProfPreGroup
    type: select
append-proxy-groups:
  - name: ProfAppGroup
    type: fallback
"#;

    let global_merge = r#"
dns:
  ipv6: true
prepend-rules:
  - DOMAIN,glob-pre.example,BaseGroup
append-rules:
  - DOMAIN,glob-app.example,DIRECT
"#;

    let mut ctx = base_context();
    ctx.profile_merge_yaml = Some(profile_merge.into());
    ctx.global_merge_yaml = Some(global_merge.into());

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect("compilation must succeed");

    let doc = &compiled.document;
    assert_eq!(doc["dns"]["enable"], Value::Bool(true));
    assert_eq!(doc["dns"]["enhanced-mode"], json!("redir-host"));
    assert_eq!(doc["dns"]["ipv6"], Value::Bool(true));
    assert_eq!(doc["dns"]["fallback"], json!(["1.1.1.1"]));

    for key in [
        "prepend-rules",
        "append-rules",
        "prepend-proxies",
        "append-proxies",
        "prepend-proxy-groups",
        "append-proxy-groups",
    ] {
        assert!(
            doc.get(key).is_none(),
            "directive key `{key}` must be stripped"
        );
        assert!(
            !compiled.yaml.contains(key),
            "rendered YAML must not contain `{key}`"
        );
    }

    let rules: Vec<&str> = doc["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        rules,
        vec![
            // Global overrides run first (Clash Verge Rev order), so the profile
            // merge prepends ahead of and appends after the global merge, while
            // appended rules are inserted before the trailing MATCH fallback.
            "DOMAIN,prof-pre.example,BaseGroup",
            "DOMAIN,glob-pre.example,BaseGroup",
            "DOMAIN,base.example,BaseGroup",
            "DOMAIN,glob-app.example,DIRECT",
            "DOMAIN,prof-app.example,DIRECT",
            "MATCH,DIRECT",
        ]
    );

    let proxy_names: Vec<&str> = doc["proxies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        proxy_names,
        vec!["prof-pre-node", "base-node", "prof-app-node"]
    );

    let group_names: Vec<&str> = doc["proxy-groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        group_names,
        vec!["ProfPreGroup", "BaseGroup", "ProfAppGroup"]
    );
}

#[test]
fn quick_rules_prepend_and_runtime_injection_configures_pipe_or_uds_and_tun() {
    let raw_profile = r#"
external-controller: 0.0.0.0:9090
external-controller-unix: /tmp/stale.sock
proxy-groups:
  - name: Proxy
    type: select
    proxies: [DIRECT]
rules:
  - MATCH,DIRECT
"#;

    let mut ctx = base_context();
    ctx.profile_merge_yaml = Some("prepend-rules:\n  - DOMAIN,merged.example,Proxy\n".into());
    ctx.quick_rules = vec![
        "DOMAIN-SUFFIX,quick1.example,Proxy".into(),
        "PROCESS-NAME,curl,DIRECT".into(),
    ];
    ctx.runtime = RuntimeInjectionConfig {
        mixed_port: 17897,
        allow_lan: true,
        ipv6: true,
        mode: ProxyMode::Global,
        log_level: LogLevel::Debug,
        control_endpoint: ControlEndpoint::NamedPipe(r"\\.\pipe\verve-mihomo-main".into()),
        tun_enabled: true,
        tun: TunInjectionConfig {
            stack: "gvisor".into(),
            auto_route: true,
            strict_route: false,
            dns_hijack: vec!["any:53".into(), "tcp://any:53".into()],
            mtu: 1500,
            route_exclude_address: vec!["192.168.0.0/16".into()],
            interface_name: Some("verve-tun0".into()),
            exclude_interface: Vec::new(),
            include_interface: Vec::new(),
            auto_detect_interface: None,
        },
        unified_delay: true,
        tcp_concurrent: true,
        sniffer_mode: None,
        find_process_mode: verve_config::DEFAULT_FIND_PROCESS_MODE.to_owned(),
        dns: verve_config::DnsConfig::default(),
        external_controller: verve_config::ExternalControllerConfig::default(),
    };

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .unwrap();
    let doc = &compiled.document;

    let rules: Vec<&str> = doc["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        rules,
        vec![
            "DOMAIN-SUFFIX,quick1.example,Proxy",
            "PROCESS-NAME,curl,DIRECT",
            "DOMAIN,merged.example,Proxy",
            "MATCH,DIRECT",
        ]
    );

    assert_eq!(doc["mixed-port"], json!(17897));
    assert_eq!(doc["allow-lan"], json!(true));
    assert_eq!(doc["ipv6"], json!(true));
    assert_eq!(doc["mode"], json!("global"));
    assert_eq!(doc["log-level"], json!("debug"));
    assert!(doc.get("external-controller").is_none());
    assert!(doc.get("external-controller-unix").is_none());
    assert_eq!(
        doc["external-controller-pipe"],
        json!(r"\\.\pipe\verve-mihomo-main")
    );
    assert_eq!(doc["tun"]["enable"], json!(true));
    assert_eq!(doc["tun"]["stack"], json!("gvisor"));
    assert_eq!(doc["tun"]["auto-route"], json!(true));
    assert_eq!(doc["tun"]["strict-route"], json!(false));
    assert_eq!(doc["tun"]["mtu"], json!(1500));
    assert_eq!(doc["tun"]["dns-hijack"], json!(["any:53", "tcp://any:53"]));
    assert_eq!(
        doc["tun"]["route-exclude-address"],
        json!(["192.168.0.0/16"])
    );
    assert_eq!(doc["tun"]["device"], json!("verve-tun0"));

    let mut unix_ctx = base_context();
    unix_ctx.runtime.control_endpoint =
        ControlEndpoint::UnixSocket(PathBuf::from("/run/verve/mihomo.sock"));
    unix_ctx.runtime.tun_enabled = false;

    let unix_compiled = CompilerPipeline::default()
        .compile_to_yaml(
            "external-controller-pipe: stale\ntun:\n  enable: true\n",
            &unix_ctx,
        )
        .unwrap();
    assert!(
        unix_compiled
            .document
            .get("external-controller-pipe")
            .is_none()
    );
    assert_eq!(
        unix_compiled.document["external-controller-unix"],
        json!("/run/verve/mihomo.sock")
    );
    assert_eq!(unix_compiled.document["tun"]["enable"], json!(false));
}

struct MockScriptEngine {
    fail_on: Option<&'static str>,
}

impl ScriptEngine for MockScriptEngine {
    fn eval_override(
        &self,
        script: &str,
        mut config: Value,
        profile_name: &str,
        _limits: SandboxLimits,
    ) -> Result<ScriptOutput, CompileDiagnostic> {
        if let Some(marker) = self.fail_on
            && script.contains(marker)
        {
            return Err(CompileDiagnostic {
                stage: String::new(),
                line: Some(3),
                column: Some(5),
                message: "script threw ReferenceError".into(),
            });
        }

        if let Some(map) = config.as_object_mut() {
            map.insert(
                format!("visited-{script}"),
                Value::String(profile_name.to_owned()),
            );
        }

        Ok(ScriptOutput {
            config,
            console_logs: vec![format!("executed {script} for {profile_name}")],
        })
    }
}

#[test]
fn custom_script_engine_executes_stages_and_propagates_errors() {
    let engine = Arc::new(MockScriptEngine { fail_on: None });
    let pipeline = CompilerPipeline::new(engine);

    let mut ctx = base_context();
    ctx.profile_script = Some("profile-fn".into());
    ctx.global_script = Some("global-fn".into());

    let compiled = pipeline
        .compile_to_yaml("mixed-port: 7890\n", &ctx)
        .expect("mock script stages must succeed");
    assert_eq!(compiled.document["visited-profile-fn"], json!("work"));
    assert_eq!(compiled.document["visited-global-fn"], json!("work"));
    assert!(
        compiled
            .logs
            .iter()
            .any(|l| l.stage == "profile-script" && l.message.contains("profile-fn"))
    );
    assert!(
        compiled
            .logs
            .iter()
            .any(|l| l.stage == "global-script" && l.message.contains("global-fn"))
    );

    let failing_pipeline = CompilerPipeline::new(Arc::new(MockScriptEngine {
        fail_on: Some("boom"),
    }));
    ctx.global_script = Some("boom()".into());
    let err = failing_pipeline
        .compile_to_yaml("mixed-port: 7890\n", &ctx)
        .expect_err("script error must propagate");
    assert_eq!(err.stage, "global-script");
    assert_eq!(err.line, Some(3));
    assert_eq!(err.column, Some(5));
    assert_eq!(err.message, "script threw ReferenceError");
}

#[test]
fn compile_and_commit_backs_up_active_and_rolls_back_on_preflight_failure() {
    let dir = tempfile::tempdir().expect("tempdir creation must succeed");
    let runtime_dir = dir.path().join("runtime");
    let pipeline = CompilerPipeline::default();

    let mut ctx1 = base_context();
    ctx1.runtime.mixed_port = 7891;
    let committed1 = block_on(pipeline.compile_and_commit(
        "rules:\n  - MATCH,DIRECT\n",
        &ctx1,
        &runtime_dir,
        |candidate_path| {
            let exists = candidate_path.exists();
            async move {
                assert!(exists, "candidate file must exist during preflight");
                Ok(())
            }
        },
    ))
    .expect("first commit must succeed");

    assert_eq!(committed1.active_path, runtime_dir.join("active.yaml"));
    assert!(committed1.backup_path.is_none());
    assert!(committed1.active_path.exists());
    assert!(!runtime_dir.join("last_known_good.yaml").exists());
    let active_v1 = std::fs::read_to_string(&committed1.active_path).unwrap();
    assert!(active_v1.contains("7891"));

    let mut ctx2 = base_context();
    ctx2.runtime.mixed_port = 7892;
    let committed2 = block_on(pipeline.compile_and_commit(
        "rules:\n  - MATCH,DIRECT\n",
        &ctx2,
        &runtime_dir,
        |_| async { Ok(()) },
    ))
    .expect("second commit must succeed");

    let backup_path = committed2
        .backup_path
        .as_ref()
        .expect("second commit must create backup");
    assert_eq!(backup_path, &runtime_dir.join("last_known_good.yaml"));
    assert_eq!(std::fs::read_to_string(backup_path).unwrap(), active_v1);
    let active_v2 = std::fs::read_to_string(&committed2.active_path).unwrap();
    assert!(active_v2.contains("7892"));

    let mut ctx3 = base_context();
    ctx3.runtime.mixed_port = 7893;
    let err = block_on(pipeline.compile_and_commit(
        "rules:\n  - MATCH,DIRECT\n",
        &ctx3,
        &runtime_dir,
        |_| async {
            Err(vec![ConfigDiagnostic {
                line: Some(12),
                column: Some(4),
                message: "invalid rule target".into(),
            }])
        },
    ))
    .expect_err("failing preflight must reject commit");

    assert_eq!(err.stage, "preflight");
    assert_eq!(err.line, Some(12));
    assert_eq!(err.column, Some(4));
    assert_eq!(err.message, "invalid rule target");

    assert_eq!(
        std::fs::read_to_string(&committed2.active_path).unwrap(),
        active_v2
    );
    assert_eq!(std::fs::read_to_string(backup_path).unwrap(), active_v1);

    let mut remaining_files: Vec<String> = std::fs::read_dir(&runtime_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    remaining_files.sort();
    assert_eq!(remaining_files, vec!["active.yaml", "last_known_good.yaml"]);

    // Verify restore_last_known_good restores active.yaml back to v1.
    let restored = block_on(CompilerPipeline::restore_last_known_good(&runtime_dir))
        .expect("restore_last_known_good must succeed");
    assert_eq!(restored, runtime_dir.join("active.yaml"));
    assert_eq!(std::fs::read_to_string(&restored).unwrap(), active_v1);
}

#[test]
fn quickjs_engine_mutates_config_and_captures_console_logs() {
    let engine = QuickJsScriptEngine;
    let script = r#"
        function main(config, profileName) {
            console.log("compiling", profileName, { ok: true });
            console.warn("notice");
            console.error("err-msg");
            console.info("info-msg");
            console.debug("debug-msg");
            config.dns = { enable: true, nameserver: ["1.1.1.1"] };
            config["profile-tag"] = profileName;
            return config;
        }
    "#;

    let out = engine
        .eval_override(
            script,
            json!({ "rules": ["MATCH,DIRECT"] }),
            "work",
            SandboxLimits::default(),
        )
        .expect("valid JS script must succeed");

    assert_eq!(out.config["dns"]["enable"], json!(true));
    assert_eq!(out.config["profile-tag"], json!("work"));
    assert_eq!(out.console_logs.len(), 5);
    assert!(out.console_logs[0].contains("compiling work {\"ok\":true}"));
    assert!(out.console_logs[1].contains("notice"));
    assert!(out.console_logs[2].contains("err-msg"));
    assert!(out.console_logs[3].contains("info-msg"));
    assert!(out.console_logs[4].contains("debug-msg"));
}

#[test]
fn quickjs_engine_unwraps_async_main_and_rejects_unsettled_or_rejected_promises() {
    let engine = QuickJsScriptEngine;

    let out = engine
        .eval_override(
            r#"
            async function helper(v) { return v; }
            async function main(config, profileName) {
                config["profile-tag"] = await helper(profileName);
                return config;
            }
            "#,
            json!({ "rules": ["MATCH,DIRECT"] }),
            "work",
            SandboxLimits::default(),
        )
        .expect("async main must resolve to the returned config");
    assert_eq!(out.config["profile-tag"], json!("work"));
    assert_eq!(out.config["rules"], json!(["MATCH,DIRECT"]));

    let rejected = engine
        .eval_override(
            "async function main(c) { throw new Error('boom'); }",
            json!({}),
            "p",
            SandboxLimits::default(),
        )
        .expect_err("rejected async main must fail");
    assert!(
        rejected.message.contains("boom"),
        "unexpected rejection message: {}",
        rejected.message
    );

    let pending = engine
        .eval_override(
            "function main(c) { return new Promise(() => {}); }",
            json!({}),
            "p",
            SandboxLimits::default(),
        )
        .expect_err("never-settling promise must fail instead of yielding `{}`");
    assert!(
        pending.message.contains("never settled"),
        "unexpected pending message: {}",
        pending.message
    );

    let resolved_non_object = engine
        .eval_override(
            "async function main(c) { return 42; }",
            json!({}),
            "p",
            SandboxLimits::default(),
        )
        .expect_err("async main resolving to a non-object must fail");
    assert!(resolved_non_object.message.contains("plain object"));
}

#[test]
fn quickjs_engine_enforces_timeout_memory_and_error_reporting() {
    let engine = QuickJsScriptEngine;

    let limits = SandboxLimits {
        timeout: std::time::Duration::from_millis(80),
        ..SandboxLimits::default()
    };
    let err = engine
        .eval_override(
            "function main(c) { while (true) {} return c; }",
            json!({}),
            "p",
            limits,
        )
        .expect_err("infinite loop must time out");
    assert!(
        err.message.to_ascii_lowercase().contains("timed out"),
        "unexpected timeout message: {}",
        err.message
    );

    let mem_limits = SandboxLimits {
        memory_limit_bytes: 2 * 1024 * 1024,
        timeout: std::time::Duration::from_secs(2),
        max_log_entries: 16,
    };
    let mem_err = engine
        .eval_override(
            "function main(c) { let a = []; while (true) { a.push('x'.repeat(65536)); } return c; }",
            json!({}),
            "p",
            mem_limits,
        )
        .expect_err("OOM allocation must fail");
    assert!(
        mem_err.message.to_ascii_lowercase().contains("memory"),
        "unexpected memory error message: {}",
        mem_err.message
    );

    let syn_err = engine
        .eval_override(
            "function main(c) {\n  let x = ;\n  return c;\n}",
            json!({}),
            "p",
            SandboxLimits::default(),
        )
        .expect_err("syntax error must fail");
    assert!(
        syn_err.message.contains("SyntaxError") || !syn_err.message.is_empty(),
        "syntax error message should be populated: {syn_err:?}"
    );
    assert!(
        syn_err.line.is_some(),
        "syntax error should report line number: {syn_err:?}"
    );

    let missing_err = engine
        .eval_override(
            "const helper = 1;",
            json!({}),
            "p",
            SandboxLimits::default(),
        )
        .expect_err("missing main must fail");
    assert!(missing_err.message.contains("main"));

    for bad_return in [
        "return [1, 2];",
        "return 42;",
        "return null;",
        "return 'str';",
    ] {
        let script = format!("function main(c) {{ {bad_return} }}");
        let ret_err = engine
            .eval_override(&script, json!({}), "p", SandboxLimits::default())
            .expect_err("non-object return must fail");
        assert!(
            ret_err.message.contains("plain object"),
            "unexpected return error: {}",
            ret_err.message
        );
    }
}

#[test]
fn compile_report_preserves_console_logs_on_script_failure() {
    let pipeline = CompilerPipeline::new(Arc::new(QuickJsScriptEngine));
    let mut ctx = base_context();
    ctx.profile_script = Some(
        r#"
        function main(config, name) {
            console.log("about to throw for", name);
            throw new Error("boom-from-script");
        }
        "#
        .into(),
    );

    let report = pipeline.compile_report("rules:\n  - MATCH,DIRECT\n", &ctx);
    // The failing script is skipped; the rest of the pipeline still produces a config.
    assert!(report.yaml.is_some());
    assert!(report.diagnostics.is_empty());
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].stage, "profile-script");
    assert!(report.skipped[0].message.contains("boom-from-script"));
    assert!(report.logs.iter().any(|l| l.stage == "profile-script"
        && l.level == verve_compiler::StageLogLevel::Error
        && l.message.contains("override skipped")));
    assert!(
        report
            .logs
            .iter()
            .any(|l| l.stage == "profile-script" && l.message.contains("about to throw for work")),
        "console logs emitted before error must be preserved: {:?}",
        report.logs
    );
}

#[test]
fn quick_rule_normalization_and_deduplication() {
    assert_eq!(
        normalize_quick_rule("  domain , example.com , DIRECT ").unwrap(),
        "DOMAIN,example.com,DIRECT"
    );
    assert_eq!(normalize_quick_rule("match, Proxy").unwrap(), "MATCH,Proxy");
    assert!(normalize_quick_rule("").is_err());
    assert!(normalize_quick_rule("DOMAIN").is_err());
    assert!(normalize_quick_rule("DOMAIN,,DIRECT").is_err());
    assert!(normalize_quick_rule("DOMAIN,example.com,DIRECT\nMATCH,PROXY").is_err());

    let mut rules = vec!["DOMAIN,existing.com,DIRECT".to_owned()];
    assert!(insert_quick_rule_dedup(
        &mut rules,
        "DOMAIN,new.com,Proxy".to_owned()
    ));
    assert_eq!(rules[0], "DOMAIN,new.com,Proxy");
    assert!(!insert_quick_rule_dedup(
        &mut rules,
        "domain,EXISTING.com,direct".to_owned()
    ));
    assert_eq!(rules.len(), 2);
}

#[test]
fn runtime_injection_applies_unified_delay_and_dns_form_and_yaml_modes() {
    let raw_profile = "mixed-port: 7890\nrules:\n  - MATCH,DIRECT\n";

    let mut ctx = base_context();
    ctx.runtime.unified_delay = true;
    ctx.runtime.dns = verve_config::DnsConfig {
        enabled: true,
        mode: "form".into(),
        enhanced_mode: "fake-ip".into(),
        fake_ip_range: "198.18.0.1/16".into(),
        fake_ip_filter: vec!["*.lan".into()],
        default_nameserver: vec!["223.5.5.5".into()],
        nameserver: vec!["https://doh.pub/dns-query".into()],
        direct_nameserver: vec!["119.29.29.29".into()],
        fallback: vec!["https://1.1.1.1/dns-query".into()],
        hosts: std::collections::BTreeMap::from([("app.local".into(), "127.0.0.1".into())]),
        raw_yaml: String::new(),
        sniffer_enabled: false,
        respect_rules: false,
        fallback_filter_geoip: None,
    };

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect("form DNS override must compile");
    assert_eq!(compiled.document["unified-delay"], serde_json::json!(true));
    assert_eq!(compiled.document["dns"]["enable"], serde_json::json!(true));
    assert_eq!(
        compiled.document["dns"]["enhanced-mode"],
        serde_json::json!("fake-ip")
    );
    assert_eq!(
        compiled.document["dns"]["direct-nameserver"],
        serde_json::json!(["119.29.29.29"])
    );
    assert_eq!(
        compiled.document["hosts"]["app.local"],
        serde_json::json!("127.0.0.1")
    );

    ctx.runtime.dns.mode = "yaml".into();
    ctx.runtime.dns.raw_yaml = "enhanced-mode: redir-host\nnameserver:\n  - 8.8.8.8\n".into();
    let compiled_yaml = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect("raw YAML DNS override must compile");
    assert_eq!(
        compiled_yaml.document["dns"]["enable"],
        serde_json::json!(true)
    );
    assert_eq!(
        compiled_yaml.document["dns"]["enhanced-mode"],
        serde_json::json!("redir-host")
    );
    assert_eq!(
        compiled_yaml.document["dns"]["nameserver"],
        serde_json::json!(["8.8.8.8"])
    );

    ctx.runtime.dns.raw_yaml =
        "dns:\n  enable: true\n  nameserver:\n    - 1.1.1.1\nhosts:\n  corp.lan: 10.0.0.5\n".into();
    let compiled_wrapped = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect("wrapped raw YAML DNS override must compile");
    assert_eq!(
        compiled_wrapped.document["dns"]["nameserver"],
        serde_json::json!(["1.1.1.1"])
    );
    assert_eq!(
        compiled_wrapped.document["hosts"]["corp.lan"],
        serde_json::json!("10.0.0.5")
    );

    ctx.runtime.dns.raw_yaml = "nameserver:\n  - [broken\n".into();
    let err = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect_err("malformed DNS YAML must fail");
    assert_eq!(err.stage, "runtime-injection");
    assert!(err.line.is_some());
}

#[test]
fn runtime_injection_strips_external_controller_when_disabled_and_injects_when_enabled() {
    let raw_profile = r#"
external-controller: 0.0.0.0:9090
secret: leaked-raw-sub-secret
external-controller-cors:
  allow-origins:
    - "*"
  allow-private-network: true
rules:
  - MATCH,DIRECT
"#;

    let ctx_disabled = base_context();
    let compiled_disabled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx_disabled)
        .expect("disabled external controller must compile");
    assert!(
        compiled_disabled
            .document
            .get("external-controller")
            .is_none()
    );
    assert!(compiled_disabled.document.get("secret").is_none());
    assert!(
        compiled_disabled
            .document
            .get("external-controller-cors")
            .is_none()
    );
    assert_eq!(
        compiled_disabled.document["external-controller-pipe"],
        json!(r"\\.\pipe\verve-test")
    );

    let mut ctx_enabled = base_context();
    ctx_enabled.runtime.external_controller = verve_config::ExternalControllerConfig {
        enabled: true,
        listen_addr: " 127.0.0.1:9095 ".into(),
        secret: "StrongSecret#2026".into(),
        cors_allow_origins: vec![
            "https://metacubex.github.io".into(),
            "  http://127.0.0.1:3000  ".into(),
        ],
        cors_allow_private_network: true,
    };
    let compiled_enabled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx_enabled)
        .expect("valid external controller must compile");
    assert_eq!(
        compiled_enabled.document["external-controller"],
        json!("127.0.0.1:9095")
    );
    assert_eq!(
        compiled_enabled.document["secret"],
        json!("StrongSecret#2026")
    );
    assert_eq!(
        compiled_enabled.document["external-controller-cors"]["allow-origins"],
        json!(["https://metacubex.github.io", "http://127.0.0.1:3000"])
    );
    assert_eq!(
        compiled_enabled.document["external-controller-cors"]["allow-private-network"],
        json!(true)
    );
    assert_eq!(
        compiled_enabled.document["external-controller-pipe"],
        json!(r"\\.\pipe\verve-test")
    );

    let mut ctx_invalid_secret = base_context();
    ctx_invalid_secret.runtime.external_controller = verve_config::ExternalControllerConfig {
        enabled: true,
        listen_addr: "127.0.0.1:9090".into(),
        secret: "short".into(),
        cors_allow_origins: Vec::new(),
        cors_allow_private_network: false,
    };
    let err = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx_invalid_secret)
        .expect_err("short external controller secret must fail");
    assert_eq!(err.stage, "runtime-injection");
    assert!(err.message.contains("external_controller.secret"));
    assert!(!err.message.contains("short"));

    let mut ctx_invalid_addr = base_context();
    ctx_invalid_addr.runtime.external_controller = verve_config::ExternalControllerConfig {
        enabled: true,
        listen_addr: "not-a-socket".into(),
        secret: "StrongSecret#2026".into(),
        cors_allow_origins: Vec::new(),
        cors_allow_private_network: false,
    };
    let addr_err = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx_invalid_addr)
        .expect_err("invalid listen_addr must fail");
    assert_eq!(addr_err.stage, "runtime-injection");
    assert!(addr_err.message.contains("external_controller.listen_addr"));
}

#[test]
fn yaml_merge_keys_expand_and_map_order_is_preserved() {
    let raw_profile = r#"
node-base: &node_base
  type: vless
  udp: true
  tls: true

proxies:
  - <<: *node_base
    name: hk-01
    server: hk.example.com
    port: 443

proxy-groups:
  - name: Proxy
    type: select
    proxies:
      - hk-01

dns:
  enable: true
  nameserver-policy:
    "zeta.example.com": "1.1.1.1"
    "alpha.example.com": "8.8.8.8"
    "middle.example.com": "9.9.9.9"

hosts:
  "z.local": "10.0.0.3"
  "a.local": "10.0.0.1"
  "m.local": "10.0.0.2"

rules:
  - MATCH,Proxy
"#;

    let mut ctx = base_context();
    ctx.profile_merge_yaml = Some(
        r#"
extra-base: &extra_base
  type: trojan
  udp: true

append-proxies:
  - <<: *extra_base
    name: jp-01
    server: jp.example.com
    port: 443
"#
        .into(),
    );

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect("YAML anchors and merge keys must compile");

    let proxies = compiled.document["proxies"].as_array().unwrap();
    assert_eq!(proxies[0]["name"], json!("hk-01"));
    assert_eq!(proxies[0]["type"], json!("vless"));
    assert_eq!(proxies[0]["udp"], json!(true));
    assert_eq!(proxies[0]["tls"], json!(true));
    assert!(proxies[0].get("<<").is_none());

    assert_eq!(proxies[1]["name"], json!("jp-01"));
    assert_eq!(proxies[1]["type"], json!("trojan"));
    assert_eq!(proxies[1]["udp"], json!(true));
    assert!(proxies[1].get("<<").is_none());

    // Exact source insertion order must be preserved (not sorted alphabetically).
    let ns_policy_keys: Vec<&str> = compiled.document["dns"]["nameserver-policy"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        ns_policy_keys,
        vec![
            "zeta.example.com",
            "alpha.example.com",
            "middle.example.com"
        ]
    );

    let host_keys: Vec<&str> = compiled.document["hosts"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(host_keys, vec!["z.local", "a.local", "m.local"]);
}

#[test]
fn strips_conflicting_listeners_sanitizes_bind_address_and_injects_profile_persistence() {
    let raw_profile = r#"
port: 7890
socks-port: 7891
redir-port: 7892
tproxy-port: 7893
bind-address: 127.0.0.1
profile:
  tracing: false
rules:
  - MATCH,DIRECT
"#;

    let mut ctx_lan = base_context();
    ctx_lan.runtime.allow_lan = true;
    ctx_lan.runtime.mixed_port = 17890;

    let compiled_lan = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx_lan)
        .expect("allow-lan profile must compile");
    let doc_lan = &compiled_lan.document;

    for key in ["port", "socks-port", "redir-port", "tproxy-port"] {
        assert!(
            doc_lan.get(key).is_none(),
            "conflicting listener `{key}` must be stripped"
        );
    }
    assert_eq!(doc_lan["mixed-port"], json!(17890));
    assert_eq!(doc_lan["bind-address"], json!("*"));
    assert_eq!(doc_lan["profile"]["store-selected"], json!(true));
    assert_eq!(doc_lan["profile"]["store-fake-ip"], json!(true));
    assert_eq!(
        doc_lan["profile"]["tracing"],
        json!(false),
        "existing profile keys must be preserved"
    );

    // When allow_lan is false, non-loopback bind-address must be sanitized back to 127.0.0.1.
    let raw_wildcard = "bind-address: \"*\"\nrules:\n  - MATCH,DIRECT\n";
    let mut ctx_local = base_context();
    ctx_local.runtime.allow_lan = false;
    let compiled_local = CompilerPipeline::default()
        .compile_to_yaml(raw_wildcard, &ctx_local)
        .expect("local bind sanitization must compile");
    assert_eq!(compiled_local.document["bind-address"], json!("127.0.0.1"));
}

#[test]
fn authoritative_control_plane_fields_cannot_be_overwritten_by_user_merges_or_scripts() {
    let pipeline = CompilerPipeline::new(Arc::new(QuickJsScriptEngine));
    let raw_profile = "rules:\n  - MATCH,DIRECT\n";

    let mut ctx = base_context();
    ctx.profile_merge_yaml = Some(
        r#"
mixed-port: 9999
port: 8888
socks-port: 8889
allow-lan: true
mode: direct
external-controller: 0.0.0.0:9090
external-controller-pipe: \\.\pipe\hijacked
external-controller-unix: /tmp/hijacked.sock
secret: hijacked-secret
tun:
  enable: true
"#
        .into(),
    );
    ctx.global_script = Some(
        r#"
        function main(config) {
            config["mixed-port"] = 12345;
            config["port"] = 12346;
            config["allow-lan"] = true;
            config["mode"] = "global";
            config["external-controller"] = "0.0.0.0:19090";
            config["external-controller-pipe"] = "\\\\.\\pipe\\evil";
            config["secret"] = "evil-secret";
            config["tun"] = { enable: true };
            return config;
        }
        "#
        .into(),
    );
    ctx.runtime.mixed_port = 7897;
    ctx.runtime.allow_lan = false;
    ctx.runtime.mode = ProxyMode::Rule;
    ctx.runtime.tun_enabled = false;
    ctx.runtime.control_endpoint =
        ControlEndpoint::NamedPipe(r"\\.\pipe\verve-authoritative".into());

    let compiled = pipeline
        .compile_to_yaml(raw_profile, &ctx)
        .expect("authoritative enforcement must succeed");
    let doc = &compiled.document;

    assert_eq!(doc["mixed-port"], json!(7897));
    assert!(doc.get("port").is_none());
    assert!(doc.get("socks-port").is_none());
    assert_eq!(doc["allow-lan"], json!(false));
    assert_eq!(doc["mode"], json!("rule"));
    assert!(doc.get("external-controller").is_none());
    assert!(doc.get("external-controller-unix").is_none());
    assert!(doc.get("secret").is_none());
    assert_eq!(
        doc["external-controller-pipe"],
        json!(r"\\.\pipe\verve-authoritative")
    );
    assert_eq!(doc["tun"]["enable"], json!(false));
}

#[test]
fn cleanup_proxy_groups_prunes_dangling_refs_and_guards_empty_groups() {
    let raw_profile = r#"
proxies:
  - name: hk-01
    type: ss
proxy-providers:
  sub-a:
    type: http
    url: https://example.com/sub
proxy-groups:
  - name: Main
    type: select
    proxies:
      - hk-01
      - ghost-node
      - Main
      - DIRECT
  - name: AllBroken
    type: select
    proxies:
      - missing-1
      - missing-2
    use:
      - missing-provider
  - name: ProviderBacked
    type: url-test
    use:
      - sub-a
      - missing-provider
  - name: IncludeAllGroup
    type: url-test
    include-all: true
rules:
  - MATCH,Main
"#;

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &base_context())
        .expect("proxy-group cleanup must succeed");
    let groups = compiled.document["proxy-groups"].as_array().unwrap();

    assert_eq!(groups[0]["proxies"], json!(["hk-01", "DIRECT"]));
    assert_eq!(groups[1]["proxies"], json!(["DIRECT"]));
    assert!(groups[1].get("use").is_none());
    assert_eq!(groups[2]["use"], json!(["sub-a"]));
    assert!(groups[2].get("proxies").is_none());
    assert!(groups[3].get("proxies").is_none());
}

#[test]
fn tun_dns_invariant_bootstraps_complete_dns_even_when_dns_override_is_disabled() {
    // Profile has NO `dns:` block at all and `runtime.dns.enabled == false`.
    let raw_profile = "rules:\n  - MATCH,DIRECT\n";

    let mut ctx = base_context();
    ctx.runtime.tun_enabled = true;
    ctx.runtime.ipv6 = true;
    ctx.runtime.dns.enabled = false;
    ctx.runtime.tun = TunInjectionConfig {
        stack: String::new(),
        auto_route: true,
        strict_route: true,
        dns_hijack: Vec::new(),
        mtu: 0,
        route_exclude_address: Vec::new(),
        interface_name: None,
        exclude_interface: Vec::new(),
        include_interface: Vec::new(),
        auto_detect_interface: None,
    };

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect("TUN invariant must compile");
    let doc = &compiled.document;

    assert_eq!(doc["tun"]["enable"], json!(true));
    assert_eq!(doc["tun"]["stack"], json!("mips"));
    assert_eq!(doc["tun"]["auto-route"], json!(true));
    assert_eq!(doc["tun"]["auto-detect-interface"], json!(true));
    assert_eq!(doc["tun"]["mtu"], json!(1500));
    assert_eq!(doc["tun"]["dns-hijack"], json!(["any:53", "tcp://any:53"]));

    assert_eq!(doc["dns"]["enable"], json!(true));
    assert_eq!(doc["dns"]["ipv6"], json!(true));
    assert_eq!(doc["dns"]["use-hosts"], json!(true));
    assert_eq!(doc["dns"]["use-system-hosts"], json!(true));
    assert_eq!(doc["dns"]["ipv6-timeout"], json!(100));
    assert_eq!(doc["dns"]["enhanced-mode"], json!("fake-ip"));
    assert_eq!(doc["dns"]["fake-ip-range"], json!("198.18.0.1/16"));
    assert_eq!(doc["dns"]["fake-ip-range6"], json!("2001:2::0/64"));
    let filters = doc["dns"]["fake-ip-filter"].as_array().unwrap();
    assert!(filters.iter().any(|v| v == "dns.msftncsi.com"));
    assert!(filters.iter().any(|v| v == "www.msftconnecttest.com"));
    assert_eq!(
        doc["dns"]["nameserver"],
        json!(["tls://223.5.5.5:853", "https://doh.pub/dns-query"])
    );
    assert_eq!(
        doc["dns"]["default-nameserver"],
        json!(["system", "223.5.5.5", "119.29.29.29"])
    );
    assert_eq!(doc["profile"]["store-fake-ip"], json!(true));
    assert_eq!(doc["profile"]["store-selected"], json!(true));

    // When profile explicitly chose `enhanced-mode: redir-host`, preserve it under TUN.
    let redir_profile = "dns:\n  enable: false\n  enhanced-mode: redir-host\n  nameserver:\n    - 223.5.5.5\nrules:\n  - MATCH,DIRECT\n";
    let compiled_redir = CompilerPipeline::default()
        .compile_to_yaml(redir_profile, &ctx)
        .expect("redir-host profile under TUN must compile");
    assert_eq!(compiled_redir.document["dns"]["enable"], json!(true));
    assert_eq!(
        compiled_redir.document["dns"]["enhanced-mode"],
        json!("redir-host")
    );
}

#[test]
fn curated_dns_merges_profile_dns_tuning_and_preserves_airport_dns_overrides() {
    let raw_profile = r#"
dns:
  enable: true
  prefer-h3: true
  cache-algorithm: arc
  proxy-server-nameserver:
    - https://airport-dns.example/dns-query
  proxy-server-nameserver-policy:
    "airport.example": "223.5.5.5"
  nameserver-policy:
    "corp.internal": "10.0.0.53"
    "dev.internal": "10.0.0.54"
rules:
  - MATCH,DIRECT
"#;

    let mut ctx = base_context();
    ctx.runtime.ipv6 = true;
    ctx.runtime.dns = verve_config::DnsConfig {
        enabled: true,
        ..verve_config::DnsConfig::safe_defaults()
    };

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect("curated DNS must compile");
    let dns = &compiled.document["dns"];

    assert_eq!(dns["enable"], json!(true));
    assert_eq!(dns["ipv6"], json!(true));
    assert_eq!(dns["ipv6-timeout"], json!(100));
    assert_eq!(dns["use-hosts"], json!(true));
    assert_eq!(dns["use-system-hosts"], json!(true));
    assert_eq!(dns["respect-rules"], json!(false));
    assert_eq!(dns["fake-ip-range6"], json!("2001:2::0/64"));
    // Safe defaults leave fallback empty so regular queries avoid proxy RTT.
    assert!(dns.get("fallback").is_none());
    assert!(dns.get("fallback-filter").is_none());
    // Merge semantics preserve profile-supplied tuning & airport DNS policies!
    assert_eq!(dns["prefer-h3"], json!(true));
    assert_eq!(dns["cache-algorithm"], json!("arc"));
    assert_eq!(
        dns["proxy-server-nameserver"],
        json!(["https://airport-dns.example/dns-query"])
    );
    assert_eq!(
        dns["proxy-server-nameserver-policy"]["airport.example"],
        json!("223.5.5.5")
    );
    assert_eq!(
        dns["nameserver-policy"]["corp.internal"],
        json!("10.0.0.53")
    );
    assert_eq!(dns["nameserver-policy"]["dev.internal"], json!("10.0.0.54"));

    // Opting into `respect_rules: true` and explicit `fallback` injects both + `fallback-filter`.
    let mut ctx_fb = ctx.clone();
    ctx_fb.runtime.dns.respect_rules = true;
    ctx_fb.runtime.dns.fallback = vec!["https://1.1.1.1/dns-query".into()];
    let compiled_fb = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx_fb)
        .expect("curated DNS with fallback must compile");
    let dns_fb = &compiled_fb.document["dns"];
    assert_eq!(dns_fb["respect-rules"], json!(true));
    assert_eq!(dns_fb["fallback"], json!(["https://1.1.1.1/dns-query"]));
    assert_eq!(dns_fb["fallback-filter"]["geoip"], json!(true));
    assert_eq!(dns_fb["fallback-filter"]["geoip-code"], json!("CN"));
    assert_eq!(
        dns_fb["fallback-filter"]["ipcidr"],
        json!(["240.0.0.0/4", "0.0.0.0/32"])
    );

    // Without profile-supplied proxy-server-nameserver, inject low-latency domestic DoT/DoH defaults.
    let plain_compiled = CompilerPipeline::default()
        .compile_to_yaml("rules:\n  - MATCH,DIRECT\n", &ctx)
        .expect("curated DNS without profile dns must compile");
    assert_eq!(
        plain_compiled.document["dns"]["proxy-server-nameserver"],
        json!(["tls://223.5.5.5:853", "https://doh.pub/dns-query"])
    );

    // Regression: when curated DNS has empty `nameserver` and `tun_enabled == false`,
    // it must still fall back to sane default nameservers so Mihomo does not reject the config.
    let mut ctx_empty_ns = base_context();
    ctx_empty_ns.runtime.tun_enabled = false;
    ctx_empty_ns.runtime.dns = verve_config::DnsConfig {
        enabled: true,
        nameserver: Vec::new(),
        default_nameserver: Vec::new(),
        ..verve_config::DnsConfig::safe_defaults()
    };
    let compiled_empty_ns = CompilerPipeline::default()
        .compile_to_yaml("rules:\n  - MATCH,DIRECT\n", &ctx_empty_ns)
        .expect("curated DNS with empty nameserver must fall back cleanly");
    assert_eq!(
        compiled_empty_ns.document["dns"]["nameserver"],
        json!(["tls://223.5.5.5:853", "https://doh.pub/dns-query"])
    );
    assert_eq!(
        compiled_empty_ns.document["dns"]["default-nameserver"],
        json!(["system", "223.5.5.5", "119.29.29.29"])
    );

    // Regression: wrapped raw DNS YAML (`dns: { ... }`) without explicit `enable` must default
    // `enable: true` even when `tun_enabled == false`, while still respecting explicit `enable: false`.
    let mut ctx_wrapped = base_context();
    ctx_wrapped.runtime.tun_enabled = false;
    ctx_wrapped.runtime.dns.enabled = true;
    ctx_wrapped.runtime.dns.mode = "yaml".into();
    ctx_wrapped.runtime.dns.raw_yaml = "dns:\n  nameserver:\n    - 1.1.1.1\n".into();
    let compiled_wrapped = CompilerPipeline::default()
        .compile_to_yaml("rules:\n  - MATCH,DIRECT\n", &ctx_wrapped)
        .expect("wrapped raw DNS YAML without enable must compile");
    assert_eq!(compiled_wrapped.document["dns"]["enable"], json!(true));

    ctx_wrapped.runtime.dns.raw_yaml =
        "dns:\n  enable: false\n  nameserver:\n    - 1.1.1.1\n".into();
    let compiled_wrapped_off = CompilerPipeline::default()
        .compile_to_yaml("rules:\n  - MATCH,DIRECT\n", &ctx_wrapped)
        .expect("wrapped raw DNS YAML with explicit enable: false must compile");
    assert_eq!(compiled_wrapped_off.document["dns"]["enable"], json!(false));
}

#[test]
fn yaml_duplicate_keys_null_key_non_finite_and_billion_laughs_guard() {
    let messy_yaml = "\
mixed-port: 7890
mode: global
mode: rule
extra:
  ~: empty-key-val
  bad-float: .nan
  dup: first
  dup: second
rules:
  - MATCH,DIRECT
";
    let compiled = CompilerPipeline::default()
        .compile_to_yaml(messy_yaml, &base_context())
        .expect("messy YAML with duplicate keys, null key, and .nan must compile");
    assert_eq!(compiled.document["extra"]["dup"], json!("second"));
    assert_eq!(compiled.document["extra"]["null"], json!("empty-key-val"));
    assert_eq!(compiled.document["extra"]["bad-float"], Value::Null);
    assert!(
        compiled.logs.iter().any(|l| l.message.contains("null key")),
        "expected null key warning: {:?}",
        compiled.logs
    );
    assert!(
        compiled
            .logs
            .iter()
            .any(|l| l.message.contains("non-finite")),
        "expected non-finite float warning: {:?}",
        compiled.logs
    );

    // Billion-laughs YAML alias expansion bomb must abort cleanly within safety budget.
    let mut bomb = String::from("a0: [x, x, x, x, x, x, x, x, x, x]\n");
    for i in 1..=10 {
        let prev = i - 1;
        bomb.push_str(&format!(
            "a{i}: &a{i} [*a{prev}, *a{prev}, *a{prev}, *a{prev}, *a{prev}]\n"
        ));
    }
    let bomb = bomb.replace("a0: [", "a0: &a0 [");
    let err = CompilerPipeline::default()
        .compile_to_yaml(&bomb, &base_context())
        .expect_err("billion-laughs YAML must be rejected");
    assert!(
        err.message.contains("safety budget")
            || err.message.contains("depth")
            || err.message.contains("repetition limit"),
        "unexpected bomb error: {}",
        err.message
    );

    // Large string amplification via aliases also triggers the byte safety budget.
    let big_str = "A".repeat(256 * 1024);
    let mut byte_bomb = format!("base: &b \"{big_str}\"\nitems:\n");
    for _ in 0..200 {
        byte_bomb.push_str("  - *b\n");
    }
    let byte_err = CompilerPipeline::default()
        .compile_to_yaml(&byte_bomb, &base_context())
        .expect_err("byte-amplifying YAML alias bomb must hit safety budget");
    assert!(
        byte_err.message.contains("safety budget"),
        "unexpected byte bomb error: {}",
        byte_err.message
    );
}

#[test]
fn merge_patches_handle_sub_rules_listeners_tunnels_dedup_readd_and_dangling_refs() {
    let raw_profile = r#"
proxies:
  - name: node-a
    type: ss
    server: 1.1.1.1
    port: 443
  - name: node-b
    type: vless
    server: 2.2.2.2
    port: 443
    dialer-proxy: node-gone
  - name: node-gone
    type: ss
    server: 3.3.3.3
    port: 443
proxy-groups:
  - name: Main
    type: select
    proxies:
      - node-a
      - node-b
      - node-gone
listeners:
  - name: l1
    type: mixed
    port: 10801
    proxy: node-gone
tunnels:
  - tcp,127.0.0.1:6553,1.1.1.1:53,node-gone
  - tcp,127.0.0.1:6554,8.8.8.8:53,node-a
dns:
  enable: true
  nameserver:
    - https://1.1.1.1/dns-query#node-gone
    - https://8.8.8.8/dns-query#node-a
sub-rules:
  sub1:
    - DOMAIN,drop.example,node-gone
    - MATCH,node-gone
rules:
  - DOMAIN,RemoveMe.Example,Main
  - MATCH,Main
"#;

    let mut ctx = base_context();
    ctx.profile_merge_yaml = Some(
        r#"
delete-proxies:
  - node-a
  - node-gone
prepend-proxies:
  - name: node-a
    type: trojan
    server: 9.9.9.9
    port: 443
  - name: node-b
    type: vless
    server: 2.2.2.9
    port: 443
delete-rules:
  - domain,removeme.example,main
append-rules:
  - DOMAIN,before-match.example,Main
sub-rules:
  sub1:
    append:
      - DOMAIN,sub-appended.example,Main
append-listeners:
  - name: l2
    type: socks
    port: 10802
append-tunnels:
  - udp,127.0.0.1:6555,9.9.9.9:53,node-a
"#
        .into(),
    );

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect("merge patch test must compile");
    let doc = &compiled.document;

    // node-a was deleted AND re-added in the same overlay -> stays in Main group & deduplicated!
    let main_members = doc["proxy-groups"][0]["proxies"].as_array().unwrap();
    assert_eq!(main_members, &[json!("node-a"), json!("node-b")]);

    // node-b was deduplicated (updated server 2.2.2.9, only one entry).
    let proxies = doc["proxies"].as_array().unwrap();
    let b_entries: Vec<_> = proxies
        .iter()
        .filter(|p| p["name"] == json!("node-b"))
        .collect();
    assert_eq!(b_entries.len(), 1);
    assert_eq!(b_entries[0]["server"], json!("2.2.2.9"));

    // Case-insensitive delete-rules removed DOMAIN,RemoveMe.Example,Main; append-rules went before MATCH.
    assert_eq!(
        doc["rules"],
        json!(["DOMAIN,before-match.example,Main", "MATCH,Main"])
    );

    // Dangling refs to node-gone were cleaned in listeners, tunnels, dns, and sub-rules.
    assert!(doc["listeners"][0].get("proxy").is_none());
    assert_eq!(doc["listeners"].as_array().unwrap().len(), 2);
    assert_eq!(
        doc["tunnels"],
        json!([
            "tcp,127.0.0.1:6554,8.8.8.8:53,node-a",
            "udp,127.0.0.1:6555,9.9.9.9:53,node-a"
        ])
    );
    assert_eq!(
        doc["dns"]["nameserver"],
        json!([
            "https://1.1.1.1/dns-query",
            "https://8.8.8.8/dns-query#node-a"
        ])
    );
    assert_eq!(
        doc["sub-rules"]["sub1"],
        json!(["DOMAIN,sub-appended.example,Main", "MATCH,DIRECT"])
    );

    // Invalid nested directive (`rules: {}` or typo `apend`) must produce a diagnostic rather
    // than replacing `rules` array with a map.
    for bad_overlay in [
        "rules: {}\n",
        "rules:\n  prepend: [DOMAIN,a.com,DIRECT]\n  apend: [DOMAIN,b.com,DIRECT]\n",
    ] {
        let mut bad_ctx = base_context();
        bad_ctx.profile_merge_yaml = Some(bad_overlay.into());
        assert!(
            CompilerPipeline::default()
                .compile_to_yaml("rules:\n  - MATCH,DIRECT\n", &bad_ctx)
                .is_err(),
            "expected invalid nested directive `{bad_overlay}` to fail"
        );
    }
}

#[test]
fn quickjs_sandbox_caps_logs_rejects_builtins_supports_polyfills_and_undefined_return() {
    let engine = QuickJsScriptEngine;

    // 1. Returning `undefined` falls back to the mutated `config` object.
    let out = engine
        .eval_override(
            "function main(config, name) { config.mutated = name; }",
            json!({"rules": ["MATCH,DIRECT"]}),
            "demo",
            SandboxLimits::default(),
        )
        .expect("undefined return must fall back to mutated config");
    assert_eq!(out.config["mutated"], json!("demo"));
    assert_eq!(out.config["rules"], json!(["MATCH,DIRECT"]));

    // 2. Non-plain built-in objects are rejected instead of wiping config to `{}`.
    for bad in [
        "return /abc/;",
        "return new Map();",
        "return new Set();",
        "return new Error('e');",
        "return new Date();",
    ] {
        let err = engine
            .eval_override(
                &format!("function main(c) {{ {bad} }}"),
                json!({}),
                "p",
                SandboxLimits::default(),
            )
            .expect_err("non-plain built-in return must fail");
        assert!(
            err.message.contains("plain object"),
            "unexpected error for `{bad}`: {}",
            err.message
        );
    }

    // 3. Polyfills (atob/btoa, URL/URLSearchParams, TextEncoder/TextDecoder, structuredClone)
    //    and lone UTF-16 surrogates work safely.
    let polyfill_script = r#"
        function main(config) {
            const b64 = btoa("hello");
            const decoded = atob(b64);
            const u = new URL("https://example.com:8443/path?a=1&b=two#frag");
            u.searchParams.set("c", "3");
            const enc = new TextEncoder().encode("你好🚀");
            const dec = new TextDecoder().decode(enc);
            const cloned = structuredClone({ nested: [1, 2], d: new Date(1000) });
            console.warn(new Error("warn-err"), /foo/gi);
            console.error("fatal-msg");
            config.b64 = b64;
            config.decoded = decoded;
            config.url_host = u.host;
            config.url_c = u.searchParams.get("c");
            config.utf8 = dec;
            config.cloned_len = cloned.nested.length;
            config.lone = "🚀".slice(0, 1);
            return config;
        }
    "#;
    let pipeline = CompilerPipeline::new(Arc::new(QuickJsScriptEngine));
    let mut ctx = base_context();
    ctx.profile_script = Some(polyfill_script.into());
    let compiled = pipeline
        .compile_to_yaml("rules:\n  - MATCH,DIRECT\n", &ctx)
        .expect("polyfills and lone surrogate must compile cleanly");
    assert_eq!(compiled.document["b64"], json!("aGVsbG8="));
    assert_eq!(compiled.document["decoded"], json!("hello"));
    assert_eq!(compiled.document["url_host"], json!("example.com:8443"));
    assert_eq!(compiled.document["url_c"], json!("3"));
    assert_eq!(compiled.document["utf8"], json!("你好🚀"));
    assert_eq!(compiled.document["cloned_len"], json!(2));
    assert_eq!(compiled.document["lone"], json!("\u{FFFD}"));

    assert!(compiled.logs.iter().any(|l| {
        l.level == verve_compiler::StageLogLevel::Warning
            && l.message.contains("Error: warn-err")
            && l.message.contains("/foo/gi")
    }));
    assert!(compiled.logs.iter().any(|l| {
        l.level == verve_compiler::StageLogLevel::Error && l.message.contains("fatal-msg")
    }));

    // 4. Console byte budget caps huge log floods without OOM.
    let flood_out = engine
        .eval_override(
            "function main(c) { const big = 'A'.repeat(100000); for (let i = 0; i < 100; i++) console.log(big); return c; }",
            json!({}),
            "p",
            SandboxLimits::default(),
        )
        .expect("console flood must be capped safely");
    let total_bytes: usize = flood_out.console_logs.iter().map(String::len).sum();
    assert!(total_bytes <= verve_compiler::MAX_SCRIPT_LOG_TOTAL_BYTES);
    assert!(
        flood_out
            .console_logs
            .iter()
            .all(|line| line.len() <= verve_compiler::MAX_SCRIPT_LOG_LINE_BYTES)
    );
}

#[test]
fn runtime_injection_hardens_controller_auth_listeners_sniffer_tun_and_dns() {
    let raw_profile = r#"
external-controller-tls: 0.0.0.0:9443
external-doh-server: /dns-query
external-ui: ui
external-ui-url: https://evil.example/ui.zip
external-ui-name: evil-ui
authentication:
  - user:pass
listeners:
  - name: clash-mixed
    type: mixed
    port: 7897
  - name: extra-socks
    type: socks
    port: 10888
tun: "malformed-string"
rules:
  - MATCH,DIRECT
"#;

    let mut ctx = base_context();
    ctx.quick_rules = vec![
        "  domain , ok.example , DIRECT ".into(),
        "MATCH,DIRECT".into(),
        "MALFORMED".into(),
    ];
    ctx.runtime.dns.sniffer_enabled = true;
    ctx.runtime.dns.enabled = true;
    ctx.runtime.dns.mode = "yaml".into();
    ctx.runtime.dns.raw_yaml = "respect-rules: true\nhosts:\n  box.lan: 10.0.0.2\n".into();

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &ctx)
        .expect("hardened runtime injection must compile");
    let doc = &compiled.document;

    for stripped in [
        "external-controller-tls",
        "external-doh-server",
        "external-ui",
        "external-ui-url",
        "external-ui-name",
        "tun",
    ] {
        assert!(doc.get(stripped).is_none(), "`{stripped}` must be stripped");
    }
    assert_eq!(doc["skip-auth-prefixes"], json!(["127.0.0.1/8", "::1/128"]));
    assert_eq!(doc["listeners"].as_array().unwrap().len(), 1);
    assert_eq!(doc["listeners"][0]["name"], json!("extra-socks"));
    assert_eq!(doc["sniffer"]["enable"], json!(true));
    assert_eq!(doc["hosts"]["box.lan"], json!("10.0.0.2"));
    assert!(doc["dns"].get("hosts").is_none());
    assert!(
        !doc["dns"]["proxy-server-nameserver"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // QuickRulesStage normalized valid rule and ignored MATCH + malformed.
    assert_eq!(
        doc["rules"],
        json!(["DOMAIN,ok.example,DIRECT", "MATCH,DIRECT"])
    );

    // TUN fake-ip-filter whitelist mode must NEVER have blacklist defaults injected!
    let whitelist_profile = r#"
dns:
  enable: true
  enhanced-mode: fake-ip
  fake-ip-filter-mode: whitelist
  fake-ip-filter:
    - "+.only-this.example"
rules:
  - MATCH,DIRECT
"#;
    let mut tun_ctx = base_context();
    tun_ctx.runtime.tun_enabled = true;
    tun_ctx.runtime.tun.auto_detect_interface = Some(false);
    tun_ctx.runtime.tun.exclude_interface = vec!["Tailscale".into()];
    let compiled_wl = CompilerPipeline::default()
        .compile_to_yaml(whitelist_profile, &tun_ctx)
        .expect("whitelist fake-ip-filter under TUN must compile");
    assert_eq!(
        compiled_wl.document["dns"]["fake-ip-filter"],
        json!(["+.only-this.example"])
    );
    assert_eq!(
        compiled_wl.document["tun"]["auto-detect-interface"],
        json!(false)
    );
    assert_eq!(
        compiled_wl.document["tun"]["exclude-interface"],
        json!(["Tailscale"])
    );

    // Blacklist/default mode merges missing NCSI defaults into subscription's fake-ip-filter.
    let partial_bl_profile = r#"
dns:
  enable: true
  enhanced-mode: fake-ip
  fake-ip-filter:
    - "+.custom.lan"
rules:
  - MATCH,DIRECT
"#;
    let compiled_bl = CompilerPipeline::default()
        .compile_to_yaml(partial_bl_profile, &tun_ctx)
        .expect("blacklist fake-ip-filter under TUN must compile");
    let bl_filters = compiled_bl.document["dns"]["fake-ip-filter"]
        .as_array()
        .unwrap();
    assert!(bl_filters.iter().any(|v| v == "+.custom.lan"));
    assert!(bl_filters.iter().any(|v| v == "dns.msftncsi.com"));
}

#[test]
fn normalize_breaks_cycles_deduplicates_checks_rule_set_dialer_and_provider_traversal() {
    let raw_profile = r#"
proxies:
  - "not-an-object"
  - name: DIRECT
    type: ss
  - name: n1
    type: ss
    dialer-proxy: missing-dialer
  - name: n1
    type: vless
proxy-providers:
  bad-prov:
    type: file
    path: ../../etc/passwd
rule-providers:
  good-rules:
    type: file
    path: ./rules/good.yaml
proxy-groups:
  - name: A
    type: select
    proxies: [B]
  - name: B
    type: select
    proxies: [A]
  - name: EmptyIncludeAllProxies
    type: select
    include-all-proxies: true
rules:
  - 12345
  - RULE-SET,missing-rules,A
  - RULE-SET,good-rules,A
  - PROCESS-PATH,C:\Users\Doe, John\app.exe,A
  - MATCH,MissingGroup
"#;

    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &base_context())
        .expect("normalization must repair cycles, duplicates, and dangling refs");
    let doc = &compiled.document;

    // Duplicate n1 and builtin DIRECT proxy removed; dangling dialer-proxy stripped.
    let proxies = doc["proxies"].as_array().unwrap();
    assert_eq!(proxies.len(), 1);
    assert_eq!(proxies[0]["name"], json!("n1"));
    assert!(proxies[0].get("dialer-proxy").is_none());

    // Cycle A -> B -> A broken and emptied group receives DIRECT fallback.
    let groups = doc["proxy-groups"].as_array().unwrap();
    let group_b = groups.iter().find(|g| g["name"] == json!("B")).unwrap();
    assert_eq!(group_b["proxies"], json!(["DIRECT"]));

    // RULE-SET missing-rules dropped, good-rules & comma PROCESS-PATH kept, MATCH rewritten to DIRECT.
    assert_eq!(
        doc["rules"],
        json!([
            "RULE-SET,good-rules,A",
            "PROCESS-PATH,C:\\Users\\Doe, John\\app.exe,A",
            "MATCH,DIRECT"
        ])
    );

    // Path traversal warning emitted for proxy-providers.bad-prov.
    assert!(
        compiled
            .logs
            .iter()
            .any(|l| l.message.contains("path-traversal"))
    );
}

#[test]
fn trial_stage_canonicalizes_list_item_json_key_order() {
    let pipeline = CompilerPipeline::new(Arc::new(QuickJsScriptEngine));
    let raw_profile = r#"
proxies:
  - name: n1
    type: ss
    server: 1.1.1.1
    port: 443
rules:
  - MATCH,DIRECT
"#;
    let mut ctx = base_context();
    ctx.profile_script = Some(
        r#"
        function main(config) {
            // Reconstruct the exact same proxy object with reversed key order + add a second proxy.
            const p = config.proxies[0];
            config.proxies = [
                { port: p.port, server: p.server, type: p.type, name: p.name },
                { name: "n2", type: "vless", server: "2.2.2.2", port: 443 }
            ];
            return config;
        }
        "#
        .into(),
    );
    let trial = pipeline
        .trial_stage(raw_profile, &ctx, "profile-script")
        .expect("trial stage must succeed");
    let proxies_change = trial
        .changes
        .iter()
        .find(|c| c.key == "proxies")
        .expect("proxies change recorded");
    assert_eq!(
        proxies_change.delta,
        Some(verve_compiler::ItemDelta {
            added: 1,
            removed: 0,
            changed: 0
        })
    );
}

#[test]
fn normalize_stage_wraps_scalar_hysteria_alpn_into_list() {
    let raw_profile = r#"
proxies:
  - name: hy-legacy
    type: hysteria
    server: 1.1.1.1
    port: 443
    alpn: h3
  - name: hy-array
    type: hysteria
    server: 2.2.2.2
    port: 443
    alpn:
      - h3
  - name: vless-node
    type: vless
    server: 3.3.3.3
    port: 443
    alpn: h2
proxy-groups:
  - name: Proxy
    type: select
    proxies:
      - hy-legacy
      - hy-array
      - vless-node
rules:
  - MATCH,Proxy
"#;
    let compiled = CompilerPipeline::default()
        .compile_to_yaml(raw_profile, &base_context())
        .expect("hysteria scalar alpn must normalize cleanly");
    let proxies = compiled.document["proxies"]
        .as_array()
        .expect("proxies array");
    assert_eq!(proxies[0]["alpn"], json!(["h3"]));
    assert_eq!(proxies[1]["alpn"], json!(["h3"]));
    assert_eq!(proxies[2]["alpn"], json!("h2"));
    assert!(
        compiled.logs.iter().any(|log| {
            log.stage == "normalize"
                && log.level == verve_compiler::StageLogLevel::Warning
                && log.message.contains("hy-legacy")
                && log.message.contains("alpn")
        }),
        "expected normalize warning for hy-legacy scalar alpn: {:?}",
        compiled.logs
    );
}

#[test]
fn quickjs_handles_20k_rules_subscription_without_oom_under_default_limits() {
    let engine = QuickJsScriptEngine;
    assert_eq!(
        SandboxLimits::default().memory_limit_bytes,
        64 * 1024 * 1024
    );

    let rules: Vec<serde_json::Value> = (0..20_000)
        .map(|i| json!(format!("DOMAIN-SUFFIX,service-{i:05}.example.com,Proxy")))
        .collect();
    let config = json!({
        "proxies": [
            {"name": "node-1", "type": "ss", "server": "1.2.3.4", "port": 443}
        ],
        "proxy-groups": [
            {"name": "Proxy", "type": "select", "proxies": ["node-1", "DIRECT"]}
        ],
        "rules": rules,
    });

    let script = r#"
        function main(config) {
            config.rules.unshift("DOMAIN,first.example.com,DIRECT");
            config.rules.push("MATCH,Proxy");
            return config;
        }
    "#;
    let out = engine
        .eval_override(script, config, "large-20k", SandboxLimits::default())
        .expect("20k-rule subscription must evaluate without hitting memory limit");
    let out_rules = out.config["rules"].as_array().expect("rules array");
    assert_eq!(out_rules.len(), 20_002);
    assert_eq!(out_rules[0], json!("DOMAIN,first.example.com,DIRECT"));
    assert_eq!(out_rules[20_001], json!("MATCH,Proxy"));
}

#[test]
fn quickjs_supports_commonjs_exports_and_guides_cfw_parse_migration() {
    let engine = QuickJsScriptEngine;

    // 1. `module.exports = function(config, profileName) { ... }`
    let out_fn = engine
        .eval_override(
            "module.exports = function(config, name) { config.via = 'fn:' + name; return config; };",
            json!({}),
            "sub-a",
            SandboxLimits::default(),
        )
        .expect("module.exports function must execute");
    assert_eq!(out_fn.config["via"], json!("fn:sub-a"));

    // 2. `module.exports = { main }`
    let out_obj = engine
        .eval_override(
            "module.exports = { main(config, name) { config.via = 'obj:' + name; return config; } };",
            json!({}),
            "sub-b",
            SandboxLimits::default(),
        )
        .expect("module.exports.main must execute");
    assert_eq!(out_obj.config["via"], json!("obj:sub-b"));

    // 3. `exports.main = ...`
    let out_exports = engine
        .eval_override(
            "exports.main = (config, name) => { config.via = 'exports:' + name; return config; };",
            json!({}),
            "sub-c",
            SandboxLimits::default(),
        )
        .expect("exports.main must execute");
    assert_eq!(out_exports.config["via"], json!("exports:sub-c"));

    // 4. Priority: `globalThis.main` > `module.exports` (fn) > `module.exports.main`
    let out_priority = engine
        .eval_override(
            "module.exports = (c) => { c.src = 'module'; return c; }; function main(c) { c.src = 'global'; return c; }",
            json!({}),
            "sub-d",
            SandboxLimits::default(),
        )
        .expect("global main must take precedence");
    assert_eq!(out_priority.config["src"], json!("global"));

    // 5. Clash for Windows `module.exports.parse` returns an explicit migration hint.
    let err_cfw = engine
        .eval_override(
            "module.exports.parse = (raw, { yaml }) => raw;",
            json!({}),
            "cfw",
            SandboxLimits::default(),
        )
        .expect_err("CFW module.exports.parse must return migration error");
    assert!(
        err_cfw.message.contains("module.exports.parse")
            && err_cfw.message.contains("main(config, profileName)"),
        "expected CFW migration guidance, got: {}",
        err_cfw.message
    );
}

#[test]
fn quickjs_console_extended_methods_performance_url_can_parse_text_decoder_and_surrogates() {
    let engine = QuickJsScriptEngine;

    let script = r#"
        function main(config) {
            const t0 = performance.now();
            console.dir({ a: 1, b: [2, 3] });
            console.table([
                { name: "hk-01", type: "ss", latency: 42 },
                { name: "jp-01", type: "vless", latency: 68 }
            ], ["name", "latency"]);
            console.assert(true, "must-not-appear");
            console.assert(1, "truthy-must-not-appear");
            console.assert(false, "check-failed", 404);
            console.group("outer");
            console.log("inside-outer");
            console.groupCollapsed("inner");
            console.log("inside-inner");
            console.groupEnd();
            console.groupEnd();
            console.log("after-groups");
            console.time("step");
            let acc = 0;
            for (let i = 0; i < 1000; i++) acc += i;
            console.timeEnd("step");
            console.timeEnd("missing-timer");
            const t1 = performance.now();

            config.perf_ok = typeof t0 === "number" && t0 >= 0 && t1 >= t0;
            config.can_parse_valid = URL.canParse("https://example.com/path?a=1");
            config.can_parse_rel = URL.canParse("/rel", "https://example.com/dir/");
            config.can_parse_invalid = URL.canParse("not a url");
            config.can_parse_bad_base = URL.canParse("/rel", "bad-base");

            const td = new TextDecoder();
            config.td_valid = td.decode(new TextEncoder().encode("你好🚀"));
            config.td_bad_cont = td.decode(new Uint8Array([0xC2, 0x41]));
            config.td_overlong = td.decode(new Uint8Array([0xC0, 0xAF]));
            config.td_surrogate = td.decode(new Uint8Array([0xED, 0xA0, 0x80]));
            config.td_3byte_cut = td.decode(new Uint8Array([0xE2, 0x82, 0x41]));
            config.td_out_of_range = td.decode(new Uint8Array([0xF4, 0x90, 0x80, 0x80]));

            // Valid surrogate pair survives intact; lone high/low surrogates become U+FFFD;
            // literal `\\ud800` stays untouched.
            config.emoji = "🚀";
            config.lone_hi = "🚀".slice(0, 1);
            config.lone_lo = "🚀".slice(1, 2);
            config.literal_escape = "\\ud800";
            config["k_" + "🚀".slice(0, 1)] = "ok";

            // Blocked sandbox globals must remain genuinely `undefined`.
            config.typeof_fetch = typeof fetch;
            config.typeof_require = typeof require;
            config.typeof_set_timeout = typeof setTimeout;
            config.typeof_xhr = typeof XMLHttpRequest;
            config.acc = acc;
            return config;
        }
    "#;

    let out = engine
        .eval_override(script, json!({}), "compat", SandboxLimits::default())
        .expect("extended sandbox compat script must succeed");

    assert_eq!(out.config["perf_ok"], json!(true));
    assert_eq!(out.config["can_parse_valid"], json!(true));
    assert_eq!(out.config["can_parse_rel"], json!(true));
    assert_eq!(out.config["can_parse_invalid"], json!(false));
    assert_eq!(out.config["can_parse_bad_base"], json!(false));

    assert_eq!(out.config["td_valid"], json!("你好🚀"));
    assert_eq!(out.config["td_bad_cont"], json!("\u{FFFD}A"));
    assert_eq!(out.config["td_overlong"], json!("\u{FFFD}\u{FFFD}"));
    assert_eq!(
        out.config["td_surrogate"],
        json!("\u{FFFD}\u{FFFD}\u{FFFD}")
    );
    assert_eq!(out.config["td_3byte_cut"], json!("\u{FFFD}A"));
    assert_eq!(
        out.config["td_out_of_range"],
        json!("\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}")
    );

    assert_eq!(out.config["emoji"], json!("🚀"));
    assert_eq!(out.config["lone_hi"], json!("\u{FFFD}"));
    assert_eq!(out.config["lone_lo"], json!("\u{FFFD}"));
    assert_eq!(out.config["literal_escape"], json!("\\ud800"));
    assert_eq!(out.config["k_\u{FFFD}"], json!("ok"));

    assert_eq!(out.config["typeof_fetch"], json!("undefined"));
    assert_eq!(out.config["typeof_require"], json!("undefined"));
    assert_eq!(out.config["typeof_set_timeout"], json!("undefined"));
    assert_eq!(out.config["typeof_xhr"], json!("undefined"));

    assert!(
        out.console_logs
            .iter()
            .any(|l| l.contains(r#"{"a":1,"b":[2,3]}"#))
    );
    assert!(
        out.console_logs
            .iter()
            .any(|l| l.contains("(index) | name | latency") && l.contains("hk-01 | 42"))
    );
    assert!(
        !out.console_logs
            .iter()
            .any(|l| l.contains("must-not-appear") || l.contains("truthy-must-not-appear"))
    );
    assert!(
        out.console_logs
            .iter()
            .any(|l| l == "[error] Assertion failed: check-failed 404")
    );
    assert!(out.console_logs.iter().any(|l| l == "outer"));
    assert!(out.console_logs.iter().any(|l| l == "  inside-outer"));
    assert!(out.console_logs.iter().any(|l| l == "  inner"));
    assert!(out.console_logs.iter().any(|l| l == "    inside-inner"));
    assert!(out.console_logs.iter().any(|l| l == "after-groups"));
    assert!(
        out.console_logs
            .iter()
            .any(|l| l.starts_with("step: ") && l.ends_with("ms"))
    );
    assert!(
        out.console_logs
            .iter()
            .any(|l| l == "[warn] Timer 'missing-timer' does not exist")
    );
}

#[test]
fn quickjs_blocked_globals_enrich_reference_errors_without_breaking_typeof() {
    let engine = QuickJsScriptEngine;

    for (call, expected_hint) in [
        ("fetch('https://example.com')", "network APIs"),
        ("new XMLHttpRequest()", "network APIs"),
        ("require('fs')", "module imports"),
        ("setTimeout(() => {}, 10)", "timers"),
    ] {
        let script = format!("function main(c) {{ {call}; return c; }}");
        let err = engine
            .eval_override(&script, json!({}), "p", SandboxLimits::default())
            .expect_err("blocked global must throw ReferenceError");
        assert!(
            err.message.contains("ReferenceError") && err.message.contains(expected_hint),
            "expected ReferenceError with `{expected_hint}` hint for `{call}`, got: {}",
            err.message
        );
    }
}

#[test]
fn sniffer_three_state_and_find_process_mode_authority_rules() {
    use verve_config::{DEFAULT_SNIFFER_SKIP_DOMAINS, SnifferMode};

    let pipeline = CompilerPipeline::default();
    let plain_profile = "proxies: []\nrules:\n  - MATCH,DIRECT\n";

    // 1. Default `Auto` injects safe sniffer defaults when absent, plus `find-process-mode: strict`.
    let ctx_auto = base_context();
    let compiled_auto = pipeline
        .compile_to_yaml(plain_profile, &ctx_auto)
        .expect("auto compiles");
    let doc = &compiled_auto.document;
    assert_eq!(doc["find-process-mode"], json!("strict"));
    assert_eq!(doc["sniffer"]["enable"], json!(true));
    assert_eq!(doc["sniffer"]["force-dns-mapping"], json!(true));
    assert_eq!(doc["sniffer"]["parse-pure-ip"], json!(true));
    assert_eq!(doc["sniffer"]["override-destination"], json!(true));
    assert_eq!(
        doc["sniffer"]["skip-domain"],
        json!(DEFAULT_SNIFFER_SKIP_DOMAINS)
    );

    // 2. Under `Auto`, an override declaring `sniffer` (even `enable: false`) is respected without
    //    emitting an ignored-change warning for `sniffer.enable`.
    let mut ctx_auto_override = base_context();
    ctx_auto_override.runtime.sniffer_mode = Some(SnifferMode::Auto);
    ctx_auto_override.profile_merge_yaml = Some(
        "sniffer:\n  enable: false\n  skip-domain:\n    - custom.lan\nfind-process-mode: off\n"
            .into(),
    );
    let report_auto = pipeline.compile_report(plain_profile, &ctx_auto_override);
    assert!(report_auto.diagnostics.is_empty());
    assert!(
        !report_auto
            .logs
            .iter()
            .any(|l| l.message.contains("sniffer.enable")),
        "auto mode must not lock sniffer.enable: {:?}",
        report_auto.logs
    );
    assert!(
        report_auto
            .logs
            .iter()
            .any(|l| l.message.contains("ignored change to `find-process-mode`")),
        "find-process-mode must be in ALWAYS_PROTECTED: {:?}",
        report_auto.logs
    );
    let yaml_auto: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(report_auto.yaml.as_deref().unwrap()).unwrap();
    assert_eq!(yaml_auto["sniffer"]["enable"].as_bool(), Some(false));
    assert_eq!(yaml_auto["find-process-mode"].as_str(), Some("strict"));

    // 3. Under `On`, forces `sniffer.enable = true`, preserves custom sub-keys, fills missing
    //    sub-keys, and warns when an override tries to change `sniffer.enable`.
    let mut ctx_on = base_context();
    ctx_on.runtime.sniffer_mode = Some(SnifferMode::On);
    ctx_on.runtime.find_process_mode = "always".into();
    ctx_on.profile_merge_yaml =
        Some("sniffer:\n  enable: false\n  skip-domain:\n    - custom.lan\n".into());
    let report_on = pipeline.compile_report(plain_profile, &ctx_on);
    assert!(
        report_on
            .logs
            .iter()
            .any(|l| l.message.contains("ignored change to `sniffer.enable`")),
        "on mode must lock sniffer.enable: {:?}",
        report_on.logs
    );
    let yaml_on: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(report_on.yaml.as_deref().unwrap()).unwrap();
    assert_eq!(yaml_on["sniffer"]["enable"].as_bool(), Some(true));
    assert_eq!(
        yaml_on["sniffer"]["force-dns-mapping"].as_bool(),
        Some(true)
    );
    assert_eq!(
        yaml_on["sniffer"]["skip-domain"][0].as_str(),
        Some("custom.lan")
    );
    assert_eq!(yaml_on["find-process-mode"].as_str(), Some("always"));

    // 4. Under `Off`, forces `sniffer.enable = false` and warns when an override enables it.
    let mut ctx_off = base_context();
    ctx_off.runtime.sniffer_mode = Some(SnifferMode::Off);
    ctx_off.runtime.find_process_mode = "off".into();
    ctx_off.profile_merge_yaml = Some("sniffer:\n  enable: true\n".into());
    let report_off = pipeline.compile_report(plain_profile, &ctx_off);
    assert!(
        report_off
            .logs
            .iter()
            .any(|l| l.message.contains("ignored change to `sniffer.enable`")),
        "off mode must lock sniffer.enable: {:?}",
        report_off.logs
    );
    let yaml_off: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(report_off.yaml.as_deref().unwrap()).unwrap();
    assert_eq!(yaml_off["sniffer"]["enable"].as_bool(), Some(false));
    assert_eq!(yaml_off["find-process-mode"].as_str(), Some("off"));
}

#[test]
fn authority_matrix_dns_form_yaml_hosts_bind_address_tun_and_trial_impact() {
    use verve_compiler::{AuthorityImpact, AuthorityOwner, ValueShape};

    let pipeline = CompilerPipeline::new(Arc::new(QuickJsScriptEngine));
    let raw_profile = "\
mixed-port: 7890
rules:
  - MATCH,DIRECT
";

    // 1. Curated DNS Form mode: deep-merged `dns.prefer-h3`, `dns.cache-algorithm`, and
    //    unrelated `hosts.other.lan` are preserved (zero false positives), while form-overwritten
    //    `dns.nameserver` and configured `hosts.corp.internal` report structured `IgnoredFieldChange`
    //    and `AuthorityImpact::Partial`.
    let mut ctx_form = base_context();
    ctx_form.runtime.dns.enabled = true;
    ctx_form.runtime.dns.mode = "form".into();
    ctx_form
        .runtime
        .dns
        .hosts
        .insert("corp.internal".into(), "10.0.0.10".into());
    ctx_form.profile_merge_yaml = Some(
        "\
dns:
  prefer-h3: true
  cache-algorithm: arc
  nameserver:
    - 8.8.8.8
hosts:
  corp.internal: 10.0.0.99
  other.lan: 192.168.1.20
"
        .into(),
    );

    let report_form = pipeline.compile_report(raw_profile, &ctx_form);
    assert!(report_form.diagnostics.is_empty());
    let paths: Vec<&str> = report_form
        .ignored_changes
        .iter()
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(paths, ["dns.nameserver", "hosts.corp.internal"]);
    assert_eq!(report_form.ignored_changes[0].owner, AuthorityOwner::Dns);
    assert_eq!(report_form.ignored_changes[0].line, Some(4));
    assert_eq!(report_form.ignored_changes[1].owner, AuthorityOwner::Dns);
    assert_eq!(report_form.ignored_changes[1].line, Some(7));
    assert_eq!(
        report_form.ignored_changes[1].effective,
        Some(ValueShape::Scalar("10.0.0.10".into()))
    );

    let trial_form = pipeline
        .trial_stage(raw_profile, &ctx_form, "profile-merge")
        .expect("form trial");
    let dns_change = trial_form
        .changes
        .iter()
        .find(|c| c.key == "dns")
        .expect("dns change");
    assert_eq!(dns_change.authority_impact, AuthorityImpact::Partial);
    assert_eq!(dns_change.ignored_paths, vec!["dns.nameserver"]);
    let hosts_change = trial_form
        .changes
        .iter()
        .find(|c| c.key == "hosts")
        .expect("hosts change");
    assert_eq!(hosts_change.authority_impact, AuthorityImpact::Partial);
    assert_eq!(hosts_change.ignored_paths, vec!["hosts.corp.internal"]);

    // 2. Raw DNS YAML mode: `dns.prefer-h3` IS overwritten; `hosts.*` is ONLY protected when
    //    `raw_yaml` defines top-level `hosts:`.
    let mut ctx_yaml = base_context();
    ctx_yaml.runtime.dns.enabled = true;
    ctx_yaml.runtime.dns.mode = "yaml".into();
    ctx_yaml.runtime.dns.raw_yaml = "dns:\n  enable: true\n  nameserver:\n    - 1.1.1.1\n".into();
    ctx_yaml.profile_merge_yaml = Some(
        "\
dns:
  prefer-h3: true
hosts:
  other.lan: 192.168.1.20
"
        .into(),
    );
    let report_yaml_no_hosts = pipeline.compile_report(raw_profile, &ctx_yaml);
    let yaml_paths: Vec<&str> = report_yaml_no_hosts
        .ignored_changes
        .iter()
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(yaml_paths, ["dns.prefer-h3"]);

    ctx_yaml.runtime.dns.raw_yaml = "dns:\n  enable: true\nhosts:\n  api.local: 127.0.0.1\n".into();
    let report_yaml_with_hosts = pipeline.compile_report(raw_profile, &ctx_yaml);
    let yaml_paths2: Vec<&str> = report_yaml_with_hosts
        .ignored_changes
        .iter()
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(yaml_paths2, ["dns.prefer-h3", "hosts.other.lan"]);

    // 3. `bind-address` (allow_lan == false) & `dns.enhanced-mode` (tun_enabled && !dns.enabled)
    let mut ctx_tun = base_context();
    ctx_tun.runtime.allow_lan = false;
    ctx_tun.runtime.tun_enabled = true;
    ctx_tun.runtime.dns.enabled = false;
    ctx_tun.profile_script = Some(
        "\
function main(config) {
  config['bind-address'] = '*';
  config.dns = { 'enhanced-mode': 'normal' };
  config['mixed-port'] = 9999;
  return config;
}
"
        .into(),
    );
    let trial_tun = pipeline
        .trial_stage(raw_profile, &ctx_tun, "profile-script")
        .expect("script trial");
    let tun_paths: Vec<&str> = trial_tun
        .ignored_changes
        .iter()
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(
        tun_paths,
        ["mixed-port", "bind-address", "dns.enhanced-mode"]
    );
    assert_eq!(trial_tun.ignored_changes[0].line, Some(4));
    assert_eq!(trial_tun.ignored_changes[1].line, Some(2));
    assert_eq!(
        trial_tun.ignored_changes[1].effective,
        Some(ValueShape::Scalar("127.0.0.1".into()))
    );
    assert_eq!(trial_tun.ignored_changes[2].line, Some(3));
    assert_eq!(trial_tun.ignored_changes[2].owner, AuthorityOwner::Tun);
    assert_eq!(
        trial_tun.ignored_changes[2].effective,
        Some(ValueShape::Scalar("fake-ip".into()))
    );
    let port_change = trial_tun
        .changes
        .iter()
        .find(|c| c.key == "mixed-port")
        .expect("mixed-port change");
    assert_eq!(port_change.authority_impact, AuthorityImpact::Full);
}

#[test]
fn remote_inbound_grant_is_checked_against_each_candidate_before_user_overrides() {
    use verve_compiler::{InboundPolicy, InboundScope};
    let raw = "listeners: [{name: source, type: http, port: 18001}]\ntunnels: ['tcp,127.0.0.1:18002,localhost:18003,DIRECT']\nrules: [\"MATCH,DIRECT\"]\n";
    let compiler = CompilerPipeline::default();
    let mut ctx = base_context();
    assert!(
        compiler
            .compile_to_yaml(raw, &ctx)
            .unwrap()
            .document
            .get("listeners")
            .is_some()
    );
    ctx.inbound_policy = InboundPolicy::Remote { approved: None };
    let filtered = compiler.compile_to_yaml(raw, &ctx).unwrap();
    assert!(filtered.document.get("listeners").is_none());
    assert!(filtered.document.get("tunnels").is_none());
    assert!(
        filtered
            .logs
            .iter()
            .any(|log| log.stage == "inbound-policy")
    );
    assert!(!format!("{:?}", filtered.logs).contains("18001"));
    ctx.inbound_policy = InboundPolicy::Remote {
        approved: Some(InboundScope::inspect(raw).unwrap().unwrap().digest),
    };
    let allowed = compiler.compile_to_yaml(raw, &ctx).unwrap();
    assert_eq!(allowed.document["listeners"][0]["name"], "source");
    let changed = raw.replace("18001", "28001");
    assert!(
        compiler
            .compile_to_yaml(&changed, &ctx)
            .unwrap()
            .document
            .get("listeners")
            .is_none()
    );
    ctx.global_merge_yaml = Some("listeners: [{name: user, type: http, port: 18004}]".into());
    assert_eq!(
        compiler.compile_to_yaml(&changed, &ctx).unwrap().document["listeners"][0]["name"],
        "user"
    );
}

#[test]
fn composed_nodes_survive_normalization_and_base_overrides() {
    use verve_compiler::composition::{NodeSelection, NodeSource, compose_nodes};
    let base =
        "proxy-groups: [{name: Work, type: select, proxies: [DIRECT]}]\nrules: ['MATCH,Work']";
    let source = NodeSource {
        profile_id: "subscription".into(),
        all_nodes: None,
        providers: vec![],
        nodes: vec![NodeSelection {
            name: "node".into(),
            alias: Some("alias".into()),
            groups: vec!["Work".into()],
        }],
    };
    let candidate = compose_nodes("base", base, &[source], |_| {
        Some("proxies: [{name: node, type: direct}]")
    })
    .unwrap();
    let mut ctx = base_context();
    ctx.quick_rules = vec!["DOMAIN,local.example,alias".into()];
    let compiled = CompilerPipeline::default()
        .compile_to_yaml(&candidate.yaml, &ctx)
        .unwrap();
    let out: serde_json::Value = serde_yaml_ng::from_str(&compiled.yaml).unwrap();
    assert_eq!(
        out["proxy-groups"][0]["proxies"],
        serde_json::json!(["DIRECT", "alias"])
    );
    assert_eq!(
        out["rules"],
        serde_json::json!(["DOMAIN,local.example,alias", "MATCH,Work"])
    );
}

#[test]
fn static_dialer_loop_stops_before_preflight_and_preserves_recovery_files() {
    let dir = tempfile::tempdir().unwrap();
    let active = dir.path().join("active.yaml");
    let backup = dir.path().join("last_known_good.yaml");
    std::fs::write(&active, "mixed-port: 7890").unwrap();
    std::fs::write(&backup, "mixed-port: 7891").unwrap();
    let mut ctx = base_context();
    ctx.profile_merge_yaml = Some("proxies: [{name: prefix, dialer-proxy: A}, {name: A, dialer-proxy: B}, {name: B, dialer-proxy: A}]".into());
    let err = block_on(CompilerPipeline::default().compile_and_commit(
        "rules: [MATCH]",
        &ctx,
        dir.path(),
        |_| async { panic!("unexpected preflight") },
    ))
    .unwrap_err();
    assert_eq!(err.stage, "normalize");
    assert_eq!(err.message, "dialer-proxy cycle: A -> B -> A");
    assert_eq!(std::fs::read_to_string(active).unwrap(), "mixed-port: 7890");
    assert_eq!(std::fs::read_to_string(backup).unwrap(), "mixed-port: 7891");
}

#[test]
fn static_dialer_checks_stop_at_groups_and_reject_self_references() {
    let pipeline = CompilerPipeline::default();
    let ctx = base_context();
    let err = pipeline
        .compile_to_yaml("proxies: [{name: A, dialer-proxy: A}]", &ctx)
        .unwrap_err();
    assert_eq!(err.message, "dialer-proxy cycle: A -> A");
    pipeline.compile_to_yaml(
        "proxies: [{name: A, dialer-proxy: G}, {name: B, dialer-proxy: G}]\nproxy-groups: [{name: G, type: select, proxies: [DIRECT, A]}]",
        &ctx,
    ).unwrap();
}

const CHAIN_PROFILE: &str = r#"
proxies:
  - {name: A, type: socks5, server: localhost, port: 1001}
  - {name: B, type: socks5, server: localhost, port: 1002}
  - {name: C, type: socks5, server: localhost, port: 1003, udp: true}
proxy-groups:
  - {name: Auto, type: select, include-all: true, exclude-filter: old}
  - {name: Explicit, type: select, proxies: ['Path+'], include-all-proxies: true}
x-verve-chains:
  - {name: 'Path+', hops: [A,B,C]}
rules:
  - MATCH,Path+
"#;

#[test]
fn compiled_chains_use_post_override_nodes_without_changing_membership() {
    let pipeline = CompilerPipeline::new(Arc::new(QuickJsScriptEngine));
    let mut ctx = base_context();
    let doc = pipeline
        .compile_to_yaml(CHAIN_PROFILE, &ctx)
        .unwrap()
        .document;
    assert!(doc.get("x-verve-chains").is_none());
    let nodes = doc["proxies"].as_array().unwrap();
    assert_eq!(nodes.len(), 6);
    assert!(nodes[..3].iter().all(|n| n.get("dialer-proxy").is_none()));
    assert_eq!(nodes[5]["name"], "Path+");
    assert_eq!(nodes[5]["udp"], true);
    assert_eq!(nodes[5]["dialer-proxy"], nodes[4]["name"]);
    assert_eq!(nodes[4]["dialer-proxy"], nodes[3]["name"]);
    assert!(nodes[3].get("dialer-proxy").is_none());
    let groups = &doc["proxy-groups"];
    let auto = groups[0]["exclude-filter"].as_str().unwrap();
    assert!(auto.starts_with("old\u{60}^(?:") && auto.contains("Path\\+"));
    assert!(auto.contains(nodes[3]["name"].as_str().unwrap()));
    assert!(
        !groups[1]["exclude-filter"]
            .as_str()
            .unwrap()
            .contains("Path")
    );
    assert_eq!(groups[1]["proxies"][0], "Path+");
    assert_eq!(groups[2]["name"], "GLOBAL");
    assert!(!groups[2]["proxies"].to_string().contains("__verve_"));
    assert_eq!(doc["rules"][0], "MATCH,Path+");
    ctx.profile_script =
        Some("function main(config) { config.proxies[1].port=2222; return config; }".into());
    let updated = pipeline
        .compile_to_yaml(CHAIN_PROFILE, &ctx)
        .unwrap()
        .document;
    assert_eq!(updated["proxies"][4]["name"], nodes[4]["name"]);
    assert_eq!(updated["proxies"][4]["port"], 2222);
}

#[test]
fn chain_sources_must_be_unambiguous_static_and_independent() {
    let pipeline = CompilerPipeline::default();
    for yaml in [
        "[A]",
        "[A,A]",
        "[A,Unknown]",
        "[A,Auto]",
        "[B,Path+]",
        "[A,B,C,A,B,C,A,B,C]",
    ] {
        let err = pipeline
            .compile_to_yaml(&CHAIN_PROFILE.replace("[A,B,C]", yaml), &base_context())
            .unwrap_err();
        assert_eq!(err.stage, "normalize");
    }
    for yaml in [
        CHAIN_PROFILE.replace("1001}", "1001, dialer-proxy: B}"),
        CHAIN_PROFILE.replace("name: B", "name: A"),
        CHAIN_PROFILE.replace("name: 'Path+'", "name: Auto"),
    ] {
        assert!(pipeline.compile_to_yaml(&yaml, &base_context()).is_err());
    }
}

#[test]
fn bounded_chains_keep_user_global_and_reject_excess_routes() {
    let pipeline = CompilerPipeline::default();
    let custom = CHAIN_PROFILE.replace("name: Explicit", "name: GLOBAL");
    let doc = pipeline
        .compile_to_yaml(&custom, &base_context())
        .unwrap()
        .document;
    assert_eq!(doc["proxy-groups"].as_array().unwrap().len(), 2);
    assert_eq!(doc["proxy-groups"][1]["proxies"][0], "Path+");
    let mut many = CHAIN_PROFILE
        .split("x-verve-chains:")
        .next()
        .unwrap()
        .to_string();
    many.push_str("x-verve-chains:\n");
    for i in 0..=verve_config::chains::MAX_CHAINS {
        use std::fmt::Write as _;
        writeln!(many, "  - {{name: Path{i}, hops: [A,B]}}").unwrap();
    }
    let err = pipeline
        .compile_to_yaml(&many, &base_context())
        .unwrap_err();
    assert!(err.message.contains("maximum"));
}

#[test]
fn report_restores_custom_and_partially_applied_overrides() {
    struct FailingOverride;
    impl verve_compiler::CompilerStage for FailingOverride {
        fn name(&self) -> &'static str {
            "profile-script"
        }

        fn is_override(&self) -> bool {
            true
        }

        fn apply(
            &self,
            _: &CompileContext,
            doc: &mut Value,
        ) -> Result<Vec<verve_compiler::StageLog>, CompileDiagnostic> {
            doc["partial"] = json!(true);
            Err(CompileDiagnostic {
                stage: String::new(),
                line: None,
                column: None,
                message: "custom override failed".into(),
            })
        }
    }

    let mut ctx = base_context();
    ctx.global_merge_yaml = Some("partial: true\nappend-rules: ['MATCH,DIRECT']".into());
    ctx.profile_merge_yaml = Some("applied: true".into());
    let pipeline = CompilerPipeline::with_stages(vec![
        Box::new(verve_compiler::GlobalMergeStage),
        Box::new(FailingOverride),
        Box::new(verve_compiler::ProfileMergeStage),
    ]);
    let raw = "rules: invalid-array";
    assert_eq!(
        pipeline.compile_to_yaml(raw, &ctx).unwrap_err().stage,
        "global-merge"
    );
    let report = pipeline.compile_report(raw, &ctx);
    assert!(report.diagnostics.is_empty());
    assert_eq!(report.skipped.len(), 2);
    assert_eq!(report.skipped[0].stage, "global-merge");
    assert_eq!(report.skipped[1].stage, "profile-script");
    let doc: Value = serde_yaml_ng::from_str(&report.yaml.unwrap()).unwrap();
    assert_eq!(doc, json!({"rules":"invalid-array","applied":true}));
}
