//! Static Mihomo YAML and JavaScript override [`CompletionProvider`] for Verve.

use gpui::{App, Result, Task, Window};
use gpui_base::input::{CompletionProvider, Rope, RopeExt as _};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    TextEdit,
};
use ropey::LineType;
use sum_tree::Bias;

use crate::language::EditorLanguage;

#[derive(Clone, Copy)]
struct StaticCandidate {
    label: &'static str,
    insert_text: &'static str,
    detail: &'static str,
    kind: CompletionItemKind,
}

const YAML_TOP_LEVEL_KEYS: &[StaticCandidate] = &[
    StaticCandidate {
        label: "mixed-port",
        insert_text: "mixed-port: 7890",
        detail: "Mixed HTTP/SOCKS5 inbound port [app-controlled]",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "allow-lan",
        insert_text: "allow-lan: false",
        detail: "Allow LAN connections to inbound ports [app-controlled]",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "mode",
        insert_text: "mode: rule",
        detail: "Routing mode (rule | global | direct) [app-controlled]",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "log-level",
        insert_text: "log-level: info",
        detail: "Kernel log verbosity (silent | error | warning | info | debug) [app-controlled]",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "ipv6",
        insert_text: "ipv6: true",
        detail: "Enable IPv6 inbound/outbound handling [app-controlled]",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "unified-delay",
        insert_text: "unified-delay: true",
        detail: "Normalize handshake overhead in latency tests [app-controlled]",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "tcp-concurrent",
        insert_text: "tcp-concurrent: true",
        detail: "Race TCP dials across resolved IPs [app-controlled]",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "find-process-mode",
        insert_text: "find-process-mode: strict",
        detail: "Process matching mode (always | strict | off) [app-controlled]",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "dns",
        insert_text: "dns:\n  enable: true",
        detail: "Mihomo built-in DNS server configuration",
        kind: CompletionItemKind::MODULE,
    },
    StaticCandidate {
        label: "tun",
        insert_text: "tun:\n  enable: true",
        detail: "TUN virtual interface configuration",
        kind: CompletionItemKind::MODULE,
    },
    StaticCandidate {
        label: "proxies",
        insert_text: "proxies:\n  - ",
        detail: "Outbound proxy server definitions",
        kind: CompletionItemKind::FIELD,
    },
    StaticCandidate {
        label: "proxy-groups",
        insert_text: "proxy-groups:\n  - ",
        detail: "Proxy policy groups (select, url-test, fallback, load-balance)",
        kind: CompletionItemKind::FIELD,
    },
    StaticCandidate {
        label: "rules",
        insert_text: "rules:\n  - ",
        detail: "Traffic routing rules evaluated top-to-bottom",
        kind: CompletionItemKind::FIELD,
    },
    StaticCandidate {
        label: "rule-providers",
        insert_text: "rule-providers:\n  ",
        detail: "External rule-set providers",
        kind: CompletionItemKind::MODULE,
    },
    StaticCandidate {
        label: "proxy-providers",
        insert_text: "proxy-providers:\n  ",
        detail: "External proxy-set providers",
        kind: CompletionItemKind::MODULE,
    },
    StaticCandidate {
        label: "hosts",
        insert_text: "hosts:\n  ",
        detail: "Static hostname-to-IP overrides",
        kind: CompletionItemKind::MODULE,
    },
    StaticCandidate {
        label: "sniffer",
        insert_text: "sniffer:\n  enable: true",
        detail: "TLS/HTTP/QUIC domain sniffing configuration",
        kind: CompletionItemKind::MODULE,
    },
    StaticCandidate {
        label: "geodata-mode",
        insert_text: "geodata-mode: false",
        detail: "Use GeoIP/GeoSite .dat files instead of MetaDB (.mmdb)",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "global-client-fingerprint",
        insert_text: "global-client-fingerprint: chrome",
        detail: "Default TLS client fingerprint for outbound nodes (chrome | firefox | safari | random)",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "keep-alive-idle",
        insert_text: "keep-alive-idle: 15",
        detail: "TCP keep-alive idle time in seconds before sending probes",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "keep-alive-interval",
        insert_text: "keep-alive-interval: 15",
        detail: "Interval in seconds between TCP keep-alive probes",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "disable-keep-alive",
        insert_text: "disable-keep-alive: false",
        detail: "Disable TCP keep-alive on outbound connections",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "profile",
        insert_text: "profile:\n  store-selected: true",
        detail: "Runtime state persistence options",
        kind: CompletionItemKind::MODULE,
    },
];

