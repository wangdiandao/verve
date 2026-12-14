//! Configuration preflight validation using `<mihomo> -t -d <work_dir> -f <path>`.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::process::Command;
use verve_kernel::ConfigDiagnostic;

/// Maximum number of definitive preflight results remembered per kernel client.
const PREFLIGHT_CACHE_CAPACITY: usize = 16;

/// Geo databases in the kernel working directory that influence `mihomo -t` (GEOIP / GEOSITE /
/// IP-ASN rules load them while parsing), so their size and modification time are part of the
/// cache key.
const PREFLIGHT_GEO_FILES: &[&str] = &[
    "Country.mmdb",
    "geoip.metadb",
    "ASN.mmdb",
    "GeoIP.dat",
    "GeoSite.dat",
];

type PreflightResult = Result<(), Vec<ConfigDiagnostic>>;

/// Bounded cache of definitive `mihomo -t` results keyed by a SHA-256 fingerprint of the
/// configuration bytes, the kernel binary (path, size, mtime), the working directory, and the
/// geo databases inside it.
///
/// Only results produced by a completed `mihomo -t` run are cached; spawn failures, missing
/// binaries, and timeouts are always retried.
#[derive(Debug, Default)]
pub(crate) struct PreflightCache {
    entries: Mutex<VecDeque<([u8; 32], PreflightResult)>>,
}

impl PreflightCache {
    /// Runs (or replays a cached) `mihomo -t -d <work_dir> -f <config_path>` preflight.
    pub(crate) async fn run(
        &self,
        binary_path: &Path,
        work_dir: &Path,
        config_path: &Path,
        timeout: Duration,
    ) -> PreflightResult {
        let key = {
            let (binary, work, config) = (
                binary_path.to_path_buf(),
                work_dir.to_path_buf(),
                config_path.to_path_buf(),
            );
            tokio::task::spawn_blocking(move || preflight_fingerprint(&binary, &work, &config))
                .await
                .ok()
                .flatten()
        };

        if let Some(key) = key
            && let Some(cached) = self.lookup(&key)
        {
            tracing::debug!("reusing cached mihomo preflight result");
            return cached;
        }

        let outcome = run_preflight_outcome(binary_path, work_dir, config_path, timeout).await;
        if outcome.definitive
            && let Some(key) = key
        {
            self.insert(key, outcome.result.clone());
        }
        outcome.result
    }

    fn lookup(&self, key: &[u8; 32]) -> Option<PreflightResult> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, result)| result.clone())
    }

    fn insert(&self, key: [u8; 32], result: PreflightResult) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.retain(|(k, _)| *k != key);
        while entries.len() >= PREFLIGHT_CACHE_CAPACITY {
            entries.pop_front();
        }
        entries.push_back((key, result));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

/// Maximum number of local `proxy-providers` / `rule-providers` file references hashed into a
/// single preflight cache fingerprint.
const MAX_FINGERPRINTED_PROVIDER_FILES: usize = 512;

/// Computes the preflight cache key, or `None` when the configuration or binary metadata cannot
/// be read (for example a bare `mihomo` resolved through `PATH`), in which case nothing is cached.
fn preflight_fingerprint(
    binary_path: &Path,
    work_dir: &Path,
    config_path: &Path,
) -> Option<[u8; 32]> {
    fn file_stamp(path: &Path) -> Option<String> {
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        Some(format!("{}:{modified}", meta.len()))
    }

    let yaml = std::fs::read(config_path).ok()?;
    let binary_stamp = file_stamp(binary_path)?;

    let mut hasher = Sha256::new();
    hasher.update(&yaml);
    hasher.update([0]);
    hasher.update(binary_path.as_os_str().as_encoded_bytes());
    hasher.update([0]);
    hasher.update(binary_stamp.as_bytes());
    hasher.update([0]);
    hasher.update(work_dir.as_os_str().as_encoded_bytes());
    for name in PREFLIGHT_GEO_FILES {
        let stamp = file_stamp(&work_dir.join(name)).unwrap_or_else(|| "-".to_owned());
        hasher.update([0]);
        hasher.update(format!("{name}={stamp}").as_bytes());
    }

    if let Ok(yaml_text) = std::str::from_utf8(&yaml) {
        let provider_paths: BTreeSet<PathBuf> = extract_local_provider_paths(yaml_text)
            .into_iter()
            .map(|p| if p.is_absolute() { p } else { work_dir.join(p) })
            .take(MAX_FINGERPRINTED_PROVIDER_FILES)
            .collect();
        for provider_path in provider_paths {
            let stamp = file_stamp(&provider_path).unwrap_or_else(|| "-".to_owned());
            hasher.update([0]);
            hasher.update(b"provider:");
            hasher.update(provider_path.as_os_str().as_encoded_bytes());
            hasher.update(b"=");
            hasher.update(stamp.as_bytes());
        }
    }

    Some(hasher.finalize().into())
}

