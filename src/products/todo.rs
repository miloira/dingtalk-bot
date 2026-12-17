//! dws `todo` 产品（待办）的原生移植。
//!
//! 移植自 dws `internal/helpers/todo.go`（原子命令 `todo task …` / `todo comment …` / `todo tag …`）
//! 与 `internal/shortcut/todo/{todo,lifecycle,common}.go`（快捷命令 `todo +xxx`，带严格响应校验与写后读回）。
//! 每个方法注释第一行标了对应的 dws 命令。
//!
//! 写操作走 [`DingTalkBot::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。

use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{chatmsg, files, DtError, DtResult};
use crate::guards::StrList;

const PRODUCT: &str = "todo";
/// dws `todoListPageSizeMax` / `todoPageSize`
const PAGE_SIZE: u32 = 20;
/// dws `todoMaxPages`
const MAX_PAGES: u32 = 40;

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `todo task create` / `todo task create-sub` 选项。
#[derive(Debug, Clone, Default)]
pub struct TodoTaskCreateOptions {
    /// 待办标题（必填）
    pub title: String,
    /// 执行者 userId 列表（必填，至少一个非空值；单个元素里也可以用逗号分隔）
    pub executors: Vec<String>,
    /// 截止时间：ISO-8601 / `YYYY-MM-DD HH:mm:ss` / 13 位毫秒 / 10 位秒等（无时区按东八区）
    pub due: Option<String>,
    /// 优先级：10 低 / 20 普通 / 30 较高 / 40 紧急（原子命令只要求整数）
    pub priority: Option<i64>,
    /// 循环规则（需先设置 due），如 `DTSTART:20260320T100000Z\nRRULE:FREQ=DAILY;INTERVAL=1`
    pub recurrence: Option<String>,
}

/// `todo task list` 选项。
#[derive(Debug, Clone, Default)]
pub struct TodoTaskListOptions {
    /// 页码（默认 1）
    pub page: Option<u32>,
    /// 获取数量（默认 20）；超过 20 自动分页合并
    pub size: Option<u32>,
    /// true = 已完成，false = 未完成
    pub status: Option<bool>,
    /// 优先级过滤：10 / 20 / 30 / 40
    pub priority: Vec<i64>,
    /// 角色：creator / executor / participant，省略 = executor
    pub role_types: Vec<String>,
    /// 截止时间范围开始（时间格式同 `due`）
    pub plan_finish_date_start: Option<String>,
    /// 截止时间范围结束
    pub plan_finish_date_end: Option<String>,
    /// 查询所有组织的待办（`get_user_todos`），默认只查当前组织
    pub query_all: bool,
}

/// `todo task update` 选项。
#[derive(Debug, Clone, Default)]
pub struct TodoTaskUpdateOptions {
    /// 新标题（空串视为不改）
    pub title: Option<String>,
    /// 截止时间（时间格式同 `due`）
    pub due: Option<String>,
    /// 优先级：10 / 20 / 30 / 40
    pub priority: Option<i64>,
    /// 完成状态
    pub done: Option<bool>,
}

/// `todo task add-reminder` 选项。
#[derive(Debug, Clone, Default)]
pub struct TodoAddReminderOptions {
    /// 提醒基准：`dueTime` | `customTime`（必填）
    pub base_time: String,
    /// 相对截止时间的偏移量（整数，base_time=dueTime 时必填）
    pub due_date_offset: Option<i64>,
    /// 自定义提醒时间（base_time=customTime 时必填，时间格式同 `due`）
    pub reminder_time_stamp: Option<String>,
}

/// `todo +get-my-tasks` 选项。
#[derive(Debug, Clone, Default)]
pub struct TodoGetMyTasksOptions {
    /// 页码，> 0（默认 1）
    pub page: Option<u32>,
    /// 每页数量 1-20（默认 20）
    pub size: Option<u32>,
    /// true = 已完成，false = 未完成
    pub status: Option<bool>,
    /// 优先级过滤，只接受 10 / 20 / 30 / 40
    pub priority: Vec<i64>,
    /// 角色：creator / executor / participant，省略 = executor
    pub role_types: Vec<String>,
    /// 截止时间范围开始（Unix 毫秒）
    pub plan_finish_start: Option<i64>,
    /// 截止时间范围结束（Unix 毫秒）
    pub plan_finish_end: Option<i64>,
    /// 遍历全部分页
    pub all: bool,
    /// all 的最大页数 1-40（默认 40）；只能和 all 一起用
    pub max_pages: Option<u32>,
}

/// `todo +create` / `todo +update` 的字段。
#[derive(Debug, Clone, Default)]
pub struct TodoWriteOptions {
    /// 标题（+create 必填）
    pub title: Option<String>,
    /// 执行人 userId（+create 必填，+update 忽略）
    pub executors: Vec<String>,
    /// 截止时间，严格 RFC3339（如 `2026-03-10T18:00:00+08:00`）
    pub due: Option<String>,
    /// 优先级，只接受 10 / 20 / 30 / 40
    pub priority: Option<i64>,
}

/// `todo +reminder` 选项。`clear` 与 `base_time` 必须且只能选一个。
#[derive(Debug, Clone, Default)]
pub struct TodoReminderOptions {
    /// 清除全部提醒规则
    pub clear: bool,
    /// 提醒基准：`dueTime` | `customTime`
    pub base_time: Option<String>,
    /// 相对截止时间的分钟偏移（base_time=dueTime 时必填）
    pub due_date_offset: Option<i64>,
    /// customTime 的提醒时间，严格 RFC3339（base_time=customTime 时必填）
    pub at: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 工具函数                                                            */
/* ------------------------------------------------------------------ */

fn tool_name(tool: &str) -> String {
    format!("{PRODUCT}/{tool}")
}

fn ok_at(tool: &str, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(data),
        tool: Some(tool_name(tool)),
        ..Default::default()
    }
}

fn fail_at(tool: &str, e: DtError) -> ApiResult {
    ApiResult {
        tool: Some(tool_name(tool)),
        ..ApiResult::err(&e)
    }
}

/// 写已经提交后才发现的问题：保留 tool / arguments / data，改成失败。
fn after_write_fail(mut r: ApiResult, e: DtError) -> ApiResult {
    r.ok = false;
    r.error = Some(e.message.clone());
    r.error_code = e.code;
    r
}

fn required(v: &str, name: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(DtError::validation(format!("{name} 不能为空")))
    } else {
        Ok(t.to_string())
    }
}

/// dws `parseExecutorIds`：逗号拆分、去空白、丢空值（保持顺序，不去重）。
fn parse_ids(v: Vec<String>) -> Vec<String> {
    v.iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// dws `parseRequiredTodoIDs`。
fn required_ids(v: Vec<String>, flag: &str) -> DtResult<Vec<String>> {
    let ids = parse_ids(v);
    if ids.is_empty() {
        return Err(
            DtError::validation(format!("--{flag} 至少需要一个非空 userId"))
                .with_code(format!("invalid_{}", flag.replace('-', "_"))),
        );
    }
    Ok(ids)
}

/// dws `cmdutil.ParseISOTimeToMillis`：13 位毫秒 / 10 位秒 / 多种布局（无时区按 Asia/Shanghai）。
fn parse_flex_millis(flag: &str, value: &str) -> DtResult<i64> {
    use chrono::{NaiveDate, NaiveDateTime, TimeZone};
    let v = value.trim().trim_matches(|c| c == '"' || c == '\'');
    if v.is_empty() {
        return Err(DtError::validation(format!(
            "--{flag} 不能为空（示例: 2026-03-10T14:00:00+08:00）"
        )));
    }
    if v.bytes().all(|b| b.is_ascii_digit()) {
        match v.len() {
            13 => {
                if let Ok(ms) = v.parse::<i64>() {
                    return Ok(ms);
                }
            }
            10 => {
                if let Ok(s) = v.parse::<i64>() {
                    return Ok(s * 1000);
                }
            }
            _ => {}
        }
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(v) {
        return Ok(t.timestamp_millis());
    }
    let tz = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
    let local = |n: NaiveDateTime| {
        tz.from_local_datetime(&n)
            .single()
            .map(|t| t.timestamp_millis())
    };
    // Go 布局 "2006-01-02T15:04:05Z" 里的 Z 是字面量，按东八区解析
    for layout in [
        "%Y-%m-%dT%H:%M:%SZ",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
    ] {
        if let Some(ms) = NaiveDateTime::parse_from_str(v, layout)
            .ok()
            .and_then(local)
        {
            return Ok(ms);
        }
    }
    for layout in ["%Y-%m-%d", "%Y/%m/%d", "%Y%m%d"] {
        if let Some(ms) = NaiveDate::parse_from_str(v, layout)
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .and_then(local)
        {
            return Ok(ms);
        }
    }
    Err(DtError::validation(format!(
        "--{flag} 时间格式无效: {v:?}（示例: 2026-03-10T14:00:00+08:00）"
    )))
}

/// 快捷命令的 `parseTodoMillis`：只接受 RFC3339。
fn parse_rfc3339_millis(flag: &str, value: &str) -> DtResult<i64> {
    chrono::DateTime::parse_from_rfc3339(value.trim())
        .map(|t| t.timestamp_millis())
        .map_err(|_| DtError::validation(format!("--{flag} 必须是 ISO8601 时间")))
}

fn valid_priority(p: i64) -> bool {
    matches!(p, 10 | 20 | 30 | 40)
}

fn validate_roles(roles: &[String]) -> bool {
    roles
        .iter()
        .all(|r| matches!(r.as_str(), "creator" | "executor" | "participant"))
}

/// Go `url.QueryEscape`。
fn query_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// 字符串参数可能是 JSON 文本（CLI 形态），其余原样。
fn json_arg(v: Value, flag: &str) -> DtResult<Value> {
    match v {
        Value::String(s) => serde_json::from_str(s.trim())
            .map_err(|e| DtError::validation(format!("--{flag} 必须是合法的 JSON 数组: {e}"))),
        other => Ok(other),
    }
}

/// dws `parseTodoReminderRules`。
fn parse_reminder_rules(raw: Value) -> DtResult<Vec<Value>> {
    let bad = |m: String| DtError::validation(m).with_code("invalid_reminder_rules");
    let raw = match raw {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Err(bad(
                    "显式传入的 --reminder-rules 不能为空；清除提醒请省略该参数或传 []".into(),
                ));
            }
            serde_json::from_str(t)
                .map_err(|_| bad("--reminder-rules 必须是合法 JSON 数组".into()))?
        }
        v => v,
    };
    let rules = match raw {
        Value::Null => {
            return Err(bad(
                "--reminder-rules 不能是 null；清除提醒请省略该参数或传 []".into(),
            ))
        }
        Value::Array(a) => a,
        _ => return Err(bad("--reminder-rules 必须是由对象组成的 JSON 数组".into())),
    };
    let mut out = Vec::with_capacity(rules.len());
    for (i, rule) in rules.into_iter().enumerate() {
        let pos = i + 1;
        let Value::Object(mut rule) = rule else {
            if rule.is_null() {
                return Err(bad(format!("--reminder-rules 第 {pos} 条必须是对象")));
            }
            return Err(bad("--reminder-rules 必须是由对象组成的 JSON 数组".into()));
        };
        let base = rule
            .get("baseTime")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if base.is_empty() {
            return Err(bad(format!(
                "--reminder-rules 第 {pos} 条缺少字符串 baseTime"
            )));
        }
        rule.insert("baseTime".into(), json!(base));
        match base.as_str() {
            "dueTime" => {
                let Some(n) = rule
                    .get("dueDateOffset")
                    .and_then(|v| v.as_number())
                    .cloned()
                else {
                    return Err(bad(format!(
                        "--reminder-rules 第 {pos} 条在 baseTime=dueTime 时必须提供整数 dueDateOffset"
                    )));
                };
                let Some(n) = n.as_i64() else {
                    return Err(bad(format!(
                        "--reminder-rules 第 {pos} 条的 dueDateOffset 必须是整数"
                    )));
                };
                rule.insert("dueDateOffset".into(), json!(n));
            }
            "customTime" => {
                let ts = rule
                    .get("reminderTimeStamp")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                if ts.is_empty() {
                    return Err(bad(format!(
                        "--reminder-rules 第 {pos} 条在 baseTime=customTime 时必须提供 ISO8601 字符串 reminderTimeStamp"
                    )));
                }
                let ms = parse_flex_millis("reminderTimeStamp", &ts).map_err(|_| {
                    bad(format!(
                        "--reminder-rules 第 {pos} 条的 reminderTimeStamp 无效"
                    ))
                })?;
                rule.insert("reminderTimeStamp".into(), json!(ms));
            }
            _ => {
                return Err(bad(format!(
                    "--reminder-rules 第 {pos} 条的 baseTime 必须是 dueTime 或 customTime"
                )))
            }
        }
        out.push(Value::Object(rule));
    }
    Ok(out)
}