const VERVE_MERGE_DIRECTIVES: &[StaticCandidate] = &[
    StaticCandidate {
        label: "prepend-rules",
        insert_text: "prepend-rules:\n  - ",
        detail: "Verve merge directive: prepend items to rules",
        kind: CompletionItemKind::KEYWORD,
    },
    StaticCandidate {
        label: "append-rules",
        insert_text: "append-rules:\n  - ",
        detail: "Verve merge directive: append items to rules",
        kind: CompletionItemKind::KEYWORD,
    },
    StaticCandidate {
        label: "prepend-proxies",
        insert_text: "prepend-proxies:\n  - ",
        detail: "Verve merge directive: prepend items to proxies",
        kind: CompletionItemKind::KEYWORD,
    },
    StaticCandidate {
        label: "append-proxies",
        insert_text: "append-proxies:\n  - ",
        detail: "Verve merge directive: append items to proxies",
        kind: CompletionItemKind::KEYWORD,
    },
    StaticCandidate {
        label: "prepend-proxy-groups",
        insert_text: "prepend-proxy-groups:\n  - ",
        detail: "Verve merge directive: prepend items to proxy-groups",
        kind: CompletionItemKind::KEYWORD,
    },
    StaticCandidate {
        label: "append-proxy-groups",
        insert_text: "append-proxy-groups:\n  - ",
        detail: "Verve merge directive: append items to proxy-groups",
        kind: CompletionItemKind::KEYWORD,
    },
];

const YAML_DNS_KEYS: &[StaticCandidate] = &[
    StaticCandidate {
        label: "enable",
        insert_text: "enable: true",
        detail: "Enable Mihomo DNS server",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "listen",
        insert_text: "listen: 0.0.0.0:1053",
        detail: "DNS listen address",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "enhanced-mode",
        insert_text: "enhanced-mode: fake-ip",
        detail: "DNS mode (fake-ip | redir-host)",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "fake-ip-range",
        insert_text: "fake-ip-range: 198.18.0.1/16",
        detail: "CIDR pool allocated for Fake-IP answers",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "nameserver",
        insert_text: "nameserver:\n    - ",
        detail: "Primary upstream DNS resolvers",
        kind: CompletionItemKind::FIELD,
    },
    StaticCandidate {
        label: "default-nameserver",
        insert_text: "default-nameserver:\n    - ",
        detail: "Bootstrap IP resolvers for DoH/DoT hostnames",
        kind: CompletionItemKind::FIELD,
    },
    StaticCandidate {
        label: "fallback",
        insert_text: "fallback:\n    - ",
        detail: "Fallback upstream DNS resolvers",
        kind: CompletionItemKind::FIELD,
    },
    StaticCandidate {
        label: "fake-ip-filter",
        insert_text: "fake-ip-filter:\n    - ",
        detail: "Domains bypassed from Fake-IP responses",
        kind: CompletionItemKind::FIELD,
    },
];

const YAML_TUN_KEYS: &[StaticCandidate] = &[
    StaticCandidate {
        label: "enable",
        insert_text: "enable: true",
        detail: "Enable TUN virtual network interface",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "stack",
        insert_text: "stack: mips",
        detail: "TUN network stack (mips | system | gvisor | mixed)",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "auto-route",
        insert_text: "auto-route: true",
        detail: "Automatically manage system routing table",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "strict-route",
        insert_text: "strict-route: true",
        detail: "Enforce strict routing policies for TUN traffic",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "auto-detect-interface",
        insert_text: "auto-detect-interface: true",
        detail: "Automatically bind outbound interface",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "dns-hijack",
        insert_text: "dns-hijack:\n    - any:53",
        detail: "Intercept DNS packets routed through TUN",
        kind: CompletionItemKind::FIELD,
    },
    StaticCandidate {
        label: "mtu",
        insert_text: "mtu: 9000",
        detail: "TUN interface maximum transmission unit",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "route-exclude-address",
        insert_text: "route-exclude-address:\n    - ",
        detail: "CIDR ranges excluded from TUN routing",
        kind: CompletionItemKind::FIELD,
    },
];

