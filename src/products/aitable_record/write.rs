//! 记录写入：`+record-update / +record-upsert / +record-batch-create / +record-delete / +record-bulk-patch /
//! +record-upsert-by-key / +record-write-result / +record-primary-doc-get`（100 条分片、逐批读回验证、
//! clientToken 对账）与原子命令 `record create / create-sub / update / delete / batch-update / upsert /
//! primary-doc-get / primary-doc-create`（dws `record_batch.go` / `record_bulk_patch.go` /
//! `record_upsert_by_key.go` / `record_write_reconcile.go` / `parity_create.go` / `primary_doc.go` /
//! `helpers/aitable.go`）。

use std::time::Duration;

use serde_json::{json, Value};

use super::common::*;
use super::query::{
    load_fields, parse_record_filters, query_all, query_by_ids, query_records_by_ids,
    query_remaining, query_window, query_with_view, Policy,
};
use super::verify::{attachment_fields, FieldResolver};
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};

/// 写后读回的重试间隔（只重试读取，不重放写入）。
const READBACK_DELAYS: [u64; 2] = [500, 1500];

/// 解析 `--records`（dws `parseRecordObjects`）：非空数组、≤10000、每项 cells 为非空对象。
pub(crate) fn parse_record_objects(v: &Value, require_id: bool) -> DtResult<Vec<Obj>> {
    let list = v
        .as_array()
        .filter(|l| !l.is_empty())
        .ok_or_else(|| verr("--records 必须是非空 JSON 数组"))?;
    if list.len() > MAX_RUN {
        return Err(verr(format!(
            "--records 最多接受 {MAX_RUN} 条，got {}",
            list.len()
        )));
    }
    let mut out = Vec::with_capacity(list.len());
    for (i, it) in list.iter().enumerate() {
        let r = it
            .as_object()
            .ok_or_else(|| verr(format!("--records[{i}] 必须是 JSON 对象")))?;
        if !r
            .get("cells")
            .and_then(Value::as_object)
            .is_some_and(|c| !c.is_empty())
        {
            return Err(verr(format!("--records[{i}].cells 必须是非空 JSON 对象")));
        }
        if require_id && record_id(r).is_empty() {
            return Err(verr(format!("--records[{i}] 缺少 recordId")));
        }
        out.push(r.clone());
    }
    Ok(out)
}

/// 输入 null 视为省略（dws `recordUpdateCells`）。
fn update_cells(cells: &Obj) -> Obj {
    cells
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn effective_batch(tool: &str, records: &[Obj]) -> Vec<Obj> {
    if tool != "update_records" && tool != "record_upsert" {
        return records.to_vec();
    }
    let mut out = Vec::new();
    for r in records {
        if tool == "record_upsert" && record_id(r).is_empty() {
            out.push(r.clone());
            continue;
        }
        let cells = update_cells(
            r.get("cells")
                .and_then(Value::as_object)
                .unwrap_or(&Obj::new()),
        );
        if cells.is_empty() {
            continue;
        }
        let mut e = r.clone();
        e.insert("cells".into(), Value::Object(cells));
        out.push(e);
    }
    out
}

fn has_creates(batch: &[Obj]) -> bool {
    batch.iter().any(|r| record_id(r).is_empty())
}

fn cells_of(r: &Obj) -> Obj {
    r.get("cells")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq)]
enum Verify {
    Update,
    Upsert,
}

async fn verify_update(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    batch: &[Obj],
    res: &mut FieldResolver,
    pending_mismatch: bool,
) -> DtResult<Value> {
    let ids = record_ids(batch);
    let actual = query_records_by_ids(bot, base, table, &ids).await?;
    let wrap = |e: DtError| {
        if pending_mismatch {
            pending(e.message)
        } else {
            e
        }
    };
    for want in batch {
        let id = record_id(want);
        let Some(got) = actual.iter().find(|r| record_id(r) == id) else {
            return Err(wrap(rerr(
                "record_readback_mismatch",
                format!("read-back is missing updated record {id}"),
            )));
        };
        res.verify(bot, got, &cells_of(want)).await.map_err(wrap)?;
    }
    Ok(json!({ "status": "verified", "recordIds": ids }))
}

async fn verify_upsert(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    batch: &[Obj],
    write_data: &Value,
    res: &mut FieldResolver,
) -> DtResult<Value> {
    let (updates, creates): (Vec<Obj>, Vec<Obj>) = batch
        .iter()
        .cloned()
        .partition(|r| !record_id(r).is_empty());
    let mut verified: Vec<String> = Vec::new();
    if !updates.is_empty() {
        let v = verify_update(bot, base, table, &updates, res, true).await?;
        if let Some(ids) = v.get("recordIds").and_then(Value::as_array) {
            verified.extend(ids.iter().filter_map(Value::as_str).map(String::from));
        }
    }
    if !creates.is_empty() {
        let created = created_record_ids(write_data);
        if created.len() != creates.len() {
            return Err(rerr(
                "record_readback_mismatch",
                format!(
                    "record_upsert returned {} created record IDs for {} creates",
                    created.len(),
                    creates.len()
                ),
            ));
        }
        let actual = query_records_by_ids(bot, base, table, &created).await?;
        match_created(bot, &creates, &actual, res)
            .await
            .map_err(|e| pending(e.message))?;
        verified.extend(created);
    }
    Ok(json!({ "status": "verified", "recordIds": verified }))
}

async fn match_created(
    bot: &DingTalkBot,
    expected: &[Obj],
    actual: &[Obj],
    res: &mut FieldResolver,
) -> DtResult<()> {
    if actual.len() != expected.len() {
        return Err(rerr(
            "record_readback_mismatch",
            format!(
                "read-back returned {} created records, want {}",
                actual.len(),
                expected.len()
            ),
        ));
    }
    let mut used = vec![false; actual.len()];
    for want in expected {
        let cells = cells_of(want);
        let mut matched = false;
        let mut pend: Option<DtError> = None;
        for (i, got) in actual.iter().enumerate() {
            if used[i] {
                continue;
            }
            match res.verify(bot, got, &cells).await {
                Ok(()) => {
                    used[i] = true;
                    matched = true;
                    break;
                }
                Err(e) if is_pending(&e) => pend = Some(e),
                Err(_) => {}
            }
        }
        if !matched {
            return Err(pend.unwrap_or_else(|| {
                rerr(
                    "record_readback_mismatch",
                    "no created read-back record matches the requested cells",
                )
            }));
        }
    }
    Ok(())
}

async fn verify_batch(
    bot: &DingTalkBot,
    kind: Verify,
    base: &str,
    table: &str,
    batch: &[Obj],
    write_data: &Value,
) -> DtResult<Value> {
    let mut res = FieldResolver::new(base, table);
    match kind {
        Verify::Update => verify_update(bot, base, table, batch, &mut res, false).await,
        Verify::Upsert => verify_upsert(bot, base, table, batch, write_data, &mut res).await,
    }
}

/// 读回不一致可能是最终一致性延迟：创建 / upsert 只重试读取（500ms、1500ms）。
async fn verify_eventually(
    bot: &DingTalkBot,
    tool: &str,
    kind: Verify,
    base: &str,
    table: &str,
    batch: &[Obj],
    write_data: &Value,
) -> DtResult<Value> {
    let mut r = verify_batch(bot, kind, base, table, batch, write_data).await;
    if (tool != "record_upsert" && tool != "create_records")
        || !r.as_ref().err().is_some_and(is_pending)
    {
        return r;
    }
    for d in READBACK_DELAYS {
        tokio::time::sleep(Duration::from_millis(d)).await;
        r = verify_batch(bot, kind, base, table, batch, write_data).await;
        if !r.as_ref().err().is_some_and(is_pending) {
            return r;
        }
    }
    r
}

