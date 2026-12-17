//! dws `aitable` 的 smart 组合命令：`+resolve-base` / `+resolve-table` / `+list-tables` /
//! `+find-record` / `+record-share-links`。
//!
//! 移植自 dws `internal/shortcut/smart/{resolve_base,resolve_table,list_tables,find_record,
//! record_share_links}.go` 与名称解析规则 `internal/shortcut/aitabletarget/resolver.go`
//! （`ResolveBaseName` / `ResolveTableName` / `selectCandidate` / `findObjectList` / `Pagination`）。
//!
//! 名称解析不猜测：先做大小写不敏感的精确匹配，只有显式 `fuzzy` 才允许包含匹配；零个或多个
//! 候选、分页不完整、响应结构未知都返回错误，`data.candidates` 里列出候选。全部是只读操作。
use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::DtError;
use crate::guards::StrList;

const P: &str = "aitable";
const MAX_PAGES: usize = 50;
const SHARE_BATCH: usize = 20;

/// 一个名称解析候选。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    id: String,
    name: String,
}

/// 解析失败：错误 + 候选（放进 `data`）。
struct ResolveFail {
    err: DtError,
    data: Value,
}

type Resolved = Result<(Candidate, &'static str), Box<ResolveFail>>;

fn cands_json(c: &[Candidate]) -> Value {
    json!(c.iter().map(|x| json!({ "id": x.id, "name": x.name })).collect::<Vec<_>>())
}

/// dws `resolutionError`：`target_not_found` / `target_ambiguous`。
fn resolution_err(status: &str, kind: &str, query: &str, c: &[Candidate]) -> Box<ResolveFail> {
    Box::new(ResolveFail {
        err: DtError::validation(format!("{kind} target {status}: {query:?}")).with_code(format!("target_{status}")),
        data: json!({ "status": status, "entityType": kind, "query": query, "candidates": cands_json(c) }),
    })
}

/// dws `incomplete`：候选集不完整，不能安全选择。
fn incomplete(kind: &str, query: &str, c: &[Candidate], cause: &str) -> Box<ResolveFail> {
    Box::new(ResolveFail {
        err: DtError::api(format!("目标解析候选集不完整，不能安全选择（{cause}）")).with_code("target_incomplete"),
        data: json!({ "status": "incomplete", "entityType": kind, "query": query, "candidates": cands_json(&dedupe(c.to_vec())) }),
    })
}

/// dws `invalidResponse`：响应结构未知，不能当作未找到。
fn invalid(kind: &str, query: &str, cause: &str) -> Box<ResolveFail> {
    Box::new(ResolveFail {
        err: DtError::api(format!("目标解析接口返回未知结构，不能把它当作未找到（{cause}）")).with_code("target_invalid_response"),
        data: json!({ "entityType": kind, "query": query }),
    })
}

fn from_err(e: DtError) -> Box<ResolveFail> {
    Box::new(ResolveFail { err: e, data: Value::Null })
}

/// dws `validID`。
fn valid_id(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty() && v.len() <= 512 && !v.contains(['/', '?', '#']) && v.chars().all(|c| c as u32 > 0x20 && c as u32 != 0x7f)
}

use crate::products::common::first_str as first_string;

/// dws `findObjectList`：按候选键找对象数组，可以穿过嵌套对象和 data / result / response 包装。
/// `Ok(None)` = 没找到集合；集合里有非对象项或字段类型不对返回错误。
fn find_object_list(data: &Value, keys: &[&str]) -> Result<Option<Vec<Map<String, Value>>>, String> {
    let Some(m) = data.as_object() else { return Ok(None) };
    let mut bad = Vec::new();
    for k in keys {
        let Some(v) = m.get(*k) else { continue };
        match v {
            Value::Array(a) => {
                let mut out = Vec::with_capacity(a.len());
                for (i, row) in a.iter().enumerate() {
                    match row.as_object() {
                        Some(o) => out.push(o.clone()),
                        None => return Err(format!("候选列表 {k}[{i}] 必须是对象")),
                    }
                }
                return Ok(Some(out));
            }
            Value::Object(_) => {
                if let Some(l) = find_object_list(v, keys)? {
                    return Ok(Some(l));
                }
            }
            _ => bad.push(k.to_string()),
        }
    }
    for env in ["data", "result", "response"] {
        if let Some(o) = m.get(env).filter(|x| x.is_object()) {
            if let Some(l) = find_object_list(o, keys)? {
                return Ok(Some(l));
            }
        }
    }
    if bad.is_empty() {
        Ok(None)
    } else {
        Err(format!("候选列表字段类型无效: {}", bad.join(",")))
    }
}

/// dws `Pagination`：(nextCursor, hasMore, hasMore 是否已知)。外层的 hasMore 优先。
fn pagination(data: &Value) -> (String, bool, bool) {
    let Some(m) = data.as_object() else { return (String::new(), false, false) };
    let mut cursor = first_string(m, &["nextCursor", "cursor"]);
    let (mut more, mut known) = match m.get("hasMore").and_then(Value::as_bool) {
        Some(b) => (b, true),
        None => (false, false),
    };
    for k in ["data", "result", "page", "pagination", "meta"] {
        if let Some(n) = m.get(k).filter(|x| x.is_object()) {
            let (c, mo, kn) = pagination(n);
            if cursor.is_empty() {
                cursor = c;
            }
            if !known && kn {
                more = mo;
                known = true;
            }
        }
    }
    (cursor, more, known)
}

fn dedupe(v: Vec<Candidate>) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    v.into_iter().filter(|c| !c.id.is_empty() && seen.insert(c.id.clone())).collect()
}