const YAML_PROXY_GROUP_KEYS: &[StaticCandidate] = &[
    StaticCandidate {
        label: "name",
        insert_text: "name: ",
        detail: "Proxy group name",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "type",
        insert_text: "type: select",
        detail: "Group strategy (select | url-test | fallback | load-balance)",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "proxies",
        insert_text: "proxies:\n      - ",
        detail: "Static member proxy names",
        kind: CompletionItemKind::FIELD,
    },
    StaticCandidate {
        label: "use",
        insert_text: "use:\n      - ",
        detail: "Referenced proxy-providers",
        kind: CompletionItemKind::FIELD,
    },
    StaticCandidate {
        label: "url",
        insert_text: "url: http://cp.cloudflare.com/generate_204",
        detail: "Health-check probe URL",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "interval",
        insert_text: "interval: 300",
        detail: "Health-check interval in seconds",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "tolerance",
        insert_text: "tolerance: 50",
        detail: "Switch latency threshold in milliseconds",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "lazy",
        insert_text: "lazy: true",
        detail: "Defer health checks until group is used",
        kind: CompletionItemKind::PROPERTY,
    },
];

const YAML_RULE_SNIPPETS: &[StaticCandidate] = &[
    StaticCandidate {
        label: "DOMAIN,",
        insert_text: "DOMAIN,",
        detail: "Exact domain match rule",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "DOMAIN-SUFFIX,",
        insert_text: "DOMAIN-SUFFIX,",
        detail: "Domain suffix match rule",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "DOMAIN-KEYWORD,",
        insert_text: "DOMAIN-KEYWORD,",
        detail: "Domain substring match rule",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "IP-CIDR,",
        insert_text: "IP-CIDR,",
        detail: "IPv4 CIDR range match rule",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "IP-CIDR6,",
        insert_text: "IP-CIDR6,",
        detail: "IPv6 CIDR range match rule",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "GEOIP,",
        insert_text: "GEOIP,",
        detail: "GeoIP country code match rule",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "GEOSITE,",
        insert_text: "GEOSITE,",
        detail: "GeoSite category match rule",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "PROCESS-NAME,",
        insert_text: "PROCESS-NAME,",
        detail: "Local process name match rule",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "RULE-SET,",
        insert_text: "RULE-SET,",
        detail: "External rule-provider match rule",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "MATCH,",
        insert_text: "MATCH,",
        detail: "Final catch-all routing rule",
        kind: CompletionItemKind::SNIPPET,
    },
];

