//! AI 表格“视图筛选”子系统：`view update filter`、`+view-update` 带 filter 的路径、
//! create/update `--config` 写入前的校验与实体名称解析。
//!
//! 移植自 dws `internal/helpers/aitable.go`（`normalizeAndValidateViewConfig`、
//! `normalizeViewConfigBlock`、`normalizeAitableViewUpdateFilter`、`validateAitableViewFilter`、
//! `loadAitableFieldTypes`、`runAitableViewUpdateFilter`、`getViewRaw`、`AnnotateViewUpdateError` 等）、
//! `internal/helpers/aitable_entity_filter.go`（实体名称解析与读回投影）、
//! `internal/shortcut/aitabletarget/entity.go`（`search_entities` 完整翻页与唯一精确匹配）、
//! `internal/shortcut/aitable/parity_view.go`（`executeFilteredViewUpdate`）以及
//! `view_preset.go` / `base_composite.go` 里的读回比较小函数。

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Map, Value};

use super::common::{
    call, dry_preview, fail_at, find_named_object_list, need, pagination, string_value, type_name,
    write, MAIN,
};
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{rerr, verr};

/// fieldId → 字段类型（dws `loadAitableFieldTypes` 的结果）。
type FieldTypes = HashMap<String, String>;

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// dws `aitableViewFilterReadbackAttempts`。
const READBACK_ATTEMPTS: u32 = 6;
/// dws `aitabletarget.EntitySearchPageSize`。
const ENTITY_PAGE_SIZE: u64 = 50;
/// dws `aitabletarget.maxResolutionPages`。
const MAX_RESOLUTION_PAGES: usize = 50;
const INVALID_UPDATE_VIEW_REQUEST: &str = "INVALID_UPDATE_VIEW_REQUEST";

/* ---------------- 通用小工具 ---------------- */

/// `invalid_view_filter` 校验错误。
fn vf(msg: impl Into<String>) -> DtError {
    verr(msg).with_code("invalid_view_filter")
}

/// Go `fmt.Errorf("prefix: %w", err)`：加前缀，保留错误类型与错误码。
fn wrap(prefix: String, e: DtError) -> DtError {
    DtError {
        message: format!("{prefix}: {}", e.message),
        ..e
    }
}

use crate::products::common::json_eq;

/// dws `compactJSON`。
fn compact(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// 对象里的字符串字段（不是字符串时为空串，dws `x, _ := m[k].(string)`）。
fn str_of<'a>(m: &'a Map<String, Value>, key: &str) -> &'a str {
    m.get(key).and_then(Value::as_str).unwrap_or("")
}

/// 缺失键按 Go 的 nil 处理。
fn get_or_null(m: &Map<String, Value>, key: &str) -> Value {
    m.get(key).cloned().unwrap_or(Value::Null)
}

/// dws `isJSONInteger`。
fn is_json_integer(v: &Value) -> bool {
    match v {
        Value::Number(n) => {
            n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.is_finite() && f.trunc() == f)
        }
        _ => false,
    }
}

/// dws `isAitableViewLogicalOperator`。
fn is_logical(v: Option<&Value>) -> bool {
    matches!(v.and_then(Value::as_str), Some("and" | "or"))
}

/* ---------------- 归一 / 校验（纯逻辑） ---------------- */

/// dws `normalizeFilters`：把 MCP 简写叶子 `{fieldId,operator,value}` 转成 `{operator,operands}`。
fn normalize_filters(parsed: &Value) -> Value {
    let Value::Object(m) = parsed else {
        return parsed.clone();
    };
    if let Some(field_id) = m.get("fieldId") {
        let operands = match m.get("value") {
            Some(v) => vec![field_id.clone(), v.clone()],
            None => vec![field_id.clone()],
        };
        let mut n = Map::new();
        n.insert("operator".into(), get_or_null(m, "operator"));
        n.insert("operands".into(), Value::Array(operands));
        return Value::Object(n);
    }
    let Some(Value::Array(ops)) = m.get("operands") else {
        return parsed.clone();
    };
    let normalized: Vec<Value> = ops
        .iter()
        .map(|item| match item {
            Value::Object(_) => normalize_filters(item),
            other => other.clone(),
        })
        .collect();
    let mut n = Map::new();
    n.insert("operator".into(), get_or_null(m, "operator"));
    n.insert("operands".into(), Value::Array(normalized));
    Value::Object(n)
}

/// dws `normalizeViewConfigFilter`：数组逐项归一；单个对象归一后包成数组；其他原样。
fn normalize_view_config_filter(v: Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(normalize_filters).collect()),
        Value::Object(_) => Value::Array(vec![normalize_filters(&v)]),
        other => other,
    }
}

/// dws `ensureArray`。
fn ensure_array(v: Value) -> Value {
    match v {
        Value::Object(_) => Value::Array(vec![v]),
        other => other,
    }
}

/// dws `normalizeViewConfigBlock`（sort/group 等数组化，不访问网络）。
///
/// 未知 key 的 stderr 提示（dws 只打印、不阻断）不移植。
pub(super) fn normalize_view_config_block(cfg: &mut Map<String, Value>) -> DtResult<()> {
    if let Some(f) = cfg.get("filter").filter(|v| !v.is_null()) {
        match f {
            Value::Array(_) | Value::Object(_) => {
                let Value::Array(filters) = normalize_view_config_filter(f.clone()) else {
                    unreachable!("array/object filter always normalizes to an array");
                };
                validate_view_config_filter(&filters)?;
                cfg.insert("filter".into(), Value::Array(filters));
            }
            other => {
                return Err(vf(format!(
                    "invalid config.filter: must be a JSON array or object, got {}\n  hint: view config filter 格式为叶子条件数组: [{{\"operator\":\"eq\",\"operands\":[\"fieldId\",\"value\"]}}]\n  注意: 与 record query --filters（对象格式）不同，view config filter 外层必须是数组",
                    type_name(other)
                )));
            }
        }
    }
    for (key, hint) in [
        (
            "sort",
            "sort 格式: [{\"fieldId\":\"fldXXX\",\"direction\":\"asc|desc\"}]",
        ),
        (
            "group",
            "group 格式: [{\"fieldId\":\"fldXXX\",\"direction\":\"asc|desc\"}]",
        ),
    ] {
        if let Some(v) = cfg.get(key).filter(|v| !v.is_null()) {
            match v {
                Value::Array(_) | Value::Object(_) => {
                    let arr = ensure_array(v.clone());
                    cfg.insert(key.into(), arr);
                }
                other => {
                    return Err(verr(format!(
                        "invalid config.{key}: must be a JSON array, got {}\n  hint: {hint}",
                        type_name(other)
                    )));
                }
            }
        }
    }
    Ok(())
}

/// dws `validateViewConfigFilter`：只校验外层与通用结构（不看字段类型）。
fn validate_view_config_filter(filters: &[Value]) -> DtResult<()> {
    validate_view_filter(filters, None).map_err(|m| vf(format!("invalid config.filter: {m}")))
}

/// dws `normalizeAitableViewUpdateFilter`：保留根 AND/OR 结构，同时返回叶子数组供校验。
fn normalize_view_update_filter(v: Value) -> DtResult<(Vec<Value>, Vec<Value>)> {
    let Value::Array(mut filter) = normalize_view_config_filter(v) else {
        return Err(vf(
            "invalid config.filter: view filter 必须是 JSON 数组或对象",
        ));
    };
    let mut leaves = filter.clone();
    let len = filter.len();
    for (index, raw) in filter.iter_mut().enumerate() {
        let Value::Object(cond) = raw else { continue };
        let op = str_of(cond, "operator").trim().to_string();
        if op != "and" && op != "or" {
            continue;
        }
        if len != 1 || index != 0 {
            return Err(vf(format!(
                "invalid config.filter: {op} 逻辑根节点必须是 filter 数组中的唯一元素"
            )));
        }
        let Some(Value::Array(operands)) = cond.get("operands") else {
            return Err(vf("invalid config.filter[0].operands: 必须是叶子条件数组"));
        };
        for (i, operand) in operands.iter().enumerate() {
            let Value::Object(leaf) = operand else {
                return Err(vf(format!(
                    "invalid config.filter[0].operands[{i}]: 必须是叶子条件对象"
                )));
            };
            let child = str_of(leaf, "operator").trim();
            if child == "and" || child == "or" {
                return Err(vf(format!(
                    "invalid config.filter[0].operands[{i}]: 不支持嵌套逻辑组 {child:?}；当前只支持一层统一 AND 或 OR"
                )));
            }
        }
        let operands = operands.clone();
        cond.insert("operator".into(), json!(op));
        leaves = operands;
        break;
    }
    validate_view_config_filter(&leaves)?;
    Ok((filter, leaves))
}

/// dws `validFilterOperators`。
fn is_valid_filter_operator(op: &str) -> bool {
    matches!(
        op,
        "eq" | "ne"
            | "gt"
            | "lt"
            | "gte"
            | "lte"
            | "contain"
            | "exclusive"
            | "exist"
            | "un_exist"
            | "any_of"
            | "all_of"
            | "none_of"
            | "date_eq"
            | "before"
            | "after"
            | "not_before"
            | "not_after"
            | "and"
            | "or"
    )
}

/// dws `suggestOperator`：合法返回空串；常见错拼返回正确值；其余建议 `eq`。
fn suggest_operator(op: &str) -> &'static str {
    if is_valid_filter_operator(op) {
        return "";
    }
    match op {
        "equal" | "equals" | "is" | "==" => "eq",
        "neq" | "not_eq" | "not_equal" | "not_equals" | "is_not" | "!=" => "ne",
        "like" | "contains" | "include" => "contain",
        "greater_than" => "gt",
        "less_than" => "lt",
        "greater_than_or_equal" => "gte",
        "less_than_or_equal" => "lte",
        _ => "eq",
    }
}

/// dws `isValidAitableViewFilterOperator`。
fn is_valid_view_operator(op: &str) -> bool {
    is_valid_filter_operator(op) || op == "from_now"
}

fn is_date_field_type(t: &str) -> bool {
    ["date", "createdTime", "lastModifiedTime"]
        .iter()
        .any(|x| t.eq_ignore_ascii_case(x))
}

