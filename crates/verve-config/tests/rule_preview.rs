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
    assert!(
        cfg.preview_quick_rule(None, "DOMAIN,x,REJECT")
            .unwrap()
            .findings
            .is_empty()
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
