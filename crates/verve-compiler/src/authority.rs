//! App-controlled ("protected") fields that overrides may not change.
//!
//! [`crate::RuntimeInjectionStage`] writes these fields from Verve's settings, so an override
//! that edits them has no effect. The pipeline reads them before and after every override stage
//! and reports each attempted change both as a backward-compatible warning log and as a
//! structured [`IgnoredFieldChange`] tied to that override (with best-effort 1-based line lookup
//! in YAML Merge and JS Script sources).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use verve_kernel::{ControlEndpoint, LogLevel, ProxyMode};

use crate::RuntimeInjectionConfig;
use crate::stages::is_loopback_bind;
use crate::trial::{ValueShape, value_shape};

/// Settings category or core invariant that owns an app-controlled field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityOwner {
    /// Network settings (`mixed-port`, legacy listener ports, `allow-lan`, `bind-address`, `ipv6`, `mode`).
    Network,
    /// Kernel settings (`unified-delay`, `tcp-concurrent`, `find-process-mode`, `log-level`, `sniffer.enable`).
    Kernel,
    /// DNS override settings (`dns.*`, `hosts.*`).
    Dns,
    /// TUN settings (`tun.*` and TUN DNS invariants `dns.enable` / `dns.ipv6` / `dns.enhanced-mode`).
    Tun,
    /// External controller settings (`external-controller*`, `secret`, `external-ui*`, `external-doh-server`).
    ExternalController,
    /// Core runtime persistence invariants (`profile.store-selected`, `profile.store-fake-ip`).
    #[default]
    CoreInvariant,
}

/// Structured record of an override edit that will be overwritten by [`crate::RuntimeInjectionStage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoredFieldChange {
    /// Compiler override stage that attempted the change (for example `"profile-merge"`).
    pub stage: String,
    /// Dotted YAML path of the protected field (for example `"mixed-port"` or `"dns.nameserver"`).
    pub path: String,
    /// Settings category or invariant owning this field.
    #[serde(default)]
    pub owner: AuthorityOwner,
    /// Compact shape of the value written by the override (`None` if deleted).
    #[serde(default)]
    pub attempted: Option<ValueShape>,
    /// Compact shape of the authoritative value that will take effect (`None` if stripped).
    #[serde(default)]
    pub effective: Option<ValueShape>,
    /// 1-based line number in the override source where this key or assignment appears, if located.
    #[serde(default)]
    pub line: Option<usize>,
}

