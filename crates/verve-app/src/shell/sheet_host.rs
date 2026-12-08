//! Generic [`SideSheetHost`], [`ConfirmDialogHost`], and [`ShellHandle`] avoiding monolithic modal enums.

use std::rc::Rc;
use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyView, App, AppContext, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, ParentElement as _, Pixels, Render, SharedString, SpringConfig,
    SpringState, Styled as _, WeakEntity, Window, div, px,
};
use gpui_material::foundation::current_material_theme;
use gpui_material::theme::{
    CornerShape, Elevation, LogicalEdges, MotionKind, MotionScheme, MotionSpec, MotionSpeed,
};
use gpui_material::{
    Dialog, DialogState, SemanticTone, Sheet, SheetColors, SheetEdge, SheetMode, SheetPlacement,
};
use verve_ui_kit::theme_tokens;

const SHEET_SPRING_EPSILON: f32 = 0.002;

#[derive(Default)]
struct SheetPresenceSpring {
    scrim: SpringState,
    slide: SpringState,
    updated_at: Option<Instant>,
    running: bool,
}

impl SheetPresenceSpring {
    fn spring_config(spec: MotionSpec) -> Option<SpringConfig> {
        let MotionSpec::Spring(spring) = spec else {
            return None;
        };
        if !spring.stiffness.is_finite()
            || spring.stiffness <= 0.0
            || !spring.damping_ratio.is_finite()
            || spring.damping_ratio < 0.0
        {
            return None;
        }
        let freq = spring.stiffness.sqrt();
        Some(SpringConfig::new(
            spring.stiffness,
            2.0 * spring.damping_ratio * freq,
            1.0,
        ))
    }

    fn begin_open(&mut self, already_mounted: bool, reduced_motion: bool) {
        if reduced_motion {
            self.snap(1.0);
            return;
        }
        if !already_mounted {
            self.scrim = SpringState {
                position: 0.0,
                velocity: 0.0,
            };
            self.slide = SpringState {
                position: 0.0,
                velocity: 0.0,
            };
            self.updated_at = None;
        }
        self.running = true;
    }

    fn begin_close(&mut self, reduced_motion: bool) {
        if reduced_motion {
            self.snap(0.0);
            return;
        }
        self.running = true;
    }

    fn snap(&mut self, target: f32) {
        self.scrim = SpringState {
            position: target,
            velocity: 0.0,
        };
        self.slide = SpringState {
            position: target,
            velocity: 0.0,
        };
        self.updated_at = None;
        self.running = false;
    }

    /// Steps both scrim (`Effects/Default`) and slide (`Spatial/Default`) springs toward `target`,
    /// returning `(scrim_progress, slide_progress, still_running)`.
    fn step(
        &mut self,
        target: f32,
        scheme: MotionScheme,
        now: Instant,
        reduced_motion: bool,
    ) -> (f32, f32, bool) {
        if reduced_motion {
            self.snap(target);
            return (target, target, false);
        }
        if !self.running {
            return (self.scrim.position, self.slide.position, false);
        }

        let Some(scrim_cfg) =
            Self::spring_config(scheme.spec(MotionKind::Effects, MotionSpeed::Default, false))
        else {
            self.snap(target);
            return (target, target, false);
        };
        let Some(slide_cfg) =
            Self::spring_config(scheme.spec(MotionKind::Spatial, MotionSpeed::Default, false))
        else {
            self.snap(target);
            return (target, target, false);
        };

        let dt = match self.updated_at {
            Some(prev) => now.saturating_duration_since(prev).as_secs_f32().min(0.05),
            None => 0.0,
        };
        self.updated_at = Some(now);

        if dt > 0.0 {
            self.scrim = scrim_cfg.step(self.scrim, target, dt);
            self.slide = slide_cfg.step(self.slide, target, dt);
            let scrim_done = scrim_cfg.is_settled(self.scrim, target, SHEET_SPRING_EPSILON);
            let slide_done = slide_cfg.is_settled(self.slide, target, SHEET_SPRING_EPSILON);
            if scrim_done && slide_done {
                self.snap(target);
                return (target, target, false);
            }
        }

        (self.scrim.position, self.slide.position, true)
    }
}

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
}

impl ConfirmDialogSpec {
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
}

/// Generic right-hand side sheet host retaining no feature-specific enums or state.
///
/// Mounted inside the content region below the 40px `TitleBar` so slide-over drawers
/// never obscure window Minimize/Maximize/Close caption controls.
pub struct SideSheetHost {
    dialog_state: Entity<DialogState>,
    focus_handle: FocusHandle,
    active: Option<SideSheetSpec>,
    closing_spec: Option<SideSheetSpec>,
    presence: SheetPresenceSpring,
}

