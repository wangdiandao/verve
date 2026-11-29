//! Zero-AST, viewport-only linear YAML highlighter and top-level indent folder
//! for large Mihomo subscription profiles (10,000+ lines).
//!
//! Unlike full Tree-sitter parsing, [`highlight_yaml_range`] only scans the visible byte
//! range requested by `gpui-base` (typically ~40 lines / ~2 KiB), running in O(visible bytes)
//! (< 0.1 ms/frame) with zero AST memory overhead regardless of total file size.

use std::ops::Range;

use gpui::HighlightStyle;
use gpui_base::input::{FoldRange, HighlightStyleResolver, Rope, RopeExt as _};
use ropey::LineType;
use sum_tree::Bias;

/// Maximum number of top-level YAML sections exposed as fold candidates in large-file mode.
const MAX_TOP_LEVEL_FOLDS: usize = 256;

/// Resolved palette cache for a single [`highlight_yaml_range`] pass.
struct YamlStyles {
    default: HighlightStyle,
    comment: HighlightStyle,
    property: HighlightStyle,
    string: HighlightStyle,
    number: HighlightStyle,
    boolean: HighlightStyle,
    constant: HighlightStyle,
    rule_type: HighlightStyle,
    delimiter: HighlightStyle,
    bracket: HighlightStyle,
    special: HighlightStyle,
}

impl YamlStyles {
    fn from_resolver(resolver: &dyn HighlightStyleResolver) -> Self {
        let resolve = |name: &str| resolver.style(name).unwrap_or_default();
        Self {
            default: HighlightStyle::default(),
            comment: resolve("comment"),
            property: resolve("property"),
            string: resolve("string"),
            number: resolve("number"),
            boolean: resolve("boolean"),
            constant: resolve("constant"),
            rule_type: resolve("type"),
            delimiter: resolve("punctuation.delimiter"),
            bracket: resolve("punctuation.bracket"),
            special: resolve("punctuation.special"),
        }
    }
}

/// Highlights `range` of a YAML [`Rope`] in a single linear pass with no AST allocation.
///
/// The returned runs are strictly ordered, contiguous, non-overlapping, UTF-8 char-aligned,
/// and cover `range` completely.
pub(crate) fn highlight_yaml_range(
    text: &Rope,
    range: &Range<usize>,
    resolver: &dyn HighlightStyleResolver,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if range.is_empty() || text.len() == 0 {
        return Vec::new();
    }

    let len = text.len();
    let start = text.clip_offset(range.start.min(len), Bias::Left);
    let end = text.clip_offset(range.end.min(len), Bias::Right);
    if start >= end {
        return Vec::new();
    }

    let palette = YamlStyles::from_resolver(resolver);
    let slice_str = text.slice(start..end).to_string();
    let bytes = slice_str.as_bytes();

    let mut runs: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(64);
    let mut line_rel = 0usize;

    while line_rel < bytes.len() {
        let nl_offset = bytes[line_rel..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|pos| line_rel + pos + 1)
            .unwrap_or(bytes.len());

        let line_slice = &slice_str[line_rel..nl_offset];
        let trimmed_end = line_slice.trim_end_matches(['\r', '\n']).len();
        let line_content = &line_slice[..trimmed_end];
        let abs_line_start = start + line_rel;

        highlight_yaml_line(line_content, abs_line_start, &palette, &mut runs);

        if trimmed_end < line_slice.len() {
            push_run(
                &mut runs,
                (abs_line_start + trimmed_end)..(abs_line_start + line_slice.len()),
                palette.default,
            );
        }

        line_rel = nl_offset;
    }

    if runs.is_empty() {
        runs.push((start..end, palette.default));
    }
    runs
}