/// Extracts local `path:` entries referenced inside top-level `proxy-providers` and
/// `rule-providers` YAML sections (supporting both block-style and inline flow-style mappings).
fn extract_local_provider_paths(yaml: &str) -> Vec<PathBuf> {
    let text = yaml.strip_prefix('\u{feff}').unwrap_or(yaml);
    let mut paths = Vec::new();
    let mut in_providers_section = false;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let indent = line
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        if indent == 0 {
            if let Some((key, rest)) = split_yaml_mapping_entry(trimmed) {
                in_providers_section = matches!(key, "proxy-providers" | "rule-providers");
                if in_providers_section && rest.contains('{') {
                    extract_flow_mapping_paths(rest, &mut paths);
                }
            } else {
                in_providers_section = false;
            }
            continue;
        }

        if !in_providers_section {
            continue;
        }

        if let Some((key, rest)) = split_yaml_mapping_entry(trimmed) {
            if key == "path" {
                if let Some(parsed) = parse_yaml_scalar(rest) {
                    paths.push(PathBuf::from(parsed));
                }
            } else if rest.contains('{') {
                extract_flow_mapping_paths(rest, &mut paths);
            }
        } else if trimmed.contains('{') {
            extract_flow_mapping_paths(trimmed, &mut paths);
        }
    }

    paths
}

fn split_yaml_mapping_entry(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start();
    let (key, after_key) = if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        (&rest[..end], &rest[end + 1..])
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        let end = rest.find('\'')?;
        (&rest[..end], &rest[end + 1..])
    } else {
        let colon = trimmed.find(':')?;
        let raw_key = trimmed[..colon].trim();
        if raw_key.is_empty() || raw_key.contains(['{', '}', '[', ']']) {
            return None;
        }
        return Some((raw_key, trimmed[colon + 1..].trim_start()));
    };

    let after_colon = after_key.trim_start().strip_prefix(':')?;
    Some((key, after_colon.trim_start()))
}

fn extract_flow_mapping_paths(mut slice: &str, out: &mut Vec<PathBuf>) {
    while let Some(brace_idx) = slice.find('{') {
        slice = &slice[brace_idx + 1..];
        scan_flow_entries(slice, out);
    }
}

fn scan_flow_entries(mut s: &str, out: &mut Vec<PathBuf>) {
    let mut depth: usize = 0;
    loop {
        s = s.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if s.is_empty() {
            break;
        }
        if let Some(rest) = s.strip_prefix('}') {
            if depth == 0 {
                break;
            }
            depth -= 1;
            s = rest;
            continue;
        }
        if let Some(rest) = s.strip_prefix('{') {
            depth += 1;
            s = rest;
            continue;
        }

        // Read key up to ':' or delimiter.
        let (key, rest) = if let Some(after_q) = s.strip_prefix('"') {
            let Some(end) = after_q.find('"') else { break };
            let key = &after_q[..end];
            let Some(after_colon) = after_q[end + 1..].trim_start().strip_prefix(':') else {
                s = &after_q[end + 1..];
                continue;
            };
            (key, after_colon.trim_start())
        } else if let Some(after_q) = s.strip_prefix('\'') {
            let Some(end) = after_q.find('\'') else { break };
            let key = &after_q[..end];
            let Some(after_colon) = after_q[end + 1..].trim_start().strip_prefix(':') else {
                s = &after_q[end + 1..];
                continue;
            };
            (key, after_colon.trim_start())
        } else {
            let Some(colon) = s.find([':', ',', '}']) else {
                break;
            };
            if s.as_bytes()[colon] != b':' {
                s = &s[colon + 1..];
                continue;
            }
            (s[..colon].trim(), s[colon + 1..].trim_start())
        };

        if let Some(after_brace) = rest.strip_prefix('{') {
            depth += 1;
            s = after_brace;
            continue;
        }

        let (raw_val, after_val) = split_flow_scalar(rest);
        if key == "path"
            && let Some(parsed) = parse_yaml_scalar(raw_val)
        {
            out.push(PathBuf::from(parsed));
        }
        s = after_val;
    }
}

