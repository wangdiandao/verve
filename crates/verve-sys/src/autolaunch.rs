//! Cross-platform OS auto-launch adapter with Windows Task Manager `StartupApproved\Run`
//! awareness and an in-memory backend for tests.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use auto_launch::{AutoLaunch, AutoLaunchBuilder};

use crate::SysError;

/// Platform abstraction for querying and toggling login auto-launch.
pub trait AutoLaunchBackend: Send + Sync {
    /// Returns `true` if login auto-launch is currently enabled.
    fn is_enabled(&self) -> Result<bool, SysError>;

    /// Enables or disables login auto-launch.
    fn set_enabled(&self, enabled: bool) -> Result<(), SysError>;

    /// Returns `true` when the OS login-item approval store (for example Windows Task Manager's
    /// `StartupApproved\Run`) has explicitly disabled this application's auto-launch entry.
    ///
    /// Startup reconciliation should check this before calling [`Self::set_enabled`] with `true` so
    /// Verve does not clobber a user's manual disable in Windows Task Manager.
    fn is_disabled_by_os(&self) -> Result<bool, SysError> {
        Ok(false)
    }

    /// Returns `true` when the registered OS auto-launch target matches this backend's expected
    /// executable path and arguments (or when the backend does not track command drift).
    ///
    /// Startup reconciliation uses this to refresh stale `HKCU\...\Run` entries after moving a
    /// portable directory or updating `--autostart` / `--silent` flags while still honoring
    /// [`Self::is_disabled_by_os`].
    fn matches_expected_command(&self) -> Result<bool, SysError> {
        Ok(true)
    }
}

/// Evaluates a raw Windows `StartupApproved\Run` `REG_BINARY` blob.
///
/// Windows encodes enabled entries with an even leading byte (typically `0x02` or `0x06`) and
/// Task Manager-disabled entries with an odd leading byte (typically `0x03`, `0x07`, or `0x01`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_startup_approved_disabled(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|&lead| (lead & 1) == 1)
}

#[cfg(windows)]
fn is_windows_task_manager_disabled(app_name: &str) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_BINARY, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    const STARTUP_APPROVED_SUBKEY: &str =
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

    let subkey: Vec<u16> = OsStr::new(STARTUP_APPROVED_SUBKEY)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let value_name: Vec<u16> = OsStr::new(app_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: Read-only registry open with NUL-terminated UTF-16 subkey.
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return false;
    }

    let mut reg_type: u32 = 0;
    let mut buf = [0u8; 32];
    let mut cb_data: u32 = buf.len() as u32;
    // SAFETY: `buf` is valid for `cb_data` bytes and `hkey` is open.
    let query_status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            buf.as_mut_ptr(),
            &mut cb_data,
        )
    };
    // SAFETY: Closing the handle opened by `RegOpenKeyExW`.
    unsafe { RegCloseKey(hkey) };

    if query_status != ERROR_SUCCESS || reg_type != REG_BINARY || cb_data == 0 {
        return false;
    }
    let len = (cb_data as usize).min(buf.len());
    is_startup_approved_disabled(&buf[..len])
}

/// Formats the canonical Windows `HKCU\...\Run` command line matching `auto-launch`'s quoting
/// rules (`"<exe>" arg1 arg2 ...`) so drift checks compare identically across installs and flags.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn format_windows_run_command(app_path: &str, args: &[&str]) -> String {
    let trimmed = app_path
        .strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(app_path);
    let mut command = format!("\"{trimmed}\"");
    for arg in args {
        command.push(' ');
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            command.push_str(arg);
            continue;
        }
        command.push('"');
        let mut backslashes = 0usize;
        for c in arg.chars() {
            if c == '\\' {
                backslashes += 1;
                continue;
            }
            let count = if c == '"' {
                backslashes * 2 + 1
            } else {
                backslashes
            };
            for _ in 0..count {
                command.push('\\');
            }
            command.push(c);
            backslashes = 0;
        }
        for _ in 0..(backslashes * 2) {
            command.push('\\');
        }
        command.push('"');
    }
    command
}