/// Extracts top-level (indent 0) YAML block section fold ranges in a single O(lines) pass.
///
/// Avoids per-line `String` allocations so even 20,000+ line subscription YAMLs finish in
/// under a millisecond and produce only high-value section folds (`proxies:`, `rules:`, etc.).
pub(crate) fn extract_top_level_yaml_folds(text: &Rope) -> Vec<FoldRange> {
    let total_lines = text.lines_len();
    if total_lines < 2 {
        return Vec::new();
    }

    let mut folds = Vec::new();
    let mut open_section: Option<(usize, usize)> = None; // (header_row, last_non_empty_row)

    for row in 0..total_lines {
        let Some(line) = text.get_line(row, LineType::LF) else {
            break;
        };

        let mut first_non_ws: Option<(usize, u8)> = None;
        let mut col = 0usize;
        for chunk in line.chunks() {
            for &b in chunk.as_bytes() {
                if b == b'\r' || b == b'\n' {
                    break;
                }
                if b == b' ' || b == b'\t' {
                    col += 1;
                    continue;
                }
                first_non_ws = Some((col, b));
                break;
            }
            if first_non_ws.is_some() {
                break;
            }
        }

        let Some((indent, lead_byte)) = first_non_ws else {
            // Blank line: keep current section open without extending its visible end.
            continue;
        };

        if indent == 0 {
            if let Some((start_row, last_row)) = open_section.take()
                && last_row > start_row
            {
                folds.push(FoldRange::new(start_row, last_row + 1));
                if folds.len() >= MAX_TOP_LEVEL_FOLDS {
                    return folds;
                }
            }

            if lead_byte != b'#'
                && lead_byte != b'-'
                && lead_byte != b'.'
                && line_is_block_key(&line)
            {
                open_section = Some((row, row));
            }
        } else if let Some((_, last_row)) = open_section.as_mut() {
            *last_row = row;
        }
    }

    if let Some((start_row, last_row)) = open_section
        && last_row > start_row
        && folds.len() < MAX_TOP_LEVEL_FOLDS
    {
        folds.push(FoldRange::new(start_row, last_row + 1));
    }

    folds
}

/// Returns `true` if a zero-indent line starts a YAML mapping key (`key:` with empty/block value).
fn line_is_block_key(line: &ropey::RopeSlice<'_>) -> bool {
    let mut saw_colon = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_escape = false;

    for chunk in line.chunks() {
        for &b in chunk.as_bytes() {
            if b == b'\r' || b == b'\n' {
                break;
            }
            if saw_colon {
                if b == b' ' || b == b'\t' {
                    continue;
                }
                if b == b'#' || b == b'|' || b == b'>' {
                    return true;
                }
                // Non-empty inline scalar value on same line -> not a multi-line block header.
                return false;
            }
            if in_double {
                if prev_escape {
                    prev_escape = false;
                } else if b == b'\\' {
                    prev_escape = true;
                } else if b == b'"' {
                    in_double = false;
                }
                continue;
            }
            if in_single {
                if b == b'\'' {
                    in_single = false;
                }
                continue;
            }
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'#' => return false,
                b':' => saw_colon = true,
                _ => {}
            }
        }
    }

    saw_colon
}

fn push_run(
    runs: &mut Vec<(Range<usize>, HighlightStyle)>,
    span: Range<usize>,
    style: HighlightStyle,
) {
    if span.is_empty() {
        return;
    }
    if let Some((last_span, last_style)) = runs.last_mut()
        && last_span.end == span.start
        && *last_style == style
    {
        last_span.end = span.end;
        return;
    }
    runs.push((span, style));
}

