use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::recovery::{
    ReadOnlyFlags, SaveOutcome, StoreNotice, backup_before_save, load_or_recover,
};
use crate::schema::{
    CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_SYNCABLE_SCHEMA_VERSION, MigrationReport, SchemaDomain,
    backup_path_for_version, validate_safe_file_name,
};
use crate::{
    ConfigError, LocalMachineConfig, ProfileEntry, StateStore, SyncableConfig, atomic_write_bytes,
    atomic_write_str,
};

/// Canonical reverse-DNS qualifier used with `directories::ProjectDirs`.
pub const APP_QUALIFIER: &str = "io.github.wangdiandao";

/// Canonical organization name used with `directories::ProjectDirs`.
pub const APP_ORG: &str = "Verve";

/// Canonical application name used with `directories::ProjectDirs`.
pub const APP_NAME: &str = "Verve";

/// Canonical application identifier shared across desktop shell, single-instance lock, and services.
pub const APP_ID: &str = "io.github.wangdiandao.verve";

/// Application name used for the default data directory of debug (development) builds, so a
/// `cargo run` client never reads or writes the data of an installed release.
pub const DEV_APP_NAME: &str = "Verve-dev";

/// Single-instance / activation identifier used by debug (development) builds, so a development
/// client can run next to an installed release instead of activating it.
pub const DEV_APP_ID: &str = "io.github.wangdiandao.verve.dev";

/// Marker file that switches Verve into portable mode when it sits next to the executable.
pub const PORTABLE_MARKER_FILE: &str = ".portable";

/// Data directory name (next to the executable) used in portable mode.
pub const PORTABLE_DATA_DIR: &str = "data";

/// Returns `true` for debug builds (`debug_assertions`), which keep their own data directory and
/// single-instance identity apart from installed releases.
#[must_use]
pub const fn is_dev_build() -> bool {
    cfg!(debug_assertions)
}

/// Returns the single-instance / activation identifier for this build flavor: [`DEV_APP_ID`] for
/// debug builds and [`APP_ID`] for release builds.
#[must_use]
pub const fn instance_app_id() -> &'static str {
    if is_dev_build() { DEV_APP_ID } else { APP_ID }
}

/// Returns `<exe dir>\data` when a [`PORTABLE_MARKER_FILE`] sits next to `exe_path`.
#[must_use]
pub fn portable_data_dir_for_exe(exe_path: &Path) -> Option<PathBuf> {
    let exe_dir = exe_path.parent()?;
    exe_dir
        .join(PORTABLE_MARKER_FILE)
        .is_file()
        .then(|| exe_dir.join(PORTABLE_DATA_DIR))
}

/// Returns the portable data directory when the running executable has a [`PORTABLE_MARKER_FILE`]
/// next to it, or `None` for regular (installed or development) runs.
#[must_use]
pub fn portable_data_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    portable_data_dir_for_exe(&exe)
}

/// Returns `true` when the running executable is a portable copy (see [`portable_data_dir`]).
///
/// Portable copies are updated by downloading a new archive, never by running the NSIS installer.
#[must_use]
pub fn is_portable_install() -> bool {
    portable_data_dir().is_some()
}

/// Coordinates the on-disk layout of Verve's dual-domain configuration,
/// profile/override files, compiled runtime artifacts, and SQLite metadata.
#[derive(Debug, Clone)]
pub struct ConfigManager {
    root: PathBuf,
    /// Domains loaded from a newer schema: saves are skipped (shared across clones).
    read_only: Arc<ReadOnlyFlags>,
    writes: Arc<AtomicU64>,
}

impl ConfigManager {
    /// File name for the global declarative Merge YAML overlay inside `overrides/`.
    pub const GLOBAL_MERGE_FILE: &'static str = "global.merge.yaml";

    /// File name for the global JavaScript override script inside `overrides/`.
    pub const GLOBAL_SCRIPT_FILE: &'static str = "global.script.js";

