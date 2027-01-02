//! Settings feature slice: Concept C ("Editorial Sanctuary") Material 3 Expressive canvas
//! with a centered connected pill category switcher and borderless segmented containment stacks
//! for Network, Kernel, General, and Maintenance.

mod client_import_sheet;
mod diagnostics_sheet;
mod dns_query_sheet;
mod network_check;
mod search;
#[cfg(windows)]
mod uwp;
pub(crate) use search::{Field, SettingsTarget};
mod dns_sheet;
mod edits;
mod general;
mod kernel;
mod maintenance;
mod network;
mod restore_review;
mod safety_snapshots_sheet;
mod validators;
mod webdav_sheet;

use gpui::{
    AnyElement, App, Context, ElementId, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window,
    div, prelude::FluentBuilder, px,
};
use gpui_material::theme::{ColorRole, CornerShape, LogicalEdges};
use gpui_material::{
    Banner, BannerColors, Button, ChoiceOption, ChoiceTile, CollapsibleColors, ControlSize,
    IconButton, ListItem, ListItemColors, ListItemStateColors, ListSection, NumberInput,
    NumberInputState, NumberInputStepper, Scrollbar, SemanticTone, SwitchTile, Text, TextAreaState,
    TextField, TextFieldColorOverrides, TextFieldColors, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::DomainKind;
use verve_core::config::StoreNoticeKind;
use verve_ui_kit::{
    DockDivider, EditorialHeader, FloatingActionDock, ModeButtonGroup, ModeOption, PageCanvas,
    SegmentedGroup, SharedAxisTransition, ThemeTokens, TonalPill, TonalPillTone, apply_theme,
    theme_tokens,
};

pub use client_import_sheet::{ClientImportSheet, note_text as client_import_note_text};
pub use diagnostics_sheet::{DiagnosticPreviewSheet, DiagnosticSection};
pub use dns_query_sheet::{DNS_RECORD_TYPES, DnsQuerySheet};
pub use dns_sheet::{ActiveRuntimePreviewSheet, DnsYamlEditorSheet};
pub use general::format_recorded_hotkey;
pub use maintenance::{LocalBackupSheet, WebDavConfigSheet};
pub use safety_snapshots_sheet::LocalSafetySnapshotsSheet;
pub use validators::{
    AppDirKind, MIN_TUN_MTU, NARROW_VIEWPORT_BREAKPOINT_PX, SettingsCategory, SettingsFormSnapshot,
    WebDavTestState, format_hosts_entries, format_list_entries, generate_controller_secret,
    normalize_optional_text, normalize_tun_stack, open_path_or_url_in_os, parse_hosts_entries,
    parse_list_entries, parse_optional_interval_mins, should_sync_field, validate_delay_timeout_ms,
    validate_http_url, validate_mixed_port, validate_tun_mtu,
};
pub use webdav_sheet::WebDavHistorySheet;

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::{symbol_icon, symbol_icon_state};
use crate::shell::{ShellHandle, build_theme_from_settings_with_contrast};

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

/// Renders an Editorial Sanctuary section backed by a native segmented [`ListSection`] with
/// vertical roving keyboard focus and borderless `surface_container_low` tiles.
pub(super) fn editorial_list_section(
    title: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    section: ListSection,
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
        .child(section)
}

/// Borderless Editorial Sanctuary [`ListItemColors`] (`surface_container_low` resting surface,
/// crisp `on_surface` typography, zero `1px` box outlines).
pub(super) fn editorial_list_item_colors(tokens: &ThemeTokens) -> ListItemColors {
    ListItemColors {
        normal: ListItemStateColors {
            container: Some(tokens.surface_container_low),
            content: Some(tokens.on_surface),
            ..Default::default()
        },
        disabled: ListItemStateColors {
            container: Some(tokens.surface_container_low),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Borderless Editorial Sanctuary [`CollapsibleColors`] matching `surface_container_low`
/// with transparent border & divider slots.
pub(super) fn editorial_collapsible_colors(tokens: &ThemeTokens) -> CollapsibleColors {
    CollapsibleColors {
        container: Some(tokens.surface_container_low),
        title: Some(tokens.on_surface),
        icon: Some(tokens.on_surface_variant),
        border: Some(gpui::transparent_black()),
        divider: Some(gpui::transparent_black()),
        ..Default::default()
    }
}

/// Builds a full-row clickable native [`SwitchTile`] for a segmented [`ListSection`]
/// (zero explanatory subtitle prose, borderless tonal fill, single roving focus stop).
pub(super) fn setting_switch_tile(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    tokens: &ThemeTokens,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> SwitchTile {
    SwitchTile::new(id, label, checked)
        .disabled(disabled)
        .colors(editorial_list_item_colors(tokens))
        .on_change(on_change)
}

/// Builds a full-row clickable native [`ChoiceTile`] for a segmented [`ListSection`]
/// (zero explanatory subtitle prose, borderless tonal fill, anchored Material menu).
pub(super) fn setting_choice_tile(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    options: impl IntoIterator<Item = ChoiceOption>,
    selected: impl Into<SharedString>,
    tokens: &ThemeTokens,
    on_select: impl Fn(SharedString, &mut Window, &mut App) + 'static,
) -> ChoiceTile {
    ChoiceTile::new(id, label, options, selected)
        .colors(editorial_list_item_colors(tokens))
        .on_select(on_select)
}

/// Builds a static borderless [`ListItem`] inside a segmented [`ListSection`] pairing an
/// emphasized title on the left with a right-aligned control, wrapping gracefully.
pub(super) fn setting_control_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    control: impl IntoElement,
    tokens: &ThemeTokens,
) -> ListItem {
    let label: SharedString = label.into();
    ListItem::new(id, label.clone())
        .colors(editorial_list_item_colors(tokens))
        .content_padding(LogicalEdges::symmetric(20.0, 12.0))
        .content(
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

/// Builds a static borderless [`ListItem`] inside a segmented [`ListSection`] pairing an
/// emphasized title + optional status badge on the left with trailing actions on the right.
pub(super) fn setting_action_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    badge: Option<AnyElement>,
    actions: impl IntoElement,
    tokens: &ThemeTokens,
) -> ListItem {
    let label: SharedString = label.into();
    let mut left = div()
        .min_w_0()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(10.0))
        .child(
            Text::title_small(label.clone())
                .emphasized(true)
                .color(ColorRole::OnSurface),
        );
    if let Some(badge) = badge {
        left = left.child(badge);
    }

    ListItem::new(id, label)
        .colors(editorial_list_item_colors(tokens))
        .content_padding(LogicalEdges::symmetric(20.0, 12.0))
        .content(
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

/// Builds a static borderless [`ListItem`] wrapping arbitrary form/input/banner content so it
/// participates seamlessly in a segmented [`ListSection`] stack.
pub(super) fn setting_content_item(
    id: impl Into<ElementId>,
    aria_label: impl Into<SharedString>,
    body: impl IntoElement,
    tokens: &ThemeTokens,
) -> ListItem {
    ListItem::new(id, aria_label)
        .colors(editorial_list_item_colors(tokens))
        .content_padding(LogicalEdges::symmetric(20.0, 14.0))
        .content(body)
}

/// Shared borderless [`NumberInput::filled`] with trailing steppers and tonal
/// `surface_container_high`/`highest` fill matching [`editorial_text_field`].
pub(super) fn editorial_number_input(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    state: &Entity<NumberInputState>,
    tokens: &ThemeTokens,
) -> NumberInput {
    NumberInput::filled(id, label, state)
        .stepper(NumberInputStepper::Trailing)
        .colors(editorial_text_field_colors(tokens))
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
    destination: Option<search::Destination>,
    network: network::NetworkSectionState,
    kernel: kernel::KernelSectionState,
    general: general::GeneralSectionState,
    maintenance: maintenance::MaintenanceSectionState,
    dismissed_service_exit_reason: Option<String>,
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
        let store_sub = cx.subscribe(&store, |this, store, ev: &DomainChanged, cx| {
            if matches!(ev.0, DomainKind::Runtime) {
                let current_reason = store
                    .read(cx)
                    .runtime()
                    .service_last_exit_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if this.dismissed_service_exit_reason.as_deref() != current_reason {
                    this.dismissed_service_exit_reason = None;
                }
            }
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
            destination: None,
            network: network::NetworkSectionState::default(),
            kernel: kernel::KernelSectionState::new(&initial_ext_ctrl),
            general: general::GeneralSectionState::default(),
            maintenance: maintenance::MaintenanceSectionState::default(),
            dismissed_service_exit_reason: None,
            _store_sub: store_sub,
        }
    }

    /// Returns the non-benign `service_last_exit_reason` that should be surfaced to the user,
    /// hiding intentional user stops (`KernelExitKind::ClientStopped`) and reasons dismissed by
    /// the user in the current session.
    pub(super) fn visible_service_last_exit_reason(
        &self,
        runtime: &verve_core::RuntimeSlice,
    ) -> Option<String> {
        let reason = match runtime.service_last_exit.as_ref() {
            Some(verve_core::KernelExitKind::ClientStopped) => return None,
            Some(verve_core::KernelExitKind::Crashed { reason }) => reason.trim(),
            None => {
                let raw = runtime
                    .service_last_exit_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?;
                if raw.eq_ignore_ascii_case(verve_core::protocol::CLIENT_STOP_EXIT_REASON) {
                    return None;
                }
                raw
            }
        };
        if reason.is_empty() || self.dismissed_service_exit_reason.as_deref() == Some(reason) {
            return None;
        }
        Some(reason.to_owned())
    }

    /// Dismisses the currently displayed `service_last_exit_reason` warning banner until a new
    /// exit reason arrives.
    pub fn dismiss_service_last_exit_reason(&mut self, cx: &mut Context<Self>) {
        self.dismissed_service_exit_reason = self
            .store
            .read(cx)
            .runtime()
            .service_last_exit_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        cx.notify();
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
        self.destination = None;
        self.scroll.set_offset(gpui::Point::default());
        cx.notify();
    }

    pub(super) fn clear_all_dirty(&mut self) {
        self.network.clear_dirty();
        self.kernel.clear_dirty();
        self.general.clear_dirty();
        self.maintenance.clear_dirty();
    }

    const fn draft_status(&self, category: SettingsCategory) -> edits::DraftStatus {
        match category {
            SettingsCategory::Network => self.network.draft_status(),
            SettingsCategory::Kernel => self.kernel.draft_status(),
            SettingsCategory::General => self.general.draft_status(),
            SettingsCategory::Maintenance => self.maintenance.draft_status(),
        }
    }

    /// Includes drafts outside the visible category when the shell unmounts this page.
    pub(crate) fn unsaved_categories(&self) -> Option<String> {
        let labels = SettingsCategory::ALL
            .into_iter()
            .filter(|&category| self.draft_status(category).dirty)
            .map(SettingsCategory::localized_label)
            .collect::<Vec<_>>();
        (!labels.is_empty()).then(|| labels.join(" · "))
    }

    /// Returns `true` when the currently active Settings category has unsaved form changes.
    #[must_use]
    pub const fn has_active_dirty_changes(&self) -> bool {
        self.draft_status(self.active_category).dirty
    }

    /// Returns `true` while a dirty-bar save operation is in flight for the active category.
    #[must_use]
    pub const fn is_active_category_saving(&self) -> bool {
        self.draft_status(self.active_category).saving
    }

    /// Discards unsaved form drafts in the currently active category and re-syncs inputs from store.
    pub fn discard_active_dirty_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_category {
            SettingsCategory::Network => self.discard_network_drafts(window, cx),
            SettingsCategory::Kernel => self.discard_kernel_drafts(window, cx),
            SettingsCategory::General => self.discard_general_drafts(window, cx),
            SettingsCategory::Maintenance => self.discard_webdav_drafts(window, cx),
        }
    }

    /// Saves and applies all dirty forms in the currently active category.
    pub fn save_active_dirty_changes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match self.active_category {
            SettingsCategory::Network => self.save_dirty_network_forms(window, cx),
            SettingsCategory::Kernel => self.save_dirty_kernel_forms(window, cx),
            SettingsCategory::General => self.save_dirty_general_forms(window, cx),
            SettingsCategory::Maintenance => {
                if self.is_webdav_dirty() {
                    self.save_webdav_form(window, cx)
                } else {
                    true
                }
            }
        }
    }

    fn render_dirty_save_dock(&self, cx: &mut Context<Self>) -> FloatingActionDock {
        let tokens = theme_tokens(cx);
        let saving = self.is_active_category_saving();

        let discard_view = cx.weak_entity();
        let discard_btn = Button::text(
            "settings-dirty-discard",
            rust_i18n::t!("settings.dirty_bar.discard").into_owned(),
        )
        .size(ControlSize::Small)
        .disabled(saving)
        .on_activate(move |window, cx| {
            let _ = discard_view.update(cx, |this, cx| {
                this.discard_active_dirty_changes(window, cx);
            });
        });

        let save_view = cx.weak_entity();
        let save_btn = Button::filled(
            "settings-dirty-save",
            rust_i18n::t!("settings.dirty_bar.save_apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(saving)
        .disabled(
            self.active_category == SettingsCategory::General
                && !self.duplicate_hotkeys().is_empty(),
        )
        .on_activate(move |window, cx| {
            let _ = save_view.update(cx, |this, cx| {
                this.save_active_dirty_changes(window, cx);
            });
        });

        FloatingActionDock::new(
            "settings-dirty-dock",
            rust_i18n::t!("settings.dirty_bar.unsaved_changes").into_owned(),
        )
        .child(
            div()
                .px(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(div().size(px(8.0)).rounded_full().bg(tokens.primary))
                .child(
                    Text::label_large(
                        rust_i18n::t!("settings.dirty_bar.unsaved_changes").into_owned(),
                    )
                    .emphasized(true)
                    .color(ColorRole::OnSurface),
                ),
        )
        .child(DockDivider::new())
        .child(discard_btn)
        .child(save_btn)
    }

    pub(super) fn sync_appearance_from_store(&self, window: &Window, cx: &mut App) {
        let settings = self.store.read(cx).settings().clone();
        crate::i18n::apply_locale(&settings.syncable.locale);
        crate::i18n::sync_editor_labels(cx);
        crate::i18n::sync_material_strings(cx);
        let contrast = gpui_material::current_contrast(cx);
        apply_theme(
            build_theme_from_settings_with_contrast(&settings, window.appearance(), contrast),
            cx,
        );
        cx.refresh_windows();
    }

    fn render_category_switcher(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let weak = cx.weak_entity();
        let active = self.active_category;
        let active_id = active.id_str();
        let nav_label = rust_i18n::t!("settings.category_nav_label").into_owned();

        let english = crate::i18n::current_locale() == crate::i18n::AppLocale::EnUs;
        let short =
            english && verve_ui_kit::PageLayout::current(window, cx).content_width() < px(840.0);
        let show_icons = !english || short;
        let switcher = ModeButtonGroup::new(
            "settings-category-tabs",
            nav_label,
            SettingsCategory::ALL.iter().map(|cat| {
                let sym = cat.symbol();
                let filled = *cat == active;
                let option = ModeOption::new(
                    cat.id_str(),
                    if short {
                        cat.short_label()
                    } else {
                        cat.localized_label()
                    },
                );
                if show_icons {
                    option.icon(move || symbol_icon_state(sym, filled).size(px(16.0)))
                } else {
                    option
                }
            }),
        )
        .size(if !show_icons {
            ControlSize::ExtraSmall
        } else {
            ControlSize::Small
        })
        .selected(active_id)
        .on_change(move |selected, _, cx| {
            if let Some(category) = SettingsCategory::from_id_str(selected.as_ref()) {
                let _ = weak.update(cx, |this, cx| {
                    this.select_category(category, cx);
                });
            }
        });

        div()
            .id("settings-category-header")
            .w_full()
            .flex()
            .flex_row()
            .justify_center()
            .items_center()
            .flex_wrap()
            .gap(px(8.))
            .child(switcher)
            .child(
                IconButton::new(
                    "settings-search",
                    rust_i18n::t!("command_palette.accessible_label").into_owned(),
                    symbol_icon(Symbol::SEARCH),
                )
                .on_activate(|window, cx| {
                    window.dispatch_action(Box::new(crate::shell::OpenCommandPalette), cx)
                }),
            )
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
        let switcher = self.render_category_switcher(window, cx);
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

        self.finish_navigation(window, cx);
        let has_dirty = self.has_active_dirty_changes();
        let dirty_dock = has_dirty.then(|| self.render_dirty_save_dock(cx));

        let mut canvas = PageCanvas::new()
            .gap(px(16.0))
            .bottom_clearance(if has_dirty { px(108.0) } else { px(48.0) });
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
            .relative()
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
            .child(Scrollbar::vertical("settings-scrollbar", &self.scroll))
            .when_some(dirty_dock, |el, dock| el.child(dock))
    }
}
