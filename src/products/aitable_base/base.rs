//! Base：列表 / 搜索 / 目录 / 主键文档 / 创建 / 更新 / 删除 / 复制 / 结构快照 / 一次性搭建，以及模板搜索。
use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::url::parse_url;
use super::util::*;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::DtResult;

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `list_bases` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableBaseListOptions {
    /// 每页数量（默认 10，最大 10，由服务端校验）
    pub limit: Option<i64>,
    /// 分页游标，首次不传
    pub cursor: Option<String>,
}

/// `create_base` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableBaseCreateOptions {
    /// Base 名称（必填）
    pub name: String,
    /// 目标知识库文件夹节点 ID（或标准节点 URL，由 MCP 解析）
    pub folder_id: Option<String>,
    /// 目标工作空间 ID
    pub workspace_id: Option<String>,
    /// 模板 ID（`search_templates` 获取）
    pub template_id: Option<String>,
}

/// `copy_base` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableBaseCopyOptions {
    /// 源 Base ID 或标准 Base 节点 URL（必填）
    pub base_id: String,
    /// 目标文件夹 dentryUuid / 节点 URL / Drive 文件夹 URL；不传复制到源 Base 工作区根目录
    pub target_folder_id: Option<String>,
    /// 仅复制结构（不含记录数据）
    pub only_struct: bool,
    /// 复制后重命名，1-50 个字符
    pub new_name: Option<String>,
}

/// `bootstrap_base` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableBaseBootstrapOptions {
    /// 新 Base 名称（必填）
    pub name: String,
    /// 目标知识库文件夹 ID
    pub folder_id: Option<String>,
    /// 模板 ID
    pub template_id: Option<String>,
    /// 表结构 JSON 数组（或其 JSON 字符串）：`[{"name":"任务","fields":[{"fieldName":"标题","type":"text"}]}]`，
    /// 1-100 张表；字段对象只允许 fieldName / type / config / description / aiConfig
    pub tables: Value,
}

/// `search_templates` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableTemplateSearchOptions {
    /// 模板名称关键词（不传返回热门）
    pub query: Option<String>,
    /// 每页数量，默认 10，最大 30
    pub limit: Option<i64>,
    /// 分页游标
    pub cursor: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 投影                                                                */
/* ------------------------------------------------------------------ */

fn base_list_project(op: &str, data: &Value) -> DtResult<Vec<Value>> {
    let raw = resolve_named_list(
        op,
        data,
        &["bases", "result", "data", "list", "items", "records"],
        &["bases", "list", "items", "result", "data", "records"],
    )?;
    project_list(
        op,
        raw,
        "baseId",
        &["baseId", "base_id", "id"],
        "baseName",
        &["baseName", "base_name", "name", "title"],
        true,
    )
}

/// dws `outputBasePage`。
fn base_page(bases: Vec<Value>, data: &Value, cursor: &str) -> DtResult<Value> {
    let (mut next, mut more, mut known) = pagination(data);
    if known && !more {
        next.clear();
    }
    if !next.is_empty() {
        more = true;
        known = true;
        if next == cursor.trim() {
            return Err(aerr(
                "aitable_cursor_stalled",
                "Base 列表返回了未前进的分页游标",
            ));
        }
    }
    if known && more && next.is_empty() {
        return Err(aerr(
            "aitable_cursor_missing",
            "Base 列表还有后续数据但未返回游标",
        ));
    }
    let mut out = Map::new();
    out.insert("count".into(), json!(bases.len()));
    out.insert("bases".into(), Value::Array(bases));
    if known {
        out.insert("hasMore".into(), json!(more));
    }
    if !next.is_empty() {
        out.insert("nextCursor".into(), json!(next));
    }
    Ok(Value::Object(out))
}

fn base_nav(v: &Value, base_id: &str) -> Value {
    let obj = response_object(v);
    let mut id = sv(obj, &["baseId"]);
    if id.is_empty() {
        id = sv(obj, &["newBaseId"]);
    }
    if id != base_id {
        return Value::Null;
    }
    obj.clone()
}

