//! Material Design 3 syntax highlighting theme, monospace font probing, and icon helpers.

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use gpui::{App, FontStyle, FontWeight, HighlightStyle, Hsla, SharedString};
use gpui_base::TypographyTokens;
use gpui_base::input::HighlightStyleResolver;
use gpui_material::foundation::color as argb_to_hsla;
use gpui_material::theme::{Argb, ColorRole, harmonize_color};
use gpui_material::{Icon, MaterialTheme, material_theme};
use gpui_material_symbols::Symbol;
use verve_ui_kit::{is_dark_theme, role_color};

/// Material Design 3 syntax highlight palette derived from the active [`MaterialTheme`].
///
/// Colors automatically adapt to Light/Dark appearance and harmonize with the active
/// Material 3 dynamic seed color so code feels native to Verve's surfaces.
#[derive(Clone, Debug)]
pub struct MaterialHighlightTheme {
    is_dark: bool,
    on_surface: Hsla,
    keyword: Hsla,
    property: Hsla,
    string: Hsla,
    escape: Hsla,
    number: Hsla,
    boolean: Hsla,
    function: Hsla,
    type_name: Hsla,
    builtin: Hsla,
    comment: Hsla,
    operator: Hsla,
    punctuation: Hsla,
    attribute: Hsla,
}

impl MaterialHighlightTheme {
    /// Builds a harmonized syntax palette from `theme`.
    pub fn from_material_theme(theme: &MaterialTheme) -> Self {
        let is_dark = is_dark_theme(theme);
        let primary_argb = theme.colors.color(ColorRole::Primary);

        let harmonized = |light_hex: u32, dark_hex: u32| -> Hsla {
            let base = if is_dark { dark_hex } else { light_hex };
            argb_to_hsla(harmonize_color(Argb::from_u32(base), primary_argb))
        };

        let on_surface = role_color(theme, ColorRole::OnSurface);
        let on_surface_variant = role_color(theme, ColorRole::OnSurfaceVariant);
        let primary = role_color(theme, ColorRole::Primary);
        let tertiary = role_color(theme, ColorRole::Tertiary);

        Self {
            is_dark,
            on_surface,
            keyword: harmonized(0xFF7C_3AED, 0xFFC4_B5FD),
            property: primary,
            string: harmonized(0xFF1B_6E46, 0xFF86_EFAC),
            escape: harmonized(0xFFB4_5309, 0xFFFDE047),
            number: harmonized(0xFFC2_410C, 0xFFFD_BA74),
            boolean: harmonized(0xFF9D_174D, 0xFFF9_A8D4),
            function: harmonized(0xFF1D_4ED8, 0xFF93_C5FD),
            type_name: tertiary,
            builtin: harmonized(0xFF0E_7490, 0xFF67_E8F9),
            comment: on_surface_variant.opacity(if is_dark { 0.72 } else { 0.70 }),
            operator: harmonized(0xFF47_5569, 0xFFCB_D5E1),
            punctuation: on_surface_variant.opacity(if is_dark { 0.82 } else { 0.78 }),
            attribute: harmonized(0xFF6D_28D9, 0xFFD8_B4FE),
        }
    }

    /// Reads the active [`MaterialTheme`] from `cx` and builds a [`MaterialHighlightTheme`].
    pub fn from_cx(cx: &App) -> Self {
        Self::from_material_theme(material_theme(cx))
    }

    /// Returns a cached [`Arc<MaterialHighlightTheme>`] for the active [`MaterialTheme`],
    /// avoiding repeated HCT `harmonize_color` calculations on every render frame.
    pub fn cached_for_cx(cx: &App) -> Arc<Self> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        struct CacheKey {
            is_dark: bool,
            primary: Argb,
            tertiary: Argb,
            on_surface: Argb,
            on_surface_variant: Argb,
        }

        let theme = material_theme(cx);
        let key = CacheKey {
            is_dark: is_dark_theme(theme),
            primary: theme.colors.color(ColorRole::Primary),
            tertiary: theme.colors.color(ColorRole::Tertiary),
            on_surface: theme.colors.color(ColorRole::OnSurface),
            on_surface_variant: theme.colors.color(ColorRole::OnSurfaceVariant),
        };

        thread_local! {
            static CACHE: RefCell<Option<(CacheKey, Arc<MaterialHighlightTheme>)>> =
                const { RefCell::new(None) };
        }

        CACHE.with(|cache| {
            let mut slot = cache.borrow_mut();
            if let Some((cached_key, cached_theme)) = slot.as_ref()
                && *cached_key == key
            {
                return Arc::clone(cached_theme);
            }
            let built = Arc::new(Self::from_material_theme(theme));
            *slot = Some((key, Arc::clone(&built)));
            built
        })
    }

    /// Returns whether this palette was built for a Dark Material theme.
    pub const fn is_dark(&self) -> bool {
        self.is_dark
    }

    fn resolve_exact(&self, name: &str) -> Option<HighlightStyle> {
        let style = match name {
            "keyword" | "keyword.control" | "keyword.function" | "keyword.return" => {
                HighlightStyle {
                    color: Some(self.keyword),
                    font_weight: Some(FontWeight::MEDIUM),
                    ..Default::default()
                }
            }
            "keyword.operator" => HighlightStyle::color(self.operator),
            "property" | "tag" | "title" => HighlightStyle::color(self.property),
            "string" | "string.special" | "string.regex" => HighlightStyle::color(self.string),
            "escape" | "string.escape" => HighlightStyle {
                color: Some(self.escape),
                font_weight: Some(FontWeight::MEDIUM),
                ..Default::default()
            },
            "number" | "constant.numeric" => HighlightStyle::color(self.number),
            "boolean" | "constant.builtin" => HighlightStyle {
                color: Some(self.boolean),
                font_weight: Some(FontWeight::MEDIUM),
                ..Default::default()
            },
            "constant" => HighlightStyle::color(self.boolean),
            "function" | "function.method" | "function.builtin" | "constructor" => {
                HighlightStyle::color(self.function)
            }
            "type" | "type.builtin" => HighlightStyle::color(self.type_name),
            "variable.builtin" => HighlightStyle {
                color: Some(self.builtin),
                font_style: Some(FontStyle::Italic),
                ..Default::default()
            },
            "variable" | "embedded" => HighlightStyle::color(self.on_surface),
            "comment" => HighlightStyle {
                color: Some(self.comment),
                font_style: Some(FontStyle::Italic),
                ..Default::default()
            },
            "operator" => HighlightStyle::color(self.operator),
            "punctuation"
            | "punctuation.delimiter"
            | "punctuation.bracket"
            | "punctuation.special" => HighlightStyle::color(self.punctuation),
            "attribute" | "label" => HighlightStyle::color(self.attribute),
            _ => return None,
        };
        Some(style)
    }
}