/* ---------------- 快捷命令的严格响应校验（common.go） ---------------- */

/// dws `todoResponseError`：错误码 = reason。
fn resp_err(op: &str, reason: &str, msg: &str) -> DtError {
    DtError::api(format!("{op}: {msg}")).with_code(reason)
}

/// dws `todoWriteVerificationError`：写已提交但读回失败。
fn verify_err(op: &str, cause: DtError) -> DtError {
    let reason = cause
        .code
        .clone()
        .filter(|c| !c.trim().is_empty())
        .unwrap_or_else(|| "write_verification_failed".into());
    let msg = format!(
        "{op}: 写操作已提交，但读回核验失败；请先查询对账，禁止直接重试（{}）",
        cause.message
    );
    let e = if cause.is_auth() {
        DtError::auth(msg)
    } else {
        DtError::api(msg)
    };
    e.with_code(reason)
}

fn is_empty_response(data: &Value) -> bool {
    match data {
        Value::Object(m) => m.is_empty(),
        _ => true,
    }
}

/// dws `requireTodoResponse`。
fn require_response(data: &Value, op: &str) -> DtResult<()> {
    if is_empty_response(data) {
        return Err(resp_err(
            op,
            "empty_tool_response",
            "服务返回空响应，无法证明请求成功",
        ));
    }
    if let Some(raw) = data.get("success") {
        match raw.as_bool() {
            None => {
                return Err(resp_err(
                    op,
                    "malformed_success",
                    "响应 success 字段不是布尔值",
                ))
            }
            Some(false) => {
                return Err(resp_err(op, "remote_failure", "服务明确返回 success=false"))
            }
            Some(true) => {}
        }
    }
    Ok(())
}

/// dws `requireTodoWriteReceipt`：必须有明确的 success=true。
fn require_write_receipt(data: &Value, op: &str) -> DtResult<()> {
    if is_empty_response(data) {
        return Err(resp_err(
            op,
            "empty_tool_response",
            "写响应为空，远端效果未知",
        ));
    }
    match data.get("success") {
        None => Err(resp_err(
            op,
            "missing_success_receipt",
            "写响应没有明确的 success=true 回执",
        )),
        Some(v) => match v.as_bool() {
            None => Err(resp_err(
                op,
                "malformed_success",
                "写响应 success 字段不是布尔值",
            )),
            Some(false) => Err(resp_err(op, "remote_failure", "服务明确返回 success=false")),
            Some(true) => Ok(()),
        },
    }
}

/// dws `findTodoCollection`。
fn find_collection(
    m: &Map<String, Value>,
    keys: &[&str],
    depth: u8,
) -> Result<Option<Vec<Value>>, String> {
    if depth > 4 {
        return Ok(None);
    }
    for k in keys {
        if let Some(raw) = m.get(*k) {
            return match raw.as_array() {
                Some(a) => Ok(Some(a.clone())),
                None => Err(format!("{k} 容器不是数组")),
            };
        }
    }
    for k in ["result", "data"] {
        let Some(raw) = m.get(k) else { continue };
        if let Some(a) = raw.as_array() {
            return Ok(Some(a.clone()));
        }
        let Some(child) = raw.as_object() else {
            return Err(format!("{k} 包装层既不是对象也不是数组"));
        };
        if let Some(found) = find_collection(child, keys, depth + 1)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// dws `requireTodoCollection`。
fn require_collection(data: &Value, op: &str, keys: &[&str]) -> DtResult<Vec<Map<String, Value>>> {
    require_response(data, op)?;
    let m = data.as_object().cloned().unwrap_or_default();
    let raw = match find_collection(&m, keys, 0) {
        Err(e) => return Err(resp_err(op, "malformed_collection", &e)),
        Ok(None) => return Err(resp_err(op, "missing_collection", "响应缺少预期列表容器")),
        Ok(Some(a)) => a,
    };
    raw.into_iter()
        .enumerate()
        .map(|(i, it)| match it {
            Value::Object(o) => Ok(o),
            _ => Err(resp_err(
                op,
                "malformed_item",
                &format!("列表第 {i} 项不是对象"),
            )),
        })
        .collect()
}

/// dws `findTodoHasMore`。
fn has_more_at(m: &Map<String, Value>, depth: u8) -> DtResult<bool> {
    let missing = || {
        resp_err(
            "todo/pagination",
            "missing_has_more",
            "响应缺少 hasMore，无法证明分页已完成",
        )
    };
    if depth > 4 {
        return Err(missing());
    }
    if let Some(raw) = m.get("hasMore") {
        return raw.as_bool().ok_or_else(|| {
            resp_err(
                "todo/pagination",
                "malformed_has_more",
                "响应 hasMore 字段不是布尔值",
            )
        });
    }
    for k in ["result", "data"] {
        if let Some(raw) = m.get(k) {
            let Some(child) = raw.as_object() else {
                return Err(resp_err(
                    "todo/pagination",
                    "malformed_wrapper",
                    &format!("{k} 包装层不是对象"),
                ));
            };
            return has_more_at(child, depth + 1);
        }
    }
    Err(missing())
}

fn has_more(data: &Value) -> DtResult<bool> {
    has_more_at(&data.as_object().cloned().unwrap_or_default(), 0)
}

/// dws `todoStableString`。
fn stable_string(m: &Map<String, Value>, keys: &[&str]) -> String {
    for k in keys {
        match m.get(*k) {
            Some(Value::String(s)) if !s.trim().is_empty() => return s.trim().to_string(),
            Some(Value::Number(n)) => {
                if let Some(i) = n.as_i64() {
                    return i.to_string();
                }
                if let Some(u) = n.as_u64() {
                    return u.to_string();
                }
                if let Some(f) = n.as_f64().filter(|f| f.fract() == 0.0 && f.is_finite()) {
                    return (f as i64).to_string();
                }
            }
            _ => {}
        }
    }
    String::new()
}

/// dws `findTodoStableString`（创建响应里的 taskId）。
fn find_stable_string(m: &Map<String, Value>, keys: &[&str], depth: u8) -> String {
    if depth > 5 {
        return String::new();
    }
    let v = stable_string(m, keys);
    if !v.is_empty() {
        return v;
    }
    for k in ["result", "data", "todoDetailModel", "todo", "task"] {
        if let Some(child) = m.get(k).and_then(Value::as_object) {
            let v = find_stable_string(child, keys, depth + 1);
            if !v.is_empty() {
                return v;
            }
        }
    }
    String::new()
}

fn created_task_id(data: &Value) -> String {
    data.as_object()
        .map(|m| find_stable_string(m, &["taskId", "todoId", "id"], 0))
        .unwrap_or_default()
}

/// dws `findTodoObject`。
fn find_object(
    m: &Map<String, Value>,
    keys: &[&str],
    depth: u8,
) -> Result<Option<Map<String, Value>>, String> {
    if depth > 4 {
        return Ok(None);
    }
    for k in keys {
        if let Some(raw) = m.get(*k) {
            return match raw.as_object() {
                Some(o) => Ok(Some(o.clone())),
                None => Err(format!("{k} 容器不是对象")),
            };
        }
    }
    for k in ["result", "data"] {
        let Some(raw) = m.get(k) else { continue };
        let Some(child) = raw.as_object() else {
            return Err(format!("{k} 包装层不是对象"));
        };
        if let Some(o) = find_object(child, keys, depth + 1)? {
            return Ok(Some(o));
        }
    }
    Ok(None)
}

const ID_KEYS: &[&str] = &["taskId", "todoId", "id"];

/// dws `requireTodoDetail`。
fn require_detail(data: &Value, op: &str, expected: &str) -> DtResult<Map<String, Value>> {
    require_response(data, op)?;
    let m = data.as_object().cloned().unwrap_or_default();
    let mut detail = find_object(&m, &["todoDetailModel", "todo", "task"], 0)
        .map_err(|e| resp_err(op, "malformed_detail", &e))?;
    if detail.is_none() {
        if let Some(r) = m
            .get("result")
            .and_then(Value::as_object)
            .filter(|r| !stable_string(r, ID_KEYS).is_empty())
        {
            detail = Some(r.clone());
        } else if !stable_string(&m, ID_KEYS).is_empty() {
            detail = Some(m.clone());
        }
    }
    let detail = match detail {
        Some(d) if !d.is_empty() => d,
        _ => return Err(resp_err(op, "missing_detail", "响应缺少有效待办详情对象")),
    };
    let actual = stable_string(&detail, ID_KEYS);
    if actual.is_empty() {
        return Err(resp_err(op, "missing_stable_id", "待办详情缺少稳定 taskId"));
    }
    if !expected.is_empty() && actual != expected {
        return Err(resp_err(
            op,
            "identity_mismatch",
            "读回的 taskId 与请求不一致",
        ));
    }
    Ok(detail)
}

/// 从候选键里取第一个存在的值写到 `name`。
fn pick(row: &mut Map<String, Value>, m: &Map<String, Value>, name: &str, keys: &[&str]) {
    if let Some(v) = keys.iter().find_map(|k| m.get(*k)) {
        row.insert(name.into(), v.clone());
    }
}

/// dws `getMyTasksProjectStrict`。
fn project_todo_cards(data: &Value) -> DtResult<Vec<Map<String, Value>>> {
    let op = "todo/get_user_todos_in_current_org";
    let raw = require_collection(data, op, &["todoCards"])?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, m) in raw.iter().enumerate() {
        let id = stable_string(m, ID_KEYS);
        if id.is_empty() {
            return Err(resp_err(
                op,
                "missing_stable_id",
                &format!("待办列表第 {i} 项缺少稳定 taskId"),
            ));
        }
        let mut row = Map::new();
        row.insert("taskId".into(), json!(id));
        for k in [
            "subject",
            "dueTime",
            "priority",
            "finalStatusStage",
            "creatorId",
        ] {
            if let Some(v) = m.get(k) {
                row.insert(k.into(), v.clone());
            }
        }
        out.push(row);
    }
    Ok(out)
}

/// dws `listSubProjectStrict`。
fn project_sub_tasks(data: &Value) -> DtResult<Vec<Value>> {
    let op = "todo/list_sub_tasks";
    let raw = require_collection(data, op, &["list", "items", "subTasks", "subTaskList"])?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, m) in raw.iter().enumerate() {
        let id = stable_string(m, &["taskId", "id", "subTaskId"]);
        if id.is_empty() {
            return Err(resp_err(
                op,
                "missing_stable_id",
                &format!("子待办列表第 {i} 项缺少稳定 taskId"),
            ));
        }
        let mut row = Map::new();
        row.insert("taskId".into(), json!(id));
        pick(
            &mut row,
            m,
            "subject",
            &["subject", "title", "name", "content"],
        );
        pick(&mut row, m, "dueTime", &["dueTime", "dueDate", "deadline"]);
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// dws `listAttachmentProjectStrict`。
fn project_attachments(data: &Value) -> DtResult<Vec<Value>> {
    let op = "todo/list_todo_attachment";
    let raw = require_collection(
        data,
        op,
        &["list", "items", "attachments", "attachmentList"],
    )?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, m) in raw.iter().enumerate() {
        let id = stable_string(m, &["attachmentId", "id", "fileId", "dentryId"]);
        if id.is_empty() {
            return Err(resp_err(
                op,
                "missing_stable_id",
                &format!("附件列表第 {i} 项缺少稳定 ID"),
            ));
        }
        let mut row = Map::new();
        row.insert("attachmentId".into(), json!(id));
        pick(&mut row, m, "fileName", &["fileName", "name"]);
        pick(&mut row, m, "fileSize", &["fileSize", "size"]);
        pick(&mut row, m, "fileType", &["fileType", "type"]);
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// dws `listCommentProjectStrict`。
fn project_comments(data: &Value) -> DtResult<Vec<Map<String, Value>>> {
    let op = "todo/list_todo_comment";
    let raw = require_collection(data, op, &["list", "items", "comments", "commentList"])?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, m) in raw.iter().enumerate() {
        let id = stable_string(m, &["commentId", "id"]);
        if id.is_empty() {
            return Err(resp_err(
                op,
                "missing_stable_id",
                &format!("评论列表第 {i} 项缺少稳定 commentId"),
            ));
        }
        let mut row = Map::new();
        row.insert("commentId".into(), json!(id));
        pick(&mut row, m, "content", &["content", "text"]);
        pick(&mut row, m, "creatorId", &["creatorId", "userId"]);
        pick(&mut row, m, "createTime", &["createTime", "createdTime"]);
        out.push(row);
    }
    Ok(out)
}

/// dws `todoExactInteger`。
fn exact_integer(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && f.fract() == 0.0)
                .map(|f| f as i64)
        }),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// dws `todoUpdateFieldMatches`。
