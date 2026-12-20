//! Shared read-only I/O, deduplication, YAML/JSON parsing, and normalization helpers for all
//! per-client import parsers.
#![allow(dead_code)] // Shared helpers used across Stage 2B per-client parsers.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_yaml_ng::{Mapping, Value};
use tempfile::TempDir;
use verve_config::{
    DEFAULT_DELAY_TEST_TIMEOUT_MS, DnsConfig, HotkeysConfig, MAX_DELAY_TEST_TIMEOUT_MS,
    MIN_DELAY_TEST_TIMEOUT_MS, ProfileEntry, ProfileSource, SyncableConfig, TunConfig,
    normalize_hotkey_shortcut,
};
use zip::ZipArchive;

use crate::error::CoreError;
use crate::subscription::MAX_SUBSCRIPTION_BODY_BYTES;

use super::{ClientImportNote, ImportClient};

/// Maximum size allowed when extracting a binary SQLite database (e.g. FlClash `database.sqlite`).
pub(super) const MAX_SQLITE_DB_BYTES: u64 = 64 * 1024 * 1024;

/// Shared context passed into every per-client parser submodule.
pub(super) struct ReadContext<'a> {
    /// Resolved data directory or `.zip` archive path reported in [`super::ClientImportPlan::source_dir`].
    pub(super) source_path: PathBuf,
    /// Unified read-only reader over the directory or `.zip` archive.
    pub(super) reader: SourceReader,
    /// Verve's current syncable configuration.
    pub(super) current: &'a SyncableConfig,
    /// Reports whether a TCP port can be used (free, or already Verve's own mixed port).
    pub(super) port_free: &'a dyn Fn(u16) -> bool,
    /// Returns the raw YAML of an existing Verve local profile for content deduplication.
    pub(super) existing_profile_yaml: &'a dyn Fn(&ProfileEntry) -> Option<String>,
    /// Notes accumulated while reading and planning.
    pub(super) notes: Vec<ClientImportNote>,
}

impl<'a> ReadContext<'a> {
    /// Reads a UTF-8 text file relative to the source root, recording
    /// [`ClientImportNote::UnreadableFile`] on error and returning `None` silently when missing.
    pub(super) fn read_text(&mut self, rel: &str) -> Option<String> {
        match self.reader.read_text(rel) {
            Ok(text) => text,
            Err(err) => {
                self.notes.push(ClientImportNote::UnreadableFile {
                    file: rel.to_owned(),
                    error: err.to_string(),
                });
                None
            }
        }
    }

    /// Reads a file inside `dir/` after validating `file_name` as a single safe path segment.
    pub(super) fn read_file_in_dir(&mut self, dir: &str, file_name: &str) -> Option<String> {
        let rel = format!("{dir}/{file_name}");
        if !is_safe_file_name(file_name) {
            self.notes.push(ClientImportNote::UnreadableFile {
                file: rel,
                error: "unsafe file name".into(),
            });
            return None;
        }
        self.read_text(&rel)
    }

    /// Reads and parses a YAML mapping relative to the source root, recording notes on I/O or
    /// parse failures.
    pub(super) fn read_yaml_mapping(&mut self, rel: &str) -> Option<Mapping> {
        let text = self.read_text(rel)?;
        match parse_mapping(&text) {
            Ok(map) => Some(map),
            Err(error) => {
                self.notes.push(ClientImportNote::Unparsable {
                    file: rel.to_owned(),
                    error,
                });
                None
            }
        }
    }

    /// Reads and parses an arbitrary YAML value (mapping, sequence, or scalar).
    pub(super) fn read_yaml_value(&mut self, rel: &str) -> Option<Value> {
        let text = self.read_text(rel)?;
        match parse_yaml_value(&text) {
            Ok(value) => Some(value),
            Err(error) => {
                self.notes.push(ClientImportNote::Unparsable {
                    file: rel.to_owned(),
                    error,
                });
                None
            }
        }
    }

    /// Reads and parses a JSON value relative to the source root.
    pub(super) fn read_json_value(&mut self, rel: &str) -> Option<serde_json::Value> {
        let text = self.read_text(rel)?;
        match serde_json::from_str(&text) {
            Ok(value) => Some(value),
            Err(err) => {
                self.notes.push(ClientImportNote::Unparsable {
                    file: rel.to_owned(),
                    error: err.to_string(),
                });
                None
            }
        }
    }

    /// Extracts a binary file (such as `database.sqlite`) to an on-disk path, recording
    /// [`ClientImportNote::UnreadableFile`] on error.
    pub(super) fn extract_file(&mut self, rel: &str) -> Option<ExtractedFile> {
        match self.reader.extract_to_temp_file(rel) {
            Ok(file) => file,
            Err(err) => {
                self.notes.push(ClientImportNote::UnreadableFile {
                    file: rel.to_owned(),
                    error: err.to_string(),
                });
                None
            }
        }
    }

    /// Creates an [`ExistingProfiles`] deduplicator backed by Verve's current profiles.
    pub(super) fn existing_profiles(&self) -> ExistingProfiles<'a> {
        ExistingProfiles::new(self.current, self.existing_profile_yaml)
    }
}

/// On-disk handle for a binary file extracted from a [`SourceReader`] (e.g. `database.sqlite`).
///
/// For directory sources this points directly at the existing file (preserving SQLite `-wal`/`-shm`
/// sidecars); for `.zip` archives it holds a [`TempDir`] containing the extracted database plus
/// any sibling `-wal`/`-shm` sidecars, removed automatically on drop.
pub(super) enum ExtractedFile {
    /// Existing regular file inside a directory source.
    Existing(PathBuf),
    /// Temporary directory extracted from a `.zip` archive (cleaned up on drop).
    TempDir { _dir: TempDir, path: PathBuf },
}

impl ExtractedFile {
    /// Filesystem path suitable for passing to `rusqlite::Connection::open_with_flags`.
    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Existing(path) => path.as_path(),
            Self::TempDir { path, .. } => path.as_path(),
        }
    }
}

/// Unified read-only reader backed by either a local directory or a `.zip` backup archive.
///
/// Every path passed to [`SourceReader`] is validated against path traversal / Zip-Slip before
/// touching the filesystem or archive, and reads are capped at [`MAX_SUBSCRIPTION_BODY_BYTES`]
/// (or [`MAX_SQLITE_DB_BYTES`] for [`Self::extract_to_temp_file`]).
pub(super) struct SourceReader {
    root: PathBuf,
    backend: SourceBackend,
}

enum SourceBackend {
    Dir,
    Zip {
        archive: ZipArchive<File>,
        /// Normalized forward-slash relative path -> entry index in `archive`.
        entries: HashMap<String, usize>,
    },
}