fn split_flow_scalar(s: &str) -> (&str, &str) {
    let bytes = s.as_bytes();
    if bytes.first() == Some(&b'"') {
        let mut idx = 1;
        while idx < bytes.len() {
            if bytes[idx] == b'\\' && idx + 1 < bytes.len() {
                idx += 2;
                continue;
            }
            if bytes[idx] == b'"' {
                return (&s[..=idx], &s[idx + 1..]);
            }
            idx += 1;
        }
        return (s, "");
    }
    if bytes.first() == Some(&b'\'') {
        let mut idx = 1;
        while idx < bytes.len() {
            if bytes[idx] == b'\'' {
                if bytes.get(idx + 1) == Some(&b'\'') {
                    idx += 2;
                    continue;
                }
                return (&s[..=idx], &s[idx + 1..]);
            }
            idx += 1;
        }
        return (s, "");
    }

    let mut bracket_depth: usize = 0;
    for (idx, ch) in s.char_indices() {
        match ch {
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            ',' | '}' if bracket_depth == 0 => return (&s[..idx], &s[idx..]),
            _ => {}
        }
    }
    (s, "")
}

fn parse_yaml_scalar(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let value = if let Some(rest) = trimmed.strip_prefix('"') {
        let mut out = String::with_capacity(rest.len());
        let mut chars = rest.chars();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => break,
                },
                '"' => {
                    closed = true;
                    break;
                }
                _ => out.push(ch),
            }
        }
        if !closed {
            return None;
        }
        out
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        let mut out = String::with_capacity(rest.len());
        let mut chars = rest.chars().peekable();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    closed = true;
                    break;
                }
            } else {
                out.push(ch);
            }
        }
        if !closed {
            return None;
        }
        out
    } else {
        // Strip inline `# comment` only when `#` is preceded by whitespace.
        let mut end = trimmed.len();
        let mut prev_ws = false;
        for (idx, ch) in trimmed.char_indices() {
            if ch == '#' && prev_ws {
                end = idx;
                break;
            }
            prev_ws = ch.is_whitespace();
        }
        let plain = trimmed[..end].trim();
        if plain.is_empty()
            || plain == "~"
            || plain.eq_ignore_ascii_case("null")
            || plain.starts_with('#')
        {
            return None;
        }
        plain.to_owned()
    };

    let clean = value.trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

struct PreflightOutcome {
    result: PreflightResult,
    /// `true` when `mihomo -t` ran to completion, so the result only depends on the inputs.
    definitive: bool,
}

/// Windows process creation flag preventing a flashing console window when spawning `mihomo -t`.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Runs `mihomo -t -d <work_dir> -f <path>` and converts failures into structured diagnostics.
///
/// Fails explicitly when `binary_path` is empty or missing, when `mihomo -t` exits non-zero,
/// OR when stdout/stderr contains fatal Mihomo diagnostics even on a zero exit code.
#[cfg(test)]
pub(crate) async fn run_preflight(
    binary_path: &Path,
    work_dir: &Path,
    config_path: &Path,
    timeout: Duration,
) -> PreflightResult {
    run_preflight_outcome(binary_path, work_dir, config_path, timeout)
        .await
        .result
}

