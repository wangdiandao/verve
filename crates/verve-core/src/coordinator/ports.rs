//! Shared TCP bind probes and preflight policy for kernel and controller ports.

use std::net::SocketAddr;

use crate::error::CoreError;

/// Windows Winsock `WSAEACCES` (`10013`) raw OS error code.
const WSAEACCES_RAW_ERROR: i32 = 10013;

/// Probes whether `addr` can be bound on TCP without calling `listen()`.
///
/// On Windows, `std::net::TcpListener::bind` invokes both `bind()` and `listen()`. Calling
/// `listen()` on wildcard or LAN addresses (`0.0.0.0`, `[::]`) triggers a Windows Defender
/// Firewall inbound-access prompt for both `verve-app.exe` and rebuilt test binaries. Calling
/// `bind()` alone on a TCP stream socket validates port conflicts (`WSAEADDRINUSE` / `WSAEACCES`)
/// and Windows Hyper-V / WinNAT excluded port ranges without entering the `LISTEN` state or
/// triggering firewall prompts.
///
/// For wildcard targets (`0.0.0.0` / `[::]`), the matching loopback target is also probed so
/// platforms that allow binding a wildcard alongside an existing loopback listener (Windows
/// without `SO_EXCLUSIVEADDRUSE`, and macOS/BSD with `SO_REUSEADDR`) still detect loopback
/// conflicts without colliding with unrelated outbound ephemeral sockets. On Windows, IPv4
/// loopback/wildcard probes also consult the passive OS TCP table (`GetExtendedTcpTable`) so
/// active listeners on overlapping addresses (such as a `0.0.0.0` or LAN-interface listener)
/// are always caught.
pub(super) fn probe_tcp_port_bindable(addr: SocketAddr) -> std::io::Result<()> {
    probe_single_tcp_socket_bindable(addr)?;

    if addr.ip().is_unspecified() {
        let loopback = match addr {
            SocketAddr::V4(v4) => SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, v4.port())),
            SocketAddr::V6(v6) => SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, v6.port())),
        };
        probe_single_tcp_socket_bindable(loopback)?;
    }

    #[cfg(windows)]
    if let SocketAddr::V4(v4) = addr
        && (v4.ip().is_unspecified() || v4.ip().is_loopback())
        && let Ok(Some(usage)) =
            verve_sys::inspect_tcp_port_usage(v4.port(), v4.ip().is_unspecified())
        && usage.has_listener
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "port is already in use by an active TCP listener",
        ));
    }

    Ok(())
}

fn probe_single_tcp_socket_bindable(addr: SocketAddr) -> std::io::Result<()> {
    let domain = match addr {
        SocketAddr::V4(_) => socket2::Domain::IPV4,
        SocketAddr::V6(_) => socket2::Domain::IPV6,
    };
    let socket = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    // Match `std::net::TcpListener::bind` on Unix so lingering `TIME_WAIT` sockets do not cause
    // false `EADDRINUSE` rejections. Never set `SO_REUSEADDR` on Windows where it permits
    // hijacking an already-bound listener port.
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    if addr.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.bind(&addr.into())
}

/// Checks whether `mixed_port` is currently bindable on TCP before starting the kernel or
/// switching ports, surfacing actionable port-conflict / Windows Hyper-V reservation errors.
///
/// In privileged service mode on Windows, `verve-app` runs unelevated while `mihomo` runs under
/// `verve-service` (`NT AUTHORITY\SYSTEM`). Immediately after stopping `mihomo`, lingering
/// `SYSTEM`-owned `TIME_WAIT` / `FIN_WAIT_2` connections on `mixed_port` cause unelevated
/// `bind` probes to fail with `WSAEACCES (10013)` even though `verve-service` can
/// bind the port immediately in its own security context. When `service_mode` is `true` and
/// `bind` returns `WSAEACCES`, we inspect the live OS TCP table to distinguish real conflicts
/// (active `LISTEN` sockets or Windows excluded port ranges) from harmless residual closing
/// connections.
pub(super) async fn precheck_mixed_port_available(
    port: u16,
    allow_lan: bool,
    ipv6: bool,
    service_mode: bool,
) -> Result<(), CoreError> {
    tokio::task::spawn_blocking(move || {
        precheck_mixed_port_sync_with_v6(
            port,
            allow_lan,
            ipv6,
            service_mode,
            probe_tcp_port_bindable,
            verve_sys::inspect_tcp_port_usage,
        )
    })
    .await
    .map_err(|_| CoreError::ChannelClosed)?
}

