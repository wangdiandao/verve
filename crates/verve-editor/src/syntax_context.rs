//! Fast syntax context classification ([`SyntaxContextProvider`]) for auto-closing
//! and smart editing.
//!
//! For YAML documents (of any size) and large JavaScript documents (`> 64 KiB`),
//! classification scans only the single line containing the caret in O(line length)
//! (`< 5 µs`) instead of re-parsing the full file synchronously on every keystroke.

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use gpui_base::input::{Rope, RopeExt as _, SyntaxContext, SyntaxContextProvider};
use ropey::LineType;
#[cfg(test)]
use tree_sitter::Language;
use tree_sitter::{ParseOptions, Parser, Tree};

use crate::highlighter::parse_input_bytes;
use crate::language::EditorLanguage;

/// Byte threshold above which JavaScript syntax context falls back to O(single-line) scanning.
const FAST_JS_CONTEXT_THRESHOLD_BYTES: usize = 64 * 1024;

/// Classifies a byte offset as [`SyntaxContext::Code`], [`SyntaxContext::String`],
/// or [`SyntaxContext::Comment`].
pub(crate) struct TreeSitterSyntaxContext {
    language: EditorLanguage,
    parser: RefCell<Parser>,
    /// Cached `(text, tree)` pair for small JS buffers; `None` tree means sync budget exceeded.
    cache: RefCell<Option<(Rope, Option<Tree>)>>,
}

impl TreeSitterSyntaxContext {
    /// Synchronous parse budget per editing query for small JS buffers (5 ms).
    const PARSE_BUDGET: Duration = Duration::from_millis(5);

    pub(crate) fn for_language(language: EditorLanguage) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&language.grammar()).ok()?;
        Some(Self {
            language,
            parser: RefCell::new(parser),
            cache: RefCell::new(None),
        })
    }

    #[cfg(test)]
    pub(crate) fn new(language: Language) -> Option<Self> {
        let detected = if language == EditorLanguage::JavaScript.grammar() {
            EditorLanguage::JavaScript
        } else {
            EditorLanguage::Yaml
        };
        Self::for_language(detected)
    }

    fn starts_line_comment(text: &Rope, start: usize) -> bool {
        match text.get_byte(start) {
            Some(b'#') => true,
            Some(b'/') => text.get_byte(start + 1) == Some(b'/'),
            _ => false,
        }
    }

    fn classify(kind: &str) -> Option<SyntaxContext> {
        let lower = kind.to_ascii_lowercase();
        if lower == "interpolation" || lower == "template_substitution" {
            Some(SyntaxContext::Code)
        } else if lower.contains("comment") {
            Some(SyntaxContext::Comment)
        } else if lower == "string_scalar" {
            // YAML unquoted plain scalars are not delimited string literals.
            None
        } else if lower.contains("string")
            || matches!(
                lower.as_str(),
                "double_quote_scalar" | "single_quote_scalar" | "block_scalar"
            )
        {
            Some(SyntaxContext::String)
        } else {
            None
        }
    }
}

/// O(single-line) syntax context scanner for YAML and large JS buffers.
///
/// Scans only the line containing `offset`, classifying whether `offset` sits inside
/// a single/double-quoted string or a line comment without touching the rest of the file.
pub(crate) fn fast_line_syntax_context(
    language: EditorLanguage,
    text: &Rope,
    offset: usize,
) -> SyntaxContext {
    if text.len() == 0 {
        return SyntaxContext::Code;
    }

    let offset = offset.min(text.len());
    let point = text.offset_to_point(offset);
    let line_start = text.line_start_offset(point.row);
    let Some(line_slice) = text.get_line(point.row, LineType::LF) else {
        return SyntaxContext::Code;
    };
    let line = line_slice.to_string();
    let rel_offset = offset.saturating_sub(line_start).min(line.len());
    let bytes = line.as_bytes();

    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut escaped = false;
    let mut i = 0usize;

    while i < rel_offset {
        let b = bytes[i];
        if in_double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_single {
            if language == EditorLanguage::Yaml {
                if b == b'\'' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                        if i + 1 >= rel_offset {
                            return SyntaxContext::String;
                        }
                        i += 2;
                        continue;
                    }
                    in_single = false;
                }
            } else if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }

        match b {
            b'"' => in_double = true,
            b'\'' => in_single = true,
            b'`' if language == EditorLanguage::JavaScript => in_backtick = true,
            b'#' if language == EditorLanguage::Yaml
                && (i == 0 || matches!(bytes[i - 1], b' ' | b'\t')) =>
            {
                return SyntaxContext::Comment;
            }
            b'/' if language == EditorLanguage::JavaScript
                && i + 1 < bytes.len()
                && bytes[i + 1] == b'/' =>
            {
                return SyntaxContext::Comment;
            }
            _ => {}
        }
        i += 1;
    }

    // Check if the offset sits right on the opening `#` of a YAML comment.
    if !in_single
        && !in_double
        && !in_backtick
        && language == EditorLanguage::Yaml
        && rel_offset < bytes.len()
        && bytes[rel_offset] == b'#'
        && (rel_offset == 0 || matches!(bytes[rel_offset - 1], b' ' | b'\t'))
    {
        return SyntaxContext::Comment;
    }

    if in_single || in_double || in_backtick {
        SyntaxContext::String
    } else {
        SyntaxContext::Code
    }
}

