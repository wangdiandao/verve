use verve_config::{
    QuickRule, SyncableConfig,
    rule_library::{FragmentRef, RuleFragment},
    rule_preview::{Addition, Relation, Source},
};

fn config(lines: &[&str]) -> SyncableConfig {
    SyncableConfig {
        quick_rules: lines.iter().copied().map(QuickRule::from).collect(),
        ..Default::default()
    }
}

#[test]
fn profile_priority_and_paused_position_match_compilation() {
    let mut cfg = config(&[
        "DOMAIN-SUFFIX,example.org,REJECT",
        "DOMAIN,a.example.org,DIRECT",
        "DOMAIN,b.example.org,DIRECT",
    ]);
    cfg.active_profile_id = Some("p".into());
    cfg.quick_rules[0].profile_id = Some("p".into());
    cfg.quick_rules[1].profile_id = Some("other".into());
    cfg.quick_rules[2].enabled = false;
    let paused = "DOMAIN,b.example.org,DIRECT";
    let result = cfg.preview_quick_rule(None, paused).unwrap();
    assert_eq!(result.addition, Addition::Resume);
    assert_eq!(result.position, Some(2));
    assert_eq!(result.findings[0].source, Source::Profile);
    assert_eq!(result.findings[0].relation, Relation::Blocked);
    assert!(!cfg.quick_rules[2].enabled);
    cfg.quick_rules[2].enabled = true;
    assert_eq!(cfg.rule_library.resolve(&cfg, "p")[1], paused);
    let existing = cfg
        .preview_quick_rule(None, "domain,B.example.org,DIRECT")
        .unwrap();
    assert_eq!(existing.addition, Addition::Existing);
    let local = cfg.preview_quick_rule(Some("p"), paused).unwrap();
    assert_eq!(local.position, Some(1));
    assert_eq!(local.findings[0].relation, Relation::Duplicate);
    assert_eq!(local.findings[0].position, None);
}

#[test]
fn duplicates_from_an_earlier_scope_have_no_new_position() {
    let mut cfg = config(&["DOMAIN,example.org,DIRECT"]);
    cfg.quick_rules[0].profile_id = Some("p".into());
    cfg.active_profile_id = Some("p".into());
    let preview = cfg
        .preview_quick_rule(None, "DOMAIN,example.org,DIRECT")
        .unwrap();
    assert_eq!(preview.position, None);
    assert_eq!(preview.findings[0].position, Some(1));
    assert_eq!(preview.findings[0].relation, Relation::Duplicate);
}

#[test]
fn domains_respect_label_boundaries_and_fragments_respect_bindings() {
    let mut cfg = config(&[
        "DOMAIN,notexample.org,DIRECT",
        "DOMAIN-SUFFIX,Example.org,REJECT",
        "DOMAIN,docs.example.org,DIRECT",
    ]);
    cfg.active_profile_id = Some("p".into());
    cfg.rule_library.fragments.insert(
        "id".into(),
        RuleFragment {
            name: "Office".into(),
            rules: vec!["DOMAIN-SUFFIX,deep.example.org,Proxy".into()],
        },
    );
    cfg.rule_library.profiles.insert(
        "p".into(),
        vec![FragmentRef {
            id: "id".into(),
            enabled: true,
        }],
    );
    let rule = "DOMAIN-SUFFIX,example.org,DIRECT";
    let result = cfg.preview_quick_rule(None, rule).unwrap();
    assert_eq!(result.findings.len(), 3);
    assert_eq!(result.findings[0].position, Some(3));
    assert_eq!(result.findings[0].relation, Relation::Conflict);
    assert_eq!(result.findings[1].relation, Relation::Shadows);
    assert_eq!(result.findings[2].source, Source::Fragment("Office".into()));
    assert_eq!(result.findings[2].position, Some(5));
    cfg.rule_library.profiles.get_mut("p").unwrap()[0].enabled = false;
    assert_eq!(
        cfg.preview_quick_rule(None, rule).unwrap().findings.len(),
        2
    );
}

