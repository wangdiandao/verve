//! Chooses the cheapest way to apply a recompiled runtime config to a running kernel: nothing,
//! an in-place `PATCH /configs`, or a full transactional reload.

use std::collections::HashSet;

use serde_yaml_ng::{Mapping, Value};

/// How a new runtime configuration should reach the running kernel.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ApplyPlan {
    /// Old and new configs are identical.
    Noop,
    /// Only patchable keys changed; the payload is the `PATCH /configs` body.
    Patch(serde_json::Value),
    /// Something outside the patchable set changed: full `PUT /configs?force=true` reload.
    Reload,
}

/// Inbound listener ports; removing one closes that listener (patched to `0`).
const PORT_KEYS: &[&str] = &[
    "port",
    "socks-port",
    "mixed-port",
    "redir-port",
    "tproxy-port",
];

/// Other top-level keys Mihomo accepts in `PATCH /configs` (`hub/route/configs.go`
/// `configSchema`) under the same name as in the config file.
const PATCH_KEYS: &[&str] = &[
    "mode",
    "log-level",
    "allow-lan",
    "bind-address",
    "ipv6",
    "tcp-concurrent",
    "interface-name",
];

/// `tun` sub-keys Mihomo accepts in `PATCH /configs` (`tunSchema`).
const TUN_PATCH_KEYS: &[&str] = &[
    "enable",
    "device",
    "stack",
    "dns-hijack",
    "auto-route",
    "auto-detect-interface",
    "mtu",
    "gso",
    "gso-max-size",
    "inet6-address",
    "strict-route",
    "route-address",
    "route-exclude-address",
    "include-interface",
    "exclude-interface",
    "auto-redirect",
];

/// Compares two compiled runtime configs (YAML text) and plans how to apply `new_yaml`.
///
/// Any parse failure, non-string key, or change outside the patchable whitelist yields
/// [`ApplyPlan::Reload`], so the transactional reload-with-rollback remains the safe default.
pub(super) fn plan_config_apply(old_yaml: &str, new_yaml: &str) -> ApplyPlan {
    let (Ok(Value::Mapping(old)), Ok(Value::Mapping(new))) = (
        serde_yaml_ng::from_str::<Value>(old_yaml),
        serde_yaml_ng::from_str::<Value>(new_yaml),
    ) else {
        return ApplyPlan::Reload;
    };
    plan(&old, &new)
}

fn plan(old: &Mapping, new: &Mapping) -> ApplyPlan {
    if old == new {
        return ApplyPlan::Noop;
    }
    let mut patch = serde_json::Map::new();
    let mut seen = HashSet::new();
    for key in old.keys().chain(new.keys()) {
        if !seen.insert(key) {
            continue;
        }
        let (before, after) = (old.get(key), new.get(key));
        if before == after {
            continue;
        }
        let Some(name) = key.as_str() else {
            return ApplyPlan::Reload;
        };
        let value = match (name, after) {
            (name, None) if PORT_KEYS.contains(&name) => Some(serde_json::Value::from(0)),
            (name, Some(value)) if PORT_KEYS.contains(&name) || PATCH_KEYS.contains(&name) => {
                serde_json::to_value(value).ok()
            }
            ("tun", Some(Value::Mapping(tun))) if tun_patchable(before, tun) => tun_json(tun),
            _ => None,
        };
        let Some(value) = value else {
            return ApplyPlan::Reload;
        };
        patch.insert(name.to_owned(), value);
    }
    ApplyPlan::Patch(serde_json::Value::Object(patch))
}

/// A `tun` change is patchable when every added or changed sub-key is whitelisted and no
/// sub-key was removed (Mihomo's PATCH cannot reset a field to its default).
fn tun_patchable(before: Option<&Value>, after: &Mapping) -> bool {
    let empty = Mapping::new();
    let before = match before {
        None | Some(Value::Null) => &empty,
        Some(Value::Mapping(map)) => map,
        Some(_) => return false,
    };
    before.keys().chain(after.keys()).all(|key| {
        let (b, a) = (before.get(key), after.get(key));
        b == a || (a.is_some() && key.as_str().is_some_and(|k| TUN_PATCH_KEYS.contains(&k)))
    })
}

