//! Desktop application composition root (`verve-app` library entrypoint).

#![warn(missing_docs)]

rust_i18n::i18n!("locales", fallback = "en-US");

pub mod bootstrap;
pub mod bridge;
pub mod crash;
pub mod features;
pub mod i18n;
pub mod shell;

pub use bridge::{
    CommandDispatcher, DomainChanged, TelemetrySource, ToastAction, ToastNotification, UiStore,
    UiTelemetryLease,
};
pub use i18n::AppLocale;
pub use shell::{
    AppQuitHandler, AppShell, AutoUpdatePromptedVersion, ConfirmCallback, ConfirmDialogHost,
    ConfirmDialogSpec, HOTKEY_RECORDER_KEY_CONTEXT, ModalDialogHost, ModalDialogSpec,
    NavigateActivity, NavigateCallback, NavigateOverview, NavigateProfiles, NavigateProxies,
    NavigateSettings, PendingCrashNotice, QuitCallback, RouteDescriptor, RouteId,
    SHELL_KEY_CONTEXT, ShellHandle, SideSheetHost, SideSheetSpec, ToggleSidebar, TrayController,
    UpdateDialogView, WindowOpener, bind_shell_shortcuts, default_main_window_options,
    dismiss_crash_notice, open_update_dialog, pending_crash_notice, route_registry,
    verve_brand_icon,
};
