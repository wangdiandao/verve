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
