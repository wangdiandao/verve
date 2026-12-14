//! Windows Named Pipe single-instance activation listener and notifier (gap-free pipe rotation,
//! Medium-IL UIPI cross-elevation SDDL, peer-SID verification, and startup-race retries).

use std::ffi::{OsStr, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_CANNOT_IMPERSONATE, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, HANDLE, HLOCAL,
    LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, RevertToSelf, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenIsAppContainer, TokenUser,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, ImpersonateNamedPipeClient};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, OpenProcess, OpenProcessToken, OpenThreadToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::instance::{format_activation_payload, read_and_dispatch_activation, sanitize_slug};
use crate::{OsEventBus, SysError};

/// Hardened pipe client access mask (`FILE_GENERIC_READ | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES |
/// FILE_WRITE_EA`, excluding `FILE_CREATE_PIPE_INSTANCE`).
const ACTIVATION_PIPE_CLIENT_ACCESS_HEX: &str = "0x0012019b";

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned Win32 handle opened by this module.
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct ImpersonationGuard;

impl Drop for ImpersonationGuard {
    fn drop(&mut self) {
        // SAFETY: Reverts thread impersonation acquired via `ImpersonateNamedPipeClient`.
        unsafe {
            let _ = RevertToSelf();
        }
    }
}

struct PipeSecurityDescriptor {
    raw: PSECURITY_DESCRIPTOR,
}

// SAFETY: The immutable Win32 security descriptor memory allocated by
// `ConvertStringSecurityDescriptorToSecurityDescriptorW` is thread-safe to read and free.
unsafe impl Send for PipeSecurityDescriptor {}
unsafe impl Sync for PipeSecurityDescriptor {}

impl PipeSecurityDescriptor {
    fn from_sddl(sddl: &str) -> io::Result<Self> {
        let wide: Vec<u16> = OsStr::new(sddl)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16 and `sd` receives the allocated descriptor.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &raw mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { raw: sd })
    }

    fn security_attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>())
                .expect("SECURITY_ATTRIBUTES size fits in u32"),
            lpSecurityDescriptor: self.raw,
            bInheritHandle: 0,
        }
    }
}

impl Drop for PipeSecurityDescriptor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            unsafe { LocalFree(self.raw as HLOCAL) };
        }
    }
}

/// Builds the activation pipe SDDL allowing same-user Medium IL clients to connect even when the
/// primary Verve instance runs elevated (High IL), while denying network logons and other users.
fn build_activation_pipe_sddl(user_sid: &str) -> String {
    // `S:(ML;;NW;;;ME)` lowers the Mandatory Integrity Label from High to Medium so unelevated
    // secondary launches (e.g. clicking a `clash://` link in a normal browser) can write to an
    // elevated primary instance's pipe, while Low IL / AppContainer clients remain blocked.
    format!(
        "D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;{ACTIVATION_PIPE_CLIENT_ACCESS_HEX};;;{user_sid})S:(ML;;NW;;;ME)"
    )
}

fn create_activation_pipe_server(
    endpoint: &str,
    first_instance: bool,
    sd: Option<&PipeSecurityDescriptor>,
) -> io::Result<NamedPipeServer> {
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first_instance)
        .reject_remote_clients(true);
    if let Some(desc) = sd {
        let mut sa = desc.security_attributes();
        // SAFETY: `sa` points to a valid `SECURITY_ATTRIBUTES` alive for this call.
        unsafe { opts.create_with_security_attributes_raw(endpoint, (&raw mut sa).cast()) }
    } else {
        opts.create(endpoint)
    }
}

fn query_token_sid_and_app_container(token: HANDLE) -> io::Result<(String, bool)> {
    let mut needed: u32 = 0;
    // SAFETY: Size query with null buffer returns required byte count in `needed`.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &raw mut needed) };
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
    // SAFETY: `buf` is `usize`-aligned and at least `needed` bytes long.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `GetTokenInformation(TokenUser)` wrote a valid `TOKEN_USER` at buffer start.
    let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut wide: *mut u16 = std::ptr::null_mut();
    // SAFETY: `user.User.Sid` points into `buf`.
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &raw mut wide) } == 0 || wide.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0usize;
    while unsafe { *wide.add(len) } != 0 {
        len += 1;
    }
    let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) });
    unsafe { LocalFree(wide.cast::<c_void>() as HLOCAL) };

    let mut ac_flag: u32 = 0;
    let mut ret_len: u32 = 0;
    let ac_ok = unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            (&raw mut ac_flag).cast(),
            u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4),
            &raw mut ret_len,
        )
    };
    let is_app_container = ac_ok != 0 && ac_flag != 0;
    Ok((sid, is_app_container))
}

