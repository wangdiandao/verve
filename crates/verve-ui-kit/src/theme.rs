//! Material 3 theme initialization, appearance modes, and semantic status/latency tokens.

use std::sync::{LazyLock, OnceLock};

use gpui::{App, Global, Hsla, SharedString};
use gpui_base::TypographyTokens;
use gpui_material::MaterialTheme;
use gpui_material::foundation::color as argb_to_hsla;
use gpui_material::theme::{
    Appearance, Argb, ColorRole, ColorScheme, ContrastLevel, Density, DynamicVariant, MotionScheme,
    SpecVersion,
};
use serde::{Deserialize, Serialize};

/// Default Material 3 Editorial Sanctuary sage seed color (`0xFF386A20`).
pub const DEFAULT_SEED_ARGB: u32 = 0xFF38_6A20;

/// Curated Material 3 Expressive dynamic-color seed preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ThemeSeedPreset {
    /// Stable preset identifier (used as i18n/element key).
    pub id: &'static str,
    /// Opaque ARGB seed color (`0xFFRRGGBB`).
    pub argb: u32,
}

/// Seven curated Material 3 dynamic-color seed presets anchored by Editorial Sanctuary Sage.
pub const SEED_COLOR_PRESETS: &[ThemeSeedPreset] = &[
    ThemeSeedPreset {
        id: "sage",
        argb: 0xFF38_6A20,
    },
    ThemeSeedPreset {
        id: "terracotta",
        argb: 0xFF9C_4221,
    },
    ThemeSeedPreset {
        id: "violet",
        argb: 0xFF67_50A4,
    },
    ThemeSeedPreset {
        id: "ocean",
        argb: 0xFF00_6493,
    },
    ThemeSeedPreset {
        id: "rose",
        argb: 0xFF8E_4562,
    },
    ThemeSeedPreset {
        id: "deep_teal",
        argb: 0xFF00_6A6A,
    },
    ThemeSeedPreset {
        id: "indigo",
        argb: 0xFF4F_5B92,
    },
];

/// Parses a hex color string (`#RRGGBB`, `RRGGBB`, `#AARRGGBB`, or `0xFFRRGGBB`)
/// into an opaque ARGB seed color (`0xFF00_0000 | rgb`).
pub fn parse_hex_seed_color(input: &str) -> Option<u32> {
    let trimmed = input.trim();
    let hex = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("0x"))
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);

    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }

    let parsed = u32::from_str_radix(hex, 16).ok()?;
    Some(0xFF00_0000 | (parsed & 0x00FF_FFFF))
}

/// Formats an ARGB seed color (`0xFFRRGGBB`) as uppercase `"#RRGGBB"`.
pub fn format_hex_seed_color(argb: u32) -> String {
    format!("#{:06X}", argb & 0x00FF_FFFF)
}

/// User-facing appearance preference matching `verve-config`'s `"light" | "dark" | "system"` contract.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppearanceMode {
    /// Always use the Light Material 3 palette.
    Light,
    /// Always use the Dark Material 3 palette.
    Dark,
    /// Follow the host operating system's appearance setting.
    #[default]
    System,
}

impl AppearanceMode {
    /// Parses a persisted configuration string (`"light"`, `"dark"`, or `"system"`, case-insensitive).
    pub fn from_config_str(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("light") {
            Some(Self::Light)
        } else if trimmed.eq_ignore_ascii_case("dark") {
            Some(Self::Dark)
        } else if trimmed.eq_ignore_ascii_case("system") {
            Some(Self::System)
        } else {
            None
        }
    }

    /// Returns the canonical lowercase configuration string (`"light"`, `"dark"`, or `"system"`).
    pub const fn as_config_str(&self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    /// Resolves this preference to a concrete Material [`Appearance`] given the host `system_dark` state.
    pub const fn resolve_appearance(&self, system_dark: bool) -> Appearance {
        match self {
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
            Self::System => {
                if system_dark {
                    Appearance::Dark
                } else {
                    Appearance::Light
                }
            }
        }
    }
}

/// Machine-local Material 3 UI density preference matching `verve-config`'s
/// `"compact" | "standard" | "comfortable"` contract in `local.toml`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiDensity {
    /// Tighter desktop spacing (`-4dp` Material delta plus tighter Verve container padding).
    Compact,
    /// Default Material 3 spacing (`0dp` delta).
    #[default]
    Standard,
    /// Roomier desktop spacing (`+4dp` Material delta plus roomier Verve container padding).
    Comfortable,
}

