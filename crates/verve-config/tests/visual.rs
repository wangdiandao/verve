use verve_config::visual::{
    Document, Edit, Error,
    Section::{self, *},
};

const RAW: &str = "# header\r\nmode: rule # keep\r\nproxies:
  - {name: A, type: socks5, server: host, port: 1234, udp: true}
proxy-groups:
  - {name: G, type: select, proxies: [A], use: [P]}
proxy-providers:
  P: {type: file, path: ./p.yaml}
rule-providers:
  R: {type: http, behavior: domain, url: https://example.org, proxy: G}
rules:
  - AND,((RULE-SET,R),(NETWORK,TCP)),G,no-resolve
  - MATCH,DIRECT
sub-rules:
  other: [ 'RULE-SET,R,G' ]
# tail
dns: {enable: true} # keep
";

fn put(
    d: &Document,
    s: Section,
    i: Option<usize>,
    changes: &[(&str, &str)],
) -> Result<Document, Error> {
    let mut form = d.form(s, i)?;
    for (key, v) in changes {
        form.iter_mut().find(|(k, _)| k == key).unwrap().1 = v.to_string();
    }
    d.edit(s, Edit::Put(i, form))
}

#[test]
fn renames_follow_typed_edges_and_preserve_unrelated_bytes() {
    let mut d = Document::parse(RAW).unwrap();
    for (s, name) in [
        (Nodes, "B"),
        (Groups, "H"),
        (ProxyProviders, "Q"),
        (RuleProviders, "S"),
    ] {
        assert!(matches!(d.edit(s, Edit::Remove(0)), Err(Error::InUse(_))));
        d = put(&d, s, Some(0), &[("name", name)]).unwrap();
    }
    assert_eq!(
        d.names(Rules).next(),
        Some("AND,((RULE-SET,S),(NETWORK,TCP)),H,no-resolve")
    );
    for fragment in [
        "# header\r\nmode: rule # keep\r\n",
        "udp: true",
        "RULE-SET,S,H",
        "proxy: H",
        "# tail\ndns: {enable: true} # keep\n",
    ] {
        assert!(d.text().contains(fragment), "{}", d.text());
    }
    assert_eq!(d.issues().count(), 0);
}

#[test]
fn create_edit_reorder_and_remove() {
    let mut d = Document::parse("{}").unwrap();
    d = put(
        &d,
        Nodes,
        None,
        &[
            ("name", "A"),
            ("port", "1080"),
            ("server", "localhost"),
            ("password", " 002 "),
        ],
    )
    .unwrap();
    d = put(
        &d,
        ProxyProviders,
        None,
        &[("name", "P"), ("url", "https://example.org")],
    )
    .unwrap();
    d = put(
        &d,
        Groups,
        None,
        &[("name", "G"), ("proxies", "A, DIRECT"), ("use", "P")],
    )
    .unwrap();
    d = put(
        &d,
        RuleProviders,
        None,
        &[
            ("name", "R"),
            ("type", "inline"),
            ("payload", "a.com | b.com"),
        ],
    )
    .unwrap();
    d = put(&d, Rules, None, &[("type", "MATCH")]).unwrap();
    d = put(
        &d,
        Rules,
        None,
        &[("type", "RULE-SET"), ("payload", "R"), ("policy", "G")],
    )
    .unwrap();
    assert_eq!(d.names(Rules).next(), Some("RULE-SET,R,G"));
    d = put(&d, Rules, Some(0), &[("policy", "A")]).unwrap();
    d = d.edit(Rules, Edit::Move(0, 1)).unwrap();
    assert_eq!(d.names(Rules).last(), Some("RULE-SET,R,A"));
    assert!(
        d.form(Nodes, Some(0))
            .unwrap()
            .contains(&("password".into(), " 002 ".into()))
    );
    for s in [Rules, Rules, Groups, Nodes, ProxyProviders, RuleProviders] {
        d = d.edit(s, Edit::Remove(0)).unwrap();
        assert_eq!(d.issues().count(), 0);
    }
}

#[test]
fn reject_invalid_edits_without_source_mutation() {
    let d = Document::parse(RAW).unwrap();
    for (key, v) in [
        ("name", "G"),
        ("name", "DIRECT"),
        ("server", ""),
        ("port", "65536"),
        ("dialer-proxy", "G"),
        ("dialer-proxy", "absent"),
    ] {
        assert!(put(&d, Nodes, Some(0), &[(key, v)]).is_err());
    }
    assert!(matches!(
        put(&d, Groups, Some(0), &[("proxies", "G")]),
        Err(Error::Cycle(_))
    ));
    assert!(matches!(d.edit(Nodes, Edit::Remove(1)), Err(Error::Stale)));
    assert_eq!(d.text(), RAW);
    assert!(Document::parse("rules: [").is_err());
    assert!(Document::parse("proxies: {}").is_err());
}

#[test]
fn repair_missing_target_in_place() {
    let d = Document::parse("rules:\n- MATCH,missing\n...\n").unwrap();
    assert_eq!(d.issues().count(), 1);
    let d = put(
        &d,
        Groups,
        None,
        &[("name", "missing"), ("proxies", "DIRECT")],
    )
    .unwrap();
    assert_eq!(d.issues().count(), 0);
    assert!(d.text().ends_with("...\n"));
}

#[test]
fn rename_keeps_sub_rule_namespace_and_only_matches_structural_references() {
    let source = format!("{RAW}listeners:\n- proxy: G\ntunnels:\n- proxy: G\n").replace(
        "  - MATCH,DIRECT",
        "  - SUB-RULE,(NETWORK,TCP),other\n  - DOMAIN-REGEX,RULE-SET,R,G\n  - MATCH,G",
    );
    let d = Document::parse(&source).unwrap();
    assert_eq!(d.issues().count(), 0);
    let d = put(&d, RuleProviders, Some(0), &[("name", "Other")]).unwrap();
    let d = put(&d, Groups, Some(0), &[("name", "New")]).unwrap();
    assert_eq!(d.text().matches("proxy: New").count(), 3);
    assert!(d.text().contains("SUB-RULE,(NETWORK,TCP),other"));
    assert!(d.text().contains("DOMAIN-REGEX,RULE-SET,R,New"));
    assert!(matches!(
        put(&d, Rules, Some(1), &[("policy", "absent")]),
        Err(Error::Reference(_))
    ));
}

#[test]
fn unsupported_patch_and_cycle_leave_the_original_draft_intact() {
    let source =
        "groups: &names [A]\n'proxy-groups': [{name: G, type: select, proxies: [DIRECT]}]\n";
    let d = Document::parse(source).unwrap();
    assert!(matches!(
        put(&d, Groups, Some(0), &[("name", "new")]),
        Err(Error::Unsupported)
    ));
    assert_eq!(d.text(), source);
    let d = Document::parse(RAW).unwrap();
    assert!(matches!(
        put(&d, ProxyProviders, Some(0), &[("proxy", "G")]),
        Err(Error::Cycle(_))
    ));
    assert_eq!(d.text(), RAW);
}

#[test]
fn route_sources_and_consumers_follow_renames_and_protect_deletion() {
    let d=Document::parse("proxies:\n- {name: A, type: socks5, server: localhost, port: 1001}\n- {name: B, type: socks5, server: localhost, port: 1002}\n- {name: C, type: socks5, server: localhost, port: 1003, dialer-proxy: B}\n").unwrap();
    assert_eq!(d.chain_sources().collect::<Vec<_>>(), ["A", "B"]);
    for path in ["A", "A, A", "A, Missing", "A, C", "A, DIRECT"] {
        assert!(put(&d, Chains, None, &[("name", "Path"), ("hops", path)]).is_err());
    }
    let d = put(&d, Chains, None, &[("name", "Path"), ("hops", "A, B")]).unwrap();
    let d = put(&d, Groups, None, &[("name", "G"), ("proxies", "Path")]).unwrap();
    assert!(matches!(
        d.edit(Nodes, Edit::Remove(0)),
        Err(Error::InUse(_))
    ));
    assert!(matches!(
        d.edit(Chains, Edit::Remove(0)),
        Err(Error::InUse(_))
    ));
    let d = put(&d, Nodes, Some(0), &[("name", "New")]).unwrap();
    let d = put(&d, Chains, Some(0), &[("name", "NewPath")]).unwrap();
    assert_eq!(d.form(Chains, Some(0)).unwrap()[1].1, "New, B");
    assert_eq!(d.form(Groups, Some(0)).unwrap()[2].1, "NewPath");
    let d = put(&d, Chains, Some(0), &[("hops", "B, New")]).unwrap();
    assert_eq!(d.form(Chains, Some(0)).unwrap()[1].1, "B, New");
    let d = d.edit(Groups, Edit::Remove(0)).unwrap();
    assert_eq!(
        d.edit(Chains, Edit::Remove(0)).unwrap().names(Chains).len(),
        0
    );
}
