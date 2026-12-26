use serde_json::{Value, json};
use verve_compiler::composition::*;

const BASE: &str = r#"
dns: {enable: false}
proxies: [{name: direct-node, type: direct}]
proxy-groups:
  - {name: Work, type: select, proxies: [direct-node]}
rules: [ "MATCH,Work" ]
"#;
const EXTRA: &str = r#"
proxies:
  - {name: leaf, type: http, server: localhost, port: 8123, dialer-proxy: direct-node}
  - {name: direct-node, type: direct}
  - {name: ignored, type: reject}
listeners: [{name: untrusted, type: http, port: 8888}]
dns: {enable: true}
rules: [ "MATCH,REJECT" ]
proxy-groups: [{name: extra, type: select, proxies: [ignored]}]
proxy-providers: {extra: {type: file, path: unsafe.yaml}}
script: {code: ignored}
"#;

fn source(id: &str) -> NodeSource {
    NodeSource {
        profile_id: id.into(),
        all_nodes: None,
        providers: vec![],
        nodes: vec![
            NodeSelection {
                name: "leaf".into(),
                alias: Some(format!("{id}-leaf")),
                groups: vec!["Work".into()],
            },
            NodeSelection {
                name: "direct-node".into(),
                alias: Some(format!("{id}-dialer")),
                groups: vec![],
            },
        ],
    }
}

#[test]
fn only_selected_nodes_cross_sources_and_forward_references_keep_their_origin() {
    let sources = [source("a"), source("b")];
    let out = compose_nodes("base", BASE, &sources, |_| Some(EXTRA)).unwrap();
    let doc: Value = serde_yaml_ng::from_str(&out.yaml).unwrap();
    let mut expected: Value = serde_yaml_ng::from_str(BASE).unwrap();
    expected["proxy-groups"][0]["proxies"] = json!(["direct-node", "a-leaf", "b-leaf"]);
    for id in ["a", "b"] {
        expected["proxies"].as_array_mut().unwrap().extend([
            json!({"name":format!("{id}-leaf"),"type":"http","server":"localhost","port":8123,"dialer-proxy":format!("{id}-dialer")}),
            json!({"name":format!("{id}-dialer"),"type":"direct"})
        ]);
        assert_eq!(
            out.origins[&format!("{id}-leaf")],
            NodeOrigin {
                profile_id: id.into(),
                name: "leaf".into()
            }
        );
    }
    assert_eq!(doc, expected);
    assert_eq!(
        out.yaml,
        compose_nodes("base", BASE, &sources, |_| Some(EXTRA))
            .unwrap()
            .yaml
    );
}

#[test]
fn rejects_cycles_and_never_rebinds_a_missing_dialer_to_a_base_node() {
    let mut s = source("a");
    let cycle = EXTRA.replace("type: direct}", "type: direct, dialer-proxy: leaf}");
    assert!(matches!(
        compose_nodes("base", BASE, &[s.clone()], |_| Some(&cycle)),
        Err(CompositionError::Cycle(_))
    ));
    s.nodes.pop();
    assert!(matches!(
        compose_nodes("base", BASE, &[s], |_| Some(EXTRA)),
        Err(CompositionError::MissingNode { .. })
    ));
}

#[test]
fn rejects_duplicate_sources_missing_groups_and_ambiguous_names() {
    for sources in [vec![source("base")], vec![source("a"), source("a")]] {
        assert!(matches!(
            compose_nodes("base", BASE, &sources, |_| Some(EXTRA)),
            Err(CompositionError::DuplicateProfile(_))
        ));
    }
    let mut s = source("a");
    assert!(matches!(
        compose_nodes("base", BASE, &[s.clone()], |_| None),
        Err(CompositionError::MissingProfile(_))
    ));
    let ambiguous = EXTRA.replace("name: ignored", "name: leaf");
    assert!(matches!(
        compose_nodes("base", BASE, &[s.clone()], |_| Some(&ambiguous)),
        Err(CompositionError::Conflict(_))
    ));
    for alias in ["Work", "direct-node", "direct", "GLOBAL", "a-dialer"] {
        s.nodes[0].alias = Some(alias.into());
        assert!(matches!(
            compose_nodes("base", BASE, &[s.clone()], |_| Some(EXTRA)),
            Err(CompositionError::Conflict(_))
        ));
    }
    s.nodes[0].alias = None;
    s.nodes[0].groups.push("missing".into());
    assert!(matches!(
        compose_nodes("base", BASE, &[s], |_| Some(EXTRA)),
        Err(CompositionError::InvalidGroup(_))
    ));
}

#[test]
fn parse_errors_do_not_embed_subscription_secrets() {
    let err = compose_nodes("base", BASE, &[source("a")], |_| {
        Some("proxies: [password: private-token")
    })
    .err()
    .unwrap();
    assert_eq!(err, CompositionError::InvalidProfile("a".into()));
}

const INLINE: &str = "proxy-providers: {pool: {type: inline, payload: [{name: Local, type: direct}]}, file: {type: file, path: secret.yaml}}";

fn provider_source() -> NodeSource {
    NodeSource {
        profile_id: "other".into(),
        all_nodes: None,
        nodes: vec![],
        providers: vec![NodeSelection {
            name: "pool".into(),
            alias: Some("office".into()),
            groups: vec!["Work".into()],
        }],
    }
}