fn is_date_operator(op: &str) -> bool {
    matches!(
        op,
        "date_eq"
            | "from_now"
            | "before"
            | "after"
            | "not_before"
            | "not_after"
            | "exist"
            | "un_exist"
    )
}

/// dws `validateAitableViewFilter`。`field_types` 为 None 时只校验结构。
fn validate_view_filter(filter: &[Value], field_types: Option<&FieldTypes>) -> Result<(), String> {
    let logical_root = filter.len() == 1
        && filter[0]
            .as_object()
            .is_some_and(|r| is_logical(r.get("operator")));
    for (index, raw) in filter.iter().enumerate() {
        let Value::Object(cond) = raw else {
            return Err(format!("filter[{index}] must be an object"));
        };
        if is_logical(cond.get("operator")) && !logical_root {
            return Err(format!(
                "filter[{index}]: view filter only supports a single top-level and/or root"
            ));
        }
        validate_condition(cond, field_types, logical_root)
            .map_err(|e| format!("filter[{index}]: {e}"))?;
    }
    Ok(())
}

/// dws `validateAitableViewFilterCondition`。
fn validate_condition(
    cond: &Map<String, Value>,
    field_types: Option<&FieldTypes>,
    allow_logical: bool,
) -> Result<(), String> {
    let op = str_of(cond, "operator").trim();
    if op.is_empty() {
        return Err(format!("unsupported operator {op:?}"));
    }
    if !is_valid_view_operator(op) {
        let s = suggest_operator(op);
        if !s.is_empty() {
            return Err(format!("unsupported operator {op:?}; did you mean {s:?}"));
        }
        return Err(format!("unsupported operator {op:?}"));
    }
    let Some(Value::Array(operands)) = cond.get("operands") else {
        return Err(format!("operator {op} requires an operands array"));
    };
    if op == "and" || op == "or" {
        if !allow_logical {
            return Err("view filter does not support nested boolean groups".into());
        }
        if operands.is_empty() {
            return Err(format!(
                "logical operator {op} requires at least one condition; pass [] to clear all filters"
            ));
        }
        for (index, raw) in operands.iter().enumerate() {
            let Value::Object(child) = raw else {
                return Err(format!(
                    "logical operator {op} operand {index} must be a condition object"
                ));
            };
            validate_condition(child, field_types, false)
                .map_err(|e| format!("logical operator {op} operand {index}: {e}"))?;
        }
        return Ok(());
    }
    let want = if op == "exist" || op == "un_exist" {
        1
    } else {
        2
    };
    if operands.len() != want {
        return Err(format!("operator {op} requires {want} operands"));
    }
    let field_id = match &operands[0] {
        Value::String(s) if !s.trim().is_empty() => s.trim(),
        _ => {
            return Err(format!(
                "operator {op} requires a fieldId as its first operand"
            ))
        }
    };
    let Some(types) = field_types else {
        return Ok(());
    };
    let Some(field_type) = types.get(field_id) else {
        return Err(format!("filter references unknown fieldId {field_id:?}"));
    };
    let field_type = field_type.as_str();
    let date_field = is_date_field_type(field_type);
    let date_op = is_date_operator(op);
    if date_field && !date_op {
        return Err(format!(
            "operator {op} is invalid for {field_type} field {field_id}; use date_eq/from_now/before/after/not_before/not_after/exist/un_exist"
        ));
    }
    if date_op && !date_field && op != "exist" && op != "un_exist" {
        return Err(format!(
            "operator {op} requires a date/createdTime/lastModifiedTime field, got {field_type}"
        ));
    }
    if date_field && operands.len() == 2 {
        validate_date_value(op, &operands[1])?;
    }
    if op == "any_of" || op == "all_of" || op == "none_of" {
        if !field_type.eq_ignore_ascii_case("multipleSelect")
            && !field_type.eq_ignore_ascii_case("multiSelect")
        {
            return Err(format!(
                "operator {op} requires a multipleSelect field, got {field_type}"
            ));
        }
        if op == "any_of" {
            if let Value::Array(values) = &operands[1] {
                validate_multi_select_names(values)?;
                return Err("multipleSelect any_of with multiple values is not supported by the persisted view protocol; use one scalar option or separate views".into());
            }
        }
        match &operands[1] {
            Value::String(s) if !s.trim().is_empty() => {}
            _ => return Err("multipleSelect filter value must be one option-name string; the persisted view protocol does not support a multi-value OR expression".into()),
        }
    }
    Ok(())
}

/// dws `validateAitableMultiSelectOptionNames`。
fn validate_multi_select_names(values: &[Value]) -> Result<(), String> {
    if values.is_empty() {
        return Err("multipleSelect any_of array must not be empty".into());
    }
    for (index, v) in values.iter().enumerate() {
        match v {
            Value::String(s) if !s.trim().is_empty() => {}
            _ => {
                return Err(format!(
                    "multipleSelect any_of value {index} must be a non-empty option-name string"
                ))
            }
        }
    }
    Ok(())
}

/// dws `validateAitableViewDateFilterValue`。
fn validate_date_value(op: &str, v: &Value) -> Result<(), String> {
    match op {
        "date_eq" => validate_date_eq(v),
        "from_now" => validate_from_now(v),
        "before" | "after" | "not_before" | "not_after" => {
            if matches!(v, Value::String(s) if !s.trim().is_empty()) || is_json_integer(v) {
                Ok(())
            } else {
                Err(format!("operator {op} requires a non-empty date/RFC3339 string or Unix-millisecond JSON integer"))
            }
        }
        _ => Ok(()),
    }
}

/// dws `validateAitableViewDateEqValue`。
fn validate_date_eq(v: &Value) -> Result<(), String> {
    let Value::Object(s) = v else {
        return Err(r#"operator date_eq requires a structured date Scheme: {"type":"relative","period":"day|week|month|year","offset":<JSON number>} or {"type":"exact","timestamp":<Unix-millisecond JSON integer>}"#.into());
    };
    match str_of(s, "type") {
        "relative" => {
            let period = str_of(s, "period");
            if !matches!(period, "day" | "week" | "month" | "year") {
                return Err(format!(
                    "operator date_eq relative period must be day, week, month, or year, got {period:?}"
                ));
            }
            if !is_json_integer(&get_or_null(s, "offset")) {
                return Err(
                    "operator date_eq relative offset must be a JSON integer number, not a string"
                        .into(),
                );
            }
            Ok(())
        }
        "exact" => {
            if !is_json_integer(&get_or_null(s, "timestamp")) {
                return Err("operator date_eq exact timestamp must be a Unix-millisecond JSON integer, not a string".into());
            }
            Ok(())
        }
        t => Err(format!(
            "operator date_eq Scheme type must be relative or exact, got {t:?}"
        )),
    }
}

/// dws `validateAitableViewFromNowValue`。
fn validate_from_now(v: &Value) -> Result<(), String> {
    let Value::Object(s) = v else {
        return Err(r#"operator from_now requires {"type":"relative","period":"day","offset":"<signed days>"}"#.into());
    };
    let t = str_of(s, "type");
    if t != "relative" {
        return Err(format!(
            "operator from_now Scheme type must be relative, got {t:?}"
        ));
    }
    let p = str_of(s, "period");
    if p != "day" {
        return Err(format!("operator from_now period must be day, got {p:?}"));
    }
    let offset = match s.get("offset") {
        Some(Value::String(o)) if o.trim() == o && !o.is_empty() => o,
        _ => return Err(
            "operator from_now offset must be a JSON string containing signed days, not a number"
                .into(),
        ),
    };
    if offset.parse::<i64>().is_err() || offset.starts_with('+') {
        return Err(
            "operator from_now offset must be a base-10 JSON string such as \"7\" or \"-30\""
                .into(),
        );
    }
    Ok(())
}

/* ---------------- 字段类型 ---------------- */

/// dws `findAitableObjectList`：键名按字典序、名字按传入顺序，不区分大小写；数组也递归。
fn find_aitable_object_list(value: &Value, names: &[&str]) -> Option<Vec<Map<String, Value>>> {
    let mut wanted: Vec<String> = Vec::new();
    for n in names {
        let l = n.to_lowercase();
        if !wanted.contains(&l) {
            wanted.push(l);
        }
    }
    fn walk(cur: &Value, wanted: &[String]) -> Option<Vec<Map<String, Value>>> {
        match cur {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                for name in wanted {
                    for key in &keys {
                        if key.to_lowercase() != *name {
                            continue;
                        }
                        let Value::Array(items) = &m[key.as_str()] else {
                            return None;
                        };
                        let mut out = Vec::with_capacity(items.len());
                        for it in items {
                            out.push(it.as_object()?.clone());
                        }
                        return Some(out);
                    }
                }
                keys.iter().find_map(|k| walk(&m[k.as_str()], wanted))
            }
            Value::Array(a) => a.iter().find_map(|c| walk(c, wanted)),
            _ => None,
        }
    }
    walk(value, &wanted)
}

/// dws `loadAitableFieldTypes`：`aitable/get_fields {baseId, tableId}`。
async fn load_field_types(
    bot: &DingTalkBot,
    base_id: &str,
    table_id: &str,
) -> DtResult<FieldTypes> {
    let payload = call(
        bot,
        MAIN,
        "get_fields",
        json!({ "baseId": base_id, "tableId": table_id }),
    )
    .await?;
    parse_field_types(&payload)
}

fn parse_field_types(payload: &Value) -> DtResult<FieldTypes> {
    if let Value::String(s) = payload {
        if let Err(e) = serde_json::from_str::<Value>(s) {
            return Err(DtError::api(format!(
                "get_fields response is not valid JSON: {e}"
            )));
        }
    }
    let Some(fields) = find_aitable_object_list(payload, &["fields", "fieldList"]) else {
        return Err(DtError::api(
            "get_fields response is missing the fields collection",
        ));
    };
    let mut types = FieldTypes::new();
    for (index, f) in fields.iter().enumerate() {
        let mut id = str_of(f, "fieldId");
        if id.trim().is_empty() {
            id = str_of(f, "id");
        }
        let mut t = str_of(f, "type");
        if t.trim().is_empty() {
            t = str_of(f, "fieldType");
        }
        if id.trim().is_empty() || t.trim().is_empty() {
            return Err(DtError::api(format!(
                "get_fields field {index} is missing fieldId or type"
            )));
        }
        types.insert(id.trim().to_string(), t.trim().to_string());
    }
    Ok(types)
}

/* ---------------- 实体名称解析（search_entities） ---------------- */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntityType {
    Person,
    Department,
    Group,
}

impl EntityType {
    fn as_str(self) -> &'static str {
        match self {
            EntityType::Person => "PERSON",
            EntityType::Department => "DEPARTMENT",
            EntityType::Group => "GROUP",
        }
    }
}

