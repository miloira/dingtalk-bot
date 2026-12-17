//! 字段：读取 / 批量新增（组合与原子）/ 更新 / 删除 / 选项搜索 / 运行 AI / 内置 AI 插件 / 字段编组。
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde_json::{json, Value};

use super::table::{create_with_wait, parse_fields_json, validate_field_definitions};
use super::util::*;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::DtResult;

/// `create_field` 的参数（组合命令）。
#[derive(Debug, Clone, Default)]
pub struct AitableFieldCreateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 非空字段结构数组（或其 JSON 字符串），fieldName / type / config / description / aiConfig，最多 100 个
    pub fields: Value,
    /// `fields` 开头已创建字段的 ID：先核实名称与结构，只创建剩余字段；全部提供时只核实
    pub resume_field_ids: Vec<String>,
}

/// `create_field_atomic` 的参数（原子 `field create`）。
#[derive(Debug, Clone, Default)]
pub struct AitableFieldCreateAtomicOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 字段数组（或 `{"fields":[...]}` / JSON 字符串），单次最多 15 个；与 `name` + `field_type` 二选一
    pub fields: Option<Value>,
    /// 单字段名称（配合 `field_type`）
    pub name: Option<String>,
    /// 单字段类型（配合 `name`）
    pub field_type: Option<String>,
    /// 单字段 config JSON 对象
    pub config: Option<Value>,
    /// 单字段选项数组（自动包装为 `config.options`）
    pub options: Option<Value>,
    /// 单字段 aiConfig JSON 对象
    pub ai_config: Option<Value>,
    /// 创建后只读轮询直到连续两次读到声明结构
    pub wait: bool,
    /// `wait` 的上限秒数（1-120，默认 30）
    pub wait_timeout: Option<u64>,
}

/// `update_field` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableFieldUpdateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// Field ID（必填）
    pub field_id: String,
    /// 新字段名（1-150 个 UTF-16 字符）
    pub name: Option<String>,
    /// 字段说明；`Some("")` 清除说明，`None` 保留
    pub description: Option<String>,
    /// 字段配置 JSON 对象（单 / 多选更新 options 时需传完整列表）
    pub config: Option<Value>,
    /// AI 配置 JSON 对象（内置插件用 type=builtin / pluginId / formData / referFieldIds）
    pub ai_config: Option<Value>,
}

/// `search_field_options` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableFieldSearchOptionsOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 单选 / 多选字段 ID（必填）
    pub field_id: String,
    /// 关键词（大小写不敏感 contains）；不传返回全部
    pub keyword: Option<String>,
    /// 返回数量上限（>0 才发送）
    pub limit: Option<i64>,
}

/// `run_field_ai` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableFieldRunAiOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 1-10 个 AI 字段 ID（可逗号分隔）
    pub field_ids: Vec<String>,
    /// 1-500 个记录 ID；为空时整列运行
    pub record_ids: Vec<String>,
}

/// `create_field_group` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableFieldGroupCreateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 新字段组名称（必填）
    pub name: String,
    /// 字段组说明（空串不发送）
    pub description: Option<String>,
    /// 1-100 个不重复字段 ID
    pub field_ids: Vec<String>,
    /// 移动字段会清空旧组时必须显式 `Some(true)`
    pub confirm_empty_group: Option<bool>,
}

/// `update_field_group` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableFieldGroupUpdateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 字段组 ID（必填）
    pub group_id: String,
    /// 新名称；传入时必须非空白
    pub name: Option<String>,
    /// 新说明；`Some("")` 清除
    pub description: Option<String>,
}

/// `move_fields_to_group` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableFieldGroupMoveOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 1-100 个不重复字段 ID
    pub field_ids: Vec<String>,
    /// 目标字段组 ID；`None` 表示移出编组成为普通列，传入时必须非空白
    pub target_group_id: Option<String>,
    /// 移空源组时必须显式 `Some(true)`
    pub confirm_empty_group: Option<bool>,
}

