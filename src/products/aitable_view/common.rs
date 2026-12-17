//! aitable 视图 / 表单 / 自动化共用的私有工具（只给 `aitable_view` 子模块用）。
//!
//! 移植自 dws `internal/shortcut/aitable/{aitable,base_composite,composite_output}.go`、
//! `internal/shortcut/aitabletarget/resolver.go` 与 `internal/helpers/aitable.go` 里的通用小函数。

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, Client, WriteMeta};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{rerr, verr};

/// dws `serverMain`。
pub(crate) const MAIN: &str = "aitable";
/// dws `serverHelper`。
pub(crate) const HELPER: &str = "aitable-helper";

/// 直接调用 MCP 工具（只读，不受 dry_run 影响），返回原始响应（含 `success/data` 信封）。
pub(crate) async fn call(
    bot: &Client,
    product: &str,
    tool: &str,
    args: Value,
) -> DtResult<Value> {
    bot.caller().call(product, tool, args).await
}

/// 写操作：受 dry_run 控制、写日志。`to` 记录目标（baseId / tableId / viewId 等）。
pub(crate) async fn write(
    bot: &Client,
    label: &str,
    product: &str,
    tool: &str,
    args: DtResult<Value>,
) -> ApiResult {
    let to = args
        .as_ref()
        .ok()
        .map(|a| {
            let mut m = Map::new();
            for k in ["baseId", "tableId", "viewId", "workflowId", "fieldId"] {
                if let Some(v) = a.get(k) {
                    m.insert(k.into(), v.clone());
                }
            }
            Value::Object(m)
        })
        .unwrap_or(Value::Null);
    bot.write(WriteMeta::new(label).to(to), product, tool, args)
        .await
}

/// ApiResult → DtResult（失败时还原错误信息与错误码）。
pub(crate) fn into_result(r: &ApiResult) -> DtResult<Value> {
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

/// 失败结果（带工具名）。
pub(crate) fn fail_at(product: &str, tool: &str, e: &DtError) -> ApiResult {
    ApiResult {
        tool: Some(format!("{product}/{tool}")),
        ..ApiResult::err(e)
    }
}

/// 成功结果（带工具名）。
pub(crate) fn ok_at(product: &str, tool: &str, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(data),
        tool: Some(format!("{product}/{tool}")),
        ..Default::default()
    }
}

/// 未执行的 dry-run 预览（复合命令在真正写之前直接返回）。
pub(crate) fn dry_preview(product: &str, tool: &str, args: Value, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        dry_run: true,
        data: Some(data),
        tool: Some(format!("{product}/{tool}")),
        arguments: Some(args),
        ..Default::default()
    }
}

/// 必填字符串：去空白后非空。dws 的 Required flag + `rt.Str`。
pub(crate) fn need(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(verr(format!("缺少必填参数 --{flag}")))
    } else {
        Ok(t.to_string())
    }
}

/// 可选字符串：去空白后非空才算传入。
pub(crate) fn opt_str(v: &Option<String>) -> Option<String> {
    v.as_ref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// dws `parseCSVValues`：逗号分隔、去空白、去空项。
pub(crate) fn csv(v: &str) -> Vec<String> {
    v.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 字符串列表：每项再按逗号拆开（兼容 `["a,b","c"]`），去空白、去空项。
pub(crate) fn flat_list(v: &[String]) -> Vec<String> {
    v.iter().flat_map(|s| csv(s)).collect()
}

/// dws shortcut `parseJSONAny`。
pub(crate) fn parse_json_any(flag: &str, s: &str) -> DtResult<Value> {
    serde_json::from_str::<Value>(s).map_err(|e| verr(format!("--{flag} JSON 解析失败: {e}")))
}

/// dws shortcut `parseJSONObject`。
pub(crate) fn parse_json_object(flag: &str, s: &str) -> DtResult<Map<String, Value>> {
    match parse_json_any(flag, s)? {
        Value::Object(m) => Ok(m),
        other => Err(verr(format!(
            "--{flag} 必须是 JSON 对象，got {}",
            type_name(&other)
        ))),
    }
}

/// dws helpers `parseAitableJSONObjectFlag`。
pub(crate) fn parse_object_flag(
    name: &str,
    raw: &str,
    require_non_empty: bool,
) -> DtResult<Map<String, Value>> {
    match serde_json::from_str::<Value>(raw) {
        Err(e) => Err(verr(format!("--{name} must be a valid JSON object: {e}"))),
        Ok(Value::Null) => Err(verr(format!("--{name} must be a JSON object, got null"))),
        Ok(Value::Object(m)) => {
            if require_non_empty && m.is_empty() {
                Err(verr(format!("--{name} must be a non-empty JSON object")))
            } else {
                Ok(m)
            }
        }
        Ok(other) => Err(verr(format!(
            "--{name} must be a valid JSON object: got {}",
            type_name(&other)
        ))),
    }
}

/// Go `%T` 的近似（错误信息用）。
pub(crate) fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "<nil>",
        Value::Bool(_) => "bool",
        Value::Number(_) => "float64",
        Value::String(_) => "string",
        Value::Array(_) => "[]interface {}",
        Value::Object(_) => "map[string]interface {}",
    }
}

