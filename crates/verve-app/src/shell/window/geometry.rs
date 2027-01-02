//! Window sizing and close handling shared with the tray.

use super::{AppShell, TITLE_BAR_HEIGHT_PX};
use crate::bridge::CommandDispatcher;
use crate::shell::sheet_host::SideSheetHost;
use gpui::{App, Bounds, Context, Entity, Global, Window, WindowBounds, WindowOptions, px, size};
use gpui_material::window_chrome::title_bar_window_options_with_height;
use std::path::PathBuf;
use verve_core::config::LocalMachineConfig;

const DEFAULT_WINDOW_WIDTH_PX: f32 = 1080.0;
const DEFAULT_WINDOW_HEIGHT_PX: f32 = 720.0;
const MIN_WINDOW_WIDTH_PX: f32 = 760.0;
const MIN_WINDOW_HEIGHT_PX: f32 = 520.0;
const MAX_WINDOW_WIDTH_PX: f32 = 3840.0;
const MAX_WINDOW_HEIGHT_PX: f32 = 2160.0;
const DISPLAY_FIT_MARGIN_X_PX: f32 = 32.0;
const DISPLAY_FIT_MARGIN_Y_PX: f32 = 64.0;

/// Global application data directory for the desktop shell.
pub struct AppDataDir(pub PathBuf);

impl Global for AppDataDir {}

/// In-memory cache of the most recently closed window size so reopening from the tray
/// preserves user-resized dimensions within the same session.
#[derive(Default)]
pub(crate) struct LastWindowSize(pub(crate) Option<(u32, u32)>);

impl Global for LastWindowSize {}

/// Resolves persisted `(width, height)` from [`LocalMachineConfig`], clamping to safe desktop bounds.
pub fn resolve_saved_window_size(local: &LocalMachineConfig) -> Option<(u32, u32)> {
    match (local.window_width, local.window_height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((
            (w as f32).clamp(MIN_WINDOW_WIDTH_PX, MAX_WINDOW_WIDTH_PX) as u32,
            (h as f32).clamp(MIN_WINDOW_HEIGHT_PX, MAX_WINDOW_HEIGHT_PX) as u32,
        )),
        _ => None,
    }
}

/// Clamps logical `(width, height)` to fit within `display_bounds` (leaving a small margin for
/// OS taskbars/docks) while respecting `MIN_WINDOW_WIDTH_PX` / `MIN_WINDOW_HEIGHT_PX`.
pub fn clamp_window_size_to_display(
    width: f32,
    height: f32,
    display_bounds: Option<Bounds<gpui::Pixels>>,
) -> (f32, f32) {
    let (max_w, max_h) = match display_bounds {
        Some(bounds) => {
            let disp_w = f32::from(bounds.size.width);
            let disp_h = f32::from(bounds.size.height);
            let fit_w = if disp_w.is_finite() && disp_w > 0.0 {
                (disp_w - DISPLAY_FIT_MARGIN_X_PX).clamp(MIN_WINDOW_WIDTH_PX, MAX_WINDOW_WIDTH_PX)
            } else {
                MAX_WINDOW_WIDTH_PX
            };
            let fit_h = if disp_h.is_finite() && disp_h > 0.0 {
                (disp_h - DISPLAY_FIT_MARGIN_Y_PX).clamp(MIN_WINDOW_HEIGHT_PX, MAX_WINDOW_HEIGHT_PX)
            } else {
                MAX_WINDOW_HEIGHT_PX
            };
            (fit_w, fit_h)
        }
        None => (MAX_WINDOW_WIDTH_PX, MAX_WINDOW_HEIGHT_PX),
    };
    (
        width.clamp(MIN_WINDOW_WIDTH_PX, max_w),
        height.clamp(MIN_WINDOW_HEIGHT_PX, max_h),
    )
}

