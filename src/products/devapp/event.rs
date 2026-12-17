//! dws `dev event ...`（企业自建应用产生的个人事件定义：草稿、校验、调试、启用、下线），
//! `internal/helpers/devevent*.go`，产品 `devapp`（op-app 网关）。
//!
//! `create / update` 读取本地事件定义 JSON 文件（相对 `options().cwd`，≤ 1 MiB），校验后把
//! `eventKey / name / description / payloadSchema / samplePayload` 作为参数下发，
//! `payloadSchema` 与 `samplePayload` 以 JSON 文本透传（dws 行为）。`lint` 纯本地，不调用 MCP。
//! `debug` 成功响应必须带四个阶段全部为 true 且 `debugPassed=true`，否则判为失败。
use std::path::PathBuf;

use regex::Regex;
use serde_json::{json, Map, Value};

use super::shortcuts::{apply_cursor, containers, first_s, DevappCursor, Obj, P};
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::files::safe_input_path;
use crate::dingtalk::DtResult;
use crate::products::oa::common::{done, fail, rerr, verr};

const FILE_MAX_BYTES: u64 = 1 << 20;
const KEY_MAX_LEN: usize = 128;
const CONTROLLED_KEYS: [&str; 10] = [
    "scope",
    "scopes",
    "defaultScope",
    "status",
    "version",
    "configRevision",
    "expectedConfigRevision",
    "debugPassedRevision",
    "unifiedAppId",
    "published",
];
const DEFINITION_FIELDS: [&str; 5] = [
    "eventKey",
    "name",
    "description",
    "payloadSchema",
    "samplePayload",
];
const DEBUG_STAGES: [&str; 4] = [
    "appAuthenticated",
    "eventAccepted",
    "subscriptionMatched",
    "consumerReceived",
];

/// `dev event list`
#[derive(Debug, Clone, Default)]
pub struct DevEventListOptions {
    pub unified_app_id: String,
    pub keyword: Option<String>,
    /// `DRAFT` | `ONLINE` | `OFFLINE`
    pub status: Option<String>,
    pub page: DevappCursor,
}

/// `dev event debug`
#[derive(Debug, Clone, Default)]
pub struct DevEventDebugOptions {
    pub unified_app_id: String,
    pub event_key: String,
    /// 当前 configRevision（>= 1，先用 `get_event_definition` 读取）
    pub expected_revision: i64,
    /// 调试样例 JSON 文件（相对 cwd），作为 `samplePayload` 下发
    pub payload_file: Option<String>,
    /// 等待时长（Go 时长写法，如 `120s`、`2m`；1s–5m）
    pub timeout: Option<String>,
}

fn event_key_re() -> &'static Regex {
    crate::util::static_regex!(r"^app_user_[a-z][a-z0-9]*(?:_[a-z0-9]+){2,}$")
}

