//! Settings feature slice: Concept C ("Editorial Sanctuary") Material 3 Expressive canvas
//! with a centered connected pill category switcher and borderless segmented containment stacks
//! for Network, Kernel, General, and Maintenance.

mod cvr_import_sheet;
mod diagnostics_sheet;
mod dns_query_sheet;
mod dns_sheet;
mod general;
mod kernel;
mod maintenance;
mod network;
mod validators;
mod webdav_sheet;

use gpui::{
    AnyElement, App, Context, ElementId, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Window, WindowAppearance, div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt;
use gpui_material::theme::{ColorRole, CornerShape};
use gpui_material::{
    Banner, BannerColors, ControlSize, SemanticTone, Switch, Text, TextAreaState, TextField,
    TextFieldColorOverrides, TextFieldColors, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::DomainKind;
use verve_core::config::StoreNoticeKind;
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, EditorialHeader, ModeButtonGroup, ModeOption, PageCanvas,
    SegmentedGroup, SegmentedRow, SharedAxisTransition, ThemeTokens, TonalPill, TonalPillTone,
    apply_theme, build_material_theme, theme_tokens,
};

pub use cvr_import_sheet::{CvrImportSheet, note_text as cvr_import_note_text};
pub use diagnostics_sheet::{DiagnosticPreviewSheet, DiagnosticSection};
pub use dns_query_sheet::{DNS_RECORD_TYPES, DnsQuerySheet};
pub use dns_sheet::{ActiveRuntimePreviewSheet, DnsYamlEditorSheet};
pub use general::format_recorded_hotkey;
pub use maintenance::{LocalBackupSheet, WebDavConfigSheet};
pub use validators::{
    AppDirKind, MIN_TUN_MTU, NARROW_VIEWPORT_BREAKPOINT_PX, SettingsCategory, SettingsFormSnapshot,
    WebDavTestState, format_hosts_entries, format_list_entries, generate_controller_secret,
    normalize_optional_text, normalize_tun_stack, open_path_or_url_in_os, parse_hosts_entries,
    parse_list_entries, parse_optional_interval_mins, should_sync_field, validate_delay_timeout_ms,
    validate_http_url, validate_mixed_port, validate_tun_mtu,
};
pub use webdav_sheet::WebDavHistorySheet;

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::ShellHandle;
use crate::shell::nav::{symbol_icon, symbol_icon_state};

/// Derives a locale-scoped [`ElementId`] for shrink-wrapped [`ModeButtonGroup`] controls.
///
/// // UPSTREAM(gpui-material): `gpui_material::ButtonGroup` (`gpui-material-extras 0.4.3`) caches
/// // its last measured `bounds.size.width` inside `GroupState` keyed on `self.id`. When nested in
/// // a shrink-wrapped (`flex_none`) pill track like `ModeButtonGroup`, switching from shorter
/// // `zh-CN` labels to longer `en-US` labels compares the new preferred widths against the stale
/// // narrower width and traps trailing segments inside the overflow menu permanently. Scoping the
/// // `ModeButtonGroup` ID by active locale resets `GroupState` cleanly on runtime locale switches.
pub(super) fn locale_group_id(base: &'static str) -> ElementId {
    ElementId::from((
        ElementId::from(base),
        SharedString::from(rust_i18n::locale().to_string()),
    ))
}

/// Renders an Editorial Sanctuary section: emphasized [`EditorialHeader`] (`TitleMedium`) above a
/// borderless [`SegmentedGroup`] (`24px` outer / `4px` inner radii on `surface_container_low`).
pub(super) fn settings_section(
    title: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    group: SegmentedGroup,
) -> impl IntoElement {
    let mut header = EditorialHeader::new(title).section();
    if let Some(trailing) = trailing {
        header = header.trailing(trailing);
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(div().px(px(4.0)).child(header))
        .child(group)
}

/// Builds a borderless [`SegmentedRow`] pairing a crisp emphasized label with a Material 3
/// [`Switch`] (including a checkmark thumb icon when checked).
pub(super) fn setting_switch_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> SegmentedRow {
    let label: SharedString = label.into();
    let sw = Switch::new(id, label.clone(), checked)
        .show_label(false)
        .disabled(disabled)
        .checked_icon(symbol_icon(Symbol::CHECK).size(px(14.0)))
        .on_change(on_change);

    let text_el = if disabled {
        Text::title_small(label)
            .emphasized(true)
            .color(ColorRole::OnSurfaceVariant)
    } else {
        Text::title_small(label)
            .emphasized(true)
            .color(ColorRole::OnSurface)
    };

    SegmentedRow::new().child(
        div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(14.0))
            .child(div().flex_1().min_w_0().child(text_el))
            .child(div().flex_none().child(sw)),
    )
}

/// Builds a borderless [`SegmentedRow`] pairing an emphasized setting title on the left with a
/// right-aligned control (choice pills, numeric input, or action group), wrapping gracefully.
pub(super) fn setting_choice_row(
    label: impl Into<SharedString>,
    control: impl IntoElement,
) -> SegmentedRow {
    SegmentedRow::new().child(
        div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                Text::title_small(label)
                    .emphasized(true)
                    .color(ColorRole::OnSurface),
            )
            .child(div().flex_none().child(control)),
    )
}