/* ------------------------------------------------------------------ */
/* field create（组合）辅助                                            */
/* ------------------------------------------------------------------ */

/// dws `parityCreatedFieldIDs`。
fn created_ids(raw: &Value, expected: &[Value]) -> (Vec<String>, Option<String>) {
    let body = response_object(raw);
    let Some(rows) = body.get("results").and_then(Value::as_array) else {
        return (vec![], Some("create_fields lacks per-field results".into()));
    };
    let mut names: HashSet<String> = expected.iter().map(|f| sv(f, &["fieldName"])).collect();
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    let mut failure = None;
    for v in rows {
        if !v.is_object() {
            failure = Some("invalid create_fields result".to_string());
            continue;
        }
        let name = sv(v, &["fieldName"]);
        if !names.remove(&name) {
            failure = Some("create_fields returned unexpected or repeated field name".into());
            continue;
        }
        if v.get("success") != Some(&json!(true))
            && sv(v, &["errorCode"]) != "CREATE_FIELD_READBACK_PENDING"
        {
            failure = Some(format!(
                "create_fields rejected field {name:?}: {}",
                sv(v, &["errorMessage", "reason", "errorCode"])
            ));
            continue;
        }
        let id = sv(v, &["fieldId"]);
        if id.is_empty() || !seen.insert(id.clone()) {
            failure = Some("create_fields returned missing/duplicate field ID".into());
            continue;
        }
        ids.push(id);
    }
    if !names.is_empty() {
        failure = Some("create_fields omitted one or more field results".into());
    }
    (ids, failure)
}

/// dws `fieldReadbackPendingReceipt`。
fn readback_pending(raw: &Value) -> bool {
    let Some(rows) = response_object(raw)
        .get("results")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let mut pending = false;
    for r in rows {
        if !r.is_object() {
            return false;
        }
        if r.get("success") != Some(&json!(true)) {
            if r.get("errorCode").and_then(Value::as_str) != Some("CREATE_FIELD_READBACK_PENDING") {
                return false;
            }
            pending = true;
        }
    }
    pending
}

/// dws `readParityCreatedFields`：按 ID 每 10 个读回，必须恰好是这些 ID。
async fn read_created(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    ids: &[String],
) -> Result<Vec<Value>, String> {
    let mut all = Vec::new();
    for chunk in ids.chunks(10) {
        let raw = rd(
            bot,
            MAIN,
            "get_fields",
            json!({"baseId": base, "tableId": table, "fieldIds": chunk}),
        )
        .await
        .map_err(|e| e.message)?;
        let Some(rows) = find_named_list(&raw, &["fields"]) else {
            return Err("get_fields lacks fields".into());
        };
        let mut wanted: HashSet<&String> = chunk.iter().collect();
        for f in &rows {
            let id = sv(f, &["fieldId"]);
            if !wanted.remove(&id) {
                return Err("get_fields returned unexpected or repeated ID".into());
            }
        }
        if !wanted.is_empty() {
            return Err("created field IDs not yet visible".into());
        }
        all.extend(rows);
    }
    Ok(all)
}

