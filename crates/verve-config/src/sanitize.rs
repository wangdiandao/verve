use serde_yaml_ng::Value as YamlValue;

/// Canonical placeholder substituted for secrets, passwords, tokens, and subscription URLs
/// in sanitized diagnostic exports.
pub const REDACTED_PLACEHOLDER: &str = "<REDACTED>";

/// Redacts embedded credentials (`user:pass@`) and query/fragment tokens (`?token=...`, `#...`)
/// from a URL string while leaving non-sensitive scheme/host/path readable for diagnostics.
///
/// Non-URL strings are returned unchanged.
pub fn sanitize_url_credentials_and_query(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some(scheme_idx) = trimmed.find("://") else {
        return trimmed.to_owned();
    };

    let scheme_and_sep = &trimmed[..scheme_idx + 3];
    let rest = &trimmed[scheme_idx + 3..];

    // Split off fragment first, then query.
    let (before_fragment, has_fragment) = match rest.find('#') {
        Some(idx) => (&rest[..idx], true),
        None => (rest, false),
    };
    let (before_query, has_query) = match before_fragment.find('?') {
        Some(idx) => (&before_fragment[..idx], true),
        None => (before_fragment, false),
    };

    // Authority ends at first `/` (if any).
    let (authority, path) = match before_query.find('/') {
        Some(idx) => (&before_query[..idx], &before_query[idx..]),
        None => (before_query, ""),
    };

    let (sanitized_authority, host_only) = match authority.rfind('@') {
        Some(at_idx) => {
            let host_port = &authority[at_idx + 1..];
            (format!("{REDACTED_PLACEHOLDER}@{host_port}"), host_port)
        }
        None => (authority.to_owned(), authority),
    };
    let sanitized_path = sanitize_url_path_tokens(host_only, path);

    let mut out = String::with_capacity(trimmed.len() + 16);
    out.push_str(scheme_and_sep);
    out.push_str(&sanitized_authority);
    out.push_str(&sanitized_path);
    if has_query {
        out.push('?');
        out.push_str(REDACTED_PLACEHOLDER);
    }
    if has_fragment {
        out.push('#');
        out.push_str(REDACTED_PLACEHOLDER);
    }
    out
}

/// Redacts secrets, credentials, private keys, and provider subscription URLs from a YAML
/// document (such as `runtime/active.yaml` or `dns.raw_yaml`) for safe diagnostic export.
///
/// When `raw_yaml` is valid YAML, keys are scrubbed structurally; if parsing fails, a
/// conservative line-oriented fallback redacts sensitive key-value lines so malformed
/// documents still never leak secrets.
pub fn sanitize_yaml_secrets(raw_yaml: &str) -> String {
    if raw_yaml.trim().is_empty() {
        return raw_yaml.to_owned();
    }

    match serde_yaml_ng::from_str::<YamlValue>(raw_yaml) {
        Ok(mut value) => {
            scrub_yaml_value(&mut value, false);
            serde_yaml_ng::to_string(&value)
                .unwrap_or_else(|_| sanitize_yaml_lines_fallback(raw_yaml))
        }
        Err(_) => sanitize_yaml_lines_fallback(raw_yaml),
    }
}

fn scrub_yaml_value(value: &mut YamlValue, inside_provider: bool) {
    match value {
        YamlValue::Mapping(map) => {
            for (key, val) in map.iter_mut() {
                let key_str = key.as_str().unwrap_or_default();
                let key_lower = key_str.to_ascii_lowercase();

                if is_sensitive_yaml_key(&key_lower) {
                    redact_yaml_leaf_or_collection(val);
                    continue;
                }

                if inside_provider && (key_lower == "url" || key_lower == "subscription-url") {
                    redact_yaml_leaf_or_collection(val);
                    continue;
                }

                if key_lower == "headers" {
                    scrub_yaml_headers(val);
                    continue;
                }

                let child_inside_provider = inside_provider
                    || key_lower == "proxy-providers"
                    || key_lower == "rule-providers";
                scrub_yaml_value(val, child_inside_provider);
            }
        }
        YamlValue::Sequence(items) => {
            for item in items.iter_mut() {
                scrub_yaml_value(item, inside_provider);
            }
        }
        YamlValue::String(text) if text.contains("://") => {
            *text = sanitize_url_credentials_and_query(text);
        }
        _ => {}
    }
}

fn scrub_yaml_headers(value: &mut YamlValue) {
    if let YamlValue::Mapping(headers) = value {
        for (key, val) in headers.iter_mut() {
            let key_lower = key.as_str().unwrap_or_default().to_ascii_lowercase();
            if matches!(
                key_lower.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
            ) || is_sensitive_yaml_key(&key_lower)
            {
                redact_yaml_leaf_or_collection(val);
            }
        }
    }
}