impl SourceReader {
    /// Opens `source` for `client`, validating that it matches `client`'s directory or `.zip`
    /// backup layout.
    pub(super) fn open(client: ImportClient, source: &Path) -> Result<Self, CoreError> {
        if source.is_file() {
            if !client.accepts_zip_archive() {
                return Err(CoreError::InvalidInput(format!(
                    "`{}` is not a {} data directory",
                    source.display(),
                    client.display_name()
                )));
            }
            let reader = Self::open_zip(source)?;
            if !reader.zip_matches_client(client) {
                return Err(CoreError::InvalidInput(format!(
                    "`{}` is not a valid {} backup archive",
                    source.display(),
                    client.display_name()
                )));
            }
            return Ok(reader);
        }

        if let Some(resolved) = client.resolve_data_dir(source) {
            return Ok(Self::open_dir(resolved));
        }

        Err(CoreError::InvalidInput(format!(
            "`{}` is not a {} data directory",
            source.display(),
            client.display_name()
        )))
    }

    /// Creates a directory-backed reader rooted at `root`.
    pub(super) fn open_dir(root: PathBuf) -> Self {
        Self {
            root,
            backend: SourceBackend::Dir,
        }
    }

    /// Creates a `.zip`-backed reader from `path`, indexing safe regular file entries.
    pub(super) fn open_zip(path: &Path) -> Result<Self, CoreError> {
        let file = File::open(path).map_err(|err| {
            CoreError::InvalidInput(format!("failed to open `{}`: {err}", path.display()))
        })?;
        let mut archive = ZipArchive::new(file).map_err(|err| {
            CoreError::InvalidInput(format!(
                "`{}` is not a valid zip archive: {err}",
                path.display()
            ))
        })?;
        let mut entries = HashMap::new();
        for idx in 0..archive.len() {
            let Ok(entry) = archive.by_index(idx) else {
                continue;
            };
            if !entry.is_file() {
                continue;
            }
            if let Ok(name) = entry.name()
                && let Some(norm) = normalize_safe_rel_path(name.as_ref())
            {
                entries.entry(norm).or_insert(idx);
            }
        }
        // Unwrap a single synthetic top-level directory (e.g. `backup/config.json`) unless it is
        // already a known client content subfolder.
        if let Some(prefix) = common_single_top_dir(&entries) {
            let strip = format!("{prefix}/");
            entries = entries
                .into_iter()
                .filter_map(|(k, v)| k.strip_prefix(&strip).map(|rest| (rest.to_owned(), v)))
                .collect();
        }
        Ok(Self {
            root: path.to_path_buf(),
            backend: SourceBackend::Zip { archive, entries },
        })
    }

    /// Returns `true` when backed by a `.zip` archive rather than a directory.
    pub(super) fn is_zip(&self) -> bool {
        matches!(self.backend, SourceBackend::Zip { .. })
    }

    /// Resolved directory or `.zip` path.
    pub(super) fn root_path(&self) -> &Path {
        &self.root
    }

    /// Returns `true` when `rel` is a safe relative path referring to an existing regular file.
    pub(super) fn exists(&self, rel: &str) -> bool {
        let Some(norm) = normalize_safe_rel_path(rel) else {
            return false;
        };
        match &self.backend {
            SourceBackend::Dir => self.dir_path(&norm).is_file(),
            SourceBackend::Zip { entries, .. } => entries.contains_key(&norm),
        }
    }

    /// Reads raw bytes for `rel`, enforcing [`MAX_SUBSCRIPTION_BODY_BYTES`].
    ///
    /// Returns `Ok(None)` when the file does not exist, and `Err` on unsafe paths, I/O errors,
    /// or files exceeding the size limit.
    pub(super) fn read_bytes(&mut self, rel: &str) -> io::Result<Option<Vec<u8>>> {
        self.read_bytes_capped(rel, MAX_SUBSCRIPTION_BODY_BYTES as u64)
    }

