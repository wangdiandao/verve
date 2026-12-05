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
    CommandDispatcher, DomainChanged, TelemetrySource, ToastNotification, UiStore, UiTelemetryLease,
};
pub use i18n::AppLocale;
pub use shell::{
    AppQuitHandler, AppShell, AutoUpdatePromptedVersion, ConfirmCallback, ConfirmDialogHost,
    ConfirmDialogSpec, ModalDialogHost, ModalDialogSpec, NavigateCallback, PendingCrashNotice,
    QuitCallback, RouteDescriptor, RouteId, ShellHandle, SideSheetHost, SideSheetSpec,
    TrayController, UpdateDialogView, WindowOpener, default_main_window_options,
    dismiss_crash_notice, open_update_dialog, pending_crash_notice, route_registry,
    verve_brand_icon,
};
