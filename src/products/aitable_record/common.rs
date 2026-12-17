//! 本模块私有的公共工具：复合回执（`aitable.composite.v1`）、响应信封解析、记录 ID / 游标 / 分页判定、
//! 参数解析与恢复命令拼接（dws `composite_output.go` / `record_upsert_by_key.go` / `record_query_all.go`
//! / `base_composite.go` 中的同名工具）。

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{DtError, DtResult, ErrorKind};

pub(crate) type Obj = Map<String, Value>;

/// aitable 主 MCP server。
pub(crate) const P: &str = "aitable";
/// 历史拆分服务（dws `serverHelper`）。
pub(crate) const HELPER: &str = "aitable-helper";
/// 单批写入 / 单次按 ID 查询上限。
pub(crate) const BATCH: usize = 100;
/// 复合命令最多处理的记录数。
pub(crate) const MAX_RUN: usize = 10000;
/// 按 ID 查询的服务端单页大小。
pub(crate) const SERVICE_PAGE: usize = 20;
/// 普通扫描的大页。
pub(crate) const SCAN_PAGE: usize = 100;

pub(crate) use crate::products::common::verr;

/// 响应 / 流程错误：`error_code` 为 dws 的 reason。
pub(crate) fn rerr(reason: &str, msg: impl Into<String>) -> DtError {
    DtError::api(msg).with_code(reason)
}

pub(crate) fn tool_name(product: &str, tool: &str) -> Option<String> {
    Some(format!("{product}/{tool}"))
}

pub(crate) fn ok(product: &str, tool: &str, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(data),
        tool: tool_name(product, tool),
        ..Default::default()
    }
}

pub(crate) fn fail(product: &str, tool: &str, e: DtError) -> ApiResult {
    ApiResult {
        tool: tool_name(product, tool),
        ..ApiResult::err(&e)
    }
}

/// 把 `ApiResult` 转为 `DtResult`（写入失败时保留错误码）。
pub(crate) fn into_result(r: &ApiResult) -> DtResult<Value> {
    if r.ok {
        Ok(r.data.clone().unwrap_or(Value::Null))
    } else {
        let mut e = DtError::api(r.error.clone().unwrap_or_default());
        if let Some(c) = &r.error_code {
            e = e.with_code(c.clone());
        }
        Err(e)
    }
}

/// 只读调用（不受 dry_run 影响）。
pub(crate) async fn call(
    bot: &DingTalkBot,
    product: &str,
    tool: &str,
    args: Value,
) -> DtResult<Value> {
    bot.caller().call(product, tool, args).await
}

/// 复合命令内部的写调用：调用方已在 dry_run 时返回计划，这里直接调用并写日志。
pub(crate) async fn mutate(
    bot: &DingTalkBot,
    label: &str,
    product: &str,
    tool: &str,
    args: Value,
) -> DtResult<Value> {
    let r = bot.caller().call(product, tool, args).await;
    let mut rec = json!({ "dir": if r.is_ok() { "out" } else { "fail" }, "action": label,
        "tool": format!("{product}/{tool}") });
    if let Err(e) = &r {
        rec["error"] = json!(e.message.chars().take(400).collect::<String>());
    }
    bot.log(rec);
    r
}

/// 读 aitable-helper；工具不存在时回退到统一服务 aitable（dws `resolveCompatibleToolServer` 的只读部分）。
pub(crate) async fn call_helper_read(bot: &DingTalkBot, tool: &str, args: Value) -> ApiResult {
    let r = bot.read(HELPER, tool, args.clone()).await;
    if !r.ok && tool_missing_text(&r) {
        return bot.read(P, tool, args).await;
    }
    r
}

fn tool_missing_text(r: &ApiResult) -> bool {
    let t = format!(
        "{} {}",
        r.error.clone().unwrap_or_default(),
        r.error_code.clone().unwrap_or_default()
    )
    .to_lowercase();
    TOOL_MISSING.iter().any(|n| t.contains(n))
}

const TOOL_MISSING: &[&str] = &[
    "tool_not_found",
    "mcp_tool_not_found",
    "tool not found",
    "tool not registered",
    "tool does not exist",
    "unknown tool",
    "no such tool",
    "未找到指定工具",
    "未找到工具",
    "工具不存在",
];

