//! Native Windows system tray adapter using `windows-sys`, a hidden message-only HWND
//! (avoiding `PostThreadMessageW` modal-menu drops), and bounded shutdown join.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Condvar, Mutex, Once};
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, TranslateMessage,
    WM_APP, WM_CANCELMODE, WM_CLOSE, WM_DESTROY, WNDCLASSW,
};

use crate::SysError;
use crate::platform::tray_icon_shared::{build_tray_objects, install_global_handlers};
use crate::tray::{TrayAction, TrayBackend, TrayDynamicMenu, TrayMenuState, TrayRichAction};

const WM_APP_UPDATE: u32 = WM_APP + 1;
const WM_APP_QUIT: u32 = WM_APP + 2;
const TRAY_WINDOW_CLASS: &str = "VerveTrayControlWindow";
const DROP_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Backoff delays between transient Windows tray creation retries while Explorer's taskbar
/// notification area finishes initializing during cold boot (`5` retries, `5.75 s` total).
const TRAY_CREATE_RETRY_DELAYS: &[Duration] = &[
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(2),
];

fn build_tray_with_retries<T, F, S>(
    delays: &[Duration],
    mut build: F,
    mut sleep: S,
) -> Result<T, SysError>
where
    F: FnMut() -> Result<T, SysError>,
    S: FnMut(Duration),
{
    let mut attempt = 0usize;
    loop {
        match build() {
            Ok(objects) => {
                if attempt > 0 {
                    tracing::info!(
                        attempts = attempt + 1,
                        "Windows system tray icon registered after transient retry"
                    );
                }
                return Ok(objects);
            }
            Err(err) => {
                if let Some(&delay) = delays.get(attempt) {
                    tracing::warn!(
                        attempt = attempt + 1,
                        max_attempts = delays.len() + 1,
                        delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                        error = %err,
                        "Windows tray icon creation failed transiently; retrying"
                    );
                    sleep(delay);
                    attempt += 1;
                } else {
                    return Err(err);
                }
            }
        }
    }
}

static REGISTER_TRAY_CLASS: Once = Once::new();