/// Verifies the connected activation pipe peer matches `expected_sid` and is not an AppContainer.
fn verify_activation_peer(pipe: RawHandle, expected_sid: Option<&str>) -> bool {
    let Some(expected) = expected_sid else {
        return true;
    };

    let mut client_pid: u32 = 0;
    if unsafe { GetNamedPipeClientProcessId(pipe as HANDLE, &raw mut client_pid) } == 0
        || client_pid == 0
    {
        return false;
    }

    // Prefer direct pipe impersonation when available; fall back to `OpenProcess` when called
    // before the first byte has been read (`ERROR_CANNOT_IMPERSONATE`).
    let imp_ok = unsafe { ImpersonateNamedPipeClient(pipe as HANDLE) };
    if imp_ok != 0 {
        let _revert = ImpersonationGuard;
        let mut thread_token: HANDLE = std::ptr::null_mut();
        let tok_ok =
            unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &raw mut thread_token) };
        if tok_ok != 0 && !thread_token.is_null() {
            let guard = OwnedHandle(thread_token);
            if let Ok((peer_sid, is_ac)) = query_token_sid_and_app_container(guard.0) {
                return !is_ac && peer_sid.eq_ignore_ascii_case(expected);
            }
        }
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_CANNOT_IMPERSONATE as i32) {
            tracing::debug!(
                pid = client_pid,
                error = %err,
                "ImpersonateNamedPipeClient failed on activation pipe; falling back to OpenProcess"
            );
        }
    }

    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, client_pid) };
    if proc_handle.is_null() {
        return false;
    }
    let proc_guard = OwnedHandle(proc_handle);
    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(proc_guard.0, TOKEN_QUERY, &raw mut token) } == 0
        || token.is_null()
    {
        return false;
    }
    let token_guard = OwnedHandle(token);
    let Ok((peer_sid, is_ac)) = query_token_sid_and_app_container(token_guard.0) else {
        return false;
    };

    // Re-verify client PID to guard against PID reuse.
    let mut verify_pid: u32 = 0;
    if unsafe { GetNamedPipeClientProcessId(pipe as HANDLE, &raw mut verify_pid) } == 0
        || verify_pid != client_pid
    {
        return false;
    }
    !is_ac && peer_sid.eq_ignore_ascii_case(expected)
}

pub(crate) fn platform_lock_id(app_id: &str) -> String {
    app_id.to_owned()
}

pub(crate) fn default_activation_endpoint(app_id: &str) -> String {
    let slug = sanitize_slug(app_id);
    activation_endpoint_for(
        &slug,
        super::identity::current_user_sid().ok().as_deref(),
        super::identity::current_session_id().ok(),
    )
}

/// Builds the per-user, per-session activation pipe name.
///
/// The single-instance mutex lives in the session-local (`Local\`) namespace, so the activation
/// pipe must be scoped the same way; otherwise a second Windows user (fast user switching / RDP)
/// would collide with the first user's machine-wide pipe and its primary instance would fail.
fn activation_endpoint_for(slug: &str, user_sid: Option<&str>, session_id: Option<u32>) -> String {
    let user = user_sid.map_or_else(|| "unknown-user".to_owned(), sanitize_slug);
    let session = session_id.map_or_else(|| "unknown".to_owned(), |id| id.to_string());
    format!(r"\\.\pipe\verve-activate-{slug}-{user}-s{session}")
}

