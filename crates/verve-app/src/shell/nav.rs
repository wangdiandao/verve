//! Declarative 5-route navigation registry and variable-axis Material Symbols icon helpers
//! for [`crate::shell::AppShell`] and vertical feature slices.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use gpui_material::Icon;
use gpui_material_symbols::{Style as SymbolStyle, Symbol};

/// Top-level route identifiers corresponding to the 5 vertical feature slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RouteId {
    /// Network takeover, active profile summary, and live traffic overview.
    #[default]
    Overview,
    /// Proxy groups, node selection, and latency checks.
    Proxies,
    /// Local and remote YAML profile management and activation.
    Profiles,
    /// Scoped Connections / Rules / Logs troubleshooting center.
    Activity,
    /// Network, service, and appearance configuration.
    Settings,
}

/// Static metadata entry describing a navigation route in the top navigation bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteDescriptor {
    /// Strongly typed route identifier.
    pub route: RouteId,
    /// Stable string identifier used by Material navigation primitives.
    pub id: &'static str,
    /// Visible English route label.
    pub label: &'static str,
}

const ROUTES: [RouteDescriptor; 5] = [
    RouteDescriptor {
        route: RouteId::Overview,
        id: "overview",
        label: "Overview",
    },
    RouteDescriptor {
        route: RouteId::Proxies,
        id: "proxies",
        label: "Proxies",
    },
    RouteDescriptor {
        route: RouteId::Profiles,
        id: "profiles",
        label: "Profiles",
    },
    RouteDescriptor {
        route: RouteId::Activity,
        id: "activity",
        label: "Activity",
    },
    RouteDescriptor {
        route: RouteId::Settings,
        id: "settings",
        label: "Settings",
    },
];

/// Returns the ordered slice of all 5 registered application routes.
pub const fn route_registry() -> &'static [RouteDescriptor] {
    &ROUTES
}

type SymbolCacheKey = (Symbol, SymbolStyle, bool);

thread_local! {
    /// Lock-free L1 cache on the UI thread holding shared `Arc<[u8]>` handles populated from the
    /// process-wide `RwLock` cache so hot-path `symbol_icon(...)` calls incur zero lock contention.
    static LOCAL_SYMBOL_CACHE: RefCell<HashMap<SymbolCacheKey, Arc<[u8]>>> =
        RefCell::new(HashMap::new());
}

fn cached_symbol_svg_bytes(symbol: Symbol, style: SymbolStyle, filled: bool) -> Arc<[u8]> {
    let key = (symbol, style, filled);
    if let Some(bytes) = LOCAL_SYMBOL_CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
        return bytes;
    }

    static GLOBAL_CACHE: OnceLock<RwLock<HashMap<SymbolCacheKey, Arc<[u8]>>>> = OnceLock::new();
    let cache = GLOBAL_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(guard) = cache.read()
        && let Some(bytes) = guard.get(&key)
    {
        let shared = Arc::clone(bytes);
        LOCAL_SYMBOL_CACHE.with(|local| {
            local.borrow_mut().insert(key, Arc::clone(&shared));
        });
        return shared;
    }

    let rendered: Arc<[u8]> = symbol
        .icon()
        .style(style)
        .filled(filled)
        .to_svg()
        .or_else(|_| symbol.icon().filled(filled).to_svg())
        .or_else(|_| symbol.icon().to_svg())
        .expect("embedded Material Symbol must render SVG")
        .into_bytes()
        .into();

    let canonical = if let Ok(mut guard) = cache.write() {
        Arc::clone(guard.entry(key).or_insert_with(|| Arc::clone(&rendered)))
    } else {
        rendered
    };
    LOCAL_SYMBOL_CACHE.with(|local| {
        local.borrow_mut().insert(key, Arc::clone(&canonical));
    });
    canonical
}

/// Converts a Material Symbol into a theme-tinted rounded outlined [`gpui_material::Icon`],
/// caching rendered SVG bytes once per `(symbol, style, filled)` combination for the process lifetime.
pub fn symbol_icon(symbol: Symbol) -> Icon {
    symbol_icon_styled(symbol, SymbolStyle::Rounded, false)
}

/// Converts a Material Symbol into a theme-tinted rounded filled (`FILL=1`) [`gpui_material::Icon`].
pub fn symbol_icon_filled(symbol: Symbol) -> Icon {
    symbol_icon_styled(symbol, SymbolStyle::Rounded, true)
}

/// Converts a Material Symbol into a theme-tinted rounded [`gpui_material::Icon`] that switches
/// between filled (`active == true`) and outlined (`active == false`) variable axes.
pub fn symbol_icon_state(symbol: Symbol, filled: bool) -> Icon {
    symbol_icon_styled(symbol, SymbolStyle::Rounded, filled)
}