/// 读回失败后需要按附件语义恢复的字段：带附件身份的字段 + 类型为附件 / 未知的空列表字段。
async fn attachment_recovery_fields(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    batch: &[Obj],
) -> Vec<String> {
    let mut ids = attachment_fields(batch);
    let mut empty: Vec<String> = Vec::new();
    for r in batch {
        for (f, v) in cells_of(r) {
            if v.as_array().is_some_and(|a| a.is_empty()) && !empty.contains(&f) {
                empty.push(f);
            }
        }
    }
    if empty.is_empty() {
        return ids;
    }
    let mut res = FieldResolver::new(base, table);
    match res.resolve(bot).await {
        Ok(types) => {
            let types = types.clone();
            let names: std::collections::HashMap<String, String> = res
                .fields()
                .iter()
                .map(|f| {
                    (
                        string_value(f, &["fieldName", "name"]),
                        string_value(f, &["fieldId", "id"]),
                    )
                })
                .collect();
            for f in empty {
                let id = if types.contains_key(&f) {
                    f.clone()
                } else {
                    names.get(&f).cloned().unwrap_or(f)
                };
                if types
                    .get(&id)
                    .is_none_or(|t| t.eq_ignore_ascii_case("attachment"))
                {
                    ids.push(id);
                }
            }
        }
        Err(_) => ids.extend(empty),
    }
    ids.sort();
    unique_strings(&ids)
}

/// create_records + 固定 clientToken；回执不确定时只读 `get_record_write_result` 一次，不重写。
async fn create_reconciled(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    records: &[Obj],
) -> (Value, String, Option<DtError>) {
    let token = uuid::Uuid::new_v4().to_string();
    let r = mutate(
        bot,
        "aitableRecordCreate",
        P,
        "create_records",
        json!({ "baseId": base, "tableId": table, "records": records, "clientToken": token }),
    )
    .await;
    let (data, write_err) = match r {
        Ok(d) => (d, None),
        Err(e) => (Value::Null, Some(e)),
    };
    let mut ids = created_record_ids(&data);
    if ids.is_empty() {
        if let Some(rs) = find_records(&data) {
            ids = record_ids(&rs);
        }
    }
    if write_err.is_none() && valid_unique(&ids, records.len()) {
        return (data, token, None);
    }
    if let Some(e) = &write_err {
        if input_rejection(e) {
            return (data, token, write_err);
        }
    }
    let read = call(
        bot,
        P,
        "get_record_write_result",
        json!({ "baseId": base, "tableId": table, "clientToken": token }),
    )
    .await;
    let read_err = match read {
        Ok(v) => match reconciled_ids(&response_object(&v), base, table, &token) {
            Ok(ids) => {
                let d = json!({ "newRecordIds": ids, "clientToken": token, "reconciled": true });
                if ids.len() == records.len() {
                    return (d, token, None);
                }
                let e = rerr(
                    "CREATE_RECORDS_OUTCOME_UNKNOWN",
                    format!(
                        "write reconciliation found {} of {} records; inspect IDs before continuing",
                        ids.len(),
                        records.len()
                    ),
                );
                return (d, token, Some(e));
            }
            Err(e) => e.message,
        },
        Err(e) => e.message,
    };
    let e = rerr(
        "CREATE_RECORDS_OUTCOME_UNKNOWN",
        format!(
            "create_records outcome is unknown (clientToken {token}); reconcile without repeating the write: {read_err}; original receipt: {}",
            write_err.map(|e| e.message).unwrap_or_else(|| "<nil>".into())
        ),
    );
    (data, token, Some(e))
}

fn valid_unique(ids: &[String], expected: usize) -> bool {
    let mut seen: Vec<&String> = Vec::new();
    for id in ids {
        if id.trim().is_empty() || id.trim() != id || seen.contains(&id) {
            return false;
        }
        seen.push(id);
    }
    expected > 0 && ids.len() == expected
}

const UNKNOWN_STATE: &str = "record_write_unknown";

/// 回执必须绑定原 baseId / tableId / clientToken（dws `reconciledRecordIDs`）。
fn reconciled_ids(body: &Obj, base: &str, table: &str, token: &str) -> DtResult<Vec<String>> {
    if body.get("baseId").and_then(Value::as_str) != Some(base)
        || body.get("tableId").and_then(Value::as_str) != Some(table)
        || body.get("clientToken").and_then(Value::as_str) != Some(token)
    {
        return Err(rerr(
            "invalid_record_write_result",
            "write reconciliation identifies a different request",
        ));
    }
    match body.get("state").and_then(Value::as_str) {
        Some("applied") => {}
        Some("unknown") => {
            if let Some(raw) = body.get("recordIds") {
                if !raw.as_array().is_some_and(|a| a.is_empty()) {
                    return Err(rerr(
                        "invalid_record_write_result",
                        "unknown write reconciliation has invalid record IDs",
                    ));
                }
            }
            return Err(rerr(UNKNOWN_STATE, "write reconciliation state is unknown"));
        }
        _ => {
            return Err(rerr(
                "invalid_record_write_result",
                "write reconciliation has an unsupported state",
            ))
        }
    }
    let values = body
        .get("recordIds")
        .and_then(Value::as_array)
        .filter(|v| (1..=BATCH).contains(&v.len()))
        .ok_or_else(|| {
            rerr(
                "invalid_record_write_result",
                "write reconciliation lacks a bounded recordIds collection",
            )
        })?;
    let mut ids = Vec::new();
    for v in values {
        ids.push(
            v.as_str()
                .ok_or_else(|| {
                    rerr(
                        "invalid_record_write_result",
                        "write reconciliation has a non-string record ID",
                    )
                })?
                .to_string(),
        );
    }
    if !valid_unique(&ids, ids.len()) {
        return Err(rerr(
            "invalid_record_write_result",
            "write reconciliation has missing or duplicate IDs",
        ));
    }
    Ok(ids)
}

