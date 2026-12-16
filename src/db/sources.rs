use super::{now_ms, Database, DbError, DbResult};
use crate::models::{
    BatchSourceResponse, ExploreSourceItem, ImportResponse, RssSourceSummary, SourceGroupSummary,
    SourceLoginStateRecord, SourcePickerResponse, SourceRecord, SourceSubscription, SourceSummary,
    SubscriptionWriteRequest, SOURCE_GROUP_UNGROUPED,
};
use rusqlite::{params, params_from_iter, OptionalExtension};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct ParsedSource {
    pub id: String,
    pub name: String,
    pub url: String,
    pub group: Option<String>,
    pub enabled: bool,
    pub is_js: bool,
    pub has_login: bool,
    pub payload: String,
}

#[derive(Debug, Clone)]
pub struct ParsedRssSource {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub group: Option<String>,
    pub enabled: bool,
    pub single_url: bool,
    pub sort_url: Option<String>,
    pub custom_order: i32,
    pub payload: String,
}

pub fn sync_group_into_payload(raw: &str, group: Option<&str>) -> String {
    let Ok(mut val) = serde_json::from_str::<Value>(raw) else {
        return raw.to_string();
    };
    if let Some(obj) = val.as_object_mut() {
        match group.map(str::trim).filter(|s| !s.is_empty()) {
            Some(g) => {
                obj.insert("bookSourceGroup".to_string(), Value::String(g.to_string()));
            }
            None => {
                obj.remove("bookSourceGroup");
            }
        }
        return serde_json::to_string(&val).unwrap_or_else(|_| raw.to_string());
    }
    raw.to_string()
}

pub fn normalize_source_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((base, rest)) = trimmed.split_once("##") {
        let tag = rest.trim();
        if tag.starts_with("漫画版") || tag.starts_with("听书版") {
            return format!("{}##{}", base.trim(), tag);
        }
        return base.trim().to_string();
    }
    if let Some((base, _)) = trimmed.split_once('#') {
        return base.trim().to_string();
    }
    trimmed.to_string()
}

pub fn parse_source_lenient(raw: &str) -> Result<ParsedSource, String> {
    let cleaned = raw.trim().trim_start_matches('\u{feff}');
    if cleaned.is_empty() {
        return Err("书源内容为空".into());
    }
    if cleaned.len() > 1024 * 1024 {
        return Err("书源超出 1 MiB 大小限制".into());
    }
    let val: Value = serde_json::from_str(cleaned).map_err(|e| format!("书源 JSON 无效: {e}"))?;
    let obj = val.as_object().ok_or_else(|| "书源必须是 JSON 对象".to_string())?;

    let raw_url = obj
        .get("bookSourceUrl")
        .or_else(|| obj.get("sourceUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少 bookSourceUrl".to_string())?;
    let norm_url = normalize_source_url(raw_url);
    let name = obj
        .get("bookSourceName")
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&norm_url)
        .to_string();
    let group = obj
        .get("bookSourceGroup")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let enabled = obj
        .get("enabled")
        .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
        .unwrap_or(true);
    let is_js = obj
        .get("mainJs")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
        || obj
            .get("jsLib")
            .and_then(Value::as_str)
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
    let has_login = ["loginUi", "loginUrl", "loginCheckJs"].iter().any(|k| {
        obj.get(*k)
            .map(|v| match v {
                Value::String(s) => !s.trim().is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(m) => !m.is_empty(),
                _ => false,
            })
            .unwrap_or(false)
    });

    Ok(ParsedSource {
        id: norm_url.clone(),
        name,
        url: norm_url,
        group,
        enabled,
        is_js,
        has_login,
        payload: cleaned.to_string(),
    })
}

