//! Encrypted ZIP + Argon2id + AES-256-GCM archive packing and restoration for Verve's
//! syncable configuration domain (`settings.toml`, `profiles/`, and `overrides/`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path};
use std::time::{SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Key, KeyInit, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use verve_config::{ConfigManager, SchemaDomain, SyncableConfig, atomic_write_bytes};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::{BackupMeta, SyncError};

/// Magic header prefix identifying Verve encrypted backup archives.
pub const ARCHIVE_MAGIC: [u8; 4] = *b"VRVB";

/// Current binary envelope version for Verve encrypted backup archives.
pub const ARCHIVE_FORMAT_VERSION: u8 = 1;

const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const GCM_TAG_LEN: usize = 16;
const HEADER_LEN: usize = 4 + 1 + 4 + 4 + 4 + SALT_LEN + NONCE_LEN;

const MAX_KDF_MEMORY_KIB: u32 = 262_144; // 256 MiB safety cap
const MIN_KDF_MEMORY_KIB: u32 = 8;
const MAX_KDF_ITERATIONS: u32 = 16;
const MAX_KDF_PARALLELISM: u32 = 16;

const MAX_ARCHIVE_ENTRIES: usize = 1_024;
const MAX_UNCOMPRESSED_TOTAL_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB

/// Maximum encrypted backup archive file size accepted by [`restore_encrypted_archive_from_file`] (`64 MiB`).
pub const MAX_ENCRYPTED_ARCHIVE_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Argon2id key derivation parameters embedded into each encrypted backup archive header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveKdfParams {
    /// Memory cost in KiB (default: `19_456` KiB / ~19 MiB).
    pub memory_kib: u32,
    /// Time cost / iteration count (default: `2`).
    pub iterations: u32,
    /// Degree of parallelism (default: `1`).
    pub parallelism: u32,
}

impl Default for ArchiveKdfParams {
    fn default() -> Self {
        Self {
            memory_kib: 19_456,
            iterations: 2,
            parallelism: 1,
        }
    }
}

impl ArchiveKdfParams {
    /// Lightweight Argon2id parameters suitable for unit/integration tests.
    pub const fn fast_for_tests() -> Self {
        Self {
            memory_kib: 1_024,
            iterations: 1,
            parallelism: 1,
        }
    }

    fn validate(self) -> Result<Params, SyncError> {
        if !(MIN_KDF_MEMORY_KIB..=MAX_KDF_MEMORY_KIB).contains(&self.memory_kib) {
            return Err(SyncError::InvalidArchive(format!(
                "unsupported Argon2id memory parameter: {} KiB",
                self.memory_kib
            )));
        }
        if !(1..=MAX_KDF_ITERATIONS).contains(&self.iterations) {
            return Err(SyncError::InvalidArchive(format!(
                "unsupported Argon2id iteration parameter: {}",
                self.iterations
            )));
        }
        if !(1..=MAX_KDF_PARALLELISM).contains(&self.parallelism) {
            return Err(SyncError::InvalidArchive(format!(
                "unsupported Argon2id parallelism parameter: {}",
                self.parallelism
            )));
        }
        Params::new(
            self.memory_kib,
            self.iterations,
            self.parallelism,
            Some(KEY_LEN),
        )
        .map_err(|err| SyncError::InvalidArchive(format!("invalid Argon2id params: {err}")))
    }
}

/// Metadata manifest stored inside the encrypted ZIP payload at `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveManifest {
    /// Logical archive schema version.
    pub format_version: u32,
    /// Creation timestamp as Unix epoch seconds.
    pub created_at_unix_secs: u64,
    /// Verve package version that created this backup.
    pub app_version: String,
    /// Sorted list of relative syncable file paths included in the archive.
    pub files: Vec<String>,
}