impl UiDensity {
    /// Parses a persisted configuration string (`"compact"`, `"standard"`, or `"comfortable"`,
    /// case-insensitive).
    pub fn from_config_str(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("compact") {
            Some(Self::Compact)
        } else if trimmed.eq_ignore_ascii_case("standard") {
            Some(Self::Standard)
        } else if trimmed.eq_ignore_ascii_case("comfortable") {
            Some(Self::Comfortable)
        } else {
            None
        }
    }

    /// Returns the canonical lowercase configuration string (`"compact"`, `"standard"`, or
    /// `"comfortable"`).
    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Comfortable => "comfortable",
        }
    }

    /// Converts this preference into `gpui-material`'s [`Density`] token.
    pub const fn to_material_density(self) -> Density {
        match self {
            Self::Compact => Density::Compact,
            Self::Standard => Density::Standard,
            Self::Comfortable => Density::Comfortable,
        }
    }

    /// Converts a `gpui-material` [`Density`] token into [`UiDensity`].
    pub const fn from_material_density(density: Density) -> Self {
        match density {
            Density::Compact => Self::Compact,
            Density::Standard => Self::Standard,
            Density::Comfortable => Self::Comfortable,
        }
    }

    /// Returns the signed unit step (`-1.0`, `0.0`, or `+1.0`) used to scale Verve container
    /// spacing alongside Material component density.
    pub const fn spacing_step(self) -> f32 {
        match self {
            Self::Compact => -1.0,
            Self::Standard => 0.0,
            Self::Comfortable => 1.0,
        }
    }
}

/// Builds a [`MaterialTheme`] for the requested [`AppearanceMode`], optional seed ARGB color,
/// and current host `system_dark` flag using [`UiDensity::Standard`].
///
/// Enables Material 3 Expressive spring physics ([`MotionScheme::Expressive`]) and, when
/// `seed_argb` is supplied, derives a serene TonalSpot dynamic color scheme
/// ([`DynamicVariant::TonalSpot`], [`SpecVersion::Spec2021`]) matching Concept C's Editorial
/// Sanctuary tonal hierarchy. When `seed_argb` is `None`, the Material 3 baseline color scheme is
/// used with Expressive motion.
pub fn build_material_theme(
    mode: AppearanceMode,
    seed_argb: Option<u32>,
    system_dark: bool,
) -> MaterialTheme {
    build_material_theme_with_density(mode, seed_argb, system_dark, UiDensity::Standard)
}

/// Builds a [`MaterialTheme`] with the requested [`AppearanceMode`], optional seed ARGB color,
/// host `system_dark` flag, and machine-local [`UiDensity`] at [`ContrastLevel::Standard`].
pub fn build_material_theme_with_density(
    mode: AppearanceMode,
    seed_argb: Option<u32>,
    system_dark: bool,
    density: UiDensity,
) -> MaterialTheme {
    build_material_theme_with_options(
        mode,
        seed_argb,
        system_dark,
        density,
        ContrastLevel::Standard,
    )
}

/// Builds a [`MaterialTheme`] with the requested [`AppearanceMode`], optional seed ARGB color,
/// host `system_dark` flag, machine-local [`UiDensity`], and accessibility [`ContrastLevel`].
pub fn build_material_theme_with_options(
    mode: AppearanceMode,
    seed_argb: Option<u32>,
    system_dark: bool,
    density: UiDensity,
    contrast: ContrastLevel,
) -> MaterialTheme {
    let appearance = mode.resolve_appearance(system_dark);
    let colors = match seed_argb {
        Some(argb) => ColorScheme::from_seed_with(
            Argb::from_u32(argb),
            appearance,
            contrast.value(),
            DynamicVariant::TonalSpot,
            SpecVersion::Spec2021,
        ),
        None => ColorScheme::baseline_with_contrast(appearance, contrast),
    };
    MaterialTheme::baseline(appearance)
        .colors(colors)
        .density(density.to_material_density())
        .motion(MotionScheme::Expressive)
}

/// Initializes `gpui-material` and `gpui-base` with the initial [`MaterialTheme`].
///
/// Must be called once at application startup before opening windows.
pub fn init_ui_kit(theme: MaterialTheme, cx: &mut App) {
    let cached = CachedThemeTokens::from_theme(&theme);
    gpui_material::init(theme, cx);
    cx.set_global(cached);
}