/// dws `resolveNamedList`：在信封里找列表，缺失 / 结构不对时报错（不把它当成空列表）。
pub(crate) fn resolve_named_list(
    operation: &str,
    data: &Value,
    outer: &[&str],
    inner: &[&str],
) -> DtResult<Vec<Value>> {
    let Some(m) = data.as_object() else {
        return Err(rerr(
            "malformed_response",
            format!("{operation} response is nil and does not establish a list result"),
        ));
    };
    let mut invalid: Vec<String> = Vec::new();
    for key in outer {
        let Some(value) = m.get(*key) else { continue };
        if let Value::Array(list) = value {
            return Ok(list.clone());
        }
        let Value::Object(env) = value else {
            invalid.push(format!("{key}={}", type_name(value)));
            continue;
        };
        let mut found_inner = false;
        for ik in inner {
            let Some(iv) = env.get(*ik) else { continue };
            found_inner = true;
            if let Value::Array(list) = iv {
                return Ok(list.clone());
            }
            invalid.push(format!("{key}.{ik}={}", type_name(iv)));
        }
        if !found_inner {
            invalid.push(format!("{key} has no recognized collection"));
        }
    }
    if !invalid.is_empty() {
        return Err(rerr(
            "malformed_response",
            format!(
                "{operation} response has no valid list collection ([{}])",
                invalid.join(" ")
            ),
        ));
    }
    Err(rerr(
        "missing_collection",
        format!("{operation} response is missing its list collection"),
    ))
}

/// dws `findNamedObjectList`：递归找第一个名字匹配（不区分大小写）的对象数组。
/// 命中的键不是“对象数组”时返回 None（与 dws 一致，不再继续找）。
pub(crate) fn find_named_object_list(
    value: &Value,
    names: &[&str],
) -> Option<Vec<Map<String, Value>>> {
    let set: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    fn walk(cur: &Value, set: &[String]) -> Option<Option<Vec<Map<String, Value>>>> {
        let obj = cur.as_object()?;
        for (k, child) in obj {
            if set.contains(&k.to_lowercase()) {
                let Value::Array(items) = child else {
                    return Some(None);
                };
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    match it {
                        Value::Object(e) => out.push(e.clone()),
                        _ => return Some(None),
                    }
                }
                return Some(Some(out));
            }
        }
        for child in obj.values() {
            if let Some(found) = walk(child, set) {
                if found.is_some() {
                    return Some(found);
                }
            }
        }
        None
    }
    walk(value, &set).flatten()
}

/// dws `stringValue`：第一个是字符串的键（可为空串）。
pub(crate) fn string_value(obj: &Map<String, Value>, keys: &[&str]) -> String {
    for k in keys {
        if let Some(Value::String(s)) = obj.get(*k) {
            return s.clone();
        }
    }
    String::new()
}