fn redact_yaml_leaf_or_collection(value: &mut YamlValue) {
    match value {
        YamlValue::Null => {}
        YamlValue::String(s) if s.is_empty() => {}
        YamlValue::Sequence(items) => {
            for item in items.iter_mut() {
                redact_yaml_leaf_or_collection(item);
            }
        }
        YamlValue::Mapping(map) => {
            for (_, v) in map.iter_mut() {
                redact_yaml_leaf_or_collection(v);
            }
        }
        _ => {
            *value = YamlValue::String(REDACTED_PLACEHOLDER.to_owned());
        }
    }
}

fn is_sensitive_yaml_key(key_lower: &str) -> bool {
    matches!(
        key_lower,
        "secret"
            | "password"
            | "passwd"
            | "passphrase"
            | "token"
            | "uuid"
            | "psk"
            | "auth"
            | "authentication"
            | "auth-str"
            | "auth_str"
            | "pre-shared-key"
            | "pre_shared_key"
            | "preshared-key"
            | "preshared_key"
            | "protocol-param"
            | "protocol_param"
            | "key"
            | "username"
            | "user"
            | "private-key"
            | "private_key"
            | "public-key"
            | "public_key"
            | "short-id"
            | "short_id"
            | "obfs-password"
            | "obfs_password"
            | "authorization"
            | "proxy-authorization"
            | "cookie"
            | "api-key"
            | "api_key"
            | "access-token"
            | "access_token"
            | "client-secret"
            | "client_secret"
            | "backup-passphrase"
            | "backup_passphrase"
    ) || key_lower.contains("secret")
        || key_lower.contains("password")
        || key_lower.contains("passphrase")
        || key_lower.contains("token")
        || key_lower.contains("private-key")
        || key_lower.contains("private_key")
}

fn sanitize_url_path_tokens(host_port: &str, path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let host = host_port
        .split(':')
        .next()
        .unwrap_or(host_port)
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    let is_nextdns = host == "nextdns.io" || host.ends_with(".nextdns.io");

    let mut out = String::with_capacity(path.len() + 16);
    let mut prev_non_empty: Option<&str> = None;
    let mut non_empty_idx = 0usize;

    for (idx, seg) in path.split('/').enumerate() {
        if idx > 0 {
            out.push('/');
        }
        if seg.is_empty() {
            continue;
        }
        let redact = if is_nextdns {
            non_empty_idx == 0 && !seg.eq_ignore_ascii_case("dns-query")
        } else {
            looks_like_path_token(prev_non_empty, seg)
        };
        if redact {
            out.push_str(REDACTED_PLACEHOLDER);
        } else {
            out.push_str(seg);
        }
        prev_non_empty = Some(seg);
        non_empty_idx += 1;
    }
    out
}

fn looks_like_path_token(prev_segment: Option<&str>, segment: &str) -> bool {
    if is_uuid(segment) || is_long_hex(segment) {
        return true;
    }

    if let Some(prev) = prev_segment {
        let prev_lower = prev.to_ascii_lowercase();
        let token_prefix = matches!(
            prev_lower.as_str(),
            "link" | "sub" | "subscribe" | "token" | "secret" | "key" | "auth" | "s"
        );
        if token_prefix
            && segment.len() >= 6
            && !is_common_route_word(segment)
            && !segment.contains('.')
        {
            return true;
        }
    }

    if segment.len() >= 16 && !segment.contains('.') {
        let valid_token_chars = segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'=' | b'+' | b'%'));
        if valid_token_chars {
            let has_digit = segment.bytes().any(|b| b.is_ascii_digit());
            let has_upper = segment.bytes().any(|b| b.is_ascii_uppercase());
            let has_lower = segment.bytes().any(|b| b.is_ascii_lowercase());
            let class_count =
                usize::from(has_digit) + usize::from(has_upper) + usize::from(has_lower);
            if class_count >= 2 || segment.len() >= 24 {
                return true;
            }
        }
    }

    false
}

fn is_common_route_word(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "v1" | "v2"
            | "v3"
            | "api"
            | "clash"
            | "mihomo"
            | "yaml"
            | "client"
            | "download"
            | "get"
            | "dns-query"
            | "resolve"
            | "files"
    )
}

fn is_uuid(seg: &str) -> bool {
    if seg.len() != 36 {
        return false;
    }
    let bytes = seg.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_long_hex(seg: &str) -> bool {
    seg.len() >= 16 && seg.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sanitize_yaml_lines_fallback(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.lines() {
        if let Some((prefix, value)) = line.split_once(':') {
            let key = prefix
                .trim()
                .trim_start_matches('-')
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase();
            let trimmed_val = value.trim();
            if !trimmed_val.is_empty() && (is_sensitive_yaml_key(&key) || key == "url") {
                out.push_str(prefix);
                out.push_str(": \"");
                out.push_str(REDACTED_PLACEHOLDER);
                out.push_str("\"\n");
                continue;
            }
        }
        if line.contains("://") {
            let mut rebuilt = Vec::new();
            for token in line.split_whitespace() {
                if token.contains("://") {
                    rebuilt.push(sanitize_url_credentials_and_query(token));
                } else {
                    rebuilt.push(token.to_owned());
                }
            }
            out.push_str(&rebuilt.join(" "));
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}
