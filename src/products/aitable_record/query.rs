//! 记录查询与统计：`+record-query`（有界分页、按 ID 分片、视图转换、NDJSON 导出）、`record query / ids /
//! stats / group-stats / query-empty / history-list / share-url`、`+data-query`、`+read-batch`、`psql`
//! （dws `record_query_all.go` / `record_query_scan.go` / `record_query_fallback.go` / `parity_export.go` /
//! `parity_stats.go` / `read_batch.go` / `helpers/aitable.go` / `aitable_record_view.go` / `aitable_psql.go`）。

use std::io::Write;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::common::*;
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{files, DtError, DtResult, ErrorKind};

/* ================================================================== */
/* 记录筛选（dws aitableprotocol.ParseRecordFilters）                   */
/* ================================================================== */

const FILTER_OPS: &[&str] = &[
    "eq",
    "ne",
    "gt",
    "lt",
    "gte",
    "lte",
    "contain",
    "exclusive",
    "exist",
    "un_exist",
    "any_of",
    "all_of",
    "none_of",
    "date_eq",
    "before",
    "after",
    "not_before",
    "not_after",
];
const FILTER_OPS_TEXT: &str = "eq, ne, gt, lt, gte, lte, contain, exclusive, exist, un_exist, any_of, all_of, none_of, date_eq, before, after, not_before, not_after";
const DATE_OPS: &[&str] = &["date_eq", "before", "after", "not_before", "not_after"];

/// 校验并规范化记录筛选（两种写法：`operands` 或 `fieldId`/`value` 简写），根必须是 and/or。
pub(crate) fn parse_record_filters(v: &Value) -> DtResult<Value> {
    normalize_filter(v, "filters", true).map_err(verr)
}

fn normalize_filter(v: &Value, path: &str, root: bool) -> Result<Value, String> {
    let Some(f) = v.as_object() else {
        return Err(format!("{path} must be a JSON object"));
    };
    for k in f.keys() {
        if !["operator", "operands", "fieldId", "value"].contains(&k.as_str()) {
            return Err(format!(
                "{path}.{k} is not a supported filter property; refusing to discard a selector"
            ));
        }
    }
    let op = match f.get("operator") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_lowercase(),
        _ => return Err(format!("{path}.operator must be a non-empty string")),
    };
    if f.contains_key("value") && (!f.contains_key("fieldId") || op == "and" || op == "or") {
        return Err(format!(
            "{path}.value is only valid with a comparison fieldId; do not mix the two filter formats"
        ));
    }
    if root && op != "and" && op != "or" {
        return Err(format!(
            "{path}.operator at root must be and/or, got {op:?}"
        ));
    }
    let operands = f.get("operands").and_then(Value::as_array);
    if op == "and" || op == "or" {
        if f.contains_key("fieldId") {
            return Err(format!(
                "{path}: logical operator {op} cannot contain fieldId"
            ));
        }
        let Some(list) = operands.filter(|l| !l.is_empty()) else {
            return Err(format!(
                "{path}.operands requires a non-empty array of conditions"
            ));
        };
        let mut children = Vec::with_capacity(list.len());
        for (i, o) in list.iter().enumerate() {
            children.push(normalize_filter(
                o,
                &format!("{path}.operands[{i}]"),
                false,
            )?);
        }
        return Ok(json!({ "operator": op, "operands": children }));
    }
    if !FILTER_OPS.contains(&op.as_str()) {
        return Err(format!(
            "{path}.operator: unsupported filter operator {op:?}; supported operators: {FILTER_OPS_TEXT}"
        ));
    }
    let mut ops: Vec<Value> = operands.cloned().unwrap_or_default();
    if let Some(field) = f.get("fieldId") {
        if f.contains_key("operands") {
            return Err(format!("{path}: do not mix fieldId/value with operands"));
        }
        ops = vec![field.clone()];
        if let Some(v) = f.get("value") {
            ops.push(v.clone());
        }
    }
    let want = if op == "exist" || op == "un_exist" {
        1
    } else {
        2
    };
    if ops.len() != want {
        return Err(format!(
            "{path}.operands: operator {op} requires exactly {want} operands, starting with fieldId"
        ));
    }
    match &ops[0] {
        Value::String(s) if !s.trim().is_empty() => {}
        _ => return Err(format!("{path}.operands[0] must be a non-empty fieldId")),
    }
    if DATE_OPS.contains(&op.as_str()) {
        let okv = match &ops[1] {
            Value::String(s) => !s.trim().is_empty(),
            Value::Number(n) => n
                .as_f64()
                .is_some_and(|f| f.is_finite() && f.fract() == 0.0),
            _ => false,
        };
        if !okv {
            return Err(format!("{path}: record query operator {op} requires a date/RFC3339 string or Unix-millisecond JSON number; relative/exact objects belong to view update filter"));
        }
    }
    Ok(json!({ "operator": op, "operands": ops }))
}

/* ================================================================== */
/* 视图 → 查询范围（dws AITableQueryWithView）                          */
/* ================================================================== */

fn view_err(msg: &str) -> DtError {
    verr(msg).with_code("aitable_view_query_unsupported")
}

/// 读取准确视图的 filter / sort 并编译进 `query_records` 参数；`restrict` 时与显式筛选取交集（写入用）。
pub(crate) async fn query_with_view(
    bot: &DingTalkBot,
    params: &Obj,
    view_id: &str,
    restrict: bool,
) -> DtResult<Obj> {
    if view_id.trim().is_empty() {
        return Err(view_err("--view-id 不能为空"));
    }
    if params.contains_key("recordIds") {
        return Err(view_err(
            "--record-ids 与 --view-id 不能组合；按 ID 查询会忽略服务端筛选",
        ));
    }
    let raw = call(
        bot,
        P,
        "get_views",
        json!({ "baseId": params.get("baseId"), "tableId": params.get("tableId"), "viewIds": [view_id] }),
    )
    .await?;
    let mut body = raw
        .as_object()
        .cloned()
        .ok_or_else(|| view_err("get_views 返回非对象"))?;
    for _ in 0..8 {
        if body.contains_key("views") {
            break;
        }
        let next = body
            .get("data")
            .and_then(Value::as_object)
            .or_else(|| body.get("result").and_then(Value::as_object))
            .cloned();
        match next {
            Some(n) => body = n,
            None => break,
        }
    }
    let views = body
        .get("views")
        .and_then(Value::as_array)
        .ok_or_else(|| view_err("get_views 未返回明确视图列表"))?;
    let mut selected: Option<Obj> = None;
    for v in views {
        let m = v
            .as_object()
            .ok_or_else(|| view_err("get_views 包含非对象项"))?;
        let id = match m.get("viewId") {
            Some(Value::String(s)) if !s.is_empty() => s.as_str(),
            _ => return Err(view_err("get_views 项缺少 viewId")),
        };
        if id != view_id {
            continue;
        }
        if selected.is_some() {
            return Err(view_err("get_views 重复返回目标 viewId"));
        }
        selected = Some(m.clone());
    }
    let sel = selected.ok_or_else(|| view_err("get_views 未返回请求的准确 viewId"))?;
    for k in ["baseId", "tableId"] {
        if let Some(v) = sel.get(k) {
            if Some(v) != params.get(k) {
                return Err(view_err(&format!("视图所属 {k} 与请求不一致")));
            }
        }
    }
    match sel
        .get("viewType")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "Grid" | "Kanban" | "Gantt" | "Calendar" | "Gallery" => {}
        _ => {
            return Err(view_err(
                "该视图类型不能安全转换为记录查询范围；请明确提供记录筛选条件而不传 view-id",
            ))
        }
    }
    let mut out: Obj = params
        .iter()
        .filter(|(k, _)| k.as_str() != "viewId")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if restrict || !out.contains_key("filters") {
        let f = sel
            .get("filter")
            .ok_or_else(|| view_err("视图缺少 filter，无法证明查询范围"))?;
        let vf = compile_view_filter(f)?;
        match (&vf, out.get("filters").filter(|v| !v.is_null())) {
            (Some(vf), Some(existing)) if restrict => {
                let ex = existing
                    .as_object()
                    .ok_or_else(|| view_err("记录 filters 类型非法"))?;
                let is_and = |v: Option<&Value>| {
                    v.and_then(Value::as_str)
                        .is_some_and(|s| s.eq_ignore_ascii_case("and"))
                };
                if !is_and(vf.get("operator")) || !is_and(ex.get("operator")) {
                    return Err(view_err(
                        "带 OR 的视图与额外筛选不能无损合并；请先创建只含目标条件的视图",
                    ));
                }
                let (Some(l), Some(r)) = (
                    vf.get("operands").and_then(Value::as_array),
                    ex.get("operands").and_then(Value::as_array),
                ) else {
                    return Err(view_err("筛选 operands 类型非法"));
                };
                let mut ops = l.clone();
                ops.extend(r.iter().cloned());
                out.insert(
                    "filters".into(),
                    json!({ "operator": "and", "operands": ops }),
                );
            }
            (Some(vf), _) => {
                out.insert("filters".into(), Value::Object(vf.clone()));
            }
            _ => {}
        }
    }
    if !out.contains_key("sort") && !restrict {
        let s = sel
            .get("sort")
            .ok_or_else(|| view_err("视图缺少 sort，不能推断排序"))?;
        let sort = compile_view_sort(s)?;
        if !sort.is_empty() {
            out.insert("sort".into(), Value::Array(sort));
        }
    }
    Ok(out)
}

