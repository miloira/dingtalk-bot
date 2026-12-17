//! aitable 表单字段：必填、描述与条件显隐更新。
//!
//! 移植自 dws `internal/shortcut/aitable/aitable.go` 的 `+form-field-update`、
//! `internal/helpers/aitable.go` 的 `aitable form field update`，以及
//! `internal/helpers/aitable_form_field_condition.go`（`AitableFormFieldUpdateParams`、
//! `validateFormDisplayCondition`、`RunAitableFormFieldUpdate`、`aitableFormFieldUpdateError`、
//! `AitableFormFieldUpdateResult`）。
//!
//! 服务：`aitable-helper/update_form_field`。多项更新在服务端非原子执行并独立读回，
//! 本地只核对 `verificationStatus` 与 `actual`，未核验时返回 partial_failure，不自动重放。
use serde_json::{json, Map, Value};

use super::common::{self, fail_at, need, parse_object_flag, HELPER};
use crate::bot::ApiResult;
use crate::dingtalk::DtResult;
use crate::products::oa::common::verr;

const TOOL: &str = "update_form_field";

/// `update_form_field` 选项（`aitable +form-field-update` / `aitable form field update`）。
///
/// 至少一项有效更新；设置与清除条件互斥；`clear_display_condition=Some(false)` 不算更新。
#[derive(Debug, Clone, Default)]
pub struct AitableFormFieldUpdateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 表单视图 ID（必填）
    pub view_id: String,
    /// 字段 ID（必填）
    pub field_id: String,
    /// 字段在表单中是否必填
    pub required: Option<bool>,
    /// 字段在表单中的描述；`Some("")` 视为省略（不清除），纯空白报错
    pub field_description: Option<String>,
    /// 整体替换显示条件 JSON：单层 and/or 根、1 至 20 个 `{"operator":"eq","operands":[字段ID,选项ID]}`
    pub display_condition: Option<String>,
    /// 仅 `Some(true)` 清除条件（保留必填与固定隐藏）
    pub clear_display_condition: Option<bool>,
}