fn update_field_matches(key: &str, actual: Option<&Value>, expected: &Value) -> bool {
    match key {
        "dueTime" | "priority" => match (exact_integer(actual), exact_integer(Some(expected))) {
            (Some(a), Some(e)) => a == e,
            _ => false,
        },
        "subject" => {
            matches!((actual, expected), (Some(Value::String(a)), Value::String(e)) if a == e)
        }
        _ => false,
    }
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl DingTalkBot {
    async fn todo_call(&self, tool: &str, args: Value) -> DtResult<Value> {
        self.caller().call(PRODUCT, tool, args).await
    }

    /// dws `readTodoDetail`：`get_todo_detail` + 严格详情校验。
    async fn todo_read_detail(&self, task_id: &str) -> DtResult<Map<String, Value>> {
        let data = self
            .todo_call("get_todo_detail", json!({ "taskId": task_id }))
            .await?;
        require_detail(&data, "todo/get_todo_detail", task_id)
    }

    /// dws `ensureTodoTaskExists`：result.todoDetailModel.taskId 必须与请求一致。
    async fn todo_ensure_exists(&self, task_id: &str) -> DtResult<()> {
        let body = self
            .todo_call("get_todo_detail", json!({ "taskId": task_id }))
            .await
            .map_err(|e| {
                DtError::api(format!(
                    "待办任务 {task_id:?} 不存在或不可访问: {}",
                    e.message
                ))
            })?;
        let Some(result) = body.get("result").and_then(Value::as_object) else {
            return Err(DtError::api(format!(
                "待办任务 {task_id:?} 不存在或详情响应缺少 result"
            )));
        };
        let Some(detail) = result.get("todoDetailModel").and_then(Value::as_object) else {
            return Err(DtError::api(format!(
                "待办任务 {task_id:?} 不存在或详情响应缺少 todoDetailModel"
            )));
        };
        let got = detail
            .get("taskId")
            .map(chatmsg::scalar_string)
            .unwrap_or_default();
        if got.is_empty() || got != task_id {
            return Err(DtError::api(format!(
                "待办任务 {task_id:?} 不存在或详情响应中的 taskId 不匹配"
            )));
        }
        Ok(())
    }

    async fn todo_write(
        &self,
        label: &str,
        to: Value,
        input: Option<&str>,
        tool: &str,
        args: DtResult<Value>,
    ) -> ApiResult {
        let mut meta = WriteMeta::new(label).to(to);
        if let Some(i) = input {
            meta = meta.input(i);
        }
        self.write(meta, PRODUCT, tool, args).await
    }

    /* ---------------- todo task（原子命令） ---------------- */

    /// 创建待办（dws `todo task create`，`create_personal_todo`）。写操作。
    pub async fn todo_task_create(&self, o: TodoTaskCreateOptions) -> ApiResult {
        let title = o.title.clone();
        let args = create_vo(o, None);
        self.todo_write(
            "创建待办",
            json!({ "title": title }),
            Some(&title),
            "create_personal_todo",
            args,
        )
        .await
    }

    /// 创建子待办（dws `todo task create-sub`，`create_personal_sub_todo`）。`parent_id` 必须是纯数字。写操作。
    pub async fn todo_task_create_sub(
        &self,
        parent_id: &str,
        o: TodoTaskCreateOptions,
    ) -> ApiResult {
        let title = o.title.clone();
        let args = create_vo(o, Some(parent_id));
        self.todo_write(
            "创建子待办",
            json!({ "parentId": parent_id, "title": title }),
            Some(&title),
            "create_personal_sub_todo",
            args,
        )
        .await
    }

    /// 查询待办列表（dws `todo task list`，`get_user_todos_in_current_org` / `query_all` 时 `get_user_todos`）。
    /// size > 20 时从 page 开始按 20 条一页自动翻页，合并成 `{"result":{"todoCards":[...]}}`。
    pub async fn todo_task_list(&self, o: TodoTaskListOptions) -> ApiResult {
        let tool = if o.query_all {
            "get_user_todos"
        } else {
            "get_user_todos_in_current_org"
        };
        let page = o.page.unwrap_or(1);
        let size = o.size.filter(|s| *s >= 1).unwrap_or(PAGE_SIZE);
        let base = match list_task_args(&o) {
            Ok(b) => b,
            Err(e) => return fail_at(tool, e),
        };
        if size <= PAGE_SIZE {
            let mut a = Map::new();
            a.insert("pageNum".into(), json!(page.to_string()));
            a.insert("pageSize".into(), json!(size.to_string()));
            a.extend(base);
            return self.read(PRODUCT, tool, Value::Object(a)).await;
        }
        // todoListAutoPage
        let want = size as usize;
        let mut merged: Vec<Value> = Vec::new();
        let mut page_num = page.max(1);
        let mut prev_page: Option<Vec<Value>> = None;
        while merged.len() < want {
            let mut a = Map::new();
            a.insert("pageNum".into(), json!(page_num.to_string()));
            a.insert("pageSize".into(), json!(PAGE_SIZE.to_string()));
            a.extend(base.clone());
            let text = match self.todo_call(tool, Value::Object(a)).await {
                Ok(v) => v,
                Err(e) => return fail_at(tool, e),
            };
            let cards = text
                .get("result")
                .and_then(|r| r.get("todoCards"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            // 服务端忽略 pageNum、反复返回同一页时停止，避免结果被重复卡片填满
            if cards.is_empty() || prev_page.as_ref() == Some(&cards) {
                break;
            }
            prev_page = Some(cards.clone());
            let n = cards.len();
            for c in cards {
                merged.push(c);
                if merged.len() >= want {
                    break;
                }
            }
            if n < PAGE_SIZE as usize {
                break;
            }
            let Some(next) = page_num.checked_add(1) else {
                break;
            };
            page_num = next;
        }
        ok_at(tool, json!({ "result": { "todoCards": merged } }))
    }

    /// 查询子待办列表（dws `todo task list-sub`，`list_sub_tasks`）。原始响应。
    pub async fn todo_task_list_sub(&self, task_id: &str) -> ApiResult {
        let tool = "list_sub_tasks";
        let id = match required(task_id, "task_id") {
            Ok(v) => v,
            Err(e) => return fail_at(tool, e),
        };
        self.read(
            PRODUCT,
            tool,
            json!({ "todoSubTaskListRequest": { "taskId": id } }),
        )
        .await
    }

    /// 修改待办（dws `todo task update`，`update_todo_task`）。只发送给了的字段。写操作。
    pub async fn todo_task_update(&self, task_id: &str, o: TodoTaskUpdateOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut inner = Map::new();
            inner.insert("taskId".into(), json!(required(task_id, "task_id")?));
            if let Some(t) = o.title.as_deref().filter(|t| !t.is_empty()) {
                inner.insert("subject".into(), json!(t));
            }
            if let Some(d) = o.due.as_deref().filter(|d| !d.is_empty()) {
                inner.insert("dueTime".into(), json!(parse_flex_millis("due", d)?));
            }
            if let Some(p) = o.priority {
                inner.insert("priority".into(), json!(p));
            }
            if let Some(d) = o.done {
                inner.insert("isDone".into(), json!(d));
            }
            Ok(json!({ "TodoUpdateRequest": inner }))
        })();
        self.todo_write(
            "修改待办",
            json!({ "taskId": task_id }),
            o.title.as_deref(),
            "update_todo_task",
            args,
        )
        .await
    }

    /// 修改执行者的待办完成状态（dws `todo task done`，`update_todo_done_status`）。
    /// 非 dry_run 时先用 `get_todo_detail` 确认待办存在。写操作。
    pub async fn todo_task_done(&self, task_id: &str, status: bool) -> ApiResult {
        let tool = "update_todo_done_status";
        let id = match required(task_id, "task_id") {
            Ok(v) => v,
            Err(e) => return fail_at(tool, e),
        };
        if !self.options().dry_run {
            if let Err(e) = self.todo_ensure_exists(&id).await {
                return self
                    .todo_write(
                        "修改待办完成状态",
                        json!({ "taskId": id }),
                        None,
                        tool,
                        Err(e),
                    )
                    .await;
            }
        }
        self.todo_write(
            "修改待办完成状态",
            json!({ "taskId": id }),
            None,
            tool,
            Ok(json!({ "taskId": id, "isDone": status.to_string() })),
        )
        .await
    }

    /// 待办详情（dws `todo task get`，`get_todo_detail`）。原始响应；
    /// `result.todoDetailModel.detailUrl.appUrl / pcUrl` 改写成 `dingtalk://` 侧边栏链接。
    pub async fn todo_task_get(&self, task_id: &str) -> ApiResult {
        let tool = "get_todo_detail";
        let id = match required(task_id, "task_id") {
            Ok(v) => v,
            Err(e) => return fail_at(tool, e),
        };
        let mut r = self.read(PRODUCT, tool, json!({ "taskId": id })).await;
        if let Some(Value::Object(du)) = r
            .data
            .as_mut()
            .and_then(|d| d.pointer_mut("/result/todoDetailModel/detailUrl"))
        {
            const PREFIX: &str = "dingtalk://dingtalkclient/page/link?pc_slide=true&url=";
            for k in ["appUrl", "pcUrl"] {
                if let Some(Value::String(u)) = du.get(k) {
                    if !u.is_empty() {
                        let v = format!("{PREFIX}{}", query_escape(u));
                        du.insert(k.into(), json!(v));
                    }
                }
            }
        }
        r
    }

    /// 删除待办（dws `todo task delete`，`delete_todo`）。不可逆，写操作。
    pub async fn todo_task_delete(&self, task_id: &str) -> ApiResult {
        let args = required(task_id, "task_id").map(|id| json!({ "taskId": id }));
        self.todo_write(
            "删除待办",
            json!({ "taskId": task_id }),
            None,
            "delete_todo",
            args,
        )
        .await
    }

    /// 添加待办执行人（dws `todo task add-executor`，`add_task_executors`）。写操作。
    pub async fn todo_task_add_executor(
        &self,
        task_id: &str,
        executors: impl StrList,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            let ids = required_ids(executors.into_vec(), "executors")?;
            Ok(json!({ "todoExecutorsAddRequest": { "taskId": id, "executorIds": ids } }))
        })();
        self.todo_write(
            "添加待办执行人",
            json!({ "taskId": task_id }),
            None,
            "add_task_executors",
            args,
        )
        .await
    }

    /// 移除待办执行人（dws `todo task remove-executor`，`remove_task_executors`）。写操作。
    pub async fn todo_task_remove_executor(
        &self,
        task_id: &str,
        executors: impl StrList,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            let ids = required_ids(executors.into_vec(), "executors")?;
            Ok(json!({ "todoExecutorsRemoveRequest": { "taskId": id, "executorIds": ids } }))
        })();
        self.todo_write(
            "移除待办执行人",
            json!({ "taskId": task_id }),
            None,
            "remove_task_executors",
            args,
        )
        .await
    }

    /// 添加待办参与人（dws `todo task add-participant`，`add_task_participants`）。写操作。
    pub async fn todo_task_add_participant(
        &self,
        task_id: &str,
        participants: impl StrList,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            let ids = required_ids(participants.into_vec(), "participants")?;
            Ok(json!({ "todoParticipantsAddRequest": { "taskId": id, "participantIds": ids } }))
        })();
        self.todo_write(
            "添加待办参与人",
            json!({ "taskId": task_id }),
            None,
            "add_task_participants",
            args,
        )
        .await
    }

    /// 移除待办参与人（dws `todo task remove-participant`，`remove_task_participants`）。写操作。
    pub async fn todo_task_remove_participant(
        &self,
        task_id: &str,
        participants: impl StrList,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            let ids = required_ids(participants.into_vec(), "participants")?;
            Ok(json!({ "todoParticipantsRemoveRequest": { "taskId": id, "participantIds": ids } }))
        })();
        self.todo_write(
            "移除待办参与人",
            json!({ "taskId": task_id }),
            None,
            "remove_task_participants",
            args,
        )
        .await
    }

    /// 添加待办提醒（dws `todo task add-reminder`，`add_todo_reminder`）。
    /// 上游没有提醒读接口，成功只代表写入回执。写操作。
    pub async fn todo_task_add_reminder(
        &self,
        task_id: &str,
        o: TodoAddReminderOptions,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            let base = required(&o.base_time, "base_time")?;
            let (mut offset, mut stamp) = (Value::Null, Value::Null);
            match base.as_str() {
                "dueTime" => {
                    let Some(n) = o.due_date_offset else {
                        return Err(DtError::validation(
                            "--due-date-offset is required when --base-time=dueTime",
                        ));
                    };
                    offset = json!(n.to_string());
                }
                "customTime" => {
                    let v = o.reminder_time_stamp.as_deref().unwrap_or("").trim();
                    if v.is_empty() {
                        return Err(DtError::validation(
                            "--reminder-time-stamp is required when --base-time=customTime",
                        ));
                    }
                    stamp = json!(parse_flex_millis("reminder-time-stamp", v)?);
                }
                other => {
                    return Err(DtError::validation(format!(
                        "--base-time must be one of dueTime or customTime, got {other:?}"
                    )))
                }
            }
            Ok(json!({ "todoReminderAddRequest": {
                "taskId": id, "baseTime": base, "dueDateOffset": offset, "reminderTimeStamp": stamp
            } }))
        })();
        self.todo_write(
            "添加待办提醒",
            json!({ "taskId": task_id }),
            None,
            "add_todo_reminder",
            args,
        )
        .await
    }

    /// 重置待办提醒（dws `todo task reset-reminder`，`reset_todo_reminder`）。
    /// `reminder_rules` 省略 = 清除（发送 null）；给了必须是对象数组（也可传 JSON 文本），
    /// 每条按 baseTime 提供整数 dueDateOffset 或 ISO8601 reminderTimeStamp（会转成毫秒）。写操作。
    pub async fn todo_task_reset_reminder(
        &self,
        task_id: &str,
        reminder_rules: Option<Value>,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            let rules = match reminder_rules {
                None => Value::Null,
                Some(v) => Value::Array(parse_reminder_rules(v)?),
            };
            Ok(json!({ "todoReminderUpdateRequest": { "taskId": id, "reminderRules": rules } }))
        })();
        self.todo_write(
            "重置待办提醒",
            json!({ "taskId": task_id }),
            None,
            "reset_todo_reminder",
            args,
        )
        .await
    }

    /// 上传待办附件（dws `todo task add-attachment`）：`init_todo_file_upload` → PUT → `commit_todo_file_upload`
    /// → `add_todo_attachment`。`file_path` 必须是工作目录内的相对路径。dry_run 时只校验文件、不上传。写操作。
    pub async fn todo_task_add_attachment(&self, task_id: &str, file_path: &str) -> ApiResult {
        let tool = "add_todo_attachment";
        let label = "上传待办附件";
        let to = json!({ "taskId": task_id, "file": file_path });
        let prep = (|| -> DtResult<(String, files::LocalFile)> {
            let id = required(task_id, "task_id")?;
            required(file_path, "file")?;
            let abs = files::safe_input_path(&self.options().cwd, file_path)?;
            Ok((id, files::local_file_meta(&abs)?))
        })();
        let (id, f) = match prep {
            Ok(x) => x,
            Err(e) => return self.todo_write(label, to, None, tool, Err(e)).await,
        };
        if self.options().dry_run {
            self.log(json!({ "dir": "out", "dryRun": true, "action": label, "to": to, "tool": tool_name(tool) }));
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(tool_name(tool)),
                data: Some(json!({
                    "operation": "上传本地文件并添加为待办附件",
                    "file": f.path.display().to_string(),
                    "fileName": f.name,
                    "fileSize": f.size,
                })),
                ..Default::default()
            };
        }
        let args = self.todo_upload(&id, &f).await;
        self.todo_write(label, to, None, tool, args).await
    }

    async fn todo_upload(&self, task_id: &str, f: &files::LocalFile) -> DtResult<Value> {
        let init = self
            .todo_call(
                "init_todo_file_upload",
                json!({ "todoAttachmentInitUploadInfoRequest": {
                    "fileName": f.name, "fileSize": f.size, "md5": f.md5
                } }),
            )
            .await?;
        let info = files::parse_upload_info(&init)?;
        files::put_file(
            &info,
            f,
            files::FILE_PUT_TIMEOUT.max(self.options().timeout),
        )
        .await?;
        let commit = self
            .todo_call(
                "commit_todo_file_upload",
                json!({ "todoAttachmentCommitUploadInfoRequest": {
                    "uploadKey": info.upload_key, "fileName": f.name, "fileSize": f.size, "md5": f.md5
                } }),
            )
            .await?;
        let (dentry, space) = files::parse_dentry_space(&commit)?;
        Ok(json!({ "todoAttachmentAddRequest": {
            "taskId": task_id,
            "attachmentList": [{
                "fileId": dentry.to_string(),
                "fileName": f.name,
                "fileSize": f.size,
                "spaceId": space.to_string(),
                "fileType": f.file_type,
            }],
        } }))
    }

    /// 查询待办附件列表（dws `todo task list-attachment`，`list_todo_attachment`）。先确认待办存在。原始响应。
    pub async fn todo_task_list_attachment(&self, task_id: &str) -> ApiResult {
        let tool = "list_todo_attachment";
        let id = match required(task_id, "task_id") {
            Ok(v) => v,
            Err(e) => return fail_at(tool, e),
        };
        if let Err(e) = self.todo_ensure_exists(&id).await {
            return fail_at(tool, e);
        }
        self.read(
            PRODUCT,
            tool,
            json!({ "todoAttachmentListRequest": { "taskId": id } }),
        )
        .await
    }

    /// 删除待办附件（dws `todo task remove-attachment`，`remove_todo_attachment`）。不可逆，写操作。
    pub async fn todo_task_remove_attachment(
        &self,
        task_id: &str,
        attachment_id: &str,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            let aid = required(attachment_id, "attachment_id")?;
            Ok(json!({ "todoAttachmentRemoveRequest": { "taskId": id, "attachmentId": aid } }))
        })();
        self.todo_write(
            "删除待办附件",
            json!({ "taskId": task_id, "attachmentId": attachment_id }),
            None,
            "remove_todo_attachment",
            args,
        )
        .await
    }

    /* ---------------- todo comment（原子命令） ---------------- */

    /// 新增待办评论（dws `todo comment add`，`add_todo_comment`）。写操作。
    pub async fn todo_comment_add(&self, task_id: &str, content: &str) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            required(content, "content")?;
            Ok(json!({ "taskId": id, "content": content }))
        })();
        self.todo_write(
            "新增待办评论",
            json!({ "taskId": task_id }),
            Some(content),
            "add_todo_comment",
            args,
        )
        .await
    }

    /// 查询待办评论列表（dws `todo comment list`，`list_todo_comment`）。page 默认 1，size 默认 20。原始响应。
    pub async fn todo_comment_list(
        &self,
        task_id: &str,
        page: Option<u32>,
        size: Option<u32>,
    ) -> ApiResult {
        let tool = "list_todo_comment";
        let id = match required(task_id, "task_id") {
            Ok(v) => v,
            Err(e) => return fail_at(tool, e),
        };
        self.read(
            PRODUCT,
            tool,
            json!({
                "taskId": id,
                "page": page.unwrap_or(1).to_string(),
                "pageSize": size.unwrap_or(PAGE_SIZE).to_string(),
            }),
        )
        .await
    }

    /// 删除待办评论（dws `todo comment delete`，`delete_todo_comment`）。不可逆，写操作。
    pub async fn todo_comment_delete(&self, task_id: &str, comment_id: &str) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            let cid = required(comment_id, "comment_id")?;
            Ok(json!({ "taskId": id, "commentId": cid }))
        })();
        self.todo_write(
            "删除待办评论",
            json!({ "taskId": task_id, "commentId": comment_id }),
            None,
            "delete_todo_comment",
            args,
        )
        .await
    }

    /* ---------------- todo tag（原子命令） ---------------- */

    /// 给待办打标（dws `todo tag add`，`tag_todo`）。写操作。
    pub async fn todo_tag_add(&self, task_id: &str, tag_codes: impl StrList) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            let codes = parse_ids(tag_codes.into_vec());
            if codes.is_empty() {
                return Err(DtError::validation("--tag-codes 至少需要一个非空 code"));
            }
            Ok(json!({ "TodoTagRequest": { "taskId": id, "tagCodes": codes } }))
        })();
        self.todo_write(
            "给待办打标",
            json!({ "taskId": task_id }),
            None,
            "tag_todo",
            args,
        )
        .await
    }

    /// 删除待办标签定义（dws `todo tag delete`，`delete_todo_tag`）。不可逆，写操作。
    pub async fn todo_tag_delete(&self, tag_codes: impl StrList) -> ApiResult {
        let codes = parse_ids(tag_codes.into_vec());
        let args = if codes.is_empty() {
            Err(DtError::validation("--tag-codes 至少需要一个非空 code"))
        } else {
            Ok(json!({ "UserTagDeleteRequest": { "tagCodes": codes } }))
        };
        self.todo_write(
            "删除待办标签",
            json!({ "tagCodes": codes }),
            None,
            "delete_todo_tag",
            args,
        )
        .await
    }

    /// 更新待办标签定义（dws `todo tag update`，`update_todo_tag`）。
    /// `user_tags` 是 JSON 数组（或其 JSON 文本），如 `[{"code":"code1","name":"新名称"}]`。写操作。
    pub async fn todo_tag_update(&self, user_tags: Value) -> ApiResult {
        let args = json_arg(user_tags, "user-tags").and_then(|v| match v {
            Value::Array(a) => Ok(json!({ "UserTagAddRequest": { "userTags": a } })),
            _ => Err(DtError::validation("--user-tags 必须是 JSON 数组")),
        });
        self.todo_write("更新待办标签", json!({}), None, "update_todo_tag", args)
            .await
    }

    /// 查询待办标签列表（dws `todo tag list`，`list_todo_tags`）。原始响应。
    pub async fn todo_tag_list(&self) -> ApiResult {
        self.read(PRODUCT, "list_todo_tags", json!({})).await
    }

    /// 创建待办标签（dws `todo tag create`，`create_todo_tag`）。写操作。
    pub async fn todo_tag_create(&self, name: &str) -> ApiResult {
        let args = required(name, "name")
            .map(|n| json!({ "UserTagAddRequest": { "userTags": [{ "name": n }] } }));
        self.todo_write(
            "创建待办标签",
            json!({ "name": name }),
            Some(name),
            "create_todo_tag",
            args,
        )
        .await
    }

    /* ---------------- 快捷命令（todo +xxx） ---------------- */

    /// 查询当前组织下我的待办（dws `todo +get-my-tasks`，`get_user_todos_in_current_org`）。
    /// 返回 `{count, todos, page, size, hasMore}`；`all` 时遍历全部分页返回 `{count, todos, complete}`。
    pub async fn todo_get_my_tasks(&self, o: TodoGetMyTasksOptions) -> ApiResult {
        let tool = "get_user_todos_in_current_org";
        match self.todo_get_my_tasks_inner(o).await {
            Ok(v) => ok_at(tool, v),
            Err(e) => fail_at(tool, e),
        }
    }

    async fn todo_get_my_tasks_inner(&self, o: TodoGetMyTasksOptions) -> DtResult<Value> {
        let op = "todo/+get-my-tasks";
        if o.max_pages.is_some() && !o.all {
            return Err(resp_err(
                op,
                "invalid_page_limit",
                "--max-pages 只能与 --all 一起使用",
            ));
        }
        let page = o.page.unwrap_or(1);
        if page < 1 {
            return Err(resp_err(op, "invalid_page", "--page 必须是大于 0 的整数"));
        }
        let size = o.size.unwrap_or(PAGE_SIZE);
        if !(1..=PAGE_SIZE).contains(&size) {
            return Err(resp_err(
                op,
                "invalid_page_size",
                "--size 必须是 1 到 20 的整数；后端已知不支持更大值",
            ));
        }
        let mut p = Map::new();
        p.insert("pageNum".into(), json!(page.to_string()));
        p.insert("pageSize".into(), json!(size.to_string()));
        if let Some(s) = o.status {
            p.insert("todoStatus".into(), json!(s.to_string()));
        }
        if !o.priority.is_empty() {
            if !o.priority.iter().all(|x| valid_priority(*x)) {
                return Err(resp_err(
                    op,
                    "invalid_priority",
                    "--priority 仅接受 10/20/30/40",
                ));
            }
            p.insert("priorityList".into(), json!(o.priority));
        }
        let roles = if o.role_types.is_empty() {
            vec!["executor".to_string()]
        } else {
            o.role_types.clone()
        };
        if !validate_roles(&roles) {
            return Err(resp_err(
                op,
                "invalid_role_type",
                "--role-types 仅接受 creator/executor/participant",
            ));
        }
        p.insert("roleTypes".into(), json!(roles));
        if let Some(v) = o.plan_finish_start {
            p.insert("planFinishDateStart".into(), json!(v));
        }
        if let Some(v) = o.plan_finish_end {
            p.insert("planFinishDateEnd".into(), json!(v));
        }
        if o.all {
            let max_pages = o.max_pages.unwrap_or(MAX_PAGES);
            if !(1..=MAX_PAGES).contains(&max_pages) {
                return Err(resp_err(
                    op,
                    "invalid_page_limit",
                    "--max-pages 必须是 1 到 40",
                ));
            }
            p.remove("pageNum");
            p.remove("pageSize");
            let cards = self.todo_list_all_cards(&p, max_pages).await?;
            return Ok(json!({ "count": cards.len(), "todos": cards, "complete": true }));
        }
        let data = self
            .todo_call("get_user_todos_in_current_org", Value::Object(p))
            .await?;
        let cards = project_todo_cards(&data)?;
        let more = has_more(&data)?;
        Ok(
            json!({ "count": cards.len(), "todos": cards, "page": page, "size": size, "hasMore": more }),
        )
    }

    /// dws `listAllTodoCards`：每页 20 条，直到 hasMore=false；超过 max_pages 报错。
    async fn todo_list_all_cards(
        &self,
        base: &Map<String, Value>,
        max_pages: u32,
    ) -> DtResult<Vec<Map<String, Value>>> {
        let mut all = Vec::new();
        for page in 1..=max_pages {
            let mut p = base.clone();
            p.insert("pageNum".into(), json!(page.to_string()));
            p.insert("pageSize".into(), json!(PAGE_SIZE.to_string()));
            let data = self
                .todo_call("get_user_todos_in_current_org", Value::Object(p))
                .await?;
            let items = project_todo_cards(&data)?;
            let more = has_more(&data)?;
            all.extend(items);
            if !more {
                return Ok(all);
            }
        }
        Err(resp_err(
            "todo/get_user_todos_in_current_org",
            "pagination_limit_reached",
            &format!("连续 {max_pages} 页仍返回 hasMore=true，拒绝把不完整结果当作完整结果"),
        ))
    }

    /// 查询子待办列表（dws `todo +list-sub`，`list_sub_tasks`）。返回 `{count, subTasks:[{taskId, subject, dueTime}]}`。
    pub async fn todo_list_sub(&self, task_id: &str) -> ApiResult {
        let tool = "list_sub_tasks";
        let r = async {
            let id = required(task_id, "task_id")?;
            let data = self
                .todo_call(tool, json!({ "todoSubTaskListRequest": { "taskId": id } }))
                .await?;
            let subs = project_sub_tasks(&data)?;
            Ok::<_, DtError>(json!({ "count": subs.len(), "subTasks": subs }))
        }
        .await;
        match r {
            Ok(v) => ok_at(tool, v),
            Err(e) => fail_at(tool, e),
        }
    }

    /// 查询待办详情（dws `todo +get`，`get_todo_detail`）。返回经严格校验的详情对象（taskId 必须与请求一致）。
    pub async fn todo_get(&self, task_id: &str) -> ApiResult {
        let tool = "get_todo_detail";
        let r = async {
            let id = required(task_id, "task_id")?;
            self.todo_read_detail(&id).await
        }
        .await;
        match r {
            Ok(d) => ok_at(tool, Value::Object(d)),
            Err(e) => fail_at(tool, e),
        }
    }

    /// 查询待办附件列表（dws `todo +list-attachment`，`list_todo_attachment`）。
    /// 返回 `{count, attachments:[{attachmentId, fileName, fileSize, fileType}]}`。
    pub async fn todo_list_attachment(&self, task_id: &str) -> ApiResult {
        let tool = "list_todo_attachment";
        let r = async {
            let id = required(task_id, "task_id")?;
            let data = self
                .todo_call(
                    tool,
                    json!({ "todoAttachmentListRequest": { "taskId": id } }),
                )
                .await?;
            let atts = project_attachments(&data)?;
            Ok::<_, DtError>(json!({ "count": atts.len(), "attachments": atts }))
        }
        .await;
        match r {
            Ok(v) => ok_at(tool, v),
            Err(e) => fail_at(tool, e),
        }
    }

    /// 查询待办评论列表（dws `todo +list-comment`，`list_todo_comment`）。page > 0（默认 1），size 1-20（默认 20）。
    /// 返回 `{count, comments:[{commentId, content, creatorId, createTime}]}`。
    pub async fn todo_list_comment(
        &self,
        task_id: &str,
        page: Option<u32>,
        size: Option<u32>,
    ) -> ApiResult {
        let tool = "list_todo_comment";
        let r = async {
            let op = "todo/+list-comment";
            let id = required(task_id, "task_id")?;
            let page = page.unwrap_or(1);
            if page < 1 {
                return Err(resp_err(op, "invalid_page", "--page 必须是大于 0 的整数"));
            }
            let size = size.unwrap_or(PAGE_SIZE);
            if !(1..=PAGE_SIZE).contains(&size) {
                return Err(resp_err(
                    op,
                    "invalid_page_size",
                    "--size 必须是 1 到 20 的整数",
                ));
            }
            let data = self
                .todo_call(
                    tool,
                    json!({ "taskId": id, "page": page.to_string(), "pageSize": size.to_string() }),
                )
                .await?;
            let comments = project_comments(&data)?;
            Ok(json!({ "count": comments.len(), "comments": comments }))
        }
        .await;
        match r {
            Ok(v) => ok_at(tool, v),
            Err(e) => fail_at(tool, e),
        }
    }

    /// 创建待办并读回验证（dws `todo +create`，`create_personal_todo` + `get_todo_detail`）。
    /// 需要 success=true 回执、稳定 taskId、读回标题一致；返回 `{taskId, verified, todo}`。写操作。
    pub async fn todo_create(&self, o: TodoWriteOptions) -> ApiResult {
        let tool = "create_personal_todo";
        let op = "todo/create_personal_todo";
        let title = o.title.clone().unwrap_or_default();
        let args = (|| -> DtResult<Value> {
            let executors = parse_ids(o.executors.clone());
            if title.is_empty() || executors.is_empty() {
                return Err(DtError::validation(
                    "--title 与至少一个 --executors 均为必填",
                ));
            }
            let mut vo = Map::new();
            vo.insert("subject".into(), json!(title));
            vo.insert("executorIds".into(), json!(executors));
            if let Some(d) = &o.due {
                vo.insert("dueTime".into(), json!(parse_rfc3339_millis("due", d)?));
            }
            if let Some(p) = o.priority {
                if !valid_priority(p) {
                    return Err(DtError::validation("--priority 仅接受 10/20/30/40"));
                }
                vo.insert("priority".into(), json!(p));
            }
            Ok(json!({ "PersonalTodoCreateVO": vo }))
        })();
        let mut r = self
            .todo_write(
                "创建待办",
                json!({ "title": title }),
                Some(&title),
                tool,
                args,
            )
            .await;
        if !r.ok || r.dry_run {
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        if let Err(e) = require_write_receipt(&data, op) {
            return after_write_fail(r, e);
        }
        let task_id = created_task_id(&data);
        if task_id.is_empty() {
            return after_write_fail(
                r,
                resp_err(
                    op,
                    "missing_stable_id",
                    "创建响应缺少稳定 taskId；远端效果未知",
                ),
            );
        }
        let detail = match self.todo_read_detail(&task_id).await {
            Ok(d) => d,
            Err(e) => return after_write_fail(r, verify_err(op, e)),
        };
        if detail.get("subject").and_then(Value::as_str) != Some(title.as_str()) {
            return after_write_fail(
                r,
                resp_err(op, "verification_mismatch", "创建后读回的标题不一致"),
            );
        }
        r.data = Some(json!({ "taskId": task_id, "verified": true, "todo": detail }));
        r
    }

    /// 更新待办并读回验证（dws `todo +update`，`update_todo_task` + `get_todo_detail`）。
    /// title / due / priority 至少一个；读回逐字段核对。返回 `{taskId, verified, todo}`。写操作。
    pub async fn todo_update(&self, task_id: &str, o: TodoWriteOptions) -> ApiResult {
        let tool = "update_todo_task";
        let op = "todo/update_todo_task";
        let built = (|| -> DtResult<Map<String, Value>> {
            if o.title.is_none() && o.due.is_none() && o.priority.is_none() {
                return Err(DtError::validation(
                    "至少指定 --title、--due、--priority 之一",
                ));
            }
            let mut req = Map::new();
            req.insert("taskId".into(), json!(required(task_id, "task_id")?));
            if let Some(t) = &o.title {
                if t.is_empty() {
                    return Err(DtError::validation("--title 不能为空"));
                }
                req.insert("subject".into(), json!(t));
            }
            if let Some(d) = &o.due {
                req.insert("dueTime".into(), json!(parse_rfc3339_millis("due", d)?));
            }
            if let Some(p) = o.priority {
                if !valid_priority(p) {
                    return Err(DtError::validation("--priority 仅接受 10/20/30/40"));
                }
                req.insert("priority".into(), json!(p));
            }
            Ok(req)
        })();
        let request = built.as_ref().ok().cloned();
        let mut r = self
            .todo_write(
                "更新待办",
                json!({ "taskId": task_id }),
                o.title.as_deref(),
                tool,
                built.map(|req| json!({ "TodoUpdateRequest": req })),
            )
            .await;
        if !r.ok || r.dry_run {
            return r;
        }
        let request = request.unwrap_or_default();
        let task_id = task_id.trim().to_string();
        let data = r.data.clone().unwrap_or(Value::Null);
        if let Err(e) = require_write_receipt(&data, op) {
            return after_write_fail(r, e);
        }
        let detail = match self.todo_read_detail(&task_id).await {
            Ok(d) => d,
            Err(e) => return after_write_fail(r, verify_err(op, e)),
        };
        for (k, expected) in &request {
            if k == "taskId" {
                continue;
            }
            if !update_field_matches(k, detail.get(k), expected) {
                return after_write_fail(
                    r,
                    resp_err(
                        op,
                        "verification_mismatch",
                        &format!("更新后读回字段 {k} 不一致"),
                    ),
                );
            }
        }
        r.data = Some(json!({ "taskId": task_id, "verified": true, "todo": detail }));
        r
    }

    /// 完成待办并读回验证（dws `todo +complete`，`update_todo_done_status` isDone="true"）。写操作。
    pub async fn todo_complete(&self, task_id: &str) -> ApiResult {
        self.todo_set_done(task_id, true).await
    }

    /// 重新打开待办并读回验证（dws `todo +reopen`，`update_todo_done_status` isDone="false"）。写操作。
    pub async fn todo_reopen(&self, task_id: &str) -> ApiResult {
        self.todo_set_done(task_id, false).await
    }

    /// dws `setTodoDone`：先读详情，已是目标状态直接返回；否则写入后读回核对 isDone。
    async fn todo_set_done(&self, task_id: &str, target: bool) -> ApiResult {
        let tool = "update_todo_done_status";
        let op = "todo/update_todo_done_status";
        let label = if target {
            "完成待办"
        } else {
            "重新打开待办"
        };
        let id = match required(task_id, "task_id") {
            Ok(v) => v,
            Err(e) => {
                return self
                    .todo_write(label, json!({ "taskId": task_id }), None, tool, Err(e))
                    .await
            }
        };
        let args = json!({ "taskId": id, "isDone": target.to_string() });
        if self.options().dry_run {
            return self
                .todo_write(label, json!({ "taskId": id }), None, tool, Ok(args))
                .await;
        }
        let before = match self.todo_read_detail(&id).await {
            Ok(d) => d,
            Err(e) => return fail_at(tool, e),
        };
        let Some(current) = before.get("isDone").and_then(Value::as_bool) else {
            return fail_at(
                tool,
                resp_err(
                    "todo/get_todo_detail",
                    "malformed_done_status",
                    "待办详情缺少布尔 isDone，拒绝盲目写状态",
                ),
            );
        };
        if current == target {
            return ok_at(
                tool,
                json!({ "taskId": id, "isDone": target, "verified": true, "alreadyInTargetState": true }),
            );
        }
        let mut r = self
            .todo_write(label, json!({ "taskId": id }), None, tool, Ok(args))
            .await;
        if !r.ok {
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        if let Err(e) = require_write_receipt(&data, op) {
            return after_write_fail(r, e);
        }
        let detail = match self.todo_read_detail(&id).await {
            Ok(d) => d,
            Err(e) => return after_write_fail(r, verify_err(op, e)),
        };
        if detail.get("isDone").and_then(Value::as_bool) != Some(target) {
            return after_write_fail(
                r,
                resp_err(op, "verification_mismatch", "完成状态读回不一致或缺失"),
            );
        }
        r.data = Some(
            json!({ "taskId": id, "isDone": target, "verified": true, "alreadyInTargetState": false }),
        );
        r
    }

    /// 搜索与我相关的全部待办（dws `todo +search`）：以 creator/executor/participant 角色遍历
    /// `get_user_todos_in_current_org` 全部分页，按标题关键词（忽略大小写）本地匹配。
    /// `max_pages` 1-40（默认 40）。返回 `{count, todos, complete}`。
    pub async fn todo_search(
        &self,
        query: &str,
        status: Option<bool>,
        max_pages: Option<u32>,
    ) -> ApiResult {
        let tool = "get_user_todos_in_current_org";
        let r = async {
            let q = query.to_lowercase();
            if q.is_empty() {
                return Err(DtError::validation("--query 不能为空"));
            }
            let max_pages = max_pages.unwrap_or(MAX_PAGES);
            if !(1..=MAX_PAGES).contains(&max_pages) {
                return Err(DtError::validation("--max-pages 必须是 1 到 40"));
            }
            let mut base = Map::new();
            base.insert(
                "roleTypes".into(),
                json!(["creator", "executor", "participant"]),
            );
            if let Some(s) = status {
                base.insert("todoStatus".into(), json!(s.to_string()));
            }
            let cards = self.todo_list_all_cards(&base, max_pages).await?;
            let mut matches = Vec::new();
            for c in cards {
                let Some(subject) = c.get("subject").and_then(Value::as_str) else {
                    return Err(resp_err(
                        "todo/+search",
                        "malformed_subject",
                        "待办条目缺少字符串 subject",
                    ));
                };
                if subject.to_lowercase().contains(&q) {
                    matches.push(c);
                }
            }
            Ok(json!({ "count": matches.len(), "todos": matches, "complete": true }))
        }
        .await;
        match r {
            Ok(v) => ok_at(tool, v),
            Err(e) => fail_at(tool, e),
        }
    }

    /// dws `listAllTodoComments`：最多 40 页、每页 20 条，必须遍历到 hasMore=false。
    async fn todo_list_all_comments(&self, task_id: &str) -> DtResult<Vec<Map<String, Value>>> {
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let data = self
                .todo_call(
                    "list_todo_comment",
                    json!({ "taskId": task_id, "page": page.to_string(), "pageSize": PAGE_SIZE.to_string() }),
                )
                .await?;
            let comments = project_comments(&data)?;
            let more = has_more(&data)?;
            all.extend(comments);
            if !more {
                return Ok(all);
            }
        }
        Err(resp_err(
            "todo/list_todo_comment",
            "pagination_limit_reached",
            "评论列表达到 40 页仍未耗尽，拒绝把不完整列表用于写后验证",
        ))
    }

    /// 添加待办评论并读回验证（dws `todo +comment`）：写前后各读一遍完整评论列表，
    /// 唯一识别出新增评论才算成功。返回 `{taskId, commentId, content, verified}`。写操作。
    pub async fn todo_comment(&self, task_id: &str, content: &str) -> ApiResult {
        let tool = "add_todo_comment";
        let op = "todo/add_todo_comment";
        let label = "添加待办评论";
        let to = json!({ "taskId": task_id });
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            if content.is_empty() {
                return Err(DtError::validation("--content 不能为空"));
            }
            Ok(json!({ "taskId": id, "content": content }))
        })();
        let args = match args {
            Ok(a) => a,
            Err(e) => {
                return self
                    .todo_write(label, to, Some(content), tool, Err(e))
                    .await
            }
        };
        if self.options().dry_run {
            return self
                .todo_write(label, to, Some(content), tool, Ok(args))
                .await;
        }
        let id = task_id.trim().to_string();
        let before = match self.todo_list_all_comments(&id).await {
            Ok(v) => v,
            Err(e) => return fail_at(tool, e),
        };
        let before_ids: std::collections::HashSet<String> = before
            .iter()
            .map(|c| stable_string(c, &["commentId", "id"]))
            .collect();
        let mut r = self
            .todo_write(label, to, Some(content), tool, Ok(args))
            .await;
        if !r.ok {
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        if let Err(e) = require_write_receipt(&data, op) {
            return after_write_fail(r, e);
        }
        let after = match self.todo_list_all_comments(&id).await {
            Ok(v) => v,
            Err(e) => return after_write_fail(r, verify_err(op, e)),
        };
        let matches: Vec<String> = after
            .iter()
            .filter_map(|c| {
                let cid = stable_string(c, &["commentId", "id"]);
                let text = c.get("content").and_then(Value::as_str).unwrap_or("");
                (!cid.is_empty() && !before_ids.contains(&cid) && text == content).then_some(cid)
            })
            .collect();
        if matches.len() != 1 {
            return after_write_fail(
                r,
                resp_err(
                    op,
                    "verification_ambiguous",
                    "评论写入后无法在完整列表中唯一识别新增评论",
                ),
            );
        }
        r.data = Some(
            json!({ "taskId": id, "commentId": matches[0], "content": content, "verified": true }),
        );
        r
    }

    /// 设置或清除待办提醒（dws `todo +reminder`）：`clear` → `reset_todo_reminder`（reminderRules=[]），
    /// 否则 `add_todo_reminder`。上游无提醒读接口，返回 `{taskId, action, terminalReceipt:true, verified:false}`。写操作。
    pub async fn todo_reminder(&self, task_id: &str, o: TodoReminderOptions) -> ApiResult {
        let base = o.base_time.clone().unwrap_or_default();
        let (tool, action) = if o.clear {
            ("reset_todo_reminder", "clear")
        } else {
            ("add_todo_reminder", "set")
        };
        let label = if o.clear {
            "清除待办提醒"
        } else {
            "设置待办提醒"
        };
        let args = (|| -> DtResult<Value> {
            let id = required(task_id, "task_id")?;
            if o.clear == !base.is_empty() {
                return Err(DtError::validation("必须且只能选择 --clear 或 --base-time"));
            }
            if o.clear {
                return Ok(
                    json!({ "todoReminderUpdateRequest": { "taskId": id, "reminderRules": [] } }),
                );
            }
            let mut req = Map::new();
            req.insert("taskId".into(), json!(id));
            req.insert("baseTime".into(), json!(base));
            match base.as_str() {
                "dueTime" => {
                    let Some(off) = o.due_date_offset else {
                        return Err(DtError::validation(
                            "--base-time=dueTime 要求 --due-date-offset",
                        ));
                    };
                    req.insert("dueDateOffset".into(), json!(off.to_string()));
                }
                "customTime" => {
                    let Some(at) = &o.at else {
                        return Err(DtError::validation("--base-time=customTime 要求 --at"));
                    };
                    req.insert(
                        "reminderTimeStamp".into(),
                        json!(parse_rfc3339_millis("at", at)?),
                    );
                }
                _ => {
                    return Err(DtError::validation(
                        "--base-time 只能是 dueTime / customTime",
                    ))
                }
            }
            Ok(json!({ "todoReminderAddRequest": req }))
        })();
        let mut r = self
            .todo_write(label, json!({ "taskId": task_id }), None, tool, args)
            .await;
        if !r.ok || r.dry_run {
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        if let Err(e) = require_write_receipt(&data, &tool_name(tool)) {
            return after_write_fail(r, e);
        }
        r.data = Some(json!({
            "taskId": task_id.trim(), "action": action, "terminalReceipt": true, "verified": false
        }));
        r
    }
}