fn compile_view_filter(raw: &Value) -> DtResult<Option<Obj>> {
    let mut raw = raw.clone();
    if let Value::Array(list) = &raw {
        if list.is_empty() {
            return Ok(None);
        }
        let single_logic = list.len() == 1
            && list[0]
                .get("operator")
                .and_then(Value::as_str)
                .is_some_and(|o| o == "and" || o == "or");
        raw = if single_logic {
            list[0].clone()
        } else {
            json!({ "operator": "and", "operands": list })
        };
    }
    let root = raw
        .as_object()
        .ok_or_else(|| view_err("视图 filter 不是对象或数组"))?;
    let op = root
        .get("operator")
        .and_then(Value::as_str)
        .map(str::to_lowercase)
        .filter(|o| o == "and" || o == "or")
        .ok_or_else(|| view_err("视图 filter 根只支持 and/or"))?;
    let operands = root
        .get("operands")
        .and_then(Value::as_array)
        .ok_or_else(|| view_err("视图 filter 缺少 operands 数组"))?;
    if operands.is_empty() {
        return Ok(None);
    }
    let mut children = Vec::new();
    for v in operands {
        let leaf = v
            .as_object()
            .ok_or_else(|| view_err("视图 filter 子项不是对象"))?;
        let operator = leaf
            .get("operator")
            .and_then(Value::as_str)
            .map(str::to_lowercase)
            .unwrap_or_default();
        if !FILTER_OPS.contains(&operator.as_str()) {
            return Err(view_err(&format!("不支持转换视图操作符 {operator}")));
        }
        let n = if operator == "exist" || operator == "un_exist" {
            1
        } else {
            2
        };
        let mut values = match leaf.get("operands").and_then(Value::as_array) {
            Some(v) if v.len() == n => v.clone(),
            _ => return Err(view_err("视图条件操作数不完整")),
        };
        match &values[0] {
            Value::String(s) if !s.trim().is_empty() => {}
            _ => return Err(view_err("视图条件缺少字段 ID")),
        }
        if n == 2 && DATE_OPS.contains(&operator.as_str()) {
            if let Some(scheme) = values[1].as_object() {
                let ts = scheme.get("timestamp").filter(|t| t.is_number()).cloned();
                match ts {
                    Some(t) if scheme.get("type") == Some(&json!("exact")) => values[1] = t,
                    _ => return Err(view_err("相对日期视图暂不能无损转换为记录查询")),
                }
            }
        }
        children.push(json!({ "operator": operator, "operands": values }));
    }
    Ok(Some(obj(json!({ "operator": op, "operands": children }))))
}

fn compile_view_sort(raw: &Value) -> DtResult<Vec<Value>> {
    let list = raw
        .as_array()
        .ok_or_else(|| view_err("视图 sort 不是数组"))?;
    let mut out = Vec::new();
    for v in list {
        let m = v
            .as_object()
            .ok_or_else(|| view_err("视图 sort 子项不是对象"))?;
        let id = match m.get("fieldId") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => return Err(view_err("视图排序缺少字段 ID")),
        };
        let mut dir = "ASC".to_string();
        if let Some(d) = m.get("direction") {
            dir = d
                .as_str()
                .ok_or_else(|| view_err("视图排序方向非法"))?
                .to_uppercase();
        } else if let Some(d) = m.get("desc") {
            if d.as_bool()
                .ok_or_else(|| view_err("视图排序 desc 不是布尔值"))?
            {
                dir = "DESC".into();
            }
        }
        if dir != "ASC" && dir != "DESC" {
            return Err(view_err("视图排序方向只支持 ASC/DESC"));
        }
        out.push(json!({ "fieldId": id, "direction": dir }));
    }
    Ok(out)
}

/* ================================================================== */
/* 分页读取引擎                                                         */
/* ================================================================== */

/// 读取策略：页大小与是否启用普通扫描的空页校验 / 小页回退。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Policy {
    pub page_size: usize,
    pub scan: bool,
}

impl Policy {
    /// 按 ID 读取、写后核验与复合命令共用的 20 条策略。
    pub const EXACT: Policy = Policy {
        page_size: SERVICE_PAGE,
        scan: false,
    };
    const SCAN: Policy = Policy {
        page_size: SCAN_PAGE,
        scan: true,
    };
    const SMALL_SCAN: Policy = Policy {
        page_size: SERVICE_PAGE,
        scan: true,
    };
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Window {
    pub records: Vec<Obj>,
    pub has_more: bool,
    pub next_cursor: String,
    pub pages: usize,
    pub total: Option<Value>,
}

const AMBIGUOUS_EMPTY: &str = "record_query_ambiguous_empty";
const LARGE_PAGE_TIMEOUT: &str = "record_query_large_page_timeout";

async fn call_page(bot: &DingTalkBot, req: &Obj, policy: Policy) -> DtResult<Value> {
    let size = req.get("limit").and_then(Value::as_u64).unwrap_or(0) as usize;
    match call(bot, P, "query_records", Value::Object(req.clone())).await {
        Err(e)
            if policy.scan
                && size > SERVICE_PAGE
                && e.kind == ErrorKind::Network
                && e.code.is_none() =>
        {
            Err(e.with_code(LARGE_PAGE_TIMEOUT))
        }
        r => r,
    }
}

fn needs_small_page(e: &DtError) -> bool {
    matches!(
        e.code.as_deref(),
        Some(AMBIGUOUS_EMPTY | LARGE_PAGE_TIMEOUT | "tools_call_response_too_large")
    )
}

fn inconsistent_empty(msg: &str) -> DtError {
    rerr(
        "record_query_inconsistent_empty_response",
        format!("query_records: {msg}（请丢弃已累计结果）"),
    )
}

fn empty_count(raw: &Value) -> DtResult<i64> {
    let n = match raw {
        Value::Number(_) => int64(raw),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    };
    n.filter(|n| *n >= 0)
        .ok_or_else(|| inconsistent_empty("empty response has an invalid totalCount"))
}

fn empty_metadata(data: &Value) -> DtResult<Option<i64>> {
    let Some(m) = data.as_object() else {
        return Ok(None);
    };
    for k in ["hasMore", "nextCursor", "next_cursor", "cursor"] {
        if let Some(v) = m.get(k).filter(|v| !v.is_null()) {
            let valid = if k == "hasMore" {
                v.is_boolean()
            } else {
                v.is_string()
            };
            if !valid {
                return Err(inconsistent_empty(
                    "empty response has invalid pagination metadata",
                ));
            }
        }
    }
    let mut total = match m.get("totalCount").filter(|v| !v.is_null()) {
        Some(t) => Some(empty_count(t)?),
        None => None,
    };
    for k in ["data", "result", "pagination", "page"] {
        if let Some(n) = m.get(k).filter(|v| v.is_object()) {
            if let Some(c) = empty_metadata(n)? {
                if total.is_some_and(|t| t != c) {
                    return Err(inconsistent_empty(
                        "empty response has conflicting totalCount values",
                    ));
                }
                total = Some(c);
            }
        }
    }
    Ok(total)
}

struct ReadState<'a> {
    query: &'a Obj,
    fetched: usize,
    total: Option<Value>,
    page_size: usize,
}

/// 普通扫描的空页一致性校验；大页的旧式空对象没有充分证据时要求 20 条小页重查。
fn validate_empty_page(
    policy: Policy,
    data: &Value,
    records: Option<&Vec<Obj>>,
    st: &ReadState,
) -> DtResult<()> {
    if !policy.scan || records.is_some_and(|r| !r.is_empty()) {
        return Ok(());
    }
    let legacy = explicit_empty_record_query(data);
    if records.is_none() && !legacy {
        return Ok(());
    }
    let mut total = empty_metadata(data)?;
    if total.is_none() {
        if let Some(t) = st.total.as_ref().filter(|t| !t.is_null()) {
            total = Some(empty_count(t)?);
        }
    }
    let has_more = response_has_more(data);
    let cursor = response_cursor(data);
    if legacy && (has_more || !cursor.is_empty()) {
        return Err(inconsistent_empty(
            "legacy empty response advertises more data",
        ));
    }
    if !has_more && !cursor.is_empty() {
        return Err(inconsistent_empty(
            "empty response has unsupported continuation metadata",
        ));
    }
    let from_first = st
        .query
        .get("cursor")
        .and_then(Value::as_str)
        .is_none_or(|c| c.trim().is_empty());
    let mut verified_zero = false;
    if let Some(t) = total {
        if !has_more && from_first && t != st.fetched as i64 {
            return Err(inconsistent_empty(
                "empty terminal response contradicts totalCount",
            ));
        }
        verified_zero = from_first && st.fetched == 0 && t == 0;
    }
    if legacy && st.page_size > SERVICE_PAGE && !verified_zero {
        return Err(rerr(
            AMBIGUOUS_EMPTY,
            "query_records legacy empty response requires a small-page verification",
        ));
    }
    Ok(())
}

/// 读取至多 `limit` 条（dws `queryRecordWindowWithPolicy`）：游标环、重复 ID、空页无进展都明确失败。
pub(crate) async fn query_window(
    bot: &DingTalkBot,
    params: &Obj,
    limit: usize,
    policy: Policy,
) -> DtResult<Window> {
    if limit == 0 {
        return Err(verr("record query limit must be positive, got 0"));
    }
    let mut req = params.clone();
    let mut cursor = req
        .get("cursor")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut seen: Vec<String> = Vec::new();
    if !cursor.is_empty() {
        seen.push(cursor.clone());
    }
    let mut w = Window::default();
    let mut empty_pages = 0;
    let mut seen_ids: std::collections::HashSet<String> = Default::default();
    while w.records.len() < limit {
        let size = policy.page_size.min(limit - w.records.len());
        req.insert("limit".into(), json!(size));
        if cursor.is_empty() {
            req.remove("cursor");
        } else {
            req.insert("cursor".into(), json!(cursor));
        }
        let data = call_page(bot, &req, policy).await?;
        let guard = response_guard_cursor(&data);
        if !guard.is_empty() {
            return Err(guard_cursor_error(&guard));
        }
        if w.total.is_none() {
            w.total = response_total_count(&data);
        }
        let records = find_records(&data);
        validate_empty_page(
            policy,
            &data,
            records.as_ref(),
            &ReadState {
                query: params,
                fetched: w.records.len(),
                total: w.total.clone(),
                page_size: size,
            },
        )?;
        let Some(records) = records else {
            if explicit_empty_record_query(&data) {
                w.pages += 1;
                w.has_more = false;
                w.next_cursor.clear();
                return Ok(w);
            }
            return Err(rerr(
                "missing_records",
                format!(
                    "query_records page {} is missing the records collection",
                    w.pages + 1
                ),
            ));
        };
        for r in &records {
            let id = record_id(r);
            if id.is_empty() {
                return Err(rerr(
                    "missing_record_id",
                    "query_records result is missing recordId",
                ));
            }
            if !seen_ids.insert(id) {
                return Err(rerr("duplicate_record_id", "query_records returned duplicate recordId across pages; completeness cannot be established"));
            }
        }
        let n = records.len();
        w.records.extend(records);
        w.pages += 1;
        if !response_has_more(&data) {
            w.has_more = false;
            w.next_cursor.clear();
            return Ok(w);
        }
        if n == 0 {
            empty_pages += 1;
            if empty_pages >= 3 {
                return Err(rerr(
                    "pagination_no_progress",
                    format!("query_records made no progress for {empty_pages} consecutive pages"),
                ));
            }
        } else {
            empty_pages = 0;
        }
        let next = response_cursor(&data);
        if next.is_empty() {
            return Err(rerr(
                "missing_next_cursor",
                format!(
                    "query_records page {} reports more data but no next cursor",
                    w.pages
                ),
            ));
        }
        if seen.contains(&next) {
            return Err(rerr(
                "cursor_cycle",
                format!("query_records cursor cycle detected at {next:?}"),
            ));
        }
        seen.push(next.clone());
        cursor = next.clone();
        w.has_more = true;
        w.next_cursor = next;
    }
    Ok(w)
}