    /// Reads UTF-8 text (BOM stripped) for `rel`; `Ok(None)` when the file does not exist.
    pub(super) fn read_text(&mut self, rel: &str) -> io::Result<Option<String>> {
        let Some(bytes) = self.read_bytes(rel)? else {
            return Ok(None);
        };
        let text = String::from_utf8(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not valid UTF-8"))?;
        Ok(Some(match text.strip_prefix('\u{feff}') {
            Some(rest) => rest.to_owned(),
            None => text,
        }))
    }

    /// Lists direct regular file names inside `rel_dir` (pass `""` for the root), sorted
    /// lexicographically. Missing directories yield an empty `Vec`.
    pub(super) fn list_files_in_dir(&self, rel_dir: &str) -> io::Result<Vec<String>> {
        let trimmed = rel_dir.trim().trim_matches(['/', '\\']);
        let norm_dir = if trimmed.is_empty() {
            String::new()
        } else {
            normalize_safe_rel_path(trimmed).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "unsafe directory name")
            })?
        };

        match &self.backend {
            SourceBackend::Dir => {
                let target = if norm_dir.is_empty() {
                    self.root.clone()
                } else {
                    self.dir_path(&norm_dir)
                };
                let entries = match std::fs::read_dir(&target) {
                    Ok(entries) => entries,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                    Err(err) => return Err(err),
                };
                let mut names = BTreeSet::new();
                for entry in entries {
                    let entry = entry?;
                    if entry.file_type()?.is_file()
                        && let Some(name) = entry.file_name().to_str()
                    {
                        names.insert(name.to_owned());
                    }
                }
                Ok(names.into_iter().collect())
            }
            SourceBackend::Zip { entries, .. } => {
                let prefix = if norm_dir.is_empty() {
                    String::new()
                } else {
                    format!("{norm_dir}/")
                };
                let mut names = BTreeSet::new();
                for path in entries.keys() {
                    if let Some(rest) = path.strip_prefix(&prefix)
                        && !rest.is_empty()
                        && !rest.contains('/')
                    {
                        names.insert(rest.to_owned());
                    }
                }
                Ok(names.into_iter().collect())
            }
        }
    }

    /// Returns the file's modification timestamp in Unix seconds when backed by a directory.
    pub(super) fn file_modified_unix_secs(&self, rel: &str) -> Option<i64> {
        let norm = normalize_safe_rel_path(rel)?;
        match &self.backend {
            SourceBackend::Dir => {
                let modified = std::fs::metadata(self.dir_path(&norm))
                    .ok()?
                    .modified()
                    .ok()?;
                let secs = modified.duration_since(UNIX_EPOCH).ok()?.as_secs();
                i64::try_from(secs).ok()
            }
            SourceBackend::Zip { .. } => None,
        }
    }

    /// Materializes `rel` as an on-disk file (for binary readers such as `rusqlite`).
    ///
    /// Directory sources return [`ExtractedFile::Existing`] without copying; `.zip` sources stream
    /// the entry into a [`NamedTempFile`] capped at [`MAX_SQLITE_DB_BYTES`].
    pub(super) fn extract_to_temp_file(&mut self, rel: &str) -> io::Result<Option<ExtractedFile>> {
        let norm = normalize_safe_rel_path(rel)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsafe file name"))?;
        match &mut self.backend {
            SourceBackend::Dir => {
                let path = self.dir_path(&norm);
                let meta = match std::fs::metadata(&path) {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(err) => return Err(err),
                };
                if !meta.is_file() {
                    return Err(io::Error::other("not a regular file"));
                }
                if meta.len() > MAX_SQLITE_DB_BYTES {
                    return Err(io::Error::other(format!(
                        "file is larger than {} MiB",
                        MAX_SQLITE_DB_BYTES >> 20
                    )));
                }
                Ok(Some(ExtractedFile::Existing(path)))
            }
            SourceBackend::Zip { archive, entries } => {
                let Some(&idx) = entries.get(&norm) else {
                    return Ok(None);
                };
                let dir = TempDir::new()?;
                let base_name = norm.rsplit('/').next().unwrap_or(&norm);
                let dest_path = dir.path().join(base_name);
                extract_zip_entry_capped(archive, idx, &dest_path, MAX_SQLITE_DB_BYTES)?;

                // Extract optional SQLite WAL/SHM sidecars alongside the database so uncommitted
                // WAL frames in `.zip` backups are preserved when opened read-only.
                for suffix in ["-wal", "-shm"] {
                    let sidecar_rel = format!("{norm}{suffix}");
                    if let Some(&sidecar_idx) = entries.get(&sidecar_rel) {
                        let sidecar_dest = dir.path().join(format!("{base_name}{suffix}"));
                        extract_zip_entry_capped(
                            archive,
                            sidecar_idx,
                            &sidecar_dest,
                            MAX_SQLITE_DB_BYTES,
                        )?;
                    }
                }
                Ok(Some(ExtractedFile::TempDir {
                    _dir: dir,
                    path: dest_path,
                }))
            }
        }
    }

    fn read_bytes_capped(&mut self, rel: &str, max_bytes: u64) -> io::Result<Option<Vec<u8>>> {
        let norm = normalize_safe_rel_path(rel)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsafe file name"))?;
        match &mut self.backend {
            SourceBackend::Dir => {
                let path = self.dir_path(&norm);
                let meta = match std::fs::metadata(&path) {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(err) => return Err(err),
                };
                if !meta.is_file() {
                    return Err(io::Error::other("not a regular file"));
                }
                if meta.len() > max_bytes {
                    return Err(io::Error::other(format!(
                        "file is larger than {} MiB",
                        max_bytes >> 20
                    )));
                }
                Ok(Some(std::fs::read(&path)?))
            }
            SourceBackend::Zip { archive, entries } => {
                let Some(&idx) = entries.get(&norm) else {
                    return Ok(None);
                };
                let entry = archive
                    .by_index(idx)
                    .map_err(|err| io::Error::other(err.to_string()))?;
                if entry.size() > max_bytes {
                    return Err(io::Error::other(format!(
                        "file is larger than {} MiB",
                        max_bytes >> 20
                    )));
                }
                let mut buf = Vec::new();
                let mut limited = entry.take(max_bytes + 1);
                limited.read_to_end(&mut buf)?;
                if buf.len() as u64 > max_bytes {
                    return Err(io::Error::other(format!(
                        "file is larger than {} MiB",
                        max_bytes >> 20
                    )));
                }
                Ok(Some(buf))
            }
        }
    }

    fn dir_path(&self, norm_rel: &str) -> PathBuf {
        let mut path = self.root.clone();
        for seg in norm_rel.split('/') {
            path.push(seg);
        }
        path
    }

    fn zip_matches_client(&self, client: ImportClient) -> bool {
        let SourceBackend::Zip { entries, .. } = &self.backend else {
            return false;
        };
        match client {
            ImportClient::FlClash => {
                entries.contains_key("config.json")
                    || entries.contains_key("shared_preferences.json")
                    || (entries.contains_key("database.sqlite")
                        && entries.keys().any(|k| k.starts_with("profiles/")))
            }
            ImportClient::ClashMi => {
                entries.contains_key("profiles.json")
                    || entries.contains_key("setting.json")
                    || entries.contains_key("service_core_setting.json")
            }
            _ => false,
        }
    }
}

/// Checks whether `path` is a `.zip` backup archive matching `client`'s expected layout.
pub(super) fn looks_like_client_zip(client: ImportClient, path: &Path) -> bool {
    SourceReader::open_zip(path).is_ok_and(|reader| reader.zip_matches_client(client))
}

fn common_single_top_dir(entries: &HashMap<String, usize>) -> Option<String> {
    let mut shared: Option<&str> = None;
    for path in entries.keys() {
        let (first, rest) = path.split_once('/')?;
        if first.is_empty() || rest.is_empty() {
            return None;
        }
        match shared {
            None => shared = Some(first),
            Some(prev) if prev == first => {}
            Some(_) => return None,
        }
    }
    let top = shared?;
    if matches!(
        top,
        "profiles" | "override" | "rules" | "providers" | "profilePatchs"
    ) {
        return None;
    }
    Some(top.to_owned())
}

fn extract_zip_entry_capped(
    archive: &mut ZipArchive<File>,
    idx: usize,
    dest: &Path,
    max_bytes: u64,
) -> io::Result<()> {
    let entry = archive
        .by_index(idx)
        .map_err(|err| io::Error::other(err.to_string()))?;
    if entry.size() > max_bytes {
        return Err(io::Error::other(format!(
            "file is larger than {} MiB",
            max_bytes >> 20
        )));
    }
    let mut out = File::create(dest)?;
    let mut limited = entry.take(max_bytes + 1);
    let copied = io::copy(&mut limited, &mut out)?;
    if copied > max_bytes {
        let _ = std::fs::remove_file(dest);
        return Err(io::Error::other(format!(
            "file is larger than {} MiB",
            max_bytes >> 20
        )));
    }
    out.flush()
}

/// Validates a single relative file name (no separators, drive letters, or parent segments).
pub(super) fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '\0'])
        && !name.contains("..")
}

