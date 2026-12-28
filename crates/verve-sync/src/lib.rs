//! Backup and synchronization subsystem for Verve (`0.0.5`).
//!
//! Operates exclusively on the syncable configuration domain managed by
//! `verve-config` (`settings.toml`, `profiles/`, and `overrides/`) through the
//! [`BackupBackend`] extension trait, leaving machine-local state (`local.toml`,
//! `state.db`, `runtime/`, and `logs/`) untouched.

mod archive;
mod local;
mod memory;
mod safety_snapshot;
mod webdav;

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use archive::{
    ARCHIVE_FORMAT_VERSION, ARCHIVE_MAGIC, AUTO_SNAPSHOT_SUFFIX, ArchiveKdfParams, ArchiveManifest,
    KEEP_AUTO_SNAPSHOTS, LocalAutoBackup, MAX_ENCRYPTED_ARCHIVE_FILE_BYTES, PreparedRestore,
    RestoreChanges, create_encrypted_archive, create_encrypted_archive_with_fingerprint,
    create_encrypted_archive_with_params, create_local_auto_backup,
    export_encrypted_archive_to_file, is_auto_snapshot_id, recover_interrupted_restore,
    restore_encrypted_archive, restore_encrypted_archive_from_file,
    restore_encrypted_archive_from_file_with_safety_snapshot,
    restore_encrypted_archive_with_safety_snapshot, select_auto_snapshots_to_prune, sha256_hex,
    syncable_fingerprint, validate_snapshot_id,
};
pub use safety_snapshot::{
    IMPORT_SNAPSHOT_PREFIX, KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND, LocalSafetySnapshot,
    LocalSafetySnapshotKind, PRE_RESTORE_SNAPSHOT_PREFIX, classify_local_safety_snapshot_id,
    create_local_safety_snapshot, create_local_safety_snapshot_at, list_local_safety_snapshots,
    prune_local_safety_snapshots, prune_local_safety_snapshots_for_kind,
    restore_local_safety_snapshot, restore_plain_snapshot_dir,
};
/// Fuzzing entry points (enabled only by the `fuzzing` feature used by `fuzz/`).
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing {
    /// Entry names accepted from a decrypted backup ZIP payload.
    #[derive(Debug)]
    pub struct ParsedArchiveNames {
        /// Accepted `profiles/<name>` file names.
        pub profiles: Vec<String>,
        /// Accepted `overrides/<name>` file names.
        pub overrides: Vec<String>,
    }

    /// Runs the filesystem-free backup payload parser used by restore after decryption.
    pub fn parse_archive_payload(zip_bytes: &[u8]) -> Result<ParsedArchiveNames, crate::SyncError> {
        let payload = crate::archive::parse_archive_payload(zip_bytes.to_vec())?;
        Ok(ParsedArchiveNames {
            profiles: payload.profiles.into_keys().collect(),
            overrides: payload.overrides.into_keys().collect(),
        })
    }
}

pub use local::LocalDirectoryBackend;
pub use memory::InMemoryBackupBackend;
pub use webdav::{
    DEFAULT_WEBDAV_TIMEOUT, DEFAULT_WEBDAV_TRANSFER_TIMEOUT, MAX_ARCHIVE_DOWNLOAD_BYTES,
    MAX_PROPFIND_RESPONSE_BYTES, WebDavBackend, WebDavDirectBypass, WebDavDnsLookup,
    WebDavEndpoint,
};

/// Metadata describing an immutable encrypted backup snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupMeta {
    /// Unique snapshot identifier assigned by the backend or exporter.
    pub id: String,
    /// Creation timestamp as Unix epoch seconds.
    pub created_at_unix_secs: u64,
    /// Encrypted archive payload size in bytes.
    pub size_bytes: u64,
    /// Hex-encoded SHA-256 digest of the encrypted archive payload.
    pub checksum_sha256: String,
}

