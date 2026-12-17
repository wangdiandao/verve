//! Windows sleep/wake (`WM_POWERBROADCAST` + `RegisterSuspendResumeNotification` for S0ix Modern
//! Standby), session-end (`WM_QUERYENDSESSION` / `WM_ENDSESSION` with bounded
//! `ShutdownBlockReasonCreate` wait), and trailing-edge debounced network interface change
//! (`NotifyIpInterfaceChange`) listener.
//!
//! Uses a hidden top-level overlapped window (NOT `HWND_MESSAGE`) because Windows does not deliver
//! system broadcast messages such as `WM_POWERBROADCAST` or `WM_QUERYENDSESSION` to message-only
//! windows.

use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, NO_ERROR, WPARAM};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, ConvertInterfaceLuidToAlias, GetIfEntry2, IF_TYPE_PROP_VIRTUAL,
    IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, MIB_IF_ROW2, MIB_IPINTERFACE_ROW,
    MIB_NOTIFICATION_TYPE, NotifyIpInterfaceChange,
};
use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{
    HPOWERNOTIFY, RegisterSuspendResumeNotification, UnregisterSuspendResumeNotification,
};
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, MSG, PBT_APMSUSPEND, PostMessageW,
    PostQuitMessage, RegisterClassW, SetWindowLongPtrW, TranslateMessage, WM_CLOSE, WM_DESTROY,
    WM_ENDSESSION, WM_POWERBROADCAST, WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPED,
};

use crate::platform::netinfo::{
    PrimaryOutboundFingerprint, discover_primary_outbound_fingerprint, is_virtual_auxiliary_adapter,
};
use crate::{OsEvent, OsEventBus, SysError};

const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const WAKE_DEBOUNCE: Duration = Duration::from_millis(1_000);
/// Trailing-edge debounce delay after the last `NotifyIpInterfaceChange` callback so DHCP/DNS
/// assignment settles before Verve checks proxy/kernel health.
const NET_CHANGE_TRAILING_DEBOUNCE: Duration = Duration::from_millis(800);
const SESSION_END_DEBOUNCE: Duration = Duration::from_secs(2);
/// Hard upper bound to wait inside `WM_ENDSESSION` for WinINET system proxy restoration.
const SESSION_END_ACK_WAIT: Duration = Duration::from_secs(2);
const SHUTDOWN_BLOCK_REASON: &str = "Restoring Windows system proxy settings";

const POWER_NET_WINDOW_CLASS: &str = "VervePowerNetMonitorWindow";
static REGISTER_CLASS: Once = Once::new();

#[derive(Default)]
struct NetDebounceState {
    deadline: Option<Instant>,
    stopped: bool,
}

struct ListenerContext {
    bus: OsEventBus,
    last_wake: Mutex<Option<Instant>>,
    last_session_end: Mutex<Option<Instant>>,
    net_debounce: Arc<(Mutex<NetDebounceState>, Condvar)>,
}

impl ListenerContext {
    fn emit_suspend(&self) {
        // Clear wake debounce so an immediate wake after suspend always emits `OsEvent::WakeUp`.
        *self.last_wake.lock().unwrap_or_else(|p| p.into_inner()) = None;
        tracing::debug!("Windows power suspend (PBT_APMSUSPEND) received");
        self.bus.emit_suspend();
    }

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

    /// Schedules a trailing-edge debounced `OsEvent::NetworkChanged` emission.
    fn schedule_network_changed(&self) {
        let (lock, cv) = &*self.net_debounce;
        let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
        if state.stopped {
            return;
        }
        state.deadline = Some(Instant::now() + NET_CHANGE_TRAILING_DEBOUNCE);
        cv.notify_one();
    }