/// `create_personal_todo` / `create_personal_sub_todo` 的参数（dws `todo task create` / `create-sub`）。
fn create_vo(o: TodoTaskCreateOptions, parent_id: Option<&str>) -> DtResult<Value> {
    required(&o.title, "title")?;
    let mut vo = Map::new();
    if let Some(pid) = parent_id {
        let pid = pid.trim();
        if pid.parse::<i64>().is_err() {
            return Err(DtError::validation(format!(
                "父待办 ID 必须是纯数字，当前值: {pid}"
            )));
        }
    }
    let ids = required_ids(o.executors, "executors")?;
    vo.insert("subject".into(), json!(o.title));
    vo.insert("executorIds".into(), json!(ids));
    if let Some(pid) = parent_id {
        vo.insert("parentId".into(), json!(pid.trim()));
    }
    if let Some(d) = o.due.as_deref().filter(|d| !d.is_empty()) {
        vo.insert("dueTime".into(), json!(parse_flex_millis("due", d)?));
    }
    if let Some(p) = o.priority {
        vo.insert("priority".into(), json!(p));
    }
    if let Some(r) = o.recurrence.as_deref().filter(|r| !r.is_empty()) {
        vo.insert("recurrence".into(), json!(r));
    }
    Ok(json!({ "PersonalTodoCreateVO": vo }))
}