/// Top-level keys always owned by runtime injection, paired with their [`AuthorityOwner`].
const ALWAYS_PROTECTED: [(&str, AuthorityOwner); 17] = [
    ("mixed-port", AuthorityOwner::Network),
    ("port", AuthorityOwner::Network),
    ("socks-port", AuthorityOwner::Network),
    ("redir-port", AuthorityOwner::Network),
    ("tproxy-port", AuthorityOwner::Network),
    ("allow-lan", AuthorityOwner::Network),
    ("ipv6", AuthorityOwner::Network),
    ("unified-delay", AuthorityOwner::Kernel),
    ("tcp-concurrent", AuthorityOwner::Kernel),
    ("find-process-mode", AuthorityOwner::Kernel),
    ("mode", AuthorityOwner::Network),
    ("log-level", AuthorityOwner::Kernel),
    ("external-controller", AuthorityOwner::ExternalController),
    (
        "external-controller-pipe",
        AuthorityOwner::ExternalController,
    ),
    (
        "external-controller-unix",
        AuthorityOwner::ExternalController,
    ),
    (
        "external-controller-cors",
        AuthorityOwner::ExternalController,
    ),
    ("secret", AuthorityOwner::ExternalController),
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

/// `dns.*` keys preserved from the profile in raw YAML mode unless explicitly set in `raw_yaml`.
const DNS_RAW_YAML_PRESERVED: [&str; 2] = ["proxy-server-nameserver", "nameserver-policy"];

/// Fallback `tun.mtu` when `runtime.tun.mtu == 0` (mirrors `stages.rs::DEFAULT_TUN_MTU`).
const DEFAULT_TUN_MTU: u16 = 1500;
/// Fallback `dns.fake-ip-range` (mirrors `stages.rs::DEFAULT_FAKE_IP_RANGE`).
const DEFAULT_FAKE_IP_RANGE: &str = "198.18.0.1/16";
/// Fallback `dns.fake-ip-range6` (mirrors `stages.rs::DEFAULT_FAKE_IP_RANGE6`).
const DEFAULT_FAKE_IP_RANGE6: &str = "fc00::/18";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathCondition {
    /// Any difference between before and after is ignored.
    Always,
    /// Ignored only when the override sets `bind-address` to a non-loopback string while `allow-lan` is false.
    NonLoopbackBindAddress,
    /// Ignored only when the override changes `dns.enhanced-mode` to something other than `redir-host`.
    NonRedirHostEnhancedMode,
}

#[derive(Debug, Clone)]
enum Field {
    /// A single value at a dotted path (segments may be dynamic, e.g. `hosts.<domain>`).
    Path {
        segments: Vec<String>,
        owner: AuthorityOwner,
        condition: PathCondition,
    },
    /// Every child of the mapping at `key` except `except`.
    Children {
        key: &'static str,
        except: Vec<&'static str>,
        owner: AuthorityOwner,
    },
}

/// Parsed raw DNS YAML metadata used to determine exact protected keys and effective shapes.
#[derive(Debug, Clone, Default)]
struct ParsedRawDnsYaml {
    dns_map: Map<String, Value>,
    hosts_map: Option<Map<String, Value>>,
}

/// Protected field set derived from the runtime settings of one compilation.
#[derive(Debug, Clone)]
pub(crate) struct ProtectedFields {
    fields: Vec<Field>,
    runtime: RuntimeInjectionConfig,
    raw_dns_yaml: Option<ParsedRawDnsYaml>,
}

/// Values captured by [`ProtectedFields::read`].
pub(crate) struct ProtectedValues(Vec<Vec<(String, Option<Value>)>>);

impl ProtectedFields {
    pub(crate) fn for_runtime(runtime: &RuntimeInjectionConfig) -> Self {
        let mut fields: Vec<Field> = ALWAYS_PROTECTED
            .iter()
            .map(|(key, owner)| Field::Path {
                segments: vec![(*key).to_owned()],
                owner: *owner,
                condition: PathCondition::Always,
            })
            .collect();

        if !runtime.allow_lan {
            fields.push(Field::Path {
                segments: vec!["bind-address".to_owned()],
                owner: AuthorityOwner::Network,
                condition: PathCondition::NonLoopbackBindAddress,
            });
        }

        fields.push(Field::Path {
            segments: vec!["profile".to_owned(), "store-selected".to_owned()],
            owner: AuthorityOwner::CoreInvariant,
            condition: PathCondition::Always,
        });
        fields.push(Field::Path {
            segments: vec!["profile".to_owned(), "store-fake-ip".to_owned()],
            owner: AuthorityOwner::CoreInvariant,
            condition: PathCondition::Always,
        });
        fields.push(Field::Path {
            segments: vec!["tun".to_owned(), "enable".to_owned()],
            owner: AuthorityOwner::Tun,
            condition: PathCondition::Always,
        });

        if !runtime.external_controller.enabled {
            fields.extend(DISABLED_CONTROLLER_PROTECTED.iter().map(|key| Field::Path {
                segments: vec![(*key).to_owned()],
                owner: AuthorityOwner::ExternalController,
                condition: PathCondition::Always,
            }));
        }

        if runtime.tun_enabled {
            fields.extend(TUN_PROTECTED.iter().map(|key| Field::Path {
                segments: vec!["tun".to_owned(), (*key).to_owned()],
                owner: AuthorityOwner::Tun,
                condition: PathCondition::Always,
            }));
            if !runtime.tun.route_exclude_address.is_empty() {
                fields.push(Field::Path {
                    segments: vec!["tun".to_owned(), "route-exclude-address".to_owned()],
                    owner: AuthorityOwner::Tun,
                    condition: PathCondition::Always,
                });
            }
            if !runtime.tun.exclude_interface.is_empty() {
                fields.push(Field::Path {
                    segments: vec!["tun".to_owned(), "exclude-interface".to_owned()],
                    owner: AuthorityOwner::Tun,
                    condition: PathCondition::Always,
                });
            }
            if !runtime.tun.include_interface.is_empty() {
                fields.push(Field::Path {
                    segments: vec!["tun".to_owned(), "include-interface".to_owned()],
                    owner: AuthorityOwner::Tun,
                    condition: PathCondition::Always,
                });
            }
            if runtime
                .tun
                .interface_name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty())
            {
                fields.push(Field::Path {
                    segments: vec!["tun".to_owned(), "device".to_owned()],
                    owner: AuthorityOwner::Tun,
                    condition: PathCondition::Always,
                });
            }
        }

        let mut raw_dns_yaml = None;
        if runtime.dns.enabled {
            if runtime.dns.mode.eq_ignore_ascii_case("yaml") {
                let parsed = parse_raw_dns_yaml(&runtime.dns.raw_yaml);
                let except: Vec<&'static str> = DNS_RAW_YAML_PRESERVED
                    .iter()
                    .copied()
                    .filter(|key| {
                        parsed
                            .as_ref()
                            .is_none_or(|raw| !raw.dns_map.contains_key(*key))
                    })
                    .collect();
                fields.push(Field::Children {
                    key: "dns",
                    except,
                    owner: AuthorityOwner::Dns,
                });
                if parsed.as_ref().is_some_and(|raw| raw.hosts_map.is_some()) {
                    fields.push(Field::Children {
                        key: "hosts",
                        except: Vec::new(),
                        owner: AuthorityOwner::Dns,
                    });
                }
                raw_dns_yaml = parsed;
            } else {
                // Curated Form mode deep-merges into the profile's existing `dns` mapping:
                // protect ONLY the keys `apply_dns_override` actually overwrites.
                let mut dns_form_keys: Vec<&'static str> = vec![
                    "enable",
                    "ipv6",
                    "use-hosts",
                    "respect-rules",
                    "enhanced-mode",
                ];
                let enhanced_mode = effective_dns_enhanced_mode(&runtime.dns.enhanced_mode);
                if enhanced_mode.eq_ignore_ascii_case("fake-ip") {
                    dns_form_keys.push("fake-ip-range");
                    if runtime.ipv6 {
                        dns_form_keys.push("fake-ip-range6");
                    }
                    if !runtime.dns.fake_ip_filter.is_empty() {
                        dns_form_keys.push("fake-ip-filter");
                    }
                }
                if !runtime.dns.default_nameserver.is_empty() {
                    dns_form_keys.push("default-nameserver");
                }
                if !runtime.dns.nameserver.is_empty() {
                    dns_form_keys.push("nameserver");
                }
                if !runtime.dns.direct_nameserver.is_empty() {
                    dns_form_keys.push("direct-nameserver");
                }
                if !runtime.dns.fallback.is_empty() {
                    dns_form_keys.push("fallback");
                    dns_form_keys.push("fallback-filter");
                }
                for key in dns_form_keys {
                    fields.push(Field::Path {
                        segments: vec!["dns".to_owned(), key.to_owned()],
                        owner: AuthorityOwner::Dns,
                        condition: PathCondition::Always,
                    });
                }

                // Form mode merges `runtime.dns.hosts` per key, preserving unrelated `hosts.*`.
                for host in runtime.dns.hosts.keys() {
                    fields.push(Field::Path {
                        segments: vec!["hosts".to_owned(), host.clone()],
                        owner: AuthorityOwner::Dns,
                        condition: PathCondition::Always,
                    });
                }
            }
        } else if runtime.tun_enabled {
            fields.push(Field::Path {
                segments: vec!["dns".to_owned(), "enable".to_owned()],
                owner: AuthorityOwner::Tun,
                condition: PathCondition::Always,
            });
            fields.push(Field::Path {
                segments: vec!["dns".to_owned(), "ipv6".to_owned()],
                owner: AuthorityOwner::Tun,
                condition: PathCondition::Always,
            });
            fields.push(Field::Path {
                segments: vec!["dns".to_owned(), "enhanced-mode".to_owned()],
                owner: AuthorityOwner::Tun,
                condition: PathCondition::NonRedirHostEnhancedMode,
            });
        }

        if matches!(
            runtime.effective_sniffer_mode(),
            verve_config::SnifferMode::On | verve_config::SnifferMode::Off
        ) {
            fields.push(Field::Path {
                segments: vec!["sniffer".to_owned(), "enable".to_owned()],
                owner: AuthorityOwner::Kernel,
                condition: PathCondition::Always,
            });
        }

        Self {
            fields,
            runtime: runtime.clone(),
            raw_dns_yaml,
        }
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

    /// Returns structured [`IgnoredFieldChange`] entries for every protected field whose value
    /// changed between `before` and `doc` (subject to conditional invariants such as
    /// non-loopback `bind-address` and non-`redir-host` `dns.enhanced-mode`).
    pub(crate) fn ignored_changes(
        &self,
        stage: &str,
        source: Option<&str>,
        before: &ProtectedValues,
        doc: &Value,
    ) -> Vec<IgnoredFieldChange> {
        let after = self.read(doc);
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for ((field, old_entries), new_entries) in
            self.fields.iter().zip(before.0.iter()).zip(after.0.iter())
        {
            let owner = field_owner(field);
            let condition = field_condition(field);
            for (path, attempted_val) in diff_entries(old_entries, new_entries, condition) {
                if seen.insert(path.clone()) {
                    let line = source.and_then(|src| locate_override_path_line(stage, src, &path));
                    out.push(IgnoredFieldChange {
                        stage: stage.to_owned(),
                        path: path.clone(),
                        owner,
                        attempted: attempted_val.as_ref().map(value_shape),
                        effective: self.effective_shape(&path),
                        line,
                    });
                }
            }
        }
        out
    }

    /// Dotted paths of protected fields whose value differs between `before` and `doc`.
    #[cfg(test)]
    pub(crate) fn changed(&self, before: &ProtectedValues, doc: &Value) -> Vec<String> {
        self.ignored_changes("test", None, before, doc)
            .into_iter()
            .map(|item| item.path)
            .collect()
    }

    /// Computes the compact [`ValueShape`] of the authoritative value that
    /// [`crate::RuntimeInjectionStage`] will write for `path` (`None` when stripped).
    fn effective_shape(&self, path: &str) -> Option<ValueShape> {
        let r = &self.runtime;
        match path {
            "mixed-port" => Some(ValueShape::Scalar(r.mixed_port.to_string())),
            "port" | "socks-port" | "redir-port" | "tproxy-port" => None,
            "allow-lan" => Some(ValueShape::Scalar(r.allow_lan.to_string())),
            "bind-address" => Some(ValueShape::Scalar("127.0.0.1".to_owned())),
            "ipv6" => Some(ValueShape::Scalar(r.ipv6.to_string())),
            "unified-delay" => Some(ValueShape::Scalar(r.unified_delay.to_string())),
            "tcp-concurrent" => Some(ValueShape::Scalar(r.tcp_concurrent.to_string())),
            "find-process-mode" => {
                let mode = verve_config::normalize_find_process_mode(&r.find_process_mode)
                    .unwrap_or_else(|_| verve_config::DEFAULT_FIND_PROCESS_MODE.to_owned());
                Some(ValueShape::Scalar(mode))
            }
            "mode" => Some(ValueShape::Scalar(proxy_mode_str(r.mode).to_owned())),
            "log-level" => Some(ValueShape::Scalar(log_level_str(r.log_level).to_owned())),
            "profile.store-selected" | "profile.store-fake-ip" => {
                Some(ValueShape::Scalar("true".to_owned()))
            }
            "external-controller" => {
                if r.external_controller.enabled {
                    Some(ValueShape::Scalar(
                        r.external_controller.listen_addr.trim().to_owned(),
                    ))
                } else {
                    None
                }
            }
            "external-controller-pipe" => match &r.control_endpoint {
                ControlEndpoint::NamedPipe(pipe) => Some(ValueShape::Scalar(pipe.clone())),
                ControlEndpoint::UnixSocket(_) => None,
            },
            "external-controller-unix" => match &r.control_endpoint {
                ControlEndpoint::UnixSocket(p) => {
                    Some(ValueShape::Scalar(p.to_string_lossy().into_owned()))
                }
                ControlEndpoint::NamedPipe(_) => None,
            },
            "external-controller-cors" => {
                if r.external_controller.enabled {
                    Some(ValueShape::Map(2))
                } else {
                    None
                }
            }
            "secret" => {
                if r.external_controller.enabled {
                    // Never surface plaintext controller secret in diagnostics.
                    Some(ValueShape::Scalar("••••".to_owned()))
                } else {
                    None
                }
            }
            "external-controller-tls"
            | "external-doh-server"
            | "external-ui"
            | "external-ui-url"
            | "external-ui-name" => None,
            "tun.enable" => Some(ValueShape::Scalar(r.tun_enabled.to_string())),
            "tun.stack" => {
                let stack = if r.tun.stack.trim().is_empty() {
                    "mips".to_owned()
                } else {
                    r.tun.stack.trim().to_ascii_lowercase()
                };
                Some(ValueShape::Scalar(stack))
            }
            "tun.auto-route" => Some(ValueShape::Scalar(r.tun.auto_route.to_string())),
            "tun.auto-detect-interface" => Some(ValueShape::Scalar(
                r.tun.effective_auto_detect_interface().to_string(),
            )),
            "tun.strict-route" => Some(ValueShape::Scalar(r.tun.strict_route.to_string())),
            "tun.mtu" => {
                let mtu = if r.tun.mtu == 0 {
                    DEFAULT_TUN_MTU
                } else {
                    r.tun.mtu
                };
                Some(ValueShape::Scalar(mtu.to_string()))
            }
            "tun.dns-hijack" => {
                let len = if r.tun.dns_hijack.is_empty() {
                    2
                } else {
                    r.tun.dns_hijack.len()
                };
                Some(ValueShape::List(len))
            }
            "tun.route-exclude-address" => {
                Some(ValueShape::List(r.tun.route_exclude_address.len()))
            }
            "tun.exclude-interface" => Some(ValueShape::List(r.tun.exclude_interface.len())),
            "tun.include-interface" => Some(ValueShape::List(r.tun.include_interface.len())),
            "tun.device" => r
                .tun
                .interface_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| ValueShape::Scalar(s.to_owned())),
            "sniffer.enable" => match r.effective_sniffer_mode() {
                verve_config::SnifferMode::On => Some(ValueShape::Scalar("true".to_owned())),
                verve_config::SnifferMode::Off => Some(ValueShape::Scalar("false".to_owned())),
                verve_config::SnifferMode::Auto => None,
            },
            "dns" => self
                .raw_dns_yaml
                .as_ref()
                .map(|raw| ValueShape::Map(raw.dns_map.len().max(1))),
            "hosts" => self
                .raw_dns_yaml
                .as_ref()
                .and_then(|raw| raw.hosts_map.as_ref())
                .map(|m| ValueShape::Map(m.len())),
            other => {
                if let Some(dns_key) = other.strip_prefix("dns.") {
                    self.effective_dns_key_shape(dns_key)
                } else if let Some(host_key) = other.strip_prefix("hosts.") {
                    self.effective_host_key_shape(host_key)
                } else {
                    None
                }
            }
        }
    }

    fn effective_dns_key_shape(&self, key: &str) -> Option<ValueShape> {
        let r = &self.runtime;
        if r.dns.enabled {
            if r.dns.mode.eq_ignore_ascii_case("yaml") {
                if let Some(raw) = &self.raw_dns_yaml
                    && let Some(val) = raw.dns_map.get(key)
                {
                    return Some(value_shape(val));
                }
                return match key {
                    "enable" => Some(ValueShape::Scalar("true".to_owned())),
                    "ipv6" => Some(ValueShape::Scalar(r.ipv6.to_string())),
                    _ => None,
                };
            }
            return match key {
                "enable" | "use-hosts" => Some(ValueShape::Scalar("true".to_owned())),
                "ipv6" => Some(ValueShape::Scalar(r.ipv6.to_string())),
                "respect-rules" => Some(ValueShape::Scalar(r.dns.respect_rules.to_string())),
                "enhanced-mode" => Some(ValueShape::Scalar(effective_dns_enhanced_mode(
                    &r.dns.enhanced_mode,
                ))),
                "fake-ip-range" => {
                    let range = if r.dns.fake_ip_range.trim().is_empty() {
                        DEFAULT_FAKE_IP_RANGE.to_owned()
                    } else {
                        r.dns.fake_ip_range.trim().to_owned()
                    };
                    Some(ValueShape::Scalar(range))
                }
                "fake-ip-range6" => Some(ValueShape::Scalar(DEFAULT_FAKE_IP_RANGE6.to_owned())),
                "fake-ip-filter" => Some(ValueShape::List(r.dns.fake_ip_filter.len())),
                "default-nameserver" => Some(ValueShape::List(r.dns.default_nameserver.len())),
                "nameserver" => Some(ValueShape::List(r.dns.nameserver.len())),
                "direct-nameserver" => Some(ValueShape::List(r.dns.direct_nameserver.len())),
                "fallback" => Some(ValueShape::List(r.dns.fallback.len())),
                "fallback-filter" => Some(ValueShape::Map(
                    if r.dns.effective_fallback_filter_geoip() {
                        3
                    } else {
                        2
                    },
                )),
                _ => None,
            };
        }
        if r.tun_enabled {
            return match key {
                "enable" => Some(ValueShape::Scalar("true".to_owned())),
                "ipv6" => Some(ValueShape::Scalar(r.ipv6.to_string())),
                "enhanced-mode" => Some(ValueShape::Scalar("fake-ip".to_owned())),
                _ => None,
            };
        }
        None
    }

    fn effective_host_key_shape(&self, host: &str) -> Option<ValueShape> {
        let r = &self.runtime;
        if !r.dns.enabled {
            return None;
        }
        if r.dns.mode.eq_ignore_ascii_case("yaml") {
            return self
                .raw_dns_yaml
                .as_ref()
                .and_then(|raw| raw.hosts_map.as_ref())
                .and_then(|map| map.get(host))
                .map(value_shape);
        }
        r.dns
            .hosts
            .get(host)
            .map(|target| ValueShape::Scalar(target.clone()))
    }
}

