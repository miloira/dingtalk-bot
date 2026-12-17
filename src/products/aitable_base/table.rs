//! 数据表：读取 / 创建 / 更新 / 删除 / 一次性建表 / 跨 Base 复制。
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::base::read_created_table;
use super::util::*;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};

/// `create_table` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableTableCreateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// 表名（必填；重名时服务端自动续号）
    pub name: String,
    /// 初始字段数组（或 `{"fields":[...]}`，或其 JSON 字符串），最多 15 个；`[]` 时服务端补一个“标题”首列
    pub fields: Value,
    /// 表备注
    pub description: Option<String>,
    /// 创建后只读轮询，连续两次读到声明结构才算完成（不重试写入）
    pub wait: bool,
    /// `wait` 的等待上限（秒，1-120，默认 30）；只能与 `wait` 同用
    pub wait_timeout: Option<u64>,
}

/// `update_table` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableTableUpdateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 新表名
    pub name: Option<String>,
    /// 备注说明
    pub description: Option<String>,
    /// 行命名规则枚举键（如 task / project）
    pub record_name_key: Option<String>,
}

/// `copy_table` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableTableCopyOptions {
    /// 源 Base ID（必填）
    pub source_base_id: String,
    /// 源 Table ID（必填）
    pub source_table_id: String,
    /// 目标 Base ID（必填）
    pub target_base_id: String,
    /// 目标表名（必填）
    pub new_name: String,
    /// 有公式 / 关联 / 查找 / 系统等无法重建字段时在写入前失败
    pub strict_fields: bool,
    /// 同步复制全部记录（默认只复制可安全重建的字段结构）
    pub include_records: bool,
    /// 复制记录的写前上限 1-10000（默认 10000）
    pub max_records: Option<i64>,
}

/* ------------------------------------------------------------------ */
/* 原子 create + --wait（dws aitable_create_wait.go）                  */
/* ------------------------------------------------------------------ */

/// dws `parseFieldsJSON`：数组，或 `{"fields":[...]}`。
pub(super) fn parse_fields_json(v: &Value) -> DtResult<Vec<Value>> {
    let bad = || {
        verr("--fields JSON parse failed: expect a JSON array [...]（示例：[{\"fieldName\":\"名称\",\"type\":\"text\"}]）")
    };
    match json_arg(v, "fields").map_err(|_| bad())? {
        Value::Array(a) => Ok(a),
        Value::Object(m) => match m.get("fields") {
            Some(Value::Array(a)) => Ok(a.clone()),
            _ => Err(bad()),
        },
        _ => Err(bad()),
    }
}

/// dws `validateAitableFieldDefinitions`。
pub(super) fn validate_field_definitions(fields: &[Value]) -> DtResult<()> {
    for (i, f) in fields.iter().enumerate() {
        if !f.is_object() {
            return Err(verr(format!("--fields[{i}] 必须是 JSON 对象")));
        }
        let Some(name) = f.get("fieldName").and_then(Value::as_str) else {
            return Err(verr(format!("--fields[{i}].fieldName 必须是字符串")));
        };
        validate_field_name(name).map_err(|e| verr(format!("--fields[{i}].fieldName: {e}")))?;
    }
    Ok(())
}

fn receipt_data(v: &Value) -> &Value {
    response_object(v)
}

fn created_field_ids(data: &Value, count: usize) -> Result<Vec<String>, String> {
    let results = data.get("results").and_then(Value::as_array);
    let Some(results) = results.filter(|r| r.len() == count && count > 0) else {
        return Err(
            "create_fields receipt must contain one result for each requested field".into(),
        );
    };
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for (i, r) in results.iter().enumerate() {
        let id = sv(r, &["fieldId"]);
        let success = r.get("success").and_then(Value::as_bool).unwrap_or(false);
        if !success || id.trim().is_empty() || !seen.insert(id.clone()) {
            return Err(format!(
                "create_fields results[{i}] lacks a unique acknowledged fieldId; inspect the original receipt"
            ));
        }
        ids.push(id);
    }
    Ok(ids)
}