const YAML_ENUM_VALUES: &[StaticCandidate] = &[
    StaticCandidate {
        label: "rule",
        insert_text: "rule",
        detail: "Routing mode: match traffic against rules",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "global",
        insert_text: "global",
        detail: "Routing mode: route all traffic through GLOBAL",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "direct",
        insert_text: "direct",
        detail: "Routing mode: bypass proxies directly",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "select",
        insert_text: "select",
        detail: "Proxy group: manual node selection",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "url-test",
        insert_text: "url-test",
        detail: "Proxy group: auto-select lowest latency node",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "fallback",
        insert_text: "fallback",
        detail: "Proxy group: auto-select first healthy node",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "load-balance",
        insert_text: "load-balance",
        detail: "Proxy group: distribute traffic across healthy nodes",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "fake-ip",
        insert_text: "fake-ip",
        detail: "DNS enhanced-mode: return synthetic Fake-IPs",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "redir-host",
        insert_text: "redir-host",
        detail: "DNS enhanced-mode: resolve real upstream IPs",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "mips",
        insert_text: "mips",
        detail: "TUN stack: Mihomo lightweight zero-copy netstack (default)",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "system",
        insert_text: "system",
        detail: "TUN stack: OS native TCP/IP stack",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "gvisor",
        insert_text: "gvisor",
        detail: "TUN stack: userspace gVisor netstack",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
    StaticCandidate {
        label: "mixed",
        insert_text: "mixed",
        detail: "TUN stack: system TCP + gVisor UDP",
        kind: CompletionItemKind::ENUM_MEMBER,
    },
];

const JS_COMPLETIONS: &[StaticCandidate] = &[
    StaticCandidate {
        label: "function main(config, profileName)",
        insert_text: "function main(config, profileName) {\n  return config;\n}",
        detail: "Verve JavaScript override entrypoint",
        kind: CompletionItemKind::SNIPPET,
    },
    StaticCandidate {
        label: "config.rules",
        insert_text: "config.rules",
        detail: "Mihomo routing rules array",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "config.proxies",
        insert_text: "config.proxies",
        detail: "Mihomo outbound proxies array",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "config['proxy-groups']",
        insert_text: "config['proxy-groups']",
        detail: "Mihomo proxy policy groups array",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "config.dns",
        insert_text: "config.dns",
        detail: "Mihomo DNS configuration object",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "config.tun",
        insert_text: "config.tun",
        detail: "Mihomo TUN configuration object",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "config['mixed-port']",
        insert_text: "config['mixed-port']",
        detail: "Mixed HTTP/SOCKS5 inbound port [app-controlled]",
        kind: CompletionItemKind::PROPERTY,
    },
    StaticCandidate {
        label: "console.log",
        insert_text: "console.log()",
        detail: "Write an info message to Verve script logs",
        kind: CompletionItemKind::METHOD,
    },
    StaticCandidate {
        label: "console.info",
        insert_text: "console.info()",
        detail: "Write an informational log message",
        kind: CompletionItemKind::METHOD,
    },
    StaticCandidate {
        label: "console.warn",
        insert_text: "console.warn()",
        detail: "Write a warning message to script logs",
        kind: CompletionItemKind::METHOD,
    },
    StaticCandidate {
        label: "console.error",
        insert_text: "console.error()",
        detail: "Write an error message to script logs",
        kind: CompletionItemKind::METHOD,
    },
    StaticCandidate {
        label: "Array.isArray",
        insert_text: "Array.isArray()",
        detail: "Check whether a value is an Array",
        kind: CompletionItemKind::METHOD,
    },
    StaticCandidate {
        label: "unshift",
        insert_text: "unshift()",
        detail: "Prepend elements to an array",
        kind: CompletionItemKind::METHOD,
    },
    StaticCandidate {
        label: "push",
        insert_text: "push()",
        detail: "Append elements to an array",
        kind: CompletionItemKind::METHOD,
    },
    StaticCandidate {
        label: "filter",
        insert_text: "filter((item) => )",
        detail: "Return array elements matching predicate",
        kind: CompletionItemKind::METHOD,
    },
    StaticCandidate {
        label: "map",
        insert_text: "map((item) => )",
        detail: "Transform each element in an array",
        kind: CompletionItemKind::METHOD,
    },
];

/// Static Mihomo YAML and JavaScript override [`CompletionProvider`].
pub struct MihomoCompletionProvider {
    language: EditorLanguage,
}

impl MihomoCompletionProvider {
    /// Creates a new static completion provider for `language`.
    pub const fn new(language: EditorLanguage) -> Self {
        Self { language }
    }

    /// Computes context-aware, prefix-filtered completion items for `text` at byte `offset`
    /// using default English descriptions.
    pub fn complete_at(&self, text: &Rope, offset: usize) -> Vec<CompletionItem> {
        self.complete_at_localized(text, offset, false)
    }

    /// Computes context-aware, prefix-filtered completion items with localized descriptions.
    pub fn complete_at_localized(
        &self,
        text: &Rope,
        offset: usize,
        prefer_zh: bool,
    ) -> Vec<CompletionItem> {
        let offset = text.clip_offset(offset.min(text.len()), Bias::Left);
        let mut items = match self.language {
            EditorLanguage::Yaml => complete_yaml(text, offset),
            EditorLanguage::JavaScript => complete_javascript(text, offset),
        };
        if prefer_zh {
            for item in &mut items {
                if let Some(zh) = zh_completion_detail(&item.label) {
                    item.detail = Some(zh.to_owned());
                }
            }
        }
        items
    }
}

impl CompletionProvider for MihomoCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let prefer_zh = crate::labels::editor_labels(cx).prefer_zh_completions;
        let items = self.complete_at_localized(text, offset, prefer_zh);
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        if new_text.is_empty() || new_text.len() > 4 {
            return false;
        }
        new_text.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':' | ',' | '\'')
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum YamlSection {
    TopLevel,
    Dns,
    Tun,
    ProxyGroups,
    Rules,
    Other,
}