/// 完整读取（dws `queryAllRecordsWithPolicy`）；超过 `max` 条明确失败（`max=0` 不限）。
pub(crate) async fn query_all(
    bot: &DingTalkBot,
    params: &Obj,
    max: usize,
    policy: Policy,
) -> DtResult<Vec<Obj>> {
    let mut all: Vec<Obj> = Vec::new();
    let mut cursor = params
        .get("cursor")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut seen: Vec<String> = Vec::new();
    if !cursor.is_empty() {
        seen.push(cursor.clone());
    }
    let mut empty_pages = 0;
    let mut seen_ids: std::collections::HashSet<String> = Default::default();
    let mut total: Option<Value> = None;
    let mut page = 0usize;
    loop {
        let mut req = params.clone();
        let mut size = policy.page_size;
        if let Some(l) = params.get("limit").and_then(Value::as_u64) {
            if l > 0 && (l as usize) < size {
                size = l as usize;
            }
        }
        req.insert("limit".into(), json!(size));
        if !cursor.is_empty() {
            req.insert("cursor".into(), json!(cursor));
        }
        let data = call_page(bot, &req, policy).await?;
        let guard = response_guard_cursor(&data);
        if !guard.is_empty() {
            return Err(guard_cursor_error(&guard));
        }
        let records = find_records(&data);
        if total.is_none() {
            total = response_total_count(&data);
        }
        validate_empty_page(
            policy,
            &data,
            records.as_ref(),
            &ReadState {
                query: params,
                fetched: all.len(),
                total: total.clone(),
                page_size: size,
            },
        )?;
        let Some(records) = records else {
            if explicit_empty_record_query(&data) {
                return Ok(all);
            }
            return Err(rerr(
                "missing_records",
                format!(
                    "query_records page {} is missing the records collection",
                    page + 1
                ),
            ));
        };
        for r in &records {
            let id = record_id(r);
            if id.is_empty() {
                return Err(rerr(
                    "missing_record_id",
                    format!("query_records page {} is missing recordId", page + 1),
                ));
            }
            if !seen_ids.insert(id) {
                return Err(rerr("duplicate_record_id", format!("query_records page {} repeats a recordId from an earlier page; completeness cannot be established", page + 1)));
            }
        }
        let n = records.len();
        all.extend(records);
        if max > 0 && all.len() > max {
            return Err(rerr(
                "max_records_exceeded",
                format!("query matched more than the allowed {max} records"),
            ));
        }
        if !response_has_more(&data) {
            return Ok(all);
        }
        if n == 0 {
            empty_pages += 1;
            if empty_pages >= 3 {
                return Err(rerr(
                    "pagination_no_progress",
                    "query_records made no progress across empty pages",
                ));
            }
        } else {
            empty_pages = 0;
        }
        let next = response_cursor(&data);
        if next.is_empty() {
            return Err(rerr(
                "missing_next_cursor",
                format!(
                    "query_records page {} reports more data but no next cursor",
                    page + 1
                ),
            ));
        }
        if seen.contains(&next) || next == cursor {
            return Err(rerr(
                "cursor_cycle",
                format!("query_records cursor cycle detected at {next:?}"),
            ));
        }
        seen.push(next.clone());
        cursor = next;
        if page >= 9999 {
            return Err(rerr(
                "page_limit",
                "query_records exceeded the 10000-page safety bound",
            ));
        }
        page += 1;
    }
}

/// 普通扫描（100 条页）；大页超时 / 旧式空对象时从原游标重新以 20 条页读一次，不合并两次结果。
async fn query_window_scan(bot: &DingTalkBot, params: &Obj, limit: usize) -> DtResult<Window> {
    match query_window(bot, params, limit, Policy::SCAN).await {
        Err(e) if needs_small_page(&e) => {
            query_window(bot, params, limit, Policy::SMALL_SCAN).await
        }
        r => r,
    }
}

async fn query_all_scan(bot: &DingTalkBot, params: &Obj, max: usize) -> DtResult<Vec<Obj>> {
    match query_all(bot, params, max, Policy::SCAN).await {
        Err(e) if needs_small_page(&e) => query_all(bot, params, max, Policy::SMALL_SCAN).await,
        r => r,
    }
}

/// 精确 ID 结果只能包含所请求的 ID 且不重复；返回是否完整。
pub(crate) fn validate_exact(records: &[Obj], wanted: &[String]) -> DtResult<bool> {
    let mut seen: Vec<String> = Vec::new();
    for (i, r) in records.iter().enumerate() {
        let id = record_id(r);
        if id.is_empty() {
            return Err(rerr(
                "missing_record_id",
                format!("query_records exact-ID result {i} is missing recordId"),
            ));
        }
        if !wanted.contains(&id) {
            return Err(rerr(
                "unexpected_record_id",
                format!("query_records exact-ID result contains unexpected recordId {id:?}"),
            ));
        }
        if seen.contains(&id) {
            return Err(rerr(
                "duplicate_record_id",
                format!("query_records exact-ID result contains duplicate recordId {id:?}"),
            ));
        }
        seen.push(id);
    }
    let mut uniq = wanted.to_vec();
    uniq.sort();
    uniq.dedup();
    Ok(seen.len() == uniq.len())
}

/// 按 ID 分片（每片 20 条或更小的 limit）读取，并逐片校验（dws `queryRecordsByIDParams`）。
pub(crate) async fn query_by_ids(
    bot: &DingTalkBot,
    params: &Obj,
    ids: &[String],
) -> DtResult<Vec<Obj>> {
    let mut chunk = SERVICE_PAGE;
    if let Some(l) = params.get("limit").and_then(Value::as_u64) {
        if l > 0 && (l as usize) < chunk {
            chunk = l as usize;
        }
    }
    // 各块互不依赖：有界并发，按块顺序校验与合并；第一个失败的块决定返回的错误（与串行一致）
    let parts: Vec<&[String]> = ids.chunks(chunk).collect();
    let mut windows = futures_util::StreamExt::buffered(
        futures_util::stream::iter(parts.iter().map(|part| {
            let mut req = params.clone();
            req.insert("recordIds".into(), json!(part));
            req.remove("cursor");
            async move { query_window(bot, &req, part.len(), Policy::EXACT).await }
        })),
        QUERY_CHUNK_CONCURRENCY,
    );
    let mut out = Vec::with_capacity(ids.len());
    for part in &parts {
        let Some(w) = futures_util::StreamExt::next(&mut windows).await else {
            break;
        };
        let w = w?;
        validate_exact(&w.records, part)?;
        out.extend(w.records);
    }
    Ok(out)
}

pub(crate) async fn query_records_by_ids(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    ids: &[String],
) -> DtResult<Vec<Obj>> {
    query_by_ids(bot, &obj(json!({ "baseId": base, "tableId": table })), ids).await
}

/// 按 ID 分块查询时同时在途的块数。
const QUERY_CHUNK_CONCURRENCY: usize = 4;

/// 删除核验：返回仍存在的记录（不要求完整）。
pub(crate) async fn query_remaining(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    ids: &[String],
) -> DtResult<Vec<Obj>> {
    let mut windows = futures_util::StreamExt::buffered(
        futures_util::stream::iter(ids.chunks(SERVICE_PAGE).map(|part| async move {
            query_window(
                bot,
                &obj(json!({ "baseId": base, "tableId": table, "recordIds": part })),
                part.len(),
                Policy::EXACT,
            )
            .await
        })),
        QUERY_CHUNK_CONCURRENCY,
    );
    let mut out = Vec::new();
    while let Some(w) = futures_util::StreamExt::next(&mut windows).await {
        out.extend(w?.records);
    }
    Ok(out)
}

/// 读取字段目录（`get_fields`）。
pub(crate) async fn load_fields(bot: &DingTalkBot, base: &str, table: &str) -> DtResult<Vec<Obj>> {
    let data = call(
        bot,
        P,
        "get_fields",
        json!({ "baseId": base, "tableId": table }),
    )
    .await?;
    find_named_list(&data, &["fields", "fieldList"]).ok_or_else(|| {
        rerr(
            "target_invalid_response",
            "get_fields is missing the column catalog",
        )
    })
}

/* ================================================================== */
/* +record-query                                                       */
/* ================================================================== */

/// `+record-query` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableRecordQueryStrictOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 准确记录 ID（去重排序，最多 100）；与 view_id 互斥
    pub record_ids: Option<Vec<String>>,
    /// 返回字段 ID（来自 field get，不要传中文名）
    pub field_ids: Option<Vec<String>>,
    /// 记录筛选 JSON（根为 and/or；子条件支持 operands 或 fieldId/value 简写）
    pub filters: Option<Value>,
    /// 排序 JSON 数组 `[{"fieldId":..,"direction":"asc|desc"}]`
    pub sort: Option<Value>,
    /// 全文关键词（→ keyword）
    pub query: Option<String>,
    /// 单次最大记录数，1-100，默认 100；all 时为每页大小
    pub limit: Option<i64>,
    /// 准确视图 ID：读取其筛选 / 排序，显式 filters / sort 覆盖
    pub view_id: Option<String>,
    /// 完整结果写成 NDJSON（工作目录内相对路径，不覆盖；必须 all）
    pub export_output: Option<String>,
    /// 有界读取全部匹配记录
    pub all: bool,
    /// all 最多记录数，1-10000，默认 10000
    pub max_records: Option<i64>,
    /// 续页游标（只能原样使用上一页 nextCursor）；与 all 互斥
    pub cursor: Option<String>,
}

