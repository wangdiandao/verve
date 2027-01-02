//! Deterministic, offline profiles for compiler timings and desktop import comparisons.
//! Run `cargo test -p verve-compiler --test golden measure_profiles -- --ignored --nocapture`.
//! Set `VERVE_SAMPLE_COUNT` to change the number of timed runs per size.
//! Set `VERVE_EXPORT_PROFILES` to a new directory to save both inputs and rendered YAML.

use std::fmt::Write;
use std::path::PathBuf;
use std::time::Instant;

use verve_compiler::{CompiledConfig, CompilerPipeline};

use super::base_context;

const GROUP_SIZE: usize = 100;
const SIZES: [usize; 3] = [100, 1_000, 10_000];

fn profile(nodes: usize) -> String {
    let mut yaml = String::from("proxies:\n");
    for id in 0..nodes {
        // Mixing in 10% reject outbounds keeps the largest profile below the YAML node budget.
        if id % 10 == 9 {
            writeln!(yaml, "  - {{ name: Node{id}, type: reject }}").unwrap();
            continue;
        }
        writeln!(
            yaml,
            "  - {{ name: Node{id}, type: socks5, server: 127.0.0.1, port: {} }}",
            20000 + id
        )
        .unwrap();
    }
    let groups = nodes.div_ceil(GROUP_SIZE);
    yaml.push_str("proxy-groups:\n");
    for group in 0..groups {
        writeln!(
            yaml,
            "  - name: Group{group}\n    type: select\n    proxies:"
        )
        .unwrap();
        for id in group * GROUP_SIZE..nodes.min((group + 1) * GROUP_SIZE) {
            writeln!(yaml, "      - Node{id}").unwrap();
        }
    }
    yaml.push_str("rules:\n");
    for id in 0..nodes * 10 - 1 {
        writeln!(yaml, "  - DOMAIN,host{id}.test,Group{}", id % groups).unwrap();
    }
    yaml.push_str("  - MATCH,DIRECT\n");
    yaml
}

fn check_output(output: &CompiledConfig, nodes: usize) {
    let doc = &output.document;
    let groups = nodes.div_ceil(GROUP_SIZE);
    assert_eq!(doc["proxies"].as_array().unwrap().len(), nodes);
    assert_eq!(doc["proxy-groups"].as_array().unwrap().len(), groups);
    for (id, group) in doc["proxy-groups"].as_array().unwrap().iter().enumerate() {
        let members = group["proxies"].as_array().unwrap();
        assert_eq!(members.len(), GROUP_SIZE.min(nodes - id * GROUP_SIZE));
        for (index, member) in members.iter().enumerate() {
            let node = id * GROUP_SIZE + index;
            assert_eq!(member, &doc["proxies"][node]["name"]);
            assert_eq!(member, &format!("Node{node}"));
        }
    }
    let rules = doc["rules"].as_array().unwrap();
    assert_eq!(rules.len(), nodes * 10);
    for (id, rule) in rules[..rules.len() - 1].iter().enumerate() {
        assert_eq!(rule, &format!("DOMAIN,host{id}.test,Group{}", id % groups));
    }
    assert_eq!(rules.last().unwrap(), "MATCH,DIRECT");
}

#[test]
fn small_profile_preserves_members_and_rule_order() {
    let ctx = base_context(Default::default());
    let output = CompilerPipeline::default()
        .compile_to_yaml(&profile(SIZES[0]), &ctx)
        .unwrap();
    check_output(&output, SIZES[0]);
    let rendered: serde_json::Value = serde_yaml_ng::from_str(&output.yaml).unwrap();
    assert_eq!(rendered, output.document);
}

#[test]
#[ignore = "manual compiler measurements"]
fn measure_profiles() {
    let count = std::env::var("VERVE_SAMPLE_COUNT")
        .map(|value| value.parse::<usize>().expect("invalid sample count"))
        .unwrap_or(3);
    assert!(count > 0);
    let export = std::env::var_os("VERVE_EXPORT_PROFILES").map(PathBuf::from);
    if let Some(dir) = &export {
        std::fs::create_dir(dir).expect("provide a new profile export directory");
    }
    let pipeline = CompilerPipeline::default();
    let ctx = base_context(Default::default());
    for nodes in SIZES {
        let raw = profile(nodes);
        if let Some(dir) = &export {
            std::fs::write(dir.join(format!("profile-{nodes}.yaml")), &raw).unwrap();
        }
        let expected = {
            let warmup = pipeline.compile_to_yaml(&raw, &ctx).unwrap();
            check_output(&warmup, nodes);
            warmup.yaml
        };
        if let Some(dir) = &export {
            std::fs::write(dir.join(format!("compiled-{nodes}.yaml")), &expected).unwrap();
        }
        assert_eq!(
            pipeline.compile_report(&raw, &ctx).yaml.as_ref(),
            Some(&expected)
        );
        let mut samples = Vec::new();
        let mut reports = Vec::new();
        for _ in 0..count {
            let start = Instant::now();
            let output = pipeline.compile_to_yaml(&raw, &ctx).unwrap();
            samples.push(start.elapsed().as_micros());
            assert!(
                output.yaml == expected,
                "non-deterministic render for {nodes} nodes"
            );
            drop(output);
            let start = Instant::now();
            let report = pipeline.compile_report(&raw, &ctx);
            reports.push(start.elapsed().as_micros());
            assert!(
                report.yaml.as_ref() == Some(&expected),
                "report mismatch for {nodes} nodes"
            );
        }
        println!(
            "nodes={nodes} rules={} bytes={} compile_us={samples:?} report_us={reports:?}",
            nodes * 10,
            raw.len()
        );
    }
}
