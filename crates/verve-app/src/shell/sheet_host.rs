//! Generic [`SideSheetHost`], [`ConfirmDialogHost`], [`ModalDialogHost`], and [`ShellHandle`]
//! avoiding monolithic modal enums.

use std::rc::Rc;

use gpui::{
    AnyView, App, AppContext, Context, Entity, IntoElement, Pixels, Render, SharedString,
    WeakEntity, Window, div, px,
};
use gpui_base::motion::{Easing, MotionStatus, Presence, Transition};
use gpui_material::foundation::{current_material_theme, motion_duration};
use gpui_material::theme::{CornerShape, Elevation, LogicalEdges, MotionKind, MotionSpeed};
use gpui_material::{
    Dialog, DialogState, SemanticTone, Sheet, SheetColors, SheetEdge, SheetMode, SheetPlacement,
};
use verve_ui_kit::theme_tokens;

use super::nav::RouteId;

/// Callback invoked before a user-initiated close of a [`SideSheetHost`].
///
/// Return `true` to allow the sheet to close immediately, or `false` to keep the sheet open
/// (for example while presenting a confirmation dialog that will later call [`ShellHandle::close_sheet`]).
pub type BeforeCloseGuard = Rc<dyn Fn(&mut Window, &mut App) -> bool>;

/// Descriptor submitted by any feature module to present a right-hand slide-over [`Sheet`].
#[derive(Clone)]
pub struct SideSheetSpec {
    /// Accessible title rendered in the sheet header.
    pub title: SharedString,
    /// Arbitrary self-contained GPUI view entity rendered inside the sheet body.
    pub view: AnyView,
    /// Optional width override in logical pixels (defaults to `380px`).
    pub width: Option<Pixels>,
    /// Optional guard consulted before closing via Close button, scrim click, or `Escape`.
    pub before_close: Option<BeforeCloseGuard>,
}

impl SideSheetSpec {
    /// Creates a new [`SideSheetSpec`] wrapping `view`.
    pub fn new(title: impl Into<SharedString>, view: AnyView) -> Self {
        Self {
            title: title.into(),
            view,
            width: None,
            before_close: None,
        }
    }

    /// Sets an explicit sheet width in logical pixels.
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    /// Installs a guard consulted before user-initiated dismissal (Close button, scrim, `Escape`).
    pub fn before_close(mut self, guard: impl Fn(&mut Window, &mut App) -> bool + 'static) -> Self {
        self.before_close = Some(Rc::new(guard));
        self
    }
}

/// Callback invoked when a confirmation dialog is accepted.
pub type ConfirmCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Callback invoked when a feature slice requests shell route navigation.
pub type NavigateCallback = Rc<dyn Fn(RouteId, &mut Window, &mut App)>;

/// Callback invoked when a feature slice requests navigating to Proxies and focusing a group.
pub type NavigateProxyGroupCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Callback invoked when a feature slice requests navigating to Profiles and highlighting a card.
pub type NavigateProfileCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Descriptor submitted by any feature module to present a lightweight confirmation [`Dialog`].
#[derive(Clone)]
pub struct ConfirmDialogSpec {
    /// Dialog heading.
    pub title: SharedString,
    /// Supporting explanation text.
    pub description: SharedString,
    /// Confirm button label.
    pub confirm_label: SharedString,
    /// Cancel button label.
    pub cancel_label: SharedString,
    /// Styles the confirm action with `SemanticTone::Danger` when `true`.
    pub destructive: bool,
    /// Callback invoked when the user confirms.
    pub on_confirm: ConfirmCallback,
    /// Optional callback invoked when the dialog is dismissed without confirming.
    pub on_cancel: Option<ConfirmCallback>,
}

impl ConfirmDialogSpec {
    pub(super) fn discard_changes(
        description: impl Into<SharedString>,
        on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(
            rust_i18n::t!("common.unsaved_changes.title").into_owned(),
            description,
            rust_i18n::t!("common.unsaved_changes.discard").into_owned(),
            on_confirm,
        )
        .destructive(true)
    }