impl SideSheetHost {
    /// Creates a closed [`SideSheetHost`].
    pub fn new(cx: &mut Context<Self>) -> Self {
        let dialog_state = cx.new(DialogState::new);
        let focus_handle = cx.focus_handle();
        Self {
            dialog_state,
            focus_handle,
            active: None,
            closing_spec: None,
            presence: SheetPresenceSpring::default(),
        }
    }

    /// Opens the side sheet displaying `spec`, running the Material 3 Expressive spring enter
    /// animation (or snapping immediately when `cx.reduce_motion()` is active).
    pub fn open(&mut self, spec: SideSheetSpec, window: &mut Window, cx: &mut Context<Self>) {
        let already_mounted = self.active.is_some() || self.closing_spec.is_some();
        self.active = Some(spec);
        self.closing_spec = None;
        self.dialog_state.update(cx, |state, cx| {
            state.open(window, cx);
        });
        self.presence
            .begin_open(already_mounted, cx.reduce_motion());
        cx.notify();
    }

    /// Programmatically closes the active side sheet, bypassing any [`SideSheetSpec::before_close`]
    /// guard. Retains the exiting sheet briefly while its spring slide-out + scrim fade complete
    /// (or drops immediately when `cx.reduce_motion()` is active).
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closing = self.active.take();
        self.dialog_state.update(cx, |state, cx| {
            state.close(window, cx);
        });
        let reduced = cx.reduce_motion();
        if reduced {
            self.closing_spec = None;
            self.presence.begin_close(true);
        } else if let Some(spec) = closing {
            self.closing_spec = Some(spec);
            self.presence.begin_close(false);
        } else if self.closing_spec.is_none() {
            self.presence.snap(0.0);
        }
        cx.notify();
    }

    /// Requests a user-initiated close (Close button, scrim click, or `Escape`), consulting any
    /// configured [`SideSheetSpec::before_close`] guard before closing.
    ///
    /// Returns `true` if the sheet closed, or `false` if the guard intercepted the dismissal.
    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let guard = self
            .active
            .as_ref()
            .and_then(|spec| spec.before_close.clone());
        if let Some(guard) = guard
            && !guard(window, cx)
        {
            // `gpui_material::Sheet` closes `dialog_state` before invoking `on_closed`;
            // re-open it so the sheet remains mounted while the guard (e.g. ConfirmDialog) runs.
            if !self.dialog_state.read(cx).is_open() {
                self.dialog_state.update(cx, |state, cx| {
                    state.open(window, cx);
                });
            }
            cx.notify();
            return false;
        }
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
        self.presence.running || self.closing_spec.is_some()
    }
}

impl Render for SideSheetHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let opening = self.is_open(cx);
        if !opening && self.closing_spec.is_none() {
            return div().into_any_element();
        }

        let reduced = cx.reduce_motion();
        let theme = current_material_theme(window, cx);
        let now = cx.background_executor().now();
        let target = if opening { 1.0 } else { 0.0 };
        let (scrim_progress, slide_progress, running) =
            self.presence.step(target, theme.motion, now, reduced);

        if !opening && !running {
            self.closing_spec = None;
            return div().into_any_element();
        }
        if running && window.is_visible() {
            window.request_animation_frame();
        }

        let Some(spec) = (if opening {
            self.active.as_ref()
        } else {
            self.closing_spec.as_ref()
        }) else {
            return div().into_any_element();
        };

        let tokens = theme_tokens(cx);
        let scrim_alpha =
            (if tokens.is_dark { 0.52 } else { 0.28 }) * scrim_progress.clamp(0.0, 1.0);

        let weak_close = cx.weak_entity();
        let weak_scrim = cx.weak_entity();
        let weak_key = cx.weak_entity();
        let width = spec.width.unwrap_or(px(460.0));
        let total_slide_width = f32::from(width) + 28.0;
        let slide_margin_right = -total_slide_width * (1.0 - slide_progress);

        // UPSTREAM(gpui-material): `SheetMode::Modal` mounts a full-viewport deferred overlay over
        // `inset_0()` with no top-inset / title-bar exclusion, which would obscure Verve's
        // client-drawn top navigation bar and native window caption controls. We pair
        // `SheetMode::Standard` with `SheetPlacement::Detached` (28px rounded floating card with
        // Level3 elevation and 14px margins) inside the content overlay below the title bar, plus
        // our own `Effects/Default` animated scrim, `Spatial/Default` horizontal spring glide on
        // both enter and exit, `Escape` handler, and `before_close` guard.
        let sheet = Sheet::new(
            "verve-side-sheet",
            &self.dialog_state,
            spec.title.clone(),
            spec.view.clone(),
        )
        .edge(SheetEdge::End)
        .mode(SheetMode::Standard)
        .placement(SheetPlacement::Detached)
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
            ..Default::default()
        })
        .close_label(rust_i18n::t!("shell.close_sheet").into_owned())
        .on_closed(move |_, window, cx| {
            if opening {
                let _ = weak_close.update(cx, |host, cx| {
                    host.request_close(window, cx);
                });
            }
        });

        div()
            .id("verve-side-sheet-layer")
            .when(opening, |el| {
                el.track_focus(&self.focus_handle).on_key_down(
                    move |ev: &KeyDownEvent, window, cx| {
                        if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() {
                            let _ = weak_key.update(cx, |host, cx| {
                                host.request_close(window, cx);
                            });
                            cx.stop_propagation();
                        }
                    },
                )
            })
            .absolute()
            .inset_0()
            .overflow_hidden()
            .flex()
            .flex_row()
            .justify_end()
            .child(
                div()
                    .id("verve-side-sheet-scrim")
                    .absolute()
                    .inset_0()
                    .bg(tokens.scrim.opacity(scrim_alpha))
                    .when(opening, |el| {
                        el.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            let _ = weak_scrim.update(cx, |host, cx| {
                                host.request_close(window, cx);
                            });
                        })
                    }),
            )
            .child(
                div()
                    .relative()
                    .h_full()
                    .flex_none()
                    .when(slide_margin_right.abs() >= 0.05, |el| {
                        el.mr(px(slide_margin_right))
                    })
                    .occlude()
                    .child(sheet),
            )
            .into_any_element()
    }
}