/// `record query` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableRecordQueryOptions {
    pub base_id: String,
    pub table_id: String,
    /// 按 ID 取（最多 100；忽略 filters / sort）
    pub record_ids: Option<Vec<String>>,
    /// 限制返回字段（公式 / 引用 / 关联字段需显式指定）
    pub field_ids: Option<Vec<String>>,
    /// 记录筛选 JSON
    pub filters: Option<Value>,
    /// 排序 JSON 数组；`order` 自动转为 `direction`
    pub sort: Option<Value>,
    /// 全文关键词
    pub query: Option<String>,
    /// 每页数量（> 0 时传）
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    /// 视图 ID：转换为 filters / sort，不透传
    pub view_id: Option<String>,
    /// 自动翻页合并所有页
    pub all: bool,
    /// all 最多页数，默认 50，0 = 不限
    pub page_limit: Option<i64>,
}

fn opt_list(m: &mut Obj, key: &str, v: &Option<Vec<String>>) {
    if let Some(l) = v {
        m.insert(key.into(), json!(trim_non_empty(l)));
    }
}

impl DingTalkBot {
    /// 查询单表记录（dws `aitable +record-query`）：默认一页（大页 100，失败时回退 20），`all` 在
    /// `max_records` 内完整读取，按 ID 查询按 20 条分片并报告缺失 / 未查询 ID；`export_output` 输出 NDJSON
    /// 及行数、SHA256、列信息。
    pub async fn aitable_record_query_strict(
        &self,
        o: AitableRecordQueryStrictOptions,
    ) -> ApiResult {
        const T: &str = "query_records";
        match self.aitable_rec_record_query_strict_inner(o).await {
            Ok(v) => ok(P, T, v),
            Err(e) => fail(P, T, e),
        }
    }

    async fn aitable_rec_record_query_strict_inner(
        &self,
        o: AitableRecordQueryStrictOptions,
    ) -> DtResult<Value> {
        let base = required(&o.base_id, "base-id")?;
        let table = required(&o.table_id, "table-id")?;
        if o.record_ids.is_some() && o.view_id.is_some() {
            return Err(verr(
                "--record-ids 与 --view-id 互斥：按准确 ID 读取与按视图查询互斥",
            ));
        }
        if o.all && o.cursor.is_some() {
            return Err(verr("--all 必须从第一页开始，不能与 --cursor 同用"));
        }
        let mut params = obj(json!({ "baseId": base, "tableId": table }));
        if let Some(ids) = &o.record_ids {
            params.insert("recordIds".into(), json!(ids));
        }
        opt_list(&mut params, "fieldIds", &o.field_ids);
        if let Some(f) = &o.filters {
            params.insert("filters".into(), parse_record_filters(f)?);
        }
        if let Some(s) = &o.sort {
            params.insert("sort".into(), s.clone());
        }
        if let Some(q) = &o.query {
            params.insert("keyword".into(), json!(q));
        }
        if let Some(l) = o.limit {
            params.insert("limit".into(), json!(l));
        }
        if let Some(c) = &o.cursor {
            params.insert("cursor".into(), json!(c));
        }
        let cwd = self.options().cwd.clone();
        let mut export_dest = None;
        if let Some(out) = &o.export_output {
            if !o.all {
                return Err(verr(
                    "--export-output requires --all; incomplete pages are not exported",
                ));
            }
            export_dest = Some(files::resolve_output_path(
                &cwd,
                out,
                "",
                false,
                "records.ndjson",
            )?);
        }
        if o.max_records.is_some() && !o.all {
            return Err(verr("--max-records requires --all"));
        }
        let max_records = o.max_records.unwrap_or(MAX_RUN as i64);
        if o.all && !(1..=MAX_RUN as i64).contains(&max_records) {
            return Err(verr(format!("--max-records must be in [1,{MAX_RUN}]")));
        }
        let mut limit = o.limit.unwrap_or(100);
        if !(1..=BATCH as i64).contains(&limit) {
            return Err(verr(format!("--limit must be in [1,{BATCH}], got {limit}")));
        }
        let requested = match &o.record_ids {
            Some(v) => Some(parse_record_ids(v)?),
            None => None,
        };
        if let Some(ids) = &requested {
            if ids.len() > BATCH {
                return Err(verr(format!(
                    "--record-ids accepts at most {BATCH} unique IDs, got {}",
                    ids.len()
                )));
            }
            params.insert("recordIds".into(), json!(ids));
            limit = limit.min(ids.len() as i64);
        }
        if let Some(v) = &o.view_id {
            params = query_with_view(self, &params, v, false).await?;
        }
        let limit = limit as usize;
        if o.all {
            let records = match &requested {
                Some(ids) => {
                    let r = query_by_ids(self, &params, ids).await?;
                    if r.len() != ids.len() {
                        return Err(rerr("incomplete_exact_read", "exact-ID full read is incomplete; one or more requested records were not returned"));
                    }
                    if r.len() > max_records as usize {
                        return Err(rerr(
                            "max_records_exceeded",
                            "exact-ID result exceeds --max-records",
                        ));
                    }
                    r
                }
                None => {
                    params.insert("limit".into(), json!(limit));
                    query_all_scan(self, &params, max_records as usize).await?
                }
            };
            if let (Some(dest), Some(out)) = (export_dest, &o.export_output) {
                return self
                    .aitable_rec_export_ndjson(
                        &base,
                        &table,
                        &records,
                        o.field_ids.as_deref(),
                        &dest,
                        out,
                    )
                    .await;
            }
            return Ok(json!({ "success": true, "status": "success",
                "data": { "records": records, "hasMore": false, "size": records.len() } }));
        }
        let mut w = match &requested {
            Some(ids) => {
                let selected = &ids[..limit];
                Window {
                    records: query_by_ids(self, &params, selected).await?,
                    pages: selected.len().div_ceil(SERVICE_PAGE),
                    ..Default::default()
                }
            }
            None => query_window_scan(self, &params, limit).await?,
        };
        if let Some(ids) = &requested {
            if validate_exact(&w.records, ids)? {
                w.has_more = false;
                w.next_cursor.clear();
            }
        }
        let mut data = obj(json!({ "records": w.records, "hasMore": w.has_more,
            "page": w.pages, "size": w.records.len() }));
        if let Some(ids) = &requested {
            let found = record_ids(&w.records);
            let missing: Vec<&String> = ids[..limit]
                .iter()
                .filter(|id| !found.contains(id))
                .collect();
            data.insert(
                "complete".into(),
                json!(missing.is_empty() && limit == ids.len()),
            );
            data.insert("missingRecordIds".into(), json!(missing));
            data.insert("unqueriedRecordIds".into(), json!(ids[limit..]));
            data.insert("requestedCount".into(), json!(ids.len()));
        }
        if !w.next_cursor.is_empty() {
            data.insert("nextCursor".into(), json!(w.next_cursor));
        }
        if let Some(t) = w.total {
            data.insert("totalCount".into(), t);
        }
        Ok(json!({ "success": true, "status": "success", "data": data }))
    }