    /// Creates a confirmation dialog specification.
    pub fn new(
        title: impl Into<SharedString>,
        description: impl Into<SharedString>,
        confirm_label: impl Into<SharedString>,
        on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            description: description.into(),
            confirm_label: confirm_label.into(),
            cancel_label: rust_i18n::t!("common.cancel").into_owned().into(),
            destructive: false,
            on_confirm: Rc::new(on_confirm),
            on_cancel: None,
        }
    }

    /// Marks the confirmation action as destructive (tinted with error tone).
    pub fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = destructive;
        self
    }

    /// Overrides the cancel button label (defaults to `"Cancel"`).
    pub fn cancel_label(mut self, label: impl Into<SharedString>) -> Self {
        self.cancel_label = label.into();
        self
    }

    /// Installs a callback invoked when the confirmation dialog is cancelled or dismissed
    /// without accepting.
    pub fn on_cancel(mut self, on_cancel: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Rc::new(on_cancel));
        self
    }
}

type AfterCloseAction = Box<dyn FnOnce(&mut Window, &mut App)>;

/// Generic right-hand side sheet host retaining no feature-specific enums or state.
///
/// Uses native [`SheetMode::Modal`] + [`SheetPlacement::Detached`] with
/// [`Sheet::scrim_top_inset`] so slide-over drawers preserve native `Role::Dialog`, focus
/// trapping, `Escape`/scrim dismissal, and enter/exit presence animation without obscuring
/// client-drawn title bar chrome or window caption controls.
pub struct SideSheetHost {
    dialog_state: Entity<DialogState>,
    top_inset: Pixels,
    active: Option<SideSheetSpec>,
    closing_spec: Option<SideSheetSpec>,
    pending_after_close: Option<AfterCloseAction>,
    animating: bool,
}

impl SideSheetHost {
    /// Creates a closed [`SideSheetHost`] with zero top viewport inset.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_top_inset(px(0.0), cx)
    }

    /// Creates a closed [`SideSheetHost`] whose modal scrim and surface are inset below
    /// `top_inset` (typically the client-drawn title bar height).
    pub fn with_top_inset(top_inset: Pixels, cx: &mut Context<Self>) -> Self {
        let dialog_state = cx.new(DialogState::new);
        Self {
            dialog_state,
            top_inset,
            active: None,
            closing_spec: None,
            pending_after_close: None,
            animating: false,
        }
    }

    fn open_unchecked(&mut self, spec: SideSheetSpec, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_after_close = None;
        self.active = Some(spec);
        self.closing_spec = None;
        self.dialog_state.update(cx, |state, cx| {
            state.open(window, cx);
        });
        self.animating = !cx.reduce_motion();
        cx.notify();
    }

    /// Opens the side sheet displaying `spec`, running Material 3 modal sheet enter presence
    /// (or snapping immediately when `cx.reduce_motion()` is active).
    ///
    /// If another side sheet is already open, its [`SideSheetSpec::before_close`] guard is
    /// consulted first. When the guard intercepts the replacement (e.g. unsaved changes), the
    /// existing sheet remains open and `spec` is opened automatically if the user confirms discard.
    pub fn open(&mut self, spec: SideSheetSpec, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_open(cx) && !self.check_before_close(window, cx) {
            let weak = cx.weak_entity();
            self.pending_after_close = Some(Box::new(move |window, cx| {
                let _ = weak.update(cx, |host, cx| {
                    host.open_unchecked(spec, window, cx);
                });
            }));
            cx.notify();
            return;
        }
        self.open_unchecked(spec, window, cx);
    }

    /// Programmatically closes the active side sheet, bypassing any [`SideSheetSpec::before_close`]
    /// guard. Retains the exiting sheet briefly while native [`SheetMode::Modal`] exit presence
    /// completes (or drops immediately when `cx.reduce_motion()` is active).
    ///
    /// If a deferred continuation was registered by [`Self::request_close_or_defer`] or
    /// [`Self::open`], it is scheduled via `window.defer` after the sheet closes.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closing = self.active.take();
        let after_close = self.pending_after_close.take();
        self.dialog_state.update(cx, |state, cx| {
            state.close(window, cx);
        });
        if cx.reduce_motion() {
            self.closing_spec = None;
            self.animating = false;
        } else if let Some(spec) = closing {
            self.closing_spec = Some(spec);
            self.animating = true;
        } else if self.closing_spec.is_none() {
            self.animating = false;
        }
        if let Some(then) = after_close {
            window.defer(cx, move |window, cx| {
                then(window, cx);
            });
        }
        cx.notify();
    }

    /// Clears any deferred post-close continuation (for example when the user cancels an
    /// unsaved-changes confirmation dialog).
    pub fn clear_pending_after_close(&mut self) {
        self.pending_after_close = None;
    }

    fn check_before_close(&self, window: &mut Window, cx: &mut App) -> bool {
        let guard = self
            .active
            .as_ref()
            .and_then(|spec| spec.before_close.clone());
        match guard {
            Some(guard) => guard(window, cx),
            None => true,
        }
    }

    /// Requests a user-initiated close (Close button, scrim click, or `Escape`), consulting any
    /// configured [`SideSheetSpec::before_close`] guard before closing.
    ///
    /// Returns `true` if the sheet closed, or `false` if the guard intercepted the dismissal.
    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.pending_after_close = None;
        if !self.check_before_close(window, cx) {
            cx.notify();
            return false;
        }
        self.close(window, cx);
        true
    }

    /// Requests closing any currently open sheet, consulting its [`SideSheetSpec::before_close`]
    /// guard first.
    ///
    /// - Returns `true` immediately when no sheet is open or when the guard allows closing (in
    ///   which case the sheet is closed synchronously and `on_confirmed_close` is NOT invoked, so
    ///   the caller can continue synchronously).
    /// - Returns `false` when the guard intercepts the close (e.g. unsaved changes confirmation is
    ///   now open), storing `on_confirmed_close` to run if the user confirms discarding changes.
    pub fn request_close_or_defer(
        &mut self,
        on_confirmed_close: impl FnOnce(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_open(cx) {
            self.pending_after_close = None;
            return true;
        }
        if !self.check_before_close(window, cx) {
            self.pending_after_close = Some(Box::new(on_confirmed_close));
            cx.notify();
            return false;
        }
        self.pending_after_close = None;
        self.close(window, cx);
        true
    }

    /// Returns `true` when a side sheet is currently open.
    pub fn is_open(&self, cx: &App) -> bool {
        self.active.is_some() && self.dialog_state.read(cx).is_open()
    }

    /// Returns `true` while an enter or exit presence animation is actively running or retaining
    /// a closing sheet.
    pub fn is_animating(&self) -> bool {
        self.animating || self.closing_spec.is_some()
    }
}

