//! On-demand checks against a disposable Mihomo instance, independent of the active kernel.
use crate::{CommandBus, CoreError};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use verve_kernel::{
    ControlEndpoint, DirectProcessSupervisor, ProxyKernel, ProxyMode, TelemetryEvent, TelemetryKind,
};
use verve_kernel_mihomo::{MihomoKernel, MihomoKernelConfig};

/// Each check represents an observed operation, not a version-based assumption.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Check {
    /// Synthetic YAML accepted by the executable.
    Validate,
    /// Local controller responds with version and groups.
    Controller,
    /// Reload changes mode, confirmed by readback.
    Reload,
    /// Group selection changes the active outbound.
    Select,
    /// Read a known routing rule.
    Rules,
    /// Read the fixture's proxy provider.
    Providers,
    /// Receive a live connections frame.
    Connections,
    /// Resolve an address from the loopback DNS fixture.
    Dns,
}

/// A single trial, invalidated when its file changes.
#[derive(Debug, Clone)]
pub struct Report {
    path: PathBuf,
    digest: [u8; 32],
    version: Option<String>,
    results: Vec<(Check, bool)>,
}

impl Report {
    /// The exact candidate selected by the user.
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Controller-reported version, if available.
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }
    /// Completed checks in order. Remaining probes are skipped after a startup failure.
    pub fn results(&self) -> &[(Check, bool)] {
        &self.results
    }
    async fn verify(&self) -> Result<std::fs::File, CoreError> {
        if !self.can_apply() {
            return Err(CoreError::KernelCheckExpired);
        }
        let (guard, actual) = open_candidate(&self.path)
            .await
            .map_err(|_| CoreError::KernelCheckExpired)?;
        if actual != self.digest {
            return Err(CoreError::KernelCheckExpired);
        }
        Ok(guard)
    }

    /// The minimum control contract for changing the desktop kernel.
    pub fn can_apply(&self) -> bool {
        [
            Check::Validate,
            Check::Controller,
            Check::Reload,
            Check::Select,
        ]
        .iter()
        .all(|c| self.results.contains(&(*c, true)))
    }
}

// Windows denies writes and replacement while the probe or the commit owns this handle.
async fn open_candidate(path: &Path) -> Result<(std::fs::File, [u8; 32]), CoreError> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut options = std::fs::File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            options.share_mode(FILE_SHARE_READ);
        }
        let mut file = options.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        let mut hash = Sha256::new();
        let mut chunk = [0; 16 * 1024];
        loop {
            let n = std::io::Read::read(&mut file, &mut chunk)?;
            if n == 0 {
                break;
            }
            hash.update(&chunk[..n]);
        }
        Ok::<_, std::io::Error>((file, hash.finalize().into()))
    })
    .await
    .map_err(|e| CoreError::InvalidInput(e.to_string()))?
    .map_err(|e| CoreError::InvalidInput(e.to_string()))
}

impl CommandBus {
    /// Runs the user-confirmed executable without blocking the coordinator or touching user YAML.
    pub async fn check_mihomo(&self, path: PathBuf) -> Result<Report, CoreError> {
        probe(path).await
    }

    /// Rechecks the candidate immediately before submitting its path.
    pub async fn apply_checked_mihomo(&self, report: Report) -> Result<(), CoreError> {
        let _guard = report.verify().await?;
        self.set_mihomo_binary_path(Some(report.path)).await
    }
}

async fn probe(path: PathBuf) -> Result<Report, CoreError> {
    if !path.is_absolute()
        || (cfg!(windows)
            && !path
                .extension()
                .is_some_and(|v| v.eq_ignore_ascii_case("exe")))
    {
        return Err(CoreError::InvalidInput(
            "expected an absolute Mihomo executable path".into(),
        ));
    }
    let (_guard, digest) = open_candidate(&path).await?;
    let mut report = Report {
        digest,
        path,
        version: None,
        results: vec![],
    };
    let dir = tempfile::tempdir().map_err(|e| CoreError::InvalidInput(e.to_string()))?;
    let config = dir.path().join("probe.yaml");
    let endpoint =
        ControlEndpoint::default_for_session(&format!("check-{:016x}", rand::random::<u64>()));
    let dns = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .map_err(|e| CoreError::InvalidInput(e.to_string()))?;
    let server = dns
        .local_addr()
        .map_err(|e| CoreError::InvalidInput(e.to_string()))?;
    std::fs::write(
        dir.path().join("provider.yaml"),
        "proxies:\n  - {name: fixture, type: http, server: 127.0.0.1, port: 1}\n",
    )
    .map_err(|e| CoreError::InvalidInput(e.to_string()))?;
    let mut fixture = serde_json::json!({
        "mode":"rule","ipv6":false,"allow-lan":false,"tun":{"enable":false},
        "profile":{"store-selected":false},
        "dns":{"enable":true,"nameserver":[server.to_string()]},
        "proxy-providers":{"Fixture":{"type":"file","path":"./provider.yaml","health-check":{"enable":false}}},
        "proxy-groups":[{"name":"Check","type":"select","proxies":["DIRECT","REJECT"],"use":["Fixture"]}],
        "rules":["MATCH,Check"]
    });
    match &endpoint {
        ControlEndpoint::NamedPipe(name) => {
            fixture["external-controller-pipe"] = name.clone().into()
        }
        ControlEndpoint::UnixSocket(path) => {
            fixture["external-controller-unix"] = path.to_string_lossy().as_ref().into()
        }
    }
    std::fs::write(&config, fixture.to_string())
        .map_err(|e| CoreError::InvalidInput(e.to_string()))?;
    let kernel = MihomoKernel::new(MihomoKernelConfig {
        endpoint,
        binary_path: report.path.clone(),
        work_dir: dir.path().to_owned(),
        preflight_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(2),
        reload_timeout: Duration::from_secs(4),
        ..Default::default()
    });
    let valid = kernel.validate_config(&config).await.is_ok();
    report.results.push((Check::Validate, valid));
    if !valid {
        return Ok(report);
    }
    let mut process = DirectProcessSupervisor::new();
    process.start(&report.path, dir.path(), &config).await?;
    let result = run_checks(&kernel, &config, &mut report, &dns, fixture).await;
    process.stop().await?;
    result?;
    Ok(report)
}