pub(crate) fn tool_missing(e: &DtError) -> bool {
    let t = format!("{} {}", e.message, e.code.clone().unwrap_or_default()).to_lowercase();
    TOOL_MISSING.iter().any(|n| t.contains(n))
}

/* ---------------- 参数 ---------------- */

pub(crate) fn required(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(verr(format!("--{flag} 不能为空")))
    } else {
        Ok(t.to_string())
    }
}

/// JSON 对象（dws `parseJSONObject`）。
pub(crate) fn json_object(flag: &str, v: &Value) -> DtResult<Obj> {
    match v {
        Value::Object(m) => Ok(m.clone()),
        other => Err(verr(format!(
            "--{flag} 必须是 JSON 对象，got {}",
            type_name(other)
        ))),
    }
}

pub(crate) fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "nil",
        Value::Bool(_) => "bool",
        Value::Number(_) => "float64",
        Value::String(_) => "string",
        Value::Array(_) => "[]interface {}",
        Value::Object(_) => "map[string]interface {}",
    }
}

/// UUID v4（dws `ValidateClientToken`）；空值合法。
pub(crate) fn validate_client_token(v: &str) -> DtResult<()> {
    if v.is_empty() {
        return Ok(());
    }
    let re = crate::util::static_regex!(
        r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$"
    );
    if re.is_match(v) {
        Ok(())
    } else {
        Err(verr("--client-token: client-token 必须是合法的 UUID v4"))
    }
}

/// 去空白、去重、排序（dws `parseRecordIDs`）；至少 1 个、最多 10000 个。
pub(crate) fn parse_record_ids(values: &[String]) -> DtResult<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    for v in values {
        let id = v.trim();
        if !id.is_empty() && !ids.iter().any(|x| x == id) {
            ids.push(id.to_string());
        }
    }
    if ids.is_empty() {
        return Err(verr("--record-ids 必须至少包含一个非空 recordId"));
    }
    if ids.len() > MAX_RUN {
        return Err(verr(format!(
            "--record-ids 最多接受 {MAX_RUN} 个唯一 ID，got {}",
            ids.len()
        )));
    }
    ids.sort();
    Ok(ids)
}