fn detect_yaml_section(text: &Rope, current_line_idx: usize, current_indent: usize) -> YamlSection {
    if current_indent == 0 {
        return YamlSection::TopLevel;
    }

    for line_idx in (0..current_line_idx).rev() {
        let Some(line) = text.get_line(line_idx, LineType::LF) else {
            continue;
        };
        let line_str = line.to_string();
        let trimmed = line_str.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = leading_spaces(&line_str);
        if indent < current_indent {
            let key = trimmed
                .trim_start_matches('-')
                .trim_start()
                .split(':')
                .next()
                .unwrap_or("")
                .trim();
            return match key {
                "dns" => YamlSection::Dns,
                "tun" => YamlSection::Tun,
                "proxy-groups" | "prepend-proxy-groups" | "append-proxy-groups" => {
                    YamlSection::ProxyGroups
                }
                "rules" | "prepend-rules" | "append-rules" => YamlSection::Rules,
                _ if indent == 0 => YamlSection::Other,
                _ => continue,
            };
        }
    }
    YamlSection::TopLevel
}

fn leading_spaces(line: &str) -> usize {
    line.bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count()
}

fn complete_yaml(text: &Rope, offset: usize) -> Vec<CompletionItem> {
    let point = text.offset_to_point(offset);
    let line_start = text.line_to_byte_idx(point.row, LineType::LF);
    let line_prefix = text.slice(line_start..offset).to_string();
    let indent = leading_spaces(&line_prefix);

    let token_start_in_line = line_prefix
        .char_indices()
        .rfind(|&(_, ch)| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ',')))
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());
    let prefix = &line_prefix[token_start_in_line..];
    let before_token = line_prefix[..token_start_in_line].trim_end();
    let replace_start = line_start + token_start_in_line;

    let section = detect_yaml_section(text, point.row, indent);
    let is_value_position = before_token.ends_with(':');
    let is_list_item =
        before_token == "-" || before_token.ends_with("- ") || before_token.ends_with('-');

    let mut pool: Vec<&StaticCandidate> = Vec::new();
    if is_value_position {
        pool.extend(YAML_ENUM_VALUES.iter());
    } else if section == YamlSection::Rules || (is_list_item && section != YamlSection::ProxyGroups)
    {
        pool.extend(YAML_RULE_SNIPPETS.iter());
        if section == YamlSection::ProxyGroups {
            pool.extend(YAML_PROXY_GROUP_KEYS.iter());
        }
    } else {
        match section {
            YamlSection::TopLevel => {
                pool.extend(YAML_TOP_LEVEL_KEYS.iter());
                pool.extend(VERVE_MERGE_DIRECTIVES.iter());
            }
            YamlSection::Dns => pool.extend(YAML_DNS_KEYS.iter()),
            YamlSection::Tun => pool.extend(YAML_TUN_KEYS.iter()),
            YamlSection::ProxyGroups => pool.extend(YAML_PROXY_GROUP_KEYS.iter()),
            YamlSection::Rules => pool.extend(YAML_RULE_SNIPPETS.iter()),
            YamlSection::Other => {
                pool.extend(YAML_TOP_LEVEL_KEYS.iter());
                pool.extend(YAML_ENUM_VALUES.iter());
            }
        }
    }

    build_filtered_items(text, replace_start, offset, prefix, &pool)
}

fn complete_javascript(text: &Rope, offset: usize) -> Vec<CompletionItem> {
    let point = text.offset_to_point(offset);
    let line_start = text.line_to_byte_idx(point.row, LineType::LF);
    let line_prefix = text.slice(line_start..offset).to_string();

    let token_start_in_line = line_prefix
        .char_indices()
        .rfind(|&(_, ch)| {
            !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '[' | '\'' | '-' | ']'))
        })
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());
    let prefix = &line_prefix[token_start_in_line..];
    let replace_start = line_start + token_start_in_line;

    // When completing a method after `.` on an arbitrary receiver (e.g. `arr.unsh`),
    // replace only the identifier after the last dot for standalone array methods.
    let dot_member = prefix
        .rfind('.')
        .map(|dot_idx| (replace_start + dot_idx + 1, &prefix[dot_idx + 1..]));

    let mut items = Vec::new();
    let prefix_lower = prefix.to_ascii_lowercase();

    for candidate in JS_COMPLETIONS {
        let label_lower = candidate.label.to_ascii_lowercase();
        let is_qualified = candidate.label.contains('.') || candidate.label.contains('[');
        if prefix.is_empty() || label_lower.starts_with(&prefix_lower) {
            items.push((
                0u8,
                candidate.label,
                make_completion_item(text, replace_start, offset, candidate),
            ));
        } else if !is_qualified
            && let Some((member_start, member_prefix)) = dot_member
            && (member_prefix.is_empty()
                || label_lower.starts_with(&member_prefix.to_ascii_lowercase()))
        {
            items.push((
                1u8,
                candidate.label,
                make_completion_item(text, member_start, offset, candidate),
            ));
        } else if !prefix.is_empty() && label_lower.contains(&prefix_lower) {
            items.push((
                2u8,
                candidate.label,
                make_completion_item(text, replace_start, offset, candidate),
            ));
        }
    }

    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    items.into_iter().map(|(_, _, item)| item).collect()
}

