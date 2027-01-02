//! In-app GPUI keyboard actions and keybindings for [`crate::shell::AppShell`].
//!
//! Binds `Ctrl+1`..`Ctrl+5` for top-level route navigation, `Ctrl+B` for toggling compact
//! top navigation bar mode, and `Ctrl+K` (`Cmd+K` on macOS) for opening the command palette.
//! All bindings are scoped to `VerveShell && !Input && !HotkeyRecorder` so they never interfere
//! with text inputs, the YAML/JS code editor, or the live global hotkey recorder.

use gpui::{App, Global, KeyBinding};

/// Key context attached to the root [`crate::shell::AppShell`] container.
pub const SHELL_KEY_CONTEXT: &str = "VerveShell";

/// Key context attached to the active global hotkey recorder so shell shortcuts do not
/// intercept keystrokes while the user is recording a new global hotkey.
pub const HOTKEY_RECORDER_KEY_CONTEXT: &str = "HotkeyRecorder";

const SHELL_SHORTCUT_PREDICATE: &str = "VerveShell && !Input && !HotkeyRecorder";

gpui::actions!(
    verve_shell,
    [
        /// Navigate to the Overview route (`Ctrl+1`).
        NavigateOverview,
        /// Navigate to the Proxies route (`Ctrl+2`).
        NavigateProxies,
        /// Navigate to the Profiles route (`Ctrl+3`).
        NavigateProfiles,
        /// Open the local YAML import sheet from Overview.
        OpenLocalProfile,
        /// Navigate to the Activity route (`Ctrl+4`).
        NavigateActivity,
        /// Navigate to the Settings route (`Ctrl+5`).
        NavigateSettings,
        /// Toggle navigation sidebar collapse (`Ctrl+B`).
        ToggleSidebar,
        /// Open or toggle the shell command palette (`Ctrl+K` / `Cmd+K`).
        OpenCommandPalette,
    ]
);

struct ShellShortcutsBound;

impl Global for ShellShortcutsBound {}

/// Registers Verve's in-app shell keybindings once per [`App`] instance.
pub fn bind_shell_shortcuts(cx: &mut App) {
    if cx.has_global::<ShellShortcutsBound>() {
        return;
    }
    cx.set_global(ShellShortcutsBound);

    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut bindings = vec![
        KeyBinding::new("ctrl-1", NavigateOverview, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("ctrl-2", NavigateProxies, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("ctrl-3", NavigateProfiles, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("ctrl-4", NavigateActivity, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("ctrl-5", NavigateSettings, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("ctrl-b", ToggleSidebar, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("ctrl-k", OpenCommandPalette, Some(SHELL_SHORTCUT_PREDICATE)),
    ];

    #[cfg(target_os = "macos")]
    bindings.extend([
        KeyBinding::new("cmd-1", NavigateOverview, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("cmd-2", NavigateProxies, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("cmd-3", NavigateProfiles, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("cmd-4", NavigateActivity, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("cmd-5", NavigateSettings, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("cmd-b", ToggleSidebar, Some(SHELL_SHORTCUT_PREDICATE)),
        KeyBinding::new("cmd-k", OpenCommandPalette, Some(SHELL_SHORTCUT_PREDICATE)),
    ]);

    cx.bind_keys(bindings);
}