/// Replaces the active application-wide [`MaterialTheme`].
pub fn apply_theme(theme: MaterialTheme, cx: &mut App) {
    let cached = CachedThemeTokens::from_theme(&theme);
    gpui_material::set_material_theme(theme, cx);
    cx.set_global(cached);
}

/// Converts a single [`ColorRole`] from `theme` into a GPUI [`Hsla`] color.
pub fn role_color(theme: &MaterialTheme, role: ColorRole) -> Hsla {
    argb_to_hsla(theme.colors.color(role))
}

/// Returns `true` when `theme` is configured for a Dark appearance.
pub const fn is_dark_theme(theme: &MaterialTheme) -> bool {
    matches!(theme.colors.appearance(), Appearance::Dark)
}

/// Resolved Material 3 semantic colors extracted from the active [`MaterialTheme`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemeTokens {
    /// Whether the active theme uses a Dark color scheme.
    pub is_dark: bool,
    /// Primary background surface (`surface`).
    pub surface: Hsla,
    /// Dimmed surface backdrop (`surface_dim`).
    pub surface_dim: Hsla,
    /// Brightened surface plane (`surface_bright`).
    pub surface_bright: Hsla,
    /// Lowest-emphasis surface container (`surface_container_lowest`).
    pub surface_container_lowest: Hsla,
    /// Low-emphasis segmented row / list surface (`surface_container_low`).
    pub surface_container_low: Hsla,
    /// Default contained module surface (`surface_container`).
    pub surface_container: Hsla,
    /// High-emphasis surface container (`surface_container_high`).
    pub surface_container_high: Hsla,
    /// Highest-emphasis floating toolbar / emphasis surface (`surface_container_highest`).
    pub surface_container_highest: Hsla,
    /// Primary text and icon foreground (`on_surface`).
    pub on_surface: Hsla,
    /// Secondary text and icon foreground (`on_surface_variant`).
    pub on_surface_variant: Hsla,
    /// Inverse surface for snackbars and high-contrast floating feedback (`inverse_surface`).
    pub inverse_surface: Hsla,
    /// Foreground paired with `inverse_surface` (`inverse_on_surface`).
    pub inverse_on_surface: Hsla,
    /// Primary accent tuned for `inverse_surface` (`inverse_primary`).
    pub inverse_primary: Hsla,
    /// Primary brand accent (`primary`).
    pub primary: Hsla,
    /// Foreground paired with `primary` (`on_primary`).
    pub on_primary: Hsla,
    /// Tonal primary container (`primary_container`).
    pub primary_container: Hsla,
    /// Foreground paired with `primary_container` (`on_primary_container`).
    pub on_primary_container: Hsla,
    /// Secondary brand accent (`secondary`).
    pub secondary: Hsla,
    /// Foreground paired with `secondary` (`on_secondary`).
    pub on_secondary: Hsla,
    /// Tonal secondary container (`secondary_container`).
    pub secondary_container: Hsla,
    /// Foreground paired with `secondary_container` (`on_secondary_container`).
    pub on_secondary_container: Hsla,
    /// Tertiary brand accent (`tertiary`).
    pub tertiary: Hsla,
    /// Foreground paired with `tertiary` (`on_tertiary`).
    pub on_tertiary: Hsla,
    /// Tonal tertiary container (`tertiary_container`).
    pub tertiary_container: Hsla,
    /// Foreground paired with `tertiary_container` (`on_tertiary_container`).
    pub on_tertiary_container: Hsla,
    /// Prominent border outline (`outline`).
    pub outline: Hsla,
    /// Subtle divider and outline variant (`outline_variant`).
    pub outline_variant: Hsla,
    /// Modal scrim color (`scrim`).
    pub scrim: Hsla,
    /// Elevation shadow color (`shadow`).
    pub shadow: Hsla,
    /// Error accent (`error`).
    pub error: Hsla,
    /// Foreground paired with `error` (`on_error`).
    pub on_error: Hsla,
    /// Error container fill (`error_container`).
    pub error_container: Hsla,
    /// Foreground paired with `error_container` (`on_error_container`).
    pub on_error_container: Hsla,
    /// Success accent (`success`).
    pub success: Hsla,
    /// Foreground paired with `success` (`on_success`).
    pub on_success: Hsla,
    /// Success container fill (`success_container`).
    pub success_container: Hsla,
    /// Foreground paired with `success_container` (`on_success_container`).
    pub on_success_container: Hsla,
    /// Warning accent (`warning`).
    pub warning: Hsla,
    /// Foreground paired with `warning` (`on_warning`).
    pub on_warning: Hsla,
    /// Warning container fill (`warning_container`).
    pub warning_container: Hsla,
    /// Foreground paired with `warning_container` (`on_warning_container`).
    pub on_warning_container: Hsla,
    /// Informational accent (`info`).
    pub info: Hsla,
    /// Foreground paired with `info` (`on_info`).
    pub on_info: Hsla,
    /// Informational container fill (`info_container`).
    pub info_container: Hsla,
    /// Foreground paired with `info_container` (`on_info_container`).
    pub on_info_container: Hsla,
}