/// Validates and normalizes a relative path (`a/b/c.yaml`), rejecting absolute paths, drive
/// letters, NUL bytes, and `..` traversal components (Zip-Slip protection).
pub(super) fn normalize_safe_rel_path(rel: &str) -> Option<String> {
    if rel.is_empty() || rel.starts_with(['/', '\\']) || rel.contains([':', '\0']) {
        return None;
    }
    let mut parts = Vec::new();
    for segment in rel.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || segment.contains("..") {
            return None;
        }
        parts.push(segment);
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

// -------------------------------------------------------------------------------------------
// Profile deduplication

/// Checks candidate imported profiles against Verve's existing remote URLs and local YAML bodies.
pub(super) struct ExistingProfiles<'a> {
    urls: HashSet<&'a str>,
    current: &'a SyncableConfig,
    existing_profile_yaml: &'a dyn Fn(&ProfileEntry) -> Option<String>,
    local_contents: Option<Vec<String>>,
}

impl<'a> ExistingProfiles<'a> {
    /// Creates a deduplicator from Verve's current configuration and local profile reader.
    pub(super) fn new(
        current: &'a SyncableConfig,
        existing_profile_yaml: &'a dyn Fn(&ProfileEntry) -> Option<String>,
    ) -> Self {
        let urls = current
            .profiles
            .iter()
            .filter_map(|entry| match &entry.source {
                ProfileSource::Remote { url, .. } => Some(url.trim()),
                ProfileSource::Local => None,
            })
            .collect();
        Self {
            urls,
            current,
            existing_profile_yaml,
            local_contents: None,
        }
    }

    /// Returns `true` when Verve already has a remote profile with `url`.
    pub(super) fn has_remote_url(&self, url: &str) -> bool {
        self.urls.contains(url.trim())
    }

    /// Returns `true` when Verve already has a local profile with identical trimmed YAML.
    pub(super) fn has_local_content(&mut self, yaml: &str) -> bool {
        let contents = self.local_contents.get_or_insert_with(|| {
            self.current
                .profiles
                .iter()
                .filter(|entry| matches!(entry.source, ProfileSource::Local))
                .filter_map(self.existing_profile_yaml)
                .collect()
        });
        let trimmed = yaml.trim();
        contents.iter().any(|existing| existing.trim() == trimmed)
    }
}

// -------------------------------------------------------------------------------------------
// YAML / value helpers

/// Parses a YAML mapping; an empty or `null` document is an empty mapping.
pub(super) fn parse_mapping(text: &str) -> Result<Mapping, String> {
    match serde_yaml_ng::from_str::<Value>(text) {
        Ok(Value::Mapping(map)) => Ok(map),
        Ok(Value::Null) => Ok(Mapping::new()),
        Ok(_) => Err("expected a YAML mapping".into()),
        Err(err) => Err(err.to_string()),
    }
}

/// Parses an arbitrary YAML document.
pub(super) fn parse_yaml_value(text: &str) -> Result<Value, String> {
    serde_yaml_ng::from_str::<Value>(text).map_err(|err| err.to_string())
}

pub(super) fn get<'a>(map: &'a Mapping, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| !value.is_null())
}

pub(super) fn get_str<'a>(map: &'a Mapping, key: &str) -> Option<&'a str> {
    get(map, key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Reads a string or numeric scalar as a trimmed non-empty `String` (useful for YAML IDs that
/// some clients serialize without quotes).
pub(super) fn get_string_or_number(map: &Mapping, key: &str) -> Option<String> {
    let value = get(map, key)?;
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(n) = value.as_i64() {
        return Some(n.to_string());
    }
    if let Some(n) = value.as_u64() {
        return Some(n.to_string());
    }
    None
}

pub(super) fn get_bool(map: &Mapping, key: &str) -> Option<bool> {
    get(map, key)?.as_bool()
}

pub(super) fn get_u64(map: &Mapping, key: &str) -> Option<u64> {
    let value = get(map, key)?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

pub(super) fn get_i64(map: &Mapping, key: &str) -> Option<i64> {
    let value = get(map, key)?;
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

pub(super) fn string_list(value: &Value) -> Option<Vec<String>> {
    Some(
        value
            .as_sequence()?
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

pub(super) fn to_yaml(map: &Mapping) -> String {
    serde_yaml_ng::to_string(map).unwrap_or_default()
}

/// Returns `true` when `url` has an `http://` or `https://` scheme.
pub(super) fn is_http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Opens a SQLite database in read-only mode (for example FlClash's `database.sqlite`), falling
/// back to SQLite `immutable=1` URI mode when WAL/SHM creation fails on a read-only or locked
/// directory.
pub(super) fn open_readonly_sqlite(path: &Path) -> Result<rusqlite::Connection, rusqlite::Error> {
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let first_err = match rusqlite::Connection::open_with_flags(path, flags) {
        Ok(conn) => match conn.query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0)) {
            Ok(_) => return Ok(conn),
            Err(err) => err,
        },
        Err(err) => err,
    };

    // Fallback: URI `?mode=ro&immutable=1` avoids creating `-shm` on read-only media or locked
    // live WAL databases.
    let uri = sqlite_immutable_ro_uri(path);
    let uri_flags = flags | rusqlite::OpenFlags::SQLITE_OPEN_URI;
    match rusqlite::Connection::open_with_flags(uri, uri_flags) {
        Ok(conn) => {
            if conn
                .query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0))
                .is_ok()
            {
                return Ok(conn);
            }
            Err(first_err)
        }
        Err(_) => Err(first_err),
    }
}

fn sqlite_immutable_ro_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 32);
    encoded.push_str("file:");
    if !raw.starts_with('/') {
        // Windows drive paths (`C:/...`) require a leading `/` in `file:///C:/...` URIs.
        encoded.push_str("///");
    }
    for byte in raw.bytes() {
        match byte {
            b'?' => encoded.push_str("%3F"),
            b'#' => encoded.push_str("%23"),
            b'%' => encoded.push_str("%25"),
            b' ' => encoded.push_str("%20"),
            _ => encoded.push(byte as char),
        }
    }
    encoded.push_str("?mode=ro&immutable=1");
    encoded
}

/// Compiles a bounded regular expression (for example Clash for Windows `reg:` parser matchers).
pub(super) fn compile_regex(pattern: &str) -> Result<regex::Regex, regex::Error> {
    regex::RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .build()
}

/// Returns `true` when `text` is an ASCII-armored `age` encrypted payload.
pub(super) fn is_age_encrypted(text: &str) -> bool {
    text.trim_start()
        .starts_with("-----BEGIN AGE ENCRYPTED FILE-----")
}

// -------------------------------------------------------------------------------------------
// Overrides: Merge & Script helpers

/// Merge text worth importing: `None` for empty/comment-only YAML documents.
pub(super) fn meaningful_merge(text: &str) -> Option<String> {
    match parse_mapping(text) {
        Ok(map) if map.is_empty() => None,
        _ => Some(text.to_owned()),
    }
}

/// Script text worth importing: `None` when blank or an untouched default `function main` template.
pub(super) fn meaningful_script(text: &str) -> Option<String> {
    let code: String = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("//"))
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let template = code == "functionmain(config,profileName){returnconfig;}"
        || code == "functionmain(config){returnconfig;}";
    (!code.is_empty() && !template).then(|| text.to_owned())
}

