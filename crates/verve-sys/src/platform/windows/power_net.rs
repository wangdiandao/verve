//! Windows sleep/wake (`WM_POWERBROADCAST`), session-end (`WM_QUERYENDSESSION` / `WM_ENDSESSION`),
//! and network interface change (`NotifyIpInterfaceChange`) listener.
//!
//! Uses a hidden top-level overlapped window (NOT `HWND_MESSAGE`) because Windows does not deliver
//! system broadcast messages such as `WM_POWERBROADCAST` or `WM_QUERYENDSESSION` to message-only
//! windows.

use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, NO_ERROR, WPARAM};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, NotifyIpInterfaceChange,
};
use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SetWindowLongPtrW,
    TranslateMessage, WM_CLOSE, WM_DESTROY, WM_ENDSESSION, WM_POWERBROADCAST, WM_QUERYENDSESSION,
    WNDCLASSW, WS_OVERLAPPED,
};

use crate::{OsEvent, OsEventBus, SysError};

const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const WAKE_DEBOUNCE: Duration = Duration::from_millis(1_000);
const NET_CHANGE_DEBOUNCE: Duration = Duration::from_millis(500);
const SESSION_END_DEBOUNCE: Duration = Duration::from_secs(2);

const POWER_NET_WINDOW_CLASS: &str = "VervePowerNetMonitorWindow";
static REGISTER_CLASS: Once = Once::new();

struct ListenerContext {
    bus: OsEventBus,
    last_wake: Mutex<Option<Instant>>,
    last_net_change: Mutex<Option<Instant>>,
    last_session_end: Mutex<Option<Instant>>,
}

impl ListenerContext {
    fn emit_wake(&self) {
        let now = Instant::now();
        let mut guard = self.last_wake.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_some_and(|prev| now.duration_since(prev) < WAKE_DEBOUNCE) {
            return;
        }
        *guard = Some(now);
        drop(guard);
        self.bus.emit(OsEvent::WakeUp);
    }

    fn emit_network_changed(&self) {
        let now = Instant::now();
        let mut guard = self
            .last_net_change
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if guard.is_some_and(|prev| now.duration_since(prev) < NET_CHANGE_DEBOUNCE) {
            return;
        }
        *guard = Some(now);
        drop(guard);
        self.bus.emit(OsEvent::NetworkChanged);
    }