    /// Handles confirmed session end (`WM_ENDSESSION` with `wparam != 0`), emitting
    /// `OsEvent::SessionEnding` and waiting briefly (with `ShutdownBlockReasonCreate`) so WinINET
    /// proxy restoration completes before Windows terminates the process.
    fn handle_confirmed_session_ending(&self, hwnd: HWND) {
        let now = Instant::now();
        {
            let mut guard = self
                .last_session_end
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if guard.is_some_and(|prev| now.duration_since(prev) < SESSION_END_DEBOUNCE) {
                return;
            }
            *guard = Some(now);
        }

        self.bus.reset_session_end_ack();
        let receivers = self.bus.emit(OsEvent::SessionEnding);
        if receivers == 0 {
            return;
        }

        let reason = wide_null(SHUTDOWN_BLOCK_REASON);
        // SAFETY: `hwnd` is our valid top-level monitor window and `reason` is NUL-terminated UTF-16.
        let blocked = unsafe { ShutdownBlockReasonCreate(hwnd, reason.as_ptr()) } != 0;
        let acked = self.bus.wait_for_session_end_ack(SESSION_END_ACK_WAIT);
        if !acked {
            tracing::debug!(
                timeout_ms = SESSION_END_ACK_WAIT.as_millis(),
                "WM_ENDSESSION wait elapsed before session-end ack; releasing Windows shutdown"
            );
        }
        if blocked {
            // SAFETY: Matches a successful `ShutdownBlockReasonCreate(hwnd, ...)` above.
            unsafe {
                ShutdownBlockReasonDestroy(hwnd);
            }
        }
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn utf16_slice_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&ch| ch == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Returns `true` when `alias` or `description` identifies Verve's own Wintun / Mihomo TUN adapter
/// so toggling TUN does not trigger false `NetworkChanged` storms.
fn is_self_tun_interface(alias: &str, description: &str) -> bool {
    let alias_lc = alias.trim().to_ascii_lowercase();
    let desc_lc = description.trim().to_ascii_lowercase();
    if desc_lc.contains("wintun") {
        return true;
    }
    matches!(
        alias_lc.as_str(),
        "meta" | "verve" | "verve-tun" | "mihomo" | "clash" | "clash-verge" | "utun" | "wintun"
    ) || alias_lc.starts_with("verve-")
        || alias_lc.starts_with("mihomo")
        || alias_lc.starts_with("wintun")
}

/// Returns `true` when `if_type`, `alias`, or `description` identifies a loopback, TUN/VPN, or
/// virtual/auxiliary adapter whose interface notifications should be ignored by the network-change
/// monitor.
fn is_ignored_net_change_interface(if_type: Option<u32>, alias: &str, description: &str) -> bool {
    if matches!(
        if_type,
        Some(IF_TYPE_SOFTWARE_LOOPBACK | IF_TYPE_TUNNEL | IF_TYPE_PROP_VIRTUAL)
    ) {
        return true;
    }
    is_self_tun_interface(alias, description)
        || crate::netinfo::is_tun_like_interface(false, alias, description)
        || is_virtual_auxiliary_adapter(alias, description)
}

/// Inspects an IP interface notification row to determine whether the event originates from a
/// loopback, TUN/VPN, or virtual/auxiliary adapter that cannot represent a physical outbound route
/// change.
///
/// SAFETY: `row` must be null or point to a valid `MIB_IPINTERFACE_ROW` supplied by Win32.
unsafe fn should_ignore_ip_interface_notification(row: *const MIB_IPINTERFACE_ROW) -> bool {
    if row.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `row` is valid.
    let luid = unsafe { (*row).InterfaceLuid };

    // SAFETY: `MIB_IF_ROW2` is a plain Win32 POD struct; zero-initializing before setting
    // `InterfaceLuid` is required by `GetIfEntry2`.
    let mut if_row: MIB_IF_ROW2 = unsafe { std::mem::zeroed() };
    if_row.InterfaceLuid = luid;
    // SAFETY: `if_row` is initialized with `InterfaceLuid`.
    if unsafe { GetIfEntry2(&raw mut if_row) } == NO_ERROR {
        let alias = utf16_slice_to_string(&if_row.Alias);
        let desc = utf16_slice_to_string(&if_row.Description);
        return is_ignored_net_change_interface(Some(if_row.Type), &alias, &desc);
    }

    // Fallback when interface was just removed and `GetIfEntry2` no longer resolves it.
    let mut alias_buf = [0u16; 257];
    // SAFETY: `luid` is valid and `alias_buf` holds its declared length in UTF-16 code units.
    if unsafe {
        ConvertInterfaceLuidToAlias(&raw const luid, alias_buf.as_mut_ptr(), alias_buf.len())
    } == NO_ERROR
    {
        let alias = utf16_slice_to_string(&alias_buf);
        return is_ignored_net_change_interface(None, &alias, "");
    }

    false
}

/// Decides whether a debounced `NotifyIpInterfaceChange` burst represents a genuine primary
/// physical outbound route transition, updating `previous` to `current`.
///
/// - Unchanged fingerprint (DHCP renewal, IPv6 privacy address rotation, link-local RA, or
///   disconnected secondary adapter churn) returns `false`.
/// - Transition to offline (`current.is_empty()`) updates `previous` without emitting so the
///   subsequent reconnect (`empty -> active`) always emits once.
/// - Any change to a new active primary outbound adapter, IPv4/gateway, or IPv6 `/64` prefix/gateway
///   returns `true`.
fn should_emit_network_changed(
    previous: &mut PrimaryOutboundFingerprint,
    current: PrimaryOutboundFingerprint,
) -> bool {
    if current == *previous {
        return false;
    }
    *previous = current;
    !previous.is_empty()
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
            if wparam == PBT_APMSUSPEND as usize {
                // SAFETY: `GWLP_USERDATA` holds a valid `*const ListenerContext` while the window lives.
                unsafe { with_listener_context(hwnd, ListenerContext::emit_suspend) };
            } else if wparam == PBT_APMRESUMEAUTOMATIC || wparam == PBT_APMRESUMESUSPEND {
                // SAFETY: `GWLP_USERDATA` holds a valid `*const ListenerContext` while the window lives.
                unsafe { with_listener_context(hwnd, ListenerContext::emit_wake) };
            }
            1
        }
        WM_QUERYENDSESSION => {
            // Only acknowledge readiness (`TRUE = 1`). Do NOT emit `OsEvent::SessionEnding` or
            // stop the kernel here: if the user or another application cancels shutdown, Verve
            // must remain running undisturbed.
            1
        }
        WM_ENDSESSION => {
            if wparam != 0 {
                // Session end is confirmed. Emit `OsEvent::SessionEnding` and block briefly (<=2s)
                // with `ShutdownBlockReasonCreate` so WinINET proxy restoration finishes cleanly.
                // SAFETY: `GWLP_USERDATA` holds a valid `*const ListenerContext` while the window lives.
                unsafe {
                    with_listener_context(hwnd, |ctx| ctx.handle_confirmed_session_ending(hwnd));
                };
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
    row: *const MIB_IPINTERFACE_ROW,
    _notification_type: MIB_NOTIFICATION_TYPE,
) {
    if caller_context.is_null() {
        return;
    }
    // SAFETY: `row` is provided by Win32 for the duration of the callback.
    if unsafe { should_ignore_ip_interface_notification(row) } {
        tracing::trace!("ignoring NotifyIpInterfaceChange for loopback/TUN/virtual adapter");
        return;
    }
    // SAFETY: `caller_context` is an `Arc<ListenerContext>` pointer kept alive until after
    // `CancelMibChangeNotify2` completes on shutdown.
    let ctx = unsafe { &*(caller_context.cast::<ListenerContext>()) };
    ctx.schedule_network_changed();
}

fn spawn_net_debounce_thread(
    bus: OsEventBus,
    debounce: Arc<(Mutex<NetDebounceState>, Condvar)>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("verve-net-debounce-win32".into())
        .spawn(move || {
            let mut last_fingerprint = discover_primary_outbound_fingerprint();
            let (lock, cv) = &*debounce;
            let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if state.stopped {
                    break;
                }
                match state.deadline {
                    None => {
                        state = cv.wait(state).unwrap_or_else(|p| p.into_inner());
                    }
                    Some(deadline) => {
                        let now = Instant::now();
                        if now >= deadline {
                            state.deadline = None;
                            drop(state);
                            let current = discover_primary_outbound_fingerprint();
                            if should_emit_network_changed(&mut last_fingerprint, current) {
                                tracing::info!(
                                    ipv4 = ?last_fingerprint.ipv4.map(|r| (r.local_ip, r.gateway)),
                                    ipv6_active = last_fingerprint.ipv6.is_some(),
                                    "primary physical outbound route changed; emitting OsEvent::NetworkChanged"
                                );
                                bus.emit(OsEvent::NetworkChanged);
                            } else {
                                tracing::debug!(
                                    "ignoring NotifyIpInterfaceChange burst with unchanged primary physical outbound route"
                                );
                            }
                            state = lock.lock().unwrap_or_else(|p| p.into_inner());
                        } else {
                            let wait_dur = deadline.saturating_duration_since(now);
                            let (next, _) = cv
                                .wait_timeout(state, wait_dur)
                                .unwrap_or_else(|p| p.into_inner());
                            state = next;
                        }
                    }
                }
            }
        })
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

                let net_debounce = Arc::new((Mutex::new(NetDebounceState::default()), Condvar::new()));
                let debounce_worker = match spawn_net_debounce_thread(
                    bus.clone(),
                    Arc::clone(&net_debounce),
                ) {
                    Ok(handle) => Some(handle),
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "failed to spawn network debounce thread; network-change events disabled"
                        );
                        None
                    }
                };

