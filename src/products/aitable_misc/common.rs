//! `aitable_misc` 子模块共用的私有小工具（移植自 dws `aitabletarget/resolver.go`、
//! `shortcut/aitable/{base_composite,composite_output}.go` 里的通用函数）。

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{DtError, DtResult};

pub(super) type Obj = Map<String, Value>;

/// dws `serverMain`。
pub(super) const MAIN: &str = "aitable";
/// dws `serverHelper`。
pub(super) const HELPER: &str = "aitable-helper";

/// 只读 MCP 调用（不受 dry_run 影响），返回解析后的业务 JSON。
pub(super) async fn call(
    bot: &DingTalkBot,
    product: &str,
    tool: &str,
    args: Value,
) -> DtResult<Value> {
    bot.caller().call(product, tool, args).await
}

/// dws `apperrors.IsMCPToolNotFound` 的近似：按错误码 / 信息判断工具未注册。
pub(super) fn tool_missing(e: &DtError) -> bool {
    let t = format!("{} {}", e.message, e.code.clone().unwrap_or_default()).to_lowercase();
    [
        "tool_not_found",
        "mcp_tool_not_found",
        "tool not found",
        "tool not registered",
        "unknown tool",
        "no such tool",
        "method not found",
        "未找到指定工具",
        "未找到工具",
        "工具不存在",
    ]
    .iter()
    .any(|n| t.contains(n))
}

pub(super) fn ok_at(product: &str, tool: &str, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(data),
        tool: Some(format!("{product}/{tool}")),
        ..Default::default()
    }
}

pub(super) fn fail_at(product: &str, tool: &str, e: &DtError) -> ApiResult {
    ApiResult {
        tool: Some(format!("{product}/{tool}")),
        ..ApiResult::err(e)
    }
}

/// ApiResult → DtResult（失败时还原错误信息与错误码）。
pub(super) fn into_result(r: &ApiResult) -> DtResult<Value> {
    if r.ok {
        Ok(r.data.clone().unwrap_or(Value::Null))
    } else {
        let mut e = DtError::api(r.error.clone().unwrap_or_else(|| "调用失败".into()));
        if let Some(c) = &r.error_code {
            e = e.with_code(c.clone());
        }
        Err(e)
    }
}

/// Go `%T` 的近似（错误信息用）。
pub(super) fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "<nil>",
        Value::Bool(_) => "bool",
        Value::Number(_) => "float64",
        Value::String(_) => "string",
        Value::Array(_) => "[]interface {}",
        Value::Object(_) => "map[string]interface {}",
    }
}

/// dws `stringValue`：第一个是字符串的键（可为空串）。
pub(super) fn string_value(m: &Obj, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| m.get(*k).and_then(Value::as_str))
        .unwrap_or_default()
        .to_string()
}

pub(super) use crate::products::common::first_str as first_string;

/// dws `aitabletarget.findObjectList`：固定的集合 / 信封优先级，不搜索任意对象。
pub(super) fn find_object_list(data: &Obj, keys: &[&str]) -> Result<Option<Vec<Obj>>, String> {
    let mut invalid: Vec<String> = Vec::new();
    for key in keys {
        let Some(value) = data.get(*key) else {
            continue;
        };
        match value {
            Value::Array(list) => {
                let mut out = Vec::with_capacity(list.len());
                for (i, row) in list.iter().enumerate() {
                    match row {
                        Value::Object(o) => out.push(o.clone()),
                        other => {
                            return Err(format!(
                                "候选列表 {key}[{i}] 必须是对象，got {}",
                                type_name(other)
                            ))
                        }
                    }
                }
                return Ok(Some(out));
            }
            Value::Object(o) => {
                if let found @ Some(_) = find_object_list(o, keys)? {
                    return Ok(found);
                }
            }
            other => invalid.push(format!("{key}={}", type_name(other))),
        }
    }
    for env in ["data", "result", "response"] {
        if let Some(Value::Object(o)) = data.get(env) {
            if let found @ Some(_) = find_object_list(o, keys)? {
                return Ok(found);
            }
        }
    }
    if !invalid.is_empty() {
        return Err(format!("候选列表字段类型无效: [{}]", invalid.join(" ")));
    }
    Ok(None)
}