fn trimmed(v: Option<&str>) -> Option<String> {
    v.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn base_args(app: &str, key: Option<&str>) -> DtResult<Obj> {
    let mut a = Obj::new();
    let app = app.trim();
    if app.is_empty() {
        return Err(verr("--unified-app-id 为必填"));
    }
    a.insert("unifiedAppId".into(), json!(app));
    if let Some(k) = key {
        let k = k.trim();
        if k.is_empty() {
            return Err(verr("--event-key 为必填"));
        }
        a.insert("eventKey".into(), json!(k));
    }
    Ok(a)
}

fn revision_args(app: &str, key: &str, rev: i64) -> DtResult<Obj> {
    let mut a = base_args(app, Some(key))?;
    if rev < 1 {
        return Err(verr("--expected-revision 必须 ≥ 1（先用 dws dev event get 读取当前 configRevision，再原样传入）"));
    }
    a.insert("expectedConfigRevision".into(), json!(rev));
    Ok(a)
}

/// Go `time.ParseDuration` 的常用子集（`h / m / s / ms`，可组合如 `1m30s`）。
fn parse_go_duration(s: &str) -> Option<f64> {
    let re = crate::util::static_regex!(r"^(?:(\d+(?:\.\d+)?)(h|ms|m|s|us|ns))+$");
    if !re.is_match(s) {
        return None;
    }
    let part = crate::util::static_regex!(r"(\d+(?:\.\d+)?)(h|ms|m|s|us|ns)");
    let mut secs = 0.0;
    for c in part.captures_iter(s) {
        let n: f64 = c[1].parse().ok()?;
        secs += n * match &c[2] {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 1e-3,
            "us" => 1e-6,
            _ => 1e-9,
        };
    }
    Some(secs)
}

/// dws `transformDevEventTimeout`。
fn check_timeout(raw: &str) -> DtResult<String> {
    let v = raw.trim();
    let Some(secs) = parse_go_duration(v) else {
        return Err(verr(format!(
            "--timeout 不是合法的时长：{v:?}（使用带单位的写法，例如 120s 或 2m）"
        )));
    };
    if !(1.0..=300.0).contains(&secs) {
        return Err(verr(format!(
            "--timeout 必须在 1s 到 5m0s 之间（当前 {v}）"
        )));
    }
    Ok(v.to_string())
}

fn rejected_keys(def: &Obj) -> Vec<&'static str> {
    CONTROLLED_KEYS
        .iter()
        .copied()
        .filter(|k| def.contains_key(*k))
        .collect()
}

fn str_field<'a>(m: &'a Obj, k: &str) -> &'a str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
}

fn check_object_field(path: &str, def: &Obj, field: &str, required: bool) -> DtResult<()> {
    match def.get(field) {
        None if required => Err(verr(format!("{path} 缺少必填键 {field:?}"))),
        None => Ok(()),
        Some(Value::Null) => Err(verr(format!(
            "{path} 的 {field} 是 null（省略键表示不修改；请删除该键，或写成 JSON 对象）"
        ))),
        Some(Value::Object(_)) => Ok(()),
        Some(_) => Err(verr(format!("{path} 的 {field} 必须是 JSON 对象"))),
    }
}

/// dws `devEventReadDefinitionFile`：读文件 + 受控键 / 必填键 / payloadSchema / eventKey 校验。
fn check_definition(path: &str, def: &Obj) -> DtResult<()> {
    let rej = rejected_keys(def);
    if !rej.is_empty() {
        return Err(verr(format!(
            "{path} 含不接受开发者自行指定的键：{}",
            rej.join(", ")
        )));
    }
    for f in ["eventKey", "name"] {
        if str_field(def, f).trim().is_empty() {
            return Err(verr(format!("{path} 缺少必填键 {f:?}")));
        }
    }
    check_object_field(path, def, "payloadSchema", true)?;
    let kind = def
        .get("payloadSchema")
        .and_then(Value::as_object)
        .map(|s| str_field(s, "type").trim().to_string())
        .unwrap_or_default();
    if kind != "object" {
        return Err(verr(format!(
            "{path} 的 payloadSchema.type 必须是 \"object\"（当前 {kind:?}）"
        )));
    }
    check_object_field(path, def, "samplePayload", false)?;
    let key = str_field(def, "eventKey").trim();
    if key.len() > KEY_MAX_LEN {
        return Err(verr(format!(
            "{path} 的 eventKey 超过 {KEY_MAX_LEN} 字符（当前 {}）",
            key.len()
        )));
    }
    if !event_key_re().is_match(key) {
        return Err(verr(format!(
            "{path} 的 eventKey {key:?} 不符合命名规则（app_user_{{业务系统}}_{{对象}}_{{动作}}）"
        )));
    }
    Ok(())
}

/* ---------------- lint（dws devevent_lint.go） ---------------- */