/// Generic confirmation dialog host retaining no feature-specific enums or state.
pub struct ConfirmDialogHost {
    dialog_state: Entity<DialogState>,
    active: Option<ConfirmDialogSpec>,
}

impl ConfirmDialogHost {
    /// Creates a closed [`ConfirmDialogHost`].
    pub fn new(cx: &mut Context<Self>) -> Self {
        let dialog_state = cx.new(DialogState::new);
        Self {
            dialog_state,
            active: None,
        }
    }

    /// Opens the confirmation dialog described by `spec`.
    pub fn open(&mut self, spec: ConfirmDialogSpec, window: &mut Window, cx: &mut Context<Self>) {
        self.active = Some(spec);
        self.dialog_state.update(cx, |state, cx| {
            state.open(window, cx);
        });
        cx.notify();
    }

    /// Programmatically closes the active confirmation dialog.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog_state.update(cx, |state, cx| {
            state.close(window, cx);
        });
        self.active = None;
        cx.notify();
    }

    /// Returns `true` when a confirmation dialog is currently open.
    pub fn is_open(&self, cx: &App) -> bool {
        self.active.is_some() && self.dialog_state.read(cx).is_open()
    }
}

impl Render for ConfirmDialogHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(spec) = self.active.as_ref() else {
            return div().into_any_element();
        };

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
        .description(spec.description.clone())
        .cancel_label(spec.cancel_label.clone())
        .confirm_tone(tone)
        .on_confirm(spec.confirm_label.clone(), move |window, cx| {
            on_confirm(window, cx);
        })
        .on_closed(move |_, _, cx| {
            let _ = weak.update(cx, |host, cx| {
                host.active = None;
                cx.notify();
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
pub struct ModalDialogHost {
    dialog_state: Entity<DialogState>,
    active: Option<ModalDialogSpec>,
}

impl ModalDialogHost {
    /// Creates a closed [`ModalDialogHost`].
    pub fn new(cx: &mut Context<Self>) -> Self {
        let dialog_state = cx.new(DialogState::new);
        Self {
            dialog_state,
            active: None,
        }
    }

    /// Opens the modal dialog displaying `spec`.
    pub fn open(&mut self, spec: ModalDialogSpec, window: &mut Window, cx: &mut Context<Self>) {
        self.active = Some(spec);
        self.dialog_state.update(cx, |state, cx| {
            state.open(window, cx);
        });
        cx.notify();
    }

    /// Programmatically closes the active modal dialog and drops its view.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog_state.update(cx, |state, cx| {
            state.close(window, cx);
        });
        self.active = None;
        cx.notify();
    }

    /// Returns `true` when a modal dialog is currently open.
    pub fn is_open(&self, cx: &App) -> bool {
        self.active.is_some() && self.dialog_state.read(cx).is_open()
    }
}

impl Render for ModalDialogHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(spec) = self.active.as_ref() else {
            return div().into_any_element();
        };

        let weak = cx.weak_entity();
        let width = spec.width.unwrap_or(px(560.0));
        Dialog::unstructured("verve-modal-dialog", &self.dialog_state, spec.title.clone())
            .width(width)
            .body(spec.view.clone())
            .on_closed(move |_, _, cx| {
                let _ = weak.update(cx, |host, cx| {
                    host.active = None;
                    cx.notify();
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
        }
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
        let shell_close = self.clone();
        self.open_confirm(
            ConfirmDialogSpec::new(
                rust_i18n::t!("common.unsaved_changes.title").into_owned(),
                rust_i18n::t!("common.unsaved_changes.description").into_owned(),
                rust_i18n::t!("common.unsaved_changes.discard").into_owned(),
                move |window, cx| {
                    shell_close.close_sheet(window, cx);
                },
            )
            .destructive(true),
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
}