/// Best-effort 1-based line locator for a dotted field `path` inside a YAML Merge or JS Script
/// override source, dispatching by compiler stage name.
#[must_use]
pub fn locate_override_path_line(stage: &str, source: &str, path: &str) -> Option<usize> {
    if stage.contains("script") {
        locate_script_path_line(source, path)
    } else {
        locate_yaml_path_line(source, path)
    }
}

/// Best-effort 1-based line locator for a 1- or 2-level dotted YAML path (for example
/// `"mixed-port"`, `"dns.nameserver"`, or `"hosts.api.example.com"`) in a YAML document.
#[must_use]
pub fn locate_yaml_path_line(source: &str, path: &str) -> Option<usize> {
    let (top_key, child_key) = match path.split_once('.') {
        Some((top, rest)) => (top, Some(rest)),
        None => (path, None),
    };

    let mut top_line: Option<usize> = None;
    let mut in_section = false;
    let mut section_indent: Option<usize> = None;

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_prefix('\u{feff}').unwrap_or(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();

        if indent == 0 {
            if let Some(key) = parse_yaml_mapping_key(trimmed) {
                if key == top_key {
                    if child_key.is_none() {
                        return Some(line_no);
                    }
                    top_line = Some(line_no);
                    in_section = true;
                    section_indent = None;
                } else {
                    in_section = false;
                    section_indent = None;
                }
            } else {
                in_section = false;
                section_indent = None;
            }
            continue;
        }

        if in_section && let Some(target_child) = child_key {
            if trimmed.starts_with('-') {
                continue;
            }
            let expected_indent = *section_indent.get_or_insert(indent);
            if indent == expected_indent
                && let Some(key) = parse_yaml_mapping_key(trimmed)
                && key == target_child
            {
                return Some(line_no);
            }
        }
    }

    top_line
}