/// Probes only the IPv6 bind target (`[::1]` or `[::]`) for `mixed_port` when `ipv6` flips
/// `false -> true` on an unchanged running port so an active IPv4 listener does not trip the probe.
pub(super) async fn precheck_mixed_port_ipv6_only(
    port: u16,
    allow_lan: bool,
    service_mode: bool,
) -> Result<(), CoreError> {
    tokio::task::spawn_blocking(move || {
        if port == 0 {
            return Err(CoreError::InvalidInput(
                "mixed_port must be greater than 0".into(),
            ));
        }
        let v6_addr = ipv6_target(port, allow_lan);
        precheck_single_addr_sync(
            v6_addr,
            allow_lan,
            service_mode,
            probe_tcp_port_bindable,
            verve_sys::inspect_tcp_port_usage,
        )
    })
    .await
    .map_err(|_| CoreError::ChannelClosed)?
}

/// Checks whether an `external-controller` TCP `listen_addr` (e.g. `127.0.0.1:9090` or
/// `[::1]:9090`) is currently bindable before starting/restarting Mihomo.
pub(super) async fn precheck_external_controller_available(
    listen_addr: &str,
    service_mode: bool,
) -> Result<(), CoreError> {
    let Some(addr) = controller_address(listen_addr) else {
        return Ok(());
    };
    tokio::task::spawn_blocking(move || {
        precheck_single_addr_sync(
            addr,
            !addr.ip().is_loopback(),
            service_mode,
            probe_tcp_port_bindable,
            verve_sys::inspect_tcp_port_usage,
        )
    })
    .await
    .map_err(|_| CoreError::ChannelClosed)?
}

fn controller_address(input: &str) -> Option<SocketAddr> {
    let input = input.trim();
    if let Ok(addr) = input.parse() {
        return Some(addr);
    }
    let (host, port) = input.rsplit_once(':')?;
    let port = port.parse::<u16>().ok()?;
    (host.eq_ignore_ascii_case("localhost") && port > 0)
        .then(|| SocketAddr::from(([127, 0, 0, 1], port)))
}

fn ipv6_target(port: u16, allow_lan: bool) -> SocketAddr {
    use std::net::Ipv6Addr;
    let ip = if allow_lan {
        Ipv6Addr::UNSPECIFIED
    } else {
        Ipv6Addr::LOCALHOST
    };
    SocketAddr::from((ip, port))
}

#[cfg(test)]
fn precheck_mixed_port_sync_with<FBind, FInspect>(
    port: u16,
    allow_lan: bool,
    service_mode: bool,
    try_bind: FBind,
    inspect_tcp: FInspect,
) -> Result<(), CoreError>
where
    FBind: FnMut(std::net::SocketAddr) -> std::io::Result<()>,
    FInspect: FnMut(u16, bool) -> Result<Option<verve_sys::TcpPortUsage>, verve_sys::SysError>,
{
    precheck_mixed_port_sync_with_v6(port, allow_lan, false, service_mode, try_bind, inspect_tcp)
}

