//! dws `calendar` 的 smart 快捷命令（`internal/shortcut/smart` 里 Service=calendar 的 15 个命令）：
//! 约会（建日程 + 按姓名邀请、失败回滚）、取消、改期、邀请、响应邀请、冲突检测、空档、忙闲、推荐时间、
//! 找会议室、今天 / 明天 / 本周 / 下一个日程。
//!
//! 移植自 dws `internal/shortcut/smart/{book,cancel_event,conflicts,find_room,freebusy,free_slots,invite,
//! my_free,next_event,reschedule,respond_event,suggest_time,today,tomorrow,week,calendar_shared}.go`。
//! 与 [`crate::products::calendar`] 里的 `calendar +xxx` 快捷命令是两套命令（名字不同），这里独立实现。
//!
//! 时间：dws 的“今天 / 明天 / 本周”用 CLI 本机时区计算，这里固定按东八区；`--start/--end` 必须是带时区的
//! RFC3339（与 dws `time.Parse(time.RFC3339, ..)` 一致）。
//!
//! 列表类命令自动翻页（每页 100，最多 20 页），严格校验每页的 success / events / hasMore / nextCursor
//! 与每个日程的 id 和起止时间；写操作走 [`DingTalkBot::write`]（受 dry_run 控制），写后按 dws 做读回验证。
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::resolver::{resolve_user, Need};
use crate::dingtalk::{DtError, DtResult};
use crate::products::devdoc::rc::{self, Obj};
use crate::products::oa::common::{cst, done, fail, trim_list, verr};

const P: &str = "calendar";
const MAX_PAGES: usize = 20;
const OP_LIST: &str = "calendar/list_calendar_events";
const OP_DETAIL: &str = "calendar/get_calendar_detail";
const OP_BUSY: &str = "calendar/query_busy_status";
const OP_SUGGEST: &str = "calendar/list_suggested_event_times";

type Dt = DateTime<FixedOffset>;

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `calendar_smart_book` 选项（`calendar +book`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarSmartBookOptions {
    /// 日程标题（必填）
    pub title: String,
    /// 开始时间 RFC3339，如 `2026-03-10T14:00:00+08:00`（必填）
    pub start: String,
    /// 结束时间 RFC3339（必填，须晚于开始）
    pub end: String,
    /// 参会人姓名，逗号分隔（可选；每个姓名须唯一解析出 userId）
    pub with: Option<String>,
}

/// `calendar_smart_free_slots` 选项（`calendar +free-slots`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarSmartFreeSlotsOptions {
    /// 几天后（0=今天，默认 0）
    pub in_days: Option<i64>,
    /// 工作时段起始小时（默认 9）
    pub from: Option<i64>,
    /// 工作时段结束小时（默认 18）
    pub to: Option<i64>,
}

/// `calendar_smart_suggest_time` 选项（`calendar +suggest-time`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarSmartSuggestTimeOptions {
    /// 参与者姓名（元素可逗号分隔；必填）
    pub with: Vec<String>,
    /// 时间范围开始 RFC3339（必填）
    pub start: String,
    /// 时间范围结束 RFC3339（必填）
    pub end: String,
    /// 会议时长（分钟，可选；原样作为字符串发送 `durationMinutes`）
    pub duration: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 时间                                                                */
/* ------------------------------------------------------------------ */

fn now() -> Dt {
    Utc::now().with_timezone(&cst())
}

fn midnight(d: NaiveDate) -> Dt {
    cst()
        .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .unwrap()
}

/// dws `calendarDayRange`：今天 + offset 天的 [00:00, 次日 00:00)。
fn day_range(offset: i64) -> (Dt, Dt) {
    let start = midnight(now().date_naive()) + Duration::days(offset);
    (start, start + Duration::days(1))
}

fn rfc3339(s: &str) -> Option<Dt> {
    DateTime::parse_from_rfc3339(s).ok()
}

fn date_local(s: &str) -> Option<Dt> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().map(midnight)
}

fn nonempty_str<'a>(o: &'a Obj, k: &str) -> Option<&'a str> {
    o.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// dws `shortcutNextEventStart`。
fn event_start(e: &Obj) -> Option<Dt> {
    if let Some(s) = e.get("start").and_then(Value::as_object) {
        if let Some(dt) = nonempty_str(s, "dateTime") {
            if let Some(t) = rfc3339(dt) {
                return Some(t);
            }
        }
        if let Some(d) = nonempty_str(s, "date") {
            if let Some(t) = date_local(d) {
                return Some(t);
            }
        }
    }
    for k in ["startTime", "startDateTime"] {
        if let Some(t) = nonempty_str(e, k).and_then(rfc3339) {
            return Some(t);
        }
    }
    None
}

/// dws `conflictsEndTime`。
fn event_end(e: &Obj) -> Option<Dt> {
    if let Some(s) = e.get("end").and_then(Value::as_object) {
        if let Some(dt) = nonempty_str(s, "dateTime") {
            return rfc3339(dt);
        }
        if let Some(d) = nonempty_str(s, "date") {
            return date_local(d);
        }
    }
    for k in ["endTime", "endDateTime"] {
        if let Some(t) = nonempty_str(e, k).and_then(rfc3339) {
            return Some(t);
        }
    }
    None
}

fn title_of(e: &Obj) -> String {
    match e.get("summary").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => "(无标题)".to_string(),
    }
}

/// dws `shortcutNextEventProject`：`{title, eventId?, start?, end?, location?}`。
fn project_event(e: &Obj) -> Value {
    let mut m = Map::new();
    m.insert("title".into(), json!(title_of(e)));
    if let Some(id) = e
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        m.insert("eventId".into(), json!(id));
    }
    if let Some(t) = event_start(e) {
        m.insert(
            "start".into(),
            json!(t.format("%Y-%m-%d %H:%M").to_string()),
        );
    }
    if let Some(t) = event_end(e) {
        m.insert("end".into(), json!(t.format("%Y-%m-%d %H:%M").to_string()));
    }
    if let Some(l) = e
        .get("location")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        m.insert("location".into(), json!(l));
    }
    Value::Object(m)
}