enum PendingUpdate {
    State(TrayMenuState),
    Dynamic(TrayDynamicMenu),
    TooltipDetail(String),
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

unsafe extern "system" fn tray_control_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLOSE => {
            // SAFETY: Destroying our own hidden control HWND triggers `WM_DESTROY`.
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            // SAFETY: Terminates the tray thread's `GetMessageW` loop cleanly.
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Native Windows system tray adapter backed by a dedicated Win32 message-pump thread
/// with a hidden message-only HWND so updates and shutdown signals are never lost during
/// modal context menu loops.
pub struct NativeTray {
    hwnd_raw: isize,
    pending: Arc<Mutex<VecDeque<PendingUpdate>>>,
    exited: Arc<(Mutex<bool>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for NativeTray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeTray")
            .field("hwnd", &self.hwnd_raw)
            .finish_non_exhaustive()
    }
}

impl NativeTray {
    /// Creates and registers a native Windows system tray icon and menu.
    pub fn new(action_tx: mpsc::UnboundedSender<TrayAction>) -> Result<Self, SysError> {
        Self::new_inner(action_tx, None)
    }

    /// Creates a native Windows system tray emitting both legacy [`TrayAction`] and rich
    /// [`TrayRichAction`] (profiles submenu, primary outbound submenu, restart kernel).
    pub fn new_with_rich_actions(
        action_tx: mpsc::UnboundedSender<TrayAction>,
        rich_tx: mpsc::UnboundedSender<TrayRichAction>,
    ) -> Result<Self, SysError> {
        Self::new_inner(action_tx, Some(rich_tx))
    }

    fn new_inner(
        action_tx: mpsc::UnboundedSender<TrayAction>,
        rich_tx: Option<mpsc::UnboundedSender<TrayRichAction>>,
    ) -> Result<Self, SysError> {
        install_global_handlers(action_tx, rich_tx);
        let pending = Arc::new(Mutex::new(VecDeque::new()));
        let pending_worker = Arc::clone(&pending);
        let exited = Arc::new((Mutex::new(false), Condvar::new()));
        let exited_worker = Arc::clone(&exited);
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<isize, SysError>>(1);

        let worker = std::thread::Builder::new()
            .name("verve-tray-win32".into())
            .spawn(move || {
                struct ExitSignal(Arc<(Mutex<bool>, Condvar)>);
                impl Drop for ExitSignal {
                    fn drop(&mut self) {
                        let (lock, cv) = &*self.0;
                        *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
                        cv.notify_all();
                    }
                }
                let _exit_signal = ExitSignal(exited_worker);

                let class_wide = wide_null(TRAY_WINDOW_CLASS);
                // SAFETY: `GetModuleHandleW(null)` returns the current executable HINSTANCE.
                let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
                REGISTER_TRAY_CLASS.call_once(|| {
                    let mut wc: WNDCLASSW = unsafe { std::mem::zeroed() };
                    wc.lpfnWndProc = Some(tray_control_wnd_proc);
                    wc.hInstance = hinstance;
                    wc.lpszClassName = class_wide.as_ptr();
                    // SAFETY: Registers the tray control window class once per process.
                    unsafe { RegisterClassW(&raw const wc) };
                });

                // SAFETY: Creates a hidden message-only HWND (`HWND_MESSAGE`) owned by this thread.
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class_wide.as_ptr(),
                        class_wide.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        std::ptr::null_mut(),
                        hinstance,
                        std::ptr::null(),
                    )
                };
                if hwnd.is_null() {
                    let _ = init_tx.send(Err(SysError::Io(std::io::Error::last_os_error())));
                    return;
                }

                let mut objects = match build_tray_with_retries(
                    TRAY_CREATE_RETRY_DELAYS,
                    build_tray_objects,
                    std::thread::sleep,
                ) {
                    Ok(obj) => {
                        let _ = init_tx.send(Ok(hwnd as isize));
                        obj
                    }
                    Err(err) => {
                        // SAFETY: Clean up our control HWND on startup error.
                        unsafe { DestroyWindow(hwnd) };
                        let _ = init_tx.send(Err(err));
                        return;
                    }
                };

                let taskbar_created_msg = {
                    let msg_name = wide_null("TaskbarCreated");
                    // SAFETY: `msg_name` is a NUL-terminated UTF-16 string.
                    unsafe { RegisterWindowMessageW(msg_name.as_ptr()) }
                };

                let mut msg: MSG = unsafe { std::mem::zeroed() };
                // SAFETY: Standard Win32 message loop using `windows-sys`.
                while unsafe { GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                    if msg.message == WM_APP_QUIT {
                        unsafe { DestroyWindow(hwnd) };
                        break;
                    }
                    if msg.message == WM_APP_UPDATE {
                        let drained: Vec<PendingUpdate> = {
                            let mut guard = pending_worker
                                .lock()
                                .unwrap_or_else(|p| p.into_inner());
                            guard.drain(..).collect()
                        };
                        let mut latest_state: Option<TrayMenuState> = None;
                        let mut latest_dynamic: Option<TrayDynamicMenu> = None;
                        let mut latest_detail: Option<String> = None;
                        for update in drained {
                            match update {
                                PendingUpdate::State(s) => latest_state = Some(s),
                                PendingUpdate::Dynamic(d) => latest_dynamic = Some(d),
                                PendingUpdate::TooltipDetail(t) => latest_detail = Some(t),
                            }
                        }
                        if let Some(state) = latest_state
                            && let Err(err) = objects.apply_state(&state)
                        {
                            tracing::warn!(error = %err, "failed to update Windows tray state");
                        }
                        if let Some(dynamic) = latest_dynamic
                            && let Err(err) = objects.apply_dynamic_menu(&dynamic)
                        {
                            tracing::warn!(error = %err, "failed to update Windows tray dynamic menu");
                        }
                        if let Some(detail) = latest_detail {
                            objects.apply_tooltip_detail(&detail);
                        }
                        continue;
                    }
                    unsafe {
                        TranslateMessage(&raw const msg);
                        DispatchMessageW(&raw const msg);
                    }
                    if taskbar_created_msg != 0 && msg.message == taskbar_created_msg {
                        // Explorer restarted and recreated the taskbar: re-apply our latest
                        // desired icon state, menu, and tooltip after `tray-icon` re-registers.
                        objects.reapply_after_taskbar_created();
                    }
                }
            })?;

        let hwnd_raw = init_rx
            .recv()
            .map_err(|_| SysError::Tray("tray thread terminated before initialization".into()))??;

        Ok(Self {
            hwnd_raw,
            pending,
            exited,
            worker: Some(worker),
        })
    }

