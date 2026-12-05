//! Kernel binary allowlist, path canonicalization, protected kernel snapshots with SHA-256
//! verification, and argument hardening.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use verve_protocol::{ProtocolErrorCode, ServicePolicySummary};

/// Allowed kernel identifier accepted by `verve-service`.
const ALLOWED_KERNEL_ID: &str = "mihomo";

/// Maximum accepted kernel binary size when snapshotting into the protected kernel directory.
const MAX_KERNEL_BINARY_BYTES: u64 = 512 * 1024 * 1024;

/// File name of the protected kernel snapshot inside the service kernel directory.
#[cfg(windows)]
pub(crate) const KERNEL_SNAPSHOT_FILE_NAME: &str = "mihomo.exe";
/// File name of the protected kernel snapshot inside the service kernel directory.
#[cfg(not(windows))]
pub(crate) const KERNEL_SNAPSHOT_FILE_NAME: &str = "mihomo";

/// Monotonic counter keeping temporary snapshot file names unique.
static SNAPSHOT_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Security policy governing which kernel binaries and directories `verve-service` may supervise.
#[derive(Debug, Clone, Default)]
pub struct SecurityPolicy {
    /// Canonical or raw directories under which kernel binaries must reside.
    pub trusted_dirs: Vec<PathBuf>,
    /// Optional lowercase/uppercase hex SHA-256 digests permitted for the kernel binary.
    ///
    /// When empty, directory membership inside non-user-writable [`Self::trusted_dirs`] is
    /// enforced without a fixed digest check (allowing smooth Mihomo upgrades inside protected
    /// install directories); when non-empty, the digest of the protected kernel snapshot must
    /// match one entry.
    pub allowed_sha256_hex: Vec<String>,
    /// Owner account recorded at install time (Windows SID string / Unix numeric uid).
    ///
    /// Besides `SYSTEM` / root and elevated administrators, only this account may connect to the
    /// service IPC endpoint and to the kernel controller endpoint.
    pub owner: Option<String>,
}

/// Validated, canonicalized arguments ready for fixed-template kernel spawning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedStartArgs {
    /// Logical kernel identifier (`"mihomo"`).
    pub kernel_id: String,
    /// Canonicalized regular-file path to the caller-supplied source kernel executable.
    ///
    /// Never executed directly: [`SecurityPolicy::snapshot_kernel`] copies it into the protected
    /// kernel directory and only that verified copy is spawned.
    pub bin_path: PathBuf,
    /// Canonicalized source working directory containing config/geo/provider assets.
    pub work_dir: PathBuf,
    /// Canonicalized source configuration file path.
    pub config_path: PathBuf,
    /// Validated control-plane endpoint identifier.
    pub ctrl_endpoint: String,
}

/// Structured validation error mapped directly to [`ProtocolErrorCode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    /// Machine-readable protocol error classification.
    pub code: ProtocolErrorCode,
    /// Human-readable reason.
    pub message: String,
}

impl ValidationError {
    fn invalid_arg(message: impl Into<String>) -> Self {
        Self {
            code: ProtocolErrorCode::InvalidArgument,
            message: message.into(),
        }
    }

    fn untrusted_binary(message: impl Into<String>) -> Self {
        Self {
            code: ProtocolErrorCode::UntrustedBinary,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            code: ProtocolErrorCode::Internal,
            message: message.into(),
        }
    }
}