/// Computes the lowercase hex-encoded SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Validates that a snapshot identifier contains only safe filename characters (`A-Za-z0-9._-`)
/// and cannot traverse directories.
pub fn validate_snapshot_id(id: &str) -> Result<(), SyncError> {
    if id.is_empty() || id.len() > 128 {
        return Err(SyncError::InvalidConfig(
            "snapshot id must be between 1 and 128 characters".into(),
        ));
    }
    if id.starts_with('.') || id.contains("..") {
        return Err(SyncError::InvalidConfig(format!(
            "unsafe snapshot id `{id}`"
        )));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(SyncError::InvalidConfig(format!(
            "snapshot id `{id}` contains invalid characters"
        )));
    }
    Ok(())
}

/// Packs and encrypts Verve's syncable domain (`settings.toml`, `profiles/`, `overrides/`)
/// using default OWASP Argon2id + AES-256-GCM parameters.
pub fn create_encrypted_archive(
    manager: &ConfigManager,
    passphrase: &str,
) -> Result<(Vec<u8>, BackupMeta), SyncError> {
    create_encrypted_archive_with_params(manager, passphrase, ArchiveKdfParams::default())
}

/// Packs and encrypts Verve's syncable domain using explicit [`ArchiveKdfParams`].
pub fn create_encrypted_archive_with_params(
    manager: &ConfigManager,
    passphrase: &str,
    kdf_params: ArchiveKdfParams,
) -> Result<(Vec<u8>, BackupMeta), SyncError> {
    if passphrase.is_empty() {
        return Err(SyncError::InvalidConfig(
            "backup encryption passphrase must not be empty".into(),
        ));
    }

    let syncable = manager.load_syncable()?;
    let settings_toml = syncable.to_toml_string()?;

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    files.insert("settings.toml".to_owned(), settings_toml.into_bytes());

    let mut profile_names = BTreeSet::new();
    let mut override_names = BTreeSet::new();
    for entry in &syncable.profiles {
        profile_names.insert(entry.file_name.clone());
        if let Some(ref merge_file) = entry.merge_file_name {
            override_names.insert(merge_file.clone());
        }
        if let Some(ref script_file) = entry.script_file_name {
            override_names.insert(script_file.clone());
        }
    }
    override_names.insert(ConfigManager::GLOBAL_MERGE_FILE.to_owned());
    override_names.insert(ConfigManager::GLOBAL_SCRIPT_FILE.to_owned());

    for file_name in profile_names {
        let path = manager.profile_path(&file_name)?;
        if path.is_file() {
            files.insert(format!("profiles/{file_name}"), std::fs::read(&path)?);
        }
    }

    for file_name in override_names {
        let path = manager.override_path(&file_name)?;
        if path.is_file() {
            files.insert(format!("overrides/{file_name}"), std::fs::read(&path)?);
        }
    }

    let created_at_unix_secs = now_unix_secs();
    let manifest = ArchiveManifest {
        format_version: u32::from(ARCHIVE_FORMAT_VERSION),
        created_at_unix_secs,
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        files: files.keys().cloned().collect(),
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| SyncError::InvalidArchive(format!("failed to serialize manifest: {err}")))?;

    let mut zip_buf = Vec::new();
    {
        let mut writer = ZipWriter::new(Cursor::new(&mut zip_buf));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        writer
            .start_file("manifest.json", options)
            .map_err(|err| SyncError::InvalidArchive(format!("zip write error: {err}")))?;
        writer.write_all(&manifest_bytes)?;

        for (rel_path, content) in &files {
            writer
                .start_file(rel_path, options)
                .map_err(|err| SyncError::InvalidArchive(format!("zip write error: {err}")))?;
            writer.write_all(content)?;
        }

        writer
            .finish()
            .map_err(|err| SyncError::InvalidArchive(format!("zip finalize error: {err}")))?;
    }

    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::fill(&mut salt);
    rand::fill(&mut nonce_bytes);

    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(&ARCHIVE_MAGIC);
    header.push(ARCHIVE_FORMAT_VERSION);
    header.extend_from_slice(&kdf_params.memory_kib.to_be_bytes());
    header.extend_from_slice(&kdf_params.iterations.to_be_bytes());
    header.extend_from_slice(&kdf_params.parallelism.to_be_bytes());
    header.extend_from_slice(&salt);
    header.extend_from_slice(&nonce_bytes);
    debug_assert_eq!(header.len(), HEADER_LEN);

    let key_bytes = derive_key(passphrase, &salt, kdf_params)?;
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(key_bytes));
    let nonce = Nonce::from(nonce_bytes);

    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: &zip_buf,
                aad: &header,
            },
        )
        .map_err(|err| SyncError::Backend(format!("AES-256-GCM encryption failed: {err}")))?;

    let mut archive = Vec::with_capacity(HEADER_LEN + ciphertext.len());
    archive.extend_from_slice(&header);
    archive.extend_from_slice(&ciphertext);

    let checksum_sha256 = sha256_hex(&archive);
    let short_hash = &checksum_sha256[..8];
    let id = format!("verve-backup-{created_at_unix_secs}-{short_hash}");
    let meta = BackupMeta {
        id,
        created_at_unix_secs,
        size_bytes: archive.len() as u64,
        checksum_sha256,
    };

    Ok((archive, meta))
}