fn copied_base_id(v: &Value, source: &str) -> String {
    let explicit = find_string(v, &["newBaseId"]);
    if !explicit.is_empty() && explicit != source && valid_opaque_id(&explicit) {
        return explicit;
    }
    if let Some(d @ Value::Object(_)) = v.get("data") {
        let id = sv(d, &["baseId"]).trim().to_string();
        if !id.is_empty() && id != source && valid_opaque_id(&id) {
            return id;
        }
    }
    let id = sv(v, &["baseId"]).trim().to_string();
    if !id.is_empty() && id != source && valid_opaque_id(&id) {
        return id;
    }
    String::new()
}

/// 新建表的回读延迟（dws `createdTableReadbackDelays`），总时限 60 秒。
const TABLE_READBACK_DELAYS_MS: [u64; 10] =
    [250, 1000, 2000, 4000, 8000, 8000, 8000, 8000, 8000, 8000];

/// dws `readCreatedTableEventually`：表或字段暂不可见时按退避重读；返回 (表对象, 字段, 错误)。
pub(super) async fn read_created_table(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
) -> (Option<Value>, Vec<Value>, Option<String>) {
    let started = Instant::now();
    let limit = Duration::from_secs(60);
    let table_missing_marker = format!("fail to find the resource Sheet identified by {table}");
    let mut found_table: Option<Value> = None;
    let mut last: Option<String> = None;
    for attempt in 0..=TABLE_READBACK_DELAYS_MS.len() {
        match rd(bot, MAIN, "get_tables", json!({"baseId": base, "tableIds": [table]})).await {
            Ok(detail) => match find_named_list(&detail, &["tables", "tableList"]) {
                None => {
                    return (
                        None,
                        vec![],
                        Some(format!(
                            "get_tables response is missing the tables collection for created tableId {table}"
                        )),
                    )
                }
                Some(tables) => {
                    if let Some(t) = tables
                        .iter()
                        .find(|t| sv(t, &["tableId", "sheetId", "id"]) == table)
                    {
                        found_table = Some(t.clone());
                        break;
                    }
                    if !tables.is_empty() {
                        return (None, vec![], Some(format!(
                            "get_tables does not identify created tableId {table}; resume verification without recreating the table"
                        )));
                    }
                    last = None;
                }
            },
            Err(e) => {
                if !e.message.contains(&table_missing_marker) {
                    return (None, vec![], Some(e.message));
                }
                last = Some(e.message);
            }
        }
        let Some(ms) = TABLE_READBACK_DELAYS_MS.get(attempt) else {
            break;
        };
        let d = Duration::from_millis(*ms);
        if started.elapsed() + d > limit {
            break;
        }
        sleep(d).await;
    }
    let Some(table_obj) = found_table else {
        return (None, vec![], Some(last.unwrap_or_else(|| format!(
            "created tableId {table} is still not readable after {} reads; resume verification without recreating the table",
            TABLE_READBACK_DELAYS_MS.len() + 1
        ))));
    };
    for attempt in 0..=TABLE_READBACK_DELAYS_MS.len() {
        match rd(
            bot,
            MAIN,
            "get_fields",
            json!({"baseId": base, "tableId": table}),
        )
        .await
        {
            Ok(data) => {
                return match find_named_list(&data, &["fields", "fieldList"]) {
                    Some(list) => (Some(table_obj), list, None),
                    None => (
                        Some(table_obj),
                        vec![],
                        Some(format!(
                            "field read-back for table {table} is missing the fields collection"
                        )),
                    ),
                };
            }
            Err(e) => {
                let missing = e.message.contains(&table_missing_marker)
                    || e.code.as_deref() == Some("InvalidRequest.ResourceNotFound");
                if !missing {
                    return (Some(table_obj), vec![], Some(e.message));
                }
                last = Some(e.message);
            }
        }
        let Some(ms) = TABLE_READBACK_DELAYS_MS.get(attempt) else {
            break;
        };
        let d = Duration::from_millis(*ms);
        if started.elapsed() + d > limit {
            break;
        }
        sleep(d).await;
    }
    (
        Some(table_obj),
        vec![],
        Some(last.unwrap_or_else(|| {
            format!("fields of created tableId {table} are still not readable")
        })),
    )
}

struct BootstrapTable {
    name: String,
    fields: Vec<Value>,
}