/// dws `calendarSmartValidateRange`。
fn validate_range(start: &str, end: &str) -> DtResult<(Dt, Dt)> {
    let s = rfc3339(start.trim())
        .ok_or_else(|| verr("--start 时间格式无效，请使用 RFC3339/ISO8601"))?;
    let e =
        rfc3339(end.trim()).ok_or_else(|| verr("--end 时间格式无效，请使用 RFC3339/ISO8601"))?;
    if e <= s {
        return Err(verr("--end 必须晚于 --start"));
    }
    Ok((s, e))
}

/// dws `freebusyParseMillis` / `findRoomParseMillis`。
fn parse_millis(flag: &str, value: &str) -> DtResult<i64> {
    rfc3339(value).map(|t| t.timestamp_millis()).ok_or_else(|| {
        verr(format!(
            "--{flag} 时间格式无效：{value:?}，请使用 ISO8601（如 2026-03-10T14:00:00+08:00）"
        ))
    })
}

/* ------------------------------------------------------------------ */
/* 响应校验                                                            */
/* ------------------------------------------------------------------ */

/// dws `calendarSmartRequireSuccess`（不展开 content 信封）。
fn require_success<'a>(data: &'a Value, op: &str) -> DtResult<&'a Obj> {
    let m = data.as_object().filter(|m| !m.is_empty()).ok_or_else(|| {
        rc::error(
            op,
            "empty_tool_response",
            "服务返回空响应，无法证明成功或合法空结果",
        )
    })?;
    match m.get("success") {
        None => Err(rc::error(
            op,
            "missing_success",
            "响应缺少 success 终态字段",
        )),
        Some(Value::Bool(true)) => Ok(m),
        Some(Value::Bool(false)) => {
            let msg = rc::first_string(m, &["errorMsg", "errorMessage", "message", "error"]);
            Err(rc::error(
                op,
                "remote_failure",
                if msg.is_empty() {
                    "服务明确返回 success=false".to_string()
                } else {
                    msg
                },
            ))
        }
        Some(_) => Err(rc::error(
            op,
            "malformed_success",
            "响应 success 字段不是布尔值",
        )),
    }
}

fn event_id_of(o: &Obj) -> String {
    rc::first_string(o, &["id", "eventId", "event_id"])
}

/// dws `calendarSmartRequireEvent`。
fn require_event(data: &Value, expected: &str) -> DtResult<Obj> {
    let m = require_success(data, OP_DETAIL)?;
    let ev = m
        .get("result")
        .and_then(Value::as_object)
        .filter(|o| !o.is_empty())
        .ok_or_else(|| rc::error(OP_DETAIL, "missing_event", "响应 result 不是非空日程对象"))?;
    let id = event_id_of(ev);
    if id.is_empty() {
        return Err(rc::error(
            OP_DETAIL,
            "missing_event_id",
            "日程对象缺少稳定 id",
        ));
    }
    if !expected.is_empty() && id != expected {
        return Err(rc::error(
            OP_DETAIL,
            "event_id_mismatch",
            "读回日程 id 与请求 eventId 不一致",
        ));
    }
    Ok(ev.clone())
}

/// dws `calendarSmartEventID`：顶层或 result / event / data 下的 id。
fn receipt_event_id(data: &Value) -> String {
    let Some(m) = data.as_object() else {
        return String::new();
    };
    let id = event_id_of(m);
    if !id.is_empty() {
        return id;
    }
    for k in ["result", "event", "data"] {
        if let Some(n) = m.get(k).and_then(Value::as_object) {
            let id = event_id_of(n);
            if !id.is_empty() {
                return id;
            }
        }
    }
    String::new()
}

/// dws `calendarcompat.NormalizeTerminalEmptyEvents`：终页唯一一个全 null 占位日程视为空列表。
fn normalize_terminal_empty(list: &[Value], result: &Obj) -> bool {
    if list.len() != 1 {
        return false;
    }
    if result.get("hasMore").and_then(Value::as_bool) != Some(false) {
        return false;
    }
    for k in ["nextCursor", "nextToken", "pageToken"] {
        match result.get(k) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.is_empty() => {}
            _ => return false,
        }
    }
    let Some(p) = list[0].as_object() else {
        return false;
    };
    const KNOWN: [&str; 4] = ["attendees", "categories", "meetingRooms", "reminders"];
    p.len() == KNOWN.len()
        && p.iter()
            .all(|(k, v)| KNOWN.contains(&k.as_str()) && v.is_null())
}

/// dws `calendarSmartEventPage`：返回 (events, hasMore, nextCursor)。
fn event_page(data: &Value) -> DtResult<(Vec<Obj>, bool, String)> {
    let m = require_success(data, OP_LIST)?;
    let r = m
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| rc::error(OP_LIST, "missing_result", "响应 result 不是对象"))?;
    let list = match r.get("events") {
        None => {
            return Err(rc::error(
                OP_LIST,
                "missing_events",
                "响应缺少显式 events 数组",
            ))
        }
        Some(Value::Array(a)) => a,
        Some(_) => {
            return Err(rc::error(
                OP_LIST,
                "malformed_events",
                "响应 events 字段不是数组",
            ))
        }
    };
    let has_more = match r.get("hasMore") {
        None => {
            return Err(rc::error(
                OP_LIST,
                "missing_pagination",
                "响应缺少 hasMore 分页终态",
            ))
        }
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(rc::error(
                OP_LIST,
                "malformed_pagination",
                "响应 hasMore 字段不是布尔值",
            ))
        }
    };
    let next = match r.get("nextCursor") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(_) => {
            return Err(rc::error(
                OP_LIST,
                "malformed_pagination",
                "响应 nextCursor 字段不是字符串",
            ))
        }
    };
    if has_more && next.is_empty() {
        return Err(rc::error(
            OP_LIST,
            "missing_next_cursor",
            "服务端返回 hasMore=true 但 nextCursor 为空",
        ));
    }
    if !has_more && !next.is_empty() {
        return Err(rc::error(
            OP_LIST,
            "inconsistent_pagination",
            "服务端返回 hasMore=false 但 nextCursor 非空",
        ));
    }
    let list: &[Value] = if normalize_terminal_empty(list, r) {
        &[]
    } else {
        list
    };
    let mut out = Vec::with_capacity(list.len());
    for (i, it) in list.iter().enumerate() {
        let e = it.as_object().filter(|o| !o.is_empty()).ok_or_else(|| {
            rc::error(
                OP_LIST,
                "malformed_event",
                format!("events[{i}] 不是非空对象"),
            )
        })?;
        if event_id_of(e).is_empty() {
            return Err(rc::error(
                OP_LIST,
                "missing_event_id",
                format!("events[{i}] 缺少稳定 id"),
            ));
        }
        if event_start(e).is_none() {
            return Err(rc::error(
                OP_LIST,
                "malformed_event_start",
                format!("events[{i}] 缺少合法开始时间"),
            ));
        }
        if event_end(e).is_none() {
            return Err(rc::error(
                OP_LIST,
                "malformed_event_end",
                format!("events[{i}] 缺少合法结束时间"),
            ));
        }
        out.push(e.clone());
    }
    Ok((out, has_more, next))
}