/// Mihomo's `tunSchema.enable` is not optional and defaults to `false`, so always send it.
fn tun_json(tun: &Mapping) -> Option<serde_json::Value> {
    let mut json = match serde_json::to_value(tun).ok()? {
        serde_json::Value::Object(map) => map,
        _ => return None,
    };
    json.entry("enable").or_insert(false.into());
    Some(serde_json::Value::Object(json))
}

/// Returns `true` when `patch` changes the TUN device (so callers wait for it to come up).
pub(super) fn patch_touches_tun(patch: &serde_json::Value) -> bool {
    patch.get("tun").is_some()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const BASE: &str = "mode: rule\nmixed-port: 7897\nsocks-port: 7898\nallow-lan: false\nrules: [MATCH,DIRECT]\ntun: { enable: false, stack: mixed, auto-route: true }\n";

    #[test]
    fn identical_configs_are_noop() {
        assert_eq!(plan_config_apply(BASE, BASE), ApplyPlan::Noop);
        // Mapping order does not matter.
        let reordered = "mixed-port: 7897\nmode: rule\nsocks-port: 7898\nallow-lan: false\nrules: [MATCH,DIRECT]\ntun: { stack: mixed, enable: false, auto-route: true }\n";
        assert_eq!(plan_config_apply(BASE, reordered), ApplyPlan::Noop);
    }

    #[test]
    fn whitelisted_top_level_changes_are_patched() {
        let new = BASE
            .replace("mode: rule", "mode: global\nlog-level: debug")
            .replace("mixed-port: 7897", "mixed-port: 7000")
            .replace("socks-port: 7898\n", "")
            .replace("allow-lan: false", "allow-lan: true");
        assert_eq!(
            plan_config_apply(BASE, &new),
            ApplyPlan::Patch(json!({
                "mode": "global",
                "log-level": "debug",
                "mixed-port": 7000,
                "socks-port": 0,
                "allow-lan": true,
            }))
        );
    }

    #[test]
    fn tun_changes_are_patched_with_enable() {
        let new = BASE.replace("enable: false", "enable: true, mtu: 9000");
        let plan = plan_config_apply(BASE, &new);
        assert_eq!(
            plan,
            ApplyPlan::Patch(json!({
                "tun": {"enable": true, "stack": "mixed", "auto-route": true, "mtu": 9000}
            }))
        );
        let ApplyPlan::Patch(body) = plan else {
            unreachable!()
        };
        assert!(patch_touches_tun(&body));

        let no_tun = BASE.replace(
            "tun: { enable: false, stack: mixed, auto-route: true }\n",
            "",
        );
        let added = format!("{no_tun}tun: {{ stack: gvisor }}\n");
        assert_eq!(
            plan_config_apply(&no_tun, &added),
            ApplyPlan::Patch(json!({"tun": {"stack": "gvisor", "enable": false}}))
        );
    }

    #[test]
    fn other_changes_require_a_reload() {
        // Rules, removed TUN sub-keys, non-whitelisted TUN sub-keys, DNS, or removed mode.
        assert_eq!(
            plan_config_apply(BASE, &BASE.replace("DIRECT", "REJECT")),
            ApplyPlan::Reload
        );
        assert_eq!(
            plan_config_apply(BASE, &BASE.replace(", auto-route: true", "")),
            ApplyPlan::Reload
        );
        assert_eq!(
            plan_config_apply(
                BASE,
                &BASE.replace("auto-route: true", "auto-route: true, table: 3")
            ),
            ApplyPlan::Reload
        );
        assert_eq!(
            plan_config_apply(BASE, &format!("{BASE}dns: {{ enable: true }}\n")),
            ApplyPlan::Reload
        );
        assert_eq!(
            plan_config_apply(BASE, &format!("{BASE}sniffer: {{ enable: true }}\n")),
            ApplyPlan::Reload
        );
        assert_eq!(
            plan_config_apply(BASE, &format!("{BASE}find-process-mode: always\n")),
            ApplyPlan::Reload
        );
        assert_eq!(
            plan_config_apply(BASE, &BASE.replace("mode: rule\n", "")),
            ApplyPlan::Reload
        );
        assert_eq!(plan_config_apply("", BASE), ApplyPlan::Reload);
        assert_eq!(plan_config_apply(": broken", BASE), ApplyPlan::Reload);
    }
}