/// Deep-merges `overlay` into `base`, recursively merging nested mappings while overwriting
/// scalars and sequences.
pub(super) fn deep_merge_mappings(base: &mut Mapping, overlay: Mapping) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(Value::Mapping(base_map)), Value::Mapping(overlay_map)) => {
                deep_merge_mappings(base_map, overlay_map);
            }
            (_, other) => {
                base.insert(key, other);
            }
        }
    }
}

/// Combines a profile's Merge YAML with sequence enhancements (`prepend` / `append` / `delete`
/// mappings) into Verve's `prepend-*` / `append-*` / `delete-*` Merge directives.
///
/// The Merge text is kept verbatim when there are no sequence items to convert.
pub(super) fn build_profile_merge(
    name: &str,
    merge_text: Option<&str>,
    sequences: &[(String, &str, &str)],
    notes: &mut Vec<ClientImportNote>,
) -> Option<String> {
    let mut additions: Vec<(String, Vec<Value>, bool)> = Vec::new();
    for (text, prepend_key, append_key) in sequences {
        let Ok(seq) = parse_mapping(text) else {
            notes.push(ClientImportNote::Unparsable {
                file: format!("{name} ({prepend_key})"),
                error: "sequence enhancement is not a YAML mapping".into(),
            });
            continue;
        };
        let list = |key: &str| {
            get(&seq, key)
                .and_then(Value::as_sequence)
                .cloned()
                .unwrap_or_default()
        };
        let (prepend, append, delete) = (list("prepend"), list("append"), list("delete"));
        if !delete.is_empty() {
            let delete_key = prepend_key.replacen("prepend-", "delete-", 1);
            additions.push((delete_key, delete, false));
        }
        if !prepend.is_empty() {
            additions.push(((*prepend_key).to_owned(), prepend, true));
        }
        if !append.is_empty() {
            additions.push(((*append_key).to_owned(), append, false));
        }
    }
    if additions.is_empty() {
        return merge_text.and_then(meaningful_merge);
    }

    let mut merge = match merge_text.map(parse_mapping) {
        None => Mapping::new(),
        Some(Ok(map)) => map,
        Some(Err(error)) => {
            // Never rewrite (and lose) a Merge that cannot be parsed; skip the sequences.
            notes.push(ClientImportNote::Unparsable {
                file: format!("{name} (merge)"),
                error,
            });
            return merge_text.map(str::to_owned);
        }
    };
    for (key, items, prepend) in additions {
        let slot = merge
            .entry(Value::from(key.as_str()))
            .or_insert_with(|| Value::Sequence(Vec::new()));
        if !slot.is_sequence() {
            *slot = Value::Sequence(Vec::new());
        }
        if let Value::Sequence(existing) = slot {
            if prepend {
                existing.splice(0..0, items);
            } else {
                existing.extend(items);
            }
        }
    }
    notes.push(ClientImportNote::SequencesConverted {
        name: name.to_owned(),
    });
    Some(to_yaml(&merge))
}

// -------------------------------------------------------------------------------------------
// Preferences, Network, DNS, and Hotkeys normalization

/// Parses `#RGB`, `#RGBA`, `#RRGGBB`, or `#RRGGBBAA` (alpha ignored) as `0xRRGGBB`.
pub(super) fn parse_hex_rgb(text: &str) -> Option<u32> {
    let digits = text.trim().strip_prefix('#')?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let full: String = match digits.len() {
        3 | 4 => digits[..3].chars().flat_map(|c| [c, c]).collect(),
        6 | 8 => digits[..6].to_owned(),
        _ => return None,
    };
    u32::from_str_radix(&full, 16).ok()
}

/// Parses `#hex` or `rgb(r, g, b)` CSS color strings into opaque ARGB (`0xFFRRGGBB`).
pub(super) fn parse_css_color_argb(text: &str) -> Option<u32> {
    if let Some(rgb) = parse_hex_rgb(text) {
        return Some(0xFF00_0000 | rgb);
    }
    let trimmed = text.trim();
    let inner = trimmed
        .strip_prefix("rgb(")
        .or_else(|| trimmed.strip_prefix("RGB("))?
        .strip_suffix(')')?;
    let mut parts = inner.split(',').map(|p| p.trim().parse::<u8>().ok());
    let r = u32::from(parts.next()??);
    let g = u32::from(parts.next()??);
    let b = u32::from(parts.next()??);
    if parts.next().is_some() {
        return None;
    }
    Some(0xFF00_0000 | (r << 16) | (g << 8) | b)
}

/// Maps source client locale tags into Verve's supported locales (`"zh-CN"` / `"en-US"`),
/// emitting [`ClientImportNote::UnknownLanguage`] when unrecognized.
pub(super) fn normalize_locale_tag(raw: &str, notes: &mut Vec<ClientImportNote>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh_cn" | "zhcn" | "zh-hans" | "zh_hans" => Some("zh-CN".into()),
        "en" | "en-us" | "en_us" => Some("en-US".into()),
        _ => {
            notes.push(ClientImportNote::UnknownLanguage(trimmed.to_owned()));
            None
        }
    }
}

/// Maps Mihomo/Clash log levels into Verve's four supported levels (`debug`, `info`, `warning`,
/// `error`).
pub(super) fn normalize_log_level(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "silent" | "error" => Some("error"),
        "warning" | "warn" => Some("warning"),
        "info" => Some("info"),
        "debug" => Some("debug"),
        _ => None,
    }
}

/// Maps Mihomo `find-process-mode` strings (`strict`, `always`, `off`).
pub(super) fn normalize_find_process_mode_opt(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "strict" => Some("strict"),
        "always" => Some("always"),
        "off" => Some("off"),
        _ => None,
    }
}

/// Known built-in latency probe URLs shipped as defaults by Mihomo and external Clash/Mihomo
/// clients (lowercased, without trailing slash).
const KNOWN_SOURCE_DEFAULT_DELAY_TEST_URLS: [&str; 12] = [
    "http://www.gstatic.com/generate_204",
    "https://www.gstatic.com/generate_204",
    "http://gstatic.com/generate_204",
    "https://gstatic.com/generate_204",
    "http://connectivitycheck.gstatic.com/generate_204",
    "https://connectivitycheck.gstatic.com/generate_204",
    "http://cp.cloudflare.com/generate_204",
    "https://cp.cloudflare.com/generate_204",
    "http://cp.cloudflare.com",
    "https://cp.cloudflare.com",
    "http://www.google.com/generate_204",
    "https://www.google.com/generate_204",
];

