//! Conservative conversion of SQLite custom profiles. Unsupported rows keep their scan report.
use super::{SqliteProfileRow, composition::real_label, sqlite_table_columns};
use crate::FlClashComposition;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use verve_config::composition::{NodeSelection, NodeSource};

pub(super) fn candidates(
    conn: &Connection,
    rows: &[SqliteProfileRow],
    rules: &BTreeMap<i64, Vec<String>>,
    disabled: &HashSet<(Option<i64>, i64)>,
) -> Vec<FlClashComposition> {
    let mut labels = HashMap::new();
    let custom = |row: &SqliteProfileRow| row.kind.eq_ignore_ascii_case("custom");
    for row in rows.iter().filter(|row| !custom(row)) {
        labels
            .entry(real_label(row))
            .and_modify(|entry| *entry = None)
            .or_insert(Some(row.id));
    }
    let columns = sqlite_table_columns(conn, "profiles");
    let optional = |key: &str| {
        if columns.contains(key) {
            key.to_owned()
        } else {
            "NULL".into()
        }
    };
    let query = format!(
        "SELECT {}, {}, {} FROM profiles WHERE id=?1",
        optional("match_target"),
        optional("overrides"),
        optional("exit_targets")
    );
    rows.iter()
        .filter(|row| {
            custom(row)
                && row.script_id.is_none()
                && row.age_secret_key.as_deref().is_none_or(str::is_empty)
        })
        .filter_map(|row| {
            let (fallback, overrides, exit): (Option<String>, Option<String>, Option<String>) =
                conn.query_row(&query, [row.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .ok()?;
            if !empty_options(overrides.as_deref()) || !empty_options(exit.as_deref()) {
                return None;
            }
            let mut active = rules.get(&row.id).cloned().unwrap_or_default();
            // A malformed rule dropped by the ordinary profile reader must prevent conversion.
            let mut stmt = conn
                .prepare_cached("SELECT id FROM rules WHERE profile_id=?1")
                .ok()?;
            let ids = stmt
                .query_map([row.id], |r| r.get::<_, i64>(0))
                .ok()?
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            if ids
                .iter()
                .filter(|id| !disabled.contains(&(Some(row.id), **id)))
                .count()
                != active.len()
            {
                return None;
            }
            if let Some(target) = fallback.filter(|t| !t.is_empty())
                && active
                    .last()
                    .is_none_or(|r| r != &format!("MATCH,{target}"))
            {
                active.push(format!("MATCH,{target}"));
            }
            convert(conn, row, &labels, active)
        })
        .collect()
}

fn empty_options(s: Option<&str>) -> bool {
    s.is_none_or(|s| matches!(s.trim(), "" | "{}" | "[]" | "null"))
}

fn convert(
    conn: &Connection,
    row: &SqliteProfileRow,
    labels: &HashMap<String, Option<i64>>,
    rules: Vec<String>,
) -> Option<FlClashComposition> {
    let mut stmt = conn
        .prepare_cached(
            r#"SELECT name,type,proxies,"use",definition,"order"
           FROM proxy_groups WHERE profile_id=?1
           ORDER BY "order" NULLS LAST,id LIMIT 65"#,
        )
        .ok()?;
    let mut cursor = stmt.query([row.id]).ok()?;
    let mut groups = Vec::new();
    let mut names = HashSet::new();
    let mut positions = HashSet::new();
    let mut references = BTreeMap::new();
    let mut bindings: Vec<NodeSource> = Vec::new();
    let mut count = 0;
    let mut constraints = Vec::new();
    while let Some(g) = cursor.next().ok()? {
        let name: String = g.get(0).ok()?;
        let kind: String = g.get(1).ok()?;
        let options: Option<String> = g.get(4).ok()?;
        let order: Option<String> = g.get(5).ok()?;
        if kind != "select"
            || name.trim() != name
            || name.is_empty()
            || matches!(name.as_str(), "DIRECT" | "REJECT")
            || name.contains(',')
            || !names.insert(name.clone())
            || !positions.insert(order)
            || !empty_options(options.as_deref())
            || groups.len() == 64
        {
            return None;
        }
        let proxies = g.get::<_, Option<String>>(2).ok()?;
        if proxies.as_ref().is_some_and(|raw| raw.len() > 1024 * 1024) {
            return None;
        }
        let proxies: Vec<String> = serde_json::from_str(proxies.as_deref().unwrap_or("[]")).ok()?;
        if proxies.len() > 66 {
            return None;
        }
        references.insert(
            name.clone(),
            proxies
                .iter()
                .filter(|p| !matches!(p.as_str(), "DIRECT" | "REJECT"))
                .cloned()
                .collect::<Vec<_>>(),
        );
        let raw = g
            .get::<_, Option<String>>(3)
            .ok()?
            .unwrap_or_else(|| "[]".into());
        if raw.len() > 1024 * 1024 {
            return None;
        }
        let uses: Vec<String> = serde_json::from_str(&raw).ok()?;
        count += uses.len();
        if (uses.is_empty() && proxies.is_empty()) || count > 64 {
            return None;
        }
        let mut last = None;
        for label in uses {
            let id = labels.get(&label).copied().flatten()?.to_string();
            let pos = bindings
                .iter()
                .position(|s| s.profile_id == id)
                .unwrap_or_else(|| {
                    bindings.push(NodeSource {
                        profile_id: id,
                        nodes: vec![],
                        providers: vec![],
                        all_nodes: Some(NodeSelection {
                            name: label,
                            alias: None,
                            groups: vec![],
                        }),
                    });
                    bindings.len() - 1
                });
            if let Some(prev) = last.replace(pos) {
                constraints.push((prev, pos));
            }
            bindings[pos].all_nodes.as_mut()?.groups.push(name.clone());
        }
        groups.push(json!({"name":name,"type":"select","proxies":proxies}));
    }
    if bindings.is_empty() || rules.is_empty() {
        return None;
    }
    // Find one provider order that respects each group's local ordering.
    // The first occurrence breaks ties between otherwise independent sources.
    let mut emitted = HashSet::new();
    let mut ordered = Vec::with_capacity(bindings.len());
    let mut pending = bindings.into_iter().map(Some).collect::<Vec<_>>();
    while ordered.len() < pending.len() {
        let pos = (0..pending.len()).find(|i| {
            pending[*i].is_some()
                && !constraints
                    .iter()
                    .any(|(before, after)| after == i && !emitted.contains(before))
        })?;
        emitted.insert(pos);
        ordered.push(pending[pos].take()?);
    }
    // Resolve leaves first. A remaining component has a cycle or an unknown member.
    let mut resolved = HashSet::new();
    while !references.is_empty() {
        let leaf = references
            .iter()
            .find(|(_, members)| members.iter().all(|m| resolved.contains(m)))?
            .0
            .clone();
        references.remove(&leaf);
        resolved.insert(leaf);
    }
    for (idx, rule) in rules.iter().enumerate() {
        let parts = rule.split(',').collect::<Vec<_>>();
        let last = idx + 1 == rules.len();
        let target = match parts.as_slice() {
            ["MATCH", target] if last => target,
            [
                "DOMAIN" | "DOMAIN-SUFFIX" | "DOMAIN-KEYWORD" | "PROCESS-NAME" | "PROCESS-PATH",
                payload,
                target,
            ] if !last && !payload.trim().is_empty() => target,
            ["IP-CIDR" | "IP-CIDR6" | "SRC-IP-CIDR", cidr, target]
            | [
                "IP-CIDR" | "IP-CIDR6" | "SRC-IP-CIDR",
                cidr,
                target,
                "no-resolve",
            ] if !last && valid_network(cidr, parts[0]) => target,
            ["DST-PORT" | "SRC-PORT", port, target]
                if !last && port.parse::<u16>().is_ok_and(|p| p > 0) =>
            {
                target
            }
            ["NETWORK", "TCP" | "UDP" | "tcp" | "udp", target] if !last => target,
            _ => return None,
        };
        if !matches!(*target, "DIRECT" | "REJECT") && !names.contains(*target) {
            return None;
        }
    }
    let base: Value = json!({"proxy-groups":groups,"rules":rules});
    Some(FlClashComposition {
        id: row.id,
        name: real_label(row),
        group_count: names.len(),
        rule_count: rules.len(),
        selected: false,
        yaml: serde_yaml_ng::to_string(&base).ok()?,
        bindings: ordered,
    })
}

fn valid_network(value: &str, kind: &str) -> bool {
    let Some((address, prefix)) = value.split_once('/') else {
        return false;
    };
    let (Ok(ip), Ok(bits)) = (address.parse::<std::net::IpAddr>(), prefix.parse::<u8>()) else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(_) => kind != "IP-CIDR6" && bits <= 32,
        std::net::IpAddr::V6(_) => bits <= 128,
    }
}