/// dws `selectCandidate`。
fn select(kind: &str, query: &str, c: Vec<Candidate>, fuzzy: bool) -> Resolved {
    let exact: Vec<Candidate> = c.iter().filter(|x| x.name.trim().to_lowercase() == query.to_lowercase()).cloned().collect();
    let (picked, match_type) = if exact.is_empty() && fuzzy {
        let needle = query.to_lowercase();
        (c.iter().filter(|x| x.name.to_lowercase().contains(&needle)).cloned().collect::<Vec<_>>(), "fuzzy")
    } else {
        (exact, "exact")
    };
    match picked.len() {
        0 => Err(resolution_err("not_found", kind, query, &c)),
        1 => Ok((picked.into_iter().next().unwrap(), match_type)),
        _ => Err(resolution_err("ambiguous", kind, query, &picked)),
    }
}

/// 把列表里的每项转成候选；缺 ID 或名称视为响应异常。
fn to_candidates(kind: &str, query: &str, tool: &str, items: &[Map<String, Value>], id_keys: &[&str], name_keys: &[&str]) -> Result<Vec<Candidate>, Box<ResolveFail>> {
    items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let (id, name) = (first_string(it, id_keys), first_string(it, name_keys));
            if id.is_empty() || name.is_empty() {
                Err(invalid(kind, query, &format!("{tool} 候选 {i} 缺少 ID 或名称")))
            } else {
                Ok(Candidate { id, name })
            }
        })
        .collect()
}

fn ok(tool: &str, data: Value) -> ApiResult {
    ApiResult { ok: true, data: Some(data), tool: Some(format!("{P}/{tool}")), ..Default::default() }
}

fn fail(tool: &str, f: ResolveFail) -> ApiResult {
    ApiResult {
        data: (!f.data.is_null()).then_some(f.data),
        tool: Some(format!("{P}/{tool}")),
        ..ApiResult::err(&f.err)
    }
}

