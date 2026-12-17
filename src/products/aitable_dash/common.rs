//! aitable_dash 内部共用的小工具（私有）：JSON 参数解析、响应投影、复合命令回执。
use serde_json::{json, Map, Value};

use crate::bot::ApiResult;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::verr;

/// 主服务（dws `serverMain`）。
pub(super) const P_MAIN: &str = "aitable";
/// 历史拆分服务（dws `serverHelper`）：`align_dashboard`、`preview_dashboard_layout`。
pub(super) const P_HELPER: &str = "aitable-helper";

pub(super) type Obj = Map<String, Value>;

/// Go `%T` 风格的类型名（用于和 dws 一致的错误提示）。
pub(super) fn go_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "<nil>",
        Value::Bool(_) => "bool",
        Value::Number(_) => "float64",
        Value::String(_) => "string",
        Value::Array(_) => "[]interface {}",
        Value::Object(_) => "map[string]interface {}",
    }
}

/// dws shortcut `parseJSONObject`：必须是 JSON 对象（允许 `{}`）。
pub(super) fn parse_obj(flag: &str, s: &str) -> DtResult<Obj> {
    let v: Value =
        serde_json::from_str(s).map_err(|e| verr(format!("--{flag} JSON 解析失败: {e}")))?;
    match v {
        Value::Object(m) => Ok(m),
        other => Err(verr(format!(
            "--{flag} 必须是 JSON 对象，got {}",
            go_type(&other)
        ))),
    }
}

/// dws helpers `parseAitableJSONObjectFlag`：JSON 对象，不能是 null；`non_empty` 时不能是 `{}`。
pub(super) fn parse_obj_strict(flag: &str, s: &str, non_empty: bool) -> DtResult<Obj> {
    let v: Value = serde_json::from_str(s)
        .map_err(|e| verr(format!("--{flag} 必须是合法的 JSON 对象: {e}")))?;
    let m = match v {
        Value::Object(m) => m,
        Value::Null => return Err(verr(format!("--{flag} 必须是 JSON 对象，不能是 null"))),
        other => {
            return Err(verr(format!(
                "--{flag} 必须是合法的 JSON 对象: 收到 {}",
                go_type(&other)
            )))
        }
    };
    if non_empty && m.is_empty() {
        return Err(verr(format!("--{flag} 必须是非空 JSON 对象")));
    }
    Ok(m)
}