fn lint_field_description(path: &str, name: &str, field: &Obj, issues: &mut Vec<String>) {
    const PLACEHOLDER: [&str; 18] = [
        "name",
        "名称",
        "内容",
        "字段值",
        "暂无",
        "string",
        "number",
        "integer",
        "boolean",
        "object",
        "array",
        "null",
        "字符串",
        "数字",
        "整数",
        "布尔值",
        "对象",
        "数组",
    ];
    let Some(d) = field.get("description") else {
        issues.push(format!("{path}: 字段必须提供非空字符串 description"));
        return;
    };
    let Some(t) = d.as_str().filter(|t| !t.trim().is_empty()) else {
        issues.push(format!("{path}: 字段 description 必须是非空字符串"));
        return;
    };
    let n = t.trim().to_lowercase();
    if PLACEHOLDER.contains(&n.as_str()) || n == name.trim().to_lowercase() {
        issues.push(format!("{path}: 字段 description 不能是字段名或占位文本"));
    }
}

fn go_v(v: &Value) -> String {
    match v {
        Value::String(s) => format!("{s:?}"),
        other => super::shortcuts::go_sprint(other),
    }
}

fn lint_schema(node: &Obj, path: &str, depth: usize, issues: &mut Vec<String>) {
    const KEYWORDS: [&str; 10] = [
        "$schema",
        "type",
        "properties",
        "required",
        "additionalProperties",
        "items",
        "enum",
        "description",
        "title",
        "format",
    ];
    const FORMATS: [&str; 7] = [
        "open_dingtalk_id",
        "staff_id",
        "conversation_id",
        "unified_app_id",
        "timestamp_ms",
        "url",
        "email",
    ];
    const TYPES: [&str; 7] = [
        "object", "array", "string", "number", "integer", "boolean", "null",
    ];
    if depth > 16 {
        issues.push(format!("{path}: 嵌套深度超出上限 16"));
        return;
    }
    // Go map 遍历无序；这里按键名排序输出，便于稳定比较
    let mut keys: Vec<&String> = node.keys().collect();
    keys.sort();
    for k in keys {
        if !KEYWORDS.contains(&k.as_str()) {
            issues.push(format!("{path}: 不支持的关键字 {k:?}"));
        }
    }
    let typ = node.get("type").and_then(Value::as_str);
    match node.get("type") {
        None | Some(Value::Null) => issues.push(format!("{path}: 缺少必填关键字 \"type\"")),
        Some(t) => {
            if !typ.is_some_and(|t| TYPES.contains(&t)) {
                issues.push(format!("{path}: type 取值非法 {}", go_v(t)));
                return;
            }
        }
    }
    let typ_s = typ.unwrap_or("");
    if depth == 0 && typ.is_some() && typ_s != "object" {
        issues.push(format!("{path}: 根类型必须是 object"));
        return;
    }
    if let Some(f) = node.get("format") {
        match f.as_str() {
            Some(s) if FORMATS.contains(&s) => {
                if typ_s != "string" {
                    issues.push(format!("{path}: format 仅允许声明在 type=string 的字段上"));
                }
            }
            _ => issues.push(format!("{path}: format 取值非法 {}（受控枚举）", go_v(f))),
        }
    }
    let props = node.get("properties");
    if typ_s == "object" || (typ.is_none() && props.is_some()) {
        match props {
            None => issues.push(format!("{path}: 根/对象节点缺少 \"properties\"")),
            Some(Value::Object(p)) => {
                let mut names: Vec<&String> = p.keys().collect();
                names.sort();
                for name in names {
                    match &p[name] {
                        Value::Object(sub) => {
                            let fp = format!("{path}.properties.{name}");
                            lint_field_description(&fp, name, sub, issues);
                            lint_schema(sub, &fp, depth + 1, issues);
                        }
                        _ => issues.push(format!("{path}.properties.{name}: 字段定义必须是对象")),
                    }
                }
            }
            Some(_) => issues.push(format!("{path}.properties: 必须是对象")),
        }
    } else if props.is_some() {
        issues.push(format!("{path}: 非 object 类型不允许声明 \"properties\""));
    }
    if let Some(req) = node.get("required") {
        match req.as_array() {
            None => issues.push(format!("{path}.required: 必须是字符串数组")),
            Some(list) => {
                let p = node.get("properties").and_then(Value::as_object);
                for it in list {
                    let Some(f) = it.as_str() else {
                        issues.push(format!("{path}.required: 必须是字符串数组"));
                        break;
                    };
                    if p.is_some_and(|p| !p.contains_key(f)) {
                        issues.push(format!(
                            "{path}.required: 字段 {f:?} 未在 properties 中声明"
                        ));
                    }
                }
            }
        }
    }
    if let Some(items) = node.get("items") {
        if typ_s == "array" {
            match items {
                Value::Object(sub) => lint_schema(sub, &format!("{path}.items"), depth + 1, issues),
                _ => issues.push(format!("{path}.items: 必须是对象（不支持元组形式）")),
            }
        } else {
            issues.push(format!("{path}: 非 array 类型不允许声明 \"items\""));
        }
    }
}