/// dws `buildListTodoTaskArgs`（不含 pageNum / pageSize）。
fn list_task_args(o: &TodoTaskListOptions) -> DtResult<Map<String, Value>> {
    let mut a = Map::new();
    if let Some(s) = o.status {
        a.insert("todoStatus".into(), json!(s.to_string()));
    }
    if !o.priority.is_empty() {
        a.insert("priorityList".into(), json!(o.priority));
    }
    let roles = parse_ids(o.role_types.clone());
    if !validate_roles(&roles) {
        let bad = roles
            .iter()
            .find(|r| !validate_roles(std::slice::from_ref(r)))
            .cloned()
            .unwrap_or_default();
        return Err(DtError::validation(format!(
            "无效的 role-type {bad:?}，可选值: creator, executor, participant"
        )));
    }
    a.insert(
        "roleTypes".into(),
        if roles.is_empty() {
            json!(["executor"])
        } else {
            json!(roles)
        },
    );
    if let Some(v) = o
        .plan_finish_date_start
        .as_deref()
        .filter(|v| !v.is_empty())
    {
        a.insert(
            "planFinishDateStart".into(),
            json!(parse_flex_millis("plan-finish-date-start", v)?),
        );
    }
    if let Some(v) = o.plan_finish_date_end.as_deref().filter(|v| !v.is_empty()) {
        a.insert(
            "planFinishDateEnd".into(),
            json!(parse_flex_millis("plan-finish-date-end", v)?),
        );
    }
    Ok(a)
}