/// Best-effort 1-based line locator for a dotted field `path` in a JavaScript override script
/// (matching `config.<key>`, `config["<key>"]`, `config['<key>']`, nested property assignments,
/// and object literal keys).
#[must_use]
pub fn locate_script_path_line(source: &str, path: &str) -> Option<usize> {
    let (top_key, child_key) = match path.split_once('.') {
        Some((top, rest)) => (top, Some(rest)),
        None => (path, None),
    };

    let mut top_fallback: Option<usize> = None;
    let mut child_fallback: Option<usize> = None;

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('*') {
            continue;
        }
        let code = strip_js_line_comment(raw_line);
        let has_top = js_line_mentions_key(code, top_key);
        match child_key {
            None => {
                if js_line_has_config_access(code, top_key) {
                    return Some(line_no);
                }
                if top_fallback.is_none()
                    && has_top
                    && js_line_is_key_assignment_or_prop(code, top_key)
                {
                    top_fallback = Some(line_no);
                }
            }
            Some(child) => {
                let has_child = js_line_mentions_key(code, child);
                if has_top && has_child {
                    return Some(line_no);
                }
                if child_fallback.is_none()
                    && has_child
                    && js_line_is_key_assignment_or_prop(code, child)
                {
                    child_fallback = Some(line_no);
                }
                if top_fallback.is_none() && has_top {
                    top_fallback = Some(line_no);
                }
            }
        }
    }

    child_fallback.or(top_fallback)
}

