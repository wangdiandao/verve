//! On-demand AppContainer diagnostics. No package inventory enters persistent snapshots.
use crate::{
    commands::{AppCommand, CommandBus, KernelCommand},
    error::CoreError,
};
use std::{
    net::{Ipv4Addr, SocketAddr, TcpStream},
    sync::Mutex,
    time::Duration,
};
pub use verve_sys::uwp::Container;
use verve_sys::{SystemProxyState, uwp};

/// Observed proxy path. No script is downloaded or executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// The OS points at Verve and the kernel's TCP listener accepted a connection.
    Local(u16),
    /// The OS points at a stopped or unreachable listener.
    Unavailable(u16),
    /// A script or auto-discovery selects the route per destination.
    Automatic,
    /// Windows points at a different endpoint.
    Other,
    /// Manual proxy and automatic configuration are off.
    Off,
}

/// A point-in-time local reading.
#[derive(Debug)]
pub struct Report {
    /// Actual system proxy mode.
    pub route: Route,
    /// Last confirmed TUN state.
    pub tun: bool,
    /// Current account's app containers.
    pub apps: Vec<Container>,
}

impl Route {
    /// Revocation remains available when the proxy is off.
    pub fn can_change(self, allowed: bool) -> bool {
        allowed || matches!(self, Self::Local(_))
    }
}

impl CommandBus {
    /// Refresh the inventory, or toggle one previously inspected application after confirmation.
    pub async fn uwp_diagnostics(&self, change: Option<Container>) -> Result<Report, CoreError> {
        self.call(|reply| AppCommand::Kernel(KernelCommand::UwpDiagnostics { change, reply }))
            .await
    }
}

pub(crate) fn diagnose(
    read: impl FnOnce() -> Result<SystemProxyState, verve_sys::SysError>,
    port: u16,
    running: bool,
    tun: bool,
    change: Option<Container>,
) -> Result<Report, CoreError> {
    // A second sheet must not race a pending elevation dialog.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK
        .try_lock()
        .map_err(|_| CoreError::InvalidInput("UWP diagnostics busy".into()))?;
    let state = read()?;
    let route = classify(&state, port, running, || {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        TcpStream::connect_timeout(&addr, Duration::from_millis(600)).is_ok()
    });
    let apps = match change {
        Some(app) if route.can_change(app.allowed) => uwp::change(&app)?,
        Some(_) => return Err(CoreError::InvalidInput("local proxy unavailable".into())),
        None => uwp::inventory()?,
    };
    Ok(Report { route, tun, apps })
}

fn classify(
    state: &SystemProxyState,
    port: u16,
    running: bool,
    listening: impl FnOnce() -> bool,
) -> Route {
    if state.has_active_pac() || state.auto_detect {
        return Route::Automatic;
    }
    if !state.enable {
        return Route::Off;
    }
    if state.raw_server.is_some()
        || state.port != port
        || !matches!(state.host.as_str(), "127.0.0.1" | "localhost")
    {
        return Route::Other;
    }
    if running && listening() {
        Route::Local(port)
    } else {
        Route::Unavailable(port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_live_local_listener_allows_a_grant() {
        let mut state = SystemProxyState::default();
        assert_eq!(classify(&state, 7897, true, || panic!()), Route::Off);
        state.enable = true;
        state.host = "127.0.0.1".into();
        state.port = 7897;
        assert_eq!(
            classify(&state, 7897, false, || panic!()),
            Route::Unavailable(7897)
        );
        assert_eq!(
            classify(&state, 7897, true, || false),
            Route::Unavailable(7897)
        );
        assert_eq!(classify(&state, 7897, true, || true), Route::Local(7897));
        assert_eq!(classify(&state, 7898, true, || panic!()), Route::Other);
        state.auto_config_url = Some("https://example.org/script".into());
        assert_eq!(classify(&state, 7897, true, || panic!()), Route::Automatic);
        for route in [
            Route::Off,
            Route::Other,
            Route::Automatic,
            Route::Unavailable(7897),
        ] {
            assert!(!route.can_change(false));
            assert!(route.can_change(true));
        }
        assert!(Route::Local(7897).can_change(false));
    }
}