/// 受支持子集（type / properties / required / additionalProperties / items / enum）的样例校验，
/// 代替 dws 使用的 jsonschema 库；返回第一个不符的位置。
fn sample_mismatch(schema: &Obj, v: &Value, at: &str) -> Option<String> {
    if let Some(t) = schema.get("type").and_then(Value::as_str) {
        let ok = match t {
            "object" => v.is_object(),
            "array" => v.is_array(),
            "string" => v.is_string(),
            "number" => v.is_number(),
            "integer" => v.as_f64().is_some_and(|f| f.fract() == 0.0),
            "boolean" => v.is_boolean(),
            "null" => v.is_null(),
            _ => true,
        };
        if !ok {
            return Some(format!("{at}: 期望 {t}"));
        }
    }
    if let Some(Value::Array(e)) = schema.get("enum") {
        if !e.contains(v) {
            return Some(format!("{at}: 值不在 enum 中"));
        }
    }
    if let Value::Object(m) = v {
        let props = schema.get("properties").and_then(Value::as_object);
        if let Some(Value::Array(req)) = schema.get("required") {
            for r in req.iter().filter_map(Value::as_str) {
                if !m.contains_key(r) {
                    return Some(format!("{at}: 缺少必填属性 {r:?}"));
                }
            }
        }
        for (k, sub) in m {
            match props.and_then(|p| p.get(k)).and_then(Value::as_object) {
                Some(s) => {
                    if let Some(e) = sample_mismatch(s, sub, &format!("{at}/{k}")) {
                        return Some(e);
                    }
                }
                None => {
                    if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                        return Some(format!("{at}: 不允许额外属性 {k:?}"));
                    }
                }
            }
        }
    }
    if let (Value::Array(a), Some(Value::Object(items))) = (v, schema.get("items")) {
        for (i, it) in a.iter().enumerate() {
            if let Some(e) = sample_mismatch(items, it, &format!("{at}/{i}")) {
                return Some(e);
            }
        }
    }
    None
}

fn lint_definition_issues(path: &str, def: &Obj) -> Vec<String> {
    let mut issues = Vec::new();
    let rej = rejected_keys(def);
    if !rej.is_empty() {
        issues.push(format!(
            "{path} 含不接受开发者自行指定的键：{}",
            rej.join(", ")
        ));
    }
    for f in ["eventKey", "name"] {
        if str_field(def, f).trim().is_empty() {
            issues.push(format!("{path} 缺少必填键 {f:?}"));
        }
    }
    match def.get("payloadSchema") {
        None => issues.push(format!("{path} 缺少必填键 \"payloadSchema\"")),
        Some(Value::Null) => issues.push(format!(
            "{path} 的 payloadSchema 是 null（省略键与写 null 语义不同，null 会被原样下发）"
        )),
        Some(Value::Object(_)) => {}
        Some(_) => issues.push(format!("{path} 的 payloadSchema 必须是 JSON 对象")),
    }
    match def.get("samplePayload") {
        None | Some(Value::Object(_)) => {}
        Some(Value::Null) => issues.push(format!(
            "{path} 的 samplePayload 是 null（省略请删除该键，写 null 会被原样下发）"
        )),
        Some(_) => issues.push(format!(
            "{path} 的 samplePayload 必须是 JSON 对象（省略请删除该键，不要写 null）"
        )),
    }
    let key = str_field(def, "eventKey").trim();
    if !key.is_empty() {
        if key.len() > KEY_MAX_LEN {
            issues.push(format!(
                "{path} 的 eventKey 超过 {KEY_MAX_LEN} 字符（当前 {}）",
                key.len()
            ));
        }
        if !event_key_re().is_match(key) {
            issues.push(format!("{path} 的 eventKey {key:?} 不符合命名规则"));
        }
    }
    issues
}