fn parse_yaml_mapping_key(trimmed: &str) -> Option<&str> {
    if trimmed.starts_with('-') {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let after = rest[end + 1..].trim_start();
        if after.starts_with(':') {
            return Some(&rest[..end]);
        }
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        let end = rest.find('\'')?;
        let after = rest[end + 1..].trim_start();
        if after.starts_with(':') {
            return Some(&rest[..end]);
        }
        return None;
    }
    let colon = trimmed.find(':')?;
    // Ensure `:` is a YAML key separator (end-of-line or followed by whitespace).
    let after = &trimmed[colon + 1..];
    if !after.is_empty() && !after.starts_with([' ', '\t']) {
        return None;
    }
    let key = trimmed[..colon].trim();
    (!key.is_empty()).then_some(key)
}

fn strip_js_line_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if (in_single || in_double) && b == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = !in_single;
        } else if !in_single && b == b'"' {
            in_double = !in_double;
        } else if !in_single && !in_double && b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn js_line_has_config_access(code: &str, key: &str) -> bool {
    let patterns = [
        format!("config.{key}"),
        format!("config[\"{key}\"]"),
        format!("config['{key}']"),
        format!("config[`{key}`]"),
    ];
    patterns.iter().any(|pat| {
        code.match_indices(pat).any(|(start, matched)| {
            let after = &code[start + matched.len()..];
            if pat.starts_with("config.") {
                after
                    .chars()
                    .next()
                    .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            } else {
                true
            }
        })
    })
}