fn build_filtered_items(
    text: &Rope,
    replace_start: usize,
    replace_end: usize,
    prefix: &str,
    pool: &[&StaticCandidate],
) -> Vec<CompletionItem> {
    let prefix_lower = prefix.to_ascii_lowercase();
    let mut ranked: Vec<(u8, &str, CompletionItem)> = Vec::new();

    for candidate in pool {
        let label_lower = candidate.label.to_ascii_lowercase();
        let rank = if prefix_lower.is_empty() || label_lower.starts_with(&prefix_lower) {
            0
        } else if label_lower.contains(&prefix_lower) {
            1
        } else {
            continue;
        };
        ranked.push((
            rank,
            candidate.label,
            make_completion_item(text, replace_start, replace_end, candidate),
        ));
    }

    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    ranked.into_iter().map(|(_, _, item)| item).collect()
}

fn make_completion_item(
    text: &Rope,
    replace_start: usize,
    replace_end: usize,
    candidate: &StaticCandidate,
) -> CompletionItem {
    let start_pos = text.offset_to_position(replace_start);
    let end_pos = text.offset_to_position(replace_end);
    CompletionItem {
        label: candidate.label.to_string(),
        kind: Some(candidate.kind),
        detail: Some(candidate.detail.to_string()),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
            range: lsp_types::Range::new(start_pos, end_pos),
            new_text: candidate.insert_text.to_string(),
        })),
        ..Default::default()
    }
}

