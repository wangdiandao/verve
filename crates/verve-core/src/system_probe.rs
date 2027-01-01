//! Explicit HTTP diagnostics over the system route, independent of the Mihomo API.
use std::{net::IpAddr, sync::Arc, time::Duration};

use bytes::Bytes;
use http_body_util::Empty;
use hyper::{Request, Uri, client::conn::http1};
use hyper_util::rt::TokioIo;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpStream, lookup_host},
    time::{Instant, timeout_at},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

use crate::{AppCommand, CommandBus, CoreError, ProbeTarget, ProxyCommand};

/// Stages attempted in wire order. Literal addresses skip DNS and HTTP skips TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeStage {
    /// Operating system name lookup.
    Dns,
    /// Connection to a resolved address.
    Tcp,
    /// Certificate-verified handshake.
    Tls,
    /// HEAD request through receipt of final response headers.
    Http,
}

/// Result of an attempted stage, including elapsed time on failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageResult {
    /// Stage succeeded.
    Completed(Duration),
    /// The shared deadline expired during this stage.
    Timeout(Duration),
    /// A resolver, transport or protocol error occurred.
    Failed(Duration),
}

/// Ephemeral result for the system route. The OS may route traffic through TUN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemProbeReport {
    /// Another probe occupies the shared diagnostic or latency slot.
    Busy,
    /// The active probe generation changed.
    Cancelled,
    /// Attempted stages up to and including the first failure.
    Attempted {
        /// Scheme, host and optional port only.
        origin: String,
        /// Measurements in execution order.
        stages: Vec<(ProbeStage, StageResult)>,
        /// Final HTTP status, including redirects and errors.
        status: Option<u16>,
    },
}

impl CommandBus {
    /// Sends one HEAD request over the system route with no explicit proxy or redirects.
    /// Dropping the future cancels the attempt. No results are persisted.
    pub async fn diagnose_target(
        &self,
        url: &str,
        timeout: Duration,
    ) -> Result<SystemProbeReport, CoreError> {
        let target = ProbeTarget::parse(url)?;
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::DiagnoseTarget {
                target,
                timeout,
                reply,
            })
        })
        .await
    }
}

struct Attempt {
    deadline: Instant,
    stages: Vec<(ProbeStage, StageResult)>,
}

impl Attempt {
    async fn measure<T, E>(
        &mut self,
        stage: ProbeStage,
        operation: impl Future<Output = Result<T, E>>,
    ) -> Option<T> {
        let start = Instant::now();
        let result = timeout_at(self.deadline, operation).await;
        let elapsed = start.elapsed();
        let (result, value) = match result {
            Ok(Ok(value)) => (StageResult::Completed(elapsed), Some(value)),
            Ok(Err(_)) => (StageResult::Failed(elapsed), None),
            Err(_) => (StageResult::Timeout(elapsed), None),
        };
        self.stages.push((stage, result));
        value
    }

    async fn run(&mut self, url: &reqwest::Url) -> Option<u16> {
        let host = url.host_str()?.trim_matches(['[', ']']);
        let port = url.port_or_known_default()?;
        let addresses = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![std::net::SocketAddr::new(ip, port)]
        } else {
            self.measure(ProbeStage::Dns, async {
                let addresses: Vec<_> = lookup_host((host, port)).await?.collect();
                if addresses.is_empty() {
                    return Err(std::io::ErrorKind::NotFound.into());
                }
                Ok::<_, std::io::Error>(addresses)
            })
            .await?
        };
        let tcp = self
            .measure(ProbeStage::Tcp, TcpStream::connect(addresses.as_slice()))
            .await?;
        if url.scheme() == "https" {
            let stream = self
                .measure(ProbeStage::Tls, async {
                    let name = ServerName::try_from(host.to_owned()).map_err(|_| ())?;
                    let config = ClientConfig::builder_with_provider(Arc::new(
                        tokio_rustls::rustls::crypto::ring::default_provider(),
                    ))
                    .with_safe_default_protocol_versions()
                    .map_err(|_| ())?
                    .with_root_certificates(RootCertStore::from_iter(
                        webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
                    ))
                    .with_no_client_auth();
                    TlsConnector::from(Arc::new(config))
                        .connect(name, tcp)
                        .await
                        .map_err(|_| ())
                })
                .await?;
            self.measure(ProbeStage::Http, head(stream, url)).await
        } else {
            self.measure(ProbeStage::Http, head(tcp, url)).await
        }
    }
}

async fn head(stream: impl AsyncRead + AsyncWrite + Unpin, url: &reqwest::Url) -> Result<u16, ()> {
    let uri: Uri = url.as_str().parse().map_err(|_| ())?;
    let request = Request::head(uri.path_and_query().ok_or(())?.as_str())
        .header("Host", uri.authority().ok_or(())?.as_str())
        .header("User-Agent", "Verve")
        .header("Connection", "close")
        .body(Empty::<Bytes>::new())
        .map_err(|_| ())?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| ())?;
    let response = sender.send_request(request);
    tokio::pin!(response);
    // Drive the connection in this task so cancellation drops the socket too.
    tokio::select! {
        result = &mut response => result,
        _ = connection => response.await,
    }
    .map(|response| response.status().as_u16())
    .map_err(|_| ())
}

pub(crate) async fn diagnose(target: ProbeTarget, timeout: Duration) -> SystemProbeReport {
    let (stages, status) = measure_until(&target, Instant::now() + timeout).await;
    SystemProbeReport::Attempted {
        origin: target.0.origin().ascii_serialization(),
        stages,
        status,
    }
}

pub(crate) async fn measure_until(
    target: &ProbeTarget,
    deadline: Instant,
) -> (Vec<(ProbeStage, StageResult)>, Option<u16>) {
    let mut attempt = Attempt {
        deadline,
        stages: Vec::with_capacity(4),
    };
    let status = attempt.run(&target.0).await;
    (attempt.stages, status)
}