impl SyntaxContextProvider for TreeSitterSyntaxContext {
    fn context_at(&self, text: &Rope, offset: usize) -> SyntaxContext {
        if self.language == EditorLanguage::Yaml || text.len() > FAST_JS_CONTEXT_THRESHOLD_BYTES {
            return fast_line_syntax_context(self.language, text, offset);
        }

        let offset = offset.min(text.len());
        let mut cached = self.cache.borrow_mut();
        if cached
            .as_ref()
            .is_none_or(|(cached_text, _)| cached_text != text)
        {
            let start = Instant::now();
            let mut progress = |_: &tree_sitter::ParseState| -> ControlFlow<()> {
                if start.elapsed() > Self::PARSE_BUDGET {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            };
            let options = ParseOptions::new().progress_callback(&mut progress);
            let mut parser = self.parser.borrow_mut();
            let tree = parser.parse_with_options(
                &mut |byte_offset, _| parse_input_bytes(text, byte_offset),
                None,
                Some(options),
            );
            if tree.is_none() {
                parser.reset();
            }
            *cached = Some((text.clone(), tree));
        }

        let Some((_, Some(tree))) = cached.as_ref() else {
            return SyntaxContext::Code;
        };

        let mut node = tree.root_node().descendant_for_byte_range(offset, offset);
        if node.is_none() && offset > 0 {
            node = tree
                .root_node()
                .descendant_for_byte_range(offset - 1, offset - 1);
        }

        let mut current = node;
        while let Some(n) = current {
            if n.is_named()
                && let Some(context) = Self::classify(n.kind())
            {
                if context == SyntaxContext::String
                    && offset == n.start_byte()
                    && matches!(
                        n.kind(),
                        "string"
                            | "string_literal"
                            | "template_string"
                            | "double_quote_scalar"
                            | "single_quote_scalar"
                    )
                {
                    return SyntaxContext::Code;
                }
                return context;
            }
            current = n.parent();
        }

        // Insertion right at the end of a line comment (`# ...` or `// ...`) extends the comment.
        if offset > 0 && !matches!(text.byte(offset - 1), b'\n' | b'\r') {
            let mut previous = tree
                .root_node()
                .descendant_for_byte_range(offset - 1, offset);
            while let Some(node) = previous {
                if node.end_byte() == offset
                    && Self::classify(node.kind()) == Some(SyntaxContext::Comment)
                    && (node.kind() == "line_comment"
                        || (node.kind() == "comment"
                            && Self::starts_line_comment(text, node.start_byte())))
                {
                    return SyntaxContext::Comment;
                }
                previous = node.parent();
            }
        }

        SyntaxContext::Code
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language::EditorLanguage;

    #[test]
    fn classifies_yaml_comments_and_quoted_strings() {
        let ctx = TreeSitterSyntaxContext::new(EditorLanguage::Yaml.grammar()).unwrap();
        let text = Rope::from_str("mode: \"rule\" # comment\n");
        assert_eq!(ctx.context_at(&text, 0), SyntaxContext::Code);
        assert_eq!(ctx.context_at(&text, 6), SyntaxContext::Code);
        assert_eq!(ctx.context_at(&text, 8), SyntaxContext::String);
        assert_eq!(ctx.context_at(&text, 16), SyntaxContext::Comment);
        assert_eq!(ctx.context_at(&text, 22), SyntaxContext::Comment);
        assert_eq!(ctx.context_at(&text, 23), SyntaxContext::Code);
    }

    #[test]
    fn classifies_js_strings_comments_and_template_substitutions() {
        let ctx = TreeSitterSyntaxContext::new(EditorLanguage::JavaScript.grammar()).unwrap();
        let text = Rope::from_str("const msg = `hi ${name}`; // end\n/* block */");
        // Inside template literal text ("hi ")
        assert_eq!(ctx.context_at(&text, 14), SyntaxContext::String);
        // Inside `${name}` interpolation -> Code
        assert_eq!(ctx.context_at(&text, 19), SyntaxContext::Code);
        // Inside line comment
        assert_eq!(ctx.context_at(&text, 30), SyntaxContext::Comment);
        // Right after block comment closer -> Code
        assert_eq!(ctx.context_at(&text, text.len()), SyntaxContext::Code);
    }

    #[test]
    fn yaml_syntax_context_stays_sub_millisecond_on_20k_lines() {
        let mut yaml = String::with_capacity(20_000 * 44);
        yaml.push_str("rules:\n");
        for i in 0..20_000 {
            yaml.push_str(&format!(
                "  - DOMAIN-SUFFIX,service-{i:05}.example.com,PROXY # rule {i}\n"
            ));
        }
        let rope = Rope::from_str(&yaml);
        let ctx = TreeSitterSyntaxContext::for_language(EditorLanguage::Yaml).unwrap();
        let comment_offset = yaml.rfind("# rule").unwrap() + 3;

        let t0 = Instant::now();
        for _ in 0..50 {
            assert_eq!(
                ctx.context_at(&rope, comment_offset),
                SyntaxContext::Comment
            );
        }
        let elapsed = t0.elapsed();
        assert!(
            elapsed.as_millis() < 20,
            "50 YAML syntax context lookups on 20k lines took {elapsed:?}"
        );
    }
}