#[cfg(windows)]
fn read_windows_run_command(app_name: &str) -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };

    const RUN_SUBKEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";

    let subkey: Vec<u16> = OsStr::new(RUN_SUBKEY)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let value_name: Vec<u16> = OsStr::new(app_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: Read-only registry open with NUL-terminated UTF-16 subkey.
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return None;
    }

    let mut reg_type: u32 = 0;
    let mut cb_data: u32 = 0;
    // SAFETY: Size probe for the registry string value.
    let size_status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            ptr::null_mut(),
            &mut cb_data,
        )
    };
    if size_status != ERROR_SUCCESS
        || (reg_type != REG_SZ && reg_type != REG_EXPAND_SZ)
        || cb_data == 0
    {
        // SAFETY: Closing the handle opened by `RegOpenKeyExW`.
        unsafe { RegCloseKey(hkey) };
        return None;
    }

    let wide_len = (cb_data as usize).div_ceil(2);
    let mut buf = vec![0u16; wide_len];
    let mut read_bytes = u32::try_from(buf.len().saturating_mul(2)).unwrap_or(cb_data);
    // SAFETY: `buf` is at least `read_bytes` bytes long and `hkey` is open.
    let query_status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            buf.as_mut_ptr().cast::<u8>(),
            &mut read_bytes,
        )
    };
    // SAFETY: Closing the handle opened by `RegOpenKeyExW`.
    unsafe { RegCloseKey(hkey) };

    if query_status != ERROR_SUCCESS || (reg_type != REG_SZ && reg_type != REG_EXPAND_SZ) {
        return None;
    }
    let units = ((read_bytes as usize) / 2).min(buf.len());
    let slice = &buf[..units];
    let trimmed = match slice.iter().position(|&c| c == 0) {
        Some(pos) => &slice[..pos],
        None => slice,
    };
    Some(String::from_utf16_lossy(trimmed))
}

/// Production [`AutoLaunchBackend`] backed by the `auto-launch` crate with Windows Task Manager
/// `StartupApproved\Run` awareness and target command drift detection.
#[derive(Debug, Clone)]
pub struct OsAutoLaunchBackend {
    inner: AutoLaunch,
    #[cfg_attr(not(windows), allow(dead_code))]
    app_name: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    expected_command: String,
}

impl OsAutoLaunchBackend {
    /// Builds a platform auto-launch handle for `app_name` pointing to `app_path` with `args`.
    pub fn new(app_name: &str, app_path: &Path, args: &[&str]) -> Result<Self, SysError> {
        let app_path_str = app_path.to_string_lossy();
        let expected_command = format_windows_run_command(app_path_str.as_ref(), args);
        let mut builder = AutoLaunchBuilder::new();
        builder
            .set_app_name(app_name)
            .set_app_path(app_path_str.as_ref())
            .set_args(args);

        #[cfg(windows)]
        builder.set_windows_enable_mode(auto_launch::WindowsEnableMode::CurrentUser);

        let inner = builder
            .build()
            .map_err(|err| SysError::AutoLaunch(err.to_string()))?;
        Ok(Self {
            inner,
            app_name: app_name.to_owned(),
            expected_command,
        })
    }
}

impl AutoLaunchBackend for OsAutoLaunchBackend {
    fn is_enabled(&self) -> Result<bool, SysError> {
        if self.is_disabled_by_os()? {
            return Ok(false);
        }
        self.inner
            .is_enabled()
            .map_err(|err| SysError::AutoLaunch(err.to_string()))
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), SysError> {
        if enabled {
            self.inner
                .enable()
                .map_err(|err| SysError::AutoLaunch(err.to_string()))
        } else {
            self.inner
                .disable()
                .map_err(|err| SysError::AutoLaunch(err.to_string()))
        }
    }

    fn is_disabled_by_os(&self) -> Result<bool, SysError> {
        #[cfg(windows)]
        {
            Ok(is_windows_task_manager_disabled(&self.app_name))
        }
        #[cfg(not(windows))]
        {
            Ok(false)
        }
    }

