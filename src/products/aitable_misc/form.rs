//! 表单：`+form-submit`（提交后按 rowId 精确读回核对）与 `form questions create|delete`。
//!
//! 移植自 dws `internal/shortcut/aitable/parity_form.go`（`executeParityForm` 的 submit 分支、`exactForm`）、
//! `record_batch.go`（`queryRecordsByIDs`）、`record_query_all.go`（`queryRecordWindow`、
//! `validateExactRecordQuery`、`explicitEmptyRecordQuery`、`responseCursor` 等）以及
//! `internal/helpers/aitable.go` 里 `form questions create|delete`（RunE 直接复用 field create / delete）。

use std::collections::HashSet;

use serde_json::{json, Value};

use super::cells::{record_id, verify_record};
use super::common::*;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};
use crate::products::aitable_base::AitableFieldCreateAtomicOptions;
use crate::products::oa::common::{rerr, verr};

/// dws `recordQueryServicePageSize`。
const SERVICE_PAGE: usize = 20;
/// dws `recordQueryMaxConsecutiveEmptyPages`。
const MAX_EMPTY_PAGES: usize = 3;

/// `submit_form_verified` 的参数（dws `aitable +form-submit`）。
#[derive(Debug, Clone, Default)]
pub struct AitableFormSubmitOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 准确的表单 View ID（必填）
    pub view_id: String,
    /// fieldId → 值 的非空 JSON 对象（或其 JSON 字符串）；提交已开启分享的表单，不代替匿名 token 路线
    pub value: Value,
}

/// `create_form_questions` 的参数（dws `aitable form questions create`，入参与 `field create` 一致）。
#[derive(Debug, Clone, Default)]
pub struct AitableFormQuestionsCreateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 待新增字段数组（或其 JSON 字符串），单次最多 15 个；与 `name` + `field_type` 二选一
    pub fields: Option<Value>,
    /// 单字段名称（dws `--name` / `--field-name`，配合 `field_type`）
    pub name: Option<String>,
    /// 单字段类型（dws `--type` / `--field-type`，配合 `name`）
    pub field_type: Option<String>,
    /// 单字段额外配置 JSON 对象（如 options）
    pub config: Option<Value>,
    /// 单字段 AI 配置 JSON 对象（如 outputType / prompt）
    pub ai_config: Option<Value>,
}

/// dws `resolveNamedList`：在信封里找列表，缺失 / 结构不对时报错（不当作空列表）。
fn resolve_named_list(
    op: &str,
    data: &Value,
    outer: &[&str],
    inner: &[&str],
) -> DtResult<Vec<Value>> {
    let Some(m) = data.as_object() else {
        return Err(DtError::api(format!(
            "{op} response is nil and does not establish a list result"
        )));
    };
    let mut invalid: Vec<String> = Vec::new();
    for key in outer {
        let Some(value) = m.get(*key) else { continue };
        if let Some(list) = value.as_array() {
            return Ok(list.clone());
        }
        let Some(env) = value.as_object() else {
            invalid.push(format!("{key}={}", type_name(value)));
            continue;
        };
        let mut found_inner = false;
        for ik in inner {
            let Some(iv) = env.get(*ik) else { continue };
            found_inner = true;
            if let Some(list) = iv.as_array() {
                return Ok(list.clone());
            }
            invalid.push(format!("{key}.{ik}={}", type_name(iv)));
        }
        if !found_inner {
            invalid.push(format!("{key} has no recognized collection"));
        }
    }
    if !invalid.is_empty() {
        return Err(DtError::api(format!(
            "{op} response has no valid list collection ([{}])",
            invalid.join(" ")
        )));
    }
    Err(DtError::api(format!(
        "{op} response is missing its list collection"
    )))
}

/// dws `exactForm`：list_form_views 目录里每项要有唯一身份，且包含目标 viewId。
async fn exact_form(bot: &DingTalkBot, base: &str, table: &str, id: &str) -> DtResult<Obj> {
    let raw = call(
        bot,
        HELPER,
        "list_form_views",
        json!({ "baseId": base, "tableId": table }),
    )
    .await?;
    let list = resolve_named_list(
        "list_form_views",
        &raw,
        &[
            "forms",
            "views",
            "formViews",
            "result",
            "data",
            "list",
            "items",
        ],
        &[
            "forms",
            "views",
            "formViews",
            "list",
            "items",
            "result",
            "data",
        ],
    )?;
    let mut selected = None;
    let mut seen: HashSet<String> = HashSet::new();
    for v in &list {
        let m = v.as_object();
        let key = m
            .map(|m| string_value(m, &["viewId", "view_id", "id"]))
            .unwrap_or_default();
        if m.is_none() || key.is_empty() || !seen.insert(key.clone()) {
            return Err(DtError::api("form directory lacks unique identities"));
        }
        if key == id {
            selected = m.cloned();
        }
    }
    selected.ok_or_else(|| DtError::api("requested form viewId is absent from its table"))
}