#[test]
fn no_false_positives_for_different_options_networks_and_opaque_rules() {
    let cfg = config(&[
        "IP-CIDR,10.8.0.0/16,DIRECT,no-resolve",
        "IP-CIDR,10.0.0.0/16,DIRECT",
        "IP-CIDR,11.0.0.0/8,DIRECT,no-resolve",
        "IP-CIDR6,fd00::/64,DIRECT,no-resolve",
        "AND,((DOMAIN,x),(NETWORK,TCP)),DIRECT",
    ]);
    for rule in [
        "IP-CIDR,10.0.0.0/8,Proxy,no-resolve",
        "IP-CIDR6,fd00::/8,Proxy,no-resolve",
    ] {
        let preview = cfg.preview_quick_rule(None, rule).unwrap();
        assert_eq!(preview.findings.len(), 1);
        assert_eq!(preview.findings[0].relation, Relation::Shadows);
    }
    assert_eq!(
        cfg.preview_quick_rule(None, "DOMAIN,x,REJECT")
            .unwrap()
            .findings[0]
            .relation,
        Relation::Shadows
    );
    assert!(cfg.preview_quick_rule(None, "MATCH,Proxy").is_err());
}

#[test]
fn earlier_exceptions_do_not_hide_a_later_blocker() {
    let mut cfg = config(&[
        "DOMAIN,a.example,DIRECT",
        "DOMAIN,b.example,DIRECT",
        "DOMAIN,c.example,DIRECT",
        "DOMAIN,d.example,DIRECT",
        "DOMAIN-SUFFIX,example,Proxy",
    ]);
    for entry in &mut cfg.quick_rules {
        entry.profile_id = Some("p".into());
    }
    cfg.active_profile_id = Some("p".into());
    let preview = cfg
        .preview_quick_rule(None, "DOMAIN-SUFFIX,example,DIRECT")
        .unwrap();
    assert_eq!(preview.findings.len(), 3);
    assert_eq!(preview.remaining, 2);
    assert_eq!(preview.findings[0].relation, Relation::Exception);
    assert_eq!(preview.findings[2].relation, Relation::Conflict);
    assert_eq!(preview.findings[2].position, Some(5));
}

#[test]
fn a_policy_conflict_is_visible_even_after_many_covered_rules() {
    let cfg = config(&[
        "DOMAIN,a.test,DIRECT",
        "DOMAIN,b.test,DIRECT",
        "DOMAIN,c.test,DIRECT",
        "DOMAIN,d.test,DIRECT",
        "DOMAIN-SUFFIX,test,REJECT",
    ]);
    let result = cfg
        .preview_quick_rule(None, "DOMAIN-SUFFIX,test,DIRECT")
        .unwrap();
    assert_eq!(result.remaining, 2);
    assert_eq!(result.findings.last().unwrap().relation, Relation::Conflict);
    assert_eq!(result.findings.last().unwrap().position, Some(6));
}

use verve_config::rule_preview::CompiledRules;

#[test]
fn compiled_tail_keeps_base_duplicates_and_stops_at_fallback() {
    let injected = "DOMAIN,a.example.org,REJECT";
    let mut cfg = config(&[injected]);
    cfg.active_profile_id = Some("p".into());
    let mut active = CompiledRules::new(
        "p",
        [injected, injected, "MATCH,DIRECT", injected]
            .map(String::from)
            .into(),
    );
    let preview = |active: &CompiledRules| {
        cfg.preview_with_compiled_rules(None, "DOMAIN-SUFFIX,example.org,DIRECT", Some(active))
            .unwrap()
    };
    let result = preview(&active);
    assert!(result.base_checked);
    assert_eq!(result.findings.len(), 2);
    assert_eq!(result.findings[0].source, Source::Global);
    assert_eq!(result.findings[1].source, Source::Base);
    assert_eq!(result.findings[1].position, Some(3));
    active.profile_id = "q".into();
    assert!(!preview(&active).base_checked);
    active.profile_id = "p".into();
    active.rules[0] = "DOMAIN,other.net,DIRECT".into();
    assert!(!preview(&active).base_checked);
    assert_eq!(preview(&active).findings.len(), 1);
}

#[test]
fn nested_logic_distinguishes_full_and_partial_coverage() {
    let cfg = config(&[]);
    let active = CompiledRules::new(
        "p",
        [
            "AND,((OR,((DOMAIN,a.example.org),(DOMAIN,b.example.org))),(NETWORK,TCP)),REJECT",
            "OR,((DOMAIN,a.example.org),(DOMAIN,other.net)),DIRECT",
            "NOT,((NOT,((DOMAIN-SUFFIX,example.org)))),REJECT",
            "DOMAIN,notexample.org,DIRECT",
        ]
        .map(String::from)
        .into(),
    );
    let result = cfg
        .preview_with_compiled_rules(Some("p"), "DOMAIN-SUFFIX,example.org,DIRECT", Some(&active))
        .unwrap();
    assert_eq!(
        result
            .findings
            .iter()
            .map(|h| h.relation)
            .collect::<Vec<_>>(),
        [Relation::Shadows, Relation::Partial, Relation::Conflict]
    );
    assert_eq!(result.remaining, 0);
}