/// dws `aitabletarget.Pagination`：(cursor, hasMore, hasMore 是否明确)。
pub(super) fn pagination(data: &Value) -> (String, bool, bool) {
    let Some(m) = data.as_object() else {
        return (String::new(), false, false);
    };
    let mut cursor = String::new();
    for k in ["nextCursor", "cursor"] {
        if let Some(s) = m.get(k).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                cursor = s.trim().to_string();
                break;
            }
        }
    }
    let (mut more, mut known) = (false, false);
    if let Some(b) = m.get("hasMore").and_then(Value::as_bool) {
        more = b;
        known = true;
    }
    for k in ["data", "result", "page", "pagination", "meta"] {
        if let Some(nested @ Value::Object(_)) = m.get(k) {
            let (c, mo, kn) = pagination(nested);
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

/// dws shortcut `findStringByKeys`：递归找第一个非空字符串值（键名不区分大小写）。
pub(super) fn find_string_by_keys(value: &Value, keys: &[&str]) -> String {
    let set: Vec<String> = keys.iter().map(|k| k.to_lowercase()).collect();
    fn walk(cur: &Value, set: &[String]) -> String {
        match cur {
            Value::Object(m) => {
                for (k, child) in m {
                    if set.contains(&k.to_lowercase()) {
                        if let Some(s) = child.as_str().filter(|s| !s.trim().is_empty()) {
                            return s.trim().to_string();
                        }
                    }
                }
                m.values()
                    .map(|c| walk(c, set))
                    .find(|s| !s.is_empty())
                    .unwrap_or_default()
            }
            Value::Array(a) => a
                .iter()
                .map(|c| walk(c, set))
                .find(|s| !s.is_empty())
                .unwrap_or_default(),
            _ => String::new(),
        }
    }
    walk(value, &set)
}

pub(super) use crate::products::common::json_eq;

/// Go `json.Marshal(map[string]any)`：对象键按字典序排列，并转义 `<` `>` `&` 与 U+2028/U+2029。
pub(super) fn go_marshal(v: &Value) -> String {
    fn sorted(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                let mut out = Map::new();
                for k in keys {
                    out.insert(k.clone(), sorted(&m[k]));
                }
                Value::Object(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(v)
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// dws `compositeResult`（`aitable.composite.v1`）；零值字段与 Go `omitempty` 一样省略。
#[derive(Debug, Clone)]
pub(super) struct Composite {
    pub operation: String,
    pub status: String,
    pub executed: bool,
    pub retryable: bool,
    pub completed_count: usize,
    pub resolved: Obj,
    pub plan: Vec<Value>,
    pub verification: Obj,
    pub known_effects: Vec<Value>,
    pub result: Obj,
}

impl Composite {
    /// dws `newCompositeResult`。
    pub fn new(operation: &str) -> Self {
        Composite {
            operation: operation.into(),
            status: "success".into(),
            executed: true,
            retryable: false,
            completed_count: 0,
            resolved: Obj::new(),
            plan: Vec::new(),
            verification: Obj::new(),
            known_effects: Vec::new(),
            result: Obj::new(),
        }
    }

    pub fn to_value(&self) -> Value {
        let mut m = Obj::new();
        m.insert("contractVersion".into(), json!("aitable.composite.v1"));
        m.insert("operation".into(), json!(self.operation));
        m.insert("status".into(), json!(self.status));
        m.insert("executed".into(), json!(self.executed));
        m.insert("retryable".into(), json!(self.retryable));
        if self.completed_count > 0 {
            m.insert("completedCount".into(), json!(self.completed_count));
        }
        if !self.resolved.is_empty() {
            m.insert("resolved".into(), Value::Object(self.resolved.clone()));
        }
        if !self.plan.is_empty() {
            m.insert("plan".into(), Value::Array(self.plan.clone()));
        }
        if !self.verification.is_empty() {
            m.insert(
                "verification".into(),
                Value::Object(self.verification.clone()),
            );
        }
        if !self.known_effects.is_empty() {
            m.insert(
                "knownSideEffects".into(),
                Value::Array(self.known_effects.clone()),
            );
        }
        if !self.result.is_empty() {
            m.insert("result".into(), Value::Object(self.result.clone()));
        }
        Value::Object(m)
    }

    /// dws `compositeError`：`ok=false`，`data` 保留回执（status 由 success 变为 unknown）。
    pub fn fail(
        mut self,
        product: &str,
        tool: &str,
        cause: &DtError,
        retryable: bool,
    ) -> ApiResult {
        self.retryable = retryable;
        if self.status == "success" {
            self.status = "unknown".into();
        }
        let mut data = self.to_value();
        data["error"] = json!(cause.message);
        ApiResult {
            ok: false,
            data: Some(data),
            error: Some(format!(
                "AI Table composite {} ended with status {}: {}",
                self.operation, self.status, cause.message
            )),
            error_code: Some(format!("aitable_composite_{}", self.status)),
            tool: Some(format!("{product}/{tool}")),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marshal_like_go() {
        assert_eq!(
            go_marshal(&json!({"b":1,"a":{"d":"<x>","c":"&"}})),
            r#"{"a":{"c":"\u0026","d":"\u003cx\u003e"},"b":1}"#
        );
    }

    #[test]
    fn lists_and_paging() {
        let d = json!({"data":{"candidates":[{"name":"a"}],"hasMore":false}});
        let found = find_object_list(d.as_object().unwrap(), &["candidates"]).unwrap();
        assert_eq!(found.unwrap().len(), 1);
        assert!(find_object_list(
            json!({"candidates":[1]}).as_object().unwrap(),
            &["candidates"]
        )
        .is_err());
        assert_eq!(pagination(&d), (String::new(), false, true));
        assert!(json_eq(&json!(5), &json!(5.0)));
    }
}