/// Decrypts, validates, and atomically restores an encrypted Verve syncable backup archive
/// into `manager`, leaving `local.toml`, `state.db`, `runtime/`, and `logs/` untouched.
pub fn restore_encrypted_archive(
    manager: &ConfigManager,
    archive: &[u8],
    passphrase: &str,
) -> Result<SyncableConfig, SyncError> {
    if manager.is_read_only(SchemaDomain::Syncable) {
        return Err(SyncError::InvalidConfig(
            "syncable configuration is read-only (written by a newer Verve version); refusing to restore backup"
                .into(),
        ));
    }

    if passphrase.is_empty() {
        return Err(SyncError::InvalidConfig(
            "backup decryption passphrase must not be empty".into(),
        ));
    }

    if archive.len() < HEADER_LEN + GCM_TAG_LEN {
        return Err(SyncError::InvalidPassphraseOrCorrupt(
            "archive is too short to contain a valid header and authentication tag".into(),
        ));
    }

    let header = &archive[..HEADER_LEN];
    if header[0..4] != ARCHIVE_MAGIC {
        return Err(SyncError::InvalidArchive(
            "unrecognized backup archive magic header".into(),
        ));
    }
    let version = header[4];
    if version != ARCHIVE_FORMAT_VERSION {
        return Err(SyncError::InvalidArchive(format!(
            "unsupported backup archive version {version} (expected {ARCHIVE_FORMAT_VERSION})"
        )));
    }

    let memory_kib = u32::from_be_bytes([header[5], header[6], header[7], header[8]]);
    let iterations = u32::from_be_bytes([header[9], header[10], header[11], header[12]]);
    let parallelism = u32::from_be_bytes([header[13], header[14], header[15], header[16]]);
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&header[17..33]);
    let mut nonce_bytes = [0u8; NONCE_LEN];
    nonce_bytes.copy_from_slice(&header[33..45]);

    let kdf_params = ArchiveKdfParams {
        memory_kib,
        iterations,
        parallelism,
    };
    let key_bytes = derive_key(passphrase, &salt, kdf_params)?;
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(key_bytes));
    let nonce = Nonce::from(nonce_bytes);

    let zip_bytes = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &archive[HEADER_LEN..],
                aad: header,
            },
        )
        .map_err(|_| {
            SyncError::InvalidPassphraseOrCorrupt(
                "authentication failed; check the passphrase or archive integrity".into(),
            )
        })?;

    let ArchivePayload {
        settings_toml,
        profiles,
        overrides,
    } = parse_archive_payload(zip_bytes)?;
    // Also validate every entry name through ConfigManager's path sanitizer before touching disk.
    for file_name in profiles.keys() {
        let _ = manager.profile_path(file_name)?;
    }
    for file_name in overrides.keys() {
        let _ = manager.override_path(file_name)?;
    }
    let restored = SyncableConfig::from_toml_str(&settings_toml)?;

    // Validate all referenced profile YAMLs and per-profile overrides exist before touching disk.
    for entry in &restored.profiles {
        if !profiles.contains_key(&entry.file_name) {
            return Err(SyncError::InvalidArchive(format!(
                "backup archive is missing profile YAML `profiles/{}` referenced by `{}`",
                entry.file_name, entry.id
            )));
        }
        if let Some(ref merge_file) = entry.merge_file_name
            && !overrides.contains_key(merge_file)
        {
            return Err(SyncError::InvalidArchive(format!(
                "backup archive is missing merge override `overrides/{merge_file}` referenced by `{}`",
                entry.id
            )));
        }
        if let Some(ref script_file) = entry.script_file_name
            && !overrides.contains_key(script_file)
        {
            return Err(SyncError::InvalidArchive(format!(
                "backup archive is missing script override `overrides/{script_file}` referenced by `{}`",
                entry.id
            )));
        }
    }

    // Snapshot existing profiles/ and overrides/ before mutating disk, write restored files,
    // commit settings.toml, and roll back on any failure so existing user data is never lost.
    apply_restore_files_and_commit(manager, &profiles, &overrides, || {
        manager.save_syncable(&restored)?;
        Ok(())
    })?;

    Ok(restored)
}

