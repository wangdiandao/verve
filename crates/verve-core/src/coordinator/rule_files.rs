//! Load bounded provider snapshots from the local Mihomo runtime without fetching resources.
use md5::{Digest, Md5};
use serde_yaml_ng::{Mapping, Value};
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};
use verve_config::rule_preview::CompiledRules;

const FILE_LIMIT: u64 = 256 * 1024;

#[derive(Clone)]
pub(super) struct RuleFile {
    name: String,
    behavior: String,
    path: PathBuf,
    format: String,
}

pub(super) fn sources(root: &Mapping) -> Vec<RuleFile> {
    root.get("rule-providers")
        .and_then(Value::as_mapping)
        .into_iter()
        .flatten()
        .filter_map(|(key, v)| {
            let name = key.as_str()?;
            let behavior = v.get("behavior")?.as_str()?;
            if !matches!(behavior, "domain" | "ipcidr" | "classical")
                || v.get("path-in-bundle").is_some()
            {
                return None;
            }
            let format = match v.get("format") {
                None => "yaml",
                Some(raw) => raw.as_str()?,
            };
            if !matches!(format, "yaml" | "text" | "mrs") {
                return None;
            }
            Some(RuleFile {
                name: name.to_owned(),
                behavior: behavior.to_owned(),
                path: provider_path(v)?,
                format: format.to_owned(),
            })
        })
        .take(64)
        .collect()
}

pub(super) fn update(runtime: &Path, files: &[RuleFile], compiled: &mut CompiledRules) {
    let mut remaining = 2 * 1024 * 1024;
    let mut entries = 2 * verve_config::rule_preview::MAX_INDEX_ENTRIES;
    for file in files {
        let items = read(
            runtime,
            &file.path,
            &file.format,
            &file.behavior,
            &mut remaining,
        )
        .unwrap_or_default();
        if items.len() > entries {
            compiled.add_cached_provider(&file.name, &file.behavior, &[]);
        } else {
            entries -= items.len();
            compiled.add_cached_provider(&file.name, &file.behavior, &items);
        }
    }
}