/// Known built-in latency probe timeouts (ms) shipped as defaults by external Clash/Mihomo clients
/// (`5000 ms` legacy default and Verve/CVR's `10000 ms` default).
const KNOWN_SOURCE_DEFAULT_DELAY_TEST_TIMEOUTS_MS: [u64; 2] =
    [5_000, DEFAULT_DELAY_TEST_TIMEOUT_MS];

/// Normalizes a source client's latency probe URL and timeout.
///
/// Values that are missing, invalid, or equal to a known untouched source-client built-in default
/// (such as `gstatic.com/generate_204`, `cp.cloudflare.com/generate_204` HTTP/HTTPS variants, or
/// `5000 ms` / `10000 ms`) resolve to `None` so Verve preserves its current/default latency probe
/// configuration (`http://cp.cloudflare.com/generate_204`, `10000 ms`). Only explicitly customized
/// URLs and timeouts are returned (with timeouts clamped to Verve's valid range).
pub(super) fn normalize_delay_test(
    raw_url: Option<&str>,
    raw_timeout_ms: Option<u64>,
) -> (Option<&str>, Option<u64>) {
    let url = raw_url.map(str::trim).filter(|url| {
        if !is_http_url(url) {
            return false;
        }
        let normalized = url.trim_end_matches('/').to_ascii_lowercase();
        !KNOWN_SOURCE_DEFAULT_DELAY_TEST_URLS.contains(&normalized.as_str())
    });
    let timeout = raw_timeout_ms
        .filter(|ms| *ms > 0 && !KNOWN_SOURCE_DEFAULT_DELAY_TEST_TIMEOUTS_MS.contains(ms))
        .map(|ms| ms.clamp(MIN_DELAY_TEST_TIMEOUT_MS, MAX_DELAY_TEST_TIMEOUT_MS));
    (url, timeout)
}

/// Extracts an explicit `SnifferMode` (`On` / `Off`) from a YAML mapping's `sniffer.enable` bool.
pub(super) fn extract_sniffer_mode(map: &Mapping) -> Option<verve_config::SnifferMode> {
    let sniffer = get(map, "sniffer").and_then(Value::as_mapping)?;
    match get_bool(sniffer, "enable")? {
        true => Some(verve_config::SnifferMode::On),
        false => Some(verve_config::SnifferMode::Off),
    }
}

/// Maps theme mode strings (`"system"`, `"auto"`, `"light"`, `"dark"`) to Verve's theme mode.
pub(super) fn normalize_theme_mode(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "system" | "auto" => Some("system".into()),
        "light" => Some("light".into()),
        "dark" => Some("dark".into()),
        _ => None,
    }
}

/// Splits a comma/semicolon/newline-delimited system proxy bypass string into clean entries.
pub(super) fn parse_bypass_list(raw: &str) -> Vec<String> {
    raw.split([',', ';', '\n'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Extracts Verve-supported TUN fields from a Mihomo `tun:` YAML mapping, keeping `current` for
/// omitted or unsupported values.
pub(super) fn extract_tun_config(
    tun_map: &Mapping,
    current: &TunConfig,
    notes: &mut Vec<ClientImportNote>,
) -> TunConfig {
    let mut tun = current.clone();
    if let Some(raw_stack) = get_str(tun_map, "stack") {
        let stack = raw_stack.to_ascii_lowercase();
        if matches!(stack.as_str(), "mips" | "system" | "gvisor" | "mixed") {
            tun.stack = stack;
        } else {
            notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "TUN stack `{raw_stack}` is not supported by Verve; kept `{}`",
                    current.stack
                ),
            });
        }
    }
    if let Some(v) = get_bool(tun_map, "auto-route") {
        tun.auto_route = v;
    }
    if let Some(v) = get_bool(tun_map, "strict-route") {
        tun.strict_route = v;
    }
    if let Some(list) = get(tun_map, "dns-hijack").and_then(string_list)
        && !list.is_empty()
    {
        tun.dns_hijack = list;
    }
    if let Some(mtu) = get_u64(tun_map, "mtu")
        .and_then(|mtu| u16::try_from(mtu).ok())
        .filter(|mtu| *mtu >= 1280)
    {
        tun.mtu = mtu;
    }
    if let Some(list) = get(tun_map, "route-exclude-address").and_then(string_list) {
        tun.route_exclude_address = list;
    }
    tun
}

/// Resolves a candidate mixed port against `port_free`, keeping `current_port` and emitting
/// [`ClientImportNote::PortKept`] when the candidate port is in use.
pub(super) fn extract_mixed_port_checked(
    candidate: Option<u16>,
    current_port: u16,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> u16 {
    let Some(port) = candidate.filter(|p| *p != 0) else {
        return current_port;
    };
    if port == current_port {
        return current_port;
    }
    if port_free(port) {
        port
    } else {
        notes.push(ClientImportNote::PortKept {
            port,
            kept: current_port,
        });
        current_port
    }
}

/// Builds a Verve raw-YAML [`DnsConfig`] from a Mihomo `dns:` mapping and optional `hosts:`
/// mapping.
pub(super) fn extract_dns_yaml(
    dns_map: &Mapping,
    hosts_map: Option<&Mapping>,
    enabled: bool,
    current: &DnsConfig,
) -> DnsConfig {
    let mut doc = Mapping::new();
    doc.insert(Value::from("dns"), Value::Mapping(dns_map.clone()));
    if let Some(hosts) = hosts_map
        && !hosts.is_empty()
    {
        doc.insert(Value::from("hosts"), Value::Mapping(hosts.clone()));
    }
    let mut dns = current.clone();
    dns.mode = "yaml".into();
    dns.raw_yaml = to_yaml(&doc);
    dns.enabled = enabled;
    dns
}

/// Verve global hotkey action targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HotkeyTarget {
    /// Show or hide the main Verve window.
    Window,
    /// Toggle OS system proxy.
    SystemProxy,
    /// Toggle TUN capture.
    Tun,
    /// Cycle proxy routing mode.
    CycleProxyMode,
    /// Restart the Mihomo kernel.
    RestartKernel,
}

/// Normalizes an Electron / Tauri / desktop accelerator string into Verve's canonical hotkey
/// format (`Win+Ctrl+Alt+Shift+<Key>`).
pub(super) fn extract_hotkey_shortcut(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rewritten: Vec<&str> = trimmed
        .split('+')
        .map(|segment| {
            let token = segment.trim();
            match token.to_ascii_lowercase().as_str() {
                "commandorcontrol" | "cmdorcontrol" | "cmdorctrl" => "Ctrl",
                _ => token,
            }
        })
        .collect();
    normalize_hotkey_shortcut(&rewritten.join("+")).ok()
}

