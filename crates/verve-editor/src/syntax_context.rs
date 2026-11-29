//! Tree-sitter backed [`SyntaxContextProvider`] for auto-closing and smart editing.

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use gpui_base::input::{Rope, SyntaxContext, SyntaxContextProvider};
use tree_sitter::{Language, ParseOptions, Parser, Tree};

use crate::highlighter::parse_input_bytes;

/// Classifies a byte offset as [`SyntaxContext::Code`], [`SyntaxContext::String`],
/// or [`SyntaxContext::Comment`] using an incremental cached Tree-sitter parse.
pub(crate) struct TreeSitterSyntaxContext {
    parser: RefCell<Parser>,
    /// Cached `(text, tree)` pair; `None` tree means parsing exceeded the sync budget.
    cache: RefCell<Option<(Rope, Option<Tree>)>>,
}

impl TreeSitterSyntaxContext {
    /// Synchronous parse budget per editing query (5 ms).
    const PARSE_BUDGET: Duration = Duration::from_millis(5);

    pub(crate) fn new(language: Language) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&language).ok()?;
        Some(Self {
            parser: RefCell::new(parser),
            cache: RefCell::new(None),
        })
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

impl SyntaxContextProvider for TreeSitterSyntaxContext {
    fn context_at(&self, text: &Rope, offset: usize) -> SyntaxContext {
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
}