impl SecurityPolicy {
    /// Builds a read-only policy summary exposed in `HandshakeAck` so `verve-core` can
    /// detect trust/directory drift and offer one-click service repair.
    pub fn summary(&self, runtime_dir: Option<&Path>) -> ServicePolicySummary {
        let trusted_dirs = self
            .trusted_dirs
            .iter()
            .map(|dir| {
                crate::supervisor::to_spawn_path(dir)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        ServicePolicySummary {
            trusted_dirs,
            pinned_sha256_count: u32::try_from(self.allowed_sha256_hex.len()).unwrap_or(u32::MAX),
            runtime_dir: runtime_dir.map(|dir| {
                crate::supervisor::to_spawn_path(dir)
                    .to_string_lossy()
                    .into_owned()
            }),
        }
    }

    /// Validates `StartKernel` inputs against the allowlist and returns canonicalized paths.
    pub fn validate_start(
        &self,
        kernel_id: &str,
        bin_path: &str,
        work_dir: &str,
        config_path: &str,
        ctrl_endpoint: &str,
    ) -> Result<ValidatedStartArgs, ValidationError> {
        if kernel_id != ALLOWED_KERNEL_ID {
            return Err(ValidationError::invalid_arg(format!(
                "unsupported kernel_id '{kernel_id}' (expected '{ALLOWED_KERNEL_ID}')"
            )));
        }

        validate_ctrl_endpoint(ctrl_endpoint)?;

        let canon_bin = self.validate_binary_path(bin_path)?;
        let canon_work_dir = validate_existing_dir(work_dir, "work_dir")?;
        let canon_config = validate_existing_file(config_path, "config_path")?;

        Ok(ValidatedStartArgs {
            kernel_id: kernel_id.to_owned(),
            bin_path: canon_bin,
            work_dir: canon_work_dir,
            config_path: canon_config,
            ctrl_endpoint: ctrl_endpoint.to_owned(),
        })
    }

    /// Validates an existing configuration file path (used by `RestartKernel`).
    pub fn validate_config_path(&self, config_path: &str) -> Result<PathBuf, ValidationError> {
        validate_existing_file(config_path, "config_path")
    }

    /// Validates `StageRuntime` caller paths (`config_path` and `work_dir`), rejecting symlinks
    /// and reparse points before staging into the service-private runtime directory.
    pub fn validate_stage_inputs(
        &self,
        config_path: &Path,
        work_dir: &Path,
    ) -> Result<(PathBuf, PathBuf), ValidationError> {
        let cfg_str = config_path.to_str().ok_or_else(|| {
            ValidationError::invalid_arg("config_path contains non-UTF-8 characters")
        })?;
        let dir_str = work_dir.to_str().ok_or_else(|| {
            ValidationError::invalid_arg("work_dir contains non-UTF-8 characters")
        })?;
        let canon_config = validate_existing_file(cfg_str, "config_path")?;
        let canon_work_dir = validate_existing_dir(dir_str, "work_dir")?;
        Ok((canon_config, canon_work_dir))
    }

    fn validate_binary_path(&self, bin_path: &str) -> Result<PathBuf, ValidationError> {
        if bin_path.trim().is_empty() || bin_path.contains('\0') {
            return Err(ValidationError::untrusted_binary(
                "binary path is empty or contains NUL bytes",
            ));
        }
        if self.trusted_dirs.is_empty() {
            return Err(ValidationError::untrusted_binary(
                "no trusted binary directories configured",
            ));
        }

        let raw_bin = Path::new(bin_path);
        if crate::platform::is_reparse_or_symlink(raw_bin) {
            return Err(ValidationError::untrusted_binary(format!(
                "binary path '{}' is a symlink or reparse point",
                raw_bin.display()
            )));
        }

        let canon_bin = std::fs::canonicalize(raw_bin).map_err(|err| {
            ValidationError::untrusted_binary(format!(
                "failed to canonicalize binary path '{bin_path}': {err}"
            ))
        })?;
        let meta = std::fs::metadata(&canon_bin).map_err(|err| {
            ValidationError::untrusted_binary(format!("failed to stat binary path: {err}"))
        })?;
        if !meta.is_file() {
            return Err(ValidationError::untrusted_binary(
                "kernel binary path is not a regular file",
            ));
        }

        let inside_trusted = self.trusted_dirs.iter().any(|dir| {
            let Ok(canon_dir) = std::fs::canonicalize(dir) else {
                return false;
            };
            canon_dir.is_dir() && canon_bin != canon_dir && canon_bin.starts_with(&canon_dir)
        });
        if !inside_trusted {
            return Err(ValidationError::untrusted_binary(format!(
                "binary '{}' is outside configured trusted directories",
                canon_bin.display()
            )));
        }

        // Path-based policy only: content is verified on the protected snapshot (see
        // `snapshot_kernel`) so a swap after this check can never reach the spawned process.
        if self.allowed_sha256_hex.is_empty()
            && crate::platform::is_unprivileged_user_writable_path(&canon_bin)
        {
            return Err(ValidationError::untrusted_binary(format!(
                "binary '{}' resides in an unprivileged user-writable directory and requires explicit --allow-sha256 pinning; re-run the service install / repair from Verve to pin it",
                canon_bin.display()
            )));
        }

        Ok(canon_bin)
    }

    /// Copies the validated source kernel binary into the protected `kernel_dir`, hashing the
    /// exact bytes written, and returns the path of the verified snapshot.
    ///
    /// The snapshot directory is writable only by `SYSTEM` / root (and administrators on
    /// Windows), so the returned file cannot be swapped between verification and spawn. When
    /// [`Self::allowed_sha256_hex`] is non-empty the snapshot digest must match a pinned entry.
    pub fn snapshot_kernel(
        &self,
        source: &Path,
        kernel_dir: &Path,
    ) -> Result<PathBuf, ValidationError> {
        crate::platform::ensure_protected_dir(kernel_dir).map_err(|err| {
            ValidationError::internal(format!(
                "failed to prepare protected kernel directory '{}': {err}",
                kernel_dir.display()
            ))
        })?;
        #[cfg(windows)]
        crate::platform::sweep_displaced_binaries(kernel_dir);

        let dest = kernel_dir.join(KERNEL_SNAPSHOT_FILE_NAME);

        // Fast path: when the protected snapshot already holds exactly the source bytes, keep it
        // instead of rewriting the executable (and having antivirus re-scan it) on every start.
        // Safety does not depend on the source: the digest checked below is the digest of the
        // protected file that is actually executed.
        if let Ok(existing) = compute_sha256_hex(&dest)
            && compute_sha256_hex(source).is_ok_and(|current| current == existing)
        {
            self.check_pinned_digest(source, &existing)?;
            return Ok(dest);
        }

        let seq = SNAPSHOT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = kernel_dir.join(format!(
            ".{KERNEL_SNAPSHOT_FILE_NAME}.{}.{seq}.tmp",
            std::process::id()
        ));
        let digest = match copy_and_hash(source, &tmp_path) {
            Ok(digest) => digest,
            Err(err) => {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err);
            }
        };

        if let Err(err) = self.check_pinned_digest(source, &digest) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = install_snapshot(&tmp_path, &dest) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(ValidationError::internal(format!(
                "failed to install kernel snapshot '{}': {err}",
                dest.display()
            )));
        }
        tracing::info!(
            source = %source.display(),
            snapshot = %dest.display(),
            sha256 = %digest,
            "staged verified kernel snapshot"
        );
        Ok(dest)
    }