/// dws `responseCursor` / `responseGuardCursor`：guard=true 时只找 `error-v1:` 保护游标。
fn response_cursor(data: &Value, guard: bool) -> String {
    let Some(m) = data.as_object() else {
        return String::new();
    };
    for k in ["nextCursor", "next_cursor", "cursor"] {
        if let Some(s) = m.get(k).and_then(Value::as_str) {
            let t = s.trim();
            if t.is_empty() {
                continue;
            }
            let is_guard = t.starts_with("error-v1:");
            if guard && is_guard {
                return t.to_string();
            }
            if !guard {
                return if is_guard {
                    String::new()
                } else {
                    t.to_string()
                };
            }
        }
    }
    for k in ["data", "result", "pagination", "page"] {
        if let Some(n) = m.get(k).filter(|v| v.is_object()) {
            let c = response_cursor(n, guard);
            if !c.is_empty() {
                return c;
            }
        }
    }
    String::new()
}

/// dws `responseHasMore`。
fn response_has_more(data: &Value) -> bool {
    let Some(m) = data.as_object() else {
        return false;
    };
    if m.get("hasMore").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    for k in ["nextCursor", "cursor"] {
        if let Some(s) = m.get(k).and_then(Value::as_str) {
            let t = s.trim();
            if !t.is_empty() && !t.starts_with("error-v1:") {
                return true;
            }
        }
    }
    ["data", "result", "pagination", "page"].iter().any(|k| {
        m.get(*k)
            .is_some_and(|n| n.is_object() && response_has_more(n))
    })
}

/// dws `findRecords`：`records` 必须是对象数组；否则在 data / result 信封里找。
fn find_records(data: &Value) -> Option<Vec<Obj>> {
    let m = data.as_object()?;
    if let Some(raw) = m.get("records") {
        return raw
            .as_array()?
            .iter()
            .map(|it| it.as_object().cloned())
            .collect();
    }
    ["data", "result"]
        .iter()
        .find_map(|k| m.get(*k).filter(|v| v.is_object()).and_then(find_records))
}

/// dws `explicitEmptyRecordQuery`：只有完整成功信封 + 空 data 对象才算零命中。
fn explicit_empty(data: &Value) -> bool {
    let Some(m) = data.as_object() else {
        return false;
    };
    if m.get("success") != Some(&json!(true)) || m.get("status") != Some(&json!("success")) {
        return false;
    }
    if !m
        .get("data")
        .and_then(Value::as_object)
        .is_some_and(|d| d.is_empty())
    {
        return false;
    }
    match m.get("error") {
        None | Some(Value::Null) => true,
        Some(Value::Object(e)) => e.is_empty(),
        Some(_) => false,
    }
}

/// dws `queryRecordWindow`（无扫描策略）：按 20 条一页读取，最多 `limit` 条，校验游标与重复。
async fn query_window(bot: &DingTalkBot, params: &Value, limit: usize) -> DtResult<Vec<Obj>> {
    let mut request = params.clone();
    let mut cursor = String::new();
    let mut seen_cursors: HashSet<String> = HashSet::new();
    let mut seen_records: HashSet<String> = HashSet::new();
    let mut records: Vec<Obj> = Vec::new();
    let (mut pages, mut empty_pages) = (0usize, 0usize);
    while records.len() < limit {
        request["limit"] = json!(SERVICE_PAGE.min(limit - records.len()));
        match request.as_object_mut() {
            Some(r) if cursor.is_empty() => {
                r.remove("cursor");
            }
            Some(r) => {
                r.insert("cursor".into(), json!(cursor));
            }
            None => {}
        }
        let data = call(bot, MAIN, "query_records", request.clone()).await?;
        let guard = response_cursor(&data, true);
        if !guard.is_empty() {
            return Err(rerr(
                "non_resumable_cursor",
                format!("record pagination cannot continue: NON_RESUMABLE_ERROR_CURSOR（guard_cursor={guard}；丢弃已读结果）"),
            ));
        }
        let Some(page) = find_records(&data) else {
            if explicit_empty(&data) {
                return Ok(records);
            }
            return Err(DtError::api(format!(
                "query_records page {} is missing the records collection",
                pages + 1
            )));
        };
        for r in &page {
            let id = record_id(r);
            if id.is_empty() {
                return Err(DtError::api("query_records result is missing recordId"));
            }
            if !seen_records.insert(id) {
                return Err(DtError::api(
                    "query_records returned duplicate recordId across pages; completeness cannot be established",
                ));
            }
        }
        let n = page.len();
        records.extend(page);
        pages += 1;
        if !response_has_more(&data) {
            return Ok(records);
        }
        if n == 0 {
            empty_pages += 1;
            if empty_pages >= MAX_EMPTY_PAGES {
                return Err(DtError::api(format!(
                    "query_records made no progress for {empty_pages} consecutive pages"
                )));
            }
        } else {
            empty_pages = 0;
        }
        let next = response_cursor(&data, false);
        if next.is_empty() {
            return Err(DtError::api(format!(
                "query_records page {pages} reports more data but no next cursor"
            )));
        }
        if !seen_cursors.insert(next.clone()) {
            return Err(DtError::api(format!(
                "query_records cursor cycle detected at {next:?}"
            )));
        }
        cursor = next;
    }
    Ok(records)
}

