//! Service IPC health, installation trust and policy drift checks.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use verve_kernel::ServiceIpcClient;
use verve_sync::sha256_hex;

use super::ServiceReceipt;
use crate::coordinator::ServiceProbeResult;
use crate::service_ipc::ServiceErrorKind;
use crate::snapshot::{ServiceDriftReason, ServiceStatus};

/// Poll interval while waiting for a freshly installed `verve-service` to accept IPC handshakes.
const SERVICE_INSTALL_READY_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Returns `true` when `binary_path` resides inside a standard non-user-writable OS install
/// directory where `--trusted-dir` alone is safe and `--allow-sha256` pinning is unnecessary.
///
/// Matches `verve-service`'s `is_protected_windows_install_path` whitelist identically on Windows
/// (`%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramW6432%`, `%ProgramData%\Verve`).
pub(super) fn is_non_user_writable_install_dir(binary_path: &Path) -> bool {
    #[cfg(windows)]
    {
        let norm_win = |p: &Path| -> String {
            let raw = p.to_string_lossy().replace('/', "\\");
            let stripped = raw
                .strip_prefix(r"\\?\UNC\")
                .map(|rest| format!(r"\\{rest}"))
                .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
                .unwrap_or(raw);
            stripped.trim_end_matches('\\').to_ascii_lowercase()
        };
        let normalized = norm_win(binary_path);
        if normalized.is_empty() {
            return false;
        }
        let mut protected_roots: Vec<String> = Vec::new();
        for env_key in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(raw) = std::env::var_os(env_key)
                && !raw.is_empty()
            {
                let env_path = std::fs::canonicalize(Path::new(&raw))
                    .unwrap_or_else(|_| Path::new(&raw).to_path_buf());
                let clean = norm_win(&env_path);
                if !clean.is_empty() && !protected_roots.contains(&clean) {
                    protected_roots.push(clean);
                }
            }
        }
        if let Some(raw) = std::env::var_os("ProgramData")
            && !raw.is_empty()
        {
            let env_path = std::fs::canonicalize(Path::new(&raw))
                .unwrap_or_else(|_| Path::new(&raw).to_path_buf());
            let clean = norm_win(&env_path);
            if !clean.is_empty() {
                let verve_pd = format!("{clean}\\verve");
                if !protected_roots.contains(&verve_pd) {
                    protected_roots.push(verve_pd);
                }
            }
        }
        protected_roots.iter().any(|root| {
            normalized == *root
                || normalized
                    .strip_prefix(root.as_str())
                    .is_some_and(|rest| rest.starts_with('\\'))
        })
    }

    #[cfg(not(windows))]
    {
        let s = binary_path.to_string_lossy();
        s.starts_with("/usr/")
            || s.starts_with("/opt/")
            || s.starts_with("/Applications/")
            || s.starts_with("/Library/Application Support/Verve/")
    }
}

pub(super) async fn poll_service_ready(
    client: Option<Arc<dyn ServiceIpcClient>>,
    resolved_binary: Option<PathBuf>,
    receipt: Option<ServiceReceipt>,
    max_wait: Duration,
) -> ServiceProbeResult {
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        let probe =
            probe_service_status_detailed(client.clone(), resolved_binary.clone(), receipt.clone())
                .await;
        if matches!(probe.status, ServiceStatus::Available { .. }) {
            return probe;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return probe;
        }
        let sleep_for = SERVICE_INSTALL_READY_POLL_INTERVAL.min(deadline - now);
        tokio::time::sleep(sleep_for).await;
    }
}

pub(in crate::coordinator) async fn probe_service_status_detailed(
    client: Option<Arc<dyn ServiceIpcClient>>,
    resolved_binary: Option<PathBuf>,
    receipt: Option<ServiceReceipt>,
) -> ServiceProbeResult {
    let Some(client) = client else {
        return ServiceProbeResult {
            status: ServiceStatus::Unavailable {
                reason: Some("service IPC client is not configured".into()),
            },
            service_version: None,
            needs_repair: false,
            drift_reason: None,
            error_kind: Some(ServiceErrorKind::Unreachable),
            supports_staging: false,
            last_exit_reason: None,
            restart_count: 0,
        };
    };

    match client.query_remote_service_info().await {
        Ok(info) => {
            let expected_version = env!("CARGO_PKG_VERSION");
            let version_mismatch = info
                .service_version
                .as_deref()
                .is_some_and(|v| !v.is_empty() && v != expected_version);
            let policy_drift = match (info.policy.as_ref(), resolved_binary.as_deref()) {
                (Some(policy), Some(bin_path)) => {
                    check_service_policy_drift(policy, bin_path, receipt.as_ref()).await
                }
                _ => None,
            };
            let drift_reason = if version_mismatch {
                Some(ServiceDriftReason::VersionMismatch)
            } else {
                policy_drift
            };
            let needs_repair = drift_reason.is_some();
            let error_kind = if version_mismatch {
                Some(ServiceErrorKind::UnsupportedVersion)
            } else if policy_drift.is_some() {
                Some(ServiceErrorKind::UntrustedBinary)
            } else {
                None
            };
            ServiceProbeResult {
                status: ServiceStatus::Available {
                    running_pid: if info.status.running {
                        info.status.pid
                    } else {
                        None
                    },
                },
                service_version: info.service_version,
                needs_repair,
                drift_reason,
                error_kind,
                supports_staging: info.supports_stage_runtime,
                last_exit_reason: info.last_exit_reason,
                restart_count: info.restart_count,
            }
        }
        Err(err) => {
            let kind = ServiceErrorKind::from_kernel_error(&err);
            let drift_reason = match kind {
                ServiceErrorKind::Unauthorized => Some(ServiceDriftReason::OwnerSidMismatch),
                ServiceErrorKind::UnsupportedVersion => Some(ServiceDriftReason::VersionMismatch),
                _ => None,
            };
            ServiceProbeResult {
                status: ServiceStatus::Unavailable {
                    reason: Some(err.to_string()),
                },
                service_version: None,
                needs_repair: kind.needs_service_repair(),
                drift_reason,
                error_kind: Some(kind),
                supports_staging: false,
                last_exit_reason: None,
                restart_count: 0,
            }
        }
    }
}