fn js_line_mentions_key(code: &str, key: &str) -> bool {
    if code.contains(&format!("[\"{key}\"]"))
        || code.contains(&format!("['{key}']"))
        || code.contains(&format!("[`{key}`]"))
        || code.contains(&format!("\"{key}\""))
        || code.contains(&format!("'{key}'"))
    {
        return true;
    }
    // Dotted member `.key` or object property `key:` with identifier boundaries.
    let dot_pat = format!(".{key}");
    if code.match_indices(&dot_pat).any(|(start, matched)| {
        code[start + matched.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '-'))
    }) {
        return true;
    }
    code.match_indices(key).any(|(start, matched)| {
        let prev_ok = code[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '-'));
        let after = code[start + matched.len()..].trim_start();
        prev_ok && after.starts_with(':')
    })
}

fn js_line_is_key_assignment_or_prop(code: &str, key: &str) -> bool {
    code.contains('=')
        || code.contains("delete ")
        || code.contains(&format!("\"{key}\":"))
        || code.contains(&format!("'{key}':"))
        || code.contains(&format!("{key}:"))
}

fn parse_raw_dns_yaml(raw_yaml: &str) -> Option<ParsedRawDnsYaml> {
    let stripped = raw_yaml.strip_prefix('\u{feff}').unwrap_or(raw_yaml).trim();
    if stripped.is_empty() {
        return None;
    }
    let parsed: Value = serde_yaml_ng::from_str(stripped).ok()?;
    let mut root = match parsed {
        Value::Object(map) => map,
        _ => return None,
    };
    let hosts_map = root.remove("hosts").and_then(|v| match v {
        Value::Object(map) => Some(map),
        _ => None,
    });
    let dns_map = match root.remove("dns") {
        Some(Value::Object(map)) => map,
        Some(_) => return None,
        None => root,
    };
    Some(ParsedRawDnsYaml { dns_map, hosts_map })
}