fn ids_in_declaration_order(actual: &[Value], fields: &[Value]) -> Vec<String> {
    let by_name: HashMap<String, String> = actual
        .iter()
        .map(|f| {
            (
                sv(f, &["fieldName", "name"]).trim().to_string(),
                sv(f, &["fieldId"]),
            )
        })
        .collect();
    fields
        .iter()
        .map(|f| {
            by_name
                .get(sv(f, &["fieldName"]).trim())
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

/// dws `aitableFieldGroupIDsFlag`。
fn group_field_ids(v: &[String]) -> DtResult<Vec<String>> {
    let ids: Vec<String> = v
        .iter()
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_string())
        .collect();
    if ids.is_empty() || (ids.len() == 1 && ids[0].is_empty()) {
        return Err(verr("--field-ids 不能为空"));
    }
    if ids.len() > 100 {
        return Err(verr("--field-ids 最多 100 项"));
    }
    let mut seen = HashSet::new();
    for id in &ids {
        if id.is_empty() {
            return Err(verr("--field-ids 不能包含空字段 ID"));
        }
        if !seen.insert(id) {
            return Err(verr("--field-ids 不能包含重复字段 ID"));
        }
    }
    Ok(ids)
}

/// dws `callAitableFieldGroupResult` 的写入判定：verified / pending 成功，其余失败。
fn field_group_write(r: ApiResult) -> ApiResult {
    crate::products::oa::common::post_write(r, |v| {
        let data = unwrap_data(MAIN, "field_group", v)?;
        match data.get("verificationStatus").and_then(Value::as_str) {
            Some("verified") | Some("pending") => Ok(data),
            _ => Err(aerr(
                "invalid_field_group_receipt",
                "字段组写入返回无效回执；请使用 aitable().list_field_groups 只读核对，不要重放写入",
            )),
        }
    })
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl crate::products::AitableApi<'_> {
    /// 批量获取字段详情（含类型相关完整配置）（dws `aitable +field-get` / `aitable field get` / `field list`）。
    ///
    /// `field_ids` 为空时返回全部字段；单次最多 10 个（服务端校验）。
    pub async fn get_fields(
        &self,
        base_id: &str,
        table_id: &str,
        field_ids: &[String],
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a =
                json!({"baseId": req(base_id, "base-id")?, "tableId": req(table_id, "table-id")?});
            let ids = id_list(field_ids);
            if !ids.is_empty() {
                a["fieldIds"] = json!(ids);
            }
            Ok(a)
        })();
        match args {
            Ok(a) => self.read(MAIN, "get_fields", a).await,
            Err(e) => err_result(MAIN, "get_fields", &e),
        }
    }

    /// 批量新增字段：15 个分片，核对新字段 ID、类型与配置（dws `aitable +field-create`）。
    ///
    /// 名称已存在或重复时写前失败；回执含 `CREATE_FIELD_READBACK_PENDING` 时只对原 ID 有界读回，
    /// 读回预算耗尽保留已知 ID（`ok=false`，status `unknown` / `partial_success`），不重发创建。
    /// 成功时 `result = {fields:[{fieldId, url, links,...}], links}`。
    pub async fn create_field(&self, o: AitableFieldCreateOptions) -> ApiResult {
        let tool = "create_fields";
        let prepared = (|| -> DtResult<(String, String, Vec<Value>)> {
            let base = req(&o.base_id, "base-id")?;
            let table = req(&o.table_id, "table-id")?;
            let fields = parse_bootstrap_fields(&o.fields)?;
            if fields.is_empty() || fields.len() > 100 {
                return Err(verr("--fields 必须包含 1-100 个字段"));
            }
            Ok((base, table, fields))
        })();
        let (base, table, fields) = match prepared {
            Ok(p) => p,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let mut c = Composite::new("field_create");
        c.requested = fields.len();
        c.resolved.insert("baseId".into(), json!(base));
        c.resolved.insert("tableId".into(), json!(table));
        let mut resume: Vec<String> = Vec::new();
        if !o.resume_field_ids.is_empty() {
            match unique_sorted_ids(&o.resume_field_ids, "resume-field-ids") {
                Ok(ids) if ids.len() <= fields.len() => resume = ids,
                _ => {
                    return ApiResult::invalid(
                        "resume-field-ids 必须对应 fields 开头已创建的字段，数量不能超过 fields",
                    )
                }
            }
            c.resolved.insert("fieldIds".into(), json!(resume));
            c.plan.push(Value::Object(step(
                1,
                "verify previously returned field IDs before continuing",
                "get_fields",
                "planned",
            )));
        }
        let mut start = resume.len();
        while start < fields.len() {
            let n = c.plan.len() + 1;
            c.plan.push(Value::Object(step_n(
                n,
                "create fields",
                tool,
                "planned",
                start,
                15.min(fields.len() - start),
            )));
            start += 15;
        }
        if self.options().dry_run {
            return c.planned(tool);
        }
        if !resume.is_empty() {
            let declared = &fields[..resume.len()];
            let actual = match read_created(self, &base, &table, &resume).await {
                Ok(a) => match verify_declared_fields(&a, declared) {
                    Ok(()) => a,
                    Err(e) => return c.fail(tool, e, false),
                },
                Err(e) => return c.fail(tool, e, false),
            };
            resume = ids_in_declaration_order(&actual, declared);
            c.resolved.insert("fieldIds".into(), json!(resume));
            c.completed = resume.len();
            c.result = field_navigation(&base, &table, &resume, &fields)
                .as_object()
                .cloned();
            if resume.len() == fields.len() {
                c.verification = Some(json!({"status": "verified", "createdThisRun": false}));
                return c.success(tool);
            }
        }
        let existing = match rd(
            self,
            MAIN,
            "get_fields",
            json!({"baseId": base, "tableId": table}),
        )
        .await
        {
            Ok(d) => d,
            Err(e) => return err_result(MAIN, "get_fields", &e),
        };
        let Some(before) = find_named_list(&existing, &["fields", "fieldList"]) else {
            return err_result(
                MAIN,
                "get_fields",
                &aerr("invalid_response", "get_fields preflight lacks fields"),
            );
        };
        let mut names = HashSet::new();
        let mut old_ids = HashSet::new();
        for f in &before {
            let (id, name) = (sv(f, &["fieldId", "id"]), sv(f, &["fieldName", "name"]));
            if id.is_empty() || name.is_empty() {
                return err_result(
                    MAIN,
                    "get_fields",
                    &aerr(
                        "invalid_response",
                        "get_fields preflight lacks field identity",
                    ),
                );
            }
            names.insert(name);
            old_ids.insert(id);
        }
        if fields[resume.len()..]
            .iter()
            .any(|f| names.contains(&sv(f, &["fieldName"])))
        {
            return ApiResult::invalid("待新增字段名称已存在；请更新原字段或更换名称");
        }
        let mut all_ids = resume.clone();
        let mut offset = resume.len();
        while offset < fields.len() {
            let end = (offset + 15).min(fields.len());
            let batch = &fields[offset..end];
            let w = wr(
                self,
                "aitable 新增字段",
                tool,
                json!({"baseId": base, "tableId": table}),
                json!({"baseId": base, "tableId": table, "fields": batch}),
            )
            .await;
            let receipt = w.as_ref().ok().cloned().unwrap_or(Value::Null);
            let mut s = step_n(
                c.steps.len() + 1,
                "create fields",
                tool,
                "unknown",
                offset,
                batch.len(),
            );
            if receipt.is_object() {
                s.insert("result".into(), receipt.clone());
            }
            c.steps.push(Value::Object(s));
            let (returned, receipt_err) = created_ids(&receipt, batch);
            if !returned.is_empty() {
                c.effects.push(json!({"tool": tool, "fieldIds": returned}));
            }
            let mut write_err = w.err().map(|e| e.message).or(receipt_err.clone());
            if receipt_err.is_none() && readback_pending(&receipt) {
                write_err = None;
            }
            if let Some(e) = write_err {
                return c.fail(tool, e, false);
            }
            let mut actual = Vec::new();
            let mut read_err: Option<String> = None;
            for attempt in 0..6u32 {
                if attempt > 0 {
                    sleep(Duration::from_secs(1 << (attempt - 1))).await;
                }
                read_err = match read_created(self, &base, &table, &returned).await {
                    Ok(a) => {
                        let e = verify_declared_fields(&a, batch).err();
                        actual = a;
                        e
                    }
                    Err(e) => Some(e),
                };
                if read_err.is_none() {
                    break;
                }
            }
            let mut ids = Vec::new();
            if read_err.is_none() {
                ids = ids_in_declaration_order(&actual, batch);
                if ids.iter().any(|id| old_ids.contains(id)) {
                    read_err = Some("created field identity was not new".into());
                }
            }
            if let Some(e) = read_err {
                c.status = if offset > 0 {
                    "partial_success"
                } else {
                    "unknown"
                }
                .into();
                c.checkpoint = Some(json!({"nextOffset": offset, "inspectBeforeRetry": true}));
                return c.fail(tool, e, false);
            }
            if let Some(Value::Object(last)) = c.steps.last_mut() {
                last.insert("status".into(), json!("verified"));
                let mut res = receipt.as_object().cloned().unwrap_or_default();
                res.insert("fieldIds".into(), json!(ids));
                last.insert("result".into(), Value::Object(res));
            }
            c.completed = end;
            all_ids.extend(ids.iter().cloned());
            c.resolved.insert("fieldIds".into(), json!(all_ids));
            c.result = field_navigation(&base, &table, &all_ids, &fields)
                .as_object()
                .cloned();
            old_ids.extend(ids);
            offset = end;
        }
        c.verification =
            Some(json!({"status": "verified", "newFields": fields.len() - resume.len()}));
        c.success(tool)
    }

    /// 在已有表中批量新增字段，单次最多 15 个，允许部分成功（dws 原子命令 `aitable field create`，含 `--wait`）。
    pub async fn create_field_atomic(
        &self,
        o: AitableFieldCreateAtomicOptions,
    ) -> ApiResult {
        let tool = "create_fields";
        let prepared = (|| -> DtResult<(Value, Vec<Value>)> {
            let base = req(&o.base_id, "base-id")?;
            let table = req(&o.table_id, "table-id")?;
            let name = o.name.as_deref().unwrap_or("");
            let ty = o.field_type.as_deref().unwrap_or("");
            let fields = if let Some(f) = o
                .fields
                .as_ref()
                .filter(|f| !f.is_null() && f.as_str() != Some(""))
            {
                parse_fields_json(f)?
            } else if !name.is_empty() && !ty.is_empty() {
                let mut field = json!({"fieldName": name, "type": ty});
                let options = match &o.options {
                    Some(v) => Some(json_array(v, "options")?),
                    None => None,
                };
                if let Some(cfg) = &o.config {
                    let mut m = json_object(cfg, "config")?;
                    if let Some(opts) = options {
                        m.insert("options".into(), Value::Array(opts));
                    }
                    field["config"] = Value::Object(m);
                } else if let Some(opts) = options {
                    field["config"] = json!({"options": opts});
                }
                if let Some(ai) = &o.ai_config {
                    field["aiConfig"] = Value::Object(json_object(ai, "ai-config")?);
                }
                vec![field]
            } else {
                return Err(verr(
                    "must specify either --fields OR both --name and --type",
                ));
            };
            validate_field_definitions(&fields)?;
            Ok((
                json!({"baseId": base, "tableId": table, "fields": fields}),
                fields,
            ))
        })();
        match prepared {
            Ok((args, fields)) => {
                create_with_wait(
                    self,
                    "aitable 创建字段",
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

    /// 更新字段名称 / 说明 / 配置 / AI 配置，类型不可改（dws `aitable +field-update` / `aitable field update`）。
    ///
    /// 四项至少给一项。`verificationStatus=pending` 只表示待核实，用 `get_fields` 只读核对。
    pub async fn update_field(&self, o: AitableFieldUpdateOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({
                "baseId": req(&o.base_id, "base-id")?,
                "tableId": req(&o.table_id, "table-id")?,
                "fieldId": req(&o.field_id, "field-id")?,
            });
            if let Some(n) = &o.name {
                validate_field_name(n).map_err(|e| verr(format!("--name: {e}")))?;
                a["newFieldName"] = json!(n);
            }
            if let Some(d) = &o.description {
                a["description"] = json!(d);
            }
            if let Some(c) = &o.config {
                a["config"] = Value::Object(json_object(c, "config")?);
            }
            if let Some(c) = &o.ai_config {
                a["aiConfig"] = Value::Object(json_object(c, "ai-config")?);
            }
            if o.name.is_none()
                && o.description.is_none()
                && o.config.is_none()
                && o.ai_config.is_none()
            {
                return Err(verr(
                    "must specify at least one of --name, --description, --config, --ai-config",
                ));
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("aitable 更新字段")
                .to(json!({"tableId": o.table_id, "fieldId": o.field_id})),
            MAIN,
            "update_field",
            args,
        )
        .await
    }

    /// 删除字段（不可逆）（dws `aitable +field-delete` / `aitable field delete`）。
    pub async fn delete_field(
        &self,
        base_id: &str,
        table_id: &str,
        field_id: &str,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            Ok(json!({
                "baseId": req(base_id, "base-id")?,
                "tableId": req(table_id, "table-id")?,
                "fieldId": req(field_id, "field-id")?,
                "confirm": true,
            }))
        })();
        self.write(
            WriteMeta::new("aitable 删除字段")
                .to(json!({"tableId": table_id, "fieldId": field_id})),
            MAIN,
            "delete_field",
            args,
        )
        .await
    }

    /// 搜索单选 / 多选字段的选项（dws `aitable field search-options`）。
    pub async fn search_field_options(
        &self,
        o: AitableFieldSearchOptionsOptions,
    ) -> ApiResult {
        let tool = "search_field_options";
        let args = (|| -> DtResult<Value> {
            let mut a = json!({
                "baseId": req(&o.base_id, "base-id")?,
                "tableId": req(&o.table_id, "table-id")?,
                "fieldId": req(&o.field_id, "field-id")?,
            });
            if let Some(k) = o.keyword.as_deref().filter(|k| !k.is_empty()) {
                a["keyword"] = json!(k);
            }
            if let Some(l) = o.limit.filter(|l| *l > 0) {
                a["limit"] = json!(l);
            }
            Ok(a)
        })();
        match args {
            Ok(a) => self.read(MAIN, tool, a).await,
            Err(e) => err_result(MAIN, tool, &e),
        }
    }

    /// 提交 AI 字段运行请求（dws `aitable +field-run-ai`；也覆盖原子 `aitable field run-ai`）。
    ///
    /// 写前读回字段，确认每个字段唯一存在且已有 aiConfig；写后要求逐字段 `submitted` + 非空 taskId，
    /// 否则 `ok=false`（`aitable_ai_submission_unverified`，data 保留回执），不要直接重试。
    /// `completed` 恒为 false：受理不等于计算完成，用 `wait_field_ai_task` 续验。
    pub async fn run_field_ai(&self, o: AitableFieldRunAiOptions) -> ApiResult {
        let tool = "run_ai_field";
        let prepared = (|| -> DtResult<Value> {
            let base = req(&o.base_id, "base-id")?;
            let table = req(&o.table_id, "table-id")?;
            let fields = match unique_sorted_ids(&o.field_ids, "field-ids") {
                Ok(f) if f.len() <= 10 => f,
                _ => return Err(verr("field-ids 必须为 1-10 个不同 ID")),
            };
            let mut a = json!({"baseId": base, "tableId": table, "fieldIds": fields});
            if !o.record_ids.is_empty() {
                match unique_sorted_ids(&o.record_ids, "record-ids") {
                    Ok(r) if r.len() <= 500 => a["recordIds"] = json!(r),
                    _ => return Err(verr("record-ids 必须为 1-500 个不同 ID")),
                }
            }
            Ok(a)
        })();
        let args = match prepared {
            Ok(a) => a,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let fields: Vec<String> = args["fieldIds"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if self.options().dry_run {
            return ApiResult {
                dry_run: true,
                arguments: Some(args.clone()),
                ..ok_result(MAIN, tool, json!({"executed": false, "arguments": args}))
            };
        }
        let raw = match rd(
            self,
            MAIN,
            "get_fields",
            json!({"baseId": args["baseId"], "tableId": args["tableId"], "fieldIds": fields}),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return err_result(MAIN, "get_fields", &e),
        };
        let Some(actual) = find_named_list(&raw, &["fields"]) else {
            return err_result(
                MAIN,
                "get_fields",
                &aerr("invalid_response", "get_fields lacks fields"),
            );
        };
        for id in &fields {
            let hits: Vec<&Value> = actual
                .iter()
                .filter(|f| sv(f, &["fieldId"]) == *id)
                .collect();
            for f in &hits {
                if !f
                    .get("aiConfig")
                    .and_then(Value::as_object)
                    .is_some_and(|m| !m.is_empty())
                {
                    return ApiResult::invalid("字段尚未读到 aiConfig；请先完成配置回读再运行");
                }
            }
            if hits.len() != 1 {
                return ApiResult::invalid("AI 字段不存在或不唯一");
            }
        }
        let r = self
            .write(
                WriteMeta::new("aitable 运行 AI 字段")
                    .to(json!({"tableId": args["tableId"], "fieldIds": fields})),
                MAIN,
                tool,
                Ok(args),
            )
            .await;
        if !r.ok {
            return r;
        }
        let receipt = r.data.clone().unwrap_or(Value::Null);
        let submitted = find_named_list(&receipt, &["tasks"]).is_some_and(|tasks| {
            let mut wanted: HashSet<&String> = fields.iter().collect();
            tasks.len() == fields.len()
                && tasks.iter().all(|t| {
                    wanted.remove(&sv(t, &["fieldId"]))
                        && t.get("status").and_then(Value::as_str) == Some("submitted")
                        && !sv(t, &["taskId"]).is_empty()
                })
                && wanted.is_empty()
        });
        if submitted {
            return ApiResult {
                data: Some(
                    json!({"status": "submitted", "completed": false, "fieldIds": fields, "receipt": receipt}),
                ),
                ..r
            };
        }
        ApiResult {
            ok: false,
            error: Some("AI 运行请求已返回，但下游没有可核实的逐字段受理或任务状态；请核查回执与目标记录，不要直接重试".into()),
            error_code: Some("aitable_ai_submission_unverified".into()),
            data: Some(json!({"status": "submitted_unverified", "completed": false, "fieldIds": fields, "receipt": receipt})),
            ..r
        }
    }

    /// 发现当前数据表可配置的内置 AI 字段插件与配置结构（dws `aitable field ai-plugins`）。返回 MCP `data`。
    pub async fn list_field_ai_plugins(&self, base_id: &str, table_id: &str) -> ApiResult {
        let tool = "list_builtin_ai_field_plugins";
        match (req(base_id, "base-id"), req(table_id, "table-id")) {
            (Ok(b), Ok(t)) => read_data(self, MAIN, tool, json!({"baseId": b, "tableId": t})).await,
            (Err(e), _) | (_, Err(e)) => err_result(MAIN, tool, &e),
        }
    }

    /// 查询数据表字段编组及组内字段 ID（dws `aitable field-group list`）。返回 MCP `data`。
    pub async fn list_field_groups(&self, base_id: &str, table_id: &str) -> ApiResult {
        let tool = "list_field_groups";
        match (req(base_id, "base-id"), req(table_id, "table-id")) {
            (Ok(b), Ok(t)) => read_data(self, MAIN, tool, json!({"baseId": b, "tableId": t})).await,
            (Err(e), _) | (_, Err(e)) => err_result(MAIN, tool, &e),
        }
    }

    /// 为指定字段创建列编组（dws `aitable field-group create`）。
    ///
    /// 返回 `data`；`verificationStatus=pending` 时用 `list_field_groups` 只读核对，不要重放写入。
    pub async fn create_field_group(&self, o: AitableFieldGroupCreateOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({
                "baseId": req(&o.base_id, "base-id")?,
                "tableId": req(&o.table_id, "table-id")?,
                "name": req(&o.name, "name")?,
                "fieldIds": group_field_ids(&o.field_ids)?,
            });
            if let Some(d) = o.description.as_deref().filter(|d| !d.is_empty()) {
                a["description"] = json!(d);
            }
            if let Some(c) = o.confirm_empty_group {
                a["confirmEmptyGroup"] = json!(c);
            }
            Ok(a)
        })();
        let r = self
            .write(
                WriteMeta::new("aitable 创建字段编组")
                    .to(json!({"tableId": o.table_id, "name": o.name})),
                MAIN,
                "create_field_group",
                args,
            )
            .await;
        field_group_write(r)
    }

    /// 更新字段编组名称或说明（dws `aitable field-group update`）。至少给 `name` / `description` 之一。
    pub async fn update_field_group(&self, o: AitableFieldGroupUpdateOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({
                "baseId": req(&o.base_id, "base-id")?,
                "tableId": req(&o.table_id, "table-id")?,
                "groupId": req(&o.group_id, "group-id")?,
            });
            if o.name.is_none() && o.description.is_none() {
                return Err(verr(
                    "at least one of the flags in the group [name description] is required",
                ));
            }
            if let Some(n) = &o.name {
                if n.trim().is_empty() {
                    return Err(verr("--name 显式传入时必须为非空白字符串"));
                }
                a["name"] = json!(n);
            }
            if let Some(d) = &o.description {
                a["description"] = json!(d);
            }
            Ok(a)
        })();
        let r = self
            .write(
                WriteMeta::new("aitable 更新字段编组")
                    .to(json!({"tableId": o.table_id, "groupId": o.group_id})),
                MAIN,
                "update_field_group",
                args,
            )
            .await;
        field_group_write(r)
    }

    /// 取消字段编组，保留字段和数据（dws `aitable field-group ungroup`）。
    pub async fn ungroup_fields(
        &self,
        base_id: &str,
        table_id: &str,
        group_id: &str,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            Ok(json!({
                "baseId": req(base_id, "base-id")?,
                "tableId": req(table_id, "table-id")?,
                "groupId": req(group_id, "group-id")?,
            }))
        })();
        let r = self
            .write(
                WriteMeta::new("aitable 取消字段编组")
                    .to(json!({"tableId": table_id, "groupId": group_id})),
                MAIN,
                "ungroup_field_group",
                args,
            )
            .await;
        field_group_write(r)
    }

    /// 把字段移入编组或移出编组（dws `aitable field-group move-fields`）。
    pub async fn move_fields_to_group(
        &self,
        o: AitableFieldGroupMoveOptions,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({
                "baseId": req(&o.base_id, "base-id")?,
                "tableId": req(&o.table_id, "table-id")?,
                "fieldIds": group_field_ids(&o.field_ids)?,
            });
            if let Some(t) = &o.target_group_id {
                if t.trim().is_empty() {
                    return Err(verr(
                        "--target-group-id 显式传入时必须为非空白字符串；移出编组请省略此参数",
                    ));
                }
                a["targetGroupId"] = json!(t.trim());
            }
            if let Some(c) = o.confirm_empty_group {
                a["confirmEmptyGroup"] = json!(c);
            }
            Ok(a)
        })();
        let r = self
            .write(
                WriteMeta::new("aitable 移动字段编组")
                    .to(json!({"tableId": o.table_id, "fieldIds": o.field_ids})),
                MAIN,
                "move_field_group_fields",
                args,
            )
            .await;
        field_group_write(r)
    }
}
