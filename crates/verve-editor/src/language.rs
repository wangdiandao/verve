//! Editor language definitions, editing rules, and `gpui-base` [`LanguageProvider`] registration.

use std::cell::OnceCell;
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
        let trimmed = name.trim();
        if trimmed.eq_ignore_ascii_case("yaml") || trimmed.eq_ignore_ascii_case("yml") {
            Some(Self::Yaml)
        } else if trimmed.eq_ignore_ascii_case("javascript")
            || trimmed.eq_ignore_ascii_case("js")
            || trimmed.eq_ignore_ascii_case("mjs")
            || trimmed.eq_ignore_ascii_case("cjs")
        {
            Some(Self::JavaScript)
        } else {
            None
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
    yaml: OnceCell<Rc<LanguageConfig>>,
    javascript: OnceCell<Rc<LanguageConfig>>,
    fallback: OnceCell<Rc<LanguageConfig>>,
}

impl VerveLanguageProvider {
    fn new() -> Self {
        Self {
            yaml: OnceCell::new(),
            javascript: OnceCell::new(),
            fallback: OnceCell::new(),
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
        match EditorLanguage::from_name(name) {
            Some(EditorLanguage::Yaml) => self
                .yaml
                .get_or_init(|| Rc::new(yaml_language_config()))
                .clone(),
            Some(EditorLanguage::JavaScript) => self
                .javascript
                .get_or_init(|| Rc::new(javascript_language_config()))
                .clone(),
            None => self
                .fallback
                .get_or_init(|| Rc::new(LanguageConfig::default()))
                .clone(),
        }
    }

    fn syntax_context_provider(&self, name: &str) -> Option<Rc<dyn SyntaxContextProvider>> {
        let lang = EditorLanguage::from_name(name)?;
        TreeSitterSyntaxContext::for_language(lang)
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

    #[test]
    fn initializes_language_configs_lazily_on_demand() {
        let provider = VerveLanguageProvider::new();
        assert!(provider.yaml.get().is_none());
        assert!(provider.javascript.get().is_none());
        assert!(provider.fallback.get().is_none());

        // Name normalization does not force any regex or LanguageConfig initialization.
        assert_eq!(provider.language_name("  YML ").as_ref(), "yaml");
        assert_eq!(provider.language_name("mjs").as_ref(), "javascript");
        assert!(provider.yaml.get().is_none());
        assert!(provider.javascript.get().is_none());
        assert!(provider.fallback.get().is_none());

        // Requesting YAML initializes only the YAML config and caches the Rc.
        let yaml_first = provider.config("yaml");
        assert!(provider.yaml.get().is_some());
        assert!(provider.javascript.get().is_none());
        assert!(provider.fallback.get().is_none());
        let yaml_second = provider.config("YML");
        assert!(Rc::ptr_eq(&yaml_first, &yaml_second));
        assert!(
            yaml_first
                .indentation_rules
                .as_ref()
                .and_then(|rules| rules.decrease_indent_pattern.as_ref())
                .is_some_and(|re| re.is_match("  }"))
        );

        // Requesting JavaScript initializes only the JS config and caches the Rc.
        let js_first = provider.config("javascript");
        assert!(provider.javascript.get().is_some());
        assert!(provider.fallback.get().is_none());
        let js_second = provider.config("cjs");
        assert!(Rc::ptr_eq(&js_first, &js_second));
        assert!(
            js_first
                .indentation_rules
                .as_ref()
                .and_then(|rules| rules.decrease_indent_pattern.as_ref())
                .is_some_and(|re| re.is_match("  ])"))
        );

        // Unknown languages lazily initialize and reuse the default fallback config.
        let fallback_first = provider.config("toml");
        assert!(provider.fallback.get().is_some());
        let fallback_second = provider.config("plain");
        assert!(Rc::ptr_eq(&fallback_first, &fallback_second));
        assert_eq!(
            fallback_first.brackets.len(),
            LanguageConfig::default().brackets.len()
        );
        assert!(fallback_first.indentation_rules.is_none());
    }
}