fn effective_dns_enhanced_mode(raw: &str) -> String {
    if raw.trim().is_empty() {
        "fake-ip".to_owned()
    } else {
        raw.trim().to_owned()
    }
}

fn field_owner(field: &Field) -> AuthorityOwner {
    match field {
        Field::Path { owner, .. } | Field::Children { owner, .. } => *owner,
    }
}

fn field_condition(field: &Field) -> PathCondition {
    match field {
        Field::Path { condition, .. } => *condition,
        Field::Children { .. } => PathCondition::Always,
    }
}

fn read_field(field: &Field, doc: &Value) -> Vec<(String, Option<Value>)> {
    match field {
        Field::Path { segments, .. } => {
            let mut cursor = Some(doc);
            for segment in segments {
                cursor = cursor.and_then(|value| value.get(segment.as_str()));
            }
            vec![(segments.join("."), cursor.cloned())]
        }
        Field::Children { key, except, .. } => match doc.get(*key) {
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
    condition: PathCondition,
) -> Vec<(String, Option<Value>)> {
    let before_map: BTreeMap<&str, Option<&Value>> = before
        .iter()
        .map(|(p, v)| (p.as_str(), v.as_ref()))
        .collect();
    let after_map: BTreeMap<&str, Option<&Value>> = after
        .iter()
        .map(|(p, v)| (p.as_str(), v.as_ref()))
        .collect();

    let mut paths: Vec<&str> = before.iter().map(|(p, _)| p.as_str()).collect();
    for (path, _) in after {
        if !paths.contains(&path.as_str()) {
            paths.push(path);
        }
    }

    paths
        .into_iter()
        .filter_map(|path| {
            let old_val = before_map.get(path).copied().flatten();
            let new_val = after_map.get(path).copied().flatten();
            if old_val == new_val {
                return None;
            }
            let ignored = match condition {
                PathCondition::Always => true,
                PathCondition::NonLoopbackBindAddress => new_val
                    .and_then(Value::as_str)
                    .is_some_and(|addr| !is_loopback_bind(addr)),
                PathCondition::NonRedirHostEnhancedMode => !new_val
                    .and_then(Value::as_str)
                    .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("redir-host")),
            };
            ignored.then(|| (path.to_owned(), new_val.cloned()))
        })
        .collect()
}

fn proxy_mode_str(mode: ProxyMode) -> &'static str {
    match mode {
        ProxyMode::Rule => "rule",
        ProxyMode::Global => "global",
        ProxyMode::Direct => "direct",
    }
}

