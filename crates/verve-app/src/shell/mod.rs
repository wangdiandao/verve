//! Desktop window shell, declarative navigation, scoped sheet/dialog hosts, OS launcher,
//! and tray controller.

pub mod crash_notice;
pub mod nav;
pub(crate) mod os_open;
pub mod sheet_host;
pub mod shortcuts;
pub mod tray;
pub mod update_dialog;
pub mod window;

pub use crash_notice::{PendingCrashNotice, dismiss_crash_notice, pending_crash_notice};
pub use nav::{
    RouteDescriptor, RouteId, github_icon, route_registry, symbol_icon, symbol_icon_filled,
    symbol_icon_state, symbol_icon_styled,
};
pub use sheet_host::{
    ConfirmCallback, ConfirmDialogHost, ConfirmDialogSpec, ModalDialogHost, ModalDialogSpec,
    NavigateCallback, NavigateProxyGroupCallback, ShellHandle, SideSheetHost, SideSheetSpec,
};
pub use shortcuts::{
    HOTKEY_RECORDER_KEY_CONTEXT, NavigateActivity, NavigateOverview, NavigateProfiles,
    NavigateProxies, NavigateSettings, OpenCommandPalette, OpenLocalProfile, SHELL_KEY_CONTEXT,
    ToggleSidebar, bind_shell_shortcuts,
};
pub use tray::{QuitCallback, TrayController, WindowOpener};
pub use update_dialog::{
    AppQuitHandler, AutoUpdatePromptedVersion, UpdateDialogView, open_update_dialog,
    should_auto_prompt_update, verve_brand_icon,
};
pub use window::{
    AppDataDir, AppShell, default_main_window_options, default_main_window_options_with_size,
    resolve_health_indicator, resolve_runtime_alert_message, resolve_saved_window_size,
};
pub(crate) use window::{
    build_theme_from_settings_with_contrast, effective_contrast, is_dark_window_appearance,
};
