//! App-controlled ("protected") fields that overrides may not change.
//!
//! [`crate::RuntimeInjectionStage`] always writes these fields from Verve's settings, so an
//! override that edits them has no effect. The pipeline reads them before and after every
//! override stage and reports each attempted change as an "ignored change" warning tied to
//! that override.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::RuntimeInjectionConfig;

/// Top-level keys always owned by runtime injection.
const ALWAYS_PROTECTED: [&str; 17] = [
    "mixed-port",
    "port",
    "socks-port",
    "redir-port",
    "tproxy-port",
    "allow-lan",
    "ipv6",
    "unified-delay",
    "tcp-concurrent",
    "find-process-mode",
    "mode",
    "log-level",
    "external-controller",
    "external-controller-pipe",
    "external-controller-unix",
    "external-controller-cors",
    "secret",
];

/// External controller / UI keys stripped when the external TCP controller is disabled.
const DISABLED_CONTROLLER_PROTECTED: [&str; 5] = [
    "external-controller-tls",
    "external-doh-server",
    "external-ui",
    "external-ui-url",
    "external-ui-name",
];

/// `tun.*` keys owned by runtime injection while TUN is enabled.
const TUN_PROTECTED: [&str; 6] = [
    "stack",
    "auto-route",
    "auto-detect-interface",
    "strict-route",
    "mtu",
    "dns-hijack",
];

/// `dns.*` keys the curated / raw DNS override keeps from the profile.
const DNS_OVERRIDE_PRESERVED: [&str; 2] = ["proxy-server-nameserver", "nameserver-policy"];

#[derive(Debug, Clone)]
enum Field {
    /// A single value at a dotted path.
    Path(Vec<&'static str>),
    /// Every child of the mapping at `key` except `except`.
    Children {
        key: &'static str,
        except: &'static [&'static str],
    },
}

/// Protected field set derived from the runtime settings of one compilation.
#[derive(Debug, Clone)]
pub(crate) struct ProtectedFields {
    fields: Vec<Field>,
}

/// Values captured by [`ProtectedFields::read`].
pub(crate) struct ProtectedValues(Vec<Vec<(String, Option<Value>)>>);

impl ProtectedFields {
    pub(crate) fn for_runtime(runtime: &RuntimeInjectionConfig) -> Self {
        let mut fields: Vec<Field> = ALWAYS_PROTECTED
            .iter()
            .map(|key| Field::Path(vec![key]))
            .collect();
        fields.push(Field::Path(vec!["profile", "store-selected"]));
        fields.push(Field::Path(vec!["profile", "store-fake-ip"]));
        fields.push(Field::Path(vec!["tun", "enable"]));

        if !runtime.external_controller.enabled {
            fields.extend(
                DISABLED_CONTROLLER_PROTECTED
                    .iter()
                    .map(|key| Field::Path(vec![key])),
            );
        }

        if runtime.tun_enabled {
            fields.extend(
                TUN_PROTECTED
                    .iter()
                    .map(|key| Field::Path(vec!["tun", key])),
            );
            if !runtime.tun.route_exclude_address.is_empty() {
                fields.push(Field::Path(vec!["tun", "route-exclude-address"]));
            }
            if !runtime.tun.exclude_interface.is_empty() {
                fields.push(Field::Path(vec!["tun", "exclude-interface"]));
            }
            if !runtime.tun.include_interface.is_empty() {
                fields.push(Field::Path(vec!["tun", "include-interface"]));
            }
            if runtime
                .tun
                .interface_name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty())
            {
                fields.push(Field::Path(vec!["tun", "device"]));
            }
        }

        if runtime.dns.enabled {
            fields.push(Field::Children {
                key: "dns",
                except: &DNS_OVERRIDE_PRESERVED,
            });
            if !runtime.dns.hosts.is_empty() {
                fields.push(Field::Children {
                    key: "hosts",
                    except: &[],
                });
            }
        } else if runtime.tun_enabled {
            fields.push(Field::Path(vec!["dns", "enable"]));
            fields.push(Field::Path(vec!["dns", "ipv6"]));
        }

        if matches!(
            runtime.effective_sniffer_mode(),
            verve_config::SnifferMode::On | verve_config::SnifferMode::Off
        ) {
            fields.push(Field::Path(vec!["sniffer", "enable"]));
        }