fn highlight_yaml_line(
    line: &str,
    base: usize,
    palette: &YamlStyles,
    runs: &mut Vec<(Range<usize>, HighlightStyle)>,
) {
    if line.is_empty() {
        return;
    }
    let bytes = line.as_bytes();

    // Leading whitespace
    let mut pos = 0usize;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos > 0 {
        push_run(runs, base..(base + pos), palette.default);
    }
    if pos >= bytes.len() {
        return;
    }

    // Full-line comment
    if bytes[pos] == b'#' {
        push_run(runs, (base + pos)..(base + bytes.len()), palette.comment);
        return;
    }

    // YAML document markers (`---` / `...`)
    let rest = &line[pos..];
    if rest == "---" || rest == "..." || rest.starts_with("--- ") || rest.starts_with("... ") {
        let marker_end = pos + 3;
        push_run(runs, (base + pos)..(base + marker_end), palette.special);
        if marker_end < bytes.len() {
            highlight_value_or_comment(line, marker_end, base, palette, runs);
        }
        return;
    }

    // Split trailing `# comment` outside quotes so key/value/flow parsing stays simple & exact.
    let comment_start = find_inline_comment(line, pos);
    let code_end = comment_start.unwrap_or(bytes.len());

    // Sequence item marker (`- ` or bare `-`)
    let mut is_seq_item = false;
    if bytes[pos] == b'-' && (pos + 1 == code_end || matches!(bytes[pos + 1], b' ' | b'\t')) {
        is_seq_item = true;
        push_run(runs, (base + pos)..(base + pos + 1), palette.special);
        pos += 1;
        let ws_start = pos;
        while pos < code_end && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
        if pos > ws_start {
            push_run(runs, (base + ws_start)..(base + pos), palette.default);
        }
    }

    if pos < code_end {
        let content = &line[pos..code_end];
        let trimmed = content.trim_end_matches([' ', '\t']);

        // Flow mapping/sequence (`{...}` or `[...]`) — common in Mihomo `- {name: ..., server: ...}`
        if bytes[pos] == b'{' || bytes[pos] == b'[' {
            highlight_flow_region(line, pos, code_end, base, palette, runs);
        } else if is_seq_item && looks_like_mihomo_rule(trimmed) {
            highlight_mihomo_rule(line, pos, code_end, base, palette, runs);
        } else if let Some(colon_idx) = find_mapping_colon(line, pos, code_end) {
            // `key: value`
            let key_trimmed_end = line[pos..colon_idx].trim_end_matches([' ', '\t']).len() + pos;
            push_run(
                runs,
                (base + pos)..(base + key_trimmed_end),
                palette.property,
            );
            if key_trimmed_end < colon_idx {
                push_run(
                    runs,
                    (base + key_trimmed_end)..(base + colon_idx),
                    palette.default,
                );
            }
            push_run(
                runs,
                (base + colon_idx)..(base + colon_idx + 1),
                palette.delimiter,
            );
            let mut val_pos = colon_idx + 1;
            while val_pos < code_end && matches!(bytes[val_pos], b' ' | b'\t') {
                val_pos += 1;
            }
            if val_pos > colon_idx + 1 {
                push_run(
                    runs,
                    (base + colon_idx + 1)..(base + val_pos),
                    palette.default,
                );
            }
            if val_pos < code_end {
                highlight_yaml_value(line, val_pos, code_end, base, palette, runs);
            }
        } else {
            highlight_yaml_value(line, pos, code_end, base, palette, runs);
        }
    }

    if let Some(c_start) = comment_start {
        push_run(
            runs,
            (base + c_start)..(base + bytes.len()),
            palette.comment,
        );
    }
}

fn highlight_value_or_comment(
    line: &str,
    from: usize,
    base: usize,
    palette: &YamlStyles,
    runs: &mut Vec<(Range<usize>, HighlightStyle)>,
) {
    let comment_start = find_inline_comment(line, from);
    let code_end = comment_start.unwrap_or(line.len());
    if from < code_end {
        push_run(runs, (base + from)..(base + code_end), palette.default);
    }
    if let Some(c_start) = comment_start {
        push_run(runs, (base + c_start)..(base + line.len()), palette.comment);
    }
}

/// Highlights a YAML scalar or inline flow value in `line[start..end]`.
fn highlight_yaml_value(
    line: &str,
    start: usize,
    end: usize,
    base: usize,
    palette: &YamlStyles,
    runs: &mut Vec<(Range<usize>, HighlightStyle)>,
) {
    let bytes = line.as_bytes();
    if start >= end {
        return;
    }

    if bytes[start] == b'{' || bytes[start] == b'[' {
        highlight_flow_region(line, start, end, base, palette, runs);
        return;
    }

    let raw = &line[start..end];
    let trimmed_len = raw.trim_end_matches([' ', '\t']).len();
    let trimmed = &raw[..trimmed_len];
    let val_end = start + trimmed_len;

    let style = classify_scalar(trimmed, palette);
    push_run(runs, (base + start)..(base + val_end), style);
    if val_end < end {
        push_run(runs, (base + val_end)..(base + end), palette.default);
    }
}

