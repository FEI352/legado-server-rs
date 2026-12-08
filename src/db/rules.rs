use super::{now_ms, Database, DbError, DbResult};
use crate::models::{
    BatchReplaceRuleResponse, HttpTts, HttpTtsImportResponse, ReplaceRule,
    ReplaceRuleGroupSummary, ReplaceRuleImportResponse, SOURCE_GROUP_UNGROUPED,
};
use rusqlite::{params, params_from_iter, OptionalExtension};
use uuid::Uuid;

impl Database {
    pub fn list_replace_rules(
        &self,
        query: Option<&str>,
        group: Option<&str>,
        scope: Option<&str>,
    ) -> DbResult<Vec<ReplaceRule>> {
        self.read(|db| {
            let mut conds: Vec<String> = Vec::new();
            let mut binds: Vec<String> = Vec::new();
            if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
                let pat = format!("%{q}%");
                let i1 = binds.len() + 1;
                let i2 = binds.len() + 2;
                let i3 = binds.len() + 3;
                conds.push(format!(
                    "(name like ?{i1} collate nocase or pattern like ?{i2} collate nocase or coalesce(group_name,'') like ?{i3} collate nocase)"
                ));
                binds.push(pat.clone());
                binds.push(pat.clone());
                binds.push(pat);
            }
            if let Some(g) = group.map(str::trim).filter(|s| !s.is_empty()) {
                if g.eq_ignore_ascii_case(SOURCE_GROUP_UNGROUPED) {
                    conds.push("(group_name is null or trim(group_name) = '')".to_string());
                } else {
                    let idx = binds.len() + 1;
                    conds.push(format!("trim(group_name) = ?{idx} collate nocase"));
                    binds.push(g.to_string());
                }
            }
            if let Some(sc) = scope.map(str::trim).filter(|s| !s.is_empty()) {
                let pat = format!("%{sc}%");
                let idx = binds.len() + 1;
                conds.push(format!("coalesce(scope,'') like ?{idx} collate nocase"));
                binds.push(pat);
            }
            let where_sql = if conds.is_empty() {
                String::new()
            } else {
                format!("where {}", conds.join(" and "))
            };
            let sql = format!(
                "select id, name, group_name, pattern, replacement, is_regex, scope, exclude_scope,
                        scope_title, scope_content, is_enabled, sort_order, timeout_ms, created_at, updated_at
                 from replace_rule {where_sql} order by sort_order asc, created_at asc"
            );
            let mut stmt = db.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(binds.iter()), row_to_replace_rule)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn get_replace_rule(&self, id: &str) -> DbResult<Option<ReplaceRule>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select id, name, group_name, pattern, replacement, is_regex, scope, exclude_scope,
                            scope_title, scope_content, is_enabled, sort_order, timeout_ms, created_at, updated_at
                     from replace_rule where id = ?1",
                    params![id],
                    row_to_replace_rule,
                )
                .optional()?)
        })
    }

    pub fn get_enabled_replace_rules(&self) -> DbResult<Vec<ReplaceRule>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select id, name, group_name, pattern, replacement, is_regex, scope, exclude_scope,
                        scope_title, scope_content, is_enabled, sort_order, timeout_ms, created_at, updated_at
                 from replace_rule where is_enabled = 1 order by sort_order asc, created_at asc",
            )?;
            let rows = stmt.query_map([], row_to_replace_rule)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn save_replace_rule(&self, rule: &ReplaceRule) -> DbResult<ReplaceRule> {
        if rule.pattern.is_empty() {
            return Err(DbError::Invalid("规则匹配模式不能为空".into()));
        }
        let now = now_ms();
        let id = if rule.id.trim().is_empty() {
            let short = &Uuid::new_v4().simple().to_string()[..6];
            format!("{now}_{short}")
        } else {
            rule.id.trim().to_string()
        };
        let name = if rule.name.trim().is_empty() {
            rule.pattern.clone()
        } else {
            rule.name.trim().to_string()
        };
        let timeout = if rule.timeout_millisecond <= 0 { 3000 } else { rule.timeout_millisecond };
        let group = rule.group.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);

        self.write(|db| {
            let existing_created: Option<i64> = db
                .query_row("select created_at from replace_rule where id = ?1", params![id], |r| r.get(0))
                .optional()?;
            let created_at = existing_created.unwrap_or_else(|| if rule.created_at > 0 { rule.created_at } else { now });
            db.execute(
                "insert into replace_rule(id, name, group_name, pattern, replacement, is_regex, scope, exclude_scope,
                    scope_title, scope_content, is_enabled, sort_order, timeout_ms, created_at, updated_at)
                 values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 on conflict(id) do update set
                   name = excluded.name,
                   group_name = excluded.group_name,
                   pattern = excluded.pattern,
                   replacement = excluded.replacement,
                   is_regex = excluded.is_regex,
                   scope = excluded.scope,
                   exclude_scope = excluded.exclude_scope,
                   scope_title = excluded.scope_title,
                   scope_content = excluded.scope_content,
                   is_enabled = excluded.is_enabled,
                   sort_order = excluded.sort_order,
                   timeout_ms = excluded.timeout_ms,
                   updated_at = excluded.updated_at",
                params![
                    id,
                    name,
                    group,
                    rule.pattern,
                    rule.replacement,
                    if rule.is_regex { 1 } else { 0 },
                    rule.scope,
                    rule.exclude_scope,
                    if rule.scope_title { 1 } else { 0 },
                    if rule.scope_content { 1 } else { 0 },
                    if rule.is_enabled { 1 } else { 0 },
                    rule.order,
                    timeout,
                    created_at,
                    now
                ],
            )?;
            Ok(())
        })?;
        self.get_replace_rule(&id)?
            .ok_or_else(|| DbError::NotFound("replace_rule".into()))
    }

    pub fn delete_replace_rule(&self, id: &str) -> DbResult<bool> {
        self.write(|db| Ok(db.execute("delete from replace_rule where id = ?1", params![id])? > 0))
    }

    pub fn delete_replace_rules(&self, ids: &[String]) -> DbResult<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.write(|db| {
            let tx = db.transaction()?;
            let mut n = 0usize;
            for chunk in ids.chunks(200) {
                let ph: Vec<String> = (1..=chunk.len()).map(|i| format!("?{i}")).collect();
                let sql = format!("delete from replace_rule where id in ({})", ph.join(","));
                n += tx.execute(&sql, params_from_iter(chunk.iter()))?;
            }
            tx.commit()?;
            Ok(n)
        })
    }

    pub fn toggle_replace_rules(&self, ids: &[String], enabled: bool) -> DbResult<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            let mut n = 0usize;
            for chunk in ids.chunks(200) {
                let ph: Vec<String> = (3..=chunk.len() + 2).map(|i| format!("?{i}")).collect();
                let sql = format!(
                    "update replace_rule set is_enabled = ?1, updated_at = ?2 where id in ({})",
                    ph.join(",")
                );
                let mut p: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 2);
                p.push(rusqlite::types::Value::Integer(if enabled { 1 } else { 0 }));
                p.push(rusqlite::types::Value::Integer(now));
                for id in chunk {
                    p.push(rusqlite::types::Value::Text(id.clone()));
                }
                n += tx.execute(&sql, params_from_iter(p.iter()))?;
            }
            tx.commit()?;
            Ok(n)
        })
    }

    pub fn batch_replace_rules(
        &self,
        ids: &[String],
        action: &str,
        group: Option<&str>,
    ) -> DbResult<BatchReplaceRuleResponse> {
        let affected = match action {
            "enable" => self.toggle_replace_rules(ids, true)?,
            "disable" => self.toggle_replace_rules(ids, false)?,
            "delete" => self.delete_replace_rules(ids)?,
            "set_group" => {
                let clean = group
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(SOURCE_GROUP_UNGROUPED))
                    .map(String::from);
                let now = now_ms();
                self.write(|db| {
                    let tx = db.transaction()?;
                    let mut n = 0usize;
                    for chunk in ids.chunks(200) {
                        let ph: Vec<String> = (3..=chunk.len() + 2).map(|i| format!("?{i}")).collect();
                        let sql = format!(
                            "update replace_rule set group_name = ?1, updated_at = ?2 where id in ({})",
                            ph.join(",")
                        );
                        let mut p: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 2);
                        p.push(match &clean {
                            Some(g) => rusqlite::types::Value::Text(g.clone()),
                            None => rusqlite::types::Value::Null,
                        });
                        p.push(rusqlite::types::Value::Integer(now));
                        for id in chunk {
                            p.push(rusqlite::types::Value::Text(id.clone()));
                        }
                        n += tx.execute(&sql, params_from_iter(p.iter()))?;
                    }
                    tx.commit()?;
                    Ok(n)
                })?
            }
            _ => return Err(DbError::Invalid("无效的批量操作".into())),
        };
        Ok(BatchReplaceRuleResponse {
            ok: true,
            affected: affected as i32,
            action: action.to_string(),
            message: None,
        })
    }

    pub fn list_replace_rule_groups(&self) -> DbResult<Vec<ReplaceRuleGroupSummary>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select min(trim(group_name)) as g, count(*), sum(case when is_enabled = 1 then 1 else 0 end)
                 from replace_rule
                 where group_name is not null and trim(group_name) <> ''
                 group by lower(trim(group_name))
                 order by g collate nocase",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ReplaceRuleGroupSummary {
                    name: r.get(0)?,
                    rule_count: r.get(1)?,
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

    pub fn rename_replace_rule_group(&self, from: &str, to: &str) -> DbResult<usize> {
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
                "update replace_rule set group_name = ?1, updated_at = ?2 where trim(group_name) = ?3 collate nocase",
                params![t, now, f],
            )?)
        })
    }

    pub fn clear_replace_rule_group(&self, name: &str) -> DbResult<usize> {
        let n = name.trim();
        if n.is_empty() {
            return Err(DbError::Invalid("分组名称不能为空".into()));
        }
        let now = now_ms();
        self.write(|db| {
            Ok(db.execute(
                "update replace_rule set group_name = null, updated_at = ?1 where trim(group_name) = ?2 collate nocase",
                params![now, n],
            )?)
        })
    }

    pub fn import_replace_rules(&self, rules: &[ReplaceRule]) -> DbResult<ReplaceRuleImportResponse> {
        let mut imported = 0i32;
        let mut updated = 0i32;
        let mut skipped = 0i32;
        for r in rules {
            if r.pattern.is_empty() {
                skipped += 1;
                continue;
            }
            let exists = if r.id.trim().is_empty() {
                false
            } else {
                self.get_replace_rule(r.id.trim())?.is_some()
            };
            self.save_replace_rule(r)?;
            if exists { updated += 1; } else { imported += 1; }
        }
        Ok(ReplaceRuleImportResponse {
            imported,
            updated,
            skipped,
            total: rules.len() as i32,
        })
    }

    pub fn export_replace_rules(&self, ids: Option<&[String]>) -> DbResult<Vec<ReplaceRule>> {
        if let Some(ids) = ids.filter(|s| !s.is_empty()) {
            let mut out = Vec::new();
            for id in ids {
                if let Some(r) = self.get_replace_rule(id)? {
                    out.push(r);
                }
            }
            Ok(out)
        } else {
            self.list_replace_rules(None, None, None)
        }
    }

    // ==================== HTTP TTS ====================

    pub fn list_http_tts(&self, query: Option<&str>) -> DbResult<Vec<HttpTts>> {
        let q = query.map(str::trim).filter(|s| !s.is_empty());
        self.read(|db| {
            let mut out = Vec::new();
            if let Some(q) = q {
                let pat = format!("%{q}%");
                let mut stmt = db.prepare(
                    "select id, name, url, header, content_type, concurrent_rate, login_url, login_check_js, login_ui, js_lib, enabled_cookie_jar, last_update_time
                     from http_tts where name like ?1 or url like ?2 order by id asc",
                )?;
                let rows = stmt.query_map(params![pat, pat], row_to_http_tts)?;
                for r in rows { out.push(r?); }
            } else {
                let mut stmt = db.prepare(
                    "select id, name, url, header, content_type, concurrent_rate, login_url, login_check_js, login_ui, js_lib, enabled_cookie_jar, last_update_time
                     from http_tts order by id asc",
                )?;
                let rows = stmt.query_map([], row_to_http_tts)?;
                for r in rows { out.push(r?); }
            }
            Ok(out)
        })
    }

    pub fn get_http_tts(&self, id: i64) -> DbResult<Option<HttpTts>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select id, name, url, header, content_type, concurrent_rate, login_url, login_check_js, login_ui, js_lib, enabled_cookie_jar, last_update_time
                     from http_tts where id = ?1",
                    params![id],
                    row_to_http_tts,
                )
                .optional()?)
        })
    }

    pub fn save_http_tts(&self, tts: &HttpTts) -> DbResult<HttpTts> {
        let now = now_ms();
        let id = if tts.id != 0 { tts.id } else { now };
        let last_update = if tts.last_update_time > 0 { tts.last_update_time } else { now };
        let name = if tts.name.trim().is_empty() { "未命名" } else { tts.name.trim() };
        self.write(|db| {
            db.execute(
                "insert into http_tts(id, name, url, header, content_type, concurrent_rate, login_url, login_check_js, login_ui, js_lib, enabled_cookie_jar, last_update_time)
                 values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 on conflict(id) do update set
                   name = excluded.name,
                   url = excluded.url,
                   header = excluded.header,
                   content_type = excluded.content_type,
                   concurrent_rate = excluded.concurrent_rate,
                   login_url = excluded.login_url,
                   login_check_js = excluded.login_check_js,
                   login_ui = excluded.login_ui,
                   js_lib = excluded.js_lib,
                   enabled_cookie_jar = excluded.enabled_cookie_jar,
                   last_update_time = excluded.last_update_time",
                params![
                    id,
                    name,
                    tts.url,
                    tts.header,
                    tts.content_type,
                    tts.concurrent_rate,
                    tts.login_url,
                    tts.login_check_js,
                    tts.login_ui,
                    tts.js_lib,
                    if tts.enabled_cookie_jar { 1 } else { 0 },
                    last_update
                ],
            )?;
            Ok(())
        })?;
        Ok(self.get_http_tts(id)?.unwrap_or_else(|| {
            let mut copy = tts.clone();
            copy.id = id;
            copy.last_update_time = last_update;
            copy
        }))
    }

    pub fn delete_http_tts(&self, id: i64) -> DbResult<bool> {
        self.write(|db| Ok(db.execute("delete from http_tts where id = ?1", params![id])? > 0))
    }

    pub fn import_http_tts(&self, list: &[HttpTts]) -> DbResult<HttpTtsImportResponse> {
        let mut imported = 0i32;
        let mut failed = 0i32;
        for item in list {
            if item.url.trim().is_empty() {
                failed += 1;
                continue;
            }
            if self.save_http_tts(item).is_ok() {
                imported += 1;
            } else {
                failed += 1;
            }
        }
        Ok(HttpTtsImportResponse {
            total: list.len() as i32,
            imported,
            failed,
        })
    }
}

fn row_to_replace_rule(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReplaceRule> {
    Ok(ReplaceRule {
        id: r.get(0)?,
        name: r.get(1)?,
        group: r.get(2)?,
        pattern: r.get(3)?,
        replacement: r.get(4)?,
        is_regex: r.get::<_, i64>(5)? != 0,
        scope: r.get(6)?,
        exclude_scope: r.get(7)?,
        scope_title: r.get::<_, i64>(8)? != 0,
        scope_content: r.get::<_, i64>(9)? != 0,
        is_enabled: r.get::<_, i64>(10)? != 0,
        order: r.get(11)?,
        timeout_millisecond: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
    })
}

fn row_to_http_tts(r: &rusqlite::Row<'_>) -> rusqlite::Result<HttpTts> {
    Ok(HttpTts {
        id: r.get(0)?,
        name: r.get(1)?,
        url: r.get(2)?,
        header: r.get(3)?,
        content_type: r.get(4)?,
        concurrent_rate: r.get(5)?,
        login_url: r.get(6)?,
        login_check_js: r.get(7)?,
        login_ui: r.get(8)?,
        js_lib: r.get(9)?,
        enabled_cookie_jar: r.get::<_, i64>(10)? != 0,
        last_update_time: r.get(11)?,
    })
}