    /// dws `outputRecordQuery`：NDJSON（≤64MiB）+ get_fields 列目录 + SHA256。
    async fn aitable_rec_export_ndjson(
        &self,
        base: &str,
        table: &str,
        records: &[Obj],
        field_ids: Option<&[String]>,
        dest: &std::path::Path,
        _out: &str,
    ) -> DtResult<Value> {
        const MAX: usize = 64 << 20;
        let mut buf: Vec<u8> = Vec::new();
        for r in records {
            serde_json::to_writer(&mut buf, r).map_err(|e| DtError::api(e.to_string()))?;
            buf.push(b'\n');
            if buf.len() > MAX {
                return Err(verr("NDJSON artifact exceeds 64 MiB; narrow the query"));
            }
        }
        let list = load_fields(self, base, table).await?;
        let mut wanted: Vec<String> = field_ids.map(trim_non_empty).unwrap_or_default();
        let projected = !wanted.is_empty();
        let mut columns = Vec::new();
        for f in &list {
            let id = string_value(f, &["fieldId", "id"]);
            let name = string_value(f, &["fieldName", "name"]);
            let typ = string_value(f, &["type", "fieldType"]);
            if id.is_empty() || name.is_empty() || typ.is_empty() {
                return Err(rerr(
                    "invalid_column_catalog",
                    "column catalog lacks identity/name/type",
                ));
            }
            if projected {
                let Some(pos) = wanted.iter().position(|w| *w == id) else {
                    continue;
                };
                wanted.remove(pos);
            }
            columns.push(json!({ "fieldId": id, "name": name, "type": typ }));
        }
        if !wanted.is_empty() {
            return Err(rerr(
                "invalid_column_catalog",
                "projected fields are absent from the column catalog",
            ));
        }
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dest)?;
            f.write_all(&buf)?;
            f.sync_all()
        };
        if let Err(e) = write() {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                let _ = std::fs::remove_file(dest);
            }
            return Err(verr(format!("写入 NDJSON 失败: {e}")));
        }
        let hash = hex::encode(Sha256::digest(&buf));
        Ok(
            json!({ "format": "ndjson", "output": files::rel_path(&self.options().cwd, dest),
            "recordCount": records.len(), "sizeBytes": buf.len(), "sha256": hash,
            "complete": true, "columns": columns }),
        )
    }

    /// 获取行记录（dws `aitable record query`）：按 ID 取或条件查；`view_id` 先转换为筛选 / 排序；
    /// `all` 自动翻页合并（`page_limit` 默认 50，0 不限；未读完返回 `record_query_incomplete` 并保留已读记录与续页游标）。
    pub async fn aitable_record_query(&self, o: AitableRecordQueryOptions) -> ApiResult {
        const T: &str = "query_records";
        let mut a = obj(json!({ "baseId": o.base_id, "tableId": o.table_id }));
        if o.table_id.trim().is_empty() {
            return fail(P, T, verr("--table-id 不能为空"));
        }
        if o.base_id.trim().is_empty() {
            return fail(P, T, verr("--base-id 不能为空"));
        }
        if let Some(v) = o.record_ids.as_ref().filter(|v| !v.is_empty()) {
            a.insert("recordIds".into(), json!(csv(v)));
        }
        if let Some(v) = o.field_ids.as_ref().filter(|v| !v.is_empty()) {
            a.insert("fieldIds".into(), json!(csv(v)));
        }
        if let Some(f) = &o.filters {
            match parse_record_filters(f) {
                Ok(f) => {
                    a.insert("filters".into(), f);
                }
                Err(e) => return fail(P, T, e),
            }
        }
        if let Some(s) = &o.sort {
            let Some(list) = s.as_array() else {
                return fail(P, T, verr("--sort must be a valid JSON array of objects"));
            };
            let mut out = Vec::new();
            for it in list {
                let Some(m) = it.as_object() else {
                    return fail(P, T, verr("--sort must be a valid JSON array of objects"));
                };
                let mut m = m.clone();
                if let Some(v) = m.get("order").cloned() {
                    if !m.contains_key("direction") {
                        m.insert("direction".into(), v);
                        m.remove("order");
                    }
                }
                out.push(Value::Object(m));
            }
            a.insert("sort".into(), Value::Array(out));
        }
        if let Some(q) = o.query.as_ref().filter(|q| !q.is_empty()) {
            a.insert("keyword".into(), json!(q));
        }
        if let Some(l) = o.limit.filter(|l| *l > 0) {
            a.insert("limit".into(), json!(l));
        }
        if let Some(c) = o.cursor.as_ref().filter(|c| !c.is_empty()) {
            a.insert("cursor".into(), json!(c));
        }
        if let Some(v) = &o.view_id {
            a = match query_with_view(self, &a, v, false).await {
                Ok(a) => a,
                Err(e) => return fail(P, T, e),
            };
        }
        if !o.all {
            return self.read(P, T, Value::Object(a)).await;
        }
        let page_limit = o.page_limit.unwrap_or(50).max(0) as usize;
        self.aitable_rec_record_fetch_all(a, page_limit).await
    }

    /// dws `recordQueryFetchAll`。
    async fn aitable_rec_record_fetch_all(&self, mut a: Obj, page_limit: usize) -> ApiResult {
        const T: &str = "query_records";
        let mut records: Vec<Value> = Vec::new();
        let mut seen: std::collections::HashSet<String> = Default::default();
        let mut cursor = a
            .get("cursor")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut seen_cursors: Vec<String> = vec![cursor.clone()];
        let mut pages = 0usize;
        let mut total: Option<Value> = None;
        let incomplete =
            |records: &Vec<Value>, cursor: &str, pages: usize, why: String| ApiResult {
                ok: false,
                error: Some(format!(
                    "记录未完整读取：{why}；已读记录与续页游标保留在 data 中"
                )),
                error_code: Some("record_query_incomplete".into()),
                data: Some(json!({ "records": records, "fetchedCount": records.len(),
                "nextCursor": cursor, "pages": pages, "complete": false })),
                tool: tool_name(P, T),
                ..Default::default()
            };
        loop {
            if page_limit > 0 && pages >= page_limit {
                return incomplete(
                    &records,
                    &cursor,
                    pages,
                    format!("达到 page_limit={page_limit}"),
                );
            }
            if cursor.is_empty() {
                a.remove("cursor");
            } else {
                a.insert("cursor".into(), json!(cursor));
            }
            let data = match call(self, P, T, Value::Object(a.clone())).await {
                Ok(d) => d,
                Err(e) => return incomplete(&records, &cursor, pages, e.message),
            };
            pages += 1;
            let payload = match data.get("data") {
                Some(Value::Object(_)) => data["data"].clone(),
                Some(other) if !other.is_null() => {
                    return fail(
                        P,
                        T,
                        rerr("malformed_response", "query_records data must be an object"),
                    )
                }
                _ => data.clone(),
            };
            if total.is_none() {
                total = payload.get("totalCount").cloned().filter(|t| !t.is_null());
            }
            let next = ["nextCursor", "cursor"]
                .iter()
                .find_map(|k| {
                    payload
                        .get(*k)
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                })
                .unwrap_or_default()
                .trim()
                .to_string();
            let has_more = payload.get("hasMore").and_then(Value::as_bool) == Some(true);
            let Some(raw) = payload.get("records") else {
                if !next.is_empty() {
                    return fail(
                        P,
                        T,
                        rerr(
                            "missing_records",
                            "query_records response is missing records",
                        ),
                    );
                }
                if has_more {
                    return fail(
                        P,
                        T,
                        rerr(
                            "missing_next_cursor",
                            "query_records reported hasMore=true without a next cursor",
                        ),
                    );
                }
                break;
            };
            let Some(list) = raw.as_array() else {
                return fail(
                    P,
                    T,
                    rerr(
                        "malformed_response",
                        "query_records records must be an array",
                    ),
                );
            };
            for r in list {
                let Some(m) = r.as_object() else {
                    return fail(
                        P,
                        T,
                        rerr("malformed_response", "record item must be an object"),
                    );
                };
                let id = match m.get("recordId").or_else(|| m.get("id")) {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Number(n)) => n.to_string(),
                    _ => String::new(),
                };
                if id.is_empty() {
                    return fail(
                        P,
                        T,
                        rerr("missing_record_id", "record item is missing recordId"),
                    );
                }
                if !seen.insert(id) {
                    return fail(P, T, rerr("duplicate_record_id", "record pagination repeated recordId; completeness cannot be established"));
                }
                records.push(r.clone());
            }
            if next.is_empty() {
                if has_more {
                    return fail(
                        P,
                        T,
                        rerr(
                            "missing_next_cursor",
                            "query_records reported hasMore=true without a next cursor",
                        ),
                    );
                }
                break;
            }
            if seen_cursors.contains(&next) {
                return incomplete(&records, &cursor, pages, format!("游标循环 {next:?}"));
            }
            seen_cursors.push(next.clone());
            cursor = next;
        }
        let mut d = json!({ "records": records, "fetchedCount": records.len(), "hasMore": false,
            "complete": true, "pages": pages });
        if let Some(t) = total {
            d["totalCount"] = t;
        }
        ok(P, T, json!({ "data": d }))
    }

    /// 分页获取记录 ID（dws `aitable record ids` → `query_record_ids`）：`limit` 1-100；
    /// 返回 `recordIds` 与 `pagination{endpointExhausted,nextToken}`，未前进的游标明确失败。
    pub async fn aitable_record_ids(
        &self,
        base_id: &str,
        table_id: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        const T: &str = "query_record_ids";
        if table_id.trim().is_empty() || base_id.trim().is_empty() {
            return fail(P, T, verr("--base-id 与 --table-id 不能为空"));
        }
        let mut a = json!({ "baseId": base_id, "tableId": table_id });
        if let Some(l) = limit {
            if !(1..=100).contains(&l) {
                return fail(P, T, verr(format!("--limit 必须在 1～100 之间，got {l}")));
            }
            a["limit"] = json!(l);
        }
        if let Some(c) = cursor.filter(|c| !c.is_empty()) {
            a["cursor"] = json!(c);
        }
        let data = match call(self, P, T, a).await {
            Ok(d) => unified_data(&d),
            Err(e) => return fail(P, T, e),
        };
        let Some(page) = data.as_object() else {
            return fail(
                P,
                T,
                rerr(
                    "malformed_response",
                    "aitable/query_record_ids 的 data 不是 JSON 对象",
                ),
            );
        };
        let Some(ids) = page.get("recordIds").and_then(Value::as_array) else {
            return fail(
                P,
                T,
                rerr(
                    "malformed_response",
                    "aitable/query_record_ids 的 data.recordIds 不是数组",
                ),
            );
        };
        for (i, v) in ids.iter().enumerate() {
            if !v.as_str().is_some_and(|s| !s.trim().is_empty()) {
                return fail(
                    P,
                    T,
                    rerr(
                        "malformed_response",
                        format!("aitable/query_record_ids 的 data.recordIds[{i}] 不是非空字符串"),
                    ),
                );
            }
        }
        let next = match page.get("nextCursor") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_string(),
            _ => {
                return fail(
                    P,
                    T,
                    rerr(
                        "malformed_response",
                        "aitable/query_record_ids 的 data.nextCursor 不是字符串或 null",
                    ),
                )
            }
        };
        if !next.is_empty() && cursor.map(str::trim) == Some(next.as_str()) {
            return fail(
                P,
                T,
                rerr(
                    "cursor_not_advanced",
                    "aitable/query_record_ids 返回了未前进的 nextCursor",
                ),
            );
        }
        let mut out: Obj = page
            .iter()
            .filter(|(k, _)| k.as_str() != "nextCursor" && k.as_str() != "success")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let n = ids.len();
        out.insert(
            "pagination".into(),
            json!({ "endpointExhausted": next.is_empty(), "nextToken": next, "pages": 1, "items": n }),
        );
        out.insert("count".into(), json!(n));
        ok(P, T, Value::Object(out))
    }

    /// 整表或过滤后的字段聚合统计（dws `aitable record stats` → `query_records_stats`）：
    /// `stats` 1-20 项、fieldId 不重复、statsType 大写；`sort` 以 JSON 字符串传；`limit` 必须 > 0。
    pub async fn aitable_record_stats(&self, o: AitableRecordStatsOptions) -> ApiResult {
        const T: &str = "query_records_stats";
        let r = async {
            let stats = parse_stats_items(&o.stats, true, 20)?;
            let mut a = obj(json!({ "baseId": required(&o.base_id, "base-id")?,
                "tableId": required(&o.table_id, "table-id")?, "stats": stats }));
            if let Some(f) = &o.filters {
                a.insert("filters".into(), stats_filters(f)?);
            }
            if let Some(s) = &o.sort {
                a.insert("sort".into(), json!(array_dsl("sort", s)?));
            }
            if let Some(l) = o.limit {
                if l <= 0 {
                    return Err(verr("--limit 必须大于 0；统计全部匹配记录时请省略该参数"));
                }
                a.insert("limit".into(), json!(l));
            }
            if let Some(k) = o.keyword.as_ref().filter(|k| !k.is_empty()) {
                a.insert("keyword".into(), json!(k));
            }
            if let Some(v) = o.search_field_ids.as_ref().filter(|v| !v.is_empty()) {
                a.insert("searchFieldIds".into(), json!(csv(v)));
            }
            if let Some(d) = o.data_version.as_ref().filter(|d| !d.is_empty()) {
                a.insert("dataVersion".into(), json!(d));
            }
            Ok::<Obj, DtError>(a)
        }
        .await;
        match r {
            Ok(a) => self.read(P, T, Value::Object(a)).await,
            Err(e) => fail(P, T, e),
        }
    }

    /// 分组 / 去重 / 高级聚合统计（dws `aitable record group-stats` → `query_stats`）：
    /// `group` / `sort` 以 JSON 字符串传（sort → `sortDsl`，字段必须出现在 group 中）；`limit` 1-1000。
    pub async fn aitable_record_group_stats(&self, o: AitableRecordGroupStatsOptions) -> ApiResult {
        const T: &str = "query_stats";
        let r = async {
            let stats = parse_stats_items(&o.stats, false, 20)?;
            let mut a = obj(json!({ "baseId": required(&o.base_id, "base-id")?,
                "tableId": required(&o.table_id, "table-id")?, "stats": stats }));
            if let Some(f) = &o.filters {
                a.insert("filters".into(), stats_filters(f)?);
            }
            let group = match &o.group {
                Some(g) => Some(array_dsl("group", g)?),
                None => None,
            };
            if let Some(g) = &group {
                a.insert("group".into(), json!(g));
            }
            if let Some(s) = &o.sort {
                let sort = array_dsl("sort", s)?;
                let Some(g) = &o.group else {
                    return Err(verr("--sort 仅能用于分组统计；请同时传入 --group"));
                };
                let ids = |name: &str, v: &Value| -> DtResult<Vec<String>> {
                    let mut out = Vec::new();
                    for (i, it) in v.as_array().into_iter().flatten().enumerate() {
                        match it.get("fieldId").and_then(Value::as_str).map(str::trim) {
                            Some(s) if !s.is_empty() => out.push(s.to_string()),
                            _ => {
                                return Err(verr(format!("--{name}[{i}].fieldId 必须是非空字符串")))
                            }
                        }
                    }
                    Ok(out)
                };
                let gids = ids("group", g)?;
                for f in ids("sort", s)? {
                    if !gids.contains(&f) {
                        return Err(verr(format!("--sort 字段 {f:?} 必须同时出现在 --group 中")));
                    }
                }
                a.insert("sortDsl".into(), json!(sort));
            }
            if let Some(l) = o.limit {
                if !(1..=1000).contains(&l) {
                    return Err(verr(format!("--limit 必须在 [1, 1000] 范围内，got {l}")));
                }
                a.insert("limit".into(), json!(l));
            }
            if let Some(d) = o.data_version.as_ref().filter(|d| !d.is_empty()) {
                a.insert("dataVersion".into(), json!(d));
            }
            Ok::<Obj, DtError>(a)
        }
        .await;
        match r {
            Ok(a) => self.read(P, T, Value::Object(a)).await,
            Err(e) => fail(P, T, e),
        }
    }

    /// DWS JSON DSL 统一聚合（dws `aitable +data-query`）：`stats` 1-20 项；`group` 非空走 `query_stats`
    /// （group / sort 编码为字符串，sort → sortDsl），否则 `query_records_stats`；校验返回的指标完整。
    pub async fn aitable_data_query(
        &self,
        base_id: &str,
        table_id: &str,
        dsl: &Value,
    ) -> ApiResult {
        let r = self
            .aitable_rec_data_query_inner(base_id, table_id, dsl)
            .await;
        match r {
            Ok((tool, v)) => ok(P, tool, v),
            Err((tool, e)) => fail(P, tool, e),
        }
    }

    async fn aitable_rec_data_query_inner(
        &self,
        base_id: &str,
        table_id: &str,
        dsl: &Value,
    ) -> Result<(&'static str, Value), (&'static str, DtError)> {
        let fail0 = |e: DtError| ("query_records_stats", e);
        let dsl = json_object("dsl", dsl).map_err(fail0)?;
        for k in dsl.keys() {
            if ![
                "stats",
                "group",
                "filters",
                "sort",
                "dataVersion",
                "keyword",
            ]
            .contains(&k.as_str())
            {
                return Err(fail0(verr(format!(
                    "不支持的 DSL 属性 {k}；仅接受明确的 DWS 聚合协议"
                ))));
            }
        }
        let stats = match dsl.get("stats").and_then(Value::as_array) {
            Some(s) if (1..=20).contains(&s.len()) => s.clone(),
            _ => return Err(fail0(verr("dsl.stats 必须包含 1-20 项"))),
        };
        let valid = "SUM AVG MAX MIN MEDIAN STANDARD_DEVIATION RANGE COUNT COUNT_COLUMN DISTINCT EXISTS UN_EXISTS EXIST_RATIO UN_EXIST_RATIO DISTINCT_RATIO CHECKED_RATIO UN_CHECKED_RATIO EARLIEST_DATE LATEST_DATE DATE_RANGE DATE_RANGE_MONTH CHECKED UN_CHECKED";
        let mut expected: Vec<(String, String)> = Vec::new();
        for (i, s) in stats.iter().enumerate() {
            let m = s
                .as_object()
                .ok_or_else(|| fail0(verr("stats 子项必须是对象")))?;
            let id = m.get("fieldId").and_then(Value::as_str).unwrap_or_default();
            let typ = m
                .get("statsType")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if id.trim().is_empty()
                || expected.iter().any(|(x, _)| x == id)
                || !valid.split(' ').any(|v| v == typ)
                || m.len() != 2
            {
                return Err(fail0(verr(format!(
                    "stats[{i}] 需要唯一 fieldId 和大写 statsType"
                ))));
            }
            expected.push((id.to_string(), typ.to_string()));
        }
        let mut params = obj(json!({ "baseId": base_id, "tableId": table_id, "stats": stats }));
        let (mut tool, mut grouped) = ("query_records_stats", false);
        if let Some(raw) = dsl.get("group") {
            let g = raw
                .as_array()
                .ok_or_else(|| fail0(verr("dsl.group 必须是 JSON 数组")))?;
            if !g.is_empty() {
                for it in g {
                    if string_value(&it.as_object().cloned().unwrap_or_default(), &["fieldId"])
                        .is_empty()
                    {
                        return Err(fail0(verr("分组项需要 fieldId")));
                    }
                }
                params.insert("group".into(), json!(raw.to_string()));
                tool = "query_stats";
                grouped = true;
            }
        }
        let failt = |e: DtError| (tool, e);
        if let Some(raw) = dsl.get("filters") {
            params.insert("filters".into(), parse_record_filters(raw).map_err(failt)?);
        }
        if let Some(raw) = dsl.get("sort") {
            let s = raw
                .as_array()
                .ok_or_else(|| failt(verr("dsl.sort 必须是 JSON 数组")))?;
            for it in s {
                let m = it.as_object().cloned().unwrap_or_default();
                if string_value(&m, &["fieldId"]).is_empty() {
                    return Err(failt(verr("排序项需要 fieldId")));
                }
                let d = string_value(&m, &["direction"]).to_uppercase();
                if d != "ASC" && d != "DESC" {
                    return Err(failt(verr("排序 direction 必须为 ASC/DESC")));
                }
            }
            params.insert(
                if grouped { "sortDsl" } else { "sort" }.into(),
                json!(raw.to_string()),
            );
        }
        for k in ["keyword", "dataVersion"] {
            if let Some(raw) = dsl.get(k) {
                let v = raw
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| failt(verr(format!("dsl.{k} 必须是非空字符串"))))?;
                if k == "keyword" && grouped {
                    return Err(failt(verr("分组聚合不支持 keyword；请使用 filters")));
                }
                params.insert(k.into(), json!(v));
            }
        }
        let result = call(self, P, tool, Value::Object(params))
            .await
            .map_err(failt)?;
        let mut body = result.as_object().cloned().unwrap_or_default();
        for _ in 0..8 {
            if body.contains_key("results") {
                break;
            }
            match body.get("data").and_then(Value::as_object) {
                Some(d) => body = d.clone(),
                None => break,
            }
        }
        if grouped && explicit_empty_grouped(&result, &body) {
            body.insert("results".into(), json!([]));
        }
        validate_stats(&body, &expected, grouped)
            .map_err(|m| failt(rerr("aitable_stats_invalid_response", m)))?;
        Ok((
            tool,
            json!({ "baseId": base_id, "tableId": table_id,
                "mode": if grouped { "grouped" } else { "scalar" }, "result": body }),
        ))
    }

    /// 集中执行 1～20 个同一 Base 的独立只读查询（dws `aitable +read-batch`）：工具限于
    /// get_base / get_tables / get_fields / get_views / get_dashboard / get_chart / query_records /
    /// get_ai_field_task_status，`concurrency` 1～4（默认 1），按输入顺序返回完整结果；任一失败时 `ok=false`
    /// 且已读结果保留在 `data`。
    pub async fn aitable_read_batch(
        &self,
        base_id: &str,
        requests: &Value,
        concurrency: Option<usize>,
    ) -> ApiResult {
        const T: &str = "read_batch";
        const READS: &[&str] = &[
            "get_base",
            "get_tables",
            "get_fields",
            "get_views",
            "get_dashboard",
            "get_chart",
            "query_records",
            "get_ai_field_task_status",
        ];
        let list = match requests.as_array() {
            Some(l) if (1..=20).contains(&l.len()) => l.clone(),
            _ => return fail(P, T, verr("requests 必须包含 1～20 项 JSON 请求")),
        };
        let width = concurrency.unwrap_or(1);
        if !(1..=4).contains(&width) {
            return fail(P, T, verr("concurrency 必须为 1～4"));
        }
        let mut reqs: Vec<(String, Value)> = Vec::new();
        for r in &list {
            let tool = r.get("tool").and_then(Value::as_str).unwrap_or_default();
            let args = r.get("arguments").cloned().unwrap_or(Value::Null);
            if !READS.contains(&tool) || args.get("baseId").and_then(Value::as_str) != Some(base_id)
            {
                return fail(
                    P,
                    T,
                    verr("只允许显式名单中的独立读取，且所有请求必须固定到同一 Base"),
                );
            }
            reqs.push((tool.to_string(), args));
        }
        use futures_util::stream::{self, StreamExt};
        let results: Vec<(Value, Option<DtError>)> = stream::iter(reqs.into_iter().enumerate())
            .map(|(i, (tool, args))| async move {
                match call(self, P, &tool, args).await {
                    Ok(v) => (json!({ "index": i, "tool": tool, "result": v }), None),
                    Err(e) => (json!({ "index": i, "tool": tool, "result": null }), Some(e)),
                }
            })
            .buffered(width)
            .collect()
            .await;
        let n = results.len();
        let mut items = Vec::with_capacity(n);
        let mut first_err: Option<(usize, DtError)> = None;
        for (i, (item, e)) in results.into_iter().enumerate() {
            items.push(item);
            if let (Some(e), None) = (e, &first_err) {
                first_err = Some((i, e));
            }
        }
        let data =
            json!({ "baseId": base_id, "items": items, "requests": n, "concurrency": width });
        match first_err {
            None => ok(P, T, data),
            Some((i, e)) => ApiResult {
                ok: false,
                error: Some(format!(
                    "只读查询 {i} 失败；其余已读结果保留: {}",
                    e.message
                )),
                error_code: e.code,
                data: Some(data),
                tool: tool_name(P, T),
                ..Default::default()
            },
        }
    }

    /// 以 PostgreSQL 逻辑表方式查询（dws `aitable psql`）：`list`（-l）→ `otable_pg_list_tables`，
    /// `table`（-t）→ `otable_pg_describe_table`，`command`（-c）→ `otable_pg_execute`；三选一，
    /// `limit` 1-1000（默认 200），`timeout` 1-60 秒（默认 30）；校验返回结构后返回 `data`。
    pub async fn aitable_psql(&self, o: AitablePsqlOptions) -> ApiResult {
        let base = o.database.trim().to_string();
        let table = o.table.clone().unwrap_or_default().trim().to_string();
        let sql = o.command.clone().unwrap_or_default().trim().to_string();
        let limit = o.limit.unwrap_or(200);
        let timeout = o.timeout.unwrap_or(30);
        let (tool, args) = if o.list {
            ("otable_pg_list_tables", json!({ "baseId": base }))
        } else if sql.is_empty() {
            (
                "otable_pg_describe_table",
                json!({ "baseId": base, "tableId": table, "allProperties": o.all_properties }),
            )
        } else {
            (
                "otable_pg_execute",
                json!({ "baseId": base, "sql": sql, "limit": limit, "timeoutSeconds": timeout }),
            )
        };
        if base.is_empty() {
            return fail(P, tool, verr("missing required flag: --database"));
        }
        let modes =
            o.list as u8 + (!table.is_empty() && sql.is_empty()) as u8 + !sql.is_empty() as u8;
        if modes != 1 {
            return fail(
                P,
                tool,
                verr("exactly one mode is required: -l, -t TABLE_ID, or -c SQL"),
            );
        }
        if !(1..=1000).contains(&limit) {
            return fail(P, tool, verr("--limit must be between 1 and 1000"));
        }
        if !(1..=60).contains(&timeout) {
            return fail(P, tool, verr("--timeout must be between 1 and 60"));
        }
        let raw = match call(self, P, tool, args).await {
            Ok(v) => v,
            Err(e) => return fail(P, tool, e),
        };
        if raw
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("error"))
        {
            let msg = raw
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("MCP tool returned an error");
            return fail(P, tool, DtError::api(format!("{tool}: {msg}")));
        }
        let data = match raw.get("data") {
            Some(d) if !d.is_null() => d.clone(),
            _ => {
                return fail(
                    P,
                    tool,
                    rerr("malformed_response", format!("{tool} returned no data")),
                )
            }
        };
        if let Err(m) = validate_pg(tool, &data) {
            return fail(
                P,
                tool,
                rerr(
                    "malformed_response",
                    format!("{tool} returned invalid data: {m}"),
                ),
            );
        }
        ok(P, tool, data)
    }

    /// 查询完全没填用户字段的空行（dws `aitable record query-empty` / `+record-query-empty` →
    /// aitable-helper `query_empty_records`）：`limit` 为扫描预算 1-100；records 为空但 nextCursor 非空时继续扫。
    pub async fn aitable_record_query_empty(
        &self,
        base_id: &str,
        table_id: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        const T: &str = "query_empty_records";
        let mut a = json!({ "baseId": base_id, "tableId": table_id });
        if let Some(l) = limit {
            if !(1..=100).contains(&l) {
                return fail(HELPER, T, verr(format!("--limit 范围 [1, 100]，got {l}")));
            }
            a["limit"] = json!(l);
        }
        if let Some(c) = cursor.filter(|c| !c.is_empty()) {
            a["cursor"] = json!(c);
        }
        if table_id.trim().is_empty() {
            return fail(HELPER, T, verr("--table-id 不能为空"));
        }
        call_helper_read(self, T, a).await
    }

    /// 查询单条记录变更历史（dws `aitable record history-list` / `+record-history-list` →
    /// aitable-helper `query_record_history`）：`offset` ≥ 0，`limit` 1-50（默认 20）。
    pub async fn aitable_record_history_list(
        &self,
        base_id: &str,
        table_id: &str,
        record_id: &str,
        offset: Option<i64>,
        limit: Option<i64>,
    ) -> ApiResult {
        const T: &str = "query_record_history";
        if table_id.trim().is_empty() || record_id.trim().is_empty() {
            return fail(HELPER, T, verr("--table-id 与 --record-id 不能为空"));
        }
        let mut a = json!({ "baseId": base_id, "tableId": table_id, "recordId": record_id });
        if let Some(o) = offset {
            if o < 0 {
                return fail(HELPER, T, verr(format!("--offset 必须 >= 0，got {o}")));
            }
            a["offset"] = json!(o);
        }
        if let Some(l) = limit {
            if !(1..=50).contains(&l) {
                return fail(HELPER, T, verr(format!("--limit 范围 [1, 50]，got {l}")));
            }
            a["limit"] = json!(l);
        }
        call_helper_read(self, T, a).await
    }

    /// 批量获取记录分享链接（dws `aitable record share-url` / `+record-share-url` → aitable-helper
    /// `get_record_share_url`）：1-20 个 recordId，可带视图上下文。
    pub async fn aitable_record_share_url(
        &self,
        base_id: &str,
        table_id: &str,
        record_ids: &[String],
        view_id: Option<&str>,
    ) -> ApiResult {
        const T: &str = "get_record_share_url";
        let ids = csv(record_ids);
        if ids.is_empty() {
            return fail(HELPER, T, verr("--record-ids 必须至少包含 1 个 ID"));
        }
        if ids.len() > 20 {
            return fail(
                HELPER,
                T,
                verr(format!("--record-ids 单次最多 20 条，got {}", ids.len())),
            );
        }
        let mut a = json!({ "baseId": base_id, "tableId": table_id, "recordIds": ids });
        if let Some(v) = view_id.filter(|v| !v.is_empty()) {
            a["viewId"] = json!(v);
        }
        call_helper_read(self, T, a).await
    }
}