/// Highlights inline YAML flow structures (`{key: value, ...}` / `[a, b, ...]`).
fn highlight_flow_region(
    line: &str,
    start: usize,
    end: usize,
    base: usize,
    palette: &YamlStyles,
    runs: &mut Vec<(Range<usize>, HighlightStyle)>,
) {
    let bytes = line.as_bytes();
    let mut pos = start;

    while pos < end {
        let b = bytes[pos];
        match b {
            b' ' | b'\t' => {
                let ws_start = pos;
                while pos < end && matches!(bytes[pos], b' ' | b'\t') {
                    pos += 1;
                }
                push_run(runs, (base + ws_start)..(base + pos), palette.default);
            }
            b'{' | b'}' | b'[' | b']' => {
                push_run(runs, (base + pos)..(base + pos + 1), palette.bracket);
                pos += 1;
            }
            b',' | b':' => {
                push_run(runs, (base + pos)..(base + pos + 1), palette.delimiter);
                pos += 1;
            }
            b'"' | b'\'' => {
                let q_end = scan_quoted(bytes, pos, end);
                // Check if this quoted token is immediately followed by `:` (flow mapping key).
                let is_key = is_followed_by_colon(bytes, q_end, end);
                let style = if is_key {
                    palette.property
                } else {
                    palette.string
                };
                push_run(runs, (base + pos)..(base + q_end), style);
                pos = q_end;
            }
            _ => {
                let tok_start = pos;
                while pos < end {
                    let c = bytes[pos];
                    if matches!(c, b'{' | b'}' | b'[' | b']' | b',') {
                        break;
                    }
                    if c == b':'
                        && (pos + 1 >= end
                            || matches!(bytes[pos + 1], b' ' | b'\t' | b',' | b'}' | b']'))
                    {
                        break;
                    }
                    pos += 1;
                }
                if pos == tok_start {
                    // Single non-delimiter colon inside scalar (e.g. `https://...` or IPv6)
                    pos += 1;
                    while pos < end && !matches!(bytes[pos], b'{' | b'}' | b'[' | b']' | b',') {
                        pos += 1;
                    }
                }
                let raw_tok = &line[tok_start..pos];
                let trimmed_len = raw_tok.trim_end_matches([' ', '\t']).len();
                let tok_end = tok_start + trimmed_len;
                let tok_str = &line[tok_start..tok_end];

                let style = if pos < end && bytes[pos] == b':' {
                    palette.property
                } else {
                    classify_scalar(tok_str, palette)
                };
                push_run(runs, (base + tok_start)..(base + tok_end), style);
                if tok_end < pos {
                    push_run(runs, (base + tok_end)..(base + pos), palette.default);
                }
            }
        }
    }
}

/// Highlights a Mihomo rule sequence item such as `DOMAIN-SUFFIX,github.com,PROXY`.
fn highlight_mihomo_rule(
    line: &str,
    start: usize,
    end: usize,
    base: usize,
    palette: &YamlStyles,
    runs: &mut Vec<(Range<usize>, HighlightStyle)>,
) {
    let bytes = line.as_bytes();
    let mut pos = start;
    let mut segment_idx = 0usize;

    while pos < end {
        let comma = bytes[pos..end]
            .iter()
            .position(|&b| b == b',')
            .map(|rel| pos + rel);
        let seg_end = comma.unwrap_or(end);
        let raw_seg = &line[pos..seg_end];
        let trimmed_len = raw_seg.trim_end_matches([' ', '\t']).len();
        let val_end = pos + trimmed_len;

        let style = match segment_idx {
            0 => palette.rule_type,
            1 => {
                if comma.is_none() {
                    // 2-part rule such as `MATCH,PROXY` -> second segment is policy target
                    palette.property
                } else {
                    palette.string
                }
            }
            2 => palette.property,
            _ => palette.constant,
        };
        push_run(runs, (base + pos)..(base + val_end), style);
        if val_end < seg_end {
            push_run(runs, (base + val_end)..(base + seg_end), palette.default);
        }

        if let Some(c_idx) = comma {
            push_run(runs, (base + c_idx)..(base + c_idx + 1), palette.delimiter);
            pos = c_idx + 1;
        } else {
            pos = end;
        }
        segment_idx += 1;
    }
}

