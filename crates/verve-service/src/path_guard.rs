//! Pure path guards for runtime staging and kernel control endpoints.
//!
//! This module must stay `std`-only and free of `crate::` references: the cargo-fuzz targets in
//! `fuzz/` include it verbatim via `#[path]` so the exact guards used by the privileged service
//! are fuzzed without turning `verve-service` into a library or widening its API.

use std::path::{Component, Path, PathBuf};

/// Fallback staged config file name used when the caller-supplied name is unsafe.
pub(crate) const DEFAULT_STAGED_CONFIG_NAME: &str = "active.yaml";

/// Maximum byte length of a single staged file or directory name.
pub(crate) const MAX_STAGED_NAME_BYTES: usize = 255;

/// Required prefix of the kernel controller Named Pipe accepted from clients (Windows).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const KERNEL_PIPE_PREFIX: &str = r"\\.\pipe\verve-mihomo-";

/// Required prefix of the kernel controller Unix socket file name accepted from clients.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) const KERNEL_SOCKET_NAME_PREFIX: &str = "verve-mihomo-";

/// Required suffix of the kernel controller Unix socket file name accepted from clients.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) const KERNEL_SOCKET_NAME_SUFFIX: &str = ".sock";

/// Maximum length of the client-chosen session slug inside a kernel controller endpoint.
pub(crate) const MAX_KERNEL_ENDPOINT_SLUG_LEN: usize = 128;

/// Maximum byte length of a kernel controller Unix socket path (`sun_path` is 104–108 bytes).
#[cfg_attr(windows, allow(dead_code))]
pub(crate) const MAX_KERNEL_SOCKET_PATH_BYTES: usize = 100;

/// Windows reserved DOS device names that must never be used as staged file names.
const WINDOWS_RESERVED_STEMS: &[&str] = &[
    "con", "prn", "aux", "nul", "conin$", "conout$", "clock$", "com0", "com1", "com2", "com3",
    "com4", "com5", "com6", "com7", "com8", "com9", "com¹", "com²", "com³", "lpt0", "lpt1", "lpt2",
    "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9", "lpt¹", "lpt²", "lpt³",
];