/// Errors returned by [`BackupBackend`] implementations and encrypted archive helpers.
#[derive(Debug, Error)]
pub enum SyncError {
    /// Files or configuration changed between review and commit.
    #[error("restore preview expired")]
    StaleRestore,
    /// Requested backup snapshot identifier was not found.
    #[error("backup snapshot not found: {0}")]
    NotFound(String),
    /// Supplied passphrase was incorrect or the encrypted archive was modified/corrupted.
    #[error("invalid passphrase or corrupted backup archive: {0}")]
    InvalidPassphraseOrCorrupt(String),
    /// Decrypted archive failed structural, security, or schema validation.
    #[error("invalid backup archive: {0}")]
    InvalidArchive(String),
    /// Backup or WebDAV configuration parameter is invalid.
    #[error("invalid sync configuration: {0}")]
    InvalidConfig(String),
    /// Remote WebDAV / backup server rejected an upload because storage quota is full (HTTP 507).
    #[error("remote backup storage is full (HTTP 507): {0}")]
    InsufficientStorage(String),
    /// Backup backend operation failed.
    #[error("backup backend error: {0}")]
    Backend(String),
    /// Underlying `verve-config` error while loading or restoring syncable configuration.
    #[error("configuration error during sync: {0}")]
    Config(#[from] verve_config::ConfigError),
    /// Underlying I/O error during backup archive handling.
    #[error("sync I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Pluggable backup and synchronization backend (local encrypted archive, WebDAV, etc.).
pub trait BackupBackend: Send + Sync + 'static {
    /// Lists available backup snapshots exposed by the backend, sorted newest-first.
    fn list_snapshots(&self) -> impl Future<Output = Result<Vec<BackupMeta>, SyncError>> + Send;

    /// Uploads an encrypted backup archive and its associated metadata.
    fn push_snapshot(
        &self,
        archive: &[u8],
        meta: &BackupMeta,
    ) -> impl Future<Output = Result<(), SyncError>> + Send;

    /// Downloads the encrypted backup archive identified by `id`.
    fn pull_snapshot(&self, id: &str) -> impl Future<Output = Result<Vec<u8>, SyncError>> + Send;

    /// Deletes the backup snapshot identified by `id`.
    fn delete_snapshot(&self, id: &str) -> impl Future<Output = Result<(), SyncError>> + Send;
}

/// Object-safe dynamic wrapper over [`BackupBackend`] for runtime backend injection.
pub trait DynBackupBackend: Send + Sync + 'static {
    /// Lists available backup snapshots exposed by the backend.
    fn list_snapshots_boxed(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<BackupMeta>, SyncError>> + Send + '_>>;

    /// Uploads an encrypted backup archive and its associated metadata.
    fn push_snapshot_boxed<'a>(
        &'a self,
        archive: &'a [u8],
        meta: &'a BackupMeta,
    ) -> Pin<Box<dyn Future<Output = Result<(), SyncError>> + Send + 'a>>;

    /// Downloads the encrypted backup archive identified by `id`.
    fn pull_snapshot_boxed<'a>(
        &'a self,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, SyncError>> + Send + 'a>>;

    /// Deletes the backup snapshot identified by `id`.
    fn delete_snapshot_boxed<'a>(
        &'a self,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), SyncError>> + Send + 'a>>;
}

impl<T: BackupBackend> DynBackupBackend for T {
    fn list_snapshots_boxed(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<BackupMeta>, SyncError>> + Send + '_>> {
        Box::pin(self.list_snapshots())
    }

    fn push_snapshot_boxed<'a>(
        &'a self,
        archive: &'a [u8],
        meta: &'a BackupMeta,
    ) -> Pin<Box<dyn Future<Output = Result<(), SyncError>> + Send + 'a>> {
        Box::pin(self.push_snapshot(archive, meta))
    }

    fn pull_snapshot_boxed<'a>(
        &'a self,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, SyncError>> + Send + 'a>> {
        Box::pin(self.pull_snapshot(id))
    }

    fn delete_snapshot_boxed<'a>(
        &'a self,
        id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), SyncError>> + Send + 'a>> {
        Box::pin(self.delete_snapshot(id))
    }
}