pub fn parse_rss_source_lenient(raw: &str) -> Result<ParsedRssSource, String> {
    let cleaned = raw.trim().trim_start_matches('\u{feff}');
    let val: Value = serde_json::from_str(cleaned).map_err(|e| format!("订阅源 JSON 无效: {e}"))?;
    let obj = val.as_object().ok_or_else(|| "订阅源必须是 JSON 对象".to_string())?;
    let id = obj
        .get("sourceUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少 sourceUrl".to_string())?
        .to_string();
    let name = obj
        .get("sourceName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_string();
    let icon = obj
        .get("sourceIcon")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let group = obj
        .get("sourceGroup")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let enabled = obj
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let single_url = obj
        .get("singleUrl")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sort_url = obj
        .get("sortUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let custom_order = obj
        .get("customOrder")
        .and_then(Value::as_i64)
        .unwrap_or(0) as i32;
    Ok(ParsedRssSource {
        id,
        name,
        icon,
        group,
        enabled,
        single_url,
        sort_url,
        custom_order,
        payload: cleaned.to_string(),
    })
}

fn rss_open_url(id: &str, sort_url: Option<&str>) -> Option<String> {
    if id.starts_with("http://") || id.starts_with("https://") {
        return Some(id.to_string());
    }
    if let Some(su) = sort_url {
        for line in su.lines() {
            let candidate = line
                .split("::")
                .nth(1)
                .unwrap_or(line)
                .trim();
            if candidate.starts_with("http://") || candidate.starts_with("https://") {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

impl Database {
    pub fn list_sources(&self, query: Option<&str>) -> DbResult<Vec<SourceSummary>> {
        let q = query.map(str::trim).filter(|s| !s.is_empty());
        self.read(|db| {
            let mut out = Vec::new();
            if let Some(q) = q {
                let pat = format!("%{q}%");
                let mut stmt = db.prepare(
                    "select s.id, s.name, s.source_url, s.source_group, s.enabled, s.is_js, s.updated_at, s.version, s.has_login, l.login_info, l.login_header, l.cookie_jar, l.updated_at, l.login_expired from source s left join source_login_state l on l.source_id = s.id where s.name like ?1 or s.source_url like ?2 order by s.name collate nocase",
                )?;
                let rows = stmt.query_map(params![pat, pat], row_to_source_summary)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = db.prepare(
                    "select s.id, s.name, s.source_url, s.source_group, s.enabled, s.is_js, s.updated_at, s.version, s.has_login, l.login_info, l.login_header, l.cookie_jar, l.updated_at, l.login_expired from source s left join source_login_state l on l.source_id = s.id order by s.name collate nocase",
                )?;
                let rows = stmt.query_map([], row_to_source_summary)?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
    }

    pub fn search_source_picker(
        &self,
        query: Option<&str>,
        groups: &[String],
    ) -> DbResult<SourcePickerResponse> {
        let q = query.map(str::trim).filter(|s| !s.is_empty());
        self.read(|db| {
            let mut conds = vec!["enabled = 1".to_string()];
            let mut binds: Vec<String> = Vec::new();
            if let Some(q) = q {
                let pat = format!("%{q}%");
                let i1 = binds.len() + 1;
                let i2 = binds.len() + 2;
                let i3 = binds.len() + 3;
                conds.push(format!(
                    "(name like ?{i1} collate nocase or source_url like ?{i2} collate nocase or coalesce(source_group,'') like ?{i3} collate nocase)"
                ));
                binds.push(pat.clone());
                binds.push(pat.clone());
                binds.push(pat);
            }
            if !groups.is_empty() {
                let mut g_parts = Vec::new();
                for g in groups {
                    let t = g.trim();
                    if t.is_empty() {
                        continue;
                    }
                    if t.eq_ignore_ascii_case(SOURCE_GROUP_UNGROUPED) {
                        g_parts.push("(source_group is null or trim(source_group) = '')".to_string());
                    } else {
                        let idx = binds.len() + 1;
                        g_parts.push(format!("trim(source_group) = ?{idx} collate nocase"));
                        binds.push(t.to_string());
                    }
                }
                if !g_parts.is_empty() {
                    conds.push(format!("({})", g_parts.join(" or ")));
                }
            }
            let sql = format!(
                "select s.id, s.name, s.source_url, s.source_group, s.enabled, s.is_js, s.updated_at, s.version, s.has_login, l.login_info, l.login_header, l.cookie_jar, l.updated_at, l.login_expired
                 from source s left join source_login_state l on l.source_id = s.id where {} order by s.name collate nocase",
                conds.join(" and ")
            );
            let mut stmt = db.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(binds.iter()), row_to_source_summary)?;
            let mut items = Vec::new();
            for r in rows {
                items.push(r?);
            }
            let total = items.len() as i32;
            Ok(SourcePickerResponse { items, total })
        })
    }

    pub fn list_explore_sources(&self) -> DbResult<Vec<ExploreSourceItem>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select id, name, source_group, enabled from source
                 where json_extract(payload, '$.exploreUrl') is not null
                   and trim(cast(json_extract(payload, '$.exploreUrl') as text)) <> ''
                 order by enabled desc, name collate nocase",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ExploreSourceItem {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    group: r.get(2)?,
                    enabled: r.get::<_, i64>(3)? != 0,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn get_source(&self, id: &str) -> DbResult<Option<SourceRecord>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select id, payload, version, updated_at, source_group from source where id = ?1",
                    params![id],
                    |r| {
                        let id: String = r.get(0)?;
                        let payload: String = r.get(1)?;
                        let version: i64 = r.get(2)?;
                        let updated_at: i64 = r.get(3)?;
                        let group: Option<String> = r.get(4)?;
                        Ok(SourceRecord {
                            id,
                            json: sync_group_into_payload(&payload, group.as_deref()),
                            version,
                            updated_at,
                        })
                    },
                )
                .optional()?)
        })
    }

    pub fn get_source_name(&self, id: &str) -> DbResult<Option<String>> {
        self.read(|db| {
            Ok(db
                .query_row("select name from source where id = ?1", params![id], |r| r.get(0))
                .optional()?)
        })
    }

    pub fn list_search_source_records_for_scope(
        &self,
        source_ids: Option<&[String]>,
        groups: &[String],
        legacy_group: Option<&str>,
    ) -> DbResult<Vec<SourceRecord>> {
        let mut all_groups: Vec<String> = groups
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(lg) = legacy_group.map(str::trim).filter(|s| !s.is_empty()) {
            all_groups.push(lg.to_string());
        }
        let ids: Vec<String> = source_ids
            .unwrap_or(&[])
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        self.read(|db| {
            if ids.is_empty() && all_groups.is_empty() {
                let mut stmt = db.prepare(
                    "select id, payload, version, updated_at, source_group from source
                     where enabled = 1 order by name collate nocase",
                )?;
                let rows = stmt.query_map([], row_to_source_record)?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                return Ok(out);
            }

            let mut seen = HashSet::new();
            let mut out = Vec::new();

            if !all_groups.is_empty() {
                let mut g_parts = Vec::new();
                let mut binds = Vec::new();
                for g in &all_groups {
                    if g.eq_ignore_ascii_case(SOURCE_GROUP_UNGROUPED) {
                        g_parts.push("(source_group is null or trim(source_group) = '')".to_string());
                    } else {
                        let idx = binds.len() + 1;
                        g_parts.push(format!("trim(source_group) = ?{idx} collate nocase"));
                        binds.push(g.clone());
                    }
                }
                let sql = format!(
                    "select id, payload, version, updated_at, source_group from source
                     where enabled = 1 and ({}) order by name collate nocase",
                    g_parts.join(" or ")
                );
                let mut stmt = db.prepare(&sql)?;
                let rows = stmt.query_map(params_from_iter(binds.iter()), row_to_source_record)?;
                for r in rows {
                    let rec = r?;
                    if seen.insert(rec.id.clone()) {
                        out.push(rec);
                    }
                }
            }

            for chunk in ids.chunks(500) {
                let placeholders: Vec<String> = (1..=chunk.len()).map(|i| format!("?{i}")).collect();
                let sql = format!(
                    "select id, payload, version, updated_at, source_group from source
                     where enabled = 1 and id in ({}) order by name collate nocase",
                    placeholders.join(",")
                );
                let mut stmt = db.prepare(&sql)?;
                let rows = stmt.query_map(params_from_iter(chunk.iter()), row_to_source_record)?;
                for r in rows {
                    let rec = r?;
                    if seen.insert(rec.id.clone()) {
                        out.push(rec);
                    }
                }
            }

            Ok(out)
        })
    }

    pub fn save_source(
        &self,
        parsed: &ParsedSource,
        expected_version: Option<i64>,
    ) -> DbResult<SourceRecord> {
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            let current: Option<i64> = tx
                .query_row(
                    "select version from source where id = ?1",
                    params![parsed.id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(exp) = expected_version {
                if current != Some(exp) {
                    return Err(DbError::VersionConflict);
                }
            }
            let next_version = current.unwrap_or(0) + 1;
            tx.execute(
                "insert into source(id, name, source_url, source_group, enabled, is_js, payload, version, updated_at, has_login)
                 values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 on conflict(id) do update set
                   name = excluded.name,
                   source_url = excluded.source_url,
                   source_group = excluded.source_group,
                   enabled = excluded.enabled,
                   is_js = excluded.is_js,
                   payload = excluded.payload,
                   version = excluded.version,
                   updated_at = excluded.updated_at,
                   has_login = excluded.has_login",
                params![
                    parsed.id,
                    parsed.name,
                    parsed.url,
                    parsed.group,
                    if parsed.enabled { 1 } else { 0 },
                    if parsed.is_js { 1 } else { 0 },
                    parsed.payload,
                    next_version,
                    now,
                    if parsed.has_login { 1 } else { 0 }
                ],
            )?;
            tx.commit()?;
            Ok(SourceRecord {
                id: parsed.id.clone(),
                json: sync_group_into_payload(&parsed.payload, parsed.group.as_deref()),
                version: next_version,
                updated_at: now,
            })
        })
    }

    pub fn delete_source(&self, id: &str) -> DbResult<bool> {
        self.write(|db| Ok(db.execute("delete from source where id = ?1", params![id])? > 0))
    }

    pub fn batch_update_sources(
        &self,
        ids: &[String],
        action: &str,
        group: Option<&str>,
    ) -> DbResult<BatchSourceResponse> {
        if ids.is_empty() {
            return Err(DbError::Invalid("请先选择需要操作的书源".into()));
        }
        let clean_group = if action == "set_group" {
            let g = group.map(str::trim).filter(|s| !s.is_empty());
            if let Some(val) = g {
                if val.eq_ignore_ascii_case(SOURCE_GROUP_UNGROUPED) {
                    return Err(DbError::Invalid("非法分组名".into()));
                }
            }
            g.map(String::from)
        } else {
            None
        };

        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            let mut affected = 0usize;
            for chunk in ids.chunks(200) {
                let ph: Vec<String> = (1..=chunk.len()).map(|i| format!("?{i}")).collect();
                let in_clause = ph.join(",");
                match action {
                    "enable" => {
                        let sql = format!(
                            "update source set enabled = 1, updated_at = {} where id in ({in_clause})",
                            now
                        );
                        affected += tx.execute(&sql, params_from_iter(chunk.iter()))?;
                    }
                    "disable" => {
                        let sql = format!(
                            "update source set enabled = 0, updated_at = {} where id in ({in_clause})",
                            now
                        );
                        affected += tx.execute(&sql, params_from_iter(chunk.iter()))?;
                    }
                    "set_group" => {
                        let sql = format!(
                            "update source set source_group = ?1, updated_at = ?2 where id in ({})",
                            (3..=chunk.len() + 2).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",")
                        );
                        let mut p: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 2);
                        p.push(match &clean_group {
                            Some(g) => rusqlite::types::Value::Text(g.clone()),
                            None => rusqlite::types::Value::Null,
                        });
                        p.push(rusqlite::types::Value::Integer(now));
                        for id in chunk {
                            p.push(rusqlite::types::Value::Text(id.clone()));
                        }
                        affected += tx.execute(&sql, params_from_iter(p.iter()))?;
                    }
                    "delete" => {
                        let sql_login = format!("delete from source_login_state where source_id in ({in_clause})");
                        let _ = tx.execute(&sql_login, params_from_iter(chunk.iter()));
                        let sql = format!("delete from source where id in ({in_clause})");
                        affected += tx.execute(&sql, params_from_iter(chunk.iter()))?;
                    }
                    _ => return Err(DbError::Invalid("无效的批量操作".into())),
                }
            }
            tx.commit()?;
            Ok(BatchSourceResponse {
                ok: true,
                affected: affected as i32,
                action: action.to_string(),
                message: None,
            })
        })
    }

    pub fn import_sources(
        &self,
        raw_sources: &[String],
        overwrite: bool,
        apply_groups: bool,
    ) -> DbResult<ImportResponse> {
        let mut errors = Vec::new();
        let mut dedup: Vec<(String, ParsedSource)> = Vec::new();
        let mut pos_map: HashMap<String, usize> = HashMap::new();

        for (i, raw) in raw_sources.iter().enumerate() {
            match parse_source_lenient(raw) {
                Ok(parsed) => {
                    if let Some(&idx) = pos_map.get(&parsed.id) {
                        dedup[idx].1 = parsed;
                    } else {
                        pos_map.insert(parsed.id.clone(), dedup.len());
                        dedup.push((parsed.id.clone(), parsed));
                    }
                }
                Err(e) => errors.push(format!("#{}: {e}", i + 1)),
            }
        }

        let now = now_ms();
        let mut imported = 0i32;
        let mut updated = 0i32;
        let mut skipped = 0i32;
        let mut groups_seen: HashSet<String> = HashSet::new();

        self.write(|db| {
            let tx = db.transaction()?;
            for (_, parsed) in &dedup {
                let existing: Option<i64> = tx
                    .query_row(
                        "select version from source where id = ?1",
                        params![parsed.id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if existing.is_some() && !overwrite {
                    skipped += 1;
                    continue;
                }
                if let Some(g) = parsed.group.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if apply_groups {
                        groups_seen.insert(g.to_lowercase());
                    }
                }
                let next_ver = existing.unwrap_or(0) + 1;
                if apply_groups {
                    tx.execute(
                        "insert into source(id, name, source_url, source_group, enabled, is_js, payload, version, updated_at, has_login)
                         values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                         on conflict(id) do update set
                           name = excluded.name,
                           source_url = excluded.source_url,
                           source_group = excluded.source_group,
                           enabled = excluded.enabled,
                           is_js = excluded.is_js,
                           payload = excluded.payload,
                           version = excluded.version,
                           updated_at = excluded.updated_at,
                           has_login = excluded.has_login",
                        params![
                            parsed.id,
                            parsed.name,
                            parsed.url,
                            parsed.group,
                            if parsed.enabled { 1 } else { 0 },
                            if parsed.is_js { 1 } else { 0 },
                            parsed.payload,
                            next_ver,
                            now,
                            if parsed.has_login { 1 } else { 0 }
                        ],
                    )?;
                } else {
                    tx.execute(
                        "insert into source(id, name, source_url, source_group, enabled, is_js, payload, version, updated_at, has_login)
                         values(?1, ?2, ?3, null, ?4, ?5, ?6, ?7, ?8, ?9)
                         on conflict(id) do update set
                           name = excluded.name,
                           source_url = excluded.source_url,
                           enabled = excluded.enabled,
                           is_js = excluded.is_js,
                           payload = excluded.payload,
                           version = excluded.version,
                           updated_at = excluded.updated_at,
                           has_login = excluded.has_login",
                        params![
                            parsed.id,
                            parsed.name,
                            parsed.url,
                            if parsed.enabled { 1 } else { 0 },
                            if parsed.is_js { 1 } else { 0 },
                            parsed.payload,
                            next_ver,
                            now,
                            if parsed.has_login { 1 } else { 0 }
                        ],
                    )?;
                }
                if existing.is_some() {
                    updated += 1;
                } else {
                    imported += 1;
                }
            }
            tx.commit()?;
            Ok(ImportResponse {
                imported,
                updated,
                skipped,
                errors,
                source_groups: groups_seen.len() as i32,
            })
        })
    }

    pub fn export_sources(&self, ids: Option<&[String]>) -> DbResult<Vec<String>> {
        self.read(|db| {
            let mut out = Vec::new();
            if let Some(ids) = ids.filter(|s| !s.is_empty()) {
                for chunk in ids.chunks(500) {
                    let ph: Vec<String> = (1..=chunk.len()).map(|i| format!("?{i}")).collect();
                    let sql = format!(
                        "select payload, source_group from source where id in ({}) order by name collate nocase",
                        ph.join(",")
                    );
                    let mut stmt = db.prepare(&sql)?;
                    let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| {
                        let payload: String = r.get(0)?;
                        let group: Option<String> = r.get(1)?;
                        Ok(sync_group_into_payload(&payload, group.as_deref()))
                    })?;
                    for r in rows {
                        out.push(r?);
                    }
                }
            } else {
                let mut stmt = db.prepare(
                    "select payload, source_group from source order by name collate nocase",
                )?;
                let rows = stmt.query_map([], |r| {
                    let payload: String = r.get(0)?;
                    let group: Option<String> = r.get(1)?;
                    Ok(sync_group_into_payload(&payload, group.as_deref()))
                })?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
    }

    pub fn list_source_groups(&self) -> DbResult<Vec<SourceGroupSummary>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select min(trim(source_group)) as group_name, count(*),
                        sum(case when enabled = 1 then 1 else 0 end)
                 from source
                 where source_group is not null and trim(source_group) <> ''
                 group by lower(trim(source_group))
                 order by group_name collate nocase",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(SourceGroupSummary {
                    name: r.get(0)?,
                    source_count: r.get(1)?,
                    enabled_count: r.get(2)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn rename_source_group(&self, from: &str, to: &str) -> DbResult<usize> {
        let f = from.trim();
        let t = to.trim();
        if f.is_empty() || t.is_empty() {
            return Err(DbError::Invalid("分组名称不能为空".into()));
        }
        if f.eq_ignore_ascii_case(SOURCE_GROUP_UNGROUPED) || t.eq_ignore_ascii_case(SOURCE_GROUP_UNGROUPED) {
            return Err(DbError::Invalid("不能重命名未分组".into()));
        }
        let now = now_ms();
        self.write(|db| {
            Ok(db.execute(
                "update source set source_group = ?1, updated_at = ?2 where trim(source_group) = ?3 collate nocase",
                params![t, now, f],
            )?)
        })
    }

    pub fn clear_source_group(&self, name: &str) -> DbResult<usize> {
        let n = name.trim();
        if n.is_empty() {
            return Err(DbError::Invalid("分组名称不能为空".into()));
        }
        let now = now_ms();
        self.write(|db| {
            Ok(db.execute(
                "update source set source_group = null, updated_at = ?1 where trim(source_group) = ?2 collate nocase",
                params![now, n],
            )?)
        })
    }

    // ==================== Source Login State & Cookies ====================

    pub fn get_source_login_state(&self, source_id: &str) -> DbResult<SourceLoginStateRecord> {
        self.read(|db| {
            let rec = db
                .query_row(
                    "select source_id, login_info, login_header, source_variable, source_kv, cookie_jar, login_expired, login_checked_at, updated_at
                     from source_login_state where source_id = ?1",
                    params![source_id],
                    |r| {
                        let info_raw: Option<String> = r.get(1)?;
                        let kv_raw: Option<String> = r.get(4)?;
                        let jar_raw: Option<String> = r.get(5)?;
                        Ok(SourceLoginStateRecord {
                            source_id: r.get(0)?,
                            login_info: info_raw
                                .and_then(|s| serde_json::from_str(&s).ok())
                                .unwrap_or_default(),
                            login_header: r.get(2)?,
                            source_variable: r.get(3)?,
                            source_kv: kv_raw
                                .and_then(|s| serde_json::from_str(&s).ok())
                                .unwrap_or_default(),
                            cookie_jar: jar_raw
                                .and_then(|s| serde_json::from_str(&s).ok())
                                .unwrap_or_default(),
                            login_expired: r.get::<_, Option<i64>>(6)?.unwrap_or(0) != 0,
                            login_checked_at: r.get(7)?,
                            updated_at: r.get(8)?,
                        })
                    },
                )
                .optional()?;
            Ok(rec.unwrap_or_else(|| SourceLoginStateRecord {
                source_id: source_id.to_string(),
                ..Default::default()
            }))
        })
    }

    fn save_source_login_state_record(&self, rec: &SourceLoginStateRecord) -> DbResult<()> {
        let now = now_ms();
        let info_json = serde_json::to_string(&rec.login_info).unwrap_or_else(|_| "{}".into());
        let kv_json = serde_json::to_string(&rec.source_kv).unwrap_or_else(|_| "{}".into());
        let jar_json = serde_json::to_string(&rec.cookie_jar).unwrap_or_else(|_| "{}".into());
        self.write(|db| {
            db.execute(
                "insert into source_login_state(source_id, login_info, login_header, source_variable, source_kv, cookie_jar, login_expired, login_checked_at, updated_at)
                 values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 on conflict(source_id) do update set
                   login_info = excluded.login_info,
                   login_header = excluded.login_header,
                   source_variable = excluded.source_variable,
                   source_kv = excluded.source_kv,
                   cookie_jar = excluded.cookie_jar,
                   login_expired = excluded.login_expired,
                   login_checked_at = excluded.login_checked_at,
                   updated_at = excluded.updated_at",
                params![
                    rec.source_id,
                    info_json,
                    rec.login_header,
                    rec.source_variable,
                    kv_json,
                    jar_json,
                    if rec.login_expired { 1 } else { 0 },
                    rec.login_checked_at,
                    now
                ],
            )?;
            Ok(())
        })
    }

    pub fn save_source_login_info(&self, source_id: &str, login_info: HashMap<String, String>) -> DbResult<()> {
        let mut st = self.get_source_login_state(source_id)?;
        st.login_info = login_info;
        st.login_expired = false;
        st.login_checked_at = None;
        self.save_source_login_state_record(&st)
    }

    pub fn remove_source_login_info(&self, source_id: &str) -> DbResult<()> {
        let mut st = self.get_source_login_state(source_id)?;
        st.login_info.clear();
        self.save_source_login_state_record(&st)
    }

    /// Safe login-status summary for a source: (has_stored_credentials, last_saved_at_ms, cookie_count).
    /// Never exposes cookie/header values; only presence + counts + timestamp.
    pub fn get_source_login_status(&self, source_id: &str) -> (bool, Option<i64>, i32) {
        match self.get_source_login_state(source_id) {
            Ok(st) => summarize_login_state(&st),
            Err(_) => (false, None, 0),
        }
    }

    /// Drop the entire stored login state (cookies, login info/header, variables) for a source.
    pub fn clear_source_login_state(&self, source_id: &str) -> DbResult<()> {
        self.write(|db| {
            db.execute("delete from source_login_state where source_id = ?1", params![source_id])?;
            Ok(())
        })
    }

    pub fn save_source_login_header(&self, source_id: &str, header: Option<String>) -> DbResult<()> {
        let mut st = self.get_source_login_state(source_id)?;
        st.login_header = header.filter(|s| !s.trim().is_empty());
        st.login_expired = false;
        st.login_checked_at = None;
        self.save_source_login_state_record(&st)
    }

    /// Persist the latest live login-check verdict without touching stored credentials.
    pub fn set_source_login_expired(&self, source_id: &str, expired: bool) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "update source_login_state set login_expired = ?1, login_checked_at = ?2 where source_id = ?3",
                params![if expired { 1 } else { 0 }, now, source_id],
            )?;
            Ok(())
        })
    }

    pub fn get_source_login_expired(&self, source_id: &str) -> bool {
        self.get_source_login_state(source_id)
            .map(|s| s.login_expired)
            .unwrap_or(false)
    }

    /// Explicit login credentials were just saved: drop a stale expiry flag.
    pub fn clear_source_login_expired(&self, source_id: &str) -> DbResult<()> {
        self.write(|db| {
            db.execute(
                "update source_login_state set login_expired = 0, login_checked_at = null where source_id = ?1",
                params![source_id],
            )?;
            Ok(())
        })
    }

    pub fn save_source_variable(&self, source_id: &str, variable: Option<String>) -> DbResult<()> {
        let mut st = self.get_source_login_state(source_id)?;
        st.source_variable = variable;
        self.save_source_login_state_record(&st)
    }

    pub fn save_source_kv(&self, source_id: &str, key: &str, value: Option<String>) -> DbResult<()> {
        let mut st = self.get_source_login_state(source_id)?;
        match value {
            Some(v) => {
                st.source_kv.insert(key.to_string(), v);
            }
            None => {
                st.source_kv.remove(key);
            }
        }
        self.save_source_login_state_record(&st)
    }

    pub fn get_source_kv(&self, source_id: &str, key: &str) -> DbResult<Option<String>> {
        Ok(self.get_source_login_state(source_id)?.source_kv.get(key).cloned())
    }

    pub fn get_source_cookie(&self, source_id: &str, url: &str) -> String {
        let Ok(st) = self.get_source_login_state(source_id) else {
            return String::new();
        };
        if let Some(exact) = st.cookie_jar.get(url) {
            return exact.clone();
        }
        let host = extract_host_lower(url);
        if host.is_empty() {
            return String::new();
        }
        // Match exact host, parent domains, AND sibling subdomains on the same
        // registrable site. Cookies for a book source are scoped to that source,
        // so https://www.qidian.com login cookies must be visible to my./m./vipreader.
        let mut keys: Vec<&String> = st
            .cookie_jar
            .keys()
            .filter(|k| cookie_domain_matches_host(k, &host))
            .collect();
        // Parent domains first, exact host last so more specific values win.
        keys.sort_by(|a, b| {
            let score = |k: &str| {
                let kk = k.trim_start_matches('.').to_ascii_lowercase();
                (kk.split('.').count(), if kk == host { 1 } else { 0 }, kk)
            };
            score(a).cmp(&score(b))
        });
        let mut merged: BTreeMap<String, String> = BTreeMap::new();
        for k in keys {
            if let Some(raw) = st.cookie_jar.get(k) {
                for (name, value) in parse_cookie_kv(raw) {
                    merged.insert(name, value);
                }
            }
        }
        merged
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn set_source_cookie(&self, source_id: &str, url: &str, cookie_str: &str) -> DbResult<usize> {
        let host = extract_host_lower(url);
        let default_key = if host.is_empty() {
            url.trim().to_string()
        } else {
            registrable_domain(&host)
        };
        let entries = parse_cookie_entries(cookie_str);
        if entries.is_empty() {
            return Ok(0);
        }
        let source_host_reg = if host.is_empty() { String::new() } else { registrable_domain(&host) };
        // Group entries by target cookie domain so Cookie-Editor JSON domain fields are
        // preserved instead of being flattened onto the source URL host.
        let mut grouped: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for entry in &entries {
            let target = match entry.domain.as_deref() {
                Some(d) => {
                    let dnorm = d
                        .trim()
                        .trim_start_matches('.')
                        .trim_end_matches('.')
                        .to_ascii_lowercase();
                    if dnorm.is_empty() {
                        default_key.clone()
                    } else if !source_host_reg.is_empty() && registrable_domain(&dnorm) == source_host_reg {
                        // Same-site cookies are shared across all subdomains of the source.
                        source_host_reg.clone()
                    } else {
                        dnorm
                    }
                }
                None => default_key.clone(),
            };
            if target.is_empty() {
                continue;
            }
            grouped
                .entry(target)
                .or_default()
                .push((entry.name.clone(), entry.value.clone()));
        }
        let mut st = self.get_source_login_state(source_id)?;
        let count = entries.len();
        for (key, parsed) in grouped {
            let mut merged: BTreeMap<String, String> = st
                .cookie_jar
                .get(&key)
                .map(|s| parse_cookie_kv(s).into_iter().collect())
                .unwrap_or_default();
            for (k, v) in parsed {
                merged.insert(k, v);
            }
            let joined = merged
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ");
            st.cookie_jar.insert(key, joined);
        }
        self.save_source_login_state_record(&st)?;
        Ok(count)
    }

    pub fn set_source_cookie_from_set_cookie(&self, source_id: &str, url: &str, set_cookie: &str) -> DbResult<()> {
        if let Some(pair) = extract_cookie_pair(set_cookie) {
            let _ = self.set_source_cookie(source_id, url, &pair)?;
        }
        Ok(())
    }

    pub fn remove_source_cookie(&self, source_id: &str, url: &str) -> DbResult<()> {
        let host = extract_host_lower(url);
        let mut st = self.get_source_login_state(source_id)?;
        st.cookie_jar.retain(|k, _| {
            if k == url || (!host.is_empty() && (k == &host || k.contains(&host) || host.contains(k.as_str()))) {
                return false;
            }
            true
        });
        self.save_source_login_state_record(&st)
    }

    // ==================== Subscriptions ====================

    pub fn list_subscriptions(&self, enabled_only: bool) -> DbResult<Vec<SourceSubscription>> {
        self.read(|db| {
            let sql = if enabled_only {
                "select id, url, enabled, created_at, updated_at, last_success_at, last_attempt_at, last_error, last_imported, content_hash, name, type, auto_update, update_interval
                 from source_subscription where enabled = 1 order by id asc"
            } else {
                "select id, url, enabled, created_at, updated_at, last_success_at, last_attempt_at, last_error, last_imported, content_hash, name, type, auto_update, update_interval
                 from source_subscription order by id asc"
            };
            let mut stmt = db.prepare(sql)?;
            let rows = stmt.query_map([], row_to_subscription)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn get_subscription(&self, id: i64) -> DbResult<Option<SourceSubscription>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select id, url, enabled, created_at, updated_at, last_success_at, last_attempt_at, last_error, last_imported, content_hash, name, type, auto_update, update_interval
                     from source_subscription where id = ?1",
                    params![id],
                    row_to_subscription,
                )
                .optional()?)
        })
    }

    pub fn save_subscription(&self, req: &SubscriptionWriteRequest) -> DbResult<SourceSubscription> {
        let now = now_ms();
        let url = req.url.trim().to_string();
        if url.is_empty() {
            return Err(DbError::Invalid("订阅地址不能为空".into()));
        }
        let interval = if req.auto_update {
            req.update_interval.max(1)
        } else {
            req.update_interval.max(0)
        };
        let id = self.write(|db| {
            db.execute(
                "insert into source_subscription(url, enabled, created_at, updated_at, name, type, auto_update, update_interval)
                 values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 on conflict(url) do update set
                   enabled = excluded.enabled,
                   updated_at = excluded.updated_at,
                   name = excluded.name,
                   type = excluded.type,
                   auto_update = excluded.auto_update,
                   update_interval = excluded.update_interval",
                params![
                    url,
                    if req.enabled { 1 } else { 0 },
                    now,
                    now,
                    req.name.trim(),
                    req.sub_type,
                    if req.auto_update { 1 } else { 0 },
                    interval
                ],
            )?;
            let id: i64 = db.query_row(
                "select id from source_subscription where url = ?1",
                params![url],
                |r| r.get(0),
            )?;
            Ok(id)
        })?;
        self.get_subscription(id)?
            .ok_or_else(|| DbError::NotFound("subscription".into()))
    }

    pub fn delete_subscription(&self, id: i64) -> DbResult<bool> {
        self.write(|db| Ok(db.execute("delete from source_subscription where id = ?1", params![id])? > 0))
    }

    pub fn record_subscription_success(
        &self,
        id: i64,
        imported_count: i32,
        content_hash: Option<&str>,
    ) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "update source_subscription set last_success_at = ?1, last_attempt_at = ?1, last_error = null,
                 last_imported = ?2, content_hash = coalesce(?3, content_hash), updated_at = ?1 where id = ?4",
                params![now, imported_count, content_hash, id],
            )?;
            Ok(())
        })
    }

    pub fn record_subscription_failure(&self, id: i64, message: &str) -> DbResult<()> {
        let now = now_ms();
        let err: String = message.chars().take(500).collect();
        self.write(|db| {
            db.execute(
                "update source_subscription set last_attempt_at = ?1, last_error = ?2, updated_at = ?1 where id = ?3",
                params![now, err, id],
            )?;
            Ok(())
        })
    }

    // ==================== RSS Sources ====================

    pub fn import_rss_sources(&self, raw_sources: &[String]) -> DbResult<ImportResponse> {
        let now = now_ms();
        let mut imported = 0i32;
        let mut updated = 0i32;
        let mut errors = Vec::new();
        self.write(|db| {
            let tx = db.transaction()?;
            for (i, raw) in raw_sources.iter().enumerate() {
                match parse_rss_source_lenient(raw) {
                    Ok(p) => {
                        let exists: bool = tx
                            .query_row("select 1 from rss_source where id = ?1", params![p.id], |_| Ok(()))
                            .optional()?
                            .is_some();
                        tx.execute(
                            "insert into rss_source(id, name, icon, source_group, enabled, single_url, sort_url, custom_order, payload, updated_at)
                             values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                             on conflict(id) do update set
                               name = excluded.name,
                               icon = excluded.icon,
                               source_group = excluded.source_group,
                               enabled = excluded.enabled,
                               single_url = excluded.single_url,
                               sort_url = excluded.sort_url,
                               custom_order = excluded.custom_order,
                               payload = excluded.payload,
                               updated_at = excluded.updated_at",
                            params![
                                p.id,
                                p.name,
                                p.icon,
                                p.group,
                                if p.enabled { 1 } else { 0 },
                                if p.single_url { 1 } else { 0 },
                                p.sort_url,
                                p.custom_order,
                                p.payload,
                                now
                            ],
                        )?;
                        if exists { updated += 1; } else { imported += 1; }
                    }
                    Err(e) => errors.push(format!("#{}: {e}", i + 1)),
                }
            }
            tx.commit()?;
            Ok(ImportResponse {
                imported,
                updated,
                skipped: 0,
                errors,
                source_groups: 0,
            })
        })
    }

    pub fn list_rss_sources(&self) -> DbResult<Vec<RssSourceSummary>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select id, name, icon, source_group, enabled, single_url, sort_url, custom_order, updated_at
                 from rss_source order by custom_order asc, name collate nocase",
            )?;
            let rows = stmt.query_map([], |r| {
                let id: String = r.get(0)?;
                let sort_url: Option<String> = r.get(6)?;
                let open_url = rss_open_url(&id, sort_url.as_deref());
                Ok(RssSourceSummary {
                    id,
                    name: r.get(1)?,
                    icon: r.get(2)?,
                    group: r.get(3)?,
                    enabled: r.get::<_, i64>(4)? != 0,
                    single_url: r.get::<_, i64>(5)? != 0,
                    open_url,
                    custom_order: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn get_rss_source_payload(&self, id: &str) -> DbResult<Option<String>> {
        self.read(|db| {
            Ok(db
                .query_row("select payload from rss_source where id = ?1", params![id], |r| r.get(0))
                .optional()?)
        })
    }

    pub fn export_rss_sources(&self) -> DbResult<Vec<String>> {
        self.read(|db| {
            let mut stmt = db.prepare("select payload from rss_source order by custom_order asc, name collate nocase")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn set_rss_source_enabled(&self, id: &str, enabled: bool) -> DbResult<bool> {
        let now = now_ms();
        self.write(|db| {
            Ok(db.execute(
                "update rss_source set enabled = ?1, updated_at = ?2 where id = ?3",
                params![if enabled { 1 } else { 0 }, now, id],
            )? > 0)
        })
    }

    pub fn delete_rss_source(&self, id: &str) -> DbResult<bool> {
        self.write(|db| Ok(db.execute("delete from rss_source where id = ?1", params![id])? > 0))
    }
}

fn row_to_source_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<SourceSummary> {
    let has_login: bool = r.get::<_, i64>(8)? != 0;
    let (logged_in, login_updated_at, cookie_count) = if has_login {
        let info_raw: Option<String> = r.get(9)?;
        let header_raw: Option<String> = r.get(10)?;
        let jar_raw: Option<String> = r.get(11)?;
        let state_updated_at: Option<i64> = r.get(12)?;
        let info: HashMap<String, String> = info_raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let jar: HashMap<String, String> = jar_raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        summarize_login_state(&SourceLoginStateRecord {
            source_id: String::new(),
            login_info: info,
            login_header: header_raw,
            source_variable: None,
            source_kv: HashMap::new(),
            cookie_jar: jar,
            login_expired: false,
            login_checked_at: None,
            updated_at: state_updated_at.unwrap_or(0),
        })
    } else {
        (false, None, 0)
    };
    let state_expired = r.get::<_, Option<i64>>(13)?.unwrap_or(0) != 0;
    Ok(SourceSummary {
        id: r.get(0)?,
        name: r.get(1)?,
        url: r.get(2)?,
        group: r.get(3)?,
        enabled: r.get::<_, i64>(4)? != 0,
        is_js_source: r.get::<_, i64>(5)? != 0,
        has_login,
        logged_in,
        login_updated_at,
        cookie_count,
        login_expired: if state_expired { Some(true) } else { None },
        updated_at: r.get(6)?,
        version: r.get(7)?,
    })
}

fn row_to_source_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<SourceRecord> {
    let id: String = r.get(0)?;
    let payload: String = r.get(1)?;
    let version: i64 = r.get(2)?;
    let updated_at: i64 = r.get(3)?;
    let group: Option<String> = r.get(4)?;
    Ok(SourceRecord {
        id,
        json: sync_group_into_payload(&payload, group.as_deref()),
        version,
        updated_at,
    })
}

fn row_to_subscription(r: &rusqlite::Row<'_>) -> rusqlite::Result<SourceSubscription> {
    Ok(SourceSubscription {
        id: r.get(0)?,
        url: r.get(1)?,
        enabled: r.get::<_, i64>(2)? != 0,
        created_at: r.get(3)?,
        updated_at: r.get(4)?,
        last_success_at: r.get(5)?,
        last_attempt_at: r.get(6)?,
        last_error: r.get(7)?,
        last_imported: r.get(8)?,
        content_hash: r.get(9)?,
        name: r.get(10)?,
        sub_type: r.get(11)?,
        auto_update: r.get::<_, i64>(12)? != 0,
        update_interval: r.get(13)?,
    })
}

pub fn extract_host_lower(url: &str) -> String {
    let trimmed = url.trim();
    if let Ok(u) = url::Url::parse(trimmed) {
        if let Some(h) = u.host_str() {
            return h.to_ascii_lowercase();
        }
    }
    if let Ok(u) = url::Url::parse(&format!("https://{trimmed}")) {
        if let Some(h) = u.host_str() {
            return h.to_ascii_lowercase();
        }
    }
    String::new()
}

pub fn registrable_domain(host: &str) -> String {
    let h = host.trim().trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return h;
    }
    if h.parse::<std::net::Ipv4Addr>().is_ok() || h.parse::<std::net::Ipv6Addr>().is_ok() {
        return h;
    }
    let parts: Vec<&str> = h.split('.').filter(|s| !s.is_empty()).collect();
    if parts.len() <= 2 {
        return parts.join(".");
    }
    const MULTIPART_TLDS: &[&str] = &[
        "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn", "ac.cn",
        "com.tw", "org.tw", "com.hk", "co.jp", "ne.jp",
        "co.uk", "com.au", "com.sg", "com.my", "com.br",
    ];
    let last2 = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    if MULTIPART_TLDS.contains(&last2.as_str()) && parts.len() >= 3 {
        format!("{}.{last2}", parts[parts.len() - 3])
    } else {
        last2
    }
}

fn cookie_domain_matches_host(cookie_domain: &str, host: &str) -> bool {
    let k = cookie_domain.trim().trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if k.is_empty() || h.is_empty() {
        return false;
    }
    if k == h || h.ends_with(&format!(".{k}")) {
        return true;
    }
    let kr = registrable_domain(&k);
    let hr = registrable_domain(&h);
    !kr.is_empty() && kr == hr
}

pub fn extract_cookie_pair(set_cookie: &str) -> Option<String> {
    let first = set_cookie.split(';').next()?.trim();
    let (k, v) = first.split_once('=')?;
    let k = k.trim();
    if k.is_empty() {
        return None;
    }
    Some(format!("{k}={}", v.trim()))
}

fn count_cookies_in_jar(jar: &HashMap<String, String>) -> i32 {
    let mut total: i32 = 0;
    for raw in jar.values() {
        total += parse_cookie_kv(raw).len() as i32;
    }
    total
}

/// (logged_in, login_updated_at, cookie_count) derived from stored state presence only.
fn summarize_login_state(st: &SourceLoginStateRecord) -> (bool, Option<i64>, i32) {
    let has_info = st.login_info.values().any(|v| !v.trim().is_empty());
    let has_header = st
        .login_header
        .as_deref()
        .map(|h| !h.trim().is_empty())
        .unwrap_or(false);
    let cookie_count = count_cookies_in_jar(&st.cookie_jar);
    let logged_in = cookie_count > 0 || has_info || has_header;
    let updated_at = if logged_in && st.updated_at > 0 {
        Some(st.updated_at)
    } else {
        None
    };
    (logged_in, updated_at, cookie_count)
}

pub fn parse_cookie_kv(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            let k = k.trim();
            if !k.is_empty() {
                out.push((k.to_string(), v.trim().to_string()));
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieEntry {
    pub name: String,
    pub value: String,
    pub domain: Option<String>,
}

pub fn parse_cookie_entries(raw: &str) -> Vec<CookieEntry> {
    let t = raw.trim();
    if t.is_empty() {
        return Vec::new();
    }
    let plain = |pairs: Vec<(String, String)>| -> Vec<CookieEntry> {
        pairs
            .into_iter()
            .map(|(name, value)| CookieEntry { name, value, domain: None })
            .collect()
    };
    // 1. JSON array (Cookie-Editor format) — keep each item's domain
    if t.starts_with('[') {
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(t) {
            let mut out = Vec::new();
            for item in arr {
                if let (Some(n), Some(v)) = (
                    item.get("name").and_then(Value::as_str),
                    item.get("value").and_then(Value::as_str),
                ) {
                    let n = n.trim();
                    if !n.is_empty() {
                        let domain = item
                            .get("domain")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from);
                        out.push(CookieEntry {
                            name: n.to_string(),
                            value: v.to_string(),
                            domain,
                        });
                    }
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    // 2. JSON object
    if t.starts_with('{') {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(t) {
            if let Some(c) = obj
                .get("Cookie")
                .or_else(|| obj.get("cookie"))
                .and_then(Value::as_str)
            {
                return plain(parse_cookie_kv(c));
            }
            let mut out = Vec::new();
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    out.push(CookieEntry {
                        name: k,
                        value: s.to_string(),
                        domain: None,
                    });
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    // 3. Netscape tab-separated format (domain in column 1)
    if t.contains('\t') {
        let mut out = Vec::new();
        for line in t.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = l.split('\t').collect();
            if cols.len() >= 7 && !cols[5].trim().is_empty() {
                let domain = cols[0].trim();
                out.push(CookieEntry {
                    name: cols[5].trim().to_string(),
                    value: cols[6].trim().to_string(),
                    domain: if domain.is_empty() { None } else { Some(domain.to_string()) },
                });
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    // 4. Standard k=v; k2=v2
    plain(parse_cookie_kv(t))
}

pub fn parse_cookie_string(raw: &str) -> Vec<(String, String)> {
    parse_cookie_entries(raw)
        .into_iter()
        .map(|e| (e.name, e.value))
        .collect()
}