/* ------------------------------------------------------------------ */
/* smart 组合命令（dws internal/shortcut/smart/{assign,assign_multi,     */
/* remind,todo_done,created_todos,related_tasks,due_today,overdue,       */
/* todo_shared}.go）                                                     */
/* ------------------------------------------------------------------ */

fn smart_err(reason: &str, msg: &str) -> DtError {
    resp_err("todo/get_user_todos_in_current_org", reason, msg)
}

/// dws `shortcutTodoCardsStrict`：在 result/data 包装里找 `todoCards` + 布尔 `hasMore`，每项要有稳定 taskId。
fn smart_cards(data: &Value) -> DtResult<(Vec<Map<String, Value>>, bool)> {
    let Some(mut c) = data.as_object().filter(|m| !m.is_empty()) else {
        return Err(smart_err("empty_tool_response", "服务返回空响应"));
    };
    if let Some(s) = c.get("success") {
        if s.as_bool() != Some(true) {
            return Err(smart_err("remote_failure", "响应 success 不是明确的 true"));
        }
    }
    for _ in 0..5 {
        if let Some(raw) = c.get("todoCards") {
            let Some(items) = raw.as_array() else {
                return Err(smart_err("malformed_collection", "todoCards 不是数组"));
            };
            let Some(more) = c.get("hasMore").and_then(Value::as_bool) else {
                return Err(smart_err("malformed_has_more", "响应缺少布尔 hasMore"));
            };
            let mut out = Vec::with_capacity(items.len());
            for (i, it) in items.iter().enumerate() {
                let Some(m) = it.as_object() else {
                    return Err(smart_err("malformed_item", &format!("todoCards 第 {i} 项不是对象")));
                };
                if smart_task_id(m).is_empty() {
                    return Err(smart_err("missing_stable_id", &format!("todoCards 第 {i} 项缺少稳定 taskId")));
                }
                out.push(m.clone());
            }
            return Ok((out, more));
        }
        let Some(raw) = c.get("result").or_else(|| c.get("data")) else {
            return Err(smart_err("missing_collection", "响应缺少 todoCards 容器"));
        };
        let Some(child) = raw.as_object() else {
            return Err(smart_err("malformed_wrapper", "result/data 包装层不是对象"));
        };
        c = child;
    }
    Err(smart_err("missing_collection", "响应包装过深或缺少 todoCards"))
}