fn log_level_str(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Debug => "debug",
        LogLevel::Info => "info",
        LogLevel::Warning => "warning",
        LogLevel::Error => "error",
        LogLevel::Silent => "silent",
    }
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
    fn reports_changed_paths_once_with_owners_and_effective_shapes() {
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
        let changes = fields.ignored_changes("profile-merge", None, &before, &after_doc);
        let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["mode", "secret", "tun.enable", "dns.enable"]);
        assert_eq!(changes[0].owner, AuthorityOwner::Network);
        assert_eq!(
            changes[0].effective,
            Some(ValueShape::Scalar("rule".into()))
        );
        assert_eq!(changes[1].owner, AuthorityOwner::ExternalController);
        assert_eq!(changes[1].effective, None);
        assert_eq!(changes[2].owner, AuthorityOwner::Tun);
        assert_eq!(changes[3].owner, AuthorityOwner::Tun);
    }

    #[test]
    fn dns_form_mode_only_protects_form_overwritten_keys_and_configured_hosts() {
        let mut rt = runtime(false, true);
        rt.dns.mode = "form".into();
        rt.dns.fallback.clear();
        rt.dns
            .hosts
            .insert("corp.internal".into(), "10.0.0.10".into());

        let fields = ProtectedFields::for_runtime(&rt);
        let before_doc = json!({
            "dns": {
                "nameserver": ["a"],
                "nameserver-policy": {},
                "prefer-h3": false
            },
            "hosts": {
                "corp.internal": "10.0.0.1"
            }
        });
        let before = fields.read(&before_doc);
        let after_doc = json!({
            "dns": {
                "nameserver": ["b"],
                "nameserver-policy": {"x": "y"},
                "prefer-h3": true,
                "cache-algorithm": "arc",
                "listen": ":53",
                "fallback": ["https://1.1.1.1/dns-query"]
            },
            "hosts": {
                "corp.internal": "10.0.0.2",
                "custom.lan": "192.168.1.50"
            }
        });
        // Deep-merged fields (`prefer-h3`, `cache-algorithm`, `listen`, empty `fallback`) and
        // unrelated `hosts.custom.lan` must NOT be falsely flagged.
        assert_eq!(
            fields.changed(&before, &after_doc),
            ["dns.nameserver", "hosts.corp.internal"]
        );
    }

    #[test]
    fn dns_yaml_mode_protects_dns_children_and_only_protects_hosts_when_raw_yaml_defines_hosts() {
        let mut rt = runtime(false, true);
        rt.dns.mode = "yaml".into();
        rt.dns.raw_yaml = "dns:\n  enable: true\n  listen: 0.0.0.0:1053\n".into();
        rt.dns
            .hosts
            .insert("ignored-in-yaml.lan".into(), "1.2.3.4".into());

        let fields = ProtectedFields::for_runtime(&rt);
        let before_doc = json!({"dns": {"nameserver-policy": {}}, "hosts": {}});
        let before = fields.read(&before_doc);
        let after_doc = json!({
            "dns": {"nameserver-policy": {"a": "b"}, "listen": ":53", "prefer-h3": true},
            "hosts": {"custom.lan": "10.0.0.5"}
        });
        assert_eq!(
            fields.changed(&before, &after_doc),
            ["dns.listen", "dns.prefer-h3"]
        );

        // When raw YAML includes top-level `hosts:`, `hosts.*` IS protected.
        rt.dns.raw_yaml = "dns:\n  enable: true\nhosts:\n  api.local: 127.0.0.1\n".into();
        let fields_with_hosts = ProtectedFields::for_runtime(&rt);
        let before2 = fields_with_hosts.read(&before_doc);
        assert_eq!(
            fields_with_hosts.changed(&before2, &after_doc),
            ["dns.listen", "dns.prefer-h3", "hosts.custom.lan"]
        );
    }

    #[test]
    fn bind_address_and_tun_dns_enhanced_mode_drifts_are_protected() {
        // 1. `bind-address` non-loopback is overwritten when `allow_lan == false`, while loopback is allowed.
        let rt_no_lan = runtime(false, false);
        let fields = ProtectedFields::for_runtime(&rt_no_lan);
        let before = fields.read(&json!({}));
        assert_eq!(
            fields.changed(&before, &json!({"bind-address": "*"})),
            ["bind-address"]
        );
        assert!(
            fields
                .changed(&before, &json!({"bind-address": "127.0.0.1"}))
                .is_empty()
        );

        let mut rt_lan = runtime(false, false);
        rt_lan.allow_lan = true;
        let fields_lan = ProtectedFields::for_runtime(&rt_lan);
        let before_lan = fields_lan.read(&json!({}));
        assert!(
            fields_lan
                .changed(&before_lan, &json!({"bind-address": "*"}))
                .is_empty()
        );

        // 2. Under TUN without DNS override, non-`redir-host` `dns.enhanced-mode` is forced to `fake-ip`,
        //    while explicit `redir-host` is preserved.
        let rt_tun = runtime(true, false);
        let fields_tun = ProtectedFields::for_runtime(&rt_tun);
        let before_tun = fields_tun.read(&json!({"dns": {"enhanced-mode": "redir-host"}}));
        assert_eq!(
            fields_tun.changed(&before_tun, &json!({"dns": {"enhanced-mode": "normal"}})),
            ["dns.enhanced-mode"]
        );
        let before_empty = fields_tun.read(&json!({}));
        assert!(
            fields_tun
                .changed(
                    &before_empty,
                    &json!({"dns": {"enhanced-mode": "redir-host"}})
                )
                .is_empty()
        );
    }

    #[test]
    fn locates_yaml_and_js_override_lines_accurately() {
        let yaml = "\
# comment
mixed-port: 9999
dns:
  prefer-h3: true
  enhanced-mode: normal
hosts:
  api.example.com: 10.0.0.1
";
        assert_eq!(locate_yaml_path_line(yaml, "mixed-port"), Some(2));
        assert_eq!(locate_yaml_path_line(yaml, "dns.enhanced-mode"), Some(5));
        assert_eq!(
            locate_yaml_path_line(yaml, "hosts.api.example.com"),
            Some(7)
        );
        assert_eq!(locate_yaml_path_line(yaml, "tun.enable"), None);

        let js = "\
function main(config) {
  // config.mode = 'direct';
  config['mixed-port'] = 9999;
  config.dns['enhanced-mode'] = 'normal';
  config.mode = 'global';
  return config;
}
";
        assert_eq!(locate_script_path_line(js, "mixed-port"), Some(3));
        assert_eq!(locate_script_path_line(js, "dns.enhanced-mode"), Some(4));
        assert_eq!(locate_script_path_line(js, "mode"), Some(5));
        assert_eq!(locate_script_path_line(js, "tun.enable"), None);
    }
}