fn snapshot_regular_files(dir: &Path) -> Result<BTreeMap<String, Vec<u8>>, SyncError> {
    let mut snapshot = BTreeMap::new();
    if !dir.is_dir() {
        return Ok(snapshot);
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            snapshot.insert(name.to_owned(), std::fs::read(&path)?);
        }
    }
    Ok(snapshot)
}

fn rollback_directory_files(dir: &Path, previous: &BTreeMap<String, Vec<u8>>) {
    for (file_name, bytes) in previous {
        let _ = atomic_write_bytes(&dir.join(file_name), bytes);
    }
    let keep: BTreeSet<String> = previous.keys().cloned().collect();
    let _ = prune_unlisted_files(dir, &keep);
}

fn rollback_settings_file(path: &Path, previous: Option<&[u8]>) {
    match previous {
        Some(bytes) => {
            let _ = atomic_write_bytes(path, bytes);
        }
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn apply_restore_files_and_commit<F>(
    manager: &ConfigManager,
    profiles: &BTreeMap<String, Vec<u8>>,
    overrides: &BTreeMap<String, Vec<u8>>,
    commit_settings: F,
) -> Result<(), SyncError>
where
    F: FnOnce() -> Result<(), SyncError>,
{
    apply_restore_files_with_pruner(
        manager,
        profiles,
        overrides,
        commit_settings,
        prune_unlisted_files,
    )
}

fn apply_restore_files_with_pruner<F, P>(
    manager: &ConfigManager,
    profiles: &BTreeMap<String, Vec<u8>>,
    overrides: &BTreeMap<String, Vec<u8>>,
    commit_settings: F,
    mut pruner: P,
) -> Result<(), SyncError>
where
    F: FnOnce() -> Result<(), SyncError>,
    P: FnMut(&Path, &BTreeSet<String>) -> Result<(), SyncError>,
{
    let profiles_dir = manager.profiles_dir();
    let overrides_dir = manager.overrides_dir();
    let settings_path = manager.settings_path();
    let prev_profiles = snapshot_regular_files(&profiles_dir)?;
    let prev_overrides = snapshot_regular_files(&overrides_dir)?;
    let prev_settings = match std::fs::read(&settings_path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(SyncError::Io(err)),
    };

    let stage_commit_and_prune = || -> Result<(), SyncError> {
        for (file_name, bytes) in profiles {
            let dest = manager.profile_path(file_name)?;
            atomic_write_bytes(&dest, bytes)?;
        }
        for (file_name, bytes) in overrides {
            let dest = manager.override_path(file_name)?;
            atomic_write_bytes(&dest, bytes)?;
        }
        commit_settings()?;

        let restored_profile_names: BTreeSet<String> = profiles.keys().cloned().collect();
        pruner(&profiles_dir, &restored_profile_names)?;

        let restored_override_names: BTreeSet<String> = overrides.keys().cloned().collect();
        pruner(&overrides_dir, &restored_override_names)?;

        Ok(())
    };

    if let Err(err) = stage_commit_and_prune() {
        rollback_settings_file(&settings_path, prev_settings.as_deref());
        rollback_directory_files(&profiles_dir, &prev_profiles);
        rollback_directory_files(&overrides_dir, &prev_overrides);
        return Err(err);
    }

    Ok(())
}

/// Entries of a decrypted backup ZIP payload, validated but not yet written to disk.
#[derive(Debug)]
pub(crate) struct ArchivePayload {
    /// Raw `settings.toml` text.
    pub(crate) settings_toml: String,
    /// Profile YAML bytes keyed by single-segment file name inside `profiles/`.
    pub(crate) profiles: BTreeMap<String, Vec<u8>>,
    /// Override bytes keyed by single-segment file name inside `overrides/`.
    pub(crate) overrides: BTreeMap<String, Vec<u8>>,
}

/// Parses and validates a decrypted backup ZIP payload without touching the filesystem.
///
/// Enforces the entry-count and total-uncompressed-size limits, rejects absolute or traversing
/// entry paths and anything outside `manifest.json`, `settings.toml`, `profiles/<name>`, and
/// `overrides/<name>` (each `<name>` a single normal path segment), and requires
/// `settings.toml`. This is the attacker-reachable part of restore once the archive is
/// authenticated, and is exercised directly by the `backup_archive` fuzz target.
pub(crate) fn parse_archive_payload(zip_bytes: Vec<u8>) -> Result<ArchivePayload, SyncError> {
    let mut zip = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|err| SyncError::InvalidArchive(format!("invalid ZIP payload: {err}")))?;

    if zip.len() > MAX_ARCHIVE_ENTRIES {
        return Err(SyncError::InvalidArchive(format!(
            "archive contains {} entries, exceeding safety limit {MAX_ARCHIVE_ENTRIES}",
            zip.len()
        )));
    }

    let mut settings_raw: Option<String> = None;
    let mut profiles: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut overrides: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut seen_entries: BTreeSet<String> = BTreeSet::new();
    let mut total_uncompressed: u64 = 0;

    for idx in 0..zip.len() {
        let mut entry = zip
            .by_index(idx)
            .map_err(|err| SyncError::InvalidArchive(format!("failed to read zip entry: {err}")))?;

        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|err| SyncError::InvalidArchive(format!("invalid zip entry name: {err}")))?
            .replace('\\', "/");
        if name.starts_with('/') || name.contains("..") {
            return Err(SyncError::InvalidArchive(format!(
                "unsafe archive entry path `{name}`"
            )));
        }
        if !seen_entries.insert(name.to_ascii_lowercase()) {
            return Err(SyncError::InvalidArchive(format!(
                "duplicate archive entry `{name}`"
            )));
        }

        let mut buf = Vec::new();
        let remaining = MAX_UNCOMPRESSED_TOTAL_BYTES.saturating_sub(total_uncompressed);
        entry
            .by_ref()
            .take(remaining.saturating_add(1))
            .read_to_end(&mut buf)?;
        total_uncompressed = total_uncompressed.saturating_add(buf.len() as u64);
        if total_uncompressed > MAX_UNCOMPRESSED_TOTAL_BYTES {
            return Err(SyncError::InvalidArchive(
                "uncompressed archive payload exceeds 64 MiB safety limit".into(),
            ));
        }

        if name == "manifest.json" {
            let manifest: ArchiveManifest = serde_json::from_slice(&buf).map_err(|err| {
                SyncError::InvalidArchive(format!("malformed manifest.json: {err}"))
            })?;
            if manifest.format_version != u32::from(ARCHIVE_FORMAT_VERSION) {
                return Err(SyncError::InvalidArchive(format!(
                    "unsupported manifest format_version {} (expected {})",
                    manifest.format_version, ARCHIVE_FORMAT_VERSION
                )));
            }
        } else if name == "settings.toml" {
            let text = String::from_utf8(buf).map_err(|err| {
                SyncError::InvalidArchive(format!("settings.toml is not valid UTF-8: {err}"))
            })?;
            settings_raw = Some(text);
        } else if let Some(file_name) = name.strip_prefix("profiles/") {
            validate_single_segment("profiles", file_name)?;
            profiles.insert(file_name.to_owned(), buf);
        } else if let Some(file_name) = name.strip_prefix("overrides/") {
            validate_single_segment("overrides", file_name)?;
            overrides.insert(file_name.to_owned(), buf);
        } else {
            return Err(SyncError::InvalidArchive(format!(
                "unexpected file `{name}` outside Verve syncable domain"
            )));
        }
    }

    let settings_toml = settings_raw.ok_or_else(|| {
        SyncError::InvalidArchive("backup archive is missing required `settings.toml`".into())
    })?;
    Ok(ArchivePayload {
        settings_toml,
        profiles,
        overrides,
    })
}

