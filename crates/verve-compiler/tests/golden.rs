//! Golden tests for the compiler pipeline.
//!
//! Each case is a directory under `tests/golden/<case>/`:
//!
//! - `profile.yaml`: raw profile (required);
//! - `global.merge.yaml`, `global.script.js`, `profile.merge.yaml`, `profile.script.js`:
//!   optional overrides;
//! - `case.yaml`: optional runtime tweaks (`allow_lan`, `tun_enabled`, `mode`, `quick_rules`);
//! - `expected.yaml`: rendered output of `CompilerPipeline::compile_report` (empty when no
//!   YAML was produced);
//! - `expected-logs.json`: diagnostics, skipped overrides, and stage logs.
//!
//! Run with `VERVE_GOLDEN_BLESS=1` to rewrite the expected files from the actual output.

mod workloads;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;
use verve_compiler::{
    CompileContext, CompilerPipeline, QuickJsScriptEngine, RuntimeInjectionConfig,
    TunInjectionConfig,
};
use verve_kernel::{ControlEndpoint, LogLevel, ProxyMode};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CaseSettings {
    allow_lan: bool,
    tun_enabled: bool,
    mode: Option<String>,
    quick_rules: Vec<String>,
}

fn read(dir: &Path, name: &str) -> Option<String> {
    fs::read_to_string(dir.join(name))
        .ok()
        .map(|text| text.replace("\r\n", "\n"))
}

fn context(dir: &Path) -> CompileContext {
    let settings = read(dir, "case.yaml")
        .map(|text| serde_yaml_ng::from_str(&text).expect("case.yaml"))
        .unwrap_or_default();
    CompileContext {
        profile_merge_yaml: read(dir, "profile.merge.yaml"),
        profile_script: read(dir, "profile.script.js"),
        global_merge_yaml: read(dir, "global.merge.yaml"),
        global_script: read(dir, "global.script.js"),
        ..base_context(settings)
    }
}

fn base_context(settings: CaseSettings) -> CompileContext {
    let mode = match settings.mode.as_deref() {
        Some("global") => ProxyMode::Global,
        Some("direct") => ProxyMode::Direct,
        _ => ProxyMode::Rule,
    };
    CompileContext {
        inbound_policy: Default::default(),
        profile_name: "Demo".into(),
        profile_merge_yaml: None,
        profile_script: None,
        global_merge_yaml: None,
        global_script: None,
        quick_rules: settings.quick_rules,
        runtime: RuntimeInjectionConfig {
            mixed_port: 7897,
            allow_lan: settings.allow_lan,
            ipv6: false,
            mode,
            log_level: LogLevel::Info,
            control_endpoint: ControlEndpoint::NamedPipe(r"\\.\pipe\verve-golden".into()),
            tun_enabled: settings.tun_enabled,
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

/// Returns the actual `(expected.yaml, expected-logs.json)` contents for `dir`.
fn run_case(dir: &Path) -> (String, String) {
    let profile = read(dir, "profile.yaml").expect("profile.yaml is required");
    let pipeline = CompilerPipeline::new(Arc::new(QuickJsScriptEngine));
    let report = pipeline.compile_report(&profile, &context(dir));
    let meta = json!({
        "diagnostics": report.diagnostics,
        "skipped": report.skipped,
        "logs": report.logs,
    });
    (
        report.yaml.unwrap_or_default(),
        serde_json::to_string_pretty(&meta).expect("serialize logs") + "\n",
    )
}

#[test]
fn golden() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let bless = std::env::var_os("VERVE_GOLDEN_BLESS").is_some_and(|v| v == "1");
    let mut cases: Vec<PathBuf> = fs::read_dir(&root)
        .expect("tests/golden exists")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.is_dir())
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no cases under {}", root.display());

    let mut failures = Vec::new();
    for case in &cases {
        let name = case.file_name().unwrap_or_default().to_string_lossy();
        let (yaml, meta) = run_case(case);
        for (file, actual) in [("expected.yaml", &yaml), ("expected-logs.json", &meta)] {
            let path = case.join(file);
            if bless {
                fs::write(&path, actual).expect("write expectation");
                continue;
            }
            match fs::read_to_string(&path) {
                // Checkouts may convert line endings to CRLF.
                Ok(expected) if expected.replace("\r\n", "\n") == *actual => {}
                Ok(expected) => failures.push(format!(
                    "{name}/{file} differs\n--- expected\n{expected}\n--- actual\n{actual}"
                )),
                Err(_) => failures.push(format!(
                    "{name}/{file} is missing; run with VERVE_GOLDEN_BLESS=1"
                )),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