async fn run_checks(
    kernel: &MihomoKernel,
    config: &Path,
    report: &mut Report,
    dns: &tokio::net::UdpSocket,
    mut fixture: serde_json::Value,
) -> Result<(), CoreError> {
    let version = kernel
        .wait_until_ready(Duration::from_secs(5))
        .await
        .ok()
        .filter(|v| !v.trim().is_empty());
    report.results.push((Check::Controller, version.is_some()));
    let Some(version) = version else {
        return Ok(());
    };
    report.version = Some(
        version
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect(),
    );
    fixture["mode"] = "global".into();
    std::fs::write(config, fixture.to_string())
        .map_err(|e| CoreError::InvalidInput(e.to_string()))?;
    let reload = kernel.reload_config(config).await.is_ok()
        && matches!(kernel.fetch_config().await, Ok(Some(read)) if read.mode==Some(ProxyMode::Global));
    report.results.push((Check::Reload, reload));
    let selected = kernel.select_proxy("Check", "REJECT").await.is_ok()
        && kernel.fetch_proxies().await.is_ok_and(|t| {
            t.groups
                .iter()
                .any(|g| g.name == "Check" && g.now.as_deref() == Some("REJECT"))
        });
    report.results.push((Check::Select, selected));
    let (rules, providers, dns, connections) = tokio::join!(
        kernel.fetch_rules(),
        kernel.fetch_proxy_providers(),
        check_dns(kernel, dns),
        tokio::time::timeout(Duration::from_secs(3), async {
            let Ok(mut stream) = kernel.open_telemetry(TelemetryKind::Connections).await else {
                return false;
            };
            matches!(
                stream.next().await,
                Some(Ok(TelemetryEvent::Connections { .. }))
            )
        })
    );
    report.results.extend([
        (
            Check::Rules,
            rules.is_ok_and(|r| r.rules.iter().any(|rule| rule.proxy == "Check")),
        ),
        (
            Check::Providers,
            providers.is_ok_and(|p| p.iter().any(|v| v.name == "Fixture")),
        ),
        (Check::Connections, connections.unwrap_or(false)),
        (Check::Dns, dns),
    ]);
    Ok(())
}

// Respond only to the fixture's A query, using a documentation address. The biased
// select drops the local responder as soon as the API request completes.
async fn check_dns(kernel: &MihomoKernel, socket: &tokio::net::UdpSocket) -> bool {
    let respond = async {
        let mut buf = [0; 512];
        while let Ok((n, peer)) = socket.recv_from(&mut buf).await {
            const QUERY: &[u8] = b"\x0bverve-check\x07invalid\x00\x00\x01\x00\x01";
            if !buf[..n].get(12..).is_some_and(|v| v.starts_with(QUERY)) {
                continue;
            }
            let mut response = buf[..2].to_vec();
            response.extend_from_slice(&[0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
            response.extend_from_slice(QUERY);
            response.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, 192, 0, 2, 1]);
            if socket.send_to(&response, peer).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        biased;
        answer=kernel.query_dns("verve-check.invalid","A")=>answer.is_ok_and(|q|q.status==0 && q.answers.iter().any(|a|a.data=="192.0.2.1")),
        ()=respond=>false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn rejects_missing_and_relative_executables() {
        assert!(probe(PathBuf::from("mihomo.exe")).await.is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(probe(dir.path().join("missing.exe")).await.is_err());
    }

    #[tokio::test]
    async fn evidence_requires_all_control_checks_and_unchanged_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.exe");
        std::fs::write(&path, b"first").unwrap();
        let mut report = Report {
            digest: open_candidate(&path).await.unwrap().1,
            path,
            version: None,
            results: vec![
                (Check::Validate, true),
                (Check::Controller, true),
                (Check::Reload, true),
            ],
        };
        assert!(report.verify().await.is_err());
        report
            .results
            .extend([(Check::Select, true), (Check::Providers, false)]);
        report.verify().await.unwrap();
        std::fs::write(&report.path, b"other").unwrap();
        assert!(report.verify().await.is_err());
        report.results[0].1 = false;
        assert!(!report.can_apply());
    }

    #[tokio::test]
    async fn pinned_sidecar_contract() {
        let Some(path) = std::env::var_os("VERVE_MIHOMO_BIN") else {
            return;
        };
        let report = probe(PathBuf::from(path)).await.unwrap();
        assert!(report.can_apply(), "{report:?}");
        assert_eq!(report.results.len(), 8);
        assert!(report.results.iter().all(|(_, ok)| *ok), "{report:?}");
    }
}
