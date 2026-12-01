//! Discovery helpers for locating the Mihomo kernel executable.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Environment variable overriding the Mihomo binary path.
const ENV_MIHOMO_BIN: &str = "VERVE_MIHOMO_BIN";

#[cfg(windows)]
const CANDIDATE_NAMES: &[&str] = &["mihomo.exe", "verge-mihomo.exe"];

#[cfg(not(windows))]
const CANDIDATE_NAMES: &[&str] = &["mihomo", "verge-mihomo"];

#[cfg(windows)]
const STANDARD_INSTALL_PATHS: &[&str] = &[r"C:\Program Files\Clash Verge\verge-mihomo.exe"];

#[cfg(target_os = "macos")]
const STANDARD_INSTALL_PATHS: &[&str] = &[
    "/opt/homebrew/bin/mihomo",
    "/usr/local/bin/mihomo",
    "/usr/bin/mihomo",
];

#[cfg(all(unix, not(target_os = "macos")))]
const STANDARD_INSTALL_PATHS: &[&str] = &["/usr/local/bin/mihomo", "/usr/bin/mihomo"];

/// Resolved Mihomo kernel executable path and the source tier that matched.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "source", content = "path", rename_all = "snake_case")]
pub enum MihomoBinaryResolution {
    /// Explicitly configured path (`local.mihomo_binary_path`) or `VERVE_MIHOMO_BIN` override.
    Custom(PathBuf),
    /// Bundled sibling sidecar located next to the current Verve executable.
    Sidecar(PathBuf),
    /// Discovered from `PATH` or platform standard installation directories.
    SystemPath(PathBuf),
    /// No usable Mihomo executable was found.
    #[default]
    NotFound,
}

impl MihomoBinaryResolution {
    /// Returns the resolved executable path, if any.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Custom(path) | Self::Sidecar(path) | Self::SystemPath(path) => {
                Some(path.as_path())
            }
            Self::NotFound => None,
        }
    }

    /// Consumes this resolution and returns the resolved executable path, if any.
    #[must_use]
    pub fn into_path(self) -> Option<PathBuf> {
        match self {
            Self::Custom(path) | Self::Sidecar(path) | Self::SystemPath(path) => Some(path),
            Self::NotFound => None,
        }
    }

    /// Returns `true` when an executable Mihomo binary was found.
    #[must_use]
    pub const fn is_found(&self) -> bool {
        !matches!(self, Self::NotFound)
    }
}

/// Resolves an executable Mihomo binary path together with its discovery source tier.
///
/// Lookup order:
/// 1. `configured` (`local.mihomo_binary_path`) if `Some(path)` and `path.is_file()` -> [`MihomoBinaryResolution::Custom`].
/// 2. `VERVE_MIHOMO_BIN` environment variable if set and pointing to a file -> [`MihomoBinaryResolution::Custom`].
/// 3. Sibling sidecar binary next to the current executable (`current_exe().parent()`) -> [`MihomoBinaryResolution::Sidecar`].
/// 4. `PATH` entries for `mihomo` or `verge-mihomo` (with `.exe` on Windows) -> [`MihomoBinaryResolution::SystemPath`].
/// 5. Platform standard installation paths (including `/opt/homebrew/bin/mihomo` on macOS) -> [`MihomoBinaryResolution::SystemPath`].
#[must_use]
pub fn resolve_mihomo_binary(configured: Option<&Path>) -> MihomoBinaryResolution {
    let env_bin = std::env::var_os(ENV_MIHOMO_BIN);
    let sibling_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let env_path = std::env::var_os("PATH");
    let standard_paths: Vec<&Path> = STANDARD_INSTALL_PATHS.iter().map(Path::new).collect();

    resolve_mihomo_binary_with(
        configured,
        env_bin.as_deref(),
        sibling_dir.as_deref(),
        env_path.as_deref(),
        &standard_paths,
    )
}

/// Discovers an executable Mihomo binary path according to [`resolve_mihomo_binary`] precedence.
#[must_use]
pub fn discover_mihomo_binary(configured: Option<&Path>) -> Option<PathBuf> {
    resolve_mihomo_binary(configured).into_path()
}