/// dws `aitableEntityTypeForField`。
fn entity_type_for_field(field_type: &str) -> Option<EntityType> {
    match field_type.trim().to_lowercase().as_str() {
        "user" | "person" => Some(EntityType::Person),
        "department" => Some(EntityType::Department),
        "group" => Some(EntityType::Group),
        _ => None,
    }
}

/// dws `aitabletarget.EntityReference`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EntityRef {
    user_id: String,
    corp_id: String,
    user_ref: String,
    department_id: String,
    department_key: String,
    cid: String,
}

impl EntityRef {
    /// dws `aitableReferenceMap`。
    fn to_map(&self) -> Value {
        if !self.user_id.is_empty() && !self.corp_id.is_empty() {
            json!({ "userId": self.user_id, "corpId": self.corp_id })
        } else if !self.user_ref.is_empty() {
            json!({ "userRef": self.user_ref })
        } else if !self.department_id.is_empty() {
            json!({ "departmentId": self.department_id })
        } else if !self.department_key.is_empty() {
            json!({ "departmentKey": self.department_key })
        } else if !self.cid.is_empty() {
            json!({ "cid": self.cid })
        } else {
            json!({})
        }
    }

    /// dws `entityReferenceKey`。
    fn key(&self) -> String {
        if !self.user_id.is_empty() && !self.corp_id.is_empty() {
            format!("person:user:{}:{}", self.corp_id, self.user_id)
        } else if !self.user_ref.is_empty() {
            format!("person:ref:{}", self.user_ref)
        } else if !self.department_id.is_empty() {
            format!("department:id:{}", self.department_id)
        } else if !self.department_key.is_empty() {
            format!("department:key:{}", self.department_key)
        } else if !self.cid.is_empty() {
            format!("group:cid:{}", self.cid)
        } else {
            String::new()
        }
    }
}

/// dws `aitabletarget.EntityCandidate`。
#[derive(Debug, Clone)]
struct Candidate {
    name: String,
    description: String,
    reference: EntityRef,
}

fn highlight_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)</?(?:em|b|strong|mark)(?:\s[^>]*)?>").unwrap())
}

/// dws `normalizeEntityDisplayName`：去掉高亮标签和首尾空白。
fn normalize_entity_name(v: &str) -> String {
    highlight_tag().replace_all(v, "").trim().to_string()
}