    /// Rejects `digest` (of the protected snapshot) when pins are configured and none matches.
    fn check_pinned_digest(&self, source: &Path, digest: &str) -> Result<(), ValidationError> {
        if self.allowed_sha256_hex.is_empty()
            || self
                .allowed_sha256_hex
                .iter()
                .any(|allowed| allowed.trim().eq_ignore_ascii_case(digest))
        {
            return Ok(());
        }
        Err(ValidationError::untrusted_binary(format!(
            "kernel binary '{}' has SHA-256 {digest}, which is not approved by this service installation ({} pinned digest(s)). The Mihomo binary changed after the service was installed (for example after a kernel update); re-run the service install / repair from Verve to approve the new binary (requires administrator approval)",
            source.display(),
            self.allowed_sha256_hex.len()
        )))
    }
}

/// Copies `source` into a freshly created `dest` while hashing exactly the bytes written.
fn copy_and_hash(source: &Path, dest: &Path) -> Result<String, ValidationError> {
    let mut src_opts = OpenOptions::new();
    src_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        src_opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut src = src_opts.open(source).map_err(|err| {
        ValidationError::untrusted_binary(format!(
            "failed to open kernel binary '{}': {err}",
            source.display()
        ))
    })?;
    let meta = src.metadata().map_err(|err| {
        ValidationError::untrusted_binary(format!("failed to stat opened kernel binary: {err}"))
    })?;
    if !meta.is_file() {
        return Err(ValidationError::untrusted_binary(
            "kernel binary path is not a regular file",
        ));
    }
    if meta.len() > MAX_KERNEL_BINARY_BYTES {
        return Err(ValidationError::untrusted_binary(format!(
            "kernel binary exceeds maximum size of {MAX_KERNEL_BINARY_BYTES} bytes"
        )));
    }

    let mut dst_opts = OpenOptions::new();
    dst_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        dst_opts.mode(0o700).custom_flags(libc::O_NOFOLLOW);
    }
    let mut dst = dst_opts.open(dest).map_err(|err| {
        ValidationError::internal(format!(
            "failed to create kernel snapshot '{}': {err}",
            dest.display()
        ))
    })?;

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let read = src.read(&mut buf).map_err(|err| {
            ValidationError::untrusted_binary(format!("failed to read kernel binary: {err}"))
        })?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > MAX_KERNEL_BINARY_BYTES {
            return Err(ValidationError::untrusted_binary(format!(
                "kernel binary exceeds maximum size of {MAX_KERNEL_BINARY_BYTES} bytes"
            )));
        }
        hasher.update(&buf[..read]);
        dst.write_all(&buf[..read]).map_err(|err| {
            ValidationError::internal(format!("failed to write kernel snapshot: {err}"))
        })?;
    }
    dst.sync_all().map_err(|err| {
        ValidationError::internal(format!("failed to flush kernel snapshot: {err}"))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        dst.set_permissions(std::fs::Permissions::from_mode(0o755))
            .map_err(|err| {
                ValidationError::internal(format!(
                    "failed to set kernel snapshot permissions: {err}"
                ))
            })?;
    }
    Ok(hex_digest(hasher))
}