fn looks_like_mihomo_rule(trimmed: &str) -> bool {
    let Some((first, _)) = trimmed.split_once(',') else {
        return false;
    };
    matches!(
        first,
        "DOMAIN"
            | "DOMAIN-SUFFIX"
            | "DOMAIN-KEYWORD"
            | "DOMAIN-REGEX"
            | "DOMAIN-WILDCARD"
            | "GEOSITE"
            | "IP-CIDR"
            | "IP-CIDR6"
            | "IP-SUFFIX"
            | "IP-ASN"
            | "GEOIP"
            | "SRC-GEOIP"
            | "SRC-IP-ASN"
            | "SRC-IP-CIDR"
            | "SRC-IP-SUFFIX"
            | "DST-PORT"
            | "SRC-PORT"
            | "IN-PORT"
            | "IN-TYPE"
            | "IN-USER"
            | "IN-NAME"
            | "PROCESS-PATH"
            | "PROCESS-PATH-REGEX"
            | "PROCESS-NAME"
            | "PROCESS-NAME-REGEX"
            | "UID"
            | "NETWORK"
            | "DSCP"
            | "RULE-SET"
            | "AND"
            | "OR"
            | "NOT"
            | "SUB-RULE"
            | "MATCH"
    )
}

fn classify_scalar(trimmed: &str, palette: &YamlStyles) -> HighlightStyle {
    if trimmed.is_empty() {
        return palette.default;
    }
    if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        return palette.string;
    }
    if matches!(trimmed, "|" | ">" | "|-" | ">-" | "|+" | ">+")
        || trimmed.starts_with('&')
        || trimmed.starts_with('*')
    {
        return palette.special;
    }
    if matches!(
        trimmed,
        "true" | "false" | "True" | "False" | "TRUE" | "FALSE"
    ) {
        return palette.boolean;
    }
    if matches!(trimmed, "null" | "Null" | "NULL" | "~") {
        return palette.constant;
    }
    if is_yaml_number(trimmed) {
        return palette.number;
    }
    palette.string
}