/// dws `aitabletarget.firstString`（去空白后的第一个非空字符串）。
fn first_string(m: &Map<String, Value>, key: &str) -> String {
    m.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

/// dws `parseEntityCandidate`。
fn parse_candidate(et: EntityType, item: &Map<String, Value>) -> Result<Candidate, String> {
    let name = normalize_entity_name(&first_string(item, "name"));
    if name.is_empty() {
        return Err("name is required".into());
    }
    let mut c = Candidate {
        name,
        description: first_string(item, "description"),
        reference: EntityRef::default(),
    };
    let empty = Map::new();
    let nested = |k: &str| {
        item.get(k)
            .and_then(Value::as_object)
            .unwrap_or(&empty)
            .clone()
    };
    match et {
        EntityType::Person => {
            let p = nested("person");
            c.reference.user_id = first_string(&p, "userId");
            c.reference.corp_id = first_string(&p, "corpId");
            c.reference.user_ref = first_string(&p, "userRef");
            if c.reference.user_id.is_empty() != c.reference.corp_id.is_empty() {
                return Err("person must provide userId and corpId together".into());
            }
            if c.reference.user_id.is_empty() && c.reference.user_ref.is_empty() {
                return Err("person stable identity is required".into());
            }
        }
        EntityType::Department => {
            let d = nested("department");
            c.reference.department_id = first_string(&d, "departmentId");
            c.reference.department_key = first_string(&d, "departmentKey");
            if c.reference.department_id.is_empty() && c.reference.department_key.is_empty() {
                return Err("departmentId or departmentKey is required".into());
            }
        }
        EntityType::Group => {
            let g = nested("group");
            c.reference.cid = first_string(&g, "cid");
            if c.reference.cid.is_empty() {
                return Err("group cid is required".into());
            }
        }
    }
    Ok(c)
}

/// dws `dedupeEntityCandidates`。
fn dedupe_candidates(cands: &[Candidate], preferred: &str) -> Vec<Candidate> {
    let preferred = normalize_entity_name(preferred).to_lowercase();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Candidate> = Vec::new();
    for c in cands {
        let key = c.reference.key();
        if key.is_empty() {
            continue;
        }
        if let Some(&i) = seen.get(&key) {
            let cur_exact = normalize_entity_name(&out[i].name).to_lowercase() == preferred;
            let cand_exact = normalize_entity_name(&c.name).to_lowercase() == preferred;
            if !preferred.is_empty() && cand_exact && !cur_exact {
                out[i] = c.clone();
            }
            continue;
        }
        seen.insert(key, out.len());
        out.push(c.clone());
    }
    out
}

/// dws `findObjectList`（aitabletarget）：固定的集合 / 信封优先级。
fn find_object_list(
    data: &Map<String, Value>,
    keys: &[&str],
) -> Result<Option<Vec<Map<String, Value>>>, String> {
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

/// 候选摘要（dws 放在错误 details.candidates 里；这里拼进错误信息）。
fn candidates_text(cands: &[Candidate]) -> String {
    if cands.is_empty() {
        return "无".into();
    }
    cands
        .iter()
        .map(|c| {
            let r = compact(&c.reference.to_map());
            if c.description.is_empty() {
                format!("{} {r}", c.name)
            } else {
                format!("{}（{}）{r}", c.name, c.description)
            }
        })
        .collect::<Vec<_>>()
        .join("、")
}

/// dws apperrors 的 Hint：附在错误信息后。
fn with_hint(msg: &str, hint: &str) -> String {
    if hint.is_empty() {
        msg.to_string()
    } else {
        format!("{msg}（{hint}）")
    }
}

/// dws `entityResolutionIncomplete`。
fn entity_incomplete(et: EntityType, query: &str, cands: &[Candidate], cause: &str) -> DtError {
    rerr(
        "resolution_incomplete",
        format!(
            "{}；entityType={} query={query:?} 候选：{}",
            with_hint("实体候选集不完整，不能安全选择", cause),
            et.as_str(),
            candidates_text(&dedupe_candidates(cands, query))
        ),
    )
}

/// dws `entityInvalidResponse`。
fn entity_invalid_response(et: EntityType, query: &str, cause: &str) -> DtError {
    rerr(
        "resolution_incomplete",
        format!(
            "{}；entityType={} query={query:?}",
            with_hint("实体搜索返回未知结构，不能安全选择", cause),
            et.as_str()
        ),
    )
}

/// dws `apperrors.IsMCPToolNotFound` 的近似：按错误码 / 信息判断工具未注册。
fn is_tool_not_found(e: &DtError) -> bool {
    let t = format!("{} {}", e.message, e.code.clone().unwrap_or_default()).to_lowercase();
    [
        "tool_not_found",
        "mcp_tool_not_found",
        "tool not found",
        "tool not registered",
        "unknown tool",
        "no such tool",
        "未找到指定工具",
        "未找到工具",
        "工具不存在",
    ]
    .iter()
    .any(|n| t.contains(n))
}

/// dws `aitabletarget.SearchEntities`：`aitable/search_entities {entityType, keyword, limit, cursor?}`，读完所有页。
async fn search_entities(
    bot: &DingTalkBot,
    et: EntityType,
    keyword: &str,
) -> DtResult<Vec<Candidate>> {
    let query = keyword.trim();
    if query.is_empty() || query.encode_utf16().count() > 100 {
        return Err(verr("实体搜索关键词不能为空且不能超过 100 个字符")
            .with_code("invalid_entity_reference"));
    }
    let mut all: Vec<Candidate> = Vec::new();
    let mut cursor = String::new();
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..MAX_RESOLUTION_PAGES {
        let mut params = json!({
            "entityType": et.as_str(),
            "keyword": query,
            "limit": ENTITY_PAGE_SIZE,
        });
        if !cursor.is_empty() {
            params["cursor"] = json!(cursor);
        }
        let data = match call(bot, MAIN, "search_entities", params).await {
            Ok(d) => d,
            Err(e) if is_tool_not_found(&e) => {
                return Err(rerr(
                    "capability_unavailable",
                    format!(
                        "{}；entityType={} query={query:?}",
                        with_hint("当前 AITable MCP 未提供 search_entities 能力", &e.message),
                        et.as_str()
                    ),
                ))
            }
            Err(e) => return Err(e),
        };
        // dws nativeAitableEntityReader：空响应 / 非 JSON 对象。
        let data = match data {
            Value::Object(m) if m.is_empty() => {
                return Err(rerr("resolution_incomplete", "search_entities 返回空响应"))
            }
            Value::Object(m) => m,
            other => {
                return Err(rerr(
                    "resolution_incomplete",
                    with_hint(
                        "search_entities 返回的不是合法 JSON 对象",
                        &format!("got {}", type_name(&other)),
                    ),
                ))
            }
        };
        let items = match find_object_list(&data, &["candidates"]) {
            Err(e) => return Err(entity_invalid_response(et, query, &e)),
            Ok(None) => {
                return Err(entity_invalid_response(
                    et,
                    query,
                    "search_entities 响应缺少 candidates 列表",
                ))
            }
            Ok(Some(items)) => items,
        };
        for (i, item) in items.iter().enumerate() {
            match parse_candidate(et, item) {
                Ok(c) => all.push(c),
                Err(e) => {
                    return Err(entity_invalid_response(
                        et,
                        query,
                        &format!("candidate[{i}]: {e}"),
                    ))
                }
            }
        }
        let (next, more, known) = pagination(&Value::Object(data));
        if !known {
            return Err(entity_incomplete(
                et,
                query,
                &all,
                "search_entities 响应缺少 hasMore",
            ));
        }
        if !more {
            if !next.is_empty() {
                return Err(entity_incomplete(
                    et,
                    query,
                    &all,
                    "search_entities 返回 hasMore=false 但仍带有 nextCursor",
                ));
            }
            return Ok(dedupe_candidates(&all, query));
        }
        if next.is_empty() {
            return Err(entity_incomplete(
                et,
                query,
                &all,
                "search_entities 声明有后续页但没有 nextCursor",
            ));
        }
        if seen.contains(&next) || next == cursor {
            return Err(entity_incomplete(
                et,
                query,
                &all,
                "search_entities cursor 停滞或成环",
            ));
        }
        seen.push(next.clone());
        cursor = next;
    }
    Err(entity_incomplete(
        et,
        query,
        &all,
        &format!("达到 {MAX_RESOLUTION_PAGES} 页安全上限"),
    ))
}

/// dws `aitabletarget.ResolveEntity`：只接受唯一的精确名称匹配。
async fn resolve_entity(bot: &DingTalkBot, et: EntityType, query: &str) -> DtResult<EntityRef> {
    let cands = search_entities(bot, et, query).await?;
    let q = normalize_entity_name(query).to_lowercase();
    let exact: Vec<Candidate> = cands
        .iter()
        .filter(|c| normalize_entity_name(&c.name).to_lowercase() == q)
        .cloned()
        .collect();
    let fail = |reason: &str, list: &[Candidate]| {
        verr(format!(
            "实体名称无法唯一精确解析；entityType={} query={:?} 候选：{}",
            et.as_str(),
            query.trim(),
            candidates_text(list)
        ))
        .with_code(reason)
    };
    match exact.len() {
        0 => Err(fail("resolution_not_found", &cands)),
        1 => Ok(exact[0].reference.clone()),
        _ => Err(fail("resolution_ambiguous", &exact)),
    }
}

/// dws `invalidAitableEntityReference`。
fn invalid_ref(et: EntityType, hint: &str) -> DtError {
    verr(format!(
        "{}；entityType={}",
        with_hint("AI 表格实体筛选值无效", hint),
        et.as_str()
    ))
    .with_code("invalid_entity_reference")
}

/// dws `hasAitableStableEntityReference`。
fn has_stable_ref(v: &Map<String, Value>) -> bool {
    [
        "userId",
        "corpId",
        "userRef",
        "departmentId",
        "departmentKey",
        "cid",
        "openConversationId",
    ]
    .iter()
    .any(|k| matches!(v.get(*k), Some(Value::String(s)) if !s.trim().is_empty()))
}

/// dws `normalizeAitableStableReference`。
fn normalize_stable_ref(et: EntityType, v: &Map<String, Value>) -> DtResult<Value> {
    let text = |k: &str| str_of(v, k).trim().to_string();
    match et {
        EntityType::Person => {
            if !text("departmentId").is_empty()
                || !text("departmentKey").is_empty()
                || !text("cid").is_empty()
                || !text("openConversationId").is_empty()
            {
                return Err(invalid_ref(et, "人员实体不能混入部门或群组标识"));
            }
            let (uid, corp, uref) = (text("userId"), text("corpId"), text("userRef"));
            if !uref.is_empty() && (!uid.is_empty() || !corp.is_empty()) {
                return Err(invalid_ref(et, "userRef 不能与 userId/corpId 同时提供"));
            }
            if uid.is_empty() != corp.is_empty() {
                return Err(invalid_ref(et, "userId 和 corpId 必须同时提供"));
            }
            if !uref.is_empty() {
                return Ok(json!({ "userRef": uref }));
            }
            if !uid.is_empty() {
                return Ok(json!({ "userId": uid, "corpId": corp }));
            }
        }
        EntityType::Department => {
            if !text("userId").is_empty()
                || !text("corpId").is_empty()
                || !text("userRef").is_empty()
                || !text("cid").is_empty()
                || !text("openConversationId").is_empty()
            {
                return Err(invalid_ref(et, "部门实体不能混入人员或群组标识"));
            }
            let (id, key) = (text("departmentId"), text("departmentKey"));
            if !id.is_empty() && !key.is_empty() && id != key {
                return Err(invalid_ref(
                    et,
                    "departmentId 与 departmentKey 同时存在但值不同",
                ));
            }
            if !id.is_empty() {
                return Ok(json!({ "departmentId": id }));
            }
            if !key.is_empty() {
                return Ok(json!({ "departmentKey": key }));
            }
        }
        EntityType::Group => {
            if !text("userId").is_empty()
                || !text("corpId").is_empty()
                || !text("userRef").is_empty()
                || !text("departmentId").is_empty()
                || !text("departmentKey").is_empty()
            {
                return Err(invalid_ref(et, "群组实体不能混入人员或部门标识"));
            }
            let (cid, ocid) = (text("cid"), text("openConversationId"));
            if !cid.is_empty() && !ocid.is_empty() {
                return Err(invalid_ref(et, "cid 与 openConversationId 只能提供一个"));
            }
            if !cid.is_empty() {
                return Ok(json!({ "cid": cid }));
            }
            if !ocid.is_empty() {
                // dws 只校验公开标识形态；openConversationId → cid 由 MCP 转换。
                return Ok(json!({ "openConversationId": ocid }));
            }
        }
    }
    Err(invalid_ref(et, "缺少该实体类型需要的稳定标识"))
}

/// 实体解析上下文：同一次归一里按 (类型, 名称) 缓存解析结果。
struct EntityCx<'a> {
    bot: &'a DingTalkBot,
    cache: Mutex<HashMap<String, EntityRef>>,
}

/// dws `normalizeAitableEntityFilterValue`。返回 (值, 是否做过名称搜索)。
fn normalize_entity_value<'a>(
    cx: &'a EntityCx<'a>,
    value: &'a Value,
    et: EntityType,
) -> BoxFut<'a, DtResult<(Value, bool)>> {
    Box::pin(async move {
        if let Value::Array(values) = value {
            if values.is_empty() {
                return Err(invalid_ref(et, "实体值数组不能为空"));
            }
            let mut out: Vec<Value> = Vec::new();
            let mut seen: Vec<String> = Vec::new();
            let mut searched_any = false;
            for (i, item) in values.iter().enumerate() {
                let (projected, searched) = normalize_entity_value(cx, item, et)
                    .await
                    .map_err(|e| wrap(format!("entity value {i}"), e))?;
                let key = compact(&projected);
                if !seen.contains(&key) {
                    seen.push(key);
                    out.push(projected);
                }
                searched_any |= searched;
            }
            return Ok((Value::Array(out), searched_any));
        }
        let Value::Object(obj) = value else {
            return Err(invalid_ref(
                et,
                "实体字段不接受裸字符串；请传结构化稳定标识或 {\"entityName\":\"显示名称\"}",
            ));
        };
        let name = str_of(obj, "entityName").trim();
        if !name.is_empty() {
            if has_stable_ref(obj) {
                return Err(invalid_ref(et, "entityName 不能与稳定实体标识同时提供"));
            }
            let key = format!("{}\u{0}{name}", et.as_str()).to_lowercase();
            let cached = cx.cache.lock().unwrap().get(&key).cloned();
            let resolved = match cached {
                Some(r) => r,
                None => {
                    let r = resolve_entity(cx.bot, et, name).await?;
                    cx.cache.lock().unwrap().insert(key, r.clone());
                    r
                }
            };
            return Ok((resolved.to_map(), true));
        }
        Ok((normalize_stable_ref(et, obj)?, false))
    })
}

/// dws `normalizeAitableEntityCondition`。
fn normalize_entity_condition<'a>(
    cx: &'a EntityCx<'a>,
    cond: &'a Map<String, Value>,
    types: &'a FieldTypes,
) -> BoxFut<'a, DtResult<(Map<String, Value>, bool)>> {
    Box::pin(async move {
        let mut projected = cond.clone();
        let op = str_of(cond, "operator");
        let Some(Value::Array(operands)) = cond.get("operands") else {
            return Err(verr(format!("operator {op} requires an operands array")));
        };
        if op == "and" || op == "or" {
            let mut children = Vec::with_capacity(operands.len());
            let mut searched_any = false;
            for (i, raw) in operands.iter().enumerate() {
                let Value::Object(child) = raw else {
                    return Err(verr(format!(
                        "logical operator {op} operand {i} must be an object"
                    )));
                };
                let (c, s) = normalize_entity_condition(cx, child, types)
                    .await
                    .map_err(|e| wrap(format!("logical operator {op} operand {i}"), e))?;
                children.push(Value::Object(c));
                searched_any |= s;
            }
            projected.insert("operands".into(), Value::Array(children));
            return Ok((projected, searched_any));
        }
        if op == "exist" || op == "un_exist" || operands.len() < 2 {
            return Ok((projected, false));
        }
        let field_id = operands[0].as_str().unwrap_or("").trim();
        let Some(et) = types.get(field_id).and_then(|t| entity_type_for_field(t)) else {
            return Ok((projected, false));
        };
        let (value, searched) = normalize_entity_value(cx, &operands[1], et).await?;
        let mut ops = operands.clone();
        ops[1] = value;
        projected.insert("operands".into(), Value::Array(ops));
        Ok((projected, searched))
    })
}

/// dws `normalizeAitableViewFilterEntities`：写之前解析所有 entityName，返回新的 filter 与是否做过搜索。
async fn normalize_filter_entities(
    bot: &DingTalkBot,
    filter: &[Value],
    types: &FieldTypes,
) -> DtResult<(Vec<Value>, bool)> {
    let cx = EntityCx {
        bot,
        cache: Mutex::new(HashMap::new()),
    };
    let mut out = Vec::with_capacity(filter.len());
    let mut performed = false;
    for (index, raw) in filter.iter().enumerate() {
        let Value::Object(cond) = raw else {
            return Err(verr(format!("filter[{index}] must be an object")));
        };
        let (c, s) = normalize_entity_condition(&cx, cond, types)
            .await
            .map_err(|e| wrap(format!("filter[{index}]"), e))?;
        out.push(Value::Object(c));
        performed |= s;
    }
    Ok((out, performed))
}