/// Atomically moves a verified temporary snapshot over `dest`, displacing a still-mapped old
/// kernel image on Windows.
fn install_snapshot(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        crate::platform::replace_file_with_displace(tmp, dest)
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp, dest)
    }
}

fn hex_digest(hasher: Sha256) -> String {
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Valid platform kernel controller endpoint used by unit tests.
#[cfg(all(test, windows))]
pub(crate) const TEST_CTRL_ENDPOINT: &str = r"\\.\pipe\verve-mihomo-test";
/// Valid platform kernel controller endpoint used by unit tests.
#[cfg(all(test, not(windows)))]
pub(crate) const TEST_CTRL_ENDPOINT: &str = "/tmp/verve-mihomo-test.sock";

/// Validates the kernel controller endpoint the service pins with `-ext-ctl-pipe` /
/// `-ext-ctl-unix`, confining it to the Verve kernel namespace so the privileged kernel cannot be
/// made to squat on foreign pipe names or unlink/bind arbitrary filesystem paths.
fn validate_ctrl_endpoint(ctrl_endpoint: &str) -> Result<(), ValidationError> {
    #[cfg(windows)]
    {
        if !crate::path_guard::is_valid_kernel_pipe_name(ctrl_endpoint) {
            return Err(ValidationError::invalid_arg(format!(
                "ctrl_endpoint '{}' must be a Named Pipe of the form {}<[A-Za-z0-9_-]>",
                ctrl_endpoint.escape_debug(),
                crate::path_guard::KERNEL_PIPE_PREFIX
            )));
        }
    }
    #[cfg(not(windows))]
    {
        if !crate::path_guard::is_valid_kernel_socket_path(ctrl_endpoint) {
            return Err(ValidationError::invalid_arg(format!(
                "ctrl_endpoint '{}' must be an absolute socket path named {}<[A-Za-z0-9_-]>{}",
                ctrl_endpoint.escape_debug(),
                crate::path_guard::KERNEL_SOCKET_NAME_PREFIX,
                crate::path_guard::KERNEL_SOCKET_NAME_SUFFIX
            )));
        }
        let path = Path::new(ctrl_endpoint);
        // Mihomo unlinks an existing entry before binding: only replace stale sockets.
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            use std::os::unix::fs::FileTypeExt;
            if !meta.file_type().is_socket() {
                return Err(ValidationError::invalid_arg(format!(
                    "ctrl_endpoint '{}' already exists and is not a socket",
                    path.display()
                )));
            }
        }
        let parent_ok = path
            .parent()
            .and_then(|parent| std::fs::symlink_metadata(parent).ok())
            .is_some_and(|meta| meta.is_dir());
        if !parent_ok {
            return Err(ValidationError::invalid_arg(format!(
                "ctrl_endpoint parent directory of '{}' must be an existing non-symlink directory",
                path.display()
            )));
        }
    }
    Ok(())
}