/// `record stats` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableRecordStatsOptions {
    pub base_id: String,
    pub table_id: String,
    /// `[{"fieldId":..,"statsType":"SUM"}]`，1-20 项（必填）
    pub stats: Value,
    /// 记录筛选（根 and/or）
    pub filters: Option<Value>,
    /// 排序 JSON 数组（以 JSON 字符串发送）
    pub sort: Option<Value>,
    /// 参与统计的记录上限（> 0）
    pub limit: Option<i64>,
    pub keyword: Option<String>,
    pub search_field_ids: Option<Vec<String>>,
    pub data_version: Option<String>,
}

/// `record group-stats` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableRecordGroupStatsOptions {
    pub base_id: String,
    pub table_id: String,
    /// 统计项（必填，可重复 fieldId）
    pub stats: Value,
    pub filters: Option<Value>,
    /// 分组 JSON 数组（以 JSON 字符串发送）
    pub group: Option<Value>,
    /// 分组排序 JSON 数组（→ sortDsl；字段必须在 group 中）
    pub sort: Option<Value>,
    /// 截断分组数 1-1000
    pub limit: Option<i64>,
    pub data_version: Option<String>,
}

/// `psql` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitablePsqlOptions {
    /// Base ID（-d，必填）
    pub database: String,
    /// 列出逻辑表（-l）
    pub list: bool,
    /// 查看表结构的 tableId（-t）
    pub table: Option<String>,
    /// 表结构展开全部属性
    pub all_properties: bool,
    /// 一条 PostgreSQL SELECT（-c）
    pub command: Option<String>,
    /// 最大返回行数 1-1000，默认 200
    pub limit: Option<i64>,
    /// 查询超时秒数 1-60，默认 30
    pub timeout: Option<i64>,
}