fn resolve_mihomo_binary_with(
    configured: Option<&Path>,
    env_bin: Option<&OsStr>,
    sibling_dir: Option<&Path>,
    env_path: Option<&OsStr>,
    standard_paths: &[&Path],
) -> MihomoBinaryResolution {
    if let Some(path) = configured
        && path.is_file()
    {
        return MihomoBinaryResolution::Custom(path.to_path_buf());
    }

    if let Some(raw) = env_bin
        && !raw.is_empty()
    {
        let path = Path::new(raw);
        if path.is_file() {
            return MihomoBinaryResolution::Custom(path.to_path_buf());
        }
    }

    if let Some(dir) = sibling_dir {
        for name in CANDIDATE_NAMES {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return MihomoBinaryResolution::Sidecar(candidate);
            }
        }
    }

    if let Some(path_var) = env_path {
        for dir in std::env::split_paths(path_var) {
            for name in CANDIDATE_NAMES {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return MihomoBinaryResolution::SystemPath(candidate);
                }
            }
        }
    }

    for path in standard_paths {
        if path.is_file() {
            return MihomoBinaryResolution::SystemPath((*path).to_path_buf());
        }
    }

    MihomoBinaryResolution::NotFound
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestTempDir(PathBuf);

    impl TestTempDir {
        fn new(prefix: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "verve-mihomo-discovery-{prefix}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn touch(path: &Path) -> PathBuf {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(path, b"stub").expect("write stub file");
        path.to_path_buf()
    }

    #[test]
    fn discovery_respects_precedence_order_and_resolution_sources() {
        let dir = TestTempDir::new("precedence");
        let configured = touch(&dir.path().join("configured/mihomo.exe"));
        let env_bin = touch(&dir.path().join("env/mihomo.exe"));
        let sibling_dir = dir.path().join("sibling-bin");
        let sibling_bin = touch(&sibling_dir.join(CANDIDATE_NAMES[0]));
        let path_dir = dir.path().join("path-bin");
        let path_bin = touch(&path_dir.join(CANDIDATE_NAMES[1]));
        let standard_bin = touch(&dir.path().join("standard/verge-mihomo.exe"));

        let path_env = std::env::join_paths([&path_dir]).expect("join PATH");
        let standards = [standard_bin.as_path()];

        // 1. Explicit configured path wins over everything and reports Custom.
        let res = resolve_mihomo_binary_with(
            Some(&configured),
            Some(env_bin.as_os_str()),
            Some(&sibling_dir),
            Some(path_env.as_os_str()),
            &standards,
        );
        assert_eq!(res, MihomoBinaryResolution::Custom(configured.clone()));
        assert_eq!(res.path(), Some(configured.as_path()));
        assert!(res.is_found());

        // 2. Non-existent configured falls through to VERVE_MIHOMO_BIN (Custom).
        let missing = dir.path().join("missing/mihomo");
        assert_eq!(
            resolve_mihomo_binary_with(
                Some(&missing),
                Some(env_bin.as_os_str()),
                Some(&sibling_dir),
                Some(path_env.as_os_str()),
                &standards,
            ),
            MihomoBinaryResolution::Custom(env_bin)
        );

        // 3. Missing env falls through to sibling sidecar next to current_exe() (Sidecar).
        assert_eq!(
            resolve_mihomo_binary_with(
                None,
                Some(OsStr::new("")),
                Some(&sibling_dir),
                Some(path_env.as_os_str()),
                &standards,
            ),
            MihomoBinaryResolution::Sidecar(sibling_bin)
        );

        // 4. Missing sibling falls through to PATH lookup (SystemPath; finds verge-mihomo too).
        assert_eq!(
            resolve_mihomo_binary_with(
                None,
                Some(OsStr::new("")),
                None,
                Some(path_env.as_os_str()),
                &standards,
            ),
            MihomoBinaryResolution::SystemPath(path_bin)
        );

        // 5. Empty PATH falls through to standard install paths (SystemPath).
        assert_eq!(
            resolve_mihomo_binary_with(None, None, None, Some(OsStr::new("")), &standards),
            MihomoBinaryResolution::SystemPath(standard_bin)
        );

        // 6. Directories do not count as files and resolve to NotFound.
        let not_found = resolve_mihomo_binary_with(
            Some(dir.path()),
            Some(OsString::from(dir.path()).as_os_str()),
            None,
            None,
            &[dir.path()],
        );
        assert_eq!(not_found, MihomoBinaryResolution::NotFound);
        assert_eq!(not_found.path(), None);
        assert!(!not_found.is_found());
    }

    #[test]
    fn sibling_sidecar_prefers_primary_mihomo_name_over_verge_alias() {
        let dir = TestTempDir::new("sibling-alias");
        let sibling_dir = dir.path().join("app");
        let alias_bin = touch(&sibling_dir.join(CANDIDATE_NAMES[1]));

        assert_eq!(
            resolve_mihomo_binary_with(None, None, Some(&sibling_dir), None, &[]),
            MihomoBinaryResolution::Sidecar(alias_bin)
        );

        let primary_bin = touch(&sibling_dir.join(CANDIDATE_NAMES[0]));
        assert_eq!(
            resolve_mihomo_binary_with(None, None, Some(&sibling_dir), None, &[]),
            MihomoBinaryResolution::Sidecar(primary_bin)
        );
    }

    #[test]
    fn resolution_serde_round_trip() {
        let cases = [
            MihomoBinaryResolution::Custom(PathBuf::from("C:/mihomo/mihomo.exe")),
            MihomoBinaryResolution::Sidecar(PathBuf::from("C:/Verve/mihomo.exe")),
            MihomoBinaryResolution::SystemPath(PathBuf::from("/usr/local/bin/mihomo")),
            MihomoBinaryResolution::NotFound,
        ];
        for case in cases {
            let json = serde_json::to_string(&case).expect("serialize resolution");
            let parsed: MihomoBinaryResolution =
                serde_json::from_str(&json).expect("deserialize resolution");
            assert_eq!(parsed, case);
        }
    }
}