fn precheck_mixed_port_sync_with_v6<FBind, FInspect>(
    port: u16,
    allow_lan: bool,
    ipv6: bool,
    service_mode: bool,
    mut try_bind: FBind,
    mut inspect_tcp: FInspect,
) -> Result<(), CoreError>
where
    FBind: FnMut(std::net::SocketAddr) -> std::io::Result<()>,
    FInspect: FnMut(u16, bool) -> Result<Option<verve_sys::TcpPortUsage>, verve_sys::SysError>,
{
    if port == 0 {
        return Err(CoreError::InvalidInput(
            "mixed_port must be greater than 0".into(),
        ));
    }
    let addr: std::net::SocketAddr = if allow_lan {
        std::net::SocketAddr::from(([0, 0, 0, 0], port))
    } else {
        std::net::SocketAddr::from(([127, 0, 0, 1], port))
    };

    precheck_single_addr_sync(
        addr,
        allow_lan,
        service_mode,
        &mut try_bind,
        &mut inspect_tcp,
    )?;

    if ipv6 {
        let v6_addr = ipv6_target(port, allow_lan);
        precheck_single_addr_sync(
            v6_addr,
            allow_lan,
            service_mode,
            &mut try_bind,
            &mut inspect_tcp,
        )?;
    }

    Ok(())
}

fn is_ipv6_stack_unavailable(err: &std::io::Error) -> bool {
    // Windows WSAEAFNOSUPPORT (10047), WSAEADDRNOTAVAIL (10049); Unix EAFNOSUPPORT / EADDRNOTAVAIL.
    matches!(
        err.kind(),
        std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
    ) || matches!(err.raw_os_error(), Some(10047 | 10049 | 97 | 47))
}

fn precheck_single_addr_sync<FBind, FInspect>(
    addr: std::net::SocketAddr,
    allow_lan: bool,
    service_mode: bool,
    mut try_bind: FBind,
    inspect_tcp: FInspect,
) -> Result<(), CoreError>
where
    FBind: FnMut(std::net::SocketAddr) -> std::io::Result<()>,
    FInspect: FnOnce(u16, bool) -> Result<Option<verve_sys::TcpPortUsage>, verve_sys::SysError>,
{
    let err = match try_bind(addr) {
        Ok(()) => return Ok(()),
        Err(err) if addr.is_ipv6() && is_ipv6_stack_unavailable(&err) => {
            tracing::debug!(%addr, error = %err, "IPv6 unavailable on host; skipping IPv6 port precheck");
            return Ok(());
        }
        Err(err) => err,
    };

    handle_precheck_bind_error(addr, allow_lan, service_mode, err, try_bind, inspect_tcp)
}