impl ThemeTokens {
    /// Extracts resolved [`Hsla`] semantic tokens from `theme`.
    pub fn from_theme(theme: &MaterialTheme) -> Self {
        Self {
            is_dark: is_dark_theme(theme),
            surface: role_color(theme, ColorRole::Surface),
            surface_dim: role_color(theme, ColorRole::SurfaceDim),
            surface_bright: role_color(theme, ColorRole::SurfaceBright),
            surface_container_lowest: role_color(theme, ColorRole::SurfaceContainerLowest),
            surface_container_low: role_color(theme, ColorRole::SurfaceContainerLow),
            surface_container: role_color(theme, ColorRole::SurfaceContainer),
            surface_container_high: role_color(theme, ColorRole::SurfaceContainerHigh),
            surface_container_highest: role_color(theme, ColorRole::SurfaceContainerHighest),
            on_surface: role_color(theme, ColorRole::OnSurface),
            on_surface_variant: role_color(theme, ColorRole::OnSurfaceVariant),
            inverse_surface: role_color(theme, ColorRole::InverseSurface),
            inverse_on_surface: role_color(theme, ColorRole::InverseOnSurface),
            inverse_primary: role_color(theme, ColorRole::InversePrimary),
            primary: role_color(theme, ColorRole::Primary),
            on_primary: role_color(theme, ColorRole::OnPrimary),
            primary_container: role_color(theme, ColorRole::PrimaryContainer),
            on_primary_container: role_color(theme, ColorRole::OnPrimaryContainer),
            secondary: role_color(theme, ColorRole::Secondary),
            on_secondary: role_color(theme, ColorRole::OnSecondary),
            secondary_container: role_color(theme, ColorRole::SecondaryContainer),
            on_secondary_container: role_color(theme, ColorRole::OnSecondaryContainer),
            tertiary: role_color(theme, ColorRole::Tertiary),
            on_tertiary: role_color(theme, ColorRole::OnTertiary),
            tertiary_container: role_color(theme, ColorRole::TertiaryContainer),
            on_tertiary_container: role_color(theme, ColorRole::OnTertiaryContainer),
            outline: role_color(theme, ColorRole::Outline),
            outline_variant: role_color(theme, ColorRole::OutlineVariant),
            scrim: role_color(theme, ColorRole::Scrim),
            shadow: role_color(theme, ColorRole::Shadow),
            error: role_color(theme, ColorRole::Error),
            on_error: role_color(theme, ColorRole::OnError),
            error_container: role_color(theme, ColorRole::ErrorContainer),
            on_error_container: role_color(theme, ColorRole::OnErrorContainer),
            success: role_color(theme, ColorRole::Success),
            on_success: role_color(theme, ColorRole::OnSuccess),
            success_container: role_color(theme, ColorRole::SuccessContainer),
            on_success_container: role_color(theme, ColorRole::OnSuccessContainer),
            warning: role_color(theme, ColorRole::Warning),
            on_warning: role_color(theme, ColorRole::OnWarning),
            warning_container: role_color(theme, ColorRole::WarningContainer),
            on_warning_container: role_color(theme, ColorRole::OnWarningContainer),
            info: role_color(theme, ColorRole::Info),
            on_info: role_color(theme, ColorRole::OnInfo),
            info_container: role_color(theme, ColorRole::InfoContainer),
            on_info_container: role_color(theme, ColorRole::OnInfoContainer),
        }
    }
}

struct CachedThemeTokens {
    is_dark: bool,
    primary: Argb,
    secondary: Argb,
    surface: Argb,
    on_surface: Argb,
    error: Argb,
    tokens: ThemeTokens,
}

impl Global for CachedThemeTokens {}