/// Returns `true` when `name` is safe to use as a single file or directory name directly
/// inside a service-private directory on every supported platform.
///
/// Rejects empty names, `.` / `..`, path separators, drive/stream separators (`:`), control
/// characters, Windows-invalid characters, trailing dots or spaces (which Win32 silently strips),
/// reserved DOS device names (`CON`, `NUL`, `COM1`, ...), and names longer than
/// [`MAX_STAGED_NAME_BYTES`].
pub(crate) fn is_safe_staged_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_STAGED_NAME_BYTES || name == "." || name == ".." {
        return false;
    }
    if name.chars().any(|ch| {
        ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return false;
    }
    if name.ends_with(['.', ' ']) || name.starts_with(' ') {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_lowercase();
    if WINDOWS_RESERVED_STEMS.contains(&stem.as_str()) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

/// Joins `name` onto `parent` only when it is a safe single path segment
/// (see [`is_safe_staged_name`]), guaranteeing the result is a direct child of `parent`.
pub(crate) fn staged_child_path(parent: &Path, name: &str) -> Option<PathBuf> {
    is_safe_staged_name(name).then(|| parent.join(name))
}

/// Returns the file name used for the staged copy of `source_config` inside the runtime
/// directory: the original name when it is a safe `.yaml` / `.yml` name that does not start
/// with a dot, otherwise [`DEFAULT_STAGED_CONFIG_NAME`].
pub(crate) fn sanitize_staged_config_filename(source_config: &Path) -> String {
    let Some(raw) = source_config.file_name().and_then(|n| n.to_str()) else {
        return DEFAULT_STAGED_CONFIG_NAME.to_owned();
    };
    let lower = raw.to_ascii_lowercase();
    let valid_ext = lower.ends_with(".yaml") || lower.ends_with(".yml");
    if valid_ext && !raw.starts_with('.') && !raw.contains("..") && is_safe_staged_name(raw) {
        raw.to_owned()
    } else {
        DEFAULT_STAGED_CONFIG_NAME.to_owned()
    }
}

fn is_valid_endpoint_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= MAX_KERNEL_ENDPOINT_SLUG_LEN
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Returns `true` when `endpoint` is a Verve kernel controller Named Pipe
/// (`\\.\pipe\verve-mihomo-<slug>` with an ASCII `[A-Za-z0-9_-]` slug).
///
/// The service passes this name to Mihomo via `-ext-ctl-pipe`, so restricting it to the Verve
/// kernel namespace prevents a client from making the SYSTEM kernel squat on other pipe names
/// (including the service's own IPC pipe).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_valid_kernel_pipe_name(endpoint: &str) -> bool {
    endpoint
        .strip_prefix(KERNEL_PIPE_PREFIX)
        .is_some_and(is_valid_endpoint_slug)
}

/// Returns `true` when `endpoint` is a lexically safe Verve kernel controller Unix socket path:
/// absolute, free of `.` / `..` components, no longer than [`MAX_KERNEL_SOCKET_PATH_BYTES`],
/// and named `verve-mihomo-<slug>.sock`.
///
/// Mihomo unlinks and re-binds this path as the service user, so callers must additionally
/// verify on the live filesystem that an existing entry is a socket and its parent is not a
/// symlink.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn is_valid_kernel_socket_path(endpoint: &str) -> bool {
    if endpoint.len() > MAX_KERNEL_SOCKET_PATH_BYTES
        || !endpoint.starts_with('/')
        || endpoint.contains('\\')
        || endpoint.chars().any(char::is_control)
    {
        return false;
    }
    let path = Path::new(endpoint);
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return false;
    }
    if !components.all(|c| matches!(c, Component::Normal(_))) {
        return false;
    }
    // Reject empty, `.` and `..` segments, which `components()` partially normalizes away.
    if endpoint[1..]
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return false;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(KERNEL_SOCKET_NAME_PREFIX))
        .and_then(|rest| rest.strip_suffix(KERNEL_SOCKET_NAME_SUFFIX))
        .is_some_and(is_valid_endpoint_slug)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_names_reject_traversal_streams_devices_and_win32_normalization() {
        for ok in [
            "geoip.metadb",
            "providers",
            "rule-set_1.yaml",
            "a b.txt",
            ".hidden.yaml",
        ] {
            assert!(is_safe_staged_name(ok), "{ok:?} must be accepted");
        }
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            r"a\b",
            "C:",
            "C:evil",
            "file.txt:stream",
            "trailing.",
            "trailing ",
            " leading",
            "CON",
            "con.txt",
            "Nul.yaml",
            "COM1.dat",
            "lpt9",
            "com²",
            "conin$",
            "a\u{0}b",
            "a\nb",
            "a*b",
            "a?b",
            "a|b",
            "a<b",
            "a>b",
            "a\"b",
        ] {
            assert!(!is_safe_staged_name(bad), "{bad:?} must be rejected");
        }
        assert!(!is_safe_staged_name(&"a".repeat(MAX_STAGED_NAME_BYTES + 1)));

        let parent = Path::new("runtime");
        assert_eq!(
            staged_child_path(parent, "geoip.dat"),
            Some(parent.join("geoip.dat"))
        );
        assert_eq!(staged_child_path(parent, ".."), None);
    }

    #[test]
    fn staged_config_filename_falls_back_for_unsafe_names() {
        assert_eq!(
            sanitize_staged_config_filename(Path::new("dir/active.yaml")),
            "active.yaml"
        );
        assert_eq!(
            sanitize_staged_config_filename(Path::new("Profile.YML")),
            "Profile.YML"
        );
        for bad in [
            ".hidden.yaml",
            "x..yaml",
            "config.json",
            "con.yaml",
            "ab:c.yaml",
            "",
        ] {
            assert_eq!(
                sanitize_staged_config_filename(Path::new(bad)),
                DEFAULT_STAGED_CONFIG_NAME,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn kernel_endpoints_are_confined_to_the_verve_kernel_namespace() {
        assert!(is_valid_kernel_pipe_name(r"\\.\pipe\verve-mihomo-default"));
        assert!(is_valid_kernel_pipe_name(
            r"\\.\pipe\verve-mihomo-dev_session-1"
        ));
        for bad in [
            r"\\.\pipe\verve-service",
            r"\\.\pipe\verve-mihomo-",
            r"\\.\pipe\verve-mihomo-a\b",
            r"\\.\pipe\verve-mihomo-a.b",
            r"\\?\pipe\verve-mihomo-default",
            "pipe://verve-mihomo-default",
            r"\\server\pipe\verve-mihomo-default",
        ] {
            assert!(!is_valid_kernel_pipe_name(bad), "{bad:?}");
        }

        assert!(is_valid_kernel_socket_path(
            "/tmp/verve-mihomo-default.sock"
        ));
        for bad in [
            "tmp/verve-mihomo-default.sock",
            "/tmp/../etc/verve-mihomo-default.sock",
            "/tmp/./verve-mihomo-default.sock",
            "/tmp//verve-mihomo-default.sock",
            "/etc/passwd",
            "/tmp/verve-mihomo-.sock",
            "/tmp/verve-mihomo-a.b.sock",
            "/tmp/verve-mihomo-default.sock/",
        ] {
            assert!(!is_valid_kernel_socket_path(bad), "{bad:?}");
        }
        let long = format!(
            "/{}/verve-mihomo-x.sock",
            "d".repeat(MAX_KERNEL_SOCKET_PATH_BYTES)
        );
        assert!(!is_valid_kernel_socket_path(&long));
    }
}
