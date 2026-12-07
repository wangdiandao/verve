//! Settings feature slice: sleek top horizontal 4-category tab bar and modular per-category
//! sections for Network & Takeover, Kernel & Overrides, General & Appearance, and Data & Maintenance.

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
    App, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Window, WindowAppearance, div,
    px,
};
use gpui_material::{Banner, SemanticTone};
use verve_core::DomainKind;
use verve_core::config::StoreNoticeKind;
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, SegmentedControl, SegmentedItem, apply_theme,
    build_material_theme, theme_tokens,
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

/// Vertical feature view projecting [`verve_core::SettingsSlice`] and [`verve_core::RuntimeSlice`]
/// across all four settings categories (`Network`, `Kernel`, `General`, `Maintenance`).
pub struct SettingsView {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    active_category: SettingsCategory,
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

    fn render_category_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let weak = cx.weak_entity();
        let active_id = self.active_category.id_str();

        let tabs = SegmentedControl::new(
            "settings-category-tabs",
            rust_i18n::t!("settings.category_nav_label").into_owned(),
            SettingsCategory::ALL
                .iter()
                .map(|cat| SegmentedItem::new(cat.id_str(), cat.localized_label())),
        )
        .selected(active_id)
        .on_select(move |selected, _, cx| {
            if let Some(category) = SettingsCategory::from_id_str(selected.as_ref()) {
                let _ = weak.update(cx, |this, cx| {
                    this.select_category(category, cx);
                });
            }
        });

        div()
            .id("settings-category-header")
            .flex_none()
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(tokens.outline_variant)
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.on_surface)
                    .child(rust_i18n::t!("settings.title").into_owned()),
            )
            .child(tabs)
    }
}

impl SettingsView {
    /// Banners for `settings.toml` / `local.toml` files recovered from a backup or opened
    /// read-only at startup ([`verve_core::SettingsSlice::store_notices`]).
    fn render_store_notices(&self, cx: &mut Context<Self>) -> Vec<Banner> {
        let settings = self.store.read(cx).settings().clone();
        settings
            .store_notices
            .iter()
            .enumerate()
            .map(|(idx, notice)| {
                let file = notice.file.clone();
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
                    .tone(SemanticTone::Warning),
                }
            })
            .collect()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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

        let content_pane = div()
            .id("settings-content-pane")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(16.0))
            .child(
                div()
                    .w_full()
                    .max_w(px(920.0))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .children(self.render_store_notices(cx))
                    .child(form_body),
            );

        div()
            .id("settings-page")
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_category_header(cx))
            .child(content_pane)
    }
}