fn handle_precheck_bind_error<FBind, FInspect>(
    addr: std::net::SocketAddr,
    allow_lan: bool,
    service_mode: bool,
    err: std::io::Error,
    mut try_bind: FBind,
    inspect_tcp: FInspect,
) -> Result<(), CoreError>
where
    FBind: FnMut(std::net::SocketAddr) -> std::io::Result<()>,
    FInspect: FnOnce(u16, bool) -> Result<Option<verve_sys::TcpPortUsage>, verve_sys::SysError>,
{
    let port = addr.port();
    if service_mode && err.raw_os_error() == Some(WSAEACCES_RAW_ERROR) {
        match inspect_tcp(port, allow_lan) {
            Ok(Some(usage)) if !usage.has_listener && usage.residual_closing_count > 0 => {
                tracing::info!(
                    port,
                    %addr,
                    residual_closing_count = usage.residual_closing_count,
                    "ignoring cross-context WSAEACCES during service-mode port precheck: no active TCP listener, only residual closing connections"
                );
                return Ok(());
            }
            Ok(Some(usage)) if !usage.has_listener => {
                // The last residual TIME_WAIT / FIN_WAIT_2 socket may have drained between the
                // initial bind probe and inspecting the TCP table; retry once to rule out a
                // transient race before rejecting as a reserved/excluded port range.
                if try_bind(addr).is_ok() {
                    return Ok(());
                }
            }
            Ok(Some(_)) => {
                // Active TCP listener detected on a conflicting address/port: genuine conflict.
            }
            Ok(None) => {}
            Err(inspect_err) => {
                tracing::warn!(
                    port,
                    %addr,
                    error = %inspect_err,
                    "failed to inspect OS TCP table after service-mode WSAEACCES"
                );
            }
        }
    }

    Err(CoreError::PortInUse {
        port,
        detail: format!("({addr}): {err}"),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io;

    use verve_sys::{SysError, TcpPortUsage};

    use super::*;

    #[test]
    fn controller_probe_accepts_only_literals_and_localhost() {
        for (input, expected) in [
            (" LOCALHOST:9090 ", "127.0.0.1:9090"),
            ("[::1]:9090", "[::1]:9090"),
            ("0.0.0.0:9090", "0.0.0.0:9090"),
        ] {
            assert_eq!(controller_address(input), Some(expected.parse().unwrap()));
        }
        for input in ["example.org:9090", "localhost:0", "localhost:65536", ""] {
            assert_eq!(controller_address(input), None);
        }
    }

    #[test]
    fn only_ipv6_probes_ignore_an_unavailable_stack() {
        for addr in [
            ipv6_target(7890, true),
            ipv6_target(7890, false),
            SocketAddr::from(([127, 0, 0, 1], 7890)),
        ] {
            for kind in [io::ErrorKind::AddrNotAvailable, io::ErrorKind::AddrInUse] {
                let result = precheck_single_addr_sync(
                    addr,
                    !addr.ip().is_loopback(),
                    false,
                    |_| Err(kind.into()),
                    |_, _| panic!("unexpected table probe"),
                );
                assert_eq!(
                    result.is_ok(),
                    addr.is_ipv6() && kind == io::ErrorKind::AddrNotAvailable
                );
            }
        }
    }

    #[test]
    fn precheck_rejects_zero_port_without_probing() {
        let called = Cell::new(false);
        let err = precheck_mixed_port_sync_with(
            0,
            false,
            true,
            |_| {
                called.set(true);
                Ok(())
            },
            |_, _| {
                called.set(true);
                Ok(None)
            },
        )
        .expect_err("port 0 must fail");
        assert!(matches!(err, CoreError::InvalidInput(_)));
        assert!(!called.get());
    }

    #[test]
    fn precheck_service_mode_allows_cross_context_wsaeacces_with_only_residual_closing_sockets() {
        let res = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR)),
            |port, allow_lan| {
                assert_eq!(port, 7897);
                assert!(!allow_lan);
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 5,
                }))
            },
        );
        assert!(
            res.is_ok(),
            "residual closing sockets should not block service-mode start: {res:?}"
        );
    }

    #[test]
    fn precheck_service_mode_still_rejects_wsaeacces_when_active_listener_exists() {
        let err = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR)),
            |_, _| {
                Ok(Some(TcpPortUsage {
                    has_listener: true,
                    residual_closing_count: 5,
                }))
            },
        )
        .expect_err("active listener must still fail precheck");
        assert!(matches!(err, CoreError::PortInUse { port: 7897, .. }));
    }

    #[test]
    fn precheck_service_mode_still_rejects_excluded_port_range_with_no_tcp_entries() {
        let bind_attempts = Cell::new(0usize);
        let err = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| {
                bind_attempts.set(bind_attempts.get() + 1);
                Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR))
            },
            |_, _| {
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 0,
                }))
            },
        )
        .expect_err("persistent WSAEACCES with no TCP entries must fail as excluded/blocked port");
        assert!(matches!(err, CoreError::PortInUse { port: 7897, .. }));
        assert_eq!(
            bind_attempts.get(),
            2,
            "must retry once to rule out draining race"
        );
    }

    #[test]
    fn precheck_service_mode_succeeds_when_retry_binds_after_last_closing_socket_drains() {
        let bind_attempts = Cell::new(0usize);
        let res = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| {
                let attempt = bind_attempts.get() + 1;
                bind_attempts.set(attempt);
                if attempt == 1 {
                    Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR))
                } else {
                    Ok(())
                }
            },
            |_, _| {
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 0,
                }))
            },
        );
        assert!(res.is_ok());
        assert_eq!(bind_attempts.get(), 2);
    }

    #[test]
    fn precheck_user_mode_rejects_wsaeacces_without_bypassing() {
        let inspected = Cell::new(false);
        let err = precheck_mixed_port_sync_with(
            7897,
            false,
            false,
            |_| Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR)),
            |_, _| {
                inspected.set(true);
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 2,
                }))
            },
        )
        .expect_err("user mode must reject WSAEACCES because mihomo runs in the same user context");
        assert!(matches!(err, CoreError::PortInUse { port: 7897, .. }));
        assert!(!inspected.get());
    }

    #[test]
    fn precheck_service_mode_rejects_non_wsaeacces_and_inspection_errors() {
        let inspected = Cell::new(false);
        let addr_in_use_err = precheck_mixed_port_sync_with(
            7897,
            true,
            true,
            |_| Err(io::Error::from_raw_os_error(10048)),
            |_, _| {
                inspected.set(true);
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 1,
                }))
            },
        )
        .expect_err("WSAEADDRINUSE must fail immediately");
        assert!(matches!(
            addr_in_use_err,
            CoreError::PortInUse { port: 7897, .. }
        ));
        assert!(!inspected.get());

        let inspect_err = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR)),
            |_, _| Err(SysError::Io(io::Error::other("table unavailable"))),
        )
        .expect_err("TCP table inspection failure must fail closed");
        assert!(matches!(
            inspect_err,
            CoreError::PortInUse { port: 7897, .. }
        ));
    }

    fn pick_free_wildcard_v4_port() -> u16 {
        use std::net::Ipv4Addr;

        // Bind `0.0.0.0:0` (without `listen()`) so the OS chooses an available IPv4 port.
        let sock = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )
        .expect("create ephemeral probe socket");
        sock.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)).into())
            .expect("bind ephemeral wildcard port");
        sock.local_addr()
            .expect("read ephemeral local addr")
            .as_socket()
            .expect("IPv4 socket addr")
            .port()
    }

    #[test]
    fn probe_tcp_port_bindable_detects_loopback_and_wildcard_conflicts_without_listening() {
        use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};

        let free_port = pick_free_wildcard_v4_port();
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::LOCALHOST, free_port)))
            .expect("free loopback port should be bindable");
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::UNSPECIFIED, free_port)))
            .expect("free wildcard v4 port should be bindable");

        // An active loopback listener must cause both loopback and wildcard IPv4 probes to fail
        // without ever calling `listen()`.
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind occupied loopback");
        let port = occupied.local_addr().unwrap().port();
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .expect_err("loopback probe must detect occupied loopback port");
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
            .expect_err("wildcard probe must detect occupied loopback port");

        // IPv6 probes set `only_v6(true)`, so an IPv4-only listener on `port` must not block an
        // IPv6 probe unless IPv6 itself is unavailable on this host.
        if let Err(err) = probe_tcp_port_bindable(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))) {
            assert!(
                is_ipv6_stack_unavailable(&err),
                "unexpected IPv6 probe failure while only IPv4 loopback is bound: {err}"
            );
        }

        // When IPv6 loopback is available, an active `[::1]` listener must fail both `[::1]` and
        // `[::]` probes without calling `listen()`.
        if let Ok(v6_occupied) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
            let v6_port = v6_occupied.local_addr().unwrap().port();
            probe_tcp_port_bindable(SocketAddr::from((Ipv6Addr::LOCALHOST, v6_port)))
                .expect_err("IPv6 loopback probe must detect occupied [::1] port");
            probe_tcp_port_bindable(SocketAddr::from((Ipv6Addr::UNSPECIFIED, v6_port)))
                .expect_err("IPv6 wildcard probe must detect occupied [::1] port");
        }
    }

    #[test]
    fn probe_tcp_port_bindable_allows_same_user_time_wait_socket() {
        use std::io::Read as _;
        use std::net::{Ipv4Addr, TcpListener, TcpStream};

        let port = pick_free_wildcard_v4_port();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("bind loopback");
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect loopback");
        let (server_conn, _) = listener.accept().expect("accept loopback");
        // Closing the server end first leaves the listening port in `TIME_WAIT`.
        drop(server_conn);
        drop(listener);
        let mut buf = [0u8; 16];
        let _ = client.read(&mut buf);
        drop(client);

        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .expect("same-user TIME_WAIT must not block loopback precheck");
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
            .expect("same-user TIME_WAIT must not block wildcard precheck");
    }
}