/// dws `shortcutRelatedTaskID`：taskId / todoId / id，字符串或非 0 数字。
fn smart_task_id(m: &Map<String, Value>) -> String {
    for k in ["taskId", "todoId", "id"] {
        match m.get(k) {
            Some(Value::String(s)) if !s.trim().is_empty() => return s.trim().to_string(),
            Some(Value::Number(n)) if n.as_f64() != Some(0.0) => {
                return n.as_i64().map(|i| i.to_string()).unwrap_or_else(|| format!("{:.0}", n.as_f64().unwrap_or(0.0)))
            }
            _ => {}
        }
    }
    String::new()
}

/// dws `shortcutOverdueDueTime`：dueTime / planFinishDate / gmtDue 里第一个正整数毫秒。
fn smart_due(m: &Map<String, Value>) -> Option<i64> {
    ["dueTime", "planFinishDate", "gmtDue"].iter().find_map(|k| match m.get(*k)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).filter(|v| *v > 0),
        Value::String(s) => s.trim().parse::<i64>().ok().filter(|v| *v > 0),
        _ => None,
    })
}

/// dws `shortcutOverdueIsDone`。
fn smart_is_done(m: &Map<String, Value>) -> bool {
    let truthy = |v: Option<&Value>| match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    };
    if truthy(m.get("isDone")) || m.get("done") == Some(&Value::Bool(true)) {
        return true;
    }
    ["finalStatusStage", "statusStage", "status"].iter().any(|k| {
        m.get(*k)
            .and_then(Value::as_str)
            .is_some_and(|s| matches!(s.trim().to_uppercase().as_str(), "DONE" | "FINISHED" | "COMPLETED" | "COMPLETE"))
    })
}

fn smart_str(m: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|k| m.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// dws `shortcutRelatedProject`：`{taskId, title, status, priority, creator, planFinishDate}`。
fn smart_project(m: &Map<String, Value>) -> Value {
    let mut o = Map::new();
    o.insert("taskId".into(), json!(smart_task_id(m)));
    for (k, keys) in [
        ("title", &["subject", "title", "name"][..]),
        ("status", &["todoStatus", "status", "finalStatusStage", "statusStage"]),
        ("creator", &["creatorName", "creator", "creatorId"]),
    ] {
        let v = smart_str(m, keys);
        if !v.is_empty() {
            o.insert(k.into(), json!(v));
        }
    }
    if let Some(p) = m.get("priority") {
        o.insert("priority".into(), p.clone());
    }
    if let Some(d) = smart_due(m) {
        o.insert("planFinishDate".into(), json!(d));
    }
    Value::Object(o)
}

/// dws `parseRelatedRoleTypes`：逗号分隔，只允许 creator / executor / participant；结果为空时用默认值。
fn smart_roles(v: Option<&str>, default: &[&str]) -> DtResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for p in v.unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if !["creator", "executor", "participant"].contains(&p) {
            return Err(DtError::validation(format!("非法的 role-type {p:?}，合法取值：creator, executor, participant")));
        }
        out.push(p.to_string());
    }
    if out.is_empty() {
        out = default.iter().map(|s| s.to_string()).collect();
    }
    Ok(out)
}

/// `todo_related_tasks` 选项（dws `todo +get-related-tasks`）。
#[derive(Debug, Clone, Default)]
pub struct TodoRelatedOptions {
    /// 逗号分隔的角色：creator / executor / participant，省略 = 三者
    pub role_types: Option<String>,
    /// 透传 todoStatus 过滤
    pub status: Option<String>,
}