/// dws `aitableprotocol.ValidateDashboardPersistentMetadata`：schemaVersion / isAppMode 是只读运行时信息。
pub(super) fn validate_metadata(flag: &str, value: &Obj) -> Result<(), String> {
    for key in ["schemaVersion", "isAppMode"] {
        if value.contains_key(key) {
            return Err(format!(
                "--{flag}.{key} 是只读运行时信息，不能写入 Dashboard/Chart 配置"
            ));
        }
    }
    if let Some(Value::Object(meta)) = value.get("meta") {
        for key in ["schemaVersion", "isAppMode"] {
            if meta.contains_key(key) {
                return Err(format!(
                    "--{flag}.meta.{key} 是只读运行时信息，不能写入 Dashboard/Chart 配置"
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn check_metadata(flag: &str, value: &Obj) -> DtResult<()> {
    validate_metadata(flag, value).map_err(verr)
}

/// dws `parityResponseObject`：有 `data` 对象时取 data，否则取整个响应。
pub(super) fn response_object(raw: &Value) -> Obj {
    match raw.get("data") {
        Some(Value::Object(m)) => m.clone(),
        _ => raw.as_object().cloned().unwrap_or_default(),
    }
}

/// dws `stringValue`：按顺序取第一个字符串类型的键。
pub(super) fn str_val(m: &Obj, keys: &[&str]) -> String {
    for k in keys {
        if let Some(Value::String(s)) = m.get(*k) {
            return s.clone();
        }
    }
    String::new()
}

pub(super) fn str_of(v: Option<&Value>, keys: &[&str]) -> String {
    match v {
        Some(Value::Object(m)) => str_val(m, keys),
        _ => String::new(),
    }
}

/// Go 里 `m[key] != "x"`（interface 与字符串比较）：只有字符串且相等才算相等。
pub(super) fn is_str(v: Option<&Value>, want: &str) -> bool {
    matches!(v, Some(Value::String(s)) if s == want)
}

/// dws `findStringByKeys`：递归找第一个键名（不区分大小写）匹配的非空字符串（去空白）。
pub(super) fn find_string_by_keys(v: &Value, keys: &[&str]) -> String {
    let keys: Vec<String> = keys.iter().map(|k| k.to_lowercase()).collect();
    fn walk(v: &Value, keys: &[String]) -> String {
        match v {
            Value::Object(m) => {
                for (k, c) in m {
                    if keys.contains(&k.to_lowercase()) {
                        if let Value::String(s) = c {
                            if !s.trim().is_empty() {
                                return s.trim().to_string();
                            }
                        }
                    }
                }
                for c in m.values() {
                    let f = walk(c, keys);
                    if !f.is_empty() {
                        return f;
                    }
                }
                String::new()
            }
            Value::Array(a) => {
                for c in a {
                    let f = walk(c, keys);
                    if !f.is_empty() {
                        return f;
                    }
                }
                String::new()
            }
            _ => String::new(),
        }
    }
    walk(v, &keys)
}

/// dws `findNamedObjectList`：递归找第一个键名匹配的对象数组；匹配到的键值不是对象数组时该层失败。
pub(super) fn find_named_object_list(v: &Value, names: &[&str]) -> Option<Vec<Obj>> {
    let names: Vec<String> = names.iter().map(|k| k.to_lowercase()).collect();
    fn walk(v: &Value, names: &[String]) -> Option<Vec<Obj>> {
        let m = v.as_object()?;
        for (k, c) in m {
            if names.contains(&k.to_lowercase()) {
                let items = c.as_array()?;
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(it.as_object()?.clone());
                }
                return Some(out);
            }
        }
        for c in m.values() {
            if let Some(f) = walk(c, names) {
                return Some(f);
            }
        }
        None
    }
    walk(v, &names)
}

pub(super) use crate::products::common::json_eq;

/// dws `declaredValueMatches`：对象按声明键子集比较，数组逐项，其它深比较。缺失值按 null。
pub(super) fn declared_matches(actual: &Value, expected: &Value) -> bool {
    match expected {
        Value::Object(e) => {
            let Value::Object(a) = actual else {
                return false;
            };
            e.iter().all(|(k, ev)| match a.get(k) {
                Some(av) => declared_matches(av, ev),
                None => false,
            })
        }
        Value::Array(e) => {
            let Value::Array(a) = actual else {
                return false;
            };
            a.len() == e.len() && a.iter().zip(e).all(|(p, q)| declared_matches(p, q))
        }
        _ => json_eq(actual, expected),
    }
}

/// dws `mapContains`：期望的每个键都存在；嵌套对象递归子集，其它深比较。
pub(super) fn map_contains(actual: &Obj, expected: &Obj) -> bool {
    expected.iter().all(|(k, want)| {
        let Some(got) = actual.get(k) else {
            return false;
        };
        if let Value::Object(w) = want {
            return matches!(got, Value::Object(g) if map_contains(g, w));
        }
        json_eq(got, want)
    })
}

/// dws `aitablenavigation.Preserve`：读回缺少导航键时才从写回执补 url / links / appId。
pub(super) fn preserve_navigation(target: &mut Obj, receipt: &Obj) {
    for k in ["url", "links", "appId"] {
        if !target.contains_key(k) {
            if let Some(v) = receipt.get(k) {
                target.insert(k.to_string(), v.clone());
            }
        }
    }
}

/// dws `trimNonEmpty`。
pub(super) fn trim_non_empty(v: &[String]) -> Vec<String> {
    v.iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub(super) fn label(product: &str, tool: &str) -> Option<String> {
    Some(format!("{product}/{tool}"))
}

/// 失败结果，可附带进度 / 回执数据。
pub(super) fn fail_with(product: &str, tool: &str, e: DtError, data: Option<Value>) -> ApiResult {
    ApiResult {
        tool: label(product, tool),
        data,
        ..ApiResult::err(&e)
    }
}

/// 只读调用失败或 data 缺失时的错误文本。
pub(super) fn err_text(r: &ApiResult) -> String {
    r.error.clone().unwrap_or_else(|| "调用失败".into())
}

/// dws `compositeResult`（`aitable.composite.v1` 回执）。
#[derive(Debug, Clone)]
pub(super) struct Composite {
    pub operation: String,
    pub status: String,
    pub executed: bool,
    pub completed_count: usize,
    pub resolved: Obj,
    pub plan: Vec<Value>,
    pub verification: Option<Value>,
    pub known_effects: Vec<Value>,
    pub result: Option<Obj>,
}

impl Composite {
    pub fn new(operation: &str) -> Self {
        Composite {
            operation: operation.to_string(),
            status: "success".into(),
            executed: true,
            completed_count: 0,
            resolved: Obj::new(),
            plan: Vec::new(),
            verification: None,
            known_effects: Vec::new(),
            result: None,
        }
    }

    pub fn plan_step(&mut self, name: &str, tool: &str, args: &Value) {
        self.plan.push(json!({ "index": 1, "name": name, "tool": tool, "status": "planned", "arguments": args }));
    }

    pub fn to_value(&self, retryable: bool) -> Value {
        let mut m = Obj::new();
        m.insert("contractVersion".into(), json!("aitable.composite.v1"));
        m.insert("operation".into(), json!(self.operation));
        m.insert("status".into(), json!(self.status));
        m.insert("executed".into(), json!(self.executed));
        m.insert("retryable".into(), json!(retryable));
        if self.completed_count > 0 {
            m.insert("completedCount".into(), json!(self.completed_count));
        }
        if !self.resolved.is_empty() {
            m.insert("resolved".into(), Value::Object(self.resolved.clone()));
        }
        if !self.plan.is_empty() {
            m.insert("plan".into(), Value::Array(self.plan.clone()));
        }
        if let Some(v) = &self.verification {
            m.insert("verification".into(), v.clone());
        }
        if !self.known_effects.is_empty() {
            m.insert(
                "knownSideEffects".into(),
                Value::Array(self.known_effects.clone()),
            );
        }
        if let Some(r) = self.result.as_ref().filter(|r| !r.is_empty()) {
            m.insert("result".into(), Value::Object(r.clone()));
        }
        Value::Object(m)
    }

    /// dry_run：只返回计划，不执行远端操作。
    pub fn planned(mut self, product: &str, tool: &str, args: Value) -> ApiResult {
        self.status = "planned".into();
        self.executed = false;
        ApiResult {
            ok: true,
            dry_run: true,
            data: Some(self.to_value(false)),
            tool: label(product, tool),
            arguments: Some(args),
            ..Default::default()
        }
    }

    pub fn success(self, product: &str, tool: &str) -> ApiResult {
        ApiResult {
            ok: true,
            data: Some(self.to_value(false)),
            tool: label(product, tool),
            ..Default::default()
        }
    }

    /// dws `compositeError`：status=success 时改为 unknown；`error_code=aitable_composite_<status>`，
    /// 进度回执放在 `data`。
    pub fn error(mut self, product: &str, tool: &str, cause: impl Into<String>) -> ApiResult {
        if self.status == "success" {
            self.status = "unknown".into();
        }
        let cause = cause.into();
        ApiResult {
            ok: false,
            error: Some(format!(
                "AI 表格复合操作 {} 以状态 {} 结束：{cause}（重试前先检查 data 中的进度；unknown 表示无法证明远端效果）",
                self.operation, self.status
            )),
            error_code: Some(format!("aitable_composite_{}", self.status)),
            data: Some(self.to_value(false)),
            tool: label(product, tool),
            ..Default::default()
        }
    }
}
