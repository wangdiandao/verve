//! Declarative 5-route navigation registry for [`crate::shell::AppShell`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_material::Icon;
use gpui_material_symbols::Symbol;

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

/// Static metadata entry describing a navigation route in the sidebar.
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

fn cached_symbol_svg_bytes(symbol: Symbol) -> Arc<[u8]> {
    static CACHE: OnceLock<Mutex<HashMap<Symbol, Arc<[u8]>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(bytes) = guard.get(&symbol)
    {
        return Arc::clone(bytes);
    }

    let rendered: Arc<[u8]> = symbol
        .icon()
        .to_svg()
        .expect("embedded Material Symbol must render SVG")
        .into_bytes()
        .into();

    if let Ok(mut guard) = cache.lock() {
        Arc::clone(guard.entry(symbol).or_insert_with(|| Arc::clone(&rendered)))
    } else {
        rendered
    }
}

/// Converts a Material Symbol into a theme-tinted [`gpui_material::Icon`], caching rendered SVG
/// bytes once per symbol for the lifetime of the process.
pub(crate) fn symbol_icon(symbol: Symbol) -> Icon {
    Icon::svg_data(cached_symbol_svg_bytes(symbol))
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

    /// Material Symbol icon for this navigation destination.
    pub fn icon(self) -> Icon {
        let symbol = match self {
            Self::Overview => Symbol::DASHBOARD,
            Self::Proxies => Symbol::PUBLIC,
            Self::Profiles => Symbol::DESCRIPTION,
            Self::Activity => Symbol::MONITORING,
            Self::Settings => Symbol::SETTINGS,
        };
        symbol_icon(symbol)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_icon_cache_reuses_same_arc_allocation() {
        let first = cached_symbol_svg_bytes(Symbol::DASHBOARD);
        let second = cached_symbol_svg_bytes(Symbol::DASHBOARD);
        assert!(Arc::ptr_eq(&first, &second));
        assert!(!first.is_empty());

        let other = cached_symbol_svg_bytes(Symbol::SETTINGS);
        assert!(!Arc::ptr_eq(&first, &other));
    }
}
