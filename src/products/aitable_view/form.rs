//! 表单：列表 / 创建 / 详情 / 删除 / 更新标题描述 / 表单字段列表与隐藏 / 提交；
//! 以及 `+form-create` / `+form-get` / `+form-questions-remove` 读回核对型复合命令。
//!
//! 移植自 dws `internal/shortcut/aitable/aitable.go`（`+form-list` 等）、
//! `internal/shortcut/aitable/parity_form.go`，以及 `internal/helpers/aitable.go` 的 `aitable form ...` 原子命令。
use serde_json::{json, Map, Value};

use super::common::*;
use super::view_preset::{
    preserve_navigation, read_obj, response_object, step, write_strict, Comp,
};
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{post_write, rerr, verr};

/// `create_form` 选项（`aitable form create`）。
#[derive(Debug, Clone, Default)]
pub struct AitableFormCreateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 表单名称（必填）
    pub name: String,
    /// 表单描述（可选，空白不发送）
    pub description: Option<String>,
    /// 是否允许重复提交（可选）
    pub allow_many_times: Option<bool>,
    /// 提交成功提示（可选，空白不发送）
    pub submit_message: Option<String>,
}

/// `update_form` 选项（`+form-update` / `aitable form update`）。
#[derive(Debug, Clone, Default)]
pub struct AitableFormUpdateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 表单 View ID（必填）
    pub view_id: String,
    /// 表单标题（与 `name` 等价，同时传入时以 title 优先）
    pub title: Option<String>,
    /// 表单标题别名（dws `--name`）
    pub name: Option<String>,
    /// 表单描述
    pub description: Option<String>,
}