/// dws `freebusyDateTime`。
fn freebusy_time(v: Option<&Value>) -> Value {
    let v = v.cloned().unwrap_or(Value::Null);
    if let Value::Object(m) = &v {
        if let Some(dt) = m.get("dateTime").filter(|x| !x.is_null()) {
            return dt.clone();
        }
        if let Some(d) = m.get("date").filter(|x| !x.is_null()) {
            return d.clone();
        }
    }
    v
}

/// dws `calendarSmartBusySlots`。
fn busy_slots(data: &Value) -> DtResult<Vec<Value>> {
    let m = require_success(data, OP_BUSY)?;
    let entries = m
        .get("result")
        .and_then(Value::as_array)
        .ok_or_else(|| rc::error(OP_BUSY, "missing_result", "响应 result 不是显式忙闲数组"))?;
    let mut out = Vec::new();
    for (ei, entry) in entries.iter().enumerate() {
        let o = entry.as_object().filter(|o| !o.is_empty()).ok_or_else(|| {
            rc::error(
                OP_BUSY,
                "malformed_result_item",
                format!("result[{ei}] 不是非空对象"),
            )
        })?;
        let items = match o.get("scheduleItems") {
            None => {
                return Err(rc::error(
                    OP_BUSY,
                    "missing_schedule_items",
                    format!("result[{ei}] 缺少 scheduleItems"),
                ))
            }
            Some(Value::Array(a)) => a,
            Some(_) => {
                return Err(rc::error(
                    OP_BUSY,
                    "malformed_schedule_items",
                    format!("result[{ei}].scheduleItems 不是数组"),
                ))
            }
        };
        for (ii, it) in items.iter().enumerate() {
            let s = it.as_object().filter(|o| !o.is_empty()).ok_or_else(|| {
                rc::error(
                    OP_BUSY,
                    "malformed_schedule_item",
                    format!("scheduleItems[{ii}] 不是非空对象"),
                )
            })?;
            let start = freebusy_time(s.get("start"));
            let end = freebusy_time(s.get("end"));
            let blank = |v: &Value| match v {
                Value::Null => true,
                Value::String(x) => x.trim().is_empty(),
                _ => false,
            };
            if blank(&start) || blank(&end) {
                return Err(rc::error(
                    OP_BUSY,
                    "malformed_schedule_time",
                    "忙闲条目缺少开始或结束时间",
                ));
            }
            out.push(json!({ "start": start, "end": end }));
        }
    }
    Ok(out)
}