impl Render for SideSheetHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let opening = self.is_open(cx);
        if !opening && self.closing_spec.is_none() {
            self.animating = false;
            return div().into_any_element();
        }

        let reduced = cx.reduce_motion();
        let theme = current_material_theme(window, cx);
        let duration = motion_duration(theme.motion.spec(
            MotionKind::Spatial,
            if opening {
                MotionSpeed::Slow
            } else {
                MotionSpeed::Default
            },
            reduced,
        ));
        let presence = Presence::new(("verve-side-sheet", "host-presence"), opening)
            .transition(Transition::new(duration).easing(Easing::EaseOut))
            .sample(window, cx);

        if !opening && (reduced || !presence.should_render()) {
            let final_spec = self.closing_spec.take();
            self.animating = false;
            // Render one final closed frame so `Sheet`'s internal presence state settles cleanly.
            if let Some(spec) = final_spec {
                let width = spec.width.unwrap_or(px(460.0));
                return Sheet::new(
                    "verve-side-sheet",
                    &self.dialog_state,
                    spec.title,
                    spec.view,
                )
                .edge(SheetEdge::End)
                .mode(SheetMode::Modal)
                .placement(SheetPlacement::Detached)
                .scrim_top_inset(self.top_inset)
                .extent(width)
                .max_width(width)
                .into_any_element();
            }
            return div().into_any_element();
        }
        self.animating = !reduced && (presence.status == MotionStatus::Running || !opening);

        let Some(spec) = (if opening {
            self.active.as_ref()
        } else {
            self.closing_spec.as_ref()
        }) else {
            return div().into_any_element();
        };

        let tokens = theme_tokens(cx);
        let scrim_opacity = if tokens.is_dark { 0.52 } else { 0.28 };
        let weak_guard = cx.weak_entity();
        let weak_close = cx.weak_entity();
        let width = spec.width.unwrap_or(px(460.0));

        Sheet::new(
            "verve-side-sheet",
            &self.dialog_state,
            spec.title.clone(),
            spec.view.clone(),
        )
        .edge(SheetEdge::End)
        .mode(SheetMode::Modal)
        .placement(SheetPlacement::Detached)
        .scrim_top_inset(self.top_inset)
        .scrim_opacity(scrim_opacity)
        .margins(LogicalEdges::all(14.0))
        .shape(CornerShape::Radii([28.0; 4]))
        .shadow_elevation(Elevation::Level3)
        .edge_divider(false)
        .extent(width)
        .max_width(width)
        .colors(SheetColors {
            container: Some(tokens.surface_container_high),
            header: Some(tokens.on_surface),
            divider: Some(tokens.outline_variant),
            scrim: Some(tokens.scrim),
            ..Default::default()
        })
        .close_label(rust_i18n::t!("shell.close_sheet").into_owned())
        .on_dismiss_request(move |_, window, cx| {
            weak_guard
                .update(cx, |host, cx| host.check_before_close(window, cx))
                .unwrap_or(true)
        })
        .on_closed(move |_, window, cx| {
            let _ = weak_close.update(cx, |host, cx| {
                host.close(window, cx);
            });
        })
        .into_any_element()
    }
}