#[test]
fn inline_provider_preserves_base_members_and_provenance() {
    assert_eq!(inventory("other", INLINE).unwrap().providers, ["pool"]);
    let out = compose_nodes("base", BASE, &[provider_source()], |_| Some(INLINE)).unwrap();
    let mut expected: Value = serde_yaml_ng::from_str(BASE).unwrap();
    expected["proxy-providers"] =
        json!({"office":{"type":"inline","payload":[{"name":"Local","type":"direct"}]}});
    expected["proxy-groups"][0]["use"] = json!(["office"]);
    assert_eq!(
        serde_yaml_ng::from_str::<Value>(&out.yaml).unwrap(),
        expected
    );
    assert_eq!(out.provider_origins["office"].name, "pool");
    assert!(out.origins.is_empty());
}

#[test]
fn rejects_nonportable_missing_or_ambiguous_providers() {
    for definition in [
        "{}",
        "{type: file, path: private.yaml}",
        "{type: http, url: secret}",
        "{type: inline, payload: []}",
        "{type: inline, payload: [{name: A, type: direct}], path: private.yaml}",
        "{type: inline, payload: [{name: A, type: direct, dialer-proxy: other}]}",
        "{type: inline, payload: [{name: A, type: direct}, {name: A, type: direct}]}",
    ] {
        let raw = format!("proxy-providers: {{pool: {definition}}}");
        assert!(compose_nodes("base", BASE, &[provider_source()], |_| Some(&raw)).is_err());
    }
    let mut src = provider_source();
    for groups in [
        vec![],
        vec!["Missing".into()],
        vec!["Work".into(), "Work".into()],
    ] {
        src.providers[0].groups = groups;
        assert!(compose_nodes("base", BASE, std::slice::from_ref(&src), |_| Some(INLINE)).is_err());
    }
    let mut src = provider_source();
    src.providers.push(src.providers[0].clone());
    assert!(compose_nodes("base", BASE, &[src], |_| Some(INLINE)).is_err());
    let base = format!("{BASE}\nproxy-providers: {{office: {{type: inline, payload: []}}}}");
    assert!(compose_nodes("base", &base, &[provider_source()], |_| Some(INLINE)).is_err());
}

#[test]
fn legacy_node_sources_keep_their_serialized_shape() {
    let raw =
        json!({"profile_id":"other","nodes":[{"name":"node","groups":["Work"],"alias":null}]});
    let src: NodeSource = serde_json::from_value(raw.clone()).unwrap();
    assert!(src.providers.is_empty());
    assert_eq!(serde_json::to_value(src).unwrap(), raw);
}

#[test]
fn provider_scope_must_cover_automatic_groups() {
    let base = BASE.replace(
        "proxy-groups:",
        "proxy-groups:\n  - {name: All, type: select, include-all-providers: true}",
    );
    assert_eq!(
        inventory("base", &base).unwrap().all_provider_groups,
        ["All"]
    );
    let mut src = provider_source();
    assert!(
        matches!(compose_nodes("base",&base,std::slice::from_ref(&src),|_|Some(INLINE)),Err(CompositionError::InvalidGroup(group)) if group=="All")
    );
    src.providers[0].groups.push("All".into());
    assert!(compose_nodes("base", &base, std::slice::from_ref(&src), |_| Some(INLINE)).is_ok());
    src.providers[0].alias = Some("Work".into());
    assert!(compose_nodes("base", &base, &[src], |_| Some(INLINE)).is_err());
}

#[test]
fn whole_list_tracks_cached_nodes_and_excludes_source_settings() {
    let mut src = provider_source();
    src.all_nodes = src.providers.pop();
    let raw = "proxies: [{name: first, type: direct}, {name: second, type: reject}]\nlisteners: [{name: remote, type: http, port: 9999}]\nrules: ['MATCH,REJECT']\ndns: {enable: true}\nscript: private";
    let out = compose_nodes("base", BASE, std::slice::from_ref(&src), |_| Some(raw)).unwrap();
    let doc: Value = serde_yaml_ng::from_str(&out.yaml).unwrap();
    let mut expected: Value = serde_yaml_ng::from_str(BASE).unwrap();
    expected["proxy-groups"][0]["use"] = json!(["office"]);
    expected["proxy-providers"] = json!({"office":{"type":"inline","payload":[{"name":"first","type":"direct"},{"name":"second","type":"reject"}]}});
    assert_eq!(doc, expected);
    assert_eq!(out.provider_origins["office"].profile_id, "other");
    for bad in [
        "{}",
        "proxies: []",
        "proxies: [{name: a, type: direct},{name: a,type: direct}]",
        "proxies: [{name: first, type: direct, dialer-proxy: outside}]",
    ] {
        assert!(compose_nodes("base", BASE, std::slice::from_ref(&src), |_| Some(bad)).is_err());
    }
}
#[test]
fn whole_list_and_named_provider_share_the_destination_namespace() {
    let mut src = provider_source();
    let mut whole = src.providers[0].clone();
    src.all_nodes = Some(whole.clone());
    let raw = format!("{INLINE}\nproxies: [{{name: single, type: direct}}]");
    assert!(compose_nodes("base", BASE, std::slice::from_ref(&src), |_| Some(&raw)).is_err());
    whole.alias = Some("full".into());
    src.all_nodes = Some(whole);
    src.nodes.push(NodeSelection {
        name: "single".into(),
        alias: Some("renamed".into()),
        groups: vec!["Work".into()],
    });
    let out = compose_nodes("base", BASE, &[src], |_| Some(&raw)).unwrap();
    let doc: Value = serde_yaml_ng::from_str(&out.yaml).unwrap();
    assert_eq!(doc["proxy-groups"][0]["use"], json!(["office", "full"]));
    assert_eq!(
        doc["proxy-providers"]["full"]["payload"][0]["name"],
        "single"
    );
    assert_eq!(doc["proxies"][1]["name"], "renamed");
}