impl CachedThemeTokens {
    fn from_theme(theme: &MaterialTheme) -> Self {
        Self {
            is_dark: is_dark_theme(theme),
            primary: theme.colors.color(ColorRole::Primary),
            secondary: theme.colors.color(ColorRole::Secondary),
            surface: theme.colors.color(ColorRole::Surface),
            on_surface: theme.colors.color(ColorRole::OnSurface),
            error: theme.colors.color(ColorRole::Error),
            tokens: ThemeTokens::from_theme(theme),
        }
    }

    fn matches(&self, theme: &MaterialTheme) -> bool {
        self.is_dark == is_dark_theme(theme)
            && self.primary == theme.colors.color(ColorRole::Primary)
            && self.secondary == theme.colors.color(ColorRole::Secondary)
            && self.surface == theme.colors.color(ColorRole::Surface)
            && self.on_surface == theme.colors.color(ColorRole::OnSurface)
            && self.error == theme.colors.color(ColorRole::Error)
    }
}

/// Runs `f` with a reference to the active [`ThemeTokens`], avoiding per-row ARGB->HSLA
/// conversions and struct copies when the theme was installed via [`init_ui_kit`] / [`apply_theme`].
pub(crate) fn with_theme_tokens<R>(cx: &App, f: impl FnOnce(&ThemeTokens) -> R) -> R {
    let theme = gpui_material::material_theme(cx);
    if let Some(cached) = cx.try_global::<CachedThemeTokens>()
        && cached.matches(theme)
    {
        return f(&cached.tokens);
    }
    let tokens = ThemeTokens::from_theme(theme);
    f(&tokens)
}

/// Reads the current application [`MaterialTheme`] and extracts [`ThemeTokens`].
///
/// When the theme was initialized or updated through [`init_ui_kit`] or [`apply_theme`],
/// this returns the pre-resolved tokens in O(1) without recomputing ARGB-to-HSLA conversions.
pub fn theme_tokens(cx: &App) -> ThemeTokens {
    with_theme_tokens(cx, |tokens| *tokens)
}

struct BaselineStatusColors {
    success: Hsla,
    warning: Hsla,
    on_surface_variant: Hsla,
    error: Hsla,
}

impl BaselineStatusColors {
    fn from_appearance(appearance: Appearance) -> Self {
        let scheme = ColorScheme::baseline(appearance);
        Self {
            success: argb_to_hsla(scheme.color(ColorRole::Success)),
            warning: argb_to_hsla(scheme.color(ColorRole::Warning)),
            on_surface_variant: argb_to_hsla(scheme.color(ColorRole::OnSurfaceVariant)),
            error: argb_to_hsla(scheme.color(ColorRole::Error)),
        }
    }
}

fn baseline_status_colors(is_dark: bool) -> &'static BaselineStatusColors {
    static LIGHT: LazyLock<BaselineStatusColors> =
        LazyLock::new(|| BaselineStatusColors::from_appearance(Appearance::Light));
    static DARK: LazyLock<BaselineStatusColors> =
        LazyLock::new(|| BaselineStatusColors::from_appearance(Appearance::Dark));
    if is_dark { &DARK } else { &LIGHT }
}

/// High-level proxy kernel runtime state rendered by status indicators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KernelHealthState {
    /// Kernel process is running and healthy.
    Running,
    /// Kernel process is starting or reloading configuration.
    Starting,
    /// Kernel process is stopped.
    Stopped,
    /// Kernel process encountered an unrecoverable error or exited unexpectedly.
    Fault,
}

impl KernelHealthState {
    /// Returns a concise default label for this health state.
    pub const fn default_label(&self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Starting => "Starting",
            Self::Stopped => "Stopped",
            Self::Fault => "Fault",
        }
    }

    /// Returns the semantic indicator dot color for Light or Dark appearance.
    pub fn color(&self, is_dark: bool) -> Hsla {
        let colors = baseline_status_colors(is_dark);
        match self {
            Self::Running => colors.success,
            Self::Starting => colors.warning,
            Self::Stopped => colors.on_surface_variant,
            Self::Fault => colors.error,
        }
    }

    /// Resolves `(dot_color, pill_background, pill_foreground)` from the active [`ThemeTokens`].
    pub const fn pill_colors(&self, tokens: &ThemeTokens) -> (Hsla, Hsla, Hsla) {
        match self {
            Self::Running => (
                tokens.success,
                tokens.success_container,
                tokens.on_success_container,
            ),
            Self::Starting => (
                tokens.warning,
                tokens.warning_container,
                tokens.on_warning_container,
            ),
            Self::Stopped => (
                tokens.on_surface_variant,
                tokens.surface_container_high,
                tokens.on_surface_variant,
            ),
            Self::Fault => (
                tokens.error,
                tokens.error_container,
                tokens.on_error_container,
            ),
        }
    }
}