#[test]
fn logical_equivalence_and_negated_coverage_respect_priority() {
    let cfg = config(&["AND,((DOMAIN,x.org),(NETWORK,TCP)),REJECT"]);
    let result = cfg
        .preview_quick_rule(None, "AND,((NETWORK,TCP),(DOMAIN,x.org)),DIRECT")
        .unwrap();
    assert_eq!(result.findings[0].relation, Relation::Conflict);
    let mut cfg = config(&["NOT,((DOMAIN-SUFFIX,x.org)),REJECT"]);
    cfg.quick_rules[0].profile_id = Some("p".into());
    cfg.active_profile_id = Some("p".into());
    assert_eq!(
        cfg.preview_quick_rule(None, "DOMAIN,other.org,DIRECT")
            .unwrap()
            .findings[0]
            .relation,
        Relation::Blocked
    );
    assert!(
        cfg.preview_quick_rule(None, "DOMAIN,a.x.org,DIRECT")
            .unwrap()
            .findings
            .is_empty()
    );
}

#[test]
fn malformed_or_excessive_expressions_are_skipped() {
    use verve_config::rule_preview::supports_logical_rule;
    for rule in [
        "AND,((DOMAIN,x)),DIRECT",
        "NOT,((DOMAIN,x),(NETWORK,TCP)),DIRECT",
        "OR,((DOMAIN,x),(UNKNOWN,x)),DIRECT",
        "OR,((DOMAIN,x),(DOMAIN,y),DIRECT",
    ] {
        assert!(!supports_logical_rule(rule));
    }
    let deep = (0..20).fold("DOMAIN,x".to_owned(), |s, _| format!("NOT,(({s}))"));
    let wide = format!("OR,({})", vec!["(DOMAIN,x)"; 65].join(","));
    for expression in [deep, wide, format!("NOT,((DOMAIN,{}))", "x".repeat(8192))] {
        assert!(!supports_logical_rule(&format!("{expression},DIRECT")));
    }
}

fn inline_preview(
    providers: &str,
    rule: &str,
    candidate: &str,
) -> verve_config::rule_preview::Preview {
    let yaml = format!("rules:\n  - {rule}\nrule-providers:\n  set: {providers}\n");
    let root = serde_yaml_ng::from_str(&yaml).unwrap();
    let compiled = CompiledRules::from_mapping("p", &root).unwrap();
    config(&[])
        .preview_with_compiled_rules(Some("p"), candidate, Some(&compiled))
        .unwrap()
}

#[test]
fn inline_domains_retain_the_original_rule_and_priority() {
    let provider = "{type: inline, behavior: domain, payload: [a.example.org, '+.b.example.org']}";
    let rule = "RULE-SET,set,REJECT";
    let preview = inline_preview(provider, rule, "DOMAIN-SUFFIX,example.org,DIRECT");
    let hit = &preview.findings[0];
    assert_eq!(hit.source, Source::Base);
    assert_eq!(hit.position, Some(2));
    assert_eq!(hit.rule, rule);
    assert_eq!(hit.relation, Relation::Shadows);
    let partial = inline_preview(provider, rule, "DOMAIN,a.example.org,DIRECT");
    assert_eq!(partial.findings[0].relation, Relation::Partial);
    let nested = inline_preview(
        provider,
        "NOT,((RULE-SET,set)),REJECT",
        "DOMAIN,a.example.org,DIRECT",
    );
    assert!(nested.findings.is_empty());
    let negated = inline_preview(
        provider,
        "NOT,((RULE-SET,set)),REJECT",
        "NOT,((OR,((DOMAIN,a.example.org),(DOMAIN-SUFFIX,b.example.org)))),DIRECT",
    );
    assert_eq!(negated.findings[0].relation, Relation::Conflict);
}