/// dws `validateFormDisplayCondition`。
fn validate_form_display_condition(c: &Map<String, Value>) -> DtResult<()> {
    let invalid = || {
        verr("显示条件须为单层 and/or 根，包含 1 至 20 个 eq [字段ID,选项ID]；清除请用 --clear-display-condition")
    };
    let op = c.get("operator").and_then(Value::as_str);
    if c.len() != 2 || !matches!(op, Some("and" | "or")) {
        return Err(invalid());
    }
    let Some(operands) = c.get("operands").and_then(Value::as_array) else {
        return Err(invalid());
    };
    if operands.is_empty() || operands.len() > 20 {
        return Err(invalid());
    }
    for item in operands {
        let Some(leaf) = item.as_object() else {
            return Err(invalid());
        };
        if leaf.len() != 2 || leaf.get("operator").and_then(Value::as_str) != Some("eq") {
            return Err(invalid());
        }
        let Some(values) = leaf.get("operands").and_then(Value::as_array) else {
            return Err(invalid());
        };
        if values.len() != 2 {
            return Err(invalid());
        }
        for v in values {
            if !v.as_str().is_some_and(|s| !s.trim().is_empty()) {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

/// dws `AitableFormFieldUpdateParams` + 四个 ID。
fn form_field_params(o: &AitableFormFieldUpdateOptions) -> DtResult<Map<String, Value>> {
    let mut p = Map::new();
    p.insert("baseId".into(), json!(need(&o.base_id, "base-id")?));
    p.insert("tableId".into(), json!(need(&o.table_id, "table-id")?));
    p.insert("viewId".into(), json!(need(&o.view_id, "view-id")?));
    p.insert("fieldId".into(), json!(need(&o.field_id, "field-id")?));
    if let Some(b) = o.required {
        p.insert("required".into(), json!(b));
    }
    if let Some(b) = o.clear_display_condition {
        p.insert("clearDisplayCondition".into(), json!(b));
    }
    if let Some(d) = &o.field_description {
        // 空字符串视为省略，不清除描述。
        if !d.is_empty() {
            if d.trim().is_empty() {
                return Err(verr("--field-description 不能为空"));
            }
            p.insert("fieldDescription".into(), json!(d));
        }
    }
    if let Some(raw) = &o.display_condition {
        if o.clear_display_condition == Some(true) {
            return Err(verr("设置与清除显示条件不能同时使用"));
        }
        let cond = parse_object_flag("display-condition", raw, true)?;
        validate_form_display_condition(&cond)?;
        p.insert("displayCondition".into(), Value::Object(cond));
    }
    if o.required.is_none()
        && !p.contains_key("fieldDescription")
        && !p.contains_key("displayCondition")
        && o.clear_display_condition != Some(true)
    {
        return Err(verr(
            "至少传入 required、field-description、display-condition 或 clear-display-condition=true",
        ));
    }
    Ok(p)
}

/// dws `AitableFormFieldUpdateResult`：Ok(data) 或 Err(partial_failure 数据)。
fn form_field_projection(envelope: &Value, request: &Map<String, Value>) -> Result<Value, Value> {
    let data = envelope.get("data").and_then(Value::as_object);
    let acknowledged = match envelope.get("status") {
        Some(s) => s == "success",
        None => envelope.get("success") == Some(&Value::Bool(true)),
    };
    let mut verified = data.is_some()
        && acknowledged
        && data.and_then(|d| d.get("verificationStatus")) == Some(&json!("verified"))
        && envelope.get("success") != Some(&Value::Bool(false));
    let d = data.cloned().unwrap_or_default();
    for key in ["baseId", "tableId", "viewId", "fieldId"] {
        verified = verified
            && request.get(key).is_some_and(|r| !r.is_null())
            && d.get(key) == request.get(key);
    }
    let actual = d.get("actual").and_then(Value::as_object);
    let a = actual.cloned().unwrap_or_default();
    let get = |k: &str| a.get(k).filter(|v| !v.is_null());
    verified = verified
        && actual.is_some()
        && a.get("required").is_some_and(Value::is_boolean)
        && a.get("hidden").is_some_and(Value::is_boolean)
        && get("fieldId") == request.get("fieldId").filter(|v| !v.is_null());
    if let Some(v) = request.get("required") {
        verified = verified && get("required") == Some(v);
    }
    if let Some(v) = request.get("fieldDescription") {
        verified = verified && get("description") == Some(v);
    }
    let available = a.get("displayConditionStatus") == Some(&json!("available"));
    if let Some(c) = request.get("displayCondition") {
        verified = verified && available && get("displayCondition") == Some(c);
    }
    if request.get("clearDisplayCondition") == Some(&Value::Bool(true)) {
        // 网关可能省略 null：缺失本身不是证明，必须同时 available。
        verified = verified && get("displayCondition").is_none() && available;
    }
    if verified {
        return Ok(Value::Object(d));
    }
    Err(json!({
        "total": 2,
        "succeeded": [{ "id": "remote_response", "response": envelope }],
        "failed": [{
            "id": "verification",
            "error": {
                "type": "api",
                "subtype": "form_field_update_unverified",
                "message": "字段更新尚未独立核验完成",
                "operation": "aitable-helper/update_form_field",
                "origin": "mcp",
                "stage": "response_validation",
                "execution_started": true,
                "hint": "保留已完成子操作，按原目标只读核对；不自动重放，不取消必填或永久隐藏作为替代。",
            }
        }],
        "unknown": [],
    }))
}

/// dws `aitableFormFieldUpdateError`：组织不匹配（601 / ORG_NOT_MATCH / ORG_DOC_TOKEN_MISMATCH）转成认证类错误。
fn form_field_error(mut r: ApiResult) -> ApiResult {
    let code = r.error_code.clone().unwrap_or_default();
    if matches!(
        code.as_str(),
        "601" | "ORG_NOT_MATCH" | "ORG_DOC_TOKEN_MISMATCH"
    ) {
        r.error = Some("请求组织与文档所属组织不匹配".into());
        r.error_code = Some("organization_mismatch".into());
        r.data = Some(json!({
            "serverErrorCode": code,
            "hint": "先核对当前 profile 与文档所属组织，使用已有授权且组织匹配的 profile；不自动切换账号、刷新凭据、申请权限或重放写入。",
        }));
    }
    r
}

impl crate::products::AitableApi<'_> {
    /// 更新表单字段必填、描述或条件显隐（dws `aitable +form-field-update` / `aitable form field update`）。
    ///
    /// 调 `aitable-helper/update_form_field` 一次（不重试）。独立读回核验通过时 `data` 为服务端 data
    /// （含 `verificationStatus` / `completedOperations` / `actual`）；未核验时 ok=false、
    /// `error_code=form_field_update_unverified`，`data` 为 `{total, succeeded, failed, unknown}`。
    pub async fn update_form_field(&self, o: AitableFormFieldUpdateOptions) -> ApiResult {
        let params = match form_field_params(&o) {
            Ok(p) => p,
            Err(e) => return fail_at(HELPER, TOOL, &e),
        };
        let mut r = common::write(
            self,
            "aitable 表单字段更新",
            HELPER,
            TOOL,
            Ok(Value::Object(params.clone())),
        )
        .await;
        if r.dry_run || r.already_sent {
            return r;
        }
        if !r.ok {
            return form_field_error(r);
        }
        let env = r.data.clone().unwrap_or(Value::Null);
        match form_field_projection(&env, &params) {
            Ok(d) => r.data = Some(d),
            Err(partial) => {
                r.ok = false;
                r.error = Some("字段更新尚未独立核验完成".into());
                r.error_code = Some("form_field_update_unverified".into());
                r.data = Some(partial);
            }
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> AitableFormFieldUpdateOptions {
        AitableFormFieldUpdateOptions {
            base_id: "b".into(),
            table_id: "t".into(),
            view_id: "v".into(),
            field_id: "f".into(),
            ..Default::default()
        }
    }

    #[test]
    fn params_rules() {
        let e = form_field_params(&opts()).unwrap_err();
        assert!(e.message.starts_with("至少传入"));
        let mut o = opts();
        o.clear_display_condition = Some(false);
        assert!(form_field_params(&o).is_err());
        o.field_description = Some(String::new());
        assert!(form_field_params(&o).is_err());
        o.field_description = Some("  ".into());
        assert_eq!(
            form_field_params(&o).unwrap_err().message,
            "--field-description 不能为空"
        );
        let mut o = opts();
        o.required = Some(false);
        assert_eq!(form_field_params(&o).unwrap()["required"], false);
        let mut o = opts();
        o.clear_display_condition = Some(true);
        o.display_condition = Some("{}".into());
        assert_eq!(
            form_field_params(&o).unwrap_err().message,
            "设置与清除显示条件不能同时使用"
        );
    }

    #[test]
    fn condition_rules() {
        let ok: Map<String, Value> = serde_json::from_value(
            json!({"operator":"or","operands":[{"operator":"eq","operands":["F1","O1"]}]}),
        )
        .unwrap();
        assert!(validate_form_display_condition(&ok).is_ok());
        for bad in [
            json!({"operator":"not","operands":[{"operator":"eq","operands":["F","O"]}]}),
            json!({"operator":"and","operands":[]}),
            json!({"operator":"and","operands":[{"operator":"ne","operands":["F","O"]}]}),
            json!({"operator":"and","operands":[{"operator":"eq","operands":["F"," "]}]}),
            json!({"operator":"and","operands":[{"operator":"eq","operands":["F","O"]}],"x":1}),
        ] {
            let m: Map<String, Value> = serde_json::from_value(bad).unwrap();
            assert!(validate_form_display_condition(&m).is_err());
        }
        let many: Vec<Value> = (0..21)
            .map(|i| json!({"operator":"eq","operands":[format!("F{i}"),"O"]}))
            .collect();
        let m: Map<String, Value> =
            serde_json::from_value(json!({"operator":"and","operands":many})).unwrap();
        assert!(validate_form_display_condition(&m).is_err());
    }

    #[test]
    fn projection() {
        let req: Map<String, Value> = serde_json::from_value(
            json!({"baseId":"b","tableId":"t","viewId":"v","fieldId":"f","clearDisplayCondition":true}),
        )
        .unwrap();
        let env = |status: &str| {
            json!({"success":true,"data":{"baseId":"b","tableId":"t","viewId":"v","fieldId":"f",
                "verificationStatus":"verified",
                "actual":{"fieldId":"f","required":true,"hidden":false,"displayConditionStatus":status}}})
        };
        assert!(form_field_projection(&env("available"), &req).is_ok());
        assert!(form_field_projection(&env("unknown"), &req).is_err());
    }
}