/// Generic confirmation dialog host retaining no feature-specific enums or state.
///
/// Retains the closing dialog briefly while native [`Dialog`] exit presence completes
/// (snapping immediately when `cx.reduce_motion()` is active).
pub struct ConfirmDialogHost {
    dialog_state: Entity<DialogState>,
    top_inset: Pixels,
    active: Option<ConfirmDialogSpec>,
    closing_spec: Option<ConfirmDialogSpec>,
    confirmed_current: bool,
    animating: bool,
}

impl ConfirmDialogHost {
    /// Creates a closed [`ConfirmDialogHost`] with zero top viewport inset.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_top_inset(px(0.0), cx)
    }

    /// Creates a closed [`ConfirmDialogHost`] whose modal scrim is inset below `top_inset`.
    pub fn with_top_inset(top_inset: Pixels, cx: &mut Context<Self>) -> Self {
        let dialog_state = cx.new(DialogState::new);
        Self {
            dialog_state,
            top_inset,
            active: None,
            closing_spec: None,
            confirmed_current: false,
            animating: false,
        }
    }

    /// Opens the confirmation dialog described by `spec`.
    pub fn open(&mut self, spec: ConfirmDialogSpec, window: &mut Window, cx: &mut Context<Self>) {
        self.active = Some(spec);
        self.closing_spec = None;
        self.confirmed_current = false;
        self.dialog_state.update(cx, |state, cx| {
            state.open(window, cx);
        });
        self.animating = !cx.reduce_motion();
        cx.notify();
    }

    /// Programmatically closes the active confirmation dialog, preserving its exit presence
    /// animation when `cx.reduce_motion()` is `false`.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closing = self.active.take();
        let was_confirmed = std::mem::replace(&mut self.confirmed_current, false);
        let cancel_cb = if !was_confirmed {
            closing.as_ref().and_then(|spec| spec.on_cancel.clone())
        } else {
            None
        };
        self.dialog_state.update(cx, |state, cx| {
            state.close(window, cx);
        });
        if cx.reduce_motion() {
            self.closing_spec = None;
            self.animating = false;
        } else if let Some(spec) = closing {
            self.closing_spec = Some(spec);
            self.animating = true;
        } else if self.closing_spec.is_none() {
            self.animating = false;
        }
        if let Some(on_cancel) = cancel_cb {
            window.defer(cx, move |window, cx| {
                on_cancel(window, cx);
            });
        }
        cx.notify();
    }

    fn mark_confirmed(&mut self) {
        self.confirmed_current = true;
    }

    /// Returns `true` when a confirmation dialog is currently open.
    pub fn is_open(&self, cx: &App) -> bool {
        self.active.is_some() && self.dialog_state.read(cx).is_open()
    }

    /// Returns `true` while an enter or exit presence animation is actively running or retaining
    /// a closing confirmation dialog.
    pub fn is_animating(&self) -> bool {
        self.animating || self.closing_spec.is_some()
    }
}