/* ---------------- 写后读回比较 ---------------- */

/// dws `canonicalAitableViewFilter`：平铺叶子数组 = 隐式 AND；单元素逻辑根数组 / 对象直接取。
fn canonical_view_filter(v: &Value) -> Option<Map<String, Value>> {
    match v {
        Value::Array(a) => {
            if a.len() == 1 {
                if let Value::Object(root) = &a[0] {
                    if is_logical(root.get("operator")) {
                        return Some(root.clone());
                    }
                }
            }
            let mut m = Map::new();
            m.insert("operator".into(), json!("and"));
            m.insert("operands".into(), Value::Array(a.clone()));
            Some(m)
        }
        Value::Object(o) => {
            if !is_logical(o.get("operator")) {
                let mut m = Map::new();
                m.insert("operator".into(), json!("and"));
                m.insert("operands".into(), json!([o]));
                return Some(m);
            }
            if !matches!(o.get("operands"), Some(Value::Array(_))) {
                return None;
            }
            Some(o.clone())
        }
        _ => None,
    }
}

/// dws `persistedViewFilterMatches`。
fn persisted_matches(actual: &Value, expected: &Value) -> bool {
    if json_eq(actual, expected) {
        return true;
    }
    match (
        canonical_view_filter(actual),
        canonical_view_filter(expected),
    ) {
        (Some(a), Some(e)) => json_eq(&Value::Object(a), &Value::Object(e)),
        _ => false,
    }
}

/// dws `aitableViewFilterReadBackExpectation`：优先用 update_view 回执里的归一 filter。
fn read_back_expectation(write_resp: &Value, view_id: &str, requested: Value) -> Value {
    let data = write_resp.get("data");
    let rid = data.and_then(|d| d.get("viewId")).and_then(Value::as_str);
    match data.and_then(|d| d.get("filter")) {
        Some(f) if !f.is_null() && rid == Some(view_id) => f.clone(),
        _ => requested,
    }
}

/// dws `projectPersistedAitableEntityValue`。返回 (投影值, 是否无法比较)。
fn project_entity_value(value: &Value, et: EntityType) -> (Value, bool) {
    match value {
        Value::Array(a) => {
            let mut unknown = false;
            let out = a
                .iter()
                .map(|it| {
                    let (v, u) = project_entity_value(it, et);
                    unknown |= u;
                    v
                })
                .collect();
            (Value::Array(out), unknown)
        }
        Value::Object(o) => match normalize_stable_ref(et, o) {
            Ok(s) => (s, false),
            Err(_) => (value.clone(), true),
        },
        Value::String(s) if !s.trim().is_empty() => match et {
            EntityType::Department => (json!({ "departmentId": s.trim() }), false),
            EntityType::Group => (json!({ "cid": s.trim() }), false),
            EntityType::Person => (value.clone(), true),
        },
        _ => (value.clone(), true),
    }
}

/// dws `projectPersistedAitableEntityCondition`。
fn project_entity_condition(
    cond: &Map<String, Value>,
    types: &FieldTypes,
) -> (Map<String, Value>, bool) {
    let mut projected = cond.clone();
    let Some(Value::Array(operands)) = cond.get("operands") else {
        return (projected, false);
    };
    if is_logical(cond.get("operator")) {
        let mut unknown = false;
        let children = operands
            .iter()
            .map(|raw| match raw {
                Value::Object(child) => {
                    let (c, u) = project_entity_condition(child, types);
                    unknown |= u;
                    Value::Object(c)
                }
                other => other.clone(),
            })
            .collect();
        projected.insert("operands".into(), Value::Array(children));
        return (projected, unknown);
    }
    if operands.len() < 2 {
        return (projected, false);
    }
    let field_id = operands[0].as_str().unwrap_or("").trim();
    let Some(et) = types.get(field_id).and_then(|t| entity_type_for_field(t)) else {
        return (projected, false);
    };
    let (v, unknown) = project_entity_value(&operands[1], et);
    let mut ops = operands.clone();
    ops[1] = v;
    projected.insert("operands".into(), Value::Array(ops));
    (projected, unknown)
}

/// dws `aitableViewFilterContainsOpenConversationID`。
fn contains_open_conversation_id(v: &Value) -> bool {
    match v {
        Value::Object(m) => {
            matches!(m.get("openConversationId"), Some(Value::String(s)) if !s.trim().is_empty())
                || m.values().any(contains_open_conversation_id)
        }
        Value::Array(a) => a.iter().any(contains_open_conversation_id),
        _ => false,
    }
}

/// dws `compareAitableViewFilterReadBack`：返回 (匹配, 无法安全判断, 实际 filter)。
fn compare_read_back(
    view: &Map<String, Value>,
    requested: &Value,
    types: &FieldTypes,
) -> (bool, bool, Value) {
    let actual = get_or_null(view, "filter");
    if persisted_matches(&actual, requested) {
        return (true, false, actual);
    }
    if let Some(root) = canonical_view_filter(&actual) {
        let (projected, unknown) = project_entity_condition(&root, types);
        if unknown {
            return (false, true, actual);
        }
        if persisted_matches(&Value::Object(projected), requested) {
            return (true, false, actual);
        }
    }
    if contains_open_conversation_id(requested) {
        return (false, true, actual);
    }
    (false, false, actual)
}