/// dws `parseBootstrapTables`。
fn parse_bootstrap_tables(v: &Value) -> DtResult<Vec<BootstrapTable>> {
    let items = match json_arg(v, "tables") {
        Ok(Value::Array(a)) if !a.is_empty() => a,
        Ok(_) => return Err(verr("--tables 必须是非空 JSON 数组")),
        Err(e) => return Err(verr(format!("--tables 不是合法 JSON 数组：{}", e.message))),
    };
    if items.len() > 100 {
        return Err(verr("--tables 最多接受 100 张表"));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        if !item.is_object() {
            return Err(verr(format!("--tables[{i}] 必须是 JSON 对象")));
        }
        let name = sv(item, &["name"]).trim().to_string();
        if name.is_empty() || !seen.insert(name.clone()) {
            return Err(verr(format!("--tables[{i}].name 必须非空且不能重复")));
        }
        let fields = match item.get("fields") {
            None => vec![],
            Some(Value::Array(a)) => a.clone(),
            Some(_) => return Err(verr(format!("--tables[{i}].fields 必须是 JSON 数组"))),
        };
        let mut names = HashSet::new();
        for (j, f) in fields.iter().enumerate() {
            let n =
                validate_bootstrap_field(f, &format!("--tables[{i}].fields[{j}]")).map_err(verr)?;
            if !names.insert(n.clone()) {
                return Err(verr(format!(
                    "--tables[{i}].fields[{j}].fieldName {n:?} 不能重复"
                )));
            }
        }
        validate_create_table_capabilities(&fields, &format!("--tables[{i}].fields"))
            .map_err(verr)?;
        out.push(BootstrapTable { name, fields });
    }
    Ok(out)
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl crate::products::AitableApi<'_> {
    /// 最近访问的 Base 列表（dws `aitable +base-list` / `aitable base list` / `aitable list`）。
    ///
    /// 返回 `{count, bases:[{baseId, baseName, url?, links?}], hasMore?, nextCursor?}`；
    /// 缺失或形状错误的列表、未前进的游标都是错误。
    pub async fn list_bases(&self, o: AitableBaseListOptions) -> ApiResult {
        let tool = "list_bases";
        let mut p = Map::new();
        if let Some(l) = o.limit {
            p.insert("limit".into(), json!(l));
        }
        if let Some(c) = &o.cursor {
            p.insert("cursor".into(), json!(c));
        }
        let data = match rd(self, MAIN, tool, Value::Object(p)).await {
            Ok(d) => d,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        match base_list_project(tool, &data)
            .and_then(|b| base_page(b, &data, o.cursor.as_deref().unwrap_or("")))
        {
            Ok(v) => ok_result(MAIN, tool, v),
            Err(e) => err_with_data(MAIN, tool, &e, data),
        }
    }

    /// 按名称关键词搜索 Base（dws `aitable +base-search` / `aitable base search` / `aitable search`）。
    ///
    /// `query` 必填；返回结构同 [`Self::list_bases`]。
    pub async fn search_bases(&self, query: &str, cursor: Option<&str>) -> ApiResult {
        let tool = "search_bases";
        let q = match req(query, "query") {
            Ok(q) => q,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let mut p = json!({"query": q});
        if let Some(c) = cursor {
            p["cursor"] = json!(c);
        }
        let data = match rd(self, MAIN, tool, p).await {
            Ok(d) => d,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        match base_list_project(tool, &data).and_then(|b| base_page(b, &data, cursor.unwrap_or("")))
        {
            Ok(v) => ok_result(MAIN, tool, v),
            Err(e) => err_with_data(MAIN, tool, &e, data),
        }
    }

    /// Base 目录信息：tables / dashboards 摘要（dws `aitable +base-get` / `aitable base get` / `aitable info`）。
    pub async fn get_base(&self, base_id: &str) -> ApiResult {
        match req(base_id, "base-id") {
            Ok(b) => self.read(MAIN, "get_base", json!({"baseId": b})).await,
            Err(e) => err_result(MAIN, "get_base", &e),
        }
    }

    /// 查询记录主键文档是否存在及其 dentryUuid（dws `aitable +base-get-primary-doc-id` /
    /// `aitable base get-primary-doc-id`）。优先 `get_cell_doc`，工具不存在时回退 `get_base_primary_doc_id`。
    pub async fn get_base_primary_doc_id(
        &self,
        base_id: &str,
        table_id: &str,
        record_id: &str,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            Ok(json!({
                "baseId": req(base_id, "base-id")?,
                "tableId": req(table_id, "table-id")?,
                "recordId": req(record_id, "record-id")?,
            }))
        })();
        match args {
            Ok(a) => read_compat(self, "get_cell_doc", "get_base_primary_doc_id", a).await,
            Err(e) => err_result(MAIN, "get_cell_doc", &e),
        }
    }

    /// 创建 Base（dws `aitable base create` / `aitable create`）。
    ///
    /// 返回 MCP 回执的 `data`；`verificationStatus=pending` 时需只读核对（`get_base`），不要重放创建。
    pub async fn create_base(&self, o: AitableBaseCreateOptions) -> ApiResult {
        let tool = "create_base";
        let args = (|| -> DtResult<Value> {
            let mut a = json!({"baseName": req(&o.name, "name")?});
            for (k, v) in [
                ("folderId", &o.folder_id),
                ("workspaceId", &o.workspace_id),
                ("templateId", &o.template_id),
            ] {
                if let Some(v) = v.as_deref().filter(|s| !s.is_empty()) {
                    a[k] = json!(v);
                }
            }
            Ok(a)
        })();
        let snapshot = args.as_ref().ok().cloned().unwrap_or(Value::Null);
        let r = self
            .write(
                WriteMeta::new("aitable 创建 Base").to(json!({"name": o.name})),
                MAIN,
                tool,
                args,
            )
            .await;
        navigation_result(tool, &snapshot, r)
    }

    /// 更新 Base 名称（可选备注）（dws `aitable +base-update` / `aitable base update`）。
    pub async fn update_base(
        &self,
        base_id: &str,
        name: &str,
        desc: Option<&str>,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a =
                json!({"baseId": req(base_id, "base-id")?, "newBaseName": req(name, "name")?});
            if let Some(d) = desc {
                a["description"] = json!(d);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("aitable 更新 Base").to(json!({"baseId": base_id})),
            MAIN,
            "update_base",
            args,
        )
        .await
    }

    /// 删除 Base（不可逆）（dws `aitable +base-delete` / `aitable base delete`）。dws 的 `--yes` 确认未移植。
    pub async fn delete_base(&self, base_id: &str, reason: Option<&str>) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({"baseId": req(base_id, "base-id")?, "confirm": true});
            if let Some(r) = reason {
                a["reason"] = json!(r);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("aitable 删除 Base").to(json!({"baseId": base_id})),
            MAIN,
            "delete_base",
            args,
        )
        .await
    }

    /// 复制 Base，可选重命名，并读回验证新 Base（dws `aitable +base-copy`；也覆盖 `aitable base copy`）。
    ///
    /// 返回 `aitable.composite.v1` 回执：`result.newBaseId`、`result.base`（读回）、url / links；
    /// 读回失败为 `partial_success`，新 Base ID 不可知为 `unknown`（均 `ok=false`，data 保留回执）。
    pub async fn copy_base(&self, o: AitableBaseCopyOptions) -> ApiResult {
        let tool = "copy_base";
        let base_id = o.base_id.trim().to_string();
        if base_id.is_empty() {
            return ApiResult::invalid("--base-id 不能为空");
        }
        let mut source = base_id.clone();
        if base_id.contains("://") {
            match parse_url(&base_id) {
                Ok(t) => source = sv(&t, &["baseId"]),
                Err(e) => return err_result(MAIN, tool, &e),
            }
        }
        let folder = o
            .target_folder_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string();
        let new_name = o.new_name.as_deref().unwrap_or("").trim().to_string();
        if o.new_name.is_some() && (new_name.is_empty() || new_name.chars().count() > 50) {
            return ApiResult::invalid("--new-name 必须包含 1-50 个字符");
        }
        let mut params = json!({"baseId": base_id, "onlyCopyMeta": o.only_struct});
        if !folder.is_empty() {
            params["targetFolderId"] = json!(folder);
        }
        let mut c = Composite::new("base_copy");
        c.resolved.insert("sourceBaseId".into(), json!(base_id));
        if folder.is_empty() {
            c.resolved
                .insert("target".into(), json!("source_workspace_root"));
        } else {
            c.resolved.insert("targetFolderId".into(), json!(folder));
        }
        if !new_name.is_empty() {
            c.resolved.insert("newName".into(), json!(new_name));
        }
        let mut s = step(1, "copy base", tool, "planned");
        s.insert("arguments".into(), params.clone());
        c.plan.push(Value::Object(s));
        if !new_name.is_empty() {
            let mut s = step(2, "rename copied base", "update_base", "planned");
            s.insert(
                "arguments".into(),
                json!({"baseId": "<newBaseId>", "newBaseName": new_name}),
            );
            c.plan.push(Value::Object(s));
        }
        if self.options().dry_run {
            return c.planned(tool);
        }
        let write = wr(
            self,
            "aitable 复制 Base",
            tool,
            json!({"baseId": base_id}),
            params,
        )
        .await;
        let write_data = write.as_ref().ok().cloned().unwrap_or(Value::Null);
        let new_id = copied_base_id(&write_data, &source);
        if new_id.is_empty() {
            let cause = match &write {
                Err(e) => format!("copy_base response error: {}; newBaseId is unavailable", e.message),
                Ok(_) => "copy_base response is missing a valid copied Base ID (newBaseId or data.baseId)".into(),
            };
            c.status = "unknown".into();
            return c.fail(tool, cause, false);
        }
        let mut res = Map::new();
        res.insert("newBaseId".into(), json!(new_id));
        preserve_nav(&mut res, &base_nav(&write_data, &new_id));
        let mut effect = Map::new();
        effect.insert("tool".into(), json!(tool));
        effect.insert("newBaseId".into(), json!(new_id));
        preserve_nav(&mut effect, &Value::Object(res.clone()));
        c.effects.push(Value::Object(effect));
        let mut receipt = Map::new();
        receipt.insert("newBaseId".into(), json!(new_id));
        preserve_nav(&mut receipt, &Value::Object(res.clone()));
        let mut s = step(1, "copy base", tool, "completed");
        s.insert("result".into(), Value::Object(receipt));
        c.steps.push(Value::Object(s));
        c.result = Some(res);

        let mut rename_err: Option<String> = None;
        if !new_name.is_empty() {
            let r = wr(
                self,
                "aitable 重命名复制的 Base",
                "update_base",
                json!({"baseId": new_id}),
                json!({"baseId": new_id, "newBaseName": new_name}),
            )
            .await;
            let mut s = step(2, "rename copied base", "update_base", "completed");
            match r {
                Ok(d) => {
                    if d.is_object() {
                        s.insert("result".into(), d);
                    }
                }
                Err(e) => {
                    s.insert("status".into(), json!("unknown"));
                    s.insert("error".into(), json!(e.message));
                    rename_err = Some(e.message);
                }
            }
            c.steps.push(Value::Object(s));
        }
        let read = rd(self, MAIN, "get_base", json!({"baseId": new_id})).await;
        let verify: Result<Value, String> = match read {
            Err(e) => Err(e.message),
            Ok(back) => {
                let actual = sv(response_object(&back), &["baseId"]);
                if actual.is_empty() {
                    Err("get_base read-back is missing baseId".into())
                } else if actual != new_id {
                    Err(format!(
                        "get_base read-back identity mismatch: got {actual:?}, want {new_id:?}"
                    ))
                } else {
                    let mut nav = Map::new();
                    preserve_nav(&mut nav, &base_nav(&back, &new_id));
                    preserve_nav(&mut nav, &Value::Object(c.result_mut().clone()));
                    for (k, v) in nav {
                        c.result_mut().insert(k, v);
                    }
                    if !new_name.is_empty() {
                        let got = find_string(&back, &["baseName", "name", "title"]);
                        if got.is_empty() {
                            Err("get_base read-back is missing the copied Base name".into())
                        } else if got != new_name {
                            Err(format!(
                                "get_base read-back name mismatch: got {got:?}, want {new_name:?}"
                            ))
                        } else {
                            Ok(back)
                        }
                    } else {
                        Ok(back)
                    }
                }
            }
        };
        let back = match verify {
            Ok(b) => b,
            Err(e) => {
                c.status = "partial_success".into();
                c.verification = Some(json!({"status": "failed", "newBaseId": new_id, "error": e}));
                if let Some(re) = &rename_err {
                    c.warnings
                        .push(format!("rename call also returned an error: {re}"));
                }
                return c.fail(tool, e, false);
            }
        };
        if rename_err.is_some() {
            if let Some(Value::Object(last)) = c.steps.last_mut() {
                last.insert("status".into(), json!("recovered"));
            }
            c.warnings.push(
                "rename response was an error, but the requested name was proven by read-back"
                    .into(),
            );
        }
        c.completed = c.plan.len();
        let mut ver = json!({"status": "verified", "newBaseId": new_id});
        if !new_name.is_empty() {
            ver["baseName"] = json!(new_name);
            c.effects
                .push(json!({"tool": "update_base", "newBaseId": new_id, "baseName": new_name}));
        }
        c.verification = Some(ver);
        c.result_mut().insert("base".into(), back);
        c.success(tool)
    }

    /// 读取 Base、全部数据表、字段和视图的结构快照并严格校验每层响应（dws `aitable +base-schema-snapshot`）。
    ///
    /// 返回 composite 回执，`result = {base, tables:[{tableId, summary, detail, fields, views}]}`。
    pub async fn snapshot_base_schema(&self, base_id: &str) -> ApiResult {
        let tool = "get_base";
        let base_id = match req(base_id, "base-id") {
            Ok(b) => b,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let fail = |t: &str, m: String| err_result(MAIN, t, &aerr("invalid_response", m));
        let base = match rd(self, MAIN, tool, json!({"baseId": base_id})).await {
            Ok(b) => b,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        if !deep_contains(&base, &base_id) {
            return fail(
                tool,
                format!("get_base response does not identify requested baseId {base_id}"),
            );
        }
        let Some(tables) = find_named_list(&base, &["tables", "tableList", "sheets"]) else {
            return fail(
                tool,
                "get_base response is missing the tables collection".into(),
            );
        };
        let mut c = Composite::new("base_schema_snapshot");
        c.requested = tables.len();
        c.resolved.insert("baseId".into(), json!(base_id));
        let mut snaps = Vec::with_capacity(tables.len());
        for (i, table) in tables.iter().enumerate() {
            let tid = sv(table, &["tableId", "sheetId", "id"]);
            if tid.is_empty() {
                return fail(tool, format!("get_base tables[{i}] is missing tableId"));
            }
            let detail = match rd(
                self,
                MAIN,
                "get_tables",
                json!({"baseId": base_id, "tableIds": [tid]}),
            )
            .await
            {
                Ok(d) if deep_contains(&d, &tid) => d,
                Ok(_) => {
                    return fail(
                        "get_tables",
                        format!("get_tables response does not identify tableId {tid}"),
                    )
                }
                Err(e) => return err_result(MAIN, "get_tables", &e),
            };
            let fields = match rd(
                self,
                MAIN,
                "get_fields",
                json!({"baseId": base_id, "tableId": tid}),
            )
            .await
            {
                Ok(d) => match find_named_list(&d, &["fields", "fieldList"]) {
                    Some(f) => f,
                    None => {
                        return fail(
                            "get_fields",
                            format!(
                                "get_fields response for {tid} is missing the fields collection"
                            ),
                        )
                    }
                },
                Err(e) => return err_result(MAIN, "get_fields", &e),
            };
            let views = match rd(
                self,
                MAIN,
                "get_views",
                json!({"baseId": base_id, "tableId": tid}),
            )
            .await
            {
                Ok(d) => match find_named_list(&d, &["views", "viewList"]) {
                    Some(v) => v,
                    None => {
                        return fail(
                            "get_views",
                            format!("get_views response for {tid} is missing the views collection"),
                        )
                    }
                },
                Err(e) => return err_result(MAIN, "get_views", &e),
            };
            snaps.push(json!({"tableId": tid, "summary": table, "detail": detail, "fields": fields, "views": views}));
            c.completed = i + 1;
        }
        c.result_mut().insert("base".into(), base);
        c.result_mut().insert("tables".into(), Value::Array(snaps));
        c.verification = Some(json!({"status": "verified", "tableCount": tables.len()}));
        c.success(tool)
    }

    /// 一次创建 Base、数据表和字段，逐层读回验证（dws `aitable +base-bootstrap`）。
    ///
    /// 表内字段按 15 个拆批（`create_table` 带前 15 个，其余 `create_fields`）；任何一步失败都返回
    /// `ok=false` 的 composite 回执，`knownSideEffects` / `checkpoint` 说明已创建的对象，不要盲目重试。
    pub async fn bootstrap_base(&self, o: AitableBaseBootstrapOptions) -> ApiResult {
        let tool = "create_base";
        let name = match req(&o.name, "name") {
            Ok(n) => n,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let tables = match parse_bootstrap_tables(&o.tables) {
            Ok(t) => t,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let mut c = Composite::new("base_bootstrap");
        c.requested = tables.len();
        c.plan
            .push(Value::Object(step(1, "create base", tool, "planned")));
        for (i, t) in tables.iter().enumerate() {
            let mut s = step_n(
                i + 2,
                "create and verify table",
                "create_table",
                "planned",
                0,
                t.fields.len(),
            );
            s.insert("arguments".into(), json!({"name": t.name}));
            c.plan.push(Value::Object(s));
        }
        if self.options().dry_run {
            return c.planned(tool);
        }
        let mut base_args = json!({"baseName": name});
        if let Some(f) = &o.folder_id {
            base_args["folderId"] = json!(f);
        }
        if let Some(t) = &o.template_id {
            base_args["templateId"] = json!(t);
        }
        let base_data = match wr(
            self,
            "aitable 搭建 Base",
            tool,
            json!({"name": name}),
            base_args,
        )
        .await
        {
            Ok(d) => d,
            Err(e) => {
                c.status = "unknown".into();
                c.failed = tables.len();
                c.checkpoint = Some(
                    json!({"nextStep": "resolve whether base was created before retrying", "name": name}),
                );
                c.next = format!("aitable().search_bases(query={name:?})");
                return c.fail(tool, e.message, false);
            }
        };
        let base_id = find_string(&base_data, &["baseId"]);
        if base_id.is_empty() {
            c.status = "unknown".into();
            c.checkpoint = Some(
                json!({"nextStep": "locate the created Base by exact name before retrying", "name": name, "createReceipt": base_data}),
            );
            c.next = format!("aitable().search_bases(query={name:?})");
            return c.fail(tool, "create_base response is missing baseId", false);
        }
        c.resolved.insert("baseId".into(), json!(base_id));
        {
            let r = c.result_mut();
            r.insert("baseId".into(), json!(base_id));
            r.insert("tables".into(), json!([]));
            preserve_nav(r, &base_nav(&base_data, &base_id));
        }
        c.next = format!("aitable().get_base(base_id={base_id:?})");
        c.effects.push(json!({"tool": tool, "baseId": base_id}));
        let mut s = step(1, "create base", tool, "completed");
        if base_data.is_object() {
            s.insert("result".into(), base_data.clone());
        }
        c.steps.push(Value::Object(s));
        match rd(self, MAIN, "get_base", json!({"baseId": base_id})).await {
            Ok(back) if sv(response_object(&back), &["baseId"]) == base_id => {
                let mut nav = Map::new();
                preserve_nav(&mut nav, &base_nav(&back, &base_id));
                preserve_nav(&mut nav, &Value::Object(c.result_mut().clone()));
                for (k, v) in nav {
                    c.result_mut().insert(k, v);
                }
            }
            other => {
                let msg = match other {
                    Err(e) => e.message,
                    Ok(_) => format!("get_base does not identify created baseId {base_id}"),
                };
                c.status = "partial_success".into();
                c.checkpoint = Some(json!({"nextTableIndex": 0, "baseId": base_id}));
                return c.fail(tool, msg, false);
            }
        }
        let mut created: Vec<Value> = Vec::new();
        for (index, spec) in tables.iter().enumerate() {
            let initial_end = spec.fields.len().min(15);
            let create = wr(
                self,
                "aitable 搭建数据表",
                "create_table",
                json!({"baseId": base_id, "name": spec.name}),
                json!({"baseId": base_id, "tableName": spec.name, "fields": spec.fields[..initial_end]}),
            )
            .await;
            let create_data = create.as_ref().ok().cloned().unwrap_or(Value::Null);
            let table_id = find_string(&create_data, &["tableId", "sheetId"]);
            if create.is_err() || table_id.is_empty() {
                let msg = match create {
                    Err(e) => e.message,
                    Ok(_) => format!(
                        "create_table response for {:?} is missing tableId",
                        spec.name
                    ),
                };
                c.status = "partial_success".into();
                c.completed = index;
                c.failed = tables.len() - index;
                c.checkpoint = Some(json!({"nextTableIndex": index, "baseId": base_id}));
                return c.fail(tool, msg, false);
            }
            let mut effect = Map::new();
            for (k, v) in [
                ("tool", "create_table"),
                ("baseId", &base_id),
                ("tableId", &table_id),
                ("name", &spec.name),
            ] {
                effect.insert(k.into(), json!(v));
            }
            preserve_nav(&mut effect, response_object(&create_data));
            c.effects.push(Value::Object(effect.clone()));
            let effect_index = c.effects.len() - 1;
            c.next = format!("aitable().get_tables(base_id={base_id:?}, table_ids=[{table_id:?}])");
            let mut offset = initial_end;
            while offset < spec.fields.len() {
                let end = (offset + 15).min(spec.fields.len());
                if let Err(e) = wr(
                    self,
                    "aitable 搭建字段",
                    "create_fields",
                    json!({"baseId": base_id, "tableId": table_id}),
                    json!({"baseId": base_id, "tableId": table_id, "fields": spec.fields[offset..end]}),
                )
                .await
                {
                    c.warnings.push(format!(
                        "create_fields offset {offset} returned an error; checking final field state: {}",
                        e.message
                    ));
                }
                offset = end;
            }
            let (table_read, fields, mut verify_err) =
                read_created_table(self, &base_id, &table_id).await;
            let Some(table_read) = table_read else {
                c.status = "partial_success".into();
                c.completed = index;
                c.failed = tables.len() - index;
                c.checkpoint = Some(
                    json!({"nextTableIndex": index, "baseId": base_id, "tableId": table_id, "step": "verify table and fields"}),
                );
                return c.fail(tool, verify_err.unwrap_or_default(), false);
            };
            let mut nav = Map::new();
            preserve_nav(&mut nav, &table_read);
            preserve_nav(&mut nav, &Value::Object(effect.clone()));
            if let Some(Value::Object(e)) = c.effects.get_mut(effect_index) {
                for (k, v) in nav {
                    e.insert(k, v);
                }
            }
            if verify_err.is_none() {
                verify_err = verify_declared_fields(&fields, &spec.fields).err();
            }
            if let Some(err) = verify_err {
                c.status = "partial_success".into();
                c.completed = index;
                c.failed = tables.len() - index;
                c.checkpoint = Some(
                    json!({"nextTableIndex": index, "baseId": base_id, "tableId": table_id, "step": "repair fields"}),
                );
                return c.fail(tool, err, false);
            }
            c.completed = index + 1;
            let mut tr = Map::new();
            tr.insert("tableId".into(), json!(table_id));
            tr.insert("name".into(), json!(spec.name));
            tr.insert("fieldCount".into(), json!(fields.len()));
            tr.insert("fields".into(), Value::Array(fields));
            preserve_nav(&mut tr, &table_read);
            preserve_nav(&mut tr, response_object(&create_data));
            let mut s = step_n(
                index + 2,
                "create and verify table",
                "create_table",
                "completed",
                0,
                spec.fields.len(),
            );
            s.insert("result".into(), Value::Object(tr.clone()));
            c.steps.push(Value::Object(s));
            created.push(Value::Object(tr));
            c.result_mut().insert("tables".into(), json!(created));
        }
        c.verification =
            Some(json!({"status": "verified", "baseId": base_id, "tableCount": created.len()}));
        c.next.clear();
        c.success(tool)
    }

    /// 按名称关键词搜索 AI 表格模板（dws `aitable +template-search` / `aitable template search`）。
    ///
    /// 返回 `{count, templates:[{templateId, templateName}]}`。
    pub async fn search_templates(&self, o: AitableTemplateSearchOptions) -> ApiResult {
        let tool = "search_templates";
        let mut p = Map::new();
        if let Some(q) = &o.query {
            p.insert("query".into(), json!(q));
        }
        if let Some(l) = o.limit {
            p.insert("limit".into(), json!(l));
        }
        if let Some(c) = &o.cursor {
            p.insert("cursor".into(), json!(c));
        }
        let data = match rd(self, MAIN, tool, Value::Object(p)).await {
            Ok(d) => d,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let projected = resolve_named_list(
            tool,
            &data,
            &["templates", "result", "data", "list", "items"],
            &["templates", "list", "items", "result", "data"],
        )
        .and_then(|raw| {
            project_list(
                tool,
                raw,
                "templateId",
                &["templateId", "template_id", "id"],
                "templateName",
                &["templateName", "template_name", "name", "title"],
                false,
            )
        });
        match projected {
            Ok(t) => ok_result(MAIN, tool, json!({"count": t.len(), "templates": t})),
            Err(e) => err_with_data(MAIN, tool, &e, data),
        }
    }
}