impl Render for ConfirmDialogHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let opening = self.is_open(cx);
        if !opening && self.closing_spec.is_none() {
            self.animating = false;
            return div().into_any_element();
        }

        let reduced = cx.reduce_motion();
        let theme = current_material_theme(window, cx);
        let duration = motion_duration(theme.motion.spec(
            MotionKind::Spatial,
            if opening {
                MotionSpeed::Default
            } else {
                MotionSpeed::Fast
            },
            reduced,
        ));
        let presence = Presence::new(("verve-confirm-dialog", "host-presence"), opening)
            .transition(Transition::new(duration).easing(Easing::EaseOut))
            .sample(window, cx);

        if !opening && (reduced || !presence.should_render()) {
            let final_spec = self.closing_spec.take();
            self.animating = false;
            // Render one final closed frame so `Dialog`'s internal presence state settles cleanly.
            if let Some(spec) = final_spec {
                return Dialog::new("verve-confirm-dialog", &self.dialog_state, spec.title)
                    .scrim_top_inset(self.top_inset)
                    .description(spec.description)
                    .cancel_label(spec.cancel_label)
                    .into_any_element();
            }
            return div().into_any_element();
        }
        self.animating = !reduced && (presence.status == MotionStatus::Running || !opening);

        let Some(spec) = (if opening {
            self.active.as_ref()
        } else {
            self.closing_spec.as_ref()
        }) else {
            return div().into_any_element();
        };

        let weak_confirm = cx.weak_entity();
        let weak = cx.weak_entity();
        let on_confirm = Rc::clone(&spec.on_confirm);
        let tone = if spec.destructive {
            SemanticTone::Danger
        } else {
            SemanticTone::Default
        };

        Dialog::new(
            "verve-confirm-dialog",
            &self.dialog_state,
            spec.title.clone(),
        )
        .scrim_top_inset(self.top_inset)
        .description(spec.description.clone())
        .cancel_label(spec.cancel_label.clone())
        .confirm_tone(tone)
        .on_confirm(spec.confirm_label.clone(), move |window, cx| {
            let _ = weak_confirm.update(cx, |host, _| host.mark_confirmed());
            on_confirm(window, cx);
        })
        .on_closed(move |_, window, cx| {
            let _ = weak.update(cx, |host, cx| {
                host.close(window, cx);
            });
        })
        .into_any_element()
    }
}

/// Descriptor submitted by any feature or shell view to present a centered custom [`Dialog`].
#[derive(Clone)]
pub struct ModalDialogSpec {
    /// Accessible dialog title.
    pub title: SharedString,
    /// Arbitrary self-contained GPUI view entity rendered inside the modal dialog.
    pub view: AnyView,
    /// Optional dialog width override in logical pixels (defaults to `560px`).
    pub width: Option<Pixels>,
}

impl ModalDialogSpec {
    /// Creates a new [`ModalDialogSpec`] wrapping `view`.
    pub fn new(title: impl Into<SharedString>, view: AnyView) -> Self {
        Self {
            title: title.into(),
            view,
            width: None,
        }
    }

    /// Sets an explicit dialog width in logical pixels.
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }
}

/// Generic centered modal dialog host retaining no feature-specific enums or state.
///
/// Retains the closing modal view briefly while native [`Dialog`] exit presence completes
/// (snapping immediately when `cx.reduce_motion()` is active).
pub struct ModalDialogHost {
    dialog_state: Entity<DialogState>,
    top_inset: Pixels,
    active: Option<ModalDialogSpec>,
    closing_spec: Option<ModalDialogSpec>,
    animating: bool,
}