/// Latency band classification for proxy delay badges.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LatencyBand {
    /// Fast response (`<= 150 ms`).
    Good,
    /// Moderate response (`151..=400 ms`).
    Fair,
    /// High latency or degraded path (`> 400 ms`).
    Poor,
    /// Most recent latency probe timed out.
    Timeout,
    /// Most recent latency probe failed with a non-timeout error.
    Error,
    /// Untested or unavailable (`None`).
    Unavailable,
}

impl LatencyBand {
    /// Classifies an optional measured delay in milliseconds into a [`LatencyBand`].
    pub const fn from_delay_ms(delay_ms: Option<u16>) -> Self {
        match delay_ms {
            None => Self::Unavailable,
            Some(ms) if ms <= 150 => Self::Good,
            Some(ms) if ms <= 400 => Self::Fair,
            Some(_) => Self::Poor,
        }
    }

    /// Returns the semantic accent color for this latency band in Light or Dark mode.
    pub fn color(&self, is_dark: bool) -> Hsla {
        let colors = baseline_status_colors(is_dark);
        match self {
            Self::Good => colors.success,
            Self::Fair | Self::Timeout => colors.warning,
            Self::Poor | Self::Error => colors.error,
            Self::Unavailable => colors.on_surface_variant,
        }
    }

    /// Resolves `(badge_background, badge_foreground)` from the active [`ThemeTokens`].
    pub const fn badge_colors(&self, tokens: &ThemeTokens) -> (Hsla, Hsla) {
        match self {
            Self::Good => (tokens.success_container, tokens.on_success_container),
            Self::Fair | Self::Timeout => (tokens.warning_container, tokens.on_warning_container),
            Self::Poor | Self::Error => (tokens.error_container, tokens.on_error_container),
            Self::Unavailable => (tokens.surface_container_high, tokens.on_surface_variant),
        }
    }
}