/// Persists the current windowed (restore) geometry of `window` both into the in-memory
/// [`LastWindowSize`] global and `local.toml` via `commands`.
pub(crate) fn persist_window_geometry(window: &Window, commands: &CommandDispatcher, cx: &mut App) {
    let restore = window.window_bounds().get_bounds().size;
    let width = f32::from(restore.width).round().max(MIN_WINDOW_WIDTH_PX) as u32;
    let height = f32::from(restore.height).round().max(MIN_WINDOW_HEIGHT_PX) as u32;
    if width >= MIN_WINDOW_WIDTH_PX as u32 && height >= MIN_WINDOW_HEIGHT_PX as u32 {
        cx.set_global(LastWindowSize(Some((width, height))));
        commands.set_window_geometry(width, height);
    }
}

/// Returns [`WindowOptions`] configured for Verve's 56px client-drawn top navigation bar,
/// optionally restoring persisted logical window dimensions clamped to the active/primary display.
pub fn default_main_window_options_with_size(
    cx: &App,
    saved_size: Option<(u32, u32)>,
) -> WindowOptions {
    let (raw_w, raw_h) = saved_size
        .map(|(w, h)| (w as f32, h as f32))
        .unwrap_or((DEFAULT_WINDOW_WIDTH_PX, DEFAULT_WINDOW_HEIGHT_PX));
    let display_bounds = cx
        .primary_display()
        .or_else(|| cx.displays().into_iter().next())
        .map(|display| display.bounds());
    let (width, height) = clamp_window_size_to_display(raw_w, raw_h, display_bounds);

    let base = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        window_min_size: Some(size(px(MIN_WINDOW_WIDTH_PX), px(MIN_WINDOW_HEIGHT_PX))),
        app_id: Some("io.github.wangdiandao.verve".into()),
        ..Default::default()
    };

    let mut options = title_bar_window_options_with_height(base, px(TITLE_BAR_HEIGHT_PX));
    if let Some(ref mut titlebar) = options.titlebar {
        titlebar.title = Some("Verve".into());
    }
    options
}

/// Returns default [`WindowOptions`] configured for Verve's 56px client-drawn top navigation bar.
pub fn default_main_window_options(cx: &App) -> WindowOptions {
    let remembered = cx.try_global::<LastWindowSize>().and_then(|g| g.0);
    default_main_window_options_with_size(cx, remembered)
}

pub(super) fn install_close_handler(
    commands: &CommandDispatcher,
    sheet_host: &Entity<SideSheetHost>,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let commands_for_close = commands.clone();
    let sheet_host_for_close = sheet_host.downgrade();
    window.on_window_should_close(cx, move |window, cx| {
        let commands_deferred = commands_for_close.clone();
        let allowed = sheet_host_for_close
            .update(cx, |host, cx| {
                host.request_close_or_defer(
                    move |window, cx| {
                        persist_window_geometry(window, &commands_deferred, cx);
                        window.remove_window();
                    },
                    window,
                    cx,
                )
            })
            .unwrap_or(true);
        if !allowed {
            return false;
        }
        // Persist the restore (windowed) size, not the maximized/fullscreen viewport, so the
        // next launch never opens as a giant "windowed" window.
        persist_window_geometry(window, &commands_for_close, cx);
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clamps_restored_window_size_to_display_bounds_respecting_minimums() {
        let laptop_1080p_150 = Bounds {
            origin: gpui::point(px(0.0), px(0.0)),
            size: size(px(1280.0), px(720.0)),
        };
        let (w, h) = clamp_window_size_to_display(2400.0, 1500.0, Some(laptop_1080p_150));
        assert!(w <= 1280.0 - DISPLAY_FIT_MARGIN_X_PX);
        assert!(h <= 720.0 - DISPLAY_FIT_MARGIN_Y_PX);
        assert!(w >= MIN_WINDOW_WIDTH_PX);
        assert!(h >= MIN_WINDOW_HEIGHT_PX);

        // Smaller than min still respects MIN_WINDOW_WIDTH/HEIGHT.
        let (min_w, min_h) = clamp_window_size_to_display(400.0, 300.0, Some(laptop_1080p_150));
        assert_eq!(min_w, MIN_WINDOW_WIDTH_PX);
        assert_eq!(min_h, MIN_WINDOW_HEIGHT_PX);
    }
}
