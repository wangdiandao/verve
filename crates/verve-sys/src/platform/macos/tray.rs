//! Native macOS status bar tray adapter (NSStatusItem on main thread).

use std::thread::ThreadId;

use tokio::sync::mpsc;

use crate::SysError;
use crate::platform::tray_icon_shared::{TrayObjects, build_tray_objects, install_global_handlers};
use crate::tray::{TrayAction, TrayBackend, TrayDynamicMenu, TrayMenuState, TrayRichAction};

/// Native macOS status bar tray adapter. Must be created and updated on the main thread.
pub struct NativeTray {
    objects: TrayObjects,
    owner_thread: ThreadId,
}

// SAFETY: Runtime checks enforce all access/mutation occurs only on `owner_thread` (main thread).
unsafe impl Send for NativeTray {}

impl std::fmt::Debug for NativeTray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeTray")
            .field("owner_thread", &self.owner_thread)
            .finish_non_exhaustive()
    }
}

impl NativeTray {
    /// Creates the macOS status item tray. Must be invoked on the main thread.
    pub fn new(action_tx: mpsc::UnboundedSender<TrayAction>) -> Result<Self, SysError> {
        install_global_handlers(action_tx, None);
        let objects = build_tray_objects()?;
        Ok(Self {
            objects,
            owner_thread: std::thread::current().id(),
        })
    }

    /// Creates the macOS status item tray emitting both legacy and rich dynamic menu actions.
    pub fn new_with_rich_actions(
        action_tx: mpsc::UnboundedSender<TrayAction>,
        rich_tx: mpsc::UnboundedSender<TrayRichAction>,
    ) -> Result<Self, SysError> {
        install_global_handlers(action_tx, Some(rich_tx));
        let objects = build_tray_objects()?;
        Ok(Self {
            objects,
            owner_thread: std::thread::current().id(),
        })
    }
}

impl TrayBackend for NativeTray {
    fn update_state(&mut self, state: &TrayMenuState) -> Result<(), SysError> {
        if std::thread::current().id() != self.owner_thread {
            return Err(SysError::Tray(
                "macOS NativeTray must be updated from its main owner thread".into(),
            ));
        }
        self.objects.apply_state(state)
    }

    fn update_dynamic_menu(&mut self, menu: &TrayDynamicMenu) -> Result<(), SysError> {
        if std::thread::current().id() != self.owner_thread {
            return Err(SysError::Tray(
                "macOS NativeTray must be updated from its main owner thread".into(),
            ));
        }
        self.objects.apply_dynamic_menu(menu)
    }

    fn update_tooltip_detail(&mut self, detail: &str) -> Result<(), SysError> {
        if std::thread::current().id() != self.owner_thread {
            return Err(SysError::Tray(
                "macOS NativeTray must be updated from its main owner thread".into(),
            ));
        }
        self.objects.apply_tooltip_detail(detail);
        Ok(())
    }
}