/// Applies mapped `(target, canonical_shortcut)` bindings onto a clone of `current.hotkeys`,
/// clearing colliding Verve-only bindings and validating the result.
pub(super) fn apply_hotkey_bindings(
    enabled: Option<bool>,
    bindings: Vec<(HotkeyTarget, String)>,
    current: &SyncableConfig,
) -> Option<HotkeysConfig> {
    let mut hotkeys = current.hotkeys.clone();
    if let Some(flag) = enabled {
        hotkeys.enabled = flag;
    }
    let mut used: HashSet<String> = HashSet::new();
    let mut assigned_targets: Vec<HotkeyTarget> = Vec::new();
    for (target, key) in bindings {
        used.insert(key.clone());
        assigned_targets.push(target);
        let slot = match target {
            HotkeyTarget::Window => &mut hotkeys.toggle_window,
            HotkeyTarget::SystemProxy => &mut hotkeys.toggle_system_proxy,
            HotkeyTarget::Tun => &mut hotkeys.toggle_tun,
            HotkeyTarget::CycleProxyMode => &mut hotkeys.cycle_proxy_mode,
            HotkeyTarget::RestartKernel => &mut hotkeys.restart_kernel,
        };
        *slot = Some(key);
    }
    // Clear untouched existing slots that now collide with an imported binding.
    for (target, slot) in [
        (HotkeyTarget::Window, &mut hotkeys.toggle_window),
        (HotkeyTarget::SystemProxy, &mut hotkeys.toggle_system_proxy),
        (HotkeyTarget::Tun, &mut hotkeys.toggle_tun),
        (HotkeyTarget::CycleProxyMode, &mut hotkeys.cycle_proxy_mode),
        (HotkeyTarget::RestartKernel, &mut hotkeys.restart_kernel),
    ] {
        if !assigned_targets.contains(&target) && slot.as_ref().is_some_and(|k| used.contains(k)) {
            *slot = None;
        }
    }
    let mut validated = hotkeys;
    validated.normalize_and_validate().ok().map(|()| validated)
}

#[cfg(test)]
mod tests {
    use tempfile::NamedTempFile;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn write_test_zip(entries: &[(&str, &[u8])]) -> NamedTempFile {
        let mut tmp = NamedTempFile::new().unwrap();
        {
            let mut zip = zip::ZipWriter::new(tmp.as_file_mut());
            let opts = SimpleFileOptions::default();
            for (name, data) in entries {
                zip.start_file(*name, opts).unwrap();
                zip.write_all(data).unwrap();
            }
            zip.finish().unwrap();
        }
        tmp
    }

    #[test]
    fn safe_path_and_file_name_validation_rejects_traversal() {
        for bad in [
            "",
            ".",
            "..",
            "../x.yaml",
            "a/b.yaml",
            "a\\b.yaml",
            "C:x.yaml",
        ] {
            assert!(!is_safe_file_name(bad), "{bad}");
        }
        assert!(is_safe_file_name("RjERMed14PyX.yaml"));

        for bad in [
            "",
            "/etc/passwd",
            "\\windows\\win.ini",
            "C:\\temp\\a.yaml",
            "../secret.yaml",
            "profiles/../../secret.yaml",
            "profiles/..hidden/a.yaml",
            "profiles/a\0b.yaml",
        ] {
            assert_eq!(normalize_safe_rel_path(bad), None, "{bad}");
        }
        assert_eq!(
            normalize_safe_rel_path("./profiles\\sub/a.yaml"),
            Some("profiles/sub/a.yaml".into())
        );
    }