fn validate_existing_dir(raw: &str, label: &str) -> Result<PathBuf, ValidationError> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(ValidationError::invalid_arg(format!(
            "{label} must not be empty or contain NUL bytes"
        )));
    }
    let raw_path = Path::new(raw);
    if crate::platform::is_reparse_or_symlink(raw_path) {
        return Err(ValidationError::invalid_arg(format!(
            "{label} '{raw}' must not be a symlink or reparse point"
        )));
    }
    let canon = std::fs::canonicalize(raw_path).map_err(|err| {
        ValidationError::invalid_arg(format!("{label} '{raw}' cannot be resolved: {err}"))
    })?;
    if !canon.is_dir() {
        return Err(ValidationError::invalid_arg(format!(
            "{label} '{}' is not a directory",
            canon.display()
        )));
    }
    Ok(canon)
}

fn validate_existing_file(raw: &str, label: &str) -> Result<PathBuf, ValidationError> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(ValidationError::invalid_arg(format!(
            "{label} must not be empty or contain NUL bytes"
        )));
    }
    let raw_path = Path::new(raw);
    if crate::platform::is_reparse_or_symlink(raw_path) {
        return Err(ValidationError::invalid_arg(format!(
            "{label} '{raw}' must not be a symlink or reparse point"
        )));
    }
    let canon = std::fs::canonicalize(raw_path).map_err(|err| {
        ValidationError::invalid_arg(format!("{label} '{raw}' cannot be resolved: {err}"))
    })?;
    if !canon.is_file() {
        return Err(ValidationError::invalid_arg(format!(
            "{label} '{}' is not a regular file",
            canon.display()
        )));
    }
    Ok(canon)
}