    fn emit_session_ending(&self) {
        let now = Instant::now();
        let mut guard = self
            .last_session_end
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if guard.is_some_and(|prev| now.duration_since(prev) < SESSION_END_DEBOUNCE) {
            return;
        }
        *guard = Some(now);
        drop(guard);
        self.bus.emit(OsEvent::SessionEnding);
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Helper reading the `ListenerContext` pointer stored in `GWLP_USERDATA`.
///
/// SAFETY: `hwnd` must be our monitor window whose `GWLP_USERDATA` points to a live `ListenerContext`.
unsafe fn with_listener_context(hwnd: HWND, f: impl FnOnce(&ListenerContext)) {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ListenerContext;
    if !ptr.is_null() {
        let ctx = unsafe { &*ptr };
        f(ctx);
    }
}

unsafe extern "system" fn power_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_POWERBROADCAST => {
            if wparam == PBT_APMRESUMEAUTOMATIC || wparam == PBT_APMRESUMESUSPEND {
                // SAFETY: `GWLP_USERDATA` holds a valid `*const ListenerContext` while the window lives.
                unsafe { with_listener_context(hwnd, ListenerContext::emit_wake) };
            }
            1
        }
        WM_QUERYENDSESSION => {
            // Signal session ending so Verve can restore OS proxy settings promptly,
            // and return TRUE (`1`) so Windows shutdown/logoff is never blocked.
            // SAFETY: `GWLP_USERDATA` holds a valid `*const ListenerContext` while the window lives.
            unsafe { with_listener_context(hwnd, ListenerContext::emit_session_ending) };
            1
        }
        WM_ENDSESSION => {
            if wparam != 0 {
                // SAFETY: `GWLP_USERDATA` holds a valid `*const ListenerContext` while the window lives.
                unsafe { with_listener_context(hwnd, ListenerContext::emit_session_ending) };
            }
            0
        }
        WM_CLOSE => {
            // SAFETY: Destroying our own hidden top-level window triggers `WM_DESTROY`.
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            // SAFETY: Exits `GetMessageW` cleanly on the worker thread.
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn ip_interface_change_callback(
    caller_context: *const c_void,
    _row: *const MIB_IPINTERFACE_ROW,
    _notification_type: MIB_NOTIFICATION_TYPE,
) {
    if caller_context.is_null() {
        return;
    }
    // SAFETY: `caller_context` is an `Arc<ListenerContext>` pointer kept alive until after
    // `CancelMibChangeNotify2` completes on shutdown.
    let ctx = unsafe { &*(caller_context.cast::<ListenerContext>()) };
    ctx.emit_network_changed();
}

pub(crate) struct PlatformPowerNetMonitor {
    hwnd_raw: isize,
    active: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl PlatformPowerNetMonitor {
    pub(crate) fn start(bus: OsEventBus) -> Result<Self, SysError> {
        let active = Arc::new(AtomicBool::new(false));
        let active_worker = Arc::clone(&active);
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<isize, SysError>>(1);

        let worker = std::thread::Builder::new()
            .name("verve-power-net-win32".into())
            .spawn(move || {
                let class_wide = wide_null(POWER_NET_WINDOW_CLASS);
                // SAFETY: `GetModuleHandleW(null)` returns the current executable module handle.
                let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };

                REGISTER_CLASS.call_once(|| {
                    let mut wc: WNDCLASSW = unsafe { std::mem::zeroed() };
                    wc.lpfnWndProc = Some(power_wnd_proc);
                    wc.hInstance = hinstance;
                    wc.lpszClassName = class_wide.as_ptr();
                    // SAFETY: Registers the hidden top-level window class once per process.
                    unsafe { RegisterClassW(&raw const wc) };
                });

                // Create an invisible top-level overlapped window (NOT `HWND_MESSAGE`) so Windows
                // delivers broadcast messages (`WM_POWERBROADCAST`, `WM_QUERYENDSESSION`, `WM_ENDSESSION`).
                // SAFETY: Valid class name, zero dimensions, invisible `WS_OVERLAPPED`, null parent.
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class_wide.as_ptr(),
                        class_wide.as_ptr(),
                        WS_OVERLAPPED,
                        0,
                        0,
                        0,
                        0,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        hinstance,
                        std::ptr::null(),
                    )
                };
                if hwnd.is_null() {
                    let _ = init_tx.send(Err(SysError::Io(std::io::Error::last_os_error())));
                    return;
                }

                let ctx = Arc::new(ListenerContext {
                    bus,
                    last_wake: Mutex::new(None),
                    last_net_change: Mutex::new(None),
                    last_session_end: Mutex::new(None),
                });
                let ctx_ptr = Arc::as_ptr(&ctx);

                // SAFETY: Stores a pointer to `ctx` (which lives until after window destruction
                // and `CancelMibChangeNotify2` below).
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
                }

                let mut notify_handle: HANDLE = std::ptr::null_mut();
                // SAFETY: Registers an OS IP interface change callback; we cancel it before
                // dropping `ctx` so the callback can never observe a dangling pointer.
                let notify_status = unsafe {
                    NotifyIpInterfaceChange(
                        AF_UNSPEC,
                        Some(ip_interface_change_callback),
                        ctx_ptr.cast(),
                        false,
                        &raw mut notify_handle,
                    )
                };
                if notify_status != NO_ERROR {
                    tracing::warn!(
                        error_code = notify_status,
                        "NotifyIpInterfaceChange failed; network-change events disabled"
                    );
                    notify_handle = std::ptr::null_mut();
                }

                active_worker.store(true, Ordering::SeqCst);
                let _ = init_tx.send(Ok(hwnd as isize));

                let mut msg: MSG = unsafe { std::mem::zeroed() };
                // SAFETY: Standard Win32 message loop for the hidden top-level window.
                while unsafe { GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                    unsafe {
                        TranslateMessage(&raw const msg);
                        DispatchMessageW(&raw const msg);
                    }
                }

                if !notify_handle.is_null() {
                    // SAFETY: `CancelMibChangeNotify2` blocks until any in-flight callback returns.
                    unsafe {
                        CancelMibChangeNotify2(notify_handle);
                    }
                }
                // SAFETY: Clear `GWLP_USERDATA` and destroy `hwnd` before dropping `ctx` in case
                // `GetMessageW` exited via `-1` or an external `WM_QUIT` rather than `WM_CLOSE`.
                // Both calls are harmless no-ops if `WM_CLOSE` already destroyed the window.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    DestroyWindow(hwnd);
                }
                active_worker.store(false, Ordering::SeqCst);
                drop(ctx);
            })?;