fn is_yaml_number(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let start = usize::from(matches!(bytes[0], b'+' | b'-'));
    if start >= bytes.len() {
        return false;
    }
    let body = &bytes[start..];
    if body.len() > 2 && body[0] == b'0' && matches!(body[1], b'x' | b'X') {
        return body[2..].iter().all(u8::is_ascii_hexdigit);
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    for &b in body {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'.' && !saw_dot {
            saw_dot = true;
        } else if b == b'_' {
            continue;
        } else {
            return false;
        }
    }
    saw_digit
}

fn find_inline_comment(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'#' if i == start || matches!(bytes[i - 1], b' ' | b'\t') => {
                    return Some(i);
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn find_mapping_colon(line: &str, start: usize, end: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = start;
    while i < end {
        let b = bytes[i];
        if in_double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b':' if i + 1 == end || matches!(bytes[i + 1], b' ' | b'\t') => {
                    return Some(i);
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn scan_quoted(bytes: &[u8], start: usize, end: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    let mut escaped = false;
    while i < end {
        let b = bytes[i];
        if quote == b'"' {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                return i + 1;
            }
        } else if b == b'\'' {
            if i + 1 < end && bytes[i + 1] == b'\'' {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    end
}

fn is_followed_by_colon(bytes: &[u8], mut pos: usize, end: usize) -> bool {
    while pos < end && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    pos < end && bytes[pos] == b':'
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::theme::MaterialHighlightTheme;
    use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme};

    fn sample_large_mihomo_yaml(rule_count: usize) -> String {
        let mut out = String::with_capacity(rule_count * 44 + 64 * 1024);
        out.push_str("# Generated Mihomo subscription profile\n");
        out.push_str("mixed-port: 7890\nallow-lan: false\nmode: rule\nlog-level: info\n");
        out.push_str("dns:\n  enable: true\n  enhanced-mode: fake-ip\n  nameserver:\n    - https://223.5.5.5/dns-query\n");
        out.push_str("proxies:\n");
        for i in 0..300 {
            out.push_str(&format!(
                "  - {{name: \"🇭🇰 香港专线 {:03} | 倍率1x\", type: vmess, server: hk-{i}.example.net, port: 443, uuid: 00000000-0000-0000-0000-000000000001, alterId: 0, cipher: auto, tls: true, udp: true}}\n",
                i + 1
            ));
        }
        out.push_str(
            "proxy-groups:\n  - name: PROXY\n    type: select\n    proxies:\n      - DIRECT\n",
        );
        out.push_str("rules:\n");
        for i in 0..rule_count {
            out.push_str(&format!(
                "  - DOMAIN-SUFFIX,service-{i:05}.example.com,PROXY\n"
            ));
        }
        out.push_str("  - MATCH,PROXY\n");
        out
    }

    #[test]
    fn highlights_mihomo_yaml_with_flow_proxies_and_rules_contiguously() {
        let yaml = sample_large_mihomo_yaml(20);
        let rope = Rope::from_str(&yaml);
        let theme = MaterialHighlightTheme::from_material_theme(&build_material_theme(
            AppearanceMode::Dark,
            Some(DEFAULT_SEED_ARGB),
            true,
        ));

        let full = 0..rope.len();
        let runs = highlight_yaml_range(&rope, &full, &theme);
        assert!(!runs.is_empty());

        let mut cursor = full.start;
        for (span, _) in &runs {
            assert!(span.start < span.end);
            assert_eq!(span.start, cursor);
            cursor = span.end;
        }
        assert_eq!(cursor, full.end);

        // Verify key, number, boolean, comment, and Mihomo rule type all resolve to M3 styles.
        let key_pos = yaml.find("mixed-port").unwrap();
        let key_style = runs
            .iter()
            .find(|(s, _)| s.start <= key_pos && key_pos < s.end)
            .unwrap()
            .1;
        assert_eq!(key_style, theme.style("property").unwrap());

        let rule_pos = yaml.find("DOMAIN-SUFFIX").unwrap();
        let rule_style = runs
            .iter()
            .find(|(s, _)| s.start <= rule_pos && rule_pos < s.end)
            .unwrap()
            .1;
        assert_eq!(rule_style, theme.style("type").unwrap());

        let bool_pos = yaml.find("udp: true").unwrap() + 5;
        let bool_style = runs
            .iter()
            .find(|(s, _)| s.start <= bool_pos && bool_pos < s.end)
            .unwrap()
            .1;
        assert_eq!(bool_style, theme.style("boolean").unwrap());
    }

    #[test]
    fn viewport_highlight_and_top_level_folds_scale_to_20k_lines() {
        let yaml = sample_large_mihomo_yaml(19_700);
        let rope = Rope::from_str(&yaml);
        assert!(rope.lines_len() >= 20_000);

        let theme = MaterialHighlightTheme::from_material_theme(&build_material_theme(
            AppearanceMode::Light,
            Some(DEFAULT_SEED_ARGB),
            false,
        ));

        // Simulate a 45-line viewport halfway through the 20,000-line file.
        let start_byte = rope.line_start_offset(10_000);
        let end_byte = rope.line_start_offset(10_045);

        let t0 = Instant::now();
        let runs = highlight_yaml_range(&rope, &(start_byte..end_byte), &theme);
        let highlight_elapsed = t0.elapsed();
        assert!(!runs.is_empty());
        assert_eq!(runs.first().unwrap().0.start, start_byte);
        assert_eq!(runs.last().unwrap().0.end, end_byte);
        assert!(
            highlight_elapsed.as_millis() < 50,
            "viewport highlight of 45 lines in 20k YAML took {highlight_elapsed:?}"
        );

        let t1 = Instant::now();
        let folds = extract_top_level_yaml_folds(&rope);
        let fold_elapsed = t1.elapsed();
        assert!(
            folds.len() >= 4,
            "expected dns/proxies/proxy-groups/rules folds, got {folds:?}"
        );
        assert!(
            fold_elapsed.as_millis() < 100,
            "top-level fold scan of 20k YAML took {fold_elapsed:?}"
        );
    }
}