/// 调试结果是否通过（dws `devEventDebugNotPassed`）；不通过时返回 (reason, message)。
fn debug_not_passed(content: &Obj) -> Option<(&'static str, String)> {
    let has_stages = content.contains_key("stages");
    let has_passed = content.contains_key("debugPassed");
    if !has_stages && !has_passed {
        return Some((
            "debug_not_ready",
            "event definition debug is not ready: upstream reported no stage facts".into(),
        ));
    }
    let passed = content.get("debugPassed") == Some(&Value::Bool(true));
    let stages = content.get("stages").and_then(Value::as_object);
    let incomplete: Vec<&str> = DEBUG_STAGES
        .iter()
        .copied()
        .filter(|s| stages.and_then(|m| m.get(*s)) != Some(&Value::Bool(true)))
        .collect();
    if passed && incomplete.is_empty() {
        return None;
    }
    if !incomplete.is_empty() {
        return Some((
            "debug_not_passed",
            format!(
                "event definition debug did not pass: incomplete stages {}",
                incomplete.join(", ")
            ),
        ));
    }
    Some((
        "debug_not_passed",
        "event definition debug did not pass".into(),
    ))
}

impl crate::products::DevappApi<'_> {
    fn de_path(&self, raw: &str) -> DtResult<PathBuf> {
        safe_input_path(&self.options().cwd, raw.trim())
    }

    /// dws `devEventReadJSONObject`。
    fn de_read_json_object(&self, raw: &str, flag: &str) -> DtResult<Obj> {
        let path = self.de_path(raw)?;
        let meta =
            std::fs::metadata(&path).map_err(|e| verr(format!("{flag} 指向的文件不可读：{e}")))?;
        if meta.is_dir() {
            return Err(verr(format!("{flag} 指向的是目录而不是文件：{raw}")));
        }
        if meta.len() > FILE_MAX_BYTES {
            return Err(verr(format!(
                "{flag} 指向的文件超过 {FILE_MAX_BYTES} 字节上限（当前 {} 字节）：{raw}",
                meta.len()
            )));
        }
        let bytes =
            std::fs::read(&path).map_err(|e| verr(format!("{flag} 读取文件 {raw:?} 失败：{e}")))?;
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim_start_matches('\u{feff}').trim();
        if text.is_empty() {
            return Err(verr(format!("{flag} 指向的文件为空：{raw}")));
        }
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(m)) => Ok(m),
            Ok(Value::Null) => Err(verr(format!(
                "{flag} 指向的文件 {raw:?} 顶层是 null，必须是 JSON 对象"
            ))),
            Ok(_) => Err(verr(format!(
                "{flag} 指向的文件 {raw:?} 不是合法 JSON 对象：顶层不是对象"
            ))),
            Err(e) => Err(verr(format!(
                "{flag} 指向的文件 {raw:?} 不是合法 JSON 对象：{e}"
            ))),
        }
    }

    /// dws `devEventApplyDefinitionFile`。
    fn de_apply_definition(&self, a: &mut Obj, file: &str, match_key: bool) -> DtResult<()> {
        if file.trim().is_empty() {
            return Err(verr("--file 为必填：指向一份事件定义 JSON 文件"));
        }
        let def = self.de_read_json_object(file, "--file")?;
        check_definition(file.trim(), &def)?;
        if match_key {
            let flag_key = str_field(a, "eventKey").trim().to_string();
            let file_key = str_field(&def, "eventKey").trim().to_string();
            if flag_key != file_key {
                return Err(verr(format!(
                    "--file 中的 eventKey（{file_key:?}）与 --event-key（{flag_key:?}）不一致"
                )));
            }
        }
        for f in DEFINITION_FIELDS {
            if let Some(v) = def.get(f) {
                if f == "payloadSchema" || f == "samplePayload" {
                    a.insert(f.into(), json!(v.to_string()));
                } else {
                    a.insert(f.into(), v.clone());
                }
            }
        }
        Ok(())
    }

    async fn de_read(&self, tool: &str, args: DtResult<Obj>) -> ApiResult {
        match args {
            Ok(a) => self.read(P, tool, Value::Object(a)).await,
            Err(e) => fail(P, tool, e),
        }
    }

    async fn de_write(&self, label: &str, tool: &str, args: DtResult<Obj>) -> ApiResult {
        let to = args
            .as_ref()
            .ok()
            .map(|a| {
                let mut t = Map::new();
                for k in ["unifiedAppId", "eventKey"] {
                    if let Some(v) = a.get(k) {
                        t.insert(k.into(), v.clone());
                    }
                }
                Value::Object(t)
            })
            .unwrap_or(Value::Null);
        self.write(
            WriteMeta::new(label).to(to),
            P,
            tool,
            args.map(Value::Object),
        )
        .await
    }

    /// 查询应用事件定义列表（dws `dev event list`）。
    pub async fn list_event_definitions(&self, o: DevEventListOptions) -> ApiResult {
        let args = base_args(&o.unified_app_id, None).and_then(|mut a| {
            if let Some(k) = trimmed(o.keyword.as_deref()) {
                a.insert("keyword".into(), json!(k));
            }
            if let Some(s) = trimmed(o.status.as_deref()) {
                if !["DRAFT", "ONLINE", "OFFLINE"].contains(&s.as_str()) {
                    return Err(verr("--status 只能是 DRAFT / ONLINE / OFFLINE"));
                }
                a.insert("status".into(), json!(s));
            }
            apply_cursor(&mut a, &o.page);
            Ok(a)
        });
        self.de_read("list_event_definitions", args).await
    }

    /// 查询事件定义（dws `dev event get`）。`view`：`draft` | `published`。
    pub async fn get_event_definition(
        &self,
        unified_app_id: &str,
        event_key: &str,
        view: Option<&str>,
    ) -> ApiResult {
        let args = base_args(unified_app_id, Some(event_key)).and_then(|mut a| {
            if let Some(v) = trimmed(view) {
                if v != "draft" && v != "published" {
                    return Err(verr("--view 只能是 draft / published"));
                }
                a.insert("view".into(), json!(v));
            }
            Ok(a)
        });
        self.de_read("get_event_definition", args).await
    }

    /// 创建事件定义草稿（dws `dev event create --file`）。
    pub async fn create_event_definition(&self, unified_app_id: &str, file: &str) -> ApiResult {
        let args = base_args(unified_app_id, None).and_then(|mut a| {
            self.de_apply_definition(&mut a, file, false)?;
            Ok(a)
        });
        self.de_write("创建事件定义", "create_event_definition", args)
            .await
    }

    /// 更新事件定义草稿（dws `dev event update`）。文件里的 eventKey 必须与 `event_key` 一致。
    pub async fn update_event_definition(
        &self,
        unified_app_id: &str,
        event_key: &str,
        file: &str,
        expected_revision: i64,
    ) -> ApiResult {
        let args = revision_args(unified_app_id, event_key, expected_revision).and_then(|mut a| {
            self.de_apply_definition(&mut a, file, true)?;
            Ok(a)
        });
        self.de_write("更新事件定义", "update_event_definition", args)
            .await
    }

    /// 静态校验事件定义（dws `dev event validate`，远端）。
    pub async fn validate_event_definition(&self, unified_app_id: &str, event_key: &str) -> ApiResult {
        self.de_read(
            "validate_event_definition",
            base_args(unified_app_id, Some(event_key)),
        )
        .await
    }

    /// 本地检查事件定义文件（dws `dev event lint`，不访问网络）。返回 `{valid, issues}`。
    pub fn lint_event_definition(&self, file: &str) -> ApiResult {
        let tool = "lint_event_definition";
        if file.trim().is_empty() {
            return fail(P, tool, verr("--file 为必填：指向一份事件定义 JSON 文件"));
        }
        let def = match self.de_read_json_object(file, "--file") {
            Ok(d) => d,
            Err(e) => return fail(P, tool, e),
        };
        let path = file.trim();
        let mut issues = lint_definition_issues(path, &def);
        if let Some(Value::Object(schema)) = def.get("payloadSchema") {
            lint_schema(schema, "payloadSchema", 0, &mut issues);
            if let Some(sample @ Value::Object(_)) = def.get("samplePayload") {
                if let Some(e) = sample_mismatch(schema, sample, "") {
                    issues.push(format!("payloadSchema 与 samplePayload 不符: {e}"));
                }
            }
        }
        done(
            P,
            tool,
            json!({ "valid": issues.is_empty(), "issues": issues }),
        )
    }

    /// 调试事件定义（dws `dev event debug`）。成功时还要求四个阶段全部为 true 且 `debugPassed=true`，
    /// 并补 `nextCommand`（下一步 publish 命令）。
    pub async fn debug_event_definition(&self, o: DevEventDebugOptions) -> ApiResult {
        let tool = "debug_event_definition";
        let args = revision_args(&o.unified_app_id, &o.event_key, o.expected_revision).and_then(
            |mut a| {
                if let Some(t) = trimmed(o.timeout.as_deref()) {
                    a.insert("timeout".into(), json!(check_timeout(&t)?));
                }
                if let Some(p) = trimmed(o.payload_file.as_deref()) {
                    let payload = self.de_read_json_object(&p, "--payload-file")?;
                    a.insert("samplePayload".into(), Value::Object(payload));
                }
                Ok(a)
            },
        );
        let mut r = self.de_write("调试事件定义", tool, args).await;
        if !r.ok || r.dry_run || r.already_sent {
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        // dws normalizeDevAppServiceResult 会拆掉信封；这里取最深的含阶段事实的对象
        let content = containers(&data)
            .into_iter()
            .rev()
            .find(|c| c.contains_key("stages") || c.contains_key("debugPassed"))
            .cloned()
            .or_else(|| data.as_object().cloned());
        let Some(mut content) = content else {
            let e = rerr(
                "debug_not_ready",
                "event definition debug is not ready: upstream response is not an object",
            );
            r.ok = false;
            r.error = Some(e.message);
            r.error_code = e.code;
            return r;
        };
        if let Some((reason, msg)) = debug_not_passed(&content) {
            r.ok = false;
            r.error = Some(msg);
            r.error_code = Some(reason.into());
            return r;
        }
        let safe = crate::util::static_regex!(r"^[A-Za-z0-9_.-]+$");
        let app = o.unified_app_id.trim();
        let key = o.event_key.trim();
        if first_s(&content, &["nextCommand"]).is_empty()
            && safe.is_match(app)
            && event_key_re().is_match(key)
        {
            content.insert(
                "nextCommand".into(),
                json!(format!(
                    "dws dev event publish --unified-app-id {app} --event-key {key} --expected-revision {} --yes",
                    o.expected_revision
                )),
            );
        }
        r.data = Some(Value::Object(content));
        r
    }

    /// 启用事件定义（dws `dev event publish`）。
    pub async fn publish_event_definition(
        &self,
        unified_app_id: &str,
        event_key: &str,
        expected_revision: i64,
    ) -> ApiResult {
        self.de_write(
            "启用事件定义",
            "publish_event_definition",
            revision_args(unified_app_id, event_key, expected_revision),
        )
        .await
    }

    /// 下线事件定义（dws `dev event offline`，远端工具 `remove_event_definition`）。
    pub async fn offline_event_definition(
        &self,
        unified_app_id: &str,
        event_key: &str,
        expected_revision: i64,
    ) -> ApiResult {
        self.de_write(
            "下线事件定义",
            "remove_event_definition",
            revision_args(unified_app_id, event_key, expected_revision),
        )
        .await
    }
}