        Self { fields }
    }

    /// Captures the current value of every protected field in `doc`.
    pub(crate) fn read(&self, doc: &Value) -> ProtectedValues {
        ProtectedValues(
            self.fields
                .iter()
                .map(|field| read_field(field, doc))
                .collect(),
        )
    }

    /// Dotted paths of protected fields whose value differs between `before` and `doc`.
    pub(crate) fn changed(&self, before: &ProtectedValues, doc: &Value) -> Vec<String> {
        let after = self.read(doc);
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for (old_entries, new_entries) in before.0.iter().zip(after.0.iter()) {
            for path in diff_entries(old_entries, new_entries) {
                if seen.insert(path.clone()) {
                    out.push(path);
                }
            }
        }
        out
    }
}

fn read_field(field: &Field, doc: &Value) -> Vec<(String, Option<Value>)> {
    match field {
        Field::Path(path) => {
            let mut cursor = Some(doc);
            for segment in path {
                cursor = cursor.and_then(|value| value.get(segment));
            }
            vec![(path.join("."), cursor.cloned())]
        }
        Field::Children { key, except } => match doc.get(key) {
            Some(Value::Object(map)) => children(key, map, except),
            other => vec![((*key).to_owned(), other.cloned())],
        },
    }
}

fn children(key: &str, map: &Map<String, Value>, except: &[&str]) -> Vec<(String, Option<Value>)> {
    map.iter()
        .filter(|(child, _)| !except.contains(&child.as_str()))
        .map(|(child, value)| (format!("{key}.{child}"), Some(value.clone())))
        .collect()
}

/// Paths whose value differs, comparing two `(path, value)` lists. A path missing from one
/// side counts as `None`.
fn diff_entries(
    before: &[(String, Option<Value>)],
    after: &[(String, Option<Value>)],
) -> Vec<String> {
    let lookup = |entries: &[(String, Option<Value>)], path: &str| {
        entries
            .iter()
            .find(|(p, _)| p == path)
            .and_then(|(_, v)| v.clone())
    };
    let mut paths: Vec<&str> = before.iter().map(|(p, _)| p.as_str()).collect();
    for (path, _) in after {
        if !paths.contains(&path.as_str()) {
            paths.push(path);
        }
    }
    paths
        .into_iter()
        .filter(|path| lookup(before, path) != lookup(after, path))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn runtime(tun: bool, dns: bool) -> RuntimeInjectionConfig {
        let dns_config = verve_config::DnsConfig {
            enabled: dns,
            ..verve_config::DnsConfig::default()
        };
        RuntimeInjectionConfig {
            mixed_port: 7897,
            allow_lan: false,
            ipv6: false,
            mode: verve_kernel::ProxyMode::Rule,
            log_level: verve_kernel::LogLevel::Info,
            control_endpoint: verve_kernel::ControlEndpoint::NamedPipe(r"\\.\pipe\t".into()),
            tun_enabled: tun,
            tun: crate::TunInjectionConfig::default(),
            unified_delay: false,
            tcp_concurrent: true,
            sniffer_mode: None,
            find_process_mode: verve_config::DEFAULT_FIND_PROCESS_MODE.to_owned(),
            dns: dns_config,
            external_controller: verve_config::ExternalControllerConfig::default(),
        }
    }

    #[test]
    fn reports_changed_paths_once() {
        let fields = ProtectedFields::for_runtime(&runtime(true, false));
        let before_doc = json!({"mode": "rule", "tun": {"enable": false, "stack": "system"}});
        let before = fields.read(&before_doc);
        let after_doc = json!({
            "mode": "global",
            "secret": "x",
            "tun": {"enable": true, "stack": "system"},
            "dns": {"enable": false},
            "rules": []
        });
        assert_eq!(
            fields.changed(&before, &after_doc),
            ["mode", "secret", "tun.enable", "dns.enable"]
        );
    }

    #[test]
    fn dns_override_protects_children_except_preserved_keys() {
        let fields = ProtectedFields::for_runtime(&runtime(false, true));
        let before_doc = json!({"dns": {"nameserver": ["a"], "nameserver-policy": {}}});
        let before = fields.read(&before_doc);
        let after_doc = json!({
            "dns": {"nameserver": ["b"], "nameserver-policy": {"x": "y"}, "listen": ":53"}
        });
        assert_eq!(
            fields.changed(&before, &after_doc),
            ["dns.nameserver", "dns.listen"]
        );

        let unprotected = ProtectedFields::for_runtime(&runtime(false, false));
        let before = unprotected.read(&before_doc);
        assert!(unprotected.changed(&before, &after_doc).is_empty());
    }
}