                let ctx = Arc::new(ListenerContext {
                    bus,
                    last_wake: Mutex::new(None),
                    last_session_end: Mutex::new(None),
                    net_debounce: Arc::clone(&net_debounce),
                });
                let ctx_ptr = Arc::as_ptr(&ctx);

                // SAFETY: Stores a pointer to `ctx` (which lives until after window destruction
                // and `CancelMibChangeNotify2` below).
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
                }

                // Register for Modern Standby (S0ix) suspend/resume notifications in addition to
                // legacy S3 `WM_POWERBROADCAST` broadcasts.
                // SAFETY: `hwnd` is a valid top-level window handle owned by this thread.
                let power_notify: HPOWERNOTIFY = unsafe {
                    RegisterSuspendResumeNotification(hwnd as HANDLE, DEVICE_NOTIFY_WINDOW_HANDLE)
                };
                if power_notify == 0 {
                    tracing::warn!(
                        error = %std::io::Error::last_os_error(),
                        "RegisterSuspendResumeNotification failed; falling back to legacy WM_POWERBROADCAST"
                    );
                }

                let mut notify_handle: HANDLE = std::ptr::null_mut();
                if debounce_worker.is_some() {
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
                if power_notify != 0 {
                    // SAFETY: Matches `RegisterSuspendResumeNotification` above.
                    unsafe {
                        UnregisterSuspendResumeNotification(power_notify);
                    }
                }
                {
                    let (lock, cv) = &*net_debounce;
                    let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
                    state.stopped = true;
                    state.deadline = None;
                    cv.notify_all();
                }
                if let Some(handle) = debounce_worker {
                    let _ = handle.join();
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

    #[test]
    fn self_tun_interface_filter_matches_wintun_and_mihomo_but_keeps_physical_adapters() {
        assert!(is_self_tun_interface("Meta", "Wintun Userspace Tunnel"));
        assert!(is_self_tun_interface("Verve", ""));
        assert!(is_self_tun_interface("verve-tun", "Virtual Adapter"));
        assert!(is_self_tun_interface(
            "Ethernet 4",
            "Wintun Userspace Tunnel"
        ));
        assert!(!is_self_tun_interface("Wi-Fi", "Intel(R) Wi-Fi 6E AX211"));
        assert!(!is_self_tun_interface(
            "Ethernet",
            "Realtek PCIe GbE Family Controller"
        ));
        assert!(!is_self_tun_interface("Tailscale", "Tailscale Tunnel"));
    }

    #[test]
    fn ignored_net_change_interface_filters_virtual_tunnel_and_auxiliary_adapters() {
        assert!(is_ignored_net_change_interface(
            Some(IF_TYPE_SOFTWARE_LOOPBACK),
            "Loopback Pseudo-Interface 1",
            "Software Loopback Interface 1",
        ));
        assert!(is_ignored_net_change_interface(
            Some(IF_TYPE_TUNNEL),
            "Local Area Connection* 10",
            "Microsoft Teredo Tunneling Adapter",
        ));
        assert!(is_ignored_net_change_interface(
            Some(IF_TYPE_PROP_VIRTUAL),
            "vEthernet (WSL)",
            "Hyper-V Virtual Ethernet Adapter",
        ));
        assert!(is_ignored_net_change_interface(
            None,
            "vEthernet (Default Switch)",
            "Hyper-V Virtual Ethernet Adapter",
        ));
        assert!(is_ignored_net_change_interface(
            None,
            "VMware Network Adapter VMnet8",
            "VMware Virtual Ethernet Adapter for VMnet8",
        ));
        assert!(is_ignored_net_change_interface(
            None,
            "Bluetooth Network Connection",
            "Bluetooth Device (Personal Area Network)",
        ));
        assert!(is_ignored_net_change_interface(
            None,
            "Tailscale",
            "Tailscale Tunnel",
        ));
        assert!(is_ignored_net_change_interface(
            None,
            "Meta",
            "Wintun Userspace Tunnel",
        ));

        // Real physical Wi-Fi and Ethernet adapters must NOT be ignored.
        assert!(!is_ignored_net_change_interface(
            Some(71),
            "Wi-Fi",
            "Intel(R) Wi-Fi 6E AX211 160MHz",
        ));
        assert!(!is_ignored_net_change_interface(
            Some(6),
            "Ethernet",
            "Realtek PCIe GbE Family Controller",
        ));
    }

    #[test]
    fn primary_outbound_fingerprint_suppresses_unchanged_noise_and_emits_real_switches() {
        use std::net::Ipv4Addr;

        use crate::platform::netinfo::PrimaryIpv4Route;

        let wifi_home = PrimaryOutboundFingerprint {
            ipv4: Some(PrimaryIpv4Route {
                luid: 100,
                local_ip: Ipv4Addr::new(192, 168, 1, 50),
                gateway: Ipv4Addr::new(192, 168, 1, 1),
            }),
            ipv6: None,
        };
        let wifi_hotspot = PrimaryOutboundFingerprint {
            ipv4: Some(PrimaryIpv4Route {
                luid: 100,
                local_ip: Ipv4Addr::new(172, 20, 10, 2),
                gateway: Ipv4Addr::new(172, 20, 10, 1),
            }),
            ipv6: None,
        };
        let ethernet_dock = PrimaryOutboundFingerprint {
            ipv4: Some(PrimaryIpv4Route {
                luid: 200,
                local_ip: Ipv4Addr::new(192, 168, 1, 50),
                gateway: Ipv4Addr::new(192, 168, 1, 1),
            }),
            ipv6: None,
        };

        let mut prev = wifi_home.clone();
        // DHCP renewal / RA / secondary adapter noise: fingerprint identical -> suppressed.
        assert!(!should_emit_network_changed(&mut prev, wifi_home.clone()));
        assert_eq!(prev, wifi_home);

        // Switch Wi-Fi SSID / subnet -> emitted.
        assert!(should_emit_network_changed(&mut prev, wifi_hotspot.clone()));
        assert_eq!(prev, wifi_hotspot);

        // Plug in Ethernet dock (different LUID even on same subnet) -> emitted.
        assert!(should_emit_network_changed(
            &mut prev,
            ethernet_dock.clone()
        ));
        assert_eq!(prev, ethernet_dock);

        // Go completely offline -> updates baseline without firing recovery while offline.
        assert!(!should_emit_network_changed(
            &mut prev,
            PrimaryOutboundFingerprint::default()
        ));
        assert!(prev.is_empty());

        // Reconnect back online -> emitted once to clean up stale routes.
        assert!(should_emit_network_changed(
            &mut prev,
            ethernet_dock.clone()
        ));
        assert_eq!(prev, ethernet_dock);
    }

    #[tokio::test]
    async fn synthetic_power_broadcast_emits_suspend_and_wakeup_with_debounce() {
        let bus = OsEventBus::default();
        let mut rx = bus.subscribe();
        let mut suspend_rx = bus.subscribe_suspend();
        let mut monitor = PlatformPowerNetMonitor::start(bus).expect("start monitor");
        assert!(monitor.is_active());

        let hwnd = monitor.hwnd_raw as HWND;
        // SAFETY: Posting synthetic WM_POWERBROADCAST to our own test hidden top-level window.
        unsafe {
            PostMessageW(hwnd, WM_POWERBROADCAST, PBT_APMSUSPEND as usize, 0);
            PostMessageW(hwnd, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC, 0);
            // Second immediate broadcast should be debounced.
            PostMessageW(hwnd, WM_POWERBROADCAST, PBT_APMRESUMESUSPEND, 0);
        }

        tokio::time::timeout(Duration::from_secs(2), suspend_rx.recv())
            .await
            .expect("suspend notification should arrive")
            .expect("suspend channel stays open");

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
    async fn query_end_session_does_not_emit_and_end_session_waits_for_ack() {
        let bus = OsEventBus::default();
        let mut rx = bus.subscribe();
        let mut monitor = PlatformPowerNetMonitor::start(bus.clone()).expect("start monitor");
        let hwnd_raw = monitor.hwnd_raw;

        // 1. WM_QUERYENDSESSION returns TRUE (1) WITHOUT emitting SessionEnding, so a cancelled
        //    Windows shutdown never kills Verve.
        let reply = unsafe { SendMessageW(hwnd_raw as HWND, WM_QUERYENDSESSION, 0, 0) };
        assert_eq!(reply, 1, "WM_QUERYENDSESSION must return TRUE (1)");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), rx.recv())
                .await
                .is_err(),
            "WM_QUERYENDSESSION must not emit SessionEnding"
        );

        // 2. WM_ENDSESSION(FALSE) (cancelled shutdown) must also not emit SessionEnding.
        let cancelled = unsafe { SendMessageW(hwnd_raw as HWND, WM_ENDSESSION, 0, 0) };
        assert_eq!(cancelled, 0);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), rx.recv())
                .await
                .is_err(),
            "WM_ENDSESSION(FALSE) must not emit SessionEnding"
        );

        // 3. WM_ENDSESSION(TRUE) emits SessionEnding and unblocks promptly once acknowledged.
        let ack_bus = bus.clone();
        let recv_task = tokio::spawn(async move {
            let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("SessionEnding should arrive")
                .expect("channel stays open");
            assert_eq!(ev, OsEvent::SessionEnding);
            ack_bus.notify_session_end_complete();
        });

        let started = Instant::now();
        let end_reply = tokio::task::spawn_blocking(move || unsafe {
            SendMessageW(hwnd_raw as HWND, WM_ENDSESSION, 1, 0)
        })
        .await
        .expect("SendMessageW task");
        assert_eq!(end_reply, 0);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "WM_ENDSESSION should unblock promptly once acked, took {:?}",
            started.elapsed()
        );
        recv_task.await.unwrap();

        monitor.shutdown();
    }
}