fn zh_completion_detail(label: &str) -> Option<&'static str> {
    Some(match label {
        "mixed-port" => "HTTP/SOCKS5 混合入站端口 [app-controlled]",
        "allow-lan" => "允许局域网设备连接入站端口 [app-controlled]",
        "mode" => "全局代理模式（rule | global | direct）[app-controlled]",
        "log-level" => "内核日志级别（silent | error | warning | info | debug）[app-controlled]",
        "ipv6" => "启用 IPv6 入站与出站支持 [app-controlled]",
        "unified-delay" => "测速时消除握手开销差异 [app-controlled]",
        "tcp-concurrent" => "对解析出的多个 IP 并发建立 TCP 连接 [app-controlled]",
        "find-process-mode" => "进程匹配模式（always | strict | off）[app-controlled]",
        "dns" => "Mihomo 内置 DNS 服务配置",
        "tun" => "TUN 虚拟网卡配置",
        "proxies" => "出站代理节点定义列表",
        "proxy-groups" => "代理策略组定义列表",
        "proxy-providers" => "外部代理节点集合",
        "rules" => "流量分流规则列表",
        "rule-providers" => "外部规则集合",
        "hosts" => "静态域名解析映射表",
        "profile" => "持久化选节点与 Fake-IP 缓存设置",
        "sniffer" => "TLS/HTTP/QUIC 域名嗅探设置",
        "geodata-mode" => "使用 GeoSite/GeoIP .dat 数据库格式（替代 MetaDB）",
        "global-client-fingerprint" => {
            "出站节点默认 TLS 客户端指纹（chrome | firefox | safari | random）"
        }
        "keep-alive-idle" => "发送 TCP Keep-Alive 探测前的空闲秒数",
        "keep-alive-interval" => "两次 TCP Keep-Alive 探测之间的间隔秒数",
        "disable-keep-alive" => "禁用出站连接的 TCP Keep-Alive",
        "prepend-rules" => "前置追加到配置开头的规则",
        "append-rules" => "后置追加到配置末尾的规则",
        "prepend-proxies" => "前置追加的代理节点",
        "append-proxies" => "后置追加的代理节点",
        "prepend-proxy-groups" => "前置追加的策略组",
        "append-proxy-groups" => "后置追加的策略组",
        "enable" => "是否启用此功能块",
        "listen" => "DNS 服务监听地址与端口",
        "enhanced-mode" => "DNS 增强模式（fake-ip | redir-host）",
        "fake-ip-range" => "Fake-IP 分配网段",
        "fake-ip-filter" => "跳过 Fake-IP 返回真实 IP 的域名列表",
        "default-nameserver" => "用于解析加密上游 DNS 域名的引导 DNS",
        "nameserver" => "默认上游 DNS 服务器列表",
        "fallback" => "用于防污染回退的备用 DNS 服务器列表",
        "direct-nameserver" => "直连出站域名专用 DNS 列表",
        "use-hosts" => "DNS 解析时读取 hosts 静态映射",
        "use-system-hosts" => "DNS 解析时读取系统 hosts 文件",
        "respect-rules" => "上游 DNS 查询遵循分流规则",
        "stack" => "TUN 网络协议栈（mips | system | gvisor | mixed）",
        "auto-route" => "自动配置系统路由表接管流量",
        "strict-route" => "强制严格路由策略防止流量泄漏",
        "auto-detect-interface" => "自动绑定默认出站物理网卡",
        "dns-hijack" => "劫持经由 TUN 的 DNS 请求",
        "mtu" => "TUN 虚拟网卡最大传输单元",
        "route-exclude-address" => "排除出 TUN 接管的 CIDR 网段",
        "name" => "策略组名称",
        "type" => "策略组类型（select | url-test | fallback | load-balance）",
        "use" => "引用的外部 proxy-providers 名称",
        "url" => "健康检查测速 URL",
        "interval" => "健康检查间隔（秒）",
        "tolerance" => "自动测速切换延迟容差（毫秒）",
        "lazy" => "仅在策略组被使用时才触发测速",
        "DOMAIN," => "精确域名匹配规则",
        "DOMAIN-SUFFIX," => "域名后缀匹配规则",
        "DOMAIN-KEYWORD," => "域名关键词匹配规则",
        "IP-CIDR," => "IPv4 CIDR 网段匹配规则",
        "IP-CIDR6," => "IPv6 CIDR 网段匹配规则",
        "GEOIP," => "按 GeoIP 国家/地区代码匹配",
        "GEOSITE," => "按 GeoSite 域名分类集合匹配",
        "RULE-SET," => "引用外部 rule-providers 规则集",
        "PROCESS-NAME," => "按客户端进程名匹配",
        "MATCH," => "兜底默认规则（位于列表末尾）",
        "function main(config, profileName)" => "Verve JavaScript 覆写入口函数",
        "config.rules" => "Mihomo 分流规则数组",
        "config.proxies" => "Mihomo 出站节点数组",
        "config['proxy-groups']" => "Mihomo 策略组数组",
        "config.dns" => "Mihomo DNS 配置对象",
        "config.tun" => "Mihomo TUN 配置对象",
        "config['mixed-port']" => "HTTP/SOCKS5 混合入站端口 [app-controlled]",
        "console.log" => "输出普通信息到 Verve 脚本日志",
        "console.info" => "输出信息日志到脚本日志",
        "console.warn" => "输出警告信息到脚本日志",
        "console.error" => "输出错误信息到脚本日志",
        "Array.isArray" => "判断值是否为数组",
        "unshift" => "向数组头部插入元素",
        "push" => "向数组尾部追加元素",
        "filter" => "按条件过滤数组元素",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_completions_cover_top_level_merge_nested_rules_and_enums() {
        let provider = MihomoCompletionProvider::new(EditorLanguage::Yaml);

        // Top-level key prefix
        let rope = Rope::from_str("mix");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "mixed-port"));

        // Verve merge directive prefix
        let rope = Rope::from_str("prepend-");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "prepend-rules"));
        assert!(items.iter().any(|item| item.label == "prepend-proxies"));
        assert!(
            items
                .iter()
                .any(|item| item.label == "prepend-proxy-groups")
        );

        // Nested under dns:
        let rope = Rope::from_str("dns:\n  enh");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "enhanced-mode"));
        assert!(!items.iter().any(|item| item.label == "mixed-port"));

        // Nested under tun:
        let rope = Rope::from_str("tun:\n  auto-");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "auto-route"));
        assert!(
            items
                .iter()
                .any(|item| item.label == "auto-detect-interface")
        );

        // Nested under proxy-groups:
        let rope = Rope::from_str("proxy-groups:\n  - name: Proxy\n    tol");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "tolerance"));

        // Rule snippets under rules:
        let rope = Rope::from_str("rules:\n  - DOMAIN-");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "DOMAIN-SUFFIX,"));
        assert!(items.iter().any(|item| item.label == "DOMAIN-KEYWORD,"));

        // Enum values after colon
        let rope = Rope::from_str("mode: fa");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "fallback"));
        assert!(items.iter().any(|item| item.label == "fake-ip"));
    }

    #[test]
    fn javascript_completions_cover_config_console_and_array_helpers() {
        let provider = MihomoCompletionProvider::new(EditorLanguage::JavaScript);

        let rope = Rope::from_str("config.r");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "config.rules"));

        let rope = Rope::from_str("console.");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "console.log"));
        assert!(items.iter().any(|item| item.label == "console.warn"));

        let rope = Rope::from_str("config.rules.unsh");
        let items = provider.complete_at(&rope, rope.len());
        assert!(items.iter().any(|item| item.label == "unshift"));

        let rope = Rope::from_str("func");
        let items = provider.complete_at(&rope, rope.len());
        assert!(
            items
                .iter()
                .any(|item| item.label == "function main(config, profileName)")
        );
    }

    #[test]
    fn completions_handle_non_ascii_prefixes_and_mid_char_offsets_without_panicking() {
        let yaml_provider = MihomoCompletionProvider::new(EditorLanguage::Yaml);
        let yaml_rope = Rope::from_str("name: 机场m");
        let items = yaml_provider.complete_at(&yaml_rope, yaml_rope.len());
        assert!(items.iter().any(|item| item.label == "mixed-port"));
        // Mid-character byte offset inside '机' (bytes 6..9) must clip safely.
        let _ = yaml_provider.complete_at(&yaml_rope, 7);

        let js_provider = MihomoCompletionProvider::new(EditorLanguage::JavaScript);
        let js_rope = Rope::from_str("// 注释🚀config.r");
        let items = js_provider.complete_at(&js_rope, js_rope.len());
        assert!(items.iter().any(|item| item.label == "config.rules"));
        // Mid-character byte offset inside '🚀' must clip safely.
        let _ = js_provider.complete_at(&js_rope, 10);
    }

    #[test]
    fn localized_completions_translate_yaml_and_js_details_for_chinese_locale() {
        let yaml_provider = MihomoCompletionProvider::new(EditorLanguage::Yaml);
        let yaml_rope = Rope::from_str("mix");
        let en_items = yaml_provider.complete_at_localized(&yaml_rope, yaml_rope.len(), false);
        let zh_items = yaml_provider.complete_at_localized(&yaml_rope, yaml_rope.len(), true);
        let en_detail = en_items
            .iter()
            .find(|item| item.label == "mixed-port")
            .and_then(|item| item.detail.as_deref())
            .unwrap_or_default();
        let zh_detail = zh_items
            .iter()
            .find(|item| item.label == "mixed-port")
            .and_then(|item| item.detail.as_deref())
            .unwrap_or_default();
        assert!(en_detail.contains("HTTP"));
        assert!(en_detail.contains("[app-controlled]"));
        assert!(zh_detail.contains("端口"));
        assert!(zh_detail.contains("[app-controlled]"));
        assert_ne!(en_detail, zh_detail);

        // Passthrough Mihomo keys are exposed in static YAML completions without UI settings.
        for (prefix, expected) in [
            ("geodata-", "geodata-mode"),
            ("global-client-", "global-client-fingerprint"),
            ("keep-alive-", "keep-alive-idle"),
            ("keep-alive-int", "keep-alive-interval"),
            ("disable-keep-", "disable-keep-alive"),
        ] {
            let r = Rope::from_str(prefix);
            let items = yaml_provider.complete_at_localized(&r, r.len(), false);
            assert!(
                items.iter().any(|item| item.label == expected),
                "expected completion `{expected}` for prefix `{prefix}`"
            );
        }

        let js_provider = MihomoCompletionProvider::new(EditorLanguage::JavaScript);
        let js_rope = Rope::from_str("console.");
        let zh_js = js_provider.complete_at_localized(&js_rope, js_rope.len(), true);
        let zh_log = zh_js
            .iter()
            .find(|item| item.label == "console.log")
            .and_then(|item| item.detail.as_deref())
            .unwrap_or_default();
        assert!(zh_log.contains("日志"));
    }
}