fn provider_path(provider: &Value) -> Option<PathBuf> {
    let kind = provider.get("type")?.as_str()?;
    if !matches!(kind, "file" | "http") {
        return None;
    }
    if let Some(value) = provider.get("path") {
        let path = value.as_str()?;
        if !path.is_empty() {
            return Some(path.into());
        }
    }
    if kind != "http" {
        return None;
    }
    // Mihomo uses the lowercase MD5 of the exact URL as its cache filename.
    let url = provider.get("url")?.as_str()?;
    let key = Md5::digest(url.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    Some(Path::new("rules").join(key))
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn read(
    runtime: &Path,
    path: &Path,
    format: &str,
    behavior: &str,
    remaining: &mut u64,
) -> Option<Vec<Value>> {
    if *remaining == 0 || linked(&fs::symlink_metadata(runtime).ok()?) {
        return None;
    }
    let mut full = runtime.to_path_buf();
    for part in path.components() {
        match part {
            Component::CurDir => continue,
            Component::Normal(name) if !name.to_str()?.contains(':') => full.push(name),
            _ => return None,
        }
        if linked(&fs::symlink_metadata(&full).ok()?) {
            return None;
        }
    }
    let meta = fs::metadata(&full).ok()?;
    let limit = FILE_LIMIT.min(*remaining);
    if !meta.is_file()
        || meta.len() > limit
        || !full
            .canonicalize()
            .ok()?
            .starts_with(runtime.canonicalize().ok()?)
    {
        return None;
    }
    let mut bytes = Vec::new();
    let result = fs::File::open(full)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes);
    *remaining = remaining.saturating_sub(bytes.len() as u64);
    if result.ok()? as u64 > limit {
        return None;
    }
    if format == "mrs" {
        return super::mrs::decode(&bytes, behavior);
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    if format == "text" {
        Some(
            text.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('#') && !s.starts_with("//"))
                .take(verve_config::rule_preview::MAX_INDEX_ENTRIES + 1)
                .map(|s| Value::String(s.into()))
                .collect(),
        )
    } else {
        #[derive(serde::Deserialize)]
        struct Payload {
            payload: Vec<Value>,
        }
        Some(serde_yaml_ng::from_str::<Payload>(text).ok()?.payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use verve_config::{SyncableConfig, rule_preview::Relation};

    fn hits(runtime: &Path, provider: &str) -> Vec<Relation> {
        let yaml =
            format!("rules:\n  - RULE-SET,sites,REJECT\nrule-providers:\n  sites: {{{provider}}}");
        let root = serde_yaml_ng::from_str(&yaml).unwrap();
        let mut compiled = CompiledRules::from_mapping("p", &root).unwrap();
        update(runtime, &sources(&root), &mut compiled);
        SyncableConfig::default()
            .preview_with_compiled_rules(
                Some("p"),
                "DOMAIN-SUFFIX,example.org,DIRECT",
                Some(&compiled),
            )
            .unwrap()
            .findings
            .into_iter()
            .map(|h| h.relation)
            .collect()
    }

    #[test]
    fn reads_explicit_and_default_http_cache_without_fallback_payload() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path();
        let provider =
            "type: http, behavior: domain, url: https://example.org/rules, payload: [example.org]";
        assert!(hits(runtime, provider).is_empty());
        fs::create_dir(runtime.join("rules")).unwrap();
        fs::write(
            runtime.join("rules/55107ee315ea8a9818ad4b3830be5493"),
            "payload:\n  - '+.example.org'\n",
        )
        .unwrap();
        assert_eq!(hits(runtime, provider), [Relation::Conflict]);
        fs::write(
            runtime.join("cached"),
            "payload:\n  - test.example.org\n  - unrelated.net\n",
        )
        .unwrap();
        assert_eq!(
            hits(runtime, &format!("{provider}, path: ./cached")),
            [Relation::Partial]
        );
        assert!(hits(runtime, &format!("{provider}, path: ./cached, format: mrs")).is_empty());
    }

    #[test]
    fn checks_the_entire_text_file_or_keeps_the_reference() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path();
        let provider = "type: file, behavior: domain, format: text, path: sites";
        let path = runtime.join("sites");
        let mut text = String::from("# domains\r\n// comment\n");
        for n in 0..200 {
            text.push_str(&format!("{n}.example.org\n"));
        }
        fs::write(&path, &text).unwrap();
        assert_eq!(hits(runtime, provider), [Relation::Shadows]);
        fs::write(&path, format!("{text}unrelated.net")).unwrap();
        assert_eq!(hits(runtime, provider), [Relation::Partial]);
        fs::write(&path, format!("{text}*.unsupported")).unwrap();
        assert!(hits(runtime, provider).is_empty());
        let many = (0..10_000)
            .map(|n| format!("{n}.example.org\n"))
            .collect::<String>();
        fs::write(&path, format!("{many}unrelated.net")).unwrap();
        assert_eq!(hits(runtime, provider), [Relation::Partial]);
        fs::write(
            &path,
            "a\n".repeat(verve_config::rule_preview::MAX_INDEX_ENTRIES + 1),
        )
        .unwrap();
        assert!(hits(runtime, provider).is_empty());
    }

    #[test]
    fn rejects_parent_paths_absolute_paths_links_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("runtime");
        fs::create_dir(&runtime).unwrap();
        let outside = dir.path().join("outside");
        fs::write(&outside, "example.org").unwrap();
        let mut left = FILE_LIMIT;
        assert!(
            read(
                &runtime,
                Path::new("../outside"),
                "text",
                "domain",
                &mut left
            )
            .is_none()
        );
        assert!(read(&runtime, &outside, "text", "domain", &mut left).is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, runtime.join("link")).unwrap();
            assert!(read(&runtime, Path::new("link"), "text", "domain", &mut left).is_none());
        }
        let file = runtime.join("sites");
        fs::write(&file, vec![b'x'; FILE_LIMIT as usize + 1]).unwrap();
        assert!(read(&runtime, Path::new("sites"), "text", "domain", &mut left).is_none());
        fs::write(file, "example.org").unwrap();
        assert!(read(&runtime, Path::new("sites"), "text", "domain", &mut 2).is_none());
    }
}