impl ModalDialogHost {
    /// Creates a closed [`ModalDialogHost`] with zero top viewport inset.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_top_inset(px(0.0), cx)
    }

    /// Creates a closed [`ModalDialogHost`] whose modal scrim is inset below `top_inset`.
    pub fn with_top_inset(top_inset: Pixels, cx: &mut Context<Self>) -> Self {
        let dialog_state = cx.new(DialogState::new);
        Self {
            dialog_state,
            top_inset,
            active: None,
            closing_spec: None,
            animating: false,
        }
    }

    /// Opens the modal dialog displaying `spec`.
    pub fn open(&mut self, spec: ModalDialogSpec, window: &mut Window, cx: &mut Context<Self>) {
        self.active = Some(spec);
        self.closing_spec = None;
        self.dialog_state.update(cx, |state, cx| {
            state.open(window, cx);
        });
        self.animating = !cx.reduce_motion();
        cx.notify();
    }

    /// Programmatically closes the active modal dialog, preserving its exit presence animation
    /// when `cx.reduce_motion()` is `false`.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closing = self.active.take();
        self.dialog_state.update(cx, |state, cx| {
            state.close(window, cx);
        });
        if cx.reduce_motion() {
            self.closing_spec = None;
            self.animating = false;
        } else if let Some(spec) = closing {
            self.closing_spec = Some(spec);
            self.animating = true;
        } else if self.closing_spec.is_none() {
            self.animating = false;
        }
        cx.notify();
    }

    /// Returns `true` when a modal dialog is currently open.
    pub fn is_open(&self, cx: &App) -> bool {
        self.active.is_some() && self.dialog_state.read(cx).is_open()
    }

    /// Returns `true` while an enter or exit presence animation is actively running or retaining
    /// a closing modal dialog.
    pub fn is_animating(&self) -> bool {
        self.animating || self.closing_spec.is_some()
    }
}

impl Render for ModalDialogHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let opening = self.is_open(cx);
        if !opening && self.closing_spec.is_none() {
            self.animating = false;
            return div().into_any_element();
        }

        let reduced = cx.reduce_motion();
        let theme = current_material_theme(window, cx);
        let duration = motion_duration(theme.motion.spec(
            MotionKind::Spatial,
            if opening {
                MotionSpeed::Default
            } else {
                MotionSpeed::Fast
            },
            reduced,
        ));
        let presence = Presence::new(("verve-modal-dialog", "host-presence"), opening)
            .transition(Transition::new(duration).easing(Easing::EaseOut))
            .sample(window, cx);

        if !opening && (reduced || !presence.should_render()) {
            let final_spec = self.closing_spec.take();
            self.animating = false;
            // Render one final closed frame so `Dialog`'s internal presence state settles cleanly.
            if let Some(spec) = final_spec {
                let width = spec.width.unwrap_or(px(560.0));
                return Dialog::unstructured("verve-modal-dialog", &self.dialog_state, spec.title)
                    .scrim_top_inset(self.top_inset)
                    .width(width)
                    .body(spec.view)
                    .into_any_element();
            }
            return div().into_any_element();
        }
        self.animating = !reduced && (presence.status == MotionStatus::Running || !opening);

        let Some(spec) = (if opening {
            self.active.as_ref()
        } else {
            self.closing_spec.as_ref()
        }) else {
            return div().into_any_element();
        };

        let weak = cx.weak_entity();
        let width = spec.width.unwrap_or(px(560.0));
        Dialog::unstructured("verve-modal-dialog", &self.dialog_state, spec.title.clone())
            .scrim_top_inset(self.top_inset)
            .width(width)
            .body(spec.view.clone())
            .on_closed(move |_, window, cx| {
                let _ = weak.update(cx, |host, cx| {
                    host.close(window, cx);
                });
            })
            .into_any_element()
    }
}

/// Capability handle passed to vertical feature slices for opening scoped sheets,
/// confirmation dialogs, centered custom modals, and triggering shell navigation.
#[derive(Clone)]
pub struct ShellHandle {
    sheet_host: WeakEntity<SideSheetHost>,
    confirm_host: WeakEntity<ConfirmDialogHost>,
    modal_host: WeakEntity<ModalDialogHost>,
    on_navigate: NavigateCallback,
    on_navigate_proxy_group: NavigateProxyGroupCallback,
    on_navigate_profile: NavigateProfileCallback,
}

impl ShellHandle {
    pub(crate) fn new(
        sheet_host: WeakEntity<SideSheetHost>,
        confirm_host: WeakEntity<ConfirmDialogHost>,
        modal_host: WeakEntity<ModalDialogHost>,
        on_navigate: impl Fn(RouteId, &mut Window, &mut App) + 'static,
        on_navigate_proxy_group: impl Fn(String, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            sheet_host,
            confirm_host,
            modal_host,
            on_navigate: Rc::new(on_navigate),
            on_navigate_proxy_group: Rc::new(on_navigate_proxy_group),
            on_navigate_profile: Rc::new(|_, _, _| {}),
        }
    }