/// 需要对账的写入失败（dws `recordUpsertReconciliationError`，回执 ID 只作为“已确认未核实”）。
#[allow(clippy::too_many_arguments)]
async fn reconciliation_error(
    bot: &DingTalkBot,
    mut c: Composite,
    mut st: Obj,
    batch: &[Obj],
    offset: usize,
    sent_token: &str,
    base: &str,
    table: &str,
    cause: &DtError,
) -> ApiResult {
    let details = serde_json::from_str::<Value>(cause.message.trim())
        .ok()
        .and_then(|b| b.pointer("/error/details").cloned())
        .unwrap_or(Value::Null);
    let strs = |k: &str| -> Vec<String> {
        details
            .get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut created = strs("createdRecordIds");
    let mut updated = strs("updatedRecordIds");
    let receipt_token = details
        .get("clientToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !sent_token.is_empty() && !receipt_token.is_empty() && receipt_token != sent_token {
        created.clear();
        updated.clear();
        c.warnings
            .push("写入回执 token 与原请求不匹配；回执 ID 未采信，只能按原 token 对账。".into());
    }
    st.insert("status".into(), json!("unknown"));
    st.insert(
        "result".into(),
        json!({ "createdRecordIds": created, "updatedRecordIds": updated }),
    );
    c.completed_steps.push(st);
    c.status = "unknown".into();
    c.completed_count = offset;
    let mut v =
        obj(json!({ "status": "pending", "batchOffset": offset, "unverifiedCount": batch.len() }));
    if let Some(o) = details.get("writeOutcome").filter(|o| o.is_string()) {
        v.insert("writeOutcome".into(), o.clone());
    }
    if cause.code.as_deref() == Some("ATTACHMENT_WRITE_UNCONFIRMED") {
        v.insert("attachmentVerification".into(), json!("unconfirmed"));
        v.insert("code".into(), json!("ATTACHMENT_WRITE_UNCONFIRMED"));
        v.insert(
            "fieldIds".into(),
            json!(attachment_recovery_fields(bot, base, table, batch).await),
        );
    }
    c.verification = Some(v);
    for (g, ids) in [("create", &created), ("update", &updated)] {
        if !ids.is_empty() {
            c.known_effects.push(
                json!({ "group": g, "recordIds": ids, "status": "acknowledged_not_verified" }),
            );
        }
    }
    let token = if sent_token.is_empty() {
        receipt_token
    } else {
        sent_token.to_string()
    };
    c.checkpoint.insert("nextOffset".into(), json!(offset));
    c.checkpoint.insert("batchSize".into(), json!(BATCH));
    c.checkpoint.insert("baseId".into(), json!(base));
    c.checkpoint.insert("tableId".into(), json!(table));
    if has_creates(batch) && !token.is_empty() && validate_client_token(&token).is_ok() {
        c.checkpoint.insert("clientToken".into(), json!(token));
        c.next_command = write_result_command(base, table, &token);
    }
    let ids = record_ids(batch);
    if !ids.is_empty() {
        let cmd = query_ids_command(base, table, &ids);
        c.checkpoint
            .insert("updateReadbackCommand".into(), json!(cmd));
        if c.next_command.is_empty() {
            c.next_command = cmd;
        }
    }
    c.warnings.push("写入结果或附件仍待核对；创建组使用原 token 对账，更新组按原记录 ID 独立读回。禁止重放整批写入（包括同一 token）；没有原 token 时不能完成创建对账。".into());
    c.error(cause, false)
}

/// 分片写入 + 逐批读回验证（dws `executeRecordBatches`）。
#[allow(clippy::too_many_arguments)]
async fn execute_batches(
    bot: &DingTalkBot,
    op: &str,
    tool: &str,
    product: &str,
    base: &str,
    table: &str,
    records: Vec<Obj>,
    kind: Verify,
    client_token: &str,
) -> ApiResult {
    let mut c = Composite::new(op);
    c.requested_count = records.len();
    let mut batches: Vec<Vec<Obj>> = Vec::new();
    for (i, chunk) in records.chunks(BATCH).enumerate() {
        let b = effective_batch(tool, chunk);
        let status = if b.is_empty() { "skipped" } else { "planned" };
        c.plan.push(step(
            i + 1,
            "write record batch",
            tool,
            status,
            i * BATCH,
            b.len(),
        ));
        batches.push(b);
    }
    if bot.options().dry_run {
        c.status = "planned".into();
        c.executed = false;
        return c.done();
    }
    let mut verified = 0usize;
    c.executed = false;
    for (index, batch) in batches.iter().enumerate() {
        let offset = index * BATCH;
        let end = (offset + BATCH).min(records.len());
        if batch.is_empty() {
            c.completed_steps.push(c.plan[index].clone());
            c.completed_count = end;
            continue;
        }
        let mut token = String::new();
        let mut params = json!({ "baseId": base, "tableId": table, "records": batch });
        if tool == "record_upsert" {
            token = client_token.trim().to_string();
            if token.is_empty() && has_creates(batch) {
                token = uuid::Uuid::new_v4().to_string();
            }
            if !token.is_empty() {
                params["clientToken"] = json!(token);
            }
        }
        c.executed = true;
        let (write_data, write_err) = if tool == "create_records" {
            let (d, t, e) = create_reconciled(bot, base, table, batch).await;
            token = t;
            let ids = created_record_ids(&d);
            if !ids.is_empty() {
                c.known_effects.push(json!({ "tool": tool, "offset": offset, "clientToken": token, "recordIds": ids }));
            }
            (d, e)
        } else {
            match mutate(bot, op, product, tool, params).await {
                Ok(d) => (d, None),
                Err(e) => (Value::Null, Some(e)),
            }
        };
        let mut st = step(
            c.completed_steps.len() + 1,
            "write record batch",
            tool,
            "completed",
            offset,
            batch.len(),
        );
        if write_data.is_object() {
            st.insert("result".into(), write_data.clone());
        }
        if let Some(e) = &write_err {
            st.insert("status".into(), json!("unknown"));
            st.insert("error".into(), json!(e.to_string()));
            if (tool == "record_upsert" || tool == "update_records") && needs_reconciliation(e) {
                return reconciliation_error(bot, c, st, batch, offset, &token, base, table, e)
                    .await;
            }
            if input_rejection(e) {
                st.insert("status".into(), json!("failed"));
                c.completed_steps.push(st);
                c.completed_count = offset;
                c.failed_count = records.len() - offset;
                c.status = if verified > 0 {
                    "partial_success"
                } else {
                    "failed"
                }
                .into();
                c.checkpoint.insert("nextOffset".into(), json!(offset));
                c.checkpoint.insert("batchSize".into(), json!(BATCH));
                return c.error(e, false);
            }
        }
        match verify_eventually(bot, tool, kind, base, table, batch, &write_data).await {
            Err(ve) => {
                let fields = attachment_recovery_fields(bot, base, table, batch).await;
                if !fields.is_empty() {
                    let cause = rerr(
                        "ATTACHMENT_WRITE_UNCONFIRMED",
                        format!("Attachment write could not be confirmed by read-back; retain original targets and do not replay the write: {}", ve.message),
                    );
                    return reconciliation_error(
                        bot, c, st, batch, offset, &token, base, table, &cause,
                    )
                    .await;
                }
                st.insert("status".into(), json!("unknown"));
                if !st.contains_key("error") {
                    st.insert("error".into(), json!(ve.message));
                }
                c.completed_steps.push(st);
                c.completed_count = offset;
                c.failed_count = records.len() - offset;
                c.status = if verified > 0 {
                    "partial_success"
                } else {
                    "unknown"
                }
                .into();
                let pend = is_pending(&ve);
                if pend {
                    let mut ids = record_ids(batch);
                    ids.extend(created_record_ids(&write_data));
                    let ids = unique_strings(&ids);
                    if !ids.is_empty() {
                        c.next_command = query_ids_command(base, table, &ids);
                    }
                    if write_err.is_none() {
                        c.known_effects.push(
                            json!({ "tool": tool, "offset": offset, "count": batch.len(),
                            "status": "write_acknowledged_verification_pending" }),
                        );
                    }
                }
                c.verification = Some(obj(
                    json!({ "status": if pend { "pending" } else { "failed" },
                    "error": ve.message, "batchOffset": offset }),
                ));
                c.checkpoint.insert("nextOffset".into(), json!(offset));
                c.checkpoint.insert("batchSize".into(), json!(BATCH));
                if let Some(e) = &write_err {
                    c.warnings.push(format!("write response error: {e}"));
                }
                let mut retryable = !pend;
                if tool == "create_records" {
                    retryable = false;
                    c.checkpoint.insert("clientToken".into(), json!(token));
                    c.checkpoint.insert(
                        "createdRecordIds".into(),
                        json!(created_record_ids(&write_data)),
                    );
                    c.next_command = write_result_command(base, table, &token);
                }
                if tool == "record_upsert" && has_creates(batch) {
                    retryable = false;
                    c.checkpoint.insert("clientToken".into(), json!(token));
                    c.next_command = write_result_command(base, table, &token);
                }
                return c.error(&ve, retryable);
            }
            Ok(v) => {
                if write_err.is_some() {
                    st.insert("status".into(), json!("recovered"));
                    c.warnings.push(format!("batch at offset {offset} had a write-response error but its final state was proven by read-back"));
                }
                st.insert("result".into(), v);
                c.completed_steps.push(st);
                c.completed_count = end;
                verified += batch.len();
                c.known_effects
                    .push(json!({ "tool": tool, "offset": offset, "count": batch.len() }));
            }
        }
    }
    let mut v = obj(
        json!({ "status": if c.executed { "verified" } else { "skipped" }, "verifiedCount": verified }),
    );
    if !attachment_fields(&records).is_empty() {
        v.insert("attachmentVerification".into(), json!("verified"));
    }
    c.verification = Some(v);
    c.result = Some(obj(
        json!({ "processedCount": records.len(), "batchCount": c.completed_steps.len() }),
    ));
    c.done()
}

/// `+record-bulk-patch` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableRecordBulkPatchOptions {
    pub base_id: String,
    pub table_id: String,
    /// 合并到每条记录的非空 cells 对象（必填）
    pub patch: Value,
    /// 选择条件：记录筛选 JSON
    pub filters: Option<Value>,
    /// 选择条件：全文关键词（非空白）
    pub query: Option<String>,
    /// 选择条件：明确的 recordId（不能与 filters / query / view_id 同用）
    pub record_ids: Option<Vec<String>>,
    /// 可选视图上下文（与选择条件取交集）
    pub view_id: Option<String>,
    /// 明确允许匹配整张表
    pub all: bool,
    /// 写入前允许匹配的最大记录数 1-10000，默认 1000
    pub max_matches: Option<i64>,
}