/// dws `findStringByKeys`：递归找第一个非空字符串值（键名不区分大小写）。
pub(crate) fn find_string_by_keys(value: &Value, keys: &[&str]) -> String {
    let set: Vec<String> = keys.iter().map(|k| k.to_lowercase()).collect();
    fn walk(cur: &Value, set: &[String]) -> String {
        match cur {
            Value::Object(m) => {
                for (k, child) in m {
                    if set.contains(&k.to_lowercase()) {
                        if let Value::String(s) = child {
                            if !s.trim().is_empty() {
                                return s.trim().to_string();
                            }
                        }
                    }
                }
                for child in m.values() {
                    let s = walk(child, set);
                    if !s.is_empty() {
                        return s;
                    }
                }
                String::new()
            }
            Value::Array(a) => {
                for child in a {
                    let s = walk(child, set);
                    if !s.is_empty() {
                        return s;
                    }
                }
                String::new()
            }
            _ => String::new(),
        }
    }
    walk(value, &set)
}

/// dws `aitabletarget.Pagination`：(cursor, hasMore, hasMore 是否明确)。
pub(crate) fn pagination(data: &Value) -> (String, bool, bool) {
    let Some(m) = data.as_object() else {
        return (String::new(), false, false);
    };
    let mut cursor = String::new();
    for k in ["nextCursor", "cursor"] {
        if let Some(Value::String(s)) = m.get(k) {
            if !s.trim().is_empty() {
                cursor = s.trim().to_string();
                break;
            }
        }
    }
    let (mut more, mut known) = (false, false);
    if let Some(Value::Bool(b)) = m.get("hasMore") {
        more = *b;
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

/// 第一个存在的键的值（dws `viewGetFirst` / `formListFirst` / `workflowListFirst`）。
pub(crate) fn first_present<'a>(m: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| m.get(*k))
}

/// dws `newCompositeResult`：`aitable.composite.v1` 复合结果骨架。
pub(crate) fn composite(operation: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("contractVersion".into(), json!("aitable.composite.v1"));
    m.insert("operation".into(), json!(operation));
    m.insert("status".into(), json!("success"));
    m.insert("executed".into(), json!(true));
    m.insert("retryable".into(), json!(false));
    m
}

/// dws `compositeError`：复合命令中途失败。`data` 保留复合结果（status 为 unknown 等），便于排查。
pub(crate) fn composite_fail(
    product: &str,
    tool: &str,
    mut result: Map<String, Value>,
    cause: &DtError,
    retryable: bool,
) -> ApiResult {
    result.insert("retryable".into(), json!(retryable));
    if result.get("status") == Some(&json!("success")) {
        result.insert("status".into(), json!("unknown"));
    }
    let op = result
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let status = result
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    result.insert("error".into(), json!(cause.message));
    ApiResult {
        ok: false,
        data: Some(Value::Object(result)),
        error: Some(format!(
            "AI Table composite {op} ended with status {status}: {}",
            cause.message
        )),
        error_code: Some(format!("aitable_composite_{status}")),
        tool: Some(format!("{product}/{tool}")),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_list() {
        let d = json!({"data":{"views":[{"viewId":"v"}]}});
        assert_eq!(
            resolve_named_list("x", &d, &["views", "data"], &["views"])
                .unwrap()
                .len(),
            1
        );
        assert!(resolve_named_list("x", &json!({}), &["views"], &["views"]).is_err());
        assert!(resolve_named_list("x", &json!({"views":"a"}), &["views"], &["views"]).is_err());
        assert_eq!(
            find_named_object_list(&json!({"a":{"Fields":[{"x":1}]}}), &["fields"])
                .unwrap()
                .len(),
            1
        );
        assert!(find_named_object_list(&json!({"fields":[1]}), &["fields"]).is_none());
    }

    #[test]
    fn paging() {
        let (c, m, k) = pagination(&json!({"data":{"hasMore":true,"nextCursor":"n"}}));
        assert_eq!((c.as_str(), m, k), ("n", true, true));
        assert!(!pagination(&json!({})).2);
    }

    #[test]
    fn strings() {
        assert_eq!(
            find_string_by_keys(&json!({"a":[{"ViewId":"v1"}]}), &["viewId"]),
            "v1"
        );
        assert_eq!(csv(" a, ,b "), vec!["a", "b"]);
        assert!(parse_object_flag("x", "null", false).is_err());
        assert!(parse_object_flag("x", "{}", true).is_err());
    }
}