/// 统一信封的 `data`（dws `callAitableUnifiedDataContext`）。
pub(crate) fn unified_data(v: &Value) -> Value {
    match v.get("data") {
        Some(d) if d.is_object() || d.is_array() => d.clone(),
        _ => v.clone(),
    }
}

fn parse_stats_items(v: &Value, unique: bool, max: usize) -> DtResult<Vec<Value>> {
    let list = v
        .as_array()
        .ok_or_else(|| verr("--stats 必须是 JSON 数组"))?;
    if list.is_empty() {
        return Err(verr("--stats 至少需要一个统计项"));
    }
    if list.len() > max {
        return Err(verr(format!(
            "--stats 单次最多支持 {max} 个统计项，got {}",
            list.len()
        )));
    }
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (i, it) in list.iter().enumerate() {
        let m = it
            .as_object()
            .ok_or_else(|| verr("--stats 必须是 JSON 对象数组"))?;
        if let Some(k) = m.keys().find(|k| *k != "fieldId" && *k != "statsType") {
            return Err(verr(format!("--stats 包含不支持的字段: {k}")));
        }
        let f = m
            .get("fieldId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let t = m
            .get("statsType")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if f.is_empty() || t.is_empty() {
            return Err(verr(format!(
                "--stats[{i}] 的 fieldId 和 statsType 均不能为空"
            )));
        }
        if unique {
            if seen.contains(&f) {
                return Err(verr(format!("--stats 中 fieldId {f:?} 重复；query_records_stats 要求同一字段的多个统计类型拆成多次调用")));
            }
            seen.push(f.clone());
        }
        if t != t.to_uppercase() {
            return Err(verr(format!(
                "--stats[{i}].statsType 必须使用大写枚举值，got {t:?}"
            )));
        }
        out.push(json!({ "fieldId": f, "statsType": t }));
    }
    Ok(out)
}

/// 统计筛选（dws `validateFiltersStructure` + `normalizeFilters`）。
fn stats_filters(v: &Value) -> DtResult<Value> {
    let m = v.as_object().ok_or_else(|| {
        verr(r#"invalid --filters structure: root must be a JSON object with "operator":"and|or""#)
    })?;
    let op = m.get("operator").and_then(Value::as_str).ok_or_else(|| {
        verr(r#"invalid --filters structure: missing "operator" field at root level"#)
    })?;
    if !op.eq_ignore_ascii_case("and") && !op.eq_ignore_ascii_case("or") {
        return Err(verr(format!(
            r#"invalid --filters structure: root "operator" must be "and" or "or", got {op:?}"#
        )));
    }
    let ops = m.get("operands").and_then(Value::as_array).ok_or_else(|| {
        verr(r#"invalid --filters structure: missing "operands" array at root level"#)
    })?;
    for (i, c) in ops.iter().enumerate() {
        check_stats_cond(c).map_err(|e| verr(format!("invalid --filters operands[{i}]: {e}")))?;
    }
    Ok(normalize_shorthand(v))
}

fn check_stats_cond(c: &Value) -> Result<(), String> {
    let m = c.as_object().ok_or("condition must be a JSON object")?;
    let op = m
        .get("operator")
        .and_then(Value::as_str)
        .ok_or(r#"missing "operator""#)?;
    if op == "and" || op == "or" {
        let ops = m
            .get("operands")
            .and_then(Value::as_array)
            .filter(|l| !l.is_empty())
            .ok_or(format!(
                "logical operator {op} requires at least one condition"
            ))?;
        for (i, c) in ops.iter().enumerate() {
            check_stats_cond(c).map_err(|e| format!("logical operand {i}: {e}"))?;
        }
        return Ok(());
    }
    if !FILTER_OPS.contains(&op) {
        return Err(format!("unsupported filter operator {op:?}"));
    }
    if DATE_OPS.contains(&op) {
        let v = m
            .get("operands")
            .and_then(Value::as_array)
            .and_then(|a| a.get(1))
            .or_else(|| m.get("value"));
        if let Some(v) = v {
            let okv = match v {
                Value::String(s) => !s.trim().is_empty(),
                other => int64(other).is_some(),
            };
            if !okv {
                return Err(format!("record query operator {op} requires a date/RFC3339 string or Unix-millisecond JSON number; relative/exact objects belong to view update filter"));
            }
        }
    }
    Ok(())
}

fn normalize_shorthand(v: &Value) -> Value {
    let Some(m) = v.as_object() else {
        return v.clone();
    };
    if let Some(f) = m.get("fieldId") {
        let mut ops = vec![f.clone()];
        if let Some(val) = m.get("value") {
            ops.push(val.clone());
        }
        return json!({ "operator": m.get("operator"), "operands": ops });
    }
    match m.get("operands").and_then(Value::as_array) {
        Some(list) => json!({ "operator": m.get("operator"),
            "operands": list.iter().map(normalize_shorthand).collect::<Vec<_>>() }),
        None => v.clone(),
    }
}

/// 非空对象数组，以 JSON 字符串形式返回（dws `validateAitableArrayDSL`）。
fn array_dsl(name: &str, v: &Value) -> DtResult<String> {
    let list = v
        .as_array()
        .ok_or_else(|| verr(format!("--{name} 必须是 JSON 数组字符串")))?;
    if list.is_empty() {
        return Err(verr(format!("--{name} 至少需要一个条目")));
    }
    for (i, it) in list.iter().enumerate() {
        if !it.is_object() {
            return Err(verr(format!("--{name}[{i}] 必须是 JSON 对象")));
        }
    }
    Ok(v.to_string())
}

fn explicit_empty_grouped(raw: &Value, body: &Obj) -> bool {
    if raw.get("success").is_some_and(|v| v != &Value::Bool(true)) {
        return false;
    }
    if raw.get("status").is_some_and(|v| v != &json!("success")) {
        return false;
    }
    if !body
        .get("dataVersion")
        .and_then(int64)
        .is_some_and(|v| v >= 0)
    {
        return false;
    }
    let Some(rows) = body.get("results").and_then(Value::as_array) else {
        return false;
    };
    if rows.len() != 1 {
        return false;
    }
    let Some(row) = rows[0].as_object() else {
        return false;
    };
    row.len() == 2
        && row
            .get("groupKeys")
            .and_then(Value::as_array)
            .is_some_and(|k| k.is_empty())
        && row
            .get("fieldStatsMap")
            .and_then(Value::as_object)
            .is_some_and(|f| f.is_empty())
}

fn validate_stats(body: &Obj, expected: &[(String, String)], grouped: bool) -> Result<(), String> {
    let rows = body
        .get("results")
        .and_then(Value::as_array)
        .ok_or("统计响应缺少 results 数组")?;
    if grouped {
        for r in rows {
            let m = r.as_object().ok_or("分组统计项不是对象")?;
            let keys = m
                .get("groupKeys")
                .and_then(Value::as_array)
                .filter(|k| !k.is_empty())
                .ok_or("分组统计缺少 groupKeys")?;
            for k in keys {
                let g = k.as_object().ok_or("分组键缺少字段 ID")?;
                if string_value(g, &["fieldId"]).is_empty() {
                    return Err("分组键缺少字段 ID".into());
                }
                if !g.contains_key("value") {
                    return Err("分组键缺少值".into());
                }
            }
            let fields = m
                .get("fieldStatsMap")
                .and_then(Value::as_object)
                .filter(|f| f.len() == expected.len())
                .ok_or("分组统计未返回所有请求指标")?;
            for (id, typ) in expected {
                let v = fields
                    .get(id)
                    .and_then(Value::as_object)
                    .filter(|v| v.get("action") == Some(&json!(typ)))
                    .ok_or("分组统计指标不匹配")?;
                if !v.contains_key("value") {
                    return Err("分组统计缺少值".into());
                }
            }
        }
        return Ok(());
    }
    let mut seen: Vec<String> = Vec::new();
    for r in rows {
        let m = r.as_object().ok_or("标量统计项不是对象")?;
        let list = m
            .get("results")
            .and_then(Value::as_array)
            .ok_or("标量统计缺少业务 results")?;
        for v in list {
            let stat = v.as_object().ok_or("标量统计指标缺失、重复或与请求不符")?;
            let id = string_value(stat, &["fieldId"]);
            let want = expected.iter().find(|(x, _)| *x == id).map(|(_, t)| t);
            if id.is_empty()
                || seen.contains(&id)
                || want.is_none_or(|t| stat.get("statsType") != Some(&json!(t)))
            {
                return Err("标量统计指标缺失、重复或与请求不符".into());
            }
            if !stat.contains_key("value") {
                return Err("标量统计缺少值".into());
            }
            seen.push(id);
        }
    }
    if seen.len() != expected.len() {
        return Err("标量统计未返回全部请求指标".into());
    }
    Ok(())
}

fn validate_pg(tool: &str, data: &Value) -> Result<(), String> {
    let s = |m: &Obj, k: &str| {
        m.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    match tool {
        "otable_pg_list_tables" => {
            let list = data
                .as_array()
                .ok_or("list tables response must be an array")?;
            for (i, t) in list.iter().enumerate() {
                let m = t
                    .as_object()
                    .ok_or(format!("table {i} must be an object"))?;
                if s(m, "tableName").is_empty() || s(m, "tableId").is_empty() {
                    return Err(format!(
                        "table {i} must contain non-empty tableName and tableId"
                    ));
                }
            }
        }
        "otable_pg_describe_table" => {
            let m = data
                .as_object()
                .ok_or("describe table response must be an object")?;
            if s(m, "tableId").is_empty() || s(m, "tableName").is_empty() {
                return Err("describe table response is missing tableId or tableName".into());
            }
            let cols = m
                .get("columns")
                .and_then(Value::as_array)
                .ok_or("describe table response is missing columns")?;
            for (i, c) in cols.iter().enumerate() {
                let c = c
                    .as_object()
                    .ok_or(format!("column {i} must be an object"))?;
                if s(c, "columnName").is_empty() || s(c, "pgType").is_empty() {
                    return Err(format!(
                        "column {i} must contain non-empty columnName and pgType"
                    ));
                }
            }
        }
        _ => {
            let m = data.as_object().ok_or("query response must be an object")?;
            let cols = m
                .get("columns")
                .and_then(Value::as_array)
                .ok_or("query response is missing columns")?;
            for (i, c) in cols.iter().enumerate() {
                let c = c
                    .as_object()
                    .ok_or(format!("query column {i} must be an object"))?;
                if s(c, "columnName").is_empty() {
                    return Err(format!(
                        "query column {i} must contain a non-empty columnName"
                    ));
                }
            }
            let rows = m
                .get("rows")
                .and_then(Value::as_array)
                .ok_or("query response is missing rows")?;
            for (i, r) in rows.iter().enumerate() {
                let r = r
                    .as_array()
                    .ok_or(format!("query row {i} must be an array"))?;
                if r.len() != cols.len() {
                    return Err(format!(
                        "query row {i} has {} values for {} columns",
                        r.len(),
                        cols.len()
                    ));
                }
            }
            if !m.get("rowCount").is_some_and(|v| int64(v).is_some()) {
                return Err("query response rowCount must be an integer".into());
            }
            if !m.get("truncated").is_some_and(Value::is_boolean) {
                return Err("query response truncated must be a boolean".into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_normalize() {
        let f = parse_record_filters(
            &json!({"operator":"AND","operands":[{"fieldId":"f","operator":"gt","value":5}]}),
        )
        .unwrap();
        assert_eq!(
            f,
            json!({"operator":"and","operands":[{"operator":"gt","operands":["f",5]}]})
        );
        assert!(parse_record_filters(&json!({"operator":"eq","operands":["f",1]})).is_err());
        assert!(parse_record_filters(
            &json!({"operator":"and","operands":[{"operator":"exist","operands":["f",1]}]})
        )
        .is_err());
        assert!(parse_record_filters(&json!({"operator":"and","operands":[{"operator":"before","operands":["f",{"type":"relative"}]}]})).is_err());
        assert!(parse_record_filters(
            &json!({"operator":"and","operands":[{"operator":"is","operands":["f",1]}]})
        )
        .is_err());
    }

    #[test]
    fn view_compile() {
        let f = compile_view_filter(&json!([{"operator":"eq","operands":["f","x"]}]))
            .unwrap()
            .unwrap();
        assert_eq!(
            Value::Object(f),
            json!({"operator":"and","operands":[{"operator":"eq","operands":["f","x"]}]})
        );
        let s = compile_view_sort(&json!([{"fieldId":"a","desc":true},{"fieldId":"b"}])).unwrap();
        assert_eq!(
            s,
            vec![
                json!({"fieldId":"a","direction":"DESC"}),
                json!({"fieldId":"b","direction":"ASC"})
            ]
        );
    }
}