#[test]
fn inline_networks_and_classical_conditions_respect_flags_and_logic() {
    let provider = "{type: inline, behavior: ipcidr, payload: [10.1.0.0/16, 10.2.0.0/16]}";
    let rule = "RULE-SET,set,REJECT,no-resolve";
    assert_eq!(
        inline_preview(provider, rule, "IP-CIDR,10.0.0.0/8,DIRECT,no-resolve").findings[0].relation,
        Relation::Shadows
    );
    assert!(
        inline_preview(provider, rule, "IP-CIDR,10.0.0.0/8,DIRECT")
            .findings
            .is_empty()
    );
    let classical = "{type: inline, behavior: classical, payload: ['DOMAIN,x.org','DOMAIN,y.org']}";
    let preview = inline_preview(
        classical,
        "AND,((RULE-SET,set),(NETWORK,TCP)),REJECT",
        "DOMAIN-SUFFIX,org,DIRECT",
    );
    assert_eq!(preview.findings[0].relation, Relation::Shadows);
    let proposed = inline_preview(classical, "DOMAIN,x.org,REJECT", "RULE-SET,set,DIRECT");
    assert_eq!(proposed.findings[0].relation, Relation::Shadows);
}

#[test]
fn unavailable_or_incomplete_sets_never_expand_a_subset() {
    let wide = vec!["x.org"; 64].join(",");
    for provider in [
        "{type: http, behavior: domain, payload: [x.org]}",
        "{type: file, behavior: domain, payload: [x.org]}",
        "{type: inline, behavior: domain, payload: [x.org, '*.org']}",
        "{type: inline, behavior: domain, payload: [x.org, 2]}",
        "{type: inline, behavior: classical, payload: ['DOMAIN,x.org','RULE-SET,set']}",
        &format!("{{type: inline, behavior: domain, payload: [{wide}]}}"),
    ] {
        let rule = "RULE-SET,set,REJECT";
        assert!(
            inline_preview(provider, rule, "DOMAIN,x.org,DIRECT")
                .findings
                .is_empty()
        );
        assert_eq!(
            inline_preview(provider, rule, "RULE-SET,set,DIRECT").findings[0].relation,
            Relation::Conflict
        );
    }
}

#[test]
fn indexed_sets_compare_unions_boundaries_and_intersections() {
    let mut active = CompiledRules::new("p", vec!["RULE-SET,b,REJECT".into()]);
    let cfg = config(&[]);
    let preview = |a: &CompiledRules| {
        cfg.preview_with_compiled_rules(Some("p"), "RULE-SET,a,DIRECT", Some(a))
            .unwrap()
            .findings
    };
    for (behavior, a, b, expected) in [
        (
            "domain",
            vec!["+.example.org"],
            vec!["a.example.org", "other.net"],
            Some(Relation::Partial),
        ),
        (
            "domain",
            vec!["+.example.org"],
            vec!["notexample.org"],
            None,
        ),
        (
            "domain",
            vec!["+.example.org"],
            vec!["EXAMPLE.ORG", "a.example.org"],
            Some(Relation::Shadows),
        ),
        (
            "ipcidr",
            vec!["10.0.0.0/9", "10.128.0.0/9"],
            vec!["10.0.0.0/8"],
            Some(Relation::Conflict),
        ),
        (
            "ipcidr",
            vec!["2001:db8::/32"],
            vec!["2001:db8::/64", "10.0.0.0/8"],
            Some(Relation::Partial),
        ),
    ] {
        for (name, entries) in [("a", a), ("b", b)] {
            active.add_cached_provider(
                name,
                behavior,
                &entries
                    .into_iter()
                    .map(serde_yaml_ng::Value::from)
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(preview(&active).first().map(|h| h.relation), expected);
    }
    active.add_cached_provider("a", "domain", &[]);
    assert!(preview(&active).is_empty());
}

#[test]
fn ordered_pages_reveal_all_matches_and_committed_offsets() {
    let active = CompiledRules::new(
        "p",
        vec![
            "DOMAIN,a.org,DIRECT",
            "DOMAIN,b.org,DIRECT",
            "DOMAIN,c.org,DIRECT",
            "DOMAIN,d.org,DIRECT",
            "DOMAIN-SUFFIX,org,REJECT",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
    );
    let cfg = config(&[]);
    let page = |p| {
        cfg.preview_rule_page(Some("p"), "DOMAIN-SUFFIX,org,DIRECT", Some(&active), p)
            .unwrap()
    };
    assert_eq!(page(None).findings[2].relation, Relation::Conflict);
    assert_eq!(page(Some(0)).remaining, 2);
    let hits = [page(Some(0)), page(Some(1))]
        .into_iter()
        .flat_map(|p| p.findings)
        .map(|h| h.compiled_index.unwrap())
        .collect::<Vec<_>>();
    assert_eq!(hits, [0, 1, 2, 3, 4]);
}