/// dws `getViewRaw`：`aitable/get_views {baseId, tableId, viewIds:[viewId]}`，取 `data.views[0]`。
async fn get_view_raw(
    bot: &DingTalkBot,
    base_id: &str,
    table_id: &str,
    view_id: &str,
) -> DtResult<Map<String, Value>> {
    let raw = call(
        bot,
        MAIN,
        "get_views",
        json!({ "baseId": base_id, "tableId": table_id, "viewIds": [view_id] }),
    )
    .await?;
    if let Value::String(s) = &raw {
        if let Err(e) = serde_json::from_str::<Value>(s) {
            return Err(DtError::api(format!(
                "get_views response is not valid JSON: {e}"
            )));
        }
    }
    let views = raw
        .get("data")
        .and_then(Value::as_object)
        .and_then(|d| d.get("views"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(first) = views.first() else {
        return Err(DtError::api(format!(
            "view {view_id} not found in table {table_id}（建议：用 dws aitable view get --table-id <tableId> 查看可用 viewId 列表）"
        )));
    };
    first
        .as_object()
        .cloned()
        .ok_or_else(|| DtError::api("get_views[0] is not a JSON object"))
}

/* ---------------- +view-update 读回（parity_view / view_preset / base_composite） ---------------- */

/// dws `readExactParityView`：`aitable/get_views`，按 viewId 精确选一条，并核对 baseId / tableId。
async fn read_exact_parity_view(
    bot: &DingTalkBot,
    base_id: &str,
    table_id: &str,
    id: &str,
) -> DtResult<Map<String, Value>> {
    let raw = call(
        bot,
        MAIN,
        "get_views",
        json!({ "baseId": base_id, "tableId": table_id, "viewIds": [id] }),
    )
    .await?;
    let Some(rows) = find_named_object_list(&raw, &["views"]) else {
        return Err(DtError::api("view directory missing"));
    };
    let mut selected: Option<Map<String, Value>> = None;
    for r in rows {
        if string_value(&r, &["viewId", "id"]) != id {
            continue;
        }
        for (key, wanted) in [("baseId", base_id), ("tableId", table_id)] {
            if let Some(actual) = r.get(key) {
                if actual.as_str() != Some(wanted) {
                    return Err(DtError::api(format!("view response {key} mismatch")));
                }
            }
        }
        if selected.is_some() {
            return Err(DtError::api("view ID is ambiguous"));
        }
        selected = Some(r);
    }
    selected.ok_or_else(|| DtError::api("requested view ID not found"))
}

/// dws `canonicalParityViewFilter`：单叶子与 AND([leaf]) 等价；不合并 OR、不重排。
fn canonical_parity_filter(v: &Value) -> Value {
    if let Value::Array(list) = v {
        if list.len() == 1 {
            return canonical_parity_filter(&list[0]);
        }
        return json!({
            "operator": "and",
            "operands": list.iter().map(canonical_parity_filter).collect::<Vec<_>>(),
        });
    }
    let Value::Object(m) = v else {
        return v.clone();
    };
    let op = string_value(m, &["operator"]);
    if op != "and" && op != "or" {
        return v.clone();
    }
    let Some(Value::Array(list)) = m.get("operands") else {
        return v.clone();
    };
    if list.len() == 1 {
        return canonical_parity_filter(&list[0]);
    }
    let mut copy = m.clone();
    copy.insert(
        "operands".into(),
        Value::Array(list.iter().map(canonical_parity_filter).collect()),
    );
    Value::Object(copy)
}

/// dws `normalizeFieldOrderDirections`：只把合法的 asc/desc 改成小写。
fn normalize_order_directions(v: &Value) -> Value {
    let Value::Array(rules) = v else {
        return v.clone();
    };
    Value::Array(
        rules
            .iter()
            .map(|raw| {
                let Value::Object(rule) = raw else {
                    return raw.clone();
                };
                match rule.get("direction").and_then(Value::as_str) {
                    Some(d) if d.eq_ignore_ascii_case("asc") || d.eq_ignore_ascii_case("desc") => {
                        let mut c = rule.clone();
                        c.insert("direction".into(), json!(d.to_lowercase()));
                        Value::Object(c)
                    }
                    _ => raw.clone(),
                }
            })
            .collect(),
    )
}

/// dws `normalizePresetViewFilter`。
fn normalize_preset_filter(v: &Value) -> Value {
    match v {
        Value::Null => json!({ "operator": "and", "operands": [] }),
        Value::Array(a) if a.is_empty() => json!({ "operator": "and", "operands": [] }),
        Value::Array(a) if a.len() == 1 && a[0].is_object() => a[0].clone(),
        other => other.clone(),
    }
}

/// dws `normalizePresetViewConfig`。
fn normalize_preset_config(cfg: &Map<String, Value>) -> Map<String, Value> {
    cfg.iter()
        .map(|(k, v)| {
            let nv = match k.as_str() {
                "filter" => normalize_preset_filter(v),
                "sort" | "group" if v.is_null() => json!([]),
                "sort" | "group" => normalize_order_directions(v),
                _ => v.clone(),
            };
            (k.clone(), nv)
        })
        .collect()
}

/// dws `emptyPresetViewConfigValue`。
fn empty_preset_value(key: &str, v: &Value) -> bool {
    match key {
        "sort" | "group" => v.as_array().is_some_and(|a| a.is_empty()),
        "filter" => {
            let Some(g) = v.as_object() else { return false };
            string_value(g, &["operator"]).eq_ignore_ascii_case("and")
                && g.get("operands")
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.is_empty())
        }
        _ => false,
    }
}

/// dws `projectedVisibleFieldIDs`：get_views 用 columns + custom.hiddenFields 表示可见字段。
fn projected_visible_field_ids(view: &Map<String, Value>) -> Option<Vec<Value>> {
    let columns = view.get("columns")?.as_array()?;
    let custom = view.get("custom")?.as_object()?;
    match custom.get("hiddenFields") {
        Some(Value::Object(hidden)) => {
            let mut visible = Vec::new();
            for c in columns {
                let id = c.as_str()?;
                if !hidden.get(id)?.as_bool()? {
                    visible.push(json!(id));
                }
            }
            Some(visible)
        }
        Some(Value::Array(hidden)) if hidden.len() == columns.len() => {
            let mut visible = Vec::new();
            for (c, h) in columns.iter().zip(hidden) {
                let id = c.as_str()?;
                if !h.as_bool()? {
                    visible.push(json!(id));
                }
            }
            Some(visible)
        }
        _ => None,
    }
}

/// dws `mapContains`：期望里的每个键都要在实际里存在且相等（对象递归“包含”）。
fn map_contains(actual: &Map<String, Value>, expected: &Map<String, Value>) -> bool {
    expected.iter().all(|(k, want)| {
        let Some(got) = actual.get(k) else {
            return false;
        };
        match (want, got) {
            (Value::Object(w), Value::Object(g)) => map_contains(g, w),
            (Value::Object(_), _) => false,
            _ => json_eq(got, want),
        }
    })
}

/// dws `presetViewMatches`。
fn preset_view_matches(
    view: &Map<String, Value>,
    view_type: &str,
    config: &Map<String, Value>,
) -> bool {
    let actual_type = string_value(view, &["viewType", "type"]);
    if !actual_type.is_empty() && actual_type != view_type {
        return false;
    }
    let mut actual_cfg = Map::new();
    if let Some(Value::Object(nested)) = view.get("config") {
        for (k, v) in nested {
            actual_cfg.insert(k.clone(), v.clone());
        }
    }
    for k in config.keys() {
        if let Some(v) = view.get(k) {
            actual_cfg.insert(k.clone(), v.clone());
        }
    }
    if config.contains_key("visibleFieldIds") {
        if let Some(visible) = projected_visible_field_ids(view) {
            actual_cfg.insert("visibleFieldIds".into(), Value::Array(visible));
        }
    }
    let expected = normalize_preset_config(config);
    let mut actual = normalize_preset_config(&actual_cfg);
    for key in ["filter", "sort", "group"] {
        if let Some(want) = expected.get(key) {
            if !actual.contains_key(key) && empty_preset_value(key, want) {
                actual.insert(key.into(), want.clone());
            }
        }
    }
    map_contains(&actual, &expected)
}

/// dws `declaredValueMatches`：对象只比声明的键，数组逐项，其余深比较。
fn declared_value_matches(actual: &Value, expected: &Value) -> bool {
    match expected {
        Value::Object(e) => {
            let Some(a) = actual.as_object() else {
                return false;
            };
            e.iter()
                .all(|(k, ev)| a.get(k).is_some_and(|av| declared_value_matches(av, ev)))
        }
        Value::Array(e) => {
            let Some(a) = actual.as_array() else {
                return false;
            };
            a.len() == e.len() && a.iter().zip(e).all(|(x, y)| declared_value_matches(x, y))
        }
        _ => json_eq(actual, expected),
    }
}

/* ---------------- 对兄弟模块的接口 ---------------- */

/// dws `normalizeAndValidateViewConfig` / `NormalizeAITableViewConfig`：create/update --config 写入前的校验与归一
/// （含 config.filter 字段类型校验与实体名称解析，必要时只读调用 `aitable/get_fields`、`aitable/search_entities`）。
pub(super) async fn normalize_view_config(
    bot: &DingTalkBot,
    base_id: &str,
    table_id: &str,
    cfg: &mut Map<String, Value>,
) -> DtResult<()> {
    normalize_view_config_block(cfg)?;
    let filter = match cfg.get("filter") {
        Some(Value::Array(f)) if !f.is_empty() => f.clone(),
        _ => return Ok(()),
    };
    let types = load_field_types(bot, base_id, table_id).await?;
    validate_view_filter(&filter, Some(&types))
        .map_err(|m| vf(format!("invalid config.filter: {m}")))?;
    let (normalized, _) = normalize_filter_entities(bot, &filter, &types).await?;
    cfg.insert("filter".into(), Value::Array(normalized));
    Ok(())
}

/// dws `AnnotateViewUpdateError`：服务端错误码 / 信息含 INVALID_UPDATE_VIEW_REQUEST 时补充建议，其余原样返回。
pub(super) fn annotate_view_update_error(mut r: ApiResult) -> ApiResult {
    if r.ok {
        return r;
    }
    let code_hit = r.error_code.as_deref() == Some(INVALID_UPDATE_VIEW_REQUEST);
    let msg_hit = r
        .error
        .as_deref()
        .is_some_and(|m| m.contains(INVALID_UPDATE_VIEW_REQUEST));
    if !code_hit && !msg_hit {
        return r;
    }
    let msg = r.error.clone().unwrap_or_default();
    r.error = Some(format!(
        "{msg}（建议：视图类型与所传配置块不匹配（kanbanCard / ganttTimebar / galleryCard 仅适用于对应视图类型）；请用 view get 查看完整视图配置，改用与该视图类型匹配的配置块后重试）"
    ));
    r.error_code = Some(INVALID_UPDATE_VIEW_REQUEST.into());
    r
}

/// 写之后的失败：保留回执与参数。
fn after_write_fail(tool: &str, args: &Value, data: Value, e: DtError) -> ApiResult {
    ApiResult {
        ok: false,
        data: Some(data),
        error: Some(e.message),
        error_code: e.code,
        tool: Some(format!("{MAIN}/{tool}")),
        arguments: Some(args.clone()),
        ..Default::default()
    }
}

/// dws `executeFilteredViewUpdate`（`+view-update` 在 config 含 filter 时的路径）。
///
/// `params` 已含 baseId/tableId/viewId 及可选 newViewName/viewDescription；`config` 为解析好的 --config。
/// 流程：归一校验 config → dry_run 预览 → 写前读视图 → `aitable/update_view` → 读回核对 config / 名称 / 描述。
pub(super) async fn filtered_view_update(
    bot: &DingTalkBot,
    mut params: Map<String, Value>,
    mut config: Map<String, Value>,
) -> ApiResult {
    const TOOL: &str = "update_view";
    let base = str_of(&params, "baseId").to_string();
    let table = str_of(&params, "tableId").to_string();
    let id = str_of(&params, "viewId").to_string();
    if let Err(e) = normalize_view_config(bot, &base, &table, &mut config).await {
        return fail_at(MAIN, TOOL, &e);
    }
    params.insert("config".into(), Value::Object(config.clone()));
    let args = Value::Object(params.clone());
    if bot.options().dry_run {
        return dry_preview(
            MAIN,
            TOOL,
            args.clone(),
            json!({ "executed": false, "arguments": args }),
        );
    }
    if let Err(e) = read_exact_parity_view(bot, &base, &table, &id).await {
        return fail_at(MAIN, "get_views", &e);
    }
    let r = write(bot, "更新视图", MAIN, TOOL, Ok(args.clone())).await;
    if !r.ok {
        return annotate_view_update_error(r);
    }
    let resp = r.data.clone().unwrap_or(Value::Null);
    // dws CallMCPWriteDataStrict：写工具必须返回非空 JSON 业务结果。
    if !r.already_sent {
        match &resp {
            Value::Object(m) if m.is_empty() => {
                return after_write_fail(
                    TOOL,
                    &args,
                    resp.clone(),
                    rerr(
                        "empty_tool_response",
                        "MCP write tool returned no business result; the remote effect is unknown",
                    ),
                )
            }
            Value::Object(_) => {}
            _ => {
                return after_write_fail(
                    TOOL,
                    &args,
                    resp.clone(),
                    rerr(
                        "malformed_tool_response",
                        format!("解析 {TOOL} 写响应失败；远端效果未知"),
                    ),
                )
            }
        }
    }
    let actual = match read_exact_parity_view(bot, &base, &table, &id).await {
        Ok(a) => a,
        Err(e) => return after_write_fail(TOOL, &args, resp, e),
    };
    let mut expected_cfg = config.clone();
    let mut actual_cmp = actual.clone();
    if let Some(filter) = config.get("filter") {
        expected_cfg.insert("filter".into(), canonical_parity_filter(filter));
        let raw = match actual.get("filter") {
            Some(f) => f.clone(),
            None => actual
                .get("config")
                .and_then(Value::as_object)
                .map(|n| get_or_null(n, "filter"))
                .unwrap_or(Value::Null),
        };
        actual_cmp.insert("filter".into(), canonical_parity_filter(&raw));
    }
    let view_type = string_value(&actual, &["viewType", "type"]);
    if !preset_view_matches(&actual_cmp, &view_type, &expected_cfg) {
        return after_write_fail(
            TOOL,
            &args,
            resp,
            DtError::api("view update readback does not match requested config; inspect the view before retrying"),
        );
    }
    if let Some(Value::String(name)) = params.get("newViewName") {
        if string_value(&actual, &["viewName", "name"]) != *name {
            return after_write_fail(
                TOOL,
                &args,
                resp,
                DtError::api("view update name readback mismatch"),
            );
        }
    }
    if let Some(desc) = params.get("viewDescription") {
        if !declared_value_matches(&get_or_null(&actual, "viewDescription"), desc) {
            return after_write_fail(
                TOOL,
                &args,
                resp,
                DtError::api("view update description readback mismatch"),
            );
        }
    }
    ApiResult {
        ok: true,
        data: Some(resp),
        tool: Some(format!("{MAIN}/{TOOL}")),
        arguments: Some(args),
        ..Default::default()
    }
}

/* ---------------- view update filter ---------------- */

/// `view update filter` 在写入之前的准备：校验、字段类型、实体解析。返回 (filter, resolutionPerformed, fieldTypes)。
async fn prepare_update_filter(
    bot: &DingTalkBot,
    base_id: &str,
    table_id: &str,
    filter_json: &str,
) -> DtResult<(Vec<Value>, bool, FieldTypes)> {
    if filter_json.is_empty() {
        return Err(verr("必须指定 --json 传入 filter JSON 数组"));
    }
    let parsed: Value =
        serde_json::from_str(filter_json).map_err(|e| verr(format!("--json 解析失败: {e}")))?;
    let (filter, leaves) = normalize_view_update_filter(parsed)?;
    let types = load_field_types(bot, base_id, table_id).await?;
    validate_view_filter(&leaves, Some(&types)).map_err(verr)?;
    let (filter, performed) = normalize_filter_entities(bot, &filter, &types).await?;
    Ok((filter, performed, types))
}

impl crate::products::AitableApi<'_> {
    /// 更新视图筛选（dws `aitable view update filter`）。
    ///
    /// `filter_json` 是 dws 的 `--json`：叶子条件数组、单个叶子对象，或唯一的一层 `and`/`or` 根
    /// （叶子可用 MCP 简写 `{fieldId,operator,value}`；人员/部门/群组字段可用 `{"entityName":"显示名称"}`，
    /// 写前通过 `aitable/search_entities` 唯一精确解析）。传 `[]` 清空筛选。
    /// 写入 `aitable/update_view {baseId, tableId, viewId, config:{filter}}` 后用 `aitable/get_views`
    /// 读回核对（最多 6 次，指数退避 1/2/4/8/8 秒）；无法确认时 `ok=false`，
    /// `error_code = "view_filter_verification_unknown"`，此时不要重复执行更新。
    pub async fn update_view_filter(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        filter_json: &str,
    ) -> ApiResult {
        const TOOL: &str = "update_view";
        let ids = need(table_id, "table-id").and_then(|t| {
            let v = need(view_id, "view-id")?;
            let b = need(base_id, "base-id")?;
            Ok((b, t, v))
        });
        let (base, table, view) = match ids {
            Ok(x) => x,
            Err(e) => return fail_at(MAIN, TOOL, &e),
        };
        let (filter, performed, types) =
            match prepare_update_filter(self, &base, &table, filter_json).await {
                Ok(x) => x,
                Err(e) => return fail_at(MAIN, TOOL, &e),
            };
        let args = json!({
            "baseId": base, "tableId": table, "viewId": view,
            "config": { "filter": filter },
        });
        if self.options().dry_run {
            return dry_preview(
                MAIN,
                TOOL,
                args.clone(),
                json!({
                    "dry_run": true, "executed": false, "resolutionPerformed": performed,
                    "tool": TOOL, "arguments": args,
                }),
            );
        }
        let w = write(self, "更新视图筛选", MAIN, TOOL, Ok(args.clone())).await;
        if !w.ok {
            return w;
        }
        let filter_v = Value::Array(filter);
        let expected = read_back_expectation(
            w.data.as_ref().unwrap_or(&Value::Null),
            &view,
            filter_v.clone(),
        );
        let mut rb_err: Option<String> = None;
        let mut unknown = false;
        for attempt in 0..READBACK_ATTEMPTS {
            if attempt > 0 {
                let secs = (1u64 << (attempt - 1)).min(8);
                tokio::time::sleep(Duration::from_secs(secs)).await;
            }
            let v = match get_view_raw(self, &base, &table, &view).await {
                Ok(v) => v,
                Err(e) => {
                    unknown = false;
                    rb_err = Some(e.message);
                    continue;
                }
            };
            let actual_id = str_of(&v, "viewId");
            if actual_id != view {
                unknown = false;
                rb_err = Some(format!(
                    "update_view read-back returned viewId {actual_id:?}, want {view:?}"
                ));
                continue;
            }
            let (matched, u, actual) = compare_read_back(&v, &expected, &types);
            if matched {
                unknown = false;
                rb_err = None;
                break;
            }
            if u {
                unknown = true;
                rb_err = Some("update_view filter read-back is unknown because entity identity cannot be compared safely".into());
            } else {
                unknown = false;
                rb_err = Some(format!(
                    "update_view filter read-back mismatch: got {}, want {}",
                    compact(&actual),
                    compact(&expected)
                ));
            }
        }
        if let Some(err) = rb_err {
            let message = if unknown {
                "视图筛选已提交，但实体身份的写后状态无法安全验证；不要重复执行更新".to_string()
            } else {
                format!("视图筛选已提交，但写后状态无法确认；不要重复执行更新: {err}")
            };
            return ApiResult {
                ok: false,
                data: Some(json!({
                    "status": "unknown", "executed": true, "verified": false,
                    "baseId": base, "tableId": table, "viewId": view,
                    "filter": filter_v, "resolutionPerformed": performed,
                })),
                error: Some(message),
                error_code: Some("view_filter_verification_unknown".into()),
                tool: Some(format!("{MAIN}/{TOOL}")),
                arguments: Some(args),
                ..Default::default()
            };
        }
        ApiResult {
            ok: true,
            data: Some(json!({
                "baseId": base, "tableId": table, "viewId": view,
                "filter": filter_v, "verified": true, "resolutionPerformed": performed,
            })),
            tool: Some(format!("{MAIN}/{TOOL}")),
            arguments: Some(args),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn types(pairs: &[(&str, &str)]) -> FieldTypes {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn block_wraps_and_normalizes() {
        let mut cfg = obj(json!({
            "filter": {"fieldId": "f1", "operator": "eq", "value": "x"},
            "sort": {"fieldId": "f1", "direction": "asc"},
            "group": [{"fieldId": "f2"}],
            "flags": 1,
        }));
        normalize_view_config_block(&mut cfg).unwrap();
        assert_eq!(
            cfg["filter"],
            json!([{"operator": "eq", "operands": ["f1", "x"]}])
        );
        assert_eq!(cfg["sort"], json!([{"fieldId": "f1", "direction": "asc"}]));
        assert_eq!(cfg["group"], json!([{"fieldId": "f2"}]));
        assert_eq!(cfg["flags"], json!(1));

        let mut bad = obj(json!({"filter": "x"}));
        let e = normalize_view_config_block(&mut bad).unwrap_err();
        assert!(e
            .message
            .starts_with("invalid config.filter: must be a JSON array or object, got string"));
        assert_eq!(e.code.as_deref(), Some("invalid_view_filter"));

        let mut bad = obj(json!({"sort": 3}));
        let e = normalize_view_config_block(&mut bad).unwrap_err();
        assert!(e
            .message
            .starts_with("invalid config.sort: must be a JSON array, got float64"));

        let mut bad = obj(json!({"filter": [{"operator": "equals", "operands": ["f", 1]}]}));
        let e = normalize_view_config_block(&mut bad).unwrap_err();
        assert_eq!(
            e.message,
            "invalid config.filter: filter[0]: unsupported operator \"equals\"; did you mean \"eq\""
        );

        // 空数组、null 都放行。
        let mut ok = obj(json!({"filter": [], "sort": null}));
        normalize_view_config_block(&mut ok).unwrap();
        assert_eq!(ok["filter"], json!([]));
    }

    #[test]
    fn update_filter_root_rules() {
        let (f, leaves) = normalize_view_update_filter(json!({
            "operator": " or ",
            "operands": [{"fieldId": "a", "operator": "exist"}, {"operator": "eq", "operands": ["b", 1]}]
        }))
        .unwrap();
        assert_eq!(f[0]["operator"], "or");
        assert_eq!(leaves.len(), 2);
        assert_eq!(leaves[0], json!({"operator": "exist", "operands": ["a"]}));

        let e = normalize_view_update_filter(json!({
            "operator": "and",
            "operands": [{"operator": "or", "operands": []}]
        }))
        .unwrap_err();
        assert!(e.message.contains("不支持嵌套逻辑组 \"or\""));

        let e = normalize_view_update_filter(json!([
            {"operator": "eq", "operands": ["a", 1]},
            {"operator": "and", "operands": []}
        ]))
        .unwrap_err();
        assert!(e
            .message
            .contains("and 逻辑根节点必须是 filter 数组中的唯一元素"));

        let e = normalize_view_update_filter(json!("x")).unwrap_err();
        assert!(e.message.contains("必须是 JSON 数组或对象"));
    }

    #[test]
    fn typed_validation() {
        let t = types(&[("d", "date"), ("m", "multipleSelect"), ("s", "text")]);
        let check = |f: Value| validate_view_filter(f.as_array().unwrap(), Some(&t));
        assert!(check(json!([{"operator": "eq", "operands": ["d", "x"]}]))
            .unwrap_err()
            .contains("is invalid for date field d"));
        assert!(
            check(json!([{"operator": "before", "operands": ["s", "x"]}]))
                .unwrap_err()
                .contains("requires a date/createdTime/lastModifiedTime field")
        );
        assert!(check(json!([{"operator": "eq", "operands": ["zz", "x"]}]))
            .unwrap_err()
            .contains("unknown fieldId \"zz\""));
        assert!(
            check(json!([{"operator": "before", "operands": ["d", 1700000000000i64]}])).is_ok()
        );
        assert!(check(json!([{"operator": "date_eq", "operands": ["d", {"type": "relative", "period": "day", "offset": -1}]}])).is_ok());
        assert!(check(json!([{"operator": "date_eq", "operands": ["d", {"type": "relative", "period": "day", "offset": "1"}]}])).is_err());
        assert!(check(json!([{"operator": "from_now", "operands": ["d", {"type": "relative", "period": "day", "offset": "-30"}]}])).is_ok());
        assert!(check(json!([{"operator": "from_now", "operands": ["d", {"type": "relative", "period": "day", "offset": "+3"}]}])).is_err());
        assert!(
            check(json!([{"operator": "any_of", "operands": ["m", ["a", "b"]]}]))
                .unwrap_err()
                .contains("any_of with multiple values")
        );
        assert!(check(json!([{"operator": "any_of", "operands": ["m", "a"]}])).is_ok());
        assert!(
            check(json!([{"operator": "any_of", "operands": ["s", "a"]}]))
                .unwrap_err()
                .contains("requires a multipleSelect field")
        );
        assert!(
            check(json!([{"operator": "exist", "operands": ["s", "x"]}]))
                .unwrap_err()
                .contains("requires 1 operands")
        );
        // 结构校验（不看字段类型）
        assert!(
            validate_view_filter(&[json!({"operator": "eq", "operands": ["zz", 1]})], None).is_ok()
        );
        assert_eq!(suggest_operator("like"), "contain");
        assert_eq!(suggest_operator("eq"), "");
        assert_eq!(suggest_operator("whatever"), "eq");
    }

    #[test]
    fn field_types_parse() {
        let t = parse_field_types(&json!({"data": {"fields": [
            {"fieldId": " f1 ", "type": "text"},
            {"id": "f2", "fieldType": "date"}
        ]}}))
        .unwrap();
        assert_eq!(t["f1"], "text");
        assert_eq!(t["f2"], "date");
        assert!(parse_field_types(&json!({"data": {}})).is_err());
        assert!(parse_field_types(&json!({"fields": [{"fieldId": "x"}]})).is_err());
    }

    #[test]
    fn stable_refs() {
        let p = EntityType::Person;
        assert_eq!(
            normalize_stable_ref(p, &obj(json!({"userId": "u", "corpId": "c"}))).unwrap(),
            json!({"userId": "u", "corpId": "c"})
        );
        assert!(normalize_stable_ref(p, &obj(json!({"userId": "u"}))).is_err());
        assert!(normalize_stable_ref(
            p,
            &obj(json!({"userRef": "r", "userId": "u", "corpId": "c"}))
        )
        .is_err());
        let g = EntityType::Group;
        assert_eq!(
            normalize_stable_ref(g, &obj(json!({"openConversationId": "o"}))).unwrap(),
            json!({"openConversationId": "o"})
        );
        let e = normalize_stable_ref(EntityType::Department, &obj(json!({}))).unwrap_err();
        assert_eq!(e.code.as_deref(), Some("invalid_entity_reference"));
        assert_eq!(normalize_entity_name(" <em>张三</em> "), "张三");
    }

    #[test]
    fn read_back_comparison() {
        let t = types(&[("dep", "department"), ("usr", "user"), ("s", "text")]);
        let requested = json!([{"operator": "and", "operands": [
            {"operator": "eq", "operands": ["s", 1]},
            {"operator": "eq", "operands": ["dep", {"departmentId": "d1"}]}
        ]}]);
        // 平铺数组 + 部门字符串 + 1.0 与 1 等价
        let view = obj(json!({"filter": [
            {"operator": "eq", "operands": ["s", 1.0]},
            {"operator": "eq", "operands": ["dep", "d1"]}
        ]}));
        assert!(compare_read_back(&view, &requested, &t).0);
        // 人员内部 key 无法比较 → unknown
        let req2 = json!([{"operator": "eq", "operands": ["usr", {"userId": "u", "corpId": "c"}]}]);
        let view2 =
            obj(json!({"filter": [{"operator": "eq", "operands": ["usr", "internalKey"]}]}));
        assert_eq!(
            compare_read_back(&view2, &req2, &t),
            (false, true, view2["filter"].clone())
        );
        // 真不一致
        let view3 = obj(json!({"filter": [{"operator": "eq", "operands": ["s", 2]}]}));
        let (m, u, _) = compare_read_back(
            &view3,
            &json!([{"operator": "eq", "operands": ["s", 1]}]),
            &t,
        );
        assert!(!m && !u);
        // 清空：[] 与缺失
        assert!(persisted_matches(&json!([]), &json!([])));
        // 回执里的归一 filter 优先
        let resp = json!({"data": {"viewId": "v", "filter": [1]}});
        assert_eq!(read_back_expectation(&resp, "v", json!([])), json!([1]));
        assert_eq!(read_back_expectation(&resp, "w", json!([])), json!([]));
    }

    #[test]
    fn parity_matching() {
        assert_eq!(
            canonical_parity_filter(
                &json!([{"operator": "and", "operands": [{"operator": "eq", "operands": ["a", 1]}]}])
            ),
            json!({"operator": "eq", "operands": ["a", 1]})
        );
        let expected = obj(json!({
            "filter": canonical_parity_filter(&json!([{"operator": "eq", "operands": ["a", 1]}])),
            "sort": [{"fieldId": "a", "direction": "ASC"}],
            "visibleFieldIds": ["a"],
        }));
        let view = obj(json!({
            "viewType": "Grid",
            "filter": {"operator": "eq", "operands": ["a", 1]},
            "config": {"sort": [{"fieldId": "a", "direction": "asc"}]},
            "columns": ["a", "b"],
            "custom": {"hiddenFields": {"a": false, "b": true}},
        }));
        assert!(preset_view_matches(&view, "Grid", &expected));
        assert!(!preset_view_matches(&view, "Kanban", &expected));
        // 空 sort 期望可以在实际缺失时满足
        assert!(preset_view_matches(
            &obj(json!({})),
            "",
            &obj(json!({"sort": []}))
        ));
        assert!(declared_value_matches(
            &json!({"a": 1, "b": 2}),
            &json!({"a": 1})
        ));
        assert!(!declared_value_matches(&json!([1, 2]), &json!([1])));
    }

    type Calls = std::sync::Arc<Mutex<Vec<(String, Value)>>>;

    struct Mock {
        calls: Calls,
    }

    impl crate::dingtalk::ToolCaller for Mock {
        fn call(&self, product: &str, tool: &str, args: Value) -> crate::dingtalk::ToolFuture {
            self.calls
                .lock()
                .unwrap()
                .push((format!("{product}/{tool}"), args.clone()));
            let r = match tool {
                "get_fields" => Ok(json!({"success": true, "data": {"fields": [
                    {"fieldId": "f1", "type": "text"}
                ]}})),
                "update_view" => Ok(json!({"success": true, "data": {"viewId": "v1"}})),
                "get_views" => Ok(json!({"success": true, "data": {"views": [{
                    "viewId": "v1", "baseId": "b", "tableId": "t", "viewType": "Grid",
                    "viewName": "新名字",
                    "filter": [{"operator": "eq", "operands": ["f1", "x"]}],
                    "config": {"sort": [{"fieldId": "f1", "direction": "asc"}]}
                }]}})),
                other => panic!("unexpected tool {other}"),
            };
            Box::pin(async move { r })
        }
    }

    fn mock_bot(dry_run: bool) -> (DingTalkBot, Calls) {
        let calls: Calls = Default::default();
        let b = DingTalkBot::with_caller(
            crate::bot::BotOptions {
                dry_run,
                cwd: std::env::temp_dir(),
                ..Default::default()
            },
            std::sync::Arc::new(Mock {
                calls: calls.clone(),
            }),
        );
        (b, calls)
    }

    fn params() -> Map<String, Value> {
        obj(json!({"baseId": "b", "tableId": "t", "viewId": "v1", "newViewName": "新名字"}))
    }

    fn config() -> Map<String, Value> {
        obj(json!({
            "filter": {"fieldId": "f1", "operator": "eq", "value": "x"},
            "sort": {"fieldId": "f1", "direction": "ASC"}
        }))
    }

    #[tokio::test]
    async fn filtered_update_verified() {
        let (b, calls) = mock_bot(false);
        let r = filtered_view_update(&b, params(), config()).await;
        assert!(r.ok, "{:?}", r.error);
        let c = calls.lock().unwrap().clone();
        let names: Vec<&str> = c.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "aitable/get_fields",
                "aitable/get_views",
                "aitable/update_view",
                "aitable/get_views"
            ]
        );
        assert_eq!(
            c[2].1,
            json!({"baseId": "b", "tableId": "t", "viewId": "v1", "newViewName": "新名字", "config": {
                "filter": [{"operator": "eq", "operands": ["f1", "x"]}],
                "sort": [{"fieldId": "f1", "direction": "ASC"}]
            }})
        );
        assert_eq!(c[1].1["viewIds"], json!(["v1"]));
        assert_eq!(r.data.unwrap()["data"]["viewId"], "v1");

        // 名称读回不一致 → 失败（写已发出）
        let (b, _) = mock_bot(false);
        let mut p = params();
        p.insert("newViewName".into(), json!("别的名字"));
        let r = filtered_view_update(&b, p, config()).await;
        assert!(!r.ok);
        assert_eq!(
            r.error.as_deref(),
            Some("view update name readback mismatch")
        );
    }

    #[tokio::test]
    async fn filtered_update_dry_run_and_invalid() {
        let (b, calls) = mock_bot(true);
        let r = filtered_view_update(&b, params(), config()).await;
        assert!(r.ok && r.dry_run);
        assert_eq!(r.data.as_ref().unwrap()["executed"], false);
        let names: Vec<String> = calls.lock().unwrap().iter().map(|x| x.0.clone()).collect();
        assert_eq!(names, vec!["aitable/get_fields"]);

        let (b, calls) = mock_bot(false);
        let mut cfg = config();
        cfg.insert(
            "filter".into(),
            json!([{"operator": "eq", "operands": ["nope", 1]}]),
        );
        let r = filtered_view_update(&b, params(), cfg).await;
        assert!(!r.ok);
        assert_eq!(r.error_code.as_deref(), Some("invalid_view_filter"));
        assert!(r.error.unwrap().contains("unknown fieldId \"nope\""));
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn annotate() {
        let r = ApiResult {
            ok: false,
            error: Some("update_view: bad".into()),
            error_code: Some("INVALID_UPDATE_VIEW_REQUEST".into()),
            ..Default::default()
        };
        let a = annotate_view_update_error(r);
        assert!(a.error.unwrap().contains("视图类型与所传配置块不匹配"));
        let r = ApiResult {
            ok: false,
            error: Some("other".into()),
            error_code: Some("X".into()),
            ..Default::default()
        };
        assert_eq!(
            annotate_view_update_error(r).error.as_deref(),
            Some("other")
        );
    }
}