    fn matches_expected_command(&self) -> Result<bool, SysError> {
        #[cfg(windows)]
        {
            let Some(actual) = read_windows_run_command(&self.app_name) else {
                return Ok(false);
            };
            Ok(actual.trim() == self.expected_command.trim())
        }
        #[cfg(not(windows))]
        {
            Ok(true)
        }
    }
}

/// In-memory [`AutoLaunchBackend`] for tests that must not touch host registry/autostart files.
#[derive(Debug, Clone)]
pub struct InMemoryAutoLaunchBackend {
    enabled: Arc<AtomicBool>,
    disabled_by_os: Arc<AtomicBool>,
    command_matches: Arc<AtomicBool>,
    enable_calls: Arc<AtomicUsize>,
}

impl Default for InMemoryAutoLaunchBackend {
    fn default() -> Self {
        Self::new(false)
    }
}

impl InMemoryAutoLaunchBackend {
    /// Creates an in-memory backend with initial state `initial`.
    pub fn new(initial: bool) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(initial)),
            disabled_by_os: Arc::new(AtomicBool::new(false)),
            command_matches: Arc::new(AtomicBool::new(true)),
            enable_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Simulates Windows Task Manager disabling or re-approving the auto-launch entry.
    pub fn set_disabled_by_os(&self, disabled: bool) {
        self.disabled_by_os.store(disabled, Ordering::SeqCst);
    }

    /// Simulates executable path or argument drift in the registered OS auto-launch entry.
    pub fn set_command_matches(&self, matches: bool) {
        self.command_matches.store(matches, Ordering::SeqCst);
    }

    /// Returns how many times [`AutoLaunchBackend::set_enabled`] was called with `true`.
    pub fn enable_calls(&self) -> usize {
        self.enable_calls.load(Ordering::SeqCst)
    }
}