    pub(crate) fn with_profile_navigator(
        mut self,
        on_navigate_profile: impl Fn(String, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_navigate_profile = Rc::new(on_navigate_profile);
        self
    }

    /// Opens a feature-owned view inside the shell's right-hand [`SideSheetHost`].
    pub fn open_sheet(&self, spec: SideSheetSpec, window: &mut Window, cx: &mut App) {
        let _ = self.sheet_host.update(cx, |host, cx| {
            host.open(spec, window, cx);
        });
    }

    /// Closes the currently open side sheet, if any, bypassing any `before_close` guard.
    pub fn close_sheet(&self, window: &mut Window, cx: &mut App) {
        let _ = self.sheet_host.update(cx, |host, cx| {
            host.close(window, cx);
        });
    }

    /// Requests a guarded close of the currently open side sheet, consulting its `before_close`
    /// hook if configured. Returns `true` when the sheet closed.
    pub fn request_close_sheet(&self, window: &mut Window, cx: &mut App) -> bool {
        self.sheet_host
            .update(cx, |host, cx| host.request_close(window, cx))
            .unwrap_or(false)
    }

    /// Opens the standard destructive "Discard unsaved changes?" confirmation dialog that closes
    /// the active side sheet when confirmed.
    pub fn confirm_discard_unsaved_sheet(&self, window: &mut Window, cx: &mut App) {
        self.confirm_discard_unsaved_sheet_with(|_, _| {}, window, cx);
    }

    /// Opens the standard destructive "Discard unsaved changes?" confirmation dialog, runs
    /// `on_discard` before closing the active side sheet when confirmed.
    pub fn confirm_discard_unsaved_sheet_with(
        &self,
        on_discard: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let shell_close = self.clone();
        let sheet_host_for_cancel = self.sheet_host.clone();
        self.open_confirm(
            ConfirmDialogSpec::discard_changes(
                rust_i18n::t!("common.unsaved_changes.description").into_owned(),
                move |window, cx| {
                    on_discard(window, cx);
                    shell_close.close_sheet(window, cx);
                },
            )
            .on_cancel(move |_, cx| {
                let _ = sheet_host_for_cancel.update(cx, |host, _| {
                    host.clear_pending_after_close();
                });
            }),
            window,
            cx,
        );
    }

    /// Opens a confirmation dialog inside the shell's [`ConfirmDialogHost`].
    pub fn open_confirm(&self, spec: ConfirmDialogSpec, window: &mut Window, cx: &mut App) {
        let _ = self.confirm_host.update(cx, |host, cx| {
            host.open(spec, window, cx);
        });
    }

    /// Closes the currently open confirmation dialog, if any.
    pub fn close_confirm(&self, window: &mut Window, cx: &mut App) {
        let _ = self.confirm_host.update(cx, |host, cx| {
            host.close(window, cx);
        });
    }

    /// Opens a centered self-contained view inside the shell's [`ModalDialogHost`].
    pub fn open_modal(&self, spec: ModalDialogSpec, window: &mut Window, cx: &mut App) {
        let _ = self.modal_host.update(cx, |host, cx| {
            host.open(spec, window, cx);
        });
    }

    /// Closes the currently open centered modal dialog, if any.
    pub fn close_modal(&self, window: &mut Window, cx: &mut App) {
        let _ = self.modal_host.update(cx, |host, cx| {
            host.close(window, cx);
        });
    }

    /// Navigates the main window to `route`.
    pub fn navigate(&self, route: RouteId, window: &mut Window, cx: &mut App) {
        (self.on_navigate)(route, window, cx);
    }

    /// Navigates the main window to [`RouteId::Proxies`] and focuses/highlights `group_name`.
    pub fn navigate_to_proxy_group(
        &self,
        group_name: impl Into<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        (self.on_navigate_proxy_group)(group_name.into(), window, cx);
    }

    /// Navigates the main window to [`RouteId::Profiles`] and highlights `profile_id`.
    pub fn navigate_to_profile(
        &self,
        profile_id: impl Into<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        (self.on_navigate_profile)(profile_id.into(), window, cx);
    }
}