pub(crate) fn start_listener(
    endpoint: String,
    bus: OsEventBus,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<JoinHandle<()>, SysError> {
    let expected_sid = super::identity::current_user_sid().ok();
    let sd = expected_sid.as_deref().and_then(|sid| {
        let sddl = build_activation_pipe_sddl(sid);
        match PipeSecurityDescriptor::from_sddl(&sddl) {
            Ok(desc) => Some(desc),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to build activation pipe SDDL; falling back to default pipe DACL"
                );
                None
            }
        }
    });

    let mut server = create_activation_pipe_server(&endpoint, true, sd.as_ref())?;

    Ok(tokio::spawn(async move {
        let mut backoff_ms = 50u64;
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                res = server.connect() => {
                    match res {
                        Ok(()) => {
                            backoff_ms = 50;
                            let connected = server;
                            // Create the next listening pipe instance BEFORE reading or dropping
                            // `connected` so concurrent launchers never observe ERROR_FILE_NOT_FOUND.
                            let next_server = match create_activation_pipe_server(&endpoint, false, sd.as_ref()) {
                                Ok(next) => Some(next),
                                Err(err) => {
                                    tracing::warn!(error = %err, "failed to create next activation named pipe; retrying with backoff");
                                    None
                                }
                            };

                            let peer_ok = verify_activation_peer(
                                connected.as_raw_handle(),
                                expected_sid.as_deref(),
                            );
                            if peer_ok {
                                let bus_clone = bus.clone();
                                tokio::spawn(async move {
                                    read_and_dispatch_activation(connected, &bus_clone).await;
                                });
                            } else {
                                tracing::warn!("rejected unauthorized activation named pipe client");
                                drop(connected);
                            }

                            if let Some(next) = next_server {
                                server = next;
                            } else {
                                // Resiliently recreate the pipe with bounded backoff instead of
                                // exiting permanently after transient errors.
                                loop {
                                    tokio::select! {
                                        _ = shutdown_rx.changed() => {
                                            if *shutdown_rx.borrow() {
                                                return;
                                            }
                                        }
                                        _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {
                                            match create_activation_pipe_server(&endpoint, false, sd.as_ref()) {
                                                Ok(next) => {
                                                    server = next;
                                                    backoff_ms = 50;
                                                    break;
                                                }
                                                Err(retry_err) => {
                                                    tracing::warn!(
                                                        error = %retry_err,
                                                        backoff_ms,
                                                        "activation named pipe recreation failed; retrying"
                                                    );
                                                    backoff_ms = (backoff_ms * 2).min(500);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "transient activation named pipe connect error; retrying");
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                            backoff_ms = (backoff_ms * 2).min(500);
                            if let Ok(next) = create_activation_pipe_server(&endpoint, false, sd.as_ref()) {
                                server = next;
                                backoff_ms = 50;
                            }
                        }
                    }
                }
            }
        }
    }))
}

pub(crate) async fn notify_primary_instance(
    endpoint: &str,
    deep_link_url: Option<&str>,
) -> Result<(), SysError> {
    let payload = format_activation_payload(deep_link_url);
    let mut attempts = 0u8;
    let mut client = loop {
        match ClientOptions::new().open(endpoint) {
            Ok(client) => break client,
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(code)
                        if code == ERROR_PIPE_BUSY as i32 || code == ERROR_FILE_NOT_FOUND as i32
                ) && attempts < 20 =>
            {
                // Retry both `ERROR_PIPE_BUSY` (231) and `ERROR_FILE_NOT_FOUND` (2) to bridge
                // the startup window between acquiring the single-instance mutex and binding the
                // activation Named Pipe.
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => return Err(SysError::Io(err)),
        }
    };
    let _ = client.write_all(payload.as_bytes()).await;
    let _ = client.flush().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_endpoint_is_scoped_per_user_and_session() {
        let first = activation_endpoint_for("verve", Some("S-1-5-21-1-2-3-1001"), Some(1));
        let second = activation_endpoint_for("verve", Some("S-1-5-21-1-2-3-1002"), Some(2));
        assert_eq!(
            first,
            r"\\.\pipe\verve-activate-verve-S-1-5-21-1-2-3-1001-s1"
        );
        assert_ne!(first, second);
        assert_ne!(
            activation_endpoint_for("verve", Some("S-1-5-21-1-2-3-1001"), Some(3)),
            first
        );

        let own_sid = super::super::identity::current_user_sid().unwrap();
        let live = default_activation_endpoint("verve");
        assert!(live.contains(&own_sid), "{live}");
    }

    #[test]
    fn activation_pipe_sddl_includes_medium_integrity_label_and_parses() {
        let own_sid = super::super::identity::current_user_sid().unwrap();
        let sddl = build_activation_pipe_sddl(&own_sid);
        assert!(sddl.contains("S:(ML;;NW;;;ME)"), "{sddl}");
        assert!(sddl.contains(&own_sid), "{sddl}");
        assert!(sddl.contains("(D;;GA;;;NU)"), "{sddl}");
        let desc = PipeSecurityDescriptor::from_sddl(&sddl)
            .expect("activation pipe SDDL with Medium IL label must parse cleanly");
        drop(desc);
    }
}