    #[test]
    fn source_reader_reads_directory_and_zip_identically() {
        // Directory source
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
        std::fs::write(dir.path().join("config.json"), "\u{feff}{\"v\":1}").unwrap();
        std::fs::write(dir.path().join("profiles").join("b.yaml"), "b").unwrap();
        std::fs::write(dir.path().join("profiles").join("a.yaml"), "a").unwrap();
        std::fs::write(dir.path().join("database.sqlite"), b"SQLite format 3\0").unwrap();

        let mut dir_reader = SourceReader::open(ImportClient::FlClash, dir.path()).unwrap();
        assert!(!dir_reader.is_zip());
        assert!(dir_reader.exists("config.json"));
        assert!(!dir_reader.exists("../escape.txt"));
        assert_eq!(
            dir_reader.read_text("config.json").unwrap().as_deref(),
            Some("{\"v\":1}")
        );
        assert_eq!(
            dir_reader.list_files_in_dir("profiles").unwrap(),
            ["a.yaml", "b.yaml"]
        );
        assert!(dir_reader.read_text("../outside.yaml").is_err());
        let db = dir_reader
            .extract_to_temp_file("database.sqlite")
            .unwrap()
            .unwrap();
        assert_eq!(db.path(), dir.path().join("database.sqlite"));

        // Zip source (including Zip-Slip entry ignored)
        let zip_file = write_test_zip(&[
            ("config.json", "\u{feff}{\"v\":1}".as_bytes()),
            ("profiles/b.yaml", b"b"),
            ("profiles/a.yaml", b"a"),
            ("../evil.yaml", b"bad"),
            ("database.sqlite", b"SQLite format 3\0"),
        ]);
        let mut zip_reader = SourceReader::open(ImportClient::FlClash, zip_file.path()).unwrap();
        assert!(zip_reader.is_zip());
        assert!(zip_reader.exists("config.json"));
        assert!(!zip_reader.exists("../evil.yaml"));
        assert_eq!(
            zip_reader.read_text("config.json").unwrap().as_deref(),
            Some("{\"v\":1}")
        );
        assert_eq!(
            zip_reader.list_files_in_dir("profiles").unwrap(),
            ["a.yaml", "b.yaml"]
        );
        let extracted = zip_reader
            .extract_to_temp_file("database.sqlite")
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read(extracted.path()).unwrap(),
            b"SQLite format 3\0"
        );
    }

    #[test]
    fn hex_and_css_colors_parse_correctly() {
        assert_eq!(parse_hex_rgb("#1867C0"), Some(0x1867C0));
        assert_eq!(parse_hex_rgb("#abc"), Some(0xAABBCC));
        assert_eq!(parse_hex_rgb("#1867C0FF"), Some(0x1867C0));
        assert_eq!(parse_hex_rgb("1867C0"), None);
        assert_eq!(parse_hex_rgb("#12"), None);
        assert_eq!(parse_css_color_argb("#1867C0"), Some(0xFF18_67C0));
        assert_eq!(parse_css_color_argb("rgb(24, 103, 192)"), Some(0xFF18_67C0));
        assert_eq!(parse_css_color_argb("rgb(300, 0, 0)"), None);
    }

    #[test]
    fn default_script_templates_and_empty_merges_are_not_meaningful() {
        let template = "// Define main function (script entry)\n\nfunction main(config, profileName) {\n  return config;\n}\n";
        assert_eq!(meaningful_script(template), None);
        assert_eq!(meaningful_script("  \n"), None);
        assert!(meaningful_script("function main(c) { c.mode = 'rule'; return c; }").is_some());
        assert_eq!(meaningful_merge("# only comments\n"), None);
        assert!(meaningful_merge("profile:\n  store-selected: true\n").is_some());
    }

    #[test]
    fn sequences_are_prepended_and_appended_around_existing_merge_keys() {
        let mut notes = Vec::new();
        let merge = build_profile_merge(
            "Sub",
            Some("prepend-rules:\n  - DOMAIN,a.com,DIRECT\nmode: rule\n"),
            &[(
                "prepend:\n  - DOMAIN,b.com,PROXY\nappend:\n  - MATCH,DIRECT\ndelete:\n  - x\n"
                    .to_owned(),
                "prepend-rules",
                "append-rules",
            )],
            &mut notes,
        )
        .expect("merge produced");
        let map = parse_mapping(&merge).unwrap();
        let prepend = string_list(map.get("prepend-rules").unwrap()).unwrap();
        assert_eq!(prepend, ["DOMAIN,b.com,PROXY", "DOMAIN,a.com,DIRECT"]);
        assert_eq!(
            string_list(map.get("append-rules").unwrap()).unwrap(),
            ["MATCH,DIRECT"]
        );
        assert_eq!(get_str(&map, "mode"), Some("rule"));
        assert!(notes.contains(&ClientImportNote::SequencesConverted { name: "Sub".into() }));
        assert_eq!(
            string_list(map.get("delete-rules").unwrap()).unwrap(),
            ["x"]
        );
    }

    #[test]
    fn normalizers_and_extractors_cover_common_edge_cases() {
        let mut notes = Vec::new();
        assert_eq!(
            normalize_locale_tag("zh_CN", &mut notes).as_deref(),
            Some("zh-CN")
        );
        assert_eq!(
            normalize_locale_tag("en-US", &mut notes).as_deref(),
            Some("en-US")
        );
        assert_eq!(normalize_locale_tag("ja-JP", &mut notes), None);
        assert!(notes.contains(&ClientImportNote::UnknownLanguage("ja-JP".into())));

        assert_eq!(normalize_log_level("silent"), Some("error"));
        assert_eq!(normalize_log_level("warn"), Some("warning"));
        assert_eq!(normalize_theme_mode("auto").as_deref(), Some("system"));
        assert_eq!(
            parse_bypass_list("localhost; 127.*\n10.*, "),
            ["localhost", "127.*", "10.*"]
        );
        assert_eq!(
            extract_hotkey_shortcut("CommandOrControl+Shift+V").as_deref(),
            Some("Ctrl+Shift+V")
        );

        // Built-in source defaults (including HTTPS variants, trailing slashes, and 5000/10000 ms)
        // resolve to `None` so Verve's own defaults are preserved.
        for default_url in [
            "http://www.gstatic.com/generate_204",
            "https://www.gstatic.com/generate_204",
            "https://cp.cloudflare.com/generate_204",
            "http://cp.cloudflare.com/generate_204/",
            "HTTPS://CONNECTIVITYCHECK.GSTATIC.COM/generate_204",
            "http://www.google.com/generate_204",
            "ftp://invalid.example/204",
        ] {
            assert_eq!(
                normalize_delay_test(Some(default_url), Some(5_000)),
                (None, None),
                "expected built-in/invalid `{default_url}` to preserve Verve defaults"
            );
        }
        assert_eq!(normalize_delay_test(None, Some(10_000)), (None, None));
        assert_eq!(normalize_delay_test(None, Some(0)), (None, None));

        // Explicitly customized URLs and timeouts are imported (and timeouts clamped).
        assert_eq!(
            normalize_delay_test(Some(" https://probe.example.test/204 "), Some(2_500)),
            (Some("https://probe.example.test/204"), Some(2_500))
        );
        assert_eq!(
            normalize_delay_test(Some("https://www.gstatic.com/generate_204"), Some(100)),
            (None, Some(MIN_DELAY_TEST_TIMEOUT_MS))
        );
        assert_eq!(
            normalize_delay_test(Some("http://custom.probe.test/ping"), Some(999_999)),
            (
                Some("http://custom.probe.test/ping"),
                Some(MAX_DELAY_TEST_TIMEOUT_MS)
            )
        );

        let tun_map = parse_mapping("stack: mips\nmtu: 9000\nauto-route: false\n").unwrap();
        let mut tun_notes = Vec::new();
        let tun = extract_tun_config(&tun_map, &TunConfig::default(), &mut tun_notes);
        assert_eq!(tun.stack, "mips");
        assert_eq!(tun.mtu, 9000);
        assert!(!tun.auto_route);
        assert!(tun_notes.is_empty());

        let bad_tun_map = parse_mapping("stack: lwip\n").unwrap();
        let mut bad_tun_notes = Vec::new();
        let bad_tun = extract_tun_config(&bad_tun_map, &TunConfig::default(), &mut bad_tun_notes);
        assert_eq!(bad_tun.stack, TunConfig::default().stack);
        assert!(matches!(
            bad_tun_notes.as_slice(),
            [ClientImportNote::PartialMapping { .. }]
        ));

        let mut port_notes = Vec::new();
        assert_eq!(
            extract_mixed_port_checked(Some(7890), 7897, &|_| false, &mut port_notes),
            7897
        );
        assert!(port_notes.contains(&ClientImportNote::PortKept {
            port: 7890,
            kept: 7897,
        }));
    }

    #[test]
    fn sqlite_and_regex_helpers_work_on_temp_db_and_patterns() {
        let re = compile_regex(r"^https://example\.com/.*$").unwrap();
        assert!(re.is_match("https://example.com/sub"));
        assert!(!re.is_match("https://other.example/sub"));

        let tmp = NamedTempFile::new().unwrap();
        {
            let conn = rusqlite::Connection::open(tmp.path()).unwrap();
            conn.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)", [])
                .unwrap();
            conn.execute("INSERT INTO t (id, name) VALUES (1, 'alpha')", [])
                .unwrap();
        }
        let ro = open_readonly_sqlite(tmp.path()).unwrap();
        let name: String = ro
            .query_row("SELECT name FROM t WHERE id = 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(name, "alpha");
    }
}