/// dws `calendarSmartSuggestedSlots`。
fn suggested_slots(data: &Value) -> DtResult<Vec<Value>> {
    let m = require_success(data, OP_SUGGEST)?;
    let r = m
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| rc::error(OP_SUGGEST, "missing_result", "响应 result 不是对象"))?;
    let slots = match r.get("recommendEventTimes") {
        None => {
            return Err(rc::error(
                OP_SUGGEST,
                "missing_suggestions",
                "响应缺少显式 recommendEventTimes 数组",
            ))
        }
        Some(Value::Array(a)) => a,
        Some(_) => {
            return Err(rc::error(
                OP_SUGGEST,
                "malformed_suggestions",
                "recommendEventTimes 不是数组",
            ))
        }
    };
    let mut out = Vec::with_capacity(slots.len());
    for (i, it) in slots.iter().enumerate() {
        let s = it.as_object().filter(|o| !o.is_empty()).ok_or_else(|| {
            rc::error(
                OP_SUGGEST,
                "malformed_suggestion",
                format!("recommendEventTimes[{i}] 不是非空对象"),
            )
        })?;
        let (Some(start), Some(end)) = (
            s.get("startTime").filter(|v| !v.is_null()),
            s.get("endTime").filter(|v| !v.is_null()),
        ) else {
            return Err(rc::error(
                OP_SUGGEST,
                "malformed_suggestion_time",
                format!("recommendEventTimes[{i}] 缺少 startTime/endTime"),
            ));
        };
        let mut row = Map::new();
        row.insert("start".into(), start.clone());
        row.insert("end".into(), end.clone());
        if let Some(a) = s.get("timeConflictAttendees").and_then(Value::as_array) {
            let c: Vec<Value> = a.iter().filter(|v| !v.is_null()).cloned().collect();
            if !c.is_empty() {
                row.insert("conflicts".into(), Value::Array(c));
            }
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

fn time_of(v: Option<&Value>) -> Option<Dt> {
    let v = v?;
    let v = match v {
        Value::Object(m) => m.get("dateTime")?,
        other => other,
    };
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .and_then(rfc3339)
}

/// dws `calendarSmartVerifyEventTimes`。
fn verify_event_times(e: &Obj, start: &str, end: &str) -> DtResult<()> {
    let s = time_of(e.get("start")).or_else(|| time_of(e.get("startDateTime")));
    let en = time_of(e.get("end")).or_else(|| time_of(e.get("endDateTime")));
    match (s, en, rfc3339(start), rfc3339(end)) {
        (Some(a), Some(b), Some(c), Some(d)) if a == c && b == d => Ok(()),
        _ => Err(rc::error(
            OP_DETAIL,
            "readback_time_mismatch",
            "写后读回的开始/结束时间与请求不一致",
        )),
    }
}

fn not_found(e: &DtError) -> bool {
    let m = format!("{} {}", e.message, e.code.clone().unwrap_or_default()).to_lowercase();
    ["not found", "not_found", "不存在", "未找到", "404"]
        .iter()
        .any(|k| m.contains(k))
}

/// dws `myAttendanceCurrentUserID`。
fn current_user_id(data: &Value) -> String {
    let pick = |m: &Obj| -> Option<String> {
        if let Some(u) = m
            .get("orgEmployeeModel")
            .and_then(|o| o.get("userId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(u.to_string());
        }
        m.get("userId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    match data.get("result") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_object)
            .find_map(pick)
            .unwrap_or_default(),
        Some(Value::Object(m)) => m
            .get("userId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| pick(m))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// dws `findRoomExtractRooms`。
fn extract_rooms(data: &Value) -> Vec<Obj> {
    let to_maps =
        |a: &Vec<Value>| -> Vec<Obj> { a.iter().filter_map(Value::as_object).cloned().collect() };
    for c in [data.get("result"), data.get("data"), Some(data)] {
        match c {
            Some(Value::Array(a)) => {
                let out = to_maps(a);
                if !out.is_empty() {
                    return out;
                }
            }
            Some(Value::Object(m)) => {
                for k in [
                    "rooms",
                    "roomList",
                    "meetingRooms",
                    "list",
                    "items",
                    "records",
                ] {
                    if let Some(Value::Array(a)) = m.get(k) {
                        let out = to_maps(a);
                        if !out.is_empty() {
                            return out;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    vec![]
}

fn first_raw_string(m: &Obj, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| m.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .unwrap_or_default()
        .to_string()
}

fn room_capacity(m: &Obj) -> Value {
    for k in ["capacity", "maxCapacity", "seatCount", "seats"] {
        match m.get(k) {
            Some(Value::Number(n)) => {
                return json!(n
                    .as_i64()
                    .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64))
            }
            Some(Value::String(s)) if !s.is_empty() => return json!(s),
            _ => {}
        }
    }
    Value::Null
}

fn hm(t: &Dt) -> String {
    t.format("%H:%M").to_string()
}

fn fail_r(op_tool: &str, e: DtError) -> ApiResult {
    fail(P, op_tool, e)
}

/// 写操作成功（ok 且非 dry_run）后继续；否则把写结果原样返回。
fn written_ok(r: &ApiResult) -> bool {
    r.ok && !r.dry_run && !r.already_sent
}

fn post_err(r: ApiResult, e: DtError) -> ApiResult {
    ApiResult {
        ok: false,
        error: Some(e.message.clone()),
        error_code: e.code,
        ..r
    }
}

impl DingTalkBot {
    async fn cal_detail(&self, event_id: &str) -> Result<Value, DtError> {
        self.caller()
            .call(P, "get_calendar_detail", json!({ "eventId": event_id }))
            .await
    }

    /// dws `calendarSmartListAll`：自动翻页（limit=100，最多 20 页），按 id 去重。
    async fn cal_list_all(&self, params: Map<String, Value>) -> DtResult<Vec<Obj>> {
        let mut all: Vec<Obj> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut cursor = String::new();
        for _ in 0..MAX_PAGES {
            let mut req = params.clone();
            req.insert("limit".into(), json!(100));
            if !cursor.is_empty() {
                req.insert("cursor".into(), json!(cursor));
            }
            let data = self
                .caller()
                .call(P, "list_calendar_events", Value::Object(req))
                .await?;
            let (items, has_more, next) = event_page(&data)?;
            for e in items {
                if seen.insert(event_id_of(&e)) {
                    all.push(e);
                }
            }
            if !has_more {
                return Ok(all);
            }
            if next == cursor {
                return Err(rc::error(
                    OP_LIST,
                    "stalled_cursor",
                    "服务端 nextCursor 未前进，不能证明列表完整",
                ));
            }
            cursor = next;
        }
        Err(rc::error(
            OP_LIST,
            "page_limit",
            format!("自动翻页达到 {MAX_PAGES} 页上限，拒绝基于不完整事件集给出结论"),
        ))
    }

    async fn cal_range_events(&self, start: &Dt, end: &Dt) -> DtResult<Vec<Obj>> {
        let mut p = Map::new();
        p.insert("startTime".into(), json!(start.timestamp_millis()));
        p.insert("endTime".into(), json!(end.timestamp_millis()));
        p.insert("calendarId".into(), json!("primary"));
        self.cal_list_all(p).await
    }

    async fn cal_list_projected(&self, start: Dt, end: Dt) -> ApiResult {
        match self.cal_range_events(&start, &end).await {
            Ok(evs) => {
                let p: Vec<Value> = evs.iter().map(project_event).collect();
                done(
                    P,
                    "list_calendar_events",
                    json!({ "count": p.len(), "events": p, "complete": true }),
                )
            }
            Err(e) => fail_r("list_calendar_events", e),
        }
    }

    /// 按姓名唯一解析出 userId 列表（dws `resolveUser`）。
    async fn cal_resolve_names(&self, names: &[String]) -> DtResult<Vec<String>> {
        let mut ids = Vec::new();
        for n in names {
            let u = resolve_user(self.caller(), n, Need::UserId).await?;
            ids.push(u.user_id);
        }
        Ok(ids)
    }

    /// dws `calendarSmartDeleteAndVerify`：删除后读回，读不到或状态为已取消 / 已删除才算成功。
    async fn cal_delete_and_verify(&self, event_id: &str) -> (ApiResult, DtResult<()>) {
        let w = self
            .write(
                WriteMeta::new("calendar.cancel_event").to(json!({ "eventId": event_id })),
                P,
                "delete_calendar_event",
                Ok(json!({ "eventId": event_id })),
            )
            .await;
        if !w.ok {
            let e = DtError::api(w.error.clone().unwrap_or_default())
                .with_code(w.error_code.clone().unwrap_or_default());
            return (w, Err(e));
        }
        if let Err(e) = require_success(
            w.data.as_ref().unwrap_or(&Value::Null),
            "calendar/delete_calendar_event",
        ) {
            return (w, Err(e));
        }
        let res = match self.cal_detail(event_id).await {
            Err(e) if not_found(&e) => Ok(()),
            Err(_) => Err(rc::error(
                OP_DETAIL,
                "delete_readback_unknown",
                "删除后读回失败，无法证明日程已不存在",
            )),
            Ok(d) => match require_event(&d, event_id) {
                Err(e) => Err(e),
                Ok(ev) => {
                    let st = rc::first_string(&ev, &["status", "eventStatus", "event_status"])
                        .to_lowercase();
                    if matches!(st.as_str(), "cancelled" | "canceled" | "deleted") {
                        Ok(())
                    } else {
                        Err(rc::error(
                            OP_DETAIL,
                            "delete_readback_present",
                            "删除后读回日程仍然存在",
                        ))
                    }
                }
            },
        };
        (w, res)
    }

    /// 创建日程并可按姓名邀请参会人（dws `calendar +book`）。写操作。
    ///
    /// 先把 `with` 里的每个姓名解析成唯一 userId，再 `create_calendar_event {summary, startDateTime, endDateTime}`，
    /// 有参会人时 `add_calendar_participant {eventId, attendeesToAdd}`；加人失败会删除刚建的日程并验证已不存在。
    /// 最后读回日程校验 id、标题、起止时间。返回
    /// `{success, eventId, verified, eventVerified:true, event, attendeesAcknowledged?}`
    /// （带参会人时 verified=false，仅凭添加接口回执确认）。dry_run 返回 `{dryRun, executed:false, wouldCreate, inviteeCount}`。
    pub async fn calendar_smart_book(&self, o: CalendarSmartBookOptions) -> ApiResult {
        if o.title.trim().is_empty() {
            return ApiResult::err(&verr("--title 不能为空"));
        }
        if let Err(e) = validate_range(&o.start, &o.end) {
            return ApiResult::err(&e);
        }
        let create_args =
            json!({ "summary": o.title, "startDateTime": o.start, "endDateTime": o.end });
        let mut user_ids = Vec::new();
        if let Some(w) = o.with.as_deref().filter(|s| !s.trim().is_empty()) {
            let names: Vec<String> = w
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            user_ids = match self.cal_resolve_names(&names).await {
                Ok(v) => v,
                Err(e) => return ApiResult::err(&e),
            };
            if user_ids.is_empty() {
                return ApiResult::err(&verr("--with 需要至少一个有效的参会人姓名"));
            }
        }
        if self.options().dry_run {
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some("calendar/create_calendar_event".into()),
                arguments: Some(create_args.clone()),
                data: Some(json!({ "success": true, "dryRun": true, "executed": false,
                    "wouldCreate": create_args, "inviteeCount": user_ids.len() })),
                ..Default::default()
            };
        }
        let created = self
            .write(
                WriteMeta::new("calendar.book")
                    .to(json!({ "title": o.title, "start": o.start, "end": o.end })),
                P,
                "create_calendar_event",
                Ok(create_args),
            )
            .await;
        if !written_ok(&created) {
            return created;
        }
        let cdata = created.data.clone().unwrap_or(Value::Null);
        if let Err(e) = require_success(&cdata, "calendar/create_calendar_event") {
            return post_err(created, e);
        }
        let event_id = receipt_event_id(&cdata);
        if event_id.is_empty() {
            return post_err(
                created,
                rc::error(
                    "calendar/create_calendar_event",
                    "missing_event_id",
                    "创建回执缺少稳定日程 id，远端效果未知",
                ),
            );
        }
        if !user_ids.is_empty() {
            let added = self
                .write(
                    WriteMeta::new("calendar.book.invite")
                        .to(json!({ "eventId": event_id, "userIds": user_ids })),
                    P,
                    "add_calendar_participant",
                    Ok(json!({ "eventId": event_id, "attendeesToAdd": user_ids })),
                )
                .await;
            let add_err = if !added.ok {
                Some(added.error.clone().unwrap_or_default())
            } else {
                require_success(
                    added.data.as_ref().unwrap_or(&Value::Null),
                    "calendar/add_calendar_participant",
                )
                .err()
                .map(|e| e.message)
            };
            if let Some(ae) = add_err {
                let (_, rb) = self.cal_delete_and_verify(&event_id).await;
                let msg = match rb {
                    Err(re) => format!(
                        "添加参会人失败：{ae}；回滚删除或删除后验证失败：{}，请人工核查日程状态",
                        re.message
                    ),
                    Ok(()) => format!("添加参会人失败：{ae}；新建日程已回滚并验证不存在"),
                };
                return post_err(added, verr(msg));
            }
        }
        let rb = match self.cal_detail(&event_id).await {
            Ok(v) => v,
            Err(e) => return post_err(created, e),
        };
        let ev = match require_event(&rb, &event_id) {
            Ok(v) => v,
            Err(e) => return post_err(created, e),
        };
        let check = (|| {
            if event_id_of(&ev) != event_id {
                return Err(rc::error(
                    OP_DETAIL,
                    "readback_event_id_mismatch",
                    "创建后读回的日程 id 与创建回执不一致",
                ));
            }
            if rc::first_string(&ev, &["summary", "title"]) != o.title.trim() {
                return Err(rc::error(
                    OP_DETAIL,
                    "readback_title_mismatch",
                    "创建后读回的日程标题与请求不一致",
                ));
            }
            verify_event_times(&ev, &o.start, &o.end)
        })();
        if let Err(e) = check {
            return post_err(created, e);
        }
        let mut out = json!({ "success": true, "eventId": event_id, "verified": user_ids.is_empty(),
            "eventVerified": true, "event": ev });
        if !user_ids.is_empty() {
            out["attendeesAcknowledged"] = json!(true);
        }
        ApiResult {
            data: Some(out),
            ..created
        }
    }

    /// 取消（删除）一个已有日程（dws `calendar +cancel-event`）。高危写操作。
    ///
    /// 先读 `get_calendar_detail` 确认日程存在，再 `delete_calendar_event {eventId}`，删除后读回验证已不存在。
    /// 返回 `{success, eventId, deleted:true, verified:true}`；dry_run 返回 `{dryRun, executed:false, eventId}`。
    pub async fn calendar_smart_cancel_event(&self, event_id: &str) -> ApiResult {
        let id = event_id.trim().to_string();
        if id.is_empty() {
            return ApiResult::err(&verr("--event 不能为空"));
        }
        let d = match self.cal_detail(&id).await {
            Ok(v) => v,
            Err(e) => return fail_r("get_calendar_detail", e),
        };
        if let Err(e) = require_event(&d, &id) {
            return fail_r("get_calendar_detail", e);
        }
        if self.options().dry_run {
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some("calendar/delete_calendar_event".into()),
                arguments: Some(json!({ "eventId": id })),
                data: Some(
                    json!({ "success": true, "dryRun": true, "executed": false, "eventId": id }),
                ),
                ..Default::default()
            };
        }
        let (w, res) = self.cal_delete_and_verify(&id).await;
        match res {
            Ok(()) => ApiResult {
                data: Some(
                    json!({ "success": true, "eventId": id, "deleted": true, "verified": true }),
                ),
                ..w
            },
            Err(e) => {
                if !w.ok {
                    w
                } else {
                    post_err(w, e)
                }
            }
        }
    }

    /// 检测某天日程的时间冲突（dws `calendar +conflicts`），`in_days` 0=今天（默认）、1=明天…。
    ///
    /// 完整翻页后两两比较重叠。返回 `{date, eventCount, conflictCount, hasConflict, conflicts:[{a, b,
    /// overlapStart, overlapEnd}], complete:true}`，a/b 形如 `标题（09:00-10:00）`。
    pub async fn calendar_smart_conflicts(&self, in_days: Option<i64>) -> ApiResult {
        let (ds, de) = day_range(in_days.unwrap_or(0));
        let events = match self.cal_range_events(&ds, &de).await {
            Ok(v) => v,
            Err(e) => return fail_r("list_calendar_events", e),
        };
        let mut evs: Vec<(String, Dt, Dt)> = events
            .iter()
            .filter_map(|e| Some((title_of(e), event_start(e)?, event_end(e)?)))
            .collect();
        evs.sort_by_key(|e| e.1);
        let label = |t: &str, s: &Dt, e: &Dt| format!("{t}（{}-{}）", hm(s), hm(e));
        let mut conflicts = Vec::new();
        for i in 0..evs.len() {
            for j in i + 1..evs.len() {
                let (a, b) = (&evs[i], &evs[j]);
                if a.1 < b.2 && b.1 < a.2 {
                    let os = if a.1 > b.1 { a.1 } else { b.1 };
                    let oe = if a.2 < b.2 { a.2 } else { b.2 };
                    conflicts.push(json!({
                        "a": label(&a.0, &a.1, &a.2),
                        "b": label(&b.0, &b.1, &b.2),
                        "overlapStart": hm(&os),
                        "overlapEnd": hm(&oe),
                    }));
                }
            }
        }
        done(
            P,
            "list_calendar_events",
            json!({
                "date": ds.format("%Y-%m-%d").to_string(),
                "eventCount": evs.len(),
                "conflictCount": conflicts.len(),
                "hasConflict": !conflicts.is_empty(),
                "conflicts": conflicts,
                "complete": true,
            }),
        )
    }

    /// 查询指定时间段内所有可用的会议室（dws `calendar +find-room`）。
    ///
    /// `query_available_meeting_room {startTime, endTime}`（毫秒）。返回 `{rooms:[{roomId, name, capacity}]}`。
    pub async fn calendar_smart_find_room(&self, start: &str, end: &str) -> ApiResult {
        let s = match parse_millis("start", start) {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        let e = match parse_millis("end", end) {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        if e <= s {
            return ApiResult::err(&verr("--end 必须晚于 --start"));
        }
        let tool = "query_available_meeting_room";
        let r = self
            .read(P, tool, json!({ "startTime": s, "endTime": e }))
            .await;
        if !r.ok {
            return r;
        }
        let rooms: Vec<Value> = extract_rooms(r.data.as_ref().unwrap_or(&Value::Null))
            .iter()
            .map(|m| {
                json!({
                    "roomId": first_raw_string(m, &["roomId", "roomID", "id", "room_id"]),
                    "name": first_raw_string(m, &["roomName", "name", "title", "displayName"]),
                    "capacity": room_capacity(m),
                })
            })
            .collect();
        done(P, tool, json!({ "rooms": rooms }))
    }

    async fn cal_busy(&self, user_id: &str, start: i64, end: i64) -> DtResult<Vec<Value>> {
        let d = self
            .caller()
            .call(
                P,
                "query_busy_status",
                json!({ "startTime": start, "endTime": end, "userIds": [user_id] }),
            )
            .await?;
        busy_slots(&d)
    }

    /// 按姓名查询某人在指定时间段内的忙闲（dws `calendar +free`）。
    ///
    /// 姓名唯一解析出 userId 后 `query_busy_status {startTime, endTime, userIds:[userId]}`。
    /// 返回 `{who, userId, busy:[{start, end}], free}`。
    pub async fn calendar_smart_free(&self, who: &str, start: &str, end: &str) -> ApiResult {
        let user = match resolve_user(self.caller(), who, Need::UserId).await {
            Ok(u) => u,
            Err(e) => return ApiResult::err(&e),
        };
        let s = match parse_millis("start", start) {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        let e = match parse_millis("end", end) {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        if e <= s {
            return ApiResult::err(&verr("--end 必须晚于 --start"));
        }
        match self.cal_busy(&user.user_id, s, e).await {
            Ok(busy) => done(
                P,
                "query_busy_status",
                json!({ "who": user.name, "userId": user.user_id, "free": busy.is_empty(), "busy": busy }),
            ),
            Err(e) => fail_r("query_busy_status", e),
        }
    }

    /// 找我某天工作时段内的空闲时间段（dws `calendar +free-slots`），默认今天 09:00-18:00。
    ///
    /// 返回 `{date, window:"09:00-18:00", slotCount, freeSlots:[{start, end, durationMin}], allBusy, complete:true}`。
    pub async fn calendar_smart_free_slots(&self, o: CalendarSmartFreeSlotsOptions) -> ApiResult {
        let day = midnight(now().date_naive()) + Duration::days(o.in_days.unwrap_or(0));
        let from = o.from.unwrap_or(9);
        let to = o.to.unwrap_or(18);
        if !(0..=23).contains(&from) || !(1..=24).contains(&to) || to <= from {
            return ApiResult::err(&verr("--from/--to 需满足 0<=from<to<=24"));
        }
        let ws = day + Duration::hours(from);
        let we = day + Duration::hours(to);
        let events = match self
            .cal_range_events(&day, &(day + Duration::days(1)))
            .await
        {
            Ok(v) => v,
            Err(e) => return fail_r("list_calendar_events", e),
        };
        let mut busy: Vec<(Dt, Dt)> = Vec::new();
        for e in &events {
            let (Some(mut s), Some(mut en)) = (event_start(e), event_end(e)) else {
                continue;
            };
            if en > ws && s < we {
                if s < ws {
                    s = ws;
                }
                if en > we {
                    en = we;
                }
                busy.push((s, en));
            }
        }
        busy.sort_by_key(|b| b.0);
        let entry = |s: &Dt, e: &Dt| json!({ "start": hm(s), "end": hm(e), "durationMin": (*e - *s).num_minutes() });
        let mut free = Vec::new();
        let mut cursor = ws;
        for (s, e) in &busy {
            if *s > cursor {
                free.push(entry(&cursor, s));
            }
            if *e > cursor {
                cursor = *e;
            }
        }
        if cursor < we {
            free.push(entry(&cursor, &we));
        }
        done(
            P,
            "list_calendar_events",
            json!({
                "date": day.format("%Y-%m-%d").to_string(),
                "window": format!("{from:02}:00-{to:02}:00"),
                "slotCount": free.len(),
                "allBusy": free.is_empty(),
                "freeSlots": free,
                "complete": true,
            }),
        )
    }

    /// 按姓名把参会人加入已有日程（dws `calendar +invite`）。写操作。
    ///
    /// 解析姓名 → 读 `get_calendar_detail` 确认日程存在 → `add_calendar_participant {eventId, attendeesToAdd}`。
    /// 返回 `{success, eventId, invitedCount, acknowledged:true, verified:false}`。
    pub async fn calendar_smart_invite(&self, event_id: &str, with: &str) -> ApiResult {
        let id = event_id.trim().to_string();
        if id.is_empty() {
            return ApiResult::err(&verr("--event 需要一个有效的日程 eventId"));
        }
        let names: Vec<String> = with
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let ids = match self.cal_resolve_names(&names).await {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        if ids.is_empty() {
            return ApiResult::err(&verr("--with 需要至少一个有效的参会人姓名"));
        }
        let d = match self.cal_detail(&id).await {
            Ok(v) => v,
            Err(e) => return fail_r("get_calendar_detail", e),
        };
        if let Err(e) = require_event(&d, &id) {
            return fail_r("get_calendar_detail", e);
        }
        let args = json!({ "eventId": id, "attendeesToAdd": ids });
        if self.options().dry_run {
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some("calendar/add_calendar_participant".into()),
                arguments: Some(args),
                data: Some(
                    json!({ "success": true, "dryRun": true, "executed": false, "eventId": id,
                    "inviteeCount": ids.len() }),
                ),
                ..Default::default()
            };
        }
        let w = self
            .write(
                WriteMeta::new("calendar.invite").to(json!({ "eventId": id, "userIds": ids })),
                P,
                "add_calendar_participant",
                Ok(args),
            )
            .await;
        if !written_ok(&w) {
            return w;
        }
        if let Err(e) = require_success(
            w.data.as_ref().unwrap_or(&Value::Null),
            "calendar/add_calendar_participant",
        ) {
            return post_err(w, e);
        }
        ApiResult {
            data: Some(
                json!({ "success": true, "eventId": id, "invitedCount": ids.len(),
                "acknowledged": true, "verified": false }),
            ),
            ..w
        }
    }

    /// 查我自己在某时间段的忙闲（dws `calendar +my-free`），默认今天 00:00 到次日 00:00。
    ///
    /// 先 `contact/get_current_user_profile` 取 userId，再 `query_busy_status`。返回 `{userId, busy, free}`。
    pub async fn calendar_smart_my_free(
        &self,
        start: Option<&str>,
        end: Option<&str>,
    ) -> ApiResult {
        let profile = match self
            .caller()
            .call("contact", "get_current_user_profile", json!({}))
            .await
        {
            Ok(v) => v,
            Err(e) => return fail("contact", "get_current_user_profile", e),
        };
        let uid = current_user_id(&profile);
        if uid.is_empty() {
            return ApiResult::err(&verr("无法解析当前用户的 userId"));
        }
        let (today, tomorrow) = day_range(0);
        let mut s = today.timestamp_millis();
        let mut e = tomorrow.timestamp_millis();
        if let Some(v) = start.filter(|v| !v.is_empty()) {
            s = match parse_millis("start", v) {
                Ok(x) => x,
                Err(err) => return ApiResult::err(&err),
            };
        }
        if let Some(v) = end.filter(|v| !v.is_empty()) {
            e = match parse_millis("end", v) {
                Ok(x) => x,
                Err(err) => return ApiResult::err(&err),
            };
        }
        if e <= s {
            return ApiResult::err(&verr("--end 必须晚于 --start"));
        }
        match self.cal_busy(&uid, s, e).await {
            Ok(busy) => done(
                P,
                "query_busy_status",
                json!({ "userId": uid, "free": busy.is_empty(), "busy": busy }),
            ),
            Err(err) => fail_r("query_busy_status", err),
        }
    }

    /// 查看接下来最近的一个日程（dws `calendar +next-event`），扫描当前时间起 7 天。
    ///
    /// 返回 `{event:{title, eventId, start, end, location?}, complete:true}`；没有时
    /// `{event:null, message:"近 7 天无日程", complete:true}`。
    pub async fn calendar_smart_next_event(&self) -> ApiResult {
        let n = now();
        let mut p = Map::new();
        p.insert("calendarId".into(), json!("primary"));
        p.insert("startTime".into(), json!(n.timestamp_millis()));
        p.insert(
            "endTime".into(),
            json!((n + Duration::days(7)).timestamp_millis()),
        );
        let events = match self.cal_list_all(p).await {
            Ok(v) => v,
            Err(e) => return fail_r("list_calendar_events", e),
        };
        let mut best: Option<(&Obj, Dt)> = None;
        for e in &events {
            if e.get("id")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                continue;
            }
            let Some(s) = event_start(e) else { continue };
            if s < n {
                continue;
            }
            if best.as_ref().is_none_or(|(_, b)| s < *b) {
                best = Some((e, s));
            }
        }
        let data = match best {
            Some((e, _)) => json!({ "event": project_event(e), "complete": true }),
            None => json!({ "event": null, "message": "近 7 天无日程", "complete": true }),
        };
        done(P, "list_calendar_events", data)
    }

    /// 改一个已有日程的时间（dws `calendar +reschedule`）。写操作。
    ///
    /// 读 `get_calendar_detail` 确认存在 → `update_calendar_event {eventId, startDateTime, endDateTime}` →
    /// 读回校验起止时间。返回 `{success, eventId, verified:true, event}`。
    pub async fn calendar_smart_reschedule(
        &self,
        event_id: &str,
        start: &str,
        end: &str,
    ) -> ApiResult {
        let id = event_id.trim().to_string();
        if id.is_empty() {
            return ApiResult::err(&verr("--event 不能为空"));
        }
        let (start, end) = (start.trim().to_string(), end.trim().to_string());
        if start.is_empty() || end.is_empty() {
            return ApiResult::err(&verr("--start 与 --end 都必须提供（ISO8601 时间字符串）"));
        }
        if let Err(e) = validate_range(&start, &end) {
            return ApiResult::err(&e);
        }
        let d = match self.cal_detail(&id).await {
            Ok(v) => v,
            Err(e) => return fail_r("get_calendar_detail", e),
        };
        if let Err(e) = require_event(&d, &id) {
            return fail_r("get_calendar_detail", e);
        }
        let args = json!({ "eventId": id, "startDateTime": start, "endDateTime": end });
        if self.options().dry_run {
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some("calendar/update_calendar_event".into()),
                arguments: Some(args),
                data: Some(
                    json!({ "success": true, "dryRun": true, "executed": false, "eventId": id,
                    "start": start, "end": end }),
                ),
                ..Default::default()
            };
        }
        let w = self
            .write(
                WriteMeta::new("calendar.reschedule")
                    .to(json!({ "eventId": id, "start": start, "end": end })),
                P,
                "update_calendar_event",
                Ok(args),
            )
            .await;
        if !written_ok(&w) {
            return w;
        }
        if let Err(e) = require_success(
            w.data.as_ref().unwrap_or(&Value::Null),
            "calendar/update_calendar_event",
        ) {
            return post_err(w, e);
        }
        let rb = match self.cal_detail(&id).await {
            Ok(v) => v,
            Err(e) => return post_err(w, e),
        };
        let ev = match require_event(&rb, &id) {
            Ok(v) => v,
            Err(e) => return post_err(w, e),
        };
        if let Err(e) = verify_event_times(&ev, &start, &end) {
            return post_err(w, e);
        }
        ApiResult {
            data: Some(json!({ "success": true, "eventId": id, "verified": true, "event": ev })),
            ..w
        }
    }

    /// 接受 / 拒绝 / 暂定回复日程邀请（dws `calendar +respond-event`）。写操作。
    ///
    /// `response`：accept / decline / tentative → `respond {eventId, responseStatus: accepted|declined|tentative}`，
    /// 返回服务端原始数据。
    pub async fn calendar_smart_respond_event(&self, event_id: &str, response: &str) -> ApiResult {
        let id = event_id.trim().to_string();
        let args = (|| {
            if id.is_empty() {
                return Err(verr(
                    "请用 --event 提供日程的 eventId（可用 `dws calendar event list` 查询）",
                ));
            }
            let status = match response.trim().to_lowercase().as_str() {
                "accept" => "accepted",
                "decline" => "declined",
                "tentative" => "tentative",
                _ => return Err(verr("--response 只允许 accept / decline / tentative")),
            };
            Ok(json!({ "eventId": id, "responseStatus": status }))
        })();
        self.write(
            WriteMeta::new("calendar.respond_event")
                .to(json!({ "eventId": id, "response": response })),
            P,
            "respond",
            args,
        )
        .await
    }

    /// 按姓名解析多位参与者，推荐大家都有空的时间段（dws `calendar +suggest-time`）。
    ///
    /// `list_suggested_event_times {start, end, attendeeUserIds, durationMinutes?}`。
    /// 返回 `{count, suggestions:[{start, end, conflicts?}], complete:true}`。
    pub async fn calendar_smart_suggest_time(
        &self,
        o: CalendarSmartSuggestTimeOptions,
    ) -> ApiResult {
        if let Err(e) = validate_range(&o.start, &o.end) {
            return ApiResult::err(&e);
        }
        let names = trim_list(&o.with);
        if names.is_empty() {
            return ApiResult::err(&verr("--with 至少需要一个参与者姓名"));
        }
        let mut ids = Vec::new();
        let mut failures = Vec::new();
        for n in &names {
            match resolve_user(self.caller(), n, Need::UserId).await {
                Ok(u) => ids.push(u.user_id),
                Err(e) => failures.push(e.message),
            }
        }
        if !failures.is_empty() {
            return ApiResult::err(&verr(format!(
                "以下参与者无法解析为唯一 userId：\n- {}",
                failures.join("\n- ")
            )));
        }
        let mut a = json!({ "start": o.start, "end": o.end, "attendeeUserIds": ids });
        if let Some(d) = &o.duration {
            a["durationMinutes"] = json!(d);
        }
        let tool = "list_suggested_event_times";
        let r = self.read(P, tool, a).await;
        if !r.ok {
            return r;
        }
        match suggested_slots(r.data.as_ref().unwrap_or(&Value::Null)) {
            Ok(s) => done(
                P,
                tool,
                json!({ "count": s.len(), "suggestions": s, "complete": true }),
            ),
            Err(e) => fail_r(tool, e),
        }
    }

    /// 列出我今天的日程（dws `calendar +today`）。返回 `{count, events:[{title, eventId, start, end, location?}], complete:true}`。
    pub async fn calendar_smart_today(&self) -> ApiResult {
        let (s, e) = day_range(0);
        self.cal_list_projected(s, e).await
    }

    /// 列出我明天的日程（dws `calendar +tomorrow`）。返回同 [`DingTalkBot::calendar_smart_today`]。
    pub async fn calendar_smart_tomorrow(&self) -> ApiResult {
        let (s, e) = day_range(1);
        self.cal_list_projected(s, e).await
    }

    /// 列出我本周（周一为周首）的日程（dws `calendar +week`）。返回同 [`DingTalkBot::calendar_smart_today`]。
    pub async fn calendar_smart_week(&self) -> ApiResult {
        let today = midnight(now().date_naive());
        let offset = today.weekday().num_days_from_monday() as i64;
        let s = today - Duration::days(offset);
        self.cal_list_projected(s, s + Duration::days(7)).await
    }
}