/// dws `listTablesString`：字符串或数字 ID。
fn id_string(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

impl DingTalkBot {
    /// dws `ResolveBaseName`：`search_bases` 逐页读完（最多 50 页）后再选择。
    async fn ait_resolve_base(&self, name: &str, fuzzy: bool) -> Resolved {
        let q = name.trim();
        if q.is_empty() {
            return Err(from_err(DtError::validation("Base 名称不能为空")));
        }
        let mut all = Vec::new();
        let mut cursor = String::new();
        let mut seen = HashSet::new();
        for _ in 0..MAX_PAGES {
            let mut a = json!({ "query": q });
            if !cursor.is_empty() {
                a["cursor"] = json!(cursor);
            }
            let d = self.caller().call(P, "search_bases", a).await.map_err(from_err)?;
            let items = match find_object_list(&d, &["bases", "items", "list", "result", "records"]) {
                Err(e) => return Err(invalid("base", q, &e)),
                Ok(None) => return Err(invalid("base", q, "search_bases 响应缺少候选列表")),
                Ok(Some(l)) => l,
            };
            all.extend(to_candidates("base", q, "search_bases", &items, &["baseId", "base_id", "id"], &["baseName", "name", "title"])?);
            let (next, more, known) = pagination(&d);
            if known && !more {
                return select("base", q, dedupe(all), fuzzy);
            }
            if next.is_empty() {
                if known && more {
                    return Err(incomplete("base", q, &all, "search_bases 声明有后续页但没有 cursor"));
                }
                return select("base", q, dedupe(all), fuzzy);
            }
            if next == cursor || !seen.insert(next.clone()) {
                return Err(incomplete("base", q, &all, "search_bases cursor 停滞或成环"));
            }
            cursor = next;
        }
        Err(incomplete("base", q, &all, &format!("达到 {MAX_PAGES} 页安全上限")))
    }

    /// dws `ResolveTableName`：`get_tables` 一次返回全部数据表。
    async fn ait_resolve_table(&self, base_id: &str, name: &str, fuzzy: bool) -> Resolved {
        let (b, q) = (base_id.trim(), name.trim());
        if !valid_id(b) || q.is_empty() {
            return Err(from_err(DtError::validation("解析数据表名称需要合法 baseId 和非空名称")));
        }
        let d = self.caller().call(P, "get_tables", json!({ "baseId": b })).await.map_err(from_err)?;
        let items = match find_object_list(&d, &["tables", "items", "list", "result", "records"]) {
            Err(e) => return Err(invalid("table", q, &e)),
            Ok(None) => return Err(invalid("table", q, "get_tables 响应缺少 tables 列表")),
            Ok(Some(l)) => l,
        };
        let c = to_candidates("table", q, "get_tables", &items, &["tableId", "table_id", "id"], &["tableName", "name", "title"])?;
        select("table", q, dedupe(c), fuzzy)
    }

    /// 按名称解析唯一的 Base（dws `aitable +resolve-base`）。
    /// 返回 `{resolved: true, status, matchType: exact|fuzzy, baseId, name}`。只读。
    pub async fn aitable_resolve_base(&self, name: &str, fuzzy: bool) -> ApiResult {
        match self.ait_resolve_base(name, fuzzy).await {
            Ok((c, m)) => ok("search_bases", json!({ "resolved": true, "status": "resolved", "matchType": m, "baseId": c.id, "name": c.name })),
            Err(f) => fail("search_bases", *f),
        }
    }

    /// 在某个 Base 里按名称解析唯一的数据表（dws `aitable +resolve-table`）。
    /// 返回 `{resolved: true, status, matchType, tableId, name, base}`。只读。
    pub async fn aitable_resolve_table(&self, base_id: &str, name: &str, fuzzy: bool) -> ApiResult {
        match self.ait_resolve_table(base_id, name, fuzzy).await {
            Ok((c, m)) => ok(
                "get_tables",
                json!({ "resolved": true, "status": "resolved", "matchType": m, "tableId": c.id, "name": c.name, "base": base_id }),
            ),
            Err(f) => fail("get_tables", *f),
        }
    }

    /// 列出 Base 里的全部数据表（dws `aitable +list-tables`），投影成 `{tables: [{tableId, tableName}]}`。
    /// 识别不出列表时原样返回服务端响应（与 dws 相同）。只读。
    pub async fn aitable_list_tables(&self, base_id: &str) -> ApiResult {
        let b = base_id.trim();
        if b.is_empty() {
            return ApiResult::invalid("base_id 不能为空");
        }
        let mut r = self.read(P, "get_tables", json!({ "baseId": b })).await;
        let Some(d) = r.data.take() else { return r };
        let items = ["tables", "list", "items", "records", "data", "result"].iter().find_map(|k| match d.get(*k) {
            Some(Value::Array(a)) => Some(a.clone()),
            Some(o @ Value::Object(_)) => ["tables", "list", "items", "records"].iter().find_map(|k2| o.get(*k2).and_then(Value::as_array).cloned()),
            _ => None,
        });
        let rows: Vec<&Map<String, Value>> = items.iter().flatten().filter_map(Value::as_object).collect();
        r.data = Some(if rows.is_empty() {
            d
        } else {
            json!({ "tables": rows.iter().map(|t| json!({
                "tableId": (["tableId", "table_id", "id"].iter().find_map(|k| id_string(t.get(*k)))),
                "tableName": (["tableName", "table_name", "name", "title"].iter().find_map(|k| id_string(t.get(*k)))),
            })).collect::<Vec<_>>() })
        });
        r
    }

    /// 在指定数据表里按关键词全文查记录（dws `aitable +find-record`）；`query` 省略时返回前若干条。
    /// 原样返回 `query_records` 的响应。只读。
    pub async fn aitable_find_record(&self, base_id: &str, table_id: &str, query: Option<&str>) -> ApiResult {
        if base_id.trim().is_empty() || table_id.trim().is_empty() {
            return ApiResult::invalid("base_id 和 table_id 不能为空");
        }
        let mut a = json!({ "baseId": base_id.trim(), "tableId": table_id.trim() });
        if let Some(k) = query.map(str::trim).filter(|k| !k.is_empty()) {
            a["keyword"] = json!(k);
        }
        self.read(P, "query_records", a).await
    }

    /// 批量获取记录分享链接（dws `aitable +record-share-links`）：去重后每 20 条一批调用
    /// `aitable-helper/get_record_share_url`，合并成 `{base, table, total, batches, items: [{recordId, shareUrl}], errors?}`。
    /// 某一批失败记在 `errors` 里，不影响其他批；有失败批次时 `ok=false`。只读。
    pub async fn aitable_record_share_links(
        &self,
        base_id: &str,
        table_id: &str,
        record_ids: impl StrList,
        view_id: Option<&str>,
    ) -> ApiResult {
        let tool = "aitable-helper/get_record_share_url";
        let mut seen = HashSet::new();
        let ids: Vec<String> = record_ids
            .into_vec()
            .iter()
            .flat_map(|s| s.split(',').map(|x| x.trim().to_string()).collect::<Vec<_>>())
            .filter(|s| !s.is_empty() && seen.insert(s.clone()))
            .collect();
        if ids.is_empty() {
            return ApiResult::invalid("record_ids 去重后为空");
        }
        if base_id.trim().is_empty() || table_id.trim().is_empty() {
            return ApiResult::invalid("base_id 和 table_id 不能为空");
        }
        let mut items = Vec::new();
        let mut errors = Vec::new();
        for chunk in ids.chunks(SHARE_BATCH) {
            let mut a = json!({ "baseId": base_id.trim(), "tableId": table_id.trim(), "recordIds": chunk });
            if let Some(v) = view_id.map(str::trim).filter(|v| !v.is_empty()) {
                a["viewId"] = json!(v);
            }
            match self.caller().call("aitable-helper", "get_record_share_url", a).await {
                Ok(d) => {
                    let list = d
                        .get("items")
                        .and_then(Value::as_array)
                        .filter(|l| !l.is_empty())
                        .or_else(|| d.get("data").and_then(|x| x.get("items")).and_then(Value::as_array));
                    for m in list.into_iter().flatten().filter_map(Value::as_object) {
                        items.push(json!({
                            "recordId": first_string(m, &["recordId", "record_id", "id"]),
                            "shareUrl": (["shareUrl", "share_url", "url"].iter().find_map(|k| m.get(*k)).cloned().unwrap_or(Value::Null)),
                        }));
                    }
                }
                Err(e) => errors.push(json!({ "recordIds": chunk, "error": e.to_string() })),
            }
        }
        let mut out = json!({
            "base": base_id.trim(), "table": table_id.trim(), "total": ids.len(),
            "batches": ids.len().div_ceil(SHARE_BATCH), "items": items,
        });
        let failed = errors.len();
        if failed > 0 {
            out["errors"] = Value::Array(errors);
        }
        ApiResult {
            ok: failed == 0,
            error: (failed > 0).then(|| format!("{failed} 批获取失败，见 data.errors")),
            data: Some(out),
            tool: Some(tool.into()),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(id: &str, name: &str) -> Candidate {
        Candidate { id: id.into(), name: name.into() }
    }

    #[test]
    fn select_rules() {
        let all = vec![c("1", "项目管理"), c("2", "项目管理-归档"), c("3", "PROJECT")];
        assert_eq!(select("base", "项目管理", all.clone(), false).ok().unwrap(), (c("1", "项目管理"), "exact"));
        assert_eq!(select("base", "project", all.clone(), false).ok().unwrap().0.id, "3", "精确匹配忽略大小写");
        assert_eq!(select("base", "归档", all.clone(), false).err().unwrap().err.code.as_deref(), Some("target_not_found"));
        assert_eq!(select("base", "归档", all.clone(), true).ok().unwrap(), (c("2", "项目管理-归档"), "fuzzy"));
        assert_eq!(select("base", "项目", all, true).err().unwrap().err.code.as_deref(), Some("target_ambiguous"));
    }

    #[test]
    fn object_list_and_pagination() {
        let d = json!({ "result": { "bases": [{ "baseId": "b" }], "hasMore": true, "nextCursor": "n" } });
        assert_eq!(find_object_list(&d, &["bases"]).unwrap().unwrap().len(), 1);
        assert_eq!(pagination(&d), ("n".into(), true, true));
        assert!(find_object_list(&json!({ "bases": [1] }), &["bases"]).is_err());
        assert!(find_object_list(&json!({ "bases": "x" }), &["bases"]).is_err());
        assert!(find_object_list(&json!({ "other": [] }), &["bases"]).unwrap().is_none());
        assert!(!pagination(&json!({ "hasMore": false, "data": { "hasMore": true } })).1, "外层优先");
        assert!(!valid_id("a/b") && valid_id("base_1"));
    }
}
