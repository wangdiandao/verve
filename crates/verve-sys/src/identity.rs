//! Current account identity and local IPC peer verification helpers.
//!
//! Used by `verve-core` to record the installing owner of the privileged `verve-service` and to
//! verify that a connected service Named Pipe really belongs to the registered service.

/// Returns an opaque identifier of the account running the current process.
///
/// - Windows: the user's string SID (for example `S-1-5-21-...-1001`).
/// - Unix: the numeric real uid.
///
/// Returns `None` if the identity cannot be determined.
pub fn current_user_id() -> Option<String> {
    #[cfg(windows)]
    {
        crate::platform::identity::current_user_sid().ok()
    }
    #[cfg(unix)]
    {
        // SAFETY: `getuid()` is always safe to call and cannot fail.
        Some(unsafe { libc::getuid() }.to_string())
    }
}

/// Returns the Windows Terminal Services session id of the current process.
#[cfg(windows)]
pub fn current_session_id() -> Option<u32> {
    crate::platform::identity::current_session_id().ok()
}

/// Verifies that the server end of a connected Windows Named Pipe client is either the process the
/// Service Control Manager reports for `service_name` or a process owned by the current user.
///
/// Rejects pipe-squatting servers created by other local users while the service is stopped.
#[cfg(windows)]
pub fn verify_named_pipe_server(
    pipe: std::os::windows::io::RawHandle,
    service_name: &str,
) -> std::io::Result<()> {
    crate::platform::identity::verify_pipe_server(pipe, service_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_user_id_is_available_and_well_formed() {
        let id = current_user_id().expect("current user identity must resolve");
        #[cfg(windows)]
        assert!(id.starts_with("S-1-"), "unexpected SID: {id}");
        #[cfg(unix)]
        assert!(id.parse::<u32>().is_ok(), "unexpected uid: {id}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_server_owned_by_current_user_is_trusted() {
        use std::os::windows::io::AsRawHandle;
        use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};

        assert!(current_session_id().is_some());

        let endpoint = format!(
            r"\\.\pipe\verve-sys-identity-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&endpoint)
            .expect("create test pipe");
        let client = ClientOptions::new()
            .open(&endpoint)
            .expect("open test pipe");
        server.connect().await.expect("accept test pipe");

        verify_named_pipe_server(client.as_raw_handle(), "verve-service-does-not-exist")
            .expect("same-user pipe server must be trusted");
    }
}