impl AutoLaunchBackend for InMemoryAutoLaunchBackend {
    fn is_enabled(&self) -> Result<bool, SysError> {
        if self.disabled_by_os.load(Ordering::SeqCst) {
            return Ok(false);
        }
        Ok(self.enabled.load(Ordering::SeqCst))
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), SysError> {
        self.enabled.store(enabled, Ordering::SeqCst);
        if enabled {
            self.disabled_by_os.store(false, Ordering::SeqCst);
            self.command_matches.store(true, Ordering::SeqCst);
            self.enable_calls.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    fn is_disabled_by_os(&self) -> Result<bool, SysError> {
        Ok(self.disabled_by_os.load(Ordering::SeqCst))
    }

    fn matches_expected_command(&self) -> Result<bool, SysError> {
        Ok(self.command_matches.load(Ordering::SeqCst))
    }
}

/// High-level login auto-launch manager wrapping an [`AutoLaunchBackend`].
#[derive(Debug, Clone)]
pub struct AutoLaunchManager<B: AutoLaunchBackend = OsAutoLaunchBackend> {
    backend: B,
}

impl<B: AutoLaunchBackend> AutoLaunchManager<B> {
    /// Creates a new manager wrapping `backend`.
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// Returns `true` if auto-launch is currently enabled.
    pub fn is_enabled(&self) -> Result<bool, SysError> {
        self.backend.is_enabled()
    }

    /// Returns `true` when the user explicitly disabled auto-launch in OS Task Manager / Login Items.
    pub fn is_disabled_by_os(&self) -> Result<bool, SysError> {
        self.backend.is_disabled_by_os()
    }

    /// Sets the auto-launch state to `enabled` (explicit user action inside Verve settings).
    pub fn set_enabled(&self, enabled: bool) -> Result<(), SysError> {
        self.backend.set_enabled(enabled)
    }

    /// Reconciles startup auto-launch state without clobbering an explicit OS Task Manager disable.
    ///
    /// When `desired_enabled` is `true` but [`Self::is_disabled_by_os`] is `true`, leaves the OS
    /// approval entry untouched and returns `Ok(false)` so callers can sync their preference state.
    pub fn reconcile(&self, desired_enabled: bool) -> Result<bool, SysError> {
        if desired_enabled && self.backend.is_disabled_by_os()? {
            tracing::info!(
                "auto-launch is disabled in OS Task Manager (StartupApproved); skipping startup re-enable"
            );
            return Ok(false);
        }
        let current = self.backend.is_enabled()?;
        if desired_enabled {
            if !current || !self.backend.matches_expected_command()? {
                self.backend.set_enabled(true)?;
            }
        } else if current {
            self.backend.set_enabled(false)?;
        }
        Ok(desired_enabled)
    }

    /// Toggles auto-launch and returns the resulting state.
    pub fn toggle(&self) -> Result<bool, SysError> {
        let next = !self.is_enabled()?;
        self.set_enabled(next)?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_auto_launch_toggles_cleanly() {
        let backend = InMemoryAutoLaunchBackend::new(false);
        let manager = AutoLaunchManager::new(backend);

        assert!(!manager.is_enabled().unwrap());
        assert!(manager.toggle().unwrap());
        assert!(manager.is_enabled().unwrap());

        manager.set_enabled(false).unwrap();
        assert!(!manager.is_enabled().unwrap());
    }

    #[test]
    fn reconcile_respects_task_manager_disabled_state_without_clobbering() {
        let backend = InMemoryAutoLaunchBackend::new(true);
        backend.set_disabled_by_os(true);
        let manager = AutoLaunchManager::new(backend);

        assert!(manager.is_disabled_by_os().unwrap());
        assert!(!manager.is_enabled().unwrap());
        assert!(!manager.reconcile(true).unwrap());
        assert!(
            manager.is_disabled_by_os().unwrap(),
            "startup reconcile must not overwrite Task Manager disabled flag"
        );

        // Explicit user toggle in Verve settings still re-enables cleanly.
        manager.set_enabled(true).unwrap();
        assert!(!manager.is_disabled_by_os().unwrap());
        assert!(manager.is_enabled().unwrap());
    }

    #[test]
    fn startup_approved_binary_parser_distinguishes_enabled_and_disabled_bytes() {
        assert!(!is_startup_approved_disabled(&[]));
        assert!(!is_startup_approved_disabled(&[
            0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(!is_startup_approved_disabled(&[
            0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(is_startup_approved_disabled(&[
            0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8
        ]));
        assert!(is_startup_approved_disabled(&[
            0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(is_startup_approved_disabled(&[
            0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
    }

    #[test]
    fn reconcile_refreshes_drifted_command_when_not_disabled_by_os() {
        let backend = InMemoryAutoLaunchBackend::new(true);
        backend.set_command_matches(false);
        let manager = AutoLaunchManager::new(backend.clone());

        assert!(manager.reconcile(true).unwrap());
        assert_eq!(backend.enable_calls(), 1);
        assert!(backend.matches_expected_command().unwrap());

        // No redundant writes once command matches.
        assert!(manager.reconcile(true).unwrap());
        assert_eq!(backend.enable_calls(), 1);

        // Drift must still be ignored when Task Manager disabled the startup item.
        backend.set_command_matches(false);
        backend.set_disabled_by_os(true);
        assert!(!manager.reconcile(true).unwrap());
        assert_eq!(backend.enable_calls(), 1);
        assert!(backend.is_disabled_by_os().unwrap());
    }

    #[test]
    fn format_windows_run_command_matches_auto_launch_quoting() {
        assert_eq!(
            format_windows_run_command(r"C:\Program Files\Verve\verve-app.exe", &["--autostart"]),
            r#""C:\Program Files\Verve\verve-app.exe" --autostart"#
        );
        assert_eq!(
            format_windows_run_command(
                r"C:\Program Files\Verve\verve-app.exe",
                &["--autostart", "--silent"],
            ),
            r#""C:\Program Files\Verve\verve-app.exe" --autostart --silent"#
        );
    }
}