/// dws `formListProject`：投影为 `{viewId, viewName, viewType}`。
fn form_list_project(data: &Value) -> DtResult<Vec<Value>> {
    let raw = form_list_resolve(data)?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        let Value::Object(m) = item else {
            return Err(rerr(
                "malformed_response",
                format!(
                    "list_form_views response item {i} must be an object, got {}",
                    type_name(item)
                ),
            ));
        };
        let mut row = Map::new();
        for (key, aliases) in [
            ("viewId", &["viewId", "view_id", "id"][..]),
            ("viewName", &["viewName", "view_name", "name", "title"][..]),
            ("viewType", &["viewType", "view_type", "type"][..]),
        ] {
            if let Some(v) = first_present(m, aliases) {
                row.insert(key.into(), v.clone());
            }
        }
        if !row.contains_key("viewId") {
            return Err(rerr(
                "malformed_response",
                format!("list_form_views response item {i} is missing viewId"),
            ));
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// dws `formListResolveList`。
fn form_list_resolve(data: &Value) -> DtResult<Vec<Value>> {
    resolve_named_list(
        "list_form_views",
        data,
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
    )
}

/// dws `findFormViewByID`：递归找 viewId 匹配的表单对象。
fn find_form_by_id(node: &Value, view_id: &str) -> Option<Value> {
    match node {
        Value::Object(m) => {
            if m.get("viewId").and_then(Value::as_str) == Some(view_id) {
                return Some(node.clone());
            }
            m.values().find_map(|v| find_form_by_id(v, view_id))
        }
        Value::Array(a) => a.iter().find_map(|v| find_form_by_id(v, view_id)),
        _ => None,
    }
}

fn table_args(base_id: &str, table_id: &str) -> DtResult<Value> {
    Ok(json!({ "baseId": need(base_id, "base-id")?, "tableId": need(table_id, "table-id")? }))
}

fn form_args(base_id: &str, table_id: &str, view_id: &str) -> DtResult<Value> {
    let mut a = table_args(base_id, table_id)?;
    a["viewId"] = json!(need(view_id, "view-id")?);
    Ok(a)
}

/// dws `exactForm`：list_form_views 目录里必须有唯一身份，且包含目标 viewId。
async fn exact_form(bot: &DingTalkBot, args: &Value, id: &str) -> DtResult<Map<String, Value>> {
    let raw = read_obj(
        bot,
        HELPER,
        "list_form_views",
        json!({ "baseId": args["baseId"], "tableId": args["tableId"] }),
    )
    .await?;
    let list = form_list_resolve(&raw)?;
    let mut selected = None;
    let mut seen: Vec<String> = Vec::new();
    for v in &list {
        let m = v.as_object();
        let key = m
            .map(|m| string_value(m, &["viewId", "view_id", "id"]))
            .unwrap_or_default();
        if m.is_none() || key.is_empty() || seen.contains(&key) {
            return Err(DtError::api("form directory lacks unique identities"));
        }
        seen.push(key.clone());
        if key == id {
            selected = m.cloned();
        }
    }
    selected.ok_or_else(|| DtError::api("requested form viewId is absent from its table"))
}

/// dws `verifyFormFieldExists`：表字段目录里该 fieldId 必须恰好一个。
async fn verify_form_field_exists(bot: &DingTalkBot, args: &Value) -> DtResult<()> {
    let raw = read_obj(
        bot,
        MAIN,
        "get_fields",
        json!({ "baseId": args["baseId"], "tableId": args["tableId"] }),
    )
    .await?;
    let list = find_named_object_list(&raw, &["fields"])
        .ok_or_else(|| DtError::api("field directory missing"))?;
    let want = args["fieldId"].as_str().unwrap_or_default();
    let n = list
        .iter()
        .filter(|f| string_value(f, &["fieldId"]) == want)
        .count();
    if n != 1 {
        return Err(DtError::api(
            "question's table field is absent or ambiguous",
        ));
    }
    Ok(())
}

impl crate::products::AitableApi<'_> {
    /// 列出数据表下的表单视图（dws `aitable +form-list`）：返回 `{count, forms:[{viewId, viewName, viewType}]}`。
    pub async fn list_forms(&self, base_id: &str, table_id: &str) -> ApiResult {
        let args = match table_args(base_id, table_id) {
            Ok(a) => a,
            Err(e) => return fail_at(HELPER, "list_form_views", &e),
        };
        let r = self.read(HELPER, "list_form_views", args).await;
        post_write(r, |raw| {
            let forms = form_list_project(raw)?;
            Ok(json!({ "count": forms.len(), "forms": forms }))
        })
    }

    /// 列出表单视图原始响应（dws `aitable form list`）：含 title、createdAt、shareFormUuid、shareFormUrl 等。
    pub async fn list_forms_raw(&self, base_id: &str, table_id: &str) -> ApiResult {
        match table_args(base_id, table_id) {
            Ok(a) => self.read(HELPER, "list_form_views", a).await,
            Err(e) => fail_at(HELPER, "list_form_views", &e),
        }
    }

    /// 创建表单视图（dws `aitable form create`）：表单专用接口 create_form_view。
    pub async fn create_form(&self, o: AitableFormCreateOptions) -> ApiResult {
        let args = (|| {
            let mut a = table_args(&o.base_id, &o.table_id)?;
            a["name"] = json!(need(&o.name, "name")?);
            if let Some(d) = o.description.as_deref().filter(|s| !s.trim().is_empty()) {
                a["description"] = json!(d);
            }
            if let Some(b) = o.allow_many_times {
                a["allowManyTimes"] = json!(b);
            }
            if let Some(m) = o.submit_message.as_deref().filter(|s| !s.trim().is_empty()) {
                a["submitMessage"] = json!(m);
            }
            Ok(a)
        })();
        write(self, "创建表单", MAIN, "create_form_view", args).await
    }

    /// 获取单个表单视图（dws `aitable form get`）：拉 list_form_views 后按 viewId 精确筛出单条，data 即该表单对象。
    pub async fn get_form(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        let (args, id) = match form_args(base_id, table_id, view_id) {
            Ok(a) => {
                let id = a["viewId"].as_str().unwrap_or_default().to_string();
                (
                    json!({ "baseId": a["baseId"], "tableId": a["tableId"] }),
                    id,
                )
            }
            Err(e) => return fail_at(HELPER, "list_form_views", &e),
        };
        let r = self.read(HELPER, "list_form_views", args).await;
        post_write(r, |raw| {
            find_form_by_id(raw, &id).ok_or_else(|| {
                rerr(
                    "form_not_found",
                    format!(
                        "form view {id} not found in table（用 aitable().list_forms 查看可用 viewId 列表）"
                    ),
                )
            })
        })
    }

    /// 删除表单视图（dws `aitable +form-delete` / `aitable form delete`，不可逆）。
    pub async fn delete_form(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        let args = form_args(base_id, table_id, view_id);
        write(self, "删除表单", HELPER, "delete_form_view", args).await
    }

    /// 更新表单标题 / 描述（dws `aitable +form-update` / `aitable form update`）。
    ///
    /// title 与 name 等价（title 优先），title 与 description 至少一项非空。
    pub async fn update_form(&self, o: AitableFormUpdateOptions) -> ApiResult {
        let args = (|| {
            let mut a = form_args(&o.base_id, &o.table_id, &o.view_id)?;
            let title = [&o.title, &o.name]
                .into_iter()
                .find_map(|v| v.as_deref().filter(|s| !s.is_empty()))
                .unwrap_or_default();
            let desc = o.description.as_deref().unwrap_or_default();
            if title.is_empty() && desc.is_empty() {
                return Err(verr(
                    "--title (or --name) and --description must specify at least one",
                ));
            }
            if !title.is_empty() {
                a["title"] = json!(title);
            }
            if !desc.is_empty() {
                a["description"] = json!(desc);
            }
            Ok(a)
        })();
        write(self, "更新表单", HELPER, "update_form_info", args).await
    }

    /// 列出表单当前可见字段及配置（dws `aitable +form-field-list` / `aitable form field list`）。
    ///
    /// hidden=true 的字段不会出现；displayConditionStatus=available 时条件 null/缺失表示无条件。
    pub async fn list_form_fields(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        match form_args(base_id, table_id, view_id) {
            Ok(a) => self.read(HELPER, "list_form_fields", a).await,
            Err(e) => fail_at(HELPER, "list_form_fields", &e),
        }
    }

    /// 切换表单字段隐藏 / 显示（dws `aitable +form-field-hide` / `aitable form field hide`）。
    pub async fn hide_form_field(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        field_id: &str,
        hidden: bool,
    ) -> ApiResult {
        let args = form_args(base_id, table_id, view_id).and_then(|mut a| {
            a["fieldId"] = json!(need(field_id, "field-id")?);
            a["hidden"] = json!(hidden);
            Ok(a)
        });
        let label = if hidden {
            "隐藏表单字段"
        } else {
            "显示表单字段"
        };
        write(self, label, HELPER, "update_form_field_hidden", args).await
    }

    /// 向已分享表单提交一条记录（dws `aitable form submit`）。
    ///
    /// `value` 是以 fieldId 为键的非空 JSON 对象字符串（原样作为字符串发送）。
    pub async fn submit_form(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        value: &str,
    ) -> ApiResult {
        let args = (|| {
            let v = need(value, "value")?;
            parse_object_flag("value", &v, true)?;
            let mut a = form_args(base_id, table_id, view_id)?;
            a["value"] = json!(v);
            Ok(a)
        })();
        write(self, "提交表单", MAIN, "submit_form", args).await
    }

    /* ---------------- 读回核对型复合命令（parity_form.go） ---------------- */

    /// 创建表单并按新 viewId 核对名称（dws `aitable +form-create`）。
    ///
    /// 结果为 `aitable.composite.v1`：`result.form`、`result.visibleFields`，并保留回执里的 url/links。
    pub async fn create_form_verified(
        &self,
        base_id: &str,
        table_id: &str,
        name: &str,
    ) -> ApiResult {
        self.aitable_parity_form("create", base_id, table_id, "", name, "")
            .await
    }

    /// 按准确 viewId 获取表单及可见题目（dws `aitable +form-get`）。
    pub async fn get_form_verified(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_parity_form("get", base_id, table_id, view_id, "", "")
            .await
    }

    /// 只从表单隐藏题目并核对表字段仍存在、题目已不可见（dws `aitable +form-questions-remove`，不删除整列）。
    pub async fn remove_form_questions(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        field_id: &str,
    ) -> ApiResult {
        self.aitable_parity_form("questions-remove", base_id, table_id, view_id, "", field_id)
            .await
    }

    /// dws `executeParityForm`（create / get / questions-remove）。
    async fn aitable_parity_form(
        &self,
        op: &str,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        name: &str,
        field_id: &str,
    ) -> ApiResult {
        let tool = match op {
            "create" => "create_form_view",
            "get" => "list_form_views",
            _ => "update_form_field_hidden",
        };
        let server = match op {
            "questions-remove" => HELPER,
            "get" => HELPER,
            _ => MAIN,
        };
        let pre = (|| {
            let mut a = Map::new();
            a.insert("baseId".into(), json!(need(base_id, "base-id")?));
            a.insert("tableId".into(), json!(need(table_id, "table-id")?));
            if op == "create" {
                a.insert("name".into(), json!(need(name, "name")?));
            } else {
                a.insert("viewId".into(), json!(need(view_id, "view-id")?));
            }
            if op == "questions-remove" {
                a.insert("fieldId".into(), json!(need(field_id, "field-id")?));
                a.insert("hidden".into(), json!(true));
            }
            Ok::<_, DtError>(a)
        })();
        let mut args = match pre {
            Ok(a) => a,
            Err(e) => return fail_at(server, tool, &e),
        };
        let mut id = args
            .get("viewId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut res = Comp::new(&format!("form_{op}"));
        res.resolved.insert("baseId".into(), args["baseId"].clone());
        res.resolved
            .insert("tableId".into(), args["tableId"].clone());
        if !id.is_empty() {
            res.resolved.insert("viewId".into(), json!(id));
        }
        res.plan = vec![step(1, op, tool, "planned", Some(&args), None)];
        if self.options().dry_run && op != "get" {
            res.status = "planned".into();
            res.executed = false;
            return dry_preview(
                server,
                tool,
                Value::Object(args),
                Value::Object(res.to_map()),
            );
        }
        let args_v = Value::Object(args.clone());
        if op != "create" {
            if let Err(e) = exact_form(self, &args_v, &id).await {
                return fail_at(HELPER, "list_form_views", &e);
            }
        }
        if op == "questions-remove" {
            if let Err(e) = verify_form_field_exists(self, &args_v).await {
                return fail_at(MAIN, "get_fields", &e);
            }
        }
        let mut navigation = Map::new();
        if op != "get" {
            let label = if op == "create" {
                "创建表单"
            } else {
                "隐藏表单题目"
            };
            let written = write_strict(self, label, server, tool, args_v.clone()).await;
            if let Ok(raw) = &written {
                navigation = response_object(raw);
                let new_id = find_string_by_keys(raw, &["viewId"]);
                if !new_id.is_empty() {
                    res.resolved.insert("viewId".into(), json!(new_id));
                    res.known_effects = vec![json!({ "viewId": new_id, "tool": tool })];
                    if op == "create" {
                        id = new_id;
                        args.insert("viewId".into(), json!(id));
                    }
                } else if op == "create" {
                    return res.fail(
                        server,
                        tool,
                        &DtError::api("create_form_view lacks viewId"),
                        false,
                    );
                }
            }
            if let Err(e) = written {
                return res.fail(server, tool, &e, false);
            }
        }
        let args_v = Value::Object(args.clone());
        let form = match exact_form(self, &args_v, &id).await {
            Ok(f) => f,
            Err(e) => return res.fail(HELPER, "list_form_views", &e, false),
        };
        if op == "create" && string_value(&form, &["name", "viewName", "title"]) != name.trim() {
            return res.fail(
                HELPER,
                "list_form_views",
                &DtError::api("created form name mismatch"),
                false,
            );
        }
        let fields = match read_obj(
            self,
            HELPER,
            "list_form_fields",
            json!({ "baseId": args["baseId"], "tableId": args["tableId"], "viewId": id }),
        )
        .await
        {
            Ok(f) => f,
            Err(e) => return res.fail(HELPER, "list_form_fields", &e, false),
        };
        let Some(list) = find_named_object_list(&fields, &["fields", "items"]) else {
            return res.fail(
                HELPER,
                "list_form_fields",
                &DtError::api("form visible-field list missing"),
                false,
            );
        };
        if op == "questions-remove" {
            for f in &list {
                let fid = string_value(f, &["fieldId"]);
                if fid.is_empty() {
                    return res.fail(
                        HELPER,
                        "list_form_fields",
                        &DtError::api("visible field lacks ID"),
                        false,
                    );
                }
                if fid == field_id.trim() {
                    return res.fail(
                        HELPER,
                        "list_form_fields",
                        &DtError::api("question remains visible"),
                        false,
                    );
                }
            }
            if let Err(e) = verify_form_field_exists(self, &args_v).await {
                return res.fail(MAIN, "get_fields", &e, false);
            }
        }
        res.result.insert("form".into(), Value::Object(form));
        res.result.insert("visibleFields".into(), fields);
        preserve_navigation(&mut res.result, &navigation);
        res.verification.insert("status".into(), json!("verified"));
        res.completed_count = 1;
        ok_at(server, tool, Value::Object(res.to_map()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_and_find() {
        let d = json!({"data":{"formViews":[{"id":"v1","title":"T"}]}});
        let f = form_list_project(&d).unwrap();
        assert_eq!(f[0], json!({"viewId":"v1","viewName":"T"}));
        assert!(form_list_project(&json!({"forms":[{"viewName":"orphan"}]})).is_err());
        let raw = json!({"data":{"list":[{"viewId":"a"},{"viewId":"b","name":"B"}]}});
        assert_eq!(find_form_by_id(&raw, "b").unwrap()["name"], "B");
        assert!(find_form_by_id(&raw, "c").is_none());
    }
}