    fn enqueue(&self, update: PendingUpdate) -> Result<(), SysError> {
        {
            let mut guard = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            guard.push_back(update);
        }
        // SAFETY: Posting `WM_APP_UPDATE` to our live hidden message-only HWND.
        let ok = unsafe { PostMessageW(self.hwnd_raw as HWND, WM_APP_UPDATE, 0, 0) };
        if ok == 0 {
            return Err(SysError::Io(std::io::Error::last_os_error()));
        }
        Ok(())
    }
}

impl TrayBackend for NativeTray {
    fn update_state(&mut self, state: &TrayMenuState) -> Result<(), SysError> {
        self.enqueue(PendingUpdate::State(state.clone()))
    }

    fn update_dynamic_menu(&mut self, menu: &TrayDynamicMenu) -> Result<(), SysError> {
        self.enqueue(PendingUpdate::Dynamic(menu.clone()))
    }

    fn update_tooltip_detail(&mut self, detail: &str) -> Result<(), SysError> {
        self.enqueue(PendingUpdate::TooltipDetail(detail.to_owned()))
    }
}

impl Drop for NativeTray {
    fn drop(&mut self) {
        if self.hwnd_raw != 0 {
            let hwnd = self.hwnd_raw as HWND;
            self.hwnd_raw = 0;
            // SAFETY: Posting `WM_CANCELMODE` dismisses any open modal popup menu before
            // `WM_APP_QUIT` and `WM_CLOSE` unwind the Win32 message loop cleanly.
            unsafe {
                PostMessageW(hwnd, WM_CANCELMODE, 0, 0);
                PostMessageW(hwnd, WM_APP_QUIT, 0, 0);
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }

        if let Some(worker) = self.worker.take()
            && std::thread::current().id() != worker.thread().id()
        {
            let (lock, cv) = &*self.exited;
            let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
            let (done, _) = cv
                .wait_timeout_while(guard, DROP_JOIN_TIMEOUT, |finished| !*finished)
                .unwrap_or_else(|p| p.into_inner());
            if *done {
                let _ = worker.join();
            } else {
                tracing::warn!(
                    "Windows tray worker did not exit within {:?}; detaching to avoid shutdown deadlock",
                    DROP_JOIN_TIMEOUT
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_creation_retries_recover_from_transient_explorer_not_ready() {
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        let value = build_tray_with_retries(
            TRAY_CREATE_RETRY_DELAYS,
            || {
                attempts += 1;
                if attempts <= 3 {
                    Err(SysError::Tray("Shell_NotifyIconW failed".into()))
                } else {
                    Ok(42usize)
                }
            },
            |d| sleeps.push(d),
        )
        .expect("should recover on 4th attempt");

        assert_eq!(value, 42);
        assert_eq!(attempts, 4);
        assert_eq!(sleeps, TRAY_CREATE_RETRY_DELAYS[..3]);
    }

    #[test]
    fn tray_creation_retries_bound_backoff_and_return_final_error() {
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        let err = build_tray_with_retries::<(), _, _>(
            TRAY_CREATE_RETRY_DELAYS,
            || {
                attempts += 1;
                Err(SysError::Tray(format!("attempt {attempts} failed")))
            },
            |d| sleeps.push(d),
        )
        .expect_err("should fail after all retries");

        assert_eq!(attempts, TRAY_CREATE_RETRY_DELAYS.len() + 1);
        assert_eq!(sleeps, TRAY_CREATE_RETRY_DELAYS);
        assert_eq!(
            sleeps.iter().copied().sum::<Duration>(),
            Duration::from_millis(5_750)
        );
        assert!(err.to_string().contains("attempt 6 failed"));
    }
}