    /// Initializes a [`ConfigManager`] rooted at `root`, ensuring required
    /// subdirectories (`profiles/`, `overrides/`, `runtime/`, `logs/`) exist.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let root = root.into();
        let manager = Self {
            root,
            read_only: Arc::default(),
            writes: Arc::default(),
        };
        manager.ensure_layout()?;
        Ok(manager)
    }

    /// Resolves the default application data directory.
    ///
    /// Portable copies (see [`portable_data_dir`]) use `<exe dir>\data`. Otherwise the
    /// platform-native local data directory comes from `directories`, using [`DEV_APP_NAME`] for
    /// debug builds and [`APP_NAME`] for release builds (on Windows
    /// `%LOCALAPPDATA%\Verve\Verve-dev\data` and `%LOCALAPPDATA%\Verve\Verve\data`).
    pub fn default_data_dir() -> Option<PathBuf> {
        portable_data_dir().or_else(Self::platform_data_dir)
    }

    fn platform_data_dir() -> Option<PathBuf> {
        let app_name = if is_dev_build() {
            DEV_APP_NAME
        } else {
            APP_NAME
        };
        directories::ProjectDirs::from(APP_QUALIFIER, APP_ORG, app_name)
            .map(|dirs| dirs.data_local_dir().to_path_buf())
    }

    fn ensure_layout(&self) -> Result<(), ConfigError> {
        std::fs::create_dir_all(&self.root)?;
        std::fs::create_dir_all(self.profiles_dir())?;
        std::fs::create_dir_all(self.overrides_dir())?;
        std::fs::create_dir_all(self.runtime_dir())?;
        std::fs::create_dir_all(self.logs_dir())?;
        Ok(())
    }

    /// Process-local counter shared by clones. Counts successful writes, including
    /// identical content, so consumers can defer content comparison to a worker.
    pub fn syncable_writes(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }

    fn write_syncable_file(&self, path: &Path, content: &str) -> Result<(), ConfigError> {
        atomic_write_str(path, content)?;
        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Returns the root application data directory.
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// Returns the path to `settings.toml`.
    pub fn settings_path(&self) -> PathBuf {
        self.root.join("settings.toml")
    }

    /// Returns the path to `local.toml`.
    pub fn local_path(&self) -> PathBuf {
        self.root.join("local.toml")
    }

    /// Returns the path to `state.db`.
    pub fn state_db_path(&self) -> PathBuf {
        self.root.join("state.db")
    }

    /// Returns the `profiles/` directory path.
    pub fn profiles_dir(&self) -> PathBuf {
        self.root.join("profiles")
    }

    /// Returns the `overrides/` directory path.
    pub fn overrides_dir(&self) -> PathBuf {
        self.root.join("overrides")
    }

    /// Returns the `runtime/` directory path.
    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join("runtime")
    }

    /// Returns the `logs/` directory path for rotated application log files.
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Returns the default `backups/` directory path for local encrypted backups.
    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }

    /// Deletes regular log files inside `logs/` whose modification time is older than
    /// `retention_days` days, returning the number of deleted files.
    ///
    /// Passing `0` disables cleanup and immediately returns `Ok(0)`.
    pub fn cleanup_expired_logs(&self, retention_days: u32) -> Result<usize, ConfigError> {
        if retention_days == 0 {
            return Ok(0);
        }
        let logs_dir = self.logs_dir();
        if !logs_dir.is_dir() {
            return Ok(0);
        }

        let max_age = Duration::from_secs(u64::from(retention_days).saturating_mul(86_400));
        let now = SystemTime::now();
        let mut deleted = 0usize;

        for entry in std::fs::read_dir(&logs_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            if let Ok(age) = now.duration_since(modified)
                && age >= max_age
                && remove_file_if_exists(&path).is_ok()
            {
                deleted += 1;
            }
        }

        Ok(deleted)
    }

    /// Returns the path to `runtime/active.yaml`.
    pub fn active_yaml_path(&self) -> PathBuf {
        self.runtime_dir().join("active.yaml")
    }

    /// Reads `runtime/active.yaml`, returning `Ok(None)` if it has not been compiled yet.
    pub fn read_active_yaml(&self) -> Result<Option<String>, ConfigError> {
        match std::fs::read_to_string(self.active_yaml_path()) {
            Ok(content) => Ok(Some(content)),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(ConfigError::Io(err)),
        }
    }

    /// Resolves a validated relative profile file name inside `profiles/`.
    pub fn profile_path(&self, file_name: &str) -> Result<PathBuf, ConfigError> {
        validate_safe_file_name("profile_file_name", file_name)?;
        Ok(self.profiles_dir().join(file_name))
    }

    /// Alias for [`Self::profile_path`] resolving a validated relative profile file name inside `profiles/`.
    pub fn profile_file_path(&self, file_name: &str) -> Result<PathBuf, ConfigError> {
        self.profile_path(file_name)
    }

    /// Resolves a validated relative override file name inside `overrides/`.
    pub fn override_path(&self, file_name: &str) -> Result<PathBuf, ConfigError> {
        validate_safe_file_name("override_file_name", file_name)?;
        Ok(self.overrides_dir().join(file_name))
    }

    /// Alias for [`Self::override_path`] resolving a validated relative override file name inside `overrides/`.
    pub fn override_file_path(&self, file_name: &str) -> Result<PathBuf, ConfigError> {
        self.override_path(file_name)
    }

    /// Safely deletes an override file inside `overrides/{file_name}`, ignoring missing files.
    pub fn remove_override_file(&self, file_name: &str) -> Result<(), ConfigError> {
        let path = self.override_path(file_name)?;
        remove_file_if_exists(&path)
    }

    /// Loads `settings.toml`, migrating older schemas forward (with an atomic pre-migration
    /// backup at `settings.toml.v<old>.bak`) or returning defaults if absent.
    pub fn load_syncable(&self) -> Result<SyncableConfig, ConfigError> {
        let (config, _report) = self.load_syncable_with_report()?;
        Ok(config)
    }

    /// Loads `settings.toml` and returns both the validated [`SyncableConfig`] and its
    /// [`MigrationReport`].
    ///
    /// Whenever an older schema version (`< CURRENT_SYNCABLE_SCHEMA_VERSION`) is migrated on disk,
    /// the original raw file bytes are first written atomically to `settings.toml.v<old>.bak`
    /// before committing the migrated `settings.toml`.
    pub fn load_syncable_with_report(
        &self,
    ) -> Result<(SyncableConfig, MigrationReport), ConfigError> {
        let path = self.settings_path();
        match std::fs::read_to_string(&path) {
            Ok(raw) => {
                let (config, mut report) = SyncableConfig::from_toml_str_with_report(&raw)?;
                if report.migrated {
                    let backup_path = backup_path_for_version(&path, report.original_version);
                    atomic_write_bytes(&backup_path, raw.as_bytes())?;
                    let migrated_toml = config.to_toml_string()?;
                    atomic_write_str(&path, &migrated_toml)?;
                    report.backup_path = Some(backup_path);
                }
                Ok((config, report))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok((
                SyncableConfig::default(),
                MigrationReport::up_to_date(
                    SchemaDomain::Syncable,
                    CURRENT_SYNCABLE_SCHEMA_VERSION,
                ),
            )),
            Err(err) => Err(ConfigError::Io(err)),
        }
    }

    /// Atomically persists `config` to `settings.toml`, first copying the previous readable
    /// file to `settings.toml.bak`.
    ///
    /// Does nothing (returns `Ok`) while `settings.toml` is read-only because it was written by
    /// a newer Verve (see [`Self::load_syncable_or_recover`]). Use [`Self::save_syncable_checked`]
    /// when callers need to distinguish a real write from a read-only no-op.
    pub fn save_syncable(&self, config: &SyncableConfig) -> Result<(), ConfigError> {
        let _ = self.save_syncable_checked(config)?;
        Ok(())
    }

    /// Atomically persists `config` to `settings.toml`, returning [`SaveOutcome::SkippedReadOnly`]
    /// instead of silently discarding writes when `settings.toml` is in read-only mode.
    pub fn save_syncable_checked(
        &self,
        config: &SyncableConfig,
    ) -> Result<SaveOutcome, ConfigError> {
        if self.is_read_only(SchemaDomain::Syncable) {
            return Ok(SaveOutcome::SkippedReadOnly);
        }
        let toml = config.to_toml_string()?;
        let path = self.settings_path();
        backup_before_save(&path, &toml, SyncableConfig::from_toml_str_with_report)?;
        self.write_syncable_file(&path, &toml)?;
        Ok(SaveOutcome::Saved)
    }

    /// Loads `settings.toml` for startup without failing on bad content.
    ///
    /// A corrupt file is quarantined and replaced by the newest readable backup
    /// (`settings.toml.bak`, then `settings.toml.v<N>.bak`) or defaults; a file with a newer
    /// `schema_version` is left untouched and `settings.toml` becomes read-only for this
    /// manager (and its clones). Either case returns a [`StoreNotice`].
    pub fn load_syncable_or_recover(
        &self,
    ) -> Result<(SyncableConfig, Option<StoreNotice>), ConfigError> {
        let path = self.settings_path();
        let recovered = load_or_recover(
            SchemaDomain::Syncable,
            &path,
            SyncableConfig::from_toml_str_with_report,
            SyncableConfig::to_toml_string,
            || self.load_syncable_with_report(),
        )?;
        if recovered.read_only {
            self.read_only.set(SchemaDomain::Syncable);
        }
        Ok((recovered.value, recovered.notice))
    }

    /// Returns `true` when saves to `domain` are skipped because its file was written by a
    /// newer Verve.
    pub fn is_read_only(&self, domain: SchemaDomain) -> bool {
        self.read_only.get(domain)
    }

    /// Loads `settings.toml`, reorders its profiles to match `ordered_ids`, atomically persists
    /// the updated configuration, and returns it.
    pub fn reorder_profiles(&self, ordered_ids: &[String]) -> Result<SyncableConfig, ConfigError> {
        let mut config = self.load_syncable()?;
        config.reorder_profiles(ordered_ids)?;
        self.save_syncable(&config)?;
        Ok(config)
    }

    /// Loads `local.toml`, migrating older schemas forward (with an atomic pre-migration
    /// backup at `local.toml.v<old>.bak`) or returning defaults if absent.
    pub fn load_local(&self) -> Result<LocalMachineConfig, ConfigError> {
        let (config, _report) = self.load_local_with_report()?;
        Ok(config)
    }

    /// Loads `local.toml` and returns both the validated [`LocalMachineConfig`] and its
    /// [`MigrationReport`].
    ///
    /// Whenever an older schema version (`< CURRENT_LOCAL_SCHEMA_VERSION`) is migrated on disk,
    /// the original raw file bytes are first written atomically to `local.toml.v<old>.bak`
    /// before committing the migrated `local.toml`.
    pub fn load_local_with_report(
        &self,
    ) -> Result<(LocalMachineConfig, MigrationReport), ConfigError> {
        let path = self.local_path();
        match std::fs::read_to_string(&path) {
            Ok(raw) => {
                let (config, mut report) = LocalMachineConfig::from_toml_str_with_report(&raw)?;
                if report.migrated {
                    let backup_path = backup_path_for_version(&path, report.original_version);
                    atomic_write_bytes(&backup_path, raw.as_bytes())?;
                    let migrated_toml = config.to_toml_string()?;
                    atomic_write_str(&path, &migrated_toml)?;
                    report.backup_path = Some(backup_path);
                }
                Ok((config, report))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok((
                LocalMachineConfig::default(),
                MigrationReport::up_to_date(SchemaDomain::Local, CURRENT_LOCAL_SCHEMA_VERSION),
            )),
            Err(err) => Err(ConfigError::Io(err)),
        }
    }

    /// Atomically persists `config` to `local.toml`, first copying the previous readable file
    /// to `local.toml.bak`. Does nothing while `local.toml` is read-only. Use
    /// [`Self::save_local_checked`] to inspect whether the save was skipped.
    pub fn save_local(&self, config: &LocalMachineConfig) -> Result<(), ConfigError> {
        let _ = self.save_local_checked(config)?;
        Ok(())
    }

    /// Atomically persists `config` to `local.toml`, returning [`SaveOutcome::SkippedReadOnly`]
    /// when `local.toml` is in read-only mode.
    pub fn save_local_checked(
        &self,
        config: &LocalMachineConfig,
    ) -> Result<SaveOutcome, ConfigError> {
        if self.is_read_only(SchemaDomain::Local) {
            return Ok(SaveOutcome::SkippedReadOnly);
        }
        let toml = config.to_toml_string()?;
        let path = self.local_path();
        backup_before_save(&path, &toml, LocalMachineConfig::from_toml_str_with_report)?;
        atomic_write_str(&path, &toml)?;
        Ok(SaveOutcome::Saved)
    }

    /// Loads `local.toml` for startup without failing on bad content; see
    /// [`Self::load_syncable_or_recover`].
    pub fn load_local_or_recover(
        &self,
    ) -> Result<(LocalMachineConfig, Option<StoreNotice>), ConfigError> {
        let path = self.local_path();
        let recovered = load_or_recover(
            SchemaDomain::Local,
            &path,
            LocalMachineConfig::from_toml_str_with_report,
            LocalMachineConfig::to_toml_string,
            || self.load_local_with_report(),
        )?;
        if recovered.read_only {
            self.read_only.set(SchemaDomain::Local);
        }
        Ok((recovered.value, recovered.notice))
    }

    /// Reads raw YAML content for a profile stored in `profiles/{file_name}`.
    pub fn read_profile_yaml(&self, file_name: &str) -> Result<String, ConfigError> {
        let path = self.profile_path(file_name)?;
        Ok(std::fs::read_to_string(path)?)
    }

    /// Atomically writes raw YAML content for a profile into `profiles/{file_name}`.
    pub fn write_profile_yaml(&self, file_name: &str, yaml: &str) -> Result<(), ConfigError> {
        let path = self.profile_path(file_name)?;
        self.write_syncable_file(&path, yaml)
    }

    /// Reads an override (Merge YAML or JS script) file from `overrides/{file_name}`.
    pub fn read_override_file(&self, file_name: &str) -> Result<String, ConfigError> {
        let path = self.override_path(file_name)?;
        Ok(std::fs::read_to_string(path)?)
    }

    /// Atomically writes an override (Merge YAML or JS script) file into `overrides/{file_name}`.
    pub fn write_override_file(&self, file_name: &str, content: &str) -> Result<(), ConfigError> {
        let path = self.override_path(file_name)?;
        self.write_syncable_file(&path, content)
    }

    /// Safely deletes the profile YAML (`profiles/{file_name}`) and any associated
    /// per-profile override files (`overrides/{merge_file_name}`, `overrides/{script_file_name}`),
    /// ignoring files that do not exist.
    pub fn remove_profile_files(&self, entry: &ProfileEntry) -> Result<(), ConfigError> {
        let profile_path = self.profile_path(&entry.file_name)?;
        remove_file_if_exists(&profile_path)?;

        if let Some(ref merge_file) = entry.merge_file_name {
            let merge_path = self.override_path(merge_file)?;
            remove_file_if_exists(&merge_path)?;
        }
        if let Some(ref script_file) = entry.script_file_name {
            let script_path = self.override_path(script_file)?;
            remove_file_if_exists(&script_path)?;
        }

        Ok(())
    }

    /// Opens the SQLite WAL runtime metadata store at `state.db`.
    pub fn open_state_store(&self) -> Result<StateStore, ConfigError> {
        StateStore::open(&self.state_db_path())
    }

    /// Opens the SQLite WAL runtime metadata store at `state.db`, returning both the store
    /// and its [`MigrationReport`].
    pub fn open_state_store_with_report(
        &self,
    ) -> Result<(StateStore, MigrationReport), ConfigError> {
        StateStore::open_with_report(&self.state_db_path())
    }

    /// Opens the SQLite WAL runtime metadata store at `state.db`, automatically quarantining
    /// and rebuilding the database if on-disk corruption (`SQLITE_CORRUPT` / `SQLITE_NOTADB`)
    /// is detected.
    pub fn open_state_store_or_recover(
        &self,
    ) -> Result<(StateStore, Option<StoreNotice>), ConfigError> {
        StateStore::open_or_recover(&self.state_db_path())
    }
}

fn remove_file_if_exists(path: &Path) -> Result<(), ConfigError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ConfigError::Io(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncable_writes_track_only_committed_shared_content() {
        let root = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(root.path()).unwrap();
        let writer = manager.clone();
        writer.save_local(&Default::default()).unwrap();
        assert!(writer.write_profile_yaml("../bad.yaml", "").is_err());
        assert_eq!(manager.syncable_writes(), 0);
        writer.save_syncable(&Default::default()).unwrap();
        writer.write_profile_yaml("test.yaml", "rules: []").unwrap();
        writer.write_override_file("test.merge.yaml", "{}").unwrap();
        assert_eq!(manager.syncable_writes(), 3);
    }

    #[test]
    fn portable_marker_next_to_exe_selects_data_subdir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe = dir.path().join("verve-app.exe");
        assert_eq!(portable_data_dir_for_exe(&exe), None);

        std::fs::write(dir.path().join(PORTABLE_MARKER_FILE), b"").expect("write marker");
        assert_eq!(
            portable_data_dir_for_exe(&exe),
            Some(dir.path().join(PORTABLE_DATA_DIR))
        );
    }

    #[test]
    fn portable_marker_directory_is_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join(PORTABLE_MARKER_FILE)).expect("create dir");
        assert_eq!(
            portable_data_dir_for_exe(&dir.path().join("verve-app.exe")),
            None
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    fn dev_builds_use_separate_identity_and_data_dir() {
        assert!(is_dev_build());
        assert_eq!(instance_app_id(), DEV_APP_ID);
        assert_ne!(DEV_APP_ID, APP_ID);
        let dir = ConfigManager::default_data_dir().expect("default data dir");
        assert!(
            dir.to_string_lossy().contains(DEV_APP_NAME),
            "expected a {DEV_APP_NAME} data dir, got {}",
            dir.display()
        );
    }
}