/// Creates an encrypted backup archive and atomically writes it to `dest_path`.
pub fn export_encrypted_archive_to_file(
    manager: &ConfigManager,
    passphrase: &str,
    dest_path: &Path,
) -> Result<BackupMeta, SyncError> {
    let (archive, meta) = create_encrypted_archive(manager, passphrase)?;
    atomic_write_bytes(dest_path, &archive)?;
    Ok(meta)
}

/// Reads an encrypted backup archive from `src_path` (capped at [`MAX_ENCRYPTED_ARCHIVE_FILE_BYTES`]),
/// decrypts it, and restores it into `manager`.
pub fn restore_encrypted_archive_from_file(
    manager: &ConfigManager,
    passphrase: &str,
    src_path: &Path,
) -> Result<SyncableConfig, SyncError> {
    let file = std::fs::File::open(src_path)?;
    if let Ok(meta) = file.metadata()
        && meta.len() > MAX_ENCRYPTED_ARCHIVE_FILE_BYTES
    {
        return Err(SyncError::InvalidArchive(format!(
            "encrypted archive file exceeds maximum allowed size ({} > {MAX_ENCRYPTED_ARCHIVE_FILE_BYTES} bytes)",
            meta.len()
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_ENCRYPTED_ARCHIVE_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if (bytes.len() as u64) > MAX_ENCRYPTED_ARCHIVE_FILE_BYTES {
        return Err(SyncError::InvalidArchive(format!(
            "encrypted archive file exceeds maximum allowed size ({MAX_ENCRYPTED_ARCHIVE_FILE_BYTES} bytes)"
        )));
    }
    restore_encrypted_archive(manager, &bytes, passphrase)
}

fn derive_key(
    passphrase: &str,
    salt: &[u8; SALT_LEN],
    params: ArchiveKdfParams,
) -> Result<[u8; KEY_LEN], SyncError> {
    let argon2_params = params.validate()?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon2_params);
    let mut key = [0u8; KEY_LEN];
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .map_err(|err| SyncError::Backend(format!("Argon2id key derivation failed: {err}")))?;
    Ok(key)
}

fn validate_single_segment(dir: &str, file_name: &str) -> Result<(), SyncError> {
    // Same rule as `verve-config`'s file-name sanitizer: exactly one normal component, so no
    // drive prefix (`C:x`), root, `.` or `..` can make `dir.join(file_name)` leave `dir`.
    let mut components = Path::new(file_name).components();
    let single_normal = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    );
    if !single_normal
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name == "."
        || file_name == ".."
    {
        return Err(SyncError::InvalidArchive(format!(
            "invalid {dir} file name `{file_name}`"
        )));
    }
    Ok(())
}

fn prune_unlisted_files(dir: &Path, keep: &BTreeSet<String>) -> Result<(), SyncError> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str()
            && !keep.contains(name)
        {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, body) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn payload_parser_accepts_syncable_entries_and_rejects_escapes() {
        let ok = parse_archive_payload(zip_with(&[
            ("settings.toml", b"schema_version = 1\n"),
            ("profiles/a.yaml", b"proxies: []\n"),
            ("overrides/b.js", b"main\n"),
        ]))
        .unwrap();
        assert_eq!(ok.profiles.keys().collect::<Vec<_>>(), ["a.yaml"]);
        assert_eq!(ok.overrides.keys().collect::<Vec<_>>(), ["b.js"]);

        let mut unsafe_names = vec![
            "profiles/../settings.toml",
            "/settings.toml",
            "profiles/sub/a.yaml",
            "overrides/.",
            "elsewhere.txt",
        ];
        if cfg!(windows) {
            unsafe_names.push("profiles/C:evil.yaml");
        }
        for name in unsafe_names {
            let err = parse_archive_payload(zip_with(&[
                ("settings.toml", b"schema_version = 1\n"),
                (name, b"x"),
            ]))
            .expect_err(name);
            assert!(matches!(err, SyncError::InvalidArchive(_)), "{name}: {err}");
        }

        assert!(matches!(
            parse_archive_payload(zip_with(&[("profiles/a.yaml", b"x")])),
            Err(SyncError::InvalidArchive(_))
        ));
        assert!(parse_archive_payload(b"not a zip".to_vec()).is_err());
    }

    #[test]
    fn restore_rejects_read_only_syncable_domain_without_modifying_files() {
        let src_dir = tempfile::tempdir().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();

        let src = ConfigManager::open(src_dir.path()).unwrap();
        src.write_profile_yaml("from-backup.yaml", "mixed-port: 7890\n")
            .unwrap();
        src.write_override_file(ConfigManager::GLOBAL_MERGE_FILE, "allow-lan: true\n")
            .unwrap();
        let mut src_cfg = SyncableConfig::default();
        src_cfg.profiles.push(verve_config::ProfileEntry {
            id: "from-backup".into(),
            name: "Backup".into(),
            source: verve_config::ProfileSource::Local,
            file_name: "from-backup.yaml".into(),
            merge_file_name: None,
            script_file_name: None,
        });
        src.save_syncable(&src_cfg).unwrap();

        let (archive, _) = create_encrypted_archive_with_params(
            &src,
            "test-pass",
            ArchiveKdfParams::fast_for_tests(),
        )
        .unwrap();

        // Prepare destination with a future schema_version so syncable domain becomes read-only.
        let dst = ConfigManager::open(dst_dir.path()).unwrap();
        let future_toml = "schema_version = 999\nmixed_port = 18888\n";
        std::fs::write(dst.settings_path(), future_toml).unwrap();
        dst.write_profile_yaml("existing.yaml", "mixed-port: 18888\n")
            .unwrap();
        dst.write_override_file("existing.merge.yaml", "ipv6: true\n")
            .unwrap();

        let (_, notice) = dst.load_syncable_or_recover().unwrap();
        assert!(notice.is_some());
        assert!(dst.is_read_only(SchemaDomain::Syncable));

        let err = restore_encrypted_archive(&dst, &archive, "test-pass")
            .expect_err("read-only syncable domain must reject restore");
        assert!(matches!(err, SyncError::InvalidConfig(_)), "{err}");

        // Existing settings.toml, profiles/, and overrides/ must be completely untouched.
        assert_eq!(
            std::fs::read_to_string(dst.settings_path()).unwrap(),
            future_toml
        );
        assert_eq!(
            dst.read_profile_yaml("existing.yaml").unwrap(),
            "mixed-port: 18888\n"
        );
        assert_eq!(
            dst.read_override_file("existing.merge.yaml").unwrap(),
            "ipv6: true\n"
        );
        assert!(!dst.profile_path("from-backup.yaml").unwrap().exists());
    }

    #[test]
    fn restore_rolls_back_profiles_and_overrides_when_commit_fails() {
        let dir = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(dir.path()).unwrap();
        manager
            .write_profile_yaml("keep.yaml", "original-profile\n")
            .unwrap();
        manager
            .write_override_file("keep.merge.yaml", "original-override\n")
            .unwrap();

        let mut new_profiles = BTreeMap::new();
        new_profiles.insert("keep.yaml".into(), b"overwritten-profile\n".to_vec());
        new_profiles.insert("added.yaml".into(), b"new-profile\n".to_vec());

        let mut new_overrides = BTreeMap::new();
        new_overrides.insert("keep.merge.yaml".into(), b"overwritten-override\n".to_vec());
        new_overrides.insert("added.merge.yaml".into(), b"new-override\n".to_vec());

        let err = apply_restore_files_and_commit(&manager, &new_profiles, &new_overrides, || {
            Err(SyncError::Backend(
                "simulated settings commit failure".into(),
            ))
        })
        .expect_err("failed commit must return error");
        assert!(
            err.to_string()
                .contains("simulated settings commit failure")
        );

        // Rollback must restore original contents and remove newly introduced files.
        assert_eq!(
            manager.read_profile_yaml("keep.yaml").unwrap(),
            "original-profile\n"
        );
        assert_eq!(
            manager.read_override_file("keep.merge.yaml").unwrap(),
            "original-override\n"
        );
        assert!(!manager.profile_path("added.yaml").unwrap().exists());
        assert!(!manager.override_path("added.merge.yaml").unwrap().exists());
    }

    #[test]
    fn restore_rolls_back_settings_profiles_and_overrides_when_prune_fails() {
        let dir = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(dir.path()).unwrap();
        let orig_cfg = SyncableConfig {
            mixed_port: 17111,
            ..Default::default()
        };
        manager.save_syncable(&orig_cfg).unwrap();
        manager
            .write_profile_yaml("orig.yaml", "original-profile\n")
            .unwrap();
        manager
            .write_override_file("orig.merge.yaml", "original-override\n")
            .unwrap();

        let new_cfg = SyncableConfig {
            mixed_port: 17222,
            ..Default::default()
        };
        let mut new_profiles = BTreeMap::new();
        new_profiles.insert("restored.yaml".into(), b"restored-profile\n".to_vec());
        let new_overrides = BTreeMap::new();

        let err = apply_restore_files_with_pruner(
            &manager,
            &new_profiles,
            &new_overrides,
            || {
                manager.save_syncable(&new_cfg)?;
                Ok(())
            },
            |_dir, _keep| {
                Err(SyncError::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated locked file during prune",
                )))
            },
        )
        .expect_err("prune failure must propagate");
        assert!(err.to_string().contains("simulated locked file"));

        assert_eq!(manager.load_syncable().unwrap().mixed_port, 17111);
        assert_eq!(
            manager.read_profile_yaml("orig.yaml").unwrap(),
            "original-profile\n"
        );
        assert_eq!(
            manager.read_override_file("orig.merge.yaml").unwrap(),
            "original-override\n"
        );
        assert!(!manager.profile_path("restored.yaml").unwrap().exists());
    }

    #[test]
    fn payload_parser_rejects_duplicate_entries_and_unknown_manifest_version() {
        let dup_zip = zip_with(&[
            ("settings.toml", b"schema_version = 1\n"),
            ("profiles/a.yaml", b"proxies: []\n"),
            ("profiles/A.yaml", b"proxies: []\n"),
        ]);
        assert!(matches!(
            parse_archive_payload(dup_zip),
            Err(SyncError::InvalidArchive(msg)) if msg.contains("duplicate")
        ));

        let bad_manifest = serde_json::to_vec(&ArchiveManifest {
            format_version: 99,
            created_at_unix_secs: 1,
            app_version: "9.9.9".into(),
            files: vec!["settings.toml".into()],
        })
        .unwrap();
        let bad_ver_zip = zip_with(&[
            ("manifest.json", &bad_manifest),
            ("settings.toml", b"schema_version = 1\n"),
        ]);
        assert!(matches!(
            parse_archive_payload(bad_ver_zip),
            Err(SyncError::InvalidArchive(msg)) if msg.contains("format_version")
        ));
    }
}