/// Uncached preflight run that also reports whether the result is definitive (cacheable).
async fn run_preflight_outcome(
    binary_path: &Path,
    work_dir: &Path,
    config_path: &Path,
    timeout: Duration,
) -> PreflightOutcome {
    let transient = |message: String| PreflightOutcome {
        result: Err(vec![ConfigDiagnostic {
            line: None,
            column: None,
            message,
        }]),
        definitive: false,
    };
    if binary_path.as_os_str().is_empty() {
        return transient("mihomo binary path is empty; cannot validate configuration".into());
    }
    if (binary_path.is_absolute() || binary_path.components().count() > 1) && !binary_path.exists()
    {
        return transient(format!(
            "mihomo binary not found at `{}`; cannot validate configuration",
            binary_path.display()
        ));
    }

    let mut cmd = Command::new(binary_path);
    cmd.arg("-t")
        .arg("-d")
        .arg(work_dir)
        .arg("-f")
        .arg(config_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => {
            return transient(format!(
                "failed to spawn mihomo preflight `{}`: {err}",
                binary_path.display()
            ));
        }
        Err(_) => {
            return PreflightOutcome {
                result: Err(vec![timeout_diagnostic(timeout)]),
                definitive: false,
            };
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let result = if output.status.success() && !has_fatal_preflight_output(&stdout, &stderr) {
        Ok(())
    } else {
        Err(parse_preflight_diagnostics(
            &stdout,
            &stderr,
            output.status.code(),
        ))
    };
    PreflightOutcome {
        result,
        definitive: true,
    }
}

/// Returns `true` if `mihomo -t` output contains fatal diagnostic markers that indicate
/// configuration failure even if the process reported exit status `0`.
pub(crate) fn has_fatal_preflight_output(stdout: &str, stderr: &str) -> bool {
    for text in [stderr, stdout] {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.contains("FATA[") || trimmed.contains("FATA ") {
                return true;
            }
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("level=fatal")
                || lower.contains("parse config error")
                || lower.contains("test failed")
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn timeout_diagnostic(timeout: Duration) -> ConfigDiagnostic {
    ConfigDiagnostic {
        line: None,
        column: None,
        message: format!(
            "mihomo preflight timed out after {}ms (first-time GeoIP/GeoSite database or remote provider downloads may have exceeded the timeout)",
            timeout.as_millis()
        ),
    }
}

pub(crate) fn parse_preflight_diagnostics(
    stdout: &str,
    stderr: &str,
    exit_code: Option<i32>,
) -> Vec<ConfigDiagnostic> {
    let mut raw_lines = Vec::new();
    for text in [stderr, stdout] {
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                raw_lines.push(trimmed);
            }
        }
    }

    let mut error_diags = Vec::new();
    let mut all_diags = Vec::new();

    for raw in raw_lines {
        let is_info = raw.contains("level=info") || raw.contains("level=debug");
        let lower = raw.to_ascii_lowercase();
        let is_error_line = raw.contains("FATA[")
            || raw.contains("FATA ")
            || lower.contains("level=error")
            || lower.contains("level=fatal")
            || lower.contains("level=warn")
            || lower.contains("parse config error")
            || lower.contains("failed")
            || lower.contains("error");

        let extracted = extract_logrus_msg(raw).unwrap_or_else(|| raw.to_string());
        for subline in split_escaped_newlines(&extracted) {
            let clean = subline.trim();
            if clean.is_empty() {
                continue;
            }
            let (line, column) = extract_line_and_column(clean);
            let diag = ConfigDiagnostic {
                line,
                column,
                message: clean.to_string(),
            };
            if !is_info && (is_error_line || line.is_some()) {
                error_diags.push(diag.clone());
            }
            all_diags.push(diag);
        }
    }

    if !error_diags.is_empty() {
        return error_diags;
    }
    if !all_diags.is_empty() {
        return all_diags;
    }

    let code_text = exit_code.map_or_else(
        || "terminated by signal".to_string(),
        |code| format!("exit code {code}"),
    );
    vec![ConfigDiagnostic {
        line: None,
        column: None,
        message: format!("mihomo configuration preflight failed ({code_text})"),
    }]
}

fn extract_logrus_msg(raw: &str) -> Option<String> {
    let idx = raw.find("msg=\"")?;
    let after = &raw[idx + 5..];
    let mut out = String::with_capacity(after.len());
    let mut chars = after.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => {}
                Some('t') => out.push(' '),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => break,
            },
            '"' => break,
            _ => out.push(ch),
        }
    }
    Some(out)
}