/// Builds a borderless [`SegmentedRow`] pairing an emphasized title + optional status [`TonalPill`]
/// on the left with right-aligned action controls.
pub(super) fn setting_action_row(
    label: impl Into<SharedString>,
    badge: Option<AnyElement>,
    actions: impl IntoElement,
) -> SegmentedRow {
    let mut left = div()
        .min_w_0()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(10.0))
        .child(
            Text::title_small(label)
                .emphasized(true)
                .color(ColorRole::OnSurface),
        );
    if let Some(badge) = badge {
        left = left.child(badge);
    }

    SegmentedRow::new().child(
        div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(left)
            .child(div().flex_none().child(actions)),
    )
}

/// Shared borderless tonal [`TextFieldColors`] for Concept C Settings inputs
/// (`surface_container_high` resting, `surface_container_highest` focused, zero underline).
pub(super) fn editorial_text_field_colors(tokens: &ThemeTokens) -> TextFieldColors {
    TextFieldColors {
        unfocused: TextFieldColorOverrides {
            container: Some(tokens.surface_container_high),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        focused: TextFieldColorOverrides {
            container: Some(tokens.surface_container_highest),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        invalid: TextFieldColorOverrides {
            container: Some(tokens.error_container),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        disabled: TextFieldColorOverrides {
            container: Some(tokens.surface_container),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        hovered_indicator: Some(gpui::transparent_black()),
    }
}

/// Shared borderless rounded [`TextField::filled`] (`14px` corners, `0px` indicator, `40px`
/// minimum height, tonal `surface_container_high`/`highest`) for all Settings single-line inputs.
pub(super) fn editorial_text_field(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    state: &Entity<TextFieldState>,
    tokens: &ThemeTokens,
) -> TextField {
    TextField::filled(id, label, state)
        .shape(CornerShape::uniform(14.0))
        .indicator_width(px(0.0), px(0.0))
        .min_height(px(40.0))
        .colors(editorial_text_field_colors(tokens))
}

/// Shared borderless rounded multiline [`TextField::multiline`] matching [`editorial_text_field`].
pub(super) fn editorial_multiline_field(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    state: &Entity<TextAreaState>,
    tokens: &ThemeTokens,
) -> TextField {
    TextField::multiline(id, label, state)
        .shape(CornerShape::uniform(14.0))
        .indicator_width(px(0.0), px(0.0))
        .colors(editorial_text_field_colors(tokens))
}

/// Shared borderless rounded password [`TextField::secure`] matching [`editorial_text_field`].
pub(super) fn editorial_secure_field(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    state: &Entity<TextFieldState>,
    tokens: &ThemeTokens,
) -> TextField {
    TextField::secure(id, label, state)
        .shape(CornerShape::uniform(14.0))
        .indicator_width(px(0.0), px(0.0))
        .min_height(px(40.0))
        .colors(editorial_text_field_colors(tokens))
}

/// Crisp inline validation error pill rendered ONLY when an input fails validation.
pub(super) fn validation_error_pill(message: impl Into<SharedString>) -> TonalPill {
    TonalPill::new(message)
        .tone(TonalPillTone::Error)
        .leading_icon(symbol_icon(Symbol::ERROR).size(px(14.0)))
}

/// Borderless M3 tonal [`Banner`] with expressive `20px` rounded corners and zero `1px` outline.
pub(super) fn tonal_banner(
    id: impl Into<ElementId>,
    message: impl Into<SharedString>,
    tone: SemanticTone,
) -> Banner {
    Banner::new(id, message)
        .tone(tone)
        .shape(CornerShape::Radii([20.0; 4]))
        .colors(BannerColors {
            border: Some(gpui::transparent_black()),
            ..Default::default()
        })
}

/// Vertical feature view projecting [`verve_core::SettingsSlice`] and [`verve_core::RuntimeSlice`]
/// across all four settings categories (`Network`, `Kernel`, `General`, `Maintenance`).
pub struct SettingsView {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    active_category: SettingsCategory,
    category_transition_dir: i8,
    category_transition_gen: u64,
    scroll: ScrollHandle,
    network: network::NetworkSectionState,
    kernel: kernel::KernelSectionState,
    general: general::GeneralSectionState,
    maintenance: maintenance::MaintenanceSectionState,
    _store_sub: Subscription,
}

impl SettingsView {
    /// Creates a new [`SettingsView`] subscribed to `Settings` and `Runtime` slice updates.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_category(store, commands, shell, SettingsCategory::Network, cx)
    }

    /// Creates a new [`SettingsView`] opening directly on `initial_category`.
    pub fn with_category(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        initial_category: SettingsCategory,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(ev.0, DomainKind::Settings | DomainKind::Runtime) {
                cx.notify();
            }
        });
        let initial_ext_ctrl = store
            .read(cx)
            .settings()
            .syncable
            .external_controller
            .clone();

        Self {
            store,
            commands,
            shell,
            active_category: initial_category,
            category_transition_dir: 0,
            category_transition_gen: 0,
            scroll: ScrollHandle::new(),
            network: network::NetworkSectionState::default(),
            kernel: kernel::KernelSectionState::new(&initial_ext_ctrl),
            general: general::GeneralSectionState::default(),
            maintenance: maintenance::MaintenanceSectionState::default(),
            _store_sub: store_sub,
        }
    }

    /// Returns the currently selected [`SettingsCategory`].
    pub const fn active_category(&self) -> SettingsCategory {
        self.active_category
    }

    /// Switches the active settings category and resets scroll offset.
    pub fn select_category(&mut self, category: SettingsCategory, cx: &mut Context<Self>) {
        if self.active_category == category {
            return;
        }
        self.category_transition_dir =
            (category.category_index() - self.active_category.category_index()).signum();
        self.category_transition_gen = self.category_transition_gen.wrapping_add(1);
        self.active_category = category;
        self.scroll.set_offset(gpui::Point::default());
        cx.notify();
    }

    pub(super) fn clear_all_dirty(&mut self) {
        self.network.clear_dirty();
        self.kernel.clear_dirty();
        self.general.clear_dirty();
        self.maintenance.clear_dirty();
    }

    pub(super) fn sync_appearance_from_store(&self, cx: &mut App) {
        let syncable = self.store.read(cx).settings().syncable.clone();
        crate::i18n::apply_locale(&syncable.locale);
        crate::i18n::sync_editor_labels(cx);
        let mode =
            AppearanceMode::from_config_str(&syncable.theme_mode).unwrap_or(AppearanceMode::System);
        let system_dark = matches!(
            cx.window_appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        apply_theme(
            build_material_theme(
                mode,
                syncable.theme_seed_color.or(Some(DEFAULT_SEED_ARGB)),
                system_dark,
            ),
            cx,
        );
        cx.refresh_windows();
    }

    fn render_category_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let weak = cx.weak_entity();
        let active = self.active_category;
        let active_id = active.id_str();
        let nav_label = rust_i18n::t!("settings.category_nav_label").into_owned();

        // UPSTREAM(gpui-material): `ButtonGroup` does not call `.test_support()` on its root
        // `Role::Group` container and caches shrink-wrapped width across runtime locale changes;
        // wrap the locale-keyed `ModeButtonGroup` in an observable `Role::Group` vessel.
        let switcher = ModeButtonGroup::new(
            locale_group_id("settings-category-tabs-inner"),
            nav_label.clone(),
            SettingsCategory::ALL.iter().map(|cat| {
                let sym = cat.symbol();
                let filled = *cat == active;
                ModeOption::new(cat.id_str(), cat.localized_label())
                    .icon(move || symbol_icon_state(sym, filled).size(px(16.0)))
            }),
        )
        .size(ControlSize::Small)
        .selected(active_id)
        .on_change(move |selected, _, cx| {
            if let Some(category) = SettingsCategory::from_id_str(selected.as_ref()) {
                let _ = weak.update(cx, |this, cx| {
                    this.select_category(category, cx);
                });
            }
        });

        let group_vessel = div()
            .id("settings-category-tabs")
            .role(Role::Group)
            .aria_label(nav_label)
            .flex_none()
            .child(switcher);

        #[cfg(any(test, feature = "test-support"))]
        let group_vessel = group_vessel.test_support();

        div()
            .id("settings-category-header")
            .w_full()
            .flex()
            .flex_row()
            .justify_center()
            .pt(px(4.0))
            .child(group_vessel)
    }

    /// Warning banners for `settings.toml` / `local.toml` files recovered from a backup or opened
    /// read-only at startup ([`verve_core::SettingsSlice::store_notices`]), rendered cleanly in M3
    /// `warning_container` above the category switcher whenever present.
    fn render_store_notices(&self, cx: &mut Context<Self>) -> Vec<Banner> {
        let tokens = theme_tokens(cx);
        let settings = self.store.read(cx).settings().clone();
        settings
            .store_notices
            .iter()
            .enumerate()
            .map(|(idx, notice)| {
                let file = notice.file.clone();
                let warning_colors = BannerColors {
                    container: Some(tokens.warning_container),
                    title: Some(tokens.on_warning_container),
                    message: Some(tokens.on_warning_container),
                    icon: Some(tokens.warning),
                    border: Some(gpui::transparent_black()),
                    dismiss: Some(tokens.on_warning_container),
                };
                match &notice.kind {
                    StoreNoticeKind::Recovered {
                        error,
                        backup,
                        moved_to,
                    } => {
                        let moved = moved_to.as_ref().map_or_else(
                            || rust_i18n::t!("settings.store_notice.moved_unknown").into_owned(),
                            |path| path.display().to_string(),
                        );
                        let body = match backup {
                            Some(backup) => rust_i18n::t!(
                                "settings.store_notice.recovered_backup",
                                backup = backup.display().to_string(),
                                moved = moved
                            ),
                            None => rust_i18n::t!(
                                "settings.store_notice.recovered_default",
                                moved = moved
                            ),
                        };
                        Banner::new(("settings-store-notice", idx), format!("{body}\n{error}"))
                            .title(
                                rust_i18n::t!("settings.store_notice.recovered_title", file = file)
                                    .into_owned(),
                            )
                            .tone(SemanticTone::Warning)
                            .icon(symbol_icon(Symbol::WARNING))
                            .shape(CornerShape::Radii([20.0; 4]))
                            .colors(warning_colors)
                    }
                    StoreNoticeKind::NewerSchema { found, supported } => Banner::new(
                        ("settings-store-notice", idx),
                        rust_i18n::t!(
                            "settings.store_notice.newer_body",
                            found = found,
                            supported = supported
                        )
                        .into_owned(),
                    )
                    .title(
                        rust_i18n::t!("settings.store_notice.newer_title", file = file)
                            .into_owned(),
                    )
                    .tone(SemanticTone::Warning)
                    .icon(symbol_icon(Symbol::WARNING))
                    .shape(CornerShape::Radii([20.0; 4]))
                    .colors(warning_colors),
                }
            })
            .collect()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let notices = self.render_store_notices(cx);
        let switcher = self.render_category_switcher(cx);
        let form_body = match self.active_category {
            SettingsCategory::Network => {
                self.render_network_category(window, cx).into_any_element()
            }
            SettingsCategory::Kernel => self.render_kernel_category(window, cx).into_any_element(),
            SettingsCategory::General => {
                self.render_general_category(window, cx).into_any_element()
            }
            SettingsCategory::Maintenance => self
                .render_maintenance_category(window, cx)
                .into_any_element(),
        };

        let mut canvas = PageCanvas::new().bottom_clearance(px(48.0));
        if !notices.is_empty() {
            canvas = canvas.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .children(notices),
            );
        }
        canvas = canvas.child(switcher).child(
            SharedAxisTransition::new(
                ("settings-category-transition", self.category_transition_gen),
                self.category_transition_dir,
            )
            .distance(px(24.0))
            .animate_on_mount(self.category_transition_gen > 0)
            .child(form_body),
        );

        div()
            .id("settings-page")
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("settings-content-pane")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(canvas),
            )
    }
}
