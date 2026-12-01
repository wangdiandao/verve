//! Immutable layered configuration compilation pipeline (`CompilerStage`, YAML Merge, and `ScriptEngine`).

mod merge;
mod model;
mod pipeline;
mod script;
mod stages;

pub use model::{
    CommittedConfig, CompileContext, CompileDiagnostic, CompileReport, CompiledConfig,
    RuntimeInjectionConfig, StageLog, TunInjectionConfig,
};
pub use pipeline::CompilerPipeline;
pub use script::{
    NoopScriptEngine, QuickJsScriptEngine, SandboxLimits, ScriptEngine, ScriptOutput,
};
pub use stages::{
    CompilerStage, GlobalMergeStage, GlobalScriptStage, ProfileMergeStage, ProfileScriptStage,
    QuickRulesStage, RuntimeInjectionStage, insert_quick_rule_dedup, normalize_quick_rule,
};

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::path::PathBuf;
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, Waker};

    use serde_json::{Value, json};
    use verve_kernel::{ConfigDiagnostic, ControlEndpoint, LogLevel, ProxyMode};

    use super::*;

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
        // Deep merge preserves untouched keys (`enhanced-mode`) while overlaying `enable` and `ipv6`.
        assert_eq!(doc["dns"]["enable"], Value::Bool(true));
        assert_eq!(doc["dns"]["enhanced-mode"], json!("redir-host"));
        assert_eq!(doc["dns"]["ipv6"], Value::Bool(true));
        assert_eq!(doc["dns"]["fallback"], json!(["1.1.1.1"]));

        // Directive keys must be stripped from final output.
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

        // Rules order: global-prepend -> profile-prepend -> base -> profile-append -> global-append.
        let rules: Vec<&str> = doc["rules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            rules,
            vec![
                "DOMAIN,glob-pre.example,BaseGroup",
                "DOMAIN,prof-pre.example,BaseGroup",
                "DOMAIN,base.example,BaseGroup",
                "MATCH,DIRECT",
                "DOMAIN,prof-app.example,DIRECT",
                "DOMAIN,glob-app.example,DIRECT",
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
            },
            unified_delay: true,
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

        // Verify UnixSocket branch clears stale pipe field and disables tun.enable when false.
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

        // 1. First commit creates active.yaml without last_known_good.yaml.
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

        // 2. Second commit backs up v1 to last_known_good.yaml and replaces active.yaml.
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

        // 3. Failing preflight leaves active.yaml & last_known_good.yaml untouched
        //    and removes the candidate temp file.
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
    fn quickjs_engine_enforces_timeout_memory_and_error_reporting() {
        let engine = QuickJsScriptEngine;

        // 1. Infinite loop timeout interruption.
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

        // 2. Memory limit enforcement.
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

        // 3. Syntax error reports line/column.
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

        // 4. Missing global `main`.
        let missing_err = engine
            .eval_override(
                "const helper = 1;",
                json!({}),
                "p",
                SandboxLimits::default(),
            )
            .expect_err("missing main must fail");
        assert!(missing_err.message.contains("main"));

        // 5. Non-object return value (array / primitive / null).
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
        assert!(report.yaml.is_none());
        assert_eq!(report.diagnostics.len(), 1);
        assert_eq!(report.diagnostics[0].stage, "profile-script");
        assert!(report.diagnostics[0].message.contains("boom-from-script"));
        assert!(
            report
                .logs
                .iter()
                .any(|l| l.stage == "profile-script"
                    && l.message.contains("about to throw for work")),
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

        // 1. Curated form mode + unified-delay.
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

        // 2. Raw YAML mode (direct mapping without outer `dns:` key).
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

        // 3. Raw YAML mode with explicit top-level `dns:` and `hosts:` keys.
        ctx.runtime.dns.raw_yaml =
            "dns:\n  enable: true\n  nameserver:\n    - 1.1.1.1\nhosts:\n  corp.lan: 10.0.0.5\n"
                .into();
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

        // 4. Malformed raw DNS YAML emits structured diagnostic with line/column.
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

        // 1. Disabled by default: strips external-controller, secret, and external-controller-cors.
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

        // 2. Enabled with valid config: injects external-controller, secret, and CORS alongside pipe.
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

        // 3. Enabled with invalid secret emits structured CompileDiagnostic without echoing raw secret.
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

        // 4. Enabled with invalid listen_addr emits structured CompileDiagnostic.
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
}