/// dws `queryRecordsByIDs`：按 20 个 ID 分片精确读取，每片只能包含请求的 ID 且不重复。
async fn query_records_by_ids(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    ids: &[String],
) -> DtResult<Vec<Obj>> {
    let mut out = Vec::new();
    for chunk in ids.chunks(SERVICE_PAGE) {
        let params = json!({ "baseId": base, "tableId": table, "recordIds": chunk });
        let rows = query_window(bot, &params, chunk.len()).await?;
        let wanted: HashSet<&str> = chunk.iter().map(String::as_str).collect();
        let mut seen: HashSet<String> = HashSet::new();
        for (i, r) in rows.iter().enumerate() {
            let id = record_id(r);
            if id.is_empty() {
                return Err(DtError::api(format!(
                    "query_records exact-ID result {i} is missing recordId"
                )));
            }
            if !wanted.contains(id.as_str()) {
                return Err(DtError::api(format!(
                    "query_records exact-ID result contains unexpected recordId {id:?}"
                )));
            }
            if !seen.insert(id.clone()) {
                return Err(DtError::api(format!(
                    "query_records exact-ID result contains duplicate recordId {id:?}"
                )));
            }
        }
        out.extend(rows);
    }
    Ok(out)
}

/// `value`：JSON 对象或其 JSON 字符串（dws `parseJSONObject("value", ...)`），不能为空对象。
fn parse_value(v: &Value) -> DtResult<Obj> {
    let parsed = match v {
        Value::String(s) => serde_json::from_str::<Value>(s)
            .map_err(|e| verr(format!("--value JSON 解析失败: {e}")))?,
        other => other.clone(),
    };
    match parsed {
        Value::Object(m) if m.is_empty() => Err(verr("--value 不能为空对象")),
        Value::Object(m) => Ok(m),
        other => Err(verr(format!(
            "--value 必须是 JSON 对象，got {}",
            type_name(&other)
        ))),
    }
}

fn need(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(verr(format!("缺少必填参数 --{flag}")))
    } else {
        Ok(t.to_string())
    }
}