        let hwnd_raw = init_rx.recv().map_err(|_| {
            SysError::Io(std::io::Error::other(
                "power/network monitor thread exited before initialization",
            ))
        })??;

        Ok(Self {
            hwnd_raw,
            active,
            worker: Some(worker),
        })
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    pub(crate) fn shutdown(&mut self) {
        if self.hwnd_raw != 0 {
            let hwnd = self.hwnd_raw as HWND;
            self.hwnd_raw = 0;
            // SAFETY: Posting `WM_CLOSE` to our hidden window unwinds `GetMessageW`.
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
        if let Some(worker) = self.worker.take()
            && std::thread::current().id() != worker.thread().id()
        {
            let _ = worker.join();
        }
        self.active.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    use super::*;

    #[tokio::test]
    async fn synthetic_power_broadcast_emits_wakeup_event_with_debounce() {
        let bus = OsEventBus::default();
        let mut rx = bus.subscribe();
        let mut monitor = PlatformPowerNetMonitor::start(bus).expect("start monitor");
        assert!(monitor.is_active());

        let hwnd = monitor.hwnd_raw as HWND;
        // SAFETY: Posting synthetic WM_POWERBROADCAST to our own test hidden top-level window.
        unsafe {
            PostMessageW(hwnd, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC, 0);
            // Second immediate broadcast should be debounced.
            PostMessageW(hwnd, WM_POWERBROADCAST, PBT_APMRESUMESUSPEND, 0);
        }

        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("WakeUp event should arrive")
            .expect("channel stays open");
        assert_eq!(ev, OsEvent::WakeUp);

        // Confirm second immediate event was debounced.
        assert!(
            tokio::time::timeout(Duration::from_millis(120), rx.recv())
                .await
                .is_err()
        );

        monitor.shutdown();
        assert!(!monitor.is_active());
    }

    #[tokio::test]
    async fn synthetic_query_end_session_returns_true_and_emits_session_ending() {
        let bus = OsEventBus::default();
        let mut rx = bus.subscribe();
        let mut monitor = PlatformPowerNetMonitor::start(bus).expect("start monitor");
        let hwnd = monitor.hwnd_raw as HWND;

        // SAFETY: Sending synthetic WM_QUERYENDSESSION to our own test hidden window.
        let reply = unsafe { SendMessageW(hwnd, WM_QUERYENDSESSION, 0, 0) };
        assert_eq!(reply, 1, "WM_QUERYENDSESSION must return TRUE (1)");

        // Subsequent WM_ENDSESSION(TRUE) within debounce window should not duplicate.
        let end_reply = unsafe { SendMessageW(hwnd, WM_ENDSESSION, 1, 0) };
        assert_eq!(end_reply, 0);

        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("SessionEnding event should arrive")
            .expect("channel stays open");
        assert_eq!(ev, OsEvent::SessionEnding);

        assert!(
            tokio::time::timeout(Duration::from_millis(120), rx.recv())
                .await
                .is_err(),
            "back-to-back WM_QUERYENDSESSION + WM_ENDSESSION should be debounced"
        );

        monitor.shutdown();
    }
}