impl DingTalkBot {
    /// dws `shortcutListAllTodoCards`：每页 20 条翻到 hasMore=false，最多 40 页；返回原始卡片。
    async fn smart_list_cards(&self, base: Map<String, Value>) -> DtResult<Vec<Map<String, Value>>> {
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let mut p = base.clone();
            p.insert("pageNum".into(), json!(page.to_string()));
            p.insert("pageSize".into(), json!(PAGE_SIZE.to_string()));
            let data = self.todo_call("get_user_todos_in_current_org", Value::Object(p)).await?;
            let (cards, more) = smart_cards(&data)?;
            all.extend(cards);
            if !more {
                return Ok(all);
            }
        }
        Err(smart_err(
            "pagination_limit_reached",
            &format!("连续 {MAX_PAGES} 页仍返回 hasMore=true，拒绝把不完整列表当作完整结果"),
        ))
    }

    fn smart_roles_base(roles: &[String]) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("roleTypes".into(), json!(roles));
        m
    }

    /// 按姓名唯一解析成 userId（dws `targetresolver.ResolveUser` + IdentityUserID）。
    async fn smart_user_id(&self, name: &str) -> DtResult<(String, String)> {
        let u = crate::dingtalk::resolver::resolve_user(self.caller(), name, crate::dingtalk::resolver::Need::UserId).await?;
        Ok((u.user_id, u.name))
    }

    /// 按姓名给某人创建并指派一条待办（dws `todo +assign`）。`due` 是 RFC3339，可省略。写入后读回核对标题。写操作。
    pub async fn todo_assign(&self, to: &str, task: &str, due: Option<&str>) -> ApiResult {
        let tool = "create_personal_todo";
        let (name, task) = (to.trim(), task.trim());
        if name.is_empty() || task.is_empty() {
            return fail_at(tool, DtError::validation("--to 和 --task 不能为空"));
        }
        if let Some(d) = due {
            if let Err(e) = parse_rfc3339_millis("due", d) {
                return fail_at(tool, e);
            }
        }
        let uid = match self.smart_user_id(name).await {
            Ok((u, _)) => u,
            Err(e) => return fail_at(tool, e),
        };
        let mut r = self
            .todo_create(TodoWriteOptions { title: Some(task.into()), executors: vec![uid.clone()], due: due.map(str::to_string), priority: None })
            .await;
        if r.ok && !r.dry_run {
            let id = r.data.as_ref().map(|d| d["taskId"].clone()).unwrap_or(Value::Null);
            r.data = Some(json!({ "taskId": id, "subject": task, "executorId": uid, "verified": true }));
        }
        r
    }

    /// 把一条待办按姓名一次指派给多个人（dws `todo +assign-multi`）。
    /// 任何一个姓名无法唯一解析都会汇总报错，**不创建**任何待办。写操作。
    pub async fn todo_assign_multi(&self, to: impl StrList, task: &str) -> ApiResult {
        let tool = "create_personal_todo";
        let task = task.trim();
        if task.is_empty() {
            return fail_at(tool, DtError::validation("--task 不能为空（待办标题）"));
        }
        let names: Vec<String> = to
            .into_vec()
            .iter()
            .flat_map(|s| s.split(',').map(|x| x.trim().to_string()).collect::<Vec<_>>())
            .filter(|s| !s.is_empty())
            .collect();
        if names.is_empty() {
            return fail_at(tool, DtError::validation("--to 不能为空，请至少提供一个执行人姓名"));
        }
        let (mut ids, mut labels, mut failures) = (Vec::new(), Vec::new(), Vec::new());
        for n in &names {
            match self.smart_user_id(n).await {
                Ok((u, display)) => {
                    labels.push(format!("{}({u})", if display.is_empty() { n } else { &display }));
                    ids.push(u);
                }
                Err(e) => failures.push(format!("{n}: {}", e.message)),
            }
        }
        if !failures.is_empty() {
            return fail_at(
                tool,
                DtError::validation(format!("以下执行人姓名无法唯一解析，已中止、未创建任何待办：\n{}", failures.join("\n"))),
            );
        }
        let mut r = self
            .todo_create(TodoWriteOptions { title: Some(task.into()), executors: ids.clone(), due: None, priority: None })
            .await;
        if r.ok && !r.dry_run {
            let id = r.data.as_ref().map(|d| d["taskId"].clone()).unwrap_or(Value::Null);
            r.data = Some(json!({ "taskId": id, "subject": task, "executors": labels, "count": ids.len(), "verified": true }));
        }
        r
    }

    /// 给自己建一条待办（dws `todo +remind`）。`at` 是 RFC3339 截止时间，写入 dueTime，**不是**提醒规则。写操作。
    pub async fn todo_remind(&self, task: &str, at: Option<&str>) -> ApiResult {
        let tool = "create_personal_todo";
        let task = task.trim();
        if task.is_empty() {
            return fail_at(tool, DtError::validation("--task 不能为空"));
        }
        if let Some(a) = at {
            if let Err(e) = parse_rfc3339_millis("at", a) {
                return fail_at(tool, e);
            }
        }
        let uid = match self.user().and_then(|u| u.user_id) {
            Some(u) => u,
            None => match self.caller().call("contact", "get_current_user_profile", json!({})).await {
                Ok(p) => crate::dingtalk::profile_from_response(&p, "").0,
                Err(e) => return fail_at(tool, e),
            },
        };
        if uid.is_empty() {
            return fail_at(tool, DtError::validation("无法解析当前登录用户的 userId，无法给自己创建待办"));
        }
        let mut r = self
            .todo_create(TodoWriteOptions { title: Some(task.into()), executors: vec![uid], due: at.map(str::to_string), priority: None })
            .await;
        if r.ok && !r.dry_run {
            let id = r.data.as_ref().map(|d| d["taskId"].clone()).unwrap_or(Value::Null);
            r.data = Some(json!({ "taskId": id, "subject": task, "verified": true }));
        }
        r
    }

    /// 按标题关键词把我（执行人）的某条待办标记完成（dws `todo +todo-done`）。
    /// 没有命中或命中多条都报错并列出候选；唯一命中时完成并读回核对。写操作。
    pub async fn todo_done_by_title(&self, keyword: &str) -> ApiResult {
        let tool = "update_todo_done_status";
        let kw = keyword.trim();
        if kw.is_empty() {
            return fail_at(tool, DtError::validation("请提供待办标题关键词"));
        }
        let cards = match self.smart_list_cards(Self::smart_roles_base(&["executor".into()])).await {
            Ok(c) => c,
            Err(e) => return fail_at(tool, e),
        };
        let low = kw.to_lowercase();
        let hits: Vec<(String, String)> = cards
            .iter()
            .filter_map(|m| {
                let s = m.get("subject").and_then(Value::as_str).unwrap_or_default();
                let id = smart_task_id(m);
                (!s.is_empty() && !id.is_empty() && s.to_lowercase().contains(&low)).then(|| (id, s.to_string()))
            })
            .collect();
        let (id, subject) = match hits.as_slice() {
            [] => return fail_at(tool, DtError::validation(format!("没找到匹配待办：标题里没有 {kw:?} 的待办"))),
            [one] => one.clone(),
            _ => {
                let l: Vec<String> = hits.iter().map(|(i, s)| format!("{s}(taskId={i})")).collect();
                return fail_at(
                    tool,
                    DtError::validation(format!("{kw:?} 匹配到 {} 条待办，请用更精确的关键词，或用 todo_complete(taskId)：{}", hits.len(), l.join("；"))),
                );
            }
        };
        let mut r = self.todo_complete(&id).await;
        if r.ok && !r.dry_run {
            r.data = Some(json!({ "taskId": id, "subject": subject, "verified": true }));
        }
        r
    }

    /// 我创建的待办（dws `todo +created-todos`）。返回 `{created: [{subject, taskId, dueTime}]}`。只读。
    pub async fn todo_created(&self) -> ApiResult {
        let tool = "get_user_todos_in_current_org";
        match self.smart_list_cards(Self::smart_roles_base(&["creator".into()])).await {
            Ok(cards) => {
                let created: Vec<Value> = cards
                    .iter()
                    .map(|m| {
                        let mut o = json!({ "subject": m.get("subject").and_then(Value::as_str).unwrap_or_default(), "taskId": smart_task_id(m) });
                        if let Some(d) = smart_due(m) {
                            o["dueTime"] = json!(d);
                        }
                        o
                    })
                    .collect();
                ok_at(tool, json!({ "created": created }))
            }
            Err(e) => fail_at(tool, e),
        }
    }

    /// 与我相关的全部待办：创建人 / 执行人 / 参与人的并集，按 taskId 去重（dws `todo +get-related-tasks`）。只读。
    pub async fn todo_related_tasks(&self, o: TodoRelatedOptions) -> ApiResult {
        let tool = "get_user_todos_in_current_org";
        let r = async {
            let roles = smart_roles(o.role_types.as_deref(), &["creator", "executor", "participant"])?;
            let mut base = Self::smart_roles_base(&roles);
            if let Some(s) = o.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                base.insert("todoStatus".into(), json!(s));
            }
            let cards = self.smart_list_cards(base).await?;
            let mut seen = HashSet::new();
            let tasks: Vec<Value> = cards
                .iter()
                .filter(|m| {
                    let id = smart_task_id(m);
                    id.is_empty() || seen.insert(id)
                })
                .map(smart_project)
                .collect();
            Ok::<_, DtError>(json!({ "tasks": tasks, "count": tasks.len() }))
        }
        .await;
        match r {
            Ok(d) => ok_at(tool, d),
            Err(e) => fail_at(tool, e),
        }
    }

    /// 今天（本地时区）到期的待办（dws `todo +due-today`）。`role_types` 省略 = executor。只读。
    pub async fn todo_due_today(&self, role_types: Option<&str>) -> ApiResult {
        let tool = "get_user_todos_in_current_org";
        let r = async {
            let roles = smart_roles(role_types, &["executor"])?;
            let today = chrono::Local::now().date_naive();
            let ms = |d: chrono::NaiveDate| {
                d.and_hms_opt(0, 0, 0)
                    .and_then(|t| t.and_local_timezone(chrono::Local).earliest())
                    .map(|t| t.timestamp_millis())
                    .unwrap_or(0)
            };
            let (start, end) = (ms(today), ms(today.succ_opt().unwrap_or(today)));
            let mut base = Self::smart_roles_base(&roles);
            base.insert("planFinishDateStart".into(), json!(start));
            base.insert("planFinishDateEnd".into(), json!(end));
            let cards = self.smart_list_cards(base).await?;
            let mut tasks = Vec::new();
            for m in &cards {
                let Some(d) = smart_due(m) else {
                    return Err(smart_err("malformed_due_time", "今天到期结果缺少可解析的 dueTime"));
                };
                if (start..end).contains(&d) {
                    tasks.push(smart_project(m));
                }
            }
            Ok(json!({ "count": tasks.len(), "tasks": tasks }))
        }
        .await;
        match r {
            Ok(d) => ok_at(tool, d),
            Err(e) => fail_at(tool, e),
        }
    }

    /// 我（执行人）已过期且未完成的待办（dws `todo +overdue`）。返回 `{overdue: [{subject, dueTime, taskId}]}`。只读。
    pub async fn todo_overdue(&self) -> ApiResult {
        let tool = "get_user_todos_in_current_org";
        match self.smart_list_cards(Self::smart_roles_base(&["executor".into()])).await {
            Ok(cards) => {
                let now = chrono::Utc::now().timestamp_millis();
                let overdue: Vec<Value> = cards
                    .iter()
                    .filter_map(|m| {
                        let d = smart_due(m)?;
                        (d < now && !smart_is_done(m)).then(|| {
                            json!({ "subject": m.get("subject").and_then(Value::as_str).unwrap_or_default(), "dueTime": d, "taskId": smart_task_id(m) })
                        })
                    })
                    .collect();
                ok_at(tool, json!({ "overdue": overdue }))
            }
            Err(e) => fail_at(tool, e),
        }
    }

    /// 上传待办附件（dws `todo +upload-attachment`）。dws 的快捷命令只提示改用原子命令；
    /// 这里直接调用同一个上传流程 [`Self::todo_task_add_attachment`]。写操作。
    pub async fn todo_upload_attachment(&self, task_id: &str, file_path: &str) -> ApiResult {
        self.todo_task_add_attachment(task_id, file_path).await
    }
}