/// `+record-upsert-by-key` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableRecordUpsertByKeyOptions {
    pub base_id: String,
    pub table_id: String,
    /// 具有唯一语义的字段 ID
    pub key_field_id: String,
    /// 键值：string / number / bool 标量（dws `--key-value` 或 `--key-value-json`）
    pub key_value: Value,
    /// 要写入的 cells 对象
    pub cells: Value,
}

/// `record create-sub` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableRecordCreateSubOptions {
    pub base_id: String,
    pub table_id: String,
    /// 父记录 ID
    pub parent_record_id: String,
    /// 1～100 条 `{cells}`
    pub records: Value,
    pub view_id: Option<String>,
    /// UUID v4
    pub client_token: Option<String>,
}

impl crate::products::AitableApi<'_> {
    /// 批量更新记录（dws `aitable +record-update`）：每条须带 recordId，按 100 条分片写 `update_records`
    /// 并逐批读回验证；null 视为省略；结果不明时保持 unknown、不重放。
    pub async fn update_records_verified(
        &self,
        base_id: &str,
        table_id: &str,
        records: &Value,
    ) -> ApiResult {
        match parse_record_objects(records, true) {
            Ok(r) => {
                execute_batches(
                    self,
                    "record_update",
                    "update_records",
                    P,
                    base_id,
                    table_id,
                    r,
                    Verify::Update,
                    "",
                )
                .await
            }
            Err(e) => fail(P, "update_records", e),
        }
    }

    /// 按 recordId 拆分 create / update（dws `aitable +record-upsert` → aitable-helper `record_upsert`）：
    /// 100 条分片并读回；含创建的批次自动生成 clientToken（显式 token 仅支持单批 ≤100 条）。
    /// 写入结果不明时 checkpoint 给出 `+record-write-result` 对账命令。dws 写前保存的 write-intent 文件未移植。
    pub async fn upsert_records_verified(
        &self,
        base_id: &str,
        table_id: &str,
        records: &Value,
        client_token: Option<&str>,
    ) -> ApiResult {
        const T: &str = "record_upsert";
        let r = match parse_record_objects(records, false) {
            Ok(r) => r,
            Err(e) => return fail(HELPER, T, e),
        };
        let token = client_token.unwrap_or_default().trim().to_string();
        if let Err(e) = validate_client_token(&token) {
            return fail(HELPER, T, e);
        }
        if !token.is_empty() && r.len() > BATCH {
            return fail(HELPER, T, verr(format!("--client-token 仅支持单批最多 {BATCH} 条记录；超过 {BATCH} 条请拆分后为每批使用不同的 UUID v4")));
        }
        execute_batches(
            self,
            "record_upsert",
            T,
            HELPER,
            base_id,
            table_id,
            r,
            Verify::Upsert,
            &token,
        )
        .await
    }

    /// 批量新增记录（dws `aitable +record-batch-create`）：不接受 recordId；100 条分片，每批固定 clientToken，
    /// 回执不确定时只读 `get_record_write_result` 对账，再按返回 ID 读回验证。
    pub async fn batch_create_records(
        &self,
        base_id: &str,
        table_id: &str,
        records: &Value,
    ) -> ApiResult {
        let r = match parse_record_objects(records, false) {
            Ok(r) => r,
            Err(e) => return fail(P, "create_records", e),
        };
        if let Some(i) = r.iter().position(|x| x.contains_key("recordId")) {
            return fail(
                P,
                "create_records",
                verr(format!("records[{i}] 含 recordId；新增入口不接受更新目标")),
            );
        }
        execute_batches(
            self,
            "record_create",
            "create_records",
            P,
            base_id,
            table_id,
            r,
            Verify::Upsert,
            "",
        )
        .await
    }

    /// 批量删除记录（dws `aitable +record-delete`）：先按 ID 预查实际存在的记录，按 100 条分片
    /// `delete_records`，每批读回确认已不存在；失败时给出 nextOffset。
    pub async fn delete_records_verified(
        &self,
        base_id: &str,
        table_id: &str,
        record_ids: &[String],
    ) -> ApiResult {
        let ids = match parse_record_ids(record_ids) {
            Ok(i) => i,
            Err(e) => return fail(P, "delete_records", e),
        };
        let mut c = Composite::new("record_delete");
        c.requested_count = ids.len();
        for (i, ch) in ids.chunks(BATCH).enumerate() {
            c.plan.push(step(
                i + 1,
                "delete record batch",
                "delete_records",
                "planned",
                i * BATCH,
                ch.len(),
            ));
        }
        if self.options().dry_run {
            c.status = "planned".into();
            c.executed = false;
            return c.done();
        }
        let existing = match self.aitable_rec_existing_ids(base_id, table_id, &ids).await {
            Ok(e) => e,
            Err(e) => return fail(P, "query_records", e),
        };
        let missing: Vec<String> = ids
            .iter()
            .filter(|i| !existing.contains(i))
            .cloned()
            .collect();
        c.resolved = Some(obj(
            json!({ "existingRecordIds": existing, "missingRecordIds": missing }),
        ));
        c.plan.clear();
        for (i, ch) in existing.chunks(BATCH).enumerate() {
            c.plan.push(step(
                i + 1,
                "delete existing record batch",
                "delete_records",
                "planned",
                i * BATCH,
                ch.len(),
            ));
        }
        if existing.is_empty() {
            c.status = "unchanged".into();
            c.executed = false;
            c.verification = Some(obj(
                json!({ "status": "verified_absent_before_write", "missingCount": missing.len() }),
            ));
            c.result = Some(obj(
                json!({ "deletedCount": 0, "missingCount": missing.len(), "batchCount": 0 }),
            ));
            return c.done();
        }
        for (i, batch) in existing.chunks(BATCH).enumerate() {
            let offset = i * BATCH;
            let w = mutate(self, "aitableRecordDelete", P, "delete_records",
                json!({ "baseId": base_id, "tableId": table_id, "recordIds": batch, "confirm": true })).await;
            let mut st = step(
                c.completed_steps.len() + 1,
                "delete record batch",
                "delete_records",
                "completed",
                offset,
                batch.len(),
            );
            if let Err(e) = &w {
                st.insert("status".into(), json!("unknown"));
                st.insert("error".into(), json!(e.to_string()));
            }
            let verify = match query_remaining(self, base_id, table_id, batch).await {
                Ok(rem) if !rem.is_empty() => Err(rerr(
                    "record_readback_mismatch",
                    format!(
                        "read-back still contains deleted record IDs: {}",
                        super::common::record_ids(&rem).join(",")
                    ),
                )),
                Ok(_) => Ok(()),
                Err(e) => Err(e),
            };
            if let Err(ve) = verify {
                if !st.contains_key("error") {
                    st.insert("error".into(), json!(ve.message));
                }
                st.insert("status".into(), json!("unknown"));
                c.completed_steps.push(st);
                c.completed_count = offset;
                c.failed_count = existing.len() - offset;
                c.status = if offset > 0 {
                    "partial_success"
                } else {
                    "unknown"
                }
                .into();
                c.verification = Some(obj(
                    json!({ "status": "failed", "error": ve.message, "batchOffset": offset }),
                ));
                c.checkpoint.insert("nextOffset".into(), json!(offset));
                c.checkpoint.insert("batchSize".into(), json!(BATCH));
                if let Err(e) = &w {
                    c.warnings.push(format!("write response error: {e}"));
                }
                return c.error(&ve, true);
            }
            if w.is_err() {
                st.insert("status".into(), json!("recovered"));
                c.warnings.push(format!("batch at offset {offset} had a write-response error but deletion was proven by read-back"));
            }
            st.insert(
                "result".into(),
                json!({ "status": "verified_absent", "recordIds": batch }),
            );
            c.completed_steps.push(st);
            c.completed_count = offset + batch.len();
            c.known_effects
                .push(json!({ "tool": "delete_records", "offset": offset, "recordIds": batch }));
        }
        c.verification = Some(obj(
            json!({ "status": "verified_absent", "verifiedCount": existing.len(),
            "missingBeforeWriteCount": missing.len() }),
        ));
        c.result = Some(obj(
            json!({ "deletedCount": existing.len(), "missingCount": missing.len(),
            "batchCount": c.completed_steps.len() }),
        ));
        c.done()
    }

    async fn aitable_rec_existing_ids(
        &self,
        base: &str,
        table: &str,
        ids: &[String],
    ) -> DtResult<Vec<String>> {
        let found = query_remaining(self, base, table, ids).await?;
        let mut present: Vec<String> = Vec::new();
        for (i, r) in found.iter().enumerate() {
            let id = record_id(r);
            if id.is_empty() {
                return Err(rerr(
                    "missing_record_id",
                    format!("delete preflight record {i} is missing recordId"),
                ));
            }
            if !ids.contains(&id) {
                return Err(rerr(
                    "unexpected_record_id",
                    format!("delete preflight returned unexpected recordId {id:?}"),
                ));
            }
            if present.contains(&id) {
                return Err(rerr(
                    "duplicate_record_id",
                    format!("delete preflight returned duplicate recordId {id:?}"),
                ));
            }
            present.push(id);
        }
        Ok(ids
            .iter()
            .filter(|i| present.contains(i))
            .cloned()
            .collect())
    }

    /// 完整查询目标记录后批量合并同一组 cells（dws `aitable +record-bulk-patch`）：必须显式提供
    /// filters / query / record_ids / all 之一，`max_matches` 写前上限保护，按 100 条分片读回验证。
    pub async fn bulk_patch_records(&self, o: AitableRecordBulkPatchOptions) -> ApiResult {
        const T: &str = "update_records";
        let r: DtResult<(Obj, Vec<Obj>)> = async {
            let patch = json_object("patch", &o.patch)?;
            if patch.is_empty() {
                return Err(verr("--patch 必须是非空 JSON 对象"));
            }
            if o.record_ids.is_some() && (o.filters.is_some() || o.query.is_some() || o.view_id.is_some()) {
                return Err(verr("按 record-ids 查询会忽略其他服务端筛选；批量写入禁止同时提供 filters/query/view-id"));
            }
            let mut params = obj(json!({ "baseId": o.base_id, "tableId": o.table_id }));
            let mut selectors = 0;
            if let Some(f) = &o.filters {
                params.insert("filters".into(), parse_record_filters(f)?);
                selectors += 1;
            }
            if let Some(q) = &o.query {
                if q.trim().is_empty() {
                    return Err(verr("--query 必须包含非空白关键词"));
                }
                params.insert("keyword".into(), json!(q.trim()));
                selectors += 1;
            }
            if let Some(ids) = &o.record_ids {
                params.insert("recordIds".into(), json!(parse_record_ids(ids)?));
                selectors += 1;
            }
            if o.all {
                selectors += 1;
            }
            if selectors == 0 {
                return Err(verr("必须显式提供 --filters、--query、--record-ids 或 --all"));
            }
            let max = o.max_matches.unwrap_or(1000);
            if !(1..=MAX_RUN as i64).contains(&max) {
                return Err(verr(format!("--max-matches 必须在 1..{MAX_RUN}")));
            }
            if let Some(v) = &o.view_id {
                params = query_with_view(self, &params, v, true).await?;
            }
            let records = query_all(self, &params, max as usize, Policy::EXACT).await?;
            let mut updates = Vec::new();
            for r in &records {
                let id = record_id(r);
                if id.is_empty() {
                    return Err(rerr("missing_record_id", "query_records returned a matched record without recordId"));
                }
                updates.push(obj(json!({ "recordId": id, "cells": patch })));
            }
            Ok((patch, updates))
        }
        .await;
        let updates = match r {
            Ok((_, u)) => u,
            Err(e) => return fail(P, T, e),
        };
        if updates.is_empty() {
            let mut c = Composite::new("record_bulk_patch");
            c.verification = Some(obj(json!({ "status": "verified_no_matches" })));
            c.result = Some(obj(json!({ "matchedCount": 0, "updatedCount": 0 })));
            if self.options().dry_run {
                c.status = "planned".into();
                c.executed = false;
            }
            return c.done();
        }
        execute_batches(
            self,
            "record_bulk_patch",
            T,
            P,
            &o.base_id,
            &o.table_id,
            updates,
            Verify::Update,
            "",
        )
        .await
    }

    /// 按唯一字段值有则更新、无则创建（dws `aitable +record-upsert-by-key`）：先查键值（limit=2），
    /// 0 条创建、1 条更新、≥2 条停止；写后再按键查询并验证所有 cells。
    pub async fn upsert_records_by_key(
        &self,
        o: AitableRecordUpsertByKeyOptions,
    ) -> ApiResult {
        const OP: &str = "record_upsert_by_key";
        let key = o.key_value.clone();
        if !(key.is_string() || key.is_number() || key.is_boolean()) {
            return fail(
                P,
                "query_records",
                verr("--key-value-json 只接受 string/number/bool 标量"),
            );
        }
        let mut cells = match json_object("cells", &o.cells) {
            Ok(c) => c,
            Err(e) => return fail(P, "query_records", e),
        };
        let kf = o.key_field_id.clone();
        if cells.get(&kf).is_some_and(|v| *v != key) {
            return fail(
                P,
                "query_records",
                verr("--cells 中的键字段值与 --key-value/--key-value-json 冲突")
                    .with_code("key_value_conflict"),
            );
        }
        let (base, table) = (o.base_id.as_str(), o.table_id.as_str());
        let pre = match self.aitable_rec_unique_by_key(base, table, &kf, &key).await {
            Ok(p) => p,
            Err(e) => return fail(P, "query_records", e),
        };
        let (action, tool) = if pre.is_some() {
            ("update", "update_records")
        } else {
            ("create", "create_records")
        };
        let mut write = Obj::new();
        let mut no_update = false;
        if let Some(p) = &pre {
            write.insert("recordId".into(), json!(record_id(p)));
            cells = update_cells(&cells);
            no_update = cells.is_empty();
        }
        cells.insert(kf.clone(), key.clone());
        write.insert("cells".into(), Value::Object(cells.clone()));
        let params = json!({ "baseId": base, "tableId": table, "records": [write] });
        let mut c = Composite::new(OP);
        c.resolved = Some(obj(
            json!({ "baseId": base, "tableId": table, "keyFieldId": kf, "keyValue": key,
            "matchedCount": pre.is_some() as u8, "action": action }),
        ));
        c.requested_count = 1;
        let mut p0 = step(1, &format!("{action} record"), tool, "planned", 0, 1);
        p0.insert("arguments".into(), params.clone());
        if no_update {
            p0.insert("status".into(), json!("skipped"));
            p0.remove("arguments");
        }
        c.plan = vec![p0];
        if self.options().dry_run {
            c.status = "planned".into();
            c.executed = false;
            return c.done();
        }
        if no_update {
            c.executed = false;
            c.completed_count = 1;
            c.completed_steps.push(c.plan[0].clone());
            c.result = Some(obj(
                json!({ "action": "unchanged", "recordId": record_id(pre.as_ref().unwrap()), "record": pre }),
            ));
            return c.done();
        }
        let w = mutate(self, "aitableRecordUpsertByKey", P, tool, params).await;
        let mut st = step(1, &format!("{action} record"), tool, "completed", 0, 1);
        if let Ok(d) = &w {
            if d.is_object() {
                st.insert("result".into(), d.clone());
            }
        }
        if let Err(e) = &w {
            st.insert("status".into(), json!("unknown"));
            st.insert("error".into(), json!(e.to_string()));
            if input_rejection(e) {
                st.insert("status".into(), json!("failed"));
                c.completed_steps.push(st);
                c.status = "failed".into();
                c.failed_count = 1;
                return c.error(e, false);
            }
        }
        c.completed_steps.push(st);
        let mut verified: Option<Obj> = None;
        let mut verr_: Option<DtError> = None;
        let mut res = FieldResolver::new(base, table);
        for attempt in 0..=READBACK_DELAYS.len() {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(READBACK_DELAYS[attempt - 1])).await;
            }
            let r = match self.aitable_rec_unique_by_key(base, table, &kf, &key).await {
                Ok(Some(rec)) => {
                    let v = res.verify(self, &rec, &cells).await;
                    verified = Some(rec);
                    v
                }
                Ok(None) => Err(pending("read-back found no record for the unique key")),
                Err(e) => Err(e),
            };
            match r {
                Ok(()) => {
                    verr_ = None;
                    break;
                }
                Err(e) => {
                    let p = is_pending(&e);
                    verr_ = Some(e);
                    if !p || (tool != "create_records" && tool != "record_upsert") {
                        break;
                    }
                }
            }
        }
        if let Some(ve) = verr_ {
            let fields =
                attachment_recovery_fields(self, base, table, std::slice::from_ref(&write)).await;
            if !fields.is_empty() {
                c.status = "unknown".into();
                c.verification = Some(obj(
                    json!({ "status": "pending", "attachmentVerification": "unconfirmed",
                    "code": "ATTACHMENT_WRITE_UNCONFIRMED", "fieldIds": fields }),
                ));
                c.checkpoint = obj(
                    json!({ "baseId": base, "tableId": table, "keyFieldId": kf, "keyValue": key }),
                );
                let filters = json!({ "operator": "and", "operands": [{ "operator": "eq", "operands": [kf, key] }] }).to_string();
                c.next_command = recovery_command(&[
                    "dws",
                    "aitable",
                    "+record-query",
                    "--base-id",
                    base,
                    "--table-id",
                    table,
                    "--filters",
                    &filters,
                ]);
                if let Some(p) = &pre {
                    c.checkpoint.insert("recordId".into(), json!(record_id(p)));
                    c.next_command = query_ids_command(base, table, &[record_id(p)]);
                } else if let Some(v) = &verified {
                    c.checkpoint.insert("recordId".into(), json!(record_id(v)));
                }
                c.plan[0].remove("arguments");
                c.warnings.push(
                    "附件写入尚未确认；仅按原记录 ID 或唯一键只读核对，禁止重放写入。".into(),
                );
                let cause = rerr(
                    "ATTACHMENT_WRITE_UNCONFIRMED",
                    format!(
                        "Attachment write could not be confirmed by read-back: {}",
                        ve.message
                    ),
                );
                return c.error(&cause, false);
            }
            c.status = "unknown".into();
            c.failed_count = 1;
            let pend = is_pending(&ve);
            let retryable = action == "update" && !pend;
            c.verification = Some(obj(
                json!({ "status": if pend { "pending" } else { "failed" }, "error": ve.message }),
            ));
            if let Err(e) = &w {
                c.warnings
                    .push(format!("write call also returned an error: {e}"));
            }
            c.checkpoint = obj(
                json!({ "nextStep": "query the unique key again and verify its cells before retrying",
                "keyFieldId": kf, "keyValue": key }),
            );
            if let Some(v) = &verified {
                c.checkpoint.insert("recordId".into(), json!(record_id(v)));
            }
            return c.error(&ve, retryable);
        }
        let rec = verified.unwrap_or_default();
        let vid = record_id(&rec);
        c.completed_count = 1;
        c.known_effects
            .push(json!({ "action": action, "recordId": vid, "keyFieldId": kf, "keyValue": key }));
        let mut keys: Vec<&String> = cells.keys().collect();
        keys.sort();
        let mut v = obj(json!({ "status": "verified", "recordId": vid, "checkedFields": keys }));
        if !attachment_fields(std::slice::from_ref(&write)).is_empty() {
            v.insert("attachmentVerification".into(), json!("verified"));
        }
        c.verification = Some(v);
        c.result = Some(obj(
            json!({ "action": action, "recordId": vid, "record": rec }),
        ));
        if w.is_err() {
            c.warnings.push("write response was an error, but the requested final state was proven by read-back".into());
            c.completed_steps[0].insert("status".into(), json!("recovered"));
        }
        c.done()
    }

    /// 唯一键查询（limit=2）：0 条 None，1 条 Some，≥2 条 `target_ambiguous`，未完整则 `target_incomplete`。
    async fn aitable_rec_unique_by_key(
        &self,
        base: &str,
        table: &str,
        field: &str,
        value: &Value,
    ) -> DtResult<Option<Obj>> {
        let data = call(self, P, "query_records", json!({ "baseId": base, "tableId": table,
            "filters": { "operator": "and", "operands": [{ "operator": "eq", "operands": [field, value] }] },
            "limit": 2 })).await?;
        let guard = response_guard_cursor(&data);
        if !guard.is_empty() {
            return Err(guard_cursor_error(&guard));
        }
        let records = find_records(&data).ok_or_else(|| {
            rerr(
                "target_invalid_response",
                "query_records response is missing the records collection",
            )
        })?;
        if response_has_more(&data) {
            return Err(rerr(
                "target_incomplete",
                "unique-key query is incomplete and cannot prove uniqueness",
            ));
        }
        match records.len() {
            0 => Ok(None),
            1 => {
                if record_id(&records[0]).is_empty() {
                    return Err(rerr(
                        "target_invalid_response",
                        "query_records returned a record without recordId",
                    ));
                }
                Ok(records.into_iter().next())
            }
            _ => Err(verr("唯一键匹配到多条记录，已在写入前停止").with_code("target_ambiguous")),
        }
    }

    /// 按原 clientToken 只读核对创建分组（dws `aitable +record-write-result` → `get_record_write_result`）：
    /// 回执必须绑定原 baseId / tableId / clientToken；state=unknown 返回 `ok=true` 且 `error_code=pending`，
    /// 不代表未写入。dws 的 `--write-intent` 恢复文件校验未移植（本库不保存该文件）。
    pub async fn get_write_result(
        &self,
        base_id: &str,
        table_id: &str,
        client_token: &str,
    ) -> ApiResult {
        const T: &str = "get_record_write_result";
        let token = client_token.trim();
        if token.is_empty() {
            return fail(P, T, verr("--client-token 不能为空"));
        }
        if let Err(e) = validate_client_token(token) {
            return fail(P, T, e);
        }
        let data = match call(
            self,
            P,
            T,
            json!({ "baseId": base_id, "tableId": table_id, "clientToken": token }),
        )
        .await
        {
            Ok(d) => d,
            Err(e) => return fail(P, T, e),
        };
        let body = response_object(&data);
        match reconciled_ids(&body, base_id, table_id, token) {
            Ok(_) => ok(P, T, Value::Object(body)),
            Err(e) if e.code.as_deref() == Some(UNKNOWN_STATE) => ApiResult {
                ok: true,
                data: Some(json!({ "state": "unknown", "result": body,
                    "nextCommand": write_result_command(base_id, table_id, token) })),
                error_code: Some("pending".into()),
                tool: tool_name(P, T),
                ..Default::default()
            },
            Err(e) => fail(
                P,
                T,
                rerr(
                    "invalid_record_write_result",
                    format!(
                        "记录写入尚未确认，或对账回执身份/结构不匹配；不能证明写入结果: {}",
                        e.message
                    ),
                ),
            ),
        }
    }

    /// 查询记录主键文档（dws `aitable +record-primary-doc-get`）：先读字段找 primaryDoc 列、按 ID 确认记录存在，
    /// 再调用 `get_cell_doc`（工具不存在时回退 `get_base_primary_doc_id`）；返回
    /// `status`（associated / unassociated / no_primary_doc_field）、`exists`、`nodeId`。
    pub async fn get_record_primary_doc_strict(
        &self,
        base_id: &str,
        table_id: &str,
        record_id_: &str,
    ) -> ApiResult {
        const T: &str = "get_cell_doc";
        let r: DtResult<Value> = async {
            let fields = load_fields(self, base_id, table_id).await?;
            let mut primary: Vec<String> = Vec::new();
            for (i, f) in fields.iter().enumerate() {
                if !string_value(f, &["type", "fieldType"]).eq_ignore_ascii_case("primaryDoc") {
                    continue;
                }
                let id = string_value(f, &["fieldId", "id"]);
                if id.is_empty() {
                    return Err(rerr("target_invalid_response", format!("primaryDoc field {i} is missing fieldId")));
                }
                primary.push(id);
            }
            let mut params = obj(json!({ "baseId": base_id, "tableId": table_id, "recordIds": [record_id_] }));
            if !primary.is_empty() {
                params.insert("fieldIds".into(), json!(primary));
            }
            let w = query_window(self, &params, 1, Policy::EXACT).await?;
            if w.records.is_empty() {
                return Err(rerr("RESOURCE_NOT_FOUND", format!("record {record_id_} was not found")));
            }
            if w.records.len() != 1 || record_id(&w.records[0]) != record_id_ {
                return Err(rerr("target_invalid_response", "record preflight did not return the exact requested record"));
            }
            if primary.is_empty() {
                return Ok(json!({ "status": "no_primary_doc_field", "exists": false, "recordId": record_id_, "nodeId": null }));
            }
            let args = json!({ "baseId": base_id, "tableId": table_id, "recordId": record_id_ });
            let unassoc = json!({ "status": "unassociated", "exists": false, "recordId": record_id_, "fieldIds": primary, "nodeId": null });
            let data = match call(self, P, T, args.clone()).await {
                Err(e) if tool_missing(&e) => call(self, P, "get_base_primary_doc_id", args).await,
                r => r,
            };
            let data = match data {
                Ok(d) => d,
                Err(e) => {
                    let m = e.message.to_lowercase();
                    if m.contains("no record") || m.contains("unassociated") {
                        return Ok(unassoc);
                    }
                    return Err(e);
                }
            };
            let node = primary_doc_node(&data);
            if node.is_empty() {
                if primary_doc_unassociated(&data) {
                    return Ok(unassoc);
                }
                return Err(rerr("target_invalid_response", "get_cell_doc response is missing nodeId"));
            }
            Ok(json!({ "status": "associated", "exists": true, "recordId": record_id_, "fieldIds": primary, "nodeId": node }))
        }
        .await;
        match r {
            Ok(v) => ok(P, T, v),
            Err(e) => fail(P, T, e),
        }
    }

    /// 查询记录主键文档 nodeId（dws `aitable record primary-doc-get`）：`get_cell_doc`，工具不存在时回退
    /// `get_base_primary_doc_id`。
    pub async fn get_record_primary_doc(
        &self,
        base_id: &str,
        table_id: &str,
        record_id_: &str,
    ) -> ApiResult {
        if table_id.trim().is_empty() || record_id_.trim().is_empty() {
            return fail(
                P,
                "get_cell_doc",
                verr("--table-id 与 --record-id 不能为空"),
            );
        }
        let args = json!({ "baseId": base_id, "tableId": table_id, "recordId": record_id_ });
        let r = self.read(P, "get_cell_doc", args.clone()).await;
        let missing = !r.ok && {
            let e = into_result(&r).err().unwrap_or_else(|| DtError::api(""));
            tool_missing(&e)
        };
        if missing {
            return self.read(P, "get_base_primary_doc_id", args).await;
        }
        r
    }

    /// 为记录创建主键文档（dws `aitable +record-primary-doc-create` / `record primary-doc-create` →
    /// `create_cell_doc`，幂等；fieldId 须为 primaryDoc 类型）。
    pub async fn create_record_primary_doc(
        &self,
        base_id: &str,
        table_id: &str,
        field_id: &str,
        record_id_: &str,
        doc_name: Option<&str>,
        template_doc_id: Option<&str>,
    ) -> ApiResult {
        const T: &str = "create_cell_doc";
        let mut a = json!({ "baseId": base_id, "tableId": table_id, "fieldId": field_id, "recordId": record_id_ });
        if let Some(v) = doc_name.filter(|v| !v.is_empty()) {
            a["docName"] = json!(v);
        }
        if let Some(v) = template_doc_id.filter(|v| !v.is_empty()) {
            a["templateDocId"] = json!(v);
        }
        let check = [
            ("table-id", table_id),
            ("field-id", field_id),
            ("record-id", record_id_),
        ]
        .iter()
        .find(|(_, v)| v.trim().is_empty())
        .map(|(f, _)| verr(format!("--{f} 不能为空")));
        let args = match check {
            Some(e) => Err(e),
            None => Ok(a.clone()),
        };
        self.write(WriteMeta::new("aitablePrimaryDocCreate").to(a), P, T, args)
            .await
    }

    /// 新增记录（dws `aitable record create` → `create_records`）：records 为 JSON 数组（单次最多 100，服务端校验）；
    /// 可选 UUID v4 clientToken；回执中 `newRecordIds` 追加别名 `createdRecordIds`。
    pub async fn create_record(
        &self,
        base_id: &str,
        table_id: &str,
        records: &Value,
        client_token: Option<&str>,
    ) -> ApiResult {
        const T: &str = "create_records";
        let token = client_token.unwrap_or_default().trim().to_string();
        let mut a = json!({ "baseId": base_id, "tableId": table_id, "records": records });
        if !token.is_empty() {
            a["clientToken"] = json!(token);
        }
        let args = if table_id.trim().is_empty() {
            Err(verr("--table-id 不能为空"))
        } else if !records.is_array() {
            Err(verr("--records JSON parse failed: records must be a JSON array like '[{\"cells\":{\"fldId\":\"value\"}}]'"))
        } else {
            validate_client_token(&token).map(|_| a.clone())
        };
        let mut r = self
            .write(
                WriteMeta::new("aitableRecordCreate")
                    .to(json!({ "baseId": base_id, "tableId": table_id })),
                P,
                T,
                args,
            )
            .await;
        if r.ok && !r.dry_run {
            if let Some(d) = r.data.as_mut() {
                let target = if d.get("data").is_some_and(Value::is_object) {
                    &mut d["data"]
                } else {
                    d
                };
                if let Some(m) = target.as_object_mut() {
                    if let Some(ids) = m.get("newRecordIds").cloned() {
                        m.entry("createdRecordIds").or_insert(ids);
                    }
                }
            }
        }
        r
    }

    /// 在父记录下创建子记录（dws `aitable record create-sub` → `create_sub_records`）：1～100 条，每项 cells 为对象。
    pub async fn create_sub_record(&self, o: AitableRecordCreateSubOptions) -> ApiResult {
        const T: &str = "create_sub_records";
        let token = o
            .client_token
            .clone()
            .unwrap_or_default()
            .trim()
            .to_string();
        let mut a = json!({ "baseId": o.base_id, "tableId": o.table_id, "parentRecordId": o.parent_record_id, "records": o.records });
        if let Some(v) = o.view_id.as_ref().filter(|v| !v.is_empty()) {
            a["viewId"] = json!(v);
        }
        if !token.is_empty() {
            a["clientToken"] = json!(token);
        }
        let args = (|| {
            if o.table_id.trim().is_empty() || o.parent_record_id.trim().is_empty() {
                return Err(verr("--table-id 与 --parent-record-id 不能为空"));
            }
            let list = o
                .records
                .as_array()
                .ok_or_else(|| verr("--records JSON parse failed: 必须是 JSON 数组"))?;
            if list.is_empty() || list.len() > 100 {
                return Err(verr(format!(
                    "--records 必须包含 1～100 条记录，got {}",
                    list.len()
                )));
            }
            for (i, r) in list.iter().enumerate() {
                let m = r
                    .as_object()
                    .ok_or_else(|| verr(format!("--records[{i}] 必须是 JSON 对象")))?;
                if !m.get("cells").is_some_and(Value::is_object) {
                    return Err(verr(format!("--records[{i}].cells 必须是 JSON 对象")));
                }
            }
            validate_client_token(&token)?;
            Ok(a.clone())
        })();
        self.write(
            WriteMeta::new("aitableRecordCreateSub")
                .to(json!({ "parentRecordId": o.parent_record_id })),
            P,
            T,
            args,
        )
        .await
    }

    /// 更新记录（dws `aitable record update` → `update_records`）：records 为 `[{recordId, cells}]` 数组。
    pub async fn update_record(
        &self,
        base_id: &str,
        table_id: &str,
        records: &Value,
    ) -> ApiResult {
        let a = json!({ "baseId": base_id, "tableId": table_id, "records": records });
        let args = if table_id.trim().is_empty() {
            Err(verr("--table-id 不能为空"))
        } else if !records.is_array() {
            Err(verr("--records JSON parse failed: records must be a JSON array like '[{\"recordId\":\"recXXX\",\"cells\":{\"fldId\":\"value\"}}]'"))
        } else {
            Ok(a)
        };
        self.write(
            WriteMeta::new("aitableRecordUpdate")
                .to(json!({ "baseId": base_id, "tableId": table_id })),
            P,
            "update_records",
            args,
        )
        .await
    }

    /// 删除行记录（dws `aitable record delete` → `delete_records`，`confirm=true`，不可逆）。
    pub async fn delete_record(
        &self,
        base_id: &str,
        table_id: &str,
        record_ids: &[String],
    ) -> ApiResult {
        let ids = csv(record_ids);
        let a =
            json!({ "baseId": base_id, "tableId": table_id, "recordIds": ids, "confirm": true });
        let args = if table_id.trim().is_empty() || ids.is_empty() {
            Err(verr("--table-id 与 --record-ids 不能为空"))
        } else {
            Ok(a.clone())
        };
        self.write(
            WriteMeta::new("aitableRecordDelete").to(a),
            P,
            "delete_records",
            args,
        )
        .await
    }

    /// 把同一份 cells 应用到多条记录（dws `aitable record batch-update` → `update_records`）：1～100 个 recordId。
    pub async fn batch_update_records(
        &self,
        base_id: &str,
        table_id: &str,
        record_ids: &[String],
        cells: &Value,
    ) -> ApiResult {
        let ids = csv(record_ids);
        let args = (|| {
            if table_id.trim().is_empty() {
                return Err(verr("--table-id 不能为空"));
            }
            if ids.is_empty() {
                return Err(verr("--record-ids must not be empty"));
            }
            if ids.len() > 100 {
                return Err(verr(format!(
                    "--record-ids exceeds limit: got {}, max 100",
                    ids.len()
                )));
            }
            let c = cells.as_object().ok_or_else(|| {
                verr("--cells must be a JSON object like '{\"fldXXX\":\"value\"}'")
            })?;
            if c.is_empty() {
                return Err(verr("--cells must not be empty"));
            }
            let records: Vec<Value> = ids
                .iter()
                .map(|id| json!({ "recordId": id, "cells": c }))
                .collect();
            Ok(json!({ "baseId": base_id, "tableId": table_id, "records": records }))
        })();
        self.write(
            WriteMeta::new("aitableRecordBatchUpdate").to(json!({ "recordIds": ids })),
            P,
            "update_records",
            args,
        )
        .await
    }

    /// 批量创建或更新（dws `aitable record upsert` → aitable-helper `record_upsert`）：1～100 条，
    /// 可选 UUID v4 clientToken（仅作用于创建分组）。
    pub async fn upsert_records(
        &self,
        base_id: &str,
        table_id: &str,
        records: &Value,
        client_token: Option<&str>,
    ) -> ApiResult {
        let token = client_token.unwrap_or_default().trim().to_string();
        let args = (|| {
            if table_id.trim().is_empty() {
                return Err(verr("--table-id 不能为空"));
            }
            let list = records
                .as_array()
                .ok_or_else(|| verr("--records JSON parse failed: 必须是 JSON 数组"))?;
            if list.is_empty() {
                return Err(verr("--records 必须至少包含 1 条记录"));
            }
            if list.len() > 100 {
                return Err(verr(format!(
                    "--records 单次最多 100 条，got {}",
                    list.len()
                )));
            }
            validate_client_token(&token)?;
            let mut a = json!({ "baseId": base_id, "tableId": table_id, "records": records });
            if !token.is_empty() {
                a["clientToken"] = json!(token);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("aitableRecordUpsert")
                .to(json!({ "baseId": base_id, "tableId": table_id })),
            HELPER,
            "record_upsert",
            args,
        )
        .await
    }
}

/// 已按 ID 查询 + 校验的记录（供附件命令复用）。
pub(crate) async fn read_exact(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    id: &str,
) -> DtResult<Obj> {
    let recs = query_by_ids(
        bot,
        &obj(json!({ "baseId": base, "tableId": table })),
        &[id.to_string()],
    )
    .await?;
    if recs.len() != 1 || record_id(&recs[0]) != id {
        return Err(rerr(
            "record_readback_mismatch",
            format!(
                "attachment read-back returned {} exact records for {id}, want 1",
                recs.len()
            ),
        ));
    }
    Ok(recs.into_iter().next().unwrap())
}

fn primary_doc_node(v: &Value) -> String {
    let Some(m) = v.as_object() else {
        return String::new();
    };
    for k in ["nodeId", "dentryUuid"] {
        if let Some(Value::String(s)) = m.get(k) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    for k in ["data", "result", "response"] {
        if let Some(c) = m.get(k) {
            let n = primary_doc_node(c);
            if !n.is_empty() {
                return n;
            }
        }
    }
    String::new()
}

fn primary_doc_unassociated(v: &Value) -> bool {
    let Some(m) = v.as_object() else {
        return false;
    };
    if m.get("exists") == Some(&Value::Bool(false)) {
        return true;
    }
    for k in ["nodeId", "dentryUuid"] {
        if let Some(n) = m.get(k) {
            if n.is_null() || n.as_str().is_some_and(|s| s.trim().is_empty()) {
                return true;
            }
        }
    }
    if let Some(s) = m.get("status").and_then(Value::as_str) {
        let s = s.trim().to_lowercase();
        if s == "unassociated" || s == "no_record" {
            return true;
        }
    }
    ["data", "result", "response"].iter().any(|k| {
        m.get(*k)
            .is_some_and(|c| c.is_object() && primary_doc_unassociated(c))
    })
}