/// Fallback font name guaranteed to exist in GPUI's text system.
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
pub fn mono_font_family(cx: &App) -> SharedString {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_mode_parses_and_formats_config_strings() {
        assert_eq!(AppearanceMode::default(), AppearanceMode::System);
        assert_eq!(
            AppearanceMode::from_config_str("light"),
            Some(AppearanceMode::Light)
        );
        assert_eq!(
            AppearanceMode::from_config_str(" DARK "),
            Some(AppearanceMode::Dark)
        );
        assert_eq!(
            AppearanceMode::from_config_str("System"),
            Some(AppearanceMode::System)
        );
        assert_eq!(AppearanceMode::from_config_str("sepia"), None);
        assert_eq!(AppearanceMode::Light.as_config_str(), "light");
        assert_eq!(AppearanceMode::Dark.as_config_str(), "dark");
        assert_eq!(AppearanceMode::System.as_config_str(), "system");
    }

    #[test]
    fn build_material_theme_resolves_appearance_expressive_motion_and_seed() {
        let light = build_material_theme(AppearanceMode::System, Some(DEFAULT_SEED_ARGB), false);
        assert!(!is_dark_theme(&light));
        assert_eq!(light.motion, MotionScheme::Expressive);

        let dark = build_material_theme(AppearanceMode::System, Some(DEFAULT_SEED_ARGB), true);
        assert!(is_dark_theme(&dark));
        assert_eq!(dark.motion, MotionScheme::Expressive);

        let baseline_dark = build_material_theme(AppearanceMode::Dark, None, false);
        assert!(is_dark_theme(&baseline_dark));
        assert_eq!(baseline_dark.motion, MotionScheme::Expressive);
        assert_ne!(
            dark.colors.color(ColorRole::Primary),
            baseline_dark.colors.color(ColorRole::Primary)
        );

        let tokens = ThemeTokens::from_theme(&light);
        assert_ne!(tokens.surface, tokens.surface_container_highest);
        assert_ne!(tokens.surface_dim, tokens.surface_bright);
        assert_ne!(tokens.surface, tokens.inverse_surface);
        assert_ne!(tokens.info, tokens.info_container);
    }

    #[test]
    fn latency_band_classifies_thresholds_and_colors() {
        assert_eq!(LatencyBand::from_delay_ms(None), LatencyBand::Unavailable);
        assert_eq!(LatencyBand::from_delay_ms(Some(0)), LatencyBand::Good);
        assert_eq!(LatencyBand::from_delay_ms(Some(150)), LatencyBand::Good);
        assert_eq!(LatencyBand::from_delay_ms(Some(151)), LatencyBand::Fair);
        assert_eq!(LatencyBand::from_delay_ms(Some(400)), LatencyBand::Fair);
        assert_eq!(LatencyBand::from_delay_ms(Some(401)), LatencyBand::Poor);

        assert_ne!(
            LatencyBand::Good.color(false),
            LatencyBand::Poor.color(false)
        );
        assert_ne!(
            LatencyBand::Good.color(false),
            LatencyBand::Good.color(true)
        );
    }

    #[test]
    fn kernel_health_state_exposes_distinct_colors() {
        assert_ne!(
            KernelHealthState::Running.color(false),
            KernelHealthState::Fault.color(false)
        );
        assert_ne!(
            KernelHealthState::Starting.color(true),
            KernelHealthState::Stopped.color(true)
        );
    }

    #[test]
    fn parses_and_formats_hex_seed_colors_and_presets() {
        assert_eq!(SEED_COLOR_PRESETS.len(), 7);
        assert_eq!(SEED_COLOR_PRESETS[0].argb, DEFAULT_SEED_ARGB);

        assert_eq!(parse_hex_seed_color("#006A6A"), Some(0xFF00_6A6A));
        assert_eq!(parse_hex_seed_color("1a6585"), Some(0xFF1A_6585));
        assert_eq!(parse_hex_seed_color(" #804F5B92 "), Some(0xFF4F_5B92));
        assert_eq!(parse_hex_seed_color("0xFF9C413D"), Some(0xFF9C_413D));
        assert_eq!(parse_hex_seed_color("0X2E6B4F"), Some(0xFF2E_6B4F));

        assert_eq!(parse_hex_seed_color(""), None);
        assert_eq!(parse_hex_seed_color("#FFF"), None);
        assert_eq!(parse_hex_seed_color("#ZZZZZZ"), None);
        assert_eq!(parse_hex_seed_color("1234567"), None);

        assert_eq!(format_hex_seed_color(0xFF00_6A6A), "#006A6A");
        assert_eq!(format_hex_seed_color(0x001A_6585), "#1A6585");
    }

    #[test]
    fn default_sage_seed_generates_serene_neutral_surfaces_and_harmonious_secondary() {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
        let light_tokens = ThemeTokens::from_theme(&light);

        // Light surface must be a calm warm neutral off-white (tiny RGB chroma, high lightness),
        // never a saturated cyan wash.
        let [_, sr, sg, sb] = light.colors.color(ColorRole::Surface).channels();
        let surface_chroma = sr.max(sg).max(sb) - sr.min(sg).min(sb);
        assert!(
            surface_chroma <= 16 && sr >= 240 && sg >= 240 && sb >= 235,
            "expected serene low-chroma off-white light surface, got #{sr:02X}{sg:02X}{sb:02X} (chroma={surface_chroma})"
        );

        // Dark surface must be deep calm charcoal-sage (`#11140F`-range), not bright or neon.
        let [_, dr, dg, db] = dark.colors.color(ColorRole::Surface).channels();
        assert!(
            dr <= 28 && dg <= 28 && db <= 28 && dg >= dr && dg >= db,
            "expected deep calm dark sage surface, got #{dr:02X}{dg:02X}{db:02X}"
        );

        // Secondary container must stay harmonious with primary sage green (not rotated into yellow/amber).
        let hue_diff = (light_tokens.secondary_container.h - light_tokens.primary.h).abs();
        let circular_hue_diff = hue_diff.min(1.0 - hue_diff);
        assert!(
            circular_hue_diff < 0.08,
            "expected secondary_container hue ({}) near primary sage hue ({})",
            light_tokens.secondary_container.h,
            light_tokens.primary.h
        );
        // Primary on_primary must stay crisp white in Light mode.
        assert_eq!(
            light.colors.color(ColorRole::OnPrimary),
            Argb::from_u32(0xFFFF_FFFF)
        );
    }
}
