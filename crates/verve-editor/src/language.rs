//! Editor language definitions, editing rules, and `gpui-base` [`LanguageProvider`] registration.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;

use gpui::{App, SharedString};
use gpui_base::input::language_config::LanguageConfig;
use gpui_base::input::{
    AutoClosingPair, BracketPair, IndentationRules, LanguageProvider, SyntaxContext,
    SyntaxContextProvider, set_language_provider,
};
use regex::Regex;

use crate::syntax_context::TreeSitterSyntaxContext;

/// Languages natively supported by Verve's code editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EditorLanguage {
    /// Mihomo YAML profile or merge override document.
    Yaml,
    /// JavaScript override script (`function main(config, profileName)`).
    JavaScript,
}

impl EditorLanguage {
    /// Canonical lowercase language identifier registered with `gpui-base`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yaml => "yaml",
            Self::JavaScript => "javascript",
        }
    }

    /// Human-readable display label for toolbars and accessibility descriptions.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Yaml => "YAML",
            Self::JavaScript => "JavaScript",
        }
    }

    /// Resolves a language name or common alias (`yaml`, `yml`, `javascript`, `js`), case-insensitively.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "yaml" | "yml" => Some(Self::Yaml),
            "javascript" | "js" | "mjs" | "cjs" => Some(Self::JavaScript),
            _ => None,
        }
    }

    /// Returns the compiled Tree-sitter grammar for this language.
    pub(crate) fn grammar(self) -> tree_sitter::Language {
        match self {
            Self::Yaml => tree_sitter_yaml::LANGUAGE.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        }
    }

    /// Returns the Tree-sitter syntax highlighting query for this language.
    pub(crate) const fn highlights_query(self) -> &'static str {
        match self {
            Self::Yaml => tree_sitter_yaml::HIGHLIGHTS_QUERY,
            Self::JavaScript => tree_sitter_javascript::HIGHLIGHT_QUERY,
        }
    }
}

impl From<EditorLanguage> for SharedString {
    fn from(language: EditorLanguage) -> Self {
        SharedString::new_static(language.as_str())
    }
}

/// Registers Verve's YAML and JavaScript [`LanguageProvider`] with `gpui-base`.
///
/// Call once at application startup (after `verve_ui_kit::init_ui_kit`) before
/// creating [`crate::CodeEditor`] instances.
pub fn init(cx: &mut App) {
    set_language_provider(Rc::new(VerveLanguageProvider::new()), cx);
}

struct VerveLanguageProvider {
    defaults: HashMap<&'static str, Rc<LanguageConfig>>,
    fallback: Rc<LanguageConfig>,
}

impl VerveLanguageProvider {
    fn new() -> Self {
        let mut defaults = HashMap::with_capacity(2);
        defaults.insert(
            EditorLanguage::Yaml.as_str(),
            Rc::new(yaml_language_config()),
        );
        defaults.insert(
            EditorLanguage::JavaScript.as_str(),
            Rc::new(javascript_language_config()),
        );
        Self {
            defaults,
            fallback: Rc::new(LanguageConfig::default()),
        }
    }
}

impl LanguageProvider for VerveLanguageProvider {
    fn language_name(&self, name: &str) -> SharedString {
        if let Some(lang) = EditorLanguage::from_name(name) {
            SharedString::new_static(lang.as_str())
        } else {
            name.trim().to_ascii_lowercase().into()
        }
    }

    fn config(&self, name: &str) -> Rc<LanguageConfig> {
        let canonical = EditorLanguage::from_name(name).map(EditorLanguage::as_str);
        canonical
            .and_then(|key| self.defaults.get(key))
            .unwrap_or(&self.fallback)
            .clone()
    }

    fn syntax_context_provider(&self, name: &str) -> Option<Rc<dyn SyntaxContextProvider>> {
        let lang = EditorLanguage::from_name(name)?;
        TreeSitterSyntaxContext::new(lang.grammar())
            .map(|provider| Rc::new(provider) as Rc<dyn SyntaxContextProvider>)
    }
}

fn yaml_language_config() -> LanguageConfig {
    static YAML_INDENT: LazyLock<IndentationRules> = LazyLock::new(|| {
        IndentationRules::new(
            Regex::new(r"(:\s*$|[\{\[]\s*$)").expect("valid YAML increase-indent regex"),
            Regex::new(r"^\s*[\}\]]").expect("valid YAML decrease-indent regex"),
        )
    });

    LanguageConfig::default()
        .brackets([BracketPair::new("{", "}"), BracketPair::new("[", "]")])
        .auto_closing_pairs(
            [
                AutoClosingPair::new("{", "}"),
                AutoClosingPair::new("[", "]"),
                AutoClosingPair::new("\"", "\""),
                AutoClosingPair::new("'", "'"),
            ]
            .into_iter()
            .map(|pair| pair.not_in([SyntaxContext::String, SyntaxContext::Comment])),
        )
        .indentation_rules(YAML_INDENT.clone())
}

fn javascript_language_config() -> LanguageConfig {
    static JS_INDENT: LazyLock<IndentationRules> = LazyLock::new(|| {
        IndentationRules::new(
            Regex::new(r"[\{\(\[]\s*$").expect("valid JS increase-indent regex"),
            Regex::new(r"^\s*[\}\)\]]").expect("valid JS decrease-indent regex"),
        )
    });

    LanguageConfig::default()
        .brackets([
            BracketPair::new("{", "}"),
            BracketPair::new("[", "]"),
            BracketPair::new("(", ")"),
        ])
        .auto_closing_pairs(
            [
                AutoClosingPair::new("{", "}"),
                AutoClosingPair::new("[", "]"),
                AutoClosingPair::new("(", ")"),
                AutoClosingPair::new("\"", "\""),
                AutoClosingPair::new("'", "'"),
                AutoClosingPair::new("`", "`"),
            ]
            .into_iter()
            .map(|pair| pair.not_in([SyntaxContext::String, SyntaxContext::Comment])),
        )
        .indentation_rules(JS_INDENT.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_language_aliases_and_configs() {
        let provider = VerveLanguageProvider::new();
        assert_eq!(provider.language_name("yml").as_ref(), "yaml");
        assert_eq!(provider.language_name("YAML").as_ref(), "yaml");
        assert_eq!(provider.language_name("js").as_ref(), "javascript");
        assert_eq!(provider.language_name("JavaScript").as_ref(), "javascript");

        let yaml_cfg = provider.config("yml");
        assert!(
            yaml_cfg
                .indentation_rules
                .as_ref()
                .and_then(|rules| rules.increase_indent_pattern.as_ref())
                .is_some_and(|re| re.is_match("dns:"))
        );
        assert_eq!(yaml_cfg.brackets.len(), 2);

        let js_cfg = provider.config("js");
        assert!(
            js_cfg
                .indentation_rules
                .as_ref()
                .and_then(|rules| rules.increase_indent_pattern.as_ref())
                .is_some_and(|re| re.is_match("function main(config) {"))
        );
        assert_eq!(js_cfg.brackets.len(), 3);

        assert!(provider.syntax_context_provider("yaml").is_some());
        assert!(provider.syntax_context_provider("js").is_some());
        assert!(provider.syntax_context_provider("unknown").is_none());
    }
}