/// 逗号分隔 / 列表去空白（dws `parseCSVValues`，保留顺序与重复）。
pub(crate) fn csv(values: &[String]) -> Vec<String> {
    values
        .iter()
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 去空白、去空项（dws `trimNonEmpty`）。
pub(crate) fn trim_non_empty(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/* ---------------- 响应解析 ---------------- */

pub(crate) fn string_value(m: &Obj, keys: &[&str]) -> String {
    for k in keys {
        if let Some(Value::String(s)) = m.get(*k) {
            return s.clone();
        }
    }
    String::new()
}

/// 记录 ID（`recordId` / `record_id` / `id`）。
pub(crate) fn record_id(m: &Obj) -> String {
    for k in ["recordId", "record_id", "id"] {
        if let Some(Value::String(s)) = m.get(k) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    String::new()
}

pub(crate) fn record_ids(records: &[Obj]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in records {
        let id = record_id(r);
        if !id.is_empty() && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

pub(crate) fn unique_strings(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        let v = v.trim();
        if !v.is_empty() && !out.iter().any(|x| x == v) {
            out.push(v.to_string());
        }
    }
    out
}

/// `records` 集合（顶层或 data / result 下一层层查找）。`None` 表示缺失或非法。
pub(crate) fn find_records(data: &Value) -> Option<Vec<Obj>> {
    let m = data.as_object()?;
    if let Some(raw) = m.get("records") {
        let list = raw.as_array()?;
        let mut out = Vec::with_capacity(list.len());
        for item in list {
            out.push(item.as_object()?.clone());
        }
        return Some(out);
    }
    for k in ["data", "result"] {
        if let Some(n) = m.get(k).filter(|v| v.is_object()) {
            if let Some(r) = find_records(n) {
                return Some(r);
            }
        }
    }
    None
}

pub(crate) fn response_has_more(data: &Value) -> bool {
    let Some(m) = data.as_object() else {
        return false;
    };
    if m.get("hasMore").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    for k in ["nextCursor", "cursor"] {
        if let Some(Value::String(s)) = m.get(k) {
            let t = s.trim();
            if !t.is_empty() && !t.starts_with("error-v1:") {
                return true;
            }
        }
    }
    ["data", "result", "pagination", "page"].iter().any(|k| {
        m.get(*k)
            .is_some_and(|n| n.is_object() && response_has_more(n))
    })
}

pub(crate) fn response_cursor(data: &Value) -> String {
    let Some(m) = data.as_object() else {
        return String::new();
    };
    for k in ["nextCursor", "next_cursor", "cursor"] {
        if let Some(Value::String(s)) = m.get(k) {
            let t = s.trim();
            if !t.is_empty() {
                if t.starts_with("error-v1:") {
                    return String::new();
                }
                return t.to_string();
            }
        }
    }
    for k in ["data", "result", "pagination", "page"] {
        if let Some(n) = m.get(k).filter(|v| v.is_object()) {
            let c = response_cursor(n);
            if !c.is_empty() {
                return c;
            }
        }
    }
    String::new()
}

/// 不可续传的保护游标（`error-v1:`）。
pub(crate) fn response_guard_cursor(data: &Value) -> String {
    let Some(m) = data.as_object() else {
        return String::new();
    };
    for k in ["nextCursor", "next_cursor", "cursor"] {
        if let Some(Value::String(s)) = m.get(k) {
            let t = s.trim();
            if t.starts_with("error-v1:") {
                return t.to_string();
            }
        }
    }
    for k in ["data", "result", "pagination", "page"] {
        if let Some(n) = m.get(k).filter(|v| v.is_object()) {
            let g = response_guard_cursor(n);
            if !g.is_empty() {
                return g;
            }
        }
    }
    String::new()
}

pub(crate) fn guard_cursor_error(guard: &str) -> DtError {
    rerr(
        "NON_RESUMABLE_CURSOR",
        format!(
            "query_records 返回不可续传的保护游标（{}）；请丢弃已累计结果，从第一页只读重查",
            guard.chars().take(40).collect::<String>()
        ),
    )
}

pub(crate) fn response_total_count(data: &Value) -> Option<Value> {
    let mut cur = data.as_object()?;
    loop {
        if let Some(t) = cur.get("totalCount") {
            return Some(t.clone());
        }
        cur = cur.get("data")?.as_object()?;
    }
}

/// 服务端审阅过的零命中形状：`{success:true,status:"success",data:{}}`。
pub(crate) fn explicit_empty_record_query(data: &Value) -> bool {
    let Some(m) = data.as_object() else {
        return false;
    };
    if m.get("success") != Some(&Value::Bool(true)) || m.get("status") != Some(&json!("success")) {
        return false;
    }
    match m.get("data") {
        Some(Value::Object(p)) if p.is_empty() => {}
        _ => return false,
    }
    match m.get("error") {
        None | Some(Value::Null) => true,
        Some(Value::Object(e)) => e.is_empty(),
        _ => false,
    }
}

/// 创建回执中的新记录 ID（键名含 created 或为 newRecordIds 的子树）。
pub(crate) fn created_record_ids(data: &Value) -> Vec<String> {
    fn walk(v: &Value, ctx: bool, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                if ctx {
                    let id = record_id(m);
                    if !id.is_empty() && !out.contains(&id) {
                        out.push(id);
                    }
                }
                for (k, c) in m {
                    let l = k.to_lowercase();
                    walk(c, ctx || l.contains("created") || l == "newrecordids", out);
                }
            }
            Value::Array(a) => {
                for c in a {
                    if ctx {
                        if let Value::String(s) = c {
                            let s = s.trim();
                            if !s.is_empty() {
                                if !out.iter().any(|x| x == s) {
                                    out.push(s.to_string());
                                }
                                continue;
                            }
                        }
                    }
                    walk(c, ctx, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(data, false, &mut out);
    out
}

/// 递归查找第一个名为 keys 之一（大小写不敏感）的对象数组（dws `findNamedObjectList`）。
pub(crate) fn find_named_list(v: &Value, names: &[&str]) -> Option<Vec<Obj>> {
    let m = v.as_object()?;
    for (k, c) in m {
        if names.iter().any(|n| n.eq_ignore_ascii_case(k)) {
            let items = c.as_array()?;
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push(it.as_object()?.clone());
            }
            return Some(out);
        }
    }
    for c in m.values() {
        if let Some(found) = find_named_list(c, names) {
            return Some(found);
        }
    }
    None
}

/// 递归查找第一个非空字符串字段（dws `findStringByKeys`）。
pub(crate) fn find_string(v: &Value, keys: &[&str]) -> String {
    match v {
        Value::Object(m) => {
            for (k, c) in m {
                if keys.iter().any(|x| x.eq_ignore_ascii_case(k)) {
                    if let Value::String(s) = c {
                        if !s.trim().is_empty() {
                            return s.trim().to_string();
                        }
                    }
                }
            }
            for c in m.values() {
                let f = find_string(c, keys);
                if !f.is_empty() {
                    return f;
                }
            }
            String::new()
        }
        Value::Array(a) => {
            for c in a {
                let f = find_string(c, keys);
                if !f.is_empty() {
                    return f;
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

/// 整数（JSON 数字且无小数部分）。
pub(crate) fn int64(v: &Value) -> Option<i64> {
    let Value::Number(n) = v else { return None };
    if let Some(i) = n.as_i64() {
        return Some(i);
    }
    let f = n.as_f64()?;
    (f.is_finite() && f.fract() == 0.0 && f.abs() < 9.2e18).then_some(f as i64)
}

/// `data` 信封（dws `parityResponseObject`）。
pub(crate) fn response_object(v: &Value) -> Obj {
    let m = v.as_object().cloned().unwrap_or_default();
    match m.get("data") {
        Some(Value::Object(d)) => d.clone(),
        _ => m,
    }
}

/* ---------------- 复合回执 ---------------- */

/// dws `compositeResult`（`aitable.composite.v1`）。
#[derive(Debug, Clone)]
pub(crate) struct Composite {
    pub operation: String,
    pub status: String,
    pub executed: bool,
    pub retryable: bool,
    pub requested_count: usize,
    pub completed_count: usize,
    pub failed_count: usize,
    pub resolved: Option<Obj>,
    pub plan: Vec<Obj>,
    pub completed_steps: Vec<Obj>,
    pub verification: Option<Obj>,
    pub checkpoint: Obj,
    pub next_command: String,
    pub known_effects: Vec<Value>,
    pub warnings: Vec<String>,
    pub result: Option<Obj>,
}

impl Composite {
    pub fn new(operation: &str) -> Self {
        Composite {
            operation: operation.to_string(),
            status: "success".into(),
            executed: true,
            retryable: false,
            requested_count: 0,
            completed_count: 0,
            failed_count: 0,
            resolved: None,
            plan: Vec::new(),
            completed_steps: Vec::new(),
            verification: None,
            checkpoint: Obj::new(),
            next_command: String::new(),
            known_effects: Vec::new(),
            warnings: Vec::new(),
            result: None,
        }
    }

    pub fn to_value(&self) -> Value {
        let mut m = Obj::new();
        m.insert("contractVersion".into(), json!("aitable.composite.v1"));
        m.insert("operation".into(), json!(self.operation));
        m.insert("status".into(), json!(self.status));
        m.insert("executed".into(), json!(self.executed));
        m.insert("retryable".into(), json!(self.retryable));
        for (k, v) in [
            ("requestedCount", self.requested_count),
            ("completedCount", self.completed_count),
            ("failedCount", self.failed_count),
        ] {
            if v > 0 {
                m.insert(k.into(), json!(v));
            }
        }
        if let Some(r) = self.resolved.as_ref().filter(|r| !r.is_empty()) {
            m.insert("resolved".into(), Value::Object(r.clone()));
        }
        if !self.plan.is_empty() {
            m.insert("plan".into(), json!(self.plan));
        }
        if !self.completed_steps.is_empty() {
            m.insert("completedSteps".into(), json!(self.completed_steps));
        }
        if let Some(v) = self.verification.as_ref().filter(|v| !v.is_empty()) {
            m.insert("verification".into(), Value::Object(v.clone()));
        }
        if !self.checkpoint.is_empty() {
            m.insert("checkpoint".into(), Value::Object(self.checkpoint.clone()));
        }
        if !self.next_command.is_empty() {
            m.insert("nextCommand".into(), json!(self.next_command));
        }
        if !self.known_effects.is_empty() {
            m.insert("knownSideEffects".into(), json!(self.known_effects));
        }
        if !self.warnings.is_empty() {
            m.insert("warnings".into(), json!(self.warnings));
        }
        if let Some(r) = self.result.as_ref().filter(|r| !r.is_empty()) {
            m.insert("result".into(), Value::Object(r.clone()));
        }
        Value::Object(m)
    }

    /// 成功（或 planned / unchanged / recovered）输出。
    pub fn done(&self) -> ApiResult {
        ApiResult {
            ok: true,
            dry_run: self.status == "planned",
            data: Some(self.to_value()),
            tool: tool_name(P, &self.operation),
            ..Default::default()
        }
    }

    /// dws `compositeError`：非零退出，回执放在 `data`。
    pub fn error(mut self, cause: &DtError, retryable: bool) -> ApiResult {
        self.retryable = retryable;
        if self.status == "success" {
            self.status = "unknown".into();
        }
        ApiResult {
            ok: false,
            error: Some(format!(
                "AI Table composite {} ended with status {}: {}",
                self.operation, self.status, cause.message
            )),
            error_code: Some(format!("aitable_composite_{}", self.status)),
            data: Some(self.to_value()),
            tool: tool_name(P, &self.operation),
            ..Default::default()
        }
    }
}

/// 复合步骤（dws `compositeStep`，offset / count 为 0 时省略）。
pub(crate) fn step(
    index: usize,
    name: &str,
    tool: &str,
    status: &str,
    offset: usize,
    count: usize,
) -> Obj {
    let mut m = Obj::new();
    m.insert("index".into(), json!(index));
    m.insert("name".into(), json!(name));
    if !tool.is_empty() {
        m.insert("tool".into(), json!(tool));
    }
    m.insert("status".into(), json!(status));
    if offset > 0 {
        m.insert("offset".into(), json!(offset));
    }
    if count > 0 {
        m.insert("count".into(), json!(count));
    }
    m
}

pub(crate) fn obj(v: Value) -> Obj {
    match v {
        Value::Object(m) => m,
        _ => Obj::new(),
    }
}

/// 可复制的只读恢复命令（dws `aitableRecoveryCommand`）。Windows 下不安全的值换成占位符。
pub(crate) fn recovery_command(argv: &[&str]) -> String {
    let safe = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.,:/=@+%".contains(c))
    };
    let mut out = Vec::with_capacity(argv.len());
    for (i, a) in argv.iter().enumerate() {
        if safe(a) {
            out.push(a.to_string());
        } else if cfg!(windows) {
            let ph = match i.checked_sub(1).map(|p| argv[p]) {
                Some("--query") => "REPLACE_QUERY",
                Some("--base-id") => "REPLACE_BASE_ID",
                Some("--table-id") => "REPLACE_TABLE_ID",
                _ => "REPLACE_VALUE",
            };
            out.push(ph.to_string());
        } else {
            out.push(format!("'{}'", a.replace('\'', "'\\''")));
        }
    }
    out.join(" ")
}

pub(crate) fn write_result_command(base: &str, table: &str, token: &str) -> String {
    recovery_command(&[
        "dws",
        "aitable",
        "+record-write-result",
        "--base-id",
        base,
        "--table-id",
        table,
        "--client-token",
        token,
    ])
}

pub(crate) fn query_ids_command(base: &str, table: &str, ids: &[String]) -> String {
    let joined = ids.join(",");
    recovery_command(&[
        "dws",
        "aitable",
        "+record-query",
        "--base-id",
        base,
        "--table-id",
        table,
        "--record-ids",
        &joined,
    ])
}

/* ---------------- 写入失败分类 ---------------- */

/// 错误正文里的结构化回执（dws 的 MCP 错误 JSON）。
fn error_body(e: &DtError) -> Option<Value> {
    serde_json::from_str::<Value>(e.message.trim())
        .ok()
        .filter(Value::is_object)
}

/// 需要只读对账、禁止重放的写入失败（dws `recordWriteFailure.needsReconciliation` 的结构化部分）。
pub(crate) fn needs_reconciliation(e: &DtError) -> bool {
    let mut codes = vec![e.code.clone().unwrap_or_default()];
    let mut reconcile_tool = String::new();
    let mut outcome = String::new();
    if let Some(b) = error_body(e) {
        let err = b.get("error").cloned().unwrap_or(Value::Null);
        if let Some(c) = err.get("code").and_then(Value::as_str) {
            codes.push(c.to_string());
        }
        let d = err.get("details").cloned().unwrap_or(Value::Null);
        reconcile_tool = d
            .get("reconcileTool")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        outcome = d
            .get("writeOutcome")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
    }
    let dup = codes
        .iter()
        .any(|c| c == "DUPLICATE_CLIENT_TOKEN" || c == "REQUEST_ID_CONFLICT");
    if !dup && (outcome == "NOT_ATTEMPTED" || outcome == "REJECTED") {
        return false;
    }
    dup || reconcile_tool == "get_record_write_result"
        || outcome == "UNKNOWN"
        || codes.iter().any(|c| {
            c == "UPDATE_RECORDS_RESULT_UNKNOWN"
                || c == "ATTACHMENT_WRITE_UNCONFIRMED"
                || c.ends_with("_OUTCOME_UNKNOWN")
        })
}

/// 明确的输入拒绝：本批未被受理，不读回、不重试（dws `isRecordWriteInputRejection`）。
pub(crate) fn input_rejection(e: &DtError) -> bool {
    if needs_reconciliation(e) {
        return false;
    }
    if e.kind == ErrorKind::Validation {
        return true;
    }
    if let Some(b) = error_body(e) {
        let err = b.get("error").cloned().unwrap_or(Value::Null);
        let t = err.get("type").and_then(Value::as_str).unwrap_or_default();
        let retryable = err.get("retryable").and_then(Value::as_bool);
        return (t == "INPUT_ERROR" || t == "USER_ERROR") && retryable == Some(false);
    }
    matches!(e.code.as_deref(), Some("INPUT_ERROR" | "USER_ERROR"))
}

/// 读回尚未一致（可只重试读取）的标记。
pub(crate) fn pending(msg: impl Into<String>) -> DtError {
    rerr("record_readback_pending", msg)
}

pub(crate) fn is_pending(e: &DtError) -> bool {
    e.code.as_deref() == Some("record_readback_pending")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_sorted_and_deduped() {
        let ids = parse_record_ids(&["b".into(), " a ".into(), "b".into(), "".into()]).unwrap();
        assert_eq!(ids, vec!["a", "b"]);
        assert!(parse_record_ids(&[" ".into()]).is_err());
    }

    #[test]
    fn cursor_helpers() {
        let d = json!({"data":{"hasMore":true,"nextCursor":"c2","records":[{"recordId":"r1"}]}});
        assert!(response_has_more(&d));
        assert_eq!(response_cursor(&d), "c2");
        assert_eq!(find_records(&d).unwrap().len(), 1);
        let g = json!({"data":{"nextCursor":"error-v1:x","records":[]}});
        assert!(!response_has_more(&g));
        assert_eq!(response_guard_cursor(&g), "error-v1:x");
        assert!(explicit_empty_record_query(
            &json!({"success":true,"status":"success","data":{}})
        ));
    }

    #[test]
    fn created_ids() {
        let d = json!({"data":{"newRecordIds":["r1","r2"],"other":["x"]}});
        assert_eq!(created_record_ids(&d), vec!["r1", "r2"]);
        let d = json!({"createdRecords":[{"recordId":"r9"}]});
        assert_eq!(created_record_ids(&d), vec!["r9"]);
    }

    #[test]
    fn token() {
        assert!(validate_client_token("123e4567-e89b-42d3-a456-426614174000").is_ok());
        assert!(validate_client_token("abc").is_err());
        assert!(validate_client_token("").is_ok());
    }
}