/// dws `aitableCreatedFieldExpectation`：空 description / 空 config 不作为期望。
fn created_expectation(field: &Value) -> Value {
    let mut out = Map::new();
    if let Some(m) = field.as_object() {
        for (k, v) in m {
            if k == "description" && (v.is_null() || v.as_str() == Some("")) {
                continue;
            }
            if k == "config" && (v.is_null() || v.as_object().is_some_and(Map::is_empty)) {
                continue;
            }
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

async fn read_fields_by_ids(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    ids: &[String],
) -> Result<Vec<Value>, String> {
    let mut fields = Vec::new();
    let mut start = 0;
    loop {
        let end = (start + 10).min(ids.len());
        let mut args = json!({"baseId": base, "tableId": table});
        if !ids.is_empty() {
            args["fieldIds"] = json!(ids[start..end]);
        }
        let raw = rd(bot, MAIN, "get_fields", args)
            .await
            .map_err(|e| e.message)?;
        let Some(page) = receipt_data(&raw).get("fields").and_then(Value::as_array) else {
            return Err("get_fields response has no fields array".into());
        };
        fields.extend(page.iter().cloned());
        if end == ids.len() {
            return Ok(fields);
        }
        start += 10;
    }
}

fn match_created_fields(
    actual: &[Value],
    ids: &[String],
    expected: &[Value],
) -> Result<(), String> {
    if actual.is_empty() {
        return Err("created table has no readable fields yet".into());
    }
    let mut seen = HashSet::new();
    for f in actual {
        let id = sv(f, &["fieldId"]);
        if id.trim().is_empty() || !seen.insert(id) {
            return Err("get_fields returned a missing or duplicate fieldId".into());
        }
    }
    for (i, want) in expected.iter().enumerate() {
        let matches: Vec<&Value> = actual
            .iter()
            .filter(|f| {
                if ids.is_empty() {
                    f.get("fieldName") == want.get("fieldName")
                } else {
                    sv(f, &["fieldId"]) == ids[i]
                }
            })
            .collect();
        if matches.len() != 1 || !declared_matches(matches[0], &created_expectation(want)) {
            return Err(format!(
                "fields[{i}] ({}) is missing, ambiguous or differs from the requested structure",
                want.get("fieldName").cloned().unwrap_or(Value::Null)
            ));
        }
    }
    Ok(())
}

/// dws `callAitableCreateWithWait`（`table create` / `field create` 原子命令的 `--wait`）。
pub(super) async fn create_with_wait(
    bot: &DingTalkBot,
    label: &str,
    tool: &str,
    args: Value,
    fields: &[Value],
    wait: bool,
    wait_timeout: Option<u64>,
) -> ApiResult {
    let seconds = wait_timeout.unwrap_or(30);
    if !(1..=120).contains(&seconds) {
        return err_result(
            MAIN,
            tool,
            &verr("--wait-timeout must be between 1 and 120 seconds"),
        );
    }
    if wait_timeout.is_some() && !wait {
        return err_result(MAIN, tool, &verr("--wait-timeout requires --wait"));
    }
    let to = json!({"baseId": args.get("baseId"), "tableId": args.get("tableId")});
    let meta = WriteMeta::new(label).to(to);
    if !wait || bot.options().dry_run {
        return bot.write(meta, MAIN, tool, Ok(args)).await;
    }
    let r = bot.write(meta, MAIN, tool, Ok(args.clone())).await;
    if !r.ok {
        let e = DtError::api(format!(
            "创建请求的执行结果不明；可能已创建成功，禁止重复创建（用 aitable().get_tables / aitable().get_fields 只读核对）: {}",
            r.error.clone().unwrap_or_default()
        ))
        .with_code("create_outcome_unknown");
        return ApiResult {
            tool: r.tool.clone(),
            arguments: r.arguments.clone(),
            ..ApiResult::err(&e)
        };
    }
    let mut receipt = r.data.clone().unwrap_or(Value::Null);
    let data = receipt_data(&receipt).clone();
    let base = sv(&args, &["baseId"]);
    let table = if tool == "create_table" {
        sv(&data, &["tableId"])
    } else {
        sv(&args, &["tableId"])
    };
    let mut ids: Vec<String> = Vec::new();
    let mut err: Option<String> = None;
    if table.trim().is_empty() {
        err = Some("creation receipt has no tableId".into());
    } else if tool == "create_fields" {
        match created_field_ids(&data, fields.len()) {
            Ok(v) => ids = v,
            Err(e) => err = Some(e),
        }
    }
    if err.is_none() {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let interval = Duration::from_secs(1).min(Duration::from_secs(seconds) / 4);
        let mut consecutive = 0;
        let mut last: Option<String> = None;
        loop {
            if Instant::now() >= deadline {
                err = Some(format!(
                    "context deadline exceeded; last observation: {}",
                    last.unwrap_or_default()
                ));
                break;
            }
            let obs = match read_fields_by_ids(bot, &base, &table, &ids).await {
                Ok(actual) => match_created_fields(&actual, &ids, fields),
                Err(e) => Err(e),
            };
            match obs {
                Ok(()) => {
                    consecutive += 1;
                    if consecutive == 2 {
                        break;
                    }
                    last = None;
                }
                Err(e) => {
                    consecutive = 0;
                    last = Some(e);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left < interval {
                sleep(left).await;
                err = Some(format!(
                    "context deadline exceeded; last observation: {}",
                    last.unwrap_or_default()
                ));
                break;
            }
            sleep(interval).await;
        }
    }
    if let Some(e) = err {
        let de = DtError::api("创建已发起，但字段结构尚未确认可读；不要重复创建（保留 receipt，用 field get / table get 只读核对）")
            .with_code("create_readback_unconfirmed");
        return ApiResult {
            data: Some(json!({
                "receipt": receipt, "baseId": base, "tableId": table,
                "fieldIds": ids, "readiness": "unconfirmed", "readbackError": e,
            })),
            tool: r.tool.clone(),
            arguments: r.arguments.clone(),
            ..ApiResult::err(&de)
        };
    }
    let readiness = json!({"status": "observed", "consecutiveReads": 2});
    match receipt.get_mut("data") {
        Some(Value::Object(d)) => {
            d.insert("readiness".into(), readiness);
        }
        _ => {
            if let Value::Object(m) = &mut receipt {
                m.insert("readiness".into(), readiness);
            }
        }
    }
    ApiResult {
        data: Some(receipt),
        ..r
    }
}

/* ------------------------------------------------------------------ */
/* table copy 的记录读写（dws record_batch / record_query_all /         */
/* record_write_reconcile 的简化移植）                                  */
/* ------------------------------------------------------------------ */

const RECORD_PAGE: usize = 20;
const RECORD_BATCH: usize = 100;
const MAX_COMPOSITE_RECORDS: i64 = 10000;

/// dws `findRecords`。
fn find_records(data: &Value) -> Option<Vec<Value>> {
    let obj = data.as_object()?;
    if let Some(raw) = obj.get("records") {
        let list = raw.as_array()?;
        if list.iter().all(Value::is_object) {
            return Some(list.clone());
        }
        return None;
    }
    for k in ["data", "result"] {
        if let Some(n @ Value::Object(_)) = obj.get(k) {
            if let Some(r) = find_records(n) {
                return Some(r);
            }
        }
    }
    None
}

fn response_has_more(data: &Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    if obj.get("hasMore").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    for k in ["nextCursor", "cursor"] {
        if let Some(s) = obj.get(k).and_then(Value::as_str) {
            let t = s.trim();
            if !t.is_empty() && !t.starts_with("error-v1:") {
                return true;
            }
        }
    }
    ["data", "result", "pagination", "page"].iter().any(|k| {
        obj.get(*k)
            .is_some_and(|n| n.is_object() && response_has_more(n))
    })
}

fn response_cursor(data: &Value) -> String {
    let Some(obj) = data.as_object() else {
        return String::new();
    };
    for k in ["nextCursor", "next_cursor", "cursor"] {
        if let Some(s) = obj
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            let t = s.trim();
            return if t.starts_with("error-v1:") {
                String::new()
            } else {
                t.to_string()
            };
        }
    }
    for k in ["data", "result", "pagination", "page"] {
        if let Some(n @ Value::Object(_)) = obj.get(k) {
            let c = response_cursor(n);
            if !c.is_empty() {
                return c;
            }
        }
    }
    String::new()
}

fn guard_cursor(data: &Value) -> bool {
    let Some(obj) = data.as_object() else {
        return false;
    };
    for k in ["nextCursor", "next_cursor", "cursor"] {
        if obj
            .get(k)
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().starts_with("error-v1:"))
        {
            return true;
        }
    }
    ["data", "result", "pagination", "page"]
        .iter()
        .any(|k| obj.get(*k).is_some_and(guard_cursor))
}

/// dws `queryAllRecords`：按 20 条分页读完整表；超过上限、游标循环、重复 recordId 都失败。
async fn query_all_records(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    max: usize,
) -> Result<Vec<Value>, String> {
    let mut all = Vec::new();
    let mut cursor = String::new();
    let mut seen_cursor = HashSet::new();
    let mut seen_ids = HashSet::new();
    let mut empty_pages = 0;
    let mut page = 0usize;
    loop {
        let mut req = json!({"baseId": base, "tableId": table, "limit": RECORD_PAGE});
        if !cursor.is_empty() {
            req["cursor"] = json!(cursor);
        }
        let data = rd(bot, MAIN, "query_records", req)
            .await
            .map_err(|e| e.message)?;
        if guard_cursor(&data) {
            return Err(
                "query_records 返回了不可续读的保护游标（error-v1:），无法证明完整性".into(),
            );
        }
        let Some(records) = find_records(&data) else {
            return Err(format!(
                "query_records page {} is missing the records collection",
                page + 1
            ));
        };
        for r in &records {
            let id = record_id(r);
            if id.is_empty() {
                return Err(format!(
                    "query_records page {} is missing recordId",
                    page + 1
                ));
            }
            if !seen_ids.insert(id) {
                return Err(format!(
                    "query_records page {} repeats a recordId from an earlier page; completeness cannot be established",
                    page + 1
                ));
            }
        }
        let n = records.len();
        all.extend(records);
        if all.len() > max {
            return Err(format!("query matched more than the allowed {max} records"));
        }
        if !response_has_more(&data) {
            return Ok(all);
        }
        if n == 0 {
            empty_pages += 1;
            if empty_pages >= 3 {
                return Err(format!(
                    "query_records made no progress for {empty_pages} consecutive pages"
                ));
            }
        } else {
            empty_pages = 0;
        }
        let next = response_cursor(&data);
        if next.is_empty() {
            return Err(format!(
                "query_records page {} reports more data but no next cursor",
                page + 1
            ));
        }
        if !seen_cursor.insert(next.clone()) {
            return Err(format!("query_records cursor cycle detected at {next:?}"));
        }
        cursor = next;
        page += 1;
    }
}

/// dws `createdRecordIDs`：在含 created / newRecordIds 的上下文里收集记录 ID。
fn created_record_ids(data: &Value) -> Vec<String> {
    fn walk(v: &Value, ctx: bool, seen: &mut HashSet<String>, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                if ctx {
                    let id = record_id(v);
                    if !id.is_empty() && seen.insert(id.clone()) {
                        out.push(id);
                    }
                }
                for (k, child) in m {
                    let l = k.to_lowercase();
                    walk(
                        child,
                        ctx || l.contains("created") || l == "newrecordids",
                        seen,
                        out,
                    );
                }
            }
            Value::Array(a) => {
                for child in a {
                    if ctx {
                        if let Some(s) = child.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            if seen.insert(s.to_string()) {
                                out.push(s.to_string());
                            }
                            continue;
                        }
                    }
                    walk(child, ctx, seen, out);
                }
            }
            _ => {}
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    walk(data, false, &mut seen, &mut out);
    out
}

fn unique_valid(ids: &[String], expected: usize) -> bool {
    let mut seen = HashSet::new();
    ids.iter()
        .all(|id| !id.trim().is_empty() && id == id.trim() && seen.insert(id.clone()))
        && expected > 0
        && ids.len() == expected
}

/// dws `createRecordsReconciled`：一次写入 + 不确定时只读对账（`get_record_write_result`），绝不重写。
async fn create_records_reconciled(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    records: Vec<Value>,
) -> (Vec<String>, String, Option<String>) {
    let token = uuid::Uuid::new_v4().to_string();
    let n = records.len();
    let w = wr(
        bot,
        "aitable 复制记录",
        "create_records",
        json!({"baseId": base, "tableId": table}),
        json!({"baseId": base, "tableId": table, "records": records, "clientToken": token}),
    )
    .await;
    let data = w.as_ref().ok().cloned().unwrap_or(Value::Null);
    let mut ids = created_record_ids(&data);
    if ids.is_empty() {
        if let Some(r) = find_records(&data) {
            ids = r.iter().map(record_id).filter(|s| !s.is_empty()).collect();
        }
    }
    if w.is_ok() && unique_valid(&ids, n) {
        return (ids, token, None);
    }
    let write_err = w.err().map(|e| e.message).unwrap_or_default();
    let read = rd(
        bot,
        MAIN,
        "get_record_write_result",
        json!({"baseId": base, "tableId": table, "clientToken": token}),
    )
    .await;
    let read_err = match read {
        Ok(v) => {
            let body = response_object(&v);
            if sv(body, &["baseId"]) != base
                || sv(body, &["tableId"]) != table
                || sv(body, &["clientToken"]) != token
            {
                "write reconciliation identifies a different request".to_string()
            } else {
                match body.get("state").and_then(Value::as_str) {
                    Some("applied") => {
                        let got: Option<Vec<String>> = body
                            .get("recordIds")
                            .and_then(Value::as_array)
                            .and_then(|a| {
                                a.iter().map(|x| x.as_str().map(str::to_string)).collect()
                            });
                        match got {
                            Some(g)
                                if !g.is_empty()
                                    && g.len() <= RECORD_BATCH
                                    && unique_valid(&g, g.len()) =>
                            {
                                if g.len() == n {
                                    return (g, token, None);
                                }
                                let m = g.len();
                                return (g, token, Some(format!(
                                    "write reconciliation found {m} of {n} records; inspect IDs before continuing"
                                )));
                            }
                            _ => "write reconciliation lacks a bounded recordIds collection".into(),
                        }
                    }
                    Some("unknown") => "write reconciliation state is unknown".into(),
                    _ => "write reconciliation has an unsupported state".into(),
                }
            }
        }
        Err(e) => e.message,
    };
    (ids, token.clone(), Some(format!(
        "create_records outcome is unknown (clientToken {token}); reconcile without repeating the write: {read_err}; original receipt: {write_err}"
    )))
}

async fn query_records_by_ids(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    ids: &[String],
) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for chunk in ids.chunks(RECORD_PAGE) {
        let data = rd(
            bot,
            MAIN,
            "query_records",
            json!({"baseId": base, "tableId": table, "recordIds": chunk, "limit": chunk.len()}),
        )
        .await
        .map_err(|e| e.message)?;
        let Some(records) = find_records(&data) else {
            return Err("query_records response is missing the records collection".into());
        };
        let want: HashSet<&String> = chunk.iter().collect();
        for r in &records {
            if !want.contains(&record_id(r)) {
                return Err("query_records returned a record outside the requested IDs".into());
            }
        }
        out.extend(records);
    }
    Ok(out)
}

fn empty_cell(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

/// 单元格读回比较（dws `verifyRecordCells` 的简化：声明子集匹配，空值允许缺失，
/// 对象数组按 id / name / userId 等身份键比较）。
fn cell_matches(got: Option<&Value>, want: &Value) -> bool {
    let Some(got) = got else {
        return empty_cell(want);
    };
    if declared_matches(got, want) {
        return true;
    }
    if empty_cell(want) && empty_cell(got) {
        return true;
    }
    if let (Value::Array(g), Value::Array(w)) = (got, want) {
        if g.len() != w.len() {
            return false;
        }
        let key = |x: &Value| -> String {
            match x {
                Value::Object(_) => {
                    let k = sv(
                        x,
                        &[
                            "id",
                            "userId",
                            "uid",
                            "resourceId",
                            "fileToken",
                            "recordId",
                            "name",
                        ],
                    );
                    if k.is_empty() {
                        x.to_string()
                    } else {
                        k
                    }
                }
                other => other.to_string(),
            }
        };
        let mut a: Vec<String> = g.iter().map(key).collect();
        let mut b: Vec<String> = w.iter().map(key).collect();
        a.sort();
        b.sort();
        return a == b;
    }
    if let (Value::Object(_), Value::Object(_)) = (got, want) {
        let k = |x: &Value| sv(x, &["id", "name", "text", "value"]);
        return !k(want).is_empty() && k(got) == k(want);
    }
    false
}

fn match_created_cells(expected: &[Value], actual: &[Value]) -> Result<(), String> {
    if actual.len() != expected.len() {
        return Err(format!(
            "read-back returned {} created records, want {}",
            actual.len(),
            expected.len()
        ));
    }
    let mut used = vec![false; actual.len()];
    for want in expected {
        let empty = Map::new();
        let cells = want
            .get("cells")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let hit = actual.iter().enumerate().position(|(i, got)| {
            !used[i]
                && got
                    .get("cells")
                    .and_then(Value::as_object)
                    .is_some_and(|gc| cells.iter().all(|(fid, w)| cell_matches(gc.get(fid), w)))
        });
        match hit {
            Some(i) => used[i] = true,
            None => {
                return Err(format!(
                    "no created read-back record matches cells {}",
                    Value::Object(cells.clone())
                ))
            }
        }
    }
    Ok(())
}

const COPY_UNSUPPORTED: [(&str, &str); 9] = [
    ("creator", "system field"),
    ("lastModifier", "system field"),
    ("createdTime", "system field"),
    ("lastModifiedTime", "system field"),
    (
        "formula",
        "formula references field names and may be unsupported by the service",
    ),
    (
        "filterUp",
        "lookup configuration contains source field/table IDs",
    ),
    ("lookup", "lookup configuration contains source field IDs"),
    (
        "unidirectionalLink",
        "link configuration contains a source table ID",
    ),
    (
        "bidirectionalLink",
        "link configuration contains a source table ID and creates a reverse field",
    ),
];

fn unsupported_reason(ty: &str) -> Option<&'static str> {
    COPY_UNSUPPORTED
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(ty))
        .map(|(_, r)| *r)
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl crate::products::AitableApi<'_> {
    /// 批量获取数据表的表级信息、字段目录与视图目录（dws `aitable +table-get` / `aitable table get` / `table list`）。
    ///
    /// `table_ids` 为空时返回全部表；每项可逗号分隔，单次最多 10 个（服务端校验）。
    pub async fn get_tables(&self, base_id: &str, table_ids: &[String]) -> ApiResult {
        let base = match req(base_id, "base-id") {
            Ok(b) => b,
            Err(e) => return err_result(MAIN, "get_tables", &e),
        };
        let mut a = json!({"baseId": base});
        let ids = id_list(table_ids);
        if !ids.is_empty() {
            a["tableIds"] = json!(ids);
        }
        self.read(MAIN, "get_tables", a).await
    }

    /// 在 Base 中新建数据表（可附带初始字段）（dws `aitable table create`，含 `--wait`）。
    pub async fn create_table(&self, o: AitableTableCreateOptions) -> ApiResult {
        let tool = "create_table";
        let prepared = (|| -> DtResult<(Value, Vec<Value>)> {
            let base = req(&o.base_id, "base-id")?;
            let name = req(&o.name, "name")?;
            if o.fields.is_null() {
                return Err(verr("--fields 不能为空"));
            }
            let fields = parse_fields_json(&o.fields)?;
            validate_field_definitions(&fields)?;
            let mut a = json!({"baseId": base, "tableName": name, "fields": fields});
            if let Some(d) = o.description.as_deref().filter(|d| !d.is_empty()) {
                a["description"] = json!(d);
            }
            Ok((a, fields))
        })();
        match prepared {
            Ok((args, fields)) => {
                create_with_wait(
                    self,
                    "aitable 创建数据表",
                    tool,
                    args,
                    &fields,
                    o.wait,
                    o.wait_timeout,
                )
                .await
            }
            Err(e) => err_result(MAIN, tool, &e),
        }
    }

    /// 更新数据表名称 / 备注 / 行命名规则（dws `aitable +table-update` / `aitable table update`）。
    ///
    /// 三项至少给一项非空；返回 MCP 回执的 `data`，`verificationStatus=pending` 时需只读核对。
    pub async fn update_table(&self, o: AitableTableUpdateOptions) -> ApiResult {
        let tool = "update_table";
        let args = (|| -> DtResult<Value> {
            let mut a = json!({"baseId": req(&o.base_id, "base-id")?, "tableId": req(&o.table_id, "table-id")?});
            let given = [&o.name, &o.description, &o.record_name_key]
                .iter()
                .any(|v| v.as_deref().is_some_and(|s| !s.is_empty()));
            if !given {
                return Err(verr(
                    "--name / --description / --record-name-key 至少指定一项",
                ));
            }
            for (k, v) in [
                ("newTableName", &o.name),
                ("description", &o.description),
                ("recordNameKey", &o.record_name_key),
            ] {
                if let Some(v) = v {
                    a[k] = json!(v);
                }
            }
            Ok(a)
        })();
        let snapshot = args.as_ref().ok().cloned().unwrap_or(Value::Null);
        let r = self
            .write(
                WriteMeta::new("aitable 更新数据表")
                    .to(json!({"baseId": o.base_id, "tableId": o.table_id})),
                MAIN,
                tool,
                args,
            )
            .await;
        navigation_result(tool, &snapshot, r)
    }

    /// 删除数据表（不可逆）（dws `aitable +table-delete` / `aitable table delete`）。
    pub async fn delete_table(
        &self,
        base_id: &str,
        table_id: &str,
        reason: Option<&str>,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({"baseId": req(base_id, "base-id")?, "tableId": req(table_id, "table-id")?, "confirm": true});
            if let Some(r) = reason {
                a["reason"] = json!(r);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("aitable 删除数据表")
                .to(json!({"baseId": base_id, "tableId": table_id})),
            MAIN,
            "delete_table",
            args,
        )
        .await
    }

    /// 在已有 Base 中一次创建数据表和字段，按 15 个分片并读回验证（dws `aitable +table-bootstrap`）。
    ///
    /// `fields`：字段数组（或其 JSON 字符串），最多 100 个，字段对象只允许 fieldName / type / config / description / aiConfig。
    pub async fn bootstrap_table(
        &self,
        base_id: &str,
        name: &str,
        fields: &Value,
    ) -> ApiResult {
        let tool = "create_table";
        let prepared = (|| -> DtResult<(String, String, Vec<Value>)> {
            let base = req(base_id, "base-id")?;
            let name = req(name, "name")?;
            let fields = parse_bootstrap_fields(fields)?;
            validate_create_table_capabilities(&fields, "--fields").map_err(verr)?;
            Ok((base, name, fields))
        })();
        let (base, name, fields) = match prepared {
            Ok(p) => p,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let mut c = Composite::new("table_bootstrap");
        c.requested = fields.len();
        c.resolved.insert("baseId".into(), json!(base));
        c.resolved.insert("tableName".into(), json!(name));
        c.plan.push(Value::Object(step_n(
            1,
            "create and verify table",
            tool,
            "planned",
            0,
            fields.len(),
        )));
        if self.options().dry_run {
            return c.planned(tool);
        }
        let initial = fields.len().min(15);
        let create = wr(
            self,
            "aitable 建表",
            tool,
            json!({"baseId": base, "name": name}),
            json!({"baseId": base, "tableName": name, "fields": fields[..initial]}),
        )
        .await;
        let create_data = create.as_ref().ok().cloned().unwrap_or(Value::Null);
        let table_id = find_string(&create_data, &["tableId", "sheetId"]);
        let mut err: Option<String> = match &create {
            Err(e) => Some(e.message.clone()),
            Ok(_) if table_id.is_empty() => Some("create_table response is missing tableId".into()),
            _ => None,
        };
        let mut nav = Map::new();
        let mut read_fields = Vec::new();
        if err.is_none() {
            let mut offset = initial;
            while offset < fields.len() {
                let end = (offset + 15).min(fields.len());
                if let Err(e) = wr(
                    self,
                    "aitable 建表字段",
                    "create_fields",
                    json!({"baseId": base, "tableId": table_id}),
                    json!({"baseId": base, "tableId": table_id, "fields": fields[offset..end]}),
                )
                .await
                {
                    c.warnings.push(format!(
                        "create_fields offset {offset} returned an error; final read-back decides success: {}",
                        e.message
                    ));
                }
                offset = end;
            }
            let (table, rf, e) = read_created_table(self, &base, &table_id).await;
            err = e;
            if let Some(t) = table {
                preserve_nav(&mut nav, &t);
                preserve_nav(&mut nav, response_object(&create_data));
                read_fields = rf;
                if err.is_none() {
                    err = verify_declared_fields(&read_fields, &fields).err();
                }
            }
        }
        if !table_id.is_empty() {
            c.resolved.insert("tableId".into(), json!(table_id));
            c.effects
                .push(json!({"tool": tool, "baseId": base, "tableId": table_id, "name": name}));
            c.next = format!("aitable().get_tables(base_id={base:?}, table_ids=[{table_id:?}])");
        }
        if let Some(e) = err {
            if table_id.is_empty() {
                c.status = "unknown".into();
                c.checkpoint = Some(
                    json!({"step": "resolve table by exact name before retrying", "baseId": base, "tableName": name}),
                );
            } else {
                c.status = "partial_success".into();
                c.checkpoint = Some(
                    json!({"step": "verify or repair table fields", "baseId": base, "tableId": table_id}),
                );
            }
            return c.fail(tool, e, false);
        }
        c.completed = fields.len();
        let mut s = step_n(
            1,
            "create and verify table",
            tool,
            "completed",
            0,
            fields.len(),
        );
        s.insert(
            "result".into(),
            json!({"tableId": table_id, "fieldCount": read_fields.len()}),
        );
        c.steps.push(Value::Object(s));
        c.verification = Some(
            json!({"status": "verified", "baseId": base, "tableId": table_id, "fieldCount": read_fields.len()}),
        );
        let r = c.result_mut();
        r.insert("baseId".into(), json!(base));
        r.insert("tableId".into(), json!(table_id));
        r.insert("tableName".into(), json!(name));
        r.insert("fields".into(), Value::Array(read_fields));
        preserve_nav(r, &Value::Object(nav));
        c.next.clear();
        c.success(tool)
    }

    /// 跨 Base 复制一张表的可重建字段结构，可选复制全部记录（dws `aitable +table-copy`）。
    ///
    /// 系统 / 公式 / 查找 / 关联字段跳过并写入 warnings（`strict_fields` 时直接失败）；记录按 100 条一批写入，
    /// 每批带 clientToken、写后按 ID 读回核对，失败时 checkpoint 给出 `nextRecordOffset`，不要整体重跑。
    pub async fn copy_table(&self, o: AitableTableCopyOptions) -> ApiResult {
        let tool = "create_table";
        let prepared = (|| -> DtResult<(String, String, String, String, i64)> {
            let max = o.max_records.unwrap_or(MAX_COMPOSITE_RECORDS);
            let p = (
                req(&o.source_base_id, "source-base-id")?,
                req(&o.source_table_id, "source-table-id")?,
                req(&o.target_base_id, "target-base-id")?,
                req(&o.new_name, "new-name")?,
                max,
            );
            if !(1..=MAX_COMPOSITE_RECORDS).contains(&max) {
                return Err(verr(format!(
                    "--max-records 必须在 1..{MAX_COMPOSITE_RECORDS}"
                )));
            }
            Ok(p)
        })();
        let (sb, st, tb, new_name, max) = match prepared {
            Ok(p) => p,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let src = match rd(
            self,
            MAIN,
            "get_fields",
            json!({"baseId": sb, "tableId": st}),
        )
        .await
        {
            Ok(d) => d,
            Err(e) => return err_result(MAIN, "get_fields", &e),
        };
        let Some(source_fields) = find_named_list(&src, &["fields", "fieldList"]) else {
            return err_result(
                MAIN,
                "get_fields",
                &aerr(
                    "invalid_response",
                    "source get_fields response is missing the fields collection",
                ),
            );
        };
        let mut create_fields = Vec::new();
        let mut copied = Vec::new();
        let mut warnings = Vec::new();
        for f in &source_fields {
            let (id, name, ty) = (
                sv(f, &["fieldId", "id"]),
                sv(f, &["fieldName", "name"]),
                sv(f, &["type", "fieldType"]),
            );
            if id.is_empty() || name.is_empty() || ty.is_empty() {
                return err_result(
                    MAIN,
                    "get_fields",
                    &aerr(
                        "invalid_response",
                        "source field is missing fieldId, fieldName, or type",
                    ),
                );
            }
            if let Some(reason) = unsupported_reason(&ty) {
                warnings.push(format!("skipped field {name:?} ({ty}): {reason}"));
                continue;
            }
            let mut decl = json!({"fieldName": name, "type": ty});
            for k in ["config", "aiConfig"] {
                if let Some(v) = f.get(k) {
                    decl[k] = v.clone();
                }
            }
            create_fields.push(decl);
            copied.push(f.clone());
        }
        if o.strict_fields && !warnings.is_empty() {
            let e = verr("源表含无法安全重建的字段；strict-fields 模式未创建目标表")
                .with_code("table_copy_unsupported_fields");
            return err_with_data(MAIN, tool, &e, json!({"warnings": warnings}));
        }
        if let Err(m) = validate_create_table_capabilities(&create_fields, "source fields") {
            return err_result(
                MAIN,
                tool,
                &verr(m).with_code("table_copy_unsupported_fields"),
            );
        }
        let mut source_records = Vec::new();
        if o.include_records {
            match query_all_records(self, &sb, &st, max as usize).await {
                Ok(r) => source_records = r,
                Err(e) => {
                    return err_result(MAIN, "query_records", &aerr("record_query_incomplete", e))
                }
            }
        }
        let mut c = Composite::new("table_copy");
        c.requested = source_records.len();
        for (k, v) in [
            ("sourceBaseId", &sb),
            ("sourceTableId", &st),
            ("targetBaseId", &tb),
        ] {
            c.resolved.insert(k.into(), json!(v));
        }
        c.warnings = warnings;
        c.plan.push(Value::Object(step_n(
            1,
            "create target table",
            tool,
            "planned",
            0,
            create_fields.len(),
        )));
        if !source_records.is_empty() {
            c.plan.push(Value::Object(step_n(
                2,
                "copy records",
                "create_records",
                "planned",
                0,
                source_records.len(),
            )));
        }
        if self.options().dry_run {
            c.result_mut()
                .insert("fieldCount".into(), json!(create_fields.len()));
            c.result_mut()
                .insert("recordCount".into(), json!(source_records.len()));
            return c.planned(tool);
        }
        let initial = create_fields.len().min(15);
        let create = wr(
            self,
            "aitable 复制数据表",
            tool,
            json!({"baseId": tb, "name": new_name}),
            json!({"baseId": tb, "tableName": new_name, "fields": create_fields[..initial]}),
        )
        .await;
        let target_table = create
            .as_ref()
            .map(|d| find_string(d, &["tableId", "sheetId"]))
            .unwrap_or_default();
        if create.is_err() || target_table.is_empty() {
            let msg = match create {
                Err(e) => e.message,
                Ok(_) => "create_table response is missing target tableId".into(),
            };
            c.status = "unknown".into();
            c.checkpoint =
                Some(json!({"nextStep": "locate the target table by exact name before retrying"}));
            return c.fail(tool, msg, false);
        }
        c.resolved
            .insert("targetTableId".into(), json!(target_table));
        c.effects
            .push(json!({"tool": tool, "baseId": tb, "tableId": target_table}));
        let mut offset = initial;
        while offset < create_fields.len() {
            let end = (offset + 15).min(create_fields.len());
            if let Err(e) = wr(
                self,
                "aitable 复制字段",
                "create_fields",
                json!({"baseId": tb, "tableId": target_table}),
                json!({"baseId": tb, "tableId": target_table, "fields": create_fields[offset..end]}),
            )
            .await
            {
                c.warnings.push(format!(
                    "create_fields offset {offset} returned an error; final schema verification decides success: {}",
                    e.message
                ));
            }
            offset = end;
        }
        let target_fields = match rd(
            self,
            MAIN,
            "get_fields",
            json!({"baseId": tb, "tableId": target_table}),
        )
        .await
        {
            Ok(d) => match find_named_list(&d, &["fields", "fieldList"]) {
                Some(f) => verify_declared_fields(&f, &create_fields).map(|_| f),
                None => Err("target field read-back is missing the fields collection".into()),
            },
            Err(e) => Err(e.message),
        };
        let target_fields = match target_fields {
            Ok(f) => f,
            Err(e) => {
                c.status = "partial_success".into();
                c.checkpoint =
                    Some(json!({"targetTableId": target_table, "step": "repair target fields"}));
                return c.fail(tool, e, false);
            }
        };
        let mut s = step_n(
            1,
            "create target table",
            tool,
            "completed",
            0,
            create_fields.len(),
        );
        s.insert("result".into(), json!({"tableId": target_table}));
        c.steps.push(Value::Object(s));
        // dws mapCopiedFieldIDs
        let mut by_name: HashMap<String, String> = HashMap::new();
        for f in &target_fields {
            let (name, id) = (sv(f, &["fieldName", "name"]), sv(f, &["fieldId", "id"]));
            if !name.is_empty() && !id.is_empty() {
                if by_name.contains_key(&name) {
                    c.status = "partial_success".into();
                    c.checkpoint = Some(
                        json!({"targetTableId": target_table, "step": "resolve field mapping"}),
                    );
                    return c.fail(
                        tool,
                        format!("target has duplicate field name {name:?}"),
                        false,
                    );
                }
                by_name.insert(name, id);
            }
        }
        let mut field_map: HashMap<String, String> = HashMap::new();
        for f in &copied {
            let name = sv(f, &["fieldName", "name"]);
            match by_name.get(&name) {
                Some(t) => {
                    field_map.insert(sv(f, &["fieldId", "id"]), t.clone());
                }
                None => {
                    c.status = "partial_success".into();
                    c.checkpoint = Some(
                        json!({"targetTableId": target_table, "step": "resolve field mapping"}),
                    );
                    return c.fail(
                        tool,
                        format!("target is missing copied field {name:?}"),
                        false,
                    );
                }
            }
        }
        let mut created_count = 0;
        let mut offset = 0;
        while offset < source_records.len() {
            let end = (offset + RECORD_BATCH).min(source_records.len());
            let mut batch = Vec::with_capacity(end - offset);
            for rec in &source_records[offset..end] {
                let Some(cells) = rec.get("cells").and_then(Value::as_object) else {
                    return c.fail(
                        tool,
                        format!("source record {} is missing cells", record_id(rec)),
                        false,
                    );
                };
                let mut target_cells = Map::new();
                for (sf, v) in cells {
                    if let Some(tf) = field_map.get(sf).filter(|t| !t.is_empty()) {
                        target_cells.insert(tf.clone(), v.clone());
                    }
                }
                batch.push(json!({"cells": target_cells}));
            }
            let (ids, token, write_err) =
                create_records_reconciled(self, &tb, &target_table, batch.clone()).await;
            if !ids.is_empty() {
                c.effects.push(json!({"tool": "create_records", "offset": offset, "clientToken": token, "recordIds": ids}));
            }
            if let Some(e) = write_err {
                c.status = "partial_success".into();
                c.completed = created_count;
                c.failed = source_records.len() - created_count;
                c.checkpoint = Some(
                    json!({"targetTableId": target_table, "nextRecordOffset": offset, "clientToken": token, "createdRecordIds": ids, "nextStep": "reconcile this token; do not rerun table-copy or recreate this batch"}),
                );
                c.next = format!("get_record_write_result(base_id={tb:?}, table_id={target_table:?}, client_token={token:?})");
                return c.fail(tool, e, false);
            }
            let mut verify_err = None;
            for (attempt, delay) in [250u64, 750, 1500, 0].iter().enumerate() {
                match query_records_by_ids(self, &tb, &target_table, &ids).await {
                    Err(e) => {
                        verify_err = Some(e);
                        break;
                    }
                    Ok(actual) => match match_created_cells(&batch, &actual) {
                        Ok(()) => {
                            verify_err = None;
                            break;
                        }
                        Err(e) => verify_err = Some(e),
                    },
                }
                if attempt < 3 {
                    sleep(Duration::from_millis(*delay)).await;
                }
            }
            if let Some(e) = verify_err {
                c.status = "partial_success".into();
                c.completed = created_count;
                c.failed = source_records.len() - created_count;
                c.checkpoint = Some(json!({
                    "targetTableId": target_table, "clientToken": token, "createdRecordIds": ids,
                    "nextRecordOffset": offset,
                    "nextStep": "verify the created record IDs and cells before copying any remaining records; do not rerun create_records for this batch",
                }));
                return c.fail(tool, e, false);
            }
            created_count = end;
            offset = end;
        }
        c.completed = created_count;
        c.verification = Some(
            json!({"status": "verified", "fieldCount": create_fields.len(), "recordCount": created_count}),
        );
        let r = c.result_mut();
        r.insert("targetBaseId".into(), json!(tb));
        r.insert("targetTableId".into(), json!(target_table));
        r.insert("fieldCount".into(), json!(create_fields.len()));
        r.insert("recordCount".into(), json!(created_count));
        c.success(tool)
    }
}
