//! Resolve the SQLite group references used by FlClash custom profiles.
//! FlClash 3bd22c4, lib/providers/database.dart (profileProviders) and
//! lib/providers/actions/setup_profile.dart (_resolveInjectedProviders).

use std::collections::HashMap;

use super::{ClientImportNote, ClientProfilePlan, SqliteProfileRow, sqlite_table_columns};
use crate::{FlClashReference as Detail, FlClashSource as Source};

const MAX_DETAILS: usize = 64;
const MAX_USE_BYTES: i64 = 1024 * 1024;

pub(super) fn real_label(profile: &SqliteProfileRow) -> String {
    if let Some(label) = profile.label.as_ref().filter(|s| !s.trim().is_empty()) {
        return label.clone();
    }
    profile
        .url
        .as_deref()
        .and_then(|url| reqwest::Url::parse(url).ok())
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| profile.id.to_string())
}

pub(in crate::client_import) struct Composition {
    id: i64,
    references: Vec<Reference>,
}

enum Reference {
    Detail(Detail),
    Profile {
        group: i64,
        position: usize,
        source: i64,
    },
}

pub(super) fn read(conn: &rusqlite::Connection, rows: &[SqliteProfileRow]) -> Vec<Composition> {
    let is_custom = |p: &SqliteProfileRow| p.kind.eq_ignore_ascii_case("custom");
    let mut reports: HashMap<_, _> = rows
        .iter()
        .filter(|p| is_custom(p))
        .map(|p| (p.id, Vec::new()))
        .collect();
    if reports.is_empty() {
        return Vec::new();
    }
    let mut labels = HashMap::new();
    for row in rows.iter().filter(|p| !is_custom(p)) {
        labels
            .entry(real_label(row))
            .and_modify(|id| *id = None)
            .or_insert(Some(row.id));
    }
    let unreadable = read_groups(conn, &labels, &mut reports).is_err();
    let mut result = Vec::new();
    for row in rows {
        let Some(mut references) = reports.remove(&row.id) else {
            continue;
        };
        if unreadable {
            references.insert(0, Reference::Detail(Detail::UnreadableMetadata));
        }
        if references.is_empty() {
            references.push(Reference::Detail(Detail::Empty));
        }
        if references.len() > MAX_DETAILS {
            references.truncate(MAX_DETAILS);
            references.push(Reference::Detail(Detail::Truncated));
        }
        result.push(Composition {
            id: row.id,
            references,
        });
    }
    result
}

pub(in crate::client_import) fn describe_compositions(
    compositions: Vec<Composition>,
    plans: &[ClientProfilePlan],
    notes: &mut Vec<ClientImportNote>,
) {
    let importable: HashMap<_, _> = plans
        .iter()
        .map(|p| (p.source_id.as_str(), p.yaml.is_some()))
        .collect();
    for composition in compositions {
        let details = composition
            .references
            .into_iter()
            .map(|reference| match reference {
                Reference::Detail(detail) => detail,
                Reference::Profile {
                    group,
                    position,
                    source,
                } => {
                    let source = match importable.get(source.to_string().as_str()) {
                        Some(true) => Source::Standalone(source),
                        Some(false) => Source::NeedsRefresh(source),
                        None => Source::Excluded(source),
                    };
                    Detail::Entry {
                        group,
                        position,
                        source,
                    }
                }
            })
            .collect();
        notes.push(ClientImportNote::FlClashCompositionSkipped {
            profile: Some(composition.id),
            references: details,
        });
    }
}

fn read_groups(
    conn: &rusqlite::Connection,
    labels: &HashMap<String, Option<i64>>,
    reports: &mut HashMap<i64, Vec<Reference>>,
) -> rusqlite::Result<()> {
    let cols = sqlite_table_columns(conn, "proxy_groups");
    let order = if cols.contains("order") {
        r#""order" NULLS LAST, id"#
    } else {
        "id"
    };
    let sql = format!(
        r#"SELECT profile_id, id, CASE WHEN length(CAST(g."use" AS BLOB)) <= ?1 THEN g."use" END
        FROM proxy_groups AS g WHERE g."use" IS NOT NULL ORDER BY profile_id, {order}"#
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut groups = stmt.query([MAX_USE_BYTES])?;
    while let Some(group) = groups.next()? {
        let Some(details) = reports.get_mut(&group.get::<_, i64>(0)?) else {
            continue;
        };
        if details.len() > MAX_DETAILS {
            continue;
        }
        let id: i64 = group.get(1)?;
        let names = group
            .get_ref(2)?
            .as_str()
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok());
        let Some(names) = names else {
            details.push(Reference::Detail(Detail::UnreadableGroup(id)));
            continue;
        };
        for (position, name) in names.iter().enumerate() {
            if details.len() > MAX_DETAILS {
                break;
            }
            let position = position + 1;
            details.push(match labels.get(name) {
                Some(Some(source)) => Reference::Profile {
                    group: id,
                    position,
                    source: *source,
                },
                other => Reference::Detail(Detail::Entry {
                    group: id,
                    position,
                    source: if other.is_some() {
                        Source::Ambiguous
                    } else {
                        Source::Missing
                    },
                }),
            });
        }
    }
    Ok(())
}