fn split_escaped_newlines(input: &str) -> Vec<&str> {
    input.split('\n').collect()
}

fn extract_line_and_column(text: &str) -> (Option<usize>, Option<usize>) {
    let lower = text.to_ascii_lowercase();
    let line = extract_keyword_number(&lower, &["line ", "line:", "line="]);
    let mut column = extract_keyword_number(&lower, &["column ", "column:", "col ", "col:"]);

    if column.is_none()
        && let Some(line_num) = line
    {
        // Support `line 12:4` format when followed by `:<col>`.
        for prefix in ["line ", "line:", "line="] {
            let needle = format!("{prefix}{line_num}:");
            if let Some(pos) = lower.find(&needle) {
                let rest = &lower[pos + needle.len()..];
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                if !digits.is_empty()
                    && let Ok(parsed) = digits.parse::<usize>()
                {
                    column = Some(parsed);
                    break;
                }
            }
        }
    }

    (line, column)
}

fn extract_keyword_number(lower: &str, prefixes: &[&str]) -> Option<usize> {
    for prefix in prefixes {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(prefix) {
            let abs = search_from + rel;
            // Ensure word boundary before keyword if preceded by an ASCII alphanumeric char.
            let boundary_ok = abs == 0 || !lower.as_bytes()[abs - 1].is_ascii_alphanumeric();
            let num_start = abs + prefix.len();
            if boundary_ok && num_start < lower.len() {
                let rest = lower[num_start..].trim_start();
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                if !digits.is_empty()
                    && let Ok(parsed) = digits.parse::<usize>()
                {
                    return Some(parsed);
                }
            }
            search_from = num_start;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_mihomo_yaml_syntax_and_unmarshal_errors() {
        let stdout = r#"time="2026-11-25T19:42:30+08:00" level=info msg="Start initial configuration in progress"
time="2026-11-25T19:42:30+08:00" level=error msg="yaml: unmarshal errors:\n  line 12: cannot unmarshal !!str `bad` into int"
configuration file C:\temp\broken.yaml test failed"#;

        let diags = parse_preflight_diagnostics(stdout, "", Some(1));
        assert!(diags.iter().all(|d| !d.message.contains("Start initial")));
        assert!(
            diags
                .iter()
                .any(|d| d.line == Some(12) && d.message.contains("cannot unmarshal"))
        );
    }

    #[test]
    fn parses_line_and_column_numbers() {
        let stderr = "yaml: line 7:4: mapping values are not allowed in this context\n";
        let diags = parse_preflight_diagnostics("", stderr, Some(1));
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].line, Some(7));
        assert_eq!(diags[0].column, Some(4));

        let col_word = parse_preflight_diagnostics("", "parse error at line 3, column 9", Some(2));
        assert_eq!(col_word[0].line, Some(3));
        assert_eq!(col_word[0].column, Some(9));
    }

    #[test]
    fn returns_fallback_diagnostic_when_output_is_empty() {
        let diags = parse_preflight_diagnostics("", "", Some(2));
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("exit code 2"));
    }

    #[test]
    fn formats_descriptive_timeout_diagnostic() {
        let diag = timeout_diagnostic(Duration::from_secs(60));
        assert_eq!(diag.line, None);
        assert_eq!(diag.column, None);
        assert!(diag.message.contains("60000ms"));
        assert!(diag.message.contains("GeoIP/GeoSite"));
    }

    #[test]
    fn detects_fatal_preflight_markers_even_on_zero_exit_code() {
        assert!(has_fatal_preflight_output(
            "",
            "FATA[0000] Parse config error: yaml: line 4: found unexpected end of stream"
        ));
        assert!(has_fatal_preflight_output(
            r#"time="2026-12-01T00:00:00Z" level=fatal msg="initial configuration failed""#,
            ""
        ));
        assert!(has_fatal_preflight_output(
            "configuration file active.yaml test failed",
            ""
        ));
        assert!(!has_fatal_preflight_output(
            "configuration file active.yaml test is successful",
            ""
        ));

        let diags = parse_preflight_diagnostics(
            "",
            "FATA[0000] Parse config error: line 9: unknown proxy type",
            Some(0),
        );
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].line, Some(9));
        assert!(diags[0].message.contains("Parse config error"));
    }

    #[tokio::test]
    async fn run_preflight_rejects_empty_and_missing_binary_explicitly() {
        let work_dir = std::env::temp_dir();
        let cfg = work_dir.join("dummy.yaml");

        let empty_err = run_preflight(Path::new(""), &work_dir, &cfg, Duration::from_secs(2))
            .await
            .expect_err("empty binary path must never silently succeed");
        assert!(empty_err[0].message.contains("empty"));

        let missing = work_dir.join("verve-nonexistent-mihomo-binary-99999.exe");
        let missing_err = run_preflight(&missing, &work_dir, &cfg, Duration::from_secs(2))
            .await
            .expect_err("missing binary must never silently succeed");
        assert!(missing_err[0].message.contains("not found"));
    }

    #[tokio::test]
    async fn run_preflight_fails_when_process_exits_zero_with_fatal_stderr() {
        let dir = std::env::temp_dir().join(format!("verve-preflight-fata-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        #[cfg(windows)]
        let fake_bin = {
            let script = dir.join("fake-mihomo.cmd");
            std::fs::write(
                &script,
                "@echo off\r\necho FATA[0000] Parse config error: line 5: bad proxy 1>&2\r\nexit /b 0\r\n",
            )
            .expect("write fake cmd");
            script
        };

        #[cfg(unix)]
        let fake_bin = {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.join("fake-mihomo.sh");
            std::fs::write(
                &script,
                "#!/bin/sh\necho 'FATA[0000] Parse config error: line 5: bad proxy' >&2\nexit 0\n",
            )
            .expect("write fake sh");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake sh");
            script
        };

        let cfg = dir.join("config.yaml");
        std::fs::write(&cfg, "mode: rule\n").expect("write dummy config");

        let diags = run_preflight(&fake_bin, &dir, &cfg, Duration::from_secs(5))
            .await
            .expect_err("exit 0 with FATA stderr must still fail preflight");
        assert!(
            diags
                .iter()
                .any(|d| d.line == Some(5) && d.message.contains("Parse config error")),
            "expected fatal stderr diagnostic, got: {diags:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[tokio::test]
    async fn preflight_cache_reuses_definitive_results_until_inputs_change() {
        let dir = tempfile_dir("verve-preflight-cache");

        #[cfg(windows)]
        let fake_bin = {
            let script = dir.join("fake-mihomo.cmd");
            std::fs::write(
                &script,
                "@echo off\r\necho run>> \"%~dp0runs.txt\"\r\nexit /b 0\r\n",
            )
            .expect("write fake cmd");
            script
        };

        #[cfg(unix)]
        let fake_bin = {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.join("fake-mihomo.sh");
            std::fs::write(
                &script,
                "#!/bin/sh\necho run >> \"$(dirname \"$0\")/runs.txt\"\nexit 0\n",
            )
            .expect("write fake sh");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake sh");
            script
        };
        let runs = || {
            std::fs::read_to_string(dir.join("runs.txt"))
                .map(|text| text.lines().count())
                .unwrap_or(0)
        };

        let cfg = dir.join("candidate.yaml");
        std::fs::write(&cfg, "mode: rule\n").expect("write config");
        let cache = PreflightCache::default();
        let timeout = Duration::from_secs(10);

        cache
            .run(&fake_bin, &dir, &cfg, timeout)
            .await
            .expect("first run");
        cache
            .run(&fake_bin, &dir, &cfg, timeout)
            .await
            .expect("cached run");
        assert_eq!(runs(), 1, "identical inputs must reuse the cached result");

        std::fs::write(&cfg, "mode: global\n").expect("rewrite config");
        cache
            .run(&fake_bin, &dir, &cfg, timeout)
            .await
            .expect("changed yaml");
        assert_eq!(runs(), 2, "changed YAML must re-run mihomo -t");

        std::fs::write(dir.join("GeoSite.dat"), b"\x0a").expect("write geo");
        cache
            .run(&fake_bin, &dir, &cfg, timeout)
            .await
            .expect("changed geo");
        assert_eq!(runs(), 3, "new geo database must re-run mihomo -t");
        assert_eq!(cache.len(), 3);

        let missing = dir.join("missing-mihomo.exe");
        cache
            .run(&missing, &dir, &cfg, timeout)
            .await
            .expect_err("missing binary fails");
        assert_eq!(cache.len(), 3, "non-definitive failures are never cached");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_local_provider_paths_handles_block_flow_quotes_and_ignores_other_sections() {
        let yaml = concat!(
            "\u{feff}mode: rule\n",
            "proxies:\n",
            "  - name: ws-node\n",
            "    ws-opts:\n",
            "      path: /not-a-provider\n",
            "proxy-providers:\n",
            "  sub-a:\n",
            "    type: file\n",
            "    path: ./providers/sub-a.yaml # trailing comment\n",
            "  sub-b:\n",
            "    type: http\n",
            "    path: \"./providers/my #1 sub.yaml\"\n",
            "  sub-c: { type: file, path: './providers/flow.yaml', interval: 3600 }\n",
            "  sub-null:\n",
            "    type: http\n",
            "    path: null\n",
            "rule-providers:\n",
            "  ads:\n",
            "    type: file\n",
            "    behavior: domain\n",
            "    path: ./ruleset/ads.yaml\n",
            "  direct-inline: { type: file, behavior: classical, path: \"./ruleset/direct.yaml\" }\n",
            "rules:\n",
            "  - MATCH,DIRECT\n",
        );

        let paths = extract_local_provider_paths(yaml);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("./providers/sub-a.yaml"),
                PathBuf::from("./providers/my #1 sub.yaml"),
                PathBuf::from("./providers/flow.yaml"),
                PathBuf::from("./ruleset/ads.yaml"),
                PathBuf::from("./ruleset/direct.yaml"),
            ]
        );
    }

    #[tokio::test]
    async fn preflight_cache_invalidates_when_local_provider_file_changes() {
        let dir = tempfile_dir("verve-preflight-providers");
        let ruleset_dir = dir.join("ruleset");
        std::fs::create_dir_all(&ruleset_dir).expect("create ruleset dir");
        let ads_file = ruleset_dir.join("ads.yaml");
        std::fs::write(&ads_file, "payload:\n  - '+.ads.example.com'\n").expect("write ads");

        #[cfg(windows)]
        let fake_bin = {
            let script = dir.join("fake-mihomo.cmd");
            std::fs::write(
                &script,
                "@echo off\r\necho run>> \"%~dp0runs.txt\"\r\nexit /b 0\r\n",
            )
            .expect("write fake cmd");
            script
        };

        #[cfg(unix)]
        let fake_bin = {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.join("fake-mihomo.sh");
            std::fs::write(
                &script,
                "#!/bin/sh\necho run >> \"$(dirname \"$0\")/runs.txt\"\nexit 0\n",
            )
            .expect("write fake sh");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake sh");
            script
        };

        let runs = || {
            std::fs::read_to_string(dir.join("runs.txt"))
                .map(|text| text.lines().count())
                .unwrap_or(0)
        };

        let cfg = dir.join("active.yaml");
        std::fs::write(
            &cfg,
            "mode: rule\nrule-providers:\n  ads:\n    type: file\n    behavior: domain\n    path: ./ruleset/ads.yaml\n",
        )
        .expect("write config");

        let cache = PreflightCache::default();
        let timeout = Duration::from_secs(10);

        cache.run(&fake_bin, &dir, &cfg, timeout).await.unwrap();
        cache.run(&fake_bin, &dir, &cfg, timeout).await.unwrap();
        assert_eq!(
            runs(),
            1,
            "unchanged provider file must hit preflight cache"
        );

        // Mutate the referenced local rule-provider file (different size -> guaranteed stamp change).
        std::fs::write(
            &ads_file,
            "payload:\n  - '+.ads.example.com'\n  - '+.tracker.example.com'\n",
        )
        .expect("update ads file");
        cache.run(&fake_bin, &dir, &cfg, timeout).await.unwrap();
        assert_eq!(
            runs(),
            2,
            "modifying a referenced local rule-provider file must invalidate preflight cache"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tempfile_dir(prefix: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }
}