impl HighlightStyleResolver for MaterialHighlightTheme {
    fn style(&self, name: &str) -> Option<HighlightStyle> {
        let mut candidate = name;
        loop {
            if let Some(style) = self.resolve_exact(candidate) {
                return Some(style);
            }
            let (prefix, _) = candidate.rsplit_once('.')?;
            candidate = prefix;
        }
    }
}

const SYSTEM_UI_FONT: &str = ".SystemUIFont";

const MONO_FONT_CANDIDATES: &[&str] = if cfg!(target_os = "macos") {
    &[
        "JetBrains Mono",
        "SF Mono",
        "Menlo",
        "Monaco",
        "Courier New",
    ]
} else if cfg!(target_os = "windows") {
    &["JetBrains Mono", "Cascadia Mono", "Consolas", "Courier New"]
} else {
    &[
        "JetBrains Mono",
        "Noto Sans Mono",
        "DejaVu Sans Mono",
        "Liberation Mono",
        "Ubuntu Mono",
    ]
};

/// Resolves an installed monospace font family once per process, falling back safely to
/// `".SystemUIFont"` so GPUI text shaping never panics in minimal or headless environments.
pub(crate) fn mono_font_family(cx: &App) -> SharedString {
    static RESOLVED: OnceLock<SharedString> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            let installed = cx.text_system().all_font_names();
            let base_default = TypographyTokens::default().mono;
            first_installed_font(&base_default, MONO_FONT_CANDIDATES, &installed)
        })
        .clone()
}

fn first_installed_font(
    base_default: &str,
    candidates: &[&str],
    installed: &[String],
) -> SharedString {
    candidates
        .iter()
        .copied()
        .chain(std::iter::once(base_default))
        .find(|candidate| installed.iter().any(|name| name == candidate))
        .unwrap_or(SYSTEM_UI_FONT)
        .to_string()
        .into()
}

/// Converts a Material Symbol into a theme-tinted [`gpui_material::Icon`].
pub(crate) fn symbol_icon(symbol: Symbol) -> Icon {
    let svg = symbol
        .icon()
        .to_svg()
        .expect("embedded Material Symbol must render SVG");
    Icon::svg_data(svg.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme};

    #[test]
    fn resolves_styles_in_light_dark_and_with_different_seeds() {
        let light_teal = MaterialHighlightTheme::from_material_theme(&build_material_theme(
            AppearanceMode::Light,
            Some(DEFAULT_SEED_ARGB),
            false,
        ));
        let dark_teal = MaterialHighlightTheme::from_material_theme(&build_material_theme(
            AppearanceMode::Dark,
            Some(DEFAULT_SEED_ARGB),
            true,
        ));
        let light_terracotta = MaterialHighlightTheme::from_material_theme(&build_material_theme(
            AppearanceMode::Light,
            Some(0xFF9C_413D),
            false,
        ));

        assert!(!light_teal.is_dark());
        assert!(dark_teal.is_dark());

        // Dotted capture fallback works (e.g. `function.method.call` -> `function.method` -> `function`).
        assert_eq!(
            light_teal.style("function.method.call"),
            light_teal.style("function.method")
        );
        assert!(light_teal.style("keyword").unwrap().color.is_some());
        assert!(light_teal.style("comment").unwrap().font_style == Some(FontStyle::Italic));

        // Light vs Dark produce distinct colors.
        assert_ne!(
            light_teal.style("string").unwrap().color,
            dark_teal.style("string").unwrap().color
        );
        assert_ne!(
            light_teal.style("property").unwrap().color,
            dark_teal.style("property").unwrap().color
        );

        // Dynamic seed colors visibly update harmonized syntax tokens.
        assert_ne!(
            light_teal.style("property").unwrap().color,
            light_terracotta.style("property").unwrap().color
        );
        assert_ne!(
            light_teal.style("string").unwrap().color,
            light_terracotta.style("string").unwrap().color
        );
    }

    #[test]
    fn font_probe_falls_back_cleanly() {
        let installed = vec!["Consolas".to_string(), ".SystemUIFont".to_string()];
        assert_eq!(
            first_installed_font("Menlo", &["JetBrains Mono", "Consolas"], &installed).as_ref(),
            "Consolas"
        );
        let empty: Vec<String> = Vec::new();
        assert_eq!(
            first_installed_font("Menlo", &["JetBrains Mono"], &empty).as_ref(),
            ".SystemUIFont"
        );
    }
}