/// Computes the lowercase hexadecimal SHA-256 digest of the file at `path`.
pub(crate) fn compute_sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hex_digest(hasher))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn rejects_binary_outside_trusted_dirs_and_traversal() {
        let trusted = TempDir::new().unwrap();
        let untrusted = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();

        let outside_bin = untrusted.path().join("mihomo.bin");
        std::fs::write(&outside_bin, b"fake-binary").unwrap();

        let cfg = work_dir.path().join("config.yaml");
        std::fs::write(&cfg, b"port: 7890\n").unwrap();

        let policy = SecurityPolicy {
            trusted_dirs: vec![trusted.path().to_path_buf()],
            allowed_sha256_hex: Vec::new(),
            owner: None,
        };

        // Direct outside path rejected.
        let err = policy
            .validate_start(
                "mihomo",
                outside_bin.to_str().unwrap(),
                work_dir.path().to_str().unwrap(),
                cfg.to_str().unwrap(),
                TEST_CTRL_ENDPOINT,
            )
            .expect_err("outside binary must be rejected");
        assert_eq!(err.code, ProtocolErrorCode::UntrustedBinary);

        // Path traversal escaping trusted_dir rejected.
        let traversal = trusted
            .path()
            .join("..")
            .join(untrusted.path().file_name().unwrap())
            .join("mihomo.bin");
        let err_traversal = policy
            .validate_start(
                "mihomo",
                traversal.to_str().unwrap(),
                work_dir.path().to_str().unwrap(),
                cfg.to_str().unwrap(),
                TEST_CTRL_ENDPOINT,
            )
            .expect_err("traversal binary must be rejected");
        assert_eq!(err_traversal.code, ProtocolErrorCode::UntrustedBinary);
    }

    #[test]
    fn rejects_controller_endpoints_outside_the_kernel_namespace() {
        let work_dir = TempDir::new().unwrap();
        let cfg = work_dir.path().join("config.yaml");
        std::fs::write(&cfg, b"port: 7890\n").unwrap();
        let policy = SecurityPolicy::default();
        #[cfg(windows)]
        let bad_endpoints = ["pipe://test", r"\\.\pipe\verve-service", r"\\.\pipe\other"];
        #[cfg(not(windows))]
        let bad_endpoints = [
            "/etc/passwd",
            "relative/verve-mihomo-x.sock",
            "/tmp/../etc/verve-mihomo-x.sock",
        ];
        for endpoint in bad_endpoints {
            let err = policy
                .validate_start(
                    "mihomo",
                    cfg.to_str().unwrap(),
                    work_dir.path().to_str().unwrap(),
                    cfg.to_str().unwrap(),
                    endpoint,
                )
                .expect_err("foreign controller endpoint must be rejected");
            assert_eq!(err.code, ProtocolErrorCode::InvalidArgument, "{endpoint}");
            assert!(err.message.contains("ctrl_endpoint"), "{}", err.message);
        }
    }

    #[test]
    fn snapshot_enforces_sha256_allowlist_on_the_copied_bytes() {
        let trusted = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();
        let runtime = TempDir::new().unwrap();
        let kernel_dir = runtime.path().join("kernel");

        let bin_path = trusted.path().join("mihomo");
        let mut f = File::create(&bin_path).unwrap();
        f.write_all(b"trusted-mihomo-payload").unwrap();
        f.flush().unwrap();
        drop(f);

        let cfg_path = work_dir.path().join("active.yaml");
        std::fs::write(&cfg_path, b"mixed-port: 7890\n").unwrap();

        let expected_hex = compute_sha256_hex(&bin_path).unwrap();

        // Wrong SHA-256: path validation passes but the snapshot is rejected and removed.
        let bad_policy = SecurityPolicy {
            trusted_dirs: vec![trusted.path().to_path_buf()],
            allowed_sha256_hex: vec!["00".repeat(32)],
            owner: None,
        };
        let validated = bad_policy
            .validate_start(
                "mihomo",
                bin_path.to_str().unwrap(),
                work_dir.path().to_str().unwrap(),
                cfg_path.to_str().unwrap(),
                TEST_CTRL_ENDPOINT,
            )
            .expect("path validation is content-agnostic");
        let err = bad_policy
            .snapshot_kernel(&validated.bin_path, &kernel_dir)
            .expect_err("mismatched sha256 must be rejected");
        assert_eq!(err.code, ProtocolErrorCode::UntrustedBinary);
        assert!(err.message.contains(&expected_hex));
        assert!(err.message.contains("repair"));
        assert!(!kernel_dir.join(KERNEL_SNAPSHOT_FILE_NAME).exists());
        assert_eq!(std::fs::read_dir(&kernel_dir).unwrap().count(), 0);

        // Matching uppercase SHA-256 accepted; the snapshot is a byte-identical copy.
        let good_policy = SecurityPolicy {
            trusted_dirs: vec![trusted.path().to_path_buf()],
            allowed_sha256_hex: vec![expected_hex.to_ascii_uppercase()],
            owner: None,
        };
        let snapshot = good_policy
            .snapshot_kernel(&validated.bin_path, &kernel_dir)
            .expect("matching trusted binary must be snapshotted");
        assert_eq!(snapshot, kernel_dir.join(KERNEL_SNAPSHOT_FILE_NAME));
        assert_eq!(compute_sha256_hex(&snapshot).unwrap(), expected_hex);

        // An unchanged source reuses the existing snapshot instead of rewriting the executable.
        let first_mtime = std::fs::metadata(&snapshot).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let again = good_policy
            .snapshot_kernel(&validated.bin_path, &kernel_dir)
            .expect("unchanged binary must be reused");
        assert_eq!(again, snapshot);
        assert_eq!(
            std::fs::metadata(&snapshot).unwrap().modified().unwrap(),
            first_mtime
        );

        // Swapping the source after the snapshot never changes what would be executed.
        std::fs::write(&bin_path, b"malicious-swap").unwrap();
        assert_eq!(compute_sha256_hex(&snapshot).unwrap(), expected_hex);
        let err = good_policy
            .snapshot_kernel(&validated.bin_path, &kernel_dir)
            .expect_err("swapped source must fail verification on re-snapshot");
        assert_eq!(err.code, ProtocolErrorCode::UntrustedBinary);
        assert_eq!(compute_sha256_hex(&snapshot).unwrap(), expected_hex);

        // Unsupported kernel_id rejected with InvalidArgument.
        let bad_kernel = good_policy
            .validate_start(
                "evil-sh",
                bin_path.to_str().unwrap(),
                work_dir.path().to_str().unwrap(),
                cfg_path.to_str().unwrap(),
                TEST_CTRL_ENDPOINT,
            )
            .expect_err("unknown kernel_id must be rejected");
        assert_eq!(bad_kernel.code, ProtocolErrorCode::InvalidArgument);
    }

    #[test]
    fn rejects_unpinned_binary_in_user_writable_directory() {
        let trusted = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();

        let bin_path = trusted.path().join("mihomo.exe");
        std::fs::write(&bin_path, b"user-writable-binary").unwrap();

        let cfg_path = work_dir.path().join("active.yaml");
        std::fs::write(&cfg_path, b"mixed-port: 7897\n").unwrap();

        // Without SHA-256 pinning, a binary under TempDir (%TEMP% / /tmp) must be rejected.
        let unpinned = SecurityPolicy {
            trusted_dirs: vec![trusted.path().to_path_buf()],
            allowed_sha256_hex: Vec::new(),
            owner: None,
        };
        let err = unpinned
            .validate_start(
                "mihomo",
                bin_path.to_str().unwrap(),
                work_dir.path().to_str().unwrap(),
                cfg_path.to_str().unwrap(),
                TEST_CTRL_ENDPOINT,
            )
            .expect_err("unpinned binary in user-writable temp directory must be rejected");
        assert_eq!(err.code, ProtocolErrorCode::UntrustedBinary);
        assert!(err.message.contains("allow-sha256"));

        // With explicit SHA-256 pinning, the same binary is accepted.
        let digest = compute_sha256_hex(&bin_path).unwrap();
        let pinned = SecurityPolicy {
            trusted_dirs: vec![trusted.path().to_path_buf()],
            allowed_sha256_hex: vec![digest],
            owner: None,
        };
        assert!(
            pinned
                .validate_start(
                    "mihomo",
                    bin_path.to_str().unwrap(),
                    work_dir.path().to_str().unwrap(),
                    cfg_path.to_str().unwrap(),
                    TEST_CTRL_ENDPOINT,
                )
                .is_ok()
        );
    }

    #[test]
    fn policy_summary_reports_trusted_dirs_and_pin_count() {
        let policy = SecurityPolicy {
            trusted_dirs: vec![PathBuf::from(r"C:\Program Files\Verve")],
            allowed_sha256_hex: vec!["ab".repeat(32)],
            owner: Some("S-1-5-21-1-2-3-1001".into()),
        };
        let summary = policy.summary(Some(Path::new(r"C:\ProgramData\Verve\service-runtime")));
        assert_eq!(summary.trusted_dirs.len(), 1);
        assert_eq!(summary.pinned_sha256_count, 1);
        assert!(summary.runtime_dir.is_some());
    }
}