/// Checks whether `bin_path` is disallowed by `policy` (moved portable directory, replaced
/// user-writable binary outside `trusted_dirs`, missing SHA-256 pin, or changed binary digest)
/// and returns the exact typed [`ServiceDriftReason`].
async fn check_service_policy_drift(
    policy: &verve_kernel::RemoteServicePolicy,
    bin_path: &Path,
    receipt: Option<&ServiceReceipt>,
) -> Option<ServiceDriftReason> {
    if !policy.trusted_dirs.is_empty() {
        let in_trusted = policy
            .trusted_dirs
            .iter()
            .any(|dir| path_is_inside_dir(bin_path, dir));
        if !in_trusted {
            return Some(ServiceDriftReason::BinaryOutsideTrustedDirs);
        }
    }

    let needs_pin = bin_path.is_file() && !is_non_user_writable_install_dir(bin_path);
    if needs_pin && policy.allow_sha256.is_empty() && policy.pinned_sha256_count == 0 {
        return Some(ServiceDriftReason::UnpinnedUserWritableBinary);
    }

    let should_check_digest = bin_path.is_file()
        && (!policy.allow_sha256.is_empty()
            || (needs_pin
                && policy.pinned_sha256_count > 0
                && receipt.and_then(|r| r.kernel_sha256.as_deref()).is_some()));

    if should_check_digest {
        let bin_clone = bin_path.to_path_buf();
        let actual = tokio::task::spawn_blocking(move || {
            std::fs::read(&bin_clone)
                .ok()
                .map(|bytes| sha256_hex(&bytes))
        })
        .await
        .ok()
        .flatten();
        if let Some(hash) = actual {
            if !policy.allow_sha256.is_empty() {
                if !policy
                    .allow_sha256
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(&hash))
                {
                    return Some(ServiceDriftReason::KernelDigestChanged);
                }
            } else if let Some(expected_hash) = receipt.and_then(|r| r.kernel_sha256.as_deref())
                && !expected_hash.eq_ignore_ascii_case(&hash)
            {
                return Some(ServiceDriftReason::KernelDigestChanged);
            }
        }
    }

    None
}

fn path_is_inside_dir(path: &Path, dir: &Path) -> bool {
    let norm = |p: &Path| -> String {
        let canonical = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let raw = canonical.to_string_lossy();
        #[cfg(windows)]
        {
            let clean = raw.replace('/', "\\").to_ascii_lowercase();
            clean
                .strip_prefix(r"\\?\")
                .unwrap_or(&clean)
                .trim_end_matches('\\')
                .to_owned()
        }
        #[cfg(not(windows))]
        {
            raw.trim_end_matches('/').to_owned()
        }
    };
    let p = norm(path);
    let d = norm(dir);
    if d.is_empty() {
        return false;
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    p == d || (p.starts_with(&d) && p.as_bytes().get(d.len()).is_some_and(|&b| b == sep as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_user_writable_install_dir_handles_verbatim_prefix_and_rejects_temp() {
        #[cfg(windows)]
        {
            if let Ok(pf) = std::env::var("ProgramFiles") {
                let normal = PathBuf::from(&pf).join("Verve").join("mihomo.exe");
                let verbatim = PathBuf::from(format!(r"\\?\{}", normal.display()));
                assert!(is_non_user_writable_install_dir(&normal));
                assert!(
                    is_non_user_writable_install_dir(&verbatim),
                    "verbatim \\\\?\\ prefix must be stripped before matching protected install dir"
                );
            }
            if let Ok(pd) = std::env::var("ProgramData") {
                let pd_verve = PathBuf::from(&pd).join("Verve").join("mihomo.exe");
                let pd_other = PathBuf::from(&pd).join("OtherApp").join("mihomo.exe");
                assert!(is_non_user_writable_install_dir(&pd_verve));
                assert!(!is_non_user_writable_install_dir(&pd_other));
            }
            assert!(!is_non_user_writable_install_dir(Path::new(
                r"D:\Apps\Verve\mihomo.exe"
            )));
            let temp_bin = std::env::temp_dir()
                .join("verve-user-bin")
                .join("mihomo.exe");
            assert!(!is_non_user_writable_install_dir(&temp_bin));
        }

        #[cfg(not(windows))]
        {
            assert!(is_non_user_writable_install_dir(Path::new(
                "/usr/local/bin/mihomo"
            )));
            assert!(!is_non_user_writable_install_dir(Path::new(
                "/tmp/user/mihomo"
            )));
        }
    }
}
