//! Desktop application binary entrypoint for Verve.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    verve_app::bootstrap::run_desktop_app();
}