/// Converts a Material Symbol into a theme-tinted [`gpui_material::Icon`] with explicit style and fill axis.
pub fn symbol_icon_styled(symbol: Symbol, style: SymbolStyle, filled: bool) -> Icon {
    Icon::svg_data(cached_symbol_svg_bytes(symbol, style, filled))
}

/// Monochrome GitHub Invertocat mark framed on the 20/24 circular optical grid used by
/// Material Symbols so it balances cleanly beside outlined action icons.
const GITHUB_MARK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-2.4 -2.4 28.8 28.8"><path fill="black" d="M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12"/></svg>"#;

fn cached_github_svg_bytes() -> Arc<[u8]> {
    static BYTES: OnceLock<Arc<[u8]>> = OnceLock::new();
    Arc::clone(BYTES.get_or_init(|| Arc::from(GITHUB_MARK_SVG)))
}

/// Returns a theme-tinted monochrome GitHub mark [`gpui_material::Icon`].
pub fn github_icon() -> Icon {
    Icon::svg_data(cached_github_svg_bytes())
}

impl RouteId {
    /// All 5 routes in navigation order.
    pub const ALL: [Self; 5] = [
        Self::Overview,
        Self::Proxies,
        Self::Profiles,
        Self::Activity,
        Self::Settings,
    ];

    /// Stable string key for this route.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Proxies => "proxies",
            Self::Profiles => "profiles",
            Self::Activity => "activity",
            Self::Settings => "settings",
        }
    }

    /// Parses a [`RouteId`] from its stable string key.
    pub fn from_id_str(id: &str) -> Option<Self> {
        match id {
            "overview" => Some(Self::Overview),
            "proxies" => Some(Self::Proxies),
            "profiles" => Some(Self::Profiles),
            "activity" => Some(Self::Activity),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }

    /// Human-readable navigation label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Proxies => "Proxies",
            Self::Profiles => "Profiles",
            Self::Activity => "Activity",
            Self::Settings => "Settings",
        }
    }

    /// `rust-i18n` translation key for this navigation destination.
    pub const fn label_key(self) -> &'static str {
        match self {
            Self::Overview => "nav.overview",
            Self::Proxies => "nav.proxies",
            Self::Profiles => "nav.profiles",
            Self::Activity => "nav.activity",
            Self::Settings => "nav.settings",
        }
    }

    /// Localized navigation label for the active `rust-i18n` locale.
    pub fn localized_label(self) -> String {
        rust_i18n::t!(self.label_key()).into_owned()
    }

    /// Underlying Material Symbol for this navigation destination.
    pub const fn symbol(self) -> Symbol {
        match self {
            Self::Overview => Symbol::DASHBOARD,
            Self::Proxies => Symbol::PUBLIC,
            Self::Profiles => Symbol::DESCRIPTION,
            Self::Activity => Symbol::MONITORING,
            Self::Settings => Symbol::SETTINGS,
        }
    }

    /// Outlined Material Symbol icon for this navigation destination.
    pub fn icon(self) -> Icon {
        symbol_icon(self.symbol())
    }

    /// State-aware Material Symbol icon: filled (`FILL=1`) when `active`, outlined when resting.
    pub fn icon_for_state(self, active: bool) -> Icon {
        symbol_icon_state(self.symbol(), active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_icon_cache_reuses_same_arc_allocation_and_distinguishes_filled_axis() {
        let outlined_first =
            cached_symbol_svg_bytes(Symbol::DASHBOARD, SymbolStyle::Rounded, false);
        let outlined_second =
            cached_symbol_svg_bytes(Symbol::DASHBOARD, SymbolStyle::Rounded, false);
        assert!(Arc::ptr_eq(&outlined_first, &outlined_second));
        assert!(!outlined_first.is_empty());

        let filled = cached_symbol_svg_bytes(Symbol::DASHBOARD, SymbolStyle::Rounded, true);
        assert!(!Arc::ptr_eq(&outlined_first, &filled));
        assert_ne!(outlined_first.as_ref(), filled.as_ref());

        let other = cached_symbol_svg_bytes(Symbol::SETTINGS, SymbolStyle::Rounded, false);
        assert!(!Arc::ptr_eq(&outlined_first, &other));
    }

    #[test]
    fn github_icon_svg_caches_shared_bytes_and_rasterizes_cleanly() {
        let first = cached_github_svg_bytes();
        let second = cached_github_svg_bytes();
        assert!(Arc::ptr_eq(&first, &second));

        let source = std::str::from_utf8(&first).expect("github SVG must be valid UTF-8");
        assert!(source.starts_with("<svg "));
        assert!(!source.contains("<text") && !source.contains("<image"));
        assert!(!source.contains("href="));

        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        for scale in [1.0_f32, 2.0] {
            let image = renderer
                .render_single_frame(&first, scale)
                .expect("github SVG must rasterize without external assets");
            assert!(
                image
                    .as_bytes(0)
                    .expect("rasterized SVG frame must exist")
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[3] != 0),
                "github SVG must paint visible pixels at scale {scale}"
            );
        }
    }
}