impl crate::products::AitableApi<'_> {
    /// 提交已分享表单并按返回 rowId 精确读回核对写入值（dws `aitable +form-submit`）。
    ///
    /// 流程：`aitable-helper/list_form_views` 确认 viewId 唯一存在 → `aitable/submit_form`
    /// （`value` 以 Go `json.Marshal` 的紧凑形式作为字符串发送）→ `aitable/query_records` 按 rowId 精确读回 →
    /// 逐单元格比较（数值 / 日期 / URL / 选项 / 附件的投影差异只在 `get_fields` 证明字段类型后接受）。
    /// 结果为 `aitable.composite.v1`：成功时 `result = {recordId, record}`、`verification.status=verified`；
    /// 提交后任何一步失败都返回 `ok=false`、`error_code=aitable_composite_unknown`，`data` 保留回执
    /// （含 `knownSideEffects` 里的 recordId）——记录可能已写入，不要重复提交。dry_run 时返回 `status=planned` 的计划。
    pub async fn submit_form_verified(&self, o: AitableFormSubmitOptions) -> ApiResult {
        const TOOL: &str = "submit_form";
        let prepared = (|| {
            let base = need(&o.base_id, "base-id")?;
            let table = need(&o.table_id, "table-id")?;
            let view = need(&o.view_id, "view-id")?;
            let values = parse_value(&o.value)?;
            Ok::<_, DtError>((base, table, view, values))
        })();
        let (base, table, view, values) = match prepared {
            Ok(p) => p,
            Err(e) => return fail_at(MAIN, TOOL, &e),
        };
        let args = json!({
            "baseId": base,
            "tableId": table,
            "viewId": view,
            "value": go_marshal(&Value::Object(values.clone())),
        });
        let mut res = Composite::new("form_submit");
        res.resolved.insert("baseId".into(), json!(base));
        res.resolved.insert("tableId".into(), json!(table));
        res.resolved.insert("viewId".into(), json!(view));
        res.plan = vec![json!({
            "index": 1, "name": "submit", "tool": TOOL, "status": "planned", "arguments": args,
        })];
        if self.options().dry_run {
            res.status = "planned".into();
            res.executed = false;
            return ApiResult {
                ok: true,
                dry_run: true,
                data: Some(res.to_value()),
                tool: Some(format!("{MAIN}/{TOOL}")),
                arguments: Some(args),
                ..Default::default()
            };
        }
        if let Err(e) = exact_form(self, &base, &table, &view).await {
            return fail_at(HELPER, "list_form_views", &e);
        }
        let written = self
            .write(
                WriteMeta::new("aitable 提交表单")
                    .to(json!({ "baseId": base, "tableId": table, "viewId": view })),
                MAIN,
                TOOL,
                Ok(args),
            )
            .await;
        let raw = match into_result(&written) {
            Ok(raw) => raw,
            Err(e) => return res.fail(MAIN, TOOL, &e, false),
        };
        let new_id = find_string_by_keys(&raw, &["rowId"]);
        if new_id.is_empty() {
            return res.fail(
                MAIN,
                TOOL,
                &DtError::api("submit response lacks rowId"),
                false,
            );
        }
        res.resolved.insert("recordId".into(), json!(new_id));
        res.known_effects = vec![json!({ "recordId": new_id, "tool": TOOL })];
        let rows =
            match query_records_by_ids(self, &base, &table, std::slice::from_ref(&new_id)).await {
                Ok(r) => r,
                Err(e) => return res.fail(MAIN, "query_records", &e, false),
            };
        if rows.len() != 1 {
            return res.fail(
                MAIN,
                "query_records",
                &DtError::api("submitted row is not readable by its exact ID"),
                false,
            );
        }
        if let Err(e) = verify_record(self, &base, &table, &rows[0], &values).await {
            return res.fail(MAIN, "query_records", &e, false);
        }
        res.result.insert("recordId".into(), json!(new_id));
        res.result
            .insert("record".into(), Value::Object(rows[0].clone()));
        res.verification.insert("status".into(), json!("verified"));
        res.completed_count = 1;
        ok_at(MAIN, TOOL, res.to_value())
    }

    /// 向表单添加题目，即在数据表中创建字段（dws `aitable form questions create`，等价于 `aitable field create`）。
    ///
    /// 入参与 `field create` 一致：`fields` 批量（单次最多 15 个，允许部分成功），或 `name` + `field_type` 单题
    /// （可带 `config` / `ai_config`）。题目设为必填需创建后再用表单字段更新单独设置。
    /// 实际调用与 [`Self::create_field_atomic`] 相同（`aitable/create_fields`，不等待读回）。
    pub async fn create_form_questions(
        &self,
        o: AitableFormQuestionsCreateOptions,
    ) -> ApiResult {
        self.create_field_atomic(AitableFieldCreateAtomicOptions {
            base_id: o.base_id,
            table_id: o.table_id,
            fields: o.fields,
            name: o.name,
            field_type: o.field_type,
            config: o.config,
            ai_config: o.ai_config,
            ..Default::default()
        })
        .await
    }

    /// 从表单删除题目，即删除表字段，不可逆（dws `aitable form questions delete`，等价于 `aitable field delete`）。
    ///
    /// 一次删除一个字段；只想在表单里隐藏题目用 `hide_form_field` / `remove_form_questions`。
    /// 实际调用与 [`Self::delete_field`] 相同（`aitable/delete_field`）。
    pub async fn delete_form_questions(
        &self,
        base_id: &str,
        table_id: &str,
        field_id: &str,
    ) -> ApiResult {
        self.delete_field(base_id, table_id, field_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_and_records() {
        let d = json!({"data":{"records":[{"recordId":"r"}],"nextCursor":"error-v1:x"}});
        assert_eq!(response_cursor(&d, true), "error-v1:x");
        assert_eq!(response_cursor(&d, false), "");
        assert!(!response_has_more(&d));
        assert_eq!(find_records(&d).unwrap().len(), 1);
        assert!(find_records(&json!({"records":[1]})).is_none());
        assert!(explicit_empty(
            &json!({"success":true,"status":"success","data":{}})
        ));
        assert!(!explicit_empty(
            &json!({"success":true,"status":"success","data":{"x":1}})
        ));
        assert!(parse_value(&json!("{}")).is_err());
        assert!(parse_value(&json!({"f":1})).is_ok());
    }
}
